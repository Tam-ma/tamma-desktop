use super::*;

fn archive_and_resume(keep_branch: bool) {
    let fx = Fx::new();
    let ws = fx.workspace();
    let rec = fx.create(&ws, "recover", "main");
    let wt = &rec.worktree_path;
    write(wt, "README.md", "staged\n");
    git(wt, &["add", "README.md"]);
    write(wt, "README.md", "working copy\n");
    write(wt, "notes", "untracked\n");
    let cp = ws.capture_failed(&rec.worktree_id).unwrap();
    ws.remove_failed(&cp, keep_branch).unwrap();
    assert!(!wt.exists());
    drop(ws);

    let reopened = fx.workspace();
    reopened.resume_archived(&rec, &cp.checkpoint_id).unwrap();
    assert_eq!(reopened.active_path(&rec.worktree_id).unwrap(), *wt);
    assert_eq!(git(wt, &["show", ":README.md"]), "staged");
    assert_eq!(
        std::fs::read(wt.join("README.md")).unwrap(),
        b"working copy\n"
    );
    assert_eq!(std::fs::read(wt.join("notes")).unwrap(), b"untracked\n");
    assert_eq!(git(wt, &["symbolic-ref", "HEAD"]), rec.branch.unwrap());
}

#[test]
fn archived_worktree_restores_staged_unstaged_and_untracked_files() {
    archive_and_resume(false);
}

#[test]
fn archived_worktree_resumes_with_its_retained_branch() {
    archive_and_resume(true);
}

#[test]
fn edits_after_failure_capture_keep_the_checkout_and_index() {
    let fx = Fx::new();
    let ws = fx.workspace();
    let rec = fx.create(&ws, "changed", "main");
    let cp = ws.capture_failed(&rec.worktree_id).unwrap();
    write(&rec.worktree_path, "README.md", "newer\n");
    git(&rec.worktree_path, &["add", "README.md"]);
    assert!(matches!(
        ws.remove_failed(&cp, false),
        Err(GitError::Conflict(_))
    ));
    let wt = fx.workspace().active_path(&rec.worktree_id).unwrap();
    assert_eq!(git(&wt, &["show", ":README.md"]), "newer");
}

#[test]
fn reviewed_revision_persists_the_same_oid_in_git_and_the_checkpoint() {
    let fx = Fx::new();
    let old = git(&fx.repo, &["rev-parse", "HEAD"]);
    write(&fx.repo, "later", "second commit");
    commit_all(&fx.repo, "advance main");
    let ws = fx.workspace();
    let rec = ws
        .create_revision(&req(&fx.repo, "review", "refs/heads/main"), 2, &old)
        .unwrap();
    assert_eq!(git(&rec.worktree_path, &["rev-parse", "HEAD"]), old);
    let cp = ws
        .checkpoint_begin(&rec.worktree_id, "run", "review")
        .unwrap();
    let sealed = ws.checkpoint_end(&cp.checkpoint_id).unwrap();
    ws.pin_reviewed(&sealed, &old).unwrap();
    let reopened = fx.workspace();
    let stored = reopened
        .checkpoint_for_turn(&rec.worktree_id, "review")
        .unwrap();
    assert_eq!(stored.reviewed_commit.as_deref(), Some(old.as_str()));
    let pin = stored
        .pin_refs()
        .into_iter()
        .find(|p| p.ends_with("/reviewed"))
        .unwrap();
    assert_eq!(git(&fx.repo, &["rev-parse", &pin]), old);
    assert_eq!(stored.event_payload()["after"]["head"], old);
    assert_eq!(stored.event_payload()["before"]["head"], old);
}

#[test]
fn temporary_workspace_paths_are_private_to_each_checkout_lifetime() {
    let fx = Fx::new();
    let root = tamma_core::StateRoot::open(&fx.base.join("state")).unwrap();
    let ws = Workspace::open(WorkspaceConfig::for_state_root(&root)).unwrap();
    // Plain, never `\\?\C:\…` on Windows: git can't use a verbatim path.
    assert_eq!(
        ws.config().root,
        tamma_core::paths::simplified(root.path()).join("worktrees")
    );
    let rec = fx.create(&ws, "scratch", "main");
    let scratch = ws.scratch_dir(&rec.worktree_id).unwrap();
    assert!(scratch.starts_with(ws.root()));
    assert!(ws.worktree_containing(&scratch).is_none());
    std::fs::write(scratch.join("output"), "scratch").unwrap();
    let source = rec.worktree_path.join("README.md");
    assert_eq!(
        ws.worktree_containing(&source).unwrap().worktree_id,
        rec.worktree_id
    );
    assert_eq!(
        ws.original_checkout_for_path(&source, None),
        Some(fx.repo.clone())
    );
    ws.remove(&rec.worktree_id, &RemoveOptions::default())
        .unwrap();
    assert!(!scratch.exists());
    assert!(ws.worktree_containing(&source).is_none());
}

#[test]
fn skipped_dependencies_are_visible_to_the_waiter_after_reopen() {
    use tamma_git::deps::DepsOutcome;
    let fx = Fx::new();
    let ws = fx.workspace();
    let rec = fx.create(&ws, "skip", "main");
    ws.mark_deps_skipped(&rec.worktree_id).unwrap();
    let reopened = fx.workspace();
    assert_eq!(
        reopened
            .wait_for_pending_deps_install(&rec.worktree_id, Duration::ZERO)
            .unwrap(),
        DepsOutcome::Skipped
    );
    let deps = reopened.get(&rec.worktree_id).unwrap().deps.unwrap();
    assert!(!deps.is_pending());
    assert_eq!(deps.event_summary().outcome, DepsOutcome::Skipped);
    assert!(deps.pending_reason.is_none() && deps.install_gen.is_none());
}

