//! Agent secret requests and "save secret to …".
//!
//! An agent asks for a secret (`orc.agent.secret.request`, MCP `tamma_request_secret`); the
//! user sees a private "Needs you" card in Tamma Desktop and types the value there (or points at
//! a 1Password item). Only the Desktop session can answer (`secret.request.answer`, behind the
//! user-session gate). The agent never sees the value. It receives exactly one of:
//!
//! * a single-use `secretRef` — held only in memory, accepted once by connector setup, account
//!   credential fields or `secret.store_to`, then gone;
//! * an owner-only (`0600`) file for exactly one command — deleted as soon as the tool call that
//!   uses it finishes, success or failure (and when the turn ends);
//! * nothing, when the request named a destination: Tamma saves the value there itself
//!   (`gh secret set NAME < stdin`, `wrangler secret put NAME < stdin`, the keychain, or a
//!   git-ignored project file) and the agent gets only the outcome.
//!
//! A one-hour limit and a sweep at start-up are safety nets only. Card and outcome events carry
//! metadata (label, target, name, who approved) — never the value; the event store's guard
//! refuses any payload that contains one.
//!
//! The design follows T3 Code's `apps/server/src/secrets/SecretRequests.ts` and the
//! `request_secret` MCP tool, rewritten for Tamma (no "paste in chat" path, event-driven
//! waiting instead of polling, deletion right after the one use).

pub(crate) mod targets;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{json, Value};
use tamma_core::{ErrorCode, EventType, NewEvent};
use tamma_secrets::{SecretInput, SecretRegistry, SecretValue};
use tamma_store::{AppendRequest, Store};

use targets::{Destination, Target};

/// Prefix of single-use refs handed to agents.
pub const REF_PREFIX: &str = "secret-ref:";
/// Safety net: an unused ref or delivery file is gone after an hour.
pub const MAX_LIFETIME: Duration = Duration::from_secs(60 * 60);
const DEFAULT_WAIT: Duration = Duration::from_secs(10 * 60);
const MAX_WAIT: Duration = Duration::from_secs(60 * 60);
const FINGERPRINTS_KEY: &str = "guard.fingerprints";

/// A plain, value-free failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretsError {
    pub code: ErrorCode,
    pub message: String,
}

impl SecretsError {
    fn invalid(m: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::InvalidParams,
            message: m.into(),
        }
    }
    fn not_found(m: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::NotFound,
            message: m.into(),
        }
    }
    fn conflict(m: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::Conflict,
            message: m.into(),
        }
    }
}

type Result<T> = std::result::Result<T, SecretsError>;

/// Who is asking, as the daemon registered them (never as the caller claims).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    /// `turn:<id>@<agent pid>` or `agent:<attempt>@<agent pid>`: the identity plus the agent
    /// process tree the call came from, so knowing a turn id is not enough to act for it.
    pub owner: String,
    /// The provider/agent process the caller runs under (single-use refs are bound to it).
    pub agent_root: Option<u32>,
    /// The live provider turn, when known (delivery files are tied to it).
    pub turn_id: Option<String>,
    pub project_id: Option<String>,
    pub project_root: Option<PathBuf>,
    pub role: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    #[serde(alias = "secretRef")]
    SecretRef,
    File,
}

#[derive(Debug, Clone)]
enum Kind {
    /// The value goes back to the agent as a ref or a file.
    Deliver(Delivery),
    /// The user types a value that Tamma saves to `Destination`.
    Save(Destination),
    /// The user approves saving a value the agent already holds as a ref.
    Approve(Destination),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Pending,
    Saved,
    Declined,
    Cancelled,
    TimedOut,
    Failed,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Status::Pending => "pending",
            Status::Saved => "saved",
            Status::Declined => "declined",
            Status::Cancelled => "cancelled",
            Status::TimedOut => "timed_out",
            Status::Failed => "failed",
        }
    }
}

struct Request {
    id: String,
    caller: Caller,
    client_request_id: Option<String>,
    label: String,
    reason: String,
    url: Option<String>,
    placeholder: Option<String>,
    kind: Kind,
    /// For a project file target: whether git already ignores it.
    file_ignored: Option<bool>,
    status: Status,
    /// The answer, until the waiting agent call turns it into a ref or a file.
    held: Option<SecretValue>,
    /// Value-free result shown to the agent.
    outcome: Option<Value>,
    /// The single delivery has been handed out.
    delivered: bool,
}

struct HeldRef {
    value: SecretValue,
    owner: String,
    agent_root: Option<u32>,
    expires: Instant,
}

