use std::collections::VecDeque;
use std::time::Duration;

const DEFAULT_SPEED_WINDOW: Duration = Duration::from_secs(3);
const MIN_SPEED_WINDOW: Duration = Duration::from_millis(100);
const BUCKET_GRANULARITY: Duration = Duration::from_millis(50);
const MAX_SANE_ETA_SECS: u64 = 7 * 86_400;

/// Estimates remaining transfer duration in seconds from known byte totals and current throughput.
pub fn estimate_eta_secs(
    downloaded_bytes: u64,
    total_bytes_est: Option<u64>,
    speed_bps: f64,
) -> Option<u64> {
    let total = total_bytes_est?;
    if total == 0 || !speed_bps.is_finite() || speed_bps < 1.0 {
        return None;
    }
    if downloaded_bytes >= total {
        return Some(0);
    }
    let remaining = total.saturating_sub(downloaded_bytes) as f64;
    let secs = (remaining / speed_bps).ceil();
    if !secs.is_finite() || secs < 0.0 || secs > (MAX_SANE_ETA_SECS as f64) {
        return None;
    }
    Some(secs as u64)
}

/// Estimates remaining seconds using known byte totals or falling back to download-span progress.
pub fn estimate_eta_from_progress(
    downloaded_bytes: u64,
    total_bytes_est: Option<u64>,
    percent: f64,
    speed_bps: f64,
) -> Option<u64> {
    if let Some(eta) = estimate_eta_secs(downloaded_bytes, total_bytes_est, speed_bps) {
        return Some(eta);
    }
    if downloaded_bytes == 0
        || !percent.is_finite()
        || !speed_bps.is_finite()
        || speed_bps < 1.0
        || percent <= 1.0
        || percent >= 96.0
    {
        return None;
    }
    let fraction = percent / 96.0;
    let implied_total = ((downloaded_bytes as f64) / fraction).round();
    if !implied_total.is_finite() || implied_total <= (downloaded_bytes as f64) {
        return None;
    }
    estimate_eta_secs(downloaded_bytes, Some(implied_total as u64), speed_bps)
}

/// Measures recent transfer throughput over a fixed sliding time window.
#[derive(Debug, Clone)]
pub struct SlidingWindowSpeed {
    window: Duration,
    samples: VecDeque<(Duration, u64)>,
    window_bytes: u64,
}

impl Default for SlidingWindowSpeed {
    fn default() -> Self {
        Self::new(DEFAULT_SPEED_WINDOW)
    }
}

impl SlidingWindowSpeed {
    pub fn new(window: Duration) -> Self {
        Self {
            window: window.max(MIN_SPEED_WINDOW),
            samples: VecDeque::new(),
            window_bytes: 0,
        }
    }

    pub fn record(&mut self, elapsed: Duration, bytes_delta: u64) -> f64 {
        if bytes_delta > 0 {
            if let Some((last_ts, last_bytes)) = self.samples.back_mut() {
                if elapsed >= *last_ts && elapsed.saturating_sub(*last_ts) < BUCKET_GRANULARITY {
                    *last_bytes = last_bytes.saturating_add(bytes_delta);
                } else {
                    self.samples.push_back((elapsed, bytes_delta));
                }
            } else {
                self.samples.push_back((elapsed, bytes_delta));
            }
            self.window_bytes = self.window_bytes.saturating_add(bytes_delta);
        }
        self.current_speed(elapsed)
    }

    pub fn current_speed(&mut self, elapsed: Duration) -> f64 {
        if elapsed > self.window {
            let cutoff = elapsed - self.window;
            while let Some(&(ts, bytes)) = self.samples.front() {
                if ts <= cutoff {
                    self.samples.pop_front();
                    self.window_bytes = self.window_bytes.saturating_sub(bytes);
                } else {
                    break;
                }
            }
        }
        if self.window_bytes == 0 {
            return 0.0;
        }
        let span_secs = elapsed.min(self.window).as_secs_f64().max(0.001);
        (self.window_bytes as f64) / span_secs
    }

