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
