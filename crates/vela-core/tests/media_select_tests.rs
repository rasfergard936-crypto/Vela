use std::collections::HashMap;

use vela_core::error::CoreError;
use vela_core::media_select::{
    scoped_headers_from_pairs, select_media_plan, RawFormat, RawMediaInfo, SelectedStreamPlan,
};
use vela_core::types::{EngineKind, OutputContainer};
use vela_core::url::SafeHttpUrl;

fn fmt(
    id: &str,
    url: &str,
    protocol: &str,
    vcodec: &str,
    acodec: &str,
    height: Option<u32>,
    tbr: Option<f64>,
) -> RawFormat {
    let ext = if protocol == "mhtml" {
        "mhtml"
    } else if vcodec == "vp9" || acodec == "opus" {
        "webm"
    } else if vcodec == "none" {
        "m4a"
    } else {
        "mp4"
    };
    RawFormat {
        format_id: id.to_string(),
        url: Some(url.to_string()),
        manifest_url: None,
        protocol: Some(protocol.to_string()),
        ext: Some(ext.to_string()),
        vcodec: Some(vcodec.to_string()),
        acodec: Some(acodec.to_string()),
        width: height.map(|h| h * 16 / 9),
        height,
        tbr,
        filesize: None,
        filesize_approx: None,
        has_drm: None,
        http_headers: HashMap::new(),
    }
}

#[test]
fn selects_highest_h264_plus_aac_direct_streams_for_mp4_universal() {
    let raw = RawMediaInfo {
        title: Some("CON: Sample Video?".to_string()),
        webpage_url: None,
        duration: Some(125.5),
        thumbnail: Some("https://i.ytimg.com/vi/abc/hqdefault.jpg".to_string()),
        url: None,
        protocol: None,
        ext: None,
        vcodec: None,
        acodec: None,
        has_drm: None,
        _has_drm: None,
        http_headers: HashMap::new(),
        formats: vec![
            fmt(
                "sb0",
                "https://cdn.example.com/sb.mhtml",
                "mhtml",
                "none",
                "none",
                None,
                None,
            ),
            fmt(
                "137",
                "https://cdn.example.com/v1080.mp4",
                "https",
                "avc1.640028",
                "none",
                Some(1080),
                Some(3500.0),
            ),
            fmt(
                "248",
                "https://cdn.example.com/vp9.webm",
                "https",
                "vp9",
                "none",
                Some(1080),
                Some(4200.0),
            ),
            fmt(
                "140",
                "https://cdn.example.com/a128.m4a",
                "https",
                "none",
                "mp4a.40.2",
                None,
                Some(128.0),
            ),
            fmt(
                "251",
                "https://cdn.example.com/opus.webm",
                "https",
                "none",
                "opus",
                None,
                Some(160.0),
            ),
        ],
        requested_formats: Vec::new(),
    };

    let resolved = select_media_plan(raw).expect("plan");
    assert_eq!(resolved.sanitized_title.as_str(), "CON Sample Video");
    assert_eq!(resolved.engine_kind, EngineKind::NativeDirect);
    assert_eq!(resolved.container, OutputContainer::Mp4);
    match resolved.plan {
        SelectedStreamPlan::DirectSeparate {
            video_url,
            audio_url,
            ..
        } => {
            assert_eq!(video_url.as_str(), "https://cdn.example.com/v1080.mp4");
            assert_eq!(
                audio_url.as_ref().map(SafeHttpUrl::as_str),
                Some("https://cdn.example.com/a128.m4a")
            );
        }
        other => panic!("expected DirectSeparate, got {other:?}"),
    }
}

