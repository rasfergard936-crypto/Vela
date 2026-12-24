use vela_core::bridge::{
    detect_raw_manifest_drm, sanitize_bridge_headers, sniff_manifest_format, BridgeSubtitleInput,
    ManifestFormat,
};
use vela_core::error::CoreError;
use vela_core::manifest::{parse_dash_manifest, parse_hls_manifest, ValidatedManifest};
use vela_core::media_select::{scoped_headers_from_pairs, ResolvedMedia, SelectedStreamPlan};
use vela_core::path::SanitizedFilename;
use vela_core::types::{EngineKind, FormatProfile};
use vela_core::url::SafeHttpUrl;
use vela_tools::paths::ToolPaths;
use vela_tools::win_job::ProcessJob;

use crate::error::EngineError;
use crate::http_client::HttpClientConfig;
use crate::resolver::resolve_media_url_with_profile;

#[derive(Debug, Clone)]
pub struct BridgeResolveInput {
    pub source_url: String,
    pub base_url: Option<String>,
    pub title: Option<String>,
    pub headers: Vec<(String, String)>,
    pub manifest_body: Option<String>,
    pub is_drm: bool,
    pub drm_reason: Option<String>,
    pub subtitles: Vec<BridgeSubtitleInput>,
}

pub async fn resolve_bridge_media(
    input: BridgeResolveInput,
    tools: &ToolPaths,
    process_job: &ProcessJob,
    mut http_config: HttpClientConfig,
    format_profile: FormatProfile,
) -> Result<ResolvedMedia, EngineError> {
    if input.is_drm {
        let reason = input
            .drm_reason
            .unwrap_or_else(|| "DRM korumalı akış indirilemez".to_string());
        return Err(EngineError::Core(CoreError::DrmProtected(reason)));
    }

    let clean_headers = sanitize_bridge_headers(&input.headers);
    let parsed_base = input
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(SafeHttpUrl::parse)
        .transpose()?;

    let clean_body = input
        .manifest_body
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let effective_url = if input
        .source_url
        .trim()
        .to_ascii_lowercase()
        .starts_with("blob:")
    {
        if clean_body.is_none() {
            return Err(EngineError::Core(CoreError::InvalidUrl(
                "blob: adresi için yakalanan manifest gövdesi gereklidir".to_string(),
            )));
        }
        parsed_base.clone().ok_or_else(|| {
            EngineError::Core(CoreError::InvalidUrl(
                "blob: adresi için geçerli base_url gereklidir".to_string(),
            ))
        })?
    } else {
        SafeHttpUrl::parse(input.source_url.trim())?
    };

    if let Some(body) = clean_body {
        let anchor = parsed_base.unwrap_or_else(|| effective_url.clone());
        return resolve_inline_manifest(
            &anchor,
            &body,
            input.title.as_deref(),
            clean_headers,
            format_profile,
        );
    }

    if !clean_headers.is_empty() {
        http_config.scoped_headers =
            Some(scoped_headers_from_pairs(&effective_url, &clean_headers));
    }
    let mut media = resolve_media_url_with_profile(
        &effective_url,
        tools,
        process_job,
        http_config,
        format_profile,
    )
    .await?;

    if !clean_headers.is_empty() {
        attach_headers_to_plan(&mut media.plan, clean_headers);
    }
    if let Some(custom_title) = input
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        media.title = custom_title.to_string();
        media.sanitized_title = SanitizedFilename::from_raw(custom_title);
    }
    Ok(media)
}

