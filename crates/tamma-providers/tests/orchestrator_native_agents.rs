//! The Orchestrator's own turn never holds a sub-agent: a native sub-agent (Claude's `Task` /
//! `Agent`, Codex's collab agents) is refused there, and the request tells the harness so.
//! Sub-agents run on their own threads, which the Orchestrator starts with its tools. A second
//! turn on a busy route is refused with a reason a caller can act on (`route_busy`).
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{mpsc, Arc};
use std::time::Duration;

use serde_json::{json, Value};
use tamma_providers::clock::SystemClock;
use tamma_providers::driver::ApprovalDecision;
use tamma_providers::drivers::{InteractiveTurn, ScriptedFactory};
use tamma_providers::hub::ROUTE_BUSY;
use tamma_providers::tool_actions::ToolSet;
use tamma_providers::turns::{ActiveTurnRegistry, NATIVE_AGENT_REFUSAL};
use tamma_providers::{AmbientEnv, HubConfig, ProviderHub};

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

fn hub(dir: &std::path::Path) -> (Arc<ScriptedFactory>, Arc<ProviderHub>) {
    let factory = ScriptedFactory::new();
    let mut config = HubConfig::new(dir.join("providers"));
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
        "instance_id": "a", "driver": "claude", "account": "a", "account_home": "isolated",
        "models": ["m"],
    })))
    .unwrap();
    for role in ["orchestrator", "planner"] {
        hub.set_chain(spec(json!({"chain": {
            "id": role, "scope": {"role": role}, "entries": [{"instance_id": "a", "model": "m"}],
        }})))
        .unwrap();
    }
    (factory, hub)
}

fn turn(workflow_id: &str, role: &str) -> tamma_providers::hub::TurnSpec {
    spec(json!({"workflow_id": workflow_id, "role": role, "task": "t", "input": "go"}))
}

#[test]
fn an_orchestrator_turn_refuses_a_native_sub_agent_and_says_where_sub_agents_run() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub) = hub(dir.path());
    let turns = ActiveTurnRegistry::new(Arc::new(|_| {}));
    for tool in ["Task", "Agent"] {
        factory.account("a").next_interactive_turn(InteractiveTurn {
            approval_tool: Some(tool.into()),
            approval_input: Some(json!({"prompt": "look around the repository"})),
            tool_set: Some(ToolSet::Claude),
            text_after: "done".into(),
            ..Default::default()
        });
        let out = turns
            .run_owned(&hub, turn("orc-shop", "orchestrator"), None, None)
            .unwrap();
        assert_eq!(out["status"], "completed", "{out}");
    }
    let decisions = factory.account("a").decisions();
    assert_eq!(
        decisions,
        vec![ApprovalDecision::deny(NATIVE_AGENT_REFUSAL); 2],
        "{decisions:?}"
    );
    assert!(NATIVE_AGENT_REFUSAL.contains("background_agent"));
}

#[test]
fn an_orchestrator_turn_tells_the_harness_to_start_no_native_sub_agents() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub) = hub(dir.path());
    hub.run_turn(turn("orc-shop", "orchestrator")).unwrap();
    hub.run_turn(turn("wf-1", "planner")).unwrap();
    let flags: Vec<(String, bool)> = factory
        .account("a")
        .requests()
        .into_iter()
        .map(|r| (r.workflow_id, r.no_native_agents))
        .collect();
    assert_eq!(
        flags,
        [("orc-shop".to_owned(), true), ("wf-1".to_owned(), false)]
    );
}

#[test]
fn a_workflow_stage_turn_uses_only_tammas_mcp_servers_and_the_persons_chat_keeps_theirs() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub) = hub(dir.path());
    hub.run_turn(turn("orc-shop", "orchestrator")).unwrap();
    hub.run_turn(turn("wf-1", "planner")).unwrap();
    let flags: Vec<(String, bool)> = factory
        .account("a")
        .requests()
        .into_iter()
        .map(|r| (r.workflow_id, r.own_mcp_only))
        .collect();
    assert_eq!(
        flags,
        [("orc-shop".to_owned(), false), ("wf-1".to_owned(), true)]
    );
}

#[test]
fn a_second_turn_on_a_busy_route_is_refused_as_route_busy() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub) = hub(dir.path());
    let turns = ActiveTurnRegistry::new(Arc::new(|_| {}));
    let (started_tx, started) = mpsc::channel();
    let (release, release_rx) = mpsc::channel::<()>();
    factory.account("a").during_next_turn(move || {
        started_tx.send(()).unwrap();
        let _ = release_rx.recv();
    });
    std::thread::scope(|s| {
        let first = s.spawn(|| turns.run_owned(&hub, turn("orc-shop", "orchestrator"), None, None));
        started.recv_timeout(Duration::from_secs(30)).unwrap();
        let registry = turns.run_owned(&hub, turn("orc-shop", "orchestrator"), None, None);
        // The hub's own guard says the same when a turn reaches it while one is live.
        let guard = hub.run_turn(turn("orc-shop", "orchestrator"));
        // Released before any assertion, so a failure never leaves the first turn waiting.
        release.send(()).unwrap();
        first.join().unwrap().unwrap();
        for busy in [registry.unwrap_err(), guard.unwrap_err()] {
            assert_eq!(
                busy.data.as_ref().and_then(|d| d["reason"].as_str()),
                Some(ROUTE_BUSY),
                "{busy:?}"
            );
        }
    });
}
