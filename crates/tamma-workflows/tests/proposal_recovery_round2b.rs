//! A saved proposal may be opened, approved, or corrected after restart.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use rusqlite::{params, Connection};
use serde_json::{json, Value};

#[test]
fn a_saved_proposal_with_invalid_lint_releases_its_claim_and_preserves_the_newer_proposal() {
    let h = common::Harness::new();
    let wf = h.open();
    wf.set_kicker(std::sync::Arc::new(|_| {}));
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let args = json!({"definition_id":"adl.triage","project_id":"shop","test_command":null,"lint_command":null,
        "input":{"original_request":"Triage the invoice issue","test_command":["cargo","test"],"lint_command":"cargo clippy"},
        "wait":false,"command_id":"start-original"});
    let key = json!({"project_id":"shop","proposal_id":"invoice"});
    let insert = |id: &str, body: &Value| {
        db.execute("INSERT INTO orc_messages(message_id,channel,direction,project_id,kind,body,state,created_at)
            VALUES(?1,'chat','outbound','shop','start.proposal',?2,'recorded','yesterday')",params![id,body.to_string()]).unwrap()
    };
    insert("invoice", &args);
    let read = wf.orc_start_proposal(key.clone()).unwrap();
    assert_eq!(read["lint_command"], "cargo clippy");
    assert_eq!(read["test_command"], json!(["cargo", "test"]));
    for newer in [false, true] {
        if newer {
            insert(
                "replacement",
                &json!({"definition_id":"adl.triage","command_id":"start-replacement"}),
            );
        }
        let error = wf
            .orc_approve_start(key.clone(), "local:billing")
            .unwrap_err();
        assert_eq!(error.message, "Lint command must be a list of arguments.");
        let restored = h.open();
        let saved = restored.orc_start_proposal(key.clone()).unwrap();
        assert_eq!(
            saved["state"],
            if newer { "superseded" } else { "recorded" }
        );
        assert_eq!(
            restored.workflow_list(json!({})).unwrap()["workflows"],
            json!([])
        );
    }
    let next = wf
        .orc_start_proposal(json!({"project_id":"shop","proposal_id":"replacement"}))
        .unwrap();
    assert_eq!(next["state"], "recorded");
    assert!(h.events_of("ORC.TOOL.COMPLETED").is_empty());
}

#[test]
fn the_start_card_and_approval_both_require_the_proposal_and_its_project() {
    let h = common::Harness::new();
    let wf = h.open();
    for (key, reason) in [
        (json!({"project_id":"shop"}), "Missing proposal"),
        (json!({"proposal_id":"invoice"}), "Missing project"),
    ] {
        let errs = [
            wf.orc_start_proposal(key.clone()).unwrap_err(),
            wf.orc_approve_start(key, "local:billing").unwrap_err(),
        ];
        for err in errs {
            assert_eq!(err.message, reason);
            assert_eq!(err.code, tamma_core::ErrorCode::InvalidParams);
        }
    }
    assert!(wf.workflow_list(json!({})).unwrap()["workflows"]
        .as_array()
        .unwrap()
        .is_empty());
}
