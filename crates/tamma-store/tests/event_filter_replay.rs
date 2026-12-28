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

#[test]
fn bootstrap_snapshot_survives_over_5000_events_and_restart() {
    let root = common::Fixture::new();
    {
        let store = root.open();
        common::append_one(
            &store,
            common::ev(
                "PROJECT.REGISTRATION.RECORDED",
                json!({
                    "project_id": "proj-keep",
                    "projectId": "proj-keep",
                    "name": "Kept Project",
                    "registered": true
                }),
                &[],
            ),
        );
        common::append_one(
            &store,
            common::ev(
                "PROJECT.REGISTRATION.RECORDED",
                json!({
                    "project_id": "proj-gone",
                    "projectId": "proj-gone",
                    "name": "Removed Project",
                    "registered": true
                }),
                &[],
            ),
        );
        common::append_one(
            &store,
            common::ev(
                "PROJECT.REGISTRATION.REMOVED",
                json!({
                    "project_id": "proj-gone",
                    "projectId": "proj-gone"
                }),
                &[],
            ),
        );
        common::append_one(
            &store,
            common::ev(
                "WORKFLOW.RUN.WAITING",
                json!({
                    "workflow_id": "wf-open",
                    "project_id": "proj-keep",
                    "definition_id": "implement",
                    "title": "Waiting run"
                }),
                &[],
            ),
        );
        common::append_one(
            &store,
            common::ev(
                "WORKFLOW.RUN.COMPLETED",
                json!({
                    "workflow_id": "wf-done",
                    "project_id": "proj-keep",
                    "definition_id": "implement",
                    "title": "Finished run"
                }),
                &[],
            ),
        );
        // Append > 5,000 filler events in batches so the original registrations fall past HYDRATE_CAP.
        for batch in 0..52 {
            let events: Vec<_> = (0..100)
                .map(|i| {
                    common::ev(
                        "DAEMON.HEALTH.HEALED",
                        json!({ "tick": batch * 100 + i }),
                        &[],
                    )
                })
                .collect();
            store
                .append(tamma_store::AppendRequest::events(events))
                .unwrap();
        }
        store.shutdown();
    }

    // Reopen the store from disk (simulating a daemon/app restart) and read bootstrap_snapshot.
    let reopened = root.open();
    let snap = reopened.bootstrap_snapshot().unwrap();
    assert!(
        snap.head.get() > 5_000,
        "head={} must exceed 5,000",
        snap.head.get()
    );
    assert_eq!(snap.projects.len(), 1);
    assert_eq!(snap.projects[0].id, "proj-keep");
    assert_eq!(snap.projects[0].state["name"], "Kept Project");
    assert_eq!(snap.workflows.len(), 1);
    assert_eq!(snap.workflows[0].id, "wf-open");
}
