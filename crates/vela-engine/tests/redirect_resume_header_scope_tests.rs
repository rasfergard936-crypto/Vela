#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::too_many_arguments
)]

mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use tokio::sync::{mpsc, watch};
use vela_core::media_select::{ResolvedMedia, SelectedStreamPlan};
use vela_core::path::SanitizedFilename;
use vela_core::state::JobState;
use vela_core::types::{EngineKind, FormatProfile, OutputContainer, SegmentState, TransferOptions};
use vela_core::url::SafeHttpUrl;
use vela_engine::http_client::HttpClientConfig;
use vela_engine::pipeline::{
    execute_job_pipeline, resume_job_pipeline, JobProgressEvent, PipelineContext,
};
use vela_engine::rate_control::StopSignal;
use vela_store::models::NewJobRecord;
use vela_store::Store;
use vela_tools::paths::ToolPaths;
use vela_tools::win_job::ProcessJob;

use common::hls_fixture::generate_hls_routes;
use common::range_cdn::{start_range_cdn, RangeCdn, RangeCdnConfig, RouteAction};

const AUTH_VALUE: &str = "Bearer origin-a-secret";
const COOKIE_VALUE: &str = "session=origin-a-cookie";
const USER_AGENT_VALUE: &str = "VelaHeaderScopeTest/1.0";

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_redir_resume_{label}_{nanos}"));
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

fn sensitive_headers() -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), AUTH_VALUE.to_string()),
        ("Cookie".to_string(), COOKIE_VALUE.to_string()),
        ("User-Agent".to_string(), USER_AGENT_VALUE.to_string()),
    ]
}

fn generate_fmp4_dash_routes(
    ffmpeg: &Path,
    gen_dir: &Path,
    delay_ms: u64,
) -> Result<HashMap<String, RouteAction>, Box<dyn std::error::Error + Send + Sync>> {
    let v_src = gen_dir.join("v_src.mp4");
    let a_src = gen_dir.join("a_src.mp4");
    if !Command::new(ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=320x180:r=24:d=4",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "12",
            "-keyint_min",
            "12",
        ])
        .arg(&v_src)
        .status()?
        .success()
    {
        return Err("ffmpeg video fixture failed".into());
    }
    if !Command::new(ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100:duration=4",
            "-c:a",
            "aac",
        ])
        .arg(&a_src)
        .status()?
        .success()
    {
        return Err("ffmpeg audio fixture failed".into());
    }
    let dash_out = gen_dir.join("dash");
    std::fs::create_dir_all(&dash_out)?;
    let mpd_path = dash_out.join("manifest.mpd");
    if !Command::new(ffmpeg)
        .current_dir(&dash_out)
        .args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(&v_src)
        .arg("-i")
        .arg(&a_src)
        .args([
            "-map",
            "0:v:0",
            "-map",
            "1:a:0",
            "-c",
            "copy",
            "-seg_duration",
            "0.5",
            "-init_seg_name",
            "init_$RepresentationID$.m4s",
            "-media_seg_name",
            "chunk_$RepresentationID$_$Number%05d$.m4s",
            "-use_template",
            "1",
            "-use_timeline",
            "1",
            "-f",
            "dash",
        ])
        .arg(&mpd_path)
        .status()?
        .success()
    {
        return Err("ffmpeg dash fixture failed".into());
    }
    let mut routes = HashMap::new();
    for entry in std::fs::read_dir(&dash_out)? {
        let entry = entry?;
        if entry.path().is_file() {
            let name = entry.file_name().to_string_lossy().into_owned();
            routes.insert(
                format!("/dash/{name}"),
                RouteAction::Bytes {
                    data: std::fs::read(entry.path())?,
                    support_range: false,
                    delay_ms,
                },
            );
        }
    }
    Ok(routes)
}

