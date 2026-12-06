//! A run's timing can be read from its events: each stage's start and completion, each repair
//! round's start and end with the turn it asked for, and who answered each card.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{pending_task, respond, Harness};
use serde_json::{json, Value};
use tamma_workflows::documents::DocumentTypeKey as K;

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
