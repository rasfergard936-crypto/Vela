mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot, watch};
use vela_core::error::ErrorCode;
use vela_core::media_select::{ResolvedMedia, SelectedStreamPlan};
use vela_core::path::SanitizedFilename;
use vela_core::state::JobState;
use vela_core::types::{EngineKind, FormatProfile, OutputContainer, SpeedProfile, TransferOptions};
use vela_core::url::SafeHttpUrl;
use vela_core::StreamKind;
use vela_engine::direct_range::DirectRangeConfig;
use vela_engine::direct_stream::{
    download_direct_streams_with_options, DirectStreamOptions, DirectStreamSpec,
};
use vela_engine::error::EngineError;
use vela_engine::hls_downloader::DownloadProgress;
use vela_engine::http_client::HttpClientConfig;
use vela_engine::pipeline::{execute_job_pipeline, JobProgressEvent, PipelineContext};
use vela_engine::preflight::{check_disk_space_against, compute_required_disk_bytes};
use vela_engine::rate_control::{BandwidthLimiter, RegulatorConfig, StopSignal};
use vela_engine::regulator::HostRegulator;
use vela_store::models::NewJobRecord;
use vela_store::Store;
use vela_tools::paths::ToolPaths;
use vela_tools::win_job::ProcessJob;

use common::range_cdn::{start_range_cdn, RangeCdnConfig, RouteAction};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_preflight_{label}_{nanos}"));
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

#[test]
fn speed_profiles_and_disk_preflight_rules_behave_as_specified() {
    let gentle = RegulatorConfig::for_profile(SpeedProfile::Gentle);
    let smart = RegulatorConfig::for_profile(SpeedProfile::Smart);
    let fast = RegulatorConfig::for_profile(SpeedProfile::Fast);

    assert!(gentle.video_max_concurrency < smart.video_max_concurrency);
    assert!(smart.video_max_concurrency < fast.video_max_concurrency);
    assert!(gentle.host_initial_rps < smart.host_initial_rps);
    assert!(smart.host_initial_rps < fast.host_initial_rps);

    let req = compute_required_disk_bytes(Some(100_000_000));
    assert!(req > 200_000_000);
    let err = check_disk_space_against(req - 1, Some(100_000_000)).unwrap_err();
    assert!(matches!(err, EngineError::InsufficientDiskSpace { .. }));
    assert!(check_disk_space_against(req, Some(100_000_000)).is_ok());
}

#[tokio::test]
async fn global_bandwidth_limiter_throttles_transfer_below_ceiling() {
    let payload: Vec<u8> = vec![77u8; 320_000];
    let mut routes = HashMap::new();
    routes.insert(
        "/bw.mp4".to_string(),
        RouteAction::Bytes {
            data: payload.clone(),
            support_range: true,
            delay_ms: 0,
        },
    );
    let cdn = start_range_cdn(RangeCdnConfig {
        routes,
        rate_limit_every_n: None,
    })
    .await
    .expect("cdn");

    let temp = TempDirGuard::new("bw").expect("temp");
    let (prog_tx, _prog_rx) = watch::channel(DownloadProgress::default());
    let (_stop_tx, stop_rx) = watch::channel(StopSignal::Running);

    let limiter = Arc::new(BandwidthLimiter::new(Some(200_000)));
    let started = Instant::now();
    download_direct_streams_with_options(
        &HttpClientConfig {
            extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
            ..HttpClientConfig::default()
        },
        vec![DirectStreamSpec {
            kind: StreamKind::Video,
            url: SafeHttpUrl::parse(&format!("{}/bw.mp4", cdn.base_url())).unwrap(),
            scoped_headers: None,
            output_path: temp.path().join("bw.mp4"),
            expected_bytes: Some(payload.len() as u64),
        }],
        DirectStreamOptions {
            regulator: Arc::new(HostRegulator::new(RegulatorConfig::default())),
            bandwidth_limiter: Some(limiter),
            range_config: DirectRangeConfig {
                video_chunk_bytes: 64_000,
                audio_chunk_bytes: 32_000,
                min_range_bytes: 16_000,
            },
            stop_rx,
            store: None,
            job_id: None,
            work_dir: Some(temp.path().join("work")),
        },
        &prog_tx,
    )
    .await
    .expect("throttled download");

    let elapsed = started.elapsed();
    // 320 KB at 200 KB/s with 1s initial burst ceiling -> at least ~0.45s throttling
    assert!(
        elapsed >= Duration::from_millis(400),
        "expected throttled transfer >= 400ms, got {elapsed:?}"
    );
}

