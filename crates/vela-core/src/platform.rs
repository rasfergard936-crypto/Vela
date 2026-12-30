//! Pure, platform-aware naming and directory resolution helpers shared by the app,
//! the browser bridge and the external-tool layer. No filesystem or environment access
//! happens here; callers pass environment values in explicitly.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

const APP_DIR_NAME: &str = "Vela";

pub const EXE_SUFFIX: &str = if cfg!(windows) { ".exe" } else { "" };

pub const VELA_APP_EXE_NAME: &str = if cfg!(windows) { "Vela.exe" } else { "Vela" };
pub const BRIDGE_EXE_NAME: &str = if cfg!(windows) {
    "vela-bridge.exe"
} else {
    "vela-bridge"
};
pub const YTDLP_EXE_NAME: &str = if cfg!(windows) {
    "yt-dlp.exe"
} else {
    "yt-dlp"
};
pub const FFMPEG_EXE_NAME: &str = if cfg!(windows) {
    "ffmpeg.exe"
} else {
    "ffmpeg"
};
pub const FFPROBE_EXE_NAME: &str = if cfg!(windows) {
    "ffprobe.exe"
} else {
    "ffprobe"
};

/// Resolves the per-user Vela data directory from environment values.
///
/// * Windows: `%LOCALAPPDATA%\Vela`
/// * Unix: `$XDG_DATA_HOME/Vela` when `XDG_DATA_HOME` is absolute, otherwise `$HOME/.local/share/Vela`
pub fn resolve_vela_data_dir(
    local_appdata: Option<&OsStr>,
    xdg_data_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let _ = (xdg_data_home, home);
        non_empty(local_appdata).map(|base| Path::new(base).join(APP_DIR_NAME))
    }
    #[cfg(not(windows))]
    {
        let _ = local_appdata;
        if let Some(xdg) = non_empty(xdg_data_home).filter(|v| Path::new(v).is_absolute()) {
            return Some(Path::new(xdg).join(APP_DIR_NAME));
        }
        let home = non_empty(home)?;
        Some(
            Path::new(home)
                .join(".local")
                .join("share")
                .join(APP_DIR_NAME),
        )
    }
}

/// Resolves the XDG config home: absolute `$XDG_CONFIG_HOME` or `$HOME/.config`.
#[cfg(not(windows))]
pub fn resolve_xdg_config_home(
    xdg_config_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(xdg) = non_empty(xdg_config_home).filter(|v| Path::new(v).is_absolute()) {
        return Some(PathBuf::from(xdg));
    }
    non_empty(home).map(|h| Path::new(h).join(".config"))
}

/// Parses `XDG_DOWNLOAD_DIR` from the contents of `~/.config/user-dirs.dirs`.
///
/// Returns `None` when the key is missing, relative, or uses an unset `$HOME`.
#[cfg(not(windows))]
pub fn parse_xdg_download_dir(contents: &str, home: Option<&OsStr>) -> Option<PathBuf> {
    for line in contents.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(rest) = line.strip_prefix("XDG_DOWNLOAD_DIR=") else {
            continue;
        };
        let raw = rest.trim().trim_matches('"');
        if raw.is_empty() {
            continue;
        }
        let expanded = if raw == "$HOME" || raw.starts_with("$HOME/") {
            let mut path = PathBuf::from(home?);
            let suffix = raw.trim_start_matches("$HOME").trim_start_matches('/');
            if !suffix.is_empty() {
                path.push(suffix);
            }
            path
        } else {
            PathBuf::from(raw)
        };
        if expanded.is_absolute() {
            return Some(expanded);
        }
    }
    None
}

fn non_empty(value: Option<&OsStr>) -> Option<&OsStr> {
    value.filter(|v| !v.is_empty())
}
