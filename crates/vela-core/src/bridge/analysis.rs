use std::collections::BTreeMap;

use crate::bridge::enqueue::{
    detect_raw_manifest_drm, resolve_bridge_title, sniff_manifest_format, ManifestFormat,
};
use crate::bridge::privacy::is_sensitive_url;
use crate::bridge::protocol::{
    sanitize_bridge_headers, AnalyzedCandidate, BridgeCandidateInput, CandidateKind,
};
use crate::error::CoreError;
use crate::manifest::{parse_dash_manifest, parse_hls_manifest, ValidatedManifest};
use crate::url::SafeHttpUrl;

pub fn analyze_candidates(inputs: &[BridgeCandidateInput]) -> Vec<AnalyzedCandidate> {
    let mut merged: BTreeMap<String, BridgeCandidateInput> = BTreeMap::new();
    for raw in inputs {
        if has_any_sensitive_url(raw) {
            continue;
        }
        let key = raw.url.trim().to_string();
        if key.is_empty() {
            continue;
        }
        merged
            .entry(key)
            .and_modify(|existing| merge_candidate_inputs(existing, raw))
            .or_insert_with(|| raw.clone());
    }

    let mut out = Vec::new();
    for input in merged.into_values() {
        if let Some(analyzed) = analyze_single_candidate(&input) {
            out.push(analyzed);
        }
    }

    out.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.url.cmp(&b.url)));
    out
}

fn has_any_sensitive_url(raw: &BridgeCandidateInput) -> bool {
    is_sensitive_url(&raw.url)
        || raw.base_url.as_deref().is_some_and(is_sensitive_url)
        || raw.page_url.as_deref().is_some_and(is_sensitive_url)
}

fn merge_candidate_inputs(dst: &mut BridgeCandidateInput, src: &BridgeCandidateInput) {
    if dst.manifest_body.is_none() && src.manifest_body.is_some() {
        dst.manifest_body = src.manifest_body.clone();
    }
    if dst.base_url.is_none() && src.base_url.is_some() {
        dst.base_url = src.base_url.clone();
    }
    if dst.title.as_deref().is_none_or(|t| t.trim().is_empty()) && src.title.is_some() {
        dst.title = src.title.clone();
    }
    if dst.mime_type.is_none() && src.mime_type.is_some() {
        dst.mime_type = src.mime_type.clone();
    }
    if dst.kind.is_none() && src.kind.is_some() {
        dst.kind = src.kind;
    }
    dst.eme_encrypted |= src.eme_encrypted;
    dst.headers.extend(src.headers.iter().cloned());
}

fn analyze_single_candidate(input: &BridgeCandidateInput) -> Option<AnalyzedCandidate> {
    let clean_headers = sanitize_bridge_headers(&input.headers);
    let trimmed_url = input.url.trim();
    let base_parsed = input
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| SafeHttpUrl::parse(s).ok());
    let is_blob = trimmed_url.to_ascii_lowercase().starts_with("blob:");

    if let Some(body) = input
        .manifest_body
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let anchor = if is_blob {
            base_parsed.clone()?
        } else {
            base_parsed
                .clone()
                .or_else(|| SafeHttpUrl::parse(trimmed_url).ok())?
        };
        return analyze_inline_manifest(input, &anchor, body, clean_headers);
    }

    if is_blob {
        return None;
    }
    let parsed_url = SafeHttpUrl::parse(trimmed_url).ok()?;
    let lower_path = parsed_url
        .as_str()
        .split('?')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if is_noise_segment_url(&lower_path) {
        return None;
    }

    let kind = classify_passive_kind(input.kind, &lower_path, input.mime_type.as_deref())?;
    let score = base_score_for_kind(kind) + u32::from(!clean_headers.is_empty()) * 5;
    let drm_reason = input
        .eme_encrypted
        .then(|| "Tarayıcı EME (encrypted) olayı tespit edildi".to_string());

    Some(AnalyzedCandidate {
        url: parsed_url.as_str().to_string(),
        resolved_base_url: base_parsed.map(|u| u.as_str().to_string()),
        title: resolve_bridge_title(input.title.as_deref(), &parsed_url),
        kind,
        score,
        resolution_label: None,
        summary: passive_summary(kind),
        has_inline_manifest: false,
        is_drm: input.eme_encrypted,
        drm_reason,
        headers: clean_headers,
    })
}

