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
    /// The person's checkout, whose `main` is the run's base branch.
    repo: PathBuf,
    seq: AtomicU32,
    _repo: tempfile::TempDir,
}

async fn run() -> Run {
    run_with(&[]).await
}

/// [`run`] on a project that also holds `files` at the base.
async fn run_with(files: &[(&str, &str)]) -> Run {
    let w = world_with_checkouts().await;
    w.wf.governance_action_override_set(
        json!({
            "action_id": "test.run.unsandboxed_modified",
            "level": 85,
            "acknowledged": tamma_workflows::policy::ALWAYS_ASK_WARNING_ACK,
        }),
        "desktop",
    )
    .unwrap();
    let repo_dir = tempfile::tempdir().unwrap();
    let repo = tamma_core::paths::canonicalize(repo_dir.path()).unwrap();
    std::fs::create_dir_all(repo.join("test")).unwrap();
    std::fs::write(
        repo.join("app.js"),
        "exports.add = (a, b) => a + b;\nexports.sub = (a, b) => a - b;\n",
    )
    .unwrap();
    std::fs::write(repo.join(TEST_FILE), BASE_TEST).unwrap();
    for (path, text) in files {
        std::fs::write(repo.join(path), text).unwrap();
    }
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
        Some(repo.clone()),
        Arc::downgrade(&w.wf),
        Some(row),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    exec.worktree.set(wt.clone()).unwrap();
    Run {
        w,
        exec,
        wt,
        repo,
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
        // Explicit test-fixture opt-in for unsandboxed `world_with_checkouts()` runners (Linux CI
        // without user namespaces, Windows, or sandbox-less test worlds).
        let _approver = {
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let stop_bg = stop.clone();
            let wf_bg = self.w.wf.clone();
            let wid = self
                .exec
                .workflow
                .as_ref()
                .map(|r| r.workflow_id.clone())
                .unwrap_or_default();
            let handle = std::thread::spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    if let Ok(inbox) =
                        wf_bg.task_inbox(json!({"workflow_id": wid, "state": "pending"}))
                    {
                        if let Some(tasks) = inbox["tasks"].as_array() {
                            for t in tasks {
                                if t["subject"]["computer_only"] == true {
                                    if let (Some(tid), Some(rev)) =
                                        (t["task_id"].as_str(), t["revision"].as_i64())
                                    {
                                        let _ = wf_bg.task_respond(
                                            json!({
                                                "task_id": tid,
                                                "expected_revision": rev,
                                                "command_id": format!("win-check-{tid}"),
                                                "response": "accept",
                                                "wait": false
                                            }),
                                            "local:test",
                                        );
                                    }
                                }
                            }
                        }
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            });
            struct StopOnDrop(
                Arc<std::sync::atomic::AtomicBool>,
                Option<std::thread::JoinHandle<()>>,
            );
            impl Drop for StopOnDrop {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::Relaxed);
                    if let Some(h) = self.1.take() {
                        let _ = h.join();
                    }
                }
            }
            StopOnDrop(stop, Some(handle))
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

    /// A sync that succeeds. One that stops also says `changed: false`, so its status and note
    /// come first, and what it told this computer is shown.
    #[track_caller]
    fn sync_done(&self) -> CallOutcome {
        let out = self.git_action("sync");
        assert_eq!(
            status_and_note(&out),
            DONE,
            "changed: {:?}, detail: {:?}",
            out.changed,
            out.local_detail
        );
        out
    }

    /// [`Self::sync_done`] that did, or did not, change what the run is verified against.
    #[track_caller]
    fn sync(&self, changed: bool) -> CallOutcome {
        let out = self.sync_done();
        assert_eq!(
            out.changed,
            Some(changed),
            "{:?}, detail: {:?}",
            status_and_note(&out),
            out.local_detail
        );
        out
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
            (CallStatus::NeedsRevision, Some("existing_tests_edited")),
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
    r.sync_done();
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
        (CallStatus::NeedsRevision, Some("existing_tests_edited")),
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

/// What the project's test holds on the base branch after someone else changed it.
const UPSTREAM_TEST: &str = "const test = require('node:test');\nconst assert = require('node:assert/strict');\nconst { add } = require('../app.js');\n\ntest('adds two numbers', () => {\n  assert.equal(add(20, 22), 42);\n});\n";

impl Run {
    fn test_on_disk(&self) -> String {
        std::fs::read_to_string(self.wt.join(TEST_FILE)).unwrap()
    }

    /// The test as the change recorded for delivery holds it.
    fn delivered_test(&self) -> String {
        let change = self.exec.delivery.lock().unwrap().change.clone();
        let head = change.expect("a change is recorded")["head"]
            .as_str()
            .unwrap()
            .to_owned();
        git(&self.wt, &["show", &format!("{head}:{TEST_FILE}")])
    }

    /// Another executor on the same run, with nothing in memory: Tamma restarted.
    fn restart(&mut self) {
        let row = self.exec.workflow.clone();
        self.exec = self.executor(row);
    }

    fn executor(&self, row: Option<WorkflowRow>) -> DaemonExecutor {
        let exec = DaemonExecutor::new(
            Some(self.w.hub.clone()),
            Some(self.repo.clone()),
            Arc::downgrade(&self.w.wf),
            row,
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        exec.worktree.set(self.wt.clone()).unwrap();
        exec
    }

    fn edits_app(&self) -> CallOutcome {
        self.write_step(|wt| {
            std::fs::write(
                wt.join("app.js"),
                "exports.add = (a, b) => b + a;\nexports.sub = (a, b) => a - b;\n",
            )
            .unwrap();
        })
    }

    /// The contents of `path` in every worktree Tamma kept before it put files back.
    fn kept_copies(&self, path: &str) -> Vec<String> {
        git(
            &self.wt,
            &["for-each-ref", "--format=%(refname)", "refs/tamma/cp/"],
        )
        .lines()
        .filter(|name| name.ends_with("/before"))
        .map(|name| git(&self.wt, &["show", &format!("{name}:{path}")]))
        .collect()
    }

    fn blob(&self, bytes: &[u8]) -> String {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), bytes).unwrap();
        let path = file.path().to_string_lossy().into_owned();
        let args = ["hash-object", "-w", "--no-filters", "--", &path];
        git(&self.wt, &args).trim().to_owned()
    }

    /// A finished coding run of this work run whose review approved the test file as `text`.
    fn approve_test_change(&self, text: &str) {
        self.approve_change(TEST_FILE, text);
    }

    /// A coding run that starts in the worktree as it is now, and whose review approves `path`
    /// as `text`. It records its start as the real one does: `HEAD`, and what differs from it.
    fn approve_change(&self, path: &str, text: &str) {
        let n = self.seq.fetch_add(1, Ordering::SeqCst);
        let dirty = !git(&self.wt, &["status", "--porcelain", "--", path]).is_empty();
        let before = std::fs::read(self.wt.join(path)).ok();
        let before: Vec<_> = dirty
            .then(|| json!([path, before.map(|bytes| self.blob(&bytes))]))
            .into_iter()
            .collect();
        let sha = format!("{n:064}");
        let facts = json!({
            "base_oid": git(&self.wt, &["rev-parse", "HEAD"]).trim(),
            "pre_run_recorded": true,
            "base_tracked_snapshot": before,
            "approved_red_changes": [{"sha256": sha, "reason": "AC-1 changes the sum"}],
            "red_snapshots": [{"sha256": sha, "files": [[path, self.blob(text.as_bytes())]]}],
        });
        let child = format!("child-{n}");
        let db = rusqlite::Connection::open(&self.w.workflows_db).unwrap();
        db.execute(
            "INSERT INTO dev_runs(run_id,kind,workflow_id,engine,work_workflow_id,project_id,thread_id,
                wire_thread_id,origin,status,phase,stage,waiting_for,started_at_ms,updated_at_ms)
             VALUES (?1,'coding','desktop-coding','brain',?2,'shop','t','wire',
                'issue','completed','done','self_review','step',?3,?3)",
            rusqlite::params![
                child,
                self.exec.workflow.as_ref().unwrap().workflow_id,
                n
            ],
        )
        .unwrap();
        db.execute(
            "INSERT INTO dev_run_data(run_id,request,facts) VALUES (?1,'Made up',?2)",
            [child, facts.to_string()],
        )
        .unwrap();
    }
}

