use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{mpsc, watch, Mutex};
use uuid::Uuid;
use vela_core::bridge::redact_sensitive_log_text;
use vela_core::media_select::SelectedStreamPlan;
use vela_core::media_types::PersistedJobSelection;
use vela_core::types::TransferOptions;
use vela_engine::http_client::HttpClientConfig;
use vela_engine::output_path::validate_safe_output_dir;
use vela_engine::pipeline::{
    execute_job_pipeline, resume_job_pipeline_with_runtime, JobProgressEvent, PipelineContext,
};
use vela_engine::rate_control::{wait_for_stop, StopSignal};
use vela_store::models::{JobRecord, NewJobRecord};
use vela_store::{BridgeJobCommit, BridgeJobCommitOutcome, Store};

use crate::bridge::now_unix_ms;
use crate::desktop::maybe_send_job_toast;
use crate::settings::{load_app_settings, transfer_options_from_settings};
use crate::state::{AppState, ResolvedEntry};

pub const BRIDGE_CLAIM_EXPIRED_MSG: &str =
    "Önizleme veya istek süresi doldu. Lütfen videoyu tarayıcıdan yeniden gönderin.";

struct ActiveJobCleanup {
    job_id: String,
    controls: Arc<Mutex<HashMap<String, watch::Sender<StopSignal>>>>,
    active_count: Arc<AtomicUsize>,
    released: bool,
}

impl ActiveJobCleanup {
    async fn release(mut self) {
        self.released = true;
        let mut guard = self.controls.lock().await;
        guard.remove(&self.job_id);
        self.active_count.store(guard.len(), Ordering::SeqCst);
    }
}

impl Drop for ActiveJobCleanup {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        if let Ok(mut guard) = self.controls.try_lock() {
            guard.remove(&self.job_id);
            self.active_count.store(guard.len(), Ordering::SeqCst);
            return;
        }
        let job_id = self.job_id.clone();
        let controls = Arc::clone(&self.controls);
        let active_count = Arc::clone(&self.active_count);
        let _ = active_count.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
            Some(n.saturating_sub(1))
        });
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let mut guard = controls.lock().await;
                guard.remove(&job_id);
                active_count.store(guard.len(), Ordering::SeqCst);
            });
        }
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
    if !state.try_register_active_job(job_id.clone(), stop_tx).await {
        return;
    }

    let regulator = Arc::clone(&state.regulator);
    let bandwidth_limiter = Arc::clone(&state.bandwidth_limiter);
    let job_slots = Arc::clone(&state.job_slots);
    let mut stop_sub = stop_rx.clone();

    let ctx = PipelineContext {
        job_id: job_id.clone(),
        media: entry.media,
        output_dir,
        store: Arc::clone(&state.store),
        tools: state.tools.clone(),
        process_job: Arc::clone(&state.process_job),
        http_config: HttpClientConfig::production(),
        transfer_options,
        stop_rx,
        initial_progress_pct: 0.0,
        resume_plan: None,
        shared_regulator: Some(regulator),
        shared_bandwidth_limiter: Some(bandwidth_limiter),
    };

    let cleanup = ActiveJobCleanup {
        job_id,
        controls: state.active_controls_handle(),
        active_count: state.active_count_handle(),
        released: false,
    };
    let forwarder = spawn_progress_forwarder(app, cleanup);

    tokio::spawn(async move {
        let permit = tokio::select! {
            p = job_slots.acquire_owned() => p.ok(),
            sig = wait_for_stop(&mut stop_sub) => {
                handle_queued_stop(&ctx.store, &ctx.job_id, sig, &forwarder.tx).await;
                None
            }
        };
        if permit.is_some() {
            execute_job_pipeline(ctx, forwarder.tx).await;
        } else {
            drop(forwarder.tx);
        }
        let _ = forwarder.task.await;
    });
}

#[derive(Debug, Clone)]
pub enum PersistedJobStart {
    Created {
        job_id: String,
        event: JobProgressEvent,
    },
    AlreadyCreated {
        job_id: String,
        event: JobProgressEvent,
    },
}

