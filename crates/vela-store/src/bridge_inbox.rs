use std::str::FromStr;

use rusqlite::{params, Row, TransactionBehavior};
use serde::{Deserialize, Serialize};
use vela_core::bridge::BridgeAction;
use vela_core::error::CoreError;

use crate::error::StoreError;
use crate::jobs::{now_unix_ms, Store};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeInboxStatus {
    Pending,
    Consumed,
}

impl BridgeInboxStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Consumed => "consumed",
        }
    }
}

impl FromStr for BridgeInboxStatus {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pending" => Ok(Self::Pending),
            "consumed" => Ok(Self::Consumed),
            other => Err(CoreError::InvalidStateData(format!(
                "unknown bridge inbox status: {other}"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewBridgeInboxItem {
    pub id: String,
    pub source_url: String,
    pub base_url: Option<String>,
    pub page_url: Option<String>,
    pub title: String,
    pub headers_json: String,
    pub subtitles_json: String,
    pub manifest_body: Option<String>,
    pub is_drm: bool,
    pub drm_reason: Option<String>,
    pub action: BridgeAction,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeInboxRecord {
    pub id: String,
    pub source_url: String,
    pub base_url: Option<String>,
    pub page_url: Option<String>,
    pub title: String,
    pub headers_json: String,
    pub subtitles_json: String,
    pub manifest_body: Option<String>,
    pub is_drm: bool,
    pub drm_reason: Option<String>,
    pub action: BridgeAction,
    pub status: BridgeInboxStatus,
    pub created_at: i64,
    pub consumed_at: Option<i64>,
}

impl Store {
    pub fn enqueue_bridge_item(&self, item: &NewBridgeInboxItem) -> Result<(), StoreError> {
        let now = now_unix_ms();
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO bridge_inbox (
                id, source_url, base_url, page_url, title, headers_json, subtitles_json,
                manifest_body, is_drm, drm_reason, action, status, created_at, consumed_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'pending', ?12, NULL)",
            params![
                item.id,
                item.source_url,
                item.base_url,
                item.page_url,
                item.title,
                item.headers_json,
                item.subtitles_json,
                item.manifest_body,
                i64::from(item.is_drm),
                item.drm_reason,
                item.action.as_str(),
                now,
            ],
        )?;
        Ok(())
    }

    pub fn list_pending_bridge_items(&self) -> Result<Vec<BridgeInboxRecord>, StoreError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, source_url, base_url, page_url, title, headers_json,
                    manifest_body, is_drm, drm_reason, action, status, created_at, consumed_at,
                    subtitles_json
             FROM bridge_inbox
             WHERE status = 'pending'
             ORDER BY created_at ASC, rowid ASC",
        )?;
        let rows = stmt.query_map([], row_to_bridge_record)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn consume_pending_bridge_items(&self) -> Result<Vec<BridgeInboxRecord>, StoreError> {
        let now = now_unix_ms();
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let mut records = {
            let mut stmt = tx.prepare(
                "SELECT id, source_url, base_url, page_url, title, headers_json,
                        manifest_body, is_drm, drm_reason, action, status, created_at, consumed_at,
                        subtitles_json
                 FROM bridge_inbox
                 WHERE status = 'pending'
                 ORDER BY created_at ASC, rowid ASC",
            )?;
            let rows = stmt.query_map([], row_to_bridge_record)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            out
        };

        if !records.is_empty() {
            let mut update = tx.prepare(
                "UPDATE bridge_inbox
                 SET status = 'consumed', consumed_at = ?2, headers_json = '[]'
                 WHERE id = ?1 AND status = 'pending'",
            )?;
            for rec in &mut records {
                update.execute(params![rec.id, now])?;
                rec.status = BridgeInboxStatus::Consumed;
                rec.consumed_at = Some(now);
            }
        }

        tx.commit()?;
        Ok(records)
    }

    pub fn mark_bridge_item_consumed(&self, id: &str) -> Result<(), StoreError> {
        let now = now_unix_ms();
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "UPDATE bridge_inbox
             SET status = 'consumed', consumed_at = ?2, headers_json = '[]'
             WHERE id = ?1",
            params![id, now],
        )?;
        if affected == 0 {
            return Err(StoreError::NotFound(format!("bridge_inbox {id}")));
        }
        Ok(())
    }

    pub fn purge_old_consumed_bridge_items(&self, older_than_ms: i64) -> Result<u64, StoreError> {
        let conn = self.lock_conn()?;
        let deleted = conn.execute(
            "DELETE FROM bridge_inbox
             WHERE status = 'consumed' AND COALESCE(consumed_at, created_at) < ?1",
            params![older_than_ms],
        )?;
        Ok(deleted as u64)
    }
}

fn row_to_bridge_record(row: &Row<'_>) -> rusqlite::Result<BridgeInboxRecord> {
    let is_drm_int: i64 = row.get(7)?;
    let action_raw: String = row.get(9)?;
    let status_raw: String = row.get(10)?;

    let action = action_raw.parse::<BridgeAction>().map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(9, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let status = status_raw.parse::<BridgeInboxStatus>().map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(10, rusqlite::types::Type::Text, Box::new(e))
    })?;

    Ok(BridgeInboxRecord {
        id: row.get(0)?,
        source_url: row.get(1)?,
        base_url: row.get(2)?,
        page_url: row.get(3)?,
        title: row.get(4)?,
        headers_json: row.get(5)?,
        subtitles_json: row.get(13)?,
        manifest_body: row.get(6)?,
        is_drm: is_drm_int != 0,
        drm_reason: row.get(8)?,
        action,
        status,
        created_at: row.get(11)?,
        consumed_at: row.get(12)?,
    })
}
