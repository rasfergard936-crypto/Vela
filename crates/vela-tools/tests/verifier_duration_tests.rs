#![allow(clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use vela_core::types::{FormatProfile, OutputContainer};
use vela_tools::error::ToolError;
use vela_tools::paths::ToolPaths;
use vela_tools::verifier::{verify_media_fast, SourceTimeline, VerifyExpectation};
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
            ..VerifyExpectation::default()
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
            ..VerifyExpectation::default()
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
            ..VerifyExpectation::default()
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
            ..VerifyExpectation::default()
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

#[tokio::test]
async fn verify_short_clip_duration_accepts_ten_seconds_and_rejects_four_seconds() {
    let ToolPaths {
        ffmpeg, ffprobe, ..
    } = ToolPaths::default_data_dir().expect("tools");
    let job = ProcessJob::new().expect("job");
    let temp = TempDirGuard::new("short_10s").expect("temp");

    let full = temp.path().join("full.mp4");
    let short_4s = temp.path().join("short4.mp4");
    generate_av(&ffmpeg, &full, 10, 10);
    generate_av(&ffmpeg, &short_4s, 4, 4);

    let ok = verify_media_fast(
        &ffprobe,
        &job,
        &full,
        VerifyExpectation {
            expect_video: true,
            expect_audio: true,
            expected_duration_secs: Some(10.0),
            expected_profile: Some(FormatProfile::Mp4Universal),
            expected_container: Some(OutputContainer::Mp4),
            timeline: SourceTimeline::default(),
        },
    )
    .await
    .expect("healthy 10s mp4 must pass");
    assert!(ok.elapsed.as_secs_f64() < 1.0, "elapsed={:?}", ok.elapsed);
    assert!(
        ok.suspicious_probe_elapsed.is_none(),
        "healthy output must not invoke suspicious packet probe"
    );

    let err = verify_media_fast(
        &ffprobe,
        &job,
        &short_4s,
        VerifyExpectation {
            expect_video: true,
            expect_audio: true,
            expected_duration_secs: Some(10.0),
            expected_profile: Some(FormatProfile::Mp4Universal),
            expected_container: Some(OutputContainer::Mp4),
            timeline: SourceTimeline::default(),
        },
    )
    .await
    .expect_err("4s clip when 10s expected must fail");
    assert!(
        matches!(err, ToolError::VerificationFailed(ref msg) if msg.contains("eksik")),
        "unexpected error: {err:?}"
    );
}

#[tokio::test]
async fn verify_catches_missing_middle_segment_but_allows_discontinuity_and_vfr() {
    let ToolPaths {
        ffmpeg, ffprobe, ..
    } = ToolPaths::default_data_dir().expect("tools");
    let job = ProcessJob::new().expect("job");
    let temp = TempDirGuard::new("timeline_gap").expect("temp");

    // Create 5 contiguous 2s MPEG-TS segments (total 10s, 30fps)
    let seg_pattern = temp.path().join("seg_%02d.ts");
    let status = Command::new(&ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=96x54:r=30:d=10",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=10",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "60",
            "-keyint_min",
            "60",
            "-sc_threshold",
            "0",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-f",
            "segment",
            "-segment_time",
            "2",
            "-reset_timestamps",
            "0",
        ])
        .arg(&seg_pattern)
        .status()
        .expect("segment gen");
    assert!(status.success());

    // Drop segment 02 (middle 2s) and concatenate [00, 01, 03, 04] into a 10s-span MP4 with a 2s hole
    let joined_ts = temp.path().join("missing_mid.ts");
    let mut joined = Vec::new();
    for idx in [0, 1, 3, 4] {
        joined.extend_from_slice(
            &std::fs::read(temp.path().join(format!("seg_{idx:02}.ts"))).expect("read seg"),
        );
    }
    std::fs::write(&joined_ts, joined).expect("write joined ts");
    let damaged_mp4 = temp.path().join("missing_mid.mp4");
    let remux = Command::new(&ffmpeg)
        .args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(&joined_ts)
        .args(["-c", "copy", "-movflags", "+faststart"])
        .arg(&damaged_mp4)
        .status()
        .expect("remux damaged");
    assert!(remux.success());

    let timeline = SourceTimeline {
        has_discontinuity: false,
        segment_count: Some(5),
        min_segment_duration_secs: Some(2.0),
    };
    let err = verify_media_fast(
        &ffprobe,
        &job,
        &damaged_mp4,
        VerifyExpectation {
            expect_video: true,
            expect_audio: true,
            expected_duration_secs: Some(10.0),
            expected_profile: Some(FormatProfile::Mp4Universal),
            expected_container: Some(OutputContainer::Mp4),
            timeline,
        },
    )
    .await
    .expect_err("missing middle segment must be caught by timeline gap check");
    assert!(
        matches!(err, ToolError::VerificationFailed(ref msg) if msg.contains("eksik")),
        "unexpected error: {err:?}"
    );

    // Same file with declared discontinuity passes timeline check
    let disc_ok = verify_media_fast(
        &ffprobe,
        &job,
        &damaged_mp4,
        VerifyExpectation {
            expect_video: true,
            expect_audio: true,
            expected_duration_secs: Some(10.0),
            expected_profile: Some(FormatProfile::Mp4Universal),
            expected_container: Some(OutputContainer::Mp4),
            timeline: SourceTimeline {
                has_discontinuity: true,
                segment_count: Some(5),
                min_segment_duration_secs: Some(2.0),
            },
        },
    )
    .await
    .expect("declared discontinuity must pass");
    assert!(disc_ok.suspicious_probe_elapsed.is_none());

    // Genuine VFR video (5s @ 30fps + 5s @ 15fps = 225 frames over 10s, no large gap) must pass
    let p1 = temp.path().join("vfr1.mp4");
    let p2 = temp.path().join("vfr2.mp4");
    let vfr_list = temp.path().join("vfr.txt");
    let vfr_mp4 = temp.path().join("vfr.mp4");
    for (out, fps) in [(&p1, "30"), (&p2, "15")] {
        let st = Command::new(&ffmpeg)
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                &format!("color=c=green:s=96x54:r={fps}:d=5"),
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv420p",
                "-video_track_timescale",
                "15360",
            ])
            .arg(out)
            .status()
            .expect("vfr part");
        assert!(st.success());
    }
    std::fs::write(
        &vfr_list,
        format!(
            "file '{}'\nfile '{}'\n",
            p1.to_string_lossy().replace('\\', "/"),
            p2.to_string_lossy().replace('\\', "/")
        ),
    )
    .expect("vfr list");
    let st = Command::new(&ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "concat",
            "-safe",
            "0",
            "-i",
        ])
        .arg(&vfr_list)
        .args(["-c", "copy", "-movflags", "+faststart"])
        .arg(&vfr_mp4)
        .status()
        .expect("vfr concat");
    assert!(st.success());

    let vfr_ok = verify_media_fast(
        &ffprobe,
        &job,
        &vfr_mp4,
        VerifyExpectation {
            expect_video: true,
            expect_audio: false,
            expected_duration_secs: Some(10.0),
            expected_profile: Some(FormatProfile::Mp4Universal),
            expected_container: Some(OutputContainer::Mp4),
            timeline: SourceTimeline::default(),
        },
    )
    .await
    .expect("genuine VFR video must pass");
    assert!(
        vfr_ok.suspicious_probe_elapsed.is_some(),
        "VFR triggers suspicious timeline check and records elapsed time"
    );
    assert!(vfr_ok.max_pts_gap_secs.is_some_and(|g| g < 0.2));
}

