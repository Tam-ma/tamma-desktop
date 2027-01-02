//! Per-connection JSON-RPC router.
//!
//! Each connection runs a reader loop and a single writer task fed by a bounded queue. The first
//! request must be `daemon.hello`; any other method, or a hello with an unsupported major
//! version, gets a structured error and the connection is closed (fail-closed). Frame-level
//! violations (oversized, malformed length, unknown kind) are answered with an error and close
//! the connection, because the byte stream can no longer be trusted to be in sync.
//!
//! Store work runs on blocking threads; responses are written only after the store has
//! committed (commit-before-response). Subscriptions register for commit hints *before* reading
//! their consistent head, then deliver deltas strictly by seq, recovering any missed hints from
//! the store itself.

mod notifications;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tamma_core::command::Boundary;
use tamma_core::protocol::{self, PeerInfo};
use tamma_core::{
    CommandId, ErrorCode, EventFilter, Hello, HelloAck, NewEvent, RequestDigest, Seq, StateRoot,
    MAX_FRAME_BYTES, PROTOCOL_VERSION,
};
use tamma_store::{
    AppendRequest, CommandIdentity, EventQuery, ReceiptOutcome, Store, StoreError, SyncResponse,
};
use tokio::sync::{broadcast, mpsc, Semaphore};
use tokio_util::codec::{FramedRead, FramedWrite};
use tokio_util::sync::CancellationToken;

use super::codec::{Frame, FrameCodec, FrameError, FrameKind};
use super::rpc::{Notification, Request, Response, RpcError};
use super::transport::{BoxStream, Peer};

/// Frames queued per connection before producers wait (bounded memory per slow client).
const OUTBOUND_QUEUE: usize = 64;
/// Concurrent in-flight requests per connection.
const MAX_INFLIGHT: usize = 32;
/// Concurrent subscriptions per connection.
const MAX_SUBSCRIPTIONS: usize = 16;
/// Concurrent terminal attachments per connection.
const MAX_ATTACHMENTS: usize = 16;

/// Features added by this daemon on top of the core protocol set.
const EXTRA_FEATURES: &[&str] = &[
    "worktree",
    "pty",
    "providers",
    "workflows",
    "connectors",
    "threads",
    "config",
    "lawh",
    "saqr",
    "computer_use",
    "telemetry",
    "activity",
    "brain",
    "storage",
];

