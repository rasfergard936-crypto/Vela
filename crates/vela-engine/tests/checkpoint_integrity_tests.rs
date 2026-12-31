#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Instant;

use rusqlite::Connection;
use tokio::sync::{mpsc, watch};
use vela_core::manifest::{MediaPlaylist, MediaSegment};
use vela_core::state::JobState;
use vela_core::types::{EngineKind, FormatProfile, OutputContainer, SegmentState, TransferOptions};
use vela_core::url::SafeHttpUrl;
use vela_core::StreamKind;
use vela_engine::direct_range::DirectRangeConfig;
use vela_engine::direct_stream::{
    download_direct_streams_with_options, DirectStreamOptions, DirectStreamSpec,
};
use vela_engine::hls_downloader::{DownloadProgress, HlsEngine, StreamSpec};
use vela_engine::http_client::HttpClientConfig;
use vela_engine::pipeline::{resume_job_pipeline, JobProgressEvent};
use vela_engine::rate_control::{RegulatorConfig, StopSignal};
use vela_engine::recovery::{load_resume_plan, recover_interrupted_jobs};
use vela_engine::regulator::HostRegulator;
use vela_store::models::{JobStreamRecord, NewJobRecord, SegmentRecord};
use vela_store::Store;
use vela_tools::paths::ToolPaths;
use vela_tools::verifier::{verify_media_fast, VerifyExpectation};
use vela_tools::win_job::ProcessJob;

use common::range_cdn::{start_range_cdn, RangeCdnConfig, RouteAction};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_s3_{label}_{nanos}"));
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

fn generate_five_ts_segments(ffmpeg: &Path, gen_dir: &Path) -> Vec<Vec<u8>> {
    let seg_pattern = gen_dir.join("part_%02d.ts");
    let status = Command::new(ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=navy:s=96x54:r=24:d=5",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=5",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "24",
            "-keyint_min",
            "24",
            "-sc_threshold",
            "0",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-f",
            "segment",
            "-segment_time",
            "1",
            "-reset_timestamps",
            "0",
        ])
        .arg(&seg_pattern)
        .status()
        .expect("ffmpeg 5 ts segments");
    assert!(status.success());
    (0..5)
        .map(|i| std::fs::read(gen_dir.join(format!("part_{i:02}.ts"))).expect("read seg"))
        .collect()
}

fn build_five_seg_hls_routes(
    segments: &[Vec<u8>],
    discontinuity_at_3: bool,
) -> HashMap<String, RouteAction> {
    let mut routes = HashMap::new();
    let mut m3u8 = String::from(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:0\n",
    );
    for (i, data) in segments.iter().enumerate() {
        if discontinuity_at_3 && i == 3 {
            m3u8.push_str("#EXT-X-DISCONTINUITY\n");
        }
        m3u8.push_str(&format!("#EXTINF:1.0,\n/hls/seg_{i}.ts\n"));
        routes.insert(
            format!("/hls/seg_{i}.ts"),
            RouteAction::Bytes {
                data: data.clone(),
                support_range: false,
                delay_ms: 0,
            },
        );
    }
    m3u8.push_str("#EXT-X-ENDLIST\n");
    routes.insert(
        "/hls/index.m3u8".to_string(),
        RouteAction::Bytes {
            data: m3u8.into_bytes(),
            support_range: false,
            delay_ms: 0,
        },
    );
    routes
}

