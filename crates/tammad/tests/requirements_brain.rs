//! The requirements stage on Tamma AI (`desktop-requirements`) against a loopback mock Brain:
//! a chat request gathers its requirements on the server while every stage runs here, the
//! approved work starts `desktop-issue-cycle` with the same run context, a restart while
//! Tamma waits picks the run up from the server, cancel ends it there too, and the request,
//! the answers and the document never reach the server.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use serde_json::{json, Value};
use tamma_brain_client::mock::MockBrain;
use tamma_workflows::ports::{ChatReply, PortError, ScriptedChat, ToolCall};
use tamma_workflows::requirements::stages::{RequirementsModel, RequirementsTurn};
use tammad::{Client, RunningDaemon};

const MARKER: &str = "SENTINEL-requirements-brain";
const SEAT: &str = "h.e30.s";
const REQUEST: &str = "ZEBRA-REQUEST: export invoices from src/billing/export_service.rs";

#[derive(Debug)]
struct Model;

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
                {"text": "Should export_service.rs let everyone export?", "options": ["Admins only", "Everyone"]}]}),
            "incorporate" => json!({"phase": "resolution", "clarifiedRequirement": "Admins export.",
                "remainingAmbiguities": [], "resolved": true}),
            _ => json!({"issueId": "x", "criteria": [
                {"id": "AC-1", "form": "checklist", "statement": "KIWI-DOC admins can export."}],
                "summary": "KIWI-DOC export.", "outOfScope": [], "assumptions": []}),
        }
        .to_string())
    }
}

async fn daemon(home: &Home, mock: &MockBrain, chat: &Arc<ScriptedChat>) -> RunningDaemon {
    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    cfg.workflow_ports_injected = true;
    cfg.workflows.ports.chat = chat.clone();
    cfg.workflows.ports.requirements = Arc::new(Model);
    cfg.workflows.requirements.gate_work = true;
    tammad::start(cfg).await.unwrap()
}

/// Tamma AI on, signed in with a seat, this device registered, a project bound.
async fn sign_in(c: &mut Client, home: &Home) {
    let repo = home.dir.path().join("shop");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
    };
    git(&["init", "-b", "main"]);
    git(&["config", "user.name", "Test"]);
    git(&["config", "user.email", "test@example.com"]);
    std::fs::write(repo.join("README.md"), "hello\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "init"]);
    c.call(
        "thread.create",
        json!({"project_id": "shop", "repo_path": repo, "title": "shop", "command_id": "bind-shop"}),
    )
    .await
    .unwrap();
    c.call("brain.configure", json!({"tamma_ai_enabled": true}))
        .await
        .unwrap();
    c.call("brain.workflow_consent", json!({})).await.unwrap();
    c.call(
        "brain.auth.set_session",
        json!({"seat_jwt": SEAT, "auto_register_device": true}),
    )
    .await
    .unwrap();
    c.call("governance.dial.set", json!({"value": 0}))
        .await
        .unwrap();
}

async fn runs(c: &mut Client) -> Vec<Value> {
    c.call("requirements.list", json!({"open_only": false}))
        .await
        .unwrap()["runs"]
        .as_array()
        .unwrap()
        .clone()
}

