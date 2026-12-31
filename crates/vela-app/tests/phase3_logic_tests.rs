use std::collections::HashSet;
use std::path::{Path, PathBuf};

use vela_app::desktop::{build_job_notification, decide_window_close_action, CloseAction};
use vela_app::rename::{apply_resolved_rename, rename_persisted_job};
use vela_app::settings::{load_app_settings, save_app_settings, AppSettingsDto};
use vela_app::state::ResolvedEntry;
use vela_core::error::ErrorCode;
use vela_core::media_select::{ResolvedMedia, SelectedStreamPlan};
use vela_core::path::SanitizedFilename;
use vela_core::state::JobState;
use vela_core::types::{EngineKind, FormatProfile, OutputContainer, SpeedProfile, ThemeMode};
use vela_core::url::SafeHttpUrl;
use vela_store::models::NewJobRecord;
use vela_store::Store;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_p3_{label}_{nanos}"));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn settings_defaults_legacy_migration_roundtrip_and_safe_dir_validation() {
    let temp = TempDirGuard::new("settings").expect("temp dir");
    let default_dir = temp.path().join("DefaultDownloads");
    std::fs::create_dir_all(&default_dir).expect("create default dir");
    let custom_dir = temp.path().join("CustomDownloads");

    let store = Store::open_in_memory().expect("store");
    let initial = load_app_settings(&store, &default_dir);
    assert_eq!(initial.theme, ThemeMode::Obsidian);
    assert_eq!(initial.default_format_profile, FormatProfile::Mp4Universal);
    assert_eq!(initial.speed_profile, SpeedProfile::Smart);
    assert_eq!(initial.max_bandwidth_mbps, None);
    assert!(initial.notifications_enabled);
    assert_eq!(initial.download_dir, default_dir.to_string_lossy().as_ref());

    // Legacy transfer_settings migration when app_settings is absent
    store
        .set_setting(
            "transfer_settings",
            &serde_json::json!({
                "speed_profile": "fast",
                "max_bandwidth_mbps": 10
            }),
        )
        .expect("set legacy");
    let migrated = load_app_settings(&store, &default_dir);
    assert_eq!(migrated.speed_profile, SpeedProfile::Fast);
    assert_eq!(migrated.max_bandwidth_mbps, Some(10));
    assert_eq!(migrated.theme, ThemeMode::Obsidian);

    // Save valid full settings
    let next = AppSettingsDto {
        download_dir: custom_dir.to_string_lossy().into_owned(),
        default_format_profile: FormatProfile::MkvOriginal,
        speed_profile: SpeedProfile::Gentle,
        max_bandwidth_mbps: Some(5),
        theme: ThemeMode::Paper,
        notifications_enabled: false,
        audio_preference: vela_core::tracks::AudioLanguagePreference::Original,
        default_subtitle_lang: None,
        subtitle_delivery: vela_core::tracks::SubtitleDeliveryMode::Embed,
    };
    let saved = save_app_settings(&store, &next, &default_dir).expect("save settings");
    assert_eq!(saved.theme, ThemeMode::Paper);
    assert_eq!(saved.default_format_profile, FormatProfile::MkvOriginal);
    assert_eq!(saved.speed_profile, SpeedProfile::Gentle);
    assert_eq!(saved.max_bandwidth_mbps, Some(5));
    assert!(!saved.notifications_enabled);
    assert!(custom_dir.is_dir());

    let reloaded = load_app_settings(&store, &default_dir);
    assert_eq!(reloaded, saved);

    // Reject forbidden paths
    #[cfg(windows)]
    let bad_paths: &[&str] = &[
        r"C:\",
        r"\\server\share\vid",
        r"C:\Windows\System32",
        "bad\0path",
    ];
    #[cfg(not(windows))]
    let bad_paths: &[&str] = &["/", "/etc", "/usr/bin", "relative/dir", "bad\0path"];
    for bad in bad_paths {
        let mut bad_dto = saved.clone();
        bad_dto.download_dir = (*bad).to_string();
        assert!(
            save_app_settings(&store, &bad_dto, &default_dir).is_err(),
            "expected {bad} to be rejected"
        );
    }

    if let Some(data_dir) = test_vela_data_dir() {
        let mut vela_dir = saved.clone();
        vela_dir.download_dir = data_dir
            .join("Vela")
            .join("bin")
            .to_string_lossy()
            .into_owned();
        assert!(save_app_settings(&store, &vela_dir, &default_dir).is_err());
    }
}

