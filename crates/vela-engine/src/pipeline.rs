use tokio::sync::mpsc;
use vela_core::bridge::redact_sensitive_log_text;
use vela_core::error::ErrorCode;
use vela_core::progress::MonotonicProgressTracker;
use vela_core::state::{transition, JobEvent, JobState};
use vela_tools::error::ToolError;
use vela_tools::verifier::{SourceTimeline, VerifyExpectation};

use crate::delivery::{finish, verify_and_deliver};
use crate::download_stage::{run_download_stage, DownloadStageOutcome};
use crate::error::EngineError;
use crate::hls_downloader::DownloadProgress;
use crate::output_path::parse_safe_output_dir;
pub use crate::pipeline_resume::{resume_job_pipeline, resume_job_pipeline_with_runtime};
use crate::pipeline_types::{
    build_mux_request, emit_progress, estimate_media_bytes, fail_job, is_retryable_download_error,
    map_engine_error, map_tool_error, persist_and_emit, resolve_preserved_progress, FetchedMedia,
    ProgressSnapshotValues, StageMetrics,
};
pub use crate::pipeline_types::{JobProgressEvent, PipelineContext};
use crate::preflight::check_output_dir_disk_space;
use crate::subtitle_fetch::{
    finalize_sidecar_subtitles, prepare_subtitles_for_pipeline, run_cancellable_mux,
};
use crate::url_refresh::{is_url_expired_error, refresh_resumed_plan_urls};

