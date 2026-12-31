use std::path::PathBuf;

use rusqlite::Connection;
use vela_core::bridge::BridgeAction;
use vela_store::bridge_inbox::{BridgeInboxStatus, NewBridgeInboxItem};
use vela_store::Store;

fn temp_db_path(label: &str) -> (PathBuf, PathBuf) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("vela_bridge_store_{label}_{nanos}"));
    let db = dir.join("vela.db");
    (dir, db)
}

#[test]
fn migrates_v1_database_sequentially_to_v2_without_losing_existing_jobs() {
    let (dir, db) = temp_db_path("migrate_v1_v2");
    std::fs::create_dir_all(&dir).expect("mkdir");
    {
        let conn = Connection::open(&db).expect("open raw v1");
        conn.execute_batch(
            "CREATE TABLE jobs (
                id TEXT PRIMARY KEY,
                source_url TEXT NOT NULL,
                title TEXT NOT NULL,
                thumbnail_url TEXT,
                output_dir TEXT NOT NULL,
                output_path TEXT,
                format_profile TEXT NOT NULL,
                quality_target TEXT NOT NULL,
                engine_kind TEXT NOT NULL,
                state TEXT NOT NULL,
                total_bytes_est INTEGER NOT NULL DEFAULT 0,
                downloaded_bytes INTEGER NOT NULL DEFAULT 0,
                progress_pct REAL NOT NULL DEFAULT 0.0,
                duration_sec REAL,
                error_code TEXT,
                error_message TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            CREATE TABLE job_streams (
                id TEXT PRIMARY KEY,
                job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
                kind TEXT NOT NULL,
                stream_url TEXT NOT NULL,
                headers_json TEXT NOT NULL DEFAULT '{}',
                total_segments INTEGER NOT NULL DEFAULT 0,
                done_segments INTEGER NOT NULL DEFAULT 0,
                bytes_done INTEGER NOT NULL DEFAULT 0,
                temp_dir TEXT NOT NULL
            );
            CREATE TABLE segments (
                stream_id TEXT NOT NULL,
                seq_index INTEGER NOT NULL,
                url TEXT NOT NULL,
                file_name TEXT NOT NULL,
                state TEXT NOT NULL,
                PRIMARY KEY (stream_id, seq_index)
            );
            INSERT INTO jobs (id, source_url, title, output_dir, output_path, format_profile, quality_target, engine_kind, state, created_at, updated_at)
            VALUES ('legacy-1', 'https://example.com/v.mp4', 'Legacy Job', 'C:\\DL', 'C:\\DL\\legacy.mp4', 'mp4_universal', 'best', 'native_direct', 'completed', 100, 100);
            PRAGMA user_version = 1;",
        )
        .expect("seed v1");
    }

    let store = Store::open(&db).expect("open migrated store");
    assert_eq!(
        store.schema_version().expect("version"),
        vela_store::schema::CURRENT_SCHEMA_VERSION
    );
    let legacy = store.get_job("legacy-1").expect("legacy job preserved");
    assert_eq!(legacy.title, "Legacy Job");

    store
        .enqueue_bridge_item(&NewBridgeInboxItem {
            id: "inbox-v2-1".to_string(),
            source_url: "https://cdn.example.com/a.m3u8".to_string(),
            base_url: None,
            page_url: None,
            title: "V2 Item".to_string(),
            headers_json: "[]".to_string(),
            subtitles_json: "[]".to_string(),
            manifest_body: None,
            is_drm: false,
            drm_reason: None,
            action: BridgeAction::Preview,
            request_id: None,
            payload_hash: None,
        })
        .expect("insert into migrated bridge_inbox");
    assert_eq!(store.list_pending_bridge_items().expect("list").len(), 1);
    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn bridge_inbox_enqueue_fifo_atomic_consume_and_purge() {
    let store = Store::open_in_memory().expect("in-memory");
    assert_eq!(
        store.schema_version().expect("version"),
        vela_store::schema::CURRENT_SCHEMA_VERSION
    );

    store
        .enqueue_bridge_item(&NewBridgeInboxItem {
            id: "b-1".to_string(),
            source_url: "https://cdn.example.com/p.jpg".to_string(),
            base_url: Some("https://cdn.example.com/hls/master.m3u8".to_string()),
            page_url: Some("https://watch.example.com/1".to_string()),
            title: "First Preview".to_string(),
            headers_json: r#"[["Referer","https://watch.example.com/"]]"#.to_string(),
            subtitles_json: "[]".to_string(),
            manifest_body: Some("#EXTM3U\n#EXTINF:4.0,\nseg.ts\n".to_string()),
            is_drm: false,
            drm_reason: None,
            action: BridgeAction::Preview,
            request_id: None,
            payload_hash: None,
        })
        .expect("enqueue b-1");

    store
        .enqueue_bridge_item(&NewBridgeInboxItem {
            id: "b-2".to_string(),
            source_url: "https://cdn.example.com/video.mp4".to_string(),
            base_url: None,
            page_url: None,
            title: "Second Download".to_string(),
            headers_json: "[]".to_string(),
            subtitles_json: "[]".to_string(),
            manifest_body: None,
            is_drm: false,
            drm_reason: None,
            action: BridgeAction::Download,
            request_id: None,
            payload_hash: None,
        })
        .expect("enqueue b-2");

    store
        .enqueue_bridge_item(&NewBridgeInboxItem {
            id: "b-3".to_string(),
            source_url: "https://cdn.example.com/drm.mpd".to_string(),
            base_url: None,
            page_url: None,
            title: "Third DRM".to_string(),
            headers_json: "[]".to_string(),
            subtitles_json: "[]".to_string(),
            manifest_body: None,
            is_drm: true,
            drm_reason: Some("Widevine".to_string()),
            action: BridgeAction::Download,
            request_id: None,
            payload_hash: None,
        })
        .expect("enqueue b-3");

    let pending = store.list_pending_bridge_items().expect("list pending");
    assert_eq!(pending.len(), 3);
    assert_eq!(pending[0].id, "b-1");
    assert_eq!(pending[0].action, BridgeAction::Preview);
    assert_eq!(pending[0].status, BridgeInboxStatus::Pending);
    assert!(pending[0].manifest_body.is_some());
    assert_eq!(pending[1].id, "b-2");
    assert_eq!(pending[1].action, BridgeAction::Download);
    assert!(pending[2].is_drm);
    assert_eq!(pending[2].drm_reason.as_deref(), Some("Widevine"));

    let consumed = store
        .consume_pending_bridge_items()
        .expect("atomic consume");
    assert_eq!(consumed.len(), 3);
    assert!(consumed
        .iter()
        .all(|c| c.status == BridgeInboxStatus::Consumed));
    assert!(consumed.iter().all(|c| c.consumed_at.is_some()));
    assert!(
        consumed[0].headers_json.contains("Referer"),
        "one-time consumed return value must preserve headers"
    );
    let _ = store;
    let (dir_scrub, db_scrub) = temp_db_path("scrub_headers");
    std::fs::create_dir_all(&dir_scrub).expect("mkdir scrub");
    {
        let fstore = Store::open(&db_scrub).expect("open fstore");
        fstore
            .enqueue_bridge_item(&NewBridgeInboxItem {
                id: "s-1".to_string(),
                source_url: "https://cdn.example.com/v.m3u8".to_string(),
                base_url: None,
                page_url: None,
                title: "Secret".to_string(),
                headers_json: r#"[["Cookie","sid=SECRET"]]"#.to_string(),
                subtitles_json: "[]".to_string(),
                manifest_body: None,
                is_drm: false,
                drm_reason: None,
                action: BridgeAction::Download,
                request_id: None,
                payload_hash: None,
            })
            .expect("enqueue s-1");
        let got = fstore.consume_pending_bridge_items().expect("consume s-1");
        assert!(got[0].headers_json.contains("SECRET"));
        drop(fstore);

        let raw_conn = Connection::open(&db_scrub).expect("open raw");
        let persisted_hdrs: String = raw_conn
            .query_row(
                "SELECT headers_json FROM bridge_inbox WHERE id = 's-1'",
                [],
                |row| row.get(0),
            )
            .expect("query headers_json");
        assert_eq!(persisted_hdrs, "[]", "consumed row must scrub headers_json");
    }
    let _ = std::fs::remove_dir_all(&dir_scrub);
    let store = Store::open_in_memory().expect("reopen");
    store
        .enqueue_bridge_item(&NewBridgeInboxItem {
            id: "b-1".to_string(),
            source_url: "https://cdn.example.com/p.jpg".to_string(),
            base_url: None,
            page_url: None,
            title: "First Preview".to_string(),
            headers_json: "[]".to_string(),
            subtitles_json: "[]".to_string(),
            manifest_body: None,
            is_drm: false,
            drm_reason: None,
            action: BridgeAction::Preview,
            request_id: None,
            payload_hash: None,
        })
        .expect("reseed");
    store.consume_pending_bridge_items().expect("reconsume");
    store
        .enqueue_bridge_item(&NewBridgeInboxItem {
            id: "b-2".to_string(),
            source_url: "https://cdn.example.com/2.mp4".to_string(),
            base_url: None,
            page_url: None,
            title: "Two".to_string(),
            headers_json: "[]".to_string(),
            subtitles_json: "[]".to_string(),
            manifest_body: None,
            is_drm: false,
            drm_reason: None,
            action: BridgeAction::Preview,
            request_id: None,
            payload_hash: None,
        })
        .expect("reseed2");
    store.consume_pending_bridge_items().expect("reconsume2");
    store
        .enqueue_bridge_item(&NewBridgeInboxItem {
            id: "b-3".to_string(),
            source_url: "https://cdn.example.com/3.mp4".to_string(),
            base_url: None,
            page_url: None,
            title: "Three".to_string(),
            headers_json: "[]".to_string(),
            subtitles_json: "[]".to_string(),
            manifest_body: None,
            is_drm: false,
            drm_reason: None,
            action: BridgeAction::Preview,
            request_id: None,
            payload_hash: None,
        })
        .expect("reseed3");
    store.consume_pending_bridge_items().expect("reconsume3");

    assert!(store
        .consume_pending_bridge_items()
        .expect("second consume must be empty")
        .is_empty());
    assert!(store
        .list_pending_bridge_items()
        .expect("no pending left")
        .is_empty());

    // Add a fresh pending item and verify purge keeps it and recent consumed items,
    // while removing items consumed before cutoff.
    store
        .enqueue_bridge_item(&NewBridgeInboxItem {
            id: "b-4".to_string(),
            source_url: "https://cdn.example.com/4.mp4".to_string(),
            base_url: None,
            page_url: None,
            title: "Fourth".to_string(),
            headers_json: "[]".to_string(),
            subtitles_json: "[]".to_string(),
            manifest_body: None,
            is_drm: false,
            drm_reason: None,
            action: BridgeAction::Preview,
            request_id: None,
            payload_hash: None,
        })
        .expect("enqueue b-4");

    let purged_none = store.purge_old_consumed_bridge_items(0).expect("purge 0");
    assert_eq!(purged_none, 0);

    let purged_old = store
        .purge_old_consumed_bridge_items(i64::MAX)
        .expect("purge all consumed");
    assert_eq!(purged_old, 3);
    assert_eq!(
        store.list_pending_bridge_items().expect("b-4 kept").len(),
        1
    );
}

#[test]
fn concurrent_wal_enqueue_and_consume_do_not_fail_with_sqlite_busy() {
    use std::sync::Arc;

    let (dir, db) = temp_db_path("wal_concurrent");
    std::fs::create_dir_all(&dir).expect("mkdir");
    let writer = Arc::new(Store::open(&db).expect("open writer"));
    let consumer = Arc::new(Store::open(&db).expect("open consumer"));

    let w = Arc::clone(&writer);
    let wt = std::thread::spawn(move || {
        for i in 0..40 {
            w.enqueue_bridge_item(&NewBridgeInboxItem {
                id: format!("conc-{i}"),
                source_url: format!("https://cdn.example.com/{i}.mp4"),
                base_url: None,
                page_url: None,
                title: format!("Item {i}"),
                headers_json: "[]".to_string(),
                subtitles_json: "[]".to_string(),
                manifest_body: None,
                is_drm: false,
                drm_reason: None,
                action: BridgeAction::Preview,
                request_id: None,
                payload_hash: None,
            })
            .expect("enqueue under contention");
        }
    });

    let c = Arc::clone(&consumer);
    let ct = std::thread::spawn(move || {
        let mut total = 0usize;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while total < 40 && std::time::Instant::now() < deadline {
            let batch = c
                .consume_pending_bridge_items()
                .expect("consume under contention");
            total += batch.len();
            std::thread::yield_now();
        }
        total
    });

    wt.join().expect("writer join");
    let consumed = ct.join().expect("consumer join");
    assert_eq!(consumed, 40);
    drop(writer);
    drop(consumer);
    let _ = std::fs::remove_dir_all(dir);
}
