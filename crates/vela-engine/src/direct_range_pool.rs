use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::sleep_until;
use vela_core::url::{SafeHttpUrl, ScopedHeaders};
use vela_core::StreamKind;

use crate::checkpoint::{init_or_load_range_checkpoints, sha256_hex_bytes, StreamCheckpointMeta};
use crate::direct_io::assemble_chunks;
use crate::direct_range::{DirectProgressSink, DirectStreamOutcome, RangeRunCtx};
use crate::error::EngineError;
use crate::http_client::{get_with_scoped_redirects_with_policy, parse_retry_after};
use crate::rate_control::{check_stop, wait_for_stop, BandwidthLimiter, StopSignal};
use crate::regulator::HostRegulator;
use crate::segment_worker::write_atomic;

const MAX_CHUNK_RETRIES: u32 = 12;
const EMIT_CHUNK_THRESHOLD: u64 = 32 * 1024;

#[derive(Debug, Clone, Eq, PartialEq)]
struct PendingChunk {
    pos: usize,
    seq_index: u64,
    offset: u64,
    length: u64,
    attempt: u32,
}

impl Ord for PendingChunk {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.seq_index.cmp(&other.seq_index)
    }
}

impl PartialOrd for PendingChunk {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_range_chunks<P: DirectProgressSink>(
    ctx: &RangeRunCtx<P>,
    kind: StreamKind,
    url: &SafeHttpUrl,
    scoped_headers: Option<&ScopedHeaders>,
    output_path: &Path,
    chunk_dir: &Path,
    chunks: Vec<(u64, u64, u64)>,
    total_size: u64,
    initial_rl_hits: u64,
) -> Result<DirectStreamOutcome, EngineError> {
    let total_chunks = chunks.len();
    let mut completed_paths: Vec<Option<PathBuf>> = vec![None; total_chunks];
    let mut pending = VecDeque::new();

    if let Some(ref ckpt) = ctx.checkpoint {
        let meta = StreamCheckpointMeta {
            mode: "direct_range".to_string(),
            headers: ctx.raw_headers.clone(),
            init_url: None,
            init_byte_range: None,
            init_file_name: None,
            init_actual_bytes: None,
            init_sha256_hex: None,
            direct_output_file: output_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned()),
            direct_total_bytes: Some(total_size),
            direct_file_sha256_hex: None,
            source_is_aac: false,
            has_discontinuity: false,
            is_vod_ended: true,
            target_duration_secs: 4,
            media_sequence: 0,
        };
        let origin = url.origin();
        let sync =
            init_or_load_range_checkpoints(ckpt, kind, url, &origin, chunk_dir, &meta, &chunks)?;
        if sync.done_bytes > 0 {
            ctx.progress
                .seed_precompleted(kind, sync.done_bytes, total_size)
                .await;
        }
        for (idx, path, _bytes) in sync.done_paths {
            completed_paths[idx] = Some(path);
        }
        for idx in sync.pending_indices {
            let (seq_index, offset, length) = chunks[idx];
            pending.push_back(PendingChunk {
                pos: idx,
                seq_index,
                offset,
                length,
                attempt: 0,
            });
        }
    } else {
        for (idx, &(seq_index, offset, length)) in chunks.iter().enumerate() {
            let path = chunk_dir.join(format!("chunk_{seq_index:06}.bin"));
            if tokio::fs::metadata(&path)
                .await
                .is_ok_and(|m| m.is_file() && m.len() == length)
            {
                completed_paths[idx] = Some(path);
            } else {
                pending.push_back(PendingChunk {
                    pos: idx,
                    seq_index,
                    offset,
                    length,
                    attempt: 0,
                });
            }
        }
    }

    let mut delayed: BinaryHeap<Reverse<(Instant, u64, PendingChunk)>> = BinaryHeap::new();
    let mut in_flight: JoinSet<(PendingChunk, PathBuf, ChunkOutcome)> = JoinSet::new();
    let max_spawn = ctx.regulator.max_concurrency(kind);
    let mut rl_hits = initial_rl_hits;
    let mut stop_sub = ctx.stop_rx.clone();

