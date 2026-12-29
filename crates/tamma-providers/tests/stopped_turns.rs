//! Only Tamma's own stop makes a turn `cancelled`: a tool that ends its turn as cancelled on
//! its own is a failed turn, both straight from the hub and through the turn registry.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use serde_json::{json, Value};
use tamma_providers::clock::SystemClock;
use tamma_providers::driver::{
    CollectingSink, ErrorKind, ProviderError, TurnControl, TurnExecutionContext,
};
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::turns::ActiveTurnRegistry;
use tamma_providers::{AmbientEnv, HubConfig, ProviderHub};

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

fn rig() -> (tempfile::TempDir, Arc<ScriptedFactory>, Arc<ProviderHub>) {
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
    hub.set_chain(spec(json!({"chain": {
        "id": "coding", "scope": {"role": "coder"},
        "entries": [{"instance_id": "a", "model": "m"}],
    }})))
    .unwrap();
    (dir, factory, hub)
}

fn turn() -> tamma_providers::hub::TurnSpec {
    spec(json!({"workflow_id": "wf-1", "role": "coder", "input": "work"}))
}

fn error_kind(v: &Value) -> &str {
    v["error"]["kind"].as_str().unwrap_or_default()
}

/// Tamma's stop, in either result shape.
fn cancelled(v: &Value) -> bool {
    v["status"] == "cancelled" || error_kind(v) == "cancelled"
}

fn tool_cancelled_on_its_own() -> ProviderError {
    ProviderError::new(
        ErrorKind::Cancelled,
        "the tool reported the turn as cancelled",
    )
}

#[test]
fn a_tool_that_cancels_its_own_turn_fails_it_through_the_hub() {
    let (_dir, factory, hub) = rig();
    factory
        .account("a")
        .fail_next_turn(tool_cancelled_on_its_own());
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
    let v = hub.run_turn_streaming(turn(), &exec).unwrap();
    assert_eq!(v["status"], "failed", "{v}");
    assert!(!cancelled(&v), "{v}");
}

#[test]
fn a_tool_that_cancels_its_own_turn_fails_it_through_the_registry() {
    let (_dir, factory, hub) = rig();
    factory
        .account("a")
        .fail_next_turn(tool_cancelled_on_its_own());
    let turns = ActiveTurnRegistry::new(Arc::new(|_| {}));
    let v = turns.run_owned(&hub, turn(), None, None).unwrap();
    assert_eq!(v["status"], "failed", "{v}");
    assert!(!cancelled(&v), "{v}");
}

#[test]
fn a_turn_tamma_stopped_stays_cancelled_through_the_hub_and_the_registry() {
    let (_dir, _factory, hub) = rig();
    let stopped = || {
        let control = TurnControl::new();
        control.cancel();
        TurnExecutionContext::new(Arc::new(CollectingSink::new())).with_control(control)
    };
    let v = hub.run_turn_streaming(turn(), &stopped()).unwrap();
    assert!(cancelled(&v), "{v}");

    let turns = ActiveTurnRegistry::new(Arc::new(|_| {}));
    let v = turns
        .run_owned(&hub, turn(), None, Some(Arc::new(stopped())))
        .unwrap();
    assert!(cancelled(&v), "{v}");
}

/// A cancel that looked for the turn before it was registered found nothing to stop: the turn
/// asks its caller once it is registered (with no registry lock held, so the caller may read
/// the registry), and stops before it starts instead of running to its time limit.
#[test]
fn a_turn_whose_caller_was_cancelled_as_it_registered_stops_before_it_starts() {
    let (_dir, factory, hub) = rig();
    factory
        .account("a")
        .next_interactive_turn(tamma_providers::drivers::InteractiveTurn {
            wait_for_steer: true,
            ..Default::default()
        });
    let turns = ActiveTurnRegistry::new(Arc::new(|_| {}));
    // The cancel lands before the turn exists.
    turns.cancel_sub_thread("wf-1", "wf-1:coding");
    let registered = std::sync::atomic::AtomicBool::new(false);
    let started = std::time::Instant::now();
    let v = turns
        .run_owned_unless(&hub, turn(), Some("wf-1:coding"), None, &|| {
            let live = turns.list()["turns"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["workflow_id"] == "wf-1" && t["status"] == "running");
            registered.store(live, std::sync::atomic::Ordering::SeqCst);
            true
        })
        .unwrap();
    assert!(registered.load(std::sync::atomic::Ordering::SeqCst));
    assert!(cancelled(&v), "{v}");
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    // The turn is recorded as stopped, and nothing reached the provider.
    let listed = turns.list();
    let turn = listed["turns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["workflow_id"] == "wf-1")
        .cloned()
        .unwrap();
    assert_eq!(turn["status"], "cancelled", "{listed}");
    assert_eq!(factory.account("a").counters().turns, 0);
    assert!(factory.account("a").requests().is_empty());
}

#[test]
fn cancel_thread_turns_cancels_busy_orc_and_sub_thread_turns() {
    let (_dir, factory, hub) = rig();
    for _ in 0..2 {
        factory
            .account("a")
            .next_interactive_turn(tamma_providers::drivers::InteractiveTurn {
                wait_for_steer: true,
                ..Default::default()
            });
    }
    let turns = Arc::new(ActiveTurnRegistry::new(Arc::new(|_| {})));

    let busy_spec: tamma_providers::hub::TurnSpec = spec(json!({
        "workflow_id": "orc-proj-1:msg-42",
        "project_id": "proj-1",
        "role": "coder",
        "input": "busy chat",
    }));
    let sub_spec: tamma_providers::hub::TurnSpec = spec(json!({
        "workflow_id": "wf-other",
        "project_id": "proj-1",
        "role": "coder",
        "input": "sub thread",
    }));

    let t1 = turns.clone();
    let h1 = hub.clone();
    let j1 = std::thread::spawn(move || t1.run_owned(&h1, busy_spec, None, None));

    let t2 = turns.clone();
    let h2 = hub.clone();
    let j2 = std::thread::spawn(move || t2.run_owned(&h2, sub_spec, Some("thr-99"), None));

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let count = turns.list()["turns"]
            .as_array()
            .map(|a| a.iter().filter(|t| t["status"] == "running").count())
            .unwrap_or(0);
        if count >= 2 {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "turns did not start");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    // Interrupting a sub-thread (`include_project_orc = false`) cancels ONLY that sub-thread,
    // leaving the project's independent orchestrator chat turn running.
    let sub_only = turns.cancel_thread_turns("proj-1", "thr-99", false);
    assert_eq!(sub_only, 1);

    let r2 = j2.join().unwrap().unwrap();
    assert!(cancelled(&r2), "{r2}");

    // Interrupting the root thread (`include_project_orc = true`) cancels the busy orc chat turn.
    let root_cancel = turns.cancel_thread_turns("proj-1", "root-1", true);
    assert_eq!(root_cancel, 1);

    let r1 = j1.join().unwrap().unwrap();
    assert!(cancelled(&r1), "{r1}");
}
