#![allow(clippy::unwrap_used)]
use super::*;

fn blocked_child(cwd: &Path) -> Child {
    #[cfg(unix)]
    let mut cmd = shell("exec /bin/cat");
    #[cfg(windows)]
    let mut cmd = Command::new("cmd.exe");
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
        &["init", "-b", "main"][..],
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
        .spawn_deps_install(&rec, &rec.worktree_path, &plan)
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
