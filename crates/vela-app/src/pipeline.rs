use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::watch;
use vela_core::error::ErrorCode;
use vela_core::media_select::ResolvedMedia;
use vela_core::progress::MonotonicProgressTracker;
use vela_core::state::{transition, JobEvent, JobState};
use vela_core::types::OutputContainer;
use vela_engine::error::EngineError;
use vela_engine::http_client::HttpClientConfig;
use vela_store::Store;
use vela_tools::error::ToolError;
use vela_tools::muxer::{mux_single_pass, MuxInput, MuxRequest};
use vela_tools::paths::ToolPaths;
use vela_tools::verifier::{verify_media_fast, VerifyExpectation};
use vela_tools::win_job::ProcessJob;

use crate::download_stage::run_download_stage;
use crate::state::{allocate_unique_output_path, JobProgressEvent};

pub struct PipelineContext {
    pub job_id: String,
    pub media: ResolvedMedia,
    pub output_dir: PathBuf,
    pub store: Arc<Store>,
    pub tools: ToolPaths,
    pub process_job: Arc<ProcessJob>,
    pub http_config: HttpClientConfig,
    pub cancel_rx: watch::Receiver<bool>,
}

pub(crate) enum FetchedMedia {
    Segments {
        video_init: Option<PathBuf>,
        video_files: Vec<PathBuf>,
        audio_init: Option<PathBuf>,
        audio_files: Vec<PathBuf>,
        total_bytes: u64,
    },
    Files {
        video_file: PathBuf,
        audio_file: Option<PathBuf>,
        total_bytes: u64,
    },
}

pub async fn execute_job_pipeline<F>(ctx: PipelineContext, emit: F)
where
    F: Fn(JobProgressEvent) + Send + Sync + Clone + 'static,
{
    let work_dir = ctx.output_dir.join(format!(".vela_tmp_{}", ctx.job_id));
    let mut state = match transition(JobState::Queued, JobEvent::BeginDownload) {
        Ok(s) => s,
        Err(e) => {
            fail_job(
                &ctx,
                JobState::Queued,
                ErrorCode::IoFailed,
                e.to_string(),
                &emit,
            );
            return;
        }
    };
    let _ = ctx.store.update_job_state(&ctx.job_id, &state, 0, 0, 0.0);
    emit(base_event(&ctx, state.label(), 0.0, 0.0, 0, None, None));

    let fetched = match run_download_stage(&ctx, &work_dir, &emit).await {
        Ok(f) => f,
        Err(EngineError::Cancelled) => {
            if let Ok(cancelled) = transition(state, JobEvent::CancelRequested) {
                let _ = ctx
                    .store
                    .update_job_state(&ctx.job_id, &cancelled, 0, 0, 0.0);
                emit(base_event(&ctx, cancelled.label(), 0.0, 0.0, 0, None, None));
            }
            let _ = tokio::fs::remove_dir_all(&work_dir).await;
            return;
        }
        Err(err) => {
            let code = map_engine_error(&err);
            fail_job(&ctx, state, code, err.to_string(), &emit);
            let _ = tokio::fs::remove_dir_all(&work_dir).await;
            return;
        }
    };

    state = match transition(state.clone(), JobEvent::AllStreamsFetched) {
        Ok(s) => s,
        Err(e) => {
            fail_job(&ctx, state, ErrorCode::MuxFailed, e.to_string(), &emit);
            let _ = tokio::fs::remove_dir_all(&work_dir).await;
            return;
        }
    };

    let (downloaded_bytes, expect_audio, mux_req) = build_mux_request(&ctx, &work_dir, fetched);
    let mut tracker = MonotonicProgressTracker::new(1, usize::from(expect_audio));
    let _ = tracker.update_download(1, usize::from(expect_audio), 0.0);
    let mux_snap = tracker.update_muxing(0.2);
    let _ = ctx.store.update_job_state(
        &ctx.job_id,
        &state,
        downloaded_bytes,
        downloaded_bytes,
        mux_snap.percent,
    );
    emit(base_event(
        &ctx,
        state.label(),
        mux_snap.percent,
        0.0,
        downloaded_bytes,
        None,
        None,
    ));

    let final_path = match mux_single_pass(&ctx.tools.ffmpeg, &ctx.process_job, &mux_req).await {
        Ok(p) => p,
        Err(err) => {
            fail_job(&ctx, state, map_tool_error(&err), err.to_string(), &emit);
            let _ = tokio::fs::remove_dir_all(&work_dir).await;
            return;
        }
    };

    state = match transition(state.clone(), JobEvent::MuxCompleted) {
        Ok(s) => s,
        Err(e) => {
            fail_job(&ctx, state, ErrorCode::VerifyFailed, e.to_string(), &emit);
            let _ = tokio::fs::remove_dir_all(&work_dir).await;
            return;
        }
    };
    let ver_snap = tracker.update_verifying(0.5);
    let _ = ctx.store.update_job_state(
        &ctx.job_id,
        &state,
        downloaded_bytes,
        downloaded_bytes,
        ver_snap.percent,
    );
    emit(base_event(
        &ctx,
        state.label(),
        ver_snap.percent,
        0.0,
        downloaded_bytes,
        None,
        None,
    ));

    let verify_res = verify_media_fast(
        &ctx.tools.ffprobe,
        &ctx.process_job,
        &final_path,
        VerifyExpectation {
            expect_video: true,
            expect_audio,
        },
    )
    .await;

    let verified = match verify_res {
        Ok(v) => v,
        Err(err) => {
            let _ = tokio::fs::remove_file(&final_path).await;
            fail_job(&ctx, state, ErrorCode::VerifyFailed, err.to_string(), &emit);
            let _ = tokio::fs::remove_dir_all(&work_dir).await;
            return;
        }
    };

    let _ = tokio::fs::remove_dir_all(&work_dir).await;
    if let Ok(completed) = transition(
        state,
        JobEvent::VerifyCompleted {
            output_path: final_path.clone(),
            total_bytes: verified.file_bytes,
        },
    ) {
        let done_snap = tracker.mark_completed();
        let _ = ctx.store.update_job_state(
            &ctx.job_id,
            &completed,
            verified.file_bytes,
            verified.file_bytes,
            done_snap.percent,
        );
        emit(base_event(
            &ctx,
            completed.label(),
            done_snap.percent,
            0.0,
            verified.file_bytes,
            Some(final_path.to_string_lossy().into_owned()),
            None,
        ));
    }
}

