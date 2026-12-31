mod identity;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use tempfile::TempPath;
use vela_core::state::JobState;
use vela_store::{models::JobRecord, PendingDelivery, Store};
use vela_tools::verifier::{verify_media_fast, VerifyExpectation};

use crate::error::EngineError;
use crate::output_path::{deliver_media, move_no_replace, parse_safe_output_dir, stage_media};
use crate::pipeline_types::PipelineContext;
use crate::subtitle_fetch::requested_subtitles;
use identity::{fingerprint, matches_file, path_stamp};

fn text(path: &Path) -> io::Result<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| io::Error::other("Dosya yolu kaydedilemedi."))
}

pub(crate) async fn verify_and_deliver(
    ctx: &PipelineContext,
    work_dir: &Path,
    source: PathBuf,
    expectation: VerifyExpectation,
) -> Result<PendingDelivery, EngineError> {
    let staged = stage_media(source, work_dir).await?;
    let original = path_stamp(&staged)?;
    let verified =
        verify_media_fast(&ctx.tools.ffprobe, &ctx.process_job, &staged, expectation).await?;
    let publication = Publication {
        store: ctx.store.clone(),
        job_id: ctx.job_id.clone(),
        dir: ctx.output_dir.clone(),
        title: ctx.media.sanitized_title.clone(),
        stop: ctx.stop_rx.clone(),
        subtitles: requested_subtitles(ctx) > 0,
    };
    tokio::task::spawn_blocking(move || publication.run(staged, original, verified.file_bytes))
        .await
        .map_err(|err| pending_error(&err))?
}

struct Publication {
    store: std::sync::Arc<Store>,
    job_id: String,
    dir: PathBuf,
    title: vela_core::path::SanitizedFilename,
    stop: tokio::sync::watch::Receiver<crate::rate_control::StopSignal>,
    subtitles: bool,
}

impl Publication {
    fn run(
        self,
        mut staged: TempPath,
        original: String,
        bytes: u64,
    ) -> Result<PendingDelivery, EngineError> {
        let mut d = PendingDelivery {
            job_id: self.job_id,
            staged_path: text(&staged)?,
            target_path: String::new(),
            verified_bytes: bytes,
            fingerprint: fingerprint(&staged, bytes, &original, Some(&self.stop))?,
            warning: self
                .subtitles
                .then(|| "Teslim yarıda kesildi. Altyazı dosyalarını kontrol edin.".into()),
        };
        let mut recorded = false;
        let result = deliver_media(
            &staged,
            &self.dir,
            &self.title,
            Some(&self.stop),
            |candidate| {
                if recorded {
                    self.store.retarget_delivery(&mut d, text(candidate)?)?;
                } else {
                    d.target_path = text(candidate)?;
                    self.store.begin_delivery(&d)?;
                    recorded = true;
                }
                Ok(())
            },
        );
        match result {
            Ok(_) => {
                staged.disable_cleanup(true);
                Ok(d)
            }
            Err(err) => {
                if recorded {
                    if let Err(db) = self.store.abandon_delivery(&d) {
                        staged.disable_cleanup(true);
                        return Err(pending_error(&db));
                    }
                }
                Err(err)
            }
        }
    }
}

fn pending_error(err: &dyn std::fmt::Display) -> EngineError {
    tracing::error!(error = %err, "delivery requires reconciliation");
    EngineError::DeliveryPending
}

pub(crate) fn finish(
    store: &Store,
    mut d: PendingDelivery,
    warning: Option<String>,
) -> Result<JobState, EngineError> {
    store
        .record_subtitle_result(&mut d, warning)
        .map_err(|e| pending_error(&e))?;
    if !matches_file(&d, Path::new(&d.target_path), false).map_err(|e| pending_error(&e))? {
        return Err(EngineError::DeliveryPending);
    }
    store.complete_delivery(&d).map_err(|e| pending_error(&e))
}

pub(crate) fn reconcile(store: &Store, job: &JobRecord) -> Result<(), EngineError> {
    let d = store
        .pending_delivery(&job.id)?
        .ok_or(EngineError::DeliveryPending)?;
    match reconcile_file(job, &d) {
        Ok(true) => {
            store.complete_delivery(&d)?;
            // Never recursively remove a folder that could have changed during a crash.
            let work = Path::new(&job.output_dir).join(format!(".vela_tmp_{}", job.id));
            let _ = fs::remove_dir(work);
        }
        other => {
            if let Err(err) = other {
                tracing::warn!(job_id = %job.id, error = %err, "could not confirm delivery ownership");
            }
            let name = Path::new(&d.target_path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("dosya");
            store.hold_delivery(&d, format!("“{name}” bu indirmeyle eşleştirilemedi. İndirme klasörünü kontrol edin. Dosyalar korundu."))?;
        }
    }
    Ok(())
}

fn reconcile_file(job: &JobRecord, d: &PendingDelivery) -> Result<bool, EngineError> {
    let dir = Path::new(&job.output_dir);
    parse_safe_output_dir(dir)?;
    let work = dir.join(format!(".vela_tmp_{}", job.id));
    let staged = Path::new(&d.staged_path);
    let target = Path::new(&d.target_path);
    if !dir.is_absolute()
        || target.parent() != Some(dir)
        || work.parent() != Some(dir)
        || staged == target
        || staged.extension() != target.extension()
    {
        return Ok(false);
    }
    match fs::symlink_metadata(target) {
        Ok(_) => return matches_file(d, target, true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
    }
    // Also allow a temporary copy staged on the destination volume.
    let local = staged.parent() == Some(work.as_path()) && fs::symlink_metadata(&work)?.is_dir();
    let copy = staged.parent() == Some(dir)
        && staged
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.starts_with(".vela_"));
    if !(local || copy) || !matches_file(d, staged, true)? {
        return Ok(false);
    }
    move_no_replace(staged, target)?;
    matches_file(d, target, false)
}
