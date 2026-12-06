//! `pty.*` JSON-RPC methods (D2-4).
//!
//! Terminals belong to the daemon's [`PtySupervisor`], never to a connection: a connection only
//! holds attachments (output viewers) and, at most, the writer lease. When a connection closes
//! its attachments stop and its leases are released; shells keep running.
//!
//! Output is streamed as `pty.output` notifications carrying an [`OutputPage`] (base64 bytes,
//! epoch, exact offsets, reset/decoder metadata). The forwarder re-reads the ring by cursor
//! after every head signal, so a slow client is throttled by the bounded outbox and, if it falls
//! out of the ring, receives an explicit reset rather than silently missing bytes.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};
use tamma_core::ErrorCode;
use tamma_pty::{b64, Cursor, PtyError, SpawnRequest, TermSize, Terminal, TerminalEvent};
use tamma_saqr::pty_guard::PtyOp;
use tokio_util::sync::CancellationToken;

use super::router::{params, Outbox, ServerState};
use super::rpc::RpcError;
use super::transport::Peer;
use super::workspace::{git_error, record};

/// Raw bytes per output page (base64 keeps it well under the 1 MiB frame ceiling).
const DEFAULT_PAGE_BYTES: usize = 256 * 1024;
const MAX_PAGE_BYTES: usize = 512 * 1024;
const MAX_LEASE_TTL: Duration = Duration::from_secs(3600);
const HANDOFF_LEASE_TTL: Duration = Duration::from_secs(30);

pub(crate) fn pty_error(e: PtyError) -> RpcError {
    let err = RpcError::new(e.code(), e.to_string());
    match e.data() {
        Some(data) => err.with_data(data),
        None => err,
    }
}

async fn blocking<T, F>(f: F) -> Result<T, RpcError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, RpcError> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .unwrap_or_else(|_| Err(RpcError::new(ErrorCode::Internal, "terminal task failed")))
}

/// Lease grants and output pages hold only IDs, numbers and strings, so they serialize.
fn to_value<T: serde::Serialize>(v: &T) -> Result<Value, RpcError> {
    Ok(serde_json::to_value(v).expect("terminal results serialize"))
}

