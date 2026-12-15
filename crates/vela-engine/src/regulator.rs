use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{watch, Mutex, Notify};
use vela_core::StreamKind;

use crate::error::EngineError;
pub use crate::rate_control::RegulatorConfig;
use crate::rate_control::{check_stop, StopSignal};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HostRegulatorStats {
    pub host_rps: f64,
    pub video_concurrency: usize,
    pub audio_concurrency: usize,
    pub rate_limit_hits: u64,
    pub transport_errors: u64,
}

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
    last_penalty_at: Option<Instant>,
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
            last_penalty_at: None,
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
            let (limit, max_limit) = match kind {
                StreamKind::Video => (cfg.video_initial_concurrency, cfg.video_max_concurrency),
                StreamKind::Audio | StreamKind::Subtitle => {
                    (cfg.audio_initial_concurrency, cfg.audio_max_concurrency)
                }
            };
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

pub struct SlotGuard {
    state: Arc<Mutex<HashMap<String, HostState>>>,
    host: String,
    kind: StreamKind,
    notify: Arc<Notify>,
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        let state = Arc::clone(&self.state);
        let host = self.host.clone();
        let kind = self.kind;
        let notify = Arc::clone(&self.notify);

        if let Ok(mut map) = state.try_lock() {
            if let Some(h) = map.get_mut(&host) {
                if let Some(bucket) = h.streams.get_mut(&StreamKey { kind }) {
                    bucket.in_flight = bucket.in_flight.saturating_sub(1);
                }
            }
            notify.notify_waiters();
            return;
        }

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let mut map = state.lock().await;
                if let Some(h) = map.get_mut(&host) {
                    if let Some(bucket) = h.streams.get_mut(&StreamKey { kind }) {
                        bucket.in_flight = bucket.in_flight.saturating_sub(1);
                    }
                }
                drop(map);
                notify.notify_waiters();
            });
        }
    }
}

#[derive(Debug, Clone)]
pub struct HostRegulator {
    config: RegulatorConfig,
    hosts: Arc<Mutex<HashMap<String, HostState>>>,
}

