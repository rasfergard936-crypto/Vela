#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;

use vela_core::tracks::SubtitleDeliveryMode;
use vela_core::types::{FormatProfile, OutputContainer};
use vela_core::url::SafeHttpUrl;
use vela_tools::muxer::{
    mux_single_pass, MuxInput, MuxRequest, MuxSubtitleInput, MuxTrackMetadata,
};
use vela_tools::paths::ToolPaths;
use vela_tools::win_job::ProcessJob;
use vela_tools::ytdlp_fallback::{build_fallback_download_args, YtdlpDownloadRequest};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_sub_mux_{label}_{nanos}"));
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

fn generate_sample_mp4(ffmpeg: &Path, path: &Path) {
    let status = Command::new(ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=160x120:r=24:d=2",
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
        ])
        .arg(path)
        .status()
        .expect("ffmpeg sample");
    assert!(status.success());
}

fn probe_streams_json(ffprobe: &Path, path: &Path) -> serde_json::Value {
    let out = Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type,codec_name:stream_tags=language,title",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .expect("ffprobe");
    assert!(out.status.success());
    serde_json::from_slice(&out.stdout).expect("parse ffprobe json")
}

#[tokio::test]
async fn muxes_mp4_mov_text_and_mkv_srt_with_language_metadata() {
    let paths = ToolPaths::default_local_appdata().expect("tool paths");
    let job = ProcessJob::new().expect("job");
    let temp = TempDirGuard::new("embed").expect("temp");
    let src_mp4 = temp.path().join("src.mp4");
    generate_sample_mp4(&paths.ffmpeg, &src_mp4);

    let tr_srt = temp.path().join("tr.srt");
    let en_srt = temp.path().join("en.srt");
    std::fs::write(&tr_srt, "1\n00:00:00,100 --> 00:00:01,500\nMerhaba dünya\n").expect("write tr");
    std::fs::write(&en_srt, "1\n00:00:00,100 --> 00:00:01,500\nHello world\n").expect("write en");

    let out_mp4 = temp.path().join("out.mp4");
    mux_single_pass(
        &paths.ffmpeg,
        &job,
        &MuxRequest {
            video: Some(MuxInput::SingleFile(src_mp4.clone())),
            audio: Some(MuxInput::SingleFile(src_mp4.clone())),
            subtitles: vec![
                MuxSubtitleInput {
                    path: tr_srt.clone(),
                    language_iso639_2: "tur".to_string(),
                    title: "Türkçe".to_string(),
                },
                MuxSubtitleInput {
                    path: en_srt,
                    language_iso639_2: "eng".to_string(),
                    title: "İngilizce".to_string(),
                },
            ],
            audio_metadata: Some(MuxTrackMetadata {
                language_iso639_2: "eng".to_string(),
                title: "İngilizce (Orijinal)".to_string(),
            }),
            output_path: out_mp4.clone(),
            work_dir: temp.path().join("w_mp4"),
            container: OutputContainer::Mp4,
            audio_copy_ok: false,
        },
    )
    .await
    .expect("mux mp4 with mov_text");

    let mp4_json = probe_streams_json(&paths.ffprobe, &out_mp4);
    let mp4_streams = mp4_json["streams"].as_array().expect("streams");
    let subs: Vec<_> = mp4_streams
        .iter()
        .filter(|s| s["codec_type"] == "subtitle")
        .collect();
    assert_eq!(subs.len(), 2);
    assert_eq!(subs[0]["codec_name"], "mov_text");
    assert_eq!(subs[0]["tags"]["language"], "tur");
    assert_eq!(subs[1]["tags"]["language"], "eng");

    let audio = mp4_streams
        .iter()
        .find(|s| s["codec_type"] == "audio")
        .expect("audio stream");
    assert_eq!(audio["tags"]["language"], "eng");

    let out_mkv = temp.path().join("out.mkv");
    mux_single_pass(
        &paths.ffmpeg,
        &job,
        &MuxRequest {
            video: Some(MuxInput::SingleFile(src_mp4.clone())),
            audio: Some(MuxInput::SingleFile(src_mp4)),
            subtitles: vec![MuxSubtitleInput {
                path: tr_srt,
                language_iso639_2: "tur".to_string(),
                title: "Türkçe".to_string(),
            }],
            audio_metadata: Some(MuxTrackMetadata {
                language_iso639_2: "tur".to_string(),
                title: "Türkçe (Dublaj)".to_string(),
            }),
            output_path: out_mkv.clone(),
            work_dir: temp.path().join("w_mkv"),
            container: OutputContainer::Mkv,
            audio_copy_ok: false,
        },
    )
    .await
    .expect("mux mkv with srt");

    let mkv_json = probe_streams_json(&paths.ffprobe, &out_mkv);
    let mkv_sub = mkv_json["streams"]
        .as_array()
        .expect("streams")
        .iter()
        .find(|s| s["codec_type"] == "subtitle")
        .expect("mkv subtitle");
    assert_eq!(mkv_sub["codec_name"], "subrip");
    assert_eq!(mkv_sub["tags"]["language"], "tur");
}

#[test]
fn fallback_download_args_include_height_language_and_subtitles() {
    let req = YtdlpDownloadRequest {
        source_url: SafeHttpUrl::parse("https://example.com/v").unwrap(),
        work_dir: PathBuf::from(r"C:\Temp\w"),
        ffmpeg_path: PathBuf::from(r"C:\Tools\ffmpeg.exe"),
        format_profile: FormatProfile::Mp4Universal,
        max_bandwidth_bps: None,
        quality_max_height: Some(720),
        audio_language: Some("en".to_string()),
        audio_prefer_original: true,
        subtitle_langs: vec!["tr".to_string(), "en".to_string()],
        include_auto_subs: true,
        subtitle_delivery: SubtitleDeliveryMode::Both,
    };
    let args = build_fallback_download_args(&req, &[]);
    let fmt_idx = args.iter().position(|a| a == "-f").expect("-f");
    assert!(args[fmt_idx + 1].contains("[height<=720]"));
    assert!(args[fmt_idx + 1].contains("[language^=en]"));
    assert!(args.iter().any(|a| a == "--write-subs"));
    assert!(args.iter().any(|a| a == "--write-auto-subs"));
    let sub_idx = args
        .iter()
        .position(|a| a == "--sub-langs")
        .expect("--sub-langs");
    assert_eq!(args[sub_idx + 1], "tr,en");
    assert!(args.iter().any(|a| a == "--convert-subs"));
    assert!(args.iter().any(|a| a == "--embed-subs"));
}