/// Who is spending a single-use ref.
#[derive(Debug, Clone, Copy)]
pub enum Spender<'a> {
    /// The same request owner (`store_to`).
    Owner(&'a str),
    /// A call from inside this agent process tree (connector setup, account credentials).
    Agent(u32),
}

struct DeliveredFile {
    path: PathBuf,
    turn_id: Option<String>,
    owner: String,
    request_id: String,
    /// The tool call that uses it; the file is deleted when that call finishes.
    consumer: Option<String>,
    expires: Instant,
}

#[derive(Default)]
struct Inner {
    requests: HashMap<String, Request>,
    refs: HashMap<String, HeldRef>,
    files: Vec<DeliveredFile>,
}

/// The request service.
pub(crate) struct SecretRequests {
    inner: Mutex<Inner>,
    changed: tokio::sync::watch::Sender<u64>,
    files_dir: PathBuf,
    store: Store,
    registry: Arc<SecretRegistry>,
    runner: Arc<dyn targets::Runner>,
}

impl std::fmt::Debug for SecretRequests {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretRequests").finish_non_exhaustive()
    }
}

fn random_hex() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )[..32]
        .to_owned()
}

fn bounded(field: &str, v: &str, max: usize) -> Result<String> {
    let t = v.trim();
    if t.is_empty() || t.chars().count() > max || t.chars().any(|c| c.is_control() && c != '\n') {
        return Err(SecretsError::invalid(format!(
            "`{field}` must be 1-{max} characters"
        )));
    }
    Ok(t.to_owned())
}

/// `orc.agent.secret.request` parameters (flat, so the MCP tool maps 1:1).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestParams {
    pub label: String,
    pub reason: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub placeholder: Option<String>,
    #[serde(default)]
    pub delivery: Option<Delivery>,
    #[serde(default)]
    pub target: Option<Target>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub org: Option<String>,
    #[serde(default)]
    pub environment: Option<String>,
    #[serde(default)]
    pub worker: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub client_request_id: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

impl RequestParams {
    fn destination(&self) -> Result<Option<Destination>> {
        let Some(target) = self.target else {
            if self.name.is_some() || self.repo.is_some() || self.path.is_some() {
                return Err(SecretsError::invalid(
                    "give `target` to save the secret somewhere",
                ));
            }
            return Ok(None);
        };
        let d = Destination {
            target,
            name: self.name.clone().unwrap_or_default(),
            repo: self.repo.clone(),
            org: self.org.clone(),
            environment: self.environment.clone(),
            worker: self.worker.clone(),
            path: self.path.clone(),
        };
        d.validate().map_err(SecretsError::invalid)?;
        Ok(Some(d))
    }
}

/// `orc.agent.secret.store_to` parameters: save a value the agent holds as a single-use ref.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoreToParams {
    pub secret_ref: String,
    pub target: Target,
    pub name: String,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub org: Option<String>,
    #[serde(default)]
    pub environment: Option<String>,
    #[serde(default)]
    pub worker: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// `secret.request.answer` (Tamma Desktop only).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnswerParams {
    pub request_id: String,
    /// The value typed in the private card, or `{provider, reference}`.
    #[serde(default)]
    pub value: Option<SecretInput>,
    /// Approve saving a value the agent already holds.
    #[serde(default)]
    pub approve: bool,
    #[serde(default)]
    pub decline: bool,
    /// Also add the target file to `.gitignore` (a separate, approved action).
    #[serde(default)]
    pub add_to_gitignore: bool,
}

impl std::fmt::Debug for AnswerParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnswerParams")
            .field("request_id", &self.request_id)
            .field("value", &self.value)
            .finish_non_exhaustive()
    }
}

