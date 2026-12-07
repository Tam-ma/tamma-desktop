//! Benchmark run v0.1.48 Tabby (wf-01a24dc3-f97f-74da-8a2e-f0aee46f0544), item 1:
//! At 00:06:13 (seq 1473 -> seq 1496), a read-only plan review turn on `opencode` ended without
//! a result: `extra_harnesses.rs` returned `ProviderError::new(ErrorKind::Unknown, "the harness
//! session ended without a result").uncertain()` (`outcome_uncertain: true`).
//!
//! Because `hub.rs::settle_failure` short-circuits `if err.outcome_uncertain { false }` BEFORE
//! reaching PR #514's `ErrorKind::Unsupported | ErrorKind::Unknown if is_review(spec)` arm, the
//! hub emitted `PROVIDER_RUN.FINISH.FAILED` with `failover: false`, `engine::provider_failure`
//! set `retryable: false` and `outcome_unknown: true`, and `engine::fail_workflow` emitted
//! `WORKFLOW.RUN.FAILED` (seq 1496) before auto-continue resumed the run (seq 1518).
//!
//! Supervisor's ruling: a read-only turn with an unknown outcome is retried in place, failing over
//! through the chain, and emits no `WORKFLOW.RUN.FAILED`. Auto-continue stays for real failures.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::{Arc, Mutex};

use common::Harness;
use serde_json::{json, Value};
use tamma_providers::clock::SystemClock;
use tamma_providers::driver::{ErrorKind, ProviderError, TurnOutcome};
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::turns::ActiveTurnRegistry;
use tamma_providers::{AmbientEnv, HubConfig, ProviderHub};
use tamma_workflows::documents::{examples, DocumentTypeKey as K};
use tamma_workflows::ports::{Agent, AgentOutput, AgentRequest, HubAgent};
use tamma_workflows::{WorkflowEvent, Workflows};

const ENDED_WITHOUT_RESULT: &str = "the harness session ended without a result";

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

fn reviewer_rig(dir: &std::path::Path) -> (Arc<ScriptedFactory>, Arc<HubAgent>) {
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
        "instance_id": "claude-msd",
        "driver": "claude",
        "account": "msd@example.com",
        "account_home": "isolated",
        "models": ["claude-opus-5-5", "sonnet"],
    })))
    .unwrap();
    hub.register(spec(json!({
        "instance_id": "opencode",
        "driver": "opencode",
        "models": ["ollama/qwen2.5:7b"],
    })))
    .unwrap();
    hub.register(spec(json!({
        "instance_id": "claude",
        "driver": "claude",
        "account": "a@example.com",
        "account_home": "isolated",
        "models": ["sonnet"],
    })))
    .unwrap();
    hub.set_roles(spec(json!({"roles": [{"role": "reviewer", "entries": [
        {"instance_id": "opencode", "model": "ollama/qwen2.5:7b"},
        {"instance_id": "claude", "model": "sonnet"},
    ]}]})))
    .unwrap();
    let turns = Arc::new(ActiveTurnRegistry::new(Arc::new(|_| {})));
    (factory, Arc::new(HubAgent::new(hub, turns)))
}

fn plan_review() -> AgentRequest {
    serde_json::from_value(json!({
        "stage_id": "plan",
        "approval_policy": {"dial": 75, "worktree_edits": false, "commands": []},
        "cwd": null,
        "review_authors": ["claude-msd"],
        "review_author_models": ["claude-opus-5-5"],
        "review_author_reported_models": [],
        "sub_thread_id": "wf-tabby:plan:review:1",
        "op_id": "wf-tabby:plan:g1:review:r1:doc-2:0",
        "workflow_id": "wf-tabby",
        "project_id": "default",
        "issue_id": "local-tabby",
        "role": "reviewer",
        "action": "review",
        "document_type": "review",
        "brief": "Review the Tabby multi-currency plan.",
        "inputs": [],
        "previous": null,
        "violations": [],
        "review_notes": [],
        "subject": null,
        "attempt": 0,
        "round": 1,
        "role_prompt": null,
        "may_ask_person": true,
        "env_facts": null
    }))
    .unwrap()
}

/// Exact recorded error from seq 1473: `opencode` ends without a result (`outcome_uncertain: true`).
/// Because a plan review is read-only (`worktree_edits: false`), it must fail over in place to the
/// next ranked reviewer (`claude`) instead of returning `outcome_unknown: true, retryable: false`.
#[test]
fn readonly_review_outcome_unknown_fails_over_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, agent) = reviewer_rig(dir.path());
    factory
        .account("opencode")
        .fail_next_turn(ProviderError::new(ErrorKind::Unknown, ENDED_WITHOUT_RESULT).uncertain());
    let output = agent
        .run(&plan_review())
        .expect("read-only review with outcome_uncertain must fail over to next reviewer");
    assert_eq!(output.provider_instance_id.as_deref(), Some("claude"));
    assert_eq!(factory.account("opencode").counters().turns, 1);
    assert_eq!(factory.account("claude").counters().turns, 1);
}

