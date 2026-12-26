use serde::{Deserialize, Serialize};

use crate::manifest::MediaPlaylist;
use crate::url::SafeHttpUrl;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SubtitleSourcePlan {
    DirectUrl {
        url: SafeHttpUrl,
        headers: Vec<(String, String)>,
        ext: String,
        language: String,
        iso639_2: String,
        label: String,
    },
    HlsPlaylist {
        playlist_url: SafeHttpUrl,
        headers: Vec<(String, String)>,
        language: String,
        iso639_2: String,
        label: String,
    },
    DashPlaylist {
        playlist: MediaPlaylist,
        headers: Vec<(String, String)>,
        ext: String,
        language: String,
        iso639_2: String,
        label: String,
    },
}

impl SubtitleSourcePlan {
    pub fn language(&self) -> &str {
        match self {
            Self::DirectUrl { language, .. }
            | Self::HlsPlaylist { language, .. }
            | Self::DashPlaylist { language, .. } => language,
        }
    }

    pub fn iso639_2(&self) -> &str {
        match self {
            Self::DirectUrl { iso639_2, .. }
            | Self::HlsPlaylist { iso639_2, .. }
            | Self::DashPlaylist { iso639_2, .. } => iso639_2,
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Self::DirectUrl { label, .. }
            | Self::HlsPlaylist { label, .. }
            | Self::DashPlaylist { label, .. } => label,
        }
    }
}

pub fn merge_webvtt_segments(segments: &[&str]) -> String {
    let mut cues: Vec<(String, String)> = Vec::new();
    for seg in segments {
        for cue in parse_vtt_cues(seg) {
            if cues.last().is_some_and(|prev| prev == &cue) {
                continue;
            }
            cues.push(cue);
        }
    }
    let mut out = String::from("WEBVTT\n\n");
    for (timing, text) in cues {
        out.push_str(&timing);
        out.push('\n');
        out.push_str(&text);
        out.push_str("\n\n");
    }
    out
}

pub fn webvtt_to_srt(vtt: &str) -> String {
    let mut deduped: Vec<(String, String)> = Vec::new();
    for (timing, text) in parse_vtt_cues(vtt) {
        if deduped
            .last()
            .is_some_and(|prev| prev == &(timing.clone(), text.clone()))
        {
            continue;
        }
        deduped.push((timing, text));
    }
    format_srt_cues(&deduped)
}

pub fn ttml_to_srt(xml: &str) -> String {
    let mut cues: Vec<(String, String)> = Vec::new();
    let mut rest = xml;
    while let Some(start_idx) = find_p_open_tag(rest) {
        let after_start = &rest[start_idx..];
        let Some(tag_end) = after_start.find('>') else {
            break;
        };
        let open_tag = &after_start[..tag_end];
        let body_start = &after_start[tag_end + 1..];
        let Some(close_idx) = find_p_close_tag(body_start) else {
            rest = body_start;
            continue;
        };
        let raw_body = &body_start[..close_idx];
        rest = &body_start[close_idx + 4..];

        let (Some(begin_raw), Some(end_raw)) = (
            extract_xml_attr(open_tag, "begin"),
            extract_xml_attr(open_tag, "end"),
        ) else {
            continue;
        };
        let (Some(begin), Some(end)) = (parse_ttml_time(begin_raw), parse_ttml_time(end_raw))
        else {
            continue;
        };
        let cleaned = clean_ttml_body(raw_body);
        if cleaned.is_empty() {
            continue;
        }
        let timing = format!("{} --> {}", format_srt_ms(begin), format_srt_ms(end));
        if cues
            .last()
            .is_some_and(|prev| prev.0 == timing && prev.1 == cleaned)
        {
            continue;
        }
        cues.push((timing, cleaned));
    }
    format_srt_cues(&cues)
}

fn parse_vtt_cues(raw: &str) -> Vec<(String, String)> {
    let cleaned = raw.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let mut cues = Vec::new();
    let mut lines = cleaned.lines().peekable();
    let mut skipping_block = false;

    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            skipping_block = false;
            continue;
        }
        if skipping_block {
            continue;
        }
        if trimmed.starts_with("WEBVTT")
            || trimmed.starts_with("X-TIMESTAMP-MAP")
            || trimmed.starts_with("Kind:")
            || trimmed.starts_with("Language:")
        {
            continue;
        }
        if trimmed == "NOTE"
            || trimmed.starts_with("NOTE ")
            || trimmed.starts_with("STYLE")
            || trimmed.starts_with("REGION")
        {
            skipping_block = true;
            continue;
        }
        let timing_line = if trimmed.contains("-->") {
            Some(trimmed)
        } else if lines.peek().is_some_and(|n| n.contains("-->")) {
            lines.next().map(str::trim)
        } else {
            None
        };
        let Some(t_raw) = timing_line else {
            continue;
        };
        let Some(timing) = normalize_vtt_timing(t_raw) else {
            continue;
        };
        let mut text_lines = Vec::new();
        for text_line in lines.by_ref() {
            if text_line.trim().is_empty() {
                break;
            }
            let stripped = strip_inline_tags(text_line).trim().to_string();
            if !stripped.is_empty() {
                text_lines.push(stripped);
            }
        }
        if !text_lines.is_empty() {
            cues.push((timing, text_lines.join("\n")));
        }
    }
    cues
}

