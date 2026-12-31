use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use vela_bridge::error::BridgeError;
use vela_bridge::handler::BridgeHandler;
use vela_bridge::launcher::{AppLauncher, LaunchOutcome};
use vela_core::bridge::{BridgeAction, BridgeRequest, BridgeResponse};
use vela_core::types::{EngineKind, FormatProfile};
use vela_store::models::NewJobRecord;
use vela_store::{BridgeJobCommit, Store};

struct CountingLauncher(Arc<AtomicUsize>);

impl AppLauncher for CountingLauncher {
    fn wakeup_or_launch(&self) -> Result<LaunchOutcome, BridgeError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(LaunchOutcome::Signaled)
    }
}

fn make_enqueue(url: &str, action: BridgeAction, request_id: Option<&str>) -> BridgeRequest {
    BridgeRequest::EnqueueMedia {
        source_url: url.to_string(),
        base_url: None,
        page_url: Some("https://watch.example.com/1".to_string()),
        title: Some("Sample Video".to_string()),
        headers: vec![],
        manifest_body: None,
        eme_encrypted: false,
        action,
        subtitles: vec![],
        request_id: request_id.map(str::to_string),
    }
}

#[test]
fn same_request_id_deduplicates_lost_response_and_rejects_conflicting_payload() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let launches = Arc::new(AtomicUsize::new(0));
    let handler = BridgeHandler::new(
        Arc::clone(&store),
        CountingLauncher(Arc::clone(&launches)),
        "1.3.0",
    );

    let first = handler.handle(make_enqueue(
        "https://cdn.example.com/movie.mp4",
        BridgeAction::Download,
        Some("req-idempotent-1"),
    ));
    let first_id = match first {
        BridgeResponse::Enqueued {
            inbox_id,
            vela_launched: true,
            ..
        } => inbox_id,
        other => panic!("unexpected first response: {other:?}"),
    };
    assert_eq!(launches.load(Ordering::SeqCst), 1);

    // Lost response retry while pending -> returns exact same inbox_id, 1 row in DB.
    let retry = handler.handle(make_enqueue(
        "https://cdn.example.com/movie.mp4",
        BridgeAction::Download,
        Some("req-idempotent-1"),
    ));
    match retry {
        BridgeResponse::Enqueued { inbox_id, .. } => assert_eq!(inbox_id, first_id),
        other => panic!("unexpected retry response: {other:?}"),
    }
    assert_eq!(store.list_pending_bridge_items().unwrap().len(), 1);

    // Reusing the same request_id with a different URL -> request_id_conflict, no extra launch or row!
    let launches_before = launches.load(Ordering::SeqCst);
    let conflict = handler.handle(make_enqueue(
        "https://cdn.example.com/different.mp4",
        BridgeAction::Download,
        Some("req-idempotent-1"),
    ));
    assert!(matches!(
        conflict,
        BridgeResponse::Error { ref code, .. } if code == "request_id_conflict"
    ));
    assert_eq!(launches.load(Ordering::SeqCst), launches_before);
    assert_eq!(store.list_pending_bridge_items().unwrap().len(), 1);

    // Two deliberate sends (distinct request_ids) of the same URL create two distinct inbox rows.
    let second_deliberate = handler.handle(make_enqueue(
        "https://cdn.example.com/movie.mp4",
        BridgeAction::Download,
        Some("req-idempotent-2"),
    ));
    let second_id = match second_deliberate {
        BridgeResponse::Enqueued { inbox_id, .. } => inbox_id,
        other => panic!("unexpected second send: {other:?}"),
    };
    assert_ne!(second_id, first_id);
    assert_eq!(store.list_pending_bridge_items().unwrap().len(), 2);
}

#[test]
fn retry_after_job_completion_and_history_clear_still_deduplicates_without_rewaking() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let launches = Arc::new(AtomicUsize::new(0));
    let handler = BridgeHandler::new(
        Arc::clone(&store),
        CountingLauncher(Arc::clone(&launches)),
        "1.3.0",
    );

    let first = handler.handle(make_enqueue(
        "https://cdn.example.com/ep5.mp4",
        BridgeAction::Download,
        Some("req-after-clear"),
    ));
    let inbox_id = match first {
        BridgeResponse::Enqueued { inbox_id, .. } => inbox_id,
        other => panic!("unexpected: {other:?}"),
    };
    assert_eq!(launches.load(Ordering::SeqCst), 1);

    let claimed = store
        .claim_next_pending_bridge_item("tok-1", 30_000, 1_000)
        .unwrap()
        .unwrap();
    assert_eq!(claimed.id, inbox_id);
    store
        .consume_bridge_item_and_insert_job(BridgeJobCommit {
            inbox_id: &inbox_id,
            claim_token: "tok-1",
            now_ms: 2_000,
            job: &NewJobRecord {
                id: "job-ep5".to_string(),
                source_url: "https://cdn.example.com/ep5.mp4".to_string(),
                title: "Sample Video".to_string(),
                thumbnail_url: None,
                output_dir: "/tmp/out".to_string(),
                format_profile: FormatProfile::Mp4Universal,
                quality_target: "best".to_string(),
                engine_kind: EngineKind::NativeDirect,
                duration_sec: None,
            },
            selection_json: None,
        })
        .unwrap();
    store.delete_job("job-ep5").unwrap();

    // Late retry after history cleared: returns same inbox_id, 0 pending items, no duplicate wakeup!
    let retry = handler.handle(make_enqueue(
        "https://cdn.example.com/ep5.mp4",
        BridgeAction::Download,
        Some("req-after-clear"),
    ));
    match retry {
        BridgeResponse::Enqueued {
            inbox_id: got,
            vela_launched: true,
            ..
        } => assert_eq!(got, inbox_id),
        other => panic!("unexpected retry: {other:?}"),
    }
    assert_eq!(launches.load(Ordering::SeqCst), 1);
    assert!(store.list_pending_bridge_items().unwrap().is_empty());
}

#[test]
fn legacy_client_without_request_id_remains_compatible() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let launches = Arc::new(AtomicUsize::new(0));
    let handler = BridgeHandler::new(
        Arc::clone(&store),
        CountingLauncher(Arc::clone(&launches)),
        "1.3.0",
    );

    let legacy_req: BridgeRequest = serde_json::from_str(
        r#"{"op":"enqueue_media","source_url":"https://cdn.example.com/legacy.mp4","action":"preview"}"#,
    )
    .unwrap();
    let resp = handler.handle(legacy_req);
    assert!(matches!(resp, BridgeResponse::Enqueued { .. }));
    assert_eq!(store.list_pending_bridge_items().unwrap().len(), 1);
}
