use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use vela_core::error::ErrorCode;
use vela_core::media_select::{ResolvedMedia, SelectedStreamPlan};
use vela_core::types::{EngineKind, FormatProfile, TransferOptions};
use vela_store::Store;
use vela_tools::error::ToolError;
use vela_tools::muxer::{MuxInput, MuxRequest};
use vela_tools::paths::ToolPaths;
use vela_tools::win_job::ProcessJob;

use crate::error::EngineError;
use crate::hls_downloader::DownloadProgress;
use crate::http_client::HttpClientConfig;
use crate::output_path::allocate_unique_output_path;
use crate::rate_control::StopSignal;
use crate::recovery::ResumedJobPlan;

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
        EngineError::ContentLengthMismatch { .. } => ErrorCode::IntegrityMismatch,
        EngineError::Decryption(_) => ErrorCode::DecryptionFailed,
        EngineError::InsufficientDiskSpace { .. } => ErrorCode::InsufficientDiskSpace,
        EngineError::Core(vela_core::error::CoreError::InvalidPath(_)) => ErrorCode::InvalidPath,
        EngineError::Core(vela_core::error::CoreError::DrmProtected(_)) => ErrorCode::DrmProtected,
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
) -> (u64, bool, MuxRequest) {
    let output_path = allocate_unique_output_path(
        &ctx.output_dir,
        &ctx.media.sanitized_title,
        ctx.media.container.extension(),
    );
    match fetched {
        FetchedMedia::Segments {
            video_init,
            video_files,
            audio_init,
            audio_files,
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
                    }),
                    audio: has_audio.then_some(MuxInput::SegmentFiles {
                        init_file: audio_init,
                        segments: audio_files,
                    }),
                    subtitles: Vec::new(),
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
                    subtitles: Vec::new(),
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
