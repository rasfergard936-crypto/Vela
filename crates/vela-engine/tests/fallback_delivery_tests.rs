// Local stand-ins for yt-dlp and ffprobe let us control exactly when a competing file arrives.
#![cfg(unix)]

use std::{fs, os::unix::fs::PermissionsExt, path::Path, sync::Arc};

use tokio::sync::{mpsc, watch};
use vela_core::media_select::{ResolvedMedia, SelectedStreamPlan};
use vela_core::path::SanitizedFilename;
use vela_core::state::JobState;
use vela_core::tracks::SubtitleDeliveryMode;
use vela_core::types::{EngineKind, FormatProfile, OutputContainer, TransferOptions};
use vela_core::url::SafeHttpUrl;
use vela_engine::http_client::HttpClientConfig;
use vela_engine::pipeline::{execute_job_pipeline, JobProgressEvent, PipelineContext};
use vela_engine::rate_control::StopSignal;
use vela_store::{models::NewJobRecord, Store};
use vela_tools::{paths::ToolPaths, win_job::ProcessJob};

fn tool(path: &Path, body: &str) -> std::io::Result<()> {
    fs::write(path, format!("#!/bin/sh\nset -eu\n{body}\n"))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

async fn run(dir: &Path) -> TestResult<(JobState, JobProgressEvent)> {
    let tools = ToolPaths::from_bin_dir(dir.to_owned());
    tool(
        &tools.yt_dlp,
        r#"
        while [ "$1" != "-o" ]; do shift; done
        folder=$(dirname "$2")
        printf video > "$folder/fallback_output.mp4"
        if [ ! -f "$(dirname "$0")/missing" ]; then
            printf sub > "$folder/fallback_output.tr.srt"
        fi
    "#,
    )?;
    tool(
        &tools.ffprobe,
        r#"
        root=$(dirname "$0")
        for input do :; done
        printf %s "$input" > "$root/probed"
        printf other > "$root/Film.mp4"
        if [ -f "$root/reject" ]; then exit 1; fi
        if [ -f "$root/probe_json" ]; then cat "$root/probe_json"; exit 0; fi
        echo '{"streams":[{"codec_type":"video","codec_name":"h264"}],"format":{"format_name":"mov,mp4,m4a,3gp,3g2,mj2","duration":"2"}}'
    "#,
    )?;
    let db = dir.join("vela.db");
    let store = Arc::new(Store::open(&db)?);
    if let Ok(sql) = fs::read_to_string(dir.join("trigger.sql")) {
        rusqlite::Connection::open(&db)?.execute_batch(&sql)?;
    }
    let source_url = SafeHttpUrl::parse("https://example.org/clip")?;
    let format_profile = FormatProfile::Mp4Universal;
    let engine_kind = EngineKind::YtdlpFallback;
    store.insert_job(&NewJobRecord {
        id: "test".into(),
        source_url: source_url.to_string(),
        title: "Film".into(),
        thumbnail_url: None,
        output_dir: dir.to_string_lossy().into_owned(),
        format_profile,
        quality_target: "best".into(),
        engine_kind,
        duration_sec: Some(2.0),
    })?;
    let (tx, mut rx) = mpsc::channel(32);
    let (_stop, stop_rx) = watch::channel(StopSignal::Running);
    execute_job_pipeline(
        PipelineContext {
            job_id: "test".into(),
            media: fallback_media(source_url),
            output_dir: dir.to_owned(),
            store: store.clone(),
            tools,
            process_job: Arc::new(ProcessJob::new()?),
            http_config: HttpClientConfig::default(),
            transfer_options: TransferOptions::default(),
            stop_rx,
            initial_progress_pct: 0.,
            resume_plan: None,
            shared_regulator: None,
            shared_bandwidth_limiter: None,
        },
        tx,
    )
    .await;
    let mut last = rx.recv().await.ok_or("missing progress")?;
    while let Some(next) = rx.recv().await {
        if dir.join("trigger.sql").exists() {
            assert_ne!(next.state, "completed", "başarısız kayıt için başarı olayı");
            assert!(next.percent < 99.95);
        }
        last = next;
    }
    assert_eq!(
        fs::read_to_string(dir.join("probed"))?,
        dir.join(".vela_tmp_test/fallback_output.mp4")
            .to_string_lossy()
    );
    assert_eq!(fs::read(dir.join("Film.mp4"))?, b"other");
    if !dir.join("trigger.sql").exists() {
        assert!(!dir.join(".vela_tmp_test").exists());
    }
    Ok((store.get_job("test")?.state, last))
}

fn fallback_media(source_url: SafeHttpUrl) -> ResolvedMedia {
    let format_profile = FormatProfile::Mp4Universal;
    let subtitle_delivery = SubtitleDeliveryMode::Sidecar;
    ResolvedMedia {
        title: "Film".into(),
        sanitized_title: SanitizedFilename::from_raw("Film"),
        duration_secs: Some(2.0),
        thumbnail_url: None,
        summary: "Yedek".into(),
        engine_kind: EngineKind::YtdlpFallback,
        container: OutputContainer::Mp4,
        format_profile,
        audio_copy_ok: false,
        quality_label: "En iyi".into(),
        audio_meta: None,
        subtitles: vec![],
        subtitle_delivery,
        plan: SelectedStreamPlan::YtdlpFallback {
            source_url,
            format_profile,
            quality_max_height: None,
            audio_language: None,
            audio_prefer_original: true,
            subtitle_langs: vec!["tr".into()],
            include_auto_subs: false,
            subtitle_delivery,
        },
    }
}

#[tokio::test]
async fn rejected_fallback_leaves_the_competing_output_intact() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    fs::write(dir.path().join("reject"), b"")?;
    let (state, event) = run(dir.path()).await?;
    assert!(matches!(state, JobState::Failed { .. }));
    assert_eq!(event.state, "failed");
    assert!(event.error_message.is_some());
    assert!(!dir.path().join("Film (2).mp4").exists());
    assert!(!dir.path().join("Film.tr.srt").exists());
    Ok(())
}

