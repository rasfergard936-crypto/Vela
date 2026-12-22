use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::watch;
use vela_core::types::SpeedProfile;
use vela_core::StreamKind;

use crate::error::EngineError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopSignal {
    Running,
    Pause,
    Cancel,
}

pub fn check_stop(stop_rx: &watch::Receiver<StopSignal>) -> Result<(), EngineError> {
    match *stop_rx.borrow() {
        StopSignal::Running => Ok(()),
        StopSignal::Pause => Err(EngineError::Paused),
        StopSignal::Cancel => Err(EngineError::Cancelled),
    }
}

pub async fn wait_for_stop(stop_rx: &mut watch::Receiver<StopSignal>) -> EngineError {
    if let Err(err) = check_stop(stop_rx) {
        return err;
    }
    while stop_rx.changed().await.is_ok() {
        if let Err(err) = check_stop(stop_rx) {
            return err;
        }
    }
    std::future::pending().await
}

pub fn stop_from_cancel_rx(mut cancel_rx: watch::Receiver<bool>) -> watch::Receiver<StopSignal> {
    let initial = if *cancel_rx.borrow() {
        StopSignal::Cancel
    } else {
        StopSignal::Running
    };
    let (tx, rx) = watch::channel(initial);
    if initial == StopSignal::Running {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                while cancel_rx.changed().await.is_ok() {
                    if *cancel_rx.borrow() {
                        let _ = tx.send(StopSignal::Cancel);
                        break;
                    }
                }
            });
        }
    }
    rx
}

#[derive(Debug, Clone)]
pub struct RegulatorConfig {
    pub video_initial_concurrency: usize,
    pub video_max_concurrency: usize,
    pub audio_initial_concurrency: usize,
    pub audio_max_concurrency: usize,
    pub video_initial_rps: f64,
    pub audio_initial_rps: f64,
    pub host_initial_rps: f64,
    pub host_min_rps: f64,
    pub host_max_rps: f64,
    pub backoff_factor: f64,
    pub climb_interval: Duration,
    pub climb_step: f64,
    pub max_retry_after: Duration,
    pub consecutive_transport_error_threshold: u32,
    pub concurrency_recovery_streak: u32,
}

impl Default for RegulatorConfig {
    fn default() -> Self {
        Self::for_profile(SpeedProfile::Smart)
    }
}

impl RegulatorConfig {
    pub fn for_profile(profile: SpeedProfile) -> Self {
        match profile {
            SpeedProfile::Smart => Self {
                video_initial_concurrency: 4,
                video_max_concurrency: 6,
                audio_initial_concurrency: 2,
                audio_max_concurrency: 3,
                video_initial_rps: 16.0,
                audio_initial_rps: 8.0,
                host_initial_rps: 14.0,
                host_min_rps: 0.25,
                host_max_rps: 30.0,
                backoff_factor: 0.70,
                climb_interval: Duration::from_secs(15),
                climb_step: 0.5,
                max_retry_after: Duration::from_secs(30),
                consecutive_transport_error_threshold: 3,
                concurrency_recovery_streak: 8,
            },
            SpeedProfile::Fast => Self {
                video_initial_concurrency: 6,
                video_max_concurrency: 8,
                audio_initial_concurrency: 3,
                audio_max_concurrency: 4,
                video_initial_rps: 24.0,
                audio_initial_rps: 12.0,
                host_initial_rps: 22.0,
                host_min_rps: 0.50,
                host_max_rps: 45.0,
                backoff_factor: 0.75,
                climb_interval: Duration::from_secs(10),
                climb_step: 1.0,
                max_retry_after: Duration::from_secs(30),
                consecutive_transport_error_threshold: 4,
                concurrency_recovery_streak: 6,
            },
            SpeedProfile::Gentle => Self {
                video_initial_concurrency: 2,
                video_max_concurrency: 3,
                audio_initial_concurrency: 1,
                audio_max_concurrency: 2,
                video_initial_rps: 6.0,
                audio_initial_rps: 4.0,
                host_initial_rps: 6.0,
                host_min_rps: 0.20,
                host_max_rps: 12.0,
                backoff_factor: 0.60,
                climb_interval: Duration::from_secs(20),
                climb_step: 0.25,
                max_retry_after: Duration::from_secs(30),
                consecutive_transport_error_threshold: 2,
                concurrency_recovery_streak: 12,
            },
        }
    }
}

