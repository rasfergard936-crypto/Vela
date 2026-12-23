mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use vela_core::media_select::{ResolvedMedia, SelectedStreamPlan};
use vela_core::path::SanitizedFilename;
use vela_core::state::JobState;
use vela_core::types::{EngineKind, FormatProfile, OutputContainer, TransferOptions};
use vela_core::url::SafeHttpUrl;
use vela_engine::http_client::HttpClientConfig;
use vela_engine::pipeline::{execute_job_pipeline, JobProgressEvent, PipelineContext};
use vela_engine::rate_control::StopSignal;
use vela_engine::resolver::resolve_media_url;
use vela_store::models::NewJobRecord;
use vela_store::Store;
use vela_tools::paths::ToolPaths;
use vela_tools::win_job::ProcessJob;

use common::mock_cdn::{start_mock_cdn, MockCdnConfig};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_engine_fb_{label}_{nanos}"));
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

async fn start_routes_cdn(
    extra_routes: HashMap<String, Vec<u8>>,
) -> Result<common::mock_cdn::MockHttp2Cdn, Box<dyn std::error::Error + Send + Sync>> {
    start_mock_cdn(MockCdnConfig {
        hard_rps_limit: 50,
        reset_every_n_segment_requests: None,
        video_segment_sizes: Vec::new(),
        audio_segment_sizes: Vec::new(),
        extra_routes,
    })
    .await
}

#[tokio::test]
async fn resolve_media_url_handles_direct_mp4_and_hls_headlessly() {
    let paths = ToolPaths::default_local_appdata().expect("tool paths");
    let job_obj = ProcessJob::new().expect("job obj");
    let mut routes = HashMap::new();
    routes.insert(
        "/hls/stream.m3u8".to_string(),
        b"#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:1.0,\n/hls/seg0.ts\n#EXT-X-ENDLIST\n".to_vec(),
    );
    let cdn = start_routes_cdn(routes).await.expect("mock cdn");
    let http_cfg = HttpClientConfig {
        extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
        ..HttpClientConfig::default()
    };

    let mp4_url =
        SafeHttpUrl::parse(&format!("{}/video/sample.mp4", cdn.base_url())).expect("mp4 url");
    let mp4_res = resolve_media_url(&mp4_url, &paths, &job_obj, http_cfg.clone())
        .await
        .expect("resolve mp4");
    assert_eq!(mp4_res.engine_kind, EngineKind::NativeDirect);
    assert_eq!(mp4_res.title, "sample");

    let hls_url =
        SafeHttpUrl::parse(&format!("{}/hls/stream.m3u8", cdn.base_url())).expect("hls url");
    let hls_res = resolve_media_url(&hls_url, &paths, &job_obj, http_cfg)
        .await
        .expect("resolve hls");
    assert_eq!(hls_res.engine_kind, EngineKind::NativeHls);
    assert_eq!(hls_res.title, "stream");
}

#[tokio::test]
async fn silent_video_via_ytdlp_fallback_completes_without_being_deleted() {
    let paths = ToolPaths::default_local_appdata().expect("tool paths");
    let temp = TempDirGuard::new("silent_fb").expect("temp");
    let gen = temp.path().join("gen");
    let out_dir = temp.path().join("out");
    std::fs::create_dir_all(&gen).expect("gen");
    std::fs::create_dir_all(&out_dir).expect("out");

    let silent_mp4 = gen.join("silent.mp4");
    assert!(Command::new(&paths.ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=160x120:r=24:d=2",
            "-an",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
        ])
        .arg(&silent_mp4)
        .status()
        .expect("ffmpeg silent")
        .success());
    let body = std::fs::read(&silent_mp4).expect("read silent");

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let b = body.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let is_head = String::from_utf8_lossy(&buf[..n]).starts_with("HEAD ");
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    b.len()
                );
                let _ = sock.write_all(hdr.as_bytes()).await;
                if !is_head {
                    let _ = sock.write_all(&b).await;
                }
            });
        }
    });

    let url = SafeHttpUrl::parse(&format!("http://127.0.0.1:{}/silent.mp4", addr.port())).unwrap();
    let store = Arc::new(Store::open(&temp.path().join("vela.db")).expect("db"));
    store
        .insert_job(&NewJobRecord {
            id: "silent-fb".to_string(),
            source_url: url.as_str().to_string(),
            title: "SilentClip".to_string(),
            thumbnail_url: None,
            output_dir: out_dir.to_string_lossy().into_owned(),
            format_profile: FormatProfile::Mp4Universal,
            quality_target: "best".to_string(),
            engine_kind: EngineKind::YtdlpFallback,
            duration_sec: Some(2.0),
        })
        .expect("insert");

    let (ev_tx, _ev_rx) = mpsc::channel::<JobProgressEvent>(64);
    let (_stop_tx, stop_rx) = watch::channel(StopSignal::Running);
    execute_job_pipeline(
        PipelineContext {
            job_id: "silent-fb".to_string(),
            media: ResolvedMedia {
                title: "SilentClip".to_string(),
                sanitized_title: SanitizedFilename::from_raw("SilentClip"),
                duration_secs: Some(2.0),
                thumbnail_url: None,
                summary: "Yedek Motor".to_string(),
                engine_kind: EngineKind::YtdlpFallback,
                container: OutputContainer::Mp4,
                format_profile: FormatProfile::Mp4Universal,
                audio_copy_ok: false,
                quality_label: "En İyi".to_string(),
                audio_meta: None,
                subtitles: Vec::new(),
                subtitle_delivery: vela_core::tracks::SubtitleDeliveryMode::Embed,
                plan: SelectedStreamPlan::YtdlpFallback {
                    source_url: url,
                    format_profile: FormatProfile::Mp4Universal,
                    quality_max_height: None,
                    audio_language: None,
                    audio_prefer_original: true,
                    subtitle_langs: Vec::new(),
                    include_auto_subs: false,
                    subtitle_delivery: vela_core::tracks::SubtitleDeliveryMode::Embed,
                },
            },
            output_dir: out_dir,
            store: Arc::clone(&store),
            tools: paths,
            process_job: Arc::new(ProcessJob::new().expect("job")),
            http_config: HttpClientConfig::default(),
            transfer_options: TransferOptions::default(),
            stop_rx,
            initial_progress_pct: 0.0,
            resume_plan: None,
            shared_regulator: None,
            shared_bandwidth_limiter: None,
        },
        ev_tx,
    )
    .await;

    let done = store.get_job("silent-fb").expect("get");
    assert!(
        matches!(done.state, JobState::Completed { .. }),
        "expected silent video to complete, got {:?}",
        done.state
    );
    let out_file = PathBuf::from(done.output_path.expect("output path"));
    assert!(out_file.is_file());
}
