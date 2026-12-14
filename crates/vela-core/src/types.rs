use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::CoreError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormatProfile {
    Mp4Universal,
    MkvOriginal,
    AudioMp3,
    AudioM4a,
}

impl FormatProfile {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Mp4Universal => "mp4_universal",
            Self::MkvOriginal => "mkv_original",
            Self::AudioMp3 => "audio_mp3",
            Self::AudioM4a => "audio_m4a",
        }
    }
}

impl FromStr for FormatProfile {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "mp4_universal" => Ok(Self::Mp4Universal),
            "mkv_original" => Ok(Self::MkvOriginal),
            "audio_mp3" => Ok(Self::AudioMp3),
            "audio_m4a" => Ok(Self::AudioM4a),
            other => Err(CoreError::InvalidStateData(format!(
                "unknown format profile: {other}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineKind {
    NativeHls,
    NativeDash,
    NativeDirect,
    YtdlpFallback,
}

impl EngineKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NativeHls => "native_hls",
            Self::NativeDash => "native_dash",
            Self::NativeDirect => "native_direct",
            Self::YtdlpFallback => "ytdlp_fallback",
        }
    }
}

impl FromStr for EngineKind {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "native_hls" => Ok(Self::NativeHls),
            "native_dash" => Ok(Self::NativeDash),
            "native_direct" => Ok(Self::NativeDirect),
            "ytdlp_fallback" => Ok(Self::YtdlpFallback),
            other => Err(CoreError::InvalidStateData(format!(
                "unknown engine kind: {other}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SegmentState {
    Pending,
    Done,
    Failed,
}

impl SegmentState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }
}

impl FromStr for SegmentState {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pending" => Ok(Self::Pending),
            "done" => Ok(Self::Done),
            "failed" => Ok(Self::Failed),
            other => Err(CoreError::InvalidStateData(format!(
                "unknown segment state: {other}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputContainer {
    Mp4,
    Mkv,
}

impl OutputContainer {
    pub fn extension(&self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mkv => "mkv",
        }
    }
}
