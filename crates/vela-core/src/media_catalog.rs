use crate::error::CoreError;
use crate::manifest::{DashManifest, MasterPlaylist};
use crate::media_catalog_dash::{build_dash_media, dash_available_tracks};
pub use crate::media_catalog_external::ExternalSubtitleSource;
use crate::media_catalog_external::{
    build_external_media, dedup_external_subtitles, external_available_tracks,
};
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
        raw_xml: Option<String>,
        headers: Vec<(String, String)>,
        title: String,
    },
    SingleSource {
        media: Box<ResolvedMedia>,
        direct_url: Option<SafeHttpUrl>,
        headers: Vec<(String, String)>,
    },
    WithExternalSubtitles {
        inner: Box<ResolvedCatalog>,
        external_subtitles: Vec<ExternalSubtitleSource>,
    },
}

impl ResolvedCatalog {
    pub fn with_external_subtitles(self, subs: Vec<ExternalSubtitleSource>) -> Self {
        if subs.is_empty() {
            return self;
        }
        match self {
            Self::WithExternalSubtitles {
                inner,
                mut external_subtitles,
            } => {
                external_subtitles.extend(subs);
                Self::WithExternalSubtitles {
                    inner,
                    external_subtitles: dedup_external_subtitles(external_subtitles),
                }
            }
            inner => {
                let deduped = dedup_external_subtitles(subs);
                if deduped.is_empty() {
                    inner
                } else {
                    Self::WithExternalSubtitles {
                        inner: Box::new(inner),
                        external_subtitles: deduped,
                    }
                }
            }
        }
    }

    pub fn options(&self, profile: FormatProfile) -> AvailableTracks {
        match self {
            Self::Ytdlp { raw, .. } => ytdlp_available_tracks(raw, profile),
            Self::HlsMaster { master, .. } => hls_available_tracks(master, profile),
            Self::DashManifest { manifest, .. } => dash_available_tracks(manifest, profile),
            Self::SingleSource { .. } => AvailableTracks::default(),
            Self::WithExternalSubtitles {
                inner,
                external_subtitles,
            } => external_available_tracks(inner, external_subtitles, profile),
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
                raw_xml,
                headers,
                title,
            } => build_dash_media(
                url,
                manifest,
                raw_xml.as_deref(),
                headers,
                title,
                selection,
                prefs,
            ),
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
            Self::WithExternalSubtitles {
                inner,
                external_subtitles,
            } => build_external_media(inner, external_subtitles, selection, prefs),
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

pub(crate) fn is_mp4_compatible_video_codec(codecs: &str) -> bool {
    let mut saw_non_h264 = false;
    for raw in codecs.split(',') {
        let token = raw.trim().to_ascii_lowercase();
        if token.starts_with("avc1") || token.starts_with("avc3") || token.contains("h264") {
            return true;
        }
        if token.starts_with("vp9")
            || token.starts_with("vp09")
            || token.starts_with("vp8")
            || token.starts_with("vp08")
            || token.starts_with("av01")
            || token.contains("av1")
            || token.starts_with("hev1")
            || token.starts_with("hvc1")
            || token.contains("hevc")
            || token.contains("h265")
            || token.contains("theora")
        {
            saw_non_h264 = true;
        }
    }
    !saw_non_h264
}

pub(crate) fn is_mp4_compatible_audio_codec(codecs: &str) -> bool {
    let mut saw_non_aac = false;
    for raw in codecs.split(',') {
        let token = raw.trim().to_ascii_lowercase();
        if token.starts_with("mp4a") || token.contains("aac") {
            return true;
        }
        if token.starts_with("opus")
            || token.starts_with("vorbis")
            || token.starts_with("flac")
            || token.starts_with("ac-3")
            || token.starts_with("ec-3")
            || token.starts_with("dtsc")
            || token.starts_with("alac")
        {
            saw_non_aac = true;
        }
    }
    !saw_non_aac
}

pub(crate) fn resolve_video_container(
    profile: FormatProfile,
    video_mp4_compat: bool,
    audio_mp4_compat: bool,
) -> crate::types::OutputContainer {
    match profile {
        FormatProfile::AudioM4a => crate::types::OutputContainer::M4a,
        FormatProfile::AudioMp3 => crate::types::OutputContainer::Mp3,
        FormatProfile::MkvOriginal => crate::types::OutputContainer::Mkv,
        FormatProfile::Mp4Universal => {
            if video_mp4_compat && audio_mp4_compat {
                crate::types::OutputContainer::Mp4
            } else {
                crate::types::OutputContainer::Mkv
            }
        }
    }
}
