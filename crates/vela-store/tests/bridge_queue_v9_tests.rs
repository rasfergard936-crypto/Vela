use std::path::PathBuf;
use std::sync::{Arc, Barrier};

use rusqlite::Connection;
use vela_core::bridge::BridgeAction;
use vela_core::types::{EngineKind, FormatProfile};
use vela_store::models::NewJobRecord;
use vela_store::{
    BridgeInboxResultKind, BridgeInboxStatus, BridgeJobCommit, BridgeJobCommitOutcome,
    IdempotentEnqueueOutcome, NewBridgeInboxItem, Store,
};

fn temp_db(label: &str) -> std::io::Result<(PathBuf, PathBuf)> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("vela_bridge_v9_{label}_{nanos}"));
    std::fs::create_dir_all(&dir)?;
    let db = dir.join("vela.db");
    Ok((dir, db))
}

fn sample_inbox_item(id: &str, req_id: Option<&str>, action: BridgeAction) -> NewBridgeInboxItem {
    NewBridgeInboxItem {
        id: id.to_string(),
        source_url: "https://cdn.example.com/stream.m3u8?sig=SECRET_SIG".to_string(),
        base_url: None,
        page_url: Some("https://watch.example.com/ep1".to_string()),
        title: "Episode 1".to_string(),
        headers_json: r#"[["Authorization","Bearer SECRET_HDR"],["Cookie","sid=SECRET_CK"]]"#
            .to_string(),
        subtitles_json: "[]".to_string(),
        manifest_body: Some(
            "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\nseg.ts\n#EXT-X-ENDLIST\n".to_string(),
        ),
        is_drm: false,
        drm_reason: None,
        action,
        request_id: req_id.map(str::to_string),
        payload_hash: Some("hash-ep1".to_string()),
    }
}

fn sample_job(id: &str) -> NewJobRecord {
    NewJobRecord {
        id: id.to_string(),
        source_url: "https://cdn.example.com/stream.m3u8".to_string(),
        title: "Episode 1".to_string(),
        thumbnail_url: None,
        output_dir: "/tmp/vela-out".to_string(),
        format_profile: FormatProfile::Mp4Universal,
        quality_target: "1080p".to_string(),
        engine_kind: EngineKind::NativeHls,
        duration_sec: Some(60.0),
    }
}

