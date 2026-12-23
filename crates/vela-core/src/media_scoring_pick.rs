use crate::media_scoring::{ParsedCandidate, ProtoFamily, SelectionFilter};
use crate::tracks::{normalize_lang_code, AudioLanguagePreference, AudioTrackRole};

pub(crate) fn pick_separate_pair<'a>(
    candidates: &'a [ParsedCandidate],
    prefer_mp4: bool,
    filter: SelectionFilter<'_>,
) -> Option<(&'a ParsedCandidate, &'a ParsedCandidate)> {
    struct BestPair<'a> {
        score: (bool, u32, bool, u64),
        video: &'a ParsedCandidate,
        audio: &'a ParsedCandidate,
    }
    let mut best: Option<BestPair<'a>> = None;
    for family in [ProtoFamily::Hls, ProtoFamily::Direct] {
        let videos: Vec<&ParsedCandidate> = candidates
            .iter()
            .filter(|c| c.family == family && c.has_video && !c.has_audio)
            .collect();
        let audios: Vec<&ParsedCandidate> = candidates
            .iter()
            .filter(|c| c.family == family && c.has_audio && !c.has_video)
            .collect();
        let Some(v) = pick_best_video(&videos, prefer_mp4, filter.target_height, filter.audio_pref)
        else {
            continue;
        };
        let Some(a) = pick_best_audio(&audios, prefer_mp4, filter) else {
            continue;
        };
        let exact_match = filter.target_height.is_some_and(|h| v.height == h);
        let compat_bonus = prefer_mp4 && v.is_h264 && a.is_aac && filter.target_height.is_none();
        let score = (
            exact_match || compat_bonus,
            v.height,
            family == ProtoFamily::Hls,
            v.tbr_x100,
        );
        if best.as_ref().is_none_or(|b| score > b.score) {
            best = Some(BestPair {
                score,
                video: v,
                audio: a,
            });
        }
    }
    best.map(|b| (b.video, b.audio))
}

pub(crate) fn pick_best_video<'a>(
    pool: &[&'a ParsedCandidate],
    prefer_h264: bool,
    target_height: Option<u32>,
    _audio_pref: AudioLanguagePreference,
) -> Option<&'a ParsedCandidate> {
    if pool.is_empty() {
        return None;
    }
    if let Some(target_h) = target_height {
        let exact: Vec<&ParsedCandidate> = pool
            .iter()
            .copied()
            .filter(|c| c.height == target_h)
            .collect();
        if !exact.is_empty() {
            return exact
                .into_iter()
                .max_by_key(|c| (prefer_h264 && c.is_h264, c.fps.unwrap_or(0), c.tbr_x100));
        }
        let under: Vec<&ParsedCandidate> = pool
            .iter()
            .copied()
            .filter(|c| c.height > 0 && c.height <= target_h)
            .collect();
        if !under.is_empty() {
            return under
                .into_iter()
                .max_by_key(|c| (c.height, prefer_h264 && c.is_h264, c.tbr_x100));
        }
    }
    pool.iter().copied().max_by_key(|c| {
        (
            prefer_h264 && c.is_h264,
            c.height,
            c.fps.unwrap_or(0),
            c.tbr_x100,
        )
    })
}

pub(crate) fn pick_best_audio<'a>(
    pool: &[&'a ParsedCandidate],
    prefer_aac: bool,
    filter: SelectionFilter<'_>,
) -> Option<&'a ParsedCandidate> {
    if pool.is_empty() {
        return None;
    }
    if let Some(target_id) = filter.target_audio_id {
        let exact: Vec<&ParsedCandidate> = pool
            .iter()
            .copied()
            .filter(|c| c.audio_track_id == target_id)
            .collect();
        if !exact.is_empty() {
            return exact.into_iter().max_by_key(|c| {
                (
                    !c.is_drc,
                    prefer_aac && c.is_aac,
                    c.family == ProtoFamily::Direct,
                    c.tbr_x100,
                )
            });
        }
    }
    let pref_lang = filter.audio_pref.preferred_lang_code();
    pool.iter().copied().max_by_key(|c| {
        let lang_match = pref_lang.is_some_and(|code| {
            c.language
                .as_deref()
                .is_some_and(|l| normalize_lang_code(l) == code)
        });
        (
            lang_match,
            role_score(c.audio_role),
            !c.is_drc,
            prefer_aac && c.is_aac,
            c.family == ProtoFamily::Direct,
            c.tbr_x100,
        )
    })
}

fn role_score(role: AudioTrackRole) -> i32 {
    match role {
        AudioTrackRole::Original => 5,
        AudioTrackRole::Default => 4,
        AudioTrackRole::Dub => 3,
        AudioTrackRole::AutoDub => 2,
        AudioTrackRole::Descriptive => 1,
    }
}

pub(crate) fn short_video_codec(codec: &str) -> Option<String> {
    let l = codec.to_ascii_lowercase();
    if l.is_empty() || l == "none" {
        None
    } else if l.starts_with("avc1") || l.contains("h264") {
        Some("H.264".to_string())
    } else if l.starts_with("hev1")
        || l.starts_with("hvc1")
        || l.contains("hevc")
        || l.contains("h265")
    {
        Some("HEVC".to_string())
    } else if l.starts_with("vp9") || l.starts_with("vp09") {
        Some("VP9".to_string())
    } else if l.starts_with("av01") || l.contains("av1") {
        Some("AV1".to_string())
    } else {
        None
    }
}