#[tokio::test]
async fn pipeline_executes_ytdlp_fallback_and_verifies_output() {
    let paths = ToolPaths::default_local_appdata().expect("paths");
    let job_obj = Arc::new(ProcessJob::new().expect("job"));
    let temp = TempDirGuard::new("fb_pipe").expect("temp");
    let gen = temp.path().join("gen");
    let out_dir = temp.path().join("out");
    std::fs::create_dir_all(&gen).expect("gen");
    std::fs::create_dir_all(&out_dir).expect("out");

    let sample = gen.join("clip.mp4");
    assert!(Command::new(&paths.ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=yellow:s=320x180:r=24:d=1",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100:duration=1",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-c:a",
            "aac",
        ])
        .arg(&sample)
        .status()
        .expect("ffmpeg")
        .success());
    let body = std::fs::read(&sample).expect("read");

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (sd_tx, mut sd_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut sd_rx => break,
                accepted = listener.accept() => {
                    let Ok((mut sock, _)) = accepted else { continue };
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
            }
        }
    });

    let url = SafeHttpUrl::parse(&format!("http://127.0.0.1:{}/clip.mp4", addr.port())).unwrap();
    let store = Arc::new(Store::open(&temp.path().join("vela.db")).expect("db"));
    store
        .insert_job(&NewJobRecord {
            id: "fb-1".to_string(),
            source_url: url.as_str().to_string(),
            title: "FallbackClip".to_string(),
            thumbnail_url: None,
            output_dir: out_dir.to_string_lossy().into_owned(),
            format_profile: FormatProfile::Mp4Universal,
            quality_target: "best".to_string(),
            engine_kind: EngineKind::YtdlpFallback,
            duration_sec: Some(1.0),
        })
        .expect("insert");

    let media = ResolvedMedia {
        title: "FallbackClip".to_string(),
        sanitized_title: SanitizedFilename::from_raw("FallbackClip"),
        duration_secs: Some(1.0),
        thumbnail_url: None,
        summary: "Yedek Motor".to_string(),
        engine_kind: EngineKind::YtdlpFallback,
        container: OutputContainer::Mp4,
        format_profile: FormatProfile::Mp4Universal,
        audio_copy_ok: false,
        plan: SelectedStreamPlan::YtdlpFallback {
            source_url: url,
            format_profile: FormatProfile::Mp4Universal,
        },
    };

    let (ev_tx, _ev_rx) = mpsc::channel::<JobProgressEvent>(64);
    let (_stop_tx, stop_rx) = watch::channel(StopSignal::Running);
    execute_job_pipeline(
        PipelineContext {
            job_id: "fb-1".to_string(),
            media,
            output_dir: out_dir,
            store: Arc::clone(&store),
            tools: paths,
            process_job: job_obj,
            http_config: HttpClientConfig::default(),
            transfer_options: TransferOptions::default(),
            stop_rx,
            initial_progress_pct: 0.0,
            resume_plan: None,
        },
        ev_tx,
    )
    .await;
    let _ = sd_tx.send(());

    let done = store.get_job("fb-1").expect("get");
    assert!(
        matches!(done.state, JobState::Completed { .. }),
        "expected completed, got {:?}",
        done.state
    );
    assert_ne!(ErrorCode::InsufficientDiskSpace.as_str(), "");
}
