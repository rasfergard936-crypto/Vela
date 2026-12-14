mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use tokio::sync::watch;
use vela_core::url::SafeHttpUrl;
use vela_core::StreamKind;
use vela_engine::direct_stream::{download_direct_streams, DirectStreamSpec};
use vela_engine::error::EngineError;
use vela_engine::hls_downloader::{DownloadProgress, HlsEngine};
use vela_engine::http_client::HttpClientConfig;
use vela_engine::regulator::RegulatorConfig;

use common::mock_cdn::{start_mock_cdn, MockCdnConfig};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_direct_{label}_{nanos}"));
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
async fn downloads_concurrent_direct_video_and_audio_with_monotonic_progress() {
    let video_bytes: Vec<u8> = (0..1_200_000).map(|i| (i % 251) as u8).collect();
    let audio_bytes: Vec<u8> = (0..220_000).map(|i| ((i * 7) % 241) as u8).collect();

    let mut extra_routes = HashMap::new();
    extra_routes.insert("/direct/video.mp4".to_string(), video_bytes.clone());
    extra_routes.insert("/direct/audio.m4a".to_string(), audio_bytes.clone());

    let cdn = start_mock_cdn(MockCdnConfig {
        hard_rps_limit: 50,
        reset_every_n_segment_requests: None,
        video_segment_sizes: Vec::new(),
        audio_segment_sizes: Vec::new(),
        extra_routes,
    })
    .await
    .expect("mock cdn");

    let temp = TempDirGuard::new("concurrent").expect("temp dir");
    let v_out = temp.path().join("video.mp4");
    let a_out = temp.path().join("audio.m4a");

    let cfg = HttpClientConfig {
        extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
        ..HttpClientConfig::default()
    };

    let (progress_tx, mut progress_rx) = watch::channel(DownloadProgress::default());
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    let monitor = tokio::spawn(async move {
        let mut last = 0.0_f64;
        let mut backward = 0u64;
        let mut max_downloaded_bytes = 0u64;
        let mut last_total_bytes_est = None;
        let mut saw_nonzero_bytes = false;
        let mut saw_finite_speed = false;
        let mut bytes_exceeded_est = false;
        while progress_rx.changed().await.is_ok() {
            let snap = progress_rx.borrow().clone();
            if snap.percent + f64::EPSILON < last {
                backward += 1;
            }
            if snap.downloaded_bytes > 0 {
                saw_nonzero_bytes = true;
            }
            if snap.smoothed_bytes_per_sec.is_finite() {
                saw_finite_speed = true;
            }
            if let Some(est) = snap.total_bytes_est {
                if snap.downloaded_bytes > est {
                    bytes_exceeded_est = true;
                }
            }
            max_downloaded_bytes = max_downloaded_bytes.max(snap.downloaded_bytes);
            last_total_bytes_est = snap.total_bytes_est;
            last = snap.percent;
        }
        (
            backward,
            last,
            max_downloaded_bytes,
            last_total_bytes_est,
            saw_nonzero_bytes,
            saw_finite_speed,
            bytes_exceeded_est,
        )
    });

    let report = download_direct_streams(
        &cfg,
        vec![
            DirectStreamSpec {
                kind: StreamKind::Video,
                url: SafeHttpUrl::parse(&format!("{}/direct/video.mp4", cdn.base_url()))
                    .expect("v url"),
                scoped_headers: None,
                output_path: v_out.clone(),
                expected_bytes: Some(video_bytes.len() as u64),
            },
            DirectStreamSpec {
                kind: StreamKind::Audio,
                url: SafeHttpUrl::parse(&format!("{}/direct/audio.m4a", cdn.base_url()))
                    .expect("a url"),
                scoped_headers: None,
                output_path: a_out.clone(),
                expected_bytes: Some(audio_bytes.len() as u64),
            },
        ],
        &progress_tx,
        cancel_rx,
    )
    .await
    .expect("download direct streams");

    drop(progress_tx);
    let (
        backward,
        last,
        max_downloaded_bytes,
        last_total_bytes_est,
        saw_nonzero_bytes,
        saw_finite_speed,
        bytes_exceeded_est,
    ) = monitor.await.expect("monitor");
    let expected_total = (video_bytes.len() + audio_bytes.len()) as u64;
    assert_eq!(backward, 0);
    assert!((last - 96.0).abs() < 0.01);
    assert!(saw_nonzero_bytes);
    assert!(saw_finite_speed);
    assert!(!bytes_exceeded_est);
    assert_eq!(max_downloaded_bytes, expected_total);
    assert_eq!(last_total_bytes_est, Some(expected_total));
    assert_eq!(report.total_bytes, expected_total);
    assert_eq!(std::fs::read(&v_out).expect("read v"), video_bytes);
    assert_eq!(std::fs::read(&a_out).expect("read a"), audio_bytes);
}

