use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use vela_core::types::{EngineKind, OutputContainer};
use vela_tools::error::ToolError;
use vela_tools::muxer::{mux_single_pass, MuxInput, MuxRequest};
use vela_tools::paths::ToolPaths;
use vela_tools::verifier::{verify_media_fast, VerifyExpectation};
use vela_tools::win_job::ProcessJob;
use vela_tools::ytdlp::parse_ytdlp_json;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_tools_mv_{label}_{nanos}"));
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

#[test]
fn parses_ytdlp_json_fixture_and_rejects_drm() {
    let ok_json = br#"{
        "title": "Demo Clip",
        "duration": 95.0,
        "thumbnail": "https://i.ytimg.com/vi/xyz/hqdefault.jpg",
        "formats": [
            {
                "format_id": "137",
                "url": "https://cdn.example.com/v1080.mp4",
                "protocol": "https",
                "ext": "mp4",
                "vcodec": "avc1.640028",
                "acodec": "none",
                "height": 1080,
                "tbr": 3200.0
            },
            {
                "format_id": "140",
                "url": "https://cdn.example.com/a128.m4a",
                "protocol": "https",
                "ext": "m4a",
                "vcodec": "none",
                "acodec": "mp4a.40.2",
                "tbr": 128.0
            }
        ]
    }"#;
    let resolved = parse_ytdlp_json(ok_json).expect("parse ytdlp json");
    assert_eq!(resolved.title, "Demo Clip");
    assert_eq!(resolved.engine_kind, EngineKind::NativeDirect);
    assert_eq!(resolved.container, OutputContainer::Mp4);

    let drm_json = br#"{"title": "Locked", "has_drm": true, "formats": []}"#;
    assert!(matches!(
        parse_ytdlp_json(drm_json),
        Err(ToolError::DrmProtected(_))
    ));
}

#[tokio::test]
async fn single_pass_mux_and_fast_ffprobe_verify_under_one_second() {
    let paths = ToolPaths::default_local_appdata().expect("tool paths");
    let job = ProcessJob::new().expect("job");
    let temp = TempDirGuard::new("mux_verify").expect("temp dir");
    let gen = temp.path().join("gen");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&gen).expect("gen dir");
    std::fs::create_dir_all(&work).expect("work dir");

    let mut v_segs = Vec::new();
    let mut a_segs = Vec::new();
    for i in 0..2 {
        let v_ts = gen.join(format!("v{i}.ts"));
        let st = Command::new(&paths.ffmpeg)
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=320x180:r=24:d=1",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-f",
                "mpegts",
            ])
            .arg(&v_ts)
            .status()
            .expect("run ffmpeg v");
        assert!(st.success());
        v_segs.push(v_ts);

        let a_ts = gen.join(format!("a{i}.ts"));
        let st = Command::new(&paths.ffmpeg)
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=44100:duration=1",
                "-c:a",
                "aac",
                "-f",
                "mpegts",
            ])
            .arg(&a_ts)
            .status()
            .expect("run ffmpeg a");
        assert!(st.success());
        a_segs.push(a_ts);
    }

    let final_mp4 = temp.path().join("output.mp4");
    let muxed = mux_single_pass(
        &paths.ffmpeg,
        &job,
        &MuxRequest {
            video: MuxInput::SegmentFiles {
                init_file: None,
                segments: v_segs,
            },
            audio: Some(MuxInput::SegmentFiles {
                init_file: None,
                segments: a_segs,
            }),
            subtitles: Vec::new(),
            output_path: final_mp4.clone(),
            work_dir: work,
            container: OutputContainer::Mp4,
        },
    )
    .await
    .expect("mux_single_pass");

    assert_eq!(muxed, final_mp4);
    let report = verify_media_fast(
        &paths.ffprobe,
        &job,
        &final_mp4,
        VerifyExpectation {
            expect_video: true,
            expect_audio: true,
        },
    )
    .await
    .expect("verify_media_fast");

    assert!(report.has_video);
    assert!(report.has_audio);
    assert!(report.duration_secs > 1.0);
    assert!(report.file_bytes > 0);
    assert!(report.elapsed < Duration::from_secs(1));

    // Corrupted file must fail verification
    let bad = temp.path().join("corrupt.mp4");
    std::fs::write(&bad, b"not a valid mp4").expect("write corrupt");
    assert!(verify_media_fast(
        &paths.ffprobe,
        &job,
        &bad,
        VerifyExpectation {
            expect_video: true,
            expect_audio: false,
        },
    )
    .await
    .is_err());
}
