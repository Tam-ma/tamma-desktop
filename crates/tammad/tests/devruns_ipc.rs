//! `devruns.*` over IPC: a work run whose bug has an unknown cause waits on its debug run's
//! question, Tamma Desktop sees the hunt and answers, a client without the person's session
//! cannot answer or cancel, and cancel ends the run.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::process::Command;
use std::time::Duration;

use common::{client, confirm_test_command, Home};
use serde_json::{json, Value};
use tamma_core::CommandId;
use tamma_workflows::devruns::stages::ScriptedDevAgent;
use tamma_workflows::devruns::{debug, Kind};
use tamma_workflows::ports::{ScriptedAgent, ScriptedRunner};
use tammad::{Client, CODE_USER_SESSION_REQUIRED};

fn error_code(err: &tammad::ClientError) -> Option<&str> {
    err.rpc()?
        .data
        .as_ref()?
        .get("code")
        .and_then(Value::as_str)
}

fn git(dir: &std::path::Path, args: &[&str]) {
    let ok = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()
        .unwrap()
        .success();
    assert!(ok, "git {args:?}");
}

async fn debug_run(c: &mut Client) -> Value {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let list = c
                .call("devruns.list", json!({"open_only": false}))
                .await
                .unwrap();
            if let Some(r) = list["runs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["kind"] == "debug" && r["phase"] == "human")
            {
                return r.clone();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn desktop_answers_debug_questions_and_other_clients_cannot() {
    let home = Home::new();
    home.seed_finished_tutorial();
    let repo = home.dir.path().join("shop");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join("README.md"), "shop\n").unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@example.invalid"]);
    git(&repo, &["add", "-A"]);
    git(
        &repo,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "init"],
    );

    let agent = ScriptedDevAgent::new();
    agent.on(
        Kind::Debug,
        debug::INTAKE,
        json!({"status": "succeeded", "document": "Export crashes.", "environment": "local",
            "verdict": "clarify", "questions": [{"text": "Which format crashes?", "options": ["CSV", "PDF"]}]}),
    );
    let mut cfg = home.config();
    cfg.workflows.devruns.enabled = true;
    cfg.workflow_ports_injected = true;
    cfg.workflows.ports.agent = ScriptedAgent::new();
    cfg.workflows.ports.runner = ScriptedRunner::new();
    let dev: std::sync::Arc<dyn tamma_workflows::devruns::stages::DevAgent> = agent.clone();
    cfg.workflows.ports.dev_agent = Some(dev);
    let daemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&daemon).await;
    c.call("governance.dial.set", json!({"value": 90}))
        .await
        .unwrap();
    confirm_test_command(&mut c, &repo, &["cargo", "test"]).await;
    c.call(
        "workflow.start",
        json!({"definition_id": "adl.issue-to-pr", "project_id": "shop", "issue_id": "ISSUE-1",
            "title": "Fix crash on export", "brief": "Export crashes", "wait": false,
            "repo_path": repo.to_string_lossy(), "test_command": ["cargo", "test"],
            "input": {"cause_unknown": true}}),
    )
    .await
    .unwrap();
    let run = debug_run(&mut c).await;
    assert_eq!(run["workflow_id"], debug::LOCAL_WORKFLOW_ID);
    assert_eq!(run["waiting_for_you"], true);
    let run_id = run["run_id"].clone();
    let detail = c
        .call("devruns.get", json!({"run_id": run_id}))
        .await
        .unwrap();
    assert_eq!(
        detail["wait"]["questions"][0]["text"],
        "Which format crashes?"
    );
    assert_eq!(detail["documents"][0]["body"], "Export crashes.");

    // A client without Tamma Desktop's session cannot answer or cancel; it can read.
    let mut raw = Client::connect_and_hello(daemon.endpoint(), "untrusted-local")
        .await
        .unwrap();
    let answer = json!({"run_id": run_id, "wait_id": run["wait"]["wait_id"], "choice": "escalate"});
    let err = raw
        .call("devruns.respond", answer.clone())
        .await
        .unwrap_err();
    assert_eq!(
        error_code(&err),
        Some(CODE_USER_SESSION_REQUIRED),
        "{err:?}"
    );
    let err = raw
        .call("devruns.cancel", json!({"run_id": run_id}))
        .await
        .unwrap_err();
    assert_eq!(
        error_code(&err),
        Some(CODE_USER_SESSION_REQUIRED),
        "{err:?}"
    );
    // Nor run a held step again (benchmark v0.1.40 roombook n=209): only the person does.
    let err = raw
        .call("devruns.retry", json!({"run_id": run_id}))
        .await
        .unwrap_err();
    assert_eq!(
        error_code(&err),
        Some(CODE_USER_SESSION_REQUIRED),
        "{err:?}"
    );
    raw.call("devruns.list", json!({})).await.unwrap();

    // Read the next intake prompt: a successful RPC alone does not show the agent got the answer.
    agent.on(
        Kind::Debug,
        debug::INTAKE,
        json!({"status":"succeeded", "document":"CSV export crashes.",
        "environment":"local","verdict":"clarify","questions":[{"text":"Which version?"}]}),
    );
    c.call(
        "devruns.respond",
        json!({"run_id":run_id,"wait_id":run["wait"]["wait_id"],
        "choice":"answer","answers":[{"question_id":detail["wait"]["questions"][0]["id"],
        "answer":"CSV files with empty invoice rows"}]}),
    )
    .await
    .unwrap();
    let next = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Some(turn) = agent
                .calls()
                .into_iter()
                .filter(|t| t.stage == debug::INTAKE)
                .nth(1)
            {
                break turn;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(next
        .prompt
        .contains("Q: Which format crashes?\nA: CSV files with empty invoice rows"));

    // Desktop cancels: the run ends.
    c.call("devruns.cancel", json!({"run_id": run_id}))
        .await
        .unwrap();
    let detail = c
        .call("devruns.get", json!({"run_id": run_id}))
        .await
        .unwrap();
    assert_eq!(detail["status"], "cancelled");
    daemon.shutdown().await;
}

#[derive(Debug)]
struct BlockingDevAgent {
    entered: std::sync::Mutex<Option<std::sync::mpsc::Sender<()>>>,
    release: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

impl tamma_workflows::devruns::stages::DevAgent for BlockingDevAgent {
    fn turn(
        &self,
        _turn: &tamma_workflows::devruns::stages::DevTurn,
    ) -> Result<tamma_workflows::devruns::stages::DevReply, tamma_workflows::ports::PortError> {
        if let Some(tx) = self.entered.lock().unwrap().take() {
            let _ = tx.send(());
        }
        if let Some(rx) = self.release.lock().unwrap().take() {
            let _ = rx.recv_timeout(Duration::from_secs(15));
        }
        Ok(tamma_workflows::devruns::stages::DevReply {
            raw: json!({
                "status": "succeeded",
                "document": "Export crashes.",
                "environment": "local",
                "verdict": "clarify",
                "questions": [{"text": "Which format crashes?", "options": ["CSV", "PDF"]}]
            })
            .to_string(),
            ..Default::default()
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_activity_counts_active_devrun_while_parent_workflow_waits() {
    let home = Home::new();
    home.seed_finished_tutorial();
    let repo = home.dir.path().join("shop");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join("README.md"), "shop\n").unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@example.invalid"]);
    git(&repo, &["add", "-A"]);
    git(
        &repo,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "init"],
    );

    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let agent = std::sync::Arc::new(BlockingDevAgent {
        entered: std::sync::Mutex::new(Some(entered_tx)),
        release: std::sync::Mutex::new(Some(release_rx)),
    });

    let mut cfg = home.config();
    cfg.workflows.devruns.enabled = true;
    cfg.workflow_ports_injected = true;
    cfg.workflows.ports.agent = ScriptedAgent::new();
    cfg.workflows.ports.runner = ScriptedRunner::new();
    cfg.workflows.ports.dev_agent = Some(agent);
    let daemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&daemon).await;
    c.call("governance.dial.set", json!({"value": 90}))
        .await
        .unwrap();
    confirm_test_command(&mut c, &repo, &["cargo", "test"]).await;

    let started = c
        .call(
            "workflow.start",
            json!({"definition_id": "adl.issue-to-pr", "project_id": "shop", "issue_id": "ISSUE-2",
                "title": "Fix crash on export", "brief": "Export crashes", "wait": false,
                "repo_path": repo.to_string_lossy(), "test_command": ["cargo", "test"],
                "input": {"cause_unknown": true}}),
        )
        .await
        .unwrap();
    let workflow_id = started["workflow_id"].as_str().unwrap().to_owned();

    // Wait until the debug run's turn is actually executing in-flight.
    tokio::task::spawn_blocking(move || entered_rx.recv_timeout(Duration::from_secs(30)).unwrap())
        .await
        .unwrap();

    // Wait until the parent workflow has transitioned to `waiting` (gate = `devrun`).
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let status = c
                .call("workflow.status", json!({"workflow_id": workflow_id}))
                .await
                .unwrap();
            if status["status"] == "waiting" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();

    // Even though the parent workflow is `waiting`, the active devrun turn is mid-flight,
    // so `daemon.activity` must report 1 (triggering QuitDialog instead of silent shutdown).
    let activity = c.call("daemon.activity", json!({})).await.unwrap();
    assert_eq!(activity, json!(1));

    // Release the turn so the debug run pauses waiting for the person (`phase = 'human'`).
    let _ = release_tx.send(());
    let run = debug_run(&mut c).await;
    assert_eq!(run["waiting_for_you"], true);
    let activity = c.call("daemon.activity", json!({})).await.unwrap();
    assert_eq!(activity, json!(0));

    // After cancellation and once the woken parent workflow settles to rejected, activity is 0.
    c.call("devruns.cancel", json!({"run_id": run["run_id"]}))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let status = c
                .call("workflow.status", json!({"workflow_id": workflow_id}))
                .await
                .unwrap();
            if status["status"] == "rejected" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let activity = c.call("daemon.activity", json!({})).await.unwrap();
    assert_eq!(activity, json!(0));
    daemon.shutdown().await;
}

/// Benchmark v0.1.40 roombook n=209: a debug turn whose outcome is unknown holds its step.
/// Tamma Desktop's session reaches `devruns.retry`, which lifts the hold, and the step runs
/// again as a fresh turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn desktop_runs_a_held_step_again() {
    let home = Home::new();
    home.seed_finished_tutorial();
    let repo = home.dir.path().join("shop");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join("README.md"), "shop\n").unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@example.invalid"]);
    git(&repo, &["add", "-A"]);
    git(
        &repo,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "init"],
    );

    let agent = ScriptedDevAgent::new();
    let mut uncertain = tamma_workflows::ports::PortError::retryable("The process disconnected.");
    uncertain.outcome_unknown = true;
    agent.fail(Kind::Debug, debug::INTAKE, uncertain);
    agent.on(
        Kind::Debug,
        debug::INTAKE,
        json!({"status": "succeeded", "document": "Export crashes.", "environment": "local",
            "verdict": "clarify", "questions": [{"text": "Which format crashes?"}]}),
    );
    let mut cfg = home.config();
    cfg.workflows.devruns.enabled = true;
    cfg.workflow_ports_injected = true;
    cfg.workflows.ports.agent = ScriptedAgent::new();
    cfg.workflows.ports.runner = ScriptedRunner::new();
    let dev: std::sync::Arc<dyn tamma_workflows::devruns::stages::DevAgent> = agent.clone();
    cfg.workflows.ports.dev_agent = Some(dev);
    let daemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&daemon).await;
    c.call("governance.dial.set", json!({"value": 90}))
        .await
        .unwrap();
    confirm_test_command(&mut c, &repo, &["cargo", "test"]).await;
    c.call(
        "workflow.start",
        json!({"definition_id": "adl.issue-to-pr", "project_id": "shop", "issue_id": "ISSUE-3",
            "title": "Fix crash on export", "brief": "Export crashes", "wait": false,
            "repo_path": repo.to_string_lossy(), "test_command": ["cargo", "test"],
            "input": {"cause_unknown": true}}),
    )
    .await
    .unwrap();

    let held = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let list = c
                .call("devruns.list", json!({"open_only": false}))
                .await
                .unwrap();
            if let Some(r) = list["runs"].as_array().unwrap().iter().find(|r| {
                r["kind"] == "debug" && r["last_error_code"] == "DEVRUN.AGENT.RECONCILE_REQUIRED"
            }) {
                return r.clone();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(held["status"], "active");

    let retried = c
        .call(
            "devruns.retry",
            json!({"run_id": held["run_id"], "command_id": CommandId::generate().to_string()}),
        )
        .await
        .unwrap();
    assert!(retried.get("last_error_code").is_none(), "{retried}");

    // The step ran again: the second intake turn asks its question and the run waits for you.
    let run = debug_run(&mut c).await;
    assert_eq!(run["run_id"], held["run_id"]);
    assert_eq!(
        agent
            .calls()
            .iter()
            .filter(|t| t.stage == debug::INTAKE)
            .count(),
        2
    );
    daemon.shutdown().await;
}