fn resolve_inline_manifest(
    base_url: &SafeHttpUrl,
    body: &str,
    custom_title: Option<&str>,
    headers: Vec<(String, String)>,
    format_profile: FormatProfile,
) -> Result<ResolvedMedia, EngineError> {
    if let Some(reason) = detect_raw_manifest_drm(body) {
        return Err(EngineError::Core(CoreError::DrmProtected(reason)));
    }

    let format = sniff_manifest_format(body).ok_or_else(|| {
        EngineError::Core(CoreError::ManifestParseError(
            "yakalanan manifest HLS veya DASH olarak tanınamadı".to_string(),
        ))
    })?;

    let title = pick_title(custom_title, base_url, "Tarayıcı Akışı");
    let sanitized_title = SanitizedFilename::from_raw(&title);
    let container = format_profile.target_container();

    match format {
        ManifestFormat::Hls => match parse_hls_manifest(base_url, body.as_bytes())? {
            ValidatedManifest::Master(master) => {
                let prefer_mkv = format_profile == FormatProfile::MkvOriginal;
                let best = master
                    .variants
                    .iter()
                    .max_by_key(|v| {
                        let is_h264 = v
                            .codecs
                            .as_deref()
                            .is_some_and(|c| c.to_ascii_lowercase().contains("avc1"));
                        (
                            !prefer_mkv && is_h264,
                            v.resolution.map_or(0, |(_, h)| h),
                            v.bandwidth,
                        )
                    })
                    .ok_or_else(|| {
                        EngineError::Core(CoreError::NoPlayableFormat(
                            "master manifest içinde varyant yok".to_string(),
                        ))
                    })?;
                let res_tag = best
                    .resolution
                    .map_or_else(|| "En İyi".to_string(), |(_, h)| format!("{h}p"));
                let (plan, audio_copy_ok) = if format_profile.is_audio_only() {
                    let audio_url = best
                        .paired_audio
                        .as_ref()
                        .map_or_else(|| best.url.clone(), |a| a.url.clone());
                    (
                        SelectedStreamPlan::AudioOnlyHls {
                            audio_url,
                            audio_headers: headers,
                            source_is_aac: true,
                        },
                        format_profile == FormatProfile::AudioM4a,
                    )
                } else {
                    (
                        SelectedStreamPlan::HlsSeparate {
                            video_url: best.url.clone(),
                            audio_url: best.paired_audio.as_ref().map(|a| a.url.clone()),
                            video_headers: headers.clone(),
                            audio_headers: headers,
                        },
                        false,
                    )
                };
                Ok(ResolvedMedia {
                    title,
                    sanitized_title,
                    duration_secs: None,
                    thumbnail_url: None,
                    summary: format!(
                        "{res_tag} · {} · Tarayıcı HLS",
                        container.extension().to_uppercase()
                    ),
                    engine_kind: EngineKind::NativeHls,
                    container,
                    format_profile,
                    audio_copy_ok,
                    quality_label: res_tag,
                    audio_meta: None,
                    subtitles: Vec::new(),
                    subtitle_delivery: vela_core::tracks::SubtitleDeliveryMode::Embed,
                    plan,
                })
            }
            ValidatedManifest::Media(media) => {
                let total_dur: f32 = media.segments.iter().map(|s| s.duration_secs).sum();
                let duration_secs = (total_dur > 0.0).then_some(f64::from(total_dur));
                Ok(ResolvedMedia {
                    title,
                    sanitized_title,
                    duration_secs,
                    thumbnail_url: None,
                    summary: format!(
                        "Tarayıcı HLS · {} ({} parça)",
                        container.extension().to_uppercase(),
                        media.segments.len()
                    ),
                    engine_kind: EngineKind::NativeHls,
                    container,
                    format_profile,
                    audio_copy_ok: format_profile == FormatProfile::AudioM4a,
                    quality_label: "En İyi".to_string(),
                    audio_meta: None,
                    subtitles: Vec::new(),
                    subtitle_delivery: vela_core::tracks::SubtitleDeliveryMode::Embed,
                    plan: SelectedStreamPlan::InlineHlsMedia {
                        base_url: base_url.clone(),
                        raw_manifest: body.to_string(),
                        headers,
                    },
                })
            }
        },
        ManifestFormat::Dash => {
            let dash = parse_dash_manifest(base_url, body.as_bytes())?;
            let sel = dash.select_tracks(format_profile)?;
            let res_tag = sel
                .video
                .as_ref()
                .and_then(|v| v.width.zip(v.height))
                .map_or_else(|| "En İyi".to_string(), |(_, h)| format!("{h}p"));
            Ok(ResolvedMedia {
                title,
                sanitized_title,
                duration_secs: dash.duration.map(|d| d.as_secs_f64()),
                thumbnail_url: None,
                summary: format!(
                    "{res_tag} · {} · Tarayıcı DASH",
                    container.extension().to_uppercase()
                ),
                engine_kind: EngineKind::NativeDash,
                container,
                format_profile,
                audio_copy_ok: sel.audio_copy_ok,
                quality_label: res_tag,
                audio_meta: None,
                subtitles: Vec::new(),
                subtitle_delivery: vela_core::tracks::SubtitleDeliveryMode::Embed,
                plan: SelectedStreamPlan::InlineDashManifest {
                    base_url: base_url.clone(),
                    raw_xml: body.to_string(),
                    headers,
                    format_profile,
                    video_track_id: sel.video.map(|v| v.id),
                    audio_track_id: sel.audio.map(|a| a.id),
                },
            })
        }
    }
}

fn attach_headers_to_plan(plan: &mut SelectedStreamPlan, headers: Vec<(String, String)>) {
    match plan {
        SelectedStreamPlan::HlsMaster { headers: h, .. }
        | SelectedStreamPlan::DashManifest { headers: h, .. }
        | SelectedStreamPlan::AudioOnlyHls {
            audio_headers: h, ..
        }
        | SelectedStreamPlan::AudioOnlyDirect {
            audio_headers: h, ..
        }
        | SelectedStreamPlan::InlineHlsMedia { headers: h, .. }
        | SelectedStreamPlan::InlineDashManifest { headers: h, .. } => {
            *h = headers;
        }
        SelectedStreamPlan::HlsSeparate {
            video_headers,
            audio_headers,
            ..
        }
        | SelectedStreamPlan::DirectSeparate {
            video_headers,
            audio_headers,
            ..
        } => {
            *video_headers = headers.clone();
            *audio_headers = headers;
        }
        SelectedStreamPlan::YtdlpFallback { .. } => {}
    }
}

fn pick_title(custom_title: Option<&str>, url: &SafeHttpUrl, fallback: &str) -> String {
    if let Some(t) = custom_title.map(str::trim).filter(|s| !s.is_empty()) {
        return t.to_string();
    }
    let path_part = url.as_str().split('?').next().unwrap_or("");
    let last = path_part.rsplit('/').next().unwrap_or("").trim();
    let stem = last.rsplit_once('.').map_or(last, |(s, _)| s).trim();
    if stem.is_empty() {
        fallback.to_string()
    } else {
        stem.to_string()
    }
}
