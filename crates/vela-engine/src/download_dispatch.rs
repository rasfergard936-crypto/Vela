use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::{mpsc, watch};
use vela_core::manifest::{parse_hls_manifest, ValidatedManifest};
use vela_core::media_select::scoped_headers_from_pairs;
use vela_core::url::{Origin, SafeHttpUrl, ScopedHeaders};
use vela_core::StreamKind;
use vela_store::Store;
use vela_tools::ytdlp_fallback::{
    download_with_ytdlp_fallback, YtdlpDownloadRequest, YtdlpProgressEvent, YtdlpStopSignal,
};

use crate::checkpoint::CheckpointHandle;
use crate::dash_downloader::DashEngine;
use crate::direct_range::DirectRangeConfig;
use crate::direct_stream::{
    download_direct_streams_with_options, DirectStreamOptions, DirectStreamSpec,
};
use crate::error::EngineError;
use crate::hls_downloader::{DownloadProgress, StreamSpec};
use crate::http_client::build_http_client;
use crate::pipeline_types::{FetchedMedia, PipelineContext};
use crate::rate_control::{BandwidthLimiter, RegulatorConfig, StopSignal};
use crate::recovery::ResumedJobPlan;
use crate::regulator::HostRegulator;
use crate::segment_worker::KeyCache;
use crate::segmented::{run_segmented_streams, SegmentedRunOptions};

pub(crate) async fn dispatch_resumed_plan(
    ctx: &PipelineContext,
    work_dir: &Path,
    progress_tx: &watch::Sender<DownloadProgress>,
    runtime: TransferRuntime,
    resume: &ResumedJobPlan,
) -> Result<FetchedMedia, EngineError> {
    match resume {
        ResumedJobPlan::Segmented {
            mode_label,
            streams,
            ..
        } => {
            let mut specs = streams.clone();
            for spec in &mut specs {
                spec.checkpoint = Some(CheckpointHandle {
                    store: Arc::clone(&ctx.store),
                    job_id: ctx.job_id.clone(),
                    stream_id: format!("{}:{}", ctx.job_id, spec.kind.as_str()),
                });
            }
            let client = build_http_client(&ctx.http_config)?;
            let max_retry_after_secs = runtime.reg_cfg.max_retry_after.as_secs().max(1);
            let r = run_segmented_streams(
                specs,
                SegmentedRunOptions {
                    client,
                    regulator: runtime.regulator,
                    bandwidth_limiter: Some(runtime.bw),
                    key_cache: KeyCache::default(),
                    max_retry_after_secs,
                    mode_label,
                    initial_min_pct: ctx.initial_progress_pct,
                    progress_tx: progress_tx.clone(),
                    stop_rx: ctx.stop_rx.clone(),
                    allow_private_network: ctx.http_config.allow_private_network,
                },
            )
            .await?;
            Ok(report_to_segments(r))
        }
        ResumedJobPlan::DirectRange { specs, .. } => {
            run_direct_specs(ctx, work_dir, progress_tx, runtime, specs.clone()).await
        }
    }
}

pub(crate) async fn run_direct_specs(
    ctx: &PipelineContext,
    work_dir: &Path,
    progress_tx: &watch::Sender<DownloadProgress>,
    runtime: TransferRuntime,
    specs: Vec<DirectStreamSpec>,
) -> Result<FetchedMedia, EngineError> {
    let opts = DirectStreamOptions {
        regulator: runtime.regulator,
        bandwidth_limiter: Some(runtime.bw),
        range_config: DirectRangeConfig::default(),
        stop_rx: ctx.stop_rx.clone(),
        store: Some(Arc::clone(&ctx.store)),
        job_id: Some(ctx.job_id.clone()),
        work_dir: Some(work_dir.to_path_buf()),
    };
    let r =
        download_direct_streams_with_options(&ctx.http_config, specs, opts, progress_tx).await?;
    Ok(FetchedMedia::Files {
        video_file: r.video_file,
        audio_file: r.audio_file,
        total_bytes: r.total_bytes,
    })
}

