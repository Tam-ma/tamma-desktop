//! Adversarial tests for the mobile gateway: a phone ↔ `tammad` over a real loopback WebSocket
//! and over a fake Cloudflare relay. Drives the `tamma_saqr::client` reference client and also
//! crafts raw Noise records, DPoP proofs and relay envelopes the reference client never produces,
//! to break framing, pairing, the allowlist, replay, revocation and settings paths.
//! Attack surface: `docs/investigations/mobile-gateway-tests.md`.
#![allow(clippy::disallowed_types)]
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use ed25519_dalek::SigningKey;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use std::time::Duration;
use tamma_core::CommandId;
use tamma_saqr::backup::KdfParams;
use tamma_saqr::client::{htu, open_session, PairingClient, SessionClient};
use tamma_saqr::dpop::{
    ath_for, build_proof, jwk_thumbprint, verify_proof, ProofClaims, VerifyOptions,
};
use tamma_saqr::envelope::{
    decode_envelope, encode_envelope, FrameHeader, FrameType, MAX_FRAME_BYTES,
};
use tamma_saqr::keys::{DeviceKeys, HostKeyBundle};
use tamma_saqr::noise::{prologue, Initiator, Transport};
use tamma_saqr::qr::PairingQr;
use tamma_saqr::record::{
    encode_records, seal_frame, split_records, Reassembler, DEFAULT_REASSEMBLY_TIMEOUT_MS,
    MAX_APP_FRAME, MAX_CHUNK,
};
use tamma_saqr::sas::SasTranscript;
use tamma_saqr::util::{b64url, b64url_decode, now_ms, random_bytes, random_id};
use tamma_saqr::{codes, Clock};
use tammad::{Client, RunningDaemon};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::{
    accept_hdr_async, connect_async,
    tungstenite::{
        client::IntoClientRequest,
        handshake::server::{ErrorResponse, Request, Response},
        http::{HeaderValue, StatusCode},
        protocol::frame::{coding::Data, coding::OpCode, Frame},
        Error as WsError, Message,
    },
    MaybeTlsStream, WebSocketStream,
};

const SETTLE: Duration = Duration::from_millis(25);

type Offset = Arc<AtomicU64>;

/// The Saqr host clock: real time plus a test-controlled offset, so invitation expiry,
/// reassembly timeouts and rate-limit windows move without sleeping.
fn clock(offset: &Offset) -> Clock {
    let offset = offset.clone();
    Arc::new(move || now_ms() + offset.load(Ordering::SeqCst))
}

fn cid() -> String {
    CommandId::generate().to_string()
}

fn bytes(v: &Value) -> Vec<u8> {
    b64url_decode(v.as_str().unwrap()).unwrap()
}

fn noise_key(bundle: &HostKeyBundle) -> [u8; 32] {
    b64url_decode(&bundle.noise_key)
        .unwrap()
        .try_into()
        .unwrap()
}

fn port_of(url: &str) -> u16 {
    url.rsplit_once(':')
        .unwrap()
        .1
        .trim_end_matches("/saqr")
        .parse()
        .unwrap()
}

struct Harness {
    home: Home,
    daemon: RunningDaemon,
    ipc: Client,
    offset: Offset,
}

impl Harness {
    /// A daemon with the schedule ticker off, a fast backup KDF, the injectable Saqr clock and
    /// the LAN listener either off (`None`) or bound to 127.0.0.1 on `port`.
    async fn start(port: Option<u16>) -> Self {
        let home = Home::new();
        let offset = Arc::new(AtomicU64::new(0));
        let mut config = home.config();
        config.schedule_tick = None;
        config.saqr.backup_params = KdfParams::MIN;
        config.saqr.clock = clock(&offset);
        let daemon = tammad::start(config).await.unwrap();
        let ipc = client(&daemon).await;
        let mut h = Harness {
            home,
            daemon,
            ipc,
            offset,
        };
        if let Some(port) = port {
            h.call(
                "remote.config.set",
                json!({"lan": {"enabled": true, "bind": "127.0.0.1", "port": port}}),
            )
            .await;
        }
        h
    }

    fn now(&self) -> u64 {
        now_ms() + self.offset.load(Ordering::SeqCst)
    }

    fn advance(&self, ms: u64) {
        self.offset.fetch_add(ms, Ordering::SeqCst);
    }

    /// `Err(code)`: the Saqr dotted code when the daemon sent one, else the RPC error kind.
    async fn try_call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.ipc.call(method, params).await.map_err(|e| {
            e.rpc()
                .map(|r| {
                    r.data
                        .as_ref()
                        .and_then(|d| d["code"].as_str())
                        .map(str::to_owned)
                        .unwrap_or_else(|| {
                            r.kind()
                                .map(|k| format!("{k:?}"))
                                .unwrap_or_else(|| format!("rpc {}", r.code))
                        })
                })
                .unwrap_or_else(|| "CLIENT".to_owned())
        })
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        match self.try_call(method, params).await {
            Ok(v) => v,
            Err(code) => panic!("{method} failed: {code}"),
        }
    }

    async fn code(&mut self, method: &str, params: Value) -> String {
        self.try_call(method, params)
            .await
            .err()
            .unwrap_or_else(|| "ok".to_owned())
    }

    async fn status(&mut self) -> Value {
        self.call("remote.status", json!({})).await
    }

    async fn sessions(&mut self) -> u64 {
        self.status().await["sessions"].as_u64().unwrap()
    }

    async fn head(&mut self) -> u64 {
        self.call("daemon.status", json!({})).await["head"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap()
    }

    async fn bundle(&mut self) -> HostKeyBundle {
        serde_json::from_value(self.call("saqr.host.bundle", json!({})).await).unwrap()
    }

    /// The published LAN WebSocket URL, if the listener is up.
    async fn lan_route(&mut self) -> Option<String> {
        self.status().await["routes"]
            .as_array()?
            .iter()
            .find(|r| r["kind"] == "lan")
            .and_then(|r| r["address"].as_str())
            .filter(|a| !a.is_empty())
            .map(str::to_owned)
    }

    /// Waits until a LAN route is published (`up`) or withdrawn (`!up`); returns the URL.
    async fn wait_for_lan(&mut self, up: bool) -> String {
        tokio::time::timeout(WAIT, async {
            loop {
                match self.lan_route().await {
                    Some(url) if up => break url,
                    None if !up => break String::new(),
                    _ => tokio::time::sleep(SETTLE).await,
                }
            }
        })
        .await
        .expect("LAN route did not settle")
    }

    /// `device.pair.start` → (QR, bundle, reply).
    async fn qr(&mut self, params: Value) -> (PairingQr, HostKeyBundle, Value) {
        let started = self.call("device.pair.start", params).await;
        let qr = PairingQr::parse(started["uri"].as_str().unwrap(), self.now()).unwrap();
        let bundle = serde_json::from_value(started["bundle"].clone()).unwrap();
        (qr, bundle, started)
    }

    /// Sends a provisional pairing handshake (`op = 2`) over the LAN WebSocket gateway,
    /// temporarily enabling loopback LAN if it is currently disabled, and returns the pending
    /// request JSON from `device.pair.pending`.
    async fn pair_handshake_ws(&mut self, m1: &[u8], device_id: &str) -> (Vec<u8>, Value) {
        let prev_cfg = self.call("remote.config.get", json!({})).await;
        let had_lan = self.lan_route().await.is_some();
        let url = if let Some(u) = self.lan_route().await {
            u
        } else {
            let mut next_cfg = prev_cfg.clone();
            next_cfg["lan"] = json!({"enabled": true, "bind": "127.0.0.1", "port": 0});
            self.call("remote.config.set", next_cfg).await;
            self.wait_for_lan(true).await
        };
        let mut ws = Lan::connect(&url).await.unwrap();
        let m2 = ws.exchange(2, m1).await.unwrap();
        drop(ws);
        if !had_lan {
            self.call("remote.config.set", prev_cfg).await;
            self.wait_for_lan(false).await;
        }
        let pending = self.call("device.pair.pending", json!({})).await;
        let req = pending["pending"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["deviceId"] == device_id)
            .cloned()
            .expect("pending pairing request must exist");
        (m2, req)
    }

    /// Pairs `phone` through the real LAN WebSocket gateway (`op = 2`), compares SAS, and approves.
    async fn pair(&mut self, phone: &DeviceKeys) -> Value {
        let (qr, bundle, _) = self.qr(json!({})).await;
        let pairing = PairingClient::new(phone, qr, &bundle, "Adversarial Phone", "ios").unwrap();
        let (m1, init) = pairing.request(self.now()).unwrap();
        let (m2, req) = self.pair_handshake_ws(&m1, &phone.device_id).await;
        PairingClient::read_response(init, &m2).unwrap();
        assert_eq!(req["sas"], pairing.sas());
        self.call(
            "device.pair.approve",
            json!({"requestId": req["requestId"], "sas": pairing.sas()}),
        )
        .await
    }

    /// Every event in the store, oldest first.
    async fn store_events(&mut self) -> Vec<Value> {
        let mut out = Vec::new();
        let mut after = json!("0");
        loop {
            let page = self
                .call("events.replay", json!({"after_seq": after, "limit": 128}))
                .await;
            out.extend(page["events"].as_array().unwrap().iter().cloned());
            if page["has_more"] != true {
                return out;
            }
            after = page["next_after_seq"].clone();
        }
    }
}

type Lan = Ws<MaybeTlsStream<TcpStream>>;
type Relay = Ws<TcpStream>;

/// A WebSocket with the gateway's framing: one op per message, a reply repeats the op or is
/// `FF ‖ ASCII code`. Control frames are skipped; errors and EOF surface as `Err`.
struct Ws<S>(WebSocketStream<S>);

impl Lan {
    async fn connect(url: &str) -> Result<Self, WsError> {
        Ok(Ws(connect_async(url).await?.0))
    }
}

impl<S> Ws<S>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    async fn next(&mut self) -> Result<Message, String> {
        loop {
            return match tokio::time::timeout(WAIT, self.0.next()).await {
                Err(_) => Err("timeout".to_owned()),
                Ok(None) => Err("closed".to_owned()),
                Ok(Some(Err(e))) => Err(format!("error: {e}")),
                Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => continue,
                Ok(Some(Ok(m))) => Ok(m),
            };
        }
    }

    async fn send(&mut self, op: u8, body: &[u8]) {
        self.0
            .send(Message::binary([&[op], body].concat()))
            .await
            .unwrap();
    }

    async fn recv(&mut self, op: u8) -> Result<Vec<u8>, String> {
        match self.next().await? {
            Message::Binary(b) if b[0] == 255 => Err(String::from_utf8_lossy(&b[1..]).into_owned()),
            Message::Binary(b) => {
                assert_eq!(
                    b[0],
                    op,
                    "reply op mismatch: {}",
                    String::from_utf8_lossy(&b[1..])
                );
                Ok(b[1..].to_vec())
            }
            Message::Close(c) => Err(format!("closed: {c:?}")),
            m => panic!("unexpected frame: {m:?}"),
        }
    }

    async fn exchange(&mut self, op: u8, body: &[u8]) -> Result<Vec<u8>, String> {
        self.send(op, body).await;
        self.recv(op).await
    }

    /// The server must end the connection (close frame, reset or EOF) without sending data.
    async fn expect_closed(&mut self) {
        match self.next().await {
            Ok(Message::Binary(b)) => panic!("server sent op {} instead of closing", b[0]),
            Ok(_) => {}
            Err(e) => assert_ne!(e, "timeout", "server kept the connection open"),
        }
    }
}

/// Provisional pairing over the wire (op 02) → (requestId, phone SAS).
async fn wire_pair(
    ws: &mut Lan,
    bundle: &HostKeyBundle,
    qr: &PairingQr,
    phone: &DeviceKeys,
    label: &str,
    now: u64,
) -> Result<(String, String), String> {
    let pairing = PairingClient::new(phone, qr.clone(), bundle, label, "ios")
        .map_err(|e| e.code.to_owned())?;
    let (m1, init) = pairing.request(now).unwrap();
    let body = ws.exchange(2, &m1).await?;
    let reply = PairingClient::read_response(init, &body).map_err(|e| e.code.to_owned())?;
    Ok((
        reply["requestId"].as_str().unwrap().to_owned(),
        pairing.sas(),
    ))
}

async fn wire_session(
    ws: &mut Lan,
    bundle: &HostKeyBundle,
    phone: &DeviceKeys,
    now: u64,
) -> Result<SessionClient, String> {
    let (m1, pending) = open_session(phone, &bundle.host_id, noise_key(bundle), now, None).unwrap();
    let body = ws.exchange(3, &m1).await?;
    pending.finish(&body).map_err(|e| e.code.to_owned())
}

/// One command over the wire → the decrypted receipt.
async fn wire_cmd(
    ws: &mut Lan,
    s: &mut SessionClient,
    method: &str,
    params: Value,
    now: u64,
) -> Result<Value, String> {
    let wire = s.command(method, params, &cid(), now).unwrap();
    let body = ws.exchange(4, &wire).await?;
    s.read_reply(&body, now).map_err(|e| e.code.to_owned())
}

async fn cmd(ws: &mut Lan, s: &mut SessionClient, method: &str, params: Value, now: u64) -> Value {
    wire_cmd(ws, s, method, params, now)
        .await
        .unwrap_or_else(|e| panic!("{method} failed: {e}"))
}

/// A live session whose Noise transport is exposed so tests can craft records the reference
/// client never produces: stalled or oversized reassembly, bad flags, replayed proofs.
struct RawSession {
    transport: Transport,
    rx: Reassembler,
    nonce: String,
    ath: String,
    host_id: String,
    signing: SigningKey,
}

impl RawSession {
    async fn open(
        ws: &mut Lan,
        bundle: &HostKeyBundle,
        phone: &DeviceKeys,
        now: u64,
    ) -> Result<Self, String> {
        let jti = random_id::<16>();
        let proof = build_proof(
            phone.signing_key(),
            &ProofClaims {
                htm: "POST",
                htu: &htu(&bundle.host_id, "session"),
                now_ms: now,
                jti: &jti,
                nonce: None,
                ath: None,
            },
        );
        let payload = json!({"t": "session.open", "deviceId": phone.device_id, "dpop": proof});
        let mut init = Initiator::new(
            phone.noise_secret(),
            noise_key(bundle),
            &prologue(&bundle.host_id),
        );
        let m1 = init
            .write_message1(&serde_json::to_vec(&payload).unwrap())
            .unwrap();
        let m2 = ws.exchange(3, &m1).await?;
        let (grant, transport) = init.read_message2(&m2).map_err(|e| e.code.to_owned())?;
        let grant: Value = serde_json::from_slice(&grant).unwrap();
        let ath = ath_for(&transport.handshake_hash());
        Ok(RawSession {
            transport,
            rx: Reassembler::new(DEFAULT_REASSEMBLY_TIMEOUT_MS),
            nonce: grant["bindingNonce"].as_str().unwrap().to_owned(),
            ath,
            host_id: bundle.host_id.clone(),
            signing: phone.signing_key().clone(),
        })
    }

