use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde::Deserialize;
use tokio::process::Command;

use vela_core::platform::FFPROBE_EXE_NAME;

use crate::error::ToolError;
use crate::win_job::ProcessJob;

const VERIFY_TIMEOUT_SECS: u64 = 25;

#[derive(Debug, Clone, Copy)]
pub struct VerifyExpectation {
    pub expect_video: bool,
    pub expect_audio: bool,
    pub expected_duration_secs: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct VerifyReport {
    pub has_video: bool,
    pub has_audio: bool,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub video_duration_secs: Option<f64>,
    pub audio_duration_secs: Option<f64>,
    pub duration_secs: f64,
    pub file_bytes: u64,
    pub elapsed: Duration,
}

#[derive(Debug, Deserialize)]
struct FfprobeJson {
    #[serde(default)]
    streams: Vec<FfprobeStream>,
    format: Option<FfprobeFormat>,
}

#[derive(Debug, Default, Deserialize)]
struct FfprobeDisposition {
    #[serde(default)]
    attached_pic: i64,
}

#[derive(Debug, Deserialize)]
struct FfprobeStream {
    codec_type: Option<String>,
    codec_name: Option<String>,
    duration: Option<String>,
    #[serde(default)]
    disposition: FfprobeDisposition,
}

#[derive(Debug, Deserialize)]
struct FfprobeFormat {
    duration: Option<String>,
}

pub async fn verify_media_fast(
    ffprobe_path: &Path,
    job: &ProcessJob,
    media_path: &Path,
    expect: VerifyExpectation,
) -> Result<VerifyReport, ToolError> {
    if !ffprobe_path.is_file() {
        return Err(ToolError::ToolMissing(format!(
            "{FFPROBE_EXE_NAME} not found at {}",
            ffprobe_path.display()
        )));
    }
    let meta = tokio::fs::metadata(media_path).await?;
    let file_bytes = meta.len();
    if file_bytes == 0 {
        return Err(ToolError::VerificationFailed(
            "output file is empty".to_string(),
        ));
    }

    let started = Instant::now();
    let output=run_probe(ffprobe_path,job,media_path,&[
        "-show_entries",
        "stream=codec_type,codec_name,duration:stream_disposition=attached_pic:format=duration,size",
    ]).await?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        tracing::error!(media = %media_path.display(), stderr = %stderr, "ffprobe verification failed");
        return Err(ToolError::VerificationFailed(if stderr.is_empty() {
            "ffprobe failed to inspect output container".to_string()
        } else {
            stderr
        }));
    }

    let parsed: FfprobeJson = serde_json::from_slice(&output.stdout)?;
    let mut video_codec = None;
    let mut audio_codec = None;
    let mut video_duration_secs = None;
    let mut audio_duration_secs = None;
    for s in parsed.streams {
        if s.codec_type.as_deref() == Some("video") && s.disposition.attached_pic == 1 {
            continue;
        }
        let stream_dur = parse_positive_duration(s.duration.as_deref());
        match s.codec_type.as_deref() {
            Some("video") if video_codec.is_none() => {
                video_codec = s.codec_name;
                video_duration_secs = stream_dur;
            }
            Some("audio") if audio_codec.is_none() => {
                audio_codec = s.codec_name;
                audio_duration_secs = stream_dur;
            }
            _ => {}
        }
    }

    let has_video = video_codec.is_some();
    let has_audio = audio_codec.is_some();
    if expect.expect_video && !has_video {
        return Err(ToolError::VerificationFailed(
            "expected video stream missing in output".to_string(),
        ));
    }
    if expect.expect_audio && !has_audio {
        return Err(ToolError::VerificationFailed(
            "expected audio stream missing in output".to_string(),
        ));
    }

    let duration_secs = parsed
        .format
        .and_then(|f| f.duration)
        .and_then(|d| d.parse::<f64>().ok())
        .unwrap_or(0.0);
    if !duration_secs.is_finite() || duration_secs <= 0.0 {
        return Err(ToolError::VerificationFailed(
            "output container reports zero or invalid duration".to_string(),
        ));
    }
    verify_av_sync(video_duration_secs, audio_duration_secs, duration_secs)?;
    verify_expected_duration(duration_secs, expect.expected_duration_secs)?;

    let elapsed = started.elapsed();
    tracing::info!(
        media = %media_path.display(),
        file_bytes,
        duration_secs,
        elapsed_ms = elapsed.as_millis() as u64,
        "ffprobe verification passed"
    );