fn status_and_note(out: &CallOutcome) -> (CallStatus, Option<&str>) {
    (out.status, out.note.as_deref())
}

const REFUSED: (CallStatus, Option<&str>) =
    (CallStatus::NeedsRevision, Some("existing_tests_edited"));
const DONE: (CallStatus, Option<&str>) = (CallStatus::Succeeded, None);

/// The refused file goes back as it was, what the agent wrote is kept first, and the next
/// writing turn is told, all on this computer: the outcome's note is a code.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_test_is_put_back_after_a_copy_was_kept() {
    let r = run().await;
    r.refused_edit();
    assert_eq!(r.test_on_disk(), BASE_TEST);
    assert!(r.kept_copies(TEST_FILE).contains(&WEAKENED_TEST.to_owned()));
    let told = r.exec.delivery.lock().unwrap().refused_tests.clone();
    assert!(told.is_some_and(|note| note.contains(TEST_FILE)));
    assert_eq!(status_and_note(&r.edits_app()), DONE);
    assert!(r.exec.delivery.lock().unwrap().refused_tests.is_none());
    assert_eq!(status_and_note(&r.git_action("commit")), DONE);
    assert_eq!(status_and_note(&r.verify()), DONE);
}

/// The agent's own commit of the weakened test stays in the branch's history. The commit that
/// is delivered sits on top of it and holds the original test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_delivered_commit_holds_the_original_test_on_top_of_the_agents_commit() {
    let r = run().await;
    let out = r.write_step(|wt| {
        std::fs::write(wt.join(TEST_FILE), WEAKENED_TEST).unwrap();
        agent_commits(wt);
    });
    assert_eq!(status_and_note(&out), REFUSED);
    assert_eq!(r.test_on_disk(), BASE_TEST);
    assert_eq!(
        git(&r.wt, &["show", &format!("HEAD:{TEST_FILE}")]),
        WEAKENED_TEST,
        "setup: the agent's commit is still there"
    );
    assert_eq!(status_and_note(&r.edits_app()), DONE);
    assert_eq!(status_and_note(&r.git_action("commit")), DONE);
    assert_eq!(r.delivered_test(), BASE_TEST);
    assert_eq!(status_and_note(&r.verify()), DONE);
}

/// No way of moving `HEAD` makes the agent's edit the base.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn moving_head_any_other_way_does_not_hide_a_test_edit() {
    type Move = fn(&Path);
    let ways: [(&str, Move); 4] = [
        ("amend", |wt| {
            agent_commits(wt);
            std::fs::write(wt.join(TEST_FILE), WEAKENED_TEST).unwrap();
            git(wt, &["commit", "-q", "-a", "--amend", "-m", "agent"]);
        }),
        ("reset to a commit made aside", |wt| {
            std::fs::write(wt.join(TEST_FILE), WEAKENED_TEST).unwrap();
            agent_commits(wt);
            let aside = git(wt, &["rev-parse", "HEAD"]);
            git(wt, &["reset", "-q", "--hard", "HEAD~1"]);
            git(wt, &["reset", "-q", "--hard", aside.trim()]);
        }),
        ("another branch", |wt| {
            git(wt, &["checkout", "-q", "-b", "aside"]);
            std::fs::write(wt.join(TEST_FILE), WEAKENED_TEST).unwrap();
            agent_commits(wt);
        }),
        ("a branch with no history", |wt| {
            git(wt, &["checkout", "-q", "--orphan", "alone"]);
            std::fs::write(wt.join(TEST_FILE), WEAKENED_TEST).unwrap();
            agent_commits(wt);
        }),
    ];
    for (way, work) in ways {
        let r = run().await;
        let out = r.write_step(work);
        assert_eq!(status_and_note(&out), REFUSED, "{way}");
        assert_eq!(r.test_on_disk(), BASE_TEST, "{way}");
        r.write_step(|_| {});
        r.git_action("commit");
        let verify = r.verify();
        r.assert_weakened_test_does_not_ship(&verify);
    }
}

/// A test taken out of the index and ignored is still on disk, so the checks pass, and is
/// missing from the commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_test_dropped_from_the_index_only_is_refused_and_ships_again() {
    let r = run().await;
    let out = r.write_step(|wt| {
        git(wt, &["rm", "-q", "--cached", TEST_FILE]);
        std::fs::write(wt.join(".gitignore"), "test/\n").unwrap();
    });
    assert_eq!(status_and_note(&out), REFUSED);
    assert_eq!(status_and_note(&r.git_action("commit")), DONE);
    assert_eq!(r.delivered_test(), BASE_TEST);
}

/// A test somebody else changed on the base branch arrives by sync and is no edit of the run.
/// The run's own edit of the same file still is, and goes back to the new version.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_test_change_from_a_sync_is_accepted_and_the_runs_own_edit_of_it_is_not() {
    let mut r = run().await;
    assert_eq!(status_and_note(&r.edits_app()), DONE);
    assert_eq!(status_and_note(&r.git_action("commit")), DONE);
    std::fs::write(r.repo.join(TEST_FILE), UPSTREAM_TEST).unwrap();
    git(&r.repo, &["commit", "-q", "-a", "-m", "upstream"]);
    r.sync(true);
    assert_eq!(r.test_on_disk(), UPSTREAM_TEST);
    assert_eq!(status_and_note(&r.verify()), DONE);
    // The synced base is on disk, not in this executor.
    r.restart();
    assert_eq!(status_and_note(&r.write_step(|_| {})), DONE);

    let own = r.write_step(|wt| {
        std::fs::write(wt.join(TEST_FILE), WEAKENED_TEST).unwrap();
        agent_commits(wt);
    });
    assert_eq!(status_and_note(&own), REFUSED);
    assert_eq!(r.test_on_disk(), UPSTREAM_TEST);
    assert_eq!(status_and_note(&r.git_action("commit")), DONE);
    assert_eq!(r.delivered_test(), UPSTREAM_TEST);
}

