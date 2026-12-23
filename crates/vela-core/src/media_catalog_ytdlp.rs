use std::collections::{BTreeMap, HashMap, HashSet};

use crate::error::CoreError;
use crate::media_catalog::{format_height_label, format_quality_detail};
use crate::media_select::{parse_all_candidates, select_media_plan_with_selection};
use crate::media_types::{RawMediaInfo, RawSubtitle, ResolvedMedia, SelectedStreamPlan};
use crate::subtitle::SubtitleSourcePlan;
use crate::tracks::{
    normalize_lang_code, to_iso639_2, turkish_language_name, AudioLanguagePreference,
    AudioTrackOption, AudioTrackRole, AvailableTracks, MediaPreferences, MediaSelection,
    SubtitleTrackOption, VideoQualityOption,
};
use crate::types::FormatProfile;
use crate::url::SafeHttpUrl;

pub(crate) fn ytdlp_available_tracks(
    raw: &RawMediaInfo,
    profile: FormatProfile,
) -> AvailableTracks {
    let (candidates, _, _, _) = parse_all_candidates(raw);
    let mut by_height: BTreeMap<u32, VideoQualityOption> = BTreeMap::new();
    let mut by_audio: HashMap<String, AudioTrackOption> = HashMap::new();

    for c in &candidates {
        if c.has_video && c.height > 0 {
            let prefer_mp4 = profile == FormatProfile::Mp4Universal;
            let replace = by_height.get(&c.height).is_none_or(|prev| {
                let prev_h264 = prev.codec.as_deref() == Some("H.264");
                (prefer_mp4 && c.is_h264 && !prev_h264)
                    || (c.is_h264 == prev_h264 && c.fps.unwrap_or(0) > prev.fps.unwrap_or(0))
            });
            if replace {
                let requires_mkv = prefer_mp4 && !c.is_h264;
                by_height.insert(
                    c.height,
                    VideoQualityOption {
                        id: format!("h:{}", c.height),
                        label: format_height_label(c.height),
                        detail: format_quality_detail(
                            c.vcodec_label.as_deref(),
                            c.fps,
                            requires_mkv,
                        ),
                        height: c.height,
                        fps: c.fps,
                        codec: c.vcodec_label.clone(),
                        estimated_bytes: c.expected_bytes,
                        requires_mkv,
                    },
                );
            }
        }
        if c.has_audio {
            by_audio
                .entry(c.audio_track_id.clone())
                .or_insert_with(|| AudioTrackOption {
                    id: c.audio_track_id.clone(),
                    label: c.audio_label.clone(),
                    language: c.language.clone(),
                    role: c.audio_role,
                    is_original: c.audio_role == AudioTrackRole::Original,
                    is_default: matches!(
                        c.audio_role,
                        AudioTrackRole::Original | AudioTrackRole::Default
                    ),
                    channels: c.channels,
                });
        }
    }

    let mut qualities: Vec<VideoQualityOption> = by_height.into_values().collect();
    qualities.sort_by_key(|q| std::cmp::Reverse(q.height));
    let mut audio_tracks: Vec<AudioTrackOption> = by_audio.into_values().collect();
    audio_tracks.sort_by_key(|a| (a.role, a.label.clone()));
    let subtitles = collect_ytdlp_subtitles(raw);
    AvailableTracks {
        qualities,
        audio_tracks,
        subtitles,
    }
}

fn collect_ytdlp_subtitles(raw: &RawMediaInfo) -> Vec<SubtitleTrackOption> {
    let orig_norm = raw
        .language
        .as_deref()
        .map(normalize_lang_code)
        .filter(|s| !s.is_empty());
    let mut manual = Vec::new();
    let mut auto = Vec::new();

    for (code, entries) in &raw.subtitles {
        if let Some(best) = pick_best_raw_subtitle(entries) {
            manual.push(build_sub_option(code, best, false));
        }
    }
    let mut seen_auto_norm = HashSet::new();
    for (code, entries) in &raw.automatic_captions {
        if let Some(best) = pick_best_raw_subtitle(entries) {
            let norm = normalize_lang_code(code);
            let is_orig = code.to_ascii_lowercase().ends_with("-orig");
            if !norm.is_empty() && !is_orig && seen_auto_norm.contains(&norm) {
                continue;
            }
            if !norm.is_empty() {
                seen_auto_norm.insert(norm);
            }
            auto.push(build_sub_option(code, best, true));
        }
    }

    let sort_sub = |s: &SubtitleTrackOption| {
        let rank = if s.language == "tr" {
            0u8
        } else if s.language == "en" {
            1
        } else if orig_norm.as_deref() == Some(s.language.as_str()) {
            2
        } else {
            3
        };
        (rank, s.label.clone())
    };
    manual.sort_by_key(sort_sub);
    auto.sort_by_key(sort_sub);
    manual.extend(auto);
    manual
}

