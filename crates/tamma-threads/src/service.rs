//! The [`Threads`] service object the daemon owns.
//!
//! Every JSON method runs synchronously on a daemon blocking thread. Domain rows, receipts and
//! their DCB events commit together in one `BEGIN IMMEDIATE` transaction and are then drained
//! to the event store. Side effects (provider turns, worktree checkouts and removals, config
//! file writes) always happen **after** the transaction recording the intent commits.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use tamma_core::ErrorCode;

use crate::error::{codes, Result, ThreadsError};
use crate::events::{self, EventSink};
use crate::import::TrustedKey;
use crate::providers::{NoProviders, ProviderPort};

/// The Action Catalog port (the daemon wires the D4 autonomy policy in). Returns
/// `automated`, `human` or `denied`.
pub trait Governance: Send + Sync + std::fmt::Debug {
    fn decide(&self, action_key: &str) -> &'static str;

    /// Whether work may start without a person asking (the automation tutorial is finished).
    /// While it is not, restart recovery and agent-to-agent messages leave threads waiting.
    fn automation_on(&self) -> bool {
        true
    }
}

/// Why a thread waits while the automation tutorial is unfinished (shown on the thread).
pub(crate) const TUTORIAL_WAIT: &str =
    "automation is off until you finish the automation tutorial; send a message to continue";

/// Default: only the catalog's own governance floors apply.
#[derive(Debug, Default, Clone, Copy)]
pub struct CatalogGovernance;

impl Governance for CatalogGovernance {
    fn decide(&self, _action_key: &str) -> &'static str {
        "automated"
    }
}

/// Test-only crash injection points.
pub const FAULT_POINTS: &[&str] = &[
    // Commit a child notice but "crash" before the parent wake is processed.
    "wake.before_process",
    // Commit an attempt intent but "crash" before the provider turn runs.
    "drive.before_turn",
    // Right before dispatching the provider turn (after begin_attempt and workspace setup,
    // before ActiveTurnRegistry registers the turn): callback point for cancel-race tests.
    "drive.before_provider",
    // Commit a child's checkout intent but "crash" before the checkout is made.
    "checkout.before",
    // Between the worktree flow's check of a recorded repository and the checkout made from
    // it (a callback point: see [`Faults::on`]).
    "checkout.after_recheck",
    // After agent messaging is worked out for a thread and before the transaction that relies
    // on it (a callback point: see [`Faults::on`]).
    "messaging.after_read",
    // During startup recovery, after checkout reconciliation succeeds and right before the
    // terminal shared scratch sweep runs (a callback point: see [`Faults::on`]).
    "recover.before_scratch_sweep",
];

/// A callback run when its fault point is passed.
pub type FaultHook = Arc<dyn Fn() + Send + Sync>;

/// Armed fault points (each hit consumes one arm), and callbacks run at a point.
#[derive(Default)]
pub struct Faults {
    armed: Mutex<HashMap<String, u32>>,
    hooks: Mutex<HashMap<String, FaultHook>>,
}

impl std::fmt::Debug for Faults {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Faults")
            .field("armed", &self.armed)
            .finish_non_exhaustive()
    }
}

impl Faults {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn arm(&self, point: &str, times: u32) {
        self.armed
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(point.to_owned(), times);
    }

    /// Runs `hook` each time `point` is passed (tests: something changes at that moment).
    pub fn on(&self, point: &str, hook: FaultHook) {
        self.hooks
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(point.to_owned(), hook);
    }

    /// Passes `point`: runs its callback, if a test set one.
    pub(crate) fn pass(&self, point: &str) {
        let hook = self
            .hooks
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(point)
            .cloned();
        if let Some(hook) = hook {
            hook();
        }
    }

    pub(crate) fn hit(&self, point: &str) -> bool {
        let mut map = self.armed.lock().unwrap_or_else(|p| p.into_inner());
        match map.get_mut(point) {
            Some(n) if *n > 0 => {
                *n -= 1;
                true
            }
            _ => false,
        }
    }
}

