//! The requirements stage on Tamma AI (`desktop-requirements`) against a loopback mock Brain:
//! a chat request gathers its requirements on the server while every stage runs here, the
//! approved work starts `desktop-issue-cycle` with the same run context, a restart while
//! Tamma waits picks the run up from the server, cancel ends it there too, and the request,
//! the answers and the document never reach the server.
#![allow(clippy::disallowed_types)]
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
/// A paid seat (`{"seat_tier":"pro"}`): requirements run only on the full Brain, which a free
/// seat never reaches.
const SEAT: &str = "h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s";
const REQUEST: &str = "ZEBRA-REQUEST: export invoices from src/billing/export_service.rs";

/// The local model for every stage; it keeps the prompts it was given.
#[derive(Debug, Default)]
struct Model {
    prompts: std::sync::Mutex<Vec<(String, String)>>,
    /// The assumption the document states, if any.
    assumption: Option<Value>,
}

impl Model {
    fn saw(&self, stage: &str, needle: &str) -> bool {
        self.prompts
            .lock()
            .unwrap()
            .iter()
            .any(|(s, p)| s == stage && p.contains(needle))
    }
}

impl RequirementsModel for Model {
    fn turn(&self, turn: &RequirementsTurn) -> Result<String, PortError> {
        self.prompts
            .lock()
            .unwrap()
            .push((turn.stage.clone(), turn.prompt.clone()));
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
                {"id": "AC-1", "form": "checklist", "statement": "KIWI-DOC admins can export.", "asks": ["ASK-1", "ASK-2", "ASK-3", "ASK-4", "ASK-5", "ASK-6", "ASK-7", "ASK-8"]}],
                "summary": "KIWI-DOC export.", "outOfScope": [],
                "assumptions": self.assumption.iter().cloned().collect::<Vec<_>>()}),
        }
        .to_string())
    }
}

