use crate::bridge::protocol::{AnalyzedCandidate, CandidateKind};
use crate::url::SafeHttpUrl;

const NOISE_SEGMENT_EXTS: &[&str] = &[
    ".ts", ".m4s", ".m4f", ".cmfv", ".cmfa", ".f4f", ".vtt", ".srt", ".key",
];

const NOISE_SEGMENT_MIMES: &[&str] = &[
    "video/mp2t",
    "video/mp2p",
    "video/iso.segment",
    "audio/mp2t",
];

pub(crate) fn is_noise_segment_url(lower_path: &str) -> bool {
    NOISE_SEGMENT_EXTS
        .iter()
        .any(|ext| lower_path.ends_with(ext))
}

pub(crate) fn is_noise_segment_mime(mime_type: Option<&str>) -> bool {
    let Some(raw) = mime_type else {
        return false;
    };
    let normalized = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    NOISE_SEGMENT_MIMES.contains(&normalized.as_str())
}

pub(crate) fn is_manifest_url_path(lower_path: &str) -> bool {
    lower_path.ends_with(".m3u8") || lower_path.ends_with(".mpd")
}

pub(crate) fn classify_passive_kind(
    hint: Option<CandidateKind>,
    lower_path: &str,
    mime_type: Option<&str>,
) -> Option<CandidateKind> {
    if is_noise_segment_url(lower_path) || is_noise_segment_mime(mime_type) {
        return None;
    }
    if lower_path.ends_with(".m3u8") {
        return Some(match hint {
            Some(CandidateKind::HlsMaster) => CandidateKind::HlsMaster,
            _ => CandidateKind::HlsMedia,
        });
    }
    if lower_path.ends_with(".mpd") {
        return Some(CandidateKind::DashMpd);
    }
    if lower_path.ends_with(".m4a")
        || lower_path.ends_with(".mp3")
        || lower_path.ends_with(".aac")
        || lower_path.ends_with(".opus")
    {
        return Some(CandidateKind::DirectAudio);
    }
    if lower_path.ends_with(".mp4") || lower_path.ends_with(".webm") || lower_path.ends_with(".mkv")
    {
        return Some(CandidateKind::DirectVideo);
    }
    let mime = mime_type
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if mime.contains("mpegurl") {
        return Some(CandidateKind::HlsMedia);
    }
    if mime.contains("dash+xml") {
        return Some(CandidateKind::DashMpd);
    }
    if mime.starts_with("audio/") {
        return Some(CandidateKind::DirectAudio);
    }
    if mime.starts_with("video/") {
        return Some(CandidateKind::DirectVideo);
    }
    hint
}

pub(crate) fn base_score_for_kind(kind: CandidateKind) -> u32 {
    match kind {
        CandidateKind::HlsMaster => 880,
        CandidateKind::DashMpd => 820,
        CandidateKind::HlsMedia => 680,
        CandidateKind::DirectVideo => 540,
        CandidateKind::DirectAudio => 420,
        CandidateKind::PageUrl => 200,
    }
}

pub(crate) fn passive_summary(kind: CandidateKind) -> String {
    match kind {
        CandidateKind::HlsMaster => "HLS Master Akışı".to_string(),
        CandidateKind::HlsMedia => "HLS Akışı".to_string(),
        CandidateKind::DashMpd => "DASH MPD Akışı".to_string(),
        CandidateKind::DirectVideo => "Doğrudan Video".to_string(),
        CandidateKind::DirectAudio => "Doğrudan Ses".to_string(),
        CandidateKind::PageUrl => "Sayfa Bağlantısı".to_string(),
    }
}

pub(crate) fn format_hls_master_summary(
    res_label: Option<&str>,
    variants: usize,
    audio_tracks: usize,
) -> String {
    let detail = if audio_tracks > 0 {
        format!("{variants} varyant · {audio_tracks} ses")
    } else {
        format!("{variants} varyant")
    };
    match res_label {
        Some(r) => format!("{r} · HLS Master ({detail})"),
        None => format!("HLS Master ({detail})"),
    }
}

pub(crate) fn canonical_url_key(raw: &str) -> String {
    SafeHttpUrl::parse(raw)
        .map(|u| u.as_str().to_string())
        .unwrap_or_else(|_| raw.trim().to_string())
}

pub(crate) fn kind_tier(kind: CandidateKind) -> u8 {
    match kind {
        CandidateKind::HlsMaster | CandidateKind::DashMpd => 3,
        CandidateKind::HlsMedia => 2,
        CandidateKind::DirectVideo => 1,
        CandidateKind::DirectAudio | CandidateKind::PageUrl => 0,
    }
}

pub(crate) fn format_source_hint(url: &SafeHttpUrl) -> String {
    let host = url.host();
    let segs: Vec<&str> = url.path().split('/').filter(|s| !s.is_empty()).collect();
    match segs.len() {
        0 => host.to_string(),
        1 | 2 => format!("{host} · /{}", segs.join("/")),
        n => {
            let tail = segs.get(n - 2..).unwrap_or(&[]).join("/");
            format!("{host} · .../{tail}")
        }
    }
}

pub(crate) fn candidate_source_url(c: &AnalyzedCandidate) -> Option<SafeHttpUrl> {
    SafeHttpUrl::parse(&c.url).ok().or_else(|| {
        c.resolved_base_url
            .as_deref()
            .and_then(|b| SafeHttpUrl::parse(b).ok())
    })
}

pub(crate) fn candidate_source_host(c: &AnalyzedCandidate) -> Option<String> {
    candidate_source_url(c).map(|u| u.host().to_string())
}