    /// A fresh channel-bound DPoP proof for the `rpc` endpoint, minted at `now`.
    fn proof(&self, now: u64) -> String {
        build_proof(
            &self.signing,
            &ProofClaims {
                htm: "POST",
                htu: &htu(&self.host_id, "rpc"),
                now_ms: now,
                jti: &random_id::<16>(),
                nonce: Some(&self.nonce),
                ath: Some(&self.ath),
            },
        )
    }

    /// A proof with caller-chosen bindings (to attack the verifier's checks one at a time).
    fn proof_with(&self, claims: ProofClaims<'_>) -> String {
        build_proof(&self.signing, &claims)
    }

    fn frame(&self, method: &str, params: Value, id: &str, proof: &str) -> Vec<u8> {
        serde_json::to_vec(
            &json!({"method": method, "params": params, "commandId": id, "dpop": proof}),
        )
        .unwrap()
    }

    fn records(&mut self, frame: &[u8]) -> Vec<u8> {
        encode_records(&seal_frame(&mut self.transport, frame).unwrap())
    }

    /// One authenticated record carrying an arbitrary flag byte and chunk.
    fn flag_record(&mut self, flag: u8, chunk: &[u8]) -> Vec<u8> {
        let mut plain = vec![flag];
        plain.extend_from_slice(chunk);
        encode_records(&[self.transport.encrypt(&plain).unwrap()])
    }

    /// `n` authenticated non-final records of the largest chunk, all buffered by the host.
    fn more(&mut self, n: usize) -> Vec<u8> {
        let mut wire = Vec::new();
        for _ in 0..n {
            let mut plain = vec![0u8; MAX_CHUNK + 1];
            plain[0] = 0;
            wire.extend(encode_records(&[self.transport.encrypt(&plain).unwrap()]));
        }
        wire
    }

    fn reply(&mut self, wire: &[u8], now: u64) -> Result<Value, String> {
        let mut out = None;
        for r in split_records(wire).unwrap() {
            out = self
                .rx
                .push(&mut self.transport, r, now)
                .map_err(|e| e.code.to_owned())?;
        }
        let frame = out.ok_or_else(|| "incomplete reply".to_owned())?;
        serde_json::from_slice(&frame).map_err(|e| e.to_string())
    }
}

/// A provisional pairing request with caller-chosen claims, to attack the host's pin checks.
fn crafted_request(
    bundle: &HostKeyBundle,
    qr: &PairingQr,
    phone: &DeviceKeys,
    invitation: &str,
    claimed_nfp: &str,
    claimed_jwk: [u8; 32],
    now: u64,
) -> (Vec<u8>, Initiator) {
    let nonce = "nonce0123456789";
    let jkt = jwk_thumbprint(&claimed_jwk);
    let ath = ath_for(
        SasTranscript {
            host_signing_fingerprint: &qr.host_signing_fingerprint,
            host_noise_fingerprint: &qr.host_noise_fingerprint,
            device_jkt: &jkt,
            device_noise_fingerprint: claimed_nfp,
            invitation,
            nonce,
        }
        .canonical()
        .as_bytes(),
    );
    let proof = build_proof(
        phone.signing_key(),
        &ProofClaims {
            htm: "POST",
            htu: &htu(&qr.host_id, "pair"),
            now_ms: now,
            jti: &random_id::<16>(),
            nonce: None,
            ath: Some(&ath),
        },
    );
    let payload = json!({
        "t": "pair.request", "invitation": invitation, "deviceId": phone.device_id, "label": "Crafted", "platform": "ios",
        "jwk": {"kty": "OKP", "crv": "Ed25519", "x": b64url(&claimed_jwk)},
        "noiseFingerprint": claimed_nfp, "nonce": nonce, "dpop": proof,
    });
    let mut init = Initiator::new(
        phone.noise_secret(),
        noise_key(bundle),
        &prologue(&qr.host_id),
    );
    (
        init.write_message1(&serde_json::to_vec(&payload).unwrap())
            .unwrap(),
        init,
    )
}

/// A mutation of a valid record stream, applied before it is sent.
type Mutation = Box<dyn Fn(&[u8]) -> Vec<u8>>;

// ------------------------------------------------------------------------------------
// LAN listener: unauthenticated input
// ------------------------------------------------------------------------------------

#[tokio::test]
async fn garbage_frames_before_authentication_are_refused_without_state_change() {
    let mut h = Harness::start(Some(0)).await;
    let url = h.wait_for_lan(true).await;
    let mut ws = Lan::connect(&url).await.unwrap();
    let head = h.head().await;

    // Unknown op bytes, op 1 with a body, empty packets and empty handshakes: an error reply,
    // never a close, never a panic.
    for (packet, expected) in [
        (vec![0x00], codes::FRAME_MALFORMED),
        (vec![0x05], codes::FRAME_MALFORMED),
        (vec![0x7f], codes::FRAME_MALFORMED),
        (vec![0xfe, 0x01], codes::FRAME_MALFORMED),
        (vec![0x01, 0x00], codes::FRAME_MALFORMED),
        (vec![], codes::FRAME_MALFORMED),
        (vec![0x02], codes::NOISE_HANDSHAKE),
        (vec![0x02, 0x00], codes::NOISE_HANDSHAKE),
        (vec![0x03], codes::NOISE_HANDSHAKE),
        (vec![0x03, 0x00], codes::NOISE_HANDSHAKE),
    ] {
        let op = packet.first().copied().unwrap_or(0);
        let body: &[u8] = if packet.is_empty() { &[] } else { &packet[1..] };
        ws.send(op, body).await;
        assert_eq!(
            ws.recv(op).await.unwrap_err(),
            expected,
            "packet {packet:02x?}"
        );
    }
    // Handshake bodies over the Noise limit are malformed before the pairing budget is touched.
    for op in [2, 3] {
        assert_eq!(
            ws.exchange(op, &vec![0u8; 70_000]).await.unwrap_err(),
            codes::FRAME_MALFORMED
        );
    }
    // Commands before any session.
    assert_eq!(
        ws.exchange(4, &[0, 1, 2]).await.unwrap_err(),
        codes::SESSION_UNKNOWN
    );
    // The same socket still serves the one unauthenticated success: the signed bundle.
    let bundle: HostKeyBundle =
        serde_json::from_slice(&ws.exchange(1, &[]).await.unwrap()).unwrap();
    assert!(!bundle.signature.is_empty());

    // Text and Close frames end the connection without a reply.
    ws.0.send(Message::text("hello")).await.unwrap();
    ws.expect_closed().await;
    let mut ws = Lan::connect(&url).await.unwrap();
    ws.0.send(Message::Close(None)).await.unwrap();
    ws.expect_closed().await;

    // No session, no pairing request, no store event; a fresh socket is served.
    let status = h.status().await;
    assert_eq!(status["sessions"], 0);
    assert_eq!(status["devices"]["pending"], 0);
    assert_eq!(status["devices"]["active"], 0);
    assert_eq!(h.head().await, head);
    let mut ws = Lan::connect(&url).await.unwrap();
    ws.exchange(1, &[]).await.unwrap();
    drop(ws);
    h.daemon.shutdown().await;
}

#[tokio::test]
async fn handshake_path_and_origin_are_enforced() {
    let mut h = Harness::start(Some(0)).await;
    let url = h.wait_for_lan(true).await;
    for wrong in [url.replace("/saqr", "/"), url.replace("/saqr", "/saqr/")] {
        match Lan::connect(&wrong).await {
            Err(WsError::Http(res)) => assert_eq!(res.status(), StatusCode::FORBIDDEN),
            Err(e) => panic!("{wrong}: {e}"),
            Ok(_) => panic!("{wrong}: upgraded"),
        }
    }
    // A browser-originated (cross-site) upgrade is refused even on the right path.
    let mut req = url.as_str().into_client_request().unwrap();
    req.headers_mut()
        .insert("Origin", HeaderValue::from_static("https://evil.example"));
    match connect_async(req).await {
        Err(WsError::Http(res)) => assert_eq!(res.status(), StatusCode::FORBIDDEN),
        Err(e) => panic!("{e}"),
        Ok(_) => panic!("cross-site upgrade accepted"),
    }
    let mut ws = Lan::connect(&url).await.unwrap();
    ws.exchange(1, &[]).await.unwrap();
    drop(ws);
    h.daemon.shutdown().await;
}

#[tokio::test]
async fn oversize_messages_are_rejected_and_the_listener_survives() {
    let mut h = Harness::start(Some(0)).await;
    let url = h.wait_for_lan(true).await;
    // Exactly 1 MiB is inside the cap: it reaches the packet parser (op 4 → no session).
    let mut ws = Lan::connect(&url).await.unwrap();
    let mut exact = vec![0u8; MAX_FRAME_BYTES];
    exact[0] = 4;
    let body = exact.split_off(1);
    assert_eq!(
        ws.exchange(4, &body).await.unwrap_err(),
        codes::SESSION_UNKNOWN
    );
    // One byte over: the socket is dropped without a reply.
    ws.0.send(Message::binary(vec![0u8; MAX_FRAME_BYTES + 1]))
        .await
        .ok();
    ws.expect_closed().await;
    // Fragmented messages are capped by their total size too.
    let mut ws = Lan::connect(&url).await.unwrap();
    let half = vec![0u8; MAX_FRAME_BYTES / 2 + 1];
    for (i, fin) in [(0usize, false), (1, false), (2, true)] {
        let opcode = if i == 0 {
            OpCode::Data(Data::Binary)
        } else {
            OpCode::Data(Data::Continue)
        };
        let _ =
            ws.0.send(Message::Frame(Frame::message(half.clone(), opcode, fin)))
                .await;
    }
    ws.expect_closed().await;
    // The listener keeps serving and nothing leaked into the session table.
    let mut ws = Lan::connect(&url).await.unwrap();
    ws.exchange(1, &[]).await.unwrap();
    assert_eq!(h.sessions().await, 0);
    drop(ws);
    h.daemon.shutdown().await;
}

#[tokio::test]
async fn connection_cap_refuses_the_65th_socket_until_slots_free() {
    let mut h = Harness::start(Some(0)).await;
    let url = h.wait_for_lan(true).await;
    let mut sockets = Vec::new();
    for i in 0..64 {
        sockets.push(
            Lan::connect(&url)
                .await
                .unwrap_or_else(|e| panic!("socket {i}: {e}")),
        );
    }
    let err = Lan::connect(&url)
        .await
        .err()
        .expect("the 65th socket must be refused");
    assert!(
        matches!(
            err,
            WsError::Io(_) | WsError::Protocol(_) | WsError::ConnectionClosed | WsError::Http(_)
        ),
        "{err}"
    );
    // Freed slots are reused once the server reaps the closed connections.
    drop(sockets);
    let mut ws = tokio::time::timeout(WAIT, async {
        loop {
            match Lan::connect(&url).await {
                Ok(ws) => break ws,
                Err(_) => tokio::time::sleep(SETTLE).await,
            }
        }
    })
    .await
    .expect("slots were not freed");
    ws.exchange(1, &[]).await.unwrap();
    drop(ws);
    h.daemon.shutdown().await;
}

// ------------------------------------------------------------------------------------
// Live sessions: record framing
// ------------------------------------------------------------------------------------

#[tokio::test]
async fn truncated_and_garbled_records_tear_the_session_down() {
    let mut h = Harness::start(Some(0)).await;
    let url = h.wait_for_lan(true).await;
    let phone = DeviceKeys::generate();
    h.pair(&phone).await;
    let bundle = h.bundle().await;
    let now = h.now();
    let mut ws = Lan::connect(&url).await.unwrap();

    // Every malformed or unauthenticatable record stream is refused and ends the session:
    // the following valid command then fails with SESSION.UNKNOWN.
    let cases: Vec<(Mutation, &str)> = vec![
        (Box::new(|_| vec![0, 5, 1]), codes::FRAME_MALFORMED), // declared length past the end
        (
            Box::new(|g| g[..g.len() - 1].to_vec()),
            codes::FRAME_MALFORMED,
        ), // last record truncated
        (
            Box::new(|g| [g, &[0u8][..]].concat()),
            codes::FRAME_MALFORMED,
        ), // trailing lone byte
        (Box::new(|_| vec![0, 0]), codes::NOISE_DECRYPT),      // zero-length record
        (
            Box::new(|_| [vec![0, 16], vec![0u8; 16]].concat()),
            codes::NOISE_DECRYPT,
        ), // garbage ciphertext
        (
            Box::new(|g| {
                let mut g = g.to_vec();
                g[3] ^= 0x80;
                g
            }),
            codes::NOISE_DECRYPT,
        ), // flipped bit
    ];
    for (make, expected) in &cases {
        let mut s = RawSession::open(&mut ws, &bundle, &phone, now)
            .await
            .unwrap();
        let good = s.records(&s.frame("remote.ping", json!({}), &cid(), &s.proof(now)));
        assert_eq!(ws.exchange(4, &make(&good)).await.unwrap_err(), *expected);
        assert_eq!(
            ws.exchange(4, &good).await.unwrap_err(),
            codes::SESSION_UNKNOWN,
            "session must be torn down after {expected}"
        );
    }
    // Authenticated records with bad content: unknown flag, empty record, non-JSON frame.
    for (record, expected) in [
        (None, codes::FRAME_MALFORMED),        // flag 0x07
        (Some(true), codes::FRAME_MALFORMED),  // empty plaintext
        (Some(false), codes::FRAME_MALFORMED), // non-JSON final frame
    ] {
        let mut s = RawSession::open(&mut ws, &bundle, &phone, now)
            .await
            .unwrap();
        let wire = match record {
            None => s.flag_record(0x07, b"payload"),
            Some(true) => s.flag_record(0x01, b""),
            Some(false) => s.flag_record(0x01, b"\xff\xfe not json"),
        };
        assert_eq!(ws.exchange(4, &wire).await.unwrap_err(), expected);
        assert_eq!(
            ws.exchange(4, &wire).await.unwrap_err(),
            codes::SESSION_UNKNOWN
        );
    }
    // Validation failures that are not transport faults keep the session: non-object frames,
    // missing or malformed ids, unknown methods, bad proofs.
    let mut s = RawSession::open(&mut ws, &bundle, &phone, now)
        .await
        .unwrap();
    let head = h.head().await;
    let proof = s.proof(now);
    for (frame, expected) in [
        (b"[1,2,3]".to_vec(), codes::INVALID_PARAMS),
        (
            serde_json::to_vec(&json!({"method": "remote.ping", "dpop": proof})).unwrap(),
            codes::INVALID_PARAMS,
        ),
        (
            s.frame("remote.ping", json!({}), "x", &proof),
            codes::INVALID_PARAMS,
        ),
        (
            s.frame("daemon.shutdown", json!({}), &cid(), &proof),
            codes::METHOD_FORBIDDEN,
        ),
        (
            s.frame("remote.ping", json!({}), &cid(), "not a proof"),
            codes::DPOP_MALFORMED,
        ),
    ] {
        assert_eq!(
            ws.exchange(4, &s.records(&frame)).await.unwrap_err(),
            expected
        );
    }
    let wire = s.records(&s.frame("remote.ping", json!({}), &cid(), &s.proof(now)));
    let body = ws.exchange(4, &wire).await.unwrap();
    assert_eq!(s.reply(&body, now).unwrap()["status"], "committed");
    assert_eq!(h.sessions().await, 1);
    assert_eq!(h.head().await, head, "nothing was executed or committed");
    drop(ws);
    h.daemon.shutdown().await;
}

