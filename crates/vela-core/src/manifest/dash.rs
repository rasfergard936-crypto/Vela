use std::time::Duration;

use dash_mpd_core::{AdaptationSet, BaseURL, ContentProtection, Period, Representation};

use super::dash_segments::{
    build_from_base, build_from_list, build_from_template, build_single_base_playlist,
    merge_segment_base, merge_segment_list, merge_segment_template,
};
use super::types::MediaPlaylist;
use super::{reject_xxe_directives, resolve_manifest_uri};
use crate::error::CoreError;
use crate::tracks::{normalize_lang_code, AudioLanguagePreference};
use crate::types::FormatProfile;
use crate::url::SafeHttpUrl;
use crate::StreamKind;

#[derive(Debug, Clone, PartialEq)]
pub struct DashTrack {
    pub id: String,
    pub kind: StreamKind,
    pub bandwidth: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub codecs: Option<String>,
    pub mime_type: Option<String>,
    pub language: Option<String>,
    pub roles: Vec<String>,
    pub label: Option<String>,
    pub playlist: MediaPlaylist,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DashManifest {
    pub duration: Option<Duration>,
    pub tracks: Vec<DashTrack>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DashSelection {
    pub video: Option<DashTrack>,
    pub audio: Option<DashTrack>,
    pub audio_copy_ok: bool,
}

pub fn parse_dash_manifest(base_url: &SafeHttpUrl, raw: &[u8]) -> Result<DashManifest, CoreError> {
    let text = std::str::from_utf8(raw)
        .map_err(|_| CoreError::ManifestParseError("DASH MPD is not valid UTF-8".to_string()))?;
    reject_xxe_directives(text)?;

    let mpd = dash_mpd_core::parse(text)
        .map_err(|e| CoreError::ManifestParseError(format!("invalid DASH MPD: {e}")))?;

    reject_drm_list(&mpd.ContentProtection)?;
    for period in &mpd.periods {
        reject_drm_list(&period.ContentProtection)?;
        for adapt in &period.adaptations {
            reject_drm_list(&adapt.ContentProtection)?;
            for rep in &adapt.representations {
                reject_drm_list(&rep.ContentProtection)?;
            }
        }
    }

    if mpd
        .mpdtype
        .as_deref()
        .is_some_and(|t| !t.trim().eq_ignore_ascii_case("static"))
    {
        return Err(CoreError::UnfinishedStream);
    }
    let period = match mpd.periods.as_slice() {
        [period] => period,
        [] => {
            return Err(CoreError::ManifestParseError(
                "DASH MPD contains no Period".into(),
            ))
        }
        _ => return Err(CoreError::MultipleDashPeriods),
    };
    let mpd_base = apply_base_urls(base_url, &mpd.base_url)?;
    let period_base = apply_base_urls(&mpd_base, &period.BaseURL)?;
    let period_duration = period.duration.or(mpd.mediaPresentationDuration);

    let mut tracks = Vec::new();
    for adapt in &period.adaptations {
        let adapt_base = apply_base_urls(&period_base, &adapt.BaseURL)?;
        for rep in &adapt.representations {
            if let Some(track) = build_track(&adapt_base, period, adapt, rep, period_duration)? {
                tracks.push(track);
            }
        }
    }

    if tracks.is_empty() {
        return Err(CoreError::NoPlayableFormat(
            "DASH manifest içinde indirilebilir akış bulunamadı".to_string(),
        ));
    }

    Ok(DashManifest {
        duration: mpd.mediaPresentationDuration.or(period_duration),
        tracks,
    })
}

impl DashManifest {
    pub fn select_tracks(&self, profile: FormatProfile) -> Result<DashSelection, CoreError> {
        self.select_tracks_for(profile, None, None, AudioLanguagePreference::Original)
    }

    pub fn select_tracks_for(
        &self,
        profile: FormatProfile,
        video_track_id: Option<&str>,
        audio_track_id: Option<&str>,
        audio_pref: AudioLanguagePreference,
    ) -> Result<DashSelection, CoreError> {
        let audio_tracks: Vec<&DashTrack> = self
            .tracks
            .iter()
            .filter(|t| t.kind == StreamKind::Audio)
            .collect();
        let video_tracks: Vec<&DashTrack> = self
            .tracks
            .iter()
            .filter(|t| t.kind == StreamKind::Video)
            .collect();

        let pick_audio = |prefer_aac: bool| {
            if let Some(target_id) = audio_track_id {
                if let Some(found) = audio_tracks.iter().copied().find(|a| a.id == target_id) {
                    return Some(found);
                }
            }
            let pref_lang = audio_pref.preferred_lang_code();
            audio_tracks.iter().copied().max_by_key(|a| {
                let lang_match = pref_lang.is_some_and(|code| {
                    a.language
                        .as_deref()
                        .is_some_and(|l| normalize_lang_code(l) == code)
                });
                let role_score = dash_audio_role_score(&a.roles);
                (
                    lang_match,
                    role_score,
                    prefer_aac && is_aac_track(a),
                    a.bandwidth,
                )
            })
        };

        if profile.is_audio_only() {
            let prefer_aac = profile == FormatProfile::AudioM4a;
            let best_audio = pick_audio(prefer_aac).ok_or_else(|| {
                CoreError::NoPlayableFormat("DASH manifest içinde ses akışı yok".to_string())
            })?;
            let audio_copy_ok = profile == FormatProfile::AudioM4a && is_aac_track(best_audio);
            return Ok(DashSelection {
                video: None,
                audio: Some(best_audio.clone()),
                audio_copy_ok,
            });
        }

        let prefer_h264 = profile == FormatProfile::Mp4Universal;
        let video = video_track_id
            .and_then(|tid| video_tracks.iter().copied().find(|v| v.id == tid))
            .or_else(|| {
                video_tracks.iter().copied().max_by_key(|v| {
                    (
                        prefer_h264 && is_h264_track(v),
                        v.height.unwrap_or(0),
                        v.bandwidth,
                    )
                })
            })
            .cloned();
        let audio = pick_audio(prefer_h264).cloned();

        if video.is_none() && audio.is_none() {
            return Err(CoreError::NoPlayableFormat(
                "DASH manifest içinde uygun video/ses akışı yok".to_string(),
            ));
        }

        Ok(DashSelection {
            video,
            audio,
            audio_copy_ok: false,
        })
    }
}

fn dash_audio_role_score(roles: &[String]) -> i32 {
    if roles.is_empty() {
        return 2;
    }
    if roles.iter().any(|r| r.eq_ignore_ascii_case("main")) {
        3
    } else if roles.iter().any(|r| {
        let l = r.to_ascii_lowercase();
        l == "dub" || l == "alternate"
    }) {
        1
    } else if roles.iter().any(|r| {
        let l = r.to_ascii_lowercase();
        l == "commentary" || l == "description" || l == "supplementary"
    }) {
        0
    } else {
        2
    }
}

fn build_track(
    adapt_base: &SafeHttpUrl,
    period: &Period,
    adapt: &AdaptationSet,
    rep: &Representation,
    period_duration: Option<Duration>,
) -> Result<Option<DashTrack>, CoreError> {
    let mime = rep.mimeType.as_deref().or(adapt.mimeType.as_deref());
    let content_type = rep.contentType.as_deref().or(adapt.contentType.as_deref());
    let codecs = rep
        .codecs
        .as_deref()
        .or(adapt.codecs.as_deref())
        .map(str::to_string);
    let Some(kind) = classify_track_kind(content_type, mime, codecs.as_deref()) else {
        return Ok(None);
    };

    let rep_base = apply_base_urls(adapt_base, &rep.BaseURL)?;
    let rep_id = rep.id.as_deref().unwrap_or("0");
    let bandwidth = rep.bandwidth.unwrap_or(0);

    let playlist = if let Some(tmpl) = merge_segment_template(
        period.SegmentTemplate.as_ref(),
        adapt.SegmentTemplate.as_ref(),
        rep.SegmentTemplate.as_ref(),
    ) {
        build_from_template(&rep_base, &tmpl, rep_id, bandwidth, period_duration)?
    } else if let Some(list) = merge_segment_list(
        period.SegmentList.as_ref(),
        adapt.SegmentList.as_ref(),
        rep.SegmentList.as_ref(),
    ) {
        build_from_list(&rep_base, &list)?
    } else if let Some(seg_base) = merge_segment_base(
        period.SegmentBase.as_ref(),
        adapt.SegmentBase.as_ref(),
        rep.SegmentBase.as_ref(),
    ) {
        build_from_base(&rep_base, &seg_base, period_duration)?
    } else if !rep.BaseURL.is_empty() {
        build_single_base_playlist(rep_base, period_duration)
    } else {
        return Ok(None);
    };

    let roles: Vec<String> = adapt
        .Role
        .iter()
        .filter_map(|r| r.value.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let label = adapt
        .Label
        .iter()
        .map(|l| l.content.trim())
        .find(|s| !s.is_empty())
        .map(str::to_string);

    Ok(Some(DashTrack {
        id: rep_id.to_string(),
        kind,
        bandwidth,
        width: rep
            .width
            .or(adapt.width)
            .map(|w| w.min(u32::MAX as u64) as u32),
        height: rep
            .height
            .or(adapt.height)
            .map(|h| h.min(u32::MAX as u64) as u32),
        codecs,
        mime_type: mime.map(str::to_string),
        language: rep.lang.clone().or_else(|| adapt.lang.clone()),
        roles,
        label,
        playlist,
    }))
}

fn apply_base_urls(base_url: &SafeHttpUrl, bases: &[BaseURL]) -> Result<SafeHttpUrl, CoreError> {
    let Some(first) = bases.first() else {
        return Ok(base_url.clone());
    };
    let trimmed = first.base.trim();
    if trimmed.is_empty() {
        return Ok(base_url.clone());
    }
    resolve_manifest_uri(base_url, trimmed)
}

fn reject_drm_list(protections: &[ContentProtection]) -> Result<(), CoreError> {
    if let Some(cp) = protections.first() {
        return Err(CoreError::DrmProtected(format!(
            "DASH ContentProtection ({})",
            cp.schemeIdUri
        )));
    }
    Ok(())
}

fn classify_track_kind(
    content_type: Option<&str>,
    mime: Option<&str>,
    codecs: Option<&str>,
) -> Option<StreamKind> {
    if let Some(ct) = content_type {
        if ct.eq_ignore_ascii_case("video") {
            return Some(StreamKind::Video);
        }
        if ct.eq_ignore_ascii_case("audio") {
            return Some(StreamKind::Audio);
        }
        if ct.eq_ignore_ascii_case("text") {
            return Some(StreamKind::Subtitle);
        }
    }
    if let Some(m) = mime {
        let lower = m.to_ascii_lowercase();
        if lower.starts_with("video/") {
            return Some(StreamKind::Video);
        }
        if lower.starts_with("audio/") {
            return Some(StreamKind::Audio);
        }
        if lower.starts_with("text/") || lower.contains("ttml") || lower.contains("vtt") {
            return Some(StreamKind::Subtitle);
        }
    }
    if let Some(c) = codecs {
        let lower = c.to_ascii_lowercase();
        if lower.starts_with("mp4a") || lower.contains("opus") || lower.contains("vorbis") {
            return Some(StreamKind::Audio);
        }
        if lower.contains("wvtt") || lower.contains("stpp") {
            return Some(StreamKind::Subtitle);
        }
        if lower.starts_with("avc")
            || lower.starts_with("hev")
            || lower.starts_with("vp")
            || lower.starts_with("av01")
        {
            return Some(StreamKind::Video);
        }
    }
    None
}

fn is_h264_track(track: &DashTrack) -> bool {
    track.codecs.as_deref().is_some_and(|c| {
        let l = c.to_ascii_lowercase();
        l.starts_with("avc1") || l.contains("h264")
    })
}

fn is_aac_track(track: &DashTrack) -> bool {
    track.codecs.as_deref().is_some_and(|c| {
        let l = c.to_ascii_lowercase();
        l.starts_with("mp4a") || l.contains("aac")
    })
}
