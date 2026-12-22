//! Debugging on Tamma AI (`desktop-debug`) against a loopback mock Brain that runs the same
//! policy as the local engine: requirements gathered on the server mark the bug's cause
//! unknown, the approved work starts `desktop-debug` (not the issue cycle) with the same run
//! context, every stage runs here, a restart at the person's wait picks the same run up, and
//! the request, the report, the answers and the brief never reach the server or the disk.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use serde_json::{json, Value};
use tamma_brain_client::mock::{DevPolicy, MockBrain};
use tamma_workflows::devruns::stages::ScriptedDevAgent;
use tamma_workflows::devruns::{
    debug, DevBackend, DevDecision, Kind, LocalBackend, StartSpec, StepReceipt,
};
use tamma_workflows::ports::{PortError, ScriptedChat};
use tamma_workflows::requirements::stages::{RequirementsModel, RequirementsTurn};
use tamma_workflows::requirements::RunContext;
use tammad::{Client, RunningDaemon};

const MARKER: &str = "SENTINEL-devruns-brain";
/// A paid seat: debug and coding runs and `desktop-requirements` are full-Brain workflows (a
/// free seat runs on Lite, which serves only the reference pack).
const SEAT: &str = "h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s";
const REQUEST: &str = "ZEBRA-REQUEST: the CSV export crashes after deploying to Workers";

/// The server's debug and coding policies: the local engine's, behind the mock.
#[derive(Debug)]
struct Policies;

fn backend(workflow: &str) -> LocalBackend {
    let kind = if workflow == debug::WORKFLOW_ID {
        Kind::Debug
    } else {
        Kind::Coding
    };
    LocalBackend {
        kind,
        wait_secs: 86_400,
        review_round_cap: tamma_workflows::devruns::coding::DEFAULT_REVIEW_ROUND_CAP,
    }
}

fn wire(d: DevDecision) -> Value {
    match d {
        DevDecision::Execute {
            stage_id,
            step_seq,
            brief,
            ..
        } => json!({"kind": "execute", "stage_id": stage_id, "step_seq": step_seq, "brief": brief}),
        DevDecision::Await(w) => {
            let mut body = serde_json::to_value(&w).unwrap();
            body["step_seq"] = json!(0);
            if !body["expires_at_ms"].is_u64() {
                body["expires_at_ms"] = json!(4_102_444_800_000u64);
            }
            json!({"kind": "await_human", "body": body})
        }
        DevDecision::Complete { body } => json!({"kind": "complete", "body": body}),
        DevDecision::Escalate {
            stage_id,
            reason_code,
            message,
        } => {
            json!({"kind": "escalate", "body": {"stage_id": stage_id, "reason_code": reason_code, "message": message}})
        }
        DevDecision::Halt { message, .. } => {
            json!({"kind": "halt", "body": {"code": "step_budget_exhausted", "message": message}})
        }
    }
}

impl DevPolicy for Policies {
    fn start(&self, workflow_id: &str, labels: &[String], now_ms: u64) -> (String, Value) {
        let ctx = RunContext {
            device_id: "srv".into(),
            thread_id: "srv".into(),
            project_id: None,
            request_id: None,
            origin: "issue".into(),
        };
        let spec = StartSpec {
            labels: labels.to_vec(),
            ..Default::default()
        };
        let a = backend(workflow_id)
            .start("srv", &ctx, &spec, now_ms as i64)
            .unwrap();
        (a.token, wire(a.decision))
    }

    fn next_step(
        &self,
        workflow_id: &str,
        state: &str,
        step_seq: u32,
        stage_id: &str,
        receipt: &Value,
        now_ms: u64,
    ) -> Option<(String, Value)> {
        let r: StepReceipt = serde_json::from_value(receipt.clone()).unwrap();
        let a = backend(workflow_id)
            .next_step(state, step_seq, stage_id, &r, now_ms as i64)
            .unwrap();
        (!a.stale).then(|| (a.token, wire(a.decision)))
    }

    fn respond(
        &self,
        workflow_id: &str,
        state: &str,
        wait_id: &str,
        choice: &str,
        answer: Option<&str>,
        now_ms: u64,
    ) -> (String, Value) {
        let a = backend(workflow_id)
            .respond(state, wait_id, choice, answer, None, now_ms as i64)
            .unwrap();
        (a.token, wire(a.decision))
    }

    fn active(&self, _: &str, state: &str) -> Value {
        let s: Value = serde_json::from_str(state).unwrap_or_default();
        json!({"stage_id": s["stage"], "round": s["round"].as_u64().unwrap_or(0)})
    }
}

