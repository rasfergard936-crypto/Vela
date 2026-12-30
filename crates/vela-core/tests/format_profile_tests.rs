use std::path::Path;

use vela_core::error::{CoreError, ErrorCode};
use vela_core::media_select::{
    scoped_headers_from_pairs, select_media_plan_for_profile, RawFormat, RawMediaInfo,
    SelectedStreamPlan,
};
use vela_core::path::SafeDownloadDir;
use vela_core::progress::MonotonicProgressTracker;
use vela_core::types::{
    EngineKind, FormatProfile, OutputContainer, SpeedProfile, ThemeMode, TransferOptions,
};
use vela_core::url::SafeHttpUrl;

fn make_fmt(
    id: &str,
    url: &str,
    protocol: &str,
    vcodec: &str,
    acodec: &str,
    height: Option<u32>,
    tbr: Option<f64>,
) -> RawFormat {
    let ext = if url.ends_with(".webm") {
        "webm"
    } else if url.ends_with(".m4a") {
        "m4a"
    } else if url.ends_with(".flv") {
        "flv"
    } else {
        "mp4"
    };
    RawFormat {
        format_id: id.to_string(),
        url: Some(url.to_string()),
        protocol: Some(protocol.to_string()),
        ext: Some(ext.to_string()),
        vcodec: Some(vcodec.to_string()),
        acodec: Some(acodec.to_string()),
        width: height.map(|h| h * 16 / 9),
        height,
        tbr,
        ..Default::default()
    }
}

fn sample_raw_info(formats: Vec<RawFormat>) -> RawMediaInfo {
    RawMediaInfo {
        title: Some("Sample Title".to_string()),
        duration: Some(90.0),
        formats,
        ..Default::default()
    }
}

#[test]
fn output_container_speed_profile_and_error_code_variants() {
    assert_eq!(OutputContainer::Mp3.extension(), "mp3");
    assert_eq!(OutputContainer::M4a.extension(), "m4a");
    assert!(OutputContainer::Mp3.is_audio_only());
    assert!(OutputContainer::M4a.is_audio_only());
    assert!(!OutputContainer::Mp4.is_audio_only());
    assert!(!OutputContainer::Mkv.is_audio_only());

    assert_eq!(SpeedProfile::Smart.as_str(), "smart");
    assert_eq!(SpeedProfile::Fast.as_str(), "fast");
    assert_eq!(SpeedProfile::Gentle.as_str(), "gentle");
    assert_eq!(
        "gentle".parse::<SpeedProfile>().unwrap(),
        SpeedProfile::Gentle
    );

    let opts = TransferOptions {
        speed_profile: SpeedProfile::Fast,
        max_bandwidth_mbps: Some(5),
    };
    assert_eq!(opts.max_bandwidth_bps(), Some(5 * 1_048_576));
    let unlimited = TransferOptions {
        speed_profile: SpeedProfile::Smart,
        max_bandwidth_mbps: Some(0),
    };
    assert_eq!(unlimited.max_bandwidth_bps(), None);

    assert_eq!(
        ErrorCode::InsufficientDiskSpace.as_str(),
        "insufficient_disk_space"
    );
    assert_eq!(
        "insufficient_disk_space".parse::<ErrorCode>().unwrap(),
        ErrorCode::InsufficientDiskSpace
    );
}

#[test]
fn selects_formats_for_mp4_mkv_audio_m4a_and_audio_mp3_profiles() {
    let formats = vec![
        make_fmt(
            "137",
            "https://cdn.example.com/h264.mp4",
            "https",
            "avc1.640028",
            "none",
            Some(1080),
            Some(3000.0),
        ),
        make_fmt(
            "313",
            "https://cdn.example.com/vp9.webm",
            "https",
            "vp9",
            "none",
            Some(2160),
            Some(9000.0),
        ),
        make_fmt(
            "140",
            "https://cdn.example.com/aac.m4a",
            "https",
            "none",
            "mp4a.40.2",
            None,
            Some(128.0),
        ),
        make_fmt(
            "251",
            "https://cdn.example.com/opus.webm",
            "https",
            "none",
            "opus",
            None,
            Some(160.0),
        ),
    ];

    let mp4 = select_media_plan_for_profile(
        sample_raw_info(formats.clone()),
        FormatProfile::Mp4Universal,
        None,
    )
    .unwrap();
    assert_eq!(mp4.container, OutputContainer::Mp4);
    assert!(matches!(
        mp4.plan,
        SelectedStreamPlan::DirectSeparate {
            video_url,
            audio_url: Some(audio_url),
            ..
        } if video_url.as_str().ends_with("h264.mp4") && audio_url.as_str().ends_with("aac.m4a")
    ));

    let mkv = select_media_plan_for_profile(
        sample_raw_info(formats.clone()),
        FormatProfile::MkvOriginal,
        None,
    )
    .unwrap();
    assert_eq!(mkv.container, OutputContainer::Mkv);
    assert!(matches!(
        mkv.plan,
        SelectedStreamPlan::DirectSeparate {
            video_url,
            audio_url: Some(audio_url),
            ..
        } if video_url.as_str().ends_with("vp9.webm") && audio_url.as_str().ends_with("opus.webm")
    ));

    let m4a = select_media_plan_for_profile(
        sample_raw_info(formats.clone()),
        FormatProfile::AudioM4a,
        None,
    )
    .unwrap();
    assert_eq!(m4a.container, OutputContainer::M4a);
    assert!(m4a.audio_copy_ok);
    assert!(matches!(
        m4a.plan,
        SelectedStreamPlan::AudioOnlyDirect {
            audio_url,
            source_is_aac: true,
            ..
        } if audio_url.as_str().ends_with("aac.m4a")
    ));

    let mp3 =
        select_media_plan_for_profile(sample_raw_info(formats), FormatProfile::AudioMp3, None)
            .unwrap();
    assert_eq!(mp3.container, OutputContainer::Mp3);
    assert!(!mp3.audio_copy_ok);
    assert!(matches!(
        mp3.plan,
        SelectedStreamPlan::AudioOnlyDirect {
            audio_url,
            source_is_aac: false,
            ..
        } if audio_url.as_str().ends_with("opus.webm")
    ));
}

