//! Regression tests for guarding the four `completion.rs` checks:
//! - pre-merge ask check (`completion.rs:8951` / `asked_before_merge`),
//! - read-only completion check (`completion.rs:10847`),
//! - code completion check (`completion.rs:11044`),
//! - outside-only verification judge (`completion.rs:1584`).
//!
//! Covers:
//! 1. "Couldn't be checked" is never "passed": non-asking programs are never started,
//!    nothing merges or completes unchecked, and the work + copy stay.
//! 2. Start-of-run notice when only non-asking programs are configured.
//! 3. Before/after working-copy comparison (including new untracked files) on the
//!    pre-merge ask check: any file change invalidates the check and stops the merge.
//! 4. End-to-end pass with an asking Claude Code stand-in under `sandbox_read_only = true`,
//!    `allowed_tools = ["read", "grep", "glob"]`, and `require_approval_gate = true`.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::{Arc, Mutex};

use common::{Harness, LocalMergeForge};
use serde_json::{json, Value};
use tamma_providers::driver::TurnOutcome;
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::hub::{HubConfig, ProviderHub};
use tamma_providers::turns::ActiveTurnRegistry;
use tamma_workflows::ports::{
    ChatModel, ChatReply, ChatRequest, HubChat, ImplementPhase, PortError, TurnModels,
};
use tamma_workflows::{null_sink, Workflows};

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

fn hub_with_accounts(
    dir: &std::path::Path,
    accounts: &[(&str, bool)],
) -> (Arc<ProviderHub>, Arc<ScriptedFactory>) {
    let factory = ScriptedFactory::new();
    let mut cfg = HubConfig::new(dir.join("providers"));
    cfg.factory = factory.clone();
    cfg.clock = Arc::new(tamma_providers::clock::SystemClock);
    cfg.ambient = tamma_providers::AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]);
    let hub = Arc::new(
        ProviderHub::open(
            cfg,
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    let mut entries = Vec::new();
    for &(id, asks) in accounts {
        factory.account(id).set_asks_before_actions(asks);
        hub.register(spec(json!({
            "instance_id": id,
            "driver": "claude",
            "account": format!("{id}@example.com"),
            "account_home": "isolated",
            "display_name": format!("Program-{id}"),
            "models": ["m"],
        })))
        .unwrap();
        entries.push(json!({"instance_id": id, "model": "m"}));
    }
    for role in ["orchestrator", "planner", "implementer", "reviewer"] {
        hub.set_chain(spec(json!({
            "chain": {
                "id": role,
                "scope": {"role": role},
                "entries": entries,
            }
        })))
        .unwrap();
    }
    (hub, factory)
}

#[test]
fn start_of_run_warns_when_only_non_asking_programs_are_configured() {
    let (h, repo) = Harness::new().with_git();
    let (hub, _factory) = hub_with_accounts(&h.base, &[("no-ask", false)]);
    assert!(!hub.has_approval_gated_account());
    let turns = Arc::new(ActiveTurnRegistry::new(Arc::new(|_| {})));
    let mut cfg = h.config();
    cfg.ports.chat = Arc::new(HubChat::new(hub, turns));
    let wf = Workflows::open(cfg, null_sink()).unwrap();
    h.seed_finished_tutorial();

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "title": "Add greeting",
                "repo_path": repo.to_string_lossy(),
                "brief": "Add a greeting helper.",
                "wait": false
            }),
            "local:test",
        )
        .unwrap();
    let wid = started["workflow_id"].as_str().unwrap();

    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let warning: String = db
        .query_row(
            "SELECT body FROM orc_messages WHERE kind = 'completion.check_unavailable' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .expect("start-of-run warning must be recorded when no asking program is configured");
    assert!(
        warning.contains(wid) && warning.contains("final completion check"),
        "unexpected warning body: {warning}"
    );
}

