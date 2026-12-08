//! P2 (clarity check): in `full` context mode Jev reads the issue brief as untrusted data
//! and, acting on a confident answer, writes the ambiguity assessment in place of the
//! analyst's turn (its text is built by code). In `abstract` mode, or on an error or low
//! confidence, planning keeps its normal local analyst turn.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod common;

use common::{client, Home};
use serde_json::{json, Value};
use std::sync::{atomic::Ordering, Arc};
use tamma_decide::{point_text, ContextMode};
use tamma_workflows::ports::ScriptedAgent;

const BRIEF: &str = "Show the sum in calc.rs.";

fn jev() -> common::ScriptedJev {
    common::ScriptedJev::new("P2", "clarity", &point_text::P2_OPTIONS)
}

/// Plans `BRIEF` with `jev` as the decision engine; returns the analyst's turn count.
async fn plan(jev: Arc<common::ScriptedJev>) -> usize {
    let home = Home::new();
    let agent = ScriptedAgent::new();
    let mut config = home.config();
    config.workflow_ports_injected = true;
    config.workflows.ports.agent = agent.clone();
    config.decision_engine = Some(jev);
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
                "brief": BRIEF
            }),
        )
        .await
        .unwrap();
    common::assert_ended(&run);
    daemon.shutdown().await;
    agent
        .calls()
        .iter()
        .filter(|r| r.action == "assess-ambiguity")
        .count()
}

#[tokio::test]
async fn a_confident_plan_answer_replaces_the_analyst_turn() {
    let mut scripted = jev();
    scripted.answer = Some(("plan", 0.95));
    let jev = Arc::new(scripted);
    assert_eq!(plan(jev.clone()).await, 0);
    // The brief went only as P2's untrusted context.
    let calls = jev.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    let context = calls[0].clone().expect("context");
    assert_eq!(context.field_names().collect::<Vec<_>>(), ["issue"]);
    assert_eq!(context.get("issue"), Some(BRIEF));
    assert_eq!(jev.changed.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn abstract_mode_errors_and_low_confidence_keep_the_analyst_turn() {
    for (n, (context_mode, answer, fallback)) in [
        (ContextMode::Abstract, ("plan", 0.95), None),
        (ContextMode::Full, ("plan", 0.95), Some("deadline")),
        (ContextMode::Full, ("plan", 0.95), Some("invalid_response")),
        (ContextMode::Full, ("plan", 0.5), None),
    ]
    .into_iter()
    .enumerate()
    {
        let mut scripted = jev();
        scripted.context_mode = context_mode;
        scripted.answer = Some(answer);
        scripted.fallback = fallback;
        let jev = Arc::new(scripted);
        assert_eq!(plan(jev.clone()).await, 1, "row #{n}");
        assert_eq!(jev.changed.load(Ordering::SeqCst), 0, "row #{n}");
        // Abstract mode never asks Jev at all.
        let calls = jev.calls.lock().unwrap().len();
        assert_eq!(
            calls,
            usize::from(context_mode == ContextMode::Full),
            "row #{n}"
        );
    }
}