#[tokio::test]
async fn reassembled_frames_beyond_one_mib_are_rejected() {
    let mut h = Harness::start(Some(0)).await;
    let url = h.wait_for_lan(true).await;
    let phone = DeviceKeys::generate();
    h.pair(&phone).await;
    let bundle = h.bundle().await;
    let now = h.now();
    let mut ws = Lan::connect(&url).await.unwrap();
    let mut s = RawSession::open(&mut ws, &bundle, &phone, now)
        .await
        .unwrap();
    // Fifteen full records fit under the 1 MiB message cap and are acknowledged as pending;
    // the sixteenth chunk still fits the frame cap; the seventeenth does not.
    let first = s.more(15);
    assert!(first.len() < MAX_FRAME_BYTES);
    assert!(
        ws.exchange(4, &first).await.unwrap().is_empty(),
        "partial frames are pending, not errors"
    );
    assert!(ws.exchange(4, &s.more(1)).await.unwrap().is_empty());
    const { assert!(16 * MAX_CHUNK <= MAX_APP_FRAME && 17 * MAX_CHUNK > MAX_APP_FRAME) };
    assert_eq!(
        ws.exchange(4, &s.more(1)).await.unwrap_err(),
        codes::FRAME_TOO_LARGE
    );
    assert_eq!(
        h.sessions().await,
        0,
        "the oversized frame tore the session down"
    );
    assert_eq!(
        ws.exchange(4, &s.more(1)).await.unwrap_err(),
        codes::SESSION_UNKNOWN
    );
    drop(ws);
    h.daemon.shutdown().await;
}

#[tokio::test]
async fn stalled_reassembly_times_out() {
    let mut h = Harness::start(Some(0)).await;
    let url = h.wait_for_lan(true).await;
    let phone = DeviceKeys::generate();
    h.pair(&phone).await;
    let bundle = h.bundle().await;
    let now = h.now();
    let mut ws = Lan::connect(&url).await.unwrap();
    let mut s = RawSession::open(&mut ws, &bundle, &phone, now)
        .await
        .unwrap();
    assert!(ws.exchange(4, &s.more(1)).await.unwrap().is_empty());
    h.advance(DEFAULT_REASSEMBLY_TIMEOUT_MS + 1);
    assert_eq!(
        ws.exchange(4, &s.more(1)).await.unwrap_err(),
        codes::FRAME_TIMEOUT
    );
    assert_eq!(
        ws.exchange(4, &s.more(1)).await.unwrap_err(),
        codes::SESSION_UNKNOWN
    );
    // A fresh handshake on the same socket works at the new time.
    let now = h.now();
    let mut s = RawSession::open(&mut ws, &bundle, &phone, now)
        .await
        .unwrap();
    let wire = s.records(&s.frame("remote.ping", json!({}), &cid(), &s.proof(now)));
    let r = s.reply(&ws.exchange(4, &wire).await.unwrap(), now).unwrap();
    assert_eq!(r["status"], "committed");
    drop(ws);
    h.daemon.shutdown().await;
}

// ------------------------------------------------------------------------------------
// Allowlist
// ------------------------------------------------------------------------------------