#[test]
fn falls_back_to_ytdlp_for_unsupported_protocols_unless_drm_detected() {
    let source = SafeHttpUrl::parse("https://example.com/watch?v=99").unwrap();
    let rtmp_raw = sample_raw_info(vec![make_fmt(
        "rtmp0",
        "rtmp://stream.example.com/live/app",
        "rtmp",
        "h264",
        "aac",
        Some(720),
        Some(1500.0),
    )]);
    let resolved =
        select_media_plan_for_profile(rtmp_raw, FormatProfile::Mp4Universal, Some(&source))
            .unwrap();
    assert_eq!(resolved.engine_kind, EngineKind::YtdlpFallback);
    assert!(matches!(
        resolved.plan,
        SelectedStreamPlan::YtdlpFallback { .. }
    ));

    let mut drm_rtmp = sample_raw_info(vec![make_fmt(
        "rtmp0",
        "rtmp://stream.example.com/live/app",
        "rtmp",
        "h264",
        "aac",
        Some(720),
        Some(1500.0),
    )]);
    drm_rtmp.formats[0].has_drm = Some(true);
    let err = select_media_plan_for_profile(drm_rtmp, FormatProfile::Mp4Universal, Some(&source))
        .unwrap_err();
    assert!(matches!(err, CoreError::DrmProtected(_)));
}

#[cfg(windows)]
fn assert_safe_download_dir_rules() {
    let forbidden = [
        Path::new(r"C:\Users\Halil\AppData\Local\Vela"),
        Path::new(r"C:\Windows"),
        Path::new(r"C:\Program Files"),
    ];
    for bad in [
        r"C:\",
        r"\\server\share\vid",
        r"\\?\C:\Windows\System32",
        r"\\.\C:\Downloads",
        r"C:\Users\Halil\Downloads\..\Windows",
        r"C:\Users\Halil\CON\Videos",
        r"C:\Users\Halil\AppData\Local\Vela\tmp",
    ] {
        assert!(
            SafeDownloadDir::parse(Path::new(bad), &forbidden).is_err(),
            "expected {bad} to be rejected"
        );
    }
    let ok = SafeDownloadDir::parse(Path::new(r"C:\Users\Halil\Downloads\Vela"), &forbidden)
        .expect("valid dir");
    assert_eq!(ok.as_path(), Path::new(r"C:\Users\Halil\Downloads\Vela"));
}

#[cfg(unix)]
fn assert_safe_download_dir_rules() {
    let forbidden = [
        Path::new("/home/halil/.local"),
        Path::new("/home/halil/.config"),
        Path::new("/etc"),
    ];
    for bad in [
        "/",
        "relative/dir",
        "/usr/bin",
        "/etc/vela",
        "/home/halil/Downloads/../Windows",
        "/home/halil/Downloads/./Vela",
        "/home/halil/.local/share/Vela/tmp",
        "\0",
    ] {
        assert!(
            SafeDownloadDir::parse(Path::new(bad), &forbidden).is_err(),
            "expected {bad} to be rejected"
        );
    }
    let parsed = SafeDownloadDir::parse(Path::new("/home/halil/Downloads/Vela"), &forbidden);
    assert!(parsed.is_ok());
    if let Ok(ok) = parsed {
        assert_eq!(ok.as_path(), Path::new("/home/halil/Downloads/Vela"));
    }
}

#[test]
fn safe_download_dir_and_proxy_auth_header_scoping() {
    assert_safe_download_dir_rules();

    let origin = SafeHttpUrl::parse("https://api.example.com/media").unwrap();
    let other = SafeHttpUrl::parse("https://cdn.other.com/seg.m4s").unwrap();
    let scoped = scoped_headers_from_pairs(
        &origin,
        &[
            ("Authorization".to_string(), "Bearer tok".to_string()),
            ("Proxy-Authorization".to_string(), "Basic abc".to_string()),
            ("Cookie".to_string(), "s=1".to_string()),
            (
                "Referer".to_string(),
                "https://api.example.com/".to_string(),
            ),
        ],
    );
    assert_eq!(scoped.headers_for(&origin).len(), 4);
    assert_eq!(
        scoped.headers_for(&other),
        vec![(
            "Referer".to_string(),
            "https://api.example.com/".to_string()
        )]
    );

    let mut tracker = MonotonicProgressTracker::new(10, 10);
    tracker.seed_initial(5, 2, 50.0);
    assert!((tracker.current_percent() - 50.0).abs() < 0.001);
    let snap = tracker.update_download(1, 0, 100.0);
    assert!((snap.percent - 50.0).abs() < 0.001);
}

#[test]
fn theme_mode_and_format_profile_defaults_and_parsing() {
    assert_eq!(FormatProfile::default(), FormatProfile::Mp4Universal);
    assert_eq!(ThemeMode::default(), ThemeMode::Obsidian);
    assert_eq!(ThemeMode::Obsidian.as_str(), "obsidian");
    assert_eq!(ThemeMode::Paper.as_str(), "paper");
    assert_eq!(
        "obsidian".parse::<ThemeMode>().unwrap(),
        ThemeMode::Obsidian
    );
    assert_eq!("paper".parse::<ThemeMode>().unwrap(), ThemeMode::Paper);
    assert!("neon".parse::<ThemeMode>().is_err());
}
