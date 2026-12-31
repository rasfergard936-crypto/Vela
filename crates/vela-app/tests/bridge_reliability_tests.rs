use std::path::{Path, PathBuf};
use std::sync::Arc;

use tracing_subscriber::util::SubscriberInitExt;
use vela_app::bridge::{
    classify_bridge_resolve_error, evict_stale_bridge_previews, has_sensitive_bridge_headers,
    now_unix_ms, run_bridge_housekeeping, BridgeErrorDisposition, BRIDGE_CONSUMED_RETENTION_MS,
    BRIDGE_PREVIEW_MAX_AGE_MS,
};
use vela_app::commands::dismiss_resolved_media;
use vela_app::job_runner::{persist_job_for_entry, PersistedJobStart, BRIDGE_CLAIM_EXPIRED_MSG};
use vela_app::logging::{build_file_subscriber, RotatingFileWriter, RotatingLogConfig};
use vela_app::settings::load_app_settings;
use vela_app::state::{AppState, ResolvedEntry};
use vela_core::bridge::BridgeAction;
use vela_core::error::CoreError;
use vela_core::media_catalog::ResolvedCatalog;
use vela_core::media_select::{ResolvedMedia, SelectedStreamPlan};
use vela_core::path::SanitizedFilename;
use vela_core::tracks::{MediaSelection, SubtitleDeliveryMode};
use vela_core::types::{EngineKind, FormatProfile, OutputContainer};
use vela_core::url::SafeHttpUrl;
use vela_engine::error::EngineError;
use vela_store::{BridgeInboxResultKind, BridgeInboxStatus, NewBridgeInboxItem, Store};
use vela_tools::error::ToolError;
use vela_tools::paths::ToolPaths;
use vela_tools::win_job::ProcessJob;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_app_rel_{label}_{nanos}"));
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

fn sample_entry(
    url: SafeHttpUrl,
    inbox_id: Option<&str>,
    claim_token: Option<&str>,
) -> ResolvedEntry {
    let media = ResolvedMedia {
        title: "Bridge Video".to_string(),
        sanitized_title: SanitizedFilename::from_raw("Bridge Video"),
        duration_secs: Some(12.0),
        thumbnail_url: None,
        summary: "1080p · MP4".to_string(),
        engine_kind: EngineKind::NativeDirect,
        container: OutputContainer::Mp4,
        format_profile: FormatProfile::Mp4Universal,
        audio_copy_ok: true,
        quality_label: "1080p".to_string(),
        audio_meta: None,
        subtitles: Vec::new(),
        subtitle_delivery: SubtitleDeliveryMode::Embed,
        plan: SelectedStreamPlan::DirectSeparate {
            video_url: url.clone(),
            audio_url: None,
            video_headers: Vec::new(),
            audio_headers: Vec::new(),
            expected_video_bytes: None,
            expected_audio_bytes: None,
        },
    };
    ResolvedEntry {
        source_url: url.as_str().to_string(),
        catalog: ResolvedCatalog::SingleSource {
            media: Box::new(media.clone()),
            direct_url: Some(url),
            headers: Vec::new(),
        },
        selection: MediaSelection {
            format_profile: FormatProfile::Mp4Universal,
            quality_id: None,
            audio_track_id: None,
            subtitle_ids: Vec::new(),
            subtitle_delivery: SubtitleDeliveryMode::Embed,
        },
        media,
        bridge_inbox_id: inbox_id.map(str::to_string),
        bridge_claim_token: claim_token.map(str::to_string),
        requires_recapture_before_checkpoint: false,
    }
}

