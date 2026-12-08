//! A client for a remote MCP server the person added to Tamma: Streamable HTTP (one POST per
//! JSON-RPC message, the reply plain JSON or an event stream) and the older HTTP+SSE transport
//! (a long-lived `GET` event stream that names the address to POST messages to).
//!
//! The daemon owns the connection. The server's address, headers and token stay here and are
//! never given to an agent:
//!
//! * **Address.** [`validate_url`]: HTTPS, or plain HTTP to this computer only (for a local
//!   server or a test). No user info, no link-local, multicast or unspecified address. The
//!   name is resolved once per connection and the connection is pinned to the addresses that
//!   were checked, so a second lookup can't send it elsewhere. Redirects are never followed.
//! * **Credentials.** Headers ([`RemoteServer::headers`]) and a bearer token from a
//!   [`BearerSource`] (the OAuth sign-in in [`oauth`]); a `401` refreshes the token once and
//!   tries again. Errors never carry a header value or a token.
//! * **Bounds.** Every request has a timeout; a reply over [`MAX_MESSAGE_BYTES`] is refused.
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::blocking::{Client, Response};
use reqwest::{redirect, Url};
use serde_json::{json, Value};

pub mod oauth;

/// The protocol revision this client speaks.
pub const PROTOCOL_VERSION: &str = "2025-06-18";
/// The largest single message (or plain JSON reply) read from a server.
pub const MAX_MESSAGE_BYTES: usize = 4 * 1024 * 1024;
/// The most bytes read from one reply's event stream before giving up on it.
const MAX_STREAM_BYTES: usize = 16 * 1024 * 1024;
/// Header names Tamma sets itself; an added server's headers can't replace them.
const RESERVED_HEADERS: &[&str] = &[
    "host",
    "content-type",
    "content-length",
    "accept",
    "mcp-session-id",
    "mcp-protocol-version",
    "connection",
    "transfer-encoding",
];

/// How a remote server is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteKind {
    /// Streamable HTTP.
    Http,
    /// The older HTTP+SSE transport.
    Sse,
}

/// Why a remote call failed. Never holds a header value, a token or a reply body.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RemoteError {
    #[error("the server address is not allowed: {0}")]
    Address(&'static str),
    #[error("the server could not be reached")]
    Unreachable,
    #[error("the server did not answer in time")]
    Timeout,
    #[error("the server needs a sign-in")]
    Unauthorized,
    #[error("the server answered HTTP {0}")]
    Http(u16),
    #[error("the server's reply was too large")]
    TooLarge,
    #[error("the server's reply was not valid MCP: {0}")]
    Protocol(&'static str),
    #[error("the server refused the request ({code}): {message}")]
    Rpc { code: i64, message: String },
    #[error("a header is not allowed: {0}")]
    Header(String),
}

/// Cloud metadata services outside the link-local range: Alibaba Cloud's (`100.100.100.200`).
const METADATA_V4: &[std::net::Ipv4Addr] = &[std::net::Ipv4Addr::new(100, 100, 100, 200)];
/// AWS's IPv6 instance metadata service (`fd00:ec2::254`).
const METADATA_V6: &[std::net::Ipv6Addr] = &[std::net::Ipv6Addr::new(
    0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254,
)];

/// The IPv4 address an IPv6 address carries, if it carries one: IPv4-mapped (`::ffff:a.b.c.d`),
/// IPv4-compatible (`::a.b.c.d`, not `::` or `::1`), NAT64's well-known prefix
/// (`64:ff9b::/96`) and IPv4-translated (`::ffff:0:a.b.c.d`, RFC 2765). Every other address
/// is itself; NAT64's local-use prefix (`64:ff9b:1::/48`), whose IPv4 address may sit at
/// several prefix lengths, is refused whole by [`forbidden_ip`] instead.
pub(crate) fn unwrap_v4(ip: IpAddr) -> IpAddr {
    let IpAddr::V6(v6) = ip else {
        return ip;
    };
    if let Some(v4) = v6.to_ipv4_mapped() {
        return IpAddr::V4(v4);
    }
    let s = v6.segments();
    let o = v6.octets();
    let v4 = |a: u8, b: u8, c: u8, d: u8| IpAddr::V4(std::net::Ipv4Addr::new(a, b, c, d));
    if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        return v4(o[12], o[13], o[14], o[15]);
    }
    // IPv4-translated (RFC 2765), `::ffff:0:a.b.c.d`.
    if s[..6] == [0, 0, 0, 0, 0xffff, 0] {
        return v4(o[12], o[13], o[14], o[15]);
    }
    if s[..6] == [0; 6] && !v6.is_unspecified() && !v6.is_loopback() {
        return v4(o[12], o[13], o[14], o[15]);
    }
    ip
}

