use std::time::{Duration, Instant};

use tokio::sync::watch;
use vela_core::progress::MonotonicProgressTracker;
use vela_core::state::{transition, JobEvent, JobState};
use vela_core::StreamKind;

use crate::hls_downloader::DownloadProgress;
use crate::stream_runner::StreamRunnerCtx;

pub(crate) struct SharedProgress {
    pub tracker: MonotonicProgressTracker,
    pub video_done: usize,
    pub audio_done: usize,
    pub rate_limit_hits: u64,
    pub state: JobState,
    pub started_at: Instant,
    pub bytes_done: u64,
    pub total_bytes_est: Option<u64>,
}

pub(crate) async fn update_shared_progress(
    ctx: &StreamRunnerCtx,
    kind: StreamKind,
    bytes: u64,
    rate_limit_delay: Option<Duration>,
) {
    let mut guard = ctx.shared.lock().await;
    let delta_bytes = if let Some(delay) = rate_limit_delay {
        guard.rate_limit_hits = guard.rate_limit_hits.saturating_add(1);
        let resume_at_ms = guard.started_at.elapsed().saturating_add(delay).as_millis() as i64;
        if matches!(
            guard.state,
            JobState::Downloading | JobState::RateLimited { .. }
        ) {
            if let Ok(next) =
                transition(guard.state.clone(), JobEvent::HitRateLimit { resume_at_ms })
            {
                guard.state = next;
            }
        }
        0
    } else {
        if matches!(guard.state, JobState::RateLimited { .. }) {
            if let Ok(next) = transition(guard.state.clone(), JobEvent::CooldownElapsed) {
                guard.state = next;
            }
        }
        guard.bytes_done = guard.bytes_done.saturating_add(bytes);
        match kind {
            StreamKind::Video => guard.video_done = guard.video_done.saturating_add(1),
            StreamKind::Audio | StreamKind::Subtitle => {
                guard.audio_done = guard.audio_done.saturating_add(1)
            }
        }
        bytes
    };

    let elapsed = guard.started_at.elapsed();
    let vd = guard.video_done;
    let ad = guard.audio_done;
    let snap = guard
        .tracker
        .update_download_windowed(vd, ad, delta_bytes, elapsed);
    let state_label = guard.state.label();
    let rl_hits = guard.rate_limit_hits;
    let downloaded_bytes = guard.bytes_done;
    let total_bytes_est = guard.total_bytes_est.map(|e| e.max(downloaded_bytes));
    drop(guard);

    send_progress_snapshot(
        &ctx.progress_tx,
        state_label,
        snap,
        downloaded_bytes,
        total_bytes_est,
        rl_hits,
    );
}

pub(crate) fn send_progress_snapshot(
    tx: &watch::Sender<DownloadProgress>,
    state_label: &'static str,
    snap: vela_core::progress::ProgressSnapshot,
    downloaded_bytes: u64,
    total_bytes_est: Option<u64>,
    rate_limit_hits: u64,
) {
    let _ = tx.send(DownloadProgress {
        state_label,
        percent: snap.percent,
        smoothed_bytes_per_sec: snap.smoothed_bytes_per_sec,
        video_done: snap.video_done,
        video_total: snap.video_total,
        audio_done: snap.audio_done,
        audio_total: snap.audio_total,
        downloaded_bytes,
        total_bytes_est,
        rate_limit_hits,
    });
}
