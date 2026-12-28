use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use uuid::Uuid;
use vela_core::bridge::{BridgeAction, BRIDGE_WAKEUP_ARG};
use vela_core::error::CoreError;
use vela_core::url::SafeHttpUrl;
use vela_engine::bridge_resolver::BridgeResolveInput;
use vela_engine::catalog_resolver::resolve_bridge_catalog;
use vela_engine::error::EngineError;
use vela_engine::http_client::HttpClientConfig;
use vela_engine::pipeline::JobProgressEvent;
use vela_store::BridgeInboxRecord;

use crate::job_runner::create_and_spawn_job;
use crate::settings::{load_app_settings, media_preferences_from_settings};
use crate::state::{AppState, ResolvedEntry, ResolvedMediaDto};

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

pub async fn process_pending_bridge_items(
    app: &AppHandle,
    state: &AppState,
) -> BridgeConsumeBatchDto {
    let mut batch = BridgeConsumeBatchDto::default();
    let records = match state.store.consume_pending_bridge_items() {
        Ok(items) => items,
        Err(err) => {
            tracing::warn!(error = %err, "failed to consume bridge_inbox");
            batch
                .errors
                .push(format!("Köprü gelen kutusu okunamadı: {err}"));
            return batch;
        }
    };

    if records.is_empty() {
        return batch;
    }

    let settings = load_app_settings(&state.store, &state.default_output_dir);
    let prefs = media_preferences_from_settings(&settings);
    for record in records {
        if record.is_drm {
            tracing::warn!(
                inbox_id = %record.id,
                source_url = %record.source_url,
                "blocked DRM-flagged bridge media before download"
            );
            batch.drm_warnings.push(build_drm_warning(&record, None));
            continue;
        }

        if let Ok(parsed_src) = SafeHttpUrl::parse(&record.source_url) {
            if let Err(err) = parsed_src.ensure_public_network() {
                tracing::warn!(inbox_id = %record.id, source_url = %record.source_url, error = %err, "blocked private/local bridge source URL");
                batch.errors.push(
                    "Yerel veya özel ağ adresleri güvenlik nedeniyle engellendi.".to_string(),
                );
                continue;
            }
        }
        if let Some(ref base_raw) = record.base_url {
            if let Ok(parsed_base) = SafeHttpUrl::parse(base_raw) {
                if let Err(err) = parsed_base.ensure_public_network() {
                    tracing::warn!(inbox_id = %record.id, base_url = %base_raw, error = %err, "blocked private/local bridge base URL");
                    batch.errors.push(
                        "Yerel veya özel ağ adresleri güvenlik nedeniyle engellendi.".to_string(),
                    );
                    continue;
                }
            }
        }

        let resolve_res = resolve_bridge_catalog(
            build_bridge_resolve_input(&record),
            &state.tools,
            &state.process_job,
            HttpClientConfig::production(),
            settings.default_format_profile,
            &prefs,
        )
        .await;

        let bundle = match resolve_res {
            Ok(b) => b,
            Err(EngineError::Core(CoreError::DrmProtected(reason)))
            | Err(EngineError::Tool(vela_tools::error::ToolError::DrmProtected(reason))) => {
                tracing::warn!(
                    inbox_id = %record.id,
                    source_url = %record.source_url,
                    reason = %reason,
                    "blocked DRM-protected bridge stream"
                );
                batch
                    .drm_warnings
                    .push(build_drm_warning(&record, Some(&reason)));
                continue;
            }
            Err(err) => {
                tracing::warn!(
                    inbox_id = %record.id,
                    source_url = %record.source_url,
                    error = %err,
                    "failed to resolve bridge media"
                );
                batch
                    .errors
                    .push(format!("{} çözümlenemedi: {err}", record.title));
                continue;
            }
        };

        let entry = ResolvedEntry {
            source_url: record.source_url.clone(),
            catalog: bundle.catalog,
            selection: bundle.selection,
            media: bundle.media,
        };

        match record.action {
            BridgeAction::Preview => {
                let token = Uuid::new_v4().to_string();
                let dto = ResolvedMediaDto::from_entry(
                    token.clone(),
                    &entry,
                    settings.download_dir.clone(),
                );
                state.resolved_cache.lock().await.insert(token, entry);
                batch.ready_items.push(dto);
            }
            BridgeAction::Download => {
                match create_and_spawn_job(app.clone(), state, entry.clone()).await {
                    Ok((_, initial_ev)) => {
                        batch.started_jobs.push(initial_ev);
                    }
                    Err(err) => {
                        let token = Uuid::new_v4().to_string();
                        let dto = ResolvedMediaDto::from_entry(
                            token.clone(),
                            &entry,
                            settings.download_dir.clone(),
                        );
                        state.resolved_cache.lock().await.insert(token, entry);
                        batch.ready_items.push(dto);
                        batch.errors.push(err);
                    }
                }
            }
        }
    }

    batch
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
