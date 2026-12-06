#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use common::{append_one, ev, Fixture};
use serde_json::json;
use tamma_core::{EventFilter, EventType, Seq, Tag};
use tamma_store::{EventQuery, SyncResponse};

#[test]
fn paged_sql_and_live_cursor_select_the_same_events_as_the_core_filter() {
    let fx = Fixture::new();
    let store = fx.open();
    let mut sub = store.subscribe();
    for ty in ["THREAD.START.COMPLETED", "THREAD.END.COMPLETED"] {
        for tags in [
            vec![],
            vec![("project", "p")],
            vec![("project", "p"), ("role", "tester")],
            vec![("project", "q"), ("role", "tester")],
        ] {
            let seq = append_one(&store, ev(ty, json!({}), &tags));
            assert_eq!(sub.try_recv().unwrap(), seq);
        }
    }
    let all = store.read_page(&EventQuery::after(Seq::ZERO)).unwrap();
    assert_eq!(all.events.len(), 8);
    for types in [
        vec![],
        vec![EventType::parse("THREAD.END.COMPLETED").unwrap()],
    ] {
        for tags in [
            vec![],
            vec![Tag::new("project", "p").unwrap()],
            vec![
                Tag::new("role", "tester").unwrap(),
                Tag::new("project", "p").unwrap(),
            ],
        ] {
            let filter = EventFilter {
                types: types.clone(),
                tags,
            };
            let expected: Vec<_> = all
                .events
                .iter()
                .filter(|e| filter.matches(e))
                .cloned()
                .collect();
            let mut received = vec![];
            let mut q = EventQuery {
                filter: filter.clone(),
                limit: 1,
                ..EventQuery::after(Seq::ZERO)
            };
            loop {
                let page = store.read_page(&q).unwrap();
                received.extend(page.events);
                if !page.has_more {
                    break;
                }
                assert!(page.next_after_seq > q.after_seq);
                q.after_seq = page.next_after_seq;
            }
            assert_eq!(received, expected);
            let sync = store.sync(&filter, Seq::ZERO).unwrap();
            assert_eq!(sync.high_water(), all.head);
            let SyncResponse::Delta { events, .. } = sync else {
                panic!("eight events fit in a delta")
            };
            assert_eq!(events, expected);
        }
    }
}

#[test]
fn every_registered_reducer_publishes_its_row_and_replays_the_same_patch() {
    use tamma_store::{projection::PROJECTIONS, ReplaySession};
    let fx = Fixture::new();
    let store = fx.open();
    let mut session = ReplaySession::new().unwrap();
    for spec in PROJECTIONS {
        let ty = format!("{}.UPDATE.COMPLETED", spec.aggregate);
        let first = append_one(
            &store,
            ev(
                &ty,
                json!({(spec.id_column):"sample","nested":{"keep":1,"drop":2}}),
                &[],
            ),
        );
        let last = append_one(
            &store,
            ev(
                &ty,
                json!({(spec.id_column):"sample","status":"ready","nested":{"drop":null,"new":3}}),
                &[],
            ),
        );
        let snapshot = store.snapshot().unwrap();
        let table = snapshot
            .tables
            .iter()
            .find(|t| t.name == spec.table)
            .unwrap();
        let row = &table.rows[0];
        assert_eq!(table.rows.len(), 1);
        assert_eq!(row.id, "sample");
        assert_eq!(row.status, "ready");
        assert_eq!(row.state["nested"], json!({"keep":1,"new":3}));
        assert_eq!((row.created_seq, row.last_seq), (first, last));
        let (through, replayed) = session
            .projection_at(&store, last, spec.aggregate, "sample")
            .unwrap();
        assert_eq!(through, last);
        assert!(format!("{session:?}").contains("checkpoints"));
        assert_eq!(replayed.as_ref(), Some(row));
        let (_, earlier) = session
            .projection_at(&store, first, spec.aggregate, "sample")
            .unwrap();
        assert_eq!(earlier.unwrap().status, "update_completed");
    }
}

#[test]
fn state_root_configuration_controls_the_database_and_blob_storage() {
    use tamma_store::{Retention, Store, StoreConfig, Synchronous};
    let fx = Fixture::new();
    let root = tamma_core::StateRoot::open(fx.path()).unwrap();
    for sync in [Synchronous::Normal, Synchronous::Full] {
        let expected = match sync {
            Synchronous::Normal => 1,
            Synchronous::Full => 2,
        };
        let config = StoreConfig {
            synchronous: sync,
            max_blob_bytes: 3,
            ..StoreConfig::default()
        };
        let store = Store::open(&root, config).unwrap();
        assert_eq!(store.db_path(), root.db_path());
        assert!(format!("{store:?}").contains(store.store_id()));
        assert_eq!(store.config().synchronous, sync);
        assert_eq!(store.pragmas().unwrap().synchronous, expected);
        let blob = store.put_blob(b"abc", Retention::Required).unwrap();
        assert!(root
            .blobs_dir()
            .join(&blob.digest[..2])
            .join(&blob.digest)
            .exists());
        let err = store.put_blob(b"abcd", Retention::Required).unwrap_err();
        assert_eq!(err.code(), tamma_core::ErrorCode::InvalidParams);
        assert!(err.is_client_facing());
        store.shutdown();
    }
}
