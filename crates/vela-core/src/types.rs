use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::CoreError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormatProfile {
    #[default]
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

    pub fn is_audio_only(self) -> bool {
        matches!(self, Self::AudioMp3 | Self::AudioM4a)
    }

    pub fn target_container(self) -> OutputContainer {
        match self {
            Self::Mp4Universal => OutputContainer::Mp4,
            Self::MkvOriginal => OutputContainer::Mkv,
            Self::AudioMp3 => OutputContainer::Mp3,
            Self::AudioM4a => OutputContainer::M4a,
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
    Mp3,
    M4a,
}

impl OutputContainer {
    pub fn extension(&self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mkv => "mkv",
            Self::Mp3 => "mp3",
            Self::M4a => "m4a",
        }
    }

    pub fn is_audio_only(&self) -> bool {
        matches!(self, Self::Mp3 | Self::M4a)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeedProfile {
    #[default]
    Smart,
    Fast,
    Gentle,
}

impl SpeedProfile {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Smart => "smart",
            Self::Fast => "fast",
            Self::Gentle => "gentle",
        }
    }
}

impl FromStr for SpeedProfile {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "smart" => Ok(Self::Smart),
            "fast" => Ok(Self::Fast),
            "gentle" => Ok(Self::Gentle),
            other => Err(CoreError::InvalidStateData(format!(
                "unknown speed profile: {other}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TransferOptions {
    pub speed_profile: SpeedProfile,
    pub max_bandwidth_mbps: Option<u32>,
}

impl TransferOptions {
    pub fn max_bandwidth_bps(&self) -> Option<u64> {
        self.max_bandwidth_mbps
            .filter(|&mbps| mbps > 0)
            .map(|mbps| u64::from(mbps) * 1_048_576)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    Obsidian,
    Paper,
}

impl ThemeMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Obsidian => "obsidian",
            Self::Paper => "paper",
        }
    }
}

impl FromStr for ThemeMode {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "obsidian" => Ok(Self::Obsidian),
            "paper" => Ok(Self::Paper),
            other => Err(CoreError::InvalidStateData(format!(
                "unknown theme mode: {other}"
            ))),
        }
    }
}
