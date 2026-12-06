//! Epic D11 JSON-RPC methods: `browser.*`, `device.session.*`, `computer_use.*` and `xcode.*`.
//!
//! The daemon is a thin host around the standalone [`tamma_computer_use::NativeRuntime`]. Its
//! audit sink appends each broker event to the DCB store **synchronously**: admission events
//! must be durable before a broker touches a backend, so a store failure refuses the effect.
//! Device sessions use `device.session.*` because `device.*` names Saqr's paired devices.
//!
//! `computer_use.replay` folds recorded `COMPUTER_USE.*` history read-only (it never reaches a
//! desktop adapter, so replay can never inject input), and startup reconciliation flags any
//! action admitted without an outcome as `COMPUTER_USE.EFFECT.UNCERTAIN`, blocking new GUI
//! control until a person reconciles it.

use std::sync::Arc;

use serde_json::{json, Value};
use tamma_computer_use::computer::HistoryEvent;
use tamma_computer_use::{AuditEvent, AuditSink, CallContext, CuError, ErrorKind, NativeRuntime};
use tamma_core::{ErrorCode, EventFilter, EventType, NewEvent, Seq};
use tamma_store::{AppendRequest, EventQuery, Store};

use super::router::ServerState;
use super::rpc::RpcError;
use super::transport::Peer;

/// Param carrying the consent surface's attestation; stripped before the runtime sees params.
pub const ATTESTATION_PARAM: &str = "consent_attestation";
/// File (under the native state root, `0600`) that holds the per-start attestation value.
pub const ATTESTATION_FILE: &str = "consent.attest";

/// Per-start proof that a call comes from the human consent surface (the Desktop UI).
///
/// Ordinary local peers are **agents**: they get `CallContext::agent` and cannot assert human
/// approval. A call is human-attested only when it presents the value minted at daemon start
/// into an owner-only file **and** the peer process (from kernel-reported credentials) runs
/// the configured consent-surface executable. The value is never logged and `Debug` is
/// redacted.
#[derive(Clone, Default)]
pub struct ConsentProof(Option<Arc<str>>);

impl std::fmt::Debug for ConsentProof {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() {
            "ConsentProof(minted)"
        } else {
            "ConsentProof(none)"
        })
    }
}

impl ConsentProof {
    /// Mints a fresh value (two v4 UUIDs from the OS RNG) into `dir/consent.attest`.
    pub fn mint(dir: &std::path::Path) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join(ATTESTATION_FILE);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let minted = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&path)?;
        std::io::Write::write_all(&mut f, minted.as_bytes())?;
        Ok(ConsentProof(Some(Arc::from(minted))))
    }

    /// Constant-time comparison against a presented attestation.
    pub fn verifies(&self, presented: &str) -> bool {
        let Some(expected) = &self.0 else {
            return false;
        };
        let (a, b) = (expected.as_bytes(), presented.as_bytes());
        if a.len() != b.len() {
            return false;
        }
        a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
    }
}

/// Resolves a peer process's executable image from kernel-sourced data only:
/// `/proc/<pid>/exe` on Linux and the kernel's text-segment vnode (`lsof -d txt`, which reads
/// `proc_pidinfo`) on macOS / BSD. argv-derived names (`ps -o comm`) are spoofable and never
/// used. `None` when unknown, which fails closed.
pub(crate) fn peer_executable(pid: u32) -> Option<std::path::PathBuf> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_link(format!("/proc/{pid}/exe")).ok()
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let out = tamma_core::process::Cmd::new("lsof")
            .foldable()
            .args(["-n", "-P", "-a", "-p", &pid.to_string(), "-d", "txt", "-Fn"])
            .env_clear()
            .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        // The first text-segment entry is the main executable image.
        let text = String::from_utf8_lossy(&out.stdout);
        let path = text.lines().find_map(|l| l.strip_prefix('n'))?;
        (path.starts_with('/')).then(|| std::path::PathBuf::from(path))
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        None
    }
}

