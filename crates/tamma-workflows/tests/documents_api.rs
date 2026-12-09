//! D4-1 service surface: register / validate / get / list / lineage, persisted across restarts.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::Harness;
use serde_json::json;
use tamma_workflows::documents::examples::{invalid_example, valid_example};
use tamma_workflows::documents::DocumentTypeKey;

#[test]
fn every_type_registers_validates_and_survives_restart() {
    let h = Harness::new();
    let mut ids = Vec::new();
    {
        let wf = h.open();
        for key in DocumentTypeKey::ALL {
            let r = wf
                .document_register(json!({"document_type": key.wire(), "body": valid_example(*key), "issue_id": "ISSUE-1", "command_id": format!("reg-{}", key.wire())}))
                .unwrap();
            assert_eq!(r["document"]["state"], "validated", "{key}");
            ids.push(
                r["document"]["envelope"]["documentId"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            );
            // Retried register replays the receipt (no second revision).
            let again = wf
                .document_register(json!({"document_type": key.wire(), "body": valid_example(*key), "issue_id": "ISSUE-1", "command_id": format!("reg-{}", key.wire())}))
                .unwrap();
            assert_eq!(
                again["document"]["envelope"]["documentId"],
                r["document"]["envelope"]["documentId"]
            );
            let (bad, code) = invalid_example(*key);
            let err = wf
                .document_register(json!({"document_type": key.wire(), "body": bad}))
                .unwrap_err();
            let violations = err.data.as_ref().unwrap()["violations"]
                .as_array()
                .unwrap()
                .clone();
            assert!(
                violations.iter().any(|v| v["code"] == code),
                "{key}: {violations:?}"
            );
            let report = wf
                .document_validate(
                    json!({"document_type": key.wire(), "body": invalid_example(*key).0}),
                )
                .unwrap();
            assert_eq!(report["ok"], false);
        }
        let unknown = wf
            .document_validate(json!({"document_type": "memo", "body": {}}))
            .unwrap_err();
        assert_eq!(unknown.stable_code(), Some("DOCUMENT.TYPE.UNKNOWN"));
    }
    // Restart: everything is still there, in order, with lineage.
    let wf = h.open();
    let list = wf
        .document_list(json!({"issue_id": "ISSUE-1", "limit": 100}))
        .unwrap();
    assert_eq!(
        list["documents"].as_array().unwrap().len(),
        tamma_workflows::documents::DOCUMENT_TYPE_COUNT
    );
    let plan = ids[DocumentTypeKey::ALL
        .iter()
        .position(|k| *k == DocumentTypeKey::Plan)
        .unwrap()]
    .clone();
    let rev = wf
        .document_register(json!({"document_type": "plan", "body": valid_example(DocumentTypeKey::Plan), "supersedes_document_id": plan}))
        .unwrap();
    assert_eq!(rev["document"]["envelope"]["revision"], 2);
    assert_eq!(
        rev["document"]["issue_id"], "ISSUE-1",
        "a revision keeps its issue anchor"
    );
    let lineage = wf.document_lineage(json!({"document_id": plan})).unwrap();
    assert_eq!(lineage["revisions"].as_array().unwrap().len(), 2);
    let by_issue = wf.document_lineage(json!({"issue_id": "ISSUE-1"})).unwrap();
    assert!(by_issue.to_string().contains(&plan));
    let got = wf.document_get(json!({"document_id": ids[0]})).unwrap();
    assert_eq!(got["envelope"]["documentId"], ids[0].as_str());
    let missing = wf.document_get(json!({"document_id": "nope"})).unwrap_err();
    assert_eq!(missing.code, tamma_core::ErrorCode::NotFound);
}

/// A test spec over the prompt bound is refused when it is registered, saying what is too big.
#[test]
fn an_oversized_test_spec_is_refused_at_registration() {
    let h = Harness::new();
    let wf = h.open();
    let cases: Vec<_> = (1..=60)
        .map(|n| json!({"id": format!("TC-{n}"), "taskId": "T1", "behavior": "b".repeat(2000), "expected": "Passes."}))
        .collect();
    let body = json!({"cases": cases});
    assert!(body.to_string().len() > tamma_workflows::documents::MAX_PROMPT_DOCUMENT_BYTES);
    let err = wf
        .document_register(json!({"document_type": "test-spec", "body": body}))
        .unwrap_err();
    let data = err.to_string() + &format!("{:?}", err);
    assert!(data.contains("TEST_SPEC.TOO_LARGE"), "{data}");
    assert!(
        data.contains("test spec") && data.contains("at most 48 KiB"),
        "{data}"
    );
}

fn oversized_plan() -> serde_json::Value {
    let tasks: Vec<_> = (1..=30)
        .map(|n| {
            json!({"id": format!("T{n}"), "title": format!("Step {n}"), "files": ["src/a.rs"],
                        "testIntent": "t".repeat(2000), "dependsOn": []})
        })
        .collect();
    let body = json!({"summary": "Too long.", "tasks": tasks});
    assert!(body.to_string().len() > tamma_workflows::documents::MAX_PROMPT_DOCUMENT_BYTES);
    body
}

fn too_large(report: &serde_json::Value) -> bool {
    report["ok"] == false
        && report["violations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["code"] == "PLAN.TOO_LARGE")
}

/// An imported contract envelope is held to the same bound, and is never stored.
#[test]
fn an_oversized_plan_envelope_is_refused_at_registration() {
    // A valid envelope minted by one store, its body grown past the bound and re-digested.
    let small = Harness::new().open().document_register(json!({
        "document_type": "plan", "body": valid_example(DocumentTypeKey::Plan), "issue_id": "ISSUE-1"
    }))
    .unwrap();
    let mut envelope = small["document"]["envelope"].clone();
    envelope["body"] = oversized_plan();
    envelope["contentDigest"] = json!(tamma_workflows::canonical::content_digest(
        &envelope["body"]
    ));
    let h = Harness::new();
    let wf = h.open();
    let report = wf.document_validate(json!({"envelope": envelope})).unwrap();
    assert!(too_large(&report), "{report}");
    let err = wf
        .document_register(json!({"envelope": envelope}))
        .unwrap_err();
    assert!(format!("{err:?}").contains("PLAN.TOO_LARGE"), "{err:?}");
    assert!(wf
        .document_get(json!({"document_id": envelope["documentId"]}))
        .is_err());
}

/// `document.validate` says what `document.register` would: an oversized plan is not ok.
#[test]
fn validate_and_register_agree_on_an_oversized_plan() {
    let h = Harness::new();
    let wf = h.open();
    let request = json!({"document_type": "plan", "body": oversized_plan()});
    let report = wf.document_validate(request.clone()).unwrap();
    assert!(too_large(&report), "{report}");
    assert!(wf.document_register(request).is_err());
}

/// The bound is in bytes: a test spec of multibyte text under the bound in characters but over
/// it in bytes is refused.
#[test]
fn the_bound_counts_bytes_not_characters() {
    let h = Harness::new();
    let wf = h.open();
    let cases: Vec<_> = (1..=30)
        .map(|n| json!({"id": format!("TC-{n}"), "taskId": "T1", "behavior": "é".repeat(1000), "expected": "Passes."}))
        .collect();
    let body = json!({"cases": cases});
    let text = body.to_string();
    let max = tamma_workflows::documents::MAX_PROMPT_DOCUMENT_BYTES;
    assert!(
        text.chars().count() <= max && text.len() > max,
        "{} chars, {} bytes",
        text.chars().count(),
        text.len()
    );
    let err = wf
        .document_register(json!({"document_type": "test-spec", "body": body}))
        .unwrap_err();
    assert!(
        format!("{err:?}").contains("TEST_SPEC.TOO_LARGE"),
        "{err:?}"
    );
}
