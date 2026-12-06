//! Agents never work in the person's own checkout: stages before implementation run in the
//! run's managed worktree, and the orchestrator's chat turn runs in the project's orch worktree.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{git, pending_task, Harness};
use serde_json::json;

#[test]
fn stages_before_implementation_run_in_the_runs_worktree() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 44}), "local:test")
        .unwrap();
    let id = wf
        .workflow_start(
            json!({"definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-7", "project_id": "proj",
                "repo_path": repo, "test_command": ["cargo", "test"], "title": "Add greeting"}),
            "local:test",
        )
        .unwrap()["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Research, ambiguity and the plan ran; the plan now waits for a person.
    let task = pending_task(&wf, &id);
    assert_eq!(task["action_key"], "document-type:plan", "{task}");

    let rec = h
        .workspace
        .as_ref()
        .unwrap()
        .list(None)
        .unwrap()
        .into_iter()
        .find(|r| r.workflow_id == id)
        .expect("the first stage made the run's checkout");
    let calls = h.agent.calls();
    assert!(calls.len() >= 3, "{calls:?}");
    for call in calls {
        let cwd = call.cwd.expect("a stage runs in a folder");
        assert_eq!(cwd, rec.worktree_path, "{:?}", call.document_type);
        assert_ne!(cwd, repo);
    }
    // The person's checkout is untouched.
    assert_eq!(git(&repo, &["status", "--porcelain"]), "");
}

#[test]
fn the_orch_chat_turn_runs_in_its_own_reusable_worktree() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    let root = Some(("proj".to_owned(), repo.to_string_lossy().into_owned()));
    for text in ["What is in this project?", "And the README?"] {
        wf.orc_project_chat(
            json!({"project_id": "proj", "text": text}),
            "local:test",
            root.clone(),
        )
        .unwrap();
    }
    let calls = h.chat.calls();
    assert_eq!(calls.len(), 2);
    let ws = h.workspace.as_ref().unwrap();
    let rec = ws
        .list(Some(&repo))
        .unwrap()
        .into_iter()
        .find(|r| r.workflow_id == tamma_workflows::orc::workdir::checkout_id("proj"))
        .expect("one managed orch worktree");
    assert_eq!(rec.mode, tamma_git::CheckoutMode::Detached);
    assert!(rec.branch.is_none(), "no branch for the orch");
    for call in &calls {
        let cwd = call.cwd.as_ref().expect("the turn has a folder");
        assert_ne!(cwd, &repo, "never the person's checkout");
        assert_eq!(cwd, &rec.worktree_path, "made once and reused");
    }
    assert_eq!(
        ws.list(Some(&repo)).unwrap().len(),
        1,
        "one orch worktree per project"
    );
}

