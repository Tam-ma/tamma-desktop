//! Native async client for `tammad`'s local IPC protocol (D2-1 wire format).
//!
//! This is a self-contained re-implementation of the daemon's framing so the
//! desktop host never links the daemon/store crates:
//!
//! ```text
//! +----------------------+-----------+-----------------------+
//! | u32 BE body length L | kind (u8) | payload (L - 1 bytes) |
//! +----------------------+-----------+-----------------------+
//! ```
//!
//! `L` covers the kind byte and payload and must lie in `[2, 1 MiB]`; only the
//! JSON kind (`0x01`) is spoken (CBOR is never negotiated). Payloads are
//! JSON-RPC 2.0. The first request on a connection must be `daemon.hello`.
//!
//! One connection multiplexes concurrent requests (matched by numeric id) and
//! server notifications (`events.delta`, `events.snapshot`, `events.reset`,
//! `events.error`), which are handed to a single bounded channel.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot, watch};

/// Bytes in the length prefix.
pub const HEADER_LEN: usize = 4;
/// Length prefix + kind byte.
pub const FRAME_HEADER_LEN: usize = HEADER_LEN + 1;
/// Smallest legal body: kind byte + one payload byte.
pub const MIN_BODY_LEN: usize = 2;
/// Mirrors `tamma_core::MAX_FRAME_BYTES`.
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;
/// UTF-8 JSON-RPC 2.0 control frame.
pub const KIND_JSON: u8 = 0x01;
/// The protocol major/minor this client speaks (`tamma_core::PROTOCOL_VERSION`).
pub const PROTOCOL_MAJOR: u16 = 1;
pub const PROTOCOL_MINOR: u16 = 0;
/// Server-side replay page ceiling (`tamma_core::REPLAY_WINDOW`).
pub const REPLAY_WINDOW: usize = 128;
/// Default per-request timeout.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a chat turn may run before the app stops waiting for it.
pub const CHAT_TURN_TIMEOUT: Duration = Duration::from_secs(3600);

/// How long a request may take. Most answer at once; a few run a tool or read the web.
pub fn call_timeout(method: &str) -> Duration {
    match method {
        // A quota read may start a CLI and wait for its handshake and quota reply.
        "provider.quota.probe" | "provider.limits.try_again" => Duration::from_secs(75),
        // `agy update` and direct verified CLI installs may run for up to 5 minutes.
        "provider.account.agy.update" | "provider.cli.install.direct" => {
            Duration::from_secs(6 * 60)
        }
        // agy is asked its version (8 s, and 30 s more on a first start that waits for the
        // antivirus scan), then the updater service and, when it doesn't answer, the public
        // changelog are read (10 s at most each).
        "provider.account.agy.hint" => Duration::from_secs(75),
        // A check runs the program's `--version` (as above) and then its sign-in check (10 s).
        "provider.detect" => Duration::from_secs(60),
        "provider.account.agy.version" => Duration::from_secs(45),
        // A chat turn (and a held message routed as a new request, which runs one) runs a
        // model and may start a workflow: it can take minutes.
        "orc.chat" | "requirements.route" => CHAT_TURN_TIMEOUT,
        _ => CALL_TIMEOUT,
    }
}

/// Notifications buffered before the reader applies backpressure to the socket.
const NOTIFICATION_QUEUE: usize = 256;
/// Encoded frames queued for the writer task.
const OUTBOUND_QUEUE: usize = 64;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// JSON-RPC error object returned by the daemon.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// `tamma_core::ErrorCode::Conflict` (consistency boundary changed).
pub const RPC_CONFLICT: i64 = -32010;

/// Shown when Tamma's own reply has nothing written for people.
const RPC_FALLBACK: &str =
    "Tamma couldn't finish that. Try again, and restart Tamma if it keeps happening.";

impl RpcError {
    /// What a person sees: Tamma's own message, written for people, with a plain next step
    /// when it has none. Never the JSON-RPC number.
    pub fn plain_message(&self) -> String {
        let text = self.message.trim();
        match self.code {
            // Method not found: an older Tamma.
            -32601 => "This version of Tamma can't do that yet. Update Tamma and try again.".into(),
            // Overloaded, shutting down.
            -32005 => "Tamma is busy. Try again in a moment.".into(),
            -32011 => "Tamma is restarting. Try again in a moment.".into(),
            // Parse, invalid request, internal: nothing in the text is meant for people.
            -32700 | -32600 | -32603 => RPC_FALLBACK.into(),
            _ if text.is_empty() => RPC_FALLBACK.into(),
            _ => text.to_owned(),
        }
    }
}

#[derive(Debug)]
pub enum ClientError {
    Io(std::io::Error),
    TooLarge {
        len: usize,
    },
    BadLength {
        len: usize,
    },
    BadKind {
        kind: u8,
    },
    Json(serde_json::Error),
    Rpc(RpcError),
    /// The daemon closed the connection (or it was never usable).
    Closed,
    Timeout,
    /// The endpoint advertised in `daemon.pid` failed validation.
    Endpoint(String),
}

impl ClientError {
    /// Stable machine code for the UI (`{ code, message }` errors).
    pub fn code(&self) -> &'static str {
        match self {
            ClientError::Io(_) => "DAEMON.IO",
            ClientError::TooLarge { .. } => "DAEMON.FRAME_TOO_LARGE",
            ClientError::BadLength { .. } | ClientError::BadKind { .. } => "DAEMON.MALFORMED_FRAME",
            ClientError::Json(_) => "DAEMON.BAD_JSON",
            ClientError::Rpc(e) if e.code == RPC_CONFLICT => "DAEMON.CONFLICT",
            ClientError::Rpc(_) => "DAEMON.RPC_ERROR",
            ClientError::Closed => "DAEMON.CLOSED",
            ClientError::Timeout => "DAEMON.TIMEOUT",
            ClientError::Endpoint(_) => "DAEMON.BAD_ENDPOINT",
        }
    }

    /// Whether a request may or may not have reached the daemon (honest receipts).
    pub fn outcome_unknown(&self) -> bool {
        matches!(
            self,
            ClientError::Closed | ClientError::Timeout | ClientError::Io(_)
        )
    }
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::Io(e) => write!(f, "Tamma lost its connection: {e}"),
            ClientError::TooLarge { len } => write!(
                f,
                "frame body of {len} bytes exceeds the {MAX_FRAME_BYTES} byte ceiling"
            ),
            ClientError::BadLength { len } => {
                write!(f, "malformed frame length {len} (minimum {MIN_BODY_LEN})")
            }
            ClientError::BadKind { kind } => {
                write!(f, "unsupported or unnegotiated frame kind 0x{kind:02x}")
            }
            ClientError::Json(e) => write!(f, "Tamma sent a reply that could not be read: {e}"),
            ClientError::Rpc(e) => f.write_str(&e.plain_message()),
            ClientError::Closed => f.write_str("Tamma closed the connection"),
            ClientError::Timeout => f.write_str("Tamma took too long to respond"),
            ClientError::Endpoint(m) => write!(f, "Tamma refused an untrusted address: {m}"),
        }
    }
}

