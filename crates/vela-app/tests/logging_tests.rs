use std::path::{Path, PathBuf};

use tracing_subscriber::util::SubscriberInitExt;
use vela_app::logging::{build_file_subscriber, RotatingFileWriter, RotatingLogConfig};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("vela_log_{label}_{nanos}"));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn writes_structured_tracing_events_to_vela_log() {
    let temp = TempDirGuard::new("write").expect("temp dir");
    let writer =
        RotatingFileWriter::new(RotatingLogConfig::default_in_dir(temp.path().to_path_buf()))
            .expect("writer");
    let subscriber = build_file_subscriber(writer);

    let _guard = subscriber.set_default();
    tracing::info!(
        target: "vela_engine",
        job_id = "j1",
        from = "queued",
        to = "downloading",
        "state transition"
    );
    tracing::warn!(target: "vela_tools", line = "WARNING: test runtime notice", "yt-dlp warning");

    let log_path = temp.path().join("vela.log");
    assert!(log_path.is_file());
    let contents = std::fs::read_to_string(&log_path).expect("read log");
    assert!(contents.contains("j1"));
    assert!(contents.contains("downloading"));
    assert!(contents.contains("WARNING: test runtime notice"));
}

#[test]
fn rotates_vela_log_when_max_bytes_exceeded_and_prunes_old_backups() {
    let temp = TempDirGuard::new("rotate").expect("temp dir");
    let cfg = RotatingLogConfig {
        log_dir: temp.path().to_path_buf(),
        file_name: "vela.log".to_string(),
        max_bytes: 256,
        max_backups: 2,
    };
    let writer = RotatingFileWriter::new(cfg).expect("writer");
    let subscriber = build_file_subscriber(writer);

    let _guard = subscriber.set_default();
    for idx in 0..24 {
        tracing::info!(
            target: "vela_app",
            iteration = idx,
            payload = "rotation_check_payload_0123456789abcdef",
            "log entry"
        );
    }

    let active = temp.path().join("vela.log");
    let b1 = temp.path().join("vela.log.1");
    let b2 = temp.path().join("vela.log.2");
    let b3 = temp.path().join("vela.log.3");

    assert!(active.is_file());
    assert!(std::fs::metadata(&active).expect("active meta").len() > 0);
    assert!(b1.is_file());
    assert!(b2.is_file());
    assert!(!b3.exists());
}
