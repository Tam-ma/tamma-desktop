//! Wave 14D: `allowed_tools` / `max_turns` are hard restrictions. The hub routes a restricted
//! turn only to accounts whose driver genuinely enforces it, plumbs the restrictions into the
//! `TurnRequest`, and fails closed (`provider_turn.restrictions_unenforced`) when no account
//! can — never running a restricted turn unrestricted.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use serde_json::{json, Value};
use tamma_providers::clock::SystemClock;
use tamma_providers::driver::{
    ApprovalDecision, ApprovalRequest, CollectingSink, FnApprovals, TurnExecutionContext,
};
use tamma_providers::drivers::{InteractiveTurn, ScriptedFactory};
use tamma_providers::hub::RESTRICTIONS_UNENFORCED;
use tamma_providers::{AmbientEnv, EventSink, HubConfig, ProviderHub};

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

/// A hub with `lax` (first in the chain) and `strict` scripted accounts.
fn hub(dir: &std::path::Path, ids: &[&str]) -> (Arc<ScriptedFactory>, Arc<ProviderHub>) {
    let factory = ScriptedFactory::new();
    let sink: EventSink = Arc::new(|_| {});
    let hub = Arc::new(
        ProviderHub::open(
            HubConfig {
                providers_dir: dir.join("providers"),
                factory: factory.clone(),
                clock: Arc::new(SystemClock),
                ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
                default_mcp_servers: Vec::new(),
            },
            sink,
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    for id in ids {
        hub.register(spec(json!({
            "instance_id": id, "driver": "claude", "account": id, "account_home":"isolated", "models": ["m"]
        })))
        .unwrap();
    }
    let entries: Vec<Value> = ids
        .iter()
        .map(|id| json!({"instance_id": id, "model": "m"}))
        .collect();
    hub.set_chain(spec(json!({"chain": {
        "id": "brain", "scope": {"role": "implementer"}, "entries": entries
    }})))
    .unwrap();
    (factory, hub)
}

fn turn(wf: &str, tools: Option<&[&str]>, max_turns: Option<u16>) -> Value {
    json!({
        "workflow_id": wf, "role": "implementer", "task": "t", "input": "do it",
        "allowed_tools": tools, "max_turns": max_turns,
    })
}

fn reason(e: &tamma_providers::HubError) -> Option<&str> {
    e.data.as_ref()?.get("reason")?.as_str()
}

#[test]
fn signed_in_account_serves_turns_without_a_matching_chain() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub) = hub(dir.path(), &["only"]);
    let request = json!({"workflow_id":"fresh","input":"hello"});
    let result = hub.run_turn(spec(request.clone())).unwrap();
    assert_eq!(result["status"], "completed");
    assert_eq!(result["selected"]["instance_id"], "only");
    use tamma_providers::setup::{AuthState, AuthStatus};
    factory
        .account("only")
        .set_auth(AuthStatus::new(AuthState::Required, "signed out"));
    let error = hub.run_turn(spec(request)).unwrap_err();
    assert_eq!(reason(&error), Some("provider_turn.no_ready_provider"));
    assert!(error.message.contains("Settings → Providers"));
    assert_eq!(factory.account("only").counters().turns, 1);
}

#[test]
fn restricted_turns_skip_non_enforcing_accounts_and_carry_the_restrictions() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub) = hub(dir.path(), &["lax", "strict"]);
    factory.account("lax").set_enforces_restrictions(false);

    let r = hub
        .run_turn(spec(turn("wf-r", Some(&["read"]), Some(3))))
        .unwrap();
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["selected"]["instance_id"], "strict", "{r}");
    assert_eq!(factory.account("lax").counters().turns, 0);
    assert!(
        factory.account("lax").requests().is_empty(),
        "never dispatched"
    );
    let seen = factory.account("strict").requests();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].allowed_tools, Some(vec!["read".to_owned()]));
    assert_eq!(seen[0].max_turns, Some(3));

    // An unrestricted turn still uses the chain head, with no restrictions attached.
    let r = hub.run_turn(spec(turn("wf-free", None, None))).unwrap();
    assert_eq!(r["selected"]["instance_id"], "lax", "{r}");
    let lax = factory.account("lax").requests();
    assert_eq!(lax[0].allowed_tools, None);
    assert_eq!(lax[0].max_turns, None);

    // `Some([])` (no tools) is a restriction too.
    let r = hub
        .run_turn(spec(turn("wf-none", Some(&[]), None)))
        .unwrap();
    assert_eq!(r["selected"]["instance_id"], "strict", "{r}");
    assert_eq!(
        factory.account("strict").requests()[1].allowed_tools,
        Some(Vec::new())
    );
}

