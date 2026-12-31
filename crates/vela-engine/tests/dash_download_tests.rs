mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use tokio::sync::{mpsc, watch};
use vela_core::state::JobState;
use vela_core::types::{EngineKind, FormatProfile, TransferOptions};
use vela_core::url::SafeHttpUrl;
use vela_engine::http_client::HttpClientConfig;
use vela_engine::pipeline::{execute_job_pipeline, JobProgressEvent, PipelineContext};
use vela_engine::rate_control::StopSignal;
use vela_engine::resolver::resolve_media_url_with_profile;
use vela_store::models::NewJobRecord;
use vela_store::Store;
use vela_tools::paths::ToolPaths;
use vela_tools::verifier::{verify_media_fast, VerifyExpectation};
use vela_tools::win_job::ProcessJob;

use common::range_cdn::{start_range_cdn, RangeCdnConfig, RouteAction};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_dash_e2e_{label}_{nanos}"));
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

fn generate_fmp4_dash_routes(
    ffmpeg: &Path,
    gen_dir: &Path,
) -> Result<HashMap<String, RouteAction>, Box<dyn std::error::Error + Send + Sync>> {
    let mut routes = HashMap::new();
    let v_src = gen_dir.join("v_src.mp4");
    let a_src = gen_dir.join("a_src.mp4");
    if !Command::new(ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=320x180:r=24:d=2",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "24",
            "-keyint_min",
            "24",
        ])
        .arg(&v_src)
        .status()?
        .success()
    {
        return Err("ffmpeg v failed".into());
    }
    if !Command::new(ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100:duration=2",
            "-c:a",
            "aac",
        ])
        .arg(&a_src)
        .status()?
        .success()
    {
        return Err("ffmpeg a failed".into());
    }

    let dash_out = gen_dir.join("dash");
    std::fs::create_dir_all(&dash_out)?;
    let mpd_path = dash_out.join("manifest.mpd");
    if !Command::new(ffmpeg)
        .current_dir(&dash_out)
        .args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(&v_src)
        .arg("-i")
        .arg(&a_src)
        .args([
            "-map",
            "0:v:0",
            "-map",
            "1:a:0",
            "-c",
            "copy",
            "-seg_duration",
            "1",
            "-init_seg_name",
            "init_$RepresentationID$.m4s",
            "-media_seg_name",
            "chunk_$RepresentationID$_$Number%05d$.m4s",
            "-use_template",
            "1",
            "-use_timeline",
            "1",
            "-f",
            "dash",
        ])
        .arg(&mpd_path)
        .status()?
        .success()
    {
        return Err("ffmpeg dash failed".into());
    }

    for entry in std::fs::read_dir(&dash_out)? {
        let entry = entry?;
        if entry.path().is_file() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let bytes = std::fs::read(entry.path())?;
            routes.insert(
                format!("/dash/{name}"),
                RouteAction::Bytes {
                    data: bytes,
                    support_range: false,
                    delay_ms: 0,
                },
            );
        }
    }
    Ok(routes)
}

