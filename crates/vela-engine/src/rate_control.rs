use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{watch, Mutex};
use vela_core::types::SpeedProfile;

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
    inner: Option<Arc<Mutex<BucketState>>>,
}

impl BandwidthLimiter {
    pub fn new(max_bytes_per_sec: Option<u64>) -> Self {
        let inner = max_bytes_per_sec.filter(|&b| b > 0).map(|bps| {
            let rate = bps as f64;
            let capacity = (rate * 0.5).max(32_768.0);
            let initial_tokens = (rate * 0.25).min(capacity);
            Arc::new(Mutex::new(BucketState {
                tokens: initial_tokens,
                capacity,
                rate_bps: rate,
                last_refill: Instant::now(),
            }))
        });
        Self { inner }
    }

    pub async fn consume(
        &self,
        bytes: u64,
        stop_rx: &watch::Receiver<StopSignal>,
    ) -> Result<(), EngineError> {
        check_stop(stop_rx)?;
        let Some(bucket) = &self.inner else {
            return Ok(());
        };
        if bytes == 0 {
            return Ok(());
        }

        let mut remaining = bytes as f64;
        let mut stop_sub = stop_rx.clone();
        loop {
            check_stop(&stop_sub)?;
            let wait = {
                let mut guard = bucket.lock().await;
                let now = Instant::now();
                let elapsed = now.duration_since(guard.last_refill).as_secs_f64();
                guard.tokens = (guard.tokens + elapsed * guard.rate_bps).min(guard.capacity);
                guard.last_refill = now;

                if guard.tokens >= remaining {
                    guard.tokens -= remaining;
                    return Ok(());
                }
                if guard.tokens > 0.0 {
                    remaining -= guard.tokens;
                    guard.tokens = 0.0;
                }
                let need = remaining.min(guard.capacity);
                Duration::from_secs_f64((need / guard.rate_bps).max(0.005))
            };

            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                changed = stop_sub.changed() => {
                    if changed.is_ok() {
                        check_stop(&stop_sub)?;
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HostRegulatorStats {
    pub host_rps: f64,
    pub video_concurrency: usize,
    pub audio_concurrency: usize,
    pub rate_limit_hits: u64,
    pub transport_errors: u64,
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
