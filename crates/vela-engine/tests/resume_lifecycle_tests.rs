#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::{mpsc, watch};
use vela_core::error::ErrorCode;
use vela_core::media_select::{ResolvedMedia, SelectedStreamPlan};
use vela_core::path::SanitizedFilename;
use vela_core::state::JobState;
use vela_core::types::{EngineKind, FormatProfile, OutputContainer, TransferOptions};
use vela_core::url::SafeHttpUrl;
use vela_core::StreamKind;
use vela_engine::error::EngineError;
use vela_engine::http_client::HttpClientConfig;
use vela_engine::pipeline::{
    execute_job_pipeline, resume_job_pipeline, JobProgressEvent, PipelineContext,
};
use vela_engine::rate_control::StopSignal;
use vela_engine::recovery::load_resume_plan;
use vela_store::models::{JobStreamRecord, NewJobRecord};
use vela_store::Store;
use vela_tools::error::ToolError;
use vela_tools::paths::ToolPaths;
use vela_tools::win_job::ProcessJob;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_resume_{label}_{nanos}"));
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

fn fallback_media() -> ResolvedMedia {
    ResolvedMedia {
        title: "Fallback".to_string(),
        sanitized_title: SanitizedFilename::from_raw("Fallback"),
        duration_secs: None,
        thumbnail_url: None,
        summary: "Fallback".to_string(),
        engine_kind: EngineKind::YtdlpFallback,
        container: OutputContainer::Mp4,
        format_profile: FormatProfile::Mp4Universal,
        audio_copy_ok: false,
        quality_label: "En İyi".to_string(),
        audio_meta: None,
        subtitles: Vec::new(),
        subtitle_delivery: vela_core::tracks::SubtitleDeliveryMode::Embed,
        plan: SelectedStreamPlan::YtdlpFallback {
            source_url: SafeHttpUrl::parse("https://example.com/video").expect("url"),
            format_profile: FormatProfile::Mp4Universal,
            quality_max_height: None,
            audio_language: None,
            audio_prefer_original: true,
            subtitle_langs: Vec::new(),
            include_auto_subs: false,
            subtitle_delivery: vela_core::tracks::SubtitleDeliveryMode::Embed,
        },
    }
}

fn stub_tools(dir: &Path) -> ToolPaths {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).expect("bin");
    use vela_core::platform::{FFMPEG_EXE_NAME, FFPROBE_EXE_NAME, YTDLP_EXE_NAME};
    let yt_dlp = bin.join(YTDLP_EXE_NAME);
    std::fs::write(&yt_dlp, b"stub").expect("stub yt-dlp");
    ToolPaths {
        bin_dir: bin.clone(),
        yt_dlp,
        ffmpeg: bin.join(FFMPEG_EXE_NAME),
        ffprobe: bin.join(FFPROBE_EXE_NAME),
    }
}

