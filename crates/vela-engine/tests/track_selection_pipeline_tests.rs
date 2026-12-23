#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use vela_core::state::JobState;
use vela_core::tracks::{AudioLanguagePreference, MediaPreferences, SubtitleDeliveryMode};
use vela_core::types::{EngineKind, FormatProfile, TransferOptions};
use vela_core::url::SafeHttpUrl;
use vela_engine::catalog_resolver::resolve_media_catalog;
use vela_engine::http_client::HttpClientConfig;
use vela_engine::pipeline::{execute_job_pipeline, JobProgressEvent, PipelineContext};
use vela_engine::rate_control::StopSignal;
use vela_store::models::NewJobRecord;
use vela_store::Store;
use vela_tools::paths::ToolPaths;
use vela_tools::win_job::ProcessJob;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_track_sel_{label}_{nanos}"));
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
async fn hls_master_selects_quality_original_audio_and_embeds_plus_sidecar_subtitle() {
    let paths = ToolPaths::default_local_appdata().expect("tool paths");
    let temp = TempDirGuard::new("hls_full").expect("temp");
    let gen = temp.path().join("gen");
    let out_dir = temp.path().join("out");
    std::fs::create_dir_all(&gen).expect("gen");
    std::fs::create_dir_all(&out_dir).expect("out");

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
    let sub_tr_vtt = "WEBVTT\n\n00:00.200 --> 00:01.800\n<c>Merhaba</c> Vela\n";

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let v7 = v720_b.clone();
            let v10 = v1080_b.clone();
            let ae = a_en_b.clone();
            let at = a_tr_b.clone();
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
                    "/master.m3u8" => (
                        "application/vnd.apple.mpegurl",
                        master_m3u8.as_bytes().to_vec(),
                    ),
                    "/v720.m3u8" => (
                        "application/vnd.apple.mpegurl",
                        v720_m3u8.as_bytes().to_vec(),
                    ),
                    "/v1080.m3u8" => (
                        "application/vnd.apple.mpegurl",
                        v1080_m3u8.as_bytes().to_vec(),
                    ),
                    "/a_en.m3u8" => (
                        "application/vnd.apple.mpegurl",
                        a_en_m3u8.as_bytes().to_vec(),
                    ),
                    "/a_tr.m3u8" => (
                        "application/vnd.apple.mpegurl",
                        a_tr_m3u8.as_bytes().to_vec(),
                    ),
                    "/sub_tr.m3u8" => (
                        "application/vnd.apple.mpegurl",
                        sub_tr_m3u8.as_bytes().to_vec(),
                    ),
                    "/sub_tr.vtt" => ("text/vtt", sub_tr_vtt.as_bytes().to_vec()),
                    "/v720.ts" => ("video/mp2t", v7),
                    "/v1080.ts" => ("video/mp2t", v10),
                    "/a_en.ts" => ("video/mp2t", ae),
                    "/a_tr.ts" => ("video/mp2t", at),
                    _ => {
                        let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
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

    let master_url =
        SafeHttpUrl::parse(&format!("http://127.0.0.1:{}/master.m3u8", addr.port())).unwrap();
    let prefs = MediaPreferences {
        audio_preference: AudioLanguagePreference::Original,
        default_subtitle_lang: Some("tr".to_string()),
        subtitle_delivery: SubtitleDeliveryMode::Both,
    };
    let bundle = resolve_media_catalog(
        &master_url,
        &paths,
        &ProcessJob::new().unwrap(),
        HttpClientConfig::default(),
        FormatProfile::Mp4Universal,
        &prefs,
    )
    .await
    .expect("resolve catalog");

    let opts = bundle.catalog.options(FormatProfile::Mp4Universal);
    assert_eq!(opts.qualities.len(), 2);
    assert_eq!(opts.audio_tracks.len(), 2);
    assert_eq!(opts.subtitles.len(), 1);
    assert_eq!(bundle.selection.audio_track_id.as_deref(), Some("hls_a:0"));
    assert_eq!(bundle.selection.subtitle_ids, vec!["hls_s:0"]);

    let mut sel = bundle.selection.clone();
    sel.quality_id = Some("h:720".to_string());
    let media = bundle.catalog.build_resolved_media(&sel, &prefs).unwrap();
    assert_eq!(media.quality_label, "720p");

    let store = Arc::new(Store::open(&temp.path().join("t.db")).unwrap());
    store
        .insert_job(&NewJobRecord {
            id: "j-hls-sel".to_string(),
            source_url: master_url.as_str().to_string(),
            title: media.title.clone(),
            thumbnail_url: None,
            output_dir: out_dir.to_string_lossy().into_owned(),
            format_profile: FormatProfile::Mp4Universal,
            quality_target: media.quality_label.clone(),
            engine_kind: EngineKind::NativeHls,
            duration_sec: None,
        })
        .unwrap();
    let (ev_tx, _ev_rx) = mpsc::channel::<JobProgressEvent>(64);
    let (_stop_tx, stop_rx) = watch::channel(StopSignal::Running);
    execute_job_pipeline(
        PipelineContext {
            job_id: "j-hls-sel".to_string(),
            media,
            output_dir: out_dir.clone(),
            store: Arc::clone(&store),
            tools: paths.clone(),
            process_job: Arc::new(ProcessJob::new().unwrap()),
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

    let done = store.get_job("j-hls-sel").unwrap();
    let JobState::Completed { output_path, .. } = done.state else {
        panic!("expected Completed, got {:?}", done.state);
    };
    let probe = Command::new(&paths.ffprobe)
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type,codec_name,height:stream_tags=language",
            "-of",
            "json",
        ])
        .arg(&output_path)
        .output()
        .unwrap();
    assert!(probe.status.success());
    let json: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
    let streams = json["streams"].as_array().unwrap();
    let video = streams.iter().find(|s| s["codec_type"] == "video").unwrap();
    assert_eq!(video["height"], 720);
    let audio = streams.iter().find(|s| s["codec_type"] == "audio").unwrap();
    assert_eq!(audio["tags"]["language"], "eng");
    let sub = streams
        .iter()
        .find(|s| s["codec_type"] == "subtitle")
        .unwrap();
    assert_eq!(sub["codec_name"], "mov_text");
    assert_eq!(sub["tags"]["language"], "tur");

    let sidecar = out_dir.join(format!(
        "{}.tr.srt",
        output_path.file_stem().unwrap().to_string_lossy()
    ));
    let srt_text = std::fs::read_to_string(&sidecar).expect("sidecar .srt must exist");
    assert!(srt_text.contains("Merhaba Vela"));
}
