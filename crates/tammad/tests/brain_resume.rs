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
            "the run never got there ({})\nBrain calls: {:?}",
            run["status"],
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
        .unwrap_or_else(|| panic!("no Tamma AI run"))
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
        assert!(Instant::now() < deadline, "no question ({})", run["status"]);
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
        assert!(Instant::now() < deadline, "never bound");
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
            assert_eq!(again[key], asked[key], "{key}");
        }
        // The plan it approves cannot be checked again here: it can only be declined.
        assert_eq!(again["approval_unchecked"], true);
        c.call(
            "brain.run.respond",
            json!({"run_id": run, "wait_id": again["wait_id"], "choice": "approve",
                   "answered_by": "user"}),
        )
        .await
        .unwrap_err();
        call(
            &mut c,
            "brain.run.respond",
            json!({"run_id": run, "wait_id": again["wait_id"], "choice": "reject",
                   "answered_by": "user"}),
        )
        .await;
        let ended = drive_cards(&mut c, &mock, &workflow, || false).await;
        common::assert_ended(&ended);
        assert_eq!(run_id(&ended), run, "the same run");
        let brain = call(&mut c, "brain.run.status", json!({"run_id": run})).await;
        assert_eq!(brain["status"], "completed");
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
        assert_eq!(run_id(&ended), run, "the same run");
        let brain = call(&mut c, "brain.run.status", json!({"run_id": run})).await;
        assert_eq!(brain["status"], "completed");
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
        assert_eq!(run_id(&ended), run, "the same run");
        // The cell finished the run; Tamma's own check holds a push that never landed on its
        // base as not done, as it holds any such run.
        let brain = call(&mut c, "brain.run.status", json!({"run_id": run})).await;
        assert_eq!(brain["server_status"], "completed");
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
            "the push receipt says it succeeded: {}",
            push_receipt["receipt"]
        );
        assert_one_resumed_line(&mut c, &run).await;
        d.shutdown().await;
    })
    .await;
}

/// Stops at `await-human.v1`'s question and starts Tamma again (nothing answered yet).
async fn restarted_at_question(
    mock: &MockBrain,
    home: &Home,
) -> (RunningDaemon, Client, String, String) {
    mock.set_start_delivers_changes("await-human.v1", Some(false));
    let repo = project(home);
    let rules = json!([
        {"match": "## plan", "reply": {"summary": "planned", "tasks": ["One"]}},
        {"match": "## implement", "reply": {"summary": "implemented"}}
    ]);
    let (d, mut c, id) = first_boot(home, mock, &repo, rules).await;
    let workflow = start(&mut c, &id, "await-human.v1").await;
    let run = until_bound(&mut c, &workflow).await;
    until_pending(&mut c, &workflow, &run).await;
    d.shutdown().await;
    let (d, c) = boot(home, mock).await;
    (d, c, workflow, run)
}

/// A run that goes on after a restart and is then escalated by the cell escalates the work, as
/// any escalated run does: the stop left no code behind that would fail it instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_the_cell_escalates_after_a_restart_escalates_the_work() {
    bounded(async {
        let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
        let home = Home::new();
        mock.end_on_answer("escalate");
        let (d, mut c, workflow, run) = restarted_at_question(&mock, &home).await;
        let again = until_pending(&mut c, &workflow, &run).await;
        call(
            &mut c,
            "brain.run.respond",
            json!({"run_id": run, "wait_id": again["wait_id"], "choice": "reject",
                   "answered_by": "user"}),
        )
        .await;
        let deadline = Instant::now() + Duration::from_secs(30);
        let ended = loop {
            let wf = status(&mut c, &workflow).await;
            if !matches!(wf["status"].as_str(), Some("running" | "waiting")) {
                break wf;
            }
            assert!(Instant::now() < deadline, "never ended");
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        assert_eq!(ended["status"], "escalated");
        assert_eq!(ended["escalation"]["source"], "tamma_ai");
        assert_eq!(ended["escalation"]["run_id"], run.as_str());
        let brain = call(&mut c, "brain.run.status", json!({"run_id": run})).await;
        assert_eq!(brain["status"], "escalated");
        assert!(brain["last_error_code"].is_null());
        assert_eq!(mock.count("/v1/workflows/start"), 1);
        assert_one_resumed_line(&mut c, &run).await;
        d.shutdown().await;
    })
    .await;
}

