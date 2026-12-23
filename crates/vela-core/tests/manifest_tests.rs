use vela_core::error::CoreError;
use vela_core::manifest::{parse_hls_manifest, KeyMethod, ValidatedManifest};
use vela_core::url::SafeHttpUrl;

#[test]
fn pairs_audio_rendition_even_when_codecs_attribute_is_missing() {
    let base = SafeHttpUrl::parse("https://cdn.example.com/v1/master.m3u8").unwrap();
    let m3u8 = "\
#EXTM3U
#EXT-X-VERSION:4
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud0\",NAME=\"English\",DEFAULT=YES,URI=\"audio/en.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=4500000,RESOLUTION=1920x1080,AUDIO=\"aud0\"
video/1080p.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=1500000,RESOLUTION=1280x720
video/720p.m3u8
";

    let parsed = parse_hls_manifest(&base, m3u8.as_bytes()).unwrap();
    let ValidatedManifest::Master(master) = parsed else {
        panic!("expected master playlist");
    };

    assert_eq!(master.variants.len(), 2);
    let v1080 = &master.variants[0];
    assert_eq!(
        v1080.url.as_str(),
        "https://cdn.example.com/v1/video/1080p.m3u8"
    );
    assert!(v1080.codecs.is_none());
    assert!(v1080.needs_separate_audio);
    assert_eq!(
        v1080.paired_audio.as_ref().unwrap().url.as_str(),
        "https://cdn.example.com/v1/audio/en.m3u8"
    );

    // Even when AUDIO attribute is omitted on variant, master has AUDIO rendition with URI
    let v720 = &master.variants[1];
    assert!(v720.needs_separate_audio);
    assert_eq!(
        v720.paired_audio.as_ref().unwrap().url.as_str(),
        "https://cdn.example.com/v1/audio/en.m3u8"
    );
}

#[test]
fn parses_media_playlist_with_map_byterange_discontinuity_and_aes128_keys() {
    let base = SafeHttpUrl::parse("https://cdn.example.com/hd/media.m3u8").unwrap();
    let m3u8 = "\
#EXTM3U
#EXT-X-VERSION:7
#EXT-X-TARGETDURATION:6
#EXT-X-MEDIA-SEQUENCE:10
#EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"720@0\"
#EXT-X-KEY:METHOD=AES-128,URI=\"keys/k1.bin\",IV=0x0000000000000000000000000000000A
#EXTINF:4.0,
#EXT-X-BYTERANGE:1024@720
seg0.m4s
#EXTINF:4.0,
#EXT-X-BYTERANGE:2048
seg0.m4s
#EXT-X-DISCONTINUITY
#EXT-X-KEY:METHOD=AES-128,URI=\"keys/k2.bin\"
#EXTINF:4.0,
seg2.m4s
#EXT-X-KEY:METHOD=NONE
#EXTINF:4.0,
seg3.m4s
#EXT-X-ENDLIST
";

    let parsed = parse_hls_manifest(&base, m3u8.as_bytes()).unwrap();
    let ValidatedManifest::Media(media) = parsed else {
        panic!("expected media playlist");
    };

    assert!(media.has_discontinuity);
    assert!(media.is_vod_ended);
    assert_eq!(media.media_sequence, 10);
    let init = media.init_segment.as_ref().unwrap();
    assert_eq!(init.url.as_str(), "https://cdn.example.com/hd/init.mp4");
    assert_eq!(init.byte_range.unwrap().length, 720);
    assert_eq!(init.byte_range.unwrap().offset, 0);

    assert_eq!(media.segments.len(), 4);

    // seg 0: explicit IV and explicit byte range
    let s0 = &media.segments[0];
    assert_eq!(s0.byte_range.unwrap().offset, 720);
    assert_eq!(s0.byte_range.unwrap().length, 1024);
    let k0 = s0.key.as_ref().unwrap();
    assert_eq!(k0.method, KeyMethod::Aes128);
    assert_eq!(k0.uri.as_str(), "https://cdn.example.com/hd/keys/k1.bin");
    assert_eq!(k0.iv, 10u128.to_be_bytes());

    // seg 1: inherited key, implicit byte range offset = 720 + 1024 = 1744
    let s1 = &media.segments[1];
    assert_eq!(s1.byte_range.unwrap().offset, 1744);
    assert_eq!(s1.byte_range.unwrap().length, 2048);
    assert_eq!(
        s1.key.as_ref().unwrap().uri.as_str(),
        "https://cdn.example.com/hd/keys/k1.bin"
    );

    // seg 2: discontinuity + key k2 with implicit IV = media_sequence(10) + 2 = 12
    let s2 = &media.segments[2];
    assert!(s2.discontinuity);
    let k2 = s2.key.as_ref().unwrap();
    assert_eq!(k2.uri.as_str(), "https://cdn.example.com/hd/keys/k2.bin");
    assert_eq!(k2.iv, 12u128.to_be_bytes());

    // seg 3: METHOD=NONE clears key
    assert!(media.segments[3].key.is_none());
}

