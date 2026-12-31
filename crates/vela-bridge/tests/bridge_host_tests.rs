use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use vela_bridge::error::BridgeError;
use vela_bridge::framing::{read_frame, read_request, write_frame, write_response};
use vela_bridge::handler::{run_message_loop, BridgeHandler};
use vela_bridge::launcher::{AppLauncher, LaunchOutcome};
use vela_bridge::registry::{
    build_host_manifest, read_registered_extension_ids, render_host_manifest_json,
    write_host_manifest_file,
};
use vela_core::bridge::{
    BridgeAction, BridgeCandidateInput, BridgeRequest, BridgeResponse, CandidateKind,
    ChromeExtensionId, MAX_NATIVE_MESSAGE_BYTES, NATIVE_HOST_NAME,
};
use vela_store::Store;

struct MockLauncher {
    calls: Arc<AtomicUsize>,
}

impl AppLauncher for MockLauncher {
    fn wakeup_or_launch(&self) -> Result<LaunchOutcome, BridgeError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(LaunchOutcome::Signaled)
    }
}

#[test]
fn native_messaging_u32_le_framing_roundtrip_and_limits() {
    let req = BridgeRequest::Ping;
    let payload = serde_json::to_vec(&req).unwrap();
    let mut wire = Vec::new();
    write_frame(&mut wire, &payload).unwrap();

    assert_eq!(
        u32::from_le_bytes([wire[0], wire[1], wire[2], wire[3]]) as usize,
        payload.len()
    );

    let mut reader = Cursor::new(wire);
    let parsed_req = read_request(&mut reader).unwrap().unwrap();
    assert_eq!(parsed_req, BridgeRequest::Ping);
    assert!(read_request(&mut reader).unwrap().is_none());

    // Zero-length frame is rejected
    let zero_len = 0u32.to_le_bytes();
    assert!(matches!(
        read_frame(&mut Cursor::new(zero_len), MAX_NATIVE_MESSAGE_BYTES),
        Err(BridgeError::EmptyMessage)
    ));

    // Truncated header is UnexpectedEof
    assert!(matches!(
        read_frame(&mut Cursor::new([1u8, 0]), MAX_NATIVE_MESSAGE_BYTES),
        Err(BridgeError::UnexpectedEof)
    ));

    // Truncated body is UnexpectedEof
    let mut partial = Vec::from(10u32.to_le_bytes());
    partial.extend_from_slice(b"abc");
    assert!(matches!(
        read_frame(&mut Cursor::new(partial), MAX_NATIVE_MESSAGE_BYTES),
        Err(BridgeError::UnexpectedEof)
    ));

    // Oversized frame is rejected before allocation
    let too_big = ((MAX_NATIVE_MESSAGE_BYTES + 1) as u32).to_le_bytes();
    assert!(matches!(
        read_frame(&mut Cursor::new(too_big), MAX_NATIVE_MESSAGE_BYTES),
        Err(BridgeError::MessageTooLarge { .. })
    ));

    // Response roundtrip
    let mut resp_buf = Vec::new();
    let resp = BridgeResponse::Pong {
        host_name: NATIVE_HOST_NAME.to_string(),
        protocol_version: 1,
        app_version: "0.1.0".to_string(),
    };
    write_response(&mut resp_buf, &resp).unwrap();
    let decoded = read_frame(&mut Cursor::new(resp_buf), MAX_NATIVE_MESSAGE_BYTES)
        .unwrap()
        .unwrap();
    let back: BridgeResponse = serde_json::from_slice(&decoded).unwrap();
    assert_eq!(back, resp);
}