/// Linux: refuses peers that are being traced or that run with any `LD_*` loader variable.
/// A hint layered on the executable check, not authentication on its own.
#[cfg(target_os = "linux")]
pub(crate) fn peer_tampered(pid: u32) -> bool {
    let traced = std::fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("TracerPid:"))
                .map(|v| v.trim() != "0")
        })
        .unwrap_or(true);
    let injected = std::fs::read(format!("/proc/{pid}/environ"))
        .map(|env| env.split(|b| *b == 0).any(|kv| kv.starts_with(b"LD_")))
        .unwrap_or(true);
    traced || injected
}

/// macOS / BSD: refuses peers the kernel marks as traced (`P_TRACED`, shown as `X` in the
/// kernel-sourced `ps` state column). Unknown state fails closed.
#[cfg(all(unix, not(target_os = "linux")))]
pub(crate) fn peer_tampered(pid: u32) -> bool {
    let Ok(out) = tamma_core::process::Cmd::new("ps")
        .foldable()
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .output()
    else {
        return true;
    };
    let stat = String::from_utf8_lossy(&out.stdout);
    !out.status.success() || stat.trim().is_empty() || stat.contains('X')
}

#[cfg(not(unix))]
pub(crate) fn peer_tampered(_pid: u32) -> bool {
    true
}

/// Verifies, once per connection, that the peer runs the configured consent-surface
/// executable and (on Linux) is not traced or loader-injected. Fails closed.
pub(crate) async fn verify_consent_surface(state: &ServerState, peer: &Peer) -> bool {
    let (Some(expected), Some(pid)) = (state.native_consent_executable.clone(), peer.pid) else {
        return false;
    };
    tokio::task::spawn_blocking(move || {
        !peer_tampered(pid)
            && peer_executable(pid)
                .and_then(|p| std::fs::canonicalize(p).ok())
                .is_some_and(|actual| actual == expected)
    })
    .await
    .unwrap_or(false)
}

pub(crate) fn handles(method: &str) -> bool {
    tamma_computer_use::handles(method)
}

fn error_code(kind: ErrorKind) -> ErrorCode {
    match kind {
        ErrorKind::Invalid => ErrorCode::InvalidParams,
        ErrorKind::NotFound => ErrorCode::NotFound,
        ErrorKind::Conflict => ErrorCode::Conflict,
        ErrorKind::Forbidden
        | ErrorKind::Unsupported
        | ErrorKind::Unavailable
        | ErrorKind::Expired
        | ErrorKind::Paused
        | ErrorKind::Escalated => ErrorCode::InvalidRequest,
        ErrorKind::Internal => ErrorCode::Internal,
    }
}

pub(crate) fn rpc_error(e: CuError) -> RpcError {
    let mut data = json!({"code": e.code, "kind": e.kind});
    if let Some(extra) = e.data {
        data["details"] = extra;
    }
    RpcError::new(error_code(e.kind), e.message).with_data(data)
}

fn to_new_event(e: &AuditEvent) -> Result<NewEvent, String> {
    let ty = EventType::parse(&e.event_type).map_err(|err| err.to_string())?;
    let mut event = NewEvent::new(ty, e.payload.clone());
    for (k, v) in &e.tags {
        let value: String = v.chars().take(256).collect();
        event = event.with_tag(k, &value).map_err(|err| err.to_string())?;
    }
    Ok(event)
}

/// The synchronous DCB sink: returns only once the event is committed.
pub(crate) fn store_sink(store: Store) -> AuditSink {
    Arc::new(move |e: &AuditEvent| {
        let event = to_new_event(e)?;
        store
            .append(AppendRequest::events(vec![event]))
            .map(|_| ())
            .map_err(|err| err.to_string())
    })
}

/// All `COMPUTER_USE.*` events in seq order (read-only).
pub(crate) fn computer_use_history(store: &Store) -> Result<Vec<HistoryEvent>, String> {
    let types = tamma_computer_use::EVENT_TYPES
        .iter()
        .filter(|t| t.starts_with("COMPUTER_USE."))
        .map(|t| EventType::parse(t).expect("EVENT_TYPES holds valid event types"))
        .collect::<Vec<_>>();
    let mut out = Vec::new();
    let mut after = Seq::ZERO;
    loop {
        let mut q = EventQuery::after(after);
        q.filter = EventFilter {
            types: types.clone(),
            tags: Vec::new(),
        };
        let page = store.read_page(&q).map_err(|e| e.to_string())?;
        out.extend(page.events.iter().map(|e| HistoryEvent {
            event_type: e.event_type.to_string(),
            payload: e.payload.clone(),
        }));
        if !page.has_more || page.next_after_seq <= after {
            break;
        }
        after = page.next_after_seq;
    }
    Ok(out)
}

