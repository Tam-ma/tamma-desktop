use super::*;

#[test]
fn events_without_a_recorded_role_use_the_default_actor_in_the_activity_feed() {
    let (_dir, store) = fixture();
    let cases = [
        (
            "WORKFLOW.RUN.RESUMED",
            json!({"workflow_id":"run-1"}),
            "orchestrator",
            "Run resumed",
        ),
        (
            "SUBTHREAD.STATUS.CHANGED",
            json!({"subthread_id":"child-1","status":"waiting"}),
            "agent",
            "Agent is waiting",
        ),
        (
            "PR.MERGE.SETTLED",
            json!({"merged":true}),
            "forge",
            "Pull request merged",
        ),
        (
            "BRANCH_STACK.MERGE.PROGRESSED",
            json!({}),
            "forge",
            "Branch stack merge progressed",
        ),
    ];
    let events = cases
        .iter()
        .map(|(ty, p, _, _)| {
            let mut p = p.clone();
            p["project_id"] = json!("actor-fixture");
            stored(ty, p)
        })
        .collect();
    append(&store, events);
    let page = call(
        &store,
        "activity.list",
        Some(json!({"project_id":"actor-fixture"})),
    )
    .unwrap();
    let rows = page["items"].as_array().unwrap();
    assert_eq!(rows.len(), cases.len());
    for (row, (_, _, actor, title)) in rows.iter().rev().zip(cases) {
        assert_eq!(row["agent_id"], actor);
        assert_eq!(row["title"], title);
    }
}

#[test]
fn activity_read_recovers_after_the_event_table_is_available_again() {
    let (_dir, store) = fixture();
    append(
        &store,
        vec![case(
            "DECISION.AUDIT.MADE",
            json!({"auditId":"decision-17","choice":"reject"}),
        )],
    );
    let db = rusqlite::Connection::open(store.db_path()).unwrap();
    db.execute_batch("ALTER TABLE dcb_events RENAME TO temporarily_unavailable")
        .unwrap();
    let read = || call(&store, "activity.list", Some(json!({"project_id":"p1"})));
    assert_eq!(read().unwrap_err().kind(), Some(ErrorCode::Internal));
    db.execute_batch("ALTER TABLE temporarily_unavailable RENAME TO dcb_events")
        .unwrap();
    let page = read().unwrap();
    assert_eq!(page["items"][0]["decision"]["id"], "decision-17");
    assert_eq!(page["items"][0]["decision"]["choice"], "Deny");
}

#[test]
fn a_reader_recovers_the_committed_decision_after_a_projection_worker_panics() {
    let (_dir, store) = fixture();
    append(
        &store,
        vec![case(
            "DECISION.AUDIT.MADE",
            json!({"auditId":"decision-17","choice":"accept"}),
        )],
    );
    // The projection registry is process-wide, so poison it only in an isolated test process.
    if !crate::test_support::isolated(|_| {}) {
        return;
    }
    crate::test_support::poison(registry());
    let projection = projection_for(&store);
    crate::test_support::poison(&projection.state);
    let page = call(
        &store,
        "activity.replay",
        Some(json!({"project_id":"p1","run_id":"r1"})),
    )
    .unwrap();
    assert_eq!(page["steps"][0]["decision"]["id"], "decision-17");
    assert_eq!(page["steps"][0]["decision"]["choice"], "Accept");
}

#[test]
fn an_overflowed_project_index_keeps_projects_beyond_its_global_cap() {
    let mut history = HistoryIndex::default();
    for n in 0..=MAX_KNOWN_PROJECTS {
        history.note_item(&format!("project-{n}"), None);
        history.after_event(
            Seq::new((n + 1) as u64).unwrap(),
            &ProjectionContext::default(),
        );
    }
    let overflow = format!("project-{MAX_KNOWN_PROJECTS}");
    assert!(!history.known.contains(&overflow));
    assert!(history.may_have(&overflow));
    // Once a segment has also overflowed, an unknown project needs a real history scan.
    assert!(history.may_have("unseen"));
}
