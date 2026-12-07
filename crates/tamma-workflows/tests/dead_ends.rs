//! Regression tests for workflow dead ends:
//! - Claim 1: `task.respond` with `wait: false` kicks the workflow out of `waiting`.
//! - Claim 2: `TaskResponse::Escalate` resolves the task as escalated, opens a
//!   "Needs you" decision card, moves the workflow to `escalated`, and resumes on answer.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::{Arc, Mutex};

use common::{git, pending_task, Harness};
use serde_json::{json, Value};
use tamma_workflows::ports::{EffectRequest, Forge, ImplementPhase, PortError};

#[test]
fn task_respond_with_wait_false_kicks_workflow_out_of_waiting() {
    let h = Harness::new();
    let wf = Arc::new(h.open());
    // Dial 40 < doc.accept.plan (45) so adl.plan pauses for human acceptance.
    wf.governance_dial_set(json!({"value": 40}), "local:test")
        .unwrap();

    let kicked: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let kicked_clone = kicked.clone();
    let wf_weak = Arc::downgrade(&wf);
    wf.set_kicker(Arc::new(move |id: String| {
        kicked_clone.lock().unwrap().push(id.clone());
        if let Some(wf) = wf_weak.upgrade() {
            let _ = wf.drive(&id);
        }
    }));

    let started = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "proj", "issue_id": "ISSUE-KICK"}),
            "local:test",
        )
        .unwrap();
    let wf_id = started["workflow_id"].as_str().unwrap().to_owned();
    assert_eq!(started["status"], "waiting");

    // Respond with wait: false — must kick the workflow instead of stranding it in `waiting`.
    let task = pending_task(&wf, &wf_id);
    let resp = wf
        .task_respond(
            json!({
                "task_id": task["task_id"],
                "expected_revision": task["revision"],
                "command_id": "accept-nonblocking-1",
                "response": "accept",
                "wait": false,
            }),
            "local:test",
        )
        .unwrap();
    assert_eq!(resp["resumed"], true);
    assert!(
        kicked.lock().unwrap().contains(&wf_id),
        "expected task.respond(wait=false) to kick workflow {wf_id}, but kicked={:?}",
        *kicked.lock().unwrap()
    );

    // After the background drive runs, the workflow must have moved past the first gate.
    let status = wf.workflow_status(json!({"workflow_id": wf_id})).unwrap();
    assert_ne!(
        status["open_bookmarks"],
        json!([task["bookmark_id"]]),
        "workflow remained stranded on the answered bookmark"
    );
}

#[test]
fn task_respond_escalate_resolves_opens_needs_you_card_and_resumes() {
    let h = Harness::new();
    let wf = h.open();
    // Dial 40 < doc.accept.plan (45) so adl.plan pauses for human acceptance.
    wf.governance_dial_set(json!({"value": 40}), "local:test")
        .unwrap();

    let started = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "proj", "issue_id": "ISSUE-ESC"}),
            "local:test",
        )
        .unwrap();
    let wf_id = started["workflow_id"].as_str().unwrap().to_owned();
    assert_eq!(started["status"], "waiting");

    let task = pending_task(&wf, &wf_id);
    let orig_task_id = task["task_id"].as_str().unwrap().to_owned();

    let esc = wf
        .task_respond(
            json!({
                "task_id": orig_task_id,
                "expected_revision": task["revision"],
                "command_id": "escalate-1",
                "response": "escalate",
                "reason": "Need owner sign-off",
            }),
            "local:escalator",
        )
        .unwrap();

    // 1. Original task is resolved as escalated (no silent pending).
    assert_eq!(esc["task"]["state"], "resolved");
    assert_eq!(esc["task"]["severity"], "escalated");

    // 2. Workflow moved to a clear "escalated" ("needs you") state.
    let wf_after_esc = wf.workflow_status(json!({"workflow_id": wf_id})).unwrap();
    assert_eq!(wf_after_esc["status"], "escalated");

    // 3. A new "Needs you" decision card was opened for the user and original card was locked.
    let esc_task = &esc["escalation_task"];
    assert!(
        esc_task.is_object(),
        "expected escalation_task in response: {esc}"
    );
    let esc_task_id = esc_task["task_id"].as_str().unwrap();
    assert_ne!(esc_task_id, orig_task_id);
    assert_eq!(esc_task["state"], "pending");

    let locked = h.events_of("LAWH.DECISION.LOCKED");
    assert!(
        locked
            .iter()
            .any(|e| e["decisionId"] == orig_task_id && e["optionId"] == "escalate"),
        "expected original decision card to lock as escalated: {locked:?}"
    );
    let published = h.events_of("LAWH.DECISION.PUBLISHED");
    assert!(
        published.iter().any(|e| e["decisionId"] == esc_task_id),
        "expected new Needs-you decision card to be published: {published:?}"
    );

    // 3b. Re-escalating an already-escalated task is rejected (no infinite escalation loop).
    let double_esc = wf.task_respond(
        json!({
            "task_id": esc_task_id,
            "expected_revision": esc_task["revision"],
            "command_id": "escalate-again-1",
            "response": "escalate",
        }),
        "local:test",
    );
    assert!(
        double_esc.is_err(),
        "re-escalating an escalated task must fail cleanly"
    );

    // 4. Answering the escalated decision card resumes and completes the workflow,
    // and records the final decider (not the escalator) as `accepted_by`.
    let resumed = wf
        .task_respond(
            json!({
                "task_id": esc_task_id,
                "expected_revision": esc_task["revision"],
                "command_id": "resolve-esc-1",
                "response": "accept",
            }),
            "local:owner",
        )
        .unwrap();
    assert_eq!(resumed["resumed"], true);
    common::assert_ended(&common::status(
        &wf,
        resumed["workflow"]["workflow_id"].as_str().unwrap(),
    ));

    let accepted = h.events_of("DOCUMENT.ACCEPT.RECORDED");
    assert!(
        accepted
            .iter()
            .any(|e| e["accepted_by"] == "local:owner"),
        "expected DOCUMENT.ACCEPT.RECORDED to attribute accepted_by to the final decider (local:owner), got: {accepted:?}"
    );
    assert!(
        !accepted
            .iter()
            .any(|e| e["accepted_by"] == "local:escalator"),
        "DOCUMENT.ACCEPT.RECORDED must not attribute accepted_by to the escalator: {accepted:?}"
    );
}

