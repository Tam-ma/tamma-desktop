//! A stage whose own call is `git_action commit`: what it reports is what git holds, not what
//! ran without an error. `done` only for a commit that is on the run's branch.

use super::triage_run::{world_with_checkouts, World};
use super::*;
use serde_json::json;
use tamma_brain_client::protocol::{ActionOutcome, ModelTier};
use tokio_util::sync::CancellationToken;

/// A run with its own worktree of a repository with one commit.
struct Run {
    w: World,
    row: WorkflowRow,
    repo: PathBuf,
    wt: PathBuf,
    base: String,
    _repo_dir: tempfile::TempDir,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let git = tamma_git::Git::system().unwrap();
    git.cmd(dir)
        .args(args.iter().copied())
        .run()
        .unwrap()
        .text()
}

fn turn_call() -> ExactCall {
    ExactCall::ProviderTurn {
        role: Role::Implementer,
        tier: ModelTier::Balanced,
        allowed_tools: vec!["read".into()],
        max_turns: None,
        timeout_ms: None,
        skill: None,
    }
}

fn commit_call() -> ExactCall {
    ExactCall::GitAction {
        action_key: "commit".into(),
        base_ref: None,
        allow_detached: None,
    }
}

/// A test the project already had.
const TEST_FILE: &str = "app.test.js";
const BASE_TEST: &str = "test('adds', () => { assert.equal(add(1, 2), 3); });\n";
const WEAKENED_TEST: &str = "test('adds', () => {});\n";

