use std::time::Duration;

use vela_core::progress::{
    estimate_eta_from_progress, estimate_eta_secs, MonotonicProgressTracker, SlidingWindowSpeed,
};

#[test]
fn weighted_video_and_audio_progress_maps_to_0_96_range() {
    let mut tracker = MonotonicProgressTracker::new(100, 100);
    assert_eq!(tracker.current_percent(), 0.0);

    // 100% video + 0% audio => 0.85 * 96.0 = 81.6% (never 99.5%!)
    let snap = tracker.update_download(100, 0, 1_000_000.0);
    assert!((snap.percent - 81.6).abs() < 0.001);

    // 100% video + 100% audio => 96.0%
    let snap = tracker.update_download(100, 100, 1_000_000.0);
    assert!((snap.percent - 96.0).abs() < 0.001);
}

#[test]
fn single_stream_progress_maps_linearly_to_96_percent() {
    let mut video_only = MonotonicProgressTracker::new(50, 0);
    let snap = video_only.update_download(25, 0, 500.0);
    assert!((snap.percent - 48.0).abs() < 0.001);

    let mut audio_only = MonotonicProgressTracker::new(0, 40);
    let snap = audio_only.update_download(20, 0, 500.0);
    assert!((snap.percent - 0.0).abs() < 0.001);
    let snap = audio_only.update_download(0, 20, 500.0);
    assert!((snap.percent - 48.0).abs() < 0.001);
}

#[test]
fn monotonic_lock_prevents_backward_jumps_until_retry_reset() {
    let mut tracker = MonotonicProgressTracker::new(100, 100);
    let p1 = tracker.update_download(60, 20, 1000.0).percent;
    let p2 = tracker.update_download(40, 10, 1000.0).percent;
    assert_eq!(p2, p1);

    let p3 = tracker.update_muxing(0.5).percent;
    assert!((p3 - 97.5).abs() < 0.001);
    let p4 = tracker.update_download(10, 10, 1000.0).percent;
    assert_eq!(p4, p3);

    let p5 = tracker.update_verifying(0.5).percent;
    assert!((p5 - 99.5).abs() < 0.001);

    let p6 = tracker.mark_completed().percent;
    assert_eq!(p6, 100.0);

    tracker.reset_for_retry();
    assert_eq!(tracker.current_percent(), 0.0);
}

#[test]
fn ema_speed_smoothing_uses_035_instant_and_065_previous() {
    let mut tracker = MonotonicProgressTracker::new(10, 0);
    let s1 = tracker.update_download(1, 0, 1000.0);
    assert!((s1.smoothed_bytes_per_sec - 1000.0).abs() < 0.001);

    let s2 = tracker.update_download(2, 0, 2000.0);
    // 0.35 * 2000 + 0.65 * 1000 = 700 + 650 = 1350
    assert!((s2.smoothed_bytes_per_sec - 1350.0).abs() < 0.001);
}

#[test]
fn sliding_window_speed_measures_recent_3s_not_cumulative_average() {
    let mut speed = SlidingWindowSpeed::new(Duration::from_secs(3));
    for sec in 1..=5u64 {
        let bps = speed.record(Duration::from_secs(sec), 10_000_000);
        assert!(
            (bps - 10_000_000.0).abs() < 50_000.0,
            "at {sec}s expected ~10MB/s, got {bps}"
        );
    }

    // Drop to 1 MB/s from 6s to 9s; by 9s all 1..=5s samples (cutoff = 6s) are evicted.
    let mut last_bps: f64 = 0.0;
    for sec in 6..=9u64 {
        last_bps = speed.record(Duration::from_secs(sec), 1_000_000);
    }
    assert!(
        (last_bps - 1_000_000.0).abs() < 50_000.0,
        "expected ~1MB/s recent window speed (not cumulative ~6MB/s), got {last_bps}"
    );
}

#[test]
fn sliding_window_speed_drops_to_zero_when_stalled_past_window() {
    let mut speed = SlidingWindowSpeed::new(Duration::from_secs(3));
    let initial = speed.record(Duration::from_secs(1), 3_000_000);
    assert!(initial > 0.0);

    let stalled = speed.record(Duration::from_secs(5), 0);
    assert_eq!(stalled, 0.0);
}

#[test]
fn sliding_window_speed_ramps_accurately_during_initial_window() {
    let mut speed = SlidingWindowSpeed::new(Duration::from_secs(3));
    let bps = speed.record(Duration::from_millis(500), 500_000);
    assert!(
        (bps - 1_000_000.0).abs() < 10_000.0,
        "at 500ms expected ~1MB/s, got {bps}"
    );
}

#[test]
fn monotonic_tracker_windowed_download_keeps_monotonic_percent_and_resets_window() {
    let mut tracker = MonotonicProgressTracker::new(100, 100);
    let s1 = tracker.update_download_windowed(60, 20, 3_000_000, Duration::from_secs(1));
    assert!(s1.percent > 50.0);
    assert!((s1.smoothed_bytes_per_sec - 3_000_000.0).abs() < 10_000.0);

    tracker.record_bytes(1_000_000, Duration::from_secs(2));
    // Backward segment count cannot reduce percent
    let s2 = tracker.update_download_windowed(40, 10, 0, Duration::from_secs(2));
    assert_eq!(s2.percent, s1.percent);
    assert!((s2.smoothed_bytes_per_sec - 2_000_000.0).abs() < 10_000.0);

    tracker.reset_for_retry();
    assert_eq!(tracker.current_percent(), 0.0);
    let s3 = tracker.update_download_windowed(0, 0, 0, Duration::from_secs(1));
    assert_eq!(s3.smoothed_bytes_per_sec, 0.0);
}

#[test]
fn estimate_eta_secs_handles_known_totals_and_edge_cases() {
    assert_eq!(
        estimate_eta_secs(500, Some(1500), 500.0),
        Some(2),
        "1000 bytes at 500 B/s = 2s"
    );
    assert_eq!(
        estimate_eta_secs(500, Some(1501), 500.0),
        Some(3),
        "rounds up fractional seconds"
    );
    assert_eq!(estimate_eta_secs(1500, Some(1500), 500.0), Some(0));
    assert_eq!(estimate_eta_secs(2000, Some(1500), 500.0), Some(0));
    assert_eq!(estimate_eta_secs(500, None, 500.0), None);
    assert_eq!(estimate_eta_secs(500, Some(0), 500.0), None);
    assert_eq!(estimate_eta_secs(500, Some(1500), 0.0), None);
    assert_eq!(estimate_eta_secs(500, Some(1500), f64::NAN), None);
    assert_eq!(estimate_eta_secs(500, Some(1500), f64::INFINITY), None);
    assert_eq!(estimate_eta_secs(0, Some(10_000_000_000), 1.0), None);
}

#[test]
fn estimate_eta_from_progress_uses_total_or_falls_back_to_download_span_percent() {
    assert_eq!(
        estimate_eta_from_progress(1_000, Some(5_000), 20.0, 1_000.0),
        Some(4)
    );
    // HLS/DASH without total_bytes_est: 48% of 96% download span = 50% done -> 1000 remaining
    assert_eq!(
        estimate_eta_from_progress(1_000, None, 48.0, 500.0),
        Some(2)
    );
    // Too early (<= 1.0%) or past download span (>= 96.0%) -> None
    assert_eq!(estimate_eta_from_progress(100, None, 0.5, 500.0), None);
    assert_eq!(estimate_eta_from_progress(100, None, 96.0, 500.0), None);
    assert_eq!(estimate_eta_from_progress(100, None, 48.0, 0.5), None);
}
