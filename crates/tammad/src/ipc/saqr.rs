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

use super::gateway::{
    gateway_rpc_ws, send_peer_envelope_ws, send_peer_via_relay, PeerWireOutcome, RelayPeerOutcome,
    RelayPeerSend,
};
use super::router::ServerState;
use super::rpc::RpcError;

/// Bounded wait for a remote desktop peer's authenticated `Purpose::DesktopPeer` receipt.
const PEER_ACK_TIMEOUT: Duration = Duration::from_secs(5);

/// Store principal for Saqr-runtime appends.
pub(crate) const STORE_PRINCIPAL: &str = "tammad.saqr";

pub(crate) fn handles(method: &str) -> bool {
    Saqr::handles(method)
        || matches!(
            method,
            "remote.config.get"
                | "remote.config.set"
                | "device.peer.connect"
                | "device.peer.complete"
        )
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
        principal: PrincipalId::new(STORE_PRINCIPAL)
            .expect("STORE_PRINCIPAL is a valid principal ID"),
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
            Err(err)
                if matches!(
                    err.code(),
                    ErrorCode::InvalidParams
                        | ErrorCode::CommandIdReuse
                        | ErrorCode::UnsupportedSchema
                ) =>
            {
                tracing::warn!(error = %err, event_type = %e.event_type, "store rejected a saqr event");
                Ok(())
            }
            Err(err) => Err(err.to_string()),
        }
    })
}

/// Tags that name what an event changed, most specific first, with the subject kind a remote
/// re-fetches for each. A run or worktree event also carries its workflow's id, so those come
/// before `workflowId`.
const SUBJECT_TAGS: &[(&str, &str)] = &[
    ("threadId", "thread"),
    ("runId", "run"),
    ("worktreeId", "worktree"),
    ("workflowId", "workflow"),
    ("projectId", "project"),
];

/// Event families a remote may hear about (`events.resume`, MULTI-DEVICE-SYNC.md §4.3): the
/// items it can show and re-fetch. Any other type, local-only (computer use, browser,
/// terminal, repository hygiene) or unknown, is left out of the page.
const REMOTE_EVENT_FAMILIES: &[&str] = &[
    "PROJECT.",
    "THREAD.",
    "SUBTHREAD.",
    "ORC.",
    "TASK.",
    "APPROVAL.",
    "WORKFLOW.",
    "REQUIREMENTS.",
    "DEVRUN.",
    "WORKTREE.",
];

/// Whether a remote may hear about events of `event_type`.
pub(crate) fn remote_visible(event_type: &str) -> bool {
    REMOTE_EVENT_FAMILIES
        .iter()
        .any(|family| event_type.starts_with(family))
}

/// The `after_seq` of an `events.resume`: missing or null is 0; otherwise a whole number, as a
/// JSON number or a decimal string. Anything else is refused, never read as 0.
fn resume_cursor(v: &Value) -> Option<u64> {
    match v {
        Value::Null => Some(0),
        Value::Number(n) => n.as_u64(),
        Value::String(s) if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) => {
            s.parse().ok()
        }
        _ => None,
    }
}

/// What a remote should re-fetch for `e`: `{kind, id}` from its most specific id tag, or null.
///
/// `events.resume` is an invalidation signal, never content: a page carries each event's
/// `seq`, `type` and this subject, and the remote re-reads the item with the `read` methods
/// (`thread.messages`, `task.inbox`, `workflow.read`, `project.list`, ...). Payloads and other
/// tags never leave the computer.
pub(crate) fn event_subject(e: &tamma_core::StoredEvent) -> Value {
    SUBJECT_TAGS
        .iter()
        .find_map(|(tag, kind)| e.tag(tag).map(|id| json!({"kind": kind, "id": id})))
        .unwrap_or(Value::Null)
}

/// The only fields of a stored event a remote ever receives, in an `events.resume` page.
/// Payloads, the other tags, and the ids of commands, principals and correlations stay on the
/// computer; so does every ACT.* and PROVIDER_RUN.* event, whose family is not remote-visible.
pub(crate) const REMOTE_EVENT_FIELDS: [&str; 3] = ["seq", "type", "subject"];

/// What a remote receives about `e`, or `None` when its family is not remote-visible: exactly
/// the [`REMOTE_EVENT_FIELDS`].
pub(crate) fn remote_entry(e: &tamma_core::StoredEvent) -> Option<Value> {
    if !remote_visible(e.event_type.as_str()) {
        return None;
    }
    let values = [json!(e.seq.get()), json!(e.event_type), event_subject(e)];
    Some(Value::Object(
        REMOTE_EVENT_FIELDS
            .iter()
            .map(|f| (*f).to_owned())
            .zip(values)
            .collect(),
    ))
}

/// Commits authorized remote commands as canonical, idempotent store commands.
#[derive(Debug)]
pub(crate) struct StoreExecutor(
    pub tamma_store::Store,
    Arc<std::sync::OnceLock<std::sync::Weak<ServerState>>>,
);

