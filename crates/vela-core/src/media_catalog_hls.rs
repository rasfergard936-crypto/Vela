use std::collections::BTreeMap;

use crate::error::CoreError;
use crate::manifest::{AudioRendition, MasterPlaylist};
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

pub(crate) fn hls_available_tracks(
    master: &MasterPlaylist,
    profile: FormatProfile,
) -> AvailableTracks {
    let mut by_height: BTreeMap<u32, (bool, u64, VideoQualityOption)> = BTreeMap::new();
    for v in &master.variants {
        let Some((_, h)) = v.resolution.filter(|(_, h)| *h > 0) else {
            continue;
        };
        let video_compat = v
            .codecs
            .as_deref()
            .is_none_or(is_mp4_compatible_video_codec);
        let requires_mkv = profile == FormatProfile::Mp4Universal && !video_compat;
        let prefer_compat = profile == FormatProfile::Mp4Universal && video_compat;
        let replace = by_height.get(&h).is_none_or(|(prev_compat, prev_bw, _)| {
            (prefer_compat && !*prev_compat)
                || (prefer_compat == *prev_compat && v.bandwidth > *prev_bw)
        });
        if !replace {
            continue;
        }
        let codec = v.codecs.as_deref().and_then(|c| {
            let l = c.to_ascii_lowercase();
            if l.contains("avc1") {
                Some("H.264".to_string())
            } else if l.contains("hvc1") || l.contains("hev1") {
                Some("HEVC".to_string())
            } else {
                None
            }
        });
        by_height.insert(
            h,
            (
                prefer_compat,
                v.bandwidth,
                VideoQualityOption {
                    id: format!("h:{h}"),
                    label: format_height_label(h),
                    detail: format_quality_detail(codec.as_deref(), None, requires_mkv),
                    height: h,
                    fps: None,
                    codec,
                    estimated_bytes: None,
                    requires_mkv,
                },
            ),
        );
    }
    let mut qualities: Vec<VideoQualityOption> =
        by_height.into_values().map(|(_, _, opt)| opt).collect();
    qualities.sort_by_key(|q| std::cmp::Reverse(q.height));

    let audio_tracks = master
        .audio_renditions
        .iter()
        .enumerate()
        .map(|(idx, a)| {
            let role = hls_audio_role(a);
            let norm = a
                .language
                .as_deref()
                .map(normalize_lang_code)
                .filter(|s| !s.is_empty());
            AudioTrackOption {
                id: format!("hls_a:{idx}"),
                label: format_audio_label(norm.as_deref(), Some(&a.name), role),
                language: norm,
                role,
                is_original: role == AudioTrackRole::Original || a.is_explicit_default,
                is_default: a.is_default,
                channels: a
                    .channels
                    .as_deref()
                    .and_then(|c| c.split('/').next()?.parse::<u32>().ok()),
            }
        })
        .collect();

    let subtitles = master
        .subtitle_renditions
        .iter()
        .enumerate()
        .map(|(idx, s)| {
            let raw_lang = s.language.as_deref().unwrap_or("und");
            let norm = normalize_lang_code(raw_lang);
            let label = turkish_language_name(raw_lang, Some(&s.name));
            SubtitleTrackOption {
                id: format!("hls_s:{idx}"),
                label: if s.is_forced {
                    format!("{label} (Zorunlu)")
                } else {
                    label
                },
                language: if norm.is_empty() {
                    raw_lang.to_string()
                } else {
                    norm
                },
                iso639_2: to_iso639_2(raw_lang).to_string(),
                is_auto: false,
                is_forced: s.is_forced,
                format: "vtt".to_string(),
            }
        })
        .collect();

    AvailableTracks {
        qualities,
        audio_tracks,
        subtitles,
    }
}

fn hls_audio_role(a: &AudioRendition) -> AudioTrackRole {
    let chars = a
        .characteristics
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    let name = a.name.to_ascii_lowercase();
    if chars.contains("describes-video") || name.contains("descriptive") {
        AudioTrackRole::Descriptive
    } else if a.is_explicit_default || name.contains("original") || name.contains("orijinal") {
        AudioTrackRole::Original
    } else if name.contains("dub") {
        AudioTrackRole::Dub
    } else {
        AudioTrackRole::Default
    }
}