/// Starts a background drive of one thread (the daemon wires a blocking-pool spawner).
pub type Kicker = Arc<dyn Fn(String) + Send + Sync>;

/// Thread runtime settings.
#[derive(Clone)]
pub struct ThreadsConfig {
    /// `TAMMA_HOME/threads` (holds `threads.sqlite` and scratch workspaces).
    pub root: PathBuf,
    /// The global config layer root (`~/.tamma`, i.e. `TAMMA_HOME`).
    pub global_dir: Option<PathBuf>,
    pub providers: Arc<dyn ProviderPort>,
    /// Git worktree service for `worktree` isolation; `None` disables it.
    pub workspace: Option<Arc<tamma_git::Workspace>>,
    pub governance: Arc<dyn Governance>,
    /// Kick queued work onto a background drive automatically (`false` = explicit
    /// `thread.drive`, used for deterministic step-through and tests).
    pub auto_drive: bool,
    /// Trusted exporter keys for `tamma-local-export-v1` archives.
    pub trusted_import_keys: Vec<TrustedKey>,
    pub faults: Arc<Faults>,
    /// The worktree flow's plan, which the flow loader checked; `None` (nothing in the app
    /// hands one over yet) keeps the checkout code below it.
    pub worktree_flow: Option<tamma_workflows::worktree_flow::Plan>,
}

impl std::fmt::Debug for ThreadsConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThreadsConfig")
            .field("root", &self.root)
            .field("auto_drive", &self.auto_drive)
            .field("trusted_import_keys", &self.trusted_import_keys.len())
            .finish_non_exhaustive()
    }
}

impl ThreadsConfig {
    pub fn new(root: PathBuf) -> Self {
        ThreadsConfig {
            root,
            global_dir: None,
            providers: Arc::new(NoProviders),
            workspace: None,
            governance: Arc::new(CatalogGovernance),
            auto_drive: true,
            trusted_import_keys: Vec::new(),
            faults: Faults::new(),
            worktree_flow: None,
        }
    }

    /// `TAMMA_HOME/threads`, with `TAMMA_HOME` as the global config layer and trusted import
    /// keys read from `TAMMA_HOME/import-trust.toml` when present.
    pub fn for_state_root(root: &tamma_core::StateRoot) -> Self {
        let mut cfg = Self::new(root.path().join("threads"));
        cfg.global_dir = Some(root.path().to_path_buf());
        cfg.trusted_import_keys =
            crate::import::load_trust_file(&root.path().join("import-trust.toml"));
        cfg
    }
}

/// Methods served by the thread runtime.
pub const METHODS: &[&str] = &[
    "import.legacy_v1",
    "import.status",
    "import.reauth.complete",
    "project.add",
    "project.remove",
    "project.rename",
    "project.git_status",
    "project.git_programs.get",
    "project.git_programs.answer",
    "project.claude_extensions.get",
    "project.claude_extensions.answer",
    "project.git_init",
    "project.repos.list",
    "project.repos.add",
    "project.repos.remove",
    "project.jev_reasoning.get",
    "project.jev_reasoning.set",
    "thread.create",
    "thread.list",
    "thread.get",
    "thread.messages",
    "thread.wait",
    "thread.tree",
    "thread.delegate",
    "thread.panel",
    "thread.steer",
    "thread.queue",
    "thread.send",
    "thread.interrupt",
    "thread.respond",
    "thread.cancel",
    "thread.merge_back",
    "thread.capabilities",
    "thread.switch_provider",
    "thread.drive",
    "config.resolve",
    "config.layers",
    "config.validate",
    "config.set_local",
    "config.reset_section",
    "config.provenance",
    "config.mounts",
    "config.prompts",
    "config.prompt",
    "config.prompt_set",
    "config.prompt_reset",
];

pub(crate) type LiveSteer = (String, std::sync::mpsc::Sender<()>);

