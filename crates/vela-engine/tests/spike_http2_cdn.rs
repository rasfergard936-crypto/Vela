mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use aes::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyIvInit};
use tokio::sync::watch;
use vela_core::manifest::{parse_hls_manifest, ValidatedManifest};
use vela_core::url::SafeHttpUrl;
use vela_core::StreamKind;
use vela_engine::hls_downloader::{DownloadProgress, HlsEngine, StreamSpec};
use vela_engine::http_client::HttpClientConfig;
use vela_engine::regulator::RegulatorConfig;

use common::mock_cdn::{expected_segment_markers, start_mock_cdn, MockCdnConfig};

type Aes128CbcEnc = cbc::Encryptor<aes::Aes128>;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Result<Self, std::io::Error> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_spike_{label}_{nanos}"));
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

fn generate_vbr_video_sizes(count: usize) -> Vec<usize> {
    (0..count)
        .map(|i| match i % 5 {
            0 => 2_500_000,
            1 => 524_288,
            2 => 1_800_000,
            3 => 900_000,
            _ => 1_550_000,
        })
        .collect()
}

fn generate_audio_sizes(count: usize) -> Vec<usize> {
    (0..count)
        .map(|i| 40_960 + ((i * 17_389) % 81_920))
        .collect()
}

#[tokio::test]
async fn spike_200_segments_vbr_video_and_audio_under_hard_12_rps_and_5pct_resets() {
    let video_sizes = generate_vbr_video_sizes(100);
    let audio_sizes = generate_audio_sizes(100);

    let cdn = start_mock_cdn(MockCdnConfig {
        hard_rps_limit: 12,
        reset_every_n_segment_requests: Some(20),
        video_segment_sizes: video_sizes.clone(),
        audio_segment_sizes: audio_sizes.clone(),
        extra_routes: HashMap::new(),
    })
    .await
    .unwrap();

    let temp = TempDirGuard::new("200seg").unwrap();
    let engine = HlsEngine::new(
        HttpClientConfig {
            extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
            ..HttpClientConfig::default()
        },
        RegulatorConfig::default(),
    )
    .unwrap();

    let master_url = SafeHttpUrl::parse(&format!("{}/master.m3u8", cdn.base_url())).unwrap();
    let (progress_tx, mut progress_rx) = watch::channel(DownloadProgress::default());
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    let monitor = tokio::spawn(async move {
        let mut last_pct = 0.0_f64;
        let mut backward_jumps = 0u64;
        let mut updates = 0u64;
        let mut last_bytes = 0u64;
        let mut byte_regressions = 0u64;
        while progress_rx.changed().await.is_ok() {
            let snap = progress_rx.borrow().clone();
            updates += 1;
            if snap.percent + f64::EPSILON < last_pct {
                backward_jumps += 1;
            }
            if snap.downloaded_bytes < last_bytes {
                byte_regressions += 1;
            }
            last_bytes = snap.downloaded_bytes;
            last_pct = snap.percent;
        }
        (
            updates,
            backward_jumps,
            last_pct,
            last_bytes,
            byte_regressions,
        )
    });

    let report = tokio::time::timeout(
        Duration::from_secs(90),
        engine.resolve_and_download_master(&master_url, temp.path(), &progress_tx, cancel_rx),
    )
    .await
    .expect("spike download timed out after 90s")
    .expect("spike download failed");

    drop(progress_tx);
    let (updates, backward_jumps, last_pct, last_bytes, byte_regressions) = monitor.await.unwrap();

    assert_eq!(backward_jumps, 0, "progress jumped backward!");
    assert_eq!(byte_regressions, 0, "downloaded_bytes regressed!");
    assert!(last_bytes > 0);
    assert_eq!(last_bytes, report.total_bytes);
    assert!(updates >= 200);
    assert!((last_pct - 96.0).abs() < 0.01);

    assert_eq!(report.video_files.len(), 100);
    assert_eq!(report.audio_files.len(), 100);
    for (idx, path) in report.video_files.iter().enumerate() {
        let data = std::fs::read(path).unwrap();
        assert_eq!(
            data.len(),
            video_sizes[idx],
            "video seg {idx} size mismatch"
        );
        let (head, tail) = expected_segment_markers(b'V', idx);
        assert_eq!(&data[..8], &head);
        assert_eq!(&data[data.len() - 8..], &tail);
    }
    for (idx, path) in report.audio_files.iter().enumerate() {
        let data = std::fs::read(path).unwrap();
        assert_eq!(
            data.len(),
            audio_sizes[idx],
            "audio seg {idx} size mismatch"
        );
        let (head, tail) = expected_segment_markers(b'A', idx);
        assert_eq!(&data[..8], &head);
        assert_eq!(&data[data.len() - 8..], &tail);
    }

    assert!(report.http2_responses >= 200);
    assert!(report.transport_retries >= 5);
    assert!(report.max_inter_completion_gap_audio < Duration::from_secs(8));
    assert!(report.max_inter_completion_gap_video < Duration::from_secs(8));

    let reg_stats = engine.regulator().stats_for("127.0.0.1").await;
    println!(
        "=== SPIKE METRICS ===\n\
         Elapsed: {:.2}s | Total MB: {:.2} MB | Total HTTP requests: {}\n\
         HTTP/2 responses: {} | Mock 429s: {} | Simulated resets: {} | Transport retries: {}\n\
         Max gap video: {:?} | Max gap audio: {:?}\n\
         Final host RPS: {:.2} | Video conc: {} | Audio conc: {}\n\
         Progress updates: {} | Backward jumps: {}",
        report.elapsed.as_secs_f64(),
        (report.total_bytes as f64) / (1024.0 * 1024.0),
        cdn.total_requests
            .load(std::sync::atomic::Ordering::Relaxed),
        report.http2_responses,
        cdn.rate_limited_responses
            .load(std::sync::atomic::Ordering::Relaxed),
        cdn.simulated_resets
            .load(std::sync::atomic::Ordering::Relaxed),
        report.transport_retries,
        report.max_inter_completion_gap_video,
        report.max_inter_completion_gap_audio,
        reg_stats.host_rps,
        reg_stats.video_concurrency,
        reg_stats.audio_concurrency,
        updates,
        backward_jumps,
    );
}

