use vela_core::segment_probe::{
    is_unexpected_error_content_type, looks_like_text_error_body, probe_segment_bytes,
    strip_fake_mpegts_prefix, SegmentPayloadKind, TS_PACKET_LEN,
};

fn build_ts_packets(count: usize) -> Vec<u8> {
    let mut out = vec![0xAAu8; count * TS_PACKET_LEN];
    for i in 0..count {
        out[i * TS_PACKET_LEN] = 0x47;
    }
    out
}

#[test]
fn detects_valid_mpegts_at_offset_zero() {
    let ts3 = build_ts_packets(3);
    assert_eq!(
        probe_segment_bytes(&ts3),
        SegmentPayloadKind::MpegTs { sync_offset: 0 }
    );
    assert_eq!(strip_fake_mpegts_prefix(&ts3), ts3.as_slice());

    let ts2 = build_ts_packets(2);
    assert_eq!(
        probe_segment_bytes(&ts2),
        SegmentPayloadKind::MpegTs { sync_offset: 0 }
    );

    let ts1 = build_ts_packets(1);
    assert_eq!(
        probe_segment_bytes(&ts1),
        SegmentPayloadKind::MpegTs { sync_offset: 0 }
    );
}

#[test]
fn strips_fake_png_header_prepended_to_mpegts() {
    let ts = build_ts_packets(3);
    let mut disguised = b"\x89PNG\r\n\x1A\n".to_vec();
    disguised.extend_from_slice(&[0x00; 32]);
    let offset = disguised.len();
    disguised.extend_from_slice(&ts);

    assert_eq!(
        probe_segment_bytes(&disguised),
        SegmentPayloadKind::MpegTs {
            sync_offset: offset
        }
    );
    assert_eq!(strip_fake_mpegts_prefix(&disguised), ts.as_slice());
}

#[test]
fn gif_header_alone_does_not_false_positive_as_mpegts() {
    let mut gif = b"GIF89a".to_vec();
    gif.extend_from_slice(&[0x01; 600]);
    assert_eq!(probe_segment_bytes(&gif), SegmentPayloadKind::Other);
    assert_eq!(strip_fake_mpegts_prefix(&gif), gif.as_slice());
}

#[test]
fn strips_fake_gif_jpeg_and_id3_headers_before_mpegts() {
    let ts = build_ts_packets(3);
    let prefixes: &[&[u8]] = &[
        b"GIF89a\x01\x00\x01\x00\x00\x00\x00",
        b"\xFF\xD8\xFF\xE0\x00\x10JFIF\x00\x01\x01\x00\x00\x01\x00\x01\x00\x00",
        b"ID3\x03\x00\x00\x00\x00\x00\x0Aabcdefghij",
    ];
    for prefix in prefixes {
        let mut disguised = prefix.to_vec();
        disguised.extend_from_slice(&ts);
        assert_eq!(
            probe_segment_bytes(&disguised),
            SegmentPayloadKind::MpegTs {
                sync_offset: prefix.len()
            }
        );
        assert_eq!(strip_fake_mpegts_prefix(&disguised), ts.as_slice());
    }
}

#[test]
fn strips_two_packet_ts_after_known_disguise_header() {
    let ts = build_ts_packets(2);
    let prefix = b"\x89PNG\r\n\x1A\n\x00\x00\x00\x0DIHDR";
    let mut disguised = prefix.to_vec();
    disguised.extend_from_slice(&ts);
    assert_eq!(
        probe_segment_bytes(&disguised),
        SegmentPayloadKind::MpegTs {
            sync_offset: prefix.len()
        }
    );
    assert_eq!(strip_fake_mpegts_prefix(&disguised), ts.as_slice());
}

#[test]
fn never_strips_fmp4_webm_or_ogg_containers() {
    let ts = build_ts_packets(3);
    let mut fmp4 = vec![0x00, 0x00, 0x00, 0x18];
    fmp4.extend_from_slice(b"ftypiso5");
    fmp4.extend_from_slice(&ts);
    assert_eq!(probe_segment_bytes(&fmp4), SegmentPayloadKind::Other);
    assert_eq!(strip_fake_mpegts_prefix(&fmp4), fmp4.as_slice());

    let mut moof = vec![0x00, 0x00, 0x00, 0x10];
    moof.extend_from_slice(b"moof");
    moof.extend_from_slice(&ts);
    assert_eq!(probe_segment_bytes(&moof), SegmentPayloadKind::Other);

    let mut styp = vec![0x00, 0x00, 0x00, 0x10];
    styp.extend_from_slice(b"styp");
    styp.extend_from_slice(&ts);
    assert_eq!(probe_segment_bytes(&styp), SegmentPayloadKind::Other);

    let mut webm = vec![0x1A, 0x45, 0xDF, 0xA3];
    webm.extend_from_slice(&ts);
    assert_eq!(probe_segment_bytes(&webm), SegmentPayloadKind::Other);

    let mut ogg = b"OggS".to_vec();
    ogg.extend_from_slice(&ts);
    assert_eq!(probe_segment_bytes(&ogg), SegmentPayloadKind::Other);
}

#[test]
fn detects_raw_adts_aac() {
    // Sync 0xFFF1, frame length = 100 (0x064) encoded across bytes 3..6
    let mut adts = vec![0xFF, 0xF1, 0x50, 0x80, 0x0C, 0x9F, 0xFC];
    adts.extend_from_slice(&[0u8; 93]);
    assert_eq!(probe_segment_bytes(&adts), SegmentPayloadKind::RawAdts);

    // Invalid short frame length (< 7) must not match as ADTS
    let invalid = vec![0xFF, 0xF1, 0x50, 0x80, 0x00, 0x00, 0xFC];
    assert_eq!(probe_segment_bytes(&invalid), SegmentPayloadKind::Other);
}

#[test]
fn detects_unexpected_error_content_types() {
    assert!(is_unexpected_error_content_type(Some("text/html")));
    assert!(is_unexpected_error_content_type(Some(
        "text/html; charset=utf-8"
    )));
    assert!(is_unexpected_error_content_type(Some(
        "APPLICATION/XHTML+XML"
    )));
    assert!(is_unexpected_error_content_type(Some("application/json")));
    assert!(is_unexpected_error_content_type(Some(
        "application/problem+json; charset=utf-8"
    )));

    assert!(!is_unexpected_error_content_type(Some("video/mp2t")));
    assert!(!is_unexpected_error_content_type(Some(
        "application/octet-stream"
    )));
    assert!(!is_unexpected_error_content_type(Some("image/png")));
    assert!(!is_unexpected_error_content_type(None));
}

#[test]
fn detects_html_and_json_error_bodies_but_allows_binary() {
    assert!(looks_like_text_error_body(
        b"\xEF\xBB\xBF<!DOCTYPE html><html><body>403</body></html>"
    ));
    assert!(looks_like_text_error_body(
        b"  \n<html><body>Expired token</body></html>"
    ));
    assert!(looks_like_text_error_body(b"<head><title>Error</title>"));
    assert!(looks_like_text_error_body(b"<title>403 Forbidden</title>"));
    assert!(looks_like_text_error_body(br#"{"error":"token expired"}"#));
    assert!(looks_like_text_error_body(
        br#"{"status":403,"message":"denied"}"#
    ));

    let ts = build_ts_packets(3);
    assert!(!looks_like_text_error_body(&ts));
    let synthetic_bin = vec![0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0x01, 0x02, 0x03];
    assert!(!looks_like_text_error_body(&synthetic_bin));
    assert!(!looks_like_text_error_body(b""));
}
