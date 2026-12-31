use std::path::Path;
use std::sync::Arc;

use reqwest::Client;
use tokio::sync::watch;
use vela_core::manifest::parse_dash_manifest;
use vela_core::types::{FormatProfile, OutputContainer};
use vela_core::url::{Origin, SafeHttpUrl, ScopedHeaders};
use vela_core::StreamKind;
use vela_store::Store;

use crate::checkpoint::CheckpointHandle;
use crate::error::EngineError;
use crate::http_client::{
    build_http_client, fetch_manifest_bytes_with_retry_policy, FetchedManifest, HttpClientConfig,
};
use crate::rate_control::{BandwidthLimiter, RegulatorConfig, StopSignal};
use crate::regulator::HostRegulator;
use crate::segment_worker::KeyCache;
use crate::segmented::{
    run_segmented_streams, DownloadProgress, DownloadReport, SegmentedRunOptions, StreamSpec,
};

#[derive(Debug, Clone)]
pub struct DashInspection {
    pub duration_secs: Option<f64>,
    pub resolution: Option<(u32, u32)>,
    pub has_audio: bool,
    pub audio_copy_ok: bool,
    pub container: OutputContainer,
}

pub struct DashEngine {
    client: Client,
    regulator: Arc<HostRegulator>,
    bandwidth_limiter: Option<Arc<BandwidthLimiter>>,
    scoped_headers: Option<ScopedHeaders>,
    raw_headers: Vec<(String, String)>,
    max_retry_after_secs: u64,
    allow_private_network: bool,
}

impl DashEngine {
    pub fn new(
        http_config: HttpClientConfig,
        regulator_config: RegulatorConfig,
    ) -> Result<Self, EngineError> {
        Self::with_bandwidth(http_config, regulator_config, None, Vec::new())
    }

    pub fn with_bandwidth(
        http_config: HttpClientConfig,
        regulator_config: RegulatorConfig,
        bandwidth_limiter: Option<Arc<BandwidthLimiter>>,
        raw_headers: Vec<(String, String)>,
    ) -> Result<Self, EngineError> {
        let max_retry_after_secs = regulator_config.max_retry_after.as_secs().max(1);
        let regulator = Arc::new(HostRegulator::new(regulator_config));
        Self::with_runtime_and_retry(
            http_config,
            regulator,
            bandwidth_limiter,
            raw_headers,
            max_retry_after_secs,
        )
    }

    pub fn with_runtime(
        http_config: HttpClientConfig,
        regulator: Arc<HostRegulator>,
        bandwidth_limiter: Option<Arc<BandwidthLimiter>>,
        raw_headers: Vec<(String, String)>,
    ) -> Result<Self, EngineError> {
        Self::with_runtime_and_retry(http_config, regulator, bandwidth_limiter, raw_headers, 30)
    }

    fn with_runtime_and_retry(
        http_config: HttpClientConfig,
        regulator: Arc<HostRegulator>,
        bandwidth_limiter: Option<Arc<BandwidthLimiter>>,
        raw_headers: Vec<(String, String)>,
        max_retry_after_secs: u64,
    ) -> Result<Self, EngineError> {
        let client = build_http_client(&http_config)?;
        Ok(Self {
            client,
            regulator,
            bandwidth_limiter,
            scoped_headers: http_config.scoped_headers,
            raw_headers,
            max_retry_after_secs: max_retry_after_secs.max(1),
            allow_private_network: http_config.allow_private_network,
        })
    }

