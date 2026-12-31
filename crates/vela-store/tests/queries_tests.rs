use std::path::PathBuf;

use vela_core::state::JobState;
use vela_core::types::{EngineKind, FormatProfile, SegmentState};
use vela_core::url::SafeHttpUrl;
use vela_core::StreamKind;
use vela_store::models::{JobStreamRecord, NewJobRecord, SegmentRecord};
use vela_store::Store;

#[test]
fn update_job_title_and_stream_summaries_persist_across_segment_purge() {
    let store = Store::open_in_memory().expect("in-memory");
    let job = NewJobRecord {
        id: "j-rename".to_string(),
        source_url: "https://example.com/v".to_string(),
        title: "Original Title".to_string(),
        thumbnail_url: None,
        output_dir: r"C:\Users\Halil\Downloads\Vela".to_string(),
        format_profile: FormatProfile::Mp4Universal,
        quality_target: "1080".to_string(),
        engine_kind: EngineKind::NativeHls,
        duration_sec: Some(60.0),
    };
    store.insert_job(&job).expect("insert");

    assert!(store.update_job_title("missing", "X").is_err());
    assert!(store
        .update_job_title_and_path("missing", "X", r"C:\a.mp4")
        .is_err());

    store
        .update_job_title("j-rename", "Renamed Video")
        .expect("update title");
    assert_eq!(
        store.get_job("j-rename").expect("get").title,
        "Renamed Video"
    );

    store
        .insert_stream(&JobStreamRecord {
            id: "j-rename:video".to_string(),
            job_id: "j-rename".to_string(),
            kind: StreamKind::Video,
            base_url: SafeHttpUrl::parse("https://example.com/v.m3u8").expect("base url"),
            request_origin: SafeHttpUrl::parse("https://example.com/v.m3u8")
                .expect("origin url")
                .origin(),
            headers_json: "{}".to_string(),
            total_segments: 3,
            done_segments: 0,
            bytes_done: 0,
            temp_dir: r"C:\Temp\v".to_string(),
        })
        .expect("insert v stream");
    store
        .insert_stream(&JobStreamRecord {
            id: "j-rename:audio".to_string(),
            job_id: "j-rename".to_string(),
            kind: StreamKind::Audio,
            base_url: SafeHttpUrl::parse("https://example.com/a.m3u8").expect("base url"),
            request_origin: SafeHttpUrl::parse("https://example.com/a.m3u8")
                .expect("origin url")
                .origin(),
            headers_json: "{}".to_string(),
            total_segments: 2,
            done_segments: 0,
            bytes_done: 0,
            temp_dir: r"C:\Temp\a".to_string(),
        })
        .expect("insert a stream");

    let mk_seg = |sid: &str, idx: u64| SegmentRecord {
        stream_id: sid.to_string(),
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
        .insert_segments_batch(&[
            mk_seg("j-rename:video", 0),
            mk_seg("j-rename:video", 1),
            mk_seg("j-rename:video", 2),
            mk_seg("j-rename:audio", 0),
            mk_seg("j-rename:audio", 1),
        ])
        .expect("insert segs");

    for idx in 0..3 {
        store
            .mark_segment_done("j-rename:video", idx, 100)
            .expect("v done");
    }
    for idx in 0..2 {
        store
            .mark_segment_done("j-rename:audio", idx, 50)
            .expect("a done");
    }

    let completed = JobState::Completed {
        output_path: PathBuf::from(r"C:\Users\Halil\Downloads\Vela\Renamed Video.mp4"),
        total_bytes: 400,
    };
    store
        .update_job_state("j-rename", &completed, 400, 400, 100.0)
        .expect("complete");
    store.purge_terminal_segments().expect("purge");

    store
        .update_job_title_and_path(
            "j-rename",
            "Final Clean Name",
            r"C:\Users\Halil\Downloads\Vela\Final Clean Name.mp4",
        )
        .expect("update title and path");
    let updated = store.get_job("j-rename").expect("get updated");
    assert_eq!(updated.title, "Final Clean Name");
    assert_eq!(
        updated.output_path.as_deref(),
        Some(r"C:\Users\Halil\Downloads\Vela\Final Clean Name.mp4")
    );

    let summaries = store
        .list_stream_summaries_for_jobs(&["j-rename".to_string(), "other".to_string()])
        .expect("summaries");
    let summary = summaries.get("j-rename").expect("summary present");
    assert_eq!(summary.video_done, 3);
    assert_eq!(summary.video_total, 3);
    assert_eq!(summary.audio_done, 2);
    assert_eq!(summary.audio_total, 2);
    assert!(!summaries.contains_key("other"));
    assert!(store
        .list_stream_summaries_for_jobs(&[])
        .expect("empty ids")
        .is_empty());
}