pub async fn execute_job_pipeline(
    mut ctx: PipelineContext,
    event_tx: mpsc::Sender<JobProgressEvent>,
) {
    let work_dir = ctx.output_dir.join(format!(".vela_tmp_{}", ctx.job_id));
    if let Err(err) = parse_safe_output_dir(&ctx.output_dir) {
        fail_job(
            &ctx,
            JobState::Queued,
            ErrorCode::InvalidPath,
            err.to_string(),
            ProgressSnapshotValues::default(),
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
            ProgressSnapshotValues::default(),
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
                ProgressSnapshotValues::default(),
                &event_tx,
            )
            .await;
            return;
        }
    };
    let init_prog = resolve_preserved_progress(&ctx, None, est_bytes);
    persist_and_emit(&ctx, &state, init_prog, &event_tx).await;

    let initial_dl_progress = DownloadProgress {
        state_label: state.label(),
        percent: init_prog.percent,
        video_done: init_prog.metrics.video_done,
        video_total: init_prog.metrics.video_total,
        audio_done: init_prog.metrics.audio_done,
        audio_total: init_prog.metrics.audio_total,
        downloaded_bytes: init_prog.downloaded_bytes,
        total_bytes_est: init_prog.total_bytes_est,
        rate_limit_hits: init_prog.metrics.rate_limit_hits,
        ..DownloadProgress::default()
    };

    const MAX_URL_REFRESHES: usize = 2;
    let mut stage_out =
        run_download_stage(&ctx, &work_dir, initial_dl_progress.clone(), &event_tx).await;
    for attempt in 0..MAX_URL_REFRESHES {
        let DownloadStageOutcome::Failed(ref err, _) = stage_out else {
            break;
        };
        if !is_url_expired_error(err) {
            break;
        }
        let safe_err = redact_sensitive_log_text(&err.to_string());
        tracing::info!(
            job_id = %ctx.job_id,
            attempt = attempt + 1,
            error = %safe_err,
            "attempting URL refresh on expired download"
        );
        match refresh_resumed_plan_urls(&ctx, &work_dir).await {
            Ok(Some(fresh_plan)) => {
                ctx.resume_plan = Some(fresh_plan);
                stage_out =
                    run_download_stage(&ctx, &work_dir, initial_dl_progress.clone(), &event_tx)
                        .await;
            }
            Ok(None) => break,
            Err(refresh_err) => {
                let safe_refresh = redact_sensitive_log_text(&refresh_err.to_string());
                tracing::warn!(job_id = %ctx.job_id, error = %safe_refresh, "URL refresh failed; checkpoint preserved");
                break;
            }
        }
    }

    let (fetched, last_snap) = match stage_out {
        DownloadStageOutcome::Completed(f, snap) => (f, snap),
        DownloadStageOutcome::Paused(snap) => {
            if let Ok(paused) = transition(state, JobEvent::PauseRequested) {
                let preserved = resolve_preserved_progress(&ctx, Some(&snap), est_bytes);
                tracing::info!(
                    job_id = %ctx.job_id,
                    downloaded_bytes = preserved.downloaded_bytes,
                    percent = preserved.percent,
                    "job paused with checkpoint preserved"
                );
                persist_and_emit(&ctx, &paused, preserved, &event_tx).await;
            }
            return;
        }
        DownloadStageOutcome::Cancelled => {
            cancel_and_cleanup(&ctx, state, &work_dir, &event_tx).await;
            return;
        }
        DownloadStageOutcome::Failed(err, snap) => {
            let code = map_engine_error(&err);
            let preserve = is_retryable_download_error(&err);
            let preserved = resolve_preserved_progress(&ctx, Some(&snap), est_bytes);
            fail_job(&ctx, state, code, err.to_string(), preserved, &event_tx).await;
            if preserve {
                tracing::info!(
                    job_id = %ctx.job_id,
                    code = %code.as_str(),
                    downloaded_bytes = preserved.downloaded_bytes,
                    percent = preserved.percent,
                    "preserving work_dir and segment checkpoint after retryable failure"
                );
            } else {
                cleanup_work_dir_and_checkpoint(&ctx, &work_dir).await;
            }
            return;
        }
    };

    let (fetched_subs, mux_subs) = if matches!(fetched, FetchedMedia::AlreadyMuxed { .. }) {
        (Vec::new(), Vec::new())
    } else {
        match prepare_subtitles_for_pipeline(&ctx, &work_dir).await {
            Ok(pair) => pair,
            Err(crate::error::EngineError::Paused) => {
                if let Ok(paused) = transition(state, JobEvent::PauseRequested) {
                    let p = resolve_preserved_progress(&ctx, Some(&last_snap), est_bytes);
                    persist_and_emit(&ctx, &paused, p, &event_tx).await;
                }
                return;
            }
            Err(_) => return cancel_and_cleanup(&ctx, state, &work_dir, &event_tx).await,
        }
    };

    state = match transition(state.clone(), JobEvent::AllStreamsFetched) {
        Ok(s) => s,
        Err(e) => {
            let preserved = resolve_preserved_progress(&ctx, Some(&last_snap), est_bytes);
            fail_job(
                &ctx,
                state,
                ErrorCode::MuxFailed,
                e.to_string(),
                preserved,
                &event_tx,
            )
            .await;
            cleanup_work_dir_and_checkpoint(&ctx, &work_dir).await;
            return;
        }
    };

    let stage_metrics = StageMetrics::from(&last_snap);
    let expect_video = !ctx.media.container.is_audio_only();
    let mut tracker = MonotonicProgressTracker::new(1, 1);
    tracker.seed_initial(1, 1, last_snap.percent.max(96.0));
    let mux_snap = tracker.update_muxing(0.2);

    let (manifest_expected_duration, timeline) = match &fetched {
        FetchedMedia::Segments {
            video_files,
            audio_files,
            video_has_discontinuity,
            audio_has_discontinuity,
            expected_duration_secs,
            min_segment_duration_secs,
            ..
        } => {
            let count = if !video_files.is_empty() {
                Some(video_files.len())
            } else if !audio_files.is_empty() {
                Some(audio_files.len())
            } else {
                None
            };
            (
                *expected_duration_secs,
                SourceTimeline {
                    has_discontinuity: *video_has_discontinuity || *audio_has_discontinuity,
                    segment_count: count,
                    min_segment_duration_secs: *min_segment_duration_secs,
                },
            )
        }
        _ => (None, SourceTimeline::default()),
    };
    let expected_duration_secs = manifest_expected_duration.or(ctx.media.duration_secs);
    let plan_requires_audio = ctx.media.audio_meta.is_some()
        || matches!(
            &ctx.media.plan,
            vela_core::media_select::SelectedStreamPlan::YtdlpFallback {
                audio_language: Some(_),
                ..
            }
        );
    let (is_already_muxed, (downloaded_bytes, expect_audio, staged_path)) = match fetched {
        FetchedMedia::AlreadyMuxed {
            file_path,
            total_bytes,
        } => {
            persist_and_emit(
                &ctx,
                &state,
                ProgressSnapshotValues {
                    downloaded_bytes: total_bytes,
                    total_bytes_est: Some(total_bytes),
                    percent: mux_snap.percent,
                    metrics: stage_metrics,
                },
                &event_tx,
            )
            .await;
            (
                true,
                (total_bytes, !expect_video || plan_requires_audio, file_path),
            )
        }
        other => {
            let (dl_bytes, has_audio, mux_req) =
                build_mux_request(&ctx, &work_dir, other, mux_subs);
            persist_and_emit(
                &ctx,
                &state,
                ProgressSnapshotValues {
                    downloaded_bytes: dl_bytes,
                    total_bytes_est: Some(dl_bytes),
                    percent: mux_snap.percent,
                    metrics: stage_metrics,
                },
                &event_tx,
            )
            .await;
            let mux_res = run_cancellable_mux(&ctx, &mux_req).await;
            match mux_res {
                Ok(p) => (
                    false,
                    (
                        dl_bytes,
                        has_audio || !expect_video || plan_requires_audio,
                        p,
                    ),
                ),
                Err(ToolError::Cancelled) => {
                    cancel_and_cleanup(&ctx, state, &work_dir, &event_tx).await;
                    return;
                }
                Err(err) => {
                    let preserved =
                        resolve_preserved_progress(&ctx, Some(&last_snap), Some(dl_bytes));
                    fail_job(
                        &ctx,
                        state,
                        map_tool_error(&err),
                        err.to_string(),
                        preserved,
                        &event_tx,
                    )
                    .await;
                    cleanup_work_dir_and_checkpoint(&ctx, &work_dir).await;
                    return;
                }
            }
        }
    };

    state = match transition(state.clone(), JobEvent::MuxCompleted) {
        Ok(s) => s,
        Err(e) => {
            let preserved =
                resolve_preserved_progress(&ctx, Some(&last_snap), Some(downloaded_bytes));
            fail_job(
                &ctx,
                state,
                ErrorCode::VerifyFailed,
                e.to_string(),
                preserved,
                &event_tx,
            )
            .await;
            cleanup_work_dir_and_checkpoint(&ctx, &work_dir).await;
            return;
        }
    };
    let ver_snap = tracker.update_verifying(0.5);
    let verifying = ProgressSnapshotValues {
        downloaded_bytes,
        total_bytes_est: Some(downloaded_bytes),
        percent: ver_snap.percent,
        metrics: stage_metrics,
    };
    persist_and_emit(&ctx, &state, verifying, &event_tx).await;

    let expectation = VerifyExpectation {
        expect_video,
        expect_audio,
        expected_duration_secs,
        expected_profile: Some(ctx.media.format_profile),
        expected_container: Some(ctx.media.container),
        timeline,
    };
    let delivery = match verify_and_deliver(&ctx, &work_dir, staged_path, expectation).await {
        Ok(delivered) => delivered,
        Err(EngineError::Cancelled) => {
            cancel_and_cleanup(&ctx, state, &work_dir, &event_tx).await;
            return;
        }
        Err(EngineError::DeliveryPending) => {
            report_pending(&ctx, verifying, &event_tx).await;
            return;
        }
        Err(err) => {
            let preserved =
                resolve_preserved_progress(&ctx, Some(&last_snap), Some(downloaded_bytes));
            let code = match &err {
                EngineError::Tool(_) => ErrorCode::VerifyFailed,
                _ => map_engine_error(&err),
            };
            fail_job(&ctx, state, code, err.to_string(), preserved, &event_tx).await;
            cleanup_work_dir_and_checkpoint(&ctx, &work_dir).await;
            return;
        }
    };

    let delivery_warning = finalize_sidecar_subtitles(
        &ctx,
        &work_dir,
        std::path::Path::new(&delivery.target_path),
        &fetched_subs,
        is_already_muxed,
    )
    .await;
    let file_bytes = delivery.verified_bytes;
    let completed = match finish(&ctx.store, delivery, delivery_warning.clone()) {
        Ok(completed) => completed,
        Err(_) => {
            report_pending(&ctx, verifying, &event_tx).await;
            return;
        }
    };
    emit_progress(
        &ctx,
        &completed,
        ProgressSnapshotValues {
            downloaded_bytes: file_bytes,
            total_bytes_est: Some(file_bytes),
            percent: tracker.mark_completed().percent,
            metrics: stage_metrics,
        },
        delivery_warning,
        &event_tx,
    )
    .await;
    let _ = tokio::fs::remove_dir_all(&work_dir).await;
}