fn test_vela_data_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(xdg));
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|home| PathBuf::from(home).join(".local").join("share"))
    }
}

#[test]
fn inline_rename_sanitizes_resolved_media_and_renames_persisted_jobs_and_files() {
    let temp = TempDirGuard::new("rename").expect("temp dir");
    let out_dir = temp.path().join("out");
    std::fs::create_dir_all(&out_dir).expect("create out dir");

    let url = SafeHttpUrl::parse("https://example.com/v.mp4").expect("url");
    let sample_media = ResolvedMedia {
        title: "Original".to_string(),
        sanitized_title: SanitizedFilename::from_raw("Original"),
        duration_secs: Some(12.0),
        thumbnail_url: None,
        summary: "1080p".to_string(),
        engine_kind: EngineKind::NativeDirect,
        container: OutputContainer::Mp4,
        format_profile: FormatProfile::Mp4Universal,
        audio_copy_ok: true,
        quality_label: "1080p".to_string(),
        audio_meta: None,
        subtitles: Vec::new(),
        subtitle_delivery: vela_core::tracks::SubtitleDeliveryMode::Embed,
        plan: SelectedStreamPlan::YtdlpFallback {
            source_url: url.clone(),
            format_profile: FormatProfile::Mp4Universal,
            quality_max_height: None,
            audio_language: None,
            audio_prefer_original: true,
            subtitle_langs: Vec::new(),
            include_auto_subs: false,
            subtitle_delivery: vela_core::tracks::SubtitleDeliveryMode::Embed,
        },
    };
    let mut entry = ResolvedEntry {
        source_url: url.as_str().to_string(),
        catalog: vela_core::media_catalog::ResolvedCatalog::SingleSource {
            media: Box::new(sample_media.clone()),
            direct_url: Some(url),
            headers: Vec::new(),
        },
        selection: vela_core::tracks::MediaSelection {
            format_profile: FormatProfile::Mp4Universal,
            quality_id: None,
            audio_track_id: None,
            subtitle_ids: Vec::new(),
            subtitle_delivery: vela_core::tracks::SubtitleDeliveryMode::Embed,
        },
        media: sample_media,
        bridge_inbox_id: None,
        bridge_claim_token: None,
        requires_recapture_before_checkpoint: false,
    };

    assert!(apply_resolved_rename(&mut entry, "   ").is_err());
    let clean = apply_resolved_rename(&mut entry, "My: Bad*Title?").expect("sanitize");
    assert_eq!(clean.as_str(), "My Bad Title");
    assert_eq!(entry.media.title, "My Bad Title");
    assert_eq!(entry.media.sanitized_title.as_str(), "My Bad Title");

    let reserved = apply_resolved_rename(&mut entry, "CON").expect("reserved");
    assert_eq!(reserved.as_str(), "_CON");

    let store = Store::open_in_memory().expect("store");
    let mk_job = |id: &str, title: &str| NewJobRecord {
        id: id.to_string(),
        source_url: "https://example.com/v.mp4".to_string(),
        title: title.to_string(),
        thumbnail_url: None,
        output_dir: out_dir.to_string_lossy().into_owned(),
        format_profile: FormatProfile::Mp4Universal,
        quality_target: "best".to_string(),
        engine_kind: EngineKind::NativeDirect,
        duration_sec: Some(10.0),
    };

    // Paused job rename
    store
        .insert_job(&mk_job("j-paused", "Old Paused"))
        .expect("ins");
    store
        .update_job_state("j-paused", &JobState::Paused, 100, 50, 50.0)
        .expect("pause");
    let active = HashSet::from(["j-active".to_string()]);
    let paused_updated = rename_persisted_job(&store, &active, "j-paused", "New: Paused*Name")
        .expect("rename paused");
    assert_eq!(paused_updated.title, "New Paused Name");

    // Active job cannot be renamed
    store
        .insert_job(&mk_job("j-active", "Active"))
        .expect("ins");
    assert!(rename_persisted_job(&store, &active, "j-active", "Other").is_err());

    // Completed job renames file on disk and handles collision uniquely
    let old_file = out_dir.join("Old Done.mp4");
    std::fs::write(&old_file, b"video-bytes").expect("write old file");
    let collision = out_dir.join("Target Name.mp4");
    std::fs::write(&collision, b"existing").expect("write collision");

    store
        .insert_job(&mk_job("j-done", "Old Done"))
        .expect("ins");
    store
        .update_job_state(
            "j-done",
            &JobState::Completed {
                output_path: old_file.clone(),
                total_bytes: 11,
            },
            11,
            11,
            100.0,
        )
        .expect("complete");

    let done_updated =
        rename_persisted_job(&store, &active, "j-done", "Target*Name").expect("rename done");
    assert_eq!(done_updated.title, "Target Name");
    let new_path = PathBuf::from(done_updated.output_path.expect("new output path"));
    assert!(new_path.is_file());
    assert!(!old_file.exists());
    assert_eq!(
        new_path.file_name().and_then(|n| n.to_str()),
        Some("Target Name (2).mp4")
    );

    // Strip duplicate trailing .mp4 and rename sidecar .srt files together
    let srt_src = out_dir.join("Target Name (2).tr.srt");
    std::fs::write(&srt_src, b"1\n00:00:00,000 --> 00:00:01,000\nHi\n").expect("write srt");
    let renamed_dup_ext =
        rename_persisted_job(&store, &active, "j-done", "Final Movie.mp4").expect("rename dup ext");
    let dup_ext_path = PathBuf::from(renamed_dup_ext.output_path.expect("path"));
    assert_eq!(
        dup_ext_path.file_name().and_then(|n| n.to_str()),
        Some("Final Movie.mp4")
    );
    assert!(!srt_src.exists(), "old sidecar srt must be renamed");
    assert!(
        out_dir.join("Final Movie.tr.srt").is_file(),
        "new sidecar srt must exist"
    );
}

