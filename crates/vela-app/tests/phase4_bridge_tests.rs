use std::path::{Path, PathBuf};

use vela_app::bridge::{build_bridge_resolve_input, build_drm_warning, has_bridge_wakeup_arg};
use vela_app::commands_bridge::{find_bridge_exe, find_extension_dir};
use vela_core::bridge::{BridgeAction, BRIDGE_WAKEUP_ARG};
use vela_core::platform::{BRIDGE_EXE_NAME, VELA_APP_EXE_NAME};
use vela_store::bridge_inbox::{BridgeInboxRecord, BridgeInboxStatus};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_p4_{label}_{nanos}"));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn detects_bridge_wakeup_argument_only_when_explicitly_present() {
    assert!(!has_bridge_wakeup_arg(&[]));
    assert!(!has_bridge_wakeup_arg(&[VELA_APP_EXE_NAME.to_string()]));
    assert!(has_bridge_wakeup_arg(&[
        VELA_APP_EXE_NAME.to_string(),
        BRIDGE_WAKEUP_ARG.to_string(),
    ]));
}

#[test]
fn locates_bridge_exe_and_extension_dir_from_sibling_or_workspace_layout() {
    let tmp = TempDirGuard::new("locate").expect("temp");
    let exe_dir = tmp.path().join("bin_out");
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&exe_dir).expect("mkdir exe_dir");
    std::fs::create_dir_all(&data_dir).expect("mkdir data_dir");

    assert!(find_bridge_exe(&exe_dir, &data_dir).is_none());

    let data_bridge = data_dir.join(BRIDGE_EXE_NAME);
    std::fs::write(&data_bridge, b"stub").expect("write data bridge");
    if cfg!(unix) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&data_bridge, std::fs::Permissions::from_mode(0o755))
            .expect("chmod data bridge");
    }
    assert_eq!(
        find_bridge_exe(&exe_dir, &data_dir).as_deref(),
        Some(data_bridge.as_path())
    );

    let sibling_bridge = exe_dir.join(BRIDGE_EXE_NAME);
    std::fs::write(&sibling_bridge, b"stub").expect("write sibling");
    if cfg!(unix) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&sibling_bridge, std::fs::Permissions::from_mode(0o755))
            .expect("chmod sibling");
    }
    assert_eq!(
        find_bridge_exe(&exe_dir, &data_dir).as_deref(),
        Some(sibling_bridge.as_path())
    );

    // Extension folder next to exe or ancestor workspace root
    let ws_root = tmp.path().join("repo");
    let target_release = ws_root.join("target").join("release");
    let ext_dir = ws_root.join("extension");
    std::fs::create_dir_all(&target_release).expect("mkdir target/release");
    std::fs::create_dir_all(&ext_dir).expect("mkdir extension");
    std::fs::write(ext_dir.join("manifest.json"), b"{}").expect("write manifest");

    assert_eq!(
        find_extension_dir(&target_release).as_deref(),
        Some(ext_dir.as_path())
    );
}

#[cfg(unix)]
#[test]
fn ignores_non_executable_bridge_binary_on_unix() {
    let tmp = TempDirGuard::new("non_exec").expect("temp");
    let exe_dir = tmp.path().join("bin_out");
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&exe_dir).expect("mkdir exe_dir");
    std::fs::create_dir_all(&data_dir).expect("mkdir data_dir");

    let sibling_bridge = exe_dir.join(BRIDGE_EXE_NAME);
    std::fs::write(&sibling_bridge, b"stub").expect("write sibling");
    assert!(
        find_bridge_exe(&exe_dir, &data_dir).is_none(),
        "a non-executable bridge file cannot be launched by browsers on Unix"
    );
}

#[test]
fn builds_clear_drm_warning_from_bridge_inbox_record() {
    let rec = BridgeInboxRecord {
        id: "in-1".to_string(),
        source_url: "https://cdn.example.com/drm.mpd".to_string(),
        base_url: None,
        page_url: Some("https://player.example.com/watch".to_string()),
        title: "Encrypted Movie".to_string(),
        headers_json: "[]".to_string(),
        subtitles_json: "[]".to_string(),
        manifest_body: None,
        is_drm: true,
        drm_reason: Some("Widevine DRM tespit edildi".to_string()),
        action: BridgeAction::Download,
        status: BridgeInboxStatus::Consumed,
        created_at: 100,
        consumed_at: Some(200),
        request_id: None,
        payload_hash: None,
        claim_token: None,
        claim_expires_at: None,
        result_kind: None,
        job_id: None,
    };

    let warn = build_drm_warning(&rec, None);
    assert_eq!(warn.title, "Encrypted Movie");
    assert_eq!(warn.source_url, "https://cdn.example.com/drm.mpd");
    assert!(warn.reason.contains("DRM Korumalı"));
    assert!(warn.reason.contains("Widevine"));
}

#[test]
fn build_bridge_resolve_input_parses_validated_subtitles_json() {
    let subs_json = r#"[{"url":"https://sub.example.com/tr.vtt","language":"tr","iso639_2":"tur","label":"Türkçe","format":"vtt","headers":[["Referer","https://embed.example.com/"]],"is_forced":false}]"#;
    let rec = BridgeInboxRecord {
        id: "in-sub".to_string(),
        source_url: "https://cdn.example.com/index.m3u8".to_string(),
        base_url: None,
        page_url: Some("https://player.example.com/watch".to_string()),
        title: "Subtitled Movie".to_string(),
        headers_json: r#"[["Origin","https://player.example.com"]]"#.to_string(),
        subtitles_json: subs_json.to_string(),
        manifest_body: None,
        is_drm: false,
        drm_reason: None,
        action: BridgeAction::Preview,
        status: BridgeInboxStatus::Consumed,
        created_at: 100,
        consumed_at: Some(200),
        request_id: None,
        payload_hash: None,
        claim_token: None,
        claim_expires_at: None,
        result_kind: None,
        job_id: None,
    };

    let input = build_bridge_resolve_input(&rec);
    assert_eq!(input.headers.len(), 1);
    assert_eq!(input.subtitles.len(), 1);
    assert_eq!(input.subtitles[0].url, "https://sub.example.com/tr.vtt");
    assert_eq!(input.subtitles[0].lang.as_deref(), Some("tr"));
    assert_eq!(input.subtitles[0].label.as_deref(), Some("Türkçe"));

    let mut broken = rec;
    broken.subtitles_json = "not-valid-json".to_string();
    let fallback = build_bridge_resolve_input(&broken);
    assert!(fallback.subtitles.is_empty());
}
