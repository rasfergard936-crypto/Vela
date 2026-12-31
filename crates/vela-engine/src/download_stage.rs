use std::path::Path;
use std::sync::Arc;

use tokio::sync::{mpsc, watch};
use vela_core::media_select::{scoped_headers_from_pairs, SelectedStreamPlan};
use vela_core::progress::estimate_eta_from_progress;
use vela_core::state::JobState;
use vela_core::types::FormatProfile;
use vela_core::StreamKind;

use crate::dash_downloader::DashEngine;
use crate::direct_stream::DirectStreamSpec;
use crate::download_dispatch::{
    dispatch_resumed_plan, report_to_segments, run_direct_specs, run_inline_dash_manifest,
    run_inline_hls_media, run_ytdlp_fallback_stage, TransferRuntime,
};
use crate::error::EngineError;
use crate::hls_downloader::{DownloadProgress, HlsEngine};
use crate::pipeline_types::{FetchedMedia, JobProgressEvent, PipelineContext};
use crate::rate_control::{BandwidthLimiter, RegulatorConfig};
use crate::regulator::HostRegulator;

pub(crate) enum DownloadStageOutcome {
    Completed(FetchedMedia, DownloadProgress),
    Paused(DownloadProgress),
    Cancelled,
    Failed(EngineError, DownloadProgress),
}

