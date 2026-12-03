//! `devruns.*` over IPC: a work run whose bug has an unknown cause waits on its debug run's
//! question, Tamma Desktop sees the hunt and answers, a client without the person's session
//! cannot answer or cancel, and cancel ends the run.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::process::Command;
use std::time::Duration;

use common::{client, confirm_test_command, Home};
use serde_json::{json, Value};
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
    raw.call("devruns.list", json!({})).await.unwrap();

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
