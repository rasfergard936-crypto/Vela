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
    let clean_stem = strip_matching_extension(clean, ext);
    let old_stem = existing_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned());

    let direct_target = parent.join(format!("{}.{}", clean_stem.as_str(), ext));
    let final_target = if paths_refer_to_same_name(existing_path, &direct_target) {
        if existing_path != direct_target {
            std::fs::rename(existing_path, &direct_target)
                .map_err(|e| format!("Dosya yeniden adlandırılamadı: {e}"))?;
        }
        direct_target
    } else {
        let unique_target = allocate_unique_output_path(parent, &clean_stem, ext);
        std::fs::rename(existing_path, &unique_target)
            .map_err(|e| format!("Dosya yeniden adlandırılamadı: {e}"))?;
        unique_target
    };

    if let (Some(old_s), Some(new_s)) = (
        old_stem,
        final_target
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned()),
    ) {
        if old_s != new_s {
            rename_matching_sidecar_srts(parent, &old_s, &new_s);
        }
    }

    Ok(final_target)
}

fn strip_matching_extension(clean: &SanitizedFilename, ext: &str) -> SanitizedFilename {
    let suffix = format!(".{ext}");
    let raw = clean.as_str();
    let Some(split) = raw.len().checked_sub(suffix.len()) else {
        return clean.clone();
    };
    let has_matching_suffix =
        raw.len() > suffix.len() && raw.as_bytes()[split..].eq_ignore_ascii_case(suffix.as_bytes());
    if has_matching_suffix {
        let stem = raw[..split].trim_matches([' ', '.']);
        if !stem.is_empty() {
            return SanitizedFilename::from_raw(stem);
        }
    }
    clean.clone()
}

fn case_insensitive_fs() -> bool {
    cfg!(any(windows, target_os = "macos"))
}

fn rename_matching_sidecar_srts(parent: &Path, old_stem: &str, new_stem: &str) {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    let old_prefix = format!("{old_stem}.");
    let old_prefix_lower = old_prefix.to_lowercase();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let lower = name.to_lowercase();
        let matches_stem = if case_insensitive_fs() {
            lower.starts_with(&old_prefix_lower) && lower.ends_with(".srt")
        } else {
            name.starts_with(&old_prefix) && name.ends_with(".srt")
        };
        if !matches_stem {
            continue;
        }
        let Some(suffix_with_ext) = name.get(old_stem.len()..) else {
            continue;
        };
        if suffix_with_ext.len() <= ".srt".len() + 1 {
            continue;
        }
        let target = parent.join(format!("{new_stem}{suffix_with_ext}"));
        if !target.exists() {
            if let Err(err) = std::fs::rename(&path, &target) {
                tracing::warn!(from = %path.display(), to = %target.display(), error = %err, "failed to rename sidecar subtitle");
            }
        }
    }
}

fn paths_refer_to_same_name(a: &Path, b: &Path) -> bool {
    if case_insensitive_fs() {
        a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
    } else {
        a == b
    }
}
