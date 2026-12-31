#![allow(clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use vela_core::types::OutputContainer;
use vela_tools::muxer::{mux_single_pass, MuxInput, MuxRequest};
use vela_tools::paths::ToolPaths;
use vela_tools::verifier::{verify_media_fast, VerifyExpectation};
use vela_tools::win_job::ProcessJob;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_ts_pts_{label}_{nanos}"));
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

fn generate_independent_muxed_segments(ffmpeg: &Path, dir: &Path, count: usize) -> Vec<PathBuf> {
    std::fs::create_dir_all(dir).expect("segment dir");
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let path = dir.join(format!("seg_{i:03}.ts"));
        let status = Command::new(ffmpeg)
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=160x90:r=24:d=1",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=44100:duration=1",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-c:a",
                "aac",
                "-output_ts_offset",
                "1.46",
                "-f",
                "mpegts",
            ])
            .arg(&path)
            .status()
            .expect("run ffmpeg segment");
        assert!(status.success(), "ffmpeg segment gen failed");
        out.push(path);
    }
    out
}

fn generate_continuous_segments(
    ffmpeg: &Path,
    dir: &Path,
    prefix: &str,
    is_video: bool,
) -> Vec<PathBuf> {
    std::fs::create_dir_all(dir).expect("segment dir");
    let pattern = dir.join(format!("{prefix}%03d.ts"));
    let input = if is_video {
        "color=c=blue:s=160x90:r=24:d=24"
    } else {
        "sine=frequency=660:sample_rate=44100:duration=24"
    };
    let mut cmd = Command::new(ffmpeg);
    cmd.args([
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        input,
    ]);
    if is_video {
        cmd.args([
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
        ]);
    } else {
        cmd.args(["-c:a", "aac"]);
    }
    cmd.args([
        "-output_ts_offset",
        "1.46",
        "-f",
        "segment",
        "-segment_time",
        "1",
        "-reset_timestamps",
        "0",
        "-segment_format",
        "mpegts",
    ])
    .arg(&pattern);
    let status = cmd.status().expect("run ffmpeg segmenter");
    assert!(status.success(), "ffmpeg segmenter failed");

    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .expect("read dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(prefix) && n.ends_with(".ts"))
        })
        .filter(|p| std::fs::metadata(p).is_ok_and(|m| m.len() > 0))
        .collect();
    files.sort();
    files
}

#[tokio::test]
async fn muxes_many_nonzero_pts_mpegts_segments_without_duration_inflation() {
    let ToolPaths {
        ffmpeg, ffprobe, ..
    } = ToolPaths::default_data_dir().expect("tool paths");
    let job = ProcessJob::new().expect("job");
    let temp = TempDirGuard::new("muxed_pts").expect("temp");
    let gen = temp.path().join("gen");
    let work = temp.path().join("work");
    let count = 30usize;
    let segments = generate_independent_muxed_segments(&ffmpeg, &gen, count);
    assert!(segments.len() >= 20);

    let final_mp4 = temp.path().join("muxed.mp4");
    mux_single_pass(
        &ffmpeg,
        &job,
        &MuxRequest {
            video: Some(MuxInput::SegmentFiles {
                init_file: None,
                segments,
                has_discontinuity: false,
            }),
            audio: None,
            subtitles: Vec::new(),
            audio_metadata: None,
            output_path: final_mp4.clone(),
            work_dir: work,
            container: OutputContainer::Mp4,
            audio_copy_ok: false,
        },
    )
    .await
    .expect("mux_single_pass");

    let report = verify_media_fast(
        &ffprobe,
        &job,
        &final_mp4,
        VerifyExpectation {
            expect_video: true,
            expect_audio: true,
            expected_duration_secs: Some(count as f64),
            ..VerifyExpectation::default()
        },
    )
    .await
    .expect("verify_media_fast");
    let expected = count as f64;
    assert!(
        (report.duration_secs - expected).abs() < 0.5,
        "expected ~{expected}s, got {}s",
        report.duration_secs
    );
}