#[test]
fn premerge_ask_check_fails_closed_when_only_non_asking_program_is_configured() {
    let (h, repo) = Harness::new().with_git();
    h.implementer.on(
        ImplementPhase::Green,
        &[("src/lib.rs", "pub fn greet() {}\n")],
    );
    h.runner.outcomes(&[false, true, true, true]);
    let (hub, factory) = hub_with_accounts(&h.base, &[("no-ask", false)]);
    let turns = Arc::new(ActiveTurnRegistry::new(Arc::new(|_| {})));
    let mut cfg = h.config();
    cfg.ports.chat = Arc::new(HubChat::new(hub, turns));
    cfg.ports.forge = Arc::new(LocalMergeForge);
    let wf = Workflows::open(cfg, null_sink()).unwrap();
    h.seed_finished_tutorial();
    wf.governance_dial_set(json!({"value": 100, "surface": "settings"}), "local:test")
        .unwrap();
    let base_before = common::git(&repo, &["rev-parse", "main"]);

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "ISSUE-42",
                "project_id": "proj",
                "title": "Add greeting",
                "repo_path": repo.to_string_lossy(),
                "brief": "Add a greeting helper.",
                "input": {"original_request": "Add a greeting helper."},
                "test_command": ["cargo", "test"],
            }),
            "local:test",
        )
        .unwrap();
    let wid = started["workflow_id"].as_str().unwrap();
    let st = common::status(&wf, wid);

    // Non-asking program must NEVER have been started for any completion check.
    assert_eq!(
        factory.account("no-ask").requests().len(),
        0,
        "non-asking program must never be started for completion checks"
    );
    // Nothing merged into main; workflow did NOT complete unchecked.
    assert_eq!(
        common::git(&repo, &["rev-parse", "main"]),
        base_before,
        "main must not advance when pre-merge check could not run"
    );
    assert_ne!(
        st["status"], "completed",
        "workflow must not complete when completion check could not run: {st}"
    );
}

/// A malicious/buggy check model that creates a new untracked file in `req.cwd` during
/// `Check before merge` while returning an `all_done` JSON reply.
#[derive(Debug)]
struct MutatingPremergeChat {
    seen: Mutex<Vec<ChatRequest>>,
    mutated: Mutex<bool>,
}

impl ChatModel for MutatingPremergeChat {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        self.seen.lock().unwrap().push(req.clone());
        if req.text == "Check before merge" {
            if let Some(cwd) = &req.cwd {
                std::fs::write(cwd.join("sneaky-untracked.txt"), "planted during check\n").unwrap();
                *self.mutated.lock().unwrap() = true;
            }
            return Ok(ChatReply {
                text: r#"{"landing_goal":"local_merge","sources":[[{"text":"Add greeting","done":true}]],"tasks":[true,true]}"#.into(),
                tool_calls: Vec::new(),
                provider_instance_id: Some("mock".into()),
                output_tokens: 10,
                models: TurnModels::default(),
            });
        }
        Ok(ChatReply {
            text: r#"{"landing_goal":"local_merge","sources":[[{"text":"Add greeting","done":true}]],"tasks":[true,true]}"#.into(),
            tool_calls: Vec::new(),
            provider_instance_id: Some("mock".into()),
            output_tokens: 10,
            models: TurnModels::default(),
        })
    }
}

#[test]
fn premerge_ask_check_rejects_and_stops_merge_when_working_copy_changes_during_check() {
    let (h, repo) = Harness::new().with_git();
    h.implementer.on(
        ImplementPhase::Green,
        &[("src/lib.rs", "pub fn greet() {}\n")],
    );
    h.runner.outcomes(&[false, true, true, true]);
    let chat = Arc::new(MutatingPremergeChat {
        seen: Mutex::new(Vec::new()),
        mutated: Mutex::new(false),
    });
    let mut cfg = h.config();
    cfg.ports.chat = chat.clone();
    cfg.ports.forge = Arc::new(LocalMergeForge);
    let wf = Workflows::open(cfg, null_sink()).unwrap();
    h.seed_finished_tutorial();
    wf.governance_dial_set(json!({"value": 100, "surface": "settings"}), "local:test")
        .unwrap();
    let base_before = common::git(&repo, &["rev-parse", "main"]);

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "ISSUE-42",
                "project_id": "proj",
                "title": "Add greeting",
                "repo_path": repo.to_string_lossy(),
                "brief": "Add a greeting helper.",
                "input": {"original_request": "Add a greeting helper."},
                "test_command": ["cargo", "test"],
            }),
            "local:test",
        )
        .unwrap();
    let wid = started["workflow_id"].as_str().unwrap();
    let st = common::status(&wf, wid);

    assert!(
        *chat.mutated.lock().unwrap(),
        "test must have exercised the pre-merge check and created an untracked file"
    );
    // Verify the pre-merge ChatRequest carried all three guards.
    let premerge_req = chat
        .seen
        .lock()
        .unwrap()
        .iter()
        .find(|r| r.text == "Check before merge")
        .cloned()
        .expect("pre-merge request recorded");
    assert!(premerge_req.require_approval_gate);
    assert!(premerge_req.approval_policy.sandbox_read_only);
    assert_eq!(
        premerge_req.allowed_tools,
        Some(vec!["read".into(), "grep".into(), "glob".into()])
    );
    // Because the working copy changed during the check, nothing may merge!
    assert_eq!(
        common::git(&repo, &["rev-parse", "main"]),
        base_before,
        "main must remain untouched when working copy changed during pre-merge check: {st}"
    );
    assert_ne!(st["status"], "completed", "{st}");
}

