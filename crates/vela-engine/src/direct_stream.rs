use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{watch, Mutex};
use tokio::task::JoinSet;
use vela_core::progress::MonotonicProgressTracker;
use vela_core::url::{SafeHttpUrl, ScopedHeaders};
use vela_core::StreamKind;
use vela_store::Store;

use crate::checkpoint::CheckpointHandle;
use crate::direct_range::{
    execute_direct_stream, DirectProgressSink, DirectRangeConfig, RangeRunCtx,
};
use crate::error::EngineError;
use crate::hls_downloader::DownloadProgress;
use crate::http_client::{build_http_client, HttpClientConfig};
use crate::rate_control::{stop_from_cancel_rx, BandwidthLimiter, RegulatorConfig, StopSignal};
use crate::regulator::HostRegulator;
use crate::stream_progress::send_progress_snapshot;

#[derive(Debug, Clone)]
pub struct DirectStreamSpec {
    pub kind: StreamKind,
    pub url: SafeHttpUrl,
    pub scoped_headers: Option<ScopedHeaders>,
    pub output_path: PathBuf,
    pub expected_bytes: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct DirectDownloadReport {
    pub video_file: Option<PathBuf>,
    pub audio_file: Option<PathBuf>,
    pub total_bytes: u64,
    pub video_range_chunks: usize,
    pub audio_range_chunks: usize,
    pub rate_limit_hits: u64,
    pub elapsed: Duration,
}

pub struct DirectStreamOptions {
    pub regulator: Arc<HostRegulator>,
    pub bandwidth_limiter: Option<Arc<BandwidthLimiter>>,
    pub range_config: DirectRangeConfig,
    pub stop_rx: watch::Receiver<StopSignal>,
    pub store: Option<Arc<Store>>,
    pub job_id: Option<String>,
    pub work_dir: Option<PathBuf>,
}

struct SharedDirectProgress {
    tracker: MonotonicProgressTracker,
    video_units: usize,
    audio_units: usize,
    video_total: usize,
    audio_total: usize,
    video_bytes_done: u64,
    audio_bytes_done: u64,
    video_expected_bytes: Option<u64>,
    audio_expected_bytes: Option<u64>,
    rate_limit_hits: u64,
    started_at: Instant,
}

impl SharedDirectProgress {
    fn total_downloaded(&self) -> u64 {
        self.video_bytes_done.saturating_add(self.audio_bytes_done)
    }

    fn total_bytes_est(&self) -> Option<u64> {
        let est = match (self.video_total > 0, self.audio_total > 0) {
            (true, true) => self
                .video_expected_bytes
                .zip(self.audio_expected_bytes)
                .map(|(v, a)| v.saturating_add(a)),
            (true, false) => self.video_expected_bytes,
            (false, true) => self.audio_expected_bytes,
            (false, false) => None,
        };
        est.map(|e| e.max(self.total_downloaded()))
    }

    fn seed_precompleted(&mut self, kind: StreamKind, done_bytes: u64, total: u64) {
        match kind {
            StreamKind::Video => {
                self.video_bytes_done = done_bytes;
                self.video_expected_bytes = Some(total);
                self.video_units = compute_units(done_bytes, Some(total));
            }
            StreamKind::Audio | StreamKind::Subtitle => {
                self.audio_bytes_done = done_bytes;
                self.audio_expected_bytes = Some(total);
                self.audio_units = compute_units(done_bytes, Some(total));
            }
        }
        let vu = self.video_units;
        let au = self.audio_units;
        self.tracker.seed_initial(vu, au, 0.0);
    }

    fn apply_delta(&mut self, kind: StreamKind, delta: u64, expected: Option<u64>) {
        match kind {
            StreamKind::Video => {
                self.video_bytes_done = self.video_bytes_done.saturating_add(delta);
                if let Some(exp) = expected {
                    self.video_expected_bytes = Some(exp);
                }
                self.video_units = compute_units(self.video_bytes_done, self.video_expected_bytes);
            }
            StreamKind::Audio | StreamKind::Subtitle => {
                self.audio_bytes_done = self.audio_bytes_done.saturating_add(delta);
                if let Some(exp) = expected {
                    self.audio_expected_bytes = Some(exp);
                }
                self.audio_units = compute_units(self.audio_bytes_done, self.audio_expected_bytes);
            }
        }
    }

