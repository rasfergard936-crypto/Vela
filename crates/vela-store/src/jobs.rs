use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use vela_core::state::JobState;
use vela_core::types::{EngineKind, FormatProfile};

use crate::error::StoreError;
use crate::models::{JobRecord, NewJobRecord};
use crate::schema::configure_and_migrate;

const JOB_SELECT: &str = "SELECT id, source_url, title, thumbnail_url, output_dir, output_path,
    format_profile, quality_target, engine_kind, state, total_bytes_est, downloaded_bytes,
    progress_pct, duration_sec, error_code, error_message, created_at, updated_at, selection_json,
    delivery_warning, EXISTS(SELECT 1 FROM pending_deliveries d WHERE d.job_id=jobs.id),
    bridge_inbox_id FROM jobs";

pub struct Store {
    pub(crate) conn: Mutex<Connection>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let mut conn = Connection::open(path)?;
        configure_and_migrate(&mut conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn open_in_memory() -> Result<Self, StoreError> {
        let mut conn = Connection::open_in_memory()?;
        configure_and_migrate(&mut conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub(crate) fn lock_conn(&self) -> Result<MutexGuard<'_, Connection>, StoreError> {
        self.conn.lock().map_err(|_| StoreError::LockPoisoned)
    }

    pub fn journal_mode(&self) -> Result<String, StoreError> {
        let conn = self.lock_conn()?;
        let mode: String = conn.query_row("PRAGMA journal_mode;", [], |r| r.get(0))?;
        Ok(mode)
    }

    pub fn foreign_keys_enabled(&self) -> Result<bool, StoreError> {
        let conn = self.lock_conn()?;
        let val: i64 = conn.query_row("PRAGMA foreign_keys;", [], |r| r.get(0))?;
        Ok(val == 1)
    }

    pub fn schema_version(&self) -> Result<i64, StoreError> {
        let conn = self.lock_conn()?;
        let v: i64 = conn.query_row("PRAGMA user_version;", [], |r| r.get(0))?;
        Ok(v)
    }

    pub fn insert_job(&self, job: &NewJobRecord) -> Result<(), StoreError> {
        self.insert_job_with_selection(job, None)
    }

    pub fn insert_job_with_selection(
        &self,
        job: &NewJobRecord,
        selection_json: Option<&str>,
    ) -> Result<(), StoreError> {
        let now = now_unix_ms();
        let conn = self.lock_conn()?;
        insert_job_row(&conn, job, selection_json, None, now)
    }

    pub fn update_job_state(
        &self,
        job_id: &str,
        state: &JobState,
        total_bytes_est: u64,
        downloaded_bytes: u64,
        progress_pct: f64,
    ) -> Result<(), StoreError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if crate::delivery::pending(&tx, job_id)?.is_some() {
            return Err(StoreError::InvalidData("Teslim kaydı açık.".into()));
        }
        write_state(
            &tx,
            job_id,
            state,
            total_bytes_est,
            downloaded_bytes,
            progress_pct,
            None,
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn update_job_metadata(
        &self,
        job_id: &str,
        title: &str,
        duration_sec: Option<f64>,
        engine_kind: EngineKind,
    ) -> Result<(), StoreError> {
        let now = now_unix_ms();
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "UPDATE jobs SET title = ?2, duration_sec = ?3, engine_kind = ?4, updated_at = ?5 WHERE id = ?1",
            params![job_id, title, duration_sec, engine_kind.as_str(), now],
        )?;
        if affected == 0 {
            return Err(StoreError::NotFound(format!("job {job_id}")));
        }
        Ok(())
    }

    pub fn get_job(&self, job_id: &str) -> Result<JobRecord, StoreError> {
        let conn = self.lock_conn()?;
        let row = conn
            .query_row(
                &format!("{JOB_SELECT} WHERE id = ?1"),
                params![job_id],
                row_to_job_record,
            )
            .optional()?;
        row.ok_or_else(|| StoreError::NotFound(format!("job {job_id}")))
    }

    pub fn list_jobs(&self, limit: usize) -> Result<Vec<JobRecord>, StoreError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(&format!(
            "{JOB_SELECT}
             ORDER BY created_at DESC
             LIMIT ?1"
        ))?;
        let rows = stmt.query_map(params![limit as i64], row_to_job_record)?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    pub fn list_incomplete_jobs(&self) -> Result<Vec<JobRecord>, StoreError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            &format!("{JOB_SELECT}
             WHERE state IN ('queued', 'resolving', 'downloading', 'rate_limited', 'muxing', 'verifying')
             ORDER BY created_at ASC"),
        )?;
        let rows = stmt.query_map([], row_to_job_record)?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    pub fn delete_job(&self, job_id: &str) -> Result<(), StoreError> {
        let conn = self.lock_conn()?;
        let deleted = conn.execute(
            "DELETE FROM jobs WHERE id = ?1 AND (state = 'failed' OR NOT EXISTS
             (SELECT 1 FROM pending_deliveries d WHERE d.job_id = jobs.id))",
            [job_id],
        )?;
        if deleted == 0 && crate::delivery::pending(&conn, job_id)?.is_some() {
            return Err(StoreError::InvalidData(
                "Teslim kaydı henüz kapatılmadı.".into(),
            ));
        }
        Ok(())
    }

    pub fn delete_segments_for_job(&self, job_id: &str) -> Result<u64, StoreError> {
        let conn = self.lock_conn()?;
        let deleted = conn.execute(
            "DELETE FROM segments
             WHERE stream_id IN (SELECT id FROM job_streams WHERE job_id = ?1)",
            params![job_id],
        )?;
        Ok(deleted as u64)
    }

    pub fn delete_checkpoint_for_job(&self, job_id: &str) -> Result<u64, StoreError> {
        let conn = self.lock_conn()?;
        let deleted = conn.execute("DELETE FROM job_streams WHERE job_id = ?1", params![job_id])?;
        Ok(deleted as u64)
    }

    pub fn purge_terminal_segments(&self) -> Result<u64, StoreError> {
        let conn = self.lock_conn()?;
        let deleted = conn.execute(
            "DELETE FROM segments
             WHERE stream_id IN (
                 SELECT js.id
                 FROM job_streams js
                 INNER JOIN jobs j ON j.id = js.job_id
                 WHERE j.state IN ('completed', 'cancelled')
             )",
            [],
        )?;
        Ok(deleted as u64)
    }
}

pub(crate) fn insert_job_row(
    conn: &Connection,
    job: &NewJobRecord,
    selection_json: Option<&str>,
    bridge_inbox_id: Option<&str>,
    now: i64,
) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO jobs (
            id, source_url, title, thumbnail_url, output_dir, output_path,
            format_profile, quality_target, engine_kind, state,
            total_bytes_est, downloaded_bytes, progress_pct, duration_sec,
            error_code, error_message, created_at, updated_at, selection_json, bridge_inbox_id
         ) VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?7, ?8, 'queued', 0, 0, 0.0, ?9, NULL, NULL, ?10, ?10, ?11, ?12)",
        params![
            job.id,
            job.source_url,
            job.title,
            job.thumbnail_url,
            job.output_dir,
            job.format_profile.as_str(),
            job.quality_target,
            job.engine_kind.as_str(),
            job.duration_sec,
            now,
            selection_json,
            bridge_inbox_id,
        ],
    )?;
    Ok(())
}

