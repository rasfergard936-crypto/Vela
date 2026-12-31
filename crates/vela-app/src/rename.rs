use std::collections::HashSet;
use std::path::{Path, PathBuf};

use vela_core::path::SanitizedFilename;
use vela_core::state::JobState;
use vela_engine::output_path::{move_sidecar, rename_media_file};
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

    if job.delivery_pending
        || matches!(
            job.state,
            JobState::Queued
                | JobState::Resolving
                | JobState::Downloading
                | JobState::RateLimited { .. }
                | JobState::Muxing
                | JobState::Verifying
        )
    {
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

    let final_target = rename_media_file(existing_path, &clean_stem)
        .map_err(|e| format!("Dosya yeniden adlandırılamadı: {e}"))?;

    if let (Some(old_s), Some(new_s)) = (
        old_stem,
        final_target
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned()),
    ) {
        if old_s != new_s {
            rename_matching_sidecars(parent, &old_s, &final_target);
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

fn rename_matching_sidecars(parent: &Path, old_stem: &str, media: &Path) {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    let prefix = format!("{old_stem}.");
    // Snapshot before moving so a new name sharing the prefix is never processed twice.
    let paths: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
    for path in paths {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some((start, suffix)) = name.split_at_checked(prefix.len()) else {
            continue;
        };
        if start != prefix && !(case_insensitive_fs() && start.eq_ignore_ascii_case(&prefix)) {
            continue;
        }
        let Some((lang, ext)) = suffix.rsplit_once('.') else {
            continue;
        };
        let ext = ext.to_ascii_lowercase();
        if !matches!(ext.as_str(), "srt" | "vtt")
            || lang.is_empty()
            || !lang
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            continue;
        }
        if let Err(err) = move_sidecar(&path, media, lang, &ext) {
            tracing::warn!(error = %err, "failed to rename sidecar subtitle");
        }
    }
}
