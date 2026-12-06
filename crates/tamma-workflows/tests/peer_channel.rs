//! Peer channel integration tests:
//! - same-computer round trip (and idle receiving projects cost zero model turns/tokens);
//! - mocked Saqr peer delivered only to the signed-in user's devices, refusing other users;
//! - offline peer queue + retry + recovery;
//! - idempotent redelivery (send, receive, reply);
//! - timeout;
//! - governance action `agent-action:peer.message` asks (at default dial, and ALWAYS for other
//!   computers even at dial 100);
//! - secret rejection and metadata-only events on both sides.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use common::Harness;
use serde_json::{json, Value};
use tamma_core::ErrorCode;
use tamma_workflows::decision::DECISION_MADE_EVENT;
use tamma_workflows::governance::PEER_MESSAGE_ACTION_KEY;
use tamma_workflows::orc::peer::{
    PeerEnvelope, PeerReplyEnvelope, PeerTransport, RemoteDelivery, MAX_RETRY_BATCH,
};
use tamma_workflows::ports::ChatReply;

const CANARY_TEXT: &str = "CANARY_PEER_BODY_TEXT_DO_NOT_LOG";
const CANARY_META_VALUE: &str = "CANARY_METADATA_SECRET_VALUE";

#[derive(Debug, Clone)]
struct MockDevice {
    owner_user: String,
    computer_name: String,
    online: bool,
}

#[derive(Debug)]
struct MockSaqrTransport {
    local_computer: String,
    signed_in_user: Mutex<Option<String>>,
    devices: Mutex<HashMap<String, MockDevice>>,
    delivered_requests: Mutex<Vec<PeerEnvelope>>,
    delivered_replies: Mutex<Vec<PeerReplyEnvelope>>,
}

impl MockSaqrTransport {
    fn new(local_computer: &str, signed_in_user: Option<&str>) -> Arc<Self> {
        Arc::new(Self {
            local_computer: local_computer.to_owned(),
            signed_in_user: Mutex::new(signed_in_user.map(str::to_owned)),
            devices: Mutex::new(HashMap::new()),
            delivered_requests: Mutex::new(Vec::new()),
            delivered_replies: Mutex::new(Vec::new()),
        })
    }

    fn add_device(&self, device_id: &str, owner_user: &str, computer_name: &str, online: bool) {
        self.devices.lock().unwrap().insert(
            device_id.to_owned(),
            MockDevice {
                owner_user: owner_user.to_owned(),
                computer_name: computer_name.to_owned(),
                online,
            },
        );
    }

    fn set_online(&self, device_id: &str, online: bool) {
        if let Some(d) = self.devices.lock().unwrap().get_mut(device_id) {
            d.online = online;
        }
    }

    fn delivered(&self) -> Vec<PeerEnvelope> {
        self.delivered_requests.lock().unwrap().clone()
    }
}

impl PeerTransport for MockSaqrTransport {
    fn local_computer_name(&self) -> String {
        self.local_computer.clone()
    }

    fn verify_peer(&self, to_device_id: &str) -> Result<String, (String, String)> {
        let user = self.signed_in_user.lock().unwrap().clone().ok_or_else(|| {
            (
                "REMOTE.SIGN_IN_REQUIRED".to_owned(),
                "Sign in to message projects on your other computers.".to_owned(),
            )
        })?;
        let devices = self.devices.lock().unwrap();
        let Some(dev) = devices.get(to_device_id) else {
            return Err((
                "DEVICE.UNKNOWN".to_owned(),
                "This computer is not paired.".to_owned(),
            ));
        };
        if dev.owner_user != user {
            return Err((
                "REMOTE.PEER_OWNER_MISMATCH".to_owned(),
                "This computer does not belong to your signed-in account.".to_owned(),
            ));
        }
        Ok(dev.computer_name.clone())
    }

    fn send_request(&self, envelope: &PeerEnvelope) -> RemoteDelivery {
        let computer_name = match self.verify_peer(&envelope.to_device_id) {
            Ok(name) => name,
            Err((code, reason)) => return RemoteDelivery::Refused { code, reason },
        };
        let online = self
            .devices
            .lock()
            .unwrap()
            .get(&envelope.to_device_id)
            .is_some_and(|d| d.online);
        if !online {
            return RemoteDelivery::Offline { computer_name };
        }
        self.delivered_requests
            .lock()
            .unwrap()
            .push(envelope.clone());
        RemoteDelivery::Delivered {
            computer_name,
            acked_at: Some("2026-12-01T10:00:01Z".into()),
        }
    }

