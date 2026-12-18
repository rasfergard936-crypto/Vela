use std::path::PathBuf;

use vela_core::error::ErrorCode;
use vela_core::state::{transition, JobEvent, JobState};

#[test]
fn allows_every_valid_transition_in_state_machine() {
    // Queued -> Resolving / Downloading / Paused / Cancelled
    assert_eq!(
        transition(JobState::Queued, JobEvent::StartResolve).unwrap(),
        JobState::Resolving
    );
    assert_eq!(
        transition(JobState::Queued, JobEvent::BeginDownload).unwrap(),
        JobState::Downloading
    );
    assert_eq!(
        transition(JobState::Queued, JobEvent::PauseRequested).unwrap(),
        JobState::Paused
    );
    assert_eq!(
        transition(JobState::Queued, JobEvent::CancelRequested).unwrap(),
        JobState::Cancelled
    );
    assert!(matches!(
        transition(
            JobState::Queued,
            JobEvent::Fail {
                code: ErrorCode::NetworkFailed,
                user_message: "resolve failed".into(),
            }
        )
        .unwrap(),
        JobState::Failed { .. }
    ));

    // Resolving -> Downloading / Failed / Paused / Cancelled
    assert_eq!(
        transition(JobState::Resolving, JobEvent::Resolved).unwrap(),
        JobState::Downloading
    );
    assert!(matches!(
        transition(
            JobState::Resolving,
            JobEvent::Fail {
                code: ErrorCode::DrmProtected,
                user_message: "DRM".into(),
            }
        )
        .unwrap(),
        JobState::Failed {
            code: ErrorCode::DrmProtected,
            ..
        }
    ));
    assert_eq!(
        transition(JobState::Resolving, JobEvent::PauseRequested).unwrap(),
        JobState::Paused
    );
    assert_eq!(
        transition(JobState::Resolving, JobEvent::CancelRequested).unwrap(),
        JobState::Cancelled
    );

    // Downloading -> RateLimited / Muxing / Paused / Cancelled / Failed
    let rl = transition(
        JobState::Downloading,
        JobEvent::HitRateLimit { resume_at_ms: 1000 },
    )
    .unwrap();
    assert_eq!(
        rl,
        JobState::RateLimited {
            resume_at_ms: 1000,
            retry_count: 1
        }
    );
    assert_eq!(
        transition(JobState::Downloading, JobEvent::AllStreamsFetched).unwrap(),
        JobState::Muxing
    );
    assert_eq!(
        transition(JobState::Downloading, JobEvent::PauseRequested).unwrap(),
        JobState::Paused
    );
    assert_eq!(
        transition(JobState::Downloading, JobEvent::CancelRequested).unwrap(),
        JobState::Cancelled
    );
    assert!(matches!(
        transition(
            JobState::Downloading,
            JobEvent::Fail {
                code: ErrorCode::NetworkFailed,
                user_message: "timeout".into(),
            }
        )
        .unwrap(),
        JobState::Failed { .. }
    ));

    // RateLimited -> Downloading / RateLimited(n+1) / Paused / Cancelled / Failed
    assert_eq!(
        transition(rl.clone(), JobEvent::CooldownElapsed).unwrap(),
        JobState::Downloading
    );
    assert_eq!(
        transition(rl.clone(), JobEvent::ResumeRequested).unwrap(),
        JobState::Downloading
    );
    assert_eq!(
        transition(rl.clone(), JobEvent::HitRateLimit { resume_at_ms: 2000 }).unwrap(),
        JobState::RateLimited {
            resume_at_ms: 2000,
            retry_count: 2
        }
    );
    assert_eq!(
        transition(rl.clone(), JobEvent::PauseRequested).unwrap(),
        JobState::Paused
    );
    assert_eq!(
        transition(rl.clone(), JobEvent::CancelRequested).unwrap(),
        JobState::Cancelled
    );

    // Paused -> Queued / Cancelled
    assert_eq!(
        transition(JobState::Paused, JobEvent::ResumeRequested).unwrap(),
        JobState::Queued
    );
    assert_eq!(
        transition(JobState::Paused, JobEvent::CancelRequested).unwrap(),
        JobState::Cancelled
    );

    // Muxing -> Verifying / Cancelled / Failed
    assert_eq!(
        transition(JobState::Muxing, JobEvent::MuxCompleted).unwrap(),
        JobState::Verifying
    );
    assert_eq!(
        transition(JobState::Muxing, JobEvent::CancelRequested).unwrap(),
        JobState::Cancelled
    );
    assert!(matches!(
        transition(
            JobState::Muxing,
            JobEvent::Fail {
                code: ErrorCode::MuxFailed,
                user_message: "mux".into(),
            }
        )
        .unwrap(),
        JobState::Failed { .. }
    ));

    // Verifying -> Completed / Cancelled / Failed
    let done = transition(
        JobState::Verifying,
        JobEvent::VerifyCompleted {
            output_path: PathBuf::from(r"C:\Videos\out.mp4"),
            total_bytes: 123_456,
        },
    )
    .unwrap();
    assert_eq!(
        done,
        JobState::Completed {
            output_path: PathBuf::from(r"C:\Videos\out.mp4"),
            total_bytes: 123_456,
        }
    );
    assert_eq!(
        transition(JobState::Verifying, JobEvent::CancelRequested).unwrap(),
        JobState::Cancelled
    );

    // Terminal states -> RetryRequested -> Queued
    assert_eq!(
        transition(done, JobEvent::RetryRequested).unwrap(),
        JobState::Queued
    );
    assert_eq!(
        transition(
            JobState::Failed {
                code: ErrorCode::IoFailed,
                user_message: "disk".into(),
            },
            JobEvent::RetryRequested
        )
        .unwrap(),
        JobState::Queued
    );
    assert_eq!(
        transition(
            JobState::Failed {
                code: ErrorCode::IoFailed,
                user_message: "disk".into(),
            },
            JobEvent::CancelRequested
        )
        .unwrap(),
        JobState::Cancelled
    );
    assert_eq!(
        transition(JobState::Cancelled, JobEvent::RetryRequested).unwrap(),
        JobState::Queued
    );
}

