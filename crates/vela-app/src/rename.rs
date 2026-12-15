use std::collections::HashSet;
use std::path::{Path, PathBuf};

use vela_core::path::SanitizedFilename;
use vela_core::state::JobState;
use vela_engine::output_path::allocate_unique_output_path;
use vela_store::models::JobRecord;
use vela_store::Store;

use crate::state::ResolvedEntry;

pub fn sanitize_non_empty_title(raw_name: &str) -> Result<SanitizedFilename, String> {
    if raw_name.trim().is_empty() {
        return Err("Dosya adı boş olamaz.".to_string());
    }
    Ok(SanitizedFilename::from_raw(raw_name))
}

pub fn apply_resolved_rename(
    entry: &mut ResolvedEntry,
    raw_name: &str,
) -> Result<SanitizedFilename, String> {
    let clean = sanitize_non_empty_title(raw_name)?;
    entry.media.title = clean.as_str().to_string();
    entry.media.sanitized_title = clean.clone();
    Ok(clean)
}

pub fn rename_persisted_job(
    store: &Store,
    active_job_ids: &HashSet<String>,
    job_id: &str,
    raw_name: &str,
) -> Result<JobRecord, String> {
    if active_job_ids.contains(job_id) {
        return Err("Aktif indirme devam ederken dosya adı değiştirilemez.".to_string());
    }
    let clean = sanitize_non_empty_title(raw_name)?;
    let job = store.get_job(job_id).map_err(|e| e.to_string())?;

    if matches!(
        job.state,
        JobState::Queued
            | JobState::Resolving
            | JobState::Downloading
            | JobState::RateLimited { .. }
            | JobState::Muxing
            | JobState::Verifying
    ) {
        return Err("Aktif indirme devam ederken dosya adı değiştirilemez.".to_string());
    }

    if let Some(existing_path_str) = job.output_path.as_deref() {
        let existing_path = PathBuf::from(existing_path_str);
        if existing_path.is_file() {
            let new_path = rename_file_on_disk(&existing_path, &clean, &job)?;
            let new_path_str = new_path.to_string_lossy().into_owned();
            store
                .update_job_title_and_path(job_id, clean.as_str(), &new_path_str)
                .map_err(|e| e.to_string())?;
            return store.get_job(job_id).map_err(|e| e.to_string());
        }
    }

    store
        .update_job_title(job_id, clean.as_str())
        .map_err(|e| e.to_string())?;
    store.get_job(job_id).map_err(|e| e.to_string())
}

fn rename_file_on_disk(
    existing_path: &Path,
    clean: &SanitizedFilename,
    job: &JobRecord,
) -> Result<PathBuf, String> {
    let parent = existing_path
        .parent()
        .unwrap_or_else(|| Path::new(&job.output_dir));
    let ext = existing_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_else(|| job.format_profile.target_container().extension());

    let direct_target = parent.join(format!("{}.{}", clean.as_str(), ext));
    if paths_match_ignore_case(existing_path, &direct_target) {
        if existing_path != direct_target {
            std::fs::rename(existing_path, &direct_target)
                .map_err(|e| format!("Dosya yeniden adlandırılamadı: {e}"))?;
        }
        return Ok(direct_target);
    }

    let unique_target = allocate_unique_output_path(parent, clean, ext);
    std::fs::rename(existing_path, &unique_target)
        .map_err(|e| format!("Dosya yeniden adlandırılamadı: {e}"))?;
    Ok(unique_target)
}

fn paths_match_ignore_case(a: &Path, b: &Path) -> bool {
    a.to_string_lossy()
        .eq_ignore_ascii_case(&b.to_string_lossy())
}
