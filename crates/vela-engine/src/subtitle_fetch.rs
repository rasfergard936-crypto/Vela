use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::Client;
use tokio::sync::watch;
use vela_core::manifest::{parse_hls_manifest, ValidatedManifest};
use vela_core::media_select::scoped_headers_from_pairs;
use vela_core::subtitle::{merge_webvtt_segments, ttml_to_srt, webvtt_to_srt, SubtitleSourcePlan};
use vela_core::url::{SafeHttpUrl, ScopedHeaders};

use crate::error::EngineError;
use crate::http_client::{
    fetch_manifest_bytes_with_retry_policy, get_with_scoped_redirects_with_policy,
};
use crate::rate_control::{check_stop, StopSignal};

#[derive(Debug, Clone)]
pub struct FetchedSubtitle {
    pub path: PathBuf,
    pub language: String,
    pub iso639_2: String,
    pub label: String,
}

pub async fn fetch_subtitles(
    client: &Client,
    subtitles: &[SubtitleSourcePlan],
    work_dir: &Path,
    stop_rx: &watch::Receiver<StopSignal>,
) -> Result<Vec<FetchedSubtitle>, EngineError> {
    fetch_subtitles_with_policy(client, subtitles, work_dir, stop_rx, true).await
}

pub async fn fetch_subtitles_with_policy(
    client: &Client,
    subtitles: &[SubtitleSourcePlan],
    work_dir: &Path,
    stop_rx: &watch::Receiver<StopSignal>,
    allow_private_network: bool,
) -> Result<Vec<FetchedSubtitle>, EngineError> {
    if subtitles.is_empty() {
        return Ok(Vec::new());
    }
    let subs_dir = work_dir.join("subs");
    tokio::fs::create_dir_all(&subs_dir).await?;

    let mut fetched = Vec::with_capacity(subtitles.len());
    for (idx, sub) in subtitles.iter().enumerate() {
        check_stop(stop_rx)?;
        let srt_text = match sub {
            SubtitleSourcePlan::DirectUrl {
                url, headers, ext, ..
            } => {
                let scoped = (!headers.is_empty()).then(|| scoped_headers_from_pairs(url, headers));
                let raw = fetch_text_with_retry(
                    client,
                    url,
                    scoped.as_ref(),
                    stop_rx,
                    allow_private_network,
                )
                .await?;
                normalize_to_srt(&raw, ext)
            }
            SubtitleSourcePlan::HlsPlaylist {
                playlist_url,
                headers,
                ..
            } => {
                let scoped =
                    (!headers.is_empty()).then(|| scoped_headers_from_pairs(playlist_url, headers));
                let doc = fetch_manifest_bytes_with_retry_policy(
                    client,
                    playlist_url,
                    scoped.as_ref(),
                    30,
                    Some(stop_rx),
                    allow_private_network,
                )
                .await?;
                let ValidatedManifest::Media(media) =
                    parse_hls_manifest(&doc.final_url, &doc.bytes)?
                else {
                    return Err(EngineError::StreamAborted(
                        "subtitle HLS playlist did not return a media playlist".to_string(),
                    ));
                };
                let mut seg_texts = Vec::with_capacity(media.segments.len());
                for seg in &media.segments {
                    check_stop(stop_rx)?;
                    let t = fetch_text_with_retry(
                        client,
                        &seg.url,
                        scoped.as_ref(),
                        stop_rx,
                        allow_private_network,
                    )
                    .await?;
                    seg_texts.push(t);
                }
                let refs: Vec<&str> = seg_texts.iter().map(String::as_str).collect();
                webvtt_to_srt(&merge_webvtt_segments(&refs))
            }
            SubtitleSourcePlan::DashPlaylist {
                playlist,
                headers,
                ext,
                ..
            } => {
                let scoped = if headers.is_empty() {
                    None
                } else {
                    playlist
                        .segments
                        .first()
                        .map(|s| scoped_headers_from_pairs(&s.url, headers))
                };
                let mut seg_texts = Vec::with_capacity(playlist.segments.len());
                for seg in &playlist.segments {
                    check_stop(stop_rx)?;
                    let t = fetch_text_with_retry(
                        client,
                        &seg.url,
                        scoped.as_ref(),
                        stop_rx,
                        allow_private_network,
                    )
                    .await?;
                    seg_texts.push(t);
                }
                if ext.eq_ignore_ascii_case("ttml") {
                    seg_texts
                        .iter()
                        .map(|t| ttml_to_srt(t))
                        .collect::<Vec<_>>()
                        .join("\n")
                } else {
                    let refs: Vec<&str> = seg_texts.iter().map(String::as_str).collect();
                    webvtt_to_srt(&merge_webvtt_segments(&refs))
                }
            }
        };

        if srt_text.trim().is_empty() {
            tracing::warn!(lang = %sub.language(), "downloaded subtitle produced no cues; skipping");
            continue;
        }
        let safe_lang = sanitize_lang_tag(sub.language());
        let out_path = subs_dir.join(format!("sub_{idx}_{safe_lang}.srt"));
        tokio::fs::write(&out_path, srt_text.as_bytes()).await?;
        fetched.push(FetchedSubtitle {
            path: out_path,
            language: safe_lang,
            iso639_2: sub.iso639_2().to_string(),
            label: sub.label().to_string(),
        });
    }
    Ok(fetched)
}

