//! Integration tests verifying `route_acceptance` and human task resolutions run
//! through the shared [`tamma_workflows::decision::DecisionModule`], emit
//! `DECISION.AUDIT.MADE` with abstract-only fields and closed reason codes, and
//! preserve today's exact acceptance and per-project orchestrator (#117) behaviour.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{pending_task, respond, Harness};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;
use tamma_decide::{Answer, DecisionEngine, DecisionPoint, DecisionState, Evaluation};
use tamma_workflows::decision::{
    forecast_planned_actions, planned_action_from_catalog, DecisionKind, PlanVerdict,
    DECISION_MADE_EVENT,
};
use tamma_workflows::governance::{shipped_catalog, AutonomyPolicy};

#[test]
fn route_acceptance_emits_abstract_decision_audit_and_preserves_behaviour() {
    const BRIEF_CANARY: &str = "CANARY_BRIEF_SECRET_DO_NOT_AUDIT";
    let h = Harness::new();
    let wf = h.open();

    // Dial 40:
    // - Findings (v2 level 35) <= 40 -> self-accepts (automated)
    // - AmbiguityAssessment (v2 level 35) <= 40 -> self-accepts (automated)
    // - Plan (v2 level 45) > 40 -> escalates to human task
    wf.governance_dial_set(json!({"value": 40}), "local:test")
        .unwrap();
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "ISSUE-42",
                "project_id": "proj-decision",
                "brief": format!("Implement feature with secret {BRIEF_CANARY}"),
            }),
            "local:test",
        )
        .unwrap();
    assert_eq!(started["status"], "waiting", "{started}");
    let workflow_id = started["workflow_id"].as_str().unwrap();

    // Verify existing human task behavior is unchanged.
    let task = pending_task(&wf, workflow_id);
    assert_eq!(task["kind"], "acceptance");
    assert_eq!(task["action_key"], "document-type:plan");
    assert_eq!(task["reason"], "below autonomy threshold");

    // Inspect emitted DECISION.AUDIT.MADE events.
    let audits = h.events_of(DECISION_MADE_EVENT);
    assert!(
        audits.len() >= 3,
        "expected audit events for findings, ambiguity, and plan: {audits:?}"
    );

    let findings_audit = audits
        .iter()
        .find(|e| e["actionId"] == "doc.accept.findings")
        .expect("findings decision audit");
    assert!(findings_audit.get("kind").is_none());
    assert_eq!(findings_audit["projectId"], "proj-decision");
    assert_eq!(findings_audit["runId"], workflow_id);
    assert_eq!(findings_audit["decisionKind"], "review_acceptance");
    assert!(findings_audit["actionLabel"]
        .as_str()
        .is_some_and(|s| !s.is_empty()));
    assert_eq!(findings_audit["level"], 35);
    assert_eq!(findings_audit["dial"], 40);
    assert_eq!(findings_audit["outcome"], "proceed");
    assert_eq!(findings_audit["escalate"], false);
    assert_eq!(findings_audit["choice"], "accept");
    assert_eq!(findings_audit["reasonCode"], "within_dial");
    assert_eq!(findings_audit["decider"], "rules");

    let plan_audit = audits
        .iter()
        .find(|e| e["actionId"] == "doc.accept.plan")
        .expect("plan decision audit");
    assert_eq!(plan_audit["projectId"], "proj-decision");
    assert_eq!(plan_audit["runId"], workflow_id);
    assert_eq!(plan_audit["decisionKind"], "plan_acceptance");
    assert!(plan_audit["actionLabel"]
        .as_str()
        .is_some_and(|s| !s.is_empty()));
    assert_eq!(plan_audit["level"], 45);
    assert_eq!(plan_audit["dial"], 40);
    assert_eq!(plan_audit["outcome"], "escalate");
    assert_eq!(plan_audit["escalate"], true);
    assert_eq!(plan_audit["reasonCode"], "exceeds_dial");
    assert!(
        plan_audit.get("choice").is_none(),
        "escalated audit event must omit null choice: {plan_audit}"
    );
    assert_eq!(plan_audit["decider"], "rules");

    // Verify PR #117 per-project principal was preserved on self-accepted documents.
    let accepted = h.events_of("DOCUMENT.ACCEPT.RECORDED");
    assert!(
        accepted.iter().any(|e| {
            e["accepted_by"]
                .as_str()
                .is_some_and(|p| p.starts_with("orc:proj-decision:"))
        }),
        "expected per-project orc principal from #117: {accepted:?}"
    );

    // Human resolution completes the workflow and records a `user` audit event.
    let done = respond(&wf, &task, "accept", json!({}));
    common::assert_ended(&common::status(
        &wf,
        done["workflow"]["workflow_id"].as_str().unwrap(),
    ));

    let all_audits = h.events_of(DECISION_MADE_EVENT);
    let human_audit = all_audits
        .iter()
        .find(|e| e["actionId"] == "doc.accept.plan" && e["decider"] == "user")
        .expect("human acceptance resolution audit");
    assert_eq!(human_audit["projectId"], "proj-decision");
    assert_eq!(human_audit["outcome"], "proceed");
    assert_eq!(human_audit["escalate"], false);
    assert_eq!(human_audit["choice"], "accept");
    assert_eq!(human_audit["reasonCode"], "human_resolved");

    // Concrete brief text must never appear in any decision audit event.
    for a in &all_audits {
        let raw = serde_json::to_string(a).unwrap();
        assert!(
            !raw.contains(BRIEF_CANARY),
            "concrete brief leaked into decision audit: {raw}"
        );
    }
}