async fn seed_completed_five_segments_paused(
    store: &Arc<Store>,
    paths: &ToolPaths,
    out_dir: &Path,
    cdn: &common::range_cdn::RangeCdn,
    job_id: &str,
    discontinuity_at_3: bool,
) -> PathBuf {
    let url = SafeHttpUrl::parse(&format!("{}/hls/index.m3u8", cdn.base_url())).unwrap();
    store
        .insert_job(&NewJobRecord {
            id: job_id.to_string(),
            source_url: url.as_str().to_string(),
            title: format!("Job_{job_id}"),
            thumbnail_url: None,
            output_dir: out_dir.to_string_lossy().into_owned(),
            format_profile: FormatProfile::Mp4Universal,
            quality_target: "best".to_string(),
            engine_kind: EngineKind::NativeHls,
            duration_sec: Some(5.0),
        })
        .unwrap();

    let work_dir = out_dir.join(format!(".vela_tmp_{job_id}"));
    let seg_dir = work_dir.join("video");
    let http_cfg = HttpClientConfig {
        extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
        ..HttpClientConfig::default()
    };
    let engine = HlsEngine::new(http_cfg, RegulatorConfig::default()).unwrap();
    let (p_tx, _p_rx) = watch::channel(DownloadProgress::default());
    let (_s_tx, s_rx) = watch::channel(StopSignal::Running);

    let mut segments = Vec::new();
    for i in 0..5u64 {
        segments.push(MediaSegment {
            seq_index: i,
            url: SafeHttpUrl::parse(&format!("{}/hls/seg_{i}.ts", cdn.base_url())).unwrap(),
            duration_secs: 1.0,
            byte_range: None,
            key: None,
            discontinuity: discontinuity_at_3 && i == 3,
        });
    }
    let spec = StreamSpec {
        kind: StreamKind::Video,
        manifest: MediaPlaylist {
            target_duration_secs: 2,
            media_sequence: 0,
            init_segment: None,
            segments,
            has_discontinuity: discontinuity_at_3,
            is_vod_ended: true,
        },
        output_dir: seg_dir.clone(),
        base_url: url.clone(),
        request_origin: url.origin(),
        raw_headers: Vec::new(),
        scoped_headers: None,
        checkpoint: Some(vela_engine::checkpoint::CheckpointHandle {
            store: Arc::clone(store),
            job_id: job_id.to_string(),
            stream_id: format!("{job_id}:video"),
        }),
        pre_completed_segments: 0,
        pre_completed_bytes: 0,
        pre_verified_seqs: Default::default(),
    };

    let _ = engine
        .download_streams_controlled(vec![spec], &p_tx, s_rx, 0.0)
        .await
        .expect("initial 5-segment download");
    let _ = paths;

    // Verify all 5 segments persisted SHA-256 digests + durations + discontinuity
    let saved = store.list_all_segments(&format!("{job_id}:video")).unwrap();
    assert_eq!(saved.len(), 5);
    for (idx, rec) in saved.iter().enumerate() {
        assert_eq!(rec.state, SegmentState::Done);
        assert!(rec.sha256_hex.as_deref().is_some_and(|h| h.len() == 64));
        assert_eq!(rec.duration_secs, Some(1.0));
        assert_eq!(rec.discontinuity, discontinuity_at_3 && idx == 3);
    }

    store
        .update_job_state(job_id, &JobState::Paused, 1000, 1000, 95.0)
        .unwrap();
    seg_dir
}

#[tokio::test]
async fn resume_with_five_intact_segments_redownloads_zero_and_preserves_timeline() {
    let paths = ToolPaths::default_data_dir().expect("paths");
    let temp = TempDirGuard::new("five_intact").expect("temp");
    let gen = temp.path().join("gen");
    let out_dir = temp.path().join("out");
    std::fs::create_dir_all(&gen).unwrap();
    std::fs::create_dir_all(&out_dir).unwrap();

    let segs = generate_five_ts_segments(&paths.ffmpeg, &gen);
    let routes = build_five_seg_hls_routes(&segs, true);
    let cdn = start_range_cdn(RangeCdnConfig {
        routes,
        rate_limit_every_n: None,
    })
    .await
    .unwrap();
    let store = Arc::new(Store::open(&temp.path().join("vela.db")).unwrap());
    let job_obj = Arc::new(ProcessJob::new().unwrap());
    let job_id = "s3-intact";
    let _seg_dir =
        seed_completed_five_segments_paused(&store, &paths, &out_dir, &cdn, job_id, true).await;

    // Verify load_resume_plan reconstructs durations, discontinuity, and VOD end marker
    let job = store.get_job(job_id).unwrap();
    let plan = load_resume_plan(&store, &job, &out_dir.join(format!(".vela_tmp_{job_id}")))
        .unwrap()
        .expect("resume plan");
    match plan {
        vela_engine::recovery::ResumedJobPlan::Segmented { streams, .. } => {
            assert_eq!(streams.len(), 1);
            assert!(streams[0].manifest.has_discontinuity);
            assert!(streams[0].manifest.is_vod_ended);
            assert!(streams[0].manifest.segments[3].discontinuity);
            assert_eq!(streams[0].manifest.segments[0].duration_secs, 1.0);
            assert_eq!(streams[0].pre_verified_seqs.len(), 5);
        }
        _ => panic!("expected segmented plan"),
    }

    let hits_before = cdn.path_hits_snapshot().await;
    let http_cfg = HttpClientConfig {
        extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
        ..HttpClientConfig::default()
    };
    let (ev_tx, _ev_rx) = mpsc::channel::<JobProgressEvent>(64);
    let (_s_tx, s_rx) = watch::channel(StopSignal::Running);
    resume_job_pipeline(
        job_id.to_string(),
        Arc::clone(&store),
        paths.clone(),
        Arc::clone(&job_obj),
        http_cfg,
        TransferOptions::default(),
        s_rx,
        ev_tx,
    )
    .await
    .expect("resume intact");

    let hits_after = cdn.path_hits_snapshot().await;
    for i in 0..5 {
        let p = format!("/hls/seg_{i}.ts");
        assert_eq!(
            hits_after.get(&p),
            hits_before.get(&p),
            "intact segment {p} must not be re-downloaded"
        );
    }
    let final_job = store.get_job(job_id).unwrap();
    assert!(matches!(final_job.state, JobState::Completed { .. }));
}

