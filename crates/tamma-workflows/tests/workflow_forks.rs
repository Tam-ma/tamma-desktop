//! Workflow forks as Jev Choices (#204) on the workflow database: nothing changes while
//! acting is off; while it is on, Jev sees abstract state only, picks among the allowed steps,
//! falls back to the rule, and each fork is recorded once, by id, in the run's audit and
//! receipts.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use common::Harness;
use rusqlite::Connection;
use serde_json::Value;
use tamma_decide::{
    Answer, DecisionEngine, DecisionPoint, DecisionState, Evaluation, FailureClass, RulesEngine,
    StageKind, UsageScope,
};
use tamma_workflows::decision::{
    ForkAsk, ForkFacts, ForkSource, WorkflowFork, DECISION_MADE_EVENT, FORK_RECEIPT_SCOPE,
};

const CANARY: &str = "CANARY_FORK_7319";

/// An acting engine that answers the decision module's Choice with `pick` (or falls back when
/// `pick` is `None`), recording every state it was sent and every run it was charged to.
#[derive(Debug)]
struct Jev {
    acting: bool,
    pick: Option<&'static str>,
    states: Mutex<Vec<Value>>,
    usage: Mutex<Vec<UsageScope>>,
}

impl Jev {
    fn new(acting: bool, pick: Option<&'static str>) -> Arc<Self> {
        Arc::new(Self {
            acting,
            pick,
            states: Mutex::new(Vec::new()),
            usage: Mutex::new(Vec::new()),
        })
    }
    fn calls(&self) -> usize {
        self.states.lock().unwrap().len()
    }
}

impl DecisionEngine for Jev {
    fn decision_module_act_enabled(&self) -> bool {
        self.acting
    }
    fn evaluate(&self, point: &DecisionPoint, state: &DecisionState) -> Evaluation {
        self.states
            .lock()
            .unwrap()
            .push(serde_json::to_value(state).unwrap());
        let mut e = RulesEngine.evaluate(point, state);
        let Some(pick) = self.pick else {
            e.fallback_reason = Some("timeout".into());
            return e;
        };
        let choice = |c: &str| Answer::Choice {
            choice: c.into(),
            confidence: 0.9,
            probabilities: BTreeMap::from([(c.to_owned(), 0.95)]),
        };
        e.engine = "jev".into();
        e.fallback_reason = None;
        e.chosen_action = pick.into();
        e.answers = BTreeMap::from([
            ("escalate".to_owned(), choice("proceed")),
            ("choice".to_owned(), choice(pick)),
        ]);
        e
    }
    fn evaluate_in(
        &self,
        point: &DecisionPoint,
        state: &DecisionState,
        usage: &UsageScope,
    ) -> Evaluation {
        self.usage.lock().unwrap().push(usage.clone());
        self.evaluate(point, state)
    }
}

