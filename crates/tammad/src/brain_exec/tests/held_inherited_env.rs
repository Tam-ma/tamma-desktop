//! A held tool call is decided with the environment the hub launched the agent with: a
//! `GIT_DIR` there points git at another repository, so Tamma can't check what a commit holds.
//!
//! The rules refuse every shell commit they can read (101) before the commit guard is asked, so
//! a plain held or in-allowlist `git commit` is denied whatever the guard sees. The first
//! three tests start past the rules, where only the guard is left to stop it, and each has a
//! control that differs only in the environment.

use super::triage_run::{world, World};
use super::*;
use serde_json::json;
use tamma_brain_client::protocol::{ModelTier, StepDirective};
use tamma_decide::matrix::InheritedEnv;
use tamma_providers::approvals::ReadPolicy;
use tamma_providers::driver::{ApprovalGate, ApprovalHandler};
use tamma_providers::tool_allowlist::{AllowlistGateContext, AllowlistViolation, ToolCategory};
use tamma_workflows::engine::{HeldToolCall, HeldToolDecision};

/// A repository with one commit and a staged change that holds no secret.
fn repo() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    std::fs::write(root.join("app.js"), "1\n").unwrap();
    let git = tamma_git::Git::system().unwrap();
    let run = |args: &[&str]| {
        git.cmd(&root).args(args.iter().copied()).run().unwrap();
    };
    run(&["init", "-q", "-b", "main"]);
    run(&["config", "user.name", "Tamma Test"]);
    run(&["config", "user.email", "tamma-test@example.invalid"]);
    run(&["add", "app.js"]);
    run(&["commit", "-q", "-m", "base"]);
    std::fs::write(root.join("app.js"), "2\n").unwrap();
    run(&["add", "app.js"]);
    (tmp, root)
}

/// An implementer's handler whose policy knows an empty environment, where the launch then
/// recorded `launched`.
fn handler(w: &World, root: &Path, launched: InheritedEnv) -> BrainStepApprovals {
    BrainStepApprovals {
        step: "implement".into(),
        role: Role::Implementer,
        in_worktree: true,
        workflows: Arc::downgrade(&w.wf),
        workflow: None,
        policy: ReadPolicy {
            dial: 100,
            worktree_edits: true,
            inherited_env: Some(InheritedEnv::empty_known()),
            ..Default::default()
        },
        scope: Some(root.to_path_buf()),
        cancel: tokio_util::sync::CancellationToken::new(),
        confined_turn: Arc::new(tamma_providers::sandbox::TurnSandboxController::new()),
        inherited_env: Arc::new(std::sync::Mutex::new(Some(launched))),
        step_scope: StepToolScope::legacy_unscoped_for_tests(),
    }
}

fn bash(command: &str) -> ApprovalRequest {
    ApprovalRequest {
        request_id: "r-held".into(),
        tool_name: "Bash".into(),
        input: json!({ "command": command }),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
    }
}

const COMMIT: &str = "git commit -m x";

fn redirected() -> InheritedEnv {
    InheritedEnv::from_vars([("GIT_DIR", "/elsewhere/.git")])
}

#[track_caller]
fn blocked_by_the_guard(decision: &ApprovalDecision) {
    let ApprovalDecision::Deny { reason } = decision else {
        panic!("the commit was allowed");
    };
    assert!(
        reason.contains("Tamma didn't run this git command") && reason.contains("GIT_DIR"),
        "denied, but not by the commit guard: {reason}"
    );
}

/// A held call the rules let through: the guard still reads the launch's environment.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_inherited_git_dir_blocks_a_held_commit_the_rules_let_through() {
    let w = world().await;
    let (_tmp, root) = repo();
    let violation = AllowlistViolation {
        tool_name: "Bash".into(),
        category: ToolCategory::Shell,
        allowed_tools: vec!["Read".into()],
    };
    let decide = |launched: InheritedEnv| {
        let handler = handler(&w, &root, launched);
        // The rules' answer, worked out beforehand: that of a command within the dial.
        let mut gate_ctx = AllowlistGateContext::start();
        gate_ctx.preclassified = Some(handler.policy.classify(
            "",
            "",
            Some(&root),
            &bash("git status"),
        ));
        handler
            .decide_outside_allowlist_with_gate_ctx(
                &bash(COMMIT),
                &violation,
                &ApprovalGate::new(),
                &gate_ctx,
            )
            .0
    };
    assert_eq!(
        decide(InheritedEnv::empty_known()),
        ApprovalDecision::AllowOnce,
        "the control: nothing but the environment blocks this commit"
    );
    blocked_by_the_guard(&decide(redirected()));
}