/// Waits until the (only) requirements run waits for the person at `stage`.
async fn waiting_at(c: &mut Client, stage: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Some(r) = runs(c).await.into_iter().next() {
                if r["stage"] == stage && r["waiting_for_you"] == true {
                    return r;
                }
                assert_eq!(r["status"], "active", "{r}");
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap()
}

async fn answer(c: &mut Client, run: &Value) {
    let detail = c
        .call("requirements.get", json!({"run_id": run["run_id"]}))
        .await
        .unwrap();
    let q = &detail["wait"]["questions"][0];
    assert!(
        q["text"].as_str().unwrap().contains("export_service.rs"),
        "this computer shows its own wording: {q}"
    );
    c.call(
        "requirements.respond",
        json!({"run_id": run["run_id"], "wait_id": run["wait"]["wait_id"], "choice": "answer",
            "answers": [{"question_id": q["id"], "answer": "MANGO-ANSWER admins only"}]}),
    )
    .await
    .unwrap();
}

fn assert_private(mock: &MockBrain) {
    let sent = mock
        .request_bodies()
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    for secret in [
        "ZEBRA-REQUEST",
        "MANGO-ANSWER",
        "KIWI-DOC",
        "export_service",
        "src/billing",
        "Admins only",
        "orc:shop",
    ] {
        assert!(!sent.contains(secret), "{secret} reached Tamma AI: {sent}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_request_gathers_requirements_on_tamma_ai_then_starts_the_issue_cycle() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let home = Home::new();
    home.seed_finished_tutorial();
    let chat = ScriptedChat::new();
    let d = daemon(&home, &mock, &chat).await;
    let mut c = client(&d).await;
    sign_in(&mut c, &home).await;

    chat.push(ChatReply {
        text: String::new(),
        provider_instance_id: None,
        output_tokens: 1,
        tool_calls: vec![ToolCall {
            tool: "workflow.start".into(),
            args: json!({"definition_id": "adl.triage", "test_command": ["cargo", "test"]}),
        }],
    });
    let proposed = c
        .call("orc.chat", json!({"project_id": "shop", "text": REQUEST}))
        .await
        .unwrap();
    let proposal = proposed["tool_results"][0].clone();
    let work = c
        .call(
            "orc.approve_start",
            json!({"project_id": "shop", "proposal_id": proposal["proposal_id"]}),
        )
        .await
        .unwrap()["workflow_id"]
        .clone();

    let run = waiting_at(&mut c, "ask").await;
    assert_eq!(run["engine"], "brain", "{run}");
    assert_eq!(run["work_workflow_id"], work);
    let server_runs = mock.requirements_runs();
    assert_eq!(server_runs.len(), 1);
    let ctx = mock.run_context(&server_runs[0]).unwrap();
    assert!(
        ctx["thread_id"].as_str().unwrap().starts_with("t-"),
        "{ctx}"
    );
    assert!(
        ctx["project_id"].as_str().unwrap().starts_with("p-"),
        "{ctx}"
    );
    assert_eq!(ctx["origin"], "chat");
    assert!(!ctx["device_id"].as_str().unwrap().is_empty());

    answer(&mut c, &run).await;
    let run = waiting_at(&mut c, "approve").await;
    c.call(
        "requirements.respond",
        json!({"run_id": run["run_id"], "wait_id": run["wait"]["wait_id"], "choice": "approve"}),
    )
    .await
    .unwrap();

    // The approved work starts the workflow the server named, with the same context.
    let cycle = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let start = mock
                .requests()
                .into_iter()
                .filter(|(p, _)| p == "/v1/workflows/start")
                .map(|(_, b)| b)
                .find(|b| b["workflow_id"] == "desktop-issue-cycle");
            if let Some(b) = start {
                return b;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(cycle["protocol_version"], "v2");
    assert_eq!(cycle["issue"]["title"], "Desktop request");
    assert_eq!(cycle["run_context"], ctx, "the same run context");
    let done = runs(&mut c).await;
    assert_eq!(done[0]["status"], "completed");
    assert_private(&mock);
    d.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_while_tamma_waits_resumes_from_tamma_ai_and_cancel_ends_it_there() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let home = Home::new();
    home.seed_finished_tutorial();
    let chat = ScriptedChat::new();
    let d = daemon(&home, &mock, &chat).await;
    let mut c = client(&d).await;
    sign_in(&mut c, &home).await;
    let started = c
        .call(
            "workflow.start",
            json!({"definition_id": "adl.plan", "project_id": "shop", "title": "Export",
                "brief": REQUEST, "wait": false,
                "requirements": {"origin": "issue", "request_id": "issue-12"}}),
        )
        .await
        .unwrap();
    let work = started["workflow_id"].clone();
    let before = waiting_at(&mut c, "ask").await;
    d.shutdown().await;

    let active_calls = mock.count("/v1/workflows/active");
    let d = daemon(&home, &mock, &chat).await;
    let mut c = client(&d).await;
    // Startup recovery asks the server for its open runs.
    tokio::time::timeout(Duration::from_secs(20), async {
        while mock.count("/v1/workflows/active") == active_calls {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("resumed from the server");
    let after = waiting_at(&mut c, "ask").await;
    assert_eq!(after["last_error"], Value::Null, "{after}");
    assert_eq!(after["run_id"], before["run_id"]);
    assert_eq!(
        after["wait"]["wait_id"], before["wait"]["wait_id"],
        "the same wait"
    );
    assert_eq!(after["round"], before["round"]);
    assert_eq!(mock.requirements_runs().len(), 1, "never restarted");
    let listed = c
        .call(
            "requirements.resume",
            json!({"project_id": "shop", "thread_id": "orc:shop"}),
        )
        .await
        .unwrap();
    assert_eq!(listed["runs"][0]["waiting_for_you"], true, "{listed}");

    c.call("requirements.cancel", json!({"run_id": after["run_id"]}))
        .await
        .unwrap();
    assert_eq!(mock.count("/v1/workflows/cancel"), 1);
    let run = runs(&mut c).await.into_iter().next().unwrap();
    assert_eq!(run["status"], "cancelled");
    let status = c
        .call("workflow.status", json!({"workflow_id": work}))
        .await
        .unwrap();
    assert_eq!(status["status"], "cancelled");
    assert_private(&mock);
    d.shutdown().await;
}
