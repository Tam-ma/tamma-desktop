//! A plan review whose first ranked reviewer fails (the upstream says the model is
//! unavailable) goes on with the next reviewer, through the workflow's own agent port; the
//! review fails only when no reviewer is left, and then says so.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use serde_json::{json, Value};
use tamma_providers::clock::SystemClock;
use tamma_providers::driver::{ErrorKind, ProviderError};
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::turns::ActiveTurnRegistry;
use tamma_providers::{AmbientEnv, HubConfig, ProviderHub};
use tamma_workflows::documents::DocumentTypeKey as K;
use tamma_workflows::ports::{Agent, AgentRequest, HubAgent};

const UNAVAILABLE: &str = "Upstream request failed: Model is unavailable.";

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

/// Claude Opus wrote the plan; the reviewers ranked are another company's model first, then
/// Claude Sonnet. (The benchmark ranked a local 7B model first; a review prompt and its reply no
/// longer fit one, so it is skipped before it is tried.)
fn rig(dir: &std::path::Path) -> (Arc<ScriptedFactory>, HubAgent) {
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
        "instance_id": "claude-msd", "driver": "claude", "account": "msd@example.com",
        "account_home": "isolated", "models": ["claude-opus-5-5"],
    })))
    .unwrap();
    hub.register(spec(json!({
        "instance_id": "codex", "driver": "codex", "models": ["gpt-6.2-sol"],
    })))
    .unwrap();
    hub.register(spec(json!({
        "instance_id": "claude", "driver": "claude", "account": "a@example.com",
        "account_home": "isolated", "models": ["sonnet"],
    })))
    .unwrap();
    hub.set_roles(spec(json!({"roles": [{"role": "reviewer", "entries": [
        {"instance_id": "codex", "model": "gpt-6.2-sol"},
        {"instance_id": "claude", "model": "sonnet"},
    ]}]})))
    .unwrap();
    let turns = Arc::new(ActiveTurnRegistry::new(Arc::new(|_| {})));
    (factory, HubAgent::new(hub, turns))
}

fn plan_review() -> AgentRequest {
    AgentRequest {
        stage_id: Some("plan".into()),
        live_turn_id: None,
        approval_policy: Default::default(),
        cwd: None,
        review_authors: vec!["claude-msd".into()],
        review_author_models: vec!["claude-opus-5-5".into()],
        review_author_reported_models: Vec::new(),
        sub_thread_id: "wf-1:plan:review:1".into(),
        op_id: "wf-1:plan:g1:review:r1".into(),
        workflow_id: "wf-1".into(),
        project_id: "proj".into(),
        issue_id: "issue".into(),
        role: "reviewer".into(),
        action: "review".into(),
        document_type: K::Review,
        brief: "Review the plan.".into(),
        inputs: Vec::new(),
        previous: None,
        previous_cut: false,
        violations: Vec::new(),
        review_notes: Vec::new(),
        subject: None,
        attempt: 0,
        round: 1,
        role_prompt: None,
        may_ask_person: true,
        env_facts: None,
        exclude_accounts: Vec::new(),
    }
}

#[test]
fn an_unavailable_reviewer_model_gives_way_and_the_next_reviewer_completes_the_review() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, agent) = rig(dir.path());
    factory
        .account("codex")
        .fail_next_turn(ProviderError::new(ErrorKind::Unknown, UNAVAILABLE));
    let output = agent.run(&plan_review()).unwrap();
    assert_eq!(output.provider_instance_id.as_deref(), Some("claude"));
    assert_eq!(factory.account("codex").counters().turns, 1);
    assert_eq!(factory.account("claude").counters().turns, 1);
}

#[test]
fn with_no_reviewer_left_the_review_fails_saying_so() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, agent) = rig(dir.path());
    for id in ["codex", "claude"] {
        factory
            .account(id)
            .fail_next_turn(ProviderError::new(ErrorKind::Unknown, UNAVAILABLE));
    }
    let error = agent.run(&plan_review()).unwrap_err();
    assert!(
        error
            .message
            .starts_with("No reviewer is left to take the review"),
        "reason {:?}",
        error.reason
    );
    assert!(error.message.contains(&format!("codex: {UNAVAILABLE}")));
    assert!(error.message.contains(&format!("claude: {UNAVAILABLE}")));
    assert!(!error.retryable, "reason {:?}", error.reason);
}

#[test]
fn a_request_refused_as_invalid_fails_at_once_without_trying_another_reviewer() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, agent) = rig(dir.path());
    factory.account("codex").fail_next_turn(ProviderError::new(
        ErrorKind::InvalidRequest,
        "HTTP 400: messages: field required",
    ));
    let error = agent.run(&plan_review()).unwrap_err();
    // Its own reason, not `unknown`: nothing continues the run on its own over a bad request.
    assert_eq!(
        error.reason.as_deref(),
        Some("invalid_request"),
        "reason {:?}",
        error.reason
    );
    assert!(!error.retryable, "reason {:?}", error.reason);
    assert_eq!(factory.account("claude").counters().turns, 0);
}
