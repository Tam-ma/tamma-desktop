//! P2 (clarity check) is permanently disabled for TypeSafe Jev so issue briefs and
//! findings never leave the device; planning keeps its normal local analyst turn.
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod common;

use common::{client, Home};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tamma_decide::{DecisionEngine, DecisionPoint, DecisionState, Evaluation, RulesEngine};
use tamma_workflows::ports::ScriptedAgent;

#[derive(Debug, Default)]
struct CountingDecisions {
    p2_calls: AtomicUsize,
}

impl DecisionEngine for CountingDecisions {
    fn configure(&self, point: &mut DecisionPoint) {
        if point.id == "P2" {
            self.p2_calls.fetch_add(1, Ordering::SeqCst);
        }
    }
    fn evaluate(&self, point: &DecisionPoint, state: &DecisionState) -> Evaluation {
        if point.id == "P2" {
            self.p2_calls.fetch_add(1, Ordering::SeqCst);
        }
        RulesEngine.evaluate(point, state)
    }
}

#[tokio::test]
async fn clarity_check_stays_local_and_never_calls_decision_engine() {
    let home = Home::new();
    let agent = ScriptedAgent::new();
    let decisions = Arc::new(CountingDecisions::default());
    let mut config = home.config();
    config.workflow_ports_injected = true;
    config.workflows.ports.agent = agent.clone();
    config.decision_engine = Some(decisions.clone());
    config.schedule_tick = None;
    let daemon = tammad::start(config).await.unwrap();
    let mut c = client(&daemon).await;
    c.call("governance.dial.set", json!({"value": 100}))
        .await
        .unwrap();
    let run: Value = c
        .call(
            "workflow.start",
            json!({
                "definition_id": "adl.plan",
                "issue_id": "ISSUE-4",
                "project_id": "test",
                "brief": "Show the sum in calc.rs."
            }),
        )
        .await
        .unwrap();
    assert_eq!(run["status"], "not_finished", "{run}");
    let analyst_turns = agent
        .calls()
        .iter()
        .filter(|r| r.action == "assess-ambiguity")
        .count();
    assert_eq!(analyst_turns, 1);
    assert_eq!(
        decisions.p2_calls.load(Ordering::SeqCst),
        0,
        "P2 must stay permanently disabled and never call the decision engine"
    );
    daemon.shutdown().await;
}
