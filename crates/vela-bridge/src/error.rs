use thiserror::Error;
use vela_core::error::CoreError;
use vela_store::StoreError;

#[derive(Debug, Error)]
pub enum BridgeError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error(transparent)]
    Core(#[from] CoreError),

    #[error(transparent)]
    Store(#[from] StoreError),

    #[error("unexpected EOF while reading native messaging frame")]
    UnexpectedEof,

    #[error("native messaging frame length is zero")]
    EmptyMessage,

    #[error("native messaging frame size {size} exceeds limit {limit} bytes")]
    MessageTooLarge { size: usize, limit: usize },

    #[error("registry operation failed: {0}")]
    Registry(String),

    #[error("failed to locate or launch Vela desktop executable: {0}")]
    Launch(String),
}
