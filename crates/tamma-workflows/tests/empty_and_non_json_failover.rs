//! End-to-end integration tests for empty / non-JSON (`OUTPUT.NOT_JSON`) failover across the
//! real `ProviderHub`, `HubAgent`, and workflow lifecycle, plus plain-language escalation cards
//! when every eligible account fails.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::{Arc, Mutex};

use common::Harness;
use serde_json::{json, Value};
use tamma_providers::clock::SystemClock;
use tamma_providers::driver::TurnOutcome;
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::turns::ActiveTurnRegistry;
use tamma_providers::{AmbientEnv, HubConfig, ProviderHub};
use tamma_workflows::documents::{examples, DocumentTypeKey as K};
use tamma_workflows::ports::{Agent, AgentOutput, AgentRequest, HubAgent, PortError};
use tamma_workflows::{WorkflowEvent, Workflows};

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

fn approve_review_for(input: &str) -> TurnOutcome {
    let mut review = examples::valid_example(K::Review);
    if let Some(line) = input
        .lines()
        .find(|l| l.trim_start().starts_with("Review subject:"))
    {
        if let Some(spec_str) = line
            .trim_start()
            .strip_prefix("Review subject:")
            .map(str::trim)
        {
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
    review["summary"] = json!("Verified the changes against the acceptance criteria.");
    spec::<TurnOutcome>(json!({"output": review.to_string()}))
}

fn reviewer_rig(dir: &std::path::Path) -> (Arc<ProviderHub>, Arc<ScriptedFactory>, Arc<HubAgent>) {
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
    // Author account (used by scripted implementer / planner).
    hub.register(spec(json!({
        "instance_id": "claude-author",
        "driver": "claude",
        "account": "author@example.com",
        "account_home": "isolated",
        "models": ["claude-opus-5-5"],
    })))
    .unwrap();
    // Reviewer 1: Antigravity (cross-provider).
    hub.register(spec(json!({
        "instance_id": "antigravity",
        "driver": "antigravity",
        "models": ["gemini-4-neon-high"],
    })))
    .unwrap();
    // Reviewer 2: Claude Sonnet (cross-model vs claude-opus-5-5 author).
    hub.register(spec(json!({
        "instance_id": "claude-reviewer",
        "driver": "claude",
        "account": "reviewer@example.com",
        "account_home": "isolated",
        "models": ["sonnet"],
    })))
    .unwrap();
    hub.set_roles(spec(json!({"roles": [{"role": "reviewer", "entries": [
        {"instance_id": "antigravity", "model": "gemini-4-neon-high"},
        {"instance_id": "claude-reviewer", "model": "sonnet"},
    ]}]})))
    .unwrap();
    let turns = Arc::new(ActiveTurnRegistry::new(Arc::new(|_| {})));
    (hub.clone(), factory, Arc::new(HubAgent::new(hub, turns)))
}

/// Routes `diff_review` (and optionally plan reviews) through the real `HubAgent` while letting
/// the scripted agent handle the other stages cleanly.
#[derive(Debug)]
struct DiffReviewViaHub {
    scripted: Arc<dyn Agent>,
    hub: Arc<HubAgent>,
    all_reviews: bool,
}

impl DiffReviewViaHub {
    fn uses_hub(&self, req: &AgentRequest) -> bool {
        req.document_type == K::Review
            && (self.all_reviews || req.stage_id.as_deref() == Some("diff_review"))
    }
}

impl Agent for DiffReviewViaHub {
    fn has_eligible_account(&self, req: &AgentRequest) -> bool {
        if self.uses_hub(req) {
            self.hub.has_eligible_account(req)
        } else {
            self.scripted.has_eligible_account(req)
        }
    }

    fn run(&self, req: &AgentRequest) -> Result<AgentOutput, PortError> {
        if self.uses_hub(req) {
            self.hub.run(req)
        } else {
            self.scripted.run(req)
        }
    }
}

fn open_workflow(
    h: &Harness,
    agent: Arc<dyn Agent>,
) -> (Workflows, Arc<Mutex<Vec<WorkflowEvent>>>) {
    let mut cfg = h.config();
    cfg.ports.agent = agent;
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
    (wf, events)
}

fn start_issue_to_pr(wf: &Workflows, repo: &std::path::Path) -> Value {
    wf.workflow_start(
        json!({
            "definition_id": "adl.issue-to-pr",
            "project_id": "proj",
            "repo_path": repo,
            "test_command": ["true"],
        }),
        "orc:proj:orc-test",
    )
    .unwrap()
}

/// When the first ranked reviewer (`antigravity`) returns a non-JSON reply (`OUTPUT.NOT_JSON`) on
/// `diff_review`, the workflow fails over to the next eligible reviewer (`claude-reviewer`) and
/// succeeds without escalating to the person.
#[test]
fn non_json_diff_review_fails_over_to_next_eligible_account_without_escalating() {
    let (h, repo) = Harness::new().with_git();
    h.agent
        .set_route(K::Plan, "claude-author", "claude-opus-5-5");
    let (_hub, factory, hub_agent) = reviewer_rig(&h.base);

    // Antigravity returns prose with no JSON object; claude-reviewer returns a valid review.
    factory
        .account("antigravity")
        .next_turn(spec::<TurnOutcome>(json!({
            "output": "I checked the diff and everything looks fine."
        })));
    factory
        .account("claude-reviewer")
        .next_turn_from(|req| approve_review_for(&req.input));

    let (wf, events) = open_workflow(
        &h,
        Arc::new(DiffReviewViaHub {
            scripted: h.agent.clone(),
            hub: hub_agent,
            all_reviews: false,
        }),
    );

    let started = start_issue_to_pr(&wf, &repo);
    assert_ne!(
        started["status"], "waiting",
        "failover to claude-reviewer should succeed without escalating: {started}"
    );
    assert_eq!(factory.account("antigravity").counters().turns, 1);
    assert_eq!(factory.account("claude-reviewer").counters().turns, 1);

    let recorded = events.lock().unwrap();
    assert!(
        !recorded
            .iter()
            .any(|e| e.event_type == "WORKFLOW.LIFECYCLE.ESCALATED"),
        "workflow must not escalate when another eligible reviewer succeeds"
    );
}

/// When the first ranked reviewer (`antigravity`) returns empty output after tool activity on a
/// read-only `diff_review`, `ProviderHub` fails over to `claude-reviewer` and succeeds without
/// escalating.
#[test]
fn empty_diff_review_with_tool_activity_fails_over_without_escalating() {
    let (h, repo) = Harness::new().with_git();
    h.agent
        .set_route(K::Plan, "claude-author", "claude-opus-5-5");
    let (_hub, factory, hub_agent) = reviewer_rig(&h.base);

    factory
        .account("antigravity")
        .next_turn(spec::<TurnOutcome>(json!({
            "output": "",
            "tool_activity": true,
            "usage": {"input_tokens": 39340, "output_tokens": 812, "reasoning_tokens": 489}
        })));
    factory
        .account("claude-reviewer")
        .next_turn_from(|req| approve_review_for(&req.input));

    let (wf, events) = open_workflow(
        &h,
        Arc::new(DiffReviewViaHub {
            scripted: h.agent.clone(),
            hub: hub_agent,
            all_reviews: false,
        }),
    );

    let started = start_issue_to_pr(&wf, &repo);
    assert_ne!(started["status"], "waiting", "{started}");
    assert_eq!(factory.account("antigravity").counters().turns, 1);
    assert_eq!(factory.account("claude-reviewer").counters().turns, 1);
    let recorded = events.lock().unwrap();
    assert!(!recorded
        .iter()
        .any(|e| e.event_type == "WORKFLOW.LIFECYCLE.ESCALATED"));
}

/// When the first ranked reviewer returns non-JSON during a document review (`step_review`, e.g.
/// plan review), the lifecycle fails over to the next eligible reviewer without escalating.
#[test]
fn non_json_plan_review_fails_over_to_next_eligible_account() {
    let (h, repo) = Harness::new().with_git();
    h.agent
        .set_route(K::Plan, "claude-author", "claude-opus-5-5");
    let (_hub, factory, hub_agent) = reviewer_rig(&h.base);

    // Plan review: antigravity returns non-JSON; claude-reviewer returns valid approve JSON.
    // Subsequent diff_review: antigravity returns valid approve JSON.
    factory
        .account("antigravity")
        .next_turn(spec::<TurnOutcome>(json!({"output": "Looks great!"})));
    factory
        .account("antigravity")
        .next_turn_from(|req| approve_review_for(&req.input));
    factory
        .account("claude-reviewer")
        .next_turn_from(|req| approve_review_for(&req.input));

    let (wf, events) = open_workflow(
        &h,
        Arc::new(DiffReviewViaHub {
            scripted: h.agent.clone(),
            hub: hub_agent,
            all_reviews: true,
        }),
    );

    let started = start_issue_to_pr(&wf, &repo);
    assert_ne!(started["status"], "waiting", "{started}");
    assert_eq!(factory.account("claude-reviewer").counters().turns, 1);
    let recorded = events.lock().unwrap();
    assert!(!recorded
        .iter()
        .any(|e| e.event_type == "WORKFLOW.LIFECYCLE.ESCALATED"));
}

/// When EVERY eligible reviewer fails with empty or non-JSON replies, the workflow escalates to
/// the person ONLY after trying every eligible account, and the escalation card uses plain
/// language with no raw parser error (`The reply has no JSON object` / `OUTPUT.NOT_JSON` / raw
/// `Stage diff_review...`) on the main card.
#[test]
fn escalates_only_when_every_eligible_account_fails_with_plain_language_card() {
    let (h, repo) = Harness::new().with_git();
    h.agent
        .set_route(K::Plan, "claude-author", "claude-opus-5-5");
    let (_hub, factory, hub_agent) = reviewer_rig(&h.base);

    // Both eligible reviewers fail to return JSON.
    factory
        .account("antigravity")
        .next_turn(spec::<TurnOutcome>(json!({
            "output": "I could not format this as JSON."
        })));
    factory
        .account("claude-reviewer")
        .next_turn(spec::<TurnOutcome>(json!({
            "output": "Still plain prose without JSON."
        })));

    let (wf, _events) = open_workflow(
        &h,
        Arc::new(DiffReviewViaHub {
            scripted: h.agent.clone(),
            hub: hub_agent,
            all_reviews: false,
        }),
    );

    let started = start_issue_to_pr(&wf, &repo);
    let wf_id = started["workflow_id"].as_str().unwrap();
    assert_eq!(started["status"], "waiting", "{started}");
    // Each eligible account was tried once before escalating (never repeating the first broken one).
    assert_eq!(factory.account("antigravity").counters().turns, 1);
    assert_eq!(factory.account("claude-reviewer").counters().turns, 1);

    let inbox = wf
        .task_inbox(json!({"state": "pending", "workflow_id": wf_id}))
        .unwrap();
    let task = inbox["tasks"].as_array().unwrap()[0].clone();
    assert_eq!(task["kind"], "escalation", "{task}");
    assert_eq!(task["reason"], "ValidationExhausted", "{task}");

    let summary = task["summary"].as_str().unwrap();
    assert!(
        summary.contains("did not return a usable review after trying all available accounts"),
        "expected plain-language escalation summary, got: {summary}"
    );
    assert!(
        !summary.contains("Stage diff_review"),
        "summary must not expose raw stage ID: {summary}"
    );
    assert!(
        !summary.contains("JSON object") && !summary.contains("OUTPUT.NOT_JSON"),
        "summary must not expose raw parser errors: {summary}"
    );
    // Main card violations list must not expose raw parser errors; technical details stay separate.
    assert_eq!(
        task["subject"]["evidence"]["violations"],
        json!([]),
        "raw parser violations must stay off main card: {task}"
    );
    assert!(
        task["subject"]["evidence"]["technical_details"]
            .as_array()
            .is_some_and(|a| !a.is_empty()),
        "technical details should remain available for collapsed Details: {task}"
    );
}

/// If an account fails with non-JSON when no other account is eligible, it escalates; if another
/// eligible account is subsequently available when the person clicks "Request revision", the
/// retry skips the broken account instead of staying stuck on it.
#[test]
fn request_revision_skips_previously_broken_account_when_another_becomes_available() {
    let (h, repo) = Harness::new().with_git();
    h.agent
        .set_route(K::Plan, "claude-author", "claude-opus-5-5");
    let (hub, factory, hub_agent) = reviewer_rig(&h.base);

    // Initially disable claude-reviewer so only antigravity is eligible.
    hub.set_roles(spec(json!({"roles": [{"role": "reviewer", "entries": [
        {"instance_id": "antigravity", "model": "gemini-4-neon-high"},
    ]}]})))
    .unwrap();

    // Antigravity fails all bounded attempts (initial + 2 repairs) with non-JSON.
    for _ in 0..3 {
        factory
            .account("antigravity")
            .next_turn(spec::<TurnOutcome>(json!({"output": "Not JSON at all"})));
    }

    let (wf, _events) = open_workflow(
        &h,
        Arc::new(DiffReviewViaHub {
            scripted: h.agent.clone(),
            hub: hub_agent,
            all_reviews: false,
        }),
    );

    let started = start_issue_to_pr(&wf, &repo);
    let wf_id = started["workflow_id"].as_str().unwrap();
    assert_eq!(started["status"], "waiting", "{started}");
    assert_eq!(factory.account("antigravity").counters().turns, 3);
    assert_eq!(factory.account("claude-reviewer").counters().turns, 0);

    // Now add claude-reviewer to the ranking (simulating a recovered/available fallback account)
    // and click "Request revision" on the escalation card.
    hub.set_roles(spec(json!({"roles": [{"role": "reviewer", "entries": [
        {"instance_id": "antigravity", "model": "gemini-4-neon-high"},
        {"instance_id": "claude-reviewer", "model": "sonnet"},
    ]}]})))
    .unwrap();
    factory
        .account("claude-reviewer")
        .next_turn_from(|req| approve_review_for(&req.input));

    let inbox = wf
        .task_inbox(json!({"state": "pending", "workflow_id": wf_id}))
        .unwrap();
    let task = inbox["tasks"].as_array().unwrap()[0].clone();
    let responded = wf
        .task_respond(
            json!({
                "task_id": task["task_id"],
                "command_id": "cmd-rev-1",
                "response": "request_revision",
                "feedback": "Try another reviewer.",
                "expected_revision": task["revision"],
            }),
            "local:test",
        )
        .unwrap();
    assert_ne!(responded["workflow"]["status"], "waiting", "{responded}");
    common::assert_ended(&wf.workflow_status(json!({"workflow_id": wf_id})).unwrap());
    // Antigravity was NOT called a 4th time — Request revision immediately skipped it for claude-reviewer.
    assert_eq!(factory.account("antigravity").counters().turns, 3);
    assert_eq!(factory.account("claude-reviewer").counters().turns, 1);
}

/// When `step_review` fails over from Account A (non-JSON) to Account B, and Account B returns
/// a schema-invalid JSON body (e.g. mismatched subject), the schema-repair retry must stay on
/// Account B (preserving `exclude_accounts`) rather than bouncing back to broken Account A.
#[test]
fn step_review_schema_repair_preserves_exclude_accounts_after_failover() {
    let (h, repo) = Harness::new().with_git();
    h.agent
        .set_route(K::Plan, "claude-author", "claude-opus-5-5");
    let (_hub, factory, hub_agent) = reviewer_rig(&h.base);

    // Plan review turn 1: antigravity returns non-JSON -> fails over to claude-reviewer.
    factory
        .account("antigravity")
        .next_turn(spec::<TurnOutcome>(json!({"output": "Not JSON."})));
    // Plan review turn 2 (claude-reviewer): returns JSON with wrong subject -> triggers schema repair.
    let mut bad_subject = examples::valid_example(K::Review);
    bad_subject["subject"] = json!({"kind": "plan", "id": "wrong-id", "revision": "r99"});
    bad_subject["verdict"] = json!("approve");
    bad_subject["issues"] = json!([]);
    factory
        .account("claude-reviewer")
        .next_turn(spec::<TurnOutcome>(json!({
            "output": bad_subject.to_string(),
        })));
    // Plan review turn 3 (schema repair): MUST hit claude-reviewer (NOT antigravity) and succeed.
    factory
        .account("claude-reviewer")
        .next_turn_from(|req| approve_review_for(&req.input));
    // Subsequent diff_review: antigravity approves cleanly (only 1 more turn on antigravity).
    factory
        .account("antigravity")
        .next_turn_from(|req| approve_review_for(&req.input));

    let (wf, events) = open_workflow(
        &h,
        Arc::new(DiffReviewViaHub {
            scripted: h.agent.clone(),
            hub: hub_agent,
            all_reviews: true,
        }),
    );

    let started = start_issue_to_pr(&wf, &repo);
    assert_ne!(started["status"], "waiting", "{started}");
    // Antigravity ran once on plan review (non-JSON) and once on diff_review — never re-hit for schema repair.
    assert_eq!(factory.account("antigravity").counters().turns, 2);
    // Claude reviewer ran twice on plan review (initial schema-invalid + schema repair).
    assert_eq!(factory.account("claude-reviewer").counters().turns, 2);
    let recorded = events.lock().unwrap();
    assert!(!recorded
        .iter()
        .any(|e| e.event_type == "WORKFLOW.LIFECYCLE.ESCALATED"));
}

/// Mixed provider failures (`[antigravity: Model is unavailable., claude-reviewer: empty reply]`)
/// must NOT be misclassified by `HubAgent::run` as `Ok(AgentOutput { body: None })` (`OUTPUT.NOT_JSON`);
/// `HubAgent::run` must surface the real provider failure as `Err(...)`.
#[test]
fn hub_agent_does_not_misclassify_mixed_provider_and_empty_reply_failures_as_not_json() {
    let dir = tempfile::tempdir().unwrap();
    let (_hub, factory, hub_agent) = reviewer_rig(dir.path());
    factory
        .account("antigravity")
        .fail_next_turn(tamma_providers::driver::ProviderError::new(
            tamma_providers::driver::ErrorKind::Unknown,
            "Model is unavailable.",
        ));
    factory
        .account("claude-reviewer")
        .next_turn(spec::<TurnOutcome>(json!({"output": ""})));

    let req = AgentRequest {
        stage_id: Some("diff_review".into()),
        live_turn_id: None,
        approval_policy: Default::default(),
        cwd: None,
        review_authors: vec!["claude-author".into()],
        review_author_models: vec!["claude-opus-5-5".into()],
        review_author_reported_models: Vec::new(),
        sub_thread_id: "sub-mixed".into(),
        op_id: "op-mixed".into(),
        workflow_id: "wf-mixed".into(),
        project_id: "proj".into(),
        issue_id: "iss-1".into(),
        role: "reviewer".into(),
        action: "review".into(),
        document_type: K::Review,
        brief: "Review the diff.".into(),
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
    };
    let err = hub_agent
        .run(&req)
        .expect_err("mixed provider error + empty reply must return Err, not OUTPUT.NOT_JSON");
    assert!(
        err.message.contains("Model is unavailable"),
        "expected real provider error message, reason {:?}",
        err.reason
    );
}
