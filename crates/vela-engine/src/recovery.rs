use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use vela_core::error::ErrorCode;
use vela_core::manifest::{
    ByteRange, InitSegment, KeyMethod, MediaPlaylist, MediaSegment, SegmentKey,
};
use vela_core::media_select::scoped_headers_from_origin;
use vela_core::segment_probe::SegmentRole;
use vela_core::state::{transition, JobEvent, JobState};
use vela_core::types::SegmentState;
use vela_core::url::SafeHttpUrl;
use vela_core::StreamKind;
use vela_store::models::{JobRecord, JobStreamRecord};
use vela_store::Store;

use crate::checkpoint::{
    verify_stored_artifact, CheckpointHandle, StoredArtifactRole, StreamCheckpointMeta,
};
use crate::direct_stream::DirectStreamSpec;
use crate::error::EngineError;
use crate::hls_downloader::StreamSpec;

pub enum ResumedJobPlan {
    Segmented {
        mode_label: &'static str,
        streams: Vec<StreamSpec>,
        audio_copy_ok: bool,
    },
    DirectRange {
        specs: Vec<DirectStreamSpec>,
        audio_copy_ok: bool,
    },
}

pub fn recover_interrupted_jobs(store: &Store) -> Result<Vec<String>, EngineError> {
    let mut jobs = store.list_incomplete_jobs()?;
    // Deliveries are handled first. One unavailable record must not strand unrelated jobs.
    jobs.sort_by_key(|job| !job.delivery_pending);
    let mut recovered = Vec::new();
    let mut first_error = None;
    for job in jobs {
        let result = if job.delivery_pending {
            crate::delivery::reconcile(store, &job)
        } else {
            recover_transfer(store, &job)
        };
        match result {
            Ok(()) => recovered.push(job.id),
            Err(err) => {
                tracing::warn!(job_id = %job.id, error = %err, "job recovery deferred");
                first_error.get_or_insert(err);
            }
        }
    }
    let purged = store.purge_terminal_segments()?;
    if purged > 0 {
        tracing::info!(
            purged_segments = purged,
            "purged segments for terminal jobs"
        );
    }
    first_error.map_or(Ok(recovered), Err)
}

fn recover_transfer(store: &Store, job: &JobRecord) -> Result<(), EngineError> {
    let next = match &job.state {
        JobState::Queued
        | JobState::Resolving
        | JobState::Downloading
        | JobState::RateLimited { .. } => transition(job.state.clone(), JobEvent::PauseRequested)?,
        JobState::Muxing | JobState::Verifying => transition(
            job.state.clone(),
            JobEvent::Fail {
                code: ErrorCode::IoFailed,
                user_message: if matches!(job.state, JobState::Verifying) {
                    "Dosya kontrolü yarıda kesildi. İndirmeyi tekrar deneyebilirsiniz.".into()
                } else {
                    "Birleştirme işlemi yarıda kesildi.".into()
                },
            },
        )?,
        _ => return Ok(()),
    };

    store.update_job_state(
        &job.id,
        &next,
        job.total_bytes_est,
        job.downloaded_bytes,
        job.progress_pct,
    )?;
    tracing::info!(
        job_id = %job.id,
        from = %job.state.label(),
        to = %next.label(),
        "recovered interrupted job"
    );
    Ok(())
}

pub fn load_resume_plan(
    store: &Arc<Store>,
    job: &JobRecord,
    work_dir: &Path,
) -> Result<Option<ResumedJobPlan>, EngineError> {
    let streams = store.list_streams_for_job(&job.id)?;
    if streams.is_empty() {
        return Ok(None);
    }

    let Some(first_meta) = parse_meta(&streams[0]) else {
        store.delete_checkpoint_for_job(&job.id)?;
        return Ok(None);
    };

    if first_meta.mode == "hls" || first_meta.mode == "dash" {
        let mode_label = if first_meta.mode == "dash" {
            "dash"
        } else {
            "hls"
        };
        let mut specs = Vec::with_capacity(streams.len());
        let mut audio_copy_ok = false;

        for stream in streams {
            let Some(meta) = parse_meta(&stream) else {
                store.delete_checkpoint_for_job(&job.id)?;
                return Ok(None);
            };
            if meta.mode != first_meta.mode {
                store.delete_checkpoint_for_job(&job.id)?;
                return Ok(None);
            }
            if meta.source_is_aac {
                audio_copy_ok = true;
            }
            let Some(spec) = rebuild_segmented_spec(store, job, &stream, meta)? else {
                store.delete_checkpoint_for_job(&job.id)?;
                return Ok(None);
            };
            specs.push(spec);
        }
        return Ok(Some(ResumedJobPlan::Segmented {
            mode_label,
            streams: specs,
            audio_copy_ok,
        }));
    }

    if first_meta.mode == "direct_range" {
        let mut specs = Vec::with_capacity(streams.len());
        let mut audio_copy_ok = false;
        for stream in streams {
            let Some(meta) = parse_meta(&stream) else {
                store.delete_checkpoint_for_job(&job.id)?;
                return Ok(None);
            };
            if meta.mode != "direct_range" {
                store.delete_checkpoint_for_job(&job.id)?;
                return Ok(None);
            }
            let chunk_records = store.list_all_segments(&stream.id)?;
            if chunk_records.is_empty() {
                store.delete_checkpoint_for_job(&job.id)?;
                return Ok(None);
            }
            let chunk_dir = PathBuf::from(&stream.temp_dir);
            for rec in &chunk_records {
                if rec.state == SegmentState::Done && rec.actual_bytes > 0 {
                    let disk_path = chunk_dir.join(&rec.file_name);
                    if !verify_stored_artifact(
                        &disk_path,
                        rec.actual_bytes,
                        rec.sha256_hex.as_deref(),
                        StoredArtifactRole::RangeChunk,
                    ) {
                        let _ = store.reset_segment_pending(&stream.id, rec.seq_index);
                    }
                } else if rec.state == SegmentState::Failed {
                    let _ = store.reset_segment_pending(&stream.id, rec.seq_index);
                }
            }
            if meta.source_is_aac {
                audio_copy_ok = true;
            }
            let scoped = (!meta.headers.is_empty())
                .then(|| scoped_headers_from_origin(stream.request_origin.clone(), &meta.headers));
            let file_name = meta
                .direct_output_file
                .unwrap_or_else(|| match stream.kind {
                    StreamKind::Video => "video_raw.bin".to_string(),
                    _ => "audio_raw.bin".to_string(),
                });
            specs.push(DirectStreamSpec {
                kind: stream.kind,
                url: stream.base_url.clone(),
                scoped_headers: scoped,
                output_path: work_dir.join(file_name),
                expected_bytes: meta.direct_total_bytes,
            });
        }
        return Ok(Some(ResumedJobPlan::DirectRange {
            specs,
            audio_copy_ok,
        }));
    }

    store.delete_checkpoint_for_job(&job.id)?;
    Ok(None)
}

