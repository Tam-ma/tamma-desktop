//! Every event the Lawh runtime emits appends to a real `tamma-store`, redelivers
//! idempotently and carries no nulls, personal paths or secret material.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeSet;

use common::*;
use serde_json::{json, Value};
use tamma_core::{CommandId, EventType, NewEvent, PrincipalId, RequestDigest, StateRoot};
use tamma_lawh::publishers::TypedDocument;
use tamma_lawh::{GateResume, GateResumer, LawhEvent, EVENT_TYPES};
use tamma_store::{AppendRequest, CommandIdentity, Store, StoreConfig};
use tamma_workflows::documents::examples::valid_example;
use tamma_workflows::documents::DocumentTypeKey;

fn request(e: &LawhEvent) -> AppendRequest {
    let mut ev = NewEvent::new(EventType::parse(&e.event_type).unwrap(), e.payload.clone());
    for (k, v) in &e.tags {
        ev = ev.with_tag(k, v).unwrap();
    }
    let mut req = AppendRequest::events(vec![ev]);
    req.command = Some(CommandIdentity {
        principal: PrincipalId::new("tammad.lawh").unwrap(),
        command_id: CommandId::parse(&e.key).unwrap(),
        digest: RequestDigest::compute(
            "lawh.event",
            &json!({"type": e.event_type, "payload": e.payload, "tags": e.tags}),
        ),
    });
    req
}

fn has_null(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Array(a) => a.iter().any(has_null),
        Value::Object(o) => o.values().any(has_null),
        _ => false,
    }
}

struct Ok1;
impl GateResumer for Ok1 {
    fn resume(&self, _r: &GateResume) -> Result<Value, String> {
        Ok(json!({"ok": true}))
    }
}

