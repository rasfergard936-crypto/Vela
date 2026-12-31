mod housekeeping;

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use uuid::Uuid;
use vela_core::bridge::{
    redact_sensitive_log_text, redact_url_for_log, BridgeAction, BRIDGE_WAKEUP_ARG,
};
use vela_core::url::SafeHttpUrl;
use vela_engine::bridge_resolver::BridgeResolveInput;
use vela_engine::catalog_resolver::resolve_bridge_catalog;
use vela_engine::error::EngineError;
use vela_engine::http_client::HttpClientConfig;
use vela_engine::pipeline::JobProgressEvent;
use vela_store::{BridgeInboxRecord, BridgeInboxResultKind, Store};

use crate::job_runner::{create_and_spawn_job, BRIDGE_CLAIM_EXPIRED_MSG};
use crate::settings::{load_app_settings, media_preferences_from_settings};
use crate::state::{AppState, ResolvedEntry, ResolvedMediaDto};

pub use housekeeping::{
    classify_bridge_resolve_error, evict_stale_bridge_previews, has_sensitive_bridge_headers,
    now_unix_ms, run_bridge_housekeeping, spawn_bridge_housekeeping_task, BridgeErrorDisposition,
    BridgeHousekeepingStats, BRIDGE_CONSUMED_RETENTION_MS, BRIDGE_HOUSEKEEPING_INTERVAL_SECS,
    BRIDGE_PREVIEW_MAX_AGE_MS, BRIDGE_RESOLVE_LEASE_MS,
};
use housekeeping::{remaining_preview_lease_ms, BRIDGE_LEASE_RENEW_INTERVAL_MS};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeDrmWarningDto {
    pub title: String,
    pub source_url: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BridgeConsumeBatchDto {
    pub ready_items: Vec<ResolvedMediaDto>,
    pub started_jobs: Vec<JobProgressEvent>,
    pub drm_warnings: Vec<BridgeDrmWarningDto>,
    pub errors: Vec<String>,
}

impl BridgeConsumeBatchDto {
    pub fn is_empty(&self) -> bool {
        self.ready_items.is_empty()
            && self.started_jobs.is_empty()
            && self.drm_warnings.is_empty()
            && self.errors.is_empty()
    }
}

pub fn has_bridge_wakeup_arg(argv: &[String]) -> bool {
    argv.iter().any(|arg| arg == BRIDGE_WAKEUP_ARG)
}

pub fn build_bridge_resolve_input(record: &BridgeInboxRecord) -> BridgeResolveInput {
    let headers: Vec<(String, String)> =
        serde_json::from_str(&record.headers_json).unwrap_or_default();
    let subtitles = serde_json::from_str(&record.subtitles_json).unwrap_or_default();
    BridgeResolveInput {
        source_url: record.source_url.clone(),
        base_url: record.base_url.clone(),
        title: Some(record.title.clone()),
        headers,
        manifest_body: record.manifest_body.clone(),
        is_drm: record.is_drm,
        drm_reason: record.drm_reason.clone(),
        subtitles,
    }
}

pub fn build_drm_warning(record: &BridgeInboxRecord, detail: Option<&str>) -> BridgeDrmWarningDto {
    let raw_reason = detail
        .or(record.drm_reason.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("İçerik şifreli olduğu için indirilemez.");
    BridgeDrmWarningDto {
        title: record.title.clone(),
        source_url: record.source_url.clone(),
        reason: format!("DRM Korumalı: {raw_reason}"),
    }
}

fn spawn_claim_renewer(
    store: Arc<Store>,
    inbox_id: String,
    claim_token: String,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker =
            tokio::time::interval(Duration::from_millis(BRIDGE_LEASE_RENEW_INTERVAL_MS));
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let ok = store
                .renew_bridge_claim(
                    &inbox_id,
                    &claim_token,
                    BRIDGE_RESOLVE_LEASE_MS,
                    now_unix_ms(),
                )
                .unwrap_or(false);
            if !ok {
                break;
            }
        }
    })
}