impl SecretRequests {
    pub fn new(
        files_dir: PathBuf,
        store: Store,
        registry: Arc<SecretRegistry>,
        runner: Arc<dyn targets::Runner>,
    ) -> Self {
        let (changed, _) = tokio::sync::watch::channel(0);
        let svc = Self {
            inner: Mutex::default(),
            changed,
            files_dir,
            store,
            registry,
            runner,
        };
        svc.startup_sweep();
        svc.load_fingerprints();
        svc
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn bump(&self) {
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// Delivery files never outlive the process: anything left from a previous run is removed.
    fn startup_sweep(&self) {
        // The folder is not listable in normal use; open it up just long enough to clear it.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ =
                std::fs::set_permissions(&self.files_dir, std::fs::Permissions::from_mode(0o700));
        }
        if let Ok(entries) = std::fs::read_dir(&self.files_dir) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    let _ = std::fs::remove_dir_all(&p);
                } else {
                    let _ = std::fs::remove_file(&p);
                }
            }
        }
        if self.files_dir.exists() {
            let _ = secure_dir(&self.files_dir);
        }
    }

    fn load_fingerprints(&self) {
        let loaded = self
            .registry
            .stored_reference(FINGERPRINTS_KEY)
            .and_then(|r| self.registry.resolve(&r))
            .ok()
            .and_then(|v| serde_json::from_str(v.expose()).ok());
        tamma_secrets::guard::install_fingerprints(loaded.unwrap_or_default());
    }

    /// Fingerprints live only in memory and this computer's keychain.
    fn save_fingerprint(&self, value: &SecretValue) {
        let json = tamma_secrets::guard::add_fingerprint(value.expose());
        if let Some(json) = json.and_then(|j| SecretValue::new(j).ok()) {
            if let Err(e) = self.registry.store(FINGERPRINTS_KEY, &json) {
                tracing::debug!(kind = ?e.kind, "secret fingerprints kept in memory only");
            }
        }
    }

    fn emit(&self, event_type: &str, project_id: Option<&str>, payload: Value) {
        let Ok(ty) = EventType::parse(event_type) else {
            return;
        };
        let mut ev = NewEvent::new(ty, payload);
        if let Some(p) = project_id.filter(|p| !p.is_empty()) {
            if let Ok(tagged) = ev.clone().with_tag("projectId", p) {
                ev = tagged;
            }
        }
        if let Err(e) = self.store.append(AppendRequest::events(vec![ev])) {
            tracing::warn!(code = ?e.code(), event_type, "secret request event not recorded");
        }
    }

    fn card_payload(r: &Request) -> Value {
        let (kind, delivery, destination) = match &r.kind {
            Kind::Deliver(d) => (
                "deliver",
                Some(match d {
                    Delivery::SecretRef => "secret_ref",
                    Delivery::File => "file",
                }),
                None,
            ),
            Kind::Save(d) => ("save", None, Some(d.summary())),
            Kind::Approve(d) => ("approve_save", None, Some(d.summary())),
        };
        json!({
            "request_id": r.id,
            "project_id": r.caller.project_id,
            "role": r.caller.role,
            "kind": kind,
            "label": r.label,
            "reason": r.reason,
            "url": r.url,
            "placeholder": r.placeholder,
            "delivery": delivery,
            "destination": destination,
            "file_ignored": r.file_ignored,
            "gitignore_action": (r.file_ignored == Some(false)).then_some(targets::GITIGNORE_ADD_KEY),
            "status": r.status.as_str(),
        })
    }

    fn open(&self, r: Request) -> String {
        let id = r.id.clone();
        let payload = Self::card_payload(&r);
        let project = r.caller.project_id.clone();
        self.lock().requests.insert(id.clone(), r);
        self.emit("SECRET.REQUEST.OPENED", project.as_deref(), payload);
        self.bump();
        id
    }

    fn close(&self, id: &str, status: Status) {
        let project = {
            let mut inner = self.lock();
            let Some(r) = inner.requests.get_mut(id) else {
                return;
            };
            if r.status != Status::Pending {
                return;
            }
            r.status = status;
            r.held = None;
            r.caller.project_id.clone()
        };
        self.emit(
            "SECRET.REQUEST.CLOSED",
            project.as_deref(),
            json!({"request_id": id, "project_id": project, "status": status.as_str()}),
        );
        self.bump();
    }

    fn file_ignored(caller: &Caller, d: &Destination) -> Result<Option<bool>> {
        if d.target != Target::File {
            return Ok(None);
        }
        let root = caller.project_root.as_deref().ok_or_else(|| {
            SecretsError::invalid("this agent is not working in a project folder")
        })?;
        targets::check_project_file(root, d.path.as_deref().unwrap_or_default())
            .map(Some)
            .map_err(SecretsError::invalid)
    }

    /// Creates (or, for the same `client_request_id`, finds) a card and waits for the answer.
    pub async fn request(&self, caller: Caller, p: RequestParams) -> Result<Value> {
        let label = bounded("label", &p.label, 120)?;
        let reason = bounded("reason", &p.reason, 2000)?;
        let url = match p.url.as_deref() {
            Some(u)
                if u.starts_with("https://")
                    && u.len() <= 2048
                    && !u.contains(char::is_whitespace) =>
            {
                Some(u.to_owned())
            }
            Some(_) => return Err(SecretsError::invalid("`url` must be an https link")),
            None => None,
        };
        let placeholder = p
            .placeholder
            .as_deref()
            .map(|v| bounded("placeholder", v, 120))
            .transpose()?;
        let destination = p.destination()?;
        if destination.is_some() && p.delivery.is_some() {
            return Err(SecretsError::invalid(
                "a secret saved to a destination is not delivered to the agent; leave out `delivery`",
            ));
        }
        let client = p
            .client_request_id
            .as_deref()
            .map(|c| bounded("client_request_id", c, 128))
            .transpose()?;
        let existing = client.as_ref().and_then(|c| {
            self.lock()
                .requests
                .values()
                .find(|r| r.caller.owner == caller.owner && r.client_request_id.as_ref() == Some(c))
                .map(|r| r.id.clone())
        });
        let id = match existing {
            Some(id) => id,
            None => {
                let file_ignored = match &destination {
                    Some(d) => Self::file_ignored(&caller, d)?,
                    None => None,
                };
                let kind = match destination {
                    Some(d) => Kind::Save(d),
                    None => Kind::Deliver(p.delivery.unwrap_or(Delivery::SecretRef)),
                };
                self.open(Request {
                    id: format!("sr_{}", random_hex()),
                    caller: caller.clone(),
                    client_request_id: client,
                    label,
                    reason,
                    url,
                    placeholder,
                    kind,
                    file_ignored,
                    status: Status::Pending,
                    held: None,
                    outcome: None,
                    delivered: false,
                })
            }
        };
        self.wait(&id, &caller.owner, p.timeout_ms).await
    }

    /// Saves a value the agent holds as a single-use ref, after the user approves the card.
    pub async fn store_to(&self, caller: Caller, p: StoreToParams) -> Result<Value> {
        let d = Destination {
            target: p.target,
            name: p.name,
            repo: p.repo,
            org: p.org,
            environment: p.environment,
            worker: p.worker,
            path: p.path,
        };
        d.validate().map_err(SecretsError::invalid)?;
        let file_ignored = Self::file_ignored(&caller, &d)?;
        let reason = p
            .reason
            .as_deref()
            .map(|r| bounded("reason", r, 2000))
            .transpose()?
            .unwrap_or_else(|| format!("Save {} to {}.", d.name, d.target.describe()));
        // Consumed now: the ref is single-use whatever the user decides.
        let value = self.consume_ref(&p.secret_ref, Spender::Owner(&caller.owner))?;
        let id = self.open(Request {
            id: format!("sr_{}", random_hex()),
            caller: caller.clone(),
            client_request_id: None,
            label: format!("Save {}", d.name),
            reason,
            url: None,
            placeholder: None,
            kind: Kind::Approve(d),
            file_ignored,
            status: Status::Pending,
            held: Some(value),
            outcome: None,
            delivered: false,
        });
        self.wait(&id, &caller.owner, p.timeout_ms).await
    }

    async fn wait(&self, id: &str, owner: &str, timeout_ms: Option<u64>) -> Result<Value> {
        let limit = timeout_ms
            .map(Duration::from_millis)
            .unwrap_or(DEFAULT_WAIT)
            .clamp(Duration::from_secs(1), MAX_WAIT);
        let deadline = tokio::time::Instant::now() + limit;
        let mut rx = self.changed.subscribe();
        loop {
            rx.borrow_and_update();
            if let Some(result) = self.result(id, owner)? {
                return Ok(result);
            }
            match tokio::time::timeout_at(deadline, rx.changed()).await {
                Ok(Ok(())) => continue,
                _ => {
                    self.close(id, Status::TimedOut);
                    return self
                        .result(id, owner)?
                        .ok_or_else(|| SecretsError::not_found("that request is gone"));
                }
            }
        }
    }

    /// The agent-facing result once the request is settled; `None` while pending.
    fn result(&self, id: &str, owner: &str) -> Result<Option<Value>> {
        let mut inner = self.lock();
        let Some(r) = inner.requests.get_mut(id) else {
            return Err(SecretsError::not_found("no such secret request"));
        };
        // An agent can only ever see its own requests.
        if r.caller.owner != owner {
            return Err(SecretsError::not_found("no such secret request"));
        }
        let note = |s: Status| match s {
            Status::Declined => "The user chose not to give this secret. Don't ask again.",
            Status::Cancelled => "The request ended with your turn.",
            Status::TimedOut => "No answer in time. Ask again only if it's still needed.",
            _ => "",
        };
        match r.status {
            Status::Pending => Ok(None),
            Status::Saved => match &r.kind {
                Kind::Deliver(delivery) => {
                    if r.delivered {
                        return Err(SecretsError::conflict(
                            "this secret was already handed out once; ask again if needed",
                        ));
                    }
                    let Some(value) = r.held.take() else {
                        return Err(SecretsError::conflict("the secret is no longer available"));
                    };
                    r.delivered = true;
                    let caller = r.caller.clone();
                    let request_id = r.id.clone();
                    match delivery {
                        Delivery::SecretRef => {
                            let key = random_hex();
                            inner.refs.insert(
                                key.clone(),
                                HeldRef {
                                    value,
                                    owner: caller.owner,
                                    agent_root: caller.agent_root,
                                    expires: Instant::now() + MAX_LIFETIME,
                                },
                            );
                            Ok(Some(json!({
                                "request_id": request_id,
                                "status": "saved",
                                "secret_ref": format!("{REF_PREFIX}{key}"),
                                "note": "Single use. Pass it to a Tamma tool that accepts secret_ref (connector setup, account credentials, store_to). You never see the value.",
                            })))
                        }
                        Delivery::File => {
                            let path = self
                                .write_delivery(value, caller.turn_id.is_some())
                                .map_err(|_| {
                                    SecretsError::conflict(
                                        "the secret could not be written to a private file",
                                    )
                                })?;
                            inner.files.push(DeliveredFile {
                                path: path.clone(),
                                turn_id: caller.turn_id,
                                owner: caller.owner,
                                request_id: request_id.clone(),
                                consumer: None,
                                expires: Instant::now() + MAX_LIFETIME,
                            });
                            Ok(Some(json!({
                                "request_id": request_id,
                                "status": "saved",
                                "file": path,
                                "note": "Owner-only file for exactly ONE command, read through stdin, e.g. `gh secret set NAME < FILE`. Never print it. It can be read once and is deleted as soon as that command has read it or finishes.",
                            })))
                        }
                    }
                }
                Kind::Save(d) | Kind::Approve(d) => Ok(Some(json!({
                    "request_id": r.id,
                    "status": "saved",
                    "target": d.target.as_str(),
                    "name": d.name,
                    "details": r.outcome,
                }))),
            },
            Status::Failed => Ok(Some(json!({
                "request_id": r.id,
                "status": "failed",
                "message": r.outcome.as_ref().and_then(|o| o["message"].as_str()).unwrap_or("The secret could not be saved."),
            }))),
            s => Ok(Some(
                json!({"request_id": r.id, "status": s.as_str(), "note": note(s)}),
            )),
        }
    }

    /// Delivers a value for exactly one read.
    ///
    /// On Unix it is an owner-only (`0600`) named pipe: the value is never on disk, the first
    /// command that opens it reads it, and the pipe is deleted the moment that read ends —
    /// success or failure, with or without a live turn. On Windows it is an owner-only file,
    /// only for a live turn (deleted when the consuming tool call finishes).
    fn write_delivery(&self, value: SecretValue, has_turn: bool) -> std::io::Result<PathBuf> {
        secure_dir(&self.files_dir)?;
        // Each delivery gets its own folder with an unguessable 128-bit name, inside a parent
        // other processes cannot list, so nothing can find the pipe to race the agent for it.
        let folder = self.files_dir.join(random_hex());
        create_private_dir(&folder)?;
        let path = folder.join(random_hex());
        #[cfg(unix)]
        {
            let _ = has_turn;
            if let Err(e) = fifo::create(&path) {
                remove(&path);
                return Err(e);
            }
            fifo::serve(path.clone(), value, Instant::now() + MAX_LIFETIME);
            Ok(path)
        }
        #[cfg(windows)]
        {
            // No named pipes on the file system here: a file only for a live turn, with an
            // explicit owner-only DACL set before the value is written, deleted when the one
            // consuming tool call finishes.
            if !has_turn {
                remove(&path);
                return Err(std::io::Error::other(
                    "file delivery needs a live turn on Windows",
                ));
            }
            let write = || -> std::io::Result<()> {
                let mut f = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)?;
                tamma_connectors::vault::restrict_owner_only(&path, false)?;
                std::io::Write::write_all(&mut f, value.expose().as_bytes())?;
                f.sync_all()
            };
            if let Err(e) = write() {
                remove(&path);
                return Err(e);
            }
            Ok(path)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (value, has_turn);
            remove(&path);
            Err(std::io::Error::other("file delivery is not available here"))
        }
    }

    /// Pending cards for Tamma Desktop (metadata only).
    pub fn list(&self) -> Value {
        let inner = self.lock();
        let mut cards: Vec<&Request> = inner
            .requests
            .values()
            .filter(|r| r.status == Status::Pending)
            .collect();
        cards.sort_by(|a, b| a.id.cmp(&b.id));
        json!({"requests": cards.iter().map(|r| Self::card_payload(r)).collect::<Vec<_>>()})
    }

    /// Tamma Desktop answers a card. Blocking: saves may run `gh` / `wrangler`.
    pub fn answer(&self, p: AnswerParams) -> Result<Value> {
        let (kind, caller, held, file_ignored) = {
            let mut inner = self.lock();
            let r = inner
                .requests
                .get_mut(&p.request_id)
                .ok_or_else(|| SecretsError::not_found("no such secret request"))?;
            if r.status != Status::Pending {
                return Err(SecretsError::conflict(
                    "this request was already answered or closed",
                ));
            }
            (
                r.kind.clone(),
                r.caller.clone(),
                r.held.clone(),
                r.file_ignored,
            )
        };
        if p.decline {
            self.close(&p.request_id, Status::Declined);
            return Ok(json!({"request_id": p.request_id, "status": "declined"}));
        }
        let typed = || -> Result<SecretValue> {
            let input = p.value.as_ref().ok_or_else(|| {
                SecretsError::invalid("type the secret or choose where it is kept")
            })?;
            self.registry
                .resolve_input(input)
                .map_err(|e| SecretsError::invalid(e.message))
        };
        let (value, destination) = match kind {
            Kind::Deliver(_) => {
                let value = typed()?;
                let mut inner = self.lock();
                if let Some(r) = inner.requests.get_mut(&p.request_id) {
                    if r.status == Status::Pending {
                        r.held = Some(value);
                        r.status = Status::Saved;
                    }
                }
                drop(inner);
                self.emit(
                    "SECRET.REQUEST.CLOSED",
                    caller.project_id.as_deref(),
                    json!({"request_id": p.request_id, "project_id": caller.project_id, "status": "saved", "approved_by": "you"}),
                );
                self.bump();
                return Ok(json!({"request_id": p.request_id, "status": "saved"}));
            }
            Kind::Save(d) => (typed()?, d),
            Kind::Approve(d) => {
                if !p.approve {
                    return Err(SecretsError::invalid(
                        "approve or decline saving this secret",
                    ));
                }
                let v = held
                    .ok_or_else(|| SecretsError::conflict("the secret is no longer available"))?;
                (v, d)
            }
        };
        if file_ignored == Some(false) && !p.add_to_gitignore {
            return Err(SecretsError::invalid(
                "that file is not ignored by git; allow adding it to .gitignore, or decline",
            ));
        }
        let ctx = targets::Context {
            registry: &self.registry,
            runner: self.runner.as_ref(),
            project_root: caller.project_root.as_deref(),
            add_to_gitignore: p.add_to_gitignore,
        };
        let outcome = targets::store(&destination, &value, &ctx);
        let (status, details) = match &outcome {
            Ok(details) => {
                self.save_fingerprint(&value);
                (Status::Saved, details.clone())
            }
            Err(message) => (Status::Failed, json!({"message": message})),
        };
        drop(value);
        {
            let mut inner = self.lock();
            if let Some(r) = inner.requests.get_mut(&p.request_id) {
                r.status = status;
                r.held = None;
                r.outcome = Some(details);
            }
        }
        let event = if status == Status::Saved {
            "SECRET.STORE.COMPLETED"
        } else {
            "SECRET.STORE.FAILED"
        };
        self.emit(
            event,
            caller.project_id.as_deref(),
            json!({
                "request_id": p.request_id,
                "project_id": caller.project_id,
                "target": destination.target.as_str(),
                "name": destination.name,
                "action": destination.target.action_key(),
                "approved_by": "you",
                "status": if status == Status::Saved { "set" } else { "failed" },
            }),
        );
        self.bump();
        match outcome {
            Ok(_) => Ok(json!({"request_id": p.request_id, "status": "saved"})),
            Err(message) => {
                Ok(json!({"request_id": p.request_id, "status": "failed", "message": message}))
            }
        }
    }

    /// Takes a single-use ref. Only the agent it was issued to can spend it.
    pub fn consume_ref(&self, secret_ref: &str, spender: Spender<'_>) -> Result<SecretValue> {
        let key = secret_ref
            .strip_prefix(REF_PREFIX)
            .filter(|k| k.len() == 32 && k.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| SecretsError::invalid("that secret_ref is not valid"))?;
        let mut inner = self.lock();
        let gone = || {
            SecretsError::not_found(
                "that secret_ref was already used or has expired; ask the user again",
            )
        };
        let held = inner.refs.get(key).ok_or_else(gone)?;
        let allowed = match spender {
            Spender::Owner(o) => o == held.owner,
            Spender::Agent(root) => held.agent_root == Some(root),
        };
        if !allowed {
            return Err(gone());
        }
        let held = inner.refs.remove(key).ok_or_else(gone)?;
        if held.expires < Instant::now() {
            return Err(gone());
        }
        Ok(held.value)
    }

    /// Replaces every `{"secret_ref": "secret-ref:…"}` object in `params` with the value, consuming
    /// each ref once. Used only for connector setup and account credential fields.
    pub fn rewrite_refs(&self, params: &mut Value, agent_root: u32) -> Result<()> {
        match params {
            Value::Object(m) => {
                if m.len() == 1 {
                    if let Some(r) = m.get("secret_ref").and_then(Value::as_str) {
                        let value = self.consume_ref(r, Spender::Agent(agent_root))?;
                        *params = Value::String(value.expose().to_owned());
                        return Ok(());
                    }
                }
                for v in m.values_mut() {
                    self.rewrite_refs(v, agent_root)?;
                }
                Ok(())
            }
            Value::Array(a) => a
                .iter_mut()
                .try_for_each(|v| self.rewrite_refs(v, agent_root)),
            _ => Ok(()),
        }
    }

    /// The agent is done with a request early: its file or ref is deleted now.
    pub fn release(&self, owner: &str, request_id: &str) -> Result<Value> {
        let mut inner = self.lock();
        let ok = inner
            .requests
            .get(request_id)
            .is_some_and(|r| r.caller.owner == owner);
        if !ok {
            return Err(SecretsError::not_found("no such secret request"));
        }
        let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut inner.files)
            .into_iter()
            .partition(|f| f.request_id == request_id);
        inner.files = kept;
        for f in gone {
            remove(&f.path);
        }
        Ok(json!({"released": true}))
    }

    /// Deletes expired refs and files (safety net).
    pub fn sweep(&self) {
        retry_stuck();
        let now = Instant::now();
        let mut inner = self.lock();
        inner.refs.retain(|_, r| r.expires > now);
        let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut inner.files)
            .into_iter()
            .partition(|f| f.expires <= now);
        inner.files = kept;
        for f in gone {
            remove(&f.path);
        }
    }

    /// Every pending card and held ref of an agent that stopped (`base` is `turn:<id>`).
    fn agent_stopped(&self, base: &str) {
        let prefix = format!("{base}@");
        let ours = |o: &str| o == base || o.starts_with(&prefix);
        let pending: Vec<String> = {
            let mut inner = self.lock();
            inner.refs.retain(|_, r| !ours(&r.owner));
            let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut inner.files)
                .into_iter()
                .partition(|f| ours(&f.owner));
            inner.files = kept;
            for f in gone {
                remove(&f.path);
            }
            inner
                .requests
                .values()
                .filter(|r| ours(&r.caller.owner) && r.status == Status::Pending)
                .map(|r| r.id.clone())
                .collect()
        };
        for id in pending {
            self.close(&id, Status::Cancelled);
        }
    }

    /// Test hook: shortens every live lifetime to `d`.
    #[cfg(test)]
    fn age(&self, d: Duration) {
        let mut inner = self.lock();
        let past = Instant::now().checked_sub(d).unwrap_or_else(Instant::now);
        for r in inner.refs.values_mut() {
            r.expires = past;
        }
        for f in &mut inner.files {
            f.expires = past;
        }
    }
}

