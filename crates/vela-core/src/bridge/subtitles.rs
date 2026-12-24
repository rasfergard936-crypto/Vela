use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::bridge::privacy::is_sensitive_url;
use crate::bridge::protocol::sanitize_bridge_headers;
use crate::error::CoreError;
use crate::tracks::{normalize_lang_code, to_iso639_2, turkish_language_name};
use crate::url::SafeHttpUrl;

pub const MAX_BRIDGE_SUBTITLES: usize = 24;
pub const MAX_SUBTITLE_URL_BYTES: usize = 4096;
pub const MAX_SUBTITLE_LABEL_CHARS: usize = 120;

const HLS_SUB_PREFIXES: &[&str] = &[
    "seg",
    "segment",
    "chunk",
    "frag",
    "part",
    "seq",
    "filesequence",
    "media",
    "vtt",
    "sub_seg",
    "subtitle",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeSubtitleInput {
    pub url: String,
    #[serde(default, alias = "language")]
    pub lang: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub is_forced: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatedBridgeSubtitle {
    pub url: SafeHttpUrl,
    pub language: String,
    pub iso639_2: String,
    pub label: String,
    pub format: String,
    pub headers: Vec<(String, String)>,
    pub is_forced: bool,
}

pub fn is_hls_subtitle_segment_url(url: &SafeHttpUrl) -> bool {
    let path_only = url.as_str().split(['?', '#']).next().unwrap_or("");
    let lower_path = path_only.to_ascii_lowercase();
    let is_vtt = lower_path.ends_with(".vtt") || lower_path.ends_with(".webvtt");
    if !is_vtt {
        return false;
    }
    let file_name = lower_path.rsplit('/').next().unwrap_or("");
    let stem = file_name
        .rsplit_once('.')
        .map_or(file_name, |(s, _)| s)
        .trim();
    if stem.is_empty() {
        return false;
    }
    if stem.bytes().all(|b| b.is_ascii_digit()) {
        return (stem.len() >= 2 && stem.starts_with('0')) || stem.len() <= 4;
    }
    HLS_SUB_PREFIXES.iter().any(|prefix| {
        let Some(rest) = stem.strip_prefix(prefix) else {
            return false;
        };
        let digits = rest
            .strip_prefix('_')
            .or_else(|| rest.strip_prefix('-'))
            .unwrap_or(rest);
        !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
    })
}

pub fn validate_single_bridge_subtitle(
    input: &BridgeSubtitleInput,
) -> Result<ValidatedBridgeSubtitle, CoreError> {
    let trimmed = input.url.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SUBTITLE_URL_BYTES {
        return Err(CoreError::InvalidUrl(
            "altyazı URL'si boş veya izin verilen uzunluk sınırını aşıyor".to_string(),
        ));
    }
    if is_sensitive_url(trimmed) {
        return Err(CoreError::ManifestSecurityViolation(
            "hassas alan adlarından altyazı alınamaz".to_string(),
        ));
    }
    let url = SafeHttpUrl::parse(trimmed)?;
    if is_hls_subtitle_segment_url(&url) {
        return Err(CoreError::InvalidUrl(
            "HLS parçalı VTT segmenti harici altyazı olarak kabul edilmez".to_string(),
        ));
    }

    let clean_label = input.label.as_deref().and_then(sanitize_label);
    let language = resolve_language(input.lang.as_deref(), clean_label.as_deref());
    let iso639_2 = to_iso639_2(&language).to_string();
    let label = build_display_label(&language, clean_label.as_deref(), input.is_forced);
    let format = normalize_subtitle_format(input.format.as_deref(), &url);
    let headers = sanitize_bridge_headers(&input.headers);

    Ok(ValidatedBridgeSubtitle {
        url,
        language,
        iso639_2,
        label,
        format,
        headers,
        is_forced: input.is_forced,
    })
}

pub fn validate_bridge_subtitles(raw: &[BridgeSubtitleInput]) -> Vec<ValidatedBridgeSubtitle> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for input in raw {
        if out.len() >= MAX_BRIDGE_SUBTITLES {
            break;
        }
        let Ok(sub) = validate_single_bridge_subtitle(input) else {
            continue;
        };
        if seen.insert(sub.url.as_str().to_string()) {
            out.push(sub);
        }
    }
    out
}

fn sanitize_label(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(MAX_SUBTITLE_LABEL_CHARS)
        .collect();
    (!cleaned.is_empty()).then_some(cleaned)
}

fn resolve_language(raw_lang: Option<&str>, clean_label: Option<&str>) -> String {
    if let Some(norm) = raw_lang.map(normalize_lang_code).filter(|s| !s.is_empty()) {
        return norm;
    }
    if let Some(label) = clean_label {
        if let Some(code) = infer_lang_from_label(label) {
            return code.to_string();
        }
    }
    "und".to_string()
}

fn infer_lang_from_label(label: &str) -> Option<&'static str> {
    let lower = label.to_ascii_lowercase();
    let normalized_tr = label.to_lowercase();
    let table: &[(&str, &str)] = &[
        ("türkçe", "tr"),
        ("turkce", "tr"),
        ("turkish", "tr"),
        ("ingilizce", "en"),
        ("english", "en"),
        ("almanca", "de"),
        ("german", "de"),
        ("fransızca", "fr"),
        ("fransizca", "fr"),
        ("french", "fr"),
        ("ispanyolca", "es"),
        ("spanish", "es"),
        ("arapça", "ar"),
        ("arapca", "ar"),
        ("arabic", "ar"),
        ("rusça", "ru"),
        ("rusca", "ru"),
        ("russian", "ru"),
    ];
    for (needle, code) in table {
        if normalized_tr == *needle
            || normalized_tr.starts_with(needle)
            || lower == *needle
            || lower.starts_with(needle)
        {
            return Some(code);
        }
    }
    let norm = normalize_lang_code(label);
    if norm.len() == 2 && to_iso639_2(&norm) != "und" {
        return Some(match norm.as_str() {
            "tr" => "tr",
            "en" => "en",
            "de" => "de",
            "fr" => "fr",
            "es" => "es",
            "it" => "it",
            "pt" => "pt",
            "ru" => "ru",
            "ar" => "ar",
            "ja" => "ja",
            "ko" => "ko",
            "zh" => "zh",
            "nl" => "nl",
            "pl" => "pl",
            "uk" => "uk",
            "hi" => "hi",
            "az" => "az",
            "fa" => "fa",
            _ => return None,
        });
    }
    None
}

fn build_display_label(language: &str, clean_label: Option<&str>, is_forced: bool) -> String {
    let mut label = turkish_language_name(language, clean_label);
    if is_forced && !label.to_lowercase().contains("zorunlu") {
        label.push_str(" (Zorunlu)");
    }
    label.chars().take(MAX_SUBTITLE_LABEL_CHARS).collect()
}

fn normalize_subtitle_format(raw_fmt: Option<&str>, url: &SafeHttpUrl) -> String {
    if let Some(fmt) = raw_fmt
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(map_subtitle_ext)
    {
        return fmt.to_string();
    }
    let path_only = url.as_str().split(['?', '#']).next().unwrap_or("");
    if let Some((_, ext)) = path_only.rsplit_once('.') {
        if let Some(mapped) = map_subtitle_ext(ext) {
            return mapped.to_string();
        }
    }
    "vtt".to_string()
}

fn map_subtitle_ext(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "vtt" | "webvtt" => Some("vtt"),
        "srt" | "subrip" => Some("srt"),
        "ttml" | "dfxp" | "xml" => Some("ttml"),
        "ass" | "ssa" => Some("ass"),
        _ => None,
    }
}
