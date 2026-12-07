//! Opt-in remote transports. Each socket owns its Noise session and accepts four binary operations.
//! The LAN listener runs only while `remote.lan.enabled` is on, and serves only local-network peers.
mod lan_peers;
mod peer_relay;
mod relay;

pub(super) use peer_relay::{send_peer_via_relay, RelayPeerOutcome, RelayPeerSend, RelayRejection};

use super::{router::ServerState, rpc::RpcError, saqr::SaqrHost};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tamma_saqr::{
    codes,
    routes::RouteKind,
    util::{b64url, b64url_decode},
    ErrorKind, Saqr, SaqrError,
};
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinSet,
    time::{sleep, timeout},
};
use tokio_tungstenite::{
    accept_hdr_async_with_config, connect_async_with_config,
    tungstenite::{
        client::IntoClientRequest,
        handshake::server::{ErrorResponse, Request, Response},
        protocol::WebSocketConfig,
        Message,
    },
};
type Error = Box<dyn std::error::Error + Send + Sync>;
const LIMIT: usize = tamma_saqr::envelope::MAX_FRAME_BYTES;
const SECOND: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Config {
    lan: Lan,
    relay: Relay,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Lan {
    enabled: bool,
    bind: std::net::IpAddr,
    port: u16,
}
impl Default for Lan {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: std::net::Ipv4Addr::UNSPECIFIED.into(),
            port: 47321,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Relay {
    enabled: bool,
    url: String,
}
impl Default for Relay {
    fn default() -> Self {
        Self {
            enabled: false,
            url: "https://tamma-relay.tamma.workers.dev".into(),
        }
    }
}

async fn catalog(state: &ServerState, method: &'static str, params: Value) -> Result<Value, Error> {
    let threads = state
        .threads
        .clone()
        .ok_or("configuration service unavailable")?;
    Ok(
        tokio::task::spawn_blocking(move || threads.call(method, "tammad.gateway", params))
            .await??,
    )
}

async fn read_config(state: &ServerState) -> Result<Config, Error> {
    let result = catalog(state, "config.resolve", json!({"section":"remote"})).await?;
    if result["value"].is_null() {
        return Ok(Config::default());
    }
    let mut cfg: Config = serde_json::from_value(result["value"].clone())?;
    if cfg.relay.url.is_empty() {
        cfg.relay.url = Relay::default().url;
    }
    Ok(cfg)
}

pub(super) async fn settings(
    state: &ServerState,
    method: &str,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    let invalid = |msg: String| RpcError::new(tamma_core::ErrorCode::InvalidParams, msg);
    if method == "remote.config.set" {
        let cfg: Config =
            serde_json::from_value(raw.unwrap_or_default()).map_err(|e| invalid(e.to_string()))?;
        relay::endpoint(&cfg.relay.url, "host").map_err(|e| invalid(e.to_string()))?;
        catalog(
            state,
            "config.set_local",
            json!({"path":"remote","value":cfg}),
        )
        .await
        .map_err(|e| invalid(e.to_string()))?;
        if let Some(host) = &state.saqr {
            host.settings_changed.notify_one();
        }
        return Ok(json!(cfg));
    }
    Ok(json!(read_config(state)
        .await
        .map_err(|e| invalid(e.to_string()))?))
}

pub(crate) async fn supervise(state: Arc<ServerState>) {
    let mut tasks = JoinSet::new();
    let Some(host) = state.saqr.clone() else {
        return;
    };
    let mut previous = None;
    let mut lan_port = reserve_lan_port(None, &Lan::default());
    loop {
        let cfg = read_config(&state).await.unwrap_or_default();
        lan_port = reserve_lan_port(Some(lan_port), &cfg.lan);
        host.set_relay_base(cfg.relay.enabled.then(|| cfg.relay.url.clone()));
        if previous.as_ref() != Some(&cfg) {
            tasks.shutdown().await;
            if cfg.lan.enabled || cfg.relay.enabled {
                let Some(host) = state.saqr.clone() else {
                    return;
                };
                let host_for_open = host.clone();
                if let Ok(Ok(svc)) =
                    tokio::task::spawn_blocking(move || host_for_open.runtime()).await
                {
                    if cfg.lan.enabled {
                        let svc = svc.clone();
                        let lan_host = host.clone();
                        let lan = cfg.lan.clone();
                        tasks.spawn(async move {
                            loop {
                                if let Err(e) =
                                    listen(lan_host.clone(), svc.clone(), &lan, announce).await
                                {
                                    tracing::warn!(error=%e,"LAN gateway unavailable");
                                }
                                sleep(SECOND).await;
                            }
                        });
                    }
                    if cfg.relay.enabled {
                        tasks.spawn(relay::run(host.clone(), svc, cfg.relay.url.clone()));
                    }
                    previous = Some(cfg);
                }
            } else {
                previous = Some(cfg);
            }
        }
        tokio::select! {()=state.shutdown.cancelled()=>break,()=host.settings_changed.notified()=>{},()=sleep(30*SECOND)=>{}}
    }
    tasks.shutdown().await;
}

/// The LAN gateway's configured port stays one of Tamma's own (denied to agent commands)
/// whether or not the gateway is on: it can start listening in the middle of a turn (switched on
/// in Settings, or its retry binding a port that was busy), after a command already started.
fn reserve_lan_port(
    held: Option<tamma_decide::matrix::risky_services::TammaPortGuard>,
    lan: &Lan,
) -> tamma_decide::matrix::risky_services::TammaPortGuard {
    match held {
        Some(guard) if guard.port() == lan.port => guard,
        _ => tamma_decide::matrix::risky_services::register_tamma_port(lan.port),
    }
}

struct Published(Arc<Saqr>, RouteKind);
impl Drop for Published {
    fn drop(&mut self) {
        let _ = self.0.gateway_route(self.1, None);
    }
}
struct Discovery(mdns_sd::ServiceDaemon, String);
impl Drop for Discovery {
    fn drop(&mut self) {
        let _ = self.0.unregister(&self.1);
        let _ = self.0.shutdown();
    }
}
fn announce(addr: SocketAddr, host: &str) -> Result<Discovery, Error> {
    let info = mdns_sd::ServiceInfo::new(
        "_tamma-saqr._tcp.local.",
        host,
        &format!("{host}.local."),
        addr.ip(),
        addr.port(),
        &[("path", "/saqr")][..],
    )?;
    let daemon = Discovery(mdns_sd::ServiceDaemon::new()?, info.get_fullname().into());
    daemon.0.register(info)?;
    Ok(daemon)
}
async fn listen(
    host: Arc<SaqrHost>,
    svc: Arc<Saqr>,
    lan: &Lan,
    announce: impl FnOnce(SocketAddr, &str) -> Result<Discovery, Error>,
) -> Result<(), Error> {
    let listener = TcpListener::bind(SocketAddr::new(lan.bind, lan.port)).await?;
    let mut addr = listener.local_addr()?;
    let _tamma_port = tamma_decide::matrix::risky_services::register_tamma_port(addr.port());
    if addr.ip().is_unspecified() {
        let interfaces = if_addrs::get_if_addrs()?;
        addr = wildcard_route(addr, interfaces.iter().map(if_addrs::Interface::ip))?;
    }
    let _mdns = announce(addr, &svc.host_id()?)
        .inspect_err(|e| tracing::warn!(error=%e,"mDNS unavailable"))
        .ok();
    svc.gateway_route(RouteKind::Lan, Some(&format!("ws://{addr}/saqr")))?;
    let _published = Published(svc.clone(), RouteKind::Lan);
    let unreadable = Arc::new(Unreadable::new(UNREADABLE_SOURCES));
    accept_peers(
        listener,
        lan_peers::allowed,
        tamma_core::descriptors::listeners().clone(),
        |stream| serve(stream, host.clone(), svc.clone(), unreadable.clone()),
    )
    .await
}

/// Choose an address peers can reach on the socket's address family and bound port.
fn wildcard_route(
    mut bound: SocketAddr,
    interfaces: impl Iterator<Item = IpAddr>,
) -> Result<SocketAddr, Error> {
    let candidates: Vec<_> = interfaces
        .filter(|ip| ip.is_ipv4() == bound.is_ipv4() && !ip.is_loopback() && !ip.is_unspecified())
        .collect();
    bound.set_ip(lan_peers::pick_advertised(&candidates).ok_or("no LAN address")?);
    Ok(bound)
}

/// Accepts connections until the listener fails. A peer `allow` refuses is closed before any
/// read or handshake; at most 64 peers are served at once, each holding a place in `budget` (the
/// process's descriptors every listener shares) while it is served. Past either, a peer is
/// closed unread.
async fn accept_peers<F, Fut>(
    listener: TcpListener,
    allow: fn(IpAddr) -> bool,
    budget: Arc<tamma_core::descriptors::Budget>,
    mut serve: F,
) -> Result<(), Error>
where
    F: FnMut(TcpStream) -> Fut,
    Fut: Future<Output = Result<(), Error>> + Send + 'static,
{
    let mut peers = JoinSet::new();
    loop {
        tokio::select! {
            conn = listener.accept() => {
                let (stream, peer) = conn?;
                if !allow(peer.ip()) {
                    drop(stream);
                    lan_peers::note_refused();
                } else if peers.len() < 64 {
                    if let Some(place) = budget.try_take() {
                        let served = serve(stream);
                        peers.spawn(async move {
                            let _place = place;
                            served.await
                        });
                    }
                }
            }
            _ = peers.join_next(), if !peers.is_empty() => {}
        }
    }
}
fn limits() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(LIMIT))
        .max_frame_size(Some(LIMIT))
}

