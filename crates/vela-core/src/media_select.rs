use std::collections::HashMap;

use crate::error::CoreError;
pub use crate::media_types::{
    scoped_headers_from_pairs, RawFormat, RawMediaInfo, ResolvedMedia, SelectedStreamPlan,
};
use crate::path::SanitizedFilename;
use crate::types::{EngineKind, OutputContainer};
use crate::url::SafeHttpUrl;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProtoFamily {
    Hls,
    Direct,
}

struct ParsedCandidate {
    url: SafeHttpUrl,
    family: ProtoFamily,
    has_video: bool,
    has_audio: bool,
    is_h264: bool,
    is_aac: bool,
    mp4_compat: bool,
    height: u32,
    tbr_x100: u64,
    expected_bytes: Option<u64>,
    headers: Vec<(String, String)>,
}

pub fn select_media_plan(raw: RawMediaInfo) -> Result<ResolvedMedia, CoreError> {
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

    let mut source_formats = if !raw.formats.is_empty() {
        raw.formats
    } else if !raw.requested_formats.is_empty() {
        raw.requested_formats
    } else {
        Vec::new()
    };

    if source_formats.is_empty() {
        if let Some(url) = raw.url {
            source_formats.push(RawFormat {
                format_id: "default".to_string(),
                url: Some(url),
                protocol: raw.protocol,
                ext: raw.ext,
                vcodec: raw.vcodec,
                acodec: raw.acodec,
                width: None,
                height: None,
                tbr: None,
                filesize: None,
                filesize_approx: None,
                has_drm: None,
                http_headers: HashMap::new(),
            });
        }
    }

    let mut seen_drm = false;
    let mut first_url_err: Option<CoreError> = None;
    let mut candidates = Vec::new();
    for fmt in source_formats {
        if fmt.has_drm == Some(true) {
            seen_drm = true;
            continue;
        }
        match parse_candidate(fmt, &raw.http_headers) {
            Ok(Some(c)) => candidates.push(c),
            Ok(None) => {}
            Err(err) => {
                if first_url_err.is_none() {
                    first_url_err = Some(err);
                }
            }
        }
    }

    if candidates.is_empty() {
        if seen_drm {
            return Err(CoreError::DrmProtected(
                "tüm akışlar DRM korumalı".to_string(),
            ));
        }
        if let Some(err) = first_url_err {
            return Err(err);
        }
        return Err(CoreError::NoPlayableFormat(
            "uygun video veya ses akışı bulunamadı".to_string(),
        ));
    }

    let (engine_kind, container, summary, plan) = pick_best_plan(&candidates)?;
    Ok(ResolvedMedia {
        title,
        sanitized_title,
        duration_secs: raw.duration.filter(|d| d.is_finite() && *d > 0.0),
        thumbnail_url,
        summary,
        engine_kind,
        container,
        plan,
    })
}

