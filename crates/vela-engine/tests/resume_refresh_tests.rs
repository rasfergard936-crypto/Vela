#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use vela_core::media_select::{ResolvedMedia, SelectedStreamPlan};
use vela_core::path::SanitizedFilename;
use vela_core::state::JobState;
use vela_core::tracks::SubtitleDeliveryMode;
use vela_core::types::{EngineKind, FormatProfile, OutputContainer, SegmentState, TransferOptions};
use vela_core::url::SafeHttpUrl;
use vela_core::StreamKind;
use vela_engine::http_client::HttpClientConfig;
use vela_engine::pipeline::{
    execute_job_pipeline, resume_job_pipeline, JobProgressEvent, PipelineContext,
};
use vela_engine::rate_control::StopSignal;
use vela_store::models::{JobStreamRecord, NewJobRecord, SegmentRecord};
use vela_store::Store;
use vela_tools::paths::ToolPaths;
use vela_tools::win_job::ProcessJob;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_resume_refresh_{label}_{nanos}"));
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

#[tokio::test]
async fn resume_on_403_preserves_checkpoint_when_refresh_fails_and_recovers_when_refreshed() {
    let temp = TempDirGuard::new("403_refresh").expect("temp");
    let out_dir = temp.path().join("out");
    let gen_dir = temp.path().join("gen");
    std::fs::create_dir_all(&out_dir).expect("out");
    std::fs::create_dir_all(&gen_dir).expect("gen");
    let paths = ToolPaths::default_data_dir().expect("tool paths");
    let seg_ts = gen_dir.join("seg.ts");
    assert!(Command::new(&paths.ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=green:s=160x120:r=24:d=1",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-f",
            "mpegts",
        ])
        .arg(&seg_ts)
        .status()
        .expect("ffmpeg")
        .success());
    let ts_bytes = std::fs::read(&seg_ts).expect("read ts");

    let old_hits = Arc::new(AtomicUsize::new(0));
    let old_hits_srv = Arc::clone(&old_hits);
    let ts_srv = ts_bytes.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let base = format!("http://127.0.0.1:{}", addr.port());
    let base_srv = base.clone();

    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let old_h = Arc::clone(&old_hits_srv);
            let ts = ts_srv.clone();
            let b = base_srv.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (status, reason, body) = match path {
                    "/fail.m3u8" => (403, "Forbidden", b"expired".to_vec()),
                    "/ok.m3u8" => {
                        let m3u8 = format!(
                            "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:1.0,\n{b}/fresh_0.ts\n#EXTINF:1.0,\n{b}/fresh_1.ts\n#EXT-X-ENDLIST\n"
                        );
                        (200, "OK", m3u8.into_bytes())
                    }
                    "/fresh_1.ts" => (200, "OK", ts),
                    "/fresh_0.ts" => {
                        old_h.fetch_add(1, Ordering::SeqCst);
                        (200, "OK", ts)
                    }
                    _ => (403, "Forbidden", b"expired".to_vec()),
                };
                let hdr = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            });
        }
    });

    let store = Arc::new(Store::open(&temp.path().join("r403.db")).expect("db"));
    let pjob = Arc::new(ProcessJob::new().expect("job"));
    for (job_id, manifest_path) in [("j-preserve", "/fail.m3u8"), ("j-refresh", "/ok.m3u8")] {
        let stream_id = format!("{job_id}:video");
        let work_dir = out_dir.join(format!(".vela_tmp_{job_id}"));
        let seg_dir = work_dir.join("video");
        std::fs::create_dir_all(&seg_dir).expect("seg_dir");
        std::fs::write(seg_dir.join("seg_000000.ts"), &ts_bytes).expect("write seg 0");
        let src_url = format!("{base}{manifest_path}");
        store
            .insert_job(&NewJobRecord {
                id: job_id.to_string(),
                source_url: src_url.clone(),
                title: job_id.to_string(),
                thumbnail_url: None,
                output_dir: out_dir.to_string_lossy().into_owned(),
                format_profile: FormatProfile::Mp4Universal,
                quality_target: "best".to_string(),
                engine_kind: EngineKind::NativeHls,
                duration_sec: Some(2.0),
            })
            .expect("insert job");
        store
            .update_job_state(
                job_id,
                &JobState::Paused,
                (ts_bytes.len() * 2) as u64,
                ts_bytes.len() as u64,
                50.0,
            )
            .expect("pause");
        let parsed = SafeHttpUrl::parse(&src_url).unwrap();
        let meta = r#"{"mode":"hls","headers":[],"init_url":null,"init_byte_range":null,"init_file_name":null,"direct_output_file":null,"direct_total_bytes":null,"source_is_aac":false,"has_discontinuity":false}"#;
        store
            .insert_stream(&JobStreamRecord {
                id: stream_id.clone(),
                job_id: job_id.to_string(),
                kind: StreamKind::Video,
                base_url: parsed.clone(),
                request_origin: parsed.origin(),
                headers_json: meta.to_string(),
                total_segments: 2,
                done_segments: 1,
                bytes_done: ts_bytes.len() as u64,
                temp_dir: seg_dir.to_string_lossy().into_owned(),
            })
            .expect("insert stream");
        store
            .insert_segments_batch(&[
                SegmentRecord {
                    stream_id: stream_id.clone(),
                    seq_index: 0,
                    url: format!("{base}/old_0.ts"),
                    byte_range: None,
                    key_uri: None,
                    iv_hex: None,
                    expected_bytes: Some(ts_bytes.len() as u64),
                    actual_bytes: ts_bytes.len() as u64,
                    file_name: "seg_000000.ts".to_string(),
                    state: SegmentState::Done,
                    retries: 0,
                    sha256_hex: None,
                    duration_secs: Some(1.0),
                    discontinuity: false,
                },
                SegmentRecord {
                    stream_id: stream_id.clone(),
                    seq_index: 1,
                    url: format!("{base}/old_1.ts"),
                    byte_range: None,
                    key_uri: None,
                    iv_hex: None,
                    expected_bytes: Some(ts_bytes.len() as u64),
                    actual_bytes: 0,
                    file_name: "seg_000001.ts".to_string(),
                    state: SegmentState::Pending,
                    retries: 0,
                    sha256_hex: None,
                    duration_secs: Some(1.0),
                    discontinuity: false,
                },
            ])
            .expect("insert segs");

        let (ev_tx, _ev_rx) = mpsc::channel::<JobProgressEvent>(64);
        let (_stop_tx, stop_rx) = watch::channel(StopSignal::Running);
        resume_job_pipeline(
            job_id.to_string(),
            Arc::clone(&store),
            paths.clone(),
            Arc::clone(&pjob),
            HttpClientConfig::default(),
            TransferOptions::default(),
            stop_rx,
            ev_tx,
        )
        .await
        .expect("resume run");

        if job_id == "j-preserve" {
            assert!(work_dir.exists(), "work_dir must be preserved on 403");
            assert_eq!(store.list_all_segments(&stream_id).unwrap().len(), 2);
            assert!(matches!(
                store.get_job(job_id).unwrap().state,
                JobState::Failed { .. }
            ));
        } else {
            assert!(
                matches!(
                    store.get_job(job_id).unwrap().state,
                    JobState::Completed { .. }
                ),
                "expected refreshed resume to complete, got {:?}",
                store.get_job(job_id).unwrap().state
            );
            assert_eq!(
                old_hits.load(Ordering::SeqCst),
                0,
                "already-completed segment 0 must not be re-downloaded"
            );
        }
    }
}

