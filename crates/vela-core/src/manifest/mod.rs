pub mod dash;
pub(crate) mod dash_segments;
pub mod dash_template;
pub mod hls;
pub mod types;

use crate::error::CoreError;
use crate::url::SafeHttpUrl;

pub use dash::{parse_dash_manifest, DashManifest, DashSelection, DashTrack};
pub use hls::{parse_hls_manifest, parse_hls_manifest_with_prefs, DEFAULT_AUDIO_LANGUAGES};
pub use types::{
    AudioRendition, ByteRange, InitSegment, KeyMethod, MasterPlaylist, MediaPlaylist, MediaSegment,
    SegmentKey, ValidatedManifest, VariantStream,
};

pub(crate) fn reject_xxe_directives(text: &str) -> Result<(), CoreError> {
    let upper = text.to_ascii_uppercase();
    if upper.contains("<!DOCTYPE") || upper.contains("<!ENTITY") {
        return Err(CoreError::ManifestSecurityViolation(
            "XML DOCTYPE/ENTITY directives are forbidden in manifests".to_string(),
        ));
    }
    Ok(())
}

pub(crate) fn resolve_manifest_uri(
    base_url: &SafeHttpUrl,
    raw_uri: &str,
) -> Result<SafeHttpUrl, CoreError> {
    base_url.resolve(raw_uri).map_err(|err| match err {
        CoreError::UnsafeScheme(s) => {
            CoreError::ManifestSecurityViolation(format!("forbidden URI scheme `{s}` in manifest"))
        }
        CoreError::ForbiddenControlChar => CoreError::ManifestSecurityViolation(
            "forbidden control character in manifest URI".to_string(),
        ),
        other => other,
    })
}