#[derive(Debug)]
struct BucketState {
    tokens: f64,
    capacity: f64,
    rate_bps: f64,
    last_refill: Instant,
}

#[derive(Debug, Clone)]
pub struct BandwidthLimiter {
    inner: Arc<Mutex<Option<BucketState>>>,
}

impl BandwidthLimiter {
    pub fn new(max_bytes_per_sec: Option<u64>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(build_bucket_state(max_bytes_per_sec))),
        }
    }

    pub fn set_limit(&self, max_bytes_per_sec: Option<u64>) {
        if let Ok(mut guard) = self.inner.lock() {
            *guard = build_bucket_state(max_bytes_per_sec);
        }
    }

    pub async fn consume(
        &self,
        bytes: u64,
        stop_rx: &watch::Receiver<StopSignal>,
    ) -> Result<(), EngineError> {
        check_stop(stop_rx)?;
        if bytes == 0 {
            return Ok(());
        }

        let mut remaining = bytes as f64;
        let mut stop_sub = stop_rx.clone();
        loop {
            check_stop(&stop_sub)?;
            let wait = {
                let Ok(mut opt) = self.inner.lock() else {
                    return Ok(());
                };
                let Some(bucket) = opt.as_mut() else {
                    return Ok(());
                };
                let now = Instant::now();
                let elapsed = now.duration_since(bucket.last_refill).as_secs_f64();
                bucket.tokens = (bucket.tokens + elapsed * bucket.rate_bps).min(bucket.capacity);
                bucket.last_refill = now;

                if bucket.tokens >= remaining {
                    bucket.tokens -= remaining;
                    return Ok(());
                }
                if bucket.tokens > 0.0 {
                    remaining -= bucket.tokens;
                    bucket.tokens = 0.0;
                }
                let need = remaining.min(bucket.capacity);
                Duration::from_secs_f64((need / bucket.rate_bps).max(0.005))
            };

            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                err = wait_for_stop(&mut stop_sub) => return Err(err),
            }
        }
    }
}

fn build_bucket_state(max_bytes_per_sec: Option<u64>) -> Option<BucketState> {
    max_bytes_per_sec.filter(|&b| b > 0).map(|bps| {
        let rate = bps as f64;
        let capacity = (rate * 0.5).max(32_768.0);
        let initial_tokens = (rate * 0.25).min(capacity);
        BucketState {
            tokens: initial_tokens,
            capacity,
            rate_bps: rate,
            last_refill: Instant::now(),
        }
    })
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HostRegulatorStats {
    pub host_rps: f64,
    pub video_concurrency: usize,
    pub audio_concurrency: usize,
    pub rate_limit_hits: u64,
    pub transport_errors: u64,
}

impl HostRegulatorStats {
    pub(crate) fn from_defaults(cfg: &RegulatorConfig) -> Self {
        Self {
            host_rps: cfg.host_initial_rps,
            video_concurrency: cfg.video_initial_concurrency,
            audio_concurrency: cfg.audio_initial_concurrency,
            rate_limit_hits: 0,
            transport_errors: 0,
        }
    }
}

pub(crate) fn limits_for_kind(cfg: &RegulatorConfig, kind: StreamKind) -> (usize, usize) {
    match kind {
        StreamKind::Video => (cfg.video_initial_concurrency, cfg.video_max_concurrency),
        StreamKind::Audio | StreamKind::Subtitle => {
            (cfg.audio_initial_concurrency, cfg.audio_max_concurrency)
        }
    }
}

pub(crate) fn default_backoff_for(attempt: u32) -> Duration {
    match attempt {
        0 => Duration::from_secs(2),
        1 => Duration::from_secs(5),
        2 => Duration::from_secs(10),
        3 => Duration::from_secs(15),
        4 => Duration::from_secs(25),
        _ => Duration::from_secs(30),
    }
}
