use thiserror::Error;
use vela_core::error::CoreError;

#[derive(Debug, Error)]
pub enum EngineError {
    #[error(transparent)]
    Core(#[from] CoreError),

    #[error(transparent)]
    Tool(vela_tools::error::ToolError),

    #[error("HTTP transport error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("unexpected HTTP status {status} for {url}")]
    HttpStatus { status: u16, url: String },

    #[error("rate limit retries exhausted for {url}")]
    RateLimitExhausted { url: String },

    #[error("content length mismatch for {url}: expected {expected} bytes, got {actual}")]
    ContentLengthMismatch {
        url: String,
        expected: u64,
        actual: u64,
    },

    #[error("Videonun bir bölümü eksik. Dosya tamamlanmış olarak kaydedilmedi.")]
    IncompleteMedia,

    #[error("AES-128 decryption failed: {0}")]
    Decryption(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("stream aborted: {0}")]
    StreamAborted(String),

    #[error("insufficient disk space: {available_bytes} bytes available, {required_bytes} bytes required")]
    InsufficientDiskSpace {
        available_bytes: u64,
        required_bytes: u64,
    },

    #[error(transparent)]
    Store(#[from] vela_store::StoreError),

    #[error("Teslim kaydı tamamlanamadı. Vela’yı yeniden açtığınızda dosya kontrol edilecek.")]
    DeliveryPending,

    #[error("download paused")]
    Paused,

    #[error("download cancelled")]
    Cancelled,
}

impl From<vela_tools::error::ToolError> for EngineError {
    fn from(err: vela_tools::error::ToolError) -> Self {
        match err {
            vela_tools::error::ToolError::Paused => Self::Paused,
            vela_tools::error::ToolError::Cancelled => Self::Cancelled,
            other => Self::Tool(other),
        }
    }
}
