use vela_core::bridge::{
    is_hls_subtitle_segment_url, validate_bridge_subtitles, validate_enqueue_input,
    validate_single_bridge_subtitle, BridgeAction, BridgeEnqueueInput, BridgeRequest,
    BridgeSubtitleInput, MAX_BRIDGE_SUBTITLES, MAX_SUBTITLE_LABEL_CHARS, MAX_SUBTITLE_URL_BYTES,
};
use vela_core::error::CoreError;
use vela_core::manifest::{parse_hls_manifest, ValidatedManifest};
use vela_core::media_catalog::{ExternalSubtitleSource, ResolvedCatalog};
use vela_core::media_types::{ResolvedMedia, SelectedStreamPlan};
use vela_core::path::SanitizedFilename;
use vela_core::subtitle::SubtitleSourcePlan;
use vela_core::tracks::{MediaPreferences, SubtitleDeliveryMode};
use vela_core::types::{EngineKind, FormatProfile, OutputContainer};
use vela_core::url::SafeHttpUrl;

fn sub_input(url: &str, lang: Option<&str>, label: Option<&str>) -> BridgeSubtitleInput {
    BridgeSubtitleInput {
        url: url.to_string(),
        lang: lang.map(str::to_string),
        label: label.map(str::to_string),
        format: None,
        headers: Vec::new(),
        is_forced: false,
    }
}

#[test]
fn rejects_unsafe_schemes_sensitive_hosts_and_oversized_urls() {
    for bad in [
        "file:///C:/subs/tr.vtt",
        "data:text/vtt;base64,V0VCVlRU",
        "concat:a.vtt|b.vtt",
        "javascript:alert(1)",
    ] {
        let res = validate_single_bridge_subtitle(&sub_input(bad, Some("tr"), Some("Türkçe")));
        assert!(res.is_err(), "expected error for {bad}");
    }

    for sensitive in [
        "https://accounts.google.com/sub.vtt",
        "https://mail.google.com/a.srt",
    ] {
        let res =
            validate_single_bridge_subtitle(&sub_input(sensitive, Some("tr"), Some("Türkçe")));
        assert!(
            matches!(res, Err(CoreError::ManifestSecurityViolation(_))),
            "expected ManifestSecurityViolation for {sensitive}, got {res:?}"
        );
    }

    let long_url = format!(
        "https://cdn.example.com/subs/{}.vtt",
        "a".repeat(MAX_SUBTITLE_URL_BYTES)
    );
    let res = validate_single_bridge_subtitle(&sub_input(&long_url, Some("tr"), None));
    assert!(matches!(res, Err(CoreError::InvalidUrl(_))));
}

#[test]
fn filters_hls_subtitle_segment_urls_and_keeps_real_sidecars() {
    for seg in [
        "https://cdn.example.com/hls/seg_001.vtt",
        "https://cdn.example.com/hls/segment-12.vtt",
        "https://cdn.example.com/hls/chunk004.vtt",
        "https://cdn.example.com/hls/00001.vtt",
        "https://cdn.example.com/hls/0.vtt",
        "https://cdn.example.com/hls/42.vtt",
    ] {
        let url = SafeHttpUrl::parse(seg).unwrap();
        assert!(
            is_hls_subtitle_segment_url(&url),
            "expected segment match for {seg}"
        );
        assert!(validate_single_bridge_subtitle(&sub_input(seg, Some("en"), None)).is_err());
    }

    for valid in [
        "https://sub.wyzie.ru/c/19548321.vtt",
        "https://cdn.example.com/subs/tr.vtt",
        "https://cdn.example.com/subs/better-call-saul-s05e01-tr.vtt",
        "https://cdn.example.com/subs/1234.srt",
        "https://api.example.com/subtitle?id=99&lang=tr",
    ] {
        let url = SafeHttpUrl::parse(valid).unwrap();
        assert!(
            !is_hls_subtitle_segment_url(&url),
            "expected non-segment for {valid}"
        );
        assert!(validate_single_bridge_subtitle(&sub_input(valid, Some("tr"), None)).is_ok());
    }
}

