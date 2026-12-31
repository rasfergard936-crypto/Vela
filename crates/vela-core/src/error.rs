use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    DrmProtected,
    InvalidUrl,
    InvalidPath,
    ResolveFailed,
    ManifestInvalid,
    NoPlayableFormat,
    NetworkFailed,
    RateLimitExhausted,
    IntegrityMismatch,
    DecryptionFailed,
    ToolFailed,
    MuxFailed,
    VerifyFailed,
    IoFailed,
    InsufficientDiskSpace,
    Cancelled,
}

impl ErrorCode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::DrmProtected => "drm_protected",
            Self::InvalidUrl => "invalid_url",
            Self::InvalidPath => "invalid_path",
            Self::ResolveFailed => "resolve_failed",
            Self::ManifestInvalid => "manifest_invalid",
            Self::NoPlayableFormat => "no_playable_format",
            Self::NetworkFailed => "network_failed",
            Self::RateLimitExhausted => "rate_limit_exhausted",
            Self::IntegrityMismatch => "integrity_mismatch",
            Self::DecryptionFailed => "decryption_failed",
            Self::ToolFailed => "tool_failed",
            Self::MuxFailed => "mux_failed",
            Self::VerifyFailed => "verify_failed",
            Self::IoFailed => "io_failed",
            Self::InsufficientDiskSpace => "insufficient_disk_space",
            Self::Cancelled => "cancelled",
        }
    }
}

impl FromStr for ErrorCode {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "drm_protected" => Ok(Self::DrmProtected),
            "invalid_url" => Ok(Self::InvalidUrl),
            "invalid_path" => Ok(Self::InvalidPath),
            "resolve_failed" => Ok(Self::ResolveFailed),
            "manifest_invalid" => Ok(Self::ManifestInvalid),
            "no_playable_format" => Ok(Self::NoPlayableFormat),
            "network_failed" => Ok(Self::NetworkFailed),
            "rate_limit_exhausted" => Ok(Self::RateLimitExhausted),
            "integrity_mismatch" => Ok(Self::IntegrityMismatch),
            "decryption_failed" => Ok(Self::DecryptionFailed),
            "tool_failed" => Ok(Self::ToolFailed),
            "mux_failed" => Ok(Self::MuxFailed),
            "verify_failed" => Ok(Self::VerifyFailed),
            "io_failed" => Ok(Self::IoFailed),
            "insufficient_disk_space" => Ok(Self::InsufficientDiskSpace),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(CoreError::InvalidStateData(format!(
                "unknown error code: {other}"
            ))),
        }
    }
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

    #[error("invalid path: {0}")]
    InvalidPath(String),

    #[error("invalid state transition from {from} on event {event}")]
    InvalidTransition { from: String, event: String },

    #[error("invalid persisted state data: {0}")]
    InvalidStateData(String),

    #[error("Yayın henüz tamamlanmamış olabilir. Yayın bittiğinde tekrar deneyin.")]
    UnfinishedStream,

    #[error(
        "Bu video birden fazla bölümden oluşuyor. Vela bu bölümleri henüz birlikte indiremiyor."
    )]
    MultipleDashPeriods,

    #[error("manifest parse error: {0}")]
    ManifestParseError(String),

    #[error("manifest security violation: {0}")]
    ManifestSecurityViolation(String),

    #[error("DRM protected stream detected: {0}")]
    DrmProtected(String),

    #[error("no playable format found: {0}")]
    NoPlayableFormat(String),

    #[error("invalid AES-128 IV: {0}")]
    InvalidIv(String),
}