pub(crate) fn build_hls_media(
    _url: &SafeHttpUrl,
    master: &MasterPlaylist,
    headers: &[(String, String)],
    title: &str,
    selection: &MediaSelection,
    _prefs: &MediaPreferences,
) -> Result<ResolvedMedia, CoreError> {
    let target_h = selection
        .quality_id
        .as_deref()
        .and_then(|id| id.strip_prefix("h:"))
        .and_then(|h| h.parse::<u32>().ok());
    let prefer_mkv = selection.format_profile == FormatProfile::MkvOriginal;
    let best_variant = master
        .variants
        .iter()
        .max_by_key(|v| {
            let h = v.resolution.map_or(0, |(_, height)| height);
            let is_h264 = v
                .codecs
                .as_deref()
                .is_some_and(|c| c.to_ascii_lowercase().contains("avc1"));
            (
                target_h.is_some_and(|t| h == t),
                !prefer_mkv && is_h264,
                h,
                v.bandwidth,
            )
        })
        .ok_or_else(|| CoreError::NoPlayableFormat("HLS master varyantı yok".to_string()))?;

    let picked_audio = selection
        .audio_track_id
        .as_deref()
        .and_then(|id| id.strip_prefix("hls_a:"))
        .and_then(|i| i.parse::<usize>().ok())
        .and_then(|i| master.audio_renditions.get(i))
        .or(best_variant.paired_audio.as_ref());

    let subs: Vec<SubtitleSourcePlan> = selection
        .subtitle_ids
        .iter()
        .filter_map(|sid| sid.strip_prefix("hls_s:")?.parse::<usize>().ok())
        .filter_map(|i| master.subtitle_renditions.get(i))
        .map(|s| {
            let raw_lang = s.language.as_deref().unwrap_or("und");
            let norm = normalize_lang_code(raw_lang);
            SubtitleSourcePlan::HlsPlaylist {
                playlist_url: s.url.clone(),
                headers: headers.to_vec(),
                language: if norm.is_empty() {
                    raw_lang.to_string()
                } else {
                    norm
                },
                iso639_2: to_iso639_2(raw_lang).to_string(),
                label: turkish_language_name(raw_lang, Some(&s.name)),
            }
        })
        .collect();

    let h = best_variant.resolution.map_or(0, |(_, height)| height);
    let video_mp4_compat = best_variant
        .codecs
        .as_deref()
        .is_none_or(is_mp4_compatible_video_codec);
    let audio_mp4_compat = best_variant
        .codecs
        .as_deref()
        .is_none_or(is_mp4_compatible_audio_codec);
    let container =
        resolve_video_container(selection.format_profile, video_mp4_compat, audio_mp4_compat);
    let audio_meta = picked_audio.map(|a| {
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
            label: format_audio_label(norm.as_deref(), Some(&a.name), hls_audio_role(a)),
        }
    });

    let (plan, audio_copy_ok, quality_label) = if selection.format_profile.is_audio_only() {
        let a_url = picked_audio.map_or_else(|| best_variant.url.clone(), |a| a.url.clone());
        (
            SelectedStreamPlan::AudioOnlyHls {
                audio_url: a_url,
                audio_headers: headers.to_vec(),
                source_is_aac: true,
            },
            selection.format_profile == FormatProfile::AudioM4a,
            "Ses".to_string(),
        )
    } else {
        (
            SelectedStreamPlan::HlsSeparate {
                video_url: best_variant.url.clone(),
                audio_url: picked_audio.map(|a| a.url.clone()),
                video_headers: headers.to_vec(),
                audio_headers: headers.to_vec(),
            },
            false,
            if h > 0 {
                format!("{h}p")
            } else {
                "En İyi".to_string()
            },
        )
    };

    let summary = compose_media_summary(
        &quality_label,
        container.extension(),
        "HLS",
        &audio_meta,
        subs.len(),
    );
    Ok(ResolvedMedia {
        title: title.to_string(),
        sanitized_title: SanitizedFilename::from_raw(title),
        duration_secs: None,
        thumbnail_url: None,
        summary,
        engine_kind: EngineKind::NativeHls,
        container,
        format_profile: selection.format_profile,
        audio_copy_ok,
        quality_label,
        audio_meta,
        subtitles: subs,
        subtitle_delivery: selection.subtitle_delivery,
        plan,
    })
}
