//! #216: a caller without Tamma Desktop's session (the benchmark kit) may answer only the task
//! kinds in `ANSWERABLE_WITHOUT_DESKTOP`. The kind is read inside the answer's own transaction,
//! so no card can turn into something else between a check and the answer: there is no
//! earlier check to race.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::Harness;
use serde_json::{json, Value};
use tamma_workflows::tasks::ANSWERABLE_WITHOUT_DESKTOP;

const PRINCIPAL: &str = "local-uid:501";

fn pending(wf: &tamma_workflows::Workflows) -> Vec<Value> {
    wf.task_inbox(json!({"state": "pending"})).unwrap()["tasks"]
        .as_array()
        .unwrap()
        .clone()
}

fn answer(task: &Value, command_id: &str) -> Value {
    json!({
        "task_id": task["task_id"],
        "expected_revision": task["revision"],
        "command_id": command_id,
        "response": "accept",
    })
}

#[test]
fn only_allowlisted_kinds_are_answered_without_desktop() {
    for kind in ["governance_change", "peer_message"] {
        assert!(!ANSWERABLE_WITHOUT_DESKTOP.contains(&kind), "{kind}");
    }

    let h = Harness::new();
    let wf = h.open();
    let before = wf.governance_dial_get().unwrap()["value"].clone();
    wf.governance_dial_request(
        json!({"value": 100, "surface": "cli", "command_id": "req-1"}),
        PRINCIPAL,
        false,
    )
    .unwrap();
    let card = pending(&wf)
        .into_iter()
        .find(|t| t["kind"] == "governance_change")
        .expect("the request opens a card");

    // The same local principal, without Desktop's session: refused inside the transaction,
    // and nothing changes.
    let e = wf
        .task_respond_from(answer(&card, "kit-1"), PRINCIPAL, false)
        .unwrap_err();
    assert_eq!(e.stable_code(), Some("GOVERNANCE.USER_SESSION_REQUIRED"));
    assert_eq!(wf.governance_dial_get().unwrap()["value"], before);
    assert!(pending(&wf).iter().any(|t| t["task_id"] == card["task_id"]));

    // A kind added later (unknown to the allowlist) fails closed too.
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute(
        "UPDATE tasks SET kind = 'some_future_kind' WHERE task_id = ?1",
        [card["task_id"].as_str().unwrap()],
    )
    .unwrap();
    drop(db);
    let e = wf
        .task_respond_from(answer(&card, "kit-2"), PRINCIPAL, false)
        .unwrap_err();
    assert_eq!(e.stable_code(), Some("GOVERNANCE.USER_SESSION_REQUIRED"));

    // A task that does not exist is simply not found: nothing to race.
    let missing = json!({"task_id": "task-missing", "revision": 1});
    let e = wf
        .task_respond_from(answer(&missing, "kit-3"), PRINCIPAL, false)
        .unwrap_err();
    assert_eq!(e.code, tamma_core::ErrorCode::NotFound);
}

#[test]
fn desktop_still_answers_an_automation_level_request() {
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_request(
        json!({"value": 100, "surface": "cli", "command_id": "req-2"}),
        PRINCIPAL,
        true,
    )
    .unwrap();
    let card = pending(&wf)
        .into_iter()
        .find(|t| t["kind"] == "governance_change")
        .unwrap();
    wf.task_respond_from(answer(&card, "desktop-1"), PRINCIPAL, true)
        .unwrap();
    assert_eq!(wf.governance_dial_get().unwrap()["value"], 100);
}
