use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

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
use tokio::sync::{oneshot, watch, Mutex};
use tokio_rustls::TlsAcceptor;
use vela_app::pipeline::{execute_job_pipeline, PipelineContext};
use vela_app::state::{allocate_unique_output_path, validate_safe_output_dir, JobProgressEvent};
use vela_core::media_select::{ResolvedMedia, SelectedStreamPlan};
use vela_core::path::SanitizedFilename;
use vela_core::state::JobState;
use vela_core::types::{EngineKind, FormatProfile, OutputContainer};
use vela_core::url::SafeHttpUrl;
use vela_engine::http_client::HttpClientConfig;
use vela_store::models::NewJobRecord;
use vela_store::Store;
use vela_tools::paths::ToolPaths;
use vela_tools::win_job::ProcessJob;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_app_{label}_{nanos}"));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[allow(deprecated)]
async fn start_static_tls_server(
    routes: HashMap<String, Vec<u8>>,
) -> Result<(SocketAddr, Vec<u8>, oneshot::Sender<()>), Box<dyn std::error::Error + Send + Sync>> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut ca_params = CertificateParams::default();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "Vela App Test CA");
    let ca_key = KeyPair::generate()?;
    let ca_cert = ca_params.self_signed(&ca_key)?;
    let ca_der = ca_cert.der().to_vec();

    let mut srv_params = CertificateParams::new(vec!["127.0.0.1".to_string()])?;
    srv_params
        .subject_alt_names
        .push(SanType::IpAddress("127.0.0.1".parse()?));
    let srv_key = KeyPair::generate()?;
    let srv_cert = srv_params.signed_by(&srv_key, &ca_cert, &ca_key)?;

    let mut cfg = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(srv_cert.der().to_vec())],
            PrivateKeyDer::try_from(srv_key.serialize_der())?,
        )?;
    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let acceptor = TlsAcceptor::from(Arc::new(cfg));

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (tx, mut rx) = oneshot::channel();
    let routes = Arc::new(routes);

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut rx => break,
                accepted = listener.accept() => {
                    let Ok((tcp, _)) = accepted else { break };
                    let acc = acceptor.clone();
                    let r = Arc::clone(&routes);
                    tokio::spawn(async move {
                        let Ok(tls) = acc.accept(tcp).await else { return };
                        let svc = service_fn(move |req: Request<Incoming>| {
                            let r = Arc::clone(&r);
                            async move {
                                let path = req.uri().path().to_string();
                                let resp = match r.get(&path) {
                                    Some(bytes) => Response::builder()
                                        .status(StatusCode::OK)
                                        .body(Full::new(Bytes::from(bytes.clone())))
                                        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new()))),
                                    None => Response::builder()
                                        .status(StatusCode::NOT_FOUND)
                                        .body(Full::new(Bytes::new()))
                                        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new()))),
                                };
                                Ok::<_, Infallible>(resp)
                            }
                        });
                        let _ = auto::Builder::new(TokioExecutor::new())
                            .serve_connection(TokioIo::new(tls), svc)
                            .await;
                    });
                }
            }
        }
    });

    Ok((addr, ca_der, tx))
}

#[test]
fn allocates_unique_output_paths_and_rejects_forbidden_dirs() {
    let temp = TempDirGuard::new("paths").expect("temp");
    let p1 = allocate_unique_output_path(temp.path(), &SanitizedFilename::from_raw("Clip"), "mp4");
    assert_eq!(p1, temp.path().join("Clip.mp4"));
    std::fs::write(&p1, b"x").expect("write p1");

    let p2 = allocate_unique_output_path(temp.path(), &SanitizedFilename::from_raw("Clip"), "mp4");
    assert_eq!(p2, temp.path().join("Clip (2).mp4"));

    let local_vela =
        PathBuf::from(std::env::var_os("LOCALAPPDATA").expect("localappdata")).join("Vela");
    assert!(validate_safe_output_dir(&local_vela).is_err());
    assert!(validate_safe_output_dir(temp.path()).is_ok());
}