#[test]
fn restricted_turns_fail_closed_when_no_account_enforces_them() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub) = hub(dir.path(), &["lax-a", "lax-b"]);
    factory.account("lax-a").set_enforces_restrictions(false);
    factory.account("lax-b").set_enforces_restrictions(false);
    for (tools, max) in [
        (Some(&["read"][..]), Some(3)),
        (None, Some(1)),
        (Some(&[][..]), None),
    ] {
        let e = hub.run_turn(spec(turn("wf-x", tools, max))).unwrap_err();
        assert_eq!(reason(&e), Some(RESTRICTIONS_UNENFORCED), "{e:?}");
    }
    for id in ["lax-a", "lax-b"] {
        assert_eq!(factory.account(id).counters().turns, 0);
        assert_eq!(factory.account(id).counters().sessions_started, 0);
    }
    // Unrestricted turns are unaffected.
    let r = hub.run_turn(spec(turn("wf-y", None, None))).unwrap();
    assert_eq!(r["status"], "completed", "{r}");
}

#[test]
fn malformed_restrictions_are_rejected_before_routing() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub) = hub(dir.path(), &["strict"]);
    let e = hub
        .run_turn(spec(turn("wf", Some(&["read"]), Some(0))))
        .unwrap_err();
    assert_eq!(reason(&e), Some("provider_turn.invalid_turn_budget"));
    let long = "x".repeat(129);
    for bad in [vec![""], vec!["Bash(rm -rf /)"], vec![long.as_str()]] {
        let e = hub
            .run_turn(spec(turn("wf", Some(&bad), Some(2))))
            .unwrap_err();
        assert_eq!(reason(&e), Some("provider_turn.invalid_tool_allowlist"));
    }
    let many: Vec<&str> = vec!["read"; 65];
    let e = hub
        .run_turn(spec(turn("wf", Some(&many), Some(2))))
        .unwrap_err();
    assert_eq!(reason(&e), Some("provider_turn.invalid_tool_allowlist"));
    assert_eq!(factory.account("strict").counters().turns, 0);
}

#[test]
fn scripted_interactive_turns_enforce_the_allowlist_and_turn_budget() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub) = hub(dir.path(), &["strict"]);
    let acct = factory.account("strict");
    let exec = || {
        TurnExecutionContext::new(Arc::new(CollectingSink::new())).with_approvals(Arc::new(
            FnApprovals(|_: &ApprovalRequest| ApprovalDecision::AllowOnce),
        ))
    };
    let tool_turn = |tool: &str| InteractiveTurn {
        text_before: "a".into(),
        approval_tool: Some(tool.into()),
        wait_for_steer: false,
        text_after: "b".into(),
    };

    // A tool outside the allowlist is denied by the driver even though the operator allows all.
    acct.next_interactive_turn(tool_turn("Bash"));
    let r = hub
        .run_turn_streaming(spec(turn("wf-1", Some(&["read"]), Some(3))), &exec())
        .unwrap();
    assert_eq!(r["status"], "completed", "{r}");
    assert!(!acct.decisions()[0].is_allow());

    // An allowlisted tool goes to the operator.
    acct.next_interactive_turn(tool_turn("read"));
    hub.run_turn_streaming(spec(turn("wf-2", Some(&["read"]), Some(3))), &exec())
        .unwrap();
    assert_eq!(acct.decisions()[1], ApprovalDecision::AllowOnce);

    // A tool call plus an answer needs two model turns: a budget of one stops the turn.
    acct.next_interactive_turn(tool_turn("read"));
    let r = hub
        .run_turn_streaming(spec(turn("wf-3", Some(&["read"]), Some(1))), &exec())
        .unwrap();
    assert_eq!(r["status"], "failed", "{r}");
    assert_eq!(acct.decisions().len(), 2, "no tool ran past the budget");
}