/// Whether `ip` is an address Tamma never connects an added server (or its sign-in) to:
/// unspecified, link-local (which holds most clouds' metadata service, `169.254.169.254`),
/// multicast, broadcast, or a cloud metadata address elsewhere. An IPv4 address carried in
/// IPv6 ([`unwrap_v4`]) is checked as the IPv4 address.
pub(crate) fn forbidden_ip(ip: IpAddr) -> bool {
    match unwrap_v4(ip) {
        IpAddr::V4(v4) => {
            v4.is_unspecified()
                || v4.is_link_local()
                || v4.is_multicast()
                || v4.is_broadcast()
                || METADATA_V4.contains(&v4)
        }
        IpAddr::V6(v6) => {
            v6.is_unspecified()
                || v6.is_multicast()
                || (v6.segments()[0] & 0xffc0) == 0xfe80
                // NAT64 local-use (RFC 8215): only ever a translator on this network.
                || v6.segments()[..3] == [0x64, 0xff9b, 0x0001]
                || METADATA_V6.contains(&v6)
        }
    }
}

fn is_loopback_ip(ip: IpAddr) -> bool {
    match unwrap_v4(ip) {
        IpAddr::V6(v6) => v6.is_loopback(),
        IpAddr::V4(v4) => v4.is_loopback(),
    }
}

/// Whether `ip` is on a private network: `10/8`, `172.16/12`, `192.168/16`, carrier-grade NAT
/// (`100.64/10`) or an IPv6 unique-local address (`fc00::/7`), however it is carried.
pub(crate) fn is_private_ip(ip: IpAddr) -> bool {
    match unwrap_v4(ip) {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_private() || (o[0] == 100 && (o[1] & 0xc0) == 64)
        }
        IpAddr::V6(v6) => (v6.segments()[0] & 0xfe00) == 0xfc00,
    }
}

/// Where an added server's sign-in may go, by where the server itself is: a server on the
/// internet signs in only on the internet; one on a private network may also sign in there;
/// one on this computer may also sign in on this computer.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SignInReach {
    /// Addresses on this computer.
    pub loopback_ok: bool,
    /// Addresses on a private network (LAN, VPN, unique-local).
    pub private_ok: bool,
}

impl SignInReach {
    /// The reach of the server at `raw`, from its address as written, with no name lookup: a
    /// name that resolves somewhere private now may resolve elsewhere for the next request, so
    /// only what the address says counts. This computer: `localhost`, `*.localhost` or a
    /// loopback literal. A private network: a private or unique-local literal, a `.local` or
    /// `.internal` name, or a name of one label. Anything else reaches only the internet.
    pub fn of_server(raw: &str) -> SignInReach {
        let Ok(url) = Url::parse(raw.trim()) else {
            return SignInReach::default();
        };
        if names_loopback(&url) {
            return SignInReach {
                loopback_ok: true,
                private_ok: true,
            };
        }
        let host = url.host_str().unwrap_or_default();
        let bare = host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .trim_end_matches('.')
            .to_ascii_lowercase();
        let private_ok = match bare.parse::<IpAddr>() {
            Ok(ip) => is_private_ip(ip),
            Err(_) => {
                !bare.is_empty()
                    && (!bare.contains('.')
                        || bare.ends_with(".local")
                        || bare.ends_with(".internal"))
            }
        };
        SignInReach {
            loopback_ok: false,
            private_ok,
        }
    }

    /// Whether this reach allows the address `ip`.
    fn allows(self, ip: IpAddr) -> bool {
        (self.loopback_ok || !is_loopback_ip(ip)) && (self.private_ok || !is_private_ip(ip))
    }
}

