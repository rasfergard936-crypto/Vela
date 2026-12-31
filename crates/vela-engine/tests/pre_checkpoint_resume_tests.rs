use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use vela_core::media_types::PersistedJobSelection;
use vela_core::state::JobState;
use vela_core::tracks::{AudioLanguagePreference, SubtitleDeliveryMode};
use vela_core::types::{EngineKind, FormatProfile, OutputContainer, TransferOptions};
use vela_engine::http_client::HttpClientConfig;
use vela_engine::pipeline::resume_job_pipeline;
use vela_engine::rate_control::StopSignal;
use vela_store::models::NewJobRecord;
use vela_store::Store;
use vela_tools::paths::ToolPaths;
use vela_tools::win_job::ProcessJob;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_pre_ckpt_{label}_{nanos}"));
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

fn locate_local_tools() -> Option<ToolPaths> {
    let home = std::env::var_os("HOME")?;
    let bin = PathBuf::from(home).join(".local/share/Vela/bin");
    let paths = ToolPaths::from_bin_dir(bin);
    (paths.ffmpeg.is_file() && paths.ffprobe.is_file()).then_some(paths)
}

#[tokio::test]
async fn pre_checkpoint_ephemeral_job_fails_with_recapture_message_and_zero_retries() {
    let tmp = TempDirGuard::new("ephemeral").expect("temp dir");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = Arc::clone(&hits);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            hits_srv.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 512];
            let _ = sock.read(&mut buf).await;
            let _ = sock
                .write_all(
                    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
        }
    });

    let store = Arc::new(Store::open(&tmp.path().join("db.sqlite")).expect("store"));
    let persisted = PersistedJobSelection {
        selection: None,
        audio_preference: AudioLanguagePreference::Original,
        audio_meta: None,
        subtitles: Vec::new(),
        subtitle_delivery: SubtitleDeliveryMode::Embed,
        container: Some(OutputContainer::Mp4),
        requires_recapture_before_checkpoint: true,
    };
    let sel_json = serde_json::to_string(&persisted).expect("json");
    store
        .insert_job_with_selection(
            &NewJobRecord {
                id: "job-ephemeral-1".to_string(),
                source_url: format!("http://{addr}/inline/master.m3u8"),
                title: "Ephemeral Inline Stream".to_string(),
                thumbnail_url: None,
                output_dir: tmp.path().to_string_lossy().into_owned(),
                format_profile: FormatProfile::Mp4Universal,
                quality_target: "1080p".to_string(),
                engine_kind: EngineKind::NativeHls,
                duration_sec: None,
            },
            Some(&sel_json),
        )
        .expect("insert");

    let (_stop_tx, stop_rx) = watch::channel(StopSignal::Running);
    let (ev_tx, mut ev_rx) = mpsc::channel(32);
    let tools = ToolPaths::from_bin_dir(tmp.path().join("empty_bin"));
    let pjob = Arc::new(ProcessJob::new().expect("pjob"));

    resume_job_pipeline(
        "job-ephemeral-1".to_string(),
        Arc::clone(&store),
        tools,
        pjob,
        HttpClientConfig::default(),
        TransferOptions::default(),
        stop_rx,
        ev_tx,
    )
    .await
    .expect("resume returns Ok after persisting failure");

    while ev_rx.try_recv().is_ok() {}
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "must not hit expired server when recapture is required before checkpoint"
    );
    let rec = store.get_job("job-ephemeral-1").expect("job");
    match rec.state {
        JobState::Failed { user_message, .. } => {
            assert!(
                user_message.contains("tarayıcıdan yeniden gönderin"),
                "expected recapture guidance, got: {user_message}"
            );
        }
        other => panic!("expected Failed state, got {other:?}"),
    }
}