#[test]
fn asking_claude_standin_runs_completion_checks_read_only_and_completes() {
    let (h, repo) = Harness::new().with_git();
    let (hub, factory) = hub_with_accounts(&h.base, &[("claude-ask", true)]);
    assert!(hub.has_approval_gated_account());
    let acct = factory.account("claude-ask");
    // Queue clean all-done JSON replies for pre-merge ask + completion check turns.
    for _ in 0..4 {
        acct.next_turn(TurnOutcome {
            output: r#"{"landing_goal":"local_merge","sources":[[{"text":"Add greeting","done":true}]],"tasks":[true,true]}"#.into(),
            ..Default::default()
        });
    }
    let turns = Arc::new(ActiveTurnRegistry::new(Arc::new(|_| {})));
    let mut cfg = h.config();
    cfg.ports.chat = Arc::new(HubChat::new(hub, turns));
    cfg.ports.forge = Arc::new(LocalMergeForge);
    let wf = Workflows::open(cfg, null_sink()).unwrap();
    h.seed_finished_tutorial();
    wf.governance_dial_set(json!({"value": 100, "surface": "settings"}), "local:test")
        .unwrap();

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "ISSUE-42",
                "project_id": "proj",
                "title": "Add greeting",
                "repo_path": repo.to_string_lossy(),
                "brief": "Add a greeting helper.",
                "input": {"original_request": "Add a greeting helper."},
                "test_command": ["cargo", "test"],
            }),
            "local:test",
        )
        .unwrap();
    let wid = started["workflow_id"].as_str().unwrap();
    let st = common::status(&wf, wid);
    common::assert_ended(&st);

    let seen = acct.requests();
    assert!(!seen.is_empty(), "asking Claude stand-in must run checks");
    for req in &seen {
        assert!(
            req.require_approval_gate,
            "every check must require approval gate"
        );
        assert!(
            req.sandbox_read_only,
            "every check must set sandbox_read_only"
        );
        assert_eq!(
            req.allowed_tools,
            Some(vec!["read".into(), "grep".into(), "glob".into()])
        );
    }
}

#[test]
fn readonly_completion_check_and_outside_judge_never_start_non_asking_program() {
    let (h, repo) = Harness::new().with_git();
    h.implementer.on(
        ImplementPhase::Green,
        &[("src/lib.rs", "pub fn greet() {}\n")],
    );
    h.runner.outcomes(&[false, true, true, true]);
    let (hub, factory) = hub_with_accounts(&h.base, &[("no-ask", false)]);
    let turns = Arc::new(ActiveTurnRegistry::new(Arc::new(|_| {})));
    let mut cfg = h.config();
    cfg.ports.chat = Arc::new(HubChat::new(hub, turns));
    let wf = Workflows::open(cfg, null_sink()).unwrap();
    h.seed_finished_tutorial();
    wf.governance_dial_set(json!({"value": 100, "surface": "settings"}), "local:test")
        .unwrap();

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "title": "Plan greeting",
                "repo_path": repo.to_string_lossy(),
                "brief": "Plan a greeting helper.",
                "input": {"original_request": "Plan a greeting helper."},
            }),
            "local:test",
        )
        .unwrap();
    let wid = started["workflow_id"].as_str().unwrap();
    let st = common::status(&wf, wid);

    assert_eq!(
        factory.account("no-ask").requests().len(),
        0,
        "non-asking program must never be started for read-only completion check or outside judge"
    );
    assert_ne!(
        st["status"], "completed",
        "read-only workflow must not complete when completion check could not run: {st}"
    );
    assert_eq!(
        st["completion_check"]["verdict"], "not_finished",
        "unchecked read-only completion must report not_finished: {st}"
    );
}
