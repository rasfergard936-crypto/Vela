use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::Client;
use tokio::sync::{watch, Mutex};
use tokio::task::JoinSet;
use vela_core::manifest::{parse_hls_manifest, MediaPlaylist, ValidatedManifest};
use vela_core::progress::MonotonicProgressTracker;
use vela_core::state::{transition, JobEvent, JobState};
use vela_core::url::{SafeHttpUrl, ScopedHeaders};
use vela_core::StreamKind;

use crate::error::EngineError;
use crate::http_client::{build_http_client, get_with_scoped_redirects, HttpClientConfig};
use crate::regulator::{HostRegulator, RegulatorConfig};
use crate::segment_worker::KeyCache;
use crate::stream_runner::{run_stream, SharedProgress, StreamRunnerCtx};

#[derive(Debug, Clone)]
pub struct StreamSpec {
    pub kind: StreamKind,
    pub manifest: MediaPlaylist,
    pub output_dir: PathBuf,
}

#[derive(Debug, Clone)]
pub struct DownloadProgress {
    pub state_label: &'static str,
    pub percent: f64,
    pub smoothed_bytes_per_sec: f64,
    pub video_done: usize,
    pub video_total: usize,
    pub audio_done: usize,
    pub audio_total: usize,
    pub rate_limit_hits: u64,
}

