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
    pr_merge_calls: Mutex<usize>,
    local_merge_calls: Mutex<usize>,
}

impl TestForge {
    fn new(ws: Arc<Workspace>, state: RemoteState) -> Self {
        Self {
            ws,
            state: Mutex::new(state),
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
            "effect:git.push" => match state {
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
            },
            "effect:forge.pr.create" => match state {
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
            },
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
            std::fs::read(self.repo.join("app.txt")).unwrap(),
            b"changed\n",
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

    // Step 2: server sends LocalMerge immediately -> must be Denied, main untouched.
    let r2 = wf
        .cloud_deliver_effects(&row, &fx.change, CloudDelivery::LocalMerge, || false)
        .unwrap();
    assert_eq!(r2, CloudDelivered::Denied);
    assert_eq!(*forge.local_merge_calls.lock().unwrap(), 0);
    fx.assert_main_untouched();

    // Step 3: reopen Workflows (simulating daemon restart) -> LocalMerge still Denied!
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
