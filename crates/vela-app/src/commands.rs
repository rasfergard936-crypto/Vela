use std::path::PathBuf;

use tauri::{AppHandle, Emitter, State};
use tokio::sync::watch;
use uuid::Uuid;
use vela_core::state::{transition, JobEvent};
use vela_core::types::{FormatProfile, TransferOptions};
use vela_core::url::SafeHttpUrl;
use vela_engine::http_client::HttpClientConfig;
use vela_engine::output_path::validate_safe_output_dir;
use vela_engine::pipeline::JobProgressEvent;
use vela_engine::rate_control::StopSignal;
use vela_engine::resolver::resolve_media_url_with_profile;
use vela_store::models::NewJobRecord;
use vela_tools::installer::{ensure_tools_installed as run_installer, ToolInstallProgress};
use vela_tools::paths::open_in_explorer;

use crate::job_runner::{
    load_transfer_settings, save_transfer_settings, spawn_new_job, spawn_resumed_job,
};
use crate::state::{
    AppState, JobSummaryDto, ResolvedEntry, ResolvedMediaDto, ToolInstallProgressDto,
    ToolStatusDto, TransferSettingsDto,
};

#[tauri::command]
pub async fn get_tool_status(state: State<'_, AppState>) -> Result<ToolStatusDto, String> {
    Ok(state.tools.status().into())
}

#[tauri::command]
pub async fn ensure_tools_installed(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<ToolStatusDto, String> {
    tracing::info!("ensuring external tools are installed");
    let (tx, mut rx) = watch::channel(ToolInstallProgress::default());
    let app_clone = app.clone();
    let forwarder = tokio::spawn(async move {
        while rx.changed().await.is_ok() {
            let snap = rx.borrow().clone();
            let _ = app_clone.emit(
                "vela://tool-progress",
                ToolInstallProgressDto {
                    step: snap.step,
                    percent: snap.percent,
                    done: snap.done,
                },
            );
        }
    });

    let status = run_installer(&state.tools, Some(&tx)).await.map_err(|e| {
        tracing::error!(error = %e, "tool installation failed");
        e.to_string()
    })?;
    drop(tx);
    let _ = forwarder.await;
    Ok(status.into())
}

#[tauri::command]
pub async fn get_transfer_settings(
    state: State<'_, AppState>,
) -> Result<TransferSettingsDto, String> {
    Ok(load_transfer_settings(&state.store))
}

#[tauri::command]
pub async fn update_transfer_settings(
    state: State<'_, AppState>,
    settings: TransferSettingsDto,
) -> Result<TransferSettingsDto, String> {
    save_transfer_settings(&state.store, &settings)?;
    Ok(load_transfer_settings(&state.store))
}

#[tauri::command]
pub async fn resolve_url(
    state: State<'_, AppState>,
    url: String,
    format_profile: Option<FormatProfile>,
) -> Result<ResolvedMediaDto, String> {
    let profile = format_profile.unwrap_or(FormatProfile::Mp4Universal);
    let safe_url = SafeHttpUrl::parse(&url).map_err(|e| format!("Geçersiz URL: {e}"))?;
    let media = resolve_media_url_with_profile(
        &safe_url,
        &state.tools,
        &state.process_job,
        HttpClientConfig::default(),
        profile,
    )
    .await
    .map_err(|e| {
        tracing::warn!(url = %safe_url, error = %e, "URL resolution failed");
        e.to_string()
    })?;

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
        default_output_dir: state.default_output_dir.to_string_lossy().into_owned(),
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
pub async fn start_download(
    app: AppHandle,
    state: State<'_, AppState>,
    token: String,
) -> Result<String, String> {
    if !state.tools.status().all_ready() {
        return Err("Önce gerekli araçları (yt-dlp / FFmpeg) kurun.".to_string());
    }
    validate_safe_output_dir(&state.default_output_dir).map_err(|e| e.to_string())?;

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
            output_dir: state.default_output_dir.to_string_lossy().into_owned(),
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

    let settings = load_transfer_settings(&state.store);
    spawn_new_job(
        app,
        &state,
        job_id.clone(),
        entry,
        TransferOptions::from(&settings),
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
    let settings = load_transfer_settings(&state.store);
    spawn_resumed_job(app, &state, job_id, TransferOptions::from(&settings)).await;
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
                    engine_kind: job.engine_kind,
                    state: cancelled.label().to_string(),
                    percent: 0.0,
                    speed_bps: 0.0,
                    video_done: 0,
                    video_total: 0,
                    audio_done: 0,
                    audio_total: 0,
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
pub async fn show_in_folder(path: String) -> Result<(), String> {
    let target = PathBuf::from(path);
    open_in_explorer(&target).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn list_recent_jobs(state: State<'_, AppState>) -> Result<Vec<JobSummaryDto>, String> {
    let records = state.store.list_jobs(20).map_err(|e| e.to_string())?;
    Ok(records.into_iter().map(JobSummaryDto::from).collect())
}