#[tokio::test]
async fn fallback_reports_final_path_and_sidecar_collision() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let old = dir.path().join("Film (2).tr.srt");
    fs::write(&old, b"original")?;
    let (state, event) = run(dir.path()).await?;
    let actual = dir.path().join("Film (2).mp4");
    assert_eq!(
        state,
        JobState::Completed {
            output_path: actual.clone(),
            total_bytes: 5
        }
    );
    assert_eq!(event.output_path.as_deref(), actual.to_str());
    assert!(event.delivery_warning.is_some());
    assert!(event.error_message.is_none());
    assert_eq!(fs::read(actual)?, b"video");
    assert_eq!(fs::read(old)?, b"original");
    assert_eq!(fs::read(dir.path().join("Film (2).tr_1.srt"))?, b"sub");
    Ok(())
}

#[tokio::test]
async fn missing_subtitle_warns_without_removing_the_video() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    fs::write(dir.path().join("missing"), b"")?;
    let (state, event) = run(dir.path()).await?;
    assert!(matches!(state, JobState::Completed { .. }));
    assert!(event.delivery_warning.is_some());
    assert_eq!(fs::read(dir.path().join("Film (2).mp4"))?, b"video");
    assert!(!dir.path().join("Film (2).tr.srt").exists());
    Ok(())
}

fn fail_completion(dir: &Path) -> TestResult<()> {
    fs::write(
        dir.join("trigger.sql"),
        "
        CREATE TRIGGER reject_completion BEFORE UPDATE OF state ON jobs
        WHEN NEW.state = 'completed' BEGIN SELECT RAISE(ABORT, 'test: full'); END;",
    )?;
    Ok(())
}

