use vela_core::bridge::{
    canonical_enqueue_payload, redact_sensitive_log_text, redact_url_for_log, redact_urls_in_text,
    validate_enqueue_input, validate_request_id, BridgeAction, BridgeEnqueueInput, BridgeRequest,
    BridgeSubtitleInput,
};

#[test]
fn validate_request_id_accepts_valid_trims_empty_and_rejects_malformed() {
    assert_eq!(validate_request_id(None).unwrap(), None);
    assert_eq!(validate_request_id(Some("   ")).unwrap(), None);
    assert_eq!(
        validate_request_id(Some("  req_1234-ab.cd  ")).unwrap(),
        Some("req_1234-ab.cd".to_string())
    );
    assert!(validate_request_id(Some("bad id with spaces")).is_err());
    assert!(validate_request_id(Some("bad/slash")).is_err());
    let too_long = "a".repeat(129);
    assert!(validate_request_id(Some(&too_long)).is_err());
}

#[test]
fn legacy_enqueue_media_json_without_request_id_deserializes_cleanly() {
    let raw = r#"{
        "op": "enqueue_media",
        "source_url": "https://cdn.example.com/v.mp4",
        "action": "download"
    }"#;
    let parsed: BridgeRequest = serde_json::from_str(raw).expect("legacy json");
    match parsed {
        BridgeRequest::EnqueueMedia {
            source_url,
            request_id,
            action,
            ..
        } => {
            assert_eq!(source_url, "https://cdn.example.com/v.mp4");
            assert_eq!(request_id, None);
            assert_eq!(action, BridgeAction::Download);
        }
        other => panic!("unexpected variant: {other:?}"),
    }
}

#[test]
fn canonical_enqueue_payload_is_order_independent_for_subtitles_and_distinguishes_changes() {
    let sub_a = BridgeSubtitleInput {
        url: "https://sub.example.com/a.vtt".to_string(),
        lang: Some("en".to_string()),
        label: None,
        format: None,
        headers: vec![],
        is_forced: false,
    };
    let sub_b = BridgeSubtitleInput {
        url: "https://sub.example.com/b.vtt".to_string(),
        lang: Some("tr".to_string()),
        label: None,
        format: None,
        headers: vec![],
        is_forced: false,
    };

    let subs_ab = [sub_a.clone(), sub_b.clone()];
    let subs_ba = [sub_b, sub_a];
    let v1 = validate_enqueue_input(BridgeEnqueueInput {
        source_url: "https://cdn.example.com/master.m3u8",
        base_url: None,
        page_url: Some("https://watch.example.com/1"),
        title: Some("Clip"),
        headers: &[],
        manifest_body: None,
        eme_encrypted: false,
        action: BridgeAction::Download,
        subtitles: &subs_ab,
        request_id: Some("req-1"),
    })
    .unwrap();
    let v2 = validate_enqueue_input(BridgeEnqueueInput {
        source_url: "https://cdn.example.com/master.m3u8",
        base_url: None,
        page_url: Some("https://watch.example.com/1"),
        title: Some("Clip"),
        headers: &[],
        manifest_body: None,
        eme_encrypted: false,
        action: BridgeAction::Download,
        subtitles: &subs_ba,
        request_id: Some("req-1"),
    })
    .unwrap();
    let v3 = validate_enqueue_input(BridgeEnqueueInput {
        source_url: "https://cdn.example.com/other.m3u8",
        base_url: None,
        page_url: Some("https://watch.example.com/1"),
        title: Some("Clip"),
        headers: &[],
        manifest_body: None,
        eme_encrypted: false,
        action: BridgeAction::Download,
        subtitles: &subs_ab,
        request_id: Some("req-1"),
    })
    .unwrap();

    assert_eq!(
        canonical_enqueue_payload(&v1),
        canonical_enqueue_payload(&v2)
    );
    assert_ne!(
        canonical_enqueue_payload(&v1),
        canonical_enqueue_payload(&v3)
    );
}

#[test]
fn log_redaction_strips_url_queries_credentials_headers_and_inline_manifests() {
    assert_eq!(
        redact_url_for_log("https://user:pass@cdn.example.com/v.mp4?token=SECRET_Q#frag"),
        "https://cdn.example.com/v.mp4"
    );
    assert_eq!(
        redact_url_for_log("blob:https://player.example.com/id?sig=SECRET_B"),
        "blob:https://player.example.com/id"
    );

    let msg = "HTTP 403 for https://cdn.example.com/m.m3u8?auth=SECRET_QUERY_1 while fetching";
    let safe_msg = redact_urls_in_text(msg);
    assert!(safe_msg.contains("https://cdn.example.com/m.m3u8"));
    assert!(!safe_msg.contains("SECRET_QUERY_1"));

    let sensitive = "err url=https://cdn.example.com/v?tk=SECRET_Q_99 Authorization: Bearer SECRET_AUTH_99 Cookie: sid=SECRET_COOKIE_99\n#EXTM3U\n#SECRET_MANIFEST_99";
    let redacted = redact_sensitive_log_text(sensitive);
    assert!(!redacted.contains("SECRET_Q_99"), "{redacted}");
    assert!(!redacted.contains("SECRET_AUTH_99"), "{redacted}");
    assert!(!redacted.contains("SECRET_COOKIE_99"), "{redacted}");
    assert!(!redacted.contains("SECRET_MANIFEST_99"), "{redacted}");
    assert!(redacted.contains("https://cdn.example.com/v"));
    assert!(redacted.contains("[redacted-manifest]"));
}
