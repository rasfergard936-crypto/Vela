use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use vela_core::platform::{
    resolve_vela_data_dir, FFMPEG_EXE_NAME, FFPROBE_EXE_NAME, YTDLP_EXE_NAME,
};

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
    /// Resolves `<per-user data dir>/bin` from the environment.
    ///
    /// * Windows: `%LOCALAPPDATA%\Vela\bin`
    /// * Linux/macOS: `$XDG_DATA_HOME/Vela/bin` or `$HOME/.local/share/Vela/bin`
    pub fn default_data_dir() -> Result<Self, ToolError> {
        let local_appdata = std::env::var_os("LOCALAPPDATA");
        let xdg_data_home = std::env::var_os("XDG_DATA_HOME");
        let home = std::env::var_os("HOME");
        let data_dir = resolve_vela_data_dir(
            local_appdata.as_deref(),
            xdg_data_home.as_deref(),
            home.as_deref(),
        )
        .ok_or_else(|| {
            ToolError::ToolMissing(
                "Vela data directory could not be resolved from the environment".to_string(),
            )
        })?;
        Ok(Self::from_bin_dir(data_dir.join("bin")))
    }

    pub fn from_bin_dir(bin_dir: PathBuf) -> Self {
        Self {
            yt_dlp: bin_dir.join(YTDLP_EXE_NAME),
            ffmpeg: bin_dir.join(FFMPEG_EXE_NAME),
            ffprobe: bin_dir.join(FFPROBE_EXE_NAME),
            bin_dir,
        }
    }

    pub fn status(&self) -> ToolStatus {
        ToolStatus {
            bin_dir: self.bin_dir.to_string_lossy().into_owned(),
            yt_dlp_ready: is_executable_file(&self.yt_dlp),
            ffmpeg_ready: is_executable_file(&self.ffmpeg),
            ffprobe_ready: is_executable_file(&self.ffprobe),
        }
    }
}

/// Returns true when `path` is a regular file that can be executed directly.
///
/// On Unix the executable permission bit is required (tools are spawned without a
/// shell); on Windows a regular file is sufficient.
pub fn is_executable_file(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|meta| meta.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub fn normalize_explorer_path(target: &Path) -> Result<PathBuf, ToolError> {
    let raw = target.to_string_lossy();
    let trimmed = raw.trim();
    let has_unsafe_windows_chars = {
        #[cfg(windows)]
        {
            trimmed.contains('"') || trimmed.chars().any(|c| c.is_control())
        }
        #[cfg(not(windows))]
        {
            false
        }
    };
    if trimmed.is_empty() || has_unsafe_windows_chars {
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

/// Reveals `target` in the platform file manager.
///
/// * Windows: opens Explorer with the file selected.
/// * Linux/macOS: opens the containing directory with `xdg-open` / `open`.
pub fn open_in_explorer(target: &Path) -> Result<(), ToolError> {
    if !target.exists() {
        return Err(ToolError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("path does not exist: {}", target.display()),
        )));
    }
    let normalized = normalize_explorer_path(target)?;

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        let raw = normalized.to_string_lossy();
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

    #[cfg(target_os = "macos")]
    {
        let opener = if normalized.is_dir() {
            normalized
        } else {
            normalized
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or(normalized)
        };
        Command::new("open")
            .arg(&opener)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        Ok(())
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let opener = if normalized.is_dir() {
            normalized
        } else {
            normalized
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or(normalized)
        };
        Command::new("xdg-open")
            .arg(&opener)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| {
                ToolError::ProcessFailed(format!(
                    "xdg-open could not be started to reveal {}: {e}",
                    opener.display()
                ))
            })?;
        Ok(())
    }

    #[cfg(not(any(windows, unix)))]
    {
        let _ = normalized;
        Err(ToolError::ProcessFailed(
            "opening a file manager is not supported on this platform".to_string(),
        ))
    }
}

pub(crate) fn is_retryable_rename_err(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::WouldBlock
    ) || matches!(err.raw_os_error(), Some(32) | Some(33))
}
