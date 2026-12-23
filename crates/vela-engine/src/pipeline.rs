use tokio::sync::mpsc;
use vela_core::error::ErrorCode;
use vela_core::progress::MonotonicProgressTracker;
use vela_core::state::{transition, JobEvent, JobState};
use vela_tools::error::ToolError;
use vela_tools::verifier::{verify_media_fast, VerifyExpectation};

use crate::direct_io::rename_with_av_retry;
use crate::download_stage::{run_download_stage, DownloadStageOutcome};
use crate::hls_downloader::DownloadProgress;
use crate::output_path::{allocate_unique_output_path, parse_safe_output_dir};
pub use crate::pipeline_resume::{resume_job_pipeline, resume_job_pipeline_with_runtime};
use crate::pipeline_types::{
    build_mux_request, estimate_media_bytes, fail_job, is_retryable_download_error,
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
    persist_and_emit(&ctx, &state, init_prog, None, None, &event_tx).await;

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

    let mut stage_out =
        run_download_stage(&ctx, &work_dir, initial_dl_progress.clone(), &event_tx).await;
    if let DownloadStageOutcome::Failed(ref err, _) = stage_out {
        if ctx.resume_plan.is_some() && is_url_expired_error(err) {
            tracing::info!(job_id = %ctx.job_id, error = %err, "attempting URL refresh on expired resumed job");
            match refresh_resumed_plan_urls(&ctx, &work_dir).await {
                Ok(Some(fresh_plan)) => {
                    ctx.resume_plan = Some(fresh_plan);
                    stage_out =
                        run_download_stage(&ctx, &work_dir, initial_dl_progress, &event_tx).await;
                }
                Ok(None) => {}
                Err(refresh_err) => {
                    tracing::warn!(job_id = %ctx.job_id, error = %refresh_err, "URL refresh failed; checkpoint preserved");
                }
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
                persist_and_emit(&ctx, &paused, preserved, None, None, &event_tx).await;
            }
            return;
        }
        DownloadStageOutcome::Cancelled => {
            if let Ok(cancelled) = transition(state, JobEvent::CancelRequested) {
                tracing::warn!(job_id = %ctx.job_id, "job cancelled by user");
                persist_and_emit(
                    &ctx,
                    &cancelled,
                    ProgressSnapshotValues::default(),
                    None,
                    None,
                    &event_tx,
                )
                .await;
            }
            let _ = tokio::fs::remove_dir_all(&work_dir).await;
            let _ = ctx.store.delete_checkpoint_for_job(&ctx.job_id);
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
                let _ = tokio::fs::remove_dir_all(&work_dir).await;
                let _ = ctx.store.delete_checkpoint_for_job(&ctx.job_id);
            }
            return;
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
            let _ = tokio::fs::remove_dir_all(&work_dir).await;
            return;
        }
    };

    let stage_metrics = StageMetrics::from(&last_snap);
    let expect_video = !ctx.media.container.is_audio_only();
    let mut tracker = MonotonicProgressTracker::new(1, 1);
    tracker.seed_initial(1, 1, last_snap.percent.max(96.0));
    let mux_snap = tracker.update_muxing(0.2);

    let manifest_expected_duration = match &fetched {
        FetchedMedia::Segments {
            expected_duration_secs,
            ..
        } => *expected_duration_secs,
        _ => None,
    };
    let expected_duration_secs = manifest_expected_duration.or(ctx.media.duration_secs);
    let (is_already_muxed, fetched_subs, (downloaded_bytes, expect_audio, final_path)) =
        match fetched {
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
                    let preserved =
                        resolve_preserved_progress(&ctx, Some(&last_snap), Some(total_bytes));
                    fail_job(
                        &ctx,
                        state,
                        ErrorCode::IoFailed,
                        err.to_string(),
                        preserved,
                        &event_tx,
                    )
                    .await;
                    let _ = tokio::fs::remove_dir_all(&work_dir).await;
                    return;
                }
                (true, Vec::new(), (total_bytes, !expect_video, dest))
            }
            other => {
                let (fetched_subs, mux_subs) =
                    prepare_subtitles_for_pipeline(&ctx, &work_dir).await;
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
                    None,
                    None,
                    &event_tx,
                )
                .await;
                let mux_res = run_cancellable_mux(&ctx, &mux_req).await;
                match mux_res {
                    Ok(p) => (
                        false,
                        fetched_subs,
                        (dl_bytes, has_audio || !expect_video, p),
                    ),
                    Err(ToolError::Cancelled) => {
                        if let Ok(cancelled) = transition(state, JobEvent::CancelRequested) {
                            persist_and_emit(
                                &ctx,
                                &cancelled,
                                ProgressSnapshotValues::default(),
                                None,
                                None,
                                &event_tx,
                            )
                            .await;
                        }
                        let _ = tokio::fs::remove_dir_all(&work_dir).await;
                        let _ = ctx.store.delete_checkpoint_for_job(&ctx.job_id);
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
                        let _ = tokio::fs::remove_dir_all(&work_dir).await;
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
            let _ = tokio::fs::remove_dir_all(&work_dir).await;
            return;
        }
    };
    let ver_snap = tracker.update_verifying(0.5);
    persist_and_emit(
        &ctx,
        &state,
        ProgressSnapshotValues {
            downloaded_bytes,
            total_bytes_est: Some(downloaded_bytes),
            percent: ver_snap.percent,
            metrics: stage_metrics,
        },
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
            expected_duration_secs,
        },
    )
    .await
    {
        Ok(v) => v,
        Err(err) => {
            let _ = tokio::fs::remove_file(&final_path).await;
            let preserved =
                resolve_preserved_progress(&ctx, Some(&last_snap), Some(downloaded_bytes));
            fail_job(
                &ctx,
                state,
                ErrorCode::VerifyFailed,
                err.to_string(),
                preserved,
                &event_tx,
            )
            .await;
            let _ = tokio::fs::remove_dir_all(&work_dir).await;
            return;
        }
    };

    finalize_sidecar_subtitles(
        &ctx,
        &work_dir,
        &final_path,
        &fetched_subs,
        is_already_muxed,
    )
    .await;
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
            ProgressSnapshotValues {
                downloaded_bytes: verified.file_bytes,
                total_bytes_est: Some(verified.file_bytes),
                percent: done_snap.percent,
                metrics: stage_metrics,
            },
            Some(out_str),
            None,
            &event_tx,
        )
        .await;
    }
}
