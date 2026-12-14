use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::Client;
use tokio::sync::{watch, Mutex};
use tokio::task::JoinSet;
use tokio::time::sleep_until;
use vela_core::manifest::MediaSegment;
use vela_core::progress::MonotonicProgressTracker;
use vela_core::state::{transition, JobEvent, JobState};
use vela_core::url::ScopedHeaders;
use vela_core::StreamKind;

use crate::error::EngineError;
use crate::hls_downloader::{DownloadProgress, StreamSpec};
use crate::regulator::HostRegulator;
use crate::segment_worker::{fetch_single_segment, KeyCache, SegmentOutcome, SegmentRequest};

const MAX_SEGMENT_RETRIES: u32 = 12;

#[derive(Debug, Clone, Eq, PartialEq)]
struct PendingSegment {
    seq_index: u64,
    attempt: u32,
    segment_idx: usize,
}

impl Ord for PendingSegment {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.seq_index.cmp(&other.seq_index)
    }
}

impl PartialOrd for PendingSegment {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

pub(crate) struct SharedProgress {
    pub tracker: MonotonicProgressTracker,
    pub video_done: usize,
    pub audio_done: usize,
    pub rate_limit_hits: u64,
    pub state: JobState,
    pub started_at: Instant,
    pub bytes_done: u64,
}

pub(crate) struct StreamResult {
    pub kind: StreamKind,
    pub init_file: Option<PathBuf>,
    pub files: Vec<PathBuf>,
    pub total_bytes: u64,
    pub http2_responses: u64,
    pub rate_limit_hits: u64,
    pub transport_retries: u64,
    pub max_inter_completion_gap: Duration,
}

#[derive(Clone)]
pub(crate) struct StreamRunnerCtx {
    pub client: Client,
    pub regulator: Arc<HostRegulator>,
    pub key_cache: KeyCache,
    pub scoped_headers: Option<ScopedHeaders>,
    pub max_retry_after_secs: u64,
    pub shared: Arc<Mutex<SharedProgress>>,
    pub progress_tx: watch::Sender<DownloadProgress>,
    pub cancel: watch::Receiver<bool>,
}

struct StreamLoopState {
    kind: StreamKind,
    output_dir: PathBuf,
    segments: Vec<MediaSegment>,
    pending: VecDeque<PendingSegment>,
    delayed: BinaryHeap<Reverse<(Instant, u64, PendingSegment)>>,
    in_flight: JoinSet<(PendingSegment, PathBuf, SegmentOutcome)>,
    completed_paths: Vec<Option<PathBuf>>,
    total_bytes: u64,
    http2_responses: u64,
    rate_limit_hits: u64,
    transport_retries: u64,
    last_completion: Instant,
    max_gap: Duration,
}

pub(crate) async fn run_stream(
    ctx: StreamRunnerCtx,
    spec: StreamSpec,
) -> Result<StreamResult, EngineError> {
    let init_file = fetch_init_segment_if_present(&ctx, &spec).await?;
    let total = spec.manifest.segments.len();
    let pending = spec
        .manifest
        .segments
        .iter()
        .enumerate()
        .map(|(idx, seg)| PendingSegment {
            seq_index: seg.seq_index,
            attempt: 0,
            segment_idx: idx,
        })
        .collect();

    let mut st = StreamLoopState {
        kind: spec.kind,
        output_dir: spec.output_dir,
        segments: spec.manifest.segments,
        pending,
        delayed: BinaryHeap::new(),
        in_flight: JoinSet::new(),
        completed_paths: vec![None; total],
        total_bytes: 0,
        http2_responses: 0,
        rate_limit_hits: 0,
        transport_retries: 0,
        last_completion: Instant::now(),
        max_gap: Duration::ZERO,
    };

    let max_spawn = match st.kind {
        StreamKind::Video => 6usize,
        StreamKind::Audio | StreamKind::Subtitle => 3usize,
    };

    while !st.pending.is_empty() || !st.delayed.is_empty() || !st.in_flight.is_empty() {
        if *ctx.cancel.borrow() {
            return Err(EngineError::Cancelled);
        }
        drain_ready_delayed(&mut st);
        spawn_pending_batch(&ctx, &mut st, max_spawn);

        if st.in_flight.is_empty() {
            if let Some(Reverse((next_ready, _, _))) = st.delayed.peek() {
                sleep_until(tokio::time::Instant::from_std(*next_ready)).await;
            }
            continue;
        }

        if let Some(joined) = st.in_flight.join_next().await {
            let (item, out_path, outcome) =
                joined.map_err(|e| EngineError::StreamAborted(e.to_string()))?;
            handle_segment_outcome(&ctx, &mut st, item, out_path, outcome).await?;
        }
    }

    let files = collect_completed_paths(st.completed_paths)?;
    Ok(StreamResult {
        kind: st.kind,
        init_file,
        files,
        total_bytes: st.total_bytes,
        http2_responses: st.http2_responses,
        rate_limit_hits: st.rate_limit_hits,
        transport_retries: st.transport_retries,
        max_inter_completion_gap: st.max_gap,
    })
}

fn drain_ready_delayed(st: &mut StreamLoopState) {
    let now = Instant::now();
    while let Some(Reverse((ready_at, _, _))) = st.delayed.peek() {
        if *ready_at <= now {
            if let Some(Reverse((_, _, item))) = st.delayed.pop() {
                st.pending.push_back(item);
            }
        } else {
            break;
        }
    }
}

fn spawn_pending_batch(ctx: &StreamRunnerCtx, st: &mut StreamLoopState, max_spawn: usize) {
    while st.in_flight.len() < max_spawn {
        let Some(item) = st.pending.pop_front() else {
            break;
        };
        let seg = st.segments[item.segment_idx].clone();
        let out_path = st.output_dir.join(format!("seg_{:06}.ts", item.seq_index));
        let c = ctx.clone();
        let kind = st.kind;
        st.in_flight.spawn(async move {
            let outcome = fetch_with_slot(&c, kind, &seg, &out_path).await;
            (item, out_path, outcome)
        });
    }
}

async fn handle_segment_outcome(
    ctx: &StreamRunnerCtx,
    st: &mut StreamLoopState,
    mut item: PendingSegment,
    out_path: PathBuf,
    outcome: SegmentOutcome,
) -> Result<(), EngineError> {
    let host = st.segments[item.segment_idx].url.host();
    match outcome {
        SegmentOutcome::Completed { bytes, http2 } => {
            ctx.regulator.on_success(host, st.kind).await;
            let now = Instant::now();
            st.max_gap = st.max_gap.max(now.duration_since(st.last_completion));
            st.last_completion = now;
            st.total_bytes = st.total_bytes.saturating_add(bytes);
            if http2 {
                st.http2_responses = st.http2_responses.saturating_add(1);
            }
            st.completed_paths[item.segment_idx] = Some(out_path);
            update_shared_progress(ctx, st.kind, bytes, None).await;
        }
        SegmentOutcome::RateLimited { retry_after } => {
            st.rate_limit_hits = st.rate_limit_hits.saturating_add(1);
            let delay = ctx
                .regulator
                .on_rate_limit(host, st.kind, retry_after, item.attempt)
                .await;
            item.attempt = item.attempt.saturating_add(1);
            if item.attempt > MAX_SEGMENT_RETRIES {
                return Err(EngineError::RateLimitExhausted {
                    url: st.segments[item.segment_idx].url.to_string(),
                });
            }
            update_shared_progress(ctx, st.kind, 0, Some(delay)).await;
            st.delayed
                .push(Reverse((Instant::now() + delay, item.seq_index, item)));
        }
        SegmentOutcome::TransientError {
            message,
            is_transport,
        } => {
            if is_transport {
                ctx.regulator.on_transport_error(host, st.kind).await;
            }
            st.transport_retries = st.transport_retries.saturating_add(1);
            item.attempt = item.attempt.saturating_add(1);
            if item.attempt > MAX_SEGMENT_RETRIES {
                return Err(EngineError::StreamAborted(format!(
                    "segment {} failed after {MAX_SEGMENT_RETRIES} retries: {message}",
                    item.seq_index
                )));
            }
            let delay_ms = (250u64 * u64::from(item.attempt)).min(4_000);
            st.delayed.push(Reverse((
                Instant::now() + Duration::from_millis(delay_ms),
                item.seq_index,
                item,
            )));
        }
        SegmentOutcome::FatalError(err) => return Err(err),
    }
    Ok(())
}

fn collect_completed_paths(paths: Vec<Option<PathBuf>>) -> Result<Vec<PathBuf>, EngineError> {
    paths
        .into_iter()
        .enumerate()
        .map(|(i, opt)| {
            opt.ok_or_else(|| {
                EngineError::StreamAborted(format!("missing completed segment at index {i}"))
            })
        })
        .collect()
}

async fn fetch_init_segment_if_present(
    ctx: &StreamRunnerCtx,
    spec: &StreamSpec,
) -> Result<Option<PathBuf>, EngineError> {
    let Some(init) = &spec.manifest.init_segment else {
        return Ok(None);
    };
    let path = spec.output_dir.join("init.mp4");
    let _guard = ctx.regulator.acquire_slot(init.url.host(), spec.kind).await;
    match fetch_single_segment(SegmentRequest {
        client: &ctx.client,
        url: &init.url,
        byte_range: init.byte_range,
        key: None,
        key_cache: &ctx.key_cache,
        scoped_headers: ctx.scoped_headers.as_ref(),
        output_path: &path,
        max_retry_after_secs: ctx.max_retry_after_secs,
    })
    .await
    {
        SegmentOutcome::Completed { .. } => {
            ctx.regulator.on_success(init.url.host(), spec.kind).await;
            Ok(Some(path))
        }
        SegmentOutcome::FatalError(e) => Err(e),
        SegmentOutcome::RateLimited { .. } | SegmentOutcome::TransientError { .. } => Err(
            EngineError::StreamAborted("failed to fetch init segment".to_string()),
        ),
    }
}

async fn fetch_with_slot(
    ctx: &StreamRunnerCtx,
    kind: StreamKind,
    seg: &MediaSegment,
    out_path: &Path,
) -> SegmentOutcome {
    let _guard = ctx.regulator.acquire_slot(seg.url.host(), kind).await;
    if *ctx.cancel.borrow() {
        return SegmentOutcome::FatalError(EngineError::Cancelled);
    }

    fetch_single_segment(SegmentRequest {
        client: &ctx.client,
        url: &seg.url,
        byte_range: seg.byte_range,
        key: seg.key.as_ref(),
        key_cache: &ctx.key_cache,
        scoped_headers: ctx.scoped_headers.as_ref(),
        output_path: out_path,
        max_retry_after_secs: ctx.max_retry_after_secs,
    })
    .await
}

async fn update_shared_progress(
    ctx: &StreamRunnerCtx,
    kind: StreamKind,
    bytes: u64,
    rate_limit_delay: Option<Duration>,
) {
    let mut guard = ctx.shared.lock().await;
    if let Some(delay) = rate_limit_delay {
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
    }

    let elapsed_secs = guard.started_at.elapsed().as_secs_f64().max(0.001);
    let instant_bps = (guard.bytes_done as f64) / elapsed_secs;
    let vd = guard.video_done;
    let ad = guard.audio_done;
    let snap = guard.tracker.update_download(vd, ad, instant_bps);
    let state_label = guard.state.label();
    let rl_hits = guard.rate_limit_hits;
    drop(guard);

    let _ = ctx.progress_tx.send(DownloadProgress {
        state_label,
        percent: snap.percent,
        smoothed_bytes_per_sec: snap.smoothed_bytes_per_sec,
        video_done: snap.video_done,
        video_total: snap.video_total,
        audio_done: snap.audio_done,
        audio_total: snap.audio_total,
        rate_limit_hits: rl_hits,
    });
}
