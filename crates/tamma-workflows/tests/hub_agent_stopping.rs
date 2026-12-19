//! Once Tamma is stopping, every provider-backed turn (document stages and coding steps)
//! ends as "Tamma is stopping", never as a failed or retryable turn, and a tool that ends its
//! own turn as cancelled is a failed turn, not Tamma's stop.
#![allow(clippy::disallowed_types)]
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
    Agent, AgentRequest, HubAgent, ImplementRequest, Implementer, PortError, DAEMON_STOPPING,
    TURN_CANCELLED,
};

struct Rig {
    _dir: tempfile::TempDir,
    factory: Arc<ScriptedFactory>,
    hub: Arc<ProviderHub>,
    turns: Arc<ActiveTurnRegistry>,
    agent: HubAgent,
}

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

fn rig() -> Rig {
    rig_with_sink(tamma_providers::events::null_sink())
}

fn rig_with_sink(sink: tamma_providers::events::EventSink) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let factory = ScriptedFactory::new();
    let mut config = HubConfig::new(dir.path().join("providers"));
    config.factory = factory.clone();
    config.clock = Arc::new(SystemClock);
    config.ambient = AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]);
    let hub = Arc::new(
        ProviderHub::open(
            config,
            sink,
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    hub.register(spec(json!({
        "instance_id": "a", "driver": "claude", "account": "a@example.com",
        "account_home": "isolated", "display_name": "Tool", "models": ["m"],
    })))
    .unwrap();
    hub.register(spec(json!({
        "instance_id": "b", "driver": "codex", "models": ["m"],
    })))
    .unwrap();
    // Registering starts each account's model discovery on its own thread. Wait for both, so
    // what a turn may route to (an account's listed models, or its built-in catalog once
    // discovery finds no live one) does not depend on how fast the first turn ran.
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
    for role in ["implementer", "planner", "reviewer"] {
        hub.set_chain(spec(json!({"chain": {
            "id": role, "scope": {"role": role},
            "entries": [{"instance_id": "a", "model": "m"}, {"instance_id": "b", "model": "m"}],
        }})))
        .unwrap();
    }
    let turns = Arc::new(ActiveTurnRegistry::new(Arc::new(|_| {})));
    Rig {
        _dir: dir,
        agent: HubAgent::new(hub.clone(), turns.clone()),
        hub,
        factory,
        turns,
    }
}

fn dev_turn() -> DevTurn {
    DevTurn {
        work_stage: None,
        live_turn_id: None,
        op_id: "op-1".into(),
        workflow_id: "wf-1".into(),
        project_id: "proj".into(),
        cwd: None,
        kind: Kind::Coding,
        stage: "red".into(),
        role: "developer".into(),
        action: "red".into(),
        routing_role: "implementer".into(),
        brain_role: None,
        prompt: "Write the failing tests.".into(),
        approval_policy: Default::default(),
    }
}

fn request() -> AgentRequest {
    AgentRequest {
        stage_id: None,
        live_turn_id: None,
        approval_policy: Default::default(),
        cwd: None,
        review_authors: Vec::new(),
        review_author_models: Vec::new(),
        review_author_reported_models: Vec::new(),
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
    }
}

fn assert_stopping(e: &PortError) {
    assert_eq!(
        e.reason.as_deref(),
        Some(DAEMON_STOPPING),
        "reason {:?}",
        e.reason
    );
    assert!(!e.retryable, "reason {:?}", e.reason);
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
    assert_ne!(
        e.reason.as_deref(),
        Some(TURN_CANCELLED),
        "reason {:?}",
        e.reason
    );
    assert_ne!(
        e.reason.as_deref(),
        Some(DAEMON_STOPPING),
        "reason {:?}",
        e.reason
    );
}

fn choose_stage(r: &Rig, stage: &str, role: &str) {
    r.hub
        .switch_route(tamma_providers::hub::SwitchRouteSpec {
            workflow_id: "wf-1".into(),
            project_id: "proj".into(),
            role: role.into(),
            stage_id: Some(stage.into()),
            target_instance_id: Some("b".into()),
            target_model: None,
            next_fallback: false,
            allow_outside_fallback: false,
            authorized_kind: None,
            context: None,
        })
        .unwrap();
}

#[test]
fn an_investigation_charges_the_work_and_releases_only_its_own_route() {
    let (send, usage) = std::sync::mpsc::channel();
    let r = rig_with_sink(Arc::new(move |event| {
        if event.event_type == tamma_providers::events::TURN_USAGE_RECORDED {
            send.send(event.payload).unwrap();
        }
    }));
    let mut req = request();
    req.stage_id = Some("brief".into());
    r.agent.begin_drive(&req.workflow_id);
    r.agent.run(&req).unwrap();
    r.agent.end_drive("wf-1");

    req.workflow_id = "investigation-wf-1".into();
    req.sub_thread_id = "wf-1:investigation".into();
    req.stage_id = Some("investigation".into());
    req.document_type = K::Findings;
    req.action = "research-context".into();
    r.agent.begin_drive(&req.workflow_id);
    r.agent.run(&req).unwrap();
    let cost = usage
        .try_iter()
        .find(|e| e["agent_id"] == req.workflow_id)
        .unwrap();
    assert_eq!(cost["run_id"], "wf-1");
    let route = || r.hub.route_role(&req.workflow_id, "proj", "investigation");
    assert_eq!(route().as_deref(), Some("planner"));
    r.agent.end_drive(&req.workflow_id);
    assert_eq!(route(), None);
    assert_eq!(
        r.hub.route_role("wf-1", "proj", "brief").as_deref(),
        Some("planner")
    );
}

#[test]
fn a_diff_review_round_uses_the_switch_for_its_graph_stage() {
    let r = rig();
    choose_stage(&r, "diff_review", "reviewer");
    let mut req = request();
    req.stage_id = Some("diff_review".into());
    req.sub_thread_id = "wf-1:diff_review-r1".into();
    req.role = "reviewer".into();
    req.document_type = K::Review;
    req.review_authors.push("a".into());
    req.review_author_models.push("m".into());
    let output = r.agent.run(&req).unwrap();
    assert_eq!(output.provider_instance_id.as_deref(), Some("b"));
    let calls = r.factory.account("b").requests();
    // The switch carried no context and the review starts fresh: nothing to inject (#525).
    assert!(calls[0].handoff.is_none(), "{:?}", calls[0].handoff);
    assert_eq!(
        r.hub.route_role("wf-1", "proj", "diff_review").as_deref(),
        Some("reviewer")
    );
}

#[test]
fn the_legacy_implementation_port_uses_its_graph_stage_switch() {
    let r = rig();
    choose_stage(&r, "implement", "implementer");
    r.factory.account("b").next_turn(spec(json!({
        "output": r#"{"changed_files":[],"summary":"Implemented"}"#,
        "usage": {"input_tokens": 1, "output_tokens": 1}
    })));
    let req: ImplementRequest = spec(json!({
        "stage_id": "implement", "workflow_id": "wf-1", "project_id": "proj",
        "worktree_path": tamma_core::paths::canonicalize(r._dir.path()).unwrap(),
        "phase": "green", "plan": {}, "attempt": 0
    }));
    r.agent.implement(&req).unwrap();
    assert_eq!(r.factory.account("a").counters().turns, 0);
    assert_eq!(r.factory.account("b").counters().turns, 1);
    assert_eq!(
        r.hub.route_role("wf-1", "proj", "implement").as_deref(),
        Some("implementer")
    );
}

#[test]
fn a_requirements_turn_after_shutdown_uses_the_parked_step_code() {
    use tamma_workflows::ports::HubRequirements;
    use tamma_workflows::requirements::stages::{RequirementsModel, RequirementsTurn};

    let r = rig();
    let requirements = HubRequirements::new(r.hub.clone(), r.turns.clone());
    r.turns.cancel_all();
    let error = requirements
        .turn(&RequirementsTurn {
            op_id: "assess-1".into(),
            live_turn_id: None,
            workflow_id: "wf-1".into(),
            project_id: "proj".into(),
            cwd: None,
            approval_policy: Default::default(),
            stage: "assess".into(),
            action: "assess".into(),
            brain_role: None,
            prompt: "Assess the requirements.".into(),
        })
        .unwrap_err();
    assert_stopping(&error);
    assert_eq!(r.factory.account("a").counters().turns, 0);
    assert_eq!(r.factory.account("b").counters().turns, 0);
}

/// A review turn reports whether its reviewer ran on a model Tamma suggests, read from the
/// hub's turn result, so the review's title and run history can say so.
#[test]
fn a_review_turn_says_whether_its_model_is_one_tamma_suggests() {
    let r = rig();
    let mut req = request();
    req.sub_thread_id = "wf-1:plan:review:1".into();
    req.role = "reviewer".into();
    req.document_type = K::Review;
    req.review_authors.push("a".into());
    req.review_author_models.push("m".into());
    let output = r.agent.run(&req).unwrap();
    assert_eq!(output.provider_instance_id.as_deref(), Some("b"));
    assert_eq!(output.reviewer_model_listed, Some(false), "{output:?}");

    r.hub
        .set_chain(spec(json!({"chain": {
            "id": "reviewer", "scope": {"role": "reviewer"},
            "entries": [{"instance_id": "b", "model": "gpt-6.2-sol"}],
        }})))
        .unwrap();
    req.workflow_id = "wf-2".into();
    req.sub_thread_id = "wf-2:plan:review:1".into();
    let output = r.agent.run(&req).unwrap();
    assert_eq!(
        output.models.resolved.as_deref(),
        Some("gpt-6.2-sol"),
        "{output:?}"
    );
    // The scripted tool reports nothing: the model that ran is unknown, not the resolved one.
    assert_eq!(output.models.reported, None, "{output:?}");
    assert_eq!(output.reviewer_model_listed, Some(true), "{output:?}");
}
