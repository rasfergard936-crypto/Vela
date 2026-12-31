#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::HashMap;

use vela_app::settings::{
    load_app_settings, media_preferences_from_settings, AppSettingsDto, APP_SETTINGS_KEY,
};
use vela_app::state::{ResolvedEntry, ResolvedMediaDto};
use vela_core::media_catalog::ResolvedCatalog;
use vela_core::media_types::{RawFormat, RawMediaInfo, RawSubtitle};
use vela_core::tracks::{AudioLanguagePreference, SubtitleDeliveryMode};
use vela_core::types::FormatProfile;
use vela_core::url::SafeHttpUrl;
use vela_store::Store;

#[test]
fn app_settings_deserializes_legacy_json_with_original_audio_defaults() {
    let store = Store::open_in_memory().expect("store");
    let legacy = serde_json::json!({
        "download_dir": r"C:\Users\Halil\Downloads\Vela",
        "default_format_profile": "mp4_universal",
        "speed_profile": "smart",
        "max_bandwidth_mbps": null,
        "theme": "obsidian",
        "notifications_enabled": true
    });
    store.set_setting(APP_SETTINGS_KEY, &legacy).expect("set");
    let loaded = load_app_settings(
        &store,
        std::path::Path::new(r"C:\Users\Halil\Downloads\Vela"),
    );
    assert_eq!(loaded.audio_preference, AudioLanguagePreference::Original);
    assert_eq!(loaded.default_subtitle_lang, None);
    assert_eq!(loaded.subtitle_delivery, SubtitleDeliveryMode::Embed);

    let prefs = media_preferences_from_settings(&AppSettingsDto {
        audio_preference: AudioLanguagePreference::Turkish,
        default_subtitle_lang: Some("tr".to_string()),
        subtitle_delivery: SubtitleDeliveryMode::Both,
        ..loaded
    });
    assert_eq!(prefs.audio_preference, AudioLanguagePreference::Turkish);
    assert_eq!(prefs.default_subtitle_lang.as_deref(), Some("tr"));
    assert_eq!(prefs.subtitle_delivery, SubtitleDeliveryMode::Both);
}

#[test]
fn resolved_media_dto_exposes_qualities_audio_and_subtitles() {
    let mut subtitles = HashMap::new();
    subtitles.insert(
        "tr".to_string(),
        vec![RawSubtitle {
            ext: Some("vtt".to_string()),
            url: Some("https://cdn.example.com/tr.vtt".to_string()),
            name: Some("Turkish".to_string()),
        }],
    );
    let raw = RawMediaInfo {
        title: Some("DTO Test".to_string()),
        language: Some("en".to_string()),
        formats: vec![
            RawFormat {
                format_id: "137".to_string(),
                url: Some("https://cdn.example.com/1080.mp4".to_string()),
                protocol: Some("https".to_string()),
                ext: Some("mp4".to_string()),
                vcodec: Some("avc1.640028".to_string()),
                acodec: Some("none".to_string()),
                height: Some(1080),
                ..Default::default()
            },
            RawFormat {
                format_id: "140-en".to_string(),
                url: Some("https://cdn.example.com/en.m4a".to_string()),
                protocol: Some("https".to_string()),
                ext: Some("m4a".to_string()),
                vcodec: Some("none".to_string()),
                acodec: Some("mp4a.40.2".to_string()),
                language: Some("en".to_string()),
                language_preference: Some(10),
                format_note: Some("original".to_string()),
                ..Default::default()
            },
        ],
        subtitles,
        ..Default::default()
    };
    let catalog = ResolvedCatalog::Ytdlp {
        raw: Box::new(raw),
        source_url: Some(SafeHttpUrl::parse("https://example.com/v").unwrap()),
    };
    let prefs = vela_core::tracks::MediaPreferences::default();
    let selection = catalog.default_selection(FormatProfile::Mp4Universal, &prefs);
    let media = catalog.build_resolved_media(&selection, &prefs).unwrap();
    let entry = ResolvedEntry {
        source_url: "https://example.com/v".to_string(),
        catalog,
        selection,
        media,
        bridge_inbox_id: None,
        bridge_claim_token: None,
        requires_recapture_before_checkpoint: false,
    };
    let dto = ResolvedMediaDto::from_entry("tok1".to_string(), &entry, r"C:\Dl".to_string());
    assert_eq!(dto.available_qualities.len(), 1);
    assert_eq!(dto.available_audio_tracks.len(), 1);
    assert_eq!(dto.available_subtitles.len(), 1);
    assert_eq!(dto.selection.quality_id.as_deref(), Some("h:1080"));
}
