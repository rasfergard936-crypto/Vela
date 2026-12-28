use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use vela_core::bridge::{ChromeExtensionId, NATIVE_HOST_NAME};

use crate::error::BridgeError;

pub const CHROME_NMH_KEY: &str = r"Software\Google\Chrome\NativeMessagingHosts\com.vela.bridge";
pub const EDGE_NMH_KEY: &str = r"Software\Microsoft\Edge\NativeMessagingHosts\com.vela.bridge";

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
        return Err(BridgeError::Registry(
            "vela-bridge.exe yolu boş olamaz".to_string(),
        ));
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
    if !bridge_exe.is_file() {
        return Err(BridgeError::Launch(format!(
            "vela-bridge.exe bulunamadı: {}",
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
    }

    query_registration_status(vela_data_dir)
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
    }

    query_registration_status(vela_data_dir)
}

pub fn query_registration_status(
    vela_data_dir: &Path,
) -> Result<BridgeRegistrationStatus, BridgeError> {
    let manifest_path = default_manifest_path(vela_data_dir);
    let manifest_exists = manifest_path.is_file();
    let (extension_ids, registered_exe_path) = if manifest_exists {
        let raw = std::fs::read_to_string(&manifest_path)?;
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
    let (chrome_registered, edge_registered) = (false, false);

    Ok(BridgeRegistrationStatus {
        chrome_registered,
        edge_registered,
        manifest_exists,
        manifest_path: manifest_path.to_string_lossy().into_owned(),
        registered_exe_path,
        extension_ids,
    })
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
