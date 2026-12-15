use crate::error::CoreError;
use crate::media_types::SelectedStreamPlan;
use crate::types::{EngineKind, FormatProfile, OutputContainer};
use crate::url::SafeHttpUrl;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProtoFamily {
    Hls,
    Dash,
    Direct,
}

pub(crate) struct ParsedCandidate {
    pub url: SafeHttpUrl,
    pub family: ProtoFamily,
    pub has_video: bool,
    pub has_audio: bool,
    pub is_h264: bool,
    pub is_aac: bool,
    pub mp4_compat: bool,
    pub height: u32,
    pub tbr_x100: u64,
    pub expected_bytes: Option<u64>,
    pub headers: Vec<(String, String)>,
}

pub(crate) struct PickedPlan {
    pub engine_kind: EngineKind,
    pub container: OutputContainer,
    pub audio_copy_ok: bool,
    pub summary: String,
    pub plan: SelectedStreamPlan,
}

pub(crate) fn pick_plan_for_profile(
    candidates: &[ParsedCandidate],
    profile: FormatProfile,
) -> Result<PickedPlan, CoreError> {
    match profile {
        FormatProfile::AudioM4a | FormatProfile::AudioMp3 => {
            pick_audio_only_plan(candidates, profile)
        }
        FormatProfile::Mp4Universal => pick_video_plan(candidates, true),
        FormatProfile::MkvOriginal => pick_video_plan(candidates, false),
    }
}

fn pick_video_plan(
    candidates: &[ParsedCandidate],
    prefer_mp4_universal: bool,
) -> Result<PickedPlan, CoreError> {
    if prefer_mp4_universal {
        if let Some((v, a)) = pick_separate_pair(candidates, true) {
            return Ok(build_pair_plan(v, a, OutputContainer::Mp4));
        }
    }

    if let Some((v, a)) = pick_separate_pair(candidates, false) {
        let container = if prefer_mp4_universal && v.mp4_compat && a.is_aac {
            OutputContainer::Mp4
        } else {
            OutputContainer::Mkv
        };
        return Ok(build_pair_plan(v, a, container));
    }

    if let Some(dash) = candidates.iter().find(|c| c.family == ProtoFamily::Dash) {
        let profile = if prefer_mp4_universal {
            FormatProfile::Mp4Universal
        } else {
            FormatProfile::MkvOriginal
        };
        let container = profile.target_container();
        return Ok(PickedPlan {
            engine_kind: EngineKind::NativeDash,
            container,
            audio_copy_ok: false,
            summary: format_summary(dash.height, ProtoFamily::Dash, container, true),
            plan: SelectedStreamPlan::DashManifest {
                url: dash.url.clone(),
                headers: dash.headers.clone(),
                format_profile: profile,
            },
        });
    }

    let muxed = candidates
        .iter()
        .filter(|c| c.has_video && c.has_audio)
        .max_by_key(|c| {
            (
                prefer_mp4_universal && c.mp4_compat,
                c.height,
                c.family == ProtoFamily::Hls,
                c.tbr_x100,
            )
        })
        .or_else(|| {
            candidates
                .iter()
                .filter(|c| c.has_video)
                .max_by_key(|c| (c.height, c.tbr_x100))
        })
        .or_else(|| candidates.iter().max_by_key(|c| (c.height, c.tbr_x100)))
        .ok_or_else(|| CoreError::NoPlayableFormat("uygun akış bulunamadı".to_string()))?;

    let container =
        if prefer_mp4_universal && (muxed.mp4_compat || muxed.family == ProtoFamily::Hls) {
            OutputContainer::Mp4
        } else {
            OutputContainer::Mkv
        };
    let summary = format_summary(muxed.height, muxed.family, container, false);
    match muxed.family {
        ProtoFamily::Hls => Ok(PickedPlan {
            engine_kind: EngineKind::NativeHls,
            container,
            audio_copy_ok: false,
            summary,
            plan: SelectedStreamPlan::HlsSeparate {
                video_url: muxed.url.clone(),
                audio_url: None,
                video_headers: muxed.headers.clone(),
                audio_headers: Vec::new(),
            },
        }),
        ProtoFamily::Direct => Ok(PickedPlan {
            engine_kind: EngineKind::NativeDirect,
            container,
            audio_copy_ok: false,
            summary,
            plan: SelectedStreamPlan::DirectSeparate {
                video_url: muxed.url.clone(),
                audio_url: None,
                video_headers: muxed.headers.clone(),
                audio_headers: Vec::new(),
                expected_video_bytes: muxed.expected_bytes,
                expected_audio_bytes: None,
            },
        }),
        ProtoFamily::Dash => unreachable!(),
    }
}

