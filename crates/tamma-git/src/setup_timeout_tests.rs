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
        .register_deps_install(
            id,
            RunningDepsInstall::unconfined(blocked_child(&rec.worktree_path)),
            &mut pending,
        )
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
        ws.register_deps_install(
            "unknown",
            RunningDepsInstall::unconfined(blocked_child(&rec.worktree_path)),
            &mut pending
        )
        .unwrap(),
        None
    );
    let manifest = ws.layout.manifest();
    let previous = tmp.path().join("previous.json");
    std::fs::rename(&manifest, &previous).unwrap();
    std::fs::create_dir(&manifest).unwrap();
    let result = ws.register_deps_install(
        &rec.worktree_id,
        RunningDepsInstall::unconfined(blocked_child(&rec.worktree_path)),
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
