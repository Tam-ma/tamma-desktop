//! Live bridge between the desktop host and a running `tammad`.
//!
//! - On startup the host resolves `TAMMA_HOME` → `daemon.pid` / `daemon.sock`,
//!   dials, and negotiates (`daemon.hello`). Only a successful handshake marks
//!   the desktop as connected.
//! - Once the UI's single listener is registered it calls `daemon_attach`; the
//!   host hydrates through bounded `events.replay` pages, opens one
//!   `events.subscribe`, and forwards every committed event onto the single
//!   multiplexed [`EVENT_CHANNEL`] as `tammad.*` kinds.
//! - Daemon-backed UI commands are narrow and typed: each one builds exactly
//!   one validated DCB event and submits it with a fresh UUIDv7 `command_id`.
//!   There is no generic passthrough.

use crate::daemon_client::{
    self, ClientError, DaemonClient, Endpoint, EndpointSource, NewEvent, Notification, Tag,
};
use crate::ipc::{self, BridgeState, CommandError, EVENT_CHANNEL};
use crate::lifecycle::LifecycleEvent;
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, Runtime, State};
use tokio::sync::{mpsc, Mutex};

/// How long a startup/reconnect attempt may take before we report "not running".
pub const CONNECT_TIMEOUT: Duration = Duration::from_millis(1500);
/// How long to wait for a newly auto-started `tammad` to publish its endpoint and accept `daemon.hello`.
pub const AUTOSPAWN_WAIT: Duration = Duration::from_secs(5);
/// Interval between connect probes while waiting for an auto-started `tammad`.
const AUTOSPAWN_POLL: Duration = Duration::from_millis(150);
/// Upper bound on events hydrated into the UI on attach (older history pages
/// in on demand; the renderer caps its own projections too).
pub const HYDRATE_CAP: u64 = 5_000;

const MAX_TEXT_CHARS: usize = 16_000;
const MAX_PROMPT_CHARS: usize = 4_000;
const MAX_CONFIG_BYTES: usize = 64 * 1024;

// ---------------------------------------------------------------------------
// Wire shapes for the UI
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonInfo {
    pub name: String,
    pub version: String,
    pub protocol: String,
    pub store_id: String,
    #[serde(serialize_with = "daemon_client::ser_seq")]
    pub head: u64,
    pub endpoint_source: EndpointSource,
    pub pid: Option<u32>,
    pub features: Vec<String>,
}

/// `tammad.*` events share the single channel with `shell.*` events.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind")]
pub enum BridgeEvent {
    #[serde(rename = "tammad.connection")]
    Connection {
        state: ConnectionState,
        #[serde(skip_serializing_if = "Option::is_none")]
        daemon: Option<DaemonInfo>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Committed DCB events in seq order. `reset` replaces the UI's live
    /// projection (first hydration page, or after a daemon snapshot).
    #[serde(rename = "tammad.events", rename_all = "camelCase")]
    Events {
        events: Vec<Value>,
        #[serde(serialize_with = "daemon_client::ser_seq")]
        high_water: u64,
        reset: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionState {
    Connected,
    Draining,
    Disconnected,
}

/// Honest command receipt: the UI reflects committed state only from events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Receipt {
    pub command_id: String,
    pub state: ReceiptState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptState {
    Committed,
    Denied,
    /// Sent, but the connection dropped before the daemon answered.
    Unknown,
}

pub fn emit_bridge<R: Runtime>(app: &AppHandle<R>, event: &BridgeEvent) {
    let _ = app.emit(EVENT_CHANNEL, event);
}

fn err(code: &str, message: impl Into<String>) -> CommandError {
    CommandError {
        code: code.to_owned(),
        message: message.into(),
    }
}

// ---------------------------------------------------------------------------
// Link state
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct Inner {
    client: Option<Arc<DaemonClient>>,
    notes: Option<mpsc::Receiver<Notification>>,
    endpoint: Option<Endpoint>,
    endpoint_display: Option<String>,
    last_error: Option<String>,
    exiting: bool,
    child: Option<std::process::Child>,
    owned_instance: Option<String>,
    publication: Option<(PathBuf, Vec<u8>)>,
}

/// Snapshot of the link for `daemon_status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkStatus {
    pub connected: bool,
    pub endpoint: String,
    pub endpoint_present: bool,
    pub reason: Option<String>,
    pub daemon: Option<DaemonInfo>,
}

#[derive(Debug, Default)]
pub struct DaemonLink {
    inner: Mutex<Inner>,
    /// Serializes connection attempts so startup and the first `daemon_status`
    /// share one dial instead of racing two.
    connecting: Mutex<()>,
}

pub(crate) fn user_home() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

/// Locate the bundled `tammad` sidecar (next to the desktop executable) or fall
/// back to `tammad` on `PATH`.
pub(crate) fn find_tammad_binary() -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        "tammad.exe"
    } else {
        "tammad"
    };

