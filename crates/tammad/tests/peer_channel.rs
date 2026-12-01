//! End-to-end daemon JSON-RPC test for the project peer channel:
//! `orc.peer.send` -> governance asks -> Desktop session `task.respond` approves ->
//! `orc.peer.reply` -> `orc.peer.status` and metadata-only DCB events in `tamma-store`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{client, Home};
use serde_json::json;
use tamma_core::EventFilter;

#[tokio::test]
async fn peer_send_asks_for_desktop_approval_and_completes_round_trip_with_metadata_only_events() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut desktop = client(&daemon).await;

    // At default dial (75), `agent-action:peer.message` asks the user.
    let pending = desktop
        .call(
            "orc.peer.send",
            json!({
                "message_id": "daemon-pm-1",
                "from_project_id": "proj-alpha",
                "to_project_id": "proj-beta",
                "text": "Can proj-beta bump the shared schema? CANARY_BODY_SECRET",
                "metadata": {"topic": "schema"},
            }),
        )
        .await
        .unwrap();
    assert_eq!(pending["state"], "needs_you", "{pending}");
    let task_id = pending["task_id"].as_str().unwrap().to_owned();

    // Approve via Desktop capability session (`task.respond`).
    let inbox = desktop.call("task.inbox", json!({})).await.unwrap();
    let task = inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"] == task_id)
        .unwrap();
    let approved = desktop
        .call(
            "task.respond",
            json!({
                "task_id": task_id,
                "expected_revision": task["revision"],
                "response": "accept",
                "command_id": uuid::Uuid::now_v7().to_string(),
            }),
        )
        .await
        .unwrap();
    assert_eq!(approved["peer"]["state"], "acked", "{approved}");

    // Target project replies, sender sees the reply via `orc.peer.status`.
    let replied = desktop
        .call(
            "orc.peer.reply",
            json!({
                "project_id": "proj-beta",
                "message_id": "daemon-pm-1",
                "text": "Schema v2 is ready.",
                "metadata": {"version": 2},
            }),
        )
        .await
        .unwrap();
    assert_eq!(replied["state"], "replied", "{replied}");

    let status = desktop
        .call(
            "orc.peer.status",
            json!({
                "project_id": "proj-alpha",
                "message_id": "daemon-pm-1",
            }),
        )
        .await
        .unwrap();
    assert_eq!(status["state"], "replied", "{status}");
    assert_eq!(status["reply"], "Schema v2 is ready.");

    // Verify metadata-only events in the DCB event store contain no message body text.
    let replayed = desktop
        .call(
            "events.replay",
            json!({"after_seq": 0, "filter": EventFilter::default(), "limit": 200}),
        )
        .await
        .unwrap();
    let serialized = replayed.to_string();
    assert!(
        !serialized.contains("CANARY_BODY_SECRET"),
        "DCB events must never contain peer message body text"
    );
    let types: Vec<&str> = replayed["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["type"].as_str())
        .collect();
    assert!(types.contains(&"ORC.PEER.SENT"), "{types:?}");
    assert!(types.contains(&"ORC.PEER.RECEIVED"), "{types:?}");
    assert!(types.contains(&"ORC.PEER.REPLIED"), "{types:?}");

    daemon.shutdown().await;
}
