use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use tempfile::TempPath;
use tokio::sync::watch;

use crate::error::EngineError;
use crate::rate_control::StopSignal;
use vela_core::error::CoreError;
use vela_core::path::{validate_download_dir_rules, SafeDownloadDir, SanitizedFilename};

pub fn parse_safe_output_dir(dir: &Path) -> Result<SafeDownloadDir, CoreError> {
    let owned = forbidden_output_prefixes();
    let refs: Vec<&Path> = owned.iter().map(PathBuf::as_path).collect();
    SafeDownloadDir::parse(dir, &refs)
}

/// System and application directories that must never be used as a download target.
fn forbidden_output_prefixes() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let mut owned = Vec::new();
        for var in ["SystemRoot", "ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(val) = std::env::var_os(var) {
                owned.push(PathBuf::from(val));
            }
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            owned.push(PathBuf::from(local).join("Vela"));
        }
        if let Some(appdata) = std::env::var_os("APPDATA") {
            owned.push(
                PathBuf::from(appdata)
                    .join("Microsoft")
                    .join("Windows")
                    .join("Start Menu")
                    .join("Programs")
                    .join("Startup"),
            );
        }
        owned
    }

    #[cfg(not(windows))]
    {
        let mut owned = Vec::new();
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            let home = PathBuf::from(home);
            owned.push(home.join(".local"));
            owned.push(home.join(".config"));
            owned.push(home.join(".cache"));
        }
        if let Some(data) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            owned.push(PathBuf::from(data).join("Vela"));
        }
        if let Some(config) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            let config = PathBuf::from(config);
            owned.push(config.join("vela"));
            owned.push(config.join("autostart"));
        }
        owned
    }
}

pub fn validate_safe_output_dir(dir: &Path) -> Result<(), CoreError> {
    let _ = parse_safe_output_dir(dir)?;
    let _ = validate_download_dir_rules;
    Ok(())
}

const MAX_NAMES: u32 = 9999;

fn extension(path: &Path) -> io::Result<&str> {
    path.extension()
        .and_then(|s| s.to_str())
        .filter(|s| (1..=16).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric()))
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "Geçersiz dosya uzantısı."))
}

pub(crate) fn regular_file(path: &Path) -> io::Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "Geçersiz çıktı dosyası.",
        ));
    }
    Ok(meta)
}

// The caller retains ownership on failure, including for existing files in the archive.
pub(crate) fn move_no_replace(source: &Path, dest: &Path) -> io::Result<()> {
    let mut path = TempPath::try_from_path(source)?;
    path.disable_cleanup(true);
    let mut retries = 0;
    loop {
        match path.persist_noclobber(dest) {
            Ok(()) => return Ok(()),
            Err(err)
                if cfg!(windows)
                    && retries < 5
                    && matches!(err.error.raw_os_error(), Some(32 | 33)) =>
            {
                path = err.path;
                retries += 1;
                std::thread::sleep(std::time::Duration::from_millis(20 * retries));
            }
            Err(err) => {
                #[cfg(windows)]
                let _ = err.path.keep();
                return Err(err.error);
            }
        }
    }
}

