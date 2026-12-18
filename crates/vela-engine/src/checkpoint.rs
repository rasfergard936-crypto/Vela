use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use vela_core::manifest::MediaSegment;
use vela_core::types::SegmentState;
use vela_core::url::{Origin, SafeHttpUrl};
use vela_core::StreamKind;
use vela_store::models::{JobStreamRecord, SegmentRecord};
use vela_store::Store;

use crate::error::EngineError;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamCheckpointMeta {
    pub mode: String,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    pub init_url: Option<String>,
    pub init_byte_range: Option<(u64, u64)>,
    pub init_file_name: Option<String>,
    pub direct_output_file: Option<String>,
    pub direct_total_bytes: Option<u64>,
    #[serde(default)]
    pub source_is_aac: bool,
    #[serde(default)]
    pub has_discontinuity: bool,
}

#[derive(Clone)]
pub struct CheckpointHandle {
    pub store: Arc<Store>,
    pub job_id: String,
    pub stream_id: String,
}

pub struct CheckpointSyncResult {
    pub done_paths: Vec<(usize, PathBuf, u64)>,
    pub pending_indices: Vec<usize>,
    pub done_bytes: u64,
}

pub fn init_or_load_segment_checkpoints(
    handle: &CheckpointHandle,
    kind: StreamKind,
    base_url: &SafeHttpUrl,
    request_origin: &Origin,
    temp_dir: &Path,
    meta: &StreamCheckpointMeta,
    segments: &[MediaSegment],
) -> Result<CheckpointSyncResult, EngineError> {
    let headers_json = serde_json::to_string(meta).unwrap_or_else(|_| "{}".to_string());
    handle.store.upsert_stream(&JobStreamRecord {
        id: handle.stream_id.clone(),
        job_id: handle.job_id.clone(),
        kind,
        base_url: base_url.clone(),
        request_origin: request_origin.clone(),
        headers_json,
        total_segments: segments.len() as u64,
        done_segments: 0,
        bytes_done: 0,
        temp_dir: temp_dir.to_string_lossy().into_owned(),
    })?;

    let batch: Vec<SegmentRecord> = segments
        .iter()
        .map(|seg| SegmentRecord {
            stream_id: handle.stream_id.clone(),
            seq_index: seg.seq_index,
            url: seg.url.as_str().to_string(),
            byte_range: seg
                .byte_range
                .map(|br| format!("{}-{}", br.offset, br.length)),
            key_uri: seg.key.as_ref().map(|k| k.uri.as_str().to_string()),
            iv_hex: seg.key.as_ref().map(|k| encode_hex(&k.iv)),
            expected_bytes: seg.byte_range.map(|br| br.length),
            actual_bytes: 0,
            file_name: format!("seg_{:06}.ts", seg.seq_index),
            state: SegmentState::Pending,
            retries: 0,
        })
        .collect();
    handle.store.insert_segments_batch_ignore(&batch)?;

    let existing = handle.store.list_all_segments(&handle.stream_id)?;
    let by_seq: HashMap<u64, SegmentRecord> =
        existing.into_iter().map(|r| (r.seq_index, r)).collect();

    let mut done_paths = Vec::new();
    let mut pending_indices = Vec::new();
    let mut done_bytes = 0u64;

    for (idx, seg) in segments.iter().enumerate() {
        if let Some(rec) = by_seq.get(&seg.seq_index) {
            if rec.state == SegmentState::Done && rec.actual_bytes > 0 {
                let disk_path = temp_dir.join(&rec.file_name);
                if let Ok(md) = std::fs::metadata(&disk_path) {
                    if md.is_file() && md.len() == rec.actual_bytes {
                        done_paths.push((idx, disk_path, rec.actual_bytes));
                        done_bytes = done_bytes.saturating_add(rec.actual_bytes);
                        continue;
                    }
                }
                let _ = handle
                    .store
                    .reset_segment_pending(&handle.stream_id, seg.seq_index);
            }
        }
        pending_indices.push(idx);
    }

    Ok(CheckpointSyncResult {
        done_paths,
        pending_indices,
        done_bytes,
    })
}

pub fn init_or_load_range_checkpoints(
    handle: &CheckpointHandle,
    kind: StreamKind,
    base_url: &SafeHttpUrl,
    request_origin: &Origin,
    temp_dir: &Path,
    meta: &StreamCheckpointMeta,
    chunks: &[(u64, u64, u64)],
) -> Result<CheckpointSyncResult, EngineError> {
    let headers_json = serde_json::to_string(meta).unwrap_or_else(|_| "{}".to_string());
    handle.store.upsert_stream(&JobStreamRecord {
        id: handle.stream_id.clone(),
        job_id: handle.job_id.clone(),
        kind,
        base_url: base_url.clone(),
        request_origin: request_origin.clone(),
        headers_json,
        total_segments: chunks.len() as u64,
        done_segments: 0,
        bytes_done: 0,
        temp_dir: temp_dir.to_string_lossy().into_owned(),
    })?;

    let batch: Vec<SegmentRecord> = chunks
        .iter()
        .map(|&(seq, offset, len)| SegmentRecord {
            stream_id: handle.stream_id.clone(),
            seq_index: seq,
            url: base_url.as_str().to_string(),
            byte_range: Some(format!("{offset}-{len}")),
            key_uri: None,
            iv_hex: None,
            expected_bytes: Some(len),
            actual_bytes: 0,
            file_name: format!("chunk_{seq:06}.bin"),
            state: SegmentState::Pending,
            retries: 0,
        })
        .collect();
    handle.store.insert_segments_batch_ignore(&batch)?;

    let existing = handle.store.list_all_segments(&handle.stream_id)?;
    let by_seq: HashMap<u64, SegmentRecord> =
        existing.into_iter().map(|r| (r.seq_index, r)).collect();

    let mut done_paths = Vec::new();
    let mut pending_indices = Vec::new();
    let mut done_bytes = 0u64;

    for (idx, &(seq, _off, expected_len)) in chunks.iter().enumerate() {
        if let Some(rec) = by_seq.get(&seq) {
            if rec.state == SegmentState::Done && rec.actual_bytes == expected_len {
                let disk_path = temp_dir.join(&rec.file_name);
                if let Ok(md) = std::fs::metadata(&disk_path) {
                    if md.is_file() && md.len() == rec.actual_bytes {
                        done_paths.push((idx, disk_path, rec.actual_bytes));
                        done_bytes = done_bytes.saturating_add(rec.actual_bytes);
                        continue;
                    }
                }
                let _ = handle.store.reset_segment_pending(&handle.stream_id, seq);
            }
        }
        pending_indices.push(idx);
    }

    Ok(CheckpointSyncResult {
        done_paths,
        pending_indices,
        done_bytes,
    })
}

pub fn log_stream_summary(
    kind: StreamKind,
    mode: &str,
    bytes: u64,
    elapsed: Duration,
    rate_limit_hits: u64,
) {
    let secs = elapsed.as_secs_f64().max(0.001);
    let avg_mb_s = (bytes as f64 / 1_048_576.0) / secs;
    tracing::info!(
        stream_kind = %kind.as_str(),
        mode,
        bytes,
        elapsed_ms = elapsed.as_millis() as u64,
        avg_mb_s = format_args!("{avg_mb_s:.2}"),
        rate_limit_hits,
        "stream transfer summary"
    );
}

fn encode_hex(bytes: &[u8; 16]) -> String {
    let mut s = String::with_capacity(32);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}
