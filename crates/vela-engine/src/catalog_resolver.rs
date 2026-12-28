use vela_core::bridge::{
    detect_raw_manifest_drm, sanitize_bridge_headers, sniff_manifest_format,
    validate_bridge_subtitles, ManifestFormat,
};
use vela_core::error::CoreError;
use vela_core::manifest::{parse_dash_manifest, parse_hls_manifest, ValidatedManifest};
use vela_core::media_catalog::{ExternalSubtitleSource, ResolvedCatalog};
use vela_core::media_select::{scoped_headers_from_pairs, ResolvedMedia, SelectedStreamPlan};
use vela_core::path::SanitizedFilename;
use vela_core::tracks::{MediaPreferences, MediaSelection, SubtitleDeliveryMode};
use vela_core::types::{EngineKind, FormatProfile};
use vela_core::url::SafeHttpUrl;
use vela_tools::paths::ToolPaths;
use vela_tools::win_job::ProcessJob;
use vela_tools::ytdlp::resolve_raw_info;

use crate::bridge_resolver::BridgeResolveInput;
use crate::error::EngineError;
use crate::http_client::{
    build_http_client, fetch_manifest_bytes_with_retry_policy, HttpClientConfig,
};
use crate::resolver::{classify_resolve_route, filename_from_url, resolve_native_direct};

#[derive(Debug, Clone)]
pub struct ResolvedBundle {
    pub catalog: ResolvedCatalog,
    pub selection: MediaSelection,
    pub media: ResolvedMedia,
}

pub async fn resolve_media_catalog(
    url: &SafeHttpUrl,
    tools: &ToolPaths,
    process_job: &ProcessJob,
    http_config: HttpClientConfig,
    format_profile: FormatProfile,
    prefs: &MediaPreferences,
) -> Result<ResolvedBundle, EngineError> {
    resolve_media_catalog_with_headers(
        url,
        Vec::new(),
        tools,
        process_job,
        http_config,
        format_profile,
        prefs,
    )
    .await
}