pub(crate) async fn run_ytdlp_fallback_stage(
    ctx: &PipelineContext,
    work_dir: &Path,
    progress_tx: &watch::Sender<DownloadProgress>,
    plan: &vela_core::media_select::SelectedStreamPlan,
) -> Result<FetchedMedia, EngineError> {
    let vela_core::media_select::SelectedStreamPlan::YtdlpFallback {
        source_url,
        format_profile,
        quality_max_height,
        audio_language,
        audio_prefer_original,
        subtitle_langs,
        include_auto_subs,
        subtitle_delivery,
    } = plan
    else {
        return Err(EngineError::StreamAborted(
            "expected YtdlpFallback plan".to_string(),
        ));
    };
    let (
        format_profile,
        quality_max_height,
        audio_prefer_original,
        include_auto_subs,
        subtitle_delivery,
    ) = (
        *format_profile,
        *quality_max_height,
        *audio_prefer_original,
        *include_auto_subs,
        *subtitle_delivery,
    );
    let audio_language = audio_language.as_deref();
    let subtitle_langs = subtitle_langs.as_slice();
    let (fb_tx, mut fb_rx) = mpsc::channel::<YtdlpProgressEvent>(64);
    let (yt_stop_tx, yt_stop_rx) = watch::channel(map_stop_signal(*ctx.stop_rx.borrow()));

    let mut parent_stop = ctx.stop_rx.clone();
    let stop_bridge = tokio::spawn(async move {
        while parent_stop.changed().await.is_ok() {
            let sig = map_stop_signal(*parent_stop.borrow());
            let _ = yt_stop_tx.send(sig);
            if sig != YtdlpStopSignal::Running {
                break;
            }
        }
    });

    let p_tx = progress_tx.clone();
    let init_pct = ctx.initial_progress_pct;
    let prog_bridge = tokio::spawn(async move {
        let mut max_pct = init_pct;
        while let Some(ev) = fb_rx.recv().await {
            let raw_pct = match ev.total_bytes {
                Some(t) if t > 0 => ((ev.downloaded_bytes as f64 / t as f64) * 96.0).min(96.0),
                _ => max_pct,
            };
            max_pct = max_pct.max(raw_pct);
            let _ = p_tx.send(DownloadProgress {
                state_label: "downloading",
                percent: max_pct,
                smoothed_bytes_per_sec: ev.speed_bps,
                video_done: ev.fragment_index.unwrap_or(0) as usize,
                video_total: ev.fragment_count.unwrap_or(0) as usize,
                audio_done: 0,
                audio_total: 0,
                downloaded_bytes: ev.downloaded_bytes,
                total_bytes_est: ev.total_bytes,
                rate_limit_hits: 0,
            });
        }
    });

    let res = download_with_ytdlp_fallback(
        &ctx.tools.yt_dlp,
        &ctx.process_job,
        &YtdlpDownloadRequest {
            source_url: source_url.clone(),
            work_dir: work_dir.to_path_buf(),
            ffmpeg_path: ctx.tools.ffmpeg.clone(),
            format_profile,
            max_bandwidth_bps: ctx.transfer_options.max_bandwidth_bps(),
            quality_max_height,
            audio_language: audio_language.map(str::to_string),
            audio_prefer_original,
            subtitle_langs: subtitle_langs.to_vec(),
            include_auto_subs,
            subtitle_delivery,
        },
        fb_tx,
        yt_stop_rx,
    )
    .await;

    stop_bridge.abort();
    let _ = prog_bridge.await;

    let out = res?;
    Ok(FetchedMedia::AlreadyMuxed {
        file_path: out.file_path,
        total_bytes: out.total_bytes,
    })
}

fn map_stop_signal(sig: StopSignal) -> YtdlpStopSignal {
    match sig {
        StopSignal::Running => YtdlpStopSignal::Running,
        StopSignal::Pause => YtdlpStopSignal::Pause,
        StopSignal::Cancel => YtdlpStopSignal::Cancel,
    }
}

pub(crate) struct TransferRuntime {
    pub reg_cfg: RegulatorConfig,
    pub regulator: Arc<HostRegulator>,
    pub bw: Arc<BandwidthLimiter>,
}

