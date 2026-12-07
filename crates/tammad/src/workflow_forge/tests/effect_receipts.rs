use super::*;

#[test]
fn incomplete_effect_requests_return_failures_without_creating_a_pull_request() {
    let f = setup_pr_mode();
    let request = EffectRequest {
        repo_path: Some(f.repo.clone()),
        project_id: "proj-1".into(),
        base_branch: Some("refs/heads/main".into()),
        worktree_id: Some(f.wt_id.clone()),
        effect_key: "wf-pr-1:pr:g1".into(),
        action_key: "effect:forge.pr.create".into(),
        workflow_id: "wf-pr-1".into(),
        branch: Some(f.branch.clone()),
        head: Some(f.head_oid.clone()),
        title: "Review the fixture".into(),
        previous: None,
        merge_allowed: false,
    };
    let detached =
        f.ws.create(&CreateRequest {
            repo_path: f.repo.clone(),
            workflow_id: "detached-run".into(),
            base_ref: "refs/heads/main".into(),
            mode: CheckoutMode::Detached,
            start_from_origin: false,
        })
        .unwrap();
    let detached_request = EffectRequest {
        workflow_id: detached.workflow_id,
        worktree_id: Some(detached.worktree_id),
        ..request.clone()
    };
    assert_eq!(
        f.forge.perform(&detached_request).unwrap_err().message,
        "worktree has no branch"
    );
    let no_project = EffectRequest {
        repo_path: None,
        ..request.clone()
    };
    assert_eq!(
        f.forge.skip(&no_project).unwrap_err().message,
        "missing project folder"
    );
    for (invalid, message) in [
        (no_project, "missing project folder"),
        (
            EffectRequest {
                action_key: "effect:forge.pr.merge".into(),
                previous: Some(json!({"mode":"github"})),
                ..request.clone()
            },
            "missing pull request number to merge",
        ),
        (
            EffectRequest {
                worktree_id: None,
                ..request.clone()
            },
            "missing implementation worktree",
        ),
        (
            EffectRequest {
                workflow_id: "other".into(),
                ..request.clone()
            },
            "worktree does not belong to this project and workflow",
        ),
        (
            EffectRequest {
                base_branch: Some("HEAD".into()),
                ..request.clone()
            },
            "local integration requires a named base branch",
        ),
        (
            EffectRequest {
                head: None,
                ..request.clone()
            },
            "missing reviewed commit",
        ),
    ] {
        let err = f.forge.perform(&invalid).unwrap_err();
        assert_eq!(err.message, message);
        assert!(!err.retryable);
    }
    let skipped = EffectRequest {
        previous: Some(json!({"reason":"skipped — no remote"})),
        ..request.clone()
    };
    assert_eq!(
        f.forge.skip(&skipped).unwrap().unwrap()["skipped"],
        request.action_key
    );
    let local = EffectRequest {
        previous: Some(json!({"mode":"local"})),
        ..request.clone()
    };
    assert_eq!(
        f.forge.perform(&local).unwrap()["reason"],
        "push was local only"
    );
    assert!(f.forge.reconcile(&request.effect_key).is_none());
    assert!(f.fake.gh_pr("acme/app", 1).is_none());
    assert_eq!(
        f.ws.git().head(&f.repo).unwrap().as_deref(),
        Some(f.base_oid.as_str())
    );
}

