use std::collections::HashMap;
use std::path::Path;

use vela_core::manifest::{
    parse_dash_manifest, parse_hls_manifest, MediaPlaylist, ValidatedManifest,
};
use vela_core::media_select::{scoped_headers_from_pairs, SelectedStreamPlan};
use vela_core::types::FormatProfile;
use vela_core::url::{Origin, SafeHttpUrl};
use vela_core::StreamKind;
use vela_store::models::JobStreamRecord;

use crate::checkpoint::StreamCheckpointMeta;
use crate::error::EngineError;
use crate::http_client::{build_http_client, fetch_manifest_bytes_with_retry};
use crate::pipeline_types::PipelineContext;
use crate::recovery::{load_resume_plan, ResumedJobPlan};
use crate::resolver::resolve_media_url_with_profile;

pub(crate) fn is_url_expired_error(err: &EngineError) -> bool {
    matches!(
        err,
        EngineError::HttpStatus {
            status: 401 | 403 | 410,
            ..
        }
    )
}

struct FreshPlaylist {
    kind: StreamKind,
    base_url: SafeHttpUrl,
    origin: Origin,
    headers: Vec<(String, String)>,
    playlist: MediaPlaylist,
}

pub(crate) async fn refresh_resumed_plan_urls(
    ctx: &PipelineContext,
    work_dir: &Path,
) -> Result<Option<ResumedJobPlan>, EngineError> {
    let job = ctx.store.get_job(&ctx.job_id)?;
    let source_url = SafeHttpUrl::parse(&job.source_url)?;
    let fresh = resolve_media_url_with_profile(
        &source_url,
        &ctx.tools,
        &ctx.process_job,
        ctx.http_config.clone(),
        job.format_profile,
    )
    .await?;

    let streams = ctx.store.list_streams_for_job(&ctx.job_id)?;
    if streams.is_empty() {
        return Ok(None);
    }

    match &ctx.resume_plan {
        Some(ResumedJobPlan::DirectRange { .. }) => {
            refresh_direct_streams(ctx, &streams, &fresh.plan)?;
        }
        Some(ResumedJobPlan::Segmented { .. }) => {
            let fresh_lists = fetch_fresh_playlists(ctx, &fresh.plan, job.format_profile).await?;
            refresh_segmented_streams(ctx, &streams, &fresh_lists)?;
        }
        None => return Ok(None),
    }

    let updated_job = ctx.store.get_job(&ctx.job_id)?;
    load_resume_plan(&ctx.store, &updated_job, work_dir)
}

struct DirectRefreshTarget {
    kind: StreamKind,
    url: SafeHttpUrl,
    headers: Vec<(String, String)>,
}

fn refresh_direct_streams(
    ctx: &PipelineContext,
    streams: &[JobStreamRecord],
    plan: &SelectedStreamPlan,
) -> Result<(), EngineError> {
    let updates: Vec<DirectRefreshTarget> = match plan {
        SelectedStreamPlan::DirectSeparate {
            video_url,
            audio_url,
            video_headers,
            audio_headers,
            ..
        } => {
            let mut v = vec![DirectRefreshTarget {
                kind: StreamKind::Video,
                url: video_url.clone(),
                headers: video_headers.clone(),
            }];
            if let Some(a_url) = audio_url {
                v.push(DirectRefreshTarget {
                    kind: StreamKind::Audio,
                    url: a_url.clone(),
                    headers: audio_headers.clone(),
                });
            }
            v
        }
        SelectedStreamPlan::AudioOnlyDirect {
            audio_url,
            audio_headers,
            ..
        } => vec![DirectRefreshTarget {
            kind: StreamKind::Audio,
            url: audio_url.clone(),
            headers: audio_headers.clone(),
        }],
        _ => {
            return Err(EngineError::StreamAborted(
                "refreshed source no longer provides direct streams".to_string(),
            ));
        }
    };

    for stream in streams {
        let Some(target) = updates.iter().find(|t| t.kind == stream.kind) else {
            continue;
        };
        let mut meta: StreamCheckpointMeta = serde_json::from_str(&stream.headers_json)
            .map_err(|e| EngineError::StreamAborted(format!("corrupt checkpoint meta: {e}")))?;
        meta.headers = target.headers.clone();
        let meta_json = serde_json::to_string(&meta)
            .map_err(|e| EngineError::StreamAborted(format!("serialize meta: {e}")))?;
        ctx.store.update_stream_source(
            &stream.id,
            &target.url,
            &target.url.origin(),
            &meta_json,
        )?;
    }
    Ok(())
}