pub(crate) async fn run_inline_hls_media(
    ctx: &PipelineContext,
    work_dir: &Path,
    progress_tx: &watch::Sender<DownloadProgress>,
    runtime: TransferRuntime,
    base_url: &SafeHttpUrl,
    raw_manifest: &str,
    headers: &[(String, String)],
) -> Result<FetchedMedia, EngineError> {
    let ValidatedManifest::Media(media) = parse_hls_manifest(base_url, raw_manifest.as_bytes())?
    else {
        return Err(EngineError::StreamAborted(
            "expected inline HLS media playlist".to_string(),
        ));
    };

    let kind = if ctx.media.format_profile.is_audio_only() {
        StreamKind::Audio
    } else {
        StreamKind::Video
    };
    let scoped = (!headers.is_empty()).then(|| scoped_headers_from_pairs(base_url, headers));
    let sub_dir = if kind == StreamKind::Audio {
        "audio"
    } else {
        "video"
    };
    let spec = StreamSpec {
        kind,
        manifest: media,
        output_dir: work_dir.join(sub_dir),
        base_url: base_url.clone(),
        request_origin: base_url.origin(),
        raw_headers: headers.to_vec(),
        scoped_headers: scoped,
        checkpoint: Some(CheckpointHandle {
            store: Arc::clone(&ctx.store),
            job_id: ctx.job_id.clone(),
            stream_id: format!("{}:{}", ctx.job_id, kind.as_str()),
        }),
        pre_completed_segments: 0,
        pre_completed_bytes: 0,
        pre_verified_seqs: std::collections::HashSet::new(),
    };

    let client = build_http_client(&ctx.http_config)?;
    let max_retry_after_secs = runtime.reg_cfg.max_retry_after.as_secs().max(1);
    let r = run_segmented_streams(
        vec![spec],
        SegmentedRunOptions {
            client,
            regulator: runtime.regulator,
            bandwidth_limiter: Some(runtime.bw),
            key_cache: KeyCache::default(),
            max_retry_after_secs,
            mode_label: "hls",
            initial_min_pct: ctx.initial_progress_pct,
            progress_tx: progress_tx.clone(),
            stop_rx: ctx.stop_rx.clone(),
            allow_private_network: ctx.http_config.allow_private_network,
        },
    )
    .await?;

    Ok(FetchedMedia::Segments {
        video_init: r.video_init_file,
        video_files: r.video_files,
        audio_init: r.audio_init_file,
        audio_files: r.audio_files,
        video_has_discontinuity: r.video_has_discontinuity,
        audio_has_discontinuity: r.audio_has_discontinuity,
        expected_duration_secs: r.video_duration_secs.or(r.audio_duration_secs),
        min_segment_duration_secs: r
            .video_min_segment_duration_secs
            .or(r.audio_min_segment_duration_secs),
        total_bytes: r.total_bytes,
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_inline_dash_manifest(
    ctx: &PipelineContext,
    work_dir: &Path,
    progress_tx: &watch::Sender<DownloadProgress>,
    runtime: TransferRuntime,
    base_url: &SafeHttpUrl,
    raw_xml: &str,
    headers: &[(String, String)],
    video_track_id: Option<&str>,
    audio_track_id: Option<&str>,
) -> Result<FetchedMedia, EngineError> {
    let mut cfg = ctx.http_config.clone();
    if !headers.is_empty() {
        cfg.scoped_headers = Some(scoped_headers_from_pairs(base_url, headers));
    }
    let engine =
        DashEngine::with_runtime(cfg, runtime.regulator, Some(runtime.bw), headers.to_vec())?;
    let (r, _copy_ok) = engine
        .download_dash_manifest_bytes_selected(
            base_url,
            base_url.origin(),
            raw_xml.as_bytes(),
            ctx.media.format_profile,
            video_track_id,
            audio_track_id,
            work_dir,
            progress_tx,
            ctx.stop_rx.clone(),
            Some(Arc::clone(&ctx.store)),
            Some(ctx.job_id.clone()),
            Some(ctx.initial_progress_pct),
        )
        .await?;
    Ok(FetchedMedia::Segments {
        video_init: r.video_init_file,
        video_files: r.video_files,
        audio_init: r.audio_init_file,
        audio_files: r.audio_files,
        video_has_discontinuity: r.video_has_discontinuity,
        audio_has_discontinuity: r.audio_has_discontinuity,
        expected_duration_secs: r.video_duration_secs.or(r.audio_duration_secs),
        min_segment_duration_secs: r
            .video_min_segment_duration_secs
            .or(r.audio_min_segment_duration_secs),
        total_bytes: r.total_bytes,
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_hls_spec(
    kind: StreamKind,
    manifest: vela_core::manifest::MediaPlaylist,
    output_dir: PathBuf,
    base_url: &SafeHttpUrl,
    request_origin: &Origin,
    raw_headers: Vec<(String, String)>,
    scoped_headers: Option<ScopedHeaders>,
    store: &Option<Arc<Store>>,
    job_id: &Option<String>,
) -> StreamSpec {
    let checkpoint = store
        .as_ref()
        .zip(job_id.as_ref())
        .map(|(st, jid)| CheckpointHandle {
            store: Arc::clone(st),
            job_id: jid.clone(),
            stream_id: format!("{jid}:{}", kind.as_str()),
        });
    StreamSpec {
        kind,
        manifest,
        output_dir,
        base_url: base_url.clone(),
        request_origin: request_origin.clone(),
        raw_headers,
        scoped_headers,
        checkpoint,
        pre_completed_segments: 0,
        pre_completed_bytes: 0,
        pre_verified_seqs: std::collections::HashSet::new(),
    }
}

pub(crate) fn report_to_segments(r: crate::segmented::DownloadReport) -> FetchedMedia {
    FetchedMedia::Segments {
        video_init: r.video_init_file,
        video_files: r.video_files,
        audio_init: r.audio_init_file,
        audio_files: r.audio_files,
        video_has_discontinuity: r.video_has_discontinuity,
        audio_has_discontinuity: r.audio_has_discontinuity,
        expected_duration_secs: r.video_duration_secs.or(r.audio_duration_secs),
        min_segment_duration_secs: r
            .video_min_segment_duration_secs
            .or(r.audio_min_segment_duration_secs),
        total_bytes: r.total_bytes,
    }
}
