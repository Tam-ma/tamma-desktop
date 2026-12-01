//! `tamma-pty` — daemon-owned terminal sessions.
//!
//! * [`terminal`] — one supervised Unix PTY / Windows ConPTY (via `portable-pty`) bound to a
//!   validated workspace directory, with reader/waiter threads that never block the async
//!   runtime.
//! * [`ring`] — bounded scrollback (5,000 lines / 8 MiB) with exact retained offsets, UTF-8-safe
//!   pages and reset metadata for expired or wrong-epoch cursors.
//! * [`lease`] — the single-writer fencing lease (epoch + session generation + monotonic fence,
//!   per-lease frame sequence, timeout and takeover). Read-only observers need no lease.
//! * [`process`] — process-tree ownership and bounded SIGHUP→SIGTERM→SIGKILL cleanup.
//! * [`PtySupervisor`] — the registry of live and recently exited terminals.
//!
//! Terminal output, keystrokes and resize traffic are never logged or put into events; only
//! bounded lifecycle metadata is reported through the [`EventSink`].

pub mod error;
pub mod lease;
pub mod process;
pub mod ring;
pub mod terminal;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub use error::{PtyError, Result};
pub use lease::{ConnectionId, LeaseError, LeaseGrant};
pub use ring::ResetReason;
pub use terminal::{Cursor, ExitInfo, OutputPage, Reset, TermSize, Terminal, TerminalInfo};

/// Bounded lifecycle notifications (never terminal contents).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TerminalEvent {
    Spawned {
        info: TerminalInfo,
    },
    SpawnFailed {
        workflow_id: Option<String>,
        error: String,
    },
    Exited {
        terminal_id: String,
        workflow_id: Option<String>,
        exit: ExitInfo,
    },
    LeaseChanged {
        terminal_id: String,
        workflow_id: Option<String>,
        fence: u64,
        holder: Option<ConnectionId>,
        reason: String,
    },
}

/// Receives [`TerminalEvent`]s. Called from supervisor threads; must not block for long.
pub type EventSink = Arc<dyn Fn(TerminalEvent) + Send + Sync>;

/// Supervisor limits.
#[derive(Debug, Clone)]
pub struct SupervisorConfig {
    pub max_lines: usize,
    pub max_bytes: usize,
    /// Graceful window before SIGKILL when stopping a process tree.
    pub kill_grace: Duration,
    /// Live terminals allowed at once.
    pub max_terminals: usize,
    /// Exited terminals kept for post-exit scrollback before the oldest is dropped.
    pub max_exited_retained: usize,
    pub default_lease_ttl: Duration,
    /// Registry where non-user-opened terminal PIDs are tracked for governance checks.
    pub agent_pids: tamma_core::agent_pids::AgentPidRegistry,
}

impl Default for SupervisorConfig {
    fn default() -> Self {
        SupervisorConfig {
            max_lines: ring::DEFAULT_MAX_LINES,
            max_bytes: ring::DEFAULT_MAX_BYTES,
            kill_grace: Duration::from_millis(1500),
            max_terminals: 32,
            max_exited_retained: 16,
            default_lease_ttl: Duration::from_secs(30),
            agent_pids: tamma_core::agent_pids::AgentPidRegistry::global(),
        }
    }
}

/// What a client asks for.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SpawnRequest {
    /// Program and arguments; defaults to the user's shell.
    #[serde(default)]
    pub argv: Option<Vec<String>>,
    #[serde(default)]
    pub env: Vec<(String, String)>,
    #[serde(default)]
    pub size: Option<TermSize>,
    #[serde(default)]
    pub workflow_id: Option<String>,
    #[serde(default)]
    pub worktree_id: Option<String>,
    /// Set ONLY by `tammad` when a verified Desktop capability session opens an interactive user
    /// terminal. Never deserialized from IPC. When `false` (the default), the spawned terminal
    /// carries `TAMMA_AGENT_SESSION=1` and registers its PID as a tracked agent process.
    #[serde(skip)]
    pub user_opened: bool,
}