fn open_with(h: &Harness, jev: Arc<Jev>) -> tamma_workflows::Workflows {
    h.open();
    let mut cfg = h.config();
    cfg.ports.decisions = jev;
    let events = h.events.clone();
    tamma_workflows::Workflows::open(
        cfg,
        Arc::new(move |e: &tamma_workflows::WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap()
}

fn recovery() -> ForkAsk {
    ForkAsk::new(
        WorkflowFork::FailureRecovery,
        &["retry", "repair", "ask_person"],
        "repair",
    )
    .unwrap()
    .with_stage(Some(StageKind::Implement))
    .with_facts(ForkFacts {
        used: 1,
        cap: 1,
        failure_class: Some(FailureClass::Network),
        retryable: Some(true),
        ..ForkFacts::new(WorkflowFork::FailureRecovery)
    })
}

fn receipts(h: &Harness) -> Vec<(String, Value)> {
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let mut stmt = db
        .prepare("SELECT command_id, response FROM receipts WHERE scope = ?1 ORDER BY command_id")
        .unwrap();
    stmt.query_map([FORK_RECEIPT_SCOPE], |r| {
        Ok((
            r.get::<_, String>(0)?,
            serde_json::from_str(&r.get::<_, String>(1)?).unwrap(),
        ))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

#[test]
fn acting_off_takes_the_rule_and_records_nothing() {
    let h = Harness::new();
    let jev = Jev::new(false, Some("retry"));
    let wf = open_with(&h, jev.clone());
    let step = wf
        .workflow_fork(
            "proj-1",
            "wf-1",
            "wf-1:g1:implement:failure_recovery:op-1",
            &recovery(),
        )
        .unwrap();
    assert_eq!(step.choice, "repair");
    assert!(!step.by_jev());
    assert_eq!(jev.calls(), 0);
    assert!(receipts(&h).is_empty());
    assert!(h.events_of(DECISION_MADE_EVENT).is_empty());
}

#[test]
fn jev_picks_an_allowed_step_once_and_the_fork_is_recorded_by_id() {
    let h = Harness::new();
    let jev = Jev::new(true, Some("retry"));
    let wf = open_with(&h, jev.clone());
    let key = "wf-1:g1:implement:failure_recovery:op-1";
    let step = wf
        .workflow_fork("proj-1", "wf-1", key, &recovery())
        .unwrap();
    assert_eq!(step.choice, "retry");
    assert_eq!(step.source, ForkSource::Jev);

    // Abstract state only, and the call is the run's usage.
    let states = jev.states.lock().unwrap().clone();
    assert_eq!(states.len(), 1);
    assert_eq!(states[0]["kind"], "module");
    assert_eq!(states[0]["decision_kind"], "failure_recovery");
    assert_eq!(states[0]["fork"]["failure_class"], "network");
    let sent = states[0].to_string();
    assert!(!sent.contains("proj-1") && !sent.contains("wf-1"), "{sent}");
    let usage = jev.usage.lock().unwrap().clone();
    assert_eq!(usage[0].run_id.as_deref(), Some("wf-1"));
    assert_eq!(usage[0].project_id.as_deref(), Some("proj-1"));

    // One receipt and one audit, by id.
    let stored = receipts(&h);
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].0, key);
    assert_eq!(stored[0].1["choice"], "retry");
    assert_eq!(stored[0].1["rule"], "repair");
    assert_eq!(stored[0].1["source"], "jev");
    let audits = h.events_of(DECISION_MADE_EVENT);
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0]["decisionKind"], "failure_recovery");
    assert_eq!(audits[0]["actionId"], "workflow.fork.failure_recovery");
    assert_eq!(audits[0]["choice"], "retry");
    assert_eq!(audits[0]["runId"], "wf-1");
    assert_eq!(stored[0].1["auditId"], audits[0]["auditId"]);

    // Asked again (a restart, a stage that runs again): the same step, no second call.
    let again = wf
        .workflow_fork("proj-1", "wf-1", key, &recovery())
        .unwrap();
    assert_eq!(again, step);
    assert_eq!(jev.calls(), 1);
    assert_eq!(h.events_of(DECISION_MADE_EVENT).len(), 1);
}

#[test]
fn a_step_outside_the_allowed_ones_or_a_fallback_keeps_the_rule() {
    for pick in [Some("replan"), Some(CANARY), None] {
        let h = Harness::new();
        let jev = Jev::new(true, pick);
        let wf = open_with(&h, jev.clone());
        let step = wf
            .workflow_fork(
                "proj-1",
                "wf-1",
                "wf-1:g1:implement:failure_recovery:op-1",
                &recovery(),
            )
            .unwrap();
        assert_eq!(step.choice, "repair", "{pick:?}");
        assert_eq!(step.source, ForkSource::Rule, "{pick:?}");
        assert_eq!(jev.calls(), 1);
        // Still recorded, and nothing Jev answered leaks into the record.
        let stored = receipts(&h);
        assert_eq!(stored[0].1["source"], "rule");
        let audits = h.events_of(DECISION_MADE_EVENT);
        assert_eq!(audits.len(), 1);
        assert!(!audits[0].to_string().contains(CANARY));
        assert!(!stored[0].1.to_string().contains(CANARY));
    }
}

#[test]
fn a_spent_cap_leaves_one_step_and_jev_is_not_called() {
    let h = Harness::new();
    let jev = Jev::new(true, Some("once_more"));
    let wf = open_with(&h, jev.clone());
    let ask = ForkAsk::new(
        WorkflowFork::VerifyRepair,
        &["stop_and_ask"],
        "stop_and_ask",
    )
    .unwrap();
    let step = wf.workflow_fork("", "wf-2", "wf-2:verify", &ask).unwrap();
    assert_eq!(step.choice, "stop_and_ask");
    assert_eq!(jev.calls(), 0);
}

#[test]
fn a_stored_step_no_longer_allowed_fails_closed_to_the_rule() {
    let h = Harness::new();
    let jev = Jev::new(true, Some("retry"));
    let wf = open_with(&h, jev.clone());
    let key = "wf-1:g1:implement:failure_recovery:op-9";
    assert_eq!(
        wf.workflow_fork("proj-1", "wf-1", key, &recovery())
            .unwrap()
            .choice,
        "retry"
    );
    // The retry cap is now spent: the stored `retry` is not an allowed step any more.
    let capped = ForkAsk::new(
        WorkflowFork::FailureRecovery,
        &["repair", "ask_person"],
        "repair",
    )
    .unwrap();
    let again = wf.workflow_fork("proj-1", "wf-1", key, &capped).unwrap();
    assert_eq!(again.choice, "repair");
    assert_eq!(again.source, ForkSource::Rule);
    assert!(!again.by_jev());
    assert_eq!(jev.calls(), 1);
}