/// Active turn holds on a `shared` thread's private scratch folder: while `active > 0`,
/// cancellation/terminal cleanup marks `remove_pending` and defers deletion until the last
/// active turn releases its guard.
#[derive(Debug, Default)]
pub(crate) struct SharedScratchHold {
    pub active: usize,
    pub remove_pending: bool,
    pub worktree_id: Option<String>,
}

/// Active turn holds on a managed worktree: while `active > 0` (either the worktree's own turn
/// or a `shared` child running inside it), cancellation defers deleting the worktree and its
/// scratch hierarchy until the last active user releases its lease.
#[derive(Debug, Default)]
pub(crate) struct WorktreeHold {
    pub active: usize,
    pub remove_pending: bool,
}

/// The thread runtime.
pub struct Threads {
    pub(crate) cfg: ThreadsConfig,
    pub(crate) conn: Arc<Mutex<Connection>>,
    pub(crate) steer_channels: Mutex<HashMap<String, std::sync::mpsc::Sender<LiveSteer>>>,
    pub(crate) shared_scratch_holds: Mutex<HashMap<String, SharedScratchHold>>,
    pub(crate) worktree_holds: Mutex<HashMap<String, WorktreeHold>>,
    pub(crate) changed: std::sync::Condvar,
    sink: EventSink,
    flush_lock: Mutex<()>,
    pub(crate) driving: Mutex<HashMap<String, bool>>,
    kicker: Mutex<Option<Kicker>>,
    /// Serializes config file writes (local.toml) per daemon.
    pub(crate) config_lock: Mutex<()>,
    /// This computer's device id, for approvals answered here (installed by the host).
    local_device: Mutex<Option<tamma_core::origin::LocalDeviceId>>,
    /// Verified prompts loaded from the R2 store (installed by the host from `FlowStore`).
    pub(crate) store_prompts: Mutex<Arc<tamma_workflows::flow_store::LoadedPrompts>>,
    /// The `<role>/<action>\0<reason>` of each general-prompt fallback logged so far.
    pub(crate) fallback_logged: Mutex<std::collections::BTreeSet<String>>,
}

impl std::fmt::Debug for Threads {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Threads")
            .field("root", &self.cfg.root)
            .finish_non_exhaustive()
    }
}

pub(crate) fn parse<T: DeserializeOwned>(raw: Value) -> Result<T> {
    let raw = if raw.is_null() { json!({}) } else { raw };
    serde_json::from_value(raw).map_err(|e| ThreadsError::invalid(format!("invalid params: {e}")))
}

/// Canonical request digest for receipts.
pub(crate) fn digest(v: &Value) -> String {
    tamma_workflows::canonical::content_digest(v)
}

/// A short, non-reversible label for a local path (events never carry paths).
pub(crate) fn path_label(p: &Path) -> String {
    crate::config::sha256_hex(p.to_string_lossy().as_bytes())[..12].to_owned()
}

/// Canonicalizes a caller-supplied directory.
pub(crate) fn canonical_dir(raw: &str, what: &str) -> Result<PathBuf> {
    let p = PathBuf::from(raw);
    if !p.is_absolute() {
        return Err(ThreadsError::invalid(format!(
            "{what} must be an absolute path"
        )));
    }
    let c = tamma_core::paths::canonicalize(&p)
        .map_err(|_| ThreadsError::invalid(format!("{what} does not exist")))?;
    if !c.is_dir() {
        return Err(ThreadsError::invalid(format!("{what} is not a directory")));
    }
    Ok(c)
}