#[test]
fn enforces_caps_deduplicates_sanitizes_headers_and_clamps_label() {
    let mut raw = Vec::new();
    raw.push(sub_input("file:///C:/bad.vtt", Some("tr"), None));
    raw.push(sub_input(
        "https://cdn.example.com/hls/seg_001.vtt",
        Some("en"),
        None,
    ));
    for i in 0..30 {
        raw.push(BridgeSubtitleInput {
            url: format!("https://cdn.example.com/subs/track_{i}.vtt"),
            lang: Some("en".to_string()),
            label: Some(format!("Track {i}")),
            format: None,
            headers: vec![
                ("Range".to_string(), "bytes=0-100".to_string()),
                ("Host".to_string(), "evil.example".to_string()),
                ("Sec-Fetch-Site".to_string(), "cross-site".to_string()),
                (
                    "Referer".to_string(),
                    "https://player.example.com/".to_string(),
                ),
                (
                    "Origin".to_string(),
                    "https://player.example.com".to_string(),
                ),
                ("User-Agent".to_string(), "Mozilla/5.0".to_string()),
            ],
            is_forced: false,
        });
    }
    raw.push(sub_input(
        "https://cdn.example.com/subs/track_0.vtt",
        Some("tr"),
        Some("Duplicate"),
    ));

    let validated = validate_bridge_subtitles(&raw);
    assert_eq!(validated.len(), MAX_BRIDGE_SUBTITLES);
    assert_eq!(
        validated[0].url.as_str(),
        "https://cdn.example.com/subs/track_0.vtt"
    );
    let hdr_names: Vec<&str> = validated[0]
        .headers
        .iter()
        .map(|(k, _)| k.as_str())
        .collect();
    assert!(hdr_names.contains(&"Referer"));
    assert!(hdr_names.contains(&"Origin"));
    assert!(hdr_names.contains(&"User-Agent"));
    assert!(!hdr_names.contains(&"Range"));
    assert!(!hdr_names.contains(&"Host"));
    assert!(!hdr_names.contains(&"Sec-Fetch-Site"));

    let noisy_label = format!("ab\u{0007}\n{}", "x".repeat(200));
    let clamped = validate_single_bridge_subtitle(&sub_input(
        "https://cdn.example.com/subs/long.vtt",
        None,
        Some(&noisy_label),
    ))
    .unwrap();
    assert!(clamped.label.chars().count() <= MAX_SUBTITLE_LABEL_CHARS);
    assert!(!clamped.label.chars().any(char::is_control));
}

#[test]
fn normalizes_language_iso639_2_label_forced_and_format() {
    let tr = validate_single_bridge_subtitle(&sub_input(
        "https://cdn.example.com/subs/tr.vtt",
        Some("tr-TR"),
        None,
    ))
    .unwrap();
    assert_eq!(tr.language, "tr");
    assert_eq!(tr.iso639_2, "tur");
    assert_eq!(tr.label, "Türkçe");
    assert_eq!(tr.format, "vtt");

    let forced_en = validate_single_bridge_subtitle(&BridgeSubtitleInput {
        url: "https://cdn.example.com/subs/en.srt".to_string(),
        lang: Some("eng".to_string()),
        label: None,
        format: None,
        headers: Vec::new(),
        is_forced: true,
    })
    .unwrap();
    assert_eq!(forced_en.language, "en");
    assert_eq!(forced_en.iso639_2, "eng");
    assert_eq!(forced_en.label, "İngilizce (Zorunlu)");
    assert_eq!(forced_en.format, "srt");

    let inferred = validate_single_bridge_subtitle(&sub_input(
        "https://cdn.example.com/subs/file.ttml",
        None,
        Some("Turkish"),
    ))
    .unwrap();
    assert_eq!(inferred.language, "tr");
    assert_eq!(inferred.iso639_2, "tur");
    assert_eq!(inferred.label, "Türkçe");
    assert_eq!(inferred.format, "ttml");

    let unknown = validate_single_bridge_subtitle(&sub_input(
        "https://api.example.com/subtitle?id=7",
        None,
        None,
    ))
    .unwrap();
    assert_eq!(unknown.language, "und");
    assert_eq!(unknown.iso639_2, "und");
    assert_eq!(unknown.label, "Bilinmeyen");
    assert_eq!(unknown.format, "vtt");
}

