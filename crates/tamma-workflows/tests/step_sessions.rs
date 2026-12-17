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
            workflow_id: WF.into(),
            project_id: "proj".into(),
            cwd: None,
            approval_policy: Default::default(),
            stage: "write".into(),
            action: "write".into(),
            prompt: "Write the requirements.".into(),
        })
        .unwrap();
    agent
        .run(&AgentRequest {
            stage_id: None,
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
            op_id: "op-1".into(),
            workflow_id: WF.into(),
            project_id: "proj".into(),
            cwd: Some(worktree),
            kind: Kind::Coding,
            stage: "green".into(),
            role: "developer".into(),
            action: "green".into(),
            routing_role: "implementer".into(),
            prompt: "Make the tests pass.".into(),
            resume_session: None,
            resume_prompt: None,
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
    assert!(
        !report.require_native_resume,
        "report-repair must not set require_native_resume (strict resume is exact_session_resume only)"
    );
}

#[test]
fn implement_report_repair_keeps_require_native_resume_false_and_recovers_summary() {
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
        "id": "implementer", "scope": {"role": "implementer"},
        "entries": [{"instance_id": "a", "model": "m"}],
    }})))
    .unwrap();
    // Turn 1 returns plain prose (unreadable as JSON), triggering the report-repair follow-up.
    // Turn 2 returns the repaired JSON report.
    factory.account("a").next_turn(spec(json!({
        "output": "Edited src/move.js.",
        "native_thread_id": "s-impl",
    })));
    factory.account("a").next_turn(spec(json!({
        "output": r#"{"changed_files":["src/move.js"],"summary":"Added move endpoint"}"#,
        "native_thread_id": "s-impl",
    })));

    let turns = Arc::new(ActiveTurnRegistry::new(Arc::new(|_| {})));
    let agent = HubAgent::new(hub, turns);
    let worktree = dir.path().join("worktree");
    std::fs::create_dir_all(&worktree).unwrap();
    let worktree = tamma_core::paths::canonicalize(&worktree).unwrap();

    let report = agent
        .implement(&ImplementRequest {
            stage_id: None,
            approval_policy: Default::default(),
            project_id: "proj".into(),
            workflow_id: WF.into(),
            worktree_path: worktree,
            phase: ImplementPhase::Green,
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

    assert!(!report.derived, "report-repair must recover real report");
    assert_eq!(report.summary, "Added move endpoint");
    assert_eq!(report.changed_files, vec!["src/move.js"]);

    let requests = factory.account("a").requests();
    assert_eq!(requests.len(), 2, "{requests:#?}");
    assert!(requests[1].input.contains("Return ONLY the JSON report"));
    assert!(requests[1].native_thread_id.is_some());
    assert!(
        !requests[1].require_native_resume,
        "report-repair must leave require_native_resume=false so ACP without loadSession still runs it"
    );
}

#[test]
fn same_stage_dev_retry_resumes_native_session_with_delta_prompt_and_falls_back_fresh() {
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
        "account_home": "isolated", "display_name": "Tool", "models": ["m", "m2"],
    })))
    .unwrap();
    hub.set_chain(spec(json!({"chain": {
        "id": "implementer", "scope": {"role": "implementer"},
        "entries": [{"instance_id": "a", "model": "m"}],
    }})))
    .unwrap();
    let turns = Arc::new(ActiveTurnRegistry::new(Arc::new(|_| {})));
    let agent = HubAgent::new(hub.clone(), turns.clone());
    let worktree = dir.path().join("worktree");
    std::fs::create_dir_all(&worktree).unwrap();
    let worktree = tamma_core::paths::canonicalize(&worktree).unwrap();

    // Earlier stage (`design`) ran on the same workflow route with its own distinct content:
    // a later same-stage retry of `red` must NOT pull DESIGN's input or output as a handoff!
    agent
        .turn(&DevTurn {
            work_stage: None,
            op_id: "design-1".into(),
            workflow_id: WF.into(),
            project_id: "proj".into(),
            cwd: Some(worktree.clone()),
            kind: Kind::Coding,
            stage: "design".into(),
            role: "architect".into(),
            action: "design".into(),
            routing_role: "implementer".into(),
            prompt: "DESIGN_SECRET_CONTEXT_MARKER".into(),
            resume_session: None,
            resume_prompt: None,
            approval_policy: Default::default(),
        })
        .unwrap();

    // First red attempt starts a fresh session and returns its native_thread_id and model.
    let first = agent
        .turn(&DevTurn {
            work_stage: None,
            op_id: "red-1".into(),
            workflow_id: WF.into(),
            project_id: "proj".into(),
            cwd: Some(worktree.clone()),
            kind: Kind::Coding,
            stage: "red".into(),
            role: "tester".into(),
            action: "write-tests".into(),
            routing_role: "implementer".into(),
            prompt: "FULL_INITIAL_RED_PROMPT".into(),
            resume_session: None,
            resume_prompt: None,
            approval_policy: Default::default(),
        })
        .unwrap();
    let session = first.native_thread_id.expect("native thread id recorded");
    let account = first.provider_instance_id.expect("account id recorded");
    let model = first.selected_model.expect("selected model recorded");
    assert_eq!(model, "m");
    let stage_session = tamma_workflows::devruns::StageSession {
        stage: "red".into(),
        provider_instance_id: account.clone(),
        native_thread_id: session.clone(),
        model: Some(model.clone()),
    };

    // Immediate red retry (e.g. after old_test_broke) resumes that exact native session with the
    // delta prompt, `require_native_resume: true`, and ZERO cross-stage handoff from `design`.
    agent
        .turn(&DevTurn {
            work_stage: None,
            op_id: "red-2".into(),
            workflow_id: WF.into(),
            project_id: "proj".into(),
            cwd: Some(worktree.clone()),
            kind: Kind::Coding,
            stage: "red".into(),
            role: "tester".into(),
            action: "write-tests".into(),
            routing_role: "implementer".into(),
            prompt: "FULL_FALLBACK_RED_PROMPT".into(),
            resume_session: Some(stage_session.clone()),
            resume_prompt: Some("DELTA_OLD_TEST_BROKE_FIX".into()),
            approval_policy: Default::default(),
        })
        .unwrap();

    // Finding 1: if the driver reports `SessionNotResumed` (e.g. ACP restarted without
    // `loadSession`), HubAgent MUST fall back to a fresh session with the FULL prompt.
    factory.account("a").fail_next_turn(
        tamma_providers::driver::ProviderError::new(
            tamma_providers::driver::ErrorKind::Unsupported,
            "ACP process restarted without loadSession",
        )
        .with_code(tamma_providers::driver::ReasonCode::SessionNotResumed),
    );
    agent
        .turn(&DevTurn {
            work_stage: None,
            op_id: "red-3-acp-miss".into(),
            workflow_id: WF.into(),
            project_id: "proj".into(),
            cwd: Some(worktree.clone()),
            kind: Kind::Coding,
            stage: "red".into(),
            role: "tester".into(),
            action: "write-tests".into(),
            routing_role: "implementer".into(),
            prompt: "FULL_FALLBACK_AFTER_ACP_RESTART".into(),
            resume_session: Some(stage_session.clone()),
            resume_prompt: Some("DELTA_MUST_NOT_GO_FRESH".into()),
            approval_policy: Default::default(),
        })
        .unwrap();

    // Finding 2a: if the routed model changed (m -> m2), resume MUST be refused and fall back to
    // a fresh session with the FULL prompt.
    hub.set_chain(spec(json!({"chain": {
        "id": "implementer", "scope": {"role": "implementer"},
        "entries": [{"instance_id": "a", "model": "m2"}],
    }})))
    .unwrap();
    agent
        .turn(&DevTurn {
            work_stage: None,
            op_id: "red-4-model-changed".into(),
            workflow_id: WF.into(),
            project_id: "proj".into(),
            cwd: Some(worktree.clone()),
            kind: Kind::Coding,
            stage: "red".into(),
            role: "tester".into(),
            action: "write-tests".into(),
            routing_role: "implementer".into(),
            prompt: "FULL_FALLBACK_AFTER_MODEL_CHANGE".into(),
            resume_session: Some(stage_session.clone()),
            resume_prompt: Some("DELTA_WRONG_MODEL".into()),
            approval_policy: Default::default(),
        })
        .unwrap();

    // Finding 2b: restore chain to model `m`, then rotate credential generation (re-auth) on `a`:
    // resume MUST be refused and fall back to a fresh session with the FULL prompt.
    hub.set_chain(spec(json!({"chain": {
        "id": "implementer", "scope": {"role": "implementer"},
        "entries": [{"instance_id": "a", "model": "m"}],
    }})))
    .unwrap();
    hub.set_credential(
        "a",
        None,
        tamma_providers::hub::CredentialSpec::Inline {
            value: "fixture-rotated".into(),
        },
    )
    .unwrap();
    agent
        .turn(&DevTurn {
            work_stage: None,
            op_id: "red-5-cred-rotated".into(),
            workflow_id: WF.into(),
            project_id: "proj".into(),
            cwd: Some(worktree.clone()),
            kind: Kind::Coding,
            stage: "red".into(),
            role: "tester".into(),
            action: "write-tests".into(),
            routing_role: "implementer".into(),
            prompt: "FULL_FALLBACK_AFTER_CRED_ROTATION".into(),
            resume_session: Some(stage_session),
            resume_prompt: Some("DELTA_WRONG_CRED_GEN".into()),
            approval_policy: Default::default(),
        })
        .unwrap();

    // Stale/unavailable session falls back cleanly to a fresh session with the full prompt.
    agent
        .turn(&DevTurn {
            work_stage: None,
            op_id: "red-6-stale".into(),
            workflow_id: WF.into(),
            project_id: "proj".into(),
            cwd: Some(worktree),
            kind: Kind::Coding,
            stage: "red".into(),
            role: "tester".into(),
            action: "write-tests".into(),
            routing_role: "implementer".into(),
            prompt: "FULL_FALLBACK_AFTER_STALE".into(),
            resume_session: Some(tamma_workflows::devruns::StageSession {
                stage: "red".into(),
                provider_instance_id: account,
                native_thread_id: "stale-nonexistent-session".into(),
                model: Some(model),
            }),
            resume_prompt: Some("DELTA_SHOULD_NOT_RUN".into()),
            approval_policy: Default::default(),
        })
        .unwrap();

    let requests = factory.account("a").requests();
    // 0: design-1
    // 1: red-1
    // 2: red-2 (resumed)
    // 3: red-3-acp-miss (failed SessionNotResumed)
    // 4: red-3-acp-miss (fallback fresh with full prompt)
    // 5: red-4-model-changed (fallback fresh with full prompt)
    // 6: red-5-cred-rotated (fallback fresh with full prompt)
    // 7: red-6-stale (fallback fresh with full prompt)
    assert_eq!(requests.len(), 8, "{requests:#?}");

    // red-1 was fresh.
    assert!(requests[1].native_thread_id.is_none());
    assert!(requests[1].input.contains("FULL_INITIAL_RED_PROMPT"));

    // red-2 resumed red-1's exact session with delta, require_native_resume=true, and ZERO
    // cross-stage handoff from design-1 (Finding 3).
    assert_eq!(
        requests[2].native_thread_id.as_deref(),
        Some(session.as_str()),
        "same-stage retry must resume the previous attempt's native session"
    );
    assert!(
        requests[2].require_native_resume,
        "same-stage retry must require confirmed native resume"
    );
    assert!(
        requests[2].handoff.is_none(),
        "same-stage retry must not build a cross-stage handoff from design: {:?}",
        requests[2].handoff
    );
    assert!(
        requests[2].input.contains("DELTA_OLD_TEST_BROKE_FIX")
            && !requests[2].input.contains("FULL_FALLBACK_RED_PROMPT")
            && !requests[2].input.contains("DESIGN_SECRET_CONTEXT_MARKER"),
        "{}",
        requests[2].input
    );

    // red-3 fallback after driver SessionNotResumed sent FULL prompt on fresh session (Finding 1).
    assert!(requests[3].require_native_resume);
    assert!(requests[4].native_thread_id.is_none());
    assert!(!requests[4].require_native_resume);
    assert!(
        requests[4]
            .input
            .contains("FULL_FALLBACK_AFTER_ACP_RESTART")
            && !requests[4].input.contains("DELTA_MUST_NOT_GO_FRESH"),
        "{}",
        requests[4].input
    );

    // red-4 fallback after model change (m -> m2) sent FULL prompt on fresh session (Finding 2a).
    assert!(requests[5].native_thread_id.is_none());
    assert_eq!(requests[5].model, "m2");
    assert!(
        requests[5]
            .input
            .contains("FULL_FALLBACK_AFTER_MODEL_CHANGE")
            && !requests[5].input.contains("DELTA_WRONG_MODEL"),
        "{}",
        requests[5].input
    );

    // red-5 fallback after credential generation rotation sent FULL prompt on fresh session (Finding 2b).
    assert!(requests[6].native_thread_id.is_none());
    assert!(
        requests[6]
            .input
            .contains("FULL_FALLBACK_AFTER_CRED_ROTATION")
            && !requests[6].input.contains("DELTA_WRONG_CRED_GEN"),
        "{}",
        requests[6].input
    );

    // red-6 fallback after stale session id sent FULL prompt on fresh session.
    assert!(requests[7].native_thread_id.is_none());
    assert!(
        requests[7].input.contains("FULL_FALLBACK_AFTER_STALE")
            && !requests[7].input.contains("DELTA_SHOULD_NOT_RUN"),
        "{}",
        requests[7].input
    );
}