impl Run {
    async fn new() -> Self {
        let w = world_with_checkouts().await;
        let repo_dir = tempfile::tempdir().unwrap();
        let repo = std::fs::canonicalize(repo_dir.path()).unwrap();
        std::fs::write(repo.join("notes.md"), "before\n").unwrap();
        std::fs::write(repo.join(TEST_FILE), BASE_TEST).unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.name", "Tamma Test"],
            &["config", "user.email", "tamma-test@example.invalid"],
            &["config", "core.autocrlf", "false"],
            &["add", "notes.md", TEST_FILE],
            &["commit", "-q", "-m", "base"],
        ] {
            git(&repo, args);
        }
        let mut row = w.executor("acme/gridcalc#6").workflow.clone().unwrap();
        row.params["repo_path"] = json!(repo.to_string_lossy());
        let wt = w.wf.cloud_worktree(&row).unwrap();
        let base = git(&wt, &["rev-parse", "HEAD"]);
        Self {
            w,
            row,
            repo,
            wt,
            base,
            _repo_dir: repo_dir,
        }
    }

    /// Runs a step that makes `calls`, up to and including its `commit`, on a new executor, as
    /// after a restart: nothing an earlier one held in memory is left.
    fn step(&self, step_seq: u32, calls: Vec<ExactCall>) -> CallOutcome {
        tokio::task::block_in_place(|| self.step_blocking(step_seq, calls, None))
    }

    /// The commit of a stage with a model's turn and `after: [commit]`. The turn itself is not
    /// run: what it did is what the test left in the worktree.
    fn commit_after_turn(&self, step_seq: u32) -> CallOutcome {
        let calls = vec![turn_call(), commit_call()];
        tokio::task::block_in_place(|| self.step_blocking(step_seq, calls, Some(1)))
    }

    fn step_blocking(
        &self,
        step_seq: u32,
        calls: Vec<ExactCall>,
        after_calls: Option<u32>,
    ) -> CallOutcome {
        let exec = DaemonExecutor::new(
            Some(self.w.hub.clone()),
            Some(self.repo.clone()),
            Arc::downgrade(&self.w.wf),
            Some(self.row.clone()),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        exec.worktree.set(self.wt.clone()).unwrap();
        let mut directive = lone_step("save_it");
        directive.step_seq = step_seq;
        directive.exact_calls = calls;
        directive.after_calls = after_calls;
        let cancel = CancellationToken::new();
        let ctx = StepContext {
            run_id: "run-commit",
            depth: 0,
            directive: &directive,
            cancel: &cancel,
        };
        exec.execute(&ctx, &commit_call())
    }

    fn commit(&self, step_seq: u32) -> CallOutcome {
        self.step(step_seq, vec![commit_call()])
    }

    fn head(&self) -> String {
        git(&self.wt, &["rev-parse", "HEAD"])
    }

    /// How many commits the run's branch has beyond its base.
    fn commits(&self) -> String {
        git(
            &self.wt,
            &["rev-list", "--count", &format!("{}..HEAD", self.base)],
        )
    }

    /// An agent commits everything the worktree holds, with its own git: none of Tamma's guards.
    fn agent_commits(&self, message: &str) -> String {
        for args in [&["add", "-A"][..], &["commit", "-q", "-m", message]] {
            let done = std::process::Command::new("git")
                .args(["-c", "user.name=Agent"])
                .args(["-c", "user.email=agent@example.invalid"])
                .args(["-c", "core.hooksPath=/nonexistent"])
                .args(args)
                .current_dir(&self.wt)
                .status()
                .unwrap();
            assert!(done.success(), "{args:?}");
        }
        self.head()
    }

    /// At this level a commit needs a person.
    fn asks(&self) {
        self.w
            .wf
            .governance_dial_set(json!({"value": 0}), "desktop")
            .unwrap();
    }

    /// Runs the commit step while a person answers its card, and gives that card as this
    /// computer shows it.
    fn commit_answered(&self, step_seq: u32, response: &str) -> (CallOutcome, serde_json::Value) {
        self.commit_answered_after(step_seq, response, || {})
    }

    /// [`Self::commit_answered`], with `meanwhile` done while the card waits.
    fn commit_answered_after(
        &self,
        step_seq: u32,
        response: &str,
        meanwhile: impl FnOnce(),
    ) -> (CallOutcome, serde_json::Value) {
        std::thread::scope(|s| {
            let step = s.spawn(|| self.step_blocking(step_seq, vec![commit_call()], None));
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            let card = loop {
                let inbox = self
                    .w
                    .wf
                    .task_inbox_local(json!({"workflow_id": self.row.workflow_id, "state": "all"}))
                    .unwrap();
                let open = inbox["tasks"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|t| t["title"] == COMMIT_TITLE && t["state"] == "pending")
                    .cloned();
                if let Some(card) = open {
                    break card;
                }
                if step.is_finished() {
                    panic!("no card: {:?}", step.join().unwrap().note);
                }
                assert!(std::time::Instant::now() < deadline, "no card opened");
                std::thread::sleep(std::time::Duration::from_millis(20));
            };
            meanwhile();
            self.w
                .wf
                .task_respond(
                    json!({
                        "task_id": card["task_id"],
                        "expected_revision": card["revision"],
                        "command_id": format!("cmd-{}", card["task_id"].as_str().unwrap()),
                        "response": response,
                    }),
                    "local:test",
                )
                .unwrap();
            (step.join().unwrap(), card)
        })
    }

    /// The branch is where the run started: no commit was made.
    fn assert_no_commit(&self) {
        assert_eq!(self.head(), self.base);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn done_is_a_commit_git_has_on_the_runs_branch() {
    let run = Run::new().await;
    std::fs::write(run.wt.join("notes.md"), "after\n").unwrap();
    std::fs::write(run.wt.join("new.md"), "new\n").unwrap();

    let out = run.commit(4);

    assert_eq!(out.status, CallStatus::Succeeded, "{:?}", out.note);
    assert_eq!(out.action_outcome, Some(ActionOutcome::Done));
    assert_eq!(run.commits(), "1");
    assert_eq!(git(&run.wt, &["show", "HEAD:notes.md"]), "after");
    assert_eq!(git(&run.wt, &["show", "HEAD:new.md"]), "new");
    assert_eq!(git(&run.wt, &["status", "--porcelain"]), "");
    // The person's own branch did not move.
    assert_eq!(git(&run.repo, &["rev-parse", "main"]), run.base);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_nothing_to_commit_it_says_so_and_never_done() {
    let run = Run::new().await;

    let out = run.commit(4);

    assert_eq!(out.status, CallStatus::Failed);
    assert_eq!(
        out.note.as_deref(),
        Some("git_action.nothing_to_commit"),
        "its own code, not the one of a commit that failed"
    );
    assert_eq!(out.action_outcome, None);
    run.assert_no_commit();

    // After a commit a second one has nothing left to record.
    std::fs::write(run.wt.join("notes.md"), "after\n").unwrap();
    assert_eq!(run.commit(5).action_outcome, Some(ActionOutcome::Done));
    let again = run.commit(6);
    assert_eq!(again.note.as_deref(), Some("git_action.nothing_to_commit"));
    assert_eq!(again.action_outcome, None);
    assert_eq!(run.commits(), "1");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_commit_is_denied_and_commits_nothing() {
    let mut run = Run::new().await;
    std::fs::write(run.wt.join("notes.md"), "after\n").unwrap();
    // At this level a commit needs a person, and this run has nobody to ask.
    run.w
        .wf
        .governance_dial_set(json!({"value": 0}), "desktop")
        .unwrap();
    run.row.params["person"] = json!(false);

    let out = run.commit(4);

    assert_eq!(out.status, CallStatus::Blocked);
    assert_eq!(out.action_outcome, Some(ActionOutcome::Denied));
    assert_eq!(out.note.as_deref(), Some("governance.denied"));
    run.assert_no_commit();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_commit_that_failed_reports_no_outcome() {
    // The worktree is not on the run's branch any more.
    let run = Run::new().await;
    std::fs::write(run.wt.join("notes.md"), "after\n").unwrap();
    git(&run.wt, &["checkout", "-q", "-b", "elsewhere"]);
    let out = run.commit(4);
    assert_eq!(out.status, CallStatus::Failed);
    assert_eq!(out.note.as_deref(), Some("git_action.failed"));
    assert_eq!(out.action_outcome, None);
    run.assert_no_commit();

    // A secret file: blocked, as for every other commit.
    let run = Run::new().await;
    std::fs::write(run.wt.join("canary-secret.env"), "TOKEN=canary-value\n").unwrap();
    let out = run.commit(4);
    assert_eq!(out.status, CallStatus::Blocked);
    assert_eq!(out.note.as_deref(), Some(BLOCKED_SECRET));
    assert_eq!(out.action_outcome, None);
    run.assert_no_commit();
}

/// Tamma's commit records one parent. Of a merge that is still open it would keep the files and
/// lose the merge, so it is refused and the merge stays as it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_open_merge_is_not_committed_as_something_else() {
    let run = Run::new().await;
    std::fs::write(run.repo.join("base.md"), "landed\n").unwrap();
    git(&run.repo, &["add", "base.md"]);
    git(&run.repo, &["commit", "-q", "-m", "advance base"]);
    git(&run.wt, &["merge", "-q", "--no-ff", "--no-commit", "main"]);

    let out = run.commit(4);

    assert_eq!(out.status, CallStatus::Failed);
    assert_eq!(out.note.as_deref(), Some("git_action.failed"));
    assert_eq!(out.action_outcome, None);
    run.assert_no_commit();
    assert_eq!(
        git(&run.wt, &["rev-parse", "MERGE_HEAD"]),
        git(&run.repo, &["rev-parse", "main"])
    );
}

/// Tamma stopped after the commit and before its report: the cell sends the same step again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_before_the_report_makes_no_second_commit_and_is_still_done() {
    let mut run = Run::new().await;
    std::fs::write(run.wt.join("notes.md"), "after\n").unwrap();
    assert_eq!(run.commit(4).action_outcome, Some(ActionOutcome::Done));
    let made = run.head();

    // It asks for nothing again either: the commit it asks about is already there.
    run.w
        .wf
        .governance_dial_set(json!({"value": 0}), "desktop")
        .unwrap();
    run.row.params["person"] = json!(false);
    let out = run.commit(4);

    assert_eq!(out.status, CallStatus::Succeeded, "{:?}", out.note);
    assert_eq!(out.action_outcome, Some(ActionOutcome::Done));
    assert_eq!(run.head(), made);
    assert_eq!(run.commits(), "1");
}

/// The same stop, a moment earlier: the commit exists, the run's branch does not have it yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_before_the_branch_moved_puts_the_same_commit_on_it() {
    let run = Run::new().await;
    std::fs::write(run.wt.join("notes.md"), "after\n").unwrap();
    let made = run
        .w
        .wf
        .cloud_commit(&run.row, "commit-run-commit-4")
        .unwrap();
    run.assert_no_commit();

    let out = run.commit(4);

    assert_eq!(out.action_outcome, Some(ActionOutcome::Done));
    assert_eq!(json!(run.head()), made["head"]);
    assert_eq!(run.commits(), "1");
}

/// A commit after a model's turn in the same step is that step's own bookkeeping (the coded
/// flows), not something the flow asked for by name: it reports what it always did.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_commit_after_a_models_turn_is_unchanged() {
    let run = Run::new().await;
    let out = run.step(4, vec![turn_call(), commit_call()]);
    assert_eq!(out.status, CallStatus::Succeeded, "{:?}", out.note);
    assert_eq!(out.action_outcome, None);
    run.assert_no_commit();
}

/// Work the agent committed itself is committed: the step does not fail for it, and what it
/// reports is the branch as it is, once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_that_committed_everything_itself_is_done() {
    let run = Run::new().await;
    std::fs::write(run.wt.join("notes.md"), "after\n").unwrap();
    run.agent_commits("first");
    std::fs::write(run.wt.join("new.md"), "new\n").unwrap();
    let head = run.agent_commits("second");

    let out = run.commit(4);

    assert_eq!(out.status, CallStatus::Succeeded, "{:?}", out.note);
    assert_eq!(out.action_outcome, Some(ActionOutcome::Done));
    assert_eq!(run.head(), head, "no commit of its own on top");
    assert_eq!(run.commits(), "2");

    // A restart before the report finds it, and another step has nothing new.
    assert_eq!(run.commit(4).action_outcome, Some(ActionOutcome::Done));
    let again = run.commit(5);
    assert_eq!(again.note.as_deref(), Some("git_action.nothing_to_commit"));
    assert_eq!(again.action_outcome, None);

    // The same after a commit of Tamma's own.
    std::fs::write(run.wt.join("notes.md"), "tamma\n").unwrap();
    assert_eq!(run.commit(6).action_outcome, Some(ActionOutcome::Done));
    assert_eq!(
        run.commit(7).note.as_deref(),
        Some("git_action.nothing_to_commit")
    );
    std::fs::write(run.wt.join("notes.md"), "agent\n").unwrap();
    let head = run.agent_commits("third");
    assert_eq!(run.commit(8).action_outcome, Some(ActionOutcome::Done));
    assert_eq!(run.head(), head);
    assert_eq!(run.commits(), "4");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_that_committed_a_part_gets_the_rest_committed_on_top() {
    let run = Run::new().await;
    std::fs::write(run.wt.join("notes.md"), "after\n").unwrap();
    let part = run.agent_commits("a part");
    std::fs::write(run.wt.join("new.md"), "new\n").unwrap();

    let out = run.commit(4);

    assert_eq!(
        out.action_outcome,
        Some(ActionOutcome::Done),
        "{:?}",
        out.note
    );
    assert_eq!(run.commits(), "2");
    assert_eq!(git(&run.wt, &["rev-parse", "HEAD~1"]), part);
    assert_eq!(git(&run.wt, &["show", "HEAD:new.md"]), "new");
    assert_eq!(git(&run.wt, &["status", "--porcelain"]), "");
}

/// The agent's commits get the guard of Tamma's own: a secret one of them added counts, also
/// when a later one deleted it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_secret_in_an_agents_commit_is_blocked() {
    let run = Run::new().await;
    std::fs::write(run.wt.join("canary-secret.env"), "TOKEN=canary-value\n").unwrap();
    std::fs::write(run.wt.join("notes.md"), "after\n").unwrap();
    run.agent_commits("with a secret");
    std::fs::remove_file(run.wt.join("canary-secret.env")).unwrap();
    run.agent_commits("without it");

    let out = run.commit(4);

    assert_eq!(out.status, CallStatus::Blocked);
    assert_eq!(out.note.as_deref(), Some(BLOCKED_SECRET));
    assert_eq!(out.action_outcome, None);
}

