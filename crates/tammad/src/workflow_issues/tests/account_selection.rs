use super::*;

#[test]
fn tracker_selection_follows_the_bound_project_after_connect_and_disconnect() {
    let f = fx();
    f.fake.linear_seed_demo();
    f.fake.linear_rename_issue("lin-issue-2", "Invoice fixture");
    let issue = IssueRef::parse("ENG-2").unwrap();
    let other = IssueContext {
        project_id: "unbound".into(),
        repo_path: None,
        tracked_repos: vec![],
    };
    assert!(f.issues.has_github_origin(&f.ctx));
    assert!(!f.issues.has_github_origin(&other));
    f.svc.call("connector.account.bind", "test", json!({
        "account_id":"linear-example", "kind":"linear", "credential":{"secret":"tok-lin-1"}, "scopes":["read"],
        "bindings":[{"project_id":"p1","purpose":"linear"}],
    })).unwrap();
    for tracker in [Tracker::Github, Tracker::Linear, Tracker::Local] {
        let active = match tracker {
            Tracker::Github | Tracker::Linear => true,
            Tracker::Local => false,
        };
        assert_eq!(f.issues.has_account(&f.ctx, tracker), active);
        assert_eq!(f.issues.serves(&f.ctx, tracker), active);
    }
    let selected = f.issues.selector(&f.ctx, &issue).unwrap();
    assert_eq!(
        selected,
        json!({"account_id":"linear-example","key":"ENG-2"})
    );
    f.svc
        .call(
            "connector.sync.run",
            "test",
            json!({"account_id":"linear-example","resource":"linear","streams":["issues"]}),
        )
        .unwrap();
    let read = f.issues.read(&f.ctx, &issue).unwrap();
    assert_eq!(read.title, "Invoice fixture");
    // Imported caches may contain structured labels; a broken read must not be treated as an empty result.
    let db =
        rusqlite::Connection::open(f._dir.path().join("connectors/connectors.sqlite")).unwrap();
    let query = AlertQuery {
        source: AlertSource::Issues,
        labels: vec![],
        state: Some("all".into()),
        repo: None,
        tracker: Some(Tracker::Linear),
    };
    assert_eq!(db.execute("UPDATE cached_tracker_entities SET fields=json_set(fields,'$.labels',json_array(json_object('name','invoice'))) WHERE account_id='linear-example' AND key='ENG-2'", []).unwrap(),1);
    assert!(f
        .issues
        .read(&f.ctx, &issue)
        .unwrap_err()
        .message
        .contains("could not read"));
    assert!(f
        .issues
        .search(&f.ctx, &query)
        .unwrap_err()
        .message
        .contains("could not read"));
    db.execute("UPDATE cached_tracker_entities SET fields=json_set(fields,'$.labels',json_array('invoice')) WHERE account_id='linear-example' AND key='ENG-2'", []).unwrap();
    assert_eq!(f.issues.read(&f.ctx, &issue).unwrap().labels, ["invoice"]);
    assert!(f
        .issues
        .search(&f.ctx, &query)
        .unwrap()
        .iter()
        .any(|entry| entry.key == "ENG-2" && entry.labels == ["invoice"]));
    assert!(!f.issues.serves(&other, Tracker::Linear));
    assert!(f.issues.read(&other, &issue).is_err());
    f.svc
        .call(
            "connector.account.remove",
            "test",
            json!({"account_id":"linear-example"}),
        )
        .unwrap();
    assert!(!f.issues.has_account(&f.ctx, Tracker::Linear));
    assert!(!f.issues.serves(&f.ctx, Tracker::Linear));
    assert!(f
        .issues
        .read(&f.ctx, &issue)
        .unwrap_err()
        .message
        .contains("Choose a Linear account"));
}

#[test]
fn a_stopped_connector_returns_an_actionable_error_to_the_workflow() {
    let f = fx();
    let issue = IssueRef::parse("#7").unwrap();
    drop(f.svc);
    let err = f.issues.read(&f.ctx, &issue).unwrap_err();
    assert_eq!(err.reason.as_deref(), Some("invalid"));
    assert!(err.message.contains("Connect GitHub or Linear"));
    assert!(!err.retryable);
    assert!(!f.issues.has_account(&f.ctx, Tracker::Github));
}

#[test]
fn an_unmounted_repository_blocks_lookup_before_contacting_the_issue_tracker() {
    let fixture = fx();
    let missing = fixture._dir.path().join("not-mounted");
    let error = fixture.issues.project_repo(Some(&missing)).unwrap_err();
    assert!(
        error
            .message
            .contains("Could not tell which GitHub repository"),
        "{error:?}"
    );
    assert_eq!(
        fixture
            .issues
            .project_repo(fixture.ctx.repo_path.as_deref())
            .unwrap(),
        "acme/app"
    );
}