impl StoreExecutor {
    /// Every registered project's folder, against which a remote reply's free text is made
    /// project-relative. None while the daemon runs without its threads service.
    fn project_folders(&self) -> Vec<String> {
        let threads = self
            .1
            .get()
            .and_then(|s| s.upgrade())
            .and_then(|s| s.threads.clone());
        threads
            .and_then(|t| t.project_folders().ok())
            .into_iter()
            .flatten()
            .map(|(_, _, path)| path)
            .collect()
    }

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
                let after = resume_cursor(&p["after_seq"]).ok_or_else(|| {
                    SaqrError::invalid(
                        tamma_saqr::codes::INVALID_PARAMS,
                        "after_seq must be a whole number",
                    )
                })?;
                let head = state.store.head().map_err(|e| failed(e.to_string()))?.get();
                let store = state.store.store_id();
                if p["storeId"].as_str() != Some(store) || after > head || head - after > 128 {
                    return Ok(json!({"seq":head,"events":[],"storeId":store,"snapshot":true}));
                }
                let page = state
                    .store
                    .read_page(&tamma_store::EventQuery::after(
                        // `after <= head`, and the head is itself a sequence number.
                        tamma_core::Seq::new(after)
                            .expect("a cursor at or below the head is a valid sequence"),
                    ))
                    .map_err(|e| failed(e.to_string()))?;
                let events: Vec<_> = page.events.iter().filter_map(remote_entry).collect();
                Ok(
                    json!({"seq":page.next_after_seq.get(),"events":events,"storeId":store,"snapshot":false,"hasMore":page.has_more}),
                )
            }
            "quota.read" => {
                let hub = state.providers.as_ref().ok_or_else(unavailable)?;
                let mut quota = hub
                    .quota_snapshot(p["account_id"].as_str())
                    .map_err(|e| failed(e.to_string()))?;
                quota["cost"] = hub.budget_report(None);
                if let Ok(widget) = super::usage::widget_snapshot(&state, false) {
                    if let Ok(val) = serde_json::to_value(widget) {
                        quota["widget"] = val;
                    }
                }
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
                    // Cancel active turns BEFORE `thread.interrupt` kicks any replacement
                    // generation, and scope project-wide `orc-*` cancellation to root threads only.
                    if method == "thread.interrupt" {
                        if let Some(tid) = p["thread_id"].as_str() {
                            let detail = threads
                                .call("thread.get", principal, json!({ "thread_id": tid }))
                                .ok();
                            let project_id = p["project_id"]
                                .as_str()
                                .map(str::to_owned)
                                .or_else(|| {
                                    detail.as_ref().and_then(|d| {
                                        d["project_id"]
                                            .as_str()
                                            .or_else(|| d["thread"]["project_id"].as_str())
                                            .map(str::to_owned)
                                    })
                                })
                                .unwrap_or_default();
                            let is_root = detail.as_ref().is_some_and(|d| {
                                d["parent_thread_id"].is_null()
                                    && d["thread"]["parent_thread_id"].is_null()
                            });
                            state.turns.cancel_thread_turns(&project_id, tid, is_root);
                        }
                    }
                    threads
                        .remote_delivery(method, principal, &c.command_id, p)
                        .map_err(|e| failed(e.message))
                } else {
                    threads
                        .call(method, principal, p)
                        .map_err(|e| failed(e.message))
                }
            }
            "orc.prompt" | "inbox.list" | "task.respond" | "workflow.read" | "workflow.list" => {
                let method = match c.method.as_str() {
                    "orc.prompt" => "orc.chat",
                    "inbox.list" => "task.inbox",
                    "workflow.read" => "workflow.status",
                    m => m,
                };
                if method == "orc.chat" {
                    // A remote prompt starts Chat like the app does: never on an unranked account.
                    super::providers::require_rankings(&state, "orc.chat", Some(&p))
                        .map_err(|e| failed(e.message))?;
                    // Choosing the account, model or options for a turn is Desktop's alone.
                    if ["model", "options", "start_at"]
                        .iter()
                        .any(|k| p.get(*k).is_some_and(|v| !v.is_null()))
                    {
                        return Err(failed(
                            "The model for a message can be chosen only in Tamma Desktop.".into(),
                        ));
                    }
                }
                if matches!(method, "orc.chat" | "task.respond") {
                    let obj = p
                        .as_object_mut()
                        .ok_or_else(|| failed("object expected".into()))?;
                    obj.insert("command_id".into(), json!(c.command_id));
                }
                let mut out = super::workflows::call(
                    state.workflows.as_ref().ok_or_else(unavailable)?,
                    principal,
                    method,
                    p,
                )
                .map_err(|e| failed(e.message))?;
                match method {
                    "task.inbox" | "task.respond" => without_local_task_details(&mut out),
                    "workflow.status" => without_local_run_details(&mut out),
                    "orc.chat" => without_local_proposals(&mut out),
                    _ => {}
                }
                Ok(out)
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

/// What a paired computer's inbox, and the task a `task.respond` reply returns, leave out: a test
/// command card's suggested test and lint commands (the card is answered here), and a not-done
/// question's `open` list (the plan tasks, the requests in their words and each acceptance
/// criterion with its wording, which nothing else in the inbox reply names). The ids, closed codes
/// and the question's own title and summary remain. The requirements document itself still holds
/// the criteria, for a paired computer that can read documents.
fn without_local_task_details(reply: &mut Value) {
    let strip = |task: &mut Value| {
        if let Some(subject) = task.get_mut("subject").and_then(Value::as_object_mut) {
            subject.remove("candidates");
            subject.remove("lint_candidates");
            subject.remove("open");
        }
    };
    reply
        .get_mut("tasks")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .for_each(strip);
    if let Some(task) = reply.get_mut("task") {
        strip(task);
    }
}

/// What a paired computer's `workflow.read` of a run leaves out: the run's local evidence of done,
/// and each completion check's `open` list (the plan tasks, requests and criteria it found open).
/// The evidence (each acceptance criterion's wording, the commands run and their output) is in
/// `outputs.done_evidence`, and copied into the repair review a completion or premerge check
/// hands back: a stage's `pending_review` and, after its fix round, `previous_review`, or
/// `outputs.completion_remediation.repair` for a run with no Implement stage. The verdict, each
/// check's id, result and reason, and each review's issues remain.
///
/// This keeps the wording out of run results only: a paired computer that can read documents
/// (a remote chat's `document.lineage`) can read the requirements the criteria come from.
fn without_local_run_details(status: &mut Value) {
    fn without_open(check: Option<&mut Value>) {
        let checks = check
            .and_then(|c| c.get_mut("checks"))
            .and_then(Value::as_array_mut);
        for check in checks
            .into_iter()
            .flatten()
            .filter_map(Value::as_object_mut)
        {
            check.remove("open");
        }
    }
    fn without_evidence(review: Option<&mut Value>) {
        if let Some(review) = review.and_then(Value::as_object_mut) {
            review.remove("evidence");
        }
    }
    without_open(status.get_mut("completion_check"));
    if let Some(req) = status
        .get_mut("requirements")
        .and_then(Value::as_object_mut)
    {
        req.remove("document");
        req.remove("wait");
    }
    let Some(outputs) = status.get_mut("outputs").and_then(Value::as_object_mut) else {
        return;
    };
    outputs.remove("done_evidence");
    without_open(outputs.get_mut("completion_check"));
    without_evidence(
        outputs
            .get_mut("completion_remediation")
            .and_then(|r| r.get_mut("repair")),
    );
    for stage in outputs.values_mut() {
        without_evidence(stage.get_mut("pending_review"));
        without_evidence(stage.get_mut("previous_review"));
    }
}

/// A paired device's chat reply never carries a start proposal's local folder path or commands
/// (only ids and closed codes leave this computer; full proposal details are fetched locally via
/// `orc.start_proposal`), nor what [`without_local_task_details`] and
/// [`without_local_run_details`] leave out of an inbox or a run the Orchestrator read during the
/// turn. This covers the raw inbox and run results only: the Orchestrator's own reply text may
/// restate what it read, and its `document.lineage` results carry the requirements document,
/// criteria wording included, unchanged.
fn without_local_proposals(reply: &mut Value) {
    for result in reply["tool_results"].as_array_mut().into_iter().flatten() {
        let strip = match result["tool"].as_str() {
            Some("task.inbox") => without_local_task_details,
            Some("workflow.status") => without_local_run_details,
            _ => |_: &mut Value| {},
        };
        if let Some(read) = result.get_mut("result") {
            strip(read);
        }
        if let Some(obj) = result.as_object_mut() {
            obj.remove("proposal");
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
        // A read leaves this computer only through its field allowlist.
        let reply = self.dispatch(c, principal.as_str())?;
        let paths = super::remote_reads::LocalPaths::local(self.project_folders());
        let result = super::remote_reads::remote_reply(&c.method, reply, &paths);
        if !super::remote_reads::is_write(&c.method) {
            return Ok(result);
        }
        let ty = EventType::parse("REMOTE.COMMAND.ACCEPTED")
            .expect("REMOTE.COMMAND.ACCEPTED is a valid event type");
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

/// In-flight desktop-to-desktop pairing initiated by this computer (`device.peer.connect` ->
/// `device.peer.complete`). Held only in memory until completed or expired.
struct PendingPeerPair {
    keys: tamma_saqr::keys::DeviceKeys,
    remote_host_id: String,
    /// The other computer's host keys, verified against the pairing link's pins.
    remote_host_keys: tamma_saqr::keys::VerifiedHostKeys,
    route: String,
    /// This computer's half of the two-way completion exchange (public data only), sent in the
    /// first session (issue #288).
    offer: Value,
    sas: String,
    expires_at: u64,
}

/// Lazily opened Saqr runtime bound to the daemon's event store.
pub struct SaqrHost {
    pub(super) settings_changed: tokio::sync::Notify,
    /// Sessions the host dropped (revoke, route switch, restore). LAN and relay sockets
    /// subscribe and close the matching connections at once.
    pub(super) sessions_closed: tokio::sync::broadcast::Sender<Arc<tamma_saqr::SessionsClosed>>,
    cfg: tamma_saqr::SaqrConfig,
    store: tamma_store::Store,
    pub(crate) state: Arc<std::sync::OnceLock<std::sync::Weak<ServerState>>>,
    /// Serializes the open (held across the root-key read, which may wait on a keychain
    /// prompt) and holds the runtime once open.
    slot: Mutex<Option<Arc<Saqr>>>,
    /// The runtime once open, readable without waiting on an open in progress
    /// ([`Self::opened`], used by the drain).
    published: std::sync::OnceLock<Arc<Saqr>>,
    /// The relay origin while the relay is turned on; peer messages fall back to it.
    relay_base: Mutex<Option<String>>,
    pending_peer_pairs: Mutex<HashMap<String, PendingPeerPair>>,
    /// The start-up open running in the background (the root key is read from the OS
    /// keychain, which may wait on a prompt); the drain waits for it before the store closes.
    warming: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// The person's own name for this computer (`remote.host_label`), shown to paired devices
    /// and computers. `None`: the generic default. The OS computer name is never sent.
    host_label: Mutex<Option<String>>,
    /// Called once the runtime is open ([`Self::on_opened`]).
    opened_hooks: Mutex<Vec<OpenedHook>>,
    /// The last open failed (and nothing opened since): remote access is off until a later
    /// call opens it.
    open_failed: std::sync::atomic::AtomicBool,
}

/// Whether remote access is open, still opening, or known to be off.
#[derive(Debug, Clone)]
pub(crate) enum RemoteAccess {
    /// The runtime is open.
    Open(Arc<Saqr>),
    /// Its state is here and its open has not ended yet (a keychain prompt, say).
    Opening,
    /// Never set up on this computer (no Saqr state), or its last open failed.
    Off,
}

/// What a kept start's device check learned about the device ([`kept_start_allowed`]).
#[derive(Debug)]
pub(crate) enum DeviceCheck {
    /// Remote access is still opening: not known yet.
    Opening,
    /// Remote access is off: it can never be told.
    Off,
    /// The open runtime's answer: whether the device is still paired.
    Answer(tamma_saqr::Result<bool>),
}

/// Called once the Saqr runtime is open.
pub(crate) type OpenedHook = Arc<dyn Fn() + Send + Sync>;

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
            sessions_closed: tokio::sync::broadcast::channel(64).0,
            cfg,
            store,
            state: Arc::default(),
            slot: Mutex::new(None),
            published: std::sync::OnceLock::new(),
            relay_base: Mutex::new(None),
            pending_peer_pairs: Mutex::new(HashMap::new()),
            warming: Mutex::new(None),
            host_label: Mutex::new(None),
            opened_hooks: Mutex::new(Vec::new()),
            open_failed: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Calls `hook` once the runtime is open: at once if it is open already, else when it opens.
    pub(crate) fn on_opened(&self, hook: OpenedHook) {
        if let Ok(mut hooks) = self.opened_hooks.lock() {
            hooks.push(hook.clone());
        }
        // Opened before the hook was in place: the open did not call it.
        if self.opened().is_some() {
            hook();
        }
    }

    /// Records the person's own name for this computer (`remote.host_label`), for the open
    /// runtime too.
    pub(super) fn set_host_label(&self, label: Option<String>) {
        if let Ok(mut slot) = self.host_label.lock() {
            slot.clone_from(&label);
        }
        if let Some(svc) = self.opened() {
            svc.set_host_label(label);
        }
    }

    /// What paired devices and computers call this computer: the configured label or the
    /// generic default ([`tamma_saqr::util::DEFAULT_HOST_LABEL`]), never the OS computer name.
    pub(crate) fn host_label(&self) -> String {
        let configured = self.host_label.lock().ok().and_then(|l| l.clone());
        tamma_saqr::util::host_label(configured.as_deref())
    }

    /// Opens the runtime on a blocking thread without holding up the caller, so a keychain
    /// prompt (or a locked keychain) never delays daemon start-up. A failure is logged without
    /// a path and the next call tries again; remote access stays off meanwhile.
    pub(crate) fn warm_in_background(self: &Arc<Self>) {
        let host = self.clone();
        let task = tokio::task::spawn_blocking(move || {
            if let Err(e) = host.runtime() {
                tracing::warn!(code = e.code, "saqr deferred: state failed to open");
            }
        });
        if let Ok(mut warming) = self.warming.lock() {
            *warming = Some(task);
        }
    }

    /// Waits (at most `limit`) for a background start-up open, so it never writes the store
    /// after the drain has closed it.
    pub(crate) async fn wait_warm(&self, limit: std::time::Duration) {
        let task = self.warming.lock().ok().and_then(|mut w| w.take());
        if let Some(task) = task {
            if tokio::time::timeout(limit, task).await.is_err() {
                tracing::warn!("saqr start-up open still running at shutdown");
            }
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

    /// Records the relay origin while the relay is turned on (`None` when it is off).
    pub(super) fn set_relay_base(&self, base: Option<String>) {
        if let Ok(mut slot) = self.relay_base.lock() {
            *slot = base;
        }
    }

    fn relay_base(&self) -> Option<String> {
        self.relay_base.lock().ok().and_then(|slot| slot.clone())
    }

    /// Whether Saqr state already exists on disk (remote access was used before).
    pub(crate) fn provisioned(&self) -> bool {
        self.cfg.dir.join("saqr.sqlite").exists()
    }

    /// The open runtime, opening it (identity, recovery, executor, outbox drain) on first use.
    /// Blocking: call from a blocking context. A failed open is remembered
    /// ([`Self::remote_access`] reads off) until one succeeds.
    pub(crate) fn runtime(&self) -> tamma_saqr::Result<Arc<Saqr>> {
        let opened = self.open_runtime();
        self.open_failed
            .store(opened.is_err(), std::sync::atomic::Ordering::SeqCst);
        opened
    }

    /// Whether remote access is open, still opening, or known to be off. Never waits.
    pub(crate) fn remote_access(&self) -> RemoteAccess {
        if let Some(saqr) = self.opened() {
            return RemoteAccess::Open(saqr);
        }
        let failed = self.open_failed.load(std::sync::atomic::Ordering::SeqCst);
        if failed || !self.provisioned() {
            RemoteAccess::Off
        } else {
            RemoteAccess::Opening
        }
    }

    fn open_runtime(&self) -> tamma_saqr::Result<Arc<Saqr>> {
        let mut slot = self
            .slot
            .lock()
            .map_err(|_| SaqrError::internal("saqr lock poisoned"))?;
        if let Some(svc) = slot.as_ref() {
            return Ok(svc.clone());
        }
        let svc = Saqr::open(self.cfg.clone(), store_sink(self.store.clone()))?;
        svc.set_host_label(self.host_label.lock().ok().and_then(|l| l.clone()));
        // A device may not pair under this computer's own device id.
        let state = self.state.clone();
        svc.set_local_device(Arc::new(move || {
            let brain = state.get()?.upgrade()?.brain.clone()?;
            brain.device_id()
        }));
        svc.set_executor(Arc::new(StoreExecutor(
            self.store.clone(),
            self.state.clone(),
        )));
        let closed = self.sessions_closed.clone();
        svc.on_sessions_closed(Arc::new(move |c: &tamma_saqr::SessionsClosed| {
            // No subscribers (no transport running) is fine.
            let _ = closed.send(Arc::new(c.clone()));
        }));
        svc.flush()?;
        let svc = Arc::new(svc);
        *slot = Some(svc.clone());
        let _ = self.published.set(svc.clone());
        let hooks = self
            .opened_hooks
            .lock()
            .map(|h| h.clone())
            .unwrap_or_default();
        for hook in hooks {
            hook();
        }
        Ok(svc)
    }

    /// The runtime if it is already open (never creates state). Never waits: an open still in
    /// progress (a keychain prompt left open at shutdown) reads as not open.
    pub(crate) fn opened(&self) -> Option<Arc<Saqr>> {
        self.published.get().cloned()
    }
}

/// Whether a kept flow start that `principal` asked for may still be made when its flow comes:
/// a paired device's (`device:<id>`) only while that device is paired and not revoked; this
/// computer's and Tamma's own always. `device_check` asks about a device through remote
/// access. While it is still opening, or the device's record cannot be read, a device's cannot
/// be told: the start stays kept, never dropped as not allowed, and is asked about again when
/// remote access opens ([`SaqrHost::on_opened`]) and at each check of the flow store
/// (`crate::flow_store::Flows::start`). With remote access known to be off it never can: the
/// start ends, saying so.
pub(crate) fn kept_start_allowed(
    principal: &str,
    device_check: impl FnOnce(&str) -> DeviceCheck,
) -> tamma_workflows::prompt_wait::Asker {
    use tamma_workflows::prompt_wait::Asker;
    let Some(device) = principal.strip_prefix(tamma_saqr::pty_guard::REMOTE_PRINCIPAL_PREFIX)
    else {
        return Asker::May;
    };
    match device_check(device) {
        DeviceCheck::Opening => Asker::Opening,
        DeviceCheck::Off => Asker::CannotTell,
        DeviceCheck::Answer(Ok(true)) => Asker::May,
        DeviceCheck::Answer(Ok(false)) => Asker::MayNot,
        DeviceCheck::Answer(Err(e)) => {
            tracing::warn!(code = e.code, "a paired device's record could not be read");
            Asker::NotKnownYet
        }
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

    /// Sends the sealed frame over the peer's direct route, falling back to the other computer's
    /// relay mailbox when the direct route is missing or unreachable.
    fn transmit(
        &self,
        rt: &Arc<Saqr>,
        peer: &tamma_saqr::VerifiedPeerDevice,
        owner: Option<&str>,
        command_id: &str,
        sealed_frame: &[u8],
    ) -> PeerWire {
        let direct_error = match peer.peer_route.as_deref() {
            Some(route) => match self.runtime.block_on(send_peer_envelope_ws(
                route,
                sealed_frame,
                PEER_ACK_TIMEOUT,
            )) {
                Ok(PeerWireOutcome::Receipt(bytes)) => return PeerWire::Receipt(bytes),
                Ok(PeerWireOutcome::Refused(code)) => return PeerWire::Refused(code),
                Err(e) => e.to_string(),
            },
            None => "no direct route".to_owned(),
        };
        let Some(base) = self.host.relay_base() else {
            return PeerWire::Unreachable(direct_error);
        };
        let target = match rt.peer_relay_target(&peer.device_id, owner) {
            Ok(Some(target)) => target,
            // Paired before relay delivery existed: no device key to reach the relay with.
            Ok(None) => {
                return PeerWire::NeedsUser(tamma_saqr::codes::DEVICE_REPAIR_REQUIRED.to_owned())
            }
            Err(e) => return saqr_failure(&e),
        };
        let auth_failure = std::cell::RefCell::new(None);
        let auth = |htu: &str| relay_auth(rt, &target.device_id, htu, &auth_failure);
        let sent = self.runtime.block_on(send_peer_via_relay(
            RelayPeerSend {
                base: &base,
                handle: &target.handle,
                device_id: &target.device_id,
                command_id,
                sealed_frame,
            },
            auth,
            PEER_ACK_TIMEOUT,
        ));
        match sent {
            Ok(RelayPeerOutcome::Receipt(bytes)) => PeerWire::Receipt(bytes),
            Ok(RelayPeerOutcome::Held) => PeerWire::Held,
            Ok(RelayPeerOutcome::AlreadyDelivered) => PeerWire::AlreadyDelivered,
            Ok(RelayPeerOutcome::Rejected(rejection)) => PeerWire::RelayRejected(rejection),
            Err(e) => match auth_failure.into_inner() {
                Some(saqr) => saqr_failure(&saqr),
                None => PeerWire::Unreachable(e.to_string()),
            },
        }
    }

    fn transmit_and_verify(
        &self,
        to_device_id: &str,
        command_id: &str,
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
        let (peer, sealed_frame) = match rt.seal_peer_frame(
            to_device_id,
            owner.as_deref(),
            command_id,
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

        match self.transmit(&rt, &peer, owner.as_deref(), command_id, &sealed_frame) {
            PeerWire::Receipt(receipt_bytes) => {
                match rt.open_peer_receipt(
                    &peer.device_id,
                    owner.as_deref(),
                    command_id,
                    &receipt_bytes,
                ) {
                    Ok(receipt) => {
                        let acked_at = receipt_time(&receipt);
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
            // The relay holds it for the offline computer. The message stays queued; retries
            // reuse the same command id, so they collapse onto the held frame.
            PeerWire::Held => RemoteDelivery::Offline {
                computer_name: peer.label,
            },
            // The relay already handed this message to the other computer, which acknowledged
            // it to the relay. No sealed receipt came back to this computer, so it is "sent".
            PeerWire::AlreadyDelivered => RemoteDelivery::Delivered {
                computer_name: peer.label,
                acked_at: None,
            },
            PeerWire::RelayRejected(rejection) => {
                if rejection.is_permanent() {
                    RemoteDelivery::Refused {
                        code: rejection.typed_code(),
                        reason: rejection.message().to_owned(),
                    }
                } else {
                    tracing::warn!(
                        device_id = %peer.device_id,
                        code = %rejection.code,
                        "relay refused the peer message for now; keeping message queued"
                    );
                    RemoteDelivery::Offline {
                        computer_name: peer.label,
                    }
                }
            }
            PeerWire::Refused(code) => {
                if matches!(
                    code.as_str(),
                    tamma_saqr::codes::PEER_OWNER_MISMATCH
                        | tamma_saqr::codes::SIGN_IN_REQUIRED
                        | tamma_saqr::codes::DEVICE_REVOKED
                        | tamma_saqr::codes::DEVICE_UNKNOWN
                        | tamma_saqr::codes::DEVICE_REPAIR_REQUIRED
                        | tamma_saqr::codes::METHOD_FORBIDDEN
                        // The same message id with another body never succeeds on a retry.
                        | tamma_saqr::codes::COMMAND_ID_REUSED
                        // Cut off while it ran: it never runs again under this id.
                        | tamma_saqr::codes::COMMAND_INTERRUPTED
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
            PeerWire::NeedsUser(code) => RemoteDelivery::Refused {
                reason: needs_user_copy(&code).to_owned(),
                code,
            },
            PeerWire::Unreachable(err) => {
                tracing::debug!(
                    device_id = %peer.device_id,
                    error = %err,
                    "remote peer unreachable or did not ack; keeping message queued"
                );
                RemoteDelivery::Offline {
                    computer_name: peer.label,
                }
            }
        }
    }
}

/// How one attempt to reach a desktop peer ended.
#[derive(Debug)]
enum PeerWire {
    /// The peer's sealed receipt (direct route or relay).
    Receipt(Vec<u8>),
    /// The peer itself refused the message (direct route).
    Refused(String),
    /// The relay is holding the message for the offline peer.
    Held,
    /// The relay already delivered this message to the peer earlier.
    AlreadyDelivered,
    /// The relay refused the message.
    RelayRejected(super::gateway::RelayRejection),
    /// This computer can't send until the person acts (pair again, sign in).
    NeedsUser(String),
    /// Neither route reached the peer.
    Unreachable(String),
}

/// Timestamp returned to the sending project once the peer receipt has been verified.
fn receipt_time(receipt: &Value) -> Option<String> {
    receipt["result"]["acked_at"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| {
            receipt["committedAt"].as_u64().map(|ms| {
                tamma_workflows::service::rfc3339_ms(i64::try_from(ms).unwrap_or(i64::MAX))
            })
        })
}

fn relay_auth(
    rt: &Saqr,
    device: &str,
    htu: &str,
    failure: &std::cell::RefCell<Option<SaqrError>>,
) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    rt.peer_relay_auth(device, htu).map_err(|e| {
        let message = e.message.clone();
        *failure.borrow_mut() = Some(e);
        message.into()
    })
}

/// Saqr refusals that no retry can fix pass through as refusals; anything else is transient.
fn saqr_failure(e: &SaqrError) -> PeerWire {
    match e.code {
        tamma_saqr::codes::DEVICE_REPAIR_REQUIRED
        | tamma_saqr::codes::DEVICE_REVOKED
        | tamma_saqr::codes::DEVICE_UNKNOWN
        | tamma_saqr::codes::PEER_OWNER_MISMATCH
        | tamma_saqr::codes::SIGN_IN_REQUIRED => PeerWire::NeedsUser(e.code.to_owned()),
        _ => PeerWire::Unreachable(e.message.clone()),
    }
}

/// Plain-English copy for a refusal the person has to fix.
fn needs_user_copy(code: &str) -> &'static str {
    match code {
        tamma_saqr::codes::DEVICE_REPAIR_REQUIRED => {
            "This computer was paired with the other computer before messages could go through the relay. Pair the two computers again, then resend the message."
        }
        tamma_saqr::codes::DEVICE_REVOKED | tamma_saqr::codes::DEVICE_UNKNOWN => {
            "The other computer is no longer paired with this one. Pair the two computers again to send messages."
        }
        tamma_saqr::codes::PEER_OWNER_MISMATCH => {
            "The other computer is signed in to a different account. Sign in to the same account on both computers."
        }
        tamma_saqr::codes::SIGN_IN_REQUIRED => {
            "Sign in to send messages to your other computers."
        }
        _ => "This message can't be sent until the two computers are paired again.",
    }
}

/// A command id that stays the same for every attempt to send one peer message, so the relay
/// collapses retries onto the frame it already holds and the other computer runs it at most
/// once. Shaped as a UUIDv7 so every Saqr validator accepts it.
fn peer_command_id(
    kind: &str,
    from_project_id: &str,
    to_project_id: &str,
    message_id: &str,
) -> String {
    let digest = tamma_saqr::util::sha256(
        format!("tamma-peer\0{kind}\0{from_project_id}\0{to_project_id}\0{message_id}").as_bytes(),
    );
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x70;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes).to_string()
}

impl tamma_workflows::orc::peer::PeerTransport for SaqrPeerTransport {
    fn local_computer_name(&self) -> String {
        self.host.host_label()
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
            &peer_command_id(
                "request",
                &envelope.from_project_id,
                &envelope.to_project_id,
                &envelope.message_id,
            ),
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
            &peer_command_id(
                "reply",
                &reply.from_project_id,
                &reply.to_project_id,
                &reply.message_id,
            ),
            "peer.message.reply",
            params,
            expires_at_ms,
        )
    }
}

fn current_platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    }
}

fn pick_peer_route(
    qr: &tamma_saqr::qr::PairingQr,
    explicit: Option<&str>,
) -> Result<String, RpcError> {
    if let Some(raw) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        if raw.len() <= 256 && (raw.starts_with("ws://") || raw.starts_with("wss://")) {
            return Ok(raw.to_owned());
        }
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "route must be a ws:// or wss:// address",
        ));
    }
    for kind in [
        tamma_saqr::routes::RouteKind::Lan,
        tamma_saqr::routes::RouteKind::Tailscale,
        tamma_saqr::routes::RouteKind::Tunnel,
    ] {
        if let Some(r) = qr.routes.iter().find(|r| {
            r.kind == kind && (r.address.starts_with("ws://") || r.address.starts_with("wss://"))
        }) {
            return Ok(r.address.clone());
        }
    }
    Err(RpcError::new(
        ErrorCode::InvalidParams,
        "Turn on local network access on the other computer first, then create a new link.",
    )
    .with_data(json!({"code": tamma_saqr::codes::ROUTE_UNAVAILABLE})))
}

async fn pairing_task<T: Send + 'static>(
    job: impl FnOnce() -> Result<T, SaqrError> + Send + 'static,
) -> Result<T, RpcError> {
    tokio::task::spawn_blocking(job)
        .await
        .map_err(|_| RpcError::new(ErrorCode::Internal, "saqr task failed"))?
        .map_err(rpc_error)
}

async fn peer_connect(host: Arc<SaqrHost>, raw: Value) -> Result<Value, RpcError> {
    let uri = raw["uri"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| RpcError::new(ErrorCode::InvalidParams, "Paste a pairing link first."))?;
    let explicit_route = raw["route"].as_str().map(str::to_owned);
    let now = tamma_saqr::util::now_ms();
    let qr = tamma_saqr::qr::PairingQr::parse(uri, now).map_err(rpc_error)?;
    let route = pick_peer_route(&qr, explicit_route.as_deref())?;

    let host_for_owner = host.clone();
    let offer_to = qr.host_id.clone();
    let (local_host_id, local_owner, peer_keys, offer) = pairing_task(move || {
        let rt = host_for_owner.runtime()?;
        let owner = host_for_owner.sync_owner(&rt);
        let Some(owner) = owner else {
            return Err(SaqrError::unauthenticated(
                tamma_saqr::codes::SIGN_IN_REQUIRED,
                "Sign in before pairing another computer.",
            ));
        };
        // This computer's device keys for the pair, and the two-way offer signed for them.
        let keys = tamma_saqr::keys::DeviceKeys::generate();
        let offer = rt.peer_pairing_offer(&offer_to, &keys)?;
        Ok((rt.host_id()?, owner, keys, offer))
    })
    .await?;

    if qr.host_id == local_host_id {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "This link belongs to this computer. Paste a link from another computer instead.",
        ));
    }

    let bundle_bytes = match gateway_rpc_ws(&route, 1, &[], PEER_ACK_TIMEOUT)
        .await
        .map_err(|e| {
            RpcError::new(
                ErrorCode::InvalidRequest,
                format!("Could not reach the other computer: {e}"),
            )
            .with_data(json!({"code": tamma_saqr::codes::ROUTE_UNAVAILABLE}))
        })? {
        PeerWireOutcome::Receipt(b) => b,
        PeerWireOutcome::Refused(code) => {
            return Err(RpcError::new(
                ErrorCode::InvalidRequest,
                "The other computer refused the pairing request.",
            )
            .with_data(json!({"code": code})));
        }
    };
    let bundle: tamma_saqr::keys::HostKeyBundle =
        serde_json::from_slice(&bundle_bytes).map_err(|_| {
            RpcError::new(
                ErrorCode::InvalidRequest,
                "The other computer returned an invalid identity bundle.",
            )
            .with_data(json!({"code": tamma_saqr::codes::BUNDLE_INVALID}))
        })?;
    let verified_keys = bundle
        .verify(
            &qr.host_id,
            &qr.host_signing_fingerprint,
            &qr.host_noise_fingerprint,
        )
        .map_err(rpc_error)?;

    let local_label = host.host_label();
    let expires_at = qr.expires_at_ms;
    let remote_host_id = qr.host_id.clone();
    let pairing = tamma_saqr::client::PairingClient::new(
        &peer_keys,
        qr,
        &bundle,
        &local_label,
        current_platform(),
    )
    .map_err(rpc_error)?
    .with_desktop_peer(local_host_id, local_owner);
    let sas = pairing.sas();
    let (m1, init) = pairing.request(now).map_err(rpc_error)?;

    let m2 = match gateway_rpc_ws(&route, 2, &m1, PEER_ACK_TIMEOUT)
        .await
        .map_err(|e| {
            RpcError::new(
                ErrorCode::InvalidRequest,
                format!("Could not send the pairing request: {e}"),
            )
            .with_data(json!({"code": tamma_saqr::codes::ROUTE_UNAVAILABLE}))
        })? {
        PeerWireOutcome::Receipt(b) => b,
        PeerWireOutcome::Refused(code) => {
            let msg = match code.as_str() {
                tamma_saqr::codes::SIGN_IN_REQUIRED => {
                    "Sign in on the other computer before pairing."
                }
                tamma_saqr::codes::PEER_OWNER_MISMATCH => {
                    "Both computers must be signed in to the same account."
                }
                tamma_saqr::codes::INVITATION_EXPIRED => {
                    "This pairing link expired. Create a new link on the other computer."
                }
                tamma_saqr::codes::INVITATION_USED => {
                    "This pairing link was already used. Create a new link on the other computer."
                }
                _ => "The other computer refused the pairing request.",
            };
            return Err(
                RpcError::new(ErrorCode::InvalidRequest, msg).with_data(json!({"code": code}))
            );
        }
    };
    let _ = tamma_saqr::client::PairingClient::read_response(init, &m2).map_err(rpc_error)?;

    let pairing_id = uuid::Uuid::now_v7().to_string();
    if let Ok(mut map) = host.pending_peer_pairs.lock() {
        map.retain(|_, p| p.expires_at > now);
        if map.len() >= 16 {
            if let Some(oldest) = map.keys().next().cloned() {
                map.remove(&oldest);
            }
        }
        map.insert(
            pairing_id.clone(),
            PendingPeerPair {
                keys: peer_keys,
                remote_host_id: remote_host_id.clone(),
                remote_host_keys: verified_keys,
                route: route.clone(),
                offer,
                sas: sas.clone(),
                expires_at,
            },
        );
    }

    Ok(json!({
        "pairingId": pairing_id,
        "sas": sas,
        "remoteHostId": remote_host_id,
        "route": route,
        "expiresAt": expires_at,
    }))
}