    fn mark_finished(&mut self, kind: StreamKind, total: u64) {
        match kind {
            StreamKind::Video => {
                self.video_bytes_done = total;
                self.video_expected_bytes = Some(total);
                self.video_units = 1000;
            }
            StreamKind::Audio | StreamKind::Subtitle => {
                self.audio_bytes_done = total;
                self.audio_expected_bytes = Some(total);
                self.audio_units = 1000;
            }
        }
    }
}

fn compute_units(downloaded: u64, expected: Option<u64>) -> usize {
    match expected {
        Some(total) if total > 0 => ((downloaded * 1000) / total).min(1000) as usize,
        _ => ((downloaded / 65_536) as usize).min(950),
    }
}

struct DirectProgressHub {
    shared: Mutex<SharedDirectProgress>,
    progress_tx: watch::Sender<DownloadProgress>,
}

impl DirectProgressSink for DirectProgressHub {
    async fn seed_precompleted(&self, kind: StreamKind, done_bytes: u64, total: u64) {
        let mut guard = self.shared.lock().await;
        guard.seed_precompleted(kind, done_bytes, total);
        let elapsed = guard.started_at.elapsed();
        let vu = guard.video_units;
        let au = guard.audio_units;
        let mut snap = guard.tracker.update_download_windowed(vu, au, 0, elapsed);
        snap.video_done = usize::from(vu >= 1000);
        snap.video_total = guard.video_total;
        snap.audio_done = usize::from(au >= 1000);
        snap.audio_total = guard.audio_total;
        let total_dl = guard.total_downloaded();
        let total_est = guard.total_bytes_est();
        let rl_hits = guard.rate_limit_hits;
        drop(guard);

        send_progress_snapshot(
            &self.progress_tx,
            "downloading",
            snap,
            total_dl,
            total_est,
            rl_hits,
        );
    }

    async fn on_bytes_delta(&self, kind: StreamKind, delta: u64, expected_total: Option<u64>) {
        let mut guard = self.shared.lock().await;
        guard.apply_delta(kind, delta, expected_total);
        let elapsed = guard.started_at.elapsed();
        let vu = guard.video_units;
        let au = guard.audio_units;
        let mut snap = guard
            .tracker
            .update_download_windowed(vu, au, delta, elapsed);
        snap.video_done = usize::from(vu >= 1000);
        snap.video_total = guard.video_total;
        snap.audio_done = usize::from(au >= 1000);
        snap.audio_total = guard.audio_total;
        let total_dl = guard.total_downloaded();
        let total_est = guard.total_bytes_est();
        let rl_hits = guard.rate_limit_hits;
        drop(guard);

        send_progress_snapshot(
            &self.progress_tx,
            "downloading",
            snap,
            total_dl,
            total_est,
            rl_hits,
        );
    }

    async fn on_rate_limit(&self, _delay: Duration) {
        let mut guard = self.shared.lock().await;
        guard.rate_limit_hits = guard.rate_limit_hits.saturating_add(1);
        let elapsed = guard.started_at.elapsed();
        let vu = guard.video_units;
        let au = guard.audio_units;
        let mut snap = guard.tracker.update_download_windowed(vu, au, 0, elapsed);
        snap.video_done = usize::from(vu >= 1000);
        snap.video_total = guard.video_total;
        snap.audio_done = usize::from(au >= 1000);
        snap.audio_total = guard.audio_total;
        let total_dl = guard.total_downloaded();
        let total_est = guard.total_bytes_est();
        let rl_hits = guard.rate_limit_hits;
        drop(guard);

        send_progress_snapshot(
            &self.progress_tx,
            "rate_limited",
            snap,
            total_dl,
            total_est,
            rl_hits,
        );
    }

