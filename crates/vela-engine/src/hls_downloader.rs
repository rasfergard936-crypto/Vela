use std::path::Path;
use std::sync::Arc;

use reqwest::Client;
use tokio::sync::watch;
use vela_core::manifest::{parse_hls_manifest, ValidatedManifest};
use vela_core::url::{SafeHttpUrl, ScopedHeaders};
use vela_core::StreamKind;
use vela_store::Store;

use crate::download_dispatch::build_hls_spec;
use crate::error::EngineError;
use crate::http_client::{
    build_http_client, fetch_manifest_bytes_with_retry_policy, FetchedManifest, HttpClientConfig,
};
use crate::rate_control::{stop_from_cancel_rx, BandwidthLimiter, RegulatorConfig, StopSignal};
use crate::regulator::HostRegulator;
use crate::segment_worker::KeyCache;
use crate::segmented::{run_segmented_streams, SegmentedRunOptions};

pub use crate::segmented::{DownloadProgress, DownloadReport, StreamSpec};

struct MasterDownloadOptions<'a> {
    prefer_mkv_highest: bool,
    output_dir: &'a Path,
    progress_tx: &'a watch::Sender<DownloadProgress>,
    stop_rx: watch::Receiver<StopSignal>,
    store: Option<Arc<Store>>,
    job_id: Option<String>,
    raw_headers: Vec<(String, String)>,
    scoped_override: Option<ScopedHeaders>,
}

#[derive(Debug, Clone)]
pub struct HlsInspection {
    pub is_master: bool,
    pub resolution: Option<(u32, u32)>,
    pub has_separate_audio: bool,
    pub video_url: SafeHttpUrl,
    pub audio_url: Option<SafeHttpUrl>,
    pub segment_count_hint: Option<usize>,
}

pub struct HlsEngine {
    client: Client,
    regulator: Arc<HostRegulator>,
    bandwidth_limiter: Option<Arc<BandwidthLimiter>>,
    key_cache: KeyCache,
    scoped_headers: Option<ScopedHeaders>,
    max_retry_after_secs: u64,
    allow_private_network: bool,
}

impl HlsEngine {
    pub fn new(
        http_config: HttpClientConfig,
        regulator_config: RegulatorConfig,
    ) -> Result<Self, EngineError> {
        Self::with_bandwidth(http_config, regulator_config, None)
    }

    pub fn with_bandwidth(
        http_config: HttpClientConfig,
        regulator_config: RegulatorConfig,
        bandwidth_limiter: Option<Arc<BandwidthLimiter>>,
    ) -> Result<Self, EngineError> {
        let max_retry_after_secs = regulator_config.max_retry_after.as_secs().max(1);
        let regulator = Arc::new(HostRegulator::new(regulator_config));
        Self::with_runtime_and_retry(
            http_config,
            regulator,
            bandwidth_limiter,
            max_retry_after_secs,
        )
    }

    pub fn with_runtime(
        http_config: HttpClientConfig,
        regulator: Arc<HostRegulator>,
        bandwidth_limiter: Option<Arc<BandwidthLimiter>>,
    ) -> Result<Self, EngineError> {
        Self::with_runtime_and_retry(http_config, regulator, bandwidth_limiter, 30)
    }

    fn with_runtime_and_retry(
        http_config: HttpClientConfig,
        regulator: Arc<HostRegulator>,
        bandwidth_limiter: Option<Arc<BandwidthLimiter>>,
        max_retry_after_secs: u64,
    ) -> Result<Self, EngineError> {
        let client = build_http_client(&http_config)?;
        Ok(Self {
            client,
            regulator,
            bandwidth_limiter,
            key_cache: KeyCache::default(),
            scoped_headers: http_config.scoped_headers,
            max_retry_after_secs: max_retry_after_secs.max(1),
            allow_private_network: http_config.allow_private_network,
        })
    }

    pub fn regulator(&self) -> &Arc<HostRegulator> {
        &self.regulator
    }

    pub async fn inspect_hls_url(&self, url: &SafeHttpUrl) -> Result<HlsInspection, EngineError> {
        let doc = self
            .fetch_manifest_bytes(url, self.scoped_headers.as_ref())
            .await?;
        match parse_hls_manifest(&doc.final_url, &doc.bytes)? {
            ValidatedManifest::Master(master) => {
                let best = master
                    .variants
                    .iter()
                    .max_by_key(|v| {
                        let is_h264 = v
                            .codecs
                            .as_deref()
                            .is_some_and(|c| c.to_ascii_lowercase().contains("avc1"));
                        (is_h264, v.resolution.map_or(0, |(_, h)| h), v.bandwidth)
                    })
                    .ok_or_else(|| {
                        EngineError::StreamAborted("no variants in master".to_string())
                    })?;
                Ok(HlsInspection {
                    is_master: true,
                    resolution: best.resolution,
                    has_separate_audio: best.paired_audio.is_some(),
                    video_url: best.url.clone(),
                    audio_url: best.paired_audio.as_ref().map(|a| a.url.clone()),
                    segment_count_hint: None,
                })
            }
            ValidatedManifest::Media(media) => Ok(HlsInspection {
                is_master: false,
                resolution: None,
                has_separate_audio: false,
                video_url: url.clone(),
                audio_url: None,
                segment_count_hint: Some(media.segments.len()),
            }),
        }
    }

