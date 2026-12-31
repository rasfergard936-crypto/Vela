use std::path::Path;
use std::time::{Duration, Instant};

use crate::error::ToolError;
use crate::win_job::ProcessJob;

use super::{expected_duration_tolerance, run_probe, INCOMPLETE_MEDIA_MSG};

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SourceTimeline {
    pub has_discontinuity: bool,
    pub segment_count: Option<usize>,
    pub min_segment_duration_secs: Option<f64>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct StreamProbeInfo {
    pub has_video: bool,
    pub has_audio: bool,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub video_duration_secs: Option<f64>,
    pub audio_duration_secs: Option<f64>,
    pub video_avg_fps: Option<f64>,
    pub video_r_fps: Option<f64>,
    pub audio_nb_frames: Option<u64>,
    pub audio_sample_rate: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SuspiciousTrack {
    Video,
    Audio,
}

pub(crate) fn parse_rational_fps(raw: Option<&str>) -> Option<f64> {
    let text = raw?.trim();
    if text.is_empty() {
        return None;
    }
    if let Some((num_s, den_s)) = text.split_once('/') {
        let num = num_s.trim().parse::<f64>().ok()?;
        let den = den_s.trim().parse::<f64>().ok()?;
        if !num.is_finite() || !den.is_finite() || den <= 0.0 || num <= 0.0 {
            return None;
        }
        return Some(num / den);
    }
    text.parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
}

pub(crate) fn detect_suspicious_track(
    info: &StreamProbeInfo,
    format_duration: f64,
    timeline: &SourceTimeline,
) -> Option<SuspiciousTrack> {
    if timeline.has_discontinuity {
        return None;
    }
    if info.has_video {
        if let (Some(avg), Some(r)) = (info.video_avg_fps, info.video_r_fps) {
            if r >= 1.0 && avg > 0.0 && (avg / r) < 0.92 {
                return Some(SuspiciousTrack::Video);
            }
        }
    }
    if info.has_audio {
        if let (Some(frames), Some(sr)) = (info.audio_nb_frames, info.audio_sample_rate) {
            if frames > 0 && sr > 0 {
                let samples_per_frame = match info.audio_codec.as_deref() {
                    Some(c) if c.eq_ignore_ascii_case("aac") => Some(1024.0_f64),
                    Some(c) if c.eq_ignore_ascii_case("mp3") => Some(1152.0_f64),
                    _ => None,
                };
                if let Some(spf) = samples_per_frame {
                    let implied = (frames as f64 * spf) / sr as f64;
                    let ref_dur = info.audio_duration_secs.unwrap_or(format_duration);
                    if ref_dur > 1.5 && (ref_dur - implied) > (ref_dur * 0.08).max(0.75) {
                        return Some(SuspiciousTrack::Audio);
                    }
                }
            }
        }
    }
    None
}

pub(crate) async fn inspect_suspicious_timeline(
    ffprobe_path: &Path,
    job: &ProcessJob,
    media_path: &Path,
    track: SuspiciousTrack,
    expected_duration_secs: Option<f64>,
    timeline: &SourceTimeline,
) -> Result<(Duration, Option<f64>), ToolError> {
    let started = Instant::now();
    let stream_selector = match track {
        SuspiciousTrack::Video => "v:0",
        SuspiciousTrack::Audio => "a:0",
    };
    let output = run_probe(
        ffprobe_path,
        job,
        media_path,
        &[
            "-select_streams",
            stream_selector,
            "-show_entries",
            "packet=pts_time,dts_time",
            "-of",
            "csv=p=0",
        ],
        false,
    )
    .await?;
    let elapsed = started.elapsed();
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        tracing::warn!(
            media = %media_path.display(),
            track = stream_selector,
            elapsed_ms = elapsed.as_millis() as u64,
            stderr = %stderr,
            "suspicious timeline packet probe failed"
        );
        return Err(ToolError::VerificationFailed(
            INCOMPLETE_MEDIA_MSG.to_string(),
        ));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let timestamps = parse_packet_timestamps(&stdout);
    match analyze_timeline_gaps(&timestamps, expected_duration_secs, timeline) {
        Ok(max_gap) => {
            tracing::info!(
                media = %media_path.display(),
                track = stream_selector,
                packets = timestamps.len(),
                max_gap_secs = ?max_gap,
                elapsed_ms = elapsed.as_millis() as u64,
                "suspicious timeline probe passed"
            );
            Ok((elapsed, max_gap))
        }
        Err(reason) => {
            tracing::warn!(
                media = %media_path.display(),
                track = stream_selector,
                packets = timestamps.len(),
                elapsed_ms = elapsed.as_millis() as u64,
                reason = %reason,
                "suspicious timeline probe rejected incomplete output"
            );
            Err(ToolError::VerificationFailed(
                INCOMPLETE_MEDIA_MSG.to_string(),
            ))
        }
    }
}

pub(crate) fn parse_packet_timestamps(csv: &str) -> Vec<f64> {
    let mut out = Vec::new();
    for line in csv.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split(',');
        let pts = parts.next().and_then(parse_ts_field);
        let dts = parts.next().and_then(parse_ts_field);
        if let Some(ts) = pts.or(dts) {
            out.push(ts);
        }
    }
    out.sort_by(f64::total_cmp);
    out
}

fn parse_ts_field(raw: &str) -> Option<f64> {
    let t = raw.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("N/A") {
        return None;
    }
    t.parse::<f64>().ok().filter(|v| v.is_finite())
}

pub(crate) fn analyze_timeline_gaps(
    timestamps: &[f64],
    expected_duration: Option<f64>,
    timeline: &SourceTimeline,
) -> Result<Option<f64>, String> {
    if timestamps.len() < 2 {
        return Ok(None);
    }
    let mut deltas = Vec::with_capacity(timestamps.len() - 1);
    for pair in timestamps.windows(2) {
        let dt = pair[1] - pair[0];
        if dt.is_finite() && dt > 0.000_1 {
            deltas.push(dt);
        }
    }
    if deltas.is_empty() {
        return Ok(None);
    }
    deltas.sort_by(f64::total_cmp);
    let median_dt = deltas[deltas.len() / 2];
    let max_gap = *deltas.last().unwrap_or(&0.0);

    let base_threshold = timeline
        .min_segment_duration_secs
        .filter(|d| d.is_finite() && *d >= 0.5)
        .map_or(1.5, |seg| (seg * 0.75).max(0.75));
    let relative_floor = (median_dt * 6.0).max(0.5);
    if max_gap >= base_threshold && max_gap >= relative_floor {
        return Err(format!(
            "unexpected timestamp gap {max_gap:.3}s (median={median_dt:.4}s, threshold={base_threshold:.3}s)"
        ));
    }

    if let Some(exp) = expected_duration.filter(|e| e.is_finite() && *e > 0.0) {
        let span = (timestamps[timestamps.len() - 1] - timestamps[0]) + median_dt;
        let tol = expected_duration_tolerance(exp);
        if span + tol < exp {
            return Err(format!(
                "timestamp span {span:.3}s shorter than expected {exp:.3}s (tol={tol:.3}s)"
            ));
        }
    }

    Ok(Some(max_gap))
}
