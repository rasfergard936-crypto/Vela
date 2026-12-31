use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::Client;
use tokio::sync::{watch, Mutex};
use tokio::task::JoinSet;
use tokio::time::sleep_until;
use vela_core::manifest::MediaSegment;
use vela_core::segment_probe::SegmentRole;
use vela_core::url::ScopedHeaders;
use vela_core::StreamKind;

use crate::checkpoint::{
    init_or_load_segment_checkpoints, log_stream_summary, CheckpointHandle,
    SegmentCheckpointSyncInput, StreamCheckpointMeta,
};
use crate::error::EngineError;
use crate::rate_control::{check_stop, wait_for_stop, BandwidthLimiter, StopSignal};
use crate::regulator::HostRegulator;
use crate::segment_worker::{KeyCache, RetryCause, SegmentOutcome};
use crate::segmented::{DownloadProgress, StreamSpec};
use crate::stream_helpers::{
    collect_completed_paths, drain_ready_delayed, fetch_init_segment_if_present, fetch_with_slot,
    PendingSegment,
};
use crate::stream_progress::{update_shared_progress, SharedProgress};

const MAX_SEGMENT_RETRIES: u32 = 16;

pub(crate) struct StreamResult {
    pub kind: StreamKind,
    pub init_file: Option<PathBuf>,
    pub files: Vec<PathBuf>,
    pub total_bytes: u64,
    pub http2_responses: u64,
    pub rate_limit_hits: u64,
    pub transport_retries: u64,
    pub max_inter_completion_gap: Duration,
    pub has_discontinuity: bool,
    pub duration_secs: Option<f64>,
    pub min_segment_duration_secs: Option<f64>,
}

#[derive(Clone)]
pub(crate) struct StreamRunnerCtx {
    pub client: Client,
    pub regulator: Arc<HostRegulator>,
    pub bandwidth_limiter: Option<Arc<BandwidthLimiter>>,
    pub key_cache: KeyCache,
    pub max_retry_after_secs: u64,
    pub shared: Arc<Mutex<SharedProgress>>,
    pub progress_tx: watch::Sender<DownloadProgress>,
    pub stop_rx: watch::Receiver<StopSignal>,
    pub mode_label: &'static str,
    pub allow_private_network: bool,
}

struct StreamLoopState {
    kind: StreamKind,
    output_dir: PathBuf,
    scoped_headers: Option<ScopedHeaders>,
    checkpoint: Option<CheckpointHandle>,
    segments: Vec<MediaSegment>,
    role: SegmentRole,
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
    let stream_started = Instant::now();
    check_stop(&ctx.stop_rx)?;
    let has_discontinuity = spec.manifest.has_discontinuity;
    let duration_sum: f64 = spec
        .manifest
        .segments
        .iter()
        .map(|s| f64::from(s.duration_secs))
        .sum();
    let duration_secs = (duration_sum.is_finite() && duration_sum > 0.0).then_some(duration_sum);
    let min_segment_duration_secs = spec
        .manifest
        .segments
        .iter()
        .map(|s| f64::from(s.duration_secs))
        .filter(|d| d.is_finite() && *d > 0.0)
        .reduce(f64::min);

    let stored_meta = spec
        .checkpoint
        .as_ref()
        .and_then(|ckpt| ckpt.store.get_stream(&ckpt.stream_id).ok().flatten())
        .and_then(|rec| serde_json::from_str::<StreamCheckpointMeta>(&rec.headers_json).ok());
    let init_res = fetch_init_segment_if_present(
        &ctx,
        &spec,
        stored_meta.as_ref().and_then(|m| m.init_actual_bytes),
        stored_meta
            .as_ref()
            .and_then(|m| m.init_sha256_hex.as_deref()),
    )
    .await?;
    let init_actual_bytes = init_res.as_ref().map(|r| r.bytes);
    let init_sha256_hex = init_res.as_ref().map(|r| r.sha256_hex.clone());
    let init_file = init_res.map(|r| r.path);
    let role = if init_file.is_some() {
        SegmentRole::WithInit
    } else {
        SegmentRole::Standalone
    };
    let total = spec.manifest.segments.len();
    let mut completed_paths = vec![None; total];
    let mut total_bytes = 0u64;

