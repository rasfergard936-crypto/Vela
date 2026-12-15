use std::sync::Arc;

use tauri::{AppHandle, Emitter};
use tokio::sync::{mpsc, watch};
use vela_core::types::TransferOptions;
use vela_engine::http_client::HttpClientConfig;
use vela_engine::pipeline::{
    execute_job_pipeline, resume_job_pipeline, JobProgressEvent, PipelineContext,
};
use vela_engine::rate_control::StopSignal;
use vela_store::Store;

use crate::state::{AppState, ResolvedEntry, TransferSettingsDto};

const TRANSFER_SETTINGS_KEY: &str = "transfer_settings";

pub fn load_transfer_settings(store: &Store) -> TransferSettingsDto {
    match store.get_setting(TRANSFER_SETTINGS_KEY) {
        Ok(Some(val)) => serde_json::from_value(val).unwrap_or_default(),
        _ => TransferSettingsDto::default(),
    }
}

pub fn save_transfer_settings(store: &Store, settings: &TransferSettingsDto) -> Result<(), String> {
    let clean = TransferSettingsDto {
        speed_profile: settings.speed_profile,
        max_bandwidth_mbps: settings.max_bandwidth_mbps.filter(|&v| v > 0),
    };
    let val = serde_json::to_value(clean).map_err(|e| e.to_string())?;
    store
        .set_setting(TRANSFER_SETTINGS_KEY, &val)
        .map_err(|e| e.to_string())
}

pub async fn spawn_new_job(
    app: AppHandle,
    state: &AppState,
    job_id: String,
    entry: ResolvedEntry,
    transfer_options: TransferOptions,
) {
    let (stop_tx, stop_rx) = watch::channel(StopSignal::Running);
    state
        .active_controls
        .lock()
        .await
        .insert(job_id.clone(), stop_tx);

    let ctx = PipelineContext {
        job_id: job_id.clone(),
        media: entry.media,
        output_dir: state.default_output_dir.clone(),
        store: Arc::clone(&state.store),
        tools: state.tools.clone(),
        process_job: Arc::clone(&state.process_job),
        http_config: HttpClientConfig::default(),
        transfer_options,
        stop_rx,
        initial_progress_pct: 0.0,
        resume_plan: None,
    };

    let controls = Arc::clone(&state.active_controls);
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
        controls.lock().await.remove(&job_id);
    });
}

pub async fn spawn_resumed_job(
    app: AppHandle,
    state: &AppState,
    job_id: String,
    transfer_options: TransferOptions,
) {
    let (stop_tx, stop_rx) = watch::channel(StopSignal::Running);
    state
        .active_controls
        .lock()
        .await
        .insert(job_id.clone(), stop_tx);

    let store = Arc::clone(&state.store);
    let tools = state.tools.clone();
    let process_job = Arc::clone(&state.process_job);
    let controls = Arc::clone(&state.active_controls);

    let (event_tx, mut event_rx) = mpsc::channel::<JobProgressEvent>(256);
    let app_clone = app.clone();
    let forwarder = tokio::spawn(async move {
        while let Some(ev) = event_rx.recv().await {
            let _ = app_clone.emit("vela://job-progress", ev);
        }
    });

    let jid_for_cleanup = job_id.clone();
    tokio::spawn(async move {
        if let Err(err) = resume_job_pipeline(
            job_id.clone(),
            store,
            tools,
            process_job,
            HttpClientConfig::default(),
            transfer_options,
            stop_rx,
            event_tx,
        )
        .await
        {
            tracing::error!(job_id = %job_id, error = %err, "failed to resume download job");
        }
        let _ = forwarder.await;
        controls.lock().await.remove(&jid_for_cleanup);
    });
}
