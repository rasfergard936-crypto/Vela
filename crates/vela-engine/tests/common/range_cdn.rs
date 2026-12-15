#![allow(dead_code)]

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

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
pub type RangeHitsMap = Arc<Mutex<HashMap<(String, Option<String>), u64>>>;

#[derive(Clone)]
pub enum RouteAction {
    Bytes {
        data: Vec<u8>,
        support_range: bool,
        delay_ms: u64,
    },
    Redirect(String),
}

#[derive(Debug, Clone)]
pub struct RecordedRequest {
    pub path: String,
    pub range: Option<String>,
    pub authorization: Option<String>,
    pub cookie: Option<String>,
    pub user_agent: Option<String>,
}

pub struct RangeCdnConfig {
    pub routes: HashMap<String, RouteAction>,
    pub rate_limit_every_n: Option<u64>,
}

pub struct RangeCdn {
    pub addr: SocketAddr,
    pub ca_cert_der: Vec<u8>,
    pub requests: Arc<Mutex<Vec<RecordedRequest>>>,
    pub path_hits: Arc<Mutex<HashMap<String, u64>>>,
    pub range_hits: RangeHitsMap,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl RangeCdn {
    pub fn base_url(&self) -> String {
        format!("https://127.0.0.1:{}", self.addr.port())
    }

    pub async fn path_hits_snapshot(&self) -> HashMap<String, u64> {
        self.path_hits.lock().await.clone()
    }

    pub async fn range_hits_snapshot(&self) -> HashMap<(String, Option<String>), u64> {
        self.range_hits.lock().await.clone()
    }

    pub async fn recorded_requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().await.clone()
    }
}

impl Drop for RangeCdn {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

struct SharedRangeState {
    routes: HashMap<String, RouteAction>,
    rate_limit_every_n: Option<u64>,
    req_counter: AtomicU64,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    path_hits: Arc<Mutex<HashMap<String, u64>>>,
    range_hits: RangeHitsMap,
}

pub async fn start_range_cdn(config: RangeCdnConfig) -> Result<RangeCdn, BoxErr> {
    let (ca_cert_der, leaf_cert_der, leaf_key_der) = generate_tls_materials()?;
    let tls_acceptor = build_tls_acceptor(leaf_cert_der, leaf_key_der)?;

    let requests = Arc::new(Mutex::new(Vec::new()));
    let path_hits = Arc::new(Mutex::new(HashMap::new()));
    let range_hits = Arc::new(Mutex::new(HashMap::new()));

    let state = Arc::new(SharedRangeState {
        routes: config.routes,
        rate_limit_every_n: config.rate_limit_every_n,
        req_counter: AtomicU64::new(0),
        requests: Arc::clone(&requests),
        path_hits: Arc::clone(&path_hits),
        range_hits: Arc::clone(&range_hits),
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
                        let svc = service_fn(move |req| handle_range_request(Arc::clone(&st), req));
                        let _ = builder.serve_connection(io, svc).await;
                    });
                }
            }
        }
    });

    Ok(RangeCdn {
        addr,
        ca_cert_der,
        requests,
        path_hits,
        range_hits,
        shutdown_tx: Some(shutdown_tx),
    })
}

async fn handle_range_request(
    state: Arc<SharedRangeState>,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let path = req.uri().path().to_string();
    let hdr = |name: &str| {
        req.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    let range_hdr = hdr("range");
    state.requests.lock().await.push(RecordedRequest {
        path: path.clone(),
        range: range_hdr.clone(),
        authorization: hdr("authorization"),
        cookie: hdr("cookie"),
        user_agent: hdr("user-agent"),
    });

    let count = state.req_counter.fetch_add(1, Ordering::Relaxed) + 1;
    if let Some(every_n) = state.rate_limit_every_n {
        if every_n > 0 && count.is_multiple_of(every_n) {
            return Ok(Response::builder()
                .status(StatusCode::TOO_MANY_REQUESTS)
                .header("Retry-After", "1")
                .header("Content-Length", "12")
                .body(Full::new(Bytes::from_static(b"rate limited")))
                .unwrap_or_else(|_| Response::new(Full::new(Bytes::new()))));
        }
    }

    *state
        .path_hits
        .lock()
        .await
        .entry(path.clone())
        .or_insert(0) += 1;
    *state
        .range_hits
        .lock()
        .await
        .entry((path.clone(), range_hdr.clone()))
        .or_insert(0) += 1;

    match state.routes.get(&path) {
        Some(RouteAction::Redirect(loc)) => Ok(Response::builder()
            .status(StatusCode::FOUND)
            .header("Location", loc.as_str())
            .header("Content-Length", "0")
            .body(Full::new(Bytes::new()))
            .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))),
        Some(RouteAction::Bytes {
            data,
            support_range,
            delay_ms,
        }) => {
            if *delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(*delay_ms)).await;
            }
            if *support_range {
                if let Some(ref r_str) = range_hdr {
                    if let Some((start, end)) = parse_req_range(r_str, data.len()) {
                        let slice = Bytes::copy_from_slice(&data[start..=end]);
                        let len = slice.len();
                        let cr = format!("bytes {start}-{end}/{}", data.len());
                        return Ok(Response::builder()
                            .status(StatusCode::PARTIAL_CONTENT)
                            .header("Accept-Ranges", "bytes")
                            .header("Content-Range", cr)
                            .header("Content-Length", len.to_string())
                            .body(Full::new(slice))
                            .unwrap_or_else(|_| Response::new(Full::new(Bytes::new()))));
                    }
                    return Ok(Response::builder()
                        .status(StatusCode::RANGE_NOT_SATISFIABLE)
                        .header("Content-Range", format!("bytes */{}", data.len()))
                        .body(Full::new(Bytes::new()))
                        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new()))));
                }
            }
            let len = data.len();
            Ok(Response::builder()
                .status(StatusCode::OK)
                .header("Content-Length", len.to_string())
                .body(Full::new(Bytes::copy_from_slice(data)))
                .unwrap_or_else(|_| Response::new(Full::new(Bytes::new()))))
        }
        None => Ok(Response::builder()
            .status(StatusCode::NOT_FOUND)
            .header("Content-Length", "9")
            .body(Full::new(Bytes::from_static(b"not found")))
            .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))),
    }
}

fn parse_req_range(header: &str, total: usize) -> Option<(usize, usize)> {
    let spec = header.trim().strip_prefix("bytes=")?;
    let (s, e) = spec.split_once('-')?;
    let start = s.trim().parse::<usize>().ok()?;
    if start >= total || total == 0 {
        return None;
    }
    let end = if e.trim().is_empty() {
        total - 1
    } else {
        e.trim().parse::<usize>().ok()?.min(total - 1)
    };
    (end >= start).then_some((start, end))
}

fn generate_tls_materials(
) -> Result<(Vec<u8>, CertificateDer<'static>, PrivateKeyDer<'static>), BoxErr> {
    let mut ca_params = CertificateParams::new(Vec::<String>::new())?;
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "Vela Range Test CA");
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
