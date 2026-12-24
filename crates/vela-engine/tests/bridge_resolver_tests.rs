mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::{mpsc, watch};
use vela_core::error::CoreError;
use vela_core::media_select::SelectedStreamPlan;
use vela_core::types::{EngineKind, FormatProfile, TransferOptions};
use vela_core::url::SafeHttpUrl;
use vela_engine::bridge_resolver::{resolve_bridge_media, BridgeResolveInput};
use vela_engine::dash_downloader::DashEngine;
use vela_engine::error::EngineError;
use vela_engine::http_client::HttpClientConfig;
use vela_engine::pipeline::{execute_job_pipeline, JobProgressEvent, PipelineContext};
use vela_engine::rate_control::{RegulatorConfig, StopSignal};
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
        let dir = std::env::temp_dir().join(format!("vela_bridge_eng_{label}_{nanos}"));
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
async fn bridge_resolver_rejects_drm_flag_and_drm_inline_manifests() {
    let tools = ToolPaths::from_bin_dir(PathBuf::from("nonexistent"));
    let pjob = ProcessJob::new().expect("job");

    let flagged = resolve_bridge_media(
        BridgeResolveInput {
            source_url: "https://cdn.example.com/v.m3u8".to_string(),
            base_url: None,
            title: Some("DRM Flagged".to_string()),
            headers: vec![],
            manifest_body: None,
            is_drm: true,
            drm_reason: Some("EME encrypted".to_string()),
            subtitles: Vec::new(),
        },
        &tools,
        &pjob,
        HttpClientConfig::default(),
        FormatProfile::Mp4Universal,
    )
    .await;
    assert!(matches!(
        flagged,
        Err(EngineError::Core(CoreError::DrmProtected(_)))
    ));

    let inline_drm = resolve_bridge_media(
        BridgeResolveInput {
            source_url: "https://cdn.example.com/thumb.jpg".to_string(),
            base_url: Some("https://cdn.example.com/hls/list.m3u8".to_string()),
            title: Some("Inline DRM".to_string()),
            headers: vec![],
            manifest_body: Some(
                "#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://fairplay\"\n#EXTINF:4.0,\ns.ts\n"
                    .to_string(),
            ),
            is_drm: false,
            drm_reason: None,
            subtitles: Vec::new(),
        },
        &tools,
        &pjob,
        HttpClientConfig::default(),
        FormatProfile::Mp4Universal,
    )
    .await;
    assert!(matches!(
        inline_drm,
        Err(EngineError::Core(CoreError::DrmProtected(_)))
    ));
}

#[tokio::test]
async fn bridge_resolver_resolves_fake_extension_master_hls_without_network_fetch() {
    let tools = ToolPaths::from_bin_dir(PathBuf::from("nonexistent"));
    let pjob = ProcessJob::new().expect("job");

    let master = "\
#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"TR\",DEFAULT=YES,URI=\"audio/tr.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=3500000,RESOLUTION=1920x1080,CODECS=\"avc1.640028\",AUDIO=\"aud\"
video/1080p.m3u8
";
    let resolved = resolve_bridge_media(
        BridgeResolveInput {
            source_url: "https://cdn.example.com/poster.jpg".to_string(),
            base_url: Some("https://cdn.example.com/v2/master.m3u8".to_string()),
            title: Some("Master Fake JPG".to_string()),
            headers: vec![
                ("Authorization".to_string(), "Bearer tok".to_string()),
                ("Host".to_string(), "spoofed.evil".to_string()),
            ],
            manifest_body: Some(master.to_string()),
            is_drm: false,
            drm_reason: None,
            subtitles: Vec::new(),
        },
        &tools,
        &pjob,
        HttpClientConfig::default(),
        FormatProfile::Mp4Universal,
    )
    .await
    .expect("resolve inline master");

    assert_eq!(resolved.engine_kind, EngineKind::NativeHls);
    assert_eq!(resolved.title, "Master Fake JPG");
    match resolved.plan {
        SelectedStreamPlan::HlsSeparate {
            video_url,
            audio_url,
            video_headers,
            ..
        } => {
            assert_eq!(
                video_url.as_str(),
                "https://cdn.example.com/v2/video/1080p.m3u8"
            );
            assert_eq!(
                audio_url.as_ref().map(SafeHttpUrl::as_str),
                Some("https://cdn.example.com/v2/audio/tr.m3u8")
            );
            assert_eq!(
                video_headers,
                vec![("Authorization".to_string(), "Bearer tok".to_string())]
            );
        }
        other => panic!("unexpected plan: {other:?}"),
    }
}

