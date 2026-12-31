#![allow(clippy::expect_used)]

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use flate2::write::GzEncoder;
use flate2::Compression;
use reqwest::header::{HeaderMap, HeaderValue, RETRY_AFTER};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::watch;
use vela_core::manifest::{KeyMethod, SegmentKey};
use vela_core::media_select::scoped_headers_from_pairs;
use vela_core::subtitle::SubtitleSourcePlan;
use vela_core::url::SafeHttpUrl;
use vela_engine::error::EngineError;
use vela_engine::hls_downloader::{DownloadProgress, HlsEngine};
use vela_engine::http_client::{
    build_http_client, get_with_scoped_redirects, parse_retry_after, HttpClientConfig,
};
use vela_engine::rate_control::{RegulatorConfig, StopSignal};
use vela_engine::segment_worker::{fetch_single_segment, KeyCache, SegmentOutcome, SegmentRequest};
use vela_engine::subtitle_fetch::fetch_subtitles;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_http_res_{label}_{nanos}"));
        std::fs::create_dir_all(&dir).expect("temp dir");
        Self(dir)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn parse_req_headers(raw: &str) -> Vec<(String, String)> {
    raw.split("\r\n")
        .skip(1)
        .take_while(|l| !l.is_empty())
        .filter_map(|line| {
            let (k, v) = line.split_once(':')?;
            Some((k.trim().to_ascii_lowercase(), v.trim().to_string()))
        })
        .collect()
}

async fn read_http_request(sock: &mut tokio::net::TcpStream) -> String {
    let mut buf = [0u8; 4096];
    let n = sock.read(&mut buf).await.unwrap_or(0);
    String::from_utf8_lossy(&buf[..n]).into_owned()
}

#[tokio::test]
async fn sends_default_user_agent_and_overrides_without_duplicating_custom_ua() {
    let seen = Arc::new(Mutex::new(Vec::<Vec<(String, String)>>::new()));
    let seen_srv = Arc::clone(&seen);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");

    tokio::spawn(async move {
        for _ in 0..2 {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let req = read_http_request(&mut sock).await;
            seen_srv.lock().expect("lock").push(parse_req_headers(&req));
            let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    let url = SafeHttpUrl::parse(&format!("http://{addr}/test")).expect("url");
    let client = build_http_client(&HttpClientConfig::default()).expect("client");

    let r1 = get_with_scoped_redirects(&client, &url, None, None)
        .await
        .expect("default ua request");
    assert!(r1.status().is_success());

    let custom = scoped_headers_from_pairs(
        &url,
        &[("User-Agent".to_string(), "VelaCustom/2.0".to_string())],
    );
    let r2 = get_with_scoped_redirects(&client, &url, Some(&custom), None)
        .await
        .expect("custom ua request");
    assert!(r2.status().is_success());

    let recorded = seen.lock().expect("lock");
    assert_eq!(recorded.len(), 2);
    let ua1: Vec<&str> = recorded[0]
        .iter()
        .filter(|(k, _)| k == "user-agent")
        .map(|(_, v)| v.as_str())
        .collect();
    assert_eq!(ua1.len(), 1);
    assert!(!ua1[0].is_empty(), "default User-Agent must be non-empty");

    let ua2: Vec<&str> = recorded[1]
        .iter()
        .filter(|(k, _)| k == "user-agent")
        .map(|(_, v)| v.as_str())
        .collect();
    assert_eq!(ua2, vec!["VelaCustom/2.0"]);
}

#[test]
fn parse_retry_after_handles_integer_seconds_and_http_date() {
    let mut h_int = HeaderMap::new();
    h_int.insert(RETRY_AFTER, HeaderValue::from_static("7"));
    assert_eq!(parse_retry_after(&h_int, 30), Some(Duration::from_secs(7)));
    assert_eq!(parse_retry_after(&h_int, 5), Some(Duration::from_secs(5)));

    let future = SystemTime::now() + Duration::from_secs(12);
    let date_str = httpdate::fmt_http_date(future);
    let mut h_date = HeaderMap::new();
    h_date.insert(
        RETRY_AFTER,
        HeaderValue::from_str(&date_str).expect("valid http date header"),
    );
    let parsed = parse_retry_after(&h_date, 30).expect("must parse HTTP-date Retry-After");
    assert!(
        parsed >= Duration::from_secs(8) && parsed <= Duration::from_secs(13),
        "unexpected parsed Retry-After duration: {parsed:?}"
    );
}

#[tokio::test]
async fn decompresses_gzip_encoded_hls_manifest() {
    let m3u8 = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4.0,\nseg0.ts\n#EXT-X-ENDLIST\n";
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(m3u8.as_bytes()).expect("gzip write");
    let gz_bytes = enc.finish().expect("gzip finish");

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let _ = read_http_request(&mut sock).await;
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                gz_bytes.len()
            );
            let _ = sock.write_all(hdr.as_bytes()).await;
            let _ = sock.write_all(&gz_bytes).await;
        }
    });

    let url = SafeHttpUrl::parse(&format!("http://{addr}/master.m3u8")).expect("url");
    let engine = HlsEngine::new(HttpClientConfig::default(), RegulatorConfig::default())
        .expect("hls engine");
    let info = engine
        .inspect_hls_url(&url)
        .await
        .expect("gzip manifest must parse");
    assert!(!info.is_master);
    assert_eq!(info.segment_count_hint, Some(1));
}

