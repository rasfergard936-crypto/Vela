use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::Client;
use tokio::sync::{watch, Mutex};
use tokio::task::JoinSet;
use vela_core::manifest::MediaPlaylist;
use vela_core::progress::MonotonicProgressTracker;
use vela_core::state::{transition, JobEvent, JobState};
use vela_core::url::{Origin, SafeHttpUrl, ScopedHeaders};
use vela_core::StreamKind;

use crate::checkpoint::CheckpointHandle;
use crate::error::EngineError;
use crate::rate_control::{BandwidthLimiter, StopSignal};
use crate::regulator::HostRegulator;
use crate::segment_worker::KeyCache;
use crate::stream_progress::SharedProgress;
use crate::stream_runner::{run_stream, StreamRunnerCtx};

#[derive(Debug, Clone)]
pub struct DownloadProgress {
    pub state_label: &'static str,
    pub percent: f64,
    pub smoothed_bytes_per_sec: f64,
    pub video_done: usize,
    pub video_total: usize,
    pub audio_done: usize,
    pub audio_total: usize,
    pub downloaded_bytes: u64,
    pub total_bytes_est: Option<u64>,
    pub rate_limit_hits: u64,
}

impl Default for DownloadProgress {
    fn default() -> Self {
        Self {
            state_label: "queued",
            percent: 0.0,
            smoothed_bytes_per_sec: 0.0,
            video_done: 0,
            video_total: 0,
            audio_done: 0,
            audio_total: 0,
            downloaded_bytes: 0,
            total_bytes_est: None,
            rate_limit_hits: 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DownloadReport {
    pub video_files: Vec<PathBuf>,
    pub audio_files: Vec<PathBuf>,
    pub video_init_file: Option<PathBuf>,
    pub audio_init_file: Option<PathBuf>,
    pub total_bytes: u64,
    pub http2_responses: u64,
    pub rate_limit_hits: u64,
    pub transport_retries: u64,
    pub max_inter_completion_gap_video: Duration,
    pub max_inter_completion_gap_audio: Duration,
    pub video_has_discontinuity: bool,
    pub audio_has_discontinuity: bool,
    pub video_duration_secs: Option<f64>,
    pub audio_duration_secs: Option<f64>,
    pub video_min_segment_duration_secs: Option<f64>,
    pub audio_min_segment_duration_secs: Option<f64>,
    pub elapsed: Duration,
}

#[derive(Clone)]
pub struct StreamSpec {
    pub kind: StreamKind,
    pub manifest: MediaPlaylist,
    pub output_dir: PathBuf,
    pub base_url: SafeHttpUrl,
    pub request_origin: Origin,
    pub raw_headers: Vec<(String, String)>,
    pub scoped_headers: Option<ScopedHeaders>,
    pub checkpoint: Option<CheckpointHandle>,
    pub pre_completed_segments: usize,
    pub pre_completed_bytes: u64,
    pub pre_verified_seqs: HashSet<u64>,
}

impl StreamSpec {
    pub fn simple(
        kind: StreamKind,
        manifest: MediaPlaylist,
        output_dir: PathBuf,
        base_url: SafeHttpUrl,
    ) -> Self {
        let request_origin = base_url.origin();
        Self {
            kind,
            manifest,
            output_dir,
            base_url,
            request_origin,
            raw_headers: Vec::new(),
            scoped_headers: None,
            checkpoint: None,
            pre_completed_segments: 0,
            pre_completed_bytes: 0,
            pre_verified_seqs: HashSet::new(),
        }
    }
}

pub(crate) struct SegmentedRunOptions {
    pub client: Client,
    pub regulator: Arc<HostRegulator>,
    pub bandwidth_limiter: Option<Arc<BandwidthLimiter>>,
    pub key_cache: KeyCache,
    pub max_retry_after_secs: u64,
    pub mode_label: &'static str,
    pub initial_min_pct: f64,
    pub progress_tx: watch::Sender<DownloadProgress>,
    pub stop_rx: watch::Receiver<StopSignal>,
    pub allow_private_network: bool,
}

pub(crate) async fn run_segmented_streams(
    streams: Vec<StreamSpec>,
    opts: SegmentedRunOptions,
) -> Result<DownloadReport, EngineError> {
    // Validate the entire selection before starting even the first worker.
    for stream in &streams {
        stream.manifest.ensure_complete()?;
    }
    let started_at = Instant::now();
    let video_total: usize = streams
        .iter()
        .filter(|s| s.kind == StreamKind::Video)
        .map(|s| s.manifest.segments.len())
        .sum();
    let audio_total: usize = streams
        .iter()
        .filter(|s| s.kind == StreamKind::Audio)
        .map(|s| s.manifest.segments.len())
        .sum();
    let video_pre_done: usize = streams
        .iter()
        .filter(|s| s.kind == StreamKind::Video)
        .map(|s| s.pre_completed_segments)
        .sum();
    let audio_pre_done: usize = streams
        .iter()
        .filter(|s| s.kind == StreamKind::Audio)
        .map(|s| s.pre_completed_segments)
        .sum();
    let bytes_pre_done: u64 = streams.iter().map(|s| s.pre_completed_bytes).sum();

    let initial_state = transition(JobState::Queued, JobEvent::BeginDownload)?;
    let total_bytes_est = compute_total_bytes_est(&streams);
    let mut tracker = MonotonicProgressTracker::new(video_total, audio_total);
    tracker.seed_initial(video_pre_done, audio_pre_done, opts.initial_min_pct);

    let shared = Arc::new(Mutex::new(SharedProgress {
        tracker,
        video_done: video_pre_done,
        audio_done: audio_pre_done,
        rate_limit_hits: 0,
        state: initial_state,
        started_at,
        bytes_done: bytes_pre_done,
        total_bytes_est,
    }));

    let mut set = JoinSet::new();
    for spec in streams {
        let ctx = StreamRunnerCtx {
            client: opts.client.clone(),
            regulator: Arc::clone(&opts.regulator),
            bandwidth_limiter: opts.bandwidth_limiter.clone(),
            key_cache: opts.key_cache.clone(),
            max_retry_after_secs: opts.max_retry_after_secs,
            shared: Arc::clone(&shared),
            progress_tx: opts.progress_tx.clone(),
            stop_rx: opts.stop_rx.clone(),
            mode_label: opts.mode_label,
            allow_private_network: opts.allow_private_network,
        };
        set.spawn(async move { run_stream(ctx, spec).await });
    }

    let mut report = DownloadReport {
        video_files: Vec::new(),
        audio_files: Vec::new(),
        video_init_file: None,
        audio_init_file: None,
        total_bytes: 0,
        http2_responses: 0,
        rate_limit_hits: 0,
        transport_retries: 0,
        max_inter_completion_gap_video: Duration::ZERO,
        max_inter_completion_gap_audio: Duration::ZERO,
        video_has_discontinuity: false,
        audio_has_discontinuity: false,
        video_duration_secs: None,
        audio_duration_secs: None,
        video_min_segment_duration_secs: None,
        audio_min_segment_duration_secs: None,
        elapsed: Duration::ZERO,
    };

    while let Some(joined) = set.join_next().await {
        let res = joined.map_err(|e| EngineError::StreamAborted(e.to_string()))??;
        report.total_bytes = report.total_bytes.saturating_add(res.total_bytes);
        report.http2_responses = report.http2_responses.saturating_add(res.http2_responses);
        report.rate_limit_hits = report.rate_limit_hits.saturating_add(res.rate_limit_hits);
        report.transport_retries = report
            .transport_retries
            .saturating_add(res.transport_retries);

        match res.kind {
            StreamKind::Video => {
                report.video_init_file = res.init_file;
                report.video_files = res.files;
                report.max_inter_completion_gap_video = res.max_inter_completion_gap;
                report.video_has_discontinuity = res.has_discontinuity;
                report.video_duration_secs = res.duration_secs;
                report.video_min_segment_duration_secs = res.min_segment_duration_secs;
            }
            StreamKind::Audio | StreamKind::Subtitle => {
                report.audio_init_file = res.init_file;
                report.audio_files = res.files;
                report.max_inter_completion_gap_audio = res.max_inter_completion_gap;
                report.audio_has_discontinuity = res.has_discontinuity;
                report.audio_duration_secs = res.duration_secs;
                report.audio_min_segment_duration_secs = res.min_segment_duration_secs;
            }
        }
    }

    report.elapsed = started_at.elapsed();
    Ok(report)
}

fn compute_total_bytes_est(streams: &[StreamSpec]) -> Option<u64> {
    let mut sum = 0u64;
    let mut has_segments = false;
    for stream in streams {
        for seg in &stream.manifest.segments {
            has_segments = true;
            let br = seg.byte_range?;
            sum = sum.saturating_add(br.length);
        }
    }
    has_segments.then_some(sum)
}
