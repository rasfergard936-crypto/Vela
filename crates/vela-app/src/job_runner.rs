use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{mpsc, watch, Mutex};
use uuid::Uuid;
use vela_core::types::TransferOptions;
use vela_engine::http_client::HttpClientConfig;
use vela_engine::output_path::validate_safe_output_dir;
use vela_engine::pipeline::{
    execute_job_pipeline, resume_job_pipeline, JobProgressEvent, PipelineContext,
};
use vela_engine::rate_control::StopSignal;
use vela_store::models::NewJobRecord;

use crate::desktop::maybe_send_job_toast;
use crate::settings::{load_app_settings, transfer_options_from_settings};
use crate::state::{AppState, ResolvedEntry};

struct ActiveJobCleanup {
    job_id: String,
    controls: Arc<Mutex<HashMap<String, watch::Sender<StopSignal>>>>,
    active_count: Arc<AtomicUsize>,
}

impl ActiveJobCleanup {
    async fn release(self) {
        let mut guard = self.controls.lock().await;
        guard.remove(&self.job_id);
        self.active_count.store(guard.len(), Ordering::SeqCst);
    }
}

pub async fn spawn_new_job(
    app: AppHandle,
    state: &AppState,
    job_id: String,
    entry: ResolvedEntry,
    output_dir: PathBuf,
    transfer_options: TransferOptions,
) {
    let (stop_tx, stop_rx) = watch::channel(StopSignal::Running);
    state.register_active_job(job_id.clone(), stop_tx).await;

    let ctx = PipelineContext {
        job_id: job_id.clone(),
        media: entry.media,
        output_dir,
        store: Arc::clone(&state.store),
        tools: state.tools.clone(),
        process_job: Arc::clone(&state.process_job),
        http_config: HttpClientConfig::default(),
        transfer_options,
        stop_rx,
        initial_progress_pct: 0.0,
        resume_plan: None,
    };

    let cleanup = ActiveJobCleanup {
        job_id,
        controls: state.active_controls_handle(),
        active_count: state.active_count_handle(),
    };
    let forwarder = spawn_progress_forwarder(app);

    tokio::spawn(async move {
        execute_job_pipeline(ctx, forwarder.tx).await;
        let _ = forwarder.task.await;
        cleanup.release().await;
    });
}

pub async fn create_and_spawn_job(
    app: AppHandle,
    state: &AppState,
    entry: ResolvedEntry,
) -> Result<(String, JobProgressEvent), String> {
    if !state.tools.status().all_ready() {
        return Err("Önce gerekli araçları (yt-dlp / FFmpeg) kurun.".to_string());
    }
    let settings = load_app_settings(&state.store, &state.default_output_dir);
    let output_dir = PathBuf::from(&settings.download_dir);
    validate_safe_output_dir(&output_dir).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&output_dir)
        .map_err(|e| format!("İndirme klasörü oluşturulamadı: {e}"))?;

    let job_id = Uuid::new_v4().to_string();
    let thumbnail_url = entry
        .media
        .thumbnail_url
        .as_ref()
        .map(|u| u.as_str().to_string());
    state
        .store
        .insert_job(&NewJobRecord {
            id: job_id.clone(),
            source_url: entry.source_url.clone(),
            title: entry.media.title.clone(),
            thumbnail_url: thumbnail_url.clone(),
            output_dir: settings.download_dir.clone(),
            format_profile: entry.media.format_profile,
            quality_target: "best".to_string(),
            engine_kind: entry.media.engine_kind,
            duration_sec: entry.media.duration_secs,
        })
        .map_err(|e| e.to_string())?;

    let initial_event = JobProgressEvent {
        job_id: job_id.clone(),
        title: entry.media.title.clone(),
        format_profile: entry.media.format_profile,
        engine_kind: entry.media.engine_kind,
        thumbnail_url,
        duration_sec: entry.media.duration_secs,
        summary: entry.media.summary.clone(),
        output_dir: settings.download_dir.clone(),
        state: "queued".to_string(),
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
    };

    tracing::info!(
        job_id = %job_id,
        engine = %entry.media.engine_kind.as_str(),
        profile = %entry.media.format_profile.as_str(),
        title = %entry.media.title,
        "starting download job"
    );

    spawn_new_job(
        app,
        state,
        job_id.clone(),
        entry,
        output_dir,
        transfer_options_from_settings(&settings),
    )
    .await;
    Ok((job_id, initial_event))
}

pub async fn spawn_resumed_job(
    app: AppHandle,
    state: &AppState,
    job_id: String,
    transfer_options: TransferOptions,
) {
    let (stop_tx, stop_rx) = watch::channel(StopSignal::Running);
    state.register_active_job(job_id.clone(), stop_tx).await;

    let store = Arc::clone(&state.store);
    let tools = state.tools.clone();
    let process_job = Arc::clone(&state.process_job);
    let cleanup = ActiveJobCleanup {
        job_id: job_id.clone(),
        controls: state.active_controls_handle(),
        active_count: state.active_count_handle(),
    };
    let forwarder = spawn_progress_forwarder(app);

    tokio::spawn(async move {
        if let Err(err) = resume_job_pipeline(
            job_id.clone(),
            store,
            tools,
            process_job,
            HttpClientConfig::default(),
            transfer_options,
            stop_rx,
            forwarder.tx,
        )
        .await
        {
            tracing::error!(job_id = %job_id, error = %err, "failed to resume download job");
        }
        let _ = forwarder.task.await;
        cleanup.release().await;
    });
}

struct ProgressForwarder {
    tx: mpsc::Sender<JobProgressEvent>,
    task: tokio::task::JoinHandle<()>,
}

fn spawn_progress_forwarder(app: AppHandle) -> ProgressForwarder {
    let (tx, mut rx) = mpsc::channel::<JobProgressEvent>(256);
    let task = tokio::spawn(async move {
        let mut notified_terminal = false;
        while let Some(ev) = rx.recv().await {
            let is_terminal_toast = matches!(ev.state.as_str(), "completed" | "failed");
            if is_terminal_toast && !notified_terminal {
                notified_terminal = true;
                let st = app.state::<AppState>();
                maybe_send_job_toast(&app, &st, &ev);
            }
            let _ = app.emit("vela://job-progress", ev);
        }
    });
    ProgressForwarder { tx, task }
}
