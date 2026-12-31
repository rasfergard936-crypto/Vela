#![allow(clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use vela_tools::error::ToolError;
use vela_tools::paths::ToolPaths;
use vela_tools::verifier::{verify_media_fast, VerifyExpectation};
use vela_tools::win_job::ProcessJob;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_verifier_{label}_{nanos}"));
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

fn generate_av(ffmpeg: &Path, out: &Path, video_secs: u32, audio_secs: u32) {
    let v_input = format!("color=c=black:s=96x54:r=10:d={video_secs}");
    let a_input = format!("sine=frequency=440:sample_rate=44100:duration={audio_secs}");
    let status = Command::new(ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            &v_input,
            "-f",
            "lavfi",
            "-i",
            &a_input,
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
        ])
        .arg(out)
        .status()
        .expect("generate av");
    assert!(status.success(), "ffmpeg av gen failed");
}

#[tokio::test]
async fn verify_rejects_twenty_second_av_duration_mismatch() {
    let ToolPaths {
        ffmpeg, ffprobe, ..
    } = ToolPaths::default_data_dir().expect("tools");
    let job = ProcessJob::new().expect("job");
    let temp = TempDirGuard::new("av_mismatch").expect("temp");
    let file = temp.path().join("mismatch.mp4");
    generate_av(&ffmpeg, &file, 22, 2);

    let err = verify_media_fast(
        &ffprobe,
        &job,
        &file,
        VerifyExpectation {
            expect_video: true,
            expect_audio: true,
            expected_duration_secs: None,
        },
    )
    .await
    .expect_err("20s A/V mismatch must fail verification");
    assert!(
        matches!(err, ToolError::VerificationFailed(_)),
        "unexpected error: {err:?}"
    );
}

#[tokio::test]
async fn verify_rejects_expected_duration_deviation_of_fifty_seconds() {
    let ToolPaths {
        ffmpeg, ffprobe, ..
    } = ToolPaths::default_data_dir().expect("tools");
    let job = ProcessJob::new().expect("job");
    let temp = TempDirGuard::new("duration_drift").expect("temp");
    let file = temp.path().join("short.mp4");
    generate_av(&ffmpeg, &file, 2, 2);

    let ok = verify_media_fast(
        &ffprobe,
        &job,
        &file,
        VerifyExpectation {
            expect_video: true,
            expect_audio: true,
            expected_duration_secs: None,
        },
    )
    .await
    .expect("unexpected duration is fine when expectation is absent");
    assert!(ok.video_duration_secs.is_some());
    assert!(ok.audio_duration_secs.is_some());

    let err = verify_media_fast(
        &ffprobe,
        &job,
        &file,
        VerifyExpectation {
            expect_video: true,
            expect_audio: true,
            expected_duration_secs: Some(52.0),
        },
    )
    .await
    .expect_err("50s expected-duration deviation must fail verification");
    assert!(
        matches!(err, ToolError::VerificationFailed(_)),
        "unexpected error: {err:?}"
    );
}

#[tokio::test]
async fn verify_ignores_attached_pic_cover_art_stream() {
    let ToolPaths {
        ffmpeg, ffprobe, ..
    } = ToolPaths::default_data_dir().expect("tools");
    let job = ProcessJob::new().expect("job");
    let temp = TempDirGuard::new("attached_pic").expect("temp");
    let file = temp.path().join("audio_with_cover.mp4");
    let cover = temp.path().join("cover.jpg");

    let gen_cover = Command::new(&ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=red:s=64x64:d=1",
            "-frames:v",
            "1",
        ])
        .arg(&cover)
        .status()
        .expect("generate cover");
    assert!(gen_cover.success(), "ffmpeg cover gen failed");

    let status = Command::new(&ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100:duration=12",
            "-i",
        ])
        .arg(&cover)
        .args([
            "-map",
            "0:a:0",
            "-map",
            "1:v:0",
            "-c:a",
            "aac",
            "-c:v",
            "copy",
            "-disposition:v:0",
            "attached_pic",
        ])
        .arg(&file)
        .status()
        .expect("generate audio with cover");
    assert!(status.success(), "ffmpeg audio+cover gen failed");

    let report = verify_media_fast(
        &ffprobe,
        &job,
        &file,
        VerifyExpectation {
            expect_video: false,
            expect_audio: true,
            expected_duration_secs: Some(12.0),
        },
    )
    .await
    .expect("audio with attached_pic must pass verification");
    assert!(
        !report.has_video,
        "cover art must not count as video stream"
    );
    assert!(report.has_audio);
}

#[tokio::test]
async fn packet_probe_distinguishes_complete_and_truncated_faststart_mp4() {
    use vela_tools::verifier::check_mp4_packets;
    let paths = ToolPaths::default_data_dir().expect("tools");
    let job = ProcessJob::new().expect("job");
    let temp = TempDirGuard::new("packet_count").expect("temp");
    let src = temp.path().join("src.mp4");
    let file = temp.path().join("clip.mp4");
    generate_av(&paths.ffmpeg, &src, 3, 3);
    assert!(Command::new(&paths.ffmpeg)
        .args(["-v", "error", "-i"])
        .arg(&src)
        .args(["-c", "copy", "-movflags", "+faststart"])
        .arg(&file)
        .status()
        .expect("faststart")
        .success());
    let mut bytes = std::fs::read(&file).expect("read clip");
    let at = bytes.windows(4).position(|s| s == b"mdat").expect("mdat");
    bytes[at - 4..at].fill(0);
    std::fs::write(&file, &bytes).expect("unbounded mdat");
    assert!(check_mp4_packets(&paths.ffprobe, &job, &file)
        .await
        .expect("full"));
    bytes.truncate((bytes.len() + at) / 2);
    std::fs::write(&file, &bytes).expect("cut clip");
    assert!(!check_mp4_packets(&paths.ffprobe, &job, &file)
        .await
        .expect("cut"));
}
