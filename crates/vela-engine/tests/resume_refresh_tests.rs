#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use vela_core::state::JobState;
use vela_core::types::{EngineKind, FormatProfile, SegmentState, TransferOptions};
use vela_core::url::SafeHttpUrl;
use vela_core::StreamKind;
use vela_engine::http_client::HttpClientConfig;
use vela_engine::pipeline::{resume_job_pipeline, JobProgressEvent};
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
    let paths = ToolPaths::default_local_appdata().expect("tool paths");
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
