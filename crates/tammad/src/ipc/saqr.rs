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

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tamma_core::ErrorCode;
use tamma_saqr::pty_guard::{authorize_pty as saqr_authorize_pty, Principal, PtyOp};
use tamma_saqr::{CommandExecutor, ErrorKind, RemoteCommand, Saqr, SaqrError, SaqrEvent};

use super::gateway::{send_peer_envelope_ws, PeerWireOutcome};
use super::router::ServerState;
use super::rpc::RpcError;

/// Bounded wait for a remote desktop peer's authenticated `Purpose::DesktopPeer` receipt.
const PEER_ACK_TIMEOUT: Duration = Duration::from_secs(5);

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
                // `Saqr::commit` already verified active admission, `device_kind == "desktop"`,
                // `remote_host_id`, generation fence, and same-user `account_subject` under its
                // `conn` lock; do NOT call back into `Saqr` here (would deadlock `conn`).
                let wf = state.workflows.as_ref().ok_or_else(unavailable)?;
                match c.method.as_str() {
                    "peer.message.deliver" => {
                        let obj = p
                            .as_object_mut()
                            .ok_or_else(|| failed("object expected".into()))?;
                        // Bind sender device & computer name from the verified Saqr peer record,
                        // never trusting caller-claimed sender device fields.
                        obj.insert("from_device_id".into(), json!(c.device_id));
                        obj.insert("from_computer".into(), json!(c.device_label));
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
    relay_outbound: Mutex<Option<tokio::sync::mpsc::UnboundedSender<Vec<u8>>>>,
    pending_receipts: Mutex<HashMap<String, tokio::sync::oneshot::Sender<Vec<u8>>>>,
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
            relay_outbound: Mutex::new(None),
            pending_receipts: Mutex::new(HashMap::new()),
        }
    }

    /// Synchronizes `Saqr::owner_subject` from the daemon's `BrainService`, clearing stale
    /// identity immediately when the user signs out.
    pub(crate) fn sync_owner(&self, rt: &Saqr) -> Option<String> {
        let brain = self
            .state
            .get()
            .and_then(|w| w.upgrade())
            .and_then(|s| s.brain.clone());
        if let Some(brain) = brain {
            let from_brain = brain
                .signed_in_identity()
                .map(|id| tamma_saqr::account_subject(&id));
            rt.set_owner_subject(from_brain.clone());
            from_brain
        } else {
            rt.owner_subject()
        }
    }

    pub(super) fn set_relay_outbound(&self, tx: tokio::sync::mpsc::UnboundedSender<Vec<u8>>) {
        if let Ok(mut slot) = self.relay_outbound.lock() {
            *slot = Some(tx);
        }
    }

    pub(super) fn clear_relay_outbound(&self) {
        if let Ok(mut slot) = self.relay_outbound.lock() {
            *slot = None;
        }
        if let Ok(mut waiters) = self.pending_receipts.lock() {
            waiters.clear();
        }
    }

    pub(super) fn complete_relay_receipt(&self, command_id: &str, receipt_bytes: Vec<u8>) -> bool {
        let waiter = self
            .pending_receipts
            .lock()
            .ok()
            .and_then(|mut map| map.remove(command_id));
        if let Some(tx) = waiter {
            let _ = tx.send(receipt_bytes);
            true
        } else {
            false
        }
    }

    async fn send_via_relay(
        &self,
        remote_host_id: &str,
        device_id: &str,
        command_id: &str,
        sealed_frame: &[u8],
        wait_timeout: Duration,
    ) -> Option<Result<PeerWireOutcome, String>> {
        let sender = self
            .relay_outbound
            .lock()
            .ok()
            .and_then(|slot| slot.clone())?;
        let header = tamma_saqr::envelope::FrameHeader {
            v: 1,
            host_id: remote_host_id.to_owned(),
            device_id: device_id.to_owned(),
            frame_type: tamma_saqr::envelope::FrameType::Command,
            holdable: true,
            command_id: Some(command_id.to_owned()),
            dedupe_key: Some(command_id.to_owned()),
        };
        let wire = match tamma_saqr::envelope::encode_envelope(&header, sealed_frame) {
            Ok(w) => w,
            Err(e) => return Some(Err(e.message)),
        };
        let (tx, rx) = tokio::sync::oneshot::channel();
        if let Ok(mut map) = self.pending_receipts.lock() {
            map.insert(command_id.to_owned(), tx);
        }
        if sender.send(wire).is_err() {
            if let Ok(mut map) = self.pending_receipts.lock() {
                map.remove(command_id);
            }
            return Some(Err("relay connection closed".into()));
        }
        let waited = tokio::time::timeout(wait_timeout, rx).await;
        if let Ok(mut map) = self.pending_receipts.lock() {
            map.remove(command_id);
        }
        match waited {
            Ok(Ok(bytes)) => Some(Ok(PeerWireOutcome::Receipt(bytes))),
            Ok(Err(_)) => Some(Err("relay disconnected before peer ack".into())),
            Err(_) => Some(Err("timed out waiting for peer ack over relay".into())),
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

/// Bridges the workflow peer channel (`orc::peer::PeerTransport`) to the daemon's Saqr runtime,
/// enforcing same-user ownership and transmitting real `Purpose::DesktopPeer` envelopes over
/// the peer's direct WebSocket route or active relay connection. A message is only marked
/// delivered after the peer returns a cryptographically authenticated receipt.
#[derive(Debug)]
pub(crate) struct SaqrPeerTransport {
    host: Arc<SaqrHost>,
    brain: Option<Arc<tamma_brain_client::BrainService>>,
    runtime: tokio::runtime::Handle,
}

impl SaqrPeerTransport {
    pub(crate) fn new(
        host: Arc<SaqrHost>,
        brain: Option<Arc<tamma_brain_client::BrainService>>,
        runtime: tokio::runtime::Handle,
    ) -> Self {
        Self {
            host,
            brain,
            runtime,
        }
    }

    fn effective_owner(&self, rt: &Saqr) -> Option<String> {
        if let Some(brain) = &self.brain {
            let from_brain = brain
                .signed_in_identity()
                .map(|id| tamma_saqr::account_subject(&id));
            rt.set_owner_subject(from_brain.clone());
            from_brain
        } else {
            self.host.sync_owner(rt)
        }
    }

    fn transmit_and_verify(
        &self,
        to_device_id: &str,
        method: &str,
        params: Value,
        expires_at_ms: u64,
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
        let command_id = tamma_core::CommandId::generate().to_string();
        let (peer, sealed_frame) = match rt.seal_peer_frame(
            to_device_id,
            owner.as_deref(),
            &command_id,
            method,
            params,
            expires_at_ms,
        ) {
            Ok(v) => v,
            Err(e) => {
                return RemoteDelivery::Refused {
                    code: e.code.to_owned(),
                    reason: e.message,
                };
            }
        };
        let Some(remote_host_id) = peer.remote_host_id.clone() else {
            return RemoteDelivery::Refused {
                code: tamma_saqr::codes::PEER_OWNER_MISMATCH.to_owned(),
                reason: "paired desktop peer is missing its remote host identity".into(),
            };
        };

        let wire_result: Option<Result<PeerWireOutcome, String>> =
            if let Some(route) = peer.peer_route.as_deref() {
                Some(
                    self.runtime
                        .block_on(send_peer_envelope_ws(
                            route,
                            &sealed_frame,
                            PEER_ACK_TIMEOUT,
                        ))
                        .map_err(|e| e.to_string()),
                )
            } else {
                self.runtime.block_on(self.host.send_via_relay(
                    &remote_host_id,
                    &peer.device_id,
                    &command_id,
                    &sealed_frame,
                    PEER_ACK_TIMEOUT,
                ))
            };

        match wire_result {
            Some(Ok(PeerWireOutcome::Receipt(receipt_bytes))) => {
                match rt.open_peer_receipt(
                    &peer.device_id,
                    owner.as_deref(),
                    &command_id,
                    &receipt_bytes,
                ) {
                    Ok(receipt) => {
                        let acked_at = receipt["result"]["acked_at"]
                            .as_str()
                            .map(str::to_owned)
                            .or_else(|| {
                                receipt["committedAt"].as_u64().map(|ms| {
                                    tamma_workflows::service::rfc3339_ms(
                                        i64::try_from(ms).unwrap_or(i64::MAX),
                                    )
                                })
                            });
                        RemoteDelivery::Delivered {
                            computer_name: peer.label,
                            acked_at,
                        }
                    }
                    Err(e) => {
                        tracing::warn!(
                            device_id = %peer.device_id,
                            code = e.code,
                            "rejected unauthenticated peer receipt; keeping message queued"
                        );
                        RemoteDelivery::Offline {
                            computer_name: peer.label,
                        }
                    }
                }
            }
            Some(Ok(PeerWireOutcome::Refused(code))) => {
                if matches!(
                    code.as_str(),
                    tamma_saqr::codes::PEER_OWNER_MISMATCH
                        | tamma_saqr::codes::SIGN_IN_REQUIRED
                        | tamma_saqr::codes::DEVICE_REVOKED
                        | tamma_saqr::codes::DEVICE_UNKNOWN
                        | tamma_saqr::codes::DEVICE_REPAIR_REQUIRED
                        | tamma_saqr::codes::METHOD_FORBIDDEN
                ) {
                    RemoteDelivery::Refused {
                        code,
                        reason: "The remote computer refused the peer message.".into(),
                    }
                } else {
                    tracing::warn!(
                        device_id = %peer.device_id,
                        code = %code,
                        "remote peer returned transient error; keeping message queued"
                    );
                    RemoteDelivery::Offline {
                        computer_name: peer.label,
                    }
                }
            }
            Some(Err(err)) => {
                tracing::debug!(
                    device_id = %peer.device_id,
                    error = %err,
                    "remote peer unreachable or did not ack; keeping message queued"
                );
                RemoteDelivery::Offline {
                    computer_name: peer.label,
                }
            }
            None => RemoteDelivery::Offline {
                computer_name: peer.label,
            },
        }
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
        self.transmit_and_verify(
            &envelope.to_device_id,
            "peer.message.deliver",
            params,
            expires_at_ms,
        )
    }

    fn send_reply(
        &self,
        reply: &tamma_workflows::orc::peer::PeerReplyEnvelope,
    ) -> tamma_workflows::orc::peer::RemoteDelivery {
        let now_ms = tamma_saqr::util::now_ms();
        let expires_at_ms = now_ms.saturating_add(60 * 60 * 1000);
        let params = json!({
            "project_id": reply.to_project_id,
            "message_id": reply.message_id,
            "reply": reply.reply,
            "metadata": reply.metadata,
            "replied_at": reply.replied_at,
        });
        self.transmit_and_verify(
            &reply.to_device_id,
            "peer.message.reply",
            params,
            expires_at_ms,
        )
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
    let method = method.to_owned();
    let raw = raw.unwrap_or_else(|| json!({}));
    let task = move || {
        let rt = host.runtime()?;
        let _ = host.sync_owner(&rt);
        rt.call(&method, raw)
    };
    match tokio::task::spawn_blocking(task).await {
        Ok(r) => r.map_err(rpc_error),
        Err(_) => Err(RpcError::new(ErrorCode::Internal, "saqr task failed")),
    }
}
