//! `requirements.*` over IPC: a work start waits on its requirements questions, Tamma Desktop
//! answers them, a client without the person's session cannot, and cancel ends the run.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{client, Home};
use serde_json::{json, Value};
use tamma_workflows::ports::PortError;
use tamma_workflows::requirements::stages::{RequirementsModel, RequirementsTurn};
use tammad::{Client, CODE_USER_SESSION_REQUIRED};

#[derive(Debug, Default)]
struct Model {
    incorporated: std::sync::Mutex<Vec<String>>,
}

impl RequirementsModel for Model {
    fn turn(&self, turn: &RequirementsTurn) -> Result<String, PortError> {
        Ok(match turn.stage.as_str() {
            "assess" if !turn.prompt.contains("already asked and answered") => json!({
                "score": 0.8, "confidence": 0.8, "rationale": "Who may export is open.",
                "ambiguities": [{"id": "A1", "description": "Who may export?", "impact": "high"}]}),
            "assess" => {
                json!({"score": 0.1, "confidence": 0.9, "rationale": "Clear.", "ambiguities": []})
            }
            "ask" => json!({"phase": "questions", "questions": [
                {"text": "Who can export?", "options": ["Admins", "Everyone"]}]}),
            "incorporate" => {
                self.incorporated.lock().unwrap().push(turn.prompt.clone());
                json!({"phase": "resolution", "clarifiedRequirement": "Admins export.",
                "remainingAmbiguities": [], "resolved": true})
            }
            _ => json!({"issueId": "x", "criteria": [
                {"id": "AC-1", "form": "checklist", "statement": "Admins can export.", "asks": ["ASK-1", "ASK-2", "ASK-3", "ASK-4", "ASK-5", "ASK-6", "ASK-7", "ASK-8"]}],
                "summary": "Export.", "outOfScope": [], "assumptions": []}),
        }
        .to_string())
    }
}

fn error_code(err: &tammad::ClientError) -> Option<&str> {
    err.rpc()?
        .data
        .as_ref()?
        .get("code")
        .and_then(Value::as_str)
}

