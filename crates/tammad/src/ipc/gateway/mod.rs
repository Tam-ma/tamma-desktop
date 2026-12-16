//! Opt-in remote transports. Each socket owns its Noise session and accepts four binary operations.
//! The LAN listener runs only while `remote.lan.enabled` is on, and serves only local-network peers.
mod lan_peers;
mod peer_relay;
mod relay;
#[doc(hidden)]
pub use relay::delay_relay_routing_for_tests;

pub(super) use peer_relay::{send_peer_via_relay, RelayPeerOutcome, RelayPeerSend, RelayRejection};

use super::{router::ServerState, rpc::RpcError, saqr::SaqrHost};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tamma_saqr::{
    codes,
    routes::RouteKind,
    util::{b64url, b64url_decode},
    ErrorKind, Saqr, SaqrError,
};
use tokio::sync::broadcast::error::RecvError;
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
        protocol::{frame::coding::CloseCode, CloseFrame, WebSocketConfig},
        Message,
    },
};

/// Why `session`'s connection must close now, given the host's last sessions-closed notice:
/// the refusal code, or `None` to keep it. A session listed in the notice closes, and so does
/// any connection of a revoked `device` (when known) or whose session is gone after a revoke.
/// A missed notice (`Lagged`) falls back to asking whether the session is still open.
fn closed_reason(
    notice: &Result<Arc<tamma_saqr::SessionsClosed>, RecvError>,
    session: Option<&str>,
    device: Option<&str>,
    svc: &Saqr,
) -> Option<&'static str> {
    let id = session?;
    match notice {
        Ok(c) => {
            let listed = c.sessions.iter().any(|(s, _)| s == id);
            let revoked = c
                .revoked_device
                .as_deref()
                .is_some_and(|d| device == Some(d) || !svc.has_session(id));
            (listed || revoked).then_some(c.reason)
        }
        Err(RecvError::Lagged(_)) => (!svc.has_session(id)).then_some(codes::SESSION_UNKNOWN),
        Err(RecvError::Closed) => None,
    }
}
type Error = Box<dyn std::error::Error + Send + Sync>;
const LIMIT: usize = tamma_saqr::envelope::MAX_FRAME_BYTES;
const SECOND: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Config {
    lan: Lan,
    relay: Relay,
    /// The person's own name for this computer, shown to paired devices and computers. Unset:
    /// "This computer". The OS computer name is never sent (#294).
    #[serde(skip_serializing_if = "Option::is_none")]
    host_label: Option<String>,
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
        let mut raw = raw.unwrap_or_default();
        // A caller that leaves `host_label` out (the Desktop's network settings) keeps the
        // current one; an explicit null clears it.
        if let Some(fields) = raw.as_object_mut() {
            if !fields.contains_key("host_label") {
                let current = read_config(state)
                    .await
                    .map_err(|e| invalid(e.to_string()))?
                    .host_label;
                if let Some(label) = current {
                    fields.insert("host_label".into(), json!(label));
                }
            }
        }
        let mut cfg: Config = serde_json::from_value(raw).map_err(|e| invalid(e.to_string()))?;
        // Stored as paired devices will see it; blank clears it.
        cfg.host_label = cfg
            .host_label
            .as_deref()
            .and_then(tamma_saqr::util::clean_host_label);
        relay::endpoint(&cfg.relay.url, "host").map_err(|e| invalid(e.to_string()))?;
        catalog(
            state,
            "config.set_local",
            json!({"path":"remote","value":cfg}),
        )
        .await
        .map_err(|e| invalid(e.to_string()))?;
        if let Some(host) = &state.saqr {
            host.set_host_label(cfg.host_label.clone());
            host.settings_changed.notify_one();
        }
        return Ok(json!(cfg));
    }
    Ok(json!(read_config(state)
        .await
        .map_err(|e| invalid(e.to_string()))?))
}

