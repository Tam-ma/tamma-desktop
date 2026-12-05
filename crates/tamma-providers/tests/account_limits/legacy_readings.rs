use super::*;
use tamma_providers::{limits, usage::UsageState};

#[test]
fn historical_readings_replace_windows_and_keep_automatic_recheck_available() {
    let mut meter = UsageState::new(1);
    let reading = |id, checked, percent| {
        json!({
            "checked_at_ms": checked, "windows": [{"id":id,"kind":"daily","used_percent":percent}]
        })
    };
    for (time, id, used) in [(100, "old-window", 100), (200, "today", 20)] {
        let snapshot: UsageSnapshot = serde_json::from_value(reading(id, time, used)).unwrap();
        meter.apply_probe(snapshot, 1).unwrap();
    }
    let windows = meter.all_windows(&[], 200);
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].id, "today");
    assert_eq!(windows[0].used_percent, 20.);
    let mut historical = serde_json::to_value(limits::status(&meter, &[], 200)).unwrap();
    historical.as_object_mut().unwrap().remove("can_auto_check");
    let status: limits::LimitStatus = serde_json::from_value(historical).unwrap();
    assert!(status.can_auto_check);
    assert_eq!(status.window_id.as_deref(), Some("today"));
    assert_eq!(status.used_pct, Some(20.));
}