#[tokio::test]
async fn resolves_and_downloads_dash_mpd_with_rate_limits_and_audio_mp3_profile() {
    let paths = ToolPaths::default_data_dir().expect("tool paths");
    let temp = TempDirGuard::new("dash_mp3").expect("temp");
    let gen_dir = temp.path().join("gen");
    let out_dir = temp.path().join("out");
    std::fs::create_dir_all(&gen_dir).expect("gen");
    std::fs::create_dir_all(&out_dir).expect("out");

    let routes = generate_fmp4_dash_routes(&paths.ffmpeg, &gen_dir).expect("dash routes");
    let cdn = start_range_cdn(RangeCdnConfig {
        routes,
        rate_limit_every_n: Some(4),
    })
    .await
    .expect("cdn");

    let http_cfg = HttpClientConfig {
        extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
        ..HttpClientConfig::default()
    };
    let job_obj = Arc::new(ProcessJob::new().expect("job obj"));
    let store = Arc::new(Store::open(&temp.path().join("vela.db")).expect("db"));
    let mpd_url = SafeHttpUrl::parse(&format!("{}/dash/manifest.mpd", cdn.base_url())).unwrap();

    // 1. NativeDash MP4 pipeline
    let media_mp4 = resolve_media_url_with_profile(
        &mpd_url,
        &paths,
        &job_obj,
        http_cfg.clone(),
        FormatProfile::Mp4Universal,
    )
    .await
    .expect("resolve dash mp4");
    assert_eq!(media_mp4.engine_kind, EngineKind::NativeDash);

    store
        .insert_job(&NewJobRecord {
            id: "dash-mp4".to_string(),
            source_url: mpd_url.as_str().to_string(),
            title: media_mp4.title.clone(),
            thumbnail_url: None,
            output_dir: out_dir.to_string_lossy().into_owned(),
            format_profile: FormatProfile::Mp4Universal,
            quality_target: "best".to_string(),
            engine_kind: EngineKind::NativeDash,
            duration_sec: media_mp4.duration_secs,
        })
        .expect("insert");

    let (ev_tx, mut ev_rx) = mpsc::channel::<JobProgressEvent>(128);
    let (_stop_tx, stop_rx) = watch::channel(StopSignal::Running);
    execute_job_pipeline(
        PipelineContext {
            job_id: "dash-mp4".to_string(),
            media: media_mp4,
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

    let mut prev = 0.0_f64;
    while let Some(ev) = ev_rx.recv().await {
        assert!(ev.percent + f64::EPSILON >= prev, "backward progress");
        prev = ev.percent;
    }

    let job_done = store.get_job("dash-mp4").expect("get");
    assert!(
        matches!(job_done.state, JobState::Completed { .. }),
        "expected dash-mp4 Completed, got {:?}",
        job_done.state
    );
    let mp4_path = PathBuf::from(job_done.output_path.expect("out"));
    let v_rep = verify_media_fast(
        &paths.ffprobe,
        &job_obj,
        &mp4_path,
        VerifyExpectation {
            expect_video: true,
            expect_audio: true,
            expected_duration_secs: None,
            ..VerifyExpectation::default()
        },
    )
    .await
    .expect("verify dash mp4");
    assert!(v_rep.has_video && v_rep.has_audio);

    // 2. NativeDash AudioMp3 profile
    let media_mp3 = resolve_media_url_with_profile(
        &mpd_url,
        &paths,
        &job_obj,
        http_cfg.clone(),
        FormatProfile::AudioMp3,
    )
    .await
    .expect("resolve dash mp3");
    store
        .insert_job(&NewJobRecord {
            id: "dash-mp3".to_string(),
            source_url: mpd_url.as_str().to_string(),
            title: "DashAudio".to_string(),
            thumbnail_url: None,
            output_dir: out_dir.to_string_lossy().into_owned(),
            format_profile: FormatProfile::AudioMp3,
            quality_target: "best".to_string(),
            engine_kind: EngineKind::NativeDash,
            duration_sec: media_mp3.duration_secs,
        })
        .expect("insert mp3");

    let (ev_tx2, _ev_rx2) = mpsc::channel::<JobProgressEvent>(64);
    let (_stop_tx2, stop_rx2) = watch::channel(StopSignal::Running);
    execute_job_pipeline(
        PipelineContext {
            job_id: "dash-mp3".to_string(),
            media: media_mp3,
            output_dir: out_dir.clone(),
            store: Arc::clone(&store),
            tools: paths.clone(),
            process_job: Arc::clone(&job_obj),
            http_config: http_cfg,
            transfer_options: TransferOptions::default(),
            stop_rx: stop_rx2,
            initial_progress_pct: 0.0,
            resume_plan: None,
            shared_regulator: None,
            shared_bandwidth_limiter: None,
        },
        ev_tx2,
    )
    .await;

    let mp3_job = store.get_job("dash-mp3").expect("get mp3");
    assert!(
        matches!(mp3_job.state, JobState::Completed { .. }),
        "expected dash-mp3 Completed, got {:?}",
        mp3_job.state
    );
    let mp3_path = PathBuf::from(mp3_job.output_path.expect("mp3 path"));
    assert_eq!(mp3_path.extension().and_then(|e| e.to_str()), Some("mp3"));
    let a_rep = verify_media_fast(
        &paths.ffprobe,
        &job_obj,
        &mp3_path,
        VerifyExpectation {
            expect_video: false,
            expect_audio: true,
            expected_duration_secs: None,
            ..VerifyExpectation::default()
        },
    )
    .await
    .expect("verify mp3");
    assert!(!a_rep.has_video && a_rep.has_audio);
}