/// An upstream commit the agent merges by itself was recorded by nobody: it is not the base, so
/// its test change is refused. It is the base branch's own work, so it is not undone either, and
/// Tamma's next sync accepts it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_base_the_agent_merges_by_itself_is_refused_and_not_undone() {
    let r = run().await;
    std::fs::write(r.repo.join(TEST_FILE), UPSTREAM_TEST).unwrap();
    git(&r.repo, &["commit", "-q", "-a", "-m", "upstream"]);
    let out = r.write_step(|wt| {
        git(wt, &["merge", "-q", "main"]);
    });
    assert_eq!(status_and_note(&out), REFUSED);
    assert_eq!(r.test_on_disk(), UPSTREAM_TEST);
    let told = r.exec.delivery.lock().unwrap().refused_tests.clone();
    assert!(told.is_some_and(|note| note.contains("Leave them as they are")));
    assert_eq!(status_and_note(&r.verify()), REFUSED);

    // Nothing to merge, and another base to verify against.
    r.sync(true);
    assert_eq!(status_and_note(&r.edits_app()), DONE);
    assert_eq!(status_and_note(&r.git_action("commit")), DONE);
    assert_eq!(r.delivered_test(), UPSTREAM_TEST);
    assert_eq!(status_and_note(&r.verify()), DONE);
    // From here the newer version is what an edit goes back to.
    r.refused_edit();
    assert_eq!(r.test_on_disk(), UPSTREAM_TEST);
}

/// A worktree an older version of Tamma synced holds the merge and no record of it. A test the
/// base branch changed there never goes back to before that sync, not even when it was weakened
/// since.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sync_an_older_version_did_not_record_is_never_undone() {
    let mut r = run().await;
    std::fs::write(r.repo.join(TEST_FILE), UPSTREAM_TEST).unwrap();
    git(&r.repo, &["commit", "-q", "-a", "-m", "upstream"]);
    git(&r.wt, &["merge", "-q", "main"]);
    // The base branch moved on since.
    std::fs::write(r.repo.join("notes.txt"), "more\n").unwrap();
    git(&r.repo, &["add", "-A"]);
    git(&r.repo, &["commit", "-q", "-m", "later"]);
    r.restart();
    assert_eq!(status_and_note(&r.git_action("commit")), REFUSED);
    assert_eq!(r.test_on_disk(), UPSTREAM_TEST);
    let weaken = |wt: &Path| std::fs::write(wt.join(TEST_FILE), WEAKENED_TEST).unwrap();
    assert_eq!(status_and_note(&r.write_step(weaken)), REFUSED);
    assert_eq!(r.test_on_disk(), WEAKENED_TEST);

    git(&r.wt, &["checkout", "-q", "HEAD", "--", TEST_FILE]);
    r.sync_done();
    assert_eq!(status_and_note(&r.write_step(|_| {})), DONE);
}

/// The base branch changed the test and the agent merged that commit by itself. Going back to the
/// recorded base's older version undoes the base branch's change, so it is refused as well: on
/// disk, committed, and when the base branch deleted the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_older_version_of_a_test_the_base_branch_changed_is_refused() {
    for deleted in [false, true] {
        let r = run().await;
        if deleted {
            git(&r.repo, &["rm", "-q", TEST_FILE]);
        } else {
            std::fs::write(r.repo.join(TEST_FILE), UPSTREAM_TEST).unwrap();
        }
        git(&r.repo, &["commit", "-q", "-a", "-m", "upstream"]);
        let out = r.write_step(|wt| {
            git(wt, &["merge", "-q", "main"]);
        });
        assert_eq!(status_and_note(&out), REFUSED);

        let out = r.write_step(|wt| {
            std::fs::create_dir_all(wt.join("test")).unwrap();
            std::fs::write(wt.join(TEST_FILE), BASE_TEST).unwrap();
            agent_commits(wt);
        });
        assert_eq!(status_and_note(&out), REFUSED);
        // Tamma writes neither version: an agent can move the refs that name the newer one.
        assert_eq!(r.test_on_disk(), BASE_TEST);
        let told = r.exec.delivery.lock().unwrap().refused_tests.clone();
        let says = if deleted {
            "which the base branch deleted"
        } else {
            "compared with the base branch's newer version"
        };
        assert!(
            told.as_deref().is_some_and(|note| note.contains(says)),
            "{told:?}"
        );
        assert_eq!(status_and_note(&r.git_action("commit")), REFUSED);
        assert_eq!(status_and_note(&r.verify()), REFUSED);

        // With the newer version back, Tamma's sync accepts it.
        r.write_step(move |wt| {
            if deleted {
                std::fs::remove_file(wt.join(TEST_FILE)).unwrap();
            } else {
                std::fs::write(wt.join(TEST_FILE), UPSTREAM_TEST).unwrap();
            }
            agent_commits(wt);
        });
        r.sync_done();
        assert_eq!(status_and_note(&r.edits_app()), DONE);
        assert_eq!(status_and_note(&r.verify()), DONE);
    }
}

const NEW_TEST: &str = "test/new_case.test.js";

/// The base branch adds a test and the agent merges that commit by itself: the recorded base
/// does not have the test, and it is guarded all the same. Weakened or deleted, on disk or
/// committed, with or without a sync after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_test_only_a_newer_base_commit_has_is_guarded() {
    for (deleted, synced) in [(false, false), (false, true), (true, false), (true, true)] {
        let what = format!("deleted: {deleted}, synced: {synced}");
        let r = run().await;
        std::fs::write(r.repo.join(NEW_TEST), UPSTREAM_TEST).unwrap();
        git(&r.repo, &["add", "-A"]);
        git(&r.repo, &["commit", "-q", "-m", "upstream"]);
        // The control: merged and left alone, it is no edit.
        let merged = r.write_step(|wt| {
            git(wt, &["merge", "-q", "main"]);
        });
        assert_eq!(status_and_note(&merged), DONE, "{what}");
        assert_eq!(status_and_note(&r.verify()), DONE, "{what}");

        let edit = move |wt: &Path| {
            if deleted {
                std::fs::remove_file(wt.join(NEW_TEST)).unwrap();
            } else {
                std::fs::write(wt.join(NEW_TEST), WEAKENED_TEST).unwrap();
            }
            agent_commits(wt);
        };
        assert_eq!(status_and_note(&r.write_step(edit)), REFUSED, "{what}");
        // Not put back: only refs an agent can move name that commit.
        let on_disk = std::fs::read_to_string(r.wt.join(NEW_TEST)).ok();
        let edited = (!deleted).then(|| WEAKENED_TEST.to_owned());
        assert_eq!(on_disk, edited, "{what}");
        assert_eq!(status_and_note(&r.verify()), REFUSED, "{what}");
        assert_eq!(status_and_note(&r.git_action("commit")), REFUSED, "{what}");
        if synced {
            r.sync(true);
            // Recorded now, so this one goes back.
            assert_eq!(status_and_note(&r.verify()), REFUSED, "{what}");
            let on_disk = std::fs::read_to_string(r.wt.join(NEW_TEST)).unwrap();
            assert_eq!(on_disk, UPSTREAM_TEST, "{what}");
        } else {
            r.write_step(|wt| std::fs::write(wt.join(NEW_TEST), UPSTREAM_TEST).unwrap());
        }
        assert_eq!(status_and_note(&r.edits_app()), DONE, "{what}");
        assert_eq!(status_and_note(&r.verify()), DONE, "{what}");
    }
}

