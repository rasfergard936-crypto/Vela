mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::{mpsc, watch};
use vela_core::error::ErrorCode;
use vela_core::media_select::{scoped_headers_from_pairs, ResolvedMedia, SelectedStreamPlan};
use vela_core::path::SanitizedFilename;
use vela_core::state::JobState;
use vela_core::types::{EngineKind, FormatProfile, OutputContainer, TransferOptions};
use vela_core::url::SafeHttpUrl;
use vela_core::StreamKind;
use vela_engine::dash_downloader::DashEngine;
use vela_engine::direct_range::DirectRangeConfig;
use vela_engine::direct_stream::{
    download_direct_streams_with_options, DirectStreamOptions, DirectStreamSpec,
};
use vela_engine::hls_downloader::{DownloadProgress, HlsEngine};
use vela_engine::http_client::HttpClientConfig;
use vela_engine::pipeline::{execute_job_pipeline, JobProgressEvent, PipelineContext};
use vela_engine::rate_control::{RegulatorConfig, StopSignal};
use vela_engine::regulator::HostRegulator;
use vela_store::models::NewJobRecord;
use vela_store::Store;
use vela_tools::paths::ToolPaths;
use vela_tools::win_job::ProcessJob;

use common::range_cdn::{start_range_cdn, RangeCdnConfig, RouteAction};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_sec_{label}_{nanos}"));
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
async fn drops_authorization_and_cookie_across_302_cross_origin_in_direct_hls_and_dash() {
    let payload: Vec<u8> = (0..120_000).map(|i| (i % 251) as u8).collect();
    let seg_bytes = b"SEGDATA_BYTES".to_vec();

    let mut b_routes = HashMap::new();
    b_routes.insert(
        "/cdn/video.mp4".to_string(),
        RouteAction::Bytes {
            data: payload.clone(),
            support_range: true,
            delay_ms: 0,
        },
    );
    b_routes.insert(
        "/cdn/hls_seg.ts".to_string(),
        RouteAction::Bytes {
            data: seg_bytes.clone(),
            support_range: false,
            delay_ms: 0,
        },
    );
    b_routes.insert(
        "/cdn/dash_seg.m4s".to_string(),
        RouteAction::Bytes {
            data: seg_bytes,
            support_range: false,
            delay_ms: 0,
        },
    );
    let origin_b = start_range_cdn(RangeCdnConfig {
        routes: b_routes,
        rate_limit_every_n: None,
    })
    .await
    .expect("origin b");

    let mut a_routes = HashMap::new();
    a_routes.insert(
        "/direct".to_string(),
        RouteAction::Redirect(format!("{}/cdn/video.mp4", origin_b.base_url())),
    );
    a_routes.insert(
        "/hls/list.m3u8".to_string(),
        RouteAction::Bytes {
            data: b"#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2.0,\n/hls/seg_redir.ts\n#EXT-X-ENDLIST\n".to_vec(),
            support_range: false,
            delay_ms: 0,
        },
    );
    a_routes.insert(
        "/hls/seg_redir.ts".to_string(),
        RouteAction::Redirect(format!("{}/cdn/hls_seg.ts", origin_b.base_url())),
    );
    let mpd = format!(
        r#"<?xml version="1.0"?><MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT2S"><Period><AdaptationSet mimeType="video/mp4" contentType="video"><Representation id="v" bandwidth="1000" codecs="avc1"><SegmentList duration="2"><SegmentURL media="{}/dash/seg_redir.m4s"/></SegmentList></Representation></AdaptationSet></Period></MPD>"#,
        ""
    );
    a_routes.insert(
        "/dash/stream.mpd".to_string(),
        RouteAction::Bytes {
            data: mpd.into_bytes(),
            support_range: false,
            delay_ms: 0,
        },
    );
    a_routes.insert(
        "/dash/seg_redir.m4s".to_string(),
        RouteAction::Redirect(format!("{}/cdn/dash_seg.m4s", origin_b.base_url())),
    );
    let origin_a = start_range_cdn(RangeCdnConfig {
        routes: a_routes,
        rate_limit_every_n: None,
    })
    .await
    .expect("origin a");

    let origin_a_url = SafeHttpUrl::parse(&format!("{}/direct", origin_a.base_url())).unwrap();
    let scoped = scoped_headers_from_pairs(
        &origin_a_url,
        &[
            ("Authorization".to_string(), "Bearer top-secret".to_string()),
            ("Cookie".to_string(), "session=xyz".to_string()),
            ("User-Agent".to_string(), "VelaTest/2.0".to_string()),
        ],
    );
    let http_cfg = HttpClientConfig {
        extra_root_certs_der: vec![origin_a.ca_cert_der.clone(), origin_b.ca_cert_der.clone()],
        scoped_headers: Some(scoped.clone()),
        ..HttpClientConfig::default()
    };

    let temp = TempDirGuard::new("redir").expect("temp");
    let (prog_tx, _prog_rx) = watch::channel(DownloadProgress::default());
    let (_stop_tx, stop_rx) = watch::channel(StopSignal::Running);

    // 1. Direct Range across cross-origin 302
    download_direct_streams_with_options(
        &http_cfg,
        vec![DirectStreamSpec {
            kind: StreamKind::Video,
            url: origin_a_url,
            scoped_headers: Some(scoped),
            output_path: temp.path().join("direct.mp4"),
            expected_bytes: Some(payload.len() as u64),
        }],
        DirectStreamOptions {
            regulator: Arc::new(HostRegulator::new(RegulatorConfig::default())),
            bandwidth_limiter: None,
            range_config: DirectRangeConfig {
                video_chunk_bytes: 40_000,
                audio_chunk_bytes: 20_000,
                min_range_bytes: 16_000,
            },
            stop_rx: stop_rx.clone(),
            store: None,
            job_id: None,
            work_dir: Some(temp.path().join("d_work")),
        },
        &prog_tx,
    )
    .await
    .expect("direct redirect");

    // 2. HLS across cross-origin 302
    let (_c_tx, c_rx) = watch::channel(false);
    let hls = HlsEngine::new(http_cfg.clone(), RegulatorConfig::default()).expect("hls");
    let hls_url = SafeHttpUrl::parse(&format!("{}/hls/list.m3u8", origin_a.base_url())).unwrap();
    hls.download_hls_urls(&hls_url, None, &temp.path().join("hls"), &prog_tx, c_rx)
        .await
        .expect("hls redirect");

    // 3. DASH across cross-origin 302
    let dash = DashEngine::new(http_cfg, RegulatorConfig::default()).expect("dash");
    let dash_url = SafeHttpUrl::parse(&format!("{}/dash/stream.mpd", origin_a.base_url())).unwrap();
    dash.download_dash_url(
        &dash_url,
        FormatProfile::Mp4Universal,
        &temp.path().join("dash"),
        &prog_tx,
        stop_rx,
        None,
        None,
        None,
    )
    .await
    .expect("dash redirect");

    let a_reqs = origin_a.recorded_requests().await;
    assert!(a_reqs
        .iter()
        .all(|r| r.authorization.as_deref() == Some("Bearer top-secret")));
    assert!(a_reqs
        .iter()
        .all(|r| r.cookie.as_deref() == Some("session=xyz")));

    let b_reqs = origin_b.recorded_requests().await;
    assert!(!b_reqs.is_empty());
    for req in &b_reqs {
        assert!(
            req.authorization.is_none(),
            "leaked Authorization to {}",
            req.path
        );
        assert!(req.cookie.is_none(), "leaked Cookie to {}", req.path);
        assert_eq!(req.user_agent.as_deref(), Some("VelaTest/2.0"));
    }
}