#[tokio::test]
async fn resume_redownloads_only_zeroed_truncated_or_missing_segments() {
    let paths = ToolPaths::default_data_dir().expect("paths");
    let temp = TempDirGuard::new("corrupt_seg").expect("temp");
    let gen = temp.path().join("gen");
    let out_dir = temp.path().join("out");
    std::fs::create_dir_all(&gen).unwrap();
    std::fs::create_dir_all(&out_dir).unwrap();

    let segs = generate_five_ts_segments(&paths.ffmpeg, &gen);
    let routes = build_five_seg_hls_routes(&segs, false);
    let cdn = start_range_cdn(RangeCdnConfig {
        routes,
        rate_limit_every_n: None,
    })
    .await
    .unwrap();
    let store = Arc::new(Store::open(&temp.path().join("vela.db")).unwrap());
    let job_obj = Arc::new(ProcessJob::new().unwrap());
    let job_id = "s3-corrupt";
    let seg_dir =
        seed_completed_five_segments_paused(&store, &paths, &out_dir, &cdn, job_id, false).await;

    // 1) Same-length zeroed segment #1
    let p1 = seg_dir.join("seg_000001.ts");
    let len1 = std::fs::metadata(&p1).unwrap().len() as usize;
    std::fs::write(&p1, vec![0u8; len1]).unwrap();
    // 2) Truncated segment #2
    let p2 = seg_dir.join("seg_000002.ts");
    let mut b2 = std::fs::read(&p2).unwrap();
    b2.truncate(b2.len() / 2);
    std::fs::write(&p2, &b2).unwrap();
    // 3) Missing segment #3
    std::fs::remove_file(seg_dir.join("seg_000003.ts")).unwrap();

    let hits_before = cdn.path_hits_snapshot().await;
    let http_cfg = HttpClientConfig {
        extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
        ..HttpClientConfig::default()
    };
    let (ev_tx, _ev_rx) = mpsc::channel::<JobProgressEvent>(64);
    let (_s_tx, s_rx) = watch::channel(StopSignal::Running);
    resume_job_pipeline(
        job_id.to_string(),
        Arc::clone(&store),
        paths.clone(),
        Arc::clone(&job_obj),
        http_cfg,
        TransferOptions::default(),
        s_rx,
        ev_tx,
    )
    .await
    .expect("resume corrupt");

    let hits_after = cdn.path_hits_snapshot().await;
    // Intact segments 0 and 4 must NOT be re-downloaded
    for intact in [0, 4] {
        let p = format!("/hls/seg_{intact}.ts");
        assert_eq!(
            hits_after.get(&p),
            hits_before.get(&p),
            "intact segment {p} must not be re-downloaded"
        );
    }
    // Zeroed (#1), truncated (#2), and missing (#3) MUST be re-downloaded exactly once
    for damaged in [1, 2, 3] {
        let p = format!("/hls/seg_{damaged}.ts");
        assert_eq!(
            hits_after.get(&p).copied().unwrap_or(0),
            hits_before.get(&p).copied().unwrap_or(0) + 1,
            "damaged segment {p} must be re-downloaded once"
        );
    }

    let final_job = store.get_job(job_id).unwrap();
    assert!(matches!(final_job.state, JobState::Completed { .. }));
    let out_file = PathBuf::from(final_job.output_path.unwrap());
    verify_media_fast(
        &paths.ffprobe,
        &job_obj,
        &out_file,
        VerifyExpectation {
            expect_video: true,
            expect_audio: true,
            expected_duration_secs: Some(5.0),
            expected_profile: Some(FormatProfile::Mp4Universal),
            expected_container: Some(OutputContainer::Mp4),
            ..VerifyExpectation::default()
        },
    )
    .await
    .expect("repaired output must verify");
}

