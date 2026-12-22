use rusqlite::{params, OptionalExtension, Row};
use serde_json::Value;
use vela_core::StreamKind;

use crate::error::StoreError;
use crate::jobs::{now_unix_ms, Store};
use crate::models::HostLimitRecord;

impl Store {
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
