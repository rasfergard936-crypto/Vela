use std::path::Path;

use tokio::sync::mpsc;
use vela_core::error::ErrorCode;
use vela_core::progress::MonotonicProgressTracker;
use vela_core::state::{transition, JobEvent, JobState};
use vela_core::types::OutputContainer;
use vela_tools::muxer::{mux_single_pass, MuxInput, MuxRequest};
use vela_tools::verifier::{verify_media_fast, VerifyExpectation};

use crate::download_stage::run_download_stage;
use crate::error::EngineError;
use crate::output_path::allocate_unique_output_path;
use crate::pipeline_types::{map_engine_error, map_tool_error, FetchedMedia};
pub use crate::pipeline_types::{JobProgressEvent, PipelineContext};

pub async fn execute_job_pipeline(ctx: PipelineContext, event_tx: mpsc::Sender<JobProgressEvent>) {
    let work_dir = ctx.output_dir.join(format!(".vela_tmp_{}", ctx.job_id));
    let mut state = match transition(JobState::Queued, JobEvent::BeginDownload) {
        Ok(s) => s,
        Err(e) => {
            fail_job(
                &ctx,
                JobState::Queued,
                ErrorCode::IoFailed,
                e.to_string(),
                &event_tx,
            )
            .await;
            return;
        }
    };
    persist_and_emit(&ctx, &state, 0, None, 0.0, None, None, &event_tx).await;

    let fetched = match run_download_stage(&ctx, &work_dir, &event_tx).await {
        Ok(f) => f,
        Err(EngineError::Cancelled) => {
            if let Ok(cancelled) = transition(state, JobEvent::CancelRequested) {
                tracing::warn!(job_id = %ctx.job_id, "job cancelled by user");
                persist_and_emit(&ctx, &cancelled, 0, None, 0.0, None, None, &event_tx).await;
            }
            let _ = tokio::fs::remove_dir_all(&work_dir).await;
            return;
        }
        Err(err) => {
            let code = map_engine_error(&err);
            fail_job(&ctx, state, code, err.to_string(), &event_tx).await;
            let _ = tokio::fs::remove_dir_all(&work_dir).await;
            return;
        }
    };

    state = match transition(state.clone(), JobEvent::AllStreamsFetched) {
        Ok(s) => s,
        Err(e) => {
            fail_job(&ctx, state, ErrorCode::MuxFailed, e.to_string(), &event_tx).await;
            let _ = tokio::fs::remove_dir_all(&work_dir).await;
            return;
        }
    };

    let (downloaded_bytes, expect_audio, mux_req) = build_mux_request(&ctx, &work_dir, fetched);
    let mut tracker = MonotonicProgressTracker::new(1, usize::from(expect_audio));
    let _ = tracker.update_download(1, usize::from(expect_audio), 0.0);
    let mux_snap = tracker.update_muxing(0.2);
    persist_and_emit(
        &ctx,
        &state,
        downloaded_bytes,
        Some(downloaded_bytes),
        mux_snap.percent,
        None,
        None,
        &event_tx,
    )
    .await;

    let final_path = match mux_single_pass(&ctx.tools.ffmpeg, &ctx.process_job, &mux_req).await {
        Ok(p) => p,
        Err(err) => {
            fail_job(
                &ctx,
                state,
                map_tool_error(&err),
                err.to_string(),
                &event_tx,
            )
            .await;
            let _ = tokio::fs::remove_dir_all(&work_dir).await;
            return;
        }
    };

    state = match transition(state.clone(), JobEvent::MuxCompleted) {
        Ok(s) => s,
        Err(e) => {
            fail_job(
                &ctx,
                state,
                ErrorCode::VerifyFailed,
                e.to_string(),
                &event_tx,
            )
            .await;
            let _ = tokio::fs::remove_dir_all(&work_dir).await;
            return;
        }
    };
    let ver_snap = tracker.update_verifying(0.5);
    persist_and_emit(
        &ctx,
        &state,
        downloaded_bytes,
        Some(downloaded_bytes),
        ver_snap.percent,
        None,
        None,
        &event_tx,
    )
    .await;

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
            fail_job(
                &ctx,
                state,
                ErrorCode::VerifyFailed,
                err.to_string(),
                &event_tx,
            )
            .await;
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
        let out_str = final_path.to_string_lossy().into_owned();
        persist_and_emit(
            &ctx,
            &completed,
            verified.file_bytes,
            Some(verified.file_bytes),
            done_snap.percent,
            Some(out_str),
            None,
            &event_tx,
        )
        .await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn persist_and_emit(
    ctx: &PipelineContext,
    state: &JobState,
    downloaded_bytes: u64,
    total_bytes_est: Option<u64>,
    percent: f64,
    output_path: Option<String>,
    error_message: Option<String>,
    event_tx: &mpsc::Sender<JobProgressEvent>,
) {
    tracing::info!(
        job_id = %ctx.job_id,
        state = %state.label(),
        downloaded_bytes,
        percent,
        "job state transition"
    );
    if let Err(err) = ctx.store.update_job_state(
        &ctx.job_id,
        state,
        total_bytes_est.unwrap_or(downloaded_bytes),
        downloaded_bytes,
        percent,
    ) {
        tracing::warn!(job_id = %ctx.job_id, state = %state.label(), error = %err, "failed to persist job state");
    }
    let _ = event_tx
        .send(JobProgressEvent {
            job_id: ctx.job_id.clone(),
            title: ctx.media.title.clone(),
            engine_kind: ctx.media.engine_kind,
            state: state.label().to_string(),
            percent,
            speed_bps: 0.0,
            video_done: 0,
            video_total: 0,
            audio_done: 0,
            audio_total: 0,
            downloaded_bytes,
            total_bytes_est,
            output_path,
            error_message,
        })
        .await;
}

async fn fail_job(
    ctx: &PipelineContext,
    current: JobState,
    code: ErrorCode,
    message: String,
    event_tx: &mpsc::Sender<JobProgressEvent>,
) {
    tracing::error!(job_id = %ctx.job_id, code = %code.as_str(), error = %message, "job failed");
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
    persist_and_emit(ctx, &failed, 0, None, 0.0, None, Some(message), event_tx).await;
}

fn build_mux_request(
    ctx: &PipelineContext,
    work_dir: &Path,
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
