use vela_core::error::CoreError;
use vela_core::manifest::parse_dash_manifest;
use vela_core::types::FormatProfile;
use vela_core::url::SafeHttpUrl;
use vela_core::StreamKind;

#[test]
fn parses_segment_template_with_timeline_and_selects_profile_tracks() {
    let base = SafeHttpUrl::parse("https://cdn.example.com/dash/stream.mpd").unwrap();
    let mpd = r#"<?xml version="1.0" encoding="utf-8"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT6S">
  <Period>
    <AdaptationSet mimeType="video/mp4" contentType="video">
      <SegmentTemplate timescale="1000" initialization="v/$RepresentationID$/init.mp4" media="v/$RepresentationID$/seg_$Number%04d$_$$.m4s" startNumber="1">
        <SegmentTimeline>
          <S t="0" d="2000" r="2"/>
        </SegmentTimeline>
      </SegmentTemplate>
      <Representation id="h264_1080" bandwidth="3000000" width="1920" height="1080" codecs="avc1.640028"/>
      <Representation id="vp9_2160" bandwidth="8000000" width="3840" height="2160" codecs="vp9"/>
    </AdaptationSet>
    <AdaptationSet mimeType="audio/mp4" contentType="audio">
      <SegmentTemplate timescale="1000" initialization="a/$RepresentationID$/init.mp4" media="a/$RepresentationID$/seg_$Time$.m4s">
        <SegmentTimeline>
          <S t="0" d="3000" r="1"/>
        </SegmentTimeline>
      </SegmentTemplate>
      <Representation id="aac_128" bandwidth="128000" codecs="mp4a.40.2"/>
      <Representation id="opus_160" bandwidth="160000" codecs="opus"/>
    </AdaptationSet>
  </Period>
</MPD>"#;

    let manifest = parse_dash_manifest(&base, mpd.as_bytes()).expect("parse mpd");

    let mp4_sel = manifest
        .select_tracks(FormatProfile::Mp4Universal)
        .expect("select mp4");
    let v_mp4 = mp4_sel.video.expect("video track");
    assert_eq!(v_mp4.kind, StreamKind::Video);
    assert_eq!(v_mp4.codecs.as_deref(), Some("avc1.640028"));
    assert_eq!(
        v_mp4.playlist.init_segment.as_ref().unwrap().url.as_str(),
        "https://cdn.example.com/dash/v/h264_1080/init.mp4"
    );
    assert_eq!(v_mp4.playlist.segments.len(), 3);
    assert_eq!(
        v_mp4.playlist.segments[0].url.as_str(),
        "https://cdn.example.com/dash/v/h264_1080/seg_0001_$.m4s"
    );
    assert_eq!(
        v_mp4.playlist.segments[2].url.as_str(),
        "https://cdn.example.com/dash/v/h264_1080/seg_0003_$.m4s"
    );
    let a_mp4 = mp4_sel.audio.expect("audio track");
    assert_eq!(a_mp4.codecs.as_deref(), Some("mp4a.40.2"));
    assert_eq!(a_mp4.playlist.segments.len(), 2);
    assert_eq!(
        a_mp4.playlist.segments[1].url.as_str(),
        "https://cdn.example.com/dash/a/aac_128/seg_3000.m4s"
    );

    let mkv_sel = manifest
        .select_tracks(FormatProfile::MkvOriginal)
        .expect("select mkv");
    assert_eq!(mkv_sel.video.unwrap().codecs.as_deref(), Some("vp9"));
    assert_eq!(mkv_sel.audio.unwrap().codecs.as_deref(), Some("opus"));

    let m4a_sel = manifest
        .select_tracks(FormatProfile::AudioM4a)
        .expect("select m4a");
    assert!(m4a_sel.video.is_none());
    assert_eq!(m4a_sel.audio.unwrap().codecs.as_deref(), Some("mp4a.40.2"));
    assert!(m4a_sel.audio_copy_ok);

    let mp3_sel = manifest
        .select_tracks(FormatProfile::AudioMp3)
        .expect("select mp3");
    assert!(mp3_sel.video.is_none());
    assert_eq!(mp3_sel.audio.unwrap().codecs.as_deref(), Some("opus"));
    assert!(!mp3_sel.audio_copy_ok);
}