#[tokio::test]
async fn verify_distinguishes_wrong_container_missing_audio_and_silent_source() {
    let ToolPaths {
        ffmpeg, ffprobe, ..
    } = ToolPaths::default_data_dir().expect("tools");
    let job = ProcessJob::new().expect("job");
    let temp = TempDirGuard::new("container_audio").expect("temp");

    let silent_mp4 = temp.path().join("silent.mp4");
    let st = Command::new(&ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=red:s=96x54:r=24:d=3",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
        ])
        .arg(&silent_mp4)
        .status()
        .expect("silent gen");
    assert!(st.success());

    // Silent source passes when audio is not required
    verify_media_fast(
        &ffprobe,
        &job,
        &silent_mp4,
        VerifyExpectation {
            expect_video: true,
            expect_audio: false,
            expected_duration_secs: Some(3.0),
            expected_profile: Some(FormatProfile::Mp4Universal),
            expected_container: Some(OutputContainer::Mp4),
            timeline: SourceTimeline::default(),
        },
    )
    .await
    .expect("silent source with expect_audio=false must pass");

    // Same file fails when audio is mandatory
    assert!(verify_media_fast(
        &ffprobe,
        &job,
        &silent_mp4,
        VerifyExpectation {
            expect_video: true,
            expect_audio: true,
            expected_duration_secs: Some(3.0),
            expected_profile: Some(FormatProfile::Mp4Universal),
            expected_container: Some(OutputContainer::Mp4),
            timeline: SourceTimeline::default(),
        },
    )
    .await
    .is_err());

    // MP4 fails when MKV container is expected
    assert!(verify_media_fast(
        &ffprobe,
        &job,
        &silent_mp4,
        VerifyExpectation {
            expect_video: true,
            expect_audio: false,
            expected_duration_secs: Some(3.0),
            expected_profile: Some(FormatProfile::MkvOriginal),
            expected_container: Some(OutputContainer::Mkv),
            timeline: SourceTimeline::default(),
        },
    )
    .await
    .is_err());

    // Video+audio MP4 fails when audio-only M4A container is expected
    let av_mp4 = temp.path().join("av.mp4");
    generate_av(&ffmpeg, &av_mp4, 3, 3);
    assert!(verify_media_fast(
        &ffprobe,
        &job,
        &av_mp4,
        VerifyExpectation {
            expect_video: false,
            expect_audio: true,
            expected_duration_secs: Some(3.0),
            expected_profile: Some(FormatProfile::AudioM4a),
            expected_container: Some(OutputContainer::M4a),
            timeline: SourceTimeline::default(),
        },
    )
    .await
    .is_err());
}