#[test]
fn route_acceptance_honours_human_acceptor_override_via_decision_module() {
    let h = Harness::new();
    let wf = h.open();
    // Raise dial to 100, but require Human acceptor on Plan.
    wf.governance_dial_set(
        json!({
            "value": 100,
            "document_overrides": [
                {"documentType": "plan", "acceptor": "human"}
            ]
        }),
        "local:test",
    )
    .unwrap();

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "ISSUE-43",
                "project_id": "proj-override",
            }),
            "local:test",
        )
        .unwrap();
    assert_eq!(started["status"], "waiting", "{started}");

    let audits = h.events_of(DECISION_MADE_EVENT);
    let plan_audit = audits
        .iter()
        .find(|e| e["actionId"] == "doc.accept.plan")
        .expect("plan decision audit");
    assert_eq!(plan_audit["dial"], 100);
    assert_eq!(plan_audit["level"], 45);
    assert_eq!(plan_audit["outcome"], "escalate");
    assert_eq!(plan_audit["escalate"], true);
    assert_eq!(plan_audit["reasonCode"], "policy_human_required");
    assert_eq!(plan_audit["decider"], "rules");
}

#[derive(Debug)]
struct EscalatingJevEngine {
    acting: bool,
    fail: bool,
}

impl DecisionEngine for EscalatingJevEngine {
    fn decision_module_act_enabled(&self) -> bool {
        self.acting
    }

    fn evaluate(&self, point: &DecisionPoint, _state: &DecisionState) -> Evaluation {
        if self.fail {
            return Evaluation {
                point_id: point.id.clone(),
                inputs_hash: "fake".into(),
                answers: BTreeMap::new(),
                option_order: BTreeMap::new(),
                chosen_action: "baseline".into(),
                engine: "rules".into(),
                fallback_reason: Some("offline".into()),
                model: None,
                latency_ms: 1,
                input_tokens: 0,
                output_tokens: None,
                cost_usd: 0.0,
            };
        }
        let mut answers = BTreeMap::new();
        answers.insert(
            "escalate".into(),
            Answer::Choice {
                choice: "escalate".into(),
                confidence: 0.9,
                probabilities: BTreeMap::from([("proceed".into(), 0.1), ("escalate".into(), 0.9)]),
            },
        );
        Evaluation {
            point_id: point.id.clone(),
            inputs_hash: "fake".into(),
            answers,
            option_order: BTreeMap::new(),
            chosen_action: "escalate".into(),
            engine: "jev".into(),
            fallback_reason: None,
            model: Some("jev-1.14.0".into()),
            latency_ms: 5,
            input_tokens: 20,
            output_tokens: None,
            cost_usd: 0.0,
        }
    }
}

