use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::watch;
use vela_core::url::SafeHttpUrl;
use zip::ZipArchive;

use crate::error::ToolError;
use crate::paths::{ToolPaths, ToolStatus};

const ALLOWED_TOOL_HOSTS: &[&str] = &[
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "www.gyan.dev",
    "gyan.dev",
];

const YTDLP_EXE_URL: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe";
const YTDLP_SUMS_URL: &str =
    "https://github.com/yt-dlp/yt-dlp/releases/latest/download/SHA2-256SUMS";
const FFMPEG_ZIP_URL: &str = "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip";
const FFMPEG_SHA_URL: &str =
    "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip.sha256";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolInstallProgress {
    pub step: String,
    pub percent: f64,
    pub done: bool,
}

pub fn validate_tool_download_url(url: &SafeHttpUrl) -> Result<(), ToolError> {
    if !url.scheme().eq_ignore_ascii_case("https") {
        return Err(ToolError::UntrustedHost(format!(
            "HTTPS is required, got {}",
            url.scheme()
        )));
    }
    let host = url.host();
    if !ALLOWED_TOOL_HOSTS
        .iter()
        .any(|allowed| host.eq_ignore_ascii_case(allowed))
    {
        return Err(ToolError::UntrustedHost(host.to_string()));
    }
    Ok(())
}

pub fn verify_sha256_constant_time(data: &[u8], expected_hex: &str) -> Result<(), ToolError> {
    let expected = decode_sha256_hex(expected_hex)?;
    let actual_bytes = Sha256::digest(data);
    if expected.ct_eq(actual_bytes.as_slice()).into() {
        Ok(())
    } else {
        Err(ToolError::ChecksumMismatch {
            file: "binary".to_string(),
            expected: expected_hex.trim().to_ascii_lowercase(),
            actual: format!("{actual_bytes:x}"),
        })
    }
}

pub fn parse_sha256_for_filename(text: &str, filename: &str) -> Result<String, ToolError> {
    let trimmed = text.trim();
    if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(trimmed.to_ascii_lowercase());
    }

    for line in trimmed.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 2 {
            let hash = parts[0].trim();
            let target = parts[1].trim_start_matches('*');
            let base = target.rsplit(['/', '\\']).next().unwrap_or(target);
            if base.eq_ignore_ascii_case(filename)
                && hash.len() == 64
                && hash.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Ok(hash.to_ascii_lowercase());
            }
        }
    }

    Err(ToolError::ChecksumMismatch {
        file: filename.to_string(),
        expected: "64-hex SHA-256".to_string(),
        actual: "not found in checksum manifest".to_string(),
    })
}

pub fn extract_ffmpeg_bins_from_zip(zip_bytes: &[u8], bin_dir: &Path) -> Result<(), ToolError> {
    std::fs::create_dir_all(bin_dir)?;
    let mut archive = ZipArchive::new(Cursor::new(zip_bytes))?;
    let mut found_ffmpeg = false;
    let mut found_ffprobe = false;

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let entry_name = entry.name().to_string();
        if entry_name.contains("..") || entry_name.starts_with(['/', '\\']) {
            return Err(ToolError::ProcessFailed(format!(
                "unsafe path in zip archive: {entry_name}"
            )));
        }
        if entry.is_dir() {
            continue;
        }
        let file_name = entry_name.rsplit(['/', '\\']).next().unwrap_or("");
        let target = if file_name.eq_ignore_ascii_case("ffmpeg.exe") {
            found_ffmpeg = true;
            bin_dir.join("ffmpeg.exe")
        } else if file_name.eq_ignore_ascii_case("ffprobe.exe") {
            found_ffprobe = true;
            bin_dir.join("ffprobe.exe")
        } else {
            continue;
        };

        let mut contents = Vec::new();
        entry.read_to_end(&mut contents)?;
        write_atomic_sync(&target, &contents)?;
    }

    if !found_ffmpeg || !found_ffprobe {
        return Err(ToolError::ToolMissing(
            "archive did not contain both ffmpeg.exe and ffprobe.exe".to_string(),
        ));
    }
    Ok(())
}

