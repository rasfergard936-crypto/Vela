use tokio::sync::mpsc;
use vela_core::error::ErrorCode;
use vela_core::progress::MonotonicProgressTracker;
use vela_core::state::{transition, JobEvent, JobState};
use vela_tools::muxer::mux_single_pass;
use vela_tools::verifier::{verify_media_fast, VerifyExpectation};

use crate::direct_io::rename_with_av_retry;
use crate::download_stage::{run_download_stage, DownloadStageOutcome};
use crate::output_path::{allocate_unique_output_path, parse_safe_output_dir};
pub use crate::pipeline_resume::resume_job_pipeline;
use crate::pipeline_types::{
    build_mux_request, estimate_media_bytes, map_engine_error, map_tool_error, FetchedMedia,
    StageMetrics,
};
pub use crate::pipeline_types::{JobProgressEvent, PipelineContext};
use crate::preflight::check_output_dir_disk_space;

pub async fn execute_job_pipeline(ctx: PipelineContext, event_tx: mpsc::Sender<JobProgressEvent>) {
    let work_dir = ctx.output_dir.join(format!(".vela_tmp_{}", ctx.job_id));
    if let Err(err) = parse_safe_output_dir(&ctx.output_dir) {
        fail_job(
            &ctx,
            JobState::Queued,
            ErrorCode::InvalidPath,
            err.to_string(),
            &event_tx,
        )
        .await;
        return;
    }

    let est_bytes = estimate_media_bytes(&ctx.media.plan);
    if let Err(err) = check_output_dir_disk_space(&ctx.output_dir, est_bytes) {
        fail_job(
            &ctx,
            JobState::Queued,
            map_engine_error(&err),
            err.to_string(),
            &event_tx,
        )
        .await;
        return;
    }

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
    persist_and_emit(
        &ctx,
        &state,
        0,
        est_bytes,
        ctx.initial_progress_pct,
        StageMetrics::default(),
        None,
        None,
        &event_tx,
    )
    .await;

    let (fetched, last_snap) = match run_download_stage(&ctx, &work_dir, &event_tx).await {
        Ok(DownloadStageOutcome::Completed(f, snap)) => (f, snap),
        Ok(DownloadStageOutcome::Paused(snap)) => {
            if let Ok(paused) = transition(state, JobEvent::PauseRequested) {
                let dl = snap.downloaded_bytes;
                let est = snap.total_bytes_est.unwrap_or(dl).max(dl);
                let pct = snap.percent.max(ctx.initial_progress_pct);
                tracing::info!(job_id = %ctx.job_id, downloaded_bytes = dl, percent = pct, "job paused with checkpoint preserved");
                persist_and_emit(
                    &ctx,
                    &paused,
                    dl,
                    Some(est),
                    pct,
                    StageMetrics::from(&snap),
                    None,
                    None,
                    &event_tx,
                )
                .await;
            }
            return;
        }
        Err(crate::error::EngineError::Cancelled) => {
            if let Ok(cancelled) = transition(state, JobEvent::CancelRequested) {
                tracing::warn!(job_id = %ctx.job_id, "job cancelled by user");
                persist_and_emit(
                    &ctx,
                    &cancelled,
                    0,
                    None,
                    0.0,
                    StageMetrics::default(),
                    None,
                    None,
                    &event_tx,
                )
                .await;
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

    let stage_metrics = StageMetrics::from(&last_snap);
    let expect_video = !ctx.media.container.is_audio_only();
    let mut tracker = MonotonicProgressTracker::new(1, 1);
    tracker.seed_initial(1, 1, last_snap.percent.max(96.0));
    let mux_snap = tracker.update_muxing(0.2);

    let (downloaded_bytes, expect_audio, final_path) = match fetched {
        FetchedMedia::AlreadyMuxed {
            file_path,
            total_bytes,
        } => {
            persist_and_emit(
                &ctx,
                &state,
                total_bytes,
                Some(total_bytes),
                mux_snap.percent,
                stage_metrics,
                None,
                None,
                &event_tx,
            )
            .await;
            let ext = file_path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or_else(|| ctx.media.container.extension());
            let dest =
                allocate_unique_output_path(&ctx.output_dir, &ctx.media.sanitized_title, ext);
            if let Err(err) = rename_with_av_retry(&file_path, &dest).await {
                fail_job(&ctx, state, ErrorCode::IoFailed, err.to_string(), &event_tx).await;
                let _ = tokio::fs::remove_dir_all(&work_dir).await;
                return;
            }
            (total_bytes, true, dest)
        }
        other => {
            let (dl_bytes, has_audio, mux_req) = build_mux_request(&ctx, &work_dir, other);
            persist_and_emit(
                &ctx,
                &state,
                dl_bytes,
                Some(dl_bytes),
                mux_snap.percent,
                stage_metrics,
                None,
                None,
                &event_tx,
            )
            .await;
            match mux_single_pass(&ctx.tools.ffmpeg, &ctx.process_job, &mux_req).await {
                Ok(p) => (dl_bytes, has_audio || !expect_video, p),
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
            }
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
        stage_metrics,
        None,
        None,
        &event_tx,
    )
    .await;

    let verified = match verify_media_fast(
        &ctx.tools.ffprobe,
        &ctx.process_job,
        &final_path,
        VerifyExpectation {
            expect_video,
            expect_audio,
        },
    )
    .await
    {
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
            stage_metrics,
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
    metrics: StageMetrics,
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
            format_profile: ctx.media.format_profile,
            engine_kind: ctx.media.engine_kind,
            thumbnail_url: ctx
                .media
                .thumbnail_url
                .as_ref()
                .map(|u| u.as_str().to_string()),
            duration_sec: ctx.media.duration_secs,
            summary: ctx.media.summary.clone(),
            output_dir: ctx.output_dir.to_string_lossy().into_owned(),
            state: state.label().to_string(),
            percent,
            speed_bps: 0.0,
            eta_secs: None,
            video_done: metrics.video_done,
            video_total: metrics.video_total,
            audio_done: metrics.audio_done,
            audio_total: metrics.audio_total,
            rate_limit_hits: metrics.rate_limit_hits,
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
    persist_and_emit(
        ctx,
        &failed,
        0,
        None,
        0.0,
        StageMetrics::default(),
        None,
        Some(message),
        event_tx,
    )
    .await;
}