pub async fn process_pending_bridge_items(
    app: &AppHandle,
    state: &AppState,
) -> BridgeConsumeBatchDto {
    let mut batch = BridgeConsumeBatchDto::default();
    let _ = run_bridge_housekeeping(&state.store, now_unix_ms());
    let _ = evict_stale_bridge_previews(state).await;

    let settings = load_app_settings(&state.store, &state.default_output_dir);
    let prefs = media_preferences_from_settings(&settings);
    let mut deferred_releases: Vec<(String, String)> = Vec::new();

    loop {
        let claim_token = Uuid::new_v4().to_string();
        let claimed = match state.store.claim_next_pending_bridge_item(
            &claim_token,
            BRIDGE_RESOLVE_LEASE_MS,
            now_unix_ms(),
        ) {
            Ok(Some(rec)) => rec,
            Ok(None) => break,
            Err(err) => {
                tracing::warn!(error = %err, "failed to claim pending bridge_inbox item");
                batch
                    .errors
                    .push(format!("Köprü gelen kutusu okunamadı: {err}"));
                break;
            }
        };

        let safe_source_url = redact_url_for_log(&claimed.source_url);
        if claimed.is_drm {
            tracing::warn!(
                inbox_id = %claimed.id,
                source_url = %safe_source_url,
                "blocked DRM-flagged bridge media before download"
            );
            let _ = state.store.complete_bridge_item_without_job(
                &claimed.id,
                Some(&claim_token),
                now_unix_ms(),
                BridgeInboxResultKind::DrmBlocked,
            );
            batch.drm_warnings.push(build_drm_warning(&claimed, None));
            continue;
        }

        if let Some(msg) = check_private_network_block(&claimed, &safe_source_url) {
            let _ = state.store.complete_bridge_item_without_job(
                &claimed.id,
                Some(&claim_token),
                now_unix_ms(),
                BridgeInboxResultKind::PermanentError,
            );
            batch.errors.push(msg);
            continue;
        }

        let renew_task = spawn_claim_renewer(
            Arc::clone(&state.store),
            claimed.id.clone(),
            claim_token.clone(),
        );
        let resolve_res = resolve_bridge_catalog(
            build_bridge_resolve_input(&claimed),
            &state.tools,
            &state.process_job,
            HttpClientConfig::production(),
            settings.default_format_profile,
            &prefs,
        )
        .await;
        renew_task.abort();

        let bundle = match resolve_res {
            Ok(b) => b,
            Err(err) => {
                handle_bridge_resolve_error(
                    state,
                    &claimed,
                    &claim_token,
                    &safe_source_url,
                    err,
                    &mut batch,
                    &mut deferred_releases,
                );
                continue;
            }
        };

        let requires_recapture =
            claimed.manifest_body.is_some() || has_sensitive_bridge_headers(&claimed.headers_json);
        let entry = ResolvedEntry {
            source_url: claimed.source_url.clone(),
            catalog: bundle.catalog,
            selection: bundle.selection,
            media: bundle.media,
            bridge_inbox_id: Some(claimed.id.clone()),
            bridge_claim_token: Some(claim_token.clone()),
            requires_recapture_before_checkpoint: requires_recapture,
        };

        match claimed.action {
            BridgeAction::Preview => {
                enqueue_preview_entry(
                    state,
                    &claimed,
                    &claim_token,
                    entry,
                    &settings.download_dir,
                    &mut batch,
                )
                .await;
            }
            BridgeAction::Download => {
                match create_and_spawn_job(app.clone(), state, entry.clone()).await {
                    Ok((_, initial_ev)) => {
                        batch.started_jobs.push(initial_ev);
                    }
                    Err(err) => {
                        if err == BRIDGE_CLAIM_EXPIRED_MSG {
                            batch.errors.push(err);
                        } else {
                            enqueue_preview_entry(
                                state,
                                &claimed,
                                &claim_token,
                                entry,
                                &settings.download_dir,
                                &mut batch,
                            )
                            .await;
                            batch.errors.push(err);
                        }
                    }
                }
            }
        }
    }

    for (inbox_id, claim_token) in deferred_releases {
        let _ = state.store.release_bridge_claim(&inbox_id, &claim_token);
    }

    batch
}

fn check_private_network_block(
    record: &BridgeInboxRecord,
    safe_source_url: &str,
) -> Option<String> {
    if let Ok(parsed_src) = SafeHttpUrl::parse(&record.source_url) {
        if let Err(err) = parsed_src.ensure_public_network() {
            let safe_err = redact_sensitive_log_text(&err.to_string());
            tracing::warn!(
                inbox_id = %record.id,
                source_url = %safe_source_url,
                error = %safe_err,
                "blocked private/local bridge source URL"
            );
            return Some(
                "Kalıcı engel: Yerel veya özel ağ adresleri güvenlik nedeniyle engellendi."
                    .to_string(),
            );
        }
    }
    if let Some(ref base_raw) = record.base_url {
        if let Ok(parsed_base) = SafeHttpUrl::parse(base_raw) {
            if let Err(err) = parsed_base.ensure_public_network() {
                let safe_base = redact_url_for_log(base_raw);
                let safe_err = redact_sensitive_log_text(&err.to_string());
                tracing::warn!(
                    inbox_id = %record.id,
                    base_url = %safe_base,
                    error = %safe_err,
                    "blocked private/local bridge base URL"
                );
                return Some(
                    "Kalıcı engel: Yerel veya özel ağ adresleri güvenlik nedeniyle engellendi."
                        .to_string(),
                );
            }
        }
    }
    None
}

