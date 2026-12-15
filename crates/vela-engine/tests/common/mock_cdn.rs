#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::{Request, Response, StatusCode};
use hyper::body::{Body, Frame, Incoming};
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

pub struct MockCdnConfig {
    pub hard_rps_limit: usize,
    pub reset_every_n_segment_requests: Option<usize>,
    pub video_segment_sizes: Vec<usize>,
    pub audio_segment_sizes: Vec<usize>,
    pub extra_routes: HashMap<String, Vec<u8>>,
}

#[allow(dead_code)]
pub struct MockHttp2Cdn {
    pub addr: SocketAddr,
    pub ca_cert_der: Vec<u8>,
    pub total_requests: Arc<AtomicU64>,
    pub rate_limited_responses: Arc<AtomicU64>,
    pub simulated_resets: Arc<AtomicU64>,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl MockHttp2Cdn {
    pub fn base_url(&self) -> String {
        format!("https://127.0.0.1:{}", self.addr.port())
    }
}

impl Drop for MockHttp2Cdn {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

struct SharedState {
    config: MockCdnConfig,
    base_pattern: Vec<u8>,
    master_m3u8: Bytes,
    video_m3u8: Bytes,
    audio_m3u8: Bytes,
    timestamps: Mutex<VecDeque<Instant>>,
    segment_req_counter: AtomicU64,
    total_requests: Arc<AtomicU64>,
    rate_limited_responses: Arc<AtomicU64>,
    simulated_resets: Arc<AtomicU64>,
}

struct MockBody {
    chunks: VecDeque<Result<Bytes, std::io::Error>>,
}

impl MockBody {
    fn full(bytes: Bytes) -> Self {
        let mut chunks = VecDeque::new();
        chunks.push_back(Ok(bytes));
        Self { chunks }
    }

    fn reset_after_partial(partial: Bytes) -> Self {
        let mut chunks = VecDeque::new();
        chunks.push_back(Ok(partial));
        chunks.push_back(Err(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "simulated CDN stream reset",
        )));
        Self { chunks }
    }
}

impl Body for MockBody {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        match self.chunks.pop_front() {
            Some(Ok(b)) => Poll::Ready(Some(Ok(Frame::data(b)))),
            Some(Err(e)) => Poll::Ready(Some(Err(e))),
            None => Poll::Ready(None),
        }
    }
}

#[allow(dead_code)]
pub fn expected_segment_markers(kind_tag: u8, idx: usize) -> ([u8; 8], [u8; 8]) {
    let n = (idx as u32).to_be_bytes();
    let head = [b'V', b'L', kind_tag, n[0], n[1], n[2], n[3], 0xAA];
    let tail = [b'E', b'N', kind_tag, n[0], n[1], n[2], n[3], 0x55];
    (head, tail)
}

fn build_segment_payload(base_pattern: &[u8], size: usize, kind_tag: u8, idx: usize) -> Bytes {
    let mut buf = base_pattern[..size].to_vec();
    let (head, tail) = expected_segment_markers(kind_tag, idx);
    buf[..8].copy_from_slice(&head);
    buf[size - 8..size].copy_from_slice(&tail);
    Bytes::from(buf)
}

fn build_playlists(video_count: usize, audio_count: usize) -> (Bytes, Bytes, Bytes) {
    // Deliberately omit CODECS attribute on #EXT-X-STREAM-INF to test CODECS-missing HLS pairing.
    let master = "\
#EXTM3U
#EXT-X-VERSION:4
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud0\",NAME=\"Main\",DEFAULT=YES,URI=\"/audio.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=5000000,RESOLUTION=1920x1080,AUDIO=\"aud0\"
/video.m3u8
";
    let mut video = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:0\n");
    for i in 0..video_count {
        video.push_str(&format!("#EXTINF:4.0,\n/video/seg_{i}.ts\n"));
    }
    video.push_str("#EXT-X-ENDLIST\n");

    let mut audio = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:0\n");
    for i in 0..audio_count {
        audio.push_str(&format!("#EXTINF:4.0,\n/audio/seg_{i}.ts\n"));
    }
    audio.push_str("#EXT-X-ENDLIST\n");

    (Bytes::from(master), Bytes::from(video), Bytes::from(audio))
}

fn generate_tls_materials(
) -> Result<(Vec<u8>, CertificateDer<'static>, PrivateKeyDer<'static>), BoxErr> {
    let mut ca_params = CertificateParams::new(Vec::<String>::new())?;
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "Vela Test Root CA");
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

