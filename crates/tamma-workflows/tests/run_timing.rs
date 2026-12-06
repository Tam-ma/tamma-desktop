//! A run's timing can be read from its events: each stage's start and completion, each repair
//! round's start and end with the turn it asked for, and who answered each card.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{pending_task, respond, Harness};
use serde_json::{json, Value};
use tamma_workflows::documents::DocumentTypeKey as K;
use tamma_workflows::ports::{PortError, Scripted};

fn start(wf: &tamma_workflows::Workflows, def: &str) -> Value {
    wf.workflow_start(
        json!({"definition_id": def, "issue_id": "ISSUE-1", "project_id": "proj", "brief": "Add rate limiting."}),
        "local:test",
    )
    .unwrap()
}

#[test]
fn every_stage_starts_once_before_it_completes_and_a_repair_round_ends_with_its_turn() {
    let h = Harness::new();
    let wf = h.open();
    // Dial 40: findings self-accept; the plan goes to the person.
    wf.governance_dial_set(json!({"value": 40}), "local:test")
        .unwrap();
    // Research: one invalid production, then a valid repair.
    h.agent
        .push_body(K::Findings, json!({"findings": "not an array"}));
    let s = start(&wf, "adl.plan");
    let id = s["workflow_id"].as_str().unwrap().to_owned();
    let task = pending_task(&wf, &id);
    respond(&wf, &task, "accept", json!({}));

    // Stages: one start each, in order, each before its completion.
    let events = h.events.lock().unwrap().clone();
    let at = |ty: &str, stage: &str| {
        events
            .iter()
            .position(|e| e.event_type == ty && e.payload["stage_id"] == stage)
    };
    let started = h.events_of("WORKFLOW.STAGE.STARTED");
    let completed = h.events_of("WORKFLOW.STAGE.COMPLETED");
    assert!(!completed.is_empty());
    for done in &completed {
        let stage = done["stage_id"].as_str().unwrap();
        let starts: Vec<_> = started.iter().filter(|s| s["stage_id"] == stage).collect();
        assert_eq!(starts.len(), 1, "one start for {stage}: {started:?}");
        assert_eq!(starts[0]["stage_index"], done["stage_index"]);
        assert_eq!(starts[0]["workflow_id"], id.as_str());
        assert!(
            at("WORKFLOW.STAGE.STARTED", stage) < at("WORKFLOW.STAGE.COMPLETED", stage),
            "{stage} starts before it completes"
        );
    }
    let research = started
        .iter()
        .find(|s| s["stage_id"] == "research")
        .unwrap();
    assert_eq!(research["actor"], "agent");
    assert_eq!(research["role"], "researcher");

    // The repair round: requested, then ended by the turn it asked for.
    let requested = h.events_of("WORKFLOW.LIFECYCLE.REPAIR_REQUESTED");
    let ended = h.events_of("WORKFLOW.LIFECYCLE.REPAIR_ENDED");
    assert_eq!(requested.len(), 1);
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(ended[0]["outcome"], "repaired");
    assert_eq!(ended[0]["run_id"], requested[0]["run_id"]);
    assert_eq!(ended[0]["repair_attempt"], 1);
    assert!(
        at("WORKFLOW.LIFECYCLE.REPAIR_REQUESTED", "research")
            < at("WORKFLOW.LIFECYCLE.REPAIR_ENDED", "research")
    );
    let repair_turn = h
        .agent
        .calls()
        .into_iter()
        .filter(|c| c.document_type == K::Findings)
        .nth(1)
        .unwrap();
    assert_eq!(
        ended[0]["step_id"].as_str(),
        repair_turn.op_id.strip_prefix(&format!("{id}:")),
        "the repair turn's step"
    );

    // The repair turn ran the step again, and says why.
    let reruns = h.events_of("WORKFLOW.LIFECYCLE.STEP_RERUN");
    assert_eq!(reruns.len(), 1, "{reruns:?}");
    assert_eq!(reruns[0]["reason"], "repair");
    assert_eq!(reruns[0]["stage_id"], "research");
    assert_eq!(reruns[0]["repair_attempt"], 1);
    assert_eq!(reruns[0]["run_id"], ended[0]["run_id"]);
    assert_eq!(reruns[0]["origin"], "direct");
    assert_eq!(reruns[0]["step_id"], ended[0]["step_id"]);

    // Who answered each card: rules accepted the findings, the person the plan.
    let consumed = h.events_of("WORKFLOW.BOOKMARK.CONSUMED");
    assert!(
        consumed.iter().any(|c| c["answered_by"] == "rules"),
        "{consumed:?}"
    );
    assert!(
        consumed.iter().any(|c| c["answered_by"] == "person"),
        "{consumed:?}"
    );
    assert!(consumed.iter().all(|c| c["answered_by"].is_string()));
}

