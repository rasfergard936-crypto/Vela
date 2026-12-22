use std::time::{Duration, Instant};

use tokio::sync::watch;
use vela_core::types::SpeedProfile;
use vela_core::StreamKind;
use vela_engine::rate_control::{BandwidthLimiter, StopSignal};
use vela_engine::regulator::{HostRegulator, RegulatorConfig};

#[tokio::test]
async fn dropped_stop_sender_never_skips_rate_limit_cooldown_sleep() {
    let reg = HostRegulator::new(RegulatorConfig::default());
    reg.on_rate_limit(
        "cooldown.test",
        StreamKind::Video,
        Some(Duration::from_millis(160)),
        0,
    )
    .await;
    let (stop_tx, stop_rx) = watch::channel(StopSignal::Running);
    drop(stop_tx);

    let t0 = Instant::now();
    let res = reg
        .acquire_slot_cancellable("cooldown.test", StreamKind::Video, &stop_rx)
        .await;
    assert!(res.is_ok());
    assert!(
        t0.elapsed() >= Duration::from_millis(120),
        "cooldown sleep was bypassed: {:?}",
        t0.elapsed()
    );
}

#[tokio::test]
async fn update_config_and_bandwidth_set_limit_apply_live() {
    let reg = HostRegulator::new(RegulatorConfig::for_profile(SpeedProfile::Fast));
    drop(reg.acquire_slot("live.test", StreamKind::Video).await);
    reg.update_config(RegulatorConfig::for_profile(SpeedProfile::Gentle));
    let stats = reg.stats_for("live.test").await;
    assert!(stats.video_concurrency <= 3);
    assert!(stats.host_rps <= 12.0);

    let lim = BandwidthLimiter::new(None);
    let (_tx, rx) = watch::channel(StopSignal::Running);
    lim.consume(100_000, &rx).await.unwrap();
    lim.set_limit(Some(200_000));
    let t0 = Instant::now();
    lim.consume(120_000, &rx).await.unwrap();
    assert!(
        t0.elapsed() >= Duration::from_millis(250),
        "expected live bandwidth cap to throttle, elapsed={:?}",
        t0.elapsed()
    );
}
