use vela_core::bridge::{
    analyze_candidates, build_bridge_scoped_headers, is_sensitive_host, is_sensitive_url,
    sanitize_bridge_headers, validate_enqueue_input, BridgeAction, BridgeCandidateInput,
    BridgeEnqueueInput, CandidateKind, ChromeExtensionId,
};
use vela_core::error::CoreError;
use vela_core::url::SafeHttpUrl;

#[test]
fn chrome_extension_id_validates_strictly_32_chars_a_to_p() {
    let valid = ChromeExtensionId::parse("  abcdefghijklmnopponmlkjihgfedcba  ").unwrap();
    assert_eq!(valid.as_str(), "abcdefghijklmnopponmlkjihgfedcba");
    assert_eq!(
        valid.allowed_origin(),
        "chrome-extension://abcdefghijklmnopponmlkjihgfedcba/"
    );

    let invalid = [
        "",
        "abcdefghijklmnopponmlkjihgfedcb",
        "abcdefghijklmnopponmlkjihgfedcbaa",
        "ABCDEFGHIJKLMNOPPONMLKJIHGFEDCBA",
        "abcdefghijklmnopponmlkjihgfedcb0",
        "abcdefghijklmnopponmlkjihgfedcbq",
        "abcdefghijklmnopponmlkjihgfedcb-",
        "abcdefghijklmnopponmlkjihgfed\ncb",
    ];
    for raw in invalid {
        assert!(
            ChromeExtensionId::parse(raw).is_err(),
            "expected invalid extension id for {raw:?}"
        );
    }
}

#[test]
fn bridge_headers_sanitize_and_isolate_auth_and_cookies_by_origin() {
    let raw = vec![
        (
            "Referer".to_string(),
            "https://player.example.com/".to_string(),
        ),
        (
            "Origin".to_string(),
            "https://player.example.com".to_string(),
        ),
        ("Authorization".to_string(), "Bearer secret".to_string()),
        ("Cookie".to_string(), "sid=abc".to_string()),
        ("User-Agent".to_string(), "Mozilla/5.0".to_string()),
        (":authority".to_string(), "evil.com".to_string()),
        ("Host".to_string(), "evil.com".to_string()),
        ("Content-Length".to_string(), "999".to_string()),
        ("Sec-Fetch-Site".to_string(), "same-origin".to_string()),
        ("X-Bad\r\nHeader".to_string(), "val".to_string()),
        ("X-Token".to_string(), "bad\nval".to_string()),
        ("X-Custom-Media".to_string(), "ok-1".to_string()),
    ];

    let sanitized = sanitize_bridge_headers(&raw);
    let names: Vec<&str> = sanitized.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "Authorization",
            "Cookie",
            "Origin",
            "Referer",
            "User-Agent",
            "X-Custom-Media",
        ]
    );

    let same = SafeHttpUrl::parse("https://cdn.example.com/v1/master.m3u8").unwrap();
    let foreign = SafeHttpUrl::parse("https://other-cdn.example.net/seg/1.ts").unwrap();
    let other_port = SafeHttpUrl::parse("https://cdn.example.com:8443/seg/1.ts").unwrap();
    let downgraded = SafeHttpUrl::parse("http://cdn.example.com/seg/1.ts").unwrap();

    let scoped = build_bridge_scoped_headers(&same, &sanitized);
    let same_headers = scoped.headers_for(&same);
    assert!(same_headers.iter().any(|(k, _)| k == "Authorization"));
    assert!(same_headers.iter().any(|(k, _)| k == "Cookie"));

    for target in [&foreign, &other_port, &downgraded] {
        let h = scoped.headers_for(target);
        assert!(
            !h.iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("authorization")
                    || k.eq_ignore_ascii_case("cookie")),
            "leaked credentials to {target}"
        );
        assert!(h.iter().any(|(k, _)| k == "Referer"));
    }
}

#[test]
fn privacy_filter_blocks_sensitive_domains_and_allows_media_sites() {
    let blocked_hosts = [
        "accounts.google.com",
        "mail.google.com",
        "outlook.live.com",
        "outlook.office365.com",
        "login.microsoftonline.com",
        "login.example.com",
        "auth.example.org",
        "sso.corp.net",
        "isbank.com.tr",
        "garantibbva.com.tr",
        "mybank.com",
        "turkiye.gov.tr",
        "giris.turkiye.gov.tr",
        "paypal.com",
        "checkout.stripe.com",
    ];
    for host in blocked_hosts {
        assert!(is_sensitive_host(host), "expected blocked host: {host}");
    }

    let blocked_urls = [
        "https://mail.google.com/mail/u/0/#inbox",
        "https://giris.turkiye.gov.tr/Giris/gir",
        "https://checkout.stripe.com/c/pay/cs_test",
        "chrome://settings",
        "edge://extensions",
        "file:///C:/Users/halil/secret.mp4",
    ];
    for url in blocked_urls {
        assert!(is_sensitive_url(url), "expected blocked url: {url}");
    }

    let allowed_urls = [
        "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
        "https://vimeo.com/123456",
        "https://player.vimeo.com/video/123456",
        "https://www.twitch.tv/videos/98765",
        "https://id.twitch.tv/videos/98765",
        "https://id.wikipedia.org/wiki/Video",
        "https://softbank.jp/video/demo",
        "https://soundbank.example.com/audio.mp3",
        "https://cdn.example.com/media/master.m3u8",
        "https://media.site.org/watch/episode-1",
    ];
    for url in allowed_urls {
        assert!(!is_sensitive_url(url), "expected allowed url: {url}");
    }
}

