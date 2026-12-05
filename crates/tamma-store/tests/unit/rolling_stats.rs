use super::{Duration, Instant, StatsState, MAX_SAMPLES, WINDOW};

#[test]
fn expired_samples_leave_the_recent_rate_but_still_count_toward_lifetime_totals() {
    let mut stats = StatsState::default();
    stats.record(12, Duration::from_millis(30));
    // Age the recorded sample instead of waiting for the one-minute window.
    stats.recent[0].0 = Instant::now() - WINDOW - Duration::from_secs(1);
    let before = stats.snapshot();
    assert_eq!(before.recent_events_per_sec, 0.0);
    assert_eq!(before.events_total, 12);

    stats.record(1, Duration::from_millis(5));
    let after = stats.snapshot();
    assert_eq!(stats.recent.len(), 1);
    assert!(after.recent_events_per_sec > 0.0);
    assert_eq!(after.events_total, 13);
    assert_eq!(after.appends_total, 2);
    assert_eq!(after.max_append_ms, 30);
}

#[test]
fn a_full_recent_window_keeps_the_latest_sample_and_preserves_the_lifetime_peak() {
    let mut stats = StatsState::default();
    stats.record(2, Duration::from_millis(15));
    for _ in 0..MAX_SAMPLES {
        stats.record(1, Duration::ZERO);
    }
    assert_eq!(stats.recent.len(), MAX_SAMPLES);
    assert!(stats.recent.iter().all(|(_, events)| *events == 1));
    let wire = stats.snapshot();
    assert_eq!(wire.events_total, MAX_SAMPLES as u64 + 2);
    assert_eq!(wire.appends_total, MAX_SAMPLES as u64 + 1);
    assert_eq!(wire.max_append_ms, 15);
}
