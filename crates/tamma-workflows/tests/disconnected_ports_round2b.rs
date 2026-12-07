//! The results clients consume when a local runtime has no connected service.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use common::Harness;
use serde_json::json;
use std::sync::Arc;
use tamma_workflows::engine::{definition, StageDef};
use tamma_workflows::ports::{Forge, LocalChat, NoForge};

#[test]
fn offline_chat_records_the_answer_once_and_never_reports_provider_usage() {
    let h = Harness::new();
    let mut cfg = h.config();
    cfg.ports.chat = Arc::new(LocalChat);
    let wf = common::open_after_tutorial(cfg, tamma_workflows::null_sink()).unwrap();
    let message = "é".repeat(90);
    let p = json!({"project_id":"shop","text":message,"command_id":"offline-message"});
    let reply = wf.orc_chat(p.clone(), "local:test").unwrap();
    let text = reply["reply"].as_str().unwrap();
    assert!(text.contains("No provider account is configured"));
    assert!(text.contains(&"é".repeat(80)));
    assert!(!text.contains(&"é".repeat(81)));
    assert_eq!(reply["tool_results"], json!([]));
    assert_eq!(
        h.open().orc_chat(p, "local:test").unwrap()["reply_id"],
        reply["reply_id"]
    );
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let stored: String = db
        .query_row(
            "SELECT json_extract(body,'$.text') FROM orc_messages WHERE message_id=?1",
            [reply["reply_id"].as_str().unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stored, text);
    assert_eq!(reply["orc"]["tokens"], 0);
}

#[test]
fn each_remote_delivery_stage_without_a_forge_fails_with_no_reconcilable_receipt() {
    let mut checked = Vec::new();
    for stage in definition("adl.issue-to-pr").unwrap().stages {
        if let StageDef::Effect {
            stage_id,
            action_key,
        } = stage
        {
            let request=serde_json::from_value(json!({"effect_key":format!("invoice:{stage_id}:1"),"action_key":action_key,
                "workflow_id":"invoice","branch":"invoice-work","head":"abc","title":"Invoice export"})).unwrap();
            let failure = NoForge.perform(&request).unwrap_err();
            assert!(failure.message.contains(&action_key));
            assert!(!failure.retryable);
            assert!(!failure.outcome_unknown);
            assert!(NoForge.reconcile(&request.effect_key).is_none());
            checked.push(stage_id);
        }
    }
    assert!(!checked.is_empty());
}

#[test]
fn a_local_only_peer_never_queues_or_acknowledges_a_remote_delivery() {
    use tamma_workflows::orc::peer::{
        LocalOnlyPeerTransport, PeerEnvelope, PeerTransport, RemoteDelivery,
    };
    let h = Harness::new();
    let wf = h.open();
    let transport = Arc::new(LocalOnlyPeerTransport::with_name("Fixture workstation"));
    wf.set_peer_transport(transport.clone());
    let request = json!({"message_id":"invoice-peer","from_project_id":"shop","to_project_id":"billing",
        "to_device_id":"billing-device","text":"Check the export."});
    let err = wf.orc_peer_send(request.clone(), "local:test").unwrap_err();
    assert_eq!(err.stable_code(), Some("PEER.TRANSPORT_UNAVAILABLE"));
    let envelope:PeerEnvelope=serde_json::from_value(json!({
        "message_id":"invoice-peer","from_project_id":"shop","from_computer":"Fixture workstation","from_orc_id":"orc-shop",
        "to_project_id":"billing","to_device_id":"billing-device","text":"Check the export.","metadata":{},"created_at":"2026-01-01","expires_at_ms":60000,"wake":false
    })).unwrap();
    assert_eq!(
        transport.send_request(&envelope),
        RemoteDelivery::Refused {
            code: "PEER.TRANSPORT_UNAVAILABLE".into(),
            reason: err.message
        }
    );
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM orc_messages WHERE channel='peer'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
}