pub async fn write_sidecar_subtitles(
    final_media_path: &Path,
    fetched: &[FetchedSubtitle],
) -> Result<Vec<PathBuf>, EngineError> {
    if fetched.is_empty() {
        return Ok(Vec::new());
    }
    let parent = final_media_path.parent().unwrap_or_else(|| Path::new("."));
    let stem = final_media_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "vela".to_string());

    let mut written = Vec::with_capacity(fetched.len());
    let mut used_counts: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    for sub in fetched {
        let count = used_counts.entry(sub.language.clone()).or_insert(0);
        let suffix = if *count == 0 {
            sub.language.clone()
        } else {
            format!("{}_{}", sub.language, *count)
        };
        *count += 1;
        let dest = parent.join(format!("{stem}.{suffix}.srt"));
        tokio::fs::copy(&sub.path, &dest).await?;
        written.push(dest);
    }
    Ok(written)
}

pub async fn copy_ytdlp_sidecar_subtitles(
    work_dir: &Path,
    final_media_path: &Path,
) -> Result<Vec<PathBuf>, EngineError> {
    let parent = final_media_path.parent().unwrap_or_else(|| Path::new("."));
    let stem = final_media_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "vela".to_string());
    let Ok(mut rd) = tokio::fs::read_dir(work_dir).await else {
        return Ok(Vec::new());
    };
    let mut written = Vec::new();
    while let Ok(Some(entry)) = rd.next_entry().await {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(rest) = name
            .strip_prefix("fallback_output.")
            .and_then(|r| r.strip_suffix(".srt"))
        {
            let lang = sanitize_lang_tag(rest);
            let dest = parent.join(format!("{stem}.{lang}.srt"));
            tokio::fs::copy(&path, &dest).await?;
            written.push(dest);
        }
    }
    Ok(written)
}

async fn fetch_text_with_retry(
    client: &Client,
    url: &SafeHttpUrl,
    scoped: Option<&ScopedHeaders>,
    stop_rx: &watch::Receiver<StopSignal>,
    allow_private_network: bool,
) -> Result<String, EngineError> {
    let mut last_err = None;
    for attempt in 0..3u32 {
        check_stop(stop_rx)?;
        match get_with_scoped_redirects_with_policy(
            client,
            url,
            scoped,
            None,
            allow_private_network,
        )
        .await
        {
            Ok((resp, _)) => {
                if resp.status().is_success() {
                    let bytes = resp.bytes().await?;
                    return Ok(String::from_utf8_lossy(&bytes).into_owned());
                }
                let code = resp.status().as_u16();
                last_err = Some(EngineError::HttpStatus {
                    status: code,
                    url: url.to_string(),
                });
                if code < 500 && code != 429 {
                    break;
                }
            }
            Err(err) => last_err = Some(err),
        }
        tokio::time::sleep(Duration::from_millis(250 * u64::from(attempt + 1))).await;
    }
    Err(last_err.unwrap_or_else(|| EngineError::StreamAborted("subtitle fetch failed".to_string())))
}

