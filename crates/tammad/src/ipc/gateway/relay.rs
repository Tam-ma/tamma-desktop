use super::*;
use std::collections::{HashMap, HashSet};
use tamma_saqr::envelope::{decode_envelope, encode_envelope, FrameType};
use tokio_tungstenite::{connect_async_with_config, tungstenite::client::IntoClientRequest};
use url::Url;

pub(super) fn endpoint(base: &str, handle: &str) -> Result<Url, Error> {
    let mut url = Url::parse(base)?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    let scheme = match url.scheme() {
        "https" | "wss" => "wss",
        "http" | "ws" if local => "ws",
        _ => return Err("relay must use TLS".into()),
    };
    if url.password().is_some()
        || !url.username().is_empty()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
    {
        return Err("expected a relay origin".into());
    }
    url.set_scheme(scheme).map_err(|_| "invalid relay scheme")?;
    url.set_path(&format!("/v1/hosts/{handle}/connect"));
    Ok(url)
}
pub(super) async fn run(saqr_host: Arc<SaqrHost>, svc: Arc<Saqr>, base: String) {
    let mut delay = SECOND;
    loop {
        let started = tokio::time::Instant::now();
        if let Err(e) = connect(saqr_host.clone(), svc.clone(), &base).await {
            tracing::warn!(error=%e,"relay connection ended");
        }
        if started.elapsed() > 60 * SECOND {
            delay = SECOND;
        }
        let jitter = u64::from(tamma_saqr::util::random_bytes::<1>()[0]);
        sleep(delay + Duration::from_millis(jitter)).await;
        delay = (delay * 2).min(30 * SECOND);
    }
}
/// How long an `allowlist.sync` or `allowlist.revoke` may go unconfirmed before it is sent again.
const CONTROL_RETRY: Duration = Duration::from_secs(2);
/// Frames queued for one device while an earlier one is still being routed.
const MAX_QUEUED_PER_DEVICE: usize = 64;
/// Relay errors about a single frame (it is dropped, the connection stays). Any other error
/// answers this host's own control messages: reconnect and send the allowlist again.
const FRAME_ERRORS: &[&str] = &[
    "DEVICE_OFFLINE",
    "FRAME_TOO_LARGE",
    "FRAME_TYPE_NOT_ALLOWED",
    "MALFORMED_FRAME",
    "NOT_HOLDABLE",
    "PAIRING_UNAVAILABLE",
    "QUEUE_FULL",
    "RATE_LIMITED",
    "ROUTING_MISMATCH",
];

type Peers = Arc<std::sync::Mutex<HashMap<String, Channel>>>;

fn lock_peers(peers: &Peers) -> std::sync::MutexGuard<'_, HashMap<String, Channel>> {
    peers.lock().unwrap_or_else(|p| p.into_inner())
}

/// Test binaries only: device id -> how long each of its relayed frames waits before routing.
fn test_route_delays() -> &'static std::sync::Mutex<HashMap<String, u64>> {
    static DELAYS: std::sync::OnceLock<std::sync::Mutex<HashMap<String, u64>>> =
        std::sync::OnceLock::new();
    DELAYS.get_or_init(Default::default)
}

/// Holds back routing of `device_id`'s relayed frames by `ms` (a slow command stand-in), for
/// tests. Release builds ignore it.
#[doc(hidden)]
pub fn delay_relay_routing_for_tests(device_id: &str, ms: u64) {
    if cfg!(debug_assertions) {
        if let Ok(mut delays) = test_route_delays().lock() {
            delays.insert(device_id.to_owned(), ms);
        }
    }
}

/// A revoke sent to the relay and not yet covered by a confirmed allowlist.
struct PendingRevoke {
    device: String,
    sent: tokio::time::Instant,
    /// The first allowlist generation seen after the revoke: confirming it confirms the revoke.
    floor: Option<u64>,
}

/// One routed frame's outcome: its device lane (`None` for sealed held frames) and replies.
type Routed = (Option<String>, Result<Vec<Message>, Error>);

