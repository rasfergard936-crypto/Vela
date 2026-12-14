use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use vela_core::error::ErrorCode;
use vela_core::media_select::ResolvedMedia;
use vela_core::types::EngineKind;
use vela_store::Store;
use vela_tools::error::ToolError;
use vela_tools::paths::ToolPaths;
use vela_tools::win_job::ProcessJob;

use crate::error::EngineError;
use crate::http_client::HttpClientConfig;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobProgressEvent {
    pub job_id: String,
    pub title: String,
    pub engine_kind: EngineKind,
    pub state: String,
    pub percent: f64,
    pub speed_bps: f64,
    pub video_done: usize,
    pub video_total: usize,
    pub audio_done: usize,
    pub audio_total: usize,
    pub downloaded_bytes: u64,
    pub total_bytes_est: Option<u64>,
    pub output_path: Option<String>,
    pub error_message: Option<String>,
}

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

pub(crate) fn map_engine_error(err: &EngineError) -> ErrorCode {
    match err {
        EngineError::Cancelled => ErrorCode::Cancelled,
        EngineError::RateLimitExhausted { .. } => ErrorCode::RateLimitExhausted,
        EngineError::ContentLengthMismatch { .. } => ErrorCode::IntegrityMismatch,
        EngineError::Decryption(_) => ErrorCode::DecryptionFailed,
        EngineError::Io(_) => ErrorCode::IoFailed,
        EngineError::Tool(tool_err) => map_tool_error(tool_err),
        _ => ErrorCode::NetworkFailed,
    }
}

pub(crate) fn map_tool_error(err: &ToolError) -> ErrorCode {
    match err {
        ToolError::DrmProtected(_) => ErrorCode::DrmProtected,
        ToolError::VerificationFailed(_) => ErrorCode::VerifyFailed,
        _ => ErrorCode::MuxFailed,
    }
}