pub async fn start_mock_cdn(config: MockCdnConfig) -> Result<MockHttp2Cdn, BoxErr> {
    let (ca_cert_der, leaf_cert_der, leaf_key_der) = generate_tls_materials()?;
    let tls_acceptor = build_tls_acceptor(leaf_cert_der, leaf_key_der)?;

    let max_size = config
        .video_segment_sizes
        .iter()
        .chain(config.audio_segment_sizes.iter())
        .copied()
        .max()
        .unwrap_or(64)
        .max(64);
    let base_pattern: Vec<u8> = (0..max_size).map(|i| ((i * 31 + 7) % 251) as u8).collect();
    let (master_m3u8, video_m3u8, audio_m3u8) = build_playlists(
        config.video_segment_sizes.len(),
        config.audio_segment_sizes.len(),
    );

    let total_requests = Arc::new(AtomicU64::new(0));
    let rate_limited_responses = Arc::new(AtomicU64::new(0));
    let simulated_resets = Arc::new(AtomicU64::new(0));

    let state = Arc::new(SharedState {
        config,
        base_pattern,
        master_m3u8,
        video_m3u8,
        audio_m3u8,
        timestamps: Mutex::new(VecDeque::new()),
        segment_req_counter: AtomicU64::new(0),
        total_requests: Arc::clone(&total_requests),
        rate_limited_responses: Arc::clone(&rate_limited_responses),
        simulated_resets: Arc::clone(&simulated_resets),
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
                        let svc = service_fn(move |req| handle_request(Arc::clone(&st), req));
                        let _ = builder.serve_connection(io, svc).await;
                    });
                }
            }
        }
    });

    Ok(MockHttp2Cdn {
        addr,
        ca_cert_der,
        total_requests,
        rate_limited_responses,
        simulated_resets,
        shutdown_tx: Some(shutdown_tx),
    })
}

async fn handle_request(
    state: Arc<SharedState>,
    req: Request<Incoming>,
) -> Result<Response<MockBody>, Infallible> {
    state.total_requests.fetch_add(1, Ordering::Relaxed);
    let path = req.uri().path().to_string();

    if state.config.hard_rps_limit > 0 {
        let now = Instant::now();
        let mut ts = state.timestamps.lock().await;
        while let Some(&front) = ts.front() {
            if now.duration_since(front) >= Duration::from_secs(1) {
                ts.pop_front();
            } else {
                break;
            }
        }
        if ts.len() >= state.config.hard_rps_limit {
            state.rate_limited_responses.fetch_add(1, Ordering::Relaxed);
            return Ok(build_resp(
                StatusCode::TOO_MANY_REQUESTS,
                Some(("Retry-After", "2")),
                MockBody::full(Bytes::from_static(b"rate limited")),
                None,
            ));
        }
        ts.push_back(now);
    }

    if path == "/master.m3u8" {
        return Ok(build_resp(
            StatusCode::OK,
            None,
            MockBody::full(state.master_m3u8.clone()),
            Some(state.master_m3u8.len()),
        ));
    }
    if path == "/video.m3u8" {
        return Ok(build_resp(
            StatusCode::OK,
            None,
            MockBody::full(state.video_m3u8.clone()),
            Some(state.video_m3u8.len()),
        ));
    }
    if path == "/audio.m3u8" {
        return Ok(build_resp(
            StatusCode::OK,
            None,
            MockBody::full(state.audio_m3u8.clone()),
            Some(state.audio_m3u8.len()),
        ));
    }
    if let Some(bytes) = state.config.extra_routes.get(&path) {
        let b = Bytes::from(bytes.clone());
        let len = b.len();
        return Ok(build_resp(
            StatusCode::OK,
            None,
            MockBody::full(b),
            Some(len),
        ));
    }

    if let Some((kind_tag, idx, size)) = resolve_segment_route(&state, &path) {
        let seg_req = state.segment_req_counter.fetch_add(1, Ordering::Relaxed) + 1;
        if let Some(every_n) = state.config.reset_every_n_segment_requests {
            if every_n > 0 && seg_req.is_multiple_of(every_n as u64) {
                state.simulated_resets.fetch_add(1, Ordering::Relaxed);
                return Ok(build_resp(
                    StatusCode::OK,
                    None,
                    MockBody::reset_after_partial(Bytes::from_static(b"partial-chunk")),
                    Some(size),
                ));
            }
        }
        let payload = build_segment_payload(&state.base_pattern, size, kind_tag, idx);
        return Ok(build_resp(
            StatusCode::OK,
            None,
            MockBody::full(payload),
            Some(size),
        ));
    }

    Ok(build_resp(
        StatusCode::NOT_FOUND,
        None,
        MockBody::full(Bytes::from_static(b"not found")),
        None,
    ))
}

fn resolve_segment_route(state: &SharedState, path: &str) -> Option<(u8, usize, usize)> {
    if let Some(rest) = path.strip_prefix("/video/seg_") {
        let idx = rest.strip_suffix(".ts")?.parse::<usize>().ok()?;
        let size = *state.config.video_segment_sizes.get(idx)?;
        return Some((b'V', idx, size));
    }
    if let Some(rest) = path.strip_prefix("/audio/seg_") {
        let idx = rest.strip_suffix(".ts")?.parse::<usize>().ok()?;
        let size = *state.config.audio_segment_sizes.get(idx)?;
        return Some((b'A', idx, size));
    }
    None
}

fn build_resp(
    status: StatusCode,
    extra_header: Option<(&str, &str)>,
    body: MockBody,
    content_length: Option<usize>,
) -> Response<MockBody> {
    let mut builder = Response::builder().status(status);
    if let Some((k, v)) = extra_header {
        builder = builder.header(k, v);
    }
    if let Some(len) = content_length {
        builder = builder.header("Content-Length", len.to_string());
    }
    builder.body(body).unwrap_or_else(|_| {
        Response::new(MockBody::full(Bytes::from_static(b"response build error")))
    })
}