    if let Ok(current) = std::env::current_exe() {
        if let Some(dir) = current.parent() {
            let direct = dir.join(exe_name);
            if direct.is_file() {
                return Some(direct);
            }
            // Also check sidecar target-triple naming (e.g. `tammad-x86_64-pc-windows-msvc.exe`).
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if !path.is_file() {
                        continue;
                    }
                    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                        continue;
                    };
                    if name.starts_with("tammad-") && (!cfg!(windows) || name.ends_with(".exe")) {
                        return Some(path);
                    }
                }
            }
        }
    }

    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Spawn `tammad` detached against `root` with null stdio (and no console
/// window on Windows). Authorizes the current desktop executable for native
/// consent automatically.
fn spawn_tammad(root: &std::path::Path) -> Result<std::process::Child, String> {
    let bin = find_tammad_binary().ok_or_else(|| {
        "Tamma's background service program was not found next to the app or on PATH".to_owned()
    })?;
    let _ = std::fs::create_dir_all(root);

    let mut cmd = std::process::Command::new(&bin);
    cmd.arg("run")
        .arg("--desktop-child")
        .arg("--home")
        .arg(root);
    if let Ok(exe) = std::env::current_exe() {
        cmd.arg("--consent-executable").arg(exe);
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }

    cmd.spawn()
        .map_err(|e| format!("failed to start {}: {e}", bin.display()))
}

fn autospawn_allowed() -> bool {
    !cfg!(test) && std::env::var_os("TAMMA_NO_AUTOSPAWN").is_none()
}

fn info_for(client: &DaemonClient, endpoint: Option<&Endpoint>) -> Option<DaemonInfo> {
    let ack = client.ack()?;
    Some(DaemonInfo {
        name: ack.server.name,
        version: ack.server.version,
        protocol: format!("{}.{}", ack.protocol.major, ack.protocol.minor),
        store_id: ack.store_id,
        head: ack.head,
        endpoint_source: endpoint.map_or(EndpointSource::Default, |e| e.source),
        pid: endpoint.and_then(|e| e.pid),
        features: ack.capabilities.features,
    })
}

fn owned_instance(
    root: &std::path::Path,
    status: &Value,
    child: Option<&mut std::process::Child>,
) -> Option<String> {
    let instance = status["instance_id"].as_str()?;
    let marker = root.join("desktop-service");
    if child.is_some_and(|c| {
        Some(u64::from(c.id())) == status["pid"].as_u64() && matches!(c.try_wait(), Ok(None))
    }) {
        if let Err(e) = std::fs::write(marker, instance) {
            eprintln!("Cannot record service ownership: {e}");
        }
        return Some(instance.to_owned());
    }
    (std::fs::read_to_string(marker).ok().as_deref() == Some(instance)).then(|| instance.to_owned())
}

impl DaemonLink {
    pub async fn client(&self) -> Option<Arc<DaemonClient>> {
        let g = self.inner.lock().await;
        g.client.clone().filter(|c| !c.is_closed())
    }

    async fn status(&self) -> LinkStatus {
        let g = self.inner.lock().await;
        let live = g.client.as_ref().filter(|c| !c.is_closed());
        LinkStatus {
            connected: live.is_some(),
            endpoint: g
                .endpoint_display
                .clone()
                .unwrap_or_else(|| "(unresolved)".into()),
            endpoint_present: g.endpoint.as_ref().is_some_and(|e| e.path.exists()),
            reason: if live.is_some() {
                None
            } else {
                g.last_error.clone()
            },
            daemon: live.and_then(|c| info_for(c, g.endpoint.as_ref())),
        }
    }

    /// Try once to discover and dial `tammad` under `root`.
    async fn try_dial_once(
        root: &std::path::Path,
        timeout: Duration,
    ) -> Result<
        (Endpoint, Arc<DaemonClient>, mpsc::Receiver<Notification>),
        (Option<Endpoint>, ClientError),
    > {
        let endpoint = match daemon_client::discover_endpoint(root) {
            Ok(e) => e,
            Err(e) => return Err((None, e)),
        };
        match DaemonClient::connect(&endpoint, env!("CARGO_PKG_VERSION"), timeout).await {
            Ok((client, notes)) => Ok((endpoint, client, notes)),
            Err(e) => Err((Some(endpoint), e)),
        }
    }

    /// Connect if not already connected. When no daemon is listening yet,
    /// auto-starts the bundled `tammad` sidecar (unless disabled in tests or
    /// via `TAMMA_NO_AUTOSPAWN=1`) and waits briefly for it to accept IPC.
    pub async fn ensure_connected<R: Runtime>(self: &Arc<Self>, app: &AppHandle<R>) -> LinkStatus {
        let _attempt = self.connecting.lock().await;
        let exiting = self.inner.lock().await.exiting;
        if exiting || self.client().await.is_some() {
            return self.status().await;
        }
        let home = user_home();
        let env = std::env::var("TAMMA_HOME").ok();
        let Some(root) = ipc::tamma_home(env.as_deref(), home.as_deref()) else {
            let mut g = self.inner.lock().await;
            g.last_error = Some("TAMMA_HOME is not an absolute path".into());
            drop(g);
            return self.status().await;
        };

        let mut attempt = Self::try_dial_once(&root, CONNECT_TIMEOUT).await;
        let mut spawn_err: Option<String> = None;

        let mut g = self.inner.lock().await;
        if let Some(child) = &mut g.child {
            if child.try_wait().ok().flatten().is_some() {
                g.child = None;
            }
        }
        if attempt.is_err() && g.child.is_none() && autospawn_allowed() {
            match spawn_tammad(&root) {
                Ok(child) => {
                    g.child = Some(child);
                    let deadline = tokio::time::Instant::now() + AUTOSPAWN_WAIT;
                    while tokio::time::Instant::now() < deadline {
                        tokio::time::sleep(AUTOSPAWN_POLL).await;
                        attempt = Self::try_dial_once(&root, CONNECT_TIMEOUT).await;
                        if attempt.is_ok() {
                            break;
                        }
                    }
                }
                Err(e) => {
                    spawn_err = Some(e);
                }
            }
        }

        match attempt {
            Ok((endpoint, client, notes)) => {
                g.owned_instance = client
                    .status()
                    .await
                    .ok()
                    .and_then(|status| owned_instance(&root, &status, g.child.as_mut()));
                g.publication = g.owned_instance.as_ref().and_then(|_| {
                    let path = root.join("daemon.pid");
                    std::fs::read(&path).ok().map(|bytes| (path, bytes))
                });
                g.endpoint_display = Some(ipc::redact_home(&endpoint.path, home.as_deref()));
                g.endpoint = Some(endpoint);
                g.client = Some(client.clone());
                g.notes = Some(notes);
                g.last_error = None;
                let info = info_for(&client, g.endpoint.as_ref());
                drop(g);
                self.spawn_watchdog(app.clone(), client);
                emit_bridge(
                    app,
                    &BridgeEvent::Connection {
                        state: ConnectionState::Connected,
                        daemon: info,
                        reason: None,
                    },
                );
            }
            Err((endpoint, e)) => {
                match endpoint {
                    Some(ep) => {
                        g.endpoint_display = Some(ipc::redact_home(&ep.path, home.as_deref()));
                        g.endpoint = Some(ep);
                    }
                    None => {
                        g.endpoint = None;
                        g.endpoint_display = Some(ipc::redact_home(&root, home.as_deref()));
                    }
                }
                let missing = matches!(&e, ClientError::Io(io)
                    if matches!(io.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused));
                g.last_error = Some(match spawn_err {
                    Some(se) => format!("The background service is not running ({se})"),
                    None if missing => "The background service is not running".into(),
                    None => format!("Could not connect to the background service ({e})"),
                });
                drop(g);
            }
        }
        self.status().await
    }

    /// Serialize quit with startup. Only the connection proven to belong to
    /// our child (possibly from an earlier launch) receives shutdown.
    pub async fn quit(&self, confirmed: bool) -> Option<i64> {
        let _attempt = self.connecting.lock().await;
        let mut g = self.inner.lock().await;
        if g.exiting {
            return None;
        }
        let count = Self::stop_for_exit(&mut g, confirmed, false)
            .await
            .unwrap_or(None);
        g.exiting = count.is_none();
        count
    }

    pub(crate) async fn install_when_ready(
        &self,
        confirmed: bool,
        install: impl FnOnce() -> Result<(), ()>,
    ) -> Result<Option<i64>, ()> {
        let _attempt = self.connecting.lock().await;
        let mut g = self.inner.lock().await;
        if g.exiting {
            return Ok(None);
        }
        if let Some(count) = Self::stop_for_exit(&mut g, confirmed, true).await? {
            return Ok(Some(count));
        }
        install()?;
        g.exiting = true;
        Ok(None)
    }

    // An explicit quit can terminate our child at the deadline. Installation
    // needs a clean shutdown and can be retried if the service is still busy.
    async fn stop_for_exit(
        g: &mut Inner,
        confirmed: bool,
        require_clean: bool,
    ) -> Result<Option<i64>, ()> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(16);
        if let (Some(_), Some(client)) = (&g.owned_instance, &g.client) {
            if !confirmed {
                let count = client
                    .call("daemon.activity", json!({}))
                    .await
                    .ok()
                    .and_then(|v| v.as_i64())
                    .unwrap_or(-1);
                if count != 0 {
                    return Ok(Some(count));
                }
            }
            let acknowledged = client.shutdown().await;
            if require_clean && !matches!(acknowledged, Ok(true)) {
                return Err(());
            }
            let closed = tokio::time::timeout_at(deadline, client.closed()).await;
            if require_clean && closed.is_err() {
                return Err(());
            }
        } else if !confirmed
            && g.child
                .as_mut()
                .is_some_and(|c| matches!(c.try_wait(), Ok(None)))
        {
            return Ok(Some(-1));
        }
        if let Some(child) = &mut g.child {
            while child.try_wait().map_err(|_| ())?.is_none() {
                if tokio::time::Instant::now() >= deadline {
                    if require_clean {
                        return Err(());
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                tokio::time::sleep(AUTOSPAWN_POLL).await;
            }
            g.child = None;
        } else if let Some((path, contents)) = &g.publication {
            // Connection shutdown precedes the final store flush. The service
            // unpublishes this exact record only after it has drained.
            while tokio::time::Instant::now() < deadline
                && std::fs::read(path).ok().as_ref() == Some(contents)
            {
                tokio::time::sleep(AUTOSPAWN_POLL).await;
            }
            if require_clean && std::fs::read(path).ok().as_ref() == Some(contents) {
                return Err(());
            }
        }
        Ok(None)
    }

    /// Detect daemon loss (crash, drain-complete, or shutdown) and drive the
    /// lifecycle honestly.
    fn spawn_watchdog<R: Runtime>(self: &Arc<Self>, app: AppHandle<R>, client: Arc<DaemonClient>) {
        let link = self.clone();
        tauri::async_runtime::spawn(async move {
            client.closed().await;
            {
                let mut g = link.inner.lock().await;
                if g.client.as_ref().is_some_and(|c| Arc::ptr_eq(c, &client)) {
                    g.client = None;
                    g.notes = None;
                    g.last_error = Some("The background service closed the connection".into());
                }
            }
            if let Some(state) = app.try_state::<BridgeState>() {
                let _ = state.apply(&app, LifecycleEvent::DaemonLost);
            }
            emit_bridge(
                &app,
                &BridgeEvent::Connection {
                    state: ConnectionState::Disconnected,
                    daemon: None,
                    reason: Some("The background service closed the connection".into()),
                },
            );
        });
    }

    /// Start forwarding the event stream. Called by the UI after its single
    /// `listen()` is registered, so no event can be emitted into the void.
    pub async fn attach<R: Runtime>(&self, app: AppHandle<R>) -> Result<DaemonInfo, CommandError> {
        let mut g = self.inner.lock().await;
        let client = g.client.clone().filter(|c| !c.is_closed()).ok_or_else(|| {
            err(
                "DAEMON.NOT_CONNECTED",
                "Not connected to the background service",
            )
        })?;
        let info = info_for(&client, g.endpoint.as_ref()).ok_or_else(|| {
            err(
                "DAEMON.NOT_CONNECTED",
                "Still connecting to the background service",
            )
        })?;
        let notes = g.notes.take();
        drop(g);
        match notes {
            Some(notes) => {
                tauri::async_runtime::spawn(forward(app, client, notes));
            }
            None => {
                // Already forwarding (e.g. the webview reloaded): re-hydrate so
                // the fresh UI starts from a complete projection.
                tauri::async_runtime::spawn(async move {
                    if let Err(e) = hydrate(&app, &client, None).await {
                        emit_bridge(&app, &disconnected_event(&e));
                    }
                });
            }
        }
        Ok(info)
    }

    /// Submit one validated event and translate the outcome into a receipt.
    pub async fn submit(&self, event: NewEvent) -> Result<Receipt, CommandError> {
        let client = self.client().await.ok_or_else(|| {
            err(
                "DAEMON.NOT_CONNECTED",
                "Not connected to the background service",
            )
        })?;
        let (command_id, result) = client.submit(vec![event]).await;
        Ok(receipt_for(command_id, result))
    }
}

pub fn receipt_for(command_id: String, result: Result<Value, ClientError>) -> Receipt {
    match result {
        Ok(_) => Receipt {
            command_id,
            state: ReceiptState::Committed,
            reason: None,
        },
        Err(e) if e.outcome_unknown() => Receipt {
            command_id,
            state: ReceiptState::Unknown,
            reason: Some(e.to_string()),
        },
        Err(e) => Receipt {
            command_id,
            state: ReceiptState::Denied,
            reason: Some(match e {
                ClientError::Rpc(rpc) => rpc.message,
                other => other.to_string(),
            }),
        },
    }
}

fn disconnected_event(e: &ClientError) -> BridgeEvent {
    BridgeEvent::Connection {
        state: ConnectionState::Disconnected,
        daemon: None,
        reason: Some(e.to_string()),
    }
}

/// Page `(from, head]` through `events.replay`, emitting one UI batch per page.
/// `from = None` hydrates the most recent [`HYDRATE_CAP`] events with `reset`.
/// Returns the cursor (last seq seen).
async fn hydrate<R: Runtime>(
    app: &AppHandle<R>,
    client: &DaemonClient,
    from: Option<u64>,
) -> Result<u64, ClientError> {
    let reset = from.is_none();
    let mut cursor = match from {
        Some(seq) => seq,
        None => {
            let head = client
                .status()
                .await
                .ok()
                .and_then(|s| daemon_client::seq_of(s.get("head")))
                .or_else(|| client.ack().map(|a| a.head))
                .unwrap_or(0);
            head.saturating_sub(HYDRATE_CAP)
        }
    };
    let mut first = true;
    loop {
        let page = client.replay(cursor, daemon_client::REPLAY_WINDOW).await?;
        let advanced = page.next_after_seq > cursor;
        cursor = cursor.max(page.next_after_seq);
        if first || !page.events.is_empty() {
            emit_bridge(
                app,
                &BridgeEvent::Events {
                    events: page.events,
                    high_water: cursor,
                    reset: reset && first,
                },
            );
        }
        first = false;
        if !page.has_more || !advanced {
            return Ok(cursor);
        }
    }
}

/// Hydrate, subscribe once, then forward notifications until the connection ends.
async fn forward<R: Runtime>(
    app: AppHandle<R>,
    client: Arc<DaemonClient>,
    mut notes: mpsc::Receiver<Notification>,
) {
    let store_id = client.ack().map(|a| a.store_id);
    let mut cursor = match hydrate(&app, &client, None).await {
        Ok(c) => c,
        Err(e) => {
            emit_bridge(&app, &disconnected_event(&e));
            return;
        }
    };
    match client.subscribe(cursor, store_id.as_deref()).await {
        Ok(v) => {
            if let Some(sync) = v.get("sync") {
                cursor = apply_sync(&app, &client, sync, cursor).await;
            }
        }
        Err(e) => {
            emit_bridge(&app, &disconnected_event(&e));
            return;
        }
    }
    while let Some(note) = notes.recv().await {
        match note.method.as_str() {
            "events.delta" => {
                let mut sync = note.params.clone();
                if let Some(obj) = sync.as_object_mut() {
                    obj.insert("mode".into(), json!("delta"));
                }
                cursor = apply_sync(&app, &client, &sync, cursor).await;
            }
            "events.snapshot" => {
                // The gap was too large: rebuild the projection from bounded pages.
                cursor = hydrate(&app, &client, None).await.unwrap_or(cursor);
            }
            "events.reset" => {
                let after = daemon_client::seq_of(note.params.get("after_seq")).unwrap_or(cursor);
                cursor = hydrate(&app, &client, Some(after)).await.unwrap_or(cursor);
            }
            "events.error" => {
                let message = note
                    .params
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("subscription failed")
                    .to_owned();
                emit_bridge(
                    &app,
                    &BridgeEvent::Connection {
                        state: ConnectionState::Disconnected,
                        daemon: None,
                        reason: Some(message),
                    },
                );
            }
            _ => {}
        }
    }
}

async fn apply_sync<R: Runtime>(
    app: &AppHandle<R>,
    client: &DaemonClient,
    sync: &Value,
    cursor: u64,
) -> u64 {
    let high_water = daemon_client::seq_of(sync.get("high_water")).unwrap_or(cursor);
    match sync.get("mode").and_then(Value::as_str) {
        Some("delta") => {
            let events: Vec<Value> = sync
                .get("events")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if !events.is_empty() {
                crate::notifications::background_events(app, &events, cursor);
                emit_bridge(
                    app,
                    &BridgeEvent::Events {
                        events,
                        high_water,
                        reset: false,
                    },
                );
            }
            cursor.max(high_water)
        }
        Some("snapshot") => hydrate(app, client, None).await.unwrap_or(cursor),
        _ => cursor,
    }
}

// ---------------------------------------------------------------------------
// Event builders (pure, validated — one DCB event per UI command)
// ---------------------------------------------------------------------------

fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

fn check_id(field: &str, value: &str) -> Result<(), CommandError> {
    if valid_id(value) {
        Ok(())
    } else {
        Err(err(
            "COMMAND.INVALID_ARGUMENT",
            format!("{field} must be 1-128 characters of [A-Za-z0-9._:-]"),
        ))
    }
}

fn check_text(field: &str, value: &str, max: usize) -> Result<String, CommandError> {
    let t = value.trim();
    if t.is_empty() {
        return Err(err("COMMAND.INVALID_ARGUMENT", format!("{field} is empty")));
    }
    if t.chars().count() > max {
        return Err(err(
            "COMMAND.INVALID_ARGUMENT",
            format!("{field} exceeds {max} characters"),
        ));
    }
    Ok(t.to_owned())
}

fn event(event_type: &str, payload: Value, tags: &[(&str, &str)]) -> NewEvent {
    debug_assert!(daemon_client::valid_event_type(event_type));
    NewEvent {
        event_type: event_type.to_owned(),
        payload,
        tags: tags
            .iter()
            .filter(|(k, v)| daemon_client::valid_tag(k, v))
            .map(|(k, v)| Tag {
                key: (*k).to_owned(),
                value: (*v).to_owned(),
            })
            .collect(),
    }
}

pub fn orc_send_event(project_id: &str, text: &str) -> Result<NewEvent, CommandError> {
    check_id("projectId", project_id)?;
    let text = check_text("message", text, MAX_TEXT_CHARS)?;
    Ok(event(
        "ORC.MESSAGE.SUBMITTED",
        json!({"projectId": project_id, "text": text, "role": "user", "author": "you", "surface": "desktop"}),
        &[("project", project_id)],
    ))
}

pub fn steer_event(sub_thread_id: &str, text: &str) -> Result<NewEvent, CommandError> {
    check_id("subThreadId", sub_thread_id)?;
    let text = check_text("steer message", text, MAX_TEXT_CHARS)?;
    let mentions_orc = text.split_whitespace().any(|w| {
        w.trim_end_matches([',', '.', ':', '!', '?'])
            .eq_ignore_ascii_case("@orc")
    });
    Ok(event(
        "SUBTHREAD.STEER.SUBMITTED",
        json!({"subThreadId": sub_thread_id, "text": text, "mentionsOrc": mentions_orc, "surface": "desktop"}),
        &[("subthread", sub_thread_id)],
    ))
}

pub const AUTONOMY_MIN: u8 = 70;
pub const AUTONOMY_MAX: u8 = 100;

/// Surfaces allowed to write the dial: one write path, one audit family (D6-1 / D6-2).
pub const POLICY_SURFACES: [&str; 4] = ["desktop", "status-bar", "welcome", "settings"];

pub fn autonomy_event(value: i64) -> Result<NewEvent, CommandError> {
    autonomy_event_on(value, "desktop")
}

/// `POLICY.AUTONOMY.CHANGED` tagged with the surface that made the change.
pub fn autonomy_event_on(value: i64, surface: &str) -> Result<NewEvent, CommandError> {
    if !POLICY_SURFACES.contains(&surface) {
        return Err(err(
            "COMMAND.INVALID_ARGUMENT",
            "surface must be one of desktop, status-bar, welcome, settings",
        ));
    }
    if !(i64::from(AUTONOMY_MIN)..=i64::from(AUTONOMY_MAX)).contains(&value) {
        return Err(err(
            "COMMAND.INVALID_ARGUMENT",
            format!("autonomy must be an integer within {AUTONOMY_MIN}-{AUTONOMY_MAX}"),
        ));
    }
    Ok(event(
        "POLICY.AUTONOMY.CHANGED",
        json!({"value": value, "surface": surface}),
        &[("policy", "autonomy"), ("surface", surface)],
    ))
}

pub fn completed_event(project_id: &str, completed: bool) -> Result<NewEvent, CommandError> {
    check_id("projectId", project_id)?;
    Ok(event(
        "PROJECT.COMPLETION.FLAGGED",
        json!({"projectId": project_id, "completed": completed}),
        &[("project", project_id)],
    ))
}

pub fn lawh_vote_event(decision_id: &str, option_id: &str) -> Result<NewEvent, CommandError> {
    check_id("decisionId", decision_id)?;
    check_id("optionId", option_id)?;
    Ok(event(
        "LAWH.DECISION.VOTED",
        json!({"decisionId": decision_id, "optionId": option_id, "voter": "you"}),
        &[("decision", decision_id)],
    ))
}

pub fn lawh_lock_event(decision_id: &str, option_id: &str) -> Result<NewEvent, CommandError> {
    check_id("decisionId", decision_id)?;
    check_id("optionId", option_id)?;
    Ok(event(
        "LAWH.DECISION.LOCKED",
        json!({"decisionId": decision_id, "optionId": option_id, "lockedBy": "you"}),
        &[("decision", decision_id)],
    ))
}

/// Config Studio apply. The config is an object (schema-validated in the UI
/// and again by the daemon's resolver); the host bounds its size and shape.
pub fn config_apply_event(config: &Value, summary: &str) -> Result<NewEvent, CommandError> {
    let Some(obj) = config.as_object() else {
        return Err(err(
            "COMMAND.INVALID_ARGUMENT",
            "config must be a JSON object",
        ));
    };
    let size = serde_json::to_vec(config)
        .map(|v| v.len())
        .unwrap_or(usize::MAX);
    if size > MAX_CONFIG_BYTES {
        return Err(err(
            "COMMAND.INVALID_ARGUMENT",
            format!("config exceeds {MAX_CONFIG_BYTES} bytes"),
        ));
    }
    let summary = if summary.trim().is_empty() {
        "Config Studio change".to_owned()
    } else {
        check_text("summary", summary, 200)?
    };
    let mut payload = Map::new();
    payload.insert("config".into(), Value::Object(obj.clone()));
    payload.insert("summary".into(), json!(summary));
    payload.insert("surface".into(), json!("desktop"));
    Ok(event(
        "CONFIG.CHANGE.APPLIED",
        Value::Object(payload),
        &[("config", "studio")],
    ))
}

pub fn config_ask_event(prompt: &str) -> Result<NewEvent, CommandError> {
    let prompt = check_text("prompt", prompt, MAX_PROMPT_CHARS)?;
    Ok(event(
        "CONFIG.ASSIST.REQUESTED",
        json!({"prompt": prompt, "surface": "desktop"}),
        &[("config", "studio")],
    ))
}

pub fn task_focus_event(task_id: &str, project_id: &str) -> Result<NewEvent, CommandError> {
    check_id("taskId", task_id)?;
    check_id("projectId", project_id)?;
    Ok(event(
        "ORC.FOCUS.REQUESTED",
        json!({"taskId": task_id, "projectId": project_id}),
        &[("project", project_id), ("task", task_id)],
    ))
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

pub type Link<'a> = State<'a, Arc<DaemonLink>>;

/// Begin forwarding the event stream onto `tammad:events`.
#[tauri::command]
pub async fn daemon_attach<R: Runtime>(
    app: AppHandle<R>,
    link: Link<'_>,
) -> Result<DaemonInfo, CommandError> {
    link.attach(app).await
}

#[tauri::command]
pub async fn orc_send(
    link: Link<'_>,
    project_id: String,
    text: String,
) -> Result<Receipt, CommandError> {
    link.submit(orc_send_event(&project_id, &text)?).await
}

#[tauri::command]
pub async fn subthread_steer(
    link: Link<'_>,
    sub_thread_id: String,
    text: String,
) -> Result<Receipt, CommandError> {
    link.submit(steer_event(&sub_thread_id, &text)?).await
}

#[tauri::command]
pub async fn set_autonomy(
    link: Link<'_>,
    value: i64,
    surface: Option<String>,
) -> Result<Receipt, CommandError> {
    let surface = surface.as_deref().unwrap_or("desktop");
    link.submit(autonomy_event_on(value, surface)?).await
}

#[tauri::command]
pub async fn set_project_completed(
    link: Link<'_>,
    project_id: String,
    completed: bool,
) -> Result<Receipt, CommandError> {
    link.submit(completed_event(&project_id, completed)?).await
}

#[tauri::command]
pub async fn lawh_vote(
    link: Link<'_>,
    decision_id: String,
    option_id: String,
) -> Result<Receipt, CommandError> {
    link.submit(lawh_vote_event(&decision_id, &option_id)?)
        .await
}

#[tauri::command]
pub async fn lawh_lock(
    link: Link<'_>,
    decision_id: String,
    option_id: String,
) -> Result<Receipt, CommandError> {
    link.submit(lawh_lock_event(&decision_id, &option_id)?)
        .await
}

#[tauri::command]
pub async fn config_apply(
    link: Link<'_>,
    config: Value,
    summary: Option<String>,
) -> Result<Receipt, CommandError> {
    link.submit(config_apply_event(
        &config,
        summary.as_deref().unwrap_or(""),
    )?)
    .await
}

#[tauri::command]
pub async fn config_ask_orc(link: Link<'_>, prompt: String) -> Result<Receipt, CommandError> {
    link.submit(config_ask_event(&prompt)?).await
}

#[tauri::command]
pub async fn task_focus(
    link: Link<'_>,
    task_id: String,
    project_id: String,
) -> Result<Receipt, CommandError> {
    link.submit(task_focus_event(&task_id, &project_id)?).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builders_produce_daemon_valid_events() {
        for e in [
            orc_send_event("tamma-desktop", " hi ").unwrap(),
            steer_event("st-1", "go @orc.").unwrap(),
            autonomy_event(82).unwrap(),
            completed_event("p1", true).unwrap(),
            lawh_vote_event("lawh-14", "opt-a").unwrap(),
            lawh_lock_event("lawh-14", "opt-a").unwrap(),
            config_apply_event(&json!({"preset": "balanced-75"}), "").unwrap(),
            config_ask_event("never assign coding to glm").unwrap(),
            task_focus_event("TAM-66", "tamma-desktop").unwrap(),
        ] {
            assert!(
                daemon_client::valid_event_type(&e.event_type),
                "{}",
                e.event_type
            );
            assert!(e.payload.is_object());
            for t in &e.tags {
                assert!(daemon_client::valid_tag(&t.key, &t.value));
            }
        }
        assert_eq!(orc_send_event("p", " hi ").unwrap().payload["text"], "hi");
        assert_eq!(
            steer_event("st-1", "go @orc.").unwrap().payload["mentionsOrc"],
            true
        );
        assert_eq!(
            steer_event("st-1", "email me@orcs.dev").unwrap().payload["mentionsOrc"],
            false
        );
    }

    #[test]
    fn builders_reject_bad_input_without_echoing_it() {
        assert_eq!(
            orc_send_event("p", "   ").unwrap_err().code,
            "COMMAND.INVALID_ARGUMENT"
        );
        let e = orc_send_event("../../etc/passwd", "x").unwrap_err();
        assert!(!e.message.contains("passwd"));
        assert!(autonomy_event(69).is_err());
        assert!(autonomy_event(101).is_err());
        assert!(autonomy_event(70).is_ok());
        assert!(autonomy_event_on(80, "status-bar").is_ok());
        assert!(autonomy_event_on(80, "mobile-backdoor").is_err());
        assert!(config_apply_event(&json!([1, 2]), "").is_err());
        let huge = json!({"blob": "x".repeat(MAX_CONFIG_BYTES)});
        assert!(config_apply_event(&huge, "").is_err());
        assert!(lawh_vote_event("lawh-1", "opt a").is_err());
        assert!(config_ask_event(&"x".repeat(MAX_PROMPT_CHARS + 1)).is_err());
    }

    #[test]
    fn receipts_are_honest() {
        let ok = receipt_for("c1".into(), Ok(json!({})));
        assert_eq!(ok.state, ReceiptState::Committed);
        let lost = receipt_for("c2".into(), Err(ClientError::Closed));
        assert_eq!(lost.state, ReceiptState::Unknown);
        let denied = receipt_for(
            "c3".into(),
            Err(ClientError::Rpc(daemon_client::RpcError {
                code: daemon_client::RPC_CONFLICT,
                message: "consistency boundary changed".into(),
                data: None,
            })),
        );
        assert_eq!(denied.state, ReceiptState::Denied);
        assert_eq!(
            serde_json::to_value(&denied).unwrap(),
            json!({"commandId": "c3", "state": "denied", "reason": "consistency boundary changed"})
        );
    }

    #[test]
    fn bridge_events_use_namespaced_kinds() {
        let v = serde_json::to_value(BridgeEvent::Events {
            events: vec![json!({"seq": 1})],
            high_water: 1,
            reset: true,
        })
        .unwrap();
        assert_eq!(v["kind"], "tammad.events");
        assert_eq!(v["highWater"], "1");
        assert_eq!(v["reset"], true);
        let v = serde_json::to_value(BridgeEvent::Connection {
            state: ConnectionState::Draining,
            daemon: None,
            reason: None,
        })
        .unwrap();
        assert_eq!(v, json!({"kind": "tammad.connection", "state": "draining"}));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn relaunch_discovers_existing_service_and_only_quits_recorded_instance() {
        use std::sync::atomic::Ordering;
        let service = daemon_client::tests::mock::spawn("relaunch").await;
        for (marker, count, stopped) in [
            ("stale", 2, false),
            ("current", 2, true),
            ("current", 0, true),
        ] {
            service.shutdown_seen.store(false, Ordering::SeqCst);
            service.activity.store(count, Ordering::SeqCst);
            std::fs::write(service.root.join("desktop-service"), marker).unwrap();
            let (_, client, _) = DaemonLink::try_dial_once(&service.root, CONNECT_TIMEOUT)
                .await
                .unwrap();
            let link = DaemonLink::default();
            let status = client.status().await.unwrap();
            let mut state = link.inner.lock().await;
            state.owned_instance = owned_instance(&service.root, &status, None);
            state.client = Some(client);
            drop(state);
            if stopped && count > 0 {
                assert_eq!(link.quit(false).await, Some(2));
                assert!(!service.shutdown_seen.load(Ordering::SeqCst));
                assert_eq!(link.quit(true).await, None);
            } else {
                assert_eq!(link.quit(false).await, None);
            }
            assert_eq!(service.shutdown_seen.load(Ordering::SeqCst), stopped);
        }
        let _ = std::fs::remove_dir_all(service.root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn update_prompts_before_draining_an_owned_service_and_skips_an_external_one() {
        use std::sync::atomic::Ordering;
        let service = daemon_client::tests::mock::spawn("update").await;
        service.activity.store(2, Ordering::SeqCst);
        for (marker, owned) in [("stale", false), ("current", true)] {
            std::fs::write(service.root.join("desktop-service"), marker).unwrap();
            let (_, client, _) = DaemonLink::try_dial_once(&service.root, CONNECT_TIMEOUT)
                .await
                .unwrap();
            let link = DaemonLink::default();
            let mut g = link.inner.lock().await;
            g.owned_instance = owned_instance(&service.root, &client.status().await.unwrap(), None);
            g.client = Some(client);
            drop(g);
            if owned {
                assert_eq!(
                    link.install_when_ready(false, || panic!("installed before confirmation"))
                        .await,
                    Ok(Some(2))
                );
                assert!(!service.shutdown_seen.load(Ordering::SeqCst));
            }
            let mut installed = false;
            link.install_when_ready(owned, || {
                assert_eq!(service.shutdown_seen.load(Ordering::SeqCst), owned);
                installed = true;
                Ok(())
            })
            .await
            .unwrap();
            assert!(installed);
        }
        let _ = std::fs::remove_dir_all(service.root);
    }

    /// End-to-end through the bridge's own submit path: a UI command becomes a
    /// committed DCB event that streams back as a delta.
    #[cfg(unix)]
    #[tokio::test]
    async fn ui_command_round_trips_through_a_live_socket() {
        let daemon = daemon_client::tests::mock::spawn("link").await;
        let (client, mut notes) = DaemonClient::connect(
            &daemon_client::discover_endpoint(&daemon.root).unwrap(),
            "0.1.0",
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        let link = DaemonLink::default();
        link.inner.lock().await.client = Some(client.clone());

        let receipt = link
            .submit(orc_send_event("tamma-desktop", "ship it").unwrap())
            .await
            .unwrap();
        assert_eq!(receipt.state, ReceiptState::Committed);
        let delta = tokio::time::timeout(Duration::from_secs(2), notes.recv())
            .await
            .unwrap()
            .unwrap();
        let ev = &delta.params["events"][0];
        assert_eq!(ev["type"], "ORC.MESSAGE.SUBMITTED");
        assert_eq!(ev["command_id"], receipt.command_id.as_str());
        assert_eq!(ev["payload"]["text"], "ship it");
        assert_eq!(ev["tags"][0]["key"], "project");

        // After the daemon goes away, commands fail with a structured error.
        assert!(client.shutdown().await.unwrap());
        client.closed().await;
        let e = link
            .submit(orc_send_event("tamma-desktop", "late").unwrap())
            .await
            .unwrap_err();
        assert_eq!(e.code, "DAEMON.NOT_CONNECTED");
        let _ = std::fs::remove_dir_all(&daemon.root);
    }

    /// Opt-in smoke test against a REAL running `tammad`:
    /// `TAMMA_DESKTOP_LIVE_HOME=<state root> cargo test -- --ignored real_tammad`
    /// (set `TAMMA_DESKTOP_LIVE_SHUTDOWN=1` to also exercise the confirmed drain).
    #[tokio::test]
    #[ignore = "needs a running tammad; set TAMMA_DESKTOP_LIVE_HOME"]
    async fn real_tammad_smoke() {
        let Some(home) = std::env::var_os("TAMMA_DESKTOP_LIVE_HOME") else {
            return;
        };
        let root = PathBuf::from(home);
        let endpoint = daemon_client::discover_endpoint(&root).expect("endpoint");
        let (client, mut notes) = DaemonClient::connect(&endpoint, "0.1.0", Duration::from_secs(3))
            .await
            .expect("hello");
        let ack = client.ack().unwrap();
        assert_eq!(ack.server.name, "tammad");
        assert_eq!(client.ping().await.unwrap()["pong"], true);
        let head = daemon_client::seq_of(client.status().await.unwrap().get("head")).unwrap();
        let sub = client
            .subscribe(head, Some(&ack.store_id))
            .await
            .expect("subscribe");
        assert!(sub["subscription_id"].as_u64().is_some());
        let link = DaemonLink::default();
        link.inner.lock().await.client = Some(client.clone());
        for e in [
            orc_send_event("tamma-desktop", "smoke from TammaDesktop").unwrap(),
            autonomy_event(80).unwrap(),
            config_apply_event(&json!({"preset": "balanced-75"}), "smoke").unwrap(),
        ] {
            let r = link.submit(e).await.unwrap();
            assert_eq!(r.state, ReceiptState::Committed, "{r:?}");
        }
        let delta = tokio::time::timeout(Duration::from_secs(3), notes.recv())
            .await
            .expect("delta in time")
            .expect("delta");
        assert_eq!(delta.method, "events.delta");
        assert_eq!(delta.params["events"][0]["type"], "ORC.MESSAGE.SUBMITTED");
        let page = client.replay(head, 128).await.unwrap();
        assert!(page.events.len() >= 3);
        if std::env::var_os("TAMMA_DESKTOP_LIVE_SHUTDOWN").is_some() {
            assert!(client.shutdown().await.unwrap());
            tokio::time::timeout(Duration::from_secs(10), client.closed())
                .await
                .expect("daemon closed after drain");
        }
    }
}