#[tokio::test]
async fn key_cache_deduplicates_concurrent_fetches_single_flight() {
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = Arc::clone(&hits);
    let key_bytes = [0x42u8; 16];

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let h = Arc::clone(&hits_srv);
            tokio::spawn(async move {
                let _ = read_http_request(&mut sock).await;
                h.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(60)).await;
                let hdr = "HTTP/1.1 200 OK\r\nContent-Length: 16\r\nConnection: close\r\n\r\n";
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock.write_all(&key_bytes).await;
            });
        }
    });

    let url = SafeHttpUrl::parse(&format!("http://{addr}/key.bin")).expect("url");
    let client = build_http_client(&HttpClientConfig::default()).expect("client");
    let cache = KeyCache::default();

    let mut handles = Vec::new();
    for _ in 0..6 {
        let c = client.clone();
        let kc = cache.clone();
        let u = url.clone();
        handles.push(tokio::spawn(
            async move { kc.get_or_fetch(&c, &u, None).await },
        ));
    }

    for h in handles {
        let got = h.await.expect("join").expect("key");
        assert_eq!(got, key_bytes);
    }
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "concurrent KeyCache misses must coalesce to 1 fetch"
    );
}

#[tokio::test]
async fn aes_key_403_returns_fatal_and_429_returns_rate_limited() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let req = read_http_request(&mut sock).await;
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let resp = match path {
                    "/seg.ts" => {
                        let body = [0x11u8; 32];
                        let mut v = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .into_bytes();
                        v.extend_from_slice(&body);
                        v
                    }
                    "/key_403" => b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    "/key_429" => b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 3\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                    _ => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                };
                let _ = sock.write_all(&resp).await;
            });
        }
    });

    let temp = TempDirGuard::new("key_errors");
    let client = build_http_client(&HttpClientConfig::default()).expect("client");
    let seg_url = SafeHttpUrl::parse(&format!("http://{addr}/seg.ts")).expect("seg");
    let (_tx, stop_rx) = watch::channel(StopSignal::Running);

    let key_403 = SegmentKey {
        method: KeyMethod::Aes128,
        uri: SafeHttpUrl::parse(&format!("http://{addr}/key_403")).expect("k403"),
        iv: [0u8; 16],
    };
    let out_403 = fetch_single_segment(SegmentRequest {
        client: &client,
        url: &seg_url,
        byte_range: None,
        key: Some(&key_403),
        key_cache: &KeyCache::default(),
        scoped_headers: None,
        bandwidth_limiter: None,
        stop_rx: &stop_rx,
        output_path: &temp.0.join("s1.ts"),
        max_retry_after_secs: 30,
        allow_private_network: true,
    })
    .await;
    assert!(
        matches!(
            out_403,
            SegmentOutcome::FatalError(EngineError::HttpStatus { status: 403, .. })
        ),
        "AES key 403 must be FatalError(HttpStatus 403), got {out_403:?}"
    );

    let key_429 = SegmentKey {
        method: KeyMethod::Aes128,
        uri: SafeHttpUrl::parse(&format!("http://{addr}/key_429")).expect("k429"),
        iv: [0u8; 16],
    };
    let out_429 = fetch_single_segment(SegmentRequest {
        client: &client,
        url: &seg_url,
        byte_range: None,
        key: Some(&key_429),
        key_cache: &KeyCache::default(),
        scoped_headers: None,
        bandwidth_limiter: None,
        stop_rx: &stop_rx,
        output_path: &temp.0.join("s2.ts"),
        max_retry_after_secs: 30,
        allow_private_network: true,
    })
    .await;
    assert!(
        matches!(
            out_429,
            SegmentOutcome::RateLimited {
                status: 429,
                retry_after: Some(d)
            } if d == Duration::from_secs(3)
        ),
        "AES key 429 must be RateLimited(429, 3s), got {out_429:?}"
    );
}

