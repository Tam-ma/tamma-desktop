//! D10-4: all 17 typed document publishers and the workflow gate resume-once contract.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Mutex;

use common::*;
use serde_json::{json, Value};
use tamma_lawh::publishers::{document_types, render, TypedDocument};
use tamma_lawh::{ErrorKind, GateResume, GateResumer};
use tamma_workflows::documents::examples::valid_example;
use tamma_workflows::documents::DocumentTypeKey;

fn doc(key: DocumentTypeKey, body: Value) -> TypedDocument {
    TypedDocument {
        document_id: format!("doc-{}", key.wire()),
        document_type: key.wire().to_owned(),
        schema_version: 1,
        revision: 3,
        digest: format!("sha256:{}", sha_hex(body.to_string().as_bytes())),
        checkpoint: "chk-7".into(),
        title: None,
        body,
    }
}

#[test]
fn typed_renderer_contract_for_all_seventeen() {
    let registry: Vec<&str> = DocumentTypeKey::ALL.iter().map(|k| k.wire()).collect();
    assert_eq!(
        document_types(),
        registry,
        "publisher registry matches the D4 registry"
    );
    for doc_type in DocumentTypeKey::ALL {
        let d = doc(*doc_type, valid_example(*doc_type));
        let a = render(&d).unwrap();
        let b = render(&d).unwrap();
        assert_eq!(a.html, b.html, "{doc_type}: deterministic bytes");
        assert_eq!(a.sections, b.sections, "{doc_type}: stable anchors");
        assert!(a.sections.len() >= 2, "{doc_type}: typed sections");
        for (id, _) in &a.sections {
            assert!(
                a.html.contains(&format!("id=\"{id}\"")),
                "{doc_type}: anchor {id}"
            );
        }
        for lineage in [
            "lawh:documentId",
            "lawh:revision",
            "lawh:digest",
            "lawh:checkpoint",
            "lawh:schemaVersion",
        ] {
            assert!(a.html.contains(lineage), "{doc_type}: {lineage}");
        }
        assert!(
            !a.html.to_ascii_lowercase().contains("<script"),
            "{doc_type}: no script"
        );
        assert!(a.decisions.iter().any(|d| d.key == "acceptance"));
        // Invalid revisions (wrong shape) are rejected.
        let e = render(&doc(*doc_type, json!({"unrelated": true}))).unwrap_err();
        assert_eq!(e.code, "LAWH.DOCUMENT.INVALID", "{doc_type}");
    }
    // Design carries the selection decision with the recommendation first.
    let design = render(&doc(
        DocumentTypeKey::Design,
        valid_example(DocumentTypeKey::Design),
    ))
    .unwrap();
    let sel = design
        .decisions
        .iter()
        .find(|d| d.key == "design-selection")
        .unwrap();
    assert_eq!(sel.options[0].id, "a1");
}

