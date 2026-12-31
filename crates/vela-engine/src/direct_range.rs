use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::header::CONTENT_RANGE;
use reqwest::{Client, StatusCode};
use tokio::sync::watch;
use vela_core::url::{SafeHttpUrl, ScopedHeaders};
use vela_core::StreamKind;

use crate::checkpoint::{
    init_or_load_range_checkpoints, log_stream_summary, verify_stored_direct_file,
    CheckpointHandle, StreamCheckpointMeta,
};
pub use crate::direct_io::{build_remaining_chunks, ChunkPlan};
use crate::direct_io::{
    cancellable_sleep, download_single_unranged, load_existing_range_plan, rename_with_av_retry,
    stream_response_to_path,
};
use crate::direct_range_pool::run_range_chunks;
use crate::error::EngineError;
use crate::http_client::{get_with_scoped_redirects_with_policy, parse_retry_after};
use crate::rate_control::{check_stop, BandwidthLimiter, StopSignal};
use crate::regulator::HostRegulator;

const MAX_CHUNK_RETRIES: u32 = 12;

#[derive(Debug, Clone, Copy)]
pub struct DirectRangeConfig {
    pub video_chunk_bytes: u64,
    pub audio_chunk_bytes: u64,
    pub min_range_bytes: u64,
}

