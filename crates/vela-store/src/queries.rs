use std::collections::HashMap;

use rusqlite::{params, types::Value as SqlValue};
use vela_core::StreamKind;

use crate::error::StoreError;
use crate::jobs::{i64_to_u64, now_unix_ms, Store};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JobStreamSummary {
    pub video_done: u64,
    pub video_total: u64,
    pub audio_done: u64,
    pub audio_total: u64,
}

impl Store {
    pub fn update_job_title(&self, job_id: &str, title: &str) -> Result<(), StoreError> {
        let now = now_unix_ms();
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "UPDATE jobs SET title = ?2, updated_at = ?3 WHERE id = ?1",
            params![job_id, title, now],
        )?;
        if affected == 0 {
            return Err(StoreError::NotFound(format!("job {job_id}")));
        }
        Ok(())
    }

    pub fn update_job_title_and_path(
        &self,
        job_id: &str,
        title: &str,
        output_path: &str,
    ) -> Result<(), StoreError> {
        let now = now_unix_ms();
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "UPDATE jobs SET title = ?2, output_path = ?3, updated_at = ?4 WHERE id = ?1",
            params![job_id, title, output_path, now],
        )?;
        if affected == 0 {
            return Err(StoreError::NotFound(format!("job {job_id}")));
        }
        Ok(())
    }

    pub fn list_stream_summaries_for_jobs(
        &self,
        job_ids: &[String],
    ) -> Result<HashMap<String, JobStreamSummary>, StoreError> {
        if job_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let placeholders = (1..=job_ids.len())
            .map(|idx| format!("?{idx}"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT job_id, kind, COALESCE(SUM(done_segments), 0), COALESCE(SUM(total_segments), 0)
             FROM job_streams
             WHERE job_id IN ({placeholders})
             GROUP BY job_id, kind"
        );
        let values: Vec<SqlValue> = job_ids
            .iter()
            .map(|id| SqlValue::Text(id.clone()))
            .collect();

        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(values), |row| {
            let job_id: String = row.get(0)?;
            let kind_raw: String = row.get(1)?;
            let done: i64 = row.get(2)?;
            let total: i64 = row.get(3)?;
            Ok((job_id, kind_raw, i64_to_u64(done), i64_to_u64(total)))
        })?;

        let mut map: HashMap<String, JobStreamSummary> = HashMap::new();
        for item in rows {
            let (job_id, kind_raw, done, total) = item?;
            let Ok(kind) = kind_raw.parse::<StreamKind>() else {
                continue;
            };
            let entry = map.entry(job_id).or_default();
            match kind {
                StreamKind::Video => {
                    entry.video_done = entry.video_done.saturating_add(done);
                    entry.video_total = entry.video_total.saturating_add(total);
                }
                StreamKind::Audio | StreamKind::Subtitle => {
                    entry.audio_done = entry.audio_done.saturating_add(done);
                    entry.audio_total = entry.audio_total.saturating_add(total);
                }
            }
        }
        Ok(map)
    }
}