    pub async fn inspect_dash_url(
        &self,
        url: &SafeHttpUrl,
        profile: FormatProfile,
    ) -> Result<DashInspection, EngineError> {
        let doc = self.fetch_mpd_bytes(url).await?;
        let manifest = parse_dash_manifest(&doc.final_url, &doc.bytes)?;
        let sel = manifest.select_tracks(profile)?;
        let resolution = sel.video.as_ref().and_then(|v| v.width.zip(v.height));
        Ok(DashInspection {
            duration_secs: manifest.duration.map(|d| d.as_secs_f64()),
            resolution,
            has_audio: sel.audio.is_some(),
            audio_copy_ok: sel.audio_copy_ok,
            container: profile.target_container(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn download_dash_url(
        &self,
        url: &SafeHttpUrl,
        profile: FormatProfile,
        output_dir: &Path,
        progress_tx: &watch::Sender<DownloadProgress>,
        stop_rx: watch::Receiver<StopSignal>,
        store: Option<Arc<Store>>,
        job_id: Option<String>,
        initial_min_pct: Option<f64>,
    ) -> Result<(DownloadReport, bool), EngineError> {
        self.download_dash_url_selected(
            url,
            profile,
            None,
            None,
            output_dir,
            progress_tx,
            stop_rx,
            store,
            job_id,
            initial_min_pct,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn download_dash_url_selected(
        &self,
        url: &SafeHttpUrl,
        profile: FormatProfile,
        video_track_id: Option<&str>,
        audio_track_id: Option<&str>,
        output_dir: &Path,
        progress_tx: &watch::Sender<DownloadProgress>,
        stop_rx: watch::Receiver<StopSignal>,
        store: Option<Arc<Store>>,
        job_id: Option<String>,
        initial_min_pct: Option<f64>,
    ) -> Result<(DownloadReport, bool), EngineError> {
        let doc = self.fetch_mpd_bytes(url).await?;
        self.download_dash_manifest_bytes_selected(
            &doc.final_url,
            url.origin(),
            &doc.bytes,
            profile,
            video_track_id,
            audio_track_id,
            output_dir,
            progress_tx,
            stop_rx,
            store,
            job_id,
            initial_min_pct,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn download_dash_manifest_bytes(
        &self,
        base_url: &SafeHttpUrl,
        request_origin: Origin,
        bytes: &[u8],
        profile: FormatProfile,
        output_dir: &Path,
        progress_tx: &watch::Sender<DownloadProgress>,
        stop_rx: watch::Receiver<StopSignal>,
        store: Option<Arc<Store>>,
        job_id: Option<String>,
        initial_min_pct: Option<f64>,
    ) -> Result<(DownloadReport, bool), EngineError> {
        self.download_dash_manifest_bytes_selected(
            base_url,
            request_origin,
            bytes,
            profile,
            None,
            None,
            output_dir,
            progress_tx,
            stop_rx,
            store,
            job_id,
            initial_min_pct,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn download_dash_manifest_bytes_selected(
        &self,
        base_url: &SafeHttpUrl,
        request_origin: Origin,
        bytes: &[u8],
        profile: FormatProfile,
        video_track_id: Option<&str>,
        audio_track_id: Option<&str>,
        output_dir: &Path,
        progress_tx: &watch::Sender<DownloadProgress>,
        stop_rx: watch::Receiver<StopSignal>,
        store: Option<Arc<Store>>,
        job_id: Option<String>,
        initial_min_pct: Option<f64>,
    ) -> Result<(DownloadReport, bool), EngineError> {
        let manifest = parse_dash_manifest(base_url, bytes)?;
        let sel = manifest.select_tracks_for(
            profile,
            video_track_id,
            audio_track_id,
            vela_core::tracks::AudioLanguagePreference::Original,
        )?;
        let audio_copy_ok = sel.audio_copy_ok;

        let mut specs = Vec::new();
        if let Some(video) = sel.video {
            specs.push(self.build_spec(
                StreamKind::Video,
                video.playlist,
                output_dir.join("video"),
                base_url,
                &request_origin,
                &store,
                &job_id,
            ));
        }
        if let Some(audio) = sel.audio {
            specs.push(self.build_spec(
                StreamKind::Audio,
                audio.playlist,
                output_dir.join("audio"),
                base_url,
                &request_origin,
                &store,
                &job_id,
            ));
        }

        let report = run_segmented_streams(
            specs,
            SegmentedRunOptions {
                client: self.client.clone(),
                regulator: Arc::clone(&self.regulator),
                bandwidth_limiter: self.bandwidth_limiter.clone(),
                key_cache: KeyCache::default(),
                max_retry_after_secs: self.max_retry_after_secs,
                mode_label: "dash",
                initial_min_pct: initial_min_pct.unwrap_or(0.0),
                progress_tx: progress_tx.clone(),
                stop_rx,
                allow_private_network: self.allow_private_network,
            },
        )
        .await?;
        Ok((report, audio_copy_ok))
    }

    #[allow(clippy::too_many_arguments)]
    fn build_spec(
        &self,
        kind: StreamKind,
        playlist: vela_core::manifest::MediaPlaylist,
        output_dir: PathBuf,
        base_url: &SafeHttpUrl,
        request_origin: &Origin,
        store: &Option<Arc<Store>>,
        job_id: &Option<String>,
    ) -> StreamSpec {
        let checkpoint = store
            .as_ref()
            .zip(job_id.as_ref())
            .map(|(st, jid)| CheckpointHandle {
                store: Arc::clone(st),
                job_id: jid.clone(),
                stream_id: format!("{jid}:{}", kind.as_str()),
            });
        StreamSpec {
            kind,
            manifest: playlist,
            output_dir,
            base_url: base_url.clone(),
            request_origin: request_origin.clone(),
            raw_headers: self.raw_headers.clone(),
            scoped_headers: self.scoped_headers.clone(),
            checkpoint,
            pre_completed_segments: 0,
            pre_completed_bytes: 0,
            pre_verified_seqs: std::collections::HashSet::new(),
        }
    }

    async fn fetch_mpd_bytes(&self, url: &SafeHttpUrl) -> Result<FetchedManifest, EngineError> {
        fetch_manifest_bytes_with_retry_policy(
            &self.client,
            url,
            self.scoped_headers.as_ref(),
            self.max_retry_after_secs,
            None,
            self.allow_private_network,
        )
        .await
    }
}

use std::path::PathBuf;