/// The approval says what the agent committed: the counts wherever the card goes, the commits
/// and files only on this computer's card. A no is a no, and a yes is for what was shown.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_approval_shows_the_agents_commits() {
    let asked = || async {
        let run = Run::new().await;
        run.asks();
        std::fs::write(run.wt.join("notes.md"), "after\n").unwrap();
        let head = run.agent_commits("CANARY-SUBJECT");
        (run, head)
    };
    let (run, _) = asked().await;
    let (out, card) = tokio::task::block_in_place(|| run.commit_answered(4, "reject"));
    assert_eq!(out.action_outcome, Some(ActionOutcome::Denied));
    assert_eq!(out.status, CallStatus::Blocked);
    let shared = card["summary"].as_str().unwrap();
    assert!(
        shared.contains("already has 1 commit that Tamma did not make, changing 1 file."),
        "{shared}"
    );
    assert!(
        !shared.contains("CANARY") && !shared.contains("notes.md"),
        "{shared}"
    );
    let local = card["subject"]["local_summary"].as_str().unwrap();
    assert!(
        local.contains("CANARY-SUBJECT") && local.contains("notes.md"),
        "{local}"
    );

    let (run, head) = asked().await;
    let (out, _) = tokio::task::block_in_place(|| run.commit_answered(5, "accept"));
    assert_eq!(
        out.action_outcome,
        Some(ActionOutcome::Done),
        "{:?}",
        out.note
    );
    assert_eq!(run.head(), head);

    // Moved after it was approved: refused, whatever the worktree holds.
    let moved = run
        .w
        .wf
        .cloud_commit_step(&run.row, "commit-run-commit-6", Some(&run.base), None);
    assert!(moved.is_err());
}

/// `denied` is a person's or a rule's no. A question that could not be asked is neither.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_question_that_could_not_be_asked_is_not_a_no() {
    let mut run = Run::new().await;
    std::fs::write(run.wt.join("notes.md"), "after\n").unwrap();
    run.row.generation += 1;

    let out = run.commit(4);

    assert_eq!(out.status, CallStatus::Failed);
    assert_eq!(out.note.as_deref(), Some("git_action.failed"));
    assert_eq!(out.action_outcome, None);
    run.assert_no_commit();
}

/// A shell the agent left running commits while the card waits. No card showed that commit, so
/// the step stops, also when the agent had committed nothing before it was asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_commit_made_while_the_approval_waits_is_never_done() {
    let run = Run::new().await;
    run.asks();
    std::fs::write(run.wt.join("notes.md"), "after\n").unwrap();

    let (out, _) = tokio::task::block_in_place(|| {
        run.commit_answered_after(4, "accept", || {
            run.agent_commits("late");
        })
    });

    assert_eq!(out.status, CallStatus::Failed);
    assert_eq!(out.note.as_deref(), Some("git_action.failed"));
    assert_eq!(out.action_outcome, None);
    assert_eq!(run.commits(), "1", "the late commit, and none on top of it");
}

/// A secret the agent committed and took back again leaves nothing to commit, and still counts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_secret_that_was_taken_back_is_blocked_with_nothing_left_to_commit() {
    let run = Run::new().await;
    std::fs::write(run.wt.join("canary-secret.env"), "TOKEN=canary-value\n").unwrap();
    run.agent_commits("with a secret");
    std::fs::remove_file(run.wt.join("canary-secret.env")).unwrap();
    run.agent_commits("without it");

    let out = run.commit(4);

    assert_eq!(out.status, CallStatus::Blocked);
    assert_eq!(out.note.as_deref(), Some(BLOCKED_SECRET));
    assert_eq!(out.action_outcome, None);
}

impl Run {
    /// The person's branch goes on with `n` commits, each with a file of its own.
    fn advance_base(&self, n: usize) {
        for i in 0..n {
            let file = format!("base-{i}.md");
            std::fs::write(self.repo.join(&file), "landed\n").unwrap();
            git(&self.repo, &["add", &file]);
            git(&self.repo, &["commit", "-q", "-m", &format!("landed {i}")]);
        }
    }
}

/// What a merge of the base brought in is not the agent's: the card counts the merge as one, and
/// keeps the files it brought in apart.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_card_keeps_what_a_merge_brought_in_apart() {
    let run = Run::new().await;
    run.asks();
    std::fs::write(run.wt.join("notes.md"), "after\n").unwrap();
    run.agent_commits("own work");
    run.advance_base(3);
    git(
        &run.wt,
        &["merge", "-q", "--no-ff", "-m", "take the base", "main"],
    );
    let head = run.head();

    let own = run.w.wf.cloud_agent_commits(&run.row, &head).unwrap();
    let own = own.unwrap();
    let subjects: Vec<_> = own
        .commits
        .iter()
        .map(|c| c.split_once(' ').unwrap().1)
        .collect();
    assert_eq!(subjects, ["take the base", "own work"]);
    assert_eq!(own.merges, 1);
    assert_eq!(own.files, ["notes.md"]);
    assert_eq!(own.merged_files, ["base-0.md", "base-1.md", "base-2.md"]);

    let (out, card) = tokio::task::block_in_place(|| run.commit_answered(4, "accept"));
    assert_eq!(
        out.action_outcome,
        Some(ActionOutcome::Done),
        "{:?}",
        out.note
    );
    let shared = card["summary"].as_str().unwrap();
    assert!(
        shared.contains(
            "2 commits that Tamma did not make, 1 of them a merge, changing 1 file. Merging \
             brought in changes to 3 other files."
        ),
        "{shared}"
    );
    let local = card["subject"]["local_summary"].as_str().unwrap();
    assert!(
        local.contains("\nFiles: notes.md\nFiles from merging: base-0.md"),
        "{local}"
    );
}

/// The card is about the commit the approval is for, wherever the branch went since.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_card_reads_the_commits_of_the_head_it_was_asked_for() {
    let run = Run::new().await;
    std::fs::write(run.wt.join("notes.md"), "after\n").unwrap();
    let asked = run.agent_commits("first");
    std::fs::write(run.wt.join("new.md"), "new\n").unwrap();
    run.agent_commits("second");

    let own = run.w.wf.cloud_agent_commits(&run.row, &asked).unwrap();

    let own = own.unwrap();
    assert_eq!(own.commits.len(), 1);
    assert!(own.commits[0].ends_with(" first"));
    assert_eq!(own.files, ["notes.md"]);
}

/// Tamma's commit was on the branch and is not any more: that work is lost, and the step never
/// says there was nothing to do.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_branch_that_lost_tammas_commit_fails() {
    for (new_work, resealed) in [(false, false), (true, false), (true, true)] {
        let run = Run::new().await;
        std::fs::write(run.wt.join("notes.md"), "after\n").unwrap();
        assert_eq!(run.commit(4).action_outcome, Some(ActionOutcome::Done));
        if resealed {
            // The same commit sealed again stays one that the branch had.
            run.w
                .wf
                .cloud_commit(&run.row, "commit-run-commit-4")
                .unwrap();
        }
        git(&run.wt, &["reset", "-q", "--hard", &run.base]);
        if new_work {
            std::fs::write(run.wt.join("new.md"), "new\n").unwrap();
        }

        let out = run.commit(5);

        assert_eq!(out.status, CallStatus::Failed, "{new_work}");
        assert_eq!(
            out.note.as_deref(),
            Some("git_action.commit_lost"),
            "{new_work}"
        );
        assert_eq!(out.action_outcome, None, "{new_work}");
        run.assert_no_commit();
    }
}

