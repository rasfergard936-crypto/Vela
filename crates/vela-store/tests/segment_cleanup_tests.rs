use std::path::PathBuf;

use vela_core::state::{transition, JobEvent, JobState};
use vela_core::types::{EngineKind, FormatProfile, SegmentState};
use vela_core::url::SafeHttpUrl;
use vela_core::StreamKind;
use vela_store::models::{JobStreamRecord, NewJobRecord, SegmentRecord};
use vela_store::Store;

fn mk_job(id: &str) -> NewJobRecord {
    NewJobRecord {
        id: id.to_string(),
        source_url: "https://example.com/v".to_string(),
        title: format!("Title {id}"),
        thumbnail_url: None,
        output_dir: r"C:\Downloads\Vela".to_string(),
        format_profile: FormatProfile::Mp4Universal,
        quality_target: "best".to_string(),
        engine_kind: EngineKind::NativeHls,
        duration_sec: None,
    }
}

#[allow(clippy::expect_used)]
fn mk_stream(id: &str, job_id: &str, kind: StreamKind, total: u64) -> JobStreamRecord {
    let url = SafeHttpUrl::parse(&format!("https://example.com/{job_id}.m3u8")).expect("url");
    JobStreamRecord {
        id: id.to_string(),
        job_id: job_id.to_string(),
        kind,
        base_url: url.clone(),
        request_origin: url.origin(),
        headers_json: "{}".to_string(),
        total_segments: total,
        done_segments: 0,
        bytes_done: 0,
        temp_dir: format!(r"C:\Temp\{job_id}"),
    }
}

fn mk_seg(stream_id: &str, idx: u64) -> SegmentRecord {
    SegmentRecord {
        stream_id: stream_id.to_string(),
        seq_index: idx,
        url: format!("https://example.com/{idx}.ts"),
        byte_range: None,
        key_uri: None,
        iv_hex: None,
        expected_bytes: Some(256),
        actual_bytes: 0,
        file_name: format!("seg_{idx:06}.ts"),
        state: SegmentState::Pending,
        retries: 0,
        sha256_hex: None,
        duration_secs: None,
        discontinuity: false,
    }
}

#[test]
fn terminal_job_transitions_purge_segments_while_preserving_stream_summaries() {
    let store = Store::open_in_memory().expect("in-memory");

    store.insert_job(&mk_job("j-comp")).expect("insert comp");
    store
        .upsert_stream(&mk_stream("j-comp:video", "j-comp", StreamKind::Video, 3))
        .expect("stream comp");
    store
        .insert_segments_batch_ignore(&[
            mk_seg("j-comp:video", 0),
            mk_seg("j-comp:video", 1),
            mk_seg("j-comp:video", 2),
        ])
        .expect("segs comp");
    store
        .mark_segment_done("j-comp:video", 0, 256)
        .expect("done 0");
    store
        .mark_segment_done("j-comp:video", 1, 256)
        .expect("done 1");

    let mut st = transition(JobState::Queued, JobEvent::BeginDownload).expect("dl");
    st = transition(st, JobEvent::PauseRequested).expect("pause");
    store
        .update_job_state("j-comp", &st, 768, 512, 60.0)
        .expect("save pause");
    // Paused jobs MUST keep segments for resume.
    assert_eq!(
        store
            .list_all_segments("j-comp:video")
            .expect("segs paused")
            .len(),
        3
    );

    st = transition(st, JobEvent::ResumeRequested).expect("resume");
    st = transition(st, JobEvent::BeginDownload).expect("dl2");
    st = transition(st, JobEvent::AllStreamsFetched).expect("mux");
    st = transition(st, JobEvent::MuxCompleted).expect("verify");
    st = transition(
        st,
        JobEvent::VerifyCompleted {
            output_path: PathBuf::from(r"C:\Downloads\Vela\done.mp4"),
            total_bytes: 768,
        },
    )
    .expect("completed");
    store
        .update_job_state("j-comp", &st, 768, 768, 100.0)
        .expect("save completed");

    assert!(store
        .list_all_segments("j-comp:video")
        .expect("purged")
        .is_empty());
    let kept_streams = store.list_streams_for_job("j-comp").expect("streams");
    assert_eq!(kept_streams.len(), 1);
    assert_eq!(kept_streams[0].done_segments, 2);
    assert_eq!(kept_streams[0].bytes_done, 512);

    // Cancelled job also purges its segments.
    store.insert_job(&mk_job("j-canc")).expect("insert canc");
    store
        .upsert_stream(&mk_stream("j-canc:audio", "j-canc", StreamKind::Audio, 1))
        .expect("stream canc");
    store
        .insert_segments_batch_ignore(&[mk_seg("j-canc:audio", 0)])
        .expect("seg canc");
    store
        .update_job_state("j-canc", &JobState::Cancelled, 0, 0, 0.0)
        .expect("save canc");
    assert!(store
        .list_all_segments("j-canc:audio")
        .expect("canc purged")
        .is_empty());
    assert!(
        store
            .list_streams_for_job("j-canc")
            .expect("canc streams")
            .is_empty(),
        "cancelled checkpoint must not leave orphan job_streams rows"
    );

    // Orphaned segments under completed/paused jobs: purge_terminal_segments cleans only terminal ones.
    store
        .insert_segments_batch_ignore(&[mk_seg("j-comp:video", 99)])
        .expect("reinsert orphan");
    store
        .insert_job(&mk_job("j-paused"))
        .expect("insert paused");
    store
        .upsert_stream(&mk_stream(
            "j-paused:video",
            "j-paused",
            StreamKind::Video,
            1,
        ))
        .expect("stream paused");
    store
        .insert_segments_batch_ignore(&[mk_seg("j-paused:video", 0)])
        .expect("seg paused");
    store
        .update_job_state("j-paused", &JobState::Paused, 256, 0, 0.0)
        .expect("save j-paused");

    let purged = store.purge_terminal_segments().expect("purge terminal");
    assert_eq!(purged, 1);
    assert!(store
        .list_all_segments("j-comp:video")
        .expect("orphan gone")
        .is_empty());
    assert_eq!(
        store
            .list_all_segments("j-paused:video")
            .expect("paused kept")
            .len(),
        1
    );
    assert_eq!(
        store
            .delete_segments_for_job("j-paused")
            .expect("explicit delete"),
        1
    );
    assert!(store
        .list_all_segments("j-paused:video")
        .expect("paused deleted")
        .is_empty());
}

#[test]
fn deleting_checkpoint_removes_streams_and_cascades_segments() {
    let store = Store::open_in_memory().expect("in-memory");
    store.insert_job(&mk_job("j-ckpt")).expect("insert");
    store
        .upsert_stream(&mk_stream("j-ckpt:video", "j-ckpt", StreamKind::Video, 2))
        .expect("stream");
    store
        .insert_segments_batch_ignore(&[mk_seg("j-ckpt:video", 0), mk_seg("j-ckpt:video", 1)])
        .expect("segments");

    assert_eq!(
        store.delete_checkpoint_for_job("j-ckpt").expect("delete"),
        1
    );
    assert!(store
        .list_streams_for_job("j-ckpt")
        .expect("streams")
        .is_empty());
    assert!(store
        .list_all_segments("j-ckpt:video")
        .expect("segments")
        .is_empty());
}
