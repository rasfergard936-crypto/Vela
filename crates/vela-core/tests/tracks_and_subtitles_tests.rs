use std::collections::HashMap;

use vela_core::manifest::{parse_dash_manifest, parse_hls_manifest, ValidatedManifest};
use vela_core::media_catalog::ResolvedCatalog;
use vela_core::media_types::{RawFormat, RawMediaInfo, RawSubtitle, SelectedStreamPlan};
use vela_core::subtitle::{merge_webvtt_segments, ttml_to_srt, webvtt_to_srt};
use vela_core::tracks::{
    classify_ytdlp_audio_role, normalize_lang_code, to_iso639_2, AudioLanguagePreference,
    AudioTrackRole, MediaPreferences, SubtitleDeliveryMode,
};
use vela_core::types::{FormatProfile, OutputContainer};
use vela_core::url::SafeHttpUrl;

fn sample_ytdlp_raw() -> RawMediaInfo {
    let mut subtitles = HashMap::new();
    subtitles.insert(
        "tr".to_string(),
        vec![RawSubtitle {
            ext: Some("vtt".to_string()),
            url: Some("https://cdn.example.com/subs/tr.vtt".to_string()),
            name: Some("Turkish".to_string()),
        }],
    );
    let mut automatic_captions = HashMap::new();
    automatic_captions.insert(
        "en".to_string(),
        vec![RawSubtitle {
            ext: Some("vtt".to_string()),
            url: Some("https://cdn.example.com/subs/en.auto.vtt".to_string()),
            name: Some("English (auto)".to_string()),
        }],
    );
    RawMediaInfo {
        title: Some("Multi Audio Demo".to_string()),
        webpage_url: Some("https://www.youtube.com/watch?v=demo123".to_string()),
        duration: Some(120.0),
        thumbnail: None,
        url: None,
        protocol: None,
        ext: None,
        vcodec: None,
        acodec: None,
        language: Some("en".to_string()),
        has_drm: None,
        _has_drm: None,
        http_headers: HashMap::new(),
        formats: vec![
            RawFormat {
                format_id: "313".to_string(),
                url: Some("https://cdn.example.com/v2160.webm".to_string()),
                manifest_url: None,
                protocol: Some("https".to_string()),
                ext: Some("webm".to_string()),
                vcodec: Some("vp09.00.51.08".to_string()),
                acodec: Some("none".to_string()),
                width: Some(3840),
                height: Some(2160),
                fps: Some(60.0),
                tbr: Some(12000.0),
                abr: None,
                filesize: Some(50_000_000),
                filesize_approx: None,
                language: None,
                language_preference: None,
                format_note: Some("2160p60".to_string()),
                audio_channels: None,
                dynamic_range: None,
                has_drm: None,
                http_headers: HashMap::new(),
            },
            RawFormat {
                format_id: "137".to_string(),
                url: Some("https://cdn.example.com/v1080.mp4".to_string()),
                manifest_url: None,
                protocol: Some("https".to_string()),
                ext: Some("mp4".to_string()),
                vcodec: Some("avc1.640028".to_string()),
                acodec: Some("none".to_string()),
                width: Some(1920),
                height: Some(1080),
                fps: Some(30.0),
                tbr: Some(4500.0),
                abr: None,
                filesize: Some(15_000_000),
                filesize_approx: None,
                language: None,
                language_preference: None,
                format_note: Some("1080p".to_string()),
                audio_channels: None,
                dynamic_range: None,
                has_drm: None,
                http_headers: HashMap::new(),
            },
            RawFormat {
                format_id: "140-0".to_string(),
                url: Some("https://cdn.example.com/a_tr_autodub.m4a".to_string()),
                manifest_url: None,
                protocol: Some("https".to_string()),
                ext: Some("m4a".to_string()),
                vcodec: Some("none".to_string()),
                acodec: Some("mp4a.40.2".to_string()),
                width: None,
                height: None,
                fps: None,
                tbr: Some(192.0),
                abr: Some(192.0),
                filesize: Some(2_000_000),
                filesize_approx: None,
                language: Some("tr".to_string()),
                language_preference: Some(-1),
                format_note: Some("Turkish, dubbed-auto".to_string()),
                audio_channels: Some(2),
                dynamic_range: None,
                has_drm: None,
                http_headers: HashMap::new(),
            },
            RawFormat {
                format_id: "140-1".to_string(),
                url: Some("https://cdn.example.com/a_en_orig.m4a".to_string()),
                manifest_url: None,
                protocol: Some("https".to_string()),
                ext: Some("m4a".to_string()),
                vcodec: Some("none".to_string()),
                acodec: Some("mp4a.40.2".to_string()),
                width: None,
                height: None,
                fps: None,
                tbr: Some(128.0),
                abr: Some(128.0),
                filesize: Some(1_500_000),
                filesize_approx: None,
                language: Some("en".to_string()),
                language_preference: Some(10),
                format_note: Some("English original (default)".to_string()),
                audio_channels: Some(2),
                dynamic_range: None,
                has_drm: None,
                http_headers: HashMap::new(),
            },
        ],
        requested_formats: Vec::new(),
        subtitles,
        automatic_captions,
    }
}