    pub async fn download_hls_urls(
        &self,
        video_url: &SafeHttpUrl,
        audio_url: Option<&SafeHttpUrl>,
        output_dir: &Path,
        progress_tx: &watch::Sender<DownloadProgress>,
        cancel: watch::Receiver<bool>,
    ) -> Result<DownloadReport, EngineError> {
        let stop_rx = stop_from_cancel_rx(cancel);
        self.download_hls_urls_controlled(
            video_url,
            audio_url,
            None,
            None,
            Vec::new(),
            Vec::new(),
            output_dir,
            progress_tx,
            stop_rx,
            None,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn download_hls_urls_controlled(
        &self,
        video_url: &SafeHttpUrl,
        audio_url: Option<&SafeHttpUrl>,
        video_headers_override: Option<ScopedHeaders>,
        audio_headers_override: Option<ScopedHeaders>,
        video_raw_headers: Vec<(String, String)>,
        audio_raw_headers: Vec<(String, String)>,
        output_dir: &Path,
        progress_tx: &watch::Sender<DownloadProgress>,
        stop_rx: watch::Receiver<StopSignal>,
        store: Option<Arc<Store>>,
        job_id: Option<String>,
    ) -> Result<DownloadReport, EngineError> {
        let v_scoped = video_headers_override.or_else(|| self.scoped_headers.clone());
        let v_doc = self
            .fetch_manifest_bytes(video_url, v_scoped.as_ref())
            .await?;
        match parse_hls_manifest(&v_doc.final_url, &v_doc.bytes)? {
            ValidatedManifest::Master(_) if audio_url.is_none() => {
                self.resolve_and_download_master_with_scoped(
                    video_url,
                    MasterDownloadOptions {
                        prefer_mkv_highest: false,
                        output_dir,
                        progress_tx,
                        stop_rx,
                        store,
                        job_id,
                        raw_headers: video_raw_headers,
                        scoped_override: v_scoped,
                    },
                )
                .await
            }
            ValidatedManifest::Master(_) => Err(EngineError::StreamAborted(
                "unexpected master playlist when separate audio URL was provided".to_string(),
            )),
            ValidatedManifest::Media(video_media) => {
                let mut specs = vec![build_hls_spec(
                    StreamKind::Video,
                    video_media,
                    output_dir.join("video"),
                    &v_doc.final_url,
                    &video_url.origin(),
                    video_raw_headers,
                    v_scoped,
                    &store,
                    &job_id,
                )];
                if let Some(a_url) = audio_url {
                    let a_scoped = audio_headers_override.or_else(|| self.scoped_headers.clone());
                    let a_doc = self.fetch_manifest_bytes(a_url, a_scoped.as_ref()).await?;
                    let ValidatedManifest::Media(audio_media) =
                        parse_hls_manifest(&a_doc.final_url, &a_doc.bytes)?
                    else {
                        return Err(EngineError::StreamAborted(
                            "audio URL did not return a media playlist".to_string(),
                        ));
                    };
                    specs.push(build_hls_spec(
                        StreamKind::Audio,
                        audio_media,
                        output_dir.join("audio"),
                        &a_doc.final_url,
                        &a_url.origin(),
                        audio_raw_headers,
                        a_scoped,
                        &store,
                        &job_id,
                    ));
                }
                self.download_streams_controlled(specs, progress_tx, stop_rx, 0.0)
                    .await
            }
        }
    }

    pub async fn resolve_and_download_master(
        &self,
        master_url: &SafeHttpUrl,
        output_dir: &Path,
        progress_tx: &watch::Sender<DownloadProgress>,
        cancel: watch::Receiver<bool>,
    ) -> Result<DownloadReport, EngineError> {
        let stop_rx = stop_from_cancel_rx(cancel);
        self.resolve_and_download_master_controlled(
            master_url,
            false,
            output_dir,
            progress_tx,
            stop_rx,
            None,
            None,
            Vec::new(),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn resolve_and_download_master_controlled(
        &self,
        master_url: &SafeHttpUrl,
        prefer_mkv_highest: bool,
        output_dir: &Path,
        progress_tx: &watch::Sender<DownloadProgress>,
        stop_rx: watch::Receiver<StopSignal>,
        store: Option<Arc<Store>>,
        job_id: Option<String>,
        raw_headers: Vec<(String, String)>,
    ) -> Result<DownloadReport, EngineError> {
        self.resolve_and_download_master_with_scoped(
            master_url,
            MasterDownloadOptions {
                prefer_mkv_highest,
                output_dir,
                progress_tx,
                stop_rx,
                store,
                job_id,
                raw_headers,
                scoped_override: self.scoped_headers.clone(),
            },
        )
        .await
    }

    async fn resolve_and_download_master_with_scoped(
        &self,
        master_url: &SafeHttpUrl,
        opts: MasterDownloadOptions<'_>,
    ) -> Result<DownloadReport, EngineError> {
        let master_scoped = opts.scoped_override;
        let master_doc = self
            .fetch_manifest_bytes(master_url, master_scoped.as_ref())
            .await?;
        let ValidatedManifest::Master(master) =
            parse_hls_manifest(&master_doc.final_url, &master_doc.bytes)?
        else {
            return Err(EngineError::StreamAborted(
                "expected master playlist, got media playlist".to_string(),
            ));
        };

        let best = master
            .variants
            .iter()
            .max_by_key(|v| {
                let is_h264 = v
                    .codecs
                    .as_deref()
                    .is_some_and(|c| c.to_ascii_lowercase().contains("avc1"));
                (
                    !opts.prefer_mkv_highest && is_h264,
                    v.resolution.map_or(0, |(_, h)| h),
                    v.bandwidth,
                )
            })
            .ok_or_else(|| EngineError::StreamAborted("no variants in master".to_string()))?;

        let video_doc = self
            .fetch_manifest_bytes(&best.url, master_scoped.as_ref())
            .await?;
        let ValidatedManifest::Media(video_media) =
            parse_hls_manifest(&video_doc.final_url, &video_doc.bytes)?
        else {
            return Err(EngineError::StreamAborted(
                "variant URL did not return a media playlist".to_string(),
            ));
        };

        let request_origin = master_url.origin();
        let mut specs = vec![build_hls_spec(
            StreamKind::Video,
            video_media,
            opts.output_dir.join("video"),
            &video_doc.final_url,
            &request_origin,
            opts.raw_headers.clone(),
            master_scoped.clone(),
            &opts.store,
            &opts.job_id,
        )];

        if let Some(audio) = &best.paired_audio {
            let audio_doc = self
                .fetch_manifest_bytes(&audio.url, master_scoped.as_ref())
                .await?;
            let ValidatedManifest::Media(audio_media) =
                parse_hls_manifest(&audio_doc.final_url, &audio_doc.bytes)?
            else {
                return Err(EngineError::StreamAborted(
                    "audio URL did not return a media playlist".to_string(),
                ));
            };
            specs.push(build_hls_spec(
                StreamKind::Audio,
                audio_media,
                opts.output_dir.join("audio"),
                &audio_doc.final_url,
                &request_origin,
                opts.raw_headers,
                master_scoped,
                &opts.store,
                &opts.job_id,
            ));
        }

        self.download_streams_controlled(specs, opts.progress_tx, opts.stop_rx, 0.0)
            .await
    }

    pub async fn download_streams(
        &self,
        streams: Vec<StreamSpec>,
        progress_tx: &watch::Sender<DownloadProgress>,
        cancel: watch::Receiver<bool>,
    ) -> Result<DownloadReport, EngineError> {
        let stop_rx = stop_from_cancel_rx(cancel);
        self.download_streams_controlled(streams, progress_tx, stop_rx, 0.0)
            .await
    }

    pub async fn download_streams_controlled(
        &self,
        streams: Vec<StreamSpec>,
        progress_tx: &watch::Sender<DownloadProgress>,
        stop_rx: watch::Receiver<StopSignal>,
        initial_min_pct: f64,
    ) -> Result<DownloadReport, EngineError> {
        run_segmented_streams(
            streams,
            SegmentedRunOptions {
                client: self.client.clone(),
                regulator: Arc::clone(&self.regulator),
                bandwidth_limiter: self.bandwidth_limiter.clone(),
                key_cache: self.key_cache.clone(),
                max_retry_after_secs: self.max_retry_after_secs,
                mode_label: "hls",
                initial_min_pct,
                progress_tx: progress_tx.clone(),
                stop_rx,
                allow_private_network: self.allow_private_network,
            },
        )
        .await
    }

    async fn fetch_manifest_bytes(
        &self,
        url: &SafeHttpUrl,
        scoped: Option<&ScopedHeaders>,
    ) -> Result<FetchedManifest, EngineError> {
        fetch_manifest_bytes_with_retry_policy(
            &self.client,
            url,
            scoped,
            self.max_retry_after_secs,
            None,
            self.allow_private_network,
        )
        .await
    }
}
