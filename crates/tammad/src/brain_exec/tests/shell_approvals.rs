//! Benchmark cmp5 (setup 2, Lite, dial 75): every shell call a Tamma AI step made was put to
//! the person as `tool:shell_execute` ("Run this project command?", `shell.run`, level 85), and
//! the verify gate asked "Run confirmed project commands?" the same way, though the rules had
//! already classified each confirmed check as `test.run` (30), which a local turn runs at 75.
//! A step's command is decided at the level of what it is, as a local turn decides it.

use super::triage_run::world;
use super::*;
use serde_json::json;
use tamma_brain_client::protocol::{ModelTier, StepDirective};
use tokio_util::sync::CancellationToken;

fn argv(words: &[&str]) -> Vec<String> {
    words.iter().map(|s| (*s).to_owned()).collect()
}

fn bash(command: &str) -> ApprovalRequest {
    ApprovalRequest {
        request_id: "r".into(),
        tool_name: "Bash".into(),
        input: json!({ "command": command }),
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    }
}

/// A Node project whose confirmed checks are `npm run test` and `npm run lint`.
fn node_worktree() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let wt = std::fs::canonicalize(tmp.path()).unwrap();
    std::fs::write(
        wt.join("package.json"),
        r#"{"scripts":{"test":"node t.js","lint":"eslint ."}}"#,
    )
    .unwrap();
    std::fs::write(wt.join(".env"), "TOKEN=1\n").unwrap();
    (tmp, wt)
}

fn step_policy(edits: bool) -> tamma_providers::approvals::ReadPolicy {
    tamma_providers::approvals::ReadPolicy {
        worktree_edits: edits,
        commands: vec![argv(&["npm", "run", "test"]), argv(&["npm", "run", "lint"])],
        workflow_step: true,
        ..super::super::read_access(None, None, Vec::new(), None)
    }
}

/// The run's open gates (the cards a person would see).
fn open_gates(wf: &Workflows, workflow_id: &str) -> usize {
    wf.workflow_bookmarks(json!({"workflow_id": workflow_id, "open_only": true}))
        .unwrap()["bookmarks"]
        .as_array()
        .map_or(0, Vec::len)
}

/// Runs `decide` while watching the run for a gate: when one opens, the person never answers
/// (the call is cancelled, as when the turn ends). Returns what `decide` answered and whether
/// a gate opened.
fn watching_gates<T: Send>(
    wf: &Workflows,
    workflow_id: &str,
    cancel: &CancellationToken,
    decide: impl FnOnce() -> T + Send,
) -> (T, bool) {
    let before = open_gates(wf, workflow_id);
    std::thread::scope(|s| {
        let handle = s.spawn(decide);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut opened = false;
        while !handle.is_finished() {
            if open_gates(wf, workflow_id) > before {
                opened = true;
                cancel.cancel();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the decision neither finished nor opened a gate"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        (handle.join().unwrap(), opened)
    })
}

/// Decides one shell call of a step on a run at dial 75: what was answered, and whether a
/// gate opened for the person.
async fn decide_at_75(cases: &[(bool, &str)]) -> Vec<(String, ApprovalDecision, bool)> {
    let w = world().await;
    w.wf.governance_dial_set(json!({"value": 75}), "desktop")
        .unwrap();
    let exec = w.executor("acme/gridcalc#5");
    let row = exec.workflow.clone().unwrap();
    let (_tmp, wt) = node_worktree();
    let workflows = Arc::downgrade(&w.wf);
    let mut out = Vec::new();
    for &(edits, command) in cases {
        let cancel = CancellationToken::new();
        let policy = step_policy(edits);
        let request = bash(command);
        let (decision, gated) = tokio::task::block_in_place(|| {
            watching_gates(&w.wf, &row.workflow_id, &cancel, || {
                decide_tool_call(
                    &workflows,
                    Some(&row),
                    &policy,
                    Some(&wt),
                    &cancel,
                    &request,
                )
            })
        });
        out.push((format!("{command} (edits={edits})"), decision, gated));
    }
    out
}

/// A confirmed project check (`test.run`, 30) runs at 75 with no one asked, on a read-only
/// verify/tester step and on an editing step alike.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_confirmed_check_in_a_step_runs_at_dial_75_without_a_gate() {
    let cases = [
        (false, "npm run test"),
        (false, "npm run lint"),
        (true, "npm run test"),
        (true, "npm run lint"),
    ];
    for (case, decision, gated) in decide_at_75(&cases).await {
        assert!(!gated, "{case} asked the person");
        assert!(decision.is_allow(), "{case}: {decision:?}");
    }
}

/// An in-scope command the rules place at 85 (`shell.run.local`: an unconfirmed check, a
/// script the run may have written) still asks the person at 75, and is not run when no one
/// answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_step_command_above_the_dial_still_asks_the_person() {
    let cases = [
        (true, "cargo test"),
        (true, "node t.js"),
        (true, "npm run build"),
    ];
    for (case, decision, gated) in decide_at_75(&cases).await {
        assert!(gated, "{case} did not ask the person");
        assert!(!decision.is_allow(), "{case}: {decision:?}");
    }
}