/// Tamma's own sync moves the branch to a merge. The next step builds on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tammas_own_sync_loses_nothing() {
    let run = Run::new().await;
    std::fs::write(run.wt.join("notes.md"), "after\n").unwrap();
    assert_eq!(run.commit(4).action_outcome, Some(ActionOutcome::Done));
    run.advance_base(1);
    let (outcome, updated) = run.w.wf.cloud_sync(&run.row, None).unwrap();
    assert!(
        matches!(
            outcome,
            tamma_git::BranchSyncOutcome::Synced { changed: true, .. }
        ),
        "{outcome:?}"
    );
    assert_eq!(updated.unwrap()["head"], json!(run.head()));

    assert_eq!(
        run.commit(5).note.as_deref(),
        Some("git_action.nothing_to_commit")
    );
    assert_eq!(
        run.w.wf.cloud_agent_commits(&run.row, &run.head()).unwrap(),
        None
    );
    std::fs::write(run.wt.join("new.md"), "new\n").unwrap();
    let out = run.commit(6);
    assert_eq!(
        out.action_outcome,
        Some(ActionOutcome::Done),
        "{:?}",
        out.note
    );
}

/// A commit after a turn is sealed and stays off the branch, its work in the worktree. That is
/// no lost work, until the worktree does not have it either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_commit_that_was_only_sealed_is_not_lost_while_the_worktree_has_it() {
    let sealed = || async {
        let run = Run::new().await;
        std::fs::write(run.wt.join("notes.md"), "after\n").unwrap();
        run.w.wf.cloud_commit(&run.row, "an-earlier-turn").unwrap();
        run.assert_no_commit();
        run
    };
    let run = sealed().await;
    let out = run.commit(5);
    assert_eq!(
        out.action_outcome,
        Some(ActionOutcome::Done),
        "{:?}",
        out.note
    );
    assert_eq!(git(&run.wt, &["show", "HEAD:notes.md"]), "after");

    // The agent committed it itself.
    let run = sealed().await;
    let head = run.agent_commits("own");
    let out = run.commit(5);
    assert_eq!(
        out.action_outcome,
        Some(ActionOutcome::Done),
        "{:?}",
        out.note
    );
    assert_eq!(run.head(), head);

    // Taken back out of the worktree.
    let run = sealed().await;
    git(&run.wt, &["checkout", "-q", "--", "notes.md"]);
    let out = run.commit(5);
    assert_eq!(out.note.as_deref(), Some("git_action.commit_lost"));
    assert_eq!(out.action_outcome, None);

    // Sealed with nothing in it: still nothing to commit.
    let run = Run::new().await;
    run.w.wf.cloud_commit(&run.row, "an-earlier-turn").unwrap();
    assert_eq!(
        run.commit(5).note.as_deref(),
        Some("git_action.nothing_to_commit")
    );
}

/// #1187's guard holds for a commit that is a step of its own: a weakened test is not committed,
/// also when an agent committed it itself, and the step after it commits the test as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_weakened_test_is_never_what_the_step_commits() {
    for agent_commits in [false, true] {
        let run = Run::new().await;
        std::fs::write(run.wt.join("notes.md"), "after\n").unwrap();
        std::fs::write(run.wt.join(TEST_FILE), WEAKENED_TEST).unwrap();
        if agent_commits {
            run.agent_commits("own work");
        }
        let before = run.head();

        let refused = run.commit(1);
        assert_eq!(
            (refused.status, refused.note.as_deref()),
            (CallStatus::NeedsRevision, Some(EXISTING_TESTS_EDITED)),
            "agent commits: {agent_commits}"
        );
        assert_eq!(refused.action_outcome, None);
        assert_eq!(run.head(), before, "nothing was committed");

        let done = run.commit(2);
        assert_eq!(done.action_outcome, Some(ActionOutcome::Done), "{done:?}");
        let show = |file: &str| git(&run.wt, &["show", &format!("HEAD:{file}")]);
        assert_eq!(show(TEST_FILE), BASE_TEST.trim_end());
        assert_eq!(show("notes.md"), "after");
    }
}

/// A flow's `after: [commit]` on a stage with a model's turn. The turn is the step's work, and it
/// may change no file (a plan, a report): then there is no commit and the step does not fail. What
/// it did change is committed on the branch, never with a weakened test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_with_a_commit_after_it_succeeds_with_and_without_changes() {
    let run = Run::new().await;
    let out = run.commit_after_turn(4);
    assert_eq!(
        (out.status, out.note.as_deref()),
        (CallStatus::Succeeded, None)
    );
    assert_eq!(out.action_outcome, None, "no word of a commit");
    run.assert_no_commit();

    std::fs::write(run.wt.join("notes.md"), "after\n").unwrap();
    let out = run.commit_after_turn(5);
    assert_eq!(out.action_outcome, Some(ActionOutcome::Done), "{out:?}");
    assert_eq!(run.commits(), "1");
    assert_eq!(git(&run.wt, &["show", "HEAD:notes.md"]), "after");

    // The next turn changes nothing on top of that.
    let out = run.commit_after_turn(6);
    assert_eq!(
        (out.status, out.action_outcome),
        (CallStatus::Succeeded, None)
    );
    assert_eq!(run.commits(), "1");

    for agent_commits in [false, true] {
        let run = Run::new().await;
        std::fs::write(run.wt.join(TEST_FILE), WEAKENED_TEST).unwrap();
        if agent_commits {
            run.agent_commits("own work");
        }
        let before = run.head();
        let out = run.commit_after_turn(4);
        assert_eq!(
            (out.status, out.note.as_deref()),
            (CallStatus::NeedsRevision, Some(EXISTING_TESTS_EDITED)),
            "agent commits: {agent_commits}"
        );
        assert_eq!(out.action_outcome, None);
        assert_eq!(run.head(), before);
    }

    // Lost work is no "nothing changed", also after a turn.
    git(&run.wt, &["reset", "-q", "--hard", &run.base]);
    let out = run.commit_after_turn(7);
    assert_eq!(out.note.as_deref(), Some("git_action.commit_lost"));
}

/// An agent that amends the commit the run started from takes it off the branch. That is lost
/// work, with and without a commit of Tamma's, and before anybody is asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_branch_that_lost_its_base_is_never_done() {
    for tamma_committed in [false, true] {
        let mut run = Run::new().await;
        if tamma_committed {
            std::fs::write(run.wt.join("notes.md"), "after\n").unwrap();
            assert_eq!(run.commit(4).action_outcome, Some(ActionOutcome::Done));
            git(&run.wt, &["reset", "-q", "--soft", &run.base]);
        }
        std::fs::write(run.wt.join("new.md"), "new\n").unwrap();
        git(&run.wt, &["add", "-A"]);
        git(&run.wt, &["commit", "-q", "--amend", "-m", "base, amended"]);
        let amended = run.head();
        run.asks();
        run.row.params["person"] = json!(false);

        let out = run.commit(5);

        assert_eq!(
            (out.status, out.note.as_deref()),
            (CallStatus::Failed, Some("git_action.commit_lost")),
            "Tamma committed: {tamma_committed}"
        );
        assert_eq!(out.action_outcome, None);
        assert_eq!(run.head(), amended);
    }
}