impl Default for DownloadProgress {
    fn default() -> Self {
        Self {
            state_label: "queued",
            percent: 0.0,
            smoothed_bytes_per_sec: 0.0,
            video_done: 0,
            video_total: 0,
            audio_done: 0,
            audio_total: 0,
            rate_limit_hits: 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DownloadReport {
    pub video_files: Vec<PathBuf>,
    pub audio_files: Vec<PathBuf>,
    pub video_init_file: Option<PathBuf>,
    pub audio_init_file: Option<PathBuf>,
    pub total_bytes: u64,
    pub http2_responses: u64,
    pub rate_limit_hits: u64,
    pub transport_retries: u64,
    pub max_inter_completion_gap_video: Duration,
    pub max_inter_completion_gap_audio: Duration,
    pub elapsed: Duration,
}

pub struct HlsEngine {
    client: Client,
    regulator: Arc<HostRegulator>,
    key_cache: KeyCache,
    scoped_headers: Option<ScopedHeaders>,
    max_retry_after_secs: u64,
}

impl HlsEngine {
    pub fn new(
        http_config: HttpClientConfig,
        regulator_config: RegulatorConfig,
    ) -> Result<Self, EngineError> {
        let client = build_http_client(&http_config)?;
        let max_retry_after_secs = regulator_config.max_retry_after.as_secs().max(1);
        Ok(Self {
            client,
            regulator: Arc::new(HostRegulator::new(regulator_config)),
            key_cache: KeyCache::default(),
            scoped_headers: http_config.scoped_headers,
            max_retry_after_secs,
        })
    }

    pub fn regulator(&self) -> &Arc<HostRegulator> {
        &self.regulator
    }

    pub async fn resolve_and_download_master(
        &self,
        master_url: &SafeHttpUrl,
        output_dir: &Path,
        progress_tx: &watch::Sender<DownloadProgress>,
        cancel: watch::Receiver<bool>,
    ) -> Result<DownloadReport, EngineError> {
        let master_bytes = self.fetch_manifest_bytes(master_url).await?;
        let ValidatedManifest::Master(master) = parse_hls_manifest(master_url, &master_bytes)?
        else {
            return Err(EngineError::StreamAborted(
                "expected master playlist, got media playlist".to_string(),
            ));
        };

        let best = master
            .variants
            .iter()
            .max_by_key(|v| v.bandwidth)
            .ok_or_else(|| EngineError::StreamAborted("no variants in master".to_string()))?;

        let video_bytes = self.fetch_manifest_bytes(&best.url).await?;
        let ValidatedManifest::Media(video_media) = parse_hls_manifest(&best.url, &video_bytes)?
        else {
            return Err(EngineError::StreamAborted(
                "variant URL did not return a media playlist".to_string(),
            ));
        };

        let mut specs = vec![StreamSpec {
            kind: StreamKind::Video,
            manifest: video_media,
            output_dir: output_dir.join("video"),
        }];

        if let Some(audio) = &best.paired_audio {
            let audio_bytes = self.fetch_manifest_bytes(&audio.url).await?;
            let ValidatedManifest::Media(audio_media) =
                parse_hls_manifest(&audio.url, &audio_bytes)?
            else {
                return Err(EngineError::StreamAborted(
                    "audio URL did not return a media playlist".to_string(),
                ));
            };
            specs.push(StreamSpec {
                kind: StreamKind::Audio,
                manifest: audio_media,
                output_dir: output_dir.join("audio"),
            });
        }

        self.download_streams(specs, progress_tx, cancel).await
    }

    pub async fn download_streams(
        &self,
        streams: Vec<StreamSpec>,
        progress_tx: &watch::Sender<DownloadProgress>,
        cancel: watch::Receiver<bool>,
    ) -> Result<DownloadReport, EngineError> {
        let started_at = Instant::now();
        let video_total: usize = streams
            .iter()
            .filter(|s| s.kind == StreamKind::Video)
            .map(|s| s.manifest.segments.len())
            .sum();
        let audio_total: usize = streams
            .iter()
            .filter(|s| s.kind == StreamKind::Audio)
            .map(|s| s.manifest.segments.len())
            .sum();

        let initial_state = transition(JobState::Queued, JobEvent::BeginDownload)?;
        let shared = Arc::new(Mutex::new(SharedProgress {
            tracker: MonotonicProgressTracker::new(video_total, audio_total),
            video_done: 0,
            audio_done: 0,
            rate_limit_hits: 0,
            state: initial_state,
            started_at,
            bytes_done: 0,
        }));

        let mut set = JoinSet::new();
        for spec in streams {
            let ctx = StreamRunnerCtx {
                client: self.client.clone(),
                regulator: Arc::clone(&self.regulator),
                key_cache: self.key_cache.clone(),
                scoped_headers: self.scoped_headers.clone(),
                max_retry_after_secs: self.max_retry_after_secs,
                shared: Arc::clone(&shared),
                progress_tx: progress_tx.clone(),
                cancel: cancel.clone(),
            };
            set.spawn(async move { run_stream(ctx, spec).await });
        }

        let mut report = DownloadReport {
            video_files: Vec::new(),
            audio_files: Vec::new(),
            video_init_file: None,
            audio_init_file: None,
            total_bytes: 0,
            http2_responses: 0,
            rate_limit_hits: 0,
            transport_retries: 0,
            max_inter_completion_gap_video: Duration::ZERO,
            max_inter_completion_gap_audio: Duration::ZERO,
            elapsed: Duration::ZERO,
        };

        while let Some(joined) = set.join_next().await {
            let res = joined.map_err(|e| EngineError::StreamAborted(e.to_string()))??;
            report.total_bytes = report.total_bytes.saturating_add(res.total_bytes);
            report.http2_responses = report.http2_responses.saturating_add(res.http2_responses);
            report.rate_limit_hits = report.rate_limit_hits.saturating_add(res.rate_limit_hits);
            report.transport_retries = report
                .transport_retries
                .saturating_add(res.transport_retries);

            match res.kind {
                StreamKind::Video => {
                    report.video_init_file = res.init_file;
                    report.video_files = res.files;
                    report.max_inter_completion_gap_video = res.max_inter_completion_gap;
                }
                StreamKind::Audio | StreamKind::Subtitle => {
                    report.audio_init_file = res.init_file;
                    report.audio_files = res.files;
                    report.max_inter_completion_gap_audio = res.max_inter_completion_gap;
                }
            }
        }

        report.elapsed = started_at.elapsed();
        Ok(report)
    }

    async fn fetch_manifest_bytes(&self, url: &SafeHttpUrl) -> Result<Vec<u8>, EngineError> {
        let resp = get_with_scoped_redirects(&self.client, url, self.scoped_headers.as_ref(), None)
            .await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(EngineError::HttpStatus {
                status: status.as_u16(),
                url: url.to_string(),
            });
        }
        Ok(resp.bytes().await?.to_vec())
    }
}