#[test]
fn enqueue_media_json_is_backward_compatible_and_filters_invalid_subtitles() {
    let legacy_json = r#"{
        "op": "enqueue_media",
        "source_url": "https://cdn.example.com/index.m3u8"
    }"#;
    let legacy: BridgeRequest = serde_json::from_str(legacy_json).unwrap();
    match legacy {
        BridgeRequest::EnqueueMedia { subtitles, .. } => assert!(subtitles.is_empty()),
        other => panic!("unexpected variant: {other:?}"),
    }

    let modern_json = r#"{
        "op": "enqueue_media",
        "source_url": "https://cdn.example.com/index.m3u8",
        "subtitles": [
            { "url": "https://cdn.example.com/subs/tr.vtt", "lang": "tr" },
            { "url": "file:///C:/secret.vtt", "lang": "en" },
            { "url": "https://accounts.google.com/s.vtt", "lang": "de" },
            { "url": "https://cdn.example.com/hls/seg_002.vtt", "lang": "fr" }
        ]
    }"#;
    let modern: BridgeRequest = serde_json::from_str(modern_json).unwrap();
    match modern {
        BridgeRequest::EnqueueMedia {
            source_url,
            subtitles,
            action,
            ..
        } => {
            let validated = validate_enqueue_input(BridgeEnqueueInput {
                source_url: &source_url,
                base_url: None,
                page_url: None,
                title: Some("Test"),
                headers: &[],
                manifest_body: None,
                eme_encrypted: false,
                action,
                subtitles: &subtitles,
                request_id: None,
            })
            .unwrap();
            assert_eq!(validated.subtitles.len(), 1);
            assert_eq!(
                validated.subtitles[0].url.as_str(),
                "https://cdn.example.com/subs/tr.vtt"
            );
            assert_eq!(action, BridgeAction::Preview);
        }
        other => panic!("unexpected variant: {other:?}"),
    }
}

