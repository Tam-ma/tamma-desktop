//! Sends a sealed desktop-peer frame through the other computer's relay mailbox.
//!
//! The relay keeps one mailbox per host and only holds frames a *device* sends to that
//! mailbox's host. So a peer message goes to the other computer's mailbox
//! (`/v1/hosts/{their handle}/connect?role=device`), authenticated as the device identity this
//! computer was given when the two computers paired, and addressed `hostId = their handle`,
//! `deviceId = our device id`. It is never pushed up this computer's own host socket: the relay
//! refuses that with `ROUTING_MISMATCH` (wrong mailbox) and `NOT_HOLDABLE` (hosts can't hold).
//!
//! Every relay answer for the frame is turned into an outcome straight away: the sealed receipt
//! (delivered live), a hold receipt (held for an offline computer), or a rejection with
//! plain-English copy. Only a live delivery that the other computer never answers waits for the
//! timeout.

use super::{relay, Error, Message};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use std::time::Duration;
use tamma_saqr::envelope::{decode_envelope, encode_envelope, FrameHeader, FrameType};
use tokio::time::{timeout_at, Instant};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{self, client::IntoClientRequest},
};

/// A relay refusal of a peer message, with the relay's error code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RelayRejection {
    pub(crate) code: String,
}

impl RelayRejection {
    pub(crate) fn new(code: impl Into<String>) -> Self {
        Self { code: code.into() }
    }

    /// The code reported to the sender (`RELAY.<relay code>`).
    pub(crate) fn typed_code(&self) -> String {
        format!("RELAY.{}", self.code)
    }

    /// Whether retrying the same message can never succeed without the user acting
    /// (pairing again, or turning on the relay on the other computer).
    pub(crate) fn is_permanent(&self) -> bool {
        matches!(
            self.code.as_str(),
            "ROUTING_MISMATCH"
                | "NOT_HOLDABLE"
                | "FRAME_TYPE_NOT_ALLOWED"
                | "MALFORMED_FRAME"
                | "FRAME_TOO_LARGE"
                | "DEVICE_UNKNOWN"
                | "HOST_REVOKED"
                | "HOST_KEY_MISMATCH"
                | "HOST_MISMATCH"
                | "HOLD_EXPIRED"
                | "DELIVERY_UNCONFIRMED"
                | "BAD_REQUEST"
                | "NOT_FOUND"
                | "METHOD_NOT_ALLOWED"
                | "UPGRADE_REQUIRED"
        )
    }

    /// Plain-English copy for the person sending the message.
    pub(crate) fn message(&self) -> &'static str {
        match self.code.as_str() {
            "ROUTING_MISMATCH" | "HOST_MISMATCH" | "HOST_KEY_MISMATCH" => {
                "The relay couldn't route this message to the other computer. Pair the two computers again, then resend it."
            }
            "NOT_HOLDABLE" => {
                "The relay can't hold this message until the other computer is back online. Pair the two computers again, then resend it."
            }
            "FRAME_TYPE_NOT_ALLOWED" | "MALFORMED_FRAME" => {
                "The relay didn't accept this message. Update Tamma on both computers, then resend it."
            }
            "FRAME_TOO_LARGE" => "This message is too large to send through the relay.",
            "DEVICE_UNKNOWN" => {
                "The other computer hasn't approved this computer on the relay. Turn on the relay on the other computer, or pair the two computers again."
            }
            "HOST_REVOKED" => {
                "The other computer removed this computer. Pair the two computers again to send messages."
            }
            "HOLD_EXPIRED" => {
                "The other computer stayed offline too long, so the relay dropped this message. Resend it."
            }
            "DELIVERY_UNCONFIRMED" => {
                "The relay passed this message to the other computer, but never heard back. It may have arrived, so check the other computer before resending it."
            }
            "BAD_REQUEST" | "NOT_FOUND" | "METHOD_NOT_ALLOWED" | "UPGRADE_REQUIRED" => {
                "The relay address in remote access settings doesn't look like a Tamma relay. Check the relay address, then resend the message."
            }
            "QUEUE_FULL" => {
                "The relay is already holding too many messages for the other computer. Tamma will try again later."
            }
            "RATE_LIMITED" | "CONNECTION_LIMIT" => {
                "Too many messages went through the relay at once. Tamma will try again shortly."
            }
            "ALLOWLIST_STALE" => {
                "The other computer needs to reconnect to the relay before it can take messages. Tamma will try again later."
            }
            "UNAUTHENTICATED" | "DPOP_INVALID" | "DPOP_REPLAYED" => {
                "The relay couldn't confirm this computer's identity. Check this computer's clock; Tamma will try again."
            }
            _ => "The relay couldn't take this message right now. Tamma will try again.",
        }
    }
}