/// The restart paths ask nothing and check no test again. A test weakened in between is in neither
/// the commit they report nor on the branch, and the next step refuses it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_never_takes_in_a_test_weakened_since() {
    let run = Run::new().await;
    std::fs::write(run.wt.join("notes.md"), "after\n").unwrap();
    assert_eq!(run.commit(4).action_outcome, Some(ActionOutcome::Done));
    let made = run.head();
    std::fs::write(run.wt.join(TEST_FILE), WEAKENED_TEST).unwrap();
    assert_eq!(run.commit(4).action_outcome, Some(ActionOutcome::Done));
    assert_eq!(run.head(), made);
    assert_eq!(
        git(&run.wt, &["show", &format!("HEAD:{TEST_FILE}")]),
        BASE_TEST.trim_end()
    );
    let next = run.commit(5);
    assert_eq!(next.note.as_deref(), Some(EXISTING_TESTS_EDITED));
    assert_eq!(run.head(), made);

    // Stopped before the branch moved: the worktree is not what was sealed any more.
    let run = Run::new().await;
    std::fs::write(run.wt.join("notes.md"), "after\n").unwrap();
    run.w
        .wf
        .cloud_commit(&run.row, "commit-run-commit-4")
        .unwrap();
    std::fs::write(run.wt.join(TEST_FILE), WEAKENED_TEST).unwrap();
    let out = run.commit(4);
    assert_eq!(out.note.as_deref(), Some("git_action.failed"));
    assert_eq!(out.action_outcome, None);
    run.assert_no_commit();
}

/// A test that is gone, or has another name, is as edited as one with other content.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deleted_or_renamed_test_is_never_committed() {
    for renamed in [false, true] {
        for agent_commits in [false, true] {
            let what = format!("renamed: {renamed}, agent commits: {agent_commits}");
            let run = Run::new().await;
            let test = run.wt.join(TEST_FILE);
            if renamed {
                std::fs::rename(&test, run.wt.join("other.test.js")).unwrap();
            } else {
                std::fs::remove_file(&test).unwrap();
            }
            if agent_commits {
                run.agent_commits("own work");
            }
            let before = run.head();

            let out = run.commit(4);

            assert_eq!(
                (out.status, out.note.as_deref()),
                (CallStatus::NeedsRevision, Some(EXISTING_TESTS_EDITED)),
                "{what}"
            );
            assert_eq!(out.action_outcome, None, "{what}");
            assert_eq!(run.head(), before, "{what}");
        }
    }
}

/// Something still writes between the check of the tests and the commit: the commit takes only
/// the tree that was checked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tree_that_changed_after_its_tests_were_checked_is_not_committed() {
    let run = Run::new().await;
    std::fs::write(run.wt.join("notes.md"), "after\n").unwrap();
    let tamma_workflows::cloud_tests::TestGuard::Unchanged {
        tree: Some(checked),
        ..
    } = run.w.wf.guard_cloud_tests(&run.row)
    else {
        panic!("the tests are as they were");
    };
    std::fs::write(run.wt.join(TEST_FILE), WEAKENED_TEST).unwrap();

    let out = run.w.wf.cloud_commit_step(
        &run.row,
        "commit-run-commit-4",
        Some(&run.base),
        Some(&checked),
    );

    let refused = out.unwrap_err();
    assert!(
        refused.message.contains("changed after its checks"),
        "{refused:?}"
    );
    run.assert_no_commit();
}

