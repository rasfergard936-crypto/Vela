#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::{Request, Response, StatusCode};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto;
use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, KeyPair, SanType};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::ServerConfig;
use tokio::net::TcpListener;
use tokio::sync::{oneshot, Mutex};
use tokio_rustls::TlsAcceptor;

pub type BoxErr = Box<dyn std::error::Error + Send + Sync>;

pub struct StrictCdnConfig {
    pub routes: HashMap<String, Vec<u8>>,
    pub max_concurrent_segments: Option<usize>,
    pub segment_rps_limit: Option<f64>,
    pub segment_delay: Duration,
    pub blocked_paths: Arc<Mutex<HashSet<String>>>,
}

pub struct StrictCdn {
    pub addr: SocketAddr,
    pub ca_cert_der: Vec<u8>,
    pub status_429_count: Arc<AtomicU64>,
    pub status_503_count: Arc<AtomicU64>,
    pub peak_concurrent_segments: Arc<AtomicUsize>,
    pub path_hits: Arc<Mutex<HashMap<String, u64>>>,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl StrictCdn {
    pub fn base_url(&self) -> String {
        format!("https://127.0.0.1:{}", self.addr.port())
    }

    pub async fn path_hits_snapshot(&self) -> HashMap<String, u64> {
        self.path_hits.lock().await.clone()
    }
}

impl Drop for StrictCdn {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

struct TokenBucket {
    tokens: f64,
    last_refill: Instant,
}

struct SharedStrictState {
    routes: HashMap<String, Vec<u8>>,
    max_concurrent_segments: Option<usize>,
    segment_rps_limit: Option<f64>,
    segment_delay: Duration,
    blocked_paths: Arc<Mutex<HashSet<String>>>,
    in_flight_segments: Arc<AtomicUsize>,
    peak_concurrent_segments: Arc<AtomicUsize>,
    status_429_count: Arc<AtomicU64>,
    status_503_count: Arc<AtomicU64>,
    path_hits: Arc<Mutex<HashMap<String, u64>>>,
    rps_bucket: Mutex<TokenBucket>,
}

struct InFlightGuard {
    counter: Arc<AtomicUsize>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
    }
}

pub async fn start_strict_cdn(config: StrictCdnConfig) -> Result<StrictCdn, BoxErr> {
    let (ca_cert_der, leaf_cert_der, leaf_key_der) = generate_tls_materials()?;
    let tls_acceptor = build_tls_acceptor(leaf_cert_der, leaf_key_der)?;

    let status_429_count = Arc::new(AtomicU64::new(0));
    let status_503_count = Arc::new(AtomicU64::new(0));
    let peak_concurrent_segments = Arc::new(AtomicUsize::new(0));
    let path_hits = Arc::new(Mutex::new(HashMap::new()));

    let state = Arc::new(SharedStrictState {
        routes: config.routes,
        max_concurrent_segments: config.max_concurrent_segments,
        segment_rps_limit: config.segment_rps_limit,
        segment_delay: config.segment_delay,
        blocked_paths: config.blocked_paths,
        in_flight_segments: Arc::new(AtomicUsize::new(0)),
        peak_concurrent_segments: Arc::clone(&peak_concurrent_segments),
        status_429_count: Arc::clone(&status_429_count),
        status_503_count: Arc::clone(&status_503_count),
        path_hits: Arc::clone(&path_hits),
        rps_bucket: Mutex::new(TokenBucket {
            tokens: 2.0,
            last_refill: Instant::now(),
        }),
    });

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                accepted = listener.accept() => {
                    let Ok((tcp, _)) = accepted else { continue };
                    let acceptor = tls_acceptor.clone();
                    let st = Arc::clone(&state);
                    tokio::spawn(async move {
                        let Ok(tls) = acceptor.accept(tcp).await else { return };
                        let io = TokioIo::new(tls);
                        let builder = auto::Builder::new(TokioExecutor::new());
                        let svc = service_fn(move |req| handle_strict_request(Arc::clone(&st), req));
                        let _ = builder.serve_connection(io, svc).await;
                    });
                }
            }
        }
    });

    Ok(StrictCdn {
        addr,
        ca_cert_der,
        status_429_count,
        status_503_count,
        peak_concurrent_segments,
        path_hits,
        shutdown_tx: Some(shutdown_tx),
    })
}