fn generate_tiny_ts(ffmpeg: &Path, out: &Path) -> Vec<u8> {
    assert!(Command::new(ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=160x120:r=24:d=1",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-f",
            "mpegts",
        ])
        .arg(out)
        .status()
        .expect("ffmpeg")
        .success());
    std::fs::read(out).expect("read ts")
}

#[tokio::test]
async fn fresh_download_refreshes_on_mid_flight_403_preserving_headers_and_completed_segments() {
    let temp = TempDirGuard::new("fresh_403").expect("temp");
    let out_dir = temp.path().join("out");
    let gen_dir = temp.path().join("gen");
    std::fs::create_dir_all(&out_dir).expect("out");
    std::fs::create_dir_all(&gen_dir).expect("gen");
    let paths = ToolPaths::default_data_dir().expect("tool paths");
    let ts_bytes = generate_tiny_ts(&paths.ffmpeg, &gen_dir.join("seg.ts"));

    let manifest_hits = Arc::new(AtomicUsize::new(0));
    let seg0_hits = Arc::new(AtomicUsize::new(0));
    let refreshed_with_cookie = Arc::new(AtomicUsize::new(0));
    let m_srv = Arc::clone(&manifest_hits);
    let s0_srv = Arc::clone(&seg0_hits);
    let c_srv = Arc::clone(&refreshed_with_cookie);
    let ts_srv = ts_bytes.clone();

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let base = format!("http://127.0.0.1:{}", addr.port());
    let base_srv = base.clone();

    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let mh = Arc::clone(&m_srv);
            let s0 = Arc::clone(&s0_srv);
            let rc = Arc::clone(&c_srv);
            let ts = ts_srv.clone();
            let b = base_srv.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let has_cookie = req
                    .lines()
                    .any(|l| l.to_ascii_lowercase().starts_with("cookie: sid=refresh_ok"));
                let (status, reason, body) = match path {
                    "/live.m3u8" => {
                        let hit = mh.fetch_add(1, Ordering::SeqCst) + 1;
                        if hit >= 2 && has_cookie {
                            rc.fetch_add(1, Ordering::SeqCst);
                        }
                        if hit == 1 {
                            (
                                200,
                                "OK",
                                format!(
                                    "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:1.0,\n{b}/seg0.ts\n#EXTINF:1.0,\n{b}/seg1_old.ts\n#EXT-X-ENDLIST\n"
                                )
                                .into_bytes(),
                            )
                        } else if has_cookie {
                            (
                                200,
                                "OK",
                                format!(
                                    "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:1.0,\n{b}/seg0.ts\n#EXTINF:1.0,\n{b}/seg1_new.ts\n#EXT-X-ENDLIST\n"
                                )
                                .into_bytes(),
                            )
                        } else {
                            (403, "Forbidden", b"missing cookie on refresh".to_vec())
                        }
                    }
                    "/seg0.ts" => {
                        s0.fetch_add(1, Ordering::SeqCst);
                        (200, "OK", ts)
                    }
                    "/seg1_new.ts" => (200, "OK", ts),
                    _ => (403, "Forbidden", b"expired".to_vec()),
                };
                let hdr = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            });
        }
    });

    let store = Arc::new(Store::open(&temp.path().join("fresh.db")).expect("db"));
    let pjob = Arc::new(ProcessJob::new().expect("job"));
    let src_url = format!("{base}/live.m3u8");
    let job_id = "j-fresh-refresh".to_string();
    store
        .insert_job(&NewJobRecord {
            id: job_id.clone(),
            source_url: src_url.clone(),
            title: "Fresh Refresh".to_string(),
            thumbnail_url: None,
            output_dir: out_dir.to_string_lossy().into_owned(),
            format_profile: FormatProfile::Mp4Universal,
            quality_target: "best".to_string(),
            engine_kind: EngineKind::NativeHls,
            duration_sec: Some(2.0),
        })
        .expect("insert job");

    let safe_src = SafeHttpUrl::parse(&src_url).expect("url");
    let media = ResolvedMedia {
        title: "Fresh Refresh".to_string(),
        sanitized_title: SanitizedFilename::from_raw("Fresh Refresh"),
        duration_secs: Some(2.0),
        thumbnail_url: None,
        summary: "HLS".to_string(),
        engine_kind: EngineKind::NativeHls,
        container: OutputContainer::Mp4,
        format_profile: FormatProfile::Mp4Universal,
        audio_copy_ok: false,
        quality_label: "best".to_string(),
        audio_meta: None,
        subtitles: Vec::new(),
        subtitle_delivery: SubtitleDeliveryMode::default(),
        plan: SelectedStreamPlan::HlsSeparate {
            video_url: safe_src,
            audio_url: None,
            video_headers: vec![("Cookie".to_string(), "sid=refresh_ok".to_string())],
            audio_headers: Vec::new(),
        },
    };
    let (ev_tx, _ev_rx) = mpsc::channel::<JobProgressEvent>(64);
    let (_stop_tx, stop_rx) = watch::channel(StopSignal::Running);
    execute_job_pipeline(
        PipelineContext {
            job_id: job_id.clone(),
            media,
            output_dir: out_dir,
            store: Arc::clone(&store),
            tools: paths,
            process_job: pjob,
            http_config: HttpClientConfig::default(),
            transfer_options: TransferOptions::default(),
            stop_rx,
            initial_progress_pct: 0.0,
            resume_plan: None,
            shared_regulator: None,
            shared_bandwidth_limiter: None,
        },
        ev_tx,
    )
    .await;

    let final_state = store.get_job(&job_id).expect("job").state;
    assert!(
        matches!(final_state, JobState::Completed { .. }),
        "fresh job must recover from mid-flight 403, got {final_state:?}"
    );
    assert_eq!(seg0_hits.load(Ordering::SeqCst), 1);
    assert!(refreshed_with_cookie.load(Ordering::SeqCst) >= 1);
}