    fn send_reply(&self, reply: &PeerReplyEnvelope) -> RemoteDelivery {
        let computer_name = match self.verify_peer(&reply.to_device_id) {
            Ok(name) => name,
            Err((code, reason)) => return RemoteDelivery::Refused { code, reason },
        };
        self.delivered_replies.lock().unwrap().push(reply.clone());
        RemoteDelivery::Delivered {
            computer_name,
            acked_at: Some(reply.replied_at.clone()),
        }
    }
}

fn dial(wf: &tamma_workflows::Workflows, value: u8) {
    wf.governance_dial_set(json!({"value": value}), "local:test")
        .unwrap();
}

fn register_projects(wf: &tamma_workflows::Workflows, ids: &[&str]) {
    let known: HashSet<String> = ids.iter().map(|s| (*s).to_owned()).collect();
    wf.set_project_folder(Arc::new(move |id| {
        if known.contains(id) {
            Ok(Some(PathBuf::from(format!("/tmp/test-project-{id}"))))
        } else {
            Ok(None)
        }
    }));
}

fn desktop_respond(wf: &tamma_workflows::Workflows, task: &Value, response: &str) -> Value {
    wf.task_respond(
        json!({
            "task_id": task["task_id"],
            "expected_revision": task["revision"],
            "command_id": format!("cmd-{}-{response}", task["task_id"].as_str().unwrap()),
            "response": response,
        }),
        "local-uid:501",
    )
    .unwrap()
}

#[test]
fn same_computer_round_trip_and_idle_project_costs_nothing() {
    let h = Harness::new();
    let wf = h.open();
    register_projects(&wf, &["proj-api", "proj-web"]);
    // Dial 95 automates same-computer peer messages (threshold 90).
    dial(&wf, 95);

    let sent = wf
        .orc_peer_send(
            json!({
                "message_id": "pm-roundtrip-1",
                "from_project_id": "proj-api",
                "to_project_id": "proj-web",
                "text": format!("What endpoint version are we shipping? {CANARY_TEXT}"),
                "metadata": {"topic": "api-version", "detail": CANARY_META_VALUE},
                "timeout_ms": 60_000,
            }),
            "orc:proj-api:1",
        )
        .unwrap();

    assert_eq!(sent["state"], "acked", "{sent}");
    assert_eq!(sent["acked"], true);
    assert!(sent["acked_at"].is_string());
    assert_eq!(sent["replayed"], false);

    // Idle receiving project costs NOTHING: zero model calls, zero turns, zero tokens.
    assert_eq!(
        h.chat.calls().len(),
        0,
        "receiving into an idle project must not invoke a model"
    );
    let web_status_idle = wf.orc_status(json!({"project_id": "proj-web"})).unwrap();
    assert_eq!(web_status_idle["turns"], 0);
    assert_eq!(web_status_idle["tokens"], 0);

    // Metadata-only events recorded on BOTH sides; never carry text or metadata values!
    let sent_events = h.events_of("ORC.PEER.SENT");
    let recv_events = h.events_of("ORC.PEER.RECEIVED");
    assert_eq!(sent_events.len(), 1);
    assert_eq!(recv_events.len(), 1);
    assert_eq!(sent_events[0]["messageId"], "pm-roundtrip-1");
    assert_eq!(recv_events[0]["messageId"], "pm-roundtrip-1");
    assert_eq!(recv_events[0]["fromProjectId"], "proj-api");
    assert_eq!(recv_events[0]["toProjectId"], "proj-web");
    assert_eq!(recv_events[0]["metadataKeys"], json!(["detail", "topic"]));

    let all_events_str = serde_json::to_string(&h.events.lock().unwrap().clone()).unwrap();
    assert!(
        !all_events_str.contains(CANARY_TEXT),
        "events must be metadata-only: {all_events_str}"
    );
    assert!(
        !all_events_str.contains(CANARY_META_VALUE),
        "events must not carry metadata values: {all_events_str}"
    );

    // Waking proj-web runs exactly one model turn under proj-web and delivers the reply back.
    h.chat.push(ChatReply {
        models: Default::default(),
        text: "We are shipping API v2 on Friday.".into(),
        tool_calls: vec![],
        provider_instance_id: Some("claude-web".into()),
        output_tokens: 42,
    });
    let woken = wf.orc_peer_wake(json!({"project_id": "proj-web"})).unwrap();
    assert_eq!(woken["processed"], 1, "{woken}");
    assert_eq!(h.chat.calls().len(), 1);
    assert_eq!(h.chat.calls()[0].project_id, "proj-web");

    let web_status_after = wf.orc_status(json!({"project_id": "proj-web"})).unwrap();
    assert_eq!(web_status_after["turns"], 1);
    assert_eq!(web_status_after["tokens"], 42);

    // Sender sees the committed reply via orc.peer.status.
    let status = wf
        .orc_peer_status(json!({
            "project_id": "proj-api",
            "message_id": "pm-roundtrip-1",
        }))
        .unwrap();
    assert_eq!(status["state"], "replied", "{status}");
    assert_eq!(status["reply"], "We are shipping API v2 on Friday.");
    assert_eq!(status["timed_out"], false);

    // Both sides recorded metadata-only reply events.
    let replied_events = h.events_of("ORC.PEER.REPLIED");
    assert_eq!(replied_events.len(), 2);
}

