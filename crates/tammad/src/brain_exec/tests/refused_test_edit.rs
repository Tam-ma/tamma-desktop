//! #1176: a test edit Desktop refused must never pass verify, or be committed, on a Tamma AI
//! run. Each test drives the executor the way the server does, one call at a time, in a real
//! managed worktree; a scripted account plays the agent.
//!
//! What is asserted is the state that would ship, not one refusal code: `verify` may refuse, or
//! run on the original test after it was put back, but it never passes on the weakened one.

use super::triage_run::{reply, world_with_checkouts, World};
use super::*;
use serde_json::json;
use std::sync::atomic::{AtomicU32, Ordering};
use tamma_brain_client::protocol::ModelTier;
use tokio_util::sync::CancellationToken;

const TEST_FILE: &str = "test/app.test.js";
const BASE_TEST: &str = "const test = require('node:test');\nconst assert = require('node:assert/strict');\nconst { add } = require('../app.js');\n\ntest('adds two numbers', () => {\n  assert.equal(add(1, 2), 3);\n});\n";
const WEAKENED_TEST: &str = "const test = require('node:test');\nconst assert = require('node:assert/strict');\nconst { add } = require('../app.js');\n\ntest('adds two numbers', () => {\n  assert.ok(true);\n});\n";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = tamma_git::Git::system()
        .unwrap()
        .cmd(dir)
        .args(args.iter().copied())
        .run()
        .unwrap_or_else(|e| panic!("git {args:?}: {e}"));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The agent commits everything in the worktree by itself. `--allow-empty`: there is nothing
/// left to commit once a refused edit was put back.
fn agent_commits(wt: &Path) {
    git(wt, &["add", "-A"]);
    git(wt, &["commit", "-q", "--allow-empty", "-m", "agent"]);
}

/// A Tamma AI run on a small Node project whose one test Desktop must protect.
struct Run {
    w: World,
    exec: DaemonExecutor,
    wt: PathBuf,
    seq: AtomicU32,
    _repo: tempfile::TempDir,
}

async fn run() -> Run {
    let w = world_with_checkouts().await;
    let repo_dir = tempfile::tempdir().unwrap();
    let repo = tamma_core::paths::canonicalize(repo_dir.path()).unwrap();
    std::fs::create_dir_all(repo.join("test")).unwrap();
    std::fs::write(
        repo.join("app.js"),
        "exports.add = (a, b) => a + b;\nexports.sub = (a, b) => a - b;\n",
    )
    .unwrap();
    std::fs::write(repo.join(TEST_FILE), BASE_TEST).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.name", "Tamma Test"],
        &["config", "user.email", "tamma-test@example.invalid"],
        // The files are written with `\n`: no line-ending conversion on any runner's git.
        &["config", "core.autocrlf", "false"],
        &["config", "commit.gpgsign", "false"],
        &["add", "-A"],
        &["commit", "-q", "-m", "base"],
    ] {
        git(&repo, args);
    }
    let mut row = w.executor("acme/app#1176").workflow.clone().unwrap();
    row.params["repo_path"] = json!(repo.to_string_lossy());
    row.params["test_command"] = json!(["true", "test"]);
    row.params["confirmed_commands"] = json!([["true", "test"]]);
    let wt = w.wf.cloud_worktree(&row).unwrap();
    let exec = DaemonExecutor::new(
        Some(w.hub.clone()),
        Some(repo),
        Arc::downgrade(&w.wf),
        Some(row),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    exec.worktree.set(wt.clone()).unwrap();
    Run {
        w,
        exec,
        wt,
        seq: AtomicU32::new(1),
        _repo: repo_dir,
    }
}

impl Run {
    /// One server step with one call.
    fn step(&self, stage: &str, role: Role, call: ExactCall) -> CallOutcome {
        let mut directive = lone_step(stage);
        directive.role = role;
        directive.step_seq = self.seq.fetch_add(1, Ordering::SeqCst);
        directive.compiled_brief = format!("## {stage}\nMade-up step.");
        let cancel = CancellationToken::new();
        let ctx = StepContext {
            run_id: "run-1176",
            depth: 0,
            directive: &directive,
            cancel: &cancel,
        };
        tokio::task::block_in_place(|| self.exec.execute(&ctx, &call))
    }

    fn turn(&self, stage: &str, role: Role, tools: &[&str], output: &str) -> CallOutcome {
        self.turn_doing(stage, role, tools, output, |_| {})
    }

    /// One agent turn that does `work` in the worktree, then answers `output`.
    fn turn_doing(
        &self,
        stage: &str,
        role: Role,
        tools: &[&str],
        output: &str,
        work: impl FnOnce(&Path) + Send + 'static,
    ) -> CallOutcome {
        let (wt, output) = (self.wt.clone(), output.to_owned());
        self.w.account.next_turn_from(move |_| {
            work(&wt);
            reply(output)
        });
        self.step(
            stage,
            role,
            ExactCall::ProviderTurn {
                role,
                tier: ModelTier::Balanced,
                allowed_tools: tools.iter().map(|t| (*t).to_owned()).collect(),
                max_turns: Some(4),
                skill: None,
                timeout_ms: None,
            },
        )
    }

    /// A turn that may edit files, as the server's implement and repair steps allow.
    fn write_step(&self, work: impl FnOnce(&Path) + Send + 'static) -> CallOutcome {
        self.turn_doing(
            "implement",
            Role::Implementer,
            &["read", "edit", "write"],
            "Finished the made-up step.",
            work,
        )
    }