pub(crate) fn write_state(
    tx: &rusqlite::Transaction<'_>,
    job_id: &str,
    state: &JobState,
    total_bytes_est: u64,
    downloaded_bytes: u64,
    progress_pct: f64,
    warning: Option<&str>,
) -> Result<(), StoreError> {
    let now = now_unix_ms();
    let (output_path, total_bytes_override, error_code, error_message) = match state {
        JobState::Completed {
            output_path,
            total_bytes,
        } => (
            Some(output_path.to_string_lossy().into_owned()),
            Some(*total_bytes),
            None,
            None,
        ),
        JobState::Failed { code, user_message } => {
            (None, None, Some(code.as_str()), Some(user_message.as_str()))
        }
        _ => (None, None, None, None),
    };

    let est = total_bytes_override.unwrap_or(total_bytes_est);
    let dl = total_bytes_override.unwrap_or(downloaded_bytes);
    let clear_output = matches!(state, JobState::Queued);
    let affected = tx.execute(
        "UPDATE jobs
             SET state = ?2,
                 output_path = CASE WHEN ?10 = 1 THEN NULL ELSE COALESCE(?3, output_path) END,
                 total_bytes_est = ?4,
                 downloaded_bytes = ?5,
                 progress_pct = ?6,
                 error_code = ?7,
                 error_message = ?8,
                 delivery_warning = ?11,
                 updated_at = ?9
             WHERE id = ?1",
        params![
            job_id,
            state.label(),
            output_path,
            u64_to_i64(est),
            u64_to_i64(dl),
            progress_pct,
            error_code,
            error_message,
            now,
            i64::from(clear_output),
            warning,
        ],
    )?;
    if affected == 0 {
        return Err(StoreError::NotFound(format!("job {job_id}")));
    }
    match state {
        JobState::Completed { .. } => {
            tx.execute(
                "DELETE FROM segments
                     WHERE stream_id IN (SELECT id FROM job_streams WHERE job_id = ?1)",
                params![job_id],
            )?;
        }
        JobState::Cancelled => {
            tx.execute("DELETE FROM job_streams WHERE job_id = ?1", params![job_id])?;
        }
        _ => {}
    }
    Ok(())
}

fn row_to_job_record(row: &Row<'_>) -> rusqlite::Result<JobRecord> {
    let format_raw: String = row.get(6)?;
    let engine_raw: String = row.get(8)?;
    let state_raw: String = row.get(9)?;
    let output_path: Option<String> = row.get(5)?;
    let total_bytes_est: i64 = row.get(10)?;
    let downloaded_bytes: i64 = row.get(11)?;
    let error_code: Option<String> = row.get(14)?;
    let error_message: Option<String> = row.get(15)?;

    let format_profile = format_raw.parse::<FormatProfile>().map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(6, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let engine_kind = engine_raw.parse::<EngineKind>().map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(8, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let total_u64 = i64_to_u64(total_bytes_est);
    let state = JobState::from_persisted(
        &state_raw,
        output_path.as_deref().map(PathBuf::from),
        total_u64,
        error_code.as_deref(),
        error_message,
    )
    .map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(9, rusqlite::types::Type::Text, Box::new(e))
    })?;

    Ok(JobRecord {
        id: row.get(0)?,
        source_url: row.get(1)?,
        title: row.get(2)?,
        thumbnail_url: row.get(3)?,
        output_dir: row.get(4)?,
        output_path,
        format_profile,
        quality_target: row.get(7)?,
        engine_kind,
        state,
        total_bytes_est: total_u64,
        downloaded_bytes: i64_to_u64(downloaded_bytes),
        progress_pct: row.get(12)?,
        duration_sec: row.get(13)?,
        created_at: row.get(16)?,
        updated_at: row.get(17)?,
        selection_json: row.get(18)?,
        delivery_warning: row.get(19)?,
        delivery_pending: row.get(20)?,
        bridge_inbox_id: row.get(21)?,
    })
}

pub(crate) fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

pub(crate) fn u64_to_i64(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

pub(crate) fn i64_to_u64(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}
