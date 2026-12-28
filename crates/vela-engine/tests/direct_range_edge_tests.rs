use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::watch;
use vela_core::manifest::ByteRange;
use vela_core::url::SafeHttpUrl;
use vela_core::StreamKind;
use vela_engine::direct_range::DirectRangeConfig;
use vela_engine::direct_stream::{
    download_direct_streams_with_options, DirectStreamOptions, DirectStreamSpec,
};
use vela_engine::hls_downloader::DownloadProgress;
use vela_engine::http_client::{build_http_client, HttpClientConfig};
use vela_engine::rate_control::{RegulatorConfig, StopSignal};
use vela_engine::regulator::HostRegulator;
use vela_engine::segment_worker::{fetch_single_segment, KeyCache, SegmentOutcome, SegmentRequest};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_range_edge_{label}_{nanos}"));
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
async fn byte_range_segment_rejects_200_ok_instead_of_writing_full_body() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let body = vec![0xABu8; 512 * 1024];
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = sock.write_all(hdr.as_bytes()).await;
            let _ = sock.write_all(&body).await;
        }
    });

    let temp = TempDirGuard::new("seg_range_200").expect("temp");
    let out_path = temp.path().join("seg.ts");
    let client = build_http_client(&HttpClientConfig::default()).expect("client");
    let url = SafeHttpUrl::parse(&format!("http://127.0.0.1:{}/seg.ts", addr.port())).unwrap();
    let (_tx, stop_rx) = watch::channel(StopSignal::Running);

    let outcome = fetch_single_segment(SegmentRequest {
        client: &client,
        url: &url,
        byte_range: Some(ByteRange {
            offset: 0,
            length: 4096,
        }),
        key: None,
        key_cache: &KeyCache::default(),
        scoped_headers: None,
        bandwidth_limiter: None,
        stop_rx: &stop_rx,
        output_path: &out_path,
        max_retry_after_secs: 30,
        allow_private_network: true,
    })
    .await;

    assert!(
        matches!(outcome, SegmentOutcome::FatalError(_)),
        "expected FatalError for 200 OK on byte-range segment, got {outcome:?}"
    );
    assert!(!out_path.exists());
}

#[tokio::test]
async fn unknown_total_content_range_falls_back_to_full_unranged_download() {
    let payload: Vec<u8> = (0..100_000).map(|i| (i % 251) as u8).collect();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let payload_clone = payload.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let body = payload_clone.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.to_ascii_lowercase().contains("range:") {
                    let part = &body[..16_384];
                    let hdr = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-16383/*\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        part.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(part).await;
                } else {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                }
            });
        }
    });

    let temp = TempDirGuard::new("cr_star").expect("temp");
    let out = temp.path().join("full.mp4");
    let (prog_tx, _prog_rx) = watch::channel(DownloadProgress::default());
    let (_stop_tx, stop_rx) = watch::channel(StopSignal::Running);

    let report = download_direct_streams_with_options(
        &HttpClientConfig::default(),
        vec![DirectStreamSpec {
            kind: StreamKind::Video,
            url: SafeHttpUrl::parse(&format!("http://127.0.0.1:{}/full.mp4", addr.port())).unwrap(),
            scoped_headers: None,
            output_path: out.clone(),
            expected_bytes: None,
        }],
        DirectStreamOptions {
            regulator: Arc::new(HostRegulator::new(RegulatorConfig::default())),
            bandwidth_limiter: None,
            range_config: DirectRangeConfig {
                video_chunk_bytes: 16_384,
                audio_chunk_bytes: 16_384,
                min_range_bytes: 8_192,
            },
            stop_rx,
            store: None,
            job_id: None,
            work_dir: Some(temp.path().join("work")),
        },
        &prog_tx,
    )
    .await
    .expect("fallback download");

    assert_eq!(report.total_bytes, payload.len() as u64);
    assert_eq!(std::fs::read(&out).expect("read"), payload);
}