/// `core.autocrlf=true`, as Git for Windows sets it: files have CRLF on disk and LF in a commit.
/// Tamma's snapshot is staged by the same git with the same settings, so an agent's own commit
/// is the whole work and gets no second one on top.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agents_commit_with_autocrlf_is_the_tree_tamma_sees() {
    let run = Run::new().await;
    git(&run.repo, &["config", "core.autocrlf", "true"]);
    let crlf = |file: &str, text: &str| {
        std::fs::write(run.wt.join(file), text.replace('\n', "\r\n")).unwrap();
    };
    crlf("notes.md", "after\nmore\n");
    crlf("new.md", "new\nfile\n");
    crlf(TEST_FILE, BASE_TEST);
    let own = run.agent_commits("own work");
    // The same bytes written again: git's record of the file times no longer says "unchanged".
    crlf("notes.md", "after\nmore\n");

    let out = run.commit(4);

    assert_eq!(out.action_outcome, Some(ActionOutcome::Done), "{out:?}");
    assert_eq!(run.head(), own, "no commit on top of the agent's");
    assert_eq!(run.commits(), "1");
    assert_eq!(git(&run.wt, &["show", "HEAD:notes.md"]), "after\nmore");
    assert_eq!(
        std::fs::read_to_string(run.wt.join("notes.md")).unwrap(),
        "after\r\nmore\r\n"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_inline_commit_returns_denied_not_failed() {
    let run = Run::new().await;
    run.asks();
    std::fs::write(run.wt.join("notes.md"), "edited\n").unwrap();

    // Reject the pending commit approval card once it opens.
    let wf_bg = run.w.wf.clone();
    let responder = std::thread::spawn(move || {
        for _ in 0..80 {
            let inbox = wf_bg.task_inbox(json!({})).unwrap();
            if let Some(t) = inbox["tasks"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|t| t["action_key"] == COMMIT_ACTION && t["state"] == "pending")
            {
                let tid = t["task_id"].as_str().unwrap().to_owned();
                wf_bg
                    .task_respond(
                        json!({
                            "task_id": tid,
                            "expected_revision": 1,
                            "command_id": "cmd-deny-inline-commit",
                            "response": "reject",
                        }),
                        "local:person",
                    )
                    .unwrap();
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        false
    });

    let out = tokio::task::block_in_place(|| {
        let exec = DaemonExecutor::new(
            Some(run.w.hub.clone()),
            Some(run.repo.clone()),
            Arc::downgrade(&run.w.wf),
            Some(run.row.clone()),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        let mut directive = lone_step("implement");
        directive.step_seq = 3;
        directive.exact_calls = vec![turn_call(), commit_call()];
        let cancel = CancellationToken::new();
        let ctx = StepContext {
            run_id: "run-inline-deny",
            depth: 0,
            directive: &directive,
            cancel: &cancel,
        };
        let mut delivery = Delivery::default();
        exec.git_action(&ctx, "commit", &mut delivery)
    });
    assert!(
        responder.join().unwrap(),
        "commit card must open at dial 25"
    );
    assert_eq!(out.action_outcome, Some(ActionOutcome::Denied), "{out:?}");
    assert_eq!(out.status, CallStatus::Blocked, "{out:?}");
    run.assert_no_commit();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn technical_push_failure_preserves_review_approval_for_retry() {
    let run = Run::new().await;
    tokio::task::block_in_place(|| {
        let exec = DaemonExecutor::new(
            Some(run.w.hub.clone()),
            Some(run.repo.clone()),
            Arc::downgrade(&run.w.wf),
            Some(run.row.clone()),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        {
            let mut d = exec.delivery.lock().unwrap();
            d.approved = true;
        }
        let push_call = ExactCall::GitAction {
            action_key: "push".into(),
            base_ref: None,
            allow_detached: None,
        };
        let mut directive = lone_step("push");
        directive.step_seq = 5;
        directive.exact_calls = vec![push_call.clone()];
        let cancel = CancellationToken::new();
        let ctx = StepContext {
            run_id: "run-push-tech-fail",
            depth: 0,
            directive: &directive,
            cancel: &cancel,
        };
        // No `delivery.change` -> technical failure (`git_action.failed`, NOT `ActionOutcome::Denied`).
        let out = exec.execute(&ctx, &push_call);
        assert_ne!(out.status, CallStatus::Succeeded);
        assert_ne!(out.action_outcome, Some(ActionOutcome::Denied));
        assert!(
            exec.delivery.lock().unwrap().approved,
            "technical delivery failure must preserve review approval for retry"
        );
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn working_tree_review_diff_captures_uncommitted_changes_when_no_commit_recorded() {
    let run = Run::new().await;
    std::fs::write(run.wt.join("notes.md"), "updated-by-child\n").unwrap();
    std::fs::write(run.wt.join("new_feature.txt"), "brand new file\n").unwrap();

    let diff = tokio::task::block_in_place(|| {
        let exec = DaemonExecutor::new(
            Some(run.w.hub.clone()),
            Some(run.repo.clone()),
            Arc::downgrade(&run.w.wf),
            Some(run.row.clone()),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        let _ = exec.worktree.set(run.wt.clone());
        let mut directive = lone_step("review");
        directive.step_seq = 6;
        let cancel = CancellationToken::new();
        let ctx = StepContext {
            run_id: "run-wt-diff",
            depth: 0,
            directive: &directive,
            cancel: &cancel,
        };
        String::from_utf8(exec.working_tree_review_diff(&ctx).unwrap().0).unwrap()
    });
    assert!(
        diff.contains("updated-by-child"),
        "working-tree review diff must include modified tracked files: {diff}"
    );
    assert!(
        diff.contains("brand new file"),
        "working-tree review diff must include new untracked files: {diff}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn working_tree_review_diff_fails_closed_on_damaged_nested_git_and_corrupt_head_ref() {
    let run = Run::new().await;
    // 1. Damaged nested `.git` directory inside a healthy parent repository must fail closed
    // instead of walking up to the parent repository.
    let nested = run.wt.join("nested-damaged");
    std::fs::create_dir_all(nested.join(".git")).unwrap();

    // 2. Corrupt branch ref in a standalone repository must fail closed instead of looking
    // like an unborn branch.
    let corrupt_dir = tempfile::tempdir().unwrap();
    git(corrupt_dir.path(), &["init", "-q", "-b", "main"]);
    git(corrupt_dir.path(), &["config", "user.email", "t@e.com"]);
    git(corrupt_dir.path(), &["config", "user.name", "T"]);
    std::fs::write(corrupt_dir.path().join("a.txt"), "one\n").unwrap();
    git(corrupt_dir.path(), &["add", "."]);
    git(
        corrupt_dir.path(),
        &["commit", "-q", "--no-verify", "-m", "init"],
    );
    std::fs::write(
        corrupt_dir.path().join(".git/refs/heads/main"),
        "not-a-valid-sha\n",
    )
    .unwrap();

    tokio::task::block_in_place(|| {
        let mut directive = lone_step("review");
        directive.step_seq = 7;
        let cancel = CancellationToken::new();
        let ctx = StepContext {
            run_id: "run-wt-diff-damaged",
            depth: 0,
            directive: &directive,
            cancel: &cancel,
        };

        let exec_nested = DaemonExecutor::new(
            Some(run.w.hub.clone()),
            Some(run.repo.clone()),
            Arc::downgrade(&run.w.wf),
            Some(run.row.clone()),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        let _ = exec_nested.worktree.set(nested.clone());
        assert!(
            exec_nested.working_tree_review_diff(&ctx).is_err(),
            "damaged nested .git inside healthy parent must fail closed"
        );

        let exec_corrupt = DaemonExecutor::new(
            Some(run.w.hub.clone()),
            Some(run.repo.clone()),
            Arc::downgrade(&run.w.wf),
            Some(run.row.clone()),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        let _ = exec_corrupt.worktree.set(corrupt_dir.path().to_path_buf());
        assert!(
            exec_corrupt.working_tree_review_diff(&ctx).is_err(),
            "corrupt branch ref must fail closed instead of returning empty diff"
        );

        // 3. A nested checkout that lost its `.git` entry inside a healthy parent repository
        // must fail closed rather than reviewing unrelated parent changes.
        let lost_git = run.wt.join("nested-lost-git");
        std::fs::create_dir_all(&lost_git).unwrap();
        let exec_lost = DaemonExecutor::new(
            Some(run.w.hub.clone()),
            Some(run.repo.clone()),
            Arc::downgrade(&run.w.wf),
            Some(run.row.clone()),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        let _ = exec_lost.worktree.set(lost_git);
        assert!(
            exec_lost.working_tree_review_diff(&ctx).is_err(),
            "nested checkout without .git inside a parent repo must fail closed"
        );

        // 4. A genuinely unborn branch in a standalone repo returns an empty diff cleanly.
        let unborn_dir = tempfile::tempdir().unwrap();
        git(unborn_dir.path(), &["init", "-q", "-b", "main"]);
        let exec_unborn = DaemonExecutor::new(
            Some(run.w.hub.clone()),
            Some(run.repo.clone()),
            Arc::downgrade(&run.w.wf),
            Some(run.row.clone()),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        let _ = exec_unborn.worktree.set(unborn_dir.path().to_path_buf());
        assert_eq!(
            exec_unborn.working_tree_review_diff(&ctx).unwrap().0,
            Vec::<u8>::new(),
            "genuine unborn branch with no pending files must return empty diff cleanly"
        );
        // Pending staged and untracked files on an unborn branch MUST be included in review diff.
        std::fs::write(unborn_dir.path().join("staged.txt"), "staged hello\n").unwrap();
        std::fs::write(unborn_dir.path().join("untracked.txt"), "untracked hello\n").unwrap();
        let add_ok = std::process::Command::new("git")
            .current_dir(unborn_dir.path())
            .args(["add", "staged.txt"])
            .status()
            .unwrap()
            .success();
        assert!(add_ok);
        let unborn_diff =
            String::from_utf8_lossy(&exec_unborn.working_tree_review_diff(&ctx).unwrap().0)
                .into_owned();
        assert!(
            unborn_diff.contains("staged hello") && unborn_diff.contains("untracked hello"),
            "unborn branch must include both staged and untracked files: {unborn_diff}"
        );
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn partial_review_blocks_yes_allows_no_skips_unchanged_retry_and_refuses_auto_answer() {
    use tamma_brain_client::driver::PendingHuman;
    use tamma_brain_client::protocol::{AwaitHumanDirective, HumanWaitKind, WaitOption};

    let run = Run::new().await;
    // Write a >256 KB uncommitted diff across two files so `format_bounded_diff` cuts it.
    std::fs::write(
        run.wt.join("big_first.txt"),
        format!("{}\n", "a".repeat(200 * 1024)),
    )
    .unwrap();
    std::fs::write(
        run.wt.join("big_second.txt"),
        format!("{}\n", "b".repeat(120 * 1024)),
    )
    .unwrap();

    let turns_started = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let exec = DaemonExecutor::new(
        Some(run.w.hub.clone()),
        Some(run.repo.clone()),
        Arc::downgrade(&run.w.wf),
        Some(run.row.clone()),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    let _ = exec.worktree.set(run.wt.clone());
    // Default hub only has stdin/scripted accounts -> full 256 KB review diff limit.
    assert_eq!(
        exec.review_diff_limit(),
        tamma_workflows::cloud_inputs::MAX_REVIEW_DIFF
    );

    let review_dir = |seq: u32| {
        let mut d = lone_step("review");
        d.step_seq = seq;
        d.role = Role::Reviewer;
        d.exact_calls = vec![ExactCall::ProviderTurn {
            role: Role::Reviewer,
            tier: ModelTier::Balanced,
            allowed_tools: vec!["read".into()],
            max_turns: Some(2),
            skill: None,
            timeout_ms: None,
        }];
        d
    };

    // 1. A NO on a partial review still counts as a normal NO (`NeedsRevision`, `Some(false)`).
    let cnt = turns_started.clone();
    run.w.account.next_turn_from(move |_| {
        cnt.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        super::triage_run::reply(
            json!({"verdict": "request_changes", "issues": [{"id": "F1", "severity": "major", "description": "fix first file"}]}).to_string(),
        )
    });
    let no_out = tokio::task::block_in_place(|| {
        let d = review_dir(10);
        let cancel = CancellationToken::new();
        let ctx = StepContext {
            run_id: "run-partial-1",
            depth: 0,
            directive: &d,
            cancel: &cancel,
        };
        exec.execute(&ctx, &d.exact_calls[0])
    });
    assert_eq!(no_out.status, CallStatus::NeedsRevision);
    assert_eq!(no_out.review_approved, Some(false));
    assert_eq!(turns_started.load(std::sync::atomic::Ordering::SeqCst), 1);

    // 2. A YES on a partial review NEVER passes: returns `Blocked`, `review_approved: None`,
    // short code `review_partial` (no filenames in wire note!), local `wait_note` names unseen
    // files, and `wait_requires_person` blocks auto-answer at every level.
    let cnt = turns_started.clone();
    run.w.account.next_turn_from(move |_| {
        cnt.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        super::triage_run::reply(json!({"verdict": "approve", "issues": []}).to_string())
    });
    let yes_out = tokio::task::block_in_place(|| {
        let d = review_dir(11);
        let cancel = CancellationToken::new();
        let ctx = StepContext {
            run_id: "run-partial-1",
            depth: 0,
            directive: &d,
            cancel: &cancel,
        };
        exec.execute(&ctx, &d.exact_calls[0])
    });
    assert_eq!(yes_out.status, CallStatus::Blocked);
    assert_eq!(yes_out.review_approved, None);
    assert_eq!(yes_out.note.as_deref(), Some("review_partial"));
    assert_eq!(turns_started.load(std::sync::atomic::Ordering::SeqCst), 2);

    // The server emits the `blocked` escalation card on `step_seq + 1` (review step 11 -> card 12).
    let blocked_wait = AwaitHumanDirective {
        wait_id: "w-partial".into(),
        step_seq: 12,
        stage_id: "review".into(),
        kind: HumanWaitKind::Escalation,
        reason_code: Some("blocked".into()),
        question: "Step blocked".into(),
        options: vec![
            WaitOption {
                id: "retry".into(),
                label: "Retry".into(),
                orchestrator: true,
                action_key: None,
            },
            WaitOption {
                id: "abort".into(),
                label: "Abort".into(),
                orchestrator: false,
                action_key: None,
            },
        ],
        action_key: None,
        assumed: None,
        assumption_reason: None,
        expires_at_ms: 0,
        questions: Vec::new(),
        binds: None,
        question_fill: None,
        questions_from: None,
        reads_stages: Vec::new(),
        answer_stays_local: Some(false),
    };
    let local_note = exec.wait_note(&blocked_wait).expect("local wait_note");
    assert!(local_note.contains("The reviewer saw only part of this change."));
    assert!(local_note.contains("big_second.txt"));
    assert!(exec.wait_requires_person(&blocked_wait));
    let pending =
        PendingHuman::from_directive("run-partial-1", blocked_wait.clone()).with_person_only();
    assert!(!pending.takes_auto("retry"));
    assert!(!pending.takes_auto("abort"));

    // A later `blocked` wait in the same `review` stage (step 14 != 11 + 1) must NOT inherit it.
    let mut later_same_stage = blocked_wait.clone();
    later_same_stage.step_seq = 14;
    assert_eq!(
        exec.wait_note(&later_same_stage),
        None,
        "later blocked wait in same stage must not inherit old partial-review note"
    );
    assert!(!exec.wait_requires_person(&later_same_stage));

    // An unrelated `blocked` wait on another stage (e.g. `sync`) must NOT inherit the
    // partial-review note or become person-only!
    let mut unrelated_sync = blocked_wait;
    unrelated_sync.stage_id = "sync".into();
    unrelated_sync.step_seq = 99;
    assert_eq!(
        exec.wait_note(&unrelated_sync),
        None,
        "unrelated blocked wait on sync must not show partial-review note"
    );
    assert!(
        !exec.wait_requires_person(&unrelated_sync),
        "unrelated blocked wait on sync must not be locked person-only by partial review"
    );

    // A child-workflow partial review records its block under both the child run id and the
    // parent workflow (`stage_id = "implement"`); `child_escalated` at `implement` surfaces it
    // ONLY while the child's own block is still active, and never after the child clears it.
    {
        let child_run_id = "devrun-child-1";
        let child_own_block = tamma_workflows::cloud_inputs::PartialReviewBlock {
            hash: "child-hash".into(),
            note: "The reviewer saw only part of this change. Unseen: sub.rs".into(),
            run_id: child_run_id.into(),
            stage_id: "review".into(),
            step_seq: 4,
        };
        let parent_child_block = tamma_workflows::cloud_inputs::PartialReviewBlock {
            hash: "child-hash".into(),
            note: "The reviewer saw only part of this change. Unseen: sub.rs".into(),
            run_id: child_run_id.into(),
            stage_id: "implement".into(),
            step_seq: 0,
        };
        run.w
            .wf
            .record_partial_review_block(child_run_id, &child_own_block)
            .unwrap();
        run.w
            .wf
            .record_partial_review_block(&run.row.workflow_id, &parent_child_block)
            .unwrap();
        let child_exec = DaemonExecutor::new(
            Some(run.w.hub.clone()),
            Some(run.repo.clone()),
            Arc::downgrade(&run.w.wf),
            Some(run.row.clone()),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        let child_esc = AwaitHumanDirective {
            wait_id: "w-child-esc".into(),
            step_seq: 5,
            stage_id: "implement".into(),
            kind: HumanWaitKind::Escalation,
            reason_code: Some("child_escalated".into()),
            question: "Subtask escalated".into(),
            options: Vec::new(),
            action_key: None,
            assumed: None,
            assumption_reason: None,
            expires_at_ms: 0,
            questions: Vec::new(),
            binds: None,
            question_fill: None,
            questions_from: None,
            reads_stages: Vec::new(),
            answer_stays_local: None,
        };
        let child_note = child_exec
            .wait_note(&child_esc)
            .expect("child_escalated at implement must surface partial-review note");
        assert!(child_note.contains("sub.rs"), "{child_note}");
        assert!(child_exec.wait_requires_person(&child_esc));

        let mut other_child_esc = child_esc.clone();
        other_child_esc.stage_id = "plan".into();
        assert_eq!(child_exec.wait_note(&other_child_esc), None);
        assert!(!child_exec.wait_requires_person(&other_child_esc));

        // Once the child clears its own block, even an implement `child_escalated` stops matching.
        run.w.wf.clear_partial_review_block(child_run_id).unwrap();
        assert_eq!(child_exec.wait_note(&child_esc), None);
        assert!(!child_exec.wait_requires_person(&child_esc));

        // Restore the original partial-review block for step 3 below.
        let _ = run.w.wf.clear_partial_review_block(&run.row.workflow_id);
        if let Some(orig) = exec.delivery.lock().unwrap().partial_review_block.clone() {
            let _ = run
                .w
                .wf
                .record_partial_review_block(&run.row.workflow_id, &orig);
        }
    }

    // Also verify full-server `step_failed` at `push` surfaces `done_checks` local note.
    exec.delivery.lock().unwrap().done_checks = Some(Zeroizing::new(
        "Missing item X. Your work is safe on branch `feat/x`. Answering here only repeats the check."
            .into(),
    ));
    let push_failed_wait = AwaitHumanDirective {
        wait_id: "w-push-failed".into(),
        step_seq: 13,
        stage_id: "push".into(),
        kind: HumanWaitKind::Escalation,
        reason_code: Some("step_failed".into()),
        question: "The push stage is still not done".into(),
        options: Vec::new(),
        action_key: None,
        assumed: None,
        assumption_reason: None,
        expires_at_ms: 0,
        questions: Vec::new(),
        binds: None,
        question_fill: None,
        questions_from: None,
        reads_stages: Vec::new(),
        answer_stays_local: None,
    };
    let push_note = exec
        .wait_note(&push_failed_wait)
        .expect("push step_failed must show done_checks local note");
    assert!(push_note.contains("Missing item X"));
    assert!(push_note.contains("feat/x"));

    // 3. Retry with the same unchanged diff (even on a fresh executor simulating restart)
    // must NOT start another AI turn.
    let exec_restarted = DaemonExecutor::new(
        Some(run.w.hub.clone()),
        Some(run.repo.clone()),
        Arc::downgrade(&run.w.wf),
        Some(run.row.clone()),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    let _ = exec_restarted.worktree.set(run.wt.clone());
    let retry_out = tokio::task::block_in_place(|| {
        let d = review_dir(12);
        let cancel = CancellationToken::new();
        let ctx = StepContext {
            run_id: "run-partial-1",
            depth: 0,
            directive: &d,
            cancel: &cancel,
        };
        exec_restarted.execute(&ctx, &d.exact_calls[0])
    });
    assert_eq!(retry_out.status, CallStatus::Blocked);
    assert_eq!(retry_out.review_approved, None);
    assert_eq!(retry_out.note.as_deref(), Some("review_partial"));
    assert_eq!(
        turns_started.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "retrying an unchanged partial diff must not start another AI turn"
    );

    // 4. Multi-seat panel: seat 0 partial yes must NOT abort seat 1; seat 1 `no` still runs
    // and wins, clearing the partial-review block at `finish_seat_review`.
    let _ = run.w.wf.clear_partial_review_block(&run.row.workflow_id);
    exec.delivery.lock().unwrap().partial_review_block = None;
    let panel_turns = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let pc1 = panel_turns.clone();
    run.w.account.next_turn_from(move |_| {
        pc1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        super::triage_run::reply(json!({"verdict": "approve", "issues": []}).to_string())
    });
    let pc2 = panel_turns.clone();
    run.w.account.next_turn_from(move |_| {
        pc2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        super::triage_run::reply(
            json!({"verdict": "request_changes", "issues": [{"id": "P1", "severity": "blocking", "description": "real bug"}]}).to_string(),
        )
    });
    let panel_dir = review_dir(20);
    let cancel = CancellationToken::new();
    let panel_ctx = StepContext {
        run_id: "run-partial-panel",
        depth: 0,
        directive: &panel_dir,
        cancel: &cancel,
    };
    let seat0 = tokio::task::block_in_place(|| {
        exec.execute_seat_review(
            &panel_ctx,
            CanonicalRole::Reviewer,
            0,
            &panel_dir.exact_calls[0],
        )
    });
    assert!(
        matches!(
            seat0,
            tamma_brain_client::SeatReviewOutcome::Undecided { ref outcome }
                if outcome.note.as_deref() == Some("review_partial")
        ),
        "seat 0 partial yes must be Undecided(review_partial), not Aborted"
    );
    let seat1 = tokio::task::block_in_place(|| {
        exec.execute_seat_review(
            &panel_ctx,
            CanonicalRole::Reviewer,
            1,
            &panel_dir.exact_calls[0],
        )
    });
    assert!(
        matches!(
            seat1,
            tamma_brain_client::SeatReviewOutcome::Voted {
                approved: false,
                ..
            }
        ),
        "seat 1 must still run and its rejection must be heard"
    );
    assert_eq!(panel_turns.load(std::sync::atomic::Ordering::SeqCst), 2);
    exec.finish_seat_review(
        &panel_ctx,
        false,
        tamma_brain_client::protocol::ReviewVotes {
            approved: 0,
            rejected: 1,
            undecided: 1,
        },
    )
    .unwrap();
    assert!(
        exec.delivery.lock().unwrap().partial_review_block.is_none(),
        "a rejecting seat must clear any pending partial-review block"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn partial_review_played_through_mock_brain_matches_real_step_seq_and_blocks_auto() {
    use super::triage_run::reply;
    use tamma_brain_client::mock::CatalogStage;
    use tamma_brain_client::protocol::{ExactCall, ModelTier, Role, StepDirective};

    let run = Run::new().await;
    let big = "y".repeat(300 * 1024);
    std::fs::write(run.wt.join("first_big.txt"), format!("{big}\n")).unwrap();
    std::fs::write(run.wt.join("second_unseen.txt"), "second unseen file\n").unwrap();

    let dir = StepDirective {
        step_id: "step-review".into(),
        step_seq: 0,
        stage_id: "review".into(),
        pack_version: "test@1.0.0".into(),
        workflow_version: "1".into(),
        role: Role::Reviewer,
        recommended_tier: ModelTier::Balanced,
        compiled_brief: "## Review\nReview this change.".into(),
        acceptance_checks: Vec::new(),
        exact_calls: vec![ExactCall::ProviderTurn {
            role: Role::Reviewer,
            tier: ModelTier::Balanced,
            allowed_tools: vec!["read".into()],
            max_turns: Some(2),
            skill: None,
            timeout_ms: None,
        }],
        max_retries: 0,
        directive_hash: "0".repeat(64),
        expires_at_ms: 0,
        watermark_id: "wm-partial".into(),
        review_vote: None,
        output_schema: None,
        labels: Vec::new(),
        step_kind: None,
        narration: None,
        timeout_ms: None,
        poll_interval_ms: None,
        retry_policy: None,
        approval_policy: None,
        reads_stages: Vec::new(),
        output: None,
        hash: None,
        for_each: None,
        brief_fill: None,
        prompt: None,
        seats: Vec::new(),
        after_calls: None,
        pass: None,
        count_targets: None,
    };
    run.w.mock.set_catalog_flow(
        "partial-review-flow",
        vec![CatalogStage::Step(Box::new(dir))],
    );
    run.w
        .account
        .next_turn_from(|_| reply(json!({"verdict": "approve", "issues": []}).to_string()));

    let exec = Arc::new(DaemonExecutor::new(
        Some(run.w.hub.clone()),
        Some(run.repo.clone()),
        Arc::downgrade(&run.w.wf),
        Some(run.row.clone()),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    ));
    let _ = exec.worktree.set(run.wt.clone());

    let start_params: tamma_brain_client::RunStartParams = serde_json::from_value(json!({
        "workflow_id": "partial-review-flow",
        "issue": {"title": "Partial review"},
        "wait": true,
    }))
    .unwrap();

    let drive_fut = run.w.svc.run_from_chat(start_params, exec);
    let check_fut = async {
        let mut found = None;
        for _ in 0..400 {
            let pending = run
                .w
                .svc
                .run_pending(serde_json::from_value(json!({})).unwrap())
                .unwrap();
            if pending["count"] == 1 {
                found = Some(pending["pending"][0].clone());
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        let wait = found.expect("real MockBrain never emitted blocked card");
        assert_eq!(wait["stage_id"], "review", "{wait}");
        assert_eq!(wait["reason_code"], "blocked", "{wait}");
        let note = wait["question"]
            .as_str()
            .expect("real MockBrain blocked card must carry the local partial-review note");
        assert!(
            note.contains("The reviewer saw only part of this change."),
            "{note}"
        );
        assert!(note.contains("second_unseen.txt"), "{note}");

        // An automatic answer MUST be refused on this real card (person-only at every level).
        let auto_err = run
            .w
            .svc
            .run_respond(
                serde_json::from_value(json!({
                    "run_id": wait["run_id"],
                    "wait_id": wait["wait_id"],
                    "choice": "retry",
                    "answered_by": "auto",
                }))
                .unwrap(),
            )
            .await
            .unwrap_err();
        assert!(
            auto_err.to_string().contains("person") || auto_err.to_string().contains("auto"),
            "expected auto-answer refusal, got: {auto_err}"
        );

        // Cancel cleanly so the run ends.
        let _ = run
            .w
            .svc
            .run_cancel(serde_json::from_value(json!({"run_id": wait["run_id"]})).unwrap());
    };
    let (_res, ()) = tokio::join!(drive_fut, check_fut);
}