#[tokio::test]
async fn end_to_end_pipeline_downloads_muxes_verifies_and_persists_completed() {
    let paths = ToolPaths::default_local_appdata().expect("tool paths");
    let temp = TempDirGuard::new("e2e").expect("temp");
    let gen = temp.path().join("gen");
    let out_dir = temp.path().join("out");
    std::fs::create_dir_all(&gen).expect("gen");
    std::fs::create_dir_all(&out_dir).expect("out");

    let mut routes = HashMap::new();
    let v_ts = gen.join("v0.ts");
    let a_ts = gen.join("a0.ts");
    assert!(Command::new(&paths.ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=green:s=320x180:r=24:d=1",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-f",
            "mpegts",
        ])
        .arg(&v_ts)
        .status()
        .expect("ffmpeg v")
        .success());
    assert!(Command::new(&paths.ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100:duration=1",
            "-c:a",
            "aac",
            "-f",
            "mpegts",
        ])
        .arg(&a_ts)
        .status()
        .expect("ffmpeg a")
        .success());

    routes.insert("/v0.ts".to_string(), std::fs::read(&v_ts).expect("read v"));
    routes.insert("/a0.ts".to_string(), std::fs::read(&a_ts).expect("read a"));
    routes.insert(
        "/v.m3u8".to_string(),
        b"#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:1.0,\n/v0.ts\n#EXT-X-ENDLIST\n".to_vec(),
    );
    routes.insert(
        "/a.m3u8".to_string(),
        b"#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:1.0,\n/a0.ts\n#EXT-X-ENDLIST\n".to_vec(),
    );
    routes.insert(
        "/master.m3u8".to_string(),
        b"#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a0\",NAME=\"Main\",DEFAULT=YES,URI=\"/a.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=320x180,AUDIO=\"a0\"\n/v.m3u8\n".to_vec(),
    );

    let (addr, ca_der, shutdown_tx) = start_static_tls_server(routes).await.expect("tls server");
    let master_url =
        SafeHttpUrl::parse(&format!("https://127.0.0.1:{}/master.m3u8", addr.port())).expect("url");

    let store = Arc::new(Store::open(&temp.path().join("vela.db")).expect("db"));
    let job_obj = Arc::new(ProcessJob::new().expect("job obj"));
    let job_id = "e2e-job-1".to_string();

    store
        .insert_job(&NewJobRecord {
            id: job_id.clone(),
            source_url: master_url.as_str().to_string(),
            title: "E2E Test".to_string(),
            thumbnail_url: None,
            output_dir: out_dir.to_string_lossy().into_owned(),
            format_profile: FormatProfile::Mp4Universal,
            quality_target: "best".to_string(),
            engine_kind: EngineKind::NativeHls,
            duration_sec: Some(1.0),
        })
        .expect("insert job");

    let media = ResolvedMedia {
        title: "E2E Test".to_string(),
        sanitized_title: SanitizedFilename::from_raw("E2E Test"),
        duration_secs: Some(1.0),
        thumbnail_url: None,
        summary: "320x180 · MP4 · HLS".to_string(),
        engine_kind: EngineKind::NativeHls,
        container: OutputContainer::Mp4,
        plan: SelectedStreamPlan::HlsMaster {
            url: master_url,
            headers: Vec::new(),
        },
    };

    let events: Arc<Mutex<Vec<JobProgressEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let events_ref = Arc::clone(&events);
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    execute_job_pipeline(
        PipelineContext {
            job_id: job_id.clone(),
            media,
            output_dir: out_dir.clone(),
            store: Arc::clone(&store),
            tools: paths,
            process_job: job_obj,
            http_config: HttpClientConfig {
                extra_root_certs_der: vec![ca_der],
                ..HttpClientConfig::default()
            },
            cancel_rx,
        },
        move |ev| {
            let events_ref = Arc::clone(&events_ref);
            tokio::spawn(async move {
                events_ref.lock().await.push(ev);
            });
        },
    )
    .await;

    let final_job = store.get_job(&job_id).expect("get job");
    assert!(matches!(final_job.state, JobState::Completed { .. }));
    assert!((final_job.progress_pct - 100.0).abs() < 0.01);
    let final_file = PathBuf::from(final_job.output_path.expect("output path"));
    assert!(final_file.is_file());
    assert!(!out_dir.join(format!(".vela_tmp_{job_id}")).exists());

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let recorded = events.lock().await;
    let mut prev = 0.0_f64;
    for ev in recorded.iter() {
        assert!(
            ev.percent + f64::EPSILON >= prev,
            "backward jump: {prev} -> {}",
            ev.percent
        );
        prev = ev.percent;
    }

    let _ = shutdown_tx.send(());
}
