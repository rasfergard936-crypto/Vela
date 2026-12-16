use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::time::sleep;
use vela_core::types::SpeedProfile;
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

#[test]
fn profile_defaults_preserve_fast_start_and_lower_min_rps_floor() {
    let smart = RegulatorConfig::for_profile(SpeedProfile::Smart);
    assert_eq!(smart.video_initial_concurrency, 4);
    assert_eq!(smart.video_max_concurrency, 6);
    assert_eq!(smart.audio_initial_concurrency, 2);
    assert_eq!(smart.audio_max_concurrency, 3);
    assert!((smart.host_initial_rps - 14.0).abs() < f64::EPSILON);
    assert!((smart.host_min_rps - 0.25).abs() < f64::EPSILON);

    let fast = RegulatorConfig::for_profile(SpeedProfile::Fast);
    assert_eq!(fast.video_initial_concurrency, 6);
    assert_eq!(fast.video_max_concurrency, 8);
    assert_eq!(fast.audio_initial_concurrency, 3);
    assert_eq!(fast.audio_max_concurrency, 4);
    assert!((fast.host_initial_rps - 22.0).abs() < f64::EPSILON);
    assert!((fast.host_min_rps - 0.50).abs() < f64::EPSILON);

    let gentle = RegulatorConfig::for_profile(SpeedProfile::Gentle);
    assert_eq!(gentle.video_initial_concurrency, 2);
    assert_eq!(gentle.video_max_concurrency, 3);
    assert_eq!(gentle.audio_initial_concurrency, 1);
    assert_eq!(gentle.audio_max_concurrency, 2);
    assert!((gentle.host_initial_rps - 6.0).abs() < f64::EPSILON);
    assert!((gentle.host_min_rps - 0.20).abs() < f64::EPSILON);
}

#[tokio::test]
async fn rate_limit_reduces_active_stream_concurrency_to_one_and_recovers_after_clean_streak() {
    let reg = HostRegulator::new(RegulatorConfig {
        climb_interval: Duration::from_millis(40),
        concurrency_recovery_streak: 4,
        ..RegulatorConfig::for_profile(SpeedProfile::Smart)
    });

    // Initialize both video and audio buckets on the same host.
    drop(reg.acquire_slot("strict.test", StreamKind::Video).await);
    drop(reg.acquire_slot("strict.test", StreamKind::Audio).await);

    // Two hits inside the same cooldown window only step down concurrency once.
    let _ = reg
        .on_rate_limit(
            "strict.test",
            StreamKind::Video,
            Some(Duration::from_millis(15)),
            0,
        )
        .await;
    let _ = reg
        .on_rate_limit(
            "strict.test",
            StreamKind::Audio,
            Some(Duration::from_millis(15)),
            0,
        )
        .await;
    let after_first = reg.stats_for("strict.test").await;
    assert_eq!(after_first.video_concurrency, 3);
    assert_eq!(after_first.audio_concurrency, 1);

    for attempt in 1..20u32 {
        sleep(Duration::from_millis(20)).await;
        let _ = reg
            .on_rate_limit(
                "strict.test",
                StreamKind::Video,
                Some(Duration::from_millis(15)),
                attempt,
            )
            .await;
    }

    let floored = reg.stats_for("strict.test").await;
    assert_eq!(floored.video_concurrency, 1);
    assert_eq!(floored.audio_concurrency, 1);
    assert!(
        floored.host_rps <= 0.26,
        "expected host_rps to reach 0.25 floor, got {}",
        floored.host_rps
    );

    sleep(Duration::from_millis(50)).await;
    for _ in 0..4 {
        reg.on_success("strict.test", StreamKind::Video).await;
        reg.on_success("strict.test", StreamKind::Audio).await;
    }

    let recovered = reg.stats_for("strict.test").await;
    assert!(recovered.video_concurrency >= 2);
    assert!(recovered.audio_concurrency >= 2);
}

#[tokio::test]
async fn default_backoff_curve_escalates_and_caps_at_max_retry_after() {
    let reg = HostRegulator::new(RegulatorConfig::for_profile(SpeedProfile::Smart));
    let expected = [2u64, 5, 10, 15, 25, 30, 30];
    for (attempt, secs) in expected.into_iter().enumerate() {
        let d = reg
            .on_rate_limit("backoff.test", StreamKind::Video, None, attempt as u32)
            .await;
        assert_eq!(d, Duration::from_secs(secs), "attempt {attempt}");
    }

    let capped_reg = HostRegulator::new(RegulatorConfig {
        max_retry_after: Duration::from_secs(12),
        ..RegulatorConfig::default()
    });
    let capped = capped_reg
        .on_rate_limit("backoff-cap.test", StreamKind::Video, None, 3)
        .await;
    assert_eq!(capped, Duration::from_secs(12));
}

#[tokio::test]
async fn overlapping_rate_limits_do_not_starve_penalty_gate() {
    let reg = HostRegulator::new(RegulatorConfig::for_profile(SpeedProfile::Smart));
    drop(reg.acquire_slot("gate.test", StreamKind::Video).await);

    // t=0ms: first hit penalizes once (14.0 -> 9.8, video concurrency 4 -> 3) and opens gate at t=40ms.
    let _ = reg
        .on_rate_limit(
            "gate.test",
            StreamKind::Video,
            Some(Duration::from_millis(40)),
            0,
        )
        .await;
    let s1 = reg.stats_for("gate.test").await;
    assert_eq!(s1.video_concurrency, 3);
    assert!((s1.host_rps - 9.8).abs() < 0.05);

    // t=25ms: overlapping non-penalizing hit pushes cooldown_until to 65ms, must NOT slide gate past 40ms.
    sleep(Duration::from_millis(25)).await;
    let _ = reg
        .on_rate_limit(
            "gate.test",
            StreamKind::Video,
            Some(Duration::from_millis(40)),
            0,
        )
        .await;
    let s2 = reg.stats_for("gate.test").await;
    assert_eq!(s2.video_concurrency, 3);
    assert!((s2.host_rps - 9.8).abs() < 0.05);

    // t=45ms: gate (40ms) has elapsed even though cooldown_until (65ms) has not -> must penalize again.
    sleep(Duration::from_millis(20)).await;
    let _ = reg
        .on_rate_limit(
            "gate.test",
            StreamKind::Video,
            Some(Duration::from_millis(40)),
            1,
        )
        .await;
    let s3 = reg.stats_for("gate.test").await;
    assert_eq!(s3.video_concurrency, 2);
    assert!((s3.host_rps - 6.86).abs() < 0.05);
}

#[tokio::test]
async fn slot_waiters_never_deadlock_under_limit_one_contention() {
    let reg = Arc::new(HostRegulator::new(RegulatorConfig {
        video_initial_concurrency: 1,
        video_max_concurrency: 1,
        video_initial_rps: 100_000.0,
        host_initial_rps: 100_000.0,
        ..RegulatorConfig::default()
    }));

    let mut handles = Vec::new();
    for _ in 0..32 {
        let r = Arc::clone(&reg);
        handles.push(tokio::spawn(async move {
            for _ in 0..20 {
                let slot = r.acquire_slot("race.test", StreamKind::Video).await;
                tokio::task::yield_now().await;
                drop(slot);
            }
        }));
    }

    let joined = tokio::time::timeout(Duration::from_secs(5), async {
        for h in handles {
            let _ = h.await;
        }
    })
    .await;
    assert!(joined.is_ok(), "slot waiters deadlocked under limit=1");
}
