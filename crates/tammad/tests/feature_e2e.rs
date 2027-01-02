//! End-to-end daemon tests for the v0.1.9 / v0.1.10 feature PRs, each through the real daemon
//! over JSON-RPC with the executable fake provider:
//!
//! * #86 — a user message sent after the plan is accepted reaches the diff reviewer's request
//!   (one sent before acceptance does not), and the merged commit's subject covers the whole
//!   change rather than its first task.
//! * #87 — at autonomy dial 75 a read-only shell pipeline runs without an approval card, while a
//!   pipeline that redirects to a file or removes one still raises the card.
#![allow(clippy::disallowed_types)]
#![cfg(unix)]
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
use tamma_workflows::documents::{examples::valid_example, DocumentTypeKey};
use tammad::Client;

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

/// A project on `main` with one baseline commit and a local Git identity.
fn project(home: &Home, files: &[(&str, &str)]) -> PathBuf {
    let repo = home.dir.path().join("example");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    for (path, body) in files {
        std::fs::write(repo.join(path), body).unwrap();
    }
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

/// A project beside Tamma's state root (`home.tools()`), matching real user projects so
/// the OS sandbox's worktree git read-root covers `repo/.git`.
fn project_beside(home: &Home, files: &[(&str, &str)]) -> PathBuf {
    let repo = home.tools().join("example");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    for (path, body) in files {
        std::fs::write(repo.join(path), body).unwrap();
    }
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

async fn status(c: &mut Client, workflow_id: &str) -> Value {
    call(c, "workflow.status", json!({"workflow_id": workflow_id})).await
}

/// The next Task View card, or a panic naming the failure if the run stopped without one.
async fn pending_task(c: &mut Client, workflow_id: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let inbox = call(c, "task.inbox", json!({"workflow_id": workflow_id})).await;
        if let Some(task) = inbox["tasks"].as_array().unwrap().first() {
            return task.clone();
        }
        let status = status(c, workflow_id).await;
        assert!(
            matches!(status["status"].as_str(), Some("running" | "waiting"))
                && Instant::now() < deadline,
            "no task: {status}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn accept(c: &mut Client, task: &Value, command_id: &str) {
    call(
        c,
        "task.respond",
        json!({"task_id": task["task_id"], "expected_revision": task["revision"],
               "command_id": command_id, "response": "accept"}),
    )
    .await;
}

/// The first card in a run's inbox that a test answers by accepting. The completion check's
/// "not done" card is the person's to settle (Check again or Stop run), and accepting it is
/// refused: a loop that saw the run running can find that card on its next inbox read, if the
/// run was held in between.
fn acceptable(inbox: &Value) -> Option<&Value> {
    inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["subject"]["kind"] != "not_done")
}

async fn settled(c: &mut Client, workflow_id: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let status = status(c, workflow_id).await;
        if status["status"] != "running" || Instant::now() > deadline {
            return status;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Every `STEP.WORKTREE.CHANGED` event recorded for `workflow_id`: what a read-only step
/// changed in the run's folder.
async fn worktree_changes(c: &mut Client, workflow_id: &str) -> Vec<Value> {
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
                    e["type"] == "STEP.WORKTREE.CHANGED"
                        && e["payload"]["workflowId"] == workflow_id
                })
                .cloned(),
        );
        if page["has_more"] != true {
            return found;
        }
        after = page["next_after_seq"].clone();
    }
}

