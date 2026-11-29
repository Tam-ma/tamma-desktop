//! Epic D7 JSON-RPC methods: Tamma Saqr secure remote access (`device.*`, `remote.*`,
//! `backup.*`, `saqr.*`).
//!
//! The daemon is a thin host around the standalone [`tamma_saqr::Saqr`] library, which owns
//! `TAMMA_HOME/saqr` (host identity, paired devices, envelope keys, receipts and a
//! transactional outbox). Outbox events drain into the event store with the outbox key as the
//! store `command_id`, so redelivery after a crash is idempotent, and `DEVICE.*` events fold
//! into the store's `paired_devices` projection.
//!
//! Remote access is opt-in: the runtime (and with it the host identity) is created on the first
//! Saqr call, or at daemon start when `TAMMA_HOME/saqr` already exists so restart recovery and
//! outbox redelivery run before any request.
//!
//! Authorized remote commands reach the host through [`StoreExecutor`], which commits a
//! `REMOTE.COMMAND.ACCEPTED` event under the device's remote principal (`device:<id>`) and the
//! phone's own UUIDv7 command id, so a retried or relay-redelivered command replays its
//! receipt instead of acting twice. Remote principals never receive a PTY lease (see
//! [`authorize_pty`]).

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_core::ErrorCode;
use tamma_saqr::pty_guard::{authorize_pty as saqr_authorize_pty, Principal, PtyOp};
use tamma_saqr::{CommandExecutor, ErrorKind, RemoteCommand, Saqr, SaqrError, SaqrEvent};

use super::router::ServerState;
use super::rpc::RpcError;

/// Store principal for Saqr-runtime appends.
pub(crate) const STORE_PRINCIPAL: &str = "tammad.saqr";

pub(crate) fn handles(method: &str) -> bool {
    Saqr::handles(method)
}

fn error_code(kind: ErrorKind) -> ErrorCode {
    match kind {
        ErrorKind::Invalid => ErrorCode::InvalidParams,
        ErrorKind::NotFound => ErrorCode::NotFound,
        ErrorKind::Conflict => ErrorCode::Conflict,
        ErrorKind::Unauthenticated | ErrorKind::Forbidden | ErrorKind::Expired => {
            ErrorCode::InvalidRequest
        }
        ErrorKind::RateLimited => ErrorCode::Overloaded,
        ErrorKind::Internal => ErrorCode::Internal,
    }
}

pub(crate) fn rpc_error(e: SaqrError) -> RpcError {
    let mut data = json!({"code": e.code});
    if let Some(extra) = e.data {
        data["details"] = extra;
    }
    RpcError::new(error_code(e.kind), e.message).with_data(data)
}

/// Refuses PTY operations for remote device principals (D7-6). Local Desktop / CLI peers keep
/// the D2 lease semantics unchanged.
pub(crate) fn authorize_pty(principal: &str, op: PtyOp) -> Result<(), RpcError> {
    saqr_authorize_pty(&Principal::from_name(principal), op).map_err(rpc_error)
}

/// Converts an outbox event into an idempotent store append.
pub(crate) fn store_request(e: &SaqrEvent) -> Result<tamma_store::AppendRequest, String> {
    use tamma_core::{CommandId, EventType, NewEvent, PrincipalId, RequestDigest};
    let ty = EventType::parse(&e.event_type).map_err(|err| err.to_string())?;
    let mut event = NewEvent::new(ty, e.payload.clone());
    for (k, v) in &e.tags {
        event = event.with_tag(k, v).map_err(|err| err.to_string())?;
    }
    let digest = RequestDigest::compute(
        "saqr.event",
        &json!({"type": e.event_type, "payload": e.payload, "tags": e.tags}),
    );
    let mut req = tamma_store::AppendRequest::events(vec![event]);
    req.command = Some(tamma_store::CommandIdentity {
        principal: PrincipalId::new(STORE_PRINCIPAL).map_err(|err| err.to_string())?,
        command_id: CommandId::parse(&e.key).map_err(|err| err.to_string())?,
        digest,
    });
    Ok(req)
}

/// The daemon sink: appends each outbox event to the DCB store. Transient failures retry on
/// the next flush; an event the store rejects as invalid is logged (type only) and skipped.
pub(crate) fn store_sink(store: tamma_store::Store) -> tamma_saqr::EventSink {
    Arc::new(move |e: &SaqrEvent| {
        let req = match store_request(e) {
            Ok(r) => r,
            Err(err) => {
                tracing::warn!(error = %err, event_type = %e.event_type, "dropping an invalid saqr event");
                return Ok(());
            }
        };
        match store.append(req) {
            Ok(_) => Ok(()),
            Err(err) if err.is_client_facing() => {
                tracing::warn!(error = %err, event_type = %e.event_type, "store rejected a saqr event");
                Ok(())
            }
            Err(err) => Err(err.to_string()),
        }
    })
}