#[test]
fn governance_action_asks_at_default_dial_and_always_asks_for_other_computers() {
    let h = Harness::new();
    let wf = h.open();
    register_projects(&wf, &["proj-a", "proj-b"]);
    let mock = MockSaqrTransport::new("MacBook Pro", Some("alice@example.com"));
    mock.add_device("dev-studio", "alice@example.com", "Mac Studio", true);
    wf.set_peer_transport(mock.clone());

    // 1. At default dial (75), same-computer peer.message asks the user.
    let check = wf
        .governance_policy_check(json!({"action_key": PEER_MESSAGE_ACTION_KEY}))
        .unwrap();
    assert_eq!(check["decision"], "human", "{check}");

    let pending = wf
        .orc_peer_send(
            json!({
                "message_id": "pm-gov-local",
                "from_project_id": "proj-a",
                "to_project_id": "proj-b",
                "text": format!("Please share your schema. {CANARY_TEXT}"),
                "metadata": {"kind": "question"},
            }),
            "orc:proj-a:1",
        )
        .unwrap();
    assert_eq!(pending["state"], "needs_you", "{pending}");
    let task_id = pending["task_id"].as_str().unwrap().to_owned();
    assert!(h.events_of("ORC.PEER.SENT").is_empty());

    // Decision audit was emitted without message text.
    let audits = h.events_of(DECISION_MADE_EVENT);
    assert!(
        audits
            .iter()
            .any(|a| a["actionId"] == PEER_MESSAGE_ACTION_KEY),
        "expected audit for {PEER_MESSAGE_ACTION_KEY}: {audits:?}"
    );
    assert!(
        !serde_json::to_string(&audits)
            .unwrap()
            .contains(CANARY_TEXT),
        "decision audit must stay abstract"
    );

    // User approves the Needs-you task → message is delivered.
    let inbox = wf.task_inbox(json!({})).unwrap();
    let task = inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"] == task_id)
        .unwrap()
        .clone();
    assert_eq!(task["project_id"], "proj-a");
    assert_eq!(task["action_key"], PEER_MESSAGE_ACTION_KEY);
    let decision_created = h.events_of("LAWH.DECISION.PUBLISHED");
    let created = decision_created
        .iter()
        .find(|e| e["decisionId"] == task_id)
        .expect("LAWH.DECISION.PUBLISHED emitted for peer task");
    assert_eq!(
        created["options"][0]["recommended"], false,
        "peer approval should not pre-recommend Allow: {created}"
    );
    let approved = desktop_respond(&wf, &task, "accept");
    assert_eq!(approved["peer"]["state"], "acked", "{approved}");

    // 2. Sending to ANOTHER computer is level 95 (v2 peer.message.remote): above dial 90
    //    (where local cross-project messaging at 80 is automated), remote sends still ask.
    dial(&wf, 90);
    let remote_pending = wf
        .orc_peer_send(
            json!({
                "message_id": "pm-gov-remote",
                "from_project_id": "proj-a",
                "to_project_id": "proj-remote",
                "to_device_id": "dev-studio",
                "text": "Sync build status",
            }),
            "orc:proj-a:1",
        )
        .unwrap();
    assert_eq!(
        remote_pending["state"], "needs_you",
        "remote sends must ask at dial 90 (v2 level 95): {remote_pending}"
    );
    assert_eq!(remote_pending["level"], 95);
    assert!(mock.delivered().is_empty());

    // User denies the remote send → refused, never delivered.
    let inbox = wf.task_inbox(json!({})).unwrap();
    let remote_task = inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"] == remote_pending["task_id"])
        .unwrap()
        .clone();
    assert_eq!(remote_task["action_key"], "peer.message.remote");
    desktop_respond(&wf, &remote_task, "reject");
    assert!(mock.delivered().is_empty());
    let st = wf
        .orc_peer_status(json!({"project_id": "proj-a", "message_id": "pm-gov-remote"}))
        .unwrap();
    assert_eq!(st["state"], "denied");
}

