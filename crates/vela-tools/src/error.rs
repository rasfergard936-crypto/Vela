use thiserror::Error;
use vela_core::error::CoreError;

#[derive(Debug, Error)]
pub enum ToolError {
    #[error(transparent)]
    Core(#[from] CoreError),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("JSON parse error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("ZIP archive error: {0}")]
    Zip(#[from] zip::result::ZipError),

    #[error("Win32 error: {0}")]
    Win32(String),

    #[error("required tool missing: {0}")]
    ToolMissing(String),

    #[error("untrusted download host or scheme: {0}")]
    UntrustedHost(String),

    #[error("SHA-256 checksum mismatch for {file}: expected {expected}, actual {actual}")]
    ChecksumMismatch {
        file: String,
        expected: String,
        actual: String,
    },

    #[error("DRM protected media: {0}")]
    DrmProtected(String),

    #[error("external process failed: {0}")]
    ProcessFailed(String),

    #[error("external process timed out after {secs}s: {tool}")]
    Timeout { tool: String, secs: u64 },

    #[error("media verification failed: {0}")]
    VerificationFailed(String),

    #[error("external tool operation paused")]
    Paused,

    #[error("external tool operation cancelled")]
    Cancelled,
}