#[test]
fn selects_separate_hls_streams_and_falls_back_to_mkv_for_vp9_opus() {
    let raw_hls = RawMediaInfo {
        title: Some("HLS Separate".to_string()),
        webpage_url: None,
        duration: Some(60.0),
        thumbnail: None,
        url: None,
        protocol: None,
        ext: None,
        vcodec: None,
        acodec: None,
        has_drm: None,
        _has_drm: None,
        http_headers: HashMap::new(),
        formats: vec![
            fmt(
                "h264",
                "https://cdn.example.com/v.m3u8",
                "m3u8_native",
                "avc1.4d401f",
                "none",
                Some(720),
                Some(2000.0),
            ),
            fmt(
                "aac",
                "https://cdn.example.com/a.m3u8",
                "m3u8_native",
                "none",
                "mp4a.40.2",
                None,
                Some(128.0),
            ),
        ],
        requested_formats: Vec::new(),
    };

    let resolved = select_media_plan(raw_hls).expect("hls plan");
    assert_eq!(resolved.engine_kind, EngineKind::NativeHls);
    assert_eq!(resolved.container, OutputContainer::Mp4);
    assert!(matches!(
        resolved.plan,
        SelectedStreamPlan::HlsSeparate {
            audio_url: Some(_),
            ..
        }
    ));

    let raw_vp9 = RawMediaInfo {
        title: Some("VP9 Opus".to_string()),
        webpage_url: None,
        duration: None,
        thumbnail: None,
        url: None,
        protocol: None,
        ext: None,
        vcodec: None,
        acodec: None,
        has_drm: None,
        _has_drm: None,
        http_headers: HashMap::new(),
        formats: vec![
            fmt(
                "vp9",
                "https://cdn.example.com/v.webm",
                "https",
                "vp9",
                "none",
                Some(1440),
                Some(5000.0),
            ),
            fmt(
                "opus",
                "https://cdn.example.com/a.webm",
                "https",
                "none",
                "opus",
                None,
                Some(160.0),
            ),
        ],
        requested_formats: Vec::new(),
    };

    let resolved_mkv = select_media_plan(raw_vp9).expect("mkv plan");
    assert_eq!(resolved_mkv.container, OutputContainer::Mkv);
}

#[test]
fn rejects_drm_and_unsafe_urls_and_scopes_sensitive_headers() {
    let drm = RawMediaInfo {
        title: Some("Protected".to_string()),
        webpage_url: None,
        duration: None,
        thumbnail: None,
        url: None,
        protocol: None,
        ext: None,
        vcodec: None,
        acodec: None,
        has_drm: Some(true),
        _has_drm: None,
        http_headers: HashMap::new(),
        formats: Vec::new(),
        requested_formats: Vec::new(),
    };
    assert!(matches!(
        select_media_plan(drm),
        Err(CoreError::DrmProtected(_))
    ));

    let unsafe_url = RawMediaInfo {
        title: Some("Evil".to_string()),
        webpage_url: None,
        duration: None,
        thumbnail: None,
        url: Some("file:///C:/Windows/win.ini".to_string()),
        protocol: Some("https".to_string()),
        ext: Some("mp4".to_string()),
        vcodec: Some("avc1".to_string()),
        acodec: Some("mp4a".to_string()),
        has_drm: None,
        _has_drm: None,
        http_headers: HashMap::new(),
        formats: Vec::new(),
        requested_formats: Vec::new(),
    };
    assert!(matches!(
        select_media_plan(unsafe_url),
        Err(CoreError::UnsafeScheme(_)) | Err(CoreError::NoPlayableFormat(_))
    ));

    let origin = SafeHttpUrl::parse("https://api.example.com/video").expect("origin");
    let third_party = SafeHttpUrl::parse("https://cdn.other.com/seg.ts").expect("cdn");
    let scoped = scoped_headers_from_pairs(
        &origin,
        &[
            ("Authorization".to_string(), "Bearer secret".to_string()),
            ("Cookie".to_string(), "sid=123".to_string()),
            ("User-Agent".to_string(), "Vela/1.0".to_string()),
        ],
    );
    assert_eq!(scoped.headers_for(&origin).len(), 3);
    assert_eq!(
        scoped.headers_for(&third_party),
        vec![("User-Agent".to_string(), "Vela/1.0".to_string())]
    );
}