#[tokio::test]
async fn resume_refetches_tampered_init_segment_without_redownloading_valid_media_segments() {
    let paths = ToolPaths::default_data_dir().expect("paths");
    let temp = TempDirGuard::new("fmp4_init").expect("temp");
    let gen = temp.path().join("gen");
    let out_dir = temp.path().join("out");
    std::fs::create_dir_all(&gen).unwrap();
    std::fs::create_dir_all(&out_dir).unwrap();

    // Generate genuine fMP4 HLS (init.mp4 + media segments)
    let m3u8_path = gen.join("index.m3u8");
    let status = Command::new(&paths.ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=teal:s=96x54:r=24:d=4",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=4",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "48",
            "-keyint_min",
            "48",
            "-sc_threshold",
            "0",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-f",
            "hls",
            "-hls_time",
            "2",
            "-hls_playlist_type",
            "vod",
            "-hls_segment_type",
            "fmp4",
            "-hls_fmp4_init_filename",
            "init.mp4",
        ])
        .arg(&m3u8_path)
        .status()
        .expect("fmp4 hls gen");
    assert!(status.success());

    let mut routes = HashMap::new();
    for entry in std::fs::read_dir(&gen).unwrap() {
        let p = entry.unwrap().path();
        if p.is_file() {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            routes.insert(
                format!("/fmp4/{name}"),
                RouteAction::Bytes {
                    data: std::fs::read(&p).unwrap(),
                    support_range: false,
                    delay_ms: 0,
                },
            );
        }
    }
    let cdn = start_range_cdn(RangeCdnConfig {
        routes,
        rate_limit_every_n: None,
    })
    .await
    .unwrap();
    let store = Arc::new(Store::open(&temp.path().join("vela.db")).unwrap());
    let job_obj = Arc::new(ProcessJob::new().unwrap());
    let url = SafeHttpUrl::parse(&format!("{}/fmp4/index.m3u8", cdn.base_url())).unwrap();
    let job_id = "s3-fmp4";
    store
        .insert_job(&NewJobRecord {
            id: job_id.to_string(),
            source_url: url.as_str().to_string(),
            title: "Fmp4Init".to_string(),
            thumbnail_url: None,
            output_dir: out_dir.to_string_lossy().into_owned(),
            format_profile: FormatProfile::Mp4Universal,
            quality_target: "best".to_string(),
            engine_kind: EngineKind::NativeHls,
            duration_sec: Some(4.0),
        })
        .unwrap();

    let work_dir = out_dir.join(format!(".vela_tmp_{job_id}"));
    let http_cfg = HttpClientConfig {
        extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
        ..HttpClientConfig::default()
    };
    let engine = HlsEngine::new(http_cfg.clone(), RegulatorConfig::default()).unwrap();
    let (p_tx, _p_rx) = watch::channel(DownloadProgress::default());
    let (_s_tx, s_rx) = watch::channel(StopSignal::Running);
    engine
        .download_hls_urls_controlled(
            &url,
            None,
            None,
            None,
            Vec::new(),
            Vec::new(),
            &work_dir,
            &p_tx,
            s_rx,
            Some(Arc::clone(&store)),
            Some(job_id.to_string()),
        )
        .await
        .expect("initial fmp4 download");

    // Tamper init.mp4 with same-length zero bytes!
    let init_path = work_dir.join("video").join("init.mp4");
    let init_len = std::fs::metadata(&init_path).unwrap().len() as usize;
    assert!(init_len > 0);
    std::fs::write(&init_path, vec![0u8; init_len]).unwrap();

    store
        .update_job_state(job_id, &JobState::Paused, 1000, 1000, 95.0)
        .unwrap();

    let hits_before = cdn.path_hits_snapshot().await;
    let (ev_tx, _ev_rx) = mpsc::channel::<JobProgressEvent>(64);
    let (_s_tx2, s_rx2) = watch::channel(StopSignal::Running);
    resume_job_pipeline(
        job_id.to_string(),
        Arc::clone(&store),
        paths.clone(),
        Arc::clone(&job_obj),
        http_cfg,
        TransferOptions::default(),
        s_rx2,
        ev_tx,
    )
    .await
    .expect("resume fmp4");

    let hits_after = cdn.path_hits_snapshot().await;
    assert_eq!(
        hits_after.get("/fmp4/init.mp4").copied().unwrap_or(0),
        hits_before.get("/fmp4/init.mp4").copied().unwrap_or(0) + 1,
        "tampered init.mp4 must be re-fetched"
    );
    // Media segments (*.m4s) must NOT be re-downloaded!
    for (route, before) in &hits_before {
        if route.ends_with(".m4s") {
            assert_eq!(
                hits_after.get(route).copied().unwrap_or(0),
                *before,
                "intact fMP4 media segment {route} must not be re-downloaded"
            );
        }
    }
    let final_job = store.get_job(job_id).unwrap();
    assert!(matches!(final_job.state, JobState::Completed { .. }));
}

