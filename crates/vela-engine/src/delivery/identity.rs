use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::time::UNIX_EPOCH;

use sha2::{Digest, Sha256};
use tokio::sync::watch;
use vela_store::PendingDelivery;

use crate::error::EngineError;
use crate::output_path::regular_file;
use crate::rate_control::StopSignal;

#[cfg(unix)]
fn file_id(file: &File) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata()?;
    Ok((m.dev(), m.ino()))
}

#[cfg(windows)]
fn file_id(file: &File) -> io::Result<(u64, u64)> {
    let info = winapi_util::file::information(file)?;
    Ok((info.volume_serial_number(), info.file_index()))
}

fn stamp(file: &File) -> io::Result<String> {
    let m = file.metadata()?;
    let (volume, id) = file_id(file)?;
    if !m.is_file() || id == 0 {
        return Err(io::Error::other("Dosya kimliği doğrulanamadı."));
    }
    let modified = m
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    Ok(format!("{volume}:{id}:{}:{}", m.len(), modified.as_nanos()))
}

pub(super) fn path_stamp(path: &Path) -> io::Result<String> {
    regular_file(path)?;
    stamp(&File::open(path)?)
}

// Hash once when journaling. Only interrupted deliveries are read again at startup.
pub(super) fn fingerprint(
    path: &Path,
    verified_bytes: u64,
    original: &str,
    stop: Option<&watch::Receiver<StopSignal>>,
) -> Result<String, EngineError> {
    let mut file = File::open(path)?;
    if stamp(&file)? != original || file.metadata()?.len() != verified_bytes {
        return Err(io::Error::other("Doğrulanan dosya değişti.").into());
    }
    let mut digest = Sha256::new();
    let mut buffer = vec![0_u8; 256 * 1024];
    let mut total = 0;
    loop {
        if stop.is_some_and(|s| *s.borrow() == StopSignal::Cancel) {
            return Err(EngineError::Cancelled);
        }
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        digest.update(&buffer[..n]);
    }
    if total != verified_bytes || path_stamp(path)? != original {
        return Err(io::Error::other("Teslim sırasında dosya değişti.").into());
    }
    Ok(format!("{original}:{:x}", digest.finalize()))
}

pub(super) fn matches_file(
    d: &PendingDelivery,
    path: &Path,
    hash: bool,
) -> Result<bool, EngineError> {
    let current = path_stamp(path)?;
    if !d
        .fingerprint
        .rsplit_once(':')
        .is_some_and(|(stamp, _)| stamp == current)
    {
        return Ok(false);
    }
    Ok(!hash || fingerprint(path, d.verified_bytes, &current, None)? == d.fingerprint)
}
