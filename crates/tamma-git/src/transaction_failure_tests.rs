//! Fail the last manifest transaction, after the Git operation completed.
#![allow(clippy::unwrap_used)]
use super::*;
use std::path::Path;

pub(super) fn fixture(dir: &Path) -> (Workspace, CreateRequest) {
    let repo = dir.join("repo");
    std::fs::create_dir(&repo).unwrap();
    let ws = Workspace::open(WorkspaceConfig::new(dir.join("state"))).unwrap();
    for args in [
        &["init", "--template=", "-b", "main"][..],
        &["config", "user.name", "Fixture"],
        &["config", "user.email", "test@example.invalid"],
        &["config", "commit.gpgsign", "false"],
        &["commit", "--allow-empty", "-m", "start"],
    ] {
        ws.git().cmd(&repo).args(args).run().unwrap();
    }
    (
        ws,
        CreateRequest {
            repo_path: repo,
            workflow_id: "unit".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        },
    )
}

#[test]
fn lost_intent_is_reported_and_the_durable_pending_row_can_be_reconciled() {
    let dir = tempfile::tempdir().unwrap();
    let (mut ws, req) = fixture(dir.path());
    ws.before_transaction = Some(|m| m.worktrees.clear());
    assert!(
        matches!(ws.create(&req), Err(GitError::Registry(reason)) if reason.contains("intent row vanished"))
    );
    let reopened = Workspace::open(ws.config().clone()).unwrap();
    let items = reopened.list(None).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].ownership_state, Ownership::Pending);
    assert_eq!(
        reopened.reconcile().unwrap().promoted,
        [items[0].worktree_id.clone()]
    );
}

#[test]
fn checkpoint_writes_report_the_missing_row_and_preserve_the_open_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let (mut ws, req) = fixture(dir.path());
    let rec = ws.create(&req).unwrap();
    let cp = ws
        .checkpoint_begin(&rec.worktree_id, "run", "turn")
        .unwrap();
    ws.before_transaction = Some(|m| m.checkpoints.clear());
    for err in [
        ws.checkpoint_end(&cp.checkpoint_id).unwrap_err(),
        ws.integrate(&cp.checkpoint_id, "main", IntegrationMode::FastForward)
            .unwrap_err(),
        ws.pin_reviewed(&cp, rec.head.as_deref().unwrap())
            .unwrap_err(),
    ] {
        assert!(matches!(err, GitError::NotFound(id) if id.contains(&cp.checkpoint_id)));
    }
    let stored = Workspace::open(ws.config().clone())
        .unwrap()
        .checkpoint(&cp.checkpoint_id)
        .unwrap();
    assert!(
        stored.after.is_none() && stored.boundaries.is_empty() && stored.reviewed_commit.is_none()
    );
}

#[test]
fn failed_sync_publication_keeps_the_persisted_head_and_generation() {
    let dir = tempfile::tempdir().unwrap();
    let (mut ws, req) = fixture(dir.path());
    let rec = ws.create(&req).unwrap();
    ws.git()
        .cmd(&req.repo_path)
        .args(["commit", "--allow-empty", "-m", "advance"])
        .run()
        .unwrap();
    // The transaction after the merge: the one before it recorded the base.
    ws.before_transaction = Some(|m| {
        if m.worktrees.iter().any(|w| !w.synced_base_oids.is_empty()) {
            m.worktrees.clear();
        }
    });
    assert!(
        matches!(ws.sync_branch(&rec.worktree_id, crate::LandsOn::LocalBranch), Err(GitError::NotFound(id)) if id.contains(&rec.worktree_id))
    );
    let reopened = Workspace::open(ws.config().clone()).unwrap();
    assert_eq!(
        reopened.get(&rec.worktree_id).unwrap().generation,
        rec.generation
    );
    assert_eq!(reopened.get(&rec.worktree_id).unwrap().head, rec.head);
    reopened.reconcile().unwrap();
    assert_eq!(
        reopened.get(&rec.worktree_id).unwrap().head,
        ws.git().head(&req.repo_path).unwrap()
    );
    let merged = reopened.get(&rec.worktree_id).unwrap();
    assert_eq!(
        Some(reopened.effective_base(&merged).unwrap()),
        ws.git().head(&req.repo_path).unwrap(),
        "the merged base is known although the sync never finished"
    );
}

#[test]
fn a_sync_whose_base_cannot_be_recorded_merges_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (mut ws, req) = fixture(dir.path());
    let rec = ws.create(&req).unwrap();
    ws.git()
        .cmd(&req.repo_path)
        .args(["commit", "--allow-empty", "-m", "advance"])
        .run()
        .unwrap();
    ws.before_transaction = Some(|m| m.worktrees.clear());
    assert!(matches!(
        ws.sync_branch(&rec.worktree_id, crate::LandsOn::LocalBranch),
        Err(GitError::NotFound(_))
    ));
    assert_eq!(ws.git().head(&rec.worktree_path).unwrap(), rec.head);
}

#[test]
fn merge_back_requires_the_recorded_child_ref_to_be_a_branch() {
    let dir = tempfile::tempdir().unwrap();
    let (ws, req) = fixture(dir.path());
    let rec = ws.create(&req).unwrap();
    let other = "refs/fixture/child";
    for args in [
        vec!["update-ref", other, "HEAD"],
        vec!["symbolic-ref", "HEAD", other],
    ] {
        ws.git().cmd(&rec.worktree_path).args(args).run().unwrap();
    }
    ws.mutate(|m| {
        m.worktrees[0].branch = Some(other.into());
        Ok(())
    })
    .unwrap();
    let err = ws
        .merge_back(&rec.worktree_id, &req.repo_path, Some("refs/heads/main"))
        .unwrap_err();
    assert!(matches!(err, GitError::Conflict(msg) if msg.contains("no branch")));
    assert_eq!(ws.git().head(&req.repo_path).unwrap(), rec.head);
}
