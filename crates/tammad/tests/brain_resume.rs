//! A Tamma AI run goes on after Tamma restarts, through the real daemon and a loopback mock
//! Brain: stopped at a question, stopped in the middle of a step, and stopped right after a
//! push whose receipt never reached the Brain. Each time the same run finishes exactly once:
//! no second start, no finished step again, no second push, and one line in the chat that
//! says the run went on.
#![cfg(unix)]
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;
#[path = "common/fake_provider.rs"]
#[allow(dead_code)]
mod fake_provider;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use common::{client, confirm_test_command, Home};
use serde_json::{json, Value};
use tamma_brain_client::mock::MockBrain;
use tamma_brain_client::protocol::{ExactCall, ModelTier, Role};
use tammad::{Client, RunningDaemon};

const MARKER: &str = "RESUME-BRIEF-SENTINEL";
const SEAT: &str = "h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s";
/// The chat message kind that says a run went on after a restart.
const RESUMED: &str = "tamma_ai.resumed";

async fn call(c: &mut Client, method: &str, params: Value) -> Value {
    c.call(method, params)
        .await
        .unwrap_or_else(|e| panic!("{method}: {e}"))
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A project on `main` with one baseline commit.
fn project(home: &Home) -> PathBuf {
    let repo = home.dir.path().join("example");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join("change.txt"), "before").unwrap();
    std::fs::write(
        repo.join("verify.js"),
        "require('fs').readFileSync('change.txt','utf8');",
    )
    .unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Local Developer"]);
    git(&repo, &["config", "user.email", "local@example.invalid"]);
    git(&repo, &["add", "."]);
    git(
        &repo,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "baseline"],
    );
    repo
}

/// A bare `origin` the project pushes to (no GitHub remote: Tamma's push is its local one).
fn origin(home: &Home, repo: &Path) {
    let bare = home.dir.path().join("origin.git");
    std::fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "-q", "--bare", "-b", "main"]);
    git(repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
    git(repo, &["push", "-q", "-u", "origin", "main"]);
}

/// The pushes Tamma made for `workflow_id` (each push effect it dispatched and completed).
async fn push_effects(c: &mut Client, workflow_id: &str) -> usize {
    let mut after = json!("0");
    let mut n = 0;
    loop {
        let page = call(
            c,
            "events.replay",
            json!({"after_seq": after, "limit": 128}),
        )
        .await;
        n += page["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| {
                let text = e.to_string();
                e["type"] == "WORKFLOW.EFFECT.COMPLETED"
                    && text.contains(workflow_id)
                    && text.contains("effect:git.push")
            })
            .count();
        if page["has_more"] != true {
            return n;
        }
        after = page["next_after_seq"].clone();
    }
}

/// Runs a test's body, or fails it if it never ends (a hang is a failure, not a stuck run).
async fn bounded(body: impl std::future::Future<Output = ()>) {
    tokio::time::timeout(Duration::from_secs(300), body)
        .await
        .expect("the test never ended");
}

async fn boot(home: &Home, mock: &MockBrain) -> (RunningDaemon, Client) {
    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    let d = tammad::start(cfg).await.unwrap();
    let c = client(&d).await;
    (d, c)
}

/// The first start: the project, two fake accounts, Tamma AI signed in, a confirmed test
/// command. All of it is kept for the next start.
async fn first_boot(
    home: &Home,
    mock: &MockBrain,
    repo: &Path,
    rules: Value,
) -> (RunningDaemon, Client, String) {
    let (d, mut c) = boot(home, mock).await;
    let registered = call(&mut c, "project.add", json!({"path": repo})).await;
    let id = registered["project_id"].as_str().unwrap().to_owned();
    fake_provider::register_pair(
        &mut c,
        home.dir.path(),
        &id,
        json!({ "rules": rules }),
        "claude",
    )
    .await;
    call(&mut c, "brain.configure", json!({"tamma_ai_enabled": true})).await;
    call(&mut c, "brain.workflow_consent", json!({})).await;
    call(
        &mut c,
        "brain.auth.set_session",
        json!({"seat_jwt": SEAT, "auto_register_device": true}),
    )
    .await;
    call(&mut c, "governance.dial.set", json!({"value": 94})).await;
    confirm_test_command(&mut c, repo, &["node", "verify.js"]).await;
    (d, c, id)
}