#[test]
fn external_subtitles_decorator_wires_single_source_and_dedups_hls_master() {
    let base = SafeHttpUrl::parse("https://cdn.example.com/hls/index_287.m3u8").unwrap();
    let media_body = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:10\n#EXTINF:4.0,\n0.jpg\n#EXT-X-ENDLIST\n";
    let single = ResolvedCatalog::SingleSource {
        media: Box::new(ResolvedMedia {
            title: "Better Call Saul".to_string(),
            sanitized_title: SanitizedFilename::from_raw("Better Call Saul"),
            duration_secs: Some(4.0),
            thumbnail_url: None,
            summary: "Tarayıcı HLS · MP4 (1 parça)".to_string(),
            engine_kind: EngineKind::NativeHls,
            container: OutputContainer::Mp4,
            format_profile: FormatProfile::Mp4Universal,
            audio_copy_ok: false,
            quality_label: "En İyi".to_string(),
            audio_meta: None,
            subtitles: Vec::new(),
            subtitle_delivery: SubtitleDeliveryMode::Embed,
            plan: SelectedStreamPlan::InlineHlsMedia {
                base_url: base.clone(),
                raw_manifest: media_body.to_string(),
                headers: Vec::new(),
            },
        }),
        direct_url: None,
        headers: Vec::new(),
    };

    let noop = single.clone().with_external_subtitles(Vec::new());
    assert!(!matches!(
        noop,
        ResolvedCatalog::WithExternalSubtitles { .. }
    ));

    let ext_tr = ExternalSubtitleSource::from(
        validate_single_bridge_subtitle(&BridgeSubtitleInput {
            url: "https://sub.example.com/bcs-tr.vtt".to_string(),
            lang: Some("tr".to_string()),
            label: Some("Türkçe".to_string()),
            format: None,
            headers: vec![(
                "Referer".to_string(),
                "https://embed.example.com/".to_string(),
            )],
            is_forced: false,
        })
        .unwrap(),
    );
    let ext_en = ExternalSubtitleSource::from(
        validate_single_bridge_subtitle(&sub_input(
            "https://sub.example.com/bcs-en.vtt",
            Some("en"),
            Some("English"),
        ))
        .unwrap(),
    );

    let wrapped = single.with_external_subtitles(vec![ext_tr.clone(), ext_en]);
    let opts = wrapped.options(FormatProfile::Mp4Universal);
    assert_eq!(opts.subtitles.len(), 2);
    assert_eq!(opts.subtitles[0].id, "ext_sub:0");
    assert_eq!(opts.subtitles[1].id, "ext_sub:1");

    let prefs = MediaPreferences {
        default_subtitle_lang: Some("tr".to_string()),
        subtitle_delivery: SubtitleDeliveryMode::Sidecar,
        ..Default::default()
    };
    let sel = wrapped.default_selection(FormatProfile::Mp4Universal, &prefs);
    assert_eq!(sel.subtitle_ids, vec!["ext_sub:0".to_string()]);
    assert_eq!(sel.subtitle_delivery, SubtitleDeliveryMode::Sidecar);

    let resolved = wrapped.build_resolved_media(&sel, &prefs).unwrap();
    assert_eq!(resolved.subtitle_delivery, SubtitleDeliveryMode::Sidecar);
    assert!(resolved.summary.contains("+1 Altyazı"));
    assert_eq!(resolved.subtitles.len(), 1);
    match &resolved.subtitles[0] {
        SubtitleSourcePlan::DirectUrl {
            url,
            headers,
            ext,
            language,
            iso639_2,
            label,
        } => {
            assert_eq!(url.as_str(), "https://sub.example.com/bcs-tr.vtt");
            assert_eq!(headers.len(), 1);
            assert_eq!(ext, "vtt");
            assert_eq!(language, "tr");
            assert_eq!(iso639_2, "tur");
            assert_eq!(label, "Türkçe");
        }
        other => panic!("expected DirectUrl, got {other:?}"),
    }

    let master_url = SafeHttpUrl::parse("https://cdn.example.com/master.m3u8").unwrap();
    let master_body = concat!(
        "#EXTM3U\n",
        "#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"Türkçe\",LANGUAGE=\"tr\",URI=\"https://sub.example.com/hls-tr.m3u8\"\n",
        "#EXT-X-STREAM-INF:BANDWIDTH=2000000,RESOLUTION=1280x720,CODECS=\"avc1.4d401f,mp4a.40.2\",SUBTITLES=\"subs\"\n",
        "720.m3u8\n"
    );
    let ValidatedManifest::Master(master) =
        parse_hls_manifest(&master_url, master_body.as_bytes()).unwrap()
    else {
        panic!("expected master playlist");
    };
    let hls_cat = ResolvedCatalog::HlsMaster {
        url: master_url,
        master,
        headers: Vec::new(),
        title: "Master".to_string(),
    };
    let dup_hls = ExternalSubtitleSource::from(
        validate_single_bridge_subtitle(&sub_input(
            "https://sub.example.com/hls-tr.m3u8",
            Some("tr"),
            None,
        ))
        .unwrap(),
    );
    let wrapped_hls = hls_cat.with_external_subtitles(vec![dup_hls, ext_tr]);
    let hls_opts = wrapped_hls.options(FormatProfile::Mp4Universal);
    assert_eq!(hls_opts.subtitles.len(), 2);
    assert_eq!(hls_opts.subtitles[0].id, "hls_s:0");
    assert!(hls_opts.subtitles[1].id.starts_with("ext_sub:"));

    let mut both_sel =
        wrapped_hls.default_selection(FormatProfile::Mp4Universal, &MediaPreferences::default());
    both_sel.subtitle_ids = vec![
        hls_opts.subtitles[0].id.clone(),
        hls_opts.subtitles[1].id.clone(),
    ];
    let both_media = wrapped_hls
        .build_resolved_media(&both_sel, &MediaPreferences::default())
        .unwrap();
    assert_eq!(both_media.subtitles.len(), 2);
    assert!(matches!(
        both_media.subtitles[0],
        SubtitleSourcePlan::HlsPlaylist { .. }
    ));
    assert!(matches!(
        both_media.subtitles[1],
        SubtitleSourcePlan::DirectUrl { .. }
    ));
    assert!(both_media.summary.contains("+2 Altyazı"));
}
