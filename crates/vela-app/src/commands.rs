use std::collections::HashSet;
use std::path::PathBuf;

use tauri::{AppHandle, Emitter, State};
use uuid::Uuid;
use vela_core::state::{transition, JobEvent};
use vela_core::tracks::MediaSelection;
use vela_core::types::FormatProfile;
use vela_core::url::SafeHttpUrl;
use vela_engine::catalog_resolver::resolve_media_catalog;
use vela_engine::http_client::HttpClientConfig;
use vela_engine::pipeline::JobProgressEvent;
use vela_engine::rate_control::StopSignal;
use vela_store::{BridgeInboxResultKind, BridgeInboxStatus};
use vela_tools::paths::open_in_explorer;

use crate::bridge::{now_unix_ms, BRIDGE_RESOLVE_LEASE_MS};
use crate::job_runner::{create_and_spawn_job, spawn_resumed_job, BRIDGE_CLAIM_EXPIRED_MSG};
use crate::rename::{apply_resolved_rename, rename_persisted_job};
use crate::settings::{
    load_app_settings, media_preferences_from_settings, transfer_options_from_settings,
};
use crate::state::{AppState, JobSummaryDto, ResolvedEntry, ResolvedMediaDto};

#[tauri::command]
pub async fn resolve_url(
    state: State<'_, AppState>,
    url: String,
    format_profile: Option<FormatProfile>,
) -> Result<ResolvedMediaDto, String> {
    let settings = load_app_settings(&state.store, &state.default_output_dir);
    let profile = format_profile.unwrap_or(settings.default_format_profile);
    let prefs = media_preferences_from_settings(&settings);
    let safe_url = SafeHttpUrl::parse(&url).map_err(|e| format!("Geçersiz URL: {e}"))?;
    safe_url
        .ensure_public_network()
        .map_err(|e| format!("Geçersiz veya engellenen URL: {e}"))?;
    let bundle = resolve_media_catalog(
        &safe_url,
        &state.tools,
        &state.process_job,
        HttpClientConfig::production(),
        profile,
        &prefs,
    )
    .await
    .map_err(|e| e.to_string())?;

    let token = Uuid::new_v4().to_string();
    let entry = ResolvedEntry {
        source_url: safe_url.as_str().to_string(),
        catalog: bundle.catalog,
        selection: bundle.selection,
        media: bundle.media,
        bridge_inbox_id: None,
        bridge_claim_token: None,
        requires_recapture_before_checkpoint: false,
    };
    let dto = ResolvedMediaDto::from_entry(token.clone(), &entry, settings.download_dir);

    state.resolved_cache.lock().await.insert(token, entry);
    Ok(dto)
}

#[tauri::command]
pub async fn update_resolved_selection(
    state: State<'_, AppState>,
    token: String,
    selection: MediaSelection,
) -> Result<ResolvedMediaDto, String> {
    let settings = load_app_settings(&state.store, &state.default_output_dir);
    let prefs = media_preferences_from_settings(&settings);
    let mut cache = state.resolved_cache.lock().await;
    let entry = cache
        .get_mut(&token)
        .ok_or_else(|| "Çözümlenen bağlantı süresi doldu; lütfen tekrar çözümleyin.".to_string())?;
    let prev_title = entry.media.title.clone();
    let prev_sanitized = entry.media.sanitized_title.clone();
    let mut rebuilt = entry
        .catalog
        .build_resolved_media(&selection, &prefs)
        .map_err(|e| e.to_string())?;
    rebuilt.title = prev_title;
    rebuilt.sanitized_title = prev_sanitized;
    entry.selection = selection;
    entry.media = rebuilt;
    Ok(ResolvedMediaDto::from_entry(
        token,
        entry,
        settings.download_dir,
    ))
}

#[tauri::command]
pub async fn rename_resolved_media(
    state: State<'_, AppState>,
    token: String,
    new_title: String,
) -> Result<ResolvedMediaDto, String> {
    let settings = load_app_settings(&state.store, &state.default_output_dir);
    let mut cache = state.resolved_cache.lock().await;
    let entry = cache
        .get_mut(&token)
        .ok_or_else(|| "Çözümlenen bağlantı süresi doldu; lütfen tekrar çözümleyin.".to_string())?;
    let _ = apply_resolved_rename(entry, &new_title)?;
    Ok(ResolvedMediaDto::from_entry(
        token,
        entry,
        settings.download_dir,
    ))
}

