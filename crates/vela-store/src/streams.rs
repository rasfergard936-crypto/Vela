use rusqlite::{params, OptionalExtension, Row, TransactionBehavior};
use vela_core::types::SegmentState;
use vela_core::url::{Origin, SafeHttpUrl};
use vela_core::StreamKind;

use crate::error::StoreError;
use crate::jobs::{i64_to_u64, u64_to_i64, Store};
use crate::models::{JobStreamRecord, SegmentRecord};

impl Store {
    pub fn insert_stream(&self, stream: &JobStreamRecord) -> Result<(), StoreError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO job_streams (
                id, job_id, kind, base_url, request_origin, headers_json,
                total_segments, done_segments, bytes_done, temp_dir
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                stream.id,
                stream.job_id,
                stream.kind.as_str(),
                stream.base_url.as_str(),
                stream.request_origin.to_string(),
                stream.headers_json,
                u64_to_i64(stream.total_segments),
                u64_to_i64(stream.done_segments),
                u64_to_i64(stream.bytes_done),
                stream.temp_dir,
            ],
        )?;
        Ok(())
    }

    pub fn upsert_stream(&self, stream: &JobStreamRecord) -> Result<(), StoreError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO job_streams (
                id, job_id, kind, base_url, request_origin, headers_json,
                total_segments, done_segments, bytes_done, temp_dir
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(id) DO UPDATE SET
               base_url = excluded.base_url,
               request_origin = excluded.request_origin,
               headers_json = excluded.headers_json,
               total_segments = excluded.total_segments,
               temp_dir = excluded.temp_dir",
            params![
                stream.id,
                stream.job_id,
                stream.kind.as_str(),
                stream.base_url.as_str(),
                stream.request_origin.to_string(),
                stream.headers_json,
                u64_to_i64(stream.total_segments),
                u64_to_i64(stream.done_segments),
                u64_to_i64(stream.bytes_done),
                stream.temp_dir,
            ],
        )?;
        Ok(())
    }

    pub fn list_streams_for_job(&self, job_id: &str) -> Result<Vec<JobStreamRecord>, StoreError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, job_id, kind, base_url, request_origin, headers_json,
                    total_segments, done_segments, bytes_done, temp_dir
             FROM job_streams
             WHERE job_id = ?1
             ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![job_id], row_to_stream)?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    pub fn insert_segments_batch(&self, segments: &[SegmentRecord]) -> Result<(), StoreError> {
        self.insert_segments_inner(segments, false)
    }

    pub fn insert_segments_batch_ignore(
        &self,
        segments: &[SegmentRecord],
    ) -> Result<(), StoreError> {
        self.insert_segments_inner(segments, true)
    }

    fn insert_segments_inner(
        &self,
        segments: &[SegmentRecord],
        ignore_existing: bool,
    ) -> Result<(), StoreError> {
        if segments.is_empty() {
            return Ok(());
        }
        let sql = if ignore_existing {
            "INSERT OR IGNORE INTO segments (
                stream_id, seq_index, url, byte_range, key_uri, iv_hex,
                expected_bytes, actual_bytes, file_name, state, retries,
                sha256_hex, duration_secs, discontinuity
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)"
        } else {
            "INSERT INTO segments (
                stream_id, seq_index, url, byte_range, key_uri, iv_hex,
                expected_bytes, actual_bytes, file_name, state, retries,
                sha256_hex, duration_secs, discontinuity
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)"
        };
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        {
            let mut stmt = tx.prepare(sql)?;
            for seg in segments {
                stmt.execute(params![
                    seg.stream_id,
                    u64_to_i64(seg.seq_index),
                    seg.url,
                    seg.byte_range,
                    seg.key_uri,
                    seg.iv_hex,
                    seg.expected_bytes.map(u64_to_i64),
                    u64_to_i64(seg.actual_bytes),
                    seg.file_name,
                    seg.state.as_str(),
                    seg.retries as i64,
                    seg.sha256_hex,
                    seg.duration_secs.map(f64::from),
                    i64::from(seg.discontinuity),
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn mark_segment_done(
        &self,
        stream_id: &str,
        seq_index: u64,
        actual_bytes: u64,
    ) -> Result<(), StoreError> {
        self.mark_segment_done_with_digest(stream_id, seq_index, actual_bytes, None)
    }

    pub fn mark_segment_done_with_digest(
        &self,
        stream_id: &str,
        seq_index: u64,
        actual_bytes: u64,
        sha256_hex: Option<&str>,
    ) -> Result<(), StoreError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let prev: Option<(String, i64)> = tx
            .query_row(
                "SELECT state, actual_bytes FROM segments WHERE stream_id = ?1 AND seq_index = ?2",
                params![stream_id, u64_to_i64(seq_index)],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((prev_state, prev_bytes)) = prev else {
            return Err(StoreError::NotFound(format!(
                "segment {stream_id}:{seq_index}"
            )));
        };
        let new_bytes = u64_to_i64(actual_bytes);
        tx.execute(
            "UPDATE segments
             SET state = 'done', actual_bytes = ?3, sha256_hex = ?4
             WHERE stream_id = ?1 AND seq_index = ?2",
            params![stream_id, u64_to_i64(seq_index), new_bytes, sha256_hex],
        )?;
        let was_done = prev_state == "done";
        let done_delta = i64::from(!was_done);
        let bytes_delta = new_bytes.saturating_sub(if was_done { prev_bytes } else { 0 });
        if done_delta != 0 || bytes_delta != 0 {
            tx.execute(
                "UPDATE job_streams
                 SET done_segments = MAX(0, done_segments + ?2),
                     bytes_done = MAX(0, bytes_done + ?3)
                 WHERE id = ?1",
                params![stream_id, done_delta, bytes_delta],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn get_stream(&self, stream_id: &str) -> Result<Option<JobStreamRecord>, StoreError> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT id, job_id, kind, base_url, request_origin, headers_json,
                    total_segments, done_segments, bytes_done, temp_dir
             FROM job_streams
             WHERE id = ?1",
            params![stream_id],
            row_to_stream,
        )
        .optional()
        .map_err(StoreError::from)
    }

    pub fn update_stream_headers_json(
        &self,
        stream_id: &str,
        headers_json: &str,
    ) -> Result<(), StoreError> {
        let conn = self.lock_conn()?;
        let updated = conn.execute(
            "UPDATE job_streams SET headers_json = ?2 WHERE id = ?1",
            params![stream_id, headers_json],
        )?;
        if updated == 0 {
            return Err(StoreError::NotFound(format!("stream {stream_id}")));
        }
        Ok(())
    }

    pub fn update_stream_source(
        &self,
        stream_id: &str,
        base_url: &SafeHttpUrl,
        request_origin: &Origin,
        headers_json: &str,
    ) -> Result<(), StoreError> {
        let conn = self.lock_conn()?;
        let updated = conn.execute(
            "UPDATE job_streams
             SET base_url = ?2, request_origin = ?3, headers_json = ?4
             WHERE id = ?1",
            params![
                stream_id,
                base_url.as_str(),
                request_origin.to_string(),
                headers_json
            ],
        )?;
        if updated == 0 {
            return Err(StoreError::NotFound(format!("stream {stream_id}")));
        }
        Ok(())
    }

    pub fn update_pending_segment_urls(
        &self,
        stream_id: &str,
        updates: &[(u64, String, Option<String>)],
    ) -> Result<usize, StoreError> {
        if updates.is_empty() {
            return Ok(0);
        }
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut changed = 0usize;
        {
            let mut stmt = tx.prepare(
                "UPDATE segments
                 SET url = ?3, key_uri = ?4
                 WHERE stream_id = ?1 AND seq_index = ?2 AND state != 'done'",
            )?;
            for (seq_index, url, key_uri) in updates {
                changed +=
                    stmt.execute(params![stream_id, u64_to_i64(*seq_index), url, key_uri])?;
            }
        }
        tx.commit()?;
        Ok(changed)
    }

    pub fn mark_segment_failed(
        &self,
        stream_id: &str,
        seq_index: u64,
        retries: u32,
    ) -> Result<(), StoreError> {
        let conn = self.lock_conn()?;
        let updated = conn.execute(
            "UPDATE segments
             SET state = 'failed', retries = ?3
             WHERE stream_id = ?1 AND seq_index = ?2",
            params![stream_id, u64_to_i64(seq_index), retries as i64],
        )?;
        if updated == 0 {
            return Err(StoreError::NotFound(format!(
                "segment {stream_id}:{seq_index}"
            )));
        }
        Ok(())
    }

    pub fn reset_segment_pending(&self, stream_id: &str, seq_index: u64) -> Result<(), StoreError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let prev: Option<(String, i64)> = tx
            .query_row(
                "SELECT state, actual_bytes FROM segments WHERE stream_id = ?1 AND seq_index = ?2",
                params![stream_id, u64_to_i64(seq_index)],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((prev_state, prev_bytes)) = prev else {
            return Err(StoreError::NotFound(format!(
                "segment {stream_id}:{seq_index}"
            )));
        };
        tx.execute(
            "UPDATE segments
             SET state = 'pending', actual_bytes = 0, sha256_hex = NULL
             WHERE stream_id = ?1 AND seq_index = ?2",
            params![stream_id, u64_to_i64(seq_index)],
        )?;
        if prev_state == "done" {
            tx.execute(
                "UPDATE job_streams
                 SET done_segments = MAX(0, done_segments - 1),
                     bytes_done = MAX(0, bytes_done - ?2)
                 WHERE id = ?1",
                params![stream_id, prev_bytes.max(0)],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn list_pending_segments(&self, stream_id: &str) -> Result<Vec<SegmentRecord>, StoreError> {
        self.query_segments(stream_id, true)
    }

    pub fn list_all_segments(&self, stream_id: &str) -> Result<Vec<SegmentRecord>, StoreError> {
        self.query_segments(stream_id, false)
    }

    fn query_segments(
        &self,
        stream_id: &str,
        only_pending: bool,
    ) -> Result<Vec<SegmentRecord>, StoreError> {
        let sql = if only_pending {
            "SELECT stream_id, seq_index, url, byte_range, key_uri, iv_hex,
                    expected_bytes, actual_bytes, file_name, state, retries,
                    sha256_hex, duration_secs, discontinuity
             FROM segments
             WHERE stream_id = ?1 AND state != 'done'
             ORDER BY seq_index ASC"
        } else {
            "SELECT stream_id, seq_index, url, byte_range, key_uri, iv_hex,
                    expected_bytes, actual_bytes, file_name, state, retries,
                    sha256_hex, duration_secs, discontinuity
             FROM segments
             WHERE stream_id = ?1
             ORDER BY seq_index ASC"
        };
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map(params![stream_id], row_to_segment)?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }
}

fn row_to_stream(row: &Row<'_>) -> rusqlite::Result<JobStreamRecord> {
    let kind_raw: String = row.get(2)?;
    let kind = kind_raw.parse::<StreamKind>().map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let base_raw: String = row.get(3)?;
    let base_url = SafeHttpUrl::parse(&base_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let origin_raw: String = row.get(4)?;
    let request_origin = origin_raw.parse::<Origin>().map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(JobStreamRecord {
        id: row.get(0)?,
        job_id: row.get(1)?,
        kind,
        base_url,
        request_origin,
        headers_json: row.get(5)?,
        total_segments: i64_to_u64(row.get(6)?),
        done_segments: i64_to_u64(row.get(7)?),
        bytes_done: i64_to_u64(row.get(8)?),
        temp_dir: row.get(9)?,
    })
}

fn row_to_segment(row: &Row<'_>) -> rusqlite::Result<SegmentRecord> {
    let state_raw: String = row.get(9)?;
    let state = state_raw.parse::<SegmentState>().map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(9, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let expected: Option<i64> = row.get(6)?;
    let retries: i64 = row.get(10)?;
    let duration: Option<f64> = row.get(12)?;
    let discontinuity_int: i64 = row.get(13)?;
    Ok(SegmentRecord {
        stream_id: row.get(0)?,
        seq_index: i64_to_u64(row.get(1)?),
        url: row.get(2)?,
        byte_range: row.get(3)?,
        key_uri: row.get(4)?,
        iv_hex: row.get(5)?,
        expected_bytes: expected.map(i64_to_u64),
        actual_bytes: i64_to_u64(row.get(7)?),
        file_name: row.get(8)?,
        state,
        retries: u32::try_from(retries).unwrap_or(0),
        sha256_hex: row.get(11)?,
        duration_secs: duration.map(|d| d as f32),
        discontinuity: discontinuity_int != 0,
    })
}