#[tokio::test]
async fn preview_uses_inbox_id_keeps_zero_jobs_until_start_and_respects_dismissal() {
    let tmp = TempDirGuard::new("preview_lifecycle").expect("temp dir");
    let store = Arc::new(Store::open(&tmp.path().join("vela.db")).unwrap());
    let state = AppState::new(
        Arc::clone(&store),
        ToolPaths::from_bin_dir(tmp.path().join("bin")),
        Arc::new(ProcessJob::new().unwrap()),
        tmp.path().to_path_buf(),
        tmp.path().join("dl"),
        tmp.path().join("logs"),
    );

    store
        .enqueue_bridge_item(&NewBridgeInboxItem {
            id: "inbox-preview-1".to_string(),
            source_url: "https://cdn.example.com/video.mp4?token=CANARY_QUERY_1".to_string(),
            base_url: None,
            page_url: None,
            title: "Preview Only".to_string(),
            headers_json: r#"[["Authorization","Bearer CANARY_AUTH_1"]]"#.to_string(),
            subtitles_json: "[]".to_string(),
            manifest_body: Some("#EXTM3U\n#CANARY_BODY_1".to_string()),
            is_drm: false,
            drm_reason: None,
            action: BridgeAction::Preview,
            request_id: Some("req-prev-lifecycle".to_string()),
            payload_hash: Some("hash-1".to_string()),
        })
        .unwrap();

    let now = now_unix_ms();
    let claimed = store
        .claim_next_pending_bridge_item("claim-p1", 60_000, now)
        .unwrap()
        .unwrap();
    assert_eq!(claimed.id, "inbox-preview-1");
    assert!(has_sensitive_bridge_headers(&claimed.headers_json));

    let url = SafeHttpUrl::parse("https://cdn.example.com/video.mp4").unwrap();
    // Preview stored under the exact same inbox_id, with 0 jobs created.
    state.resolved_cache.lock().await.insert(
        claimed.id.clone(),
        sample_entry(url, Some(&claimed.id), Some("claim-p1")),
    );
    assert!(store.list_jobs(50).unwrap().is_empty());

    // Dismiss removes cache entry, closes inbox as PreviewDismissed, and scrubs secrets.
    dismiss_resolved_media(&state, "inbox-preview-1")
        .await
        .unwrap();
    assert!(state.resolved_cache.lock().await.is_empty());
    assert!(store.list_jobs(50).unwrap().is_empty());

    let after = store.get_bridge_item("inbox-preview-1").unwrap().unwrap();
    assert_eq!(after.status, BridgeInboxStatus::Consumed);
    assert_eq!(
        after.result_kind,
        Some(BridgeInboxResultKind::PreviewDismissed)
    );
    assert_eq!(after.headers_json, "[]");
    assert_eq!(after.manifest_body, None);
}

#[tokio::test]
async fn atomic_start_from_preview_rejects_expired_claim_and_housekeeping_evicts_open_app_preview()
{
    let tmp = TempDirGuard::new("start_and_housekeeping").expect("temp dir");
    let store = Arc::new(Store::open(&tmp.path().join("vela.db")).unwrap());
    let state = AppState::new(
        Arc::clone(&store),
        ToolPaths::from_bin_dir(tmp.path().join("bin")),
        Arc::new(ProcessJob::new().unwrap()),
        tmp.path().to_path_buf(),
        tmp.path().join("dl"),
        tmp.path().join("logs"),
    );
    let settings = load_app_settings(&store, &state.default_output_dir);

    // Active preview that will be started cleanly
    store
        .enqueue_bridge_item(&NewBridgeInboxItem {
            id: "inbox-start".to_string(),
            source_url: "https://cdn.example.com/start.mp4".to_string(),
            base_url: None,
            page_url: None,
            title: "Start Me".to_string(),
            headers_json: r#"[["Cookie","sid=CANARY_CK_2"]]"#.to_string(),
            subtitles_json: "[]".to_string(),
            manifest_body: None,
            is_drm: false,
            drm_reason: None,
            action: BridgeAction::Preview,
            request_id: Some("req-start-1".to_string()),
            payload_hash: Some("hash-s1".to_string()),
        })
        .unwrap();
    let base_now = now_unix_ms();
    let _ = store
        .claim_next_pending_bridge_item("tok-start", 30_000, base_now)
        .unwrap()
        .unwrap();
    let url = SafeHttpUrl::parse("https://cdn.example.com/video.mp4").unwrap();
    let entry = sample_entry(url.clone(), Some("inbox-start"), Some("tok-start"));

    // Expired claim -> rejected, 0 jobs created
    let expired_err =
        persist_job_for_entry(&store, &entry, &settings, base_now + 40_000).unwrap_err();
    assert_eq!(expired_err, BRIDGE_CLAIM_EXPIRED_MSG);
    assert!(store.list_jobs(50).unwrap().is_empty());

    // Valid claim -> creates 1 job atomically; second attempt returns AlreadyCreated
    let first = persist_job_for_entry(&store, &entry, &settings, base_now + 10_000).unwrap();
    let first_job_id = match first {
        PersistedJobStart::Created { job_id, .. } => job_id,
        other => panic!("expected Created, got {other:?}"),
    };
    let second = persist_job_for_entry(&store, &entry, &settings, base_now + 11_000).unwrap();
    match second {
        PersistedJobStart::AlreadyCreated { job_id, .. } => assert_eq!(job_id, first_job_id),
        other => panic!("expected AlreadyCreated, got {other:?}"),
    }
    assert_eq!(store.list_jobs(50).unwrap().len(), 1);

    // Open-app housekeeping expires stale pending previews, scrubs secrets, and evicts from cache
    store
        .enqueue_bridge_item(&NewBridgeInboxItem {
            id: "inbox-aging".to_string(),
            source_url: "https://cdn.example.com/aging.mp4".to_string(),
            base_url: None,
            page_url: None,
            title: "Aging Preview".to_string(),
            headers_json: r#"[["Authorization","Bearer CANARY_AGING"]]"#.to_string(),
            subtitles_json: "[]".to_string(),
            manifest_body: Some("#EXTM3U\n#CANARY_AGING_BODY".to_string()),
            is_drm: false,
            drm_reason: None,
            action: BridgeAction::Preview,
            request_id: Some("req-aging".to_string()),
            payload_hash: Some("hash-aging".to_string()),
        })
        .unwrap();
    let aging_rec = store
        .claim_next_pending_bridge_item("tok-aging", BRIDGE_PREVIEW_MAX_AGE_MS, base_now)
        .unwrap()
        .unwrap();
    state.resolved_cache.lock().await.insert(
        aging_rec.id.clone(),
        sample_entry(url, Some(&aging_rec.id), Some("tok-aging")),
    );

    let future_now = aging_rec.created_at + BRIDGE_PREVIEW_MAX_AGE_MS + 1_000;
    let stats = run_bridge_housekeeping(&store, future_now);
    assert_eq!(stats.expired_pending, 1);
    let evicted = evict_stale_bridge_previews(&state).await;
    assert_eq!(evicted, 1);
    assert!(state.resolved_cache.lock().await.is_empty());

    let expired_row = store.get_bridge_item("inbox-aging").unwrap().unwrap();
    assert_eq!(
        expired_row.result_kind,
        Some(BridgeInboxResultKind::Expired)
    );
    assert_eq!(expired_row.headers_json, "[]");
    assert_eq!(expired_row.manifest_body, None);

    // After 24h retention passes, consumed rows are purged.
    let purge_now = future_now + BRIDGE_CONSUMED_RETENTION_MS + 1_000;
    let purge_stats = run_bridge_housekeeping(&store, purge_now);
    assert!(purge_stats.purged_consumed >= 2);
}

