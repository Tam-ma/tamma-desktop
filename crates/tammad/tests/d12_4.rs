//! P2 through the real planning workflow, with a recorded decision and a counting analyst.
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod common;

use common::{client, Home};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tamma_connectors::{http::HttpResponse, testing::Scripted, vault::Secret};
use tamma_decide::{
    DecisionEngine, DecisionMode, DecisionPoint, DecisionState, Evaluation, JevEngine,
};
use tamma_workflows::{documents::DocumentTypeKey as K, ports::ScriptedAgent, Faults};
use tammad::{Client, RunningDaemon};

#[derive(Debug)]
struct ScriptedDecision {
    engine: JevEngine,
    mode: DecisionMode,
    crash: Option<Arc<Faults>>,
}

impl DecisionEngine for ScriptedDecision {
    fn configure(&self, point: &mut DecisionPoint) {
        point.mode = self.mode;
        for action in ["plan", "clarify", "escalate"] {
            point.thresholds.insert(action.into(), 0.90);
        }
    }
    fn evaluate(&self, point: &DecisionPoint, state: &DecisionState) -> Evaluation {
        assert_eq!(point.id, "P2");
        assert!(point.correlation_id.is_some());
        if let Some(faults) = &self.crash {
            faults.arm("lifecycle.produce.after_commit", 1);
        }
        self.engine.evaluate(point, state)
    }
}

struct Fixture {
    home: Home,
    agent: Arc<ScriptedAgent>,
    wire: Arc<Scripted>,
    faults: Arc<Faults>,
}

impl Fixture {
    fn new(level: usize, file: f64, behavior: f64) -> Self {
        let wire = Arc::new(Scripted::new());
        let mut probabilities = serde_json::Map::new();
        for i in 0..5 {
            probabilities.insert(i.to_string(), json!(if i == level { 0.96 } else { 0.01 }));
        }
        let expected = level as f64 * 0.95 + 0.1;
        wire.on("POST", "/systemone", HttpResponse::json(200, &json!({
            "model":"jev-1.14.0", "usage":{"input_tokens":100},
            "answers":{
                "ambiguity":{"type":"score","score":expected,"confidence":0.96,"probabilities": probabilities},
                "affected_file_named":{"type":"noul","noul":file},
                "expected_behavior_stated":{"type":"noul","noul":behavior}
            }
        })));
        Self {
            home: Home::new(),
            agent: ScriptedAgent::new(),
            wire,
            faults: Faults::new(),
        }
    }

    async fn start(&self, mode: DecisionMode, crash: bool) -> RunningDaemon {
        let mut config = self.home.config();
        config.workflow_ports_injected = true;
        config.workflows.ports.agent = self.agent.clone();
        config.workflows.faults = self.faults.clone();
        config.decision_engine = Some(Arc::new(ScriptedDecision {
            engine: JevEngine::gated(
                true,
                Some(Secret::new("fixture").unwrap()),
                self.wire.clone(),
            )
            .unwrap(),
            mode,
            crash: crash.then(|| self.faults.clone()),
        }));
        config.schedule_tick = None;
        tammad::start(config).await.unwrap()
    }

    fn analyst_turns(&self) -> usize {
        self.agent
            .calls()
            .iter()
            .filter(|r| r.action == "assess-ambiguity")
            .count()
    }
}

async fn call(c: &mut Client, method: &str, params: Value) -> Value {
    c.call(method, params).await.unwrap()
}

fn request(brief: &str) -> Value {
    json!({"definition_id":"adl.plan", "issue_id":"ISSUE-4","project_id":"test","brief":brief})
}