/// An unconfirmed command on a read-only step, a secret read, an elevated command, a delete
/// outside the run and a shell push are refused outright: no gate, no run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_or_out_of_scope_step_command_is_denied_without_a_gate() {
    let cases = [
        (false, "cargo test"),
        (false, "npm run build"),
        (true, "cat .env"),
        (true, "sudo ls"),
        (true, "rm -rf /"),
        (true, "git push"),
    ];
    for (case, decision, gated) in decide_at_75(&cases).await {
        assert!(!gated, "{case} asked the person");
        assert!(!decision.is_allow(), "{case}: {decision:?}");
    }
}

/// A step that may run the project's checks starts at dial 75 with no gate: its shell access
/// is decided call by call, at each command's own level.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tester_step_with_a_shell_starts_at_dial_75_without_a_gate() {
    let w = world().await;
    w.wf.governance_dial_set(json!({"value": 75}), "desktop")
        .unwrap();
    w.account
        .next_turn_from(|_| super::triage_run::reply("all checks pass".to_owned()));
    let base = w.executor("acme/gridcalc#7");
    let mut row = base.workflow.clone().unwrap();
    row.params["test_command"] = json!(["npm", "run", "test"]);
    row.params["lint_command"] = json!(["npm", "run", "lint"]);
    row.params["confirmed_commands"] = json!([["npm", "run", "test"], ["npm", "run", "lint"]]);
    let (_tmp, wt) = node_worktree();
    let exec = DaemonExecutor::new(
        Some(w.hub.clone()),
        Some(wt.clone()),
        Arc::downgrade(&w.wf),
        Some(row.clone()),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    exec.worktree.set(wt.clone()).unwrap();
    let directive = directive("verify", Role::Tester);
    let cancel = CancellationToken::new();
    let ctx = StepContext {
        run_id: "run-tester-75",
        depth: 0,
        directive: &directive,
        cancel: &cancel,
    };
    let call = ExactCall::ProviderTurn {
        role: Role::Tester,
        tier: ModelTier::Balanced,
        allowed_tools: vec!["read_file".into(), "bash".into()],
        max_turns: 8,
    };
    let (outcome, gated) = tokio::task::block_in_place(|| {
        watching_gates(&w.wf, &row.workflow_id, &cancel, || {
            exec.execute(&ctx, &call)
        })
    });
    assert!(!gated, "the tester step asked the person: {outcome:?}");
    assert_ne!(outcome.note.as_deref(), Some("governance.denied"));
}

fn directive(stage: &str, role: Role) -> StepDirective {
    StepDirective {
        step_id: stage.into(),
        step_seq: 3,
        stage_id: stage.into(),
        pack_version: "p@1".into(),
        workflow_version: "1".into(),
        role,
        recommended_tier: ModelTier::Balanced,
        compiled_brief: String::new(),
        acceptance_checks: vec![],
        exact_calls: vec![],
        max_retries: 1,
        directive_hash: "0".repeat(64),
        expires_at_ms: 0,
        watermark_id: String::new(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_verify_gate_runs_confirmed_checks_at_dial_75_without_asking() {
    let w = world().await;
    w.wf.governance_dial_set(json!({"value": 75}), "desktop")
        .unwrap();
    let base = w.executor("acme/gridcalc#6");
    let mut row = base.workflow.clone().unwrap();
    row.params["test_command"] = json!(["true"]);
    row.params["confirmed_commands"] = json!([["true"]]);
    let (_tmp, wt) = node_worktree();
    let exec = DaemonExecutor::new(
        Some(w.hub.clone()),
        Some(wt.clone()),
        Arc::downgrade(&w.wf),
        Some(row.clone()),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    exec.worktree.set(wt.clone()).unwrap();
    let directive = directive("verify", Role::Tester);
    let cancel = CancellationToken::new();
    let ctx = StepContext {
        run_id: "run-verify-75",
        depth: 0,
        directive: &directive,
        cancel: &cancel,
    };
    let call = ExactCall::VerifyGate {
        gate_id: "verify".into(),
        required_checks: vec!["test".into()],
    };
    let (outcome, gated) = tokio::task::block_in_place(|| {
        watching_gates(&w.wf, &row.workflow_id, &cancel, || {
            exec.execute(&ctx, &call)
        })
    });
    assert!(!gated, "the verify gate asked the person: {outcome:?}");
    assert_eq!(
        (outcome.status, outcome.note.as_deref()),
        (CallStatus::Succeeded, None)
    );
}
