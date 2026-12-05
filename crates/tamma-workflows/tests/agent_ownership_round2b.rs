//! An unbound agent cannot enqueue work or read another turn's reply.
#![allow(clippy::unwrap_used)]
mod common;
use serde_json::json;
use tamma_workflows::orc::agent::AgentSession;

#[test]
fn agent_request_and_reply_require_the_project_and_turn_recorded_in_the_session() {
    let h = common::Harness::new();
    let wf = h.open();
    let mut session = AgentSession::from(tamma_providers::turns::TurnIdentity {
        turn_id: "invoice-turn".into(),
        workflow_id: "external-run".into(),
        project_id: None,
        role: None,
        sub_thread_id: Some("invoice-thread".into()),
        agent_token_hash: None,
    });
    let request = json!({"kind":"help","request_id":"lookup","turn_id":session.turn_id,"project_id":"other","question":"Which currency?"});
    let reply = json!({"request_id":"lookup","turn_id":session.turn_id});
    let no_owner = wf
        .orc_agent_request(request.clone(), "agent:local", &session)
        .unwrap_err();
    assert!(
        no_owner.message.contains("not bound to a project"),
        "{no_owner}"
    );
    assert_eq!(
        wf.orc_agent_reply(reply.clone(), &session)
            .unwrap_err()
            .code,
        tamma_core::ErrorCode::NotFound
    );
    session.project_id = Some("invoices".into());
    assert!(wf
        .orc_agent_request(request, "agent:local", &session)
        .unwrap_err()
        .message
        .contains("does not match"));
    let mut wrong = reply;
    wrong["workflow_id"] = json!("unrelated");
    assert!(wf
        .orc_agent_reply(wrong, &session)
        .unwrap_err()
        .message
        .contains("own turn"));
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM orc_messages WHERE channel='agent'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(h.open().task_inbox(json!({})).unwrap()["tasks"], json!([]));
}

#[test]
fn approvals_for_standalone_turns_reach_the_recorded_project_or_the_default_inbox() {
    use tamma_workflows::decision::{AuditEvent, ChoiceId, DecisionKind, DecisionOutcome};
    let h = common::Harness::new();
    use std::sync::{mpsc, Arc};
    use std::time::Duration;
    use tamma_providers::turns::AgentChannel;
    use tamma_workflows::orc::agent::AgentChannelBridge;
    let (committed, delivered) = mpsc::channel();
    let wf = Arc::new(
        common::open_after_tutorial(
            h.config(),
            Arc::new(move |e| {
                if e.event_type == "AUDIT.CHECKPOINT.READY" {
                    let _ = committed.send(e.payload["turn"].clone());
                }
                Ok(())
            }),
        )
        .unwrap(),
    );
    let bridge = AgentChannelBridge::start(&wf);
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    for (project, destination, turn) in [("shop", "shop", "turn-a"), ("", "default", "turn-b")] {
        let audit = AuditEvent::human_resolution(
            project,
            "standalone",
            DecisionKind::ToolApproval,
            "tool:file_write",
            "Edit file",
            75,
            75,
            DecisionOutcome::Proceed,
            ChoiceId::allow_once(),
        );
        let rec = tamma_providers::turns::AgentToolApproval {
            project_id: project.into(),
            workflow_id: "standalone".into(),
            turn_id: turn.into(),
            request_id: Some("request".into()),
            sub_thread_id: None,
            role: Some("implementer".into()),
            audit,
        };
        // The recording worker flushes the outbox after committing its approval. Each
        // marker lets us inspect the inbox after that exact delivery, including redelivery.
        for _ in 0..2 {
            tamma_workflows::events::ev("AUDIT.CHECKPOINT.READY", json!({"turn":turn}))
                .emit(&db)
                .unwrap();
            bridge.tool_approval(rec.clone());
            assert_eq!(
                delivered.recv_timeout(Duration::from_secs(10)).unwrap(),
                turn
            );
        }
        let (count, project, actor): (i64, String, String) = db.query_row(
            "SELECT count(*), project_id, json_extract(body,'$.decided_by') FROM orc_messages
             WHERE channel='agent' AND kind='tool_approval.answered' AND json_extract(body,'$.turn_id')=?1",
            [turn], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert_eq!(
            (count, project.as_str(), actor.as_str()),
            (1, destination, "user")
        );
    }
}
