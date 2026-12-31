use std::path::PathBuf;

use rusqlite::Connection;
use vela_core::error::ErrorCode;
use vela_core::state::{transition, JobEvent, JobState};
use vela_core::types::{EngineKind, FormatProfile, SegmentState};
use vela_core::url::SafeHttpUrl;
use vela_core::StreamKind;
use vela_store::models::{JobStreamRecord, NewJobRecord, SegmentRecord};
use vela_store::Store;

fn temp_db_path(label: &str) -> (PathBuf, PathBuf) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("vela_store_{label}_{nanos}"));
    let db = dir.join("vela.db");
    (dir, db)
}

#[test]
fn file_backed_store_enables_wal_foreign_keys_and_idempotent_v1_schema() {
    let (dir, db) = temp_db_path("wal");
    {
        let store = Store::open(&db).expect("open store");
        assert_eq!(
            store.journal_mode().expect("journal").to_ascii_lowercase(),
            "wal"
        );
        assert!(store.foreign_keys_enabled().expect("fk"));
        assert_eq!(
            store.schema_version().expect("version"),
            vela_store::schema::CURRENT_SCHEMA_VERSION
        );
    }
    {
        let reopened = Store::open(&db).expect("reopen store");
        assert_eq!(
            reopened.schema_version().expect("version"),
            vela_store::schema::CURRENT_SCHEMA_VERSION
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn job_lifecycle_streams_segments_cascade_and_constraints() {
    let store = Store::open_in_memory().expect("in-memory store");

    let new_job = NewJobRecord {
        id: "job-1".to_string(),
        source_url: "https://example.com/watch?v=1".to_string(),
        title: "Test Video".to_string(),
        thumbnail_url: Some("https://example.com/thumb.jpg".to_string()),
        output_dir: r"C:\Users\Halil\Downloads\Vela".to_string(),
        format_profile: FormatProfile::Mp4Universal,
        quality_target: "1080".to_string(),
        engine_kind: EngineKind::NativeHls,
        duration_sec: Some(42.5),
    };
    store.insert_job(&new_job).expect("insert job");

    let mut state = transition(JobState::Queued, JobEvent::BeginDownload).expect("to downloading");
    store
        .update_job_state("job-1", &state, 1024, 512, 48.0)
        .expect("update downloading");

    store
        .insert_stream(&JobStreamRecord {
            id: "stream-v".to_string(),
            job_id: "job-1".to_string(),
            kind: StreamKind::Video,
            base_url: SafeHttpUrl::parse("https://cdn.example.com/v.m3u8").expect("base url"),
            request_origin: SafeHttpUrl::parse("https://cdn.example.com/v.m3u8")
                .expect("origin url")
                .origin(),
            headers_json: "{}".to_string(),
            total_segments: 2,
            done_segments: 0,
            bytes_done: 0,
            temp_dir: r"C:\Temp\job-1\video".to_string(),
        })
        .expect("insert stream");

    store
        .insert_segments_batch(&[
            SegmentRecord {
                stream_id: "stream-v".to_string(),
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
                stream_id: "stream-v".to_string(),
                seq_index: 1,
                url: "https://cdn.example.com/1.ts".to_string(),
                byte_range: None,
                key_uri: None,
                iv_hex: None,
                expected_bytes: Some(524),
                actual_bytes: 0,
                file_name: "seg_000001.ts".to_string(),
                state: SegmentState::Pending,
                retries: 0,
                sha256_hex: None,
                duration_secs: None,
                discontinuity: false,
            },
        ])
        .expect("batch segments");

    store
        .mark_segment_done("stream-v", 0, 500)
        .expect("mark seg 0 done");
    let pending = store.list_pending_segments("stream-v").expect("pending");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].seq_index, 1);

    let streams = store.list_streams_for_job("job-1").expect("streams");
    assert_eq!(streams[0].done_segments, 1);
    assert_eq!(streams[0].bytes_done, 500);

    state = transition(state, JobEvent::AllStreamsFetched).expect("muxing");
    state = transition(state, JobEvent::MuxCompleted).expect("verifying");
    let out_path = PathBuf::from(r"C:\Users\Halil\Downloads\Vela\Test Video.mp4");
    state = transition(
        state,
        JobEvent::VerifyCompleted {
            output_path: out_path.clone(),
            total_bytes: 1024,
        },
    )
    .expect("completed");
    store
        .update_job_state("job-1", &state, 1024, 1024, 100.0)
        .expect("save completed");

    let fetched = store.get_job("job-1").expect("get job");
    assert_eq!(fetched.state, state);
    assert_eq!(
        fetched.output_path.as_deref(),
        Some(out_path.to_string_lossy().as_ref())
    );

    // Check constraint enforcement
    assert!(store
        .update_job_state("job-1", &state, 1024, 1024, 150.0)
        .is_err());

    // Failed state persistence check
    let mut job2 = new_job;
    job2.id = "job-2".to_string();
    store.insert_job(&job2).expect("insert job2");
    let failed = JobState::Failed {
        code: ErrorCode::DrmProtected,
        user_message: "DRM korumalı".to_string(),
    };
    store
        .update_job_state("job-2", &failed, 0, 0, 0.0)
        .expect("save failed");
    let jobs = store.list_jobs(10).expect("list jobs");
    assert_eq!(jobs.len(), 2);

    // Cascade delete check
    store.delete_job("job-1").expect("delete job-1");
    assert!(store
        .list_streams_for_job("job-1")
        .expect("empty")
        .is_empty());
    assert!(store
        .list_pending_segments("stream-v")
        .expect("empty")
        .is_empty());
}

#[test]
fn settings_and_host_limits_round_trip() {
    let store = Store::open_in_memory().expect("in-memory");
    store
        .set_setting("download_dir", &serde_json::json!(r"C:\Downloads\Vela"))
        .expect("set setting");
    let val = store.get_setting("download_dir").expect("get setting");
    assert_eq!(val, Some(serde_json::json!(r"C:\Downloads\Vela")));

    store
        .upsert_host_limit("cdn.example.com", StreamKind::Audio, 8.0, 3)
        .expect("upsert host limit");
    let lim = store
        .get_host_limit("cdn.example.com", StreamKind::Audio)
        .expect("get limit")
        .expect("some limit");
    assert!((lim.rps_limit - 8.0).abs() < 0.001);
    assert_eq!(lim.max_concurrent, 3);
}

#[test]
fn checkpoint_upsert_ignore_done_and_incomplete_jobs_queries() {
    let store = Store::open_in_memory().expect("in-memory");

    let mk_job = |id: &str| NewJobRecord {
        id: id.to_string(),
        source_url: format!("https://example.com/{id}"),
        title: id.to_string(),
        thumbnail_url: None,
        output_dir: r"C:\Users\Halil\Downloads\Vela".to_string(),
        format_profile: FormatProfile::Mp4Universal,
        quality_target: "best".to_string(),
        engine_kind: EngineKind::NativeHls,
        duration_sec: None,
    };

    for id in ["j-dl", "j-paused", "j-done", "j-failed"] {
        store.insert_job(&mk_job(id)).expect("insert");
    }
    store
        .update_job_state("j-dl", &JobState::Downloading, 1000, 200, 20.0)
        .expect("dl");
    store
        .update_job_state("j-paused", &JobState::Paused, 1000, 500, 50.0)
        .expect("paused");
    store
        .update_job_state(
            "j-done",
            &JobState::Completed {
                output_path: PathBuf::from(r"C:\Users\Halil\Downloads\Vela\done.mp4"),
                total_bytes: 1000,
            },
            1000,
            1000,
            100.0,
        )
        .expect("done");
    store
        .update_job_state(
            "j-failed",
            &JobState::Failed {
                code: ErrorCode::NetworkFailed,
                user_message: "err".to_string(),
            },
            1000,
            0,
            0.0,
        )
        .expect("failed");

    let incomplete: Vec<String> = store
        .list_incomplete_jobs()
        .expect("list incomplete")
        .into_iter()
        .map(|j| j.id)
        .collect();
    assert_eq!(incomplete, vec!["j-dl".to_string()]);

    let stream = JobStreamRecord {
        id: "j-dl:video".to_string(),
        job_id: "j-dl".to_string(),
        kind: StreamKind::Video,
        base_url: SafeHttpUrl::parse("https://example.com/v.m3u8").expect("base url"),
        request_origin: SafeHttpUrl::parse("https://example.com/v.m3u8")
            .expect("origin url")
            .origin(),
        headers_json: "{}".to_string(),
        total_segments: 2,
        done_segments: 0,
        bytes_done: 0,
        temp_dir: r"C:\Temp\j-dl\video".to_string(),
    };
    store.upsert_stream(&stream).expect("upsert 1");
    store
        .upsert_stream(&JobStreamRecord {
            total_segments: 3,
            ..stream.clone()
        })
        .expect("upsert 2");

    let seg = |idx: u64| SegmentRecord {
        stream_id: "j-dl:video".to_string(),
        seq_index: idx,
        url: format!("https://example.com/{idx}.ts"),
        byte_range: None,
        key_uri: None,
        iv_hex: None,
        expected_bytes: Some(100),
        actual_bytes: 0,
        file_name: format!("seg_{idx:06}.ts"),
        state: SegmentState::Pending,
        retries: 0,
        sha256_hex: None,
        duration_secs: None,
        discontinuity: false,
    };
    store
        .insert_segments_batch_ignore(&[seg(0), seg(1)])
        .expect("insert 1");
    store
        .mark_segment_done("j-dl:video", 0, 100)
        .expect("done 0");
    // Re-inserting with ignore must preserve seg 0 as done
    store
        .insert_segments_batch_ignore(&[seg(0), seg(1), seg(2)])
        .expect("insert ignore");
    store
        .mark_segment_failed("j-dl:video", 1, 2)
        .expect("fail 1");

    let all = store.list_all_segments("j-dl:video").expect("all segs");
    assert_eq!(all.len(), 3);
    assert_eq!(all[0].state, SegmentState::Done);
    assert_eq!(all[0].actual_bytes, 100);
    assert_eq!(all[1].state, SegmentState::Failed);
    assert_eq!(all[1].retries, 2);
    assert_eq!(all[2].state, SegmentState::Pending);

    store
        .reset_segment_pending("j-dl:video", 0)
        .expect("reset 0");
    let after_reset = store.list_all_segments("j-dl:video").expect("after reset");
    assert_eq!(after_reset[0].state, SegmentState::Pending);
    assert_eq!(after_reset[0].actual_bytes, 0);
}

#[test]
fn migrates_v2_job_streams_to_explicit_base_url_and_request_origin() {
    let (dir, db) = temp_db_path("migrate_v3");
    std::fs::create_dir_all(&dir).expect("mkdir");
    {
        let conn = Connection::open(&db).expect("open raw v2");
        conn.execute_batch(
            "CREATE TABLE job_streams (
                id TEXT PRIMARY KEY,
                job_id TEXT NOT NULL,
                kind TEXT NOT NULL,
                stream_url TEXT NOT NULL,
                headers_json TEXT NOT NULL DEFAULT '{}',
                total_segments INTEGER NOT NULL DEFAULT 0,
                done_segments INTEGER NOT NULL DEFAULT 0,
                bytes_done INTEGER NOT NULL DEFAULT 0,
                temp_dir TEXT NOT NULL
            );
            CREATE TABLE jobs (
                id TEXT PRIMARY KEY,
                created_at INTEGER NOT NULL
            );
            CREATE TABLE segments (
                stream_id TEXT NOT NULL,
                seq_index INTEGER NOT NULL,
                state TEXT NOT NULL,
                PRIMARY KEY (stream_id, seq_index)
            );
            INSERT INTO job_streams (id, job_id, kind, stream_url, headers_json, total_segments, done_segments, bytes_done, temp_dir)
            VALUES ('legacy-job:video', 'legacy-job', 'video', 'https://origin.example/v.m3u8', '{}', 2, 1, 100, 'C:/Temp');
            PRAGMA user_version = 2;",
        )
        .expect("seed v2");
    }

    let store = Store::open(&db).expect("open migrated store");
    assert_eq!(
        store.schema_version().expect("version"),
        vela_store::schema::CURRENT_SCHEMA_VERSION
    );
    let streams = store
        .list_streams_for_job("legacy-job")
        .expect("legacy streams");
    assert_eq!(streams.len(), 1);
    let expected = SafeHttpUrl::parse("https://origin.example/v.m3u8").expect("expected url");
    assert_eq!(streams[0].base_url, expected);
    assert_eq!(streams[0].request_origin, expected.origin());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn two_connections_cannot_close_a_stale_candidate_or_delete_an_open_delivery(
) -> Result<(), Box<dyn std::error::Error>> {
    let (dir, db) = temp_db_path("delivery");
    let a = Store::open(&db)?;
    let b = Store::open(&db)?;
    a.insert_job(&NewJobRecord {
        id: "d".into(),
        source_url: "https://example.org/clip".into(),
        title: "Film".into(),
        thumbnail_url: None,
        output_dir: dir.to_string_lossy().into_owned(),
        format_profile: FormatProfile::Mp4Universal,
        quality_target: "best".into(),
        engine_kind: EngineKind::NativeDirect,
        duration_sec: None,
    })?;
    let mut d = vela_store::PendingDelivery {
        job_id: "d".into(),
        staged_path: "work/movie.mp4".into(),
        target_path: "Film.mp4".into(),
        verified_bytes: 10,
        fingerprint: "file-id-and-hash".into(),
        warning: None,
    };
    assert!(a.begin_delivery(&d).is_err());
    a.update_job_state("d", &JobState::Verifying, 10, 10, 99.5)?;
    a.begin_delivery(&d)?;
    let stale = b.pending_delivery("d")?.ok_or("missing pending record")?;
    a.retarget_delivery(&mut d, "Film (2).mp4".into())?;
    assert!(b.complete_delivery(&stale).is_err());
    assert!(b.abandon_delivery(&stale).is_err());
    assert!(b.delete_job("d").is_err());
    assert!(b
        .update_job_state("d", &JobState::Cancelled, 0, 0, 0.)
        .is_err());
    let previous = d.clone();
    a.record_subtitle_result(&mut d, Some("Altyazıyı kontrol edin.".into()))?;
    assert!(b.complete_delivery(&previous).is_err());
    a.complete_delivery(&d)?;
    let done = b.get_job("d")?;
    assert_eq!(done.progress_pct, 100.);
    assert_eq!(done.output_path.as_deref(), Some("Film (2).mp4"));
    assert_eq!(done.delivery_warning, d.warning);
    assert!(!done.delivery_pending);
    assert!(b.complete_delivery(&d).is_err());
    drop((a, b));
    std::fs::remove_dir_all(dir)?;
    Ok(())
}
