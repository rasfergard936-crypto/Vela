use std::path::{Path, PathBuf};
use std::process::Command;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot, watch};
use vela_core::types::FormatProfile;
use vela_core::url::SafeHttpUrl;
use vela_tools::paths::ToolPaths;
use vela_tools::verifier::{verify_media_fast, VerifyExpectation};
use vela_tools::win_job::ProcessJob;
use vela_tools::ytdlp::{detect_js_runtimes_in_dirs, JsRuntimeKind};
use vela_tools::ytdlp_fallback::{
    build_fallback_download_args, download_with_ytdlp_fallback, parse_ytdlp_progress_line,
    YtdlpDownloadRequest, YtdlpProgressEvent, YtdlpStopSignal,
};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_ytdlp_fb_{label}_{nanos}"));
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

#[test]
fn build_fallback_args_passes_progress_template_js_runtimes_and_profiles() {
    let temp = TempDirGuard::new("args").expect("temp");
    let rt_dir = temp.path().join("rt");
    std::fs::create_dir_all(&rt_dir).expect("rt");
    let node_bin = rt_dir.join(if cfg!(windows) { "node.exe" } else { "node" });
    std::fs::write(&node_bin, b"").expect("node");
    let runtimes = detect_js_runtimes_in_dirs(&[rt_dir]);
    assert_eq!(runtimes[0].kind, JsRuntimeKind::Node);

    let url = SafeHttpUrl::parse("https://example.com/watch?v=1").unwrap();
    let req = YtdlpDownloadRequest {
        source_url: url,
        work_dir: temp.path().join("work"),
        ffmpeg_path: PathBuf::from(r"C:\Tools\ffmpeg.exe"),
        format_profile: FormatProfile::AudioMp3,
        max_bandwidth_bps: Some(5_242_880),
        quality_max_height: None,
        audio_language: None,
        audio_prefer_original: true,
        subtitle_langs: Vec::new(),
        include_auto_subs: false,
        subtitle_delivery: vela_core::tracks::SubtitleDeliveryMode::Embed,
    };

    let args = build_fallback_download_args(&req, &runtimes);
    assert!(args.iter().any(|a| a == "--ignore-config"));
    assert!(!args.iter().any(|a| a == "--no-warnings"));
    let tmpl_idx = args
        .iter()
        .position(|a| a == "--progress-template")
        .expect("progress-template");
    assert_eq!(args[tmpl_idx + 1], "%(progress)j");
    assert!(args.iter().any(|a| a == "--js-runtimes"));
    assert!(args.iter().any(|a| a == "--limit-rate"));
    assert!(args.iter().any(|a| a == "5242880"));
    assert!(args.iter().any(|a| a == "--extract-audio"));
    assert!(args.iter().any(|a| a == "mp3"));

    // Untrusted/malicious language tags must be rejected/filtered out
    let mut injected = req.clone();
    injected.format_profile = FormatProfile::Mp4Universal;
    injected.audio_language = Some("tr][ext=exe".to_string());
    injected.subtitle_langs = vec![
        "-all".to_string(),
        "en,--exec".to_string(),
        "tr".to_string(),
        "en-US".to_string(),
        "pt_BR".to_string(),
    ];
    let safe_args = build_fallback_download_args(&injected, &runtimes);
    let f_idx = safe_args.iter().position(|a| a == "-f").expect("-f");
    assert!(!safe_args[f_idx + 1].contains("ext=exe"));
    let sub_idx = safe_args
        .iter()
        .position(|a| a == "--sub-langs")
        .expect("--sub-langs");
    assert_eq!(safe_args[sub_idx + 1], "tr,en-US,pt_BR");
}

