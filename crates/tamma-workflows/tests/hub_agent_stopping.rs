//! Once Tamma is stopping, every provider-backed turn (document stages and coding steps)
//! ends as "Tamma is stopping", never as a failed or retryable turn, and a tool that ends its
//! own turn as cancelled is a failed turn, not Tamma's stop.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use serde_json::{json, Value};
use tamma_providers::clock::SystemClock;
use tamma_providers::driver::{ErrorKind, ProviderError};
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::turns::ActiveTurnRegistry;
use tamma_providers::{AmbientEnv, HubConfig, ProviderHub};
use tamma_workflows::devruns::stages::{DevAgent, DevTurn};
use tamma_workflows::devruns::Kind;
use tamma_workflows::documents::DocumentTypeKey as K;
use tamma_workflows::ports::{
    Agent, AgentRequest, HubAgent, PortError, DAEMON_STOPPING, TURN_CANCELLED,
};

struct Rig {
    _dir: tempfile::TempDir,
    factory: Arc<ScriptedFactory>,
    turns: Arc<ActiveTurnRegistry>,
    agent: HubAgent,
}

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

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
    for role in ["implementer", "planner"] {
        hub.set_chain(spec(json!({"chain": {
            "id": role, "scope": {"role": role},
            "entries": [{"instance_id": "a", "model": "m"}],
        }})))
        .unwrap();
    }
    let turns = Arc::new(ActiveTurnRegistry::new(Arc::new(|_| {})));
    Rig {
        _dir: dir,
        agent: HubAgent::new(hub, turns.clone()),
        factory,
        turns,
    }
}

fn dev_turn() -> DevTurn {
    DevTurn {
        work_stage: None,
        op_id: "op-1".into(),
        workflow_id: "wf-1".into(),
        project_id: "proj".into(),
        cwd: None,
        kind: Kind::Coding,
        stage: "red".into(),
        role: "developer".into(),
        action: "red".into(),
        routing_role: "implementer".into(),
        prompt: "Write the failing tests.".into(),
        approval_policy: Default::default(),
    }
}

fn request() -> AgentRequest {
    AgentRequest {
        approval_policy: Default::default(),
        cwd: None,
        review_authors: Vec::new(),
        review_author_models: Vec::new(),
        sub_thread_id: "wf-1:plan".into(),
        op_id: "plan-op".into(),
        workflow_id: "wf-1".into(),
        project_id: "proj".into(),
        issue_id: "issue".into(),
        role: "planner".into(),
        action: "plan".into(),
        document_type: K::Plan,
        brief: "Plan the work.".into(),
        inputs: Vec::new(),
        previous: None,
        violations: Vec::new(),
        review_notes: Vec::new(),
        subject: None,
        attempt: 0,
        round: 0,
        role_prompt: None,
        may_ask_person: true,
        env_facts: None,
    }
}

fn assert_stopping(e: &PortError) {
    assert_eq!(e.reason.as_deref(), Some(DAEMON_STOPPING), "{e:?}");
    assert!(!e.retryable, "{e:?}");
}

#[test]
fn a_coding_step_after_the_shutdown_began_ends_as_tamma_stopping() {
    let r = rig();
    assert!(!r.agent.is_stopping());
    r.turns.cancel_all();
    assert!(r.agent.is_stopping());
    assert_stopping(&r.agent.turn(&dev_turn()).unwrap_err());
    assert_eq!(r.factory.account("a").counters().turns, 0);
}

#[test]
fn a_document_stage_after_the_shutdown_began_ends_as_tamma_stopping() {
    let r = rig();
    r.turns.cancel_all();
    assert_stopping(&r.agent.run(&request()).unwrap_err());
    assert_eq!(r.factory.account("a").counters().turns, 0);
}

#[test]
fn a_tool_that_cancels_its_own_coding_turn_is_a_failed_turn() {
    let r = rig();
    r.factory.account("a").fail_next_turn(ProviderError::new(
        ErrorKind::Cancelled,
        "the tool reported the turn as cancelled",
    ));
    let e = r.agent.turn(&dev_turn()).unwrap_err();
    assert_ne!(e.reason.as_deref(), Some(TURN_CANCELLED), "{e:?}");
    assert_ne!(e.reason.as_deref(), Some(DAEMON_STOPPING), "{e:?}");
}