#[test]
fn lang_normalization_iso_and_role_classification() {
    assert_eq!(normalize_lang_code("en-US"), "en");
    assert_eq!(normalize_lang_code("tur"), "tr");
    assert_eq!(to_iso639_2("tr"), "tur");
    assert_eq!(to_iso639_2("en-orig"), "eng");
    assert_eq!(to_iso639_2("xx"), "und");

    assert_eq!(
        classify_ytdlp_audio_role(
            Some("tr"),
            Some("en"),
            Some(-1),
            Some("dubbed-auto"),
            "140-0"
        ),
        AudioTrackRole::AutoDub
    );
    assert_eq!(
        classify_ytdlp_audio_role(Some("en"), Some("en"), Some(10), Some("original"), "140-1"),
        AudioTrackRole::Original
    );
    assert_eq!(
        classify_ytdlp_audio_role(Some("de"), Some("en"), None, Some("German"), "140-2"),
        AudioTrackRole::Dub
    );
}

#[test]
fn ytdlp_catalog_prefers_original_audio_and_allows_4k_mkv_and_subs() {
    let raw = sample_ytdlp_raw();
    let src = SafeHttpUrl::parse("https://www.youtube.com/watch?v=demo123").unwrap();
    let cat = ResolvedCatalog::Ytdlp {
        raw: Box::new(raw),
        source_url: Some(src),
    };
    let opts = cat.options(FormatProfile::Mp4Universal);
    assert_eq!(opts.qualities.len(), 2);
    assert_eq!(opts.qualities[0].height, 2160);
    assert!(opts.qualities[0].requires_mkv);
    assert_eq!(opts.qualities[1].height, 1080);
    assert!(!opts.qualities[1].requires_mkv);
    assert_eq!(opts.audio_tracks.len(), 2);
    assert_eq!(opts.audio_tracks[0].language.as_deref(), Some("en"));
    assert_eq!(opts.audio_tracks[0].role, AudioTrackRole::Original);
    assert_eq!(opts.audio_tracks[1].language.as_deref(), Some("tr"));
    assert_eq!(opts.audio_tracks[1].role, AudioTrackRole::AutoDub);
    assert_eq!(opts.subtitles.len(), 2);

    let prefs = MediaPreferences {
        audio_preference: AudioLanguagePreference::Original,
        default_subtitle_lang: Some("tr".to_string()),
        subtitle_delivery: SubtitleDeliveryMode::Both,
    };
    let mut sel = cat.default_selection(FormatProfile::Mp4Universal, &prefs);
    assert_eq!(sel.audio_track_id.as_deref(), Some("en:original"));
    assert_eq!(sel.subtitle_ids, vec!["sub:m:tr"]);

    sel.quality_id = Some("h:2160".to_string());
    let media = cat.build_resolved_media(&sel, &prefs).unwrap();
    assert_eq!(media.container, OutputContainer::Mkv);
    assert_eq!(media.quality_label, "2160p");
    assert_eq!(media.subtitles.len(), 1);
    assert_eq!(media.subtitles[0].iso639_2(), "tur");
    match media.plan {
        SelectedStreamPlan::DirectSeparate {
            video_url,
            audio_url,
            ..
        } => {
            assert!(video_url.as_str().contains("v2160.webm"));
            assert!(audio_url.unwrap().as_str().contains("a_en_orig.m4a"));
        }
        other => panic!("unexpected plan: {other:?}"),
    }
}

