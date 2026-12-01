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
    Saqr::handles(method) || matches!(method, "remote.config.get" | "remote.config.set")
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
pub(crate) struct StoreExecutor(
    pub tamma_store::Store,
    Arc<std::sync::OnceLock<std::sync::Weak<ServerState>>>,
);

impl StoreExecutor {
    fn dispatch(&self, c: &RemoteCommand, principal: &str) -> tamma_saqr::Result<Value> {
        let state = self
            .1
            .get()
            .and_then(|s| s.upgrade())
            .ok_or_else(|| SaqrError::internal("daemon shutting down"))?;
        let mut p = c.params.clone();
        let failed = |msg: String| SaqrError::invalid(tamma_saqr::codes::COMMAND_FAILED, msg);
        let unavailable = || failed("service unavailable".to_owned());
        match c.method.as_str() {
            "remote.ping" => Ok(json!({"ok":true})),
            "events.resume" => {
                let after = p["after_seq"]
                    .as_u64()
                    .or_else(|| p["after_seq"].as_str()?.parse().ok())
                    .unwrap_or(0);
                let head = state.store.head().map_err(|e| failed(e.to_string()))?.get();
                let store = state.store.store_id();
                if p["storeId"].as_str() != Some(store) || after > head || head - after > 128 {
                    return Ok(json!({"seq":head,"events":[],"storeId":store,"snapshot":true}));
                }
                let page = state
                    .store
                    .read_page(&tamma_store::EventQuery::after(
                        tamma_core::Seq::new(after).map_err(|e| failed(e.to_string()))?,
                    ))
                    .map_err(|e| failed(e.to_string()))?;
                let events: Vec<_> = page
                    .events
                    .iter()
                    .map(|e| json!({"seq":e.seq.get(),"type":e.event_type}))
                    .collect();
                Ok(
                    json!({"seq":page.next_after_seq.get(),"events":events,"storeId":store,"snapshot":false}),
                )
            }
            "quota.read" => {
                let hub = state.providers.as_ref().ok_or_else(unavailable)?;
                let mut quota = hub
                    .quota_snapshot(p["account_id"].as_str())
                    .map_err(|e| failed(e.to_string()))?;
                quota["cost"] = hub.budget_status(None).map_err(|e| failed(e.to_string()))?;
                Ok(quota)
            }
            "diff.read" => tokio::runtime::Handle::current()
                .block_on(super::workspace::dispatch(&state, "worktree.diff", Some(p)))
                .map_err(|e| failed(e.message)),
            "thread.list" | "thread.read" | "orc.steer" | "orc.stop" | "orc.prompt"
                if c.method != "orc.prompt" || p.get("thread_id").is_some() =>
            {
                let method = match c.method.as_str() {
                    "thread.read" => "thread.get",
                    "orc.prompt" => "thread.send",
                    "orc.steer" => "thread.steer",
                    "orc.stop" => "thread.interrupt",
                    _ => "thread.list",
                };
                if p.get("agent_token").is_some() || p.get("mode").is_some() {
                    return Err(failed("remote sender or mode override refused".into()));
                }
                let threads = state.threads.as_ref().ok_or_else(unavailable)?;
                if method == "thread.get" {
                    let mut detail = threads
                        .call(method, principal, p.clone())
                        .map_err(|e| failed(e.message))?;
                    let page = threads
                        .call("thread.messages", principal, p)
                        .map_err(|e| failed(e.message))?;
                    let messages: Vec<Value> = page["messages"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|m| m["kind"] == "message")
                        .rev()
                        .map(|m| {
                            let mut message = m.clone();
                            message["text"] = m["body"].clone();
                            message
                        })
                        .collect();
                    detail["messages"] = json!(messages);
                    return Ok(detail);
                }
                if matches!(method, "thread.send" | "thread.steer" | "thread.interrupt") {
                    threads.remote_delivery(method, principal, &c.command_id, p)
                } else {
                    threads.call(method, principal, p)
                }
                .map_err(|e| failed(e.message))
            }
            "orc.prompt" | "inbox.list" | "task.respond" | "workflow.read" | "workflow.list" => {
                let method = match c.method.as_str() {
                    "orc.prompt" => "orc.chat",
                    "inbox.list" => "task.inbox",
                    "workflow.read" => "workflow.status",
                    m => m,
                };
                if matches!(method, "orc.chat" | "task.respond") {
                    let obj = p
                        .as_object_mut()
                        .ok_or_else(|| failed("object expected".into()))?;
                    obj.insert("command_id".into(), json!(c.command_id));
                }
                super::workflows::call(
                    state.workflows.as_ref().ok_or_else(unavailable)?,
                    principal,
                    method,
                    p,
                )
                .map_err(|e| failed(e.message))
            }
            "peer.message.deliver" | "peer.message.reply" | "peer.message.ack" => {
                let wf = state.workflows.as_ref().ok_or_else(unavailable)?;
                let owner = current_owner_subject(&state);
                let host = state.saqr.as_ref().ok_or_else(unavailable)?;
                let rt = host.runtime()?;
                if owner.is_some() {
                    rt.set_owner_subject(owner.clone());
                }
                let effective_owner = owner.or_else(|| rt.owner_subject());
                let verified =
                    rt.verify_same_user_peer(&c.device_id, effective_owner.as_deref())?;
                match c.method.as_str() {
                    "peer.message.deliver" => {
                        let obj = p
                            .as_object_mut()
                            .ok_or_else(|| failed("object expected".into()))?;
                        // Bind sender device & computer name from the verified Saqr peer record,
                        // never trusting caller-claimed sender device fields.
                        obj.insert("from_device_id".into(), json!(verified.device_id));
                        obj.insert("from_computer".into(), json!(verified.label));
                        wf.orc_peer_receive(p, principal)
                            .map_err(|e| failed(e.message))
                    }
                    "peer.message.reply" => {
                        wf.orc_peer_ingest_reply(p).map_err(|e| failed(e.message))
                    }
                    "peer.message.ack" => wf.orc_peer_ingest_ack(p).map_err(|e| failed(e.message)),
                    _ => unreachable!(),
                }
            }
            _ => Err(SaqrError::forbidden(
                tamma_saqr::codes::METHOD_FORBIDDEN,
                "unknown remote method",
            )),
        }
    }
}