#[test]
fn escaping_redaction_and_secret_rejection() {
    let mut body = valid_example(DocumentTypeKey::Prose);
    body["body"] = json!(format!(
        "<script>alert(1)</script> see {}alice/notes.md",
        concat!("/Us", "ers/")
    ));
    let r = render(&doc(DocumentTypeKey::Prose, body)).unwrap();
    assert!(r.html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(!r.html.contains(concat!("/Us", "ers/")));
    assert!(r.html.contains("~/notes.md"));
    let mut leak = valid_example(DocumentTypeKey::Prose);
    leak["body"] = json!(synthetic_secret());
    let e = render(&doc(DocumentTypeKey::Prose, leak)).unwrap_err();
    assert_eq!(
        (e.kind, e.code),
        (ErrorKind::Unprocessable, "LAWH.CONTENT.SECRET_DETECTED")
    );
}

#[derive(Default)]
struct Recorder(Mutex<Vec<GateResume>>);

impl GateResumer for Recorder {
    fn resume(&self, r: &GateResume) -> Result<Value, String> {
        self.0.lock().unwrap().push(r.clone());
        Ok(json!({"resumed": true, "commandId": r.command_id()}))
    }
}

fn publish_design(h: &H, ws: &str, revision: i64) -> Value {
    let mut d = doc(
        DocumentTypeKey::Design,
        valid_example(DocumentTypeKey::Design),
    );
    d.revision = revision;
    d.digest = format!("sha256:{}", "d".repeat(63) + &revision.to_string());
    h.call(
        "alice",
        "lawh.publish_document",
        json!({"workspace": ws, "page": "design", "document": d}),
    )
}

fn bind(h: &H, ws: &str) -> Result<Value, tamma_lawh::LawhError> {
    h.lawh.call("lawh.gate_bind", "alice", json!({
        "workspace": ws, "page": "design", "decision_key": "acceptance", "workflow_id": "wf-1", "workflow_generation": 1,
        "bookmark_id": "bm-1", "task_id": "task-1", "task_revision": 0,
        "response_map": {"accept": "accept", "request_revision": "request_revision", "reject": "reject"},
    }))
}

fn acceptance(h: &H, ws: &str) -> Value {
    let ds = h.call(
        "alice",
        "lawh.decisions",
        json!({"workspace": ws, "page": "design"}),
    );
    ds["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["key"] == "acceptance")
        .unwrap()
        .clone()
}

#[test]
fn gate_resume_once_across_restart_and_replay() {
    let mut h = H::new();
    let ws = h.personal("alice");
    // Arbitrary HTML cannot bind a workflow gate.
    h.publish(
        "alice",
        &ws,
        "default",
        "design",
        &page("fake", &[]),
        json!([decision(
            "acceptance",
            "Accept?",
            &["accept", "request_revision", "reject"]
        )]),
    );
    assert_eq!(
        bind(&h, &ws).unwrap_err().code,
        "LAWH.GATE.UNTYPED_PUBLICATION"
    );
    let pubd = publish_design(&h, &ws, 1);
    assert!(pubd["sections"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["id"] == "design-alternatives"));
    let read = h.call(
        "alice",
        "lawh.read",
        json!({"workspace": ws, "page": "design"}),
    );
    assert_eq!(read["source"]["documentType"], "design");
    let b = bind(&h, &ws).unwrap();
    assert_eq!(b["state"], "waiting");
    // Partial maps are refused.
    let e = h.err("alice", "lawh.gate_bind", json!({"workspace": ws, "page": "design", "decision_key": "acceptance", "workflow_id": "wf-2", "workflow_generation": 1, "bookmark_id": "bm-2", "task_id": "t", "task_revision": 0, "response_map": {"accept": "accept"}}));
    assert_eq!(e.kind, ErrorKind::Invalid);
    let d = acceptance(&h, &ws);
    // Crash after settle, before resume.
    h.faults.arm("gate.before_resume", 1);
    h.call("alice", "lawh.decision_answer", json!({"workspace": ws, "decision_id": d["decisionId"], "revision": d["revision"], "option_id": "accept", "expected_seq": 0}));
    let rec = Recorder::default();
    assert!(h.lawh.drain_gates(&rec).is_err());
    assert!(rec.0.lock().unwrap().is_empty());
    h.restart();
    assert_eq!(h.lawh.recover().unwrap()["pendingGates"], 1);
    assert_eq!(h.lawh.drain_gates(&rec).unwrap(), 1);
    assert_eq!(h.lawh.drain_gates(&rec).unwrap(), 0);
    h.restart();
    assert_eq!(h.lawh.drain_gates(&rec).unwrap(), 0);
    let calls = rec.0.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].response, "accept");
    assert_eq!(calls[0].receipt["deciders"][0]["accountId"], "alice");
    let gates = h.call("alice", "lawh.gates", json!({"workspace": ws}));
    assert_eq!(gates["gates"][0]["state"], "consumed");
    assert_eq!(
        h.event_types()
            .iter()
            .filter(|t| *t == "READING_ROOM.GATE.RESUMED")
            .count(),
        1
    );
    // Another workspace sees no gates.
    assert!(h.call("carol", "lawh.gates", json!({}))["gates"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn republish_after_vote_supersedes_and_stale_resumes_are_rejected() {
    let h = H::new();
    let ws = h.personal("alice");
    publish_design(&h, &ws, 1);
    bind(&h, &ws).unwrap();
    // Republishing a new document revision (different wording) supersedes the binding.
    let mut d2 = doc(
        DocumentTypeKey::Design,
        valid_example(DocumentTypeKey::Design),
    );
    d2.revision = 2;
    d2.digest = "sha256:other".into();
    h.call(
        "alice",
        "lawh.publish_document",
        json!({"workspace": ws, "page": "design", "document": d2}),
    );
    let d = acceptance(&h, &ws);
    assert_eq!(d["revision"], 2);
    h.call("alice", "lawh.decision_answer", json!({"workspace": ws, "decision_id": d["decisionId"], "revision": 2, "option_id": "accept", "expected_seq": 0}));
    let rec = Recorder::default();
    assert_eq!(h.lawh.drain_gates(&rec).unwrap(), 0);
    assert_eq!(
        h.call("alice", "lawh.gates", json!({"workspace": ws}))["gates"][0]["state"],
        "superseded"
    );
    // Settled-then-republished (same wording, new digest) is rejected at drain time.
    publish_design(&h, &ws, 3);
    bind(&h, &ws).unwrap();
    let d = acceptance(&h, &ws);
    h.call("alice", "lawh.decision_answer", json!({"workspace": ws, "decision_id": d["decisionId"], "revision": d["revision"], "option_id": "request_revision", "expected_seq": d["answerSeq"]}));
    publish_design(&h, &ws, 4);
    assert_eq!(h.lawh.drain_gates(&rec).unwrap(), 0);
    assert!(rec.0.lock().unwrap().is_empty());
}

#[test]
fn renderer_rejects_unknown_templates_and_nonobject_bodies() {
    let mut document = doc(DocumentTypeKey::Design, json!(null));
    assert_eq!(render(&document).unwrap_err().code, "LAWH.DOCUMENT.INVALID");
    document.document_type = "no-such-type".into();
    assert_eq!(
        render(&document).unwrap_err().code,
        "LAWH.DOCUMENT.TYPE_UNKNOWN"
    );
}

#[test]
fn missing_item_identifiers_receive_stable_numbered_anchors() {
    let mut body = valid_example(DocumentTypeKey::Design);
    body["alternatives"][0]
        .as_object_mut()
        .unwrap()
        .remove("id");
    let rendered = render(&doc(DocumentTypeKey::Design, body)).unwrap();
    assert!(rendered.html.contains("id=\"design-alternatives-1\""));
}