impl tamma_providers::turns::ToolCallObserver for SecretRequests {
    fn started(&self, turn_id: &str, call_id: &str, input: &Value) {
        let mut inner = self.lock();
        for f in inner.files.iter_mut() {
            if f.consumer.is_none()
                && f.turn_id.as_deref() == Some(turn_id)
                && input_mentions_path(input, &f.path)
            {
                f.consumer = Some(call_id.to_owned());
            }
        }
    }

    fn completed(&self, turn_id: &str, call_id: &str) {
        let mut inner = self.lock();
        let (gone, kept): (Vec<_>, Vec<_>) =
            std::mem::take(&mut inner.files).into_iter().partition(|f| {
                f.turn_id.as_deref() == Some(turn_id) && f.consumer.as_deref() == Some(call_id)
            });
        inner.files = kept;
        for f in gone {
            remove(&f.path);
        }
    }

    fn turn_finished(&self, turn_id: &str) {
        self.agent_stopped(&format!("turn:{turn_id}"));
        let mut inner = self.lock();
        let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut inner.files)
            .into_iter()
            .partition(|f| f.turn_id.as_deref() == Some(turn_id));
        inner.files = kept;
        for f in gone {
            remove(&f.path);
        }
    }
}

/// Deletes a delivery and its private folder.
/// Folds a path for comparison: `/` and `\\` are the same separator, and on Windows (whose
/// file names are case-insensitive) letters are compared without case.
fn path_key(raw: &str) -> String {
    let unified = raw.replace('\\', "/");
    if cfg!(windows) {
        unified.to_lowercase()
    } else {
        unified
    }
}

