//! Failure decisions cross the lifecycle journal, the workflow inbox and restart.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use common::{pending_task, respond, status, Harness};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use tamma_decide::{
    Answer, DecisionEngine, DecisionMode, DecisionPoint, DecisionState, Evaluation, RulesEngine,
};
use tamma_workflows::documents::DocumentTypeKey;
use tamma_workflows::ports::{PortError, Scripted};
use tamma_workflows::Workflows;

#[derive(Debug)]
struct FailureChoice(&'static str);

impl DecisionEngine for FailureChoice {
    fn configure(&self, point: &mut DecisionPoint) {
        if point.id == "P6" {
            point.mode = DecisionMode::Act;
        }
    }

    fn evaluate(&self, point: &DecisionPoint, state: &DecisionState) -> Evaluation {
        let mut evaluation = RulesEngine.evaluate(point, state);
        if point.id == "P6" {
            let answers = BTreeMap::from([(
                "failure_kind".into(),
                Answer::Choice {
                    choice: self.0.into(),
                    probabilities: BTreeMap::from([(self.0.into(), 1.0)]),
                    confidence: 1.0,
                },
            )]);
            if let Some(candidate) = point.map_action.unwrap()(point, &answers) {
                evaluation.chosen_action = candidate.action;
            }
        }
        evaluation
    }
}

fn open(h: &Harness, choice: &'static str) -> Workflows {
    let mut cfg = h.config();
    cfg.ports.decisions = Arc::new(FailureChoice(choice));
    common::open_after_tutorial(cfg, tamma_workflows::null_sink()).unwrap()
}

fn fail_turn(h: &Harness, reason: &str, outcome_unknown: bool) {
    let error = PortError {
        reason: Some(reason.into()),
        outcome_unknown,
        ..PortError::retryable("The account is unavailable")
    };
    h.agent
        .push(DocumentTypeKey::TriageDecision, Scripted::Fail(error));
}

fn triage_turns(h: &Harness) -> usize {
    h.agent
        .calls()
        .iter()
        .filter(|c| c.document_type == DocumentTypeKey::TriageDecision)
        .count()
}

fn start(wf: &Workflows) -> Value {
    wf.workflow_start(
        json!({"project_id":"shop","definition_id":"adl.triage","brief":"Review invoices."}),
        "local:test",
    )
    .unwrap()
}

#[test]
fn only_a_retryable_failure_with_a_known_outcome_gets_one_more_dispatch() {
    for (choice, code, unknown, expected) in [
        ("transient-retry", "unavailable", false, 2),
        ("transient-retry", "rate_limited", false, 2),
        ("transient-retry", "rate_limited", true, 1),
        ("transient-retry", "auth_expired", false, 1),
        ("stop", "unavailable", false, 1),
        ("unrecognized", "unavailable", false, 1),
    ] {
        let h = Harness::new();
        let wf = open(&h, choice);
        fail_turn(&h, code, unknown);
        fail_turn(&h, code, unknown);
        let run = start(&wf);
        let id = run["workflow_id"].as_str().unwrap();
        assert_eq!(run["status"], "failed", "{run}");
        assert_eq!(run["escalation"]["code"], code);
        assert_eq!(open(&h, choice).drive(id).unwrap(), "failed");
        assert_eq!(triage_turns(&h), expected, "{choice} {code} {unknown}");
    }
}

#[test]
fn a_failure_question_survives_restart_and_its_answer_controls_the_next_turn() {
    for (code, response) in [
        ("auth_expired", "accept"),
        ("provider_turn.no_ready_provider", "reject"),
    ] {
        let h = Harness::new();
        let wf = open(&h, "needs-user");
        fail_turn(&h, code, false);
        let run = start(&wf);
        let id = run["workflow_id"].as_str().unwrap();
        assert_eq!(run["status"], "waiting", "{run}");
        let card = pending_task(&wf, id);
        assert_eq!(card["reason"], code);
        assert_eq!(card["subject"]["stage_id"], "triage");
        drop(wf);
        let wf = open(&h, "needs-user");
        assert_eq!(wf.drive(id).unwrap(), "waiting");
        assert_eq!(pending_task(&wf, id)["task_id"], card["task_id"]);
        assert_eq!(triage_turns(&h), 1);
        respond(&wf, &card, response, json!({}));
        let saved = status(&wf, id);
        if response == "accept" {
            assert!(triage_turns(&h) > 1, "{saved}");
            assert!(saved["escalation"].get("failure_bookmark").is_none());
        } else {
            assert_eq!(triage_turns(&h), 1);
            assert_eq!(saved["status"], "failed", "{saved}");
            assert_eq!(saved["escalation"]["code"], code);
        }
    }
}