/// Drives every producer at least once.
fn exercise(h: &H) {
    let ws = h.team("alice", "acme");
    h.member("alice", &ws, "bob", "decider");
    h.project("alice", &ws, "site", json!({}));
    let p = h.publish(
        "alice",
        &ws,
        "site",
        "home",
        &page("Home", &[("intro", "x")]),
        json!([decision("d", "Q", &["a", "b"]), decision("e", "R", &["x"])]),
    );
    let d = &p["decisions"][0];
    h.call("bob", "lawh.decision_answer", json!({"workspace": ws, "decision_id": d["decisionId"], "revision": 1, "option_id": "a", "expected_seq": 0}));
    h.call("bob", "lawh.comment_post", json!({"workspace": ws, "project": "site", "page": "home", "section_id": "intro", "body": "hi", "client_id": "c1"}));
    // Rejected upload, typed publication, gate bind + resume.
    let leak = format!("<p>{}</p>", synthetic_secret());
    let _ = h.lawh.call("lawh.publish", "alice", json!({"workspace": ws, "project": "site", "page": "leak", "title": "x", "files": [{"path": "index.html", "content": leak}]}));
    let doc = TypedDocument {
        document_id: "doc-1".into(),
        document_type: "design".into(),
        schema_version: 1,
        revision: 1,
        digest: "sha256:abc".into(),
        checkpoint: "c".into(),
        title: None,
        body: valid_example(DocumentTypeKey::Design),
    };
    h.call(
        "alice",
        "lawh.publish_document",
        json!({"workspace": ws, "project": "site", "page": "design", "document": doc}),
    );
    h.call("alice", "lawh.gate_bind", json!({"workspace": ws, "project": "site", "page": "design", "decision_key": "acceptance", "workflow_id": "wf", "workflow_generation": 1, "bookmark_id": "bm", "task_id": "t", "task_revision": 0, "response_map": {"accept": "accept", "request_revision": "request_revision", "reject": "reject"}}));
    let ds = h.call(
        "alice",
        "lawh.decisions",
        json!({"workspace": ws, "project": "site", "page": "design"}),
    );
    let acc = ds["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["key"] == "acceptance")
        .unwrap()
        .clone();
    h.call("alice", "lawh.decision_answer", json!({"workspace": ws, "decision_id": acc["decisionId"], "revision": acc["revision"], "option_id": "accept", "expected_seq": 0}));
    h.lawh.drain_gates(&Ok1).unwrap();
    // Agents.
    let r = h.call("alice", "lawh.agent_pair", json!({"workspace": ws, "action": "request", "key_id": "contractkey1", "secret_digest": "e".repeat(64)}));
    h.call("alice", "lawh.agent_pair", json!({"workspace": ws, "action": "approve", "code": r["connectCode"], "projects": ["site"], "scopes": ["read"]}));
    h.call(
        "alice",
        "lawh.agent_pair",
        json!({"workspace": ws, "action": "revoke", "key_id": "contractkey1"}),
    );
    // External link lifecycle.
    let l = h.call("alice", "lawh.external_link", json!({"workspace": ws, "origin": "https://lawh.example", "credential_ref": "vault:x", "project_map": {"e": "site"}}));
    h.call(
        "alice",
        "lawh.external_unlink",
        json!({"workspace": ws, "link_id": l["linkId"]}),
    );
    // Republish rewords d → DECISION.REVISED; GC reaps an orphan.
    h.publish(
        "alice",
        &ws,
        "site",
        "home",
        &page("Home 2", &[]),
        json!([decision("d", "Q2", &["a", "b"])]),
    );
    let orphan = h
        .dir
        .path()
        .join("lawh/objects/tenants")
        .join(&ws)
        .join("blobs")
        .join("c".repeat(64));
    std::fs::create_dir_all(&orphan).unwrap();
    std::fs::write(orphan.join(tamma_lawh::ids::ulid(5)), b"x").unwrap();
    h.call("alice", "lawh.gc", json!({"workspace": ws}));
    // Hosted opt-in, export and erasure records (counts only).
    let account_key = "ab".repeat(20);
    h.lawh
        .set_hosted_consent("alice", &account_key, true)
        .unwrap();
    h.lawh.hosted_record_export("alice", 3, 4096).unwrap();
    h.lawh
        .hosted_forget(
            "alice",
            &account_key,
            "workspace",
            &json!({"pages": 3, "answers": 1, "comments": 2}),
        )
        .unwrap();
}

#[test]
fn every_event_appends_to_a_real_store_without_leaks() {
    let h = H::new();
    exercise(&h);
    let events = h.events.lock().unwrap().clone();
    assert_eq!(h.lawh.outbox_pending().unwrap(), 0, "everything drained");
    let seen: BTreeSet<&str> = events.iter().map(|e| e.event_type.as_str()).collect();
    let declared: BTreeSet<&str> = EVENT_TYPES.iter().copied().collect();
    let missing: Vec<_> = declared.difference(&seen).collect();
    assert!(missing.is_empty(), "never produced: {missing:?}");
    assert!(seen.is_subset(&declared), "undeclared event types");

    let dir = tempfile::tempdir().unwrap();
    let root = StateRoot::open(dir.path()).unwrap();
    let store = Store::open(&root, StoreConfig::default()).unwrap();
    let home_prefix = concat!("/Us", "ers/");
    for e in &events {
        assert!(!has_null(&e.payload), "{}: null in payload", e.event_type);
        let text = e.payload.to_string();
        assert!(
            !text.contains(home_prefix) && !text.contains(concat!("/ho", "me/")),
            "{}: personal path",
            e.event_type
        );
        assert!(
            tamma_lawh::scanner::scan_all(text.as_bytes()).is_none(),
            "{}: key-shaped material",
            e.event_type
        );
        assert!(
            !text.contains("zebra") && !text.contains("<p>"),
            "{}: content leaked",
            e.event_type
        );
        assert!(e.tags.iter().any(|(k, _)| k == "tenantId"));
        store
            .append(request(e))
            .unwrap_or_else(|err| panic!("{} rejected: {err}", e.event_type));
    }
    // Idempotent redelivery: replaying every request appends nothing new.
    let before = store.head().unwrap();
    for e in &events {
        store.append(request(e)).unwrap();
    }
    assert_eq!(store.head().unwrap(), before);
    store.shutdown();
}
