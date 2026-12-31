use vela_core::mp4_layout::{inspect_bytes, Layout};
use vela_core::segment_probe::{validated_segment, SegmentIssue, SegmentRole::*, TS_PACKET_LEN};

fn ts(packets: usize) -> Vec<u8> {
    let mut data = vec![0x55; packets * TS_PACKET_LEN];
    for p in data.as_chunks_mut::<TS_PACKET_LEN>().0 {
        p[..4].copy_from_slice(&[0x47, 0x41, 0, 0x10]);
    }
    data
}

fn atom(kind: &[u8; 4]) -> Vec<u8> {
    [12u32.to_be_bytes().as_slice(), kind, b"data"].concat()
}

#[test]
fn same_length_is_not_evidence_of_readable_transport_packets() {
    let mut valid = ts(1274);
    assert_eq!(valid.len(), 239_512);
    assert_eq!(
        validated_segment(&valid, Standalone, true),
        Ok(valid.as_slice())
    );
    assert!(validated_segment(&vec![0; valid.len()], Standalone, false).is_err());
    assert!(validated_segment(&valid[1..], Standalone, true).is_err());
    assert!(validated_segment(&valid[..valid.len() - 1], Standalone, true).is_err());
    valid[333 * TS_PACKET_LEN] = 0;
    assert!(validated_segment(&valid, Standalone, false).is_err());
}

#[test]
fn disguised_ts_keeps_every_packet_but_null_or_damaged_packets_do_not_pass() {
    let mut body = ts(5);
    let wrapped = [b"GIF89a".as_slice(), &body].concat();
    assert_eq!(
        validated_segment(&wrapped, Standalone, false),
        Ok(body.as_slice())
    );
    body[188 + 1] |= 0x80;
    assert!(validated_segment(&body, Standalone, true).is_err());
    for p in body.as_chunks_mut::<TS_PACKET_LEN>().0 {
        p[1] = 0x1f;
        p[2] = 0xff;
    }
    assert!(validated_segment(&body, Standalone, true).is_err());
}

#[test]
fn html_and_mislabeled_garbage_are_not_ts_but_audio_and_other_containers_survive() {
    for data in [
        b"<html>error".as_slice(),
        b" \n{\"error\":1}",
        b"",
        b"not transport data",
    ] {
        assert!(validated_segment(data, Standalone, true).is_err());
    }
    for data in [
        b"OggS...".as_slice(),
        b"\x1a\x45\xdf\xa3abc",
        b"\xff\xf1\x50\x80\x01\x1f\xfc\x01",
        b"WEBVTT\n",
    ] {
        assert_eq!(validated_segment(data, Standalone, false), Ok(data));
    }
}

#[test]
fn init_and_fragment_cannot_substitute_for_one_another() {
    let init = [atom(b"ftyp"), atom(b"moov")].concat();
    let media = [atom(b"styp"), atom(b"moof"), atom(b"mdat")].concat();
    assert!(validated_segment(&init, Initialization, false).is_ok());
    assert!(validated_segment(&media, WithInit, false).is_ok());
    assert_eq!(
        validated_segment(&media, Standalone, false),
        Err(SegmentIssue::MissingInitialization)
    );
    assert!(validated_segment(&media, Initialization, false).is_err());
    assert!(validated_segment(&init, WithInit, false).is_err());
    assert!(validated_segment(&init[..16], Initialization, false).is_err());
    assert!(validated_segment(&media[..media.len() - 1], WithInit, false).is_err());
    assert!(validated_segment(&atom(b"moof"), WithInit, false).is_err());
    assert!(validated_segment(&atom(b"mdat"), WithInit, false).is_err());
    assert!(validated_segment(&atom(b"ftyp"), Initialization, false).is_err());
}

#[test]
fn mp4_extents_cover_normal_extended_and_open_ended_boxes() {
    let mut file = [atom(b"ftyp"), atom(b"moov"), atom(b"mdat")].concat();
    assert_eq!(inspect_bytes(&file), Layout::Complete);
    assert_eq!(inspect_bytes(&file[..35]), Layout::Invalid);
    file[24..28].copy_from_slice(&0u32.to_be_bytes());
    assert_eq!(inspect_bytes(&file), Layout::OpenEnded);
    file[24..28].copy_from_slice(&1u32.to_be_bytes());
    file.splice(32..32, 20u64.to_be_bytes());
    assert_eq!(inspect_bytes(&file), Layout::Complete);
    for n in [1, 15, 16, 21, u64::MAX] {
        file[32..40].copy_from_slice(&n.to_be_bytes());
        assert_eq!(inspect_bytes(&file), Layout::Invalid);
    }
    assert_eq!(inspect_bytes(b"OggS......"), Layout::Other);
}

#[test]
fn unknown_payload_cannot_replace_a_fragment_after_initialization() {
    assert!(validated_segment(b"denied", WithInit, false).is_err());
    assert!(validated_segment(b"\x1f\x43\xb6\x75webm", WithInit, false).is_ok());
    let mut damaged = ts(9);
    damaged[0] = 0;
    assert!(validated_segment(&damaged, Standalone, false).is_err());
}
