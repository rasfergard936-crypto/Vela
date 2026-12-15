use std::path::Path;

use vela_tools::win_job::available_disk_space_bytes;

use crate::error::EngineError;

const SAFETY_OVERHEAD_BYTES: u64 = 64 * 1024 * 1024;
const UNKNOWN_ESTIMATE_MIN_BYTES: u64 = 128 * 1024 * 1024;

pub fn compute_required_disk_bytes(estimated_media_bytes: Option<u64>) -> u64 {
    match estimated_media_bytes {
        Some(est) if est > 0 => est.saturating_mul(2).saturating_add(SAFETY_OVERHEAD_BYTES),
        _ => UNKNOWN_ESTIMATE_MIN_BYTES,
    }
}

pub fn check_disk_space_against(
    available_bytes: u64,
    estimated_media_bytes: Option<u64>,
) -> Result<(), EngineError> {
    let required_bytes = compute_required_disk_bytes(estimated_media_bytes);
    if available_bytes < required_bytes {
        return Err(EngineError::InsufficientDiskSpace {
            available_bytes,
            required_bytes,
        });
    }
    Ok(())
}

pub fn check_output_dir_disk_space(
    output_dir: &Path,
    estimated_media_bytes: Option<u64>,
) -> Result<u64, EngineError> {
    let available = available_disk_space_bytes(output_dir)?;
    check_disk_space_against(available, estimated_media_bytes)?;
    Ok(available)
}
