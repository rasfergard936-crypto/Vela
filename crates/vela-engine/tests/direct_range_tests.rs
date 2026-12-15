mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::watch;
use vela_core::types::SpeedProfile;
use vela_core::url::SafeHttpUrl;
use vela_core::StreamKind;
use vela_engine::direct_range::{choose_chunk_size, parse_content_range, DirectRangeConfig};
use vela_engine::direct_stream::{
    download_direct_streams_with_options, DirectStreamOptions, DirectStreamSpec,
};
use vela_engine::hls_downloader::DownloadProgress;
use vela_engine::http_client::HttpClientConfig;
use vela_engine::rate_control::{RegulatorConfig, StopSignal};
use vela_engine::regulator::HostRegulator;

use common::range_cdn::{start_range_cdn, RangeCdnConfig, RouteAction};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_range_{label}_{nanos}"));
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
fn parses_content_range_and_chooses_adaptive_chunk_sizes_for_video_and_audio() {
    assert_eq!(
        parse_content_range("bytes 0-65535/262144"),
        Some((0, 65535, Some(262144)))
    );
    assert_eq!(parse_content_range("bytes 0-99/*"), Some((0, 99, None)));
    assert_eq!(parse_content_range("invalid"), None);

    let def = DirectRangeConfig::default();
    let a_chunk = choose_chunk_size(StreamKind::Audio, Some(10 * 1024 * 1024), &def);
    assert!((256 * 1024..=2 * 1024 * 1024).contains(&a_chunk));
    assert!(10 * 1024 * 1024 / a_chunk >= 4);

    let v_chunk = choose_chunk_size(StreamKind::Video, Some(120 * 1024 * 1024), &def);
    assert_eq!(v_chunk, 8 * 1024 * 1024);
}

#[tokio::test]
async fn parallel_http_206_range_downloads_both_video_and_audio_with_429_recovery() {
    let video_bytes: Vec<u8> = (0..380_000).map(|i| ((i * 13 + 3) % 251) as u8).collect();
    let audio_bytes: Vec<u8> = (0..180_000).map(|i| ((i * 7 + 19) % 241) as u8).collect();

    let mut routes = HashMap::new();
    routes.insert(
        "/v.mp4".to_string(),
        RouteAction::Bytes {
            data: video_bytes.clone(),
            support_range: true,
            delay_ms: 0,
        },
    );
    routes.insert(
        "/a.m4a".to_string(),
        RouteAction::Bytes {
            data: audio_bytes.clone(),
            support_range: true,
            delay_ms: 0,
        },
    );

    let cdn = start_range_cdn(RangeCdnConfig {
        routes,
        rate_limit_every_n: Some(5),
    })
    .await
    .expect("range cdn");

    let temp = TempDirGuard::new("206_va").expect("temp");
    let v_out = temp.path().join("video.mp4");
    let a_out = temp.path().join("audio.m4a");
    let work_dir = temp.path().join("work");
    std::fs::create_dir_all(&work_dir).expect("work");

    let (prog_tx, mut prog_rx) = watch::channel(DownloadProgress::default());
    let (_stop_tx, stop_rx) = watch::channel(StopSignal::Running);

    let monitor = tokio::spawn(async move {
        let mut prev = 0.0_f64;
        let mut backward = 0u64;
        while prog_rx.changed().await.is_ok() {
            let p = prog_rx.borrow().percent;
            if p + f64::EPSILON < prev {
                backward += 1;
            }
            prev = p;
        }
        (backward, prev)
    });

    let opts = DirectStreamOptions {
        regulator: Arc::new(HostRegulator::new(RegulatorConfig::for_profile(
            SpeedProfile::Smart,
        ))),
        bandwidth_limiter: None,
        range_config: DirectRangeConfig {
            video_chunk_bytes: 64 * 1024,
            audio_chunk_bytes: 32 * 1024,
            min_range_bytes: 16 * 1024,
        },
        stop_rx,
        store: None,
        job_id: None,
        work_dir: Some(work_dir),
    };

    let http_cfg = HttpClientConfig {
        extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
        ..HttpClientConfig::default()
    };

    let report = download_direct_streams_with_options(
        &http_cfg,
        vec![
            DirectStreamSpec {
                kind: StreamKind::Video,
                url: SafeHttpUrl::parse(&format!("{}/v.mp4", cdn.base_url())).unwrap(),
                scoped_headers: None,
                output_path: v_out.clone(),
                expected_bytes: Some(video_bytes.len() as u64),
            },
            DirectStreamSpec {
                kind: StreamKind::Audio,
                url: SafeHttpUrl::parse(&format!("{}/a.m4a", cdn.base_url())).unwrap(),
                scoped_headers: None,
                output_path: a_out.clone(),
                expected_bytes: Some(audio_bytes.len() as u64),
            },
        ],
        opts,
        &prog_tx,
    )
    .await
    .expect("download direct range");

    drop(prog_tx);
    let (backward, last_pct) = monitor.await.expect("monitor");
    assert_eq!(backward, 0);
    assert!((last_pct - 96.0).abs() < 0.01);
    assert_eq!(
        report.total_bytes,
        (video_bytes.len() + audio_bytes.len()) as u64
    );
    assert!(report.rate_limit_hits > 0);
    assert!(report.video_range_chunks > 1);
    assert!(report.audio_range_chunks > 1);
    assert_eq!(std::fs::read(&v_out).expect("read v"), video_bytes);
    assert_eq!(std::fs::read(&a_out).expect("read a"), audio_bytes);

    let reqs = cdn.recorded_requests().await;
    assert!(reqs.iter().any(|r| r.path == "/v.mp4" && r.range.is_some()));
    assert!(reqs.iter().any(|r| r.path == "/a.m4a" && r.range.is_some()));
}