#[tokio::test]
async fn mux_failure_clears_stale_sqlite_checkpoint_alongside_work_dir() {
    let temp = TempDirGuard::new("mux_fail_ckpt").expect("temp");
    let out_dir = temp.path().join("out");
    std::fs::create_dir_all(&out_dir).expect("out");
    let paths = ToolPaths::default_data_dir().expect("tool paths");

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let base = format!("http://127.0.0.1:{}", addr.port());
    let base_srv = base.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let b = base_srv.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let body = match path {
                    "/bad.m3u8" => format!(
                        "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2.0,\n{b}/corrupt.bin\n#EXT-X-ENDLIST\n"
                    )
                    .into_bytes(),
                    _ => vec![0xDE, 0xAD, 0xBE, 0xEF, 0x01, 0x02, 0x03, 0x04],
                };
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            });
        }
    });

    let store = Arc::new(Store::open(&temp.path().join("muxfail.db")).expect("db"));
    let pjob = Arc::new(ProcessJob::new().expect("job"));
    let src_url = format!("{base}/bad.m3u8");
    let job_id = "j-mux-fail".to_string();
    store
        .insert_job(&NewJobRecord {
            id: job_id.clone(),
            source_url: src_url.clone(),
            title: "Bad Mux".to_string(),
            thumbnail_url: None,
            output_dir: out_dir.to_string_lossy().into_owned(),
            format_profile: FormatProfile::Mp4Universal,
            quality_target: "best".to_string(),
            engine_kind: EngineKind::NativeHls,
            duration_sec: Some(2.0),
        })
        .expect("insert job");

    let safe_src = SafeHttpUrl::parse(&src_url).expect("url");
    let media = ResolvedMedia {
        title: "Bad Mux".to_string(),
        sanitized_title: SanitizedFilename::from_raw("Bad Mux"),
        duration_secs: Some(2.0),
        thumbnail_url: None,
        summary: "HLS".to_string(),
        engine_kind: EngineKind::NativeHls,
        container: OutputContainer::Mp4,
        format_profile: FormatProfile::Mp4Universal,
        audio_copy_ok: false,
        quality_label: "best".to_string(),
        audio_meta: None,
        subtitles: Vec::new(),
        subtitle_delivery: SubtitleDeliveryMode::default(),
        plan: SelectedStreamPlan::HlsSeparate {
            video_url: safe_src,
            audio_url: None,
            video_headers: Vec::new(),
            audio_headers: Vec::new(),
        },
    };
    let (ev_tx, _ev_rx) = mpsc::channel::<JobProgressEvent>(64);
    let (_stop_tx, stop_rx) = watch::channel(StopSignal::Running);
    execute_job_pipeline(
        PipelineContext {
            job_id: job_id.clone(),
            media,
            output_dir: out_dir.clone(),
            store: Arc::clone(&store),
            tools: paths,
            process_job: pjob,
            http_config: HttpClientConfig::default(),
            transfer_options: TransferOptions::default(),
            stop_rx,
            initial_progress_pct: 0.0,
            resume_plan: None,
            shared_regulator: None,
            shared_bandwidth_limiter: None,
        },
        ev_tx,
    )
    .await;

    assert!(matches!(
        store.get_job(&job_id).expect("job").state,
        JobState::Failed { .. }
    ));
    assert!(
        !out_dir.join(format!(".vela_tmp_{job_id}")).exists(),
        "work_dir must be deleted on mux failure"
    );
    assert!(
        store
            .list_streams_for_job(&job_id)
            .expect("streams")
            .is_empty(),
        "stale SQLite checkpoints must be cleared when work_dir is removed after mux failure"
    );
}