/// Whether any string in a tool call's input names `path`. Strings are compared decoded (not
/// as serialized JSON, where every Windows `\\` is escaped and would never match).
fn input_mentions_path(input: &Value, path: &Path) -> bool {
    let wanted = path_key(&path.to_string_lossy());
    fn any(v: &Value, f: &dyn Fn(&str) -> bool) -> bool {
        match v {
            Value::String(s) => f(s),
            Value::Array(a) => a.iter().any(|x| any(x, f)),
            Value::Object(m) => m.values().any(|x| any(x, f)),
            _ => false,
        }
    }
    any(input, &|s| path_key(s).contains(&wanted))
}

/// Deliveries whose deletion failed; retried by every sweep (and cleared at start-up).
fn stuck() -> &'static Mutex<Vec<PathBuf>> {
    static STUCK: std::sync::OnceLock<Mutex<Vec<PathBuf>>> = std::sync::OnceLock::new();
    STUCK.get_or_init(Mutex::default)
}

/// One delete attempt. On Windows a read-only attribute is cleared first (it would make the
/// delete fail with access denied).
fn delete_once(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            let _ = std::fs::set_permissions(path, perms);
        }
    }
    match std::fs::remove_file(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Deletes a delivery and its private folder, retrying briefly (a just-finished command may
/// still be closing it). A delivery that still can't be deleted is recorded (metadata only) and
/// retried by every sweep; the start-up sweep is the final backstop.
fn remove(path: &Path) {
    let mut result = delete_once(path);
    for attempt in 1..=4u32 {
        if result.is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25 * u64::from(attempt)));
        result = delete_once(path);
    }
    match result {
        Ok(()) => {
            if let Some(folder) = path.parent() {
                let _ = std::fs::remove_dir(folder);
            }
        }
        Err(e) => {
            // Metadata only: the folder name is random and carries nothing about the secret.
            let folder = path
                .parent()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            tracing::warn!(
                delivery = %folder,
                os_error = ?e.raw_os_error(),
                kind = ?e.kind(),
                "a secret delivery file could not be deleted; retrying on every sweep and at start-up"
            );
            let mut list = stuck().lock().unwrap_or_else(|p| p.into_inner());
            if !list.iter().any(|p| p == path) {
                list.push(path.to_path_buf());
            }
        }
    }
}

