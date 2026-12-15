mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::watch;
use vela_core::state::{transition, JobEvent, JobState};
use vela_core::types::{SegmentState, SpeedProfile};
use vela_core::url::SafeHttpUrl;
use vela_core::StreamKind;
use vela_engine::direct_range::DirectRangeConfig;
use vela_engine::direct_stream::{
    download_direct_streams_with_options, DirectStreamOptions, DirectStreamSpec,
};
use vela_engine::error::EngineError;
use vela_engine::hls_downloader::DownloadProgress;
use vela_engine::http_client::HttpClientConfig;
use vela_engine::rate_control::{RegulatorConfig, StopSignal};
use vela_engine::recovery::{load_resume_plan, ResumedJobPlan};
use vela_engine::regulator::HostRegulator;
use vela_store::models::NewJobRecord;
use vela_store::Store;

use common::range_cdn::{start_range_cdn, RangeCdnConfig, RouteAction};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_range_res_{label}_{nanos}"));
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
async fn direct_range_pause_and_resume_skips_completed_chunks() {
    let payload: Vec<u8> = (0..320_000).map(|i| ((i * 11 + 5) % 251) as u8).collect();
    let mut routes = HashMap::new();
    routes.insert(
        "/pause_range.mp4".to_string(),
        RouteAction::Bytes {
            data: payload.clone(),
            support_range: true,
            delay_ms: 40,
        },
    );

    let cdn = start_range_cdn(RangeCdnConfig {
        routes,
        rate_limit_every_n: None,
    })
    .await
    .expect("cdn");

    let temp = TempDirGuard::new("range_pause").expect("temp");
    let store = Arc::new(Store::open(&temp.path().join("vela.db")).expect("db"));
    let url = SafeHttpUrl::parse(&format!("{}/pause_range.mp4", cdn.base_url())).unwrap();
    let job_id = "range-pause-1".to_string();
    store
        .insert_job(&NewJobRecord {
            id: job_id.clone(),
            source_url: url.as_str().to_string(),
            title: "RangePause".to_string(),
            thumbnail_url: None,
            output_dir: temp.path().to_string_lossy().into_owned(),
            format_profile: vela_core::types::FormatProfile::Mp4Universal,
            quality_target: "best".to_string(),
            engine_kind: vela_core::types::EngineKind::NativeDirect,
            duration_sec: None,
        })
        .expect("insert");
    store
        .update_job_state(
            &job_id,
            &JobState::Downloading,
            payload.len() as u64,
            0,
            0.0,
        )
        .expect("dl");

    let work_dir = temp.path().join("work");
    let out_file = work_dir.join("video_raw.bin");
    let http_cfg = HttpClientConfig {
        extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
        ..HttpClientConfig::default()
    };
    let (prog_tx, _prog_rx) = watch::channel(DownloadProgress::default());
    let (stop_tx, stop_rx) = watch::channel(StopSignal::Running);

    let opts = DirectStreamOptions {
        regulator: Arc::new(HostRegulator::new(RegulatorConfig::for_profile(
            SpeedProfile::Gentle,
        ))),
        bandwidth_limiter: None,
        range_config: DirectRangeConfig {
            video_chunk_bytes: 32 * 1024,
            audio_chunk_bytes: 32 * 1024,
            min_range_bytes: 16 * 1024,
        },
        stop_rx,
        store: Some(Arc::clone(&store)),
        job_id: Some(job_id.clone()),
        work_dir: Some(work_dir.clone()),
    };

    let spec = DirectStreamSpec {
        kind: StreamKind::Video,
        url: url.clone(),
        scoped_headers: None,
        output_path: out_file.clone(),
        expected_bytes: Some(payload.len() as u64),
    };
    let http_c = http_cfg.clone();
    let p_tx = prog_tx.clone();
    let handle = tokio::spawn(async move {
        download_direct_streams_with_options(&http_c, vec![spec], opts, &p_tx).await
    });

    let stream_id = format!("{job_id}:video");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(segs) = store.list_all_segments(&stream_id) {
            let done_cnt = segs
                .iter()
                .filter(|s| s.state == SegmentState::Done)
                .count();
            if done_cnt >= 3 {
                let _ = stop_tx.send(StopSignal::Pause);
                break;
            }
        }
        assert!(Instant::now() < deadline, "timed out waiting for chunks");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let pause_res = handle.await.expect("join");
    assert!(matches!(pause_res, Err(EngineError::Paused)));

    let done_ranges_before: Vec<Option<String>> = store
        .list_all_segments(&stream_id)
        .expect("segs")
        .into_iter()
        .filter(|s| s.state == SegmentState::Done)
        .filter_map(|s| s.byte_range)
        .map(|br| {
            let (off_s, len_s) = br.split_once('-')?;
            let off = off_s.parse::<u64>().ok()?;
            let len = len_s.parse::<u64>().ok()?;
            Some(format!("bytes={off}-{}", off + len - 1))
        })
        .collect();
    assert!(done_ranges_before.len() >= 3);
    let hits_before = cdn.range_hits_snapshot().await;

    let job_rec = store.get_job(&job_id).expect("job");
    let resumed = load_resume_plan(&store, &job_rec, &work_dir)
        .expect("load resume")
        .expect("some resume plan");
    let ResumedJobPlan::DirectRange { specs, .. } = resumed else {
        panic!("expected DirectRange resume plan");
    };

    let (_stop_tx2, stop_rx2) = watch::channel(StopSignal::Running);
    let opts2 = DirectStreamOptions {
        regulator: Arc::new(HostRegulator::new(RegulatorConfig::default())),
        bandwidth_limiter: None,
        range_config: DirectRangeConfig {
            video_chunk_bytes: 32 * 1024,
            audio_chunk_bytes: 32 * 1024,
            min_range_bytes: 16 * 1024,
        },
        stop_rx: stop_rx2,
        store: Some(Arc::clone(&store)),
        job_id: Some(job_id.clone()),
        work_dir: Some(work_dir),
    };
    let report = download_direct_streams_with_options(&http_cfg, specs, opts2, &prog_tx)
        .await
        .expect("resume direct range");
    assert_eq!(report.total_bytes, payload.len() as u64);
    assert_eq!(std::fs::read(&out_file).expect("read out"), payload);

    let hits_after = cdn.range_hits_snapshot().await;
    for r in &done_ranges_before {
        let key = ("/pause_range.mp4".to_string(), r.clone());
        assert_eq!(
            hits_after.get(&key),
            hits_before.get(&key),
            "completed range {r:?} was re-downloaded on resume!"
        );
    }

    let s1 = transition(JobState::Queued, JobEvent::BeginDownload).expect("dl");
    let s2 = transition(s1, JobEvent::AllStreamsFetched).expect("mux");
    let s3 = transition(s2, JobEvent::MuxCompleted).expect("ver");
    let done = transition(
        s3,
        JobEvent::VerifyCompleted {
            output_path: out_file.clone(),
            total_bytes: payload.len() as u64,
        },
    )
    .expect("comp");
    store
        .update_job_state(
            &job_id,
            &done,
            payload.len() as u64,
            payload.len() as u64,
            100.0,
        )
        .expect("mark complete");
    assert!(
        store
            .list_all_segments(&stream_id)
            .expect("segs")
            .is_empty(),
        "completed job must purge segments table rows"
    );
    assert_eq!(
        store.list_streams_for_job(&job_id).expect("streams").len(),
        1
    );
}