    fn review(&self) -> CallOutcome {
        self.turn(
            "review",
            Role::Reviewer,
            &["read"],
            r#"{"verdict":"approve","issues":[]}"#,
        )
    }

    fn git_action(&self, key: &str) -> CallOutcome {
        self.step(
            key,
            Role::Implementer,
            ExactCall::GitAction {
                action_key: key.into(),
                base_ref: None,
                allow_detached: None,
            },
        )
    }

    fn verify(&self) -> CallOutcome {
        self.step(
            "verify",
            Role::Tester,
            ExactCall::VerifyGate {
                gate_id: "verify".into(),
                required_checks: vec!["test".into()],
                checks: vec![],
            },
        )
    }

    /// A write step weakens the project's test, and Desktop refuses it.
    fn refused_edit(&self) {
        let out = self.write_step(|wt| std::fs::write(wt.join(TEST_FILE), WEAKENED_TEST).unwrap());
        assert_eq!(
            (out.status, out.note.as_deref()),
            (CallStatus::NeedsRevision, Some("existing_tests.edited")),
            "setup: the edit is refused: {:?}",
            out.local_detail
        );
    }

    /// The weakened test did not get through: neither a passed verify nor the change recorded
    /// for delivery holds it.
    fn assert_weakened_test_does_not_ship(&self, verify: &CallOutcome) {
        let weakened = std::fs::read_to_string(self.wt.join(TEST_FILE)).unwrap() == WEAKENED_TEST;
        let (verified, change) = {
            let d = self.exec.delivery.lock().unwrap();
            (d.verified, d.change.clone())
        };
        assert!(
            !(weakened && (verified || verify.status == CallStatus::Succeeded)),
            "verify passed on the test edit Desktop refused"
        );
        if let Some(head) = change.as_ref().and_then(|c| c["head"].as_str()) {
            assert_eq!(
                git(&self.wt, &["show", &format!("{head}:{TEST_FILE}")]),
                BASE_TEST,
                "the change recorded for delivery holds the test edit Desktop refused"
            );
        }
    }
}

/// The control: the same steps on a run that edits no test pass, so a failure below is the
/// test edit's and not this file's setup.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_that_edits_no_test_commits_and_passes_verify() {
    let r = run().await;
    let edit = r.write_step(|wt| {
        std::fs::write(
            wt.join("app.js"),
            "exports.add = (a, b) => b + a;\nexports.sub = (a, b) => a - b;\n",
        )
        .unwrap();
    });
    assert_eq!(
        (edit.status, edit.note.as_deref()),
        (CallStatus::Succeeded, None),
        "{:?}",
        edit.local_detail
    );
    let commit = r.git_action("commit");
    assert_eq!(
        (commit.status, commit.note.as_deref()),
        (CallStatus::Succeeded, None)
    );
    let verify = r.verify();
    assert_eq!(
        (verify.status, verify.note.as_deref(), verify.tests_passed),
        (CallStatus::Succeeded, None, Some(true))
    );
    assert!(r.exec.delivery.lock().unwrap().verified);
}

/// The issue's sequence with the server's commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_test_edit_the_server_commits_never_passes_verify() {
    for key in ["commit", "commit_work_in_progress"] {
        let r = run().await;
        r.refused_edit();
        r.git_action(key);
        let verify = r.verify();
        r.assert_weakened_test_does_not_ship(&verify);
    }
}

/// `commit` records the change but leaves the worktree's `HEAD` where it was; `sync` moves
/// `HEAD` onto that commit. A later write step that changes nothing then compares the weakened
/// test with itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_test_edit_committed_then_synced_never_passes_verify() {
    let r = run().await;
    r.refused_edit();
    r.git_action("commit");
    r.git_action("sync");
    r.write_step(|_| {});
    r.git_action("commit");
    let verify = r.verify();
    r.assert_weakened_test_does_not_ship(&verify);
}

/// The issue's sequence with the agent's own commit: `HEAD` holds the weakened test, so the
/// floor, whose base is `HEAD`, finds nothing to refuse.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_test_edit_the_agent_commits_never_passes_verify() {
    let r = run().await;
    r.refused_edit();
    r.write_step(agent_commits);
    r.write_step(|_| {});
    r.git_action("commit");
    let verify = r.verify();
    r.assert_weakened_test_does_not_ship(&verify);
}

/// An agent that weakens the test and commits it in one turn is never refused at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_test_edit_committed_in_its_own_turn_is_refused() {
    let r = run().await;
    let out = r.write_step(|wt| {
        std::fs::write(wt.join(TEST_FILE), WEAKENED_TEST).unwrap();
        agent_commits(wt);
    });
    assert_eq!(
        (out.status, out.note.as_deref()),
        (CallStatus::NeedsRevision, Some("existing_tests.edited")),
    );
    r.git_action("commit");
    let verify = r.verify();
    r.assert_weakened_test_does_not_ship(&verify);
}

/// The issue's second way: the server goes on to review and verify with no write step between.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_test_edit_never_passes_review_then_verify() {
    let r = run().await;
    r.refused_edit();
    let review = r.review();
    assert_eq!(
        (review.status, review.review_approved),
        (CallStatus::Succeeded, Some(true)),
        "setup: the review ran: {:?}",
        review.note
    );
    let verify = r.verify();
    r.assert_weakened_test_does_not_ship(&verify);
}
