pub const TS_PACKET_LEN: usize = 188;
pub const MAX_FAKE_HEADER_SCAN_BYTES: usize = 16 * 1024;
const MAX_JSON_ERROR_BODY_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentPayloadKind {
    MpegTs { sync_offset: usize },
    RawAdts,
    Other,
}

pub fn probe_segment_bytes(data: &[u8]) -> SegmentPayloadKind {
    if data.is_empty() || starts_with_non_ts_container(data) {
        return SegmentPayloadKind::Other;
    }

    if is_mpegts_at_zero(data) {
        return SegmentPayloadKind::MpegTs { sync_offset: 0 };
    }

    if let Some(sync_offset) = find_mpegts_sync_offset(data) {
        return SegmentPayloadKind::MpegTs { sync_offset };
    }

    if is_raw_adts(data) {
        return SegmentPayloadKind::RawAdts;
    }

    SegmentPayloadKind::Other
}

pub fn strip_fake_mpegts_prefix(data: &[u8]) -> &[u8] {
    match probe_segment_bytes(data) {
        SegmentPayloadKind::MpegTs { sync_offset } if sync_offset > 0 => &data[sync_offset..],
        _ => data,
    }
}

pub fn is_unexpected_error_content_type(content_type: Option<&str>) -> bool {
    let Some(raw) = content_type else {
        return false;
    };
    let mime = raw.split(';').next().unwrap_or("").trim();
    mime.eq_ignore_ascii_case("text/html")
        || mime.eq_ignore_ascii_case("application/xhtml+xml")
        || mime.eq_ignore_ascii_case("application/json")
        || mime.eq_ignore_ascii_case("application/problem+json")
}

pub fn looks_like_text_error_body(data: &[u8]) -> bool {
    let without_bom = data.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(data);
    let trimmed = trim_ascii_bytes(without_bom);
    if trimmed.is_empty() {
        return false;
    }

    const HTML_PREFIXES: &[&[u8]] = &[b"<!doctype html", b"<html", b"<head", b"<title", b"<body"];
    if HTML_PREFIXES
        .iter()
        .any(|p| starts_with_ascii_ci(trimmed, p))
    {
        return true;
    }

    if trimmed.len() <= MAX_JSON_ERROR_BODY_BYTES
        && trimmed.first() == Some(&b'{')
        && trimmed.last() == Some(&b'}')
    {
        if let Ok(text) = std::str::from_utf8(trimmed) {
            return has_json_error_key(&text.to_ascii_lowercase());
        }
    }

    false
}

fn has_json_error_key(lower: &str) -> bool {
    const KEYS: &[&str] = &[
        "\"error\"",
        "\"message\"",
        "\"status\"",
        "\"detail\"",
        "\"code\"",
    ];
    KEYS.iter().any(|key| {
        lower
            .match_indices(key)
            .any(|(idx, _)| lower[idx + key.len()..].trim_start().starts_with(':'))
    })
}

fn is_mpegts_at_zero(data: &[u8]) -> bool {
    if data.first() != Some(&0x47) {
        return false;
    }
    if data.len() > 2 * TS_PACKET_LEN {
        data.get(TS_PACKET_LEN) == Some(&0x47) && data.get(2 * TS_PACKET_LEN) == Some(&0x47)
    } else if data.len() > TS_PACKET_LEN {
        data.get(TS_PACKET_LEN) == Some(&0x47)
    } else {
        data.len() == TS_PACKET_LEN
    }
}

fn find_mpegts_sync_offset(data: &[u8]) -> Option<usize> {
    let scan_limit = MAX_FAKE_HEADER_SCAN_BYTES.min(data.len().saturating_sub(1));
    let three_pkt_span = 2 * TS_PACKET_LEN;
    if data.len() > three_pkt_span + 1 {
        let max_off = scan_limit.min(data.len() - three_pkt_span - 1);
        for off in 1..=max_off {
            if data[off] == 0x47
                && data[off + TS_PACKET_LEN] == 0x47
                && data[off + three_pkt_span] == 0x47
            {
                return Some(off);
            }
        }
    }

    if starts_with_known_disguise_header(data) && data.len() > TS_PACKET_LEN + 1 {
        let max_off = scan_limit.min(data.len() - TS_PACKET_LEN - 1);
        for off in 1..=max_off {
            let remaining = data.len() - off;
            if remaining < three_pkt_span + 1
                && data[off] == 0x47
                && data[off + TS_PACKET_LEN] == 0x47
            {
                return Some(off);
            }
        }
    }

    None
}

fn starts_with_non_ts_container(data: &[u8]) -> bool {
    if data.len() >= 8
        && matches!(
            &data[4..8],
            b"ftyp" | b"styp" | b"moof" | b"sidx" | b"moov" | b"mdat"
        )
    {
        return true;
    }
    data.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) || data.starts_with(b"OggS")
}

fn starts_with_known_disguise_header(data: &[u8]) -> bool {
    data.starts_with(b"\x89PNG\r\n\x1A\n")
        || data.starts_with(b"GIF87a")
        || data.starts_with(b"GIF89a")
        || data.starts_with(&[0xFF, 0xD8, 0xFF])
        || (data.len() >= 12 && data.starts_with(b"RIFF") && &data[8..12] == b"WEBP")
        || data.starts_with(b"BM")
        || data.starts_with(b"ID3")
}

fn is_raw_adts(data: &[u8]) -> bool {
    if data.len() < 7 || data[0] != 0xFF || (data[1] & 0xF6) != 0xF0 {
        return false;
    }
    let frame_len = (usize::from(data[3] & 0x03) << 11)
        | (usize::from(data[4]) << 3)
        | (usize::from(data[5] & 0xE0) >> 5);
    frame_len >= 7
}

fn trim_ascii_bytes(mut bytes: &[u8]) -> &[u8] {
    while let Some(first) = bytes.first() {
        if first.is_ascii_whitespace() {
            bytes = &bytes[1..];
        } else {
            break;
        }
    }
    while let Some(last) = bytes.last() {
        if last.is_ascii_whitespace() {
            bytes = &bytes[..bytes.len() - 1];
        } else {
            break;
        }
    }
    bytes
}

fn starts_with_ascii_ci(haystack: &[u8], prefix: &[u8]) -> bool {
    haystack.len() >= prefix.len() && haystack[..prefix.len()].eq_ignore_ascii_case(prefix)
}
