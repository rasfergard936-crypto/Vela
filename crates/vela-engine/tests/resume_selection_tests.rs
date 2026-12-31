#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use vela_core::media_types::{PersistedJobSelection, SelectedStreamPlan};
use vela_core::state::JobState;
use vela_core::subtitle::SubtitleSourcePlan;
use vela_core::tracks::{
    AudioLanguagePreference, AudioTrackMetadata, MediaPreferences, MediaSelection,
    SubtitleDeliveryMode,
};
use vela_core::types::{EngineKind, FormatProfile, OutputContainer, SegmentState, TransferOptions};
use vela_core::url::SafeHttpUrl;
use vela_core::StreamKind;
use vela_engine::bridge_resolver::BridgeResolveInput;
use vela_engine::catalog_resolver::resolve_bridge_catalog;
use vela_engine::http_client::HttpClientConfig;
use vela_engine::pipeline::{resume_job_pipeline, JobProgressEvent};
use vela_engine::rate_control::StopSignal;
use vela_store::models::{JobStreamRecord, NewJobRecord, SegmentRecord};
use vela_store::Store;
use vela_tools::paths::ToolPaths;
use vela_tools::win_job::ProcessJob;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_resume_sel_{label}_{nanos}"));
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

fn gen_ts(ffmpeg: &Path, path: &Path, size: &str, freq: u32) {
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error"]);
    if freq == 0 {
        cmd.args([
            "-f",
            "lavfi",
            "-i",
            &format!("color=c=blue:s={size}:r=24:d=2"),
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
        ]);
    } else {
        cmd.args([
            "-f",
            "lavfi",
            "-i",
            &format!("sine=frequency={freq}:sample_rate=44100:duration=2"),
            "-c:a",
            "aac",
        ]);
    }
    assert!(cmd
        .args(["-f", "mpegts"])
        .arg(path)
        .status()
        .unwrap()
        .success());
}

#[tokio::test]
async fn resolve_bridge_catalog_preserves_inline_dash_xml_across_selection_changes() {
    let mpd = r#"<?xml version="1.0"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT4S">
  <Period>
    <AdaptationSet contentType="video" mimeType="video/mp4">
      <Representation id="v1080" bandwidth="4000000" width="1920" height="1080" codecs="avc1.640028">
        <BaseURL>v1080.mp4</BaseURL>
      </Representation>
      <Representation id="v720" bandwidth="2000000" width="1280" height="720" codecs="avc1.4d401f">
        <BaseURL>v720.mp4</BaseURL>
      </Representation>
    </AdaptationSet>
    <AdaptationSet contentType="audio" mimeType="audio/mp4" lang="en">
      <Role schemeIdUri="urn:mpeg:dash:role:2011" value="main"/>
      <Representation id="a_en" bandwidth="128000" codecs="mp4a.40.2"><BaseURL>a_en.m4a</BaseURL></Representation>
    </AdaptationSet>
    <AdaptationSet contentType="audio" mimeType="audio/mp4" lang="tr">
      <Role schemeIdUri="urn:mpeg:dash:role:2011" value="dub"/>
      <Representation id="a_tr" bandwidth="128000" codecs="mp4a.40.2"><BaseURL>a_tr.m4a</BaseURL></Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;
    let paths = ToolPaths::default_data_dir().expect("tool paths");
    let pjob = ProcessJob::new().expect("process job");
    let prefs = MediaPreferences::default();

    let bundle = resolve_bridge_catalog(
        BridgeResolveInput {
            source_url: "blob:https://player.example/1234-5678".to_string(),
            base_url: Some("https://cdn.example.com/video/manifest.mpd".to_string()),
            title: Some("Blob DASH".to_string()),
            headers: vec![("Referer".to_string(), "https://player.example/".to_string())],
            manifest_body: Some(mpd.to_string()),
            is_drm: false,
            drm_reason: None,
            subtitles: Vec::new(),
        },
        &paths,
        &pjob,
        HttpClientConfig::default(),
        FormatProfile::Mp4Universal,
        &prefs,
    )
    .await
    .expect("resolve inline dash");

    assert!(matches!(
        bundle.media.plan,
        SelectedStreamPlan::InlineDashManifest { .. }
    ));

    let updated = bundle
        .catalog
        .build_resolved_media(
            &MediaSelection {
                format_profile: FormatProfile::Mp4Universal,
                quality_id: Some("dash_v:v720".to_string()),
                audio_track_id: Some("dash_a:a_tr".to_string()),
                subtitle_ids: Vec::new(),
                subtitle_delivery: SubtitleDeliveryMode::Embed,
            },
            &prefs,
        )
        .expect("rebuild selection");

    match updated.plan {
        SelectedStreamPlan::InlineDashManifest {
            base_url,
            raw_xml,
            video_track_id,
            audio_track_id,
            ..
        } => {
            assert_eq!(
                base_url.as_str(),
                "https://cdn.example.com/video/manifest.mpd"
            );
            assert_eq!(raw_xml, mpd);
            assert_eq!(video_track_id.as_deref(), Some("v720"));
            assert_eq!(audio_track_id.as_deref(), Some("a_tr"));
        }
        other => panic!("expected InlineDashManifest after reselection, got {other:?}"),
    }
}