#[tokio::test]
async fn direct_range_resume_redownloads_only_zeroed_chunk_and_verifies_digests() {
    let temp = TempDirGuard::new("range_sha").expect("temp");
    let total_size = 512 * 1024usize;
    let payload: Vec<u8> = (0..total_size)
        .map(|i| ((i.wrapping_mul(31) ^ (i >> 3)) & 0xFF) as u8)
        .collect();
    let mut routes = HashMap::new();
    routes.insert(
        "/video.bin".to_string(),
        RouteAction::Bytes {
            data: payload.clone(),
            support_range: true,
            delay_ms: 0,
        },
    );
    let cdn = start_range_cdn(RangeCdnConfig {
        routes,
        rate_limit_every_n: None,
    })
    .await
    .unwrap();

    let store = Arc::new(Store::open(&temp.path().join("vela.db")).unwrap());
    let url = SafeHttpUrl::parse(&format!("{}/video.bin", cdn.base_url())).unwrap();
    let job_id = "s3-range";
    store
        .insert_job(&NewJobRecord {
            id: job_id.to_string(),
            source_url: url.as_str().to_string(),
            title: "RangeSha".to_string(),
            thumbnail_url: None,
            output_dir: temp.path().to_string_lossy().into_owned(),
            format_profile: FormatProfile::Mp4Universal,
            quality_target: "best".to_string(),
            engine_kind: EngineKind::NativeDirect,
            duration_sec: None,
        })
        .unwrap();

    let work_dir = temp.path().join("work");
    let chunk_dir = work_dir.join("chunks_video");
    std::fs::create_dir_all(&chunk_dir).unwrap();
    let out_file = work_dir.join("video_raw.bin");

    // Seed 4 completed 128 KiB range chunks with valid SHA-256 digests, then zero chunk #2!
    let chunk_len = 128 * 1024u64;
    let meta = vela_engine::checkpoint::StreamCheckpointMeta {
        mode: "direct_range".to_string(),
        headers: Vec::new(),
        init_url: None,
        init_byte_range: None,
        init_file_name: None,
        init_actual_bytes: None,
        init_sha256_hex: None,
        direct_output_file: Some("video_raw.bin".to_string()),
        direct_total_bytes: Some(total_size as u64),
        direct_file_sha256_hex: None,
        source_is_aac: false,
        has_discontinuity: false,
        is_vod_ended: true,
        target_duration_secs: 4,
        media_sequence: 0,
    };
    let stream_id = format!("{job_id}:video");
    store
        .upsert_stream(&JobStreamRecord {
            id: stream_id.clone(),
            job_id: job_id.to_string(),
            kind: StreamKind::Video,
            base_url: url.clone(),
            request_origin: url.origin(),
            headers_json: serde_json::to_string(&meta).unwrap(),
            total_segments: 4,
            done_segments: 0,
            bytes_done: 0,
            temp_dir: chunk_dir.to_string_lossy().into_owned(),
        })
        .unwrap();
    let records: Vec<SegmentRecord> = (0..4u64)
        .map(|seq| SegmentRecord {
            stream_id: stream_id.clone(),
            seq_index: seq,
            url: url.as_str().to_string(),
            byte_range: Some(format!("{}-{chunk_len}", seq * chunk_len)),
            key_uri: None,
            iv_hex: None,
            expected_bytes: Some(chunk_len),
            actual_bytes: 0,
            file_name: format!("chunk_{seq:06}.bin"),
            state: SegmentState::Pending,
            retries: 0,
            sha256_hex: None,
            duration_secs: None,
            discontinuity: false,
        })
        .collect();
    store.insert_segments_batch(&records).unwrap();

    use sha2::{Digest, Sha256};
    for seq in 0..4usize {
        let start = seq * (chunk_len as usize);
        let slice = &payload[start..start + (chunk_len as usize)];
        let digest = format!("{:x}", Sha256::digest(slice));
        let path = chunk_dir.join(format!("chunk_{seq:06}.bin"));
        std::fs::write(&path, slice).unwrap();
        store
            .mark_segment_done_with_digest(&stream_id, seq as u64, chunk_len, Some(&digest))
            .unwrap();
    }
    // Zero chunk #2 in place (exact same byte length!)
    std::fs::write(
        chunk_dir.join("chunk_000002.bin"),
        vec![0u8; chunk_len as usize],
    )
    .unwrap();

    let hits_before = cdn.path_hits_snapshot().await;
    let http_cfg = HttpClientConfig {
        extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
        ..HttpClientConfig::default()
    };
    let (p_tx, _p_rx) = watch::channel(DownloadProgress::default());
    let (_s_tx, s_rx) = watch::channel(StopSignal::Running);
    let report = download_direct_streams_with_options(
        &http_cfg,
        vec![DirectStreamSpec {
            kind: StreamKind::Video,
            url: url.clone(),
            scoped_headers: None,
            output_path: out_file.clone(),
            expected_bytes: Some(total_size as u64),
        }],
        DirectStreamOptions {
            regulator: Arc::new(HostRegulator::new(RegulatorConfig::default())),
            bandwidth_limiter: None,
            range_config: DirectRangeConfig {
                video_chunk_bytes: chunk_len,
                audio_chunk_bytes: chunk_len,
                min_range_bytes: chunk_len,
            },
            stop_rx: s_rx,
            store: Some(Arc::clone(&store)),
            job_id: Some(job_id.to_string()),
            work_dir: Some(work_dir.clone()),
        },
        &p_tx,
    )
    .await
    .expect("range resume");

    assert_eq!(report.total_bytes, total_size as u64);
    assert_eq!(std::fs::read(&out_file).unwrap(), payload);
    let hits_after = cdn.path_hits_snapshot().await;
    // Exactly 1 HTTP Range request for the single zeroed chunk (#2), NOT 4!
    assert_eq!(
        hits_after.get("/video.bin").copied().unwrap_or(0)
            - hits_before.get("/video.bin").copied().unwrap_or(0),
        1,
        "only the zeroed range chunk must be re-downloaded"
    );
}

