use std::path::{Path, PathBuf};

use vela_core::error::CoreError;
use vela_core::path::{validate_download_dir_rules, SafeDownloadDir, SanitizedFilename};

pub fn parse_safe_output_dir(dir: &Path) -> Result<SafeDownloadDir, CoreError> {
    let owned = forbidden_output_prefixes();
    let refs: Vec<&Path> = owned.iter().map(PathBuf::as_path).collect();
    SafeDownloadDir::parse(dir, &refs)
}

/// System and application directories that must never be used as a download target.
fn forbidden_output_prefixes() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let mut owned = Vec::new();
        for var in ["SystemRoot", "ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(val) = std::env::var_os(var) {
                owned.push(PathBuf::from(val));
            }
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            owned.push(PathBuf::from(local).join("Vela"));
        }
        if let Some(appdata) = std::env::var_os("APPDATA") {
            owned.push(
                PathBuf::from(appdata)
                    .join("Microsoft")
                    .join("Windows")
                    .join("Start Menu")
                    .join("Programs")
                    .join("Startup"),
            );
        }
        owned
    }

    #[cfg(not(windows))]
    {
        let mut owned = Vec::new();
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            let home = PathBuf::from(home);
            owned.push(home.join(".local"));
            owned.push(home.join(".config"));
            owned.push(home.join(".cache"));
        }
        if let Some(data) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            owned.push(PathBuf::from(data).join("Vela"));
        }
        if let Some(config) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            let config = PathBuf::from(config);
            owned.push(config.join("vela"));
            owned.push(config.join("autostart"));
        }
        owned
    }
}

pub fn validate_safe_output_dir(dir: &Path) -> Result<(), CoreError> {
    let _ = parse_safe_output_dir(dir)?;
    let _ = validate_download_dir_rules;
    Ok(())
}

pub fn allocate_unique_output_path(
    dir: &Path,
    sanitized: &SanitizedFilename,
    extension: &str,
) -> PathBuf {
    let base = sanitized.as_str();
    let candidate = dir.join(format!("{base}.{extension}"));
    if !candidate.exists() {
        return candidate;
    }
    for n in 2..10_000u32 {
        let next = dir.join(format!("{base} ({n}).{extension}"));
        if !next.exists() {
            return next;
        }
    }
    dir.join(format!("{base}_{}.{}", uuid::Uuid::new_v4(), extension))
}
