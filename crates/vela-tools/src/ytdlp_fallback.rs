use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};
use vela_core::tracks::SubtitleDeliveryMode;
use vela_core::types::FormatProfile;
use vela_core::url::SafeHttpUrl;

use crate::error::ToolError;
use crate::win_job::{ProcessJob, CREATE_NO_WINDOW};
use crate::ytdlp::{detect_js_runtimes, log_ytdlp_stderr, DetectedJsRuntime};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YtdlpStopSignal {
    Running,
    Pause,
    Cancel,
}

#[derive(Debug, Clone)]
pub struct YtdlpDownloadRequest {
    pub source_url: SafeHttpUrl,
    pub work_dir: PathBuf,
    pub ffmpeg_path: PathBuf,
    pub format_profile: FormatProfile,
    pub max_bandwidth_bps: Option<u64>,
    pub quality_max_height: Option<u32>,
    pub audio_language: Option<String>,
    pub audio_prefer_original: bool,
    pub subtitle_langs: Vec<String>,
    pub include_auto_subs: bool,
    pub subtitle_delivery: SubtitleDeliveryMode,
}

#[derive(Debug, Clone)]
pub struct YtdlpProgressEvent {
    pub status: String,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub speed_bps: f64,
    pub fragment_index: Option<u64>,
    pub fragment_count: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct YtdlpDownloadResult {
    pub file_path: PathBuf,
    pub total_bytes: u64,
}

#[derive(Debug, Deserialize)]
struct RawProgressJson {
    #[serde(default)]
    status: String,
    downloaded_bytes: Option<u64>,
    total_bytes: Option<u64>,
    total_bytes_estimate: Option<u64>,
    speed: Option<f64>,
    fragment_index: Option<u64>,
    fragment_count: Option<u64>,
}

pub fn build_fallback_download_args(
    req: &YtdlpDownloadRequest,
    runtimes: &[DetectedJsRuntime],
) -> Vec<String> {
    let mut args = vec![
        "--ignore-config".to_string(),
        "--newline".to_string(),
        "--continue".to_string(),
        "--no-playlist".to_string(),
        "--progress-template".to_string(),
        "%(progress)j".to_string(),
        "--ffmpeg-location".to_string(),
        req.ffmpeg_path.to_string_lossy().into_owned(),
    ];

    for rt in runtimes {
        args.push("--js-runtimes".to_string());
        args.push(rt.to_ytdlp_arg());
    }
    if let Some(limit) = req.max_bandwidth_bps.filter(|&b| b > 0) {
        args.push("--limit-rate".to_string());
        args.push(limit.to_string());
    }

    let h_filter = req
        .quality_max_height
        .filter(|&h| h > 0)
        .map_or_else(String::new, |h| format!("[height<={h}]"));
    let a_filter = req
        .audio_language
        .as_deref()
        .map(str::trim)
        .filter(|l| is_valid_ytdlp_lang_tag(l))
        .map_or_else(String::new, |l| format!("[language^={l}]"));

    match req.format_profile {
        FormatProfile::Mp4Universal => {
            let fmt = if !h_filter.is_empty() || !a_filter.is_empty() {
                format!(
                    "bv*{h_filter}[vcodec^=avc1]+ba{a_filter}[acodec^=mp4a]/bv*{h_filter}+ba{a_filter}/bv*{h_filter}+ba/b{h_filter}/b"
                )
            } else {
                "bv*[vcodec^=avc1]+ba[acodec^=mp4a]/b[ext=mp4]/bv*+ba/b".to_string()
            };
            args.extend([
                "-f".to_string(),
                fmt,
                "--merge-output-format".to_string(),
                "mp4".to_string(),
            ]);
        }
        FormatProfile::MkvOriginal => {
            let fmt = if !h_filter.is_empty() || !a_filter.is_empty() {
                format!("bv*{h_filter}+ba{a_filter}/bv*{h_filter}+ba/b{h_filter}/b")
            } else {
                "bv*+ba/b".to_string()
            };
            args.extend([
                "-f".to_string(),
                fmt,
                "--merge-output-format".to_string(),
                "mkv".to_string(),
            ]);
        }
        FormatProfile::AudioM4a => {
            let fmt = if !a_filter.is_empty() {
                format!("ba{a_filter}/ba/b")
            } else {
                "ba/b".to_string()
            };
            args.extend([
                "-f".to_string(),
                fmt,
                "--extract-audio".to_string(),
                "--audio-format".to_string(),
                "m4a".to_string(),
            ]);
        }
        FormatProfile::AudioMp3 => {
            let fmt = if !a_filter.is_empty() {
                format!("ba{a_filter}/ba/b")
            } else {
                "ba/b".to_string()
            };
            args.extend([
                "-f".to_string(),
                fmt,
                "--extract-audio".to_string(),
                "--audio-format".to_string(),
                "mp3".to_string(),
            ]);
        }
    }

    let safe_sub_langs: Vec<&str> = req
        .subtitle_langs
        .iter()
        .map(|s| s.trim())
        .filter(|s| is_valid_ytdlp_lang_tag(s))
        .collect();
    if !safe_sub_langs.is_empty() {
        args.push("--write-subs".to_string());
        if req.include_auto_subs {
            args.push("--write-auto-subs".to_string());
        }
        args.push("--sub-langs".to_string());
        args.push(safe_sub_langs.join(","));
        args.push("--convert-subs".to_string());
        args.push("srt".to_string());
        if !req.format_profile.is_audio_only()
            && matches!(
                req.subtitle_delivery,
                SubtitleDeliveryMode::Embed | SubtitleDeliveryMode::Both
            )
        {
            args.push("--embed-subs".to_string());
        }
    }

    let out_tmpl = req.work_dir.join("fallback_output.%(ext)s");
    args.push("-o".to_string());
    args.push(out_tmpl.to_string_lossy().into_owned());
    args.push("--".to_string());
    args.push(req.source_url.as_str().to_string());
    args
}

pub fn parse_ytdlp_progress_line(line: &str) -> Option<YtdlpProgressEvent> {
    let trimmed = line.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let raw: RawProgressJson = serde_json::from_str(trimmed).ok()?;
    Some(YtdlpProgressEvent {
        status: raw.status,
        downloaded_bytes: raw.downloaded_bytes.unwrap_or(0),
        total_bytes: raw.total_bytes.or(raw.total_bytes_estimate),
        speed_bps: raw
            .speed
            .filter(|s| s.is_finite() && *s >= 0.0)
            .unwrap_or(0.0),
        fragment_index: raw.fragment_index,
        fragment_count: raw.fragment_count,
    })
}

pub async fn download_with_ytdlp_fallback(
    yt_dlp_path: &Path,
    job: &ProcessJob,
    req: &YtdlpDownloadRequest,
    progress_tx: mpsc::Sender<YtdlpProgressEvent>,
    mut stop_rx: watch::Receiver<YtdlpStopSignal>,
) -> Result<YtdlpDownloadResult, ToolError> {
    if !yt_dlp_path.is_file() {
        return Err(ToolError::ToolMissing(format!(
            "yt-dlp.exe not found at {}",
            yt_dlp_path.display()
        )));
    }
    match *stop_rx.borrow() {
        YtdlpStopSignal::Pause => return Err(ToolError::Paused),
        YtdlpStopSignal::Cancel => return Err(ToolError::Cancelled),
        YtdlpStopSignal::Running => {}
    }

    tokio::fs::create_dir_all(&req.work_dir).await?;
    let runtimes = detect_js_runtimes();
    let args = build_fallback_download_args(req, &runtimes);

    let mut cmd = Command::new(yt_dlp_path);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd.spawn()?;
    if let Some(pid) = child.id() {
        if let Err(err) = job.assign_pid(pid) {
            let _ = child.kill().await;
            return Err(err);
        }
    }

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ToolError::ProcessFailed("yt-dlp stdout unavailable".to_string()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| ToolError::ProcessFailed("yt-dlp stderr unavailable".to_string()))?;

    let stderr_task = tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        let mut collected = Vec::new();
        while let Ok(Some(line)) = lines.next_line().await {
            collected.push(line);
        }
        collected.join("\n")
    });

    let mut stdout_lines = BufReader::new(stdout).lines();
    let mut stop_reason: Option<YtdlpStopSignal> = None;

    loop {
        tokio::select! {
            sig = wait_ytdlp_stop(&mut stop_rx) => {
                stop_reason = Some(sig);
                let _ = child.kill().await;
                break;
            }
            line_res = stdout_lines.next_line() => {
                match line_res {
                    Ok(Some(line)) => {
                        if let Some(ev) = parse_ytdlp_progress_line(&line) {
                            let _ = progress_tx.send(ev).await;
                        }
                    }
                    Ok(None) => break,
                    Err(err) => return Err(ToolError::Io(err)),
                }
            }
        }
    }

    let status = child.wait().await?;
    if stop_reason.is_some() {
        stderr_task.abort();
    }
    let stderr_text = if stop_reason.is_some() {
        String::new()
    } else {
        stderr_task.await.unwrap_or_default()
    };
    if !stderr_text.trim().is_empty() {
        log_ytdlp_stderr(&req.source_url, &stderr_text);
    }

    match stop_reason {
        Some(YtdlpStopSignal::Pause) => return Err(ToolError::Paused),
        Some(YtdlpStopSignal::Cancel) => return Err(ToolError::Cancelled),
        _ => {}
    }

    if !status.success() {
        let lower = stderr_text.to_ascii_lowercase();
        if lower.contains("drm")
            || lower.contains("widevine")
            || lower.contains("playready")
            || lower.contains("fairplay")
        {
            return Err(ToolError::DrmProtected(
                "bu içerik DRM ile korunuyor".to_string(),
            ));
        }
        return Err(ToolError::ProcessFailed(if stderr_text.trim().is_empty() {
            format!("yt-dlp fallback exited with {:?}", status.code())
        } else {
            stderr_text.trim().to_string()
        }));
    }

    let file_path = find_downloaded_output(&req.work_dir).await?;
    let total_bytes = tokio::fs::metadata(&file_path).await?.len();
    Ok(YtdlpDownloadResult {
        file_path,
        total_bytes,
    })
}

