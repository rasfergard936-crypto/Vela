use thiserror::Error;
use vela_core::error::CoreError;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error(transparent)]
    Core(#[from] CoreError),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("filesystem error: {0}")]
    Io(#[from] std::io::Error),

    #[error("database mutex poisoned")]
    LockPoisoned,

    #[error("invalid persisted data: {0}")]
    InvalidData(String),

    #[error("record not found: {0}")]
    NotFound(String),
}
