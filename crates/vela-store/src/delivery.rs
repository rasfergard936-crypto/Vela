use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use vela_core::error::ErrorCode;
use vela_core::state::{transition, JobEvent, JobState};

use crate::jobs::write_state;
use crate::{Store, StoreError};

/// Only verified files are allowed into the journal. A row belongs to a single job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingDelivery {
    pub job_id: String,
    pub staged_path: String,
    pub target_path: String,
    pub verified_bytes: u64,
    pub fingerprint: String,
    pub warning: Option<String>,
}

pub(crate) fn pending(conn: &Connection, id: &str) -> Result<Option<PendingDelivery>, StoreError> {
    Ok(conn
        .query_row(
            "SELECT staged_path, target_path, verified_bytes, fingerprint, warning
         FROM pending_deliveries WHERE job_id = ?1",
            [id],
            |row| {
                Ok(PendingDelivery {
                    job_id: id.into(),
                    staged_path: row.get(0)?,
                    target_path: row.get(1)?,
                    verified_bytes: row.get(2)?,
                    fingerprint: row.get(3)?,
                    warning: row.get(4)?,
                })
            },
        )
        .optional()?)
}

fn stale() -> StoreError {
    StoreError::InvalidData("Teslim kaydı değişmiş veya iş doğrulama aşamasında değil.".into())
}

impl Store {
    pub fn pending_delivery(&self, id: &str) -> Result<Option<PendingDelivery>, StoreError> {
        pending(&*self.lock_conn()?, id)
    }

    pub fn begin_delivery(&self, d: &PendingDelivery) -> Result<(), StoreError> {
        let n = self.lock_conn()?.execute(
            "INSERT INTO pending_deliveries
                (job_id, staged_path, target_path, verified_bytes, fingerprint, warning)
             SELECT id, ?2, ?3, ?4, ?5, ?6 FROM jobs WHERE id = ?1 AND state = 'verifying'",
            params![
                d.job_id,
                d.staged_path,
                d.target_path,
                d.verified_bytes,
                d.fingerprint,
                d.warning
            ],
        )?;
        if n != 1 {
            return Err(stale());
        }
        Ok(())
    }

    // Compare the whole previous record inside the write transaction. A stale caller
    // cannot close a different candidate or replace a later subtitle result.
    fn change_delivery<T>(
        &self,
        d: &PendingDelivery,
        action: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if pending(&tx, &d.job_id)?.as_ref() != Some(d)
            || !tx
                .prepare("SELECT 1 FROM jobs WHERE id = ?1 AND state = 'verifying'")?
                .exists([&d.job_id])?
        {
            return Err(stale());
        }
        let result = action(&tx)?;
        tx.commit()?;
        Ok(result)
    }

    pub fn retarget_delivery(
        &self,
        d: &mut PendingDelivery,
        target: String,
    ) -> Result<(), StoreError> {
        self.change_delivery(d, |tx| {
            let n = tx.execute(
                "UPDATE pending_deliveries SET target_path = ?2 WHERE job_id = ?1",
                params![d.job_id, target],
            )?;
            if n != 1 {
                return Err(stale());
            }
            Ok(())
        })?;
        d.target_path = target;
        Ok(())
    }

    pub fn record_subtitle_result(
        &self,
        d: &mut PendingDelivery,
        warning: Option<String>,
    ) -> Result<(), StoreError> {
        if warning != d.warning {
            self.change_delivery(d, |tx| {
                let n = tx.execute(
                    "UPDATE pending_deliveries SET warning = ?2 WHERE job_id = ?1",
                    params![d.job_id, warning],
                )?;
                if n != 1 {
                    return Err(stale());
                }
                Ok(())
            })?;
            d.warning = warning;
        }
        Ok(())
    }

    /// Use only before a successful move, e.g. when the user cancels.
    pub fn abandon_delivery(&self, d: &PendingDelivery) -> Result<(), StoreError> {
        self.change_delivery(d, |tx| remove_pending(tx, d))
    }

    pub fn complete_delivery(&self, d: &PendingDelivery) -> Result<JobState, StoreError> {
        let completed = transition(
            JobState::Verifying,
            JobEvent::VerifyCompleted {
                output_path: d.target_path.clone().into(),
                total_bytes: d.verified_bytes,
            },
        )?;
        self.change_delivery(d, |tx| {
            remove_pending(tx, d)?;
            write_state(
                tx,
                &d.job_id,
                &completed,
                d.verified_bytes,
                d.verified_bytes,
                100.0,
                d.warning.as_deref(),
            )?;
            Ok(completed)
        })
    }

    pub fn hold_delivery(&self, d: &PendingDelivery, message: String) -> Result<(), StoreError> {
        let failed = transition(
            JobState::Verifying,
            JobEvent::Fail {
                code: ErrorCode::IntegrityMismatch,
                user_message: message,
            },
        )?;
        self.change_delivery(d, |tx| {
            write_state(
                tx,
                &d.job_id,
                &failed,
                d.verified_bytes,
                d.verified_bytes,
                99.5,
                None,
            )
        })
    }
}

fn remove_pending(tx: &rusqlite::Transaction<'_>, d: &PendingDelivery) -> Result<(), StoreError> {
    if tx.execute(
        "DELETE FROM pending_deliveries WHERE job_id = ?1",
        [&d.job_id],
    )? != 1
    {
        return Err(stale());
    }
    Ok(())
}