#[test]
fn detached_refresh_updates_git_and_registry_only_for_a_clean_checkout() {
    let fx = Fx::new();
    let ws = fx.workspace();
    let mut request = req(&fx.repo, "refresh", "main");
    request.mode = CheckoutMode::Detached;
    let rec = ws.create(&request).unwrap();
    let ahead = with_origin_ahead(&fx);
    write(&rec.worktree_path, "draft", "local work");
    assert!(!ws.refresh_detached_from_origin(&rec.worktree_id).unwrap());
    assert_eq!(
        git(&rec.worktree_path, &["rev-parse", "HEAD"]),
        rec.resolved_base_oid
    );
    std::fs::remove_file(rec.worktree_path.join("draft")).unwrap();
    assert!(ws.refresh_detached_from_origin(&rec.worktree_id).unwrap());
    assert_eq!(git(&rec.worktree_path, &["rev-parse", "HEAD"]), ahead);
    assert_eq!(
        fx.workspace().get(&rec.worktree_id).unwrap().head,
        Some(ahead)
    );
}

#[test]
fn a_remote_merge_receipt_authorizes_removal_of_only_the_reviewed_tip() {
    let fx = Fx::new();
    let ws = fx.workspace();
    let rec = fx.create(&ws, "remote", "main");
    write(&rec.worktree_path, "new", "merged elsewhere");
    let tip = commit_all(&rec.worktree_path, "work");
    assert!(matches!(
        ws.remove_remotely_merged(&rec.worktree_id, &rec.resolved_base_oid),
        Err(GitError::Conflict(_))
    ));
    assert_eq!(git(&rec.worktree_path, &["rev-parse", "HEAD"]), tip);
    ws.remove_remotely_merged(&rec.worktree_id, &tip).unwrap();
    assert!(!rec.worktree_path.exists());
    assert!(!fx.repo.join("new").exists());
    assert_eq!(git(&fx.repo, &["rev-parse", "HEAD"]), rec.resolved_base_oid);
}

#[test]
fn linked_checkouts_contend_for_the_same_repository_lock() {
    let fx = Fx::new();
    let ws = fx.workspace();
    let rec = fx.create(&ws, "lock", "main");
    let main = RepoIdentity::discover(ws.git(), &fx.repo).unwrap();
    let linked = RepoIdentity::discover(ws.git(), &rec.worktree_path).unwrap();
    let held = ws.locks().try_lock(&main).unwrap();
    assert!(ws.locks().try_lock(&linked).is_none());
    drop(held);
    assert!(ws.locks().try_lock(&linked).is_some());
}

#[test]
fn preflight_lists_the_files_that_restore_will_change() {
    let fx = Fx::new();
    let ws = fx.workspace();
    let rec = fx.create(&ws, "rollback", "main");
    let cp = ws
        .checkpoint_begin(&rec.worktree_id, "run", "turn")
        .unwrap();
    let req = RestoreRequest {
        expected_generation: rec.generation,
        require_provider_rollback: false,
        provider_rollback_supported: false,
    };
    assert!(matches!(
        ws.restore_preflight(&cp.checkpoint_id, &req),
        Err(GitError::RestoreRefused(RestoreRefusal::CheckpointOpen))
    ));
    write(&rec.worktree_path, "README.md", "changed");
    ws.checkpoint_end(&cp.checkpoint_id).unwrap();
    let planned = ws.restore_preflight(&cp.checkpoint_id, &req).unwrap();
    assert_eq!(planned, ["README.md"]);
    assert_eq!(
        std::fs::read(rec.worktree_path.join("README.md")).unwrap(),
        b"changed"
    );
    assert_eq!(
        ws.restore(&cp.checkpoint_id, &req).unwrap().restored_paths,
        planned
    );
}

#[test]
fn local_push_approval_depends_on_the_destination_and_commits() {
    use tamma_git::hygiene::{push_range, push_target_for};
    let fx = Fx::new();
    with_origin_ahead(&fx);
    let ws = fx.workspace();
    let hooks = ws.empty_hooks_dir().unwrap();
    let target = |dest| {
        push_target_for(
            ws.git(),
            &fx.repo,
            Some("origin"),
            Some("HEAD"),
            Some(dest),
            &hooks,
        )
        .unwrap()
    };
    let main = target("refs/heads/main");
    let topic = target("refs/heads/topic");
    assert_ne!(main.identity(), topic.identity());
    let before = push_range(ws.git(), &fx.repo, &topic).unwrap();
    write(&fx.repo, "new", "more work");
    let head = commit_all(&fx.repo, "more");
    let after = push_range(ws.git(), &fx.repo, &target("refs/heads/topic")).unwrap();
    assert!(after.commits.contains(&head));
    assert_ne!(before.fingerprint(), after.fingerprint());
}

#[test]
fn no_install_is_needed_in_a_plain_worktree() {
    let fx = Fx::new();
    let ws = fx.workspace();
    let rec = fx.create(&ws, "plain", "main");
    assert!(!ws.deps_sandbox_write_confined());
    let result = ws.run_deps_install(&rec.worktree_id).unwrap();
    assert_eq!(result.outcome, tamma_git::deps::DepsOutcome::NotNeeded);
    assert_eq!(
        fx.workspace()
            .get(&rec.worktree_id)
            .unwrap()
            .deps
            .unwrap()
            .outcome,
        result.outcome
    );
}