#[tokio::test]
async fn falls_back_seamlessly_to_single_stream_when_server_ignores_range_with_200_ok() {
    let payload: Vec<u8> = (0..200_000).map(|i| (i % 251) as u8).collect();
    let mut routes = HashMap::new();
    routes.insert(
        "/no_range.mp4".to_string(),
        RouteAction::Bytes {
            data: payload.clone(),
            support_range: false,
            delay_ms: 0,
        },
    );

    let cdn = start_range_cdn(RangeCdnConfig {
        routes,
        rate_limit_every_n: None,
    })
    .await
    .expect("cdn");

    let temp = TempDirGuard::new("200_fallback").expect("temp");
    let out = temp.path().join("no_range.mp4");
    let (prog_tx, _prog_rx) = watch::channel(DownloadProgress::default());
    let (_stop_tx, stop_rx) = watch::channel(StopSignal::Running);

    let opts = DirectStreamOptions {
        regulator: Arc::new(HostRegulator::new(RegulatorConfig::default())),
        bandwidth_limiter: None,
        range_config: DirectRangeConfig {
            video_chunk_bytes: 32 * 1024,
            audio_chunk_bytes: 32 * 1024,
            min_range_bytes: 16 * 1024,
        },
        stop_rx,
        store: None,
        job_id: None,
        work_dir: Some(temp.path().join("work")),
    };

    let http_cfg = HttpClientConfig {
        extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
        ..HttpClientConfig::default()
    };

    let report = download_direct_streams_with_options(
        &http_cfg,
        vec![DirectStreamSpec {
            kind: StreamKind::Video,
            url: SafeHttpUrl::parse(&format!("{}/no_range.mp4", cdn.base_url())).unwrap(),
            scoped_headers: None,
            output_path: out.clone(),
            expected_bytes: Some(payload.len() as u64),
        }],
        opts,
        &prog_tx,
    )
    .await
    .expect("single stream fallback");

    assert_eq!(report.total_bytes, payload.len() as u64);
    assert_eq!(report.video_range_chunks, 0);
    assert_eq!(std::fs::read(&out).expect("read out"), payload);
    assert_eq!(
        cdn.path_hits_snapshot().await.get("/no_range.mp4"),
        Some(&1)
    );
}