#[derive(Debug)]
struct ConnectorShapedPrForge {
    ws: Arc<tamma_git::Workspace>,
    reconciled_keys: Mutex<Vec<String>>,
    merge_calls: Mutex<usize>,
}

impl Forge for ConnectorShapedPrForge {
    fn perform(&self, req: &EffectRequest) -> Result<Value, PortError> {
        match req.action_key.as_str() {
            "effect:git.push" => {
                // Advance the managed run branch to the reviewed checkpoint commit, matching WorkflowForge::perform.
                if let (Some(wt_id), Some(head)) = (req.worktree_id.as_deref(), req.head.as_deref())
                {
                    let wt = self
                        .ws
                        .active_path(wt_id)
                        .map_err(|e| PortError::fatal(e.to_string()))?;
                    git(&wt, &["reset", "--hard", head]);
                }
                Ok(json!({
                    "mode": "github",
                    "repo": "acme/app",
                    "account_id": "gh-1",
                    "pushed": req.branch,
                    "head": req.head,
                }))
            }
            "effect:forge.pr.create" => Ok(json!({
                "mode": "github",
                "repo": "acme/app",
                "account_id": "gh-1",
                "pr": {"number": 7, "head_sha": req.head, "base_ref": "main"},
            })),
            "effect:forge.pr.merge" => {
                *self.merge_calls.lock().unwrap() += 1;
                Ok(json!({
                    "mode": "github",
                    "repo": "acme/app",
                    "account_id": "gh-1",
                    "pr_number": 7,
                    "merged": true,
                    "merge_sha": "abcdef1234567890abcdef1234567890abcdef12",
                }))
            }
            other => Err(PortError::fatal(format!("unexpected action {other}"))),
        }
    }

    fn reconcile(&self, effect_key: &str) -> Option<Value> {
        if !effect_key.contains(":merge:") {
            return None;
        }
        self.reconciled_keys
            .lock()
            .unwrap()
            .push(effect_key.to_owned());
        // Simulate a connector-only reconcile payload with no worktree_id/worktree_path/base/head.
        Some(json!({
            "mode": "github",
            "repo": "acme/app",
            "account_id": "gh-1",
            "pr_number": 7,
            "merged": true,
            "already_merged": true,
            "merge_sha": "abcdef1234567890abcdef1234567890abcdef12",
            "reconciled": true,
        }))
    }
}