/// Requirements: clear, and the cause of the bug is unknown.
#[derive(Debug, Default)]
struct Model;

impl RequirementsModel for Model {
    fn turn(&self, turn: &RequirementsTurn) -> Result<String, PortError> {
        Ok(match turn.stage.as_str() {
            "assess" => json!({"score": 0.1, "confidence": 0.9, "rationale": "Clear.",
                "ambiguities": [], "causeUnknown": true}),
            _ => json!({"issueId": "x", "criteria": [
                {"id": "AC-1", "form": "checklist", "statement": "KIWI-DOC the export no longer crashes.", "asks": ["ASK-1", "ASK-2", "ASK-3", "ASK-4", "ASK-5", "ASK-6", "ASK-7", "ASK-8"]}],
                "summary": "KIWI-DOC export fix.", "outOfScope": [], "assumptions": []}),
        }
        .to_string())
    }
}

async fn daemon(
    home: &Home,
    mock: &MockBrain,
    chat: &Arc<ScriptedChat>,
    agent: &Arc<ScriptedDevAgent>,
) -> RunningDaemon {
    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    cfg.workflow_ports_injected = true;
    cfg.workflows.ports.chat = chat.clone();
    cfg.workflows.ports.requirements = Arc::new(Model);
    cfg.workflows.requirements.gate_work = true;
    cfg.workflows.devruns.enabled = true;
    let dev: Arc<dyn tamma_workflows::devruns::stages::DevAgent> = agent.clone();
    cfg.workflows.ports.dev_agent = Some(dev);
    tammad::start(cfg).await.unwrap()
}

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

async fn approval(c: &mut Client) -> Option<Value> {
    let runs = c
        .call("requirements.list", json!({"open_only": false}))
        .await
        .unwrap();
    runs["runs"][0]
        .as_object()
        .filter(|r| r["stage"] == "approve" && r["waiting_for_you"] == true)
        .map(|r| Value::Object(r.clone()))
}