/// `raw` as an address an added server may have: HTTPS, or HTTP to this computer (`localhost`
/// or a loopback address). No user info, no fragment, no link-local, multicast or unspecified
/// literal address.
pub fn validate_url(raw: &str) -> Result<Url, RemoteError> {
    if raw.len() > 2048 {
        return Err(RemoteError::Address("too long"));
    }
    let url = Url::parse(raw.trim()).map_err(|_| RemoteError::Address("not a URL"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(RemoteError::Address("user info in the address"));
    }
    if url.fragment().is_some() {
        return Err(RemoteError::Address("a fragment in the address"));
    }
    let host = url.host_str().ok_or(RemoteError::Address("no host"))?;
    let literal = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<IpAddr>()
        .ok();
    if literal.is_some_and(forbidden_ip) {
        return Err(RemoteError::Address(
            "a link-local, metadata or unspecified address",
        ));
    }
    match url.scheme() {
        "https" => Ok(url),
        "http" => {
            let local = match literal {
                Some(ip) => is_loopback_ip(ip),
                None => host.eq_ignore_ascii_case("localhost"),
            };
            if local {
                Ok(url)
            } else {
                Err(RemoteError::Address("plain HTTP is only for this computer"))
            }
        }
        _ => Err(RemoteError::Address(
            "only https (or http to this computer)",
        )),
    }
}

/// Whether `raw` may be an address in an added server's sign-in (its authorization server,
/// metadata or token endpoint): HTTPS that passes [`validate_url`], and, written as a literal
/// or `localhost`, only somewhere `reach` allows (never this computer or a private network for
/// a server on the internet). The name is checked again when it is resolved
/// ([`PinnedHttps`]).
pub(crate) fn sign_in_url_ok(raw: &str, reach: SignInReach) -> bool {
    let Ok(url) = validate_url(raw) else {
        return false;
    };
    if url.scheme() != "https" {
        return false;
    }
    if !reach.loopback_ok && names_loopback(&url) {
        return false;
    }
    let host = url.host_str().unwrap_or_default();
    match host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<IpAddr>()
    {
        Ok(ip) => reach.allows(ip),
        Err(_) => true,
    }
}

/// Whether `url`'s host is written as this computer (`localhost` or a loopback literal).
fn names_loopback(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default();
    // `localhost.` is `localhost`.
    let bare = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.');
    match bare.parse::<IpAddr>() {
        Ok(ip) => is_loopback_ip(ip),
        Err(_) => {
            let lower = bare.to_ascii_lowercase();
            lower == "localhost" || lower.ends_with(".localhost")
        }
    }
}

/// The HTTPS client an added server's sign-in uses (discovery, registration, tokens): each
/// address is checked with [`validate_url`] and resolved once with [`resolve_checked`], the
/// connection is pinned to the checked addresses, redirects are never followed, and only
/// addresses its [`SignInReach`] allows are used: never this computer or a private network for
/// a server on the internet.
#[derive(Debug, Default, Clone)]
pub struct PinnedHttps {
    /// Where the server's sign-in may go ([`SignInReach::of_server`]).
    pub reach: SignInReach,
}

impl PinnedHttps {
    /// The sign-in client for the server at `raw`.
    pub fn for_server(raw: &str) -> PinnedHttps {
        PinnedHttps {
            reach: SignInReach::of_server(raw),
        }
    }
}

impl PinnedHttps {
    fn exchange(
        &self,
        req: &crate::http::HttpRequest,
        timeout: Duration,
    ) -> Result<crate::http::HttpResponse, crate::http::TransportError> {
        use crate::http::TransportError;
        let refused = || TransportError::Offline("address not allowed".into());
        let url = validate_url(&req.url).map_err(|_| refused())?;
        if url.scheme() != "https" && !self.reach.loopback_ok {
            return Err(refused());
        }
        if !self.reach.loopback_ok && names_loopback(&url) {
            return Err(refused());
        }
        let addrs = resolve_checked(&url).map_err(|_| refused())?;
        if !addrs.iter().all(|a| self.reach.allows(a.ip())) {
            return Err(refused());
        }
        let host = url.host_str().unwrap_or_default().to_owned();
        let mut builder = Client::builder()
            .user_agent(concat!("Tamma Desktop/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .timeout(timeout)
            .referer(false)
            .redirect(redirect::Policy::none())
            .resolve_to_addrs(&host, &addrs);
        builder = if url.scheme() == "https" {
            builder.https_only(true)
        } else {
            builder.no_proxy()
        };
        let client = builder
            .build()
            .map_err(|_| TransportError::Offline("client unavailable".into()))?;
        let method = reqwest::Method::from_bytes(req.method.as_bytes()).map_err(|_| refused())?;
        let mut request = client.request(method, url);
        for (name, value) in &req.headers {
            request = request.header(name.as_str(), value.as_str());
        }
        if let Some(body) = &req.body {
            request = request.body(body.clone());
        }
        let response = request.send().map_err(|e| {
            if e.is_connect() || e.is_builder() {
                TransportError::Offline("connection failed".into())
            } else {
                TransportError::LostAfterSend("no response".into())
            }
        })?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned())))
            .collect();
        let mut body = Vec::new();
        response
            .take(MAX_MESSAGE_BYTES as u64 + 1)
            .read_to_end(&mut body)
            .map_err(|_| TransportError::LostAfterSend("no response".into()))?;
        if body.len() > MAX_MESSAGE_BYTES {
            return Err(TransportError::ResponseTooLarge);
        }
        Ok(crate::http::HttpResponse {
            status,
            headers,
            body,
        })
    }
}

