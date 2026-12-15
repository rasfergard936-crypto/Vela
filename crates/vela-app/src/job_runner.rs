use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{mpsc, watch, Mutex};
use vela_core::types::TransferOptions;
use vela_engine::http_client::HttpClientConfig;
use vela_engine::pipeline::{
    execute_job_pipeline, resume_job_pipeline, JobProgressEvent, PipelineContext,
};
use vela_engine::rate_control::StopSignal;

use crate::desktop::maybe_send_job_toast;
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