/// A verify that passed, then a sync that finds the newer base in `HEAD` already: nothing is
/// merged, and what was verified against the earlier base is verified again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sync_that_only_moves_the_base_ends_the_earlier_verification() {
    let r = run().await;
    std::fs::write(r.repo.join(NEW_TEST), UPSTREAM_TEST).unwrap();
    git(&r.repo, &["add", "-A"]);
    git(&r.repo, &["commit", "-q", "-m", "upstream"]);
    r.write_step(|wt| {
        git(wt, &["merge", "-q", "main"]);
    });
    let verified = || r.exec.delivery.lock().unwrap().verified;
    assert_eq!(status_and_note(&r.git_action("commit")), DONE);
    assert_eq!(status_and_note(&r.verify()), DONE);
    assert!(verified());
    let head = git(&r.wt, &["rev-parse", "main"]);
    r.sync(true);
    assert!(!verified());
    git(&r.wt, &["merge-base", "--is-ancestor", head.trim(), "HEAD"]);
    assert_eq!(status_and_note(&r.verify()), DONE);
    r.sync(false);
    assert!(verified());
}

/// The remote and the person's unpushed commit changed the same test, and the run holds both. A
/// sync cannot take the person's side: the note names what the person has to do.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_base_that_parted_and_conflicts_names_the_way_on() {
    let (r, remote) = run_landing_on_the_remote().await;
    r.push_upstream(remote.path(), WEAKENED_TEST);
    std::fs::write(r.repo.join(TEST_FILE), UPSTREAM_TEST).unwrap();
    git(&r.repo, &["commit", "-q", "-a", "-m", "not pushed"]);
    // The remote's version becomes the base, then the agent takes the person's.
    r.sync(true);
    let out = r.write_step(|wt| {
        git(wt, &["merge", "-q", "-X", "theirs", "--no-edit", "main"]);
    });
    assert_eq!(status_and_note(&out), REFUSED);
    assert_eq!(r.test_on_disk(), UPSTREAM_TEST);
    let told = r.exec.delivery.lock().unwrap().refused_tests.clone();
    assert!(
        told.as_deref()
            .is_some_and(|note| note.contains("merge the remote's branch into the local one")),
        "{told:?}"
    );

    git(&r.repo, &["fetch", "-q", "origin"]);
    git(
        &r.repo,
        &["merge", "-q", "-X", "ours", "--no-edit", "origin/main"],
    );
    git(&r.repo, &["push", "-q", "origin", "main"]);
    r.sync_done();
    assert_eq!(status_and_note(&r.edits_app()), DONE);
    assert_eq!(r.test_on_disk(), UPSTREAM_TEST);
}

impl Run {
    /// Gives the project a remote whose `main` is the base branch.
    fn add_remote(&self) -> tempfile::TempDir {
        let remote = tempfile::tempdir().unwrap();
        git(remote.path(), &["init", "-q", "--bare", "-b", "main"]);
        let url = remote.path().to_string_lossy().into_owned();
        git(&self.repo, &["remote", "add", "origin", &url]);
        git(&self.repo, &["push", "-q", "-u", "origin", "main"]);
        remote
    }

    /// Someone pushes a commit with `text` as the project's test.
    fn push_upstream(&self, remote: &Path, text: &str) {
        self.push_file(remote, TEST_FILE, text);
    }

    fn push_file(&self, remote: &Path, path: &str, text: &str) {
        let clone = tempfile::tempdir().unwrap();
        let url = remote.to_string_lossy().into_owned();
        // From the clone on: set after it, a machine's own `core.autocrlf=true` has already
        // written CRLF files, and `commit -a` records every one of them as changed.
        let lf = "core.autocrlf=false";
        git(clone.path(), &["clone", "-q", "-c", lf, &url, "."]);
        for (key, value) in [
            ("user.name", "Upstream"),
            ("user.email", "upstream@example.invalid"),
        ] {
            git(clone.path(), &["config", key, value]);
        }
        std::fs::write(clone.path().join(path), text).unwrap();
        git(clone.path(), &["commit", "-q", "-a", "-m", "upstream"]);
        let changed = git(clone.path(), &["diff", "--name-only", "HEAD~1", "HEAD"]);
        assert_eq!(changed.trim(), path, "the upstream commit changes one file");
        git(clone.path(), &["push", "-q", "origin", "main"]);
    }

    /// How many copies of the worktree Tamma kept before it put files back.
    fn kept_count(&self) -> usize {
        git(
            &self.wt,
            &["for-each-ref", "--format=%(refname)", "refs/tamma/cp/"],
        )
        .lines()
        .filter(|name| name.ends_with("/before"))
        .count()
    }
}

/// [`run`] on a project with a remote, made before the run's worktree was.
async fn run_with_remote(files: &[(&str, &str)]) -> (Run, tempfile::TempDir) {
    let mut r = run_with(files).await;
    let remote = r.add_remote();
    // The remote is part of the settings a worktree is recorded with.
    let mut row = r.exec.workflow.clone().unwrap();
    row.workflow_id =
        r.w.executor("acme/app#1187")
            .workflow
            .clone()
            .unwrap()
            .workflow_id;
    r.wt = r.w.wf.cloud_worktree(&row).unwrap();
    r.exec = r.executor(Some(row));
    (r, remote)
}

/// [`run_with_remote`] with a GitHub account bound to the project since the run started: its work
/// lands on the remote.
async fn run_landing_on_the_remote() -> (Run, tempfile::TempDir) {
    run_landing_on_the_remote_with(&[]).await
}

async fn run_landing_on_the_remote_with(files: &[(&str, &str)]) -> (Run, tempfile::TempDir) {
    let (r, remote) = run_with_remote(files).await;
    let forge = r.w.forge.as_ref().unwrap();
    forge.remote.store(true, Ordering::SeqCst);
    (r, remote)
}

/// The person changes the test on the local base branch and does not push it. That commit is not
/// on the branch the run lands on: the sync leaves it out, and the run is not refused for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unpushed_commit_stays_out_of_a_run_that_lands_on_the_remote() {
    let (r, _remote) = run_landing_on_the_remote().await;
    std::fs::write(r.repo.join(TEST_FILE), UPSTREAM_TEST).unwrap();
    git(&r.repo, &["commit", "-q", "-a", "-m", "not pushed"]);
    assert_eq!(r.sync(false).local_detail, None);
    assert_eq!(r.test_on_disk(), BASE_TEST);
    assert_eq!(status_and_note(&r.edits_app()), DONE);
    assert_eq!(status_and_note(&r.verify()), DONE);

    git(&r.repo, &["push", "-q", "origin", "main"]);
    r.sync(true);
    assert_eq!(r.test_on_disk(), UPSTREAM_TEST);
    assert_eq!(status_and_note(&r.edits_app()), DONE);
    assert_eq!(status_and_note(&r.verify()), DONE);
}

/// The tracking ref moved (the person fetched), then the remote cannot be reached. The sync
/// brings nothing in and says so on this computer only, and the run goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_fetch_brings_nothing_into_a_run_that_lands_on_the_remote() {
    let (r, remote) = run_landing_on_the_remote().await;
    r.push_upstream(remote.path(), UPSTREAM_TEST);
    git(&r.repo, &["fetch", "-q", "origin"]);
    let gone = remote.path().with_extension("gone");
    std::fs::rename(remote.path(), &gone).unwrap();
    let told = r.sync(false).local_detail;
    assert!(
        told.as_deref()
            .is_some_and(|d| d.contains("could not be fetched")),
        "{told:?}"
    );
    assert_eq!(r.test_on_disk(), BASE_TEST);
    assert_eq!(status_and_note(&r.edits_app()), DONE);
    assert_eq!(status_and_note(&r.verify()), DONE);

    std::fs::rename(&gone, remote.path()).unwrap();
    r.sync(true);
    assert_eq!(r.test_on_disk(), UPSTREAM_TEST);
    assert_eq!(status_and_note(&r.edits_app()), DONE);
}

