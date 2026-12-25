use super::*;

#[test]
fn a_detached_checkout_keeps_its_own_commit_when_the_remote_advances() {
    let fx = Fx::new();
    let ws = fx.workspace();
    let mut request = req(&fx.repo, "detach", "main");
    request.mode = CheckoutMode::Detached;
    let rec = ws.create(&request).unwrap();
    with_origin_ahead(&fx);
    write(&rec.worktree_path, "draft", "user change");
    let head = commit_all(&rec.worktree_path, "local commit");
    let tree = git(&rec.worktree_path, &["rev-parse", "HEAD^{tree}"]);
    assert!(matches!(
        ws.materialize_commit(&rec.worktree_id, &head, &tree),
        Err(GitError::Conflict(_))
    ));
    assert!(matches!(
        ws.sync_branch(&rec.worktree_id, tamma_git::LandsOn::LocalBranch),
        Err(GitError::Conflict(_))
    ));
    assert!(!ws.refresh_detached_from_origin(&rec.worktree_id).unwrap());
    assert_eq!(git(&rec.worktree_path, &["rev-parse", "HEAD"]), head);
    assert!(fx
        .workspace()
        .get(&rec.worktree_id)
        .unwrap()
        .note
        .unwrap()
        .contains("not refreshed"));
}

#[test]
fn origin_symbolic_head_wins_when_multiple_remotes_are_configured() {
    let fx = Fx::new();
    let tip = with_origin_ahead(&fx);
    let remote = fx.base.join("origin.git");
    git(
        &fx.repo,
        &["remote", "add", "mirror", remote.to_str().unwrap()],
    );
    git(&fx.repo, &["fetch", "origin", "main"]);
    git(
        &fx.repo,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );
    let ws = fx.workspace();
    let rec = ws.create(&origin_req(&fx.repo, "remote-head")).unwrap();
    assert!(rec.started_from_origin);
    assert_eq!(git(&rec.worktree_path, &["rev-parse", "HEAD"]), tip);
}

#[test]
fn git_ref_collision_rolls_back_the_intent_and_allows_retry() {
    let fx = Fx::new();
    git(&fx.repo, &["branch", "tamma"]);
    let request = req(&fx.repo, "retry", "main");
    let ws = fx.workspace();
    assert!(matches!(ws.create(&request), Err(GitError::Command { .. })));
    let reopened = fx.workspace();
    assert!(reopened.list(None).unwrap().is_empty());
    assert_eq!(
        git(&fx.repo, &["worktree", "list", "--porcelain"])
            .lines()
            .filter(|line| line.starts_with("worktree "))
            .count(),
        1
    );
    git(&fx.repo, &["branch", "-d", "tamma"]);
    let created = reopened.create(&request).unwrap();
    assert_eq!(created.ownership_state, Ownership::Active);
    assert_eq!(created.branch.as_deref(), Some("refs/heads/tamma/retry"));
}

#[test]
fn reconciliation_drops_a_removed_pending_checkout_and_persists_an_active_tip() {
    let fx = Fx::new();
    let mut config = fx.config();
    config.fail_point = Some(FailPoint::AfterWorktreeAdd);
    let interrupted = Workspace::open(config).unwrap();
    assert!(matches!(
        interrupted.create(&req(&fx.repo, "removed", "main")),
        Err(GitError::FailPoint(_))
    ));
    let pending = interrupted.list(None).unwrap().pop().unwrap();
    assert_eq!(pending.ownership_state, Ownership::Pending);
    git(
        &fx.repo,
        &[
            "worktree",
            "remove",
            "--force",
            "--force",
            pending.worktree_path.to_str().unwrap(),
        ],
    );
    drop(interrupted);
    let live = fx.workspace();
    let active = fx.create(&live, "active", "main");
    write(&active.worktree_path, "tracked.txt", "change");
    let updated = commit_all(&active.worktree_path, "active tip");
    let report = live.reconcile().unwrap();
    assert_eq!(report.dropped, [pending.worktree_id]);
    let items = fx.workspace().list(None).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].worktree_id, active.worktree_id);
    assert_eq!(items[0].head.as_deref(), Some(updated.as_str()));
    assert!(live.reconcile().unwrap().dropped.is_empty());
}