impl Threads {
    pub fn open(cfg: ThreadsConfig, sink: EventSink) -> Result<Self> {
        std::fs::create_dir_all(&cfg.root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&cfg.root, std::fs::Permissions::from_mode(0o700));
        }
        let conn = crate::db::open(&cfg.root.join("threads.sqlite"))?;
        Ok(Threads {
            cfg,
            conn: Arc::new(Mutex::new(conn)),
            steer_channels: Mutex::default(),
            shared_scratch_holds: Mutex::default(),
            worktree_holds: Mutex::default(),
            changed: Default::default(),
            sink,
            flush_lock: Mutex::new(()),
            driving: Mutex::default(),
            kicker: Mutex::new(None),
            config_lock: Mutex::new(()),
            local_device: Mutex::new(None),
            store_prompts: Mutex::default(),
            fallback_logged: Mutex::default(),
        })
    }

    /// Updates the verified R2 prompt store snapshot backing Settings and local prompt resolution.
    pub fn set_store_prompts(&self, loaded: tamma_workflows::flow_store::LoadedPrompts) {
        *self.store_prompts.lock().unwrap_or_else(|p| p.into_inner()) = Arc::new(loaded);
    }

    /// Current verified R2 prompt store snapshot.
    pub fn store_prompts(&self) -> Arc<tamma_workflows::flow_store::LoadedPrompts> {
        self.store_prompts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Installs how to read this computer's device id, recorded with approvals answered here.
    pub fn set_local_device(&self, local: tamma_core::origin::LocalDeviceId) {
        *self.local_device.lock().unwrap_or_else(|p| p.into_inner()) = Some(local);
    }

    /// The device an action by `principal` came from (see [`tamma_core::origin::device_of`]).
    pub(crate) fn device_of(&self, principal: &str) -> Option<String> {
        let local = self
            .local_device
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        tamma_core::origin::device_of(principal, local.as_ref())
    }

    pub fn handles(method: &str) -> bool {
        METHODS.contains(&method)
    }

    /// Wires the background drive spawner.
    pub fn set_kicker(&self, kicker: Kicker) {
        *self.kicker.lock().unwrap_or_else(|p| p.into_inner()) = Some(kicker);
    }

    pub fn config(&self) -> &ThreadsConfig {
        &self.cfg
    }

    /// Dispatches one JSON-RPC method.
    pub fn call(&self, method: &str, principal: &str, raw: Value) -> Result<Value> {
        if raw
            .get("agent_token")
            .is_some_and(|token| !token.is_string())
        {
            return Err(ThreadsError::invalid("agent_token must be a string"));
        }
        match method {
            "import.legacy_v1" => self.import_legacy_v1(raw),
            "import.status" => self.import_status(raw),
            "import.reauth.complete" => self.import_reauth_complete(raw),
            "project.add" | "project.remove" | "project.rename" => self.project_change(method, raw),
            "project.git_status" => self.project_git_status(raw),
            "project.git_programs.get" => self.project_git_programs(raw),
            "project.git_programs.answer" => self.project_git_programs_answer(raw),
            "project.claude_extensions.get" => self.project_claude_extensions(raw),
            "project.claude_extensions.answer" => self.project_claude_extensions_answer(raw),
            "project.git_init" => self.project_git_init(raw, principal),
            "project.repos.list" => self.project_repos_list(raw),
            "project.repos.add" => self.project_repos_add(raw),
            "project.repos.remove" => self.project_repos_remove(raw),
            "project.jev_reasoning.get" => self.project_jev_reasoning_get(raw),
            "project.jev_reasoning.set" => self.project_jev_reasoning_set(raw),
            "thread.create" => self.thread_create(raw, principal),
            "thread.list" => self.thread_list(raw),
            "thread.wait" => self.thread_wait(raw),
            "thread.messages" => self.thread_messages(raw),
            "thread.get" => self.thread_get(raw),
            "thread.tree" => self.thread_tree(raw),
            "thread.delegate" => self.thread_delegate(raw, principal),
            "thread.panel" => self.thread_panel(raw, principal),
            "thread.steer" => self.thread_steer(raw),
            "thread.queue" => self.thread_queue(raw),
            "thread.send" => self.thread_send(raw),
            "thread.interrupt" => self.thread_interrupt(raw),
            "thread.respond" => self.thread_respond(raw, principal),
            "thread.cancel" => self.thread_cancel(raw, principal),
            "thread.merge_back" => self.thread_merge_back(raw),
            "thread.capabilities" => self.thread_capabilities(raw),
            "thread.switch_provider" => self.thread_switch_provider(raw),
            "thread.drive" => self.thread_drive(raw),
            "config.resolve" => self.config_resolve(raw),
            "config.layers" => self.config_layers(raw),
            "config.validate" => self.config_validate(raw),
            "config.set_local" => self.config_set_local(raw),
            "config.reset_section" => self.config_reset_section(raw),
            "config.provenance" => self.config_provenance(raw),
            "config.mounts" => self.config_mounts(raw),
            "config.prompts" => self.config_prompts(raw),
            "config.prompt" => self.config_prompt(raw),
            "config.prompt_set" => self.config_prompt_set(raw),
            "config.prompt_reset" => self.config_prompt_reset(raw),
            other => Err(ThreadsError::new(
                ErrorCode::MethodNotFound,
                format!("unknown method `{other}`"),
            )),
        }
    }

    /// Restart recovery: in-flight attempts are sealed `interrupted` and their messages
    /// re-queued (generation-fenced), pending worktree checkouts are reconciled, undelivered
    /// child notices are woken again and committed events are redelivered. Unresolved
    /// approvals are left exactly as they were.
    pub fn recover(&self) -> Result<Value> {
        let now = tamma_core::now_rfc3339();
        let (interrupted, requeue) = self.tx(|tx| {
            let mut stmt = tx.prepare(
                "SELECT attempt_id, thread_id, message_id FROM thread_attempts WHERE state = 'running'",
            )?;
            let rows: Vec<(String, String, String)> = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<std::result::Result<_, _>>()?;
            drop(stmt);
            let mut threads = Vec::new();
            for (attempt, thread, message) in &rows {
                tx.execute(
                    "UPDATE thread_attempts SET state = 'interrupted', finished_at = ?2 WHERE attempt_id = ?1",
                    params![attempt, now],
                )?;
                tx.execute(
                    "UPDATE thread_messages SET state = 'queued', attempt_id = NULL WHERE message_id = ?1 AND state = 'active'",
                    [message],
                )?;
                tx.execute("UPDATE thread_messages SET state='pending',attempt_id=NULL WHERE attempt_id=?1 AND state='applied'",[attempt])?;
                tx.execute(
                    "UPDATE threads SET generation = generation + 1, updated_at = ?2 WHERE thread_id = ?1",
                    params![thread, now],
                )?;
                events::ev(
                    "THREAD.ATTEMPT.INTERRUPTED",
                    json!({"threadId": thread, "attemptId": attempt, "reason": "daemon_restart"}),
                )
                .tag("threadId", thread)
                .emit(tx)?;
                threads.push(thread.clone());
            }
            Ok((rows.len(), threads))
        })?;
        let checkouts = self.reconcile_pending_checkouts()?;
        self.faults().pass("recover.before_scratch_sweep");
        let _ = self.sweep_terminal_shared_scratches();
        let woken = self.process_wakes()?;
        self.flush();
        if self.cfg.auto_drive {
            let automation_on = self.cfg.governance.automation_on();
            for t in requeue {
                // Resuming after a restart is work nobody asked for at that moment.
                if !automation_on {
                    self.park_for_tutorial(&t)?;
                    continue;
                }
                self.kick(&t);
            }
        }
        Ok(json!({
            "interrupted_attempts": interrupted,
            "reconciled_checkouts": checkouts,
            "woken_parents": woken,
        }))
    }

    /// Drains committed events to the sink in commit order.
    pub fn flush(&self) {
        let _guard = self.flush_lock.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            let batch = match self.read(|c| events::pending(c, 128)) {
                Ok(b) => b,
                Err(_) => return,
            };
            if batch.is_empty() {
                return;
            }
            for (id, e) in batch {
                if let Err(err) = (self.sink)(&e) {
                    tracing::warn!(error = %err, "thread event delivery deferred");
                    return;
                }
                if self.read(|c| events::mark_delivered(c, id)).is_err() {
                    return;
                }
            }
        }
    }

    /// Undelivered outbox rows (diagnostics / tests).
    pub fn outbox_pending(&self) -> Result<usize> {
        self.read(|c| {
            let n: i64 = c.query_row(
                "SELECT COUNT(*) FROM event_outbox WHERE delivered_at IS NULL",
                [],
                |r| r.get(0),
            )?;
            Ok(usize::try_from(n).unwrap_or(0))
        })
    }

    /// Number of active executions for the desktop quit decision.
    pub fn running_attempts(&self) -> Result<u64> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM thread_attempts WHERE state = 'running'",
                [],
                |row| row.get(0),
            )?)
        })
    }

    pub(crate) fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        f(&conn)
    }

    /// Runs `f` in one `BEGIN IMMEDIATE` transaction, then drains the event outbox.
    pub(crate) fn tx<T>(&self, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let out = {
            let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let out = f(&tx)?;
            tx.commit()?;
            self.changed.notify_all();
            out
        };
        self.flush();
        Ok(out)
    }

    /// Kicks a background drive when auto-drive is on and a spawner is wired.
    pub(crate) fn kick(&self, thread_id: &str) {
        if !self.cfg.auto_drive {
            return;
        }
        let k = self
            .kicker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(k) = k {
            k(thread_id.to_owned());
        }
    }

    pub(crate) fn faults(&self) -> &Faults {
        &self.cfg.faults
    }
}

