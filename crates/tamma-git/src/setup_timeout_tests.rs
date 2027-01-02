#![allow(clippy::unwrap_used)]
use super::*;

fn blocked_child(cwd: &Path) -> Child {
    #[cfg(unix)]
    let mut cmd = shell("exec /bin/cat");
    #[cfg(windows)]
    let mut cmd = Cmd::new("cmd.exe");
    #[cfg(windows)]
    cmd.args(["/D", "/Q"]);
    cmd.current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap()
}

#[test]
fn expired_watchers_clear_live_children_and_persist_the_failure_for_waiters() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let ws =
        Arc::new(Workspace::open(crate::WorkspaceConfig::new(tmp.path().join("state"))).unwrap());
    for args in [
        &["init", "--template=", "-b", "main"][..],
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            "start",
        ],
    ] {
        ws.git().cmd(&repo).args(args).run().unwrap();
    }
    let rec = ws
        .create(&crate::CreateRequest {
            repo_path: repo,
            workflow_id: "timeout".into(),
            base_ref: "main".into(),
            mode: crate::CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    std::fs::write(rec.worktree_path.join("package.json"), "{}").unwrap();
    std::fs::write(
        rec.worktree_path.join("package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{}}"#,
    )
    .unwrap();
    let mut plan = deps::plan_install(
        ws.git(),
        &rec.worktree_path,
        Some(&rec.resolved_base_oid),
        false,
        std::env::consts::OS,
        std::env::consts::ARCH,
    )
    .unwrap();
    plan.argv.clear();
    let failure = ws
        .spawn_deps_install(&rec, &rec.worktree_path, &plan, false)
        .unwrap_err();
    assert_eq!(failure.kind(), std::io::ErrorKind::InvalidInput);
    assert!(ws.running_deps_installs().is_empty());
    let id = &rec.worktree_id;
    let log = ws.setup_log_path(id);
    append_log(&log, "start\n", true).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    ws.set_setup_hooks(
        Arc::new(|_| SetupPlan::NoScript),
        Arc::new(move |r, status| tx.send((r.worktree_id.clone(), status)).unwrap()),
    );
    assert_eq!(format!("{:?}", ws.setup.get().unwrap()), "SetupHooks");
    let hooks = DepsHooks {
        policy_allows: Some(Arc::new(|_| false)),
        ..Default::default()
    };
    let diagnostic = format!("{hooks:?}");
    assert!(diagnostic.contains("has_policy_allows: true"));
    assert!(diagnostic.contains("sandbox_write_confined: false"));
    ws.running_setups()
        .insert(id.clone(), blocked_child(&rec.worktree_path));
    watch(Arc::downgrade(&ws), id.clone(), Duration::ZERO);
    assert!(ws.running_setups().is_empty());
    assert_eq!(rx.try_recv().unwrap(), (id.clone(), SetupStatus::Failed));
    let mut pending = DepsRecord {
        outcome: DepsOutcome::Pending,
        plan_digest: Some("fixture".into()),
        ..Default::default()
    };
    let gen_id = ws
        .register_deps_install(id, blocked_child(&rec.worktree_path), &mut pending)
        .unwrap()
        .unwrap();
    // Recover both the initial wait lock and the guard returned by the condvar.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = ws.deps_done.0.lock().unwrap();
        panic!("interrupted wait owner");
    }));
    assert_eq!(
        ws.wait_for_pending_deps_install(id, Duration::from_millis(1))
            .unwrap(),
        DepsOutcome::Pending
    );
    watch_deps_install(
        Arc::downgrade(&ws),
        id.clone(),
        gen_id - 1,
        "fixture".into(),
        DepsMode::Installed,
        Duration::ZERO,
    );
    assert_eq!(ws.get(id).unwrap().deps.unwrap().install_gen, Some(gen_id));
    watch_deps_install(
        Arc::downgrade(&ws),
        id.clone(),
        gen_id,
        "fixture".into(),
        DepsMode::Installed,
        Duration::ZERO,
    );
    assert!(ws.running_deps_installs().is_empty());
    assert_eq!(
        ws.wait_for_pending_deps_install(id, Duration::ZERO)
            .unwrap(),
        DepsOutcome::Failed
    );
    let stored = Workspace::open(ws.config().clone())
        .unwrap()
        .get(id)
        .unwrap();
    assert_eq!(stored.setup, Some(SetupStatus::Failed));
    let deps = stored.deps.unwrap();
    assert_eq!(
        (deps.outcome, deps.install_gen, deps.pending_reason),
        (DepsOutcome::Failed, None, None)
    );
    let log = std::fs::read_to_string(log).unwrap();
    assert!(log.contains("setup timed out") && log.contains("deps install timed out"));
}

