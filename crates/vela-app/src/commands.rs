use std::path::PathBuf;
use std::sync::Arc;

use tauri::{AppHandle, Emitter, State};
use tokio::sync::watch;
use uuid::Uuid;
use vela_core::media_select::{ResolvedMedia, SelectedStreamPlan};
use vela_core::path::SanitizedFilename;
use vela_core::types::{EngineKind, FormatProfile, OutputContainer};
use vela_core::url::SafeHttpUrl;
use vela_engine::hls_downloader::HlsEngine;
use vela_engine::http_client::HttpClientConfig;
use vela_engine::regulator::RegulatorConfig;
use vela_store::models::NewJobRecord;
use vela_tools::installer::{ensure_tools_installed as run_installer, ToolInstallProgress};
use vela_tools::paths::open_in_explorer;
use vela_tools::ytdlp::resolve_url as ytdlp_resolve;

use crate::pipeline::{execute_job_pipeline, PipelineContext};
use crate::state::{
    validate_safe_output_dir, AppState, JobProgressEvent, JobSummaryDto, ResolvedEntry,
    ResolvedMediaDto, ToolInstallProgressDto, ToolStatusDto,
};

#[tauri::command]
pub async fn get_tool_status(state: State<'_, AppState>) -> Result<ToolStatusDto, String> {
    Ok(state.tools.status().into())
}

#[tauri::command]
pub async fn ensure_tools_installed(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<ToolStatusDto, String> {
    let (tx, mut rx) = watch::channel(ToolInstallProgress::default());
    let app_clone = app.clone();
    let forwarder = tokio::spawn(async move {
        while rx.changed().await.is_ok() {
            let snap = rx.borrow().clone();
            let _ = app_clone.emit(
                "vela://tool-progress",
                ToolInstallProgressDto {
                    step: snap.step,
                    percent: snap.percent,
                    done: snap.done,
                },
            );
        }
    });

    let status = run_installer(&state.tools, Some(&tx))
        .await
        .map_err(|e| e.to_string())?;
    drop(tx);
    let _ = forwarder.await;
    Ok(status.into())
}

#[tauri::command]
pub async fn resolve_url(
    state: State<'_, AppState>,
    url: String,
) -> Result<ResolvedMediaDto, String> {
    let safe_url = SafeHttpUrl::parse(&url).map_err(|e| format!("Geçersiz URL: {e}"))?;
    let media = resolve_media_for_url(&state, &safe_url).await?;

    let token = Uuid::new_v4().to_string();
    let dto = ResolvedMediaDto {
        token: token.clone(),
        source_url: safe_url.as_str().to_string(),
        title: media.title.clone(),
        sanitized_title: media.sanitized_title.as_str().to_string(),
        duration_secs: media.duration_secs,
        thumbnail_url: media.thumbnail_url.as_ref().map(|u| u.as_str().to_string()),
        summary: media.summary.clone(),
        container: media.container.extension().to_string(),
        default_output_dir: state.default_output_dir.to_string_lossy().into_owned(),
    };

    state.resolved_cache.lock().await.insert(
        token,
        ResolvedEntry {
            source_url: safe_url.as_str().to_string(),
            media,
        },
    );
    Ok(dto)
}

#[tauri::command]
pub async fn start_download(
    app: AppHandle,
    state: State<'_, AppState>,
    token: String,
) -> Result<String, String> {
    if !state.tools.status().all_ready() {
        return Err("Önce gerekli araçları (yt-dlp / FFmpeg) kurun.".to_string());
    }
    validate_safe_output_dir(&state.default_output_dir).map_err(|e| e.to_string())?;

    let entry = state
        .resolved_cache
        .lock()
        .await
        .remove(&token)
        .ok_or_else(|| "Çözümlenen bağlantı süresi doldu; lütfen tekrar çözümleyin.".to_string())?;

    let job_id = Uuid::new_v4().to_string();
    state
        .store
        .insert_job(&NewJobRecord {
            id: job_id.clone(),
            source_url: entry.source_url,
            title: entry.media.title.clone(),
            thumbnail_url: entry
                .media
                .thumbnail_url
                .as_ref()
                .map(|u| u.as_str().to_string()),
            output_dir: state.default_output_dir.to_string_lossy().into_owned(),
            format_profile: FormatProfile::Mp4Universal,
            quality_target: "best".to_string(),
            engine_kind: entry.media.engine_kind,
            duration_sec: entry.media.duration_secs,
        })
        .map_err(|e| e.to_string())?;

    let (cancel_tx, cancel_rx) = watch::channel(false);
    state
        .active_cancellations
        .lock()
        .await
        .insert(job_id.clone(), cancel_tx);

    let ctx = PipelineContext {
        job_id: job_id.clone(),
        media: entry.media,
        output_dir: state.default_output_dir.clone(),
        store: Arc::clone(&state.store),
        tools: state.tools.clone(),
        process_job: Arc::clone(&state.process_job),
        http_config: HttpClientConfig::default(),
        cancel_rx,
    };
    let cancellations = Arc::clone(&state.active_cancellations);
    let jid_done = job_id.clone();

    tokio::spawn(async move {
        execute_job_pipeline(ctx, move |ev: JobProgressEvent| {
            let _ = app.emit("vela://job-progress", ev);
        })
        .await;
        cancellations.lock().await.remove(&jid_done);
    });

    Ok(job_id)
}

#[tauri::command]
pub async fn cancel_download(state: State<'_, AppState>, job_id: String) -> Result<(), String> {
    if let Some(tx) = state.active_cancellations.lock().await.get(&job_id) {
        let _ = tx.send(true);
    }
    Ok(())
}

#[tauri::command]
pub async fn show_in_folder(path: String) -> Result<(), String> {
    let target = PathBuf::from(path);
    open_in_explorer(&target).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn list_recent_jobs(state: State<'_, AppState>) -> Result<Vec<JobSummaryDto>, String> {
    let records = state.store.list_jobs(20).map_err(|e| e.to_string())?;
    Ok(records.into_iter().map(JobSummaryDto::from).collect())
}

async fn resolve_media_for_url(
    state: &AppState,
    url: &SafeHttpUrl,
) -> Result<ResolvedMedia, String> {
    let lower_path = url
        .as_str()
        .split('?')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if lower_path.ends_with(".m3u8") {
        let engine = HlsEngine::new(HttpClientConfig::default(), RegulatorConfig::default())
            .map_err(|e| e.to_string())?;
        let insp = engine
            .inspect_hls_url(url)
            .await
            .map_err(|e| e.to_string())?;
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

    ytdlp_resolve(&state.tools.yt_dlp, &state.process_job, url)
        .await
        .map_err(|e| e.to_string())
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