impl Default for DirectRangeConfig {
    fn default() -> Self {
        Self {
            video_chunk_bytes: 8 * 1024 * 1024,
            audio_chunk_bytes: 2 * 1024 * 1024,
            min_range_bytes: 256 * 1024,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct DirectStreamOutcome {
    pub bytes: u64,
    pub range_chunks: usize,
    pub rate_limit_hits: u64,
}

pub fn parse_content_range(header: &str) -> Option<(u64, u64, Option<u64>)> {
    let body = header.trim().strip_prefix("bytes")?.trim();
    let (range_part, total_part) = body.split_once('/')?;
    let (start_s, end_s) = range_part.trim().split_once('-')?;
    let start = start_s.trim().parse::<u64>().ok()?;
    let end = end_s.trim().parse::<u64>().ok()?;
    if end < start {
        return None;
    }
    let total = if total_part.trim() == "*" {
        None
    } else {
        Some(total_part.trim().parse::<u64>().ok()?)
    };
    if end == u64::MAX || total.is_some_and(|size| end >= size) {
        return None;
    }
    Some((start, end, total))
}

pub(crate) fn matches_requested_range(
    resp: &reqwest::Response,
    offset: u64,
    length: u64,
    total: Option<u64>,
) -> bool {
    let Some((start, end, size)) = resp
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|raw| raw.to_str().ok())
        .and_then(parse_content_range)
    else {
        return false;
    };
    start == offset
        && end - start + 1 == length
        && resp.content_length().is_none_or(|v| v == length)
        && size
            .zip(total)
            .is_none_or(|(actual, expected)| actual == expected)
}

pub fn choose_chunk_size(
    kind: StreamKind,
    expected_total: Option<u64>,
    cfg: &DirectRangeConfig,
) -> u64 {
    let max_chunk = match kind {
        StreamKind::Video => cfg.video_chunk_bytes.max(16 * 1024),
        StreamKind::Audio | StreamKind::Subtitle => cfg.audio_chunk_bytes.max(16 * 1024),
    };
    let min_chunk = cfg.min_range_bytes.min(max_chunk).max(1);
    match expected_total {
        Some(total) if total >= min_chunk.saturating_mul(2) => {
            total.div_ceil(4).clamp(min_chunk, max_chunk)
        }
        _ => max_chunk,
    }
}

pub(crate) trait DirectProgressSink: Send + Sync + 'static {
    fn seed_precompleted(
        &self,
        kind: StreamKind,
        done_bytes: u64,
        total: u64,
    ) -> impl std::future::Future<Output = ()> + Send;
    fn on_bytes_delta(
        &self,
        kind: StreamKind,
        delta: u64,
        expected_total: Option<u64>,
    ) -> impl std::future::Future<Output = ()> + Send;
    fn on_rate_limit(&self, delay: Duration) -> impl std::future::Future<Output = ()> + Send;
    fn on_finished(
        &self,
        kind: StreamKind,
        total: u64,
    ) -> impl std::future::Future<Output = ()> + Send;
}

pub(crate) struct RangeRunCtx<P: DirectProgressSink> {
    pub client: Client,
    pub regulator: Arc<HostRegulator>,
    pub bandwidth_limiter: Option<Arc<BandwidthLimiter>>,
    pub range_config: DirectRangeConfig,
    pub stop_rx: watch::Receiver<StopSignal>,
    pub checkpoint: Option<CheckpointHandle>,
    pub raw_headers: Vec<(String, String)>,
    pub progress: Arc<P>,
    pub allow_private_network: bool,
}

pub(crate) async fn execute_direct_stream<P: DirectProgressSink>(
    ctx: &RangeRunCtx<P>,
    kind: StreamKind,
    url: &SafeHttpUrl,
    scoped_headers: Option<&ScopedHeaders>,
    output_path: &Path,
    chunk_dir: &Path,
    expected_bytes: Option<u64>,
) -> Result<DirectStreamOutcome, EngineError> {
    let started = Instant::now();
    check_stop(&ctx.stop_rx)?;

    let stored_direct_sha = ctx
        .checkpoint
        .as_ref()
        .and_then(|ckpt| ckpt.store.get_stream(&ckpt.stream_id).ok().flatten())
        .and_then(|rec| serde_json::from_str::<StreamCheckpointMeta>(&rec.headers_json).ok())
        .and_then(|meta| meta.direct_file_sha256_hex);

    if let Some(exp) = expected_bytes.filter(|&e| e > 0) {
        let has_chunk_plan = ctx
            .checkpoint
            .as_ref()
            .and_then(|ckpt| load_existing_range_plan(ckpt).ok().flatten())
            .is_some();
        if !has_chunk_plan
            && verify_stored_direct_file(output_path, exp, stored_direct_sha.as_deref())
        {
            ctx.progress.on_finished(kind, exp).await;
            return Ok(DirectStreamOutcome {
                bytes: exp,
                range_chunks: 0,
                rate_limit_hits: 0,
            });
        }
    }

    if let Some(ref ckpt) = ctx.checkpoint {
        if let Some(resumed_chunks) = load_existing_range_plan(ckpt)? {
            let total_size: u64 = resumed_chunks.iter().map(|c| c.2).sum();
            let outcome = run_range_chunks(
                ctx,
                kind,
                url,
                scoped_headers,
                output_path,
                chunk_dir,
                resumed_chunks,
                total_size,
                0,
            )
            .await?;
            log_stream_summary(
                kind,
                "direct_range",
                outcome.bytes,
                started.elapsed(),
                outcome.rate_limit_hits,
            );
            return Ok(outcome);
        }
    }

    let chunk_size = choose_chunk_size(kind, expected_bytes, &ctx.range_config);
    let mut rl_hits = 0u64;

    for attempt in 0..MAX_CHUNK_RETRIES {
        check_stop(&ctx.stop_rx)?;
        let slot = ctx
            .regulator
            .acquire_slot_cancellable(url.host(), kind, &ctx.stop_rx)
            .await?;
        let (resp, _) = get_with_scoped_redirects_with_policy(
            &ctx.client,
            url,
            scoped_headers,
            Some((0, chunk_size)),
            ctx.allow_private_network,
        )
        .await?;

        let status = resp.status();
        if status.as_u16() == 429 || status.as_u16() == 503 {
            drop(slot);
            rl_hits = rl_hits.saturating_add(1);
            let ra = parse_retry_after(resp.headers(), 30);
            let delay = ctx
                .regulator
                .on_rate_limit(url.host(), kind, ra, attempt)
                .await;
            ctx.progress.on_rate_limit(delay).await;
            cancellable_sleep(delay, &ctx.stop_rx).await?;
            continue;
        }
        if status == StatusCode::RANGE_NOT_SATISFIABLE {
            drop(slot);
            let bytes = download_single_unranged(
                ctx,
                kind,
                url,
                scoped_headers,
                output_path,
                expected_bytes,
            )
            .await?;
            log_stream_summary(kind, "direct_single", bytes, started.elapsed(), rl_hits);
            return Ok(DirectStreamOutcome {
                bytes,
                range_chunks: 0,
                rate_limit_hits: rl_hits,
            });
        }
        if status == StatusCode::PARTIAL_CONTENT {
            if let Some(cr_raw) = resp
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
            {
                if let Some((0, end, total_opt)) = parse_content_range(cr_raw) {
                    if total_opt.is_none() {
                        drop(resp);
                        drop(slot);
                        let bytes = download_single_unranged(
                            ctx,
                            kind,
                            url,
                            scoped_headers,
                            output_path,
                            expected_bytes,
                        )
                        .await?;
                        log_stream_summary(
                            kind,
                            "direct_single",
                            bytes,
                            started.elapsed(),
                            rl_hits,
                        );
                        return Ok(DirectStreamOutcome {
                            bytes,
                            range_chunks: 0,
                            rate_limit_hits: rl_hits,
                        });
                    }
                    let chunk0_len = end + 1;
                    if chunk0_len > chunk_size
                        || resp.content_length().is_some_and(|n| n != chunk0_len)
                    {
                        return Err(EngineError::IncompleteMedia);
                    }
                    let total_size = total_opt.unwrap_or(chunk0_len);
                    let chunk0_path = chunk_dir.join("chunk_000000.bin");
                    let (written, chunk0_sha256) = stream_response_to_path(
                        resp,
                        &chunk0_path,
                        Some(chunk0_len),
                        total_size,
                        kind,
                        ctx,
                    )
                    .await?;
                    if written != chunk0_len {
                        let _ = tokio::fs::remove_file(&chunk0_path).await;
                        return Err(EngineError::ContentLengthMismatch {
                            url: url.to_string(),
                            expected: chunk0_len,
                            actual: written,
                        });
                    }
                    ctx.regulator.on_success(url.host(), kind).await;
                    drop(slot);

                    if chunk0_len >= total_size {
                        if let Some(parent) = output_path.parent() {
                            tokio::fs::create_dir_all(parent).await?;
                        }
                        rename_with_av_retry(&chunk0_path, output_path).await?;
                        let _ = tokio::fs::remove_dir_all(chunk_dir).await;
                        ctx.progress.on_finished(kind, chunk0_len).await;
                        log_stream_summary(
                            kind,
                            "direct_range",
                            chunk0_len,
                            started.elapsed(),
                            rl_hits,
                        );
                        return Ok(DirectStreamOutcome {
                            bytes: chunk0_len,
                            range_chunks: 1,
                            rate_limit_hits: rl_hits,
                        });
                    }

                    let chunks = build_remaining_chunks(chunk0_len, total_size, chunk_size);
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
                        let _ = init_or_load_range_checkpoints(
                            ckpt, kind, url, &origin, chunk_dir, &meta, &chunks,
                        )?;
                        ckpt.store.mark_segment_done_with_digest(
                            &ckpt.stream_id,
                            0,
                            chunk0_len,
                            Some(&chunk0_sha256),
                        )?;
                    }

                    let outcome = run_range_chunks(
                        ctx,
                        kind,
                        url,
                        scoped_headers,
                        output_path,
                        chunk_dir,
                        chunks,
                        total_size,
                        rl_hits,
                    )
                    .await?;
                    log_stream_summary(
                        kind,
                        "direct_range",
                        outcome.bytes,
                        started.elapsed(),
                        outcome.rate_limit_hits,
                    );
                    return Ok(outcome);
                }
            }
            return Err(EngineError::IncompleteMedia);
        }
        if status.is_success() {
            let total_est = resp.content_length().or(expected_bytes);
            let (bytes, _sha256) = stream_response_to_path(
                resp,
                output_path,
                total_est,
                total_est.unwrap_or(0),
                kind,
                ctx,
            )
            .await?;
            ctx.regulator.on_success(url.host(), kind).await;
            ctx.progress.on_finished(kind, bytes).await;
            log_stream_summary(kind, "direct_single", bytes, started.elapsed(), rl_hits);
            return Ok(DirectStreamOutcome {
                bytes,
                range_chunks: 0,
                rate_limit_hits: rl_hits,
            });
        }
        if status.is_server_error() {
            drop(slot);
            ctx.regulator.on_transport_error(url.host(), kind).await;
            cancellable_sleep(
                Duration::from_millis(300 * u64::from(attempt + 1)),
                &ctx.stop_rx,
            )
            .await?;
            continue;
        }
        return Err(EngineError::HttpStatus {
            status: status.as_u16(),
            url: url.to_string(),
        });
    }

    Err(EngineError::RateLimitExhausted {
        url: url.to_string(),
    })
}

#[cfg(test)]
mod response_tests {
    use super::matches_requested_range;

    #[test]
    fn equal_byte_counts_from_other_offsets_are_not_the_requested_range() -> Result<(), http::Error>
    {
        let response: reqwest::Response = http::Response::builder()
            .status(206)
            .header("Content-Range", "bytes 4-7/16")
            .body(vec![3u8; 4])?
            .into();
        assert!(matches_requested_range(&response, 4, 4, Some(16)));
        assert!(!matches_requested_range(&response, 0, 4, Some(16)));
        assert!(!matches_requested_range(&response, 4, 3, None));
        assert!(!matches_requested_range(&response, 4, 4, Some(18)));
        Ok(())
    }
}
