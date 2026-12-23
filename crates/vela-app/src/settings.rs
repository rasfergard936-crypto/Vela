use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use vela_core::tracks::{AudioLanguagePreference, MediaPreferences, SubtitleDeliveryMode};
use vela_core::types::{FormatProfile, SpeedProfile, ThemeMode, TransferOptions};
use vela_engine::output_path::validate_safe_output_dir;
use vela_store::Store;

pub const APP_SETTINGS_KEY: &str = "app_settings";
pub const LEGACY_TRANSFER_SETTINGS_KEY: &str = "transfer_settings";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSettingsDto {
    pub download_dir: String,
    pub default_format_profile: FormatProfile,
    pub speed_profile: SpeedProfile,
    pub max_bandwidth_mbps: Option<u32>,
    pub theme: ThemeMode,
    pub notifications_enabled: bool,
    #[serde(default)]
    pub audio_preference: AudioLanguagePreference,
    #[serde(default)]
    pub default_subtitle_lang: Option<String>,
    #[serde(default)]
    pub subtitle_delivery: SubtitleDeliveryMode,
}

impl AppSettingsDto {
    pub fn with_default_dir(default_dir: &Path) -> Self {
        Self {
            download_dir: default_dir.to_string_lossy().into_owned(),
            default_format_profile: FormatProfile::Mp4Universal,
            speed_profile: SpeedProfile::Smart,
            max_bandwidth_mbps: None,
            theme: ThemeMode::Obsidian,
            notifications_enabled: true,
            audio_preference: AudioLanguagePreference::Original,
            default_subtitle_lang: None,
            subtitle_delivery: SubtitleDeliveryMode::Embed,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct LegacyTransferSettings {
    pub speed_profile: SpeedProfile,
    pub max_bandwidth_mbps: Option<u32>,
}

pub fn load_app_settings(store: &Store, default_download_dir: &Path) -> AppSettingsDto {
    if let Ok(Some(val)) = store.get_setting(APP_SETTINGS_KEY) {
        if let Ok(mut parsed) = serde_json::from_value::<AppSettingsDto>(val) {
            parsed.max_bandwidth_mbps = parsed.max_bandwidth_mbps.filter(|&v| v > 0);
            if validate_safe_output_dir(Path::new(&parsed.download_dir)).is_err() {
                parsed.download_dir = default_download_dir.to_string_lossy().into_owned();
            }
            return parsed;
        }
    }

    let mut base = AppSettingsDto::with_default_dir(default_download_dir);
    if let Ok(Some(val)) = store.get_setting(LEGACY_TRANSFER_SETTINGS_KEY) {
        if let Ok(legacy) = serde_json::from_value::<LegacyTransferSettings>(val) {
            base.speed_profile = legacy.speed_profile;
            base.max_bandwidth_mbps = legacy.max_bandwidth_mbps.filter(|&v| v > 0);
        }
    }
    base
}

pub fn save_app_settings(
    store: &Store,
    settings: &AppSettingsDto,
    default_download_dir: &Path,
) -> Result<AppSettingsDto, String> {
    let trimmed_dir = settings.download_dir.trim();
    let target_dir = if trimmed_dir.is_empty() {
        default_download_dir.to_path_buf()
    } else {
        PathBuf::from(trimmed_dir)
    };
    validate_safe_output_dir(&target_dir).map_err(|e| format!("Geçersiz indirme klasörü: {e}"))?;
    std::fs::create_dir_all(&target_dir)
        .map_err(|e| format!("İndirme klasörü oluşturulamadı: {e}"))?;

    let clean = AppSettingsDto {
        download_dir: target_dir.to_string_lossy().into_owned(),
        default_format_profile: settings.default_format_profile,
        speed_profile: settings.speed_profile,
        max_bandwidth_mbps: settings.max_bandwidth_mbps.filter(|&v| v > 0),
        theme: settings.theme,
        notifications_enabled: settings.notifications_enabled,
        audio_preference: settings.audio_preference,
        default_subtitle_lang: settings
            .default_subtitle_lang
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        subtitle_delivery: settings.subtitle_delivery,
    };

    let app_val = serde_json::to_value(&clean).map_err(|e| e.to_string())?;
    store
        .set_setting(APP_SETTINGS_KEY, &app_val)
        .map_err(|e| e.to_string())?;

    let legacy_val = serde_json::to_value(LegacyTransferSettings {
        speed_profile: clean.speed_profile,
        max_bandwidth_mbps: clean.max_bandwidth_mbps,
    })
    .map_err(|e| e.to_string())?;
    store
        .set_setting(LEGACY_TRANSFER_SETTINGS_KEY, &legacy_val)
        .map_err(|e| e.to_string())?;

    Ok(clean)
}

pub fn transfer_options_from_settings(settings: &AppSettingsDto) -> TransferOptions {
    TransferOptions {
        speed_profile: settings.speed_profile,
        max_bandwidth_mbps: settings.max_bandwidth_mbps.filter(|&v| v > 0),
    }
}

pub fn media_preferences_from_settings(settings: &AppSettingsDto) -> MediaPreferences {
    MediaPreferences {
        audio_preference: settings.audio_preference,
        default_subtitle_lang: settings
            .default_subtitle_lang
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        subtitle_delivery: settings.subtitle_delivery,
    }
}