async fn wait_ytdlp_stop(rx: &mut watch::Receiver<YtdlpStopSignal>) -> YtdlpStopSignal {
    let cur = *rx.borrow();
    if cur != YtdlpStopSignal::Running {
        return cur;
    }
    while rx.changed().await.is_ok() {
        let sig = *rx.borrow();
        if sig != YtdlpStopSignal::Running {
            return sig;
        }
    }
    std::future::pending().await
}

fn is_valid_ytdlp_lang_tag(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    (1..=16).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
}

async fn find_downloaded_output(work_dir: &Path) -> Result<PathBuf, ToolError> {
    const IGNORED_EXTS: &[&str] = &[
        "part",
        "ytdl",
        "srt",
        "vtt",
        "ass",
        "lrc",
        "json",
        "txt",
        "jpg",
        "jpeg",
        "png",
        "webp",
        "description",
        "xml",
    ];
    let mut rd = tokio::fs::read_dir(work_dir).await?;
    let mut candidates = Vec::new();
    while let Some(entry) = rd.next_entry().await? {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let ext_ignored = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| IGNORED_EXTS.iter().any(|x| e.eq_ignore_ascii_case(x)));
        if name.starts_with("fallback_output.") && !ext_ignored {
            let size = entry.metadata().await.map_or(0, |m| m.len());
            if size > 0 {
                candidates.push((size, path));
            }
        }
    }
    candidates.sort_by_key(|(sz, _)| std::cmp::Reverse(*sz));
    candidates
        .into_iter()
        .map(|(_, p)| p)
        .next()
        .ok_or_else(|| {
            ToolError::ProcessFailed("yt-dlp fallback produced no output file".to_string())
        })
}