    async fn on_finished(&self, kind: StreamKind, total: u64) {
        let mut guard = self.shared.lock().await;
        guard.mark_finished(kind, total);
        let elapsed = guard.started_at.elapsed();
        let vu = guard.video_units;
        let au = guard.audio_units;
        let mut snap = guard.tracker.update_download_windowed(vu, au, 0, elapsed);
        snap.video_done = usize::from(vu >= 1000);
        snap.video_total = guard.video_total;
        snap.audio_done = usize::from(au >= 1000);
        snap.audio_total = guard.audio_total;
        let total_dl = guard.total_downloaded();
        let total_est = guard.total_bytes_est();
        let rl_hits = guard.rate_limit_hits;
        drop(guard);

        send_progress_snapshot(
            &self.progress_tx,
            "downloading",
            snap,
            total_dl,
            total_est,
            rl_hits,
        );
    }
}

pub async fn download_direct_streams(
    client_cfg: &HttpClientConfig,
    streams: Vec<DirectStreamSpec>,
    progress_tx: &watch::Sender<DownloadProgress>,
    cancel: watch::Receiver<bool>,
) -> Result<DirectDownloadReport, EngineError> {
    let opts = DirectStreamOptions {
        regulator: Arc::new(HostRegulator::new(RegulatorConfig::default())),
        bandwidth_limiter: None,
        range_config: DirectRangeConfig::default(),
        stop_rx: stop_from_cancel_rx(cancel),
        store: None,
        job_id: None,
        work_dir: None,
    };
    download_direct_streams_with_options(client_cfg, streams, opts, progress_tx).await
}

pub async fn download_direct_streams_with_options(
    client_cfg: &HttpClientConfig,
    streams: Vec<DirectStreamSpec>,
    opts: DirectStreamOptions,
    progress_tx: &watch::Sender<DownloadProgress>,
) -> Result<DirectDownloadReport, EngineError> {
    crate::rate_control::check_stop(&opts.stop_rx)?;
    if streams.is_empty() {
        return Err(EngineError::StreamAborted(
            "no direct streams specified".to_string(),
        ));
    }

    let client = build_http_client(client_cfg)?;
    let started_at = Instant::now();
    let has_video = streams.iter().any(|s| s.kind == StreamKind::Video);
    let has_audio = streams.iter().any(|s| s.kind == StreamKind::Audio);
    let video_expected = streams
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .and_then(|s| s.expected_bytes);
    let audio_expected = streams
        .iter()
        .find(|s| s.kind == StreamKind::Audio)
        .and_then(|s| s.expected_bytes);

    let hub = Arc::new(DirectProgressHub {
        shared: Mutex::new(SharedDirectProgress {
            tracker: MonotonicProgressTracker::new(
                if has_video { 1000 } else { 0 },
                if has_audio { 1000 } else { 0 },
            ),
            video_units: 0,
            audio_units: 0,
            video_total: usize::from(has_video),
            audio_total: usize::from(has_audio),
            video_bytes_done: 0,
            audio_bytes_done: 0,
            video_expected_bytes: video_expected,
            audio_expected_bytes: audio_expected,
            rate_limit_hits: 0,
            started_at,
        }),
        progress_tx: progress_tx.clone(),
    });

    let mut set = JoinSet::new();
    for spec in streams {
        let checkpoint = opts
            .store
            .as_ref()
            .zip(opts.job_id.as_ref())
            .map(|(st, jid)| CheckpointHandle {
                store: Arc::clone(st),
                job_id: jid.clone(),
                stream_id: format!("{jid}:{}", spec.kind.as_str()),
            });
        let chunk_dir = chunk_dir_for(&spec.output_path, opts.work_dir.as_deref(), spec.kind);
        let raw_headers = spec
            .scoped_headers
            .as_ref()
            .map_or_else(Vec::new, ScopedHeaders::all_pairs);
        let run_ctx = RangeRunCtx {
            client: client.clone(),
            regulator: Arc::clone(&opts.regulator),
            bandwidth_limiter: opts.bandwidth_limiter.clone(),
            range_config: opts.range_config,
            stop_rx: opts.stop_rx.clone(),
            checkpoint,
            raw_headers,
            progress: Arc::clone(&hub),
            allow_private_network: client_cfg.allow_private_network,
        };
        set.spawn(async move {
            let outcome = execute_direct_stream(
                &run_ctx,
                spec.kind,
                &spec.url,
                spec.scoped_headers.as_ref(),
                &spec.output_path,
                &chunk_dir,
                spec.expected_bytes,
            )
            .await?;
            Ok::<(StreamKind, PathBuf, _), EngineError>((spec.kind, spec.output_path, outcome))
        });
    }

    let mut report = DirectDownloadReport {
        video_file: None,
        audio_file: None,
        total_bytes: 0,
        video_range_chunks: 0,
        audio_range_chunks: 0,
        rate_limit_hits: 0,
        elapsed: Duration::ZERO,
    };

    while let Some(joined) = set.join_next().await {
        let (kind, path, out) = joined.map_err(|e| EngineError::StreamAborted(e.to_string()))??;
        report.total_bytes = report.total_bytes.saturating_add(out.bytes);
        report.rate_limit_hits = report.rate_limit_hits.saturating_add(out.rate_limit_hits);
        match kind {
            StreamKind::Video => {
                report.video_file = Some(path);
                report.video_range_chunks = out.range_chunks;
            }
            StreamKind::Audio | StreamKind::Subtitle => {
                report.audio_file = Some(path);
                report.audio_range_chunks = out.range_chunks;
            }
        }
    }

    report.elapsed = started_at.elapsed();
    Ok(report)
}

fn chunk_dir_for(output_path: &Path, work_dir: Option<&Path>, kind: StreamKind) -> PathBuf {
    let base = work_dir
        .or_else(|| output_path.parent())
        .unwrap_or_else(|| Path::new("."));
    base.join(format!("chunks_{}", kind.as_str()))
}
