use vela_core::media_select::{ResolvedMedia, SelectedStreamPlan};
use vela_core::path::SanitizedFilename;
use vela_core::types::{EngineKind, FormatProfile, OutputContainer};
use vela_core::url::SafeHttpUrl;
use vela_tools::paths::ToolPaths;
use vela_tools::win_job::ProcessJob;
use vela_tools::ytdlp::resolve_url_for_profile as ytdlp_resolve_for_profile;

use crate::dash_downloader::DashEngine;
use crate::error::EngineError;
use crate::hls_downloader::HlsEngine;
use crate::http_client::HttpClientConfig;
use crate::rate_control::RegulatorConfig;

pub async fn resolve_media_url(
    url: &SafeHttpUrl,
    tools: &ToolPaths,
    process_job: &ProcessJob,
    http_config: HttpClientConfig,
) -> Result<ResolvedMedia, EngineError> {
    resolve_media_url_with_profile(
        url,
        tools,
        process_job,
        http_config,
        FormatProfile::Mp4Universal,
    )
    .await
}

pub async fn resolve_media_url_with_profile(
    url: &SafeHttpUrl,
    tools: &ToolPaths,
    process_job: &ProcessJob,
    http_config: HttpClientConfig,
    format_profile: FormatProfile,
) -> Result<ResolvedMedia, EngineError> {
    let lower_path = url
        .as_str()
        .split('?')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();

    if lower_path.ends_with(".m3u8") {
        tracing::info!(url = %url, route = "native_hls", profile = %format_profile.as_str(), "resolving media URL");
        let engine = HlsEngine::new(http_config, RegulatorConfig::default())?;
        let insp = engine.inspect_hls_url(url).await?;
        let raw_name = filename_from_url(url, "HLS Akışı");
        let res_tag = insp
            .resolution
            .map_or_else(|| "En İyi".to_string(), |(_, h)| format!("{h}p"));
        let container = format_profile.target_container();
        let (plan, audio_copy_ok) = if format_profile.is_audio_only() {
            if let Some(a_url) = insp.audio_url {
                (
                    SelectedStreamPlan::AudioOnlyHls {
                        audio_url: a_url,
                        audio_headers: Vec::new(),
                        source_is_aac: true,
                    },
                    format_profile == FormatProfile::AudioM4a,
                )
            } else {
                (
                    SelectedStreamPlan::AudioOnlyHls {
                        audio_url: insp.video_url,
                        audio_headers: Vec::new(),
                        source_is_aac: true,
                    },
                    false,
                )
            }
        } else if insp.is_master {
            (
                SelectedStreamPlan::HlsMaster {
                    url: url.clone(),
                    headers: Vec::new(),
                },
                false,
            )
        } else {
            (
                SelectedStreamPlan::HlsSeparate {
                    video_url: insp.video_url,
                    audio_url: insp.audio_url,
                    video_headers: Vec::new(),
                    audio_headers: Vec::new(),
                },
                false,
            )
        };
        return Ok(ResolvedMedia {
            title: raw_name.clone(),
            sanitized_title: SanitizedFilename::from_raw(&raw_name),
            duration_secs: None,
            thumbnail_url: None,
            summary: format!(
                "{res_tag} · {} · Doğrudan HLS",
                container.extension().to_uppercase()
            ),
            engine_kind: EngineKind::NativeHls,
            container,
            format_profile,
            audio_copy_ok,
            plan,
        });
    }

    if lower_path.ends_with(".mpd") {
        tracing::info!(url = %url, route = "native_dash", profile = %format_profile.as_str(), "resolving media URL");
        let engine = DashEngine::new(http_config, RegulatorConfig::default())?;
        let insp = engine.inspect_dash_url(url, format_profile).await?;
        let raw_name = filename_from_url(url, "DASH Akışı");
        let res_tag = insp
            .resolution
            .map_or_else(|| "En İyi".to_string(), |(_, h)| format!("{h}p"));
        return Ok(ResolvedMedia {
            title: raw_name.clone(),
            sanitized_title: SanitizedFilename::from_raw(&raw_name),
            duration_secs: insp.duration_secs,
            thumbnail_url: None,
            summary: format!(
                "{res_tag} · {} · DASH",
                insp.container.extension().to_uppercase()
            ),
            engine_kind: EngineKind::NativeDash,
            container: insp.container,
            format_profile,
            audio_copy_ok: insp.audio_copy_ok,
            plan: SelectedStreamPlan::DashManifest {
                url: url.clone(),
                headers: Vec::new(),
                format_profile,
            },
        });
    }

    if lower_path.ends_with(".mp4")
        || lower_path.ends_with(".mkv")
        || lower_path.ends_with(".webm")
        || lower_path.ends_with(".m4a")
        || lower_path.ends_with(".mp3")
    {
        tracing::info!(url = %url, route = "native_direct", profile = %format_profile.as_str(), "resolving media URL");
        let container = match format_profile {
            FormatProfile::Mp4Universal => {
                if lower_path.ends_with(".mp4") {
                    OutputContainer::Mp4
                } else {
                    OutputContainer::Mkv
                }
            }
            FormatProfile::MkvOriginal => OutputContainer::Mkv,
            FormatProfile::AudioM4a => OutputContainer::M4a,
            FormatProfile::AudioMp3 => OutputContainer::Mp3,
        };
        let raw_name = filename_from_url(url, "Doğrudan Medya");
        let source_is_aac = lower_path.ends_with(".m4a");
        let (plan, audio_copy_ok) = if format_profile.is_audio_only() {
            (
                SelectedStreamPlan::AudioOnlyDirect {
                    audio_url: url.clone(),
                    audio_headers: Vec::new(),
                    expected_audio_bytes: None,
                    source_is_aac,
                },
                format_profile == FormatProfile::AudioM4a && source_is_aac,
            )
        } else {
            (
                SelectedStreamPlan::DirectSeparate {
                    video_url: url.clone(),
                    audio_url: None,
                    video_headers: Vec::new(),
                    audio_headers: Vec::new(),
                    expected_video_bytes: None,
                    expected_audio_bytes: None,
                },
                false,
            )
        };
        return Ok(ResolvedMedia {
            title: raw_name.clone(),
            sanitized_title: SanitizedFilename::from_raw(&raw_name),
            duration_secs: None,
            thumbnail_url: None,
            summary: format!(
                "Doğrudan · {} · HTTPS",
                container.extension().to_uppercase()
            ),
            engine_kind: EngineKind::NativeDirect,
            container,
            format_profile,
            audio_copy_ok,
            plan,
        });
    }

    tracing::info!(url = %url, route = "yt_dlp", profile = %format_profile.as_str(), "resolving media URL");
    Ok(ytdlp_resolve_for_profile(&tools.yt_dlp, process_job, url, format_profile).await?)
}

fn filename_from_url(url: &SafeHttpUrl, fallback: &str) -> String {
    let path_part = url.as_str().split('?').next().unwrap_or("");
    let last = path_part.rsplit('/').next().unwrap_or("").trim();
    let stem = last.rsplit_once('.').map_or(last, |(s, _)| s).trim();
    if stem.is_empty() {
        fallback.to_string()
    } else {
        stem.to_string()
    }
}
