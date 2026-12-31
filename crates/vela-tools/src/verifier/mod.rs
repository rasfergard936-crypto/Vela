mod timeline;

use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde::Deserialize;
use tokio::process::Command;

use vela_core::platform::FFPROBE_EXE_NAME;
use vela_core::types::{FormatProfile, OutputContainer};

use crate::error::ToolError;
use crate::win_job::ProcessJob;

pub use timeline::SourceTimeline;
use timeline::{
    detect_suspicious_track, inspect_suspicious_timeline, parse_rational_fps, StreamProbeInfo,
};

const VERIFY_TIMEOUT_SECS: u64 = 25;
pub(crate) const INCOMPLETE_MEDIA_MSG: &str =
    "Videonun bir bölümü eksik. Dosya tamamlanmış olarak kaydedilmedi.";

#[derive(Debug, Clone, Copy, Default)]
pub struct VerifyExpectation {
    pub expect_video: bool,
    pub expect_audio: bool,
    pub expected_duration_secs: Option<f64>,
    pub expected_profile: Option<FormatProfile>,
    pub expected_container: Option<OutputContainer>,
    pub timeline: SourceTimeline,
}

#[derive(Debug, Clone)]
pub struct VerifyReport {
    pub has_video: bool,
    pub has_audio: bool,
    pub format_name: Option<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub video_duration_secs: Option<f64>,
    pub audio_duration_secs: Option<f64>,
    pub duration_secs: f64,
    pub file_bytes: u64,
    pub elapsed: Duration,
    pub suspicious_probe_elapsed: Option<Duration>,
    pub max_pts_gap_secs: Option<f64>,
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
    nb_frames: Option<String>,
    avg_frame_rate: Option<String>,
    r_frame_rate: Option<String>,
    sample_rate: Option<String>,
    #[serde(default)]
    disposition: FfprobeDisposition,
}

#[derive(Debug, Deserialize)]
struct FfprobeFormat {
    format_name: Option<String>,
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
    let output = run_probe(
        ffprobe_path,
        job,
        media_path,
        &[
            "-show_entries",
            "stream=codec_type,codec_name,duration,nb_frames,avg_frame_rate,r_frame_rate,sample_rate:stream_disposition=attached_pic:format=format_name,duration,size",
        ],
        true,
    )
    .await?;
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
    let info = extract_stream_info(parsed.streams);
    let format_name = parsed.format.as_ref().and_then(|f| f.format_name.clone());
    verify_container(
        format_name.as_deref(),
        expect.expected_container,
        expect.expected_profile,
        info.has_video,
        info.audio_codec.as_deref(),
    )?;

    if expect.expect_video && !info.has_video {
        return Err(ToolError::VerificationFailed(
            "expected video stream missing in output".to_string(),
        ));
    }
    if expect.expect_audio && !info.has_audio {
        return Err(ToolError::VerificationFailed(
            "expected audio stream missing in output".to_string(),
        ));
    }

    let duration_secs = parsed
        .format
        .and_then(|f| parse_positive_duration(f.duration.as_deref()))
        .or_else(
            || match (info.video_duration_secs, info.audio_duration_secs) {
                (Some(v), Some(a)) => Some(v.max(a)),
                (Some(v), None) => Some(v),
                (None, Some(a)) => Some(a),
                (None, None) => None,
            },
        )
        .unwrap_or(0.0);
    if !duration_secs.is_finite() || duration_secs <= 0.0 {
        return Err(ToolError::VerificationFailed(
            "output container reports zero or invalid duration".to_string(),
        ));
    }
    verify_av_sync(
        info.video_duration_secs,
        info.audio_duration_secs,
        duration_secs,
    )?;
    verify_expected_duration(
        duration_secs,
        info.video_duration_secs,
        info.audio_duration_secs,
        expect.expected_duration_secs,
    )?;

    let (suspicious_probe_elapsed, max_pts_gap_secs) =
        if let Some(track) = detect_suspicious_track(&info, duration_secs, &expect.timeline) {
            let (probe_elapsed, max_gap) = inspect_suspicious_timeline(
                ffprobe_path,
                job,
                media_path,
                track,
                expect.expected_duration_secs,
                &expect.timeline,
            )
            .await?;
            (Some(probe_elapsed), max_gap)
        } else {
            (None, None)
        };

    let elapsed = started.elapsed();
    tracing::info!(
        media = %media_path.display(),
        file_bytes,
        format = ?format_name,
        duration_secs,
        elapsed_ms = elapsed.as_millis() as u64,
        suspicious_probe_ms = suspicious_probe_elapsed.map(|d| d.as_millis() as u64),
        "ffprobe verification passed"
    );

    Ok(VerifyReport {
        has_video: info.has_video,
        has_audio: info.has_audio,
        format_name,
        video_codec: info.video_codec,
        audio_codec: info.audio_codec,
        video_duration_secs: info.video_duration_secs,
        audio_duration_secs: info.audio_duration_secs,
        duration_secs,
        file_bytes,
        elapsed,
        suspicious_probe_elapsed,
        max_pts_gap_secs,
    })
}

