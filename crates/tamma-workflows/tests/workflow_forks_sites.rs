//! Workflow forks (#204) at their real sites: when Jev settles a fork, the older point (P6)
//! is never asked as well, even when Jev's step is the rule's own.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use common::Harness;
use serde_json::{json, Value};
use tamma_decide::{
    Answer, DecisionEngine, DecisionMode, DecisionPoint, DecisionState, Evaluation, RulesEngine,
    DECISION_MODULE_POINT_ID,
};
use tamma_workflows::documents::DocumentTypeKey;
use tamma_workflows::ports::{PortError, Scripted};
use tamma_workflows::Workflows;

/// Acting Jev: the decision module gets `fork`; P6, were it asked, would retry.
#[derive(Debug)]
struct Jev {
    fork: &'static str,
    points: Mutex<Vec<String>>,
}

impl DecisionEngine for Jev {
    fn decision_module_act_enabled(&self) -> bool {
        true
    }
    fn configure(&self, point: &mut DecisionPoint) {
        point.mode = DecisionMode::Act;
    }
    fn evaluate(&self, point: &DecisionPoint, state: &DecisionState) -> Evaluation {
        self.points.lock().unwrap().push(point.id.clone());
        let mut e = RulesEngine.evaluate(point, state);
        let choice = |c: &str| Answer::Choice {
            choice: c.into(),
            confidence: 1.0,
            probabilities: BTreeMap::from([(c.to_owned(), 1.0)]),
        };
        if point.id == DECISION_MODULE_POINT_ID {
            e.engine = "jev".into();
            e.fallback_reason = None;
            e.chosen_action = self.fork.into();
            e.answers = BTreeMap::from([
                ("escalate".to_owned(), choice("proceed")),
                ("choice".to_owned(), choice(self.fork)),
            ]);
        } else if point.id == "P6" {
            let answers = BTreeMap::from([("failure_kind".to_owned(), choice("transient-retry"))]);
            if let Some(c) = point.map_action.unwrap()(point, &answers) {
                e.chosen_action = c.action;
            }
        }
        e
    }
}

fn open(h: &Harness, jev: Arc<Jev>) -> Workflows {
    let mut cfg = h.config();
    cfg.ports.decisions = jev;
    common::open_after_tutorial(cfg, tamma_workflows::null_sink()).unwrap()
}

fn fail_turn(h: &Harness) {
    let error = PortError {
        reason: Some("unavailable".into()),
        outcome_unknown: false,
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
fn jev_settling_recovery_on_repair_never_asks_p6() {
    let h = Harness::new();
    let jev = Arc::new(Jev {
        fork: "repair",
        points: Mutex::new(Vec::new()),
    });
    let wf = open(&h, jev.clone());
    fail_turn(&h);
    fail_turn(&h);
    let run = start(&wf);
    assert_eq!(run["status"], "failed", "{run}");
    // P6 would have retried; the fork's `repair` (the rule's step) stands, with no retry.
    assert_eq!(triage_turns(&h), 1);
    let points = jev.points.lock().unwrap().clone();
    assert!(!points.iter().any(|p| p == "P6"), "{points:?}");
    assert!(points.iter().any(|p| p == DECISION_MODULE_POINT_ID));
}

#[test]
fn jev_choosing_retry_dispatches_the_step_once_more() {
    let h = Harness::new();
    let jev = Arc::new(Jev {
        fork: "retry",
        points: Mutex::new(Vec::new()),
    });
    let wf = open(&h, jev.clone());
    fail_turn(&h);
    fail_turn(&h);
    let run = start(&wf);
    assert_eq!(run["status"], "failed", "{run}");
    // One retry per failed operation: the retry cap holds.
    assert_eq!(triage_turns(&h), 2);
}