impl std::error::Error for ClientError {}

impl From<std::io::Error> for ClientError {
    fn from(e: std::io::Error) -> Self {
        ClientError::Io(e)
    }
}

impl From<serde_json::Error> for ClientError {
    fn from(e: serde_json::Error) -> Self {
        ClientError::Json(e)
    }
}

// ---------------------------------------------------------------------------
// Framing
// ---------------------------------------------------------------------------

/// Encodes one JSON frame. Refuses payloads that would exceed the ceiling.
pub fn encode_frame(payload: &[u8]) -> Result<Vec<u8>, ClientError> {
    let len = payload.len() + 1;
    if len > MAX_FRAME_BYTES {
        return Err(ClientError::TooLarge { len });
    }
    if len < MIN_BODY_LEN {
        return Err(ClientError::BadLength { len });
    }
    let mut out = Vec::with_capacity(HEADER_LEN + len);
    out.extend_from_slice(&(len as u32).to_be_bytes());
    out.push(KIND_JSON);
    out.extend_from_slice(payload);
    Ok(out)
}

/// Reads one frame. `Ok(None)` on a clean EOF at a frame boundary.
///
/// Length and kind are validated from the 5-byte header before any buffer is
/// reserved for the body, so a hostile peer cannot make the host allocate.
pub async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> Result<Option<Vec<u8>>, ClientError> {
    let mut len_buf = [0u8; HEADER_LEN];
    let mut filled = 0;
    while filled < HEADER_LEN {
        let n = r.read(&mut len_buf[filled..]).await?;
        if n == 0 {
            return if filled == 0 {
                Ok(None)
            } else {
                Err(ClientError::Closed)
            };
        }
        filled += n;
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_FRAME_BYTES {
        return Err(ClientError::TooLarge { len });
    }
    if len < MIN_BODY_LEN {
        return Err(ClientError::BadLength { len });
    }
    let kind = r.read_u8().await.map_err(eof_is_closed)?;
    if kind != KIND_JSON {
        return Err(ClientError::BadKind { kind });
    }
    let mut payload = vec![0u8; len - 1];
    r.read_exact(&mut payload).await.map_err(eof_is_closed)?;
    Ok(Some(payload))
}

fn eof_is_closed(e: std::io::Error) -> ClientError {
    if e.kind() == std::io::ErrorKind::UnexpectedEof {
        ClientError::Closed
    } else {
        ClientError::Io(e)
    }
}

// ---------------------------------------------------------------------------
// Protocol types (wire shapes of tamma-core, re-declared)
// ---------------------------------------------------------------------------

/// A `tamma_core::Seq` value. On the wire a seq is a *decimal string* (so JS
/// never loses precision above 2^53); bare integers are accepted too.
pub fn seq_of(v: Option<&Value>) -> Option<u64> {
    match v? {
        Value::String(s) => s.parse().ok(),
        Value::Number(n) => n.as_u64(),
        _ => None,
    }
}

fn de_seq<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
    let v = Value::deserialize(d)?;
    seq_of(Some(&v)).ok_or_else(|| serde::de::Error::custom("expected a decimal seq"))
}

/// Serialize a seq the way the daemon does: as a decimal string.
pub fn ser_seq<S: serde::Serializer>(v: &u64, s: S) -> Result<S::Ok, S::Error> {
    s.collect_str(v)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtocolVersion {
    pub major: u16,
    pub minor: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerInfo {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Capabilities {
    #[serde(default)]
    pub encodings: Vec<String>,
    #[serde(default)]
    pub features: Vec<String>,
    #[serde(default)]
    pub max_frame_bytes: usize,
    #[serde(default)]
    pub replay_window: usize,
}

/// `daemon.hello` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloAck {
    pub protocol: ProtocolVersion,
    pub server: PeerInfo,
    pub encoding: String,
    #[serde(default)]
    pub capabilities: Capabilities,
    pub store_id: String,
    #[serde(deserialize_with = "de_seq", serialize_with = "ser_seq")]
    pub head: u64,
    #[serde(default)]
    pub user_session_verified: bool,
}

/// A server-pushed JSON-RPC notification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Notification {
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

/// `events.replay` page.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct EventPage {
    pub events: Vec<Value>,
    #[serde(deserialize_with = "de_seq")]
    pub next_after_seq: u64,
    pub has_more: bool,
    #[serde(deserialize_with = "de_seq")]
    pub head: u64,
}

/// One materialized projection row from `events.bootstrap`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct BootstrapRow {
    pub id: String,
    pub status: String,
    #[serde(default)]
    pub state: Value,
    #[serde(default)]
    pub updated_at: String,
}

/// Active projects and unfinished workflows from `events.bootstrap`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct BootstrapSnapshot {
    #[serde(default)]
    pub projects: Vec<BootstrapRow>,
    #[serde(default)]
    pub workflows: Vec<BootstrapRow>,
}

/// One event proposed by `command.submit` (`tamma_core::NewEvent`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NewEvent {
    #[serde(rename = "type")]
    pub event_type: String,
    pub payload: Value,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<Tag>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tag {
    pub key: String,
    pub value: String,
}

/// Validates an `AGGREGATE.ACTION.STATUS` event type exactly like the daemon.
pub fn valid_event_type(raw: &str) -> bool {
    let segments: Vec<&str> = raw.split('.').collect();
    segments.len() == 3
        && segments.iter().all(|s| {
            !s.is_empty()
                && s.len() <= 48
                && s.as_bytes()[0].is_ascii_uppercase()
                && s.bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        })
}