fn build_mux_request(
    ctx: &PipelineContext,
    work_dir: &std::path::Path,
    fetched: FetchedMedia,
) -> (u64, bool, MuxRequest) {
    let ext = match ctx.media.container {
        OutputContainer::Mp4 => "mp4",
        OutputContainer::Mkv => "mkv",
    };
    let output_path = allocate_unique_output_path(&ctx.output_dir, &ctx.media.sanitized_title, ext);

    match fetched {
        FetchedMedia::Segments {
            video_init,
            video_files,
            audio_init,
            audio_files,
            total_bytes,
        } => {
            let has_audio = !audio_files.is_empty();
            let audio = has_audio.then_some(MuxInput::SegmentFiles {
                init_file: audio_init,
                segments: audio_files,
            });
            (
                total_bytes,
                has_audio,
                MuxRequest {
                    video: MuxInput::SegmentFiles {
                        init_file: video_init,
                        segments: video_files,
                    },
                    audio,
                    subtitles: Vec::new(),
                    output_path,
                    work_dir: work_dir.join("mux"),
                    container: ctx.media.container,
                },
            )
        }
        FetchedMedia::Files {
            video_file,
            audio_file,
            total_bytes,
        } => {
            let has_audio = audio_file.is_some();
            (
                total_bytes,
                has_audio,
                MuxRequest {
                    video: MuxInput::SingleFile(video_file),
                    audio: audio_file.map(MuxInput::SingleFile),
                    subtitles: Vec::new(),
                    output_path,
                    work_dir: work_dir.join("mux"),
                    container: ctx.media.container,
                },
            )
        }
    }
}

fn fail_job<F>(ctx: &PipelineContext, current: JobState, code: ErrorCode, message: String, emit: &F)
where
    F: Fn(JobProgressEvent),
{
    let failed = transition(
        current,
        JobEvent::Fail {
            code,
            user_message: message.clone(),
        },
    )
    .unwrap_or(JobState::Failed {
        code,
        user_message: message.clone(),
    });
    let _ = ctx.store.update_job_state(&ctx.job_id, &failed, 0, 0, 0.0);
    emit(base_event(
        ctx,
        failed.label(),
        0.0,
        0.0,
        0,
        None,
        Some(message),
    ));
}

fn base_event(
    ctx: &PipelineContext,
    state: &str,
    percent: f64,
    speed_bps: f64,
    downloaded_bytes: u64,
    output_path: Option<String>,
    error_message: Option<String>,
) -> JobProgressEvent {
    JobProgressEvent {
        job_id: ctx.job_id.clone(),
        title: ctx.media.title.clone(),
        state: state.to_string(),
        percent,
        speed_bps,
        video_done: 0,
        video_total: 0,
        audio_done: 0,
        audio_total: 0,
        downloaded_bytes,
        output_path,
        error_message,
    }
}

fn map_engine_error(err: &EngineError) -> ErrorCode {
    match err {
        EngineError::Cancelled => ErrorCode::Cancelled,
        EngineError::RateLimitExhausted { .. } => ErrorCode::RateLimitExhausted,
        EngineError::ContentLengthMismatch { .. } => ErrorCode::IntegrityMismatch,
        EngineError::Decryption(_) => ErrorCode::DecryptionFailed,
        EngineError::Io(_) => ErrorCode::IoFailed,
        _ => ErrorCode::NetworkFailed,
    }
}

fn map_tool_error(err: &ToolError) -> ErrorCode {
    match err {
        ToolError::DrmProtected(_) => ErrorCode::DrmProtected,
        ToolError::VerificationFailed(_) => ErrorCode::VerifyFailed,
        _ => ErrorCode::MuxFailed,
    }
}
