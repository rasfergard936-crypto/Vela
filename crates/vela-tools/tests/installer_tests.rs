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
async fn detects_existing_tools_in_bin_dir_without_network() {
    let dir = temp_dir("existing_tools").expect("create temp dir");
    let paths = ToolPaths::from_bin_dir(dir.clone());
    std::fs::create_dir_all(&paths.bin_dir).expect("create bin dir");
    std::fs::write(&paths.yt_dlp, b"stub-ytdlp").expect("write yt-dlp stub");
    std::fs::write(&paths.ffmpeg, b"stub-ffmpeg").expect("write ffmpeg stub");
    std::fs::write(&paths.ffprobe, b"stub-ffprobe").expect("write ffprobe stub");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for tool in [&paths.yt_dlp, &paths.ffmpeg, &paths.ffprobe] {
            std::fs::set_permissions(tool, std::fs::Permissions::from_mode(0o755))
                .expect("chmod stub tool");
        }
    }
    assert!(paths.status().all_ready());

    let ensured = ensure_tools_installed(&paths, None)
        .await
        .expect("ensure already installed");
    assert!(ensured.all_ready());
    assert_eq!(ensured.bin_dir, paths.bin_dir.to_string_lossy());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn platform_tool_layout_uses_expected_file_names() {
    let paths = ToolPaths::from_bin_dir(PathBuf::from("/tmp/vela-bin"));
    #[cfg(windows)]
    {
        assert!(paths.yt_dlp.ends_with("yt-dlp.exe"));
        assert!(paths.ffmpeg.ends_with("ffmpeg.exe"));
        assert!(paths.ffprobe.ends_with("ffprobe.exe"));
    }
    #[cfg(unix)]
    {
        assert!(paths.yt_dlp.ends_with("yt-dlp"));
        assert!(paths.ffmpeg.ends_with("ffmpeg"));
        assert!(paths.ffprobe.ends_with("ffprobe"));
    }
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
    #[cfg(windows)]
    assert!(
        FFMPEG_SOURCES.len() >= 2,
        "expected primary GitHub source and fallback source"
    );
    assert!(
        !FFMPEG_SOURCES.is_empty(),
        "expected at least one FFmpeg source"
    );

    let primary = FFMPEG_SOURCES[0];
    let primary_archive = SafeHttpUrl::parse(primary.archive_url).expect("primary archive url");
    assert!(
        primary_archive.host().eq_ignore_ascii_case("github.com"),
        "primary FFmpeg source should use GitHub Releases CDN"
    );

    for source in FFMPEG_SOURCES {
        let archive_url = SafeHttpUrl::parse(source.archive_url).expect("archive url");
        let sha_url = SafeHttpUrl::parse(source.sha_url).expect("sha url");
        assert!(validate_tool_download_url(&archive_url).is_ok());
        assert!(validate_tool_download_url(&sha_url).is_ok());
        assert!(!source.checksum_filename.is_empty());
    }

    let decoy_filename = if primary.checksum_filename.contains("win64") {
        "ffmpeg-master-latest-linux64-gpl.tar.xz"
    } else {
        "ffmpeg-master-latest-win64-gpl.zip"
    };
    assert_ne!(
        decoy_filename, primary.checksum_filename,
        "decoy asset must not collide with the primary platform asset on any OS"
    );

    let payload = b"btbn-ffmpeg-archive";
    let hex = format!("{:x}", Sha256::digest(payload));
    let btbn_manifest = format!(
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb  {decoy_filename}\n\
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

#[cfg(unix)]
#[test]
fn extracts_only_ffmpeg_and_ffprobe_from_tar_xz_with_executable_mode() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir("tar_xz_extract").expect("create temp dir");
    let mut tar_bytes = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar_bytes);
        for (name, data) in [
            (
                "ffmpeg-master-latest-linux64-gpl/bin/ffmpeg",
                b"ELF-FFMPEG".as_slice(),
            ),
            (
                "ffmpeg-master-latest-linux64-gpl/bin/ffprobe",
                b"ELF-FFPROBE".as_slice(),
            ),
            (
                "ffmpeg-master-latest-linux64-gpl/README.txt",
                b"ignore me".as_slice(),
            ),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, name, data)
                .expect("append tar entry");
        }
        builder.finish().expect("finish tar");
    }
    let mut encoder = xz2::write::XzEncoder::new(Vec::new(), 1);
    encoder.write_all(&tar_bytes).expect("encode xz");
    let xz_bytes = encoder.finish().expect("finish xz");

    vela_tools::installer::extract_ffmpeg_bins_from_tar_xz(&xz_bytes, &dir).expect("extract");
    assert_eq!(
        std::fs::read(dir.join("ffmpeg")).expect("read ffmpeg"),
        b"ELF-FFMPEG"
    );
    assert_eq!(
        std::fs::read(dir.join("ffprobe")).expect("read ffprobe"),
        b"ELF-FFPROBE"
    );
    for bin in ["ffmpeg", "ffprobe"] {
        let mode = std::fs::metadata(dir.join(bin))
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755, "{bin} should be executable");
    }
    assert!(!dir.join("README.txt").exists());

    // Corrupt archive must fail instead of producing empty tools.
    assert!(vela_tools::installer::extract_ffmpeg_bins_from_tar_xz(b"not-xz", &dir).is_err());
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
#[ignore = "downloads yt-dlp and FFmpeg from GitHub; run explicitly to provision a machine"]
async fn installs_tools_from_network_into_default_data_dir() {
    let paths = ToolPaths::default_data_dir().expect("default data dir paths");
    let status = ensure_tools_installed(&paths, None)
        .await
        .expect("install tools");
    assert!(
        status.all_ready(),
        "tools not ready after install: {status:?}"
    );
}
