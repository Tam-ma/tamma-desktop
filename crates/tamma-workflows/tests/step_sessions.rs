//! Every workflow step starts a fresh agent session. Each step's prompt carries all of its
//! inputs, so resuming the run's session only piled earlier steps' prompts into one context:
//! a benchmark implementer's session compacted during its failing-tests step, lost the
//! acceptance criteria it had been given, and grepped its own transcript for them. The
//! implementer's report follow-up still resumes the session that made the edits.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use serde_json::{json, Value};
use tamma_providers::clock::SystemClock;
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::turns::ActiveTurnRegistry;
use tamma_providers::{AmbientEnv, HubConfig, ProviderHub};
use tamma_workflows::devruns::stages::{DevAgent, DevTurn};
use tamma_workflows::devruns::Kind;
use tamma_workflows::documents::DocumentTypeKey as K;
use tamma_workflows::ports::{
    Agent, AgentRequest, HubAgent, HubRequirements, ImplementPhase, ImplementRequest, Implementer,
};
use tamma_workflows::requirements::stages::{RequirementsModel, RequirementsTurn};

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

const WF: &str = "wf-1";

#[test]
fn every_workflow_step_starts_a_fresh_session_and_the_report_resumes_the_edits() {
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
    let agent = HubAgent::new(hub.clone(), turns.clone());
    let requirements = HubRequirements::new(hub.clone(), turns.clone());
    let worktree = dir.path().join("worktree");
    std::fs::create_dir_all(&worktree).unwrap();
    let worktree = tamma_core::paths::canonicalize(&worktree).unwrap();

    // Gathering the requirements, planning, the failing tests (workflow implementer) and a
    // coding run's step, all on the same run.
    requirements
        .turn(&RequirementsTurn {
            op_id: "req-op".into(),
            live_turn_id: None,
            workflow_id: WF.into(),
            project_id: "proj".into(),
            cwd: None,
            approval_policy: Default::default(),
            stage: "write".into(),
            action: "write".into(),
            brain_role: None,
            prompt: "Write the requirements.".into(),
        })
        .unwrap();
    agent
        .run(&AgentRequest {
            stage_id: None,
            live_turn_id: None,
            approval_policy: Default::default(),
            cwd: None,
            review_authors: Vec::new(),
            review_author_models: Vec::new(),
            review_author_reported_models: Vec::new(),
            sub_thread_id: format!("{WF}:plan"),
            op_id: "plan-op".into(),
            workflow_id: WF.into(),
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
            may_ask_person: false,
            env_facts: None,
            exclude_accounts: Vec::new(),
        })
        .unwrap();
    // The scripted reply is not a JSON report, so a report follow-up runs.
    agent
        .implement(&ImplementRequest {
            stage_id: None,
            approval_policy: Default::default(),
            project_id: "proj".into(),
            workflow_id: WF.into(),
            worktree_path: worktree.clone(),
            phase: ImplementPhase::Red,
            plan: json!({"summary": "Plan."}),
            test_spec: None,
            design_brief: None,
            diagnosis: None,
            attempt: 0,
            role_prompt: None,
            context: Vec::new(),
            requirements: None,
            checks: None,
            open_review: None,
            env_facts: None,
            person_notes: Vec::new(),
        })
        .unwrap();
    agent
        .turn(&DevTurn {
            work_stage: None,
            live_turn_id: None,
            op_id: "op-1".into(),
            workflow_id: WF.into(),
            project_id: "proj".into(),
            cwd: Some(worktree),
            kind: Kind::Coding,
            stage: "green".into(),
            role: "developer".into(),
            action: "green".into(),
            routing_role: "implementer".into(),
            brain_role: None,
            prompt: "Make the tests pass.".into(),
            approval_policy: Default::default(),
        })
        .unwrap();

    let requests = factory.account("a").requests();
    let steps: Vec<_> = requests
        .iter()
        .filter(|r| !r.input.contains("Return ONLY the JSON report"))
        .collect();
    assert_eq!(steps.len(), 4, "{requests:#?}");
    for step in &steps {
        assert!(
            step.native_thread_id.is_none(),
            "a step resumed a session: {}",
            step.input
        );
        assert!(step.handoff.is_none(), "a step was handed earlier turns");
    }
    // The follow-up resumes the failing-tests step's own session.
    let implemented = requests
        .iter()
        .position(|r| r.input.contains("Write a failing regression test"))
        .unwrap();
    let report = &requests[implemented + 1];
    assert!(report.input.contains("Return ONLY the JSON report"));
    assert!(
        report.native_thread_id.is_some(),
        "the report resumes the edits' session"
    );
}