#[test]
fn failing_to_start_a_watcher_stops_the_job_and_persists_the_failed_status() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut ws, req) = crate::transaction_failure_tests::fixture(tmp.path());
    ws.watcher_unavailable = true;
    let ws = Arc::new(ws);
    ws.set_setup_hooks(
        Arc::new(|_| SetupPlan::Run {
            command: "echo setup".into(),
            env: vec![],
        }),
        Arc::new(|_, _| {}),
    );
    let rec = ws.create(&req).unwrap();
    let id = &rec.worktree_id;
    assert_eq!(rec.setup, Some(SetupStatus::Failed));
    assert!(std::fs::read_to_string(ws.setup_log_path(id))
        .unwrap()
        .contains("no watcher"));
    assert!(ws.running_setups().is_empty());
    std::fs::write(rec.worktree_path.join("package.json"), "{}").unwrap();
    std::fs::write(
        rec.worktree_path.join("package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{}}"#,
    )
    .unwrap();
    let missing = tmp.path().join("unmounted-project");
    ws.provision_deps(&rec, &missing);
    let pending = ws.get(id).unwrap().deps.unwrap();
    assert_eq!(pending.project_root.as_deref(), Some(missing.as_path()));
    assert_eq!(pending.outcome, DepsOutcome::Pending);
    let mut plan = deps::plan_install(
        ws.git(),
        &rec.worktree_path,
        Some(&rec.resolved_base_oid),
        false,
        std::env::consts::OS,
        std::env::consts::ARCH,
    )
    .unwrap();
    plan.argv = vec!["git".into(), "--version".into()];
    let failed = ws
        .apply_install_plan_inner(&rec, &req.repo_path, &plan, Some(&|_| true), true)
        .unwrap();
    assert_eq!(
        (
            failed.outcome,
            failed.install_gen,
            failed.pending_reason.as_ref()
        ),
        (DepsOutcome::Failed, None, None)
    );
    assert!(ws.running_deps_installs().is_empty());
    let reopened = Workspace::open(ws.config().clone()).unwrap();
    assert_eq!(reopened.get(id).unwrap().deps, Some(failed));
}

#[test]
fn unreadable_dependency_inputs_persist_a_failure_at_each_setup_entry_point() {
    let tmp = tempfile::tempdir().unwrap();
    let (ws, req) = crate::transaction_failure_tests::fixture(tmp.path());
    let rec = ws.create(&req).unwrap();
    let wt = &rec.worktree_path;
    std::fs::write(wt.join("package.json"), "{}").unwrap();
    std::fs::write(wt.join("package-lock.json"), "{}").unwrap();
    std::fs::create_dir(wt.join(".npmrc")).unwrap();
    let persisted = || {
        Workspace::open(ws.config().clone())
            .unwrap()
            .get(&rec.worktree_id)
            .unwrap()
            .deps
            .unwrap()
    };
    ws.provision_deps(&rec, &req.repo_path);
    assert_eq!(persisted().outcome, DepsOutcome::Failed);
    let DepsRecheck::Changed { record, plan, .. } = ws.recheck_deps(&rec.worktree_id).unwrap()
    else {
        panic!("unreadable input was accepted")
    };
    assert!(plan.is_none());
    assert_eq!(record, persisted());
    assert_eq!(record.outcome, DepsOutcome::Failed);
    let run = ws.run_deps_install(&rec.worktree_id).unwrap();
    assert_eq!(run, persisted());
    assert_eq!(run.outcome, DepsOutcome::Failed);
    assert!(ws.running_deps_installs().is_empty());
}

