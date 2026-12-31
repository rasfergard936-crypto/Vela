use std::str::FromStr;

use rusqlite::{params, OptionalExtension, Row, TransactionBehavior};
use serde::{Deserialize, Serialize};
use vela_core::bridge::BridgeAction;
use vela_core::error::CoreError;

use crate::error::StoreError;
use crate::jobs::{insert_job_row, now_unix_ms, Store};
use crate::models::NewJobRecord;

const INBOX_COLS: &str = "id, source_url, base_url, page_url, title, headers_json,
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

    /// Atomically claims the oldest unclaimed or expired-lease pending bridge item.
    pub fn claim_next_pending_bridge_item(
        &self,
        claim_token: &str,
        lease_ms: i64,
        now_ms: i64,
    ) -> Result<Option<BridgeInboxRecord>, StoreError> {
        let expires_at = now_ms.saturating_add(lease_ms.max(1));
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let candidate = tx
            .query_row(
                &format!(
                    "SELECT {INBOX_COLS} FROM bridge_inbox
                     WHERE status = 'pending'
                       AND (claim_token IS NULL OR claim_expires_at IS NULL OR claim_expires_at <= ?1)
                     ORDER BY created_at ASC, rowid ASC
                     LIMIT 1"
                ),
                params![now_ms],
                row_to_bridge_record,
            )
            .optional()?;
        let Some(mut rec) = candidate else {
            return Ok(None);
        };
        let affected = tx.execute(
            "UPDATE bridge_inbox
             SET claim_token = ?2, claim_expires_at = ?3
             WHERE id = ?1
               AND status = 'pending'
               AND (claim_token IS NULL OR claim_expires_at IS NULL OR claim_expires_at <= ?4)",
            params![rec.id, claim_token, expires_at, now_ms],
        )?;
        if affected != 1 {
            return Ok(None);
        }
        tx.commit()?;
        rec.claim_token = Some(claim_token.to_string());
        rec.claim_expires_at = Some(expires_at);
        Ok(Some(rec))
    }

    pub fn renew_bridge_claim(
        &self,
        inbox_id: &str,
        claim_token: &str,
        lease_ms: i64,
        now_ms: i64,
    ) -> Result<bool, StoreError> {
        let expires_at = now_ms.saturating_add(lease_ms.max(1));
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "UPDATE bridge_inbox
             SET claim_expires_at = ?3
             WHERE id = ?1
               AND status = 'pending'
               AND claim_token = ?2
               AND claim_expires_at > ?4",
            params![inbox_id, claim_token, expires_at, now_ms],
        )?;
        Ok(affected == 1)
    }

    pub fn release_bridge_claim(
        &self,
        inbox_id: &str,
        claim_token: &str,
    ) -> Result<bool, StoreError> {
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "UPDATE bridge_inbox
             SET claim_token = NULL, claim_expires_at = NULL
             WHERE id = ?1 AND status = 'pending' AND claim_token = ?2",
            params![inbox_id, claim_token],
        )?;
        Ok(affected == 1)
    }

    /// Releases in-memory preview claims on primary startup so undecided previews reappear once.
    pub fn release_all_pending_preview_claims(&self) -> Result<u64, StoreError> {
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "UPDATE bridge_inbox
             SET claim_token = NULL, claim_expires_at = NULL
             WHERE status = 'pending' AND action = 'preview' AND claim_token IS NOT NULL",
            [],
        )?;
        Ok(affected as u64)
    }

    /// Releases all pending claims on primary startup after confirming no other app instance runs.
    pub fn release_all_pending_bridge_claims(&self) -> Result<u64, StoreError> {
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "UPDATE bridge_inbox
             SET claim_token = NULL, claim_expires_at = NULL
             WHERE status = 'pending' AND claim_token IS NOT NULL",
            [],
        )?;
        Ok(affected as u64)
    }

    /// Atomically closes the claimed inbox item (scrubbing secrets) and inserts the single linked job.
    pub fn consume_bridge_item_and_insert_job(
        &self,
        commit: BridgeJobCommit<'_>,
    ) -> Result<BridgeJobCommitOutcome, StoreError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let affected = tx.execute(
            "UPDATE bridge_inbox
             SET status = 'consumed',
                 consumed_at = ?3,
                 claim_token = NULL,
                 claim_expires_at = NULL,
                 headers_json = '[]',
                 manifest_body = NULL,
                 result_kind = ?4,
                 job_id = ?5
             WHERE id = ?1
               AND status = 'pending'
               AND claim_token = ?2
               AND claim_expires_at > ?3",
            params![
                commit.inbox_id,
                commit.claim_token,
                commit.now_ms,
                BridgeInboxResultKind::Started.as_str(),
                commit.job.id,
            ],
        )?;
        if affected != 1 {
            let existing_job: Option<String> = tx
                .query_row(
                    "SELECT job_id FROM bridge_inbox WHERE id = ?1",
                    params![commit.inbox_id],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            return Ok(match existing_job {
                Some(job_id) => BridgeJobCommitOutcome::AlreadyCreated(job_id),
                None => BridgeJobCommitOutcome::StaleClaim,
            });
        }
        insert_job_row(
            &tx,
            commit.job,
            commit.selection_json,
            Some(commit.inbox_id),
            commit.now_ms,
        )?;
        tx.commit()?;
        Ok(BridgeJobCommitOutcome::Created)
    }

    pub fn complete_bridge_item_without_job(
        &self,
        inbox_id: &str,
        claim_token: Option<&str>,
        now_ms: i64,
        result_kind: BridgeInboxResultKind,
    ) -> Result<bool, StoreError> {
        let conn = self.lock_conn()?;
        let affected = match claim_token {
            Some(tok) => conn.execute(
                "UPDATE bridge_inbox
                 SET status = 'consumed',
                     consumed_at = ?3,
                     claim_token = NULL,
                     claim_expires_at = NULL,
                     headers_json = '[]',
                     manifest_body = NULL,
                     result_kind = ?4
                 WHERE id = ?1
                   AND status = 'pending'
                   AND claim_token = ?2
                   AND claim_expires_at > ?3",
                params![inbox_id, tok, now_ms, result_kind.as_str()],
            )?,
            None => conn.execute(
                "UPDATE bridge_inbox
                 SET status = 'consumed',
                     consumed_at = ?2,
                     claim_token = NULL,
                     claim_expires_at = NULL,
                     headers_json = '[]',
                     manifest_body = NULL,
                     result_kind = ?3
                 WHERE id = ?1 AND status = 'pending'",
                params![inbox_id, now_ms, result_kind.as_str()],
            )?,
        };
        Ok(affected == 1)
    }

    pub fn expire_stale_pending_bridge_items(
        &self,
        older_than_ms: i64,
        now_ms: i64,
    ) -> Result<u64, StoreError> {
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "UPDATE bridge_inbox
             SET status = 'consumed',
                 consumed_at = ?2,
                 claim_token = NULL,
                 claim_expires_at = NULL,
                 headers_json = '[]',
                 manifest_body = NULL,
                 result_kind = ?3
             WHERE status = 'pending' AND created_at < ?1",
            params![
                older_than_ms,
                now_ms,
                BridgeInboxResultKind::Expired.as_str()
            ],
        )?;
        Ok(affected as u64)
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

    pub fn mark_bridge_item_consumed(&self, id: &str) -> Result<(), StoreError> {
        let now = now_unix_ms();
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "UPDATE bridge_inbox
             SET status = 'consumed',
                 consumed_at = ?2,
                 claim_token = NULL,
                 claim_expires_at = NULL,
                 headers_json = '[]',
                 manifest_body = NULL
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

fn row_to_bridge_record(row: &Row<'_>) -> rusqlite::Result<BridgeInboxRecord> {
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