    while !pending.is_empty() || !delayed.is_empty() || !in_flight.is_empty() {
        check_stop(&stop_sub)?;
        let now = Instant::now();
        while let Some(Reverse((ready, _, _))) = delayed.peek() {
            if *ready <= now {
                if let Some(Reverse((_, _, item))) = delayed.pop() {
                    pending.push_back(item);
                }
            } else {
                break;
            }
        }

        while in_flight.len() < max_spawn {
            let Some(item) = pending.pop_front() else {
                break;
            };
            let out_path = chunk_dir.join(format!("chunk_{:06}.bin", item.seq_index));
            let c_client = ctx.client.clone();
            let c_reg = Arc::clone(&ctx.regulator);
            let c_bw = ctx.bandwidth_limiter.clone();
            let c_stop = ctx.stop_rx.clone();
            let c_url = url.clone();
            let c_scoped = scoped_headers.cloned();
            let c_prog = Arc::clone(&ctx.progress);
            let c_allow_priv = ctx.allow_private_network;
            in_flight.spawn(async move {
                let outcome = fetch_range_chunk(
                    &c_client,
                    &c_reg,
                    c_bw.as_deref(),
                    &c_stop,
                    kind,
                    &c_url,
                    c_scoped.as_ref(),
                    item.offset,
                    item.length,
                    total_size,
                    &out_path,
                    c_prog.as_ref(),
                    c_allow_priv,
                )
                .await;
                (item, out_path, outcome)
            });
        }

        if in_flight.is_empty() {
            if let Some(Reverse((next_ready, _, _))) = delayed.peek() {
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
            Some(joined) = in_flight.join_next() => {
                let (mut item, out_path, outcome) =
                    joined.map_err(|e| EngineError::StreamAborted(e.to_string()))?;
                match outcome {
                    ChunkOutcome::Completed { bytes, sha256_hex } => {
                        ctx.regulator.on_success(url.host(), kind).await;
                        if let Some(ref ckpt) = ctx.checkpoint {
                            ckpt.store.mark_segment_done_with_digest(
                                &ckpt.stream_id,
                                item.seq_index,
                                bytes,
                                Some(&sha256_hex),
                            )?;
                        }
                        if let Some(slot) = completed_paths.get_mut(item.pos) {
                            *slot = Some(out_path);
                        }
                    }
                    ChunkOutcome::RateLimited(ra) => {
                        rl_hits = rl_hits.saturating_add(1);
                        let delay = ctx.regulator.on_rate_limit(url.host(), kind, ra, item.attempt).await;
                        ctx.progress.on_rate_limit(delay).await;
                        item.attempt = item.attempt.saturating_add(1);
                        if item.attempt > MAX_CHUNK_RETRIES {
                            return Err(EngineError::RateLimitExhausted { url: url.to_string() });
                        }
                        delayed.push(Reverse((Instant::now() + delay, item.seq_index, item)));
                    }
                    ChunkOutcome::Transient(msg, is_transport) => {
                        if is_transport {
                            ctx.regulator.on_transport_error(url.host(), kind).await;
                        }
                        item.attempt = item.attempt.saturating_add(1);
                        if item.attempt > MAX_CHUNK_RETRIES {
                            return Err(EngineError::StreamAborted(format!(
                                "range chunk {} failed: {msg}", item.seq_index
                            )));
                        }
                        let delay = Duration::from_millis((250 * u64::from(item.attempt)).min(4_000));
                        delayed.push(Reverse((Instant::now() + delay, item.seq_index, item)));
                    }
                    ChunkOutcome::Fatal(err) => return Err(err),
                }
            }
        }
    }

    let ordered_files: Vec<PathBuf> = completed_paths
        .into_iter()
        .enumerate()
        .map(|(i, p)| {
            p.ok_or_else(|| EngineError::StreamAborted(format!("missing range chunk {i}")))
        })
        .collect::<Result<Vec<_>, _>>()?;

    let assembled_bytes = assemble_chunks(&ordered_files, output_path).await?;
    if assembled_bytes != total_size {
        return Err(EngineError::ContentLengthMismatch {
            url: url.to_string(),
            expected: total_size,
            actual: assembled_bytes,
        });
    }
    let _ = tokio::fs::remove_dir_all(chunk_dir).await;
    ctx.progress.on_finished(kind, assembled_bytes).await;
    Ok(DirectStreamOutcome {
        bytes: assembled_bytes,
        range_chunks: total_chunks,
        rate_limit_hits: rl_hits,
    })
}

enum ChunkOutcome {
    Completed { bytes: u64, sha256_hex: String },
    RateLimited(Option<Duration>),
    Transient(String, bool),
    Fatal(EngineError),
}

#[allow(clippy::too_many_arguments)]
async fn fetch_range_chunk<P: DirectProgressSink>(
    client: &reqwest::Client,
    regulator: &HostRegulator,
    limiter: Option<&BandwidthLimiter>,
    stop_rx: &watch::Receiver<StopSignal>,
    kind: StreamKind,
    url: &SafeHttpUrl,
    scoped: Option<&ScopedHeaders>,
    offset: u64,
    expected_len: u64,
    total_size: u64,
    out_path: &Path,
    progress: &P,
    allow_private_network: bool,
) -> ChunkOutcome {
    let _slot = match regulator
        .acquire_slot_cancellable(url.host(), kind, stop_rx)
        .await
    {
        Ok(g) => g,
        Err(e) => return ChunkOutcome::Fatal(e),
    };
    let (resp, _) = match get_with_scoped_redirects_with_policy(
        client,
        url,
        scoped,
        Some((offset, expected_len)),
        allow_private_network,
    )
    .await
    {
        Ok(r) => r,
        Err(EngineError::Http(e)) => return ChunkOutcome::Transient(e.to_string(), true),
        Err(e) => return ChunkOutcome::Fatal(e),
    };

    let status = resp.status();
    if status.as_u16() == 429 || status.as_u16() == 503 {
        return ChunkOutcome::RateLimited(parse_retry_after(resp.headers(), 30));
    }
    if status.is_server_error() {
        return ChunkOutcome::Transient(format!("HTTP {}", status.as_u16()), false);
    }
    if !status.is_success() {
        return ChunkOutcome::Fatal(EngineError::HttpStatus {
            status: status.as_u16(),
            url: url.to_string(),
        });
    }
    if status != reqwest::StatusCode::PARTIAL_CONTENT {
        return ChunkOutcome::Fatal(EngineError::StreamAborted(format!(
            "expected HTTP 206 Partial Content for range chunk, got {} ({url})",
            status.as_u16()
        )));
    }

    if !crate::direct_range::matches_requested_range(&resp, offset, expected_len, Some(total_size))
    {
        return ChunkOutcome::Fatal(EngineError::IncompleteMedia);
    }
    let mut resp = resp;
    let mut buf = Vec::with_capacity(expected_len.min(8 * 1024 * 1024) as usize);
    let mut pending_emit = 0u64;
    loop {
        if let Err(e) = check_stop(stop_rx) {
            return ChunkOutcome::Fatal(e);
        }
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                let len = chunk.len() as u64;
                let next_len = (buf.len() as u64).saturating_add(len);
                if next_len > expected_len {
                    return ChunkOutcome::Fatal(EngineError::ContentLengthMismatch {
                        url: url.to_string(),
                        expected: expected_len,
                        actual: next_len,
                    });
                }
                if let Some(lim) = limiter {
                    if let Err(e) = lim.consume(len, stop_rx).await {
                        return ChunkOutcome::Fatal(e);
                    }
                }
                buf.extend_from_slice(&chunk);
                pending_emit = pending_emit.saturating_add(len);
                if pending_emit >= EMIT_CHUNK_THRESHOLD {
                    progress
                        .on_bytes_delta(kind, pending_emit, Some(total_size))
                        .await;
                    pending_emit = 0;
                }
            }
            Ok(None) => break,
            Err(e) => return ChunkOutcome::Transient(format!("chunk read: {e}"), true),
        }
    }
    if pending_emit > 0 {
        progress
            .on_bytes_delta(kind, pending_emit, Some(total_size))
            .await;
    }
    if buf.len() as u64 != expected_len {
        return ChunkOutcome::Transient(
            format!(
                "chunk length mismatch: expected {expected_len}, got {}",
                buf.len()
            ),
            true,
        );
    }
    if vela_core::segment_probe::looks_like_text_error_body(&buf) {
        return ChunkOutcome::Fatal(EngineError::IncompleteMedia);
    }
    let sha256_hex = sha256_hex_bytes(&buf);
    if let Err(e) = write_atomic(out_path, &buf).await {
        return ChunkOutcome::Fatal(EngineError::Io(e));
    }
    ChunkOutcome::Completed {
        bytes: expected_len,
        sha256_hex,
    }
}