#[tokio::test]
async fn muxes_separate_continuous_video_and_audio_ts_with_aligned_durations() {
    let ToolPaths {
        ffmpeg, ffprobe, ..
    } = ToolPaths::default_data_dir().expect("tool paths");
    let job = ProcessJob::new().expect("job");
    let temp = TempDirGuard::new("separate_pts").expect("temp");
    let v_dir = temp.path().join("video");
    let a_dir = temp.path().join("audio");
    let work = temp.path().join("work");
    let v_segments = generate_continuous_segments(&ffmpeg, &v_dir, "v", true);
    let a_segments = generate_continuous_segments(&ffmpeg, &a_dir, "a", false);
    assert!(v_segments.len() >= 20);
    assert!(a_segments.len() >= 20);

    let final_mp4 = temp.path().join("separate.mp4");
    mux_single_pass(
        &ffmpeg,
        &job,
        &MuxRequest {
            video: Some(MuxInput::SegmentFiles {
                init_file: None,
                segments: v_segments,
                has_discontinuity: false,
            }),
            audio: Some(MuxInput::SegmentFiles {
                init_file: None,
                segments: a_segments,
                has_discontinuity: false,
            }),
            subtitles: Vec::new(),
            audio_metadata: None,
            output_path: final_mp4.clone(),
            work_dir: work,
            container: OutputContainer::Mp4,
            audio_copy_ok: false,
        },
    )
    .await
    .expect("mux_single_pass");

    let report = verify_media_fast(
        &ffprobe,
        &job,
        &final_mp4,
        VerifyExpectation {
            expect_video: true,
            expect_audio: true,
            expected_duration_secs: Some(24.0),
            ..VerifyExpectation::default()
        },
    )
    .await
    .expect("verify_media_fast");
    assert!(report.has_video && report.has_audio);
    let v_dur = report.video_duration_secs.expect("video duration");
    let a_dur = report.audio_duration_secs.expect("audio duration");
    assert!(
        (v_dur - a_dur).abs() < 0.5,
        "A/V drift too large: video={v_dur}s audio={a_dur}s"
    );
}

#[tokio::test]
async fn copies_raw_adts_aac_segments_into_mp4_with_adtstoasc() {
    let ToolPaths {
        ffmpeg, ffprobe, ..
    } = ToolPaths::default_data_dir().expect("tool paths");
    let job = ProcessJob::new().expect("job");
    let temp = TempDirGuard::new("raw_adts").expect("temp");
    let gen = temp.path().join("gen");
    std::fs::create_dir_all(&gen).expect("gen");
    let mut segments = Vec::new();
    for i in 0..3 {
        let path = gen.join(format!("a{i}.aac"));
        let status = Command::new(&ffmpeg)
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
                "adts",
            ])
            .arg(&path)
            .status()
            .expect("adts gen");
        assert!(status.success());
        segments.push(path);
    }
    let final_mp4 = temp.path().join("audio.mp4");
    mux_single_pass(
        &ffmpeg,
        &job,
        &MuxRequest {
            video: None,
            audio: Some(MuxInput::SegmentFiles {
                init_file: None,
                segments,
                has_discontinuity: false,
            }),
            subtitles: Vec::new(),
            audio_metadata: None,
            output_path: final_mp4.clone(),
            work_dir: temp.path().join("work"),
            container: OutputContainer::Mp4,
            audio_copy_ok: true,
        },
    )
    .await
    .expect("mux raw adts to mp4");

    let report = verify_media_fast(
        &ffprobe,
        &job,
        &final_mp4,
        VerifyExpectation {
            expect_video: false,
            expect_audio: true,
            expected_duration_secs: None,
            ..VerifyExpectation::default()
        },
    )
    .await
    .expect("verify raw adts mp4");
    assert!(report.has_audio && report.audio_codec.as_deref() == Some("aac"));
}

#[tokio::test]
async fn muxes_discontinuous_ts_segments_through_local_hls_playlist() {
    let ToolPaths {
        ffmpeg, ffprobe, ..
    } = ToolPaths::default_data_dir().expect("tool paths");
    let job = ProcessJob::new().expect("job");
    let temp = TempDirGuard::new("discontinuity").expect("temp");
    let segments = generate_continuous_segments(&ffmpeg, &temp.path().join("gen"), "d", true);
    assert!(segments.len() >= 20);
    let final_mp4 = temp.path().join("disc.mp4");
    mux_single_pass(
        &ffmpeg,
        &job,
        &MuxRequest {
            video: Some(MuxInput::SegmentFiles {
                init_file: None,
                segments,
                has_discontinuity: true,
            }),
            audio: None,
            subtitles: Vec::new(),
            audio_metadata: None,
            output_path: final_mp4.clone(),
            work_dir: temp.path().join("work"),
            container: OutputContainer::Mp4,
            audio_copy_ok: false,
        },
    )
    .await
    .expect("mux discontinuous ts");

    let report = verify_media_fast(
        &ffprobe,
        &job,
        &final_mp4,
        VerifyExpectation {
            expect_video: true,
            expect_audio: false,
            expected_duration_secs: Some(24.0),
            ..VerifyExpectation::default()
        },
    )
    .await
    .expect("verify discontinuity mp4");
    assert!((report.duration_secs - 24.0).abs() < 0.5);
}