#[tokio::test]
async fn pre_checkpoint_expired_403_source_fails_cleanly_without_infinite_retry() {
    let tmp = TempDirGuard::new("expired_403").expect("temp dir");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = Arc::clone(&hits);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            hits_srv.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 512];
            let _ = sock.read(&mut buf).await;
            let _ = sock
                .write_all(
                    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
        }
    });

    let store = Arc::new(Store::open(&tmp.path().join("db.sqlite")).expect("store"));
    store
        .insert_job_with_selection(
            &NewJobRecord {
                id: "job-403".to_string(),
                source_url: format!("http://{addr}/expired.m3u8"),
                title: "Expired Session".to_string(),
                thumbnail_url: None,
                output_dir: tmp.path().to_string_lossy().into_owned(),
                format_profile: FormatProfile::Mp4Universal,
                quality_target: "best".to_string(),
                engine_kind: EngineKind::NativeHls,
                duration_sec: None,
            },
            None,
        )
        .expect("insert");

    let (_stop_tx, stop_rx) = watch::channel(StopSignal::Running);
    let (ev_tx, mut ev_rx) = mpsc::channel(32);
    let tools = ToolPaths::from_bin_dir(tmp.path().join("empty_bin"));
    let pjob = Arc::new(ProcessJob::new().expect("pjob"));

    resume_job_pipeline(
        "job-403".to_string(),
        Arc::clone(&store),
        tools,
        pjob,
        HttpClientConfig::default(),
        TransferOptions::default(),
        stop_rx,
        ev_tx,
    )
    .await
    .expect("resume");

    while ev_rx.try_recv().is_ok() {}
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "expired 403 must not retry endlessly"
    );
    let rec = store.get_job("job-403").expect("job");
    match rec.state {
        JobState::Failed { user_message, .. } => {
            assert!(
                user_message.contains("tarayıcıdan yeniden gönderin"),
                "expected recapture guidance, got: {user_message}"
            );
        }
        other => panic!("expected Failed state, got {other:?}"),
    }
}

#[tokio::test]
async fn pre_checkpoint_public_job_resumes_and_completes_after_immediate_restart() {
    let Some(tools) = locate_local_tools() else {
        return;
    };
    let tmp = TempDirGuard::new("public_resume").expect("temp dir");
    let mp4_path = tmp.path().join("fixture.mp4");
    let status = std::process::Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=160x120:r=25:d=1",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=1",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
            mp4_path.to_str().unwrap(),
        ])
        .status()
        .expect("ffmpeg fixture");
    assert!(status.success());
    let mp4_bytes = Arc::new(std::fs::read(&mp4_path).expect("read fixture"));

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let bytes_srv = Arc::clone(&mp4_bytes);
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let mut req = [0u8; 1024];
            let n = sock.read(&mut req).await.unwrap_or(0);
            let head = String::from_utf8_lossy(&req[..n]);
            let is_head = head.starts_with("HEAD ");
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                bytes_srv.len()
            );
            let _ = sock.write_all(header.as_bytes()).await;
            if !is_head {
                let _ = sock.write_all(&bytes_srv).await;
            }
        }
    });

    let out_dir = tmp.path().join("downloads");
    std::fs::create_dir_all(&out_dir).expect("mkdir out");
    let store = Arc::new(Store::open(&tmp.path().join("db.sqlite")).expect("store"));
    store
        .insert_job_with_selection(
            &NewJobRecord {
                id: "job-public-queued".to_string(),
                source_url: format!("http://{addr}/clip.mp4"),
                title: "Public Immediate Restart".to_string(),
                thumbnail_url: None,
                output_dir: out_dir.to_string_lossy().into_owned(),
                format_profile: FormatProfile::Mp4Universal,
                quality_target: "best".to_string(),
                engine_kind: EngineKind::NativeDirect,
                duration_sec: Some(1.0),
            },
            None,
        )
        .expect("insert");

    let (_stop_tx, stop_rx) = watch::channel(StopSignal::Running);
    let (ev_tx, mut ev_rx) = mpsc::channel(64);
    let pjob = Arc::new(ProcessJob::new().expect("pjob"));

    resume_job_pipeline(
        "job-public-queued".to_string(),
        Arc::clone(&store),
        tools,
        pjob,
        HttpClientConfig::default(),
        TransferOptions::default(),
        stop_rx,
        ev_tx,
    )
    .await
    .expect("resume public");
    while ev_rx.try_recv().is_ok() {}

    let rec = store.get_job("job-public-queued").expect("job");
    assert!(
        matches!(rec.state, JobState::Completed { .. }),
        "expected Completed, got {:?}",
        rec.state
    );
    assert!(Path::new(rec.output_path.as_deref().unwrap()).is_file());
}