/// Validates a tag exactly like the daemon (`tamma_core::Tag::validate`).
pub fn valid_tag(key: &str, value: &str) -> bool {
    let key_ok = !key.is_empty()
        && key.len() <= 64
        && key.as_bytes()[0].is_ascii_alphabetic()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    key_ok && !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

/// A fresh UUIDv7 command id (the daemon rejects any other version).
pub fn new_command_id() -> String {
    uuid::Uuid::now_v7().to_string()
}

// ---------------------------------------------------------------------------
// Endpoint discovery
// ---------------------------------------------------------------------------

/// Where the endpoint came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EndpointSource {
    /// `daemon.pid` attach metadata published by the running instance.
    PidFile,
    /// Conventional `<root>/daemon.sock` (Unix only).
    Default,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub path: PathBuf,
    pub source: EndpointSource,
    /// The pid the daemon advertised, if any.
    pub pid: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct PidInfo {
    pid: u32,
    endpoint: PathBuf,
}

/// Accept only endpoints the daemon could legitimately have published: a
/// socket inside the private state root (Unix) or a `tamma-` named pipe
/// (Windows). Anything else in a tampered `daemon.pid` is ignored.
pub fn endpoint_is_trusted(root: &Path, endpoint: &Path) -> bool {
    if cfg!(windows) {
        endpoint
            .to_str()
            .and_then(|s| s.strip_prefix(r"\\.\pipe\tamma-"))
            .is_some_and(|rest| !rest.is_empty() && !rest.contains(['\\', '/']))
    } else {
        endpoint.is_absolute()
            && endpoint.parent() == Some(root)
            && endpoint.file_name().is_some_and(|n| n == "daemon.sock")
    }
}

fn published_endpoint(root: &Path, info: PidInfo) -> Result<Endpoint, ClientError> {
    // The daemon canonicalizes its root; compare like with like.
    let canon_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let canon_endpoint = match (info.endpoint.parent(), info.endpoint.file_name()) {
        (Some(dir), Some(name)) if !cfg!(windows) => std::fs::canonicalize(dir)
            .map(|d| d.join(name))
            .unwrap_or_else(|_| info.endpoint.clone()),
        _ => info.endpoint.clone(),
    };
    if endpoint_is_trusted(&canon_root, &canon_endpoint) {
        return Ok(Endpoint {
            path: info.endpoint,
            source: EndpointSource::PidFile,
            pid: Some(info.pid),
        });
    }
    Err(ClientError::Endpoint(
        "daemon.pid advertises an endpoint outside the state root".into(),
    ))
}

/// Resolve the daemon endpoint from `TAMMA_HOME` conventions.
pub fn discover_endpoint(root: &Path) -> Result<Endpoint, ClientError> {
    let pid_path = root.join("daemon.pid");
    if let Ok(raw) = std::fs::read(&pid_path) {
        if let Ok(info) = serde_json::from_slice::<PidInfo>(&raw) {
            return published_endpoint(root, info);
        }
    }
    if cfg!(windows) {
        // Pipe names derive from the canonical root inside the daemon; without
        // attach metadata there is nothing trustworthy to dial.
        return Err(ClientError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "daemon.pid not found",
        )));
    }
    Ok(Endpoint {
        path: root.join("daemon.sock"),
        source: EndpointSource::Default,
        pid: None,
    })
}

// ---------------------------------------------------------------------------
// Transport
// ---------------------------------------------------------------------------

/// Any bidirectional local stream.
pub trait IpcStream: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> IpcStream for T {}

/// Dial the endpoint and verify the *server's* identity before a byte is
/// written, so a squatted socket/pipe can never receive our requests:
///
/// - Unix: the peer's UID (via `SO_PEERCRED` / `getpeereid`) must equal ours.
/// - Windows: the pipe server's process id must equal the pid the daemon
///   published in `daemon.pid` (tokio's client defaults to
///   `SECURITY_IDENTIFICATION`, so the server cannot impersonate us either).
#[cfg(unix)]
pub async fn dial(endpoint: &Endpoint) -> Result<Box<dyn IpcStream>, ClientError> {
    let stream = tokio::net::UnixStream::connect(&endpoint.path).await?;
    let peer = stream.peer_cred()?.uid();
    // SAFETY: geteuid() has no preconditions and cannot fail.
    let me = unsafe { libc::geteuid() };
    if peer != me {
        return Err(ClientError::Endpoint(format!(
            "socket is served by uid {peer}, not the current user"
        )));
    }
    Ok(Box::new(stream))
}

#[cfg(windows)]
pub async fn dial(endpoint: &Endpoint) -> Result<Box<dyn IpcStream>, ClientError> {
    use std::os::windows::io::AsRawHandle;
    use tokio::net::windows::named_pipe::ClientOptions;
    const ERROR_PIPE_BUSY: i32 = 231;
    let expected = endpoint
        .pid
        .ok_or_else(|| ClientError::Endpoint("daemon.pid did not publish a server pid".into()))?;
    let name = endpoint.path.as_os_str();
    for _ in 0..50 {
        match ClientOptions::new().open(name) {
            Ok(client) => {
                let mut pid: u32 = 0;
                // SAFETY: the handle is a valid, open pipe handle owned by
                // `client` for the whole call, and `pid` is a valid out-pointer.
                let ok = unsafe {
                    windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId(
                        client.as_raw_handle() as _,
                        &mut pid,
                    )
                };
                if ok == 0 || pid != expected {
                    return Err(ClientError::Endpoint(
                        "named pipe is not served by the published tammad process".into(),
                    ));
                }
                return Ok(Box::new(client));
            }
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(e) => return Err(ClientError::Io(e)),
        }
    }
    Err(ClientError::Timeout)
}

// ---------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, RpcError>>>>>;

/// One negotiated, multiplexed daemon connection. Cheap to share via `Arc`.
#[derive(Debug)]
pub struct DaemonClient {
    outbound: mpsc::Sender<Vec<u8>>,
    pending: Pending,
    next_id: AtomicU64,
    closed: watch::Receiver<bool>,
    shutdown: watch::Sender<bool>,
    ack: Mutex<Option<HelloAck>>,
}

impl DaemonClient {
    /// Dial `endpoint` and negotiate (unprivileged connection without a user-session secret).
    pub async fn connect(
        endpoint: &Endpoint,
        client_version: &str,
        timeout: Duration,
    ) -> Result<(Arc<DaemonClient>, mpsc::Receiver<Notification>), ClientError> {
        Self::connect_with_user_session(endpoint, client_version, timeout, None).await
    }

    /// Dial `endpoint` and negotiate with an optional Desktop per-launch capability secret.
    pub async fn connect_with_user_session(
        endpoint: &Endpoint,
        client_version: &str,
        timeout: Duration,
        user_session_secret: Option<&str>,
    ) -> Result<(Arc<DaemonClient>, mpsc::Receiver<Notification>), ClientError> {
        let stream = tokio::time::timeout(timeout, dial(endpoint))
            .await
            .map_err(|_| ClientError::Timeout)??;
        let (client, notes) = Self::over(stream);
        tokio::time::timeout(
            timeout,
            client.hello_with_user_session(client_version, user_session_secret),
        )
        .await
        .map_err(|_| ClientError::Timeout)??;
        Ok((client, notes))
    }

