mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use tokio::sync::watch;
use vela_core::types::FormatProfile;
use vela_core::url::SafeHttpUrl;
use vela_engine::dash_downloader::DashEngine;
use vela_engine::hls_downloader::{DownloadProgress, HlsEngine};
use vela_engine::http_client::HttpClientConfig;
use vela_engine::rate_control::{RegulatorConfig, StopSignal};

use common::range_cdn::{start_range_cdn, RangeCdnConfig, RouteAction};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_redirect_{label}_{nanos}"));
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

fn manifest(data: &str) -> RouteAction {
    RouteAction::Bytes {
        data: data.as_bytes().to_vec(),
        support_range: false,
        delay_ms: 0,
    }
}

#[tokio::test]
async fn hls_resolves_relative_uris_against_final_master_and_variant_urls() {
    let payload = b"redirected-hls-segment".to_vec();
    let mut routes = HashMap::new();
    routes.insert(
        "/entry/master.m3u8".to_string(),
        RouteAction::Redirect("/cdn/abc/hls/master.m3u8".to_string()),
    );
    routes.insert(
        "/cdn/abc/hls/master.m3u8".to_string(),
        manifest("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1000\nvariant.m3u8\n"),
    );
    routes.insert(
        "/cdn/abc/hls/variant.m3u8".to_string(),
        RouteAction::Redirect("/cdn/abc/hls/v2/variant.m3u8".to_string()),
    );
    routes.insert(
        "/cdn/abc/hls/v2/variant.m3u8".to_string(),
        manifest("#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2.0,\nseg0.ts\n#EXT-X-ENDLIST\n"),
    );
    routes.insert(
        "/cdn/abc/hls/v2/seg0.ts".to_string(),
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
    let temp = TempDirGuard::new("hls").expect("temp");
    let cfg = HttpClientConfig {
        extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
        ..HttpClientConfig::default()
    };
    let engine = HlsEngine::new(cfg, RegulatorConfig::default()).expect("engine");
    let url = SafeHttpUrl::parse(&format!("{}/entry/master.m3u8", cdn.base_url())).expect("url");
    let (progress_tx, _progress_rx) = watch::channel(DownloadProgress::default());
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    let report = engine
        .download_hls_urls(
            &url,
            None,
            &temp.path().join("out"),
            &progress_tx,
            cancel_rx,
        )
        .await
        .expect("hls download through redirects");

    assert_eq!(report.video_files.len(), 1);
    assert_eq!(
        std::fs::read(&report.video_files[0]).expect("read"),
        payload
    );
}

#[tokio::test]
async fn dash_resolves_relative_segment_uri_against_final_mpd_url() {
    let payload = b"redirected-dash-segment".to_vec();
    let mpd = r#"<?xml version="1.0"?><MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT2S"><Period><AdaptationSet mimeType="video/mp4" contentType="video"><Representation id="v" bandwidth="1000" codecs="avc1"><SegmentList duration="2"><SegmentURL media="seg-1.m4s"/></SegmentList></Representation></AdaptationSet></Period></MPD>"#;
    let mut routes = HashMap::new();
    routes.insert(
        "/entry/stream.mpd".to_string(),
        RouteAction::Redirect("/cdn/dash/stream.mpd".to_string()),
    );
    routes.insert("/cdn/dash/stream.mpd".to_string(), manifest(mpd));
    routes.insert(
        "/cdn/dash/seg-1.m4s".to_string(),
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
    let temp = TempDirGuard::new("dash").expect("temp");
    let cfg = HttpClientConfig {
        extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
        ..HttpClientConfig::default()
    };
    let engine = DashEngine::new(cfg, RegulatorConfig::default()).expect("engine");
    let url = SafeHttpUrl::parse(&format!("{}/entry/stream.mpd", cdn.base_url())).expect("url");
    let (progress_tx, _progress_rx) = watch::channel(DownloadProgress::default());
    let (_stop_tx, stop_rx) = watch::channel(StopSignal::Running);

    let (report, _) = engine
        .download_dash_url(
            &url,
            FormatProfile::Mp4Universal,
            &temp.path().join("out"),
            &progress_tx,
            stop_rx,
            None,
            None,
            None,
        )
        .await
        .expect("dash download through redirect");

    assert_eq!(report.video_files.len(), 1);
    assert_eq!(
        std::fs::read(&report.video_files[0]).expect("read"),
        payload
    );
}