/// Startup crash reconciliation: flags admitted-without-outcome GUI effects as uncertain.
pub(crate) fn reconcile_at_start(runtime: &NativeRuntime, store: &Store) {
    let history = match computer_use_history(store) {
        Ok(h) => h,
        Err(e) => {
            tracing::warn!(error = %e, "computer-use history unavailable; GUI control stays blocked");
            // Fail closed: an unreadable history is treated as uncertain.
            runtime
                .computer
                .load_uncertain(vec![tamma_computer_use::computer::UncertainEffect {
                    action_id: "history_unreadable".to_owned(),
                    lease_id: String::new(),
                    window_id: 0,
                    kind: "unknown".to_owned(),
                }]);
            return;
        }
    };
    let plan = runtime.reconcile_history(&history);
    for effect in &plan.newly_uncertain {
        let payload = serde_json::to_value(effect).unwrap_or_default();
        let e = AuditEvent::new("COMPUTER_USE.EFFECT.UNCERTAIN", payload)
            .tag("leaseId", &effect.lease_id);
        match to_new_event(&e) {
            Ok(ev) => {
                if let Err(err) = store.append(AppendRequest::events(vec![ev])) {
                    tracing::warn!(error = %err, "failed to record an uncertain GUI effect");
                }
            }
            Err(err) => tracing::warn!(error = %err, "invalid uncertain-effect event"),
        }
    }
    if !plan.outstanding.is_empty() {
        tracing::warn!(
            outstanding = plan.outstanding.len(),
            "uncertain GUI effects need a person to reconcile them before computer-use resumes"
        );
    }
}

pub(crate) async fn dispatch(
    state: &Arc<ServerState>,
    peer: &Peer,
    method: &str,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    let runtime = state
        .native
        .clone()
        .ok_or_else(|| RpcError::new(ErrorCode::Internal, "the native runtime is not available"))?;
    // Only local OS-account peers on the 0600 socket reach the consent surface; anything else
    // (for example a remote Saqr device principal) is refused before the runtime is touched.
    let principal = peer.principal.as_str();
    if !principal.starts_with("local-uid:") {
        return Err(RpcError::new(
            ErrorCode::InvalidRequest,
            "native runtime methods are local-only",
        )
        .with_data(json!({"code": "REMOTE_FORBIDDEN"})));
    }
    let mut params = raw.unwrap_or(Value::Null);
    let presented = params
        .as_object_mut()
        .and_then(|o| o.remove(ATTESTATION_PARAM))
        .and_then(|v| v.as_str().map(str::to_owned));
    // Human consent needs both the per-start attestation and a peer whose executable is the
    // configured consent surface (checked from kernel-reported credentials), so a same-user
    // agent that reads the attestation file still cannot impersonate the Desktop.
    let attested = presented.is_some_and(|p| state.native_consent.verifies(&p));
    // The connect-time snapshot is necessary but not sufficient: identity and tamper checks
    // are repeated for every consent-bearing call, so a positive result is never reused.
    let ctx = if attested && peer.consent_surface && verify_consent_surface(state, peer).await {
        CallContext::human(principal)
    } else {
        CallContext::agent(principal)
    };
    let store = state.store.clone();
    let method = method.to_owned();
    let joined = tokio::task::spawn_blocking(move || {
        if method == "computer_use.replay" {
            let history = computer_use_history(&store).map_err(CuError::internal)?;
            let report = runtime.replay_history(&history);
            return Ok(json!({"mode": "replay_read_only", "report": report}));
        }
        runtime.dispatch(&method, &params, &ctx)
    })
    .await;
    match joined {
        Ok(result) => result.map_err(rpc_error),
        Err(_) => Err(RpcError::new(
            ErrorCode::Internal,
            "native runtime task failed",
        )),
    }
}