fn refresh_segmented_streams(
    ctx: &PipelineContext,
    streams: &[JobStreamRecord],
    fresh_lists: &[FreshPlaylist],
) -> Result<(), EngineError> {
    for stream in streams {
        let candidate = fresh_lists
            .iter()
            .find(|f| f.kind == stream.kind)
            .or_else(|| (fresh_lists.len() == 1 && streams.len() == 1).then_some(&fresh_lists[0]));
        let Some(fresh) = candidate else {
            continue;
        };

        let existing = ctx.store.list_all_segments(&stream.id)?;
        let by_seq: HashMap<u64, _> = fresh
            .playlist
            .segments
            .iter()
            .map(|s| (s.seq_index, s))
            .collect();

        let mut url_updates = Vec::new();
        let same_len = existing.len() == fresh.playlist.segments.len();
        for (pos, rec) in existing.iter().enumerate() {
            if rec.state == vela_core::types::SegmentState::Done {
                continue;
            }
            let seg = by_seq
                .get(&rec.seq_index)
                .copied()
                .or_else(|| same_len.then(|| &fresh.playlist.segments[pos]));
            if let Some(s) = seg {
                url_updates.push((
                    rec.seq_index,
                    s.url.as_str().to_string(),
                    s.key.as_ref().map(|k| k.uri.as_str().to_string()),
                ));
            }
        }

        let mut meta: StreamCheckpointMeta = serde_json::from_str(&stream.headers_json)
            .map_err(|e| EngineError::StreamAborted(format!("corrupt checkpoint meta: {e}")))?;
        meta.headers = fresh.headers.clone();
        if let Some(init) = &fresh.playlist.init_segment {
            meta.init_url = Some(init.url.as_str().to_string());
            meta.init_byte_range = init.byte_range.map(|b| (b.offset, b.length));
        }
        let meta_json = serde_json::to_string(&meta)
            .map_err(|e| EngineError::StreamAborted(format!("serialize meta: {e}")))?;
        ctx.store
            .update_stream_source(&stream.id, &fresh.base_url, &fresh.origin, &meta_json)?;
        let _ = ctx
            .store
            .update_pending_segment_urls(&stream.id, &url_updates)?;
    }
    Ok(())
}

