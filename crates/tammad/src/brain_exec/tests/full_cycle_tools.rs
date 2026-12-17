//! The full Brain's `desktop-issue-cycle` names its tools in lower case (`read`, `grep`,
//! `glob`, `edit`, `write`, `bash`; `DesktopCyclePolicy` in the Elsa cell). Benchmark
//! 2026-12-14: its plan step (`["read", "grep", "glob"]`) was refused here as an invalid tool
//! allowlist before any provider turn, the cell paused the run for a person on the blocked
//! receipt, and the work sat at "plan" with nothing on screen.

use super::triage_run::{reply, world};
use super::*;
use tamma_brain_client::protocol::{ModelTier, StepDirective};

fn tools(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| (*s).to_owned()).collect()
}

/// The cell's exact plan step, as `DesktopCyclePolicy` builds it.
fn plan_directive() -> StepDirective {
    StepDirective {
        step_id: "plan".into(),
        step_seq: 1,
        stage_id: "plan".into(),
        pack_version: "tamma-elsa@1.0.0".into(),
        workflow_version: "desktop-issue-cycle@5".into(),
        role: Role::Planner,
        recommended_tier: ModelTier::Frontier,
        compiled_brief: "## plan\nWrite an implementation plan.".into(),
        acceptance_checks: vec![],
        exact_calls: vec![ExactCall::ProviderTurn {
            role: Role::Planner,
            tier: ModelTier::Frontier,
            allowed_tools: tools(&["read", "grep", "glob"]),
            max_turns: Some(24),
        }],
        max_retries: 2,
        directive_hash: "0".repeat(64),
        expires_at_ms: 0,
        watermark_id: String::new(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_full_brains_plan_step_runs_a_provider_turn_with_its_read_tools() {
    let w = world().await;
    w.account
        .next_turn_from(|_| reply(r#"{"tasks":["Sort the list"]}"#.to_owned()));
    let exec = w.executor("acme/gridcalc#112");
    let directive = plan_directive();
    let cancel = tokio_util::sync::CancellationToken::new();
    let ctx = StepContext {
        run_id: "run-full-plan",
        depth: 0,
        directive: &directive,
        cancel: &cancel,
    };
    let call = directive.exact_calls[0].clone();
    let outcome = tokio::task::block_in_place(|| exec.execute(&ctx, &call));
    assert_eq!(
        (outcome.status, outcome.note.as_deref()),
        (CallStatus::Succeeded, None),
        "the plan step never reached a provider"
    );
    let requests = w.account.requests();
    assert_eq!(requests.len(), 1, "one provider turn for the plan step");
    assert_eq!(
        requests[0].allowed_tools.as_deref(),
        Some(&tools(&["Read", "Grep", "Glob"])[..])
    );
    assert_eq!(requests[0].max_turns, Some(24));
}

#[test]
fn the_full_brains_tool_names_map_to_the_same_permissions_as_the_lite_ones() {
    let full = TurnPermissions::for_call(
        Role::Implementer,
        &tools(&["read", "grep", "glob", "edit", "write", "bash"]),
    )
    .expect("the full Brain's implement tools are known");
    assert_eq!(
        full.tools,
        ["Read", "Grep", "Glob", "Edit", "Write", "Bash"]
    );
    assert!(full.write && full.shell && full.tests && full.lint);
    let lite = TurnPermissions::for_call(
        Role::Implementer,
        &tools(&["read_file", "search", "edit_file", "bash"]),
    )
    .unwrap();
    assert_eq!(full.actions, lite.actions);
    // Read-only steps stay read-only: no write, no shell, no implement approval.
    let plan = TurnPermissions::for_call(Role::Planner, &tools(&["read", "grep", "glob"])).unwrap();
    assert_eq!(plan.tools, ["Read", "Grep", "Glob"]);
    assert!(!plan.write && !plan.shell);
    assert_eq!(
        plan.actions,
        [
            ("agent-action:plan-work", "Plan the requested work?"),
            ("tool:file_read", "Read project files?"),
        ]
    );
    // Anything else still fails closed.
    for name in ["GREP", "rm", "webfetch", "Task", "git.push"] {
        assert!(
            TurnPermissions::for_call(Role::Planner, &tools(&[name])).is_none(),
            "{name}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn brain_step_without_max_turns_forwards_none_so_no_turn_cap_is_passed() {
    let w = world().await;
    w.account
        .next_turn_from(|_| reply(r#"{"tasks":["Sort the list"]}"#.to_owned()));
    let exec = w.executor("acme/gridcalc#113");
    let mut directive = plan_directive();
    directive.exact_calls = vec![ExactCall::ProviderTurn {
        role: Role::Planner,
        tier: ModelTier::Frontier,
        allowed_tools: tools(&["read", "grep", "glob"]),
        max_turns: None,
    }];
    let cancel = tokio_util::sync::CancellationToken::new();
    let ctx = StepContext {
        run_id: "run-no-max-turns",
        depth: 0,
        directive: &directive,
        cancel: &cancel,
    };
    let call = directive.exact_calls[0].clone();
    let outcome = tokio::task::block_in_place(|| exec.execute(&ctx, &call));
    assert_eq!(
        (outcome.status, outcome.note.as_deref()),
        (CallStatus::Succeeded, None),
    );
    let requests = w.account.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].max_turns, None);
    assert_eq!(
        requests[0].allowed_tools.as_deref(),
        Some(&tools(&["Read", "Grep", "Glob"])[..])
    );
}