fn build_sub_option(code: &str, best: &RawSubtitle, is_auto: bool) -> SubtitleTrackOption {
    let norm = normalize_lang_code(code);
    let name = turkish_language_name(code, best.name.as_deref());
    SubtitleTrackOption {
        id: format!("sub:{}:{code}", if is_auto { "a" } else { "m" }),
        label: if is_auto {
            format!("{name} (Oto)")
        } else {
            name
        },
        language: if norm.is_empty() {
            code.to_string()
        } else {
            norm
        },
        iso639_2: to_iso639_2(code).to_string(),
        is_auto,
        is_forced: false,
        format: best.ext.clone().unwrap_or_else(|| "vtt".to_string()),
    }
}

fn pick_best_raw_subtitle(entries: &[RawSubtitle]) -> Option<&RawSubtitle> {
    let rank = |ext: &str| match ext.to_ascii_lowercase().as_str() {
        "vtt" => 0u8,
        "srt" => 1,
        "ass" | "ssa" => 2,
        "ttml" | "srv3" => 3,
        _ => 9,
    };
    entries
        .iter()
        .filter(|e| {
            e.url
                .as_deref()
                .is_some_and(|u| SafeHttpUrl::parse(u).is_ok())
                && e.ext.as_deref().is_some_and(|ext| rank(ext) < 9)
        })
        .min_by_key(|e| rank(e.ext.as_deref().unwrap_or("")))
}

pub(crate) fn build_ytdlp_media(
    raw: &RawMediaInfo,
    source_url: &Option<SafeHttpUrl>,
    selection: &MediaSelection,
    prefs: &MediaPreferences,
) -> Result<ResolvedMedia, CoreError> {
    let target_height = selection
        .quality_id
        .as_deref()
        .and_then(|id| id.strip_prefix("h:"))
        .and_then(|h| h.parse::<u32>().ok());
    let mut media = select_media_plan_with_selection(
        raw.clone(),
        selection.format_profile,
        source_url.as_ref(),
        target_height,
        selection.audio_track_id.as_deref(),
        prefs.audio_preference,
    )?;

    let headers: Vec<(String, String)> = raw
        .http_headers
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let mut subs = Vec::new();
    let mut sub_langs = Vec::new();
    let mut include_auto_subs = false;
    for sid in &selection.subtitle_ids {
        let (is_auto, code, map) = if let Some(c) = sid.strip_prefix("sub:m:") {
            (false, c, &raw.subtitles)
        } else if let Some(c) = sid.strip_prefix("sub:a:") {
            include_auto_subs = true;
            (true, c, &raw.automatic_captions)
        } else {
            continue;
        };
        let Some(best) = map.get(code).and_then(|v| pick_best_raw_subtitle(v)) else {
            continue;
        };
        let Some(url) = best.url.as_deref().and_then(|u| SafeHttpUrl::parse(u).ok()) else {
            continue;
        };
        let norm = normalize_lang_code(code);
        let base_label = turkish_language_name(code, best.name.as_deref());
        subs.push(SubtitleSourcePlan::DirectUrl {
            url,
            headers: headers.clone(),
            ext: best.ext.clone().unwrap_or_else(|| "vtt".to_string()),
            language: if norm.is_empty() {
                code.to_string()
            } else {
                norm
            },
            iso639_2: to_iso639_2(code).to_string(),
            label: if is_auto {
                format!("{base_label} (Oto)")
            } else {
                base_label
            },
        });
        sub_langs.push(code.to_string());
    }

    media.subtitles = subs;
    media.subtitle_delivery = selection.subtitle_delivery;
    if let SelectedStreamPlan::YtdlpFallback {
        quality_max_height,
        audio_language,
        audio_prefer_original,
        subtitle_langs,
        include_auto_subs: fb_auto,
        subtitle_delivery,
        ..
    } = &mut media.plan
    {
        *quality_max_height = target_height;
        *audio_language = selection
            .audio_track_id
            .as_deref()
            .and_then(|id| id.split(':').next())
            .filter(|l| *l != "und" && !l.is_empty())
            .map(str::to_string);
        *audio_prefer_original = prefs.audio_preference == AudioLanguagePreference::Original;
        *subtitle_langs = sub_langs;
        *fb_auto = include_auto_subs;
        *subtitle_delivery = selection.subtitle_delivery;
    }
    if !media.subtitles.is_empty() {
        media.summary = format!("{} · +{} Altyazı", media.summary, media.subtitles.len());
    }
    Ok(media)
}
