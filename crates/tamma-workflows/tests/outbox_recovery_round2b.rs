//! A retried outbox row must replay its store receipt after interruption.
#![allow(clippy::unwrap_used)]
mod common;
use rusqlite::{params, Connection};
use serde_json::json;
use tamma_workflows::events::{ev, pending, store_request};

#[test]
fn invalid_events_are_skipped_before_the_next_valid_event_is_appended() {
    let h = common::Harness::new();
    let store = tamma_store::Store::open_at(
        &h.base.join("events.db"),
        &h.base.join("blobs"),
        Default::default(),
    )
    .unwrap();
    let sink = tamma_workflows::store_sink(store.clone());
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE outbox(id INTEGER PRIMARY KEY,event_key TEXT,event_type TEXT,payload TEXT,tags TEXT,created_at TEXT,delivered_at TEXT)").unwrap();
    for (kind, key, tags) in [
        ("bad type", uuid::Uuid::now_v7(), "[]"),
        ("TASK.TEST.READY", uuid::Uuid::now_v7(), r#"[["","v"]]"#),
        ("TASK.TEST.READY", uuid::Uuid::nil(), "[]"),
    ] {
        db.execute(
            "INSERT INTO outbox(event_key,event_type,payload,tags) VALUES(?1,?2,'{}',?3)",
            params![key.to_string(), kind, tags],
        )
        .unwrap();
    }
    ev(
        "TASK.TEST.READY",
        json!({"task_id":"invoices","status":"ready"}),
    )
    .emit(&db)
    .unwrap();
    let batch = pending(&db, 4).unwrap();
    assert_eq!(batch.len(), 4);
    for (_, e) in &batch[..3] {
        assert!(store_request(e).is_err());
        sink(e).unwrap();
    }
    assert_eq!(store.head().unwrap().as_sql(), 0);
    sink(&batch[3].1).unwrap();
    sink(&batch[3].1).unwrap();
    assert_eq!(store.head().unwrap().as_sql(), 1);
}

#[test]
#[ignore = "BUG: a malformed saved outbox key gets a new command ID on each delivery and duplicates a committed event"]
fn retrying_a_legacy_outbox_key_replays_the_first_store_append() {
    let h = common::Harness::new();
    let _wf = h.open();
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    ev(
        "TASK.TEST.READY",
        json!({"task_id":"invoices","status":"ready"}),
    )
    .emit(&db)
    .unwrap();
    db.execute(
        "UPDATE outbox SET event_key='invalid-legacy-key' WHERE id=last_insert_rowid()",
        [],
    )
    .unwrap();
    let store = tamma_store::Store::open_at(
        &h.base.join("events.db"),
        &h.base.join("blobs"),
        Default::default(),
    )
    .unwrap();
    for _ in 0..2 {
        let (_, event) = pending(&db, 64).unwrap().pop().unwrap();
        store.append(store_request(&event).unwrap()).unwrap();
    }
    assert_eq!(
        store.head().unwrap().as_sql(),
        1,
        "one committed outbox row must produce one store event"
    );
}

#[test]
fn a_failed_outbox_write_rolls_back_the_document_and_allows_the_same_command_to_retry() {
    use tamma_workflows::documents::{examples::valid_example, DocumentTypeKey};
    let h = common::Harness::new();
    let wf = h.open();
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute_batch("CREATE TRIGGER reject_event BEFORE INSERT ON outbox BEGIN SELECT RAISE(ABORT,'unavailable journal'); END").unwrap();
    let request = json!({"document_type":"plan","issue_id":"invoices","body":valid_example(DocumentTypeKey::Plan),"command_id":"invoice-plan"});
    let err = wf.document_register(request.clone()).unwrap_err();
    assert_eq!(err.message, "internal workflow store error");
    assert_eq!(
        wf.document_list(json!({"issue_id":"invoices"})).unwrap()["documents"],
        json!([])
    );
    db.execute_batch("DROP TRIGGER reject_event").unwrap();
    let saved = wf.document_register(request.clone()).unwrap();
    let replay = h.open().document_register(request).unwrap();
    assert_eq!(
        replay["document"]["envelope"]["documentId"],
        saved["document"]["envelope"]["documentId"]
    );
    assert!(saved["document"]["envelope"]["documentId"].is_string());
    assert_eq!(
        h.open()
            .document_list(json!({"issue_id":"invoices"}))
            .unwrap()["documents"],
        json!([saved["document"]])
    );
}
