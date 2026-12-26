use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::window::Color;
use tauri::{AppHandle, Manager};
use tauri_plugin_notification::NotificationExt;
use vela_core::types::ThemeMode;
use vela_engine::pipeline::JobProgressEvent;
use vela_engine::rate_control::StopSignal;

use crate::settings::load_app_settings;
use crate::state::AppState;

const TRAY_ID: &str = "vela-tray";
const MENU_SHOW_ID: &str = "tray-show";
const MENU_QUIT_ID: &str = "tray-quit";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAction {
    HideToTray,
    ExitApp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastPayload {
    pub title: String,
    pub body: String,
}

pub fn decide_window_close_action(active_download_count: usize, force_quit: bool) -> CloseAction {
    if !force_quit && active_download_count > 0 {
        CloseAction::HideToTray
    } else {
        CloseAction::ExitApp
    }
}

pub fn build_job_notification(
    state: &str,
    title: &str,
    error_message: Option<&str>,
    window_focused: bool,
    notifications_enabled: bool,
) -> Option<ToastPayload> {
    if window_focused || !notifications_enabled {
        return None;
    }
    match state {
        "completed" => Some(ToastPayload {
            title: "İndirme Tamamlandı".to_string(),
            body: title.to_string(),
        }),
        "failed" => {
            let detail = error_message
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("İndirme sırasında bir hata oluştu.");
            Some(ToastPayload {
                title: "İndirme Başarısız".to_string(),
                body: format!("{title} — {detail}"),
            })
        }
        _ => None,
    }
}

pub fn reveal_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

pub fn apply_window_theme(app: &AppHandle, theme: ThemeMode) {
    let color = match theme {
        ThemeMode::Obsidian => Color(0x0B, 0x0D, 0x12, 0xFF),
        ThemeMode::Paper => Color(0xF8, 0xFA, 0xFC, 0xFF),
    };
    if let Some(window) = app.get_webview_window("main") {
        if let Err(err) = window.set_background_color(Some(color)) {
            tracing::warn!(error = %err, "failed to update native window background color");
        }
    }
}

pub fn setup_tray(app: &AppHandle) -> Result<(), String> {
    let show_item = MenuItem::with_id(app, MENU_SHOW_ID, "Aç", true, None::<&str>)
        .map_err(|e| e.to_string())?;
    let quit_item = MenuItem::with_id(app, MENU_QUIT_ID, "Çıkış", true, None::<&str>)
        .map_err(|e| e.to_string())?;
    let menu = Menu::with_items(app, &[&show_item, &quit_item]).map_err(|e| e.to_string())?;

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .tooltip("Vela")
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            MENU_SHOW_ID => reveal_main_window(app),
            MENU_QUIT_ID => quit_from_tray(app),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| match event {
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }
            | TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } => reveal_main_window(tray.app_handle()),
            _ => {}
        });

    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }

    builder.build(app).map_err(|e| e.to_string())?;
    Ok(())
}

fn quit_from_tray(app: &AppHandle) {
    let app_handle = app.clone();
    tracing::info!("quit requested from system tray");
    tauri::async_runtime::spawn(async move {
        let state = app_handle.state::<AppState>();
        state.request_quit();
        {
            let controls = state.active_controls.lock().await;
            for tx in controls.values() {
                let _ = tx.send(StopSignal::Pause);
            }
        }
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while state.active_job_count() > 0 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        app_handle.exit(0);
    });
}

pub fn maybe_send_job_toast(app: &AppHandle, state: &AppState, ev: &JobProgressEvent) {
    let settings = load_app_settings(&state.store, &state.default_output_dir);
    let window_focused = app
        .get_webview_window("main")
        .map(|w| w.is_visible().unwrap_or(false) && w.is_focused().unwrap_or(false))
        .unwrap_or(false);

    let Some(payload) = build_job_notification(
        &ev.state,
        &ev.title,
        ev.error_message.as_deref(),
        window_focused,
        settings.notifications_enabled,
    ) else {
        return;
    };

    if let Err(err) = app
        .notification()
        .builder()
        .title(&payload.title)
        .body(&payload.body)
        .show()
    {
        tracing::warn!(job_id = %ev.job_id, error = %err, "failed to display desktop notification");
    }
}