#[test]
fn the_orch_worktree_moves_to_the_remote_default_only_while_clean() {
    let (h, repo) = Harness::new().with_git();
    git(
        &h.base,
        &["init", "-q", "--bare", "-b", "main", "origin.git"],
    );
    let origin = h.base.join("origin.git");
    git(
        &repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&repo, &["push", "-q", "origin", "main"]);
    let ws = h.workspace.as_ref().unwrap();
    let path = {
        let held = tamma_workflows::orc::workdir::acquire(Some(ws), "proj", &repo);
        held.path.clone().unwrap()
    };
    let head = |p: &std::path::Path| git(p, &["rev-parse", "HEAD"]);
    assert_eq!(head(&path), head(&repo));

    // Someone lands a commit on the remote default.
    std::fs::write(repo.join("new.txt"), "new\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "new"]);
    git(&repo, &["push", "-q", "origin", "main"]);
    let landed = head(&repo);

    // A stray edit in the orch worktree is kept: no refresh while it is dirty.
    std::fs::write(path.join("stray.txt"), "stray\n").unwrap();
    let held = tamma_workflows::orc::workdir::acquire(Some(ws), "proj", &repo);
    assert_eq!(held.path.as_deref(), Some(path.as_path()));
    assert_ne!(head(&path), landed);
    drop(held);

    // Clean and idle: the next turn starts from the fetched remote default.
    std::fs::remove_file(path.join("stray.txt")).unwrap();
    let held = tamma_workflows::orc::workdir::acquire(Some(ws), "proj", &repo);
    assert_eq!(head(&path), landed);

    // Turns share it: a second turn starts at once (never waiting for the first, so a model
    // switch is never held up), and the checkout is not moved under the running turn. The
    // first turn after both end starts from the commit that landed meanwhile.
    std::fs::write(repo.join("later.txt"), "later\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "later"]);
    git(&repo, &["push", "-q", "origin", "main"]);
    let later = head(&repo);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::scope(|s| {
        s.spawn(|| {
            let second = tamma_workflows::orc::workdir::acquire(Some(ws), "proj", &repo);
            tx.send((second.path.clone(), head(&path))).unwrap();
        });
        let (second, at) = rx
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("the second turn does not wait for the first");
        assert_eq!(second.as_deref(), Some(path.as_path()));
        assert_eq!(at, landed, "not moved under the running turn");
    });
    drop(held);
    let held = tamma_workflows::orc::workdir::acquire(Some(ws), "proj", &repo);
    assert_eq!(head(&path), later);
    drop(held);

    // A turn committed in it: it is left as it is from then on.
    std::fs::write(path.join("orch.txt"), "orch\n").unwrap();
    git(&path, &["add", "-A"]);
    git(&path, &["commit", "-q", "--no-verify", "-m", "orch commit"]);
    let committed = head(&path);
    std::fs::write(repo.join("last.txt"), "last\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "last"]);
    git(&repo, &["push", "-q", "origin", "main"]);
    drop(tamma_workflows::orc::workdir::acquire(
        Some(ws),
        "proj",
        &repo,
    ));
    assert_eq!(head(&path), committed);
    let rec = ws
        .list(Some(&repo))
        .unwrap()
        .into_iter()
        .find(|r| r.worktree_path == path)
        .unwrap();
    assert!(rec.note.is_some(), "{rec:?}");
}

#[test]
fn a_turn_in_another_repositorys_orch_worktree_does_not_block_a_refresh() {
    let with_origin = || {
        let (h, repo) = Harness::new().with_git();
        git(
            &h.base,
            &["init", "-q", "--bare", "-b", "main", "origin.git"],
        );
        let origin = h.base.join("origin.git");
        git(
            &repo,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        (h, repo)
    };
    // The same project id in two workspaces (two daemons' state, or two test harnesses).
    let (a, repo_a) = with_origin();
    let (b, repo_b) = with_origin();
    let ws_a = a.workspace.as_ref().unwrap();
    let ws_b = b.workspace.as_ref().unwrap();
    let first = tamma_workflows::orc::workdir::acquire(Some(ws_b), "shared-id", &repo_b);
    let path_b = first.path.clone().unwrap();
    drop(first);
    let busy = tamma_workflows::orc::workdir::acquire(Some(ws_a), "shared-id", &repo_a);
    assert!(busy.path.is_some());

    std::fs::write(repo_b.join("new.txt"), "new\n").unwrap();
    git(&repo_b, &["add", "-A"]);
    git(&repo_b, &["commit", "-q", "--no-verify", "-m", "new"]);
    git(&repo_b, &["push", "-q", "origin", "main"]);
    let landed = git(&repo_b, &["rev-parse", "HEAD"]);
    drop(tamma_workflows::orc::workdir::acquire(
        Some(ws_b),
        "shared-id",
        &repo_b,
    ));
    assert_eq!(git(&path_b, &["rev-parse", "HEAD"]), landed);
}

#[test]
fn orch_workdir_creates_private_temp_dir_and_removes_it_on_drop() {
    let (h, repo) = Harness::new().with_git();
    let ws = h.workspace.as_ref().unwrap();
    let held = tamma_workflows::orc::workdir::acquire(Some(ws), "proj-temp", &repo);
    let temp = held
        .scratch_dir
        .clone()
        .expect("orch workdir creates per-turn private temp dir");
    assert!(temp.is_dir());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::symlink_metadata(&temp)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
    }
    std::fs::write(temp.join("note.txt"), "hi").unwrap();
    drop(held);
    assert!(
        !temp.exists(),
        "per-turn temp dir must be cleaned up on drop"
    );
}

#[test]
fn terminal_workflow_cleans_retained_worktree_scratch_and_reconciles_on_startup() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 44}), "local:test")
        .unwrap();

    // Start two workflows that both create managed worktrees and pause at the plan gate.
    let start = |issue: &str| {
        wf.workflow_start(
            json!({"definition_id": "adl.issue-to-pr", "issue_id": issue, "project_id": "proj",
                "repo_path": repo, "test_command": ["cargo", "test"], "title": issue}),
            "local:test",
        )
        .unwrap()["workflow_id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let rejected_id = start("ISSUE-REJECT");
    let active_id = start("ISSUE-ACTIVE");

    let ws = h.workspace.as_ref().unwrap();
    let find_wt = |wf_id: &str| {
        ws.list(None)
            .unwrap()
            .into_iter()
            .find(|r| r.workflow_id == wf_id)
            .expect("workflow has managed worktree")
    };
    let rejected_wt = find_wt(&rejected_id);
    let active_wt = find_wt(&active_id);

    // Ensure both worktrees have scratch folders (and fallback run tmp dirs).
    let rejected_scratch = ws.scratch_dir(&rejected_wt.worktree_id).unwrap();
    let active_scratch = ws.scratch_dir(&active_wt.worktree_id).unwrap();
    std::fs::write(rejected_scratch.join("log.txt"), "rejected").unwrap();
    std::fs::write(active_scratch.join("log.txt"), "active").unwrap();

    // Reject the first workflow via its plan gate: its checkout is retained, yet its private
    // scratch folder MUST be removed on terminal transition.
    let task = pending_task(&wf, &rejected_id);
    wf.task_respond(
        json!({
            "task_id": task["task_id"],
            "expected_revision": task["revision"],
            "command_id": "cmd-reject-1",
            "response": "reject",
            "reason": "stop"
        }),
        "local:test",
    )
    .unwrap();
    assert!(
        !rejected_scratch.exists(),
        "rejected workflow must remove its worktree scratch folder even when checkout stays"
    );
    assert!(
        active_scratch.exists(),
        "active workflow scratch folder must stay intact"
    );

    // Simulate a crash leaving behind both worktree scratch and fallback `runs/<id>/tmp` for the
    // terminal workflow; reopening Workflows must reconcile and remove only the terminal one.
    let leftover_scratch = ws.scratch_dir(&rejected_wt.worktree_id).unwrap();
    let leftover_tmp = h
        .base
        .join("state/workflows/runs")
        .join(&rejected_id)
        .join("tmp");
    let active_tmp = h
        .base
        .join("state/workflows/runs")
        .join(&active_id)
        .join("tmp");
    std::fs::create_dir_all(&leftover_tmp).unwrap();
    std::fs::create_dir_all(&active_tmp).unwrap();
    std::fs::write(leftover_scratch.join("stale.txt"), "x").unwrap();
    std::fs::write(leftover_tmp.join("stale.txt"), "x").unwrap();
    std::fs::write(active_tmp.join("live.txt"), "y").unwrap();

    drop(wf);
    let _reopened = h.open();
    assert!(
        !leftover_scratch.exists(),
        "startup reconciliation must clean leftover worktree scratch for terminal runs"
    );
    assert!(
        !leftover_tmp.exists(),
        "startup reconciliation must clean leftover runs/<id>/tmp for terminal runs"
    );
    assert!(
        active_scratch.exists() && active_tmp.exists(),
        "startup reconciliation must preserve active runs' temp folders"
    );
}

#[test]
fn cancel_cleans_up_temp_even_when_cloud_cancel_errors() {
    #[derive(Debug)]
    struct FailingCancelCloud;

    impl tamma_workflows::service::CloudPlanner for FailingCancelCloud {
        fn enabled(&self) -> tamma_workflows::Result<bool> {
            Ok(true)
        }
        fn validate_request(&self, _request: &str) -> tamma_workflows::Result<()> {
            Ok(())
        }
        fn start(
            &self,
            _workflow: &tamma_workflows::engine::WorkflowRow,
            _playbook: &str,
        ) -> tamma_workflows::Result<String> {
            Ok("cloud-run-err".into())
        }
        fn status(&self, _run_id: &str) -> tamma_workflows::Result<String> {
            Ok("escalated".into())
        }
        fn cancel(&self, _run_id: &str) -> tamma_workflows::Result<()> {
            Err(tamma_workflows::WorkflowError::internal(
                "simulated cloud cancel failure",
            ))
        }
    }

    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.set_cloud_planner(std::sync::Arc::new(FailingCancelCloud));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let id = wf
        .workflow_start(
            json!({
                "definition_id": "tamma-ai.issue-to-pr",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "brief": "Add a greeting.",
                "title": "Add greeting",
            }),
            "local:test",
        )
        .unwrap()["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Ensure the run has a private scratch/tmp folder before cancel.
    let scratch = wf.run_scratch_dir(&id).expect("run has scratch dir");
    std::fs::write(scratch.join("log.txt"), "before cancel").unwrap();
    let fallback_tmp = h.base.join("state/workflows/runs").join(&id).join("tmp");
    std::fs::create_dir_all(&fallback_tmp).unwrap();
    std::fs::write(fallback_tmp.join("log.txt"), "fallback").unwrap();

    // Cancel propagates the cloud error, yet still runs local temp + worktree cleanup.
    let err = wf
        .workflow_cancel(json!({"workflow_id": id, "reason": "abort"}), "local:test")
        .unwrap_err();
    assert!(
        err.to_string().contains("simulated cloud cancel failure"),
        "unexpected error: {err}"
    );
    assert!(
        !scratch.exists(),
        "scratch dir must be removed even when cloud.cancel fails"
    );
    assert!(
        !fallback_tmp.exists(),
        "fallback runs/<id>/tmp must be removed even when cloud.cancel fails"
    );
}

#[test]
fn concurrent_cancel_replay_waits_for_active_cancel_before_temp_removal() {
    use std::sync::{Arc, Condvar, Mutex};

    #[derive(Debug, Default)]
    struct Gate {
        state: Mutex<(bool, bool)>,
        cv: Condvar,
    }

    #[derive(Debug)]
    struct BlockingCancelCloud(Arc<Gate>);

    impl tamma_workflows::service::CloudPlanner for BlockingCancelCloud {
        fn enabled(&self) -> tamma_workflows::Result<bool> {
            Ok(true)
        }
        fn validate_request(&self, _request: &str) -> tamma_workflows::Result<()> {
            Ok(())
        }
        fn start(
            &self,
            _workflow: &tamma_workflows::engine::WorkflowRow,
            _playbook: &str,
        ) -> tamma_workflows::Result<String> {
            Ok("cloud-run-blocking".into())
        }
        fn status(&self, _run_id: &str) -> tamma_workflows::Result<String> {
            Ok("escalated".into())
        }
        fn cancel(&self, _run_id: &str) -> tamma_workflows::Result<()> {
            let mut st = self.0.state.lock().unwrap();
            st.0 = true;
            self.0.cv.notify_all();
            while !st.1 {
                st = self.0.cv.wait(st).unwrap();
            }
            Ok(())
        }
    }

    let (h, repo) = Harness::new().with_git();
    let wf = Arc::new(h.open());
    let gate = Arc::new(Gate::default());
    wf.set_cloud_planner(Arc::new(BlockingCancelCloud(gate.clone())));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let id = wf
        .workflow_start(
            json!({
                "definition_id": "tamma-ai.issue-to-pr",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "brief": "Add a greeting.",
                "title": "Add greeting",
            }),
            "local:test",
        )
        .unwrap()["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let scratch = wf.run_scratch_dir(&id).expect("run has scratch dir");
    std::fs::write(scratch.join("live.txt"), "still in flight").unwrap();

    // Thread 1 wins the cancel and blocks inside `cloud.cancel` (after stopping local turns).
    let wf_t1 = wf.clone();
    let id_t1 = id.clone();
    let t1 = std::thread::spawn(move || {
        wf_t1
            .workflow_cancel(
                json!({"workflow_id": id_t1, "reason": "first"}),
                "local:test",
            )
            .unwrap()
    });

    // Wait until Thread 1 has entered `cloud.cancel`.
    {
        let mut st = gate.state.lock().unwrap();
        while !st.0 {
            st = gate.cv.wait(st).unwrap();
        }
    }

    // Concurrent replay of `workflow.cancel` (`!performed`) MUST NOT remove the temp dir while
    // Thread 1's cancel teardown is still in flight.
    wf.workflow_cancel(json!({"workflow_id": id, "reason": "replay"}), "local:test")
        .unwrap();
    assert!(
        scratch.join("live.txt").is_file(),
        "concurrent cancel replay must not remove temp dir while first cancel is in flight"
    );

    // Release Thread 1; once its cancel completes, the temp dir is cleaned up.
    {
        let mut st = gate.state.lock().unwrap();
        st.1 = true;
        gate.cv.notify_all();
    }
    t1.join().unwrap();
    assert!(
        !scratch.exists(),
        "first cancel must remove temp dir once cloud.cancel finishes"
    );
}

#[test]
fn cancel_defers_temp_cleanup_until_active_driver_exits() {
    use std::sync::{Arc, Condvar, Mutex};

    #[derive(Debug, Default)]
    struct Gate {
        state: Mutex<(bool, bool)>,
        cv: Condvar,
    }

    #[derive(Debug)]
    struct SlowExitingCloud(Arc<Gate>);

    impl tamma_workflows::service::CloudPlanner for SlowExitingCloud {
        fn enabled(&self) -> tamma_workflows::Result<bool> {
            Ok(true)
        }
        fn validate_request(&self, _request: &str) -> tamma_workflows::Result<()> {
            Ok(())
        }
        fn start(
            &self,
            _workflow: &tamma_workflows::engine::WorkflowRow,
            _playbook: &str,
        ) -> tamma_workflows::Result<String> {
            Ok("cloud-run-slow-exit".into())
        }
        fn status(&self, _run_id: &str) -> tamma_workflows::Result<String> {
            let mut st = self.0.state.lock().unwrap();
            st.0 = true;
            self.0.cv.notify_all();
            while !st.1 {
                st = self.0.cv.wait(st).unwrap();
            }
            Ok("escalated".into())
        }
        fn cancel(&self, _run_id: &str) -> tamma_workflows::Result<()> {
            Ok(())
        }
    }

    let (h, repo) = Harness::new().with_git();
    let wf = Arc::new(h.open());
    let gate = Arc::new(Gate::default());
    wf.set_cloud_planner(Arc::new(SlowExitingCloud(gate.clone())));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();

    // Start without driving so we can drive on a background thread while holding DriveClaim.
    let id = wf
        .workflow_start(
            json!({
                "definition_id": "tamma-ai.issue-to-pr",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "brief": "Add a greeting.",
                "title": "Add greeting",
                "wait": false,
            }),
            "local:test",
        )
        .unwrap()["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let scratch = wf.run_scratch_dir(&id).expect("run has scratch dir");
    std::fs::write(scratch.join("in_use.txt"), "driver still running").unwrap();
    let snap_dir = h
        .base
        .join("state/workflows/design-snapshots")
        .join(format!("{id}.snap-1"));
    std::fs::create_dir_all(&snap_dir).unwrap();
    std::fs::write(snap_dir.join("page.html"), "<main>ok</main>").unwrap();

    let wf_driver = wf.clone();
    let id_driver = id.clone();
    let driver = std::thread::spawn(move || wf_driver.drive(&id_driver).unwrap());

    // Wait until the driver thread is actively inside the stage (holding DriveClaim).
    {
        let mut st = gate.state.lock().unwrap();
        while !st.0 {
            st = gate.cv.wait(st).unwrap();
        }
    }

    // Cancel while the driver is still running: temp dir AND design snapshot MUST stay intact
    // until the driver exits!
    wf.workflow_cancel(json!({"workflow_id": id, "reason": "stop"}), "local:test")
        .unwrap();
    assert!(
        scratch.join("in_use.txt").is_file(),
        "cancel must not delete temp dir while the local driver/turn is still exiting"
    );
    assert!(
        snap_dir.join("page.html").is_file(),
        "cancel must not delete design snapshot while the local driver/turn is still exiting"
    );

    // Let the driver exit; deferred full cancel_cleanup runs automatically on DriveClaim::finish.
    {
        let mut st = gate.state.lock().unwrap();
        st.1 = true;
        gate.cv.notify_all();
    }
    driver.join().unwrap();
    assert!(
        !scratch.exists(),
        "deferred cancel_cleanup must remove scratch dir as soon as the active driver exits"
    );
    assert!(
        !snap_dir.exists(),
        "deferred cancel_cleanup must remove design snapshot as soon as the active driver exits"
    );
}
