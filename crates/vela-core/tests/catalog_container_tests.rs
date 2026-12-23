use vela_core::manifest::{parse_dash_manifest, parse_hls_manifest, ValidatedManifest};
use vela_core::media_catalog::ResolvedCatalog;
use vela_core::media_types::SelectedStreamPlan;
use vela_core::tracks::{MediaPreferences, MediaSelection, SubtitleDeliveryMode};
use vela_core::types::{FormatProfile, OutputContainer};
use vela_core::url::SafeHttpUrl;

const SAMPLE_MULTI_CODEC_MPD: &str = r#"<?xml version="1.0"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT10S">
  <Period>
    <AdaptationSet contentType="video" mimeType="video/webm">
      <Representation id="v2160_vp9" bandwidth="12000000" width="3840" height="2160" codecs="vp09.00.51.08">
        <BaseURL>v2160_vp9.webm</BaseURL>
      </Representation>
      <Representation id="v1080_vp9" bandwidth="6000000" width="1920" height="1080" codecs="vp09.00.40.08">
        <BaseURL>v1080_vp9.webm</BaseURL>
      </Representation>
    </AdaptationSet>
    <AdaptationSet contentType="video" mimeType="video/mp4">
      <Representation id="v1080_h264" bandwidth="4000000" width="1920" height="1080" codecs="avc1.640028">
        <BaseURL>v1080_h264.mp4</BaseURL>
      </Representation>
    </AdaptationSet>
    <AdaptationSet contentType="audio" mimeType="audio/mp4" lang="en">
      <Role schemeIdUri="urn:mpeg:dash:role:2011" value="main"/>
      <Representation id="a_en_aac" bandwidth="128000" codecs="mp4a.40.2">
        <BaseURL>a_en.m4a</BaseURL>
      </Representation>
    </AdaptationSet>
    <AdaptationSet contentType="audio" mimeType="audio/webm" lang="tr">
      <Role schemeIdUri="urn:mpeg:dash:role:2011" value="dub"/>
      <Representation id="a_tr_opus" bandwidth="160000" codecs="opus">
        <BaseURL>a_tr.webm</BaseURL>
      </Representation>
    </AdaptationSet>
    <AdaptationSet contentType="text" mimeType="text/vtt" lang="tr">
      <Label>Türkçe</Label>
      <Representation id="s_tr" bandwidth="1000">
        <BaseURL>tr.vtt</BaseURL>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;

#[test]
fn inline_dash_catalog_preserves_raw_xml_and_selected_tracks() {
    let base = SafeHttpUrl::parse("https://cdn.example.com/video/manifest.mpd").unwrap();
    let manifest = parse_dash_manifest(&base, SAMPLE_MULTI_CODEC_MPD.as_bytes()).unwrap();
    let catalog = ResolvedCatalog::DashManifest {
        url: base.clone(),
        manifest,
        raw_xml: Some(SAMPLE_MULTI_CODEC_MPD.to_string()),
        headers: vec![("Referer".to_string(), "https://player.example/".to_string())],
        title: "Inline DASH".to_string(),
    };
    let prefs = MediaPreferences::default();
    let selection = MediaSelection {
        format_profile: FormatProfile::Mp4Universal,
        quality_id: Some("dash_v:v1080_h264".to_string()),
        audio_track_id: Some("dash_a:a_tr_opus".to_string()),
        subtitle_ids: vec!["dash_s:s_tr".to_string()],
        subtitle_delivery: SubtitleDeliveryMode::Both,
    };

    let media = catalog.build_resolved_media(&selection, &prefs).unwrap();
    assert_eq!(media.subtitles.len(), 1);
    assert_eq!(media.subtitles[0].language(), "tr");
    match media.plan {
        SelectedStreamPlan::InlineDashManifest {
            base_url,
            raw_xml,
            headers,
            format_profile,
            video_track_id,
            audio_track_id,
        } => {
            assert_eq!(base_url, base);
            assert_eq!(raw_xml, SAMPLE_MULTI_CODEC_MPD);
            assert_eq!(headers.len(), 1);
            assert_eq!(format_profile, FormatProfile::Mp4Universal);
            assert_eq!(video_track_id.as_deref(), Some("v1080_h264"));
            assert_eq!(audio_track_id.as_deref(), Some("a_tr_opus"));
        }
        other => panic!("expected InlineDashManifest, got {other:?}"),
    }
}

