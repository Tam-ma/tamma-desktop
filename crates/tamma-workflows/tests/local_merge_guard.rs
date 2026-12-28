//! Enforces the local-merge safety rules for `cloud_deliver_effects`:
//! - Never merge into the starting branch after a push, PR, or merge refusal (even at dial 100,
//!   even after a restart, even when the server sends `CloudDelivery::LocalMerge`).
//! - Never merge into the starting branch if a PR was opened in this run (even after a restart).
//! - Never merge into the starting branch when the repository has ANY remote (signed out,
//!   unbound, offline, or unknown `try_has_remote` error).
//! - For genuinely no-remote repositories, gate local merge under `git.merge.base` (level 100,
//!   `min_level = 100`): dial 95 and 99 ask; dial 100 or explicit user approval merges; a later
//!   `LocalMerge` for the same already-merged head reports `DeliveredLocalMerge` without asking
//!   or merging again.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use common::Harness;
use serde_json::{json, Value};
use tamma_git::{CheckoutMode, CreateRequest, Workspace, WorkspaceConfig};
use tamma_workflows::engine::{CloudDelivered, CloudDelivery};
use tamma_workflows::ports::{EffectRequest, Forge, PortError};

#[derive(Debug)]
enum RemoteState {
    None,
    PresentUnbound,
    PresentWithPr,
    UnknownError,
}

#[derive(Debug)]
struct TestForge {
    ws: Arc<Workspace>,
    state: Mutex<RemoteState>,
    push_calls: Mutex<usize>,
    pr_create_calls: Mutex<usize>,
    pr_merge_calls: Mutex<usize>,
    local_merge_calls: Mutex<usize>,
}

impl TestForge {
    fn new(ws: Arc<Workspace>, state: RemoteState) -> Self {
        Self {
            ws,
            state: Mutex::new(state),
            push_calls: Mutex::new(0),
            pr_create_calls: Mutex::new(0),
            pr_merge_calls: Mutex::new(0),
            local_merge_calls: Mutex::new(0),
        }
    }
}

impl Forge for TestForge {
    fn try_has_remote(&self, _repo: &Path) -> Result<bool, PortError> {
        match *self.state.lock().unwrap() {
            RemoteState::None => Ok(false),
            RemoteState::PresentUnbound | RemoteState::PresentWithPr => Ok(true),
            RemoteState::UnknownError => Err(PortError::fatal("git remote check failed")),
        }
    }

    fn try_lands_remotely(&self, _project_id: &str, _repo: &Path) -> Result<bool, PortError> {
        match *self.state.lock().unwrap() {
            RemoteState::PresentWithPr => Ok(true),
            _ => Ok(false),
        }
    }

    fn perform(&self, req: &EffectRequest) -> Result<Value, PortError> {
        let repo = req.repo_path.as_deref().unwrap();
        let head = req.head.as_deref().unwrap();
        let base = req.base_branch.as_deref().unwrap_or("refs/heads/main");
        let state = &*self.state.lock().unwrap();
        match req.action_key.as_str() {
            "effect:git.push" => {
                *self.push_calls.lock().unwrap() += 1;
                match state {
                    RemoteState::PresentWithPr => Ok(json!({
                        "mode": "github",
                        "repo": "acme/app",
                        "account_id": "gh-1",
                        "pushed": req.branch,
                        "head": head,
                    })),
                    _ => Ok(json!({
                        "mode": "local",
                        "skipped": "effect:git.push",
                        "head": head,
                    })),
                }
            }
            "effect:forge.pr.create" => {
                *self.pr_create_calls.lock().unwrap() += 1;
                match state {
                    RemoteState::PresentWithPr => Ok(json!({
                        "mode": "github",
                        "repo": "acme/app",
                        "account_id": "gh-1",
                        "head": head,
                        "pr": { "number": 42, "url": "https://github.com/acme/app/pull/42" },
                    })),
                    _ => Ok(json!({
                        "mode": "local",
                        "skipped": "effect:forge.pr.create",
                        "head": head,
                    })),
                }
            }
            "effect:git.merge.base" | "effect:forge.pr.merge" => {
                if req.previous.as_ref().is_some_and(|v| v["mode"] == "github") {
                    *self.pr_merge_calls.lock().unwrap() += 1;
                    return Ok(json!({"mode": "github", "merged": true, "head": head}));
                }
                *self.local_merge_calls.lock().unwrap() += 1;
                let (landing, _) = self
                    .ws
                    .land_local_into_root(repo, base, head)
                    .map_err(|e| PortError::fatal(e.to_string()))?;
                Ok(json!({
                    "mode": "local",
                    "merged": landing == tamma_git::Landing::Merged,
                    "base": base,
                    "head": head,
                }))
            }
            other => Err(PortError::fatal(format!("unexpected action {other}"))),
        }
    }

    fn reconcile(&self, _effect_key: &str) -> Option<Value> {
        None
    }
}

struct RepoFixture {
    h: Harness,
    repo: PathBuf,
    ws: Arc<Workspace>,
    base_oid: String,
    head_oid: String,
    change: Value,
}

impl RepoFixture {
    fn new() -> Self {
        let h = Harness::new();
        let repo = h.base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let ws = Arc::new(Workspace::open(WorkspaceConfig::new(h.base.join("worktrees"))).unwrap());
        let git = ws.git();
        git.cmd(&repo)
            .args(["init", "-q", "-b", "main"])
            .run()
            .unwrap();
        git.cmd(&repo)
            .args(["config", "user.name", "Test"])
            .run()
            .unwrap();
        git.cmd(&repo)
            .args(["config", "user.email", "test@example.invalid"])
            .run()
            .unwrap();
        git.cmd(&repo)
            .args(["config", "commit.gpgsign", "false"])
            .run()
            .unwrap();
        std::fs::write(repo.join("app.txt"), "original\n").unwrap();
        git.cmd(&repo).args(["add", "-A"]).run().unwrap();
        git.cmd(&repo)
            .args(["commit", "-q", "--no-verify", "-m", "initial"])
            .run()
            .unwrap();
        let base_oid = git.head(&repo).unwrap().unwrap();

        let rec = ws
            .create(&CreateRequest {
                repo_path: repo.clone(),
                workflow_id: "wf-local-guard".into(),
                base_ref: "refs/heads/main".into(),
                mode: CheckoutMode::default(),
                start_from_origin: false,
            })
            .unwrap();
        let wt = ws.active_path(&rec.worktree_id).unwrap();
        let branch = rec.branch.clone().unwrap();
        std::fs::write(wt.join("app.txt"), "changed\n").unwrap();
        git.cmd(&wt).args(["add", "-A"]).run().unwrap();
        git.cmd(&wt)
            .args(["commit", "-q", "--no-verify", "-m", "feature"])
            .run()
            .unwrap();
        let head_oid = git.head(&wt).unwrap().unwrap();
        let change = json!({
            "worktree_id": rec.worktree_id,
            "branch": branch,
            "base_branch": "refs/heads/main",
            "head": head_oid,
        });
        Self {
            h,
            repo,
            ws,
            base_oid,
            head_oid,
            change,
        }
    }