#[tokio::test]
async fn pipeline_rejects_forbidden_output_dir_before_network_io() {
    let temp = TempDirGuard::new("bad_dir").expect("temp");
    let store = Arc::new(Store::open(&temp.path().join("vela.db")).expect("db"));
    let paths = ToolPaths::default_local_appdata().expect("paths");
    let job_obj = Arc::new(ProcessJob::new().expect("job"));

    let forbidden = PathBuf::from(r"C:\Windows\System32");
    let url = SafeHttpUrl::parse("https://example.com/v.mp4").unwrap();
    store
        .insert_job(&NewJobRecord {
            id: "bad-dir-1".to_string(),
            source_url: url.as_str().to_string(),
            title: "BadDir".to_string(),
            thumbnail_url: None,
            output_dir: forbidden.to_string_lossy().into_owned(),
            format_profile: FormatProfile::Mp4Universal,
            quality_target: "best".to_string(),
            engine_kind: EngineKind::NativeDirect,
            duration_sec: None,
        })
        .expect("insert");

    let media = ResolvedMedia {
        title: "BadDir".to_string(),
        sanitized_title: SanitizedFilename::from_raw("BadDir"),
        duration_secs: None,
        thumbnail_url: None,
        summary: "Direct".to_string(),
        engine_kind: EngineKind::NativeDirect,
        container: OutputContainer::Mp4,
        format_profile: FormatProfile::Mp4Universal,
        audio_copy_ok: false,
        quality_label: "En İyi".to_string(),
        audio_meta: None,
        subtitles: Vec::new(),
        subtitle_delivery: vela_core::tracks::SubtitleDeliveryMode::Embed,
        plan: SelectedStreamPlan::DirectSeparate {
            video_url: url,
            audio_url: None,
            video_headers: Vec::new(),
            audio_headers: Vec::new(),
            expected_video_bytes: None,
            expected_audio_bytes: None,
        },
    };

    let (ev_tx, _ev_rx) = mpsc::channel::<JobProgressEvent>(16);
    let (_stop_tx, stop_rx) = watch::channel(StopSignal::Running);
    execute_job_pipeline(
        PipelineContext {
            job_id: "bad-dir-1".to_string(),
            media,
            output_dir: forbidden,
            store: Arc::clone(&store),
            tools: paths,
            process_job: job_obj,
            http_config: HttpClientConfig::default(),
            transfer_options: TransferOptions::default(),
            stop_rx,
            initial_progress_pct: 0.0,
            resume_plan: None,
            shared_regulator: None,
            shared_bandwidth_limiter: None,
        },
        ev_tx,
    )
    .await;

    let job = store.get_job("bad-dir-1").expect("get");
    assert!(matches!(
        job.state,
        JobState::Failed {
            code: ErrorCode::InvalidPath,
            ..
        }
    ));
}

