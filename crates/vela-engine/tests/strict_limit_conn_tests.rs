mod common;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{watch, Mutex};
use vela_core::types::SpeedProfile;
use vela_core::url::SafeHttpUrl;
use vela_engine::hls_downloader::{DownloadProgress, HlsEngine};
use vela_engine::http_client::HttpClientConfig;
use vela_engine::regulator::RegulatorConfig;

use common::mock_cdn::expected_segment_markers;
use common::strict_cdn::{start_strict_cdn, StrictCdnConfig};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_strict_{label}_{nanos}"));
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

fn build_hls_routes(video_count: usize, audio_count: usize) -> HashMap<String, Vec<u8>> {
    let mut routes = HashMap::new();
    let master = "\
#EXTM3U
#EXT-X-VERSION:4
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a0\",NAME=\"Main\",DEFAULT=YES,URI=\"/audio.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=4000000,RESOLUTION=1280x720,AUDIO=\"a0\"
/video.m3u8
";
    routes.insert("/master.m3u8".to_string(), master.as_bytes().to_vec());

    let mut video_m3u8 = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:4\n");
    for i in 0..video_count {
        let path = format!("/video/seg_{i}.ts");
        video_m3u8.push_str(&format!("#EXTINF:4.0,\n{path}\n"));
        routes.insert(path, make_marked_payload(32 * 1024, b'V', i));
    }
    video_m3u8.push_str("#EXT-X-ENDLIST\n");
    routes.insert("/video.m3u8".to_string(), video_m3u8.into_bytes());

    let mut audio_m3u8 = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:4\n");
    for i in 0..audio_count {
        let path = format!("/audio/seg_{i}.ts");
        audio_m3u8.push_str(&format!("#EXTINF:4.0,\n{path}\n"));
        routes.insert(path, make_marked_payload(8 * 1024, b'A', i));
    }
    audio_m3u8.push_str("#EXT-X-ENDLIST\n");
    routes.insert("/audio.m3u8".to_string(), audio_m3u8.into_bytes());

    routes
}

fn make_marked_payload(size: usize, kind_tag: u8, idx: usize) -> Vec<u8> {
    let mut buf: Vec<u8> = (0..size).map(|i| ((i * 29 + 3) % 251) as u8).collect();
    let (head, tail) = expected_segment_markers(kind_tag, idx);
    buf[..8].copy_from_slice(&head);
    buf[size - 8..size].copy_from_slice(&tail);
    buf
}

fn assert_segment_files_intact(files: &[PathBuf], expected_len: usize, kind_tag: u8) {
    for (idx, path) in files.iter().enumerate() {
        let read_res = std::fs::read(path);
        assert!(read_res.is_ok(), "failed to read segment file {path:?}");
        if let Ok(data) = read_res {
            assert_eq!(data.len(), expected_len, "length mismatch at {idx}");
            let (head, tail) = expected_segment_markers(kind_tag, idx);
            assert_eq!(&data[..8], &head);
            assert_eq!(&data[data.len() - 8..], &tail);
        }
    }
}