fn normalize_vtt_timing(raw: &str) -> Option<String> {
    let (lhs, rhs) = raw.split_once("-->")?;
    let start = format_srt_ms(parse_vtt_time(lhs.trim())?);
    let end_token = rhs.split_whitespace().next()?;
    let end = format_srt_ms(parse_vtt_time(end_token.trim())?);
    Some(format!("{start} --> {end}"))
}

fn parse_vtt_time(token: &str) -> Option<u64> {
    let normalized = token.replace(',', ".");
    let (hms, ms_str) = match normalized.split_once('.') {
        Some((l, r)) => (l, r),
        None => (normalized.as_str(), "0"),
    };
    let mut ms_buf = ms_str.chars().take(3).collect::<String>();
    while ms_buf.len() < 3 {
        ms_buf.push('0');
    }
    let ms = ms_buf.parse::<u64>().ok()?;
    let parts: Vec<u64> = hms
        .split(':')
        .map(str::parse::<u64>)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    let secs = match parts.as_slice() {
        [m, s] => m.checked_mul(60)?.checked_add(*s)?,
        [h, m, s] => h
            .checked_mul(3600)?
            .checked_add(m.checked_mul(60)?)?
            .checked_add(*s)?,
        _ => return None,
    };
    secs.checked_mul(1000)?.checked_add(ms)
}

fn parse_ttml_time(raw: &str) -> Option<u64> {
    let t = raw.trim();
    if let Some(ms_s) = t.strip_suffix("ms") {
        let ms = ms_s.parse::<f64>().ok()?;
        return (ms.is_finite() && ms >= 0.0).then_some(ms.round() as u64);
    }
    if let Some(secs_s) = t.strip_suffix('s') {
        let secs = secs_s.parse::<f64>().ok()?;
        if !secs.is_finite() || secs < 0.0 {
            return None;
        }
        return Some((secs * 1000.0).round() as u64);
    }
    if t.matches(':').count() == 3 {
        let mut iter = t.split(':');
        let h = iter.next()?.parse::<u64>().ok()?;
        let m = iter.next()?.parse::<u64>().ok()?;
        let s = iter.next()?.parse::<u64>().ok()?;
        let frames = iter.next()?.parse::<u64>().ok()?;
        let ms = (frames * 1000) / 30;
        return Some((h * 3600 + m * 60 + s) * 1000 + ms.min(999));
    }
    parse_vtt_time(t)
}

fn format_srt_ms(total_ms: u64) -> String {
    let h = total_ms / 3_600_000;
    let m = (total_ms % 3_600_000) / 60_000;
    let s = (total_ms % 60_000) / 1000;
    let ms = total_ms % 1000;
    format!("{h:02}:{m:02}:{s:02},{ms:03}")
}

fn format_srt_cues(cues: &[(String, String)]) -> String {
    let mut out = String::new();
    for (idx, (timing, text)) in cues.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(&format!("{}\n{timing}\n{text}\n", idx + 1));
    }
    out
}

fn strip_inline_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    unescape_xml(&out)
}

fn clean_ttml_body(raw: &str) -> String {
    let with_newlines = raw
        .replace("<br/>", "\n")
        .replace("<br />", "\n")
        .replace("<br>", "\n");
    let stripped = strip_inline_tags(&with_newlines);
    stripped
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn unescape_xml(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
}

fn find_p_open_tag(xml: &str) -> Option<usize> {
    let mut offset = 0usize;
    while let Some(pos) = xml[offset..].find("<p") {
        let abs = offset + pos;
        let next = xml.as_bytes().get(abs + 2).copied();
        if matches!(next, Some(b' ' | b'\t' | b'\n' | b'\r' | b'>')) {
            return Some(abs);
        }
        offset = abs + 2;
    }
    None
}

fn find_p_close_tag(xml: &str) -> Option<usize> {
    xml.find("</p>")
}

fn extract_xml_attr<'a>(open_tag: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!("{name}=\"");
    let start = open_tag.find(&needle)? + needle.len();
    let end = open_tag[start..].find('"')?;
    Some(&open_tag[start..start + end])
}