    Ok(VerifyReport {
        has_video,
        has_audio,
        video_codec,
        audio_codec,
        video_duration_secs,
        audio_duration_secs,
        duration_secs,
        file_bytes,
        elapsed,
    })
}

fn parse_positive_duration(raw: Option<&str>) -> Option<f64> {
    raw.and_then(|d| d.parse::<f64>().ok())
        .filter(|d| d.is_finite() && *d > 0.0)
}

fn verify_av_sync(video: Option<f64>, audio: Option<f64>, format: f64) -> Result<(), ToolError> {
    let (Some(v), Some(a)) = (video, audio) else {
        return Ok(());
    };
    let tolerance = (format * 0.015).max(3.0);
    if (v - a).abs() > tolerance {
        return Err(ToolError::VerificationFailed(format!(
            "A/V duration mismatch: video={v:.2}s audio={a:.2}s"
        )));
    }
    Ok(())
}

fn verify_expected_duration(format: f64, expected: Option<f64>) -> Result<(), ToolError> {
    let Some(expected) = expected.filter(|e| e.is_finite() && *e > 10.0) else {
        return Ok(());
    };
    let tolerance = (expected * 0.04).max(8.0);
    if (format - expected).abs() > tolerance {
        return Err(ToolError::VerificationFailed(format!(
            "duration mismatch: output={format:.2}s expected={expected:.2}s"
        )));
    }
    Ok(())
}

async fn run_probe(
    ffprobe_path: &Path,
    job: &ProcessJob,
    media_path: &Path,
    args: &[&str],
) -> Result<std::process::Output, ToolError> {
    let mut cmd = Command::new(ffprobe_path);
    cmd.args(["-v", "error"])
        .args(args)
        .args(["-of", "json"])
        .arg(media_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    job.configure_command(&mut cmd);

    let mut child = cmd.spawn()?;
    let child_pid = child.id();
    if let Some(pid) = child_pid {
        if let Err(err) = job.assign_pid(pid) {
            let _ = child.kill().await;
            return Err(err);
        }
    }

    let wait_result = tokio::time::timeout(
        Duration::from_secs(VERIFY_TIMEOUT_SECS),
        child.wait_with_output(),
    )
    .await;
    let output = match wait_result {
        Ok(res) => {
            if let Some(pid) = child_pid {
                job.release_pid(pid);
            }
            res?
        }
        Err(_) => {
            if let Some(pid) = child_pid {
                job.terminate_pid(pid);
                job.release_pid(pid);
            }
            return Err(ToolError::Timeout {
                tool: FFPROBE_EXE_NAME.to_string(),
                secs: VERIFY_TIMEOUT_SECS,
            });
        }
    };

    Ok(output)
}

#[derive(Deserialize)]
struct PacketCounts {
    streams: Vec<TrackCount>,
}

#[derive(Deserialize)]
struct TrackCount {
    codec_type: Option<String>,
    nb_frames: Option<String>,
    nb_read_packets: Option<String>,
    #[serde(default)]
    disposition: FfprobeDisposition,
}

impl PacketCounts {
    fn complete(&self) -> bool {
        let mut found = false;
        for track in &self.streams {
            if track.disposition.attached_pic == 1
                || !matches!(track.codec_type.as_deref(), Some("audio" | "video"))
            {
                continue;
            }
            let Some(n) = track
                .nb_read_packets
                .as_ref()
                .and_then(|s| s.parse::<u64>().ok())
            else {
                return false;
            };
            if n == 0
                || track
                    .nb_frames
                    .as_ref()
                    .and_then(|s| s.parse::<u64>().ok())
                    .is_some_and(|expected| n < expected)
            {
                return false;
            }
            found = true;
        }
        found
    }
}

/// Only for a local MP4 with ambiguous media extent. Never decode every frame.
pub async fn check_mp4_packets(
    ffprobe_path: &Path,
    job: &ProcessJob,
    path: &Path,
) -> Result<bool, ToolError> {
    let output = run_probe(
        ffprobe_path,
        job,
        path,
        &[
            "-protocol_whitelist",
            "file",
            "-f",
            "mov",
            "-count_packets",
            "-show_entries",
            "stream=codec_type,nb_frames,nb_read_packets:stream_disposition=attached_pic",
        ],
    )
    .await?;
    if !output.status.success() || !output.stderr.is_empty() {
        return Ok(false);
    }
    Ok(serde_json::from_slice::<PacketCounts>(&output.stdout)?.complete())
}