#[test]
fn route_acceptance_uses_acting_jev_to_tighten_and_falls_back_on_error() {
    // 1. Acting Jev tightens Findings (level 75 <= dial 75) from self-accept -> escalate.
    let h = Harness::new();
    let mut cfg = h.config();
    cfg.ports.decisions = Arc::new(EscalatingJevEngine {
        acting: true,
        fail: false,
    });
    let evs = h.events.clone();
    let wf = common::open_after_tutorial(
        cfg,
        Arc::new(move |e: &tamma_workflows::WorkflowEvent| {
            evs.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "ISSUE-JEV-1",
                "project_id": "proj-jev",
            }),
            "local:test",
        )
        .unwrap();
    assert_eq!(started["status"], "waiting");
    let workflow_id = started["workflow_id"].as_str().unwrap();

    // Findings was tightened to a human task by fast_decisions instead of self-accepting!
    let task = pending_task(&wf, workflow_id);
    assert_eq!(task["action_key"], "document-type:findings");

    let audits = h.events_of(DECISION_MADE_EVENT);
    let findings_audit = audits
        .iter()
        .find(|e| e["actionId"] == "doc.accept.findings")
        .expect("findings decision audit");
    assert_eq!(findings_audit["escalate"], true);
    assert_eq!(findings_audit["decider"], "fast_decisions");
    assert_eq!(findings_audit["reasonCode"], "fast_decisions_tightened");

    // 2. When acting Jev fails/offline, route_acceptance falls back silently to rules (self-accepts Findings).
    let h2 = Harness::new();
    let mut cfg2 = h2.config();
    cfg2.ports.decisions = Arc::new(EscalatingJevEngine {
        acting: true,
        fail: true,
    });
    let evs2 = h2.events.clone();
    let wf2 = common::open_after_tutorial(
        cfg2,
        Arc::new(move |e: &tamma_workflows::WorkflowEvent| {
            evs2.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    // Dial 40: findings (35) self-accepts via rules fallback; plan (45) pauses for human review.
    wf2.governance_dial_set(json!({"value": 40}), "local:test")
        .unwrap();

    let started2 = wf2
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "ISSUE-JEV-2",
                "project_id": "proj-jev-fallback",
            }),
            "local:test",
        )
        .unwrap();
    assert_eq!(started2["status"], "waiting");
    let wf2_id = started2["workflow_id"].as_str().unwrap();
    // Findings self-accepted via rules fallback; workflow paused at Plan (v2 level 45 > dial 40).
    let task2 = pending_task(&wf2, wf2_id);
    assert_eq!(task2["action_key"], "document-type:plan");

    let audits2 = h2.events_of(DECISION_MADE_EVENT);
    let findings_audit2 = audits2
        .iter()
        .find(|e| e["actionId"] == "doc.accept.findings")
        .expect("findings fallback audit");
    assert_eq!(findings_audit2["escalate"], false);
    assert_eq!(findings_audit2["choice"], "accept");
    assert_eq!(findings_audit2["decider"], "rules");
    assert_eq!(findings_audit2["reasonCode"], "fast_decisions_fallback");
}

#[test]
fn forecast_planned_actions_uses_catalog_thresholds_without_auditing() {
    let catalog = shipped_catalog();
    let policy = AutonomyPolicy::default();
    // Dial 40: fs.read (1) auto-runs; doc.accept.plan (45) and forge.pr.merge.default (95) pause.
    let dial = 40;
    let plan = vec![
        planned_action_from_catalog(
            "Read files",
            DecisionKind::ToolApproval,
            catalog,
            &policy,
            "tool:file_read",
            dial,
        ),
        planned_action_from_catalog(
            "Accept plan",
            DecisionKind::PlanAcceptance,
            catalog,
            &policy,
            "document-type:plan",
            dial,
        ),
        planned_action_from_catalog(
            "Merge PR",
            DecisionKind::ToolApproval,
            catalog,
            &policy,
            "effect:forge.pr.merge",
            dial,
        ),
    ];

    let forecast = forecast_planned_actions(dial, &plan);
    assert_eq!(forecast.verdict, PlanVerdict::AutomaticWithPauses);
    assert_eq!(forecast.pause_steps(), vec!["Accept plan", "Merge PR"]);
    assert_eq!(
        forecast.summary(),
        "Automatic with pauses at: Accept plan, Merge PR"
    );
}

