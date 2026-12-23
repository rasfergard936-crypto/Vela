use serde::{Deserialize, Serialize};

use crate::types::FormatProfile;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioTrackRole {
    Original,
    Default,
    Dub,
    AutoDub,
    Descriptive,
}

impl AudioTrackRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Original => "original",
            Self::Default => "default",
            Self::Dub => "dub",
            Self::AutoDub => "auto_dub",
            Self::Descriptive => "descriptive",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioLanguagePreference {
    #[default]
    Original,
    Turkish,
    English,
}

impl AudioLanguagePreference {
    pub fn preferred_lang_code(self) -> Option<&'static str> {
        match self {
            Self::Original => None,
            Self::Turkish => Some("tr"),
            Self::English => Some("en"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubtitleDeliveryMode {
    #[default]
    Embed,
    Sidecar,
    Both,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioTrackMetadata {
    pub language_iso639_2: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoQualityOption {
    pub id: String,
    pub label: String,
    pub detail: String,
    pub height: u32,
    pub fps: Option<u32>,
    pub codec: Option<String>,
    pub estimated_bytes: Option<u64>,
    pub requires_mkv: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioTrackOption {
    pub id: String,
    pub label: String,
    pub language: Option<String>,
    pub role: AudioTrackRole,
    pub is_original: bool,
    pub is_default: bool,
    pub channels: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtitleTrackOption {
    pub id: String,
    pub label: String,
    pub language: String,
    pub iso639_2: String,
    pub is_auto: bool,
    pub is_forced: bool,
    pub format: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvailableTracks {
    pub qualities: Vec<VideoQualityOption>,
    pub audio_tracks: Vec<AudioTrackOption>,
    pub subtitles: Vec<SubtitleTrackOption>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaSelection {
    pub format_profile: FormatProfile,
    pub quality_id: Option<String>,
    pub audio_track_id: Option<String>,
    #[serde(default)]
    pub subtitle_ids: Vec<String>,
    #[serde(default)]
    pub subtitle_delivery: SubtitleDeliveryMode,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaPreferences {
    #[serde(default)]
    pub audio_preference: AudioLanguagePreference,
    #[serde(default)]
    pub default_subtitle_lang: Option<String>,
    #[serde(default)]
    pub subtitle_delivery: SubtitleDeliveryMode,
}

pub fn normalize_lang_code(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() || lower == "und" || lower == "none" {
        return String::new();
    }
    let primary = lower.split(['-', '_', '.']).next().unwrap_or(&lower);
    match primary {
        "tur" | "turkish" => "tr",
        "eng" | "english" => "en",
        "deu" | "ger" | "german" => "de",
        "fra" | "fre" | "french" => "fr",
        "spa" | "spanish" => "es",
        "ita" | "italian" => "it",
        "por" | "portuguese" => "pt",
        "rus" | "russian" => "ru",
        "ara" | "arabic" => "ar",
        "jpn" | "japanese" => "ja",
        "kor" | "korean" => "ko",
        "zho" | "chi" | "chinese" => "zh",
        "nld" | "dut" | "dutch" => "nl",
        "pol" | "polish" => "pl",
        "ukr" | "ukrainian" => "uk",
        "hin" | "hindi" => "hi",
        "aze" | "azerbaijani" => "az",
        "fas" | "per" | "persian" => "fa",
        other => other,
    }
    .to_string()
}

pub fn to_iso639_2(code: &str) -> &'static str {
    let norm = normalize_lang_code(code);
    match norm.as_str() {
        "tr" => "tur",
        "en" => "eng",
        "de" => "deu",
        "fr" => "fra",
        "es" => "spa",
        "it" => "ita",
        "pt" => "por",
        "ru" => "rus",
        "ar" => "ara",
        "ja" => "jpn",
        "ko" => "kor",
        "zh" => "zho",
        "nl" => "nld",
        "pl" => "pol",
        "uk" => "ukr",
        "hi" => "hin",
        "az" => "aze",
        "fa" => "fas",
        "sv" => "swe",
        "no" | "nb" | "nn" => "nor",
        "da" => "dan",
        "fi" => "fin",
        "cs" => "ces",
        "el" => "ell",
        "he" | "iw" => "heb",
        "id" => "ind",
        "vi" => "vie",
        "th" => "tha",
        "ro" => "ron",
        "hu" => "hun",
        "bg" => "bul",
        "sr" => "srp",
        "hr" => "hrv",
        _ => "und",
    }
}

pub fn turkish_language_name(code: &str, fallback_name: Option<&str>) -> String {
    let norm = normalize_lang_code(code);
    let known = match norm.as_str() {
        "tr" => Some("Türkçe"),
        "en" => Some("İngilizce"),
        "de" => Some("Almanca"),
        "fr" => Some("Fransızca"),
        "es" => Some("İspanyolca"),
        "it" => Some("İtalyanca"),
        "pt" => Some("Portekizce"),
        "ru" => Some("Rusça"),
        "ar" => Some("Arapça"),
        "ja" => Some("Japonca"),
        "ko" => Some("Korece"),
        "zh" => Some("Çince"),
        "nl" => Some("Felemenkçe"),
        "pl" => Some("Lehçe"),
        "uk" => Some("Ukraynaca"),
        "hi" => Some("Hintçe"),
        "az" => Some("Azerice"),
        "fa" => Some("Farsça"),
        "sv" => Some("İsveççe"),
        "no" | "nb" | "nn" => Some("Norveççe"),
        "da" => Some("Danca"),
        "fi" => Some("Fince"),
        "cs" => Some("Çekçe"),
        "el" => Some("Yunanca"),
        "he" | "iw" => Some("İbranice"),
        "id" => Some("Endonezce"),
        "vi" => Some("Vietnamca"),
        "th" => Some("Tayca"),
        "ro" => Some("Rumence"),
        "hu" => Some("Macarca"),
        "bg" => Some("Bulgarca"),
        "sr" => Some("Sırpça"),
        "hr" => Some("Hırvatça"),
        _ => None,
    };
    if let Some(name) = known {
        return name.to_string();
    }
    if let Some(fb) = fallback_name.map(str::trim).filter(|s| !s.is_empty()) {
        return fb.to_string();
    }
    if !norm.is_empty() {
        return norm.to_ascii_uppercase();
    }
    "Bilinmeyen".to_string()
}

pub fn classify_ytdlp_audio_role(
    language: Option<&str>,
    video_lang: Option<&str>,
    lang_pref: Option<i32>,
    format_note: Option<&str>,
    format_id: &str,
) -> AudioTrackRole {
    let note = format_note.unwrap_or("").to_ascii_lowercase();
    let fid = format_id.to_ascii_lowercase();
    let combined = format!("{note} {fid}");

    if combined.contains("dubbed-auto")
        || combined.contains("auto-dub")
        || (combined.contains("auto") && combined.contains("dub"))
    {
        return AudioTrackRole::AutoDub;
    }
    if combined.contains("descriptive")
        || combined.contains("audio description")
        || combined.contains("description")
    {
        return AudioTrackRole::Descriptive;
    }
    if combined.contains("dubbed")
        || combined.contains("dublaj")
        || lang_pref.is_some_and(|p| p < 0)
    {
        return AudioTrackRole::Dub;
    }
    if combined.contains("original") || lang_pref.is_some_and(|p| p >= 10) {
        return AudioTrackRole::Original;
    }
    let norm_lang = language.map(normalize_lang_code).filter(|s| !s.is_empty());
    let norm_video = video_lang
        .map(normalize_lang_code)
        .filter(|s| !s.is_empty());
    match (norm_lang.as_deref(), norm_video.as_deref()) {
        (Some(l), Some(vl)) if l == vl => AudioTrackRole::Original,
        (Some(_), Some(_)) => AudioTrackRole::Dub,
        _ => AudioTrackRole::Default,
    }
}

pub fn format_audio_label(
    lang: Option<&str>,
    raw_name: Option<&str>,
    role: AudioTrackRole,
) -> String {
    let base = lang
        .map(|l| turkish_language_name(l, raw_name))
        .filter(|n| n != "Bilinmeyen")
        .or_else(|| {
            raw_name
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
    match (base, role) {
        (Some(name), AudioTrackRole::Original) => format!("{name} (Orijinal)"),
        (Some(name), AudioTrackRole::Default) => name,
        (Some(name), AudioTrackRole::Dub) => format!("{name} (Dublaj)"),
        (Some(name), AudioTrackRole::AutoDub) => format!("{name} (Otomatik Dublaj)"),
        (Some(name), AudioTrackRole::Descriptive) => format!("{name} (Betimleme)"),
        (None, AudioTrackRole::Original) => "Orijinal Ses".to_string(),
        (None, AudioTrackRole::Dub) => "Dublaj".to_string(),
        (None, AudioTrackRole::AutoDub) => "Otomatik Dublaj".to_string(),
        (None, AudioTrackRole::Descriptive) => "Sesli Betimleme".to_string(),
        (None, AudioTrackRole::Default) => "Varsayılan Ses".to_string(),
    }
}

pub fn pick_default_audio_track(
    tracks: &[AudioTrackOption],
    pref: AudioLanguagePreference,
) -> Option<String> {
    if tracks.is_empty() {
        return None;
    }
    if let Some(target_code) = pref.preferred_lang_code() {
        let matched = tracks
            .iter()
            .filter(|t| {
                t.language
                    .as_deref()
                    .is_some_and(|l| normalize_lang_code(l) == target_code)
            })
            .min_by_key(|t| (t.role, !t.is_default));
        if let Some(best) = matched {
            return Some(best.id.clone());
        }
    }
    tracks
        .iter()
        .min_by_key(|t| (t.role, !t.is_original, !t.is_default))
        .map(|t| t.id.clone())
}

pub fn pick_default_subtitles(
    subs: &[SubtitleTrackOption],
    default_lang: Option<&str>,
    original_lang: Option<&str>,
) -> Vec<String> {
    let Some(raw) = default_lang.map(str::trim).filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    let target = if raw.eq_ignore_ascii_case("original") {
        original_lang
            .map(normalize_lang_code)
            .filter(|s| !s.is_empty())
    } else {
        let norm = normalize_lang_code(raw);
        (!norm.is_empty()).then_some(norm)
    };
    let Some(target_code) = target else {
        return Vec::new();
    };
    subs.iter()
        .filter(|s| normalize_lang_code(&s.language) == target_code)
        .min_by_key(|s| (s.is_auto, s.is_forced))
        .map(|s| vec![s.id.clone()])
        .unwrap_or_default()
}
