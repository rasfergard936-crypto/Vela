use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::EnvFilter;

const DEFAULT_MAX_BYTES: u64 = 5 * 1024 * 1024;
const DEFAULT_MAX_BACKUPS: usize = 5;

#[derive(Debug, Clone)]
pub struct RotatingLogConfig {
    pub log_dir: PathBuf,
    pub file_name: String,
    pub max_bytes: u64,
    pub max_backups: usize,
}

impl RotatingLogConfig {
    pub fn default_in_dir(log_dir: PathBuf) -> Self {
        Self {
            log_dir,
            file_name: "vela.log".to_string(),
            max_bytes: DEFAULT_MAX_BYTES,
            max_backups: DEFAULT_MAX_BACKUPS,
        }
    }
}

struct RotatingFileState {
    active_path: PathBuf,
    max_bytes: u64,
    max_backups: usize,
    current_size: u64,
    file: Option<File>,
}

impl RotatingFileState {
    fn open(cfg: RotatingLogConfig) -> io::Result<Self> {
        fs::create_dir_all(&cfg.log_dir)?;
        let active_path = cfg.log_dir.join(&cfg.file_name);
        let current_size = fs::metadata(&active_path).map_or(0, |m| m.len());
        let file = open_append(&active_path)?;
        Ok(Self {
            active_path,
            max_bytes: cfg.max_bytes.max(128),
            max_backups: cfg.max_backups.max(1),
            current_size,
            file: Some(file),
        })
    }

    fn write_all_and_flush(&mut self, buf: &[u8]) -> io::Result<()> {
        if self.current_size.saturating_add(buf.len() as u64) > self.max_bytes
            && self.current_size > 0
        {
            self.rotate()?;
        }
        let file = match self.file.as_mut() {
            Some(f) => f,
            None => {
                let reopened = open_append(&self.active_path)?;
                self.file = Some(reopened);
                self.file
                    .as_mut()
                    .ok_or_else(|| io::Error::other("log file missing"))?
            }
        };
        file.write_all(buf)?;
        file.flush()?;
        self.current_size = self.current_size.saturating_add(buf.len() as u64);
        Ok(())
    }

    fn rotate(&mut self) -> io::Result<()> {
        // Close active handle before renaming on Windows to avoid sharing violations.
        if let Some(mut f) = self.file.take() {
            let _ = f.flush();
        }

        let oldest = backup_path(&self.active_path, self.max_backups);
        if oldest.exists() {
            let _ = fs::remove_file(&oldest);
        }
        for idx in (1..self.max_backups).rev() {
            let src = backup_path(&self.active_path, idx);
            let dst = backup_path(&self.active_path, idx + 1);
            if src.exists() {
                let _ = fs::rename(&src, &dst);
            }
        }

        let first_backup = backup_path(&self.active_path, 1);
        if self.active_path.exists() && fs::rename(&self.active_path, &first_backup).is_err() {
            // Fallback: truncate active file in place so logging continues uninterrupted.
            let truncated = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&self.active_path)?;
            self.file = Some(truncated);
            self.current_size = 0;
            return Ok(());
        }

        self.file = Some(open_append(&self.active_path)?);
        self.current_size = 0;
        Ok(())
    }
}

fn open_append(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

fn backup_path(active_path: &Path, index: usize) -> PathBuf {
    let mut os = active_path.as_os_str().to_os_string();
    os.push(format!(".{index}"));
    PathBuf::from(os)
}

#[derive(Clone)]
pub struct RotatingFileWriter {
    inner: Arc<Mutex<RotatingFileState>>,
}

impl RotatingFileWriter {
    pub fn new(cfg: RotatingLogConfig) -> io::Result<Self> {
        let state = RotatingFileState::open(cfg)?;
        Ok(Self {
            inner: Arc::new(Mutex::new(state)),
        })
    }

    fn lock_state(&self) -> MutexGuard<'_, RotatingFileState> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }
}

pub struct RotatingGuard<'a> {
    guard: MutexGuard<'a, RotatingFileState>,
}

impl Write for RotatingGuard<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match std::str::from_utf8(buf) {
            Ok(text) => {
                let redacted = vela_core::bridge::redact_sensitive_log_text(text);
                self.guard.write_all_and_flush(redacted.as_bytes())?;
            }
            Err(_) => {
                self.guard.write_all_and_flush(buf)?;
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(f) = self.guard.file.as_mut() {
            f.flush()?;
        }
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for RotatingFileWriter {
    type Writer = RotatingGuard<'a>;

    fn make_writer(&'a self) -> Self::Writer {
        RotatingGuard {
            guard: self.lock_state(),
        }
    }
}

pub fn build_file_subscriber(writer: RotatingFileWriter) -> impl tracing::Subscriber + Send + Sync {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new(
            "warn,vela_app=info,vela_engine=info,vela_tools=info,vela_store=info,vela_core=info",
        )
    });
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_target(true)
        .with_writer(writer)
        .finish()
}

pub fn init_logging(log_dir: &Path) -> Result<PathBuf, io::Error> {
    let cfg = RotatingLogConfig::default_in_dir(log_dir.to_path_buf());
    let log_path = cfg.log_dir.join(&cfg.file_name);
    let writer = RotatingFileWriter::new(cfg)?;
    let _ = build_file_subscriber(writer).try_init();
    Ok(log_path)
}
