use std::path::PathBuf;

use crate::error::{CoreError, ErrorCode};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobState {
    Queued,
    Resolving,
    Downloading,
    RateLimited {
        resume_at_ms: i64,
        retry_count: u32,
    },
    Paused,
    Muxing,
    Verifying,
    Completed {
        output_path: PathBuf,
        total_bytes: u64,
    },
    Failed {
        code: ErrorCode,
        user_message: String,
    },
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobEvent {
    StartResolve,
    Resolved,
    BeginDownload,
    HitRateLimit {
        resume_at_ms: i64,
    },
    CooldownElapsed,
    PauseRequested,
    ResumeRequested,
    AllStreamsFetched,
    MuxCompleted,
    VerifyCompleted {
        output_path: PathBuf,
        total_bytes: u64,
    },
    Fail {
        code: ErrorCode,
        user_message: String,
    },
    CancelRequested,
    RetryRequested,
}

impl JobState {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Resolving => "resolving",
            Self::Downloading => "downloading",
            Self::RateLimited { .. } => "rate_limited",
            Self::Paused => "paused",
            Self::Muxing => "muxing",
            Self::Verifying => "verifying",
            Self::Completed { .. } => "completed",
            Self::Failed { .. } => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn is_active_network(&self) -> bool {
        matches!(
            self,
            Self::Resolving | Self::Downloading | Self::RateLimited { .. }
        )
    }
}

impl JobEvent {
    pub fn label(&self) -> &'static str {
        match self {
            Self::StartResolve => "StartResolve",
            Self::Resolved => "Resolved",
            Self::BeginDownload => "BeginDownload",
            Self::HitRateLimit { .. } => "HitRateLimit",
            Self::CooldownElapsed => "CooldownElapsed",
            Self::PauseRequested => "PauseRequested",
            Self::ResumeRequested => "ResumeRequested",
            Self::AllStreamsFetched => "AllStreamsFetched",
            Self::MuxCompleted => "MuxCompleted",
            Self::VerifyCompleted { .. } => "VerifyCompleted",
            Self::Fail { .. } => "Fail",
            Self::CancelRequested => "CancelRequested",
            Self::RetryRequested => "RetryRequested",
        }
    }
}

pub fn transition(current: JobState, event: JobEvent) -> Result<JobState, CoreError> {
    let from_label = current.label();
    let event_label = event.label();

    let next = match (current, event) {
        (JobState::Queued, JobEvent::StartResolve) => JobState::Resolving,
        (JobState::Queued, JobEvent::BeginDownload) => JobState::Downloading,
        (JobState::Queued, JobEvent::PauseRequested) => JobState::Paused,
        (JobState::Queued, JobEvent::CancelRequested) => JobState::Cancelled,

        (JobState::Resolving, JobEvent::Resolved) => JobState::Downloading,
        (JobState::Resolving, JobEvent::PauseRequested) => JobState::Paused,
        (JobState::Resolving, JobEvent::CancelRequested) => JobState::Cancelled,
        (JobState::Resolving, JobEvent::Fail { code, user_message }) => {
            JobState::Failed { code, user_message }
        }

        (JobState::Downloading, JobEvent::HitRateLimit { resume_at_ms }) => JobState::RateLimited {
            resume_at_ms,
            retry_count: 1,
        },
        (JobState::Downloading, JobEvent::AllStreamsFetched) => JobState::Muxing,
        (JobState::Downloading, JobEvent::PauseRequested) => JobState::Paused,
        (JobState::Downloading, JobEvent::CancelRequested) => JobState::Cancelled,
        (JobState::Downloading, JobEvent::Fail { code, user_message }) => {
            JobState::Failed { code, user_message }
        }

        (JobState::RateLimited { retry_count, .. }, JobEvent::HitRateLimit { resume_at_ms }) => {
            JobState::RateLimited {
                resume_at_ms,
                retry_count: retry_count.saturating_add(1),
            }
        }
        (JobState::RateLimited { .. }, JobEvent::CooldownElapsed)
        | (JobState::RateLimited { .. }, JobEvent::ResumeRequested) => JobState::Downloading,
        (JobState::RateLimited { .. }, JobEvent::PauseRequested) => JobState::Paused,
        (JobState::RateLimited { .. }, JobEvent::CancelRequested) => JobState::Cancelled,
        (JobState::RateLimited { .. }, JobEvent::Fail { code, user_message }) => {
            JobState::Failed { code, user_message }
        }

        (JobState::Paused, JobEvent::ResumeRequested) => JobState::Queued,
        (JobState::Paused, JobEvent::CancelRequested) => JobState::Cancelled,

        (JobState::Muxing, JobEvent::MuxCompleted) => JobState::Verifying,
        (JobState::Muxing, JobEvent::CancelRequested) => JobState::Cancelled,
        (JobState::Muxing, JobEvent::Fail { code, user_message }) => {
            JobState::Failed { code, user_message }
        }

        (
            JobState::Verifying,
            JobEvent::VerifyCompleted {
                output_path,
                total_bytes,
            },
        ) => JobState::Completed {
            output_path,
            total_bytes,
        },
        (JobState::Verifying, JobEvent::CancelRequested) => JobState::Cancelled,
        (JobState::Verifying, JobEvent::Fail { code, user_message }) => {
            JobState::Failed { code, user_message }
        }

        (JobState::Completed { .. }, JobEvent::RetryRequested) => JobState::Queued,
        (JobState::Failed { .. }, JobEvent::RetryRequested) => JobState::Queued,
        (JobState::Failed { .. }, JobEvent::CancelRequested) => JobState::Cancelled,
        (JobState::Cancelled, JobEvent::RetryRequested) => JobState::Queued,

        _ => {
            return Err(CoreError::InvalidTransition {
                from: from_label.to_string(),
                event: event_label.to_string(),
            });
        }
    };

    Ok(next)
}
