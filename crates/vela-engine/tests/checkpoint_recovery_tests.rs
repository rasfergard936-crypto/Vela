mod common;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, watch, Mutex};
use vela_core::error::ErrorCode;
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
use common::range_cdn::{start_range_cdn, RangeCdnConfig, RouteAction};
use common::strict_cdn::{start_strict_cdn, StrictCdnConfig};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_ckpt_{label}_{nanos}"));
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
async fn hls_pause_and_resume_redownloads_zero_completed_segments() {
    let paths = ToolPaths::default_data_dir().expect("paths");
    let temp = TempDirGuard::new("hls_pause").expect("temp");
    let gen = temp.path().join("gen");
    let out_dir = temp.path().join("out");
    std::fs::create_dir_all(&gen).expect("gen");
    std::fs::create_dir_all(&out_dir).expect("out");

    let routes = generate_hls_routes(&paths.ffmpeg, &gen, 16, 45).expect("hls routes");
    let cdn = start_range_cdn(RangeCdnConfig {
        routes,
        rate_limit_every_n: None,
    })
    .await
    .expect("cdn");

    let store = Arc::new(Store::open(&temp.path().join("vela.db")).expect("db"));
    let job_obj = Arc::new(ProcessJob::new().expect("job"));
    let master_url = SafeHttpUrl::parse(&format!("{}/hls/master.m3u8", cdn.base_url())).unwrap();
    let job_id = "hls-pause-1".to_string();
    store
        .insert_job(&NewJobRecord {
            id: job_id.clone(),
            source_url: master_url.as_str().to_string(),
            title: "PauseHls".to_string(),
            thumbnail_url: None,
            output_dir: out_dir.to_string_lossy().into_owned(),
            format_profile: FormatProfile::Mp4Universal,
            quality_target: "best".to_string(),
            engine_kind: EngineKind::NativeHls,
            duration_sec: Some(8.0),
        })
        .expect("insert");

    let http_cfg = HttpClientConfig {
        extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
        ..HttpClientConfig::default()
    };
    let media = ResolvedMedia {
        title: "PauseHls".to_string(),
        sanitized_title: SanitizedFilename::from_raw("PauseHls"),
        duration_secs: Some(8.0),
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
    let (stop_tx, stop_rx) = watch::channel(StopSignal::Running);
    let st_c = Arc::clone(&store);
    let paths_c = paths.clone();
    let j_obj_c = Arc::clone(&job_obj);
    let http_c = http_cfg.clone();
    let out_c = out_dir.clone();
    let jid_c = job_id.clone();

    let handle = tokio::spawn(async move {
        execute_job_pipeline(
            PipelineContext {
                job_id: jid_c,
                media,
                output_dir: out_c,
                store: st_c,
                tools: paths_c,
                process_job: j_obj_c,
                http_config: http_c,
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
    });

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if collect_done_segment_paths(&store, &job_id).len() >= 6 {
            let _ = stop_tx.send(StopSignal::Pause);
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for segments");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    handle.await.expect("join paused task");

    let paused_job = store.get_job(&job_id).expect("get paused");
    assert_eq!(paused_job.state, JobState::Paused);
    assert!(paused_job.downloaded_bytes > 0);
    assert!(out_dir.join(format!(".vela_tmp_{job_id}")).is_dir());

    let done_before = collect_done_segment_paths(&store, &job_id);
    assert!(done_before.len() >= 6);
    let hits_before = cdn.path_hits_snapshot().await;

    let (ev_tx2, _ev_rx2) = mpsc::channel::<JobProgressEvent>(128);
    let (_stop_tx2, stop_rx2) = watch::channel(StopSignal::Running);
    resume_job_pipeline(
        job_id.clone(),
        Arc::clone(&store),
        paths.clone(),
        Arc::clone(&job_obj),
        http_cfg,
        TransferOptions::default(),
        stop_rx2,
        ev_tx2,
    )
    .await
    .expect("resume hls");

    let hits_after = cdn.path_hits_snapshot().await;
    for path in &done_before {
        assert_eq!(
            hits_after.get(path),
            hits_before.get(path),
            "completed segment {path} was re-downloaded on resume!"
        );
    }

    let final_job = store.get_job(&job_id).expect("get final");
    assert!(matches!(final_job.state, JobState::Completed { .. }));
    let out_file = PathBuf::from(final_job.output_path.expect("out"));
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
async fn hls_rate_limit_exhausted_preserves_checkpoint_and_retry_redownloads_zero() {
    let paths = ToolPaths::default_data_dir().expect("paths");
    let temp = TempDirGuard::new("hls_rl_retry").expect("temp");
    let gen = temp.path().join("gen");
    let out_dir = temp.path().join("out");
    std::fs::create_dir_all(&gen).expect("gen");
    std::fs::create_dir_all(&out_dir).expect("out");

    let raw_routes = generate_hls_routes(&paths.ffmpeg, &gen, 8, 0).expect("hls routes");
    let routes: HashMap<String, Vec<u8>> = raw_routes
        .into_iter()
        .filter_map(|(path, action)| match action {
            RouteAction::Bytes { data, .. } => Some((path, data)),
            RouteAction::Redirect(_) => None,
        })
        .collect();

    let blocked_paths = Arc::new(Mutex::new(HashSet::from(["/hls/v_5.ts".to_string()])));
    let cdn = start_strict_cdn(StrictCdnConfig {
        routes,
        max_concurrent_segments: None,
        segment_rps_limit: None,
        segment_delay: Duration::ZERO,
        blocked_paths: Arc::clone(&blocked_paths),
    })
    .await
    .expect("strict cdn");

    let store = Arc::new(Store::open(&temp.path().join("vela.db")).expect("db"));
    let job_obj = Arc::new(ProcessJob::new().expect("job"));
    let master_url = SafeHttpUrl::parse(&format!("{}/hls/master.m3u8", cdn.base_url())).unwrap();
    let job_id = "hls-rl-retry-1".to_string();
    store
        .insert_job(&NewJobRecord {
            id: job_id.clone(),
            source_url: master_url.as_str().to_string(),
            title: "RetryHls".to_string(),
            thumbnail_url: None,
            output_dir: out_dir.to_string_lossy().into_owned(),
            format_profile: FormatProfile::Mp4Universal,
            quality_target: "best".to_string(),
            engine_kind: EngineKind::NativeHls,
            duration_sec: Some(4.0),
        })
        .expect("insert");

    let http_cfg = HttpClientConfig {
        extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
        ..HttpClientConfig::default()
    };
    let media = ResolvedMedia {
        title: "RetryHls".to_string(),
        sanitized_title: SanitizedFilename::from_raw("RetryHls"),
        duration_secs: Some(4.0),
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

    let (ev_tx, mut ev_rx) = mpsc::channel::<JobProgressEvent>(256);
    let (_stop_tx, stop_rx) = watch::channel(StopSignal::Running);
    execute_job_pipeline(
        PipelineContext {
            job_id: job_id.clone(),
            media,
            output_dir: out_dir.clone(),
            store: Arc::clone(&store),
            tools: paths.clone(),
            process_job: Arc::clone(&job_obj),
            http_config: http_cfg.clone(),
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

    let mut events = Vec::new();
    while let Ok(ev) = ev_rx.try_recv() {
        events.push(ev);
    }
    let last_ev = events.last().expect("last progress event");
    assert_eq!(last_ev.state, "failed");
    assert!(last_ev.downloaded_bytes > 0);
    assert!(last_ev.percent > 0.0);

    let failed_job = store.get_job(&job_id).expect("get failed");
    assert!(matches!(
        failed_job.state,
        JobState::Failed {
            code: ErrorCode::RateLimitExhausted,
            ..
        }
    ));
    assert!(failed_job.downloaded_bytes > 0);
    assert!(failed_job.progress_pct > 0.0);

    let work_dir = out_dir.join(format!(".vela_tmp_{job_id}"));
    assert!(
        work_dir.is_dir(),
        "work_dir must be preserved on RateLimitExhausted"
    );

    let done_before = collect_done_segment_paths(&store, &job_id);
    assert!(done_before.len() >= 10, "got {} done", done_before.len());

    recover_interrupted_jobs(&store).expect("recover");
    assert_eq!(
        collect_done_segment_paths(&store, &job_id).len(),
        done_before.len(),
        "recover_interrupted_jobs must not purge failed job segments"
    );

    blocked_paths.lock().await.clear();
    let hits_before = cdn.path_hits_snapshot().await;

    let (ev_tx2, _ev_rx2) = mpsc::channel::<JobProgressEvent>(256);
    let (_stop_tx2, stop_rx2) = watch::channel(StopSignal::Running);
    resume_job_pipeline(
        job_id.clone(),
        Arc::clone(&store),
        paths.clone(),
        Arc::clone(&job_obj),
        http_cfg,
        TransferOptions::default(),
        stop_rx2,
        ev_tx2,
    )
    .await
    .expect("resume failed hls");

    let hits_after = cdn.path_hits_snapshot().await;
    for path in &done_before {
        assert_eq!(
            hits_after.get(path),
            hits_before.get(path),
            "completed segment {path} was re-downloaded on retry!"
        );
    }

    let final_job = store.get_job(&job_id).expect("get final");
    assert!(matches!(final_job.state, JobState::Completed { .. }));
    let out_file = PathBuf::from(final_job.output_path.expect("out"));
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
    assert!(
        !work_dir.exists(),
        "work_dir should be removed after completion"
    );
    assert!(collect_done_segment_paths(&store, &job_id).is_empty());
}