/// Result of transmitting a sealed `Purpose::DesktopPeer` frame to a remote peer's gateway.
#[derive(Debug)]
pub(super) enum PeerWireOutcome {
    Receipt(Vec<u8>),
    Refused(String),
}

/// Sends one binary gateway op (`1` bundle, `2` pair handshake, `3` session open, `6` sealed
/// envelope) to a peer's WebSocket gateway and waits (bounded) for the matching binary reply or
/// `255` refusal code.
pub(super) async fn gateway_rpc_ws(
    route_url: &str,
    op: u8,
    payload: &[u8],
    wait_timeout: Duration,
) -> Result<PeerWireOutcome, Error> {
    let req = route_url.into_client_request()?;
    let (mut ws, _) = timeout(
        wait_timeout,
        connect_async_with_config(req, Some(limits()), true),
    )
    .await??;
    let mut packet = Vec::with_capacity(1 + payload.len());
    packet.push(op);
    packet.extend_from_slice(payload);
    timeout(wait_timeout, ws.send(Message::binary(packet))).await??;
    let reply = loop {
        let next = timeout(wait_timeout, ws.next()).await?;
        match next {
            Some(Ok(Message::Binary(bytes))) => break bytes,
            Some(Ok(Message::Ping(p))) => {
                let _ = timeout(wait_timeout, ws.send(Message::Pong(p))).await;
            }
            Some(Ok(Message::Pong(_))) => continue,
            Some(Ok(Message::Close(_))) | None => {
                return Err("peer closed connection before replying".into());
            }
            Some(Ok(_)) => return Err("unexpected non-binary peer reply".into()),
            Some(Err(e)) => return Err(e.into()),
        }
    };
    let _ = ws.close(None).await;
    let (reply_op, reply_payload) = reply.split_first().ok_or("empty peer gateway reply")?;
    if *reply_op == op {
        Ok(PeerWireOutcome::Receipt(reply_payload.to_vec()))
    } else if *reply_op == 255 {
        Ok(PeerWireOutcome::Refused(
            String::from_utf8_lossy(reply_payload).into_owned(),
        ))
    } else {
        Err("unexpected peer gateway op".into())
    }
}

