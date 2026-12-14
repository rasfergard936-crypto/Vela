use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    DrmProtected,
    InvalidUrl,
    ManifestInvalid,
    NetworkFailed,
    RateLimitExhausted,
    IntegrityMismatch,
    DecryptionFailed,
    MuxFailed,
    VerifyFailed,
    IoFailed,
    Cancelled,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum CoreError {
    #[error("invalid URL: {0}")]
    InvalidUrl(String),

    #[error("unsafe URL scheme: {0}")]
    UnsafeScheme(String),

    #[error("URL contains forbidden control characters")]
    ForbiddenControlChar,

    #[error("URL is missing a host")]
    MissingHost,

    #[error("invalid state transition from {from} on event {event}")]
    InvalidTransition { from: String, event: String },

    #[error("manifest parse error: {0}")]
    ManifestParseError(String),

    #[error("manifest security violation: {0}")]
    ManifestSecurityViolation(String),

    #[error("DRM protected stream detected: {0}")]
    DrmProtected(String),

    #[error("invalid AES-128 IV: {0}")]
    InvalidIv(String),
}
