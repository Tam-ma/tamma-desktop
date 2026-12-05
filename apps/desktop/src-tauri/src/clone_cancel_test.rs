use super::*;

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn cancel_command_only_stops_the_clone_named_by_the_ui() {
    use tauri::Manager;
    let app = tauri::test::mock_app();
    let jobs = CloneJobs::default();
    let first = Arc::new(CloneJob::default());
    let second = Arc::new(CloneJob::default());
    {
        let mut map = jobs.jobs.lock().unwrap();
        map.insert("first".into(), first.clone());
        map.insert("second".into(), second.clone());
    }
    app.manage(jobs);
    assert!(!project_clone_cancel(app.state(), "absent".into()));
    assert!(project_clone_cancel(app.state(), "second".into()));
    assert!(second.is_cancelled());
    assert!(!first.is_cancelled());
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
async fn a_duplicate_request_cannot_take_over_an_existing_clone() {
    use tauri::Manager;
    let test =
        "project_create::clone_cancel_test::a_duplicate_request_cannot_take_over_an_existing_clone";
    if crate::daemon_ops::daemon_op_cases::run_in_fixture(test) {
        return;
    }
    let excluded = crate::providers::search_dirs(&git_env(), false);
    tamma_core::tool_path::set_excluded_roots(excluded);
    let directory = tempfile::tempdir().unwrap();
    let mut context = tauri::test::mock_context(tauri::test::noop_assets());
    context.config_mut().app.app_directories_override = Some(
        tauri::utils::config::AppDirectoriesOverride::Root(directory.path().to_owned()),
    );
    let app = tauri::test::mock_builder().build(context).unwrap();
    let jobs = CloneJobs::default();
    let first = Arc::new(CloneJob::default());
    jobs.jobs
        .lock()
        .unwrap()
        .insert("shared".into(), first.clone());
    std::thread::scope(|scope| {
        assert!(scope
            .spawn(|| {
                let _guard = jobs.jobs.lock().unwrap();
                panic!("interrupted registry operation");
            })
            .join()
            .is_err());
    });
    app.manage(jobs);
    for id in ["", "shared"] {
        let err = project_clone(
            app.handle().clone(),
            app.state(),
            "https://example.invalid/fixture/repo".into(),
            id.into(),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, "PROJECT.REQUEST_INVALID");
    }
    let error = project_clone(
        app.handle().clone(),
        app.state(),
        "https://example.invalid/fixture/repo".into(),
        "new".into(),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "GIT.NOT_FOUND");
    assert!(!project_clone_cancel(app.state(), "new".into()));
    assert!(!first.is_cancelled());
    assert!(project_clone_cancel(app.state(), "shared".into()));
    assert!(first.is_cancelled());
}

#[test]
fn clone_failure_keeps_the_recent_diagnostic_and_reports_progress_once() {
    let mut stderr = "old output\n".to_owned();
    for _ in 0..8 {
        stderr.push_str(&"é".repeat(401));
        stderr.push('\n');
    }
    stderr.push_str("Receiving objects: 10%\rReceiving objects: 10%\rfatal: Authentication failed");
    let mut phases = Vec::new();
    let tail = read_progress(stderr.as_bytes(), || {}, &mut |phase, percent| {
        phases.push((phase, percent))
    });
    assert!(tail.len() <= STDERR_TAIL);
    assert!(!tail.contains("old output"));
    assert!(tail.ends_with("fatal: Authentication failed\n"));
    assert_eq!(classify_failure(&tail).code, "GIT.AUTH");
    assert_eq!(phases, [(ClonePhase::Receiving, Some(10))]);
}

#[test]
fn project_creation_reports_an_unavailable_root_without_replacing_the_parent_file() {
    let temp = tests::tmp();
    let file = temp.path().join("existing");
    std::fs::write(&file, b"existing file").unwrap();
    let err = create_project(&file.join("Projects"), None, "Example").unwrap_err();
    assert_eq!(err.code, "PROJECT.ROOT_UNAVAILABLE");
    assert_eq!(std::fs::read(file).unwrap(), b"existing file");
}

#[cfg(windows)]
#[test]
fn project_clone_resolves_git_in_program_files_and_checks_its_exclusions() {
    let temp = tests::tmp();
    let binary = temp.path().join("Git/cmd/git.exe");
    std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
    std::fs::write(&binary, b"fixture").unwrap();
    let env = vec![("ProgramFiles".to_owned(), temp.path().display().to_string())];
    assert_eq!(resolve_git(&env, &[]), Some(binary));
    assert_eq!(resolve_git(&env, &[temp.path().to_owned()]), None);
}

#[test]
fn unavailable_os_directories_and_invalid_git_ports_have_distinct_ui_errors() {
    let home = resolve_home(Err(tauri::Error::UnknownPath)).unwrap_err();
    assert_eq!(home.code, "PROJECT.ROOT_INVALID");
    assert!(home.message.contains("home folder"));
    let settings = ipc::settings_directory(Err(tauri::Error::UnknownPath)).unwrap_err();
    assert_eq!(settings.code, "SETTINGS.PATH");
    assert_eq!(
        validate_git_url("https://example.invalid:99999/owner/repo")
            .unwrap_err()
            .code,
        "PROJECT.URL_INVALID"
    );
}

#[test]
fn cancelled_job_recovers_its_child_slot_after_an_interrupted_worker() {
    let job = CloneJob::default();
    std::thread::scope(|scope| {
        assert!(scope
            .spawn(|| {
                let _guard = job.child.lock().unwrap();
                panic!("interrupted clone worker");
            })
            .join()
            .is_err());
    });
    job.cancel();
    assert!(job.is_cancelled());
    assert!(job.poll().is_none());
    assert!(!job.kill());
}

#[cfg(unix)]
#[test]
fn failed_git_child_is_reaped_after_an_interrupted_worker() {
    let dir = tests::tmp();
    let root = dir.path().join("Projects");
    let job = CloneJob::default();
    std::thread::scope(|scope| {
        assert!(scope
            .spawn(|| {
                let _guard = job.child.lock().unwrap();
                panic!("worker stopped before launch");
            })
            .join()
            .is_err());
    });
    let url = validate_git_url("https://example.invalid/team/repo.git").unwrap();
    let env = vec![("HOME".to_owned(), dir.path().display().to_string())];
    let err = clone_project(
        Path::new("/usr/bin/false"),
        &env,
        &root,
        None,
        &url,
        &job,
        CloneLimits::default(),
        |_, _| {},
    )
    .unwrap_err();
    assert_eq!(err.code, "GIT.CLONE_FAILED");
    assert!(!root.join("repo").exists());
    assert!(job.poll().is_none());
    assert!(!job.kill());
}
