//! #1312: package installs (`deps_install`) and changed commands (`not_done` with
//! `needs_confirmation`) are approved in Tamma Desktop on the computer, never from a paired
//! phone (`device:`). From a phone, decline (`reject`), stop (`reject` on `not_done`), and
//! ask for a change (`request_revision`) stay available.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::Harness;
use serde_json::{json, Value};

const COMPUTER: &str = "local-uid:501";
const PHONE: &str = "device:phone-1";

fn seed_deps_card(db_path: &std::path::Path, suffix: &str) -> (String, String) {
    let wf_id = format!("wf-deps-{suffix}");
    let bm_id = format!("bm-deps-{suffix}");
    let task_id = format!("task-deps-{suffix}");
    let db = rusqlite::Connection::open(db_path).unwrap();
    db.execute(
        "INSERT INTO workflows (workflow_id, definition_id, definition_version, issue_id,
            project_id, correlation_id, status, stage_index, generation, dry_run, params,
            graph, accepted, outputs, created_at, updated_at)
         VALUES (?1, 'coding', 1, 'iss-1', 'proj-1', ?1, 'waiting', 0, 1, 0, '{}',
            '[]', '[]', '{}', '2026-12-26T00:00:00Z', '2026-12-26T00:00:00Z')",
        [&wf_id],
    )
    .unwrap();
    let req = json!({
        "kind": "deps_install",
        "ecosystem": "npm",
        "action_id": "deps.install.scripts",
        "action_level": 85,
        "plan_digest": format!("sha256:plan-{suffix}"),
        "script_packages": 2,
        "project_config_escalation": false,
    });
    db.execute(
        "INSERT INTO bookmarks (bookmark_id, workflow_id, generation, gate, subject_id,
            subject_revision, attempt, request, response_schema, opened_at)
         VALUES (?1, ?2, 1, 'deps_install', 'wt-1', 'rev-1', 1, ?3, 'deps-install/v2',
            '2026-12-26T00:00:00Z')",
        rusqlite::params![bm_id, wf_id, req.to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO tasks (task_id, bookmark_id, kind, workflow_id, issue_id, project_id,
            title, summary, subject, action_key, reason, severity, revision, state,
            created_at, updated_at)
         VALUES (?1, ?2, 'action', ?3, 'iss-1', 'proj-1',
            'Install dependencies with build scripts',
            'This worktree needs a fresh npm dependency install.',
            ?4, 'deps.install.scripts', '2 package(s) run install scripts.',
            'always_escalate', 1, 'pending',
            '2026-12-26T00:00:00Z', '2026-12-26T00:00:00Z')",
        rusqlite::params![task_id, bm_id, wf_id, req.to_string()],
    )
    .unwrap();
    (wf_id, task_id)
}

fn seed_changed_command_card(db_path: &std::path::Path, suffix: &str) -> (String, String) {
    let wf_id = format!("wf-cmd-{suffix}");
    let bm_id = format!("bm-cmd-{suffix}");
    let task_id = format!("task-cmd-{suffix}");
    let db = rusqlite::Connection::open(db_path).unwrap();
    db.execute(
        "INSERT INTO workflows (workflow_id, definition_id, definition_version, issue_id,
            project_id, correlation_id, status, stage_index, generation, dry_run, params,
            graph, accepted, outputs, created_at, updated_at)
         VALUES (?1, 'coding', 1, 'iss-2', 'proj-1', ?1, 'escalated', 0, 1, 0, '{}',
            '[]', '[]', '{}', '2026-12-26T00:00:00Z', '2026-12-26T00:00:00Z')",
        [&wf_id],
    )
    .unwrap();
    let req = json!({
        "kind": "not_done",
        "revision": "rev-cmd-1",
        "failed_checks": ["run_commands"],
        "needs_confirmation": ["sha256:changed-cmd-1"],
    });
    let subject = json!({
        "kind": "not_done",
        "failed_checks": ["run_commands"],
        "needs_confirmation": true,
    });
    db.execute(
        "INSERT INTO bookmarks (bookmark_id, workflow_id, generation, gate, subject_id,
            subject_revision, attempt, request, response_schema, opened_at)
         VALUES (?1, ?2, 1, 'user_escalation', 'not_done', 'rev-cmd-1', 1, ?3, 'done-gate/v1',
            '2026-12-26T00:00:00Z')",
        rusqlite::params![bm_id, wf_id, req.to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO tasks (task_id, bookmark_id, kind, workflow_id, issue_id, project_id,
            title, summary, subject, action_key, reason, severity, revision, state,
            created_at, updated_at)
         VALUES (?1, ?2, 'escalation', ?3, 'iss-2', 'proj-1',
            'Confirm changed project command',
            'A project check command changed since it was confirmed.',
            ?4, 'platform-task:workflow.control', 'Changed command needs confirmation.',
            'always_escalate', 1, 'pending',
            '2026-12-26T00:00:00Z', '2026-12-26T00:00:00Z')",
        rusqlite::params![task_id, bm_id, wf_id, subject.to_string()],
    )
    .unwrap();
    (wf_id, task_id)
}

fn respond_payload(
    task_id: &str,
    response: &str,
    command_id: &str,
    feedback: Option<&str>,
) -> Value {
    let mut v = json!({
        "task_id": task_id,
        "expected_revision": 1,
        "command_id": command_id,
        "response": response,
    });
    if let Some(fb) = feedback {
        v["feedback"] = json!(fb);
    }
    v
}