#[tokio::test]
async fn production_http_config_blocks_loopback_direct_and_redirect_ssrf() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;
    use vela_engine::http_client::{build_http_client, get_with_scoped_redirects_with_policy};

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = Arc::clone(&hits);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        while let Ok((_sock, _)) = listener.accept().await {
            hits_srv.fetch_add(1, Ordering::SeqCst);
        }
    });

    let cfg = HttpClientConfig::production();
    let client = build_http_client(&cfg).expect("prod client");

    for raw in [
        format!("http://127.0.0.1:{}/secret", addr.port()),
        format!("http://localhost:{}/secret", addr.port()),
    ] {
        let u = SafeHttpUrl::parse(&raw).expect("parse");
        let err = get_with_scoped_redirects_with_policy(&client, &u, None, None, false)
            .await
            .expect_err("must block loopback");
        assert!(
            matches!(
                err,
                vela_engine::error::EngineError::Core(
                    vela_core::error::CoreError::ManifestSecurityViolation(_)
                )
            ),
            "unexpected error for {raw}: {err:?}"
        );
    }

    let hls = HlsEngine::new(cfg, RegulatorConfig::default()).expect("prod hls");
    let m_url = SafeHttpUrl::parse(&format!("http://127.0.0.1:{}/m.m3u8", addr.port())).unwrap();
    assert!(hls.inspect_hls_url(&m_url).await.is_err());
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "production SSRF guard must block before TCP connect"
    );
}