#[test]
fn handler_processes_ping_analyze_enqueue_drm_and_privacy_over_stdio_loop() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let launch_calls = Arc::new(AtomicUsize::new(0));
    let handler = BridgeHandler::new(
        Arc::clone(&store),
        MockLauncher {
            calls: Arc::clone(&launch_calls),
        },
        "0.1.0",
    );

    let mut input_wire = Vec::new();
    let requests = vec![
        BridgeRequest::Ping,
        BridgeRequest::AnalyzeCandidates {
            candidates: vec![
                BridgeCandidateInput {
                    url: "blob:https://player.example.com/123".to_string(),
                    base_url: Some("https://cdn.example.com/v1/master.m3u8".to_string()),
                    page_url: Some("https://player.example.com/watch".to_string()),
                    title: Some("Blob Stream".to_string()),
                    kind: None,
                    mime_type: None,
                    headers: vec![],
                    manifest_body: Some(
                        "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=3000000,RESOLUTION=1920x1080\n1080.m3u8\n"
                            .to_string(),
                    ),
                    eme_encrypted: false,
                    capture_seq: 0,
                },
                BridgeCandidateInput {
                    url: "https://cdn.example.com/thumb.jpg".to_string(),
                    base_url: Some("https://cdn.example.com/drm/list.m3u8".to_string()),
                    page_url: Some("https://player.example.com/watch".to_string()),
                    title: Some("DRM Fake JPG".to_string()),
                    kind: None,
                    mime_type: Some("image/jpeg".to_string()),
                    headers: vec![],
                    manifest_body: Some(
                        "#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://k\"\n#EXTINF:4.0,\ns.ts\n"
                            .to_string(),
                    ),
                    eme_encrypted: false,
                    capture_seq: 0,
                },
                BridgeCandidateInput {
                    url: "https://mail.google.com/secret.mp4".to_string(),
                    base_url: None,
                    page_url: Some("https://mail.google.com/mail/u/0/".to_string()),
                    title: Some("Mail".to_string()),
                    kind: Some(CandidateKind::DirectVideo),
                    mime_type: None,
                    headers: vec![],
                    manifest_body: None,
                    eme_encrypted: false,
                    capture_seq: 0,
                },
            ],
        },
        BridgeRequest::EnqueueMedia {
            source_url: "blob:https://player.example.com/123".to_string(),
            base_url: Some("https://cdn.example.com/v1/list.m3u8".to_string()),
            page_url: Some("https://player.example.com/watch".to_string()),
            title: Some("Queued Blob".to_string()),
            headers: vec![("Referer".to_string(), "https://player.example.com/".to_string())],
            manifest_body: Some("#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4.0,\nseg0.ts\n#EXT-X-ENDLIST\n".to_string()),
            eme_encrypted: false,
            action: BridgeAction::Download,
            subtitles: vec![],
            request_id: None,
        },
        BridgeRequest::EnqueueMedia {
            source_url: "https://cdn.example.com/protected.mpd".to_string(),
            base_url: None,
            page_url: Some("https://player.example.com/watch".to_string()),
            title: Some("DRM Stream".to_string()),
            headers: vec![],
            manifest_body: None,
            eme_encrypted: true,
            action: BridgeAction::Download,
            subtitles: vec![],
            request_id: None,
        },
        BridgeRequest::EnqueueMedia {
            source_url: "https://accounts.google.com/video.mp4".to_string(),
            base_url: None,
            page_url: Some("https://accounts.google.com/".to_string()),
            title: Some("Auth".to_string()),
            headers: vec![],
            manifest_body: None,
            eme_encrypted: false,
            action: BridgeAction::Preview,
            subtitles: vec![],
            request_id: None,
        },
    ];

    for r in requests {
        let bytes = serde_json::to_vec(&r).unwrap();
        write_frame(&mut input_wire, &bytes).unwrap();
    }

    let mut output_wire = Vec::new();
    run_message_loop(Cursor::new(input_wire), &mut output_wire, &handler).unwrap();

    let mut out_reader = Cursor::new(output_wire);
    let mut responses = Vec::new();
    while let Some(frame) = read_frame(&mut out_reader, MAX_NATIVE_MESSAGE_BYTES).unwrap() {
        responses.push(serde_json::from_slice::<BridgeResponse>(&frame).unwrap());
    }
    assert_eq!(responses.len(), 5);

    assert!(matches!(
        &responses[0],
        BridgeResponse::Pong { host_name, protocol_version: 1, .. } if host_name == NATIVE_HOST_NAME
    ));

    match &responses[1] {
        BridgeResponse::Analyzed { candidates } => {
            assert_eq!(candidates.len(), 2);
            assert_eq!(candidates[0].kind, CandidateKind::HlsMaster);
            assert!(!candidates[0].is_drm);
            assert!(candidates[1].is_drm);
        }
        other => panic!("unexpected analyze response: {other:?}"),
    }

    assert!(matches!(
        &responses[2],
        BridgeResponse::Enqueued {
            action: BridgeAction::Download,
            is_drm: false,
            vela_launched: true,
            ..
        }
    ));
    assert!(matches!(
        &responses[3],
        BridgeResponse::Enqueued {
            is_drm: true,
            vela_launched: true,
            ..
        }
    ));
    assert!(matches!(
        &responses[4],
        BridgeResponse::Error { code, .. } if code == "sensitive_domain"
    ));

    assert_eq!(launch_calls.load(Ordering::SeqCst), 2);
    let pending = store.list_pending_bridge_items().unwrap();
    assert_eq!(pending.len(), 2);
    assert_eq!(
        pending[0].source_url,
        "https://cdn.example.com/v1/list.m3u8"
    );
    assert!(pending[0].manifest_body.is_some());
    assert!(pending[1].is_drm);
}