#[tokio::test]
async fn muxes_separate_mp3_in_ts_audio_into_mp4_without_adtstoasc_crash() {
    let ToolPaths {
        ffmpeg, ffprobe, ..
    } = ToolPaths::default_data_dir().expect("tool paths");
    let job = ProcessJob::new().expect("job");
    let temp = TempDirGuard::new("mp3_in_ts").expect("temp");
    let v_segments = generate_continuous_segments(&ffmpeg, &temp.path().join("video"), "v", true);
    assert!(v_segments.len() >= 20);

    let a_dir = temp.path().join("audio_mp3");
    std::fs::create_dir_all(&a_dir).expect("audio dir");
    let pattern = a_dir.join("a%03d.ts");
    let status = Command::new(&ffmpeg)
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100:duration=24",
            "-c:a",
            "libmp3lame",
            "-b:a",
            "128k",
            "-f",
            "segment",
            "-segment_time",
            "1",
            "-reset_timestamps",
            "0",
            "-segment_format",
            "mpegts",
        ])
        .arg(&pattern)
        .status()
        .expect("run ffmpeg mp3 segmenter");
    assert!(status.success(), "ffmpeg mp3 segmenter failed");

    let mut a_segments: Vec<PathBuf> = std::fs::read_dir(&a_dir)
        .expect("read dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("ts"))
        .filter(|p| std::fs::metadata(p).is_ok_and(|m| m.len() > 0))
        .collect();
    a_segments.sort();
    assert!(a_segments.len() >= 20);

    let final_mp4 = temp.path().join("mp3_audio.mp4");
    mux_single_pass(
        &ffmpeg,
        &job,
        &MuxRequest {
            video: Some(MuxInput::SegmentFiles {
                init_file: None,
                segments: v_segments,
                has_discontinuity: false,
            }),
            audio: Some(MuxInput::SegmentFiles {
                init_file: None,
                segments: a_segments,
                has_discontinuity: false,
            }),
            subtitles: Vec::new(),
            audio_metadata: None,
            output_path: final_mp4.clone(),
            work_dir: temp.path().join("work"),
            container: OutputContainer::Mp4,
            audio_copy_ok: true,
        },
    )
    .await
    .expect("mux MP3-in-TS into MP4 without aac_adtstoasc crash");

    let report = verify_media_fast(
        &ffprobe,
        &job,
        &final_mp4,
        VerifyExpectation {
            expect_video: true,
            expect_audio: true,
            expected_duration_secs: Some(24.0),
            ..VerifyExpectation::default()
        },
    )
    .await
    .expect("verify MP3-in-TS MP4");
    assert!(report.has_video && report.has_audio);
    assert_eq!(report.audio_codec.as_deref(), Some("mp3"));
}

#[tokio::test]
async fn muxes_png_prefixed_fake_header_ts_segments_into_valid_mp4() {
    let ToolPaths {
        ffmpeg, ffprobe, ..
    } = ToolPaths::default_data_dir().expect("tool paths");
    let job = ProcessJob::new().expect("job");
    let temp = TempDirGuard::new("png_prefixed_ts").expect("temp");
    let gen = temp.path().join("gen");
    let raw_segments = generate_independent_muxed_segments(&ffmpeg, &gen, 5);

    let mut disguised_segments = Vec::with_capacity(raw_segments.len());
    for (idx, seg) in raw_segments.iter().enumerate() {
        let mut bytes = b"\x89PNG\r\n\x1A\n".to_vec();
        bytes.extend_from_slice(&[0x00; 24]);
        bytes.extend_from_slice(&std::fs::read(seg).expect("read ts"));
        let out_seg = gen.join(format!("fake_{idx:03}.png"));
        std::fs::write(&out_seg, bytes).expect("write fake png ts");
        disguised_segments.push(out_seg);
    }

    let final_mp4 = temp.path().join("from_fake_png.mp4");
    mux_single_pass(
        &ffmpeg,
        &job,
        &MuxRequest {
            video: Some(MuxInput::SegmentFiles {
                init_file: None,
                segments: disguised_segments,
                has_discontinuity: false,
            }),
            audio: None,
            subtitles: Vec::new(),
            audio_metadata: None,
            output_path: final_mp4.clone(),
            work_dir: temp.path().join("work"),
            container: OutputContainer::Mp4,
            audio_copy_ok: false,
        },
    )
    .await
    .expect("mux PNG-prefixed fake-header TS segments");

    let report = verify_media_fast(
        &ffprobe,
        &job,
        &final_mp4,
        VerifyExpectation {
            expect_video: true,
            expect_audio: true,
            expected_duration_secs: Some(5.0),
            ..VerifyExpectation::default()
        },
    )
    .await
    .expect("verify MP4 from PNG-prefixed TS");
    assert!((report.duration_secs - 5.0).abs() < 0.8);
}