async fn connect(saqr_host: Arc<SaqrHost>, svc: Arc<Saqr>, base: &str) -> Result<(), Error> {
    let host = svc.relay_handle()?;
    let url = endpoint(base, &host)?;
    let mut req = format!("{url}?role=host").into_client_request()?;
    req.headers_mut()
        .insert("dpop", svc.relay_auth(url.as_str())?.parse()?);
    let bootstrap = svc.clone();
    let (initial, _) = tokio::task::spawn_blocking(move || bootstrap.relay_state()).await??;
    req.headers_mut().insert(
        "x-tamma-allowlist-generation",
        initial["generation"].to_string().parse()?,
    );
    let (mut ws, _) = timeout(
        15 * SECOND,
        connect_async_with_config(req, Some(limits()), true),
    )
    .await??;
    let hello = timeout(10 * SECOND, ws.next())
        .await?
        .ok_or("relay closed before hello")??;
    let hello: Value = serde_json::from_str(hello.to_text()?)?;
    let allocation = hello["generation"]
        .as_u64()
        .filter(|_| hello["t"] == "hello" && hello["role"] == "host" && hello["v"] == 1)
        .ok_or("invalid relay allocation")?;
    tracing::info!(generation = allocation, "host relay connected");
    let mut closed = saqr_host.sessions_closed.subscribe();
    let peers: Peers = Arc::default();
    let (routed_tx, mut routed_rx) = tokio::sync::mpsc::unbounded_channel::<Routed>();
    // Frames of one device are routed in order, one at a time; other devices don't wait.
    let mut busy: HashSet<String> = HashSet::new();
    let mut queued: HashMap<String, std::collections::VecDeque<Vec<u8>>> = HashMap::new();
    let mut sent = HashSet::new();
    // The allowlist generation the relay confirmed (`allowlist.ok`), and the one sent and
    // awaiting confirmation. Only a confirmation moves `confirmed`.
    let mut confirmed: Option<u64> = None;
    let mut awaiting: Option<(u64, tokio::time::Instant)> = None;
    let mut revokes: Vec<PendingRevoke> = Vec::new();
    let mut timer = tokio::time::interval(Duration::from_millis(350));
    let mut ready = false;
    let mut last_ping = tokio::time::Instant::now();
    let mut last_pong = last_ping;
    let _published = Published(svc.clone(), RouteKind::Relay);
    let dispatch = |lane: Option<String>, data: Vec<u8>| {
        let runtime = svc.clone();
        let host_ref = saqr_host.clone();
        let expected = host.clone();
        let peers = peers.clone();
        let done = routed_tx.clone();
        tokio::task::spawn_blocking(move || {
            let result = route(&host_ref, &runtime, &expected, &peers, &data);
            let _ = done.send((lane, result));
        });
    };
    loop {
        enum Tick {
            Timer,
            Incoming(Option<Message>),
            Closed(Result<Arc<tamma_saqr::SessionsClosed>, RecvError>),
            Routed(Routed),
        }
        let event = tokio::select! {
            _ = timer.tick() => Tick::Timer,
            message = ws.next() => Tick::Incoming(message.transpose()?),
            notice = closed.recv() => Tick::Closed(notice),
            Some(done) = routed_rx.recv() => Tick::Routed(done),
        };
        match event {
            Tick::Closed(notice) => {
                // Drop the relayed channels of dropped sessions now, not at their next frame.
                lock_peers(&peers).retain(|device, peer| {
                    closed_reason(&notice, peer.session.as_deref(), Some(device), &svc).is_none()
                });
                match notice {
                    Ok(c) => {
                        if let Some(device) = &c.revoked_device {
                            // End the device's relay access now: its relay sockets close and
                            // its held frames are refused, without waiting for a sync. It is
                            // sent again until a confirmed allowlist covers it.
                            ws.send(revoke_message(device)).await?;
                            revokes.push(PendingRevoke {
                                device: device.clone(),
                                sent: tokio::time::Instant::now(),
                                floor: None,
                            });
                            // Send the allowlist on the next tick, not after a retry wait.
                            awaiting = None;
                        }
                    }
                    Err(RecvError::Closed) => return Err("host closed".into()),
                    // A missed notice may have been a revoke: send the whole allowlist again.
                    Err(RecvError::Lagged(_)) => {
                        confirmed = None;
                        awaiting = None;
                    }
                }
            }
            Tick::Routed((lane, result)) => {
                if let Ok(messages) = result {
                    for m in messages {
                        ws.send(m).await?;
                    }
                }
                if let Some(device) = lane {
                    match queued.get_mut(&device).and_then(|q| q.pop_front()) {
                        Some(next) => dispatch(Some(device), next),
                        None => {
                            busy.remove(&device);
                            queued.remove(&device);
                        }
                    }
                }
            }
            Tick::Timer => {
                if last_pong.elapsed() > 75 * SECOND {
                    return Err("relay heartbeat timed out".into());
                }
                if last_ping.elapsed() > 25 * SECOND {
                    ws.send(Message::text("ping")).await?;
                    last_ping = tokio::time::Instant::now();
                }
                if svc.relay_handle()? != host {
                    return Err("host identity changed".into());
                }
                let runtime = svc.clone();
                let (list, intents) =
                    tokio::task::spawn_blocking(move || runtime.relay_state()).await??;
                let want = list["generation"]
                    .as_u64()
                    .ok_or("allowlist without a generation")?;
                for revoke in revokes.iter_mut().filter(|r| r.floor.is_none()) {
                    revoke.floor = Some(want);
                }
                revokes.retain(|r| !confirmed.is_some_and(|c| r.floor.is_some_and(|f| c >= f)));
                for revoke in revokes.iter_mut() {
                    if revoke.sent.elapsed() >= CONTROL_RETRY {
                        ws.send(revoke_message(&revoke.device)).await?;
                        revoke.sent = tokio::time::Instant::now();
                    }
                }
                let resend =
                    awaiting.is_none_or(|(g, at)| g != want || at.elapsed() >= CONTROL_RETRY);
                if confirmed != Some(want) && resend {
                    ws.send(Message::text(list.to_string())).await?;
                    awaiting = Some((want, tokio::time::Instant::now()));
                }
                if !ready {
                    ws.send(Message::text(r#"{"t":"hold.sync"}"#)).await?;
                    svc.gateway_route(RouteKind::Relay, Some(url.as_str()))?;
                    ready = true;
                }
                let mut current = HashSet::new();
                for mut intent in intents {
                    let key = (intent["t"].to_string(), intent["pairingHandle"].to_string());
                    current.insert(key.clone());
                    if !sent.contains(&key) {
                        if let Some(exp) =
                            intent.as_object_mut().and_then(|m| m.remove("expiresAt"))
                        {
                            let ttl = exp
                                .as_u64()
                                .unwrap_or_default()
                                .saturating_sub(tamma_saqr::util::now_ms());
                            if ttl == 0 {
                                continue;
                            }
                            intent["ttlMs"] = json!(ttl);
                        }
                        ws.send(Message::text(intent.to_string())).await?;
                    }
                }
                sent = current;
                if lock_peers(&peers).values().any(|p| p.cursor.is_some()) {
                    let destination = host.clone();
                    let polled = peers.clone();
                    let updates = tokio::task::spawn_blocking(move || {
                        let mut updates = Vec::new();
                        lock_peers(&polled).retain(|device, peer| match peer.events() {
                            Ok(Some(body)) => {
                                let header = tamma_saqr::envelope::FrameHeader {
                                    v: 1,
                                    host_id: destination.clone(),
                                    device_id: device.clone(),
                                    frame_type: FrameType::Event,
                                    holdable: false,
                                    command_id: None,
                                    dedupe_key: None,
                                };
                                if let Ok(bytes) = encode_envelope(&header, &body) {
                                    updates.push(bytes);
                                }
                                true
                            }
                            Ok(None) => true,
                            Err(_) => false,
                        });
                        updates
                    })
                    .await?;
                    for bytes in updates {
                        ws.send(Message::binary(bytes)).await?;
                    }
                }
            }
            Tick::Incoming(message) => match message {
                Some(Message::Binary(data)) => {
                    // Routing runs off this loop, so a slow command never holds back control
                    // messages such as a revoke.
                    let lane = match decode_envelope(&data) {
                        Ok(frame) if !frame.header.holdable => Some(frame.header.device_id),
                        Ok(_) => None,
                        Err(_) => continue,
                    };
                    match lane {
                        Some(device) if busy.contains(&device) => {
                            let queue = queued.entry(device).or_default();
                            if queue.len() < MAX_QUEUED_PER_DEVICE {
                                queue.push_back(data.to_vec());
                            }
                        }
                        Some(device) => {
                            busy.insert(device.clone());
                            dispatch(Some(device), data.to_vec());
                        }
                        None => dispatch(None, data.to_vec()),
                    }
                }
                Some(Message::Close(_)) | None => return Ok(()),
                Some(Message::Text(text)) if text == "pong" => {
                    last_pong = tokio::time::Instant::now()
                }
                Some(Message::Text(control)) => {
                    let v: Value = serde_json::from_str(&control)?;
                    if v["t"] == "allowlist.ok" {
                        if let (Some((g, _)), Some(acked)) = (awaiting, v["generation"].as_u64()) {
                            if acked == g {
                                confirmed = Some(g);
                                awaiting = None;
                            }
                        }
                    } else if v["t"] == "error" {
                        let code = v["code"].as_str().unwrap_or_default();
                        if !FRAME_ERRORS.contains(&code) {
                            // A control message (an allowlist sync or revoke among them) was
                            // refused: start over so the relay's allowlist is sent again.
                            tracing::warn!(code, "relay refused a control message; reconnecting");
                            return Err("relay refused a control message".into());
                        }
                        tracing::debug!(code, "relay refused a frame from this host");
                    }
                }
                _ => {}
            },
        }
    }
}

fn revoke_message(device: &str) -> Message {
    Message::text(json!({"t": "allowlist.revoke", "deviceId": device}).to_string())
}

fn route(
    saqr_host: &Arc<SaqrHost>,
    svc: &Arc<Saqr>,
    host: &str,
    peers: &Peers,
    data: &[u8],
) -> Result<Vec<Message>, Error> {
    let frame = decode_envelope(data)?;
    let mut header = frame.header;
    if header.host_id != host {
        return Err("wrong host".into());
    }
    let delay = test_route_delays()
        .lock()
        .ok()
        .and_then(|d| d.get(&header.device_id).copied());
    if let Some(ms) = delay {
        std::thread::sleep(Duration::from_millis(ms));
    }
    let mut messages = Vec::new();
    let reply = if header.holdable {
        let _ = saqr_host.sync_owner(svc);
        let inner = decode_envelope(frame.body)?;
        if inner.header.device_id != header.device_id
            || inner.header.command_id != header.command_id
            || inner.header.dedupe_key() != header.dedupe_key()
        {
            return Err("sealed routing mismatch".into());
        }
        let result = svc.call(
            "remote.envelope.ingest",
            json!({"frame":b64url(frame.body)}),
        )?;
        messages.push(Message::text(result["ack"].to_string()));
        header.holdable = false;
        result["sealedReceipt"]
            .as_str()
            .and_then(b64url_decode)
            .ok_or("missing sealed receipt")?
    } else {
        // Taken out while it works, so the map is never locked during a command.
        let taken = lock_peers(peers).remove(&header.device_id);
        let mut peer = taken.unwrap_or_else(|| Channel {
            host: saqr_host.clone(),
            svc: svc.clone(),
            session: None,
            cursor: None,
            source: None,
        });
        let allowed = match header.frame_type {
            FrameType::Pairing => matches!(frame.body.first(), Some(1 | 2)),
            FrameType::Command => matches!(frame.body.first(), Some(3 | 4)),
            _ => false,
        };
        if !allowed {
            return Err("unexpected packet".into());
        }
        let reply = peer.packet(frame.body, Some(&header.device_id));
        // Put back only a session that is still open: one revoked meanwhile is dropped.
        if peer.session.as_deref().is_some_and(|s| svc.has_session(s)) {
            lock_peers(peers).insert(header.device_id.clone(), peer);
        }
        reply
    };
    if header.frame_type != FrameType::Pairing {
        header.frame_type = FrameType::Response;
    }
    messages.push(Message::binary(encode_envelope(&header, &reply)?));
    Ok(messages)
}