impl crate::http::HttpTransport for PinnedHttps {
    fn send(
        &self,
        req: &crate::http::HttpRequest,
    ) -> Result<crate::http::HttpResponse, crate::http::TransportError> {
        self.exchange(req, Duration::from_secs(30))
    }

    fn send_with_timeout(
        &self,
        req: &crate::http::HttpRequest,
        timeout: Duration,
    ) -> Result<crate::http::HttpResponse, crate::http::TransportError> {
        self.exchange(req, timeout.min(Duration::from_secs(120)))
    }
}

/// Resolves `url`'s host once and checks every address it gives. Plain HTTP must stay on this
/// computer.
fn resolve_checked(url: &Url) -> Result<Vec<SocketAddr>, RemoteError> {
    let host = url.host_str().ok_or(RemoteError::Address("no host"))?;
    let port = url
        .port_or_known_default()
        .ok_or(RemoteError::Address("no port"))?;
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let addrs: Vec<SocketAddr> = (bare, port)
        .to_socket_addrs()
        .map_err(|_| RemoteError::Unreachable)?
        .collect();
    if addrs.is_empty() {
        return Err(RemoteError::Unreachable);
    }
    if addrs.iter().any(|a| forbidden_ip(a.ip())) {
        return Err(RemoteError::Address(
            "resolves to a link-local, metadata or unspecified address",
        ));
    }
    if url.scheme() == "http" && !addrs.iter().all(|a| is_loopback_ip(a.ip())) {
        return Err(RemoteError::Address("plain HTTP is only for this computer"));
    }
    Ok(addrs)
}

/// A header an added server may set: a token-ish name and a printable value. Tamma's own
/// protocol headers can't be replaced.
pub fn validate_header(name: &str, value: &str) -> Result<(), RemoteError> {
    let ok_name = !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b));
    if !ok_name {
        return Err(RemoteError::Header("an invalid header name".into()));
    }
    if RESERVED_HEADERS.contains(&name.to_ascii_lowercase().as_str()) {
        return Err(RemoteError::Header(format!("{name} is set by Tamma")));
    }
    if value.len() > 8192 || value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
        return Err(RemoteError::Header(format!("{name} has an invalid value")));
    }
    Ok(())
}

/// Where a bearer token comes from (an OAuth sign-in). `refresh` is called once after a `401`.
pub trait BearerSource: Send + Sync {
    /// The token to send, or nothing when there is no sign-in.
    fn bearer(&self) -> Option<String>;
    /// Gets a new token after the server refused the current one. True when there is one.
    fn refresh(&self) -> bool;
}

/// An added remote server, with its credentials already resolved. `Debug` shows header names
/// only.
#[derive(Clone)]
pub struct RemoteServer {
    pub url: String,
    pub kind: RemoteKind,
    /// Header name and value; values may be secrets.
    pub headers: Vec<(String, String)>,
    pub bearer: Option<Arc<dyn BearerSource>>,
}

impl std::fmt::Debug for RemoteServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteServer")
            .field("kind", &self.kind)
            .field(
                "headers",
                &self
                    .headers
                    .iter()
                    .map(|(k, _)| k.as_str())
                    .collect::<Vec<_>>(),
            )
            .field("bearer", &self.bearer.is_some())
            .finish_non_exhaustive()
    }
}

/// Time limits for a remote server.
#[derive(Debug, Clone, Copy)]
pub struct RemoteLimits {
    pub connect: Duration,
    /// `initialize` and `tools/list`.
    pub request: Duration,
    /// `tools/call`.
    pub call: Duration,
}

impl Default for RemoteLimits {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(10),
            request: Duration::from_secs(30),
            call: Duration::from_secs(120),
        }
    }
}

