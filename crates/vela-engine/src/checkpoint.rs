use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use vela_core::manifest::MediaSegment;
use vela_core::mp4_layout::{self, Layout};
use vela_core::segment_probe::{looks_like_text_error_body, validated_segment, SegmentRole};
use vela_core::types::SegmentState;
use vela_core::url::{Origin, SafeHttpUrl};
use vela_core::StreamKind;
use vela_store::models::{JobStreamRecord, SegmentRecord};
use vela_store::Store;

use crate::error::EngineError;

fn default_true() -> bool {
    true
}

fn default_target_duration() -> u64 {
    4
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamCheckpointMeta {
    pub mode: String,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    pub init_url: Option<String>,
    pub init_byte_range: Option<(u64, u64)>,
    pub init_file_name: Option<String>,
    #[serde(default)]
    pub init_actual_bytes: Option<u64>,
    #[serde(default)]
    pub init_sha256_hex: Option<String>,
    pub direct_output_file: Option<String>,
    pub direct_total_bytes: Option<u64>,
    #[serde(default)]
    pub direct_file_sha256_hex: Option<String>,
    #[serde(default)]
    pub source_is_aac: bool,
    #[serde(default)]
    pub has_discontinuity: bool,
    #[serde(default = "default_true")]
    pub is_vod_ended: bool,
    #[serde(default = "default_target_duration")]
    pub target_duration_secs: u64,
    #[serde(default)]
    pub media_sequence: u64,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StoredArtifactRole {
    Segment(SegmentRole),
    RangeChunk,
}

pub(crate) fn sha256_hex_bytes(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    encode_digest_hex(&digest)
}

pub(crate) fn sha256_hex_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(encode_digest_hex(&hasher.finalize()))
}

pub(crate) fn encode_digest_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Shared artifact integrity check used by both checkpoint sync and crash recovery.
pub(crate) fn verify_stored_artifact(
    path: &Path,
    expected_bytes: u64,
    expected_sha256: Option<&str>,
    role: StoredArtifactRole,
) -> bool {
    if expected_bytes == 0 {
        return false;
    }
    let Ok(md) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !md.file_type().is_file() || md.len() != expected_bytes {
        return false;
    }
    if let Some(expected_hex) = expected_sha256.filter(|s| !s.is_empty()) {
        return sha256_hex_file(path).is_ok_and(|actual| actual.eq_ignore_ascii_case(expected_hex));
    }

    // Legacy checkpoint without stored digest: validate existing local bytes before reusing.
    match role {
        StoredArtifactRole::Segment(seg_role) => {
            let Ok(bytes) = std::fs::read(path) else {
                return false;
            };
            validated_segment(&bytes, seg_role, false).is_ok()
        }
        StoredArtifactRole::RangeChunk => verify_legacy_range_bytes(path),
    }
}

pub(crate) fn verify_stored_init_file(
    path: &Path,
    expected_bytes: Option<u64>,
    expected_sha256: Option<&str>,
) -> bool {
    let Ok(md) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !md.file_type().is_file() || md.len() == 0 {
        return false;
    }
    let size = expected_bytes.unwrap_or(md.len());
    verify_stored_artifact(
        path,
        size,
        expected_sha256,
        StoredArtifactRole::Segment(SegmentRole::Initialization),
    )
}

pub(crate) fn verify_stored_direct_file(
    path: &Path,
    expected_bytes: u64,
    expected_sha256: Option<&str>,
) -> bool {
    if expected_bytes == 0 {
        return false;
    }
    let Ok(md) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !md.file_type().is_file() || md.len() != expected_bytes {
        return false;
    }
    if let Some(expected_hex) = expected_sha256.filter(|s| !s.is_empty()) {
        return sha256_hex_file(path).is_ok_and(|actual| actual.eq_ignore_ascii_case(expected_hex));
    }
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut prefix = vec![0u8; expected_bytes.min(16 * 1024) as usize];
    if file.read_exact(&mut prefix).is_err() {
        return false;
    }
    if looks_like_text_error_body(&prefix) || prefix.iter().all(|&b| b == 0) {
        return false;
    }
    let layout = mp4_layout::inspect(expected_bytes, |at, buf| {
        use std::io::{Seek, SeekFrom};
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(buf)
    });
    matches!(layout, Ok(Layout::Complete | Layout::Other))
}

fn verify_legacy_range_bytes(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut buf = [0u8; 64 * 1024];
    let mut checked_prefix = false;
    let mut saw_nonzero = false;
    loop {
        let Ok(n) = file.read(&mut buf) else {
            return false;
        };
        if n == 0 {
            break;
        }
        let slice = &buf[..n];
        if !checked_prefix {
            checked_prefix = true;
            if looks_like_text_error_body(slice) {
                return false;
            }
        }
        if !saw_nonzero && slice.iter().any(|&b| b != 0) {
            saw_nonzero = true;
        }
    }
    saw_nonzero
}

pub(crate) struct SegmentCheckpointSyncInput<'a> {
    pub handle: &'a CheckpointHandle,
    pub kind: StreamKind,
    pub base_url: &'a SafeHttpUrl,
    pub request_origin: &'a Origin,
    pub temp_dir: &'a Path,
    pub meta: &'a StreamCheckpointMeta,
    pub segments: &'a [MediaSegment],
    pub role: SegmentRole,
    pub pre_verified_seqs: &'a HashSet<u64>,
}

