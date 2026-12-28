use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::error::ToolError;

#[cfg(windows)]
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

#[derive(Debug, Clone)]
pub struct ToolPaths {
    pub bin_dir: PathBuf,
    pub yt_dlp: PathBuf,
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolStatus {
    pub bin_dir: String,
    pub yt_dlp_ready: bool,
    pub ffmpeg_ready: bool,
    pub ffprobe_ready: bool,
}

impl ToolStatus {
    pub fn all_ready(&self) -> bool {
        self.yt_dlp_ready && self.ffmpeg_ready && self.ffprobe_ready
    }
}

impl ToolPaths {
    pub fn default_local_appdata() -> Result<Self, ToolError> {
        let local_app_data = std::env::var_os("LOCALAPPDATA")
            .ok_or_else(|| ToolError::ToolMissing("LOCALAPPDATA env var is not set".to_string()))?;
        let bin_dir = PathBuf::from(local_app_data).join("Vela").join("bin");
        Ok(Self::from_bin_dir(bin_dir))
    }

    pub fn from_bin_dir(bin_dir: PathBuf) -> Self {
        Self {
            yt_dlp: bin_dir.join("yt-dlp.exe"),
            ffmpeg: bin_dir.join("ffmpeg.exe"),
            ffprobe: bin_dir.join("ffprobe.exe"),
            bin_dir,
        }
    }

    pub fn status(&self) -> ToolStatus {
        ToolStatus {
            bin_dir: self.bin_dir.to_string_lossy().into_owned(),
            yt_dlp_ready: self.yt_dlp.is_file(),
            ffmpeg_ready: self.ffmpeg.is_file(),
            ffprobe_ready: self.ffprobe.is_file(),
        }
    }
}

pub fn normalize_explorer_path(target: &Path) -> Result<PathBuf, ToolError> {
    let raw = target.to_string_lossy();
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('"') || trimmed.chars().any(|c| c.is_control()) {
        return Err(ToolError::ProcessFailed(
            "unsafe characters in explorer target path".to_string(),
        ));
    }
    if let Some(rest) = trimmed.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'\\'
        {
            return Ok(PathBuf::from(rest));
        }
        return Err(ToolError::ProcessFailed(
            "unsupported verbatim or UNC explorer path".to_string(),
        ));
    }
    if trimmed.starts_with(r"\\") || trimmed.starts_with("//") {
        return Err(ToolError::ProcessFailed(
            "UNC paths are not allowed in explorer target".to_string(),
        ));
    }
    Ok(target.to_path_buf())
}

pub fn open_in_explorer(target: &Path) -> Result<(), ToolError> {
    if !target.exists() {
        return Err(ToolError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("path does not exist: {}", target.display()),
        )));
    }
    let normalized = normalize_explorer_path(target)?;
    let raw = normalized.to_string_lossy();

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        let mut cmd = Command::new("explorer.exe");
        if normalized.is_file() {
            cmd.raw_arg(format!("/select,\"{raw}\""));
        } else {
            cmd.arg(&normalized);
        }
        cmd.creation_flags(CREATE_BREAKAWAY_FROM_JOB);
        cmd.spawn()?;
        Ok(())
    }

    #[cfg(not(windows))]
    {
        let _ = raw;
        Err(ToolError::ProcessFailed(
            "explorer is only supported on Windows".to_string(),
        ))
    }
}

pub(crate) fn is_retryable_rename_err(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::WouldBlock
    ) || matches!(err.raw_os_error(), Some(32) | Some(33))
}