#[test]
fn two_sqlite_connections_race_claim_and_only_one_wins() {
    let (dir, db) = temp_db("race_claim").expect("temp_db");
    let s1 = Arc::new(Store::open(&db).expect("s1"));
    let s2 = Arc::new(Store::open(&db).expect("s2"));

    s1.enqueue_bridge_item(&sample_inbox_item(
        "inbox-race-1",
        Some("req-race-1"),
        BridgeAction::Download,
    ))
    .expect("enqueue");

    let barrier = Arc::new(Barrier::new(2));
    let b1 = Arc::clone(&barrier);
    let c1 = Arc::clone(&s1);
    let t1 = std::thread::spawn(move || {
        b1.wait();
        c1.claim_next_pending_bridge_item("owner-A", 30_000, 1_000)
            .expect("claim A")
    });
    let b2 = Arc::clone(&barrier);
    let c2 = Arc::clone(&s2);
    let t2 = std::thread::spawn(move || {
        b2.wait();
        c2.claim_next_pending_bridge_item("owner-B", 30_000, 1_000)
            .expect("claim B")
    });

    let r1 = t1.join().expect("join 1");
    let r2 = t2.join().expect("join 2");
    assert_eq!(
        usize::from(r1.is_some()) + usize::from(r2.is_some()),
        1,
        "exactly one connection must win the claim"
    );

    drop(s1);
    drop(s2);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn lease_renewal_timeout_takeover_and_stale_owner_rejection() {
    let store = Store::open_in_memory().expect("store");
    store
        .enqueue_bridge_item(&sample_inbox_item(
            "inbox-lease",
            Some("req-lease"),
            BridgeAction::Download,
        ))
        .expect("enqueue");

    let claimed = store
        .claim_next_pending_bridge_item("owner-1", 10_000, 1_000)
        .expect("claim")
        .expect("some");
    assert_eq!(claimed.claim_token.as_deref(), Some("owner-1"));
    assert_eq!(claimed.claim_expires_at, Some(11_000));

    // Renew succeeds for owner-1 before expiry, fails for wrong owner.
    assert!(store
        .renew_bridge_claim("inbox-lease", "owner-1", 10_000, 5_000)
        .expect("renew ok"));
    assert!(!store
        .renew_bridge_claim("inbox-lease", "owner-2", 10_000, 5_000)
        .expect("wrong owner"));

    // Still locked at t=14_999.
    assert!(store
        .claim_next_pending_bridge_item("owner-2", 10_000, 14_999)
        .expect("locked")
        .is_none());

    // Expired at t=15_000 -> owner-2 takes over.
    let taken = store
        .claim_next_pending_bridge_item("owner-2", 10_000, 15_000)
        .expect("takeover")
        .expect("taken");
    assert_eq!(taken.claim_token.as_deref(), Some("owner-2"));

    // Stale owner-1 can NO LONGER close the item or insert a job!
    let stale_commit = store
        .consume_bridge_item_and_insert_job(BridgeJobCommit {
            inbox_id: "inbox-lease",
            claim_token: "owner-1",
            now_ms: 16_000,
            job: &sample_job("job-stale"),
            selection_json: None,
        })
        .expect("stale commit check");
    assert_eq!(stale_commit, BridgeJobCommitOutcome::StaleClaim);
    assert!(store.list_jobs(50).expect("jobs").is_empty());

    assert!(!store
        .complete_bridge_item_without_job(
            "inbox-lease",
            Some("owner-1"),
            16_000,
            BridgeInboxResultKind::PermanentError,
        )
        .expect("stale close"));

    // Active owner-2 atomically commits single job and scrubs secrets.
    let ok_commit = store
        .consume_bridge_item_and_insert_job(BridgeJobCommit {
            inbox_id: "inbox-lease",
            claim_token: "owner-2",
            now_ms: 16_000,
            job: &sample_job("job-winner"),
            selection_json: None,
        })
        .expect("winner commit");
    assert_eq!(ok_commit, BridgeJobCommitOutcome::Created);

    // Duplicate commit attempt returns AlreadyCreated without inserting a 2nd job.
    let dup_commit = store
        .consume_bridge_item_and_insert_job(BridgeJobCommit {
            inbox_id: "inbox-lease",
            claim_token: "owner-2",
            now_ms: 16_500,
            job: &sample_job("job-dup"),
            selection_json: None,
        })
        .expect("dup commit");
    assert_eq!(
        dup_commit,
        BridgeJobCommitOutcome::AlreadyCreated("job-winner".to_string())
    );

    let jobs = store.list_jobs(50).expect("jobs");
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].id, "job-winner");
    assert_eq!(jobs[0].bridge_inbox_id.as_deref(), Some("inbox-lease"));

    let closed = store
        .get_bridge_item("inbox-lease")
        .expect("get")
        .expect("row");
    assert_eq!(closed.status, BridgeInboxStatus::Consumed);
    assert_eq!(closed.headers_json, "[]");
    assert_eq!(closed.manifest_body, None);
    assert_eq!(closed.result_kind, Some(BridgeInboxResultKind::Started));
    assert_eq!(closed.job_id.as_deref(), Some("job-winner"));
}

#[test]
fn manual_jobs_with_null_bridge_inbox_id_are_unaffected_by_unique_index() {
    let store = Store::open_in_memory().expect("store");
    store
        .insert_job_with_selection(&sample_job("manual-1"), None)
        .expect("manual 1");
    store
        .insert_job_with_selection(&sample_job("manual-2"), None)
        .expect("manual 2");
    let jobs = store.list_jobs(50).expect("list");
    assert_eq!(jobs.len(), 2);
    assert!(jobs.iter().all(|j| j.bridge_inbox_id.is_none()));
}

