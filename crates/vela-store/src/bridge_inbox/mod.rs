mod lease;

use std::str::FromStr;

use rusqlite::{params, OptionalExtension, Row, TransactionBehavior};
use serde::{Deserialize, Serialize};
use vela_core::bridge::BridgeAction;
use vela_core::error::CoreError;

use crate::error::StoreError;
use crate::jobs::{now_unix_ms, Store};
use crate::models::NewJobRecord;

pub(crate) const INBOX_COLS: &str = "id, source_url, base_url, page_url, title, headers_json,
    manifest_body, is_drm, drm_reason, action, status, created_at, consumed_at,
    subtitles_json, request_id, payload_hash, claim_token, claim_expires_at,
    result_kind, job_id";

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeInboxResultKind {
    Started,
    PreviewDismissed,
    DrmBlocked,
    PermanentError,
    Expired,
}

impl BridgeInboxResultKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::PreviewDismissed => "preview_dismissed",
            Self::DrmBlocked => "drm_blocked",
            Self::PermanentError => "permanent_error",
            Self::Expired => "expired",
        }
    }
}

impl FromStr for BridgeInboxResultKind {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "started" => Ok(Self::Started),
            "preview_dismissed" => Ok(Self::PreviewDismissed),
            "drm_blocked" => Ok(Self::DrmBlocked),
            "permanent_error" => Ok(Self::PermanentError),
            "expired" => Ok(Self::Expired),
            other => Err(CoreError::InvalidStateData(format!(
                "unknown bridge inbox result kind: {other}"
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
    pub request_id: Option<String>,
    pub payload_hash: Option<String>,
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
    pub request_id: Option<String>,
    pub payload_hash: Option<String>,
    pub claim_token: Option<String>,
    pub claim_expires_at: Option<i64>,
    pub result_kind: Option<BridgeInboxResultKind>,
    pub job_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdempotentEnqueueOutcome {
    Inserted,
    Existing(Box<BridgeInboxRecord>),
    Conflict,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeJobCommitOutcome {
    Created,
    AlreadyCreated(String),
    StaleClaim,
}

pub struct BridgeJobCommit<'a> {
    pub inbox_id: &'a str,
    pub claim_token: &'a str,
    pub now_ms: i64,
    pub job: &'a NewJobRecord,
    pub selection_json: Option<&'a str>,
}

impl Store {
    pub fn enqueue_bridge_item(&self, item: &NewBridgeInboxItem) -> Result<(), StoreError> {
        let now = now_unix_ms();
        let conn = self.lock_conn()?;
        insert_bridge_row(&conn, item, now)
    }

    pub fn enqueue_bridge_item_idempotent(
        &self,
        item: &NewBridgeInboxItem,
    ) -> Result<IdempotentEnqueueOutcome, StoreError> {
        let now = now_unix_ms();
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(ref req_id) = item.request_id {
            let existing = tx
                .query_row(
                    &format!("SELECT {INBOX_COLS} FROM bridge_inbox WHERE request_id = ?1"),
                    params![req_id],
                    row_to_bridge_record,
                )
                .optional()?;
            if let Some(rec) = existing {
                if rec.payload_hash == item.payload_hash {
                    return Ok(IdempotentEnqueueOutcome::Existing(Box::new(rec)));
                }
                return Ok(IdempotentEnqueueOutcome::Conflict);
            }
        }
        insert_bridge_row(&tx, item, now)?;
        tx.commit()?;
        Ok(IdempotentEnqueueOutcome::Inserted)
    }

    pub fn get_bridge_item(&self, id: &str) -> Result<Option<BridgeInboxRecord>, StoreError> {
        let conn = self.lock_conn()?;
        conn.query_row(
            &format!("SELECT {INBOX_COLS} FROM bridge_inbox WHERE id = ?1"),
            params![id],
            row_to_bridge_record,
        )
        .optional()
        .map_err(StoreError::from)
    }

    pub fn list_pending_bridge_items(&self) -> Result<Vec<BridgeInboxRecord>, StoreError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {INBOX_COLS} FROM bridge_inbox
             WHERE status = 'pending'
             ORDER BY created_at ASC, rowid ASC"
        ))?;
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
            let mut stmt = tx.prepare(&format!(
                "SELECT {INBOX_COLS} FROM bridge_inbox
                 WHERE status = 'pending'
                 ORDER BY created_at ASC, rowid ASC"
            ))?;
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
                 SET status = 'consumed',
                     consumed_at = ?2,
                     claim_token = NULL,
                     claim_expires_at = NULL,
                     headers_json = '[]',
                     manifest_body = NULL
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
}

fn insert_bridge_row(
    conn: &rusqlite::Connection,
    item: &NewBridgeInboxItem,
    now: i64,
) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO bridge_inbox (
            id, source_url, base_url, page_url, title, headers_json, subtitles_json,
            manifest_body, is_drm, drm_reason, action, status, created_at, consumed_at,
            request_id, payload_hash
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'pending', ?12, NULL, ?13, ?14)",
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
            item.request_id,
            item.payload_hash,
        ],
    )?;
    Ok(())
}

pub(crate) fn row_to_bridge_record(row: &Row<'_>) -> rusqlite::Result<BridgeInboxRecord> {
    let is_drm_int: i64 = row.get(7)?;
    let action_raw: String = row.get(9)?;
    let status_raw: String = row.get(10)?;
    let result_kind_raw: Option<String> = row.get(18)?;

    let action = action_raw.parse::<BridgeAction>().map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(9, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let status = status_raw.parse::<BridgeInboxStatus>().map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(10, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let result_kind = match result_kind_raw {
        Some(raw) => Some(raw.parse::<BridgeInboxResultKind>().map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(18, rusqlite::types::Type::Text, Box::new(e))
        })?),
        None => None,
    };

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
        request_id: row.get(14)?,
        payload_hash: row.get(15)?,
        claim_token: row.get(16)?,
        claim_expires_at: row.get(17)?,
        result_kind,
        job_id: row.get(19)?,
    })
}
