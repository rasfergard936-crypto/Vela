use std::path::PathBuf;

use rusqlite::Connection;
use vela_core::state::JobState;
use vela_core::types::{EngineKind, FormatProfile, SegmentState};
use vela_core::url::SafeHttpUrl;
use vela_core::StreamKind;
use vela_store::models::{JobStreamRecord, NewJobRecord, SegmentRecord};
use vela_store::Store;

fn temp_db_path(label: &str) -> (PathBuf, PathBuf) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("vela_store_v4_{label}_{nanos}"));
    let db = dir.join("vela.db");
    (dir, db)
}

#[test]
fn v4_migration_creates_indexes_and_rejects_newer_schema_version() {
    let (dir, db) = temp_db_path("v4_indexes");
    std::fs::create_dir_all(&dir).expect("mkdir");
    {
        let store = Store::open(&db).expect("open store");
        assert_eq!(
            store.schema_version().expect("version"),
            vela_store::schema::CURRENT_SCHEMA_VERSION
        );
    }
    {
        let conn = Connection::open(&db).expect("open raw");
        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'index'")
            .expect("prepare");
        let names: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .expect("query")
            .map(|r| r.expect("row"))
            .collect();
        for expected in [
            "idx_job_streams_job_id",
            "idx_jobs_created_at",
            "idx_segments_pending_seq",
        ] {
            assert!(
                names.iter().any(|n| n == expected),
                "missing index {expected}; got {names:?}"
            );
        }
        conn.execute_batch("PRAGMA user_version = 99;")
            .expect("bump version");
    }
    let err = Store::open(&db).err().expect("newer schema must fail");
    assert!(matches!(err, vela_store::StoreError::InvalidData(_)));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn incremental_segment_counters_stay_exact_on_repeat_mark_and_reset() {
    let store = Store::open_in_memory().expect("in-memory");
    store
        .insert_job(&NewJobRecord {
            id: "j-inc".to_string(),
            source_url: "https://cdn.example.com/a.m3u8".to_string(),
            title: "Inc".to_string(),
            thumbnail_url: None,
            output_dir: r"C:\Users\Halil\Downloads\Vela".to_string(),
            format_profile: FormatProfile::Mp4Universal,
            quality_target: "best".to_string(),
            engine_kind: EngineKind::NativeHls,
            duration_sec: None,
        })
        .expect("insert job");
    let base = SafeHttpUrl::parse("https://cdn.example.com/a.m3u8").expect("base");
    store
        .insert_stream(&JobStreamRecord {
            id: "j-inc:video".to_string(),
            job_id: "j-inc".to_string(),
            kind: StreamKind::Video,
            base_url: base.clone(),
            request_origin: base.origin(),
            headers_json: "{}".to_string(),
            total_segments: 2,
            done_segments: 0,
            bytes_done: 0,
            temp_dir: r"C:\Temp\inc".to_string(),
        })
        .expect("insert stream");
    store
        .insert_segments_batch(&[
            SegmentRecord {
                stream_id: "j-inc:video".to_string(),
                seq_index: 0,
                url: "https://cdn.example.com/0.ts".to_string(),
                byte_range: None,
                key_uri: None,
                iv_hex: None,
                expected_bytes: Some(500),
                actual_bytes: 0,
                file_name: "seg_000000.ts".to_string(),
                state: SegmentState::Pending,
                retries: 0,
                sha256_hex: None,
                duration_secs: None,
                discontinuity: false,
            },
            SegmentRecord {
                stream_id: "j-inc:video".to_string(),
                seq_index: 1,
                url: "https://cdn.example.com/1.ts".to_string(),
                byte_range: None,
                key_uri: None,
                iv_hex: None,
                expected_bytes: Some(700),
                actual_bytes: 0,
                file_name: "seg_000001.ts".to_string(),
                state: SegmentState::Pending,
                retries: 0,
                sha256_hex: None,
                duration_secs: None,
                discontinuity: false,
            },
        ])
        .expect("batch");

    store
        .mark_segment_done("j-inc:video", 0, 500)
        .expect("done 0");
    store
        .mark_segment_done("j-inc:video", 0, 620)
        .expect("re-mark done 0");
    let s = &store.list_streams_for_job("j-inc").expect("streams")[0];
    assert_eq!(s.done_segments, 1);
    assert_eq!(s.bytes_done, 620);

    store
        .mark_segment_done("j-inc:video", 1, 700)
        .expect("done 1");
    let s = &store.list_streams_for_job("j-inc").expect("streams")[0];
    assert_eq!(s.done_segments, 2);
    assert_eq!(s.bytes_done, 1320);

    store
        .reset_segment_pending("j-inc:video", 0)
        .expect("reset 0");
    store
        .reset_segment_pending("j-inc:video", 0)
        .expect("reset 0 again");
    let s = &store.list_streams_for_job("j-inc").expect("streams")[0];
    assert_eq!(s.done_segments, 1);
    assert_eq!(s.bytes_done, 700);

    let updated = store
        .update_pending_segment_urls(
            "j-inc:video",
            &[
                (
                    0,
                    "https://cdn.example.com/0_new.ts".to_string(),
                    Some("https://cdn.example.com/k_new.key".to_string()),
                ),
                (
                    1,
                    "https://cdn.example.com/1_should_not_change.ts".to_string(),
                    None,
                ),
            ],
        )
        .expect("update pending");
    assert_eq!(updated, 1);
    let all = store.list_all_segments("j-inc:video").expect("all");
    assert_eq!(all[0].url, "https://cdn.example.com/0_new.ts");
    assert_eq!(
        all[0].key_uri.as_deref(),
        Some("https://cdn.example.com/k_new.key")
    );
    assert_eq!(all[1].url, "https://cdn.example.com/1.ts");
}

#[test]
fn retry_to_queued_clears_stale_output_path() {
    let store = Store::open_in_memory().expect("in-memory");
    store
        .insert_job(&NewJobRecord {
            id: "j-retry".to_string(),
            source_url: "https://cdn.example.com/v.mp4".to_string(),
            title: "Retry".to_string(),
            thumbnail_url: None,
            output_dir: r"C:\Users\Halil\Downloads\Vela".to_string(),
            format_profile: FormatProfile::Mp4Universal,
            quality_target: "best".to_string(),
            engine_kind: EngineKind::NativeDirect,
            duration_sec: None,
        })
        .expect("insert");
    let completed = JobState::Completed {
        output_path: PathBuf::from(r"C:\Users\Halil\Downloads\Vela\Retry.mp4"),
        total_bytes: 1234,
    };
    store
        .update_job_state("j-retry", &completed, 1234, 1234, 100.0)
        .expect("complete");
    assert!(store.get_job("j-retry").expect("get").output_path.is_some());

    store
        .update_job_state("j-retry", &JobState::Queued, 1234, 0, 0.0)
        .expect("requeue");
    assert!(store.get_job("j-retry").expect("get").output_path.is_none());
}
