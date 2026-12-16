use std::collections::{BTreeMap, HashMap};

use crate::bridge::classify::{
    base_score_for_kind, candidate_source_host, candidate_source_url, canonical_url_key,
    classify_passive_kind, format_source_hint, is_manifest_url_path, is_noise_segment_mime,
    is_noise_segment_url, kind_tier, passive_summary,
};
use crate::bridge::enqueue::resolve_bridge_title;
use crate::bridge::inline::{analyze_inline_manifest, AnalyzedEntry, InlineAnalysis};
use crate::bridge::privacy::is_sensitive_url;
use crate::bridge::protocol::{
    sanitize_bridge_headers, AnalyzedCandidate, BridgeCandidateInput, CandidateKind,
};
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

    let mut entries: Vec<AnalyzedEntry> = merged
        .into_values()
        .filter_map(|input| analyze_single_candidate(&input))
        .collect();

    let mut out = fold_hls_children(&mut entries);
    sort_candidates(&mut out);
    attach_source_hints(&mut out);

    if out.len() > 1 {
        for candidate in &mut out {
            if let Some(host) = candidate_source_host(candidate) {
                if !candidate.summary.contains(&host) {
                    candidate.summary = format!("{} · {host}", candidate.summary);
                }
            }
        }
    }

    out
}

fn sort_candidates(out: &mut [AnalyzedCandidate]) {
    out.sort_by(|a, b| {
        kind_tier(b.kind)
            .cmp(&kind_tier(a.kind))
            .then_with(|| b.capture_seq.cmp(&a.capture_seq))
            .then_with(|| b.score.cmp(&a.score))
            .then_with(|| a.url.cmp(&b.url))
    });
}

fn attach_source_hints(out: &mut [AnalyzedCandidate]) {
    for candidate in out {
        candidate.source_hint = candidate_source_url(candidate).map(|u| format_source_hint(&u));
    }
}

fn fold_hls_children(entries: &mut [AnalyzedEntry]) -> Vec<AnalyzedCandidate> {
    let mut child_to_parents: HashMap<String, Vec<usize>> = HashMap::new();
    for (idx, entry) in entries.iter().enumerate() {
        if entry.candidate.kind == CandidateKind::HlsMaster {
            for child_url in &entry.owned_hls_children {
                child_to_parents
                    .entry(child_url.clone())
                    .or_default()
                    .push(idx);
            }
        }
    }

    let mut folded = vec![false; entries.len()];
    let mut drm_updates: Vec<(usize, Option<String>)> = Vec::new();

    for (idx, entry) in entries.iter().enumerate() {
        if entry.candidate.kind != CandidateKind::HlsMedia {
            continue;
        }
        let url_key = canonical_url_key(&entry.candidate.url);
        let base_key = entry
            .candidate
            .resolved_base_url
            .as_deref()
            .map(canonical_url_key);

        let mut matched_parents: Vec<usize> = Vec::new();
        if let Some(parents) = child_to_parents.get(&url_key) {
            matched_parents.extend(parents.iter().copied());
        }
        if let Some(ref bkey) = base_key {
            if let Some(parents) = child_to_parents.get(bkey) {
                for &p in parents {
                    if !matched_parents.contains(&p) {
                        matched_parents.push(p);
                    }
                }
            }
        }

        if !matched_parents.is_empty() {
            folded[idx] = true;
            if entry.candidate.is_drm {
                for p in matched_parents {
                    drm_updates.push((p, entry.candidate.drm_reason.clone()));
                }
            }
        }
    }

    for (parent_idx, reason) in drm_updates {
        entries[parent_idx].candidate.is_drm = true;
        if entries[parent_idx].candidate.drm_reason.is_none() {
            entries[parent_idx].candidate.drm_reason = reason;
        }
    }

    entries
        .iter()
        .enumerate()
        .filter(|(idx, _)| !folded[*idx])
        .map(|(_, entry)| entry.candidate.clone())
        .collect()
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
    dst.capture_seq = dst.capture_seq.max(src.capture_seq);
    dst.headers.extend(src.headers.iter().cloned());
}

fn analyze_single_candidate(input: &BridgeCandidateInput) -> Option<AnalyzedEntry> {
    let clean_headers = sanitize_bridge_headers(&input.headers);
    let trimmed_url = input.url.trim();
    let base_parsed = input
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| SafeHttpUrl::parse(s).ok());
    let is_blob = trimmed_url.to_ascii_lowercase().starts_with("blob:");

    let mut fallback_drm = input.eme_encrypted;
    let mut fallback_drm_reason = input
        .eme_encrypted
        .then(|| "Tarayıcı EME (encrypted) olayı tespit edildi".to_string());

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
        match analyze_inline_manifest(input, &anchor, body, clean_headers.clone()) {
            InlineAnalysis::Matched(entry) => return Some(*entry),
            InlineAnalysis::SecurityRejected => return None,
            InlineAnalysis::FallbackToPassive { is_drm, drm_reason } => {
                if is_blob {
                    return None;
                }
                let parsed_check = SafeHttpUrl::parse(trimmed_url).ok()?;
                let check_path = parsed_check
                    .as_str()
                    .split(['?', '#'])
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if !is_manifest_url_path(&check_path) {
                    return None;
                }
                fallback_drm |= is_drm;
                if fallback_drm_reason.is_none() {
                    fallback_drm_reason = drm_reason;
                }
            }
        }
    }

    if is_blob {
        return None;
    }
    let parsed_url = SafeHttpUrl::parse(trimmed_url).ok()?;
    let lower_path = parsed_url
        .as_str()
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if is_noise_segment_url(&lower_path) || is_noise_segment_mime(input.mime_type.as_deref()) {
        return None;
    }

    let kind = classify_passive_kind(input.kind, &lower_path, input.mime_type.as_deref())?;
    let score = base_score_for_kind(kind) + u32::from(!clean_headers.is_empty()) * 5;

    Some(AnalyzedEntry {
        candidate: AnalyzedCandidate {
            url: parsed_url.as_str().to_string(),
            resolved_base_url: base_parsed.map(|u| u.as_str().to_string()),
            title: resolve_bridge_title(input.title.as_deref(), &parsed_url),
            kind,
            score,
            resolution_label: None,
            summary: passive_summary(kind),
            has_inline_manifest: false,
            is_drm: fallback_drm,
            drm_reason: fallback_drm_reason,
            headers: clean_headers,
            capture_seq: input.capture_seq,
            source_hint: None,
        },
        owned_hls_children: Vec::new(),
    })
}