#[tokio::test]
async fn clear_request_saves_one_turn_and_replays_after_commit() {
    let fx = Fixture::new(0, 0.99, 0.99);
    let d = fx.start(DecisionMode::Act, true).await;
    let mut c = client(&d).await;
    call(&mut c, "governance.dial.set", json!({"value":100})).await;
    let brief = "Show the sum in calc.rs.";
    let err = c.call("workflow.start", request(brief)).await.unwrap_err();
    assert_eq!(
        err.rpc().unwrap().data.as_ref().unwrap()["code"],
        "FAULT.INJECTED"
    );
    d.shutdown().await;

    let d = fx.start(DecisionMode::Act, false).await;
    let mut c = client(&d).await;
    let id = call(&mut c, "workflow.list", json!({})).await["workflows"][0]["workflow_id"].clone();
    let status = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let status = call(&mut c, "workflow.status", json!({"workflow_id":id})).await;
            if status["status"] != "running" {
                break status;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(status["status"], "not_finished", "{status}");
    let calls = fx.agent.calls();
    let assessment = calls
        .iter()
        .find(|r| r.document_type == K::Plan)
        .unwrap()
        .inputs
        .iter()
        .find(|d| d.document_type == K::AmbiguityAssessment)
        .unwrap();
    assert_eq!(
        assessment.body,
        json!({"score":0.025,"threshold":0.5,"ambiguities":[],"recommendation":"proceed"})
    );
    assert_eq!(status["accepted"]["ambiguity"], assessment.document_id);
    assert_eq!(fx.analyst_turns(), 0);
    let requests = fx.wire.requests();
    assert_eq!(requests.len(), 1);
    let batch: Value = serde_json::from_slice(requests[0].body.as_ref().unwrap()).unwrap();
    assert_eq!(batch["state"]["request"], brief);
    assert!(batch["state"]["plan_summary"].is_string());
    assert_eq!(batch["state"].as_object().unwrap().len(), 2);
    d.shutdown().await;
}

#[tokio::test]
async fn gap_question_resumes_planning_with_answer() {
    let fx = Fixture::new(3, 0.98, 0.01);
    let d = fx.start(DecisionMode::Act, false).await;
    let mut c = client(&d).await;
    call(&mut c, "governance.dial.set", json!({"value":100})).await;
    let run = call(&mut c, "workflow.start", request("Change calc.rs.")).await;
    let task = &call(
        &mut c,
        "task.inbox",
        json!({"workflow_id":run["workflow_id"]}),
    )
    .await["tasks"][0];
    assert_eq!(task["kind"], "clarification");
    assert_eq!(
        task["subject"]["questions"],
        json!([{"questionId":"expected_behavior_stated","question":"What should happen after the change?","impact":"medium"}])
    );
    call(&mut c,"task.respond",json!({"task_id":task["task_id"],"expected_revision":task["revision"],"command_id":"answer","response":"accept","answers":[{"questionId":"expected_behavior_stated","answer":"Show the sum."}]})).await;
    assert!(fx
        .agent
        .calls()
        .iter()
        .any(|r| r.document_type == K::Plan && r.brief.contains("Show the sum.")));
    assert_eq!(fx.analyst_turns(), 0);
    assert_eq!(fx.wire.requests().len(), 1);
    d.shutdown().await;
}

#[tokio::test]
async fn fallback_runs_the_existing_assessment_once() {
    let long = "a".repeat(16385);
    for (mode, file, brief, batches) in [
        (DecisionMode::Off, 0.99, "Update calc.rs.", 0),
        (DecisionMode::Observe, 0.99, "Update calc.rs.", 1),
        (DecisionMode::Recommend, 0.99, "Update calc.rs.", 1),
        (DecisionMode::Act, 0.70, "Update calc.rs.", 1),
        (DecisionMode::Act, 0.01, "Update calc.rs.", 1),
        (DecisionMode::Act, 0.99, long.as_str(), 0),
    ] {
        let fx = Fixture::new(0, file, 0.99);
        let d = fx.start(mode, false).await;
        let mut c = client(&d).await;
        call(&mut c, "governance.dial.set", json!({"value":100})).await;
        let run = call(&mut c, "workflow.start", request(brief)).await;
        assert_eq!(run["status"], "not_finished", "{run}");
        assert_eq!(fx.analyst_turns(), 1);
        assert_eq!(fx.wire.requests().len(), batches);
        d.shutdown().await;
    }
}

#[tokio::test]
async fn severe_uncertainty_opens_a_governed_escalation() {
    let fx = Fixture::new(4, 0.01, 0.01);
    let d = fx.start(DecisionMode::Act, false).await;
    let mut c = client(&d).await;
    call(&mut c, "governance.dial.set", json!({"value":100})).await;
    let run = call(&mut c, "workflow.start", request("Fix it.")).await;
    let inbox = call(
        &mut c,
        "task.inbox",
        json!({"workflow_id":run["workflow_id"]}),
    )
    .await;
    assert_eq!(inbox["tasks"][0]["kind"], "escalation");
    assert_eq!(fx.analyst_turns(), 0);
    assert!(!fx.agent.calls().iter().any(|r| r.document_type == K::Plan));
    d.shutdown().await;
}