/// Gives the Saqr host the person's computer label from the stored settings. The daemon calls
/// it before it serves requests, so the first `device.list` or `device.peer.connect` already
/// carries the label.
pub(crate) async fn load_host_label(state: &ServerState) {
    if let Some(host) = &state.saqr {
        host.set_host_label(read_config(state).await.unwrap_or_default().host_label);
    }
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
        host.set_host_label(cfg.host_label.clone());
        // Only the transports restart the sockets; a new label reaches the next reply as is.
        let transports = (cfg.lan.clone(), cfg.relay.clone());
        if previous.as_ref() != Some(&transports) {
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
                    previous = Some(transports);
                }
            } else {
                previous = Some(transports);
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
    let svc_for_route = svc.clone();
    let _mdns = announce(addr, &svc.host_id()?)
        .inspect_err(|e| tracing::warn!(error=%e,"mDNS unavailable"))
        .ok();
    svc.gateway_route(RouteKind::Lan, Some(&format!("ws://{addr}/saqr")))?;
    let unreadable = Arc::new(Unreadable::new(UNREADABLE_SOURCES));
    Serving {
        accept: Box::pin(accept_peers(
            listener,
            lan_peers::allowed,
            tamma_core::descriptors::listeners().clone(),
            move |stream| serve(stream, host.clone(), svc.clone(), unreadable.clone()),
        )),
        _route: Published(svc_for_route, RouteKind::Lan),
    }
    .await
}

/// The LAN accept loop with the route it published. Fields drop in order, so when the gateway
/// stops (it returns or its task is shut down), the listener closes before the route is
/// removed: once `remote.status` no longer lists the LAN route, nothing accepts on its port.
struct Serving<F> {
    accept: Pin<Box<F>>,
    _route: Published,
}

impl<F: Future> Future for Serving<F> {
    type Output = F::Output;