impl std::fmt::Display for RelayRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

/// What the relay did with a peer message.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RelayPeerOutcome {
    /// Delivered live: the other computer's sealed receipt.
    Receipt(Vec<u8>),
    /// The relay is holding the message until the other computer comes back online.
    Held,
    /// A retry of a message the relay already handed to the other computer.
    AlreadyDelivered,
    /// The relay refused the message.
    Rejected(RelayRejection),
}

/// One peer message to send through the other computer's relay mailbox.
pub(crate) struct RelayPeerSend<'a> {
    /// The relay origin (`https://…`, or `http://localhost…` in development).
    pub(crate) base: &'a str,
    /// The other computer's relay mailbox handle.
    pub(crate) handle: &'a str,
    /// This computer's device id in the other computer's registry.
    pub(crate) device_id: &'a str,
    /// Stable per message, so a retry collapses onto the frame the relay already holds.
    pub(crate) command_id: &'a str,
    /// The `Purpose::DesktopPeer` sealed frame.
    pub(crate) sealed_frame: &'a [u8],
}

/// The relay's routing header for a peer message: addressed to the other computer's mailbox,
/// from this computer's paired device id, holdable, deduplicated by command id.
pub(crate) fn peer_frame_header(handle: &str, device_id: &str, command_id: &str) -> FrameHeader {
    FrameHeader {
        v: 1,
        host_id: handle.to_owned(),
        device_id: device_id.to_owned(),
        frame_type: FrameType::Command,
        holdable: true,
        command_id: Some(command_id.to_owned()),
        dedupe_key: Some(command_id.to_owned()),
    }
}

