use vela_core::error::CoreError;
use vela_core::manifest::{parse_dash_manifest, parse_hls_manifest, ValidatedManifest};
use vela_core::url::SafeHttpUrl;

fn hls(kind: &str, count: usize, end: &str) -> Result<ValidatedManifest, CoreError> {
    let base = SafeHttpUrl::parse("https://media.example.org/v/index.m3u8")?;
    let mut body = format!("#EXTM3U\n#EXT-X-TARGETDURATION:2\n{kind}\n");
    for i in 0..count {
        body.push_str(&format!("#EXTINF:2,\npart{i}.ts\n"));
    }
    body.push_str(end);
    parse_hls_manifest(&base, body.as_bytes())
}

#[test]
fn unfinished_snapshots_never_become_short_downloads() {
    for count in 2..=5 {
        for kind in ["", "#EXT-X-PLAYLIST-TYPE:EVENT"] {
            let result = hls(kind, count, "");
            assert!(result.is_err(), "{kind} with {count} segments was accepted");
        }
    }
    // A VOD declaration alone cannot prove the response wasn't cut short.
    assert!(hls("#EXT-X-PLAYLIST-TYPE:VOD", 2, "").is_err());
}

#[test]
fn only_a_real_end_marker_can_close_nonempty_media() {
    for tail in [
        "#EXT-X-ENDLIST-NO",
        "#EXT-X-ENDLIST:0",
        "# comment #EXT-X-ENDLIST",
        "#EXT-X-ENDLIST\n#EXT-X-ENDLIST",
    ] {
        assert!(hls("", 2, tail).is_err(), "accepted {tail}");
    }
    assert!(hls("", 0, "#EXT-X-ENDLIST\n").is_err());
}

#[test]
fn closed_event_vod_and_untyped_media_are_complete() {
    for kind in ["#EXT-X-PLAYLIST-TYPE:EVENT", "#EXT-X-PLAYLIST-TYPE:VOD", ""] {
        for end in ["#EXT-X-ENDLIST", "#EXT-X-ENDLIST\r\n# archived\r\n"] {
            let Ok(ValidatedManifest::Media(m)) = hls(kind, 5, end) else {
                panic!("rejected {kind} {end:?}")
            };
            assert!(m.is_vod_ended);
            assert_eq!(m.segments.len(), 5);
            assert_eq!(m.segments.iter().map(|s| s.duration_secs).sum::<f32>(), 10.);
        }
    }
}

fn dash(count: usize, kind: &str) -> String {
    let periods = (0..count).map(|i| format!(
        r#"<Period id="p{i}" start="PT{}S" duration="PT4S">
           <AdaptationSet contentType="video">
           <Representation id="p{i}-video" bandwidth="800000" width="640" height="360" mimeType="video/mp4" codecs="avc1.64001e">
           <SegmentTemplate timescale="1" media="p{i}-$Number$.m4s" initialization="p{i}-init.mp4" startNumber="1">
           <SegmentTimeline><S t="0" d="2" r="1"/></SegmentTimeline>
           </SegmentTemplate></Representation></AdaptationSet></Period>"#,i*4)).collect::<String>();
    format!(
        r#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" {kind} minBufferTime="PT2S" mediaPresentationDuration="PT{}S">{periods}</MPD>"#,
        count * 4
    )
}

#[test]
fn dash_never_plans_just_the_first_period() {
    let base = SafeHttpUrl::parse("https://media.example.org/index.mpd").unwrap();
    for kind in [r#"type="static""#, ""] {
        let single = parse_dash_manifest(&base, dash(1, kind).as_bytes()).unwrap();
        assert_eq!(single.duration.unwrap().as_secs(), 4);
        assert_eq!(single.tracks[0].playlist.segments.len(), 2);
        for count in [0, 2, 3] {
            assert!(
                parse_dash_manifest(&base, dash(count, kind).as_bytes()).is_err(),
                "accepted {count} periods"
            );
        }
    }
    assert!(parse_dash_manifest(&base, dash(1, r#"type="dynamic""#).as_bytes()).is_err());
}

#[test]
fn later_period_drm_is_not_hidden_by_scope_rejection() {
    let base = SafeHttpUrl::parse("https://media.example.org/index.mpd").unwrap();
    let input = dash(2, "").replace(r#"<Representation id="p1-video""#, r#"<ContentProtection schemeIdUri="urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed"/><Representation id="p1-video""#);
    assert!(matches!(
        parse_dash_manifest(&base, input.as_bytes()),
        Err(CoreError::DrmProtected(_))
    ));
}