#[test]
fn analyzes_blob_and_fake_extension_manifests_with_base_url_and_scoring() {
    let hls_master = "\
#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"TR\",DEFAULT=YES,URI=\"audio/tr.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=1800000,RESOLUTION=1280x720,AUDIO=\"aud\"
video/720p.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=4800000,RESOLUTION=1920x1080,AUDIO=\"aud\"
video/1080p.m3u8
";
    let dash_mpd = r#"<MPD type="static" mediaPresentationDuration="PT30S">
  <Period>
    <AdaptationSet contentType="video" mimeType="video/mp4" codecs="avc1.64001f" width="1280" height="720">
      <Representation id="v1" bandwidth="2500000">
        <BaseURL>seg/video.mp4</BaseURL>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;

    let candidates = analyze_candidates(&[
        BridgeCandidateInput {
            url: "https://cdn.example.com/seg_0001.ts".to_string(),
            base_url: None,
            page_url: Some("https://watch.example.com/v/1".to_string()),
            title: None,
            kind: None,
            mime_type: Some("video/mp2t".to_string()),
            headers: vec![],
            manifest_body: None,
            eme_encrypted: false,
            capture_seq: 0,
        },
        BridgeCandidateInput {
            url: "https://cdn.example.com/movie.mp4".to_string(),
            base_url: None,
            page_url: Some("https://watch.example.com/v/1".to_string()),
            title: Some("Direct Clip".to_string()),
            kind: Some(CandidateKind::DirectVideo),
            mime_type: Some("video/mp4".to_string()),
            headers: vec![],
            manifest_body: None,
            eme_encrypted: false,
            capture_seq: 0,
        },
        BridgeCandidateInput {
            url: "https://cdn.example.com/assets/poster.jpg".to_string(),
            base_url: Some("https://cdn.example.com/dash/manifest.mpd".to_string()),
            page_url: Some("https://watch.example.com/v/1".to_string()),
            title: Some("Fake JPG DASH".to_string()),
            kind: None,
            mime_type: Some("image/jpeg".to_string()),
            headers: vec![],
            manifest_body: Some(dash_mpd.to_string()),
            eme_encrypted: false,
            capture_seq: 0,
        },
        BridgeCandidateInput {
            url: "blob:https://watch.example.com/abc-123".to_string(),
            base_url: Some("https://cdn.example.com/hls/v2/master.m3u8".to_string()),
            page_url: Some("https://watch.example.com/v/1".to_string()),
            title: Some("Blob HLS Master".to_string()),
            kind: None,
            mime_type: None,
            headers: vec![(
                "Referer".to_string(),
                "https://watch.example.com/".to_string(),
            )],
            manifest_body: Some(hls_master.to_string()),
            eme_encrypted: false,
            capture_seq: 0,
        },
        BridgeCandidateInput {
            url: "blob:https://watch.example.com/no-body".to_string(),
            base_url: Some("https://cdn.example.com/x.m3u8".to_string()),
            page_url: Some("https://watch.example.com/v/1".to_string()),
            title: None,
            kind: None,
            mime_type: None,
            headers: vec![],
            manifest_body: None,
            eme_encrypted: false,
            capture_seq: 0,
        },
        BridgeCandidateInput {
            url: "https://mail.google.com/attachment/video.mp4".to_string(),
            base_url: None,
            page_url: Some("https://mail.google.com/mail/u/0/".to_string()),
            title: Some("Private Mail".to_string()),
            kind: None,
            mime_type: Some("video/mp4".to_string()),
            headers: vec![],
            manifest_body: None,
            eme_encrypted: false,
            capture_seq: 0,
        },
    ]);

    assert_eq!(candidates.len(), 3);
    assert_eq!(candidates[0].kind, CandidateKind::HlsMaster);
    assert!(candidates[0].has_inline_manifest);
    assert_eq!(candidates[0].resolution_label.as_deref(), Some("1080p"));
    assert_eq!(
        candidates[0].resolved_base_url.as_deref(),
        Some("https://cdn.example.com/hls/v2/master.m3u8")
    );
    assert_eq!(candidates[1].kind, CandidateKind::DashMpd);
    assert!(candidates[1].has_inline_manifest);
    assert_eq!(candidates[2].kind, CandidateKind::DirectVideo);
}

