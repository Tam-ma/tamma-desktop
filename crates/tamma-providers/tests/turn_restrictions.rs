//! Wave 14D: `allowed_tools` / `max_turns` are hard restrictions. The hub routes a restricted
//! turn only to accounts whose driver genuinely enforces it, plumbs the restrictions into the
//! `TurnRequest`, and fails closed (`provider_turn.restrictions_unenforced`) when no account
//! can — never running a restricted turn unrestricted.
#![allow(clippy::disallowed_types)]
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
                secrets: None,
                env_secrets: std::sync::Arc::new(tamma_providers::env_secrets::NoKeychain),
                sign_in_keychain: std::sync::Arc::new(tamma_providers::sign_ins::NoKeychainItems),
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
fn turns_without_a_saved_ranking_ask_and_never_run() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub) = hub(dir.path(), &["only"]);
    // Only the implementer has a ranking: a Chat turn is refused, never routed for the person.
    let request = json!({"workflow_id":"fresh","input":"hello"});
    let error = hub.run_turn(spec(request.clone())).unwrap_err();
    let data = error.data.clone().unwrap();
    assert_eq!(
        data["code"],
        tamma_providers::roles::NEEDS_RANKING,
        "{data}"
    );
    assert_eq!(data["roles"], json!(["orchestrator"]), "{data}");
    assert!(
        error.message.contains("Settings → AI accounts → Roles"),
        "{error:?}"
    );
    assert_eq!(factory.account("only").counters().turns, 0);

    // With a ranking, the turn runs on the ranked account.
    hub.set_chain(spec(json!({"chain": {
        "id": "desktop-orchestrator", "scope": {"role": "orchestrator"},
        "entries": [{"instance_id": "only", "model": "m"}]
    }})))
    .unwrap();
    let result = hub.run_turn(spec(request)).unwrap();
    assert_eq!(result["status"], "completed");
    assert_eq!(result["selected"]["instance_id"], "only");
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
    for (tools, max) in [(Some(&["read"][..]), Some(3)), (Some(&[][..]), None)] {
        let e = hub.run_turn(spec(turn("wf-x", tools, max))).unwrap_err();
        assert_eq!(reason(&e), Some(RESTRICTIONS_UNENFORCED), "{e:?}");
    }
    for id in ["lax-a", "lax-b"] {
        assert_eq!(factory.account(id).counters().turns, 0);
        assert_eq!(factory.account(id).counters().sessions_started, 0);
    }
    // `max_turns` alone never excludes an account (drivers without a native turn cap run with no limit).
    let r = hub
        .run_turn(spec(turn("wf-max-only", None, Some(1))))
        .unwrap();
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["selected"]["instance_id"], "lax-a", "{r}");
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
        ..Default::default()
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
fn default_chain_fails_closed_and_reviews_stay_on_enforcing_accounts() {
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
                    ("HOME".into(), dir.path().join("home").display().to_string()),
                    (
                        "USERPROFILE".into(),
                        dir.path().join("home").display().to_string(),
                    ),
                ]),
                default_mcp_servers: Vec::new(),
                secrets: None,
                env_secrets: std::sync::Arc::new(tamma_providers::env_secrets::NoKeychain),
                sign_in_keychain: std::sync::Arc::new(tamma_providers::sign_ins::NoKeychainItems),
            },
            sink,
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );

    // Only a non-enforcing account signed in and ranked for every kind of work.
    hub.register(spec(json!({
        "instance_id": "codex-only", "driver": "codex", "account": "codex-only",
        "account_home": "isolated", "models": ["m"]
    })))
    .unwrap();
    let rank = |ids: &[&str]| {
        let entries: Vec<Value> = ids
            .iter()
            .map(|id| json!({"instance_id": id, "model": "m"}))
            .collect();
        let roles: Vec<Value> = tamma_providers::roles::CanonicalRole::ALL
            .iter()
            .map(|r| json!({"role": r.as_str(), "entries": entries}))
            .collect();
        hub.set_roles(spec(json!({"roles": roles}))).unwrap();
    };
    rank(&["codex-only"]);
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

    // Add an enforcing Claude account: implementer runs on Claude. On review
    // (`review_authors = ["claude-1"]`) the non-enforcing Codex account is never used: the
    // review stays on the enforcing Claude account (another model or a fresh session).
    hub.register(spec(json!({
        "instance_id": "claude-1", "driver": "claude", "account": "claude-1",
        "account_home": "isolated", "models": ["m"]
    })))
    .unwrap();
    rank(&["codex-only", "claude-1"]);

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

    let review = hub
        .run_turn(spec(json!({
            "workflow_id": "wf-review-gate",
            "role": "reviewer",
            "task": "t",
            "input": "review",
            "review_authors": ["claude-1"],
            "allowed_tools": ["Read"],
            "max_turns": 2
        })))
        .unwrap();
    assert_eq!(review["status"], "completed", "{review}");
    assert_eq!(review["selected"]["instance_id"], "claude-1", "{review}");
    assert_ne!(
        review["reviewer_independence"], "cross_provider",
        "{review}"
    );
    assert_eq!(factory.account("codex-only").counters().turns, 0);

    // With only the author's account left, the review still runs (never blocks).
    hub.remove("codex-only", None).unwrap();
    let single = hub
        .run_turn(spec(json!({
            "workflow_id": "wf-single-reviewer",
            "role": "reviewer",
            "task": "t",
            "input": "review",
            "review_authors": ["claude-1"],
            "allowed_tools": ["Read"],
            "max_turns": 2
        })))
        .unwrap();
    assert_eq!(single["status"], "completed", "{single}");
}

