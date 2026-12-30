use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use vela_core::bridge::{ChromeExtensionId, NATIVE_HOST_NAME};
use vela_core::platform::BRIDGE_EXE_NAME;

use crate::error::BridgeError;

pub const CHROME_NMH_KEY: &str = r"Software\Google\Chrome\NativeMessagingHosts\com.vela.bridge";
pub const EDGE_NMH_KEY: &str = r"Software\Microsoft\Edge\NativeMessagingHosts\com.vela.bridge";

/// Returns true when `path` is a regular file that can be executed directly.
///
/// On Unix the executable permission bit is required (browsers spawn the native
/// messaging host without a shell); on Windows a regular file is sufficient.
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

/// Chromium-family config directories (relative to `$XDG_CONFIG_HOME`) on Unix.
#[cfg(not(windows))]
const CHROME_CONFIG_DIRS: &[&str] = &["google-chrome", "chromium", "BraveSoftware/Brave-Browser"];
#[cfg(not(windows))]
const EDGE_CONFIG_DIR: &str = "microsoft-edge";
#[cfg(not(windows))]
const NATIVE_MESSAGING_HOSTS_DIR: &str = "NativeMessagingHosts";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeHostManifest {
    pub name: String,
    pub description: String,
    pub path: String,
    #[serde(rename = "type")]
    pub host_type: String,
    pub allowed_origins: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeRegistrationStatus {
    pub chrome_registered: bool,
    pub edge_registered: bool,
    pub manifest_exists: bool,
    pub manifest_path: String,
    pub registered_exe_path: Option<String>,
    pub extension_ids: Vec<String>,
}

impl BridgeRegistrationStatus {
    pub fn is_registered(&self) -> bool {
        (self.chrome_registered || self.edge_registered)
            && self.manifest_exists
            && !self.extension_ids.is_empty()
    }
}

pub fn default_manifest_path(vela_data_dir: &Path) -> PathBuf {
    vela_data_dir
        .join("bridge")
        .join(format!("{NATIVE_HOST_NAME}.json"))
}

pub fn build_host_manifest(
    bridge_exe: &Path,
    extension_ids: &[ChromeExtensionId],
) -> Result<NativeHostManifest, BridgeError> {
    if extension_ids.is_empty() {
        return Err(BridgeError::Registry(
            "en az bir geçerli Chrome uzantı kimliği gereklidir".to_string(),
        ));
    }
    let exe_str = bridge_exe.to_string_lossy().into_owned();
    if exe_str.trim().is_empty() {
        return Err(BridgeError::Registry(format!(
            "{BRIDGE_EXE_NAME} yolu boş olamaz"
        )));
    }

    let mut allowed_origins: Vec<String> = extension_ids
        .iter()
        .map(ChromeExtensionId::allowed_origin)
        .collect();
    allowed_origins.sort();
    allowed_origins.dedup();

    Ok(NativeHostManifest {
        name: NATIVE_HOST_NAME.to_string(),
        description: "Vela Native Messaging Host".to_string(),
        path: exe_str,
        host_type: "stdio".to_string(),
        allowed_origins,
    })
}

pub fn render_host_manifest_json(manifest: &NativeHostManifest) -> Result<String, BridgeError> {
    Ok(serde_json::to_string_pretty(manifest)?)
}

pub fn write_host_manifest_file(
    manifest_path: &Path,
    manifest: &NativeHostManifest,
) -> Result<(), BridgeError> {
    if let Some(parent) = manifest_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = render_host_manifest_json(manifest)?;
    let tmp = manifest_path.with_extension("json.tmp");
    std::fs::write(&tmp, json.as_bytes())?;
    std::fs::rename(&tmp, manifest_path)?;
    Ok(())
}

pub fn read_registered_extension_ids(manifest_path: &Path) -> Result<Vec<String>, BridgeError> {
    if !manifest_path.is_file() {
        return Ok(Vec::new());
    }
    let raw = std::fs::read_to_string(manifest_path)?;
    let parsed: NativeHostManifest = serde_json::from_str(&raw)?;
    let mut ids = Vec::new();
    for origin in parsed.allowed_origins {
        if let Some(rest) = origin.strip_prefix("chrome-extension://") {
            let trimmed = rest.trim_end_matches('/');
            if let Ok(valid) = ChromeExtensionId::parse(trimmed) {
                ids.push(valid.as_str().to_string());
            }
        }
    }
    Ok(ids)
}

pub fn merge_registered_extension_ids(
    existing: &[String],
    next: &ChromeExtensionId,
) -> Vec<ChromeExtensionId> {
    let mut merged: Vec<ChromeExtensionId> = existing
        .iter()
        .filter_map(|raw| ChromeExtensionId::parse(raw).ok())
        .collect();
    if !merged.iter().any(|id| id == next) {
        merged.push(next.clone());
    }
    merged
}

pub fn register_native_host(
    vela_data_dir: &Path,
    bridge_exe: &Path,
    extension_id: &ChromeExtensionId,
) -> Result<BridgeRegistrationStatus, BridgeError> {
    if !is_executable_file(bridge_exe) {
        return Err(BridgeError::Launch(format!(
            "{BRIDGE_EXE_NAME} bulunamadı: {}",
            bridge_exe.display()
        )));
    }
    let manifest_path = default_manifest_path(vela_data_dir);
    let existing_ids = read_registered_extension_ids(&manifest_path).unwrap_or_default();
    let all_ids = merge_registered_extension_ids(&existing_ids, extension_id);
    let manifest = build_host_manifest(bridge_exe, &all_ids)?;
    write_host_manifest_file(&manifest_path, &manifest)?;

    #[cfg(windows)]
    {
        write_hkcu_manifest_path(CHROME_NMH_KEY, &manifest_path)?;
        write_hkcu_manifest_path(EDGE_NMH_KEY, &manifest_path)?;
        query_registration_status(vela_data_dir)
    }

    #[cfg(not(windows))]
    {
        let config_home = env_config_home().ok_or_else(|| {
            BridgeError::Registry(
                "XDG_CONFIG_HOME veya HOME ortam değişkeni tanımlı değil".to_string(),
            )
        })?;
        install_unix_browser_manifests(&config_home, &manifest)?;
        query_registration_status_in_config_home(vela_data_dir, &config_home)
    }
}

/// Registers the host and writes browser manifests under an explicit XDG config home.
#[cfg(not(windows))]
pub fn register_native_host_in_config_home(
    vela_data_dir: &Path,
    bridge_exe: &Path,
    extension_id: &ChromeExtensionId,
    config_home: &Path,
) -> Result<BridgeRegistrationStatus, BridgeError> {
    if !is_executable_file(bridge_exe) {
        return Err(BridgeError::Launch(format!(
            "{BRIDGE_EXE_NAME} bulunamadı: {}",
            bridge_exe.display()
        )));
    }
    let manifest_path = default_manifest_path(vela_data_dir);
    let existing_ids = read_registered_extension_ids(&manifest_path).unwrap_or_default();
    let all_ids = merge_registered_extension_ids(&existing_ids, extension_id);
    let manifest = build_host_manifest(bridge_exe, &all_ids)?;
    write_host_manifest_file(&manifest_path, &manifest)?;
    install_unix_browser_manifests(config_home, &manifest)?;
    query_registration_status_in_config_home(vela_data_dir, config_home)
}

pub fn unregister_native_host(
    vela_data_dir: &Path,
) -> Result<BridgeRegistrationStatus, BridgeError> {
    let manifest_path = default_manifest_path(vela_data_dir);
    if manifest_path.is_file() {
        let _ = std::fs::remove_file(&manifest_path);
    }

    #[cfg(windows)]
    {
        delete_hkcu_key(CHROME_NMH_KEY)?;
        delete_hkcu_key(EDGE_NMH_KEY)?;
        query_registration_status(vela_data_dir)
    }

    #[cfg(not(windows))]
    {
        if let Some(config_home) = env_config_home() {
            remove_unix_browser_manifests(&config_home);
        }
        query_registration_status(vela_data_dir)
    }
}

/// Unregisters the host and removes browser manifests under an explicit XDG config home.
#[cfg(not(windows))]
pub fn unregister_native_host_in_config_home(
    vela_data_dir: &Path,
    config_home: &Path,
) -> Result<BridgeRegistrationStatus, BridgeError> {
    let manifest_path = default_manifest_path(vela_data_dir);
    if manifest_path.is_file() {
        let _ = std::fs::remove_file(&manifest_path);
    }
    remove_unix_browser_manifests(config_home);
    query_registration_status_in_config_home(vela_data_dir, config_home)
}

pub fn query_registration_status(
    vela_data_dir: &Path,
) -> Result<BridgeRegistrationStatus, BridgeError> {
    let manifest_path = default_manifest_path(vela_data_dir);
    let (manifest_exists, extension_ids, registered_exe_path) =
        read_manifest_status(&manifest_path)?;

    #[cfg(windows)]
    let (chrome_registered, edge_registered) = {
        let expected = manifest_path.to_string_lossy();
        (
            read_hkcu_default(CHROME_NMH_KEY)
                .is_some_and(|v| v.eq_ignore_ascii_case(expected.as_ref())),
            read_hkcu_default(EDGE_NMH_KEY)
                .is_some_and(|v| v.eq_ignore_ascii_case(expected.as_ref())),
        )
    };

    #[cfg(not(windows))]
    let (chrome_registered, edge_registered) =
        unix_browser_registration(env_config_home().as_deref(), registered_exe_path.as_deref());

    Ok(BridgeRegistrationStatus {
        chrome_registered,
        edge_registered,
        manifest_exists,
        manifest_path: manifest_path.to_string_lossy().into_owned(),
        registered_exe_path,
        extension_ids,
    })
}

#[cfg(not(windows))]
pub fn query_registration_status_in_config_home(
    vela_data_dir: &Path,
    config_home: &Path,
) -> Result<BridgeRegistrationStatus, BridgeError> {
    let manifest_path = default_manifest_path(vela_data_dir);
    let (manifest_exists, extension_ids, registered_exe_path) =
        read_manifest_status(&manifest_path)?;
    let (chrome_registered, edge_registered) =
        unix_browser_registration(Some(config_home), registered_exe_path.as_deref());
    Ok(BridgeRegistrationStatus {
        chrome_registered,
        edge_registered,
        manifest_exists,
        manifest_path: manifest_path.to_string_lossy().into_owned(),
        registered_exe_path,
        extension_ids,
    })
}

fn read_manifest_status(
    manifest_path: &Path,
) -> Result<(bool, Vec<String>, Option<String>), BridgeError> {
    let manifest_exists = manifest_path.is_file();
    let (extension_ids, registered_exe_path) = if manifest_exists {
        let raw = std::fs::read_to_string(manifest_path)?;
        match serde_json::from_str::<NativeHostManifest>(&raw) {
            Ok(m) => {
                let ids = m
                    .allowed_origins
                    .iter()
                    .filter_map(|o| {
                        o.strip_prefix("chrome-extension://")
                            .map(|r| r.trim_end_matches('/').to_string())
                    })
                    .filter(|s| ChromeExtensionId::parse(s).is_ok())
                    .collect();
                (ids, Some(m.path))
            }
            Err(_) => (Vec::new(), None),
        }
    } else {
        (Vec::new(), None)
    };
    Ok((manifest_exists, extension_ids, registered_exe_path))
}

#[cfg(not(windows))]
fn env_config_home() -> Option<PathBuf> {
    let xdg = std::env::var_os("XDG_CONFIG_HOME");
    let home = std::env::var_os("HOME");
    vela_core::platform::resolve_xdg_config_home(xdg.as_deref(), home.as_deref())
}

/// Browser manifest locations as `(is_edge, manifest_file_path)` under `config_home`.
#[cfg(not(windows))]
fn unix_browser_manifest_paths(config_home: &Path) -> Vec<(bool, PathBuf)> {
    let file = format!("{NATIVE_HOST_NAME}.json");
    let mut paths: Vec<(bool, PathBuf)> = CHROME_CONFIG_DIRS
        .iter()
        .map(|dir| {
            (
                false,
                config_home
                    .join(dir)
                    .join(NATIVE_MESSAGING_HOSTS_DIR)
                    .join(&file),
            )
        })
        .collect();
    paths.push((
        true,
        config_home
            .join(EDGE_CONFIG_DIR)
            .join(NATIVE_MESSAGING_HOSTS_DIR)
            .join(&file),
    ));
    paths
}

#[cfg(not(windows))]
fn install_unix_browser_manifests(
    config_home: &Path,
    manifest: &NativeHostManifest,
) -> Result<(), BridgeError> {
    let all = unix_browser_manifest_paths(config_home);
    // Install into browsers that exist on this machine; if none is detected, target Chrome.
    let installed: Vec<(bool, PathBuf)> = all
        .iter()
        .filter(|(_, path)| {
            path.parent()
                .and_then(Path::parent)
                .is_some_and(Path::is_dir)
        })
        .cloned()
        .collect();
    if installed.is_empty() {
        if let Some(first) = all.first() {
            write_host_manifest_file(&first.1, manifest)?;
        }
        return Ok(());
    }
    for (_, path) in installed {
        write_host_manifest_file(&path, manifest)?;
    }
    Ok(())
}

#[cfg(not(windows))]
fn remove_unix_browser_manifests(config_home: &Path) {
    for (_, path) in unix_browser_manifest_paths(config_home) {
        if path.is_file() {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(not(windows))]
fn unix_browser_registration(
    config_home: Option<&Path>,
    registered_exe_path: Option<&str>,
) -> (bool, bool) {
    let (Some(config_home), Some(expected_exe)) = (config_home, registered_exe_path) else {
        return (false, false);
    };
    let mut chrome = false;
    let mut edge = false;
    for (is_edge, path) in unix_browser_manifest_paths(config_home) {
        let matches = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<NativeHostManifest>(&raw).ok())
            .is_some_and(|m| m.path == expected_exe && !m.allowed_origins.is_empty());
        if matches {
            if is_edge {
                edge = true;
            } else {
                chrome = true;
            }
        }
    }
    (chrome, edge)
}

#[cfg(windows)]
fn write_hkcu_manifest_path(subkey: &str, manifest_path: &Path) -> Result<(), BridgeError> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (key, _) = hkcu
        .create_subkey(subkey)
        .map_err(|e| BridgeError::Registry(format!("{subkey}: {e}")))?;
    let val = manifest_path.to_string_lossy().into_owned();
    key.set_value("", &val)
        .map_err(|e| BridgeError::Registry(format!("{subkey}: {e}")))?;
    Ok(())
}

#[cfg(windows)]
fn read_hkcu_default(subkey: &str) -> Option<String> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let key = hkcu.open_subkey(subkey).ok()?;
    key.get_value::<String, _>("").ok()
}

#[cfg(windows)]
fn delete_hkcu_key(subkey: &str) -> Result<(), BridgeError> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    match hkcu.delete_subkey_all(subkey) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(BridgeError::Registry(format!("{subkey}: {err}"))),
    }
}
