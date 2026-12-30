use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use vela_core::platform::{FFMPEG_EXE_NAME, FFPROBE_EXE_NAME};
use xz2::read::XzDecoder;
use zip::ZipArchive;

use crate::error::ToolError;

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

/// Extracts `ffmpeg` and `ffprobe` from the BtbN `.tar.xz` Linux release archive.
pub fn extract_ffmpeg_bins_from_tar_xz(
    archive_bytes: &[u8],
    bin_dir: &Path,
) -> Result<(), ToolError> {
    std::fs::create_dir_all(bin_dir)?;
    let decoder = XzDecoder::new(Cursor::new(archive_bytes));
    let mut archive = tar::Archive::new(decoder);
    let mut found_ffmpeg = false;
    let mut found_ffprobe = false;

    for entry in archive.entries()? {
        let mut entry = entry?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path()?.into_owned();
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let target = if file_name == FFMPEG_EXE_NAME {
            found_ffmpeg = true;
            bin_dir.join(FFMPEG_EXE_NAME)
        } else if file_name == FFPROBE_EXE_NAME {
            found_ffprobe = true;
            bin_dir.join(FFPROBE_EXE_NAME)
        } else {
            continue;
        };

        let mut contents = Vec::new();
        entry.read_to_end(&mut contents)?;
        write_atomic_sync_exec(&target, &contents)?;
    }

    if !found_ffmpeg || !found_ffprobe {
        return Err(ToolError::ToolMissing(format!(
            "archive did not contain both {FFMPEG_EXE_NAME} and {FFPROBE_EXE_NAME}"
        )));
    }
    Ok(())
}

pub(crate) fn write_atomic_sync(target: &Path, data: &[u8]) -> std::io::Result<()> {
    write_atomic_sync_with_mode(target, data, false)
}

/// Atomically writes an executable tool binary (mode `0755` on Unix).
pub(crate) fn write_atomic_sync_exec(target: &Path, data: &[u8]) -> std::io::Result<()> {
    write_atomic_sync_with_mode(target, data, true)
}

fn write_atomic_sync_with_mode(
    target: &Path,
    data: &[u8],
    executable: bool,
) -> std::io::Result<()> {
    let mut part_os = target.as_os_str().to_os_string();
    part_os.push(".part");
    let part = PathBuf::from(part_os);
    std::fs::write(&part, data)?;
    #[cfg(unix)]
    if executable {
        use std::os::unix::fs::PermissionsExt;
        if let Err(err) = std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o755)) {
            let _ = std::fs::remove_file(&part);
            return Err(err);
        }
    }
    #[cfg(not(unix))]
    let _ = executable;
    for attempt in 0..6u32 {
        match std::fs::rename(&part, target) {
            Ok(()) => return Ok(()),
            Err(e) if attempt < 5 && crate::paths::is_retryable_rename_err(&e) => {
                std::thread::sleep(Duration::from_millis(20 * u64::from(attempt + 1)));
            }
            Err(e) => {
                let _ = std::fs::remove_file(&part);
                return Err(e);
            }
        }
    }
    Ok(())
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