fn parse_candidate(
    fmt: RawFormat,
    parent_headers: &HashMap<String, String>,
) -> Result<Option<ParsedCandidate>, CoreError> {
    let ext = fmt.ext.as_deref().unwrap_or("");
    if ext.eq_ignore_ascii_case("mhtml") {
        return Ok(None);
    }

    let Some(family) = classify_protocol(fmt.protocol.as_deref(), fmt.url.as_deref()) else {
        return Ok(None);
    };
    let Some(raw_url) = fmt.url.as_deref() else {
        return Ok(None);
    };

    let has_video = !is_none_codec(fmt.vcodec.as_deref()) || fmt.height.is_some();
    let has_audio = !is_none_codec(fmt.acodec.as_deref());
    if !has_video && !has_audio && family == ProtoFamily::Direct {
        return Ok(None);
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

    Ok(Some(ParsedCandidate {
        url,
        family,
        has_video,
        has_audio,
        is_h264,
        is_aac,
        mp4_compat,
        height: fmt.height.unwrap_or(0),
        tbr_x100: fmt
            .tbr
            .filter(|t| *t > 0.0)
            .map_or(0, |t| (t * 100.0) as u64),
        expected_bytes: fmt.filesize.or(fmt.filesize_approx),
        headers,
    }))
}

fn pick_best_plan(
    candidates: &[ParsedCandidate],
) -> Result<(EngineKind, OutputContainer, String, SelectedStreamPlan), CoreError> {
    if let Some((v, a)) = pick_separate_pair(candidates, true) {
        return Ok(build_pair_plan(v, a, OutputContainer::Mp4));
    }
    if let Some((v, a)) = pick_separate_pair(candidates, false) {
        let container = if v.mp4_compat && a.is_aac {
            OutputContainer::Mp4
        } else {
            OutputContainer::Mkv
        };
        return Ok(build_pair_plan(v, a, container));
    }

    let muxed = candidates
        .iter()
        .filter(|c| c.has_video && c.has_audio)
        .max_by_key(|c| {
            (
                c.mp4_compat,
                c.height,
                c.family == ProtoFamily::Hls,
                c.tbr_x100,
            )
        })
        .or_else(|| candidates.iter().max_by_key(|c| (c.height, c.tbr_x100)))
        .ok_or_else(|| CoreError::NoPlayableFormat("uygun akış bulunamadı".to_string()))?;

    let container = if muxed.mp4_compat || muxed.family == ProtoFamily::Hls {
        OutputContainer::Mp4
    } else {
        OutputContainer::Mkv
    };
    let summary = format_summary(muxed.height, muxed.family, container, false);
    match muxed.family {
        ProtoFamily::Hls => Ok((
            EngineKind::NativeHls,
            container,
            summary,
            SelectedStreamPlan::HlsSeparate {
                video_url: muxed.url.clone(),
                audio_url: None,
                video_headers: muxed.headers.clone(),
                audio_headers: Vec::new(),
            },
        )),
        ProtoFamily::Direct => Ok((
            EngineKind::NativeDirect,
            container,
            summary,
            SelectedStreamPlan::DirectSeparate {
                video_url: muxed.url.clone(),
                audio_url: None,
                video_headers: muxed.headers.clone(),
                audio_headers: Vec::new(),
                expected_video_bytes: muxed.expected_bytes,
                expected_audio_bytes: None,
            },
        )),
    }
}

fn pick_separate_pair(
    candidates: &[ParsedCandidate],
    h264_aac_only: bool,
) -> Option<(&ParsedCandidate, &ParsedCandidate)> {
    struct BestPair {
        score: (u32, bool, u64, u64),
        video_idx: usize,
        audio_idx: usize,
    }

    let mut best: Option<BestPair> = None;
    for family in [ProtoFamily::Hls, ProtoFamily::Direct] {
        let video = candidates
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                c.family == family && c.has_video && !c.has_audio && (!h264_aac_only || c.is_h264)
            })
            .max_by_key(|(_, c)| (c.height, c.tbr_x100));
        let audio = candidates
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                c.family == family && c.has_audio && !c.has_video && (!h264_aac_only || c.is_aac)
            })
            .max_by_key(|(_, c)| c.tbr_x100);
        if let (Some((vi, v)), Some((ai, a))) = (video, audio) {
            let score = (v.height, family == ProtoFamily::Hls, v.tbr_x100, a.tbr_x100);
            if best.as_ref().is_none_or(|b| score > b.score) {
                best = Some(BestPair {
                    score,
                    video_idx: vi,
                    audio_idx: ai,
                });
            }
        }
    }
    best.map(|b| (&candidates[b.video_idx], &candidates[b.audio_idx]))
}

fn build_pair_plan(
    v: &ParsedCandidate,
    a: &ParsedCandidate,
    container: OutputContainer,
) -> (EngineKind, OutputContainer, String, SelectedStreamPlan) {
    let summary = format_summary(v.height, v.family, container, true);
    match v.family {
        ProtoFamily::Hls => (
            EngineKind::NativeHls,
            container,
            summary,
            SelectedStreamPlan::HlsSeparate {
                video_url: v.url.clone(),
                audio_url: Some(a.url.clone()),
                video_headers: v.headers.clone(),
                audio_headers: a.headers.clone(),
            },
        ),
        ProtoFamily::Direct => (
            EngineKind::NativeDirect,
            container,
            summary,
            SelectedStreamPlan::DirectSeparate {
                video_url: v.url.clone(),
                audio_url: Some(a.url.clone()),
                video_headers: v.headers.clone(),
                audio_headers: a.headers.clone(),
                expected_video_bytes: v.expected_bytes,
                expected_audio_bytes: a.expected_bytes,
            },
        ),
    }
}

fn format_summary(
    height: u32,
    family: ProtoFamily,
    container: OutputContainer,
    separate_audio: bool,
) -> String {
    let res = if height > 0 {
        format!("{height}p")
    } else {
        "En İyi".to_string()
    };
    let proto = match family {
        ProtoFamily::Hls => "HLS",
        ProtoFamily::Direct => "HTTPS",
    };
    let audio_tag = if separate_audio {
        "Video + Ses"
    } else {
        "Birleşik"
    };
    format!(
        "{res} · {} · {proto} ({audio_tag})",
        container.extension().to_uppercase()
    )
}

fn classify_protocol(protocol: Option<&str>, url: Option<&str>) -> Option<ProtoFamily> {
    if let Some(p) = protocol {
        let lower = p.to_ascii_lowercase();
        if lower == "m3u8" || lower == "m3u8_native" {
            return Some(ProtoFamily::Hls);
        }
        if lower == "https" || lower == "http" {
            return Some(ProtoFamily::Direct);
        }
        return None;
    }
    let u = url?.to_ascii_lowercase();
    if u.contains(".m3u8") {
        Some(ProtoFamily::Hls)
    } else if u.starts_with("http://") || u.starts_with("https://") {
        Some(ProtoFamily::Direct)
    } else {
        None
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