/// Daemon-wide state shared by every connection.
#[derive(Debug)]
pub struct ServerState {
    pub(crate) decisions: Option<Arc<crate::decisions::DecisionService>>,
    notice_cache: notifications::Cache,
    pub store: Store,
    pub state_root: StateRoot,
    pub started: Instant,
    pub shutdown: CancellationToken,
    /// The readers of the projects' chat queues, waited for when the daemon stops.
    pub(crate) chat_queues: tokio_util::task::TaskTracker,
    /// The kept store flow starts made when remote access opens, waited for when the daemon
    /// stops.
    pub(crate) kept_starts: tokio_util::task::TaskTracker,
    pub connections: AtomicUsize,
    /// Number of currently connected Desktop capability sessions.
    pub desktop_sessions: AtomicUsize,
    pub hello_timeout: Duration,
    /// Git workspace service; `None` when system git was unavailable at start.
    pub workspace: Option<Arc<tamma_git::Workspace>>,
    /// Terminal supervisor (owns every PTY independently of connections).
    pub pty: Arc<tamma_pty::PtySupervisor>,
    /// Extra directories (besides managed worktrees) terminals may start in.
    pub workspace_roots: Vec<std::path::PathBuf>,
    /// Provider accounts, routing and spend guards; `None` if its state failed to open.
    pub providers: Option<Arc<tamma_providers::ProviderHub>>,
    /// Workflows and Chat run on the provider accounts (not on injected ports), so starting
    /// them needs every role's ranking first.
    pub workflows_use_accounts: bool,
    /// Documents, workflows, the resident orchestrator, governance and schedules (Epic D4);
    /// `None` if its state failed to open.
    pub workflows: Option<Arc<tamma_workflows::Workflows>>,
    /// Forge / tracker connectors, branch stacks and publication (Epic D8); `None` if its
    /// state failed to open.
    pub connectors: Option<Arc<tamma_connectors::Connectors>>,
    /// The durable thread tree, local delegation, the layered catalog and the legacy importer
    /// (Epic D9 + D1-3); `None` if its state failed to open.
    pub threads: Option<Arc<tamma_threads::Threads>>,
    /// Native Tamma Lawh: tenants, publications, decisions, comments, agents and gates
    /// (Epic D10); `None` if its state failed to open.
    pub lawh: Option<Arc<tamma_lawh::Lawh>>,
    /// Hosted Lawh transport (seat-authenticated mirror on Tamma's Cloudflare); `None` when no
    /// hosted origin is configured, Lawh failed to open or the Tamma AI client is unavailable.
    pub lawh_hosted: Option<Arc<super::lawh_hosted::HostedSync>>,
    /// Told when a connection this app uses comes back (a sign-in to Tamma AI, hosted Lawh
    /// online again): the flow store is checked at once.
    pub flow_store_connected: Arc<tokio::sync::Notify>,
    /// Dedicated wake signal for the `blocks.v1` caretaker when sign-in or network returns (U3).
    pub blocks_v1_connected: Arc<tokio::sync::Notify>,
    /// Lawh only for people signed in with a Tamma account (`DaemonConfig::lawh_sign_in_required`).
    pub lawh_sign_in_required: bool,
    /// Tamma Saqr secure remote access: pairing, devices, Noise sessions, offline envelopes,
    /// routes and recovery backups (Epic D7), opened on first use.
    pub saqr: Option<Arc<super::SaqrHost>>,
    /// Native runtime (Epic D11): browser profiles, device sessions, governed computer-use
    /// and Xcode; `None` if its state failed to open.
    pub native: Option<Arc<tamma_computer_use::NativeRuntime>>,
    /// Store B, the context store, opened right after store A; `None` only in embedders that
    /// build a `ServerState` without starting a daemon.
    pub context: Option<Arc<tamma_context::ContextHandle>>,
    /// D2-6 self-healing engine shared by the RPCs and the watchdog.
    pub health: Arc<crate::telemetry::HealthEngine>,
    /// Per-start consent-surface attestation for the native runtime (redacted `Debug`).
    pub native_consent: super::ConsentProof,
    /// Canonical path of the consent-surface executable; `None` disables human consent.
    pub native_consent_executable: Option<std::path::PathBuf>,
    /// Per-launch user-session capability secret for governance/policy changes (redacted `Debug`).
    pub user_session_secret: super::UserSessionSecret,
    /// The data folder passed [`tamma_core::unattended::check`] at start and Desktop did not
    /// launch this daemon: Fast-decisions setup may then come from a plain local client.
    pub unattended: bool,
    /// The data folder was of unattended origin at start (`tamma_core::unattended::origin`:
    /// a benchmark kit's marker or seal) and Desktop did not launch this daemon. Read once,
    /// never per request: a seal file written later (even forged) changes nothing.
    pub unattended_origin: bool,
    /// Launched by Tamma Desktop (`--desktop-child`); see `DaemonConfig::desktop_child`.
    pub desktop_child: bool,
    /// Per-daemon registry of live provider/agent/runner child PIDs (isolated per daemon instance).
    pub agent_pids: tamma_core::agent_pids::AgentPidRegistry,
    /// Extra tracked agent PIDs (used in tests alongside `agent_pids`).
    extra_agent_pids: Mutex<std::collections::HashSet<u32>>,
    /// Tamma AI remote workflow Brain client (Wave 14C); `None` if its state failed to open.
    pub brain: Option<Arc<tamma_brain_client::BrainService>>,
    /// The Tamma Desktop GitHub App (connect, repo bindings, updates); `None` without Brain state.
    pub github: Option<Arc<tamma_brain_client::GithubApp>>,
    /// The default-on pre-commit secret check in local projects; `None` in embedders that
    /// don't set it up.
    pub secret_hooks: Option<Arc<super::SecretHooks>>,
    /// Live streaming provider turns (`provider.turn.*`, Wave 13D).
    pub turns: Arc<tamma_providers::turns::ActiveTurnRegistry>,
    /// The MCP servers the person added to Tamma and Tamma's connections to them
    /// (`mcp.servers.*`, `mcp.list_servers`, `mcp.list_tools`, `mcp.call`).
    pub(crate) mcp_servers: Arc<crate::mcp_servers::McpServers>,
    /// Agent secret requests and "save secret to …" (`None` until the daemon starts it).
    pub(crate) secrets: Option<Arc<crate::secrets::SecretRequests>>,
    /// Secret providers (OS keychain, 1Password).
    pub secret_registry: Arc<tamma_secrets::SecretRegistry>,
    /// Startup-verified OS command sandbox (`#316`); `None` on unsupported OSes or failed self-test.
    pub sandbox: Option<Arc<tamma_providers::sandbox::CommandSandbox>>,
    /// Cached per-server-URL `blocks.v1` run loops so every IPC request for the same run shares
    /// ONE per-run lock and ONE session `where`-checked registry ("one run = one loop").
    pub(crate) blocks_v1_loops: Mutex<HashMap<String, Arc<crate::blocks_v1_loop::BlocksV1RunLoop>>>,
    /// What Tamma keeps on this computer and how big each part is (`storage.*`). Rebuilt by
    /// the daemon once the workspace and workflows are open.
    pub(crate) storage: Arc<crate::storage::Storage>,
    instance_id: uuid::Uuid,
    next_subscription: AtomicU64,
    next_connection: AtomicU64,
}