#[tokio::test]
async fn inline_hls_media_downloads_segments_and_enforces_scoped_headers() {
    let mut foreign_routes = HashMap::new();
    foreign_routes.insert(
        "/seg1.ts".to_string(),
        RouteAction::Bytes {
            data: b"FOREIGN_SEG_1".to_vec(),
            support_range: false,
            delay_ms: 0,
        },
    );
    let foreign_cdn = start_range_cdn(RangeCdnConfig {
        routes: foreign_routes,
        rate_limit_every_n: None,
    })
    .await
    .expect("foreign cdn");

    let mut primary_routes = HashMap::new();
    primary_routes.insert(
        "/hls/seg0.ts".to_string(),
        RouteAction::Bytes {
            data: b"PRIMARY_SEG_0".to_vec(),
            support_range: false,
            delay_ms: 0,
        },
    );
    primary_routes.insert(
        "/hls/seg1_redir.ts".to_string(),
        RouteAction::Redirect(format!("{}/seg1.ts", foreign_cdn.base_url())),
    );
    let primary_cdn = start_range_cdn(RangeCdnConfig {
        routes: primary_routes,
        rate_limit_every_n: None,
    })
    .await
    .expect("primary cdn");

    let tools = ToolPaths::from_bin_dir(PathBuf::from("nonexistent"));
    let pjob = ProcessJob::new().expect("job");
    let base_url = format!("{}/hls/stream.m3u8", primary_cdn.base_url());
    let inline_m3u8 = "\
#EXTM3U
#EXT-X-TARGETDURATION:4
#EXTINF:4.0,
seg0.ts
#EXTINF:4.0,
seg1_redir.ts
#EXT-X-ENDLIST
";

    let resolved = resolve_bridge_media(
        BridgeResolveInput {
            source_url: "blob:https://player.example.com/uuid-1".to_string(),
            base_url: Some(base_url),
            title: Some("Blob Inline".to_string()),
            headers: vec![
                ("Authorization".to_string(), "Bearer secret-jwt".to_string()),
                ("Cookie".to_string(), "session=xyz".to_string()),
                ("User-Agent".to_string(), "VelaBridgeTest/1.0".to_string()),
            ],
            manifest_body: Some(inline_m3u8.to_string()),
            is_drm: false,
            drm_reason: None,
            subtitles: Vec::new(),
        },
        &tools,
        &pjob,
        HttpClientConfig::default(),
        FormatProfile::Mp4Universal,
    )
    .await
    .expect("resolve inline media");

    assert!(matches!(
        resolved.plan,
        SelectedStreamPlan::InlineHlsMedia { .. }
    ));

    let tmp = TempDirGuard::new("inline_hls").expect("temp");
    let store = Arc::new(Store::open_in_memory().expect("store"));
    store
        .insert_job(&NewJobRecord {
            id: "job-inline-hls".to_string(),
            source_url: primary_cdn.base_url(),
            title: resolved.title.clone(),
            thumbnail_url: None,
            output_dir: tmp.path().to_string_lossy().into_owned(),
            format_profile: FormatProfile::Mp4Universal,
            quality_target: "best".to_string(),
            engine_kind: EngineKind::NativeHls,
            duration_sec: None,
        })
        .expect("insert job");

    let (_stop_tx, stop_rx) = watch::channel(StopSignal::Running);
    let (ev_tx, mut ev_rx) = mpsc::channel::<JobProgressEvent>(32);
    let http_cfg = HttpClientConfig {
        extra_root_certs_der: vec![
            primary_cdn.ca_cert_der.clone(),
            foreign_cdn.ca_cert_der.clone(),
        ],
        ..HttpClientConfig::default()
    };

    // Execute up to muxing (ffmpeg is nonexistent so it fails at mux, after segments finish).
    execute_job_pipeline(
        PipelineContext {
            job_id: "job-inline-hls".to_string(),
            media: resolved,
            output_dir: tmp.path().to_path_buf(),
            store,
            tools,
            process_job: Arc::new(pjob),
            http_config: http_cfg,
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

    let mut saw_muxing = false;
    while let Some(ev) = ev_rx.recv().await {
        if ev.state == "muxing" {
            saw_muxing = true;
        }
    }
    assert!(
        saw_muxing,
        "expected download stage to complete and enter muxing"
    );

    let primary_reqs = primary_cdn.recorded_requests().await;
    assert!(!primary_reqs.is_empty());
    for req in &primary_reqs {
        assert_eq!(req.authorization.as_deref(), Some("Bearer secret-jwt"));
        assert_eq!(req.cookie.as_deref(), Some("session=xyz"));
    }

    let foreign_reqs = foreign_cdn.recorded_requests().await;
    assert_eq!(foreign_reqs.len(), 1);
    assert!(foreign_reqs[0].authorization.is_none());
    assert!(foreign_reqs[0].cookie.is_none());
    assert_eq!(
        foreign_reqs[0].user_agent.as_deref(),
        Some("VelaBridgeTest/1.0")
    );
}

#[tokio::test]
async fn inline_dash_manifest_downloads_via_dash_engine_without_fetching_mpd() {
    let mut routes = HashMap::new();
    routes.insert(
        "/dash/v0.mp4".to_string(),
        RouteAction::Bytes {
            data: b"DASH_VIDEO_SEG".to_vec(),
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

    let tools = ToolPaths::from_bin_dir(PathBuf::from("nonexistent"));
    let pjob = ProcessJob::new().expect("job");
    let base_url = format!("{}/dash/manifest.mpd", cdn.base_url());
    let xml = r#"<MPD type="static" mediaPresentationDuration="PT2S">
  <Period>
    <AdaptationSet contentType="video" mimeType="video/mp4" codecs="avc1.64001f" width="1280" height="720">
      <Representation id="v" bandwidth="2000000">
        <BaseURL>v0.mp4</BaseURL>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;

    let resolved = resolve_bridge_media(
        BridgeResolveInput {
            source_url: format!("{}/fake.txt", cdn.base_url()),
            base_url: Some(base_url.clone()),
            title: Some("Inline DASH".to_string()),
            headers: vec![("Authorization".to_string(), "Bearer dash-tok".to_string())],
            manifest_body: Some(xml.to_string()),
            is_drm: false,
            drm_reason: None,
            subtitles: Vec::new(),
        },
        &tools,
        &pjob,
        HttpClientConfig::default(),
        FormatProfile::Mp4Universal,
    )
    .await
    .expect("resolve inline dash");

    assert!(matches!(
        resolved.plan,
        SelectedStreamPlan::InlineDashManifest { .. }
    ));

    let tmp = TempDirGuard::new("inline_dash").expect("temp");
    let dash_engine = DashEngine::with_bandwidth(
        HttpClientConfig {
            extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
            ..HttpClientConfig::default()
        },
        RegulatorConfig::default(),
        None,
        vec![("Authorization".to_string(), "Bearer dash-tok".to_string())],
    )
    .expect("dash engine");
    let (p_tx, _p_rx) = watch::channel(Default::default());
    let (_s_tx, s_rx) = watch::channel(StopSignal::Running);
    let parsed_base = SafeHttpUrl::parse(&base_url).unwrap();

    let (report, _) = dash_engine
        .download_dash_manifest_bytes(
            &parsed_base,
            parsed_base.origin(),
            xml.as_bytes(),
            FormatProfile::Mp4Universal,
            tmp.path(),
            &p_tx,
            s_rx,
            None,
            None,
            None,
        )
        .await
        .expect("download inline dash");
    assert_eq!(report.video_files.len(), 1);
    assert_eq!(report.total_bytes, b"DASH_VIDEO_SEG".len() as u64);

    let hits = cdn.path_hits_snapshot().await;
    assert_eq!(hits.get("/dash/v0.mp4").copied(), Some(1));
    assert!(!hits.contains_key("/fake.txt"));
}

#[tokio::test]
async fn bridge_catalog_attaches_external_subtitles_and_muxes_end_to_end() {
    use std::process::Command;
    use vela_core::bridge::BridgeSubtitleInput;
    use vela_core::subtitle::SubtitleSourcePlan;
    use vela_core::tracks::{MediaPreferences, SubtitleDeliveryMode};
    use vela_engine::catalog_resolver::resolve_bridge_catalog;

    let tools = ToolPaths::default_local_appdata().expect("tool paths");
    let tmp = TempDirGuard::new("bridge_ext_sub_mux").expect("temp");
    let gen_dir = tmp.path().join("gen");
    let out_dir = tmp.path().join("out");
    std::fs::create_dir_all(&gen_dir).expect("mkdir gen");
    std::fs::create_dir_all(&out_dir).expect("mkdir out");

    let seg_path = gen_dir.join("seg0.ts");
    let status = Command::new(&tools.ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=320x240:r=24:d=2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100:duration=2",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-c:a",
            "aac",
            "-f",
            "mpegts",
        ])
        .arg(&seg_path)
        .status()
        .expect("ffmpeg gen ts");
    assert!(status.success(), "ffmpeg failed generating sample ts");
    let seg_bytes = std::fs::read(&seg_path).expect("read seg0.ts");
    let vtt_bytes = b"WEBVTT\n\n00:00:00.200 --> 00:00:01.800\nMerhaba d\xc3\xbcnya\n".to_vec();

    let mut routes = HashMap::new();
    routes.insert(
        "/hls/seg0.ts".to_string(),
        RouteAction::Bytes {
            data: seg_bytes,
            support_range: false,
            delay_ms: 0,
        },
    );
    routes.insert(
        "/subs/bcs-tr.vtt".to_string(),
        RouteAction::Bytes {
            data: vtt_bytes,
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

    let pjob = ProcessJob::new().expect("job");
    let inline_m3u8 = "\
#EXTM3U
#EXT-X-VERSION:3
#EXT-X-TARGETDURATION:4
#EXTINF:2.0,
seg0.ts
#EXT-X-ENDLIST
";
    let sub_url = format!("{}/subs/bcs-tr.vtt", cdn.base_url());
    let prefs = MediaPreferences {
        default_subtitle_lang: Some("tr".to_string()),
        subtitle_delivery: SubtitleDeliveryMode::Both,
        ..Default::default()
    };

    let bundle = resolve_bridge_catalog(
        BridgeResolveInput {
            source_url: format!("{}/hls/index_287.m3u8", cdn.base_url()),
            base_url: None,
            title: Some("BCS Sidecar".to_string()),
            headers: vec![],
            manifest_body: Some(inline_m3u8.to_string()),
            is_drm: false,
            drm_reason: None,
            subtitles: vec![BridgeSubtitleInput {
                url: sub_url.clone(),
                lang: Some("tr".to_string()),
                label: Some("Türkçe".to_string()),
                format: None,
                headers: vec![],
                is_forced: false,
            }],
        },
        &tools,
        &pjob,
        HttpClientConfig {
            extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
            ..HttpClientConfig::default()
        },
        FormatProfile::Mp4Universal,
        &prefs,
    )
    .await
    .expect("resolve bridge catalog");

    let opts = bundle.catalog.options(FormatProfile::Mp4Universal);
    assert_eq!(opts.subtitles.len(), 1);
    assert_eq!(opts.subtitles[0].id, "ext_sub:0");
    assert_eq!(opts.subtitles[0].language, "tr");
    assert_eq!(opts.subtitles[0].iso639_2, "tur");
    assert_eq!(opts.subtitles[0].label, "Türkçe");
    assert_eq!(bundle.selection.subtitle_ids, vec!["ext_sub:0".to_string()]);
    assert_eq!(bundle.media.subtitles.len(), 1);
    assert!(matches!(
        &bundle.media.subtitles[0],
        SubtitleSourcePlan::DirectUrl { url, .. } if url.as_str() == sub_url
    ));

    let store = Arc::new(Store::open_in_memory().expect("store"));
    store
        .insert_job(&NewJobRecord {
            id: "job-ext-sub-mux".to_string(),
            source_url: format!("{}/hls/index_287.m3u8", cdn.base_url()),
            title: bundle.media.title.clone(),
            thumbnail_url: None,
            output_dir: out_dir.to_string_lossy().into_owned(),
            format_profile: FormatProfile::Mp4Universal,
            quality_target: "En İyi".to_string(),
            engine_kind: EngineKind::NativeHls,
            duration_sec: Some(2.0),
        })
        .expect("insert job");

    let (_stop_tx, stop_rx) = watch::channel(StopSignal::Running);
    let (ev_tx, mut ev_rx) = mpsc::channel::<JobProgressEvent>(32);
    execute_job_pipeline(
        PipelineContext {
            job_id: "job-ext-sub-mux".to_string(),
            media: bundle.media,
            output_dir: out_dir.clone(),
            store,
            tools: tools.clone(),
            process_job: Arc::new(pjob),
            http_config: HttpClientConfig {
                extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
                ..HttpClientConfig::default()
            },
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

    let mut completed_path: Option<PathBuf> = None;
    while let Some(ev) = ev_rx.recv().await {
        if ev.state == "completed" {
            completed_path = ev.output_path.map(PathBuf::from);
        }
    }
    let mp4_path = completed_path.expect("expected job to complete with output path");
    assert!(mp4_path.exists());

    let probe = Command::new(&tools.ffprobe)
        .args([
            "-v",
            "error",
            "-select_streams",
            "s",
            "-show_entries",
            "stream=codec_name:stream_tags=language",
            "-of",
            "default=noprint_wrappers=1",
        ])
        .arg(&mp4_path)
        .output()
        .expect("ffprobe");
    assert!(probe.status.success());
    let probe_out = String::from_utf8_lossy(&probe.stdout);
    assert!(
        probe_out.contains("mov_text") && probe_out.contains("tur"),
        "expected mov_text + tur subtitle stream, got: {probe_out}"
    );

    let sidecar_path = mp4_path.with_extension("tr.srt");
    let sidecar_text = std::fs::read_to_string(&sidecar_path).expect("read sidecar srt");
    assert!(
        sidecar_text.contains("Merhaba dünya"),
        "unexpected sidecar text: {sidecar_text}"
    );
}