/// Looks up a stored receipt for `(scope, command_id)`. Same digest → the stored response;
/// a different digest → ID reuse.
pub(crate) fn receipt_lookup(
    conn: &Connection,
    scope: &str,
    command_id: &str,
    params: &Value,
) -> Result<(String, Option<Value>)> {
    let d = digest(params);
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT digest, response FROM receipts WHERE scope = ?1 AND command_id = ?2",
            params![scope, command_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match row {
        Some((stored, _)) if stored != d => Err(ThreadsError::conflict(
            codes::COMMAND_REUSE,
            "command_id was reused with a different request",
        )),
        Some((_, response)) => Ok((d, Some(serde_json::from_str(&response)?))),
        None => Ok((d, None)),
    }
}

pub(crate) fn receipt_store(
    conn: &Connection,
    scope: &str,
    command_id: &str,
    digest: &str,
    response: &Value,
) -> Result<()> {
    conn.execute(
        "INSERT INTO receipts (scope, command_id, digest, response, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            scope,
            command_id,
            digest,
            serde_json::to_string(response)?,
            tamma_core::now_rfc3339()
        ],
    )?;
    Ok(())
}

#[cfg(test)]
#[path = "../tests/unit/interrupted_operations.rs"]
mod interrupted_operations;

#[cfg(test)]
mod fault_points {
    use super::FAULT_POINTS;

    /// Every point the code hits or passes is listed, so a test harness can find it.
    #[test]
    fn every_fault_point_in_the_code_is_listed() {
        // Every source file of the crate, so a fault point added anywhere is seen.
        fn sources(dir: &std::path::Path, out: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    sources(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(std::fs::read_to_string(&path).unwrap());
                }
            }
        }
        let mut all = Vec::new();
        sources(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut all,
        );
        assert!(all.len() > 10, "{} source files", all.len());
        let mut found = Vec::new();
        for source in &all {
            for call in [".hit(\"", ".pass(\""] {
                for (at, _) in source.match_indices(call) {
                    let rest = &source[at + call.len()..];
                    if let Some(end) = rest.find('"') {
                        found.push(rest[..end].to_owned());
                    }
                }
            }
        }
        for point in [
            "checkout.before",
            "checkout.after_recheck",
            "drive.before_turn",
            "messaging.after_read",
        ] {
            assert!(
                found.iter().any(|f| f == point),
                "{point} is not in the code"
            );
        }
        for point in &found {
            assert!(
                FAULT_POINTS.contains(&point.as_str()),
                "{point} is not listed"
            );
        }
    }
}
