use std::collections::HashMap;

use crate::error::CoreError;
use crate::media_scoring::{
    pick_plan_for_profile_with_filter, ParsedCandidate, ProtoFamily, SelectionFilter,
};
use crate::media_scoring_pick::short_video_codec;
pub use crate::media_types::{
    scoped_headers_from_origin, scoped_headers_from_pairs, PersistedJobSelection, RawFormat,
    RawMediaInfo, RawSubtitle, ResolvedMedia, SelectedStreamPlan,
};
use crate::path::SanitizedFilename;
use crate::tracks::{
    classify_ytdlp_audio_role, format_audio_label, normalize_lang_code, AudioLanguagePreference,
    AudioTrackRole, SubtitleDeliveryMode,
};
use crate::types::{EngineKind, FormatProfile};
use crate::url::SafeHttpUrl;

pub fn select_media_plan(raw: RawMediaInfo) -> Result<ResolvedMedia, CoreError> {
    select_media_plan_for_profile(raw, FormatProfile::Mp4Universal, None)
}

pub fn select_media_plan_for_profile(
    raw: RawMediaInfo,
    profile: FormatProfile,
    source_url: Option<&SafeHttpUrl>,
) -> Result<ResolvedMedia, CoreError> {
    select_media_plan_with_selection(
        raw,
        profile,
        source_url,
        None,
        None,
        AudioLanguagePreference::Original,
    )
}

pub fn select_media_plan_with_selection(
    raw: RawMediaInfo,
    profile: FormatProfile,
    source_url: Option<&SafeHttpUrl>,
    target_height: Option<u32>,
    target_audio_id: Option<&str>,
    audio_pref: AudioLanguagePreference,
) -> Result<ResolvedMedia, CoreError> {
    if raw.has_drm == Some(true) || raw._has_drm == Some(true) {
        return Err(CoreError::DrmProtected(
            "medya DRM korumalı olduğu için indirilemez".to_string(),
        ));
    }

    let title = raw
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Vela Video")
        .to_string();
    let sanitized_title = SanitizedFilename::from_raw(&title);
    let thumbnail_url = raw
        .thumbnail
        .as_deref()
        .and_then(|u| SafeHttpUrl::parse(u).ok());
    let fallback_url = source_url.cloned().or_else(|| {
        raw.webpage_url
            .as_deref()
            .and_then(|u| SafeHttpUrl::parse(u).ok())
    });

    let (candidates, seen_drm, seen_fallback_proto, first_url_err) = parse_all_candidates(&raw);

    if candidates.is_empty() {
        if seen_drm {
            return Err(CoreError::DrmProtected(
                "tüm akışlar DRM korumalı".to_string(),
            ));
        }
        if let Some(err) = first_url_err {
            return Err(err);
        }
        if seen_fallback_proto {
            if let Some(fb_url) = fallback_url {
                let container = profile.target_container();
                let q_label =
                    target_height.map_or_else(|| "En İyi".to_string(), |h| format!("{h}p"));
                return Ok(ResolvedMedia {
                    title,
                    sanitized_title,
                    duration_secs: raw.duration.filter(|d| d.is_finite() && *d > 0.0),
                    thumbnail_url,
                    summary: format!(
                        "Yedek Motor (yt-dlp) · {q_label} · {}",
                        container.extension().to_uppercase()
                    ),
                    engine_kind: EngineKind::YtdlpFallback,
                    container,
                    format_profile: profile,
                    audio_copy_ok: false,
                    quality_label: q_label,
                    audio_meta: None,
                    subtitles: Vec::new(),
                    subtitle_delivery: SubtitleDeliveryMode::Embed,
                    plan: SelectedStreamPlan::YtdlpFallback {
                        source_url: fb_url,
                        format_profile: profile,
                        quality_max_height: target_height,
                        audio_language: None,
                        audio_prefer_original: audio_pref == AudioLanguagePreference::Original,
                        subtitle_langs: Vec::new(),
                        include_auto_subs: false,
                        subtitle_delivery: SubtitleDeliveryMode::Embed,
                    },
                });
            }
        }
        return Err(CoreError::NoPlayableFormat(
            "uygun video veya ses akışı bulunamadı".to_string(),
        ));
    }

    let picked = pick_plan_for_profile_with_filter(
        &candidates,
        profile,
        SelectionFilter {
            target_height,
            target_audio_id,
            audio_pref,
        },
    )?;
    Ok(ResolvedMedia {
        title,
        sanitized_title,
        duration_secs: raw.duration.filter(|d| d.is_finite() && *d > 0.0),
        thumbnail_url,
        summary: picked.summary,
        engine_kind: picked.engine_kind,
        container: picked.container,
        format_profile: profile,
        audio_copy_ok: picked.audio_copy_ok,
        quality_label: picked.quality_label,
        audio_meta: picked.audio_meta,
        subtitles: Vec::new(),
        subtitle_delivery: SubtitleDeliveryMode::Embed,
        plan: picked.plan,
    })
}