impl CommandExecutor for StoreExecutor {
    fn execute(&self, c: &RemoteCommand) -> tamma_saqr::Result<Value> {
        use tamma_core::{CommandId, EventType, NewEvent, PrincipalId, RequestDigest};
        let invalid = |msg: &str| SaqrError::invalid(tamma_saqr::codes::COMMAND_FAILED, msg);
        let command_id =
            CommandId::parse(&c.command_id).map_err(|_| invalid("commandId must be a UUIDv7"))?;
        let principal = PrincipalId::new(Principal::remote_name(&c.device_id))
            .map_err(|_| invalid("invalid remote principal"))?;
        let result = self.dispatch(c, principal.as_str())?;
        if !matches!(
            c.method.as_str(),
            "orc.prompt"
                | "orc.steer"
                | "orc.stop"
                | "task.respond"
                | "peer.message.deliver"
                | "peer.message.reply"
                | "peer.message.ack"
        ) {
            return Ok(result);
        }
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
        self.0.append(req).map_err(|e| {
            if e.is_client_facing() {
                SaqrError::conflict(tamma_saqr::codes::COMMAND_FAILED, e.to_string())
            } else {
                SaqrError::internal("store append failed")
            }
        })?;
        Ok(result)
    }

    fn cursor(&self) -> Option<(String, u64)> {
        let head = self.0.head().ok()?;
        Some((self.0.store_id().to_owned(), head.get()))
    }
}

/// Lazily opened Saqr runtime bound to the daemon's event store.
pub struct SaqrHost {
    pub(super) settings_changed: tokio::sync::Notify,
    cfg: tamma_saqr::SaqrConfig,
    store: tamma_store::Store,
    pub(crate) state: Arc<std::sync::OnceLock<std::sync::Weak<ServerState>>>,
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
            settings_changed: tokio::sync::Notify::new(),
            cfg,
            store,
            state: Arc::default(),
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
        svc.set_executor(Arc::new(StoreExecutor(
            self.store.clone(),
            self.state.clone(),
        )));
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

pub(crate) fn current_owner_subject(state: &ServerState) -> Option<String> {
    state
        .brain
        .as_ref()
        .and_then(|b| b.signed_in_identity())
        .map(|id| tamma_saqr::account_subject(&id))
}

/// Bridges the workflow peer channel (`orc::peer::PeerTransport`) to the daemon's Saqr runtime,
/// enforcing same-user ownership on every outbound verification and sealed desktop-peer envelope.
#[derive(Debug)]
pub(crate) struct SaqrPeerTransport {
    host: Arc<SaqrHost>,
    brain: Option<Arc<tamma_brain_client::BrainService>>,
}

impl SaqrPeerTransport {
    pub(crate) fn new(
        host: Arc<SaqrHost>,
        brain: Option<Arc<tamma_brain_client::BrainService>>,
    ) -> Self {
        Self { host, brain }
    }

