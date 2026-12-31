use serde::{Deserialize, Serialize};
use vela_core::state::JobState;
use vela_core::types::{EngineKind, FormatProfile, SegmentState};
use vela_core::url::{Origin, SafeHttpUrl};
use vela_core::StreamKind;

#[derive(Debug, Clone)]
pub struct NewJobRecord {
    pub id: String,
    pub source_url: String,
    pub title: String,
    pub thumbnail_url: Option<String>,
    pub output_dir: String,
    pub format_profile: FormatProfile,
    pub quality_target: String,
    pub engine_kind: EngineKind,
    pub duration_sec: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct JobRecord {
    pub id: String,
    pub source_url: String,
    pub title: String,
    pub thumbnail_url: Option<String>,
    pub output_dir: String,
    pub output_path: Option<String>,
    pub delivery_warning: Option<String>,
    pub delivery_pending: bool,
    pub format_profile: FormatProfile,
    pub quality_target: String,
    pub engine_kind: EngineKind,
    pub state: JobState,
    pub total_bytes_est: u64,
    pub downloaded_bytes: u64,
    pub progress_pct: f64,
    pub duration_sec: Option<f64>,
    pub created_at: i64,
    pub updated_at: i64,
    pub selection_json: Option<String>,
    pub bridge_inbox_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobStreamRecord {
    pub id: String,
    pub job_id: String,
    pub kind: StreamKind,
    pub base_url: SafeHttpUrl,
    pub request_origin: Origin,
    pub headers_json: String,
    pub total_segments: u64,
    pub done_segments: u64,
    pub bytes_done: u64,
    pub temp_dir: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SegmentRecord {
    pub stream_id: String,
    pub seq_index: u64,
    pub url: String,
    pub byte_range: Option<String>,
    pub key_uri: Option<String>,
    pub iv_hex: Option<String>,
    pub expected_bytes: Option<u64>,
    pub actual_bytes: u64,
    pub file_name: String,
    pub state: SegmentState,
    pub retries: u32,
    #[serde(default)]
    pub sha256_hex: Option<String>,
    #[serde(default)]
    pub duration_secs: Option<f32>,
    #[serde(default)]
    pub discontinuity: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HostLimitRecord {
    pub host: String,
    pub stream_kind: StreamKind,
    pub rps_limit: f64,
    pub max_concurrent: u32,
    pub updated_at: i64,
}
