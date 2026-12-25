//! #525 through the workflow's own agent port (`HubAgent`) on the real `ProviderHub`: a
//! coding step whose Claude account runs out (or loses its model) after it edited the worktree
//! is finished by the next account on another provider (Codex), told the branch, the changed
//! files and what ran; a read-only review moves on after reading; a step that pushed is never
//! handed over and asks to be reconciled.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Value};
use tamma_providers::clock::SystemClock;
use tamma_providers::driver::{ErrorKind, ProviderError, ReasonCode, TurnEvent};
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::turns::ActiveTurnRegistry;
use tamma_providers::usage::WindowKind;
use tamma_providers::{AmbientEnv, HubConfig, ProviderHub};
use tamma_workflows::devruns::stages::{DevAgent, DevTurn};
use tamma_workflows::devruns::Kind;
use tamma_workflows::documents::DocumentTypeKey as K;
use tamma_workflows::ports::{Agent, AgentRequest, HubAgent};

struct Rig {
    _dir: tempfile::TempDir,
    factory: Arc<ScriptedFactory>,
    agent: HubAgent,
}

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

/// Claude account `a` first, Codex account `b` next, for coding and review.
fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let factory = ScriptedFactory::new();
    let mut config = HubConfig::new(dir.path().join("providers"));
    config.factory = factory.clone();
    config.clock = Arc::new(SystemClock);
    config.ambient = AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]);
    let hub = Arc::new(
        ProviderHub::open(
            config,
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    hub.register(spec(json!({
        "instance_id": "a", "driver": "claude", "account": "a@example.com",
        "account_home": "isolated", "display_name": "Tool", "models": ["m"],
    })))
    .unwrap();
    hub.register(spec(
        json!({"instance_id": "b", "driver": "codex", "models": ["m"]}),
    ))
    .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while hub.list(false)["accounts"]
        .as_array()
        .is_none_or(|a| a.len() != 2 || a.iter().any(|row| row["discovered_at_ms"].is_null()))
    {
        assert!(
            std::time::Instant::now() < deadline,
            "model discovery did not finish"
        );
        std::thread::yield_now();
    }
    for role in ["implementer", "reviewer"] {
        hub.set_chain(spec(json!({"chain": {
            "id": role, "scope": {"role": role},
            "entries": [{"instance_id": "a", "model": "m"}, {"instance_id": "b", "model": "m"}],
        }})))
        .unwrap();
    }
    let turns = Arc::new(ActiveTurnRegistry::new(Arc::new(|_| {})));
    Rig {
        _dir: dir,
        agent: HubAgent::new(hub, turns),
        factory,
    }
}

/// A checkout on branch `step-2` with one committed file.
fn checkout() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = PathBuf::from(tamma_core::paths::simplified(
        &dir.path().canonicalize().unwrap(),
    ));
    let git = |args: &[&str]| {
        let ok = std::process::Command::new("git")
            .current_dir(&root)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    };
    git(&["init", "-q", "-b", "step-2"]);
    std::fs::write(root.join("lib.rs"), "fn a() {}\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "base"]);
    (dir, root)
}

fn coding_step(root: &Path) -> DevTurn {
    DevTurn {
        work_stage: Some("implement/coding-1".into()),
        live_turn_id: None,
        op_id: "op-1".into(),
        workflow_id: "wf-1".into(),
        project_id: "proj".into(),
        cwd: Some(root.to_owned()),
        kind: Kind::Coding,
        stage: "green".into(),
        role: "developer".into(),
        action: "green".into(),
        routing_role: "implementer".into(),
        brain_role: None,
        continue_session: None,
        prompt: "Make the failing tests pass.".into(),
        approval_policy: Default::default(),
    }
}

fn call(id: &str, name: &str, input: Value, output: &str) -> [TurnEvent; 2] {
    [
        TurnEvent::ToolCallStarted {
            call_id: id.into(),
            name: name.into(),
            input,
            tool_set: None,
        },
        TurnEvent::ToolCallCompleted {
            call_id: id.into(),
            output: output.into(),
            is_error: false,
            exit_code: Some(0),
        },
    ]
}

/// `a` edits `lib.rs`, adds `b.rs` and runs the tests (plus `more`), then stops with `error`.
fn a_edits_then_stops(rig: &Rig, root: &Path, more: Vec<TurnEvent>, error: ProviderError) {
    let a = rig.factory.account("a");
    let mut events: Vec<TurnEvent> = Vec::new();
    events.extend(call(
        "1",
        "Edit",
        json!({"file_path": root.join("lib.rs")}),
        "",
    ));
    events.extend(call(
        "2",
        "Bash",
        json!({"command": "cargo test"}),
        "test result: FAILED. 1 passed; 2 failed",
    ));
    events.extend(more);
    a.stream_next_turn(events);
    let root = root.to_owned();
    a.during_next_turn(move || {
        std::fs::write(root.join("lib.rs"), "fn a() { b() }\n").unwrap();
        std::fs::write(root.join("b.rs"), "fn b() {}\n").unwrap();
    });
    a.fail_next_turn(error);
}

fn told(rig: &Rig, id: &str) -> String {
    let requests = rig.factory.account(id).requests();
    let last = requests.last().unwrap();
    last.handoff
        .as_ref()
        .expect("a handoff")
        .framed_prompt(&last.input)
}

#[test]
fn a_coding_step_that_ran_out_after_editing_is_finished_by_another_provider() {
    for (error, why) in [
        (
            ProviderError::quota("five_hour", WindowKind::Session, None),
            "the account ran out of usage",
        ),
        (
            ProviderError::new(ErrorKind::ModelUnavailable, "HTTP 404: model `m` not found"),
            "the account could not use its model",
        ),
        (
            ProviderError::refused(
                ReasonCode::ClaudeCodeDidNotAsk,
                "used a tool without asking",
            ),
            "Tamma stopped it, because its tool did not ask before a call",
        ),
    ] {
        let rig = rig();
        let (_dir, root) = checkout();
        a_edits_then_stops(&rig, &root, Vec::new(), error);

        let reply = rig.agent.turn(&coding_step(&root)).unwrap();

        assert_eq!(reply.provider_instance_id.as_deref(), Some("b"), "{why}");
        assert!(reply.raw.starts_with("[b:m] done:"), "{}", reply.raw);
        let prompt = told(&rig, "b");
        for text in [
            "This same request was already started by a (m)",
            why,
            "Continue the task from where it stopped, in the same working folder",
            "Branch: step-2",
            "M lib.rs",
            "?? b.rs",
            "- Bash cargo test → test result: FAILED. 1 passed; 2 failed",
            "Make the failing tests pass.",
        ] {
            assert!(prompt.contains(text), "missing {text:?} in:\n{prompt}");
        }
        // `b` continues from `a`'s edits, which are still in the worktree.
        assert_eq!(
            std::fs::read_to_string(root.join("lib.rs")).unwrap(),
            "fn a() { b() }\n"
        );
    }
}

/// With no other account left the step says so with each account's reason, and is not run again
/// by itself; one that is out of usage is waited for. The work so far stays.
#[test]
fn a_stopped_step_keeps_its_edits_when_no_account_is_left() {
    for (last, reason, says) in [
        (
            ProviderError::refused(
                ReasonCode::ClaudeCodeDidNotAsk,
                "used a tool without asking",
            ),
            tamma_workflows::ports::NO_ACCOUNT,
            "used a tool without asking Tamma",
        ),
        (
            ProviderError::quota("five_hour", WindowKind::Session, Some(4_102_444_800_000)),
            tamma_workflows::ports::WAITING_FOR_LIMITS,
            "",
        ),
    ] {
        let rig = rig();
        let (_dir, root) = checkout();
        let stopped = ProviderError::refused(
            ReasonCode::ClaudeCodeDidNotAsk,
            "used a tool without asking",
        );
        a_edits_then_stops(&rig, &root, Vec::new(), stopped);
        rig.factory.account("b").fail_next_turn(last);

        let e = rig.agent.turn(&coding_step(&root)).unwrap_err();

        assert_eq!(rig.factory.account("b").counters().turns, 1);
        assert_eq!(e.reason.as_deref(), Some(reason), "{e:?}");
        assert!(!e.outcome_unknown && !e.retryable, "{e:?}");
        assert!(e.message.contains(says), "{}", e.message);
        assert_eq!(
            std::fs::read_to_string(root.join("lib.rs")).unwrap(),
            "fn a() { b() }\n"
        );
    }
}

#[test]
fn a_coding_step_that_pushed_before_it_ran_out_is_never_handed_over() {
    let rig = rig();
    let (_dir, root) = checkout();
    let push = call(
        "3",
        "Bash",
        json!({"command": "git push -u origin step-2"}),
        "branch 'step-2' set up to track 'origin/step-2'.",
    );
    a_edits_then_stops(
        &rig,
        &root,
        push.into(),
        ProviderError::quota("five_hour", WindowKind::Session, None),
    );

    let e = rig.agent.turn(&coding_step(&root)).unwrap_err();

    assert!(e.outcome_unknown, "{e:?}");
    assert_eq!(rig.factory.account("b").counters().turns, 0);
}

#[test]
fn a_read_only_review_that_read_files_moves_to_another_provider() {
    let rig = rig();
    let a = rig.factory.account("a");
    a.stream_next_turn(call("1", "Read", json!({"file_path": "src/lib.rs"}), "fn a() {}").into());
    a.fail_next_turn(ProviderError::new(
        ErrorKind::ModelUnavailable,
        "There's an issue with the selected model (m).",
    ));
    rig.factory.account("b").next_turn_from(|_| {
        serde_json::from_value(json!({
            "output": serde_json::to_string(
                &tamma_workflows::documents::examples::valid_example(K::Plan)
            ).unwrap(),
            "usage": {"input_tokens": 1, "output_tokens": 1},
        }))
        .unwrap()
    });
    let request = AgentRequest {
        stage_id: Some("plan_review".into()),
        live_turn_id: None,
        approval_policy: Default::default(),
        cwd: None,
        review_authors: vec!["someone-else".into()],
        review_author_models: vec!["x".into()],
        review_author_reported_models: Vec::new(),
        sub_thread_id: "wf-1:plan-review".into(),
        op_id: "review-op".into(),
        workflow_id: "wf-1".into(),
        project_id: "proj".into(),
        issue_id: "issue".into(),
        role: "reviewer".into(),
        action: "review".into(),
        document_type: K::Plan,
        brief: "Review the plan.".into(),
        inputs: Vec::new(),
        previous: None,
        previous_cut: false,
        violations: Vec::new(),
        review_notes: Vec::new(),
        subject: None,
        attempt: 0,
        round: 0,
        role_prompt: None,
        may_ask_person: true,
        env_facts: None,
        exclude_accounts: Vec::new(),
    };

    let output = rig.agent.run(&request).unwrap();

    assert_eq!(output.provider_instance_id.as_deref(), Some("b"));
    // A review starts fresh on the next reviewer: nothing of the first one is carried.
    let requests = rig.factory.account("b").requests();
    assert!(requests[0].handoff.is_none());
}