    fn open_workflows(&self, forge: Arc<TestForge>, dial: u8) -> Arc<tamma_workflows::Workflows> {
        let mut cfg = self.h.config();
        cfg.ports.workspace = Some(self.ws.clone());
        cfg.ports.forge = forge;
        let wf = Arc::new(common::open_after_tutorial(cfg, tamma_workflows::null_sink()).unwrap());
        wf.governance_dial_set(json!({"surface": "settings", "value": dial}), "local:test")
            .unwrap();
        wf
    }

    fn assert_main_untouched(&self) {
        let git = self.ws.git();
        assert_eq!(
            git.resolve_commit(&self.repo, "refs/heads/main")
                .unwrap()
                .oid,
            self.base_oid,
            "starting branch main must be byte-for-byte unchanged"
        );
        assert_eq!(
            std::fs::read(self.repo.join("app.txt")).unwrap(),
            b"original\n",
            "person's files must be byte-for-byte unchanged"
        );
    }

    fn assert_main_merged(&self) {
        let git = self.ws.git();
        assert_eq!(
            git.resolve_commit(&self.repo, "refs/heads/main")
                .unwrap()
                .oid,
            self.head_oid,
            "starting branch main should fast-forward to head"
        );
        assert_eq!(
            std::fs::read_to_string(self.repo.join("app.txt"))
                .unwrap()
                .trim(),
            "changed",
        );
    }

    fn start_run(&self, wf: &tamma_workflows::Workflows) -> tamma_workflows::engine::WorkflowRow {
        let started = wf
            .workflow_start(
                json!({
                    "definition_id": "adl.plan",
                    "project_id": "proj-guard",
                    "repo_path": self.repo.to_string_lossy(),
                    "brief": "Test local merge guard",
                    "wait": false,
                }),
                "local:test",
            )
            .unwrap();
        let id = started["workflow_id"].as_str().unwrap();
        wf.workflow_row(id).unwrap()
    }
}

#[test]
fn remote_repo_signed_out_or_unknown_never_local_merges_even_at_dial_100() {
    for state in [RemoteState::PresentUnbound, RemoteState::UnknownError] {
        let fx = RepoFixture::new();
        let forge = Arc::new(TestForge::new(fx.ws.clone(), state));
        let wf = fx.open_workflows(forge.clone(), 100);
        let row = fx.start_run(&wf);

        // PullRequest delivery must NOT fall back to local merge when remote exists or is unknown.
        let r1 = wf
            .cloud_deliver_effects(&row, &fx.change, CloudDelivery::PullRequest, || false)
            .unwrap();
        assert_eq!(r1, CloudDelivered::Denied);
        // Server sending LocalMerge afterwards must ALSO be denied without touching main.
        let r2 = wf
            .cloud_deliver_effects(&row, &fx.change, CloudDelivery::LocalMerge, || false)
            .unwrap();
        assert_eq!(r2, CloudDelivered::Denied);
        assert_eq!(*forge.local_merge_calls.lock().unwrap(), 0);
        fx.assert_main_untouched();
    }
}

