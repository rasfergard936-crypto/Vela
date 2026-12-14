use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::{watch, Mutex};
use vela_core::error::CoreError;
use vela_core::media_select::ResolvedMedia;
use vela_core::path::{validate_download_dir_rules, SanitizedFilename};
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
    pub default_output_dir: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobProgressEvent {
    pub job_id: String,
    pub title: String,
    pub state: String,
    pub percent: f64,
    pub speed_bps: f64,
    pub video_done: usize,
    pub video_total: usize,
    pub audio_done: usize,
    pub audio_total: usize,
    pub downloaded_bytes: u64,
    pub output_path: Option<String>,
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobSummaryDto {
    pub id: String,
    pub title: String,
    pub source_url: String,
    pub state: String,
    pub progress_pct: f64,
    pub downloaded_bytes: u64,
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
            state: r.state.label().to_string(),
            progress_pct: r.progress_pct,
            downloaded_bytes: r.downloaded_bytes,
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
    pub active_cancellations: Arc<Mutex<HashMap<String, watch::Sender<bool>>>>,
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
            active_cancellations: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

pub fn validate_safe_output_dir(dir: &Path) -> Result<(), CoreError> {
    let mut owned = Vec::new();
    for var in ["SystemRoot", "ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(val) = std::env::var_os(var) {
            owned.push(PathBuf::from(val));
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        owned.push(PathBuf::from(local).join("Vela"));
    }
    if let Some(appdata) = std::env::var_os("APPDATA") {
        owned.push(
            PathBuf::from(appdata)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
                .join("Startup"),
        );
    }
    let refs: Vec<&Path> = owned.iter().map(PathBuf::as_path).collect();
    validate_download_dir_rules(dir, &refs)
}

pub fn allocate_unique_output_path(
    dir: &Path,
    sanitized: &SanitizedFilename,
    extension: &str,
) -> PathBuf {
    let base = sanitized.as_str();
    let candidate = dir.join(format!("{base}.{extension}"));
    if !candidate.exists() {
        return candidate;
    }
    for n in 2..10_000u32 {
        let next = dir.join(format!("{base} ({n}).{extension}"));
        if !next.exists() {
            return next;
        }
    }
    dir.join(format!("{base}_{}.{}", uuid::Uuid::new_v4(), extension))
}