pub fn persist_job_for_entry(
    store: &Store,
    entry: &ResolvedEntry,
    settings: &crate::settings::AppSettingsDto,
    now_ms: i64,
) -> Result<PersistedJobStart, String> {
    let job_id = Uuid::new_v4().to_string();
    let thumbnail_url = entry
        .media
        .thumbnail_url
        .as_ref()
        .map(|u| u.as_str().to_string());
    let has_inline_manifest = matches!(
        entry.media.plan,
        SelectedStreamPlan::InlineHlsMedia { .. } | SelectedStreamPlan::InlineDashManifest { .. }
    );
    let persisted_sel = PersistedJobSelection {
        selection: Some(entry.selection.clone()),
        audio_preference: settings.audio_preference,
        audio_meta: entry.media.audio_meta.clone(),
        subtitles: entry.media.subtitles.clone(),
        subtitle_delivery: entry.media.subtitle_delivery,
        container: Some(entry.media.container),
        requires_recapture_before_checkpoint: entry.requires_recapture_before_checkpoint
            || has_inline_manifest,
    };
    let selection_json = match serde_json::to_string(&persisted_sel) {
        Ok(s) => Some(s),
        Err(err) => {
            tracing::warn!(job_id = %job_id, error = %err, "failed to serialize job selection");
            None
        }
    };
    let new_job = NewJobRecord {
        id: job_id.clone(),
        source_url: entry.source_url.clone(),
        title: entry.media.title.clone(),
        thumbnail_url: thumbnail_url.clone(),
        output_dir: settings.download_dir.clone(),
        format_profile: entry.media.format_profile,
        quality_target: if entry.media.quality_label.trim().is_empty() {
            "best".to_string()
        } else {
            entry.media.quality_label.clone()
        },
        engine_kind: entry.media.engine_kind,
        duration_sec: entry.media.duration_secs,
    };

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
        delivery_warning: None,
    };

    if let (Some(inbox_id), Some(claim_token)) = (
        entry.bridge_inbox_id.as_deref(),
        entry.bridge_claim_token.as_deref(),
    ) {
        let outcome = store
            .consume_bridge_item_and_insert_job(BridgeJobCommit {
                inbox_id,
                claim_token,
                now_ms,
                job: &new_job,
                selection_json: selection_json.as_deref(),
            })
            .map_err(|e| e.to_string())?;
        return match outcome {
            BridgeJobCommitOutcome::Created => Ok(PersistedJobStart::Created {
                job_id,
                event: initial_event,
            }),
            BridgeJobCommitOutcome::AlreadyCreated(existing_id) => {
                let event = store
                    .get_job(&existing_id)
                    .map(|rec| job_event_from_record(&rec))
                    .unwrap_or_else(|_| {
                        let mut fallback = initial_event;
                        fallback.job_id = existing_id.clone();
                        fallback
                    });
                Ok(PersistedJobStart::AlreadyCreated {
                    job_id: existing_id,
                    event,
                })
            }
            BridgeJobCommitOutcome::StaleClaim => Err(BRIDGE_CLAIM_EXPIRED_MSG.to_string()),
        };
    }

    store
        .insert_job_with_selection(&new_job, selection_json.as_deref())
        .map_err(|e| e.to_string())?;
    Ok(PersistedJobStart::Created {
        job_id,
        event: initial_event,
    })
}

fn job_event_from_record(rec: &JobRecord) -> JobProgressEvent {
    JobProgressEvent {
        job_id: rec.id.clone(),
        title: rec.title.clone(),
        format_profile: rec.format_profile,
        engine_kind: rec.engine_kind,
        thumbnail_url: rec.thumbnail_url.clone(),
        duration_sec: rec.duration_sec,
        summary: String::new(),
        output_dir: rec.output_dir.clone(),
        state: rec.state.label().to_string(),
        percent: rec.progress_pct,
        speed_bps: 0.0,
        eta_secs: None,
        video_done: 0,
        video_total: 0,
        audio_done: 0,
        audio_total: 0,
        rate_limit_hits: 0,
        downloaded_bytes: rec.downloaded_bytes,
        total_bytes_est: (rec.total_bytes_est > 0).then_some(rec.total_bytes_est),
        output_path: rec.output_path.clone(),
        error_message: match &rec.state {
            vela_core::state::JobState::Failed { user_message, .. } => Some(user_message.clone()),
            _ => None,
        },
        delivery_warning: rec.delivery_warning.clone(),
    }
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

    match persist_job_for_entry(&state.store, &entry, &settings, now_unix_ms())? {
        PersistedJobStart::Created { job_id, event } => {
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
            Ok((job_id, event))
        }
        PersistedJobStart::AlreadyCreated { job_id, event } => Ok((job_id, event)),
    }
}