#[test]
fn reconciled_pr_merge_after_restart_cleans_up_worktree_and_branch() {
    let (h, repo) = Harness::new().with_git();
    let forge = Arc::new(ConnectorShapedPrForge {
        ws: h.workspace.clone().unwrap(),
        reconciled_keys: Mutex::new(Vec::new()),
        merge_calls: Mutex::new(0),
    });
    let open = || {
        let mut cfg = h.config();
        cfg.ports.forge = forge.clone();
        let events = h.events.clone();
        common::open_after_tutorial(
            cfg,
            Arc::new(move |ev| {
                events.lock().unwrap().push(ev.clone());
                Ok(())
            }),
        )
        .unwrap()
    };

    let wf = open();
    // Dial 90 automates all stages through push + pr.create and pauses at merge (floor 95).
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    h.implementer.on(
        ImplementPhase::Red,
        &[("tests/t.rs", "#[test] fn ok() { assert_eq!(1, 1); }\n")],
    );
    h.implementer
        .on(ImplementPhase::Green, &[("src/lib.rs", "pub fn x() {}\n")]);
    h.runner.outcomes(&[false, true]);

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "ISSUE-REC-MERGE",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "test_command": ["cargo", "test"],
                "title": "Reconcile PR merge cleanup",
            }),
            "local:test",
        )
        .unwrap();
    let wf_id = started["workflow_id"].as_str().unwrap().to_owned();
    assert_eq!(started["status"], "waiting", "{started}");
    let merge_task = pending_task(&wf, &wf_id);
    assert_eq!(merge_task["action_key"], "effect:forge.pr.merge");

    // Crash right after merge dispatch (before the effects ledger commits `done`).
    h.faults.arm("effect.after_dispatch", 1);
    let err = wf
        .task_respond(
            json!({
                "task_id": merge_task["task_id"],
                "expected_revision": merge_task["revision"],
                "command_id": "approve-merge-1",
                "response": "accept",
            }),
            "local:test",
        )
        .unwrap_err();
    assert_eq!(err.stable_code(), Some("FAULT.INJECTED"));
    assert_eq!(*forge.merge_calls.lock().unwrap(), 1);
    let ws = h.workspace.as_ref().unwrap();
    let active_before = ws.list(None).unwrap();
    assert_eq!(
        active_before.len(),
        1,
        "worktree should still exist before recovery"
    );
    let wt_path = active_before[0].worktree_path.clone();
    assert!(wt_path.exists());
    drop(wf);

    // Restart and recover: run_effect reconciles the PR merge, enriches worktree/base/head,
    // and finish_effect removes the worktree and local tamma/* branch without double-merging.
    let wf = open();
    let report = wf.recover().unwrap();
    assert_eq!(report["resumed"].as_array().unwrap().len(), 1, "{report}");
    let status = wf.workflow_status(json!({"workflow_id": wf_id})).unwrap();
    common::assert_ended(&status);
    assert_eq!(
        *forge.merge_calls.lock().unwrap(),
        1,
        "must not double-merge"
    );
    assert_eq!(forge.reconciled_keys.lock().unwrap().len(), 1);

    let merge_out = &status["outputs"]["merge"];
    assert_eq!(merge_out["mode"], "github");
    assert_eq!(merge_out["merged"], true);
    assert_eq!(merge_out["reconciled"], true);
    assert_eq!(merge_out["base"], "main");
    assert!(merge_out["worktree_id"].as_str().is_some());
    assert!(merge_out["worktree_path"].as_str().is_some());
    assert!(merge_out["head"].as_str().is_some());

    assert!(
        ws.list(None).unwrap().is_empty(),
        "reconciled PR merge must clean up the managed worktree"
    );
    assert!(
        !wt_path.exists(),
        "worktree directory {} must be deleted after reconciled PR merge",
        wt_path.display()
    );
    assert!(
        git(&repo, &["branch", "--list", "tamma/*"]).is_empty(),
        "tamma/* branch must be deleted after reconciled PR merge"
    );
}

/// A pending `adl.plan` gate for the note tests below.
fn note_gate(issue: &str) -> (Harness, tamma_workflows::Workflows, Value) {
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 40}), "local:test")
        .unwrap();
    let started = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "proj", "issue_id": issue}),
            "local:test",
        )
        .unwrap();
    let task = pending_task(&wf, started["workflow_id"].as_str().unwrap());
    (h, wf, task)
}

fn revise_params(task: &Value) -> Value {
    json!({
        "task_id": task["task_id"],
        "expected_revision": task["revision"],
        "command_id": format!("cmd-{}-revise", task["task_id"].as_str().unwrap()),
        "response": "request_revision",
        "feedback": "Revision requested in Lawh",
        "wait": false,
    })
}

/// A note on an answer given in Lawh (which carries no text) is stored as Tamma's, so Desktop
/// never shows it as the person's reply. The same words from any other principal are theirs.
#[test]
fn task_respond_marks_the_note_as_tammas_only_for_lawh() {
    for (principal, marked, issue) in [
        (
            tamma_workflows::tasks::LAWH_PRINCIPAL,
            true,
            "ISSUE-NOTE-SYS",
        ),
        ("local:test", false, "ISSUE-NOTE-OWN"),
    ] {
        let (_h, wf, task) = note_gate(issue);
        let resp = wf.task_respond(revise_params(&task), principal).unwrap();
        let response = &resp["task"]["response"];
        assert_eq!(response["feedback"], "Revision requested in Lawh");
        assert_eq!(
            response.get("system_note"),
            marked.then_some(json!(true)).as_ref(),
            "{principal}: {response}"
        );
    }
}

/// The marker is not a wire field: a caller sending `system_note` is refused, so it cannot
/// get a person's real feedback stored as Tamma's and hidden. The task stays pending.
#[test]
fn task_respond_refuses_a_system_note_from_the_caller() {
    let (_h, wf, task) = note_gate("ISSUE-NOTE-WIRE");
    let mut params = revise_params(&task);
    params["feedback"] = json!("Please split the migration into two steps");
    params["system_note"] = json!(true);
    let err = wf
        .task_respond(params, "local:test")
        .unwrap_err()
        .to_string();
    assert!(err.contains("system_note"), "{err}");
    let again = pending_task(&wf, task["workflow_id"].as_str().unwrap());
    assert_eq!(again["task_id"], task["task_id"]);
}