#[tokio::test]
async fn checkpointed_resume_preserves_subtitles_audio_meta_and_mkv_container() {
    let paths = ToolPaths::default_data_dir().expect("tool paths");
    let temp = TempDirGuard::new("ckpt_subs").expect("temp");
    let gen = temp.path().join("gen");
    let out_dir = temp.path().join("out");
    std::fs::create_dir_all(&gen).unwrap();
    std::fs::create_dir_all(&out_dir).unwrap();

    let v720 = gen.join("v720.ts");
    let a_tr = gen.join("a_tr.ts");
    gen_ts(&paths.ffmpeg, &v720, "1280x720", 0);
    gen_ts(&paths.ffmpeg, &a_tr, "", 660);
    let v_bytes = std::fs::read(&v720).unwrap();
    let a_bytes = std::fs::read(&a_tr).unwrap();
    let sub_vtt = "WEBVTT\n\n00:00.100 --> 00:01.800\nDevam Edilen Altyazı\n";

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://127.0.0.1:{}", addr.port());
    let a_srv = a_bytes.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let ab = a_srv.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (ct, body): (&str, Vec<u8>) = match path {
                    "/sub_tr.vtt" => ("text/vtt", sub_vtt.as_bytes().to_vec()),
                    "/a_tr_1.ts" => ("video/mp2t", ab),
                    _ => {
                        let _ = sock
                            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                        return;
                    }
                };
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            });
        }
    });

    let job_id = "j-ckpt-sel";
    let work_dir = out_dir.join(format!(".vela_tmp_{job_id}"));
    let v_dir = work_dir.join("video");
    let a_dir = work_dir.join("audio");
    std::fs::create_dir_all(&v_dir).unwrap();
    std::fs::create_dir_all(&a_dir).unwrap();
    std::fs::write(v_dir.join("seg_000000.ts"), &v_bytes).unwrap();

    let persisted = PersistedJobSelection {
        selection: Some(MediaSelection {
            format_profile: FormatProfile::Mp4Universal,
            quality_id: Some("h:720".to_string()),
            audio_track_id: Some("hls_a:1".to_string()),
            subtitle_ids: vec!["hls_s:0".to_string()],
            subtitle_delivery: SubtitleDeliveryMode::Both,
        }),
        audio_preference: AudioLanguagePreference::Turkish,
        audio_meta: Some(AudioTrackMetadata {
            language_iso639_2: "tur".to_string(),
            label: "Türkçe (Dublaj)".to_string(),
        }),
        subtitles: vec![SubtitleSourcePlan::DirectUrl {
            url: SafeHttpUrl::parse(&format!("{base}/sub_tr.vtt")).unwrap(),
            headers: Vec::new(),
            ext: "vtt".to_string(),
            language: "tr".to_string(),
            iso639_2: "tur".to_string(),
            label: "Türkçe".to_string(),
        }],
        subtitle_delivery: SubtitleDeliveryMode::Both,
        container: Some(OutputContainer::Mkv),
        requires_recapture_before_checkpoint: false,
    };
    let sel_json = serde_json::to_string(&persisted).unwrap();

    let store = Arc::new(Store::open(&temp.path().join("sel.db")).unwrap());
    let src_url = format!("{base}/master.m3u8");
    store
        .insert_job_with_selection(
            &NewJobRecord {
                id: job_id.to_string(),
                source_url: src_url.clone(),
                title: "Resumed MKV Sub".to_string(),
                thumbnail_url: None,
                output_dir: out_dir.to_string_lossy().into_owned(),
                format_profile: FormatProfile::Mp4Universal,
                quality_target: "720p".to_string(),
                engine_kind: EngineKind::NativeHls,
                duration_sec: Some(2.0),
            },
            Some(&sel_json),
        )
        .unwrap();
    store
        .update_job_state(
            job_id,
            &JobState::Paused,
            (v_bytes.len() + a_bytes.len()) as u64,
            v_bytes.len() as u64,
            50.0,
        )
        .unwrap();

    let parsed = SafeHttpUrl::parse(&src_url).unwrap();
    let meta = r#"{"mode":"hls","headers":[],"init_url":null,"init_byte_range":null,"init_file_name":null,"direct_output_file":null,"direct_total_bytes":null,"source_is_aac":false,"has_discontinuity":false}"#;
    store
        .insert_stream(&JobStreamRecord {
            id: format!("{job_id}:video"),
            job_id: job_id.to_string(),
            kind: StreamKind::Video,
            base_url: parsed.clone(),
            request_origin: parsed.origin(),
            headers_json: meta.to_string(),
            total_segments: 1,
            done_segments: 1,
            bytes_done: v_bytes.len() as u64,
            temp_dir: v_dir.to_string_lossy().into_owned(),
        })
        .unwrap();
    store
        .insert_segments_batch(&[SegmentRecord {
            stream_id: format!("{job_id}:video"),
            seq_index: 0,
            url: format!("{base}/v720_0.ts"),
            byte_range: None,
            key_uri: None,
            iv_hex: None,
            expected_bytes: Some(v_bytes.len() as u64),
            actual_bytes: v_bytes.len() as u64,
            file_name: "seg_000000.ts".to_string(),
            state: SegmentState::Done,
            retries: 0,
            sha256_hex: None,
            duration_secs: Some(2.0),
            discontinuity: false,
        }])
        .unwrap();
    store
        .insert_stream(&JobStreamRecord {
            id: format!("{job_id}:audio"),
            job_id: job_id.to_string(),
            kind: StreamKind::Audio,
            base_url: parsed.clone(),
            request_origin: parsed.origin(),
            headers_json: meta.to_string(),
            total_segments: 1,
            done_segments: 0,
            bytes_done: 0,
            temp_dir: a_dir.to_string_lossy().into_owned(),
        })
        .unwrap();
    store
        .insert_segments_batch(&[SegmentRecord {
            stream_id: format!("{job_id}:audio"),
            seq_index: 0,
            url: format!("{base}/a_tr_1.ts"),
            byte_range: None,
            key_uri: None,
            iv_hex: None,
            expected_bytes: Some(a_bytes.len() as u64),
            actual_bytes: 0,
            file_name: "seg_000000.ts".to_string(),
            state: SegmentState::Pending,
            retries: 0,
            sha256_hex: None,
            duration_secs: Some(2.0),
            discontinuity: false,
        }])
        .unwrap();

    let (ev_tx, _ev_rx) = mpsc::channel::<JobProgressEvent>(64);
    let (_stop_tx, stop_rx) = watch::channel(StopSignal::Running);
    resume_job_pipeline(
        job_id.to_string(),
        Arc::clone(&store),
        paths.clone(),
        Arc::new(ProcessJob::new().unwrap()),
        HttpClientConfig::default(),
        TransferOptions::default(),
        stop_rx,
        ev_tx,
    )
    .await
    .unwrap();

    let done = store.get_job(job_id).unwrap();
    let JobState::Completed { output_path, .. } = done.state else {
        panic!("expected Completed, got {:?}", done.state);
    };
    assert_eq!(
        output_path.extension().and_then(|e| e.to_str()),
        Some("mkv")
    );

    let probe = Command::new(&paths.ffprobe)
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type:stream_tags=language",
            "-of",
            "json",
        ])
        .arg(&output_path)
        .output()
        .unwrap();
    assert!(probe.status.success());
    let json: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
    let streams = json["streams"].as_array().unwrap();
    let audio = streams.iter().find(|s| s["codec_type"] == "audio").unwrap();
    assert_eq!(audio["tags"]["language"], "tur");
    let sub = streams
        .iter()
        .find(|s| s["codec_type"] == "subtitle")
        .expect("embedded subtitle must survive resume");
    assert_eq!(sub["tags"]["language"], "tur");

    let sidecar = out_dir.join(format!(
        "{}.tr.srt",
        output_path.file_stem().unwrap().to_string_lossy()
    ));
    let srt_text = std::fs::read_to_string(&sidecar).expect("sidecar .srt must survive resume");
    assert!(srt_text.contains("Devam Edilen Altyazı"));
}