/// Round-4 Finding 1 (hub-level backstop): even if a driver ignores `require_native_resume` and
/// returns `Ok(TurnOutcome)` with a DIFFERENT `native_thread_id` under `exact_session_resume`,
/// the hub MUST NOT settle success — it rejects with `report_session_unavailable` /
/// `session_not_resumed` so `HubAgent` falls back to a fresh session with the FULL prompt.
/// Ordinary non-strict turns remain untouched.
#[test]
fn hub_exact_session_resume_backstop_rejects_mismatched_session_id_and_falls_back_to_full_prompt() {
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
        "id": "implementer", "scope": {"role": "implementer"},
        "entries": [{"instance_id": "a", "model": "m"}],
    }})))
    .unwrap();
    let turns = Arc::new(ActiveTurnRegistry::new(Arc::new(|_| {})));
    let agent = HubAgent::new(hub.clone(), turns);
    let worktree = dir.path().join("worktree");
    std::fs::create_dir_all(&worktree).unwrap();
    let worktree = tamma_core::paths::canonicalize(&worktree).unwrap();

    // Turn 1: initial RED establishes session `prior`.
    let r1 = agent
        .turn(&DevTurn {
            work_stage: None,
            op_id: "red-1".into(),
            workflow_id: WF.into(),
            project_id: "proj".into(),
            cwd: Some(worktree.clone()),
            kind: Kind::Coding,
            stage: "red".into(),
            role: "tester".into(),
            action: "write-tests".into(),
            routing_role: "implementer".into(),
            prompt: "FULL_RED_1".into(),
            resume_session: None,
            resume_prompt: None,
            approval_policy: Default::default(),
        })
        .unwrap();
    let prior = r1.native_thread_id.expect("red-1 session id");
    let account = r1.provider_instance_id.expect("red-1 account");
    let model = r1.selected_model.unwrap_or_else(|| "m".into());

    // Script the driver to return a DIFFERENT native_thread_id on the strict resume attempt,
    // mimicking a driver that silently opened a new session despite `require_native_resume = true`.
    let wrong_outcome = tamma_providers::driver::TurnOutcome {
        output: "BOGUS_DELTA_REPLY".into(),
        native_thread_id: Some("th-different-session".into()),
        usage: Default::default(),
        reported_cost_micros: None,
        headers: Vec::new(),
        usage_id: None,
        model: Some("m".into()),
        usage_reported: None,
        usage_from_session_log: false,
        single_request: false,
        tool_activity: false,
    };
    factory.account("a").next_turn(wrong_outcome);

    // Turn 2: Hub backstop MUST reject the mismatched session id and HubAgent MUST fall back to
    // a fresh turn with the FULL prompt.
    let r2 = agent
        .turn(&DevTurn {
            work_stage: None,
            op_id: "red-2".into(),
            workflow_id: WF.into(),
            project_id: "proj".into(),
            cwd: Some(worktree),
            kind: Kind::Coding,
            stage: "red".into(),
            role: "tester".into(),
            action: "write-tests".into(),
            routing_role: "implementer".into(),
            prompt: "FULL_RED_2_AFTER_BACKSTOP".into(),
            resume_session: Some(tamma_workflows::devruns::StageSession {
                stage: "red".into(),
                provider_instance_id: account,
                native_thread_id: prior.clone(),
                model: Some(model),
            }),
            resume_prompt: Some("DELTA_MUST_NOT_SETTLE_ON_WRONG_SESSION".into()),
            approval_policy: Default::default(),
        })
        .unwrap();

    assert_ne!(
        r2.raw, "BOGUS_DELTA_REPLY",
        "hub backstop must reject mismatched session id instead of settling success"
    );
    let requests = factory.account("a").requests();
    assert_eq!(
        requests.len(),
        3,
        "expected red-1, rejected strict resume, and fresh fallback: {requests:#?}"
    );
    assert_eq!(
        requests[1].native_thread_id.as_deref(),
        Some(prior.as_str())
    );
    assert!(requests[1].require_native_resume);
    assert!(requests[2].native_thread_id.is_none());
    assert!(!requests[2].require_native_resume);
    assert!(
        requests[2].input.contains("FULL_RED_2_AFTER_BACKSTOP")
            && !requests[2]
                .input
                .contains("DELTA_MUST_NOT_SETTLE_ON_WRONG_SESSION"),
        "{}",
        requests[2].input
    );
}