/// The legacy SSE transport's stream: messages by id, and the address to POST to.
struct SseStream {
    post_url: Url,
    waiting: Arc<Mutex<HashMap<String, Sender<Value>>>>,
    closed: Arc<std::sync::atomic::AtomicBool>,
    /// Set when the client is dropped: the reader thread stops and closes the stream.
    stop: Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for SseStream {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// One server-sent event being put together line by line.
#[derive(Default)]
struct SseEvent {
    event: String,
    data: String,
    any: bool,
}

impl SseEvent {
    /// Takes one line (without its line ending). Returns the event an empty line completes.
    fn line(&mut self, text: &str) -> Result<Option<(String, String)>, RemoteError> {
        if text.is_empty() {
            if !self.any {
                return Ok(None);
            }
            let done = std::mem::take(self);
            return Ok(Some((done.event, done.data)));
        }
        if text.starts_with(':') {
            return Ok(None);
        }
        let (field, value) = text.split_once(':').unwrap_or((text, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => {
                self.event = value.to_owned();
                self.any = true;
            }
            "data" => {
                if !self.data.is_empty() {
                    self.data.push('\n');
                }
                if self.data.len() + value.len() > MAX_MESSAGE_BYTES {
                    return Err(RemoteError::TooLarge);
                }
                self.data.push_str(value);
                self.any = true;
            }
            _ => {}
        }
        Ok(None)
    }
}

/// A connected remote MCP server. Requests are sent one at a time.
pub struct RemoteMcpClient {
    server: RemoteServer,
    url: Url,
    /// The addresses `url`'s host was checked at; every connection is pinned to them.
    addrs: Vec<SocketAddr>,
    client: Client,
    limits: RemoteLimits,
    session_id: Option<String>,
    initialized: bool,
    next_id: u64,
    sse: Option<SseStream>,
}

impl std::fmt::Debug for RemoteMcpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteMcpClient")
            .field("server", &self.server)
            .field("initialized", &self.initialized)
            .finish_non_exhaustive()
    }
}

fn map_send_error(error: reqwest::Error) -> RemoteError {
    if error.is_timeout() {
        RemoteError::Timeout
    } else {
        RemoteError::Unreachable
    }
}

/// Reads one server-sent event from `reader`: its `event` name and joined `data`. `None` at
/// the end of the stream. Counts bytes into `budget`.
fn read_event(
    reader: &mut impl BufRead,
    budget: &mut usize,
) -> Result<Option<(String, String)>, RemoteError> {
    let mut event = String::new();
    let mut data = String::new();
    let mut any = false;
    loop {
        let mut line = Vec::new();
        let n = reader
            .by_ref()
            .take(MAX_MESSAGE_BYTES as u64 + 1)
            .read_until(b'\n', &mut line)
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::TimedOut {
                    RemoteError::Timeout
                } else {
                    RemoteError::Unreachable
                }
            })?;
        if n == 0 {
            return Ok(any.then_some((event, data)));
        }
        if line.len() > MAX_MESSAGE_BYTES {
            return Err(RemoteError::TooLarge);
        }
        *budget = budget.checked_sub(n).ok_or(RemoteError::TooLarge)?;
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_end_matches(['\r', '\n']);
        if text.is_empty() {
            if any {
                return Ok(Some((event, data)));
            }
            continue;
        }
        if text.starts_with(':') {
            continue;
        }
        let (field, value) = text.split_once(':').unwrap_or((text, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => {
                event = value.to_owned();
                any = true;
            }
            "data" => {
                if !data.is_empty() {
                    data.push('\n');
                }
                if data.len() + value.len() > MAX_MESSAGE_BYTES {
                    return Err(RemoteError::TooLarge);
                }
                data.push_str(value);
                any = true;
            }
            _ => {}
        }
    }
}

fn rpc_result(message: Value) -> Result<Value, RemoteError> {
    if let Some(error) = message.get("error") {
        return Err(RemoteError::Rpc {
            code: error["code"].as_i64().unwrap_or(0),
            // The server's own words: secrets in them (a token it echoes back) are redacted.
            message: tamma_core::redact::sanitize(
                &error["message"]
                    .as_str()
                    .unwrap_or("error")
                    .chars()
                    .take(500)
                    .collect::<String>(),
                600,
            ),
        });
    }
    message
        .get("result")
        .cloned()
        .ok_or(RemoteError::Protocol("a reply with no result"))
}