#[test]
fn parses_duration_template_segment_list_and_segment_base_with_nested_base_urls() {
    let base = SafeHttpUrl::parse("https://cdn.example.com/vod/manifest.mpd").unwrap();
    let mpd = r#"<?xml version="1.0" encoding="utf-8"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT8S">
  <BaseURL>https://media.example.com/assets/</BaseURL>
  <Period>
    <AdaptationSet mimeType="video/mp4" contentType="video">
      <Representation id="v1" bandwidth="2000000" width="1280" height="720" codecs="avc1.4d401f">
        <SegmentTemplate timescale="1000" duration="4000" startNumber="5" initialization="init_$RepresentationID$.mp4" media="chunk_$Number$.m4s"/>
      </Representation>
    </AdaptationSet>
    <AdaptationSet mimeType="audio/mp4" contentType="audio">
      <Representation id="a1" bandwidth="128000" codecs="mp4a.40.2">
        <BaseURL>audio/</BaseURL>
        <SegmentList timescale="1000" duration="4000">
          <Initialization sourceURL="a_init.mp4" range="0-511"/>
          <SegmentURL media="part.m4s" mediaRange="512-1535"/>
          <SegmentURL media="part.m4s" mediaRange="1536-2559"/>
        </SegmentList>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;

    let manifest = parse_dash_manifest(&base, mpd.as_bytes()).expect("parse mpd");
    let sel = manifest.select_tracks(FormatProfile::Mp4Universal).unwrap();

    let v = sel.video.unwrap();
    assert_eq!(v.playlist.segments.len(), 2);
    assert_eq!(
        v.playlist.segments[0].url.as_str(),
        "https://media.example.com/assets/chunk_5.m4s"
    );
    assert_eq!(
        v.playlist.segments[1].url.as_str(),
        "https://media.example.com/assets/chunk_6.m4s"
    );

    let a = sel.audio.unwrap();
    assert_eq!(
        a.playlist.init_segment.as_ref().unwrap().url.as_str(),
        "https://media.example.com/assets/audio/a_init.mp4"
    );
    assert_eq!(
        a.playlist
            .init_segment
            .as_ref()
            .unwrap()
            .byte_range
            .unwrap()
            .length,
        512
    );
    assert_eq!(a.playlist.segments[0].byte_range.unwrap().offset, 512);
    assert_eq!(a.playlist.segments[0].byte_range.unwrap().length, 1024);
    assert_eq!(a.playlist.segments[1].byte_range.unwrap().offset, 1536);

    let base_mpd = r#"<?xml version="1.0" encoding="utf-8"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT5S">
  <Period>
    <AdaptationSet mimeType="video/mp4" contentType="video">
      <Representation id="single" bandwidth="1000000" codecs="avc1.42E01E">
        <BaseURL>single.mp4</BaseURL>
        <SegmentBase indexRange="0-99"/>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;
    let parsed_base = parse_dash_manifest(&base, base_mpd.as_bytes()).unwrap();
    let sel_base = parsed_base
        .select_tracks(FormatProfile::Mp4Universal)
        .unwrap();
    assert_eq!(
        sel_base.video.unwrap().playlist.segments[0].url.as_str(),
        "https://cdn.example.com/vod/single.mp4"
    );
}

#[test]
fn rejects_xxe_unsafe_urls_and_content_protection_drm_in_dash() {
    let base = SafeHttpUrl::parse("https://cdn.example.com/dash/stream.mpd").unwrap();

    let xxe = br#"<?xml version="1.0"?><!DOCTYPE foo><MPD/>"#;
    assert!(matches!(
        parse_dash_manifest(&base, xxe),
        Err(CoreError::ManifestSecurityViolation(_))
    ));

    let unsafe_url_mpd = r#"<?xml version="1.0"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT4S">
  <Period>
    <AdaptationSet mimeType="video/mp4" contentType="video">
      <Representation id="v" bandwidth="1000" codecs="avc1">
        <BaseURL>file:///C:/Windows/win.ini</BaseURL>
        <SegmentBase/>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;
    assert!(matches!(
        parse_dash_manifest(&base, unsafe_url_mpd.as_bytes()),
        Err(CoreError::ManifestSecurityViolation(_))
    ));

    let drm_mpd = r#"<?xml version="1.0"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT4S">
  <Period>
    <AdaptationSet mimeType="video/mp4" contentType="video">
      <ContentProtection schemeIdUri="urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed"/>
      <Representation id="v" bandwidth="1000" codecs="avc1">
        <BaseURL>v.mp4</BaseURL>
        <SegmentBase/>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;
    assert!(matches!(
        parse_dash_manifest(&base, drm_mpd.as_bytes()),
        Err(CoreError::DrmProtected(_))
    ));
}