async fn run_fallback_with_initial_signal(signal: StopSignal) -> (JobState, Vec<JobProgressEvent>) {
    let temp = TempDirGuard::new("fallback_signal").expect("temp");
    let out_dir = temp.path().join("out");
    std::fs::create_dir_all(&out_dir).expect("out");
    let store = Arc::new(Store::open_in_memory().expect("store"));
    let job_id = "fallback-stop".to_string();
    store
        .insert_job(&NewJobRecord {
            id: job_id.clone(),
            source_url: "https://example.com/video".to_string(),
            title: "Fallback".to_string(),
            thumbnail_url: None,
            output_dir: out_dir.to_string_lossy().into_owned(),
            format_profile: FormatProfile::Mp4Universal,
            quality_target: "best".to_string(),
            engine_kind: EngineKind::YtdlpFallback,
            duration_sec: None,
        })
        .expect("insert");
    let (ev_tx, mut ev_rx) = mpsc::channel::<JobProgressEvent>(64);
    let (stop_tx, stop_rx) = watch::channel(signal);
    execute_job_pipeline(
        PipelineContext {
            job_id: job_id.clone(),
            media: fallback_media(),
            output_dir: out_dir,
            store: Arc::clone(&store),
            tools: stub_tools(temp.path()),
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
    drop(stop_tx);
    let state = store.get_job(&job_id).expect("job").state;
    let mut events = Vec::new();
    while let Ok(ev) = ev_rx.try_recv() {
        events.push(ev);
    }
    (state, events)
}

#[test]
fn tool_pause_and_cancel_convert_to_engine_control_errors() {
    assert!(matches!(
        EngineError::from(ToolError::Paused),
        EngineError::Paused
    ));
    assert!(matches!(
        EngineError::from(ToolError::Cancelled),
        EngineError::Cancelled
    ));
    assert!(matches!(
        EngineError::from(ToolError::ProcessFailed("x".to_string())),
        EngineError::Tool(ToolError::ProcessFailed(_))
    ));
}

#[tokio::test]
async fn ytdlp_fallback_pause_keeps_job_paused() {
    let (state, events) = run_fallback_with_initial_signal(StopSignal::Pause).await;
    assert_eq!(state, JobState::Paused);
    let last = events.last().expect("last event");
    assert_eq!(last.state, "paused");
    assert!(last.error_message.is_none());
}

#[tokio::test]
async fn ytdlp_fallback_cancel_keeps_job_cancelled() {
    let (state, events) = run_fallback_with_initial_signal(StopSignal::Cancel).await;
    assert_eq!(state, JobState::Cancelled);
    let last = events.last().expect("last event");
    assert_eq!(last.state, "cancelled");
}

#[tokio::test]
async fn resume_resolution_failure_persists_failed_state_and_emits_events() {
    let temp = TempDirGuard::new("resolve_fail").expect("temp");
    let out_dir = temp.path().join("out");
    std::fs::create_dir_all(&out_dir).expect("out");
    let store = Arc::new(Store::open_in_memory().expect("store"));
    let job_id = "resume-resolve-fail".to_string();
    store
        .insert_job(&NewJobRecord {
            id: job_id.clone(),
            source_url: "https://example.invalid/watch".to_string(),
            title: "Unreachable".to_string(),
            thumbnail_url: None,
            output_dir: out_dir.to_string_lossy().into_owned(),
            format_profile: FormatProfile::Mp4Universal,
            quality_target: "best".to_string(),
            engine_kind: EngineKind::YtdlpFallback,
            duration_sec: None,
        })
        .expect("insert");
    store
        .update_job_state(
            &job_id,
            &JobState::Failed {
                code: ErrorCode::NetworkFailed,
                user_message: "previous failure".to_string(),
            },
            0,
            0,
            12.5,
        )
        .expect("seed failed");
    let missing_bin = temp.path().join("empty_bin");
    std::fs::create_dir_all(&missing_bin).expect("empty bin");
    let tools = ToolPaths::from_bin_dir(missing_bin);
    let (ev_tx, mut ev_rx) = mpsc::channel::<JobProgressEvent>(32);
    let (_stop_tx, stop_rx) = watch::channel(StopSignal::Running);

    resume_job_pipeline(
        job_id.clone(),
        Arc::clone(&store),
        tools,
        Arc::new(ProcessJob::new().expect("job")),
        HttpClientConfig::default(),
        TransferOptions::default(),
        stop_rx,
        ev_tx,
    )
    .await
    .expect("resume handles resolution failure");

    let job = store.get_job(&job_id).expect("job");
    match job.state {
        JobState::Failed { user_message, .. } => {
            assert!(
                user_message.contains(vela_core::platform::YTDLP_EXE_NAME),
                "got {user_message}"
            );
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    let mut events = Vec::new();
    while let Ok(ev) = ev_rx.try_recv() {
        events.push(ev);
    }
    assert_eq!(events.first().map(|e| e.state.as_str()), Some("queued"));
    let last = events.last().expect("last event");
    assert_eq!(last.state, "failed");
    assert!(last
        .error_message
        .as_deref()
        .is_some_and(|m| m.contains(vela_core::platform::YTDLP_EXE_NAME)));
}

#[tokio::test]
async fn resume_rejects_and_clears_orphan_segmented_checkpoint_without_segments() {
    let temp = TempDirGuard::new("orphan").expect("temp");
    let store = Arc::new(Store::open_in_memory().expect("store"));
    let job_id = "orphan-hls".to_string();
    store
        .insert_job(&NewJobRecord {
            id: job_id.clone(),
            source_url: "https://example.com/master.m3u8".to_string(),
            title: "Orphan".to_string(),
            thumbnail_url: None,
            output_dir: temp.path().to_string_lossy().into_owned(),
            format_profile: FormatProfile::Mp4Universal,
            quality_target: "best".to_string(),
            engine_kind: EngineKind::NativeHls,
            duration_sec: None,
        })
        .expect("insert");
    store
        .insert_stream(&JobStreamRecord {
            id: format!("{job_id}:video"),
            job_id: job_id.clone(),
            kind: StreamKind::Video,
            base_url: SafeHttpUrl::parse("https://example.com/video.m3u8").expect("base url"),
            request_origin: SafeHttpUrl::parse("https://example.com/video.m3u8")
                .expect("origin url")
                .origin(),
            headers_json: r#"{"mode":"hls","headers":[],"init_url":null,"init_byte_range":null,"init_file_name":null,"direct_output_file":null,"direct_total_bytes":null,"has_discontinuity":false}"#.to_string(),
            total_segments: 3,
            done_segments: 0,
            bytes_done: 0,
            temp_dir: temp.path().join("video").to_string_lossy().into_owned(),
        })
        .expect("insert stream");
    let job = store.get_job(&job_id).expect("job");
    let plan = load_resume_plan(&store, &job, &temp.path().join("work")).expect("load");
    assert!(
        plan.is_none(),
        "empty checkpoint must not produce a resume plan"
    );
    assert!(store
        .list_streams_for_job(&job_id)
        .expect("streams")
        .is_empty());
}
