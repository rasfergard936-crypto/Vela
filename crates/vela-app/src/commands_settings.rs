use std::path::PathBuf;

use tauri::{AppHandle, Emitter, State};
use tauri_plugin_dialog::DialogExt;
use tokio::sync::watch;
use vela_engine::output_path::validate_safe_output_dir;
use vela_engine::rate_control::RegulatorConfig;
use vela_tools::installer::{ensure_tools_installed as run_installer, ToolInstallProgress};
use vela_tools::paths::open_in_explorer;
use vela_tools::ytdlp_update::{
    update_ytdlp as run_ytdlp_update, YtdlpUpdateProgress, YtdlpUpdateResult,
};

use crate::desktop::apply_window_theme;
use crate::settings::{
    load_app_settings, save_app_settings, transfer_options_from_settings, AppSettingsDto,
};
use crate::state::{AppState, ToolInstallProgressDto, ToolStatusDto, TransferSettingsDto};

#[tauri::command]
pub async fn get_tool_status(state: State<'_, AppState>) -> Result<ToolStatusDto, String> {
    Ok(state.tools.status().into())
}

#[tauri::command]
pub async fn ensure_tools_installed(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<ToolStatusDto, String> {
    tracing::info!("ensuring external tools are installed");
    let (tx, mut rx) = watch::channel(ToolInstallProgress::default());
    let app_clone = app.clone();
    let forwarder = tokio::spawn(async move {
        while rx.changed().await.is_ok() {
            let snap = rx.borrow().clone();
            let _ = app_clone.emit(
                "vela://tool-progress",
                ToolInstallProgressDto {
                    step: snap.step,
                    percent: snap.percent,
                    done: snap.done,
                },
            );
        }
    });

    let status = run_installer(&state.tools, Some(&tx)).await.map_err(|e| {
        tracing::error!(error = %e, "tool installation failed");
        e.to_string()
    })?;
    drop(tx);
    let _ = forwarder.await;
    Ok(status.into())
}

#[tauri::command]
pub async fn update_ytdlp(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<YtdlpUpdateResult, String> {
    tracing::info!("starting yt-dlp self-update");
    let (tx, mut rx) = watch::channel(YtdlpUpdateProgress::default());
    let app_clone = app.clone();
    let forwarder = tokio::spawn(async move {
        while rx.changed().await.is_ok() {
            let snap = rx.borrow().clone();
            let _ = app_clone.emit("vela://ytdlp-update-progress", snap);
        }
    });

    let res = run_ytdlp_update(&state.tools.yt_dlp, &state.process_job, Some(&tx))
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "yt-dlp update failed");
            e.to_string()
        });
    drop(tx);
    let _ = forwarder.await;
    res
}

#[tauri::command]
pub async fn get_app_settings(state: State<'_, AppState>) -> Result<AppSettingsDto, String> {
    Ok(load_app_settings(&state.store, &state.default_output_dir))
}

#[tauri::command]
pub async fn update_app_settings(
    app: AppHandle,
    state: State<'_, AppState>,
    settings: AppSettingsDto,
) -> Result<AppSettingsDto, String> {
    let saved = save_app_settings(&state.store, &settings, &state.default_output_dir)?;
    state
        .regulator
        .update_config(RegulatorConfig::for_profile(saved.speed_profile));
    state
        .bandwidth_limiter
        .set_limit(transfer_options_from_settings(&saved).max_bandwidth_bps());
    apply_window_theme(&app, saved.theme);
    Ok(saved)
}

#[tauri::command]
pub async fn get_transfer_settings(
    state: State<'_, AppState>,
) -> Result<TransferSettingsDto, String> {
    let app_settings = load_app_settings(&state.store, &state.default_output_dir);
    Ok(TransferSettingsDto {
        speed_profile: app_settings.speed_profile,
        max_bandwidth_mbps: app_settings.max_bandwidth_mbps,
    })
}

#[tauri::command]
pub async fn update_transfer_settings(
    state: State<'_, AppState>,
    settings: TransferSettingsDto,
) -> Result<TransferSettingsDto, String> {
    let mut current = load_app_settings(&state.store, &state.default_output_dir);
    current.speed_profile = settings.speed_profile;
    current.max_bandwidth_mbps = settings.max_bandwidth_mbps.filter(|&v| v > 0);
    let saved = save_app_settings(&state.store, &current, &state.default_output_dir)?;
    state
        .regulator
        .update_config(RegulatorConfig::for_profile(saved.speed_profile));
    state
        .bandwidth_limiter
        .set_limit(transfer_options_from_settings(&saved).max_bandwidth_bps());
    Ok(TransferSettingsDto {
        speed_profile: saved.speed_profile,
        max_bandwidth_mbps: saved.max_bandwidth_mbps,
    })
}

#[tauri::command]
pub async fn pick_download_dir(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<String>, String> {
    let current = load_app_settings(&state.store, &state.default_output_dir);
    let start_dir = PathBuf::from(&current.download_dir);
    let (tx, rx) = tokio::sync::oneshot::channel();

    let mut builder = app.dialog().file().set_title("İndirme Klasörü Seçin");
    if start_dir.is_dir() {
        builder = builder.set_directory(start_dir);
    }
    builder.pick_folder(move |picked| {
        let _ = tx.send(picked);
    });

    let picked = rx
        .await
        .map_err(|_| "Klasör seçici beklenmedik biçimde kapandı.".to_string())?;
    let Some(file_path) = picked else {
        return Ok(None);
    };
    let path = file_path
        .into_path()
        .map_err(|e| format!("Seçilen klasör okunamadı: {e}"))?;
    validate_safe_output_dir(&path)
        .map_err(|e| format!("Bu klasör güvenlik nedeniyle seçilemez: {e}"))?;
    Ok(Some(path.to_string_lossy().into_owned()))
}

#[tauri::command]
pub async fn open_logs_folder(state: State<'_, AppState>) -> Result<(), String> {
    std::fs::create_dir_all(&state.log_dir)
        .map_err(|e| format!("Log klasörü oluşturulamadı: {e}"))?;
    open_in_explorer(&state.log_dir).map_err(|e| e.to_string())
}