    /// Wrap an already-connected stream (no negotiation). Spawns the reader
    /// and writer tasks on the current Tokio runtime.
    pub fn over<S: IpcStream>(stream: S) -> (Arc<DaemonClient>, mpsc::Receiver<Notification>) {
        let (mut read_half, mut write_half) = tokio::io::split(stream);
        let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(OUTBOUND_QUEUE);
        let (note_tx, note_rx) = mpsc::channel::<Notification>(NOTIFICATION_QUEUE);
        let (closed_tx, closed_rx) = watch::channel(false);
        let (shutdown_tx, mut writer_shutdown) = watch::channel(false);
        let mut reader_shutdown = shutdown_tx.subscribe();
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));

        tokio::spawn(async move {
            loop {
                if *writer_shutdown.borrow() {
                    break;
                }
                tokio::select! {
                    biased;
                    _ = writer_shutdown.changed() => break,
                    maybe = out_rx.recv() => {
                        let Some(frame) = maybe else { break };
                        if write_half.write_all(&frame).await.is_err() || write_half.flush().await.is_err() {
                            break;
                        }
                    }
                }
            }
            let _ = write_half.shutdown().await;
        });

        let reader_pending = pending.clone();
        tokio::spawn(async move {
            loop {
                if *reader_shutdown.borrow() {
                    break;
                }
                let frame = tokio::select! {
                    biased;
                    _ = reader_shutdown.changed() => break,
                    res = read_frame(&mut read_half) => res,
                };
                let payload = match frame {
                    Ok(Some(p)) => p,
                    Ok(None) | Err(_) => break,
                };
                let Ok(value) = serde_json::from_slice::<Value>(&payload) else {
                    // A non-JSON frame means the stream can no longer be trusted.
                    break;
                };
                let is_notification = value.get("method").is_some() && value.get("id").is_none();
                if is_notification {
                    if let Ok(n) = serde_json::from_value::<Notification>(value) {
                        if note_tx.send(n).await.is_err() {
                            // Nobody is consuming events; keep serving responses.
                        }
                    }
                    continue;
                }
                route_response(&reader_pending, value);
            }
            // Fail every in-flight request: they will never be answered.
            if let Ok(mut map) = reader_pending.lock() {
                map.clear();
            }
            let _ = closed_tx.send(true);
        });

        let client = Arc::new(DaemonClient {
            outbound: out_tx,
            pending,
            next_id: AtomicU64::new(1),
            closed: closed_rx,
            shutdown: shutdown_tx,
            ack: Mutex::new(None),
        });
        (client, note_rx)
    }

    /// Actively closes the underlying connection and stops reader/writer tasks so a failed
    /// hydration or subscription never leaves a dangling open socket.
    pub fn close(&self) {
        let _ = self.shutdown.send(true);
    }

    /// The negotiated hello ack (set once `hello` succeeded).
    pub fn ack(&self) -> Option<HelloAck> {
        self.ack.lock().ok().and_then(|g| g.clone())
    }

    pub fn is_closed(&self) -> bool {
        *self.closed.borrow()
    }

    /// Resolves once the daemon has closed the connection.
    pub async fn closed(&self) {
        let mut rx = self.closed.clone();
        while !*rx.borrow_and_update() {
            if rx.changed().await.is_err() {
                return;
            }
        }
    }

    /// Send a request and await its response.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, ClientError> {
        self.call_with_timeout(method, params, call_timeout(method))
            .await
    }

    pub async fn call_with_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, ClientError> {
        if self.is_closed() {
            return Err(ClientError::Closed);
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let frame = encode_frame(&serde_json::to_vec(&request)?)?;
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .map_err(|_| ClientError::Closed)?
            .insert(id, tx);
        if self.outbound.send(frame).await.is_err() {
            self.forget(id);
            return Err(ClientError::Closed);
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err(e))) => Err(ClientError::Rpc(e)),
            Ok(Err(_)) => Err(ClientError::Closed),
            Err(_) => {
                self.forget(id);
                Err(ClientError::Timeout)
            }
        }
    }

    fn forget(&self, id: u64) {
        if let Ok(mut map) = self.pending.lock() {
            map.remove(&id);
        }
    }

    pub async fn hello(&self, client_version: &str) -> Result<HelloAck, ClientError> {
        self.hello_with_user_session(client_version, None).await
    }

    pub async fn hello_with_user_session(
        &self,
        client_version: &str,
        user_session_secret: Option<&str>,
    ) -> Result<HelloAck, ClientError> {
        let mut params = json!({
            "protocol": {"major": PROTOCOL_MAJOR, "minor": PROTOCOL_MINOR},
            "client": {"name": "tamma-desktop", "version": client_version},
            "encodings": ["json"],
            "features": [],
        });
        if let Some(secret) = user_session_secret {
            params["user_session"] = json!({"kind": "capability", "secret": secret});
        }
        let ack: HelloAck = serde_json::from_value(self.call("daemon.hello", params).await?)?;
        if let Ok(mut g) = self.ack.lock() {
            *g = Some(ack.clone());
        }
        Ok(ack)
    }

    pub async fn ping(&self) -> Result<Value, ClientError> {
        self.call("daemon.ping", json!({})).await
    }

    pub async fn status(&self) -> Result<Value, ClientError> {
        self.call("daemon.status", json!({})).await
    }

    /// Ask the daemon to drain and stop. Returns only once the daemon has
    /// confirmed (`{"draining": true}`).
    pub async fn shutdown(&self) -> Result<bool, ClientError> {
        self.shutdown_within(call_timeout("daemon.shutdown")).await
    }

    /// [`Self::shutdown`], waiting at most `timeout` for the answer.
    pub async fn shutdown_within(&self, timeout: Duration) -> Result<bool, ClientError> {
        let v = self
            .call_with_timeout("daemon.shutdown", json!({}), timeout)
            .await?;
        Ok(v.get("draining").and_then(Value::as_bool).unwrap_or(false))
    }

    pub async fn subscribe(
        &self,
        after_seq: u64,
        store_id: Option<&str>,
    ) -> Result<Value, ClientError> {
        let mut params = json!({"after_seq": after_seq.to_string()});
        if let Some(sid) = store_id {
            params["store_id"] = json!(sid);
        }
        self.call("events.subscribe", params).await
    }

    pub async fn bootstrap(&self) -> Result<BootstrapSnapshot, ClientError> {
        let v = self.call("events.bootstrap", json!({})).await?;
        Ok(serde_json::from_value(v)?)
    }

    pub async fn replay(&self, after_seq: u64, limit: usize) -> Result<EventPage, ClientError> {
        let v = self
            .call(
                "events.replay",
                json!({"after_seq": after_seq.to_string(), "limit": limit.clamp(1, REPLAY_WINDOW)}),
            )
            .await?;
        Ok(serde_json::from_value(v)?)
    }

    /// Append events under a fresh UUIDv7 command id. Returns `(command_id, result)`.
    pub async fn submit(&self, events: Vec<NewEvent>) -> (String, Result<Value, ClientError>) {
        let command_id = new_command_id();
        let result = self
            .call(
                "command.submit",
                json!({"command_id": command_id, "events": events}),
            )
            .await;
        (command_id, result)
    }
}