#[test]
fn stale_clone_cleanup_failure_retains_its_entries_for_the_next_reader() {
    let tmp = tempfile::tempdir().unwrap();
    let (ws, req) = crate::transaction_failure_tests::fixture(tmp.path());
    let rec = ws.create(&req).unwrap();
    let entries = vec!["old/entry".to_owned()];
    let old = DepsRecord {
        mode: DepsMode::Cloned,
        ecosystem: Ecosystem::Npm,
        outcome: DepsOutcome::Ready,
        dep_entries: entries.clone(),
        project_root: Some(req.repo_path.clone()),
        ..Default::default()
    };
    ws.set_deps_record(&rec.worktree_id, old).unwrap();
    std::fs::write(rec.worktree_path.join("old"), "user data").unwrap();
    assert!(matches!(
        ws.recheck_deps(&rec.worktree_id),
        Err(crate::GitError::Io(_))
    ));
    let stored = Workspace::open(ws.config().clone())
        .unwrap()
        .get(&rec.worktree_id)
        .unwrap()
        .deps
        .unwrap();
    assert_eq!(
        (stored.mode, stored.outcome, stored.dep_entries),
        (DepsMode::Cloned, DepsOutcome::Failed, entries)
    );
    assert_eq!(stored.project_root, Some(req.repo_path));
    assert_eq!(
        std::fs::read(rec.worktree_path.join("old")).unwrap(),
        b"user data"
    );
}

#[test]
fn install_registration_discards_children_when_a_row_or_manifest_is_unavailable() {
    let tmp = tempfile::tempdir().unwrap();
    let (ws, req) = crate::transaction_failure_tests::fixture(tmp.path());
    let rec = ws.create(&req).unwrap();
    let mut pending = DepsRecord::default();
    assert_eq!(
        ws.register_deps_install("unknown", blocked_child(&rec.worktree_path), &mut pending)
            .unwrap(),
        None
    );
    let manifest = ws.layout.manifest();
    let previous = tmp.path().join("previous.json");
    std::fs::rename(&manifest, &previous).unwrap();
    std::fs::create_dir(&manifest).unwrap();
    let result = ws.register_deps_install(
        &rec.worktree_id,
        blocked_child(&rec.worktree_path),
        &mut pending,
    );
    assert!(matches!(result, Err(crate::GitError::Io(_))));
    assert!(ws.running_deps_installs().is_empty());
    assert_eq!(ws.get(&rec.worktree_id).unwrap().deps, rec.deps);
    std::fs::remove_dir(&manifest).unwrap();
    std::fs::rename(previous, manifest).unwrap();
    assert_eq!(
        Workspace::open(ws.config().clone())
            .unwrap()
            .get(&rec.worktree_id)
            .unwrap()
            .deps,
        rec.deps
    );
}

#[test]
fn an_unwritable_setup_log_reports_failure_without_registering_a_child() {
    let tmp = tempfile::tempdir().unwrap();
    let (ws, req) = crate::transaction_failure_tests::fixture(tmp.path());
    let ws = Arc::new(ws);
    let rec = ws.create(&req).unwrap();
    let id = rec.worktree_id.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    ws.set_setup_hooks(
        Arc::new(|_| SetupPlan::Run {
            command: "echo fixture".into(),
            env: vec![],
        }),
        Arc::new(move |_, status| tx.send(status).unwrap()),
    );
    std::fs::create_dir_all(ws.setup_log_path(&id)).unwrap();
    let result = ws.start_setup(rec, &req.repo_path).unwrap();
    assert_eq!(result.setup, Some(SetupStatus::Failed));
    assert_eq!(rx.try_recv().unwrap(), SetupStatus::Failed);
    assert!(ws.running_setups().is_empty());
}

