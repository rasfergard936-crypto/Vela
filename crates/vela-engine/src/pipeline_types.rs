use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};
use vela_core::bridge::redact_sensitive_log_text;
use vela_core::error::{CoreError, ErrorCode};
use vela_core::media_select::{ResolvedMedia, SelectedStreamPlan};
use vela_core::state::{transition, JobEvent, JobState};
use vela_core::types::{EngineKind, FormatProfile, TransferOptions};
use vela_core::StreamKind;
use vela_store::Store;
use vela_tools::error::ToolError;
use vela_tools::muxer::{MuxInput, MuxRequest, MuxSubtitleInput, MuxTrackMetadata};
use vela_tools::paths::ToolPaths;
use vela_tools::win_job::ProcessJob;

use crate::error::EngineError;
use crate::hls_downloader::DownloadProgress;
use crate::http_client::HttpClientConfig;
use crate::rate_control::{BandwidthLimiter, StopSignal};
use crate::recovery::ResumedJobPlan;
use crate::regulator::HostRegulator;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobProgressEvent {
    pub job_id: String,
    pub title: String,
    pub format_profile: FormatProfile,
    pub engine_kind: EngineKind,
    pub thumbnail_url: Option<String>,
    pub duration_sec: Option<f64>,
    pub summary: String,
    pub output_dir: String,
    pub state: String,
    pub percent: f64,
    pub speed_bps: f64,
    pub eta_secs: Option<u64>,
    pub video_done: usize,
    pub video_total: usize,
    pub audio_done: usize,
    pub audio_total: usize,
    pub rate_limit_hits: u64,
    pub downloaded_bytes: u64,
    pub total_bytes_est: Option<u64>,
    pub output_path: Option<String>,
    pub error_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_warning: Option<String>,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct StageMetrics {
    pub video_done: usize,
    pub video_total: usize,
    pub audio_done: usize,
    pub audio_total: usize,
    pub rate_limit_hits: u64,
}

impl From<&DownloadProgress> for StageMetrics {
    fn from(snap: &DownloadProgress) -> Self {
        Self {
            video_done: snap.video_done,
            video_total: snap.video_total,
            audio_done: snap.audio_done,
            audio_total: snap.audio_total,
            rate_limit_hits: snap.rate_limit_hits,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ProgressSnapshotValues {
    pub downloaded_bytes: u64,
    pub total_bytes_est: Option<u64>,
    pub percent: f64,
    pub metrics: StageMetrics,
}

pub(crate) fn is_retryable_download_error(err: &EngineError) -> bool {
    matches!(
        err,
        EngineError::RateLimitExhausted { .. }
            | EngineError::Http(_)
            | EngineError::StreamAborted(_)
            | EngineError::ContentLengthMismatch { .. }
            | EngineError::HttpStatus {
                status: 401 | 403 | 408 | 410 | 429 | 500..=599,
                ..
            }
    )
}

pub(crate) fn resolve_preserved_progress(
    ctx: &PipelineContext,
    snap: Option<&DownloadProgress>,
    fallback_est: Option<u64>,
) -> ProgressSnapshotValues {
    let job_rec = ctx.store.get_job(&ctx.job_id).ok();
    let streams = ctx
        .store
        .list_streams_for_job(&ctx.job_id)
        .unwrap_or_default();

    let mut stream_bytes = 0u64;
    let (mut v_done, mut v_total, mut a_done, mut a_total) = (0usize, 0usize, 0usize, 0usize);
    for s in &streams {
        stream_bytes = stream_bytes.saturating_add(s.bytes_done);
        let done = usize::try_from(s.done_segments).unwrap_or(usize::MAX);
        let total = usize::try_from(s.total_segments).unwrap_or(usize::MAX);
        match s.kind {
            StreamKind::Video => {
                v_done = v_done.saturating_add(done);
                v_total = v_total.saturating_add(total);
            }
            StreamKind::Audio | StreamKind::Subtitle => {
                a_done = a_done.saturating_add(done);
                a_total = a_total.saturating_add(total);
            }
        }
    }

    let mut downloaded_bytes = snap.map_or(0, |s| s.downloaded_bytes).max(stream_bytes);
    if let Some(ref j) = job_rec {
        downloaded_bytes = downloaded_bytes.max(j.downloaded_bytes);
    }

    let mut metrics = snap.map(StageMetrics::from).unwrap_or_default();
    metrics.video_done = metrics.video_done.max(v_done);
    metrics.video_total = metrics.video_total.max(v_total);
    metrics.audio_done = metrics.audio_done.max(a_done);
    metrics.audio_total = metrics.audio_total.max(a_total);

    let mut percent = snap
        .map_or(0.0, |s| s.percent)
        .max(ctx.initial_progress_pct);
    if let Some(ref j) = job_rec {
        percent = percent.max(j.progress_pct);
    }
    percent = percent.clamp(0.0, 100.0);

    let raw_est = snap
        .and_then(|s| s.total_bytes_est)
        .or(fallback_est)
        .or_else(|| {
            job_rec
                .as_ref()
                .and_then(|j| (j.total_bytes_est > 0).then_some(j.total_bytes_est))
        });
    let total_bytes_est = if downloaded_bytes > 0 {
        Some(raw_est.unwrap_or(downloaded_bytes).max(downloaded_bytes))
    } else {
        raw_est
    };

    ProgressSnapshotValues {
        downloaded_bytes,
        total_bytes_est,
        percent,
        metrics,
    }
}

pub(crate) async fn persist_and_emit(
    ctx: &PipelineContext,
    state: &JobState,
    progress: ProgressSnapshotValues,
    event_tx: &mpsc::Sender<JobProgressEvent>,
) {
    tracing::info!(
        job_id = %ctx.job_id,
        state = %state.label(),
        downloaded_bytes = progress.downloaded_bytes,
        percent = progress.percent,
        "job state transition"
    );
    if let Err(err) = ctx.store.update_job_state(
        &ctx.job_id,
        state,
        progress
            .total_bytes_est
            .unwrap_or(progress.downloaded_bytes),
        progress.downloaded_bytes,
        progress.percent,
    ) {
        tracing::warn!(job_id = %ctx.job_id, state = %state.label(), error = %err, "failed to persist job state");
    }
    emit_progress(ctx, state, progress, None, event_tx).await;
}

pub(crate) async fn emit_progress(
    ctx: &PipelineContext,
    state: &JobState,
    progress: ProgressSnapshotValues,
    delivery_warning: Option<String>,
    event_tx: &mpsc::Sender<JobProgressEvent>,
) {
    let output_path = match state {
        JobState::Completed { output_path, .. } => Some(output_path.to_string_lossy().into_owned()),
        _ => None,
    };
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
            percent: progress.percent,
            speed_bps: 0.0,
            eta_secs: None,
            video_done: progress.metrics.video_done,
            video_total: progress.metrics.video_total,
            audio_done: progress.metrics.audio_done,
            audio_total: progress.metrics.audio_total,
            rate_limit_hits: progress.metrics.rate_limit_hits,
            downloaded_bytes: progress.downloaded_bytes,
            total_bytes_est: progress.total_bytes_est,
            output_path,
            error_message: match state {
                JobState::Failed { user_message, .. } => Some(user_message.clone()),
                _ => None,
            },
            delivery_warning,
        })
        .await;
}

pub(crate) async fn fail_job(
    ctx: &PipelineContext,
    current: JobState,
    code: ErrorCode,
    message: String,
    progress: ProgressSnapshotValues,
    event_tx: &mpsc::Sender<JobProgressEvent>,
) {
    let safe_message = redact_sensitive_log_text(&message);
    tracing::error!(job_id = %ctx.job_id, code = %code.as_str(), error = %safe_message, "job failed");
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
    persist_and_emit(ctx, &failed, progress, event_tx).await;
}

pub struct PipelineContext {
    pub job_id: String,
    pub media: ResolvedMedia,
    pub output_dir: PathBuf,
    pub store: Arc<Store>,
    pub tools: ToolPaths,
    pub process_job: Arc<ProcessJob>,
    pub http_config: HttpClientConfig,
    pub transfer_options: TransferOptions,
    pub stop_rx: watch::Receiver<StopSignal>,
    pub initial_progress_pct: f64,
    pub resume_plan: Option<ResumedJobPlan>,
    pub shared_regulator: Option<Arc<HostRegulator>>,
    pub shared_bandwidth_limiter: Option<Arc<BandwidthLimiter>>,
}

pub(crate) enum FetchedMedia {
    Segments {
        video_init: Option<PathBuf>,
        video_files: Vec<PathBuf>,
        audio_init: Option<PathBuf>,
        audio_files: Vec<PathBuf>,
        video_has_discontinuity: bool,
        audio_has_discontinuity: bool,
        expected_duration_secs: Option<f64>,
        min_segment_duration_secs: Option<f64>,
        total_bytes: u64,
    },
    Files {
        video_file: Option<PathBuf>,
        audio_file: Option<PathBuf>,
        total_bytes: u64,
    },
    AlreadyMuxed {
        file_path: PathBuf,
        total_bytes: u64,
    },
}

pub(crate) fn map_engine_error(err: &EngineError) -> ErrorCode {
    match err {
        EngineError::Cancelled => ErrorCode::Cancelled,
        EngineError::RateLimitExhausted { .. } => ErrorCode::RateLimitExhausted,
        EngineError::IncompleteMedia | EngineError::ContentLengthMismatch { .. } => {
            ErrorCode::IntegrityMismatch
        }
        EngineError::Decryption(_) => ErrorCode::DecryptionFailed,
        EngineError::InsufficientDiskSpace { .. } => ErrorCode::InsufficientDiskSpace,
        EngineError::Core(CoreError::InvalidPath(_)) => ErrorCode::InvalidPath,
        EngineError::Core(CoreError::DrmProtected(_)) => ErrorCode::DrmProtected,
        EngineError::Core(
            CoreError::UnfinishedStream
            | CoreError::MultipleDashPeriods
            | CoreError::ManifestParseError(_),
        ) => ErrorCode::ManifestInvalid,
        EngineError::Io(_) | EngineError::Store(_) => ErrorCode::IoFailed,
        EngineError::Tool(tool_err) => map_tool_error(tool_err),
        _ => ErrorCode::NetworkFailed,
    }
}

pub(crate) fn map_tool_error(err: &ToolError) -> ErrorCode {
    match err {
        ToolError::DrmProtected(_) => ErrorCode::DrmProtected,
        ToolError::VerificationFailed(_) => ErrorCode::VerifyFailed,
        ToolError::Cancelled => ErrorCode::Cancelled,
        _ => ErrorCode::MuxFailed,
    }
}

pub(crate) fn build_mux_request(
    ctx: &PipelineContext,
    work_dir: &Path,
    fetched: FetchedMedia,
    subtitles: Vec<MuxSubtitleInput>,
) -> (u64, bool, MuxRequest) {
    let output_path = work_dir.join(format!("muxed.{}", ctx.media.container.extension()));
    let audio_metadata = ctx.media.audio_meta.as_ref().map(|am| MuxTrackMetadata {
        language_iso639_2: am.language_iso639_2.clone(),
        title: am.label.clone(),
    });
    match fetched {
        FetchedMedia::Segments {
            video_init,
            video_files,
            audio_init,
            audio_files,
            video_has_discontinuity,
            audio_has_discontinuity,
            expected_duration_secs: _,
            min_segment_duration_secs: _,
            total_bytes,
        } => {
            let has_video = !video_files.is_empty();
            let has_audio = !audio_files.is_empty();
            (
                total_bytes,
                has_audio,
                MuxRequest {
                    video: has_video.then_some(MuxInput::SegmentFiles {
                        init_file: video_init,
                        segments: video_files,
                        has_discontinuity: video_has_discontinuity,
                    }),
                    audio: has_audio.then_some(MuxInput::SegmentFiles {
                        init_file: audio_init,
                        segments: audio_files,
                        has_discontinuity: audio_has_discontinuity,
                    }),
                    subtitles,
                    audio_metadata,
                    output_path,
                    work_dir: work_dir.join("mux"),
                    container: ctx.media.container,
                    audio_copy_ok: ctx.media.audio_copy_ok,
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
                    video: video_file.map(MuxInput::SingleFile),
                    audio: audio_file.map(MuxInput::SingleFile),
                    subtitles,
                    audio_metadata,
                    output_path,
                    work_dir: work_dir.join("mux"),
                    container: ctx.media.container,
                    audio_copy_ok: ctx.media.audio_copy_ok,
                },
            )
        }
        FetchedMedia::AlreadyMuxed { .. } => unreachable!(),
    }
}

pub(crate) fn estimate_media_bytes(plan: &SelectedStreamPlan) -> Option<u64> {
    match plan {
        SelectedStreamPlan::DirectSeparate {
            expected_video_bytes,
            expected_audio_bytes,
            ..
        } => match (expected_video_bytes, expected_audio_bytes) {
            (Some(v), Some(a)) => Some(v.saturating_add(*a)),
            (Some(v), None) => Some(*v),
            (None, Some(a)) => Some(*a),
            (None, None) => None,
        },
        SelectedStreamPlan::AudioOnlyDirect {
            expected_audio_bytes,
            ..
        } => *expected_audio_bytes,
        _ => None,
    }
}