/// A run stopped at its question whose history the cell lost while Tamma was stopped: nothing
/// tells where it stopped, so it is neither done again by a fresh run nor ended. The work is
/// escalated, saying why, and the person is asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_whose_history_the_cell_lost_while_tamma_was_stopped_asks_the_person() {
    bounded(async {
        let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
        let home = Home::new();
        mock.set_start_delivers_changes("await-human.v1", Some(false));
        let repo = project(&home);
        let rules =
            json!([{"match": "## plan", "reply": {"summary": "planned", "tasks": ["One"]}}]);
        let (d, mut c, id) = first_boot(&home, &mock, &repo, rules).await;
        let workflow = start(&mut c, &id, "await-human.v1").await;
        let run = until_bound(&mut c, &workflow).await;
        until_pending(&mut c, &workflow, &run).await;
        d.shutdown().await;
        mock.expire_run_losing_history(&run);
        let (d, mut c) = boot(&home, &mock).await;
        let deadline = Instant::now() + Duration::from_secs(30);
        let ended = loop {
            let wf = status(&mut c, &workflow).await;
            if !matches!(wf["status"].as_str(), Some("running" | "waiting")) {
                break wf;
            }
            assert!(Instant::now() < deadline, "never ended");
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        assert_eq!(ended["status"], "escalated");
        assert_eq!(ended["escalation"]["source"], "tamma_ai");
        assert_eq!(ended["escalation"]["run_id"], run.as_str());
        assert_eq!(ended["escalation"]["reason_code"], "history_incomplete",);
        let brain = call(&mut c, "brain.run.status", json!({"run_id": run})).await;
        assert_eq!(brain["status"], "escalated");
        assert_eq!(brain["escalation_code"], "history_incomplete");
        assert!(brain["last_error_code"].is_null());
        assert_eq!(mock.count("/v1/workflows/start"), 1, "no fresh run");
        assert_eq!(turns_for(&home, "plan"), 1, "nothing done again");
        assert!(chat_lines(&mut c, RESUMED, &run).await.is_empty());
        d.shutdown().await;
    })
    .await;
}

/// A question that expired while Tamma was stopped ends the run as the cell ended it, and the
/// chat says that, not that the work went on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_question_that_expired_while_tamma_was_stopped_says_so_in_the_chat() {
    bounded(async {
        let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
        let home = Home::new();
        mock.set_start_delivers_changes("await-human.v1", Some(false));
        let repo = project(&home);
        let rules =
            json!([{"match": "## plan", "reply": {"summary": "planned", "tasks": ["One"]}}]);
        let (d, mut c, id) = first_boot(&home, &mock, &repo, rules).await;
        let workflow = start(&mut c, &id, "await-human.v1").await;
        let run = until_bound(&mut c, &workflow).await;
        until_pending(&mut c, &workflow, &run).await;
        d.shutdown().await;
        mock.expire_waits();
        let (d, mut c) = boot(&home, &mock).await;
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let brain = call(&mut c, "brain.run.status", json!({"run_id": run})).await;
            if brain["status"] == "halted" {
                assert_eq!(brain["escalation_code"], "wait_expired");
                assert!(brain["last_error_code"].is_null());
                break;
            }
            assert!(Instant::now() < deadline, "never ended");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let deadline = Instant::now() + Duration::from_secs(30);
        let lines = loop {
            let lines = chat_lines(&mut c, RESUMED, &run).await;
            if !lines.is_empty() {
                break lines;
            }
            assert!(Instant::now() < deadline, "no chat line");
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        assert_eq!(lines.len(), 1, "{lines:?}");
        let text = lines[0]["payload"]["text"].as_str().unwrap();
        assert!(text.contains("expired"), "{text}");
        assert!(!text.contains("went on"), "{text}");
        assert!(!text.contains('?'), "{text}");
        d.shutdown().await;
    })
    .await;
}