/// Sends one peer message through the relay. `auth` signs a DPoP proof for the given `htu`
/// with this computer's paired device key.
pub(crate) async fn send_peer_via_relay(
    msg: RelayPeerSend<'_>,
    auth: impl FnOnce(&str) -> Result<String, Error>,
    wait: Duration,
) -> Result<RelayPeerOutcome, Error> {
    let deadline = Instant::now() + wait;
    let url = relay::endpoint(msg.base, msg.handle)?;
    let proof = auth(url.as_str())?;
    let mut req = format!("{url}?role=device&deviceId={}", msg.device_id).into_client_request()?;
    req.headers_mut().insert("dpop", proof.parse()?);
    let connected = timeout_at(
        deadline,
        connect_async_with_config(req, Some(super::limits()), true),
    )
    .await
    .map_err(|_| "timed out connecting to the relay")?;
    let mut ws = match connected {
        Ok((ws, _)) => ws,
        Err(tungstenite::Error::Http(response)) => {
            let code = response
                .body()
                .as_deref()
                .and_then(|b| serde_json::from_slice::<Value>(b).ok())
                .and_then(|v| v["error"]["code"].as_str().map(str::to_owned));
            return match code {
                Some(code) => Ok(RelayPeerOutcome::Rejected(RelayRejection::new(code))),
                None => Err(format!("relay refused the connection ({})", response.status()).into()),
            };
        }
        Err(e) => return Err(e.into()),
    };

    let header = peer_frame_header(msg.handle, msg.device_id, msg.command_id);
    let wire = match encode_envelope(&header, msg.sealed_frame) {
        Ok(wire) => wire,
        Err(e) if e.code == tamma_saqr::codes::FRAME_TOO_LARGE => {
            let _ = ws.close(None).await;
            return Ok(RelayPeerOutcome::Rejected(RelayRejection::new(
                "FRAME_TOO_LARGE",
            )));
        }
        Err(e) => return Err(e.message.into()),
    };
    let mut sent = false;
    // Set when the outcome came from an expired or refused hold receipt: the relay keeps
    // re-sending those receipts until the device acknowledges them.
    let mut ack_receipt = false;
    let outcome = loop {
        let next = timeout_at(deadline, ws.next())
            .await
            .map_err(|_| "timed out waiting for the other computer to confirm over the relay")?;
        match next {
            Some(Ok(Message::Text(text))) => {
                let Ok(control) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                match control["t"].as_str() {
                    Some("hello") if !sent => {
                        ws.send(Message::binary(wire.clone())).await?;
                        sent = true;
                    }
                    Some("error") if refers_to(&control["ref"], msg.command_id) => {
                        let code = control["code"].as_str().unwrap_or("INTERNAL");
                        break RelayPeerOutcome::Rejected(RelayRejection::new(code));
                    }
                    Some("hold.receipt") if refers_to(&control, msg.command_id) => {
                        let duplicate = control["duplicate"] == true;
                        match control["state"].as_str() {
                            // Forwarded to the online computer: its sealed receipt follows.
                            Some("held") if control["forwarded"] == true => {}
                            Some("held") => break RelayPeerOutcome::Held,
                            // A retry of a message the relay already handed over.
                            Some("delivered") if duplicate => {
                                break RelayPeerOutcome::AlreadyDelivered
                            }
                            // The other computer just acknowledged it to the relay; its sealed
                            // receipt is on the way, so keep waiting to verify it.
                            Some("delivered") => {}
                            Some("expired") => {
                                ack_receipt = true;
                                let code = if control["reason"] == "DELIVERY_UNCONFIRMED" {
                                    "DELIVERY_UNCONFIRMED"
                                } else {
                                    "HOLD_EXPIRED"
                                };
                                break RelayPeerOutcome::Rejected(RelayRejection::new(code));
                            }
                            _ => {
                                ack_receipt = true;
                                let code = control["reason"].as_str().unwrap_or("QUEUE_FULL");
                                break RelayPeerOutcome::Rejected(RelayRejection::new(code));
                            }
                        }
                    }
                    _ => {}
                }
            }
            Some(Ok(Message::Binary(data))) => {
                if let Ok(env) = decode_envelope(&data) {
                    if env.header.frame_type == FrameType::Response
                        && env.header.command_id.as_deref() == Some(msg.command_id)
                    {
                        break RelayPeerOutcome::Receipt(env.body.to_vec());
                    }
                }
            }
            Some(Ok(Message::Close(frame))) => {
                return match frame.map(|f| u16::from(f.code)) {
                    Some(4003) => Ok(RelayPeerOutcome::Rejected(RelayRejection::new(
                        "HOST_REVOKED",
                    ))),
                    Some(4008) => Ok(RelayPeerOutcome::Rejected(RelayRejection::new(
                        "ALLOWLIST_STALE",
                    ))),
                    _ => Err("the relay closed the connection before answering".into()),
                };
            }
            None => return Err("the relay closed the connection before answering".into()),
            Some(Ok(_)) => {}
            Some(Err(e)) => return Err(e.into()),
        }
    };
    if ack_receipt {
        // The relay re-sends expired and refused receipts until they are acknowledged.
        let ack = serde_json::json!({"t": "receipt.ack", "dedupeKeys": [msg.command_id]});
        let _ = ws.send(Message::text(ack.to_string())).await;
    }
    let _ = ws.close(None).await;
    Ok(outcome)
}

