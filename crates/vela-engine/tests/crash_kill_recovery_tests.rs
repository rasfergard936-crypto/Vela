mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, watch};
use vela_core::media_select::{ResolvedMedia, SelectedStreamPlan};
use vela_core::path::SanitizedFilename;
use vela_core::state::JobState;
use vela_core::types::{EngineKind, FormatProfile, OutputContainer, TransferOptions};
use vela_core::url::SafeHttpUrl;
use vela_engine::http_client::HttpClientConfig;
use vela_engine::pipeline::{
    execute_job_pipeline, resume_job_pipeline, JobProgressEvent, PipelineContext,
};
use vela_engine::rate_control::StopSignal;
use vela_engine::recovery::recover_interrupted_jobs;
use vela_store::models::NewJobRecord;
use vela_store::Store;
use vela_tools::paths::ToolPaths;
use vela_tools::verifier::{verify_media_fast, VerifyExpectation};
use vela_tools::win_job::ProcessJob;

use common::hls_fixture::{collect_done_segment_paths, generate_hls_routes};
use common::range_cdn::{start_range_cdn, RangeCdnConfig};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_crash_{label}_{nanos}"));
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

#[tokio::test]
async fn crash_recovery_after_real_process_kill_and_restart_skips_completed_segments() {
    let paths = ToolPaths::default_data_dir().expect("paths");
    let temp = TempDirGuard::new("kill").expect("temp");
    let gen = temp.path().join("gen");
    let out_dir = temp.path().join("out");
    std::fs::create_dir_all(&gen).expect("gen");
    std::fs::create_dir_all(&out_dir).expect("out");

    let routes = generate_hls_routes(&paths.ffmpeg, &gen, 24, 55).expect("hls routes");
    let cdn = start_range_cdn(RangeCdnConfig {
        routes,
        rate_limit_every_n: None,
    })
    .await
    .expect("cdn");

    let db_path = temp.path().join("vela.db");
    let master_url = format!("{}/hls/master.m3u8", cdn.base_url());
    let ca_hex: String = cdn.ca_cert_der.iter().map(|b| format!("{b:02x}")).collect();

    let exe = std::env::current_exe().expect("current exe");
    let mut child = Command::new(exe)
        .args(["--exact", "crash_recovery_child_worker", "--nocapture"])
        .env("VELA_CRASH_DB", &db_path)
        .env("VELA_CRASH_OUT", &out_dir)
        .env("VELA_CRASH_URL", &master_url)
        .env("VELA_CRASH_CA_HEX", &ca_hex)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn crash worker");

    let deadline = Instant::now() + Duration::from_secs(15);
    let mut done_before = Vec::new();
    while Instant::now() < deadline {
        if db_path.is_file() {
            if let Ok(st) = Store::open(&db_path) {
                let done = collect_done_segment_paths(&st, "crash-job-1");
                if done.len() >= 8 {
                    done_before = done;
                    break;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(
        done_before.len() >= 8,
        "child worker did not reach 8 done segments before timeout"
    );

    child.kill().expect("kill child process");
    let _ = child.wait();
    let store = Arc::new(Store::open(&db_path).expect("reopen db"));
    let done_before = collect_done_segment_paths(&store, "crash-job-1");
    let hits_before = cdn.path_hits_snapshot().await;

    let recovered = recover_interrupted_jobs(&store).expect("recover");
    assert_eq!(recovered, vec!["crash-job-1".to_string()]);
    assert_eq!(
        store.get_job("crash-job-1").unwrap().state,
        JobState::Paused
    );

    let job_obj = Arc::new(ProcessJob::new().expect("job"));
    let (ev_tx, _ev_rx) = mpsc::channel::<JobProgressEvent>(128);
    let (_stop_tx, stop_rx) = watch::channel(StopSignal::Running);
    resume_job_pipeline(
        "crash-job-1".to_string(),
        Arc::clone(&store),
        paths.clone(),
        Arc::clone(&job_obj),
        HttpClientConfig {
            extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
            ..HttpClientConfig::default()
        },
        TransferOptions::default(),
        stop_rx,
        ev_tx,
    )
    .await
    .expect("resume after kill");

    let hits_after = cdn.path_hits_snapshot().await;
    for path in &done_before {
        assert_eq!(
            hits_after.get(path),
            hits_before.get(path),
            "segment {path} was re-downloaded after crash kill!"
        );
    }

    let final_job = store.get_job("crash-job-1").expect("final job");
    assert!(matches!(final_job.state, JobState::Completed { .. }));
    let out_file = PathBuf::from(final_job.output_path.expect("out path"));
    assert!(verify_media_fast(
        &paths.ffprobe,
        &job_obj,
        &out_file,
        VerifyExpectation {
            expect_video: true,
            expect_audio: true,
            expected_duration_secs: None,
            ..VerifyExpectation::default()
        },
    )
    .await
    .is_ok());
}

#[tokio::test]
async fn crash_recovery_child_worker() {
    let Ok(db_raw) = std::env::var("VELA_CRASH_DB") else {
        return;
    };
    let out_dir = PathBuf::from(std::env::var("VELA_CRASH_OUT").expect("out"));
    let url_raw = std::env::var("VELA_CRASH_URL").expect("url");
    let ca_hex = std::env::var("VELA_CRASH_CA_HEX").expect("ca hex");
    let ca_der: Vec<u8> = (0..ca_hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&ca_hex[i..i + 2], 16).expect("hex"))
        .collect();

    let paths = ToolPaths::default_data_dir().expect("paths");
    let store = Arc::new(Store::open(Path::new(&db_raw)).expect("db"));
    let job_obj = Arc::new(ProcessJob::new().expect("job"));
    let master_url = SafeHttpUrl::parse(&url_raw).expect("url");

    store
        .insert_job(&NewJobRecord {
            id: "crash-job-1".to_string(),
            source_url: master_url.as_str().to_string(),
            title: "CrashTest".to_string(),
            thumbnail_url: None,
            output_dir: out_dir.to_string_lossy().into_owned(),
            format_profile: FormatProfile::Mp4Universal,
            quality_target: "best".to_string(),
            engine_kind: EngineKind::NativeHls,
            duration_sec: Some(12.0),
        })
        .expect("insert");

    let media = ResolvedMedia {
        title: "CrashTest".to_string(),
        sanitized_title: SanitizedFilename::from_raw("CrashTest"),
        duration_secs: Some(12.0),
        thumbnail_url: None,
        summary: "HLS".to_string(),
        engine_kind: EngineKind::NativeHls,
        container: OutputContainer::Mp4,
        format_profile: FormatProfile::Mp4Universal,
        audio_copy_ok: false,
        quality_label: "En İyi".to_string(),
        audio_meta: None,
        subtitles: Vec::new(),
        subtitle_delivery: vela_core::tracks::SubtitleDeliveryMode::Embed,
        plan: SelectedStreamPlan::HlsMaster {
            url: master_url,
            headers: Vec::new(),
        },
    };

    let (ev_tx, _ev_rx) = mpsc::channel::<JobProgressEvent>(128);
    let (_stop_tx, stop_rx) = watch::channel(StopSignal::Running);
    execute_job_pipeline(
        PipelineContext {
            job_id: "crash-job-1".to_string(),
            media,
            output_dir: out_dir,
            store,
            tools: paths,
            process_job: job_obj,
            http_config: HttpClientConfig {
                extra_root_certs_der: vec![ca_der],
                ..HttpClientConfig::default()
            },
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
}