fn reopen(dir: &Path) -> TestResult<JobState> {
    let store = Store::open(&dir.join("vela.db"))?;
    vela_engine::recovery::recover_interrupted_jobs(&store)?;
    assert_eq!(store.list_jobs(10)?.len(), 1);
    assert!(!dir.join("Film (3).mp4").exists());
    assert_eq!(fs::read(dir.join("Film.mp4"))?, b"other");
    Ok(store.get_job("test")?.state)
}

#[tokio::test]
async fn failed_final_write_never_announces_success_and_recovers_twice() -> TestResult<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    fail_completion(dir)?;
    let (state, ev) = run(dir).await?;
    assert_eq!(state, JobState::Verifying);
    assert_eq!(ev.state, "failed");
    assert!(ev.error_message.is_some());
    assert!(dir.join(".vela_tmp_test").is_dir());
    let actual = dir.join("Film (2).mp4");
    assert_eq!(fs::read(&actual)?, b"video");
    rusqlite::Connection::open(dir.join("vela.db"))?
        .execute_batch("DROP TRIGGER reject_completion;")?;
    for _ in 0..2 {
        assert_eq!(
            reopen(dir)?,
            JobState::Completed {
                output_path: actual.clone(),
                total_bytes: 5
            }
        );
        assert_eq!(fs::read(&actual)?, b"video");
        assert_eq!(fs::read(dir.join("Film (2).tr.srt"))?, b"sub");
        assert!(!dir.join("Film (2).tr_1.srt").exists());
    }
    Ok(())
}

#[tokio::test]
async fn changed_target_of_same_length_must_not_be_claimed() -> TestResult<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    fail_completion(dir)?;
    run(dir).await?;
    let actual = dir.join("Film (2).mp4");
    fs::write(&actual, b"other")?;
    rusqlite::Connection::open(dir.join("vela.db"))?
        .execute_batch("DROP TRIGGER reject_completion;")?;
    for _ in 0..2 {
        assert!(
            matches!(reopen(dir)?, JobState::Failed { user_message, .. } if user_message.contains("kontrol"))
        );
        assert_eq!(fs::read(&actual)?, b"other");
        assert!(dir.join(".vela_tmp_test").is_dir());
    }
    Ok(())
}

#[tokio::test]
async fn failure_to_save_candidate_stops_publication() -> TestResult<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    fs::write(
        dir.join("trigger.sql"),
        "
        CREATE TRIGGER reject_delivery BEFORE INSERT ON pending_deliveries
        BEGIN SELECT RAISE(ABORT, 'test: full'); END;",
    )?;
    let (_, ev) = run(dir).await?;
    assert_eq!(ev.state, "failed");
    assert!(!dir.join("Film (2).mp4").exists());
    Ok(())
}

#[tokio::test]
async fn moving_is_resumed_from_the_saved_candidate_only_once() -> TestResult<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    fail_completion(dir)?;
    run(dir).await?;
    let actual = dir.join("Film (2).mp4");
    let staged = dir.join(".vela_tmp_test/fallback_output.mp4");
    fs::rename(&actual, &staged)?;
    let db = rusqlite::Connection::open(dir.join("vela.db"))?;
    db.execute_batch("DROP TRIGGER reject_completion;")?;
    for _ in 0..2 {
        assert_eq!(
            reopen(dir)?,
            JobState::Completed {
                output_path: actual.clone(),
                total_bytes: 5
            }
        );
        assert_eq!(fs::read(&actual)?, b"video");
        assert!(!staged.exists());
    }
    Ok(())
}