/// Deterministic regression test (Item 1): holding `deps_done` while `watch_deps_install` takes
/// EITHER the superseded-gen branch OR the entry-gone branch must NOT prevent another thread from
/// locking `running_deps_installs`, and the watcher must finish once `deps_done` is released.
#[test]
fn watch_deps_install_abort_branches_do_not_hold_running_lock_across_notify() {
    let tmp = tempfile::tempdir().unwrap();
    let (ws, req) = crate::transaction_failure_tests::fixture(tmp.path());
    let ws = Arc::new(ws);
    let rec = ws.create(&req).unwrap();
    let id = rec.worktree_id.clone();

    let mut pending = DepsRecord {
        outcome: DepsOutcome::Pending,
        plan_digest: Some("det-digest".into()),
        ..Default::default()
    };
    let gen1 = ws
        .register_deps_install(&id, blocked_child(&rec.worktree_path), &mut pending)
        .unwrap()
        .unwrap();
    let gen2 = ws
        .register_deps_install(&id, blocked_child(&rec.worktree_path), &mut pending)
        .unwrap()
        .unwrap();
    assert_ne!(gen1, gen2);

    // 1. Superseded-gen branch (`entry.gen_id == gen2 != gen1`):
    {
        let deps_done_guard = ws.deps_done.0.lock().unwrap();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let ws_w = Arc::downgrade(&ws);
        let id_w = id.clone();
        let watcher = std::thread::spawn(move || {
            watch_deps_install(
                ws_w,
                id_w,
                gen1,
                "det-digest".into(),
                DepsMode::Installed,
                Duration::ZERO,
            );
            let _ = done_tx.send(());
        });

        // Give the watcher time to inspect `running_deps_installs` and block inside
        // `notify_deps_done()` waiting for `deps_done_guard`.
        std::thread::sleep(Duration::from_millis(50));
        assert!(
            done_rx.try_recv().is_err(),
            "watcher must still be blocked on deps_done"
        );

        let (lock_tx, lock_rx) = std::sync::mpsc::channel();
        let ws_l = Arc::clone(&ws);
        let locker = std::thread::spawn(move || {
            let _g = ws_l.running_deps_installs();
            let _ = lock_tx.send(());
        });
        lock_rx.recv_timeout(Duration::from_secs(2)).expect(
            "deadlock: superseded watcher held running_deps_installs across notify_deps_done",
        );
        locker.join().unwrap();

        drop(deps_done_guard);
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("superseded watcher should finish once deps_done is released");
        watcher.join().unwrap();
    }

    // 2. Entry-gone branch (`running_deps_installs` has no entry for `id`):
    ws.stop_setup(&id);
    assert!(ws.running_deps_installs().is_empty());
    {
        let deps_done_guard = ws.deps_done.0.lock().unwrap();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let ws_w = Arc::downgrade(&ws);
        let id_w = id.clone();
        let watcher = std::thread::spawn(move || {
            watch_deps_install(
                ws_w,
                id_w,
                gen2,
                "det-digest".into(),
                DepsMode::Installed,
                Duration::ZERO,
            );
            let _ = done_tx.send(());
        });

        std::thread::sleep(Duration::from_millis(50));
        assert!(
            done_rx.try_recv().is_err(),
            "watcher must still be blocked on deps_done"
        );

        let (lock_tx, lock_rx) = std::sync::mpsc::channel();
        let ws_l = Arc::clone(&ws);
        let locker = std::thread::spawn(move || {
            let _g = ws_l.running_deps_installs();
            let _ = lock_tx.send(());
        });
        lock_rx.recv_timeout(Duration::from_secs(2)).expect(
            "deadlock: entry-gone watcher held running_deps_installs across notify_deps_done",
        );
        locker.join().unwrap();

        drop(deps_done_guard);
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("entry-gone watcher should finish once deps_done is released");
        watcher.join().unwrap();
    }
}