#[test]
fn legacy_subscription_policy_loads_and_is_removed_on_save() {
    let dir = tempfile::tempdir().unwrap();
    let (_, initial) = hub(dir.path(), &["first", "second"]);
    drop(initial);
    let root = dir.path().join("providers");
    let path = root.join("state.json");
    let mut saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    for legacy in [true, false] {
        saved["chains"]["chains"]["brain"]["policy"]["allow_same_vendor_rotation"] = json!(legacy);
        std::fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();
        let mut config = HubConfig::new(root.clone());
        config.factory = ScriptedFactory::new();
        let reopened = ProviderHub::open(
            config,
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap();
        let r = reopened
            .run_turn(spec(turn("wf-migrate", None, None)))
            .unwrap();
        assert_eq!(r["selected"]["instance_id"], "first");
        let rewritten = std::fs::read_to_string(&path).unwrap();
        assert!(!rewritten.contains("allow_same_vendor_rotation"));
    }
}

#[test]
fn default_chain_and_review_authors_fail_closed_with_restrictions_unenforced() {
    let dir = tempfile::tempdir().unwrap();
    let factory = ScriptedFactory::new();
    let sink: EventSink = Arc::new(|_| {});
    let hub = Arc::new(
        ProviderHub::open(
            HubConfig {
                providers_dir: dir.path().join("providers"),
                factory: factory.clone(),
                clock: Arc::new(SystemClock),
                ambient: AmbientEnv::Fixed(vec![
                    ("PATH".into(), "/usr/bin:/bin".into()),
                    (
                        "CODEX_HOME".into(),
                        dir.path().join("codex-home").display().to_string(),
                    ),
                ]),
                default_mcp_servers: Vec::new(),
            },
            sink,
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );

    // Only a non-enforcing account signed in, with no custom chain (uses default automatic chain).
    hub.register(spec(json!({
        "instance_id": "codex-only", "driver": "codex", "account": "codex-only",
        "account_home": "isolated", "models": ["m"]
    })))
    .unwrap();
    factory
        .account("codex-only")
        .set_enforces_restrictions(false);

    let err = hub
        .run_turn(spec(json!({
            "workflow_id": "wf-default-chain",
            "role": "planner",
            "task": "t",
            "input": "plan",
            "allowed_tools": ["Read"],
            "max_turns": 3
        })))
        .unwrap_err();
    assert_eq!(reason(&err), Some(RESTRICTIONS_UNENFORCED), "{err:?}");
    assert_eq!(factory.account("codex-only").counters().turns, 0);

    // Add an enforcing Claude account: implementer runs on Claude, but on review
    // (`review_authors = ["claude-1"]`) only non-enforcing Codex remains, so the gate must
    // still fail closed with `RESTRICTIONS_UNENFORCED`.
    hub.register(spec(json!({
        "instance_id": "claude-1", "driver": "claude", "account": "claude-1",
        "account_home": "isolated", "models": ["m"]
    })))
    .unwrap();

    let ok = hub
        .run_turn(spec(json!({
            "workflow_id": "wf-review-gate",
            "role": "implementer",
            "task": "t",
            "input": "implement",
            "allowed_tools": ["Read"],
            "max_turns": 3
        })))
        .unwrap();
    assert_eq!(ok["status"], "completed", "{ok}");
    assert_eq!(ok["selected"]["instance_id"], "claude-1", "{ok}");

    let err = hub
        .run_turn(spec(json!({
            "workflow_id": "wf-review-gate",
            "role": "reviewer",
            "task": "t",
            "input": "review",
            "review_authors": ["claude-1"],
            "allowed_tools": ["Read"],
            "max_turns": 2
        })))
        .unwrap_err();
    assert_eq!(reason(&err), Some(RESTRICTIONS_UNENFORCED), "{err:?}");
    assert_eq!(factory.account("codex-only").counters().turns, 0);

    // When no second reviewer exists at all, report `workflow.review.no_second_account`, not
    // `restrictions_unenforced`.
    hub.remove("codex-only", None).unwrap();
    let err = hub
        .run_turn(spec(json!({
            "workflow_id": "wf-single-reviewer",
            "role": "reviewer",
            "task": "t",
            "input": "review",
            "review_authors": ["claude-1"],
            "allowed_tools": ["Read"],
            "max_turns": 2
        })))
        .unwrap_err();
    assert_eq!(
        reason(&err),
        Some("workflow.review.no_second_account"),
        "{err:?}"
    );
}
