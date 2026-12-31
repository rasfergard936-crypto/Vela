use std::path::{Path, PathBuf};

use rusqlite::Connection;
use vela_core::bridge::BridgeAction;
use vela_store::bridge_inbox::{BridgeInboxStatus, NewBridgeInboxItem};
use vela_store::Store;

fn temp_db_path(label: &str) -> (PathBuf, PathBuf) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("vela_store_v6_{label}_{nanos}"));
    let db = dir.join("vela.db");
    (dir, db)
}

fn seed_legacy_preview(db: &Path) -> rusqlite::Result<()> {
    let conn = Connection::open(db)?;
    conn.execute_batch(
        "CREATE TABLE jobs (id TEXT PRIMARY KEY);
         CREATE TABLE bridge_inbox (
                id              TEXT PRIMARY KEY,
                source_url      TEXT NOT NULL,
                base_url        TEXT,
                page_url        TEXT,
                title           TEXT NOT NULL,
                headers_json    TEXT NOT NULL DEFAULT '[]',
                manifest_body   TEXT,
                is_drm          INTEGER NOT NULL DEFAULT 0 CHECK (is_drm IN (0, 1)),
                drm_reason      TEXT,
                action          TEXT NOT NULL CHECK (action IN ('preview', 'download')),
                status          TEXT NOT NULL CHECK (status IN ('pending', 'consumed')),
                created_at      INTEGER NOT NULL,
                consumed_at     INTEGER
            );
            INSERT INTO bridge_inbox (
                id, source_url, base_url, page_url, title, headers_json,
                manifest_body, is_drm, drm_reason, action, status, created_at, consumed_at
            ) VALUES (
                'legacy-v5-inbox', 'https://cdn.example.com/v.m3u8', NULL, NULL,
                'Legacy V5', '[]', NULL, 0, NULL, 'preview', 'pending', 100, NULL
            );
            PRAGMA user_version = 5;",
    )
}

#[test]
fn v5_to_v6_migration_preserves_legacy_bridge_inbox_with_empty_subtitles_json() {
    let (dir, db) = temp_db_path("v5_to_v6");
    std::fs::create_dir_all(&dir).expect("mkdir");
    seed_legacy_preview(&db).expect("seed v5");

    let store = Store::open(&db).expect("migrate v5 -> v6");
    assert_eq!(
        store.schema_version().expect("version"),
        vela_store::schema::CURRENT_SCHEMA_VERSION
    );

    let pending = store.list_pending_bridge_items().expect("list pending");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, "legacy-v5-inbox");
    assert_eq!(pending[0].title, "Legacy V5");
    assert_eq!(pending[0].subtitles_json, "[]");
    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn bridge_inbox_roundtrips_subtitles_json_through_list_and_consume() {
    let (dir, db) = temp_db_path("subtitles");
    let store = Store::open(&db).expect("open store");
    assert_eq!(
        store.schema_version().expect("version"),
        vela_store::schema::CURRENT_SCHEMA_VERSION
    );

    let subs_json = r#"[{"url":"https://sub.example.com/tr.vtt","language":"tr","iso639_2":"tur","label":"Türkçe","format":"vtt","headers":[["Referer","https://embed.example.com/"]],"is_forced":false}]"#;
    store
        .enqueue_bridge_item(&NewBridgeInboxItem {
            id: "b-sub-1".to_string(),
            source_url: "https://cdn.example.com/index.m3u8".to_string(),
            base_url: None,
            page_url: Some("https://watch.example.com/ep1".to_string()),
            title: "With Subtitle".to_string(),
            headers_json: "[]".to_string(),
            subtitles_json: subs_json.to_string(),
            manifest_body: None,
            is_drm: false,
            drm_reason: None,
            action: BridgeAction::Preview,
            request_id: None,
            payload_hash: None,
        })
        .expect("enqueue with subtitles");
    drop(store);

    let store = Store::open(&db).expect("reopen with pending preview");
    let pending = store.list_pending_bridge_items().expect("list pending");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].subtitles_json, subs_json);

    let consumed = store.consume_pending_bridge_items().expect("consume");
    assert_eq!(consumed.len(), 1);
    assert_eq!(consumed[0].status, BridgeInboxStatus::Consumed);
    assert_eq!(consumed[0].subtitles_json, subs_json);
    drop(store);
    std::fs::remove_dir_all(dir).expect("remove test database");
}

#[test]
fn concurrent_open_migrates_once_and_preserves_data_on_reopen() {
    let (dir, db) = temp_db_path("concurrent");
    std::fs::create_dir_all(&dir).expect("mkdir");
    seed_legacy_preview(&db).expect("seed v5");

    let ready = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                ready.wait();
                let store = Store::open(&db).expect("concurrent open");
                assert_eq!(
                    store.schema_version().expect("version"),
                    vela_store::schema::CURRENT_SCHEMA_VERSION
                );
                assert_eq!(store.journal_mode().expect("journal"), "wal");
            });
        }
    });
    let store = Store::open(&db).expect("reopen");
    assert_eq!(
        store.schema_version().expect("version"),
        vela_store::schema::CURRENT_SCHEMA_VERSION
    );
    let pending = store.list_pending_bridge_items().expect("retained preview");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, "legacy-v5-inbox");
    assert_eq!(pending[0].action, BridgeAction::Preview);
    assert_eq!(pending[0].subtitles_json, "[]");
    drop(store);
    std::fs::remove_dir_all(dir).expect("remove test database");
}