async fn daemon(
    home: &Home,
    mock: &MockBrain,
    chat: &Arc<ScriptedChat>,
    model: &Arc<Model>,
) -> RunningDaemon {
    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    cfg.workflow_ports_injected = true;
    cfg.workflows.ports.chat = chat.clone();
    cfg.workflows.ports.requirements = model.clone();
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
    confirm_test_command(c, &repo, &["cargo", "test"]).await;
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

async fn all_events(c: &mut Client) -> String {
    let mut out = String::new();
    let mut after = json!("0");
    loop {
        let page = c
            .call("events.replay", json!({"after_seq": after, "limit": 128}))
            .await
            .unwrap();
        out.push_str(&page["events"].to_string());
        if page["has_more"] != true {
            break;
        }
        after = page["next_after_seq"].clone();
    }
    out
}

/// The answers, the change and the document never reach the event store.
async fn assert_events_private(c: &mut Client) {
    let events = all_events(c).await;
    // Failure messages name the canary by position only: payloads are never printed.
    for (i, canary) in ["MANGO-ANSWER", "PAPAYA-CHANGE", "KIWI-DOC"]
        .into_iter()
        .enumerate()
    {
        assert!(!events.contains(canary), "canary #{i} reached the events");
    }
}

/// Starts issue work on the bound project; it waits on its requirements.
async fn start_issue_work(c: &mut Client) -> Value {
    c.call(
        "workflow.start",
        json!({"definition_id": "adl.plan", "project_id": "shop", "title": "Export",
            "brief": REQUEST, "wait": false,
            "requirements": {"origin": "issue", "request_id": "issue-12"}}),
    )
    .await
    .unwrap()["workflow_id"]
        .clone()
}

/// Stops the daemon and starts it again on the same home; waits until startup recovery has
/// asked Tamma AI for its open runs (when this computer has some).
async fn restart(
    d: RunningDaemon,
    home: &Home,
    mock: &MockBrain,
    chat: &Arc<ScriptedChat>,
    model: &Arc<Model>,
    open_runs: bool,
) -> (RunningDaemon, Client) {
    d.shutdown().await;
    let asked = mock.count("/v1/workflows/active");
    let d = daemon(home, mock, chat, model).await;
    let c = client(&d).await;
    if !open_runs {
        return (d, c);
    }
    tokio::time::timeout(Duration::from_secs(20), async {
        while mock.count("/v1/workflows/active") == asked {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("startup recovery asks Tamma AI for its open runs");
    (d, c)
}

/// Every request the server got, in order, with its answer: what a failure needs to show.
fn requests_seen(mock: &MockBrain) -> String {
    mock.seen()
        .iter()
        .map(|s| format!("{} {} -> {}", s.method, s.path, s.status))
        .collect::<Vec<_>>()
        .join("\n")
}

fn assert_private(mock: &MockBrain) {
    let sent = mock
        .request_bodies()
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    for (i, canary) in [
        "ZEBRA-REQUEST",
        "MANGO-ANSWER",
        "PAPAYA-CHANGE",
        "KIWI-DOC",
        "export_service",
        "src/billing",
        "Admins only",
        "orc:shop",
    ]
    .into_iter()
    .enumerate()
    {
        assert!(!sent.contains(canary), "canary #{i} reached Tamma AI");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_request_gathers_requirements_on_tamma_ai_then_starts_the_issue_cycle() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let home = Home::new();
    home.seed_finished_tutorial();
    let chat = ScriptedChat::new();
    let model = Arc::new(Model::default());
    let d = daemon(&home, &mock, &chat, &model).await;
    let mut c = client(&d).await;
    sign_in(&mut c, &home).await;

    chat.push(ChatReply {
        models: Default::default(),
        text: String::new(),
        provider_instance_id: None,
        output_tokens: 1,
        tool_calls: vec![ToolCall {
            tool: "workflow.start".into(),
            args: json!({"definition_id": "adl.triage", "test_command": ["cargo", "test"]}),
        }],
    });
    // At dial 0 (below 55), the orchestrator replies after proposing the start and wakes on
    // the ask and approve waits, leaving them for the person instead of echoing the wake prompt
    // (which carries the draft).
    for _ in 0..4 {
        chat.push(ChatReply {
            models: Default::default(),
            text: "Please review and answer.".into(),
            provider_instance_id: None,
            output_tokens: 1,
            tool_calls: Vec::new(),
        });
    }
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
    assert_events_private(&mut c).await;
    d.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_at_each_wait_resumes_the_same_step_and_the_person_finishes_it() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let home = Home::new();
    home.seed_finished_tutorial();
    let chat = ScriptedChat::new();
    let model = Arc::new(Model::default());
    let d = daemon(&home, &mock, &chat, &model).await;
    let mut c = client(&d).await;
    sign_in(&mut c, &home).await;
    let work = start_issue_work(&mut c).await;
    let before = waiting_at(&mut c, "ask").await;
    assert_eq!(before["engine"], "brain", "{before}");

    // Restart while Tamma waits for answers: the same run, wait and round, still answerable.
    let (d, mut c) = restart(d, &home, &mock, &chat, &model, true).await;
    let after = waiting_at(&mut c, "ask").await;
    assert_eq!(after["run_id"], before["run_id"]);
    assert_eq!(
        after["wait"]["wait_id"], before["wait"]["wait_id"],
        "the same wait"
    );
    assert_eq!(after["round"], before["round"]);
    assert_eq!(after["last_error"], Value::Null, "{after}");
    assert_eq!(mock.requirements_runs().len(), 1, "never restarted");
    assert_eq!(after["thread_id"], work, "{after}");
    assert_ne!(after["thread_id"], "orc:shop");
    let listed = c
        .call(
            "requirements.resume",
            json!({"project_id": "shop", "thread_id": after["thread_id"]}),
        )
        .await
        .unwrap();
    assert_eq!(listed["runs"][0]["waiting_for_you"], true, "{listed}");
    answer(&mut c, &after).await;

    // Below the acceptance-criteria level (55), a Tamma AI approval still waits for the person.
    c.call("governance.dial.set", json!({"value": 50}))
        .await
        .unwrap();
    let approve = waiting_at(&mut c, "approve").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        runs(&mut c).await[0]["wait"]["wait_id"],
        approve["wait"]["wait_id"],
        "nothing answered the approval for the person"
    );
    assert_eq!(
        mock.count("/v1/workflows/respond"),
        1,
        "only the person's answer"
    );

    // Restart at the approval: the same wait; a change goes back through incorporate.
    let (d, mut c) = restart(d, &home, &mock, &chat, &model, true).await;
    let approve_after = waiting_at(&mut c, "approve").await;
    assert_eq!(approve_after["wait"]["wait_id"], approve["wait"]["wait_id"]);
    c.call(
        "requirements.respond",
        json!({"run_id": approve_after["run_id"], "wait_id": approve_after["wait"]["wait_id"],
            "choice": "change", "change": "PAPAYA-CHANGE admins and owners"}),
    )
    .await
    .unwrap();
    let rewritten = waiting_at(&mut c, "approve").await;
    assert_ne!(rewritten["wait"]["wait_id"], approve["wait"]["wait_id"]);
    assert!(
        model.saw("incorporate", "PAPAYA-CHANGE"),
        "the change reached the stage that folds it in"
    );
    c.call(
        "requirements.respond",
        json!({"run_id": rewritten["run_id"], "wait_id": rewritten["wait"]["wait_id"], "choice": "approve"}),
    )
    .await
    .unwrap();
    let done = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let r = runs(&mut c).await.into_iter().next().unwrap();
            if r["status"] != "active" {
                return r;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(done["status"], "completed", "{done}");
    let status = c
        .call("workflow.status", json!({"workflow_id": work}))
        .await
        .unwrap();
    assert_ne!(status["status"], "cancelled", "{status}");
    assert_private(&mock);
    assert_events_private(&mut c).await;
    d.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_ends_the_run_there_and_a_cancel_that_failed_is_sent_again() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let home = Home::new();
    home.seed_finished_tutorial();
    let chat = ScriptedChat::new();
    let model = Arc::new(Model::default());
    let d = daemon(&home, &mock, &chat, &model).await;
    let mut c = client(&d).await;
    sign_in(&mut c, &home).await;
    let work = start_issue_work(&mut c).await;
    let run = waiting_at(&mut c, "ask").await;

    // The server refuses the first cancel: the run still ends here, cleanly, with an event.
    mock.inject(
        "/v1/workflows/cancel",
        409,
        tamma_brain_client::protocol::ErrorCode::Conflict,
    );
    c.call("requirements.cancel", json!({"run_id": run["run_id"]}))
        .await
        .unwrap();
    assert_eq!(mock.count("/v1/workflows/cancel"), 1);
    let cancelled = runs(&mut c).await.into_iter().next().unwrap();
    assert_eq!(cancelled["status"], "cancelled");
    let status = c
        .call("workflow.status", json!({"workflow_id": work}))
        .await
        .unwrap();
    assert_eq!(status["status"], "cancelled");
    let events = all_events(&mut c).await;
    assert!(events.contains("REQUIREMENTS.RUN.CANCELLED"), "{events}");

    // With nothing open here any more, the next start still ends the server's run, once.
    // `restart` stops the first daemon fully (its restart recovery included) before the second
    // starts, so every cancel after it is the second daemon's.
    let server_runs = mock.requirements_runs();
    assert_eq!(server_runs.len(), 1, "{}", requests_seen(&mock));
    let (d, mut c) = restart(d, &home, &mock, &chat, &model, false).await;
    tokio::time::timeout(Duration::from_secs(20), async {
        while mock.count("/v1/workflows/cancel") < 2
            || !mock.requirements_run_ended(&server_runs[0])
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the cancel is sent again: {}", requests_seen(&mock)));
    c.call("requirements.resume", json!({})).await.unwrap();
    assert_eq!(
        mock.count("/v1/workflows/cancel"),
        2,
        "confirmed once, then left alone: {}",
        requests_seen(&mock)
    );
    assert_private(&mock);
    d.shutdown().await;
}

/// A Brain run paused at `approve` below level 55 keeps its `action_key` across `/active`
/// restart recovery: raising the dial above 55 and restarting auto-approves the run, sending
/// `answered_by: "auto"` on `POST /v1/workflows/respond`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_above_threshold_keeps_active_action_key_and_auto_approves_with_answered_by_auto() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let home = Home::new();
    home.seed_finished_tutorial();
    let chat = ScriptedChat::new();
    let model = Arc::new(Model::default());
    let d = daemon(&home, &mock, &chat, &model).await;
    let mut c = client(&d).await;
    sign_in(&mut c, &home).await;
    let _work = start_issue_work(&mut c).await;

    let asked = waiting_at(&mut c, "ask").await;
    // Below level 55: pauses at `approve` for the person.
    c.call("governance.dial.set", json!({"value": 50}))
        .await
        .unwrap();
    answer(&mut c, &asked).await;
    let approve = waiting_at(&mut c, "approve").await;
    assert_eq!(
        approve["wait"]["action_key"], "doc.accept.acceptance_criteria",
        "{approve}"
    );
    let run_id = approve["run_id"].as_str().unwrap().to_owned();

    // Strip the local cached `action_key` to prove `/active` supplies and preserves it on
    // restart recovery, then raise the dial to 75 (>= 55) and restart.
    {
        let db = rusqlite::Connection::open(home.config().workflows.dir.join("workflows.sqlite"))
            .unwrap();
        db.execute(
            "UPDATE requirements_runs SET wait = json_remove(wait, '$.action_key') WHERE run_id = ?1",
            [&run_id],
        )
        .unwrap();
    }
    c.call("governance.dial.set", json!({"value": 75}))
        .await
        .unwrap();

    let (d, mut c) = restart(d, &home, &mock, &chat, &model, true).await;
    let done = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Some(r) = runs(&mut c).await.into_iter().next() {
                if r["status"] == "completed" {
                    return r;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "expected auto-approval after restart: {}",
            requests_seen(&mock)
        )
    });
    assert_eq!(done["status"], "completed", "{done}");

    let approve_respond = mock
        .requests()
        .into_iter()
        .filter(|(p, _)| p == "/v1/workflows/respond")
        .map(|(_, b)| b)
        .find(|b| b["choice"] == "approve")
        .expect("Brain received approve respond");
    assert_eq!(
        approve_respond["answered_by"], "auto",
        "automated approval must send answered_by=auto: {approve_respond}"
    );
    let user_respond = mock
        .requests()
        .into_iter()
        .filter(|(p, _)| p == "/v1/workflows/respond")
        .map(|(_, b)| b)
        .find(|b| b["choice"] == "answer")
        .expect("Brain received person answer respond");
    assert_eq!(
        user_respond["answered_by"], "user",
        "person answer must send answered_by=user: {user_respond}"
    );
    assert_private(&mock);
    d.shutdown().await;
}

// ── Who may answer a wait (`marked_answers`, tamma #867) ──────────────────────────────────

/// `(choice, answered_by)` of every answer the server received, in order.
fn answers_sent(mock: &MockBrain) -> Vec<(String, String)> {
    mock.requests()
        .into_iter()
        .filter(|(p, _)| p == "/v1/workflows/respond")
        .map(|(_, b)| {
            (
                b["choice"].as_str().unwrap_or_default().to_owned(),
                b["answered_by"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

/// Every `desktop-requirements` start declared `marked_answers` (old code did not: an older
/// cell is then told nothing, and an engine-20 cell sends it no marks).
fn declared_marked_answers(mock: &MockBrain) {
    let starts: Vec<Value> = mock
        .requests()
        .into_iter()
        .filter(|(p, b)| p == "/v1/workflows/start" && b["workflow_id"] == "desktop-requirements")
        .map(|(_, b)| b)
        .collect();
    assert!(!starts.is_empty());
    for b in starts {
        let caps = b["capabilities"].as_array().cloned().unwrap_or_default();
        assert!(caps.contains(&json!("marked_answers")));
    }
}

fn pair(choice: &str, by: &str) -> (String, String) {
    (choice.to_owned(), by.to_owned())
}

/// No approve was recorded but the person's.
async fn no_approve_but_the_persons(c: &mut Client) {
    let automatic = events_of(c)
        .await
        .into_iter()
        .filter(|e| {
            e["type"] == "REQUIREMENTS.RUN.ANSWERED"
                && e["payload"]["choice"] == "approve"
                && e["payload"]["answeredBy"] != "person"
        })
        .count();
    assert_eq!(automatic, 0);
}

async fn events_of(c: &mut Client) -> Vec<Value> {
    let mut out = Vec::new();
    let mut after = json!("0");
    loop {
        let page = c
            .call("events.replay", json!({"after_seq": after, "limit": 128}))
            .await
            .unwrap();
        out.extend(page["events"].as_array().cloned().unwrap_or_default());
        if page["has_more"] != true {
            break;
        }
        after = page["next_after_seq"].clone();
    }
    out
}

/// Signed in at dial 75, where the dial approves the requirements on the person's behalf.
async fn at_dial_75(home: &Home, mock: &MockBrain, model: &Arc<Model>) -> (RunningDaemon, Client) {
    let chat = ScriptedChat::new();
    let d = daemon(home, mock, &chat, model).await;
    let mut c = client(&d).await;
    sign_in(&mut c, home).await;
    c.call("governance.dial.set", json!({"value": 75}))
        .await
        .unwrap();
    (d, c)
}

async fn completed(c: &mut Client) -> Value {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Some(r) = runs(c).await.into_iter().next() {
                if r["status"] == "completed" {
                    return r;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap()
}

/// Waits until the server has refused `n` answers in all.
async fn refused(mock: &MockBrain, n: usize) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while mock
            .seen()
            .iter()
            .filter(|s| s.path == "/v1/workflows/respond" && s.status == 400)
            .count()
            < n
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the server refused the automatic answer");
}

/// An older cell sends no marks and takes the dial's approval as 0.1.70 did; the
/// Orchestrator's answer goes as `auto`, the person's as `user`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_cell_takes_the_dial_s_approval_sent_as_auto() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    let home = Home::new();
    home.seed_finished_tutorial();
    let model = Arc::new(Model::default());
    let (d, mut c) = at_dial_75(&home, &mock, &model).await;
    let _work = start_issue_work(&mut c).await;
    let asked = waiting_at(&mut c, "ask").await;
    answer(&mut c, &asked).await;
    completed(&mut c).await;
    assert_eq!(
        answers_sent(&mock),
        vec![pair("answer", "user"), pair("approve", "auto")]
    );
    // An older cell is still told this client reads marks.
    declared_marked_answers(&mock);
    d.shutdown().await;
}

/// An engine-20 cell that marks nothing refuses the dial's approval: the run goes on waiting,
/// the person sees the approval card with no word of the refusal, and their answer finishes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unmarked_approval_refused_by_the_cell_goes_back_to_the_person() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    mock.marked_answers_cell(&[&[]]);
    let home = Home::new();
    home.seed_finished_tutorial();
    let model = Arc::new(Model::default());
    let (d, mut c) = at_dial_75(&home, &mock, &model).await;
    let _work = start_issue_work(&mut c).await;
    let asked = waiting_at(&mut c, "ask").await;
    answer(&mut c, &asked).await;
    refused(&mock, 1).await;

    let run = waiting_at(&mut c, "approve").await;
    assert_eq!(run["status"], "active");
    assert_eq!(run["waiting_for"], "human");
    assert_eq!(run["wait"]["person_only"], true);
    assert_eq!(
        answers_sent(&mock),
        vec![pair("answer", "user"), pair("approve", "auto")]
    );

    // The refusal is in the run's events as the wait's id and a stable code, and nowhere else.
    let events = events_of(&mut c).await;
    let refusals: Vec<&Value> = events
        .iter()
        .filter(|e| e["type"] == "REQUIREMENTS.RUN.ANSWER_REFUSED")
        .collect();
    assert_eq!(refusals.len(), 1);
    assert_eq!(refusals[0]["payload"]["waitId"], run["wait"]["wait_id"]);
    assert_eq!(
        refusals[0]["payload"]["code"],
        "TAMMA_AI.APPROVAL_REQUIRES_USER"
    );
    let reopened = events
        .iter()
        .filter(|e| {
            e["type"] == "REQUIREMENTS.RUN.WAITING"
                && e["payload"]["waitId"] == run["wait"]["wait_id"]
        })
        .count();
    assert_eq!(reopened, 2, "the approval card did not show again");
    let notes: Vec<String> = events
        .iter()
        .filter(|e| e["type"] == "ORC.MESSAGE.APPENDED")
        .map(|e| {
            e["payload"]["text"]
                .as_str()
                .unwrap_or_default()
                .to_lowercase()
        })
        .collect();
    for (i, word) in ["refus", "requires_user", "could not take"]
        .into_iter()
        .enumerate()
    {
        assert!(
            !notes.iter().any(|n| n.contains(word)),
            "a chat note speaks of the refusal (word #{i})"
        );
    }

    c.call(
        "requirements.respond",
        json!({"run_id": run["run_id"], "wait_id": run["wait"]["wait_id"], "choice": "approve"}),
    )
    .await
    .unwrap();
    completed(&mut c).await;
    assert_eq!(
        answers_sent(&mock),
        vec![
            pair("answer", "user"),
            pair("approve", "auto"),
            pair("approve", "user")
        ]
    );
    assert_private(&mock);
    d.shutdown().await;
}

/// After the refusal, a restart picks the run up from the server and never sends the
/// automatic answer again: the wait stays the person's, and their approval finishes it. The
/// same on an engine-20 cell that marks nothing and on a Lite cell, which marks nothing and
/// refuses an automatic approve whatever the client declared, with the body it sends on the
/// wire (`bad_request`, the refusal named at the end of the message).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_after_the_refusal_never_sends_the_automatic_answer_again() {
    for lite in [false, true] {
        let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
        if lite {
            mock.lite_cell();
        } else {
            mock.marked_answers_cell(&[&[]]);
        }
        let home = Home::new();
        home.seed_finished_tutorial();
        let model = Arc::new(Model::default());
        let chat = ScriptedChat::new();
        let d = daemon(&home, &mock, &chat, &model).await;
        let mut c = client(&d).await;
        sign_in(&mut c, &home).await;
        c.call("governance.dial.set", json!({"value": 75}))
            .await
            .unwrap();
        let _work = start_issue_work(&mut c).await;
        let asked = waiting_at(&mut c, "ask").await;
        answer(&mut c, &asked).await;
        refused(&mock, 1).await;
        waiting_at(&mut c, "approve").await;

        let (d, mut c) = restart(d, &home, &mock, &chat, &model, true).await;
        let run = waiting_at(&mut c, "approve").await;
        assert_eq!(run["wait"]["person_only"], true, "lite: {lite}");
        // The recovered run waits on the person: a run in `human` sends nothing until answered.
        assert_eq!(run["status"], "active", "lite: {lite}");
        assert_eq!(run["phase"], "human", "lite: {lite}");
        assert_eq!(
            answers_sent(&mock),
            vec![pair("answer", "user"), pair("approve", "auto")],
            "lite: {lite}"
        );
        c.call(
            "requirements.respond",
            json!({"run_id": run["run_id"], "wait_id": run["wait"]["wait_id"], "choice": "approve"}),
        )
        .await
        .unwrap();
        completed(&mut c).await;
        assert_eq!(
            answers_sent(&mock),
            vec![
                pair("answer", "user"),
                pair("approve", "auto"),
                pair("approve", "user")
            ],
            "lite: {lite}"
        );
        d.shutdown().await;
    }
}

/// An engine-20 cell that marks `approve` takes the dial's approval, sent as `auto`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_marked_approval_is_sent_as_auto_and_taken() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    mock.marked_answers_cell(&[&[], &["approve"]]);
    let home = Home::new();
    home.seed_finished_tutorial();
    let model = Arc::new(Model::default());
    let (d, mut c) = at_dial_75(&home, &mock, &model).await;
    let _work = start_issue_work(&mut c).await;
    let asked = waiting_at(&mut c, "ask").await;
    answer(&mut c, &asked).await;
    completed(&mut c).await;
    assert_eq!(
        answers_sent(&mock),
        vec![pair("answer", "user"), pair("approve", "auto")]
    );
    // The cell marks `approve` only for a client that declared `marked_answers`.
    declared_marked_answers(&mock);
    assert!(
        !mock
            .seen()
            .iter()
            .any(|s| s.path == "/v1/workflows/respond" && s.status == 400),
        "a marked answer was refused"
    );
    d.shutdown().await;
}

/// Floor (b) on both kinds of cell: requirements that state an assumption which may change
/// existing behaviour (`keeps_existing: false`, or not said) are approved only by the person,
/// whatever the dial, even where the cell marked `approve` for the Orchestrator; one that
/// keeps existing behaviour is approved at the dial, sent as `auto`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_assumption_that_changes_behaviour_keeps_the_approval_for_the_person() {
    let keeps = json!({"about": "Header row", "chose": "Exports keep the header row they have.",
        "keeps_existing": true, "why": "Exports have one today"});
    for engine_20 in [false, true] {
        let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
        if engine_20 {
            mock.marked_answers_cell(&[&[], &["approve"]]);
        }
        let home = Home::new();
        home.seed_finished_tutorial();
        let model = Arc::new(Model {
            assumption: Some(keeps.clone()),
            ..Model::default()
        });
        let (d, mut c) = at_dial_75(&home, &mock, &model).await;
        let _work = start_issue_work(&mut c).await;
        let asked = waiting_at(&mut c, "ask").await;
        answer(&mut c, &asked).await;
        completed(&mut c).await;
        assert_eq!(
            answers_sent(&mock),
            vec![pair("answer", "user"), pair("approve", "auto")],
            "engine 20: {engine_20}"
        );
        d.shutdown().await;
    }
    let changes = json!({"about": "Header row", "chose": "Exports get a header row.",
        "keeps_existing": false, "changes": "Exports had no header row", "why": "No preference"});
    let unsaid = json!("Exports now get a header row they never had.");
    for (engine_20, assumption) in [
        (false, &changes),
        (true, &changes),
        (false, &unsaid),
        (true, &unsaid),
    ] {
        let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
        if engine_20 {
            mock.marked_answers_cell(&[&[], &["approve"]]);
        }
        let home = Home::new();
        home.seed_finished_tutorial();
        let model = Arc::new(Model {
            assumption: Some(assumption.clone()),
            ..Model::default()
        });
        let (d, mut c) = at_dial_75(&home, &mock, &model).await;
        let _work = start_issue_work(&mut c).await;
        let asked = waiting_at(&mut c, "ask").await;
        answer(&mut c, &asked).await;
        let run = waiting_at(&mut c, "approve").await;
        // The dial's decision is taken with the wait, in one transaction: a run waiting in
        // `human`, its wait shown to the person and no approve recorded, sends none.
        assert_eq!(run["phase"], "human", "engine 20: {engine_20}");
        let shown = events_of(&mut c)
            .await
            .into_iter()
            .filter(|e| {
                e["type"] == "REQUIREMENTS.RUN.WAITING"
                    && e["payload"]["waitId"] == run["wait"]["wait_id"]
            })
            .collect::<Vec<_>>();
        assert_eq!(shown.len(), 1, "engine 20: {engine_20}");
        assert_eq!(
            shown[0]["payload"]["automated"], false,
            "engine 20: {engine_20}"
        );
        no_approve_but_the_persons(&mut c).await;
        assert_eq!(
            answers_sent(&mock),
            vec![pair("answer", "user")],
            "engine 20: {engine_20}"
        );
        c.call(
            "requirements.respond",
            json!({"run_id": run["run_id"], "wait_id": run["wait"]["wait_id"], "choice": "approve"}),
        )
        .await
        .unwrap();
        completed(&mut c).await;
        assert_eq!(
            answers_sent(&mock),
            vec![pair("answer", "user"), pair("approve", "user")],
            "engine 20: {engine_20}"
        );
        d.shutdown().await;
    }
}
