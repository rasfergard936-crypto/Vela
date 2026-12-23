use crate::error::CoreError;
use crate::manifest::{DashManifest, MasterPlaylist};
use crate::media_catalog_dash::{build_dash_media, dash_available_tracks};
use crate::media_catalog_hls::{build_hls_media, hls_available_tracks};
use crate::media_catalog_ytdlp::{build_ytdlp_media, ytdlp_available_tracks};
use crate::media_types::{RawMediaInfo, ResolvedMedia, SelectedStreamPlan};
use crate::tracks::{
    pick_default_audio_track, pick_default_subtitles, AvailableTracks, MediaPreferences,
    MediaSelection,
};
use crate::types::FormatProfile;
use crate::url::SafeHttpUrl;

#[derive(Debug, Clone)]
pub enum ResolvedCatalog {
    Ytdlp {
        raw: Box<RawMediaInfo>,
        source_url: Option<SafeHttpUrl>,
    },
    HlsMaster {
        url: SafeHttpUrl,
        master: MasterPlaylist,
        headers: Vec<(String, String)>,
        title: String,
    },
    DashManifest {
        url: SafeHttpUrl,
        manifest: DashManifest,
        headers: Vec<(String, String)>,
        title: String,
    },
    SingleSource {
        media: Box<ResolvedMedia>,
        direct_url: Option<SafeHttpUrl>,
        headers: Vec<(String, String)>,
    },
}

impl ResolvedCatalog {
    pub fn options(&self, profile: FormatProfile) -> AvailableTracks {
        match self {
            Self::Ytdlp { raw, .. } => ytdlp_available_tracks(raw, profile),
            Self::HlsMaster { master, .. } => hls_available_tracks(master, profile),
            Self::DashManifest { manifest, .. } => dash_available_tracks(manifest, profile),
            Self::SingleSource { .. } => AvailableTracks::default(),
        }
    }

    pub fn original_language(&self) -> Option<String> {
        let tracks = self.options(FormatProfile::Mp4Universal).audio_tracks;
        tracks
            .iter()
            .find(|t| t.is_original)
            .or_else(|| tracks.iter().find(|t| t.is_default))
            .and_then(|t| t.language.clone())
    }

    pub fn default_selection(
        &self,
        profile: FormatProfile,
        prefs: &MediaPreferences,
    ) -> MediaSelection {
        let opts = self.options(profile);
        let quality_id = if profile.is_audio_only() {
            None
        } else {
            opts.qualities.first().map(|q| q.id.clone())
        };
        let audio_track_id = pick_default_audio_track(&opts.audio_tracks, prefs.audio_preference);
        let orig_lang = self.original_language();
        let subtitle_ids = pick_default_subtitles(
            &opts.subtitles,
            prefs.default_subtitle_lang.as_deref(),
            orig_lang.as_deref(),
        );
        MediaSelection {
            format_profile: profile,
            quality_id,
            audio_track_id,
            subtitle_ids,
            subtitle_delivery: prefs.subtitle_delivery,
        }
    }

    pub fn build_resolved_media(
        &self,
        selection: &MediaSelection,
        prefs: &MediaPreferences,
    ) -> Result<ResolvedMedia, CoreError> {
        match self {
            Self::Ytdlp { raw, source_url } => build_ytdlp_media(raw, source_url, selection, prefs),
            Self::HlsMaster {
                url,
                master,
                headers,
                title,
            } => build_hls_media(url, master, headers, title, selection, prefs),
            Self::DashManifest {
                url,
                manifest,
                headers,
                title,
            } => build_dash_media(url, manifest, headers, title, selection, prefs),
            Self::SingleSource {
                media,
                direct_url,
                headers,
            } => {
                let mut m = (**media).clone();
                let profile = selection.format_profile;
                m.format_profile = profile;
                m.container = profile.target_container();
                if let Some(url) = direct_url {
                    let ext = m.container.extension().to_uppercase();
                    if profile.is_audio_only() {
                        let source_is_aac = url.as_str().to_ascii_lowercase().contains(".m4a");
                        m.audio_copy_ok = profile == FormatProfile::AudioM4a && source_is_aac;
                        m.quality_label = "Ses".to_string();
                        m.summary = format!("Ses · {ext} · HTTPS");
                        m.plan = SelectedStreamPlan::AudioOnlyDirect {
                            audio_url: url.clone(),
                            audio_headers: headers.clone(),
                            expected_audio_bytes: None,
                            source_is_aac,
                        };
                    } else {
                        m.audio_copy_ok = false;
                        m.quality_label = "En İyi".to_string();
                        m.summary = format!("Doğrudan · {ext} · HTTPS");
                        m.plan = SelectedStreamPlan::DirectSeparate {
                            video_url: url.clone(),
                            audio_url: None,
                            video_headers: headers.clone(),
                            audio_headers: Vec::new(),
                            expected_video_bytes: None,
                            expected_audio_bytes: None,
                        };
                    }
                }
                Ok(m)
            }
        }
    }
}

pub(crate) fn format_height_label(height: u32) -> String {
    match height {
        2160 => "2160p (4K)".to_string(),
        1440 => "1440p (2K)".to_string(),
        h => format!("{h}p"),
    }
}

pub(crate) fn format_quality_detail(
    codec: Option<&str>,
    fps: Option<u32>,
    requires_mkv: bool,
) -> String {
    let mut parts = Vec::new();
    if let Some(c) = codec {
        parts.push(c.to_string());
    }
    if let Some(f) = fps.filter(|&f| f > 30) {
        parts.push(format!("{f} fps"));
    }
    if requires_mkv {
        parts.push("MKV".to_string());
    }
    parts.join(" · ")
}

pub(crate) fn compose_media_summary(
    q: &str,
    ext: &str,
    proto: &str,
    audio_meta: &Option<crate::tracks::AudioTrackMetadata>,
    sub_count: usize,
) -> String {
    let mut s = format!("{q} · {} · {proto}", ext.to_uppercase());
    if let Some(am) = audio_meta {
        s = format!("{s} · {}", am.label);
    }
    if sub_count > 0 {
        s = format!("{s} · +{sub_count} Altyazı");
    }
    s
}
