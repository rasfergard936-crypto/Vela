use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::{mpsc, watch};
use vela_core::bridge::redact_sensitive_log_text;
use vela_core::media_select::{PersistedJobSelection, ResolvedMedia, SelectedStreamPlan};
use vela_core::path::SanitizedFilename;
use vela_core::state::{transition, JobEvent, JobState};
use vela_core::tracks::{MediaPreferences, SubtitleDeliveryMode};
use vela_core::types::TransferOptions;
use vela_core::url::SafeHttpUrl;
use vela_store::models::JobRecord;
use vela_store::Store;
use vela_tools::paths::ToolPaths;
use vela_tools::win_job::ProcessJob;

use crate::catalog_resolver::resolve_media_catalog;

use crate::error::EngineError;
use crate::http_client::HttpClientConfig;
use crate::pipeline::{execute_job_pipeline, PipelineContext};
use crate::pipeline_types::{map_engine_error, JobProgressEvent};
use crate::rate_control::{BandwidthLimiter, StopSignal};
use crate::recovery::{load_resume_plan, ResumedJobPlan};
use crate::regulator::HostRegulator;
use crate::resolver::resolve_media_url_with_profile;

const RECAPTURE_REQUIRED_MESSAGE: &str = "Bu indirme için geçici oturum veya yakalanan akış bilgisi artık erişilebilir değil. Lütfen videoyu tarayıcıdan yeniden gönderin.";