#[test]
fn canary_secrets_never_appear_in_vela_log() {
    let tmp = TempDirGuard::new("canary_log").expect("temp dir");
    let writer =
        RotatingFileWriter::new(RotatingLogConfig::default_in_dir(tmp.path().to_path_buf()))
            .expect("writer");
    let subscriber = build_file_subscriber(writer);

    let _guard = subscriber.set_default();
    tracing::warn!(
        target: "vela_app",
        url = "https://cdn.example.com/v.m3u8?token=CANARY_QUERY_TOKEN_99",
        header = "Authorization: Bearer CANARY_BEARER_99",
        cookie = "Cookie: session=CANARY_COOKIE_99",
        manifest = "#EXTM3U\n#EXT-X-KEY:URI=\"https://k.example.com/?k=CANARY_KEY_99\"\nCANARY_MANIFEST_99",
        "bridge resolve error"
    );

    let log_text = std::fs::read_to_string(tmp.path().join("vela.log")).expect("read log");
    assert!(log_text.contains("https://cdn.example.com/v.m3u8"));
    for canary in [
        "CANARY_QUERY_TOKEN_99",
        "CANARY_BEARER_99",
        "CANARY_COOKIE_99",
        "CANARY_KEY_99",
        "CANARY_MANIFEST_99",
    ] {
        assert!(
            !log_text.contains(canary),
            "canary {canary} leaked into vela.log:\n{log_text}"
        );
    }
}

#[test]
fn bridge_resolve_error_classification_separates_drm_expired_retryable_and_permanent() {
    assert_eq!(
        classify_bridge_resolve_error(&EngineError::Core(CoreError::DrmProtected(
            "widevine".into()
        ))),
        BridgeErrorDisposition::DrmBlocked
    );
    assert_eq!(
        classify_bridge_resolve_error(&EngineError::Tool(ToolError::DrmProtected(
            "fairplay".into()
        ))),
        BridgeErrorDisposition::DrmBlocked
    );
    assert_eq!(
        classify_bridge_resolve_error(&EngineError::HttpStatus {
            status: 403,
            url: "https://cdn.example.com/a.m3u8".into(),
        }),
        BridgeErrorDisposition::Expired
    );
    assert_eq!(
        classify_bridge_resolve_error(&EngineError::HttpStatus {
            status: 503,
            url: "https://cdn.example.com/a.m3u8".into(),
        }),
        BridgeErrorDisposition::Retryable
    );
    assert_eq!(
        classify_bridge_resolve_error(&EngineError::Tool(ToolError::Timeout {
            tool: "yt-dlp".into(),
            secs: 45,
        })),
        BridgeErrorDisposition::Retryable
    );
    assert_eq!(
        classify_bridge_resolve_error(&EngineError::Core(CoreError::UnfinishedStream)),
        BridgeErrorDisposition::PermanentError
    );
    assert_eq!(
        classify_bridge_resolve_error(&EngineError::HttpStatus {
            status: 404,
            url: "https://cdn.example.com/missing.m3u8".into(),
        }),
        BridgeErrorDisposition::PermanentError
    );
}