/// Round-5 Finding 2: if a mismatched `exact_session_resume` turn already performed tool activity
/// (side effects), the hub backstop MUST stop with an uncertain, non-retryable error and MUST NOT
/// launch an automatic full-prompt replay.
#[test]
fn hub_exact_session_resume_backstop_does_not_replay_after_tool_activity() {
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
        "id": "implementer", "scope": {"role": "implementer"},
        "entries": [{"instance_id": "a", "model": "m"}],
    }})))
    .unwrap();
    let turns = Arc::new(ActiveTurnRegistry::new(Arc::new(|_| {})));
    let agent = HubAgent::new(hub.clone(), turns);
    let worktree = dir.path().join("worktree");
    std::fs::create_dir_all(&worktree).unwrap();
    let worktree = tamma_core::paths::canonicalize(&worktree).unwrap();

    // Turn 1: initial RED establishes session `prior`.
    let r1 = agent
        .turn(&DevTurn {
            work_stage: None,
            op_id: "red-1".into(),
            workflow_id: WF.into(),
            project_id: "proj".into(),
            cwd: Some(worktree.clone()),
            kind: Kind::Coding,
            stage: "red".into(),
            role: "tester".into(),
            action: "write-tests".into(),
            routing_role: "implementer".into(),
            prompt: "FULL_RED_1".into(),
            resume_session: None,
            resume_prompt: None,
            approval_policy: Default::default(),
        })
        .unwrap();
    let prior = r1.native_thread_id.expect("red-1 session id");
    let account = r1.provider_instance_id.expect("red-1 account");
    let model = r1.selected_model.unwrap_or_else(|| "m".into());

    // Script a mismatched session id WITH tool_activity = true (side effects already happened).
    let wrong_with_tools = tamma_providers::driver::TurnOutcome {
        output: "RAN_TOOLS_ON_WRONG_SESSION".into(),
        native_thread_id: Some("th-different-session".into()),
        usage: Default::default(),
        reported_cost_micros: None,
        headers: Vec::new(),
        usage_id: None,
        model: Some("m".into()),
        usage_reported: None,
        usage_from_session_log: false,
        single_request: false,
        tool_activity: true,
    };
    factory.account("a").next_turn(wrong_with_tools);

    // Turn 2: MUST fail with uncertain, non-retryable error and NEVER launch a 3rd request.
    let err = agent
        .turn(&DevTurn {
            work_stage: None,
            op_id: "red-2".into(),
            workflow_id: WF.into(),
            project_id: "proj".into(),
            cwd: Some(worktree),
            kind: Kind::Coding,
            stage: "red".into(),
            role: "tester".into(),
            action: "write-tests".into(),
            routing_role: "implementer".into(),
            prompt: "FULL_RED_2_MUST_NOT_REPLAY".into(),
            resume_session: Some(tamma_workflows::devruns::StageSession {
                stage: "red".into(),
                provider_instance_id: account,
                native_thread_id: prior,
                model: Some(model),
            }),
            resume_prompt: Some("DELTA_WITH_SIDE_EFFECTS".into()),
            approval_policy: Default::default(),
        })
        .expect_err("mismatched session id after tool activity must fail, not replay");

    assert_eq!(
        err.reason.as_deref(),
        Some("session_mismatch_uncertain"),
        "expected uncertain mismatch reason: {err:?}"
    );
    assert!(
        !err.retryable,
        "mismatched session id after tool activity must be non-retryable: {err:?}"
    );
    let requests = factory.account("a").requests();
    assert_eq!(
        requests.len(),
        2,
        "must NOT launch a 3rd full-prompt replay after side effects: {requests:#?}"
    );
}