impl HostRegulator {
    pub fn new(config: RegulatorConfig) -> Self {
        Self {
            config,
            hosts: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn max_concurrency(&self, kind: StreamKind) -> usize {
        match kind {
            StreamKind::Video => self.config.video_max_concurrency,
            StreamKind::Audio | StreamKind::Subtitle => self.config.audio_max_concurrency,
        }
    }

    pub async fn acquire_slot(&self, host: &str, kind: StreamKind) -> SlotGuard {
        let (_tx, rx) = watch::channel(StopSignal::Running);
        match self.acquire_slot_cancellable(host, kind, &rx).await {
            Ok(guard) => guard,
            Err(_) => unreachable!(),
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
            let mut map = self.hosts.lock().await;
            let host_state = map
                .entry(host.to_string())
                .or_insert_with(|| HostState::new(&self.config, now));

            let host_rps = host_state.host_rps.max(self.config.host_min_rps);
            let cooldown_until = host_state.cooldown_until;
            let kind_rps = match kind {
                StreamKind::Video => self.config.video_initial_rps,
                StreamKind::Audio | StreamKind::Subtitle => self.config.audio_initial_rps,
            }
            .min(host_rps.max(1.0));

            let notify = {
                let bucket = host_state.bucket_mut(kind, &self.config, now);
                if bucket.in_flight < bucket.limit {
                    bucket.in_flight += 1;
                    Arc::clone(&bucket.notify)
                } else {
                    let n = Arc::clone(&bucket.notify);
                    let notified = n.notified();
                    drop(map);
                    tokio::select! {
                        _ = notified => {}
                        changed = stop_sub.changed() => {
                            if changed.is_ok() {
                                check_stop(&stop_sub)?;
                            }
                        }
                    }
                    continue;
                }
            };

            let host_interval = Duration::from_secs_f64(1.0 / host_rps);
            let kind_interval = Duration::from_secs_f64(1.0 / kind_rps.max(0.5));

            let host_slot = host_state.next_host_slot.max(now).max(cooldown_until);
            let kind_slot = {
                let bucket = host_state.bucket_mut(kind, &self.config, now);
                bucket.next_slot.max(now).max(cooldown_until)
            };

            let dispatch_at = host_slot.max(kind_slot);
            host_state.next_host_slot = dispatch_at + host_interval;
            if let Some(bucket) = host_state.streams.get_mut(&StreamKey { kind }) {
                bucket.next_slot = dispatch_at + kind_interval;
            }

            let guard = SlotGuard {
                state: Arc::clone(&self.hosts),
                host: host.to_string(),
                kind,
                notify,
            };
            break (guard, dispatch_at);
        };

        let now = Instant::now();
        if wait_until > now {
            tokio::select! {
                _ = tokio::time::sleep_until(tokio::time::Instant::from_std(wait_until)) => {}
                changed = stop_sub.changed() => {
                    if changed.is_ok() {
                        check_stop(&stop_sub)?;
                    }
                }
            }
        }
        Ok(guard)
    }

    pub async fn on_success(&self, host: &str, kind: StreamKind) {
        let now = Instant::now();
        let mut map = self.hosts.lock().await;
        let host_state = map
            .entry(host.to_string())
            .or_insert_with(|| HostState::new(&self.config, now));

        let streak_threshold = self.config.concurrency_recovery_streak;
        let notify = {
            let bucket = host_state.bucket_mut(kind, &self.config, now);
            bucket.consecutive_transport_errors = 0;
            bucket.clean_streak = bucket.clean_streak.saturating_add(1);
            if bucket.clean_streak >= streak_threshold && bucket.limit < bucket.max_limit {
                bucket.limit += 1;
                bucket.clean_streak = 0;
                Some(Arc::clone(&bucket.notify))
            } else {
                None
            }
        };

        let climb_ready =
            now.duration_since(host_state.last_climb_at) >= self.config.climb_interval;
        let rl_clear = host_state
            .last_rate_limit_at
            .is_none_or(|t| now.duration_since(t) >= self.config.climb_interval);
        if climb_ready && rl_clear {
            host_state.host_rps =
                (host_state.host_rps + self.config.climb_step).min(self.config.host_max_rps);
            host_state.last_climb_at = now;
        }

        drop(map);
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
        let backoff = raw_backoff.clamp(Duration::from_millis(10), self.config.max_retry_after);

        let mut map = self.hosts.lock().await;
        let host_state = map
            .entry(host.to_string())
            .or_insert_with(|| HostState::new(&self.config, now));

        host_state.rate_limit_hits = host_state.rate_limit_hits.saturating_add(1);

        let should_penalize = host_state
            .last_penalty_at
            .is_none_or(|prev| now >= host_state.cooldown_until && now > prev);

        if should_penalize {
            host_state.host_rps =
                (host_state.host_rps * self.config.backoff_factor).max(self.config.host_min_rps);
            host_state.last_penalty_at = Some(now);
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

        let bucket = host_state.bucket_mut(kind, &self.config, now);
        bucket.clean_streak = 0;

        backoff
    }

    pub async fn on_transport_error(&self, host: &str, kind: StreamKind) {
        let now = Instant::now();
        let mut map = self.hosts.lock().await;
        let host_state = map
            .entry(host.to_string())
            .or_insert_with(|| HostState::new(&self.config, now));

        host_state.transport_errors = host_state.transport_errors.saturating_add(1);
        let threshold = self.config.consecutive_transport_error_threshold;
        let min_rps = self.config.host_min_rps;

        let sustained = {
            let bucket = host_state.bucket_mut(kind, &self.config, now);
            bucket.clean_streak = 0;
            bucket.consecutive_transport_errors =
                bucket.consecutive_transport_errors.saturating_add(1);
            if bucket.consecutive_transport_errors >= threshold {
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
            host_state.host_rps = (host_state.host_rps * 0.85).max(min_rps);
        }
    }

    pub async fn stats_for(&self, host: &str) -> HostRegulatorStats {
        let map = self.hosts.lock().await;
        match map.get(host) {
            Some(h) => HostRegulatorStats {
                host_rps: h.host_rps,
                video_concurrency: h
                    .streams
                    .get(&StreamKey {
                        kind: StreamKind::Video,
                    })
                    .map_or(self.config.video_initial_concurrency, |b| b.limit),
                audio_concurrency: h
                    .streams
                    .get(&StreamKey {
                        kind: StreamKind::Audio,
                    })
                    .map_or(self.config.audio_initial_concurrency, |b| b.limit),
                rate_limit_hits: h.rate_limit_hits,
                transport_errors: h.transport_errors,
            },
            None => HostRegulatorStats {
                host_rps: self.config.host_initial_rps,
                video_concurrency: self.config.video_initial_concurrency,
                audio_concurrency: self.config.audio_initial_concurrency,
                rate_limit_hits: 0,
                transport_errors: 0,
            },
        }
    }
}

fn default_backoff_for(attempt: u32) -> Duration {
    match attempt {
        0 => Duration::from_secs(2),
        1 => Duration::from_secs(5),
        _ => Duration::from_secs(10),
    }
}