/// A cell that cannot be asked at the restart is asked again a little later: the same run goes
/// on, never a fresh one that repeats its finished steps.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cell_that_cannot_be_asked_at_the_restart_is_asked_again_and_the_same_run_goes_on() {
    bounded(async {
        let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
        let home = Home::new();
        mock.set_start_delivers_changes("await-human.v1", Some(false));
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
        mock.inject(
            "/v1/workflows/active",
            503,
            tamma_brain_client::protocol::ErrorCode::Unavailable,
        );
        let (d, mut c) = boot(&home, &mock).await;
        let again = until_pending(&mut c, &workflow, &run).await;
        assert_eq!(again["wait_id"], asked["wait_id"]);
        assert!(mock.count("/v1/workflows/active") >= 2, "asked again");
        assert_eq!(mock.count("/v1/workflows/start"), 1, "never started afresh");
        assert_eq!(turns_for(&home, "plan"), 1);
        d.shutdown().await;
    })
    .await;
}

/// The run stops while its review runs (`during`) or after the review but before its receipt
/// reached the cell (`after`). The review runs again on the same change, and the push goes
/// once, with the change, checks and approval it had: nothing asks for them again.
async fn stopped_around_review(during: bool) {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    mock.set_playbook("resume-review.v1", push_playbook(), MARKER);
    if !during {
        mock.hold_next_step("review");
    }
    let home = Home::new();
    let repo = project(&home);
    origin(&home, &repo);
    let implement = json!({"match": "## implement", "files": {"change.txt": "after"}});
    let approve = json!({"match": "## review", "reply": {"verdict": "approve"}});
    let first = if during {
        json!({"match": "## review", "approval": "Bash", "command": "cat change.txt", "hang": true})
    } else {
        approve.clone()
    };
    let (d, mut c, id) = first_boot(&home, &mock, &repo, json!([implement, first])).await;
    let workflow = start(&mut c, &id, "resume-review.v1").await;
    let run = until_bound(&mut c, &workflow).await;
    if during {
        drive_cards(&mut c, &mock, &workflow, || turns_for(&home, "review") == 1).await;
    } else {
        drive_cards(&mut c, &mock, &workflow, || mock.held_hits() == 1).await;
    }
    assert_eq!(receipts_for(&mock, "verify"), 1, "verified before the stop");
    assert_eq!(push_effects(&mut c, &workflow).await, 0);

    d.shutdown().await;
    set_rules(&home, json!([implement, approve]));
    let (d, mut c) = boot(&home, &mock).await;
    let ended = drive_cards(&mut c, &mock, &workflow, || false).await;
    common::assert_ended(&ended);
    assert_eq!(run_id(&ended), run, "the same run");
    assert_eq!(mock.count("/v1/workflows/start"), 1);
    assert_eq!(mock.resumes(&run), 1);
    assert_eq!(push_effects(&mut c, &workflow).await, 1, "pushed once");
    assert_eq!(
        mock.count("/v1/workflows/respond") - mock.resumes(&run),
        0,
        "nothing asked for an approval again: {:?}",
        brain_trail(&mock)
    );
    for stage in ["implement", "verify", "review", "push"] {
        assert_eq!(
            receipts_for(&mock, stage),
            1,
            "{stage}: {:?}",
            brain_trail(&mock)
        );
    }
    assert_eq!(turns_for(&home, "implement"), 1);
    assert_eq!(turns_for(&home, "review"), 2, "the review ran again");
    // The review that ran again had the change to review.
    let review = fake_provider::calls(home.dir.path())
        .into_iter()
        .rfind(|c| {
            c["prompt"]
                .as_str()
                .is_some_and(|p| p.contains("## review"))
        })
        .unwrap();
    assert!(
        review["prompt"].as_str().unwrap().contains("change.txt"),
        "the review saw the change"
    );
    assert!(ended["notice"].is_null(), "nothing was dropped");
    assert_one_resumed_line(&mut c, &run).await;
    d.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_stopped_during_its_review_reviews_the_same_change_and_pushes_once() {
    bounded(stopped_around_review(true)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_stopped_between_its_checks_and_its_push_pushes_once_without_asking_again() {
    bounded(stopped_around_review(false)).await;
}

/// The run's worktrees, as git lists them for the project.
fn worktrees(repo: &Path) -> Vec<PathBuf> {
    git(repo, &["worktree", "list", "--porcelain"])
        .lines()
        .filter_map(|l| l.strip_prefix("worktree "))
        .map(|p| PathBuf::from(p.trim()))
        .filter(|p| p != repo)
        .collect()
}

/// What became of the checkout the change was kept for while Tamma was stopped.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Lost {
    /// Another commit was made in it.
    Changed,
    /// It was removed; the run's branch is still there.
    Removed,
    /// It was removed, and every commit of its change with it; the run's branch (at the
    /// base) is kept.
    Gone,
}

/// Each step the Brain heard after request `since`: its stage, receipt status and note.
fn steps_since(mock: &MockBrain, since: usize) -> Vec<(String, String, String)> {
    mock.requests()
        .into_iter()
        .skip(since)
        .filter(|(p, _)| p == "/v1/workflows/next-step")
        .map(|(_, b)| {
            let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
            (
                text(&b["stage_id"]),
                text(&b["receipt"]["status"]),
                text(&b["receipt"]["notes"]),
            )
        })
        .collect()
}

/// Polls the run's status until it shows a notice.
async fn notice_of(c: &mut Client, workflow_id: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let shown = status(c, workflow_id).await;
        if let Some(n) = shown["notice"].as_str() {
            return n.to_owned();
        }
        assert!(Instant::now() < deadline, "no notice: {}", shown["status"]);
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// The checkout the change was kept for changed or is gone when Tamma starts again. Nothing
/// of the kept delivery is taken on trust: the person is told what happened, the delivery
/// reports `git_action.unverified_change` (never an approval ask that cannot help), and
/// nothing is pushed until the change is checked and reviewed again. A removed checkout is
/// made again from the run's branch without asking; with nothing left to make it from, the
/// checks send the work back to be done again. `again`: Tamma stops once more after the
/// checkout was made again, before the change is checked.
async fn stopped_before_push_and_checkout_lost(lost: Lost, again: bool) {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    mock.set_playbook("resume-review.v1", push_playbook(), MARKER);
    mock.hold_next_step("review");
    let home = Home::new();
    let repo = project(&home);
    origin(&home, &repo);
    let implement = json!({"match": "## implement", "files": {"change.txt": "after"}});
    let repair = json!({"match": "## repair", "files": {"change.txt": "after"}});
    let approve = json!({"match": "## review", "reply": {"verdict": "approve"}});
    let (d, mut c, id) = first_boot(
        &home,
        &mock,
        &repo,
        json!([implement.clone(), repair.clone(), approve.clone()]),
    )
    .await;
    let workflow = start(&mut c, &id, "resume-review.v1").await;
    let run = until_bound(&mut c, &workflow).await;
    drive_cards(&mut c, &mock, &workflow, || mock.held_hits() == 1).await;
    assert_eq!(receipts_for(&mock, "verify"), 1, "verified before the stop");
    // The change is its own commit, off the run branch (which stays at the base): the
    // checkout's HEAD is the base, so the change is named by what the run recorded. The
    // delivery keeps its own commit of the change (the same tree, made again after the checks),
    // so both are named.
    let outputs = status(&mut c, &workflow).await["outputs"].clone();
    let mut changes: Vec<String> = [
        &outputs["implement"]["head"],
        &outputs["cloud_delivery"]["change"]["head"],
    ]
    .into_iter()
    .filter_map(|v| v.as_str().map(str::to_owned))
    .collect();
    changes.dedup();
    assert!(!changes.is_empty(), "the recorded change");
    d.shutdown().await;

    let before = worktrees(&repo);
    assert_eq!(before.len(), 1, "{before:?}");
    let checkout = before[0].clone();
    let base = git(&repo, &["rev-parse", "main"]).trim().to_owned();
    for change in &changes {
        assert_ne!(change, &base, "the change is not the base");
    }
    match lost {
        Lost::Changed => {
            std::fs::write(checkout.join("other.txt"), "another change").unwrap();
            git(&checkout, &["add", "other.txt"]);
            git(&checkout, &["commit", "-m", "another change"]);
        }
        Lost::Removed | Lost::Gone => {
            // As a person loses it: the folder deleted, Git's locked entry for it left.
            std::fs::remove_dir_all(&checkout).unwrap();
        }
    }
    if lost == Lost::Gone {
        // Every ref that still reaches the change and not only the base, then the objects
        // themselves. The base's own refs are never touched.
        let main_reaches = |change: &str| {
            Command::new("git")
                .current_dir(&repo)
                .args(["merge-base", "--is-ancestor", change, "refs/heads/main"])
                .status()
                .unwrap()
                .success()
        };
        for change in &changes {
            assert!(!main_reaches(change), "main does not reach the change");
        }
        for change in &changes {
            let refs = git(
                &repo,
                &["for-each-ref", "--contains", change, "--format=%(refname)"],
            );
            for r in refs.lines().map(str::trim).filter(|r| !r.is_empty()) {
                assert_ne!(r, "refs/heads/main", "main never holds the change");
                git(&repo, &["update-ref", "-d", r]);
            }
        }
        git(&repo, &["reflog", "expire", "--expire=now", "--all"]);
        git(&repo, &["gc", "--prune=now", "--quiet"]);
        let has = |object: &str| {
            Command::new("git")
                .current_dir(&repo)
                .args(["cat-file", "-e", object])
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap()
                .success()
        };
        for change in &changes {
            assert!(
                !has(&format!("{change}^{{commit}}")),
                "the change's commit is gone"
            );
        }
        assert!(has(&format!("{base}^{{commit}}")), "the base is kept");
        let main = Command::new("git")
            .current_dir(&repo)
            .args(["rev-parse", "--verify", "--quiet", "refs/heads/main"])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&main.stdout).trim(),
            base,
            "and only the change: main is kept at the base"
        );
    }

    let run_branches = || {
        git(
            &repo,
            &["for-each-ref", "refs/heads/tamma/", "--format=%(refname)"],
        )
    };
    let branches_before = run_branches();
    set_rules(&home, json!([implement, repair, approve]));
    let since = mock.requests().len();
    // The cell cannot be asked at the first two tries. A try that does not go on finds
    // nothing of the run's work: only the try that drives the run restores it, once.
    for _ in 0..2 {
        mock.inject(
            "/v1/workflows/active",
            503,
            tamma_brain_client::protocol::ErrorCode::Unavailable,
        );
    }
    let asked_before = mock.count("/v1/workflows/active");
    if again {
        // The review after the restart is where Tamma stops again.
        mock.hold_next_step("review");
    }
    let held_before = mock.held_hits();
    let (d, mut c) = boot(&home, &mock).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    while mock.count("/v1/workflows/active") == asked_before {
        assert!(Instant::now() < deadline, "the cell was never asked");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // The next try is a second away.
    let tried = status(&mut c, &workflow).await;
    assert!(tried["notice"].is_null());
    if lost != Lost::Changed {
        assert!(!checkout.exists(), "nothing was made again");
    }
    // The person is told what happened, before anything runs again.
    let notice = notice_of(&mut c, &workflow).await;
    let (said, not_said) = match lost {
        Lost::Changed => ("was changed", "removed"),
        Lost::Removed => ("made it again from the run's branch", "could not be made"),
        Lost::Gone => ("its change could not be made again", "made it again"),
    };
    assert!(
        notice.contains("nothing was delivered") && notice.contains(said),
        "{notice}"
    );
    assert!(!notice.contains(not_said), "{notice}");
    let code = match lost {
        Lost::Changed => "checkout_changed",
        Lost::Removed => "checkout_made_again",
        Lost::Gone => "change_lost",
    };
    assert_eq!(status(&mut c, &workflow).await["notice_code"], code);
    if lost == Lost::Removed {
        // Made again at the same path, without a card asking to create a worktree.
        assert_eq!(worktrees(&repo), before, "the checkout is back");
        assert!(checkout.join("change.txt").exists(), "with the change");
    }
    let (d, mut c) = if again {
        let deadline = Instant::now() + Duration::from_secs(60);
        while mock.held_hits() == held_before {
            assert!(Instant::now() < deadline, "never reached the review");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        d.shutdown().await;
        // The restore after this restart starts from what the last one found: the checkout
        // it made again is no person's change, and is said no differently.
        let (d, mut c) = boot(&home, &mock).await;
        let shown = status(&mut c, &workflow).await;
        assert_eq!(shown["notice_code"], code);
        assert_eq!(worktrees(&repo), before, "the same checkout");
        assert!(checkout.join("change.txt").exists(), "with the change");
        (d, c)
    } else {
        (d, c)
    };
    if lost == Lost::Gone {
        // Made again from the run's branch, which is kept, at the same path.
        assert!(
            !branches_before.trim().is_empty(),
            "the run's branch is kept"
        );
        assert_eq!(run_branches(), branches_before, "and still there");
        assert_eq!(worktrees(&repo), before, "the checkout is back at its path");
    }

    let ended = drive_cards(&mut c, &mock, &workflow, || false).await;
    common::assert_ended(&ended);
    assert_eq!(run_id(&ended), run, "the same run");
    assert_eq!(push_effects(&mut c, &workflow).await, 1, "pushed once");
    assert!(ended["notice"].is_null(), "cleared by the new checks");

    let steps = steps_since(&mock, since);
    let trail = || format!("{steps:?}");
    // The first delivery after the restart goes back to the checks; it never asks for an
    // approval no answer could make good.
    let first_push = steps
        .iter()
        .position(|(s, _, _)| s == "push")
        .expect("a push");
    assert_eq!(
        (steps[first_push].1.as_str(), steps[first_push].2.as_str()),
        ("needs_revision", "git_action.unverified_change"),
        "{}",
        trail()
    );
    assert!(
        !steps
            .iter()
            .any(|(_, _, n)| n == "git_action.requires_approval"),
        "{}",
        trail()
    );
    // Nothing is pushed until checks and a review pass after it.
    let pushed = steps
        .iter()
        .rposition(|(s, st, _)| s == "push" && st == "succeeded")
        .expect("pushed");
    let passed = |stage: &str| {
        steps[first_push..pushed]
            .iter()
            .any(|(s, st, _)| s == stage && st == "succeeded")
    };
    assert!(passed("verify") && passed("review"), "{}", trail());
    if lost == Lost::Gone {
        // No other tree passes as the change: the checks send the work back to be done again.
        assert!(
            steps[first_push..].iter().any(|(s, st, n)| s == "verify"
                && st == "needs_revision"
                && n == "verify_gate.changed_checkout"),
            "{}",
            trail()
        );
        assert!(turns_for(&home, "repair") >= 1, "the work was done again");
    }
    if lost == Lost::Changed {
        // What was checked and reviewed again, and pushed, is the checkout as it is now. No
        // change is recorded for it (the old one went), so, as on a run whose implement step
        // never commits, the review reads the checkout itself and the delivery commits only
        // the tree the new checks ran on. A remote that is no GitHub repository is pushed to
        // here: the push moves the run's branch in the project (`mode: local`).
        let branches: Vec<String> = git(
            &repo,
            &["for-each-ref", "refs/heads/tamma/", "--format=%(refname)"],
        )
        .lines()
        .map(str::to_owned)
        .collect();
        assert_eq!(branches.len(), 1, "{branches:?}");
        let files = git(&repo, &["ls-tree", "-r", "--name-only", &branches[0]]);
        assert!(
            files.lines().any(|f| f == "other.txt") && files.lines().any(|f| f == "change.txt"),
            "the checkout as it is now was pushed: {files}"
        );
    }
    d.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_after_the_checkout_changed_checks_and_reviews_it_again_before_pushing() {
    bounded(stopped_before_push_and_checkout_lost(Lost::Changed, false)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_after_the_checkout_was_removed_makes_it_again_and_checks_it_before_pushing() {
    bounded(stopped_before_push_and_checkout_lost(Lost::Removed, false)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_restart_after_the_checkout_was_made_again_keeps_it_as_made_again() {
    bounded(stopped_before_push_and_checkout_lost(Lost::Removed, true)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_after_the_change_is_gone_does_the_work_again_before_pushing() {
    bounded(stopped_before_push_and_checkout_lost(Lost::Gone, false)).await;
}

/// A run's kept delivery that no longer parses when it is read back after a restart: reading
/// it again gives the same, and the run never goes on without it (its checks and approvals
/// would be gone). The work is escalated, saying why; nothing runs again and nothing is pushed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kept_delivery_that_no_longer_parses_asks_the_person() {
    bounded(async {
        let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
        mock.set_playbook("resume-review.v1", push_playbook(), MARKER);
        mock.hold_next_step("review");
        let home = Home::new();
        let repo = project(&home);
        origin(&home, &repo);
        let implement = json!({"match": "## implement", "files": {"change.txt": "after"}});
        let approve = json!({"match": "## review", "reply": {"verdict": "approve"}});
        let (d, mut c, id) = first_boot(&home, &mock, &repo, json!([implement, approve])).await;
        let workflow = start(&mut c, &id, "resume-review.v1").await;
        let run = until_bound(&mut c, &workflow).await;
        drive_cards(&mut c, &mock, &workflow, || mock.held_hits() == 1).await;
        let kept = status(&mut c, &workflow).await["outputs"]["cloud_delivery"].clone();
        assert!(kept.is_object(), "a delivery is kept before the stop");
        // The review ran once before the stop: what the delivery was kept from.
        assert_eq!(turns_for(&home, "review"), 1);
        d.shutdown().await;

        let db = rusqlite::Connection::open(home.root.path().join("workflows/workflows.sqlite"))
            .unwrap();
        let changed = db
            .execute(
                "UPDATE workflows SET outputs = json_set(outputs, '$.cloud_delivery', \
                 json('{\"run_id\": 5}')) WHERE workflow_id = ?1",
                rusqlite::params![workflow],
            )
            .unwrap();
        assert_eq!(changed, 1);
        drop(db);

        let (d, mut c) = boot(&home, &mock).await;
        let deadline = Instant::now() + Duration::from_secs(30);
        let ended = loop {
            let wf = status(&mut c, &workflow).await;
            if !matches!(wf["status"].as_str(), Some("running" | "waiting")) {
                break wf;
            }
            assert!(Instant::now() < deadline, "never ended ({})", wf["status"]);
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        assert_eq!(ended["status"], "escalated");
        assert_eq!(ended["escalation"]["run_id"], run.as_str());
        assert_eq!(ended["escalation"]["reason_code"], "kept_delivery_unusable");
        let brain = call(&mut c, "brain.run.status", json!({"run_id": run})).await;
        assert_eq!(brain["status"], "escalated");
        assert_eq!(brain["escalation_code"], "kept_delivery_unusable");
        assert!(brain["last_error_code"].is_null());
        assert_eq!(mock.count("/v1/workflows/start"), 1, "no fresh run");
        assert_eq!(turns_for(&home, "review"), 1, "nothing ran again");
        assert_eq!(
            push_effects(&mut c, &workflow).await,
            0,
            "nothing was pushed"
        );
        assert!(chat_lines(&mut c, RESUMED, &run).await.is_empty());
        d.shutdown().await;
    })
    .await;
}
