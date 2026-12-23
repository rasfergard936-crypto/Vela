use crate::error::CoreError;
use crate::media_scoring_pick::{pick_best_audio, pick_best_video, pick_separate_pair};
use crate::media_types::SelectedStreamPlan;
use crate::tracks::{to_iso639_2, AudioLanguagePreference, AudioTrackMetadata, AudioTrackRole};
use crate::types::{EngineKind, FormatProfile, OutputContainer};
use crate::url::SafeHttpUrl;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProtoFamily {
    Hls,
    Dash,
    Direct,
}

#[derive(Debug, Clone)]
pub(crate) struct ParsedCandidate {
    pub url: SafeHttpUrl,
    pub family: ProtoFamily,
    pub has_video: bool,
    pub has_audio: bool,
    pub is_h264: bool,
    pub is_aac: bool,
    pub mp4_compat: bool,
    pub height: u32,
    pub fps: Option<u32>,
    pub vcodec_label: Option<String>,
    pub tbr_x100: u64,
    pub expected_bytes: Option<u64>,
    pub headers: Vec<(String, String)>,
    pub language: Option<String>,
    pub audio_role: AudioTrackRole,
    pub audio_track_id: String,
    pub audio_label: String,
    pub is_drc: bool,
    pub channels: Option<u32>,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct SelectionFilter<'a> {
    pub target_height: Option<u32>,
    pub target_audio_id: Option<&'a str>,
    pub audio_pref: AudioLanguagePreference,
}

pub(crate) struct PickedPlan {
    pub engine_kind: EngineKind,
    pub container: OutputContainer,
    pub audio_copy_ok: bool,
    pub summary: String,
    pub quality_label: String,
    pub audio_meta: Option<AudioTrackMetadata>,
    pub plan: SelectedStreamPlan,
}

pub(crate) fn pick_plan_for_profile_with_filter(
    candidates: &[ParsedCandidate],
    profile: FormatProfile,
    filter: SelectionFilter<'_>,
) -> Result<PickedPlan, CoreError> {
    match profile {
        FormatProfile::AudioM4a | FormatProfile::AudioMp3 => {
            pick_audio_only_plan(candidates, profile, filter)
        }
        FormatProfile::Mp4Universal => pick_video_plan(candidates, true, filter),
        FormatProfile::MkvOriginal => pick_video_plan(candidates, false, filter),
    }
}

