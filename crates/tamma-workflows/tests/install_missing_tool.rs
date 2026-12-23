//! Installing a missing program is a normal action under the run's levels (#1146): the agent's
//! install is classified like any command, runs without a question when the dial allows it,
//! and goes through the usual approval card when it is above the level. Nothing stops at a
//! recommendation.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{respond, Harness};
use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tamma_decide::matrix::{
    classify_call_with_map, shipped_matrix, Classification, CommandMap, InheritedEnv, MatchContext,
    ShippedLevels, ToolCall,
};
use tamma_workflows::engine::{HeldToolCall, HeldToolDecision, WorkflowRow};
use tamma_workflows::service::Workflows;

const INSTALL: &str = "npm install --no-save wrangler@4";

/// How Tamma classifies the agent's install, run in the run's own folder.
fn classify_install() -> Classification {
    let dir = tempfile::tempdir().unwrap();
    let run = tamma_core::paths::canonicalize(dir.path()).unwrap();
    let worktree = run.join("worktree");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::write(worktree.join("package.json"), "{}\n").unwrap();
    // The same context the classifier's own corpus tests use (a test machine's load never
    // changes the answer).
    let ctx = MatchContext::for_run(&worktree)
        .with_cwd(&worktree)
        .with_walk_budget(Duration::from_secs(600))
        .with_inherited_env(InheritedEnv::empty_known());
    classify_call_with_map(
        shipped_matrix(),
        &ctx,
        &ToolCall::Bash {
            command: INSTALL.into(),
        },
        CommandMap::builtin_ref(),
        &ShippedLevels,
    )
}

fn running_workflow(h: &Harness, wf: &Workflows) -> WorkflowRow {
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "ISSUE-1146",
                "project_id": "proj-install",
                "brief": "Install a missing program",
            }),
            "local:test",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap().to_owned();
    let conn = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    conn.execute(
        "UPDATE workflows SET status = 'running' WHERE workflow_id = ?1",
        [&id],
    )
    .unwrap();
    wf.workflow_row(&id).unwrap()
}

fn held<'a>(action_key: &'a str, level: u8) -> HeldToolCall<'a> {
    HeldToolCall {
        step: "build",
        tool_call: "Bash",
        action_key,
        level: Some(level),
        hard_refusal: None,
        role_denied: None,
        title: "Install a program the step needs?",
        card: None,
        started_at: None,
        deadline: None,
        decision_key: None,
        out_of_time: None,
        outside_allowlist: true,
    }
}

fn install_tasks(wf: &Workflows, row: &WorkflowRow, key: &str) -> Vec<serde_json::Value> {
    let inbox = wf
        .task_inbox(json!({"workflow_id": row.workflow_id}))
        .unwrap();
    inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["action_key"] == key)
        .cloned()
        .collect()
}

#[test]
fn a_run_folder_install_is_a_normal_action_with_a_level() {
    let cls = classify_install();
    assert_eq!(cls.action_id, "deps.add", "{:?}", cls.part_decisions);
    assert!(!cls.action_missing());
    // It reaches the network, so it is raised to `shell.run`: above the default dial (75).
    assert_eq!(cls.level, 85);
}

/// The program is absent and the install is allowed at the dial: the agent's install runs
/// with no question to the person.
#[test]
fn an_install_allowed_at_the_dial_runs_without_a_question() {
    let cls = classify_install();
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    let row = running_workflow(&h, &wf);
    let decision = wf
        .authorize_held_tool_call(Some(&row), &held(&cls.action_id, cls.level), || false)
        .unwrap();
    assert!(
        matches!(
            decision,
            HeldToolDecision::Allow {
                decider: "rules",
                ..
            }
        ),
        "expected the rules to allow it, got {decision:?}"
    );
    assert!(
        install_tasks(&wf, &row, &cls.action_id).is_empty(),
        "no approval card when the dial allows the install"
    );
}

/// The install is above the level: it gets the usual approval card, and an accept lets it run.
#[test]
fn an_install_above_the_level_gets_the_usual_approval_card() {
    let cls = classify_install();
    let h = Harness::new();
    let wf = Arc::new(h.open());
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    let row = running_workflow(&h, &wf);
    let (wf_worker, row_worker, key, level) =
        (wf.clone(), row.clone(), cls.action_id.clone(), cls.level);
    let handle = std::thread::spawn(move || {
        wf_worker
            .authorize_held_tool_call(Some(&row_worker), &held(&key, level), || false)
            .unwrap()
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    let task = loop {
        if let Some(t) = install_tasks(&wf, &row, &cls.action_id).into_iter().next() {
            break t;
        }
        assert!(
            Instant::now() < deadline,
            "the approval card never appeared"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(task["kind"], "action");
    respond(&wf, &task, "accept", json!({}));
    let decision = handle.join().unwrap();
    assert!(
        matches!(
            decision,
            HeldToolDecision::Allow {
                decider: "user",
                ..
            }
        ),
        "expected the person's allow, got {decision:?}"
    );
}