fn analyze_inline_manifest(
    input: &BridgeCandidateInput,
    anchor: &SafeHttpUrl,
    body: &str,
    clean_headers: Vec<(String, String)>,
) -> Option<AnalyzedCandidate> {
    let format = sniff_manifest_format(body)?;
    let mut is_drm = input.eme_encrypted;
    let mut drm_reason = input
        .eme_encrypted
        .then(|| "Tarayıcı EME (encrypted) olayı tespit edildi".to_string());
    if let Some(raw_drm) = detect_raw_manifest_drm(body) {
        is_drm = true;
        drm_reason.get_or_insert(raw_drm);
    }

    let title = resolve_bridge_title(input.title.as_deref(), anchor);
    match format {
        ManifestFormat::Hls => analyze_inline_hls(
            input,
            anchor,
            body,
            clean_headers,
            title,
            is_drm,
            drm_reason,
        ),
        ManifestFormat::Dash => analyze_inline_dash(
            input,
            anchor,
            body,
            clean_headers,
            title,
            is_drm,
            drm_reason,
        ),
    }
}

fn analyze_inline_hls(
    input: &BridgeCandidateInput,
    anchor: &SafeHttpUrl,
    body: &str,
    clean_headers: Vec<(String, String)>,
    title: String,
    is_drm: bool,
    drm_reason: Option<String>,
) -> Option<AnalyzedCandidate> {
    match parse_hls_manifest(anchor, body.as_bytes()) {
        Ok(ValidatedManifest::Master(master)) => {
            let best_h = master
                .variants
                .iter()
                .filter_map(|v| v.resolution.map(|(_, h)| h))
                .max();
            let res_label = best_h.map(|h| format!("{h}p"));
            let score = 900 + best_h.unwrap_or(0) / 10 + u32::from(!clean_headers.is_empty()) * 5;
            let summary = match &res_label {
                Some(r) => format!("{r} · HLS Master ({} varyant)", master.variants.len()),
                None => format!("HLS Master ({} varyant)", master.variants.len()),
            };
            Some(AnalyzedCandidate {
                url: input.url.trim().to_string(),
                resolved_base_url: Some(anchor.as_str().to_string()),
                title,
                kind: CandidateKind::HlsMaster,
                score,
                resolution_label: res_label,
                summary,
                has_inline_manifest: true,
                is_drm,
                drm_reason,
                headers: clean_headers,
            })
        }
        Ok(ValidatedManifest::Media(media)) => Some(AnalyzedCandidate {
            url: input.url.trim().to_string(),
            resolved_base_url: Some(anchor.as_str().to_string()),
            title,
            kind: CandidateKind::HlsMedia,
            score: 700 + (media.segments.len().min(50) as u32),
            resolution_label: None,
            summary: format!("HLS Akışı ({} parça)", media.segments.len()),
            has_inline_manifest: true,
            is_drm,
            drm_reason,
            headers: clean_headers,
        }),
        Err(CoreError::DrmProtected(reason)) => Some(AnalyzedCandidate {
            url: input.url.trim().to_string(),
            resolved_base_url: Some(anchor.as_str().to_string()),
            title,
            kind: CandidateKind::HlsMedia,
            score: 500,
            resolution_label: None,
            summary: "HLS Akışı (DRM)".to_string(),
            has_inline_manifest: true,
            is_drm: true,
            drm_reason: Some(drm_reason.unwrap_or(reason)),
            headers: clean_headers,
        }),
        Err(_) => None,
    }
}

