use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::Client;
use tokio::io::AsyncWriteExt;
use tokio::sync::{watch, Mutex};
use tokio::task::JoinSet;
use vela_core::progress::MonotonicProgressTracker;
use vela_core::url::{SafeHttpUrl, ScopedHeaders};
use vela_core::StreamKind;

use crate::error::EngineError;
use crate::hls_downloader::DownloadProgress;
use crate::http_client::{build_http_client, get_with_scoped_redirects, HttpClientConfig};

const MAX_RETRIES: u32 = 3;

#[derive(Debug, Clone)]
pub struct DirectStreamSpec {
    pub kind: StreamKind,
    pub url: SafeHttpUrl,
    pub scoped_headers: Option<ScopedHeaders>,
    pub output_path: PathBuf,
    pub expected_bytes: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct DirectDownloadReport {
    pub video_file: Option<PathBuf>,
    pub audio_file: Option<PathBuf>,
    pub total_bytes: u64,
    pub elapsed: Duration,
}

struct SharedDirectProgress {
    tracker: MonotonicProgressTracker,
    video_done: usize,
    video_total: usize,
    audio_done: usize,
    audio_total: usize,
    started_at: Instant,
    bytes_done: u64,
}

pub async fn download_direct_streams(
    client_cfg: &HttpClientConfig,
    streams: Vec<DirectStreamSpec>,
    progress_tx: &watch::Sender<DownloadProgress>,
    cancel: watch::Receiver<bool>,
) -> Result<DirectDownloadReport, EngineError> {
    if *cancel.borrow() {
        return Err(EngineError::Cancelled);
    }
    if streams.is_empty() {
        return Err(EngineError::StreamAborted(
            "no direct streams specified".to_string(),
        ));
    }

    let client = build_http_client(client_cfg)?;
    let started_at = Instant::now();
    let has_video = streams.iter().any(|s| s.kind == StreamKind::Video);
    let has_audio = streams.iter().any(|s| s.kind == StreamKind::Audio);
    let tracker = MonotonicProgressTracker::new(
        if has_video { 1000 } else { 0 },
        if has_audio { 1000 } else { 0 },
    );

    let shared = Arc::new(Mutex::new(SharedDirectProgress {
        tracker,
        video_done: 0,
        video_total: usize::from(has_video),
        audio_done: 0,
        audio_total: usize::from(has_audio),
        started_at,
        bytes_done: 0,
    }));

    let mut set = JoinSet::new();
    for spec in streams {
        let c = client.clone();
        let sh = Arc::clone(&shared);
        let p_tx = progress_tx.clone();
        let c_rx = cancel.clone();
        set.spawn(async move {
            let bytes = download_one_with_retry(&c, &spec, &sh, &p_tx, &c_rx).await?;
            Ok::<(StreamKind, PathBuf, u64), EngineError>((spec.kind, spec.output_path, bytes))
        });
    }

    let mut report = DirectDownloadReport {
        video_file: None,
        audio_file: None,
        total_bytes: 0,
        elapsed: Duration::ZERO,
    };

    while let Some(joined) = set.join_next().await {
        let (kind, path, bytes) =
            joined.map_err(|e| EngineError::StreamAborted(e.to_string()))??;
        report.total_bytes = report.total_bytes.saturating_add(bytes);
        match kind {
            StreamKind::Video => report.video_file = Some(path),
            StreamKind::Audio | StreamKind::Subtitle => report.audio_file = Some(path),
        }
    }

    report.elapsed = started_at.elapsed();
    Ok(report)
}

async fn download_one_with_retry(
    client: &Client,
    spec: &DirectStreamSpec,
    shared: &Arc<Mutex<SharedDirectProgress>>,
    progress_tx: &watch::Sender<DownloadProgress>,
    cancel: &watch::Receiver<bool>,
) -> Result<u64, EngineError> {
    let mut last_err = None;
    for attempt in 0..MAX_RETRIES {
        if *cancel.borrow() {
            return Err(EngineError::Cancelled);
        }
        match download_once(client, spec, shared, progress_tx, cancel).await {
            Ok(bytes) => return Ok(bytes),
            Err(EngineError::Cancelled) => return Err(EngineError::Cancelled),
            Err(err) if attempt + 1 < MAX_RETRIES => {
                last_err = Some(err);
                tokio::time::sleep(Duration::from_millis(400 * u64::from(attempt + 1))).await;
            }
            Err(err) => return Err(err),
        }
    }

    Err(last_err
        .unwrap_or_else(|| EngineError::StreamAborted("direct stream download failed".to_string())))
}

async fn download_once(
    client: &Client,
    spec: &DirectStreamSpec,
    shared: &Arc<Mutex<SharedDirectProgress>>,
    progress_tx: &watch::Sender<DownloadProgress>,
    cancel: &watch::Receiver<bool>,
) -> Result<u64, EngineError> {
    let mut resp =
        get_with_scoped_redirects(client, &spec.url, spec.scoped_headers.as_ref(), None).await?;
    let status = resp.status();
    if !status.is_success() {
        return Err(EngineError::HttpStatus {
            status: status.as_u16(),
            url: spec.url.to_string(),
        });
    }

    let total_expected = resp.content_length().or(spec.expected_bytes);
    if let Some(parent) = spec.output_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let part_path = part_path_for(&spec.output_path);
    let mut file = tokio::fs::File::create(&part_path).await?;
    let mut downloaded: u64 = 0;
    let mut last_units: usize = 0;

    while let Some(chunk) = resp.chunk().await? {
        if *cancel.borrow() {
            drop(file);
            let _ = tokio::fs::remove_file(&part_path).await;
            return Err(EngineError::Cancelled);
        }
        file.write_all(&chunk).await?;
        let chunk_len = chunk.len() as u64;
        downloaded = downloaded.saturating_add(chunk_len);

        let new_units = match total_expected {
            Some(total) if total > 0 => ((downloaded * 1000) / total).min(1000) as usize,
            _ => ((downloaded / 65_536) as usize).min(950),
        };
        if new_units > last_units {
            last_units = new_units;
            emit_direct_progress(shared, progress_tx, spec.kind, new_units, chunk_len).await;
        } else {
            let mut guard = shared.lock().await;
            guard.bytes_done = guard.bytes_done.saturating_add(chunk_len);
        }
    }

    file.flush().await?;
    drop(file);

    if let Some(expected) = total_expected {
        if downloaded != expected {
            let _ = tokio::fs::remove_file(&part_path).await;
            return Err(EngineError::ContentLengthMismatch {
                url: spec.url.to_string(),
                expected,
                actual: downloaded,
            });
        }
    }

    rename_with_av_retry(&part_path, &spec.output_path).await?;
    emit_direct_progress(shared, progress_tx, spec.kind, 1000, 0).await;
    Ok(downloaded)
}

async fn emit_direct_progress(
    shared: &Arc<Mutex<SharedDirectProgress>>,
    progress_tx: &watch::Sender<DownloadProgress>,
    kind: StreamKind,
    units_done: usize,
    extra_bytes: u64,
) {
    let mut guard = shared.lock().await;
    guard.bytes_done = guard.bytes_done.saturating_add(extra_bytes);
    match kind {
        StreamKind::Video => guard.video_done = guard.video_done.max(units_done),
        StreamKind::Audio | StreamKind::Subtitle => {
            guard.audio_done = guard.audio_done.max(units_done);
        }
    }
    let elapsed_secs = guard.started_at.elapsed().as_secs_f64().max(0.001);
    let instant_bps = (guard.bytes_done as f64) / elapsed_secs;
    let vd = guard.video_done;
    let ad = guard.audio_done;
    let snap = guard.tracker.update_download(vd, ad, instant_bps);
    let v_done_count = usize::from(vd >= 1000);
    let a_done_count = usize::from(ad >= 1000);
    let v_tot = guard.video_total;
    let a_tot = guard.audio_total;
    drop(guard);

    let _ = progress_tx.send(DownloadProgress {
        state_label: "downloading",
        percent: snap.percent,
        smoothed_bytes_per_sec: snap.smoothed_bytes_per_sec,
        video_done: v_done_count,
        video_total: v_tot,
        audio_done: a_done_count,
        audio_total: a_tot,
        rate_limit_hits: 0,
    });
}

fn part_path_for(target: &Path) -> PathBuf {
    let mut os = target.as_os_str().to_os_string();
    os.push(".part");
    PathBuf::from(os)
}

async fn rename_with_av_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    for attempt in 0..6u32 {
        match tokio::fs::rename(from, to).await {
            Ok(()) => return Ok(()),
            Err(e)
                if attempt < 5
                    && matches!(
                        e.kind(),
                        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::WouldBlock
                    ) =>
            {
                tokio::time::sleep(Duration::from_millis(15 * u64::from(attempt + 1))).await;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