#[test]
fn saqr_peer_delivers_only_to_same_user_devices_and_refuses_other_user() {
    let h = Harness::new();
    let wf = h.open();
    let mock = MockSaqrTransport::new("MacBook Pro", Some("alice@example.com"));
    mock.add_device(
        "dev-alice-studio",
        "alice@example.com",
        "Alice Mac Studio",
        true,
    );
    mock.add_device("dev-bob-laptop", "bob@example.com", "Bob Laptop", true);
    wf.set_peer_transport(mock.clone());

    // 1. Another user's device is REFUSED immediately — never opens approval or delivers.
    let err = wf
        .orc_peer_send(
            json!({
                "message_id": "pm-other-user",
                "from_project_id": "proj-a",
                "to_project_id": "proj-b",
                "to_device_id": "dev-bob-laptop",
                "text": "Should never leave this machine",
            }),
            "orc:proj-a:1",
        )
        .unwrap_err();
    assert!(
        err.message.contains("signed-in account"),
        "expected same-user refusal: {err:?}"
    );
    assert!(mock.delivered().is_empty());
    assert_eq!(h.events_of("ORC.PEER.REJECTED").len(), 1);
    assert_eq!(wf.task_inbox(json!({})).unwrap()["pending_count"], 0);

    // 2. Same user's own paired device asks for approval, then delivers via Saqr.
    let pending = wf
        .orc_peer_send(
            json!({
                "message_id": "pm-same-user",
                "from_project_id": "proj-a",
                "to_project_id": "proj-studio",
                "to_device_id": "dev-alice-studio",
                "text": "Run the release checklist",
                "metadata": {"release": "v0.1.13"},
            }),
            "orc:proj-a:1",
        )
        .unwrap();
    assert_eq!(pending["state"], "needs_you");

    let inbox = wf.task_inbox(json!({})).unwrap();
    let task = &inbox["tasks"][0];
    let approved = desktop_respond(&wf, task, "accept");
    assert_eq!(approved["peer"]["state"], "acked", "{approved}");
    assert_eq!(approved["peer"]["to_computer"], "Alice Mac Studio");

    let sent = mock.delivered();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].message_id, "pm-same-user");
    assert_eq!(sent[0].to_device_id, "dev-alice-studio");
    assert_eq!(sent[0].to_project_id, "proj-studio");

    // Ingest reply arriving back from Alice's Mac Studio.
    let replied = wf
        .orc_peer_ingest_reply(json!({
            "project_id": "proj-a",
            "message_id": "pm-same-user",
            "reply": "All release checks passed.",
            "metadata": {"ok": true},
        }))
        .unwrap();
    assert_eq!(replied["state"], "replied");
    assert_eq!(replied["reply"], "All release checks passed.");
}

