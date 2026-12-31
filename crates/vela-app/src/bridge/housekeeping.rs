use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tauri::{AppHandle, Manager};
use vela_core::error::CoreError;
use vela_engine::error::EngineError;
use vela_store::{BridgeInboxRecord, BridgeInboxStatus, Store};
use vela_tools::error::ToolError;

use crate::state::AppState;

pub const BRIDGE_RESOLVE_LEASE_MS: i64 = 30_000;
pub(crate) const BRIDGE_LEASE_RENEW_INTERVAL_MS: u64 = 10_000;
pub const BRIDGE_PREVIEW_MAX_AGE_MS: i64 = 30 * 60 * 1_000;
pub const BRIDGE_CONSUMED_RETENTION_MS: i64 = 24 * 60 * 60 * 1_000;
pub const BRIDGE_HOUSEKEEPING_INTERVAL_SECS: u64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeErrorDisposition {
    DrmBlocked,
    Expired,
    PermanentError,
    Retryable,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BridgeHousekeepingStats {
    pub expired_pending: u64,
    pub purged_consumed: u64,
}

pub fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

pub fn has_sensitive_bridge_headers(headers_json: &str) -> bool {
    let Ok(headers) = serde_json::from_str::<Vec<(String, String)>>(headers_json) else {
        return false;
    };
    headers.iter().any(|(name, _)| {
        let lower = name.trim().to_ascii_lowercase();
        lower == "authorization" || lower == "cookie" || lower.starts_with("x-")
    })
}

pub fn classify_bridge_resolve_error(err: &EngineError) -> BridgeErrorDisposition {
    match err {
        EngineError::Core(CoreError::DrmProtected(_))
        | EngineError::Tool(ToolError::DrmProtected(_)) => BridgeErrorDisposition::DrmBlocked,
        EngineError::HttpStatus {
            status: 401 | 403 | 410,
            ..
        } => BridgeErrorDisposition::Expired,
        EngineError::Http(_)
        | EngineError::RateLimitExhausted { .. }
        | EngineError::HttpStatus {
            status: 408 | 429 | 500..=599,
            ..
        }
        | EngineError::Tool(ToolError::Timeout { .. } | ToolError::ToolMissing(_)) => {
            BridgeErrorDisposition::Retryable
        }
        _ => BridgeErrorDisposition::PermanentError,
    }
}

pub fn run_bridge_housekeeping(store: &Store, now_ms: i64) -> BridgeHousekeepingStats {
    let pending_cutoff = now_ms.saturating_sub(BRIDGE_PREVIEW_MAX_AGE_MS);
    let consumed_cutoff = now_ms.saturating_sub(BRIDGE_CONSUMED_RETENTION_MS);
    let expired_pending = store
        .expire_stale_pending_bridge_items(pending_cutoff, now_ms)
        .unwrap_or(0);
    let purged_consumed = store
        .purge_old_consumed_bridge_items(consumed_cutoff)
        .unwrap_or(0);
    if expired_pending > 0 || purged_consumed > 0 {
        tracing::info!(
            expired_pending,
            purged_consumed,
            "completed bridge inbox housekeeping"
        );
    }
    BridgeHousekeepingStats {
        expired_pending,
        purged_consumed,
    }
}

pub async fn evict_stale_bridge_previews(state: &AppState) -> usize {
    let mut cache = state.resolved_cache.lock().await;
    let before = cache.len();
    cache.retain(|_, entry| {
        let Some(inbox_id) = entry.bridge_inbox_id.as_deref() else {
            return true;
        };
        state
            .store
            .get_bridge_item(inbox_id)
            .ok()
            .flatten()
            .is_some_and(|rec| {
                rec.status == BridgeInboxStatus::Pending
                    && rec.claim_token.as_deref() == entry.bridge_claim_token.as_deref()
            })
    });
    before.saturating_sub(cache.len())
}

pub(crate) fn remaining_preview_lease_ms(record: &BridgeInboxRecord, now_ms: i64) -> Option<i64> {
    let expires_at = record.created_at.saturating_add(BRIDGE_PREVIEW_MAX_AGE_MS);
    let remaining = expires_at.saturating_sub(now_ms);
    (remaining > 0).then_some(remaining)
}

pub fn spawn_bridge_housekeeping_task(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut ticker =
            tokio::time::interval(Duration::from_secs(BRIDGE_HOUSEKEEPING_INTERVAL_SECS));
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let state = app.state::<AppState>();
            let _ = run_bridge_housekeeping(&state.store, now_unix_ms());
            let _ = evict_stale_bridge_previews(&state).await;
        }
    });
}
