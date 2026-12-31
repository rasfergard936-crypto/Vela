use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;
use vela_core::bridge::{redact_sensitive_log_text, redact_url_for_log};
use vela_core::media_select::{select_media_plan_for_profile, RawMediaInfo, ResolvedMedia};
use vela_core::types::FormatProfile;
use vela_core::url::SafeHttpUrl;

use vela_core::platform::YTDLP_EXE_NAME;

use crate::error::ToolError;
use crate::win_job::ProcessJob;

const RESOLVE_TIMEOUT_SECS: u64 = 45;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsRuntimeKind {
    Deno,
    Node,
    Bun,
    QuickJs,
}

impl JsRuntimeKind {
    pub fn yt_dlp_name(self) -> &'static str {
        match self {
            Self::Deno => "deno",
            Self::Node => "node",
            Self::Bun => "bun",
            Self::QuickJs => "quickjs",
        }
    }

    fn executable_names(self) -> &'static [&'static str] {
        #[cfg(windows)]
        {
            match self {
                Self::Deno => &["deno.exe"],
                Self::Node => &["node.exe"],
                Self::Bun => &["bun.exe"],
                Self::QuickJs => &["qjs.exe", "quickjs.exe"],
            }
        }
        #[cfg(not(windows))]
        {
            match self {
                Self::Deno => &["deno"],
                Self::Node => &["node"],
                Self::Bun => &["bun"],
                Self::QuickJs => &["qjs", "quickjs"],
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedJsRuntime {
    pub kind: JsRuntimeKind,
    pub path: PathBuf,
}

impl DetectedJsRuntime {
    pub fn to_ytdlp_arg(&self) -> String {
        format!("{}:{}", self.kind.yt_dlp_name(), self.path.display())
    }
}

pub fn detect_js_runtimes_in_dirs(search_dirs: &[PathBuf]) -> Vec<DetectedJsRuntime> {
    let order = [
        JsRuntimeKind::Deno,
        JsRuntimeKind::Node,
        JsRuntimeKind::Bun,
        JsRuntimeKind::QuickJs,
    ];
    let mut found = Vec::new();
    for kind in order {
        if let Some(path) = find_first_runtime(kind, search_dirs) {
            found.push(DetectedJsRuntime { kind, path });
        }
    }
    found
}

fn find_first_runtime(kind: JsRuntimeKind, search_dirs: &[PathBuf]) -> Option<PathBuf> {
    for dir in search_dirs {
        for exe in kind.executable_names() {
            let candidate = dir.join(exe);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

pub fn detect_js_runtimes() -> Vec<DetectedJsRuntime> {
    let mut dirs = Vec::new();
    if let Some(path_var) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path_var));
    }
    append_standard_runtime_dirs(&mut dirs);
    detect_js_runtimes_in_dirs(&dirs)
}

fn append_standard_runtime_dirs(dirs: &mut Vec<PathBuf>) {
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let base = PathBuf::from(local);
            dirs.push(base.join("Vela").join("bin"));
            dirs.push(base.join("Programs").join("nodejs"));
            dirs.push(base.join("Programs").join("quickjs"));
        }
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            let base = PathBuf::from(profile);
            dirs.push(base.join(".deno").join("bin"));
            dirs.push(base.join(".bun").join("bin"));
        }
        for var in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(pf) = std::env::var_os(var) {
                dirs.push(PathBuf::from(pf).join("nodejs"));
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = dirs;
        if let Some(home) = std::env::var_os("HOME") {
            let base = PathBuf::from(home);
            dirs.push(base.join(".deno").join("bin"));
            dirs.push(base.join(".bun").join("bin"));
            dirs.push(base.join(".local").join("bin"));
        }
        dirs.push(PathBuf::from("/usr/local/bin"));
    }
}

pub fn build_resolve_args(url: &SafeHttpUrl, runtimes: &[DetectedJsRuntime]) -> Vec<String> {
    let mut args = vec![
        "--ignore-config".to_string(),
        "--dump-single-json".to_string(),
        "--no-playlist".to_string(),
        "--skip-download".to_string(),
    ];
    for rt in runtimes {
        args.push("--js-runtimes".to_string());
        args.push(rt.to_ytdlp_arg());
    }
    args.push("--".to_string());
    args.push(url.as_str().to_string());
    args
}

pub fn parse_ytdlp_json(raw_json: &[u8]) -> Result<ResolvedMedia, ToolError> {
    parse_ytdlp_json_for_profile(raw_json, FormatProfile::Mp4Universal, None)
}

pub fn parse_ytdlp_json_for_profile(
    raw_json: &[u8],
    profile: FormatProfile,
    source_url: Option<&SafeHttpUrl>,
) -> Result<ResolvedMedia, ToolError> {
    let info: RawMediaInfo = serde_json::from_slice(raw_json)?;
    select_media_plan_for_profile(info, profile, source_url).map_err(|e| match e {
        vela_core::error::CoreError::DrmProtected(msg) => ToolError::DrmProtected(msg),
        other => ToolError::Core(other),
    })
}

pub async fn resolve_url(
    yt_dlp_path: &std::path::Path,
    job: &ProcessJob,
    url: &SafeHttpUrl,
) -> Result<ResolvedMedia, ToolError> {
    resolve_url_for_profile(yt_dlp_path, job, url, FormatProfile::Mp4Universal).await
}

pub async fn resolve_raw_info(
    yt_dlp_path: &std::path::Path,
    job: &ProcessJob,
    url: &SafeHttpUrl,
) -> Result<RawMediaInfo, ToolError> {
    if !yt_dlp_path.is_file() {
        return Err(ToolError::ToolMissing(format!(
            "{YTDLP_EXE_NAME} not found at {}",
            yt_dlp_path.display()
        )));
    }

    let runtimes = detect_js_runtimes();
    let safe_url = redact_url_for_log(url.as_str());
    if runtimes.is_empty() {
        tracing::warn!(url = %safe_url, "no JS runtime (deno/node/bun/quickjs) detected for yt-dlp");
    } else {
        let summary: Vec<String> = runtimes
            .iter()
            .map(DetectedJsRuntime::to_ytdlp_arg)
            .collect();
        tracing::info!(url = %safe_url, runtimes = ?summary, "passing JS runtimes to yt-dlp");
    }

    let args = build_resolve_args(url, &runtimes);
    let mut cmd = Command::new(yt_dlp_path);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    job.configure_command(&mut cmd);

    let mut child = cmd.spawn()?;
    let pid = child.id();
    if let Some(pid) = pid {
        if let Err(err) = job.assign_pid(pid) {
            let _ = child.kill().await;
            return Err(err);
        }
    }

    let wait_result = tokio::time::timeout(
        Duration::from_secs(RESOLVE_TIMEOUT_SECS),
        child.wait_with_output(),
    )
    .await;
    let output = match wait_result {
        Ok(res) => {
            if let Some(pid) = pid {
                job.release_pid(pid);
            }
            res?
        }
        Err(_) => {
            if let Some(pid) = pid {
                job.terminate_pid(pid);
                job.release_pid(pid);
            }
            return Err(ToolError::Timeout {
                tool: YTDLP_EXE_NAME.to_string(),
                secs: RESOLVE_TIMEOUT_SECS,
            });
        }
    };

    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if !stderr.is_empty() {
        log_ytdlp_stderr(url, &stderr);
    }

    if !output.status.success() {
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

    Ok(serde_json::from_slice(&output.stdout)?)
}

pub async fn resolve_url_for_profile(
    yt_dlp_path: &std::path::Path,
    job: &ProcessJob,
    url: &SafeHttpUrl,
    profile: FormatProfile,
) -> Result<ResolvedMedia, ToolError> {
    let info = resolve_raw_info(yt_dlp_path, job, url).await?;
    select_media_plan_for_profile(info, profile, Some(url)).map_err(|e| match e {
        vela_core::error::CoreError::DrmProtected(msg) => ToolError::DrmProtected(msg),
        other => ToolError::Core(other),
    })
}

pub(crate) fn log_ytdlp_stderr(url: &SafeHttpUrl, stderr: &str) {
    let safe_url = redact_url_for_log(url.as_str());
    for raw_line in stderr.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let safe_line = redact_sensitive_log_text(line);
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("error:") {
            tracing::error!(url = %safe_url, line = %safe_line, "yt-dlp error");
        } else if lower.starts_with("warning:") {
            tracing::warn!(url = %safe_url, line = %safe_line, "yt-dlp warning");
        } else {
            tracing::debug!(url = %safe_url, line = %safe_line, "yt-dlp stderr");
        }
    }
}