#[test]
fn windows_native_host_manifest_json_generation_and_roundtrip() {
    let ext_id = ChromeExtensionId::parse("abcdefghijklmnopponmlkjihgfedcba").unwrap();
    let bridge_exe = PathBuf::from(r"C:\Program Files\Vela\vela-bridge.exe");
    let manifest = build_host_manifest(&bridge_exe, std::slice::from_ref(&ext_id)).unwrap();
    assert_eq!(manifest.name, NATIVE_HOST_NAME);
    assert_eq!(manifest.host_type, "stdio");
    assert_eq!(manifest.path, r"C:\Program Files\Vela\vela-bridge.exe");
    assert_eq!(
        manifest.allowed_origins,
        vec!["chrome-extension://abcdefghijklmnopponmlkjihgfedcba/"]
    );

    let json = render_host_manifest_json(&manifest).unwrap();
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["type"], "stdio");
    assert_eq!(value["name"], NATIVE_HOST_NAME);

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let temp_dir = std::env::temp_dir().join(format!("vela_nmh_manifest_{nanos}"));
    let manifest_path = temp_dir.join("com.vela.bridge.json");
    write_host_manifest_file(&manifest_path, &manifest).unwrap();

    let ids = read_registered_extension_ids(&manifest_path).unwrap();
    assert_eq!(ids, vec![ext_id.as_str().to_string()]);

    assert!(build_host_manifest(&bridge_exe, &[]).is_err());
    let _ = std::fs::remove_dir_all(temp_dir);
}

#[test]
fn bridge_analyze_json_ignores_extension_owners_field() {
    let value = serde_json::json!({
        "op": "analyze_candidates",
        "candidates": [{
            "url": "https://cdn.example.com/hls/master.m3u8",
            "base_url": "https://cdn.example.com/hls/master.m3u8",
            "page_url": "https://watch.example.com/player/1",
            "title": "Two Frame Owners",
            "mime_type": "application/vnd.apple.mpegurl",
            "headers": [["Referer", "https://watch.example.com/"]],
            "manifest_body": "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=3000000,RESOLUTION=1920x1080\n1080.m3u8\n",
            "eme_encrypted": false,
            "capture_seq": 3,
            "owners": [
                {"frame_id": 11, "document_id": "docA"},
                {"frame_id": 12, "document_id": "docB"}
            ]
        }]
    });

    let mut input_wire = Vec::new();
    let payload = serde_json::to_vec(&value).unwrap();
    write_frame(&mut input_wire, &payload).unwrap();
    let request = read_request(&mut Cursor::new(input_wire)).unwrap().unwrap();
    let candidates = match request {
        BridgeRequest::AnalyzeCandidates { candidates } => candidates,
        other => panic!("unexpected request: {other:?}"),
    };

    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].capture_seq, 3);
    let analyzed = vela_core::bridge::analyze_candidates(&candidates);
    assert_eq!(analyzed.len(), 1);
    assert_eq!(analyzed[0].kind, CandidateKind::HlsMaster);
}

