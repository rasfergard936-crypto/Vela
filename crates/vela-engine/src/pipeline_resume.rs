use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::{mpsc, watch};
use vela_core::media_select::{ResolvedMedia, SelectedStreamPlan};
use vela_core::path::SanitizedFilename;
use vela_core::state::{transition, JobEvent, JobState};
use vela_core::types::TransferOptions;
use vela_core::url::SafeHttpUrl;
use vela_store::Store;
use vela_tools::paths::ToolPaths;
use vela_tools::win_job::ProcessJob;

use crate::error::EngineError;
use crate::http_client::HttpClientConfig;
use crate::pipeline::{execute_job_pipeline, JobProgressEvent, PipelineContext};
use crate::rate_control::StopSignal;
use crate::recovery::{load_resume_plan, ResumedJobPlan};
use crate::resolver::resolve_media_url_with_profile;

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

    let output_dir = PathBuf::from(&job.output_dir);
    let work_dir = output_dir.join(format!(".vela_tmp_{job_id}"));
    let resume_plan = load_resume_plan(&store, &job, &work_dir)?;

    let source_url = SafeHttpUrl::parse(&job.source_url)?;
    let media = if resume_plan.is_some() {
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
            container: job.format_profile.target_container(),
            format_profile: job.format_profile,
            audio_copy_ok: matches!(
                resume_plan,
                Some(ResumedJobPlan::Segmented {
                    audio_copy_ok: true,
                    ..
                }) | Some(ResumedJobPlan::DirectRange {
                    audio_copy_ok: true,
                    ..
                })
            ),
            plan: SelectedStreamPlan::YtdlpFallback {
                source_url: source_url.clone(),
                format_profile: job.format_profile,
            },
        }
    } else {
        resolve_media_url_with_profile(
            &source_url,
            &tools,
            &process_job,
            http_config.clone(),
            job.format_profile,
        )
        .await?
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
        },
        event_tx,
    )
    .await;
    Ok(())
}
