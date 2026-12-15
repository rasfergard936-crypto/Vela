pub mod analysis;
mod classify;
pub mod enqueue;
mod inline;
pub mod privacy;
pub mod protocol;

pub use analysis::analyze_candidates;
pub use enqueue::{
    detect_raw_manifest_drm, sniff_manifest_format, validate_enqueue_request, ManifestFormat,
    ValidatedBridgeEnqueue,
};
pub use privacy::{is_sensitive_host, is_sensitive_url};
pub use protocol::{
    build_bridge_scoped_headers, sanitize_bridge_headers, AnalyzedCandidate, BridgeAction,
    BridgeCandidateInput, BridgeRequest, BridgeResponse, CandidateKind, ChromeExtensionId,
    BRIDGE_PROTOCOL_VERSION, BRIDGE_WAKEUP_ARG, MAX_NATIVE_MESSAGE_BYTES, NATIVE_HOST_NAME,
};