#[test]
fn restricted_turn_skipping_chosen_account_emits_restrictions_skipped_event() {
    use std::sync::Mutex;
    use tamma_providers::events as ev;

    let dir = tempfile::tempdir().unwrap();
    let factory = ScriptedFactory::new();
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let sink_rec = Arc::clone(&recorded);
    let sink: EventSink = Arc::new(move |e| {
        sink_rec.lock().unwrap().push(e);
    });
    let hub = Arc::new(
        ProviderHub::open(
            HubConfig {
                providers_dir: dir.path().join("providers"),
                factory: factory.clone(),
                clock: Arc::new(SystemClock),
                ambient: AmbientEnv::Fixed(vec![
                    ("PATH".into(), "/usr/bin:/bin".into()),
                    ("HOME".into(), dir.path().join("home").display().to_string()),
                    (
                        "USERPROFILE".into(),
                        dir.path().join("home").display().to_string(),
                    ),
                ]),
                default_mcp_servers: Vec::new(),
                secrets: None,
                env_secrets: Arc::new(tamma_providers::env_secrets::NoKeychain),
                sign_in_keychain: Arc::new(tamma_providers::sign_ins::NoKeychainItems),
            },
            sink,
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    for (id, driver, model) in [
        ("codex-chosen", "codex", "gpt-6.2-astra"),
        ("claude-fallback", "claude", "opus"),
    ] {
        hub.register(spec(json!({
            "instance_id": id,
            "driver": driver,
            "account": id,
            "account_home": "isolated",
            "models": [model],
        })))
        .unwrap();
    }
    factory
        .account("codex-chosen")
        .set_enforces_restrictions(false);
    hub.set_chain(spec(json!({
        "chain": {
            "id": "desktop-planner",
            "scope": { "role": "planner" },
            "entries": [
                { "instance_id": "codex-chosen", "model": "gpt-6.2-astra" },
                { "instance_id": "claude-fallback", "model": "opus" },
            ]
        }
    })))
    .unwrap();

    let res = hub
        .run_turn(spec(json!({
            "workflow_id": "wf-skip-event",
            "role": "planner",
            "task": "tamma-ai planner step 1",
            "input": "plan it",
            "allowed_tools": ["Read"],
            "max_turns": 4,
        })))
        .unwrap();
    assert_eq!(res["status"], "completed", "{res}");
    assert_eq!(res["selected"]["instance_id"], "claude-fallback", "{res}");

    let events = recorded.lock().unwrap();
    let skipped = events
        .iter()
        .find(|e| e.event_type == ev::RESTRICTIONS_SKIPPED)
        .expect("PROVIDER_FAILOVER.RESTRICTIONS.SKIPPED event must be emitted");
    assert_eq!(skipped.payload["fromAccountId"], "codex-chosen");
    assert_eq!(skipped.payload["fromModel"], "gpt-6.2-astra");
    assert_eq!(skipped.payload["toAccountId"], "claude-fallback");
    assert_eq!(skipped.payload["toModel"], "opus");
    assert_eq!(skipped.payload["role"], "architect");
    assert_eq!(skipped.payload["reason"], "restrictions_unenforced");
    assert!(
        skipped.payload.get("task").is_none(),
        "RESTRICTIONS.SKIPPED must carry closed metadata only, never free-form task text: {}",
        skipped.payload
    );
}

#[test]
fn existing_route_switching_for_restrictions_emits_restrictions_skipped_event() {
    use std::sync::Mutex;
    use tamma_providers::events as ev;

    let dir = tempfile::tempdir().unwrap();
    let factory = ScriptedFactory::new();
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let sink_rec = Arc::clone(&recorded);
    let sink: EventSink = Arc::new(move |e| {
        sink_rec.lock().unwrap().push(e);
    });
    let hub = Arc::new(
        ProviderHub::open(
            HubConfig {
                providers_dir: dir.path().join("providers"),
                factory: factory.clone(),
                clock: Arc::new(SystemClock),
                ambient: AmbientEnv::Fixed(vec![
                    ("PATH".into(), "/usr/bin:/bin".into()),
                    ("HOME".into(), dir.path().join("home").display().to_string()),
                    (
                        "USERPROFILE".into(),
                        dir.path().join("home").display().to_string(),
                    ),
                ]),
                default_mcp_servers: Vec::new(),
                secrets: None,
                env_secrets: Arc::new(tamma_providers::env_secrets::NoKeychain),
                sign_in_keychain: Arc::new(tamma_providers::sign_ins::NoKeychainItems),
            },
            sink,
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    for (id, driver, model) in [
        ("codex-chosen", "codex", "gpt-6.2-astra"),
        ("claude-fallback", "claude", "opus"),
    ] {
        hub.register(spec(json!({
            "instance_id": id,
            "driver": driver,
            "account": id,
            "account_home": "isolated",
            "models": [model],
        })))
        .unwrap();
    }
    factory
        .account("codex-chosen")
        .set_enforces_restrictions(false);
    hub.set_chain(spec(json!({
        "chain": {
            "id": "desktop-planner",
            "scope": { "role": "planner" },
            "entries": [
                { "instance_id": "codex-chosen", "model": "gpt-6.2-astra" },
                { "instance_id": "claude-fallback", "model": "opus" },
            ]
        }
    })))
    .unwrap();

    // First turn is unrestricted: establishes an existing workflow route on `codex-chosen`.
    let first = hub
        .run_turn(spec(json!({
            "workflow_id": "wf-existing-route",
            "role": "planner",
            "input": "unrestricted warmup",
        })))
        .unwrap();
    assert_eq!(first["status"], "completed", "{first}");
    assert_eq!(first["selected"]["instance_id"], "codex-chosen", "{first}");
    recorded.lock().unwrap().clear();

    // Second turn on the same workflow requires restrictions and carries sensitive prompt text
    // with no explicit `task` field: the existing route switches from codex to claude and must
    // emit RESTRICTIONS.SKIPPED with closed metadata only (and not a false error failover).
    let second = hub
        .run_turn(spec(json!({
            "workflow_id": "wf-existing-route",
            "role": "planner",
            "input": "private prompt details that must stay out of closed metadata",
            "allowed_tools": ["Read"],
            "max_turns": 4,
        })))
        .unwrap();
    assert_eq!(second["status"], "completed", "{second}");
    assert_eq!(
        second["selected"]["instance_id"], "claude-fallback",
        "{second}"
    );

    let events = recorded.lock().unwrap();
    let skipped = events
        .iter()
        .find(|e| e.event_type == ev::RESTRICTIONS_SKIPPED)
        .expect("switching an existing route for restrictions must emit RESTRICTIONS.SKIPPED");
    assert_eq!(skipped.payload["fromAccountId"], "codex-chosen");
    assert_eq!(skipped.payload["fromModel"], "gpt-6.2-astra");
    assert_eq!(skipped.payload["toAccountId"], "claude-fallback");
    assert_eq!(skipped.payload["toModel"], "opus");
    assert_eq!(skipped.payload["role"], "architect");
    assert_eq!(skipped.payload["reason"], "restrictions_unenforced");
    assert!(
        skipped.payload.get("task").is_none(),
        "payload must omit task text: {}",
        skipped.payload
    );
    assert!(
        !skipped
            .payload
            .to_string()
            .contains("private prompt details"),
        "payload must not leak prompt text: {}",
        skipped.payload
    );
    assert!(
        !events
            .iter()
            .any(|e| e.event_type == ev::FAILOVER_SWITCHED && e.payload["reason"] == "error"),
        "a restrictions-only switch must not emit a misleading error failover: {events:?}"
    );
}
