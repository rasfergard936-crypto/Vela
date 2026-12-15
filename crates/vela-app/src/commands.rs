use std::collections::HashSet;
use std::path::PathBuf;

use tauri::{AppHandle, Emitter, State};
use uuid::Uuid;
use vela_core::state::{transition, JobEvent};
use vela_core::types::FormatProfile;
use vela_core::url::SafeHttpUrl;
use vela_engine::http_client::HttpClientConfig;
use vela_engine::output_path::validate_safe_output_dir;
use vela_engine::pipeline::JobProgressEvent;
use vela_engine::rate_control::StopSignal;
use vela_engine::resolver::resolve_media_url_with_profile;
use vela_store::models::NewJobRecord;
use vela_tools::paths::open_in_explorer;

use crate::job_runner::{spawn_new_job, spawn_resumed_job};
use crate::rename::{apply_resolved_rename, rename_persisted_job};
use crate::settings::{load_app_settings, transfer_options_from_settings};
use crate::state::{AppState, JobSummaryDto, ResolvedEntry, ResolvedMediaDto};

#[tauri::command]
pub async fn resolve_url(
    state: State<'_, AppState>,
    url: String,
    format_profile: Option<FormatProfile>,
) -> Result<ResolvedMediaDto, String> {
    let settings = load_app_settings(&state.store, &state.default_output_dir);
    let profile = format_profile.unwrap_or(settings.default_format_profile);
    let safe_url = SafeHttpUrl::parse(&url).map_err(|e| format!("Geçersiz URL: {e}"))?;
    let media = resolve_media_url_with_profile(
        &safe_url,
        &state.tools,
        &state.process_job,
        HttpClientConfig::default(),
        profile,
    )
    .await
    .map_err(|e| e.to_string())?;

    let token = Uuid::new_v4().to_string();
    let dto = ResolvedMediaDto {
        token: token.clone(),
        source_url: safe_url.as_str().to_string(),
        title: media.title.clone(),
        sanitized_title: media.sanitized_title.as_str().to_string(),
        duration_secs: media.duration_secs,
        thumbnail_url: media.thumbnail_url.as_ref().map(|u| u.as_str().to_string()),
        summary: media.summary.clone(),
        container: media.container.extension().to_string(),
        format_profile: media.format_profile,
        engine_kind: media.engine_kind,
        default_output_dir: settings.download_dir,
    };

    state.resolved_cache.lock().await.insert(
        token,
        ResolvedEntry {
            source_url: safe_url.as_str().to_string(),
            media,
        },
    );
    Ok(dto)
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
    let clean = apply_resolved_rename(entry, &new_title)?;
    Ok(ResolvedMediaDto {
        token,
        source_url: entry.source_url.clone(),
        title: entry.media.title.clone(),
        sanitized_title: clean.as_str().to_string(),
        duration_secs: entry.media.duration_secs,
        thumbnail_url: entry
            .media
            .thumbnail_url
            .as_ref()
            .map(|u| u.as_str().to_string()),
        summary: entry.media.summary.clone(),
        container: entry.media.container.extension().to_string(),
        format_profile: entry.media.format_profile,
        engine_kind: entry.media.engine_kind,
        default_output_dir: settings.download_dir,
    })
}

#[tauri::command]
pub async fn remove_resolved_media(
    state: State<'_, AppState>,
    token: String,
) -> Result<(), String> {
    state.resolved_cache.lock().await.remove(&token);
    Ok(())
}

#[tauri::command]
pub async fn start_download(
    app: AppHandle,
    state: State<'_, AppState>,
    token: String,
) -> Result<String, String> {
    if !state.tools.status().all_ready() {
        return Err("Önce gerekli araçları (yt-dlp / FFmpeg) kurun.".to_string());
    }
    let settings = load_app_settings(&state.store, &state.default_output_dir);
    let output_dir = PathBuf::from(&settings.download_dir);
    validate_safe_output_dir(&output_dir).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&output_dir)
        .map_err(|e| format!("İndirme klasörü oluşturulamadı: {e}"))?;

    let entry = state
        .resolved_cache
        .lock()
        .await
        .remove(&token)
        .ok_or_else(|| "Çözümlenen bağlantı süresi doldu; lütfen tekrar çözümleyin.".to_string())?;

    let job_id = Uuid::new_v4().to_string();
    state
        .store
        .insert_job(&NewJobRecord {
            id: job_id.clone(),
            source_url: entry.source_url.clone(),
            title: entry.media.title.clone(),
            thumbnail_url: entry
                .media
                .thumbnail_url
                .as_ref()
                .map(|u| u.as_str().to_string()),
            output_dir: settings.download_dir.clone(),
            format_profile: entry.media.format_profile,
            quality_target: "best".to_string(),
            engine_kind: entry.media.engine_kind,
            duration_sec: entry.media.duration_secs,
        })
        .map_err(|e| e.to_string())?;

    tracing::info!(
        job_id = %job_id,
        engine = %entry.media.engine_kind.as_str(),
        profile = %entry.media.format_profile.as_str(),
        title = %entry.media.title,
        "starting download job"
    );

    spawn_new_job(
        app,
        &state,
        job_id.clone(),
        entry,
        output_dir,
        transfer_options_from_settings(&settings),
    )
    .await;
    Ok(job_id)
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
    if state.active_controls.lock().await.contains_key(&job_id) {
        return Ok(());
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
            let _ = state.store.update_job_state(&job_id, &cancelled, 0, 0, 0.0);
            let work_dir = PathBuf::from(&job.output_dir).join(format!(".vela_tmp_{job_id}"));
            let _ = tokio::fs::remove_dir_all(&work_dir).await;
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
                },
            );
        }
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
pub async fn show_in_folder(path: String) -> Result<(), String> {
    let target = PathBuf::from(path);
    open_in_explorer(&target).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn list_recent_jobs(state: State<'_, AppState>) -> Result<Vec<JobSummaryDto>, String> {
    let records = state.store.list_jobs(200).map_err(|e| e.to_string())?;
    let ids: Vec<String> = records.iter().map(|r| r.id.clone()).collect();
    let summaries = state
        .store
        .list_stream_summaries_for_jobs(&ids)
        .unwrap_or_default();
    Ok(records
        .into_iter()
        .map(|r| {
            let s = summaries.get(&r.id).copied().unwrap_or_default();
            JobSummaryDto::from_record_with_streams(r, s)
        })
        .collect())
}
