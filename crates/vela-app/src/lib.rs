#![forbid(unsafe_code)]

pub mod commands;
pub mod download_stage;
pub mod pipeline;
pub mod state;

use std::path::PathBuf;
use std::sync::Arc;

use state::AppState;
use vela_store::Store;
use vela_tools::paths::ToolPaths;
use vela_tools::win_job::ProcessJob;

pub fn run() {
    let app_state = match build_app_state() {
        Ok(s) => s,
        Err(err) => {
            eprintln!("Vela initialization failed: {err}");
            return;
        }
    };

    let res = tauri::Builder::default()
        .manage(app_state)
        .invoke_handler(tauri::generate_handler![
            commands::get_tool_status,
            commands::ensure_tools_installed,
            commands::resolve_url,
            commands::start_download,
            commands::cancel_download,
            commands::show_in_folder,
            commands::list_recent_jobs,
        ])
        .run(tauri::generate_context!());

    if let Err(err) = res {
        eprintln!("Vela runtime error: {err}");
    }
}

fn build_app_state() -> Result<AppState, String> {
    let local_app_data = std::env::var_os("LOCALAPPDATA")
        .ok_or_else(|| "LOCALAPPDATA environment variable is missing".to_string())?;
    let vela_data_dir = PathBuf::from(local_app_data).join("Vela");
    let db_path = vela_data_dir.join("vela.db");
    let tools = ToolPaths::from_bin_dir(vela_data_dir.join("bin"));

    let store = Arc::new(Store::open(&db_path).map_err(|e| e.to_string())?);
    let process_job = Arc::new(ProcessJob::new().map_err(|e| e.to_string())?);
    let default_output_dir = default_downloads_dir();
    let _ = std::fs::create_dir_all(&default_output_dir);

    Ok(AppState::new(store, tools, process_job, default_output_dir))
}

fn default_downloads_dir() -> PathBuf {
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        return PathBuf::from(profile).join("Downloads").join("Vela");
    }
    std::env::temp_dir().join("VelaDownloads")
}