fn extract_stream_info(streams: Vec<FfprobeStream>) -> StreamProbeInfo {
    let mut info = StreamProbeInfo::default();
    for s in streams {
        if s.codec_type.as_deref() == Some("video") && s.disposition.attached_pic == 1 {
            continue;
        }
        let stream_dur = parse_positive_duration(s.duration.as_deref());
        match s.codec_type.as_deref() {
            Some("video") if !info.has_video => {
                info.has_video = s.codec_name.is_some();
                info.video_codec = s.codec_name;
                info.video_duration_secs = stream_dur;
                info.video_avg_fps = parse_rational_fps(s.avg_frame_rate.as_deref());
                info.video_r_fps = parse_rational_fps(s.r_frame_rate.as_deref());
            }
            Some("audio") if !info.has_audio => {
                info.has_audio = s.codec_name.is_some();
                info.audio_codec = s.codec_name;
                info.audio_duration_secs = stream_dur;
                info.audio_nb_frames = s.nb_frames.as_deref().and_then(|v| v.parse::<u64>().ok());
                info.audio_sample_rate =
                    s.sample_rate.as_deref().and_then(|v| v.parse::<u64>().ok());
            }
            _ => {}
        }
    }
    info
}

fn verify_container(
    format_name: Option<&str>,
    expected_container: Option<OutputContainer>,
    expected_profile: Option<FormatProfile>,
    has_video: bool,
    audio_codec: Option<&str>,
) -> Result<(), ToolError> {
    let target =
        expected_container.or_else(|| expected_profile.map(FormatProfile::target_container));
    let Some(container) = target else {
        return Ok(());
    };
    let tokens: Vec<&str> = format_name
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect();
    let matches_container = match container {
        OutputContainer::Mp4 | OutputContainer::M4a => tokens
            .iter()
            .any(|t| matches!(*t, "mp4" | "mov" | "m4a" | "3gp" | "3g2" | "mj2")),
        OutputContainer::Mkv => tokens
            .iter()
            .any(|t| t.eq_ignore_ascii_case("matroska") || t.eq_ignore_ascii_case("webm")),
        OutputContainer::Mp3 => tokens.iter().any(|t| t.eq_ignore_ascii_case("mp3")),
    };
    if !matches_container {
        return Err(ToolError::VerificationFailed(format!(
            "container mismatch: expected {}, got {}",
            container.extension(),
            format_name.unwrap_or("unknown")
        )));
    }
    if container.is_audio_only() && has_video {
        return Err(ToolError::VerificationFailed(
            "unexpected video stream in audio-only output".to_string(),
        ));
    }
    if expected_profile == Some(FormatProfile::AudioMp3)
        && !audio_codec.is_some_and(|c| c.eq_ignore_ascii_case("mp3"))
    {
        return Err(ToolError::VerificationFailed(format!(
            "audio codec mismatch for mp3 profile: got {}",
            audio_codec.unwrap_or("none")
        )));
    }
    Ok(())
}

fn parse_positive_duration(raw: Option<&str>) -> Option<f64> {
    raw.and_then(|d| d.parse::<f64>().ok())
        .filter(|d| d.is_finite() && *d > 0.0)
}

fn verify_av_sync(video: Option<f64>, audio: Option<f64>, format: f64) -> Result<(), ToolError> {
    let (Some(v), Some(a)) = (video, audio) else {
        return Ok(());
    };
    let tolerance = if format <= 20.0 {
        (format * 0.08).clamp(0.75, 2.0)
    } else {
        (format * 0.02).max(2.0)
    };
    if (v - a).abs() > tolerance {
        tracing::warn!(
            video_secs = v,
            audio_secs = a,
            format_secs = format,
            tolerance,
            "A/V duration mismatch"
        );
        return Err(ToolError::VerificationFailed(
            INCOMPLETE_MEDIA_MSG.to_string(),
        ));
    }
    Ok(())
}

pub(crate) fn expected_duration_tolerance(expected: f64) -> f64 {
    if expected <= 15.0 {
        (expected * 0.10).clamp(0.5, 1.5)
    } else {
        (expected * 0.04).max(1.5)
    }
}

fn verify_expected_duration(
    format: f64,
    video: Option<f64>,
    audio: Option<f64>,
    expected: Option<f64>,
) -> Result<(), ToolError> {
    let Some(expected) = expected.filter(|e| e.is_finite() && *e > 0.0) else {
        return Ok(());
    };
    let tolerance = expected_duration_tolerance(expected);
    let bad_format = (format - expected).abs() > tolerance;
    let bad_video = video.is_some_and(|v| (v - expected).abs() > tolerance);
    let bad_audio = audio.is_some_and(|a| (a - expected).abs() > tolerance);
    if bad_format || bad_video || bad_audio {
        tracing::warn!(
            format_secs = format,
            video_secs = ?video,
            audio_secs = ?audio,
            expected_secs = expected,
            tolerance,
            "expected duration mismatch"
        );
        return Err(ToolError::VerificationFailed(
            INCOMPLETE_MEDIA_MSG.to_string(),
        ));
    }
    Ok(())
}

pub(crate) async fn run_probe(
    ffprobe_path: &Path,
    job: &ProcessJob,
    media_path: &Path,
    args: &[&str],
    json_output: bool,
) -> Result<std::process::Output, ToolError> {
    let mut cmd = Command::new(ffprobe_path);
    cmd.args(["-v", "error"]).args(args);
    if json_output {
        cmd.args(["-of", "json"]);
    }
    cmd.arg(media_path)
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
        true,
    )
    .await?;
    if !output.status.success() || !output.stderr.is_empty() {
        return Ok(false);
    }
    Ok(serde_json::from_slice::<PacketCounts>(&output.stdout)?.complete())
}
