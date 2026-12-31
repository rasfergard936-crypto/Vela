#![forbid(unsafe_code)]

use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::CoreError;

pub mod bridge;
pub mod error;
pub mod manifest;
pub mod media_catalog;
pub(crate) mod media_catalog_dash;
pub mod media_catalog_external;
pub(crate) mod media_catalog_hls;
pub(crate) mod media_catalog_ytdlp;
pub(crate) mod media_scoring;
pub(crate) mod media_scoring_pick;
pub mod media_select;
pub mod media_types;
pub mod mp4_layout;
pub mod path;
pub mod platform;
pub mod progress;
pub mod segment_probe;
pub mod state;
pub mod subtitle;
pub mod tracks;
pub mod types;
pub mod url;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamKind {
    Video,
    Audio,
    Subtitle,
}

impl StreamKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Audio => "audio",
            Self::Subtitle => "subtitle",
        }
    }
}

impl FromStr for StreamKind {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "video" => Ok(Self::Video),
            "audio" => Ok(Self::Audio),
            "subtitle" => Ok(Self::Subtitle),
            other => Err(CoreError::InvalidStateData(format!(
                "unknown stream kind: {other}"
            ))),
        }
    }
}