#[test]
fn rejects_xxe_and_dangerous_uri_schemes_in_manifests() {
    let base = SafeHttpUrl::parse("https://cdn.example.com/list.m3u8").unwrap();
    let payloads = [
        "#EXTM3U\n<!DOCTYPE foo>\n#EXTINF:4.0,\nseg.ts\n",
        "#EXTM3U\n<!ENTITY xxe SYSTEM \"file:///etc/passwd\">\n#EXTINF:4.0,\nseg.ts\n",
        "#EXTM3U\n#EXTINF:4.0,\nfile:///C:/secret/seg.ts\n",
        "#EXTM3U\n#EXTINF:4.0,\nconcat:a.ts|b.ts\n",
        "#EXTM3U\n#EXTINF:4.0,\npipe:0\n",
        "#EXTM3U\n#EXTINF:4.0,\nfd:3\n",
        "#EXTM3U\n#EXTINF:4.0,\nftp://example.com/a.ts\n",
        "#EXTM3U\n#EXTINF:4.0,\ndata:text/plain,abc\n",
        "#EXTM3U\n#EXTINF:4.0,\nC:\\Windows\\seg.ts\n",
        "#EXTM3U\n#EXTINF:4.0,\n\\\\server\\share\\seg.ts\n",
    ];

    for payload in payloads {
        let err = parse_hls_manifest(&base, payload.as_bytes()).unwrap_err();
        assert!(
            matches!(
                err,
                CoreError::ManifestSecurityViolation(_) | CoreError::UnsafeScheme(_)
            ),
            "expected security error for payload {payload:?}, got {err:?}"
        );
    }
}

#[test]
fn detects_and_rejects_drm_in_media_and_session_keys() {
    let base = SafeHttpUrl::parse("https://cdn.example.com/list.m3u8").unwrap();
    let drm_manifests = [
        "#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://key\"\n#EXTINF:4.0,\nseg.ts\n",
        "#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES-CTR,KEYFORMAT=\"urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed\",URI=\"data:text/plain;base64,AAAA\"\n#EXTINF:4.0,\nseg.ts\n",
        "#EXTM3U\n#EXT-X-SESSION-KEY:METHOD=SAMPLE-AES,KEYFORMAT=\"com.apple.streamingkeydelivery\",URI=\"skd://fairplay\"\n#EXT-X-STREAM-INF:BANDWIDTH=1000\nv.m3u8\n",
        "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,KEYFORMAT=\"urn:uuid:9a04f079-9840-4286-ab92-e65be0885f95\",URI=\"https://cdn.example.com/k\"\n#EXTINF:4.0,\nseg.ts\n",
    ];

    for payload in drm_manifests {
        let err = parse_hls_manifest(&base, payload.as_bytes()).unwrap_err();
        assert!(
            matches!(err, CoreError::DrmProtected(_)),
            "expected DrmProtected for payload {payload:?}, got {err:?}"
        );
    }
}

#[test]
fn parses_hls_manifest_with_utf8_bom_and_leading_blank_lines() {
    let master_base = SafeHttpUrl::parse("https://cdn.example.com/hls/master.m3u8").unwrap();
    let master_payload = "\u{feff}\r\n\n  \n#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1920x1080\nvideo/1080p.m3u8\n";
    let parsed_master = parse_hls_manifest(&master_base, master_payload.as_bytes()).unwrap();
    let ValidatedManifest::Master(master) = parsed_master else {
        panic!("expected master playlist");
    };
    assert_eq!(master.variants.len(), 1);
    assert_eq!(
        master.variants[0].url.as_str(),
        "https://cdn.example.com/hls/video/1080p.m3u8"
    );

    let media_base = SafeHttpUrl::parse("https://cdn.example.com/hls/video/1080p.m3u8").unwrap();
    let media_payload =
        "\n\n\u{feff}#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:4.0,\nseg0.ts\n#EXT-X-ENDLIST\n";
    let parsed_media = parse_hls_manifest(&media_base, media_payload.as_bytes()).unwrap();
    let ValidatedManifest::Media(media) = parsed_media else {
        panic!("expected media playlist");
    };
    assert_eq!(media.segments.len(), 1);
    assert_eq!(
        media.segments[0].url.as_str(),
        "https://cdn.example.com/hls/video/seg0.ts"
    );
}

#[test]
fn respects_explicit_default_audio_and_allows_language_preference() {
    let base = SafeHttpUrl::parse("https://cdn.example.com/v1/master.m3u8").unwrap();
    let m3u8 = "\
#EXTM3U
#EXT-X-VERSION:4
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud0\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,URI=\"audio/en.m3u8\"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud0\",NAME=\"Turkish\",LANGUAGE=\"tr\",DEFAULT=NO,URI=\"audio/tr.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=4500000,RESOLUTION=1920x1080,AUDIO=\"aud0\"
video/1080p.m3u8
";

    let parsed = parse_hls_manifest(&base, m3u8.as_bytes()).unwrap();
    let ValidatedManifest::Master(master) = parsed else {
        panic!("expected master playlist");
    };
    let paired = master.variants[0].paired_audio.as_ref().unwrap();
    assert_eq!(paired.language.as_deref(), Some("en"));
    assert_eq!(
        paired.url.as_str(),
        "https://cdn.example.com/v1/audio/en.m3u8"
    );

    let parsed_tr =
        vela_core::manifest::parse_hls_manifest_with_prefs(&base, m3u8.as_bytes(), &["tr"])
            .unwrap();
    let ValidatedManifest::Master(tr_master) = parsed_tr else {
        panic!("expected master playlist");
    };
    assert_eq!(
        tr_master.variants[0]
            .paired_audio
            .as_ref()
            .unwrap()
            .language
            .as_deref(),
        Some("tr")
    );

    let parsed_custom =
        vela_core::manifest::parse_hls_manifest_with_prefs(&base, m3u8.as_bytes(), &["en"])
            .unwrap();
    let ValidatedManifest::Master(custom) = parsed_custom else {
        panic!("expected master playlist");
    };
    assert_eq!(
        custom.variants[0]
            .paired_audio
            .as_ref()
            .unwrap()
            .language
            .as_deref(),
        Some("en")
    );
}