#[derive(Debug)]
struct FlipPlanToHumanDuringEval {
    workflows: Arc<std::sync::OnceLock<Arc<tamma_workflows::Workflows>>>,
    flipped: std::sync::atomic::AtomicBool,
}

impl DecisionEngine for FlipPlanToHumanDuringEval {
    fn decision_module_act_enabled(&self) -> bool {
        true
    }

    fn evaluate(&self, point: &DecisionPoint, state: &DecisionState) -> Evaluation {
        if let DecisionState::Module(m) = state {
            if m.decision_kind == DecisionKind::PlanAcceptance
                && !self.flipped.swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                // Simulate a concurrent governance change while the remote Jev call is in flight:
                // dial stays unchanged at 85, while Plan's acceptor flips to Human.
                let wf = self.workflows.get().expect("workflows handle installed");
                wf.governance_dial_set(
                    json!({
                        "value": 85,
                        "document_overrides": [
                            {"documentType": "plan", "acceptor": "human"}
                        ]
                    }),
                    "local:test",
                )
                .unwrap();
            }
        }
        let mut answers = BTreeMap::new();
        answers.insert(
            "escalate".into(),
            Answer::Choice {
                choice: "proceed".into(),
                confidence: 0.95,
                probabilities: BTreeMap::from([
                    ("proceed".into(), 0.95),
                    ("escalate".into(), 0.05),
                ]),
            },
        );
        answers.insert(
            "choice".into(),
            Answer::Choice {
                choice: "accept".into(),
                confidence: 0.95,
                probabilities: BTreeMap::from([
                    ("accept".into(), 0.95),
                    ("request_revision".into(), 0.05),
                ]),
            },
        );
        Evaluation {
            point_id: point.id.clone(),
            inputs_hash: "fake".into(),
            answers,
            option_order: BTreeMap::new(),
            chosen_action: "accept".into(),
            engine: "jev".into(),
            fallback_reason: None,
            model: Some("jev-1.14.0".into()),
            latency_ms: 5,
            input_tokens: 20,
            output_tokens: None,
            cost_usd: 0.0,
        }
    }
}

#[test]
fn route_acceptance_discards_stale_jev_when_policy_acceptor_flips_mid_call() {
    let h = Harness::new();
    let wf_slot = Arc::new(std::sync::OnceLock::new());
    let engine = Arc::new(FlipPlanToHumanDuringEval {
        workflows: wf_slot.clone(),
        flipped: std::sync::atomic::AtomicBool::new(false),
    });
    let mut cfg = h.config();
    cfg.ports.decisions = engine.clone();
    let evs = h.events.clone();
    let wf = Arc::new(
        common::open_after_tutorial(
            cfg,
            Arc::new(move |e: &tamma_workflows::WorkflowEvent| {
                evs.lock().unwrap().push(e.clone());
                Ok(())
            }),
        )
        .unwrap(),
    );
    wf_slot.set(wf.clone()).unwrap();

    // Start at dial 85 so Plan (level 80) would normally self-accept before Jev returns.
    wf.governance_dial_set(json!({"value": 85}), "local:test")
        .unwrap();

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "ISSUE-RACE-1",
                "project_id": "proj-race",
            }),
            "local:test",
        )
        .unwrap();
    assert!(
        engine.flipped.load(std::sync::atomic::Ordering::SeqCst),
        "Jev evaluation hook must have run on PlanAcceptance"
    );
    assert_eq!(
        started["status"], "waiting",
        "Plan must NOT self-accept after acceptor flipped to Human mid-call: {started}"
    );
    let workflow_id = started["workflow_id"].as_str().unwrap();
    let task = pending_task(&wf, workflow_id);
    assert_eq!(task["action_key"], "document-type:plan");

    let audits = h.events_of(DECISION_MADE_EVENT);
    let plan_audit = audits
        .iter()
        .find(|e| e["actionId"] == "doc.accept.plan")
        .expect("plan decision audit");
    assert_eq!(plan_audit["outcome"], "escalate");
    assert_eq!(plan_audit["escalate"], true);
    assert_eq!(plan_audit["decider"], "rules");
    assert_eq!(plan_audit["reasonCode"], "policy_human_required");
}
