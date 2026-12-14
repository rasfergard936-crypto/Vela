mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use tokio::sync::watch;
use vela_core::manifest::{parse_hls_manifest, ValidatedManifest};
use vela_core::progress::MonotonicProgressTracker;
use vela_core::state::{transition, JobEvent, JobState};
use vela_core::url::SafeHttpUrl;
use vela_core::StreamKind;
use vela_engine::hls_downloader::{DownloadProgress, HlsEngine, StreamSpec};
use vela_engine::http_client::HttpClientConfig;
use vela_engine::regulator::RegulatorConfig;

use common::mock_cdn::{start_mock_cdn, MockCdnConfig};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Result<Self, std::io::Error> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_mux_{label}_{nanos}"));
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
async fn ffmpeg_single_pass_mux_and_fast_ffprobe_verify() {
    let local_app_data = std::env::var("LOCALAPPDATA").unwrap();
    let ffmpeg = PathBuf::from(&local_app_data)
        .join("Vela")
        .join("bin")
        .join("ffmpeg.exe");
    let ffprobe = PathBuf::from(&local_app_data)
        .join("Vela")
        .join("bin")
        .join("ffprobe.exe");
    assert!(ffmpeg.exists(), "missing ffmpeg.exe at {ffmpeg:?}");
    assert!(ffprobe.exists(), "missing ffprobe.exe at {ffprobe:?}");

    let temp = TempDirGuard::new("smoke").unwrap();
    let gen_dir = temp.path().join("gen");
    std::fs::create_dir_all(&gen_dir).unwrap();

    let mut extra_routes = HashMap::new();
    let mut v_m3u8 = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:0\n");
    let mut a_m3u8 = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:0\n");

    for i in 0..3 {
        let v_ts = gen_dir.join(format!("v{i}.ts"));
        let status = Command::new(&ffmpeg)
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:s=320x180:r=24:d=1",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-f",
                "mpegts",
            ])
            .arg(&v_ts)
            .status()
            .unwrap();
        assert!(status.success(), "ffmpeg video segment gen failed");
        extra_routes.insert(format!("/mux/v{i}.ts"), std::fs::read(&v_ts).unwrap());
        v_m3u8.push_str(&format!("#EXTINF:1.0,\n/mux/v{i}.ts\n"));

        let a_ts = gen_dir.join(format!("a{i}.ts"));
        let status = Command::new(&ffmpeg)
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=44100:duration=1",
                "-c:a",
                "aac",
                "-f",
                "mpegts",
            ])
            .arg(&a_ts)
            .status()
            .unwrap();
        assert!(status.success(), "ffmpeg audio segment gen failed");
        extra_routes.insert(format!("/mux/a{i}.ts"), std::fs::read(&a_ts).unwrap());
        a_m3u8.push_str(&format!("#EXTINF:1.0,\n/mux/a{i}.ts\n"));
    }
    v_m3u8.push_str("#EXT-X-ENDLIST\n");
    a_m3u8.push_str("#EXT-X-ENDLIST\n");

    let cdn = start_mock_cdn(MockCdnConfig {
        hard_rps_limit: 50,
        reset_every_n_segment_requests: None,
        video_segment_sizes: Vec::new(),
        audio_segment_sizes: Vec::new(),
        extra_routes,
    })
    .await
    .unwrap();

    let v_url = SafeHttpUrl::parse(&format!("{}/mux/v.m3u8", cdn.base_url())).unwrap();
    let a_url = SafeHttpUrl::parse(&format!("{}/mux/a.m3u8", cdn.base_url())).unwrap();
    let ValidatedManifest::Media(v_media) = parse_hls_manifest(&v_url, v_m3u8.as_bytes()).unwrap()
    else {
        panic!("expected video media");
    };
    let ValidatedManifest::Media(a_media) = parse_hls_manifest(&a_url, a_m3u8.as_bytes()).unwrap()
    else {
        panic!("expected audio media");
    };

    let engine = HlsEngine::new(
        HttpClientConfig {
            extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
            ..HttpClientConfig::default()
        },
        RegulatorConfig::default(),
    )
    .unwrap();

    let dl_dir = temp.path().join("dl");
    let (progress_tx, _rx) = watch::channel(DownloadProgress::default());
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let report = engine
        .download_streams(
            vec![
                StreamSpec {
                    kind: StreamKind::Video,
                    manifest: v_media,
                    output_dir: dl_dir.join("v"),
                },
                StreamSpec {
                    kind: StreamKind::Audio,
                    manifest: a_media,
                    output_dir: dl_dir.join("a"),
                },
            ],
            &progress_tx,
            cancel_rx,
        )
        .await
        .unwrap();
    let _ = cdn
        .total_requests
        .load(std::sync::atomic::Ordering::Relaxed);

    let mut state = transition(JobState::Downloading, JobEvent::AllStreamsFetched).unwrap();
    assert_eq!(state, JobState::Muxing);
    let mut tracker = MonotonicProgressTracker::new(3, 3);
    assert!((tracker.update_download(3, 3, 0.0).percent - 96.0).abs() < 0.01);

    let v_concat = dl_dir.join("v_list.txt");
    let a_concat = dl_dir.join("a_list.txt");
    write_concat_list(&v_concat, &report.video_files).unwrap();
    write_concat_list(&a_concat, &report.audio_files).unwrap();

    let final_mp4 = temp.path().join("final.mp4");
    let mux_status = Command::new(&ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "concat",
            "-safe",
            "0",
            "-i",
        ])
        .arg(&v_concat)
        .args(["-f", "concat", "-safe", "0", "-i"])
        .arg(&a_concat)
        .args(["-c", "copy", "-movflags", "+faststart"])
        .arg(&final_mp4)
        .status()
        .unwrap();
    assert!(mux_status.success(), "single-pass ffmpeg mux failed");

    state = transition(state, JobEvent::MuxCompleted).unwrap();
    assert_eq!(state, JobState::Verifying);
    assert!((tracker.update_muxing(1.0).percent - 99.0).abs() < 0.01);

    let probe_start = Instant::now();
    let probe_out = Command::new(&ffprobe)
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type,codec_name:format=duration",
            "-of",
            "default=noprint_wrappers=1",
        ])
        .arg(&final_mp4)
        .output()
        .unwrap();
    let probe_elapsed = probe_start.elapsed();
    assert!(probe_out.status.success(), "ffprobe failed");
    assert!(
        probe_elapsed < Duration::from_secs(1),
        "ffprobe took too long: {probe_elapsed:?}"
    );

    let stdout = String::from_utf8_lossy(&probe_out.stdout);
    assert!(stdout.contains("codec_name=h264"), "missing h264: {stdout}");
    assert!(stdout.contains("codec_name=aac"), "missing aac: {stdout}");

    let total_bytes = std::fs::metadata(&final_mp4).unwrap().len();
    state = transition(
        state,
        JobEvent::VerifyCompleted {
            output_path: final_mp4,
            total_bytes,
        },
    )
    .unwrap();
    assert!(matches!(state, JobState::Completed { .. }));
    assert_eq!(tracker.mark_completed().percent, 100.0);
    println!("Muxed MP4 ({total_bytes} bytes) verified by ffprobe in {probe_elapsed:?}");
}

fn write_concat_list(list_path: &Path, files: &[PathBuf]) -> std::io::Result<()> {
    let mut text = String::new();
    for f in files {
        let escaped = f
            .to_string_lossy()
            .replace('\\', "/")
            .replace('\'', "'\\''");
        text.push_str(&format!("file '{escaped}'\n"));
    }
    std::fs::write(list_path, text)
}
