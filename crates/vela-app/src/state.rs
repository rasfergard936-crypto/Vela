use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::{watch, Mutex};
use vela_core::media_select::ResolvedMedia;
use vela_core::types::{EngineKind, FormatProfile, SpeedProfile, TransferOptions};
use vela_engine::rate_control::StopSignal;
use vela_store::models::JobRecord;
use vela_store::Store;
use vela_tools::paths::{ToolPaths, ToolStatus};
use vela_tools::win_job::ProcessJob;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolStatusDto {
    pub bin_dir: String,
    pub yt_dlp_ready: bool,
    pub ffmpeg_ready: bool,
    pub ffprobe_ready: bool,
    pub all_ready: bool,
}

impl From<ToolStatus> for ToolStatusDto {
    fn from(s: ToolStatus) -> Self {
        let all_ready = s.all_ready();
        Self {
            bin_dir: s.bin_dir,
            yt_dlp_ready: s.yt_dlp_ready,
            ffmpeg_ready: s.ffmpeg_ready,
            ffprobe_ready: s.ffprobe_ready,
            all_ready,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolInstallProgressDto {
    pub step: String,
    pub percent: f64,
    pub done: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TransferSettingsDto {
    pub speed_profile: SpeedProfile,
    pub max_bandwidth_mbps: Option<u32>,
}

impl From<&TransferSettingsDto> for TransferOptions {
    fn from(dto: &TransferSettingsDto) -> Self {
        Self {
            speed_profile: dto.speed_profile,
            max_bandwidth_mbps: dto.max_bandwidth_mbps.filter(|&v| v > 0),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedMediaDto {
    pub token: String,
    pub source_url: String,
    pub title: String,
    pub sanitized_title: String,
    pub duration_secs: Option<f64>,
    pub thumbnail_url: Option<String>,
    pub summary: String,
    pub container: String,
    pub format_profile: FormatProfile,
    pub engine_kind: EngineKind,
    pub default_output_dir: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobSummaryDto {
    pub id: String,
    pub title: String,
    pub source_url: String,
    pub format_profile: FormatProfile,
    pub engine_kind: EngineKind,
    pub state: String,
    pub progress_pct: f64,
    pub downloaded_bytes: u64,
    pub total_bytes_est: u64,
    pub output_path: Option<String>,
    pub error_message: Option<String>,
    pub duration_sec: Option<f64>,
}

impl From<JobRecord> for JobSummaryDto {
    fn from(r: JobRecord) -> Self {
        let error_message = match &r.state {
            vela_core::state::JobState::Failed { user_message, .. } => Some(user_message.clone()),
            _ => None,
        };
        Self {
            id: r.id,
            title: r.title,
            source_url: r.source_url,
            format_profile: r.format_profile,
            engine_kind: r.engine_kind,
            state: r.state.label().to_string(),
            progress_pct: r.progress_pct,
            downloaded_bytes: r.downloaded_bytes,
            total_bytes_est: r.total_bytes_est,
            output_path: r.output_path,
            error_message,
            duration_sec: r.duration_sec,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedEntry {
    pub source_url: String,
    pub media: ResolvedMedia,
}

pub struct AppState {
    pub store: Arc<Store>,
    pub tools: ToolPaths,
    pub process_job: Arc<ProcessJob>,
    pub default_output_dir: PathBuf,
    pub resolved_cache: Arc<Mutex<HashMap<String, ResolvedEntry>>>,
    pub active_controls: Arc<Mutex<HashMap<String, watch::Sender<StopSignal>>>>,
}

impl AppState {
    pub fn new(
        store: Arc<Store>,
        tools: ToolPaths,
        process_job: Arc<ProcessJob>,
        default_output_dir: PathBuf,
    ) -> Self {
        Self {
            store,
            tools,
            process_job,
            default_output_dir,
            resolved_cache: Arc::new(Mutex::new(HashMap::new())),
            active_controls: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}
