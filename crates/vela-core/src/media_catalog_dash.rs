use std::collections::BTreeMap;

use crate::error::CoreError;
use crate::manifest::{DashManifest, DashTrack};
use crate::media_catalog::{
    compose_media_summary, format_height_label, format_quality_detail,
    is_mp4_compatible_audio_codec, is_mp4_compatible_video_codec, resolve_video_container,
};
use crate::media_types::{ResolvedMedia, SelectedStreamPlan};
use crate::path::SanitizedFilename;
use crate::subtitle::SubtitleSourcePlan;
use crate::tracks::{
    format_audio_label, normalize_lang_code, to_iso639_2, turkish_language_name,
    AudioTrackMetadata, AudioTrackOption, AudioTrackRole, AvailableTracks, MediaPreferences,
    MediaSelection, SubtitleTrackOption, VideoQualityOption,
};
use crate::types::{EngineKind, FormatProfile};
use crate::url::SafeHttpUrl;
use crate::StreamKind;

pub(crate) fn dash_available_tracks(
    manifest: &DashManifest,
    profile: FormatProfile,
) -> AvailableTracks {
    let mut by_height: BTreeMap<u32, (bool, u64, VideoQualityOption)> = BTreeMap::new();
    let mut audio_tracks = Vec::new();
    let mut subtitles = Vec::new();
    for t in &manifest.tracks {
        match t.kind {
            StreamKind::Video => {
                if let Some(h) = t.height.filter(|&h| h > 0) {
                    let video_compat = t
                        .codecs
                        .as_deref()
                        .is_none_or(is_mp4_compatible_video_codec);
                    let requires_mkv = profile == FormatProfile::Mp4Universal && !video_compat;
                    let prefer_compat = profile == FormatProfile::Mp4Universal && video_compat;
                    let replace = by_height.get(&h).is_none_or(|(prev_compat, prev_bw, _)| {
                        (prefer_compat && !*prev_compat)
                            || (prefer_compat == *prev_compat && t.bandwidth > *prev_bw)
                    });
                    if replace {
                        by_height.insert(
                            h,
                            (
                                prefer_compat,
                                t.bandwidth,
                                VideoQualityOption {
                                    id: format!("dash_v:{}", t.id),
                                    label: format_height_label(h),
                                    detail: format_quality_detail(
                                        t.codecs.as_deref(),
                                        None,
                                        requires_mkv,
                                    ),
                                    height: h,
                                    fps: None,
                                    codec: t.codecs.clone(),
                                    estimated_bytes: None,
                                    requires_mkv,
                                },
                            ),
                        );
                    }
                }
            }
            StreamKind::Audio => {
                let role = dash_audio_role(t);
                let norm = t
                    .language
                    .as_deref()
                    .map(normalize_lang_code)
                    .filter(|s| !s.is_empty());
                audio_tracks.push(AudioTrackOption {
                    id: format!("dash_a:{}", t.id),
                    label: format_audio_label(norm.as_deref(), t.label.as_deref(), role),
                    language: norm,
                    role,
                    is_original: role == AudioTrackRole::Original,
                    is_default: matches!(role, AudioTrackRole::Original | AudioTrackRole::Default),
                    channels: None,
                });
            }
            StreamKind::Subtitle => {
                let raw_lang = t.language.as_deref().unwrap_or("und");
                let norm = normalize_lang_code(raw_lang);
                subtitles.push(SubtitleTrackOption {
                    id: format!("dash_s:{}", t.id),
                    label: turkish_language_name(raw_lang, t.label.as_deref()),
                    language: if norm.is_empty() {
                        raw_lang.to_string()
                    } else {
                        norm
                    },
                    iso639_2: to_iso639_2(raw_lang).to_string(),
                    is_auto: false,
                    is_forced: false,
                    format: dash_sub_ext(t).to_string(),
                });
            }
        }
    }
    let mut qualities: Vec<VideoQualityOption> =
        by_height.into_values().map(|(_, _, opt)| opt).collect();
    qualities.sort_by_key(|q| std::cmp::Reverse(q.height));
    audio_tracks.sort_by_key(|a| (a.role, a.label.clone()));
    AvailableTracks {
        qualities,
        audio_tracks,
        subtitles,
    }
}

fn dash_sub_ext(t: &DashTrack) -> &'static str {
    let is_ttml = t
        .mime_type
        .as_deref()
        .is_some_and(|m| m.to_ascii_lowercase().contains("ttml"))
        || t.codecs
            .as_deref()
            .is_some_and(|c| c.to_ascii_lowercase().contains("stpp"));
    if is_ttml {
        "ttml"
    } else {
        "vtt"
    }
}

