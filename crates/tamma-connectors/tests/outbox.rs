//! Outbox rows are the restart boundary between a connector mutation and its store append.
#![allow(clippy::unwrap_used)]

use serde_json::json;
use tamma_connectors::{
    db,
    events::{ev, mark_delivered, pending, store_request},
};

#[test]
fn committed_outbox_survives_restart_until_acknowledged() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("connectors/db.sqlite");
    let mut db = db::open(&path).unwrap();
    let tx = db.transaction().unwrap();
    ev("CONNECTOR.SYNC.STARTED", json!({})).emit(&tx).unwrap();
    tx.rollback().unwrap();
    assert!(pending(&db, 10).unwrap().is_empty());

    ev(
        "CONNECTOR.SYNC.STARTED",
        json!({"rows":[{"id":1,"unused":null}],"absent":null}),
    )
    .tag("project", "p1")
    .tag("empty", "")
    .tag("bad", "with\nnewline")
    .emit(&db)
    .unwrap();
    ev("CONNECTOR.SYNC.COMPLETED", json!({})).emit(&db).unwrap();
    assert!(pending(&db, 0).unwrap().is_empty());
    let first = pending(&db, 1).unwrap();
    drop(db);
    let db = db::open(&path).unwrap();
    let rows = pending(&db, 2).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(first, rows[..1]);
    let (id, event) = &rows[0];
    assert_eq!(event.payload, json!({"rows":[{"id":1}]}));
    assert_eq!(event.tags, [("project".into(), "p1".into())]);
    assert_eq!(
        store_request(event)
            .unwrap()
            .command
            .unwrap()
            .command_id
            .to_string(),
        event.key.to_string()
    );
    mark_delivered(&db, *id).unwrap();
    mark_delivered(&db, *id).unwrap();
    assert_eq!(pending(&db, 2).unwrap(), rows[1..]);
}

#[test]
#[ignore = "BUG: retrying an outbox row with an invalid key generates a new command id"]
fn malformed_outbox_key_cannot_change_the_store_identity_on_retry() {
    let home = tempfile::tempdir().unwrap();
    let db = db::open(&home.path().join("db.sqlite")).unwrap();
    ev("CONNECTOR.SYNC.STARTED", json!({})).emit(&db).unwrap();
    db.execute("UPDATE event_outbox SET event_key = 'invalid'", [])
        .unwrap();
    if let Ok(first) = pending(&db, 1) {
        assert_eq!(first, pending(&db, 1).unwrap());
    }
}

#[test]
#[ignore = "BUG: merging error detail overwrites the stable code used to decide whether to retry"]
fn adding_error_detail_preserves_the_original_uncertain_outcome() {
    use tamma_connectors::{error::codes, ConnectorError};
    let uncertain = ConnectorError::conflict(codes::UNCERTAIN, "reply lost")
        .with_detail(json!({"code":"REMOTE_RESPONSE","attempt":2}));
    assert!(uncertain.is_uncertain());
    assert_eq!(uncertain.stable_code(), Some(codes::UNCERTAIN));
}

#[test]
fn failed_sync_resumes_at_the_last_committed_page() {
    use tamma_connectors::cache::{commit_cursor, fail_cursor, get_cursor};
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("db.sqlite");
    let db = db::open(&path).unwrap();
    fail_cursor(&db, "a", "r", "s", "offline").unwrap();
    let initial = get_cursor(&db, "a", "r", "s").unwrap().unwrap();
    assert_eq!(initial.bootstrap_state, "pending");
    assert!(initial.cursor.is_none());
    commit_cursor(
        &db,
        "a",
        "r",
        "s",
        Some("page-2"),
        "running",
        Some("w1"),
        10,
        "t1",
    )
    .unwrap();
    fail_cursor(&db, "a", "r", "s", "timeout").unwrap();
    drop(db);
    let db = db::open(&path).unwrap();
    let resumed = get_cursor(&db, "a", "r", "s").unwrap().unwrap();
    assert_eq!(resumed.cursor.as_deref(), Some("page-2"));
    assert_eq!(resumed.last_error.as_deref(), Some("timeout"));
    assert_eq!(resumed.last_success_at.as_deref(), Some("t1"));
    commit_cursor(&db, "a", "r", "s", None, "complete", None, 2, "t2").unwrap();
    let done = get_cursor(&db, "a", "r", "s").unwrap().unwrap();
    assert_eq!(done.entities, 12);
    assert_eq!(done.watermark.as_deref(), Some("w1"));
    assert!(done.cursor.is_none() && done.last_error.is_none());
}