#[test]
fn detects_all_drm_variants_and_rejects_xxe_in_inline_manifests() {
    let base = Some("https://cdn.example.com/live/stream.m3u8".to_string());
    let drm_bodies = [
        "#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"k.key\"\n#EXTINF:4.0,\ns.ts\n",
        "#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES-CTR,KEYFORMAT=\"urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed\",URI=\"data:text/plain,AA\"\n#EXTINF:4.0,\ns.ts\n",
        "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,KEYFORMAT=\"urn:uuid:9a04f079-9840-4286-ab92-e65be0885f95\",URI=\"https://cdn.example.com/k\"\n#EXTINF:4.0,\ns.ts\n",
        "#EXTM3U\n#EXT-X-SESSION-KEY:METHOD=SAMPLE-AES,KEYFORMAT=\"com.apple.streamingkeydelivery\",URI=\"skd://fairplay\"\n#EXT-X-STREAM-INF:BANDWIDTH=1000\nv.m3u8\n",
        r#"<MPD type="static"><Period><AdaptationSet contentType="video"><ContentProtection schemeIdUri="urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed"/><Representation id="1" bandwidth="1000"><BaseURL>v.mp4</BaseURL></Representation></AdaptationSet></Period></MPD>"#,
    ];

    for (idx, body) in drm_bodies.iter().enumerate() {
        let out = analyze_candidates(&[BridgeCandidateInput {
            url: format!("https://cdn.example.com/item_{idx}.txt"),
            base_url: base.clone(),
            page_url: Some("https://video.example.com/".to_string()),
            title: Some(format!("DRM {idx}")),
            kind: None,
            mime_type: Some("text/plain".to_string()),
            headers: vec![],
            manifest_body: Some((*body).to_string()),
            eme_encrypted: false,
            capture_seq: 0,
        }]);
        assert_eq!(
            out.len(),
            1,
            "expected DRM item {idx} to remain visible with DRM flag"
        );
        assert!(out[0].is_drm, "expected is_drm=true for case {idx}");
        assert!(out[0].drm_reason.is_some());
    }

    let eme_only = analyze_candidates(&[BridgeCandidateInput {
        url: "https://cdn.example.com/video.mp4".to_string(),
        base_url: None,
        page_url: Some("https://video.example.com/".to_string()),
        title: Some("EME Video".to_string()),
        kind: Some(CandidateKind::DirectVideo),
        mime_type: Some("video/mp4".to_string()),
        headers: vec![],
        manifest_body: None,
        eme_encrypted: true,
        capture_seq: 0,
    }]);
    assert_eq!(eme_only.len(), 1);
    assert!(eme_only[0].is_drm);

    let xxe_enqueue = validate_enqueue_input(BridgeEnqueueInput {
        source_url: "https://cdn.example.com/data.txt",
        base_url: base.as_deref(),
        page_url: Some("https://video.example.com/"),
        title: Some("XXE Test"),
        headers: &[],
        manifest_body: Some("#EXTM3U\n<!DOCTYPE evil>\n#EXTINF:4.0,\nseg.ts\n"),
        eme_encrypted: false,
        action: BridgeAction::Download,
        subtitles: &[],
        request_id: None,
    });
    assert!(matches!(
        xxe_enqueue,
        Err(CoreError::ManifestSecurityViolation(_))
    ));

    let file_scheme_enqueue = validate_enqueue_input(BridgeEnqueueInput {
        source_url: "https://cdn.example.com/data.txt",
        base_url: base.as_deref(),
        page_url: Some("https://video.example.com/"),
        title: Some("File Scheme Test"),
        headers: &[],
        manifest_body: Some("#EXTM3U\n#EXTINF:4.0,\nfile:///C:/secret.ts\n"),
        eme_encrypted: false,
        action: BridgeAction::Download,
        subtitles: &[],
        request_id: None,
    });
    assert!(matches!(
        file_scheme_enqueue,
        Err(CoreError::ManifestSecurityViolation(_))
    ));
}

#[test]
fn sanitize_bridge_headers_drops_range_and_conditional_headers() {
    let raw = vec![
        ("Range".to_string(), "bytes=0-1023".to_string()),
        ("If-Range".to_string(), "\"etag-1\"".to_string()),
        ("If-None-Match".to_string(), "\"etag-1\"".to_string()),
        (
            "If-Modified-Since".to_string(),
            "Wed, 21 Oct 2015 07:28:00 GMT".to_string(),
        ),
        (
            "If-Unmodified-Since".to_string(),
            "Wed, 21 Oct 2015 07:28:00 GMT".to_string(),
        ),
        ("If-Match".to_string(), "\"etag-1\"".to_string()),
        ("Referer".to_string(), "https://player.test/".to_string()),
    ];

    let sanitized = sanitize_bridge_headers(&raw);
    assert_eq!(
        sanitized,
        vec![("Referer".to_string(), "https://player.test/".to_string())]
    );
}