fn parse_meta(stream: &JobStreamRecord) -> Option<StreamCheckpointMeta> {
    serde_json::from_str::<StreamCheckpointMeta>(&stream.headers_json).ok()
}

fn rebuild_segmented_spec(
    store: &Arc<Store>,
    job: &JobRecord,
    stream: &JobStreamRecord,
    meta: StreamCheckpointMeta,
) -> Result<Option<StreamSpec>, EngineError> {
    let records = store.list_all_segments(&stream.id)?;
    if records.is_empty() {
        return Ok(None);
    }
    let scoped = (!meta.headers.is_empty())
        .then(|| scoped_headers_from_origin(stream.request_origin.clone(), &meta.headers));

    let init_segment = match meta.init_url {
        Some(raw) => Some(InitSegment {
            url: SafeHttpUrl::parse(&raw)?,
            byte_range: meta
                .init_byte_range
                .map(|(offset, length)| ByteRange { offset, length }),
        }),
        None => None,
    };

    let temp_dir = PathBuf::from(&stream.temp_dir);
    let role = if init_segment.is_some() {
        SegmentRole::WithInit
    } else {
        SegmentRole::Standalone
    };
    let mut segments = Vec::with_capacity(records.len());
    let mut pre_done_count = 0usize;
    let mut pre_done_bytes = 0u64;
    let mut pre_verified_seqs = HashSet::new();
    let mut any_seg_discontinuity = false;

    for rec in records {
        let seg_url = SafeHttpUrl::parse(&rec.url)?;
        let byte_range = parse_stored_byte_range(rec.byte_range.as_deref());
        let key = match (rec.key_uri.as_deref(), rec.iv_hex.as_deref()) {
            (Some(u), Some(iv_s)) => Some(SegmentKey {
                method: KeyMethod::Aes128,
                uri: SafeHttpUrl::parse(u)?,
                iv: decode_hex_iv(iv_s)?,
            }),
            _ => None,
        };

        if rec.state == SegmentState::Done && rec.actual_bytes > 0 {
            let disk_path = temp_dir.join(&rec.file_name);
            if verify_stored_artifact(
                &disk_path,
                rec.actual_bytes,
                rec.sha256_hex.as_deref(),
                StoredArtifactRole::Segment(role),
            ) {
                pre_done_count += 1;
                pre_done_bytes = pre_done_bytes.saturating_add(rec.actual_bytes);
                pre_verified_seqs.insert(rec.seq_index);
            } else {
                let _ = store.reset_segment_pending(&stream.id, rec.seq_index);
            }
        } else if rec.state == SegmentState::Failed {
            let _ = store.reset_segment_pending(&stream.id, rec.seq_index);
        }

        if rec.discontinuity {
            any_seg_discontinuity = true;
        }
        segments.push(MediaSegment {
            seq_index: rec.seq_index,
            url: seg_url,
            duration_secs: rec.duration_secs.unwrap_or(0.0),
            byte_range,
            key,
            discontinuity: rec.discontinuity,
        });
    }

    Ok(Some(StreamSpec {
        kind: stream.kind,
        manifest: MediaPlaylist {
            target_duration_secs: meta.target_duration_secs,
            media_sequence: meta.media_sequence,
            init_segment,
            segments,
            has_discontinuity: meta.has_discontinuity || any_seg_discontinuity,
            is_vod_ended: meta.is_vod_ended,
        },
        output_dir: temp_dir,
        base_url: stream.base_url.clone(),
        request_origin: stream.request_origin.clone(),
        raw_headers: meta.headers,
        scoped_headers: scoped,
        checkpoint: Some(CheckpointHandle {
            store: Arc::clone(store),
            job_id: job.id.clone(),
            stream_id: stream.id.clone(),
        }),
        pre_completed_segments: pre_done_count,
        pre_completed_bytes: pre_done_bytes,
        pre_verified_seqs,
    }))
}

fn parse_stored_byte_range(raw: Option<&str>) -> Option<ByteRange> {
    let (off_s, len_s) = raw?.split_once('-')?;
    let offset = off_s.parse::<u64>().ok()?;
    let length = len_s.parse::<u64>().ok()?;
    Some(ByteRange { length, offset })
}

fn decode_hex_iv(hex: &str) -> Result<[u8; 16], EngineError> {
    if hex.len() != 32 {
        return Err(EngineError::Decryption("corrupt stored IV".to_string()));
    }
    let mut out = [0u8; 16];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)
            .map_err(|_| EngineError::Decryption("corrupt hex IV".to_string()))?;
    }
    Ok(out)
}