#[test]
fn enqueue_persists_validated_subtitles_and_filters_unsafe_or_segment_entries() {
    use vela_core::bridge::{BridgeSubtitleInput, ValidatedBridgeSubtitle};

    let store = Arc::new(Store::open_in_memory().unwrap());
    let launch_calls = Arc::new(AtomicUsize::new(0));
    let launcher = MockLauncher {
        calls: Arc::clone(&launch_calls),
    };
    let handler = BridgeHandler::new(Arc::clone(&store), launcher, "1.1.1");

    let req = BridgeRequest::EnqueueMedia {
        source_url: "https://cdn.example.com/hls/index_287.m3u8".to_string(),
        base_url: None,
        page_url: Some("https://player.example.com/watch".to_string()),
        title: Some("With Sidecar".to_string()),
        headers: vec![],
        manifest_body: None,
        eme_encrypted: false,
        action: BridgeAction::Preview,
        subtitles: vec![
            BridgeSubtitleInput {
                url: "https://sub.example.com/ep1-tr.vtt".to_string(),
                lang: Some("tr".to_string()),
                label: None,
                format: None,
                headers: vec![
                    (
                        "Referer".to_string(),
                        "https://embed.example.com/".to_string(),
                    ),
                    ("Range".to_string(), "bytes=0-10".to_string()),
                ],
                is_forced: false,
            },
            BridgeSubtitleInput {
                url: "file:///C:/secret.vtt".to_string(),
                lang: Some("en".to_string()),
                label: None,
                format: None,
                headers: vec![],
                is_forced: false,
            },
            BridgeSubtitleInput {
                url: "https://accounts.google.com/s.vtt".to_string(),
                lang: Some("de".to_string()),
                label: None,
                format: None,
                headers: vec![],
                is_forced: false,
            },
            BridgeSubtitleInput {
                url: "https://cdn.example.com/hls/seg_001.vtt".to_string(),
                lang: Some("fr".to_string()),
                label: None,
                format: None,
                headers: vec![],
                is_forced: false,
            },
        ],
        request_id: None,
    };

    let resp = handler.handle(req);
    assert!(matches!(
        resp,
        BridgeResponse::Enqueued { is_drm: false, .. }
    ));

    let pending = store.list_pending_bridge_items().unwrap();
    assert_eq!(pending.len(), 1);
    let subs: Vec<ValidatedBridgeSubtitle> =
        serde_json::from_str(&pending[0].subtitles_json).expect("parse subtitles_json");
    assert_eq!(subs.len(), 1);
    assert_eq!(subs[0].url.as_str(), "https://sub.example.com/ep1-tr.vtt");
    assert_eq!(subs[0].language, "tr");
    assert_eq!(subs[0].iso639_2, "tur");
    assert_eq!(subs[0].label, "Türkçe");
    assert_eq!(
        subs[0].headers,
        vec![(
            "Referer".to_string(),
            "https://embed.example.com/".to_string()
        )]
    );
}

#[test]
fn merge_registered_extension_ids_preserves_existing_and_deduplicates() {
    use vela_bridge::registry::merge_registered_extension_ids;

    let first = "a".repeat(32);
    let second = ChromeExtensionId::parse(&"b".repeat(32)).expect("second id");
    let merged = merge_registered_extension_ids(&[first.clone(), "invalid".to_string()], &second);
    let as_strs: Vec<&str> = merged.iter().map(ChromeExtensionId::as_str).collect();
    assert_eq!(as_strs, vec![first.as_str(), second.as_str()]);

    let dedup =
        merge_registered_extension_ids(&[first.clone(), second.as_str().to_string()], &second);
    assert_eq!(dedup.len(), 2);
}