#[test]
fn hls_and_dash_catalogs_expose_audio_and_subtitles() {
    let base = SafeHttpUrl::parse("https://cdn.example.com/hls/master.m3u8").unwrap();
    let m3u8 = "\
#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,URI=\"en.m3u8\"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"Turkish Dub\",LANGUAGE=\"tr\",DEFAULT=NO,URI=\"tr.m3u8\"
#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"s\",NAME=\"Turkish\",LANGUAGE=\"tr\",DEFAULT=NO,FORCED=NO,URI=\"tr_sub.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=4000000,RESOLUTION=1920x1080,CODECS=\"avc1.640028,mp4a.40.2\",AUDIO=\"a\",SUBTITLES=\"s\"
1080.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=2000000,RESOLUTION=1280x720,CODECS=\"avc1.4d401f,mp4a.40.2\",AUDIO=\"a\",SUBTITLES=\"s\"
720.m3u8
";
    let ValidatedManifest::Master(master) = parse_hls_manifest(&base, m3u8.as_bytes()).unwrap()
    else {
        panic!("expected master");
    };
    assert_eq!(master.subtitle_renditions.len(), 1);
    let hls_cat = ResolvedCatalog::HlsMaster {
        url: base,
        master,
        headers: Vec::new(),
        title: "Demo".to_string(),
    };
    let hls_opts = hls_cat.options(FormatProfile::Mp4Universal);
    assert_eq!(hls_opts.qualities.len(), 2);
    assert_eq!(hls_opts.audio_tracks.len(), 2);
    assert_eq!(hls_opts.subtitles.len(), 1);

    let dash_base = SafeHttpUrl::parse("https://cdn.example.com/dash/m.mpd").unwrap();
    let mpd = r#"<?xml version="1.0"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT10S">
  <Period>
    <AdaptationSet contentType="video" mimeType="video/mp4">
      <Representation id="v1080" bandwidth="3000000" width="1920" height="1080" codecs="avc1.640028">
        <BaseURL>v1080.mp4</BaseURL>
      </Representation>
    </AdaptationSet>
    <AdaptationSet contentType="audio" mimeType="audio/mp4" lang="en">
      <Role schemeIdUri="urn:mpeg:dash:role:2011" value="main"/>
      <Representation id="a_en" bandwidth="128000" codecs="mp4a.40.2"><BaseURL>a_en.m4a</BaseURL></Representation>
    </AdaptationSet>
    <AdaptationSet contentType="audio" mimeType="audio/mp4" lang="tr">
      <Role schemeIdUri="urn:mpeg:dash:role:2011" value="dub"/>
      <Representation id="a_tr" bandwidth="192000" codecs="mp4a.40.2"><BaseURL>a_tr.m4a</BaseURL></Representation>
    </AdaptationSet>
    <AdaptationSet contentType="text" mimeType="text/vtt" lang="tr">
      <Label>Türkçe</Label>
      <Representation id="s_tr" bandwidth="1000"><BaseURL>tr.vtt</BaseURL></Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;
    let dash = parse_dash_manifest(&dash_base, mpd.as_bytes()).unwrap();
    let sel = dash.select_tracks(FormatProfile::Mp4Universal).unwrap();
    assert_eq!(sel.audio.unwrap().id, "a_en");

    let dash_cat = ResolvedCatalog::DashManifest {
        url: dash_base,
        manifest: dash,
        raw_xml: None,
        headers: Vec::new(),
        title: "Dash".to_string(),
    };
    let d_opts = dash_cat.options(FormatProfile::Mp4Universal);
    assert_eq!(d_opts.audio_tracks.len(), 2);
    assert_eq!(d_opts.subtitles.len(), 1);
}

