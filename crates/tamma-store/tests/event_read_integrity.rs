#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use common::{append_one, command, ev, Fixture};
use serde_json::json;
use tamma_core::{command::Boundary, CommandId, EventFilter, Seq};
use tamma_store::{AppendRequest, EventQuery, ReceiptOutcome, ReplaySession, StoreError};

#[test]
fn a_causal_parent_round_trips_through_reopen() {
    let fx = Fixture::new();
    let store = fx.open();
    let parent = store
        .append(AppendRequest::events(vec![ev(
            "LOG.WRITE.COMPLETED",
            json!({}),
            &[],
        )]))
        .unwrap()
        .events
        .remove(0);
    let mut child = ev("LOG.WRITE.COMPLETED", json!({"message":"follow up"}), &[]);
    child.causation_id = Some(parent.event_id);
    append_one(&store, child);
    drop(store);
    let page = fx.open().read_page(&EventQuery::after(parent.seq)).unwrap();
    assert_eq!(page.events.len(), 1);
    assert_eq!(page.events[0].causation_id, Some(parent.event_id));
    assert_eq!(page.events[0].payload["message"], "follow up");
}

#[test]
fn stored_rows_with_unreadable_identifiers_or_schema_versions_report_corruption() {
    for (uuid, version, expected) in [
        ("damaged", 1_i64, "bad uuid"),
        (
            "00000000-0000-0000-0000-000000000001",
            i64::from(u32::MAX) + 1,
            "schema_version",
        ),
    ] {
        let fx = Fixture::new();
        let store = fx.open();
        let conn = rusqlite::Connection::open(fx.db()).unwrap();
        conn.execute("INSERT INTO dcb_events(event_id,type,schema_version,recorded_at,correlation_id,payload) VALUES (?1,'LOG.WRITE.COMPLETED',?2,'2026-01-01T00:00:00Z','00000000-0000-0000-0000-000000000002','{}')",rusqlite::params![uuid, version]).unwrap();
        for error in [
            store.read_page(&EventQuery::after(Seq::ZERO)).unwrap_err(),
            store.sync(&EventFilter::default(), Seq::ZERO).unwrap_err(),
        ] {
            assert!(
                matches!(error, StoreError::Corrupt(ref reason) if reason.contains(expected)),
                "{error}"
            );
        }
    }
}

#[test]
fn concurrent_matches_return_the_earliest_conflict_in_either_selector_order() {
    let fx = Fixture::new();
    let store = fx.open();
    let earliest = append_one(
        &store,
        ev("LOG.WRITE.COMPLETED", json!({}), &[("project", "first")]),
    );
    let head = append_one(
        &store,
        ev("LOG.WRITE.COMPLETED", json!({}), &[("project", "second")]),
    );
    for ids in [["first", "second"], ["second", "first"]] {
        let mut req = AppendRequest::events(vec![ev("LOG.WRITE.COMPLETED", json!({}), &[])]);
        req.command = Some(command(CommandId::generate(), &json!({"ids":ids})));
        req.boundary = Some(Boundary {
            after_seq: Seq::ZERO,
            selectors: ids
                .iter()
                .map(|id| EventFilter::tagged("project", id).unwrap())
                .collect(),
        });
        let conflict = store.append(req.clone()).unwrap();
        assert!(conflict.is_conflict());
        assert!(
            matches!(conflict.receipt.outcome, ReceiptOutcome::Conflict { conflicting_seq, head: actual } if conflicting_seq == earliest && actual == head)
        );
        assert!(store.append(req).unwrap().replayed);
        assert_eq!(store.head().unwrap(), head);
    }
}

#[test]
fn an_invalid_projection_or_payload_leaves_the_store_available_for_replay() {
    let fx = Fixture::new();
    let store = fx.open();
    let mut replay = ReplaySession::new().unwrap();
    let err = replay
        .projection_at(&store, Seq::ZERO, "UNKNOWN", "sample")
        .unwrap_err();
    assert!(matches!(err, StoreError::Invalid(reason) if reason.contains("UNKNOWN")));
    let err = store
        .append(AppendRequest::events(vec![ev(
            "APPROVAL.REQUEST.CREATED",
            json!(null),
            &[],
        )]))
        .unwrap_err();
    assert!(
        matches!(err, StoreError::Reducer {ref reason,..} if reason.contains("approval_id")),
        "{err}"
    );
    assert_eq!(store.head().unwrap(), Seq::ZERO);
    // Older stored events may reach the reducer directly during replay.
    let old = serde_json::from_value(json!({
        "seq":"1","type":"APPROVAL.REQUEST.CREATED","schema_version":1,
        "event_id":"00000000-0000-0000-0000-000000000001",
        "correlation_id":"00000000-0000-0000-0000-000000000002",
        "recorded_at":"2026-01-01T00:00:00Z","payload":null,"tags":[]
    }))
    .unwrap();
    let conn = rusqlite::Connection::open(fx.db()).unwrap();
    let rejected = tamma_store::projection::apply(&conn, &old).unwrap_err();
    assert!(matches!(rejected, StoreError::Reducer {ref reason,..} if reason.contains("object")));
    let seq = append_one(
        &store,
        ev(
            "APPROVAL.REQUEST.CREATED",
            json!({"approval_id":"sample"}),
            &[],
        ),
    );
    assert_eq!(
        replay
            .projection_at(&store, seq, "APPROVAL", "sample")
            .unwrap()
            .1
            .unwrap()
            .id,
        "sample"
    );
}
