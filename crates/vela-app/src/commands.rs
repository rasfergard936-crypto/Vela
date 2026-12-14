use std::path::PathBuf;
use std::sync::Arc;

use tauri::{AppHandle, Emitter, State};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;
use vela_core::types::FormatProfile;
use vela_core::url::SafeHttpUrl;
use vela_engine::http_client::HttpClientConfig;
use vela_engine::output_path::validate_safe_output_dir;
use vela_engine::pipeline::{execute_job_pipeline, JobProgressEvent, PipelineContext};
use vela_engine::resolver::resolve_media_url;
use vela_store::models::NewJobRecord;
use vela_tools::installer::{ensure_tools_installed as run_installer, ToolInstallProgress};
use vela_tools::paths::open_in_explorer;

use crate::state::{
    AppState, JobSummaryDto, ResolvedEntry, ResolvedMediaDto, ToolInstallProgressDto, ToolStatusDto,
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
pub async fn resolve_url(
    state: State<'_, AppState>,
    url: String,
) -> Result<ResolvedMediaDto, String> {
    let safe_url = SafeHttpUrl::parse(&url).map_err(|e| format!("Geçersiz URL: {e}"))?;
    let media = resolve_media_url(
        &safe_url,
        &state.tools,
        &state.process_job,
        HttpClientConfig::default(),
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
            source_url: entry.source_url,
            title: entry.media.title.clone(),
            thumbnail_url: entry
                .media
                .thumbnail_url
                .as_ref()
                .map(|u| u.as_str().to_string()),
            output_dir: state.default_output_dir.to_string_lossy().into_owned(),
            format_profile: FormatProfile::Mp4Universal,
            quality_target: "best".to_string(),
            engine_kind: entry.media.engine_kind,
            duration_sec: entry.media.duration_secs,
        })
        .map_err(|e| e.to_string())?;

    tracing::info!(
        job_id = %job_id,
        engine = %entry.media.engine_kind.as_str(),
        title = %entry.media.title,
        "starting download job"
    );

    let (cancel_tx, cancel_rx) = watch::channel(false);
    state
        .active_cancellations
        .lock()
        .await
        .insert(job_id.clone(), cancel_tx);

    let ctx = PipelineContext {
        job_id: job_id.clone(),
        media: entry.media,
        output_dir: state.default_output_dir.clone(),
        store: Arc::clone(&state.store),
        tools: state.tools.clone(),
        process_job: Arc::clone(&state.process_job),
        http_config: HttpClientConfig::default(),
        cancel_rx,
    };
    let cancellations = Arc::clone(&state.active_cancellations);
    let jid_done = job_id.clone();

    let (event_tx, mut event_rx) = mpsc::channel::<JobProgressEvent>(256);
    let app_clone = app.clone();
    let forwarder = tokio::spawn(async move {
        while let Some(ev) = event_rx.recv().await {
            let _ = app_clone.emit("vela://job-progress", ev);
        }
    });

    tokio::spawn(async move {
        execute_job_pipeline(ctx, event_tx).await;
        let _ = forwarder.await;
        cancellations.lock().await.remove(&jid_done);
    });

    Ok(job_id)
}

#[tauri::command]
pub async fn cancel_download(state: State<'_, AppState>, job_id: String) -> Result<(), String> {
    tracing::info!(job_id = %job_id, "cancel requested");
    if let Some(tx) = state.active_cancellations.lock().await.get(&job_id) {
        let _ = tx.send(true);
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
