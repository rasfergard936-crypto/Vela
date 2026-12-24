use crate::bridge::privacy::is_sensitive_url;
use crate::bridge::protocol::{sanitize_bridge_headers, BridgeAction};
use crate::bridge::subtitles::{
    validate_bridge_subtitles, BridgeSubtitleInput, ValidatedBridgeSubtitle,
};
use crate::error::CoreError;
use crate::manifest::{parse_dash_manifest, parse_hls_manifest};
use crate::url::SafeHttpUrl;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManifestFormat {
    Hls,
    Dash,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedBridgeEnqueue {
    pub source_url: SafeHttpUrl,
    pub base_url: Option<SafeHttpUrl>,
    pub page_url: Option<SafeHttpUrl>,
    pub title: String,
    pub headers: Vec<(String, String)>,
    pub manifest_body: Option<String>,
    pub is_drm: bool,
    pub drm_reason: Option<String>,
    pub action: BridgeAction,
    pub subtitles: Vec<ValidatedBridgeSubtitle>,
}

pub fn sniff_manifest_format(body: &str) -> Option<ManifestFormat> {
    let trimmed = body.trim_start_matches('\u{feff}').trim_start();
    if trimmed.starts_with("#EXTM3U") {
        return Some(ManifestFormat::Hls);
    }
    if trimmed.starts_with("<MPD")
        || (trimmed.starts_with("<?xml") && trimmed.contains("<MPD"))
        || trimmed.contains("<MPD ")
        || trimmed.contains("<MPD>")
    {
        return Some(ManifestFormat::Dash);
    }
    None
}

pub fn detect_raw_manifest_drm(body: &str) -> Option<String> {
    let lower = body.to_ascii_lowercase();
    if lower.contains("sample-aes") {
        return Some("HLS SAMPLE-AES şifrelemesi tespit edildi".to_string());
    }
    if lower.contains("edef8ba9-79d6-4ace-a3c8-27dcd51d21ed") {
        return Some("Widevine DRM tespit edildi".to_string());
    }
    if lower.contains("9a04f079-9840-4286-ab92-e65be0885f95") {
        return Some("PlayReady DRM tespit edildi".to_string());
    }
    if lower.contains("skd://")
        || lower.contains("com.apple.streamingkeydelivery")
        || lower.contains("94ce86fb-07ff-4f43-adb8-93d2fa968ca2")
    {
        return Some("FairPlay DRM tespit edildi".to_string());
    }
    if lower.contains("<contentprotection") {
        return Some("DASH ContentProtection DRM tespit edildi".to_string());
    }
    if lower.contains("method=cenc") || lower.contains("method=cbcs") {
        return Some("Şifreli DRM anahtarı tespit edildi".to_string());
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub fn validate_enqueue_request(
    source_url: &str,
    base_url: Option<&str>,
    page_url: Option<&str>,
    title: Option<&str>,
    headers: &[(String, String)],
    manifest_body: Option<&str>,
    eme_encrypted: bool,
    action: BridgeAction,
    subtitles: &[BridgeSubtitleInput],
) -> Result<ValidatedBridgeEnqueue, CoreError> {
    if is_sensitive_url(source_url)
        || base_url.is_some_and(is_sensitive_url)
        || page_url.is_some_and(is_sensitive_url)
    {
        return Err(CoreError::ManifestSecurityViolation(
            "hassas alan adlarından medya gönderilemez".to_string(),
        ));
    }

    let clean_body = manifest_body
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let parsed_base = base_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(SafeHttpUrl::parse)
        .transpose()?;
    let parsed_page = page_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(SafeHttpUrl::parse)
        .transpose()?;

    let trimmed_source = source_url.trim();
    let parsed_source = if trimmed_source.to_ascii_lowercase().starts_with("blob:") {
        if clean_body.is_none() {
            return Err(CoreError::InvalidUrl(
                "blob: adresi için yakalanan manifest gövdesi gereklidir".to_string(),
            ));
        }
        parsed_base.clone().ok_or_else(|| {
            CoreError::InvalidUrl("blob: adresi için geçerli base_url gereklidir".to_string())
        })?
    } else {
        SafeHttpUrl::parse(trimmed_source)?
    };

    let effective_base = parsed_base.clone().unwrap_or_else(|| parsed_source.clone());
    let mut is_drm = eme_encrypted;
    let mut drm_reason =
        eme_encrypted.then(|| "Tarayıcı EME (encrypted) olayı tespit edildi".to_string());

    if let Some(body) = &clean_body {
        if let Some(reason) = detect_raw_manifest_drm(body) {
            is_drm = true;
            drm_reason.get_or_insert(reason);
        }
        match validate_inline_manifest_body(&effective_base, body) {
            Ok(()) => {}
            Err(CoreError::DrmProtected(reason)) => {
                is_drm = true;
                drm_reason.get_or_insert(reason);
            }
            Err(err) => return Err(err),
        }
    }

    Ok(ValidatedBridgeEnqueue {
        title: resolve_bridge_title(title, &parsed_source),
        source_url: parsed_source,
        base_url: parsed_base,
        page_url: parsed_page,
        headers: sanitize_bridge_headers(headers),
        manifest_body: clean_body,
        is_drm,
        drm_reason,
        action,
        subtitles: validate_bridge_subtitles(subtitles),
    })
}

pub(crate) fn resolve_bridge_title(raw_title: Option<&str>, url: &SafeHttpUrl) -> String {
    if let Some(t) = raw_title.map(str::trim).filter(|s| !s.is_empty()) {
        return t.chars().take(180).collect();
    }
    let path_part = url.as_str().split('?').next().unwrap_or("");
    let last = path_part.rsplit('/').next().unwrap_or("").trim();
    let stem = last.rsplit_once('.').map_or(last, |(s, _)| s).trim();
    if !stem.is_empty() {
        stem.to_string()
    } else {
        url.host().to_string()
    }
}

fn validate_inline_manifest_body(base: &SafeHttpUrl, body: &str) -> Result<(), CoreError> {
    match sniff_manifest_format(body) {
        Some(ManifestFormat::Hls) => parse_hls_manifest(base, body.as_bytes()).map(|_| ()),
        Some(ManifestFormat::Dash) => parse_dash_manifest(base, body.as_bytes()).map(|_| ()),
        None => Err(CoreError::ManifestParseError(
            "yakalanan gövde geçerli HLS (#EXTM3U) veya DASH (<MPD) manifesti değil".to_string(),
        )),
    }
}