/// Retries deliveries whose deletion failed earlier.
fn retry_stuck() {
    let pending: Vec<PathBuf> =
        std::mem::take(&mut *stuck().lock().unwrap_or_else(|p| p.into_inner()));
    for path in pending {
        remove(&path);
    }
}

/// Read-once named pipes for file delivery.
#[cfg(unix)]
mod fifo {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use rustix::fs::{Mode, OFlags};
    use tamma_secrets::SecretValue;

    pub(super) fn create(path: &Path) -> std::io::Result<()> {
        nix::unistd::mkfifo(
            path,
            nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
        )?;
        Ok(())
    }

    /// Waits (off the async runtime) for the one reader, writes the value, then deletes the
    /// pipe. Ends early when the pipe is removed (release, turn end, sweep) or at `deadline`.
    /// How long the one reader has to take the value once it opened the pipe.
    const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

    pub(super) fn serve(path: PathBuf, value: SecretValue, deadline: Instant) {
        std::thread::spawn(move || {
            let fd = loop {
                if Instant::now() >= deadline || std::fs::symlink_metadata(&path).is_err() {
                    super::remove(&path);
                    return;
                }
                match rustix::fs::open(
                    &path,
                    OFlags::WRONLY | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOFOLLOW,
                    Mode::empty(),
                ) {
                    Ok(fd) => break fd,
                    Err(rustix::io::Errno::NXIO) | Err(rustix::io::Errno::INTR) => {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(_) => {
                        super::remove(&path);
                        return;
                    }
                }
            };
            // One reader has it open: no one else can get the value after this.
            super::remove(&path);
            // The reader must take the value promptly; a stalled reader gets nothing more.
            let write_deadline = Instant::now() + WRITE_TIMEOUT;
            let mut rest = value.expose().as_bytes();
            while !rest.is_empty() && Instant::now() < write_deadline {
                match rustix::io::write(&fd, rest) {
                    Ok(n) => rest = &rest[n..],
                    Err(rustix::io::Errno::AGAIN) | Err(rustix::io::Errno::INTR) => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
    }
}

/// The delivery parent: owner may enter and create (`0300`) but nobody can list it.
#[cfg(unix)]
fn secure_dir(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o300))
}

#[cfg(windows)]
fn secure_dir(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    tamma_connectors::vault::restrict_owner_only(path, true)
}

#[cfg(not(any(unix, windows)))]
fn secure_dir(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)
}

/// One delivery's own folder (`0700`, owner-only).
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(windows)]
    tamma_connectors::vault::restrict_owner_only(path, true)?;
    Ok(())
}

#[cfg(test)]
mod tests;
