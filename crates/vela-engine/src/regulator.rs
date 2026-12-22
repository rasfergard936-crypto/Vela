use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::{watch, Notify};
use vela_core::StreamKind;

use crate::error::EngineError;
use crate::rate_control::{
    check_stop, default_backoff_for, limits_for_kind, wait_for_stop, StopSignal,
};
pub use crate::rate_control::{HostRegulatorStats, RegulatorConfig};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct StreamKey {
    kind: StreamKind,
}

#[derive(Debug)]
struct StreamBucket {
    in_flight: usize,
    limit: usize,
    max_limit: usize,
    clean_streak: u32,
    consecutive_transport_errors: u32,
    next_slot: Instant,
    notify: Arc<Notify>,
}

#[derive(Debug)]
struct HostState {
    host_rps: f64,
    next_host_slot: Instant,
    cooldown_until: Instant,
    penalty_gate_until: Option<Instant>,
    last_rate_limit_at: Option<Instant>,
    last_climb_at: Instant,
    rate_limit_hits: u64,
    transport_errors: u64,
    streams: HashMap<StreamKey, StreamBucket>,
}

impl HostState {
    fn new(cfg: &RegulatorConfig, now: Instant) -> Self {
        Self {
            host_rps: cfg.host_initial_rps,
            next_host_slot: now,
            cooldown_until: now,
            penalty_gate_until: None,
            last_rate_limit_at: None,
            last_climb_at: now,
            rate_limit_hits: 0,
            transport_errors: 0,
            streams: HashMap::new(),
        }
    }

    fn bucket_mut(
        &mut self,
        kind: StreamKind,
        cfg: &RegulatorConfig,
        now: Instant,
    ) -> &mut StreamBucket {
        self.streams.entry(StreamKey { kind }).or_insert_with(|| {
            let (limit, max_limit) = limits_for_kind(cfg, kind);
            StreamBucket {
                in_flight: 0,
                limit,
                max_limit,
                clean_streak: 0,
                consecutive_transport_errors: 0,
                next_slot: now,
                notify: Arc::new(Notify::new()),
            }
        })
    }
}

#[derive(Debug)]
struct RegulatorInner {
    config: RegulatorConfig,
    hosts: HashMap<String, HostState>,
}

impl RegulatorInner {
    fn host_mut(&mut self, host: &str, now: Instant) -> &mut HostState {
        let cfg = &self.config;
        self.hosts
            .entry(host.to_string())
            .or_insert_with(|| HostState::new(cfg, now))
    }
}

pub struct SlotGuard {
    inner: Arc<Mutex<RegulatorInner>>,
    host: String,
    kind: StreamKind,
    notify: Arc<Notify>,
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(h) = inner.hosts.get_mut(&self.host) {
                if let Some(bucket) = h.streams.get_mut(&StreamKey { kind: self.kind }) {
                    bucket.in_flight = bucket.in_flight.saturating_sub(1);
                }
            }
        }
        self.notify.notify_waiters();
    }
}

#[derive(Debug, Clone)]
pub struct HostRegulator {
    inner: Arc<Mutex<RegulatorInner>>,
}

impl HostRegulator {
    pub fn new(config: RegulatorConfig) -> Self {
        Self {
            inner: Arc::new(Mutex::new(RegulatorInner {
                config,
                hosts: HashMap::new(),
            })),
        }
    }

    pub fn update_config(&self, config: RegulatorConfig) {
        let mut notifies = Vec::new();
        if let Ok(mut inner) = self.inner.lock() {
            inner.config = config;
            let cfg = inner.config.clone();
            for host in inner.hosts.values_mut() {
                host.host_rps = host.host_rps.clamp(cfg.host_min_rps, cfg.host_max_rps);
                for (key, bucket) in &mut host.streams {
                    let (_, max_limit) = limits_for_kind(&cfg, key.kind);
                    let prev = bucket.limit;
                    bucket.max_limit = max_limit;
                    bucket.limit = bucket.limit.clamp(1, max_limit.max(1));
                    if bucket.limit > prev {
                        notifies.push(Arc::clone(&bucket.notify));
                    }
                }
            }
        }
        for n in notifies {
            n.notify_waiters();
        }
    }