async fn pause_and_resume_across_redirect(
    label: &str,
    job_id: &str,
    media: ResolvedMedia,
    entry_url: SafeHttpUrl,
    origin_a: &RangeCdn,
    cdn_b: &RangeCdn,
    http_cfg: HttpClientConfig,
    min_done_segments: usize,
) {
    let temp = TempDirGuard::new(label).expect("temp");
    let out_dir = temp.path().join("out");
    std::fs::create_dir_all(&out_dir).expect("out");
    let store = Arc::new(Store::open(&temp.path().join("vela.db")).expect("store"));
    let tools = ToolPaths::default_local_appdata().expect("tools");
    let process_job = Arc::new(ProcessJob::new().expect("job object"));
    store
        .insert_job(&NewJobRecord {
            id: job_id.to_string(),
            source_url: entry_url.as_str().to_string(),
            title: media.title.clone(),
            thumbnail_url: None,
            output_dir: out_dir.to_string_lossy().into_owned(),
            format_profile: media.format_profile,
            quality_target: "best".to_string(),
            engine_kind: media.engine_kind,
            duration_sec: media.duration_secs,
        })
        .expect("insert job");
    let (ev_tx, _ev_rx) = mpsc::channel::<JobProgressEvent>(256);
    let (stop_tx, stop_rx) = watch::channel(StopSignal::Running);
    let store_c = Arc::clone(&store);
    let tools_c = tools.clone();
    let job_c = Arc::clone(&process_job);
    let job_id_c = job_id.to_string();
    let http_cfg_c = http_cfg.clone();
    let handle = tokio::spawn(async move {
        execute_job_pipeline(
            PipelineContext {
                job_id: job_id_c,
                media,
                output_dir: out_dir,
                store: store_c,
                tools: tools_c,
                process_job: job_c,
                http_config: http_cfg_c,
                transfer_options: TransferOptions::default(),
                stop_rx,
                initial_progress_pct: 0.0,
                resume_plan: None,
            },
            ev_tx,
        )
        .await;
    });

    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let streams = store.list_streams_for_job(job_id).unwrap_or_default();
        let total: usize = streams
            .iter()
            .map(|s| usize::try_from(s.total_segments).unwrap_or(usize::MAX))
            .sum();
        let done: usize = streams
            .iter()
            .flat_map(|s| store.list_all_segments(&s.id).unwrap_or_default())
            .filter(|seg| seg.state == SegmentState::Done)
            .count();
        if done >= min_done_segments && done < total {
            let _ = stop_tx.send(StopSignal::Pause);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for partial progress"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    handle.await.expect("join paused pipeline");
    let paused = store.get_job(job_id).expect("paused job");
    assert_eq!(paused.state, JobState::Paused);

    let streams = store.list_streams_for_job(job_id).expect("streams");
    assert!(!streams.is_empty());
    for stream in &streams {
        assert_eq!(stream.request_origin, entry_url.origin());
        assert_ne!(stream.base_url.origin(), entry_url.origin());
    }

    let origin_a_requests = origin_a.recorded_requests().await;
    assert!(!origin_a_requests.is_empty());
    for req in &origin_a_requests {
        assert_eq!(req.authorization.as_deref(), Some(AUTH_VALUE));
        assert_eq!(req.cookie.as_deref(), Some(COOKIE_VALUE));
    }
    let cdn_b_before = cdn_b.recorded_requests().await;
    assert!(!cdn_b_before.is_empty());
    for req in &cdn_b_before {
        assert!(req.authorization.is_none(), "initial leak on {}", req.path);
        assert!(req.cookie.is_none(), "initial cookie leak on {}", req.path);
    }
    let before_resume_len = cdn_b_before.len();

    let (_resume_stop_tx, resume_stop_rx) = watch::channel(StopSignal::Running);
    let (ev_tx2, _ev_rx2) = mpsc::channel::<JobProgressEvent>(256);
    resume_job_pipeline(
        job_id.to_string(),
        Arc::clone(&store),
        tools,
        process_job,
        http_cfg,
        TransferOptions::default(),
        resume_stop_rx,
        ev_tx2,
    )
    .await
    .expect("resume job");

    let finished = store.get_job(job_id).expect("finished job");
    assert!(
        matches!(finished.state, JobState::Completed { .. }),
        "expected Completed after resume, got {:?}",
        finished.state
    );

    let cdn_b_after = cdn_b.recorded_requests().await;
    let resumed_requests = &cdn_b_after[before_resume_len..];
    assert!(
        !resumed_requests.is_empty(),
        "resume must fetch remaining segments from cdn-b"
    );
    for req in resumed_requests {
        assert!(
            req.authorization.is_none(),
            "Authorization leaked on resumed request {}",
            req.path
        );
        assert!(
            req.cookie.is_none(),
            "Cookie leaked on resumed request {}",
            req.path
        );
        assert_eq!(req.user_agent.as_deref(), Some(USER_AGENT_VALUE));
    }
}

#[tokio::test]
async fn hls_redirect_resume_keeps_sensitive_headers_scoped_to_origin_a() {
    let tools = ToolPaths::default_local_appdata().expect("tools");
    let fixture = TempDirGuard::new("hls_fixture").expect("fixture");
    let routes_b = generate_hls_routes(&tools.ffmpeg, fixture.path(), 12, 90).expect("hls routes");
    let cdn_b = start_range_cdn(RangeCdnConfig {
        routes: routes_b,
        rate_limit_every_n: None,
    })
    .await
    .expect("cdn-b");

    let mut routes_a = HashMap::new();
    routes_a.insert(
        "/entry/master.m3u8".to_string(),
        RouteAction::Redirect(format!("{}/hls/master.m3u8", cdn_b.base_url())),
    );
    let origin_a = start_range_cdn(RangeCdnConfig {
        routes: routes_a,
        rate_limit_every_n: None,
    })
    .await
    .expect("origin-a");

    let entry_url = SafeHttpUrl::parse(&format!("{}/entry/master.m3u8", origin_a.base_url()))
        .expect("entry url");
    let media = ResolvedMedia {
        title: "Redirect HLS".to_string(),
        sanitized_title: SanitizedFilename::from_raw("Redirect HLS"),
        duration_secs: Some(6.0),
        thumbnail_url: None,
        summary: "HLS redirect resume".to_string(),
        engine_kind: EngineKind::NativeHls,
        container: OutputContainer::Mp4,
        format_profile: FormatProfile::Mp4Universal,
        audio_copy_ok: false,
        plan: SelectedStreamPlan::HlsMaster {
            url: entry_url.clone(),
            headers: sensitive_headers(),
        },
    };
    let http_cfg = HttpClientConfig {
        extra_root_certs_der: vec![origin_a.ca_cert_der.clone(), cdn_b.ca_cert_der.clone()],
        ..HttpClientConfig::default()
    };

    pause_and_resume_across_redirect(
        "hls",
        "hls-redirect-resume",
        media,
        entry_url,
        &origin_a,
        &cdn_b,
        http_cfg,
        2,
    )
    .await;
}

#[tokio::test]
async fn dash_redirect_resume_keeps_sensitive_headers_scoped_to_origin_a() {
    let tools = ToolPaths::default_local_appdata().expect("tools");
    let fixture = TempDirGuard::new("dash_fixture").expect("fixture");
    let routes_b =
        generate_fmp4_dash_routes(&tools.ffmpeg, fixture.path(), 90).expect("dash routes");
    let cdn_b = start_range_cdn(RangeCdnConfig {
        routes: routes_b,
        rate_limit_every_n: None,
    })
    .await
    .expect("cdn-b");

    let mut routes_a = HashMap::new();
    routes_a.insert(
        "/entry/manifest.mpd".to_string(),
        RouteAction::Redirect(format!("{}/dash/manifest.mpd", cdn_b.base_url())),
    );
    let origin_a = start_range_cdn(RangeCdnConfig {
        routes: routes_a,
        rate_limit_every_n: None,
    })
    .await
    .expect("origin-a");

    let entry_url = SafeHttpUrl::parse(&format!("{}/entry/manifest.mpd", origin_a.base_url()))
        .expect("entry url");
    let media = ResolvedMedia {
        title: "Redirect DASH".to_string(),
        sanitized_title: SanitizedFilename::from_raw("Redirect DASH"),
        duration_secs: Some(4.0),
        thumbnail_url: None,
        summary: "DASH redirect resume".to_string(),
        engine_kind: EngineKind::NativeDash,
        container: OutputContainer::Mp4,
        format_profile: FormatProfile::Mp4Universal,
        audio_copy_ok: false,
        plan: SelectedStreamPlan::DashManifest {
            url: entry_url.clone(),
            headers: sensitive_headers(),
            format_profile: FormatProfile::Mp4Universal,
        },
    };
    let http_cfg = HttpClientConfig {
        extra_root_certs_der: vec![origin_a.ca_cert_der.clone(), cdn_b.ca_cert_der.clone()],
        ..HttpClientConfig::default()
    };

    pause_and_resume_across_redirect(
        "dash",
        "dash-redirect-resume",
        media,
        entry_url,
        &origin_a,
        &cdn_b,
        http_cfg,
        2,
    )
    .await;
}