pub(crate) fn parse_all_candidates(
    raw: &RawMediaInfo,
) -> (Vec<ParsedCandidate>, bool, bool, Option<CoreError>) {
    let mut source_formats = if !raw.formats.is_empty() {
        raw.formats.clone()
    } else if !raw.requested_formats.is_empty() {
        raw.requested_formats.clone()
    } else {
        Vec::new()
    };

    if source_formats.is_empty() {
        if let Some(url) = raw.url.clone() {
            source_formats.push(RawFormat {
                format_id: "default".to_string(),
                url: Some(url),
                manifest_url: None,
                protocol: raw.protocol.clone(),
                ext: raw.ext.clone(),
                vcodec: raw.vcodec.clone(),
                acodec: raw.acodec.clone(),
                width: None,
                height: None,
                fps: None,
                tbr: None,
                abr: None,
                filesize: None,
                filesize_approx: None,
                language: raw.language.clone(),
                language_preference: None,
                format_note: None,
                audio_channels: None,
                dynamic_range: None,
                has_drm: None,
                http_headers: HashMap::new(),
            });
        }
    }

    let mut seen_drm = false;
    let mut seen_fallback_proto = false;
    let mut first_url_err: Option<CoreError> = None;
    let mut candidates = Vec::new();
    for fmt in source_formats {
        if fmt.has_drm == Some(true) {
            seen_drm = true;
            continue;
        }
        match parse_candidate(fmt, &raw.http_headers, raw.language.as_deref()) {
            Ok(CandidateParse::Native(c)) => candidates.push(*c),
            Ok(CandidateParse::FallbackProtocol) => seen_fallback_proto = true,
            Ok(CandidateParse::Skip) => {}
            Err(err) => {
                if first_url_err.is_none() {
                    first_url_err = Some(err);
                }
            }
        }
    }
    (candidates, seen_drm, seen_fallback_proto, first_url_err)
}

enum CandidateParse {
    Native(Box<ParsedCandidate>),
    FallbackProtocol,
    Skip,
}