#[test]
fn parses_ytdlp_progress_json_lines_and_ignores_non_json() {
    assert!(parse_ytdlp_progress_line("[download] Destination: clip.mp4").is_none());

    let dl = parse_ytdlp_progress_line(
        r#"{"status":"downloading","downloaded_bytes":102400,"total_bytes_estimate":204800,"speed":51200.0,"fragment_index":3,"fragment_count":10}"#,
    )
    .expect("downloading json");
    assert_eq!(dl.status, "downloading");
    assert_eq!(dl.downloaded_bytes, 102400);
    assert_eq!(dl.total_bytes, Some(204800));
    assert_eq!(dl.fragment_index, Some(3));
    assert_eq!(dl.fragment_count, Some(10));

    let done = parse_ytdlp_progress_line(r#"{"status":"finished","total_bytes":204800}"#)
        .expect("finished json");
    assert_eq!(done.status, "finished");
    assert_eq!(done.total_bytes, Some(204800));
}

#[tokio::test]
async fn downloads_from_local_http_server_using_real_ytdlp_under_job_object() {
    let paths = ToolPaths::default_data_dir().expect("tool paths");
    let job = ProcessJob::new().expect("job");
    let temp = TempDirGuard::new("real_fb").expect("temp");
    let gen = temp.path().join("gen");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&gen).expect("gen");
    std::fs::create_dir_all(&work).expect("work");

    let sample_mp4 = gen.join("clip.mp4");
    assert!(Command::new(&paths.ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=green:s=320x180:r=24:d=1",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100:duration=1",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-c:a",
            "aac",
        ])
        .arg(&sample_mp4)
        .status()
        .expect("ffmpeg sample")
        .success());
    let payload = std::fs::read(&sample_mp4).expect("read sample");
    let expected_len = payload.len();

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                accepted = listener.accept() => {
                    let Ok((mut sock, _)) = accepted else { continue };
                    let body = payload.clone();
                    tokio::spawn(async move {
                        let mut buf = [0u8; 2048];
                        let n = sock.read(&mut buf).await.unwrap_or(0);
                        let req_txt = String::from_utf8_lossy(&buf[..n]);
                        let is_head = req_txt.starts_with("HEAD ");
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        if !is_head {
                            let _ = sock.write_all(&body).await;
                        }
                    });
                }
            }
        }
    });

    let url = SafeHttpUrl::parse(&format!("http://127.0.0.1:{}/clip.mp4", addr.port())).unwrap();
    let (prog_tx, mut prog_rx) = mpsc::channel::<YtdlpProgressEvent>(64);
    let (_stop_tx, stop_rx) = watch::channel(YtdlpStopSignal::Running);

    let res = download_with_ytdlp_fallback(
        &paths.yt_dlp,
        &job,
        &YtdlpDownloadRequest {
            source_url: url,
            work_dir: work,
            ffmpeg_path: paths.ffmpeg.clone(),
            format_profile: FormatProfile::Mp4Universal,
            max_bandwidth_bps: None,
            quality_max_height: None,
            audio_language: None,
            audio_prefer_original: true,
            subtitle_langs: Vec::new(),
            include_auto_subs: false,
            subtitle_delivery: vela_core::tracks::SubtitleDeliveryMode::Embed,
        },
        prog_tx,
        stop_rx,
    )
    .await
    .expect("yt-dlp fallback download");

    let _ = shutdown_tx.send(());
    let mut events = Vec::new();
    while let Some(ev) = prog_rx.recv().await {
        events.push(ev);
    }

    assert!(res.file_path.is_file());
    assert_eq!(res.total_bytes as usize, expected_len);
    assert!(!events.is_empty(), "expected yt-dlp JSON progress events");

    let verify = verify_media_fast(
        &paths.ffprobe,
        &job,
        &res.file_path,
        VerifyExpectation {
            expect_video: true,
            expect_audio: true,
            expected_duration_secs: None,
            ..VerifyExpectation::default()
        },
    )
    .await
    .expect("verify fallback output");
    assert!(verify.has_video && verify.has_audio);
}

#[tokio::test]
async fn ytdlp_fallback_completes_without_spin_when_stop_sender_dropped() {
    let paths = ToolPaths::default_data_dir().expect("tool paths");
    let job = ProcessJob::new().expect("job");
    let temp = TempDirGuard::new("drop_stop").expect("temp");
    let gen = temp.path().join("gen");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&gen).expect("gen");
    std::fs::create_dir_all(&work).expect("work");

    let sample_mp4 = gen.join("clip.mp4");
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
        ])
        .arg(&sample_mp4)
        .status()
        .expect("ffmpeg sample")
        .success());
    let payload = std::fs::read(&sample_mp4).expect("read sample");

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                accepted = listener.accept() => {
                    let Ok((mut sock, _)) = accepted else { continue };
                    let body = payload.clone();
                    tokio::spawn(async move {
                        let mut buf = [0u8; 2048];
                        let n = sock.read(&mut buf).await.unwrap_or(0);
                        let req_txt = String::from_utf8_lossy(&buf[..n]);
                        let is_head = req_txt.starts_with("HEAD ");
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        if !is_head {
                            let _ = sock.write_all(&body).await;
                        }
                    });
                }
            }
        }
    });

    let url = SafeHttpUrl::parse(&format!("http://127.0.0.1:{}/clip.mp4", addr.port())).unwrap();
    let (prog_tx, _prog_rx) = mpsc::channel::<YtdlpProgressEvent>(16);
    let (stop_tx, stop_rx) = watch::channel(YtdlpStopSignal::Running);
    drop(stop_tx);

    let res = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        download_with_ytdlp_fallback(
            &paths.yt_dlp,
            &job,
            &YtdlpDownloadRequest {
                source_url: url,
                work_dir: work,
                ffmpeg_path: paths.ffmpeg.clone(),
                format_profile: FormatProfile::Mp4Universal,
                max_bandwidth_bps: None,
                quality_max_height: None,
                audio_language: None,
                audio_prefer_original: true,
                subtitle_langs: Vec::new(),
                include_auto_subs: false,
                subtitle_delivery: vela_core::tracks::SubtitleDeliveryMode::Embed,
            },
            prog_tx,
            stop_rx,
        ),
    )
    .await
    .expect("must not hang")
    .expect("download succeeds");
    let _ = shutdown_tx.send(());
    assert!(res.file_path.is_file());
}
