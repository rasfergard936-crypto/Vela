use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, State};
use vela_bridge::registry::{
    default_manifest_path, is_executable_file, query_registration_status, register_native_host,
    unregister_native_host, BridgeRegistrationStatus,
};
use vela_core::bridge::ChromeExtensionId;
use vela_core::platform::BRIDGE_EXE_NAME;
use vela_tools::paths::open_in_explorer;

use crate::bridge::{process_pending_bridge_items, BridgeConsumeBatchDto};
use crate::state::AppState;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeStatusDto {
    pub registered: bool,
    pub chrome_registered: bool,
    pub edge_registered: bool,
    pub bridge_exe_found: bool,
    pub bridge_exe_name: String,
    pub bridge_exe_path: Option<String>,
    pub manifest_path: String,
    pub extension_ids: Vec<String>,
    pub extension_dir: Option<String>,
}

pub fn find_bridge_exe(exe_dir: &Path, vela_data_dir: &Path) -> Option<PathBuf> {
    let sibling = exe_dir.join(BRIDGE_EXE_NAME);
    if is_executable_file(&sibling) {
        return Some(sibling);
    }
    let in_data = vela_data_dir.join(BRIDGE_EXE_NAME);
    if is_executable_file(&in_data) {
        return Some(in_data);
    }
    let in_bin = vela_data_dir.join("bin").join(BRIDGE_EXE_NAME);
    if is_executable_file(&in_bin) {
        return Some(in_bin);
    }
    None
}

pub fn find_extension_dir(exe_dir: &Path) -> Option<PathBuf> {
    let sibling = exe_dir.join("extension");
    if sibling.join("manifest.json").is_file() {
        return Some(sibling);
    }
    for ancestor in exe_dir.ancestors() {
        let candidate = ancestor.join("extension");
        if candidate.join("manifest.json").is_file() {
            return Some(candidate);
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        for ancestor in cwd.ancestors() {
            let candidate = ancestor.join("extension");
            if candidate.join("manifest.json").is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn current_exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn assemble_status_dto(
    reg: BridgeRegistrationStatus,
    bridge_exe: Option<PathBuf>,
    extension_dir: Option<PathBuf>,
) -> BridgeStatusDto {
    BridgeStatusDto {
        registered: reg.is_registered(),
        chrome_registered: reg.chrome_registered,
        edge_registered: reg.edge_registered,
        bridge_exe_found: bridge_exe.is_some(),
        bridge_exe_name: BRIDGE_EXE_NAME.to_string(),
        bridge_exe_path: bridge_exe.map(|p| p.to_string_lossy().into_owned()),
        manifest_path: reg.manifest_path,
        extension_ids: reg.extension_ids,
        extension_dir: extension_dir.map(|p| p.to_string_lossy().into_owned()),
    }
}

#[tauri::command]
pub async fn get_bridge_status(state: State<'_, AppState>) -> Result<BridgeStatusDto, String> {
    let exe_dir = current_exe_dir();
    let bridge_exe = find_bridge_exe(&exe_dir, &state.vela_data_dir);
    let extension_dir = find_extension_dir(&exe_dir);
    let reg = query_registration_status(&state.vela_data_dir).unwrap_or(BridgeRegistrationStatus {
        chrome_registered: false,
        edge_registered: false,
        manifest_exists: false,
        manifest_path: default_manifest_path(&state.vela_data_dir)
            .to_string_lossy()
            .into_owned(),
        registered_exe_path: None,
        extension_ids: Vec::new(),
    });
    Ok(assemble_status_dto(reg, bridge_exe, extension_dir))
}

#[tauri::command]
pub async fn register_bridge_host(
    state: State<'_, AppState>,
    extension_id: String,
) -> Result<BridgeStatusDto, String> {
    let valid_id = ChromeExtensionId::parse(&extension_id).map_err(|e| e.to_string())?;
    let exe_dir = current_exe_dir();
    let bridge_exe = find_bridge_exe(&exe_dir, &state.vela_data_dir).ok_or_else(|| {
        format!("{BRIDGE_EXE_NAME} bulunamadı; lütfen önce köprü ikilisini derleyin.")
    })?;

    let reg = register_native_host(&state.vela_data_dir, &bridge_exe, &valid_id)
        .map_err(|e| e.to_string())?;
    tracing::info!(
        extension_id = %valid_id,
        chrome = reg.chrome_registered,
        edge = reg.edge_registered,
        "registered browser native messaging host"
    );
    Ok(assemble_status_dto(
        reg,
        Some(bridge_exe),
        find_extension_dir(&exe_dir),
    ))
}

#[tauri::command]
pub async fn unregister_bridge_host(state: State<'_, AppState>) -> Result<BridgeStatusDto, String> {
    let exe_dir = current_exe_dir();
    let bridge_exe = find_bridge_exe(&exe_dir, &state.vela_data_dir);
    let reg = unregister_native_host(&state.vela_data_dir).map_err(|e| e.to_string())?;
    tracing::info!("unregistered browser native messaging host");
    Ok(assemble_status_dto(
        reg,
        bridge_exe,
        find_extension_dir(&exe_dir),
    ))
}

#[tauri::command]
pub async fn open_extension_folder() -> Result<(), String> {
    let exe_dir = current_exe_dir();
    let ext_dir =
        find_extension_dir(&exe_dir).ok_or_else(|| "extension/ klasörü bulunamadı.".to_string())?;
    open_in_explorer(&ext_dir).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn consume_bridge_inbox(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<BridgeConsumeBatchDto, String> {
    Ok(process_pending_bridge_items(&app, &state).await)
}

#[cfg(test)]
mod tests {
    use super::{assemble_status_dto, BridgeRegistrationStatus};
    use vela_core::platform::BRIDGE_EXE_NAME;

    #[test]
    fn status_dto_reports_platform_bridge_exe_name() {
        let dto = assemble_status_dto(
            BridgeRegistrationStatus {
                chrome_registered: false,
                edge_registered: false,
                manifest_exists: false,
                manifest_path: "/tmp/com.vela.bridge.json".to_string(),
                registered_exe_path: None,
                extension_ids: Vec::new(),
            },
            None,
            None,
        );
        assert_eq!(dto.bridge_exe_name, BRIDGE_EXE_NAME);
    }
}
