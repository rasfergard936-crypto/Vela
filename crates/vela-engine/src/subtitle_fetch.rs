use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::Client;
use tokio::sync::watch;
use vela_core::bridge::redact_sensitive_log_text;
use vela_core::manifest::{parse_hls_manifest, ValidatedManifest};
use vela_core::media_select::scoped_headers_from_pairs;
use vela_core::path::sanitize_lang_tag;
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

struct Sidecar {
    source: PathBuf,
    language: String,
    extension: &'static str,
}

fn native_sidecars(fetched: &[FetchedSubtitle]) -> Vec<Sidecar> {
    fetched
        .iter()
        .map(|sub| Sidecar {
            source: sub.path.clone(),
            language: sub.language.clone(),
            extension: "srt",
        })
        .collect()
}

async fn fallback_sidecars(work_dir: &Path) -> Result<Vec<Sidecar>, EngineError> {
    let mut rd = tokio::fs::read_dir(work_dir).await?;
    let mut files = Vec::new();
    while let Some(entry) = rd.next_entry().await? {
        let name = entry.file_name();
        let Some((language, ext)) = name
            .to_str()
            .and_then(|s| s.strip_prefix("fallback_output."))
            .and_then(|s| s.rsplit_once('.'))
        else {
            continue;
        };
        let extension = match ext {
            "srt" => "srt",
            "vtt" => "vtt",
            _ => continue,
        };
        files.push(Sidecar {
            source: entry.path(),
            language: language.to_owned(),
            extension,
        });
    }
    files.sort_by(|a, b| a.source.cmp(&b.source));
    Ok(files)
}

async fn save_sidecars(
    media: &Path,
    files: Vec<Sidecar>,
) -> Result<(Vec<PathBuf>, bool), EngineError> {
    let media = media.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut written = Vec::with_capacity(files.len());
        let mut renamed = false;
        let mut failure = None;
        for file in files {
            match crate::output_path::copy_sidecar(
                &file.source,
                &media,
                &file.language,
                file.extension,
            ) {
                Ok((dest, changed)) => {
                    written.push(dest);
                    renamed |= changed;
                }
                Err(err) => failure = Some(err),
            }
        }
        match failure {
            Some(err) => Err(err),
            None => Ok((written, renamed)),
        }
    })
    .await
    .map_err(std::io::Error::other)?
}

pub async fn write_sidecar_subtitles(
    final_media_path: &Path,
    fetched: &[FetchedSubtitle],
) -> Result<Vec<PathBuf>, EngineError> {
    Ok(save_sidecars(final_media_path, native_sidecars(fetched))
        .await?
        .0)
}

pub async fn copy_ytdlp_sidecar_subtitles(
    work_dir: &Path,
    final_media_path: &Path,
) -> Result<Vec<PathBuf>, EngineError> {
    Ok(
        save_sidecars(final_media_path, fallback_sidecars(work_dir).await?)
            .await?
            .0,
    )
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
            let safe_err = redact_sensitive_log_text(&err.to_string());
            tracing::warn!(job_id = %ctx.job_id, error = %safe_err, "subtitle fetch failed; continuing without subtitles");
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

pub(crate) fn requested_subtitles(ctx: &crate::pipeline_types::PipelineContext) -> usize {
    match &ctx.media.plan {
        vela_core::media_select::SelectedStreamPlan::YtdlpFallback { subtitle_langs, .. } => {
            subtitle_langs.len()
        }
        _ => ctx.media.subtitles.len(),
    }
}

pub(crate) async fn finalize_sidecar_subtitles(
    ctx: &crate::pipeline_types::PipelineContext,
    work_dir: &Path,
    final_path: &Path,
    fetched: &[FetchedSubtitle],
    is_already_muxed: bool,
) -> Option<String> {
    use vela_core::tracks::SubtitleDeliveryMode;

    let requested = requested_subtitles(ctx);
    let missing = "İndirme tamamlandı. Seçilen altyazıların tümü kaydedilemedi.";
    let want_sidecar = matches!(
        ctx.media.subtitle_delivery,
        SubtitleDeliveryMode::Sidecar | SubtitleDeliveryMode::Both
    ) || (ctx.media.container.is_audio_only() && requested > 0);
    if !want_sidecar {
        return (!is_already_muxed && fetched.len() < requested).then(|| missing.to_owned());
    }
    let files = if is_already_muxed {
        fallback_sidecars(work_dir).await
    } else {
        Ok(native_sidecars(fetched))
    };
    let result = match files {
        Ok(files) => save_sidecars(final_path, files).await,
        Err(err) => Err(err),
    };
    match result {
        Err(err) => {
            tracing::warn!(job_id = %ctx.job_id, error = %err, "subtitle delivery failed");
            Some(missing.to_owned())
        }
        Ok((paths, _)) if paths.len() < requested => Some(missing.to_owned()),
        Ok((_, true)) => {
            Some("Mevcut altyazı korundu. Yeni altyazı numaralı bir adla kaydedildi.".into())
        }
        Ok(_) => None,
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