/// Regression stress test (Item 1): `watch_deps_install` must never deadlock with
/// `wait_for_pending_deps_install` when entries are repeatedly removed (`stop_setup`) or
/// superseded (`register_deps_install` advancing `gen_id`) under concurrent waiter contention.
#[test]
fn watch_deps_install_abort_and_supersede_under_waiter_contention_never_deadlocks() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let tmp = tempfile::tempdir().unwrap();
    let (ws, req) = crate::transaction_failure_tests::fixture(tmp.path());
    let ws = Arc::new(ws);
    let rec = ws.create(&req).unwrap();
    let id = rec.worktree_id.clone();

    let stop = Arc::new(AtomicBool::new(false));
    let (done_tx, done_rx) = std::sync::mpsc::channel::<&'static str>();

    // Four waiter threads hammering `wait_for_pending_deps_install` (acquires `deps_done` then
    // checks `running_deps_installs` and `starting_deps_installs`).
    let mut handles = Vec::new();
    for _ in 0..4 {
        let ws_w = Arc::clone(&ws);
        let id_w = id.clone();
        let stop_w = Arc::clone(&stop);
        let tx_w = done_tx.clone();
        handles.push(std::thread::spawn(move || {
            while !stop_w.load(Ordering::Relaxed) {
                let _ = ws_w.wait_for_pending_deps_install(&id_w, Duration::from_millis(2));
            }
            let _ = tx_w.send("waiter");
        }));
    }

    // Churn thread: repeatedly registers installs, fires stale-gen watchers (hitting the
    // superseded-gen branch), supersedes with a newer gen, and calls `stop_setup` (hitting the
    // entry-gone branch) while live watchers run concurrently.
    let ws_c = Arc::clone(&ws);
    let id_c = id.clone();
    let cwd_c = rec.worktree_path.clone();
    let stop_c = Arc::clone(&stop);
    let tx_c = done_tx.clone();
    handles.push(std::thread::spawn(move || {
        for _ in 0..24 {
            let mut pending = DepsRecord {
                outcome: DepsOutcome::Pending,
                plan_digest: Some("stress-digest".into()),
                ..Default::default()
            };
            let gen1 = ws_c
                .register_deps_install(&id_c, blocked_child(&cwd_c), &mut pending)
                .unwrap()
                .unwrap();

            // Supersede gen1 with gen2 while spawning watchers for both gen1 (superseded) and
            // gen2 (will race with `stop_setup` removing the entry).
            let gen2 = ws_c
                .register_deps_install(&id_c, blocked_child(&cwd_c), &mut pending)
                .unwrap()
                .unwrap();

            let ws_s = Arc::downgrade(&ws_c);
            let id_s = id_c.clone();
            let h_stale = std::thread::spawn(move || {
                watch_deps_install(
                    ws_s,
                    id_s,
                    gen1,
                    "stress-digest".into(),
                    DepsMode::Installed,
                    Duration::ZERO,
                );
            });

            let ws_l = Arc::downgrade(&ws_c);
            let id_l = id_c.clone();
            let h_live = std::thread::spawn(move || {
                watch_deps_install(
                    ws_l,
                    id_l,
                    gen2,
                    "stress-digest".into(),
                    DepsMode::Installed,
                    Duration::ZERO,
                );
            });

            // Remove the entry concurrently to exercise the entry-gone branch too.
            ws_c.stop_setup(&id_c);
            let _ = h_stale.join();
            let _ = h_live.join();
        }
        stop_c.store(true, Ordering::Relaxed);
        let _ = tx_c.send("churn");
    }));

    // Hard 15-second limit: any lock-order deadlock fails fast instead of hanging CI.
    for _ in 0..5 {
        done_rx.recv_timeout(Duration::from_secs(15)).expect(
            "deadlock detected between watch_deps_install and wait_for_pending_deps_install",
        );
    }
    for h in handles {
        h.join().unwrap();
    }
    ws.stop_setup(&id);
    assert!(ws.running_deps_installs().is_empty());
}