    pub fn reset(&mut self) {
        self.samples.clear();
        self.window_bytes = 0;
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProgressSnapshot {
    pub percent: f64,
    pub smoothed_bytes_per_sec: f64,
    pub video_done: usize,
    pub video_total: usize,
    pub audio_done: usize,
    pub audio_total: usize,
}

#[derive(Debug, Clone)]
pub struct MonotonicProgressTracker {
    video_total: usize,
    audio_total: usize,
    max_reported_pct: f64,
    smoothed_bps: f64,
    has_speed_sample: bool,
    speed_window: SlidingWindowSpeed,
}

impl MonotonicProgressTracker {
    const DOWNLOAD_SPAN_PCT: f64 = 96.0;
    const MUX_BASE_PCT: f64 = 96.0;
    const MUX_SPAN_PCT: f64 = 3.0;
    const VERIFY_BASE_PCT: f64 = 99.0;
    const VERIFY_SPAN_PCT: f64 = 1.0;
    const VIDEO_WEIGHT: f64 = 0.85;
    const AUDIO_WEIGHT: f64 = 0.15;
    const EMA_ALPHA: f64 = 0.35;

    pub fn new(video_total: usize, audio_total: usize) -> Self {
        Self {
            video_total,
            audio_total,
            max_reported_pct: 0.0,
            smoothed_bps: 0.0,
            has_speed_sample: false,
            speed_window: SlidingWindowSpeed::default(),
        }
    }

    pub fn current_percent(&self) -> f64 {
        self.max_reported_pct
    }

    pub fn reset_for_retry(&mut self) {
        self.max_reported_pct = 0.0;
        self.smoothed_bps = 0.0;
        self.has_speed_sample = false;
        self.speed_window.reset();
    }

    pub fn seed_initial(&mut self, video_done: usize, audio_done: usize, min_pct: f64) {
        let computed = self.compute_download_pct(video_done, audio_done);
        self.lock_percent(computed.max(min_pct));
    }

    pub fn record_bytes(&mut self, bytes_delta: u64, elapsed: Duration) {
        let _ = self.speed_window.record(elapsed, bytes_delta);
    }

    pub fn update_download_windowed(
        &mut self,
        video_done: usize,
        audio_done: usize,
        bytes_delta: u64,
        elapsed: Duration,
    ) -> ProgressSnapshot {
        let raw_pct = self.compute_download_pct(video_done, audio_done);
        self.lock_percent(raw_pct);
        let bps = self.speed_window.record(elapsed, bytes_delta);
        self.smoothed_bps = if bps.is_finite() && bps >= 0.0 {
            bps
        } else {
            0.0
        };
        self.has_speed_sample = true;

        self.snapshot(
            video_done.min(self.video_total),
            audio_done.min(self.audio_total),
        )
    }

    pub fn update_download(
        &mut self,
        video_done: usize,
        audio_done: usize,
        instant_bytes_per_sec: f64,
    ) -> ProgressSnapshot {
        let raw_pct = self.compute_download_pct(video_done, audio_done);
        self.lock_percent(raw_pct);
        self.update_speed(instant_bytes_per_sec);

        self.snapshot(
            video_done.min(self.video_total),
            audio_done.min(self.audio_total),
        )
    }

    pub fn update_muxing(&mut self, mux_fraction: f64) -> ProgressSnapshot {
        let f = mux_fraction.clamp(0.0, 1.0);
        let raw_pct = Self::MUX_BASE_PCT + f * Self::MUX_SPAN_PCT;
        self.lock_percent(raw_pct);
        self.smoothed_bps = 0.0;
        self.snapshot(self.video_total, self.audio_total)
    }

    pub fn update_verifying(&mut self, verify_fraction: f64) -> ProgressSnapshot {
        let f = verify_fraction.clamp(0.0, 1.0);
        let raw_pct = Self::VERIFY_BASE_PCT + f * Self::VERIFY_SPAN_PCT;
        self.lock_percent(raw_pct);
        self.smoothed_bps = 0.0;
        self.snapshot(self.video_total, self.audio_total)
    }

    pub fn mark_completed(&mut self) -> ProgressSnapshot {
        self.lock_percent(100.0);
        self.smoothed_bps = 0.0;
        self.snapshot(self.video_total, self.audio_total)
    }

    fn compute_download_pct(&self, video_done: usize, audio_done: usize) -> f64 {
        let fraction = match (self.video_total, self.audio_total) {
            (0, 0) => 0.0,
            (vt, 0) => (video_done.min(vt) as f64) / (vt as f64),
            (0, at) => (audio_done.min(at) as f64) / (at as f64),
            (vt, at) => {
                let vf = (video_done.min(vt) as f64) / (vt as f64);
                let af = (audio_done.min(at) as f64) / (at as f64);
                Self::VIDEO_WEIGHT * vf + Self::AUDIO_WEIGHT * af
            }
        };
        (fraction * Self::DOWNLOAD_SPAN_PCT).clamp(0.0, Self::DOWNLOAD_SPAN_PCT)
    }

    fn lock_percent(&mut self, candidate: f64) {
        let clamped = candidate.clamp(0.0, 100.0);
        if clamped > self.max_reported_pct {
            self.max_reported_pct = clamped;
        }
    }

    fn update_speed(&mut self, instant_bps: f64) {
        let clean = if instant_bps.is_finite() && instant_bps >= 0.0 {
            instant_bps
        } else {
            0.0
        };
        if !self.has_speed_sample {
            self.smoothed_bps = clean;
            self.has_speed_sample = true;
        } else {
            self.smoothed_bps =
                Self::EMA_ALPHA * clean + (1.0 - Self::EMA_ALPHA) * self.smoothed_bps;
        }
    }

    fn snapshot(&self, video_done: usize, audio_done: usize) -> ProgressSnapshot {
        ProgressSnapshot {
            percent: self.max_reported_pct,
            smoothed_bytes_per_sec: self.smoothed_bps,
            video_done,
            video_total: self.video_total,
            audio_done,
            audio_total: self.audio_total,
        }
    }
}