async fn handle_strict_request(
    state: Arc<SharedStrictState>,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let path = req.uri().path().to_string();
    *state
        .path_hits
        .lock()
        .await
        .entry(path.clone())
        .or_insert(0) += 1;

    if path.ends_with(".ts") {
        if state.blocked_paths.lock().await.contains(&path) {
            state.status_429_count.fetch_add(1, Ordering::SeqCst);
            return Ok(rate_limit_response(
                StatusCode::TOO_MANY_REQUESTS,
                b"blocked",
            ));
        }

        let cur = state.in_flight_segments.fetch_add(1, Ordering::SeqCst) + 1;
        state
            .peak_concurrent_segments
            .fetch_max(cur, Ordering::SeqCst);
        let _guard = InFlightGuard {
            counter: Arc::clone(&state.in_flight_segments),
        };

        if state
            .max_concurrent_segments
            .is_some_and(|limit| cur > limit)
        {
            state.status_503_count.fetch_add(1, Ordering::SeqCst);
            return Ok(rate_limit_response(
                StatusCode::SERVICE_UNAVAILABLE,
                b"limit_conn exceeded",
            ));
        }

        if let Some(rate) = state.segment_rps_limit {
            let now = Instant::now();
            let mut bucket = state.rps_bucket.lock().await;
            let elapsed = now.duration_since(bucket.last_refill).as_secs_f64();
            bucket.tokens = (bucket.tokens + elapsed * rate).min(2.0);
            bucket.last_refill = now;
            if bucket.tokens < 1.0 {
                state.status_429_count.fetch_add(1, Ordering::SeqCst);
                return Ok(rate_limit_response(
                    StatusCode::TOO_MANY_REQUESTS,
                    b"limit_req exceeded",
                ));
            }
            bucket.tokens -= 1.0;
        }

        if !state.segment_delay.is_zero() {
            tokio::time::sleep(state.segment_delay).await;
        }
    }

    match state.routes.get(&path) {
        Some(data) => Ok(Response::builder()
            .status(StatusCode::OK)
            .header("Content-Length", data.len().to_string())
            .body(Full::new(Bytes::copy_from_slice(data)))
            .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))),
        None => Ok(Response::builder()
            .status(StatusCode::NOT_FOUND)
            .header("Content-Length", "9")
            .body(Full::new(Bytes::from_static(b"not found")))
            .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))),
    }
}

fn rate_limit_response(status: StatusCode, body: &'static [u8]) -> Response<Full<Bytes>> {
    Response::builder()
        .status(status)
        .header("Retry-After", "1")
        .header("Content-Length", body.len().to_string())
        .body(Full::new(Bytes::from_static(body)))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))
}

fn generate_tls_materials(
) -> Result<(Vec<u8>, CertificateDer<'static>, PrivateKeyDer<'static>), BoxErr> {
    let mut ca_params = CertificateParams::new(Vec::<String>::new())?;
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "Vela Strict Test CA");
    let ca_key = KeyPair::generate()?;
    let ca_cert = ca_params.self_signed(&ca_key)?;

    let mut leaf_params = CertificateParams::new(vec!["localhost".to_string()])?;
    leaf_params
        .subject_alt_names
        .push(SanType::IpAddress("127.0.0.1".parse()?));
    leaf_params.is_ca = IsCa::NoCa;
    let leaf_key = KeyPair::generate()?;
    let leaf_cert = leaf_params.signed_by(&leaf_key, &ca_cert, &ca_key)?;

    Ok((
        ca_cert.der().to_vec(),
        CertificateDer::from(leaf_cert.der().to_vec()),
        PrivateKeyDer::Pkcs8(leaf_key.serialize_der().into()),
    ))
}

#[allow(deprecated)]
fn build_tls_acceptor(
    leaf_cert_der: CertificateDer<'static>,
    leaf_key_der: PrivateKeyDer<'static>,
) -> Result<TlsAcceptor, BoxErr> {
    let mut server_config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![leaf_cert_der], leaf_key_der)?;
    server_config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(server_config)))
}
