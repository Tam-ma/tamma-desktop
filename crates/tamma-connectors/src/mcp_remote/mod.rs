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

/// Whether `ip` is an address Tamma never connects an added server to.
fn forbidden_ip(ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    };
    match ip {
        IpAddr::V4(v4) => {
            v4.is_unspecified() || v4.is_link_local() || v4.is_multicast() || v4.is_broadcast()
        }
        IpAddr::V6(v6) => {
            v6.is_unspecified() || v6.is_multicast() || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

fn is_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        IpAddr::V4(v4) => v4.is_loopback(),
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
        return Err(RemoteError::Address("a link-local or unspecified address"));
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
            "resolves to a link-local or unspecified address",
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
}

/// A connected remote MCP server. Requests are sent one at a time.
pub struct RemoteMcpClient {
    server: RemoteServer,
    url: Url,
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
            message: error["message"]
                .as_str()
                .unwrap_or("error")
                .chars()
                .take(500)
                .collect(),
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

    fn with_headers(
        &self,
        mut request: reqwest::blocking::RequestBuilder,
        bearer: Option<&str>,
    ) -> reqwest::blocking::RequestBuilder {
        for (name, value) in &self.server.headers {
            request = request.header(name.as_str(), value.as_str());
        }
        if let Some(token) = bearer {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        if self.initialized {
            request = request.header("MCP-Protocol-Version", PROTOCOL_VERSION);
        }
        if let Some(id) = &self.session_id {
            request = request.header("Mcp-Session-Id", id.as_str());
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

    /// Opens the legacy transport's event stream and waits for the address to POST to.
    fn open_sse(&mut self) -> Result<(), RemoteError> {
        let bearer = self.server.bearer.as_ref().and_then(|b| b.bearer());
        let request = self
            .client
            .get(self.url.clone())
            .header("Accept", "text/event-stream");
        let response = self
            .with_headers(request, bearer.as_deref())
            .send()
            .map_err(map_send_error)?;
        match response.status().as_u16() {
            401 => return Err(RemoteError::Unauthorized),
            s if !(200..300).contains(&s) => return Err(RemoteError::Http(s)),
            _ => {}
        }
        let (endpoint_tx, endpoint_rx) = mpsc::channel::<String>();
        let waiting: Arc<Mutex<HashMap<String, Sender<Value>>>> = Arc::default();
        let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (w, c) = (waiting.clone(), closed.clone());
        std::thread::Builder::new()
            .name("tamma-mcp-sse".into())
            .spawn(move || {
                let mut reader = BufReader::new(response);
                let mut endpoint = Some(endpoint_tx);
                loop {
                    // The budget is per message: the stream itself lives as long as the session.
                    let mut budget = MAX_MESSAGE_BYTES * 2;
                    match read_event(&mut reader, &mut budget) {
                        Ok(Some((event, data))) => {
                            if event == "endpoint" {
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
                        Ok(None) | Err(_) => break,
                    }
                }
                c.store(true, std::sync::atomic::Ordering::SeqCst);
                w.lock().unwrap_or_else(|p| p.into_inner()).clear();
            })
            .map_err(|_| RemoteError::Unreachable)?;
        let endpoint = endpoint_rx
            .recv_timeout(self.limits.request)
            .map_err(|_| RemoteError::Protocol("the stream named no endpoint"))?;
        let post_url = self
            .url
            .join(endpoint.trim())
            .map_err(|_| RemoteError::Protocol("an invalid endpoint"))?;
        // The messages go to the same server the stream came from, never elsewhere.
        if post_url.origin() != self.url.origin() {
            return Err(RemoteError::Protocol("an endpoint on another origin"));
        }
        self.sse = Some(SseStream {
            post_url,
            waiting,
            closed,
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