impl ServerState {
    pub fn new(
        store: Store,
        state_root: StateRoot,
        shutdown: CancellationToken,
        hello_timeout: Duration,
    ) -> Self {
        // Answered approvals are journaled under the state root before the answer, so a
        // process kill loses none; the next start writes what the store never took.
        let journal = state_root
            .path()
            .join("journal")
            .join("approval-records.jsonl");
        let turn_archive = state_root.path().join("turn-outputs.sqlite");
        let turns = Arc::new(
            tamma_providers::turns::ActiveTurnRegistry::recording_after_answers(
                super::provider_store_append(store.clone()),
                Some(&journal),
                tamma_providers::turns::store_writer::Retry::default(),
            )
            .with_archive(&turn_archive),
        );
        let agent_pids = tamma_core::agent_pids::AgentPidRegistry::new();
        let mcp_servers = crate::mcp_servers::McpServers::for_state(&store, state_root.path());
        // The environment access floor reads the person's labels from this root.
        tamma_decide::env_floor::set_state_root(state_root.path());
        let mut state = ServerState {
            storage: Arc::default(),
            blocks_v1_loops: Mutex::new(HashMap::new()),
            notice_cache: Default::default(),
            decisions: None,
            store,
            state_root,
            started: Instant::now(),
            shutdown,
            chat_queues: Default::default(),
            kept_starts: Default::default(),
            connections: AtomicUsize::new(0),
            desktop_sessions: AtomicUsize::new(0),
            hello_timeout,
            workspace: None,
            pty: Arc::new(tamma_pty::PtySupervisor::new(
                tamma_pty::SupervisorConfig::default(),
                agent_pids.clone(),
            )),
            workspace_roots: Vec::new(),
            providers: None,
            workflows_use_accounts: true,
            workflows: None,
            connectors: None,
            threads: None,
            lawh: None,
            lawh_hosted: None,
            flow_store_connected: Arc::new(tokio::sync::Notify::new()),
            blocks_v1_connected: Arc::new(tokio::sync::Notify::new()),
            lawh_sign_in_required: false,
            saqr: None,
            native: None,
            context: None,
            native_consent: super::ConsentProof::default(),
            native_consent_executable: None,
            user_session_secret: super::UserSessionSecret::generate(),
            unattended: false,
            unattended_origin: false,
            desktop_child: false,
            agent_pids,
            extra_agent_pids: Mutex::new(std::collections::HashSet::new()),
            brain: None,
            github: None,
            secret_hooks: None,
            mcp_servers,
            turns,
            secrets: None,
            secret_registry: Arc::new(tamma_secrets::SecretRegistry::empty()),
            sandbox: None,
            health: Arc::new(crate::telemetry::HealthEngine::new(
                crate::telemetry::HealthConfig::default(),
            )),
            instance_id: uuid::Uuid::now_v7(),
            next_subscription: AtomicU64::new(1),
            next_connection: AtomicU64::new(1),
        };
        state.storage = crate::storage::Storage::for_state(&state);
        state
    }

    pub(crate) fn extra_agent_pids_snapshot(&self) -> std::collections::HashSet<u32> {
        self.extra_agent_pids
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
}

/// Runs a blocking store operation off the async runtime.
async fn blocking<T, F>(f: F) -> Result<T, RpcError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, StoreError> + Send + 'static,
{
    match tokio::task::spawn_blocking(f).await {
        Ok(result) => result.map_err(store_error),
        Err(_) => Err(RpcError::new(ErrorCode::Internal, "store task failed")),
    }
}

fn store_error(e: StoreError) -> RpcError {
    let message = if e.is_client_facing() {
        e.to_string()
    } else {
        tracing::error!(error = %e, "store failure");
        "internal store error".to_owned()
    };
    RpcError::new(e.code(), message)
}

pub(crate) fn params<T: serde::de::DeserializeOwned>(raw: Option<Value>) -> Result<T, RpcError> {
    let value = match raw {
        None | Some(Value::Null) => json!({}),
        Some(v) => v,
    };
    serde_json::from_value(value)
        .map_err(|e| RpcError::new(ErrorCode::InvalidParams, format!("invalid params: {e}")))
}

/// Serializes a message, refusing anything over the frame ceiling.
fn encode(value: &impl Serialize) -> Result<Bytes, RpcError> {
    // Responses and notifications hold JSON values, strings and integers only.
    let bytes = serde_json::to_vec(value).expect("protocol messages serialize");
    if bytes.len() + 1 > MAX_FRAME_BYTES {
        return Err(RpcError::new(
            ErrorCode::FrameTooLarge,
            "result exceeds the 1 MiB frame ceiling; page with events.replay",
        ));
    }
    Ok(Bytes::from(bytes))
}

/// Outbound side of a connection.
#[derive(Debug, Clone)]
pub(crate) struct Outbox(mpsc::Sender<Bytes>);

impl Outbox {
    pub(crate) async fn respond(&self, id: Value, result: Result<Value, RpcError>) {
        let response = match result {
            Ok(v) => Response::ok(id.clone(), v),
            Err(e) => Response::err(id.clone(), e),
        };
        let bytes = match encode(&response) {
            Ok(b) => b,
            Err(e) => match encode(&Response::err(id, e)) {
                Ok(b) => b,
                Err(_) => return,
            },
        };
        let _ = self.0.send(bytes).await;
    }

    /// Queues a notification without waiting; drops it when the connection is slow or closed.
    pub(crate) fn try_notify(&self, method: &str, params: Value) -> bool {
        match encode(&Notification::new(method, params)) {
            Ok(bytes) => self.0.try_send(bytes).is_ok(),
            Err(_) => false,
        }
    }