async fn peer_complete(host: Arc<SaqrHost>, raw: Value) -> Result<Value, RpcError> {
    let pairing_id = raw["pairingId"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| RpcError::new(ErrorCode::InvalidParams, "pairingId is required"))?
        .to_owned();
    let provided_sas = raw["sas"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            RpcError::new(
                ErrorCode::InvalidParams,
                "Confirm the 4-character verification code before finishing.",
            )
            .with_data(json!({"code": tamma_saqr::codes::SAS_MISMATCH}))
        })?
        .to_owned();
    let custom_label = raw["label"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let now = tamma_saqr::util::now_ms();

    let (m1, pending_sess, route) = {
        let mut map = host
            .pending_peer_pairs
            .lock()
            .map_err(|_| RpcError::new(ErrorCode::Internal, "saqr lock poisoned"))?;
        let Some(p) = map.get(&pairing_id) else {
            return Err(RpcError::new(
                ErrorCode::NotFound,
                "This pairing attempt was not found or already finished.",
            )
            .with_data(json!({"code": tamma_saqr::codes::REQUEST_UNKNOWN})));
        };
        if p.expires_at <= now {
            map.remove(&pairing_id);
            return Err(RpcError::new(
                ErrorCode::InvalidRequest,
                "This pairing link expired. Start again on the other computer.",
            )
            .with_data(json!({"code": tamma_saqr::codes::INVITATION_EXPIRED})));
        }
        if !tamma_saqr::sas::sas_matches(&p.sas, &provided_sas) {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                "The 4-character verification code did not match.",
            )
            .with_data(json!({"code": tamma_saqr::codes::SAS_MISMATCH})));
        }
        // The first session carries this computer's half of the two-way exchange; the other
        // computer answers with its half in the grant.
        let (m1, pending_sess) = tamma_saqr::client::open_pairing_session(
            &p.keys,
            &p.remote_host_id,
            p.remote_host_keys.noise,
            now,
            &p.offer,
        )
        .map_err(rpc_error)?;
        (m1, pending_sess, p.route.clone())
    };

    let m2 = match gateway_rpc_ws(&route, 3, &m1, PEER_ACK_TIMEOUT)
        .await
        .map_err(|e| {
            RpcError::new(
                ErrorCode::InvalidRequest,
                format!("Could not reach the other computer: {e}"),
            )
            .with_data(json!({"code": tamma_saqr::codes::ROUTE_UNAVAILABLE}))
        })? {
        PeerWireOutcome::Receipt(b) => b,
        PeerWireOutcome::Refused(code) => {
            if code != tamma_saqr::codes::PAIRING_PENDING {
                if let Ok(mut map) = host.pending_peer_pairs.lock() {
                    map.remove(&pairing_id);
                }
            }
            let msg = match code.as_str() {
                tamma_saqr::codes::PAIRING_PENDING => {
                    "Approve the 4-character code on the other computer first, then finish connecting."
                }
                tamma_saqr::codes::PAIRING_REJECTED => {
                    "The other computer rejected the pairing request."
                }
                _ => "Could not finish connecting to the other computer.",
            };
            return Err(
                RpcError::new(ErrorCode::InvalidRequest, msg).with_data(json!({"code": code}))
            );
        }
    };

    let session = pending_sess.finish(&m2).map_err(rpc_error)?;
    // Taken out while this computer writes its row; put back if that fails, so finishing
    // again opens a new session (the other computer answers a repeated offer the same way).
    let pending = host
        .pending_peer_pairs
        .lock()
        .map_err(|_| RpcError::new(ErrorCode::Internal, "saqr lock poisoned"))?
        .remove(&pairing_id)
        .ok_or_else(|| {
            RpcError::new(
                ErrorCode::NotFound,
                "This pairing attempt was not found or already finished.",
            )
            .with_data(json!({"code": tamma_saqr::codes::REQUEST_UNKNOWN}))
        })?;
    let label = custom_label.unwrap_or_else(|| "Paired computer".to_owned());

    let host_for_reg = host.clone();
    let (pending, registered) = tokio::task::spawn_blocking(move || {
        let registered = host_for_reg.runtime().and_then(|rt| {
            let _ = host_for_reg.sync_owner(&rt);
            rt.register_outbound_desktop_peer(&tamma_saqr::OutboundDesktopPeer {
                local_keys: &pending.keys,
                label: &label,
                platform: current_platform(),
                remote_host_keys: pending.remote_host_keys,
                peer_route: &pending.route,
                session: &session,
            })
        });
        (pending, registered)
    })
    .await
    .map_err(|_| RpcError::new(ErrorCode::Internal, "saqr task failed"))?;
    match registered {
        Ok(v) => Ok(v),
        Err(e) => {
            if let Ok(mut map) = host.pending_peer_pairs.lock() {
                map.insert(pairing_id, pending);
            }
            Err(rpc_error(e))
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
    // Remote-transport wire methods (`remote.pair.handshake`, `remote.session.open`, and
    // `remote.envelope.ingest`) are accepted ONLY over the authenticated remote gateway or relay
    // transport, never over local IPC.
    if matches!(
        method,
        "remote.pair.handshake" | "remote.session.open" | "remote.envelope.ingest"
    ) {
        return Err(RpcError::new(
            ErrorCode::InvalidRequest,
            format!("{method} is only accepted over the remote gateway or relay transport"),
        )
        .with_data(json!({"code": tamma_saqr::codes::METHOD_FORBIDDEN})));
    }
    if matches!(method, "remote.config.get" | "remote.config.set") {
        return super::gateway::settings(state, method, raw).await;
    }
    if method == "device.peer.connect" {
        return peer_connect(host, raw.unwrap_or_else(|| json!({}))).await;
    }
    if method == "device.peer.complete" {
        return peer_complete(host, raw.unwrap_or_else(|| json!({}))).await;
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

#[cfg(test)]
mod peer_tests {
    use super::*;

    #[test]
    fn event_subjects_name_the_most_specific_item_and_nothing_else() {
        let stored = |tags: &[(&str, &str)]| {
            serde_json::from_value::<tamma_core::StoredEvent>(json!({
                "seq": "7",
                "event_id": "0190a5b0-0000-7000-8000-000000000001",
                "type": "THREAD.MESSAGE.APPENDED",
                "schema_version": 1,
                "recorded_at": "2026-12-03T00:00:00Z",
                "correlation_id": "0190a5b0-0000-7000-8000-000000000002",
                "payload": {"body": "secret text", "path": "/home/someone/x"},
                "tags": tags.iter().map(|(k, v)| json!({"key": k, "value": v})).collect::<Vec<_>>(),
            }))
            .unwrap()
        };
        let e = stored(&[("projectId", "p-1"), ("threadId", "t-1")]);
        assert_eq!(event_subject(&e), json!({"kind": "thread", "id": "t-1"}));
        let e = stored(&[("projectId", "p-1"), ("workflowId", "wf-1")]);
        assert_eq!(event_subject(&e), json!({"kind": "workflow", "id": "wf-1"}));
        // A run or worktree event names its workflow too; the run or worktree is the subject.
        let e = stored(&[("workflowId", "wf-1"), ("runId", "run-1")]);
        assert_eq!(event_subject(&e), json!({"kind": "run", "id": "run-1"}));
        let e = stored(&[
            ("projectId", "p-1"),
            ("workflowId", "wf-1"),
            ("worktreeId", "wt-1"),
        ]);
        assert_eq!(event_subject(&e), json!({"kind": "worktree", "id": "wt-1"}));
        assert_eq!(event_subject(&stored(&[("taskId", "task-1")])), Value::Null);
        assert_eq!(
            event_subject(&stored(&[("projectId", "p-1")])),
            json!({"kind": "project", "id": "p-1"})
        );
        assert_eq!(event_subject(&stored(&[("repoId", "r-1")])), Value::Null);
        assert_eq!(event_subject(&stored(&[])), Value::Null);
    }

    #[test]
    fn a_remote_receives_only_the_allowed_fields_of_allowed_families() {
        let stored = |event_type: &str| {
            serde_json::from_value::<tamma_core::StoredEvent>(json!({
                "seq": "9",
                "event_id": "0190a5b0-0000-7000-8000-000000000003",
                "type": event_type,
                "schema_version": 1,
                "recorded_at": "2026-12-03T00:00:00Z",
                "correlation_id": "0190a5b0-0000-7000-8000-000000000004",
                "principal_id": "someone",
                "payload": {"command": "curl https://host.example/a", "path": "src/a.rs"},
                "tags": [{"key": "threadId", "value": "t-1"}, {"key": "secret", "value": "s"}],
            }))
            .unwrap()
        };
        let entry = remote_entry(&stored("THREAD.MESSAGE.APPENDED")).unwrap();
        let fields: Vec<&str> = entry
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let mut allowed = REMOTE_EVENT_FIELDS.to_vec();
        allowed.sort_unstable();
        assert_eq!(fields, allowed);
        assert_eq!(
            entry,
            json!({"seq": 9, "type": "THREAD.MESSAGE.APPENDED",
                   "subject": {"kind": "thread", "id": "t-1"}})
        );
        // What an agent did, and how a provider ran, never leaves the computer.
        for local in [
            "ACT.TOOL.STARTED",
            "ACT.TOOL.COMPLETED",
            "ACT.WEB.FETCHED",
            "ACT.SESSION.STARTED",
            "PROVIDER_RUN.TURN.STREAMED",
        ] {
            assert_eq!(remote_entry(&stored(local)), None, "{local}");
        }
    }

    #[test]
    fn only_remote_visible_event_families_reach_a_remote() {
        for kept in [
            "PROJECT.REGISTER.COMPLETED",
            "THREAD.MESSAGE.APPENDED",
            "SUBTHREAD.STATUS.CHANGED",
            "ORC.MESSAGE.APPENDED",
            "TASK.GATE.OPENED",
            "APPROVAL.REQUEST.CREATED",
            "WORKFLOW.RUN.STARTED",
            "REQUIREMENTS.RUN.ANSWERED",
            "DEVRUN.RUN.ANSWERED",
            "WORKTREE.CREATE.SUCCEEDED",
        ] {
            assert!(remote_visible(kept), "{kept}");
        }
        for dropped in [
            "COMPUTER_USE.SESSION.STARTED",
            "BROWSER.PAGE.OPENED",
            "TERMINAL.LEASE.GRANTED",
            "REPO_HYGIENE.SCAN.COMPLETED",
            "PROVIDER.TURN.COMPLETED",
            "PROVIDER_RUN.TURN.STREAMED",
            "ACT.TOOL.STARTED",
            "ACT.GIT.COMMITTED",
            "SOMETHING.NEW",
            "THREADS",
            "",
        ] {
            assert!(!remote_visible(dropped), "{dropped}");
        }
    }

    #[test]
    fn a_resume_cursor_is_a_whole_number_or_refused() {
        assert_eq!(resume_cursor(&Value::Null), Some(0));
        assert_eq!(resume_cursor(&json!(42)), Some(42));
        assert_eq!(resume_cursor(&json!("42")), Some(42));
        for bad in [
            json!(-1),
            json!(1.5),
            json!("x"),
            json!(""),
            json!("-3"),
            json!([1]),
            json!(true),
        ] {
            assert_eq!(resume_cursor(&bad), None, "{bad}");
        }
    }

    #[test]
    fn peer_command_id_is_stable_per_message_and_distinct_across_projects() {
        let a = peer_command_id("request", "proj-a", "proj-b", "m-1");
        assert_eq!(a, peer_command_id("request", "proj-a", "proj-b", "m-1"));
        for other in [
            peer_command_id("request", "proj-c", "proj-b", "m-1"),
            peer_command_id("request", "proj-a", "proj-c", "m-1"),
            peer_command_id("reply", "proj-a", "proj-b", "m-1"),
            peer_command_id("request", "proj-a", "proj-b", "m-2"),
        ] {
            assert_ne!(a, other);
        }
        assert!(tamma_core::CommandId::parse(&a).is_ok());
    }

    #[test]
    fn refusals_that_need_the_person_have_plain_copy() {
        for code in [
            tamma_saqr::codes::DEVICE_REPAIR_REQUIRED,
            tamma_saqr::codes::DEVICE_REVOKED,
            tamma_saqr::codes::PEER_OWNER_MISMATCH,
            tamma_saqr::codes::SIGN_IN_REQUIRED,
        ] {
            let copy = needs_user_copy(code).to_lowercase();
            for banned in ["orchestrator", "orc ", "daemon", "tammad", "brain"] {
                assert!(!copy.contains(banned), "{copy}");
            }
        }
        let wire = saqr_failure(&SaqrError::forbidden(
            tamma_saqr::codes::DEVICE_REVOKED,
            "revoked",
        ));
        assert!(matches!(wire, PeerWire::NeedsUser(c) if c == tamma_saqr::codes::DEVICE_REVOKED));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tamma_saqr::SaqrError;

    /// Review of #1124 (L11, round 3 M2): a kept start's principal is checked as it is made.
    /// Only a paired device's needs the device still paired; with remote access not open yet,
    /// or its record unreadable, a device's cannot be told and stays kept. (A revoked device
    /// reads as not active: tamma-saqr's lifecycle test.)
    #[test]
    fn a_kept_start_from_a_device_needs_remote_access_open() {
        use tamma_workflows::prompt_wait::Asker;
        for principal in ["local:desktop", "local:cli", "agent:orc"] {
            let asker = super::kept_start_allowed(principal, |_| super::DeviceCheck::Off);
            assert_eq!(asker, Asker::May, "{principal}");
        }
        let asked = |answer: super::DeviceCheck| {
            let mut device = String::new();
            let asker = super::kept_start_allowed("device:d-1", |d| {
                device = d.to_owned();
                answer
            });
            assert_eq!(device, "d-1");
            asker
        };
        // Remote access still opening, or the record unreadable: it cannot be told yet, and
        // the start stays kept (review of #1124, round 3 M2).
        use super::DeviceCheck::{Answer, Off, Opening};
        assert_eq!(asked(Opening), Asker::Opening);
        let unreadable = SaqrError::internal("the device record could not be read");
        assert_eq!(asked(Answer(Err(unreadable))), Asker::NotKnownYet);
        assert_eq!(asked(Answer(Ok(false))), Asker::MayNot);
        assert_eq!(asked(Answer(Ok(true))), Asker::May);
        // Remote access known to be off: it never can be told (review of #1124, round 6).
        assert_eq!(asked(Off), Asker::CannotTell);
    }

    /// Review of #1124 (round 3 M2): what waits for remote access to open is called when it
    /// opens, and at once when it is open already.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_waits_for_remote_access_is_called_when_it_opens() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = tempfile::tempdir().expect("create Saqr fixture");
        let root = tamma_core::StateRoot::open(dir.path()).expect("open state root");
        let store = tamma_store::Store::open(&root, Default::default()).expect("open event store");
        let cfg = crate::DaemonConfig::new(root).saqr_config();
        let host = super::SaqrHost::new(cfg, store.clone());
        let before = Arc::new(AtomicUsize::new(0));
        let counted = before.clone();
        host.on_opened(Arc::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
        }));
        assert_eq!(before.load(Ordering::SeqCst), 0);
        host.runtime().expect("open");
        assert_eq!(before.load(Ordering::SeqCst), 1);
        host.runtime().expect("already open");
        assert_eq!(before.load(Ordering::SeqCst), 1);
        let after = Arc::new(AtomicUsize::new(0));
        let counted = after.clone();
        host.on_opened(Arc::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
        }));
        assert_eq!(after.load(Ordering::SeqCst), 1);
        store.shutdown();
    }

    /// The start-up open in the background: the drain's wait leaves the runtime open (or the
    /// open given up), and a call during it waits on the same open instead of a second one.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_background_start_up_open_is_waited_for_and_shared() {
        let dir = tempfile::tempdir().expect("create Saqr fixture");
        let root = tamma_core::StateRoot::open(dir.path()).expect("open state root");
        let store = tamma_store::Store::open(&root, Default::default()).expect("open event store");
        let cfg = crate::DaemonConfig::new(root).saqr_config();
        let first = std::sync::Arc::new(super::SaqrHost::new(cfg.clone(), store.clone()));
        let id = first
            .runtime()
            .expect("provision")
            .host_id()
            .expect("host id");
        drop(first);

        let host = std::sync::Arc::new(super::SaqrHost::new(cfg, store.clone()));
        assert!(host.provisioned());
        host.warm_in_background();
        let early = host.clone();
        let called = tokio::task::spawn_blocking(move || early.runtime().and_then(|s| s.host_id()));
        host.wait_warm(std::time::Duration::from_secs(10)).await;
        let opened = host.opened().expect("the background open finished");
        assert_eq!(opened.host_id().unwrap(), id);
        assert_eq!(called.await.unwrap().unwrap(), id);
        assert!(std::sync::Arc::ptr_eq(&opened, &host.runtime().unwrap()));
        // Nothing left to wait for.
        host.wait_warm(std::time::Duration::from_millis(1)).await;
        store.shutdown();
    }

    /// A start-up open stuck on the keychain (a prompt left open) never holds up the drain:
    /// the wait gives up after its limit and `opened` answers at once.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_start_up_open_stuck_on_the_keychain_never_hangs_the_drain() {
        /// Answers only once the prompt closes (the sender drops).
        struct Stuck(std::sync::Mutex<std::sync::mpsc::Receiver<()>>);
        impl tamma_saqr::RootKeyStore for Stuck {
            fn load(&self) -> tamma_saqr::Result<Option<zeroize::Zeroizing<Vec<u8>>>> {
                let _ = self.0.lock().map(|prompt| prompt.recv());
                Err(tamma_saqr::SaqrError::internal("keychain locked"))
            }
            fn save(&self, _: &[u8]) -> tamma_saqr::Result<()> {
                Err(tamma_saqr::SaqrError::internal("keychain locked"))
            }
        }
        let dir = tempfile::tempdir().expect("create Saqr fixture");
        let root = tamma_core::StateRoot::open(dir.path()).expect("open state root");
        let store = tamma_store::Store::open(&root, Default::default()).expect("open event store");
        let (open_prompt, answer) = std::sync::mpsc::channel::<()>();
        let prompt = std::sync::Arc::new(Stuck(std::sync::Mutex::new(answer)));
        let mut cfg = crate::DaemonConfig::new(root).saqr_config();
        cfg.root_key = Some(prompt.clone());
        let host = std::sync::Arc::new(super::SaqrHost::new(cfg, store.clone()));
        host.warm_in_background();
        let started = std::time::Instant::now();
        host.wait_warm(std::time::Duration::from_millis(200)).await;
        assert!(host.opened().is_none());
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        drop(open_prompt);
        store.shutdown();
    }

    #[test]
    fn closed_store_does_not_acknowledge_a_saqr_event() {
        let dir = tempfile::tempdir().expect("create Saqr fixture");
        let root = tamma_core::StateRoot::open(dir.path()).expect("open state root");
        let store = tamma_store::Store::open(&root, Default::default()).expect("open event store");
        let sink = super::store_sink(store.clone());
        store.shutdown();

        let event = tamma_saqr::SaqrEvent {
            key: tamma_core::CommandId::generate().to_string(),
            event_type: "THREAD.STATE.CHANGED".into(),
            payload: serde_json::json!({"state": "waiting"}),
            tags: vec![],
        };
        assert!(sink(&event).is_err());
    }

    #[test]
    fn a_paired_computers_inbox_carries_no_command_suggestions() {
        let mut inbox = serde_json::json!({"tasks": [
            {"kind": "test_command", "subject": {"kind": "test_command", "candidates": [["npm", "test"]]}},
            {"kind": "acceptance", "subject": {"kind": "document"}}
        ]});
        super::without_local_task_details(&mut inbox);
        assert!(!inbox.to_string().contains("npm"), "{inbox}");
        assert_eq!(inbox["tasks"][0]["subject"]["kind"], "test_command");
    }

    fn not_done_task() -> serde_json::Value {
        serde_json::json!({"kind": "escalation", "subject": {
            "kind": "not_done",
            "failed_checks": ["tasks", "acceptance"],
            "open": {"tasks": ["P2 Backoff"], "acceptance": ["AC-2: Admins receive the file by mail"]},
        }})
    }

    #[test]
    fn a_paired_computers_inbox_and_answer_carry_no_open_work_of_a_run_that_is_not_done() {
        let mut inbox = serde_json::json!({"tasks": [not_done_task()]});
        super::without_local_task_details(&mut inbox);
        let mut answered = serde_json::json!({"task": not_done_task(), "resumed": true});
        super::without_local_task_details(&mut answered);
        for (reply, subject) in [
            (&inbox, &inbox["tasks"][0]["subject"]),
            (&answered, &answered["task"]["subject"]),
        ] {
            let text = reply.to_string();
            assert!(
                !text.contains("Admins receive") && !text.contains("Backoff"),
                "{text}"
            );
            assert_eq!(subject["kind"], "not_done");
            assert_eq!(
                subject["failed_checks"],
                serde_json::json!(["tasks", "acceptance"])
            );
        }
        assert_eq!(answered["resumed"], true);
        assert!(answered.get("tasks").is_none(), "{answered}");
    }

    /// The same holds for the raw tool results when a paired computer's prompt makes the
    /// Orchestrator read the inbox or a run's status.
    #[test]
    fn a_paired_devices_chat_reply_carries_no_open_work_the_orchestrator_read() {
        let check = serde_json::json!({"verdict": "not_finished", "checks": [
            {"id": "tasks", "ok": false, "reason": "Plan tasks not finished.", "open": ["P2 Backoff"]},
        ]});
        let mut reply = serde_json::json!({"reply": "One question waits.", "tool_results": [
            {"tool": "task.inbox", "status": "completed", "result": {"tasks": [not_done_task()]}},
            {"tool": "workflow.status", "status": "completed", "result": {
                "workflow_id": "wf-1",
                "requirements": {
                    "run_id": "req-1",
                    "status": "active",
                    "stage": "approve",
                    "document_state": "draft",
                    "document": "Confidential draft requirements body",
                    "wait": {"wait_id": "w1", "question": "Approve confidential draft?"},
                },
                "completion_check": check,
                "outputs": {
                    "completion_check": check,
                    "done_evidence": {"criteria": [
                        {"id": "AC-2", "text": "Admins receive the file by mail"},
                    ]},
                    "implement": {"pending_review": {"verdict": "request_changes", "evidence": {
                        "criteria": [{"id": "AC-2", "text": "Admins receive the file by mail"}],
                    }}},
                },
            }},
            {"tool": "workflow.list", "status": "completed", "result": {"workflows": [{"open": "kept"}]}},
        ]});
        super::without_local_proposals(&mut reply);
        let text = reply.to_string();
        assert!(
            !text.contains("Admins receive")
                && !text.contains("Backoff")
                && !text.contains("Confidential draft requirements body")
                && !text.contains("Approve confidential draft?"),
            "{text}"
        );
        let results = &reply["tool_results"];
        assert_eq!(
            results[0]["result"]["tasks"][0]["subject"]["failed_checks"],
            serde_json::json!(["tasks", "acceptance"])
        );
        let status = &results[1]["result"];
        assert_eq!(status["workflow_id"], "wf-1");
        for check in [
            &status["completion_check"],
            &status["outputs"]["completion_check"],
        ] {
            assert_eq!(check["verdict"], "not_finished");
            assert_eq!(check["checks"][0]["id"], "tasks");
            assert_eq!(check["checks"][0]["ok"], false);
        }
        assert!(status["outputs"].get("done_evidence").is_none(), "{status}");
        assert!(
            status["requirements"].get("document").is_none()
                && status["requirements"].get("wait").is_none(),
            "requirements.document and requirements.wait must be stripped: {status}"
        );
        assert_eq!(status["requirements"]["document_state"], "draft");
        assert_eq!(
            status["outputs"]["implement"]["pending_review"]["verdict"],
            "request_changes"
        );
        // Only the tools that read open work are filtered.
        assert_eq!(results[2]["result"]["workflows"][0]["open"], "kept");
    }

    #[test]
    fn a_paired_devices_chat_reply_carries_no_start_proposal_paths_or_commands() {
        let mut reply = serde_json::json!({
            "reply": "Ready to start.",
            "tool_results": [{
                "tool": "workflow.start",
                "status": "approval_required",
                "proposal_id": "prop-1",
                "flow_kind": "adl.issue-to-pr",
                "flow_title": "Fix and merge",
                "proposal": {
                    "repo_path": "/home/dev/secret-project",
                    "test_command": ["cargo", "test", "--canary"],
                    "lint_command": ["cargo", "clippy", "--canary"]
                }
            }]
        });
        super::without_local_proposals(&mut reply);
        let raw = reply.to_string();
        assert!(!raw.contains("secret-project"), "{raw}");
        assert!(!raw.contains("--canary"), "{raw}");
        assert!(reply["tool_results"][0].get("proposal").is_none());
        assert_eq!(reply["tool_results"][0]["proposal_id"], "prop-1");
        assert_eq!(reply["tool_results"][0]["flow_kind"], "adl.issue-to-pr");
    }
    mod route_selection;
    mod thread_read_fixture;
}