fn analyze_inline_dash(
    input: &BridgeCandidateInput,
    anchor: &SafeHttpUrl,
    body: &str,
    clean_headers: Vec<(String, String)>,
    title: String,
    is_drm: bool,
    drm_reason: Option<String>,
) -> Option<AnalyzedCandidate> {
    match parse_dash_manifest(anchor, body.as_bytes()) {
        Ok(dash) => {
            let best_h = dash.tracks.iter().filter_map(|t| t.height).max();
            let res_label = best_h.map(|h| format!("{h}p"));
            let score = 850 + best_h.unwrap_or(0) / 10;
            let summary = match &res_label {
                Some(r) => format!("{r} · DASH MPD ({} parça akış)", dash.tracks.len()),
                None => format!("DASH MPD ({} akış)", dash.tracks.len()),
            };
            Some(AnalyzedCandidate {
                url: input.url.trim().to_string(),
                resolved_base_url: Some(anchor.as_str().to_string()),
                title,
                kind: CandidateKind::DashMpd,
                score,
                resolution_label: res_label,
                summary,
                has_inline_manifest: true,
                is_drm,
                drm_reason,
                headers: clean_headers,
            })
        }
        Err(CoreError::DrmProtected(reason)) => Some(AnalyzedCandidate {
            url: input.url.trim().to_string(),
            resolved_base_url: Some(anchor.as_str().to_string()),
            title,
            kind: CandidateKind::DashMpd,
            score: 500,
            resolution_label: None,
            summary: "DASH Akışı (DRM)".to_string(),
            has_inline_manifest: true,
            is_drm: true,
            drm_reason: Some(drm_reason.unwrap_or(reason)),
            headers: clean_headers,
        }),
        Err(_) => None,
    }
}

fn is_noise_segment_url(lower_path: &str) -> bool {
    lower_path.ends_with(".ts")
        || lower_path.ends_with(".m4s")
        || lower_path.ends_with(".vtt")
        || lower_path.ends_with(".srt")
        || lower_path.ends_with(".key")
}

fn classify_passive_kind(
    hint: Option<CandidateKind>,
    lower_path: &str,
    mime_type: Option<&str>,
) -> Option<CandidateKind> {
    if lower_path.ends_with(".m3u8") {
        return Some(match hint {
            Some(CandidateKind::HlsMaster) => CandidateKind::HlsMaster,
            _ => CandidateKind::HlsMedia,
        });
    }
    if lower_path.ends_with(".mpd") {
        return Some(CandidateKind::DashMpd);
    }
    if lower_path.ends_with(".m4a")
        || lower_path.ends_with(".mp3")
        || lower_path.ends_with(".aac")
        || lower_path.ends_with(".opus")
    {
        return Some(CandidateKind::DirectAudio);
    }
    if lower_path.ends_with(".mp4") || lower_path.ends_with(".webm") || lower_path.ends_with(".mkv")
    {
        return Some(CandidateKind::DirectVideo);
    }
    let mime = mime_type.unwrap_or("").to_ascii_lowercase();
    if mime.contains("mpegurl") {
        return Some(CandidateKind::HlsMedia);
    }
    if mime.contains("dash+xml") {
        return Some(CandidateKind::DashMpd);
    }
    if mime.starts_with("audio/") {
        return Some(CandidateKind::DirectAudio);
    }
    if mime.starts_with("video/") {
        return Some(CandidateKind::DirectVideo);
    }
    hint
}

fn base_score_for_kind(kind: CandidateKind) -> u32 {
    match kind {
        CandidateKind::HlsMaster => 880,
        CandidateKind::DashMpd => 820,
        CandidateKind::HlsMedia => 680,
        CandidateKind::DirectVideo => 540,
        CandidateKind::DirectAudio => 420,
        CandidateKind::PageUrl => 200,
    }
}

fn passive_summary(kind: CandidateKind) -> String {
    match kind {
        CandidateKind::HlsMaster => "HLS Master Akışı".to_string(),
        CandidateKind::HlsMedia => "HLS Akışı".to_string(),
        CandidateKind::DashMpd => "DASH MPD Akışı".to_string(),
        CandidateKind::DirectVideo => "Doğrudan Video".to_string(),
        CandidateKind::DirectAudio => "Doğrudan Ses".to_string(),
        CandidateKind::PageUrl => "Sayfa Bağlantısı".to_string(),
    }
}