fn pick_video_plan(
    candidates: &[ParsedCandidate],
    prefer_mp4_universal: bool,
    filter: SelectionFilter<'_>,
) -> Result<PickedPlan, CoreError> {
    let profile = if prefer_mp4_universal {
        FormatProfile::Mp4Universal
    } else {
        FormatProfile::MkvOriginal
    };

    if let Some((v, a)) = pick_separate_pair(candidates, prefer_mp4_universal, filter) {
        let container = if prefer_mp4_universal
            && a.is_aac
            && (v.mp4_compat || (filter.target_height.is_none() && v.is_h264))
        {
            OutputContainer::Mp4
        } else {
            OutputContainer::Mkv
        };
        return Ok(build_pair_plan(v, a, container));
    }

    if let Some(dash) = candidates.iter().find(|c| c.family == ProtoFamily::Dash) {
        let container = profile.target_container();
        return Ok(PickedPlan {
            engine_kind: EngineKind::NativeDash,
            container,
            audio_copy_ok: false,
            quality_label: quality_label_for(dash.height),
            audio_meta: None,
            summary: format_summary(dash.height, ProtoFamily::Dash, container, None),
            plan: SelectedStreamPlan::DashManifest {
                url: dash.url.clone(),
                headers: dash.headers.clone(),
                format_profile: profile,
                video_track_id: None,
                audio_track_id: None,
            },
        });
    }

    let muxed_pool: Vec<&ParsedCandidate> = candidates
        .iter()
        .filter(|c| c.has_video && c.has_audio)
        .collect();
    let muxed = pick_best_video(
        &muxed_pool,
        prefer_mp4_universal,
        filter.target_height,
        filter.audio_pref,
    )
    .or_else(|| {
        let v_only: Vec<&ParsedCandidate> = candidates.iter().filter(|c| c.has_video).collect();
        pick_best_video(
            &v_only,
            prefer_mp4_universal,
            filter.target_height,
            filter.audio_pref,
        )
    })
    .or_else(|| candidates.iter().max_by_key(|c| (c.height, c.tbr_x100)))
    .ok_or_else(|| CoreError::NoPlayableFormat("uygun akış bulunamadı".to_string()))?;

    let container =
        if prefer_mp4_universal && (muxed.mp4_compat || muxed.family == ProtoFamily::Hls) {
            OutputContainer::Mp4
        } else {
            OutputContainer::Mkv
        };
    let audio_meta = muxed.has_audio.then(|| to_audio_meta(muxed));
    let summary = format_summary(
        muxed.height,
        muxed.family,
        container,
        audio_meta.as_ref().map(|m| m.label.as_str()),
    );
    match muxed.family {
        ProtoFamily::Hls => Ok(PickedPlan {
            engine_kind: EngineKind::NativeHls,
            container,
            audio_copy_ok: false,
            quality_label: quality_label_for(muxed.height),
            audio_meta,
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
            quality_label: quality_label_for(muxed.height),
            audio_meta,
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
    filter: SelectionFilter<'_>,
) -> Result<PickedPlan, CoreError> {
    let target_container = profile.target_container();
    let prefer_aac = profile == FormatProfile::AudioM4a;

    let audio_only: Vec<&ParsedCandidate> = candidates
        .iter()
        .filter(|c| c.family != ProtoFamily::Dash && c.has_audio && !c.has_video)
        .collect();
    let best_audio = pick_best_audio(&audio_only, prefer_aac, filter).or_else(|| {
        let muxed: Vec<&ParsedCandidate> = candidates
            .iter()
            .filter(|c| c.family != ProtoFamily::Dash && c.has_audio)
            .collect();
        pick_best_audio(&muxed, prefer_aac, filter)
    });

    if let Some(a) = best_audio {
        let source_is_aac = a.is_aac;
        let audio_copy_ok = profile == FormatProfile::AudioM4a && source_is_aac && !a.has_video;
        let audio_meta = Some(to_audio_meta(a));
        let proto = proto_label(a.family);
        let summary = format!(
            "Ses · {} · {proto} · {}",
            target_container.extension().to_uppercase(),
            a.audio_label
        );
        return match a.family {
            ProtoFamily::Direct => Ok(PickedPlan {
                engine_kind: EngineKind::NativeDirect,
                container: target_container,
                audio_copy_ok,
                quality_label: "Ses".to_string(),
                audio_meta,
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
                quality_label: "Ses".to_string(),
                audio_meta,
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
            quality_label: "Ses".to_string(),
            audio_meta: None,
            summary: format!(
                "Ses · {} · DASH",
                target_container.extension().to_uppercase()
            ),
            plan: SelectedStreamPlan::DashManifest {
                url: dash.url.clone(),
                headers: dash.headers.clone(),
                format_profile: profile,
                video_track_id: None,
                audio_track_id: None,
            },
        });
    }

    Err(CoreError::NoPlayableFormat(
        "uygun ses akışı bulunamadı".to_string(),
    ))
}

fn build_pair_plan(
    v: &ParsedCandidate,
    a: &ParsedCandidate,
    container: OutputContainer,
) -> PickedPlan {
    let audio_meta = Some(to_audio_meta(a));
    let summary = format_summary(v.height, v.family, container, Some(a.audio_label.as_str()));
    match v.family {
        ProtoFamily::Hls => PickedPlan {
            engine_kind: EngineKind::NativeHls,
            container,
            audio_copy_ok: false,
            quality_label: quality_label_for(v.height),
            audio_meta,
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
            quality_label: quality_label_for(v.height),
            audio_meta,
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

fn to_audio_meta(c: &ParsedCandidate) -> AudioTrackMetadata {
    AudioTrackMetadata {
        language_iso639_2: c
            .language
            .as_deref()
            .map(to_iso639_2)
            .unwrap_or("und")
            .to_string(),
        label: c.audio_label.clone(),
    }
}

pub(crate) fn quality_label_for(height: u32) -> String {
    if height > 0 {
        format!("{height}p")
    } else {
        "En İyi".to_string()
    }
}

fn proto_label(family: ProtoFamily) -> &'static str {
    match family {
        ProtoFamily::Hls => "HLS",
        ProtoFamily::Dash => "DASH",
        ProtoFamily::Direct => "HTTPS",
    }
}

fn format_summary(
    height: u32,
    family: ProtoFamily,
    container: OutputContainer,
    audio_label: Option<&str>,
) -> String {
    let res = quality_label_for(height);
    let proto = proto_label(family);
    let ext = container.extension().to_uppercase();
    match audio_label {
        Some(lbl) if !lbl.is_empty() => format!("{res} · {ext} · {proto} · {lbl}"),
        _ => format!("{res} · {ext} · {proto}"),
    }
}
