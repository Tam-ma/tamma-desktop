//! A commit is the same content under a new name. When it records exactly what the checks ran on
//! and the review approved, both stand and the push needs no second round; with any difference
//! they are cleared, as for every other change.

use super::commit_step::{git, Run};
use super::triage_run::reply;
use super::*;
use serde_json::json;
use std::sync::atomic::{AtomicU32, Ordering};
use tamma_brain_client::protocol::{ActionOutcome, ModelTier};
use tokio_util::sync::CancellationToken;

/// A run at the point where its change passed its checks and its review, with one executor for
/// all its steps, as while Tamma keeps running.
struct Reviewed {
    run: Run,
    exec: DaemonExecutor,
    seq: AtomicU32,
}

impl Reviewed {
    async fn new() -> Self {
        let me = Self::edited().await;
        let verify = me.verify();
        assert_eq!(verify.status, CallStatus::Succeeded, "{:?}", verify.note);
        me.review();
        assert!(me.stands(), "setup: checked and approved");
        me
    }

    /// The change is written; nothing was checked yet.
    async fn edited() -> Self {
        let mut run = Run::new().await;
        run.row.params["test_command"] = json!(["true", "test"]);
        run.row.params["confirmed_commands"] = json!([["true", "test"]]);
        std::fs::write(run.wt.join("notes.md"), "after\n").unwrap();
        let exec = DaemonExecutor::new(
            Some(run.w.hub.clone()),
            Some(run.repo.clone()),
            Arc::downgrade(&run.w.wf),
            Some(run.row.clone()),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        exec.worktree.set(run.wt.clone()).unwrap();
        Self {
            run,
            exec,
            seq: AtomicU32::new(1),
        }
    }

    fn step(&self, stage: &str, role: Role, call: ExactCall) -> CallOutcome {
        let mut directive = lone_step(stage);
        directive.role = role;
        directive.step_seq = self.seq.fetch_add(1, Ordering::SeqCst);
        directive.exact_calls = vec![call.clone()];
        let cancel = CancellationToken::new();
        let ctx = StepContext {
            run_id: "run-commit",
            depth: 0,
            directive: &directive,
            cancel: &cancel,
        };
        tokio::task::block_in_place(|| self.exec.execute(&ctx, &call))
    }

    fn verify(&self) -> CallOutcome {
        self.step(
            "checks",
            Role::Tester,
            ExactCall::VerifyGate {
                gate_id: "checks".into(),
                required_checks: vec!["test".into()],
                checks: vec![],
            },
        )
    }

    fn review(&self) {
        self.run
            .w
            .account
            .next_turn_from(|_| reply(r#"{"verdict":"approve","issues":[]}"#.into()));
        let out = self.step(
            "look",
            Role::Reviewer,
            ExactCall::ProviderTurn {
                role: Role::Reviewer,
                tier: ModelTier::Balanced,
                allowed_tools: vec!["read".into()],
                max_turns: Some(4),
                skill: None,
                timeout_ms: None,
            },
        );
        assert_eq!(out.review_approved, Some(true), "{:?}", out.note);
    }

    fn git_action(&self, key: &str) -> CallOutcome {
        self.step(
            key,
            Role::Orchestrator,
            ExactCall::GitAction {
                action_key: key.into(),
                base_ref: None,
                allow_detached: None,
            },
        )
    }

    fn commits(&self) {
        let out = self.git_action("commit");
        assert_eq!(
            out.action_outcome,
            Some(ActionOutcome::Done),
            "{:?}",
            out.note
        );
    }

    fn stands(&self) -> bool {
        let d = self.exec.delivery.lock().unwrap();
        d.verified && d.approved
    }

    /// The checks and the approval are gone, and a push says so.
    fn assert_cleared(&self) {
        {
            let d = self.exec.delivery.lock().unwrap();
            assert!(!d.verified && !d.approved && d.reviewed.is_none());
        }
        assert_eq!(
            self.git_action("push").note.as_deref(),
            Some("git_action.requires_approval")
        );
    }

    fn committed(&self, path: &str) -> String {
        git(&self.run.wt, &["show", &format!("HEAD:{path}")])
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_commit_of_exactly_what_was_checked_and_approved_keeps_both() {
    let r = Reviewed::new().await;

    r.commits();

    assert!(r.stands());
    assert_eq!(r.committed("notes.md"), "after");
    // The push goes past the question whether the change was checked and approved.
    assert_ne!(
        r.git_action("push").note.as_deref(),
        Some("git_action.requires_approval")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_more_than_was_checked_clears_both() {
    let r = Reviewed::new().await;
    std::fs::write(r.run.wt.join("extra.md"), "nobody checked this\n").unwrap();

    r.commits();

    assert_eq!(r.committed("extra.md"), "nobody checked this");
    r.assert_cleared();
}

/// Tamma's commit runs no hook, so a hook changes nothing in it. What one would have done, a
/// file rewritten after the review, clears both.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hook_does_not_run_and_a_rewritten_file_clears_both() {
    let r = Reviewed::new().await;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["pre-commit", "post-checkout", "post-commit"] {
            let hook = r.run.repo.join(".git/hooks").join(name);
            std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
            std::fs::write(
                &hook,
                "#!/bin/sh\necho rewritten > notes.md\ngit add notes.md\n",
            )
            .unwrap();
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    r.commits();
    assert_eq!(r.committed("notes.md"), "after");
    assert!(r.stands());

    let r = Reviewed::new().await;
    std::fs::write(r.run.wt.join("notes.md"), "rewritten\n").unwrap();
    r.commits();
    assert_eq!(r.committed("notes.md"), "rewritten");
    r.assert_cleared();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_merge_after_the_review_clears_both() {
    /// `main` moves on in the person's checkout.
    fn main_moves(r: &Reviewed) {
        std::fs::write(r.run.repo.join("base.md"), "landed\n").unwrap();
        git(&r.run.repo, &["add", "base.md"]);
        git(&r.run.repo, &["commit", "-q", "-m", "advance base"]);
    }

    // A finished merge: the commit after it holds the merged file too.
    let r = Reviewed::new().await;
    main_moves(&r);
    git(&r.run.wt, &["merge", "-q", "--no-ff", "--no-edit", "main"]);
    r.commits();
    assert_eq!(r.committed("base.md"), "landed");
    r.assert_cleared();

    // One that takes none of the other side's files leaves the same tree on another history.
    let r = Reviewed::new().await;
    main_moves(&r);
    let theirs = git(&r.run.repo, &["rev-parse", "main"]);
    let ours = git(
        &r.run.wt,
        &[
            "commit-tree",
            "HEAD^{tree}",
            "-p",
            "HEAD",
            "-p",
            &theirs,
            "-m",
            "ours",
        ],
    );
    git(&r.run.wt, &["reset", "-q", "--soft", &ours]);
    r.commits();
    r.assert_cleared();

    // An open merge is not committed at all.
    let r = Reviewed::new().await;
    main_moves(&r);
    git(
        &r.run.wt,
        &["merge", "-q", "--no-ff", "--no-commit", "main"],
    );
    let out = r.git_action("commit");
    assert_eq!(out.note.as_deref(), Some("git_action.failed"));
    r.assert_cleared();
}

/// The checks and the review were each passed, on two different contents: neither content had
/// both.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn checks_and_a_review_of_different_content_keep_nothing() {
    for commit_what_was_checked in [true, false] {
        let r = Reviewed::edited().await;
        let verify = r.verify();
        assert_eq!(verify.status, CallStatus::Succeeded, "{:?}", verify.note);
        std::fs::write(r.run.wt.join("notes.md"), "reviewed\n").unwrap();
        r.review();
        if commit_what_was_checked {
            std::fs::write(r.run.wt.join("notes.md"), "after\n").unwrap();
        }
        r.commits();
        r.assert_cleared();
    }
}

/// A flow with no check gate: an approval alone is not enough, before or after the commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_that_was_never_checked_still_asks() {
    let r = Reviewed::edited().await;
    r.review();
    r.commits();
    r.assert_cleared();
}

/// A new executor has no word of the checks or the review: it finds the commit, and asks.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_between_the_commit_and_its_report_never_invents_an_approval() {
    let r = Reviewed::new().await;
    r.commits();
    let made = r.run.head();
    let again = Reviewed {
        exec: {
            let exec = DaemonExecutor::new(
                Some(r.run.w.hub.clone()),
                Some(r.run.repo.clone()),
                Arc::downgrade(&r.run.w.wf),
                Some(r.run.row.clone()),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            );
            exec.worktree.set(r.run.wt.clone()).unwrap();
            exec
        },
        // The cell sends the same step again.
        seq: AtomicU32::new(r.seq.load(Ordering::SeqCst) - 1),
        run: r.run,
    };
    again.commits();
    assert_eq!(again.run.head(), made);
    again.assert_cleared();
}
