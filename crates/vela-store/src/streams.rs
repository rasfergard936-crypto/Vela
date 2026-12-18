use rusqlite::{params, OptionalExtension, Row};
use serde_json::Value;
use vela_core::types::SegmentState;
use vela_core::url::{Origin, SafeHttpUrl};
use vela_core::StreamKind;

use crate::error::StoreError;
use crate::jobs::{i64_to_u64, now_unix_ms, u64_to_i64, Store};
use crate::models::{HostLimitRecord, JobStreamRecord, SegmentRecord};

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
                expected_bytes, actual_bytes, file_name, state, retries
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)"
        } else {
            "INSERT INTO segments (
                stream_id, seq_index, url, byte_range, key_uri, iv_hex,
                expected_bytes, actual_bytes, file_name, state, retries
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)"
        };
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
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
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let updated = tx.execute(
            "UPDATE segments
             SET state = 'done', actual_bytes = ?3
             WHERE stream_id = ?1 AND seq_index = ?2",
            params![stream_id, u64_to_i64(seq_index), u64_to_i64(actual_bytes)],
        )?;
        if updated == 0 {
            return Err(StoreError::NotFound(format!(
                "segment {stream_id}:{seq_index}"
            )));
        }
        refresh_stream_totals(&tx, stream_id)?;
        tx.commit()?;
        Ok(())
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
        let tx = conn.transaction()?;
        let updated = tx.execute(
            "UPDATE segments
             SET state = 'pending', actual_bytes = 0
             WHERE stream_id = ?1 AND seq_index = ?2",
            params![stream_id, u64_to_i64(seq_index)],
        )?;
        if updated == 0 {
            return Err(StoreError::NotFound(format!(
                "segment {stream_id}:{seq_index}"
            )));
        }
        refresh_stream_totals(&tx, stream_id)?;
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
                    expected_bytes, actual_bytes, file_name, state, retries
             FROM segments
             WHERE stream_id = ?1 AND state != 'done'
             ORDER BY seq_index ASC"
        } else {
            "SELECT stream_id, seq_index, url, byte_range, key_uri, iv_hex,
                    expected_bytes, actual_bytes, file_name, state, retries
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

    pub fn get_setting(&self, key: &str) -> Result<Option<Value>, StoreError> {
        let conn = self.lock_conn()?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT value_json FROM settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?;
        match raw {
            Some(s) => Ok(Some(serde_json::from_str(&s)?)),
            None => Ok(None),
        }
    }

    pub fn set_setting(&self, key: &str, value: &Value) -> Result<(), StoreError> {
        let encoded = serde_json::to_string(value)?;
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO settings (key, value_json) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
            params![key, encoded],
        )?;
        Ok(())
    }

    pub fn upsert_host_limit(
        &self,
        host: &str,
        stream_kind: StreamKind,
        rps_limit: f64,
        max_concurrent: u32,
    ) -> Result<(), StoreError> {
        let now = now_unix_ms();
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO host_limits (host, stream_kind, rps_limit, max_concurrent, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(host, stream_kind) DO UPDATE SET
               rps_limit = excluded.rps_limit,
               max_concurrent = excluded.max_concurrent,
               updated_at = excluded.updated_at",
            params![
                host,
                stream_kind.as_str(),
                rps_limit,
                max_concurrent as i64,
                now
            ],
        )?;
        Ok(())
    }

    pub fn get_host_limit(
        &self,
        host: &str,
        stream_kind: StreamKind,
    ) -> Result<Option<HostLimitRecord>, StoreError> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT host, stream_kind, rps_limit, max_concurrent, updated_at
             FROM host_limits WHERE host = ?1 AND stream_kind = ?2",
            params![host, stream_kind.as_str()],
            row_to_host_limit,
        )
        .optional()
        .map_err(StoreError::from)
    }
}

fn refresh_stream_totals(
    tx: &rusqlite::Transaction<'_>,
    stream_id: &str,
) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE job_streams
         SET done_segments = (SELECT COUNT(*) FROM segments WHERE stream_id = ?1 AND state = 'done'),
             bytes_done = (SELECT COALESCE(SUM(actual_bytes), 0) FROM segments WHERE stream_id = ?1 AND state = 'done')
         WHERE id = ?1",
        params![stream_id],
    )?;
    Ok(())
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
    })
}

fn row_to_host_limit(row: &Row<'_>) -> rusqlite::Result<HostLimitRecord> {
    let kind_raw: String = row.get(1)?;
    let stream_kind = kind_raw.parse::<StreamKind>().map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let max_conc: i64 = row.get(3)?;
    Ok(HostLimitRecord {
        host: row.get(0)?,
        stream_kind,
        rps_limit: row.get(2)?,
        max_concurrent: u32::try_from(max_conc).unwrap_or(1),
        updated_at: row.get(4)?,
    })
}
