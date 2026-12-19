//! End-to-end peer messages through the relay (issue #143).
//!
//! Two real app instances pair over the LAN, then the LAN is switched off so peer messages
//! must go through the relay. The relay here is a small in-test stand-in that enforces the
//! relay contract from `packages/saqr-relay/src/host-do.ts`: one mailbox per host, devices
//! authenticate with DPoP against the host's registry, a frame must be addressed to the
//! mailbox it arrives at from the device that sent it, and only device frames are held.
//!
//! Covers: live delivery, held delivery for an offline computer (and the later retry), and a
//! relay rejection reaching the sender at once with plain-English copy.
#![allow(clippy::disallowed_types)]
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::HashMap;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{client, Home};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tamma_saqr::backup::KdfParams;
use tamma_saqr::envelope::decode_envelope;
use tamma_saqr::util::b64url;
use tammad::{Client, ClientError, RunningDaemon};
use tokio::net::TcpListener;
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio_tungstenite::tungstenite::{
    handshake::server::{ErrorResponse, Request, Response},
    http::StatusCode,
    Message,
};

const LONG: Duration = Duration::from_secs(20);

// ---------------------------------------------------------------------------------------------
// In-test relay
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
struct HeldFrame {
    device_id: String,
    dedupe_key: String,
    frame: Vec<u8>,
    delivered: bool,
}

#[derive(Default)]
struct Mailbox {
    host: Option<UnboundedSender<Message>>,
    synced: bool,
    /// How many host connections the relay has accepted for this mailbox.
    host_connections: u64,
    /// device id -> DPoP key thumbprint, mirrored from the host's `allowlist.sync`.
    allowlist: HashMap<String, String>,
    devices: HashMap<String, UnboundedSender<Message>>,
    held: Vec<HeldFrame>,
    /// Device ids the host revoked with an explicit `allowlist.revoke`.
    revoked: Vec<String>,
    /// The allowlist generation last synced.
    generation: u64,
    /// How many of the next `allowlist.*` messages are lost (neither applied nor confirmed).
    lose_control: usize,
}

#[derive(Default)]
struct RelayState {
    mailboxes: HashMap<String, Mailbox>,
    /// When set, every device frame is refused with this code.
    reject_with: Option<&'static str>,
}

#[derive(Clone)]
struct TestRelay {
    origin: String,
    state: Arc<Mutex<RelayState>>,
}

