#![forbid(unsafe_code)]

pub mod commands;
pub mod job_runner;
pub mod logging;
pub mod state;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use state::AppState;
use vela_engine::recovery::recover_interrupted_jobs;
use vela_store::Store;
use vela_tools::paths::ToolPaths;
use vela_tools::win_job::ProcessJob;

pub fn run() {
    let vela_data_dir = match resolve_vela_data_dir() {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("Vela initialization failed: {err}");
            return;
        }
    };

    match logging::init_logging(&vela_data_dir.join("logs")) {
        Ok(log_path) => {
            tracing::info!(
                version = env!("CARGO_PKG_VERSION"),
                log_path = %log_path.display(),
                "Vela starting"
            );
        }
        Err(err) => {
            eprintln!("Vela log initialization warning: {err}");
        }
    }

    let app_state = match build_app_state(&vela_data_dir) {
        Ok(s) => s,
        Err(err) => {
            tracing::error!(error = %err, "Vela initialization failed");
            eprintln!("Vela initialization failed: {err}");
            return;
        }
    };

    let res = tauri::Builder::default()
        .manage(app_state)
        .invoke_handler(tauri::generate_handler![
            commands::get_tool_status,
            commands::ensure_tools_installed,
            commands::get_transfer_settings,
            commands::update_transfer_settings,
            commands::resolve_url,
            commands::start_download,
            commands::pause_download,
            commands::resume_download,
            commands::cancel_download,
            commands::show_in_folder,
            commands::list_recent_jobs,
        ])
        .run(tauri::generate_context!());

    if let Err(err) = res {
        tracing::error!(error = %err, "Vela runtime error");
        eprintln!("Vela runtime error: {err}");
    }
}

fn resolve_vela_data_dir() -> Result<PathBuf, String> {
    let local_app_data = std::env::var_os("LOCALAPPDATA")
        .ok_or_else(|| "LOCALAPPDATA environment variable is missing".to_string())?;
    Ok(PathBuf::from(local_app_data).join("Vela"))
}

fn build_app_state(vela_data_dir: &Path) -> Result<AppState, String> {
    let db_path = vela_data_dir.join("vela.db");
    let tools = ToolPaths::from_bin_dir(vela_data_dir.join("bin"));

    let store = Arc::new(Store::open(&db_path).map_err(|e| e.to_string())?);
    match recover_interrupted_jobs(&store) {
        Ok(ids) if !ids.is_empty() => {
            tracing::info!(count = ids.len(), jobs = ?ids, "recovered interrupted jobs on startup");
        }
        Ok(_) => {}
        Err(err) => {
            tracing::warn!(error = %err, "failed to recover interrupted jobs on startup");
        }
    }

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