#[tokio::test]
async fn remote_allowlist_refuses_every_local_or_terminal_method() {
    let mut h = Harness::start(Some(0)).await;
    let url = h.wait_for_lan(true).await;
    let (a, b, c) = (
        DeviceKeys::generate(),
        DeviceKeys::generate(),
        DeviceKeys::generate(),
    );
    h.pair(&a).await;
    h.pair(&b).await;
    // A genuine pending request that a remote approve must not settle.
    let (qr, bundle, _) = h.qr(json!({})).await;
    let pending = PairingClient::new(&c, qr, &bundle, "Pending", "ios").unwrap();
    let (m1, init) = pending.request(h.now()).unwrap();
    drop(init);
    let pending_id = h.pair_handshake_ws(&m1, &c.device_id).await.1["requestId"]
        .as_str()
        .unwrap()
        .to_owned();

    let mut wa = Lan::connect(&url).await.unwrap();
    let mut wb = Lan::connect(&url).await.unwrap();
    let now = h.now();
    let mut sa = wire_session(&mut wa, &bundle, &a, now).await.unwrap();
    let mut sb = wire_session(&mut wb, &bundle, &b, now).await.unwrap();
    let head = h.head().await;
    let config = h.call("remote.config.get", json!({})).await;
    let threads = h.call("thread.list", json!({})).await["threads"]
        .as_array()
        .map(Vec::len);

    let forbidden = [
        "device.pair.approve",
        "device.pair.reject",
        "device.pair.start",
        "device.pair.pending",
        "device.revoke",
        "remote.config.get",
        "remote.config.set",
        "remote.route.select",
        "remote.pair.handshake",
        "remote.session.open",
        "remote.frame",
        "remote.envelope.ingest",
        "remote.wake.hint",
        "remote.status",
        "saqr.status",
        "saqr.host.bundle",
        "backup.export",
        "backup.restore",
        "config.set_local",
        "config.resolve",
        "config.reset_section",
        "command.submit",
        "events.replay",
        "events.subscribe",
        "events.unsubscribe",
        "daemon.shutdown",
        "daemon.status",
        "provider.account.credential.set",
        "governance.dial.set",
        "brain.configure",
        "thread.create",
        "thread.send",
        "thread.steer",
        "thread.interrupt",
        "orc.chat",
        "task.inbox",
        "workflow.status",
        "worktree.diff",
        "remote.ping ",
        "REMOTE.PING",
        "remote.ping\u{0}",
        "",
        "remote..ping",
        "remote.ping.extra",
        "device.revoke/../remote.ping",
    ];
    for method in forbidden {
        let params = match method {
            "device.pair.approve" | "device.pair.reject" => {
                json!({"requestId": pending_id, "sas": "0000"})
            }
            "device.revoke" => json!({"deviceId": b.device_id}),
            "remote.config.set" => json!({"lan": {"enabled": false}}),
            "config.set_local" => json!({"path": "remote.lan.enabled", "value": false}),
            _ => json!({}),
        };
        assert_eq!(
            wire_cmd(&mut wa, &mut sa, method, params, now)
                .await
                .unwrap_err(),
            codes::METHOD_FORBIDDEN,
            "{method:?}"
        );
    }
    for method in [
        "pty.write",
        "pty.lease.acquire",
        "terminal.open",
        "shell.exec",
        "tty.read",
        "workspace.pty.spawn",
        "PTY.lease.acquire",
        "Terminal.Open",
        "x.pty.y",
        "a.pty",
        "device.list.pty",
    ] {
        assert_eq!(
            wire_cmd(&mut wa, &mut sa, method, json!({}), now)
                .await
                .unwrap_err(),
            codes::PTY_FORBIDDEN,
            "{method}"
        );
    }
    // Sender and mode overrides never reach the thread runtime.
    for params in [
        json!({"thread_id": "t", "text": "hi", "agent_token": "forged"}),
        json!({"thread_id": "t", "text": "hi", "mode": "yolo"}),
        json!({"text": "hi", "agent_token": "forged"}),
        json!({"text": "hi", "mode": "restart"}),
        // Choosing the account, model or options for a turn is Desktop's alone.
        json!({"text": "hi", "model": {"instance_id": "work", "model": "opus"}}),
        json!({"text": "hi", "options": {"fast_mode": true}}),
    ] {
        assert_eq!(
            wire_cmd(&mut wa, &mut sa, "orc.prompt", params.clone(), now)
                .await
                .unwrap_err(),
            codes::COMMAND_FAILED,
            "{params}"
        );
    }
    assert_eq!(
        wire_cmd(
            &mut wa,
            &mut sa,
            "thread.read",
            json!({"thread_id": "t", "agent_token": "forged"}),
            now
        )
        .await
        .unwrap_err(),
        codes::COMMAND_FAILED
    );

    // Nothing changed: the request is still pending, B is still paired and live, the listener
    // is still enabled, no thread appeared, nothing was committed, and A's session survived.
    assert_eq!(
        h.call("device.pair.pending", json!({})).await["pending"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        cmd(&mut wb, &mut sb, "remote.ping", json!({}), now).await["result"]["ok"],
        true
    );
    assert_eq!(
        cmd(&mut wa, &mut sa, "remote.ping", json!({}), now).await["result"]["ok"],
        true
    );
    assert_eq!(h.call("remote.config.get", json!({})).await, config);
    assert_eq!(
        h.call("thread.list", json!({})).await["threads"]
            .as_array()
            .map(Vec::len),
        threads
    );
    assert_eq!(h.head().await, head);
    assert_eq!(h.lan_route().await.as_deref(), Some(url.as_str()));
    drop((wa, wb));
    h.daemon.shutdown().await;
}

// ------------------------------------------------------------------------------------
// Pairing
// ------------------------------------------------------------------------------------

fn other_sas(sas: &str) -> String {
    if sas == "0000" {
        "0001".to_owned()
    } else {
        "0000".to_owned()
    }
}

/// A `session.open` handshake whose Noise key is `phone`'s but whose DPoP proof is signed by
/// `signing` and bound to `endpoint`'s htu.
fn crafted_session(
    bundle: &HostKeyBundle,
    phone: &DeviceKeys,
    signing: &SigningKey,
    endpoint: &str,
    now: u64,
) -> (Vec<u8>, Initiator) {
    let proof = build_proof(
        signing,
        &ProofClaims {
            htm: "POST",
            htu: &htu(&bundle.host_id, endpoint),
            now_ms: now,
            jti: &random_id::<16>(),
            nonce: None,
            ath: None,
        },
    );
    let payload = json!({"t": "session.open", "deviceId": phone.device_id, "dpop": proof});
    let mut init = Initiator::new(
        phone.noise_secret(),
        noise_key(bundle),
        &prologue(&bundle.host_id),
    );
    (
        init.write_message1(&serde_json::to_vec(&payload).unwrap())
            .unwrap(),
        init,
    )
}

#[tokio::test]
async fn expired_invitation_is_refused() {
    let mut h = Harness::start(Some(0)).await;
    let url = h.wait_for_lan(true).await;
    let bundle = h.bundle().await;
    let phone = DeviceKeys::generate();
    let mut ws = Lan::connect(&url).await.unwrap();
    // Ten seconds is the floor.
    let (_, _, started) = h.qr(json!({"ttlMs": 1000})).await;
    assert_eq!(started["ttlMs"], json!(10_000));
    // A code that expired on the host clock before the handshake.
    let (qr, _, _) = h.qr(json!({"ttlMs": 10_000})).await;
    h.advance(10_001);
    assert_eq!(
        wire_pair(&mut ws, &bundle, &qr, &phone, "Late", h.now())
            .await
            .unwrap_err(),
        codes::INVITATION_EXPIRED
    );
    assert!(h.call("device.pair.pending", json!({})).await["pending"]
        .as_array()
        .unwrap()
        .is_empty());
    // A request that was pending when its code expired cannot be approved either.
    let (qr, _, _) = h.qr(json!({"ttlMs": 10_000})).await;
    let (request, sas) = wire_pair(&mut ws, &bundle, &qr, &phone, "Waiting", h.now())
        .await
        .unwrap();
    h.advance(10_001);
    assert_eq!(
        h.code(
            "device.pair.approve",
            json!({"requestId": request, "sas": sas})
        )
        .await,
        codes::INVITATION_EXPIRED
    );
    assert!(
        h.call("device.pair.pending", json!({})).await["pending"]
            .as_array()
            .unwrap()
            .is_empty(),
        "expired requests leave the queue"
    );
    assert_eq!(h.status().await["devices"]["active"], 0);
    drop(ws);
    h.daemon.shutdown().await;
}

#[tokio::test]
async fn invitation_is_single_use_and_pins_are_enforced() {
    let mut h = Harness::start(Some(0)).await;
    let url = h.wait_for_lan(true).await;
    let (a, b) = (DeviceKeys::generate(), DeviceKeys::generate());
    let (qr, bundle, _) = h.qr(json!({})).await;
    let mut ws = Lan::connect(&url).await.unwrap();
    let now = h.now();
    // Unknown invitation.
    let (m1, init) = crafted_request(
        &bundle,
        &qr,
        &a,
        &random_id::<18>(),
        &a.noise_fingerprint(),
        a.signing_public(),
        now,
    );
    drop(init);
    assert_eq!(
        ws.exchange(2, &m1).await.unwrap_err(),
        codes::INVITATION_UNKNOWN
    );
    // The Noise static must match the fingerprint the request claims.
    let (m1, init) = crafted_request(
        &bundle,
        &qr,
        &a,
        &qr.invitation,
        &b.noise_fingerprint(),
        a.signing_public(),
        now,
    );
    drop(init);
    assert_eq!(
        ws.exchange(2, &m1).await.unwrap_err(),
        codes::PAIRING_KEY_MISMATCH
    );
    // The DPoP key must match the JWK the request claims.
    let (m1, init) = crafted_request(
        &bundle,
        &qr,
        &a,
        &qr.invitation,
        &a.noise_fingerprint(),
        b.signing_public(),
        now,
    );
    drop(init);
    assert_eq!(
        ws.exchange(2, &m1).await.unwrap_err(),
        codes::DPOP_KEY_MISMATCH
    );
    assert!(h.call("device.pair.pending", json!({})).await["pending"]
        .as_array()
        .unwrap()
        .is_empty());
    // A legitimate request is pending; sending the very same bytes again is a DPoP replay.
    let pairing = PairingClient::new(&a, qr.clone(), &bundle, "A", "ios").unwrap();
    let (m1, init) = pairing.request(now).unwrap();
    let reply = PairingClient::read_response(init, &ws.exchange(2, &m1).await.unwrap()).unwrap();
    let request = reply["requestId"].as_str().unwrap().to_owned();
    assert_eq!(ws.exchange(2, &m1).await.unwrap_err(), codes::DPOP_REPLAY);
    assert_eq!(
        h.call("device.pair.pending", json!({})).await["pending"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // Approval consumes the code: every later handshake on it is refused, for anyone.
    h.call(
        "device.pair.approve",
        json!({"requestId": request, "sas": pairing.sas()}),
    )
    .await;
    assert_eq!(
        wire_pair(&mut ws, &bundle, &qr, &b, "B", now)
            .await
            .unwrap_err(),
        codes::INVITATION_USED
    );
    assert_eq!(
        wire_pair(&mut ws, &bundle, &qr, &a, "A again", now)
            .await
            .unwrap_err(),
        codes::INVITATION_USED
    );
    // A paired device cannot pair again, even on a fresh code.
    let (qr2, _, _) = h.qr(json!({})).await;
    assert_eq!(
        wire_pair(&mut ws, &bundle, &qr2, &a, "A again", now)
            .await
            .unwrap_err(),
        codes::ALREADY_PAIRED
    );
    // The phone pins the host before sending anything: a tampered QR fingerprint or another
    // host's bundle fails locally.
    let mut tampered = qr2.clone();
    tampered.host_noise_fingerprint = b.noise_fingerprint();
    assert_eq!(
        PairingClient::new(&b, tampered, &bundle, "B", "ios")
            .unwrap_err()
            .code,
        codes::BUNDLE_INVALID
    );
    let other = HostKeyBundle {
        host_id: "host_0123456789abcdef".into(),
        ..bundle.clone()
    };
    assert_eq!(
        PairingClient::new(&b, qr2, &other, "B", "ios")
            .unwrap_err()
            .code,
        codes::BUNDLE_INVALID
    );
    drop(ws);
    h.daemon.shutdown().await;
}

#[tokio::test]
async fn second_pairing_on_one_invitation_is_superseded() {
    let mut h = Harness::start(Some(0)).await;
    let url = h.wait_for_lan(true).await;
    let (a, b, c) = (
        DeviceKeys::generate(),
        DeviceKeys::generate(),
        DeviceKeys::generate(),
    );
    let (qr, bundle, _) = h.qr(json!({})).await;
    let mut ws = Lan::connect(&url).await.unwrap();
    let now = h.now();
    // The same phone twice and another phone on one code: three pending requests.
    let (r1, sas1) = wire_pair(&mut ws, &bundle, &qr, &a, "A", now)
        .await
        .unwrap();
    let (r2, _) = wire_pair(&mut ws, &bundle, &qr, &a, "A again", now)
        .await
        .unwrap();
    let (r3, sas3) = wire_pair(&mut ws, &bundle, &qr, &b, "B", now)
        .await
        .unwrap();
    assert_eq!(
        h.call("device.pair.pending", json!({})).await["pending"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    // Approving one consumes the code and supersedes the siblings; they can no longer be decided.
    h.call("device.pair.approve", json!({"requestId": r1, "sas": sas1}))
        .await;
    assert_eq!(
        h.code("device.pair.approve", json!({"requestId": r2}))
            .await,
        codes::NOT_PENDING
    );
    assert_eq!(
        h.code("device.pair.approve", json!({"requestId": r3, "sas": sas3}))
            .await,
        codes::NOT_PENDING
    );
    assert_eq!(
        h.code("device.pair.reject", json!({"requestId": r3})).await,
        codes::NOT_PENDING
    );
    assert_eq!(h.status().await["devices"]["active"], 1);
    // The superseded phone is not a device and cannot open a session; the approved one can.
    assert_eq!(
        wire_session(&mut ws, &bundle, &b, now).await.unwrap_err(),
        codes::DEVICE_UNKNOWN
    );
    assert!(wire_session(&mut ws, &bundle, &a, now).await.is_ok());
    // Five handshakes per code, then PAIRING.RATE_LIMITED.
    let (qr, bundle, _) = h.qr(json!({})).await;
    for i in 0..5 {
        wire_pair(&mut ws, &bundle, &qr, &c, "C", now)
            .await
            .unwrap_or_else(|e| panic!("attempt {i}: {e}"));
    }
    assert_eq!(
        wire_pair(&mut ws, &bundle, &qr, &c, "C", now)
            .await
            .unwrap_err(),
        codes::PAIRING_RATE_LIMITED
    );
    drop(ws);
    h.daemon.shutdown().await;
}

#[tokio::test]
async fn session_before_approval_is_pending_then_rejected() {
    let mut h = Harness::start(Some(0)).await;
    let url = h.wait_for_lan(true).await;
    let (a, b, c) = (
        DeviceKeys::generate(),
        DeviceKeys::generate(),
        DeviceKeys::generate(),
    );
    let bundle = h.bundle().await;
    let mut ws = Lan::connect(&url).await.unwrap();
    let now = h.now();
    // Unknown device.
    assert_eq!(
        wire_session(&mut ws, &bundle, &a, now).await.unwrap_err(),
        codes::DEVICE_UNKNOWN
    );
    // Pending → PAIRING.PENDING; after approval a verified grant and a working command.
    let (ra, sas_a) = wire_pair(&mut ws, &bundle, &h.qr(json!({})).await.0, &a, "A", now)
        .await
        .unwrap();
    assert_eq!(
        wire_session(&mut ws, &bundle, &a, now).await.unwrap_err(),
        codes::PAIRING_PENDING
    );
    h.call(
        "device.pair.approve",
        json!({"requestId": ra, "sas": sas_a}),
    )
    .await;
    let mut sa = wire_session(&mut ws, &bundle, &a, now).await.unwrap();
    assert_eq!(
        cmd(&mut ws, &mut sa, "remote.ping", json!({}), now).await["result"]["ok"],
        true
    );
    // Rejected → PAIRING.REJECTED; the same phone may start over on a fresh code.
    let (rb, _) = wire_pair(&mut ws, &bundle, &h.qr(json!({})).await.0, &b, "B", now)
        .await
        .unwrap();
    h.call("device.pair.reject", json!({"requestId": rb})).await;
    assert_eq!(
        wire_session(&mut ws, &bundle, &b, now).await.unwrap_err(),
        codes::PAIRING_REJECTED
    );
    let (rb2, sas_b) = wire_pair(&mut ws, &bundle, &h.qr(json!({})).await.0, &b, "B", now)
        .await
        .unwrap();
    h.call(
        "device.pair.approve",
        json!({"requestId": rb2, "sas": sas_b}),
    )
    .await;
    assert!(wire_session(&mut ws, &bundle, &b, now).await.is_ok());
    // A SAS mismatch at approval closes that request; the code itself stays usable for a re-run.
    let (qr3, _, _) = h.qr(json!({})).await;
    let (rc, sas_c) = wire_pair(&mut ws, &bundle, &qr3, &c, "C", now)
        .await
        .unwrap();
    assert_eq!(
        h.code(
            "device.pair.approve",
            json!({"requestId": rc, "sas": other_sas(&sas_c)})
        )
        .await,
        codes::SAS_MISMATCH
    );
    assert_eq!(
        wire_session(&mut ws, &bundle, &c, now).await.unwrap_err(),
        codes::PAIRING_REJECTED
    );
    let (rc2, sas_c2) = wire_pair(&mut ws, &bundle, &qr3, &c, "C again", now)
        .await
        .unwrap();
    h.call(
        "device.pair.approve",
        json!({"requestId": rc2, "sas": sas_c2}),
    )
    .await;
    assert!(wire_session(&mut ws, &bundle, &c, now).await.is_ok());
    // The session Noise static must be the approved one, even for the right device id.
    let impostor =
        DeviceKeys::from_seeds(&a.device_id, &random_bytes::<32>(), &random_bytes::<32>());
    assert_eq!(
        wire_session(&mut ws, &bundle, &impostor, now)
            .await
            .unwrap_err(),
        codes::DEVICE_KEY_MISMATCH
    );
    // The session proof must come from the device key and be bound to the session endpoint.
    let (m1, _) = crafted_session(&bundle, &a, b.signing_key(), "session", now);
    assert_eq!(
        ws.exchange(3, &m1).await.unwrap_err(),
        codes::DPOP_KEY_MISMATCH
    );
    let (m1, _) = crafted_session(&bundle, &a, a.signing_key(), "rpc", now);
    assert_eq!(ws.exchange(3, &m1).await.unwrap_err(), codes::DPOP_HTU);
    // Op 03 replay → DPOP.REPLAY; the open session survives it.
    let (m1, pending) = open_session(&a, &bundle.host_id, noise_key(&bundle), now, None).unwrap();
    let body = ws.exchange(3, &m1).await.unwrap();
    let mut sa2 = pending.finish(&body).unwrap();
    assert_eq!(ws.exchange(3, &m1).await.unwrap_err(), codes::DPOP_REPLAY);
    assert_eq!(
        h.sessions().await,
        1,
        "a new session on the same socket replaced the previous one"
    );
    assert_eq!(
        cmd(&mut ws, &mut sa2, "remote.ping", json!({}), now).await["result"]["ok"],
        true
    );
    drop((ws, sa));
    h.daemon.shutdown().await;
}

/// Review of #580 (round 6, the shepherd's call): unreadable handshakes from one address are
/// budgeted on their own. Past thirty a minute, that address's handshakes are refused before any
/// Noise work, a well-formed pairing request included, and nothing reaches the pairing flow.
#[tokio::test]
async fn a_flood_of_unreadable_handshakes_from_one_address_is_refused_unread() {
    let mut h = Harness::start(Some(0)).await;
    let url = h.wait_for_lan(true).await;
    let bundle = h.bundle().await;
    let mut ws = Lan::connect(&url).await.unwrap();
    for i in 0..30 {
        assert_eq!(
            ws.exchange(2, &[0u8; 8]).await.unwrap_err(),
            codes::NOISE_HANDSHAKE,
            "garbage {i}"
        );
    }
    // A new connection from the same address is the same source.
    let mut again = Lan::connect(&url).await.unwrap();
    for op in [2, 3] {
        assert_eq!(
            again.exchange(op, &[0u8; 8]).await.unwrap_err(),
            codes::RATE_LIMITED
        );
    }
    let phone = DeviceKeys::generate();
    let (qr, _, _) = h.qr(json!({})).await;
    assert_eq!(
        wire_pair(&mut again, &bundle, &qr, &phone, "Cut off", h.now())
            .await
            .unwrap_err(),
        codes::RATE_LIMITED
    );
    assert_eq!(
        h.call("device.pair.pending", json!({})).await["pending"]
            .as_array()
            .unwrap()
            .len(),
        0,
        "a request refused unread reached the pairing flow"
    );
    drop((ws, again));
    h.daemon.shutdown().await;
}

/// Review of #580 (round 7): the per-address budget counts only handshakes the Noise layer could
/// not read. A handshake it can read, from a device that is not paired, costs the host the same
/// Noise work plus a database lookup, and is answered `DEVICE.UNKNOWN` without spending anything:
/// anyone on the LAN who builds one (the host's public key is in its QR and its mDNS record)
/// bypasses the budget. Sixty of them from one address: at most thirty are answered.
#[tokio::test]
async fn rev580r7_readable_session_opens_from_unknown_devices_are_budgeted_per_address() {
    let mut h = Harness::start(Some(0)).await;
    let url = h.wait_for_lan(true).await;
    let bundle = h.bundle().await;
    let mut ws = Lan::connect(&url).await.unwrap();
    let now = h.now();
    let mut answered = 0;
    for _ in 0..60 {
        let stranger = DeviceKeys::generate();
        match wire_session(&mut ws, &bundle, &stranger, now).await {
            Err(code) if code == codes::RATE_LIMITED => {}
            Err(code) => {
                assert_eq!(code, codes::DEVICE_UNKNOWN);
                answered += 1;
            }
            Ok(_) => panic!("an unpaired device opened a session"),
        }
    }
    assert!(
        answered <= 30,
        "{answered} of 60 session opens from unpaired devices were worked on, one address"
    );
    drop(ws);
    h.daemon.shutdown().await;
}

/// Review of #580 (round 7): the same for a well-formed pairing request that names no invitation
/// (`INVITATION.UNKNOWN`, which by design spends none of the pairing budget).
#[tokio::test]
async fn rev580r7_readable_pair_requests_naming_no_invitation_are_budgeted_per_address() {
    let mut h = Harness::start(Some(0)).await;
    let url = h.wait_for_lan(true).await;
    let (qr, bundle, _) = h.qr(json!({})).await;
    let mut ws = Lan::connect(&url).await.unwrap();
    let now = h.now();
    let mut answered = 0;
    for _ in 0..60 {
        let a = DeviceKeys::generate();
        let (m1, init) = crafted_request(
            &bundle,
            &qr,
            &a,
            &random_id::<18>(),
            &a.noise_fingerprint(),
            a.signing_public(),
            now,
        );
        drop(init);
        match ws.exchange(2, &m1).await.unwrap_err().as_str() {
            c if c == codes::RATE_LIMITED => {}
            c => {
                assert_eq!(c, codes::INVITATION_UNKNOWN);
                answered += 1;
            }
        }
    }
    assert!(
        answered <= 30,
        "{answered} of 60 pairing requests naming no invitation were worked on, one address"
    );
    drop(ws);
    h.daemon.shutdown().await;
}

/// A phone waiting for approval polls with session opens and is answered `PAIRING.PENDING` each
/// time. However long it waits, it is never refused for asking too often, and its session opens
/// once it is approved.
#[tokio::test]
async fn a_phone_polling_for_approval_is_never_refused_for_asking_too_often() {
    let mut h = Harness::start(Some(0)).await;
    let url = h.wait_for_lan(true).await;
    let bundle = h.bundle().await;
    let mut ws = Lan::connect(&url).await.unwrap();
    let now = h.now();
    let phone = DeviceKeys::generate();
    let (request, sas) = wire_pair(&mut ws, &bundle, &h.qr(json!({})).await.0, &phone, "P", now)
        .await
        .unwrap();
    for i in 0..3 * UNREADABLE_PER_MINUTE {
        assert_eq!(
            wire_session(&mut ws, &bundle, &phone, now)
                .await
                .unwrap_err(),
            codes::PAIRING_PENDING,
            "poll {i}"
        );
    }
    h.call(
        "device.pair.approve",
        json!({"requestId": request, "sas": sas}),
    )
    .await;
    assert!(wire_session(&mut ws, &bundle, &phone, now).await.is_ok());
    drop(ws);
    h.daemon.shutdown().await;
}

/// Fruitless handshakes a LAN address may send a minute (the daemon's own figure).
const UNREADABLE_PER_MINUTE: usize = 30;

#[tokio::test]
async fn pairing_rate_limit_is_global_and_recovers() {
    let mut h = Harness::start(Some(0)).await;
    let url = h.wait_for_lan(true).await;
    let bundle = h.bundle().await;
    let mut ws = Lan::connect(&url).await.unwrap();
    // Garbage names no invitation, so it spends nothing of the pairing budget: anyone who can
    // reach the gateway without a pairing code can't use it up. (29: one short of the address's
    // own budget for unreadable handshakes.)
    for i in 0..29 {
        assert_eq!(
            ws.exchange(2, &[0u8; 8]).await.unwrap_err(),
            codes::NOISE_HANDSHAKE,
            "garbage {i}"
        );
    }
    // Thirty attempts per minute that name a real invitation are budgeted, whatever becomes of
    // them: six codes, five tries each (each code's own limit).
    for code in 0..6 {
        let (qr, _, _) = h.qr(json!({})).await;
        for attempt in 0..5 {
            let phone = DeviceKeys::generate();
            let tried = wire_pair(&mut ws, &bundle, &qr, &phone, "Try", h.now()).await;
            assert_ne!(
                tried.err().as_deref(),
                Some(codes::PAIRING_RATE_LIMITED),
                "code {code}, attempt {attempt}"
            );
        }
    }
    // The budget is host-wide rather than per source: a fresh connection and a fresh code are
    // refused too.
    let mut other = Lan::connect(&url).await.unwrap();
    let phone = DeviceKeys::generate();
    let (qr, _, _) = h.qr(json!({})).await;
    assert_eq!(
        wire_pair(&mut other, &bundle, &qr, &phone, "Late", h.now())
            .await
            .unwrap_err(),
        codes::PAIRING_RATE_LIMITED
    );
    // The window slides with the host clock.
    h.advance(61_000);
    let (request_id, _) = wire_pair(&mut other, &bundle, &qr, &phone, "Late", h.now())
        .await
        .unwrap();
    let pending = h.call("device.pair.pending", json!({})).await;
    assert!(
        pending["pending"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p.to_string().contains(&request_id)),
        "{pending}"
    );
    drop((ws, other));
    h.daemon.shutdown().await;
}

// ------------------------------------------------------------------------------------
// Replay
// ------------------------------------------------------------------------------------

async fn attempt(
    s: &mut RawSession,
    ws: &mut Lan,
    method: &str,
    params: Value,
    proof: &str,
    now: u64,
) -> Result<Value, String> {
    let wire = s.records(&s.frame(method, params, &cid(), proof));
    let body = ws.exchange(4, &wire).await?;
    s.reply(&body, now)
}

#[tokio::test]
async fn dpop_and_command_replays_are_refused() {
    let mut h = Harness::start(Some(0)).await;
    let url = h.wait_for_lan(true).await;
    let (a, b) = (DeviceKeys::generate(), DeviceKeys::generate());
    h.pair(&a).await;
    h.pair(&b).await;
    let bundle = h.bundle().await;
    let now = h.now();
    let mut ws = Lan::connect(&url).await.unwrap();
    let mut s = RawSession::open(&mut ws, &bundle, &a, now).await.unwrap();
    // Identical frame twice: the second proof is a replay; the session survives.
    let (id, proof) = (cid(), s.proof(now));
    let frame = s.frame("orc.prompt", json!({"text": "once"}), &id, &proof);
    let wire = s.records(&frame);
    let r1 = s.reply(&ws.exchange(4, &wire).await.unwrap(), now).unwrap();
    assert_eq!(
        (r1["duplicate"].clone(), r1["commandId"].clone()),
        (json!(false), json!(id))
    );
    assert_eq!(
        ws.exchange(4, &s.records(&frame)).await.unwrap_err(),
        codes::DPOP_REPLAY
    );
    // Same commandId and body with a fresh proof (a retry): the stored receipt, flagged
    // duplicate, with the original result.
    let wire = s.records(&s.frame("orc.prompt", json!({"text": "once"}), &id, &s.proof(now)));
    let body = ws.exchange(4, &wire).await.unwrap();
    let r2 = s.reply(&body, now).unwrap();
    assert_eq!(r2["duplicate"], true);
    assert_eq!(r2["result"], r1["result"]);
    // Same commandId with other parameters: refused, never answered with the first receipt,
    // and the second parameters never run.
    let wire = s.records(&s.frame("orc.prompt", json!({"text": "twice"}), &id, &s.proof(now)));
    assert_eq!(
        ws.exchange(4, &wire).await.unwrap_err(),
        codes::COMMAND_ID_REUSED
    );
    let accepted = h
        .store_events()
        .await
        .into_iter()
        .filter(|e| e["type"] == "REMOTE.COMMAND.ACCEPTED" && e["payload"]["command_id"] == id)
        .count();
    assert_eq!(accepted, 1, "at-most-once execution");
    // Read-only methods are not receipted: a repeated commandId runs again with duplicate:false.
    let rid = cid();
    for _ in 0..2 {
        let wire = s.records(&s.frame("device.list", json!({}), &rid, &s.proof(now)));
        let body = ws.exchange(4, &wire).await.unwrap();
        assert_eq!(s.reply(&body, now).unwrap()["duplicate"], false);
    }
    // Freshness and bindings, one at a time.
    let (rpc, session) = (htu(&s.host_id, "rpc"), htu(&s.host_id, "session"));
    let (nonce, ath) = (s.nonce.clone(), s.ath.clone());
    let fresh_jti = || random_id::<16>();
    let proofs = [
        (s.proof(now - 120_000), codes::DPOP_STALE),
        (s.proof(now + 120_000), codes::DPOP_STALE),
        (
            s.proof_with(ProofClaims {
                htm: "GET",
                htu: &rpc,
                now_ms: now,
                jti: &fresh_jti(),
                nonce: Some(&nonce),
                ath: Some(&ath),
            }),
            codes::DPOP_HTM,
        ),
        (
            s.proof_with(ProofClaims {
                htm: "POST",
                htu: &session,
                now_ms: now,
                jti: &fresh_jti(),
                nonce: Some(&nonce),
                ath: Some(&ath),
            }),
            codes::DPOP_HTU,
        ),
        (
            s.proof_with(ProofClaims {
                htm: "POST",
                htu: &rpc,
                now_ms: now,
                jti: &fresh_jti(),
                nonce: Some("forged-nonce"),
                ath: Some(&ath),
            }),
            codes::DPOP_NONCE,
        ),
        (
            s.proof_with(ProofClaims {
                htm: "POST",
                htu: &rpc,
                now_ms: now,
                jti: &fresh_jti(),
                nonce: Some(&nonce),
                ath: Some("forged-ath"),
            }),
            codes::DPOP_ATH,
        ),
        (
            s.proof_with(ProofClaims {
                htm: "POST",
                htu: &rpc,
                now_ms: now,
                jti: "abc",
                nonce: Some(&nonce),
                ath: Some(&ath),
            }),
            codes::DPOP_BAD_JTI,
        ),
        (
            build_proof(
                b.signing_key(),
                &ProofClaims {
                    htm: "POST",
                    htu: &rpc,
                    now_ms: now,
                    jti: &fresh_jti(),
                    nonce: Some(&nonce),
                    ath: Some(&ath),
                },
            ),
            codes::DPOP_KEY_MISMATCH,
        ),
    ];
    for (proof, expected) in proofs {
        assert_eq!(
            attempt(&mut s, &mut ws, "remote.ping", json!({}), &proof, now)
                .await
                .unwrap_err(),
            expected
        );
    }
    // A proof minted on another session of the same device is refused: channel binding.
    let stale = s.proof(now);
    let mut s2 = RawSession::open(&mut ws, &bundle, &a, now).await.unwrap();
    assert_eq!(
        attempt(&mut s2, &mut ws, "remote.ping", json!({}), &stale, now)
            .await
            .unwrap_err(),
        codes::DPOP_NONCE
    );
    // Pipelined commands are answered in order.
    let (i1, i2) = (cid(), cid());
    ws.send(
        4,
        &s2.records(&s2.frame("remote.ping", json!({"n": 1}), &i1, &s2.proof(now))),
    )
    .await;
    ws.send(
        4,
        &s2.records(&s2.frame("remote.ping", json!({"n": 2}), &i2, &s2.proof(now))),
    )
    .await;
    assert_eq!(
        s2.reply(&ws.recv(4).await.unwrap(), now).unwrap()["commandId"],
        json!(i1)
    );
    assert_eq!(
        s2.reply(&ws.recv(4).await.unwrap(), now).unwrap()["commandId"],
        json!(i2)
    );
    // Receipts are per device: B cannot read A's; A can reconcile its own.
    let proof = s2.proof(now);
    let own = attempt(
        &mut s2,
        &mut ws,
        "command.status",
        json!({"commandId": id}),
        &proof,
        now,
    )
    .await
    .unwrap();
    assert_eq!(own["result"]["receipt"]["commandId"], json!(id));
    let mut wb = Lan::connect(&url).await.unwrap();
    let mut sb = wire_session(&mut wb, &bundle, &b, now).await.unwrap();
    assert!(cmd(
        &mut wb,
        &mut sb,
        "command.status",
        json!({"commandId": id}),
        now
    )
    .await["result"]["receipt"]
        .is_null());
    drop((ws, wb));
    h.daemon.shutdown().await;
}

// ------------------------------------------------------------------------------------
// Revocation
// ------------------------------------------------------------------------------------

#[tokio::test]
async fn revocation_closes_live_sessions_and_stops_pushes() {
    let mut h = Harness::start(Some(0)).await;
    let url = h.wait_for_lan(true).await;
    let (a, b) = (DeviceKeys::generate(), DeviceKeys::generate());
    h.pair(&a).await;
    h.pair(&b).await;
    let bundle = h.bundle().await;
    let now = h.now();
    // A holds a subscribed socket and a plain one; B holds one.
    let mut wa1 = Lan::connect(&url).await.unwrap();
    let mut sa1 = wire_session(&mut wa1, &bundle, &a, now).await.unwrap();
    let mut wa2 = Lan::connect(&url).await.unwrap();
    let mut sa2 = wire_session(&mut wa2, &bundle, &a, now).await.unwrap();
    let mut wb = Lan::connect(&url).await.unwrap();
    let mut sb = wire_session(&mut wb, &bundle, &b, now).await.unwrap();
    let old_id = cmd(
        &mut wa2,
        &mut sa2,
        "orc.prompt",
        json!({"text": "before revoke"}),
        now,
    )
    .await["commandId"]
        .as_str()
        .unwrap()
        .to_owned();
    let listed = h.call("device.list", json!({})).await;
    let sessions_of = |id: &str| {
        listed["devices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["deviceId"] == id)
            .unwrap()["activeSessions"]
            .as_u64()
            .unwrap()
    };
    assert_eq!(sessions_of(&a.device_id), 2);
    // Subscribe from the head after all setup events, including the remote command receipt.
    // A page queued before revocation would legitimately precede the socket close.
    let cursor = cmd(&mut wa1, &mut sa1, "events.resume", json!({}), now).await["result"].clone();
    let sub = cmd(
        &mut wa1,
        &mut sa1,
        "events.resume",
        json!({"storeId": cursor["storeId"], "after_seq": cursor["seq"], "subscribe": true}),
        now,
    )
    .await["result"]
        .clone();
    assert_eq!(sub["snapshot"], false);
    let revoked = h
        .call("device.revoke", json!({"deviceId": a.device_id}))
        .await;
    assert_eq!(revoked["sessionsClosed"], 2);
    // The subscribed socket is closed by the push loop: no op 05 leaves after revocation.
    wa1.expect_closed().await;
    // The plain socket keeps its TCP but lost its session; a new handshake is refused.
    assert_eq!(
        wire_cmd(&mut wa2, &mut sa2, "remote.ping", json!({}), now)
            .await
            .unwrap_err(),
        codes::SESSION_UNKNOWN
    );
    assert_eq!(
        wire_session(&mut wa2, &bundle, &a, now).await.unwrap_err(),
        codes::DEVICE_REVOKED
    );
    // B is untouched.
    assert_eq!(
        cmd(&mut wb, &mut sb, "remote.ping", json!({}), now).await["result"]["ok"],
        true
    );
    let status = h.status().await;
    assert_eq!(
        (
            status["sessions"].clone(),
            status["devices"]["revoked"].clone()
        ),
        (json!(1), json!(1))
    );
    // Re-pairing the revoked device yields the next generation; old receipts stay idempotent
    // and new work commits under the new generation.
    let approved = h.pair(&a).await;
    assert_eq!(
        approved["generation"].as_u64().unwrap(),
        revoked["generation"].as_u64().unwrap() + 1
    );
    let mut sa3 = wire_session(&mut wa2, &bundle, &a, now).await.unwrap();
    assert_eq!(sa3.generation, approved["generation"].as_u64().unwrap());
    let wire = sa3
        .command("orc.prompt", json!({"text": "before revoke"}), &old_id, now)
        .unwrap();
    let replay = sa3
        .read_reply(&wa2.exchange(4, &wire).await.unwrap(), now)
        .unwrap();
    assert_eq!(replay["duplicate"], true);
    assert_eq!(
        cmd(
            &mut wa2,
            &mut sa3,
            "command.status",
            json!({"commandId": old_id}),
            now
        )
        .await["result"]["receipt"]["commandId"],
        json!(old_id)
    );
    assert_eq!(
        cmd(&mut wa2, &mut sa3, "remote.ping", json!({}), now).await["status"],
        "committed"
    );
    drop((wa2, wb, sa1));
    h.daemon.shutdown().await;
}

// ------------------------------------------------------------------------------------
// Settings
// ------------------------------------------------------------------------------------

#[tokio::test]
async fn lan_settings_apply_live() {
    let mut h = Harness::start(None).await;
    assert_eq!(
        h.call("remote.config.get", json!({})).await,
        json!({"lan": {"enabled": false, "bind": "0.0.0.0", "port": 47321}, "relay": {"enabled": false, "url": "https://tamma-relay.tamma.workers.dev"}})
    );
    assert!(h.lan_route().await.is_none());
    assert!(
        h.qr(json!({})).await.0.routes.is_empty(),
        "no route hints without a listener"
    );
    // Enable on port 0: a real port is published and serves.
    h.call(
        "remote.config.set",
        json!({"lan": {"enabled": true, "bind": "127.0.0.1", "port": 0}}),
    )
    .await;
    let first = h.wait_for_lan(true).await;
    assert_ne!(port_of(&first), 0);
    let mut ws = Lan::connect(&first).await.unwrap();
    ws.exchange(1, &[]).await.unwrap();
    let (qr, _, _) = h.qr(json!({})).await;
    assert!(
        qr.routes.iter().any(|r| r.address == first),
        "the QR advertises the bound address"
    );
    // Disable: the route is withdrawn, live sockets are closed and new ones are refused.
    h.call("remote.config.set", json!({})).await;
    assert!(h.wait_for_lan(false).await.is_empty());
    ws.expect_closed().await;
    assert!(Lan::connect(&first).await.is_err(), "listener closed");
    assert!(h.qr(json!({})).await.0.routes.is_empty());
    // Re-enable on a new explicit port.
    let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    h.call(
        "remote.config.set",
        json!({"lan": {"enabled": true, "bind": "127.0.0.1", "port": port}}),
    )
    .await;
    let second = h.wait_for_lan(true).await;
    assert_eq!(port_of(&second), port);
    if port_of(&first) != port {
        assert!(
            Lan::connect(&first).await.is_err(),
            "the previous port is closed"
        );
    }
    let mut ws = Lan::connect(&second).await.unwrap();
    ws.exchange(1, &[]).await.unwrap();
    // Port 0 again picks a fresh port; the stored setting stays 0 while the route carries the real one.
    h.call(
        "remote.config.set",
        json!({"lan": {"enabled": true, "bind": "127.0.0.1", "port": 0}}),
    )
    .await;
    let third = tokio::time::timeout(WAIT, async {
        loop {
            match h.lan_route().await {
                Some(url) if url != second => break url,
                _ => tokio::time::sleep(SETTLE).await,
            }
        }
    })
    .await
    .expect("port 0 did not publish a new address");
    ws.expect_closed().await;
    let mut ws = Lan::connect(&third).await.unwrap();
    ws.exchange(1, &[]).await.unwrap();
    assert_eq!(
        h.call("remote.config.get", json!({})).await["lan"]["port"],
        0
    );
    // The setting persists: a restart brings the listener back.
    drop(ws);
    h.daemon.shutdown().await;
    let daemon = {
        let mut config = h.home.config();
        config.schedule_tick = None;
        config.saqr.backup_params = KdfParams::MIN;
        config.saqr.clock = clock(&h.offset);
        tammad::start(config).await.unwrap()
    };
    h.daemon = daemon;
    h.ipc = client(&h.daemon).await;
    let again = h.wait_for_lan(true).await;
    assert_eq!(
        h.call("remote.config.get", json!({})).await["lan"]["enabled"],
        true
    );
    let mut ws = Lan::connect(&again).await.unwrap();
    ws.exchange(1, &[]).await.unwrap();
    drop(ws);
    h.daemon.shutdown().await;
}

#[tokio::test]
async fn remote_config_validation_rejects_malformed_documents() {
    let mut h = Harness::start(Some(0)).await;
    let url = h.wait_for_lan(true).await;
    let mut ws = Lan::connect(&url).await.unwrap();
    let before = h.call("remote.config.get", json!({})).await;
    for bad in [
        json!({"lan": {"enabled": true, "bind": "127.0.0.1", "port": 0, "extra": 1}}),
        json!({"lan": {"enabled": "yes", "bind": "127.0.0.1", "port": 0}}),
        json!({"lan": {"enabled": true, "bind": "localhost", "port": 0}}),
        json!({"lan": {"enabled": true, "bind": "127.0.0.1", "port": 70000}}),
        json!({"lan": {"enabled": true, "bind": "127.0.0.1", "port": -1}}),
        json!({"lan": null}),
        json!({"relay": {"enabled": true, "url": "http://relay.example.invalid"}}),
        json!({"relay": {"enabled": true, "url": "wss://relay.example.invalid/v1"}}),
        json!({"relay": {"enabled": true, "url": "wss://user:pw@relay.example.invalid"}}),
        json!({"relay": {"enabled": true, "url": "wss://relay.example.invalid?x=1"}}),
        json!({"relay": {"enabled": true, "url": "ftp://relay.example.invalid"}}),
        json!({"relay": {"enabled": true, "url": ""}}),
        json!({"unknown": {}}),
        json!("not an object"),
    ] {
        assert_eq!(
            h.code("remote.config.set", bad.clone()).await,
            "InvalidParams",
            "{bad}"
        );
    }
    // Nothing was applied: same document, same listener, same socket.
    assert_eq!(h.call("remote.config.get", json!({})).await, before);
    ws.exchange(1, &[]).await.unwrap();
    assert_eq!(h.lan_route().await.as_deref(), Some(url.as_str()));
    // A loopback plain-http relay origin is accepted (what the tests use).
    let ok = h.call("remote.config.set", json!({"lan": {"enabled": true, "bind": "127.0.0.1", "port": 0}, "relay": {"enabled": false, "url": "http://127.0.0.1:9"}})).await;
    assert_eq!(ok["relay"]["url"], "http://127.0.0.1:9");
    ws.expect_closed().await;
    drop(ws);
    h.daemon.shutdown().await;
}

#[tokio::test]
async fn lan_port_in_use_retries_until_free() {
    let mut h = Harness::start(Some(0)).await;
    let url = h.wait_for_lan(true).await;
    let mut ws = Lan::connect(&url).await.unwrap();
    let hog = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = hog.local_addr().unwrap().port();
    h.call(
        "remote.config.set",
        json!({"lan": {"enabled": true, "bind": "127.0.0.1", "port": port}}),
    )
    .await;
    // The old listener went away, but nothing is published while the port is taken.
    ws.expect_closed().await;
    tokio::time::timeout(WAIT, async {
        while h.lan_route().await.is_some() {
            tokio::time::sleep(SETTLE).await;
        }
    })
    .await
    .expect("route was not withdrawn");
    assert!(
        TcpListener::bind(("127.0.0.1", port)).await.is_err(),
        "port is still hogged"
    );
    drop(hog);
    // The listener retries every second and publishes once the port frees up.
    let url = h.wait_for_lan(true).await;
    assert_eq!(port_of(&url), port);
    let mut ws = Lan::connect(&url).await.unwrap();
    ws.exchange(1, &[]).await.unwrap();
    drop(ws);
    h.daemon.shutdown().await;
}

// ------------------------------------------------------------------------------------
// Event subscription
// ------------------------------------------------------------------------------------

/// Appends one event to the host's store, as the host itself would.
async fn submit_one(h: &mut Harness, event: Value) {
    h.call(
        "command.submit",
        submit_params(CommandId::generate(), json!([event])),
    )
    .await;
}

fn seqs(page: &Value) -> Vec<u64> {
    page["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["seq"].as_u64().unwrap())
        .collect()
}

#[tokio::test]
async fn event_subscription_resumes_from_after_seq() {
    let mut h = Harness::start(Some(0)).await;
    let url = h.wait_for_lan(true).await;
    let phone = DeviceKeys::generate();
    h.pair(&phone).await;
    let bundle = h.bundle().await;
    let now = h.now();
    let mut ws = Lan::connect(&url).await.unwrap();
    let mut s = wire_session(&mut ws, &bundle, &phone, now).await.unwrap();
    let head = h.head().await;
    let cursor = cmd(&mut ws, &mut s, "events.resume", json!({}), now).await["result"].clone();
    assert_eq!(cursor["seq"].as_u64().unwrap(), head);
    assert_eq!(
        cursor["snapshot"], true,
        "no cursor → a snapshot carrying the store id and head"
    );
    // Polling from the head yields nothing newer.
    let idle = cmd(
        &mut ws,
        &mut s,
        "events.resume",
        json!({"storeId": cursor["storeId"], "after_seq": head}),
        now,
    )
    .await["result"]
        .clone();
    assert_eq!(
        (
            idle["events"].clone(),
            idle["snapshot"].clone(),
            idle["seq"].clone()
        ),
        (json!([]), json!(false), json!(head))
    );
    // Subscribe from the head: each host event is pushed as a page of only newer sequences.
    cmd(
        &mut ws,
        &mut s,
        "events.resume",
        json!({"storeId": cursor["storeId"], "after_seq": head, "subscribe": true}),
        now,
    )
    .await;
    // A host-only event (here a pairing invitation) is not for remotes: the push carries no
    // events, but its cursor moves past it.
    h.call("device.pair.start", json!({})).await;
    let push = ws.next().await.unwrap();
    let Message::Binary(b) = push else {
        panic!("{push:?}")
    };
    assert_eq!(b[0], 5);
    let update = s.read_reply(&b[1..], now).unwrap()["result"].clone();
    assert_eq!(
        (
            update["snapshot"].clone(),
            update["events"].clone(),
            update["seq"].clone(),
            update["hasMore"].clone()
        ),
        (json!(false), json!([]), json!(head + 1), json!(false))
    );
    // A remote-visible event is pushed as a page of only newer sequences.
    submit_one(&mut h, task_event("t-1", "wf-1")).await;
    let push = ws.next().await.unwrap();
    let Message::Binary(b) = push else {
        panic!("{push:?}")
    };
    assert_eq!(b[0], 5);
    let update = s.read_reply(&b[1..], now).unwrap()["result"].clone();
    assert_eq!(
        (update["snapshot"].clone(), update["seq"].clone()),
        (json!(false), json!(head + 2))
    );
    assert_eq!(seqs(&update), vec![head + 2]);
    assert_eq!(update["events"][0]["type"], "TASK.CREATE.COMPLETED");
    assert_eq!(
        update["events"][0]["subject"],
        json!({"kind": "workflow", "id": "wf-1"})
    );
    // An invalidation signal, never content: sequence, type and subject only.
    let mut keys: Vec<&String> = update["events"][0].as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(keys, ["seq", "subject", "type"]);
    // Two more events: pushes arrive in order, contiguous, without duplicates, however they are batched.
    submit_one(&mut h, task_event("t-2", "wf-1")).await;
    submit_one(&mut h, task_event("t-3", "wf-1")).await;
    let mut seen = vec![head + 2];
    tokio::time::timeout(WAIT, async {
        while seen.last() != Some(&(head + 4)) {
            let Message::Binary(b) = ws.next().await.unwrap() else {
                panic!("not a push")
            };
            assert_eq!(b[0], 5);
            let update = s.read_reply(&b[1..], now).unwrap()["result"].clone();
            assert_eq!(update["snapshot"], false);
            seen.extend(seqs(&update));
        }
    })
    .await
    .unwrap();
    assert_eq!(seen, vec![head + 2, head + 3, head + 4]);
    // A manual resume from the old cursor returns exactly that page (and, being without
    // `subscribe`, cancels the subscription).
    let page = cmd(
        &mut ws,
        &mut s,
        "events.resume",
        json!({"storeId": cursor["storeId"], "after_seq": head}),
        now,
    )
    .await["result"]
        .clone();
    assert_eq!(
        (
            seqs(&page),
            page["snapshot"].clone(),
            page["seq"].clone(),
            page["hasMore"].clone()
        ),
        (
            vec![head + 2, head + 3, head + 4],
            json!(false),
            json!(head + 4),
            json!(false)
        )
    );
    // Local-only and unknown event types never reach a remote; the visible ones around them
    // keep their subjects.
    let mixed = [
        ("COMPUTER_USE.SESSION.STARTED", "threadId", "t-cu"),
        ("BROWSER.PAGE.OPENED", "threadId", "t-br"),
        ("TERMINAL.LEASE.GRANTED", "threadId", "t-te"),
        ("REPO_HYGIENE.SCAN.COMPLETED", "projectId", "p-rh"),
        ("SOMETHING.NEW.HAPPENED", "projectId", "p-new"),
        ("THREAD.MESSAGE.APPENDED", "threadId", "t-ok"),
        ("WORKTREE.CREATE.SUCCEEDED", "worktreeId", "wt-ok"),
    ];
    for (event_type, tag, id) in mixed {
        submit_one(
            &mut h,
            json!({"type": event_type, "payload": {}, "tags": [{"key": tag, "value": id}]}),
        )
        .await;
    }
    let page = cmd(
        &mut ws,
        &mut s,
        "events.resume",
        json!({"storeId": cursor["storeId"], "after_seq": head + 4}),
        now,
    )
    .await["result"]
        .clone();
    let listed: Vec<(Value, Value)> = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["type"].clone(), e["subject"].clone()))
        .collect();
    assert_eq!(
        listed,
        vec![
            (
                json!("THREAD.MESSAGE.APPENDED"),
                json!({"kind": "thread", "id": "t-ok"})
            ),
            (
                json!("WORKTREE.CREATE.SUCCEEDED"),
                json!({"kind": "worktree", "id": "wt-ok"})
            ),
        ]
    );
    assert_eq!(seqs(&page), vec![head + 10, head + 11]);
    assert_eq!(page["seq"], json!(head + 11));
    let last = head + 11;
    // A malformed cursor is refused, never read as "from the start".
    for bad in [json!("soon"), json!(-1), json!(1.5), json!("")] {
        assert_eq!(
            wire_cmd(
                &mut ws,
                &mut s,
                "events.resume",
                json!({"storeId": cursor["storeId"], "after_seq": bad}),
                now,
            )
            .await
            .unwrap_err(),
            "SAQR.INVALID_PARAMS",
            "{bad}"
        );
    }
    // Cursor ahead or an unknown store → a snapshot at the current head.
    for params in [
        json!({"storeId": cursor["storeId"], "after_seq": head + 100}),
        json!({"storeId": "other-store", "after_seq": 0}),
    ] {
        let r = cmd(&mut ws, &mut s, "events.resume", params.clone(), now).await["result"].clone();
        assert_eq!(
            (
                r["snapshot"].clone(),
                r["events"].clone(),
                r["seq"].clone(),
                r["storeId"].clone()
            ),
            (
                json!(true),
                json!([]),
                json!(last),
                cursor["storeId"].clone()
            ),
            "{params}"
        );
    }
    // Re-subscribe from the applied cursor; a gap larger than the resume window is a snapshot
    // both when pushed and when polled.
    let resub = cmd(
        &mut ws,
        &mut s,
        "events.resume",
        json!({"storeId": cursor["storeId"], "after_seq": last, "subscribe": true}),
        now,
    )
    .await["result"]
        .clone();
    assert_eq!(
        (resub["snapshot"].clone(), resub["seq"].clone()),
        (json!(false), json!(last))
    );
    let batch: Vec<Value> = (0..130)
        .map(|i| task_event(&format!("gap-{i}"), "wf-gap"))
        .collect();
    h.call(
        "command.submit",
        submit_params(CommandId::generate(), json!(batch)),
    )
    .await;
    let Message::Binary(b) = ws.next().await.unwrap() else {
        panic!("not a push")
    };
    assert_eq!(b[0], 5);
    let pushed = s.read_reply(&b[1..], now).unwrap()["result"].clone();
    assert_eq!(
        (
            pushed["snapshot"].clone(),
            pushed["events"].clone(),
            pushed["seq"].clone()
        ),
        (json!(true), json!([]), json!(last + 130))
    );
    let polled = cmd(
        &mut ws,
        &mut s,
        "events.resume",
        json!({"storeId": cursor["storeId"], "after_seq": head}),
        now,
    )
    .await["result"]
        .clone();
    assert_eq!(
        (
            polled["snapshot"].clone(),
            polled["events"].clone(),
            polled["seq"].clone()
        ),
        (json!(true), json!([]), json!(last + 130))
    );
    // Unsubscribing stops the pushes; the session keeps answering.
    cmd(
        &mut ws,
        &mut s,
        "events.resume",
        json!({"storeId": cursor["storeId"], "after_seq": head + 133}),
        now,
    )
    .await;
    h.call("device.pair.start", json!({})).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(600), ws.next())
            .await
            .is_err(),
        "push after unsubscribe"
    );
    assert_eq!(
        cmd(&mut ws, &mut s, "remote.ping", json!({}), now).await["result"]["ok"],
        true
    );
    drop(ws);
    h.daemon.shutdown().await;
}

// ------------------------------------------------------------------------------------
// Concurrency and isolation
// ------------------------------------------------------------------------------------

#[tokio::test]
async fn two_phones_are_isolated_on_lan() {
    let mut h = Harness::start(Some(0)).await;
    let url = h.wait_for_lan(true).await;
    let (a, b) = (DeviceKeys::generate(), DeviceKeys::generate());
    h.pair(&a).await;
    h.pair(&b).await;
    let bundle = h.bundle().await;
    let now = h.now();
    let mut wa = Lan::connect(&url).await.unwrap();
    let mut wb = Lan::connect(&url).await.unwrap();
    let (sa, sb) = tokio::join!(
        wire_session(&mut wa, &bundle, &a, now),
        wire_session(&mut wb, &bundle, &b, now)
    );
    let (mut sa, mut sb) = (sa.unwrap(), sb.unwrap());
    // Concurrent commands: each socket gets its own reply, bound to its own device and id.
    let (ra, rb) = tokio::join!(
        cmd(
            &mut wa,
            &mut sa,
            "orc.prompt",
            json!({"text": "from a"}),
            now
        ),
        cmd(
            &mut wb,
            &mut sb,
            "orc.prompt",
            json!({"text": "from b"}),
            now
        )
    );
    assert_eq!(ra["deviceId"], json!(a.device_id));
    assert_eq!(rb["deviceId"], json!(b.device_id));
    assert_ne!(ra["commandId"], rb["commandId"]);
    // Neither phone can decrypt the other's replies, and receipts are per device.
    let wire_b = sb.command("remote.ping", json!({}), &cid(), now).unwrap();
    wb.send(4, &wire_b).await;
    let raw_b = wb.recv(4).await.unwrap();
    assert_eq!(
        sa.read_reply(&raw_b, now).unwrap_err().code,
        codes::NOISE_DECRYPT
    );
    let receipt_b = sb.read_reply(&raw_b, now).unwrap();
    assert!(cmd(
        &mut wa,
        &mut sa,
        "command.status",
        json!({"commandId": receipt_b["commandId"]}),
        now
    )
    .await["result"]["receipt"]
        .is_null());
    // Replaying A's records on B's socket fails closed: B's session is torn down, nothing
    // executes for A's command, and A's primary session keeps working.
    let mut wa2 = Lan::connect(&url).await.unwrap();
    let mut sa2 = wire_session(&mut wa2, &bundle, &a, now).await.unwrap();
    let wire_a = sa2.command("remote.ping", json!({}), &cid(), now).unwrap();
    assert_eq!(
        wb.exchange(4, &wire_a).await.unwrap_err(),
        codes::NOISE_DECRYPT
    );
    assert_eq!(
        wire_cmd(&mut wb, &mut sb, "remote.ping", json!({}), now)
            .await
            .unwrap_err(),
        codes::SESSION_UNKNOWN
    );
    assert_eq!(
        cmd(&mut wa, &mut sa, "remote.ping", json!({}), now).await["result"]["ok"],
        true
    );
    assert_eq!(
        h.sessions().await,
        2,
        "B's session is gone; A's primary and throwaway sessions remain"
    );
    // The replayed record burned a send nonce on A's throwaway session: its next command also
    // fails closed (Noise is strictly ordered), which is why clients reconnect on any loss.
    let wire = sa2.command("remote.ping", json!({}), &cid(), now).unwrap();
    assert_eq!(
        wa2.exchange(4, &wire).await.unwrap_err(),
        codes::NOISE_DECRYPT
    );
    assert_eq!(h.sessions().await, 1, "only A's primary session remains");
    // One socket owns one session: opening B's session on A's socket closes A's.
    let mut sb2 = wire_session(&mut wa, &bundle, &b, now).await.unwrap();
    let listed = cmd(&mut wa, &mut sb2, "device.list", json!({}), now).await["result"].clone();
    let active: u64 = listed["devices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["activeSessions"].as_u64().unwrap())
        .sum();
    assert_eq!(active, 1);
    assert_eq!(
        cmd(&mut wa, &mut sb2, "remote.ping", json!({}), now).await["result"]["ok"],
        true
    );
    drop((wa, wb));
    h.daemon.shutdown().await;
}

// ------------------------------------------------------------------------------------
// Relay leg: a fake Cloudflare relay in front of the host connection
// ------------------------------------------------------------------------------------

/// A minimal relay: accepts host upgrades on `/v1/hosts/<handle>/connect?role=host`, checks the
/// host's DPoP proof and allowlist-generation header, and speaks the text/binary control protocol.
struct FakeRelay {
    listener: TcpListener,
    base: String,
}

impl FakeRelay {
    async fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        Self { listener, base }
    }

    async fn enable(&self, h: &mut Harness) {
        h.call(
            "remote.config.set",
            json!({
                "lan": {"enabled": true, "bind": "127.0.0.1", "port": 0},
                "relay": {"enabled": true, "url": self.base},
            }),
        )
        .await;
        h.wait_for_lan(true).await;
    }

    /// Accepts one host connection, sends `hello`, and consumes `allowlist.sync` + `hold.sync`.
    async fn accept(&self, host: &str, hello: Value) -> Result<Relay, String> {
        let mut ws = self.accept_only(host, hello).await?;
        for expected in ["allowlist.sync", "hold.sync"] {
            match ws.next().await? {
                Message::Text(t) => {
                    assert_eq!(serde_json::from_str::<Value>(&t).unwrap()["t"], expected)
                }
                m => panic!("expected {expected}, got {m:?}"),
            }
        }
        Ok(ws)
    }

    /// Accepts one host connection and sends `hello` without waiting for the syncs.
    async fn accept_only(&self, host: &str, hello: Value) -> Result<Relay, String> {
        let (stream, _) = tokio::time::timeout(WAIT, self.listener.accept())
            .await
            .map_err(|_| "no relay connection".to_owned())?
            .map_err(|e| e.to_string())?;
        let mut ws = Ws(accept_hdr_async(stream, host_check(host, &self.base))
            .await
            .map_err(|e| e.to_string())?);
        ws.0.send(Message::text(hello.to_string())).await.unwrap();
        Ok(ws)
    }
}

/// What the real relay checks before upgrading a host.
#[allow(clippy::result_large_err)]
fn host_check<'a>(
    host: &'a str,
    base: &'a str,
) -> impl FnOnce(&Request, Response) -> Result<Response, ErrorResponse> + 'a {
    move |req: &Request, res: Response| {
        assert_eq!(req.uri().query(), Some("role=host"));
        assert_eq!(req.uri().path(), format!("/v1/hosts/{host}/connect"));
        verify_proof(
            req.headers()["dpop"].to_str().unwrap(),
            &VerifyOptions {
                method: "GET",
                url: &format!("{base}{}", req.uri().path()),
                now_ms: now_ms(),
                max_age_ms: 60_000,
                max_future_skew_ms: 5_000,
                expected_jkt: Some(host),
                expected_nonce: None,
                expected_ath: None,
            },
        )
        .unwrap();
        req.headers()["x-tamma-allowlist-generation"]
            .to_str()
            .unwrap()
            .parse::<u64>()
            .unwrap();
        Ok(res)
    }
}

fn env(
    host: &str,
    device: &str,
    frame_type: FrameType,
    holdable: bool,
    command_id: Option<&str>,
) -> FrameHeader {
    FrameHeader {
        v: 1,
        host_id: host.into(),
        device_id: device.into(),
        frame_type,
        holdable,
        command_id: command_id.map(str::to_owned),
        dedupe_key: None,
    }
}

/// An envelope the validator would refuse (for frames the relay must never accept anyway).
fn raw_envelope(header: &FrameHeader, body: &[u8]) -> Vec<u8> {
    let h = serde_json::to_vec(header).unwrap();
    let mut out = vec![0x54, 0x52, 0x01];
    out.extend_from_slice(&u16::try_from(h.len()).unwrap().to_be_bytes());
    out.extend_from_slice(&h);
    out.extend_from_slice(body);
    out
}

async fn relay_send(ws: &mut Relay, header: &FrameHeader, body: &[u8]) {
    ws.0.send(Message::binary(encode_envelope(header, body).unwrap()))
        .await
        .unwrap();
}

/// The next binary envelope on the host connection; text acks seen on the way are returned.
async fn relay_recv(ws: &mut Relay) -> Result<(FrameHeader, Vec<u8>, Vec<Value>), String> {
    let mut control = Vec::new();
    loop {
        match ws.next().await? {
            Message::Text(t) if t == "ping" => ws.0.send(Message::text("pong")).await.unwrap(),
            Message::Text(t) => control.push(serde_json::from_str(&t).unwrap()),
            Message::Binary(bytes) => {
                let frame = decode_envelope(&bytes).map_err(|e| e.code.to_owned())?;
                return Ok((frame.header, frame.body.to_vec(), control));
            }
            m => return Err(format!("{m:?}")),
        }
    }
}

async fn relay_exchange(
    ws: &mut Relay,
    header: &FrameHeader,
    body: &[u8],
) -> Result<(FrameHeader, Vec<u8>, Vec<Value>), String> {
    relay_send(ws, header, body).await;
    let (reply, body, control) = relay_recv(ws).await?;
    if body.first() == Some(&255) {
        return Err(String::from_utf8_lossy(&body[1..]).into_owned());
    }
    Ok((reply, body, control))
}

/// How many relay acks rode along with a reply.
fn acks(control: &[Value]) -> usize {
    control.iter().filter(|c| c["t"] == "ack").count()
}

async fn relay_session(
    ws: &mut Relay,
    host: &str,
    bundle: &HostKeyBundle,
    phone: &DeviceKeys,
    now: u64,
) -> Result<SessionClient, String> {
    let (m1, pending) = open_session(phone, &bundle.host_id, noise_key(bundle), now, None).unwrap();
    let (_, body, _) = relay_exchange(
        ws,
        &env(host, &phone.device_id, FrameType::Command, false, None),
        &[&[3u8][..], m1.as_slice()].concat(),
    )
    .await?;
    pending.finish(&body[1..]).map_err(|e| e.code.to_owned())
}

async fn relay_cmd(
    ws: &mut Relay,
    host: &str,
    s: &mut SessionClient,
    method: &str,
    params: Value,
    now: u64,
) -> Result<Value, String> {
    let wire = s.command(method, params, &cid(), now).unwrap();
    let (_, body, _) = relay_exchange(
        ws,
        &env(host, &s.device_id, FrameType::Command, false, None),
        &[&[4u8][..], wire.as_slice()].concat(),
    )
    .await?;
    s.read_reply(&body[1..], now).map_err(|e| e.code.to_owned())
}

#[tokio::test]
async fn a_subscribed_phone_reads_the_hosts_next_task_event_through_the_relay() {
    let mut h = Harness::start(None).await;
    let phone = DeviceKeys::generate();
    h.pair(&phone).await;
    let relay = FakeRelay::new().await;
    let bundle = h.bundle().await;
    let host = jwk_thumbprint(&bytes(&json!(bundle.signing_key)).try_into().unwrap());
    relay.enable(&mut h).await;
    let mut socket = relay
        .accept(
            &host,
            json!({"v":1,"role":"host","t":"hello","generation":1}),
        )
        .await
        .unwrap();
    let now = h.now();
    let mut session = relay_session(&mut socket, &host, &bundle, &phone, now)
        .await
        .unwrap();
    let head = relay_cmd(
        &mut socket,
        &host,
        &mut session,
        "events.resume",
        json!({}),
        now,
    )
    .await
    .unwrap()["result"]
        .clone();
    let cursor = head["seq"].as_u64().unwrap();
    let reply = relay_cmd(
        &mut socket,
        &host,
        &mut session,
        "events.resume",
        json!({"storeId":head["storeId"], "after_seq":cursor, "subscribe":true}),
        now,
    )
    .await
    .unwrap();
    assert_eq!(reply["result"]["seq"], cursor);
    submit_one(&mut h, task_event("relay-task", "relay-workflow")).await;
    let (header, bytes, _) = relay_recv(&mut socket).await.unwrap();
    assert_eq!(header.frame_type, FrameType::Event);
    assert_eq!(header.device_id, phone.device_id);
    assert_eq!(bytes[0], 5);
    let page = session.read_reply(&bytes[1..], now).unwrap()["result"].clone();
    assert_eq!(seqs(&page), vec![cursor + 1]);
    assert_eq!(
        page["events"][0]["subject"],
        json!({"kind":"workflow","id":"relay-workflow"})
    );
    h.daemon.shutdown().await;
}

#[tokio::test]
async fn relay_connects_with_proof_and_ignores_garbage() {
    let mut h = Harness::start(None).await;
    let relay = FakeRelay::new().await;
    relay.enable(&mut h).await;
    let bundle = h.bundle().await;
    let host = jwk_thumbprint(&bytes(&json!(bundle.signing_key)).try_into().unwrap());
    let (d, e, f) = (
        DeviceKeys::generate(),
        DeviceKeys::generate(),
        DeviceKeys::generate(),
    );
    h.pair(&d).await;
    h.pair(&e).await;
    // The host connects with a DPoP proof and its allowlist generation, then syncs both tables.
    let mut ws = relay
        .accept(
            &host,
            json!({"v": 1, "role": "host", "t": "hello", "generation": 7}),
        )
        .await
        .unwrap();
    let now = h.now();
    let stranger = env(&host, "device-12345678", FrameType::Pairing, false, None);
    // Garbage that is not an envelope, or an envelope for another host, is dropped without a reply.
    for junk in [
        vec![0u8; 3],
        b"TR".to_vec(),
        b"XX".to_vec(),
        vec![0x54, 0x52, 0x01, 0x00, 0x01, b'{'],
        vec![0x54, 0x52, 0x02, 0x00, 0x01, 0x00],
    ] {
        ws.0.send(Message::binary(junk.clone())).await.unwrap();
    }
    relay_send(
        &mut ws,
        &env(
            "host_0123456789abcdef0123456",
            "device-12345678",
            FrameType::Command,
            false,
            None,
        ),
        &[1],
    )
    .await;
    relay_send(
        &mut ws,
        &env(
            "host_0123456789abcdef0123456",
            "device-12345678",
            FrameType::Pairing,
            false,
            None,
        ),
        &[1],
    )
    .await;
    relay_send(&mut ws, &stranger, &[1]).await;
    // The first binary reply answers the first valid frame: the signed bundle, routed back to the sender.
    let (reply, body, control) = relay_recv(&mut ws).await.unwrap();
    assert_eq!(body[0], 1);
    assert_eq!(
        (reply.device_id.as_str(), reply.frame_type),
        ("device-12345678", FrameType::Pairing)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&body[1..]).unwrap()["hostId"],
        bundle.host_id
    );
    // Fresh approvals are announced as pairing intents; nothing was acked for the dropped frames.
    assert_eq!(acks(&control), 0);
    assert!(
        control
            .iter()
            .all(|c| matches!(c["t"].as_str(), Some("pairing.open" | "pairing.approve"))),
        "{control:?}"
    );
    // Wrong frame-type/op combinations are dropped: the next valid frame is answered first.
    for (frame_type, op) in [
        (FrameType::Pairing, 3u8),
        (FrameType::Pairing, 4),
        (FrameType::Command, 1),
        (FrameType::Command, 2),
        (FrameType::Command, 0),
        (FrameType::Command, 5),
        (FrameType::Response, 3),
        (FrameType::Event, 4),
    ] {
        relay_send(
            &mut ws,
            &env(&host, "device-12345678", frame_type, false, None),
            &[op],
        )
        .await;
    }
    relay_send(
        &mut ws,
        &env(&host, "device-12345678", FrameType::Pairing, false, None),
        &[1],
    )
    .await;
    let (_, body, control) = relay_recv(&mut ws).await.unwrap();
    assert_eq!((body[0], acks(&control)), (1, 0));
    // Live traffic: two devices hold sessions through the relay; replies are routed and sealed per device.
    let mut sd = relay_session(&mut ws, &host, &bundle, &d, now)
        .await
        .unwrap();
    let mut se = relay_session(&mut ws, &host, &bundle, &e, now)
        .await
        .unwrap();
    assert_eq!(
        relay_cmd(&mut ws, &host, &mut sd, "remote.ping", json!({}), now)
            .await
            .unwrap()["result"]["ok"],
        true
    );
    let wire = se.command("remote.ping", json!({}), &cid(), now).unwrap();
    let (reply, body, _) = relay_exchange(
        &mut ws,
        &env(&host, &e.device_id, FrameType::Command, false, None),
        &[&[4u8][..], wire.as_slice()].concat(),
    )
    .await
    .unwrap();
    assert_eq!(
        (reply.device_id.as_str(), reply.frame_type),
        (e.device_id.as_str(), FrameType::Response)
    );
    assert_eq!(
        sd.read_reply(&body[1..], now).unwrap_err().code,
        codes::NOISE_DECRYPT
    );
    assert_eq!(
        se.read_reply(&body[1..], now).unwrap()["result"]["ok"],
        true
    );
    // An invalid op from D evicts D's own channel (fail closed); E's session is untouched.
    relay_send(
        &mut ws,
        &env(&host, &d.device_id, FrameType::Command, false, None),
        &[5],
    )
    .await;
    assert_eq!(
        relay_cmd(&mut ws, &host, &mut sd, "remote.ping", json!({}), now)
            .await
            .unwrap_err(),
        codes::SESSION_UNKNOWN
    );
    assert_eq!(
        relay_cmd(&mut ws, &host, &mut se, "remote.ping", json!({}), now)
            .await
            .unwrap()["result"]["ok"],
        true
    );
    assert_eq!(h.sessions().await, 1);
    // A new approval bumps the allowlist generation; the host re-sends allowlist.sync.
    h.pair(&f).await;
    // Pairing also publishes a pairing intent and the host may ping, so skip other control
    // frames until the allowlist update arrives (bounded).
    let sync: Value = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let Message::Text(text) = ws.next().await.unwrap() else {
                continue;
            };
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                if v["t"] == "allowlist.sync" {
                    break v;
                }
            }
        }
    })
    .await
    .expect("allowlist.sync after pairing");
    assert_eq!(
        (sync["t"].clone(), sync["devices"].as_array().unwrap().len()),
        (json!("allowlist.sync"), 3)
    );
    // A clean relay close makes the host reconnect with a fresh proof and both syncs again.
    ws.0.close(None).await.unwrap();
    ws.expect_closed().await;
    drop(ws);
    let mut ws = relay
        .accept(
            &host,
            json!({"v": 1, "role": "host", "t": "hello", "generation": 8}),
        )
        .await
        .unwrap();
    relay_send(&mut ws, &stranger, &[1]).await;
    assert_eq!(relay_recv(&mut ws).await.unwrap().1[0], 1);
    drop(ws);
    h.daemon.shutdown().await;
}

