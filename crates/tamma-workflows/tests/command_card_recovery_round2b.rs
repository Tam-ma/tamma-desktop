//! A saved project command card can be answered after the host restores its backing store.
#![allow(clippy::unwrap_used)]
mod common;

use rusqlite::{params, Connection};
use serde_json::json;
use std::sync::{Arc, Mutex};
use tamma_workflows::test_command::{card_owner, TestCommandState};

#[test]
fn a_command_answer_remains_pending_until_its_folder_and_store_are_available() {
    let h = common::Harness::new();
    let wf = h.open_without_confirmed_test_commands();
    let TestCommandState::Asked {
        task_id,
        bookmark_id,
    } = wf.test_command_stage("shop", &h.base).unwrap()
    else {
        panic!("missing command should open a project card");
    };
    let inbox = || {
        wf.task_inbox(json!({"workflow_id":card_owner("shop")}))
            .unwrap()["tasks"][0]
            .clone()
    };
    let pending = inbox();
    let answer = json!({"task_id":task_id,"expected_revision":pending["revision"],"command_id":"cmd-check","response":"accept","feedback":"cargo test"});
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let saved: String = db
        .query_row(
            "SELECT request FROM bookmarks WHERE bookmark_id=?1",
            [&bookmark_id],
            |r| r.get(0),
        )
        .unwrap();
    db.execute(
        "UPDATE bookmarks SET request=json_remove(request,'$.repo_path') WHERE bookmark_id=?1",
        [&bookmark_id],
    )
    .unwrap();
    for missing in [
        "test command card has no folder",
        "no test command store is installed",
    ] {
        let err = wf
            .task_respond_from(answer.clone(), "local-uid:501", true)
            .unwrap_err();
        assert_eq!(err.message, missing);
        assert_eq!(inbox(), pending);
        db.execute(
            "UPDATE bookmarks SET request=?2 WHERE bookmark_id=?1",
            params![bookmark_id, saved],
        )
        .unwrap();
    }
    let stored = Arc::new(Mutex::new(Vec::new()));
    let sink = stored.clone();
    wf.set_test_command_store(Arc::new(move |path, argv| {
        sink.lock()
            .unwrap()
            .push((path.to_owned(), argv.unwrap().to_vec()));
        Ok(())
    }));
    let response = wf.task_respond_from(answer, "local-uid:501", true).unwrap();
    assert_eq!(response["task"]["state"], "resolved");
    assert_eq!(response["test_command"]["project_id"], "shop");
    assert_eq!(
        *stored.lock().unwrap(),
        vec![(h.base.clone(), vec!["cargo".to_owned(), "test".to_owned()])]
    );
}

#[test]
fn invalid_saved_governance_requests_leave_the_card_and_policy_intact() {
    let h = common::Harness::new();
    let wf = h.open();
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let policy = wf.governance_dial_get().unwrap();
    let valid = json!({"value":70,"document_type":"plan"});
    let pending = wf
        .governance_dial_request(valid.clone(), "cli", true)
        .unwrap();
    let task = pending["task_id"].as_str().unwrap();
    let answer = json!({"task_id":task,"expected_revision":pending["revision"],"response":"accept","command_id":"confirm-change"});
    for (request, message) in [
        (
            json!({"value":"changed-format"}),
            "malformed governance_change subject:",
        ),
        (json!({"value":777}), "dial 777 is outside"),
        (
            json!({"value":60,"document_type":"deleted-type"}),
            "unknown document_type",
        ),
    ] {
        db.execute(
            "UPDATE tasks SET subject=json_set(subject,'$.requested',json(?2)) WHERE task_id=?1",
            params![task, request.to_string()],
        )
        .unwrap();
        let err = wf
            .task_respond(answer.clone(), "local-uid:501")
            .unwrap_err();
        assert!(err.message.starts_with(message), "{err:?}");
        let saved = h.open().task_inbox(json!({"state":"pending"})).unwrap();
        assert!(saved["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["task_id"] == task && r["revision"] == pending["revision"]));
        assert_eq!(wf.governance_dial_get().unwrap(), policy);
    }
    let invalid_preview = wf
        .governance_policy_check(json!({"action_key":"platform-task:workflow.control","dial":777}))
        .unwrap_err();
    assert!(invalid_preview.message.starts_with("dial 777 is outside"));
    db.execute(
        "UPDATE tasks SET subject=json_set(subject,'$.requested',json(?2)) WHERE task_id=?1",
        params![task, valid.to_string()],
    )
    .unwrap();
    let accepted = wf.task_respond(answer, "local-uid:501").unwrap();
    assert_eq!(accepted["task"]["state"], "resolved");
    assert_ne!(wf.governance_dial_get().unwrap(), policy);
}

#[test]
fn status_lists_both_a_run_decision_and_its_project_card_exactly_once() {
    let h = common::Harness::new();
    let wf = h.open_without_confirmed_test_commands();
    wf.governance_dial_set(json!({"value":0}), "local:test")
        .unwrap();
    let start=wf.workflow_start(json!({"definition_id":"adl.plan","project_id":"shop","brief":"Plan an invoice export."}),"local:test").unwrap();
    let id = start["workflow_id"].as_str().unwrap();
    let pending = common::status(&wf, id)["pending_tasks"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(pending.len(), 1);
    let TestCommandState::Asked { task_id, .. } = wf.test_command_stage("shop", &h.base).unwrap()
    else {
        panic!("expected a new project card")
    };
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    for (wait, expected) in [
        (task_id.as_str(), json!([pending[0], task_id])),
        (pending[0].as_str().unwrap(), json!([pending[0]])),
    ] {
        db.execute("UPDATE workflows SET outputs=json_set(outputs,'$.test_command_wait',?2) WHERE workflow_id=?1",params![id,wait]).unwrap();
        assert_eq!(common::status(&h.open(), id)["pending_tasks"], expected);
    }
}
