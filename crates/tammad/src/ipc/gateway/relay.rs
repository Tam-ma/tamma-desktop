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
    let mut peers: HashMap<String, Channel> = HashMap::new();
    let mut sent = HashSet::new();
    let mut generation = Value::Null;
    let mut timer = tokio::time::interval(Duration::from_millis(350));
    let mut ready = false;
    let mut last_ping = tokio::time::Instant::now();
    let mut last_pong = last_ping;
    let _published = Published(svc.clone(), RouteKind::Relay);
    loop {
        enum Tick {
            Timer,
            Incoming(Option<Message>),
            Closed(Result<Arc<tamma_saqr::SessionsClosed>, RecvError>),
        }
        let event = tokio::select! {
            _ = timer.tick() => Tick::Timer,
            message = ws.next() => Tick::Incoming(message.transpose()?),
            notice = closed.recv() => Tick::Closed(notice),
        };
        match event {
            Tick::Closed(notice) => {
                // Drop the relayed channels of dropped sessions now, not at their next frame.
                peers.retain(|_, peer| {
                    closed_reason(&notice, peer.session.as_deref(), &svc).is_none()
                });
                match notice {
                    Ok(c) => {
                        if let Some(device) = &c.revoked_device {
                            // End the device's relay access now: its relay sockets close and
                            // its held frames are refused, without waiting for a sync.
                            ws.send(Message::text(
                                json!({"t": "allowlist.revoke", "deviceId": device}).to_string(),
                            ))
                            .await?;
                        }
                    }
                    Err(RecvError::Closed) => return Err("host closed".into()),
                    Err(RecvError::Lagged(_)) => {}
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
                if generation != list["generation"] {
                    generation = list["generation"].clone();
                    ws.send(Message::text(list.to_string())).await?;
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
                if peers.values().any(|p| p.cursor.is_some()) {
                    let destination = host.clone();
                    let (next, updates) = tokio::task::spawn_blocking(move || {
                        let mut updates = Vec::new();
                        peers.retain(|device, peer| match peer.events() {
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
                        (peers, updates)
                    })
                    .await?;
                    peers = next;
                    for bytes in updates {
                        ws.send(Message::binary(bytes)).await?;
                    }
                }
            }
            Tick::Incoming(message) => match message {
                Some(Message::Binary(data)) => {
                    let runtime = svc.clone();
                    let host_ref = saqr_host.clone();
                    let expected = host.clone();
                    let (next, result) = tokio::task::spawn_blocking(move || {
                        let result = route(&host_ref, &runtime, &expected, &mut peers, &data);
                        (peers, result)
                    })
                    .await?;
                    peers = next;
                    if let Ok(messages) = result {
                        for m in messages {
                            ws.send(m).await?;
                        }
                    }
                }
                Some(Message::Close(_)) | None => return Ok(()),
                Some(Message::Text(text)) if text == "pong" => {
                    last_pong = tokio::time::Instant::now()
                }
                Some(Message::Text(control)) => {
                    let v: Value = serde_json::from_str(&control)?;
                    if v["t"] == "error" && v["code"] == "ALLOWLIST_STALE" {
                        return Err("relay registry stale".into());
                    }
                    if v["t"] == "error" {
                        tracing::debug!(code = %v["code"], "relay refused a frame from this host");
                    }
                }
                _ => {}
            },
        }
    }
}

fn route(
    saqr_host: &Arc<SaqrHost>,
    svc: &Arc<Saqr>,
    host: &str,
    peers: &mut HashMap<String, Channel>,
    data: &[u8],
) -> Result<Vec<Message>, Error> {
    let frame = decode_envelope(data)?;
    let mut header = frame.header;
    if header.host_id != host {
        return Err("wrong host".into());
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
        let mut peer = peers.remove(&header.device_id).unwrap_or_else(|| Channel {
            host: saqr_host.clone(),
            svc: svc.clone(),
            session: None,
            cursor: None,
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
        if peer.session.is_some() {
            peers.insert(header.device_id.clone(), peer);
        }
        reply
    };
    if header.frame_type != FrameType::Pairing {
        header.frame_type = FrameType::Response;
    }
    messages.push(Message::binary(encode_envelope(&header, &reply)?));
    Ok(messages)
}