/// Sends a sealed `Purpose::DesktopPeer` frame to a paired peer's direct WebSocket gateway
/// (`op = 6`) and waits for the peer's sealed receipt (`[6, ...bytes]`) or refusal (`[255, ...code]`).
pub(super) async fn send_peer_envelope_ws(
    route_url: &str,
    sealed_frame: &[u8],
    wait_timeout: Duration,
) -> Result<PeerWireOutcome, Error> {
    gateway_rpc_ws(route_url, 6, sealed_frame, wait_timeout).await
}

async fn serve(
    stream: TcpStream,
    host: Arc<SaqrHost>,
    svc: Arc<Saqr>,
    unreadable: Arc<Unreadable>,
) -> Result<(), Error> {
    let source = stream.peer_addr()?.ip();
    #[allow(clippy::result_large_err)]
    fn check(req: &Request, res: Response) -> Result<Response, ErrorResponse> {
        if req.uri().path() == "/saqr" && req.headers().get("origin").is_none() {
            Ok(res)
        } else {
            let mut err = ErrorResponse::new(None);
            *err.status_mut() = tokio_tungstenite::tungstenite::http::StatusCode::FORBIDDEN;
            Err(err)
        }
    }
    let mut ws = timeout(
        10 * SECOND,
        accept_hdr_async_with_config(stream, check, Some(limits())),
    )
    .await??;
    let mut peer = Channel {
        host,
        svc,
        session: None,
        cursor: None,
        source: Some((source, unreadable)),
    };
    let mut tick = tokio::time::interval(Duration::from_millis(350));
    loop {
        let msg = tokio::select! {
            _=tick.tick(),if peer.cursor.is_some()=>{
                let (next,update)=tokio::task::spawn_blocking(move||{let update=peer.events();(peer,update)}).await?;
                peer=next;
                if let Some(bytes)=update? {timeout(10*SECOND,ws.send(Message::binary(bytes))).await??;}
                continue;
            }
            msg=timeout(120*SECOND,ws.next())=>match msg? {Some(msg)=>msg,None=>break}
        };
        match msg? {
            Message::Binary(data) => {
                let (next, reply) = tokio::task::spawn_blocking(move || {
                    let result = peer.packet(&data, None);
                    (peer, result)
                })
                .await?;
                peer = next;
                timeout(10 * SECOND, ws.send(Message::binary(reply))).await??;
            }
            Message::Ping(_) | Message::Pong(_) => continue,
            _ => break,
        }
    }
    Ok(())
}

