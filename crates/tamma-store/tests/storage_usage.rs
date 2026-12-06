//! The Storage page's read of the event store: counts, growth and the breakdown by family.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use serde_json::json;
use tamma_store::AppendRequest;

#[test]
fn event_stats_count_growth_and_families() {
    let fx = Fixture::new();
    let store = fx.open();
    store
        .append(AppendRequest::events(vec![
            ev("GIT.STEP.STARTED", json!({"a": 1}), &[]),
            ev("GIT.STEP.COMPLETED", json!({"a": 2}), &[]),
            ev(
                "PROVIDER_RUN.TURN.RECORDED",
                json!({"long": "x".repeat(100)}),
                &[],
            ),
        ]))
        .unwrap();
    // A cutoff in the past counts everything; one in the future counts nothing.
    let stats = store
        .event_stats(&["2000-01-01T00:00:00Z".into(), "2999-01-01T00:00:00Z".into()])
        .unwrap();
    assert_eq!(stats.event_count, 3);
    assert_eq!(stats.since[0].events, 3);
    assert_eq!(stats.since[1].events, 0);
    assert_eq!(stats.since[1].payload_bytes, 0);
    assert_eq!(stats.since[0].cutoff, "2000-01-01T00:00:00Z");
    let names: Vec<_> = stats
        .families
        .iter()
        .map(|f| (f.family.as_str(), f.events))
        .collect();
    // Largest payloads first.
    assert_eq!(names, vec![("PROVIDER_RUN", 1), ("GIT", 2)]);
    assert!(stats.families[0].payload_bytes > 100);
    assert_eq!(
        stats.since[0].payload_bytes,
        stats.families.iter().map(|f| f.payload_bytes).sum::<u64>()
    );
}
