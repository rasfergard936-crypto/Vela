use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::url::SafeHttpUrl;

#[derive(Debug, Clone, PartialEq)]
pub enum ValidatedManifest {
    Master(MasterPlaylist),
    Media(MediaPlaylist),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MasterPlaylist {
    pub variants: Vec<VariantStream>,
    pub audio_renditions: Vec<AudioRendition>,
    pub subtitle_renditions: Vec<SubtitleRendition>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariantStream {
    pub url: SafeHttpUrl,
    pub bandwidth: u64,
    pub resolution: Option<(u32, u32)>,
    pub codecs: Option<String>,
    pub audio_group: Option<String>,
    pub subtitles_group: Option<String>,
    pub paired_audio: Option<AudioRendition>,
    pub needs_separate_audio: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioRendition {
    pub url: SafeHttpUrl,
    pub group_id: String,
    pub name: String,
    pub language: Option<String>,
    pub is_default: bool,
    pub is_explicit_default: bool,
    pub characteristics: Option<String>,
    pub channels: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleRendition {
    pub url: SafeHttpUrl,
    pub group_id: String,
    pub name: String,
    pub language: Option<String>,
    pub is_default: bool,
    pub is_forced: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaPlaylist {
    pub target_duration_secs: u64,
    pub media_sequence: u64,
    pub init_segment: Option<InitSegment>,
    pub segments: Vec<MediaSegment>,
    pub has_discontinuity: bool,
    pub is_vod_ended: bool,
}

impl MediaPlaylist {
    pub fn ensure_complete(&self) -> Result<(), CoreError> {
        if !self.is_vod_ended {
            return Err(CoreError::UnfinishedStream);
        }
        if self.segments.is_empty() {
            return Err(CoreError::ManifestParseError(
                "Medya listesinde indirilebilir parça yok.".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitSegment {
    pub url: SafeHttpUrl,
    pub byte_range: Option<ByteRange>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaSegment {
    pub seq_index: u64,
    pub url: SafeHttpUrl,
    pub duration_secs: f32,
    pub byte_range: Option<ByteRange>,
    pub key: Option<SegmentKey>,
    pub discontinuity: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByteRange {
    pub length: u64,
    pub offset: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SegmentKey {
    pub method: KeyMethod,
    pub uri: SafeHttpUrl,
    pub iv: [u8; 16],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeyMethod {
    Aes128,
}