#[tokio::test]
async fn replacing_file_even_with_identical_content_requires_review() -> TestResult<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    fail_completion(dir)?;
    run(dir).await?;
    let actual = dir.join("Film (2).mp4");
    fs::rename(&actual, dir.join("moved.mp4"))?;
    fs::write(&actual, b"video")?;
    rusqlite::Connection::open(dir.join("vela.db"))?
        .execute_batch("DROP TRIGGER reject_completion;")?;
    for _ in 0..2 {
        assert!(matches!(reopen(dir)?, JobState::Failed { .. }));
        assert_eq!(fs::read(&actual)?, b"video");
        assert_eq!(fs::read(dir.join("moved.mp4"))?, b"video");
        let store = Store::open(&dir.join("vela.db"))?;
        assert!(store
            .update_job_state("test", &JobState::Queued, 0, 0, 0.)
            .is_err());
    }
    Ok(())
}

#[tokio::test]
async fn pending_delivery_is_preserved_if_journal_cleanup_fails() -> TestResult<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    fs::write(
        dir.join("trigger.sql"),
        "
        CREATE TRIGGER reject_deletion BEFORE DELETE ON pending_deliveries
        BEGIN SELECT RAISE(ABORT, 'test: full'); END;",
    )?;
    let (state, ev) = run(dir).await?;
    assert_eq!(state, JobState::Verifying);
    assert_eq!(ev.state, "failed");
    let db = rusqlite::Connection::open(dir.join("vela.db"))?;
    assert_eq!(
        db.query_row("SELECT count(*) FROM pending_deliveries", [], |r| r
            .get::<_, i64>(0))?,
        1
    );
    db.execute_batch("DROP TRIGGER reject_deletion;")?;
    for _ in 0..2 {
        assert!(matches!(reopen(dir)?, JobState::Completed { .. }));
        assert_eq!(
            db.query_row("SELECT count(*) FROM pending_deliveries", [], |r| r
                .get::<_, i64>(0))?,
            0
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_blocked_delivery_does_not_block_other_recovery() -> TestResult<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    fail_completion(dir)?;
    run(dir).await?;
    let store = Store::open(&dir.join("vela.db"))?;
    store.insert_job(&NewJobRecord {
        id: "another".into(),
        source_url: "https://example.org/clip".into(),
        title: "Bekleyen".into(),
        thumbnail_url: None,
        output_dir: dir.to_string_lossy().into_owned(),
        format_profile: FormatProfile::Mp4Universal,
        quality_target: "best".into(),
        engine_kind: EngineKind::NativeDirect,
        duration_sec: None,
    })?;
    assert!(vela_engine::recovery::recover_interrupted_jobs(&store).is_err());
    assert_eq!(store.get_job("another")?.state, JobState::Paused);
    assert!(store.get_job("test")?.delivery_pending);
    assert_eq!(store.get_job("test")?.state, JobState::Verifying);
    Ok(())
}

#[tokio::test]
async fn fallback_rejects_wrong_container_and_short_duration_before_delivery() -> TestResult<()> {
    let wrong_container = tempfile::tempdir()?;
    fs::write(
        wrong_container.path().join("probe_json"),
        r#"{"streams":[{"codec_type":"video","codec_name":"h264"}],"format":{"format_name":"matroska,webm","duration":"2.0"}}"#,
    )?;
    let (state, event) = run(wrong_container.path()).await?;
    assert!(matches!(state, JobState::Failed { .. }));
    assert_eq!(event.state, "failed");
    assert!(!wrong_container.path().join("Film (2).mp4").exists());

    let truncated = tempfile::tempdir()?;
    fs::write(
        truncated.path().join("probe_json"),
        r#"{"streams":[{"codec_type":"video","codec_name":"h264","duration":"0.4"}],"format":{"format_name":"mov,mp4,m4a,3gp,3g2,mj2","duration":"0.4"}}"#,
    )?;
    let (state, event) = run(truncated.path()).await?;
    assert!(matches!(state, JobState::Failed { .. }));
    assert_eq!(event.state, "failed");
    assert!(event
        .error_message
        .as_deref()
        .is_some_and(|m| m.contains("eksik")));
    assert!(!truncated.path().join("Film (2).mp4").exists());
    Ok(())
}