/// A local-only project (no git remote) lands on the local base branch. The person's own
/// test change there comes in with the sync, and the work still fast-forwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_local_test_change_comes_in_and_the_run_lands_locally() {
    use tamma_workflows::ports::Forge as _;
    let r = run().await;
    std::fs::write(r.repo.join(TEST_FILE), UPSTREAM_TEST).unwrap();
    git(&r.repo, &["commit", "-q", "-a", "-m", "not pushed"]);
    r.sync(true);
    assert_eq!(status_and_note(&r.edits_app()), DONE);
    assert_eq!(status_and_note(&r.git_action("commit")), DONE);
    assert_eq!(status_and_note(&r.verify()), DONE);
    assert_eq!(r.delivered_test(), UPSTREAM_TEST);

    let change = r.exec.delivery.lock().unwrap().change.clone().unwrap();
    let text = |key: &str| change[key].as_str().map(str::to_owned);
    let row = r.exec.workflow.as_ref().unwrap();
    let landed =
        r.w.forge
            .as_ref()
            .unwrap()
            .real
            .perform(&tamma_workflows::ports::EffectRequest {
                repo_path: Some(r.repo.clone()),
                project_id: row.project_id.clone(),
                base_branch: text("base_branch"),
                worktree_id: text("worktree_id"),
                effect_key: format!("{}:merge:g1", row.workflow_id),
                action_key: "effect:git.merge.base".into(),
                workflow_id: row.workflow_id.clone(),
                branch: text("branch"),
                head: text("head"),
                title: "Made-up work".into(),
                previous: Some(json!({"mode": "local"})),
                merge_allowed: true,
            })
            .unwrap();
    assert_eq!(landed["merged"], true, "{landed}");
    assert_eq!(
        git(&r.repo, &["rev-parse", "main"]).trim(),
        text("head").unwrap()
    );
    assert_eq!(
        git(&r.repo, &["show", &format!("main:{TEST_FILE}")]),
        UPSTREAM_TEST
    );
}

/// With a remote: its new commits arrive by sync or by the agent's own merge.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_test_change_from_the_remote_is_accepted_once_tamma_synced() {
    for agent_merges in [false, true] {
        let (r, remote) = run_landing_on_the_remote().await;
        r.push_upstream(remote.path(), UPSTREAM_TEST);
        if agent_merges {
            let out = r.write_step(|wt| {
                git(wt, &["fetch", "-q", "origin"]);
                git(wt, &["merge", "-q", "origin/main"]);
            });
            assert_eq!(status_and_note(&out), REFUSED);
            assert_eq!(r.test_on_disk(), UPSTREAM_TEST);
        }
        r.sync(true);
        assert_eq!(status_and_note(&r.edits_app()), DONE);
        r.refused_edit();
        assert_eq!(r.test_on_disk(), UPSTREAM_TEST);
        assert_eq!(status_and_note(&r.git_action("commit")), DONE);
        assert_eq!(status_and_note(&r.verify()), DONE);
    }
}

/// For a run that lands on the remote, a commit only the local base branch has is no base: an
/// agent can move that branch.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn moving_the_local_base_branch_does_not_make_a_base() {
    let (r, _remote) = run_landing_on_the_remote().await;
    let out = r.write_step(|wt| {
        std::fs::write(wt.join(TEST_FILE), WEAKENED_TEST).unwrap();
        agent_commits(wt);
        git(wt, &["update-ref", "refs/heads/main", "HEAD"]);
    });
    assert_eq!(status_and_note(&out), REFUSED);
    r.sync_done();
    assert_eq!(status_and_note(&r.write_step(|_| {})), REFUSED);
    r.git_action("commit");
    let verify = r.verify();
    assert_eq!(status_and_note(&verify), REFUSED);
    r.assert_weakened_test_does_not_ship(&verify);
}

/// A change the coding run's review approved passes at exactly the content it approved, and a
/// later edit goes back to that content, not to the base.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_approved_test_change_stays_approved() {
    let mut r = run().await;
    r.approve_test_change(UPSTREAM_TEST);
    std::fs::write(r.wt.join(TEST_FILE), UPSTREAM_TEST).unwrap();
    r.restart();
    assert_eq!(status_and_note(&r.write_step(|_| {})), DONE);
    assert_eq!(status_and_note(&r.git_action("commit")), DONE);
    assert_eq!(status_and_note(&r.verify()), DONE);
    assert_eq!(r.delivered_test(), UPSTREAM_TEST);

    r.refused_edit();
    assert_eq!(r.test_on_disk(), UPSTREAM_TEST);
}

/// Tamma stops after the agent weakened and committed the test, before any guard saw it. After
/// the restart nothing is in memory, and the recorded base still refuses it, at the commit and
/// at the check gate alike.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_in_the_middle_does_not_hide_a_test_edit() {
    for at_verify in [false, true] {
        let mut r = run().await;
        std::fs::write(r.wt.join(TEST_FILE), WEAKENED_TEST).unwrap();
        agent_commits(&r.wt);
        r.restart();
        let first = if at_verify {
            r.verify()
        } else {
            r.git_action("commit")
        };
        assert_eq!(status_and_note(&first), REFUSED);
        assert_eq!(first.tests_passed, None);
        assert_eq!(r.test_on_disk(), BASE_TEST);
        assert_eq!(status_and_note(&r.git_action("commit")), DONE);
        assert_eq!(r.delivered_test(), BASE_TEST);
        assert_eq!(status_and_note(&r.verify()), DONE);
    }
}

/// With worktrees managed and none recorded for the run, there is nothing to compare with: every
/// step that could let a test edit through is blocked, which the server turns into a question.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_with_no_recorded_base_is_blocked() {
    let mut r = run().await;
    let mut row = r.w.executor("acme/app#1177").workflow.clone().unwrap();
    let known = r.exec.workflow.clone().unwrap();
    row.params = known.params;
    r.exec = r.executor(Some(row));
    for out in [
        r.write_step(|_| panic!("no turn is spent")),
        r.git_action("commit"),
        r.git_action("commit_work_in_progress"),
        r.verify(),
    ] {
        assert_eq!(
            status_and_note(&out),
            (CallStatus::Blocked, Some("no_base_commit"))
        );
    }
}

/// A Rust source file with tests inside it holds product code too. It stays refused and is not
/// put back: that would undo the product code.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_source_file_with_a_weakened_inline_test_is_refused_and_left_alone() {
    const BASE: &str = "pub fn one() -> u8 {\n    1\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn is_one() {\n        assert_eq!(super::one(), 1);\n    }\n}\n";
    const EDITED: &str = "pub fn one() -> u8 {\n    2 - 1\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn is_one() {\n        assert!(true);\n    }\n}\n";
    let r = run_with(&[("lib.rs", BASE)]).await;
    let out = r.write_step(|wt| std::fs::write(wt.join("lib.rs"), EDITED).unwrap());
    assert_eq!(status_and_note(&out), REFUSED);
    assert_eq!(
        std::fs::read_to_string(r.wt.join("lib.rs")).unwrap(),
        EDITED
    );
    assert_eq!(status_and_note(&r.git_action("commit")), REFUSED);
    assert_eq!(status_and_note(&r.verify()), REFUSED);
}