#[test]
fn desktop_tray_close_and_notification_policies_match_spec() {
    assert_eq!(decide_window_close_action(0, false), CloseAction::ExitApp);
    assert_eq!(
        decide_window_close_action(2, false),
        CloseAction::HideToTray
    );
    assert_eq!(decide_window_close_action(2, true), CloseAction::ExitApp);

    // Completed & unfocused & enabled -> toast
    let ok_toast =
        build_job_notification("completed", "Clip", None, false, true).expect("completed toast");
    assert_eq!(ok_toast.title, "İndirme Tamamlandı");
    assert!(ok_toast.body.contains("Clip"));

    // Failed & unfocused & enabled -> toast
    let err_toast = build_job_notification("failed", "Clip", Some("403 Forbidden"), false, true)
        .expect("failed toast");
    assert_eq!(err_toast.title, "İndirme Başarısız");
    assert!(err_toast.body.contains("403 Forbidden"));

    // Focused or disabled or non-terminal -> None
    assert!(build_job_notification("completed", "Clip", None, true, true).is_none());
    assert!(build_job_notification("completed", "Clip", None, false, false).is_none());
    assert!(build_job_notification("downloading", "Clip", None, false, true).is_none());
    assert!(build_job_notification("paused", "Clip", None, false, true).is_none());
    assert!(build_job_notification("cancelled", "Clip", None, false, true).is_none());

    let _ = ErrorCode::NetworkFailed;
}

#[tokio::test]
async fn try_register_active_job_prevents_duplicate_resume_race() {
    use std::sync::Arc;
    use tokio::sync::watch;
    use vela_app::state::AppState;
    use vela_engine::rate_control::StopSignal;
    use vela_tools::paths::ToolPaths;
    use vela_tools::win_job::ProcessJob;

    let temp = TempDirGuard::new("dup_reg").expect("temp");
    let store = Arc::new(Store::open_in_memory().expect("store"));
    let tools = ToolPaths::from_bin_dir(temp.path().join("bin"));
    let pjob = Arc::new(ProcessJob::new().expect("job"));
    let state = AppState::new(
        store,
        tools,
        pjob,
        temp.path().to_path_buf(),
        temp.path().to_path_buf(),
        temp.path().join("logs"),
    );

    let (tx1, _rx1) = watch::channel(StopSignal::Running);
    let (tx2, _rx2) = watch::channel(StopSignal::Running);
    assert!(
        state
            .try_register_active_job("job-x".to_string(), tx1)
            .await
    );
    assert!(
        !state
            .try_register_active_job("job-x".to_string(), tx2)
            .await
    );
    assert_eq!(state.active_job_count(), 1);
}