async fn run_of(c: &mut Client, work: &Value) -> Value {
    let list = c
        .call("requirements.list", json!({"open_only": false}))
        .await
        .unwrap();
    list["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["work_workflow_id"] == *work)
        .cloned()
        .unwrap()
}

async fn wait_for(c: &mut Client, work: &Value, phase: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let r = run_of(c, work).await;
            if r["phase"] == phase || r["status"] != "active" {
                return r;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn desktop_answers_requirements_and_other_clients_cannot() {
    answer_workflow(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn routing_a_held_chat_message_as_an_answer_supplies_the_next_prompt() {
    answer_workflow(true).await;
}

async fn answer_workflow(route_message: bool) {
    let home = Home::new();
    home.seed_finished_tutorial();
    let mut cfg = home.config();
    cfg.workflows.requirements.gate_work = true;
    cfg.workflow_ports_injected = true;
    let model = Arc::new(Model::default());
    cfg.workflows.ports.requirements = model.clone();
    let daemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&daemon).await;
    c.call("governance.dial.set", json!({"value": 0}))
        .await
        .unwrap();
    let started = c
        .call(
            "workflow.start",
            json!({"definition_id": "adl.plan", "project_id": "shop", "title": "Export",
                "brief": "Let people export invoices", "wait": false,
                "requirements": {"origin": "chat", "request_id": "m-1"}}),
        )
        .await
        .unwrap();
    let work = started["workflow_id"].clone();
    assert_eq!(started["status"], "waiting", "{started}");
    let run = wait_for(&mut c, &work, "human").await;
    assert_eq!(run["stage"], "ask", "{run}");
    assert_eq!(run["waiting_for_you"], true);
    let run_id = run["run_id"].clone();
    let detail = c
        .call("requirements.get", json!({"run_id": run_id}))
        .await
        .unwrap();
    let question = detail["wait"]["questions"][0].clone();
    assert_eq!(question["text"], "Who can export?");

    // A client without Tamma Desktop's session cannot answer.
    let mut raw = Client::connect_and_hello(daemon.endpoint(), "untrusted-local")
        .await
        .unwrap();
    let answer = json!({"run_id": run_id, "wait_id": run["wait"]["wait_id"], "choice": "answer",
        "answers": [{"question_id": question["id"], "answer": "Only invoice reviewers in the billing group"}]});
    let err = raw
        .call("requirements.respond", answer.clone())
        .await
        .unwrap_err();
    assert_eq!(
        error_code(&err),
        Some(CODE_USER_SESSION_REQUIRED),
        "{err:?}"
    );
    let err = raw
        .call("requirements.cancel", json!({"run_id": run_id}))
        .await
        .unwrap_err();
    assert_eq!(
        error_code(&err),
        Some(CODE_USER_SESSION_REQUIRED),
        "{err:?}"
    );
    // Reading is fine.
    raw.call("requirements.list", json!({})).await.unwrap();

    // Desktop answers; the document then waits for approval.
    if route_message {
        let held = c
            .call(
                "orc.chat",
                json!({
                    "project_id": "shop",
                    "thread_id": run["thread_id"],
                    "text": "New request: Only invoice reviewers in the billing group"
                }),
            )
            .await
            .unwrap();
        assert_eq!(held["requirements"]["route"], "ask");
        let detail = c
            .call("requirements.get", json!({"run_id":run_id}))
            .await
            .unwrap();
        let messages = detail["held_messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1);
        c.call(
            "requirements.route",
            json!({"run_id":run_id,"message_id":messages[0]["message_id"],"route":"answer"}),
        )
        .await
        .unwrap();
        let routed = c
            .call("requirements.get", json!({"run_id":run_id}))
            .await
            .unwrap();
        assert_eq!(routed["held_messages"], json!([]));
    } else {
        c.call("requirements.respond", answer).await.unwrap();
    }
    let run = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let r = run_of(&mut c, &work).await;
            if r["stage"] == "approve" {
                return r;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(run["waiting_for_you"], true);

    let prompts = model.incorporated.lock().unwrap().clone();
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].contains("Who can export?"));
    assert!(prompts[0].contains("Only invoice reviewers in the billing group"));

    // Cancel ends the run and its work.
    c.call("requirements.cancel", json!({"run_id": run_id}))
        .await
        .unwrap();
    let run = run_of(&mut c, &work).await;
    assert_eq!(run["status"], "cancelled");
    let status = c
        .call("workflow.status", json!({"workflow_id": work}))
        .await
        .unwrap();
    assert_eq!(status["status"], "cancelled");
    daemon.shutdown().await;
}

#[derive(Debug)]
struct BlockingModel {
    entered: std::sync::Mutex<Option<std::sync::mpsc::Sender<()>>>,
    release: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

impl RequirementsModel for BlockingModel {
    fn turn(&self, turn: &RequirementsTurn) -> Result<String, PortError> {
        if turn.stage == "assess" {
            if let Some(tx) = self.entered.lock().unwrap().take() {
                let _ = tx.send(());
            }
            if let Some(rx) = self.release.lock().unwrap().take() {
                let _ = rx.recv_timeout(Duration::from_secs(15));
            }
        }
        Model::default().turn(turn)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_activity_counts_active_requirements_run_while_parent_workflow_waits() {
    let home = Home::new();
    home.seed_finished_tutorial();
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let mut cfg = home.config();
    cfg.workflows.requirements.gate_work = true;
    cfg.workflow_ports_injected = true;
    cfg.workflows.ports.requirements = Arc::new(BlockingModel {
        entered: std::sync::Mutex::new(Some(entered_tx)),
        release: std::sync::Mutex::new(Some(release_rx)),
    });
    let daemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&daemon).await;
    c.call("governance.dial.set", json!({"value": 0}))
        .await
        .unwrap();

    let started = c
        .call(
            "workflow.start",
            json!({"definition_id": "adl.plan", "project_id": "shop", "title": "Export",
                "brief": "Let people export invoices", "wait": false,
                "requirements": {"origin": "chat", "request_id": "m-activity"}}),
        )
        .await
        .unwrap();
    let work = started["workflow_id"].clone();
    assert_eq!(started["status"], "waiting", "{started}");

    // Wait until the requirements `assess` turn is executing in-flight.
    tokio::task::spawn_blocking(move || entered_rx.recv_timeout(Duration::from_secs(20)).unwrap())
        .await
        .unwrap();

    // Parent workflow is `waiting`, but requirements is actively running a turn => activity == 1.
    let activity = c.call("daemon.activity", json!({})).await.unwrap();
    assert_eq!(activity, json!(1));

    // Release the turn so requirements pauses on `ask` (`phase = 'human'`).
    let _ = release_tx.send(());
    let run = wait_for(&mut c, &work, "human").await;
    assert_eq!(run["waiting_for_you"], true);
    let activity = c.call("daemon.activity", json!({})).await.unwrap();
    assert_eq!(activity, json!(0));

    // After cancellation, activity stays 0.
    c.call("requirements.cancel", json!({"run_id": run["run_id"]}))
        .await
        .unwrap();
    let activity = c.call("daemon.activity", json!({})).await.unwrap();
    assert_eq!(activity, json!(0));
    daemon.shutdown().await;
}