/// Commits authorized remote commands as canonical, idempotent store commands.
#[derive(Debug)]
pub(crate) struct StoreExecutor(pub tamma_store::Store);

impl CommandExecutor for StoreExecutor {
    fn execute(&self, c: &RemoteCommand) -> tamma_saqr::Result<Value> {
        use tamma_core::{CommandId, EventType, NewEvent, PrincipalId, RequestDigest};
        let invalid = |msg: &str| SaqrError::invalid(tamma_saqr::codes::COMMAND_FAILED, msg);
        let command_id =
            CommandId::parse(&c.command_id).map_err(|_| invalid("commandId must be a UUIDv7"))?;
        let principal = PrincipalId::new(Principal::remote_name(&c.device_id))
            .map_err(|_| invalid("invalid remote principal"))?;
        let ty = EventType::parse("REMOTE.COMMAND.ACCEPTED")
            .map_err(|_| invalid("invalid event type"))?;
        // Content-free: the method name and its parameter keys, never parameter values.
        let param_keys: Vec<&str> = c
            .params
            .as_object()
            .map(|o| o.keys().map(String::as_str).collect())
            .unwrap_or_default();
        let payload = json!({
            "device_id": c.device_id,
            "command_id": c.command_id,
            "method": c.method,
            "param_keys": param_keys,
            "origin": c.origin,
            "generation": c.generation,
        });
        let event = NewEvent::new(ty, payload)
            .with_tag("device", &c.device_id)
            .map_err(|_| invalid("invalid device tag"))?;
        let mut req = tamma_store::AppendRequest::events(vec![event]);
        req.command = Some(tamma_store::CommandIdentity {
            principal,
            command_id,
            digest: RequestDigest::compute(&c.method, &c.params),
        });
        let out = self.0.append(req).map_err(|e| {
            if e.is_client_facing() {
                SaqrError::conflict(tamma_saqr::codes::COMMAND_FAILED, e.to_string())
            } else {
                SaqrError::internal("store append failed")
            }
        })?;
        let seq = out.events.first().map(|e| e.seq.get());
        Ok(json!({
            "accepted": true,
            "replayed": out.replayed,
            "commandId": c.command_id,
            "seq": seq,
        }))
    }

    fn cursor(&self) -> Option<(String, u64)> {
        let head = self.0.head().ok()?;
        Some((self.0.store_id().to_owned(), head.get()))
    }
}

/// Lazily opened Saqr runtime bound to the daemon's event store.
pub struct SaqrHost {
    cfg: tamma_saqr::SaqrConfig,
    store: tamma_store::Store,
    slot: Mutex<Option<Arc<Saqr>>>,
}

impl std::fmt::Debug for SaqrHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SaqrHost")
            .field("dir", &self.cfg.dir)
            .finish_non_exhaustive()
    }
}

impl SaqrHost {
    pub(crate) fn new(cfg: tamma_saqr::SaqrConfig, store: tamma_store::Store) -> Self {
        SaqrHost {
            cfg,
            store,
            slot: Mutex::new(None),
        }
    }

    /// Whether Saqr state already exists on disk (remote access was used before).
    pub(crate) fn provisioned(&self) -> bool {
        self.cfg.dir.join("saqr.sqlite").exists()
    }

    /// The open runtime, opening it (identity, recovery, executor, outbox drain) on first use.
    /// Blocking: call from a blocking context.
    pub(crate) fn runtime(&self) -> tamma_saqr::Result<Arc<Saqr>> {
        let mut slot = self
            .slot
            .lock()
            .map_err(|_| SaqrError::internal("saqr lock poisoned"))?;
        if let Some(svc) = slot.as_ref() {
            return Ok(svc.clone());
        }
        let svc = Saqr::open(self.cfg.clone(), store_sink(self.store.clone()))?;
        svc.set_executor(Arc::new(StoreExecutor(self.store.clone())));
        svc.flush()?;
        let svc = Arc::new(svc);
        *slot = Some(svc.clone());
        Ok(svc)
    }

    /// The runtime if it is already open (never creates state).
    pub(crate) fn opened(&self) -> Option<Arc<Saqr>> {
        self.slot.lock().ok().and_then(|s| s.clone())
    }
}

pub(crate) async fn dispatch(
    state: &Arc<ServerState>,
    method: &str,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    let host = state.saqr.clone().ok_or_else(|| {
        RpcError::new(
            ErrorCode::Internal,
            "saqr is not configured for this daemon",
        )
    })?;
    let method = method.to_owned();
    let raw = raw.unwrap_or_else(|| json!({}));
    let task = move || host.runtime()?.call(&method, raw);
    match tokio::task::spawn_blocking(task).await {
        Ok(r) => r.map_err(rpc_error),
        Err(_) => Err(RpcError::new(ErrorCode::Internal, "saqr task failed")),
    }
}