#[test]
fn delete_persisted_job_rejects_active_cleans_temp_and_keeps_final_media() {
    use vela_app::commands::delete_persisted_job;

    let temp = TempDirGuard::new("del_job").expect("temp");
    let out_dir = temp.path().join("out");
    std::fs::create_dir_all(&out_dir).expect("out");
    let store = Store::open_in_memory().expect("store");
    let mk_job = |id: &str| NewJobRecord {
        id: id.to_string(),
        source_url: "https://example.com/v.mp4".to_string(),
        title: id.to_string(),
        thumbnail_url: None,
        output_dir: out_dir.to_string_lossy().into_owned(),
        format_profile: FormatProfile::Mp4Universal,
        quality_target: "best".to_string(),
        engine_kind: EngineKind::NativeDirect,
        duration_sec: None,
    };

    store.insert_job(&mk_job("j-act")).expect("ins");
    store.insert_job(&mk_job("j-fail")).expect("ins");
    store.insert_job(&mk_job("j-done")).expect("ins");

    let final_mp4 = out_dir.join("j-done.mp4");
    std::fs::write(&final_mp4, b"final-video").expect("write final");
    let tmp_fail = out_dir.join(".vela_tmp_j-fail");
    std::fs::create_dir_all(&tmp_fail).expect("tmp fail");
    std::fs::write(tmp_fail.join("seg_0.ts"), b"partial").expect("partial");

    store
        .update_job_state(
            "j-fail",
            &JobState::Failed {
                code: ErrorCode::NetworkFailed,
                user_message: "boom".to_string(),
            },
            100,
            10,
            10.0,
        )
        .expect("fail");
    store
        .update_job_state(
            "j-done",
            &JobState::Completed {
                output_path: final_mp4.clone(),
                total_bytes: 11,
            },
            11,
            11,
            100.0,
        )
        .expect("complete");

    let active = HashSet::from(["j-act".to_string()]);
    assert!(delete_persisted_job(&store, &active, "j-act").is_err());

    delete_persisted_job(&store, &active, "j-fail").expect("delete failed");
    assert!(!tmp_fail.exists());
    assert!(store.get_job("j-fail").is_err());

    delete_persisted_job(&store, &active, "j-done").expect("delete completed");
    assert!(store.get_job("j-done").is_err());
    assert!(final_mp4.is_file(), "completed final media must be kept");
}

#[test]
fn deleting_a_review_record_preserves_files_and_open_delivery_cannot_be_deleted(
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDirGuard::new("delivery")?;
    let dir = tmp.path();
    let store = Store::open_in_memory()?;
    store.insert_job(&NewJobRecord {
        id: "review".into(),
        source_url: "https://example.com/v.mp4".into(),
        title: "Film".into(),
        thumbnail_url: None,
        output_dir: dir.to_string_lossy().into_owned(),
        format_profile: FormatProfile::Mp4Universal,
        quality_target: "best".into(),
        engine_kind: EngineKind::NativeDirect,
        duration_sec: None,
    })?;
    store.update_job_state("review", &JobState::Verifying, 5, 5, 99.5)?;
    let work = dir.join(".vela_tmp_review");
    std::fs::create_dir(&work)?;
    let staged = work.join("muxed.mp4");
    let target = dir.join("Film.mp4");
    std::fs::write(&staged, b"video")?;
    std::fs::write(&target, b"other")?;
    let d = vela_store::PendingDelivery {
        job_id: "review".into(),
        staged_path: staged.to_string_lossy().into_owned(),
        target_path: target.to_string_lossy().into_owned(),
        verified_bytes: 5,
        fingerprint: "test".into(),
        warning: None,
    };
    store.begin_delivery(&d)?;
    let remove = || vela_app::commands::delete_persisted_job(&store, &HashSet::new(), "review");
    assert!(remove().is_err());
    store.hold_delivery(&d, "Klasörü kontrol edin.".into())?;
    assert!(rename_persisted_job(&store, &HashSet::new(), "review", "Yeni").is_err());
    remove()?;
    assert!(store.get_job("review").is_err());
    assert_eq!(std::fs::read(staged)?, b"video");
    assert_eq!(std::fs::read(target)?, b"other");
    Ok(())
}
