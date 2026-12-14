use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;
use vela_core::media_select::{select_media_plan, RawMediaInfo, ResolvedMedia};
use vela_core::url::SafeHttpUrl;

use crate::error::ToolError;
use crate::win_job::{ProcessJob, CREATE_NO_WINDOW};

const RESOLVE_TIMEOUT_SECS: u64 = 45;

pub fn parse_ytdlp_json(raw_json: &[u8]) -> Result<ResolvedMedia, ToolError> {
    let info: RawMediaInfo = serde_json::from_slice(raw_json)?;
    select_media_plan(info).map_err(|e| match e {
        vela_core::error::CoreError::DrmProtected(msg) => ToolError::DrmProtected(msg),
        other => ToolError::Core(other),
    })
}

pub async fn resolve_url(
    yt_dlp_path: &std::path::Path,
    job: &ProcessJob,
    url: &SafeHttpUrl,
) -> Result<ResolvedMedia, ToolError> {
    if !yt_dlp_path.is_file() {
        return Err(ToolError::ToolMissing(format!(
            "yt-dlp.exe not found at {}",
            yt_dlp_path.display()
        )));
    }

    let mut cmd = Command::new(yt_dlp_path);
    cmd.args([
        "--dump-single-json",
        "--no-playlist",
        "--no-warnings",
        "--skip-download",
        "--",
        url.as_str(),
    ])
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
        Duration::from_secs(RESOLVE_TIMEOUT_SECS),
        child.wait_with_output(),
    )
    .await
    .map_err(|_| ToolError::Timeout {
        tool: "yt-dlp.exe".to_string(),
        secs: RESOLVE_TIMEOUT_SECS,
    })??;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let lower = stderr.to_ascii_lowercase();
        if lower.contains("drm")
            || lower.contains("widevine")
            || lower.contains("playready")
            || lower.contains("fairplay")
        {
            return Err(ToolError::DrmProtected(
                "bu içerik DRM ile korunuyor".to_string(),
            ));
        }
        return Err(ToolError::ProcessFailed(if stderr.is_empty() {
            format!("yt-dlp exit code {:?}", output.status.code())
        } else {
            stderr
        }));
    }

    parse_ytdlp_json(&output.stdout)
}