async fn fetch_fresh_playlists(
    ctx: &PipelineContext,
    plan: &SelectedStreamPlan,
    profile: FormatProfile,
) -> Result<Vec<FreshPlaylist>, EngineError> {
    let client = build_http_client(&ctx.http_config)?;
    let stop = Some(&ctx.stop_rx);
    let mut out = Vec::new();

    match plan {
        SelectedStreamPlan::HlsMaster { url, headers } => {
            let scoped = (!headers.is_empty()).then(|| scoped_headers_from_pairs(url, headers));
            let master_doc =
                fetch_manifest_bytes_with_retry(&client, url, scoped.as_ref(), 30, stop).await?;
            let ValidatedManifest::Master(master) =
                parse_hls_manifest(&master_doc.final_url, &master_doc.bytes)?
            else {
                return Err(EngineError::StreamAborted(
                    "refreshed HLS master returned media playlist".to_string(),
                ));
            };
            let prefer_mkv = profile == FormatProfile::MkvOriginal;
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
                .ok_or_else(|| EngineError::StreamAborted("no variants in master".to_string()))?;

            let v_doc =
                fetch_manifest_bytes_with_retry(&client, &best.url, scoped.as_ref(), 30, stop)
                    .await?;
            let ValidatedManifest::Media(v_media) =
                parse_hls_manifest(&v_doc.final_url, &v_doc.bytes)?
            else {
                return Err(EngineError::StreamAborted(
                    "refreshed HLS variant is not a media playlist".to_string(),
                ));
            };
            out.push(FreshPlaylist {
                kind: StreamKind::Video,
                base_url: v_doc.final_url,
                origin: url.origin(),
                headers: headers.clone(),
                playlist: v_media,
            });
            if let Some(audio) = &best.paired_audio {
                let a_doc =
                    fetch_manifest_bytes_with_retry(&client, &audio.url, scoped.as_ref(), 30, stop)
                        .await?;
                if let ValidatedManifest::Media(a_media) =
                    parse_hls_manifest(&a_doc.final_url, &a_doc.bytes)?
                {
                    out.push(FreshPlaylist {
                        kind: StreamKind::Audio,
                        base_url: a_doc.final_url,
                        origin: url.origin(),
                        headers: headers.clone(),
                        playlist: a_media,
                    });
                }
            }
        }
        SelectedStreamPlan::HlsSeparate {
            video_url,
            audio_url,
            video_headers,
            audio_headers,
        } => {
            let v_scoped = (!video_headers.is_empty())
                .then(|| scoped_headers_from_pairs(video_url, video_headers));
            let v_doc =
                fetch_manifest_bytes_with_retry(&client, video_url, v_scoped.as_ref(), 30, stop)
                    .await?;
            if let ValidatedManifest::Media(v_media) =
                parse_hls_manifest(&v_doc.final_url, &v_doc.bytes)?
            {
                out.push(FreshPlaylist {
                    kind: StreamKind::Video,
                    base_url: v_doc.final_url,
                    origin: video_url.origin(),
                    headers: video_headers.clone(),
                    playlist: v_media,
                });
            }
            if let Some(a_url) = audio_url {
                let a_scoped = (!audio_headers.is_empty())
                    .then(|| scoped_headers_from_pairs(a_url, audio_headers));
                let a_doc =
                    fetch_manifest_bytes_with_retry(&client, a_url, a_scoped.as_ref(), 30, stop)
                        .await?;
                if let ValidatedManifest::Media(a_media) =
                    parse_hls_manifest(&a_doc.final_url, &a_doc.bytes)?
                {
                    out.push(FreshPlaylist {
                        kind: StreamKind::Audio,
                        base_url: a_doc.final_url,
                        origin: a_url.origin(),
                        headers: audio_headers.clone(),
                        playlist: a_media,
                    });
                }
            }
        }
        SelectedStreamPlan::AudioOnlyHls {
            audio_url,
            audio_headers,
            ..
        } => {
            let a_scoped = (!audio_headers.is_empty())
                .then(|| scoped_headers_from_pairs(audio_url, audio_headers));
            let a_doc =
                fetch_manifest_bytes_with_retry(&client, audio_url, a_scoped.as_ref(), 30, stop)
                    .await?;
            if let ValidatedManifest::Media(a_media) =
                parse_hls_manifest(&a_doc.final_url, &a_doc.bytes)?
            {
                out.push(FreshPlaylist {
                    kind: StreamKind::Audio,
                    base_url: a_doc.final_url,
                    origin: audio_url.origin(),
                    headers: audio_headers.clone(),
                    playlist: a_media,
                });
            }
        }
        SelectedStreamPlan::DashManifest { url, headers, .. } => {
            let scoped = (!headers.is_empty()).then(|| scoped_headers_from_pairs(url, headers));
            let doc =
                fetch_manifest_bytes_with_retry(&client, url, scoped.as_ref(), 30, stop).await?;
            let manifest = parse_dash_manifest(&doc.final_url, &doc.bytes)?;
            let sel = manifest.select_tracks(profile)?;
            if let Some(v) = sel.video {
                out.push(FreshPlaylist {
                    kind: StreamKind::Video,
                    base_url: doc.final_url.clone(),
                    origin: url.origin(),
                    headers: headers.clone(),
                    playlist: v.playlist,
                });
            }
            if let Some(a) = sel.audio {
                out.push(FreshPlaylist {
                    kind: StreamKind::Audio,
                    base_url: doc.final_url,
                    origin: url.origin(),
                    headers: headers.clone(),
                    playlist: a.playlist,
                });
            }
        }
        _ => {
            return Err(EngineError::StreamAborted(
                "refreshed source no longer provides segmented streams".to_string(),
            ));
        }
    }

    Ok(out)
}