#[test]
fn dedup_survives_history_deletion_within_24h_and_preview_dismissal_prevents_resurrection() {
    let (dir, db) = temp_db("dedup_and_preview").expect("temp_db");
    let store = Store::open(&db).expect("open");

    // 1. Download item committed, then user deletes job from history -> same request_id still dedups!
    let dl_item = sample_inbox_item("in-dl", Some("req-dl-1"), BridgeAction::Download);
    assert_eq!(
        store
            .enqueue_bridge_item_idempotent(&dl_item)
            .expect("enqueue"),
        IdempotentEnqueueOutcome::Inserted
    );
    let claimed = store
        .claim_next_pending_bridge_item("tok-dl", 30_000, 10_000)
        .expect("claim")
        .expect("some");
    assert_eq!(claimed.id, "in-dl");
    assert_eq!(
        store
            .consume_bridge_item_and_insert_job(BridgeJobCommit {
                inbox_id: "in-dl",
                claim_token: "tok-dl",
                now_ms: 11_000,
                job: &sample_job("job-dl-1"),
                selection_json: None,
            })
            .expect("commit"),
        BridgeJobCommitOutcome::Created
    );
    store.delete_job("job-dl-1").expect("clear from history");
    assert!(store.list_jobs(50).expect("empty history").is_empty());

    let retry = store
        .enqueue_bridge_item_idempotent(&sample_inbox_item(
            "in-dl-retry",
            Some("req-dl-1"),
            BridgeAction::Download,
        ))
        .expect("idempotent retry");
    match retry {
        IdempotentEnqueueOutcome::Existing(rec) => {
            assert_eq!(rec.id, "in-dl");
            assert_eq!(rec.status, BridgeInboxStatus::Consumed);
            assert_eq!(rec.result_kind, Some(BridgeInboxResultKind::Started));
            assert_eq!(rec.job_id.as_deref(), Some("job-dl-1"));
        }
        other => panic!("expected Existing after history clear, got {other:?}"),
    }

    // 2. Preview item survives restart when undecided, never resurrects once dismissed, and scrubs secrets.
    store
        .enqueue_bridge_item_idempotent(&sample_inbox_item(
            "in-prev",
            Some("req-prev-1"),
            BridgeAction::Preview,
        ))
        .expect("enqueue preview");
    let p1 = store
        .claim_next_pending_bridge_item("tok-prev-1", 60_000, 20_000)
        .expect("claim preview")
        .expect("preview");
    assert_eq!(p1.id, "in-prev");
    assert!(store.list_jobs(50).expect("0 jobs for preview").is_empty());

    // Simulate app restart before user decision
    assert_eq!(
        store.release_all_pending_bridge_claims().expect("release"),
        1
    );
    let p2 = store
        .claim_next_pending_bridge_item("tok-prev-2", 60_000, 25_000)
        .expect("reclaim preview")
        .expect("preview after restart");
    assert_eq!(p2.id, "in-prev");

    // User dismisses preview -> marked consumed + PreviewDismissed + secrets scrubbed
    assert!(store
        .complete_bridge_item_without_job(
            "in-prev",
            Some("tok-prev-2"),
            26_000,
            BridgeInboxResultKind::PreviewDismissed,
        )
        .expect("dismiss"));
    assert_eq!(
        store
            .release_all_pending_bridge_claims()
            .expect("restart 2"),
        0
    );
    assert!(store
        .claim_next_pending_bridge_item("tok-prev-3", 60_000, 30_000)
        .expect("no resurrect")
        .is_none());

    // 3. Stale pending item expiry scrubs secrets directly in SQLite.
    store
        .enqueue_bridge_item(&sample_inbox_item(
            "in-stale",
            Some("req-stale-1"),
            BridgeAction::Preview,
        ))
        .expect("enqueue stale");
    let expired = store
        .expire_stale_pending_bridge_items(i64::MAX, i64::MAX)
        .expect("expire");
    assert_eq!(expired, 1);

    drop(store);
    let raw = Connection::open(&db).expect("raw sqlite");
    let mut stmt = raw
        .prepare("SELECT headers_json, manifest_body FROM bridge_inbox")
        .expect("stmt");
    let rows: Vec<(String, Option<String>)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("collect");
    assert_eq!(rows.len(), 3);
    for (hdrs, body) in rows {
        assert_eq!(hdrs, "[]");
        assert_eq!(body, None);
    }

    let _ = std::fs::remove_dir_all(dir);
}
