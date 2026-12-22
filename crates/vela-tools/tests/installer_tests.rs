use std::io::Write;
use std::path::PathBuf;

use sha2::{Digest, Sha256};
use vela_core::url::SafeHttpUrl;
use vela_tools::error::ToolError;
use vela_tools::installer::{
    ensure_tools_installed, extract_ffmpeg_bins_from_zip, parse_sha256_for_filename,
    validate_tool_download_url, verify_sha256_constant_time, FFMPEG_SOURCES,
};
use vela_tools::paths::ToolPaths;
use zip::write::SimpleFileOptions;

fn temp_dir(label: &str) -> std::io::Result<PathBuf> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("vela_tools_{label}_{nanos}"));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[tokio::test]
async fn detects_existing_localappdata_tools_without_network() {
    let paths = ToolPaths::default_local_appdata().expect("localappdata paths");
    let status = paths.status();
    assert!(
        status.all_ready(),
        "expected pre-installed tools in {:?}",
        paths.bin_dir
    );

    let ensured = ensure_tools_installed(&paths, None)
        .await
        .expect("ensure already installed");
    assert!(ensured.all_ready());
}

#[test]
fn verifies_sha256_constant_time_and_parses_checksum_manifests() {
    let payload = b"vela-binary-payload-v1";
    let hex = format!("{:x}", Sha256::digest(payload));
    assert!(verify_sha256_constant_time(payload, &hex.to_uppercase()).is_ok());

    let wrong = "0".repeat(64);
    assert!(matches!(
        verify_sha256_constant_time(payload, &wrong),
        Err(ToolError::ChecksumMismatch { .. })
    ));

    let sums = format!(
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  yt-dlp_linux\n\
         {hex}  yt-dlp.exe\n"
    );
    let parsed = parse_sha256_for_filename(&sums, "yt-dlp.exe").expect("parse sum");
    assert_eq!(parsed, hex);
}

#[test]
fn enforces_strict_https_allowlisted_hosts() {
    let ok =
        SafeHttpUrl::parse("https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe")
            .expect("url");
    assert!(validate_tool_download_url(&ok).is_ok());

    let http = SafeHttpUrl::parse("http://github.com/yt-dlp.exe").expect("url");
    assert!(matches!(
        validate_tool_download_url(&http),
        Err(ToolError::UntrustedHost(_))
    ));

    let evil = SafeHttpUrl::parse("https://evil.example.com/yt-dlp.exe").expect("url");
    assert!(matches!(
        validate_tool_download_url(&evil),
        Err(ToolError::UntrustedHost(_))
    ));
}

#[test]
fn prioritizes_github_ffmpeg_source_with_valid_allowlisted_fallback() {
    assert!(
        FFMPEG_SOURCES.len() >= 2,
        "expected primary GitHub source and fallback source"
    );

    let primary = FFMPEG_SOURCES[0];
    let primary_zip = SafeHttpUrl::parse(primary.zip_url).expect("primary zip url");
    assert!(
        primary_zip.host().eq_ignore_ascii_case("github.com"),
        "primary FFmpeg source should use GitHub Releases CDN"
    );

    for source in FFMPEG_SOURCES {
        let zip_url = SafeHttpUrl::parse(source.zip_url).expect("zip url");
        let sha_url = SafeHttpUrl::parse(source.sha_url).expect("sha url");
        assert!(validate_tool_download_url(&zip_url).is_ok());
        assert!(validate_tool_download_url(&sha_url).is_ok());
        assert!(!source.checksum_filename.is_empty());
    }

    let payload = b"btbn-ffmpeg-archive";
    let hex = format!("{:x}", Sha256::digest(payload));
    let btbn_manifest = format!(
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb  ffmpeg-master-latest-linux64-gpl.tar.xz\n\
         {hex}  {}\n",
        primary.checksum_filename
    );
    let parsed = parse_sha256_for_filename(&btbn_manifest, primary.checksum_filename)
        .expect("parse btbn checksum");
    assert_eq!(parsed, hex);
}

#[test]
fn extracts_only_ffmpeg_and_ffprobe_and_rejects_zip_slip() {
    let dir = temp_dir("zip_extract").expect("create temp dir");
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut zw = zip::ZipWriter::new(&mut buf);
        zw.start_file(
            "ffmpeg-9.1-essentials/bin/ffmpeg.exe",
            SimpleFileOptions::default(),
        )
        .expect("start ffmpeg");
        zw.write_all(b"MZ-FFMPEG").expect("write ffmpeg");
        zw.start_file(
            "ffmpeg-9.1-essentials/bin/ffprobe.exe",
            SimpleFileOptions::default(),
        )
        .expect("start ffprobe");
        zw.write_all(b"MZ-FFPROBE").expect("write ffprobe");
        zw.start_file(
            "ffmpeg-9.1-essentials/README.txt",
            SimpleFileOptions::default(),
        )
        .expect("start readme");
        zw.write_all(b"ignore me").expect("write readme");
        zw.finish().expect("finish zip");
    }

    extract_ffmpeg_bins_from_zip(buf.get_ref(), &dir).expect("extract");
    assert_eq!(
        std::fs::read(dir.join("ffmpeg.exe")).expect("read ffmpeg"),
        b"MZ-FFMPEG"
    );
    assert_eq!(
        std::fs::read(dir.join("ffprobe.exe")).expect("read ffprobe"),
        b"MZ-FFPROBE"
    );
    assert!(!dir.join("README.txt").exists());

    // Zip slip attempt
    let mut evil_buf = std::io::Cursor::new(Vec::new());
    {
        let mut zw = zip::ZipWriter::new(&mut evil_buf);
        zw.start_file("../evil/ffmpeg.exe", SimpleFileOptions::default())
            .expect("start evil");
        zw.write_all(b"evil").expect("write evil");
        zw.finish().expect("finish evil");
    }
    assert!(extract_ffmpeg_bins_from_zip(evil_buf.get_ref(), &dir).is_err());

    let _ = std::fs::remove_dir_all(dir);
}