#[allow(clippy::too_many_arguments)]
pub async fn resume_job_pipeline(
    job_id: String,
    store: Arc<Store>,
    tools: ToolPaths,
    process_job: Arc<ProcessJob>,
    http_config: HttpClientConfig,
    transfer_options: TransferOptions,
    stop_rx: watch::Receiver<StopSignal>,
    event_tx: mpsc::Sender<JobProgressEvent>,
) -> Result<(), EngineError> {
    resume_job_pipeline_with_runtime(
        job_id,
        store,
        tools,
        process_job,
        http_config,
        transfer_options,
        stop_rx,
        None,
        None,
        event_tx,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn resume_job_pipeline_with_runtime(
    job_id: String,
    store: Arc<Store>,
    tools: ToolPaths,
    process_job: Arc<ProcessJob>,
    http_config: HttpClientConfig,
    transfer_options: TransferOptions,
    stop_rx: watch::Receiver<StopSignal>,
    shared_regulator: Option<Arc<HostRegulator>>,
    shared_bandwidth_limiter: Option<Arc<BandwidthLimiter>>,
    event_tx: mpsc::Sender<JobProgressEvent>,
) -> Result<(), EngineError> {
    let job = store.get_job(&job_id)?;
    let queued = match &job.state {
        JobState::Paused => transition(job.state.clone(), JobEvent::ResumeRequested)?,
        JobState::Failed { .. } | JobState::Cancelled => {
            transition(job.state.clone(), JobEvent::RetryRequested)?
        }
        JobState::Queued => JobState::Queued,
        other => {
            return Err(EngineError::StreamAborted(format!(
                "job {job_id} cannot be resumed from state {}",
                other.label()
            )));
        }
    };
    store.update_job_state(
        &job_id,
        &queued,
        job.total_bytes_est,
        job.downloaded_bytes,
        job.progress_pct,
    )?;
    let _ = event_tx
        .send(resume_progress_event(&job, queued.label(), None))
        .await;

    let output_dir = PathBuf::from(&job.output_dir);
    let work_dir = output_dir.join(format!(".vela_tmp_{job_id}"));
    let prepared: Result<(ResolvedMedia, Option<ResumedJobPlan>), EngineError> = async {
        let resume_plan = load_resume_plan(&store, &job, &work_dir)?;
        let source_url = SafeHttpUrl::parse(&job.source_url)?;
        let media = if let Some(plan) = resume_plan.as_ref() {
            let persisted = parse_persisted_selection(&job);
            let container = persisted
                .as_ref()
                .and_then(|p| p.container)
                .unwrap_or_else(|| job.format_profile.target_container());
            let audio_meta = persisted.as_ref().and_then(|p| p.audio_meta.clone());
            let subtitles = persisted
                .as_ref()
                .map(|p| p.subtitles.clone())
                .unwrap_or_default();
            let subtitle_delivery = persisted
                .as_ref()
                .map_or(SubtitleDeliveryMode::Embed, |p| p.subtitle_delivery);
            let audio_prefer_original = persisted.as_ref().is_none_or(|p| {
                p.audio_preference == vela_core::tracks::AudioLanguagePreference::Original
            });
            ResolvedMedia {
                title: job.title.clone(),
                sanitized_title: SanitizedFilename::from_raw(&job.title),
                duration_secs: job.duration_sec,
                thumbnail_url: job
                    .thumbnail_url
                    .as_deref()
                    .and_then(|u| SafeHttpUrl::parse(u).ok()),
                summary: String::new(),
                engine_kind: job.engine_kind,
                container,
                format_profile: job.format_profile,
                audio_copy_ok: matches!(
                    plan,
                    ResumedJobPlan::Segmented {
                        audio_copy_ok: true,
                        ..
                    } | ResumedJobPlan::DirectRange {
                        audio_copy_ok: true,
                        ..
                    }
                ),
                quality_label: job.quality_target.clone(),
                audio_meta,
                subtitles,
                subtitle_delivery,
                plan: SelectedStreamPlan::YtdlpFallback {
                    source_url: source_url.clone(),
                    format_profile: job.format_profile,
                    quality_max_height: None,
                    audio_language: None,
                    audio_prefer_original,
                    subtitle_langs: Vec::new(),
                    include_auto_subs: false,
                    subtitle_delivery,
                },
            }
        } else {
            let persisted = parse_persisted_selection(&job);
            if persisted
                .as_ref()
                .is_some_and(|p| p.requires_recapture_before_checkpoint)
            {
                return Err(EngineError::StreamAborted(
                    RECAPTURE_REQUIRED_MESSAGE.to_string(),
                ));
            }
            match resolve_job_media_from_selection(
                &job,
                &source_url,
                &tools,
                &process_job,
                http_config.clone(),
            )
            .await
            {
                Ok(m) => m,
                Err(EngineError::HttpStatus {
                    status: 401 | 403 | 410,
                    ..
                }) => {
                    return Err(EngineError::StreamAborted(
                        RECAPTURE_REQUIRED_MESSAGE.to_string(),
                    ));
                }
                Err(err) => return Err(err),
            }
        };
        Ok((media, resume_plan))
    }
    .await;

    let (media, resume_plan) = match prepared {
        Ok(value) => value,
        Err(err) => {
            persist_resume_failure(store.as_ref(), &job, err, &event_tx).await;
            return Ok(());
        }
    };

    execute_job_pipeline(
        PipelineContext {
            job_id,
            media,
            output_dir,
            store,
            tools,
            process_job,
            http_config,
            transfer_options,
            stop_rx,
            initial_progress_pct: job.progress_pct,
            resume_plan,
            shared_regulator,
            shared_bandwidth_limiter,
        },
        event_tx,
    )
    .await;
    Ok(())
}

pub(crate) fn parse_persisted_selection(job: &JobRecord) -> Option<PersistedJobSelection> {
    let raw = job.selection_json.as_deref()?;
    match serde_json::from_str::<PersistedJobSelection>(raw) {
        Ok(parsed) => Some(parsed),
        Err(err) => {
            tracing::warn!(job_id = %job.id, error = %err, "failed to parse persisted selection_json; falling back to defaults");
            None
        }
    }
}

pub(crate) async fn resolve_job_media_from_selection(
    job: &JobRecord,
    source_url: &SafeHttpUrl,
    tools: &ToolPaths,
    process_job: &ProcessJob,
    http_config: HttpClientConfig,
) -> Result<ResolvedMedia, EngineError> {
    if let Some(persisted) = parse_persisted_selection(job) {
        if let Some(selection) = persisted.selection {
            let prefs = MediaPreferences {
                audio_preference: persisted.audio_preference,
                default_subtitle_lang: None,
                subtitle_delivery: persisted.subtitle_delivery,
            };
            let bundle = resolve_media_catalog(
                source_url,
                tools,
                process_job,
                http_config,
                selection.format_profile,
                &prefs,
            )
            .await?;
            return Ok(bundle.catalog.build_resolved_media(&selection, &prefs)?);
        }
    }
    resolve_media_url_with_profile(
        source_url,
        tools,
        process_job,
        http_config,
        job.format_profile,
    )
    .await
}

fn resume_progress_event(
    job: &JobRecord,
    state_label: &str,
    error_message: Option<String>,
) -> JobProgressEvent {
    JobProgressEvent {
        job_id: job.id.clone(),
        title: job.title.clone(),
        format_profile: job.format_profile,
        engine_kind: job.engine_kind,
        thumbnail_url: job.thumbnail_url.clone(),
        duration_sec: job.duration_sec,
        summary: String::new(),
        output_dir: job.output_dir.clone(),
        state: state_label.to_string(),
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
        error_message,
        delivery_warning: None,
    }
}

async fn persist_resume_failure(
    store: &Store,
    job: &JobRecord,
    err: EngineError,
    event_tx: &mpsc::Sender<JobProgressEvent>,
) {
    let code = map_engine_error(&err);
    let message = err.to_string();
    let safe_message = redact_sensitive_log_text(&message);
    tracing::error!(
        job_id = %job.id,
        code = %code.as_str(),
        error = %safe_message,
        "resumed job failed before download pipeline started"
    );
    let failed = transition(
        JobState::Queued,
        JobEvent::Fail {
            code,
            user_message: message.clone(),
        },
    )
    .unwrap_or(JobState::Failed {
        code,
        user_message: message.clone(),
    });
    if let Err(store_err) = store.update_job_state(
        &job.id,
        &failed,
        job.total_bytes_est,
        job.downloaded_bytes,
        job.progress_pct,
    ) {
        tracing::warn!(
            job_id = %job.id,
            error = %store_err,
            "failed to persist resumed job failure"
        );
    }
    let _ = event_tx
        .send(resume_progress_event(job, failed.label(), Some(message)))
        .await;
}