#[test]
fn offline_peer_queues_retries_and_delivers_when_online() {
    let h = Harness::new();
    let wf = h.open();
    let mock = MockSaqrTransport::new("MacBook Pro", Some("alice@example.com"));
    mock.add_device("dev-studio", "alice@example.com", "Mac Studio", false);
    wf.set_peer_transport(mock.clone());

    let pending = wf
        .orc_peer_send(
            json!({
                "message_id": "pm-offline-1",
                "from_project_id": "proj-a",
                "to_project_id": "proj-b",
                "to_device_id": "dev-studio",
                "text": "Pick up the migration when you wake",
                "timeout_ms": 120_000,
            }),
            "orc:proj-a:1",
        )
        .unwrap();
    assert_eq!(pending["state"], "needs_you");
    let inbox = wf.task_inbox(json!({})).unwrap();
    let approved = desktop_respond(&wf, &inbox["tasks"][0], "accept");
    assert_eq!(approved["peer"]["state"], "queued_offline", "{approved}");
    assert_eq!(
        approved["peer"]["waiting_message"],
        "Waiting for Mac Studio to come online"
    );
    assert_eq!(h.events_of("ORC.PEER.QUEUED").len(), 1);
    assert!(mock.delivered().is_empty());

    // Advance past first backoff while still offline: retries and stays queued.
    h.clock.advance(6_000);
    let r1 = wf.orc_peer_retry_offline(json!({})).unwrap();
    assert_eq!(r1["still_offline"], 1);
    assert_eq!(r1["delivered"], 0);

    // Peer comes online; advance past next backoff and retry → delivered!
    mock.set_online("dev-studio", true);
    h.clock.advance(15_000);
    let r2 = wf.orc_peer_retry_offline(json!({})).unwrap();
    assert_eq!(r2["delivered"], 1, "{r2}");
    assert_eq!(mock.delivered().len(), 1);

    let st = wf
        .orc_peer_status(json!({"project_id": "proj-a", "message_id": "pm-offline-1"}))
        .unwrap();
    assert_eq!(st["state"], "acked");
    assert_eq!(st["acked"], true);
}

#[test]
fn idempotent_redelivery_never_duplicates_rows_events_or_turns() {
    let h = Harness::new();
    let wf = h.open();
    register_projects(&wf, &["proj-a", "proj-b"]);
    dial(&wf, 95);

    let payload = json!({
        "message_id": "pm-idem-1",
        "from_project_id": "proj-a",
        "to_project_id": "proj-b",
        "text": "Ping",
        "metadata": {"n": 1},
    });
    let first = wf.orc_peer_send(payload.clone(), "orc:proj-a:1").unwrap();
    let second = wf.orc_peer_send(payload, "orc:proj-a:1").unwrap();
    assert_eq!(first["replayed"], false);
    assert_eq!(second["replayed"], true);
    assert_eq!(second["state"], "acked");
    assert_eq!(h.events_of("ORC.PEER.SENT").len(), 1);
    assert_eq!(h.events_of("ORC.PEER.RECEIVED").len(), 1);

    // Inbound redelivery is also idempotent (e.g. relay redelivers the same sealed envelope).
    let recv_payload = json!({
        "message_id": "pm-idem-remote-1",
        "from_project_id": "proj-remote",
        "from_computer": "Mac Studio",
        "from_device_id": "dev-studio",
        "to_project_id": "proj-b",
        "text": "Hello from Mac Studio",
        "metadata": {"seq": 1},
    });
    let r1 = wf
        .orc_peer_receive(recv_payload.clone(), "device:dev-studio")
        .unwrap();
    let r2 = wf
        .orc_peer_receive(recv_payload, "device:dev-studio")
        .unwrap();
    assert_eq!(r1["duplicate"], false);
    assert_eq!(r2["duplicate"], true);
    assert_eq!(r1["acked_at"], r2["acked_at"]);
    assert_eq!(
        h.events_of("ORC.PEER.RECEIVED")
            .iter()
            .filter(|e| e["messageId"] == "pm-idem-remote-1")
            .count(),
        1
    );

    // Explicit reply redelivery is idempotent too.
    let rep1 = wf
        .orc_peer_reply(
            json!({
                "project_id": "proj-b",
                "message_id": "pm-idem-1",
                "text": "Pong",
            }),
            "orc:proj-b:1",
        )
        .unwrap();
    let rep2 = wf
        .orc_peer_reply(
            json!({
                "project_id": "proj-b",
                "message_id": "pm-idem-1",
                "text": "Pong again",
            }),
            "orc:proj-b:1",
        )
        .unwrap();
    assert_eq!(rep1["replayed"], false);
    assert_eq!(rep2["replayed"], true);
    assert_eq!(rep2["reply"], "Pong", "first committed reply wins");
}