#[test]
fn dash_catalog_selects_mkv_for_incompatible_codecs_and_prefers_h264_per_height() {
    let base = SafeHttpUrl::parse("https://cdn.example.com/video/manifest.mpd").unwrap();
    let manifest = parse_dash_manifest(&base, SAMPLE_MULTI_CODEC_MPD.as_bytes()).unwrap();
    let catalog = ResolvedCatalog::DashManifest {
        url: base,
        manifest,
        raw_xml: None,
        headers: Vec::new(),
        title: "Dash Codec".to_string(),
    };
    let prefs = MediaPreferences::default();

    let opts = catalog.options(FormatProfile::Mp4Universal);
    let q1080 = opts
        .qualities
        .iter()
        .find(|q| q.height == 1080)
        .expect("1080p option");
    assert_eq!(q1080.id, "dash_v:v1080_h264");
    assert!(!q1080.requires_mkv);

    let q2160 = opts
        .qualities
        .iter()
        .find(|q| q.height == 2160)
        .expect("2160p option");
    assert!(q2160.requires_mkv);

    // 4K VP9 video + AAC audio under Mp4Universal -> MKV
    let vp9_media = catalog
        .build_resolved_media(
            &MediaSelection {
                format_profile: FormatProfile::Mp4Universal,
                quality_id: Some("dash_v:v2160_vp9".to_string()),
                audio_track_id: Some("dash_a:a_en_aac".to_string()),
                subtitle_ids: Vec::new(),
                subtitle_delivery: SubtitleDeliveryMode::Embed,
            },
            &prefs,
        )
        .unwrap();
    assert_eq!(vp9_media.container, OutputContainer::Mkv);

    // H.264 1080p + Opus audio under Mp4Universal -> MKV
    let opus_media = catalog
        .build_resolved_media(
            &MediaSelection {
                format_profile: FormatProfile::Mp4Universal,
                quality_id: Some("dash_v:v1080_h264".to_string()),
                audio_track_id: Some("dash_a:a_tr_opus".to_string()),
                subtitle_ids: Vec::new(),
                subtitle_delivery: SubtitleDeliveryMode::Embed,
            },
            &prefs,
        )
        .unwrap();
    assert_eq!(opus_media.container, OutputContainer::Mkv);

    // H.264 1080p + AAC audio under Mp4Universal -> MP4
    let mp4_media = catalog
        .build_resolved_media(
            &MediaSelection {
                format_profile: FormatProfile::Mp4Universal,
                quality_id: Some("dash_v:v1080_h264".to_string()),
                audio_track_id: Some("dash_a:a_en_aac".to_string()),
                subtitle_ids: Vec::new(),
                subtitle_delivery: SubtitleDeliveryMode::Embed,
            },
            &prefs,
        )
        .unwrap();
    assert_eq!(mp4_media.container, OutputContainer::Mp4);

    // H.264 1080p + AAC audio under MkvOriginal -> MKV
    let mkv_media = catalog
        .build_resolved_media(
            &MediaSelection {
                format_profile: FormatProfile::MkvOriginal,
                quality_id: Some("dash_v:v1080_h264".to_string()),
                audio_track_id: Some("dash_a:a_en_aac".to_string()),
                subtitle_ids: Vec::new(),
                subtitle_delivery: SubtitleDeliveryMode::Embed,
            },
            &prefs,
        )
        .unwrap();
    assert_eq!(mkv_media.container, OutputContainer::Mkv);
}

#[test]
fn hls_catalog_selects_mkv_for_hevc_or_non_aac_audio_and_prefers_h264() {
    let base = SafeHttpUrl::parse("https://cdn.example.com/hls/master.m3u8").unwrap();
    let m3u8 = "\
#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=8000000,RESOLUTION=3840x2160,CODECS=\"hvc1.1.6.L150.90,mp4a.40.2\"
2160_hevc.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=5000000,RESOLUTION=1920x1080,CODECS=\"hev1.1.6.L120.90,mp4a.40.2\"
1080_hevc.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=4000000,RESOLUTION=1920x1080,CODECS=\"avc1.640028,mp4a.40.2\"
1080_h264.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1280x720,CODECS=\"avc1.4d401f,ac-3\"
720_ac3.m3u8
";
    let ValidatedManifest::Master(master) = parse_hls_manifest(&base, m3u8.as_bytes()).unwrap()
    else {
        panic!("expected HLS master playlist");
    };
    let catalog = ResolvedCatalog::HlsMaster {
        url: base,
        master,
        headers: Vec::new(),
        title: "HLS Codec".to_string(),
    };
    let prefs = MediaPreferences::default();

    let opts = catalog.options(FormatProfile::Mp4Universal);
    let q1080 = opts
        .qualities
        .iter()
        .find(|q| q.height == 1080)
        .expect("1080p option");
    assert_eq!(q1080.codec.as_deref(), Some("H.264"));
    assert!(!q1080.requires_mkv);

    let q2160 = opts
        .qualities
        .iter()
        .find(|q| q.height == 2160)
        .expect("2160p option");
    assert!(q2160.requires_mkv);

    let hevc_media = catalog
        .build_resolved_media(
            &MediaSelection {
                format_profile: FormatProfile::Mp4Universal,
                quality_id: Some("h:2160".to_string()),
                audio_track_id: None,
                subtitle_ids: Vec::new(),
                subtitle_delivery: SubtitleDeliveryMode::Embed,
            },
            &prefs,
        )
        .unwrap();
    assert_eq!(hevc_media.container, OutputContainer::Mkv);

    let h264_media = catalog
        .build_resolved_media(
            &MediaSelection {
                format_profile: FormatProfile::Mp4Universal,
                quality_id: Some("h:1080".to_string()),
                audio_track_id: None,
                subtitle_ids: Vec::new(),
                subtitle_delivery: SubtitleDeliveryMode::Embed,
            },
            &prefs,
        )
        .unwrap();
    assert_eq!(h264_media.container, OutputContainer::Mp4);

    let ac3_media = catalog
        .build_resolved_media(
            &MediaSelection {
                format_profile: FormatProfile::Mp4Universal,
                quality_id: Some("h:720".to_string()),
                audio_track_id: None,
                subtitle_ids: Vec::new(),
                subtitle_delivery: SubtitleDeliveryMode::Embed,
            },
            &prefs,
        )
        .unwrap();
    assert_eq!(ac3_media.container, OutputContainer::Mkv);
}