#[tokio::test]
async fn direct_stream_discovers_total_bytes_est_from_content_length_when_expected_none() {
    let payload: Vec<u8> = (0..350_000).map(|i| (i % 239) as u8).collect();
    let expected_len = payload.len() as u64;
    let mut extra_routes = HashMap::new();
    extra_routes.insert("/direct/single.mp4".to_string(), payload.clone());

    let cdn = start_mock_cdn(MockCdnConfig {
        hard_rps_limit: 50,
        reset_every_n_segment_requests: None,
        video_segment_sizes: Vec::new(),
        audio_segment_sizes: Vec::new(),
        extra_routes,
    })
    .await
    .expect("mock cdn");

    let temp = TempDirGuard::new("content_len").expect("temp dir");
    let out = temp.path().join("single.mp4");
    let cfg = HttpClientConfig {
        extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
        ..HttpClientConfig::default()
    };

    let (progress_tx, mut progress_rx) = watch::channel(DownloadProgress::default());
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    let monitor = tokio::spawn(async move {
        let mut last_downloaded = 0u64;
        let mut last_est = None;
        while progress_rx.changed().await.is_ok() {
            let snap = progress_rx.borrow().clone();
            last_downloaded = snap.downloaded_bytes;
            last_est = snap.total_bytes_est;
        }
        (last_downloaded, last_est)
    });

    let report = download_direct_streams(
        &cfg,
        vec![DirectStreamSpec {
            kind: StreamKind::Video,
            url: SafeHttpUrl::parse(&format!("{}/direct/single.mp4", cdn.base_url())).expect("url"),
            scoped_headers: None,
            output_path: out.clone(),
            expected_bytes: None,
        }],
        &progress_tx,
        cancel_rx,
    )
    .await
    .expect("download single direct stream");

    drop(progress_tx);
    let (last_downloaded, last_est) = monitor.await.expect("monitor");
    assert_eq!(report.total_bytes, expected_len);
    assert_eq!(last_downloaded, expected_len);
    assert_eq!(last_est, Some(expected_len));
    assert_eq!(std::fs::read(&out).expect("read out"), payload);
}

#[tokio::test]
async fn direct_download_respects_cancellation_and_hls_inspects_master_and_media() {
    let mut extra_routes = HashMap::new();
    extra_routes.insert("/direct/big.mp4".to_string(), vec![42u8; 512_000]);
    extra_routes.insert(
        "/hls/single.m3u8".to_string(),
        b"#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2.0,\n/hls/seg0.ts\n#EXT-X-ENDLIST\n".to_vec(),
    );
    extra_routes.insert("/hls/seg0.ts".to_string(), vec![11u8; 4096]);

    let cdn = start_mock_cdn(MockCdnConfig {
        hard_rps_limit: 50,
        reset_every_n_segment_requests: None,
        video_segment_sizes: vec![2048],
        audio_segment_sizes: vec![1024],
        extra_routes,
    })
    .await
    .expect("mock cdn");

    let cfg = HttpClientConfig {
        extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
        ..HttpClientConfig::default()
    };

    let temp = TempDirGuard::new("cancel_inspect").expect("temp dir");
    let (progress_tx, _rx) = watch::channel(DownloadProgress::default());
    let (cancel_tx, cancel_rx) = watch::channel(true);
    let _ = cancel_tx;

    let res = download_direct_streams(
        &cfg,
        vec![DirectStreamSpec {
            kind: StreamKind::Video,
            url: SafeHttpUrl::parse(&format!("{}/direct/big.mp4", cdn.base_url())).expect("url"),
            scoped_headers: None,
            output_path: temp.path().join("big.mp4"),
            expected_bytes: None,
        }],
        &progress_tx,
        cancel_rx,
    )
    .await;
    assert!(matches!(res, Err(EngineError::Cancelled)));

    let engine = HlsEngine::new(cfg, RegulatorConfig::default()).expect("engine");
    let master_url =
        SafeHttpUrl::parse(&format!("{}/master.m3u8", cdn.base_url())).expect("master");
    let master_info = engine
        .inspect_hls_url(&master_url)
        .await
        .expect("inspect master");
    assert!(master_info.is_master);
    assert!(master_info.has_separate_audio);

    let media_url =
        SafeHttpUrl::parse(&format!("{}/hls/single.m3u8", cdn.base_url())).expect("media");
    let media_info = engine
        .inspect_hls_url(&media_url)
        .await
        .expect("inspect media");
    assert!(!media_info.is_master);
    assert!(!media_info.has_separate_audio);
    assert_eq!(media_info.segment_count_hint, Some(1));

    let (_c_tx, c_rx) = watch::channel(false);
    let dl_report = engine
        .download_hls_urls(
            &media_url,
            None,
            &temp.path().join("hls_dl"),
            &progress_tx,
            c_rx,
        )
        .await
        .expect("download single media hls");
    assert_eq!(dl_report.video_files.len(), 1);
    assert!(dl_report.audio_files.is_empty());
}