    let pending: VecDeque<PendingSegment> = if let Some(ref ckpt) = spec.checkpoint {
        let meta = StreamCheckpointMeta {
            mode: ctx.mode_label.to_string(),
            headers: spec.raw_headers.clone(),
            init_url: spec
                .manifest
                .init_segment
                .as_ref()
                .map(|i| i.url.as_str().to_string()),
            init_byte_range: spec
                .manifest
                .init_segment
                .as_ref()
                .and_then(|i| i.byte_range.map(|b| (b.offset, b.length))),
            init_file_name: spec
                .manifest
                .init_segment
                .as_ref()
                .map(|_| "init.mp4".to_string()),
            init_actual_bytes,
            init_sha256_hex,
            direct_output_file: None,
            direct_total_bytes: None,
            direct_file_sha256_hex: None,
            source_is_aac: stored_meta.as_ref().is_some_and(|m| m.source_is_aac),
            has_discontinuity: spec.manifest.has_discontinuity,
            is_vod_ended: spec.manifest.is_vod_ended,
            target_duration_secs: spec.manifest.target_duration_secs,
            media_sequence: spec.manifest.media_sequence,
        };
        let sync = init_or_load_segment_checkpoints(SegmentCheckpointSyncInput {
            handle: ckpt,
            kind: spec.kind,
            base_url: &spec.base_url,
            request_origin: &spec.request_origin,
            temp_dir: &spec.output_dir,
            meta: &meta,
            segments: &spec.manifest.segments,
            role,
            pre_verified_seqs: &spec.pre_verified_seqs,
        })?;
        for (idx, path, _bytes) in sync.done_paths {
            completed_paths[idx] = Some(path);
        }
        total_bytes = sync.done_bytes;
        sync.pending_indices
            .into_iter()
            .map(|idx| PendingSegment {
                seq_index: spec.manifest.segments[idx].seq_index,
                attempt: 0,
                segment_idx: idx,
            })
            .collect()
    } else {
        spec.manifest
            .segments
            .iter()
            .enumerate()
            .map(|(idx, seg)| PendingSegment {
                seq_index: seg.seq_index,
                attempt: 0,
                segment_idx: idx,
            })
            .collect()
    };

    let mut st = StreamLoopState {
        kind: spec.kind,
        output_dir: spec.output_dir,
        scoped_headers: spec.scoped_headers,
        checkpoint: spec.checkpoint,
        segments: spec.manifest.segments,
        role,
        pending,
        delayed: BinaryHeap::new(),
        in_flight: JoinSet::new(),
        completed_paths,
        total_bytes,
        http2_responses: 0,
        rate_limit_hits: 0,
        transport_retries: 0,
        last_completion: Instant::now(),
        max_gap: Duration::ZERO,
    };

    let max_spawn = ctx.regulator.max_concurrency(st.kind);
    let mut stop_sub = ctx.stop_rx.clone();

    while !st.pending.is_empty() || !st.delayed.is_empty() || !st.in_flight.is_empty() {
        check_stop(&stop_sub)?;
        drain_ready_delayed(&mut st.pending, &mut st.delayed);
        spawn_pending_batch(&ctx, &mut st, max_spawn);

        if st.in_flight.is_empty() {
            if let Some(Reverse((next_ready, _, _))) = st.delayed.peek() {
                let target = tokio::time::Instant::from_std(*next_ready);
                tokio::select! {
                    _ = sleep_until(target) => {}
                    err = wait_for_stop(&mut stop_sub) => return Err(err),
                }
            }
            continue;
        }

        tokio::select! {
            err = wait_for_stop(&mut stop_sub) => return Err(err),
            Some(joined) = st.in_flight.join_next() => {
                let (item, out_path, outcome) =
                    joined.map_err(|e| EngineError::StreamAborted(e.to_string()))?;
                handle_segment_outcome(&ctx, &mut st, item, out_path, outcome).await?;
            }
        }
    }