fn normalize_to_srt(raw: &str, ext: &str) -> String {
    let lower_ext = ext.trim().to_ascii_lowercase();
    let trimmed = raw.trim_start_matches('\u{feff}').trim_start();
    if lower_ext == "srt" && !trimmed.starts_with("WEBVTT") {
        return raw.to_string();
    }
    if lower_ext == "ttml"
        || lower_ext == "srv3"
        || trimmed.starts_with("<?xml")
        || trimmed.starts_with("<tt")
    {
        return ttml_to_srt(raw);
    }
    webvtt_to_srt(raw)
}

fn sanitize_lang_tag(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if cleaned.is_empty() {
        "und".to_string()
    } else {
        cleaned.to_ascii_lowercase()
    }
}

pub(crate) async fn prepare_subtitles_for_pipeline(
    ctx: &crate::pipeline_types::PipelineContext,
    work_dir: &Path,
) -> Result<
    (
        Vec<FetchedSubtitle>,
        Vec<vela_tools::muxer::MuxSubtitleInput>,
    ),
    EngineError,
> {
    if ctx.media.subtitles.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let client = match crate::http_client::build_http_client(&ctx.http_config) {
        Ok(c) => c,
        Err(err) => {
            tracing::warn!(job_id = %ctx.job_id, error = %err, "subtitle client init failed");
            return Ok((Vec::new(), Vec::new()));
        }
    };
    let fetched = match fetch_subtitles_with_policy(
        &client,
        &ctx.media.subtitles,
        work_dir,
        &ctx.stop_rx,
        ctx.http_config.allow_private_network,
    )
    .await
    {
        Ok(items) => items,
        Err(err @ (EngineError::Paused | EngineError::Cancelled)) => return Err(err),
        Err(err) => {
            tracing::warn!(job_id = %ctx.job_id, error = %err, "subtitle fetch failed; continuing without subtitles");
            return Ok((Vec::new(), Vec::new()));
        }
    };
    let want_embed = !ctx.media.container.is_audio_only()
        && matches!(
            ctx.media.subtitle_delivery,
            vela_core::tracks::SubtitleDeliveryMode::Embed
                | vela_core::tracks::SubtitleDeliveryMode::Both
        );
    let mux_subs = if want_embed {
        fetched
            .iter()
            .map(|s| vela_tools::muxer::MuxSubtitleInput {
                path: s.path.clone(),
                language_iso639_2: s.iso639_2.clone(),
                title: s.label.clone(),
            })
            .collect()
    } else {
        Vec::new()
    };
    Ok((fetched, mux_subs))
}

pub(crate) async fn finalize_sidecar_subtitles(
    ctx: &crate::pipeline_types::PipelineContext,
    work_dir: &Path,
    final_path: &Path,
    fetched: &[FetchedSubtitle],
    is_already_muxed: bool,
) {
    let want_sidecar = matches!(
        ctx.media.subtitle_delivery,
        vela_core::tracks::SubtitleDeliveryMode::Sidecar
            | vela_core::tracks::SubtitleDeliveryMode::Both
    ) || (ctx.media.container.is_audio_only() && !fetched.is_empty());
    if !want_sidecar {
        return;
    }
    if is_already_muxed {
        let _ = copy_ytdlp_sidecar_subtitles(work_dir, final_path).await;
    } else if !fetched.is_empty() {
        if let Err(err) = write_sidecar_subtitles(final_path, fetched).await {
            tracing::warn!(job_id = %ctx.job_id, error = %err, "failed writing sidecar subtitles");
        }
    }
}

pub(crate) async fn run_cancellable_mux(
    ctx: &crate::pipeline_types::PipelineContext,
    mux_req: &vela_tools::muxer::MuxRequest,
) -> Result<PathBuf, vela_tools::error::ToolError> {
    let (cancel_tx, cancel_rx) = watch::channel(*ctx.stop_rx.borrow() == StopSignal::Cancel);
    let mut stop_sub = ctx.stop_rx.clone();
    let cancel_bridge = tokio::spawn(async move {
        while stop_sub.changed().await.is_ok() {
            if *stop_sub.borrow() == StopSignal::Cancel {
                let _ = cancel_tx.send(true);
                break;
            }
        }
    });
    let res = vela_tools::muxer::mux_single_pass_cancellable(
        &ctx.tools.ffmpeg,
        &ctx.process_job,
        mux_req,
        Some(cancel_rx),
    )
    .await;
    cancel_bridge.abort();
    res
}