#[cfg(unix)]
#[test]
fn unix_native_host_registration_writes_browser_manifests_under_xdg_config_home() {
    use vela_bridge::registry::{
        query_registration_status_in_config_home, register_native_host_in_config_home,
        unregister_native_host_in_config_home, NativeHostManifest,
    };

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let root = std::env::temp_dir().join(format!("vela_nmh_unix_{nanos}"));
    let data_dir = root.join("data");
    let config_home = root.join("config");
    let bin_dir = root.join("bin");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(config_home.join("google-chrome")).unwrap();
    std::fs::create_dir_all(&bin_dir).unwrap();
    let bridge_exe = bin_dir.join("vela-bridge");
    std::fs::write(&bridge_exe, b"stub").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bridge_exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let ext_id = ChromeExtensionId::parse("abcdefghijklmnopponmlkjihgfedcba").unwrap();
    let status = register_native_host_in_config_home(&data_dir, &bridge_exe, &ext_id, &config_home)
        .expect("register");
    assert!(status.chrome_registered);
    assert!(!status.edge_registered);
    assert!(status.is_registered());

    let chrome_manifest_path = config_home
        .join("google-chrome")
        .join("NativeMessagingHosts")
        .join("com.vela.bridge.json");
    let raw = std::fs::read_to_string(&chrome_manifest_path).expect("chrome manifest");
    let parsed: NativeHostManifest = serde_json::from_str(&raw).expect("parse manifest");
    assert_eq!(parsed.path, bridge_exe.to_string_lossy());
    assert_eq!(parsed.allowed_origins.len(), 1);
    // Browsers that are not installed are not touched.
    assert!(!config_home
        .join("chromium")
        .join("NativeMessagingHosts")
        .join("com.vela.bridge.json")
        .exists());

    let queried = query_registration_status_in_config_home(&data_dir, &config_home).unwrap();
    assert!(queried.chrome_registered);
    assert!(queried.manifest_exists);
    assert_eq!(queried.extension_ids, vec![ext_id.as_str().to_string()]);

    let removed = unregister_native_host_in_config_home(&data_dir, &config_home).unwrap();
    assert!(!removed.chrome_registered);
    assert!(!removed.manifest_exists);
    assert!(!removed.is_registered());
    assert!(!chrome_manifest_path.exists());

    let _ = std::fs::remove_dir_all(root);
}