fn deliver(
    source: &Path,
    mut candidate: impl FnMut(u32) -> PathBuf,
    stop: Option<&watch::Receiver<StopSignal>>,
    mut before_move: impl FnMut(&Path) -> Result<(), EngineError>,
) -> Result<(PathBuf, bool), EngineError> {
    regular_file(source)?;
    for n in 0..MAX_NAMES {
        if stop.is_some_and(|s| *s.borrow() == StopSignal::Cancel) {
            return Err(EngineError::Cancelled);
        }
        let dest = candidate(n);
        if dest == source {
            return Ok((dest, false));
        }
        before_move(&dest)?;
        match move_no_replace(source, &dest) {
            Ok(()) => return Ok((dest, n != 0)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Err(io::Error::new(ErrorKind::AlreadyExists, "Boş dosya adı bulunamadı.").into())
}

pub(crate) fn deliver_media(
    source: &Path,
    dir: &Path,
    title: &SanitizedFilename,
    stop: Option<&watch::Receiver<StopSignal>>,
    before_move: impl FnMut(&Path) -> Result<(), EngineError>,
) -> Result<PathBuf, EngineError> {
    let ext = extension(source)?;
    let windows_units = cfg!(windows).then(|| dir.to_string_lossy().encode_utf16().count());
    let stem = title.output_stem(windows_units)?;
    let (dest, _) = deliver(
        source,
        |n| {
            if n == 0 {
                dir.join(format!("{stem}.{ext}"))
            } else {
                dir.join(format!("{stem} ({}).{ext}", n + 1))
            }
        },
        stop,
        before_move,
    )?;
    Ok(dest)
}

pub fn rename_media_file(source: &Path, title: &SanitizedFilename) -> Result<PathBuf, EngineError> {
    let dir = source.parent().unwrap_or_else(|| Path::new("."));
    deliver_media(source, dir, title, None, |_| Ok(()))
}

pub fn move_sidecar(
    source: &Path,
    media: &Path,
    lang: &str,
    ext: &str,
) -> Result<(PathBuf, bool), EngineError> {
    let lang = vela_core::path::sanitize_lang_tag(lang);
    if !matches!(ext, "srt" | "vtt") {
        return Err(io::Error::new(ErrorKind::InvalidInput, "Geçersiz altyazı uzantısı.").into());
    }
    deliver(
        source,
        |n| {
            if n == 0 {
                media.with_extension(format!("{lang}.{ext}"))
            } else {
                media.with_extension(format!("{lang}_{n}.{ext}"))
            }
        },
        None,
        |_| Ok(()),
    )
}

fn copy_to_temp(source: &Path, dir: &Path) -> io::Result<TempPath> {
    let meta = regular_file(source)?;
    let mut file = tempfile::Builder::new()
        .prefix(".vela_")
        .suffix(&format!(".{}", extension(source)?))
        .tempfile_in(dir)?;
    let bytes = io::copy(&mut fs::File::open(source)?, file.as_file_mut())?;
    if bytes != meta.len() {
        return Err(io::Error::new(
            ErrorKind::UnexpectedEof,
            "Dosya kopyalanamadı.",
        ));
    }
    file.as_file().sync_data()?;
    Ok(file.into_temp_path())
}

pub(crate) fn copy_sidecar(
    source: &Path,
    media: &Path,
    lang: &str,
    ext: &str,
) -> Result<(PathBuf, bool), EngineError> {
    let dir = media.parent().unwrap_or_else(|| Path::new("."));
    let mut temp = copy_to_temp(source, dir)?;
    let result = move_sidecar(&temp, media, lang, ext)?;
    temp.disable_cleanup(true);
    Ok(result)
}

/// Only a file in the job's own directory may be taken over and cleaned up.
pub(crate) async fn stage_media(source: PathBuf, work: &Path) -> Result<TempPath, EngineError> {
    let work = work.to_owned();
    tokio::task::spawn_blocking(move || {
        let dir = work
            .parent()
            .ok_or_else(|| io::Error::from(ErrorKind::InvalidInput))?;
        let metadata = regular_file(&source)?;
        #[cfg(unix)]
        let same_volume = {
            use std::os::unix::fs::MetadataExt;
            metadata.dev() == fs::metadata(dir)?.dev()
        };
        #[cfg(not(unix))]
        let same_volume = metadata.is_file();
        if source.parent() == Some(work.as_path()) && same_volume {
            TempPath::try_from_path(source)
        } else {
            copy_to_temp(&source, dir)
        }
    })
    .await
    .map_err(io::Error::other)?
    .map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_prevents_publication() -> Result<(), EngineError> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("stage.mp4");
        fs::write(&path, b"video")?;
        let (_tx, rx) = watch::channel(StopSignal::Cancel);
        let title = SanitizedFilename::from_raw("Film");
        let result = deliver_media(&path, dir.path(), &title, Some(&rx), |_| Ok(()));
        assert!(matches!(result, Err(EngineError::Cancelled)));
        assert!(!dir.path().join("Film.mp4").exists());
        assert_eq!(fs::read(path)?, b"video");
        Ok(())
    }

    #[tokio::test]
    async fn only_the_staged_copy_is_cleaned_up_after_failure() -> Result<(), EngineError> {
        let dir = tempfile::tempdir()?;
        let other = tempfile::tempdir()?;
        let original = other.path().join("source.mp4");
        fs::write(&original, b"original")?;
        let staged = stage_media(original.clone(), &dir.path().join(".vela_tmp_job")).await?;
        assert_eq!(staged.parent(), Some(dir.path()));
        assert_eq!(fs::read(&staged)?, b"original");
        let dest = dir.path().join("missing/video.mp4");
        let error = move_no_replace(&staged, &dest).expect_err("missing directory");
        assert_eq!(error.kind(), ErrorKind::NotFound);
        drop(staged);
        assert_eq!(fs::read_dir(dir.path())?.count(), 0);
        assert_eq!(fs::read(original)?, b"original");
        Ok(())
    }
}