    fn poll(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<F::Output> {
        self.accept.as_mut().poll(cx)
    }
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
    let mut closed = host.sessions_closed.subscribe();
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
            notice=closed.recv()=>{
                // Revoked, re-routed or restored: close this socket now instead of at its
                // next frame or idle timeout.
                if let Some(reason)=closed_reason(&notice,peer.session.as_deref(),None,&peer.svc) {
                    peer.session=None;
                    peer.cursor=None;
                    let frame=CloseFrame{code:CloseCode::Policy,reason:reason.into()};
                    let _=timeout(10*SECOND,ws.send(Message::Close(Some(frame)))).await;
                    break;
                }
                if matches!(notice,Err(RecvError::Closed)) {break;}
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

/// Fruitless handshakes (see [`fruitless`]) a single canonical LAN address may send a minute
/// before its handshakes are refused unread (Tier 1). Separate from the pairing budget, which
/// only a real invitation spends.
const UNREADABLE_PER_MINUTE: usize = 30;
/// Fruitless handshakes an IPv6 `/64` prefix may send a minute across rotating addresses before
/// unauthenticated addresses in that prefix are refused unread (Tier 2). Higher than
/// [`UNREADABLE_PER_MINUTE`] so one flooding device stops at Tier 1 and never locks out other
/// devices on the same LAN `/64`.
const UNREADABLE_PREFIX_PER_MINUTE: usize = 120;
/// LAN addresses (Tier 1) and IPv6 `/64` prefixes (Tier 2) tracked at once.
const UNREADABLE_SOURCES: usize = 4096;
/// How long an IP address that completed an authenticated session open (`op == 3`) bypasses
/// Tier 2 so a rotating-address `/64` flood cannot lock out an active paired phone.
const RECENT_AUTH_TTL: Duration = Duration::from_secs(600);
/// Most recently-authenticated IP addresses remembered at once.
const RECENT_AUTH_MAX: usize = 256;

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

/// The IPv6 `/64` prefix of `ip` after canonicalising IPv4-mapped addresses (`::ffff:a.b.c.d`
/// becomes IPv4, so dual-stack IPv4 peers never share a `/64` bucket).
fn ipv6_prefix(ip: IpAddr) -> Option<std::net::Ipv6Addr> {
    match ip.to_canonical() {
        IpAddr::V6(v6) => Some(std::net::Ipv6Addr::from(
            u128::from(v6) & !((1u128 << 64) - 1),
        )),
        IpAddr::V4(_) => None,
    }
}

fn prune_window(times: &mut VecDeque<Instant>, now: Instant) {
    while times
        .front()
        .is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(60))
    {
        times.pop_front();
    }
}

fn record_in<K: Eq + std::hash::Hash>(
    map: &mut HashMap<K, VecDeque<Instant>>,
    key: K,
    now: Instant,
    max_entries: usize,
) {
    let recent = |times: &VecDeque<Instant>| {
        times
            .back()
            .is_some_and(|t| now.duration_since(*t) < Duration::from_secs(60))
    };
    if !map.contains_key(&key) && map.len() >= max_entries {
        map.retain(|_, times| recent(times));
    }
    if map.contains_key(&key) || map.len() < max_entries {
        map.entry(key).or_default().push_back(now);
    }
}

struct UnreadableState {
    addresses: HashMap<IpAddr, VecDeque<Instant>>,
    prefixes: HashMap<std::net::Ipv6Addr, VecDeque<Instant>>,
    recent_auth: HashMap<IpAddr, Instant>,
}

/// Two-tier per-LAN fruitless-handshake limiter:
/// - Tier 1 counts per canonical IP address ([`UNREADABLE_PER_MINUTE`]/min). One noisy device
///   stops here and never charges Tier 2 further.
/// - Tier 2 counts per IPv6 `/64` prefix ([`UNREADABLE_PREFIX_PER_MINUTE`]/min), stopping an
///   attacker rotating addresses across a LAN prefix before it can exhaust Tier 1's slots.
/// - Recently-authenticated paired-device IPs (`op == 3` success) bypass Tier 2 for
///   [`RECENT_AUTH_TTL`] while remaining subject to Tier 1 if that IP itself misbehaves.
struct Unreadable {
    state: Mutex<UnreadableState>,
    max_sources: usize,
}

impl Unreadable {
    fn new(max_sources: usize) -> Self {
        Self {
            state: Mutex::new(UnreadableState {
                addresses: HashMap::new(),
                prefixes: HashMap::new(),
                recent_auth: HashMap::new(),
            }),
            max_sources,
        }
    }

    /// Whether `source` has spent its Tier 1 per-address budget, or (for an unauthenticated IPv6
    /// address) its Tier 2 `/64` prefix budget.
    fn spent(&self, source: IpAddr, now: Instant) -> bool {
        let ip = source.to_canonical();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.addresses.get_mut(&ip).is_some_and(|times| {
            prune_window(times, now);
            times.len() >= UNREADABLE_PER_MINUTE
        }) {
            return true;
        }
        let Some(prefix) = ipv6_prefix(ip) else {
            return false;
        };
        if state
            .recent_auth
            .get(&ip)
            .is_some_and(|t| now.duration_since(*t) < RECENT_AUTH_TTL)
        {
            return false;
        }
        state.prefixes.get_mut(&prefix).is_some_and(|times| {
            prune_window(times, now);
            times.len() >= UNREADABLE_PREFIX_PER_MINUTE
        })
    }

    /// Counts one fruitless handshake from `source`. Once an address hits Tier 1, further calls
    /// for that address do not charge Tier 2 (even under concurrent connections). Once an IPv6
    /// `/64` hits Tier 2, brand-new unauthenticated addresses in that prefix do not consume
    /// additional Tier 1 slots.
    fn spend(&self, source: IpAddr, now: Instant) {
        let ip = source.to_canonical();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let at_addr_cap = state.addresses.get_mut(&ip).is_some_and(|times| {
            prune_window(times, now);
            times.len() >= UNREADABLE_PER_MINUTE
        });
        if at_addr_cap {
            return;
        }
        if let Some(prefix) = ipv6_prefix(ip) {
            let authed = state
                .recent_auth
                .get(&ip)
                .is_some_and(|t| now.duration_since(*t) < RECENT_AUTH_TTL);
            let at_prefix_cap = state.prefixes.get_mut(&prefix).is_some_and(|times| {
                prune_window(times, now);
                times.len() >= UNREADABLE_PREFIX_PER_MINUTE
            });
            if at_prefix_cap && !authed && !state.addresses.contains_key(&ip) {
                return;
            }
            record_in(&mut state.addresses, ip, now, self.max_sources);
            if !at_prefix_cap {
                record_in(&mut state.prefixes, prefix, now, self.max_sources);
            }
        } else {
            record_in(&mut state.addresses, ip, now, self.max_sources);
        }
    }

    /// Records that `source` completed an authenticated paired session open (`op == 3`).
    fn note_authenticated(&self, source: IpAddr, now: Instant) {
        let ip = source.to_canonical();
        let cap = self.max_sources.min(RECENT_AUTH_MAX);
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.recent_auth.contains_key(&ip) && state.recent_auth.len() >= cap {
            state
                .recent_auth
                .retain(|_, t| now.duration_since(*t) < RECENT_AUTH_TTL);
            if state.recent_auth.len() >= cap {
                if let Some(oldest) = state
                    .recent_auth
                    .iter()
                    .min_by_key(|(_, t)| **t)
                    .map(|(k, _)| *k)
                {
                    state.recent_auth.remove(&oldest);
                }
            }
        }
        state.recent_auth.insert(ip, now);
    }

    #[cfg(test)]
    fn tracked_addresses(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .addresses
            .len()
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
                    if let Some((source, unreadable)) = &self.source {
                        unreadable.note_authenticated(*source, Instant::now());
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
        accept_peers, lan_peers, Error, Unreadable, RECENT_AUTH_TTL, UNREADABLE_PER_MINUTE,
        UNREADABLE_PREFIX_PER_MINUTE, UNREADABLE_SOURCES,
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
            crate::DaemonConfig::new(root).saqr_config(),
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

    /// Review of #580 (round 7, updated in round 8 for two-tier IPv6 budgeting): a host on a LAN
    /// can rotate across its `/64` of IPv6 addresses, so Tier 2 caps fruitless handshakes per `/64`
    /// at [`UNREADABLE_PREFIX_PER_MINUTE`] (120) — high enough that a single flooding host stopped
    /// by Tier 1 (30) never locks out other LAN devices, yet low enough to cut off rotating
    /// addresses long before they can fill Tier 1's 4096 slots.
    #[test]
    fn rev580r7_addresses_in_one_ipv6_prefix_share_one_budget() {
        let unreadable = Unreadable::new(UNREADABLE_SOURCES);
        let t0 = Instant::now();
        let in_prefix = |n: u16| IpAddr::from([0xfd00u16, 0, 0, 1, 0, 0, 0, n]);
        for n in 0..UNREADABLE_PREFIX_PER_MINUTE as u16 {
            unreadable.spend(in_prefix(n), t0);
        }
        assert!(
            unreadable.spent(in_prefix(1000), t0),
            "an address of the same /64 escaped the Tier 2 prefix budget"
        );
        // Rotating across 5000 addresses in that /64 never exhausts Tier 1's 4096 slots, so an
        // unrelated IPv4 host is still tracked and cut off at 30.
        for n in 0..5000u16 {
            unreadable.spend(in_prefix(n), t0);
        }
        assert!(
            unreadable.tracked_addresses() <= UNREADABLE_PREFIX_PER_MINUTE,
            "rotating /64 consumed {} Tier 1 slots",
            unreadable.tracked_addresses()
        );
        for _ in 0..UNREADABLE_PER_MINUTE {
            unreadable.spend(ip(99), t0);
        }
        assert!(
            unreadable.spent(ip(99), t0),
            "rotating /64 flood crowded out an unrelated IPv4 host"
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
        // Fill both Tier 1 slots (ip(1), v6(1, 1)) and both Tier 2 slots (prefix 1, prefix 2).
        unreadable.spend(ip(1), t0);
        unreadable.spend(v6(1, 1), t0);
        unreadable.spend(v6(2, 1), t0);
        // A third IPv4 address (Tier 1 full) and a third /64 prefix (Tier 2 full) go uncounted.
        for _ in 0..UNREADABLE_PER_MINUTE {
            unreadable.spend(ip(3), t0);
        }
        assert!(!unreadable.spent(ip(3), t0), "a third address was counted");
        for n in 0..UNREADABLE_PREFIX_PER_MINUTE as u16 {
            unreadable.spend(v6(3, n), t0);
        }
        assert!(
            !unreadable.spent(v6(3, 0), t0),
            "a third /64 prefix was counted"
        );
        // Another address in an already-tracked /64 still counts against its Tier 2 slot.
        for n in 0..UNREADABLE_PREFIX_PER_MINUTE as u16 {
            unreadable.spend(v6(1, 100 + n), t0);
        }
        assert!(
            unreadable.spent(v6(1, 999), t0),
            "another address of a counted /64 was not counted against it"
        );
        let later = t0 + Duration::from_secs(61);
        for _ in 0..UNREADABLE_PER_MINUTE {
            unreadable.spend(ip(3), later);
        }
        assert!(
            unreadable.spent(ip(3), later),
            "a stale Tier 1 slot was not given up"
        );
        for n in 0..UNREADABLE_PREFIX_PER_MINUTE as u16 {
            unreadable.spend(v6(3, n), later);
        }
        assert!(
            unreadable.spent(v6(3, 999), later),
            "a stale Tier 2 slot was not given up"
        );
    }

    #[test]
    fn recent_auth_expires_after_ttl_and_evicts_oldest_at_cap() {
        let unreadable = Unreadable::new(2);
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(10);
        let t2 = t0 + Duration::from_secs(20);
        unreadable.note_authenticated(v6(1, 1), t0);
        unreadable.note_authenticated(v6(1, 2), t1);
        // At cap=2, recording a third IP evicts the oldest (v6(1, 1)) while keeping v6(1, 2) and v6(1, 3).
        unreadable.note_authenticated(v6(1, 3), t2);
        for n in 100..(100 + UNREADABLE_PREFIX_PER_MINUTE as u16) {
            unreadable.spend(v6(1, n), t2);
        }
        assert!(
            unreadable.spent(v6(1, 1), t2),
            "evicted auth entry still bypassed Tier 2"
        );
        assert!(
            !unreadable.spent(v6(1, 2), t2),
            "newer auth entry was evicted"
        );
        assert!(
            !unreadable.spent(v6(1, 3), t2),
            "newest auth entry did not bypass Tier 2"
        );
        // After RECENT_AUTH_TTL, the bypass expires (and a fresh flood cuts it off).
        let after_ttl = t2 + RECENT_AUTH_TTL;
        for n in 100..(100 + UNREADABLE_PREFIX_PER_MINUTE as u16) {
            unreadable.spend(v6(1, n), after_ttl);
        }
        assert!(
            unreadable.spent(v6(1, 3), after_ttl),
            "expired auth entry still bypassed Tier 2"
        );
        // Stale entries are pruned before evicting a live one.
        let t3 = after_ttl + Duration::from_secs(1);
        unreadable.note_authenticated(v6(1, 4), t3);
        assert!(!unreadable.spent(v6(1, 4), t3));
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
        // Even 120 distinct IPv4-mapped addresses never trigger an IPv6 /64 Tier 2 cap.
        for last in 10..=(10 + UNREADABLE_PREFIX_PER_MINUTE as u8) {
            unreadable.spend(mapped(last), t0);
        }
        assert!(
            !unreadable.spent(mapped(200), t0),
            "IPv4-mapped addresses shared a Tier 2 IPv6 /64 prefix budget"
        );
    }

    #[test]
    fn rev580r8_unit_one_ipv6_address_never_locks_out_a_peer_in_its_prefix() {
        let unreadable = Unreadable::new(UNREADABLE_SOURCES);
        let t0 = Instant::now();
        for _ in 0..(2 * UNREADABLE_PER_MINUTE) {
            if !unreadable.spent(v6(1, 2), t0) {
                unreadable.spend(v6(1, 2), t0);
            }
        }
        assert!(
            unreadable.spent(v6(1, 2), t0),
            "the flooding address was not cut off"
        );
        assert!(
            !unreadable.spent(v6(1, 1), t0),
            "a single flooding IPv6 address locked out a peer in the same /64"
        );
    }

    /// Starts a real `SaqrHost` + `Saqr` runtime and pairs + approves one phone so end-to-end
    /// gateway `Channel` tests can drive real Noise handshakes from arbitrary LAN peer IPs.
    fn paired_gateway_fixture() -> (
        tempfile::TempDir,
        Arc<super::SaqrHost>,
        Arc<tamma_saqr::Saqr>,
        tamma_saqr::keys::HostKeyBundle,
        tamma_saqr::keys::DeviceKeys,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let root = tamma_core::StateRoot::open(temp.path()).unwrap();
        let store = tamma_store::Store::open(&root, Default::default()).unwrap();
        let mut cfg = crate::DaemonConfig::new(root).saqr_config();
        cfg.backup_params = tamma_saqr::backup::KdfParams::MIN;
        let host = Arc::new(super::SaqrHost::new(cfg, store));
        let svc = host.runtime().unwrap();
        let started = svc
            .call("device.pair.start", serde_json::json!({}))
            .unwrap();
        let now = tamma_saqr::util::now_ms();
        let qr = tamma_saqr::qr::PairingQr::parse(started["uri"].as_str().unwrap(), now).unwrap();
        let bundle: tamma_saqr::keys::HostKeyBundle =
            serde_json::from_value(started["bundle"].clone()).unwrap();
        let phone = tamma_saqr::keys::DeviceKeys::generate();
        let pairing =
            tamma_saqr::client::PairingClient::new(&phone, qr, &bundle, "Phone", "ios").unwrap();
        let (m1, init) = pairing.request(now).unwrap();
        let mut ch = super::Channel {
            host: host.clone(),
            svc: svc.clone(),
            session: None,
            cursor: None,
            source: None,
        };
        let reply = ch.packet(&[&[2u8][..], &m1].concat(), None);
        assert_eq!(reply[0], 2, "pairing handshake failed: {:?}", &reply[1..]);
        let parsed = tamma_saqr::client::PairingClient::read_response(init, &reply[1..]).unwrap();
        let request_id = parsed["requestId"].as_str().unwrap();
        svc.call(
            "device.pair.approve",
            serde_json::json!({"requestId": request_id, "sas": pairing.sas()}),
        )
        .unwrap();
        (temp, host, svc, bundle, phone)
    }

    /// Sends one op=3 Noise session open for `keys` through `ch`, returning either the completed
    /// `SessionClient` or the gateway's `255` refusal code.
    fn channel_open_session(
        ch: &mut super::Channel,
        bundle: &tamma_saqr::keys::HostKeyBundle,
        keys: &tamma_saqr::keys::DeviceKeys,
    ) -> Result<tamma_saqr::client::SessionClient, String> {
        let noise_key: [u8; 32] = tamma_saqr::util::b64url_decode(&bundle.noise_key)
            .unwrap()
            .try_into()
            .unwrap();
        let (m1, pending) = tamma_saqr::client::open_session(
            keys,
            &bundle.host_id,
            noise_key,
            tamma_saqr::util::now_ms(),
            None,
        )
        .unwrap();
        let reply = ch.packet(&[&[3u8][..], &m1].concat(), None);
        match reply.split_first() {
            Some((3, body)) => pending.finish(body).map_err(|e| e.code.to_owned()),
            Some((255, code)) => Err(String::from_utf8_lossy(code).into_owned()),
            other => panic!("unexpected gateway reply: {other:?}"),
        }
    }

    /// Review of #580 (round 8): one LAN IPv6 host (`fd00:0:0:1::2`) flooding garbage and unknown
    /// session opens gets `RATE_LIMITED` at 30, while a legitimate paired phone on the same `/64`
    /// (`fd00:0:0:1::1`, never seen before) still opens a session cleanly.
    #[test]
    fn rev580r8_one_flooding_ipv6_address_does_not_lock_out_a_paired_phone_in_its_prefix() {
        let (_tmp, host, svc, bundle, phone) = paired_gateway_fixture();
        let unreadable = Arc::new(Unreadable::new(UNREADABLE_SOURCES));

        let mut attacker = super::Channel {
            host: host.clone(),
            svc: svc.clone(),
            session: None,
            cursor: None,
            source: Some((v6(1, 2), unreadable.clone())),
        };
        let mut worked = 0usize;
        let mut rate_limited = 0usize;
        for i in 0..60 {
            let reply = if i % 2 == 0 {
                attacker.packet(&[2, 0, 0, 0, 0, 0, 0, 0, 0], None)
            } else {
                let stranger = tamma_saqr::keys::DeviceKeys::generate();
                match channel_open_session(&mut attacker, &bundle, &stranger) {
                    Err(code) => [&[255u8][..], code.as_bytes()].concat(),
                    Ok(_) => panic!("an unpaired device opened a session"),
                }
            };
            assert_eq!(reply[0], 255);
            let code = std::str::from_utf8(&reply[1..]).unwrap();
            if code == codes::RATE_LIMITED {
                rate_limited += 1;
            } else {
                assert!(
                    code == codes::NOISE_HANDSHAKE || code == codes::DEVICE_UNKNOWN,
                    "unexpected code {code}"
                );
                worked += 1;
            }
        }
        assert_eq!(worked, UNREADABLE_PER_MINUTE);
        assert_eq!(rate_limited, 60 - UNREADABLE_PER_MINUTE);

        let mut legitimate = super::Channel {
            host,
            svc,
            session: None,
            cursor: None,
            source: Some((v6(1, 1), unreadable)),
        };
        channel_open_session(&mut legitimate, &bundle, &phone)
            .expect("a single flooding IPv6 peer locked out a paired phone in the same /64");
    }

    /// Review of #580 (round 8): an attacker rotating addresses across `fd00:0:0:1::/64` hits the
    /// `/64` prefix cap and is cut off without exhausting all 4096 per-address slots, while a
    /// previously-authenticated paired phone at `fd00:0:0:1::1` still opens a fresh session (yet
    /// stays subject to its own Tier 1 per-address limit if it misbehaves).
    #[test]
    fn rev580r8_rotating_ipv6_addresses_hit_the_prefix_cap_while_a_known_paired_phone_stays_reachable(
    ) {
        let (_tmp, host, svc, bundle, phone) = paired_gateway_fixture();
        let unreadable = Arc::new(Unreadable::new(UNREADABLE_SOURCES));

        // Paired phone at fd00:0:0:1::1 authenticates once before the flood.
        let mut phone_ch = super::Channel {
            host: host.clone(),
            svc: svc.clone(),
            session: None,
            cursor: None,
            source: Some((v6(1, 1), unreadable.clone())),
        };
        channel_open_session(&mut phone_ch, &bundle, &phone)
            .expect("initial paired session open failed");
        drop(phone_ch);

        // Attacker rotates across 200 distinct addresses in the same /64.
        let mut worked = 0usize;
        let mut rate_limited = 0usize;
        for n in 100..300u16 {
            let mut ch = super::Channel {
                host: host.clone(),
                svc: svc.clone(),
                session: None,
                cursor: None,
                source: Some((v6(1, n), unreadable.clone())),
            };
            let reply = ch.packet(&[2, 0, 0, 0, 0, 0, 0, 0, 0], None);
            assert_eq!(reply[0], 255);
            let code = std::str::from_utf8(&reply[1..]).unwrap();
            if code == codes::RATE_LIMITED {
                rate_limited += 1;
            } else {
                assert_eq!(code, codes::NOISE_HANDSHAKE);
                worked += 1;
            }
        }
        assert!(
            worked == UNREADABLE_PREFIX_PER_MINUTE
                && rate_limited == 200 - UNREADABLE_PREFIX_PER_MINUTE,
            "rotating /64 flood was not stopped at Tier 2 cap: worked={worked}, rate_limited={rate_limited}"
        );
        assert!(
            unreadable.tracked_addresses() <= UNREADABLE_PREFIX_PER_MINUTE,
            "rotating /64 consumed {} Tier 1 slots",
            unreadable.tracked_addresses()
        );

        // A brand-new rotating address in the flooded /64 is refused unread.
        let mut fresh_stranger = super::Channel {
            host: host.clone(),
            svc: svc.clone(),
            session: None,
            cursor: None,
            source: Some((v6(1, 999), unreadable.clone())),
        };
        let reply = fresh_stranger.packet(&[2, 0, 0, 0, 0, 0, 0, 0, 0], None);
        assert_eq!(reply[0], 255);
        assert_eq!(
            std::str::from_utf8(&reply[1..]).unwrap(),
            codes::RATE_LIMITED
        );

        // The previously-authenticated paired phone at fd00:0:0:1::1 still gets through.
        let mut phone_reconnect = super::Channel {
            host: host.clone(),
            svc: svc.clone(),
            session: None,
            cursor: None,
            source: Some((v6(1, 1), unreadable.clone())),
        };
        channel_open_session(&mut phone_reconnect, &bundle, &phone)
            .expect("a rotating-address /64 flood locked out a previously-authenticated phone");

        // Yet if that IP itself sends 30 garbage packets, Tier 1 still cuts it off.
        for _ in 0..UNREADABLE_PER_MINUTE {
            let reply = phone_reconnect.packet(&[2, 0, 0, 0, 0, 0, 0, 0, 0], None);
            assert_eq!(
                std::str::from_utf8(&reply[1..]).unwrap(),
                codes::NOISE_HANDSHAKE
            );
        }
        let reply = phone_reconnect.packet(&[2, 0, 0, 0, 0, 0, 0, 0, 0], None);
        assert_eq!(
            std::str::from_utf8(&reply[1..]).unwrap(),
            codes::RATE_LIMITED,
            "a recently-authenticated IP bypassed its own Tier 1 per-address limit"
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
