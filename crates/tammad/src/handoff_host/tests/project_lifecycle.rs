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