    let files = collect_completed_paths(st.completed_paths)?;
    log_stream_summary(
        st.kind,
        ctx.mode_label,
        st.total_bytes,
        stream_started.elapsed(),
        st.rate_limit_hits,
    );
    Ok(StreamResult {
        kind: st.kind,
        init_file,
        files,
        total_bytes: st.total_bytes,
        http2_responses: st.http2_responses,
        rate_limit_hits: st.rate_limit_hits,
        transport_retries: st.transport_retries,
        max_inter_completion_gap: st.max_gap,
        has_discontinuity,
        duration_secs,
        min_segment_duration_secs,
    })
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
        let role = st.role;
        let scoped = st.scoped_headers.clone();
        st.in_flight.spawn(async move {
            let outcome = fetch_with_slot(&c, kind, &seg, role, scoped.as_ref(), &out_path).await;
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
        SegmentOutcome::Completed {
            bytes,
            sha256_hex,
            http2,
        } => {
            ctx.regulator.on_success(host, st.kind).await;
            let now = Instant::now();
            st.max_gap = st.max_gap.max(now.duration_since(st.last_completion));
            st.last_completion = now;
            st.total_bytes = st.total_bytes.saturating_add(bytes);
            if http2 {
                st.http2_responses = st.http2_responses.saturating_add(1);
            }
            if let Some(ref ckpt) = st.checkpoint {
                ckpt.store.mark_segment_done_with_digest(
                    &ckpt.stream_id,
                    item.seq_index,
                    bytes,
                    Some(&sha256_hex),
                )?;
            }
            st.completed_paths[item.segment_idx] = Some(out_path);
            update_shared_progress(ctx, st.kind, bytes, None).await;
        }
        SegmentOutcome::RateLimited {
            status,
            retry_after,
        } => {
            st.rate_limit_hits = st.rate_limit_hits.saturating_add(1);
            let delay = ctx
                .regulator
                .on_rate_limit(host, st.kind, retry_after, item.attempt)
                .await;
            item.attempt = item.attempt.saturating_add(1);
            let exhausted = item.attempt > MAX_SEGMENT_RETRIES;
            if st.rate_limit_hits == 1 || st.rate_limit_hits.is_multiple_of(5) || exhausted {
                log_rate_limit_event(
                    &ctx.regulator,
                    host,
                    st.kind,
                    item.seq_index,
                    status,
                    item.attempt,
                    delay,
                    exhausted,
                )
                .await;
            }
            if exhausted {
                if let Some(ref ckpt) = st.checkpoint {
                    let _ = ckpt.store.mark_segment_failed(
                        &ckpt.stream_id,
                        item.seq_index,
                        item.attempt,
                    );
                }
                return Err(EngineError::RateLimitExhausted {
                    url: st.segments[item.segment_idx].url.to_string(),
                });
            }
            update_shared_progress(ctx, st.kind, 0, Some(delay)).await;
            st.delayed
                .push(Reverse((Instant::now() + delay, item.seq_index, item)));
        }
        SegmentOutcome::TransientError { message, cause } => {
            if cause == RetryCause::Transport {
                ctx.regulator.on_transport_error(host, st.kind).await;
            }
            st.transport_retries = st.transport_retries.saturating_add(1);
            let exhausted =
                item.attempt >= MAX_SEGMENT_RETRIES || cause.integrity_exhausted(item.attempt);
            item.attempt = item.attempt.saturating_add(1);
            if exhausted {
                if let Some(ref ckpt) = st.checkpoint {
                    let _ = ckpt.store.mark_segment_failed(
                        &ckpt.stream_id,
                        item.seq_index,
                        item.attempt,
                    );
                }
                if cause == RetryCause::Integrity {
                    return Err(EngineError::IncompleteMedia);
                }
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

#[allow(clippy::too_many_arguments)]
async fn log_rate_limit_event(
    regulator: &HostRegulator,
    host: &str,
    kind: StreamKind,
    seq_index: u64,
    status: u16,
    attempt: u32,
    delay: Duration,
    exhausted: bool,
) {
    let stats = regulator.stats_for(host).await;
    let concurrency = match kind {
        StreamKind::Video => stats.video_concurrency,
        StreamKind::Audio | StreamKind::Subtitle => stats.audio_concurrency,
    };
    tracing::warn!(
        host = %host,
        stream_kind = %kind.as_str(),
        seq_index,
        status,
        attempt,
        delay_ms = delay.as_millis() as u64,
        host_rps = format_args!("{:.2}", stats.host_rps),
        concurrency,
        exhausted,
        "segment rate limited"
    );
}
