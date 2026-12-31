use std::path::{Path, PathBuf};
use std::process::Command;

use vela_core::types::OutputContainer;
use vela_tools::muxer::{mux_single_pass, MuxInput, MuxRequest};
use vela_tools::paths::ToolPaths;
use vela_tools::verifier::{verify_media_fast, VerifyExpectation};
use vela_tools::win_job::{available_disk_space_bytes, ProcessJob};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_tools_f2_{label}_{nanos}"));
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
fn reports_positive_disk_space_even_for_nonexistent_nested_subdir() {
    let temp = TempDirGuard::new("disk_space").expect("temp dir");
    let nested = temp
        .path()
        .join("nested")
        .join("not_created_yet")
        .join("sub");
    let free = available_disk_space_bytes(&nested).expect("disk free bytes");
    assert!(free > 1024 * 1024, "expected >1MB free space, got {free}");
}

#[tokio::test]
async fn muxes_mkv_and_audio_m4a_and_mp3_profiles_in_single_pass() {
    let paths = ToolPaths::default_data_dir().expect("tool paths");
    let job = ProcessJob::new().expect("job");
    let temp = TempDirGuard::new("mux_profiles").expect("temp dir");
    let gen = temp.path().join("gen");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&gen).expect("gen");
    std::fs::create_dir_all(&work).expect("work");

    let video_in = gen.join("v.mp4");
    assert!(Command::new(&paths.ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=320x180:r=24:d=1",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
        ])
        .arg(&video_in)
        .status()
        .expect("ffmpeg v")
        .success());

    let audio_aac = gen.join("a.m4a");
    assert!(Command::new(&paths.ffmpeg)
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
        ])
        .arg(&audio_aac)
        .status()
        .expect("ffmpeg a")
        .success());

    // 1. MKV (lossless copy)
    let out_mkv = temp.path().join("out.mkv");
    mux_single_pass(
        &paths.ffmpeg,
        &job,
        &MuxRequest {
            video: Some(MuxInput::SingleFile(video_in.clone())),
            audio: Some(MuxInput::SingleFile(audio_aac.clone())),
            subtitles: Vec::new(),
            audio_metadata: None,
            output_path: out_mkv.clone(),
            work_dir: work.join("mkv"),
            container: OutputContainer::Mkv,
            audio_copy_ok: false,
        },
    )
    .await
    .expect("mux mkv");
    let rep_mkv = verify_media_fast(
        &paths.ffprobe,
        &job,
        &out_mkv,
        VerifyExpectation {
            expect_video: true,
            expect_audio: true,
            expected_duration_secs: None,
            ..VerifyExpectation::default()
        },
    )
    .await
    .expect("verify mkv");
    assert!(rep_mkv.has_video && rep_mkv.has_audio);

    // 2. Audio M4A (copy AAC without re-encoding)
    let out_m4a = temp.path().join("out.m4a");
    mux_single_pass(
        &paths.ffmpeg,
        &job,
        &MuxRequest {
            video: None,
            audio: Some(MuxInput::SingleFile(audio_aac.clone())),
            subtitles: Vec::new(),
            audio_metadata: None,
            output_path: out_m4a.clone(),
            work_dir: work.join("m4a"),
            container: OutputContainer::M4a,
            audio_copy_ok: true,
        },
    )
    .await
    .expect("mux m4a");
    let rep_m4a = verify_media_fast(
        &paths.ffprobe,
        &job,
        &out_m4a,
        VerifyExpectation {
            expect_video: false,
            expect_audio: true,
            expected_duration_secs: None,
            ..VerifyExpectation::default()
        },
    )
    .await
    .expect("verify m4a");
    assert!(!rep_m4a.has_video && rep_m4a.has_audio);

    // 3. Audio MP3 (transcode via libmp3lame)
    let out_mp3 = temp.path().join("out.mp3");
    mux_single_pass(
        &paths.ffmpeg,
        &job,
        &MuxRequest {
            video: None,
            audio: Some(MuxInput::SingleFile(audio_aac)),
            subtitles: Vec::new(),
            audio_metadata: None,
            output_path: out_mp3.clone(),
            work_dir: work.join("mp3"),
            container: OutputContainer::Mp3,
            audio_copy_ok: false,
        },
    )
    .await
    .expect("mux mp3");
    let rep_mp3 = verify_media_fast(
        &paths.ffprobe,
        &job,
        &out_mp3,
        VerifyExpectation {
            expect_video: false,
            expect_audio: true,
            expected_duration_secs: None,
            ..VerifyExpectation::default()
        },
    )
    .await
    .expect("verify mp3");
    assert!(!rep_mp3.has_video && rep_mp3.has_audio);
}