pub async fn resolve_media_catalog_with_headers(
    url: &SafeHttpUrl,
    headers: Vec<(String, String)>,
    tools: &ToolPaths,
    process_job: &ProcessJob,
    http_config: HttpClientConfig,
    format_profile: FormatProfile,
    prefs: &MediaPreferences,
) -> Result<ResolvedBundle, EngineError> {
    let lower_path = url
        .as_str()
        .split('?')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let route = classify_resolve_route(&lower_path);

    let catalog = match route {
        "native_hls" => {
            let client = build_http_client(&http_config)?;
            let doc = fetch_manifest_bytes_with_retry_policy(
                &client,
                url,
                http_config.scoped_headers.as_ref(),
                30,
                None,
                http_config.allow_private_network,
            )
            .await?;
            match parse_hls_manifest(&doc.final_url, &doc.bytes)? {
                ValidatedManifest::Master(master) => ResolvedCatalog::HlsMaster {
                    url: doc.final_url,
                    master,
                    headers,
                    title: filename_from_url(url, "HLS Akışı"),
                },
                ValidatedManifest::Media(media) => {
                    let dur: f32 = media.segments.iter().map(|s| s.duration_secs).sum();
                    let raw_name = filename_from_url(url, "HLS Akışı");
                    let container = format_profile.target_container();
                    let plan = if format_profile.is_audio_only() {
                        SelectedStreamPlan::AudioOnlyHls {
                            audio_url: doc.final_url,
                            audio_headers: headers.clone(),
                            source_is_aac: true,
                        }
                    } else {
                        SelectedStreamPlan::HlsSeparate {
                            video_url: doc.final_url,
                            audio_url: None,
                            video_headers: headers.clone(),
                            audio_headers: Vec::new(),
                        }
                    };
                    ResolvedCatalog::SingleSource {
                        media: Box::new(ResolvedMedia {
                            title: raw_name.clone(),
                            sanitized_title: SanitizedFilename::from_raw(&raw_name),
                            duration_secs: (dur > 0.0).then_some(f64::from(dur)),
                            thumbnail_url: None,
                            summary: format!(
                                "HLS · {} ({} parça)",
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
                            subtitle_delivery: SubtitleDeliveryMode::Embed,
                            plan,
                        }),
                        direct_url: None,
                        headers,
                    }
                }
            }
        }
        "native_dash" => {
            let client = build_http_client(&http_config)?;
            let doc = fetch_manifest_bytes_with_retry_policy(
                &client,
                url,
                http_config.scoped_headers.as_ref(),
                30,
                None,
                http_config.allow_private_network,
            )
            .await?;
            let manifest = parse_dash_manifest(&doc.final_url, &doc.bytes)?;
            ResolvedCatalog::DashManifest {
                url: doc.final_url,
                manifest,
                raw_xml: None,
                headers,
                title: filename_from_url(url, "DASH Akışı"),
            }
        }
        "native_direct" => {
            let mut media = resolve_native_direct(url, &lower_path, format_profile);
            if !headers.is_empty() {
                if let SelectedStreamPlan::DirectSeparate {
                    video_headers,
                    audio_headers,
                    ..
                } = &mut media.plan
                {
                    *video_headers = headers.clone();
                    *audio_headers = headers.clone();
                } else if let SelectedStreamPlan::AudioOnlyDirect { audio_headers, .. } =
                    &mut media.plan
                {
                    *audio_headers = headers.clone();
                }
            }
            ResolvedCatalog::SingleSource {
                media: Box::new(media),
                direct_url: Some(url.clone()),
                headers,
            }
        }
        _ => {
            let mut raw = resolve_raw_info(&tools.yt_dlp, process_job, url).await?;
            if !headers.is_empty() {
                for (k, v) in &headers {
                    raw.http_headers.insert(k.clone(), v.clone());
                }
            }
            ResolvedCatalog::Ytdlp {
                raw: Box::new(raw),
                source_url: Some(url.clone()),
            }
        }
    };

    let selection = catalog.default_selection(format_profile, prefs);
    let media = catalog.build_resolved_media(&selection, prefs)?;
    Ok(ResolvedBundle {
        catalog,
        selection,
        media,
    })
}

pub async fn resolve_bridge_catalog(
    input: BridgeResolveInput,
    tools: &ToolPaths,
    process_job: &ProcessJob,
    mut http_config: HttpClientConfig,
    format_profile: FormatProfile,
    prefs: &MediaPreferences,
) -> Result<ResolvedBundle, EngineError> {
    if input.is_drm {
        let reason = input
            .drm_reason
            .unwrap_or_else(|| "DRM korumalı akış indirilemez".to_string());
        return Err(EngineError::Core(CoreError::DrmProtected(reason)));
    }
    let clean_headers = sanitize_bridge_headers(&input.headers);
    let external_subs: Vec<ExternalSubtitleSource> = validate_bridge_subtitles(&input.subtitles)
        .into_iter()
        .map(ExternalSubtitleSource::from)
        .collect();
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

    let custom_title = input
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(body) = clean_body {
        let anchor = parsed_base.unwrap_or_else(|| effective_url.clone());
        if let Some(reason) = detect_raw_manifest_drm(&body) {
            return Err(EngineError::Core(CoreError::DrmProtected(reason)));
        }
        let fmt = sniff_manifest_format(&body).ok_or_else(|| {
            EngineError::Core(CoreError::ManifestParseError(
                "yakalanan manifest HLS veya DASH olarak tanınamadı".to_string(),
            ))
        })?;
        let title = custom_title
            .map(str::to_string)
            .unwrap_or_else(|| filename_from_url(&anchor, "Tarayıcı Akışı"));
        let catalog = match fmt {
            ManifestFormat::Hls => match parse_hls_manifest(&anchor, body.as_bytes())? {
                ValidatedManifest::Master(master) => ResolvedCatalog::HlsMaster {
                    url: anchor,
                    master,
                    headers: clean_headers,
                    title,
                },
                ValidatedManifest::Media(media) => {
                    let dur: f32 = media.segments.iter().map(|s| s.duration_secs).sum();
                    let container = format_profile.target_container();
                    ResolvedCatalog::SingleSource {
                        media: Box::new(ResolvedMedia {
                            title: title.clone(),
                            sanitized_title: SanitizedFilename::from_raw(&title),
                            duration_secs: (dur > 0.0).then_some(f64::from(dur)),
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
                            subtitle_delivery: SubtitleDeliveryMode::Embed,
                            plan: SelectedStreamPlan::InlineHlsMedia {
                                base_url: anchor,
                                raw_manifest: body,
                                headers: clean_headers.clone(),
                            },
                        }),
                        direct_url: None,
                        headers: clean_headers,
                    }
                }
            },
            ManifestFormat::Dash => {
                let manifest = parse_dash_manifest(&anchor, body.as_bytes())?;
                ResolvedCatalog::DashManifest {
                    url: anchor,
                    manifest,
                    raw_xml: Some(body),
                    headers: clean_headers,
                    title,
                }
            }
        };
        let catalog = catalog.with_external_subtitles(external_subs);
        let selection = catalog.default_selection(format_profile, prefs);
        let media = catalog.build_resolved_media(&selection, prefs)?;
        return Ok(ResolvedBundle {
            catalog,
            selection,
            media,
        });
    }

    if !clean_headers.is_empty() {
        http_config.scoped_headers =
            Some(scoped_headers_from_pairs(&effective_url, &clean_headers));
    }
    let mut bundle = resolve_media_catalog_with_headers(
        &effective_url,
        clean_headers,
        tools,
        process_job,
        http_config,
        format_profile,
        prefs,
    )
    .await?;
    if !external_subs.is_empty() {
        bundle.catalog = bundle.catalog.with_external_subtitles(external_subs);
        bundle.selection = bundle.catalog.default_selection(format_profile, prefs);
        bundle.media = bundle
            .catalog
            .build_resolved_media(&bundle.selection, prefs)?;
    }
    if let Some(t) = custom_title {
        bundle.media.title = t.to_string();
        bundle.media.sanitized_title = SanitizedFilename::from_raw(t);
    }
    Ok(bundle)
}