/// Whether a relay error `ref` or hold receipt names this command. An error with no reference
/// is about the connection itself, so it applies too.
fn refers_to(reference: &Value, command_id: &str) -> bool {
    if reference.is_null() {
        return true;
    }
    let command = reference["commandId"].as_str();
    let dedupe = reference["dedupeKey"].as_str();
    (command.is_none() && dedupe.is_none())
        || command == Some(command_id)
        || dedupe == Some(command_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    const HANDLE: &str = "peer-relay-handle-0123456789";
    const DEVICE: &str = "device-0123456789";
    const COMMAND: &str = "0190f000-0000-7000-8000-000000000001";

    /// How the fake relay answers the one frame it receives.
    #[derive(Clone, Copy)]
    enum Relay {
        /// The other computer is online: forwards, then returns its sealed receipt.
        Live,
        /// The other computer is offline: the relay holds the frame.
        Held,
        /// A retry of a frame the other computer already acknowledged.
        Duplicate,
        /// The relay refuses the frame with this code.
        Reject(&'static str),
        /// Refuses the WebSocket upgrade with an HTTP error body.
        RefuseUpgrade(&'static str),
        /// Forwards but the other computer never answers.
        Silent,
        /// The held frame expired; `reason` is the relay's expiry reason.
        Expired(Option<&'static str>),
        /// The relay closes the socket with this close code.
        CloseWith(u16),
    }

    /// What the fake relay saw: the routing header and the client's text controls.
    type Seen = Option<(FrameHeader, Vec<String>)>;

    /// A one-connection stand-in for the relay's device-facing mailbox. It enforces the
    /// relay contract (`host-do.ts`): the frame must be addressed to this mailbox and come
    /// from the connected device id; only device frames may be holdable.
    async fn fake_relay(mode: Relay) -> (String, tokio::task::JoinHandle<Seen>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut seen_path = String::new();
            #[allow(clippy::result_large_err)]
            let callback = |req: &tungstenite::handshake::server::Request,
                            res: tungstenite::handshake::server::Response|
             -> Result<
                tungstenite::handshake::server::Response,
                tungstenite::handshake::server::ErrorResponse,
            > {
                seen_path = req.uri().to_string();
                assert!(req.headers().contains_key("dpop"));
                if let Relay::RefuseUpgrade(code) = mode {
                    let body = format!(r#"{{"error":{{"code":"{code}","message":"x"}}}}"#);
                    let mut err = tungstenite::handshake::server::ErrorResponse::new(Some(body));
                    *err.status_mut() = tungstenite::http::StatusCode::FORBIDDEN;
                    return Err(err);
                }
                Ok(res)
            };
            let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(stream, callback).await else {
                return None;
            };
            assert_eq!(
                seen_path,
                format!("/v1/hosts/{HANDLE}/connect?role=device&deviceId={DEVICE}")
            );
            let hello = r#"{"t":"hello","v":1,"role":"device","hostOnline":true}"#;
            ws.send(Message::text(hello)).await.unwrap();
            let frame = loop {
                match ws.next().await {
                    Some(Ok(Message::Binary(b))) => break b,
                    Some(Ok(_)) => continue,
                    _ => return None,
                }
            };
            let env = decode_envelope(&frame).unwrap();
            let header = env.header.clone();
            let receipt_with = |state: &str,
                                forwarded: bool,
                                duplicate: bool,
                                reason: Option<&str>| {
                Message::text(
                    serde_json::json!({"t":"hold.receipt","dedupeKey":COMMAND,"commandId":COMMAND,
                        "state":state,"forwarded":forwarded,"duplicate":duplicate,"deliveryAttempts":0,
                        "arrivedAt":1,"expiresAt":2,"deliveredAt":null,"expiredAt":null,"reason":reason})
                    .to_string(),
                )
            };
            let receipt = |state: &str, forwarded: bool, duplicate: bool| {
                receipt_with(state, forwarded, duplicate, None)
            };
            let reject = |code: &str| {
                Message::text(
                    serde_json::json!({"t":"error","code":code,"message":"x",
                        "ref":{"frameType":"command","commandId":COMMAND,"dedupeKey":COMMAND}})
                    .to_string(),
                )
            };
            // The relay contract: the mailbox and the connected device must match the header.
            if header.host_id != HANDLE || header.device_id != DEVICE {
                ws.send(reject("ROUTING_MISMATCH")).await.unwrap();
            } else if !header.holdable {
                ws.send(reject("HOST_OFFLINE")).await.unwrap();
            } else {
                match mode {
                    Relay::Live => {
                        ws.send(receipt("held", true, false)).await.unwrap();
                        // The other computer acks before it answers; on that ack the relay
                        // tells the device (`notifyDevice`): delivered, not a duplicate.
                        ws.send(receipt("delivered", true, false)).await.unwrap();
                        let mut back = header.clone();
                        back.frame_type = FrameType::Response;
                        back.holdable = false;
                        back.dedupe_key = None;
                        let bytes = encode_envelope(&back, b"sealed-receipt").unwrap();
                        ws.send(Message::binary(bytes)).await.unwrap();
                    }
                    Relay::Held => ws.send(receipt("held", false, false)).await.unwrap(),
                    Relay::Duplicate => ws.send(receipt("delivered", false, true)).await.unwrap(),
                    Relay::Reject(code) => ws.send(reject(code)).await.unwrap(),
                    Relay::Silent => ws.send(receipt("held", true, false)).await.unwrap(),
                    Relay::Expired(reason) => ws
                        .send(receipt_with("expired", false, false, reason))
                        .await
                        .unwrap(),
                    Relay::CloseWith(code) => {
                        let frame = tungstenite::protocol::CloseFrame {
                            code: code.into(),
                            reason: "closed".into(),
                        };
                        let _ = ws.close(Some(frame)).await;
                    }
                    Relay::RefuseUpgrade(_) => unreachable!(),
                }
            }
            // Keep the socket open until the client closes it, noting its text controls.
            let mut texts = Vec::new();
            while let Some(Ok(m)) = ws.next().await {
                match m {
                    Message::Text(t) => texts.push(t.to_string()),
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            Some((header, texts))
        });
        (base, task)
    }

    async fn send(base: &str, wait: Duration) -> Result<RelayPeerOutcome, Error> {
        send_peer_via_relay(
            RelayPeerSend {
                base,
                handle: HANDLE,
                device_id: DEVICE,
                command_id: COMMAND,
                sealed_frame: b"sealed-frame",
            },
            |htu| {
                assert_eq!(
                    htu,
                    format!("{}/v1/hosts/{HANDLE}/connect", base.replace("http", "ws"))
                );
                Ok("test-proof".to_owned())
            },
            wait,
        )
        .await
    }

    #[test]
    fn header_matches_the_relay_contract() {
        let h = peer_frame_header(HANDLE, DEVICE, COMMAND);
        assert_eq!(h.host_id, HANDLE);
        assert_eq!(h.device_id, DEVICE);
        assert_eq!(h.frame_type, FrameType::Command);
        assert!(h.holdable);
        assert_eq!(h.command_id.as_deref(), Some(COMMAND));
        assert_eq!(h.dedupe_key.as_deref(), Some(COMMAND));
    }

    #[tokio::test]
    async fn live_delivery_returns_the_sealed_receipt() {
        let (base, relay) = fake_relay(Relay::Live).await;
        let outcome = send(&base, Duration::from_secs(10)).await.unwrap();
        assert_eq!(
            outcome,
            RelayPeerOutcome::Receipt(b"sealed-receipt".to_vec())
        );
        let (header, texts) = relay.await.unwrap().expect("relay saw the frame");
        assert_eq!(header, peer_frame_header(HANDLE, DEVICE, COMMAND));
        assert!(
            !texts.iter().any(|t| t.contains("receipt.ack")),
            "a delivered receipt needs no acknowledgement: {texts:?}"
        );
    }

    #[tokio::test]
    async fn expired_hold_reports_unconfirmed_delivery_and_acknowledges_the_receipt() {
        let (base, relay) = fake_relay(Relay::Expired(Some("DELIVERY_UNCONFIRMED"))).await;
        let outcome = send(&base, Duration::from_secs(10)).await.unwrap();
        let RelayPeerOutcome::Rejected(rejection) = outcome else {
            panic!("expected a rejection, got {outcome:?}");
        };
        assert_eq!(rejection.to_string(), rejection.message());
        assert_eq!(rejection.code, "DELIVERY_UNCONFIRMED");
        assert!(rejection.is_permanent());
        assert!(rejection.message().contains("may have arrived"));
        let (_, texts) = relay.await.unwrap().unwrap();
        assert!(
            texts
                .iter()
                .any(|t| t.contains("receipt.ack") && t.contains(COMMAND)),
            "{texts:?}"
        );

        let (base, _relay) = fake_relay(Relay::Expired(None)).await;
        assert_eq!(
            send(&base, Duration::from_secs(10)).await.unwrap(),
            RelayPeerOutcome::Rejected(RelayRejection::new("HOLD_EXPIRED"))
        );
    }

    #[tokio::test]
    async fn relay_close_codes_become_rejections() {
        for (code, expected) in [(4003, "HOST_REVOKED"), (4008, "ALLOWLIST_STALE")] {
            let (base, _relay) = fake_relay(Relay::CloseWith(code)).await;
            let started = std::time::Instant::now();
            assert_eq!(
                send(&base, Duration::from_secs(30)).await.unwrap(),
                RelayPeerOutcome::Rejected(RelayRejection::new(expected))
            );
            assert!(started.elapsed() < Duration::from_secs(5));
        }
    }

    #[tokio::test]
    async fn too_large_message_is_rejected_without_sending() {
        let (base, _relay) = fake_relay(Relay::Silent).await;
        let huge = vec![0u8; tamma_saqr::envelope::MAX_FRAME_BYTES];
        let outcome = send_peer_via_relay(
            RelayPeerSend {
                base: &base,
                handle: HANDLE,
                device_id: DEVICE,
                command_id: COMMAND,
                sealed_frame: &huge,
            },
            |_| Ok("test-proof".to_owned()),
            Duration::from_secs(30),
        )
        .await
        .unwrap();
        assert_eq!(
            outcome,
            RelayPeerOutcome::Rejected(RelayRejection::new("FRAME_TOO_LARGE"))
        );
    }

    #[tokio::test]
    async fn held_delivery_returns_at_once_while_the_other_computer_is_offline() {
        let (base, relay) = fake_relay(Relay::Held).await;
        let started = std::time::Instant::now();
        let outcome = send(&base, Duration::from_secs(30)).await.unwrap();
        assert_eq!(outcome, RelayPeerOutcome::Held);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(relay.await.unwrap().is_some());
    }

    #[tokio::test]
    async fn retry_of_an_already_delivered_message_is_reported_delivered() {
        let (base, _relay) = fake_relay(Relay::Duplicate).await;
        let outcome = send(&base, Duration::from_secs(10)).await.unwrap();
        assert_eq!(outcome, RelayPeerOutcome::AlreadyDelivered);
    }

    #[tokio::test]
    async fn rejection_reaches_the_sender_at_once_with_plain_english() {
        for code in ["ROUTING_MISMATCH", "NOT_HOLDABLE", "QUEUE_FULL"] {
            let (base, _relay) = fake_relay(Relay::Reject(code)).await;
            let started = std::time::Instant::now();
            let outcome = send(&base, Duration::from_secs(30)).await.unwrap();
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "{code} waited for the timeout"
            );
            let RelayPeerOutcome::Rejected(rejection) = outcome else {
                panic!("{code}: expected a rejection, got {outcome:?}");
            };
            assert_eq!(rejection.code, code);
            assert_eq!(rejection.typed_code(), format!("RELAY.{code}"));
            assert_eq!(rejection.is_permanent(), code != "QUEUE_FULL");
            assert_copy_is_plain(rejection.message());
        }
    }

    #[tokio::test]
    async fn refused_connection_is_an_immediate_rejection() {
        let (base, _relay) = fake_relay(Relay::RefuseUpgrade("DEVICE_UNKNOWN")).await;
        let started = std::time::Instant::now();
        let outcome = send(&base, Duration::from_secs(30)).await.unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(
            outcome,
            RelayPeerOutcome::Rejected(RelayRejection::new("DEVICE_UNKNOWN"))
        );
    }

    #[tokio::test]
    async fn only_an_unanswered_live_delivery_waits_for_the_timeout() {
        let (base, _relay) = fake_relay(Relay::Silent).await;
        let err = send(&base, Duration::from_millis(500)).await.unwrap_err();
        assert!(err.to_string().contains("timed out"));
    }

    fn assert_copy_is_plain(copy: &str) {
        let lower = copy.to_lowercase();
        for banned in ["orchestrator", "orc ", "daemon", "tammad", "brain"] {
            assert!(!lower.contains(banned), "{copy:?} mentions {banned}");
        }
    }

    #[test]
    fn every_rejection_has_plain_copy() {
        for code in [
            "ROUTING_MISMATCH",
            "NOT_HOLDABLE",
            "FRAME_TYPE_NOT_ALLOWED",
            "MALFORMED_FRAME",
            "FRAME_TOO_LARGE",
            "DEVICE_UNKNOWN",
            "HOST_REVOKED",
            "HOLD_EXPIRED",
            "QUEUE_FULL",
            "RATE_LIMITED",
            "ALLOWLIST_STALE",
            "DPOP_INVALID",
            "DELIVERY_UNCONFIRMED",
            "BAD_REQUEST",
            "NOT_FOUND",
            "METHOD_NOT_ALLOWED",
            "UPGRADE_REQUIRED",
            "SOMETHING_NEW",
        ] {
            assert_copy_is_plain(RelayRejection::new(code).message());
        }
    }
}
