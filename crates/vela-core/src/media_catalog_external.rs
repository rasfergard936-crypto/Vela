use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::bridge::{ValidatedBridgeSubtitle, MAX_BRIDGE_SUBTITLES};
use crate::error::CoreError;
use crate::media_catalog::ResolvedCatalog;
use crate::media_types::ResolvedMedia;
use crate::subtitle::SubtitleSourcePlan;
use crate::tracks::{AvailableTracks, MediaPreferences, MediaSelection, SubtitleTrackOption};
use crate::types::FormatProfile;
use crate::url::SafeHttpUrl;

const EXT_SUB_PREFIX: &str = "ext_sub:";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalSubtitleSource {
    pub url: SafeHttpUrl,
    pub language: String,
    pub iso639_2: String,
    pub label: String,
    pub format: String,
    pub headers: Vec<(String, String)>,
    pub is_forced: bool,
}

impl From<ValidatedBridgeSubtitle> for ExternalSubtitleSource {
    fn from(sub: ValidatedBridgeSubtitle) -> Self {
        Self {
            url: sub.url,
            language: sub.language,
            iso639_2: sub.iso639_2,
            label: sub.label,
            format: sub.format,
            headers: sub.headers,
            is_forced: sub.is_forced,
        }
    }
}

pub(crate) fn dedup_external_subtitles(
    subs: Vec<ExternalSubtitleSource>,
) -> Vec<ExternalSubtitleSource> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for sub in subs {
        if out.len() >= MAX_BRIDGE_SUBTITLES {
            break;
        }
        if seen.insert(sub.url.as_str().to_string()) {
            out.push(sub);
        }
    }
    out
}

pub(crate) fn external_available_tracks(
    inner: &ResolvedCatalog,
    external: &[ExternalSubtitleSource],
    profile: FormatProfile,
) -> AvailableTracks {
    let mut tracks = inner.options(profile);
    let inner_urls = collect_inner_subtitle_urls(inner);
    for (idx, sub) in external.iter().enumerate() {
        if inner_urls.contains(sub.url.as_str()) {
            continue;
        }
        tracks.subtitles.push(SubtitleTrackOption {
            id: format!("{EXT_SUB_PREFIX}{idx}"),
            label: sub.label.clone(),
            language: sub.language.clone(),
            iso639_2: sub.iso639_2.clone(),
            is_auto: false,
            is_forced: sub.is_forced,
            format: sub.format.clone(),
        });
    }
    tracks
}

pub(crate) fn build_external_media(
    inner: &ResolvedCatalog,
    external: &[ExternalSubtitleSource],
    selection: &MediaSelection,
    prefs: &MediaPreferences,
) -> Result<ResolvedMedia, CoreError> {
    let mut inner_sub_ids = Vec::new();
    let mut ext_indices = Vec::new();
    let mut seen_idx = HashSet::new();

    for sid in &selection.subtitle_ids {
        if let Some(raw_idx) = sid.strip_prefix(EXT_SUB_PREFIX) {
            if let Ok(idx) = raw_idx.parse::<usize>() {
                if seen_idx.insert(idx) {
                    ext_indices.push(idx);
                }
            }
        } else {
            inner_sub_ids.push(sid.clone());
        }
    }

    let inner_selection = MediaSelection {
        subtitle_ids: inner_sub_ids,
        ..selection.clone()
    };
    let mut media = inner.build_resolved_media(&inner_selection, prefs)?;
    let existing_count = media.subtitles.len();
    let mut existing_urls: HashSet<String> = media
        .subtitles
        .iter()
        .filter_map(subtitle_plan_url)
        .map(str::to_string)
        .collect();

    for idx in ext_indices {
        let Some(sub) = external.get(idx) else {
            continue;
        };
        if !existing_urls.insert(sub.url.as_str().to_string()) {
            continue;
        }
        media.subtitles.push(SubtitleSourcePlan::DirectUrl {
            url: sub.url.clone(),
            headers: sub.headers.clone(),
            ext: sub.format.clone(),
            language: sub.language.clone(),
            iso639_2: sub.iso639_2.clone(),
            label: sub.label.clone(),
        });
    }

    media.subtitle_delivery = selection.subtitle_delivery;
    let total_subs = media.subtitles.len();
    if total_subs > existing_count {
        media.summary = update_summary_subtitle_count(&media.summary, existing_count, total_subs);
    }
    Ok(media)
}

fn collect_inner_subtitle_urls(catalog: &ResolvedCatalog) -> HashSet<String> {
    let mut urls = HashSet::new();
    match catalog {
        ResolvedCatalog::HlsMaster { master, .. } => {
            for s in &master.subtitle_renditions {
                urls.insert(s.url.as_str().to_string());
            }
        }
        ResolvedCatalog::Ytdlp { raw, .. } => {
            for list in raw.subtitles.values() {
                for s in list {
                    if let Some(u) = s.url.as_deref() {
                        urls.insert(u.to_string());
                    }
                }
            }
        }
        ResolvedCatalog::DashManifest { .. } | ResolvedCatalog::SingleSource { .. } => {}
        ResolvedCatalog::WithExternalSubtitles {
            inner,
            external_subtitles,
        } => {
            urls.extend(collect_inner_subtitle_urls(inner));
            for s in external_subtitles {
                urls.insert(s.url.as_str().to_string());
            }
        }
    }
    urls
}

fn subtitle_plan_url(plan: &SubtitleSourcePlan) -> Option<&str> {
    match plan {
        SubtitleSourcePlan::DirectUrl { url, .. } => Some(url.as_str()),
        SubtitleSourcePlan::HlsPlaylist { playlist_url, .. } => Some(playlist_url.as_str()),
        SubtitleSourcePlan::DashPlaylist { .. } => None,
    }
}

fn update_summary_subtitle_count(summary: &str, old_count: usize, new_count: usize) -> String {
    let new_tag = format!(" · +{new_count} Altyazı");
    if old_count > 0 {
        let old_tag = format!(" · +{old_count} Altyazı");
        if summary.contains(&old_tag) {
            return summary.replace(&old_tag, &new_tag);
        }
    }
    format!("{summary}{new_tag}")
}