fn route_response(pending: &Pending, value: Value) {
    let result = match value.get("error") {
        Some(err) if !err.is_null() => Err(serde_json::from_value::<RpcError>(err.clone())
            .unwrap_or(RpcError {
                code: -32603,
                message: "malformed error object".into(),
                data: None,
            })),
        _ => Ok(value.get("result").cloned().unwrap_or(Value::Null)),
    };
    let Ok(mut map) = pending.lock() else {
        return;
    };
    match value.get("id").and_then(Value::as_u64) {
        Some(id) => {
            if let Some(tx) = map.remove(&id) {
                let _ = tx.send(result);
            }
        }
        // A null-id error is connection-level (hello timeout, malformed frame):
        // it applies to every outstanding request.
        None => {
            if let Err(e) = result {
                for (_, tx) in map.drain() {
                    let _ = tx.send(Err(e.clone()));
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// No error a person sees carries "Tamma reported an error" or a JSON-RPC number.
    #[test]
    fn rpc_errors_reach_the_ui_without_raw_codes() {
        let codes = [
            -32700, -32600, -32601, -32602, -32603, -32001, -32002, -32003, -32004, -32005, -32009,
            -32010, -32011, -32012, -32013, -32099,
        ];
        for code in codes {
            for message in [
                "",
                "  ",
                "Choose a folder of your own: not your home folder, the top of a drive, a hidden folder or Tamma's data folder.",
                "internal workspace error",
            ] {
                let error = ClientError::Rpc(RpcError {
                    code,
                    message: message.to_owned(),
                    data: None,
                });
                let shown = error.to_string();
                assert!(!shown.is_empty());
                assert!(!shown.contains("reported an error"), "{shown}");
                assert!(!shown.contains(&code.to_string()), "{shown}");
                assert!(!shown.contains("-32"), "{shown}");
                let through = crate::daemon_ops::client_error_for_test(error);
                assert!(!through.message.contains("-32"), "{}", through.message);
            }
        }
        // Tamma's own message for people is kept as written, with its stable code.
        let refused = ClientError::Rpc(RpcError {
            code: -32602,
            message:
                "This folder is inside a Git repository. Add the repository's top folder instead."
                    .into(),
            data: Some(serde_json::json!({"code": "PROJECT.NOT_REPO_ROOT"})),
        });
        let error = crate::daemon_ops::client_error_for_test(refused);
        assert_eq!(error.code, "PROJECT.NOT_REPO_ROOT");
        assert_eq!(
            error.message,
            "This folder is inside a Git repository. Add the repository's top folder instead."
        );
    }

    /// #976: why a queued chat message was refused reaches the message box as a code it words
    /// in the person's language.
    #[test]
    fn a_refused_chat_message_keeps_its_code() {
        for code in ["CHAT.QUEUE.FULL", "CHAT.QUEUE.PICKED", "CHAT.TEXT.TOO_LONG"] {
            let error = crate::daemon_ops::client_error_for_test(ClientError::Rpc(RpcError {
                code: -32602,
                message: "Refused.".into(),
                data: Some(serde_json::json!({"code": code})),
            }));
            assert_eq!(error.code, code);
        }
    }

    #[test]
    fn slow_requests_get_time_to_finish() {
        use tamma_providers::drivers::agy_updates::{HINT_TIMEOUT, UPDATE_TIMEOUT};
        // Longer than tammad's own limit, so its answer (or its own timeout) arrives.
        assert!(call_timeout("provider.account.agy.update") > UPDATE_TIMEOUT);
        assert!(
            call_timeout("provider.cli.install.direct")
                > tamma_providers::direct_install::DIRECT_INSTALL_TIMEOUT
        );
        use tamma_core::first_start::FIRST_START_TIMEOUT;
        use tamma_providers::detect::{AUTH_PROBE_TIMEOUT, VERSION_PROBE_TIMEOUT};
        // A version check, tried again once on a program's first start.
        let version = VERSION_PROBE_TIMEOUT + FIRST_START_TIMEOUT;
        assert!(call_timeout("provider.account.agy.hint") > version + HINT_TIMEOUT * 2);
        assert!(call_timeout("provider.account.agy.version") > version);
        assert!(call_timeout("provider.detect") > version + AUTH_PROBE_TIMEOUT);
        assert_eq!(
            call_timeout("provider.quota.probe"),
            Duration::from_secs(75)
        );
        assert_eq!(call_timeout("provider.list"), CALL_TIMEOUT);
        // Every caller (the app's own command and `execute_with_client`) waits as long for a
        // chat turn.
        assert_eq!(call_timeout("orc.chat"), CHAT_TURN_TIMEOUT);
        assert_eq!(call_timeout("requirements.route"), CHAT_TURN_TIMEOUT);
    }

    #[test]
    fn frames_have_a_five_byte_header() {
        let f = encode_frame(br#"{"a":1}"#).unwrap();
        assert_eq!(&f[..4], &8u32.to_be_bytes());
        assert_eq!(f[4], KIND_JSON);
        assert_eq!(&f[FRAME_HEADER_LEN..], br#"{"a":1}"#);
        assert!(encode_frame(b"").is_err());
        assert!(encode_frame(&vec![b' '; MAX_FRAME_BYTES]).is_err());
        assert!(encode_frame(&vec![b' '; MAX_FRAME_BYTES - 1]).is_ok());
    }

    #[tokio::test]
    async fn reads_partial_and_coalesced_frames() {
        let mut wire = encode_frame(br#"{"a":1}"#).unwrap();
        wire.extend(encode_frame(br#"{"b":2}"#).unwrap());
        let (mut tx, mut rx) = tokio::io::duplex(3);
        let writer = tokio::spawn(async move {
            for chunk in wire.chunks(2) {
                tx.write_all(chunk).await.unwrap();
            }
        });
        assert_eq!(read_frame(&mut rx).await.unwrap().unwrap(), br#"{"a":1}"#);
        assert_eq!(read_frame(&mut rx).await.unwrap().unwrap(), br#"{"b":2}"#);
        writer.await.unwrap();
        assert!(read_frame(&mut rx).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn rejects_oversized_tiny_and_unknown_kinds_from_the_header() {
        let mut big = &((MAX_FRAME_BYTES + 1) as u32).to_be_bytes()[..];
        assert!(matches!(
            read_frame(&mut big).await,
            Err(ClientError::TooLarge { .. })
        ));
        let tiny = [0u8, 0, 0, 1, 1];
        assert!(matches!(
            read_frame(&mut &tiny[..]).await,
            Err(ClientError::BadLength { len: 1 })
        ));
        let cbor = [0u8, 0, 0, 2, 0x02, 0xa0];
        assert!(matches!(
            read_frame(&mut &cbor[..]).await,
            Err(ClientError::BadKind { kind: 0x02 })
        ));
        let truncated = [0u8, 0, 0, 9, 1, b'{'];
        assert!(matches!(
            read_frame(&mut &truncated[..]).await,
            Err(ClientError::Closed)
        ));
    }

    #[test]
    fn event_type_and_tag_validation_match_the_daemon() {
        assert!(valid_event_type("ORC.MESSAGE.SUBMITTED"));
        assert!(valid_event_type("PROVIDER.QUOTA.RECOVERED"));
        assert!(!valid_event_type("orc.message.submitted"));
        assert!(!valid_event_type("ORC.MESSAGE"));
        assert!(!valid_event_type("ORC..X"));
        assert!(valid_tag("project", "tamma-desktop"));
        assert!(!valid_tag("1project", "x"));
        assert!(!valid_tag("project", ""));
        assert!(!valid_tag("project", "a\nb"));
        assert!(!valid_tag("project", &"x".repeat(257)));
    }

    #[test]
    fn seqs_parse_from_decimal_strings_and_integers() {
        assert_eq!(
            seq_of(Some(&json!("9007199254740993"))),
            Some(9_007_199_254_740_993)
        );
        assert_eq!(seq_of(Some(&json!(42))), Some(42));
        assert_eq!(seq_of(Some(&json!("-1"))), None);
        assert_eq!(seq_of(None), None);
        let ack: HelloAck = serde_json::from_value(json!({
            "protocol": {"major": 1, "minor": 0}, "server": {"name": "tammad", "version": "0.1.0"},
            "encoding": "json", "store_id": "s", "head": "12"
        }))
        .unwrap();
        assert_eq!(ack.head, 12);
        assert_eq!(serde_json::to_value(&ack).unwrap()["head"], "12");
    }

    #[test]
    fn command_ids_are_uuid_v7() {
        let id = new_command_id();
        let parsed = uuid::Uuid::parse_str(&id).unwrap();
        assert_eq!(parsed.get_version_num(), 7);
    }

    #[cfg(unix)]
    #[test]
    fn pid_file_endpoints_must_stay_inside_the_root() {
        let root = Path::new("/srv/tamma");
        assert!(endpoint_is_trusted(
            root,
            Path::new("/srv/tamma/daemon.sock")
        ));
        assert!(!endpoint_is_trusted(root, Path::new("/tmp/evil.sock")));
        assert!(!endpoint_is_trusted(
            root,
            Path::new("/srv/tamma/sub/daemon.sock")
        ));
        assert!(!endpoint_is_trusted(
            root,
            Path::new("relative/daemon.sock")
        ));
    }

    #[cfg(unix)]
    #[test]
    fn discovery_prefers_pid_metadata_and_falls_back_to_the_socket() {
        let root = unique_dir("disc");
        let e = discover_endpoint(&root).unwrap();
        assert_eq!(e.source, EndpointSource::Default);
        assert_eq!(e.path, root.join("daemon.sock"));

        let info = json!({"pid": 4242, "endpoint": root.join("daemon.sock"), "version": "0.1.0"});
        std::fs::write(root.join("daemon.pid"), info.to_string()).unwrap();
        let e = discover_endpoint(&root).unwrap();
        assert_eq!(e.source, EndpointSource::PidFile);
        assert_eq!(e.pid, Some(4242));

        let evil = json!({"pid": 1, "endpoint": "/tmp/elsewhere.sock"});
        std::fs::write(root.join("daemon.pid"), evil.to_string()).unwrap();
        assert!(matches!(
            discover_endpoint(&root),
            Err(ClientError::Endpoint(_))
        ));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn missing_root_after_metadata_read_preserves_only_the_conventional_endpoint() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("gone");
        let endpoint = root.join("daemon.sock");
        let accepted = published_endpoint(
            &root,
            PidInfo {
                pid: 17,
                endpoint: endpoint.clone(),
            },
        )
        .unwrap();
        assert_eq!(
            accepted,
            Endpoint {
                pid: Some(17),
                source: EndpointSource::PidFile,
                path: endpoint
            }
        );
        let other = temp.path().join("other/daemon.sock");
        assert!(matches!(
            published_endpoint(
                &root,
                PidInfo {
                    pid: 17,
                    endpoint: other
                }
            ),
            Err(ClientError::Endpoint(_))
        ));
    }

    #[cfg(windows)]
    #[test]
    fn discovery_uses_only_a_named_tamma_pipe_from_published_metadata() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        assert!(
            matches!(discover_endpoint(root), Err(ClientError::Io(ref e)) if e.kind() == std::io::ErrorKind::NotFound)
        );
        for (name, trusted) in [
            (r"\\.\pipe\tamma-test", true),
            (r"\\.\pipe\tamma-", false),
            (r"\\.\pipe\other", false),
            (r"\\.\pipe\tamma-test\child", false),
        ] {
            std::fs::write(
                root.join("daemon.pid"),
                json!({"pid":17,"endpoint":name}).to_string(),
            )
            .unwrap();
            let resolved = discover_endpoint(root);
            if trusted {
                assert_eq!(
                    resolved.unwrap(),
                    Endpoint {
                        pid: Some(17),
                        source: EndpointSource::PidFile,
                        path: PathBuf::from(name)
                    }
                );
            } else {
                assert!(matches!(resolved, Err(ClientError::Endpoint(_))));
            }
        }
    }

    /// A short, unique directory (Unix socket paths are capped at ~104 bytes).
    #[cfg(unix)]
    pub(crate) fn unique_dir(tag: &str) -> PathBuf {
        let base = PathBuf::from("/tmp");
        let dir = base.join(format!(
            "td-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::now_v7()
                .simple()
                .to_string()
                .get(20..)
                .unwrap_or("x")
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    // -- in-process mock tammad ---------------------------------------------

    /// Minimal mock daemon speaking the real framing over a Unix socket:
    /// enforces hello-first, serves ping/status/replay/submit/subscribe, pushes
    /// an `events.delta` after each submit, and closes on shutdown.
    #[cfg(unix)]
    pub(crate) mod mock {
        use super::super::*;
        use std::sync::atomic::AtomicBool;
        use tokio::net::UnixListener;

        pub struct MockDaemon {
            pub root: PathBuf,
            pub socket: PathBuf,
            pub shutdown_seen: Arc<AtomicBool>,
            pub activity: Arc<std::sync::atomic::AtomicUsize>,
            /// While set, `daemon.activity` and `daemon.shutdown` are never answered.
            pub hang: Arc<AtomicBool>,
        }

        async fn write(w: &mut (impl AsyncWrite + Unpin), v: Value) -> std::io::Result<()> {
            let f = encode_frame(&serde_json::to_vec(&v).unwrap()).unwrap();
            w.write_all(&f).await?;
            w.flush().await
        }

        pub async fn spawn(tag: &str) -> MockDaemon {
            spawn_with(tag, env!("CARGO_PKG_VERSION"), false).await
        }

        pub async fn spawn_version(tag: &str, version: &str) -> MockDaemon {
            spawn_with(tag, version, false).await
        }

        pub async fn spawn_version_without_activity(tag: &str, version: &str) -> MockDaemon {
            spawn_with(tag, version, true).await
        }

        async fn spawn_with(tag: &str, version: &str, no_activity: bool) -> MockDaemon {
            let root = super::unique_dir(tag);
            let socket = root.join("daemon.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let version_s = version.to_owned();
            std::fs::write(
                root.join("daemon.pid"),
                json!({"pid": std::process::id(), "endpoint": socket, "version": version_s,
                       "protocol": {"major": 1, "minor": 0}, "store_id": "store-mock",
                       "started_at": "2026-11-28T00:00:00Z"})
                .to_string(),
            )
            .unwrap();
            let shutdown_seen = Arc::new(AtomicBool::new(false));
            let activity = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let count = activity.clone();
            let flag = shutdown_seen.clone();
            let hang = Arc::new(AtomicBool::new(false));
            let hung = hang.clone();
            tokio::spawn(async move {
                let events: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(vec![json!({
                    "seq": "1", "event_id": "00000000-0000-7000-8000-000000000001",
                    "type": "PROVIDER.QUOTA.RECOVERED", "schema_version": 1,
                    "recorded_at": "2026-11-28T00:00:00Z",
                    "correlation_id": "00000000-0000-7000-8000-000000000002",
                    "payload": {"accountId": "claude-max"}, "tags": []
                })]));
                while let Ok((stream, _)) = listener.accept().await {
                    let events = events.clone();
                    let count = count.clone();
                    let flag = flag.clone();
                    let hung = hung.clone();
                    let ver = version_s.clone();
                    tokio::spawn(async move {
                        let (mut r, mut w) = tokio::io::split(stream);
                        let mut negotiated = false;
                        while let Ok(Some(p)) = read_frame(&mut r).await {
                            let req: Value = serde_json::from_slice(&p).unwrap();
                            let id = req["id"].clone();
                            let method = req["method"].as_str().unwrap_or_default().to_owned();
                            if !negotiated {
                                if method != "daemon.hello" {
                                    let _ = write(&mut w, json!({"jsonrpc":"2.0","id":id,
                                        "error":{"code":-32001,"message":"the first request must be daemon.hello"}})).await;
                                    return;
                                }
                                negotiated = true;
                                let head = events.lock().unwrap().len();
                                let _ = write(&mut w, json!({"jsonrpc":"2.0","id":id,"result":{
                                    "protocol":{"major":1,"minor":0},
                                    "server":{"name":"tammad","version":ver},
                                    "encoding":"json",
                                    "capabilities":{"encodings":["json"],"features":["events.subscribe"],
                                        "max_frame_bytes":MAX_FRAME_BYTES,"replay_window":128},
                                    "store_id":"store-mock","head":head.to_string(),
                                    "user_session_verified": req["params"].get("user_session").is_some()}})).await;
                                continue;
                            }
                            if hung.load(Ordering::SeqCst)
                                && matches!(method.as_str(), "daemon.activity" | "daemon.shutdown")
                            {
                                continue;
                            }
                            if no_activity && method == "daemon.activity" {
                                let _ = write(
                                    &mut w,
                                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"unknown method `daemon.activity`"}}),
                                )
                                .await;
                                continue;
                            }
                            let result = match method.as_str() {
                                "daemon.activity" => json!(count.load(Ordering::SeqCst)),
                                "daemon.ping" => json!({"pong": true}),
                                "daemon.status" => {
                                    let head = events.lock().unwrap().len();
                                    json!({"pid": 1, "instance_id": "current", "version": ver, "head": head.to_string(), "connections": 1})
                                }
                                "daemon.shutdown" => {
                                    flag.store(true, Ordering::SeqCst);
                                    let _ = write(
                                        &mut w,
                                        json!({"jsonrpc":"2.0","id":id,"result":{"draining":true}}),
                                    )
                                    .await;
                                    return;
                                }
                                "events.replay" => {
                                    let after = seq_of(req["params"].get("after_seq")).unwrap_or(0);
                                    let all = events.lock().unwrap().clone();
                                    let page: Vec<Value> = all
                                        .into_iter()
                                        .filter(|e| seq_of(e.get("seq")).unwrap_or(0) > after)
                                        .collect();
                                    let head = events.lock().unwrap().len() as u64;
                                    json!({"events": page, "next_after_seq": head.to_string(), "has_more": false, "head": head.to_string()})
                                }
                                "events.subscribe" => {
                                    let head = events.lock().unwrap().len() as u64;
                                    json!({"subscription_id": 7, "store_id": "store-mock",
                                        "sync": {"mode": "delta", "events": [], "high_water": head.to_string()}})
                                }
                                "command.submit" => {
                                    let stored = {
                                        let mut guard = events.lock().unwrap();
                                        let seq = guard.len() as u64 + 1;
                                        let ev = &req["params"]["events"][0];
                                        let stored = json!({"seq": seq.to_string(),
                                        "event_id": format!("00000000-0000-7000-8000-{seq:012}"),
                                        "type": ev["type"], "schema_version": 1,
                                        "recorded_at": "2026-11-28T00:00:01Z",
                                        "correlation_id": "00000000-0000-7000-8000-000000000009",
                                        "command_id": req["params"]["command_id"],
                                        "payload": ev["payload"], "tags": ev.get("tags").cloned().unwrap_or(json!([]))});
                                        guard.push(stored.clone());
                                        stored
                                    };
                                    let seq = seq_of(stored.get("seq")).unwrap_or(0);
                                    let _ = write(&mut w, json!({"jsonrpc":"2.0","id":id,"result":{
                                        "receipt":{"outcome":{"committed":{"first_seq":seq.to_string(),"last_seq":seq.to_string()}}},"replayed":false}})).await;
                                    let _ = write(&mut w, json!({"jsonrpc":"2.0","method":"events.delta",
                                        "params":{"subscription_id":7,"events":[stored],"high_water":seq.to_string()}})).await;
                                    continue;
                                }
                                "lawh.decisions" => json!({
                                    "decisions": [{
                                        "decisionId": "dc_mock_1",
                                        "pageId": "pg_mock_1",
                                        "projectId": "pj_default",
                                        "key": "acceptance",
                                        "status": "open",
                                        "revision": 1,
                                        "answerSeq": 0,
                                        "threshold": 1,
                                        "votes": {},
                                        "wording": {
                                            "question": "Accept design?",
                                            "context": "",
                                            "options": [
                                                {"id": "accept", "label": "Accept", "detail": "", "cost": "", "recommended": true},
                                                {"id": "reject", "label": "Reject", "detail": "", "cost": "", "recommended": false}
                                            ]
                                        }
                                    }]
                                }),
                                "lawh.decision_answer" => {
                                    let expected =
                                        req["params"]["expected_seq"].as_i64().unwrap_or(-1);
                                    if expected != 0 {
                                        let _ = write(
                                            &mut w,
                                            json!({
                                                "jsonrpc": "2.0",
                                                "id": id,
                                                "error": {
                                                    "code": RPC_CONFLICT,
                                                    "message": "another answer was recorded first",
                                                    "data": {"code": "LAWH.DECISION.SEQ_CONFLICT"}
                                                }
                                            }),
                                        )
                                        .await;
                                        continue;
                                    }
                                    let opt = req["params"]["option_id"]
                                        .as_str()
                                        .unwrap_or("accept")
                                        .to_owned();
                                    json!({
                                        "decisionId": req["params"]["decision_id"],
                                        "pageId": "pg_mock_1",
                                        "projectId": "pj_default",
                                        "key": "acceptance",
                                        "status": "answered",
                                        "revision": req["params"]["revision"],
                                        "answerSeq": 1,
                                        "threshold": 1,
                                        "votes": { opt.clone(): 1 },
                                        "myVote": opt,
                                        "effectiveOption": opt,
                                        "effectiveRevision": req["params"]["revision"],
                                        "answerId": "an_mock_1",
                                        "settled": true
                                    })
                                }
                                other => {
                                    let _ = write(&mut w, json!({"jsonrpc":"2.0","id":id,
                                        "error":{"code":-32601,"message":format!("unknown method `{other}`")}})).await;
                                    continue;
                                }
                            };
                            let _ = write(&mut w, json!({"jsonrpc":"2.0","id":id,"result":result}))
                                .await;
                        }
                    });
                }
            });
            MockDaemon {
                root,
                socket,
                shutdown_seen,
                activity,
                hang,
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn live_round_trip_against_an_in_process_unix_socket() {
        let daemon = mock::spawn("rt").await;
        let endpoint = discover_endpoint(&daemon.root).unwrap();
        assert_eq!(endpoint.source, EndpointSource::PidFile);
        assert_eq!(endpoint.path, daemon.socket);

        let (client, mut notes) = DaemonClient::connect(&endpoint, "0.1.0", Duration::from_secs(2))
            .await
            .unwrap();
        let ack = client.ack().unwrap();
        assert_eq!(ack.server.name, "tammad");
        assert_eq!(ack.store_id, "store-mock");
        assert_eq!(ack.head, 1);

        assert_eq!(client.ping().await.unwrap()["pong"], true);
        assert_eq!(
            client.status().await.unwrap()["version"],
            env!("CARGO_PKG_VERSION")
        );

        let page = client.replay(0, 128).await.unwrap();
        assert_eq!(page.events.len(), 1);
        assert_eq!(page.events[0]["type"], "PROVIDER.QUOTA.RECOVERED");

        let sub = client
            .subscribe(page.head, Some(&ack.store_id))
            .await
            .unwrap();
        assert_eq!(sub["sync"]["mode"], "delta");

        let (command_id, result) = client
            .submit(vec![NewEvent {
                event_type: "ORC.MESSAGE.SUBMITTED".into(),
                payload: json!({"projectId": "p1", "text": "hello"}),
                tags: vec![Tag {
                    key: "project".into(),
                    value: "p1".into(),
                }],
            }])
            .await;
        assert!(result.unwrap()["receipt"].is_object());
        let delta = tokio::time::timeout(Duration::from_secs(2), notes.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(delta.method, "events.delta");
        assert_eq!(delta.params["events"][0]["command_id"], command_id);
        assert_eq!(delta.params["events"][0]["payload"]["text"], "hello");

        // Unknown methods surface as structured RPC errors, not hangs.
        let err = client.call("nope.method", json!({})).await.unwrap_err();
        assert!(matches!(
            err,
            ClientError::Rpc(RpcError { code: -32601, .. })
        ));

        // Confirmed shutdown: the daemon acknowledges, then closes the socket.
        assert!(client.shutdown().await.unwrap());
        tokio::time::timeout(Duration::from_secs(2), client.closed())
            .await
            .unwrap();
        assert!(client.is_closed());
        assert!(daemon.shutdown_seen.load(Ordering::SeqCst));
        assert!(matches!(client.ping().await, Err(ClientError::Closed)));
        let _ = std::fs::remove_dir_all(&daemon.root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn connecting_to_a_missing_socket_fails_fast() {
        let root = unique_dir("missing");
        let endpoint = Endpoint {
            path: root.join("daemon.sock"),
            source: EndpointSource::Default,
            pid: None,
        };
        let err = DaemonClient::connect(&endpoint, "0.1.0", Duration::from_millis(500))
            .await
            .unwrap_err();
        assert!(matches!(err, ClientError::Io(_)));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn null_id_errors_fail_every_outstanding_request() {
        let (client_side, server_side) = tokio::io::duplex(4096);
        let (client, _notes) = DaemonClient::over(client_side);
        let server = tokio::spawn(async move {
            let (mut r, mut w) = tokio::io::split(server_side);
            let _ = read_frame(&mut r).await.unwrap().unwrap();
            let body = json!({"jsonrpc":"2.0","id":null,"error":{"code":-32001,"message":"hello timeout"}});
            w.write_all(&encode_frame(body.to_string().as_bytes()).unwrap())
                .await
                .unwrap();
        });
        let err = client.ping().await.unwrap_err();
        assert!(matches!(
            err,
            ClientError::Rpc(RpcError { code: -32001, .. })
        ));
        server.await.unwrap();
    }
}