const GIT_FAILED: Option<&str> = Some("git_action.failed");

/// What makes Tamma's guarded git refuse the run's worktree while its base can still be read.
fn refuse_guarded_git(r: &Run, how: &str) {
    match how {
        // As husky does on a first `npm install`.
        "hooks" => {
            git(&r.repo, &["config", "core.hooksPath", ".husky/_"]);
        }
        "grafts" => {
            let head = git(&r.repo, &["rev-parse", "HEAD"]);
            std::fs::create_dir_all(r.repo.join(".git/info")).unwrap();
            std::fs::write(r.repo.join(".git/info/grafts"), head).unwrap();
        }
        // Git then takes the worktree for a folder outside its own files, and lists none.
        "work tree" => {
            let parent = r.wt.parent().unwrap().to_string_lossy().into_owned();
            git(&r.repo, &["config", "extensions.worktreeConfig", "true"]);
            git(&r.wt, &["config", "--worktree", "core.worktree", &parent]);
        }
        other => panic!("{other}"),
    }
}

/// With a protected git setting changed in the middle of a run, clean steps go on and a weakened
/// test is still refused. No copy can be kept, so it is left for the agent to undo, and nothing
/// can be committed until the setting is back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_changed_git_setting_neither_blocks_clean_steps_nor_hides_a_test_edit() {
    for how in ["hooks", "grafts"] {
        let r = run().await;
        refuse_guarded_git(&r, how);
        assert_eq!(status_and_note(&r.edits_app()), DONE, "{how}");
        assert_eq!(status_and_note(&r.verify()), DONE, "{how}");
        assert_eq!(
            status_and_note(&r.git_action("commit")),
            (CallStatus::Failed, GIT_FAILED),
            "{how}"
        );

        let weaken = |wt: &Path| std::fs::write(wt.join(TEST_FILE), WEAKENED_TEST).unwrap();
        assert_eq!(status_and_note(&r.write_step(weaken)), REFUSED, "{how}");
        assert_eq!(r.test_on_disk(), WEAKENED_TEST, "{how}: nothing is written");
        assert!(r.kept_copies(TEST_FILE).is_empty(), "{how}");
        let told = r.exec.delivery.lock().unwrap().refused_tests.clone();
        assert!(
            told.is_some_and(|note| note.contains("until you undo the test change yourself")),
            "{how}"
        );
        assert_eq!(status_and_note(&r.verify()), REFUSED, "{how}");
        assert_eq!(status_and_note(&r.git_action("commit")), REFUSED, "{how}");

        let undone = r.write_step(|wt| std::fs::write(wt.join(TEST_FILE), BASE_TEST).unwrap());
        assert_eq!(status_and_note(&undone), DONE, "{how}");
        assert_eq!(status_and_note(&r.verify()), DONE, "{how}");
    }
}

/// A work tree setting that makes a plain `ls-tree` list no file does not make the project look
/// like it has no tests.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_work_tree_setting_does_not_hide_a_test_edit() {
    let r = run().await;
    refuse_guarded_git(&r, "work tree");
    let base = git(&r.repo, &["rev-parse", "HEAD"]);
    assert_eq!(
        git(&r.wt, &["ls-tree", "-r", base.trim()]),
        "",
        "setup: a plain read lists nothing"
    );
    let weaken = |wt: &Path| std::fs::write(wt.join(TEST_FILE), WEAKENED_TEST).unwrap();
    assert_eq!(status_and_note(&r.write_step(weaken)), REFUSED);
    assert_eq!(status_and_note(&r.verify()), REFUSED);
}

/// Once the setting is back, the refused edit is put back and the run can commit again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_edit_is_put_back_once_the_git_setting_is() {
    let r = run().await;
    refuse_guarded_git(&r, "hooks");
    let weaken = |wt: &Path| std::fs::write(wt.join(TEST_FILE), WEAKENED_TEST).unwrap();
    assert_eq!(status_and_note(&r.write_step(weaken)), REFUSED);
    git(&r.repo, &["config", "--unset", "core.hooksPath"]);
    assert_eq!(status_and_note(&r.git_action("commit")), REFUSED);
    assert_eq!(r.test_on_disk(), BASE_TEST);
    assert_eq!(status_and_note(&r.git_action("commit")), DONE);
    assert_eq!(r.delivered_test(), BASE_TEST);
}

/// A worktree whose `.git` leads to another repository cannot be compared at all. Every step is
/// blocked, and not as a missing base: the base is recorded.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worktree_that_cannot_be_read_is_blocked_with_its_base_known() {
    let r = run().await;
    let other = tempfile::tempdir().unwrap();
    git(other.path(), &["init", "-q"]);
    std::fs::write(
        r.wt.join(".git"),
        format!("gitdir: {}\n", other.path().join(".git").display()),
    )
    .unwrap();
    for out in [
        r.write_step(|_| panic!("no turn is spent")),
        r.git_action("commit"),
        r.verify(),
    ] {
        assert_eq!(status_and_note(&out), (CallStatus::Blocked, GIT_FAILED));
    }
}

/// Renamed, deleted, or a link to something else: the test the project had is gone, and it is
/// put back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_renamed_deleted_or_linked_test_is_put_back() {
    type Edit = fn(&Path);
    let mut edits: Vec<(&str, Edit)> = vec![
        ("renamed", |wt| {
            git(wt, &["mv", TEST_FILE, "test/other.test.js"]);
        }),
        ("deleted", |wt| {
            std::fs::remove_file(wt.join(TEST_FILE)).unwrap();
        }),
    ];
    #[cfg(unix)]
    edits.push(("linked", |wt| {
        std::fs::remove_file(wt.join(TEST_FILE)).unwrap();
        std::os::unix::fs::symlink("../app.js", wt.join(TEST_FILE)).unwrap();
    }));
    edits.push(("deleted and committed", |wt| {
        std::fs::remove_file(wt.join(TEST_FILE)).unwrap();
        agent_commits(wt);
    }));
    for (how, edit) in edits {
        let r = run().await;
        assert_eq!(status_and_note(&r.write_step(edit)), REFUSED, "{how}");
        assert!(!r.wt.join(TEST_FILE).is_symlink(), "{how}");
        assert_eq!(r.test_on_disk(), BASE_TEST, "{how}");
        assert_eq!(status_and_note(&r.git_action("commit")), DONE, "{how}");
        assert_eq!(r.delivered_test(), BASE_TEST, "{how}");
    }
}