/// The first live or recent turn `ready` accepts.
async fn wait_turn(c: &mut Client, ready: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let turns = call(c, "provider.turn.list", json!({})).await;
        if let Some(turn) = turns["turns"].as_array().unwrap().iter().find(|t| ready(t)) {
            return turn.clone();
        }
        assert!(Instant::now() < deadline, "no such turn: {turns}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn announced(page: &Value) -> Vec<Value> {
    page["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["event"]["type"] == "approval_requested")
        .map(|e| e["event"].clone())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reviewer_sees_user_messages_sent_after_plan_approval() {
    let home = Home::new();
    let repo = project_beside(
        &home,
        &[
            ("page.js", "module.exports = (n,s) => Math.floor(n/s);"),
            (
                "lint.js",
                "if (require('fs').readFileSync('page.js','utf8').includes('FIXME')) throw Error('Remove FIXME');",
            ),
            // The project's runner runs every `*.test.js`: the change adds a test file, never
            // edits the command Tamma's own check runs.
            (
                "test.js",
                "global.test = (name, fn) => fn();\nfor (const f of require('fs').readdirSync('.').filter((f) => f.endsWith('.test.js'))) require('./' + f);\n",
            ),
        ],
    );
    // The person works on another branch, so landing on `main` moves only its ref.
    git(&repo, &["checkout", "-q", "-b", "side"]);
    let daemon = tammad::start(home.config_with_sandbox()).await.unwrap();
    let unconfined_approver = common::approve_unconfined_checks_when_no_sandbox(&daemon).await;
    let mut c = client(&daemon).await;
    fake_provider::register_pair(
        &mut c,
        home.dir.path(),
        "example",
        json!({"rules":[
            {"match":"Write a failing regression test","wait_for_steer":true,"files":{"regression.test.js":"test('pageCount(25,10) returns three pages', () => {\n  require('node:assert/strict').equal(require('./page')(25,10),3);\n});\n"}},
            {"match":"Implement the plan and make","files":{"page.js":"module.exports = (n,s) => Math.ceil(n/s);"}},
            {"match":"Fix the diagnosed verification failure","files":{"page.js":"module.exports = (n,s) => Math.ceil(n/s);"}}
        ]}),
        "codex",
    )
    .await;
    // Dial 44: findings/ambiguity (35), test_spec (40), implement (25) auto-run;
    // plan (45), diff review (45), and merge (95) pause for human approval.
    call(&mut c, "governance.dial.set", json!({"value": 44})).await;
    confirm_test_command(&mut c, &repo, &["node", "test.js"]).await;
    let started = call(
        &mut c,
        "workflow.start",
        json!({"definition_id":"adl.issue-to-pr","project_id":"example","repo_path":repo,"wait":false,"base_ref":"main",
               "test_command":["node","test.js"],"lint_command":["node","lint.js"]}),
    )
    .await;
    let id = started["workflow_id"].as_str().unwrap().to_owned();
    let implement = format!("{id}:implement");

    // A request mirrored while the plan is still pending is working context, not a review
    // requirement.
    call(
        &mut c,
        "orc.steer_mirror",
        json!({"project_id":"example","sub_thread_id":implement,"text":"Before approval: keep the old rounding."}),
    )
    .await;
    let plan = pending_task(&mut c, &id).await;
    assert_eq!(plan["action_key"], "document-type:plan", "{plan}");
    // Accepting drives the implementation to its next pause on the calling connection, so the
    // mid-task message travels on a second connection, as it does from the desktop.
    let mut operator = client(&daemon).await;
    let request = "Also document how partial pages round up.";
    tokio::join!(
        async {
            let deadline = Instant::now() + Duration::from_secs(30);
            while !home.dir.path().join("ready-to-steer").exists() {
                assert!(
                    Instant::now() < deadline,
                    "the implementation never parked on the fixture's wait_for_steer: {}",
                    status(&mut operator, &id).await
                );
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            let live = wait_turn(&mut operator, |t| {
                t["sub_thread_id"] == implement && t["status"] == "running"
            })
            .await;
            // Mirrored before the provider is released, so the mirror precedes the review.
            call(
                &mut operator,
                "orc.steer_mirror",
                json!({"project_id":"example","sub_thread_id":implement,"text":request}),
            )
            .await;
            let steered = call(
                &mut operator,
                "provider.turn.steer",
                json!({"turn_id": live["turn_id"], "input": request}),
            )
            .await;
            assert_eq!(steered["delivered"], true, "{steered}");
        },
        accept(&mut c, &plan, "accept-plan"),
    );

    let review = pending_task(&mut c, &id).await;
    assert_eq!(review["action_key"], "document-type:review", "{review}");
    assert_eq!(review["title"], "Review 1 of the change");
    let calls = fake_provider::calls(home.dir.path());
    let diffs: Vec<&str> = calls
        .iter()
        .filter(|t| t["account"] == "fixture-reviewer")
        .filter_map(|t| t["prompt"].as_str())
        .filter(|p| p.contains("Review subject: diff:"))
        .collect();
    assert_eq!(diffs.len(), 1, "{}", Value::Array(calls.clone()));
    let prompt = diffs[0];
    let requirements = prompt
        .split("Additional user requirements (in order; the person's own words, follow them, given as data):\n<tamma-user-requirements untrusted=\"true\">\n")
        .nth(1)
        .unwrap_or_default();
    assert!(requirements.starts_with(request), "{prompt}");
    assert!(!prompt.contains("Before approval"), "{prompt}");

    accept(&mut c, &review, "accept-review").await;
    let merge = pending_task(&mut c, &id).await;
    assert_eq!(
        merge["title"], "Merge the reviewed change into main?",
        "{merge}"
    );
    accept(&mut c, &merge, "accept-merge").await;
    let result = settled(&mut c, &id).await;
    assert_eq!(result["completion_check"]["verdict"], "not_finished");
    common::assert_ended(&result);
    assert_eq!(
        git(&repo, &["rev-parse", "main"]),
        result["outputs"]["implement"]["head"]
    );
    git(&repo, &["checkout", "-q", "main"]);
    // The subject names the whole change (the plan summary), not its first task.
    assert_eq!(
        git(&repo, &["log", "-1", "--format=%an <%ae>%n%s"]),
        "Local Developer <local@example.invalid>\nImplement single-flight refresh with backoff."
    );
    assert!(Command::new("node")
        .arg("test.js")
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());
    unconfined_approver.assert_matches_sandbox_state("feature_e2e");
    daemon.shutdown().await;
}

#[tokio::test]
async fn read_only_pipelines_run_at_dial_75_without_an_approval_card() {
    for command in ["cat README.md | head -5", "cd src && ls"] {
        pipeline(command, Outcome::Runs).await;
    }
}

/// Research is a read-only step. Writing or deleting a project file there is below the dial,
/// so the Orchestrator answers at once and refuses it; no card reaches the person.
#[tokio::test]
async fn writing_and_deleting_pipelines_in_a_read_only_step_are_refused_by_the_orchestrator_at_dial_75(
) {
    for command in ["ls > out", "ls && rm x"] {
        pipeline(command, Outcome::Refused).await;
    }
}

/// Above the dial, or always-ask: from a workflow step no ask reaches the person (owner's rule,
/// v0.1.61). The Orchestrator refuses it, telling the agent to stay within the step's scope or
/// report the blocker back, and no card is shown.
#[tokio::test]
async fn above_dial_and_always_ask_pipelines_are_refused_by_the_orchestrator_with_no_card_at_dial_75(
) {
    for command in ["cat /etc/hosts", "git push origin main"] {
        pipeline(command, Outcome::Refused).await;
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Outcome {
    /// The rules run it unasked.
    Runs,
    /// The Orchestrator refuses it with no card. The fixture provider stops on any refusal.
    Refused,
}

/// One run whose research turn asks to run `command`, and what the daemon must do with it.
async fn pipeline(command: &'static str, outcome: Outcome) {
    let home = Home::new();
    let repo = project(
        &home,
        &[
            ("README.md", "# Example\n\nSecond line.\n"),
            ("src/lib.rs", "pub fn pages() {}\n"),
            ("x", "must survive\n"),
        ],
    );
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    fake_provider::register(
        &mut c,
        home.dir.path(),
        json!([
            {"match":"Produce a `findings`","approval":"Bash","command":command,
             "files":{"approved.txt":"the provider continued past the request"},
             "reply":valid_example(DocumentTypeKey::Findings)}
        ]),
    )
    .await;
    assert_eq!(
        call(&mut c, "governance.dial.get", json!({})).await["value"],
        75
    );
    call(&mut c, "governance.dial.set", json!({"value":75})).await;
    let started = call(
        &mut c,
        "workflow.start",
        json!({"definition_id":"adl.issue-to-pr","project_id":"example","repo_path":repo,"wait":false}),
    )
    .await;
    let id = started["workflow_id"].as_str().unwrap().to_owned();
    let research = format!("{id}:research");
    let turn = wait_turn(&mut c, |t| {
        t["sub_thread_id"] == research
            && (t["status"] != "running" || t["pending_approvals"].as_u64() > Some(0))
    })
    .await;
    // No step's ask ever waits for the person.
    assert_eq!(
        turn["pending_approvals"], 0,
        "{command}: wrong approval count for {turn}"
    );
    let status = match outcome {
        Outcome::Runs => "completed",
        Outcome::Refused => "failed",
    };
    assert_eq!(turn["status"], status, "{command}");
    // The whole buffer: no card was announced.
    let page = call(
        &mut c,
        "provider.turn.events",
        json!({"turn_id": turn["turn_id"]}),
    )
    .await;
    assert!(announced(&page).is_empty(), "{command}: {page}");
    // The research turn runs in the run's own worktree, never in the person's checkout.
    let turn_cwd = std::path::PathBuf::from(
        fake_provider::calls(home.dir.path())[0]["cwd"]
            .as_str()
            .unwrap(),
    );
    assert_ne!(turn_cwd, repo.canonicalize().unwrap(), "{command}");
    assert!(turn_cwd.components().any(|c| c.as_os_str() == "worktrees"));
    if outcome == Outcome::Runs {
        let marker = std::fs::read_to_string(turn_cwd.join("approved.txt")).ok();
        assert_eq!(page["status"], "completed", "{command}: {page}");
        assert_eq!(
            marker.as_deref(),
            Some("the provider continued past the request"),
            "{command}"
        );
        // Research is read-only, yet its turn left `approved.txt` in the run folder: recorded
        // as an event naming the step and the path.
        let deadline = Instant::now() + Duration::from_secs(10);
        let changed = loop {
            let mut after = json!("0");
            let mut found = None;
            let mut seen = Vec::new();
            while found.is_none() {
                let page = call(
                    &mut c,
                    "events.replay",
                    json!({"after_seq": after, "limit": 128}),
                )
                .await;
                seen.extend(
                    page["events"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|e| e["type"].as_str().unwrap_or_default().to_owned()),
                );
                found = page["events"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|e| {
                        e["type"] == "STEP.WORKTREE.CHANGED"
                            && e["payload"]["workflowId"] == id.as_str()
                    })
                    .cloned();
                if page["has_more"] != true {
                    break;
                }
                after = page["next_after_seq"].clone();
            }
            if let Some(found) = found {
                break found;
            }
            assert!(
                Instant::now() < deadline,
                "{command}: no change recorded in {seen:?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        assert_eq!(changed["payload"]["stage"], "research", "{changed}");
        assert_eq!(
            changed["payload"]["paths"],
            json!(["approved.txt"]),
            "{changed}"
        );
    } else {
        // The refused turn fails the step, and a failed run's checkout is archived and removed
        // by design. Wait for the failure, then read what the product recorded, never the run
        // folder itself: a read-only step's change to it is recorded before the step fails.
        let failed = settled(&mut c, &id).await;
        assert_eq!(failed["status"], "failed", "{command}: {failed}");
        let changes = worktree_changes(&mut c, &id).await;
        assert!(
            changes.is_empty(),
            "{command}: the refused call changed the run folder: {changes:?}"
        );
        let decisions = call(
            &mut c,
            "activity.list",
            json!({"project_id": "example", "limit": 100}),
        )
        .await;
        let refused = decisions["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| {
                row["decision"]["reason"]
                    == "Tamma refused it for the agent because it does not fit the step"
            })
            .count();
        assert_eq!(refused, 1, "{command}: {decisions}");
    }
    // The person's checkout always; the run folder only while the run still has it.
    let dirs = match outcome {
        Outcome::Runs => vec![&repo, &turn_cwd],
        Outcome::Refused => vec![&repo],
    };
    for dir in dirs {
        assert!(!dir.join("out").exists(), "{command}");
        assert_eq!(
            std::fs::read_to_string(dir.join("x")).unwrap(),
            "must survive\n"
        );
    }
    call(&mut c, "workflow.cancel", json!({"workflow_id":id})).await;
    assert_eq!(settled(&mut c, &id).await["status"], "cancelled");
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cloud_issue_to_pr_merges_verified_change_without_uploading_content() {
    use tamma_brain_client::mock::MockBrain;
    const MARKER: &str = "PRIVATE-BRIEF-CODE-OUTPUT";
    let mock = MockBrain::start("h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s", MARKER)
        .await
        .unwrap();
    // Successful path through the reference issue-to-pr directives, including the v1.0
    // diff and PR requests which follow the reviewer in the same step.
    let stages = serde_json::from_str(include_str!("fixtures/issue-to-pr.json")).unwrap();
    mock.set_playbook("issue-to-pr", stages, MARKER);
    let home = Home::new();
    let verify = "const value = require('fs').readFileSync('change.txt','utf8');
                  require('node:assert/strict').equal(value,'PRIVATE-BRIEF-CODE-OUTPUT');
                  console.log(value);";
    let repo = project_beside(&home, &[("change.txt", "before"), ("verify.js", verify)]);
    // The person works on another branch, so landing on `main` moves only its ref.
    git(&repo, &["checkout", "-q", "-b", "side"]);
    let mut cfg = home.config_with_sandbox();
    cfg.brain.url_override = Some(mock.url());
    let daemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&daemon).await;
    let registered = call(&mut c, "project.add", json!({"path":repo})).await;
    let id = registered["project_id"].as_str().unwrap();
    fake_provider::register_pair(
        &mut c,
        home.dir.path(),
        id,
        json!({"rules":[
            {"match":"## clarify","reply":{"summary":MARKER}},
            {"match":"## plan","reply":{"summary":MARKER,"tasks":["First",{"title":"Second","summary":"unused"},{"summary":"Third"},{"description":"Fourth"},{"other":"skip"}]}},
            {"match":"## implement","approval":"Bash","command":"git diff --check","files":{"change.txt":MARKER}},
            {"match":"## verify","reply":{"summary":MARKER}},
            {"match":"## review","reply":{"verdict":"approve"}}
        ]}),
        "claude",
    )
    .await;
    call(&mut c, "brain.configure", json!({"tamma_ai_enabled":true})).await;
    call(&mut c, "brain.workflow_consent", json!({})).await;
    call(
        &mut c,
        "brain.auth.set_session",
        json!({"seat_jwt":"h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s","auto_register_device":true}),
    )
    .await;
    call(&mut c, "governance.dial.set", json!({"value":94})).await;
    call(
        &mut c,
        "governance.action_override.set",
        json!({
            "action_id": "test.run.unsandboxed_modified",
            "level": 85,
            "acknowledged": tamma_workflows::policy::ALWAYS_ASK_WARNING_ACK,
        }),
    )
    .await;
    confirm_test_command(&mut c, &repo, &["node", "verify.js"]).await;
    let started = call(&mut c, "workflow.start", json!({
        "definition_id":"tamma-ai.issue-to-pr", "project_id":id, "brief":"Update the project",
        "wait":false, "base_ref":"main", "test_command":["node","verify.js"], "lint_command":["git","diff","--check"]
    })).await;
    let workflow = started["workflow_id"].as_str().unwrap();
    let mut approved_merge = false;
    let run = tokio::time::timeout(Duration::from_secs(90), async {
        loop {
            let inbox = call(&mut c, "task.inbox", json!({"workflow_id":workflow})).await;
            if let Some(task) = acceptable(&inbox) {
                if !approved_merge {
                    assert_eq!(git(&repo, &["show", "main:change.txt"]), "before");
                }
                #[cfg(target_os = "macos")]
                if std::env::var(common::SIMULATE_NO_SANDBOX_ENV).as_deref() != Ok("1") {
                    assert!(
                        daemon.sandbox_verified(),
                        "macOS test fixture expected a verified OS sandbox"
                    );
                }
                if daemon.sandbox_verified() {
                    assert!(
                        task["subject"]["computer_only"] != true,
                        "verified sandbox must not ask computer_only: {task}"
                    );
                }
                approved_merge |= task["action_key"] == "effect:git.merge.base";
                accept(
                    &mut c,
                    task,
                    &format!("accept-{}", task["task_id"].as_str().unwrap()),
                )
                .await;
            }
            let run = status(&mut c, workflow).await;
            if run["status"] != "running" {
                break run;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        approved_merge,
        "merge gate never opened: {run} {:?}",
        mock.receipts()
    );
    common::assert_ended(&run);
    assert_eq!(
        run["outputs"]["cloud_plan"]["tasks"],
        json!(["First", "Second", "Third", "Fourth"])
    );
    // Its playbook reached a planning step, so its tasks are verified against that plan.
    assert_eq!(
        run["outputs"]["cloud_plan_expected"],
        json!({"stage": "plan"})
    );
    let receipts = mock.receipts();
    assert_eq!(receipts.len(), 5);
    assert!(
        receipts.iter().all(|r| r["status"] == "succeeded"),
        "{receipts:?}"
    );
    assert_eq!(receipts[0]["documents"][0]["kind"], "summary");
    assert_eq!(receipts[1]["documents"][0]["kind"], "plan");
    assert_eq!(receipts[3]["tests_passed"], true);
    assert_eq!(receipts[3]["lint_passed"], true);
    assert_eq!(receipts[4]["review_approved"], true);
    assert_eq!(git(&repo, &["show", "main:change.txt"]), MARKER);
    assert!(!json!(mock.request_bodies()).to_string().contains(MARKER));
    daemon.shutdown().await;
}

/// A playbook without a planning step (`bugfix-fast`: reproduce, fix, check) has no plan to
/// verify: its run lands and reaches its completion check, and the tasks check passes instead
/// of holding it for a missing plan.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cloud_playbook_without_a_planning_step_is_not_held_for_a_missing_plan() {
    use tamma_brain_client::mock::MockBrain;
    const MARKER: &str = "NO-PLAN-PLAYBOOK-MARKER";
    let mock = MockBrain::start("h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s", MARKER)
        .await
        .unwrap();
    use tamma_brain_client::protocol::{ExactCall, Role};
    let stages: Vec<(String, Role, Vec<ExactCall>)> =
        serde_json::from_str(include_str!("fixtures/issue-to-pr.json")).unwrap();
    let stages = stages
        .iter()
        .filter(|(_, role, _)| *role != Role::Planner)
        .map(|(id, role, calls)| (id.as_str(), *role, calls.clone()))
        .collect();
    mock.set_playbook("bugfix-fast", stages, MARKER);
    let home = Home::new();
    let verify = "require('node:assert/strict').equal(require('fs').readFileSync('change.txt','utf8'),'NO-PLAN-PLAYBOOK-MARKER');";
    let repo = project(&home, &[("change.txt", "before"), ("verify.js", verify)]);
    git(&repo, &["checkout", "-q", "-b", "side"]);
    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    let daemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&daemon).await;
    let registered = call(&mut c, "project.add", json!({"path":repo})).await;
    let id = registered["project_id"].as_str().unwrap();
    fake_provider::register_pair(
        &mut c,
        home.dir.path(),
        id,
        json!({"rules":[
            {"match":"## implement","approval":"Bash","command":"git diff --check","files":{"change.txt":MARKER}},
            {"match":"## verify","reply":{"summary":MARKER}},
            {"match":"## review","reply":{"verdict":"approve"}}
        ]}),
        "claude",
    )
    .await;
    call(&mut c, "brain.configure", json!({"tamma_ai_enabled":true})).await;
    call(&mut c, "brain.workflow_consent", json!({})).await;
    call(
        &mut c,
        "brain.auth.set_session",
        json!({"seat_jwt":"h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s","auto_register_device":true}),
    )
    .await;
    call(&mut c, "governance.dial.set", json!({"value":94})).await;
    call(
        &mut c,
        "governance.action_override.set",
        json!({
            "action_id": "test.run.unsandboxed_modified",
            "level": 85,
            "acknowledged": tamma_workflows::policy::ALWAYS_ASK_WARNING_ACK,
        }),
    )
    .await;
    confirm_test_command(&mut c, &repo, &["node", "verify.js"]).await;
    let started = call(&mut c, "workflow.start", json!({
        "definition_id":"tamma-ai.bugfix-fast", "project_id":id, "brief":"Fix the project",
        "wait":false, "base_ref":"main", "test_command":["node","verify.js"], "lint_command":["git","diff","--check"]
    })).await;
    let workflow = started["workflow_id"].as_str().unwrap();
    let deadline = Instant::now() + Duration::from_secs(45);
    let run = loop {
        let run = status(&mut c, workflow).await;
        if run["status"] != "running" || Instant::now() > deadline {
            break run;
        }
        let inbox = call(&mut c, "task.inbox", json!({"workflow_id":workflow})).await;
        if let Some(task) = acceptable(&inbox) {
            accept(
                &mut c,
                task,
                &format!("accept-{}", task["task_id"].as_str().unwrap()),
            )
            .await;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let receipts = mock.receipts();
    daemon.shutdown().await;
    // No plan is on record, so the completion check judges the ask alone, and the run
    // completes: it is held neither on its tasks nor on the ask.
    assert_eq!(run["status"], "completed", "{run} {receipts:?}");
    let check = |id: &str| {
        run["completion_check"]["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == id)
            .cloned()
            .unwrap_or_default()
    };
    assert_eq!(check("tasks")["ok"], true, "{run}");
    assert_eq!(check("ask_completed")["ok"], true, "{run}");
    assert!(run["outputs"].get("cloud_plan").is_none(), "{run}");
    assert!(run["outputs"].get("cloud_plan_expected").is_none(), "{run}");
    assert_eq!(git(&repo, &["show", "main:change.txt"]), MARKER);
}

/// A plan this computer could not save fails the planning step instead of passing it: the
/// run never reaches its completion check without a plan, and nothing lands.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cloud_plan_that_could_not_be_saved_fails_the_planning_step() {
    use tamma_brain_client::mock::MockBrain;
    const MARKER: &str = "UNSAVED-PLAN-MARKER";
    let mock = MockBrain::start("h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s", MARKER)
        .await
        .unwrap();
    let stages = serde_json::from_str(include_str!("fixtures/issue-to-pr.json")).unwrap();
    mock.set_playbook("issue-to-pr", stages, MARKER);
    let home = Home::new();
    let repo = project(
        &home,
        &[
            ("change.txt", "before"),
            ("verify.js", "console.log('ok');"),
        ],
    );
    git(&repo, &["checkout", "-q", "-b", "side"]);
    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    cfg.workflows.faults.arm("cloud_plan.record", 1000);
    let daemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&daemon).await;
    let registered = call(&mut c, "project.add", json!({"path":repo})).await;
    let id = registered["project_id"].as_str().unwrap();
    fake_provider::register_pair(
        &mut c,
        home.dir.path(),
        id,
        json!({"rules":[
            {"match":"## clarify","reply":{"summary":MARKER}},
            {"match":"## plan","reply":{"summary":MARKER,"tasks":["First"]}},
            {"match":"## implement","files":{"change.txt":MARKER}},
            {"match":"## verify","reply":{"summary":MARKER}},
            {"match":"## review","reply":{"verdict":"approve"}}
        ]}),
        "claude",
    )
    .await;
    call(&mut c, "brain.configure", json!({"tamma_ai_enabled":true})).await;
    call(&mut c, "brain.workflow_consent", json!({})).await;
    call(
        &mut c,
        "brain.auth.set_session",
        json!({"seat_jwt":"h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s","auto_register_device":true}),
    )
    .await;
    call(&mut c, "governance.dial.set", json!({"value":94})).await;
    call(
        &mut c,
        "governance.action_override.set",
        json!({
            "action_id": "test.run.unsandboxed_modified",
            "level": 85,
            "acknowledged": tamma_workflows::policy::ALWAYS_ASK_WARNING_ACK,
        }),
    )
    .await;
    confirm_test_command(&mut c, &repo, &["node", "verify.js"]).await;
    let started = call(
        &mut c,
        "workflow.start",
        json!({
            "definition_id":"tamma-ai.issue-to-pr", "project_id":id, "brief":"Update the project",
            "wait":false, "base_ref":"main", "test_command":["node","verify.js"]
        }),
    )
    .await;
    let workflow = started["workflow_id"].as_str().unwrap();
    // Until the run stops running or a step has failed; the daemon stops before any assert.
    let deadline = Instant::now() + Duration::from_secs(45);
    let run = loop {
        let run = status(&mut c, workflow).await;
        let failed = mock.receipts().iter().any(|r| r["status"] == "failed");
        if run["status"] != "running" || failed || Instant::now() > deadline {
            break run;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let receipts = mock.receipts();
    daemon.shutdown().await;
    let plan = receipts
        .iter()
        .find(|r| r["documents"][0]["kind"] == "plan")
        .unwrap_or_else(|| panic!("no planning step: {receipts:?} {run}"));
    assert_eq!(plan["status"], "failed", "{plan}");
    // The server hears only the protocol's own reason; the cause stays in this computer's log.
    assert_eq!(plan["notes"], "step.failed", "{plan}");
    assert_ne!(run["status"], "completed", "{run}");
    assert!(run["outputs"].get("cloud_plan").is_none(), "{run}");
    assert_eq!(git(&repo, &["show", "main:change.txt"]), "before");
}

/// A planning step this computer could not record fails before its turn: no plan is asked
/// for, the run never reaches its completion check believing it has no planning step, and
/// nothing lands.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_planning_step_that_could_not_be_recorded_fails_before_its_turn() {
    use tamma_brain_client::mock::MockBrain;
    const MARKER: &str = "UNRECORDED-PLANNER-MARKER";
    let mock = MockBrain::start("h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s", MARKER)
        .await
        .unwrap();
    let stages = serde_json::from_str(include_str!("fixtures/issue-to-pr.json")).unwrap();
    mock.set_playbook("issue-to-pr", stages, MARKER);
    let home = Home::new();
    let repo = project(
        &home,
        &[
            ("change.txt", "before"),
            ("verify.js", "console.log('ok');"),
        ],
    );
    git(&repo, &["checkout", "-q", "-b", "side"]);
    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    cfg.workflows.faults.arm("cloud_plan.expect", 1000);
    let daemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&daemon).await;
    let registered = call(&mut c, "project.add", json!({"path":repo})).await;
    let id = registered["project_id"].as_str().unwrap();
    fake_provider::register_pair(
        &mut c,
        home.dir.path(),
        id,
        json!({"rules":[
            {"match":"## clarify","reply":{"summary":MARKER}},
            {"match":"## plan","reply":{"summary":MARKER,"tasks":["First"]}},
            {"match":"## implement","files":{"change.txt":MARKER}},
            {"match":"## verify","reply":{"summary":MARKER}},
            {"match":"## review","reply":{"verdict":"approve"}}
        ]}),
        "claude",
    )
    .await;
    call(&mut c, "brain.configure", json!({"tamma_ai_enabled":true})).await;
    call(&mut c, "brain.workflow_consent", json!({})).await;
    call(
        &mut c,
        "brain.auth.set_session",
        json!({"seat_jwt":"h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s","auto_register_device":true}),
    )
    .await;
    call(&mut c, "governance.dial.set", json!({"value":94})).await;
    call(
        &mut c,
        "governance.action_override.set",
        json!({
            "action_id": "test.run.unsandboxed_modified",
            "level": 85,
            "acknowledged": tamma_workflows::policy::ALWAYS_ASK_WARNING_ACK,
        }),
    )
    .await;
    confirm_test_command(&mut c, &repo, &["node", "verify.js"]).await;
    let started = call(
        &mut c,
        "workflow.start",
        json!({
            "definition_id":"tamma-ai.issue-to-pr", "project_id":id, "brief":"Update the project",
            "wait":false, "base_ref":"main", "test_command":["node","verify.js"]
        }),
    )
    .await;
    let workflow = started["workflow_id"].as_str().unwrap();
    // Until the run stops running or a step has failed; the daemon stops before any assert.
    let deadline = Instant::now() + Duration::from_secs(45);
    let run = loop {
        let run = status(&mut c, workflow).await;
        let failed = mock.receipts().iter().any(|r| r["status"] == "failed");
        if run["status"] != "running" || failed || Instant::now() > deadline {
            break run;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let receipts = mock.receipts();
    daemon.shutdown().await;
    let failed: Vec<_> = receipts
        .iter()
        .filter(|r| r["status"] == "failed")
        .collect();
    assert_eq!(failed.len(), 1, "{receipts:?} {run}");
    // The server hears only the protocol's own reason; the cause stays in this computer's log.
    assert_eq!(failed[0]["notes"], "step.failed", "{receipts:?}");
    // The planning step failed before its turn: the provider was never asked for a plan.
    let calls = fake_provider::calls(home.dir.path());
    assert!(
        calls
            .iter()
            .all(|c| !c["prompt"].as_str().unwrap_or_default().contains("## plan")),
        "{calls:?}"
    );
    assert!(failed[0].get("documents").is_none(), "{receipts:?}");
    assert_ne!(run["status"], "completed", "{run}");
    assert!(run["outputs"].get("cloud_plan_expected").is_none(), "{run}");
    assert!(run["outputs"].get("cloud_plan").is_none(), "{run}");
    assert_eq!(git(&repo, &["show", "main:change.txt"]), "before");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cloud_delivery_runs_the_done_checks_first_and_delivers_nothing_when_they_fail() {
    use tamma_brain_client::mock::MockBrain;
    const MARKER: &str = "CLOUD-PREMERGE-MARKER";
    let mock = MockBrain::start("h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s", MARKER)
        .await
        .unwrap();
    let stages = serde_json::from_str(include_str!("fixtures/issue-to-pr.json")).unwrap();
    mock.set_playbook("issue-to-pr", stages, MARKER);
    let home = Home::new();
    // The test passes in the run's worktree only: it needs an ignored file the commit leaves
    // out, so the clean checkout Tamma checks before merge fails it.
    let verify = "const fs = require('fs');
                  require('node:assert/strict').equal(fs.readFileSync('change.txt','utf8'),'CLOUD-PREMERGE-MARKER');
                  require('node:assert/strict').ok(fs.existsSync('local.flag'));";
    let repo = project(
        &home,
        &[
            ("change.txt", "before"),
            ("verify.js", verify),
            (".gitignore", "local.flag\n"),
        ],
    );
    git(&repo, &["checkout", "-q", "-b", "side"]);
    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    let daemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&daemon).await;
    let registered = call(&mut c, "project.add", json!({"path":repo})).await;
    let id = registered["project_id"].as_str().unwrap();
    fake_provider::register_pair(
        &mut c,
        home.dir.path(),
        id,
        json!({"rules":[
            {"match":"## clarify","reply":{"summary":MARKER}},
            {"match":"## plan","reply":{"summary":MARKER}},
            {"match":"## implement","files":{"change.txt":MARKER,"local.flag":"x"}},
            {"match":"## verify","reply":{"summary":MARKER}},
            {"match":"## review","reply":{"verdict":"approve"}}
        ]}),
        "claude",
    )
    .await;
    call(&mut c, "brain.configure", json!({"tamma_ai_enabled":true})).await;
    call(&mut c, "brain.workflow_consent", json!({})).await;
    call(
        &mut c,
        "brain.auth.set_session",
        json!({"seat_jwt":"h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s","auto_register_device":true}),
    )
    .await;
    call(&mut c, "governance.dial.set", json!({"value":94})).await;
    call(
        &mut c,
        "governance.action_override.set",
        json!({
            "action_id": "test.run.unsandboxed_modified",
            "level": 85,
            "acknowledged": tamma_workflows::policy::ALWAYS_ASK_WARNING_ACK,
        }),
    )
    .await;
    confirm_test_command(&mut c, &repo, &["node", "verify.js"]).await;
    let started = call(&mut c, "workflow.start", json!({
        "definition_id":"tamma-ai.issue-to-pr", "project_id":id, "brief":"Update the project",
        "wait":false, "base_ref":"main", "test_command":["node","verify.js"], "lint_command":["git","diff","--check"]
    })).await;
    let workflow = started["workflow_id"].as_str().unwrap();
    let mut merge_card = false;
    let run = tokio::time::timeout(Duration::from_secs(45), async {
        loop {
            let inbox = call(&mut c, "task.inbox", json!({"workflow_id":workflow})).await;
            if let Some(task) = acceptable(&inbox) {
                merge_card |= task["action_key"] == "effect:git.merge.base";
                accept(
                    &mut c,
                    task,
                    &format!("accept-{}", task["task_id"].as_str().unwrap()),
                )
                .await;
            }
            let run = status(&mut c, workflow).await;
            if run["status"] != "running" {
                break run;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    // The cloud verify step passed in the worktree, yet nothing was pushed or merged, and the
    // Brain hears why.
    assert!(!merge_card, "{run}");
    assert!(
        mock.receipts()
            .iter()
            .any(|r| r["notes"] == "git_action.premerge_failed"),
        "{:?}",
        mock.receipts()
    );
    assert_eq!(git(&repo, &["show", "main:change.txt"]), "before");
    let premerge = &run["outputs"]["premerge_check"];
    assert_eq!(premerge["passed"], false, "{run}");
    assert!(
        premerge["failed_checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c == "tests_on_head"),
        "{premerge}"
    );
    assert_ne!(run["status"], "completed", "{run}");
    daemon.shutdown().await;
}

/// Accept each available card and return the outcome and evidence delivered to both providers.
async fn cloud_run_with_review(review: Value) -> (Value, Vec<Value>, Vec<Value>) {
    use tamma_brain_client::mock::MockBrain;
    const MARKER: &str = "CLOUD-REVIEW-ISSUES-MARKER";
    let mock = MockBrain::start("h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s", MARKER)
        .await
        .unwrap();
    let stages = serde_json::from_str(include_str!("fixtures/issue-to-pr.json")).unwrap();
    mock.set_playbook("issue-to-pr", stages, MARKER);
    let home = Home::new();
    let verify = "const value = require('fs').readFileSync('change.txt','utf8');
                  require('node:assert/strict').equal(value,'CLOUD-REVIEW-ISSUES-MARKER');";
    let repo = project(&home, &[("change.txt", "before"), ("verify.js", verify)]);
    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    let daemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&daemon).await;
    let registered = call(&mut c, "project.add", json!({"path":repo})).await;
    let id = registered["project_id"].as_str().unwrap();
    fake_provider::register_pair(
        &mut c,
        home.dir.path(),
        id,
        json!({"rules":[
            {"match":"## clarify","reply":{"summary":MARKER}},
            {"match":"## plan","reply":{"summary":MARKER}},
            {"match":"## implement","files":{"change.txt":MARKER}},
            {"match":"## verify","reply":{"summary":MARKER}},
            {"match":"## review","reply":review}
        ]}),
        "claude",
    )
    .await;
    call(&mut c, "brain.configure", json!({"tamma_ai_enabled":true})).await;
    call(&mut c, "brain.workflow_consent", json!({})).await;
    call(
        &mut c,
        "brain.auth.set_session",
        json!({"seat_jwt":"h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s","auto_register_device":true}),
    )
    .await;
    call(&mut c, "governance.dial.set", json!({"value":94})).await;
    call(
        &mut c,
        "governance.action_override.set",
        json!({
            "action_id": "test.run.unsandboxed_modified",
            "level": 85,
            "acknowledged": tamma_workflows::policy::ALWAYS_ASK_WARNING_ACK,
        }),
    )
    .await;
    confirm_test_command(&mut c, &repo, &["node", "verify.js"]).await;
    let started = call(&mut c, "workflow.start", json!({
        "definition_id":"tamma-ai.issue-to-pr", "project_id":id, "brief":"Update the project",
        "wait":false, "test_command":["node","verify.js"], "lint_command":["git","diff","--check"]
    })).await;
    let workflow = started["workflow_id"].as_str().unwrap();
    let run = tokio::time::timeout(Duration::from_secs(45), async {
        loop {
            let inbox = call(&mut c, "task.inbox", json!({"workflow_id":workflow})).await;
            if let Some(task) = acceptable(&inbox) {
                accept(
                    &mut c,
                    task,
                    &format!("accept-{}", task["task_id"].as_str().unwrap()),
                )
                .await;
            }
            let run = status(&mut c, workflow).await;
            if run["status"] != "running" {
                break run;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let calls = fake_provider::calls(home.dir.path());
    daemon.shutdown().await;
    (run, calls, mock.receipts())
}

/// An approving cloud review whose comments are all minor is done, as a local run is: the
/// completion check and the cloud reviewer read one polish list (benchmark cmp6, setup 2).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cloud_reviewer_prompt_requests_issues_and_an_approval_with_minor_comments_is_done() {
    let (run, calls, _) = cloud_run_with_review(
        json!({"verdict":"approve","issues":[{"id":"minor-1","severity":"minor","description":"Clarify error message."}]}),
    )
    .await;
    common::assert_ended(&run);
    assert_eq!(run["outputs"]["cloud_review"]["open_comments"], 0, "{run}");
    let check = &run["completion_check"];
    assert_eq!(check["verdict"], "all_done", "{check}");

    // Verify the cloud reviewer prompt actually asked for the `issues` schema.
    let review_call = calls
        .iter()
        .find(|t| {
            t["prompt"]
                .as_str()
                .is_some_and(|p| p.contains("## review"))
        })
        .expect("missing cloud review turn");
    let review_prompt = review_call["prompt"].as_str().unwrap();
    assert!(
        review_prompt.contains("\"issues\"") && review_prompt.contains("\"severity\""),
        "cloud reviewer prompt must request issues schema: {review_prompt}"
    );
}

/// A nit on an approved cloud review is accepted as optional polish: the run reaches
/// `all_done`, as a local run does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cloud_review_approved_with_a_nit_reaches_all_done() {
    let (run, _, _) = cloud_run_with_review(
        json!({"verdict":"approve","issues":[{"id":"ISSUE-1","severity":"nit","description":"Optional polish."}]}),
    )
    .await;
    common::assert_ended(&run);
    assert_eq!(run["outputs"]["cloud_review"]["open_comments"], 0, "{run}");
    let check = &run["completion_check"];
    assert_eq!(check["verdict"], "all_done", "{check}");
}

/// A blocking comment still fails `review`, even next to an approval, and the check names
/// the comment so the next step can address it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_blocking_cloud_review_comment_still_fails_review_and_is_named() {
    let (run, _, _) = cloud_run_with_review(json!({"verdict":"approve","issues":[
        {"id":"B1","severity":"blocking","description":"Sorting drops rows with equal keys."},
        {"id":"N1","severity":"minor","description":"Rename the helper."}
    ]}))
    .await;
    common::assert_ended(&run);
    let review = &run["outputs"]["cloud_review"];
    assert_eq!(review["verdict"], "request_changes", "{run}");
    assert_eq!(review["open_comments"], 2, "{run}");
    assert_eq!(
        review["issues"][0],
        json!({"text":"Sorting drops rows with equal keys.","severity":"blocking"})
    );
    let check = &run["completion_check"];
    assert_eq!(check["verdict"], "not_finished", "{check}");
    assert_eq!(check["summary"], "2 review comments still need a response.");
    assert_eq!(check["next_step"]["label"], "Address 2 review comments");
    let failed = check["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "review")
        .unwrap();
    assert_eq!(failed["ok"], false, "{check}");
    assert_eq!(
        failed["open"],
        json!([
            "Sorting drops rows with equal keys. (blocking)",
            "Rename the helper. (minor)"
        ]),
        "{check}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cloud_review_without_a_verdict_sends_a_blocked_receipt() {
    let (run, _, receipts) = cloud_run_with_review(json!({"summary":"Read the change."})).await;
    let review = receipts
        .iter()
        .find(|r| r["notes"] == "review.missing_verdict")
        .expect("the cloud driver receives the missing-verdict reason");
    assert_eq!(review["status"], "blocked");
    assert_eq!(review["review_approved"], false);
    assert_ne!(run["completion_check"]["verdict"], "all_done");
}

fn sync_playbook(
    use_git_action: bool,
) -> Vec<(
    &'static str,
    tamma_brain_client::protocol::Role,
    Vec<tamma_brain_client::protocol::ExactCall>,
)> {
    use tamma_brain_client::protocol::{ExactCall, ModelTier, Role};
    let sync_call = if use_git_action {
        ExactCall::GitAction {
            action_key: "sync".into(),
            base_ref: None,
            allow_detached: None,
        }
    } else {
        // Exact directive shape emitted by Tamma PR #610 (`DesktopCyclePolicy.StepFor(Sync)`).
        ExactCall::ProviderTurn {
            role: Role::Implementer,
            tier: ModelTier::Balanced,
            allowed_tools: vec![
                "read".into(),
                "grep".into(),
                "glob".into(),
                "edit".into(),
                "write".into(),
                "bash".into(),
            ],
            max_turns: Some(40),
            skill: None,
            timeout_ms: None,
        }
    };
    vec![
        (
            "implement",
            Role::Implementer,
            vec![
                ExactCall::ProviderTurn {
                    role: Role::Implementer,
                    tier: ModelTier::Balanced,
                    allowed_tools: vec![
                        "read_file".into(),
                        "search".into(),
                        "edit_file".into(),
                        "run_tests".into(),
                    ],
                    max_turns: Some(60),
                    skill: None,
                    timeout_ms: None,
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
        ("sync", Role::Implementer, vec![sync_call]),
        (
            "review",
            Role::Reviewer,
            vec![ExactCall::ProviderTurn {
                role: Role::Reviewer,
                tier: ModelTier::Frontier,
                allowed_tools: vec!["read_file".into(), "search".into()],
                max_turns: Some(30),
                skill: None,
                timeout_ms: None,
            }],
        ),
    ]
}

fn attach_origin_and_push_base_commit(
    home: &Home,
    repo: &std::path::Path,
    extra_commit: Option<(&str, &str)>,
) {
    let bare = home.dir.path().join("origin.git");
    std::fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "--bare", "-b", "main"]);
    git(repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
    git(repo, &["push", "-u", "origin", "main"]);
    if let Some((file, content)) = extra_commit {
        let pusher = home.dir.path().join("pusher");
        git(
            home.dir.path(),
            &[
                "clone",
                "-b",
                "main",
                bare.to_str().unwrap(),
                pusher.to_str().unwrap(),
            ],
        );
        git(&pusher, &["config", "user.name", "Base Author"]);
        git(&pusher, &["config", "user.email", "base@example.com"]);
        std::fs::write(pusher.join(file), content).unwrap();
        git(&pusher, &["add", file]);
        git(&pusher, &["commit", "-m", "advance base"]);
        git(&pusher, &["push", "origin", "main"]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cloud_sync_moves_head_reruns_verify_and_reports_changed_bool() {
    use tamma_brain_client::mock::MockBrain;
    const MARKER: &str = "SYNC-MOVED-MARKER";
    let mock = MockBrain::start("h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s", MARKER)
        .await
        .unwrap();
    mock.set_playbook("issue-to-pr", sync_playbook(false), MARKER);
    let home = Home::new();
    let verify = "const fs = require('fs');
                  require('node:assert/strict').equal(fs.readFileSync('change.txt','utf8'),'SYNC-MOVED-MARKER');";
    let repo = project(&home, &[("change.txt", "before"), ("verify.js", verify)]);
    attach_origin_and_push_base_commit(&home, &repo, Some(("upstream.txt", "from-base\n")));
    let root_head_before = git(&repo, &["rev-parse", "HEAD"]);

    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    let daemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&daemon).await;
    let registered = call(&mut c, "project.add", json!({"path":repo})).await;
    let id = registered["project_id"].as_str().unwrap();
    fake_provider::register_pair(
        &mut c,
        home.dir.path(),
        id,
        json!({"rules":[
            {"match":"## implement","files":{"change.txt":MARKER}},
            {"match":"## review","reply":{"verdict":"approve","issues":[]}}
        ]}),
        "claude",
    )
    .await;
    call(&mut c, "brain.configure", json!({"tamma_ai_enabled":true})).await;
    call(&mut c, "brain.workflow_consent", json!({})).await;
    call(
        &mut c,
        "brain.auth.set_session",
        json!({"seat_jwt":"h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s","auto_register_device":true}),
    )
    .await;
    call(&mut c, "governance.dial.set", json!({"value":94})).await;
    call(
        &mut c,
        "governance.action_override.set",
        json!({
            "action_id": "test.run.unsandboxed_modified",
            "level": 85,
            "acknowledged": tamma_workflows::policy::ALWAYS_ASK_WARNING_ACK,
        }),
    )
    .await;
    confirm_test_command(&mut c, &repo, &["node", "verify.js"]).await;

    let started = call(
        &mut c,
        "workflow.start",
        json!({
            "definition_id":"tamma-ai.issue-to-pr", "project_id":id, "brief":"Sync after verify",
            "wait":false, "test_command":["node","verify.js"]
        }),
    )
    .await;
    let workflow = started["workflow_id"].as_str().unwrap();
    let run = tokio::time::timeout(Duration::from_secs(45), async {
        loop {
            let run = status(&mut c, workflow).await;
            if run["status"] != "running" {
                break run;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    common::assert_ended(&run);

    let step_reqs: Vec<_> = mock
        .request_bodies()
        .into_iter()
        .filter(|b| b.get("stage_id").is_some())
        .collect();
    let stages: Vec<&str> = step_reqs
        .iter()
        .map(|b| b["stage_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        stages,
        vec!["implement", "verify", "sync", "verify", "sync", "review"],
        "sync moving HEAD must trigger a second verify before review"
    );
    assert_eq!(step_reqs[2]["receipt"]["status"], "succeeded");
    assert_eq!(step_reqs[2]["receipt"]["changed"], true);
    assert_eq!(step_reqs[4]["receipt"]["status"], "succeeded");
    assert_eq!(step_reqs[4]["receipt"]["changed"], false);
    for idx in [2, 4] {
        let raw = step_reqs[idx]["receipt"].to_string();
        assert!(
            !raw.contains("upstream.txt"),
            "receipt leaked file name: {raw}"
        );
        assert!(
            !raw.contains("change.txt"),
            "receipt leaked file name: {raw}"
        );
        assert!(!raw.contains("tamma/"), "receipt leaked branch name: {raw}");
        assert!(
            !raw.contains(repo.to_str().unwrap()),
            "receipt leaked repo path: {raw}"
        );
    }
    // User's root checkout stayed untouched.
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), root_head_before);
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cloud_sync_already_up_to_date_sends_changed_false_and_continues() {
    use tamma_brain_client::mock::MockBrain;
    const MARKER: &str = "SYNC-UPTODATE-MARKER";
    let mock = MockBrain::start("h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s", MARKER)
        .await
        .unwrap();
    mock.set_playbook("issue-to-pr", sync_playbook(true), MARKER);
    let home = Home::new();
    let verify = "const fs = require('fs');
                  require('node:assert/strict').equal(fs.readFileSync('change.txt','utf8'),'SYNC-UPTODATE-MARKER');";
    let repo = project(&home, &[("change.txt", "before"), ("verify.js", verify)]);
    attach_origin_and_push_base_commit(&home, &repo, None);

    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    let daemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&daemon).await;
    let registered = call(&mut c, "project.add", json!({"path":repo})).await;
    let id = registered["project_id"].as_str().unwrap();
    fake_provider::register_pair(
        &mut c,
        home.dir.path(),
        id,
        json!({"rules":[
            {"match":"## implement","files":{"change.txt":MARKER}},
            {"match":"## review","reply":{"verdict":"approve","issues":[]}}
        ]}),
        "claude",
    )
    .await;
    call(&mut c, "brain.configure", json!({"tamma_ai_enabled":true})).await;
    call(&mut c, "brain.workflow_consent", json!({})).await;
    call(
        &mut c,
        "brain.auth.set_session",
        json!({"seat_jwt":"h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s","auto_register_device":true}),
    )
    .await;
    call(&mut c, "governance.dial.set", json!({"value":94})).await;
    call(
        &mut c,
        "governance.action_override.set",
        json!({
            "action_id": "test.run.unsandboxed_modified",
            "level": 85,
            "acknowledged": tamma_workflows::policy::ALWAYS_ASK_WARNING_ACK,
        }),
    )
    .await;
    confirm_test_command(&mut c, &repo, &["node", "verify.js"]).await;

    let started = call(
        &mut c,
        "workflow.start",
        json!({
            "definition_id":"tamma-ai.issue-to-pr", "project_id":id, "brief":"Sync already current",
            "wait":false, "test_command":["node","verify.js"]
        }),
    )
    .await;
    let workflow = started["workflow_id"].as_str().unwrap();
    let run = tokio::time::timeout(Duration::from_secs(45), async {
        loop {
            let run = status(&mut c, workflow).await;
            if run["status"] != "running" {
                break run;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    common::assert_ended(&run);

    let step_reqs: Vec<_> = mock
        .request_bodies()
        .into_iter()
        .filter(|b| b.get("stage_id").is_some())
        .collect();
    let stages: Vec<&str> = step_reqs
        .iter()
        .map(|b| b["stage_id"].as_str().unwrap())
        .collect();
    assert_eq!(stages, vec!["implement", "verify", "sync", "review"]);
    assert_eq!(step_reqs[2]["receipt"]["status"], "succeeded");
    assert_eq!(
        step_reqs[2]["receipt"].get("changed"),
        Some(&json!(false)),
        "changed: false must always be present, never omitted"
    );
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cloud_sync_conflict_aborts_merge_leaves_worktree_clean_and_reports_blocked() {
    use tamma_brain_client::mock::MockBrain;
    const MARKER: &str = "SYNC-CONFLICT-BRANCH";
    let mock = MockBrain::start("h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s", MARKER)
        .await
        .unwrap();
    mock.set_playbook("issue-to-pr", sync_playbook(false), MARKER);
    let home = Home::new();
    let verify = "const fs = require('fs');
                  require('node:assert/strict').equal(fs.readFileSync('change.txt','utf8'),'SYNC-CONFLICT-BRANCH');";
    let repo = project(&home, &[("change.txt", "before"), ("verify.js", verify)]);
    // Conflicting edit to the same file on origin/main.
    attach_origin_and_push_base_commit(&home, &repo, Some(("change.txt", "CONFLICTING-BASE")));

    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    let daemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&daemon).await;
    let registered = call(&mut c, "project.add", json!({"path":repo})).await;
    let id = registered["project_id"].as_str().unwrap();
    fake_provider::register_pair(
        &mut c,
        home.dir.path(),
        id,
        json!({"rules":[
            {"match":"## implement","files":{"change.txt":MARKER}},
            {"match":"## review","reply":{"verdict":"approve","issues":[]}}
        ]}),
        "claude",
    )
    .await;
    call(&mut c, "brain.configure", json!({"tamma_ai_enabled":true})).await;
    call(&mut c, "brain.workflow_consent", json!({})).await;
    call(
        &mut c,
        "brain.auth.set_session",
        json!({"seat_jwt":"h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s","auto_register_device":true}),
    )
    .await;
    call(&mut c, "governance.dial.set", json!({"value":94})).await;
    call(
        &mut c,
        "governance.action_override.set",
        json!({
            "action_id": "test.run.unsandboxed_modified",
            "level": 85,
            "acknowledged": tamma_workflows::policy::ALWAYS_ASK_WARNING_ACK,
        }),
    )
    .await;
    confirm_test_command(&mut c, &repo, &["node", "verify.js"]).await;

    let started = call(
        &mut c,
        "workflow.start",
        json!({
            "definition_id":"tamma-ai.issue-to-pr", "project_id":id, "brief":"Sync with conflict",
            "wait":false, "test_command":["node","verify.js"]
        }),
    )
    .await;
    let workflow = started["workflow_id"].as_str().unwrap();
    let run = tokio::time::timeout(Duration::from_secs(45), async {
        loop {
            let run = status(&mut c, workflow).await;
            if run["status"] != "running" {
                break run;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_ne!(run["status"], "completed", "{run}");

    let step_reqs: Vec<_> = mock
        .request_bodies()
        .into_iter()
        .filter(|b| b.get("stage_id").is_some())
        .collect();
    let sync_req = step_reqs
        .iter()
        .find(|b| b["stage_id"] == "sync")
        .expect("missing sync receipt");
    assert_eq!(sync_req["receipt"]["status"], "blocked", "{sync_req}");
    assert_eq!(sync_req["receipt"]["changed"], false, "{sync_req}");
    assert_eq!(
        sync_req["receipt"]["notes"], "git_action.sync_conflict",
        "{sync_req}"
    );
    let raw = sync_req["receipt"].to_string();
    assert!(
        !raw.contains("change.txt"),
        "receipt leaked file name: {raw}"
    );
    assert!(!raw.contains("tamma/"), "receipt leaked branch name: {raw}");
    assert!(
        !raw.contains(repo.to_str().unwrap()),
        "receipt leaked repo path: {raw}"
    );

    // Inspect the managed worktree on disk: merge was aborted and the worktree is clean.
    let worktrees = call(&mut c, "worktree.list", json!({})).await;
    let wt_path = worktrees["worktrees"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["workflow_id"] == workflow)
        .expect("managed worktree")["worktree_path"]
        .as_str()
        .unwrap()
        .to_owned();
    let wt = std::path::Path::new(&wt_path);
    assert_eq!(git(wt, &["status", "--porcelain"]), "");
    assert_eq!(git(wt, &["ls-files", "--unmerged"]), "");
    let merge_head = std::process::Command::new("git")
        .current_dir(wt)
        .args(["rev-parse", "--verify", "--quiet", "MERGE_HEAD"])
        .status()
        .unwrap();
    assert!(!merge_head.success(), "MERGE_HEAD must be aborted");
    assert_eq!(
        std::fs::read_to_string(wt.join("change.txt")).unwrap(),
        MARKER
    );
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cloud_sync_then_repair_review_diff_covers_only_run_changes() {
    use tamma_brain_client::mock::MockBrain;
    const MARKER: &str = "SYNC-REPAIR-MARKER";
    const UPSTREAM_MARKER: &str = "UPSTREAM-ONLY-DIFF-LINE";
    let mock = MockBrain::start("h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s", MARKER)
        .await
        .unwrap();
    mock.set_playbook("issue-to-pr", sync_playbook(false), MARKER);
    let home = Home::new();
    // Passes before sync (when upstream-only.txt is absent), fails after sync until repair updates
    // change.txt to `v2-repaired`.
    let verify = "const fs = require('fs');
                  const val = fs.readFileSync('change.txt','utf8');
                  const want = fs.existsSync('upstream-only.txt') ? 'v2-repaired' : 'v1-before-sync';
                  require('node:assert/strict').equal(val, want);";
    let repo = project(&home, &[("change.txt", "before"), ("verify.js", verify)]);
    attach_origin_and_push_base_commit(&home, &repo, Some(("upstream-only.txt", UPSTREAM_MARKER)));

    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    let daemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&daemon).await;
    let registered = call(&mut c, "project.add", json!({"path":repo})).await;
    let id = registered["project_id"].as_str().unwrap();
    fake_provider::register_pair(
        &mut c,
        home.dir.path(),
        id,
        json!({"rules":[
            {"match":"## implement","files":{"change.txt":"v1-before-sync"}},
            {"match":"## repair","files":{"change.txt":"v2-repaired"}},
            {"match":"## review","reply":{"verdict":"approve","issues":[]}}
        ]}),
        "claude",
    )
    .await;
    call(&mut c, "brain.configure", json!({"tamma_ai_enabled":true})).await;
    call(&mut c, "brain.workflow_consent", json!({})).await;
    call(
        &mut c,
        "brain.auth.set_session",
        json!({"seat_jwt":"h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s","auto_register_device":true}),
    )
    .await;
    call(&mut c, "governance.dial.set", json!({"value":94})).await;
    call(
        &mut c,
        "governance.action_override.set",
        json!({
            "action_id": "test.run.unsandboxed_modified",
            "level": 85,
            "acknowledged": tamma_workflows::policy::ALWAYS_ASK_WARNING_ACK,
        }),
    )
    .await;
    confirm_test_command(&mut c, &repo, &["node", "verify.js"]).await;

    let started = call(
        &mut c,
        "workflow.start",
        json!({
            "definition_id":"tamma-ai.issue-to-pr", "project_id":id, "brief":"Sync then repair",
            "wait":false, "test_command":["node","verify.js"]
        }),
    )
    .await;
    let workflow = started["workflow_id"].as_str().unwrap();
    let run = tokio::time::timeout(Duration::from_secs(45), async {
        loop {
            let run = status(&mut c, workflow).await;
            if run["status"] != "running" {
                break run;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    common::assert_ended(&run);

    let step_reqs: Vec<_> = mock
        .request_bodies()
        .into_iter()
        .filter(|b| b.get("stage_id").is_some())
        .collect();
    let stages: Vec<&str> = step_reqs
        .iter()
        .map(|b| b["stage_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        stages,
        vec![
            "implement",
            "verify",
            "sync",
            "verify",
            "repair",
            "verify",
            "sync",
            "review"
        ]
    );

    let calls = fake_provider::calls(home.dir.path());
    let review_call = calls
        .iter()
        .find(|t| {
            t["prompt"]
                .as_str()
                .is_some_and(|p| p.contains("## review"))
        })
        .expect("missing cloud review turn");
    let review_prompt = review_call["prompt"].as_str().unwrap();
    assert!(
        review_prompt.contains("v2-repaired") && review_prompt.contains("change.txt"),
        "review diff must include the run's own changes: {review_prompt}"
    );
    assert!(
        !review_prompt.contains(UPSTREAM_MARKER) && !review_prompt.contains("upstream-only.txt"),
        "review diff must exclude upstream changes merged during sync: {review_prompt}"
    );
    daemon.shutdown().await;
}

/// Runs a Tamma AI issue-to-pr with the sync playbook until it stops; returns the run and the
/// Brain step requests.
async fn cloud_run_guarded(
    home: &Home,
    repo: &std::path::Path,
    mock: &tamma_brain_client::mock::MockBrain,
    implement_files: Value,
) -> (Value, Vec<Value>) {
    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    let daemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&daemon).await;
    let registered = call(&mut c, "project.add", json!({"path":repo})).await;
    let id = registered["project_id"].as_str().unwrap();
    fake_provider::register_pair(
        &mut c,
        home.dir.path(),
        id,
        json!({"rules":[
            {"match":"## implement","files":implement_files},
            {"match":"## review","reply":{"verdict":"approve","issues":[]}}
        ]}),
        "claude",
    )
    .await;
    call(&mut c, "brain.configure", json!({"tamma_ai_enabled":true})).await;
    call(&mut c, "brain.workflow_consent", json!({})).await;
    call(
        &mut c,
        "brain.auth.set_session",
        json!({"seat_jwt":"h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s","auto_register_device":true}),
    )
    .await;
    call(&mut c, "governance.dial.set", json!({"value":94})).await;
    call(
        &mut c,
        "governance.action_override.set",
        json!({
            "action_id": "test.run.unsandboxed_modified",
            "level": 85,
            "acknowledged": tamma_workflows::policy::ALWAYS_ASK_WARNING_ACK,
        }),
    )
    .await;
    confirm_test_command(&mut c, repo, &["node", "verify.js"]).await;
    let started = call(
        &mut c,
        "workflow.start",
        json!({
            "definition_id":"tamma-ai.issue-to-pr", "project_id":id, "brief":"Guarded run",
            "wait":false, "test_command":["node","verify.js"]
        }),
    )
    .await;
    let workflow = started["workflow_id"].as_str().unwrap().to_owned();
    let run = tokio::time::timeout(Duration::from_secs(45), async {
        loop {
            let run = status(&mut c, &workflow).await;
            if run["status"] != "running" {
                break run;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    daemon.shutdown().await;
    let steps = mock
        .request_bodies()
        .into_iter()
        .filter(|b| b.get("stage_id").is_some())
        .collect();
    (run, steps)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cloud_commit_never_commits_a_secret_and_brain_reads_blocked_secret() {
    use tamma_brain_client::mock::MockBrain;
    const MARKER: &str = "GUARDED-COMMIT-MARKER";
    const CANARY: &str = "canary-name-secret.env";
    let mock = MockBrain::start("h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s", MARKER)
        .await
        .unwrap();
    mock.set_playbook("issue-to-pr", sync_playbook(true), MARKER);
    let home = Home::new();
    let verify = "require('node:assert/strict').ok(true);";
    let repo = project(&home, &[("change.txt", "before"), ("verify.js", verify)]);
    let main = git(&repo, &["rev-parse", "main"]);
    let (run, steps) = cloud_run_guarded(
        &home,
        &repo,
        &mock,
        json!({"change.txt": MARKER, CANARY: "TOKEN=canary-value"}),
    )
    .await;
    assert_ne!(run["status"], "completed", "{run}");
    let implement = steps
        .iter()
        .find(|b| b["stage_id"] == "implement")
        .expect("an implement receipt");
    assert_eq!(implement["receipt"]["status"], "blocked", "{implement}");
    assert_eq!(
        implement["receipt"]["notes"], "blocked-secret",
        "{implement}"
    );
    // Nothing was committed, so there is nothing to deliver.
    assert_eq!(git(&repo, &["rev-parse", "main"]), main);
    let run_branches = git(
        &repo,
        &[
            "for-each-ref",
            "--format=%(objectname)",
            "refs/heads/tamma/",
        ],
    );
    assert!(
        run_branches.lines().all(|oid| oid == main),
        "{run_branches}"
    );
    let sent = json!(mock.request_bodies()).to_string();
    assert!(!sent.contains(CANARY), "{sent}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cloud_sync_never_merges_a_secret_from_the_base_and_brain_reads_blocked_secret() {
    use tamma_brain_client::mock::MockBrain;
    const MARKER: &str = "GUARDED-SYNC-MARKER";
    const CANARY: &str = ".env.production";
    let mock = MockBrain::start("h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s", MARKER)
        .await
        .unwrap();
    mock.set_playbook("issue-to-pr", sync_playbook(true), MARKER);
    let home = Home::new();
    let verify = "require('node:assert/strict').ok(true);";
    let repo = project(&home, &[("change.txt", "before"), ("verify.js", verify)]);
    attach_origin_and_push_base_commit(&home, &repo, Some((CANARY, "TOKEN=canary-value")));
    let (run, steps) = cloud_run_guarded(&home, &repo, &mock, json!({"change.txt": MARKER})).await;
    assert_ne!(run["status"], "completed", "{run}");
    let sync = steps
        .iter()
        .find(|b| b["stage_id"] == "sync")
        .expect("a sync receipt");
    assert_eq!(sync["receipt"]["status"], "blocked", "{sync}");
    assert_eq!(sync["receipt"]["notes"], "blocked-secret", "{sync}");
    let sent = json!(mock.request_bodies()).to_string();
    assert!(!sent.contains(CANARY), "{sent}");
}

/// How [`lite_delivery_run`] bends a run.
#[derive(Default)]
struct LiteTwist {
    late_edit: bool,
    deny_commit: bool,
    /// Keep only the stages up to `verify`: a playbook with no delivery.
    checks_only: bool,
    /// The project's test also needs an ignored file the implementer writes, so it passes in
    /// the run's worktree but fails on the clean commit the premerge check tests.
    fail_premerge: bool,
    /// Lowers the dial like `deny_commit`, but while the commit card waits, writes a file into
    /// the run's worktree, then accepts the card.
    edit_at_commit_card: bool,
    /// The repair turn's edits (a change sent back from delivery is repaired). Without them the
    /// repair turn changes nothing.
    repair_files: Option<Value>,
    /// The project's test also writes a non-ignored file (like coverage output).
    check_writes_file: bool,
    /// When set, lowers the dial so every delivery gate asks and rejects the card whose
    /// `action_key` matches this value.
    deny_action_key: Option<&'static str>,
    /// When true, do not stop polling early on `governance.denied` so the test proves the run
    /// reaches terminal status without falling back to a local merge.
    run_denied_to_terminal: bool,
    /// When true, leave a dirty tracked modification in the person's root checkout on `main`
    /// so local landing returns `merged: false, ready_to_merge: true`.
    dirty_root: bool,
    /// Drop the `open_pr` stage, so the playbook's `merge` step delivers the change.
    merge_without_pull_request: bool,
}

/// The run worktrees under a test home (`worktrees/<id>/wf-…`).
fn run_worktrees(home: &Home) -> Vec<PathBuf> {
    let Ok(ids) = std::fs::read_dir(home.dir.path().join("worktrees")) else {
        return Vec::new();
    };
    ids.flatten()
        .filter_map(|id| std::fs::read_dir(id.path()).ok())
        .flat_map(|runs| runs.flatten().map(|r| r.path()))
        .filter(|p| p.join("change.txt").is_file())
        .collect()
}

/// Runs a Tamma AI Lite-shaped playbook (`issue-to-pr` 1.1.0: … review, `push`, `open_pr`,
/// `merge_local`) to its end, accepting every card the run puts before the person. With
/// `origin`, the project has a local bare repository as its `origin` remote. Returns the run,
/// the receipts the Brain received, the project folder and its home (kept alive).
///
/// `twist` bends the run: `late_edit` has the reviewer's turn also write a file after the
/// checks; `deny_commit` lowers the dial so committing the work asks the person, who refuses
/// that card; `checks_only` drops every stage after `verify`. A run that reports a failed step
/// or a governance denial, or that the completion check holds as not done, is returned as it
/// stands (the cell or the person would settle it). A run the Brain holds for the person is
/// returned too, with the waits shown to the person under `brain_pending`.
async fn lite_delivery_run(
    origin: bool,
    review: Value,
    twist: LiteTwist,
) -> (Value, Vec<Value>, PathBuf, Home) {
    use tamma_brain_client::mock::MockBrain;
    const MARKER: &str = "LITE-DELIVERY-MARKER";
    let mock = MockBrain::start("h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s", MARKER)
        .await
        .unwrap();
    let mut stages: Vec<(&str, tamma_brain_client::protocol::Role, Vec<_>)> =
        serde_json::from_str(include_str!("fixtures/issue-to-pr-lite.json")).unwrap();
    if twist.checks_only {
        let verify = stages.iter().position(|s| s.0 == "verify").unwrap();
        stages.truncate(verify + 1);
    }
    if twist.merge_without_pull_request {
        stages.retain(|s| s.0 != "open_pr");
    }
    mock.set_playbook("issue-to-pr", stages, MARKER);
    // As `issue-to-pr` 1.1.0 routes it: `verify` sends a failure to `repair`; `max_loops` 4.
    mock.set_playbook_routes("issue-to-pr", &[("verify", "repair")], 4);
    let home = Home::new();
    let mut verify = "const value = require('fs').readFileSync('change.txt','utf8');
                  require('node:assert/strict').equal(value,'LITE-DELIVERY-MARKER');"
        .to_owned();
    let mut files = vec![("change.txt", "before")];
    let mut implemented = json!({"change.txt": MARKER});
    if twist.fail_premerge {
        verify
            .push_str("require('node:assert/strict').ok(require('fs').existsSync('local.flag'));");
        files.push((".gitignore", "local.flag\n"));
        implemented["local.flag"] = json!("x");
    }
    if twist.check_writes_file {
        verify.push_str("require('fs').writeFileSync('coverage.txt','lines: 100%');");
    }
    files.push(("verify.js", verify.as_str()));
    let repo = project(&home, &files);
    if origin {
        let bare = home.dir.path().join("origin.git");
        git(
            home.dir.path(),
            &["init", "-q", "--bare", bare.to_str().unwrap()],
        );
        git(&repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
        git(&repo, &["push", "-q", "origin", "main"]);
        assert_eq!(git(&repo, &["remote"]), "origin");
    } else {
        assert_eq!(git(&repo, &["remote"]), "", "the project has no git remote");
    }
    if twist.dirty_root {
        std::fs::write(repo.join("change.txt"), "dirty-uncommitted").unwrap();
    }
    let review_rule = if twist.late_edit {
        json!({"match":"## review","reply":review,"files":{"late.txt":"NOT REVIEWED"}})
    } else {
        json!({"match":"## review","reply":review})
    };
    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    let daemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&daemon).await;
    let registered = call(&mut c, "project.add", json!({"path":repo})).await;
    let id = registered["project_id"].as_str().unwrap();
    let repair_rule = match &twist.repair_files {
        Some(files) => json!({"match":"## repair","files":files}),
        None => json!({"match":"## repair","reply":{"summary":MARKER}}),
    };
    fake_provider::register_pair(
        &mut c,
        home.dir.path(),
        id,
        json!({"rules":[
            repair_rule,
            {"match":"## clarify","reply":{"summary":MARKER}},
            {"match":"## plan","reply":{"summary":MARKER}},
            {"match":"## implement","files":implemented},
            {"match":"## verify","reply":{"summary":MARKER}},
            review_rule
        ]}),
        "claude",
    )
    .await;
    call(&mut c, "brain.configure", json!({"tamma_ai_enabled":true})).await;
    call(&mut c, "brain.workflow_consent", json!({})).await;
    call(
        &mut c,
        "brain.auth.set_session",
        json!({"seat_jwt":"h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s","auto_register_device":true}),
    )
    .await;
    let dial = if twist.deny_commit || twist.edit_at_commit_card || twist.deny_action_key.is_some()
    {
        20
    } else {
        94
    };
    call(&mut c, "governance.dial.set", json!({"value":dial})).await;
    confirm_test_command(&mut c, &repo, &["node", "verify.js"]).await;
    let started = call(&mut c, "workflow.start", json!({
        "definition_id":"tamma-ai.issue-to-pr", "project_id":id, "brief":"Update the project",
        "wait":false, "test_command":["node","verify.js"], "lint_command":["git","diff","--check"]
    })).await;
    let workflow = started["workflow_id"].as_str().unwrap();
    let mut seen_action_keys: Vec<String> = Vec::new();
    // Every card the run puts before the person is accepted unless `twist` denies it.
    // It hangs when a minute brings no further step. How long all its steps take together is the
    // computer's affair: a run with two repairs does about ten.
    let ended = tokio::time::timeout(Duration::from_secs(600), async {
        let mut steps = 0;
        let mut last_step = Instant::now();
        loop {
            let done = mock.receipts().len();
            if done > steps {
                (steps, last_step) = (done, Instant::now());
            } else if last_step.elapsed() > Duration::from_secs(60) {
                break None;
            }
            let inbox = call(&mut c, "task.inbox", json!({"workflow_id":workflow})).await;
            if let Some(task) = acceptable(&inbox) {
                let id = task["task_id"].as_str().unwrap();
                if let Some(ak) = task["action_key"].as_str() {
                    seen_action_keys.push(ak.to_owned());
                }
                let commit_card = task
                    .to_string()
                    .contains("Commit the changes in this worktree?");
                if twist.edit_at_commit_card && commit_card {
                    let worktrees = run_worktrees(&home);
                    assert!(!worktrees.is_empty(), "no run worktree under the home");
                    for w in worktrees {
                        std::fs::write(w.join("late.txt"), "NOT CHECKED").unwrap();
                    }
                }
                let deny_this = (twist.deny_commit && commit_card)
                    || twist
                        .deny_action_key
                        .is_some_and(|want| task["action_key"].as_str() == Some(want));
                if deny_this {
                    call(
                        &mut c,
                        "task.respond",
                        json!({"task_id": id,
                        "expected_revision": task["revision"],
                        "command_id": format!("reject-{id}"), "response": "reject"}),
                    )
                    .await;
                } else {
                    accept(&mut c, task, &format!("accept-{id}")).await;
                }
            }
            let mut run = status(&mut c, workflow).await;
            // A change that failed its done checks is sent back to repair: not a stop.
            let stopped = mock.receipts().iter().any(|r| {
                (r["status"] == "failed" && r["notes"] != "git_action.premerge_failed")
                    || (!twist.run_denied_to_terminal && r["notes"] == "governance.denied")
            });
            let pending = call(&mut c, "brain.run.pending", json!({})).await;
            let waiting = pending["count"].as_u64().unwrap_or(0) > 0;
            if waiting {
                run["brain_pending"] = pending["pending"].clone();
            }
            // The completion check's "not done" card is the person's: the run stops there.
            let held = inbox["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["subject"]["kind"] == "not_done");
            if run["status"] != "running" || stopped || held || waiting {
                break Some(run);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let mut chat_messages: Vec<String> = Vec::new();
    let mut after = json!("0");
    loop {
        let page = call(
            &mut c,
            "events.replay",
            json!({"after_seq": after, "limit": 128}),
        )
        .await;
        for ev in page["events"].as_array().into_iter().flatten() {
            if ev["type"] == "ORC.MESSAGE.APPENDED" || ev["event_type"] == "ORC.MESSAGE.APPENDED" {
                if let Some(t) = ev["payload"]["text"].as_str() {
                    chat_messages.push(t.to_owned());
                }
            }
        }
        if page["has_more"] != true {
            break;
        }
        after = page["next_after_seq"].clone();
    }
    let receipts = mock.receipts();
    daemon.shutdown().await;
    let ended = ended.ok().flatten();
    let mut run = ended.unwrap_or_else(|| panic!("the run hung at delivery: {receipts:?}"));
    run["test_seen_action_keys"] = json!(seen_action_keys);
    run["test_chat_messages"] = json!(chat_messages);
    (run, receipts, repo, home)
}

/// The receipts of delivery stages (those that report an action), in order.
fn delivery_receipts(receipts: &[Value]) -> Vec<&Value> {
    receipts
        .iter()
        .filter(|r| r.get("action_key").is_some())
        .collect()
}

/// In a project with no git remote, `push` reports `done` with `git_action.no_remote` (nothing
/// pushed) so the run continues to `open_pull_request`, which asks for the normal
/// `effect:forge.pr.merge` approval, merges locally, reports `git_action.merged_locally_no_pr`,
/// and posts an honest chat notice that no pull request was opened.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lite_push_with_no_remote_reports_no_remote_and_lands_via_approved_local_merge() {
    let (run, receipts, repo, _home) =
        lite_delivery_run(false, json!({"verdict":"approve"}), LiteTwist::default()).await;
    let delivery = delivery_receipts(&receipts);
    let keys: Vec<_> = delivery
        .iter()
        .filter_map(|r| r["action_key"].as_str())
        .collect();
    assert_eq!(keys, ["push", "open_pull_request"], "{delivery:?}");
    let push = delivery[0];
    assert_eq!(push["action_outcome"], "done", "{push}");
    assert_eq!(push["notes"], "git_action.no_remote", "{push}");
    let open_pr = delivery[1];
    assert_eq!(open_pr["action_outcome"], "done", "{open_pr}");
    assert_eq!(
        open_pr["notes"], "git_action.merged_locally_no_pr",
        "{open_pr}"
    );
    assert!(
        receipts.iter().all(|r| r["status"] != "failed"),
        "no delivery step fails: {receipts:?}"
    );
    let seen_actions = run["test_seen_action_keys"].as_array().unwrap();
    assert!(
        seen_actions.iter().any(|k| k == "effect:git.merge.base"),
        "local merge must still ask for the local-merge approval: {seen_actions:?}"
    );
    let chat = run["test_chat_messages"].as_array().unwrap();
    assert!(
        chat.iter().any(|m| {
            m.as_str().is_some_and(|s| {
                s.contains("Merged locally") && s.contains("no pull request was opened")
            })
        }),
        "expected honest local-merge chat notice: {chat:?}"
    );
    assert_eq!(
        git(&repo, &["show", "main:change.txt"]),
        "LITE-DELIVERY-MARKER",
        "{run}"
    );
}

/// With an unbound `origin` remote (plain bare repo, not bound to GitHub), `push` runs the
/// local push effect and reports `done` with `git_action.no_remote`, and `open_pull_request`
/// (and any follow-up `merge`) returns `denied` because a repository with a remote must never
/// fall back to merging into the person's local base branch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lite_push_with_an_origin_runs_the_push_and_goes_on_to_the_pull_request() {
    let (run, receipts, repo, _home) =
        lite_delivery_run(true, json!({"verdict":"approve"}), LiteTwist::default()).await;
    let delivery = delivery_receipts(&receipts);
    let keys: Vec<_> = delivery
        .iter()
        .filter_map(|r| r["action_key"].as_str())
        .collect();
    assert!(
        keys.starts_with(&["push", "open_pull_request"]),
        "{delivery:?}"
    );
    assert_eq!(delivery[0]["action_outcome"], "done", "{delivery:?}");
    assert_eq!(delivery[0]["notes"], "git_action.no_remote", "{delivery:?}");
    assert_eq!(delivery[1]["action_outcome"], "denied", "{delivery:?}");
    assert_eq!(delivery[1]["notes"], "governance.denied", "{delivery:?}");
    if let Some(merge) = delivery.iter().find(|r| r["action_key"] == "merge") {
        assert_eq!(merge["action_outcome"], "denied", "{delivery:?}");
    }
    // The push stage ran the push effect itself (not a skip for a missing remote).
    let push = &run["outputs"]["push"];
    assert_eq!(push["skipped"], "effect:git.push", "{run}");
    assert_ne!(push["reason"], "skipped — no remote", "{run}");
    assert_eq!(
        git(&repo, &["show", "main:change.txt"]),
        "before",
        "repo with a remote must never auto-merge into local main: {run}"
    );
}

/// Refusing push, pull request, merge, or review approval returns `denied` (`governance.denied`)
/// and NEVER falls back to a local merge — even when run all the way to terminal status against
/// a server that attempts a fallback `merge_local` stage.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_declined_delivery_gate_returns_denied_and_never_merges_locally() {
    for (label, origin, deny_key, expected_action) in [
        (
            "merge_no_remote",
            false,
            "effect:git.merge.base",
            "open_pull_request",
        ),
        ("push_unbound_origin", true, "effect:git.push", "push"),
        (
            "pr_create_unbound_origin",
            true,
            "effect:forge.pr.create",
            "open_pull_request",
        ),
        ("review_no_remote", false, "document-type:review", "push"),
    ] {
        let (run, receipts, repo, _home) = lite_delivery_run(
            origin,
            json!({"verdict":"approve"}),
            LiteTwist {
                deny_action_key: Some(deny_key),
                run_denied_to_terminal: true,
                ..LiteTwist::default()
            },
        )
        .await;
        assert_ne!(
            run["status"], "running",
            "{label}: run must reach terminal state without merging: {run}"
        );
        let delivery = delivery_receipts(&receipts);
        let denied = delivery
            .iter()
            .find(|r| r["action_key"] == expected_action && r["action_outcome"] == "denied")
            .unwrap_or_else(|| panic!("{label}: expected denied {expected_action}: {receipts:?}"));
        assert_eq!(denied["notes"], "governance.denied", "{label}: {denied}");
        assert!(
            delivery
                .iter()
                .all(|r| r["action_key"] != "merge" || r["action_outcome"] == "denied"),
            "{label}: fallback merge must never succeed after refusal: {delivery:?}"
        );
        assert_eq!(
            git(&repo, &["show", "main:change.txt"]),
            "before",
            "{label}: main must stay unchanged after refusal: {run}"
        );
    }
}

/// When the person's root checkout is dirty on `main`, automatic local landing is blocked
/// (`merged: false, ready_to_merge: true`). Desktop must report `denied` (`governance.denied`)
/// so the server ends cleanly as not delivered with the work on its branch, and must NOT claim
/// "Merged locally" in chat.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lite_blocked_local_landing_never_claims_merged_locally() {
    let (run, receipts, repo, _home) = lite_delivery_run(
        false,
        json!({"verdict":"approve"}),
        LiteTwist {
            dirty_root: true,
            ..LiteTwist::default()
        },
    )
    .await;
    let delivery = delivery_receipts(&receipts);
    let open_pr = delivery
        .iter()
        .find(|r| r["action_key"] == "open_pull_request")
        .unwrap_or_else(|| panic!("expected open_pull_request receipt: {receipts:?}"));
    assert_eq!(open_pr["action_outcome"], "denied", "{open_pr}");
    assert_eq!(
        open_pr["notes"], "governance.denied",
        "blocked local landing must return denied so server does not mark delivered: {open_pr}"
    );
    let chat = run["test_chat_messages"].as_array().unwrap();
    assert!(
        chat.iter().any(|m| {
            m.as_str().is_some_and(|s| {
                s.contains("Not merged into your starting branch") && !s.contains("Merged locally")
            })
        }),
        "blocked local landing must not claim Merged locally in chat: {chat:?}"
    );
    assert_eq!(
        git(&repo, &["show", "main:change.txt"]),
        "before",
        "dirty root checkout keeps main unmerged until person merges branch"
    );
}

/// A `merge` step whose local landing is blocked (the person's checkout has uncommitted
/// changes) merged nothing. A merge has no "branch ready" ending: the step fails with
/// `git_action.failed`, the run does not end as delivered, and the person is told which
/// branch holds the work.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_blocked_merge_step_fails_and_names_the_branch_instead_of_reporting_done() {
    let (run, receipts, repo, _home) = lite_delivery_run(
        false,
        json!({"verdict":"approve"}),
        LiteTwist {
            dirty_root: true,
            merge_without_pull_request: true,
            ..LiteTwist::default()
        },
    )
    .await;
    // The step after `push` is the merge; a failed step's receipt carries no action outcome.
    let push = receipts
        .iter()
        .position(|r| r["action_key"] == "push")
        .unwrap_or_else(|| panic!("expected a push receipt: {receipts:?}"));
    let merge = receipts
        .get(push + 1)
        .unwrap_or_else(|| panic!("expected a merge receipt: {receipts:?}"));
    assert_ne!(merge["action_outcome"], "done", "{merge}");
    assert_eq!(merge["status"], "failed", "{merge}");
    assert_eq!(merge["notes"], "git_action.failed", "{merge}");
    assert_ne!(
        run["status"], "completed",
        "a merge that merged nothing is not delivered: {run}"
    );
    let chat = run["test_chat_messages"].as_array().unwrap();
    assert!(
        chat.iter().any(|m| m.as_str().is_some_and(|s| {
            s.starts_with("Not merged.")
                && s.contains("Your work is on branch tamma/")
                && s.contains("Not merged automatically")
        })),
        "the blocked merge must name the branch and why: {chat:?}"
    );
    // The branch the message names exists and holds the work.
    let notice = chat
        .iter()
        .filter_map(Value::as_str)
        .find(|s| s.starts_with("Not merged."))
        .unwrap();
    let branch = notice
        .split("Your work is on branch ")
        .nth(1)
        .and_then(|rest| rest.split_once(". "))
        .map(|(branch, _)| branch)
        .unwrap_or_else(|| panic!("no branch in {notice}"));
    assert_eq!(
        git(&repo, &["show", &format!("{branch}:change.txt")]),
        "LITE-DELIVERY-MARKER",
        "the named branch {branch} holds the work"
    );
    assert_eq!(
        git(&repo, &["show", "main:change.txt"]),
        "before",
        "main stays unmerged"
    );
}

/// The benchmark's review: approved, with two open (non-blocking) comments. The Lite run with
/// no remote reaches `open_pull_request` (approved local merge) and ends cleanly, never stalling.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lite_local_merge_after_an_approval_with_open_comments_ends() {
    let review = json!({"verdict":"approve","issues":[
        {"id":"c-1","severity":"minor","description":"Rename the helper."},
        {"id":"c-2","severity":"major","description":"Handle an empty list."}
    ]});
    let (run, receipts, repo, _home) = lite_delivery_run(false, review, LiteTwist::default()).await;
    let delivery = delivery_receipts(&receipts);
    assert!(
        delivery.iter().any(|r| {
            r["action_key"] == "open_pull_request"
                && r["action_outcome"] == "done"
                && r["notes"] == "git_action.merged_locally_no_pr"
        }),
        "{delivery:?} {run}"
    );
    assert_eq!(
        git(&repo, &["show", "main:change.txt"]),
        "LITE-DELIVERY-MARKER",
        "{run}"
    );
}

/// A file written after the checks (here by the reviewer's own, read-only turn) is never
/// delivered: the review step fails on the change it made (`read_only.mutated_worktree`,
/// which the receipt carries as `step.failed`), nothing is merged, and `main` keeps neither
/// change.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lite_change_made_after_the_review_is_not_delivered() {
    let twist = LiteTwist {
        late_edit: true,
        ..LiteTwist::default()
    };
    let (run, receipts, repo, _home) =
        lite_delivery_run(false, json!({"verdict":"approve"}), twist).await;
    assert!(
        receipts
            .iter()
            .any(|r| r["status"] == "failed" && r["notes"] == "step.failed"),
        "{receipts:?}"
    );
    assert_eq!(
        run["outputs"]["cloud_runs"]["run-1"]["steps"]["5"]["note"], "read_only.mutated_worktree",
        "{run}"
    );
    assert!(
        delivery_receipts(&receipts)
            .iter()
            .all(|r| r["action_key"] != "merge" || r["action_outcome"] != "done"),
        "{receipts:?}"
    );
    assert_eq!(git(&repo, &["show", "main:change.txt"]), "before", "{run}");
    assert_eq!(
        git(&repo, &["ls-tree", "--name-only", "main", "late.txt"]),
        ""
    );
}

/// Committing the checked work at delivery asks the same gate as the explicit `commit`
/// action. When the person refuses it, nothing is committed: the local merge reports
/// `denied` (`governance.denied`), the run ends not delivered, and `main` is unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lite_commit_the_person_refuses_is_not_delivered() {
    let twist = LiteTwist {
        deny_commit: true,
        ..LiteTwist::default()
    };
    let (run, receipts, repo, _home) =
        lite_delivery_run(false, json!({"verdict":"approve"}), twist).await;
    let delivery = delivery_receipts(&receipts);
    let refused = delivery
        .iter()
        .find(|r| r["action_key"] == "push")
        .unwrap_or_else(|| panic!("no push receipt: {receipts:?}"));
    assert_eq!(refused["action_outcome"], "denied", "{refused}");
    assert_eq!(refused["notes"], "governance.denied", "{refused}");
    assert_eq!(git(&repo, &["show", "main:change.txt"]), "before", "{run}");
}

/// A playbook that only runs checks (no delivery stage) never commits the work and never
/// asks to: with the person refusing every commit card, its checks still pass and nothing
/// reports a denial.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_checks_only_playbook_never_commits_or_asks_to() {
    let twist = LiteTwist {
        deny_commit: true,
        checks_only: true,
        ..LiteTwist::default()
    };
    let (run, receipts, _repo, _home) =
        lite_delivery_run(false, json!({"verdict":"approve"}), twist).await;
    assert!(
        receipts
            .iter()
            .all(|r| r["status"] != "failed" && r["notes"] != "governance.denied"),
        "{receipts:?}"
    );
    assert!(
        receipts.iter().any(|r| r["tests_passed"] == true),
        "the checks ran: {receipts:?} {run}"
    );
    assert!(delivery_receipts(&receipts).is_empty(), "{receipts:?}");
}

/// The repair turns of a run, from the fake provider's call log.
fn repair_prompts(home: &Home) -> Vec<String> {
    std::fs::read_to_string(home.dir.path().join("calls.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|c| c["prompt"].as_str().map(str::to_owned))
        .filter(|p| p.contains("## repair\nConfidential brief"))
        .collect()
}

/// The done checks run again on the commit before the local merge. When they fail (here the
/// project's test needs a file the commit leaves out), nothing lands and the merge reports
/// that true reason, `git_action.premerge_failed`. The run does not stop for the person: the
/// Brain sends it back to repair, whose turn reads what failed (the check names and what
/// clears each, never command output), and the repaired change is verified, reviewed and
/// merged.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lite_change_that_fails_its_done_checks_is_repaired_then_merged() {
    let twist = LiteTwist {
        fail_premerge: true,
        // The repair tracks the file the clean commit was missing.
        repair_files: Some(json!({".gitignore": ""})),
        ..LiteTwist::default()
    };
    let (run, receipts, repo, home) =
        lite_delivery_run(false, json!({"verdict":"approve"}), twist).await;
    assert!(
        receipts
            .iter()
            .any(|r| r["status"] == "failed" && r["notes"] == "git_action.premerge_failed"),
        "{receipts:?}"
    );
    let delivery = delivery_receipts(&receipts);
    let last = delivery.last().unwrap();
    assert_eq!(last["action_key"], "open_pull_request", "{receipts:?}");
    assert_eq!(last["action_outcome"], "done", "{receipts:?}");
    assert_eq!(
        last["notes"], "git_action.merged_locally_no_pr",
        "{receipts:?}"
    );
    assert_eq!(
        git(&repo, &["show", "main:change.txt"]),
        "LITE-DELIVERY-MARKER",
        "{run}"
    );
    let repairs = repair_prompts(&home);
    assert_eq!(repairs.len(), 1, "{repairs:?}");
    let note = &repairs[0];
    assert!(
        note.contains("Tamma's done checks failed on this change before delivery"),
        "{note}"
    );
    assert!(note.contains("- tests_on_head: "), "{note}");
    assert!(run.get("brain_pending").is_none(), "{run}");
}

/// When the repairs do not fix it and the checks keep failing, the Brain asks the person once
/// the loop budget is spent (`max_loops` 4: two rounds of two loops each, as the cell counts
/// them). The question the person sees carries what failed, added on this computer; the Brain
/// never received it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lite_change_still_failing_its_done_checks_asks_the_person_with_what_failed() {
    let twist = LiteTwist {
        fail_premerge: true,
        ..LiteTwist::default()
    };
    let (run, receipts, repo, home) =
        lite_delivery_run(false, json!({"verdict":"approve"}), twist).await;
    let failures = receipts
        .iter()
        .filter(|r| r["notes"] == "git_action.premerge_failed")
        .count();
    assert_eq!(failures, 3, "{receipts:?}");
    let repairs = repair_prompts(&home);
    assert_eq!(repairs.len(), 2);
    assert_eq!(git(&repo, &["show", "main:change.txt"]), "before", "{run}");
    let waits = run["brain_pending"].as_array().cloned().unwrap_or_default();
    assert_eq!(waits.len(), 1, "{run}");
    assert_eq!(waits[0]["reason_code"], "done_checks_failed", "{run}");
    let question = waits[0]["question"].as_str().unwrap();
    assert!(
        question.contains("Allow one more repair round?"),
        "{question}"
    );
    assert!(
        question.contains("Tamma's done checks failed on this change before delivery"),
        "{question}"
    );
    assert!(question.contains("- tests_on_head: "), "{question}");
    // What failed stayed on this computer: no receipt carries it.
    assert!(
        receipts
            .iter()
            .all(|r| !r.to_string().contains("tests_on_head")),
        "{receipts:?}"
    );
}

/// The commit card can wait for the person. A file written into the worktree while it waits is
/// never committed: the commit compares the tree it records with the checked tree, refuses,
/// and the local merge fails visibly with nothing landed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lite_edit_made_while_the_commit_card_waits_is_not_committed() {
    let twist = LiteTwist {
        edit_at_commit_card: true,
        ..LiteTwist::default()
    };
    let (run, receipts, repo, _home) =
        lite_delivery_run(false, json!({"verdict":"approve"}), twist).await;
    let last = receipts.last().unwrap();
    assert_eq!(last["status"], "failed", "{receipts:?}");
    assert_eq!(last["notes"], "git_action.failed", "{receipts:?}");
    assert_eq!(git(&repo, &["show", "main:change.txt"]), "before", "{run}");
    assert_eq!(
        git(&repo, &["ls-tree", "--name-only", "main", "late.txt"]),
        ""
    );
    let run_branches = git(&repo, &["branch", "--list", "--format=%(refname:short)"]);
    for branch in run_branches.lines() {
        assert_eq!(
            git(&repo, &["ls-tree", "--name-only", branch, "late.txt"]),
            "",
            "{branch} holds the unchecked file"
        );
    }
}

/// A check that writes a non-ignored file (coverage output, say) changes the worktree after
/// the tree it ran on. Verify still passes, but the local merge refuses to commit a tree that
/// was never checked: it fails with `git_action.failed` and nothing lands. It refuses before
/// the commit card, so the person (who here refuses every commit card) is never asked to
/// approve a commit that could not be made.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lite_check_that_writes_a_file_is_not_delivered() {
    let twist = LiteTwist {
        check_writes_file: true,
        deny_commit: true,
        ..LiteTwist::default()
    };
    let (run, receipts, repo, _home) =
        lite_delivery_run(false, json!({"verdict":"approve"}), twist).await;
    assert!(
        receipts.iter().any(|r| r["tests_passed"] == true),
        "{receipts:?}"
    );
    let last = receipts.last().unwrap();
    assert_eq!(last["status"], "failed", "{receipts:?}");
    assert_eq!(last["notes"], "git_action.failed", "{receipts:?}");
    assert_eq!(git(&repo, &["show", "main:change.txt"]), "before", "{run}");
    assert_eq!(
        git(&repo, &["ls-tree", "--name-only", "main", "coverage.txt"]),
        ""
    );
}

/// Closing the daemon while a cloud run is waiting on an unanswered check card is an
/// interruption all the way through (never a failure or a person's cancel):
/// - `brain.run.start` (real `ipc/brain.rs` observer) records `brain_runs.status = "interrupted"`
///   (`last_error_code = "BRAIN.STOPPING"`) and leaves `workflows.status = "running"`; after
///   reopening, startup recovery resumes the run and lands the change.
/// - `workflow.start` (the chat polling path) likewise leaves `workflows.status = "running"` on
///   shutdown and continues automatically after reopening.
/// - A person's explicit `brain.run.cancel` still ends as `"cancelled"` and stays `"cancelled"`
///   after reopening.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cloud_run_shutdown_on_unanswered_check_card_resumes_after_restart_and_person_cancel_stays_cancelled(
) {
    use tamma_brain_client::mock::MockBrain;
    use tamma_brain_client::protocol::{ExactCall, Role};

    const MARKER: &str = "SHUTDOWN-RESUME-MARKER";
    const SEAT_JWT: &str = "h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s";

    let make_stages = || -> Vec<(String, Role, Vec<ExactCall>)> {
        let all: Vec<(String, Role, Vec<ExactCall>)> =
            serde_json::from_str(include_str!("fixtures/issue-to-pr.json")).unwrap();
        all.into_iter()
            .filter(|(_, role, _)| *role != Role::Planner)
            .collect()
    };

    let read_persisted_states =
        |home: &Home, run_id: &str, wf_id: &str| -> (String, Option<String>, String) {
            let brain_db =
                rusqlite::Connection::open(home.root.path().join("brain/brain.sqlite")).unwrap();
            let (brain_status, brain_err): (String, Option<String>) = brain_db
                .query_row(
                    "SELECT status, last_error_code FROM brain_runs WHERE run_id = ?1",
                    rusqlite::params![run_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            let wf_db =
                rusqlite::Connection::open(home.root.path().join("workflows/workflows.sqlite"))
                    .unwrap();
            let wf_status: String = wf_db
                .query_row(
                    "SELECT status FROM workflows WHERE workflow_id = ?1",
                    rusqlite::params![wf_id],
                    |r| r.get(0),
                )
                .unwrap();
            (brain_status, brain_err, wf_status)
        };

    // --- Part A: `brain.run.start` (real `ipc/brain.rs` observer) -> shutdown -> reopen -> complete ---
    {
        let mock = MockBrain::start(SEAT_JWT, MARKER).await.unwrap();
        let stages = make_stages();
        let stage_refs: Vec<(&str, Role, Vec<ExactCall>)> = stages
            .iter()
            .map(|(id, role, calls)| (id.as_str(), *role, calls.clone()))
            .collect();
        mock.set_playbook("bugfix-fast", stage_refs, MARKER);

        let home = Home::new();
        let verify = "require('node:assert/strict').equal(require('fs').readFileSync('change.txt','utf8'),'SHUTDOWN-RESUME-MARKER');";
        let repo = project(&home, &[("change.txt", "before"), ("verify.js", verify)]);

        let mut cfg1 = home.config();
        cfg1.brain.url_override = Some(mock.url());
        let daemon1 = tammad::start(cfg1).await.unwrap();
        let mut c1 = client(&daemon1).await;
        let registered = call(&mut c1, "project.add", json!({"path": repo})).await;
        let pid = registered["project_id"].as_str().unwrap().to_owned();
        fake_provider::register_pair(
            &mut c1,
            home.dir.path(),
            &pid,
            json!({"rules":[
                {"match":"## implement","files":{"change.txt":MARKER}},
                {"match":"## verify","reply":{"summary":MARKER}},
                {"match":"## review","reply":{"verdict":"approve"}}
            ]}),
            "claude",
        )
        .await;
        call(
            &mut c1,
            "brain.configure",
            json!({"tamma_ai_enabled": true}),
        )
        .await;
        call(&mut c1, "brain.workflow_consent", json!({})).await;
        call(
            &mut c1,
            "brain.auth.set_session",
            json!({"seat_jwt": SEAT_JWT, "auto_register_device": true}),
        )
        .await;
        call(&mut c1, "governance.dial.set", json!({"value": 94})).await;
        call(
            &mut c1,
            "governance.action_override.set",
            json!({
                "action_id": "test.run.unsandboxed_modified",
                "level": 85,
                "acknowledged": tamma_workflows::policy::ALWAYS_ASK_WARNING_ACK,
            }),
        )
        .await;
        confirm_test_command(&mut c1, &repo, &["node", "verify.js"]).await;

        let started = call(
            &mut c1,
            "brain.run.start",
            json!({
                "workflow_id": "bugfix-fast",
                "issue": {"title": "Fix change.txt", "summary": "Write the marker"},
                "wait": false,
            }),
        )
        .await;
        let run_id = started["run_id"].as_str().unwrap().to_owned();
        let local_wf = started["local_workflow_id"].as_str().unwrap().to_owned();

        // Wait until the unconfined `shell.run.local` computer-only check card opens.
        let card_deadline = Instant::now() + Duration::from_secs(30);
        let stale_card_id = loop {
            assert!(
                Instant::now() < card_deadline,
                "computer_only check card never opened before shutdown: {}",
                status(&mut c1, &local_wf).await
            );
            let inbox = call(
                &mut c1,
                "task.inbox",
                json!({"workflow_id": local_wf, "state": "pending"}),
            )
            .await;
            if let Some(t) = inbox["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["subject"]["computer_only"] == true)
            {
                break t["task_id"].as_str().unwrap().to_owned();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        };

        // Close the daemon while the card is still open and unanswered.
        drop(c1);
        tokio::time::timeout(Duration::from_secs(15), daemon1.shutdown())
            .await
            .expect("daemon1.shutdown() must return promptly with an open inline card");

        let (brain_status, brain_err, wf_status) = read_persisted_states(&home, &run_id, &local_wf);
        assert_eq!(
            brain_status, "interrupted",
            "shutdown must record brain_runs.status = interrupted (not cancelled/failed), err={brain_err:?}"
        );
        assert_eq!(
            brain_err.as_deref(),
            Some("BRAIN.STOPPING"),
            "shutdown must record BRAIN.STOPPING"
        );
        assert_eq!(
            wf_status, "running",
            "real ipc/brain.rs observer must leave workflows.status = running on shutdown (not failed/cancelled)"
        );

        // Reopen on the same home: recovery retires the stale card and continues the cloud run.
        let mut cfg2 = home.config();
        cfg2.brain.url_override = Some(mock.url());
        let daemon2 = tammad::start(cfg2).await.unwrap();
        let mut c2 = client(&daemon2).await;
        let resume_deadline = Instant::now() + Duration::from_secs(45);
        let mut answered = Vec::new();
        let final_run = loop {
            let run = status(&mut c2, &local_wf).await;
            if run["status"] != "running" || Instant::now() > resume_deadline {
                break run;
            }
            let inbox = call(
                &mut c2,
                "task.inbox",
                json!({"workflow_id": local_wf, "state": "pending"}),
            )
            .await;
            if let Some(task) = acceptable(&inbox) {
                let tid = task["task_id"].as_str().unwrap().to_owned();
                assert_ne!(
                    tid, stale_card_id,
                    "stale pre-shutdown card must be retired by recovery, not answered after reopen"
                );
                if !answered.contains(&tid) {
                    answered.push(tid.clone());
                    accept(&mut c2, task, &format!("resume-accept-{tid}")).await;
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        daemon2.shutdown().await;
        assert_eq!(
            final_run["status"], "completed",
            "reopened cloud run must continue and complete after shutdown: {final_run}"
        );
        assert_eq!(git(&repo, &["show", "main:change.txt"]), MARKER);
    }

    // --- Part B: `workflow.start` (chat polling path) -> shutdown -> reopen -> complete ---
    {
        let mock = MockBrain::start(SEAT_JWT, MARKER).await.unwrap();
        let stages = make_stages();
        let stage_refs: Vec<(&str, Role, Vec<ExactCall>)> = stages
            .iter()
            .map(|(id, role, calls)| (id.as_str(), *role, calls.clone()))
            .collect();
        mock.set_playbook("bugfix-fast", stage_refs, MARKER);

        let home = Home::new();
        let verify = "require('node:assert/strict').equal(require('fs').readFileSync('change.txt','utf8'),'SHUTDOWN-RESUME-MARKER');";
        let repo = project(&home, &[("change.txt", "before"), ("verify.js", verify)]);
        git(&repo, &["checkout", "-q", "-b", "side"]);

        let mut cfg1 = home.config();
        cfg1.brain.url_override = Some(mock.url());
        let daemon1 = tammad::start(cfg1).await.unwrap();
        let mut c1 = client(&daemon1).await;
        let registered = call(&mut c1, "project.add", json!({"path": repo})).await;
        let pid = registered["project_id"].as_str().unwrap().to_owned();
        fake_provider::register_pair(
            &mut c1,
            home.dir.path(),
            &pid,
            json!({"rules":[
                {"match":"## implement","files":{"change.txt":MARKER}},
                {"match":"## verify","reply":{"summary":MARKER}},
                {"match":"## review","reply":{"verdict":"approve"}}
            ]}),
            "claude",
        )
        .await;
        call(
            &mut c1,
            "brain.configure",
            json!({"tamma_ai_enabled": true}),
        )
        .await;
        call(&mut c1, "brain.workflow_consent", json!({})).await;
        call(
            &mut c1,
            "brain.auth.set_session",
            json!({"seat_jwt": SEAT_JWT, "auto_register_device": true}),
        )
        .await;
        call(&mut c1, "governance.dial.set", json!({"value": 94})).await;
        call(
            &mut c1,
            "governance.action_override.set",
            json!({
                "action_id": "test.run.unsandboxed_modified",
                "level": 85,
                "acknowledged": tamma_workflows::policy::ALWAYS_ASK_WARNING_ACK,
            }),
        )
        .await;
        confirm_test_command(&mut c1, &repo, &["node", "verify.js"]).await;

        let started = call(
            &mut c1,
            "workflow.start",
            json!({
                "definition_id": "tamma-ai.bugfix-fast",
                "project_id": pid,
                "brief": "Fix the project",
                "wait": false,
                "base_ref": "main",
                "test_command": ["node", "verify.js"],
            }),
        )
        .await;
        let wf_id = started["workflow_id"].as_str().unwrap().to_owned();

        let card_deadline = Instant::now() + Duration::from_secs(30);
        loop {
            assert!(
                Instant::now() < card_deadline,
                "chat-path computer_only check card never opened: {}",
                status(&mut c1, &wf_id).await
            );
            let inbox = call(
                &mut c1,
                "task.inbox",
                json!({"workflow_id": wf_id, "state": "pending"}),
            )
            .await;
            if inbox["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["subject"]["computer_only"] == true)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let wf_snap = status(&mut c1, &wf_id).await;
        let run_id = wf_snap["outputs"]["cloud_binding"]["run_id"]
            .as_str()
            .expect("cloud_binding.run_id must be recorded")
            .to_owned();

        drop(c1);
        tokio::time::timeout(Duration::from_secs(15), daemon1.shutdown())
            .await
            .expect("daemon1.shutdown() must return promptly on chat-path cloud run");

        let (brain_status, brain_err, wf_status) = read_persisted_states(&home, &run_id, &wf_id);
        assert_eq!(brain_status, "interrupted", "err={brain_err:?}");
        assert_eq!(brain_err.as_deref(), Some("BRAIN.STOPPING"));
        assert_eq!(
            wf_status, "running",
            "chat polling path must leave workflows.status = running on shutdown"
        );

        let mut cfg2 = home.config();
        cfg2.brain.url_override = Some(mock.url());
        let daemon2 = tammad::start(cfg2).await.unwrap();
        let mut c2 = client(&daemon2).await;
        let resume_deadline = Instant::now() + Duration::from_secs(45);
        let mut answered = Vec::new();
        let final_run = loop {
            let run = status(&mut c2, &wf_id).await;
            if run["status"] != "running" || Instant::now() > resume_deadline {
                break run;
            }
            let inbox = call(
                &mut c2,
                "task.inbox",
                json!({"workflow_id": wf_id, "state": "pending"}),
            )
            .await;
            if let Some(task) = acceptable(&inbox) {
                let tid = task["task_id"].as_str().unwrap().to_owned();
                if !answered.contains(&tid) {
                    answered.push(tid.clone());
                    accept(&mut c2, task, &format!("chat-resume-accept-{tid}")).await;
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        daemon2.shutdown().await;
        assert_eq!(
            final_run["status"], "completed",
            "chat-path cloud run must continue and complete after restart: {final_run}"
        );
        assert_eq!(git(&repo, &["show", "main:change.txt"]), MARKER);
    }

    // --- Part C: person's `brain.run.cancel` still ends as `"cancelled"` and stays cancelled ---
    {
        let mock = MockBrain::start(SEAT_JWT, MARKER).await.unwrap();
        let stages = make_stages();
        let stage_refs: Vec<(&str, Role, Vec<ExactCall>)> = stages
            .iter()
            .map(|(id, role, calls)| (id.as_str(), *role, calls.clone()))
            .collect();
        mock.set_playbook("bugfix-fast", stage_refs, MARKER);

        let home = Home::new();
        let verify = "require('node:assert/strict').equal(require('fs').readFileSync('change.txt','utf8'),'SHUTDOWN-RESUME-MARKER');";
        let repo = project(&home, &[("change.txt", "before"), ("verify.js", verify)]);

        let mut cfg1 = home.config();
        cfg1.brain.url_override = Some(mock.url());
        let daemon1 = tammad::start(cfg1).await.unwrap();
        let mut c1 = client(&daemon1).await;
        let registered = call(&mut c1, "project.add", json!({"path": repo})).await;
        let pid = registered["project_id"].as_str().unwrap().to_owned();
        fake_provider::register_pair(
            &mut c1,
            home.dir.path(),
            &pid,
            json!({"rules":[
                {"match":"## implement","files":{"change.txt":MARKER}},
                {"match":"## verify","reply":{"summary":MARKER}},
                {"match":"## review","reply":{"verdict":"approve"}}
            ]}),
            "claude",
        )
        .await;
        call(
            &mut c1,
            "brain.configure",
            json!({"tamma_ai_enabled": true}),
        )
        .await;
        call(&mut c1, "brain.workflow_consent", json!({})).await;
        call(
            &mut c1,
            "brain.auth.set_session",
            json!({"seat_jwt": SEAT_JWT, "auto_register_device": true}),
        )
        .await;
        call(&mut c1, "governance.dial.set", json!({"value": 94})).await;
        call(
            &mut c1,
            "governance.action_override.set",
            json!({
                "action_id": "test.run.unsandboxed_modified",
                "level": 85,
                "acknowledged": tamma_workflows::policy::ALWAYS_ASK_WARNING_ACK,
            }),
        )
        .await;
        confirm_test_command(&mut c1, &repo, &["node", "verify.js"]).await;

        let started = call(
            &mut c1,
            "brain.run.start",
            json!({
                "workflow_id": "bugfix-fast",
                "issue": {"title": "Cancel this run", "summary": "Person cancels while waiting"},
                "wait": false,
            }),
        )
        .await;
        let run_id = started["run_id"].as_str().unwrap().to_owned();
        let local_wf = started["local_workflow_id"].as_str().unwrap().to_owned();

        let card_deadline = Instant::now() + Duration::from_secs(30);
        loop {
            assert!(
                Instant::now() < card_deadline,
                "card never opened for cancel test"
            );
            let inbox = call(
                &mut c1,
                "task.inbox",
                json!({"workflow_id": local_wf, "state": "pending"}),
            )
            .await;
            if inbox["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["subject"]["computer_only"] == true)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        call(&mut c1, "brain.run.cancel", json!({"run_id": run_id})).await;

        let cancel_deadline = Instant::now() + Duration::from_secs(15);
        let settled_wf = loop {
            let run = status(&mut c1, &local_wf).await;
            if run["status"] != "running" || Instant::now() > cancel_deadline {
                break run;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        assert_eq!(
            settled_wf["status"], "cancelled",
            "person's brain.run.cancel must end workflow as cancelled: {settled_wf}"
        );
        drop(c1);
        daemon1.shutdown().await;

        let (brain_status, _, wf_status) = read_persisted_states(&home, &run_id, &local_wf);
        assert_eq!(brain_status, "cancelled");
        assert_eq!(wf_status, "cancelled");

        // Reopen: a person-cancelled run must NEVER resume.
        let mut cfg2 = home.config();
        cfg2.brain.url_override = Some(mock.url());
        let daemon2 = tammad::start(cfg2).await.unwrap();
        let mut c2 = client(&daemon2).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        let after_reopen = status(&mut c2, &local_wf).await;
        daemon2.shutdown().await;
        assert_eq!(
            after_reopen["status"], "cancelled",
            "person-cancelled run must remain cancelled after reopen: {after_reopen}"
        );
        assert_eq!(git(&repo, &["show", "main:change.txt"]), "before");
    }
}