/// An in-allowlist call the rules let through: the commit guard after the rules' yes
/// (`decide_tool_call`) reads the launch's environment too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_inherited_git_dir_blocks_an_in_allowlist_commit_the_rules_let_through() {
    let w = world().await;
    let (_tmp, root) = repo();
    let decide = |launched: InheritedEnv| {
        let handler = handler(&w, &root, launched);
        // The rules' answer, worked out beforehand: that of a command within the dial.
        let mut gate_ctx = AllowlistGateContext::start();
        gate_ctx.preclassified = Some(handler.policy.classify(
            "",
            "",
            Some(&root),
            &bash("git status"),
        ));
        handler
            .decide_judged_with_gate_ctx(&bash(COMMIT), &gate_ctx)
            .0
    };
    assert_eq!(
        decide(InheritedEnv::empty_known()),
        ApprovalDecision::AllowOnce,
        "the control: nothing but the environment blocks this commit"
    );
    blocked_by_the_guard(&decide(redirected()));
}

/// A decision that was recorded as allowed and is read back after its answer was lost: the
/// commit is checked again, with the launch's environment.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_inherited_git_dir_blocks_a_recovered_commit() {
    let w = world().await;
    let (_tmp, root) = repo();
    let gate = ApprovalGate::new();
    let recorded =
        w.wf.authorize_held_tool_call(
            None,
            &HeldToolCall {
                step: "implement",
                tool_call: "Bash",
                action_key: "git.read",
                level: Some(0),
                hard_refusal: None,
                role_denied: None,
                title: "Run this project command?",
                card: None,
                started_at: None,
                deadline: None,
                decision_key: Some(gate.decision_key()),
                out_of_time: None,
                outside_allowlist: false,
            },
            || false,
        )
        .unwrap();
    assert!(
        matches!(recorded, HeldToolDecision::Allow { .. }),
        "{recorded:?}"
    );
    let recover = |launched: InheritedEnv| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        handler(&w, &root, launched)
            .recover_committed_decision(&bash(COMMIT), &gate, deadline)
            .expect("the recorded decision")
            .0
    };
    assert_eq!(
        recover(InheritedEnv::empty_known()),
        ApprovalDecision::AllowOnce,
        "the control: nothing but the environment blocks this commit"
    );
    blocked_by_the_guard(&recover(redirected()));
}

/// Through a real step: the hub records the launch's environment where the step's approvals
/// read it. A variable only the account sets may be exported to `cat`, so a line that sets the
/// same name is no longer a plain read. Only a script's own kind of name (lowercase, or short
/// uppercase) is read as one the line sets for itself; a longer uppercase name is left to the
/// environment, so its value is never known (`normalize::assignment_is_local`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_steps_approvals_read_the_environment_the_agent_was_launched_with() {
    const NAME: &str = "launch_only_note";
    const LONG_UPPER: &str = "LAUNCH_ONLY_NOTE";
    assert_eq!(std::env::var_os(NAME), None);
    assert_eq!(std::env::var_os(LONG_UPPER), None);
    let w = world().await;
    let entries = json!([{"instance_id": "local", "model": "opus"}]);
    w.hub
        .set_roles(
            serde_json::from_value(json!({"roles": [
                {"role": "architect", "entries": entries},
                {"role": "reviewer", "entries": entries},
                {"role": "orchestrator", "entries": entries},
                {"role": "developer", "entries": entries},
            ]}))
            .unwrap(),
        )
        .unwrap();
    // A step that may use the shell needs a confirmed check to run.
    let exec = w.executor_with_a_confirmed_check("acme/gridcalc#150");
    std::fs::write(exec.worktree.get().unwrap().join("notes.md"), "note\n").unwrap();
    let directive = StepDirective {
        step_id: "implement".into(),
        step_seq: 3,
        stage_id: "implement".into(),
        pack_version: "p@1".into(),
        workflow_version: "1".into(),
        role: Role::Implementer,
        recommended_tier: ModelTier::Balanced,
        compiled_brief: String::new(),
        acceptance_checks: vec![],
        exact_calls: vec![],
        max_retries: 1,
        directive_hash: "0".repeat(64),
        expires_at_ms: 0,
        watermark_id: String::new(),
        review_vote: None,
        output_schema: None,
        labels: vec![],
        step_kind: None,
        narration: None,
        timeout_ms: None,
        poll_interval_ms: None,
        retry_policy: None,
        approval_policy: None,
        reads_stages: Vec::new(),
        output: None,
        hash: None,
        for_each: None,
        brief_fill: None,
        after_calls: None,
        seats: Vec::new(),
        pass: None,
        count_targets: None,
        accepts_action_outcomes: Vec::new(),
        prompt: None,
    };
    let call = ExactCall::ProviderTurn {
        role: Role::Implementer,
        tier: ModelTier::Balanced,
        allowed_tools: vec!["read_file".into(), "edit_file".into(), "bash".into()],
        max_turns: Some(8),
        skill: None,
        timeout_ms: None,
    };
    let step = |run_id: &str, name: &str| {
        w.account
            .next_interactive_turn(tamma_providers::drivers::scripted::InteractiveTurn {
                approval_tool: Some("Bash".into()),
                approval_input: Some(json!({
                    "command": format!("{name}=notes.md; cat \"${name}\"")
                })),
                text_after: "done".into(),
                ..Default::default()
            });
        let cancel = tokio_util::sync::CancellationToken::new();
        let ctx = StepContext {
            run_id,
            depth: 0,
            directive: &directive,
            cancel: &cancel,
        };
        tokio::task::block_in_place(|| exec.execute(&ctx, &call));
        w.account
            .decisions()
            .pop()
            .expect("the tool was asked about")
    };
    assert_eq!(
        step("run-env-control", NAME),
        ApprovalDecision::AllowOnce,
        "the control: a local variable is read"
    );
    // The same line with a long uppercase name: its value is not known, so the read may be
    // outside the run (90), above the step's dial, and a step cannot ask a person.
    assert_eq!(
        step("run-env-long-upper", LONG_UPPER),
        ApprovalDecision::deny(
            "Refused: only a person may allow this, and a workflow step cannot ask one. \
             Report it instead."
        ),
        "a long uppercase name is left to the environment"
    );
    w.hub
        .set_env(
            serde_json::from_value(
                json!({"instance_id": "local", "name": NAME, "value": "/etc/hosts"}),
            )
            .unwrap(),
        )
        .unwrap();
    let held = step("run-env-set", NAME);
    assert!(
        !held.is_allow(),
        "the launch's environment never reached the step's approvals"
    );
}

