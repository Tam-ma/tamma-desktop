use super::*;

fn active(registry: &ActiveTurnRegistry, workflow: &str) -> (Arc<LiveTurn>, TurnExecutionContext) {
    let mut spec: TurnSpec = serde_json::from_value(
        json!({"workflow_id":workflow,"project_id":"project","role":"developer","input":"fixture"}),
    )
    .unwrap();
    spec.mcp_servers.push(
        crate::driver::McpServerSpec::new("tamma", "fixture")
            .env("TAMMA_AGENT_TOKEN", "fixture-only"),
    );
    registry
        .register_with_ask(
            Arc::new(tamma_decide::RulesEngine),
            &spec,
            Some("child"),
            true,
            Duration::from_secs(1),
            None,
            None,
            true,
        )
        .unwrap()
}

#[test]
fn finished_turns_drop_both_credentials_but_keep_workflow_ownership() {
    let registry = ActiveTurnRegistry::new(crate::events::null_sink());
    let (turn, _) = active(&registry, "workflow");
    let id = &turn.turn_id;
    let token = turn.turn_token.as_deref().unwrap();
    let identity = registry.running_identity(id).unwrap();
    assert_eq!(identity.project_id.as_deref(), Some("project"));
    assert_eq!(identity.sub_thread_id.as_deref(), Some("child"));
    assert_eq!(
        registry
            .authenticate_running_turn(id, token)
            .unwrap()
            .workflow_id,
        "workflow"
    );
    assert_eq!(
        registry
            .authenticate_running_agent(id, "fixture-only")
            .unwrap()
            .turn_id,
        *id
    );
    for invalid in ["", "different-fixture"] {
        assert!(registry.authenticate_running_turn(id, invalid).is_none());
        assert!(registry.authenticate_running_agent(id, invalid).is_none());
    }
    ActiveTurnRegistry::finish(&turn, &Ok(json!({"status":"completed"})));
    assert!(registry.running_identity(id).is_none());
    assert!(registry.authenticate_running_turn(id, token).is_none());
    assert!(registry
        .authenticate_running_agent(id, "fixture-only")
        .is_none());
    assert_eq!(registry.workflow_owner(id).as_deref(), Some("workflow"));
    assert_eq!(registry.list()["turns"][0]["status"], "completed");
    let page = registry.events(id, 0, 1, Duration::ZERO).unwrap();
    assert_eq!(page["events"].as_array().unwrap().len(), 1);
    assert_eq!(page["has_more"], true);
    let next = registry
        .events(
            id,
            page["next_after_seq"].as_u64().unwrap(),
            50,
            Duration::ZERO,
        )
        .unwrap();
    assert_eq!(next["has_more"], false);
    assert_eq!(next["result"]["status"], "completed");
    assert_eq!(registry.cancel(id).unwrap()["cancelled"], false);
    assert!(registry.steer(id, "message").is_err());
}

#[test]
fn cancellation_reaches_only_the_matching_live_driver_and_drive() {
    let registry = ActiveTurnRegistry::new(crate::events::null_sink());
    registry.begin_drive("workflow");
    let (first, exec) = active(&registry, "workflow");
    let (_other, sibling) = active(&registry, "other");
    registry.cancel_sub_thread("workflow", "wrong");
    assert!(!exec.cancel.is_cancelled());
    registry.cancel_sub_thread("workflow", "child");
    assert!(exec.cancel.is_cancelled());
    assert!(!sibling.cancel.is_cancelled());
    ActiveTurnRegistry::finish(&first, &Ok(json!({"status":"cancelled"})));
    registry.end_drive("workflow");
    let (_, next) = active(&registry, "workflow");
    assert!(!next.cancel.is_cancelled());
    registry.cancel_workflow("workflow");
    assert!(next.cancel.is_cancelled());
    assert!(!sibling.cancel.is_cancelled());
}

#[test]
fn a_session_approval_cannot_stand_in_for_the_next_commit_review() {
    let registry = ActiveTurnRegistry::new(crate::events::null_sink());
    let (_turn, exec) = active(&registry, "workflow");
    let req: ApprovalRequest = serde_json::from_value(json!({
        "request_id": "fixture", "tool_name": "Bash", "input": {"command": "git commit"}
    }))
    .unwrap();
    assert!(!exec.session_grant_applies(&req));
}

#[test]
fn the_approvals_listener_hears_each_approval_raised_or_resolved_with_the_workflow_id() {
    let registry = ActiveTurnRegistry::new(crate::events::null_sink());
    // Installed after the turn started: it still hears that turn.
    let (turn, _) = active(&registry, "workflow");
    let heard = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = heard.clone();
    registry.set_approvals_listener(Arc::new(move |workflow: &str| {
        sink.lock().unwrap().push(workflow.to_owned());
    }));
    turn.push(json!({"type": "text_delta", "text": "fixture"}));
    turn.push(json!({"type": "approval_requested", "request_id": "r1"}));
    turn.push(json!({"type": "tool_call_started"}));
    turn.push(json!({"type": "approval_resolved", "request_id": "r1"}));
    assert_eq!(*heard.lock().unwrap(), ["workflow", "workflow"]);
}