#[tokio::test]
async fn strict_limit_conn_and_low_rps_completes_with_smart_profile_and_recovers_concurrency() {
    let cdn = start_strict_cdn(StrictCdnConfig {
        routes: build_hls_routes(20, 4),
        max_concurrent_segments: Some(2),
        segment_rps_limit: Some(0.85),
        segment_delay: Duration::from_millis(200),
        blocked_paths: Arc::new(Mutex::new(HashSet::new())),
    })
    .await
    .expect("start strict cdn");

    let temp = TempDirGuard::new("limit_conn").expect("temp dir");
    let http_cfg = HttpClientConfig {
        extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
        ..HttpClientConfig::default()
    };
    let engine = HlsEngine::new(http_cfg, RegulatorConfig::for_profile(SpeedProfile::Smart))
        .expect("hls engine");
    let reg = Arc::clone(engine.regulator());
    let stop_sampler = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop_sampler);

    let sampler = tokio::spawn(async move {
        let mut min_video = usize::MAX;
        let mut min_audio = usize::MAX;
        let mut min_rps = f64::MAX;
        while !stop_flag.load(Ordering::Relaxed) {
            let stats = reg.stats_for("127.0.0.1").await;
            min_video = min_video.min(stats.video_concurrency);
            min_audio = min_audio.min(stats.audio_concurrency);
            min_rps = min_rps.min(stats.host_rps);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        (min_video, min_audio, min_rps)
    });

    let master_url =
        SafeHttpUrl::parse(&format!("{}/master.m3u8", cdn.base_url())).expect("master url");
    let (prog_tx, _prog_rx) = watch::channel(DownloadProgress::default());
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    let report = engine
        .resolve_and_download_master(&master_url, temp.path(), &prog_tx, cancel_rx)
        .await
        .expect("strict server download must succeed under Smart profile");

    stop_sampler.store(true, Ordering::Relaxed);
    let (min_video, min_audio, min_rps) = sampler.await.expect("sampler join");
    let final_stats = engine.regulator().stats_for("127.0.0.1").await;

    assert_eq!(report.video_files.len(), 20);
    assert_eq!(report.audio_files.len(), 4);
    assert_segment_files_intact(&report.video_files, 32 * 1024, b'V');
    assert_segment_files_intact(&report.audio_files, 8 * 1024, b'A');

    assert!(
        cdn.status_503_count.load(Ordering::SeqCst) > 0,
        "expected limit_conn=2 to trigger HTTP 503"
    );
    assert!(
        cdn.status_429_count.load(Ordering::SeqCst) > 0,
        "expected low RPS limit to trigger HTTP 429"
    );
    assert_eq!(
        min_video, 1,
        "expected video concurrency to adapt down to 1"
    );
    assert_eq!(
        min_audio, 1,
        "expected audio concurrency to adapt down to 1"
    );
    assert!(
        min_rps < 1.0,
        "expected host_rps to drop below 1.0 floor, min was {min_rps}"
    );
    assert!(
        final_stats.video_concurrency > min_video,
        "expected video concurrency recovery above {min_video}, got {}",
        final_stats.video_concurrency
    );
}

#[tokio::test]
async fn healthy_fast_server_never_reduces_concurrency_or_rps() {
    let cdn = start_strict_cdn(StrictCdnConfig {
        routes: build_hls_routes(20, 20),
        max_concurrent_segments: None,
        segment_rps_limit: None,
        segment_delay: Duration::from_millis(10),
        blocked_paths: Arc::new(Mutex::new(HashSet::new())),
    })
    .await
    .expect("start fast cdn");

    let temp = TempDirGuard::new("fast_healthy").expect("temp dir");
    let http_cfg = HttpClientConfig {
        extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
        ..HttpClientConfig::default()
    };
    let engine = HlsEngine::new(http_cfg, RegulatorConfig::for_profile(SpeedProfile::Smart))
        .expect("hls engine");
    let reg = Arc::clone(engine.regulator());
    let stop_sampler = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop_sampler);

    let sampler = tokio::spawn(async move {
        let mut min_video = usize::MAX;
        let mut min_audio = usize::MAX;
        let mut min_rps = f64::MAX;
        while !stop_flag.load(Ordering::Relaxed) {
            let stats = reg.stats_for("127.0.0.1").await;
            min_video = min_video.min(stats.video_concurrency);
            min_audio = min_audio.min(stats.audio_concurrency);
            min_rps = min_rps.min(stats.host_rps);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        (min_video, min_audio, min_rps)
    });

    let master_url =
        SafeHttpUrl::parse(&format!("{}/master.m3u8", cdn.base_url())).expect("master url");
    let (prog_tx, _prog_rx) = watch::channel(DownloadProgress::default());
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    let report = engine
        .resolve_and_download_master(&master_url, temp.path(), &prog_tx, cancel_rx)
        .await
        .expect("healthy fast download");

    stop_sampler.store(true, Ordering::Relaxed);
    let (min_video, min_audio, min_rps) = sampler.await.expect("sampler join");
    let final_stats = engine.regulator().stats_for("127.0.0.1").await;

    assert_eq!(report.video_files.len(), 20);
    assert_eq!(report.audio_files.len(), 20);
    assert_eq!(report.rate_limit_hits, 0);
    assert_eq!(cdn.status_429_count.load(Ordering::SeqCst), 0);
    assert_eq!(cdn.status_503_count.load(Ordering::SeqCst), 0);
    assert!(min_video >= 4, "video concurrency dropped to {min_video}");
    assert!(min_audio >= 2, "audio concurrency dropped to {min_audio}");
    assert!(min_rps >= 14.0, "host_rps dropped to {min_rps}");
    assert!(final_stats.host_rps >= 14.0);
}