pub async fn spawn_resumed_job(
    app: AppHandle,
    state: &AppState,
    job_id: String,
    transfer_options: TransferOptions,
) {
    let (stop_tx, stop_rx) = watch::channel(StopSignal::Running);
    if !state.try_register_active_job(job_id.clone(), stop_tx).await {
        return;
    }

    let store = Arc::clone(&state.store);
    let tools = state.tools.clone();
    let process_job = Arc::clone(&state.process_job);
    let regulator = Arc::clone(&state.regulator);
    let bandwidth_limiter = Arc::clone(&state.bandwidth_limiter);
    let job_slots = Arc::clone(&state.job_slots);
    let mut stop_sub = stop_rx.clone();
    let cleanup = ActiveJobCleanup {
        job_id: job_id.clone(),
        controls: state.active_controls_handle(),
        active_count: state.active_count_handle(),
        released: false,
    };
    let forwarder = spawn_progress_forwarder(app, cleanup);

    tokio::spawn(async move {
        let permit = tokio::select! {
            p = job_slots.acquire_owned() => p.ok(),
            sig = wait_for_stop(&mut stop_sub) => {
                handle_queued_stop(&store, &job_id, sig, &forwarder.tx).await;
                None
            }
        };
        if permit.is_some() {
            if let Err(err) = resume_job_pipeline_with_runtime(
                job_id.clone(),
                store,
                tools,
                process_job,
                HttpClientConfig::production(),
                transfer_options,
                stop_rx,
                Some(regulator),
                Some(bandwidth_limiter),
                forwarder.tx,
            )
            .await
            {
                let safe_err = redact_sensitive_log_text(&err.to_string());
                tracing::error!(job_id = %job_id, error = %safe_err, "failed to resume download job");
            }
        } else {
            drop(forwarder.tx);
        }
        let _ = forwarder.task.await;
    });
}

async fn handle_queued_stop(
    store: &vela_store::Store,
    job_id: &str,
    err: vela_engine::error::EngineError,
    event_tx: &mpsc::Sender<JobProgressEvent>,
) {
    let Ok(job) = store.get_job(job_id) else {
        return;
    };
    let ev = if matches!(err, vela_engine::error::EngineError::Paused) {
        vela_core::state::JobEvent::PauseRequested
    } else {
        vela_core::state::JobEvent::CancelRequested
    };
    if let Ok(next) = vela_core::state::transition(job.state, ev) {
        if store
            .update_job_state(
                job_id,
                &next,
                job.total_bytes_est,
                job.downloaded_bytes,
                job.progress_pct,
            )
            .is_err()
        {
            return;
        }
        if matches!(next, vela_core::state::JobState::Cancelled) {
            let work_dir = PathBuf::from(&job.output_dir).join(format!(".vela_tmp_{job_id}"));
            let _ = tokio::fs::remove_dir_all(&work_dir).await;
            let _ = store.delete_checkpoint_for_job(job_id);
        }
        let _ = event_tx
            .send(JobProgressEvent {
                job_id: job.id,
                title: job.title,
                format_profile: job.format_profile,
                engine_kind: job.engine_kind,
                thumbnail_url: job.thumbnail_url,
                duration_sec: job.duration_sec,
                summary: String::new(),
                output_dir: job.output_dir,
                state: next.label().to_string(),
                percent: job.progress_pct,
                speed_bps: 0.0,
                eta_secs: None,
                video_done: 0,
                video_total: 0,
                audio_done: 0,
                audio_total: 0,
                rate_limit_hits: 0,
                downloaded_bytes: job.downloaded_bytes,
                total_bytes_est: (job.total_bytes_est > 0).then_some(job.total_bytes_est),
                output_path: None,
                error_message: None,
                delivery_warning: None,
            })
            .await;
    }
}

struct ProgressForwarder {
    tx: mpsc::Sender<JobProgressEvent>,
    task: tokio::task::JoinHandle<()>,
}

fn spawn_progress_forwarder(app: AppHandle, cleanup: ActiveJobCleanup) -> ProgressForwarder {
    let (tx, mut rx) = mpsc::channel::<JobProgressEvent>(256);
    let task = tokio::spawn(async move {
        let mut held_final: Option<JobProgressEvent> = None;
        while let Some(ev) = rx.recv().await {
            if matches!(
                ev.state.as_str(),
                "completed" | "failed" | "cancelled" | "paused"
            ) {
                held_final = Some(ev);
            } else {
                let _ = app.emit("vela://job-progress", ev);
            }
        }
        // Release active_controls BEFORE emitting the final terminal/paused UI event
        // so immediate Resume/Retry/Delete/Rename clicks never race against teardown.
        cleanup.release().await;
        if let Some(final_ev) = held_final {
            if matches!(final_ev.state.as_str(), "completed" | "failed") {
                let st = app.state::<AppState>();
                maybe_send_job_toast(&app, &st, &final_ev);
            }
            let _ = app.emit("vela://job-progress", final_ev);
        }
    });
    ProgressForwarder { tx, task }
}