/// Replaces the fake accounts' rules (kept beside the test's Tamma folder).
fn set_rules(home: &Home, rules: Value) {
    let path = home.dir.path().join("script.json");
    let mut script: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    script["rules"] = rules;
    std::fs::write(&path, script.to_string()).unwrap();
}

async fn start(c: &mut Client, project: &str, playbook: &str) -> String {
    let started = call(
        c,
        "workflow.start",
        json!({"definition_id": format!("tamma-ai.{playbook}"), "project_id": project,
               "brief": "Update the project", "wait": false, "base_ref": "main",
               "test_command": ["node", "verify.js"]}),
    )
    .await;
    started["workflow_id"].as_str().unwrap().to_owned()
}

async fn status(c: &mut Client, workflow_id: &str) -> Value {
    call(c, "workflow.status", json!({"workflow_id": workflow_id})).await
}

/// Accepts every card the run shows (approvals, the review) until `done` says so or the run
/// stops running.
async fn drive_cards(
    c: &mut Client,
    mock: &MockBrain,
    workflow_id: &str,
    mut done: impl FnMut() -> bool,
) -> Value {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let inbox = call(c, "task.inbox", json!({"workflow_id": workflow_id})).await;
        if let Some(task) = inbox["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["subject"]["kind"] != "not_done")
        {
            call(
                c,
                "task.respond",
                json!({"task_id": task["task_id"], "expected_revision": task["revision"],
                       "command_id": format!("accept-{}", task["task_id"].as_str().unwrap()),
                       "response": "accept"}),
            )
            .await;
        }
        let run = status(c, workflow_id).await;
        if done() || !matches!(run["status"].as_str(), Some("running" | "waiting")) {
            return run;
        }
        assert!(
            Instant::now() < deadline,
            "the run never got there: {run}\nBrain calls: {:?}",
            brain_trail(mock)
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Each Brain call: its path, and for a step its stage, receipt status and note.
fn brain_trail(mock: &MockBrain) -> Vec<String> {
    mock.requests()
        .iter()
        .map(|(p, b)| {
            format!(
                "{p} {} {} {}",
                b["stage_id"], b["receipt"]["status"], b["receipt"]["notes"]
            )
        })
        .collect()
}

fn run_id(run: &Value) -> String {
    run["outputs"]["cloud_binding"]["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("no Tamma AI run: {run}"))
        .to_owned()
}

/// The next-step receipts the Brain got for `stage`.
fn receipts_for(mock: &MockBrain, stage: &str) -> usize {
    mock.requests()
        .iter()
        .filter(|(p, b)| p == "/v1/workflows/next-step" && b["stage_id"] == stage)
        .count()
}

/// The provider turns whose brief is `stage`'s.
fn turns_for(home: &Home, stage: &str) -> usize {
    let needle = format!("## {stage}");
    fake_provider::calls(home.dir.path())
        .iter()
        .filter(|c| c["prompt"].as_str().is_some_and(|p| p.contains(&needle)))
        .count()
}

/// The chat messages of `kind` for `run_id`.
async fn chat_lines(c: &mut Client, kind: &str, run_id: &str) -> Vec<Value> {
    let mut after = json!("0");
    let mut found = Vec::new();
    loop {
        let page = call(
            c,
            "events.replay",
            json!({"after_seq": after, "limit": 128}),
        )
        .await;
        found.extend(
            page["events"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| {
                    e["type"] == "ORC.MESSAGE.APPENDED"
                        && e["payload"]["kind"] == kind
                        && e["payload"]["runId"] == run_id
                })
                .cloned(),
        );
        if page["has_more"] != true {
            return found;
        }
        after = page["next_after_seq"].clone();
    }
}

async fn assert_one_resumed_line(c: &mut Client, run_id: &str) {
    let lines = chat_lines(c, RESUMED, run_id).await;
    assert_eq!(lines.len(), 1, "one chat line: {lines:?}");
    let text = lines[0]["payload"]["text"].as_str().unwrap();
    assert!(!text.contains('?'), "a statement, not a question: {text}");
    assert!(!text.contains(MARKER), "{text}");
}

async fn pending(c: &mut Client, run_id: &str) -> Option<Value> {
    let page = call(c, "brain.run.pending", json!({"run_id": run_id})).await;
    page["pending"].as_array().unwrap().first().cloned()
}

async fn until_pending(c: &mut Client, workflow_id: &str, run_id: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(wait) = pending(c, run_id).await {
            return wait;
        }
        let run = status(c, workflow_id).await;
        assert!(Instant::now() < deadline, "no question: {run}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn until_bound(c: &mut Client, workflow_id: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let run = status(c, workflow_id).await;
        if let Some(id) = run["outputs"]["cloud_binding"]["run_id"].as_str() {
            return id.to_owned();
        }
        assert!(Instant::now() < deadline, "never bound: {run}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_stopped_at_a_question_asks_it_again_after_a_restart_and_finishes_once() {
    bounded(async {
        let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
        mock.set_start_delivers_changes("await-human.v1", Some(false));
        let home = Home::new();
        let repo = project(&home);
        let rules = json!([
            {"match": "## plan", "reply": {"summary": "planned", "tasks": ["One"]}},
            {"match": "## implement", "reply": {"summary": "implemented"}}
        ]);
        let (d, mut c, id) = first_boot(&home, &mock, &repo, rules).await;
        let workflow = start(&mut c, &id, "await-human.v1").await;
        let run = until_bound(&mut c, &workflow).await;
        let asked = until_pending(&mut c, &workflow, &run).await;

        d.shutdown().await;
        let (d, mut c) = boot(&home, &mock).await;
        // The same question, as it was, with nobody asked anything new.
        let again = until_pending(&mut c, &workflow, &run).await;
        for key in [
            "wait_id",
            "question",
            "options",
            "kind",
            "reason_code",
            "stage_id",
        ] {
            assert_eq!(again[key], asked[key], "{key}: {again} vs {asked}");
        }
        call(
            &mut c,
            "brain.run.respond",
            json!({"run_id": run, "wait_id": again["wait_id"], "choice": "approve",
                   "answered_by": "user"}),
        )
        .await;
        let ended = drive_cards(&mut c, &mock, &workflow, || false).await;
        common::assert_ended(&ended);
        assert_eq!(run_id(&ended), run, "the same run: {ended}");
        let brain = call(&mut c, "brain.run.status", json!({"run_id": run})).await;
        assert_eq!(brain["status"], "completed", "{brain}");
        assert_eq!(mock.count("/v1/workflows/start"), 1, "never started again");
        assert_eq!(
            turns_for(&home, "plan"),
            1,
            "the finished plan never ran again"
        );
        assert_eq!(receipts_for(&mock, "plan"), 1);
        assert_eq!(turns_for(&home, "implement"), 1);
        assert_eq!(receipts_for(&mock, "implement"), 1);
        assert_one_resumed_line(&mut c, &run).await;
        d.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_stopped_in_the_middle_of_a_step_runs_that_step_again_and_finishes_once() {
    bounded(async {
        let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
        mock.set_playbook(
            "resume-mid.v1",
            vec![
                ("plan", Role::Planner, vec![]),
                ("implement", Role::Implementer, vec![]),
            ],
            MARKER,
        );
        mock.set_start_delivers_changes("resume-mid.v1", Some(false));
        let home = Home::new();
        let repo = project(&home);
        let plan = json!({"match": "## plan", "reply": {"summary": "planned", "tasks": ["One"]}});
        // The first `implement` turn never ends: Tamma stops in the middle of it.
        let rules = json!([plan, {"match": "## implement", "approval": "Bash", "command": "cat change.txt", "hang": true}]);
        let (d, mut c, id) = first_boot(&home, &mock, &repo, rules).await;
        let workflow = start(&mut c, &id, "resume-mid.v1").await;
        let run = until_bound(&mut c, &workflow).await;
        drive_cards(&mut c, &mock, &workflow, || turns_for(&home, "implement") == 1).await;

        d.shutdown().await;
        set_rules(
            &home,
            json!([plan, {"match": "## implement", "files": {"change.txt": "after"}}]),
        );
        let (d, mut c) = boot(&home, &mock).await;
        let ended = drive_cards(&mut c, &mock, &workflow, || false).await;
        common::assert_ended(&ended);
        assert_eq!(run_id(&ended), run, "the same run: {ended}");
        let brain = call(&mut c, "brain.run.status", json!({"run_id": run})).await;
        assert_eq!(brain["status"], "completed", "{brain}");
        assert_eq!(mock.count("/v1/workflows/start"), 1, "never started again");
        assert_eq!(mock.resumes(&run), 1, "resumed once");
        assert_eq!(turns_for(&home, "plan"), 1, "the finished plan never ran again");
        assert_eq!(receipts_for(&mock, "plan"), 1);
        assert_eq!(turns_for(&home, "implement"), 2, "the cut-off step ran again");
        assert_eq!(receipts_for(&mock, "implement"), 1);
        // The step ran again in the same worktree, so its work is the run's.
        assert_one_resumed_line(&mut c, &run).await;
        d.shutdown().await;
    })
    .await;
}

fn push_playbook() -> Vec<(&'static str, Role, Vec<ExactCall>)> {
    vec![
        (
            "implement",
            Role::Implementer,
            vec![
                ExactCall::ProviderTurn {
                    role: Role::Implementer,
                    tier: ModelTier::Balanced,
                    allowed_tools: vec!["read_file".into(), "edit_file".into()],
                    max_turns: Some(10),
                    timeout_ms: None,
                    skill: None,
                },
                ExactCall::GitAction {
                    action_key: "commit".into(),
                    base_ref: None,
                    allow_detached: None,
                },
            ],
        ),
        (
            "verify",
            Role::Tester,
            vec![ExactCall::VerifyGate {
                gate_id: "verify".into(),
                required_checks: vec!["tests".into()],
                checks: vec![],
            }],
        ),
        (
            "review",
            Role::Reviewer,
            vec![ExactCall::ProviderTurn {
                role: Role::Reviewer,
                tier: ModelTier::Frontier,
                allowed_tools: vec!["read_file".into()],
                max_turns: Some(10),
                timeout_ms: None,
                skill: None,
            }],
        ),
        (
            "push",
            Role::Implementer,
            vec![ExactCall::GitAction {
                action_key: "push".into(),
                base_ref: None,
                allow_detached: None,
            }],
        ),
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_stopped_right_after_a_push_never_pushes_again_and_finishes_once() {
    bounded(async {
        let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
        mock.set_playbook("resume-push.v1", push_playbook(), MARKER);
        // The push's receipt never reaches the Brain: Tamma stops while sending it.
        mock.hold_next_step("push");
        let home = Home::new();
        let repo = project(&home);
        origin(&home, &repo);
        let rules = json!([
            {"match": "## implement", "files": {"change.txt": "after"}},
            {"match": "## review", "reply": {"verdict": "approve"}}
        ]);
        let (d, mut c, id) = first_boot(&home, &mock, &repo, rules).await;
        let workflow = start(&mut c, &id, "resume-push.v1").await;
        let run = until_bound(&mut c, &workflow).await;
        drive_cards(&mut c, &mock, &workflow, || mock.held_hits() == 1).await;
        assert_eq!(
            push_effects(&mut c, &workflow).await,
            1,
            "pushed before the stop"
        );
        assert_eq!(receipts_for(&mock, "push"), 0, "its receipt never arrived");

        d.shutdown().await;
        let (d, mut c) = boot(&home, &mock).await;
        let ended = drive_cards(&mut c, &mock, &workflow, || false).await;
        common::assert_ended(&ended);
        assert_eq!(run_id(&ended), run, "the same run: {ended}");
        // The cell finished the run; Tamma's own check holds a push that never landed on its
        // base as not done, as it holds any such run.
        let brain = call(&mut c, "brain.run.status", json!({"run_id": run})).await;
        assert_eq!(brain["server_status"], "completed", "{brain}");
        assert_eq!(
            push_effects(&mut c, &workflow).await,
            1,
            "never pushed again"
        );
        assert_eq!(mock.count("/v1/workflows/start"), 1, "never started again");
        assert_eq!(mock.resumes(&run), 1, "resumed once");
        for stage in ["implement", "verify", "review"] {
            assert_eq!(receipts_for(&mock, stage), 1, "{stage} never ran again");
        }
        assert_eq!(turns_for(&home, "implement"), 1);
        assert_eq!(turns_for(&home, "review"), 1);
        assert_eq!(receipts_for(&mock, "push"), 1, "the push reported once");
        let push_receipt = mock
            .requests()
            .into_iter()
            .find(|(p, b)| p == "/v1/workflows/next-step" && b["stage_id"] == "push")
            .unwrap()
            .1;
        assert_eq!(
            push_receipt["receipt"]["status"], "succeeded",
            "{push_receipt}"
        );
        assert_one_resumed_line(&mut c, &run).await;
        d.shutdown().await;
    })
    .await;
}
