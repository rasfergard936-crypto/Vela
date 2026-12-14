use vela_core::media_select::{ResolvedMedia, SelectedStreamPlan};
use vela_core::path::SanitizedFilename;
use vela_core::types::{EngineKind, OutputContainer};
use vela_core::url::SafeHttpUrl;
use vela_tools::paths::ToolPaths;
use vela_tools::win_job::ProcessJob;
use vela_tools::ytdlp::resolve_url as ytdlp_resolve;

use crate::error::EngineError;
use crate::hls_downloader::HlsEngine;
use crate::http_client::HttpClientConfig;
use crate::regulator::RegulatorConfig;

pub async fn resolve_media_url(
    url: &SafeHttpUrl,
    tools: &ToolPaths,
    process_job: &ProcessJob,
    http_config: HttpClientConfig,
) -> Result<ResolvedMedia, EngineError> {
    let lower_path = url
        .as_str()
        .split('?')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();

    if lower_path.ends_with(".m3u8") {
        tracing::info!(url = %url, route = "native_hls", "resolving media URL");
        let engine = HlsEngine::new(http_config, RegulatorConfig::default())?;
        let insp = engine.inspect_hls_url(url).await?;
        let raw_name = filename_from_url(url, "HLS Akışı");
        let res_tag = insp
            .resolution
            .map_or_else(|| "En İyi".to_string(), |(_, h)| format!("{h}p"));
        let plan = if insp.is_master {
            SelectedStreamPlan::HlsMaster {
                url: url.clone(),
                headers: Vec::new(),
            }
        } else {
            SelectedStreamPlan::HlsSeparate {
                video_url: insp.video_url,
                audio_url: insp.audio_url,
                video_headers: Vec::new(),
                audio_headers: Vec::new(),
            }
        };
        return Ok(ResolvedMedia {
            title: raw_name.clone(),
            sanitized_title: SanitizedFilename::from_raw(&raw_name),
            duration_secs: None,
            thumbnail_url: None,
            summary: format!("{res_tag} · MP4 · Doğrudan HLS"),
            engine_kind: EngineKind::NativeHls,
            container: OutputContainer::Mp4,
            plan,
        });
    }

    if lower_path.ends_with(".mp4") || lower_path.ends_with(".mkv") || lower_path.ends_with(".webm")
    {
        tracing::info!(url = %url, route = "native_direct", "resolving media URL");
        let container = if lower_path.ends_with(".mp4") {
            OutputContainer::Mp4
        } else {
            OutputContainer::Mkv
        };
        let raw_name = filename_from_url(url, "Doğrudan Video");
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
            plan: SelectedStreamPlan::DirectSeparate {
                video_url: url.clone(),
                audio_url: None,
                video_headers: Vec::new(),
                audio_headers: Vec::new(),
                expected_video_bytes: None,
                expected_audio_bytes: None,
            },
        });
    }

    tracing::info!(url = %url, route = "yt_dlp", "resolving media URL");
    Ok(ytdlp_resolve(&tools.yt_dlp, process_job, url).await?)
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
