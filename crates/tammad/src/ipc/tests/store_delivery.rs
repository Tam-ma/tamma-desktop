use super::{lawh, native};
use serde_json::json;
use tamma_computer_use::AuditEvent;
use tamma_lawh::LawhEvent;
use tamma_store::{EventQuery, Store, StoreConfig};

fn fixture() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_at(
        &dir.path().join("history.db"),
        &dir.path().join("blobs"),
        StoreConfig::default(),
    )
    .unwrap();
    (dir, store)
}

fn answer() -> LawhEvent {
    LawhEvent {
        key: tamma_core::CommandId::generate().to_string(),
        event_type: "READING_ROOM.ANSWER.RECORDED".into(),
        payload: json!({"decisionId":"choice-1","optionId":"accept"}),
        tags: vec![("projectId".into(), "example".into())],
        tenant_id: "example".into(),
        project_id: Some("example".into()),
        project_seq: Some(1),
    }
}

#[test]
fn replay_keeps_one_lawh_answer_and_omits_malformed_records() {
    let (_dir, store) = fixture();
    let sink = lawh::store_sink(store.clone());
    let start = store.head().unwrap();
    let event = answer();
    sink(&event).unwrap();
    sink(&event).unwrap();
    let mut bad_key = answer();
    bad_key.key.clear();
    let mut bad_tag = answer();
    bad_tag.tags[0].0.clear();
    let mut bad_type = answer();
    bad_type.event_type.clear();
    for invalid in [bad_key, bad_tag, bad_type] {
        assert!(lawh::store_request(&invalid).is_err());
        sink(&invalid).unwrap();
    }
    let page = store.read_page(&EventQuery::after(start)).unwrap();
    assert_eq!(page.events.len(), 1);
    assert_eq!(
        page.events[0].event_type.as_str(),
        "READING_ROOM.ANSWER.RECORDED"
    );
    assert_eq!(page.events[0].payload["decisionId"], "choice-1");
    assert_eq!(page.events[0].payload["optionId"], "accept");
}

#[test]
#[ignore = "BUG: Lawh acknowledges an uncommitted answer when the store writer closes"]
fn lawh_retains_an_answer_for_redelivery_if_its_writer_closes() {
    let (_dir, store) = fixture();
    let sink = lawh::store_sink(store.clone());
    store.shutdown();
    assert!(
        sink(&answer()).is_err(),
        "an acknowledged answer can leave the outbox"
    );
}

#[test]
fn native_recovery_reads_only_committed_computer_use_events_in_order() {
    let (_dir, store) = fixture();
    let sink = native::store_sink(store.clone());
    let ty = "COMPUTER_USE.EFFECT.UNCERTAIN";
    sink(&AuditEvent::new(ty, json!({"index":1}))).unwrap();
    sink(&AuditEvent::new(
        "THREAD.STATE.CHANGED",
        json!({"state":"idle"}),
    ))
    .unwrap();
    assert!(sink(&AuditEvent::new("", json!({}))).is_err());
    assert!(sink(&AuditEvent::new(ty, json!({})).tag("", "invalid")).is_err());
    sink(&AuditEvent::new(ty, json!({"index":2}))).unwrap();
    let history = native::computer_use_history(&store).unwrap();
    assert_eq!(history.len(), 2);
    for (i, event) in history.iter().enumerate() {
        assert_eq!(event.event_type, ty);
        assert_eq!(event.payload["index"], i + 1);
    }
    store.shutdown();
    assert!(sink(&AuditEvent::new(ty, json!({"index":3}))).is_err());
}