#[cfg(unix)]
#[test]
fn unix_native_host_registration_rejects_non_executable_bridge() {
    use std::os::unix::fs::PermissionsExt;
    use vela_bridge::registry::register_native_host_in_config_home;

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let root = std::env::temp_dir().join(format!("vela_nmh_noexec_{nanos}"));
    let data_dir = root.join("data");
    let config_home = root.join("config");
    let bin_dir = root.join("bin");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(config_home.join("google-chrome")).unwrap();
    std::fs::create_dir_all(&bin_dir).unwrap();
    let bridge_exe = bin_dir.join("vela-bridge");
    std::fs::write(&bridge_exe, b"stub").unwrap();
    std::fs::set_permissions(&bridge_exe, std::fs::Permissions::from_mode(0o644)).unwrap();

    let ext_id = ChromeExtensionId::parse("abcdefghijklmnopponmlkjihgfedcba").unwrap();
    assert!(
        register_native_host_in_config_home(&data_dir, &bridge_exe, &ext_id, &config_home).is_err()
    );

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn unsupported_presentations_do_not_create_an_inbox_item_or_wake_the_app() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let calls = Arc::new(AtomicUsize::new(0));
    let handler = BridgeHandler::new(
        store.clone(),
        MockLauncher {
            calls: calls.clone(),
        },
        "test",
    );
    for (body, code) in [
        (
            "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\na.ts\n",
            "unfinished_stream",
        ),
        (
            r#"<MPD type="dynamic"><Period/></MPD>"#,
            "unfinished_stream",
        ),
        (
            r#"<MPD type="static"><Period/><Period/></MPD>"#,
            "multiple_dash_periods",
        ),
    ] {
        for action in [BridgeAction::Download, BridgeAction::Preview] {
            let response = handler.handle(BridgeRequest::EnqueueMedia {
                source_url: "blob:https://player.example/id".into(),
                base_url: Some("https://cdn.example/index".into()),
                page_url: None,
                title: None,
                headers: vec![],
                manifest_body: Some(body.into()),
                eme_encrypted: false,
                action,
                subtitles: vec![],
                request_id: None,
            });
            assert!(
                matches!(&response,BridgeResponse::Error {code: c, message} if c==code && !message.is_empty()),
                "{response:?}"
            );
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(store.list_pending_bridge_items().unwrap().is_empty());
}

#[test]
fn invalid_json_unknown_op_and_malformed_request_return_typed_errors_and_continue_loop() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let calls = Arc::new(AtomicUsize::new(0));
    let handler = BridgeHandler::new(store, MockLauncher { calls }, "1.3.0");

    let mut input_wire = Vec::new();
    write_frame(&mut input_wire, b"{not valid json").unwrap();
    write_frame(&mut input_wire, br#"{"op":"unknown_operation","x":1}"#).unwrap();
    write_frame(&mut input_wire, br#"{"op":"enqueue_media"}"#).unwrap();
    write_frame(&mut input_wire, br#"{"op":"ping"}"#).unwrap();

    let mut output_wire = Vec::new();
    run_message_loop(Cursor::new(input_wire), &mut output_wire, &handler).unwrap();

    let mut out_reader = Cursor::new(output_wire);
    let mut responses = Vec::new();
    while let Some(frame) = read_frame(&mut out_reader, MAX_NATIVE_MESSAGE_BYTES).unwrap() {
        responses.push(serde_json::from_slice::<BridgeResponse>(&frame).unwrap());
    }
    assert_eq!(responses.len(), 4);
    assert!(matches!(
        &responses[0],
        BridgeResponse::Error { code, .. } if code == "invalid_json"
    ));
    assert!(matches!(
        &responses[1],
        BridgeResponse::Error { code, .. } if code == "unknown_op"
    ));
    assert!(matches!(
        &responses[2],
        BridgeResponse::Error { code, .. } if code == "invalid_request"
    ));
    assert!(matches!(
        &responses[3],
        BridgeResponse::Pong { host_name, .. } if host_name == NATIVE_HOST_NAME
    ));
}

#[test]
fn framing_truncation_empty_and_oversized_messages_close_loop_safely() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let calls = Arc::new(AtomicUsize::new(0));
    let handler = BridgeHandler::new(store, MockLauncher { calls }, "1.3.0");

    // Truncated length header
    let mut out = Vec::new();
    assert!(matches!(
        run_message_loop(Cursor::new([1u8, 0u8]), &mut out, &handler),
        Err(BridgeError::UnexpectedEof)
    ));
    assert!(out.is_empty());

    // Truncated body
    let mut partial = Vec::from(20u32.to_le_bytes());
    partial.extend_from_slice(br#"{"op":"pi"#);
    let mut out = Vec::new();
    assert!(matches!(
        run_message_loop(Cursor::new(partial), &mut out, &handler),
        Err(BridgeError::UnexpectedEof)
    ));

    // Zero length
    let mut out = Vec::new();
    assert!(matches!(
        run_message_loop(Cursor::new(0u32.to_le_bytes()), &mut out, &handler),
        Err(BridgeError::EmptyMessage)
    ));

    // Oversized frame
    let too_big = ((MAX_NATIVE_MESSAGE_BYTES + 1) as u32).to_le_bytes();
    let mut out = Vec::new();
    assert!(matches!(
        run_message_loop(Cursor::new(too_big), &mut out, &handler),
        Err(BridgeError::MessageTooLarge { .. })
    ));
}