#[tokio::test]
async fn relay_routes_devices_but_refuses_identity_substitution() {
    let mut h = Harness::start(None).await;
    let relay = FakeRelay::new().await;
    relay.enable(&mut h).await;
    let bundle = h.bundle().await;
    let host = jwk_thumbprint(&bytes(&json!(bundle.signing_key)).try_into().unwrap());
    let (d, e) = (DeviceKeys::generate(), DeviceKeys::generate());
    h.pair(&d).await;
    h.pair(&e).await;
    let hello = json!({"v": 1, "role": "host", "t": "hello", "generation": 1});
    let mut ws = relay.accept(&host, hello.clone()).await.unwrap();
    let now = h.now();
    // E's routing header carrying D's handshake: D's session is opened, then closed again, the
    // reply is FRAME.MALFORMED and no session survives.
    let (m1, pending) = open_session(&d, &bundle.host_id, noise_key(&bundle), now, None).unwrap();
    drop(pending);
    let as_e = env(&host, &e.device_id, FrameType::Command, false, None);
    let err = relay_exchange(&mut ws, &as_e, &[&[3u8][..], m1.as_slice()].concat())
        .await
        .unwrap_err();
    assert_eq!(err, codes::FRAME_MALFORMED);
    assert_eq!(h.sessions().await, 0);
    // D's own header completes the handshake; the reply is routed to D as a response frame.
    let (m1, pending) = open_session(&d, &bundle.host_id, noise_key(&bundle), now, None).unwrap();
    let (reply, body, _) = relay_exchange(
        &mut ws,
        &env(&host, &d.device_id, FrameType::Command, false, None),
        &[&[3u8][..], m1.as_slice()].concat(),
    )
    .await
    .unwrap();
    assert_eq!(
        (reply.device_id.as_str(), reply.frame_type),
        (d.device_id.as_str(), FrameType::Response)
    );
    let mut sd = pending.finish(&body[1..]).unwrap();
    // D's records under E's header reach a channel without a session: E's id is told
    // SESSION_UNKNOWN and D's session is untouched.
    assert_eq!(
        relay_exchange(&mut ws, &as_e, &[4, 0, 0])
            .await
            .unwrap_err(),
        codes::SESSION_UNKNOWN
    );
    assert_eq!(h.sessions().await, 1);
    assert_eq!(
        relay_cmd(&mut ws, &host, &mut sd, "remote.ping", json!({}), now)
            .await
            .unwrap()["result"]["ok"],
        true
    );
    drop(ws);
    h.daemon.shutdown().await;
}

