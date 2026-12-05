use super::*;
use tamma_workflows::tools::{ThreadHistoryQuery, ThreadHistorySource};

#[test]
fn a_registered_project_owns_its_new_thread_in_the_reopened_catalog() {
    let tmp = tempfile::Builder::new()
        .prefix("hand-off")
        .tempdir()
        .unwrap();
    let state = tamma_core::StateRoot::open(&tmp.path().join("state")).unwrap();
    let cfg = tamma_threads::ThreadsConfig::for_state_root(&state);
    let open = || ThreadsHost {
        threads: Arc::new(Threads::open(cfg.clone(), tamma_threads::null_sink()).unwrap()),
    };
    let host = open();
    let folder = tmp.path().join("invoices");
    std::fs::create_dir(&folder).unwrap();
    let project = host.register(&folder).unwrap();
    assert_eq!(host.projects().unwrap().len(), 1);
    let canonical = std::fs::canonicalize(&folder).unwrap();
    assert_eq!(project.workspace_root.canonicalize().unwrap(), canonical);
    assert_eq!(
        host.default_folder("  Vendor reports ").unwrap(),
        project
            .workspace_root
            .parent()
            .unwrap()
            .join("Vendor-reports")
    );
    let missing = Workspace::Worktree {
        base_ref: "main".into(),
    };
    assert!(host
        .create_thread("absent", "title", "task", &missing)
        .is_err());
    assert!(host.init_git("absent", &folder).is_err());
    let prior = host.project_thread(&project.id).unwrap();
    let created = host
        .create_thread(
            &project.id,
            "Review invoices",
            "Check totals",
            &Workspace::Root,
        )
        .unwrap();
    assert!(host.init_git(&project.id, &folder).unwrap());
    assert!(!host.init_git(&project.id, &folder).unwrap());
    assert!(folder.join(".git").is_dir());
    drop(host);
    let reopened = open();
    let row = reopened.thread(&created.thread_id).unwrap().unwrap();
    assert_eq!(row.project_id, project.id);
    assert_eq!(row.title, "Review invoices");
    assert_eq!(
        reopened.project_thread(&project.id).unwrap(),
        Some(prior.unwrap_or_else(|| created.thread_id.clone()))
    );
    assert!(reopened.thread("missing-thread").unwrap().is_none());
    let mut query = ThreadHistoryQuery {
        project_id: project.id,
        caller_thread_id: None,
        thread_id: Some(created.thread_id),
        predecessor: false,
        before_ordinal: None,
        limit: 10,
    };
    assert_eq!(
        reopened.thread_history(&query).unwrap()["thread"]["title"],
        "Review invoices"
    );
    query.limit = 0;
    assert_eq!(
        reopened.thread_history(&query).unwrap_err().code,
        tamma_core::ErrorCode::InvalidParams
    );
}

#[test]
#[ignore = "BUG: a root-folder handoff on a Git project requests the default worktree instead"]
fn root_handoff_uses_the_project_folder_even_without_a_worktree_service() {
    let tmp = tempfile::Builder::new()
        .prefix("handoff")
        .tempdir()
        .unwrap();
    let state = tamma_core::StateRoot::open(&tmp.path().join("state")).unwrap();
    let cfg = tamma_threads::ThreadsConfig::for_state_root(&state);
    let host = ThreadsHost {
        threads: Arc::new(Threads::open(cfg, tamma_threads::null_sink()).unwrap()),
    };
    let folder = tmp.path().join("invoices");
    std::fs::create_dir(&folder).unwrap();
    let project = host.register(&folder).unwrap();
    assert!(host.init_git(&project.id, &folder).unwrap());
    let thread = host
        .create_thread(
            &project.id,
            "Review invoices",
            "Check totals",
            &Workspace::Root,
        )
        .unwrap();
    let row = host
        .threads
        .thread_view(&thread.thread_id)
        .unwrap()
        .unwrap();
    assert_eq!(row["workspace_mode"], "shared");
}

#[test]
fn the_first_projects_proposed_folder_uses_home_or_requests_a_folder() {
    let tmp = tempfile::tempdir().unwrap();
    if !crate::test_support::isolated(|c| {
        c.env_remove("HOME");
    }) {
        return;
    }
    let root = tamma_core::StateRoot::open(tmp.path()).unwrap();
    let cfg = tamma_threads::ThreadsConfig::for_state_root(&root);
    let host = ThreadsHost {
        threads: Arc::new(Threads::open(cfg, tamma_threads::null_sink()).unwrap()),
    };
    assert_eq!(
        host.default_folder("Invoice").unwrap_err().message,
        "Name the folder for the new project."
    );
    assert!(host.projects().unwrap().is_empty());
}

#[test]
fn a_worktree_uses_a_known_base_and_falls_back_to_head_for_a_missing_ref() {
    let tmp = tempfile::tempdir().unwrap();
    let git = tamma_git::Git::system().unwrap();
    for args in [
        &["init", "-q", "-b", "fixture-base"][..],
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--allow-empty",
            "-qm",
            "Fixture",
        ],
    ] {
        git.cmd(tmp.path()).args(args).run().unwrap();
    }
    assert_eq!(base_or_head(tmp.path(), "fixture-base"), "fixture-base");
    assert_eq!(base_or_head(tmp.path(), "unknown"), "HEAD");
}

#[test]
fn the_first_project_is_proposed_under_the_persons_projects_folder() {
    let dir = tempfile::tempdir().unwrap();
    if !crate::test_support::isolated(|child| {
        child.env("HOME", dir.path());
    }) {
        return;
    }
    let root = tamma_core::StateRoot::open(dir.path()).unwrap();
    let cfg = tamma_threads::ThreadsConfig::for_state_root(&root);
    let host = ThreadsHost {
        threads: Arc::new(Threads::open(cfg, tamma_threads::null_sink()).unwrap()),
    };
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let folder = host.default_folder("Invoice check").unwrap();
    assert_eq!(folder, home.join("Projects").join("Invoice-check"));
    assert!(!folder.exists());
}
