use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::Response;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::watch;
use vela_core::url::{SafeHttpUrl, ScopedHeaders};
use vela_core::StreamKind;

use crate::checkpoint::{encode_digest_hex, CheckpointHandle};
use crate::direct_range::{DirectProgressSink, RangeRunCtx};
use crate::error::EngineError;
use crate::http_client::get_with_scoped_redirects_with_policy;
use crate::rate_control::{check_stop, wait_for_stop, StopSignal};
use crate::segment_worker::part_path_for;

const EMIT_CHUNK_THRESHOLD: u64 = 32 * 1024;

pub(crate) async fn download_single_unranged<P: DirectProgressSink>(
    ctx: &RangeRunCtx<P>,
    kind: StreamKind,
    url: &SafeHttpUrl,
    scoped_headers: Option<&ScopedHeaders>,
    output_path: &Path,
    expected_bytes: Option<u64>,
) -> Result<u64, EngineError> {
    let _slot = ctx
        .regulator
        .acquire_slot_cancellable(url.host(), kind, &ctx.stop_rx)
        .await?;
    let (resp, _) = get_with_scoped_redirects_with_policy(
        &ctx.client,
        url,
        scoped_headers,
        None,
        ctx.allow_private_network,
    )
    .await?;
    if !resp.status().is_success() {
        return Err(EngineError::HttpStatus {
            status: resp.status().as_u16(),
            url: url.to_string(),
        });
    }
    if resp.status() == reqwest::StatusCode::PARTIAL_CONTENT {
        return Err(EngineError::IncompleteMedia);
    }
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
    Ok(bytes)
}

pub(crate) async fn stream_response_to_path<P: DirectProgressSink>(
    mut resp: Response,
    output_path: &Path,
    expected_len: Option<u64>,
    total_for_progress: u64,
    kind: StreamKind,
    ctx: &RangeRunCtx<P>,
) -> Result<(u64, String), EngineError> {
    if let Some(parent) = output_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let part = part_path_for(output_path);
    let mut file = tokio::fs::File::create(&part).await?;
    let mut hasher = Sha256::new();
    let mut downloaded = 0u64;
    let mut pending_emit = 0u64;
    let total_opt = (total_for_progress > 0)
        .then_some(total_for_progress)
        .or(expected_len);

    while let Some(chunk) = resp.chunk().await? {
        if let Err(err) = check_stop(&ctx.stop_rx) {
            drop(file);
            let _ = tokio::fs::remove_file(&part).await;
            return Err(err);
        }
        let len = chunk.len() as u64;
        if let Some(ref lim) = ctx.bandwidth_limiter {
            if let Err(err) = lim.consume(len, &ctx.stop_rx).await {
                drop(file);
                let _ = tokio::fs::remove_file(&part).await;
                return Err(err);
            }
        }
        file.write_all(&chunk).await?;
        hasher.update(&chunk);
        downloaded = downloaded.saturating_add(len);
        pending_emit = pending_emit.saturating_add(len);
        if pending_emit >= EMIT_CHUNK_THRESHOLD {
            ctx.progress
                .on_bytes_delta(kind, pending_emit, total_opt)
                .await;
            pending_emit = 0;
        }
    }
    if pending_emit > 0 {
        ctx.progress
            .on_bytes_delta(kind, pending_emit, total_opt)
            .await;
    }

    file.flush().await?;
    drop(file);
    if let Some(exp) = expected_len {
        if downloaded != exp {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(EngineError::ContentLengthMismatch {
                url: output_path.to_string_lossy().into_owned(),
                expected: exp,
                actual: downloaded,
            });
        }
    }
    rename_with_av_retry(&part, output_path).await?;
    let sha256_hex = encode_digest_hex(&hasher.finalize());
    Ok((downloaded, sha256_hex))
}

pub(crate) async fn assemble_chunks(
    files: &[PathBuf],
    output_path: &Path,
) -> Result<u64, EngineError> {
    if let Some(parent) = output_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let part = part_path_for(output_path);
    let mut out = tokio::fs::File::create(&part).await?;
    let mut total = 0u64;
    let mut buf = vec![0u8; 64 * 1024];
    for f in files {
        let mut src = tokio::fs::File::open(f).await?;
        loop {
            let n = src.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n]).await?;
            total = total.saturating_add(n as u64);
        }
    }
    out.flush().await?;
    drop(out);
    rename_with_av_retry(&part, output_path).await?;
    Ok(total)
}

pub(crate) async fn rename_with_av_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    for attempt in 0..6u32 {
        match tokio::fs::rename(from, to).await {
            Ok(()) => return Ok(()),
            Err(e) if attempt < 5 && crate::segment_worker::is_retryable_rename_err(&e) => {
                tokio::time::sleep(Duration::from_millis(15 * u64::from(attempt + 1))).await;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

pub type ChunkPlan = Vec<(u64, u64, u64)>;

pub(crate) fn load_existing_range_plan(
    ckpt: &CheckpointHandle,
) -> Result<Option<ChunkPlan>, EngineError> {
    let rows = ckpt.store.list_all_segments(&ckpt.stream_id)?;
    if rows.is_empty() {
        return Ok(None);
    }
    let mut chunks = Vec::with_capacity(rows.len());
    for row in rows {
        let Some(ref br) = row.byte_range else {
            return Ok(None);
        };
        let Some((off_s, len_s)) = br.split_once('-') else {
            return Ok(None);
        };
        let (Ok(off), Ok(len)) = (off_s.parse::<u64>(), len_s.parse::<u64>()) else {
            return Ok(None);
        };
        chunks.push((row.seq_index, off, len));
    }
    Ok(Some(chunks))
}

pub fn build_remaining_chunks(chunk0_len: u64, total_size: u64, chunk_size: u64) -> ChunkPlan {
    let mut chunks = vec![(0u64, 0u64, chunk0_len)];
    if chunk0_len >= total_size {
        return chunks;
    }
    let remaining = total_size - chunk0_len;
    let step = chunk_size.max(1);
    let count = remaining.div_ceil(step);
    let base = remaining / count;
    let extra = remaining % count;
    let mut offset = chunk0_len;
    for idx in 0..count {
        let len = base + u64::from(idx < extra);
        chunks.push((idx + 1, offset, len));
        offset = offset.saturating_add(len);
    }
    chunks
}

pub(crate) async fn cancellable_sleep(
    delay: Duration,
    stop_rx: &watch::Receiver<StopSignal>,
) -> Result<(), EngineError> {
    let mut sub = stop_rx.clone();
    tokio::select! {
        _ = tokio::time::sleep(delay) => check_stop(&sub),
        err = wait_for_stop(&mut sub) => Err(err),
    }
}
