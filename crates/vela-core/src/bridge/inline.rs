use crate::bridge::classify::format_hls_master_summary;
use crate::bridge::enqueue::{
    detect_raw_manifest_drm, resolve_bridge_title, sniff_manifest_format, ManifestFormat,
};
use crate::bridge::protocol::{AnalyzedCandidate, BridgeCandidateInput, CandidateKind};
use crate::error::CoreError;
use crate::manifest::{parse_dash_manifest, parse_hls_manifest, ValidatedManifest};
use crate::url::SafeHttpUrl;

pub(crate) struct AnalyzedEntry {
    pub(crate) candidate: AnalyzedCandidate,
    pub(crate) owned_hls_children: Vec<String>,
}

pub(crate) enum InlineAnalysis {
    Matched(Box<AnalyzedEntry>),
    SecurityRejected,
    FallbackToPassive {
        is_drm: bool,
        drm_reason: Option<String>,
    },
}

pub(crate) fn analyze_inline_manifest(
    input: &BridgeCandidateInput,
    anchor: &SafeHttpUrl,
    body: &str,
    clean_headers: Vec<(String, String)>,
) -> InlineAnalysis {
    let mut is_drm = input.eme_encrypted;
    let mut drm_reason = input
        .eme_encrypted
        .then(|| "Tarayıcı EME (encrypted) olayı tespit edildi".to_string());
    if let Some(raw_drm) = detect_raw_manifest_drm(body) {
        is_drm = true;
        drm_reason.get_or_insert(raw_drm);
    }

    let Some(format) = sniff_manifest_format(body) else {
        return InlineAnalysis::FallbackToPassive { is_drm, drm_reason };
    };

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

fn is_security_error(err: &CoreError) -> bool {
    matches!(
        err,
        CoreError::ManifestSecurityViolation(_)
            | CoreError::UnsafeScheme(_)
            | CoreError::ForbiddenControlChar
    )
}

fn analyze_inline_hls(
    input: &BridgeCandidateInput,
    anchor: &SafeHttpUrl,
    body: &str,
    clean_headers: Vec<(String, String)>,
    title: String,
    is_drm: bool,
    drm_reason: Option<String>,
) -> InlineAnalysis {
    match parse_hls_manifest(anchor, body.as_bytes()) {
        Ok(ValidatedManifest::Master(master)) => {
            let best_h = master
                .variants
                .iter()
                .filter_map(|v| v.resolution.map(|(_, h)| h))
                .max();
            let res_label = best_h.map(|h| format!("{h}p"));
            let score = 900 + best_h.unwrap_or(0) / 10 + u32::from(!clean_headers.is_empty()) * 5;
            let summary = format_hls_master_summary(
                res_label.as_deref(),
                master.variants.len(),
                master.audio_renditions.len(),
            );
            let mut owned_hls_children: Vec<String> = master
                .variants
                .iter()
                .map(|v| v.url.as_str().to_string())
                .collect();
            owned_hls_children.extend(
                master
                    .audio_renditions
                    .iter()
                    .map(|a| a.url.as_str().to_string()),
            );
            InlineAnalysis::Matched(Box::new(AnalyzedEntry {
                candidate: AnalyzedCandidate {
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
                    capture_seq: input.capture_seq,
                    source_hint: None,
                },
                owned_hls_children,
            }))
        }
        Ok(ValidatedManifest::Media(media)) => InlineAnalysis::Matched(Box::new(AnalyzedEntry {
            candidate: AnalyzedCandidate {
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
                capture_seq: input.capture_seq,
                source_hint: None,
            },
            owned_hls_children: Vec::new(),
        })),
        Err(err) => inline_error(
            input,
            anchor,
            CandidateKind::HlsMedia,
            clean_headers,
            drm_reason,
            err,
        ),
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
) -> InlineAnalysis {
    match parse_dash_manifest(anchor, body.as_bytes()) {
        Ok(dash) => {
            let best_h = dash.tracks.iter().filter_map(|t| t.height).max();
            let res_label = best_h.map(|h| format!("{h}p"));
            let score = 850 + best_h.unwrap_or(0) / 10;
            let summary = match &res_label {
                Some(r) => format!("{r} · DASH MPD ({} parça akış)", dash.tracks.len()),
                None => format!("DASH MPD ({} akış)", dash.tracks.len()),
            };
            InlineAnalysis::Matched(Box::new(AnalyzedEntry {
                candidate: AnalyzedCandidate {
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
                    capture_seq: input.capture_seq,
                    source_hint: None,
                },
                owned_hls_children: Vec::new(),
            }))
        }
        Err(err) => inline_error(
            input,
            anchor,
            CandidateKind::DashMpd,
            clean_headers,
            drm_reason,
            err,
        ),
    }
}

// Keep the body attached for known unsupported presentations, including blob URLs.
// A passive candidate would drop the reason and could be routed as a direct file.
fn inline_error(
    input: &BridgeCandidateInput,
    anchor: &SafeHttpUrl,
    kind: CandidateKind,
    headers: Vec<(String, String)>,
    mut drm_reason: Option<String>,
    err: CoreError,
) -> InlineAnalysis {
    let summary = match err {
        CoreError::DrmProtected(reason) => {
            drm_reason.get_or_insert(reason);
            if kind == CandidateKind::HlsMedia {
                "HLS Akışı (DRM)"
            } else {
                "DASH Akışı (DRM)"
            }
            .to_string()
        }
        CoreError::UnfinishedStream | CoreError::MultipleDashPeriods => err.to_string(),
        _ if is_security_error(&err) => return InlineAnalysis::SecurityRejected,
        _ => {
            return InlineAnalysis::FallbackToPassive {
                is_drm: drm_reason.is_some(),
                drm_reason,
            }
        }
    };
    InlineAnalysis::Matched(Box::new(AnalyzedEntry {
        candidate: AnalyzedCandidate {
            url: input.url.trim().to_string(),
            resolved_base_url: Some(anchor.as_str().to_string()),
            title: resolve_bridge_title(input.title.as_deref(), anchor),
            kind,
            score: 500,
            resolution_label: None,
            summary,
            has_inline_manifest: true,
            is_drm: drm_reason.is_some(),
            drm_reason,
            headers,
            capture_seq: input.capture_seq,
            source_hint: None,
        },
        owned_hls_children: Vec::new(),
    }))
}