#[tokio::test]
async fn legacy_v6_job_without_digests_validates_local_media_and_recovers_before_verify() {
    let paths = ToolPaths::default_data_dir().expect("paths");
    let temp = TempDirGuard::new("legacy_v6").expect("temp");
    let gen = temp.path().join("gen");
    let out_dir = temp.path().join("out");
    std::fs::create_dir_all(&gen).unwrap();
    std::fs::create_dir_all(&out_dir).unwrap();

    let segs = generate_five_ts_segments(&paths.ffmpeg, &gen);
    let routes = build_five_seg_hls_routes(&segs, false);
    let cdn = start_range_cdn(RangeCdnConfig {
        routes,
        rate_limit_every_n: None,
    })
    .await
    .unwrap();

    // Seed a database migrated from v6/v7 with sha256_hex = NULL and interrupted in 'verifying' (no delivery journal)
    let db_path = temp.path().join("vela.db");
    let store = Arc::new(Store::open(&db_path).unwrap());
    let job_obj = Arc::new(ProcessJob::new().unwrap());
    let job_id = "s3-legacy-v6";
    let url = SafeHttpUrl::parse(&format!("{}/hls/index.m3u8", cdn.base_url())).unwrap();
    let seg_dir = out_dir.join(format!(".vela_tmp_{job_id}")).join("video");
    std::fs::create_dir_all(&seg_dir).unwrap();

    store
        .insert_job(&NewJobRecord {
            id: job_id.to_string(),
            source_url: url.as_str().to_string(),
            title: "LegacyV6".to_string(),
            thumbnail_url: None,
            output_dir: out_dir.to_string_lossy().into_owned(),
            format_profile: FormatProfile::Mp4Universal,
            quality_target: "best".to_string(),
            engine_kind: EngineKind::NativeHls,
            duration_sec: Some(5.0),
        })
        .unwrap();
    store
        .insert_stream(&JobStreamRecord {
            id: format!("{job_id}:video"),
            job_id: job_id.to_string(),
            kind: StreamKind::Video,
            base_url: url.clone(),
            request_origin: url.origin(),
            headers_json: r#"{"mode":"hls","headers":[],"init_url":null,"init_byte_range":null,"init_file_name":null,"direct_output_file":null,"direct_total_bytes":null,"source_is_aac":false,"has_discontinuity":false}"#.to_string(),
            total_segments: 5,
            done_segments: 5,
            bytes_done: segs.iter().map(|s| s.len() as u64).sum(),
            temp_dir: seg_dir.to_string_lossy().into_owned(),
        })
        .unwrap();
    let batch: Vec<SegmentRecord> = segs
        .iter()
        .enumerate()
        .map(|(i, data)| {
            let fname = format!("seg_{i:06}.ts");
            std::fs::write(seg_dir.join(&fname), data).unwrap();
            SegmentRecord {
                stream_id: format!("{job_id}:video"),
                seq_index: i as u64,
                url: format!("{}/hls/seg_{i}.ts", cdn.base_url()),
                byte_range: None,
                key_uri: None,
                iv_hex: None,
                expected_bytes: Some(data.len() as u64),
                actual_bytes: data.len() as u64,
                file_name: fname,
                state: SegmentState::Done,
                retries: 0,
                sha256_hex: None, // Legacy v6/v7 job has no digest!
                duration_secs: None,
                discontinuity: false,
            }
        })
        .collect();
    store.insert_segments_batch(&batch).unwrap();

    // Corrupt segment #2 in place (same length, zeroed) and simulate crash during Verifying (before delivery journal)
    std::fs::write(seg_dir.join("seg_000002.ts"), vec![0u8; segs[2].len()]).unwrap();
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "UPDATE jobs SET state = 'verifying', progress_pct = 99.0 WHERE id = ?1",
            [job_id],
        )
        .unwrap();
    }

    // Recovery converts interrupted Verifying (without delivery journal) into retryable Failed while keeping segments
    recover_interrupted_jobs(&store).expect("recover");
    assert!(matches!(
        store.get_job(job_id).unwrap().state,
        JobState::Failed { .. }
    ));

    let started = Instant::now();
    let http_cfg = HttpClientConfig {
        extra_root_certs_der: vec![cdn.ca_cert_der.clone()],
        ..HttpClientConfig::default()
    };
    let (ev_tx, _ev_rx) = mpsc::channel::<JobProgressEvent>(64);
    let (_s_tx, s_rx) = watch::channel(StopSignal::Running);
    resume_job_pipeline(
        job_id.to_string(),
        Arc::clone(&store),
        paths.clone(),
        Arc::clone(&job_obj),
        http_cfg,
        TransferOptions::default(),
        s_rx,
        ev_tx,
    )
    .await
    .expect("resume legacy v6");
    let resume_elapsed = started.elapsed();
    assert!(
        resume_elapsed.as_secs_f64() < 10.0,
        "resume took too long: {resume_elapsed:?}"
    );

    let hits = cdn.path_hits_snapshot().await;
    // Intact legacy segments 0,1,3,4 must NOT be re-downloaded!
    for intact in [0, 1, 3, 4] {
        assert_eq!(
            hits.get(&format!("/hls/seg_{intact}.ts"))
                .copied()
                .unwrap_or(0),
            0,
            "intact legacy segment {intact} should pass media validation without redownload"
        );
    }
    // Zeroed legacy segment #2 MUST be caught and re-downloaded once!
    assert_eq!(
        hits.get("/hls/seg_2.ts").copied().unwrap_or(0),
        1,
        "zeroed legacy segment #2 must be re-downloaded"
    );

    let final_job = store.get_job(job_id).unwrap();
    assert!(matches!(final_job.state, JobState::Completed { .. }));
}