impl TestRelay {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let relay = TestRelay {
            origin,
            state: Arc::default(),
        };
        let serve = relay.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve.clone().connection(stream));
            }
        });
        relay
    }

    fn with<T>(&self, f: impl FnOnce(&mut RelayState) -> T) -> T {
        f(&mut self.state.lock().unwrap())
    }

    fn host_online(&self, handle: &str) -> bool {
        self.with(|s| s.mailboxes.get(handle).is_some_and(|m| m.synced))
    }

    fn host_connections(&self, handle: &str) -> u64 {
        self.with(|s| s.mailboxes.get(handle).map_or(0, |m| m.host_connections))
    }

    fn knows_device(&self, handle: &str, device: &str) -> bool {
        self.with(|s| {
            s.mailboxes
                .get(handle)
                .is_some_and(|m| m.allowlist.contains_key(device))
        })
    }

    fn held_waiting(&self, handle: &str) -> usize {
        self.with(|s| {
            s.mailboxes
                .get(handle)
                .map_or(0, |m| m.held.iter().filter(|h| !h.delivered).count())
        })
    }

    async fn connection(self, stream: tokio::net::TcpStream) {
        let mut target = None;
        #[allow(clippy::result_large_err)]
        let callback = |req: &Request, res: Response| -> Result<Response, ErrorResponse> {
            let path = req.uri().path().to_owned();
            let query: HashMap<String, String> = req
                .uri()
                .query()
                .unwrap_or_default()
                .split('&')
                .filter_map(|kv| kv.split_once('='))
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .collect();
            let handle = path
                .strip_prefix("/v1/hosts/")
                .and_then(|p| p.strip_suffix("/connect"))
                .unwrap_or_default()
                .to_owned();
            let proof = req
                .headers()
                .get("dpop")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_owned();
            let htu = format!("ws://{}{path}", req.headers()["host"].to_str().unwrap());
            match query.get("role").map(String::as_str) {
                Some("host") => {
                    target = Some((handle, None));
                    Ok(res)
                }
                Some("device") => {
                    let device = query.get("deviceId").cloned().unwrap_or_default();
                    let jkt = self.with(|s| {
                        s.mailboxes
                            .get(&handle)
                            .and_then(|m| m.allowlist.get(&device).cloned())
                    });
                    let verified = jkt.as_deref().is_some_and(|jkt| {
                        tamma_saqr::dpop::verify_proof(
                            &proof,
                            &tamma_saqr::dpop::VerifyOptions {
                                method: "GET",
                                url: &htu,
                                now_ms: tamma_saqr::util::now_ms(),
                                max_age_ms: 120_000,
                                max_future_skew_ms: 120_000,
                                expected_jkt: Some(jkt),
                                expected_nonce: None,
                                expected_ath: None,
                            },
                        )
                        .is_ok()
                    });
                    if !verified {
                        let body = r#"{"error":{"code":"DEVICE_UNKNOWN","message":"x"}}"#;
                        let mut err = ErrorResponse::new(Some(body.to_owned()));
                        *err.status_mut() = StatusCode::FORBIDDEN;
                        return Err(err);
                    }
                    target = Some((handle, Some(device)));
                    Ok(res)
                }
                _ => {
                    let mut err = ErrorResponse::new(None);
                    *err.status_mut() = StatusCode::BAD_REQUEST;
                    Err(err)
                }
            }
        };
        let Ok(ws) = tokio_tungstenite::accept_hdr_async(stream, callback).await else {
            return;
        };
        let Some((handle, device)) = target else {
            return;
        };
        let (mut sink, mut source) = ws.split();
        let (tx, mut rx) = unbounded_channel::<Message>();
        tokio::spawn(async move {
            while let Some(m) = rx.recv().await {
                if sink.send(m).await.is_err() {
                    break;
                }
            }
        });
        match device {
            None => {
                self.with(|s| {
                    let mb = s.mailboxes.entry(handle.clone()).or_default();
                    mb.host = Some(tx.clone());
                    mb.synced = false;
                    mb.host_connections += 1;
                });
                let hello =
                    json!({"t":"hello","v":1,"role":"host","hostOnline":true,"generation":1});
                let _ = tx.send(Message::text(hello.to_string()));
                while let Some(Ok(m)) = source.next().await {
                    self.on_host_message(&handle, &tx, m);
                }
                // A host that reconnected has replaced this connection: its closing must not
                // take the new one offline.
                self.with(|s| {
                    let mb = s.mailboxes.entry(handle).or_default();
                    if mb.host.as_ref().is_some_and(|h| h.same_channel(&tx)) {
                        mb.host = None;
                        mb.synced = false;
                    }
                });
            }
            Some(device) => {
                self.with(|s| {
                    s.mailboxes
                        .entry(handle.clone())
                        .or_default()
                        .devices
                        .insert(device.clone(), tx.clone());
                });
                let hello = json!({"t":"hello","v":1,"role":"device","hostOnline":self.host_online(&handle)});
                let _ = tx.send(Message::text(hello.to_string()));
                while let Some(Ok(m)) = source.next().await {
                    if let Message::Binary(frame) = m {
                        self.on_device_frame(&handle, &device, &tx, frame.to_vec());
                    }
                }
                self.with(|s| {
                    if let Some(mb) = s.mailboxes.get_mut(&handle) {
                        mb.devices.remove(&device);
                    }
                });
            }
        }
    }

    fn on_host_message(&self, handle: &str, tx: &UnboundedSender<Message>, m: Message) {
        match m {
            Message::Text(text) if text.as_str() == "ping" => {
                let _ = tx.send(Message::text("pong"));
            }
            Message::Text(text) => {
                let Ok(v) = serde_json::from_str::<Value>(&text) else {
                    return;
                };
                self.with(|s| {
                    let mb = s.mailboxes.entry(handle.to_owned()).or_default();
                    let control = v["t"].as_str().is_some_and(|t| t.starts_with("allowlist."));
                    if control && mb.lose_control > 0 {
                        mb.lose_control -= 1;
                        return;
                    }
                    match v["t"].as_str() {
                        Some("allowlist.sync") => {
                            mb.allowlist = v["devices"]
                                .as_array()
                                .unwrap()
                                .iter()
                                .map(|d| {
                                    (
                                        d["deviceId"].as_str().unwrap().to_owned(),
                                        d["jkt"].as_str().unwrap().to_owned(),
                                    )
                                })
                                .collect();
                            mb.generation = v["generation"].as_u64().unwrap();
                            let ok = json!({"t":"allowlist.ok","generation":mb.generation});
                            let _ = tx.send(Message::text(ok.to_string()));
                        }
                        Some("allowlist.revoke") => {
                            let device = v["deviceId"].as_str().unwrap().to_owned();
                            mb.allowlist.remove(&device);
                            mb.revoked.push(device);
                            let ok =
                                json!({"t":"allowlist.ok","generation":mb.generation,"revoked":1});
                            let _ = tx.send(Message::text(ok.to_string()));
                        }
                        Some("hold.sync") => {
                            mb.synced = true;
                            for held in mb.held.iter().filter(|h| !h.delivered) {
                                let _ = tx.send(Message::binary(held.frame.clone()));
                            }
                        }
                        Some("ack") => {
                            for ack in v["acks"].as_array().unwrap() {
                                for held in mb.held.iter_mut() {
                                    if ack["deviceId"] == held.device_id.as_str()
                                        && ack["dedupeKey"] == held.dedupe_key.as_str()
                                    {
                                        held.delivered = true;
                                        // Like the relay's `notifyDevice`: the sender hears
                                        // "delivered" before the other computer's receipt.
                                        if let Some(device) = mb.devices.get(&held.device_id) {
                                            let notice = json!({"t":"hold.receipt",
                                                "deliveryAttempts":1,"dedupeKey":held.dedupe_key,
                                                "commandId":held.dedupe_key,"state":"delivered",
                                                "duplicate":false,"forwarded":true,"arrivedAt":1,
                                                "expiresAt":2,"deliveredAt":3,"expiredAt":null,
                                                "reason":null});
                                            let _ = device.send(Message::text(notice.to_string()));
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                });
            }
            Message::Binary(frame) => {
                let env = decode_envelope(&frame).unwrap();
                self.with(|s| {
                    let mb = s.mailboxes.entry(handle.to_owned()).or_default();
                    if env.header.holdable {
                        let _ = tx.send(error_frame("NOT_HOLDABLE", &env.header));
                    } else if let Some(device) = mb.devices.get(&env.header.device_id) {
                        let _ = device.send(Message::binary(frame.to_vec()));
                    }
                });
            }
            _ => {}
        }
    }

    fn on_device_frame(
        &self,
        handle: &str,
        device: &str,
        tx: &UnboundedSender<Message>,
        frame: Vec<u8>,
    ) {
        let env = decode_envelope(&frame).unwrap();
        let header = env.header.clone();
        self.with(|s| {
            if let Some(code) = s.reject_with {
                let _ = tx.send(error_frame(code, &header));
                return;
            }
            let mb = s.mailboxes.entry(handle.to_owned()).or_default();
            if header.host_id != handle || header.device_id != device {
                let _ = tx.send(error_frame("ROUTING_MISMATCH", &header));
                return;
            }
            if !header.holdable {
                match &mb.host {
                    Some(host) => {
                        let _ = host.send(Message::binary(frame));
                    }
                    None => {
                        let _ = tx.send(error_frame("HOST_OFFLINE", &header));
                    }
                }
                return;
            }
            let dedupe = header.dedupe_key.clone().unwrap_or_default();
            if let Some(existing) = mb
                .held
                .iter()
                .find(|h| h.device_id == device && h.dedupe_key == dedupe)
            {
                let state = if existing.delivered {
                    "delivered"
                } else {
                    "held"
                };
                let _ = tx.send(hold_receipt(&header, state, false, true));
                return;
            }
            mb.held.push(HeldFrame {
                device_id: device.to_owned(),
                dedupe_key: dedupe,
                frame: frame.clone(),
                delivered: false,
            });
            let forwarded = match (&mb.host, mb.synced) {
                (Some(host), true) => host.send(Message::binary(frame)).is_ok(),
                _ => false,
            };
            let _ = tx.send(hold_receipt(&header, "held", forwarded, false));
        });
    }
}

fn error_frame(code: &str, header: &tamma_saqr::envelope::FrameHeader) -> Message {
    Message::text(
        json!({"t":"error","code":code,"message":"refused",
            "ref":{"frameType":"command","commandId":header.command_id,"dedupeKey":header.dedupe_key}})
        .to_string(),
    )
}

fn hold_receipt(
    header: &tamma_saqr::envelope::FrameHeader,
    state: &str,
    forwarded: bool,
    duplicate: bool,
) -> Message {
    Message::text(
        json!({"t":"hold.receipt","deliveryAttempts":u8::from(forwarded),
            "dedupeKey":header.dedupe_key,"commandId":header.command_id,"state":state,
            "duplicate":duplicate,"forwarded":forwarded,"arrivedAt":1,"expiresAt":2,
            "deliveredAt":null,"expiredAt":null,"reason":null})
        .to_string(),
    )
}

// ---------------------------------------------------------------------------------------------
// App helpers
// ---------------------------------------------------------------------------------------------

async fn start_fast(home: &Home) -> RunningDaemon {
    let mut cfg = home.config();
    cfg.schedule_tick = None;
    cfg.saqr.backup_params = KdfParams::MIN;
    tammad::start(cfg).await.unwrap()
}

async fn register_project(desktop: &mut Client, parent: &std::path::Path, name: &str) -> String {
    let dir = parent.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let status = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&dir)
        .status()
        .unwrap();
    assert!(status.success());
    let added = desktop
        .call("project.add", json!({"path": dir.to_str().unwrap()}))
        .await
        .unwrap();
    added["project_id"].as_str().unwrap().to_owned()
}

async fn sign_in_subject(desktop: &mut Client, sub: &str) {
    let h = b64url(br#"{"alg":"EdDSA","typ":"JWT"}"#);
    let p = b64url(
        json!({"sub": sub, "email": format!("{sub}@example.test")})
            .to_string()
            .as_bytes(),
    );
    desktop
        .call(
            "brain.auth.set_session",
            json!({"seat_jwt": format!("{h}.{p}.sig")}),
        )
        .await
        .unwrap();
}

async fn set_remote(client: &mut Client, lan: bool, relay: Option<&str>) {
    client
        .call(
            "remote.config.set",
            json!({
                "lan": {"enabled": lan, "bind": "127.0.0.1", "port": 0},
                "relay": {"enabled": relay.is_some(), "url": relay.unwrap_or("https://relay.invalid")},
            }),
        )
        .await
        .unwrap();
}

async fn lan_route(client: &mut Client) -> String {
    tokio::time::timeout(LONG, async {
        loop {
            let st = client.call("remote.status", json!({})).await.unwrap();
            if let Some(addr) = st["routes"]
                .as_array()
                .and_then(|arr| arr.iter().find(|r| r["kind"] == "lan"))
                .and_then(|r| r["address"].as_str())
                .filter(|a| a.starts_with("ws://127.0.0.1:"))
            {
                break addr.to_owned();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("LAN gateway did not publish a route")
}

async fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    tokio::time::timeout(LONG, async {
        while !check() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

/// Sends a peer message and approves it, returning the approval result.
async fn send_and_approve(
    client: &mut Client,
    message_id: &str,
    from: &str,
    to: &str,
    to_device: &str,
) -> Result<Value, ClientError> {
    let pending = client
        .call(
            "orc.peer.send",
            json!({
                "message_id": message_id,
                "from_project_id": from,
                "to_project_id": to,
                "to_device_id": to_device,
                "text": format!("Relay message {message_id}"),
                "timeout_ms": 600_000,
            }),
        )
        .await?;
    assert_eq!(pending["state"], "needs_you", "{pending}");
    let inbox = client.call("task.inbox", json!({})).await?;
    let task = inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"] == pending["task_id"])
        .unwrap()
        .clone();
    client
        .call(
            "task.respond",
            json!({
                "task_id": task["task_id"],
                "expected_revision": task["revision"],
                "response": "accept",
                "command_id": uuid::Uuid::now_v7().to_string(),
            }),
        )
        .await
}

/// Pairs a computer onto `client` the way pairings were made before relay delivery existed:
/// a desktop peer with a direct route (here unreachable) and no relay device key.
async fn pair_without_relay_key(client: &mut Client, relay_origin: &str) -> String {
    use tamma_saqr::client::PairingClient;
    use tamma_saqr::keys::{DeviceKeys, HostKeyBundle};
    use tamma_saqr::qr::PairingQr;

    let lan = {
        set_remote(client, true, Some(relay_origin)).await;
        lan_route(client).await
    };
    let keys = DeviceKeys::generate();
    let start = client.call("device.pair.start", json!({})).await.unwrap();
    let now = tamma_saqr::util::now_ms();
    let qr = PairingQr::parse(start["uri"].as_str().unwrap(), now).unwrap();
    let bundle: HostKeyBundle = serde_json::from_value(start["bundle"].clone()).unwrap();
    let pairing = PairingClient::new(&keys, qr, &bundle, "Old Laptop", "macos")
        .unwrap()
        .with_desktop_peer(
            "host-old-laptop-0001",
            tamma_saqr::account_subject("usr_relay_001"),
        );
    let sas = pairing.sas();
    let (m1, _init) = pairing.request(now).unwrap();
    let (mut ws, _) = tokio_tungstenite::connect_async(lan.as_str())
        .await
        .unwrap();
    ws.send(Message::binary([&[2u8][..], &m1].concat()))
        .await
        .unwrap();
    let _ = ws.next().await;
    let _ = ws.close(None).await;
    let pending = client.call("device.pair.pending", json!({})).await.unwrap();
    let req = pending["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["sas"] == sas.as_str())
        .unwrap()
        .clone();
    client
        .call(
            "device.pair.approve",
            json!({"requestId": req["requestId"], "sas": sas, "peerRoute": "ws://127.0.0.1:9/saqr"}),
        )
        .await
        .unwrap();
    keys.device_id.clone()
}

async fn inbound_ids(client: &mut Client, project: &str) -> Vec<String> {
    let msgs = client
        .call("orc.peer.messages", json!({"project_id": project}))
        .await
        .unwrap();
    msgs["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["direction"] == "inbound")
        .map(|m| m["message_id"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn peer_messages_go_through_the_relay_live_held_and_rejected() {
    let relay = TestRelay::start().await;
    let home_a = Home::new();
    let home_b = Home::new();
    let daemon_a = start_fast(&home_a).await;
    let daemon_b = start_fast(&home_b).await;
    let mut client_a = client(&daemon_a).await;
    let mut client_b = client(&daemon_b).await;
    sign_in_subject(&mut client_a, "usr_relay_001").await;
    sign_in_subject(&mut client_b, "usr_relay_001").await;
    let repos = tempfile::tempdir().unwrap();
    let proj_a = register_project(&mut client_a, repos.path(), "app-a").await;
    let proj_b = register_project(&mut client_b, repos.path(), "service-b").await;

    // Both computers use the relay; B is also reachable on the LAN for pairing.
    set_remote(&mut client_a, false, Some(&relay.origin)).await;
    set_remote(&mut client_b, true, Some(&relay.origin)).await;
    lan_route(&mut client_b).await;

    // Pair A -> B over the LAN.
    let start_b = client_b.call("device.pair.start", json!({})).await.unwrap();
    let challenge = client_a
        .call("device.peer.connect", json!({"uri": start_b["uri"]}))
        .await
        .unwrap();
    let sas = challenge["sas"].as_str().unwrap().to_owned();
    let pending_b = client_b
        .call("device.pair.pending", json!({}))
        .await
        .unwrap();
    let req_b = pending_b["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["sas"] == sas.as_str())
        .unwrap()
        .clone();
    client_b
        .call(
            "device.pair.approve",
            json!({"requestId": req_b["requestId"], "sas": sas}),
        )
        .await
        .unwrap();
    let completed = client_a
        .call(
            "device.peer.complete",
            json!({"pairingId": challenge["pairingId"], "sas": sas}),
        )
        .await
        .unwrap();
    assert_eq!(completed["label"], "Paired computer");
    let device = completed["deviceId"].as_str().unwrap().to_owned();

    // B's mailbox is the thumbprint of B's signing key, which A pinned at pairing. Since #288
    // A's own mailbox lists the pair's device id too (it admits B's key), so B's mailbox is
    // named exactly rather than found by the device id.
    let handle_b = {
        let signing: [u8; 32] =
            tamma_saqr::util::b64url_decode(start_b["bundle"]["signingKey"].as_str().unwrap())
                .unwrap()
                .try_into()
                .unwrap();
        let handle = tamma_saqr::dpop::jwk_thumbprint(&signing);
        let relay = relay.clone();
        let device = device.clone();
        let wanted = handle.clone();
        eventually("B to register A's device on the relay", || {
            relay.with(|s| {
                s.mailboxes
                    .get(&wanted)
                    .is_some_and(|m| m.allowlist.contains_key(&device) && m.synced)
            })
        })
        .await;
        handle
    };
    assert!(relay.knows_device(&handle_b, &device));

    // Switch off B's LAN so the direct route fails and the message must use the relay. The
    // change reconnects B to the relay: wait for the new connection, not the old one about to
    // close, or the relay holds the message for a host it thinks is offline.
    let connections = relay.host_connections(&handle_b);
    set_remote(&mut client_b, false, Some(&relay.origin)).await;
    eventually("B to come back online on the relay", || {
        relay.host_connections(&handle_b) > connections && relay.host_online(&handle_b)
    })
    .await;

    // 1. Live delivery through the relay: authenticated receipt, message arrives on B.
    let live = send_and_approve(&mut client_a, "relay-live-1", &proj_a, &proj_b, &device)
        .await
        .unwrap();
    assert_eq!(live["peer"]["state"], "acked", "{live}");
    assert_eq!(live["peer"]["acked"], true);
    assert!(
        live["peer"]["acked_at"].is_string(),
        "the acknowledgement must come from the verified sealed receipt: {live}"
    );
    assert_eq!(inbound_ids(&mut client_b, &proj_b).await, ["relay-live-1"]);

    // 2. Held delivery: B is offline, the relay holds the message, the sender returns at once.
    set_remote(&mut client_b, false, None).await;
    eventually("B to leave the relay", || !relay.host_online(&handle_b)).await;
    let started = Instant::now();
    let held = send_and_approve(&mut client_a, "relay-held-2", &proj_a, &proj_b, &device)
        .await
        .unwrap();
    assert_eq!(held["peer"]["state"], "queued_offline", "{held}");
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "a held message must not wait for the ack timeout"
    );
    assert_eq!(relay.held_waiting(&handle_b), 1);

    // A retry while B is still offline collapses onto the held frame (no second copy).
    let retry = client_a
        .call("orc.peer.retry_offline", json!({"force": true}))
        .await
        .unwrap();
    assert_eq!(retry["still_offline"], 1, "{retry}");
    assert_eq!(relay.held_waiting(&handle_b), 1);

    // B comes back: the relay hands it the held message and B runs it once.
    set_remote(&mut client_b, false, Some(&relay.origin)).await;
    eventually("B to take the held message", || {
        relay.held_waiting(&handle_b) == 0
    })
    .await;
    let mut arrived = Vec::new();
    for _ in 0..100 {
        arrived = inbound_ids(&mut client_b, &proj_b).await;
        if arrived.len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    arrived.sort();
    assert_eq!(arrived, ["relay-held-2", "relay-live-1"]);

    // The sender's next retry learns from the relay that the message was delivered.
    let retry = client_a
        .call("orc.peer.retry_offline", json!({"force": true}))
        .await
        .unwrap();
    assert_eq!(retry["delivered"], 1, "{retry}");
    let status = client_a
        .call(
            "orc.peer.status",
            json!({"project_id": proj_a, "message_id": "relay-held-2"}),
        )
        .await
        .unwrap();
    assert_eq!(status["state"], "sent", "{status}");
    assert_eq!(inbound_ids(&mut client_b, &proj_b).await.len(), 2);

    // An older pairing has no relay device key: the sender is told to pair again at once,
    // instead of the message sitting in the queue.
    let old_device = pair_without_relay_key(&mut client_a, &relay.origin).await;
    let started = Instant::now();
    let err = send_and_approve(&mut client_a, "relay-old-4", &proj_a, &proj_b, &old_device)
        .await
        .unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(4));
    let rpc = err.rpc().expect("typed error");
    assert_eq!(
        rpc.data.as_ref().and_then(|d| d["code"].as_str()),
        Some("DEVICE.REPAIR_REQUIRED"),
        "{rpc:?}"
    );
    assert!(
        rpc.message.contains("Pair the two computers again"),
        "{rpc:?}"
    );

    // 3. A relay rejection reaches the sender at once, as a typed, plain-English error.
    relay.with(|s| s.reject_with = Some("ROUTING_MISMATCH"));
    let started = Instant::now();
    let err = send_and_approve(&mut client_a, "relay-reject-3", &proj_a, &proj_b, &device)
        .await
        .unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "a rejection must not wait for the ack timeout"
    );
    let rpc = err.rpc().expect("typed error");
    assert_eq!(
        rpc.data.as_ref().and_then(|d| d["code"].as_str()),
        Some("RELAY.ROUTING_MISMATCH"),
        "{rpc:?}"
    );
    assert!(
        rpc.message.contains("Pair the two computers again"),
        "{rpc:?}"
    );
    for banned in ["orchestrator", "daemon", "tammad", "brain"] {
        assert!(!rpc.message.to_lowercase().contains(banned), "{rpc:?}");
    }

    daemon_a.shutdown().await;
    daemon_b.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn revoke_tells_the_relay_at_once() {
    let relay = TestRelay::start().await;
    let home = Home::new();
    let daemon = start_fast(&home).await;
    let mut client = client(&daemon).await;
    sign_in_subject(&mut client, "usr_relay_001").await;
    let device = pair_without_relay_key(&mut client, &relay.origin).await;
    let handle = {
        let relay = relay.clone();
        let device = device.clone();
        let mut found = None;
        eventually("the host to register the device on the relay", || {
            found = relay.with(|s| {
                s.mailboxes
                    .iter()
                    .find(|(_, m)| m.allowlist.contains_key(&device) && m.synced)
                    .map(|(h, _)| h.clone())
            });
            found.is_some()
        })
        .await;
        found.unwrap()
    };
    client
        .call("device.revoke", json!({"deviceId": device}))
        .await
        .unwrap();
    // An explicit `allowlist.revoke`, not only the next allowlist sync.
    eventually("the relay to hear the revoke", || {
        relay.with(|s| s.mailboxes[&handle].revoked.contains(&device))
    })
    .await;
    assert!(!relay.knows_device(&handle, &device));
}

/// Pairs a phone over the relay and waits until the relay knows it: (relay handle, device id).
async fn relay_device(relay: &TestRelay, client: &mut Client) -> (String, String) {
    sign_in_subject(client, "usr_relay_001").await;
    let device = pair_without_relay_key(client, &relay.origin).await;
    let mut found = None;
    eventually("the host to register the device on the relay", || {
        found = relay.with(|s| {
            s.mailboxes
                .iter()
                .find(|(_, m)| m.allowlist.contains_key(&device) && m.synced)
                .map(|(h, _)| h.clone())
        });
        found.is_some()
    })
    .await;
    (found.unwrap(), device)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_revoke_is_sent_again() {
    let relay = TestRelay::start().await;
    let home = Home::new();
    let daemon = start_fast(&home).await;
    let mut client = client(&daemon).await;
    let (handle, device) = relay_device(&relay, &mut client).await;
    // The revoke and the allowlist sync after it are both lost.
    relay.with(|s| s.mailboxes.get_mut(&handle).unwrap().lose_control = 2);
    client
        .call("device.revoke", json!({"deviceId": device}))
        .await
        .unwrap();
    eventually("the host to send the revoke again", || {
        relay.with(|s| {
            let mb = &s.mailboxes[&handle];
            mb.lose_control == 0 && mb.revoked.contains(&device)
        })
    })
    .await;
    assert!(!relay.knows_device(&handle, &device));
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_route_does_not_hold_back_a_revoke() {
    let relay = TestRelay::start().await;
    let home = Home::new();
    let daemon = start_fast(&home).await;
    let mut client = client(&daemon).await;
    let (handle, device) = relay_device(&relay, &mut client).await;
    // Another device's frame takes 8 s to route (a slow command stand-in).
    let slow = tamma_saqr::keys::DeviceKeys::generate().device_id;
    tammad::ipc::delay_relay_routing_for_tests(&slow, 8_000);
    let header = tamma_saqr::envelope::FrameHeader {
        v: 1,
        host_id: handle.clone(),
        device_id: slow,
        frame_type: tamma_saqr::envelope::FrameType::Command,
        holdable: false,
        command_id: None,
        dedupe_key: None,
    };
    let frame = tamma_saqr::envelope::encode_envelope(&header, &[3, 0, 0]).unwrap();
    // The host routes it (and so waits): it decodes and names this host.
    assert_eq!(decode_envelope(&frame).unwrap().header.host_id, handle);
    let host = relay.with(|s| s.mailboxes[&handle].host.clone().unwrap());
    host.send(Message::binary(frame)).unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;

    let started = std::time::Instant::now();
    client
        .call("device.revoke", json!({"deviceId": device}))
        .await
        .unwrap();
    eventually("the relay to hear the revoke", || {
        relay.with(|s| s.mailboxes[&handle].revoked.contains(&device))
    })
    .await;
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "the revoke waited {:?} behind a slow route",
        started.elapsed()
    );
    daemon.shutdown().await;
}