#[tokio::test]
async fn relay_held_envelopes_require_matching_routing() {
    let mut h = Harness::start(None).await;
    let relay = FakeRelay::new().await;
    relay.enable(&mut h).await;
    let bundle = h.bundle().await;
    let host = jwk_thumbprint(&bytes(&json!(bundle.signing_key)).try_into().unwrap());
    let d = DeviceKeys::generate();
    h.pair(&d).await;
    let mut ws = relay
        .accept(
            &host,
            json!({"v": 1, "role": "host", "t": "hello", "generation": 1}),
        )
        .await
        .unwrap();
    let now = h.now();
    let sd = relay_session(&mut ws, &host, &bundle, &d, now)
        .await
        .unwrap();
    let id = cid();
    let inner = sd
        .seal_offline("orc.prompt", json!({"text": "held"}), &id, now, 60_000)
        .unwrap();
    // Outer/sealed routing mismatches are dropped: no ack, no execution.
    relay_send(
        &mut ws,
        &env(
            &host,
            &d.device_id,
            FrameType::Command,
            true,
            Some("other-command-1"),
        ),
        &inner,
    )
    .await;
    relay_send(
        &mut ws,
        &env(
            &host,
            "device-12345678",
            FrameType::Command,
            true,
            Some(&id),
        ),
        &inner,
    )
    .await;
    let mut dedupe = env(&host, &d.device_id, FrameType::Command, true, Some(&id));
    dedupe.dedupe_key = Some("dedupe-0001".into());
    relay_send(&mut ws, &dedupe, &inner).await;
    relay_send(
        &mut ws,
        &env(
            &host,
            "device-unknown01",
            FrameType::Command,
            true,
            Some(&id),
        ),
        &inner,
    )
    .await;
    // Only holdable methods travel offline, and only in frame types that may be held.
    let ping = cid();
    let sealed_ping = sd
        .seal_offline("remote.ping", json!({}), &ping, now, 60_000)
        .unwrap();
    relay_send(
        &mut ws,
        &env(&host, &d.device_id, FrameType::Command, true, Some(&ping)),
        &sealed_ping,
    )
    .await;
    ws.0.send(Message::binary(raw_envelope(
        &env(&host, &d.device_id, FrameType::Event, true, Some(&id)),
        &inner,
    )))
    .await
    .unwrap();
    // The matching delivery is the only one acked and executed; the receipt is sealed for D.
    let held = env(&host, &d.device_id, FrameType::Command, true, Some(&id));
    let (reply, sealed, control) = relay_exchange(&mut ws, &held, &inner).await.unwrap();
    assert_eq!(acks(&control), 1, "{control:?}");
    assert_eq!(control[0]["acks"][0]["dedupeKey"], json!(id));
    assert_eq!(
        (
            reply.frame_type,
            reply.command_id.as_deref(),
            reply.holdable
        ),
        (FrameType::Response, Some(id.as_str()), false)
    );
    let receipt = sd.open_receipt(&sealed, now).unwrap();
    assert_eq!(
        (
            receipt["commandId"].clone(),
            receipt["duplicate"].clone(),
            receipt["origin"].clone()
        ),
        (json!(id), json!(false), json!("held"))
    );
    // Redelivery: acked again, the sealed receipt is a duplicate, nothing runs twice.
    let (_, sealed_again, control) = relay_exchange(&mut ws, &held, &inner).await.unwrap();
    assert_eq!(control[0]["acks"][0]["dedupeKey"], json!(id));
    assert_eq!(
        sd.open_receipt(&sealed_again, now).unwrap()["duplicate"],
        true
    );
    let executed = h
        .store_events()
        .await
        .into_iter()
        .filter(|e| e["type"] == "REMOTE.COMMAND.ACCEPTED" && e["payload"]["command_id"] == id)
        .count();
    assert_eq!(executed, 1);
    // A revoked device's held frame is dropped without an ack (the host cannot open it any more);
    // the connection stays up and only the allowlist re-sync is sent.
    h.call("device.revoke", json!({"deviceId": d.device_id}))
        .await;
    let later = cid();
    let sealed_later = sd
        .seal_offline(
            "orc.prompt",
            json!({"text": "after revoke"}),
            &later,
            now,
            60_000,
        )
        .unwrap();
    relay_send(
        &mut ws,
        &env(&host, &d.device_id, FrameType::Command, true, Some(&later)),
        &sealed_later,
    )
    .await;
    let probe = env(&host, "device-12345678", FrameType::Pairing, false, None);
    relay_send(&mut ws, &probe, &[1]).await;
    // The probe is answered and the allowlist re-sync (350 ms tick) no longer lists D; no ack
    // is ever sent for the revoked device's frame, whichever order the two arrive in.
    let (mut answered, mut synced, mut revoked_acks) = (false, false, 0);
    tokio::time::timeout(WAIT, async {
        while !(answered && synced) {
            match ws.next().await.unwrap() {
                Message::Text(t) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    if v["t"] == "ack" {
                        revoked_acks += 1;
                    }
                    if v["t"] == "allowlist.sync" {
                        assert!(
                            v["devices"]
                                .as_array()
                                .unwrap()
                                .iter()
                                .all(|x| x["deviceId"] != d.device_id),
                            "{v}"
                        );
                        synced = true;
                    }
                }
                Message::Binary(b) => {
                    assert_eq!(decode_envelope(&b).unwrap().body[0], 1);
                    answered = true;
                }
                m => panic!("{m:?}"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(revoked_acks, 0);
    drop(ws);
    h.daemon.shutdown().await;
}

#[tokio::test]
async fn relay_reconnects_after_bad_control_frames() {
    let mut h = Harness::start(None).await;
    let relay = FakeRelay::new().await;
    relay.enable(&mut h).await;
    let bundle = h.bundle().await;
    let host = jwk_thumbprint(&bytes(&json!(bundle.signing_key)).try_into().unwrap());
    let hello = json!({"v": 1, "role": "host", "t": "hello", "generation": 1});
    // Non-JSON control text: fail closed, reconnect with a fresh proof.
    let mut ws = relay.accept(&host, hello.clone()).await.unwrap();
    ws.0.send(Message::text("not json")).await.unwrap();
    ws.expect_closed().await;
    drop(ws);
    // Oversize binary (the same 1 MiB socket cap): reconnect again.
    let mut ws = relay.accept(&host, hello.clone()).await.unwrap();
    // The host may reset as soon as it reads the oversized header, before the body lands.
    let _ =
        ws.0.send(Message::binary(vec![0u8; MAX_FRAME_BYTES + 1]))
            .await;
    ws.expect_closed().await;
    drop(ws);
    // Then a healthy connection serves.
    let mut ws = relay.accept(&host, hello).await.unwrap();
    relay_send(
        &mut ws,
        &env(&host, "device-12345678", FrameType::Pairing, false, None),
        &[1],
    )
    .await;
    assert_eq!(relay_recv(&mut ws).await.unwrap().1[0], 1);
    drop(ws);
    h.daemon.shutdown().await;
}

#[tokio::test]
async fn relay_reconnects_after_stale_allowlist_or_bad_hello() {
    let mut h = Harness::start(None).await;
    let relay = FakeRelay::new().await;
    relay.enable(&mut h).await;
    let bundle = h.bundle().await;
    let host = jwk_thumbprint(&bytes(&json!(bundle.signing_key)).try_into().unwrap());
    let hello = json!({"v": 1, "role": "host", "t": "hello", "generation": 1});
    // ALLOWLIST_STALE: the host hangs up instead of serving a stale registry.
    let mut ws = relay.accept(&host, hello.clone()).await.unwrap();
    ws.0.send(Message::text(r#"{"t":"error","code":"ALLOWLIST_STALE"}"#))
        .await
        .unwrap();
    ws.expect_closed().await;
    drop(ws);
    // An allocation without a generation is refused before any sync.
    let mut ws = relay
        .accept_only(&host, json!({"v": 1, "role": "host", "t": "hello"}))
        .await
        .unwrap();
    ws.expect_closed().await;
    drop(ws);
    // A valid hello recovers.
    let mut ws = relay.accept(&host, hello).await.unwrap();
    relay_send(
        &mut ws,
        &env(&host, "device-12345678", FrameType::Pairing, false, None),
        &[1],
    )
    .await;
    assert_eq!(relay_recv(&mut ws).await.unwrap().1[0], 1);
    drop(ws);
    h.daemon.shutdown().await;
}
