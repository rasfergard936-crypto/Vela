#![forbid(unsafe_code)]

pub mod bridge;
pub mod commands;
pub mod commands_bridge;
pub mod commands_settings;
pub mod desktop;
pub mod job_runner;
pub mod logging;
pub mod rename;
pub mod settings;
pub mod state;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use desktop::{
    apply_window_theme, decide_window_close_action, reveal_main_window, setup_tray, CloseAction,
};
use settings::{load_app_settings, transfer_options_from_settings};
use state::AppState;
use tauri::{Manager, WindowEvent};
use vela_engine::rate_control::{BandwidthLimiter, RegulatorConfig};
use vela_engine::recovery::recover_interrupted_jobs;
use vela_engine::regulator::HostRegulator;
use vela_store::Store;
use vela_tools::paths::ToolPaths;
use vela_tools::win_job::ProcessJob;

// The secondary process must exit via the single-instance plugin before recovery.
struct StartupComplete;

fn recover_primary_instance(store: &Store) {
    match recover_interrupted_jobs(store) {
        Ok(ids) if !ids.is_empty() => {
            tracing::info!(count = ids.len(), jobs = ?ids, "recovered interrupted jobs on startup");
        }
        Ok(_) => {}
        Err(err) => {
            tracing::warn!(error = %err, "failed to recover interrupted jobs on startup");
        }
    }
    match store.release_all_pending_bridge_claims() {
        Ok(released) if released > 0 => {
            tracing::info!(released, "released stale pending bridge claims on startup");
        }
        Ok(_) => {}
        Err(err) => {
            tracing::warn!(error = %err, "failed to release pending bridge claims on startup");
        }
    }
    let _ = bridge::run_bridge_housekeeping(store, bridge::now_unix_ms());
}

pub fn run() {
    let vela_data_dir = match resolve_vela_data_dir() {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("Vela initialization failed: {err}");
            return;
        }
    };
    let log_dir = vela_data_dir.join("logs");

    match logging::init_logging(&log_dir) {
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

    let app_state = match build_app_state(&vela_data_dir, &log_dir) {
        Ok(s) => s,
        Err(err) => {
            tracing::error!(error = %err, "Vela initialization failed");
            eprintln!("Vela initialization failed: {err}");
            return;
        }
    };

    let res = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            tracing::info!("second instance focused existing window");
            reveal_main_window(app);
            // The initial UI drain handles requests arriving before setup finishes.
            if bridge::has_bridge_wakeup_arg(&argv) && app.try_state::<StartupComplete>().is_some()
            {
                tracing::info!("bridge wakeup requested via single-instance");
                bridge::spawn_bridge_wakeup_drain(app.clone());
            }
        }))
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .manage(app_state)
        .setup(|app| {
            recover_primary_instance(&app.state::<AppState>().store);
            app.manage(StartupComplete);
            bridge::spawn_bridge_housekeeping_task(app.handle().clone());
            if let Err(err) = setup_tray(app.handle()) {
                tracing::warn!(error = %err, "tray setup failed");
            }
            let st = app.state::<AppState>();
            let initial_settings = load_app_settings(&st.store, &st.default_output_dir);
            apply_window_theme(app.handle(), initial_settings.theme);
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let app = window.app_handle();
                let st = app.state::<AppState>();
                if decide_window_close_action(st.active_job_count(), st.is_quitting())
                    == CloseAction::HideToTray
                {
                    api.prevent_close();
                    let _ = window.hide();
                    tracing::info!(
                        active_jobs = st.active_job_count(),
                        "main window minimized to tray while downloads active"
                    );
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands_settings::get_tool_status,
            commands_settings::ensure_tools_installed,
            commands_settings::update_ytdlp,
            commands_settings::get_app_settings,
            commands_settings::update_app_settings,
            commands_settings::get_transfer_settings,
            commands_settings::update_transfer_settings,
            commands_settings::pick_download_dir,
            commands_settings::open_logs_folder,
            commands_bridge::get_bridge_status,
            commands_bridge::register_bridge_host,
            commands_bridge::unregister_bridge_host,
            commands_bridge::open_extension_folder,
            commands_bridge::consume_bridge_inbox,
            commands::resolve_url,
            commands::update_resolved_selection,
            commands::rename_resolved_media,
            commands::remove_resolved_media,
            commands::start_download,
            commands::pause_download,
            commands::resume_download,
            commands::cancel_download,
            commands::delete_job,
            commands::rename_job_title,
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
    let local_appdata = std::env::var_os("LOCALAPPDATA");
    let xdg_data_home = std::env::var_os("XDG_DATA_HOME");
    let home = std::env::var_os("HOME");
    vela_core::platform::resolve_vela_data_dir(
        local_appdata.as_deref(),
        xdg_data_home.as_deref(),
        home.as_deref(),
    )
    .ok_or_else(|| {
        "Vela veri klasörü belirlenemedi (Windows: LOCALAPPDATA, Linux: XDG_DATA_HOME veya HOME tanımlı değil)".to_string()
    })
}

fn build_app_state(vela_data_dir: &Path, log_dir: &Path) -> Result<AppState, String> {
    let db_path = vela_data_dir.join("vela.db");
    let tools = ToolPaths::from_bin_dir(vela_data_dir.join("bin"));

    let store = Arc::new(Store::open(&db_path).map_err(|e| e.to_string())?);
    let process_job = Arc::new(ProcessJob::new().map_err(|e| e.to_string())?);
    let default_output_dir = default_downloads_dir();
    let _ = std::fs::create_dir_all(&default_output_dir);
    let initial_settings = load_app_settings(&store, &default_output_dir);
    let transfer_opts = transfer_options_from_settings(&initial_settings);
    let regulator = Arc::new(HostRegulator::new(RegulatorConfig::for_profile(
        initial_settings.speed_profile,
    )));
    let bandwidth_limiter = Arc::new(BandwidthLimiter::new(transfer_opts.max_bandwidth_bps()));

    Ok(AppState::with_runtime(
        store,
        tools,
        process_job,
        vela_data_dir.to_path_buf(),
        default_output_dir,
        log_dir.to_path_buf(),
        regulator,
        bandwidth_limiter,
    ))
}

fn default_downloads_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            return PathBuf::from(profile).join("Downloads").join("Vela");
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(downloads) = xdg_download_dir() {
            return downloads.join("Vela");
        }
    }
    std::env::temp_dir().join("VelaDownloads")
}

/// Reads `XDG_DOWNLOAD_DIR` from `user-dirs.dirs` and falls back to `$HOME/Downloads`.
#[cfg(not(windows))]
fn xdg_download_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME");
    let xdg_config_home = std::env::var_os("XDG_CONFIG_HOME");
    if let Some(config_home) =
        vela_core::platform::resolve_xdg_config_home(xdg_config_home.as_deref(), home.as_deref())
    {
        if let Ok(contents) = std::fs::read_to_string(config_home.join("user-dirs.dirs")) {
            if let Some(dir) =
                vela_core::platform::parse_xdg_download_dir(&contents, home.as_deref())
            {
                return Some(dir);
            }
        }
    }
    home.filter(|value| !value.is_empty())
        .map(|value| PathBuf::from(value).join("Downloads"))
}
