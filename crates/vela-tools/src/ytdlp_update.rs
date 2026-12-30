use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::watch;

use vela_core::platform::YTDLP_EXE_NAME;

use crate::error::ToolError;
use crate::win_job::ProcessJob;

const UPDATE_TIMEOUT_SECS: u64 = 120;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct YtdlpUpdateProgress {
    pub stage: String,
    pub message: String,
    pub done: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct YtdlpUpdateResult {
    pub updated: bool,
    pub already_up_to_date: bool,
    pub previous_version: Option<String>,
    pub current_version: Option<String>,
    pub summary: String,
}

pub fn build_update_args() -> Vec<String> {
    vec!["--ignore-config".to_string(), "-U".to_string()]
}

pub fn parse_ytdlp_update_output(
    stdout: &str,
    stderr: &str,
    success: bool,
) -> Result<YtdlpUpdateResult, ToolError> {
    let combined = combine_streams(stdout, stderr);
    if !success {
        let detail = if combined.is_empty() {
            "yt-dlp -U başarısız oldu".to_string()
        } else {
            last_non_empty_line(&combined)
                .unwrap_or("yt-dlp -U başarısız oldu")
                .to_string()
        };
        return Err(ToolError::ProcessFailed(detail));
    }

    let previous_version = extract_prefixed_value(&combined, "Current version:");
    let latest_version = extract_prefixed_value(&combined, "Latest version:");
    let updated_to = extract_updated_version(&combined);
    let lower = combined.to_ascii_lowercase();
    let already_up_to_date = lower.contains("up to date") || lower.contains("up-to-date");
    let updated = !already_up_to_date
        && (updated_to.is_some()
            || lower.contains("updated yt-dlp")
            || lower.contains("updating to"));
    let current_version = updated_to
        .or(latest_version)
        .or_else(|| previous_version.clone());

    let summary = if already_up_to_date {
        match &current_version {
            Some(ver) => format!("yt-dlp zaten güncel ({ver})"),
            None => "yt-dlp zaten güncel".to_string(),
        }
    } else if updated {
        match &current_version {
            Some(ver) => format!("yt-dlp güncellendi: {ver}"),
            None => "yt-dlp başarıyla güncellendi".to_string(),
        }
    } else {
        last_non_empty_line(&combined)
            .unwrap_or("yt-dlp güncelleme kontrolü tamamlandı")
            .to_string()
    };

    Ok(YtdlpUpdateResult {
        updated,
        already_up_to_date,
        previous_version,
        current_version,
        summary,
    })
}

pub async fn update_ytdlp(
    yt_dlp_path: &Path,
    job: &ProcessJob,
    progress_tx: Option<&watch::Sender<YtdlpUpdateProgress>>,
) -> Result<YtdlpUpdateResult, ToolError> {
    if !yt_dlp_path.is_file() {
        return Err(ToolError::ToolMissing(format!(
            "{YTDLP_EXE_NAME} bulunamadı: {}",
            yt_dlp_path.display()
        )));
    }

    emit_progress(
        progress_tx,
        "checking",
        "yt-dlp güncellemesi kontrol ediliyor...",
        false,
    );

    let mut cmd = Command::new(yt_dlp_path);
    cmd.args(build_update_args())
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

    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| ToolError::ProcessFailed("yt-dlp stdout pipe missing".to_string()))?;
    let stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| ToolError::ProcessFailed("yt-dlp stderr pipe missing".to_string()))?;

    let tx_out = progress_tx.cloned();
    let stdout_task = tokio::spawn(read_stream_lines(stdout_pipe, tx_out, false));
    let tx_err = progress_tx.cloned();
    let stderr_task = tokio::spawn(read_stream_lines(stderr_pipe, tx_err, true));

    let status =
        match tokio::time::timeout(Duration::from_secs(UPDATE_TIMEOUT_SECS), child.wait()).await {
            Ok(res) => res?,
            Err(_) => {
                if let Some(pid) = child_pid {
                    job.terminate_pid(pid);
                }
                let _ = child.kill().await;
                if let Some(pid) = child_pid {
                    job.release_pid(pid);
                }
                let _ = stdout_task.await;
                let _ = stderr_task.await;
                return Err(ToolError::Timeout {
                    tool: format!("{YTDLP_EXE_NAME} -U"),
                    secs: UPDATE_TIMEOUT_SECS,
                });
            }
        };
    if let Some(pid) = child_pid {
        job.release_pid(pid);
    }

    let stdout = stdout_task.await.unwrap_or_default();
    let stderr = stderr_task.await.unwrap_or_default();
    let result = parse_ytdlp_update_output(&stdout, &stderr, status.success())?;

    emit_progress(progress_tx, "done", &result.summary, true);
    tracing::info!(
        updated = result.updated,
        already_up_to_date = result.already_up_to_date,
        summary = %result.summary,
        "yt-dlp self-update finished"
    );
    Ok(result)
}

async fn read_stream_lines<R>(
    reader: R,
    progress_tx: Option<watch::Sender<YtdlpUpdateProgress>>,
    is_stderr: bool,
) -> String
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut lines = BufReader::new(reader).lines();
    let mut collected = String::new();
    while let Ok(Some(line)) = lines.next_line().await {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !collected.is_empty() {
            collected.push('\n');
        }
        collected.push_str(trimmed);
        if is_stderr {
            tracing::warn!(line = %trimmed, "yt-dlp -U stderr");
        } else {
            tracing::info!(line = %trimmed, "yt-dlp -U");
        }
        let stage = classify_stage(trimmed);
        emit_progress(progress_tx.as_ref(), stage, trimmed, false);
    }
    collected
}

fn classify_stage(line: &str) -> &'static str {
    let lower = line.to_ascii_lowercase();
    if lower.contains("updating to") || lower.contains("downloading") {
        "downloading"
    } else if lower.contains("updated") || lower.contains("up to date") {
        "finishing"
    } else {
        "checking"
    }
}

fn emit_progress(
    tx: Option<&watch::Sender<YtdlpUpdateProgress>>,
    stage: &str,
    message: &str,
    done: bool,
) {
    if let Some(sender) = tx {
        let _ = sender.send(YtdlpUpdateProgress {
            stage: stage.to_string(),
            message: message.to_string(),
            done,
        });
    }
}

fn combine_streams(stdout: &str, stderr: &str) -> String {
    match (stdout.trim(), stderr.trim()) {
        ("", "") => String::new(),
        (out, "") => out.to_string(),
        ("", err) => err.to_string(),
        (out, err) => format!("{out}\n{err}"),
    }
}

fn last_non_empty_line(text: &str) -> Option<&str> {
    text.lines().rev().map(str::trim).find(|l| !l.is_empty())
}

fn extract_prefixed_value(text: &str, prefix: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find_map(|line| {
            line.strip_prefix(prefix)
                .map(|rest| rest.trim().to_string())
        })
        .filter(|v| !v.is_empty())
}

fn extract_updated_version(text: &str) -> Option<String> {
    text.lines().map(str::trim).find_map(|line| {
        let lower = line.to_ascii_lowercase();
        if let Some(idx) = lower.find("updated yt-dlp to ") {
            let rest = line[idx + "updated yt-dlp to ".len()..].trim();
            if !rest.is_empty() {
                return Some(rest.to_string());
            }
        }
        None
    })
}