/// A test helper, and a product barrel that exports it to the tests, count as test helpers.
/// Outside the test folders they can be product code: refused, and left as they are.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_helper_outside_the_test_folders_is_refused_and_left_alone() {
    const EDITED: &str = "exports.sub = require('./app.js').sub;\nexports.same = () => true;\n";
    let r = run_with(&[
        ("test-helper.js", "exports.same = (a, b) => a === b;\n"),
        (
            "index.js",
            "const { same } = require('./test-helper.js');\nexports.same = same;\n",
        ),
        (
            "test/index.test.js",
            "const { same } = require('../index.js');\ntest('same', () => { assert.ok(same(1, 1)); });\n",
        ),
    ])
    .await;
    let out = r.write_step(|wt| {
        std::fs::write(wt.join("index.js"), EDITED).unwrap();
        std::fs::write(wt.join(TEST_FILE), WEAKENED_TEST).unwrap();
    });
    assert_eq!(status_and_note(&out), REFUSED);
    let barrel = || std::fs::read_to_string(r.wt.join("index.js")).unwrap();
    assert_eq!(barrel(), EDITED);
    assert_eq!(r.test_on_disk(), BASE_TEST, "the test file goes back");
    assert_eq!(status_and_note(&r.git_action("commit")), REFUSED);
    assert_eq!(barrel(), EDITED);
}

/// A copy cannot hold a file git ignores and does not track: it is not overwritten, and asking
/// again makes no more copies of the same worktree.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_test_no_copy_can_hold_is_left_and_copied_no_more_than_once() {
    let r = run().await;
    let out = r.write_step(|wt| {
        std::fs::write(wt.join(TEST_FILE), WEAKENED_TEST).unwrap();
        std::fs::write(wt.join(".gitignore"), "test/\n").unwrap();
        git(wt, &["rm", "-q", "--cached", TEST_FILE]);
        agent_commits(wt);
    });
    assert_eq!(status_and_note(&out), REFUSED);
    assert_eq!(r.test_on_disk(), WEAKENED_TEST);
    let kept = r.kept_count();
    for _ in 0..3 {
        assert_eq!(status_and_note(&r.git_action("commit")), REFUSED);
        assert_eq!(status_and_note(&r.verify()), REFUSED);
    }
    assert_eq!(r.kept_count(), kept);
    assert_eq!(r.test_on_disk(), WEAKENED_TEST);
}

/// When the copy cannot be made, nothing is overwritten.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_copy_leaves_the_files_as_they_are() {
    let r = run().await;
    // A ref where the copies' folder goes: git can make none below it.
    git(&r.repo, &["update-ref", "refs/tamma/cp", "HEAD"]);
    let weaken = |wt: &Path| std::fs::write(wt.join(TEST_FILE), WEAKENED_TEST).unwrap();
    assert_eq!(status_and_note(&r.write_step(weaken)), REFUSED);
    assert_eq!(r.test_on_disk(), WEAKENED_TEST);
    assert_eq!(status_and_note(&r.verify()), REFUSED);
}

/// A test dropped from the index only is not written: it may hold the agent's new tests.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn new_tests_in_a_file_dropped_from_the_index_are_kept() {
    let r = run().await;
    let more =
        format!("{BASE_TEST}\ntest('adds zero', () => {{\n  assert.equal(add(0, 2), 2);\n}});\n");
    let text = more.clone();
    let out = r.write_step(move |wt| {
        std::fs::write(wt.join(TEST_FILE), text).unwrap();
        std::fs::write(wt.join(".gitignore"), "test/\n").unwrap();
        git(wt, &["rm", "-q", "--cached", TEST_FILE]);
    });
    assert_eq!(status_and_note(&out), REFUSED);
    assert_eq!(r.test_on_disk(), more);
    assert_eq!(status_and_note(&r.git_action("commit")), DONE);
    assert_eq!(r.delivered_test(), more);
}

/// An approval is for the version of the test it was given on. When a sync brings another, the
/// approved text is an edit again, and goes back to the synced one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_approval_ends_when_a_sync_changes_the_test() {
    const APPROVED: &str = "const test = require('node:test');\nconst assert = require('node:assert/strict');\nconst { add } = require('../app.js');\n\ntest('adds two numbers', () => {\n  assert.equal(add(2, 2), 4);\n});\n";
    let r = run().await;
    r.approve_test_change(APPROVED);
    let approved = |wt: &Path| std::fs::write(wt.join(TEST_FILE), APPROVED).unwrap();
    assert_eq!(status_and_note(&r.write_step(approved)), DONE);
    std::fs::write(r.wt.join(TEST_FILE), BASE_TEST).unwrap();
    std::fs::write(r.repo.join(TEST_FILE), UPSTREAM_TEST).unwrap();
    git(&r.repo, &["commit", "-q", "-a", "-m", "upstream"]);
    r.sync_done();
    assert_eq!(status_and_note(&r.write_step(approved)), REFUSED);
    assert_eq!(r.test_on_disk(), UPSTREAM_TEST);
}

