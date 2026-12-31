use rusqlite::{params, OptionalExtension, TransactionBehavior};

use crate::bridge_inbox::{
    row_to_bridge_record, BridgeInboxRecord, BridgeInboxResultKind, BridgeJobCommit,
    BridgeJobCommitOutcome, INBOX_COLS,
};
use crate::error::StoreError;
use crate::jobs::{insert_job_row, Store};

impl Store {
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
