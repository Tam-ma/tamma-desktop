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
    let id = &rec.worktree_id;
    let log = ws.setup_log_path(id);
    append_log(&log, "start\n", true).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    ws.set_setup_hooks(
        Arc::new(|_| SetupPlan::NoScript),
        Arc::new(move |r, status| tx.send((r.worktree_id.clone(), status)).unwrap()),
    );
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