fn handle_bridge_resolve_error(
    state: &AppState,
    record: &BridgeInboxRecord,
    claim_token: &str,
    safe_source_url: &str,
    err: EngineError,
    batch: &mut BridgeConsumeBatchDto,
    deferred_releases: &mut Vec<(String, String)>,
) {
    let safe_err = redact_sensitive_log_text(&err.to_string());
    match classify_bridge_resolve_error(&err) {
        BridgeErrorDisposition::DrmBlocked => {
            tracing::warn!(
                inbox_id = %record.id,
                source_url = %safe_source_url,
                reason = %safe_err,
                "blocked DRM-protected bridge stream"
            );
            let _ = state.store.complete_bridge_item_without_job(
                &record.id,
                Some(claim_token),
                now_unix_ms(),
                BridgeInboxResultKind::DrmBlocked,
            );
            batch
                .drm_warnings
                .push(build_drm_warning(record, Some(&safe_err)));
        }
        BridgeErrorDisposition::Expired => {
            tracing::warn!(
                inbox_id = %record.id,
                source_url = %safe_source_url,
                error = %safe_err,
                "bridge media link expired"
            );
            let _ = state.store.complete_bridge_item_without_job(
                &record.id,
                Some(claim_token),
                now_unix_ms(),
                BridgeInboxResultKind::Expired,
            );
            batch.errors.push(format!(
                "Süre aşımı: {} bağlantısının oturumu doldu. Lütfen videoyu tarayıcıdan yeniden gönderin.",
                record.title
            ));
        }
        BridgeErrorDisposition::Retryable => {
            tracing::warn!(
                inbox_id = %record.id,
                source_url = %safe_source_url,
                error = %safe_err,
                "retryable error while resolving bridge media; keeping pending"
            );
            deferred_releases.push((record.id.clone(), claim_token.to_string()));
            batch.errors.push(format!(
                "Geçici ağ hatası: {} şu an çözümlenemedi, daha sonra yeniden denenecek.",
                record.title
            ));
        }
        BridgeErrorDisposition::PermanentError => {
            tracing::warn!(
                inbox_id = %record.id,
                source_url = %safe_source_url,
                error = %safe_err,
                "permanent error while resolving bridge media"
            );
            let _ = state.store.complete_bridge_item_without_job(
                &record.id,
                Some(claim_token),
                now_unix_ms(),
                BridgeInboxResultKind::PermanentError,
            );
            batch.errors.push(format!(
                "Kalıcı engel: {} çözümlenemedi: {}",
                record.title, safe_err
            ));
        }
    }
}

async fn enqueue_preview_entry(
    state: &AppState,
    record: &BridgeInboxRecord,
    claim_token: &str,
    entry: ResolvedEntry,
    download_dir: &str,
    batch: &mut BridgeConsumeBatchDto,
) {
    let now_ms = now_unix_ms();
    let Some(lease_ms) = remaining_preview_lease_ms(record, now_ms) else {
        let _ = state.store.complete_bridge_item_without_job(
            &record.id,
            Some(claim_token),
            now_ms,
            BridgeInboxResultKind::Expired,
        );
        batch.errors.push(format!(
            "Süre aşımı: {} önizlemesinin süresi doldu. Lütfen videoyu tarayıcıdan yeniden gönderin.",
            record.title
        ));
        return;
    };
    let renewed = state
        .store
        .renew_bridge_claim(&record.id, claim_token, lease_ms, now_ms)
        .unwrap_or(false);
    if !renewed {
        return;
    }

    let token = record.id.clone();
    let dto = ResolvedMediaDto::from_entry(token.clone(), &entry, download_dir.to_string());
    let mut cache = state.resolved_cache.lock().await;
    if let std::collections::hash_map::Entry::Vacant(slot) = cache.entry(token) {
        slot.insert(entry);
        batch.ready_items.push(dto);
    }
}

pub fn spawn_bridge_wakeup_drain(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        let batch = process_pending_bridge_items(&app, &state).await;
        if !batch.is_empty() {
            if let Err(err) = app.emit("vela://bridge-batch", batch) {
                tracing::warn!(error = %err, "failed to emit bridge-batch event");
            }
        }
    });
}