/// The registry of supervised terminals.
pub struct PtySupervisor {
    config: SupervisorConfig,
    session_generation: u64,
    terminals: Mutex<HashMap<String, Arc<Terminal>>>,
    events: Mutex<Option<EventSink>>,
}

impl std::fmt::Debug for PtySupervisor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PtySupervisor")
            .field("session_generation", &self.session_generation)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl PtySupervisor {
    pub fn new(config: SupervisorConfig) -> Self {
        // A fresh generation per daemon run: leases from a previous run can never match.
        let session_generation = uuid::Uuid::now_v7().as_u64_pair().0;
        PtySupervisor {
            config,
            session_generation,
            terminals: Mutex::new(HashMap::new()),
            events: Mutex::new(None),
        }
    }

    pub fn config(&self) -> &SupervisorConfig {
        &self.config
    }

    pub fn session_generation(&self) -> u64 {
        self.session_generation
    }

    pub fn set_event_sink(&self, sink: EventSink) {
        *self.events.lock().unwrap_or_else(|p| p.into_inner()) = Some(sink);
    }

    fn sink(&self) -> Option<EventSink> {
        self.events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<Terminal>>> {
        self.terminals.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Spawns a terminal in an already validated workspace directory (see [`validate_cwd`]).
    pub fn spawn(&self, cwd: PathBuf, req: SpawnRequest) -> Result<Arc<Terminal>> {
        self.spawn_with_environment(cwd, req, false)
    }

    /// Starts a provider login with exactly the provider's restricted environment.
    pub fn spawn_login(&self, cwd: PathBuf, req: SpawnRequest) -> Result<Arc<Terminal>> {
        self.spawn_with_environment(cwd, req, true)
    }

    fn spawn_with_environment(
        &self,
        cwd: PathBuf,
        req: SpawnRequest,
        login: bool,
    ) -> Result<Arc<Terminal>> {
        let result = self.spawn_inner(cwd, &req, login);
        if let Some(sink) = self.sink() {
            match &result {
                Ok(t) => sink(TerminalEvent::Spawned { info: t.info() }),
                Err(e) => sink(TerminalEvent::SpawnFailed {
                    workflow_id: req.workflow_id.clone(),
                    error: e.to_string(),
                }),
            }
        }
        result
    }

    fn spawn_inner(&self, cwd: PathBuf, req: &SpawnRequest, login: bool) -> Result<Arc<Terminal>> {
        let argv = match &req.argv {
            Some(argv) => argv.clone(),
            None => vec![default_shell()],
        };
        if argv.is_empty() || argv.iter().any(|a| a.contains('\0')) || argv[0].is_empty() {
            return Err(PtyError::Invalid(
                "argv must be non-empty without NUL bytes".into(),
            ));
        }
        for (k, v) in &req.env {
            if k.is_empty() || k.contains('=') || k.contains('\0') || v.contains('\0') {
                return Err(PtyError::Invalid(format!(
                    "invalid environment entry `{k}`"
                )));
            }
        }
        if !cwd.is_dir() {
            return Err(PtyError::InvalidCwd(format!(
                "{} is not a directory",
                cwd.display()
            )));
        }
        {
            let mut map = self.map();
            let live = map.values().filter(|t| t.is_running()).count();
            if live >= self.config.max_terminals {
                return Err(PtyError::TooMany(self.config.max_terminals));
            }
            // Bound post-exit retention.
            let mut exited: Vec<(String, String)> = map
                .values()
                .filter_map(|t| t.exit().map(|e| (e.exited_at, t.id().to_owned())))
                .collect();
            if exited.len() >= self.config.max_exited_retained {
                exited.sort();
                let drop_n = exited.len() + 1 - self.config.max_exited_retained;
                for (_, id) in exited.into_iter().take(drop_n) {
                    if let Some(t) = map.remove(&id) {
                        t.close_handles();
                    }
                }
            }
        }
        let spec = terminal::SpawnSpec {
            login,
            user_opened: req.user_opened && !login,
            cwd,
            argv,
            env: req.env.clone(),
            size: req.size.unwrap_or_default(),
            workflow_id: req.workflow_id.clone(),
            worktree_id: req.worktree_id.clone(),
        };
        let id = uuid::Uuid::now_v7().to_string();
        let terminal = Terminal::spawn(
            spec,
            terminal::SpawnContext {
                id: id.clone(),
                session_generation: self.session_generation,
                max_lines: self.config.max_lines,
                max_bytes: self.config.max_bytes,
                grace: self.config.kill_grace,
                events: self.sink(),
                agent_pids: self.config.agent_pids.clone(),
            },
        )?;
        self.map().insert(id, terminal.clone());
        Ok(terminal)
    }

    pub fn get(&self, id: &str) -> Result<Arc<Terminal>> {
        self.map()
            .get(id)
            .cloned()
            .ok_or_else(|| PtyError::NotFound(id.to_owned()))
    }

    pub fn list(&self) -> Vec<TerminalInfo> {
        let terminals: Vec<Arc<Terminal>> = self.map().values().cloned().collect();
        let mut infos: Vec<TerminalInfo> = terminals.iter().map(|t| t.info()).collect();
        infos.sort_by(|a, b| a.terminal_id.cmp(&b.terminal_id));
        infos
    }

    /// Releases every lease held by a disconnected client. Shells stay alive.
    pub fn disconnect(&self, holder: ConnectionId) {
        let terminals: Vec<Arc<Terminal>> = self.map().values().cloned().collect();
        for t in terminals {
            t.release_lease(holder, "client disconnected");
        }
    }

    /// Stops a terminal's process tree (blocking, bounded by the kill grace).
    pub fn kill(&self, id: &str) -> Result<Option<ExitInfo>> {
        Ok(self.get(id)?.kill())
    }

    /// Forgets an exited terminal (its scrollback is released).
    pub fn remove(&self, id: &str) -> Result<()> {
        let t = self.get(id)?;
        if t.is_running() {
            return Err(PtyError::Invalid(format!("terminal {id} is still running")));
        }
        t.close_handles();
        self.map().remove(id);
        Ok(())
    }

    /// Stops every terminal (daemon shutdown).
    pub fn shutdown(&self) {
        let terminals: Vec<Arc<Terminal>> = self.map().values().cloned().collect();
        let handles: Vec<_> = terminals
            .into_iter()
            .filter(|t| t.is_running())
            .map(|t| std::thread::spawn(move || t.kill()))
            .collect();
        for h in handles {
            let _ = h.join();
        }
    }
}

/// Validates a workspace directory: absolute, existing, a directory, and (canonically) inside
/// one of `allowed_roots`. Returns the canonical path.
pub fn validate_cwd(path: &Path, allowed_roots: &[PathBuf]) -> Result<PathBuf> {
    if !path.is_absolute() {
        return Err(PtyError::InvalidCwd(format!(
            "{} is not absolute",
            path.display()
        )));
    }
    let canonical = std::fs::canonicalize(path)
        .map_err(|e| PtyError::InvalidCwd(format!("{}: {e}", path.display())))?;
    if !canonical.is_dir() {
        return Err(PtyError::InvalidCwd(format!(
            "{} is not a directory",
            canonical.display()
        )));
    }
    let inside = allowed_roots
        .iter()
        .any(|root| std::fs::canonicalize(root).is_ok_and(|r| canonical.starts_with(r)));
    if !inside {
        return Err(PtyError::InvalidCwd(format!(
            "{} is outside every registered workspace",
            canonical.display()
        )));
    }
    Ok(canonical)
}

/// The user's interactive shell.
pub fn default_shell() -> String {
    #[cfg(windows)]
    {
        std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into())
    }
    #[cfg(not(windows))]
    {
        std::env::var("SHELL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/bin/sh".into())
    }
}

/// Base64 (standard, padded) serde adapter for raw terminal bytes.
pub mod b64 {
    use base64::Engine;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        base64::engine::general_purpose::STANDARD
            .decode(s.as_bytes())
            .map_err(serde::de::Error::custom)
    }

    pub fn encode(bytes: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    pub fn decode(s: &str) -> Result<Vec<u8>, base64::DecodeError> {
        base64::engine::general_purpose::STANDARD.decode(s.as_bytes())
    }
}