    pub fn max_concurrency(&self, kind: StreamKind) -> usize {
        let Ok(inner) = self.inner.lock() else {
            return 1;
        };
        limits_for_kind(&inner.config, kind).1
    }

    pub async fn acquire_slot(&self, host: &str, kind: StreamKind) -> SlotGuard {
        let (_tx, rx) = watch::channel(StopSignal::Running);
        match self.acquire_slot_cancellable(host, kind, &rx).await {
            Ok(guard) => guard,
            Err(_) => {
                // Unreachable when sender is held alive above.
                let notify = Arc::new(Notify::new());
                SlotGuard {
                    inner: Arc::clone(&self.inner),
                    host: host.to_string(),
                    kind,
                    notify,
                }
            }
        }
    }

    pub async fn acquire_slot_cancellable(
        &self,
        host: &str,
        kind: StreamKind,
        stop_rx: &watch::Receiver<StopSignal>,
    ) -> Result<SlotGuard, EngineError> {
        let mut stop_sub = stop_rx.clone();
        let (guard, wait_until) = loop {
            check_stop(&stop_sub)?;
            let now = Instant::now();
            let acquired = {
                let mut inner = self
                    .inner
                    .lock()
                    .map_err(|_| EngineError::StreamAborted("regulator mutex poisoned".into()))?;
                let cfg = inner.config.clone();
                let host_state = inner.host_mut(host, now);
                let host_rps = host_state.host_rps.max(cfg.host_min_rps);
                let cooldown_until = host_state.cooldown_until;
                let kind_rps = match kind {
                    StreamKind::Video => cfg.video_initial_rps,
                    StreamKind::Audio | StreamKind::Subtitle => cfg.audio_initial_rps,
                }
                .min(host_rps.max(1.0));

                let host_slot = host_state.next_host_slot.max(now).max(cooldown_until);
                let bucket = host_state.bucket_mut(kind, &cfg, now);
                if bucket.in_flight >= bucket.limit {
                    Err(Arc::clone(&bucket.notify))
                } else {
                    bucket.in_flight += 1;
                    let notify = Arc::clone(&bucket.notify);
                    let host_interval = Duration::from_secs_f64(1.0 / host_rps);
                    let kind_interval = Duration::from_secs_f64(1.0 / kind_rps.max(0.5));
                    let kind_slot = bucket.next_slot.max(now).max(cooldown_until);
                    let dispatch_at = host_slot.max(kind_slot);
                    bucket.next_slot = dispatch_at + kind_interval;
                    host_state.next_host_slot = dispatch_at + host_interval;
                    Ok((notify, dispatch_at))
                }
            };

            match acquired {
                Ok((notify, dispatch_at)) => {
                    let guard = SlotGuard {
                        inner: Arc::clone(&self.inner),
                        host: host.to_string(),
                        kind,
                        notify,
                    };
                    break (guard, dispatch_at);
                }
                Err(n) => {
                    let notified = n.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    tokio::select! {
                        _ = &mut notified => {}
                        err = wait_for_stop(&mut stop_sub) => return Err(err),
                    }
                }
            }
        };

        let now = Instant::now();
        if wait_until > now {
            tokio::select! {
                _ = tokio::time::sleep_until(tokio::time::Instant::from_std(wait_until)) => {}
                err = wait_for_stop(&mut stop_sub) => return Err(err),
            }
        }
        Ok(guard)
    }