#[tokio::test]
async fn uncheckpointed_retry_and_url_refresh_preserve_selected_quality_and_audio() {
    let paths = ToolPaths::default_data_dir().expect("tool paths");
    let temp = TempDirGuard::new("retry_refresh_sel").expect("temp");
    let gen = temp.path().join("gen");
    let out_dir = temp.path().join("out");
    std::fs::create_dir_all(&gen).unwrap();
    std::fs::create_dir_all(&out_dir).unwrap();

    let v720 = gen.join("v720.ts");
    let v1080 = gen.join("v1080.ts");
    let a_en = gen.join("a_en.ts");
    let a_tr = gen.join("a_tr.ts");
    gen_ts(&paths.ffmpeg, &v720, "1280x720", 0);
    gen_ts(&paths.ffmpeg, &v1080, "1920x1080", 0);
    gen_ts(&paths.ffmpeg, &a_en, "", 440);
    gen_ts(&paths.ffmpeg, &a_tr, "", 880);
    let v720_b = std::fs::read(&v720).unwrap();
    let v1080_b = std::fs::read(&v1080).unwrap();
    let a_en_b = std::fs::read(&a_en).unwrap();
    let a_tr_b = std::fs::read(&a_tr).unwrap();

    let master_m3u8 = "\
#EXTM3U
#EXT-X-VERSION:4
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,URI=\"a_en.m3u8\"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"Turkish Dub\",LANGUAGE=\"tr\",DEFAULT=NO,URI=\"a_tr.m3u8\"
#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"s\",NAME=\"Turkish\",LANGUAGE=\"tr\",DEFAULT=NO,FORCED=NO,URI=\"sub_tr.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=4000000,RESOLUTION=1920x1080,CODECS=\"avc1.640028,mp4a.40.2\",AUDIO=\"a\",SUBTITLES=\"s\"
v1080.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=2000000,RESOLUTION=1280x720,CODECS=\"avc1.4d401f,mp4a.40.2\",AUDIO=\"a\",SUBTITLES=\"s\"
v720.m3u8
";
    let v720_m3u8 = "#EXTM3U\n#EXT-X-TARGETDURATION:3\n#EXTINF:2.0,\nv720.ts\n#EXT-X-ENDLIST\n";
    let v1080_m3u8 = "#EXTM3U\n#EXT-X-TARGETDURATION:3\n#EXTINF:2.0,\nv1080.ts\n#EXT-X-ENDLIST\n";
    let a_en_m3u8 = "#EXTM3U\n#EXT-X-TARGETDURATION:3\n#EXTINF:2.0,\na_en.ts\n#EXT-X-ENDLIST\n";
    let a_tr_m3u8 = "#EXTM3U\n#EXT-X-TARGETDURATION:3\n#EXTINF:2.0,\na_tr.ts\n#EXT-X-ENDLIST\n";
    let sub_tr_m3u8 =
        "#EXTM3U\n#EXT-X-TARGETDURATION:3\n#EXTINF:2.0,\nsub_tr.vtt\n#EXT-X-ENDLIST\n";
    let sub_tr_vtt = "WEBVTT\n\n00:00.200 --> 00:01.800\nSecili Retry Altyazisi\n";

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://127.0.0.1:{}", addr.port());
    let (v7s, v10s, aes, ats) = (
        v720_b.clone(),
        v1080_b.clone(),
        a_en_b.clone(),
        a_tr_b.clone(),
    );
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let (v7, v10, ae, at) = (v7s.clone(), v10s.clone(), aes.clone(), ats.clone());
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (status, ct, body): (u16, &str, Vec<u8>) = match path {
                    "/master.m3u8" => (
                        200,
                        "application/vnd.apple.mpegurl",
                        master_m3u8.as_bytes().to_vec(),
                    ),
                    "/v720.m3u8" => (
                        200,
                        "application/vnd.apple.mpegurl",
                        v720_m3u8.as_bytes().to_vec(),
                    ),
                    "/v1080.m3u8" => (
                        200,
                        "application/vnd.apple.mpegurl",
                        v1080_m3u8.as_bytes().to_vec(),
                    ),
                    "/a_en.m3u8" => (
                        200,
                        "application/vnd.apple.mpegurl",
                        a_en_m3u8.as_bytes().to_vec(),
                    ),
                    "/a_tr.m3u8" => (
                        200,
                        "application/vnd.apple.mpegurl",
                        a_tr_m3u8.as_bytes().to_vec(),
                    ),
                    "/sub_tr.m3u8" => (
                        200,
                        "application/vnd.apple.mpegurl",
                        sub_tr_m3u8.as_bytes().to_vec(),
                    ),
                    "/sub_tr.vtt" => (200, "text/vtt", sub_tr_vtt.as_bytes().to_vec()),
                    "/v720.ts" => (200, "video/mp2t", v7),
                    "/v1080.ts" => (200, "video/mp2t", v10),
                    "/a_en.ts" => (200, "video/mp2t", ae),
                    "/a_tr.ts" => (200, "video/mp2t", at),
                    _ => (403, "text/plain", b"expired".to_vec()),
                };
                let reason = if status == 200 { "OK" } else { "Forbidden" };
                let hdr = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            });
        }
    });

    let store = Arc::new(Store::open(&temp.path().join("rr.db")).unwrap());
    let pjob = Arc::new(ProcessJob::new().unwrap());
    let master_url = format!("{base}/master.m3u8");
    let persisted = PersistedJobSelection {
        selection: Some(MediaSelection {
            format_profile: FormatProfile::Mp4Universal,
            quality_id: Some("h:720".to_string()),
            audio_track_id: Some("hls_a:1".to_string()),
            subtitle_ids: vec!["hls_s:0".to_string()],
            subtitle_delivery: SubtitleDeliveryMode::Both,
        }),
        audio_preference: AudioLanguagePreference::Turkish,
        audio_meta: Some(AudioTrackMetadata {
            language_iso639_2: "tur".to_string(),
            label: "Türkçe (Dublaj)".to_string(),
        }),
        subtitles: Vec::new(),
        subtitle_delivery: SubtitleDeliveryMode::Both,
        container: Some(OutputContainer::Mp4),
        requires_recapture_before_checkpoint: false,
    };
    let sel_json = serde_json::to_string(&persisted).unwrap();

    // Case 1: uncheckpointed retry (no job_streams rows)
    store
        .insert_job_with_selection(
            &NewJobRecord {
                id: "j-unckpt".to_string(),
                source_url: master_url.clone(),
                title: "Uncheckpointed Retry".to_string(),
                thumbnail_url: None,
                output_dir: out_dir.to_string_lossy().into_owned(),
                format_profile: FormatProfile::Mp4Universal,
                quality_target: "720p".to_string(),
                engine_kind: EngineKind::NativeHls,
                duration_sec: Some(2.0),
            },
            Some(&sel_json),
        )
        .unwrap();
    store
        .update_job_state(
            "j-unckpt",
            &JobState::Failed {
                code: vela_core::error::ErrorCode::NetworkFailed,
                user_message: "net".to_string(),
            },
            0,
            0,
            0.0,
        )
        .unwrap();

    let (ev_tx, _ev_rx) = mpsc::channel::<JobProgressEvent>(64);
    let (_stop_tx, stop_rx) = watch::channel(StopSignal::Running);
    resume_job_pipeline(
        "j-unckpt".to_string(),
        Arc::clone(&store),
        paths.clone(),
        Arc::clone(&pjob),
        HttpClientConfig::default(),
        TransferOptions::default(),
        stop_rx,
        ev_tx,
    )
    .await
    .unwrap();

    let done1 = store.get_job("j-unckpt").unwrap();
    let JobState::Completed {
        output_path: p1, ..
    } = done1.state
    else {
        panic!("expected Completed for j-unckpt, got {:?}", done1.state);
    };
    let probe1 = Command::new(&paths.ffprobe)
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type,height:stream_tags=language",
            "-of",
            "json",
        ])
        .arg(&p1)
        .output()
        .unwrap();
    let json1: serde_json::Value = serde_json::from_slice(&probe1.stdout).unwrap();
    let s1 = json1["streams"].as_array().unwrap();
    assert_eq!(
        s1.iter().find(|s| s["codec_type"] == "video").unwrap()["height"],
        720
    );
    assert_eq!(
        s1.iter().find(|s| s["codec_type"] == "audio").unwrap()["tags"]["language"],
        "tur"
    );
    assert!(s1.iter().any(|s| s["codec_type"] == "subtitle"));

    // Case 2: URL refresh on 403 must refresh 720p + TR audio (not default 1080p + EN)
    let job_id = "j-refresh-sel";
    let work_dir = out_dir.join(format!(".vela_tmp_{job_id}"));
    let v_dir = work_dir.join("video");
    let a_dir = work_dir.join("audio");
    std::fs::create_dir_all(&v_dir).unwrap();
    std::fs::create_dir_all(&a_dir).unwrap();
    let parsed = SafeHttpUrl::parse(&master_url).unwrap();
    let meta = r#"{"mode":"hls","headers":[],"init_url":null,"init_byte_range":null,"init_file_name":null,"direct_output_file":null,"direct_total_bytes":null,"source_is_aac":false,"has_discontinuity":false}"#;
    store
        .insert_job_with_selection(
            &NewJobRecord {
                id: job_id.to_string(),
                source_url: master_url.clone(),
                title: "Refresh Selected".to_string(),
                thumbnail_url: None,
                output_dir: out_dir.to_string_lossy().into_owned(),
                format_profile: FormatProfile::Mp4Universal,
                quality_target: "720p".to_string(),
                engine_kind: EngineKind::NativeHls,
                duration_sec: Some(2.0),
            },
            Some(&sel_json),
        )
        .unwrap();
    store
        .update_job_state(job_id, &JobState::Paused, 0, 0, 0.0)
        .unwrap();
    store
        .insert_stream(&JobStreamRecord {
            id: format!("{job_id}:video"),
            job_id: job_id.to_string(),
            kind: StreamKind::Video,
            base_url: parsed.clone(),
            request_origin: parsed.origin(),
            headers_json: meta.to_string(),
            total_segments: 1,
            done_segments: 0,
            bytes_done: 0,
            temp_dir: v_dir.to_string_lossy().into_owned(),
        })
        .unwrap();
    store
        .insert_segments_batch(&[SegmentRecord {
            stream_id: format!("{job_id}:video"),
            seq_index: 0,
            url: format!("{base}/expired_v720.ts"),
            byte_range: None,
            key_uri: None,
            iv_hex: None,
            expected_bytes: None,
            actual_bytes: 0,
            file_name: "seg_000000.ts".to_string(),
            state: SegmentState::Pending,
            retries: 0,
            sha256_hex: None,
            duration_secs: Some(2.0),
            discontinuity: false,
        }])
        .unwrap();
    store
        .insert_stream(&JobStreamRecord {
            id: format!("{job_id}:audio"),
            job_id: job_id.to_string(),
            kind: StreamKind::Audio,
            base_url: parsed.clone(),
            request_origin: parsed.origin(),
            headers_json: meta.to_string(),
            total_segments: 1,
            done_segments: 0,
            bytes_done: 0,
            temp_dir: a_dir.to_string_lossy().into_owned(),
        })
        .unwrap();
    store
        .insert_segments_batch(&[SegmentRecord {
            stream_id: format!("{job_id}:audio"),
            seq_index: 0,
            url: format!("{base}/expired_a_tr.ts"),
            byte_range: None,
            key_uri: None,
            iv_hex: None,
            expected_bytes: None,
            actual_bytes: 0,
            file_name: "seg_000000.ts".to_string(),
            state: SegmentState::Pending,
            retries: 0,
            sha256_hex: None,
            duration_secs: Some(2.0),
            discontinuity: false,
        }])
        .unwrap();

    let (ev_tx2, _ev_rx2) = mpsc::channel::<JobProgressEvent>(64);
    let (_stop_tx2, stop_rx2) = watch::channel(StopSignal::Running);
    resume_job_pipeline(
        job_id.to_string(),
        Arc::clone(&store),
        paths.clone(),
        pjob,
        HttpClientConfig::default(),
        TransferOptions::default(),
        stop_rx2,
        ev_tx2,
    )
    .await
    .unwrap();

    let done2 = store.get_job(job_id).unwrap();
    let JobState::Completed {
        output_path: p2, ..
    } = done2.state
    else {
        panic!(
            "expected Completed for j-refresh-sel, got {:?}",
            done2.state
        );
    };
    let probe2 = Command::new(&paths.ffprobe)
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type,height:stream_tags=language",
            "-of",
            "json",
        ])
        .arg(&p2)
        .output()
        .unwrap();
    let json2: serde_json::Value = serde_json::from_slice(&probe2.stdout).unwrap();
    let s2 = json2["streams"].as_array().unwrap();
    assert_eq!(
        s2.iter().find(|s| s["codec_type"] == "video").unwrap()["height"],
        720
    );
    assert_eq!(
        s2.iter().find(|s| s["codec_type"] == "audio").unwrap()["tags"]["language"],
        "tur"
    );
}
