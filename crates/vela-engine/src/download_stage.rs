use std::path::Path;
use std::sync::Arc;

use tokio::sync::{mpsc, watch};
use vela_core::media_select::{scoped_headers_from_pairs, SelectedStreamPlan};
use vela_core::state::JobState;
use vela_core::StreamKind;

use crate::direct_stream::{download_direct_streams, DirectStreamSpec};
use crate::error::EngineError;
use crate::hls_downloader::{DownloadProgress, HlsEngine};
use crate::pipeline_types::{FetchedMedia, JobProgressEvent, PipelineContext};
use crate::regulator::RegulatorConfig;

pub(crate) async fn run_download_stage(
    ctx: &PipelineContext,
    work_dir: &Path,
    event_tx: &mpsc::Sender<JobProgressEvent>,
) -> Result<FetchedMedia, EngineError> {
    let (progress_tx, mut progress_rx) = watch::channel(DownloadProgress::default());
    let ctx_id = ctx.job_id.clone();
    let ctx_title = ctx.media.title.clone();
    let ctx_engine = ctx.media.engine_kind;
    let tx_clone = event_tx.clone();
    let store_clone = Arc::clone(&ctx.store);

    let monitor = tokio::spawn(async move {
        let mut last_persisted_pct = -1.0_f64;
        while progress_rx.changed().await.is_ok() {
            let snap = progress_rx.borrow().clone();
            let _ = tx_clone
                .send(JobProgressEvent {
                    job_id: ctx_id.clone(),
                    title: ctx_title.clone(),
                    engine_kind: ctx_engine,
                    state: snap.state_label.to_string(),
                    percent: snap.percent,
                    speed_bps: snap.smoothed_bytes_per_sec,
                    video_done: snap.video_done,
                    video_total: snap.video_total,
                    audio_done: snap.audio_done,
                    audio_total: snap.audio_total,
                    downloaded_bytes: snap.downloaded_bytes,
                    total_bytes_est: snap.total_bytes_est,
                    output_path: None,
                    error_message: None,
                })
                .await;

            if snap.percent - last_persisted_pct >= 2.0 {
                last_persisted_pct = snap.percent;
                let persisted_state = if snap.state_label == "rate_limited" {
                    JobState::RateLimited {
                        resume_at_ms: 0,
                        retry_count: u32::try_from(snap.rate_limit_hits).unwrap_or(u32::MAX),
                    }
                } else {
                    JobState::Downloading
                };
                if let Err(err) = store_clone.update_job_state(
                    &ctx_id,
                    &persisted_state,
                    snap.total_bytes_est.unwrap_or(snap.downloaded_bytes),
                    snap.downloaded_bytes,
                    snap.percent,
                ) {
                    tracing::warn!(job_id = %ctx_id, error = %err, "failed to persist download progress");
                }
            }
        }
    });

    let result = dispatch_plan(ctx, work_dir, &progress_tx).await;
    drop(progress_tx);
    let _ = monitor.await;
    result
}

async fn dispatch_plan(
    ctx: &PipelineContext,
    work_dir: &Path,
    progress_tx: &watch::Sender<DownloadProgress>,
) -> Result<FetchedMedia, EngineError> {
    match &ctx.media.plan {
        SelectedStreamPlan::HlsMaster { url, headers } => {
            let mut cfg = ctx.http_config.clone();
            if !headers.is_empty() {
                cfg.scoped_headers = Some(scoped_headers_from_pairs(url, headers));
            }
            let engine = HlsEngine::new(cfg, RegulatorConfig::default())?;
            let r = engine
                .resolve_and_download_master(url, work_dir, progress_tx, ctx.cancel_rx.clone())
                .await?;
            Ok(FetchedMedia::Segments {
                video_init: r.video_init_file,
                video_files: r.video_files,
                audio_init: r.audio_init_file,
                audio_files: r.audio_files,
                total_bytes: r.total_bytes,
            })
        }
        SelectedStreamPlan::HlsSeparate {
            video_url,
            audio_url,
            video_headers,
            ..
        } => {
            let mut cfg = ctx.http_config.clone();
            if !video_headers.is_empty() {
                cfg.scoped_headers = Some(scoped_headers_from_pairs(video_url, video_headers));
            }
            let engine = HlsEngine::new(cfg, RegulatorConfig::default())?;
            let r = engine
                .download_hls_urls(
                    video_url,
                    audio_url.as_ref(),
                    work_dir,
                    progress_tx,
                    ctx.cancel_rx.clone(),
                )
                .await?;
            Ok(FetchedMedia::Segments {
                video_init: r.video_init_file,
                video_files: r.video_files,
                audio_init: r.audio_init_file,
                audio_files: r.audio_files,
                total_bytes: r.total_bytes,
            })
        }
        SelectedStreamPlan::DirectSeparate {
            video_url,
            audio_url,
            video_headers,
            audio_headers,
            expected_video_bytes,
            expected_audio_bytes,
        } => {
            let mut specs = vec![DirectStreamSpec {
                kind: StreamKind::Video,
                url: video_url.clone(),
                scoped_headers: (!video_headers.is_empty())
                    .then(|| scoped_headers_from_pairs(video_url, video_headers)),
                output_path: work_dir.join("video_raw.bin"),
                expected_bytes: *expected_video_bytes,
            }];
            if let Some(a_url) = audio_url {
                specs.push(DirectStreamSpec {
                    kind: StreamKind::Audio,
                    url: a_url.clone(),
                    scoped_headers: (!audio_headers.is_empty())
                        .then(|| scoped_headers_from_pairs(a_url, audio_headers)),
                    output_path: work_dir.join("audio_raw.bin"),
                    expected_bytes: *expected_audio_bytes,
                });
            }
            let r = download_direct_streams(
                &ctx.http_config,
                specs,
                progress_tx,
                ctx.cancel_rx.clone(),
            )
            .await?;
            let video_file = r.video_file.ok_or_else(|| {
                EngineError::StreamAborted("missing downloaded video file".to_string())
            })?;
            Ok(FetchedMedia::Files {
                video_file,
                audio_file: r.audio_file,
                total_bytes: r.total_bytes,
            })
        }
    }
}