/// Polls `probe` until it finds what it looks for; on a timeout, prints what is there.
macro_rules! until {
    ($what:expr, $c:expr, $mock:expr, $probe:expr) => {{
        let found = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(v) = $probe {
                    break v;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        match found {
            Ok(v) => v,
            Err(_) => {
                dump($c, $mock).await;
                panic!("timed out waiting for {}", $what)
            }
        }
    }};
}

/// What the runs look like (names and states only).
async fn dump(c: &mut Client, mock: &MockBrain) {
    let devruns = c
        .call("devruns.list", json!({"open_only": false}))
        .await
        .unwrap();
    let reqs = c
        .call("requirements.list", json!({"open_only": false}))
        .await
        .unwrap();
    let wfs = c.call("workflow.list", json!({})).await.unwrap();
    for w in wfs["workflows"].as_array().into_iter().flatten() {
        let st = c
            .call("workflow.status", json!({"workflow_id": w["workflow_id"]}))
            .await
            .unwrap();
        eprintln!(
            "work {} {} {} {}",
            st["definition_id"], st["status"], st["error"], st["escalation"]
        );
    }
    for r in reqs["runs"].as_array().into_iter().flatten() {
        eprintln!(
            "requirements {} {} cause_unknown={} next={}",
            r["status"], r["stage"], r["cause_unknown"], r["next_workflow_id"]
        );
    }
    for r in devruns["runs"].as_array().into_iter().flatten() {
        eprintln!(
            "devrun {} {} {} {} {}",
            r["kind"], r["status"], r["stage"], r["phase"], r["last_error"]
        );
    }
    let paths: Vec<String> = mock
        .requests()
        .into_iter()
        .map(|(p, b)| format!("{p} {}", b["workflow_id"]))
        .collect();
    eprintln!("sent {paths:?}");
}

async fn debug_run(c: &mut Client) -> Option<Value> {
    let list = c
        .call("devruns.list", json!({"open_only": false}))
        .await
        .unwrap();
    list["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["kind"] == "debug" && r["waiting_for_you"] == true)
        .cloned()
}

/// The person approves the work's checkout (`effect:worktree.create`) when it is asked for.
/// Returns whether an approval was open.
async fn approve_worktree(c: &mut Client) -> bool {
    let wfs = c.call("workflow.list", json!({})).await.unwrap();
    for w in wfs["workflows"].as_array().into_iter().flatten() {
        let inbox = c
            .call("task.inbox", json!({"workflow_id": w["workflow_id"]}))
            .await
            .unwrap();
        for t in inbox["tasks"].as_array().into_iter().flatten() {
            if t["action_key"] == "effect:worktree.create" {
                c.call(
                    "task.respond",
                    json!({"task_id": t["task_id"], "expected_revision": t["revision"],
                        "response": "accept", "command_id": format!("accept-{}", t["task_id"])}),
                )
                .await
                .unwrap();
                return true;
            }
        }
    }
    false
}

fn state_bytes(dir: &std::path::Path) -> Vec<u8> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(state_bytes(&p));
        } else if let Ok(b) = std::fs::read(&p) {
            out.extend_from_slice(&b);
        }
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn requirements_that_name_desktop_debug_start_the_hunt_here_with_the_same_context() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    mock.set_dev_policy(Arc::new(Policies));
    let home = Home::new();
    home.seed_finished_tutorial();
    let chat = ScriptedChat::new();
    let agent = ScriptedDevAgent::new();
    agent.on(
        Kind::Debug,
        debug::INTAKE,
        json!({"status": "succeeded", "document": "MANGO-REPORT export crashes for dev@example.invalid.",
            "environment": "target_runtime", "verdict": "clarify",
            "questions": [{"text": "PAPAYA which export format crashes?", "options": ["CSV", "PDF"]}]}),
    );
    let d = daemon(&home, &mock, &chat, &agent).await;
    let mut c = client(&d).await;
    sign_in(&mut c, &home).await;
    confirm_test_command(&mut c, &home.dir.path().join("shop"), &["cargo", "test"]).await;

    c.call(
        "workflow.start",
        json!({"definition_id": "tamma-ai.issue-to-pr", "project_id": "shop",
            "title": "Fix crash on export", "brief": REQUEST, "wait": false,
            "repo_path": home.dir.path().join("shop"), "test_command": ["cargo", "test"],
            "requirements": {"origin": "issue", "request_id": "issue-12"}}),
    )
    .await
    .unwrap();

    // The person approves the requirements; the server names `desktop-debug` next.
    let req = until!(
        "the requirements approval",
        &mut c,
        &mock,
        approval(&mut c).await
    );
    c.call(
        "requirements.respond",
        json!({"run_id": req["run_id"], "wait_id": req["wait"]["wait_id"], "choice": "approve"}),
    )
    .await
    .unwrap();

    // The hunt needs the work's checkout: it waits for the person's approval first.
    let mut asked = false;
    let run = until!("the debug run's question", &mut c, &mock, {
        asked |= approve_worktree(&mut c).await;
        debug_run(&mut c).await
    });
    assert!(asked, "the checkout was created without an approval");
    assert_eq!(run["engine"], "brain", "{run}");
    assert_eq!(run["workflow_id"], debug::WORKFLOW_ID);
    let started: Vec<Value> = mock
        .requests()
        .into_iter()
        .filter(|(p, _)| p == "/v1/workflows/start")
        .map(|(_, b)| b)
        .collect();
    assert!(
        started
            .iter()
            .all(|b| b["workflow_id"] != "desktop-issue-cycle"),
        "the generic cycle never ran the hunt"
    );
    let req_ctx = mock.run_context(&mock.requirements_runs()[0]).unwrap();
    let debug_start = started
        .iter()
        .find(|b| b["workflow_id"] == debug::WORKFLOW_ID)
        .unwrap();
    assert_eq!(debug_start["issue"]["title"], "Desktop bug report");
    assert_eq!(
        debug_start["run_context"], req_ctx,
        "the same run context as the requirements run"
    );
    // The intake step ran here with the server's brief.
    assert!(agent.calls()[0].prompt.contains(MARKER));

    // Restart at the question: the same run and wait, with this computer's wording.
    d.shutdown().await;
    let d = daemon(&home, &mock, &chat, &agent).await;
    let mut c = client(&d).await;
    let after = until!(
        "the same question after a restart",
        &mut c,
        &mock,
        debug_run(&mut c).await
    );
    assert_eq!(after["run_id"], run["run_id"]);
    assert_eq!(after["wait"]["wait_id"], run["wait"]["wait_id"]);
    let detail = c
        .call("devruns.get", json!({"run_id": after["run_id"]}))
        .await
        .unwrap();
    assert_eq!(
        detail["wait"]["questions"][0]["text"],
        "PAPAYA which export format crashes?"
    );
    assert_eq!(mock.dev_runs().len(), 1, "never started again");

    // The person stops the hunt: it escalates on the server too.
    c.call(
        "devruns.respond",
        json!({"run_id": after["run_id"], "wait_id": after["wait"]["wait_id"], "choice": "escalate"}),
    )
    .await
    .unwrap();
    let run_id = after["run_id"].clone();
    let done = until!("the run to end", &mut c, &mock, {
        let r = c
            .call("devruns.get", json!({"run_id": run_id}))
            .await
            .unwrap();
        (r["status"] != "active").then_some(r)
    });
    assert_eq!(done["status"], "escalated", "{}", done["outcome_code"]);
    assert_eq!(mock.dev_runs()[0].3.as_deref(), Some("escalated"));
    // The work run escalates with it (it does not fail): the person sees it in the inbox.
    let work = until!("the work run to escalate", &mut c, &mock, {
        let wfs = c.call("workflow.list", json!({})).await.unwrap();
        let id = wfs["workflows"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|w| w["definition_id"] == "tamma-ai.issue-to-pr")
            .map(|w| w["workflow_id"].clone());
        match id {
            Some(id) => {
                let st = c
                    .call("workflow.status", json!({"workflow_id": id}))
                    .await
                    .unwrap();
                (st["status"] == "escalated").then_some(st)
            }
            None => None,
        }
    });
    assert_eq!(work["escalation"]["source"], "tamma_ai", "{work}");

    let sent = mock
        .request_bodies()
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    for (i, canary) in [
        "ZEBRA-REQUEST",
        "MANGO-REPORT",
        "PAPAYA",
        "KIWI-DOC",
        "example.invalid",
        MARKER,
    ]
    .into_iter()
    .enumerate()
    {
        assert!(!sent.contains(canary), "canary #{i} reached Tamma AI");
    }
    let disk = state_bytes(home.dir.path());
    assert!(
        !disk.windows(MARKER.len()).any(|w| w == MARKER.as_bytes()),
        "the brief reached the disk"
    );
    d.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gateway_that_answers_not_a_root_leaves_the_run_to_expire_and_nothing_is_sent_again() {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    mock.set_dev_policy(Arc::new(Policies));
    let home = Home::new();
    home.seed_finished_tutorial();
    let chat = ScriptedChat::new();
    let agent = ScriptedDevAgent::new();
    agent.on(
        Kind::Debug,
        debug::INTAKE,
        json!({"status": "succeeded", "document": "MANGO-REPORT export crashes.",
            "environment": "target_runtime", "verdict": "clarify",
            "questions": [{"text": "Which export format crashes?", "options": ["CSV", "PDF"]}]}),
    );
    let d = daemon(&home, &mock, &chat, &agent).await;
    let mut c = client(&d).await;
    sign_in(&mut c, &home).await;
    confirm_test_command(&mut c, &home.dir.path().join("shop"), &["cargo", "test"]).await;
    c.call(
        "workflow.start",
        json!({"definition_id": "tamma-ai.issue-to-pr", "project_id": "shop",
            "title": "Fix crash on export", "brief": REQUEST, "wait": false,
            "repo_path": home.dir.path().join("shop"), "test_command": ["cargo", "test"],
            "requirements": {"origin": "issue", "request_id": "issue-13"}}),
    )
    .await
    .unwrap();
    let req = until!(
        "the requirements approval",
        &mut c,
        &mock,
        approval(&mut c).await
    );
    c.call(
        "requirements.respond",
        json!({"run_id": req["run_id"], "wait_id": req["wait"]["wait_id"], "choice": "approve"}),
    )
    .await
    .unwrap();
    let run = until!("the debug run's question", &mut c, &mock, {
        approve_worktree(&mut c).await;
        debug_run(&mut c).await
    });

    // The gateway cannot cancel this run yet: it answers `not_a_root`. The run still ends
    // here, cleanly, and the cancel counts as done.
    mock.inject(
        "/v1/workflows/cancel",
        409,
        tamma_brain_client::protocol::ErrorCode::NotARoot,
    );
    let before = mock.count("/v1/workflows/cancel");
    c.call("devruns.cancel", json!({"run_id": run["run_id"]}))
        .await
        .unwrap();
    let after = c
        .call("devruns.get", json!({"run_id": run["run_id"]}))
        .await
        .unwrap();
    assert_eq!(after["status"], "cancelled", "{after}");
    assert!(after["last_error"].is_null(), "{after}");
    assert_eq!(mock.count("/v1/workflows/cancel"), before + 1);
    // The token was forgotten: neither a resume nor a restart sends the cancel again, and
    // the run is left to expire on Tamma AI.
    c.call("devruns.resume", json!({})).await.unwrap();
    assert_eq!(mock.count("/v1/workflows/cancel"), before + 1);
    d.shutdown().await;
    let d = daemon(&home, &mock, &chat, &agent).await;
    let mut c = client(&d).await;
    c.call("devruns.resume", json!({})).await.unwrap();
    assert_eq!(mock.count("/v1/workflows/cancel"), before + 1);
    assert_eq!(mock.dev_runs()[0].3, None, "left to expire there");
    d.shutdown().await;
}
