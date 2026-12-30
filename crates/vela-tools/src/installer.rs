mod archive;

use std::time::{Duration, Instant};

use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use vela_core::url::SafeHttpUrl;

use vela_core::platform::YTDLP_EXE_NAME;

use crate::error::ToolError;
use crate::paths::{ToolPaths, ToolStatus};

use archive::write_atomic_sync_exec;
pub use archive::{
    extract_ffmpeg_bins_from_tar_xz, extract_ffmpeg_bins_from_zip, parse_sha256_for_filename,
    verify_sha256_constant_time,
};

const ALLOWED_TOOL_HOSTS: &[&str] = &[
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "www.gyan.dev",
    "gyan.dev",
];

#[derive(Debug, Clone, Copy)]
pub struct FfmpegDownloadSource {
    pub name: &'static str,
    pub archive_url: &'static str,
    pub sha_url: &'static str,
    pub checksum_filename: &'static str,
}

/// Asset published on the yt-dlp GitHub release for the current platform.
pub const YTDLP_RELEASE_ASSET: &str = if cfg!(windows) {
    "yt-dlp.exe"
} else if cfg!(target_os = "macos") {
    "yt-dlp_macos"
} else {
    "yt-dlp_linux"
};

const YTDLP_EXE_URL: &str = if cfg!(windows) {
    "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe"
} else if cfg!(target_os = "macos") {
    "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_macos"
} else {
    "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux"
};
const YTDLP_SUMS_URL: &str =
    "https://github.com/yt-dlp/yt-dlp/releases/latest/download/SHA2-256SUMS";

#[cfg(windows)]
pub const FFMPEG_SOURCES: &[FfmpegDownloadSource] = &[
    FfmpegDownloadSource {
        name: "GitHub (BtbN)",
        archive_url: "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl.zip",
        sha_url: "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/checksums.sha256",
        checksum_filename: "ffmpeg-master-latest-win64-gpl.zip",
    },
    FfmpegDownloadSource {
        name: "gyan.dev",
        archive_url: "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip",
        sha_url: "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip.sha256",
        checksum_filename: "ffmpeg-release-essentials.zip",
    },
];

/// Linux x86_64 uses the static BtbN GPL release tarball (verified by BtbN's SHA-256 manifest).
#[cfg(all(unix, target_arch = "x86_64", not(target_os = "macos")))]
pub const FFMPEG_SOURCES: &[FfmpegDownloadSource] = &[FfmpegDownloadSource {
    name: "GitHub (BtbN)",
    archive_url: "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-linux64-gpl.tar.xz",
    sha_url: "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/checksums.sha256",
    checksum_filename: "ffmpeg-master-latest-linux64-gpl.tar.xz",
}];

#[cfg(not(any(windows, all(unix, target_arch = "x86_64", not(target_os = "macos")))))]
pub const FFMPEG_SOURCES: &[FfmpegDownloadSource] = &[];

#[derive(Debug, Clone, Copy)]
struct ProgressSpan {
    label: &'static str,
    start_pct: f64,
    end_pct: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolInstallProgress {
    pub step: String,
    pub percent: f64,
    pub done: bool,
}

pub fn validate_tool_download_url(url: &SafeHttpUrl) -> Result<(), ToolError> {
    if !url.scheme().eq_ignore_ascii_case("https") {
        return Err(ToolError::UntrustedHost(format!(
            "HTTPS is required, got {}",
            url.scheme()
        )));
    }
    let host = url.host();
    if !ALLOWED_TOOL_HOSTS
        .iter()
        .any(|allowed| host.eq_ignore_ascii_case(allowed))
    {
        return Err(ToolError::UntrustedHost(host.to_string()));
    }
    Ok(())
}

pub async fn ensure_tools_installed(
    paths: &ToolPaths,
    progress_tx: Option<&watch::Sender<ToolInstallProgress>>,
) -> Result<ToolStatus, ToolError> {
    let current = paths.status();
    if current.all_ready() {
        emit_progress(progress_tx, "Araçlar hazır", 100.0, true);
        return Ok(current);
    }

    tokio::fs::create_dir_all(&paths.bin_dir).await?;
    let client = Client::builder()
        .use_rustls_tls()
        .https_only(true)
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(120))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;

