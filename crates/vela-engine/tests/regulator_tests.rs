use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::time::sleep;
use vela_core::StreamKind;
use vela_engine::regulator::{HostRegulator, RegulatorConfig};

#[tokio::test]
async fn enforces_independent_video_and_audio_concurrency_limits() {
    let reg = Arc::new(HostRegulator::new(RegulatorConfig {
        video_initial_rps: 1000.0,
        audio_initial_rps: 1000.0,
        host_initial_rps: 1000.0,
        ..RegulatorConfig::default()
    }));

    let active_video = Arc::new(AtomicUsize::new(0));
    let max_video = Arc::new(AtomicUsize::new(0));
    let active_audio = Arc::new(AtomicUsize::new(0));
    let max_audio = Arc::new(AtomicUsize::new(0));

    let mut handles = Vec::new();
    for i in 0..12 {
        let reg = Arc::clone(&reg);
        let active_v = Arc::clone(&active_video);
        let max_v = Arc::clone(&max_video);
        let active_a = Arc::clone(&active_audio);
        let max_a = Arc::clone(&max_audio);
        let kind = if i % 2 == 0 {
            StreamKind::Video
        } else {
            StreamKind::Audio
        };
        handles.push(tokio::spawn(async move {
            let _slot = reg.acquire_slot("cdn.test", kind).await;
            let (active, max) = match kind {
                StreamKind::Video => (active_v, max_v),
                _ => (active_a, max_a),
            };
            let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
            max.fetch_max(cur, Ordering::SeqCst);
            sleep(Duration::from_millis(40)).await;
            active.fetch_sub(1, Ordering::SeqCst);
        }));
    }

    for h in handles {
        h.await.unwrap();
    }

    assert!(max_video.load(Ordering::SeqCst) <= 4);
    assert!(max_audio.load(Ordering::SeqCst) <= 2);
}

#[tokio::test]
async fn audio_token_bucket_paces_at_soft_rps_ceiling() {
    let reg = HostRegulator::new(RegulatorConfig {
        audio_initial_rps: 8.0,
        host_initial_rps: 30.0,
        ..RegulatorConfig::default()
    });

    let start = Instant::now();
    // 5 audio requests at 8 req/s => first immediate, 4 gaps of 125ms = ~500ms
    for _ in 0..5 {
        let _slot = reg.acquire_slot("cdn.test", StreamKind::Audio).await;
    }
    let elapsed = start.elapsed();
    assert!(
        elapsed >= Duration::from_millis(420),
        "audio burst went too fast: {elapsed:?}"
    );
}

#[tokio::test]
async fn simultaneous_429s_deduplicate_rps_penalty_and_respect_retry_after() {
    let reg = HostRegulator::new(RegulatorConfig {
        host_initial_rps: 14.0,
        backoff_factor: 0.70,
        max_retry_after: Duration::from_secs(30),
        ..RegulatorConfig::default()
    });

    // Two concurrent requests hit 429 at the same time; only ONE 0.70 drop should apply
    let delay1 = reg
        .on_rate_limit(
            "cdn.test",
            StreamKind::Audio,
            Some(Duration::from_secs(2)),
            0,
        )
        .await;
    let delay2 = reg
        .on_rate_limit(
            "cdn.test",
            StreamKind::Video,
            Some(Duration::from_secs(90)),
            0,
        )
        .await;

    assert_eq!(delay1, Duration::from_secs(2));
    // Retry-After capped at 30s
    assert_eq!(delay2, Duration::from_secs(30));

    let stats = reg.stats_for("cdn.test").await;
    // 14.0 * 0.70 = 9.8 (not 14.0 * 0.49 = 6.86)
    assert!(
        (stats.host_rps - 9.8).abs() < 0.05,
        "got {}",
        stats.host_rps
    );
    assert_eq!(stats.rate_limit_hits, 2);
}

#[tokio::test]
async fn vbr_small_segments_never_penalize_rps_and_clean_traffic_climbs_rps() {
    let reg = HostRegulator::new(RegulatorConfig {
        host_initial_rps: 10.0,
        climb_interval: Duration::from_millis(60),
        climb_step: 0.5,
        concurrency_recovery_streak: 4,
        ..RegulatorConfig::default()
    });

    // Trigger one 429 first: 10.0 * 0.70 = 7.0
    let _ = reg
        .on_rate_limit(
            "cdn.test",
            StreamKind::Video,
            Some(Duration::from_millis(30)),
            0,
        )
        .await;
    let after_rl = reg.stats_for("cdn.test").await;
    assert!((after_rl.host_rps - 7.0).abs() < 0.05);

    sleep(Duration::from_millis(80)).await;
    // Many clean successes (VBR dark scenes / tiny segments do not change RPS negatively)
    for _ in 0..8 {
        reg.on_success("cdn.test", StreamKind::Video).await;
    }

    let recovered = reg.stats_for("cdn.test").await;
    assert!(
        recovered.host_rps >= 7.5,
        "expected RPS climb after cooldown+clean interval, got {}",
        recovered.host_rps
    );
    assert!(
        recovered.video_concurrency >= 5,
        "expected concurrency recovery via independent streak, got {}",
        recovered.video_concurrency
    );
}

#[tokio::test]
async fn isolated_transport_errors_do_not_crush_rps_but_sustained_errors_step_down() {
    let reg = HostRegulator::new(RegulatorConfig {
        host_initial_rps: 14.0,
        consecutive_transport_error_threshold: 3,
        ..RegulatorConfig::default()
    });

    // 2 isolated errors followed by success should not drop host RPS
    reg.on_transport_error("cdn.test", StreamKind::Video).await;
    reg.on_transport_error("cdn.test", StreamKind::Video).await;
    let s1 = reg.stats_for("cdn.test").await;
    assert!((s1.host_rps - 14.0).abs() < 0.01);

    reg.on_success("cdn.test", StreamKind::Video).await;
    // 3 consecutive errors should step down gently (x 0.85)
    reg.on_transport_error("cdn.test", StreamKind::Video).await;
    reg.on_transport_error("cdn.test", StreamKind::Video).await;
    reg.on_transport_error("cdn.test", StreamKind::Video).await;
    let s2 = reg.stats_for("cdn.test").await;
    assert!(s2.host_rps < 14.0 && s2.host_rps >= 11.5);
    assert_eq!(s2.transport_errors, 5);
}