    pub(crate) async fn notify(&self, method: &str, params: Value) -> Result<(), RpcError> {
        let bytes = encode(&Notification::new(method, params))?;
        self.0
            .send(bytes)
            .await
            .map_err(|_| RpcError::new(ErrorCode::Internal, "connection closed"))
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SubmitParams {
    command_id: CommandId,
    events: Vec<NewEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    boundary: Option<Boundary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    blob_refs: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct SubscribeParams {
    #[serde(default)]
    after_seq: Seq,
    /// Cursors are only valid against the store that issued them.
    #[serde(default)]
    store_id: Option<String>,
    #[serde(flatten)]
    filter: EventFilter,
}

#[derive(Debug, Deserialize)]
struct UnsubscribeParams {
    subscription_id: u64,
}

#[derive(Debug, Deserialize)]
struct DetachParams {
    attachment_id: u64,
}

/// Mutable per-connection state.
struct Conn {
    state: Arc<ServerState>,
    peer: Peer,
    out: Outbox,
    cancel: CancellationToken,
    inflight: Arc<Semaphore>,
    subscriptions: Arc<Mutex<HashMap<u64, CancellationToken>>>,
    attachments: Arc<Mutex<HashMap<u64, CancellationToken>>>,
    conn_id: u64,
    negotiated: bool,
}

enum Flow {
    Continue,
    Close,
}

/// Serves one accepted connection until EOF, protocol violation or daemon shutdown.
pub async fn serve_connection(state: Arc<ServerState>, stream: BoxStream, mut peer: Peer) {
    state.connections.fetch_add(1, Ordering::SeqCst);
    // Snapshot the consent-surface identity once, while the peer provably holds the
    // connection, instead of re-resolving a possibly reused PID at call time.
    peer.consent_surface = super::native::verify_consent_surface(&state, &peer).await;
    let (read_half, write_half) = tokio::io::split(stream);
    let mut reader = FramedRead::new(read_half, FrameCodec::default());
    let mut writer = FramedWrite::new(write_half, FrameCodec::default());
    let (tx, mut rx) = mpsc::channel::<Bytes>(OUTBOUND_QUEUE);

    let writer_task = tokio::spawn(async move {
        while let Some(bytes) = rx.recv().await {
            if writer.send(Frame::json(bytes)).await.is_err() {
                break;
            }
        }
        let _ = writer.close().await;
    });

    let mut conn = Conn {
        cancel: state.shutdown.child_token(),
        state: state.clone(),
        peer,
        out: Outbox(tx),
        inflight: Arc::new(Semaphore::new(MAX_INFLIGHT)),
        subscriptions: Arc::new(Mutex::new(HashMap::new())),
        attachments: Arc::new(Mutex::new(HashMap::new())),
        conn_id: state.next_connection.fetch_add(1, Ordering::Relaxed),
        negotiated: false,
    };
    let hello_deadline = tokio::time::sleep(state.hello_timeout);
    tokio::pin!(hello_deadline);

    loop {
        let next = tokio::select! {
            _ = conn.cancel.cancelled() => break,
            _ = &mut hello_deadline, if !conn.negotiated => {
                conn.out
                    .respond(Value::Null, Err(RpcError::new(ErrorCode::HelloRequired, "hello timeout")))
                    .await;
                break;
            }
            next = reader.next() => next,
        };
        let frame = match next {
            None => break,
            Some(Ok(frame)) => frame,
            Some(Err(FrameError::Io(e))) => {
                tracing::debug!(error = %e, "connection read failed");
                break;
            }
            Some(Err(e)) => {
                let code = match e {
                    FrameError::TooLarge { .. } => ErrorCode::FrameTooLarge,
                    _ => ErrorCode::MalformedFrame,
                };
                tracing::warn!(error = %e, "rejecting frame");
                conn.out
                    .respond(Value::Null, Err(RpcError::new(code, e.to_string())))
                    .await;
                break;
            }
        };
        if let Flow::Close = conn.handle_frame(frame).await {
            break;
        }
    }

    // Drain: let admitted requests finish (their commits are already durable or in flight),
    // stop subscriptions, then let the writer flush whatever is queued.
    let _ = conn.inflight.acquire_many(MAX_INFLIGHT as u32).await;
    conn.cancel.cancel();
    // Terminals outlive their viewers: only this connection's writer leases are released.
    let pty = state.pty.clone();
    let conn_id = conn.conn_id;
    let _ = tokio::task::spawn_blocking(move || pty.disconnect(conn_id)).await;
    if conn.peer.user_session == super::UserSessionKind::DesktopCapability {
        state.desktop_sessions.fetch_sub(1, Ordering::SeqCst);
    }
    drop(conn);
    let _ = writer_task.await;
    state.connections.fetch_sub(1, Ordering::SeqCst);
}

impl Conn {
    async fn handle_frame(&mut self, frame: Frame) -> Flow {
        if frame.kind != FrameKind::Json {
            self.out
                .respond(
                    Value::Null,
                    Err(RpcError::new(
                        ErrorCode::MalformedFrame,
                        "expected a JSON frame",
                    )),
                )
                .await;
            return Flow::Close;
        }
        let mut request: Request = match serde_json::from_slice(&frame.payload) {
            Ok(r) => r,
            Err(e) => {
                let value: Result<Value, _> = serde_json::from_slice(&frame.payload);
                let (code, msg) = match value {
                    Ok(_) => (ErrorCode::InvalidRequest, format!("invalid request: {e}")),
                    Err(_) => (ErrorCode::ParseError, "parse error".to_owned()),
                };
                self.out
                    .respond(Value::Null, Err(RpcError::new(code, msg)))
                    .await;
                return if self.negotiated {
                    Flow::Continue
                } else {
                    Flow::Close
                };
            }
        };
        if request.jsonrpc != super::rpc::JSONRPC || !request.valid_id() {
            self.out
                .respond(
                    Value::Null,
                    Err(RpcError::new(
                        ErrorCode::InvalidRequest,
                        "expected JSON-RPC 2.0",
                    )),
                )
                .await;
            return if self.negotiated {
                Flow::Continue
            } else {
                Flow::Close
            };
        }
        let Some(id) = request.id.take() else {
            // Client notifications carry no reply; none are defined yet.
            return Flow::Continue;
        };

        if !self.negotiated {
            return self.handle_hello(id, request).await;
        }

        match request.method.as_str() {
            "daemon.hello" => {
                self.out
                    .respond(
                        id,
                        Err(RpcError::new(
                            ErrorCode::InvalidRequest,
                            "already negotiated",
                        )),
                    )
                    .await;
            }
            "daemon.ping" => {
                self.out
                    .respond(
                        id,
                        Ok(json!({"pong": true, "time": tamma_core::now_rfc3339()})),
                    )
                    .await;
            }
            "daemon.shutdown" => {
                tracing::info!(principal = %self.peer.principal.as_str(), "shutdown requested");
                self.out.respond(id, Ok(json!({"draining": true}))).await;
                self.state.shutdown.cancel();
            }
            "events.subscribe" => self.subscribe(id, request.params),
            "events.unsubscribe" => {
                let result = params::<UnsubscribeParams>(request.params).map(|p| {
                    let removed = self
                        .subscriptions
                        .lock()
                        .map(|mut subs| subs.remove(&p.subscription_id))
                        .ok()
                        .flatten();
                    if let Some(token) = &removed {
                        token.cancel();
                    }
                    json!({"removed": removed.is_some()})
                });
                self.out.respond(id, result).await;
            }
            "pty.attach" => {
                if let Err(e) = super::governance::enforce_if_required(
                    &self.state,
                    &self.peer,
                    "pty.attach",
                    request.params.as_ref(),
                )
                .await
                {
                    self.out.respond(id, Err(e)).await;
                } else {
                    self.attach(id, request.params);
                }
            }
            "pty.detach" => {
                if let Err(e) = super::governance::enforce_if_required(
                    &self.state,
                    &self.peer,
                    "pty.detach",
                    request.params.as_ref(),
                )
                .await
                {
                    self.out.respond(id, Err(e)).await;
                } else {
                    let result = params::<DetachParams>(request.params).map(|p| {
                        let removed = self
                            .attachments
                            .lock()
                            .map(|mut a| a.remove(&p.attachment_id))
                            .ok()
                            .flatten();
                        if let Some(token) = &removed {
                            token.cancel();
                        }
                        json!({"detached": removed.is_some()})
                    });
                    self.out.respond(id, result).await;
                }
            }
            m if m == "daemon.activity"
                || m == "daemon.status"
                || m == "events.replay"
                || m == "events.bootstrap"
                || m == "notification.decide"
                || m == "command.submit"
                || m.starts_with("worktree.")
                || m.starts_with("pty.")
                || m.starts_with("decision.key.")
                || m == "decision.jev_calls"
                || m.starts_with("activity.")
                || m.starts_with("provider.")
                || super::blocks_v1::handles(m)
                || super::workflows::handles(m)
                || super::connectors::handles(m)
                || super::threads::handles(m)
                || super::lawh::handles(m)
                || super::saqr::handles(m)
                || super::native::handles(m)
                || super::health::handles(m)
                || super::brain::handles(m)
                || super::secrets::handles(m)
                || super::secret_hooks::handles(m)
                || super::mcp::handles(m)
                || super::storage::handles(m)
                || super::context::handles(m) =>
            {
                let Ok(permit) = self.inflight.clone().try_acquire_owned() else {
                    self.out
                        .respond(
                            id,
                            Err(RpcError::new(
                                ErrorCode::Overloaded,
                                "too many in-flight requests",
                            )),
                        )
                        .await;
                    return Flow::Continue;
                };
                let state = self.state.clone();
                let out = self.out.clone();
                let peer = self.peer.clone();
                let conn_id = self.conn_id;
                tokio::spawn(async move {
                    let result = if request.method == "provider.turn.start" {
                        super::providers::start_turn(&state, out.clone(), request.params).await
                    } else {
                        dispatch(&state, &peer, conn_id, &request.method, request.params).await
                    };
                    out.respond(id, result).await;
                    drop(permit);
                });
            }
            other => {
                self.out
                    .respond(
                        id,
                        Err(RpcError::new(
                            ErrorCode::MethodNotFound,
                            format!("unknown method `{other}`"),
                        )),
                    )
                    .await;
            }
        }
        Flow::Continue
    }

    async fn handle_hello(&mut self, id: Value, request: Request) -> Flow {
        if request.method != "daemon.hello" {
            self.out
                .respond(
                    id,
                    Err(RpcError::new(
                        ErrorCode::HelloRequired,
                        "the first request must be daemon.hello",
                    )
                    .with_data(json!({"supported": PROTOCOL_VERSION}))),
                )
                .await;
            return Flow::Close;
        }
        let hello: Hello = match params(request.params) {
            Ok(h) => h,
            Err(e) => {
                self.out.respond(id, Err(e)).await;
                return Flow::Close;
            }
        };
        let negotiated = match protocol::negotiate(&hello) {
            Ok(n) => n,
            Err(e) => {
                tracing::warn!(client = %hello.client.name, client_protocol = %hello.protocol, "protocol negotiation failed");
                self.out
                    .respond(
                        id,
                        Err(RpcError::new(e.code(), e.to_string())
                            .with_data(json!({"supported": PROTOCOL_VERSION}))),
                    )
                    .await;
                return Flow::Close;
            }
        };
        let store = self.state.store.clone();
        let head = match blocking(move || store.head()).await {
            Ok(h) => h,
            Err(e) => {
                self.out.respond(id, Err(e)).await;
                return Flow::Close;
            }
        };
        self.peer.user_session = super::governance::authenticate_hello(
            &self.state,
            &self.peer,
            hello.user_session.as_ref(),
        )
        .await;
        let user_session_verified =
            self.peer.user_session == super::UserSessionKind::DesktopCapability;
        if user_session_verified {
            self.state.desktop_sessions.fetch_add(1, Ordering::SeqCst);
        }
        let ack = HelloAck {
            protocol: negotiated.version,
            server: PeerInfo {
                name: "tammad".into(),
                version: env!("CARGO_PKG_VERSION").into(),
            },
            encoding: negotiated.encoding,
            capabilities: {
                let mut caps = tamma_core::Capabilities::server();
                caps.features
                    .extend(EXTRA_FEATURES.iter().map(|f| (*f).to_owned()));
                caps
            },
            store_id: self.state.store.store_id().to_owned(),
            head,
            user_session_verified,
        };
        self.negotiated = true;
        tracing::debug!(
            client = %hello.client.name,
            user_session = ?self.peer.user_session,
            "client negotiated"
        );
        self.out
            .respond(
                id,
                Ok(serde_json::to_value(ack).expect("a hello acknowledgement serializes")),
            )
            .await;
        Flow::Continue
    }

    fn attach(&mut self, id: Value, raw: Option<Value>) {
        let out = self.out.clone();
        let parsed = params::<super::terminal::AttachParams>(raw).and_then(|p| {
            let t = self
                .state
                .pty
                .get(&p.terminal_id)
                .map_err(super::terminal::pty_error)?;
            Ok((p, t))
        });
        let (p, terminal) = match parsed {
            Ok(v) => v,
            Err(e) => {
                tokio::spawn(async move { out.respond(id, Err(e)).await });
                return;
            }
        };
        let mut attachments = self
            .attachments
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if attachments.len() >= MAX_ATTACHMENTS {
            drop(attachments);
            tokio::spawn(async move {
                out.respond(
                    id,
                    Err(RpcError::new(ErrorCode::Overloaded, "too many attachments")),
                )
                .await;
            });
            return;
        }
        let attachment_id = self.state.next_subscription.fetch_add(1, Ordering::Relaxed);
        let token = self.cancel.child_token();
        attachments.insert(attachment_id, token.clone());
        drop(attachments);
        let registry = self.attachments.clone();
        tokio::spawn(async move {
            super::terminal::run_attachment(terminal, out, id, attachment_id, p, token).await;
            if let Ok(mut a) = registry.lock() {
                a.remove(&attachment_id);
            }
        });
    }

    fn subscribe(&mut self, id: Value, raw: Option<Value>) {
        let out = self.out.clone();
        let parsed = params::<SubscribeParams>(raw).and_then(|p| {
            p.filter
                .validate()
                .map_err(|e| RpcError::new(e.code(), e.to_string()))?;
            Ok(p)
        });
        let p = match parsed {
            Ok(p) => p,
            Err(e) => {
                tokio::spawn(async move { out.respond(id, Err(e)).await });
                return;
            }
        };
        let mut subs = self
            .subscriptions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if subs.len() >= MAX_SUBSCRIPTIONS {
            drop(subs);
            tokio::spawn(async move {
                out.respond(
                    id,
                    Err(RpcError::new(
                        ErrorCode::Overloaded,
                        "too many subscriptions",
                    )),
                )
                .await;
            });
            return;
        }
        let sub_id = self.state.next_subscription.fetch_add(1, Ordering::Relaxed);
        let token = self.cancel.child_token();
        subs.insert(sub_id, token.clone());
        drop(subs);
        let state = self.state.clone();
        let registry = self.subscriptions.clone();
        tokio::spawn(async move {
            run_subscription(state, out, id, sub_id, p, token).await;
            if let Ok(mut subs) = registry.lock() {
                subs.remove(&sub_id);
            }
        });
    }
}

/// Initial sync + live tail for one subscription.
async fn run_subscription(
    state: Arc<ServerState>,
    out: Outbox,
    id: Value,
    sub_id: u64,
    p: SubscribeParams,
    token: CancellationToken,
) {
    // Register for hints *before* reading the head so no commit can slip between them.
    let mut hints = state.store.subscribe();
    let store = state.store.clone();
    let filter = p.filter.clone();
    let foreign_cursor = p
        .store_id
        .as_deref()
        .is_some_and(|sid| sid != store.store_id());
    // A cursor minted by a different store is meaningless: force a snapshot.
    let after = if foreign_cursor {
        Seq::MAX
    } else {
        p.after_seq
    };
    let initial = {
        let store = store.clone();
        let filter = filter.clone();
        blocking(move || store.sync(&filter, after)).await
    };
    let mut cursor = match initial {
        Ok(mut sync) => {
            sanitize_sync(&mut sync);
            let hw = sync.high_water();
            out.respond(
                id,
                Ok(json!({"subscription_id": sub_id, "store_id": store.store_id(), "sync": sync})),
            )
            .await;
            hw
        }
        Err(e) => {
            out.respond(id, Err(e)).await;
            return;
        }
    };

    loop {
        let hint = tokio::select! {
            _ = token.cancelled() => return,
            hint = hints.recv() => hint,
        };
        match hint {
            Ok(seq) if seq <= cursor => continue,
            Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
            Err(broadcast::error::RecvError::Closed) => return,
        }
        let sync = {
            let store = store.clone();
            let filter = filter.clone();
            blocking(move || store.sync(&filter, cursor)).await
        };
        let sync = match sync {
            Ok(mut s) => {
                sanitize_sync(&mut s);
                s
            }
            Err(e) => {
                let _ = out
                    .notify(
                        "events.error",
                        json!({"subscription_id": sub_id, "error": e}),
                    )
                    .await;
                return;
            }
        };
        let sent = match &sync {
            SyncResponse::Delta { events, high_water } => {
                if events.is_empty() && *high_water <= cursor {
                    Ok(())
                } else {
                    out.notify(
                        "events.delta",
                        json!({"subscription_id": sub_id, "events": events, "high_water": high_water}),
                    )
                    .await
                }
            }
            SyncResponse::Snapshot {
                snapshot,
                high_water,
                reason,
            } => {
                out.notify(
                    "events.snapshot",
                    json!({
                        "subscription_id": sub_id,
                        "snapshot": snapshot,
                        "high_water": high_water,
                        "reason": reason,
                    }),
                )
                .await
            }
        };
        match sent {
            Ok(()) => cursor = sync.high_water(),
            Err(e) if e.kind() == Some(ErrorCode::FrameTooLarge) => {
                // Tell the client to hydrate through bounded pages from its cursor.
                let _ = out
                    .notify(
                        "events.reset",
                        json!({"subscription_id": sub_id, "after_seq": cursor, "reason": "frame_budget"}),
                    )
                    .await;
                cursor = sync.high_water();
            }
            Err(_) => return,
        }
    }
}

/// Request handlers that need the store.
async fn dispatch(
    state: &Arc<ServerState>,
    peer: &Peer,
    conn_id: u64,
    method: &str,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    super::governance::enforce_if_required(state, peer, method, raw.as_ref()).await?;
    super::providers::require_rankings(state, method, raw.as_ref())?;
    let mut raw = raw;
    if super::secrets::accepts_secret_refs(method) {
        super::secrets::resolve_refs(state, peer, &mut raw).await?;
    }
    if super::secrets::handles(method) {
        return super::secrets::dispatch(state, peer, method, raw).await;
    }
    if method.starts_with("worktree.") {
        return super::workspace::dispatch(state, peer.principal.as_str(), method, raw).await;
    }
    if method.starts_with("pty.") {
        return super::terminal::dispatch(state, peer, conn_id, method, raw).await;
    }
    if method.starts_with("decision.key.") || method == "decision.jev_calls" {
        return crate::decisions::dispatch(state, method, raw).await;
    }
    if method.starts_with("activity.") {
        return super::activity::dispatch(state, method, raw).await;
    }
    if super::context::handles(method) {
        return super::context::dispatch(state, method, raw).await;
    }
    if method.starts_with("provider.") {
        return super::providers::dispatch(state, peer.principal.as_str(), method, raw).await;
    }
    if super::environments::handles(method) {
        return super::environments::dispatch(state, method, raw).await;
    }
    if method == super::run_timing::METHOD {
        return super::run_timing::dispatch(state, raw).await;
    }
    if super::blocks_v1::handles(method) {
        return super::blocks_v1::dispatch(state, method, raw).await;
    }
    if super::workflows::handles(method) {
        return super::workflows::dispatch(state, peer, method, raw).await;
    }
    if super::connectors::handles(method) {
        return super::connectors::dispatch(state, peer, method, raw).await;
    }
    if super::threads::handles(method) {
        return super::threads::dispatch(state, peer, method, raw).await;
    }
    if super::lawh::handles(method) {
        return super::lawh::dispatch(state, peer, method, raw).await;
    }
    if super::health::handles(method) {
        return super::health::dispatch(state, method, raw).await;
    }
    if super::native::handles(method) {
        return super::native::dispatch(state, peer, method, raw).await;
    }
    if super::saqr::handles(method) {
        return super::saqr::dispatch(state, method, raw).await;
    }
    if super::brain::handles(method) {
        return super::brain::dispatch(state, peer, method, raw).await;
    }
    if super::secret_hooks::handles(method) {
        return super::secret_hooks::dispatch(state, method, raw).await;
    }
    if super::mcp::handles(method) {
        return super::mcp::dispatch(state, peer, method, raw).await;
    }
    if let Some(m) = super::storage::method(method) {
        return super::storage::dispatch(state, peer, m, raw).await;
    }
    match method {
        "daemon.activity" => {
            let state = state.clone();
            tokio::task::spawn_blocking(move || {
                let threads = state
                    .threads
                    .as_ref()
                    .map(|s| s.running_attempts())
                    .transpose()
                    .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?
                    .unwrap_or(0);
                let workflows = state
                    .workflows
                    .as_ref()
                    .map(|s| s.running_workflow_count())
                    .transpose()
                    .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?
                    .unwrap_or(0);
                Ok(json!(threads + workflows))
            })
            .await
            .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?
        }
        "daemon.status" => {
            let store = state.store.clone();
            let diag = blocking(move || store.diagnostics()).await?;
            Ok(json!({
                "pid": std::process::id(),
                "instance_id": state.instance_id,
                "version": env!("CARGO_PKG_VERSION"),
                "build": crate::BUILD_ID,
                "protocol": PROTOCOL_VERSION,
                "store_id": diag.store_id,
                "head": diag.head,
                "uptime_ms": u64::try_from(state.started.elapsed().as_millis()).unwrap_or(u64::MAX),
                "connections": state.connections.load(Ordering::SeqCst),
                // Who launched this service and whether a Desktop that holds its user session
                // is connected right now: Tamma Desktop replaces its own service when nobody is.
                "desktop_child": state.desktop_child,
                "desktop_sessions": state.desktop_sessions.load(Ordering::SeqCst),
                // Whether the app that launched it is still running (`null`: not watched).
                "parent_alive": crate::parent_watch::parent_alive(),
                "state_root": state.state_root.path(),
                "sandbox_verified": state.sandbox.is_some(),
                "sandbox_backend": state.sandbox.as_ref().map(|s| s.kind().code()),
                "store": diag,
            }))
        }
        "notification.decide" => notifications::dispatch(state, raw).await,
        "events.bootstrap" => {
            let store = state.store.clone();
            let snap = blocking(move || store.bootstrap_snapshot()).await?;
            Ok(serde_json::to_value(snap).expect("bootstrap snapshot serializes"))
        }
        "events.replay" => {
            let query: EventQuery = params(raw)?;
            let store = state.store.clone();
            let mut page = blocking(move || store.read_page(&query)).await?;
            strip_legacy_proposals(&mut page.events);
            Ok(serde_json::to_value(page).expect("an event page serializes"))
        }
        "command.submit" => submit(state, peer, raw).await,
        other => Err(RpcError::new(
            ErrorCode::MethodNotFound,
            format!("unknown method `{other}`"),
        )),
    }
}

/// Strips any legacy embedded `proposal` object (folder paths, proposed commands, free text)
/// from persisted `ORC.TOOL.*` event rows before returning them over IPC, preserving event ids,
/// sequence numbers, and closed-code fields.
fn strip_legacy_proposals(events: &mut [tamma_core::StoredEvent]) {
    for ev in events {
        if ev.event_type.as_str().starts_with("ORC.TOOL.") {
            if let Some(obj) = ev.payload.as_object_mut() {
                obj.remove("proposal");
            }
        }
    }
}

fn sanitize_sync(sync: &mut SyncResponse) {
    if let SyncResponse::Delta { events, .. } = sync {
        strip_legacy_proposals(events);
    }
}

/// The event aggregate only the daemon writes (`TAMMA_AI.RUN.ENGINE`).
const RESERVED_TAMMA_AI_AGGREGATE: &str = "TAMMA_AI";

async fn submit(
    state: &Arc<ServerState>,
    peer: &Peer,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    let p: SubmitParams = params(raw)?;
    // `TAMMA_AI.*` events are the daemon's own record of Tamma AI runs (which engine a run
    // used): a client can't write one.
    if let Some(e) = p
        .events
        .iter()
        .find(|e| e.event_type.aggregate() == RESERVED_TAMMA_AI_AGGREGATE)
    {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            format!(
                "`{}` events are recorded by the daemon only",
                e.event_type.as_str()
            ),
        ));
    }
    // Digest the *normalized* params (defaults filled, keys canonicalized) so equivalent
    // retries match and any semantic change is detected as ID reuse.
    let normalized = serde_json::to_value(&p).expect("submit params arrived as JSON");
    let digest = RequestDigest::compute("command.submit", &normalized);
    let command_id = p.command_id;
    let request = AppendRequest {
        command: Some(CommandIdentity {
            principal: peer.principal.clone(),
            command_id,
            digest,
        }),
        boundary: p.boundary,
        events: p.events,
        blob_refs: p.blob_refs,
    };
    let store = state.store.clone();
    let outcome = blocking(move || store.append(request)).await?;
    let receipt = serde_json::to_value(&outcome.receipt).expect("a store receipt serializes");
    match outcome.receipt.outcome {
        ReceiptOutcome::Committed { .. } => {
            Ok(json!({"receipt": receipt, "replayed": outcome.replayed}))
        }
        ReceiptOutcome::Conflict { .. } => Err(RpcError::new(
            ErrorCode::Conflict,
            "consistency boundary changed; refresh and retry with a new command_id",
        )
        .with_data(json!({"receipt": receipt, "replayed": outcome.replayed}))),
    }
}

#[cfg(test)]
#[path = "router/tests/connection.rs"]
mod connection_tests;
