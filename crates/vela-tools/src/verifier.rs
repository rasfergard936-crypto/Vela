use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde::Deserialize;
use tokio::process::Command;

use crate::error::ToolError;
use crate::win_job::{ProcessJob, CREATE_NO_WINDOW};

const VERIFY_TIMEOUT_SECS: u64 = 5;

#[derive(Debug, Clone, Copy)]
pub struct VerifyExpectation {
    pub expect_video: bool,
    pub expect_audio: bool,
}

#[derive(Debug, Clone)]
pub struct VerifyReport {
    pub has_video: bool,
    pub has_audio: bool,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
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

#[derive(Debug, Deserialize)]
struct FfprobeStream {
    codec_type: Option<String>,
    codec_name: Option<String>,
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
            "ffprobe.exe not found at {}",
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
    let mut cmd = Command::new(ffprobe_path);
    cmd.args([
        "-v",
        "error",
        "-show_entries",
        "stream=codec_type,codec_name:format=duration,size",
        "-of",
        "json",
    ])
    .arg(media_path)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let child = cmd.spawn()?;
    if let Some(pid) = child.id() {
        job.assign_pid(pid)?;
    }

    let output = tokio::time::timeout(
        Duration::from_secs(VERIFY_TIMEOUT_SECS),
        child.wait_with_output(),
    )
    .await
    .map_err(|_| ToolError::Timeout {
        tool: "ffprobe.exe".to_string(),
        secs: VERIFY_TIMEOUT_SECS,
    })??;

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
    for s in parsed.streams {
        match s.codec_type.as_deref() {
            Some("video") if video_codec.is_none() => video_codec = s.codec_name,
            Some("audio") if audio_codec.is_none() => audio_codec = s.codec_name,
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
        duration_secs,
        file_bytes,
        elapsed,
    })
}
