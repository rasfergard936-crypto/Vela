mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use tokio::sync::{mpsc, watch};
use vela_core::media_select::{ResolvedMedia, SelectedStreamPlan};
use vela_core::path::SanitizedFilename;
use vela_core::state::JobState;
use vela_core::types::{EngineKind, FormatProfile, OutputContainer, TransferOptions};
use vela_core::url::SafeHttpUrl;
use vela_engine::http_client::HttpClientConfig;
use vela_engine::output_path::{allocate_unique_output_path, validate_safe_output_dir};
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
        let dir = std::env::temp_dir().join(format!("vela_engine_{label}_{nanos}"));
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
async fn headless_hls_pipeline_emits_real_bytes_muxes_verifies_and_persists() {
    let paths = ToolPaths::default_local_appdata().expect("tool paths");
    let temp = TempDirGuard::new("e2e_hls").expect("temp");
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

    routes.insert(
        "/hls/v0.ts".to_string(),
        std::fs::read(&v_ts).expect("read v"),
    );
    routes.insert(
        "/hls/a0.ts".to_string(),
        std::fs::read(&a_ts).expect("read a"),
    );
    routes.insert(
        "/hls/v.m3u8".to_string(),
        b"#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:1.0,\n/hls/v0.ts\n#EXT-X-ENDLIST\n".to_vec(),
    );
    routes.insert(
        "/hls/a.m3u8".to_string(),
        b"#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:1.0,\n/hls/a0.ts\n#EXT-X-ENDLIST\n".to_vec(),
    );
    routes.insert(
        "/hls/master.m3u8".to_string(),
        b"#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a0\",NAME=\"Main\",DEFAULT=YES,URI=\"/hls/a.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=320x180,AUDIO=\"a0\"\n/hls/v.m3u8\n".to_vec(),
    );

    let cdn = start_routes_cdn(routes).await.expect("mock cdn");
    let master_url =
        SafeHttpUrl::parse(&format!("{}/hls/master.m3u8", cdn.base_url())).expect("url");

    let store = Arc::new(Store::open(&temp.path().join("vela.db")).expect("db"));
    let job_obj = Arc::new(ProcessJob::new().expect("job obj"));
    let job_id = "e2e-hls-1".to_string();

    store
        .insert_job(&NewJobRecord {
            id: job_id.clone(),
            source_url: master_url.as_str().to_string(),
            title: "E2E HLS Test".to_string(),
            thumbnail_url: None,
            output_dir: out_dir.to_string_lossy().into_owned(),
            format_profile: FormatProfile::Mp4Universal,
            quality_target: "best".to_string(),
            engine_kind: EngineKind::NativeHls,
            duration_sec: Some(1.0),
        })
        .expect("insert job");

    let media = ResolvedMedia {
        title: "E2E HLS Test".to_string(),
        sanitized_title: SanitizedFilename::from_raw("E2E HLS Test"),
        duration_secs: Some(1.0),
        thumbnail_url: None,
        summary: "320x180 · MP4 · HLS".to_string(),
        engine_kind: EngineKind::NativeHls,
        container: OutputContainer::Mp4,
        format_profile: FormatProfile::Mp4Universal,
        audio_copy_ok: false,
        plan: SelectedStreamPlan::HlsMaster {
            url: master_url,
            headers: Vec::new(),
        },
    };

    let (event_tx, mut event_rx) = mpsc::channel::<JobProgressEvent>(128);
    let (_stop_tx, stop_rx) = watch::channel(StopSignal::Running);

    execute_job_pipeline(
        PipelineContext {
            job_id: job_id.clone(),
            media,
            output_dir: out_dir.clone(),
            store: Arc::clone(&store),
            tools: paths,
            process_job: job_obj,
            http_config: HttpClientConfig {
                extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
                ..HttpClientConfig::default()
            },
            transfer_options: TransferOptions::default(),
            stop_rx,
            initial_progress_pct: 0.0,
            resume_plan: None,
        },
        event_tx,
    )
    .await;

    let mut recorded = Vec::new();
    while let Some(ev) = event_rx.recv().await {
        recorded.push(ev);
    }

    let final_job = store.get_job(&job_id).expect("get job");
    assert!(matches!(final_job.state, JobState::Completed { .. }));
    assert!((final_job.progress_pct - 100.0).abs() < 0.01);
    let final_file = PathBuf::from(final_job.output_path.expect("output path"));
    assert!(final_file.is_file());
    let final_len = std::fs::metadata(&final_file).expect("meta").len();
    assert_eq!(final_job.downloaded_bytes, final_len);
    assert!(!out_dir.join(format!(".vela_tmp_{job_id}")).exists());

    assert!(recorded
        .iter()
        .any(|ev| ev.state == "downloading" && ev.downloaded_bytes > 0));
    let mut prev = 0.0_f64;
    for ev in &recorded {
        assert_eq!(ev.engine_kind, EngineKind::NativeHls);
        assert_eq!(ev.format_profile, FormatProfile::Mp4Universal);
        assert_eq!(ev.output_dir, out_dir.to_string_lossy().as_ref());
        assert!(
            ev.percent + f64::EPSILON >= prev,
            "backward jump: {prev} -> {}",
            ev.percent
        );
        prev = ev.percent;
    }
    let last_ev = recorded.last().expect("final event");
    assert_eq!(last_ev.state, "completed");
    assert_eq!(last_ev.eta_secs, None);
    assert!(last_ev.video_total >= 1);
    assert_eq!(last_ev.video_done, last_ev.video_total);
}

