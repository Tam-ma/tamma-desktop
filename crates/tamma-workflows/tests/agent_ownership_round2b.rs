//! An unbound agent cannot enqueue work or read another turn's reply.
#![allow(clippy::disallowed_types)]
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
                    // The delivering flush keeps reading the outbox after this returns. The
                    // pause lets the test emit its next marker meanwhile, as a slow machine can.
                    std::thread::sleep(Duration::from_millis(200));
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
        // A flush keeps draining after it delivers a marker, so the next marker is emitted
        // only once that flush is done (`flush` waits for it): then only the worker's flush,
        // after it commits the next approval, can deliver it.
        for _ in 0..2 {
            wf.flush();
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

#[test]
fn a_help_request_past_the_last_stage_is_refused_and_a_restored_card_declines_an_incomplete_replay()
{
    let h = common::Harness::new();
    let wf = h.open();
    wf.set_kicker(std::sync::Arc::new(|_| {}));
    let run = wf
        .workflow_start(
            json!({"definition_id":"adl.plan","project_id":"shop","wait":false}),
            "local:test",
        )
        .unwrap();
    let id = run["workflow_id"].as_str().unwrap();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute(
        "UPDATE workflows SET stage_index=json_array_length(graph) WHERE workflow_id=?1",
        [id],
    )
    .unwrap();
    let session = AgentSession {
        turn_id: "invoice-turn".into(),
        workflow_id: id.into(),
        project_id: Some("shop".into()),
        role: None,
        thread_id: None,
    };
    let req = json!({"kind":"help","turn_id":session.turn_id,"request_id":"currency","question":"Which currency should appear on the invoice?","needs_user_intent":true});
    let args = json!({"turn_id":session.turn_id,"request_id":"currency"});
    // Past the last stage there is no stage action to bound the request: policy refuses it
    // before anything is recorded, so the same request can be made once the run is back on a stage.
    let refused = wf
        .orc_agent_request(req.clone(), "agent:local", &session)
        .unwrap_err();
    assert_eq!(refused.code, tamma_core::ErrorCode::InvalidParams);
    assert!(refused.message.contains("policy denies"), "{refused:?}");
    let recorded: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM orc_messages WHERE kind='help.request' AND work_id=?1",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(recorded, 0);
    db.execute(
        "UPDATE workflows SET stage_index=0 WHERE workflow_id=?1",
        [id],
    )
    .unwrap();
    let first = wf
        .orc_agent_request(req.clone(), "agent:local", &session)
        .unwrap();
    assert_eq!(first["state"], "needs_you", "{first}");
    let pending = common::pending_task(&wf, id);
    assert_eq!(pending["title"], "An agent needs your help");
    let again = h.open().orc_agent_reply(args.clone(), &session).unwrap();
    assert_eq!(again["state"], "needs_you");
    // Older journals may retain the request and card after losing the route payload.
    db.execute(
        "DELETE FROM orc_messages WHERE kind='help.route' AND work_id=?1",
        [id],
    )
    .unwrap();
    let lost = h.open().orc_agent_reply(args, &session).unwrap_err();
    assert_eq!(lost.code, tamma_core::ErrorCode::NotFound);
    let replay = wf
        .orc_agent_request(req, "agent:local", &session)
        .unwrap_err();
    assert_eq!(replay.code, tamma_core::ErrorCode::Conflict);
    assert!(replay.message.contains("already recorded"));
    assert_eq!(common::pending_task(&wf, id)["task_id"], pending["task_id"]);
}

#[test]
fn older_plain_text_chat_rows_are_still_readable_in_the_project_history() {
    let h = common::Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute("INSERT INTO orc_messages(message_id,channel,direction,project_id,kind,body,state,created_at)
        VALUES('invoice-note','chat','outbound','shop','reply','Use the billing currency.','recorded','yesterday')",[]).unwrap();
    let caller = tamma_workflows::tools::ToolCaller::Tamma {
        project_id: "shop".into(),
        orc_id: "billing".into(),
    };
    let page = h
        .open()
        .builtin_tool_call(&caller, "chat.history", json!({"limit":1}))
        .unwrap();
    let item = &page["result"]["messages"][0];
    assert_eq!(item["message_id"], "invoice-note");
    assert_eq!(item["text"], "Use the billing currency.");
}

#[test]
fn chat_and_steering_without_a_project_use_the_default_project_and_no_hub_lists_no_accounts() {
    use tamma_workflows::ports::{ChatReply, ToolCall};
    let h = common::Harness::new();
    let wf = h.open();
    h.chat.push(ChatReply {
        models: Default::default(),
        text: "No provider accounts are connected.".into(),
        tool_calls: vec![ToolCall {
            tool: "provider.accounts".into(),
            args: json!({}),
        }],
        provider_instance_id: Some("scripted".into()),
        output_tokens: 3,
    });
    let chat = wf
        .orc_project_chat(
            json!({"text":"Which accounts can draft invoices?"}),
            "local:test",
            None,
        )
        .unwrap();
    let turn = chat.get("turn").unwrap_or(&chat);
    assert_eq!(turn["tool_results"][0]["status"], "completed", "{chat}");
    assert_eq!(
        turn["tool_results"][0]["result"],
        json!({"accounts": []}),
        "{chat}"
    );
    assert_eq!(turn["orc"]["project_id"], "default", "{chat}");
    wf.orc_steer_mirror(
        json!({"sub_thread_id":"invoice-run:implement","text":"Keep amounts in cents."}),
    )
    .unwrap();
    let steer = h.events_of("SUBTHREAD.STEER.SUBMITTED");
    assert_eq!(steer.len(), 1);
    assert_eq!(steer[0]["projectId"], "default");
    assert_eq!(steer[0]["text"], "Keep amounts in cents.");
}