pub async fn dismiss_resolved_media(state: &AppState, token: &str) -> Result<(), String> {
    let removed = state.resolved_cache.lock().await.remove(token);
    if let Some(entry) = removed {
        if let (Some(inbox_id), Some(claim_token)) = (
            entry.bridge_inbox_id.as_deref(),
            entry.bridge_claim_token.as_deref(),
        ) {
            state
                .store
                .complete_bridge_item_without_job(
                    inbox_id,
                    Some(claim_token),
                    now_unix_ms(),
                    BridgeInboxResultKind::PreviewDismissed,
                )
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

#[tauri::command]
pub async fn remove_resolved_media(
    state: State<'_, AppState>,
    token: String,
) -> Result<(), String> {
    dismiss_resolved_media(&state, &token).await
}

#[tauri::command]
pub async fn start_download(
    app: AppHandle,
    state: State<'_, AppState>,
    token: String,
) -> Result<String, String> {
    let entry = state
        .resolved_cache
        .lock()
        .await
        .remove(&token)
        .ok_or_else(|| "Çözümlenen bağlantı süresi doldu; lütfen tekrar çözümleyin.".to_string())?;

    if let (Some(inbox_id), Some(claim_token)) = (
        entry.bridge_inbox_id.as_deref(),
        entry.bridge_claim_token.as_deref(),
    ) {
        let renewed = state
            .store
            .renew_bridge_claim(
                inbox_id,
                claim_token,
                BRIDGE_RESOLVE_LEASE_MS,
                now_unix_ms(),
            )
            .map_err(|e| e.to_string())?;
        if !renewed {
            return Err(BRIDGE_CLAIM_EXPIRED_MSG.to_string());
        }
    }

    match create_and_spawn_job(app, &state, entry.clone()).await {
        Ok((job_id, _)) => Ok(job_id),
        Err(err) => {
            let still_owned = match (
                entry.bridge_inbox_id.as_deref(),
                entry.bridge_claim_token.as_deref(),
            ) {
                (Some(inbox_id), Some(claim_token)) => state
                    .store
                    .get_bridge_item(inbox_id)
                    .ok()
                    .flatten()
                    .is_some_and(|rec| {
                        rec.status == BridgeInboxStatus::Pending
                            && rec.claim_token.as_deref() == Some(claim_token)
                    }),
                _ => true,
            };
            if still_owned {
                state.resolved_cache.lock().await.insert(token, entry);
            }
            Err(err)
        }
    }
}

#[tauri::command]
pub async fn pause_download(state: State<'_, AppState>, job_id: String) -> Result<(), String> {
    tracing::info!(job_id = %job_id, "pause requested");
    if let Some(tx) = state.active_controls.lock().await.get(&job_id) {
        let _ = tx.send(StopSignal::Pause);
    }
    Ok(())
}

#[tauri::command]
pub async fn resume_download(
    app: AppHandle,
    state: State<'_, AppState>,
    job_id: String,
) -> Result<(), String> {
    if !state.tools.status().all_ready() {
        return Err("Önce gerekli araçları (yt-dlp / FFmpeg) kurun.".to_string());
    }
    if state
        .store
        .get_job(&job_id)
        .map_err(|e| e.to_string())?
        .delivery_pending
    {
        return Err(
            "Bu dosyanın teslimi henüz doğrulanamadı. İndirme klasörünü kontrol edin.".into(),
        );
    }
    tracing::info!(job_id = %job_id, "resume requested");
    let settings = load_app_settings(&state.store, &state.default_output_dir);
    spawn_resumed_job(
        app,
        &state,
        job_id,
        transfer_options_from_settings(&settings),
    )
    .await;
    Ok(())
}

#[tauri::command]
pub async fn cancel_download(
    app: AppHandle,
    state: State<'_, AppState>,
    job_id: String,
) -> Result<(), String> {
    tracing::info!(job_id = %job_id, "cancel requested");
    if let Some(tx) = state.active_controls.lock().await.get(&job_id) {
        let _ = tx.send(StopSignal::Cancel);
        return Ok(());
    }

    if let Ok(job) = state.store.get_job(&job_id) {
        if let Ok(cancelled) = transition(job.state, JobEvent::CancelRequested) {
            state
                .store
                .update_job_state(&job_id, &cancelled, 0, 0, 0.0)
                .map_err(|e| e.to_string())?;
            let work_dir = PathBuf::from(&job.output_dir).join(format!(".vela_tmp_{job_id}"));
            let _ = tokio::fs::remove_dir_all(&work_dir).await;
            let _ = state.store.delete_checkpoint_for_job(&job_id);
            let _ = app.emit(
                "vela://job-progress",
                JobProgressEvent {
                    job_id,
                    title: job.title,
                    format_profile: job.format_profile,
                    engine_kind: job.engine_kind,
                    thumbnail_url: job.thumbnail_url,
                    duration_sec: job.duration_sec,
                    summary: String::new(),
                    output_dir: job.output_dir,
                    state: cancelled.label().to_string(),
                    percent: 0.0,
                    speed_bps: 0.0,
                    eta_secs: None,
                    video_done: 0,
                    video_total: 0,
                    audio_done: 0,
                    audio_total: 0,
                    rate_limit_hits: 0,
                    downloaded_bytes: 0,
                    total_bytes_est: None,
                    output_path: None,
                    error_message: None,
                    delivery_warning: None,
                },
            );
        }
    }
    Ok(())
}

#[tauri::command]
pub async fn delete_job(state: State<'_, AppState>, job_id: String) -> Result<(), String> {
    let active_ids: HashSet<String> = state.active_controls.lock().await.keys().cloned().collect();
    delete_persisted_job(&state.store, &active_ids, &job_id)
}

pub fn delete_persisted_job(
    store: &vela_store::Store,
    active_ids: &HashSet<String>,
    job_id: &str,
) -> Result<(), String> {
    if active_ids.contains(job_id) {
        return Err("Aktif indirme silinemez; önce duraklatın veya iptal edin.".to_string());
    }
    let job = store.get_job(job_id).map_err(|e| e.to_string())?;
    let work_dir = PathBuf::from(&job.output_dir).join(format!(".vela_tmp_{job_id}"));
    if job.delivery_pending && !matches!(job.state, vela_core::state::JobState::Failed { .. }) {
        return Err("Teslim kaydını kontrol etmek için Vela’yı yeniden açın.".into());
    }
    store.delete_job(job_id).map_err(|e| e.to_string())?;
    if !job.delivery_pending && work_dir.exists() {
        let _ = std::fs::remove_dir_all(&work_dir);
    }
    Ok(())
}

#[tauri::command]
pub async fn rename_job_title(
    state: State<'_, AppState>,
    job_id: String,
    new_title: String,
) -> Result<JobSummaryDto, String> {
    let active_ids: HashSet<String> = state.active_controls.lock().await.keys().cloned().collect();
    let updated = rename_persisted_job(&state.store, &active_ids, &job_id, &new_title)?;
    let summaries = state
        .store
        .list_stream_summaries_for_jobs(std::slice::from_ref(&updated.id))
        .unwrap_or_default();
    let summary = summaries.get(&updated.id).copied().unwrap_or_default();
    Ok(JobSummaryDto::from_record_with_streams(updated, summary))
}

#[tauri::command]
pub async fn show_in_folder(state: State<'_, AppState>, path: String) -> Result<(), String> {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed.starts_with(r"\\") || trimmed.starts_with("//") {
        return Err("Geçersiz veya izin verilmeyen dosya yolu.".to_string());
    }
    let target = PathBuf::from(trimmed);
    let canon_target =
        std::fs::canonicalize(&target).map_err(|_| "Dosya veya klasör bulunamadı.".to_string())?;

    let settings = load_app_settings(&state.store, &state.default_output_dir);
    let in_download_dir = std::fs::canonicalize(&settings.download_dir)
        .is_ok_and(|dir| canon_target.starts_with(&dir));
    let matches_job = in_download_dir
        || state
            .store
            .list_jobs(200)
            .unwrap_or_default()
            .into_iter()
            .any(|job| {
                job.output_path
                    .as_deref()
                    .and_then(|p| std::fs::canonicalize(p).ok())
                    .is_some_and(|p| p == canon_target)
                    || std::fs::canonicalize(&job.output_dir)
                        .is_ok_and(|dir| canon_target.starts_with(&dir))
            });
    if !matches_job {
        return Err("Yalnızca Vela indirme klasörü veya görev dosyaları açılabilir.".to_string());
    }
    open_in_explorer(&canon_target).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn list_recent_jobs(state: State<'_, AppState>) -> Result<Vec<JobSummaryDto>, String> {
    let records = state.store.list_jobs(200).map_err(|e| e.to_string())?;
    let ids: Vec<String> = records.iter().map(|r| r.id.clone()).collect();
    let summaries = state
        .store
        .list_stream_summaries_for_jobs(&ids)
        .unwrap_or_default();
    let active = state.active_controls.lock().await;
    Ok(records
        .into_iter()
        .map(|r| {
            let s = summaries.get(&r.id).copied().unwrap_or_default();
            let pending = r.delivery_pending
                && !active.contains_key(&r.id)
                && matches!(r.state, vela_core::state::JobState::Verifying);
            let mut summary = JobSummaryDto::from_record_with_streams(r, s);
            if pending {
                summary.state = "failed".into();
                summary.error_message =
                    Some(vela_engine::error::EngineError::DeliveryPending.to_string());
            }
            summary
        })
        .collect())
}