pub(crate) async fn run_download_stage(
    ctx: &PipelineContext,
    work_dir: &Path,
    initial_progress: DownloadProgress,
    event_tx: &mpsc::Sender<JobProgressEvent>,
) -> DownloadStageOutcome {
    let (progress_tx, mut progress_rx) = watch::channel(initial_progress);
    let ctx_id = ctx.job_id.clone();
    let ctx_title = ctx.media.title.clone();
    let ctx_profile = ctx.media.format_profile;
    let ctx_engine = ctx.media.engine_kind;
    let ctx_thumb = ctx
        .media
        .thumbnail_url
        .as_ref()
        .map(|u| u.as_str().to_string());
    let ctx_dur = ctx.media.duration_secs;
    let ctx_summary = ctx.media.summary.clone();
    let ctx_out_dir = ctx.output_dir.to_string_lossy().into_owned();
    let tx_clone = event_tx.clone();
    let store_clone = Arc::clone(&ctx.store);

    let monitor = tokio::spawn(async move {
        let mut last_persisted_pct = -1.0_f64;
        while progress_rx.changed().await.is_ok() {
            let snap = progress_rx.borrow().clone();
            let eta_secs = if matches!(snap.state_label, "downloading" | "rate_limited") {
                estimate_eta_from_progress(
                    snap.downloaded_bytes,
                    snap.total_bytes_est,
                    snap.percent,
                    snap.smoothed_bytes_per_sec,
                )
            } else {
                None
            };
            let _ = tx_clone
                .send(JobProgressEvent {
                    job_id: ctx_id.clone(),
                    title: ctx_title.clone(),
                    format_profile: ctx_profile,
                    engine_kind: ctx_engine,
                    thumbnail_url: ctx_thumb.clone(),
                    duration_sec: ctx_dur,
                    summary: ctx_summary.clone(),
                    output_dir: ctx_out_dir.clone(),
                    state: snap.state_label.to_string(),
                    percent: snap.percent,
                    speed_bps: snap.smoothed_bytes_per_sec,
                    eta_secs,
                    video_done: snap.video_done,
                    video_total: snap.video_total,
                    audio_done: snap.audio_done,
                    audio_total: snap.audio_total,
                    rate_limit_hits: snap.rate_limit_hits,
                    downloaded_bytes: snap.downloaded_bytes,
                    total_bytes_est: snap.total_bytes_est,
                    output_path: None,
                    error_message: None,
                    delivery_warning: None,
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
    let result = match result {
        Ok(media) => crate::input_check::validate(ctx, media).await,
        Err(e) => Err(e),
    };
    let last_snap = progress_tx.borrow().clone();
    drop(progress_tx);
    let _ = monitor.await;

    match result {
        Ok(fetched) => DownloadStageOutcome::Completed(fetched, last_snap),
        Err(EngineError::Paused) => DownloadStageOutcome::Paused(last_snap),
        Err(EngineError::Cancelled) => DownloadStageOutcome::Cancelled,
        Err(err) => DownloadStageOutcome::Failed(err, last_snap),
    }
}

async fn dispatch_plan(
    ctx: &PipelineContext,
    work_dir: &Path,
    progress_tx: &watch::Sender<DownloadProgress>,
) -> Result<FetchedMedia, EngineError> {
    let reg_cfg = RegulatorConfig::for_profile(ctx.transfer_options.speed_profile);
    let regulator = ctx
        .shared_regulator
        .clone()
        .unwrap_or_else(|| Arc::new(HostRegulator::new(reg_cfg.clone())));
    let bw = ctx.shared_bandwidth_limiter.clone().unwrap_or_else(|| {
        Arc::new(BandwidthLimiter::new(
            ctx.transfer_options.max_bandwidth_bps(),
        ))
    });
    let runtime = TransferRuntime {
        reg_cfg,
        regulator: Arc::clone(&regulator),
        bw: Arc::clone(&bw),
    };

    if let Some(resume) = &ctx.resume_plan {
        return dispatch_resumed_plan(ctx, work_dir, progress_tx, runtime, resume).await;
    }

    match &ctx.media.plan {
        SelectedStreamPlan::HlsMaster { url, headers } => {
            let mut cfg = ctx.http_config.clone();
            if !headers.is_empty() {
                cfg.scoped_headers = Some(scoped_headers_from_pairs(url, headers));
            }
            let engine = HlsEngine::with_runtime(cfg, regulator, Some(bw))?;
            let prefer_mkv = ctx.media.format_profile == FormatProfile::MkvOriginal;
            let r = engine
                .resolve_and_download_master_controlled(
                    url,
                    prefer_mkv,
                    work_dir,
                    progress_tx,
                    ctx.stop_rx.clone(),
                    Some(Arc::clone(&ctx.store)),
                    Some(ctx.job_id.clone()),
                    headers.clone(),
                )
                .await?;
            Ok(report_to_segments(r))
        }
        SelectedStreamPlan::HlsSeparate {
            video_url,
            audio_url,
            video_headers,
            audio_headers,
        } => {
            let v_scoped = (!video_headers.is_empty())
                .then(|| scoped_headers_from_pairs(video_url, video_headers));
            let a_scoped = audio_url
                .as_ref()
                .filter(|_| !audio_headers.is_empty())
                .map(|u| scoped_headers_from_pairs(u, audio_headers));
            let engine = HlsEngine::with_runtime(ctx.http_config.clone(), regulator, Some(bw))?;
            let r = engine
                .download_hls_urls_controlled(
                    video_url,
                    audio_url.as_ref(),
                    v_scoped,
                    a_scoped,
                    video_headers.clone(),
                    audio_headers.clone(),
                    work_dir,
                    progress_tx,
                    ctx.stop_rx.clone(),
                    Some(Arc::clone(&ctx.store)),
                    Some(ctx.job_id.clone()),
                )
                .await?;
            Ok(report_to_segments(r))
        }
        SelectedStreamPlan::AudioOnlyHls {
            audio_url,
            audio_headers,
            ..
        } => {
            let mut cfg = ctx.http_config.clone();
            let scoped = if audio_headers.is_empty() {
                cfg.scoped_headers.clone()
            } else {
                let s = scoped_headers_from_pairs(audio_url, audio_headers);
                cfg.scoped_headers = Some(s.clone());
                Some(s)
            };
            let engine = HlsEngine::with_runtime(cfg.clone(), regulator, Some(bw))?;
            let client = crate::http_client::build_http_client(&cfg)?;
            let doc = crate::http_client::fetch_manifest_bytes_with_retry_policy(
                &client,
                audio_url,
                scoped.as_ref(),
                runtime.reg_cfg.max_retry_after.as_secs().max(1),
                Some(&ctx.stop_rx),
                cfg.allow_private_network,
            )
            .await?;
            let (store, jid) = (Some(Arc::clone(&ctx.store)), Some(ctx.job_id.clone()));
            let r = match vela_core::manifest::parse_hls_manifest(&doc.final_url, &doc.bytes)? {
                vela_core::manifest::ValidatedManifest::Media(media) => {
                    let spec = crate::download_dispatch::build_hls_spec(
                        StreamKind::Audio,
                        media,
                        work_dir.join("audio"),
                        &doc.final_url,
                        &audio_url.origin(),
                        audio_headers.clone(),
                        scoped,
                        &store,
                        &jid,
                    );
                    engine
                        .download_streams_controlled(
                            vec![spec],
                            progress_tx,
                            ctx.stop_rx.clone(),
                            0.0,
                        )
                        .await?
                }
                vela_core::manifest::ValidatedManifest::Master(_) => {
                    engine
                        .resolve_and_download_master_controlled(
                            audio_url,
                            false,
                            work_dir,
                            progress_tx,
                            ctx.stop_rx.clone(),
                            store,
                            jid,
                            audio_headers.clone(),
                        )
                        .await?
                }
            };
            let has_a = !r.audio_files.is_empty() || r.audio_init_file.is_some();
            Ok(FetchedMedia::Segments {
                video_init: None,
                video_files: Vec::new(),
                video_has_discontinuity: false,
                audio_init: if has_a {
                    r.audio_init_file
                } else {
                    r.video_init_file
                },
                audio_files: if has_a { r.audio_files } else { r.video_files },
                audio_has_discontinuity: if has_a {
                    r.audio_has_discontinuity
                } else {
                    r.video_has_discontinuity
                },
                expected_duration_secs: r.audio_duration_secs.or(r.video_duration_secs),
                min_segment_duration_secs: r
                    .audio_min_segment_duration_secs
                    .or(r.video_min_segment_duration_secs),
                total_bytes: r.total_bytes,
            })
        }
        SelectedStreamPlan::DashManifest {
            url,
            headers,
            format_profile,
            video_track_id,
            audio_track_id,
        } => {
            let mut cfg = ctx.http_config.clone();
            if !headers.is_empty() {
                cfg.scoped_headers = Some(scoped_headers_from_pairs(url, headers));
            }
            let engine = DashEngine::with_runtime(cfg, regulator, Some(bw), headers.clone())?;
            let (r, _copy_ok) = engine
                .download_dash_url_selected(
                    url,
                    *format_profile,
                    video_track_id.as_deref(),
                    audio_track_id.as_deref(),
                    work_dir,
                    progress_tx,
                    ctx.stop_rx.clone(),
                    Some(Arc::clone(&ctx.store)),
                    Some(ctx.job_id.clone()),
                    Some(ctx.initial_progress_pct),
                )
                .await?;
            Ok(report_to_segments(r))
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
            run_direct_specs(ctx, work_dir, progress_tx, runtime, specs).await
        }
        SelectedStreamPlan::AudioOnlyDirect {
            audio_url,
            audio_headers,
            expected_audio_bytes,
            ..
        } => {
            let specs = vec![DirectStreamSpec {
                kind: StreamKind::Audio,
                url: audio_url.clone(),
                scoped_headers: (!audio_headers.is_empty())
                    .then(|| scoped_headers_from_pairs(audio_url, audio_headers)),
                output_path: work_dir.join("audio_raw.bin"),
                expected_bytes: *expected_audio_bytes,
            }];
            run_direct_specs(ctx, work_dir, progress_tx, runtime, specs).await
        }
        SelectedStreamPlan::YtdlpFallback { .. } => {
            run_ytdlp_fallback_stage(ctx, work_dir, progress_tx, &ctx.media.plan).await
        }
        SelectedStreamPlan::InlineHlsMedia {
            base_url,
            raw_manifest,
            headers,
        } => {
            run_inline_hls_media(
                ctx,
                work_dir,
                progress_tx,
                runtime,
                base_url,
                raw_manifest,
                headers,
            )
            .await
        }
        SelectedStreamPlan::InlineDashManifest {
            base_url,
            raw_xml,
            headers,
            video_track_id,
            audio_track_id,
            ..
        } => {
            run_inline_dash_manifest(
                ctx,
                work_dir,
                progress_tx,
                runtime,
                base_url,
                raw_xml,
                headers,
                video_track_id.as_deref(),
                audio_track_id.as_deref(),
            )
            .await
        }
    }
}
