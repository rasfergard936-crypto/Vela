use std::path::Path;

use vela_core::error::CoreError;
use vela_core::path::{validate_download_dir_rules, SanitizedFilename};

#[test]
fn sanitizes_windows_forbidden_chars_controls_and_trailing_dots() {
    let raw = "  My: <Video>? \"Test\" / \\ | * \x00\x07 ...  ";
    let clean = SanitizedFilename::from_raw(raw);
    let s = clean.as_str();
    assert!(!s.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']));
    assert!(!s.chars().any(|c| c.is_control()));
    assert!(!s.ends_with('.'));
    assert!(!s.ends_with(' '));
    assert!(s.starts_with("My"));
}

#[test]
fn escapes_windows_reserved_device_names() {
    for name in [
        "CON", "con", "PrN", "AUX", "NUL", "COM1", "com9", "LPT1", "lpt9", "con.txt",
    ] {
        let clean = SanitizedFilename::from_raw(name);
        assert!(
            clean.as_str().starts_with('_'),
            "expected reserved name `{name}` to be escaped, got `{}`",
            clean.as_str()
        );
    }
}

#[test]
fn clamps_long_unicode_filenames_and_handles_empty_fallback() {
    let empty = SanitizedFilename::from_raw("   ...///:::   ");
    assert_eq!(empty.as_str(), "vela_video");

    let long = "şğüöçıİ".repeat(30);
    let clean = SanitizedFilename::from_raw(&long);
    assert!(clean.as_str().chars().count() <= 120);
}

#[cfg(windows)]
#[test]
fn rejects_forbidden_download_directories() {
    let app_vela = Path::new(r"C:\Users\Halil\AppData\Local\Vela");
    let windows_dir = Path::new(r"C:\Windows");
    let prog_files = Path::new(r"C:\Program Files");
    let forbidden = [app_vela, windows_dir, prog_files];

    assert!(matches!(
        validate_download_dir_rules(Path::new(""), &forbidden),
        Err(CoreError::InvalidPath(_))
    ));
    assert!(matches!(
        validate_download_dir_rules(Path::new(r"relative\dir"), &forbidden),
        Err(CoreError::InvalidPath(_))
    ));
    assert!(matches!(
        validate_download_dir_rules(Path::new(r"\\server\share\vid"), &forbidden),
        Err(CoreError::InvalidPath(_))
    ));
    assert!(matches!(
        validate_download_dir_rules(Path::new(r"C:\"), &forbidden),
        Err(CoreError::InvalidPath(_))
    ));
    assert!(matches!(
        validate_download_dir_rules(
            Path::new(r"c:\users\halil\appdata\local\vela\bin"),
            &forbidden
        ),
        Err(CoreError::InvalidPath(_))
    ));
    assert!(matches!(
        validate_download_dir_rules(Path::new(r"C:\Windows\System32"), &forbidden),
        Err(CoreError::InvalidPath(_))
    ));

    assert!(
        validate_download_dir_rules(Path::new(r"C:\Users\Halil\Downloads\Vela"), &forbidden)
            .is_ok()
    );
}

#[cfg(unix)]
#[test]
fn rejects_unsafe_unix_download_directories() {
    use vela_core::path::SafeDownloadDir;

    let forbidden = [
        Path::new("/home/halil/.local"),
        Path::new("/home/halil/.config"),
        Path::new("/home/halil/.cache"),
    ];
    for bad in [
        "",
        "relative/dir",
        "/",
        "/etc",
        "/etc/vela",
        "/usr/bin",
        "/home/halil/Downloads/../Windows",
        "/home/halil/./Downloads",
        "/home/halil/Downloads/bad\0path",
        "/home/halil/.local/share/Vela/tmp",
        "/home/halil/.config/autostart",
    ] {
        let err = validate_download_dir_rules(Path::new(bad), &forbidden);
        assert!(
            matches!(err, Err(CoreError::InvalidPath(_))),
            "expected invalid unix path for {bad:?}"
        );
    }

    assert!(
        validate_download_dir_rules(Path::new("/home/halil/Downloads/Vela"), &forbidden).is_ok()
    );
    let trimmed =
        SafeDownloadDir::parse(Path::new("  /home/halil/İndirilenler/Vela/  "), &forbidden)
            .expect("valid unix dir");
    assert_eq!(
        trimmed.as_path(),
        Path::new("/home/halil/İndirilenler/Vela/")
    );
    assert!(
        SafeDownloadDir::parse(Path::new("/home/halil/.local/share/Vela/"), &forbidden).is_err()
    );
}

#[cfg(windows)]
#[test]
fn rejects_trailing_dots_and_spaces_in_directory_segments() {
    use vela_core::path::SafeDownloadDir;

    let windows_dir = Path::new(r"C:\Windows");
    let forbidden = [windows_dir];

    for bad in [
        r"C:\Windows.\TempVela",
        r"C:\Windows \TempVela",
        r"C:\\Windows",
        r"C:\\Windows\\System32",
        r"C:\Users\Halil\Downloads.\Vela",
        r"C:\Users\Halil\Downloads \Vela",
    ] {
        assert!(
            matches!(
                SafeDownloadDir::parse(Path::new(bad), &forbidden),
                Err(CoreError::InvalidPath(_))
            ),
            "expected invalid path for {bad:?}"
        );
    }

    let trimmed =
        SafeDownloadDir::parse(Path::new(r"  C:\Users\Halil\Downloads\Vela  "), &forbidden)
            .unwrap();
    assert_eq!(
        trimmed.as_path(),
        Path::new(r"C:\Users\Halil\Downloads\Vela")
    );
}

#[test]
fn strips_bidi_and_zero_width_chars_from_filenames() {
    let spoofed = "video\u{202E}4pm.exe\u{200B}\u{FEFF}";
    let clean = SanitizedFilename::from_raw(spoofed);
    assert!(!clean.as_str().contains('\u{202E}'));
    assert!(!clean.as_str().contains('\u{200B}'));
    assert!(!clean.as_str().contains('\u{FEFF}'));
    assert_eq!(clean.as_str(), "video4pm.exe");
}

#[test]
fn deduplicates_repeated_seo_title_halves_and_trailing_phrases() {
    let doubled = "MINDHUNTER 1.Sezon 1.Bölüm izle - Dizigom Full HD 1080p Dizi izle Dizigom Full HD 1080p Dizi izle";
    let clean = SanitizedFilename::from_raw(doubled);
    assert_eq!(
        clean.as_str(),
        "MINDHUNTER 1.Sezon 1.Bölüm izle - Dizigom Full HD 1080p Dizi izle"
    );

    let piped = SanitizedFilename::from_raw("Film | Film");
    assert_eq!(piped.as_str(), "Film");

    let normal = SanitizedFilename::from_raw("Dune Part One (2021)");
    assert_eq!(normal.as_str(), "Dune Part One (2021)");
}

#[test]
fn limits_unicode_stem_bytes_without_splitting_a_character() {
    let title = SanitizedFilename::from_raw(&"ğ🎥".repeat(60));
    assert!(title.as_str().len() <= 180);
    assert!(title.as_str().starts_with("ğ🎥"));
}

#[test]
fn windows_budget_counts_surrogate_pairs_suffixes_and_reserved_names() {
    let title = SanitizedFilename::from_raw("🎥".repeat(40).as_str());
    let shortened = title.output_stem(Some(210)).expect("space for stem");
    assert!(
        shortened.encode_utf16().count() + 210 + 1 + " (9999).abcdefghijklmnop_9999.srt".len()
            <= 259
    );
    assert!(title.output_stem(Some(255)).is_err());
    let reserved = SanitizedFilename::from_raw("CONcert");
    assert_ne!(reserved.output_stem(Some(222)).expect("shortened"), "CON");
}

#[test]
fn reserved_prefix_is_included_in_the_utf8_budget() {
    let title = SanitizedFilename::from_raw(&format!("con.{}", "ğ".repeat(88)));
    assert!(title.as_str().starts_with("_con."));
    assert!(title.as_str().len() <= 180);
}