struct Channel {
    host: Arc<SaqrHost>,
    svc: Arc<Saqr>,
    session: Option<String>,
    cursor: Option<(String, u64)>,
    /// The LAN peer's address and the budget its fruitless handshakes spend. `None` through the
    /// relay, which is not reachable by anyone on the LAN.
    source: Option<(IpAddr, Arc<Unreadable>)>,
}

/// Fruitless handshakes (see [`fruitless`]) a LAN source may send a minute before its handshakes
/// are refused unread. Separate from the pairing budget, which only a real invitation spends.
const UNREADABLE_PER_MINUTE: usize = 30;
/// LAN sources tracked at once.
const UNREADABLE_SOURCES: usize = 4096;

/// Whether a handshake that failed with `code` cost the host work for nothing, and so spends its
/// source's budget: one the Noise layer could not read, a session open from a device that is not
/// paired and has asked for nothing, or a pairing request naming no invitation. Never
/// `PAIRING.PENDING`: a phone waiting for approval polls with session opens until it is answered.
fn fruitless(code: &str) -> bool {
    [
        codes::NOISE_HANDSHAKE,
        codes::DEVICE_UNKNOWN,
        codes::INVITATION_UNKNOWN,
    ]
    .contains(&code)
}

/// The budget an address spends: an IPv4 address its own, an IPv6 address its /64, since a host
/// on a LAN can send from every address of its prefix. An IPv4 address carried as IPv6
/// (`::ffff:a.b.c.d`, from a dual-stack socket) is its IPv4 address.
fn source_of(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6(std::net::Ipv6Addr::from(
            u128::from(v6) & !((1u128 << 64) - 1),
        )),
        v4 => v4,
    }
}

/// Per LAN source (see [`source_of`]), when its last fruitless handshakes arrived. Past
/// [`UNREADABLE_PER_MINUTE`] in a minute, the source's handshakes are refused before any Noise
/// work, so a flood costs the host a map lookup per packet.
struct Unreadable {
    sources: Mutex<HashMap<IpAddr, VecDeque<Instant>>>,
    max_sources: usize,
}

impl Unreadable {
    fn new(max_sources: usize) -> Self {
        Self {
            sources: Mutex::new(HashMap::new()),
            max_sources,
        }
    }