#[test]
fn timeout_expires_unanswered_request() {
    let h = Harness::new();
    let wf = h.open();
    register_projects(&wf, &["proj-a", "proj-b"]);
    dial(&wf, 95);

    wf.orc_peer_send(
        json!({
            "message_id": "pm-timeout-1",
            "from_project_id": "proj-a",
            "to_project_id": "proj-b",
            "text": "Are you ready?",
            "timeout_ms": 5_000,
        }),
        "orc:proj-a:1",
    )
    .unwrap();

    // Before timeout: still waiting for reply.
    h.clock.advance(4_000);
    let before = wf
        .orc_peer_status(json!({"project_id": "proj-a", "message_id": "pm-timeout-1"}))
        .unwrap();
    assert_eq!(before["state"], "acked");
    assert_eq!(before["timed_out"], false);

    // Past timeout: transitions cleanly to timed_out and emits ORC.PEER.TIMED_OUT once.
    h.clock.advance(2_000);
    let after = wf
        .orc_peer_status(json!({"project_id": "proj-a", "message_id": "pm-timeout-1"}))
        .unwrap();
    assert_eq!(after["state"], "timed_out");
    assert_eq!(after["timed_out"], true);
    assert_eq!(h.events_of("ORC.PEER.TIMED_OUT").len(), 1);

    // Checking status again does not emit a duplicate timeout event.
    let again = wf
        .orc_peer_status(json!({"project_id": "proj-a", "message_id": "pm-timeout-1"}))
        .unwrap();
    assert_eq!(again["state"], "timed_out");
    assert_eq!(h.events_of("ORC.PEER.TIMED_OUT").len(), 1);
}

#[test]
fn secret_payloads_are_rejected_on_send_and_receive() {
    let h = Harness::new();
    let wf = h.open();
    register_projects(&wf, &["proj-a", "proj-b"]);
    dial(&wf, 95);

    let fake_token = format!("{}_{}", "ghp", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4");
    let err = wf
        .orc_peer_send(
            json!({
                "message_id": "pm-secret-1",
                "from_project_id": "proj-a",
                "to_project_id": "proj-b",
                "text": format!("Here is the token: {fake_token}"),
            }),
            "orc:proj-a:1",
        )
        .unwrap_err();
    assert!(err.message.contains("secrets"), "{err:?}");

    let err_meta = wf
        .orc_peer_receive(
            json!({
                "message_id": "pm-secret-2",
                "from_project_id": "proj-a",
                "from_computer": "MacBook Pro",
                "to_project_id": "proj-b",
                "text": "Normal text",
                "metadata": {"password": "should-be-blocked"},
            }),
            "device:dev-1",
        )
        .unwrap_err();
    assert!(err_meta.message.contains("secret"), "{err_meta:?}");
}

#[test]
fn peer_approval_rejects_agent_and_remote_device_principals() {
    let h = Harness::new();
    let wf = h.open();
    register_projects(&wf, &["proj-a", "proj-b"]);
    let mock = MockSaqrTransport::new("MacBook Pro", Some("usr_alice"));
    mock.add_device("dev-studio", "usr_alice", "Mac Studio", true);
    wf.set_peer_transport(mock.clone());

    let pending = wf
        .orc_peer_send(
            json!({
                "message_id": "pm-authz-1",
                "from_project_id": "proj-a",
                "to_project_id": "proj-studio",
                "to_device_id": "dev-studio",
                "text": "Should require Desktop human approval",
            }),
            "orc:proj-a:7",
        )
        .unwrap();
    assert_eq!(pending["state"], "needs_you");

    let inbox = wf.task_inbox(json!({})).unwrap();
    let task = &inbox["tasks"][0];

    // Agent principal, remote paired device principal, and generic local principal are all refused.
    for bad_principal in ["orc:proj-a:7", "device:phone-1", "local:test"] {
        let err = wf
            .task_respond(
                json!({
                    "task_id": task["task_id"],
                    "expected_revision": task["revision"],
                    "command_id": format!("cmd-bad-{bad_principal}"),
                    "response": "accept",
                }),
                bad_principal,
            )
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidRequest, "{err:?}");
        assert_eq!(
            err.data
                .as_ref()
                .and_then(|d| d.get("code"))
                .and_then(Value::as_str),
            Some("PEER.USER_SESSION_REQUIRED"),
            "{err:?}"
        );
    }
    assert!(mock.delivered().is_empty());

    // Desktop human session (`local-uid:...`) succeeds.
    let approved = desktop_respond(&wf, task, "accept");
    assert_eq!(approved["peer"]["state"], "acked", "{approved}");
    assert_eq!(mock.delivered().len(), 1);
}