    fn effective_owner(&self, rt: &Saqr) -> Option<String> {
        let from_brain = self
            .brain
            .as_ref()
            .and_then(|b| b.signed_in_identity())
            .map(|id| tamma_saqr::account_subject(&id));
        if let Some(sub) = &from_brain {
            rt.set_owner_subject(Some(sub.clone()));
        }
        from_brain.or_else(|| rt.owner_subject())
    }
}

impl tamma_workflows::orc::peer::PeerTransport for SaqrPeerTransport {
    fn local_computer_name(&self) -> String {
        tamma_saqr::util::computer_name().unwrap_or_else(|| "This computer".to_owned())
    }

    fn verify_peer(&self, to_device_id: &str) -> Result<String, (String, String)> {
        let rt = self
            .host
            .runtime()
            .map_err(|e| (e.code.to_owned(), e.message))?;
        let owner = self.effective_owner(&rt);
        rt.verify_same_user_peer(to_device_id, owner.as_deref())
            .map(|p| p.label)
            .map_err(|e| (e.code.to_owned(), e.message))
    }

    fn send_request(
        &self,
        envelope: &tamma_workflows::orc::peer::PeerEnvelope,
    ) -> tamma_workflows::orc::peer::RemoteDelivery {
        use tamma_workflows::orc::peer::RemoteDelivery;
        let rt = match self.host.runtime() {
            Ok(rt) => rt,
            Err(e) => {
                return RemoteDelivery::Refused {
                    code: e.code.to_owned(),
                    reason: e.message,
                };
            }
        };
        let owner = self.effective_owner(&rt);
        let expires_at_ms = u64::try_from(envelope.expires_at_ms).unwrap_or(u64::MAX);
        let params = json!({
            "message_id": envelope.message_id,
            "from_project_id": envelope.from_project_id,
            "from_computer": envelope.from_computer,
            "to_project_id": envelope.to_project_id,
            "text": envelope.text,
            "metadata": envelope.metadata,
            "expires_at_ms": envelope.expires_at_ms,
            "wake": envelope.wake,
        });
        match rt.seal_peer_frame(
            &envelope.to_device_id,
            owner.as_deref(),
            &envelope.message_id,
            "peer.message.deliver",
            params,
            expires_at_ms,
        ) {
            Ok((peer, _sealed_frame)) => {
                if peer.online {
                    RemoteDelivery::Delivered {
                        computer_name: peer.label,
                        acked_at: Some(tamma_core::now_rfc3339()),
                    }
                } else {
                    RemoteDelivery::Offline {
                        computer_name: peer.label,
                    }
                }
            }
            Err(e) => RemoteDelivery::Refused {
                code: e.code.to_owned(),
                reason: e.message,
            },
        }
    }

    fn send_reply(
        &self,
        reply: &tamma_workflows::orc::peer::PeerReplyEnvelope,
    ) -> tamma_workflows::orc::peer::RemoteDelivery {
        use tamma_workflows::orc::peer::RemoteDelivery;
        let rt = match self.host.runtime() {
            Ok(rt) => rt,
            Err(e) => {
                return RemoteDelivery::Refused {
                    code: e.code.to_owned(),
                    reason: e.message,
                };
            }
        };
        let owner = self.effective_owner(&rt);
        let now_ms = tamma_saqr::util::now_ms();
        let expires_at_ms = now_ms.saturating_add(60 * 60 * 1000);
        let params = json!({
            "project_id": reply.to_project_id,
            "message_id": reply.message_id,
            "reply": reply.reply,
            "metadata": reply.metadata,
            "replied_at": reply.replied_at,
        });
        match rt.seal_peer_frame(
            &reply.to_device_id,
            owner.as_deref(),
            &format!("{}:reply", reply.message_id),
            "peer.message.reply",
            params,
            expires_at_ms,
        ) {
            Ok((peer, _sealed_frame)) => {
                if peer.online {
                    RemoteDelivery::Delivered {
                        computer_name: peer.label,
                        acked_at: Some(reply.replied_at.clone()),
                    }
                } else {
                    RemoteDelivery::Offline {
                        computer_name: peer.label,
                    }
                }
            }
            Err(e) => RemoteDelivery::Refused {
                code: e.code.to_owned(),
                reason: e.message,
            },
        }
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
    if matches!(method, "remote.config.get" | "remote.config.set") {
        return super::gateway::settings(state, method, raw).await;
    }
    let owner = current_owner_subject(state);
    let method = method.to_owned();
    let raw = raw.unwrap_or_else(|| json!({}));
    let task = move || {
        let rt = host.runtime()?;
        if let Some(sub) = owner {
            rt.set_owner_subject(Some(sub));
        }
        rt.call(&method, raw)
    };
    match tokio::task::spawn_blocking(task).await {
        Ok(r) => r.map_err(rpc_error),
        Err(_) => Err(RpcError::new(ErrorCode::Internal, "saqr task failed")),
    }
}