#[tokio::test]
async fn aes128_hls_segments_decrypt_and_verify_over_http2() {
    let key = [0x9Au8; 16];
    let explicit_iv = [0x33u8; 16];
    let media_seq = 7u64;
    let implicit_iv = (media_seq as u128 + 1).to_be_bytes();

    let plain0 = b"Vela AES-128 segment zero with explicit IV payload!".repeat(32);
    let plain1 = b"Vela AES-128 segment one with implicit media-sequence IV!".repeat(32);

    let mut enc0 = vec![0u8; plain0.len() + 16];
    enc0[..plain0.len()].copy_from_slice(&plain0);
    let ct0 = Aes128CbcEnc::new(&key.into(), &explicit_iv.into())
        .encrypt_padded_mut::<Pkcs7>(&mut enc0, plain0.len())
        .unwrap()
        .to_vec();

    let mut enc1 = vec![0u8; plain1.len() + 16];
    enc1[..plain1.len()].copy_from_slice(&plain1);
    let ct1 = Aes128CbcEnc::new(&key.into(), &implicit_iv.into())
        .encrypt_padded_mut::<Pkcs7>(&mut enc1, plain1.len())
        .unwrap()
        .to_vec();

    let m3u8 = format!(
        "#EXTM3U\n\
         #EXT-X-TARGETDURATION:4\n\
         #EXT-X-MEDIA-SEQUENCE:{media_seq}\n\
         #EXT-X-KEY:METHOD=AES-128,URI=\"/enc/key.bin\",IV=0x33333333333333333333333333333333\n\
         #EXTINF:4.0,\n\
         /enc/seg0.ts\n\
         #EXT-X-KEY:METHOD=AES-128,URI=\"/enc/key.bin\"\n\
         #EXTINF:4.0,\n\
         /enc/seg1.ts\n\
         #EXT-X-ENDLIST\n"
    );

    let mut extra_routes = HashMap::new();
    extra_routes.insert("/enc/key.bin".to_string(), key.to_vec());
    extra_routes.insert("/enc/seg0.ts".to_string(), ct0);
    extra_routes.insert("/enc/seg1.ts".to_string(), ct1);

    let cdn = start_mock_cdn(MockCdnConfig {
        hard_rps_limit: 50,
        reset_every_n_segment_requests: None,
        video_segment_sizes: Vec::new(),
        audio_segment_sizes: Vec::new(),
        extra_routes,
    })
    .await
    .unwrap();

    let base_url = SafeHttpUrl::parse(&format!("{}/enc/media.m3u8", cdn.base_url())).unwrap();
    let ValidatedManifest::Media(media) = parse_hls_manifest(&base_url, m3u8.as_bytes()).unwrap()
    else {
        panic!("expected media playlist");
    };

    let temp = TempDirGuard::new("aes128").unwrap();
    let engine = HlsEngine::new(
        HttpClientConfig {
            extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
            ..HttpClientConfig::default()
        },
        RegulatorConfig::default(),
    )
    .unwrap();

    let (progress_tx, _progress_rx) = watch::channel(DownloadProgress::default());
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let report = engine
        .download_streams(
            vec![StreamSpec::simple(
                StreamKind::Video,
                media,
                temp.path().to_path_buf(),
                base_url,
            )],
            &progress_tx,
            cancel_rx,
        )
        .await
        .unwrap();

    assert_eq!(report.video_files.len(), 2);
    assert_eq!(std::fs::read(&report.video_files[0]).unwrap(), plain0);
    assert_eq!(std::fs::read(&report.video_files[1]).unwrap(), plain1);
}