#[test]
fn unknown_target_project_is_rejected_on_local_send_and_receive() {
    let h = Harness::new();
    let wf = h.open();
    register_projects(&wf, &["proj-a"]);
    dial(&wf, 95);

    let send_err = wf
        .orc_peer_send(
            json!({
                "message_id": "pm-missing-target-1",
                "from_project_id": "proj-a",
                "to_project_id": "proj-ghost",
                "text": "Hello ghost project",
            }),
            "orc:proj-a:1",
        )
        .unwrap_err();
    assert_eq!(send_err.code, ErrorCode::NotFound, "{send_err:?}");

    let recv_err = wf
        .orc_peer_receive(
            json!({
                "message_id": "pm-missing-target-2",
                "from_project_id": "proj-remote",
                "from_computer": "Mac Studio",
                "from_device_id": "dev-studio",
                "to_project_id": "proj-ghost",
                "text": "Hello ghost project",
            }),
            "device:dev-studio",
        )
        .unwrap_err();
    assert_eq!(recv_err.code, ErrorCode::NotFound, "{recv_err:?}");
}

#[test]
fn offline_retry_is_bounded_per_tick() {
    let h = Harness::new();
    let wf = h.open();
    let mock = MockSaqrTransport::new("MacBook Pro", Some("usr_alice"));
    mock.add_device("dev-studio", "usr_alice", "Mac Studio", false);
    wf.set_peer_transport(mock.clone());

    let total = MAX_RETRY_BATCH + 8;
    for i in 0..total {
        let pending = wf
            .orc_peer_send(
                json!({
                    "message_id": format!("pm-batch-{i}"),
                    "from_project_id": "proj-a",
                    "to_project_id": "proj-b",
                    "to_device_id": "dev-studio",
                    "text": format!("Batch message {i}"),
                    "timeout_ms": 600_000,
                }),
                "orc:proj-a:1",
            )
            .unwrap();
        let inbox = wf.task_inbox(json!({})).unwrap();
        let task = inbox["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["task_id"] == pending["task_id"])
            .unwrap();
        let approved = desktop_respond(&wf, task, "accept");
        assert_eq!(approved["peer"]["state"], "queued_offline");
    }

    // Advance past initial backoff: one tick must process at most MAX_RETRY_BATCH messages.
    h.clock.advance(6_000);
    let tick1 = wf.orc_peer_retry_offline(json!({})).unwrap();
    assert_eq!(tick1["still_offline"], MAX_RETRY_BATCH);

    // The remaining 8 messages are processed in the next tick (without waiting for the first 32).
    let tick2 = wf.orc_peer_retry_offline(json!({})).unwrap();
    assert_eq!(tick2["still_offline"], 8);

    // Explicit `limit` clamps the batch further.
    mock.set_online("dev-studio", true);
    let tick3 = wf
        .orc_peer_retry_offline(json!({"force": true, "limit": 5}))
        .unwrap();
    assert_eq!(tick3["delivered"], 5);
}

#[test]
fn offline_retry_respects_per_tick_time_budget() {
    #[derive(Debug)]
    struct SlowOfflineTransport {
        clock: Arc<tamma_providers::clock::ManualClock>,
    }
    impl PeerTransport for SlowOfflineTransport {
        fn local_computer_name(&self) -> String {
            "MacBook Pro".into()
        }
        fn verify_peer(&self, _to_device_id: &str) -> Result<String, (String, String)> {
            Ok("Mac Studio".into())
        }
        fn send_request(&self, _envelope: &PeerEnvelope) -> RemoteDelivery {
            // Simulate each unreachable peer attempt consuming 500 ms.
            self.clock.advance(500);
            RemoteDelivery::Offline {
                computer_name: "Mac Studio".into(),
            }
        }
    }

    let h = Harness::new();
    let wf = h.open();
    wf.set_peer_transport(Arc::new(SlowOfflineTransport {
        clock: h.clock.clone(),
    }));

    for i in 0..8 {
        let pending = wf
            .orc_peer_send(
                json!({
                    "message_id": format!("pm-time-{i}"),
                    "from_project_id": "proj-a",
                    "to_project_id": "proj-b",
                    "to_device_id": "dev-studio",
                    "text": format!("Slow peer {i}"),
                    "timeout_ms": 600_000,
                }),
                "orc:proj-a:1",
            )
            .unwrap();
        let inbox = wf.task_inbox(json!({})).unwrap();
        let task = inbox["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["task_id"] == pending["task_id"])
            .unwrap();
        desktop_respond(&wf, task, "accept");
    }

    // With a 1200 ms time budget and 500 ms per attempt, the tick must stop early after 3 attempts
    // (0ms -> 500ms -> 1000ms -> 1500ms >= 1200ms) instead of scanning all 8.
    let res = wf
        .orc_peer_retry_offline(json!({"force": true, "max_duration_ms": 1_200}))
        .unwrap();
    assert_eq!(res["still_offline"], 3, "{res}");
    assert_eq!(res["stopped_early"], true, "{res}");
}

#[test]
fn inbound_peer_messages_are_not_answered_until_the_tutorial_is_finished() {
    let h = Harness::new();
    let wf = h.open_before_tutorial();
    register_projects(&wf, &["proj-b"]);
    let receive = |id: &str| {
        wf.orc_peer_receive(
            json!({
                "message_id": id,
                "from_project_id": "proj-remote",
                "from_computer": "Mac Studio",
                "from_device_id": "dev-studio",
                "to_project_id": "proj-b",
                "text": "Which branch is live?",
                "wake": true,
            }),
            "device:dev-studio",
        )
        .unwrap()
    };
    // `wake: true` with no background waker answers in place: held, still acknowledged.
    let r = receive("pm-tutorial-1");
    assert_eq!(r["state"], "acked", "{r}");
    assert_eq!(r["acked"], true);
    assert!(r["reply"].is_null(), "{r}");
    // With a background waker, the woken message is still not answered.
    let woken = Arc::new(Mutex::new(Vec::new()));
    let sink = woken.clone();
    wf.set_peer_waker(Arc::new(move |project: String, message: String| {
        sink.lock().unwrap().push((project, message));
    }));
    receive("pm-tutorial-2");
    let (project, message) = woken.lock().unwrap()[0].clone();
    assert!(wf.wake_peer_message(&project, &message).unwrap().is_none());
    // `orc.peer.wake` answers nothing either.
    let out = wf.orc_peer_wake(json!({"project_id": "proj-b"})).unwrap();
    assert_eq!(out["processed"], 0, "{out}");
    assert!(
        h.chat.calls().is_empty(),
        "no model turn before the tutorial"
    );
    assert!(h.events_of("ORC.PEER.REPLIED").is_empty());

    // Once it is finished, waking the project answers both.
    wf.governance_tutorial_complete(
        json!({"version": tamma_workflows::tutorial::TUTORIAL_VERSION, "level": 75, "ticks": tamma_workflows::tutorial::STATEMENTS.iter().map(|(s, st)| json!({"screen": s, "statement": st, "at": "2026-12-01T10:00:00Z"})).collect::<Vec<_>>()}),
        "local-uid:501",
    )
    .unwrap();
    for _ in 0..2 {
        h.chat.push(ChatReply {
            models: Default::default(),
            text: "main".into(),
            tool_calls: vec![],
            provider_instance_id: None,
            output_tokens: 1,
        });
    }
    let out = wf.orc_peer_wake(json!({"project_id": "proj-b"})).unwrap();
    assert_eq!(out["processed"], 2, "{out}");
}
