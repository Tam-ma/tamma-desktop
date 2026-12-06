#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use serde_json::json;
use tamma_core::{EventFilter, Seq, REPLAY_WINDOW};
use tamma_store::{EventQuery, SyncResponse};

#[test]
fn replay_filters_match_in_memory_routing_and_both_sync_modes_pin_the_same_head() {
    let root = common::Fixture::new();
    let store = root.open();
    for (ty, tag) in [
        ("TASK.OPEN.COMPLETED", "one"),
        ("TASK.OPEN.COMPLETED", "two"),
        ("TASK.CLOSE.COMPLETED", "one"),
    ] {
        common::append_one(
            &store,
            common::ev(ty, json!({"task_id":tag}), &[("task", tag)]),
        );
    }
    let all = store.read_page(&EventQuery::after(Seq::ZERO)).unwrap();
    for (value, expected) in [
        (json!({}), 3),
        (json!({"types":["TASK.OPEN.COMPLETED"]}), 2),
        (json!({"tags":[{"key":"task","value":"one"}]}), 2),
        (
            json!({"types":["TASK.CLOSE.COMPLETED"],"tags":[{"key":"task","value":"one"}]}),
            1,
        ),
        (json!({"tags":[{"key":"absent","value":"none"}]}), 0),
    ] {
        let query: EventQuery = serde_json::from_value(value).unwrap();
        assert_eq!(query.limit, REPLAY_WINDOW);
        let page = store.read_page(&query).unwrap();
        let routed: Vec<_> = all
            .events
            .iter()
            .filter(|e| query.filter.matches(e))
            .collect();
        assert_eq!(routed.len(), expected);
        assert!(page.events.iter().eq(routed));
    }
    let last = all.events.last().unwrap();
    assert_eq!(last.tag("task"), Some("one"));
    assert_eq!(last.tag("absent"), None);
    let delta = store.sync(&EventFilter::all(), Seq::ZERO).unwrap();
    assert_eq!(delta.high_water(), last.seq);
    assert!(matches!(delta, SyncResponse::Delta { events, .. } if events == all.events));
    let ahead = Seq::new(last.seq.get() + 1).unwrap();
    let snapshot = store.sync(&EventFilter::all(), ahead).unwrap();
    assert_eq!(snapshot.high_water(), last.seq);
    assert!(
        matches!(snapshot, SyncResponse::Snapshot { snapshot, .. } if snapshot.head == last.seq)
    );
}