// The durable state stays verifying. No cleanup, retry or success notification until reconciliation.
async fn report_pending(
    ctx: &PipelineContext,
    progress: ProgressSnapshotValues,
    tx: &mpsc::Sender<JobProgressEvent>,
) {
    if let Ok(failed) = transition(
        JobState::Verifying,
        JobEvent::Fail {
            code: ErrorCode::IoFailed,
            user_message: EngineError::DeliveryPending.to_string(),
        },
    ) {
        emit_progress(ctx, &failed, progress, None, tx).await;
    }
}

async fn cancel_and_cleanup(
    ctx: &PipelineContext,
    state: JobState,
    work_dir: &std::path::Path,
    event_tx: &mpsc::Sender<JobProgressEvent>,
) {
    if let Ok(cancelled) = transition(state, JobEvent::CancelRequested) {
        tracing::warn!(job_id = %ctx.job_id, "job cancelled by user");
        persist_and_emit(ctx, &cancelled, ProgressSnapshotValues::default(), event_tx).await;
    }
    cleanup_work_dir_and_checkpoint(ctx, work_dir).await;
}

async fn cleanup_work_dir_and_checkpoint(ctx: &PipelineContext, work_dir: &std::path::Path) {
    let _ = tokio::fs::remove_dir_all(work_dir).await;
    let _ = ctx.store.delete_checkpoint_for_job(&ctx.job_id);
}
