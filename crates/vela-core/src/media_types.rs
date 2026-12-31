use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::path::SanitizedFilename;
use crate::subtitle::SubtitleSourcePlan;
use crate::tracks::{
    AudioLanguagePreference, AudioTrackMetadata, MediaSelection, SubtitleDeliveryMode,
};
use crate::types::{EngineKind, FormatProfile, OutputContainer};
use crate::url::{Origin, SafeHttpUrl, ScopedHeaders};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PersistedJobSelection {
    #[serde(default)]
    pub selection: Option<MediaSelection>,
    #[serde(default)]
    pub audio_preference: AudioLanguagePreference,
    #[serde(default)]
    pub audio_meta: Option<AudioTrackMetadata>,
    #[serde(default)]
    pub subtitles: Vec<SubtitleSourcePlan>,
    #[serde(default)]
    pub subtitle_delivery: SubtitleDeliveryMode,
    #[serde(default)]
    pub container: Option<OutputContainer>,
    #[serde(default)]
    pub requires_recapture_before_checkpoint: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawSubtitle {
    #[serde(default)]
    pub ext: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawMediaInfo {
    pub title: Option<String>,
    #[serde(default)]
    pub webpage_url: Option<String>,
    pub duration: Option<f64>,
    pub thumbnail: Option<String>,
    pub url: Option<String>,
    pub protocol: Option<String>,
    pub ext: Option<String>,
    pub vcodec: Option<String>,
    pub acodec: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    pub has_drm: Option<bool>,
    #[serde(rename = "_has_drm")]
    pub _has_drm: Option<bool>,
    #[serde(default)]
    pub http_headers: HashMap<String, String>,
    #[serde(default)]
    pub formats: Vec<RawFormat>,
    #[serde(default)]
    pub requested_formats: Vec<RawFormat>,
    #[serde(default)]
    pub subtitles: HashMap<String, Vec<RawSubtitle>>,
    #[serde(default)]
    pub automatic_captions: HashMap<String, Vec<RawSubtitle>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawFormat {
    #[serde(default)]
    pub format_id: String,
    pub url: Option<String>,
    #[serde(default)]
    pub manifest_url: Option<String>,
    pub protocol: Option<String>,
    pub ext: Option<String>,
    pub vcodec: Option<String>,
    pub acodec: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    #[serde(default)]
    pub fps: Option<f64>,
    pub tbr: Option<f64>,
    #[serde(default)]
    pub abr: Option<f64>,
    pub filesize: Option<u64>,
    pub filesize_approx: Option<u64>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub language_preference: Option<i32>,
    #[serde(default)]
    pub format_note: Option<String>,
    #[serde(default)]
    pub audio_channels: Option<u32>,
    #[serde(default)]
    pub dynamic_range: Option<String>,
    pub has_drm: Option<bool>,
    #[serde(default)]
    pub http_headers: HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedMedia {
    pub title: String,
    pub sanitized_title: SanitizedFilename,
    pub duration_secs: Option<f64>,
    pub thumbnail_url: Option<SafeHttpUrl>,
    pub summary: String,
    pub engine_kind: EngineKind,
    pub container: OutputContainer,
    pub format_profile: FormatProfile,
    pub audio_copy_ok: bool,
    pub quality_label: String,
    pub audio_meta: Option<AudioTrackMetadata>,
    pub subtitles: Vec<SubtitleSourcePlan>,
    pub subtitle_delivery: SubtitleDeliveryMode,
    pub plan: SelectedStreamPlan,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectedStreamPlan {
    HlsMaster {
        url: SafeHttpUrl,
        headers: Vec<(String, String)>,
    },
    HlsSeparate {
        video_url: SafeHttpUrl,
        audio_url: Option<SafeHttpUrl>,
        video_headers: Vec<(String, String)>,
        audio_headers: Vec<(String, String)>,
    },
    DashManifest {
        url: SafeHttpUrl,
        headers: Vec<(String, String)>,
        format_profile: FormatProfile,
        video_track_id: Option<String>,
        audio_track_id: Option<String>,
    },
    DirectSeparate {
        video_url: SafeHttpUrl,
        audio_url: Option<SafeHttpUrl>,
        video_headers: Vec<(String, String)>,
        audio_headers: Vec<(String, String)>,
        expected_video_bytes: Option<u64>,
        expected_audio_bytes: Option<u64>,
    },
    AudioOnlyDirect {
        audio_url: SafeHttpUrl,
        audio_headers: Vec<(String, String)>,
        expected_audio_bytes: Option<u64>,
        source_is_aac: bool,
    },
    AudioOnlyHls {
        audio_url: SafeHttpUrl,
        audio_headers: Vec<(String, String)>,
        source_is_aac: bool,
    },
    InlineHlsMedia {
        base_url: SafeHttpUrl,
        raw_manifest: String,
        headers: Vec<(String, String)>,
    },
    InlineDashManifest {
        base_url: SafeHttpUrl,
        raw_xml: String,
        headers: Vec<(String, String)>,
        format_profile: FormatProfile,
        video_track_id: Option<String>,
        audio_track_id: Option<String>,
    },
    YtdlpFallback {
        source_url: SafeHttpUrl,
        format_profile: FormatProfile,
        quality_max_height: Option<u32>,
        audio_language: Option<String>,
        audio_prefer_original: bool,
        subtitle_langs: Vec<String>,
        include_auto_subs: bool,
        subtitle_delivery: SubtitleDeliveryMode,
    },
}

pub fn scoped_headers_from_pairs(
    origin_url: &SafeHttpUrl,
    headers: &[(String, String)],
) -> ScopedHeaders {
    scoped_headers_from_origin(origin_url.origin(), headers)
}

pub fn scoped_headers_from_origin(origin: Origin, headers: &[(String, String)]) -> ScopedHeaders {
    let mut scoped = ScopedHeaders::new(origin);
    for (name, value) in headers {
        let lower = name.to_ascii_lowercase();
        if is_sensitive_header_name(&lower) {
            scoped = scoped.with_sensitive(name.clone(), value.clone());
        } else {
            scoped = scoped.with_public(name.clone(), value.clone());
        }
    }
    scoped
}

fn is_sensitive_header_name(lower: &str) -> bool {
    matches!(
        lower,
        "authorization"
            | "cookie"
            | "proxy-authorization"
            | "x-api-key"
            | "x-auth-token"
            | "x-access-token"
            | "x-csrf-token"
            | "x-xsrf-token"
            | "x-session-token"
            | "x-token"
    ) || lower.contains("token")
        || lower.contains("secret")
        || lower.contains("auth")
        || lower.contains("key")
        || lower.contains("session")
}