/// Regression test (Item 2): `run_deps_install_inner` must ONLY take the Ready shortcut when the
/// waited-on install's `plan_digest` matches the expected digest. When it differs, it loops,
/// reserves, and takes the normal path (returning `PlanChanged` when files moved, or running the
/// approved plan when live files match the expected digest).
#[test]
fn ready_shortcut_checks_expected_plan_digest_before_returning() {
    let tmp = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(tmp.path()).unwrap();
    let repo = base.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = crate::Git::system().unwrap();
    for args in [
        &["init", "--template=", "-b", "main"][..],
        &["config", "user.name", "Fixture"],
        &["config", "user.email", "fixture@example.invalid"],
        &["config", "commit.gpgsign", "false"],
    ] {
        git.cmd(&repo).args(args).run().unwrap();
    }
    std::fs::write(repo.join("package.json"), r#"{"name":"digest-check"}"#).unwrap();
    std::fs::write(
        repo.join("package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{"":{}}}"#,
    )
    .unwrap();
    git.cmd(&repo).args(["add", "-A"]).run().unwrap();
    git.cmd(&repo).args(["commit", "-m", "init"]).run().unwrap();

    let ws = Arc::new(Workspace::open(crate::WorkspaceConfig::new(base.join("state"))).unwrap());
    let rec = ws
        .create(&crate::CreateRequest {
            repo_path: repo,
            workflow_id: "wf-digest-shortcut".into(),
            base_ref: "main".into(),
            mode: crate::CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    let id = rec.worktree_id.clone();

    let live_plan = deps::plan_install(
        ws.git(),
        &rec.worktree_path,
        Some(&rec.resolved_base_oid),
        false,
        std::env::consts::OS,
        std::env::consts::ARCH,
    )
    .unwrap();

    // Case A: An in-flight install holds the reservation and finishes Ready with a DIFFERENT
    // digest ("stale-other-digest") while `run_deps_install_for_plan` waits expecting
    // "approved-different-digest" (files moved vs approved). Must return `PlanChanged`, NOT
    // `Completed(Ready)`.
    let guard = ws.try_reserve_deps_install(&id).unwrap();
    let ws_wait = Arc::clone(&ws);
    let id_wait = id.clone();
    let waiter = std::thread::spawn(move || {
        ws_wait
            .run_deps_install_for_plan(&id_wait, Some("approved-different-digest"))
            .unwrap()
    });
    std::thread::sleep(Duration::from_millis(40));
    ws.set_deps_record(
        &id,
        DepsRecord {
            mode: DepsMode::Installed,
            ecosystem: Ecosystem::Npm,
            outcome: DepsOutcome::Ready,
            plan_digest: Some("stale-other-digest".into()),
            ..Default::default()
        },
    )
    .unwrap();
    drop(guard);

    let res = waiter.join().unwrap();
    match res {
        DepsInstallRun::PlanChanged(updated) => {
            assert_eq!(updated.outcome, DepsOutcome::Pending);
            assert_eq!(
                updated.plan_digest.as_deref(),
                Some(live_plan.plan_digest.as_str())
            );
        }
        other => panic!("expected PlanChanged when waited-on digest differs, got {other:?}"),
    }

    // Case B: Waited-on install finishes Ready with a stale digest ("stale-other-digest"), while
    // the caller approved the LIVE plan's digest (`live_plan.plan_digest`). Must NOT take the
    // Ready shortcut; must loop, reserve, and run the approved plan (recording `live_plan`'s
    // digest and attempting the install instead of silently returning the stale Ready record).
    let guard2 = ws.try_reserve_deps_install(&id).unwrap();
    let ws_wait2 = Arc::clone(&ws);
    let id_wait2 = id.clone();
    let expected_live = live_plan.plan_digest.clone();
    let waiter2 = std::thread::spawn(move || {
        ws_wait2
            .run_deps_install_for_plan(&id_wait2, Some(&expected_live))
            .unwrap()
    });
    std::thread::sleep(Duration::from_millis(40));
    ws.set_deps_record(
        &id,
        DepsRecord {
            mode: DepsMode::Installed,
            ecosystem: Ecosystem::Npm,
            outcome: DepsOutcome::Ready,
            plan_digest: Some("stale-other-digest".into()),
            ..Default::default()
        },
    )
    .unwrap();
    drop(guard2);

    let res2 = waiter2.join().unwrap();
    match res2 {
        DepsInstallRun::Completed(done) => {
            assert_eq!(
                done.plan_digest.as_deref(),
                Some(live_plan.plan_digest.as_str()),
                "must have executed the approved plan rather than returning stale-other-digest"
            );
            // No install sandbox is attached in this unit test, so the normal path failed closed
            // at spawn instead of returning the stale Ready record.
            assert_eq!(done.outcome, DepsOutcome::Failed);
        }
        other => panic!("expected normal path to run approved plan, got {other:?}"),
    }
}

/// Regression test (Item 4): `wait_for_pending_deps_install_until` stops promptly when the
/// cancel callback flips to `true`, instead of blocking for `SETUP_TIMEOUT`.
#[test]
fn wait_for_pending_deps_install_until_stops_promptly_on_cancel() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let tmp = tempfile::tempdir().unwrap();
    let (ws, req) = crate::transaction_failure_tests::fixture(tmp.path());
    let ws = Arc::new(ws);
    let rec = ws.create(&req).unwrap();
    let id = rec.worktree_id.clone();

    let _guard = ws.try_reserve_deps_install(&id).unwrap();
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancel_trigger = Arc::clone(&cancelled);
    let flipper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(60));
        cancel_trigger.store(true, Ordering::SeqCst);
    });

    let started = Instant::now();
    let _ = ws
        .wait_for_pending_deps_install_until(&id, Duration::from_secs(600), &|| {
            cancelled.load(Ordering::SeqCst)
        })
        .unwrap();
    let elapsed = started.elapsed();
    flipper.join().unwrap();
    assert!(
        elapsed < Duration::from_secs(2),
        "wait should stop promptly on cancel, took {elapsed:?}"
    );
}
