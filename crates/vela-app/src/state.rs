use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::{watch, Mutex, Semaphore};
use vela_core::media_catalog::ResolvedCatalog;
use vela_core::media_select::ResolvedMedia;
use vela_core::tracks::{
    AudioTrackOption, MediaSelection, SubtitleTrackOption, VideoQualityOption,
};
use vela_core::types::{EngineKind, FormatProfile, SpeedProfile};
use vela_engine::rate_control::{BandwidthLimiter, RegulatorConfig, StopSignal};
use vela_engine::regulator::HostRegulator;
use vela_store::models::JobRecord;
use vela_store::{JobStreamSummary, Store};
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
    pub available_qualities: Vec<VideoQualityOption>,
    pub available_audio_tracks: Vec<AudioTrackOption>,
    pub available_subtitles: Vec<SubtitleTrackOption>,
    pub selection: MediaSelection,
}

impl ResolvedMediaDto {
    pub fn from_entry(token: String, entry: &ResolvedEntry, default_output_dir: String) -> Self {
        let opts = entry.catalog.options(entry.selection.format_profile);
        Self {
            token,
            source_url: entry.source_url.clone(),
            title: entry.media.title.clone(),
            sanitized_title: entry.media.sanitized_title.as_str().to_string(),
            duration_secs: entry.media.duration_secs,
            thumbnail_url: entry
                .media
                .thumbnail_url
                .as_ref()
                .map(|u| u.as_str().to_string()),
            summary: entry.media.summary.clone(),
            container: entry.media.container.extension().to_string(),
            format_profile: entry.media.format_profile,
            engine_kind: entry.media.engine_kind,
            default_output_dir,
            available_qualities: opts.qualities,
            available_audio_tracks: opts.audio_tracks,
            available_subtitles: opts.subtitles,
            selection: entry.selection.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobSummaryDto {
    pub id: String,
    pub title: String,
    pub source_url: String,
    pub thumbnail_url: Option<String>,
    pub output_dir: String,
    pub format_profile: FormatProfile,
    pub engine_kind: EngineKind,
    pub state: String,
    pub progress_pct: f64,
    pub downloaded_bytes: u64,
    pub total_bytes_est: u64,
    pub output_path: Option<String>,
    pub delivery_warning: Option<String>,
    pub delivery_pending: bool,
    pub delivery_review: bool,
    pub error_message: Option<String>,
    pub duration_sec: Option<f64>,
    pub created_at: i64,
    pub updated_at: i64,
    pub video_done: u64,
    pub video_total: u64,
    pub audio_done: u64,
    pub audio_total: u64,
}

impl JobSummaryDto {
    pub fn from_record_with_streams(r: JobRecord, streams: JobStreamSummary) -> Self {
        let error_message = match &r.state {
            vela_core::state::JobState::Failed { user_message, .. } => Some(user_message.clone()),
            _ => None,
        };
        Self {
            id: r.id,
            title: r.title,
            source_url: r.source_url,
            thumbnail_url: r.thumbnail_url,
            output_dir: r.output_dir,
            format_profile: r.format_profile,
            engine_kind: r.engine_kind,
            state: r.state.label().to_string(),
            progress_pct: r.progress_pct,
            downloaded_bytes: r.downloaded_bytes,
            total_bytes_est: r.total_bytes_est,
            output_path: r.output_path,
            delivery_warning: r.delivery_warning,
            delivery_pending: r.delivery_pending,
            delivery_review: r.delivery_pending
                && matches!(r.state, vela_core::state::JobState::Failed { .. }),
            error_message,
            duration_sec: r.duration_sec,
            created_at: r.created_at,
            updated_at: r.updated_at,
            video_done: streams.video_done,
            video_total: streams.video_total,
            audio_done: streams.audio_done,
            audio_total: streams.audio_total,
        }
    }
}

impl From<JobRecord> for JobSummaryDto {
    fn from(r: JobRecord) -> Self {
        Self::from_record_with_streams(r, JobStreamSummary::default())
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedEntry {
    pub source_url: String,
    pub catalog: ResolvedCatalog,
    pub selection: MediaSelection,
    pub media: ResolvedMedia,
    pub bridge_inbox_id: Option<String>,
    pub bridge_claim_token: Option<String>,
    pub requires_recapture_before_checkpoint: bool,
}

pub const MAX_CONCURRENT_JOBS: usize = 3;

pub struct AppState {
    pub store: Arc<Store>,
    pub tools: ToolPaths,
    pub process_job: Arc<ProcessJob>,
    pub vela_data_dir: PathBuf,
    pub default_output_dir: PathBuf,
    pub log_dir: PathBuf,
    pub regulator: Arc<HostRegulator>,
    pub bandwidth_limiter: Arc<BandwidthLimiter>,
    pub job_slots: Arc<Semaphore>,
    pub resolved_cache: Arc<Mutex<HashMap<String, ResolvedEntry>>>,
    pub active_controls: Arc<Mutex<HashMap<String, watch::Sender<StopSignal>>>>,
    active_job_count: Arc<AtomicUsize>,
    quitting: Arc<AtomicBool>,
}

impl AppState {
    pub fn new(
        store: Arc<Store>,
        tools: ToolPaths,
        process_job: Arc<ProcessJob>,
        vela_data_dir: PathBuf,
        default_output_dir: PathBuf,
        log_dir: PathBuf,
    ) -> Self {
        Self::with_runtime(
            store,
            tools,
            process_job,
            vela_data_dir,
            default_output_dir,
            log_dir,
            Arc::new(HostRegulator::new(RegulatorConfig::default())),
            Arc::new(BandwidthLimiter::new(None)),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_runtime(
        store: Arc<Store>,
        tools: ToolPaths,
        process_job: Arc<ProcessJob>,
        vela_data_dir: PathBuf,
        default_output_dir: PathBuf,
        log_dir: PathBuf,
        regulator: Arc<HostRegulator>,
        bandwidth_limiter: Arc<BandwidthLimiter>,
    ) -> Self {
        Self {
            store,
            tools,
            process_job,
            vela_data_dir,
            default_output_dir,
            log_dir,
            regulator,
            bandwidth_limiter,
            job_slots: Arc::new(Semaphore::new(MAX_CONCURRENT_JOBS)),
            resolved_cache: Arc::new(Mutex::new(HashMap::new())),
            active_controls: Arc::new(Mutex::new(HashMap::new())),
            active_job_count: Arc::new(AtomicUsize::new(0)),
            quitting: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn active_job_count(&self) -> usize {
        self.active_job_count.load(Ordering::SeqCst)
    }

    pub fn is_quitting(&self) -> bool {
        self.quitting.load(Ordering::SeqCst)
    }

    pub fn request_quit(&self) {
        self.quitting.store(true, Ordering::SeqCst);
    }

    pub async fn try_register_active_job(
        &self,
        job_id: String,
        tx: watch::Sender<StopSignal>,
    ) -> bool {
        let mut guard = self.active_controls.lock().await;
        if guard.contains_key(&job_id) {
            return false;
        }
        guard.insert(job_id, tx);
        self.active_job_count.store(guard.len(), Ordering::SeqCst);
        true
    }

    pub fn active_controls_handle(&self) -> Arc<Mutex<HashMap<String, watch::Sender<StopSignal>>>> {
        Arc::clone(&self.active_controls)
    }

    pub fn active_count_handle(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.active_job_count)
    }
}