fn dash_audio_role(t: &DashTrack) -> AudioTrackRole {
    if t.roles.iter().any(|r| r.eq_ignore_ascii_case("main")) {
        AudioTrackRole::Original
    } else if t.roles.iter().any(|r| {
        let l = r.to_ascii_lowercase();
        l == "description" || l == "commentary"
    }) {
        AudioTrackRole::Descriptive
    } else if t.roles.iter().any(|r| {
        let l = r.to_ascii_lowercase();
        l == "dub" || l == "alternate"
    }) {
        AudioTrackRole::Dub
    } else {
        AudioTrackRole::Default
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_dash_media(
    url: &SafeHttpUrl,
    manifest: &DashManifest,
    raw_xml: Option<&str>,
    headers: &[(String, String)],
    title: &str,
    selection: &MediaSelection,
    prefs: &MediaPreferences,
) -> Result<ResolvedMedia, CoreError> {
    let v_id = selection
        .quality_id
        .as_deref()
        .and_then(|id| id.strip_prefix("dash_v:"));
    let a_id = selection
        .audio_track_id
        .as_deref()
        .and_then(|id| id.strip_prefix("dash_a:"));
    let sel =
        manifest.select_tracks_for(selection.format_profile, v_id, a_id, prefs.audio_preference)?;
    let subs: Vec<SubtitleSourcePlan> = selection
        .subtitle_ids
        .iter()
        .filter_map(|sid| sid.strip_prefix("dash_s:"))
        .filter_map(|tid| {
            manifest
                .tracks
                .iter()
                .find(|t| t.kind == StreamKind::Subtitle && t.id == tid)
        })
        .map(|t| {
            let raw_lang = t.language.as_deref().unwrap_or("und");
            let norm = normalize_lang_code(raw_lang);
            SubtitleSourcePlan::DashPlaylist {
                playlist: t.playlist.clone(),
                headers: headers.to_vec(),
                ext: dash_sub_ext(t).to_string(),
                language: if norm.is_empty() {
                    raw_lang.to_string()
                } else {
                    norm
                },
                iso639_2: to_iso639_2(raw_lang).to_string(),
                label: turkish_language_name(raw_lang, t.label.as_deref()),
            }
        })
        .collect();
    let quality_label = if selection.format_profile.is_audio_only() {
        "Ses".to_string()
    } else {
        sel.video
            .as_ref()
            .and_then(|v| v.height)
            .map_or_else(|| "En İyi".to_string(), |h| format!("{h}p"))
    };
    let audio_meta = sel.audio.as_ref().map(|a| {
        let norm = a
            .language
            .as_deref()
            .map(normalize_lang_code)
            .filter(|s| !s.is_empty());
        AudioTrackMetadata {
            language_iso639_2: a
                .language
                .as_deref()
                .map(to_iso639_2)
                .unwrap_or("und")
                .to_string(),
            label: format_audio_label(norm.as_deref(), a.label.as_deref(), dash_audio_role(a)),
        }
    });
    let video_mp4_compat = sel
        .video
        .as_ref()
        .and_then(|v| v.codecs.as_deref())
        .is_none_or(is_mp4_compatible_video_codec);
    let audio_mp4_compat = sel
        .audio
        .as_ref()
        .and_then(|a| a.codecs.as_deref())
        .is_none_or(is_mp4_compatible_audio_codec);
    let container =
        resolve_video_container(selection.format_profile, video_mp4_compat, audio_mp4_compat);
    let summary = compose_media_summary(
        &quality_label,
        container.extension(),
        "DASH",
        &audio_meta,
        subs.len(),
    );
    let plan = match raw_xml {
        Some(xml) => SelectedStreamPlan::InlineDashManifest {
            base_url: url.clone(),
            raw_xml: xml.to_string(),
            headers: headers.to_vec(),
            format_profile: selection.format_profile,
            video_track_id: sel.video.map(|v| v.id),
            audio_track_id: sel.audio.map(|a| a.id),
        },
        None => SelectedStreamPlan::DashManifest {
            url: url.clone(),
            headers: headers.to_vec(),
            format_profile: selection.format_profile,
            video_track_id: sel.video.map(|v| v.id),
            audio_track_id: sel.audio.map(|a| a.id),
        },
    };
    Ok(ResolvedMedia {
        title: title.to_string(),
        sanitized_title: SanitizedFilename::from_raw(title),
        duration_secs: manifest.duration.map(|d| d.as_secs_f64()),
        thumbnail_url: None,
        summary,
        engine_kind: EngineKind::NativeDash,
        container,
        format_profile: selection.format_profile,
        audio_copy_ok: sel.audio_copy_ok,
        quality_label,
        audio_meta,
        subtitles: subs,
        subtitle_delivery: selection.subtitle_delivery,
        plan,
    })
}