#[test]
fn a_repair_round_that_fails_again_and_runs_out_says_so() {
    let h = Harness::new();
    let wf = h.open();
    for _ in 0..3 {
        h.agent.push_body(K::TriageDecision, json!({"bogus": true}));
    }
    let s = start(&wf, "adl.triage");
    assert_eq!(s["status"], "waiting", "{s}");
    let outcomes: Vec<_> = h
        .events_of("WORKFLOW.LIFECYCLE.REPAIR_ENDED")
        .iter()
        .map(|e| e["outcome"].clone())
        .collect();
    assert_eq!(outcomes, vec![json!("failed_again"), json!("exhausted")]);
}

#[test]
fn a_repair_turn_that_asks_the_person_fails_or_is_cancelled_ends_its_round_there() {
    use tamma_workflows::ports::TURN_CANCELLED;
    let cancelled = PortError {
        reason: Some(TURN_CANCELLED.into()),
        ..PortError::fatal("the turn was stopped")
    };
    let cases = [
        (
            Scripted::Body(json!({"needsPerson": "Which queue should this go to?"})),
            "needs_person",
        ),
        (
            Scripted::Fail(PortError::fatal("the provider exited")),
            "failed",
        ),
        (Scripted::Fail(cancelled), "cancelled"),
    ];
    for (repair_turn, outcome) in cases {
        let h = Harness::new();
        let wf = h.open();
        h.agent.push_body(K::TriageDecision, json!({"bogus": true}));
        h.agent.push(K::TriageDecision, repair_turn);
        let _ = wf.workflow_start(
            json!({"definition_id": "adl.triage", "issue_id": "ISSUE-1", "project_id": "proj", "brief": "Add rate limiting."}),
            "local:test",
        );
        let requested = h.events_of("WORKFLOW.LIFECYCLE.REPAIR_REQUESTED");
        let ended = h.events_of("WORKFLOW.LIFECYCLE.REPAIR_ENDED");
        assert_eq!(requested.len(), 1, "{outcome}: {requested:?}");
        assert_eq!(ended.len(), 1, "{outcome}: {ended:?}");
        assert_eq!(ended[0]["outcome"], outcome);
        assert_eq!(ended[0]["run_id"], requested[0]["run_id"]);
        assert_eq!(ended[0]["repair_attempt"], 1);
        let step = ended[0]["step_id"].as_str().unwrap();
        assert!(step.ends_with(":produce:r0:a1"), "{outcome}: {step}");
    }
}

#[test]
fn a_plan_revised_after_review_runs_again_for_the_revision() {
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 40}), "local:test")
        .unwrap();
    h.agent.push(K::Review, Scripted::Review {
        verdict: "request_changes".into(),
        issues: vec![json!({"id": "i-1", "severity": "major", "category": "correctness", "description": "Missing rollback task.", "proposedAction": "Add a rollback task."})],
    });
    let s = start(&wf, "adl.plan");
    assert_eq!(s["status"], "waiting", "{s}");
    let reruns = h.events_of("WORKFLOW.LIFECYCLE.STEP_RERUN");
    assert_eq!(reruns.len(), 1, "{reruns:?}");
    assert_eq!(reruns[0]["reason"], "revision_requested");
    assert_eq!(reruns[0]["stage_id"], "plan");
    assert_eq!(reruns[0]["round"], 1);
    assert_eq!(reruns[0]["repair_attempt"], 0);
    let revision = h
        .agent
        .calls()
        .into_iter()
        .filter(|c| c.document_type == K::Plan)
        .nth(1)
        .unwrap();
    let id = s["workflow_id"].as_str().unwrap();
    assert_eq!(
        reruns[0]["step_id"].as_str(),
        revision.op_id.strip_prefix(&format!("{id}:"))
    );
}

#[test]
fn a_failed_stage_the_person_resumes_starts_again_and_its_turn_says_why() {
    let h = Harness::new();
    let wf = h.open();
    h.agent.push(
        K::TriageDecision,
        Scripted::Fail(PortError::fatal("the provider exited")),
    );
    let s = start(&wf, "adl.triage");
    let id = s["workflow_id"].as_str().unwrap().to_owned();
    assert_eq!(common::status(&wf, &id)["status"], "failed", "{s}");
    let starts = |stage: &str| -> Vec<Value> {
        h.events_of("WORKFLOW.STAGE.STARTED")
            .into_iter()
            .filter(|e| e["stage_id"] == stage)
            .collect()
    };
    let stage = h.events_of("WORKFLOW.STAGE.STARTED")[0]["stage_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(starts(&stage).len(), 1);
    assert!(starts(&stage)[0].get("attempt").is_none());

    wf.workflow_resume(json!({"workflow_id": id}), "local:test")
        .unwrap();
    let again = starts(&stage);
    assert_eq!(again.len(), 2, "{again:?}");
    assert_eq!(again[1]["attempt"], 2);
    assert_eq!(again[1]["reason"], "resumed_after_failure");
    let reruns = h.events_of("WORKFLOW.LIFECYCLE.STEP_RERUN");
    assert_eq!(reruns.len(), 1, "{reruns:?}");
    assert_eq!(reruns[0]["reason"], "resumed");
    assert_eq!(reruns[0]["stage_id"], stage.as_str());
}