#[test]
fn opened_pr_blocks_subsequent_local_merge_including_after_restart() {
    let fx = RepoFixture::new();
    let forge = Arc::new(TestForge::new(fx.ws.clone(), RemoteState::PresentWithPr));
    let wf = fx.open_workflows(forge.clone(), 100);
    let row = fx.start_run(&wf);

    // Step 1: open_pull_request opens PR #42 on GitHub.
    let r1 = wf
        .cloud_deliver_effects(&row, &fx.change, CloudDelivery::PullRequest, || false)
        .unwrap();
    assert_eq!(r1, CloudDelivered::Delivered);

    // Step 2: server sends LocalMerge immediately -> returns Denied (so server ends as
    // delivered_via_pr without claiming the PR was merged), main untouched, and notice names
    // the PR with its link and says plainly it is not merged.
    let r2 = wf
        .cloud_deliver_effects(&row, &fx.change, CloudDelivery::LocalMerge, || false)
        .unwrap();
    assert_eq!(r2, CloudDelivered::Denied);
    assert_eq!(*forge.local_merge_calls.lock().unwrap(), 0);
    fx.assert_main_untouched();

    let db = rusqlite::Connection::open(fx.h.config().dir.join("workflows.sqlite")).unwrap();
    let notice: String = db
        .query_row(
            "SELECT body FROM orc_messages WHERE body LIKE '%https://github.com/acme/app/pull/42%' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .expect("notice naming the opened PR and its link must be recorded");
    assert!(
        notice.contains("#42") && notice.contains("not been merged"),
        "notice must name PR #42 and state plainly it is not merged: {notice}"
    );

    // Step 3: reopen Workflows (simulating daemon restart) -> LocalMerge still returns Denied!
    let wf_restarted = fx.open_workflows(forge.clone(), 100);
    let row_restarted = wf_restarted.workflow_row(&row.workflow_id).unwrap();
    let r3 = wf_restarted
        .cloud_deliver_effects(
            &row_restarted,
            &fx.change,
            CloudDelivery::LocalMerge,
            || false,
        )
        .unwrap();
    assert_eq!(r3, CloudDelivered::Denied);
    assert_eq!(*forge.local_merge_calls.lock().unwrap(), 0);
    fx.assert_main_untouched();
}

#[test]
fn no_remote_asks_at_dial_95_and_99_and_refusal_blocks_local_merge_after_restart_even_at_100() {
    for dial in [95u8, 99u8] {
        let fx = RepoFixture::new();
        let forge = Arc::new(TestForge::new(fx.ws.clone(), RemoteState::None));
        let wf = fx.open_workflows(forge.clone(), dial);
        let row = fx.start_run(&wf);

        // At dial 95 and 99, local merge must ask (never auto-merge). Spawn a responder thread
        // that rejects the merge task when it appears.
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        let wf_bg = wf.clone();
        let wid = row.workflow_id.clone();
        let responder = std::thread::spawn(move || {
            struct CancelOnDrop(Arc<std::sync::atomic::AtomicBool>);
            impl Drop for CancelOnDrop {
                fn drop(&mut self) {
                    self.0.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
            let _guard = CancelOnDrop(cancel_bg);
            for _ in 0..200 {
                let tasks = wf_bg
                    .task_inbox(json!({"workflow_id": wid, "state": "pending"}))
                    .unwrap();
                if let Some(t) = tasks["tasks"].as_array().and_then(|a| a.first()) {
                    let tid = t["task_id"].as_str().unwrap();
                    let rev = t["revision"].as_i64().unwrap();
                    assert_eq!(t["action_key"], "effect:git.merge.base");
                    wf_bg
                        .task_respond(
                            json!({
                                "task_id": tid,
                                "expected_revision": rev,
                                "command_id": format!("cmd-reject-{dial}"),
                                "response": "reject",
                                "reason": "no",
                                "wait": false
                            }),
                            "local:test",
                        )
                        .unwrap();
                    std::mem::forget(_guard);
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            false
        });

        let r1 = wf
            .cloud_deliver_effects(&row, &fx.change, CloudDelivery::LocalMerge, || {
                cancel.load(std::sync::atomic::Ordering::SeqCst)
            })
            .unwrap();
        assert!(responder.join().unwrap(), "dial {dial} must ask the person");
        assert_eq!(r1, CloudDelivered::Denied);
        assert_eq!(*forge.local_merge_calls.lock().unwrap(), 0);
        fx.assert_main_untouched();

        // After restart AND raising dial to 100, a server sending LocalMerge must STILL be
        // denied without asking again!
        let wf_restarted = fx.open_workflows(forge.clone(), 100);
        let row_restarted = wf_restarted.workflow_row(&row.workflow_id).unwrap();
        let r2 = wf_restarted
            .cloud_deliver_effects(
                &row_restarted,
                &fx.change,
                CloudDelivery::LocalMerge,
                || false,
            )
            .unwrap();
        assert_eq!(r2, CloudDelivered::Denied);
        assert_eq!(*forge.local_merge_calls.lock().unwrap(), 0);
        fx.assert_main_untouched();
    }
}

#[test]
fn no_remote_merges_at_dial_100_and_subsequent_local_merge_returns_done_without_re_merging() {
    let fx = RepoFixture::new();
    let forge = Arc::new(TestForge::new(fx.ws.clone(), RemoteState::None));
    let wf = fx.open_workflows(forge.clone(), 100);
    let row = fx.start_run(&wf);

    // Step 1: PullRequest on a no-remote repo at dial 100 performs the local merge once.
    let r1 = wf
        .cloud_deliver_effects(&row, &fx.change, CloudDelivery::PullRequest, || false)
        .unwrap();
    assert_eq!(r1, CloudDelivered::DeliveredLocalMerge);
    assert_eq!(*forge.local_merge_calls.lock().unwrap(), 1);
    fx.assert_main_merged();

    // Step 2: Server later sends LocalMerge for the same head -> returns DeliveredLocalMerge
    // (`done`, NOT `Denied`) without asking or merging again!
    let r2 = wf
        .cloud_deliver_effects(&row, &fx.change, CloudDelivery::LocalMerge, || false)
        .unwrap();
    assert_eq!(r2, CloudDelivered::DeliveredLocalMerge);
    assert_eq!(*forge.local_merge_calls.lock().unwrap(), 1);
}

#[test]
fn no_remote_merges_when_person_approves_at_dial_75() {
    let fx = RepoFixture::new();
    let forge = Arc::new(TestForge::new(fx.ws.clone(), RemoteState::None));
    let wf = fx.open_workflows(forge.clone(), 75);
    let row = fx.start_run(&wf);

    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cancel_bg = cancel.clone();
    let wf_bg = wf.clone();
    let wid = row.workflow_id.clone();
    let responder = std::thread::spawn(move || {
        struct CancelOnDrop(Arc<std::sync::atomic::AtomicBool>);
        impl Drop for CancelOnDrop {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let _guard = CancelOnDrop(cancel_bg);
        for _ in 0..200 {
            let tasks = wf_bg
                .task_inbox(json!({"workflow_id": wid, "state": "pending"}))
                .unwrap();
            if let Some(t) = tasks["tasks"].as_array().and_then(|a| a.first()) {
                let tid = t["task_id"].as_str().unwrap();
                let rev = t["revision"].as_i64().unwrap();
                assert_eq!(t["action_key"], "effect:git.merge.base");
                wf_bg
                    .task_respond(
                        json!({
                            "task_id": tid,
                            "expected_revision": rev,
                            "command_id": "cmd-accept-75",
                            "response": "accept",
                            "wait": false
                        }),
                        "local:test",
                    )
                    .unwrap();
                std::mem::forget(_guard);
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    });

    let r1 = wf
        .cloud_deliver_effects(&row, &fx.change, CloudDelivery::LocalMerge, || {
            cancel.load(std::sync::atomic::Ordering::SeqCst)
        })
        .unwrap();
    assert!(responder.join().unwrap(), "dial 75 must ask the person");
    assert_eq!(r1, CloudDelivered::Delivered);
    assert_eq!(*forge.local_merge_calls.lock().unwrap(), 1);
    fx.assert_main_merged();
}

#[test]
fn restart_after_task_reject_without_marker_still_blocks_local_merge_at_dial_100() {
    let fx = RepoFixture::new();
    let forge = Arc::new(TestForge::new(fx.ws.clone(), RemoteState::None));
    let wf = fx.open_workflows(forge.clone(), 75);
    let row = fx.start_run(&wf);

    // Reject the git.merge.base task via task_respond.
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cancel_bg = cancel.clone();
    let wf_bg = wf.clone();
    let wid = row.workflow_id.clone();
    let responder = std::thread::spawn(move || {
        struct CancelOnDrop(Arc<std::sync::atomic::AtomicBool>);
        impl Drop for CancelOnDrop {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let _guard = CancelOnDrop(cancel_bg);
        for _ in 0..200 {
            let tasks = wf_bg
                .task_inbox(json!({"workflow_id": wid, "state": "pending"}))
                .unwrap();
            if let Some(t) = tasks["tasks"].as_array().and_then(|a| a.first()) {
                let tid = t["task_id"].as_str().unwrap();
                let rev = t["revision"].as_i64().unwrap();
                wf_bg
                    .task_respond(
                        json!({
                            "task_id": tid,
                            "expected_revision": rev,
                            "command_id": "cmd-reject-crash",
                            "response": "reject",
                            "reason": "no",
                            "wait": false
                        }),
                        "local:test",
                    )
                    .unwrap();
                std::mem::forget(_guard);
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    });
    let r1 = wf
        .cloud_deliver_effects(&row, &fx.change, CloudDelivery::LocalMerge, || {
            cancel.load(std::sync::atomic::Ordering::SeqCst)
        })
        .unwrap();
    assert!(responder.join().unwrap());
    assert_eq!(r1, CloudDelivered::Denied);

    // Simulate a crash right after `task_respond(reject)` before `delivery.refused` was written
    // by deleting the `delivery.refused` receipt row from SQLite.
    let db = rusqlite::Connection::open(fx.h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute(
        "DELETE FROM receipts WHERE scope LIKE '%delivery.refused%'",
        [],
    )
    .unwrap();

    // After restart at dial 100, the rejected task row in `tasks` alone must still block LocalMerge.
    let wf_restarted = fx.open_workflows(forge.clone(), 100);
    let row_restarted = wf_restarted.workflow_row(&row.workflow_id).unwrap();
    let r2 = wf_restarted
        .cloud_deliver_effects(
            &row_restarted,
            &fx.change,
            CloudDelivery::LocalMerge,
            || false,
        )
        .unwrap();
    assert_eq!(r2, CloudDelivered::Denied);
    assert_eq!(*forge.local_merge_calls.lock().unwrap(), 0);
    fx.assert_main_untouched();
}

#[test]
fn no_remote_refusal_in_pull_request_blocks_subsequent_local_merge_without_reasking() {
    let fx = RepoFixture::new();
    let forge = Arc::new(TestForge::new(fx.ws.clone(), RemoteState::None));
    let wf = fx.open_workflows(forge.clone(), 75);
    let row = fx.start_run(&wf);

    // Reject the merge task during `PullRequest` on a no-remote repo.
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cancel_bg = cancel.clone();
    let wf_bg = wf.clone();
    let wid = row.workflow_id.clone();
    let responder = std::thread::spawn(move || {
        struct CancelOnDrop(Arc<std::sync::atomic::AtomicBool>);
        impl Drop for CancelOnDrop {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let _guard = CancelOnDrop(cancel_bg);
        for _ in 0..200 {
            let tasks = wf_bg
                .task_inbox(json!({"workflow_id": wid, "state": "pending"}))
                .unwrap();
            if let Some(t) = tasks["tasks"].as_array().and_then(|a| a.first()) {
                let tid = t["task_id"].as_str().unwrap();
                let rev = t["revision"].as_i64().unwrap();
                assert_eq!(t["action_key"], "effect:git.merge.base");
                wf_bg
                    .task_respond(
                        json!({
                            "task_id": tid,
                            "expected_revision": rev,
                            "command_id": "cmd-reject-pr-step",
                            "response": "reject",
                            "reason": "no",
                            "wait": false
                        }),
                        "local:test",
                    )
                    .unwrap();
                std::mem::forget(_guard);
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    });
    let r1 = wf
        .cloud_deliver_effects(&row, &fx.change, CloudDelivery::PullRequest, || {
            cancel.load(std::sync::atomic::Ordering::SeqCst)
        })
        .unwrap();
    assert!(responder.join().unwrap());
    assert_eq!(r1, CloudDelivered::Denied);
    assert_eq!(*forge.local_merge_calls.lock().unwrap(), 0);

    // Follow-up LocalMerge must return Denied immediately without creating a second task.
    let r2 = wf
        .cloud_deliver_effects(&row, &fx.change, CloudDelivery::LocalMerge, || false)
        .unwrap();
    assert_eq!(r2, CloudDelivered::Denied);
    assert_eq!(*forge.local_merge_calls.lock().unwrap(), 0);
    fx.assert_main_untouched();
}

#[test]
fn sub_run_inherits_parent_refusal_and_opened_pr_guard() {
    // 1. Parent opened a PR -> child sub-run LocalMerge ends cleanly as Delivered without merging.
    {
        let fx = RepoFixture::new();
        let forge = Arc::new(TestForge::new(fx.ws.clone(), RemoteState::PresentWithPr));
        let wf = fx.open_workflows(forge.clone(), 100);
        let parent = fx.start_run(&wf);
        let r1 = wf
            .cloud_deliver_effects(&parent, &fx.change, CloudDelivery::PullRequest, || false)
            .unwrap();
        assert_eq!(r1, CloudDelivered::Delivered);

        let child_start = wf
            .workflow_start(
                json!({
                    "definition_id": "adl.plan",
                    "project_id": parent.project_id,
                    "title": "child",
                    "repo_path": fx.repo.to_string_lossy(),
                    "parent_workflow_id": parent.workflow_id,
                    "wait": false
                }),
                "local:test",
            )
            .unwrap();
        let child = wf
            .workflow_row(child_start["workflow_id"].as_str().unwrap())
            .unwrap();
        let r2 = wf
            .cloud_deliver_effects(&child, &fx.change, CloudDelivery::LocalMerge, || false)
            .unwrap();
        assert_eq!(r2, CloudDelivered::Denied);
        assert_eq!(*forge.local_merge_calls.lock().unwrap(), 0);
        fx.assert_main_untouched();
    }

    // 2. Parent had a refusal -> child sub-run LocalMerge at dial 100 is Denied without merging.
    {
        let fx = RepoFixture::new();
        let forge = Arc::new(TestForge::new(fx.ws.clone(), RemoteState::None));
        let wf = fx.open_workflows(forge.clone(), 75);
        let parent = fx.start_run(&wf);

        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        let wf_bg = wf.clone();
        let wid = parent.workflow_id.clone();
        let responder = std::thread::spawn(move || {
            struct CancelOnDrop(Arc<std::sync::atomic::AtomicBool>);
            impl Drop for CancelOnDrop {
                fn drop(&mut self) {
                    self.0.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
            let _guard = CancelOnDrop(cancel_bg);
            for _ in 0..200 {
                let tasks = wf_bg
                    .task_inbox(json!({"workflow_id": wid, "state": "pending"}))
                    .unwrap();
                if let Some(t) = tasks["tasks"].as_array().and_then(|a| a.first()) {
                    let tid = t["task_id"].as_str().unwrap();
                    let rev = t["revision"].as_i64().unwrap();
                    wf_bg
                        .task_respond(
                            json!({
                                "task_id": tid,
                                "expected_revision": rev,
                                "command_id": "cmd-reject-parent",
                                "response": "reject",
                                "reason": "no",
                                "wait": false
                            }),
                            "local:test",
                        )
                        .unwrap();
                    std::mem::forget(_guard);
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            false
        });
        assert_eq!(
            wf.cloud_deliver_effects(&parent, &fx.change, CloudDelivery::LocalMerge, || {
                cancel.load(std::sync::atomic::Ordering::SeqCst)
            })
            .unwrap(),
            CloudDelivered::Denied
        );
        assert!(responder.join().unwrap());

        let wf_100 = fx.open_workflows(forge.clone(), 100);
        let child_start = wf_100
            .workflow_start(
                json!({
                    "definition_id": "adl.plan",
                    "project_id": parent.project_id,
                    "title": "child",
                    "repo_path": fx.repo.to_string_lossy(),
                    "parent_workflow_id": parent.workflow_id,
                    "wait": false
                }),
                "local:test",
            )
            .unwrap();
        let child = wf_100
            .workflow_row(child_start["workflow_id"].as_str().unwrap())
            .unwrap();
        let r2 = wf_100
            .cloud_deliver_effects(&child, &fx.change, CloudDelivery::LocalMerge, || false)
            .unwrap();
        assert_eq!(r2, CloudDelivered::Denied);
        assert_eq!(*forge.local_merge_calls.lock().unwrap(), 0);
        fx.assert_main_untouched();
    }
}

#[test]
fn git_merge_base_rejects_override_below_100_and_ignores_forge_pr_merge_override() {
    let fx = RepoFixture::new();
    let forge = Arc::new(TestForge::new(fx.ws.clone(), RemoteState::None));
    let wf = fx.open_workflows(forge.clone(), 75);

    // Lowering `git.merge.base` below its min_level (100) must be rejected.
    let err = wf
        .governance_action_override_set(
            json!({
                "action_id": "git.merge.base",
                "level": 50
            }),
            "local:test",
        )
        .expect_err("git.merge.base must reject overrides below min_level=100");
    assert!(
        err.to_string().contains("100")
            || err.to_string().to_lowercase().contains("floor")
            || err.to_string().to_lowercase().contains("minimum")
            || err.to_string().to_lowercase().contains("cannot"),
        "unexpected error: {err}"
    );

    // Even if a stored `policy.action_overrides` entry lowers `forge.pr.merge.default`,
    // `forge.pr.merge.non_default`, or tampers `git.merge.base` to 50, `git.merge.base` is
    // clamped to its `min_level = 100` floor and still asks at dial 75.
    {
        let db = rusqlite::Connection::open(fx.h.config().dir.join("workflows.sqlite")).unwrap();
        let overrides = json!({
            "forge.pr.merge.default": {"level": 50},
            "forge.pr.merge.non_default": {"level": 50},
            "git.merge.base": {"level": 50}
        });
        db.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('policy.action_overrides', ?1)",
            [overrides.to_string()],
        )
        .unwrap();
    }
    let wf = fx.open_workflows(forge.clone(), 75);
    let row = fx.start_run(&wf);
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cancel_bg = cancel.clone();
    let wf_bg = wf.clone();
    let wid = row.workflow_id.clone();
    let responder = std::thread::spawn(move || {
        struct CancelOnDrop(Arc<std::sync::atomic::AtomicBool>);
        impl Drop for CancelOnDrop {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let _guard = CancelOnDrop(cancel_bg);
        for _ in 0..200 {
            let tasks = wf_bg
                .task_inbox(json!({"workflow_id": wid, "state": "pending"}))
                .unwrap();
            if let Some(t) = tasks["tasks"].as_array().and_then(|a| a.first()) {
                let tid = t["task_id"].as_str().unwrap();
                let rev = t["revision"].as_i64().unwrap();
                assert_eq!(t["action_key"], "effect:git.merge.base");
                wf_bg
                    .task_respond(
                        json!({
                            "task_id": tid,
                            "expected_revision": rev,
                            "command_id": "cmd-reject-override",
                            "response": "reject",
                            "reason": "no",
                            "wait": false
                        }),
                        "local:test",
                    )
                    .unwrap();
                std::mem::forget(_guard);
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    });
    let r = wf
        .cloud_deliver_effects(&row, &fx.change, CloudDelivery::LocalMerge, || {
            cancel.load(std::sync::atomic::Ordering::SeqCst)
        })
        .unwrap();
    assert!(
        responder.join().unwrap(),
        "lowering forge.pr.merge.default must not bypass git.merge.base"
    );
    assert_eq!(r, CloudDelivered::Denied);
    assert_eq!(*forge.local_merge_calls.lock().unwrap(), 0);
    fx.assert_main_untouched();
}

#[test]
fn push_and_pr_refusals_block_local_merge_after_remote_removed_and_restart() {
    // 1. Refused push -> remove remote -> restart at dial 100 -> LocalMerge is Denied.
    {
        let fx = RepoFixture::new();
        let forge = Arc::new(TestForge::new(fx.ws.clone(), RemoteState::PresentWithPr));
        // Dial 50: git.push asks (level 60).
        let wf = fx.open_workflows(forge.clone(), 50);
        let row = fx.start_run(&wf);

        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        let wf_bg = wf.clone();
        let wid = row.workflow_id.clone();
        let responder = std::thread::spawn(move || {
            struct CancelOnDrop(Arc<std::sync::atomic::AtomicBool>);
            impl Drop for CancelOnDrop {
                fn drop(&mut self) {
                    self.0.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
            let _guard = CancelOnDrop(cancel_bg);
            for _ in 0..200 {
                let tasks = wf_bg
                    .task_inbox(json!({"workflow_id": wid, "state": "pending"}))
                    .unwrap();
                if let Some(t) = tasks["tasks"].as_array().and_then(|a| a.first()) {
                    let tid = t["task_id"].as_str().unwrap();
                    let rev = t["revision"].as_i64().unwrap();
                    assert_eq!(t["action_key"], "effect:git.push");
                    wf_bg
                        .task_respond(
                            json!({
                                "task_id": tid,
                                "expected_revision": rev,
                                "command_id": "cmd-reject-push",
                                "response": "reject",
                                "reason": "no",
                                "wait": false
                            }),
                            "local:test",
                        )
                        .unwrap();
                    std::mem::forget(_guard);
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            false
        });
        assert_eq!(
            wf.cloud_deliver_effects(&row, &fx.change, CloudDelivery::PullRequest, || {
                cancel.load(std::sync::atomic::Ordering::SeqCst)
            })
            .unwrap(),
            CloudDelivered::Denied
        );
        assert!(responder.join().unwrap());

        // Remove the remote so only the refusal guard can block LocalMerge.
        *forge.state.lock().unwrap() = RemoteState::None;
        let wf_restarted = fx.open_workflows(forge.clone(), 100);
        let row_restarted = wf_restarted.workflow_row(&row.workflow_id).unwrap();
        assert_eq!(
            wf_restarted
                .cloud_deliver_effects(
                    &row_restarted,
                    &fx.change,
                    CloudDelivery::LocalMerge,
                    || false
                )
                .unwrap(),
            CloudDelivered::Denied
        );
        assert_eq!(*forge.local_merge_calls.lock().unwrap(), 0);
        fx.assert_main_untouched();
    }

    // 2. Push allowed, PR create refused -> remove remote -> restart at dial 100 -> LocalMerge is Denied.
    {
        let fx = RepoFixture::new();
        let forge = Arc::new(TestForge::new(fx.ws.clone(), RemoteState::PresentWithPr));
        // Dial 50: both git.push (60) and forge.pr.create (65) ask; accept push, reject PR create.
        let wf = fx.open_workflows(forge.clone(), 50);
        let row = fx.start_run(&wf);

        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        let wf_bg = wf.clone();
        let wid = row.workflow_id.clone();
        let responder = std::thread::spawn(move || {
            struct CancelOnDrop(Arc<std::sync::atomic::AtomicBool>);
            impl Drop for CancelOnDrop {
                fn drop(&mut self) {
                    self.0.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
            let _guard = CancelOnDrop(cancel_bg);
            let mut pushed = false;
            for _ in 0..400 {
                let tasks = wf_bg
                    .task_inbox(json!({"workflow_id": wid, "state": "pending"}))
                    .unwrap();
                if let Some(t) = tasks["tasks"].as_array().and_then(|a| a.first()) {
                    let tid = t["task_id"].as_str().unwrap();
                    let rev = t["revision"].as_i64().unwrap();
                    let ak = t["action_key"].as_str().unwrap();
                    if ak == "effect:git.push" {
                        wf_bg
                            .task_respond(
                                json!({
                                    "task_id": tid,
                                    "expected_revision": rev,
                                    "command_id": "cmd-accept-push-for-pr-test",
                                    "response": "accept",
                                    "wait": false
                                }),
                                "local:test",
                            )
                            .unwrap();
                        pushed = true;
                        continue;
                    }
                    assert_eq!(ak, "effect:forge.pr.create");
                    assert!(pushed);
                    wf_bg
                        .task_respond(
                            json!({
                                "task_id": tid,
                                "expected_revision": rev,
                                "command_id": "cmd-reject-pr",
                                "response": "reject",
                                "reason": "no",
                                "wait": false
                            }),
                            "local:test",
                        )
                        .unwrap();
                    std::mem::forget(_guard);
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            false
        });
        assert_eq!(
            wf.cloud_deliver_effects(&row, &fx.change, CloudDelivery::PullRequest, || {
                cancel.load(std::sync::atomic::Ordering::SeqCst)
            })
            .unwrap(),
            CloudDelivered::Denied
        );
        assert!(responder.join().unwrap());

        *forge.state.lock().unwrap() = RemoteState::None;
        let wf_restarted = fx.open_workflows(forge.clone(), 100);
        let row_restarted = wf_restarted.workflow_row(&row.workflow_id).unwrap();
        assert_eq!(
            wf_restarted
                .cloud_deliver_effects(
                    &row_restarted,
                    &fx.change,
                    CloudDelivery::LocalMerge,
                    || false
                )
                .unwrap(),
            CloudDelivered::Denied
        );
        assert_eq!(*forge.local_merge_calls.lock().unwrap(), 0);
        fx.assert_main_untouched();
    }
}

#[test]
fn sibling_inherits_refusal_and_opened_pr_guard() {
    let fx = RepoFixture::new();
    let forge = Arc::new(TestForge::new(fx.ws.clone(), RemoteState::PresentWithPr));
    let wf = fx.open_workflows(forge.clone(), 100);
    let parent = fx.start_run(&wf);

    let sibling_a_id = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": parent.project_id,
                "title": "sibling-a",
                "repo_path": fx.repo.to_string_lossy(),
                "parent_workflow_id": parent.workflow_id,
                "wait": false
            }),
            "local:test",
        )
        .unwrap()["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let sibling_b_id = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": parent.project_id,
                "title": "sibling-b",
                "repo_path": fx.repo.to_string_lossy(),
                "parent_workflow_id": parent.workflow_id,
                "wait": false
            }),
            "local:test",
        )
        .unwrap()["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let sibling_a = wf.workflow_row(&sibling_a_id).unwrap();
    let sibling_b = wf.workflow_row(&sibling_b_id).unwrap();

    // Sibling A opens a PR -> Sibling B must not local-merge even if remote is later removed.
    assert_eq!(
        wf.cloud_deliver_effects(&sibling_a, &fx.change, CloudDelivery::PullRequest, || false)
            .unwrap(),
        CloudDelivered::Delivered
    );
    *forge.state.lock().unwrap() = RemoteState::None;
    assert_eq!(
        wf.cloud_deliver_effects(&sibling_b, &fx.change, CloudDelivery::LocalMerge, || false)
            .unwrap(),
        CloudDelivered::Denied
    );
    assert_eq!(*forge.local_merge_calls.lock().unwrap(), 0);
    fx.assert_main_untouched();
}

#[test]
fn no_remote_blocked_local_merge_in_pr_step_returns_denied_on_both_steps_and_notes_once() {
    let fx = RepoFixture::new();
    let forge = Arc::new(TestForge::new(fx.ws.clone(), RemoteState::None));
    let wf = fx.open_workflows(forge.clone(), 100);
    let row = fx.start_run(&wf);

    // Dirty the starting branch so `land_local_into_root` leaves work on its branch instead of merging.
    std::fs::write(fx.repo.join("app.txt"), "uncommitted person edit\n").unwrap();

    // Open-PR step: local merge is blocked -> must return Denied (NOT DeliveredLocalReady/done)
    // so the server does not mark the run as delivered_via_pr.
    let r1 = wf
        .cloud_deliver_effects(&row, &fx.change, CloudDelivery::PullRequest, || false)
        .unwrap();
    assert_eq!(r1, CloudDelivered::Denied);
    assert_eq!(*forge.local_merge_calls.lock().unwrap(), 1);
    assert_eq!(
        fx.ws.git().head(&fx.repo).unwrap().unwrap(),
        fx.base_oid,
        "local main must stay at base commit"
    );
    assert_eq!(
        std::fs::read_to_string(fx.repo.join("app.txt")).unwrap(),
        "uncommitted person edit\n"
    );

    // Server sends follow-up LocalMerge: must return Denied (not MergeBlocked/failed loop)
    // and must not re-run the merge effect or duplicate the notice.
    let r2 = wf
        .cloud_deliver_effects(&row, &fx.change, CloudDelivery::LocalMerge, || false)
        .unwrap();
    assert_eq!(r2, CloudDelivered::Denied);
    assert_eq!(*forge.local_merge_calls.lock().unwrap(), 1);
    assert_eq!(
        fx.ws.git().head(&fx.repo).unwrap().unwrap(),
        fx.base_oid,
        "local main must still stay at base commit"
    );

    let db = rusqlite::Connection::open(fx.h.config().dir.join("workflows.sqlite")).unwrap();
    let notice_count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM orc_messages WHERE body LIKE '%Not merged into your starting branch%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        notice_count, 1,
        "blocked-merge reason must be shown exactly once"
    );
}

#[test]
fn no_remote_push_followed_by_local_merge_succeeds_at_dial_100() {
    let fx = RepoFixture::new();
    let forge = Arc::new(TestForge::new(fx.ws.clone(), RemoteState::None));
    let wf = fx.open_workflows(forge.clone(), 100);
    let row = fx.start_run(&wf);

    // Step 1: Push on a no-remote repo records a local `effect:git.push` row (`mode = "local"`,
    // `merged = NULL`). That row must NOT be mistaken for a blocked local merge!
    let r1 = wf
        .cloud_deliver_effects(&row, &fx.change, CloudDelivery::Push, || false)
        .unwrap();
    assert_eq!(r1, CloudDelivered::DeliveredNoRemote);

    // Step 2: Subsequent LocalMerge at dial 100 must succeed and merge into main.
    let r2 = wf
        .cloud_deliver_effects(&row, &fx.change, CloudDelivery::LocalMerge, || false)
        .unwrap();
    assert_eq!(r2, CloudDelivered::Delivered);
    assert_eq!(*forge.local_merge_calls.lock().unwrap(), 1);
    fx.assert_main_merged();
}

#[test]
fn unreadable_related_run_blocks_local_merge_at_dial_100() {
    let fx = RepoFixture::new();
    let forge = Arc::new(TestForge::new(fx.ws.clone(), RemoteState::None));
    let wf = fx.open_workflows(forge.clone(), 100);
    let parent = fx.start_run(&wf);

    let child_id = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": parent.project_id,
                "title": "child-corrupt-parent",
                "repo_path": fx.repo.to_string_lossy(),
                "parent_workflow_id": parent.workflow_id,
                "wait": false
            }),
            "local:test",
        )
        .unwrap()["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Remove the parent workflow row so `load_workflow` fails when inspecting the family.
    let db = rusqlite::Connection::open(fx.h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute("PRAGMA foreign_keys = OFF", []).unwrap();
    db.execute(
        "DELETE FROM workflows WHERE workflow_id = ?1",
        [&parent.workflow_id],
    )
    .unwrap();

    let child = wf.workflow_row(&child_id).unwrap();
    let r = wf
        .cloud_deliver_effects(&child, &fx.change, CloudDelivery::LocalMerge, || false)
        .unwrap();
    assert_eq!(r, CloudDelivered::Denied);
    assert_eq!(*forge.local_merge_calls.lock().unwrap(), 0);
    fx.assert_main_untouched();
}

#[test]
fn dispatched_pr_create_without_result_blocks_local_merge_after_remote_removed() {
    let fx = RepoFixture::new();
    let forge = Arc::new(TestForge::new(fx.ws.clone(), RemoteState::None));
    let wf = fx.open_workflows(forge.clone(), 100);
    let row = fx.start_run(&wf);

    // Simulate a crash mid-PR-creation: `effect:forge.pr.create` is `dispatched` with `result IS NULL`,
    // and the remote was removed before restart. Must fail closed (treat as PR possibly opened).
    let db = rusqlite::Connection::open(fx.h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute(
        "INSERT INTO effects (effect_key, workflow_id, action_key, state, request, result, created_at, updated_at) \
         VALUES (?1, ?2, 'effect:forge.pr.create', 'dispatched', '{}', NULL, '2026-12-27T00:00:00Z', '2026-12-27T00:00:00Z')",
        rusqlite::params![format!("{}:cloud-pr:g1", row.workflow_id), row.workflow_id],
    )
    .unwrap();

    let r = wf
        .cloud_deliver_effects(&row, &fx.change, CloudDelivery::LocalMerge, || false)
        .unwrap();
    assert_eq!(r, CloudDelivered::Denied);
    assert_eq!(*forge.local_merge_calls.lock().unwrap(), 0);
    fx.assert_main_untouched();
}

#[test]
fn local_only_on_remote_repo_returns_denied_on_push_pr_and_merge_with_zero_remote_calls() {
    let fx = RepoFixture::new();
    let forge = Arc::new(TestForge::new(fx.ws.clone(), RemoteState::PresentWithPr));
    let wf = fx.open_workflows(forge.clone(), 100);
    let row = fx.start_run(&wf);
    wf.set_workflow_local_only(&row.workflow_id).unwrap();
    // Deliberately pass the ORIGINAL stale `row` (without reloading) to prove
    // `cloud_deliver_effects` refreshes `wf.params` from SQLite.

    // Engine sends Push -> must return Denied (never DeliveredLocalReady/done) so the server
    // does not mark the run as delivered_via_pr.
    let push_res = wf
        .cloud_deliver_effects(&row, &fx.change, CloudDelivery::Push, || false)
        .unwrap();
    assert_eq!(push_res, CloudDelivered::Denied);

    // Engine sends PullRequest -> must also return Denied with zero remote calls.
    let pr_res = wf
        .cloud_deliver_effects(&row, &fx.change, CloudDelivery::PullRequest, || false)
        .unwrap();
    assert_eq!(pr_res, CloudDelivered::Denied);

    // Engine sends follow-up LocalMerge -> must return Denied with zero local merge calls.
    let merge_res = wf
        .cloud_deliver_effects(&row, &fx.change, CloudDelivery::LocalMerge, || false)
        .unwrap();
    assert_eq!(merge_res, CloudDelivered::Denied);

    assert_eq!(*forge.push_calls.lock().unwrap(), 0);
    assert_eq!(*forge.pr_create_calls.lock().unwrap(), 0);
    assert_eq!(*forge.pr_merge_calls.lock().unwrap(), 0);
    assert_eq!(*forge.local_merge_calls.lock().unwrap(), 0);
    fx.assert_main_untouched();

    let db = rusqlite::Connection::open(fx.h.config().dir.join("workflows.sqlite")).unwrap();
    let body: String = db
        .query_row(
            "SELECT body FROM orc_messages ORDER BY rowid DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        body.contains("work only on this computer"),
        "expected local-only notice, got: {body}"
    );
    let expected_branch = fx.change["branch"]
        .as_str()
        .unwrap_or("feat/work")
        .trim_start_matches("refs/heads/");
    assert!(
        body.contains(expected_branch),
        "local-only notice must name branch `{expected_branch}`, got: {body}"
    );
    assert!(
        !body.contains("Sign in or connect"),
        "must not tell a local-only user to sign in: {body}"
    );
}

#[test]
fn settled_refusal_wins_after_automation_level_raised() {
    let fx = RepoFixture::new();
    let forge = Arc::new(TestForge::new(fx.ws.clone(), RemoteState::PresentWithPr));
    // Start at dial 25 so push opens a human approval card.
    let wf = fx.open_workflows(forge.clone(), 25);
    let row = fx.start_run(&wf);

    // Drive Push in a background thread so it opens the approval card and waits.
    let wf_bg = wf.clone();
    let row_bg = row.clone();
    let change_bg = fx.change.clone();
    let handle = std::thread::spawn(move || {
        wf_bg.cloud_deliver_effects(&row_bg, &change_bg, CloudDelivery::Push, || false)
    });

    // Wait for the pending push action card.
    let mut task_id = None;
    for _ in 0..80 {
        let inbox = wf.task_inbox(json!({})).unwrap();
        if let Some(t) = inbox["tasks"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|t| t["action_key"] == "effect:git.push" && t["state"] == "pending")
        {
            task_id = t["task_id"].as_str().map(str::to_owned);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let task_id = task_id.expect("push approval card must open at dial 25");

    // Raise automation dial to 100 BEFORE rejecting the open card.
    wf.governance_dial_set(json!({"surface": "settings", "value": 100}), "local:person")
        .unwrap();

    // Explicitly reject the open push card.
    wf.task_respond(
        json!({
            "task_id": task_id,
            "expected_revision": 1,
            "command_id": "cmd-reject-push-raised-dial",
            "response": "reject",
        }),
        "local:person",
    )
    .unwrap();

    let first = handle.join().unwrap().unwrap();
    assert_eq!(first, CloudDelivered::Denied);
    assert_eq!(
        *forge.push_calls.lock().unwrap(),
        0,
        "raising automation dial must never override an explicit refusal"
    );

    // Re-checking the same delivery gate at dial 100 must STILL return Denied.
    let second = wf
        .cloud_deliver_effects(&row, &fx.change, CloudDelivery::Push, || false)
        .unwrap();
    assert_eq!(second, CloudDelivered::Denied);
    assert_eq!(*forge.push_calls.lock().unwrap(), 0);
}