#[test]
fn a_settled_merge_returns_the_forge_record_for_the_next_workflow_stage() {
    let f = setup_pr_mode();
    let create = EffectRequest {
        repo_path: Some(f.repo.clone()),
        project_id: "proj-1".into(),
        base_branch: Some("refs/heads/main".into()),
        worktree_id: Some(f.wt_id.clone()),
        effect_key: "wf-pr-1:pr:g1".into(),
        action_key: "effect:forge.pr.create".into(),
        workflow_id: "wf-pr-1".into(),
        branch: Some(f.branch.clone()),
        head: Some(f.head_oid.clone()),
        title: "Review the fixture".into(),
        previous: None,
        merge_allowed: false,
    };
    let pr = f.forge.perform(&create).unwrap();
    let number = pr["pr"]["number"].as_u64().unwrap();
    let merged = f
        .forge
        .perform(&EffectRequest {
            action_key: "effect:forge.pr.merge".into(),
            effect_key: "wf-pr-1:merge:g1".into(),
            previous: Some(pr),
            ..create
        })
        .unwrap();
    assert!(f.fake.gh_pr("acme/app", number).unwrap().merged);
    assert_eq!(merged["pr_number"], number);
    assert_eq!(
        merged["pr"]["number"], number,
        "the merge receipt lost the provider's PR record: {merged}"
    );
    assert_eq!(merged["pr"]["merged"], true);
}

#[test]
fn a_merge_settles_when_the_forge_cannot_reread_the_merged_pull_request() {
    let f = setup_pr_mode();
    let create = EffectRequest {
        repo_path: Some(f.repo.clone()),
        project_id: "proj-1".into(),
        base_branch: Some("refs/heads/main".into()),
        worktree_id: Some(f.wt_id.clone()),
        effect_key: "wf-pr-1:pr:g1".into(),
        action_key: "effect:forge.pr.create".into(),
        workflow_id: "wf-pr-1".into(),
        branch: Some(f.branch.clone()),
        head: Some(f.head_oid.clone()),
        title: "Review the fixture".into(),
        previous: None,
        merge_allowed: false,
    };
    let pr = f.forge.perform(&create).unwrap();
    let number = pr["pr"]["number"].as_u64().unwrap();
    f.pr_reads_fail_after_merge
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let merged = f
        .forge
        .perform(&EffectRequest {
            action_key: "effect:forge.pr.merge".into(),
            effect_key: "wf-pr-1:merge:g1".into(),
            previous: Some(pr),
            ..create
        })
        .unwrap();
    // The merge itself went through; only the follow-up read failed. The receipt keeps the
    // merge result and carries the merge answer's (absent) PR record instead of failing.
    assert!(f.fake.gh_pr("acme/app", number).unwrap().merged);
    assert_eq!(merged["pr_number"], number);
    assert_eq!(merged["merged"], true);
    assert!(merged["merge_sha"].is_string(), "{merged}");
    assert!(merged["pr"].is_null(), "{merged}");
}

#[test]
fn an_unborn_run_branch_cannot_publish_a_checkpoint_as_a_merge() {
    let f = setup_pr_mode();
    let git = f.ws.git();
    let wt = f.ws.active_path(&f.wt_id).unwrap();
    // Model a removed local branch ref. The worktree still points to its original name
    // and has the complete tracked files and index; the base branch remains intact.
    git.cmd(&wt)
        .args(["update-ref", "-d", &f.branch, &f.head_oid])
        .run()
        .unwrap();
    assert!(git.head(&wt).unwrap().is_none());
    let checkpoint = f.ws.checkpoint_begin(&f.wt_id, "run", "turn").unwrap();
    let snap =
        f.ws.checkpoint_end(&checkpoint.checkpoint_id)
            .unwrap()
            .after
            .unwrap();
    assert!(snap.head.is_none());
    let error = f
        .forge
        .perform(&EffectRequest {
            repo_path: Some(f.repo.clone()),
            project_id: "proj-1".into(),
            base_branch: Some("refs/heads/main".into()),
            worktree_id: Some(f.wt_id.clone()),
            effect_key: "wf-pr-1:merge:g1".into(),
            action_key: "effect:forge.pr.merge".into(),
            workflow_id: "wf-pr-1".into(),
            branch: Some(f.branch.clone()),
            head: Some(f.head_oid.clone()),
            title: "Review notes".into(),
            previous: None,
            merge_allowed: true,
        })
        .unwrap_err();
    assert_eq!(error.message, "Missing worktree HEAD");
    assert_eq!(git.head(&f.repo).unwrap(), Some(f.base_oid));
}