    pub async fn on_success(&self, host: &str, kind: StreamKind) {
        let now = Instant::now();
        let notify = {
            let Ok(mut inner) = self.inner.lock() else {
                return;
            };
            let cfg = inner.config.clone();
            let host_state = inner.host_mut(host, now);
            let n = {
                let bucket = host_state.bucket_mut(kind, &cfg, now);
                bucket.consecutive_transport_errors = 0;
                bucket.clean_streak = bucket.clean_streak.saturating_add(1);
                if bucket.clean_streak >= cfg.concurrency_recovery_streak
                    && bucket.limit < bucket.max_limit
                {
                    bucket.limit += 1;
                    bucket.clean_streak = 0;
                    Some(Arc::clone(&bucket.notify))
                } else {
                    None
                }
            };
            let climb_ready = now.duration_since(host_state.last_climb_at) >= cfg.climb_interval;
            let rl_clear = host_state
                .last_rate_limit_at
                .is_none_or(|t| now.duration_since(t) >= cfg.climb_interval);
            if climb_ready && rl_clear {
                host_state.host_rps = (host_state.host_rps + cfg.climb_step).min(cfg.host_max_rps);
                host_state.last_climb_at = now;
            }
            n
        };
        if let Some(n) = notify {
            n.notify_waiters();
        }
    }

    pub async fn on_rate_limit(
        &self,
        host: &str,
        kind: StreamKind,
        retry_after: Option<Duration>,
        attempt: u32,
    ) -> Duration {
        let now = Instant::now();
        let raw_backoff = retry_after.unwrap_or_else(|| default_backoff_for(attempt));
        let Ok(mut inner) = self.inner.lock() else {
            return raw_backoff;
        };
        let cfg = inner.config.clone();
        let backoff = raw_backoff.clamp(Duration::from_millis(10), cfg.max_retry_after);
        let host_state = inner.host_mut(host, now);

        host_state.rate_limit_hits = host_state.rate_limit_hits.saturating_add(1);
        host_state.bucket_mut(kind, &cfg, now).clean_streak = 0;

        if host_state.penalty_gate_until.is_none_or(|gate| now >= gate) {
            host_state.host_rps = (host_state.host_rps * cfg.backoff_factor).max(cfg.host_min_rps);
            for bucket in host_state.streams.values_mut() {
                bucket.clean_streak = 0;
                if bucket.limit > 1 {
                    bucket.limit -= 1;
                }
            }
            host_state.penalty_gate_until = Some(now + backoff);
        }

        let target_cooldown = now + backoff;
        if target_cooldown > host_state.cooldown_until {
            host_state.cooldown_until = target_cooldown;
        }
        if host_state.next_host_slot < host_state.cooldown_until {
            host_state.next_host_slot = host_state.cooldown_until;
        }
        host_state.last_rate_limit_at = Some(now);
        host_state.last_climb_at = now;
        backoff
    }

    pub async fn on_transport_error(&self, host: &str, kind: StreamKind) {
        let now = Instant::now();
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        let cfg = inner.config.clone();
        let host_state = inner.host_mut(host, now);
        host_state.transport_errors = host_state.transport_errors.saturating_add(1);
        let sustained = {
            let bucket = host_state.bucket_mut(kind, &cfg, now);
            bucket.clean_streak = 0;
            bucket.consecutive_transport_errors =
                bucket.consecutive_transport_errors.saturating_add(1);
            if bucket.consecutive_transport_errors >= cfg.consecutive_transport_error_threshold {
                bucket.consecutive_transport_errors = 0;
                if bucket.limit > 1 {
                    bucket.limit -= 1;
                }
                true
            } else {
                false
            }
        };
        if sustained {
            host_state.host_rps = (host_state.host_rps * 0.85).max(cfg.host_min_rps);
        }
    }

    pub async fn stats_for(&self, host: &str) -> HostRegulatorStats {
        let Ok(inner) = self.inner.lock() else {
            return HostRegulatorStats::from_defaults(&RegulatorConfig::default());
        };
        let cfg = &inner.config;
        match inner.hosts.get(host) {
            Some(h) => HostRegulatorStats {
                host_rps: h.host_rps,
                video_concurrency: h
                    .streams
                    .get(&StreamKey {
                        kind: StreamKind::Video,
                    })
                    .map_or(cfg.video_initial_concurrency, |b| b.limit),
                audio_concurrency: h
                    .streams
                    .get(&StreamKey {
                        kind: StreamKind::Audio,
                    })
                    .map_or(cfg.audio_initial_concurrency, |b| b.limit),
                rate_limit_hits: h.rate_limit_hits,
                transport_errors: h.transport_errors,
            },
            None => HostRegulatorStats::from_defaults(cfg),
        }
    }
}