#[test]
fn rejects_forbidden_transitions_especially_skipping_mux_or_verify() {
    let verify_payload = || JobEvent::VerifyCompleted {
        output_path: PathBuf::from("out.mp4"),
        total_bytes: 1,
    };

    let forbidden = vec![
        (JobState::Queued, JobEvent::AllStreamsFetched),
        (JobState::Queued, JobEvent::MuxCompleted),
        (JobState::Queued, verify_payload()),
        (JobState::Resolving, JobEvent::MuxCompleted),
        (JobState::Resolving, verify_payload()),
        (JobState::Downloading, JobEvent::StartResolve),
        (JobState::Downloading, JobEvent::MuxCompleted),
        (JobState::Downloading, verify_payload()),
        (
            JobState::RateLimited {
                resume_at_ms: 100,
                retry_count: 1,
            },
            JobEvent::AllStreamsFetched,
        ),
        (
            JobState::RateLimited {
                resume_at_ms: 100,
                retry_count: 1,
            },
            verify_payload(),
        ),
        (JobState::Paused, JobEvent::AllStreamsFetched),
        (JobState::Paused, verify_payload()),
        (JobState::Muxing, JobEvent::PauseRequested),
        (JobState::Muxing, JobEvent::BeginDownload),
        (JobState::Muxing, verify_payload()),
        (JobState::Verifying, JobEvent::PauseRequested),
        (
            JobState::Verifying,
            JobEvent::HitRateLimit { resume_at_ms: 100 },
        ),
        (
            JobState::Completed {
                output_path: PathBuf::from("out.mp4"),
                total_bytes: 10,
            },
            JobEvent::BeginDownload,
        ),
        (
            JobState::Completed {
                output_path: PathBuf::from("out.mp4"),
                total_bytes: 10,
            },
            JobEvent::PauseRequested,
        ),
        (
            JobState::Failed {
                code: ErrorCode::NetworkFailed,
                user_message: "err".into(),
            },
            JobEvent::AllStreamsFetched,
        ),
        (JobState::Cancelled, JobEvent::BeginDownload),
        (JobState::Cancelled, verify_payload()),
    ];

    for (state, event) in forbidden {
        assert!(
            transition(state.clone(), event.clone()).is_err(),
            "expected transition({state:?}, {event:?}) to fail"
        );
    }
}

#[test]
fn terminal_and_paused_states_have_no_active_network() {
    assert!(!JobState::Paused.is_active_network());
    assert!(!JobState::Cancelled.is_active_network());
    assert!(!JobState::Failed {
        code: ErrorCode::NetworkFailed,
        user_message: "err".into(),
    }
    .is_active_network());
    assert!(!JobState::Completed {
        output_path: PathBuf::from("a.mp4"),
        total_bytes: 1,
    }
    .is_active_network());
    assert!(JobState::Downloading.is_active_network());
    assert!(JobState::Resolving.is_active_network());
}