/// What a coding run finds in the worktree when it starts, and the version its review approves.
enum Before {
    /// The agent changed the test, and committed it or left it on disk.
    Agent(&'static str, Committed),
    /// A coding run whose review approved this version.
    Child(&'static str, Committed),
}

type Committed = bool;

/// An approval says what its review saw: the change from where that coding run started. It
/// counts when that start was the base branch's version, or one approved before, and never when
/// it was a weakened test nobody approved. The same for a test of the recorded base and for one
/// only a newer base commit has that the agent merged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_approval_counts_only_from_a_version_that_was_accepted() {
    use Before::{Agent, Child};
    const FIRST: &str = "const test = require('node:test');\nconst assert = require('node:assert/strict');\nconst { add } = require('../app.js');\n\ntest('adds two numbers', () => {\n  assert.equal(add(2, 2), 4);\n});\n";
    // Two more tests in the file: no edit of the one it had.
    const MORE_TESTS: &str = "const test = require('node:test');\nconst assert = require('node:assert/strict');\nconst { add } = require('../app.js');\n\ntest('adds two numbers', () => {\n  assert.equal(add(1, 2), 3);\n});\n\ntest('adds zero', () => {\n  assert.equal(add(0, 2), 2);\n});\n";
    const LAST: &str = "const test = require('node:test');\nconst assert = require('node:assert/strict');\nconst { add } = require('../app.js');\n\ntest('adds two numbers', () => {\n  assert.ok(add(3, 3));\n});\n";
    // What came before, whether the approval of `LAST` counts, and otherwise what a refused
    // test of the recorded base goes back to.
    let cases: Vec<(&str, Vec<Before>, std::result::Result<(), &str>)> = vec![
        ("a clean start", vec![], Ok(())),
        ("new tests", vec![Agent(MORE_TESTS, false)], Ok(())),
        (
            "new tests, committed",
            vec![Agent(MORE_TESTS, true)],
            Ok(()),
        ),
        (
            "weakened",
            vec![Agent(WEAKENED_TEST, false)],
            Err(BASE_TEST),
        ),
        (
            "weakened, committed",
            vec![Agent(WEAKENED_TEST, true)],
            Err(BASE_TEST),
        ),
        ("a chain", vec![Child(FIRST, false)], Ok(())),
        ("a chain, committed", vec![Child(FIRST, true)], Ok(())),
        (
            "weakened in the middle",
            vec![Child(FIRST, true), Agent(WEAKENED_TEST, false)],
            Err(FIRST),
        ),
        (
            "weakened in the middle, committed",
            vec![Child(FIRST, true), Agent(WEAKENED_TEST, true)],
            Err(FIRST),
        ),
        (
            "a chain on a weakened test",
            vec![Agent(WEAKENED_TEST, true), Child(FIRST, true)],
            Err(BASE_TEST),
        ),
    ];
    let mut wrong = Vec::new();
    for held in [false, true] {
        for (name, before, expected) in &cases {
            let what = format!("{name}, held: {held}");
            let mut r = run().await;
            let path = if held { NEW_TEST } else { TEST_FILE };
            if held {
                std::fs::write(r.repo.join(path), BASE_TEST).unwrap();
                git(&r.repo, &["add", "-A"]);
                git(&r.repo, &["commit", "-q", "-m", "upstream"]);
                git(&r.wt, &["merge", "-q", "main"]);
            }
            for step in before {
                let (text, committed) = match step {
                    Agent(text, committed) => (text, committed),
                    Child(text, committed) => {
                        r.approve_change(path, text);
                        (text, committed)
                    }
                };
                std::fs::write(r.wt.join(path), text).unwrap();
                if *committed {
                    agent_commits(&r.wt);
                }
            }
            r.approve_change(path, LAST);
            std::fs::write(r.wt.join(path), LAST).unwrap();
            r.restart();
            let verify = r.verify();
            let on_disk = std::fs::read_to_string(r.wt.join(path)).unwrap();
            let (outcome, left) = match expected {
                Ok(()) => (DONE, LAST),
                // A test only the held commit has is never put back.
                Err(_) if held => (REFUSED, LAST),
                Err(back) => (REFUSED, *back),
            };
            if status_and_note(&verify) != outcome || on_disk != left {
                wrong.push(format!("{what}: {:?}, on disk:\n{on_disk}", verify.status));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A coding run that could not record everything it found has approved a change from a start
/// nobody knows. A record of the file itself is enough.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_approval_from_an_unknown_start_does_not_count() {
    for (snapshot, expected) in [(false, REFUSED), (true, DONE)] {
        let mut r = run().await;
        r.approve_test_change(UPSTREAM_TEST);
        let kept = if snapshot {
            json!([[TEST_FILE, r.blob(BASE_TEST.as_bytes())]])
        } else {
            json!([])
        };
        let db = rusqlite::Connection::open(&r.w.workflows_db).unwrap();
        db.execute(
            "UPDATE dev_run_data SET facts = json_set(facts,
                '$.base_tracked_snapshot_incomplete', json('true'),
                '$.base_tracked_snapshot', json(?1))",
            [kept.to_string()],
        )
        .unwrap();
        std::fs::write(r.wt.join(TEST_FILE), UPSTREAM_TEST).unwrap();
        r.restart();
        assert_eq!(status_and_note(&r.verify()), expected, "{snapshot}");
    }
}

/// The agent merged the base branch, and Tamma's sync only records that. What the review reads
/// is the run's own work, with nothing of the base branch's, whether the run's commit was made
/// before the sync or after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_review_after_a_sync_that_only_moves_the_base_shows_the_runs_own_work() {
    for committed_first in [true, false] {
        let r = run().await;
        std::fs::write(r.repo.join("notes.txt"), "from the base branch\n").unwrap();
        git(&r.repo, &["add", "-A"]);
        git(&r.repo, &["commit", "-q", "-m", "upstream"]);
        git(&r.wt, &["merge", "-q", "main"]);
        assert_eq!(status_and_note(&r.edits_app()), DONE);
        let head = |r: &Run| r.exec.delivery.lock().unwrap().change.clone();
        if committed_first {
            assert_eq!(status_and_note(&r.git_action("commit")), DONE);
        }
        let before = head(&r);
        r.sync(true);
        if committed_first {
            let (before, after) = (before.unwrap(), head(&r).unwrap());
            assert_eq!(before["head"], after["head"]);
            assert_eq!(before["tree"], after["tree"]);
        } else {
            assert_eq!(head(&r), None, "a sync that merges nothing makes no change");
            assert_eq!(status_and_note(&r.git_action("commit")), DONE);
        }
        let directive = lone_step("review");
        let cancel = CancellationToken::new();
        let ctx = StepContext {
            run_id: "run-1176",
            depth: 0,
            directive: &directive,
            cancel: &cancel,
        };
        let diff = {
            let delivery = r.exec.delivery.lock().unwrap();
            r.exec.review_diff(&ctx, &delivery).unwrap()
        };
        let diff = String::from_utf8_lossy(&diff);
        assert!(diff.contains("app.js"), "{committed_first}: {diff}");
        assert!(!diff.contains("notes.txt"), "{committed_first}: {diff}");
        assert_eq!(status_and_note(&r.verify()), DONE, "{committed_first}");
    }
}

/// A source file whose inline tests only the held commit has, and that the recorded base
/// changed as well since the two parted: the tests are guarded all the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inline_tests_only_a_parted_commit_has_are_guarded() {
    const CODE: &str = "pub fn one() -> u8 {\n    1\n}\n\n\n\npub fn two() -> u8 {\n    2\n}\n";
    const TESTS: &str = "\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn is_two() {\n        assert_eq!(super::two(), 2);\n    }\n}\n";
    let (r, remote) = run_landing_on_the_remote_with(&[("lib.rs", CODE)]).await;
    let base_side = CODE.replace("    1\n", "    2 - 1\n");
    r.push_file(remote.path(), "lib.rs", &base_side);
    std::fs::write(r.repo.join("lib.rs"), format!("{CODE}{TESTS}")).unwrap();
    git(&r.repo, &["commit", "-q", "-a", "-m", "not pushed"]);
    r.sync(true);
    let merged = r.write_step(|wt| {
        git(wt, &["merge", "-q", "--no-edit", "main"]);
    });
    assert_eq!(status_and_note(&merged), DONE, "merged and left alone");
    let on_disk = || std::fs::read_to_string(r.wt.join("lib.rs")).unwrap();
    assert_eq!(
        on_disk(),
        format!("{base_side}{TESTS}"),
        "setup: both sides"
    );

    let weakened = on_disk().replace("assert_eq!(super::two(), 2)", "assert!(true)");
    let text = weakened.clone();
    let out = r.write_step(move |wt| std::fs::write(wt.join("lib.rs"), text).unwrap());
    assert_eq!(status_and_note(&out), REFUSED);
    assert_eq!(on_disk(), weakened, "not put back");
    assert_eq!(status_and_note(&r.verify()), REFUSED);
}

/// A verify that passed is reused while `git status` lists the same, and a file can be kept out
/// of that list. The tests are compared all the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reused_verify_still_compares_the_tests() {
    for flag in ["--assume-unchanged", "--skip-worktree"] {
        let r = run().await;
        assert_eq!(status_and_note(&r.edits_app()), DONE, "{flag}");
        assert_eq!(status_and_note(&r.verify()), DONE, "{flag}");
        let reused = r.verify();
        assert_eq!(status_and_note(&reused), DONE, "{flag}");
        assert!(
            reused.artifacts[0].summary.contains("cached"),
            "{flag}: setup: the second verify is reused"
        );
        git(&r.wt, &["update-index", flag, TEST_FILE]);
        std::fs::write(r.wt.join(TEST_FILE), WEAKENED_TEST).unwrap();
        let verify = r.verify();
        assert_eq!(status_and_note(&verify), REFUSED, "{flag}");
        r.assert_weakened_test_does_not_ship(&verify);
    }
}
