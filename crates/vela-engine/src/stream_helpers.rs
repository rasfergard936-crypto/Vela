use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use vela_core::manifest::MediaSegment;
use vela_core::segment_probe::SegmentRole;
use vela_core::url::ScopedHeaders;
use vela_core::StreamKind;

use crate::checkpoint::{sha256_hex_file, verify_stored_init_file};
use crate::direct_io::cancellable_sleep;
use crate::error::EngineError;
use crate::rate_control::check_stop;
use crate::segment_worker::{fetch_for_role, RetryCause, SegmentOutcome, SegmentRequest};
use crate::segmented::StreamSpec;
use crate::stream_runner::StreamRunnerCtx;

const MAX_INIT_RETRIES: u32 = 8;

#[derive(Debug, Clone, Eq, PartialEq)]
pub(crate) struct PendingSegment {
    pub seq_index: u64,
    pub attempt: u32,
    pub segment_idx: usize,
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

pub(crate) fn drain_ready_delayed(
    pending: &mut VecDeque<PendingSegment>,
    delayed: &mut BinaryHeap<Reverse<(Instant, u64, PendingSegment)>>,
) {
    let now = Instant::now();
    while let Some(Reverse((ready_at, _, _))) = delayed.peek() {
        if *ready_at <= now {
            if let Some(Reverse((_, _, item))) = delayed.pop() {
                pending.push_back(item);
            }
        } else {
            break;
        }
    }
}

pub(crate) fn collect_completed_paths(
    paths: Vec<Option<PathBuf>>,
) -> Result<Vec<PathBuf>, EngineError> {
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

pub(crate) struct InitFileResult {
    pub path: PathBuf,
    pub bytes: u64,
    pub sha256_hex: String,
}

pub(crate) async fn fetch_init_segment_if_present(
    ctx: &StreamRunnerCtx,
    spec: &StreamSpec,
    expected_bytes: Option<u64>,
    expected_sha256: Option<&str>,
) -> Result<Option<InitFileResult>, EngineError> {
    let Some(init) = &spec.manifest.init_segment else {
        return Ok(None);
    };
    let path = spec.output_dir.join("init.mp4");
    if verify_stored_init_file(&path, expected_bytes, expected_sha256) {
        let bytes = expected_bytes
            .or_else(|| std::fs::metadata(&path).ok().map(|m| m.len()))
            .unwrap_or(0);
        let sha256_hex = match expected_sha256.filter(|s| !s.is_empty()) {
            Some(hex) => hex.to_string(),
            None => sha256_hex_file(&path)?,
        };
        return Ok(Some(InitFileResult {
            path,
            bytes,
            sha256_hex,
        }));
    }
    if path.exists() {
        let _ = tokio::fs::remove_file(&path).await;
    }

    for attempt in 0..MAX_INIT_RETRIES {
        check_stop(&ctx.stop_rx)?;
        let _guard = ctx
            .regulator
            .acquire_slot_cancellable(init.url.host(), spec.kind, &ctx.stop_rx)
            .await?;
        match fetch_for_role(
            SegmentRequest {
                client: &ctx.client,
                url: &init.url,
                byte_range: init.byte_range,
                key: None,
                key_cache: &ctx.key_cache,
                scoped_headers: spec.scoped_headers.as_ref(),
                bandwidth_limiter: ctx.bandwidth_limiter.as_deref(),
                stop_rx: &ctx.stop_rx,
                output_path: &path,
                max_retry_after_secs: ctx.max_retry_after_secs,
                allow_private_network: ctx.allow_private_network,
            },
            SegmentRole::Initialization,
        )
        .await
        {
            SegmentOutcome::Completed {
                bytes, sha256_hex, ..
            } => {
                ctx.regulator.on_success(init.url.host(), spec.kind).await;
                return Ok(Some(InitFileResult {
                    path,
                    bytes,
                    sha256_hex,
                }));
            }
            SegmentOutcome::RateLimited {
                status,
                retry_after,
            } => {
                let host = init.url.host();
                let delay = ctx
                    .regulator
                    .on_rate_limit(host, spec.kind, retry_after, attempt)
                    .await;
                let attempt_num = attempt + 1;
                if attempt == 0 || attempt_num.is_multiple_of(5) {
                    let stats = ctx.regulator.stats_for(host).await;
                    let concurrency = match spec.kind {
                        StreamKind::Video => stats.video_concurrency,
                        StreamKind::Audio | StreamKind::Subtitle => stats.audio_concurrency,
                    };
                    tracing::warn!(
                        host = %host,
                        stream_kind = %spec.kind.as_str(),
                        seq_index = "init",
                        status,
                        attempt = attempt_num,
                        delay_ms = delay.as_millis() as u64,
                        host_rps = format_args!("{:.2}", stats.host_rps),
                        concurrency,
                        "init segment rate limited"
                    );
                }
                cancellable_sleep(delay, &ctx.stop_rx).await?;
            }
            SegmentOutcome::TransientError { cause, .. } => {
                if cause.integrity_exhausted(attempt) {
                    return Err(EngineError::IncompleteMedia);
                }
                if cause == RetryCause::Transport {
                    ctx.regulator
                        .on_transport_error(init.url.host(), spec.kind)
                        .await;
                }
                let delay = Duration::from_millis((250 * u64::from(attempt + 1)).min(4_000));
                cancellable_sleep(delay, &ctx.stop_rx).await?;
            }
            SegmentOutcome::FatalError(e) => return Err(e),
        }
    }

    Err(EngineError::StreamAborted(
        "failed to fetch init segment after retries".to_string(),
    ))
}

pub(crate) async fn fetch_with_slot(
    ctx: &StreamRunnerCtx,
    kind: StreamKind,
    seg: &MediaSegment,
    role: SegmentRole,
    scoped_headers: Option<&ScopedHeaders>,
    out_path: &Path,
) -> SegmentOutcome {
    let _guard = match ctx
        .regulator
        .acquire_slot_cancellable(seg.url.host(), kind, &ctx.stop_rx)
        .await
    {
        Ok(g) => g,
        Err(err) => return SegmentOutcome::FatalError(err),
    };

    fetch_for_role(
        SegmentRequest {
            client: &ctx.client,
            url: &seg.url,
            byte_range: seg.byte_range,
            key: seg.key.as_ref(),
            key_cache: &ctx.key_cache,
            scoped_headers,
            bandwidth_limiter: ctx.bandwidth_limiter.as_deref(),
            stop_rx: &ctx.stop_rx,
            output_path: out_path,
            max_retry_after_secs: ctx.max_retry_after_secs,
            allow_private_network: ctx.allow_private_network,
        },
        role,
    )
    .await
}
