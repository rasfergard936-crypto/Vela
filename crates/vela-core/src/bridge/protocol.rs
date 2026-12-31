use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::bridge::subtitles::BridgeSubtitleInput;
use crate::error::CoreError;
use crate::media_types::scoped_headers_from_pairs;
use crate::url::{SafeHttpUrl, ScopedHeaders};

pub const NATIVE_HOST_NAME: &str = "com.vela.bridge";
pub const MAX_NATIVE_MESSAGE_BYTES: usize = 1_048_576;
pub const BRIDGE_PROTOCOL_VERSION: u32 = 1;
pub const BRIDGE_WAKEUP_ARG: &str = "--bridge-wakeup";

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ChromeExtensionId(String);

impl ChromeExtensionId {
    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        let trimmed = raw.trim();
        if trimmed.len() != 32 || !trimmed.bytes().all(|b| matches!(b, b'a'..=b'p')) {
            return Err(CoreError::InvalidUrl(
                "Chrome uzantı kimliği tam 32 karakter ve yalnızca [a-p] harflerinden oluşmalıdır."
                    .to_string(),
            ));
        }
        Ok(Self(trimmed.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn allowed_origin(&self) -> String {
        format!("chrome-extension://{}/", self.0)
    }
}

impl fmt::Display for ChromeExtensionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeAction {
    #[default]
    Preview,
    Download,
}

impl BridgeAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Preview => "preview",
            Self::Download => "download",
        }
    }
}

impl FromStr for BridgeAction {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "preview" => Ok(Self::Preview),
            "download" => Ok(Self::Download),
            other => Err(CoreError::InvalidStateData(format!(
                "unknown bridge action: {other}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateKind {
    HlsMaster,
    HlsMedia,
    DashMpd,
    DirectVideo,
    DirectAudio,
    PageUrl,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeCandidateInput {
    pub url: String,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub page_url: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub kind: Option<CandidateKind>,
    #[serde(default)]
    pub mime_type: Option<String>,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub manifest_body: Option<String>,
    #[serde(default)]
    pub eme_encrypted: bool,
    #[serde(default)]
    pub capture_seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnalyzedCandidate {
    pub url: String,
    pub resolved_base_url: Option<String>,
    pub title: String,
    pub kind: CandidateKind,
    pub score: u32,
    pub resolution_label: Option<String>,
    pub summary: String,
    pub has_inline_manifest: bool,
    pub is_drm: bool,
    pub drm_reason: Option<String>,
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub capture_seq: u64,
    #[serde(default)]
    pub source_hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum BridgeRequest {
    Ping,
    AnalyzeCandidates {
        candidates: Vec<BridgeCandidateInput>,
    },
    EnqueueMedia {
        source_url: String,
        #[serde(default)]
        base_url: Option<String>,
        #[serde(default)]
        page_url: Option<String>,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        headers: Vec<(String, String)>,
        #[serde(default)]
        manifest_body: Option<String>,
        #[serde(default)]
        eme_encrypted: bool,
        #[serde(default)]
        action: BridgeAction,
        #[serde(default)]
        subtitles: Vec<BridgeSubtitleInput>,
        #[serde(default)]
        request_id: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum BridgeResponse {
    Pong {
        host_name: String,
        protocol_version: u32,
        app_version: String,
    },
    Analyzed {
        candidates: Vec<AnalyzedCandidate>,
    },
    Enqueued {
        inbox_id: String,
        action: BridgeAction,
        is_drm: bool,
        drm_reason: Option<String>,
        vela_launched: bool,
    },
    Error {
        code: String,
        message: String,
    },
}

pub fn validate_request_id(raw: Option<&str>) -> Result<Option<String>, CoreError> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if trimmed.len() > 128
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
    {
        return Err(CoreError::InvalidStateData(
            "geçersiz request_id biçimi".to_string(),
        ));
    }
    Ok(Some(trimmed.to_string()))
}

pub fn sanitize_bridge_headers(raw: &[(String, String)]) -> Vec<(String, String)> {
    let mut map: BTreeMap<String, (String, String)> = BTreeMap::new();
    for (name, value) in raw {
        let trimmed_name = name.trim();
        if !is_allowed_bridge_header_name(trimmed_name) {
            continue;
        }
        let clean_val = value.trim();
        if clean_val.is_empty()
            || clean_val.chars().any(|c| c.is_control())
            || clean_val.len() > 16_384
        {
            continue;
        }
        let key_lower = trimmed_name.to_ascii_lowercase();
        let canonical = canonical_header_name(&key_lower, trimmed_name);
        map.insert(key_lower, (canonical, clean_val.to_string()));
    }
    map.into_values().collect()
}

pub fn build_bridge_scoped_headers(
    target: &SafeHttpUrl,
    raw: &[(String, String)],
) -> ScopedHeaders {
    let clean = sanitize_bridge_headers(raw);
    scoped_headers_from_pairs(target, &clean)
}

fn is_allowed_bridge_header_name(name: &str) -> bool {
    if name.is_empty()
        || name.starts_with(':')
        || name.len() > 128
        || !name.bytes().all(is_http_token_byte)
    {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("sec-") || lower.starts_with("proxy-") {
        return false;
    }
    !matches!(
        lower.as_str(),
        "host"
            | "connection"
            | "keep-alive"
            | "transfer-encoding"
            | "upgrade"
            | "content-length"
            | "content-type"
            | "te"
            | "trailer"
            | "accept-encoding"
            | "range"
            | "if-range"
            | "if-none-match"
            | "if-modified-since"
            | "if-unmodified-since"
            | "if-match"
    )
}

fn is_http_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')
}

fn canonical_header_name(lower: &str, original: &str) -> String {
    match lower {
        "authorization" => "Authorization".to_string(),
        "cookie" => "Cookie".to_string(),
        "origin" => "Origin".to_string(),
        "referer" => "Referer".to_string(),
        "user-agent" => "User-Agent".to_string(),
        "accept" => "Accept".to_string(),
        "accept-language" => "Accept-Language".to_string(),
        _ => original.to_string(),
    }
}