fn pick_audio_only_plan(
    candidates: &[ParsedCandidate],
    profile: FormatProfile,
) -> Result<PickedPlan, CoreError> {
    let target_container = profile.target_container();
    let prefer_aac = profile == FormatProfile::AudioM4a;

    let best_audio = candidates
        .iter()
        .filter(|c| c.family != ProtoFamily::Dash && c.has_audio && !c.has_video)
        .max_by_key(|c| {
            (
                prefer_aac && c.is_aac,
                c.family == ProtoFamily::Direct,
                c.tbr_x100,
            )
        })
        .or_else(|| {
            candidates
                .iter()
                .filter(|c| c.family != ProtoFamily::Dash && c.has_audio)
                .max_by_key(|c| (prefer_aac && c.is_aac, c.tbr_x100))
        });

    if let Some(a) = best_audio {
        let source_is_aac = a.is_aac;
        let audio_copy_ok = profile == FormatProfile::AudioM4a && source_is_aac && !a.has_video;
        let proto = match a.family {
            ProtoFamily::Hls => "HLS",
            ProtoFamily::Direct => "HTTPS",
            ProtoFamily::Dash => "DASH",
        };
        let summary = format!(
            "Ses · {} · {proto}",
            target_container.extension().to_uppercase()
        );
        return match a.family {
            ProtoFamily::Direct => Ok(PickedPlan {
                engine_kind: EngineKind::NativeDirect,
                container: target_container,
                audio_copy_ok,
                summary,
                plan: SelectedStreamPlan::AudioOnlyDirect {
                    audio_url: a.url.clone(),
                    audio_headers: a.headers.clone(),
                    expected_audio_bytes: a.expected_bytes,
                    source_is_aac,
                },
            }),
            ProtoFamily::Hls => Ok(PickedPlan {
                engine_kind: EngineKind::NativeHls,
                container: target_container,
                audio_copy_ok,
                summary,
                plan: SelectedStreamPlan::AudioOnlyHls {
                    audio_url: a.url.clone(),
                    audio_headers: a.headers.clone(),
                    source_is_aac,
                },
            }),
            ProtoFamily::Dash => unreachable!(),
        };
    }

    if let Some(dash) = candidates.iter().find(|c| c.family == ProtoFamily::Dash) {
        return Ok(PickedPlan {
            engine_kind: EngineKind::NativeDash,
            container: target_container,
            audio_copy_ok: false,
            summary: format!(
                "Ses · {} · DASH",
                target_container.extension().to_uppercase()
            ),
            plan: SelectedStreamPlan::DashManifest {
                url: dash.url.clone(),
                headers: dash.headers.clone(),
                format_profile: profile,
            },
        });
    }

    Err(CoreError::NoPlayableFormat(
        "uygun ses akışı bulunamadı".to_string(),
    ))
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
) -> PickedPlan {
    let summary = format_summary(v.height, v.family, container, true);
    match v.family {
        ProtoFamily::Hls => PickedPlan {
            engine_kind: EngineKind::NativeHls,
            container,
            audio_copy_ok: false,
            summary,
            plan: SelectedStreamPlan::HlsSeparate {
                video_url: v.url.clone(),
                audio_url: Some(a.url.clone()),
                video_headers: v.headers.clone(),
                audio_headers: a.headers.clone(),
            },
        },
        ProtoFamily::Direct => PickedPlan {
            engine_kind: EngineKind::NativeDirect,
            container,
            audio_copy_ok: false,
            summary,
            plan: SelectedStreamPlan::DirectSeparate {
                video_url: v.url.clone(),
                audio_url: Some(a.url.clone()),
                video_headers: v.headers.clone(),
                audio_headers: a.headers.clone(),
                expected_video_bytes: v.expected_bytes,
                expected_audio_bytes: a.expected_bytes,
            },
        },
        ProtoFamily::Dash => unreachable!(),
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
        ProtoFamily::Dash => "DASH",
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
