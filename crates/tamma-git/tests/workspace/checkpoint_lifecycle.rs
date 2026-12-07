use super::*;

#[test]
fn revised_turn_keeps_the_initial_baseline_and_remains_readable_after_archival() {
    let fx = Fx::new();
    let ws = fx.workspace();
    let rec = fx.create(&ws, "revisions", "main");
    let start = ws
        .checkpoint_begin(&rec.worktree_id, "run", "turn1")
        .unwrap();
    assert!(matches!(
        ws.checkpoint_begin(&rec.worktree_id, "run", "duplicate"),
        Err(GitError::Conflict(_))
    ));
    write(&rec.worktree_path, "first.txt", "first");
    let sealed = ws.checkpoint_end(&start.checkpoint_id).unwrap();
    assert!(matches!(
        ws.checkpoint_end(&start.checkpoint_id),
        Err(GitError::Conflict(_))
    ));
    assert!(matches!(
        ws.begin_revision(
            &rec.worktree_id,
            "another",
            "turn2",
            Some(&start.checkpoint_id)
        ),
        Err(GitError::Conflict(_))
    ));
    let revision = ws
        .begin_revision(&rec.worktree_id, "run", "turn2", Some(&start.checkpoint_id))
        .unwrap();
    assert_eq!(revision.before, sealed.before);
    write(&rec.worktree_path, "second.txt", "second");
    let archived = ws.capture_failed(&rec.worktree_id).unwrap();
    assert_eq!(archived.checkpoint_id, revision.checkpoint_id);
    ws.remove_failed(&archived, false).unwrap();
    let reopened = fx.workspace();
    assert_eq!(
        paths(&reopened, &archived.checkpoint_id),
        [(0, "first.txt".into()), (0, "second.txt".into())]
    );
    assert!(matches!(
        reopened.checkpoint("absent"),
        Err(GitError::NotFound(_))
    ));
    assert!(matches!(
        reopened.checkpoint_for_turn(&rec.worktree_id, "duplicate"),
        Err(GitError::NotFound(_))
    ));
}

#[test]
fn incomplete_archives_report_which_field_is_missing_before_creating_a_checkout() {
    let fx = Fx::new();
    let ws = fx.workspace();
    let rec = fx.create(&ws, "archived", "main");
    let cp = ws.capture_failed(&rec.worktree_id).unwrap();
    ws.resume_archived(&rec, &cp.checkpoint_id).unwrap();
    assert_eq!(
        fx.workspace()
            .checkpoint(&cp.checkpoint_id)
            .unwrap()
            .turn_id,
        format!("failure-{}", cp.checkpoint_id)
    );
    ws.remove_failed(&cp, false).unwrap();
    let registry = ws.root().join("registry.json");
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&registry).unwrap()).unwrap();
    let mut unlocated = saved.clone();
    unlocated.as_object_mut().unwrap().remove("archived_repos");
    std::fs::write(&registry, serde_json::to_vec(&unlocated).unwrap()).unwrap();
    assert!(
        matches!(fx.workspace().turn_diff(&cp.checkpoint_id, &DiffRequest::default()), Err(GitError::NotFound(id)) if id == rec.worktree_id)
    );
    for (field, expected) in [
        ("/after", "Missing failure snapshot"),
        ("/after/head", "Missing failure HEAD"),
        ("/after/index_tree", "Missing failure index"),
    ] {
        let mut damaged = saved.clone();
        *damaged["checkpoints"][0].pointer_mut(field).unwrap() = serde_json::Value::Null;
        std::fs::write(&registry, serde_json::to_vec(&damaged).unwrap()).unwrap();
        let reopened = fx.workspace();
        assert!(
            matches!(reopened.resume_archived(&rec, &cp.checkpoint_id), Err(GitError::Conflict(message)) if message == expected)
        );
        assert!(!rec.worktree_path.exists());
        assert!(reopened.list(None).unwrap().is_empty());
    }
    std::fs::write(&registry, serde_json::to_vec(&saved).unwrap()).unwrap();
    let reopened = fx.workspace();
    let mut missing_branch = rec.clone();
    missing_branch.branch = None;
    assert!(
        matches!(reopened.resume_archived(&missing_branch, &cp.checkpoint_id), Err(GitError::Conflict(message)) if message == "Missing run branch")
    );
    reopened.resume_archived(&rec, &cp.checkpoint_id).unwrap();
    assert_eq!(
        git(&rec.worktree_path, &["rev-parse", "HEAD"]),
        rec.head.unwrap()
    );
}

#[test]
fn normal_removal_releases_checkpoint_refs_and_rolled_forward_failure_history() {
    let fx = Fx::new();
    let ws = fx.workspace();
    let rec = fx.create(&ws, "pin-cleanup", "main");
    let open = ws
        .checkpoint_begin(&rec.worktree_id, "pin-cleanup", "implement-g1")
        .unwrap();
    let sealed = ws.checkpoint_end(&open.checkpoint_id).unwrap();
    let revised = ws.capture_failed(&rec.worktree_id).unwrap();
    assert_ne!(revised.checkpoint_id, sealed.checkpoint_id);
    assert_eq!(revised.before, sealed.before);
    let pins = git(
        &fx.repo,
        &["for-each-ref", "--format=%(refname)", "refs/tamma"],
    );
    assert!(pins.contains(&sealed.checkpoint_id) && pins.contains(&revised.checkpoint_id));
    ws.remove(&rec.worktree_id, &RemoveOptions::default())
        .unwrap();
    assert!(git(
        &fx.repo,
        &["for-each-ref", "--format=%(refname)", "refs/tamma"]
    )
    .is_empty());
    assert!(fx.workspace().checkpoints(&rec.worktree_id).is_empty());
}

#[test]
fn pruning_recognizes_a_reviewed_pin_that_differs_from_the_snapshot_commit() {
    let fx = Fx::new();
    let ws = fx.workspace();
    let rec = fx.create(&ws, "reviewed", "main");
    let id = &rec.worktree_id;
    let opened = ws.checkpoint_begin(id, "reviewed", "implement-g1").unwrap();
    let sealed = ws.checkpoint_end(&opened.checkpoint_id).unwrap();
    let head = rec.head.as_deref().unwrap();
    assert_ne!(sealed.after.as_ref().unwrap().commit, head);
    ws.prune_merged(&fx.repo).unwrap();
    assert!(rec.worktree_path.is_dir());
    ws.pin_reviewed(&sealed, head).unwrap();
    ws.prune_merged(&fx.repo).unwrap();
    assert!(!rec.worktree_path.exists());
    assert_eq!(
        fx.workspace()
            .checkpoint(&opened.checkpoint_id)
            .unwrap()
            .reviewed_commit
            .as_deref(),
        Some(head)
    );
}
