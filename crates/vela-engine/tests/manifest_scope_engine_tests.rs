use tokio::sync::watch;
use vela_core::manifest::{parse_hls_manifest, ValidatedManifest};
use vela_core::url::SafeHttpUrl;
use vela_core::StreamKind;
use vela_engine::hls_downloader::{DownloadProgress, HlsEngine, StreamSpec};
use vela_engine::http_client::HttpClientConfig;
use vela_engine::regulator::RegulatorConfig;

#[tokio::test]
async fn open_audio_blocks_the_entire_stream_set_before_workers_start(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let url = SafeHttpUrl::parse("https://media.invalid/list.m3u8")?;
    let ValidatedManifest::Media(media) = parse_hls_manifest(
        &url,
        b"#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\n0.ts\n#EXT-X-ENDLIST\n",
    )?
    else {
        return Err("expected media".into());
    };
    let video = StreamSpec::simple(
        StreamKind::Video,
        media.clone(),
        dir.path().join("video"),
        url.clone(),
    );
    let mut audio = StreamSpec::simple(StreamKind::Audio, media, dir.path().join("audio"), url);
    audio.manifest.is_vod_ended = false;
    let engine = HlsEngine::new(HttpClientConfig::production(), RegulatorConfig::default())?;
    let (tx, _rx) = watch::channel(DownloadProgress::default());
    let (_cancel, stop) = watch::channel(true);
    let err = engine
        .download_streams(vec![video, audio], &tx, stop)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("henüz"), "{err}");
    assert_eq!(std::fs::read_dir(dir.path())?.count(), 0);
    Ok(())
}