/// The latest status the stored events gave a sub-thread of work run `work`, and what it said
/// it waits on.
async fn sub_thread_status(c: &mut Client, work: &str) -> (Value, Value) {
    let mut latest = (Value::Null, Value::Null);
    let mut after = json!("0");
    loop {
        let page = c
            .call("events.replay", json!({"after_seq": after, "limit": 128}))
            .await
            .unwrap();
        for e in page["events"].as_array().unwrap() {
            let ty = e["type"].as_str();
            if matches!(
                ty,
                Some("SUBTHREAD.SPAWN.RECORDED" | "SUBTHREAD.STATUS.CHANGED")
            ) && e["payload"]["workflowId"] == work
            {
                latest = (
                    e["payload"]["status"].clone(),
                    e["payload"]["waitingOn"].clone(),
                );
            }
        }
        if page["has_more"] != true {
            return latest;
        }
        after = page["next_after_seq"].clone();
    }
}

async fn until_sub_thread(c: &mut Client, work: &str, status: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let (now, on) = sub_thread_status(c, work).await;
            if now == status {
                return on;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the sub-thread never said {status}"))
}

/// #487: the daemon itself installs the listener that a coding or debug turn's tool approval
/// tells (no test installs it by hand): raising one marks the stage sub-thread "Waiting on
/// you", resolving it marks it working again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_daemon_tells_the_sub_thread_when_a_debug_turn_raises_or_resolves_a_tool_approval() {
    let home = Home::new();
    home.seed_finished_tutorial();
    let repo = home.dir.path().join("shop");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join("README.md"), "shop\n").unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@example.invalid"]);
    git(&repo, &["add", "-A"]);
    git(
        &repo,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "init"],
    );

    let agent = ScriptedDevAgent::new();
    agent.on(
        Kind::Debug,
        debug::INTAKE,
        json!({"status": "succeeded", "document": "Export crashes.", "environment": "local",
            "verdict": "clarify", "questions": [{"text": "Which format crashes?", "options": ["CSV", "PDF"]}]}),
    );
    agent.hold(debug::INTAKE);
    // A failed assertion still lets the held turn go, so the daemon can stop.
    struct Release(std::sync::Arc<ScriptedDevAgent>);
    impl Drop for Release {
        fn drop(&mut self) {
            self.0.release();
        }
    }
    let _release = Release(agent.clone());
    let mut cfg = home.config();
    cfg.workflows.devruns.enabled = true;
    cfg.workflow_ports_injected = true;
    cfg.workflows.ports.agent = ScriptedAgent::new();
    cfg.workflows.ports.runner = ScriptedRunner::new();
    let dev: std::sync::Arc<dyn tamma_workflows::devruns::stages::DevAgent> = agent.clone();
    cfg.workflows.ports.dev_agent = Some(dev);
    let daemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&daemon).await;
    c.call("governance.dial.set", json!({"value": 90}))
        .await
        .unwrap();
    confirm_test_command(&mut c, &repo, &["cargo", "test"]).await;
    let started = c
        .call(
            "workflow.start",
            json!({"definition_id": "adl.issue-to-pr", "project_id": "shop", "issue_id": "ISSUE-4",
                "title": "Fix crash on export", "brief": "Export crashes", "wait": false,
                "repo_path": repo.to_string_lossy(), "test_command": ["cargo", "test"],
                "input": {"cause_unknown": true}}),
        )
        .await
        .unwrap();
    let work = started["workflow_id"].as_str().unwrap().to_owned();

    // The debug run's turn is working, and the work run waits on it: not on the person.
    tokio::time::timeout(Duration::from_secs(30), async {
        while !agent.holding() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the debug turn never started");
    assert_eq!(until_sub_thread(&mut c, &work, "running").await, "coding");

    // The turn asks the person to approve a tool: only the daemon's listener hears it.
    agent.raise_pending_approvals(&work, 1);
    assert_eq!(until_sub_thread(&mut c, &work, "waiting").await, "person");
    // Answered: working again.
    agent.raise_pending_approvals(&work, 0);
    assert_eq!(until_sub_thread(&mut c, &work, "running").await, "coding");

    agent.release();
    let run = debug_run(&mut c).await;
    assert_eq!(run["waiting_for_you"], true);
    daemon.shutdown().await;
}