fn id_key(id: &Value) -> String {
    match id {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

impl RemoteMcpClient {
    /// Checks the address, resolves it once and connects (`initialize`). Nothing is sent before
    /// the address is checked.
    pub fn connect(server: RemoteServer, limits: RemoteLimits) -> Result<Self, RemoteError> {
        let url = validate_url(&server.url)?;
        for (name, value) in &server.headers {
            validate_header(name, value)?;
        }
        let addrs = resolve_checked(&url)?;
        let host = url.host_str().unwrap_or_default().to_owned();
        let mut builder = Client::builder()
            .user_agent(concat!("Tamma Desktop/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(limits.connect)
            .timeout(None::<Duration>)
            .referer(false)
            .redirect(redirect::Policy::none())
            .resolve_to_addrs(&host, &addrs);
        if url.scheme() == "http" {
            builder = builder.no_proxy();
        } else {
            builder = builder.https_only(true);
        }
        let client = builder.build().map_err(|_| RemoteError::Unreachable)?;
        let mut me = Self {
            server,
            url,
            addrs,
            client,
            limits,
            session_id: None,
            initialized: false,
            next_id: 1,
            sse: None,
        };
        if me.server.kind == RemoteKind::Sse {
            me.open_sse()?;
        }
        me.initialize()?;
        Ok(me)
    }

    fn initialize(&mut self) -> Result<(), RemoteError> {
        let result = self.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": "tamma", "version": env!("CARGO_PKG_VERSION")},
            }),
            self.limits.request,
        )?;
        if !result.is_object() {
            return Err(RemoteError::Protocol("initialize answered with no object"));
        }
        self.initialized = true;
        self.notify("notifications/initialized")?;
        Ok(())
    }

    /// The headers every request carries: the server's own, the bearer, and the session's.
    fn header_pairs(&self, bearer: Option<&str>) -> Vec<(String, String)> {
        let mut pairs: Vec<(String, String)> = self.server.headers.clone();
        if let Some(token) = bearer {
            pairs.push(("Authorization".into(), format!("Bearer {token}")));
        }
        if self.initialized {
            pairs.push(("MCP-Protocol-Version".into(), PROTOCOL_VERSION.into()));
        }
        if let Some(id) = &self.session_id {
            pairs.push(("Mcp-Session-Id".into(), id.clone()));
        }
        pairs
    }

    fn with_headers(
        &self,
        mut request: reqwest::blocking::RequestBuilder,
        bearer: Option<&str>,
    ) -> reqwest::blocking::RequestBuilder {
        for (name, value) in self.header_pairs(bearer) {
            request = request.header(name, value);
        }
        request
    }

    /// POSTs `body`, refreshing the bearer once on `401`.
    fn post(
        &mut self,
        url: &Url,
        body: &Value,
        timeout: Duration,
    ) -> Result<Response, RemoteError> {
        let bytes = serde_json::to_vec(body).unwrap_or_default();
        let mut refreshed = false;
        loop {
            let bearer = self.server.bearer.as_ref().and_then(|b| b.bearer());
            let request = self
                .client
                .post(url.clone())
                .timeout(timeout)
                .header("Content-Type", "application/json")
                .header("Accept", "application/json, text/event-stream")
                .body(bytes.clone());
            let response = self
                .with_headers(request, bearer.as_deref())
                .send()
                .map_err(map_send_error)?;
            if response.status().as_u16() == 401 {
                let can = !refreshed && self.server.bearer.as_ref().is_some_and(|b| b.refresh());
                if can {
                    refreshed = true;
                    continue;
                }
                return Err(RemoteError::Unauthorized);
            }
            if !response.status().is_success() {
                return Err(RemoteError::Http(response.status().as_u16()));
            }
            return Ok(response);
        }
    }

    fn notify(&mut self, method: &str) -> Result<(), RemoteError> {
        let body = json!({"jsonrpc": "2.0", "method": method, "params": {}});
        let url = self.post_url();
        self.post(&url, &body, self.limits.request).map(drop)
    }

    fn post_url(&self) -> Url {
        self.sse
            .as_ref()
            .map(|s| s.post_url.clone())
            .unwrap_or_else(|| self.url.clone())
    }

    /// Sends one request and returns its `result`.
    pub fn request(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, RemoteError> {
        let id = self.next_id;
        self.next_id += 1;
        let body = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        if self.sse.is_some() {
            return self.request_sse(id, &body, timeout);
        }
        let url = self.url.clone();
        let deadline = Instant::now() + timeout;
        let response = self.post(&url, &body, timeout)?;
        if let Some(session) = response
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .filter(|v| !v.is_empty() && v.len() <= 256 && v.is_ascii())
        {
            self.session_id = Some(session.to_owned());
        }
        let is_stream = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("text/event-stream"));
        let want = json!(id);
        if is_stream {
            let mut reader = BufReader::new(response);
            let mut budget = MAX_STREAM_BYTES;
            while Instant::now() < deadline {
                let Some((_event, data)) = read_event(&mut reader, &mut budget)? else {
                    break;
                };
                let Ok(message) = serde_json::from_str::<Value>(&data) else {
                    continue;
                };
                if message.get("id") == Some(&want) && message.get("method").is_none() {
                    return rpc_result(message);
                }
            }
            return Err(RemoteError::Protocol("the stream ended with no reply"));
        }
        let mut bytes = Vec::new();
        response
            .take(MAX_MESSAGE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| RemoteError::Unreachable)?;
        if bytes.len() > MAX_MESSAGE_BYTES {
            return Err(RemoteError::TooLarge);
        }
        let message: Value =
            serde_json::from_slice(&bytes).map_err(|_| RemoteError::Protocol("not JSON"))?;
        let message = match message {
            Value::Array(batch) => batch
                .into_iter()
                .find(|m| m.get("id") == Some(&want))
                .ok_or(RemoteError::Protocol("no reply to this request"))?,
            one => one,
        };
        if message.get("id") != Some(&want) {
            return Err(RemoteError::Protocol("a reply to another request"));
        }
        rpc_result(message)
    }

    /// Opens the legacy transport's event stream and waits for the address to POST to. The
    /// reply's headers and the `endpoint` event must each come within `limits.request`; a
    /// `401` refreshes the bearer once. The stream is read on its own thread, which stops (and
    /// closes the stream) when the client is dropped or opening fails.
    fn open_sse(&mut self) -> Result<(), RemoteError> {
        let mut refreshed = false;
        loop {
            match self.open_sse_once() {
                Err(RemoteError::Unauthorized)
                    if !refreshed && self.server.bearer.as_ref().is_some_and(|b| b.refresh()) =>
                {
                    refreshed = true;
                }
                other => return other,
            }
        }
    }

    fn open_sse_once(&mut self) -> Result<(), RemoteError> {
        let bearer = self.server.bearer.as_ref().and_then(|b| b.bearer());
        let mut headers = reqwest::header::HeaderMap::new();
        for (name, value) in self.header_pairs(bearer.as_deref()) {
            let (Ok(name), Ok(value)) = (
                reqwest::header::HeaderName::from_bytes(name.as_bytes()),
                reqwest::header::HeaderValue::from_str(&value),
            ) else {
                return Err(RemoteError::Header("an invalid header".into()));
            };
            headers.insert(name, value);
        }
        headers.insert(
            reqwest::header::ACCEPT,
            reqwest::header::HeaderValue::from_static("text/event-stream"),
        );
        let host = self.url.host_str().unwrap_or_default().to_owned();
        let mut builder = reqwest::Client::builder()
            .user_agent(concat!("Tamma Desktop/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(self.limits.connect)
            .referer(false)
            .redirect(redirect::Policy::none())
            .resolve_to_addrs(&host, &self.addrs);
        builder = if self.url.scheme() == "http" {
            builder.no_proxy()
        } else {
            builder.https_only(true)
        };
        let client = builder.build().map_err(|_| RemoteError::Unreachable)?;
        let request = client.get(self.url.clone()).headers(headers);
        let header_wait = self.limits.request;

        let (opened_tx, opened_rx) = mpsc::channel::<Result<(), RemoteError>>();
        let (endpoint_tx, endpoint_rx) = mpsc::channel::<String>();
        let waiting: Arc<Mutex<HashMap<String, Sender<Value>>>> = Arc::default();
        let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (w, c, st) = (waiting.clone(), closed.clone(), stop.clone());
        std::thread::Builder::new()
            .name("tamma-mcp-sse".into())
            .spawn(move || {
                use std::sync::atomic::Ordering;
                let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    let _ = opened_tx.send(Err(RemoteError::Unreachable));
                    c.store(true, Ordering::SeqCst);
                    return;
                };
                let w2 = w.clone();
                runtime.block_on(async move {
                    let w = w2;
                    let mut response = match tokio::time::timeout(header_wait, request.send()).await
                    {
                        Err(_) => {
                            let _ = opened_tx.send(Err(RemoteError::Timeout));
                            return;
                        }
                        Ok(Err(e)) => {
                            let _ = opened_tx.send(Err(if e.is_timeout() {
                                RemoteError::Timeout
                            } else {
                                RemoteError::Unreachable
                            }));
                            return;
                        }
                        Ok(Ok(response)) => response,
                    };
                    match response.status().as_u16() {
                        401 => {
                            let _ = opened_tx.send(Err(RemoteError::Unauthorized));
                            return;
                        }
                        s if !(200..300).contains(&s) => {
                            let _ = opened_tx.send(Err(RemoteError::Http(s)));
                            return;
                        }
                        _ => {}
                    }
                    if opened_tx.send(Ok(())).is_err() {
                        return;
                    }
                    let mut endpoint = Some(endpoint_tx);
                    let mut pending: Vec<u8> = Vec::new();
                    let mut event = SseEvent::default();
                    // A short wait between checks of `stop`: reading a chunk can be given up
                    // and tried again without losing anything.
                    'read: while !st.load(Ordering::SeqCst) {
                        let chunk = match tokio::time::timeout(
                            Duration::from_millis(200),
                            response.chunk(),
                        )
                        .await
                        {
                            Err(_) => continue,
                            Ok(Ok(Some(chunk))) => chunk,
                            Ok(Ok(None) | Err(_)) => break,
                        };
                        pending.extend_from_slice(&chunk);
                        while let Some(at) = pending.iter().position(|b| *b == b'\n') {
                            let line: Vec<u8> = pending.drain(..=at).collect();
                            let text = String::from_utf8_lossy(&line);
                            let Ok(done) = event.line(text.trim_end_matches(['\r', '\n'])) else {
                                break 'read;
                            };
                            let Some((name, data)) = done else {
                                continue;
                            };
                            if name == "endpoint" {
                                if let Some(tx) = endpoint.take() {
                                    let _ = tx.send(data);
                                }
                                continue;
                            }
                            let Ok(message) = serde_json::from_str::<Value>(&data) else {
                                continue;
                            };
                            if message.get("method").is_some() {
                                continue;
                            }
                            if let Some(id) = message.get("id") {
                                let tx = w
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner())
                                    .remove(&id_key(id));
                                if let Some(tx) = tx {
                                    let _ = tx.send(message);
                                }
                            }
                        }
                        if pending.len() > MAX_MESSAGE_BYTES {
                            break;
                        }
                    }
                    // `response` drops here: the stream's connection is closed.
                });
                c.store(true, Ordering::SeqCst);
                w.lock().unwrap_or_else(|p| p.into_inner()).clear();
            })
            .map_err(|_| RemoteError::Unreachable)?;
        let fail = |e: RemoteError| {
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
            e
        };
        opened_rx
            .recv_timeout(header_wait + Duration::from_secs(1))
            .map_err(|_| fail(RemoteError::Timeout))?
            .map_err(fail)?;
        let endpoint = endpoint_rx
            .recv_timeout(self.limits.request)
            .map_err(|_| fail(RemoteError::Protocol("the stream named no endpoint")))?;
        let post_url = self
            .url
            .join(endpoint.trim())
            .map_err(|_| fail(RemoteError::Protocol("an invalid endpoint")))?;
        // The messages go to the same server the stream came from, never elsewhere, at an
        // address that passes the same checks (no user info, no fragment).
        if post_url.origin() != self.url.origin() {
            return Err(fail(RemoteError::Protocol("an endpoint on another origin")));
        }
        let post_url = validate_url(post_url.as_str()).map_err(fail)?;
        self.sse = Some(SseStream {
            post_url,
            waiting,
            closed,
            stop,
        });
        Ok(())
    }

    fn request_sse(
        &mut self,
        id: u64,
        body: &Value,
        timeout: Duration,
    ) -> Result<Value, RemoteError> {
        let (tx, rx): (Sender<Value>, Receiver<Value>) = mpsc::channel();
        let (post_url, waiting, closed) = {
            let sse = self.sse.as_ref().ok_or(RemoteError::Unreachable)?;
            (
                sse.post_url.clone(),
                sse.waiting.clone(),
                sse.closed.clone(),
            )
        };
        if closed.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(RemoteError::Unreachable);
        }
        let key = id.to_string();
        waiting
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(key.clone(), tx);
        let sent = self.post(&post_url, body, timeout);
        if let Err(e) = sent {
            waiting
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&key);
            return Err(e);
        }
        match rx.recv_timeout(timeout) {
            Ok(message) => rpc_result(message),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                waiting
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&key);
                Err(RemoteError::Timeout)
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(RemoteError::Unreachable),
        }
    }

    /// `tools/list`, following pages up to `max_tools` tools. Returns the raw tool objects.
    pub fn list_tools(&mut self, max_tools: usize) -> Result<Vec<Value>, RemoteError> {
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..32 {
            let params = match &cursor {
                Some(c) => json!({"cursor": c}),
                None => json!({}),
            };
            let result = self.request("tools/list", params, self.limits.request)?;
            let page = result["tools"]
                .as_array()
                .ok_or(RemoteError::Protocol("tools/list answered with no tools"))?;
            for tool in page {
                if tools.len() >= max_tools {
                    return Ok(tools);
                }
                tools.push(tool.clone());
            }
            cursor = result["nextCursor"].as_str().map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        Ok(tools)
    }

    /// `tools/call`. Returns the raw result object.
    pub fn call_tool(&mut self, name: &str, arguments: Value) -> Result<Value, RemoteError> {
        let timeout = self.limits.call;
        self.request(
            "tools/call",
            json!({"name": name, "arguments": arguments}),
            timeout,
        )
    }

    /// Whether the legacy stream has closed (the client should be opened again).
    pub fn is_broken(&self) -> bool {
        self.sse
            .as_ref()
            .is_some_and(|s| s.closed.load(std::sync::atomic::Ordering::SeqCst))
    }
}

impl Drop for RemoteMcpClient {
    fn drop(&mut self) {
        // A Streamable HTTP session is ended politely; failures don't matter.
        if self.sse.is_none() && self.session_id.is_some() {
            let bearer = self.server.bearer.as_ref().and_then(|b| b.bearer());
            let request = self
                .client
                .delete(self.url.clone())
                .timeout(Duration::from_secs(2));
            let _ = self.with_headers(request, bearer.as_deref()).send();
        }
    }
}

#[cfg(test)]
mod tests;