/// Forwards supervisor lifecycle events into the event store as bounded `TERMINAL.*` events.
pub(crate) fn event_sink(store: tamma_store::Store) -> tamma_pty::EventSink {
    Arc::new(move |event: TerminalEvent| {
        let (ty, payload, terminal_id, workflow_id) = match &event {
            TerminalEvent::Spawned { info } => (
                "TERMINAL.SPAWN.SUCCEEDED",
                json!({
                    "terminal_id": info.terminal_id, "epoch": info.epoch, "pid": info.pid,
                    "cwd": info.cwd, "program": info.program, "worktree_id": info.worktree_id,
                    "session_generation": info.session_generation.to_string(),
                }),
                Some(info.terminal_id.clone()),
                info.workflow_id.clone(),
            ),
            TerminalEvent::SpawnFailed { workflow_id, error } => (
                "TERMINAL.SPAWN.FAILED",
                json!({"error": error}),
                None,
                workflow_id.clone(),
            ),
            TerminalEvent::Exited {
                terminal_id,
                workflow_id,
                exit,
            } => (
                "TERMINAL.EXIT.RECORDED",
                json!({"terminal_id": terminal_id, "exit": exit}),
                Some(terminal_id.clone()),
                workflow_id.clone(),
            ),
            TerminalEvent::LeaseChanged {
                terminal_id,
                workflow_id,
                fence,
                holder,
                reason,
            } => (
                "TERMINAL.LEASE.CHANGED",
                json!({"terminal_id": terminal_id, "fence": fence, "holder": holder, "reason": reason}),
                Some(terminal_id.clone()),
                workflow_id.clone(),
            ),
        };
        // Every caller is a PTY thread or a blocking task, never an async worker.
        let t = terminal_id.unwrap_or_default();
        let w = workflow_id.unwrap_or_default();
        record(
            &store,
            ty,
            payload,
            &[("terminalId", &t), ("workflowId", &w)],
        );
    })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SpawnParams {
    #[serde(default)]
    worktree_id: Option<String>,
    #[serde(default)]
    cwd: Option<PathBuf>,
    #[serde(default)]
    argv: Option<Vec<String>>,
    #[serde(default)]
    env: Vec<(String, String)>,
    #[serde(default)]
    rows: Option<u16>,
    #[serde(default)]
    cols: Option<u16>,
    #[serde(default)]
    workflow_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TerminalParams {
    terminal_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AttachParams {
    pub terminal_id: String,
    #[serde(default)]
    pub cursor: Option<Cursor>,
    #[serde(default)]
    pub max_bytes: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteParams {
    terminal_id: String,
    fence: u64,
    frame: u64,
    /// Base64 bytes (preferred; arbitrary input including control bytes).
    #[serde(default)]
    data_b64: Option<String>,
    /// UTF-8 text convenience form.
    #[serde(default)]
    data: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResizeParams {
    terminal_id: String,
    fence: u64,
    frame: u64,
    rows: u16,
    cols: u16,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LeaseParams {
    terminal_id: String,
    #[serde(default)]
    ttl_ms: Option<u64>,
    #[serde(default)]
    takeover: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum HandoffAction {
    Acquire,
    Release,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct HandoffLeaseParams {
    terminal_id: String,
    action: HandoffAction,
}

/// Resolves and validates the working directory of a new terminal.
fn resolve_cwd(state: &ServerState, p: &SpawnParams) -> Result<PathBuf, RpcError> {
    let ws = state.workspace.as_ref();
    let mut roots: Vec<PathBuf> = Vec::new();
    let default = match (&p.worktree_id, ws) {
        (Some(id), Some(ws)) => {
            let path = ws.active_path(id).map_err(git_error)?;
            roots.push(path.clone());
            Some(path)
        }
        (Some(_), None) => {
            return Err(RpcError::new(
                ErrorCode::Internal,
                "Git workspaces are unavailable",
            ))
        }
        (None, _) => {
            roots.extend(state.workspace_roots.iter().cloned());
            if let Some(ws) = ws {
                roots.extend(
                    ws.list(None)
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|w| w.ownership_state == tamma_git::Ownership::Active)
                        .map(|w| w.worktree_path),
                );
            }
            None
        }
    };
    let cwd = p
        .cwd
        .clone()
        .or(default)
        .ok_or_else(|| RpcError::new(ErrorCode::InvalidParams, "pass worktree_id or cwd"))?;
    tamma_pty::validate_cwd(&cwd, &roots).map_err(pty_error)
}

pub(crate) async fn dispatch(
    state: &Arc<ServerState>,
    peer: &Peer,
    conn_id: u64,
    method: &str,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    let sup = state.pty.clone();
    // D7-6: remote device principals never reach a PTY (no spawn, attach, input or lease);
    // local Desktop / CLI peers keep the D2 lease semantics.
    let op = match method {
        "pty.lease.acquire" | "pty.lease.handoff" => PtyOp::AcquireLease,
        "pty.attach" => PtyOp::Attach,
        _ => PtyOp::Write,
    };
    super::saqr::authorize_pty(peer.principal.as_str(), op)?;
    match method {
        "pty.spawn" => {
            let p: SpawnParams = params(raw)?;
            let user_opened = peer.user_session == super::UserSessionKind::DesktopCapability;
            let state = state.clone();
            blocking(move || {
                let cwd = resolve_cwd(&state, &p)?;
                let size = match (p.rows, p.cols) {
                    (None, None) => None,
                    (r, c) => Some(TermSize {
                        rows: r.unwrap_or(24),
                        cols: c.unwrap_or(80),
                    }),
                };
                let workflow_id = p.workflow_id.clone().or_else(|| {
                    let id = p.worktree_id.as_ref()?;
                    state
                        .workspace
                        .as_ref()?
                        .get(id)
                        .ok()
                        .map(|w| w.workflow_id)
                });
                let mut env = p.env;
                // Terminals in a managed worktree get its path and port block.
                if let Some(wt) = state
                    .workspace
                    .as_ref()
                    .and_then(|ws| ws.worktree_containing(&cwd))
                {
                    env.retain(|(k, _)| {
                        !matches!(k.as_str(), "TAMMA_WORKTREE_PATH" | "TAMMA_PORT_BASE")
                    });
                    env.push((
                        "TAMMA_WORKTREE_PATH".into(),
                        wt.worktree_path.to_string_lossy().into_owned(),
                    ));
                    env.push((
                        "TAMMA_PORT_BASE".into(),
                        tamma_git::port_base(&wt.worktree_id).to_string(),
                    ));
                }
                let t = sup
                    .spawn(
                        cwd,
                        SpawnRequest {
                            argv: p.argv,
                            env,
                            size,
                            workflow_id,
                            worktree_id: p.worktree_id,
                            user_opened,
                        },
                    )
                    .map_err(pty_error)?;
                Ok(json!({"terminal": t.info()}))
            })
            .await
        }
        "pty.list" => Ok(json!({"terminals": sup.list()})),
        "pty.read" => {
            let p: AttachParams = params(raw)?;
            let t = sup.get(&p.terminal_id).map_err(pty_error)?;
            let max = p
                .max_bytes
                .unwrap_or(DEFAULT_PAGE_BYTES)
                .clamp(1, MAX_PAGE_BYTES);
            to_value(&t.read(p.cursor.as_ref(), max))
        }
        "pty.write" => {
            let p: WriteParams = params(raw)?;
            let bytes = match (p.data_b64, p.data) {
                (Some(b), None) => b64::decode(&b).map_err(|e| {
                    RpcError::new(ErrorCode::InvalidParams, format!("data_b64: {e}"))
                })?,
                (None, Some(s)) => s.into_bytes(),
                _ => {
                    return Err(RpcError::new(
                        ErrorCode::InvalidParams,
                        "pass exactly one of data_b64 or data",
                    ))
                }
            };
            let t = sup.get(&p.terminal_id).map_err(pty_error)?;
            let n = blocking(move || {
                t.write(conn_id, p.fence, p.frame, &bytes)
                    .map_err(pty_error)
            })
            .await?;
            Ok(json!({"accepted": n, "frame": p.frame}))
        }
        "pty.resize" => {
            let p: ResizeParams = params(raw)?;
            let t = sup.get(&p.terminal_id).map_err(pty_error)?;
            let size = TermSize {
                rows: p.rows,
                cols: p.cols,
            };
            blocking(move || t.resize(conn_id, p.fence, p.frame, size).map_err(pty_error)).await?;
            Ok(json!({"rows": p.rows, "cols": p.cols, "frame": p.frame}))
        }
        "pty.lease.acquire" => {
            let p: LeaseParams = params(raw)?;
            let ttl = p
                .ttl_ms
                .map(Duration::from_millis)
                .unwrap_or(sup.config().default_lease_ttl)
                .clamp(Duration::from_millis(50), MAX_LEASE_TTL);
            let t = sup.get(&p.terminal_id).map_err(pty_error)?;
            let principal = peer.principal.as_str().to_owned();
            let grant = blocking(move || {
                t.acquire_lease(conn_id, &principal, ttl, p.takeover)
                    .map_err(pty_error)
            })
            .await?;
            to_value(&grant)
        }
        "pty.lease.release" => {
            let p: TerminalParams = params(raw)?;
            let t = sup.get(&p.terminal_id).map_err(pty_error)?;
            let released =
                blocking(move || Ok(t.release_lease(conn_id, "released by holder"))).await?;
            Ok(json!({"released": released}))
        }
        "pty.lease.handoff" => {
            let p: HandoffLeaseParams = params(raw)?;
            let t = sup.get(&p.terminal_id).map_err(pty_error)?;
            if t.workflow_id().is_none() {
                return Err(RpcError::new(
                    ErrorCode::InvalidRequest,
                    "terminal handoff requires a workflow terminal",
                ));
            }
            let principal = peer.principal.as_str().to_owned();
            blocking(move || match p.action {
                HandoffAction::Acquire => {
                    let grant = t
                        .acquire_lease(conn_id, &principal, HANDOFF_LEASE_TTL, false)
                        .map_err(pty_error)?;
                    to_value(&grant)
                }
                HandoffAction::Release => Ok(json!({
                    "released": t.release_lease(conn_id, "released by holder"),
                })),
            })
            .await
        }
        "pty.kill" => {
            let p: TerminalParams = params(raw)?;
            let exit = blocking(move || sup.kill(&p.terminal_id).map_err(pty_error)).await?;
            Ok(json!({"exit": exit}))
        }
        "pty.remove" => {
            let p: TerminalParams = params(raw)?;
            sup.remove(&p.terminal_id).map_err(pty_error)?;
            Ok(json!({"removed": true}))
        }
        other => Err(RpcError::new(
            ErrorCode::MethodNotFound,
            format!("unknown method `{other}`"),
        )),
    }
}

/// Streams a terminal's output to one attachment until detach, disconnect or terminal exit.
pub(crate) async fn run_attachment(
    terminal: Arc<Terminal>,
    out: Outbox,
    id: Value,
    attachment_id: u64,
    p: AttachParams,
    token: CancellationToken,
) {
    let max = p
        .max_bytes
        .unwrap_or(DEFAULT_PAGE_BYTES)
        .clamp(1, MAX_PAGE_BYTES);
    // Subscribe before the first read so no head change can slip between them.
    let mut head = terminal.subscribe();
    out.respond(
        id,
        Ok(json!({"attachment_id": attachment_id, "terminal": terminal.info()})),
    )
    .await;
    let mut cursor = p.cursor;
    loop {
        // Drain everything retained after the cursor, page by page.
        loop {
            let page = terminal.read(cursor.as_ref(), max);
            let progressed = !page.data.is_empty() || page.reset.is_some() || cursor.is_none();
            cursor = Some(Cursor {
                epoch: page.epoch.clone(),
                offset: page.next,
            });
            if progressed {
                let params = json!({"attachment_id": attachment_id, "page": page});
                if out.notify("pty.output", params).await.is_err() {
                    return;
                }
            }
            if !page.more {
                break;
            }
        }
        if terminal.output_closed() {
            let _ = out
                .notify(
                    "pty.exit",
                    json!({
                        "attachment_id": attachment_id,
                        "terminal_id": terminal.id(),
                        "exit": terminal.exit(),
                        "cursor": cursor,
                    }),
                )
                .await;
            return;
        }
        tokio::select! {
            _ = token.cancelled() => return,
            changed = head.changed() => {
                if changed.is_err() {
                    return;
                }
            }
        }
    }
}
