#![allow(clippy::expect_used)]

use std::path::PathBuf;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::watch;
use vela_core::segment_probe::TS_PACKET_LEN;
use vela_core::url::SafeHttpUrl;
use vela_engine::http_client::{build_http_client, HttpClientConfig};
use vela_engine::rate_control::StopSignal;
use vela_engine::segment_worker::{fetch_single_segment, KeyCache, SegmentOutcome, SegmentRequest};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_seg_integrity_{label}_{nanos}"));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn spawn_single_response(content_type: &'static str, body: Vec<u8>) -> SafeHttpUrl {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local addr");
    tokio::spawn(async move {
        if let Ok((mut socket, _)) = listener.accept().await {
            let mut req_buf = [0u8; 2048];
            let _ = socket.read(&mut req_buf).await;
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = socket.write_all(header.as_bytes()).await;
            let _ = socket.write_all(&body).await;
            let _ = socket.flush().await;
        }
    });
    SafeHttpUrl::parse(&format!("http://{addr}/seg.ts")).expect("safe url")
}

fn build_ts_packets(count: usize) -> Vec<u8> {
    let mut out = vec![0x55u8; count * TS_PACKET_LEN];
    for i in 0..count {
        out[i * TS_PACKET_LEN] = 0x47;
    }
    out
}

#[tokio::test]
async fn rejects_http_200_html_content_type_and_does_not_write_file() {
    let url = spawn_single_response(
        "text/html; charset=utf-8",
        b"<html><body>Expired</body></html>".to_vec(),
    )
    .await;
    let temp = TempDirGuard::new("html_ct");
    let out = temp.0.join("seg_000000.ts");
    let client = build_http_client(&HttpClientConfig::default()).expect("client");
    let key_cache = KeyCache::default();
    let (_tx, stop_rx) = watch::channel(StopSignal::Running);

    let outcome = fetch_single_segment(SegmentRequest {
        client: &client,
        url: &url,
        byte_range: None,
        key: None,
        key_cache: &key_cache,
        scoped_headers: None,
        bandwidth_limiter: None,
        stop_rx: &stop_rx,
        output_path: &out,
        max_retry_after_secs: 5,
        allow_private_network: true,
    })
    .await;

    assert!(
        matches!(outcome, SegmentOutcome::TransientError { .. }),
        "expected TransientError, got {outcome:?}"
    );
    assert!(!out.exists(), "HTML error response must not be written");
}

#[tokio::test]
async fn rejects_http_200_html_body_disguised_as_video_mp2t() {
    let url = spawn_single_response(
        "video/mp2t",
        b"<!DOCTYPE html><html><head><title>403</title></head></html>".to_vec(),
    )
    .await;
    let temp = TempDirGuard::new("html_body");
    let out = temp.0.join("seg_000000.ts");
    let client = build_http_client(&HttpClientConfig::default()).expect("client");
    let key_cache = KeyCache::default();
    let (_tx, stop_rx) = watch::channel(StopSignal::Running);

    let outcome = fetch_single_segment(SegmentRequest {
        client: &client,
        url: &url,
        byte_range: None,
        key: None,
        key_cache: &key_cache,
        scoped_headers: None,
        bandwidth_limiter: None,
        stop_rx: &stop_rx,
        output_path: &out,
        max_retry_after_secs: 5,
        allow_private_network: true,
    })
    .await;

    assert!(
        matches!(outcome, SegmentOutcome::TransientError { .. }),
        "expected TransientError, got {outcome:?}"
    );
    assert!(!out.exists(), "HTML body must not be written");
}

#[tokio::test]
async fn rejects_http_200_zero_byte_segment_response() {
    let url = spawn_single_response("video/mp2t", Vec::new()).await;
    let temp = TempDirGuard::new("zero_byte");
    let out = temp.0.join("seg_000000.ts");
    let client = build_http_client(&HttpClientConfig::default()).expect("client");
    let key_cache = KeyCache::default();
    let (_tx, stop_rx) = watch::channel(StopSignal::Running);

    let outcome = fetch_single_segment(SegmentRequest {
        client: &client,
        url: &url,
        byte_range: None,
        key: None,
        key_cache: &key_cache,
        scoped_headers: None,
        bandwidth_limiter: None,
        stop_rx: &stop_rx,
        output_path: &out,
        max_retry_after_secs: 5,
        allow_private_network: true,
    })
    .await;

    assert!(
        matches!(outcome, SegmentOutcome::TransientError { .. }),
        "expected TransientError, got {outcome:?}"
    );
    assert!(!out.exists(), "0-byte segment must not be written");
}

#[tokio::test]
async fn strips_prepended_png_header_from_mpegts_segment() {
    let ts = build_ts_packets(3);
    let mut disguised = b"\x89PNG\r\n\x1A\n".to_vec();
    disguised.extend_from_slice(&[0x00; 32]);
    disguised.extend_from_slice(&ts);

    let url = spawn_single_response("image/png", disguised).await;
    let temp = TempDirGuard::new("png_ts");
    let out = temp.0.join("seg_000000.ts");
    let client = build_http_client(&HttpClientConfig::default()).expect("client");
    let key_cache = KeyCache::default();
    let (_tx, stop_rx) = watch::channel(StopSignal::Running);

    let outcome = fetch_single_segment(SegmentRequest {
        client: &client,
        url: &url,
        byte_range: None,
        key: None,
        key_cache: &key_cache,
        scoped_headers: None,
        bandwidth_limiter: None,
        stop_rx: &stop_rx,
        output_path: &out,
        max_retry_after_secs: 5,
        allow_private_network: true,
    })
    .await;

    match outcome {
        SegmentOutcome::Completed { bytes, .. } => {
            assert_eq!(bytes, 564);
        }
        other => panic!("expected Completed, got {other:?}"),
    }
    let saved = std::fs::read(&out).expect("read saved segment");
    assert_eq!(saved.len(), 564);
    assert_eq!(saved.first(), Some(&0x47));
    assert_eq!(saved, ts);
}
