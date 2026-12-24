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

fn commit_call() -> ExactCall {
    ExactCall::GitAction {
        action_key: "commit".into(),
        base_ref: None,
        allow_detached: None,
    }
}

impl Run {
    async fn new() -> Self {
        let w = world_with_checkouts().await;
        let repo_dir = tempfile::tempdir().unwrap();
        let repo = std::fs::canonicalize(repo_dir.path()).unwrap();
        std::fs::write(repo.join("notes.md"), "before\n").unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.name", "Tamma Test"],
            &["config", "user.email", "tamma-test@example.invalid"],
            &["config", "core.autocrlf", "false"],
            &["add", "notes.md"],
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
        let cancel = CancellationToken::new();
        let ctx = StepContext {
            run_id: "run-commit",
            depth: 0,
            directive: &directive,
            cancel: &cancel,
        };
        tokio::task::block_in_place(|| exec.execute(&ctx, &commit_call()))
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
    let turn = ExactCall::ProviderTurn {
        role: Role::Implementer,
        tier: ModelTier::Balanced,
        allowed_tools: vec!["read".into()],
        max_turns: None,
        timeout_ms: None,
        skill: None,
    };
    let out = run.step(4, vec![turn, commit_call()]);
    assert_eq!(out.status, CallStatus::Succeeded, "{:?}", out.note);
    assert_eq!(out.action_outcome, None);
    run.assert_no_commit();
}