#[tokio::test]
async fn headless_direct_pipeline_emits_downloaded_and_total_bytes_est() {
    let paths = ToolPaths::default_local_appdata().expect("tool paths");
    let temp = TempDirGuard::new("e2e_direct").expect("temp");
    let gen = temp.path().join("gen");
    let out_dir = temp.path().join("out");
    std::fs::create_dir_all(&gen).expect("gen");
    std::fs::create_dir_all(&out_dir).expect("out");

    let raw_mp4 = gen.join("clip.mp4");
    assert!(Command::new(&paths.ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=320x180:r=24:d=1",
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
        .arg(&raw_mp4)
        .status()
        .expect("ffmpeg direct")
        .success());

    let mp4_bytes = std::fs::read(&raw_mp4).expect("read mp4");
    let mp4_len = mp4_bytes.len() as u64;
    let mut routes = HashMap::new();
    routes.insert("/clip.mp4".to_string(), mp4_bytes);

    let cdn = start_routes_cdn(routes).await.expect("mock cdn");
    let direct_url = SafeHttpUrl::parse(&format!("{}/clip.mp4", cdn.base_url())).expect("url");

    let store = Arc::new(Store::open(&temp.path().join("vela.db")).expect("db"));
    let job_obj = Arc::new(ProcessJob::new().expect("job obj"));
    let job_id = "e2e-direct-1".to_string();

    store
        .insert_job(&NewJobRecord {
            id: job_id.clone(),
            source_url: direct_url.as_str().to_string(),
            title: "Direct Clip".to_string(),
            thumbnail_url: None,
            output_dir: out_dir.to_string_lossy().into_owned(),
            format_profile: FormatProfile::Mp4Universal,
            quality_target: "best".to_string(),
            engine_kind: EngineKind::NativeDirect,
            duration_sec: Some(1.0),
        })
        .expect("insert job");

    let media = ResolvedMedia {
        title: "Direct Clip".to_string(),
        sanitized_title: SanitizedFilename::from_raw("Direct Clip"),
        duration_secs: Some(1.0),
        thumbnail_url: None,
        summary: "Doğrudan · MP4 · HTTPS".to_string(),
        engine_kind: EngineKind::NativeDirect,
        container: OutputContainer::Mp4,
        format_profile: FormatProfile::Mp4Universal,
        audio_copy_ok: false,
        plan: SelectedStreamPlan::DirectSeparate {
            video_url: direct_url,
            audio_url: None,
            video_headers: Vec::new(),
            audio_headers: Vec::new(),
            expected_video_bytes: None,
            expected_audio_bytes: None,
        },
    };

    let (event_tx, mut event_rx) = mpsc::channel::<JobProgressEvent>(128);
    let (_stop_tx, stop_rx) = watch::channel(StopSignal::Running);

    execute_job_pipeline(
        PipelineContext {
            job_id: job_id.clone(),
            media,
            output_dir: out_dir.clone(),
            store: Arc::clone(&store),
            tools: paths,
            process_job: job_obj,
            http_config: HttpClientConfig {
                extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
                ..HttpClientConfig::default()
            },
            transfer_options: TransferOptions::default(),
            stop_rx,
            initial_progress_pct: 0.0,
            resume_plan: None,
        },
        event_tx,
    )
    .await;

    let mut recorded = Vec::new();
    while let Some(ev) = event_rx.recv().await {
        recorded.push(ev);
    }

    let final_job = store.get_job(&job_id).expect("get job");
    assert!(matches!(final_job.state, JobState::Completed { .. }));
    assert!(recorded
        .iter()
        .all(|ev| ev.engine_kind == EngineKind::NativeDirect));
    assert!(recorded.iter().any(|ev| {
        ev.state == "downloading" && ev.downloaded_bytes > 0 && ev.total_bytes_est == Some(mp4_len)
    }));
    let completed_ev = recorded.last().expect("completed event");
    assert_eq!(completed_ev.state, "completed");
    assert_eq!(completed_ev.eta_secs, None);
    assert_eq!(completed_ev.rate_limit_hits, 0);
    assert_eq!(completed_ev.summary, "Doğrudan · MP4 · HTTPS");
    assert_eq!(completed_ev.duration_sec, Some(1.0));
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