#[test]
fn package_install_approvals_require_computer_while_phone_can_decline_or_ask_for_change() {
    let h = Harness::new();
    let wf = h.open();
    let db_path = h.config().dir.join("workflows.sqlite");

    // 1. Phone approve is refused with a plain computer-only message, and the card stays pending.
    let (_wf1, t1) = seed_deps_card(&db_path, "phone-approve");
    let err = wf
        .task_respond(respond_payload(&t1, "accept", "cmd-deps-1", None), PHONE)
        .unwrap_err();
    assert_eq!(err.stable_code(), Some("APPROVAL.COMPUTER_ONLY"));
    assert!(
        err.message.to_lowercase().contains("computer"),
        "expected computer-only guidance, got: {}",
        err.message
    );
    let pending: Vec<Value> = wf.task_inbox(json!({"state": "pending"})).unwrap()["tasks"]
        .as_array()
        .unwrap()
        .clone();
    assert!(pending.iter().any(|t| t["task_id"] == t1));

    // 2. Phone decline works on the same pending card.
    let res = wf
        .task_respond(respond_payload(&t1, "reject", "cmd-deps-2", None), PHONE)
        .unwrap();
    assert_eq!(res["task"]["state"], "resolved");
    assert_eq!(res["task"]["resolved_by"], PHONE);

    // 3. Phone "ask for a change" (`request_revision`) works.
    let (_wf2, t2) = seed_deps_card(&db_path, "phone-revise");
    let res = wf
        .task_respond(
            respond_payload(
                &t2,
                "request_revision",
                "cmd-deps-3",
                Some("Avoid adding a new build-script dependency"),
            ),
            PHONE,
        )
        .unwrap();
    assert_eq!(res["task"]["state"], "resolved");
    assert_eq!(res["task"]["resolved_by"], PHONE);

    // 4. Computer approve works.
    let (_wf3, t3) = seed_deps_card(&db_path, "computer-approve");
    let res = wf
        .task_respond(respond_payload(&t3, "accept", "cmd-deps-4", None), COMPUTER)
        .unwrap();
    assert_eq!(res["task"]["state"], "resolved");
    assert_eq!(res["task"]["resolved_by"], COMPUTER);
}

#[test]
fn changed_command_approvals_require_computer_while_phone_can_stop_or_ask_for_change() {
    let h = Harness::new();
    let wf = h.open();
    let db_path = h.config().dir.join("workflows.sqlite");

    // 1. Phone approve is refused with a plain computer-only message, and the card stays pending.
    let (_wf1, t1) = seed_changed_command_card(&db_path, "phone-approve");
    let err = wf
        .task_respond(respond_payload(&t1, "accept", "cmd-chg-1", None), PHONE)
        .unwrap_err();
    assert_eq!(err.stable_code(), Some("APPROVAL.COMPUTER_ONLY"));
    assert!(
        err.message.to_lowercase().contains("computer"),
        "expected computer-only guidance, got: {}",
        err.message
    );
    let pending: Vec<Value> = wf.task_inbox(json!({"state": "pending"})).unwrap()["tasks"]
        .as_array()
        .unwrap()
        .clone();
    assert!(pending.iter().any(|t| t["task_id"] == t1));

    // 2. Phone stop run (`reject`) works on the same card.
    let res = wf
        .task_respond(respond_payload(&t1, "reject", "cmd-chg-2", None), PHONE)
        .unwrap();
    assert_eq!(res["task"]["state"], "resolved");
    assert_eq!(res["task"]["resolved_by"], PHONE);

    // 3. Phone "ask for a change" (`request_revision`) works, and never confirms the changed
    // command even if the feedback text contains the word "confirm".
    let (_wf2, t2) = seed_changed_command_card(&db_path, "phone-revise");
    let res = wf
        .task_respond(
            respond_payload(
                &t2,
                "request_revision",
                "cmd-chg-3",
                Some("Revert the test script change; I confirm"),
            ),
            PHONE,
        )
        .unwrap();
    assert_eq!(res["task"]["state"], "resolved");
    assert_eq!(res["task"]["resolved_by"], PHONE);
    let db = rusqlite::Connection::open(&db_path).unwrap();
    let raw_resp: String = db
        .query_row(
            "SELECT response FROM tasks WHERE task_id = ?1",
            [&t2],
            |r| r.get(0),
        )
        .unwrap();
    let resp_json: Value = serde_json::from_str(&raw_resp).unwrap();
    assert_ne!(resp_json["confirm_commands"], json!(true));

    // 4. Computer approve works and records `confirm_commands: true`.
    let (_wf3, t3) = seed_changed_command_card(&db_path, "computer-approve");
    let res = wf
        .task_respond(respond_payload(&t3, "accept", "cmd-chg-4", None), COMPUTER)
        .unwrap();
    assert_eq!(res["task"]["state"], "resolved");
    assert_eq!(res["task"]["resolved_by"], COMPUTER);
    let raw_resp: String = db
        .query_row(
            "SELECT response FROM tasks WHERE task_id = ?1",
            [&t3],
            |r| r.get(0),
        )
        .unwrap();
    let resp_json: Value = serde_json::from_str(&raw_resp).unwrap();
    assert_eq!(resp_json["confirm_commands"], json!(true));
}