#[test]
fn a_legacy_record_without_a_branch_ref_cannot_publish_or_sync_changes() {
    let fx = Fx::new();
    let ws = fx.workspace();
    let rec = fx.create(&ws, "legacy", "main");
    let head = git(&rec.worktree_path, &["rev-parse", "HEAD"]);
    let tree = git(&rec.worktree_path, &["rev-parse", "HEAD^{tree}"]);
    let registry = ws.root().join("registry.json");
    let mut data: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&registry).unwrap()).unwrap();
    data["worktrees"][0]
        .as_object_mut()
        .unwrap()
        .remove("branch");
    data.as_object_mut().unwrap().remove("repo_states");
    std::fs::write(&registry, serde_json::to_vec(&data).unwrap()).unwrap();
    let reopened = fx.workspace();
    for err in [
        reopened
            .sync_branch(&rec.worktree_id, tamma_git::LandsOn::LocalBranch)
            .unwrap_err(),
        reopened
            .materialize_commit(&rec.worktree_id, &head, &tree)
            .unwrap_err(),
    ] {
        assert!(matches!(err, GitError::Conflict(detail) if detail.contains("no managed branch")));
    }
    assert!(
        matches!(reopened.remove_remotely_merged(&rec.worktree_id, &head), Err(GitError::Conflict(detail)) if detail == "Missing run branch")
    );
    assert_eq!(git(&rec.worktree_path, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        reopened.original_checkout(&rec.worktree_id, Some(&fx.base.join("missing-state"))),
        Some(fx.repo.clone())
    );
}

#[test]
fn older_workspaces_without_dependency_state_rebuild_pending_plans_from_the_checkout() {
    use tamma_git::deps::{DepsInstallRun, DepsOutcome, DepsRecheck};
    let fx = Fx::new();
    for direct in [false, true] {
        let ws = fx.workspace();
        let rec = fx.create(&ws, if direct { "direct" } else { "recheck" }, "main");
        write(&rec.worktree_path, "package.json", "{}");
        write(
            &rec.worktree_path,
            "package-lock.json",
            r#"{"lockfileVersion":3,"packages":{}}"#,
        );
        let manifest = ws.root().join("registry.json");
        let mut data: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
        let row = data["worktrees"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|r| r["worktree_id"] == rec.worktree_id)
            .unwrap();
        row.as_object_mut().unwrap().remove("deps");
        std::fs::write(&manifest, serde_json::to_vec(&data).unwrap()).unwrap();
        let reopened = fx.workspace();
        let plan = if direct {
            let DepsInstallRun::PlanChanged(record) = reopened
                .run_deps_install_for_plan(&rec.worktree_id, Some("old-approval"))
                .unwrap()
            else {
                panic!("stale plan executed")
            };
            record
        } else {
            let DepsRecheck::Changed {
                record,
                plan: Some(_),
                ..
            } = reopened.recheck_deps(&rec.worktree_id).unwrap()
            else {
                panic!("missing pending plan")
            };
            record
        };
        assert_eq!(plan.outcome, DepsOutcome::Pending);
        assert_eq!(
            plan.project_root.as_deref(),
            Some(rec.worktree_path.as_path())
        );
        assert_eq!(
            fx.workspace().get(&rec.worktree_id).unwrap().deps,
            Some(plan)
        );
    }
}

#[test]
fn a_managed_branch_that_lost_its_tip_cannot_sync_or_materialize() {
    let fx = Fx::new();
    let ws = fx.workspace();
    let rec = fx.create(&ws, "unborn", "main");
    let head = rec.head.unwrap();
    let tree = git(&rec.worktree_path, &["rev-parse", "HEAD^{tree}"]);
    git(
        &fx.repo,
        &["update-ref", "-d", rec.branch.as_deref().unwrap()],
    );
    for err in [
        ws.sync_branch(&rec.worktree_id, tamma_git::LandsOn::LocalBranch)
            .unwrap_err(),
        ws.materialize_commit(&rec.worktree_id, &head, &tree)
            .unwrap_err(),
    ] {
        assert!(matches!(err, GitError::Conflict(reason) if reason.contains("no HEAD")));
    }
    assert_eq!(git(&rec.worktree_path, &["ls-files"]), "README.md");
}