    /// Whether `source`'s address has used its minute's budget.
    fn spent(&self, source: IpAddr, now: Instant) -> bool {
        let source = source_of(source);
        let mut sources = self.sources.lock().unwrap_or_else(|e| e.into_inner());
        sources.get_mut(&source).is_some_and(|times| {
            while times
                .front()
                .is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(60))
            {
                times.pop_front();
            }
            times.len() >= UNREADABLE_PER_MINUTE
        })
    }

    /// Counts one fruitless handshake from `source`'s address. With every slot taken by sources
    /// still within their minute, a new one goes uncounted: the cost stays bounded either way.
    fn spend(&self, source: IpAddr, now: Instant) {
        let source = source_of(source);
        let mut sources = self.sources.lock().unwrap_or_else(|e| e.into_inner());
        let recent = |times: &VecDeque<Instant>| {
            times
                .back()
                .is_some_and(|t| now.duration_since(*t) < Duration::from_secs(60))
        };
        if !sources.contains_key(&source) && sources.len() >= self.max_sources {
            sources.retain(|_, times| recent(times));
        }
        if sources.contains_key(&source) || sources.len() < self.max_sources {
            sources.entry(source).or_default().push_back(now);
        }
    }
}
impl Drop for Channel {
    fn drop(&mut self) {
        if let Some(id) = self.session.take() {
            self.svc.close_session(&id);
        }
    }
}
impl Channel {
    fn events(&mut self) -> tamma_saqr::Result<Option<Vec<u8>>> {
        let (Some((store, after)), Some(id)) = (&self.cursor, &self.session) else {
            return Ok(None);
        };
        let Some((bytes, store, seq)) = self.svc.event_update(id, store, *after)? else {
            return Ok(None);
        };
        self.cursor = Some((store, seq));
        Ok(Some([&[5], bytes.as_slice()].concat()))
    }
    fn packet(&mut self, packet: &[u8], expected_device: Option<&str>) -> Vec<u8> {
        let (op, body) = packet.split_first().unwrap_or((&0, &[]));
        let result = self.process(*op, body, expected_device);
        // Reserve enough room for the relay routing header before delivering records.
        let overhead = if expected_device.is_some() {
            tamma_saqr::envelope::MAX_HEADER_BYTES + tamma_saqr::envelope::PREFIX_LEN
        } else {
            0
        };
        match result {
            Ok(bytes) if bytes.len() < LIMIT - overhead => [&[*op], bytes.as_slice()].concat(),
            Ok(_) => {
                // The peer never received these Noise nonces. Require a fresh handshake.
                if let Some(id) = self.session.take() {
                    self.svc.close_session(&id);
                }
                self.cursor = None;
                [&[255], codes::FRAME_TOO_LARGE.as_bytes()].concat()
            }
            Err(e) => [&[255], e.code.as_bytes()].concat(),
        }
    }
    fn process(
        &mut self,
        op: u8,
        body: &[u8],
        expected_device: Option<&str>,
    ) -> tamma_saqr::Result<Vec<u8>> {
        let bad = || SaqrError::invalid(codes::FRAME_MALFORMED, "invalid gateway packet");
        let (result, key) = match op {
            1 if body.is_empty() => {
                return Ok(self
                    .svc
                    .call("saqr.host.bundle", json!({}))?
                    .to_string()
                    .into_bytes())
            }
            2 | 3 if body.len() <= 65535 => {
                if let Some((source, unreadable)) = &self.source {
                    if unreadable.spent(*source, Instant::now()) {
                        return Err(SaqrError::new(
                            ErrorKind::RateLimited,
                            codes::RATE_LIMITED,
                            "too many fruitless handshakes from this address; wait a minute",
                        ));
                    }
                }
                let _ = self.host.sync_owner(&self.svc);
                let method = if op == 2 {
                    "remote.pair.handshake"
                } else {
                    "remote.session.open"
                };
                let v = match self.svc.call(method, json!({"message":b64url(body)})) {
                    Err(e) if fruitless(e.code) => {
                        if let Some((source, unreadable)) = &self.source {
                            unreadable.spend(*source, Instant::now());
                        }
                        return Err(e);
                    }
                    other => other?,
                };
                if op == 3 {
                    let id = v["sessionId"].as_str().ok_or_else(bad)?;
                    if expected_device.is_some() && expected_device != v["deviceId"].as_str() {
                        self.svc.close_session(id);
                        return Err(bad());
                    }
                    self.cursor = None;
                    if let Some(old) = self.session.replace(id.into()) {
                        self.svc.close_session(&old);
                    }
                }
                (v, "message")
            }
            4 => {
                let _ = self.host.sync_owner(&self.svc);
                let id = self.session.as_ref().ok_or_else(|| {
                    SaqrError::unauthenticated(codes::SESSION_UNKNOWN, "open a session first")
                })?;
                (
                    self.svc.call(
                        "remote.frame",
                        json!({"sessionId":id,"records":b64url(body)}),
                    )?,
                    "records",
                )
            }
            6 => {
                let _ = self.host.sync_owner(&self.svc);
                (
                    self.svc
                        .call("remote.envelope.ingest", json!({"frame": b64url(body)}))?,
                    "sealedReceipt",
                )
            }
            _ => return Err(bad()),
        };
        if let Some(subscribed) = result["subscribed"].as_bool() {
            self.cursor = if subscribed {
                result["storeId"]
                    .as_str()
                    .zip(result["seq"].as_u64())
                    .map(|(s, n)| (s.into(), n))
            } else {
                None
            };
        }
        result[key].as_str().and_then(b64url_decode).ok_or_else(bad)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        accept_peers, lan_peers, Error, Unreadable, UNREADABLE_PER_MINUTE, UNREADABLE_SOURCES,
    };
    use std::net::IpAddr;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use std::time::Duration;
    use std::time::Instant;
    use tamma_core::descriptors::Budget;
    use tamma_saqr::codes;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };

    /// The configured port is Tamma's own while the gateway is off, follows a port change, and
    /// has no gap between the old port and the new one.
    #[test]
    fn the_configured_lan_port_is_tammas_own_whether_or_not_the_gateway_is_on() {
        use tamma_core::tamma_ports::registered_tamma_ports;
        let off = super::Lan {
            enabled: false,
            port: 47_991,
            ..super::Lan::default()
        };
        let held = super::reserve_lan_port(None, &off);
        assert!(registered_tamma_ports().contains(&47_991));
        let held = super::reserve_lan_port(Some(held), &off);
        assert!(registered_tamma_ports().contains(&47_991));
        let moved = super::Lan {
            port: 47_992,
            ..off
        };
        let held = super::reserve_lan_port(Some(held), &moved);
        let now = registered_tamma_ports();
        assert!(now.contains(&47_992) && !now.contains(&47_991), "{now:?}");
        drop(held);
        assert!(!registered_tamma_ports().contains(&47_992));
    }

    #[test]
    fn a_wildcard_listener_publishes_the_bound_port_on_a_reachable_interface() {
        let interfaces = ["::", "127.0.0.1", "100.64.0.1", "fd00::2", "10.0.1.3"]
            .map(|ip| ip.parse::<std::net::IpAddr>().unwrap());
        for (bound, expected) in [
            ("0.0.0.0:8096", "10.0.1.3:8096"),
            ("[::]:9112", "[fd00::2]:9112"),
        ] {
            let route =
                super::wildcard_route(bound.parse().unwrap(), interfaces.into_iter()).unwrap();
            assert_eq!(route.to_string(), expected);
        }
        let missing = super::wildcard_route(
            "[::]:9112".parse().unwrap(),
            ["127.0.0.1", "::", "::1", "192.168.1.4"]
                .map(|ip| ip.parse().unwrap())
                .into_iter(),
        )
        .unwrap_err();
        assert_eq!(missing.to_string(), "no LAN address");
    }

    #[tokio::test]
    async fn a_failed_discovery_announcement_leaves_the_bound_lan_route_usable() {
        let temp = tempfile::tempdir().unwrap();
        let root = tamma_core::StateRoot::open(temp.path()).unwrap();
        let store = tamma_store::Store::open(&root, Default::default()).unwrap();
        let host = Arc::new(super::SaqrHost::new(
            crate::DaemonConfig::new(root).saqr,
            store,
        ));
        let service = host.runtime().unwrap();
        let (bound, address) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let lan = super::Lan {
                enabled: true,
                bind: std::net::Ipv4Addr::LOCALHOST.into(),
                port: 0,
            };
            super::listen(host, service, &lan, move |addr, _| {
                bound.send(addr).unwrap();
                Err("discovery service offline".into())
            })
            .await
        });
        let addr = address.await.unwrap();
        // The bound WebSocket still serves the host's public pairing bundle.
        let result =
            super::gateway_rpc_ws(&format!("ws://{addr}/saqr"), 1, &[], Duration::from_secs(5))
                .await
                .unwrap();
        let super::PeerWireOutcome::Receipt(bytes) = result else {
            panic!("bundle request refused")
        };
        let bundle: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert!(bundle["hostId"].as_str().is_some_and(|id| !id.is_empty()));
        server.abort();
        assert!(server.await.unwrap_err().is_cancelled());
    }

    fn ip(last: u8) -> IpAddr {
        IpAddr::from([192, 168, 1, last])
    }

    #[test]
    fn an_address_that_sends_too_many_unreadable_handshakes_is_cut_off_and_no_other_is() {
        let unreadable = Unreadable::new(UNREADABLE_SOURCES);
        let t0 = Instant::now();
        for i in 0..UNREADABLE_PER_MINUTE {
            assert!(!unreadable.spent(ip(1), t0), "cut off after {i}");
            unreadable.spend(ip(1), t0);
        }
        assert!(unreadable.spent(ip(1), t0));
        assert!(
            !unreadable.spent(ip(2), t0),
            "another address was cut off too"
        );
        assert!(
            !unreadable.spent(ip(1), t0 + Duration::from_secs(60)),
            "still cut off a minute later"
        );
    }

    /// Review of #580 (round 7): a host on a LAN has a whole /64 of IPv6 addresses to send from
    /// (every one of them passes `lan_peers::allowed` as ULA or link-local), and each is a budget
    /// of its own, so "per source" is thirty garbage handshakes per address the sender cares to
    /// configure, until the 4096 slots are taken and every further address goes uncounted. The
    /// source of an IPv6 sender is its /64.
    #[test]
    fn rev580r7_addresses_in_one_ipv6_prefix_share_one_budget() {
        let unreadable = Unreadable::new(UNREADABLE_SOURCES);
        let t0 = Instant::now();
        let in_prefix = |n: u16| IpAddr::from([0xfd00u16, 0, 0, 1, 0, 0, 0, n]);
        for n in 0..UNREADABLE_PER_MINUTE as u16 {
            unreadable.spend(in_prefix(n), t0);
        }
        assert!(
            unreadable.spent(in_prefix(1000), t0),
            "an address of the same /64 had a budget of its own"
        );
    }

    /// An address in the IPv6 prefix `prefix`, ending in `n`.
    fn v6(prefix: u16, n: u16) -> IpAddr {
        IpAddr::from([0xfd00u16, 0, 0, prefix, 0, 0, 0, n])
    }

    #[test]
    fn with_every_slot_taken_a_new_source_goes_uncounted_until_a_slot_is_stale() {
        let unreadable = Unreadable::new(2);
        let t0 = Instant::now();
        unreadable.spend(ip(1), t0);
        unreadable.spend(v6(1, 1), t0);
        for n in 0..UNREADABLE_PER_MINUTE as u16 {
            unreadable.spend(v6(2, n), t0);
        }
        assert!(
            !unreadable.spent(v6(2, 0), t0),
            "a third source was counted"
        );
        for n in 0..UNREADABLE_PER_MINUTE as u16 {
            unreadable.spend(v6(1, 100 + n), t0);
        }
        assert!(
            unreadable.spent(v6(1, 1), t0),
            "another address of a counted /64 was not counted against it"
        );
        let later = t0 + Duration::from_secs(61);
        for n in 0..UNREADABLE_PER_MINUTE as u16 {
            unreadable.spend(v6(2, n), later);
        }
        assert!(
            unreadable.spent(v6(2, 0), later),
            "a stale slot was not given up"
        );
    }

    #[test]
    fn ipv4_addresses_and_ipv6_prefixes_are_sources_of_their_own() {
        let unreadable = Unreadable::new(UNREADABLE_SOURCES);
        let t0 = Instant::now();
        for _ in 0..UNREADABLE_PER_MINUTE {
            unreadable.spend(v6(1, 1), t0);
            unreadable.spend(ip(1), t0);
        }
        assert!(!unreadable.spent(v6(2, 1), t0), "another /64 was cut off");
        assert!(
            !unreadable.spent(ip(2), t0),
            "another IPv4 address was cut off"
        );
        let mapped =
            |last: u8| IpAddr::from(std::net::Ipv4Addr::from([192, 168, 1, last]).to_ipv6_mapped());
        assert!(
            unreadable.spent(mapped(1), t0),
            "an IPv4 address carried as IPv6 escaped its own budget"
        );
        assert!(
            !unreadable.spent(mapped(2), t0),
            "every IPv4 address carried as IPv6 shared one budget"
        );
    }

    #[test]
    fn only_handshakes_that_lead_nowhere_spend_the_budget() {
        for code in [
            codes::NOISE_HANDSHAKE,
            codes::DEVICE_UNKNOWN,
            codes::INVITATION_UNKNOWN,
        ] {
            assert!(super::fruitless(code), "{code} spent nothing");
        }
        for code in [
            codes::PAIRING_PENDING,
            codes::PAIRING_REJECTED,
            codes::PAIRING_RATE_LIMITED,
        ] {
            assert!(!super::fruitless(code), "{code} spent the budget");
        }
    }

    const UPGRADE: &[u8] = b"GET /saqr HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n";

    /// Starts the real accept loop on loopback with `allow` and a handler that only counts.
    async fn gateway(
        allow: fn(std::net::IpAddr) -> bool,
    ) -> (
        std::net::SocketAddr,
        Arc<AtomicUsize>,
        tokio::task::JoinHandle<()>,
    ) {
        gateway_in(allow, Budget::new(64)).await
    }

    /// [`gateway`], taking its peers' places from `budget`.
    async fn gateway_in(
        allow: fn(std::net::IpAddr) -> bool,
        budget: Arc<Budget>,
    ) -> (
        std::net::SocketAddr,
        Arc<AtomicUsize>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let served = Arc::new(AtomicUsize::new(0));
        let count = served.clone();
        let task = tokio::spawn(async move {
            let _ = accept_peers(listener, allow, budget, move |mut stream| {
                count.fetch_add(1, Ordering::SeqCst);
                async move {
                    // Read the whole request first: on Windows, closing a socket with unread
                    // input sends a reset, which can discard the reply before the client reads it.
                    let mut request = vec![0u8; UPGRADE.len()];
                    let _ = stream.read_exact(&mut request).await;
                    stream.write_all(b"served").await?;
                    let _ = stream.shutdown().await;
                    Ok::<(), Error>(())
                }
            })
            .await;
        });
        (addr, served, task)
    }

    async fn first_read(addr: std::net::SocketAddr) -> Vec<u8> {
        let mut client = TcpStream::connect(addr).await.unwrap();
        let _ = client.write_all(UPGRADE).await;
        let mut buf = [0u8; 16];
        match tokio::time::timeout(Duration::from_secs(5), client.read(&mut buf))
            .await
            .expect("the gateway neither served nor closed the socket")
        {
            Ok(n) => buf[..n].to_vec(),
            Err(_) => Vec::new(), // reset: closed
        }
    }

    #[tokio::test]
    async fn a_refused_peer_is_closed_before_the_handshake() {
        let (addr, served, task) = gateway(|_| false).await;
        assert!(first_read(addr).await.is_empty(), "socket closed unread");
        assert!(first_read(addr).await.is_empty(), "listener keeps refusing");
        assert_eq!(served.load(Ordering::SeqCst), 0, "no handler ran");
        task.abort();
    }

    #[tokio::test]
    async fn a_loopback_peer_is_served_by_the_real_filter() {
        let (addr, served, task) = gateway(lan_peers::allowed).await;
        assert_eq!(first_read(addr).await, b"served");
        assert_eq!(served.load(Ordering::SeqCst), 1);
        task.abort();
    }

    /// With the shared budget's one place held by a peer still being served, the next peer is
    /// closed unread; once the first is done its place serves the next.
    #[tokio::test]
    async fn past_the_shared_budget_a_peer_is_closed_unread_until_a_place_is_free() {
        let budget = Budget::new(1);
        let (addr, served, task) = gateway_in(lan_peers::allowed, budget.clone()).await;
        // Sends nothing, so its handler waits for the request and holds the place.
        let holder = TcpStream::connect(addr).await.unwrap();
        while served.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
        assert!(
            first_read(addr).await.is_empty(),
            "a peer past the budget was served"
        );
        assert_eq!(served.load(Ordering::SeqCst), 1);
        drop(holder);
        while budget.in_use() > 0 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            first_read(addr).await,
            b"served",
            "a place given back did not serve"
        );
        task.abort();
    }
}