    if !current.yt_dlp_ready {
        emit_progress(
            progress_tx,
            &format!("{YTDLP_EXE_NAME} indiriliyor..."),
            15.0,
            false,
        );
        let sum_url = SafeHttpUrl::parse(YTDLP_SUMS_URL)?;
        let bin_url = SafeHttpUrl::parse(YTDLP_EXE_URL)?;
        let sums_bytes = fetch_allowlisted_bytes(&client, &sum_url, None, None).await?;
        let sums_text = String::from_utf8_lossy(&sums_bytes);
        let expected = parse_sha256_for_filename(&sums_text, YTDLP_RELEASE_ASSET)?;
        let ytdlp_span = ProgressSpan {
            label: "yt-dlp indiriliyor",
            start_pct: 15.0,
            end_pct: 40.0,
        };
        let exe_bytes =
            fetch_allowlisted_bytes(&client, &bin_url, progress_tx, Some(ytdlp_span)).await?;
        verify_sha256_constant_time(&exe_bytes, &expected)?;
        write_atomic_sync_exec(&paths.yt_dlp, &exe_bytes)?;
    }

    if !current.ffmpeg_ready || !current.ffprobe_ready {
        let archive_bytes = download_verified_ffmpeg_archive(&client, progress_tx).await?;
        emit_progress(progress_tx, "FFmpeg çıkarılıyor...", 85.0, false);
        let bin_dir = paths.bin_dir.clone();
        tokio::task::spawn_blocking(move || extract_ffmpeg_archive(&archive_bytes, &bin_dir))
            .await
            .map_err(|e| ToolError::ProcessFailed(e.to_string()))??;
    }

    let final_status = paths.status();
    if !final_status.all_ready() {
        return Err(ToolError::ToolMissing(
            "bazı araçlar kurulum sonrasında bulunamadı".to_string(),
        ));
    }
    emit_progress(progress_tx, "Araçlar hazır", 100.0, true);
    Ok(final_status)
}

#[cfg(windows)]
fn extract_ffmpeg_archive(bytes: &[u8], bin_dir: &std::path::Path) -> Result<(), ToolError> {
    extract_ffmpeg_bins_from_zip(bytes, bin_dir)
}

#[cfg(not(windows))]
fn extract_ffmpeg_archive(bytes: &[u8], bin_dir: &std::path::Path) -> Result<(), ToolError> {
    extract_ffmpeg_bins_from_tar_xz(bytes, bin_dir)
}

