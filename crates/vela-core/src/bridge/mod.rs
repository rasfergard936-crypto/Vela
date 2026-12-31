pub mod analysis;
mod classify;
pub mod enqueue;
mod inline;
pub mod privacy;
pub mod protocol;
pub mod subtitles;

pub use analysis::analyze_candidates;
pub use enqueue::{
    canonical_enqueue_payload, detect_raw_manifest_drm, sniff_manifest_format,
    validate_enqueue_input, validate_enqueue_request, BridgeEnqueueInput, ManifestFormat,
    ValidatedBridgeEnqueue,
};
pub use privacy::{
    is_sensitive_host, is_sensitive_url, redact_sensitive_log_text, redact_url_for_log,
    redact_urls_in_text,
};
pub use protocol::{
    build_bridge_scoped_headers, sanitize_bridge_headers, validate_request_id, AnalyzedCandidate,
    BridgeAction, BridgeCandidateInput, BridgeRequest, BridgeResponse, CandidateKind,
    ChromeExtensionId, BRIDGE_PROTOCOL_VERSION, BRIDGE_WAKEUP_ARG, MAX_NATIVE_MESSAGE_BYTES,
    NATIVE_HOST_NAME,
};
pub use subtitles::{
    is_hls_subtitle_segment_url, validate_bridge_subtitles, validate_single_bridge_subtitle,
    BridgeSubtitleInput, ValidatedBridgeSubtitle, MAX_BRIDGE_SUBTITLES, MAX_SUBTITLE_LABEL_CHARS,
    MAX_SUBTITLE_URL_BYTES,
};