pub(crate) fn init_or_load_segment_checkpoints(
    input: SegmentCheckpointSyncInput<'_>,
) -> Result<CheckpointSyncResult, EngineError> {
    let handle = input.handle;
    let headers_json = serde_json::to_string(input.meta).unwrap_or_else(|_| "{}".to_string());
    handle.store.upsert_stream(&JobStreamRecord {
        id: handle.stream_id.clone(),
        job_id: handle.job_id.clone(),
        kind: input.kind,
        base_url: input.base_url.clone(),
        request_origin: input.request_origin.clone(),
        headers_json,
        total_segments: input.segments.len() as u64,
        done_segments: 0,
        bytes_done: 0,
        temp_dir: input.temp_dir.to_string_lossy().into_owned(),
    })?;

    let batch: Vec<SegmentRecord> = input
        .segments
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
            sha256_hex: None,
            duration_secs: (seg.duration_secs > 0.0).then_some(seg.duration_secs),
            discontinuity: seg.discontinuity,
        })
        .collect();
    handle.store.insert_segments_batch_ignore(&batch)?;

    let existing = handle.store.list_all_segments(&handle.stream_id)?;
    let by_seq: HashMap<u64, SegmentRecord> =
        existing.into_iter().map(|r| (r.seq_index, r)).collect();

    let mut done_paths = Vec::new();
    let mut pending_indices = Vec::new();
    let mut done_bytes = 0u64;

    for (idx, seg) in input.segments.iter().enumerate() {
        if let Some(rec) = by_seq.get(&seg.seq_index) {
            if rec.state == SegmentState::Done && rec.actual_bytes > 0 {
                let disk_path = input.temp_dir.join(&rec.file_name);
                let valid = if input.pre_verified_seqs.contains(&seg.seq_index) {
                    std::fs::symlink_metadata(&disk_path)
                        .is_ok_and(|md| md.file_type().is_file() && md.len() == rec.actual_bytes)
                } else {
                    verify_stored_artifact(
                        &disk_path,
                        rec.actual_bytes,
                        rec.sha256_hex.as_deref(),
                        StoredArtifactRole::Segment(input.role),
                    )
                };
                if valid {
                    done_paths.push((idx, disk_path, rec.actual_bytes));
                    done_bytes = done_bytes.saturating_add(rec.actual_bytes);
                    continue;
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
            sha256_hex: None,
            duration_secs: None,
            discontinuity: false,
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
                if verify_stored_artifact(
                    &disk_path,
                    rec.actual_bytes,
                    rec.sha256_hex.as_deref(),
                    StoredArtifactRole::RangeChunk,
                ) {
                    done_paths.push((idx, disk_path, rec.actual_bytes));
                    done_bytes = done_bytes.saturating_add(rec.actual_bytes);
                    continue;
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