pub async fn ensure_tools_installed(
    paths: &ToolPaths,
    progress_tx: Option<&watch::Sender<ToolInstallProgress>>,
) -> Result<ToolStatus, ToolError> {
    let current = paths.status();
    if current.all_ready() {
        emit_progress(progress_tx, "Araçlar hazır", 100.0, true);
        return Ok(current);
    }

    tokio::fs::create_dir_all(&paths.bin_dir).await?;
    let client = Client::builder()
        .use_rustls_tls()
        .https_only(true)
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(120))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;

    if !current.yt_dlp_ready {
        emit_progress(progress_tx, "yt-dlp.exe indiriliyor...", 15.0, false);
        let sum_url = SafeHttpUrl::parse(YTDLP_SUMS_URL)?;
        let bin_url = SafeHttpUrl::parse(YTDLP_EXE_URL)?;
        let sums_bytes = fetch_allowlisted_bytes(&client, &sum_url).await?;
        let sums_text = String::from_utf8_lossy(&sums_bytes);
        let expected = parse_sha256_for_filename(&sums_text, "yt-dlp.exe")?;
        let exe_bytes = fetch_allowlisted_bytes(&client, &bin_url).await?;
        verify_sha256_constant_time(&exe_bytes, &expected)?;
        write_atomic_sync(&paths.yt_dlp, &exe_bytes)?;
    }

    if !current.ffmpeg_ready || !current.ffprobe_ready {
        emit_progress(progress_tx, "FFmpeg paketi indiriliyor...", 55.0, false);
        let sha_url = SafeHttpUrl::parse(FFMPEG_SHA_URL)?;
        let zip_url = SafeHttpUrl::parse(FFMPEG_ZIP_URL)?;
        let sha_bytes = fetch_allowlisted_bytes(&client, &sha_url).await?;
        let sha_text = String::from_utf8_lossy(&sha_bytes);
        let expected = parse_sha256_for_filename(&sha_text, "ffmpeg-release-essentials.zip")?;
        let zip_bytes = fetch_allowlisted_bytes(&client, &zip_url).await?;
        verify_sha256_constant_time(&zip_bytes, &expected)?;

        emit_progress(progress_tx, "FFmpeg çıkarılıyor...", 85.0, false);
        let bin_dir = paths.bin_dir.clone();
        tokio::task::spawn_blocking(move || extract_ffmpeg_bins_from_zip(&zip_bytes, &bin_dir))
            .await
            .map_err(|e| ToolError::ProcessFailed(e.to_string()))??;
    }

    let final_status = paths.status();
    if !final_status.all_ready() {
        return Err(ToolError::ToolMissing(
            "bazı araçlar kurulum sonrasında bulunamadı".to_string(),
        ));
    }
    emit_progress(progress_tx, "Araçlar hazır", 100.0, true);
    Ok(final_status)
}

async fn fetch_allowlisted_bytes(client: &Client, url: &SafeHttpUrl) -> Result<Vec<u8>, ToolError> {
    const MAX_REDIRECTS: usize = 6;
    let mut current = url.clone();

    for _ in 0..=MAX_REDIRECTS {
        validate_tool_download_url(&current)?;
        let resp = client.get(current.as_str()).send().await?;
        if resp.status().is_redirection() {
            if let Some(loc) = resp.headers().get(reqwest::header::LOCATION) {
                let loc_str = loc.to_str().map_err(|_| {
                    ToolError::ProcessFailed("non-UTF8 redirect Location".to_string())
                })?;
                current = current.resolve(loc_str)?;
                continue;
            }
        }
        if !resp.status().is_success() {
            return Err(ToolError::ProcessFailed(format!(
                "download failed ({}) from {}",
                resp.status().as_u16(),
                current
            )));
        }
        return Ok(resp.bytes().await?.to_vec());
    }

    Err(ToolError::ProcessFailed(format!(
        "exceeded redirect limit for {url}"
    )))
}

fn decode_sha256_hex(hex: &str) -> Result<[u8; 32], ToolError> {
    let clean = hex.trim();
    if clean.len() != 64 {
        return Err(ToolError::ChecksumMismatch {
            file: "sha256".to_string(),
            expected: "64 hex chars".to_string(),
            actual: format!("{} chars", clean.len()),
        });
    }
    let mut out = [0u8; 32];
    let (chunks, _) = clean.as_bytes().as_chunks::<2>();
    for (i, pair) in chunks.iter().enumerate() {
        let s = std::str::from_utf8(pair).map_err(|_| ToolError::ChecksumMismatch {
            file: "sha256".to_string(),
            expected: "hex".to_string(),
            actual: "non-utf8".to_string(),
        })?;
        out[i] = u8::from_str_radix(s, 16).map_err(|_| ToolError::ChecksumMismatch {
            file: "sha256".to_string(),
            expected: "hex".to_string(),
            actual: s.to_string(),
        })?;
    }
    Ok(out)
}

fn write_atomic_sync(target: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut part_os = target.as_os_str().to_os_string();
    part_os.push(".part");
    let part = PathBuf::from(part_os);
    std::fs::write(&part, data)?;
    for attempt in 0..6u32 {
        match std::fs::rename(&part, target) {
            Ok(()) => return Ok(()),
            Err(e)
                if attempt < 5
                    && matches!(
                        e.kind(),
                        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::WouldBlock
                    ) =>
            {
                std::thread::sleep(Duration::from_millis(20 * u64::from(attempt + 1)));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn emit_progress(
    tx: Option<&watch::Sender<ToolInstallProgress>>,
    step: &str,
    percent: f64,
    done: bool,
) {
    if let Some(sender) = tx {
        let _ = sender.send(ToolInstallProgress {
            step: step.to_string(),
            percent,
            done,
        });
    }
}