fn parse_candidate(
    fmt: RawFormat,
    parent_headers: &HashMap<String, String>,
    video_lang: Option<&str>,
) -> Result<CandidateParse, CoreError> {
    let ext = fmt.ext.as_deref().unwrap_or("");
    if ext.eq_ignore_ascii_case("mhtml") {
        return Ok(CandidateParse::Skip);
    }

    let target_url = match classify_protocol(
        fmt.protocol.as_deref(),
        fmt.url.as_deref(),
        fmt.manifest_url.as_deref(),
    ) {
        ProtoClassification::Native(ProtoFamily::Dash) => {
            let Some(m_url) = fmt.manifest_url.as_deref() else {
                return Ok(CandidateParse::FallbackProtocol);
            };
            (ProtoFamily::Dash, m_url)
        }
        ProtoClassification::Native(family) => {
            let Some(raw_url) = fmt.url.as_deref() else {
                return Ok(CandidateParse::Skip);
            };
            (family, raw_url)
        }
        ProtoClassification::Fallback => return Ok(CandidateParse::FallbackProtocol),
        ProtoClassification::Skip => return Ok(CandidateParse::Skip),
    };

    let (family, raw_url) = target_url;
    let has_video = !is_none_codec(fmt.vcodec.as_deref()) || fmt.height.is_some();
    let has_audio = !is_none_codec(fmt.acodec.as_deref());
    if !has_video && !has_audio && family == ProtoFamily::Direct {
        return Ok(CandidateParse::Skip);
    }

    let url = SafeHttpUrl::parse(raw_url)?;
    let vcodec = fmt.vcodec.as_deref().unwrap_or("");
    let acodec = fmt.acodec.as_deref().unwrap_or("");
    let is_h264 = is_h264_codec(vcodec);
    let is_aac = is_aac_codec(acodec);
    let mp4_compat = (is_h264 || ext.eq_ignore_ascii_case("mp4"))
        && (!has_audio || is_aac || is_none_codec(Some(acodec)));

    let mut merged = parent_headers.clone();
    merged.extend(fmt.http_headers);
    let mut headers: Vec<(String, String)> = merged.into_iter().collect();
    headers.sort_by(|a, b| a.0.cmp(&b.0));

    let lang = fmt
        .language
        .as_deref()
        .map(normalize_lang_code)
        .filter(|s| !s.is_empty());
    let audio_role = if has_audio {
        classify_ytdlp_audio_role(
            lang.as_deref(),
            video_lang,
            fmt.language_preference,
            fmt.format_note.as_deref(),
            &fmt.format_id,
        )
    } else {
        AudioTrackRole::Default
    };
    let audio_track_id = format!(
        "{}:{}",
        lang.as_deref().unwrap_or("und"),
        audio_role.as_str()
    );
    let audio_label = format_audio_label(lang.as_deref(), fmt.format_note.as_deref(), audio_role);
    let is_drc = fmt.format_id.to_ascii_lowercase().contains("-drc")
        || fmt
            .format_note
            .as_deref()
            .is_some_and(|n| n.to_ascii_lowercase().contains("drc"));
    let fps = fmt
        .fps
        .filter(|f| f.is_finite() && *f > 0.0)
        .map(|f| f.round() as u32);
    let bitrate = fmt.tbr.or(fmt.abr).filter(|t| *t > 0.0);

    Ok(CandidateParse::Native(Box::new(ParsedCandidate {
        url,
        family,
        has_video,
        has_audio,
        is_h264,
        is_aac,
        mp4_compat,
        height: fmt.height.unwrap_or(0),
        fps,
        vcodec_label: short_video_codec(vcodec),
        tbr_x100: bitrate.map_or(0, |t| (t * 100.0) as u64),
        expected_bytes: fmt.filesize.or(fmt.filesize_approx),
        headers,
        language: lang,
        audio_role,
        audio_track_id,
        audio_label,
        is_drc,
        channels: fmt.audio_channels,
    })))
}

enum ProtoClassification {
    Native(ProtoFamily),
    Fallback,
    Skip,
}

fn classify_protocol(
    protocol: Option<&str>,
    url: Option<&str>,
    manifest_url: Option<&str>,
) -> ProtoClassification {
    if let Some(p) = protocol {
        let lower = p.to_ascii_lowercase();
        if lower == "m3u8" || lower == "m3u8_native" {
            return ProtoClassification::Native(ProtoFamily::Hls);
        }
        if lower == "https" || lower == "http" {
            return ProtoClassification::Native(ProtoFamily::Direct);
        }
        if lower == "http_dash_segments" {
            if manifest_url.is_some_and(|m| m.to_ascii_lowercase().contains(".mpd")) {
                return ProtoClassification::Native(ProtoFamily::Dash);
            }
            return ProtoClassification::Fallback;
        }
        if lower.is_empty() {
            return ProtoClassification::Skip;
        }
        return ProtoClassification::Fallback;
    }

    let Some(u) = url.map(str::to_ascii_lowercase) else {
        return ProtoClassification::Skip;
    };
    if u.contains(".m3u8") {
        ProtoClassification::Native(ProtoFamily::Hls)
    } else if u.contains(".mpd") {
        ProtoClassification::Native(ProtoFamily::Dash)
    } else if u.starts_with("http://") || u.starts_with("https://") {
        ProtoClassification::Native(ProtoFamily::Direct)
    } else {
        ProtoClassification::Fallback
    }
}

fn is_none_codec(codec: Option<&str>) -> bool {
    codec.is_none_or(|c| c.trim().is_empty() || c.eq_ignore_ascii_case("none"))
}

fn is_h264_codec(codec: &str) -> bool {
    let lower = codec.to_ascii_lowercase();
    lower.starts_with("avc1") || lower.contains("h264")
}

fn is_aac_codec(codec: &str) -> bool {
    let lower = codec.to_ascii_lowercase();
    lower.starts_with("mp4a") || lower.contains("aac")
}
