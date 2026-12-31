use std::path::PathBuf;

use rusqlite::Connection;
use vela_core::types::{EngineKind, FormatProfile};
use vela_store::models::NewJobRecord;
use vela_store::Store;

fn temp_db_path(label: &str) -> (PathBuf, PathBuf) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("vela_store_v5_{label}_{nanos}"));
    let db = dir.join("vela.db");
    (dir, db)
}

#[test]
fn v4_to_v5_migration_preserves_legacy_rows_with_none_selection() {
    let (dir, db) = temp_db_path("v4_to_v5");
    std::fs::create_dir_all(&dir).expect("mkdir");
    {
        let conn = Connection::open(&db).expect("open raw");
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
            INSERT INTO jobs (id, source_url, title, output_dir, format_profile, quality_target, engine_kind, state, created_at, updated_at)
            VALUES ('legacy-v4', 'https://example.com/v.m3u8', 'Legacy V4', 'C:\\DL', 'mp4_universal', '720p', 'native_hls', 'paused', 100, 100);
            PRAGMA user_version = 4;",
        )
        .expect("seed v4");
    }

    let store = Store::open(&db).expect("migrate v4 -> v5");
    assert_eq!(
        store.schema_version().expect("version"),
        vela_store::schema::CURRENT_SCHEMA_VERSION
    );
    let legacy = store.get_job("legacy-v4").expect("legacy row");
    assert_eq!(legacy.title, "Legacy V4");
    assert_eq!(legacy.selection_json, None);
    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn insert_job_with_selection_roundtrips_through_all_queries() {
    let store = Store::open_in_memory().expect("in-memory");
    assert_eq!(
        store.schema_version().expect("version"),
        vela_store::schema::CURRENT_SCHEMA_VERSION
    );

    let sel_json = r#"{"selection":{"format_profile":"mp4_universal","quality_id":"h:720","audio_track_id":"hls_a:1","subtitle_ids":["hls_s:0"],"subtitle_delivery":"both"},"audio_preference":"turkish"}"#;
    store
        .insert_job_with_selection(
            &NewJobRecord {
                id: "j-sel-1".to_string(),
                source_url: "https://cdn.example.com/master.m3u8".to_string(),
                title: "Selected Job".to_string(),
                thumbnail_url: None,
                output_dir: r"C:\Users\Halil\Downloads\Vela".to_string(),
                format_profile: FormatProfile::Mp4Universal,
                quality_target: "720p".to_string(),
                engine_kind: EngineKind::NativeHls,
                duration_sec: Some(120.0),
            },
            Some(sel_json),
        )
        .expect("insert with selection");

    let fetched = store.get_job("j-sel-1").expect("get_job");
    assert_eq!(fetched.selection_json.as_deref(), Some(sel_json));

    let recent = store.list_jobs(10).expect("list_jobs");
    assert_eq!(recent[0].selection_json.as_deref(), Some(sel_json));

    let incomplete = store.list_incomplete_jobs().expect("list_incomplete_jobs");
    assert_eq!(incomplete[0].selection_json.as_deref(), Some(sel_json));
}