async fn download_verified_ffmpeg_archive(
    client: &Client,
    progress_tx: Option<&watch::Sender<ToolInstallProgress>>,
) -> Result<Vec<u8>, ToolError> {
    let mut last_err = None;
    for source in FFMPEG_SOURCES {
        match try_download_ffmpeg_source(client, source, progress_tx).await {
            Ok(bytes) => return Ok(bytes),
            Err(err) => {
                tracing::warn!(
                    source = source.name,
                    error = %err,
                    "FFmpeg source failed, trying next"
                );
                last_err = Some(err);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| {
        ToolError::ProcessFailed("no FFmpeg download sources configured".to_string())
    }))
}

async fn try_download_ffmpeg_source(
    client: &Client,
    source: &FfmpegDownloadSource,
    progress_tx: Option<&watch::Sender<ToolInstallProgress>>,
) -> Result<Vec<u8>, ToolError> {
    let sha_url = SafeHttpUrl::parse(source.sha_url)?;
    let archive_url = SafeHttpUrl::parse(source.archive_url)?;
    emit_progress(progress_tx, "FFmpeg paketi indiriliyor...", 45.0, false);
    let sha_bytes = fetch_allowlisted_bytes(client, &sha_url, None, None).await?;
    let sha_text = String::from_utf8_lossy(&sha_bytes);
    let expected = parse_sha256_for_filename(&sha_text, source.checksum_filename)?;
    let span = ProgressSpan {
        label: "FFmpeg paketi indiriliyor",
        start_pct: 45.0,
        end_pct: 85.0,
    };
    let archive_bytes =
        fetch_allowlisted_bytes(client, &archive_url, progress_tx, Some(span)).await?;
    verify_sha256_constant_time(&archive_bytes, &expected)?;
    Ok(archive_bytes)
}

async fn fetch_allowlisted_bytes(
    client: &Client,
    url: &SafeHttpUrl,
    progress_tx: Option<&watch::Sender<ToolInstallProgress>>,
    span: Option<ProgressSpan>,
) -> Result<Vec<u8>, ToolError> {
    const MAX_REDIRECTS: usize = 6;
    let mut current = url.clone();

    for _ in 0..=MAX_REDIRECTS {
        validate_tool_download_url(&current)?;
        let resp = client.get(current.as_str()).send().await?;
        if resp.status().is_redirection() {
            if let Some(loc) = resp.headers().get(reqwest::header::LOCATION) {
                let loc_str = loc.to_str().map_err(|_| {
                    ToolError::ProcessFailed("non-UTF8 redirect Location".to_string())
                })?;
                current = current.resolve(loc_str)?;
                continue;
            }
        }
        if !resp.status().is_success() {
            return Err(ToolError::ProcessFailed(format!(
                "download failed ({}) from {}",
                resp.status().as_u16(),
                current
            )));
        }
        return read_response_bytes(resp, progress_tx, span).await;
    }

    Err(ToolError::ProcessFailed(format!(
        "exceeded redirect limit for {url}"
    )))
}

async fn read_response_bytes(
    mut resp: reqwest::Response,
    progress_tx: Option<&watch::Sender<ToolInstallProgress>>,
    span: Option<ProgressSpan>,
) -> Result<Vec<u8>, ToolError> {
    let total = resp.content_length();
    let initial_cap = total
        .and_then(|n| usize::try_from(n).ok())
        .map_or(0, |n| n.min(256 * 1024 * 1024));
    let mut out = Vec::with_capacity(initial_cap);
    let mut last_emit = Instant::now();

    while let Some(chunk) = resp.chunk().await? {
        out.extend_from_slice(&chunk);
        match span {
            Some(s) if last_emit.elapsed() >= Duration::from_millis(250) => {
                emit_download_progress(progress_tx, s, out.len() as u64, total);
                last_emit = Instant::now();
            }
            _ => {}
        }
    }
    if let Some(s) = span {
        emit_download_progress(progress_tx, s, out.len() as u64, total);
    }
    Ok(out)
}

fn emit_download_progress(
    tx: Option<&watch::Sender<ToolInstallProgress>>,
    span: ProgressSpan,
    downloaded: u64,
    total: Option<u64>,
) {
    let dl_mb = downloaded as f64 / (1024.0 * 1024.0);
    let (step, pct) = match total {
        Some(t) if t > 0 => {
            let ratio = (downloaded as f64 / t as f64).clamp(0.0, 1.0);
            let tot_mb = t as f64 / (1024.0 * 1024.0);
            let pct = span.start_pct + ratio * (span.end_pct - span.start_pct);
            (
                format!("{}... ({dl_mb:.1} / {tot_mb:.1} MB)", span.label),
                pct,
            )
        }
        _ => (format!("{}... ({dl_mb:.1} MB)", span.label), span.start_pct),
    };
    emit_progress(tx, &step, pct, false);
}

fn emit_progress(
    tx: Option<&watch::Sender<ToolInstallProgress>>,
    step: &str,
    percent: f64,
    done: bool,
) {
    if let Some(sender) = tx {
        let _ = sender.send(ToolInstallProgress {
            step: step.to_string(),
            percent,
            done,
        });
    }
}