/// A decision recorded as denied and read back after its answer was lost: a line that may commit
/// is told how to commit instead (`steer`), judged with the launch's environment. A program the
/// shell takes from a variable (`$G commit`) is not read, even when the launch sets `G=git`: no
/// steer is added and the recorded denial stands. A git command Tamma can't read is steered
/// whatever the shell inherits. A redirected `GIT_DIR` doesn't change what the line does, so a
/// plain commit is steered either way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recovered_denial_is_steered_with_the_launchs_environment() {
    const DENIED: &str = "Denied by the rules";
    let w = world().await;
    let (_tmp, root) = repo();
    let gate = ApprovalGate::new();
    let recorded =
        w.wf.authorize_held_tool_call(
            None,
            &HeldToolCall {
                step: "implement",
                tool_call: "Bash",
                action_key: "git.commit",
                level: Some(101),
                hard_refusal: Some(DENIED),
                role_denied: None,
                title: "Run this project command?",
                card: None,
                started_at: None,
                deadline: None,
                decision_key: Some(gate.decision_key()),
                out_of_time: None,
                outside_allowlist: false,
            },
            || false,
        )
        .unwrap();
    assert!(
        matches!(recorded, HeldToolDecision::Deny { .. }),
        "{recorded:?}"
    );
    let recover = |launched: InheritedEnv, command: &str| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let decision = handler(&w, &root, launched)
            .recover_committed_decision(&bash(command), &gate, deadline)
            .expect("the recorded decision")
            .0;
        let ApprovalDecision::Deny { reason } = decision else {
            panic!("a recorded denial came back allowed");
        };
        reason
    };
    let steered = |reason: &str| reason.contains(tamma_decide::matrix::git_write::SHELL_GIT_STEER);
    for env in [InheritedEnv::empty_known(), redirected()] {
        assert!(steered(&recover(env.clone(), COMMIT)), "{env:?}");
    }
    // A program the shell takes from a variable is not read: `$G commit -m x` is not taken for
    // git even when the launch sets `G=git`, so no steer is added and the denial stands as
    // recorded. The control: the same line spelled with `git` is steered.
    let program = "$G commit -m x";
    for env in [
        InheritedEnv::empty_known(),
        InheritedEnv::from_vars([("G", "git")]),
    ] {
        let reason = recover(env.clone(), program);
        assert!(
            !steered(&reason) && reason.starts_with(DENIED),
            "{env:?}: {reason}"
        );
    }
    assert!(steered(&recover(
        InheritedEnv::from_vars([("G", "git")]),
        "git commit -m x"
    )));
    // A git command Tamma can't read is steered whatever the shell inherits: with nothing
    // inherited `git $SUB -m x` is `git -m x`, an option Tamma doesn't know, so it may commit.
    for env in [
        InheritedEnv::empty_known(),
        InheritedEnv::from_vars([("SUB", "commit")]),
    ] {
        assert!(steered(&recover(env.clone(), "git $SUB -m x")), "{env:?}");
    }
}