/// Delegating agent: uses the scripted agent for non-review stages and the real `HubAgent` for
/// review turns, so we verify that `WorkflowEngine` emits zero `WORKFLOW.RUN.FAILED` events when
/// the first reviewer ends without a result.
#[derive(Debug)]
struct ReviewViaHub {
    scripted: Arc<dyn Agent>,
    hub: Arc<HubAgent>,
}

impl Agent for ReviewViaHub {
    fn run(&self, req: &AgentRequest) -> Result<AgentOutput, tamma_workflows::ports::PortError> {
        if req.document_type == K::Review {
            self.hub.run(req)
        } else {
            self.scripted.run(req)
        }
    }
}

#[test]
fn readonly_review_outcome_unknown_emits_no_workflow_run_failed() {
    let (h, repo) = Harness::new().with_git();
    let (factory, hub_agent) = reviewer_rig(&h.base);

    // Exact recorded failure on opencode's review turn: unknown + outcome_uncertain=true.
    factory
        .account("opencode")
        .fail_next_turn(ProviderError::new(ErrorKind::Unknown, ENDED_WITHOUT_RESULT).uncertain());
    // Next reviewer (`claude`) returns a valid approving review for whatever subject is asked.
    factory.account("claude").next_turn_from(|req| {
        let mut review = examples::valid_example(K::Review);
        // Extract the exact `kind:id@revision` from the review prompt's subject line if present,
        // or return a valid approve review referencing the subject line.
        if let Some(line) = req.input.lines().find(|l| l.starts_with("Review subject:")) {
            if let Some(spec_str) = line.strip_prefix("Review subject:").map(str::trim) {
                if let Some((kind_id, rev)) = spec_str.rsplit_once('@') {
                    if let Some((kind, id)) = kind_id.split_once(':') {
                        review["subject"] = json!({
                            "kind": kind.trim(),
                            "id": id.trim(),
                            "revision": rev.trim(),
                        });
                    }
                }
            }
        }
        review["verdict"] = json!("approve");
        review["issues"] = json!([]);
        spec::<TurnOutcome>(json!({"output": review.to_string()}))
    });

    let mut cfg = h.config();
    cfg.ports.agent = Arc::new(ReviewViaHub {
        scripted: h.agent.clone(),
        hub: hub_agent,
    });
    let events: Arc<Mutex<Vec<WorkflowEvent>>> = Arc::default();
    let sink_events = events.clone();
    let wf = Workflows::open(
        cfg,
        Arc::new(move |ev| {
            sink_events.lock().unwrap().push(ev.clone());
            Ok(())
        }),
    )
    .unwrap();
    h.seed_finished_tutorial();
    wf.confirm_caller_test_commands_for_tests();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();

    let _started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "project_id": "proj",
                "repo_path": repo,
                "test_command": ["true"],
            }),
            "orc:proj:orc-test",
        )
        .unwrap();

    let recorded = events.lock().unwrap();
    let failed: Vec<&WorkflowEvent> = recorded
        .iter()
        .filter(|e| e.event_type == "WORKFLOW.RUN.FAILED")
        .collect();
    assert!(
        failed.is_empty(),
        "a read-only review turn whose first reviewer ended without a result must fail over in place without emitting WORKFLOW.RUN.FAILED; got: {failed:?}"
    );
    // The plan review is the one that failed over: `claude` took exactly that review, the
    // same subject `opencode` ended without a result on. (`opencode`, ranked first, takes the
    // run's later diff reviews.)
    let subject = |id: &str| {
        factory.account(id).requests().first().and_then(|r| {
            r.input
                .lines()
                .find(|l| l.trim_start().starts_with("Review subject:"))
                .map(str::to_owned)
        })
    };
    let plan_subject = subject("opencode").expect("opencode got the plan review first");
    assert!(plan_subject.contains("document:"), "{plan_subject}");
    assert_eq!(subject("claude").as_deref(), Some(plan_subject.as_str()));
    assert_eq!(factory.account("claude").counters().turns, 1);
    assert!(
        recorded
            .iter()
            .any(|e| e.event_type == "DOCUMENT.REVIEW.APPROVED"),
        "the next reviewer's review must be recorded"
    );
}