#[tokio::test]
async fn subtitle_hls_does_not_leak_cookie_or_auth_to_third_party_segment_origin() {
    let seen_a = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let seen_b = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let seen_a_srv = Arc::clone(&seen_a);
    let seen_b_srv = Arc::clone(&seen_b);

    let listener_a = TcpListener::bind("127.0.0.1:0").await.expect("bind A");
    let addr_a = listener_a.local_addr().expect("addr A");
    let listener_b = TcpListener::bind("127.0.0.1:0").await.expect("bind B");
    let addr_b = listener_b.local_addr().expect("addr B");

    tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener_a.accept().await {
            let req = read_http_request(&mut sock).await;
            *seen_a_srv.lock().expect("lock") = parse_req_headers(&req);
            let body = format!(
                "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4.0,\nhttp://{addr_b}/sub.vtt\n#EXT-X-ENDLIST\n"
            );
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = sock.write_all(hdr.as_bytes()).await;
            let _ = sock.write_all(body.as_bytes()).await;
        }
    });

    tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener_b.accept().await {
            let req = read_http_request(&mut sock).await;
            *seen_b_srv.lock().expect("lock") = parse_req_headers(&req);
            let body = "WEBVTT\n\n00:00:00.000 --> 00:00:02.000\nMerhaba\n";
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = sock.write_all(hdr.as_bytes()).await;
            let _ = sock.write_all(body.as_bytes()).await;
        }
    });

    let temp = TempDirGuard::new("sub_leak");
    let client = build_http_client(&HttpClientConfig::default()).expect("client");
    let (_tx, stop_rx) = watch::channel(StopSignal::Running);
    let sub = SubtitleSourcePlan::HlsPlaylist {
        playlist_url: SafeHttpUrl::parse(&format!("http://{addr_a}/sub.m3u8")).expect("sub url"),
        headers: vec![
            ("Cookie".to_string(), "sid=TOP_SECRET".to_string()),
            ("Authorization".to_string(), "Bearer SECRET".to_string()),
        ],
        language: "tr".to_string(),
        iso639_2: "tur".to_string(),
        label: "Türkçe".to_string(),
    };

    let fetched = fetch_subtitles(&client, &[sub], &temp.0, &stop_rx)
        .await
        .expect("fetch subtitles");
    assert_eq!(fetched.len(), 1);

    let hdrs_a = seen_a.lock().expect("lock");
    assert!(hdrs_a
        .iter()
        .any(|(k, v)| k == "cookie" && v == "sid=TOP_SECRET"));
    assert!(hdrs_a
        .iter()
        .any(|(k, v)| k == "authorization" && v == "Bearer SECRET"));

    let hdrs_b = seen_b.lock().expect("lock");
    assert!(
        !hdrs_b
            .iter()
            .any(|(k, _)| k == "cookie" || k == "authorization"),
        "Cookie/Authorization leaked to third-party subtitle segment origin: {hdrs_b:?}"
    );
}

#[tokio::test]
async fn hls_separate_master_fallback_preserves_video_headers_override() {
    let variant_cookies = Arc::new(Mutex::new(Vec::<String>::new()));
    let vc_srv = Arc::clone(&variant_cookies);

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let vc = Arc::clone(&vc_srv);
            tokio::spawn(async move {
                let req = read_http_request(&mut sock).await;
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let hdrs = parse_req_headers(&req);
                let cookie = hdrs
                    .iter()
                    .find(|(k, _)| k == "cookie")
                    .map(|(_, v)| v.clone());
                let (status, body) = match path {
                    "/master.m3u8" => (
                        200,
                        "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1000000,RESOLUTION=640x360\n/var.m3u8\n"
                            .as_bytes()
                            .to_vec(),
                    ),
                    "/var.m3u8" => {
                        if let Some(c) = cookie {
                            vc.lock().expect("lock").push(c);
                            (
                                200,
                                "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2.0,\n/s0.ts\n#EXT-X-ENDLIST\n"
                                    .as_bytes()
                                    .to_vec(),
                            )
                        } else {
                            (403, b"missing cookie".to_vec())
                        }
                    }
                    "/s0.ts" => {
                        if cookie.is_some() {
                            let mut ts = vec![0xAAu8; 3 * 188];
                            for pkt in ts.as_chunks_mut::<188>().0 {
                                pkt[..4].copy_from_slice(&[0x47, 0x41, 0x00, 0x10]);
                            }
                            (200, ts)
                        } else {
                            (403, b"missing cookie".to_vec())
                        }
                    }
                    _ => (404, b"not found".to_vec()),
                };
                let hdr = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            });
        }
    });

    let temp = TempDirGuard::new("hls_sep_master");
    let master_url = SafeHttpUrl::parse(&format!("http://{addr}/master.m3u8")).expect("url");
    let v_scoped = scoped_headers_from_pairs(
        &master_url,
        &[("Cookie".to_string(), "auth=MASTER_OK".to_string())],
    );
    let engine = HlsEngine::new(HttpClientConfig::default(), RegulatorConfig::default())
        .expect("hls engine");
    let (p_tx, _p_rx) = watch::channel(DownloadProgress::default());
    let (_s_tx, s_rx) = watch::channel(StopSignal::Running);

    engine
        .download_hls_urls_controlled(
            &master_url,
            None,
            Some(v_scoped),
            None,
            vec![("Cookie".to_string(), "auth=MASTER_OK".to_string())],
            Vec::new(),
            &temp.0,
            &p_tx,
            s_rx,
            None,
            None,
        )
        .await
        .expect("video_headers_override must be forwarded to master variant fetch");

    assert_eq!(
        *variant_cookies.lock().expect("lock"),
        vec!["auth=MASTER_OK"]
    );
}