#[test]
fn subtitle_merge_and_conversions_produce_clean_srt() {
    let seg1 = "WEBVTT\nX-TIMESTAMP-MAP=MPEGTS:0,LOCAL:00:00.000\n\n00:00.500 --> 00:02.000 align:start\n<c>Merhaba</c> dünya\n";
    let seg2 = "WEBVTT\n\n00:00.500 --> 00:02.000\nMerhaba dünya\n\n00:02.100 --> 00:04.000\nİkinci <00:02.500>satır\n";
    let merged = merge_webvtt_segments(&[seg1, seg2]);
    let srt = webvtt_to_srt(&merged);
    assert!(srt.contains("1\n00:00:00,500 --> 00:00:02,000\nMerhaba dünya\n"));
    assert!(srt.contains("2\n00:00:02,100 --> 00:00:04,000\nİkinci satır\n"));
    assert_eq!(srt.matches("Merhaba dünya").count(), 1);

    let ttml = r#"<tt><body><div><p begin="00:00:01.200" end="00:00:03.400">Satır 1<br/>Satır &amp; 2</p></div></body></tt>"#;
    let ttml_srt = ttml_to_srt(ttml);
    assert_eq!(
        ttml_srt,
        "1\n00:00:01,200 --> 00:00:03,400\nSatır 1\nSatır & 2\n"
    );
}

#[test]
fn single_source_direct_switches_cleanly_between_audio_and_video() {
    use vela_core::media_types::ResolvedMedia;
    use vela_core::path::SanitizedFilename;
    use vela_core::tracks::MediaSelection;
    use vela_core::types::EngineKind;

    let url = SafeHttpUrl::parse("https://cdn.example.com/clip.mp4").unwrap();
    let base_media = ResolvedMedia {
        title: "Clip".to_string(),
        sanitized_title: SanitizedFilename::from_raw("Clip"),
        duration_secs: None,
        thumbnail_url: None,
        summary: "Doğrudan · MP4 · HTTPS".to_string(),
        engine_kind: EngineKind::NativeDirect,
        container: OutputContainer::Mp4,
        format_profile: FormatProfile::Mp4Universal,
        audio_copy_ok: false,
        quality_label: "En İyi".to_string(),
        audio_meta: None,
        subtitles: Vec::new(),
        subtitle_delivery: SubtitleDeliveryMode::Embed,
        plan: SelectedStreamPlan::DirectSeparate {
            video_url: url.clone(),
            audio_url: None,
            video_headers: Vec::new(),
            audio_headers: Vec::new(),
            expected_video_bytes: None,
            expected_audio_bytes: None,
        },
    };
    let cat = ResolvedCatalog::SingleSource {
        media: Box::new(base_media),
        direct_url: Some(url.clone()),
        headers: vec![("Referer".to_string(), "https://example.com/".to_string())],
    };
    let prefs = MediaPreferences::default();

    let to_audio = cat
        .build_resolved_media(
            &MediaSelection {
                format_profile: FormatProfile::AudioM4a,
                quality_id: None,
                audio_track_id: None,
                subtitle_ids: Vec::new(),
                subtitle_delivery: SubtitleDeliveryMode::Embed,
            },
            &prefs,
        )
        .unwrap();
    assert_eq!(to_audio.container, OutputContainer::M4a);
    assert_eq!(to_audio.quality_label, "Ses");
    assert!(matches!(
        to_audio.plan,
        SelectedStreamPlan::AudioOnlyDirect {
            source_is_aac: false,
            ..
        }
    ));

    let back_to_video = cat
        .build_resolved_media(
            &MediaSelection {
                format_profile: FormatProfile::Mp4Universal,
                quality_id: None,
                audio_track_id: None,
                subtitle_ids: Vec::new(),
                subtitle_delivery: SubtitleDeliveryMode::Embed,
            },
            &prefs,
        )
        .unwrap();
    assert_eq!(back_to_video.container, OutputContainer::Mp4);
    assert!(matches!(
        back_to_video.plan,
        SelectedStreamPlan::DirectSeparate {
            audio_url: None,
            ..
        }
    ));
}

#[test]
fn ttml_to_srt_parses_millisecond_suffix_and_avoids_double_unescape() {
    let ttml = r#"<tt><body><div><p begin="500ms" end="1500ms">A &amp;lt; B &amp; C</p></div></body></tt>"#;
    let srt = vela_core::subtitle::ttml_to_srt(ttml);
    assert!(srt.contains("00:00:00,500 --> 00:00:01,500"), "got: {srt}");
    assert!(srt.contains("A &lt; B & C"), "got: {srt}");
}
