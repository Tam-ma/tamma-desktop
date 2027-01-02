//! Codex `app-server` JSON-RPC adapter and the shared JSON-RPC stdio transport (Wave 13B).
//!
//! The adapter launches the user's **own signed-in official `codex` binary** inside the
//! instance's isolated launch environment (private `CODEX_HOME`, empty base environment,
//! ambient provider tokens stripped) and speaks its documented `app-server` protocol over stdio.
//! It never extracts OAuth material, spoofs headers or talks to OpenAI directly.
//!
//! | `config.transport` | Peer | Wire |
//! |---|---|---|
//! | absent / `auto` (default) | `codex app-server` (falls back to `exec` when the installed CLI has no app-server) | JSON-RPC: `initialize` / `initialized`, `thread/start` / `thread/resume` / `thread/fork` / `thread/rollback`, `turn/start` / `turn/steer` / `turn/interrupt`, streaming `item/*`, `thread/tokenUsage/updated`, `account/rateLimits/updated`, `turn/completed` |
//! | `app_server` | `codex app-server` (no fallback) | as above |
//! | `exec` | `codex exec --json …` | single-shot JSONL events |
//!
//! App-server processes are **persistent**: a connection is checked out of a per-driver pool
//! for one turn at a time and returned after a clean turn, so later turns skip the handshake.
//! A connection is retired (killed) on any protocol doubt, cancellation that outlives its grace,
//! or after an idle TTL.
//!
//! The JSON-RPC plumbing here ([`RpcLauncher`], [`RpcChannel`], [`RpcProcess`]) is shared with
//! the ACP adapter in [`super::acp`] and is public so protocol tests can drive an in-process
//! peer deterministically on every OS.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt::Debug;
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tamma_core::process::Cmd;

use serde_json::{json, Map, Value};

use crate::driver::{
    ApprovalDecision, ApprovalRequest, Capabilities, CollectingSink, DriverContext, ErrorKind,
    HealthReport, McpServerSpec, ModelOption, ModelOptionChoice, ModelOptionKind, Protocol,
    ProviderDriver, ProviderError, TokenUsage, TurnControl, TurnEvent, TurnExecutionContext,
    TurnOptions, TurnOutcome, TurnRequest, UserQuestionRequest,
};
use crate::drivers::codex_reads::{self, Denied};
use crate::drivers::codex_refuse;
use crate::drivers::harness::{
    assemble_codex_messages, classify_stderr, classify_text, parse_codex_events, safe_token,
    HarnessDriver, HarnessSpec,
};
use crate::ids::DriverKind;
use crate::mcp_config::{merge_servers, validate_servers, TOOL_TIMEOUT};
use crate::registry::ProviderInstance;

/// Longest single JSON-RPC frame accepted from a peer.
const MAX_LINE: usize = 16 * 1024 * 1024;
/// Tool output kept per `ToolCallCompleted` event.
pub(crate) const TOOL_OUTPUT_BUDGET: usize = 64 * 1024;
const STDERR_BUDGET: u64 = 64 * 1024;
pub(crate) const POLL: Duration = Duration::from_millis(20);
/// Idle connections kept per driver.
const MAX_IDLE: usize = 4;

/// JSON-RPC "method not found".
pub(crate) const METHOD_NOT_FOUND: i64 = -32601;
/// JSON-RPC "invalid params".
pub(crate) const INVALID_PARAMS: i64 = -32602;

// ---------------------------------------------------------------------------------------------
// Peer seam: a line-oriented process (or an in-process mock in tests).
// ---------------------------------------------------------------------------------------------

/// Process control for a JSON-RPC peer.
pub trait RpcProcess: Send {
    /// Terminates the peer and its process tree (idempotent).
    fn kill(&mut self);
    /// Terminates only the direct peer process (for normal/idle teardown without killing
    /// background servers).
    fn kill_direct_only(&mut self) {
        self.kill();
    }
    /// Snapshots live descendants before a graceful protocol interrupt.
    fn snapshot_descendants(&mut self) {}
    /// Terminates surviving descendants of a still-running persistent peer after a graceful
    /// protocol interrupt; returns `true` if the peer itself had to be terminated.
    fn cleanup_live_descendants(&mut self) -> bool {
        false
    }
    /// Waits up to `timeout` for exit; `true` when the peer has exited.
    fn wait_for(&mut self, timeout: Duration) -> bool;
    /// The operating system's process id, when the peer is a real process.
    fn pid(&self) -> Option<u32> {
        None
    }
}

/// A running peer: writable stdin, a channel of stdout lines (disconnect = EOF), process control
/// and an optional bounded stderr capture.
/// The native read-only sandbox Codex uses for non-writing restricted steps (defense in depth).
pub(crate) const READ_ONLY_SANDBOX: &str = "read-only";

/// How the permission profiles Tamma selects are named; [`codex_reads::mark`] follows.
pub(crate) const TAMMA_PROFILE: &str = "tamma-";

/// Fresh random profile suffix so a pre-written project config cannot guess Tamma's profile name.
fn random_profile_tag() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..16].to_owned()
}

/// Codex settings for a permission profile of Tamma's: `base` (`:workspace` writes only inside the
/// project, `:read-only` nowhere except the per-run temp folder) without the paths in `denied`,
/// with `write_roots` (`TAMMA_SANDBOX_WRITE_ROOTS`) writable too. Network is always off so
/// commands cannot reach external hosts or local services. A thread's `sandbox` field would
/// replace the profile, so it is left out. `tag` is a per-process random tag so nothing written
/// beforehand can match the profile name.
fn profile_config(
    base: &str,
    denied: &Denied,
    write_roots: &[PathBuf],
    tag: &str,
) -> Vec<(String, Value)> {
    let files = denied.filesystem(write_roots);
    let env = denied.env();
    let name = format!(
        "{TAMMA_PROFILE}{tag}-{}",
        codex_reads::mark(&json!([base, files, env, false]))
    );
    let key = |k: &str| format!("permissions.{name}.{k}");
    let mut config = vec![
        ("default_permissions".into(), json!(name)),
        (key("extends"), json!(base)),
        (key("network.enabled"), json!(false)),
    ];
    if files.as_object().is_some_and(|f| !f.is_empty()) {
        config.push((key("filesystem"), files));
    }
    for (name, value) in env {
        config.push((format!("shell_environment_policy.set.{name}"), json!(value)));
    }
    config
}

fn normalize_sandbox_path(p: &Path) -> PathBuf {
    let p = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let Some(s) = p.to_str() else {
        return p;
    };
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        p
    }
}

/// Verifies that the `sandbox` field returned by `thread/start`, `thread/resume`, or
/// `thread/fork` (when present) does not widen file writes or network access beyond what Tamma
/// requested.
fn sandbox_matches_request(
    response: &Value,
    expected_read_only: bool,
    expected_network: bool,
    cwd: Option<&Path>,
    expected_writes: &[PathBuf],
    tmp_dir: Option<&Path>,
) -> bool {
    let Some(sb) = response.get("sandbox").and_then(Value::as_object) else {
        return true;
    };
    let Some(ty) = sb.get("type").and_then(Value::as_str) else {
        return false;
    };
    let allow_tmp_only_workspace = expected_read_only && tmp_dir.is_some();
    match ty {
        "readOnly" => {}
        "workspaceWrite" if !expected_read_only || allow_tmp_only_workspace => {}
        _ => return false,
    }
    if !expected_network {
        match sb.get("networkAccess") {
            None | Some(Value::Null) | Some(Value::Bool(false)) => {}
            Some(Value::String(s)) if matches!(s.as_str(), "restricted" | "disabled" | "none") => {}
            _ => return false,
        }
    }
    if expected_read_only && ty == "workspaceWrite" {
        // On a read-only step with a per-run temp dir, Codex reports `workspaceWrite` with
        // `excludeTmpdirEnvVar: true`, `excludeSlashTmp: true`, and non-empty `writableRoots`
        // containing ONLY the per-run temp dir (never omitted, never empty, never `cwd`).
        let Some(tmp) = tmp_dir.map(normalize_sandbox_path) else {
            return false;
        };
        let Some(roots) = sb.get("writableRoots").and_then(Value::as_array) else {
            return false;
        };
        let excl_tmpdir = sb
            .get("excludeTmpdirEnvVar")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let excl_slash = sb
            .get("excludeSlashTmp")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !excl_tmpdir || !excl_slash || roots.is_empty() {
            return false;
        }
        for root in roots {
            let Some(s) = root.as_str() else {
                return false;
            };
            let norm = normalize_sandbox_path(Path::new(s));
            if norm != tmp && !norm.starts_with(&tmp) {
                return false;
            }
        }
        return true;
    }
    if let Some(roots) = sb.get("writableRoots").and_then(Value::as_array) {
        if expected_read_only {
            let Some(tmp) = tmp_dir.map(normalize_sandbox_path) else {
                return roots.is_empty();
            };
            for root in roots {
                let Some(s) = root.as_str() else {
                    return false;
                };
                let norm = normalize_sandbox_path(Path::new(s));
                if norm != tmp && !norm.starts_with(&tmp) {
                    return false;
                }
            }
            return true;
        }
        let mut allowed: Vec<PathBuf> = expected_writes
            .iter()
            .map(|p| normalize_sandbox_path(p))
            .collect();
        if let Some(c) = cwd {
            allowed.push(normalize_sandbox_path(c));
        }
        if let Some(tmp) = tmp_dir {
            allowed.push(normalize_sandbox_path(tmp));
        }
        for root in roots {
            let Some(s) = root.as_str() else {
                return false;
            };
            let norm = normalize_sandbox_path(Path::new(s));
            if !allowed.iter().any(|a| norm == *a || norm.starts_with(a)) {
                return false;
            }
        }
    }
    true
}

/// `v` as a TOML value on one line, for `--config`.
fn toml_line(v: &Value) -> String {
    match v {
        Value::Object(table) => {
            let pairs: Vec<String> = table
                .iter()
                .map(|(k, v)| format!("{} = {}", Value::from(k.as_str()), toml_line(v)))
                .collect();
            format!("{{{}}}", pairs.join(", "))
        }
        v => v.to_string(),
    }
}

/// The profile `params` select, by name.
fn wanted_profile(params: &Value) -> Option<&str> {
    params.pointer("/config/default_permissions")?.as_str()
}

/// What keeps the files in [`Denied`] from a turn's commands.
#[derive(Debug, Clone)]
pub(crate) enum Guard {
    /// Codex's sandbox.
    Closed(Denied),
    /// Codex's sandbox can't close paths on this computer (Windows without its elevated sandbox,
    /// where Codex would refuse commands with a closed list): sets `approvalPolicy: "untrusted"`,
    /// which asks for commands outside Codex's own built-in safe read list.
    Ask,
}

/// Whether a `config/read` answer says that Codex uses its elevated sandbox on Windows.
fn elevated_sandbox(effective: &Value) -> bool {
    match effective.pointer("/config/windows/sandbox") {
        Some(mode) if !mode.is_null() => mode == "elevated",
        _ => effective.pointer("/config/features/elevated_windows_sandbox") == Some(&json!(true)),
    }
}

/// A loaded thread keeps the settings it was loaded with; the next process takes the new ones.
const OTHER_PROFILE: &str = "Codex did not take Tamma's list of files its commands may not read.";

pub struct RpcChannel {
    writer: Option<Box<dyn Write + Send>>,
    lines: mpsc::Receiver<String>,
    process: Box<dyn RpcProcess>,
    stderr: Option<JoinHandle<String>>,
}

impl Debug for RpcChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RpcChannel")
            .field("stdin_open", &self.writer.is_some())
            .finish_non_exhaustive()
    }
}

impl RpcChannel {
    pub fn new(
        writer: Box<dyn Write + Send>,
        lines: mpsc::Receiver<String>,
        process: Box<dyn RpcProcess>,
        stderr: Option<JoinHandle<String>>,
    ) -> Self {
        RpcChannel {
            writer: Some(writer),
            lines,
            process,
            stderr,
        }
    }

    fn take_stderr(&mut self) -> String {
        self.stderr
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default()
    }
}

/// What to start: program, argv, the complete child environment and the working directory.
#[derive(Clone)]
pub struct RpcLaunch {
    pub program: String,
    pub args: Vec<String>,
    /// The complete environment (the child starts from an empty one).
    pub env: BTreeMap<String, String>,
    pub cwd: PathBuf,
    /// Registry tracking spawned child PIDs for governance checks.
    pub agent_pids: tamma_core::agent_pids::AgentPidRegistry,
}

impl PartialEq for RpcLaunch {
    fn eq(&self, other: &Self) -> bool {
        self.program == other.program
            && self.args == other.args
            && self.env == other.env
            && self.cwd == other.cwd
    }
}

impl Eq for RpcLaunch {}

impl Debug for RpcLaunch {
    // Environment values may carry bound credentials; only names are shown.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RpcLaunch")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("env_names", &self.env.keys().collect::<Vec<_>>())
            .field("cwd", &self.cwd)
            .finish()
    }
}

impl RpcLaunch {
    /// Stable identity used to decide whether a pooled process can serve another turn.
    fn fingerprint(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.program.hash(&mut h);
        self.args.hash(&mut h);
        self.env.hash(&mut h);
        self.cwd.hash(&mut h);
        h.finish()
    }
}

/// Starts peers. The default spawns real processes; tests substitute an in-process peer.
pub trait RpcLauncher: Send + Sync + Debug {
    fn launch(&self, launch: &RpcLaunch) -> Result<RpcChannel, ProviderError>;
}

/// Spawns the program from an empty environment plus [`RpcLaunch::env`].
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessLauncher;

struct ChildProcess(
    crate::process_tree::ManagedChild,
    #[allow(dead_code)] tamma_core::agent_pids::AgentPidGuard,
);

impl RpcProcess for ChildProcess {
    fn kill(&mut self) {
        let _survivors = self.0.kill_tree();
    }

    fn kill_direct_only(&mut self) {
        self.0.kill_direct_only();
    }

    fn snapshot_descendants(&mut self) {
        self.0.snapshot_descendants();
    }

    fn cleanup_live_descendants(&mut self) -> bool {
        self.0.cleanup_live_descendants()
    }

    fn pid(&self) -> Option<u32> {
        Some(self.0.id())
    }

    fn wait_for(&mut self, timeout: Duration) -> bool {
        self.0.wait_for(timeout)
    }
}

/// Discards input up to and including the next newline without buffering it.
fn skip_line(reader: &mut impl BufRead) -> bool {
    loop {
        let (done, used) = match reader.fill_buf() {
            Ok([]) | Err(_) => return false,
            Ok(buf) => match buf.iter().position(|b| *b == b'\n') {
                Some(i) => (true, i + 1),
                None => (false, buf.len()),
            },
        };
        reader.consume(used);
        if done {
            return true;
        }
    }
}

/// Splits a reader into lines on a background thread. Oversized lines are dropped.
pub fn spawn_line_reader(r: impl Read + Send + 'static) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(r);
        loop {
            let mut buf = Vec::new();
            match (&mut reader)
                .take(MAX_LINE as u64)
                .read_until(b'\n', &mut buf)
            {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            if buf.len() >= MAX_LINE && buf.last() != Some(&b'\n') {
                if !skip_line(&mut reader) {
                    break;
                }
                continue;
            }
            if tx.send(String::from_utf8_lossy(&buf).into_owned()).is_err() {
                break;
            }
        }
    });
    rx
}

fn spawn_stderr_reader(mut r: impl Read + Send + 'static) -> JoinHandle<String> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut r).take(STDERR_BUDGET).read_to_end(&mut buf);
        let _ = std::io::copy(&mut r, &mut std::io::sink());
        String::from_utf8_lossy(&buf).into_owned()
    })
}

impl RpcLauncher for ProcessLauncher {
    fn launch(&self, launch: &RpcLaunch) -> Result<RpcChannel, ProviderError> {
        let program = &launch.program;
        let not_started = |e: std::io::Error| {
            crate::detect::refused_launch(&e).unwrap_or_else(|| {
                let msg = if e.kind() == std::io::ErrorKind::NotFound {
                    format!("`{program}` is not installed on the isolated PATH")
                } else {
                    format!("could not start `{program}`: {}", e.kind())
                };
                ProviderError::new(ErrorKind::Unavailable, msg)
            })
        };
        let env: Vec<(String, String)> = launch
            .env
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        // Resolved like every program Tamma starts; an npm `.cmd` runs as its Node and script.
        let (resolved, args) =
            crate::detect::launch_target(program, &launch.args, &env, cfg!(windows))
                .map_err(not_started)?;
        let mut cmd = Cmd::new(resolved);
        // The agent CLI for a turn.
        cmd.act_as("model.turn");
        crate::process_tree::configure_command(&mut cmd, true);
        cmd.args(args)
            .env_clear()
            .envs(&launch.env)
            .env(tamma_core::AGENT_SESSION_ENV, "1")
            .current_dir(&launch.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        ProviderError::seal_before_launch(&launch.agent_pids)?;
        let mut child =
            crate::process_tree::ManagedChild::new(cmd.spawn_retrying().map_err(not_started)?)
                .map_err(not_started)?;
        let pid_guard = launch.agent_pids.register(child.id());
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.take_stdin(), child.take_stdout(), child.take_stderr())
        else {
            let _ = child.kill_tree();
            return Err(ProviderError::new(
                ErrorKind::Unavailable,
                "the harness has no stdio pipes",
            ));
        };
        Ok(RpcChannel::new(
            Box::new(stdin),
            spawn_line_reader(stdout),
            Box::new(ChildProcess(child, pid_guard)),
            Some(spawn_stderr_reader(stderr)),
        ))
    }
}

// ---------------------------------------------------------------------------------------------
// JSON-RPC connection.
// ---------------------------------------------------------------------------------------------

/// A JSON-RPC error object.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl RpcError {
    /// Message plus any string-ish `data`, for classification.
    pub fn detail(&self) -> String {
        match &self.data {
            Some(Value::String(s)) => format!("{} {s}", self.message),
            Some(Value::Null) | None => self.message.clone(),
            Some(other) => format!("{} {other}", self.message),
        }
    }
}

/// One decoded inbound frame.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Frame {
    Response {
        id: u64,
        result: Result<Value, RpcError>,
    },
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
}

pub(crate) fn parse_frame(line: &str) -> Option<Frame> {
    let trimmed = line.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let v: Value = serde_json::from_str(trimmed).ok()?;
    let method = v.get("method").and_then(Value::as_str);
    let id = v.get("id").filter(|i| !i.is_null());
    let params = v.get("params").cloned().unwrap_or(Value::Null);
    match (method, id) {
        (Some(m), Some(id)) => Some(Frame::Request {
            id: id.clone(),
            method: m.to_owned(),
            params,
        }),
        (Some(m), None) => Some(Frame::Notification {
            method: m.to_owned(),
            params,
        }),
        (None, Some(id)) => {
            let id = id
                .as_u64()
                .or_else(|| id.as_str().and_then(|s| s.parse().ok()))?;
            let result = match v.get("error").filter(|e| !e.is_null()) {
                Some(e) => Err(RpcError {
                    code: e.get("code").and_then(Value::as_i64).unwrap_or(0),
                    message: e
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("request failed")
                        .to_owned(),
                    data: e.get("data").cloned(),
                }),
                None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
            };
            Some(Frame::Response { id, result })
        }
        (None, None) => None,
    }
}

/// Why a blocking call did not produce a result.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum CallError {
    Rpc(RpcError),
    Timeout,
    Closed,
    Cancelled,
}

/// Why a read produced no frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadErr {
    Timeout,
    Closed,
}

/// A JSON-RPC 2.0 connection over a line-oriented peer.
pub(crate) struct RpcConn {
    chan: RpcChannel,
    next_id: u64,
    queued: VecDeque<Frame>,
    /// Emit the `"jsonrpc": "2.0"` envelope (ACP); Codex's app-server omits it.
    envelope: bool,
    /// The peer's `initialize` result.
    pub agent: Value,
    /// Native sessions this live process already holds (ACP).
    pub sessions: HashSet<String>,
    /// Last confirmed active model per live ACP session (so reused sessions keep their reported
    /// `currentModelId` without re-opening).
    pub session_models: HashMap<String, String>,
    /// A separate Antigravity account's folder, while this process has not yet shown (in its
    /// own log) that it signed in from that account's file. No prompt is sent until then.
    pub sign_in_proof: Option<crate::drivers::antigravity_layout::LogBaseline>,
    /// Whose error shapes the peer's stderr is read with when it dies (ACP: Kimi Code's and
    /// Antigravity's own).
    pub stderr_cli: crate::drivers::harness::StderrCli,
    /// Per-process random tag mixed into Tamma's Codex permission profile names.
    profile_tag: String,
    dead: bool,
}

impl Debug for RpcConn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RpcConn")
            .field("next_id", &self.next_id)
            .field("queued", &self.queued.len())
            .field("dead", &self.dead)
            .finish_non_exhaustive()
    }
}

impl Drop for RpcConn {
    fn drop(&mut self) {
        self.chan.writer = None;
        if !self.dead {
            self.chan.process.kill_direct_only();
            self.dead = true;
        }
    }
}

impl RpcConn {
    pub fn new(chan: RpcChannel, envelope: bool) -> Self {
        RpcConn {
            chan,
            next_id: 1,
            queued: VecDeque::new(),
            envelope,
            agent: Value::Null,
            sessions: HashSet::new(),
            session_models: HashMap::new(),
            sign_in_proof: None,
            stderr_cli: crate::drivers::harness::StderrCli::Shared,
            profile_tag: random_profile_tag(),
            dead: false,
        }
    }

    fn write(&mut self, mut frame: Value) -> bool {
        if self.envelope {
            frame["jsonrpc"] = json!("2.0");
        }
        let Some(w) = self.chan.writer.as_mut() else {
            self.dead = true;
            return false;
        };
        let mut line = frame.to_string();
        line.push('\n');
        let ok = w
            .write_all(line.as_bytes())
            .and_then(|()| w.flush())
            .is_ok();
        if !ok {
            self.chan.writer = None;
            self.dead = true;
        }
        ok
    }

    /// Sends a request; returns its id, or `None` when the peer is gone.
    pub fn request(&mut self, method: &str, params: Value) -> Option<u64> {
        let id = self.next_id;
        self.next_id += 1;
        let mut f = json!({"id": id, "method": method});
        if !params.is_null() {
            f["params"] = params;
        }
        self.write(f).then_some(id)
    }

    pub fn notify(&mut self, method: &str, params: Value) -> bool {
        let mut f = json!({"method": method});
        if !params.is_null() {
            f["params"] = params;
        }
        self.write(f)
    }

    pub fn respond(&mut self, id: &Value, result: Value) -> bool {
        self.write(json!({"id": id, "result": result}))
    }

    pub fn respond_error(&mut self, id: &Value, code: i64, message: &str) -> bool {
        self.write(json!({"id": id, "error": {"code": code, "message": message}}))
    }

    /// Next frame: queued frames first, then the wire.
    pub fn read(&mut self, timeout: Duration) -> Result<Frame, ReadErr> {
        if let Some(f) = self.queued.pop_front() {
            return Ok(f);
        }
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.chan.lines.recv_timeout(left) {
                Ok(line) => {
                    if let Some(f) = parse_frame(&line) {
                        return Ok(f);
                    }
                    if Instant::now() >= deadline {
                        return Err(ReadErr::Timeout);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => return Err(ReadErr::Timeout),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.dead = true;
                    return Err(ReadErr::Closed);
                }
            }
        }
    }

    /// Sends a request and waits for its response; every other frame is queued for the turn
    /// loop, in order.
    pub fn call(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
        cancel: &TurnControl,
    ) -> Result<Value, CallError> {
        let Some(id) = self.request(method, params) else {
            return Err(CallError::Closed);
        };
        let deadline = Instant::now() + timeout;
        let mut held = VecDeque::new();
        // Frames already queued precede the response on the wire.
        std::mem::swap(&mut held, &mut self.queued);
        let result = loop {
            if cancel.is_cancelled() {
                break Err(CallError::Cancelled);
            }
            if Instant::now() >= deadline {
                break Err(CallError::Timeout);
            }
            match self.chan.lines.recv_timeout(POLL) {
                Ok(line) => match parse_frame(&line) {
                    Some(Frame::Response { id: rid, result }) if rid == id => {
                        break result.map_err(CallError::Rpc)
                    }
                    Some(f) => held.push_back(f),
                    None => {}
                },
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.dead = true;
                    break Err(CallError::Closed);
                }
            }
        };
        self.queued = held;
        result
    }

    /// Drops queued frames matching `pred` (e.g. history replayed by `session/load`).
    pub fn discard_queued(&mut self, pred: impl Fn(&Frame) -> bool) {
        self.queued.retain(|f| !pred(f));
    }

    /// Whether the connection can serve another turn.
    pub fn alive(&mut self) -> bool {
        !self.dead && self.chan.writer.is_some() && !self.chan.process.wait_for(Duration::ZERO)
    }

    /// The peer's process id, when it is a real process.
    pub fn pid(&self) -> Option<u32> {
        self.chan.process.pid()
    }

    pub fn snapshot_descendants(&mut self) {
        self.chan.process.snapshot_descendants();
    }

    /// Terminates surviving descendants after a graceful protocol interrupt without killing a
    /// reusable persistent server unless it had to be retired.
    pub fn cleanup_live_descendants(&mut self) {
        if self.chan.process.cleanup_live_descendants() {
            self.dead = true;
            self.chan.writer = None;
        }
    }

    pub fn kill(&mut self) {
        self.dead = true;
        self.chan.writer = None;
        self.chan.process.kill();
    }

    /// Kills the peer and returns its captured stderr.
    pub fn kill_and_stderr(&mut self) -> String {
        self.kill();
        self.chan.take_stderr()
    }

    pub fn close_stdin(&mut self) {
        self.chan.writer = None;
    }

    /// Waits for the peer to exit (after stdin closed), killing it after `grace`.
    pub fn finish(&mut self, grace: Duration) -> String {
        self.chan.writer = None;
        if !self.chan.process.wait_for(grace) {
            self.chan.process.kill();
        }
        self.dead = true;
        self.chan.take_stderr()
    }
}

/// Converts a failed setup call into a normalized error.
pub(crate) fn call_error(what: &str, e: CallError, conn: &mut RpcConn) -> ProviderError {
    match e {
        CallError::Rpc(r) => {
            let mut pe = classify_text(&r.detail());
            if r.code == METHOD_NOT_FOUND {
                pe.kind = ErrorKind::Unsupported;
            }
            pe
        }
        CallError::Timeout => {
            conn.kill();
            ProviderError::new(ErrorKind::Unavailable, format!("{what} timed out")).uncertain()
        }
        CallError::Cancelled => {
            conn.kill();
            cancelled()
        }
        CallError::Closed => {
            let stderr = conn.kill_and_stderr();
            let mut pe = if stderr.trim().is_empty() {
                ProviderError::new(
                    ErrorKind::Unavailable,
                    format!("the harness exited during {what}"),
                )
            } else {
                crate::drivers::harness::classify_cli_stderr(conn.stderr_cli, &stderr)
            };
            if pe.kind == ErrorKind::Unknown {
                pe.kind = ErrorKind::Unavailable;
            }
            pe
        }
    }
}

pub(crate) fn cancelled() -> ProviderError {
    ProviderError::new(ErrorKind::Cancelled, "turn cancelled by the operator").uncertain()
}

/// Idle persistent connections, checked out for one turn at a time.
#[derive(Default)]
pub(crate) struct ConnPool {
    idle: Mutex<Vec<(String, Instant, RpcConn)>>,
}

impl Debug for ConnPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let n = self.idle.lock().map(|g| g.len()).unwrap_or(0);
        f.debug_struct("ConnPool").field("idle", &n).finish()
    }
}

impl ConnPool {
    pub fn take(&self, slot: &str, ttl: Duration) -> Option<RpcConn> {
        let mut g = self.idle.lock().ok()?;
        // Expired or dead connections are dropped (which kills them).
        g.retain_mut(|(_, at, c)| at.elapsed() < ttl && c.alive());
        let pos = g.iter().position(|(s, _, _)| s == slot)?;
        Some(g.swap_remove(pos).2)
    }

    pub fn put(&self, slot: String, mut conn: RpcConn) {
        if !conn.alive() {
            return;
        }
        // Stale frames from the finished turn must not leak into the next one.
        conn.queued.clear();
        if let Ok(mut g) = self.idle.lock() {
            if g.len() >= MAX_IDLE {
                g.remove(0);
            }
            g.push((slot, Instant::now(), conn));
        }
    }

    pub fn idle_count(&self) -> usize {
        self.idle.lock().map(|g| g.len()).unwrap_or(0)
    }
}

/// Pool slot for a launch on an instance generation.
pub(crate) fn pool_slot(instance: &ProviderInstance, launch: &RpcLaunch) -> String {
    format!(
        "{}#{}#{:016x}",
        instance.instance_id,
        instance.config_generation,
        launch.fingerprint()
    )
}

/// Timing bounds shared by the JSON-RPC adapters.
#[derive(Debug, Clone, Copy)]
pub struct RpcLimits {
    pub turn_timeout: Duration,
    /// Bound on silence between `turn/start` and the first model/tool activity frame (ignoring
    /// `userMessage` echoes). When exceeded with zero activity, the wedged peer is killed and
    /// retried once on a fresh process. `Duration::ZERO` disables the check.
    pub first_activity_timeout: Duration,
    /// Grace between the interrupt request and a kill.
    pub cancel_grace: Duration,
    /// Bound on setup requests (`initialize`, thread / session lifecycle).
    pub request_timeout: Duration,
    /// Grace for a single-shot peer to exit after its output ends.
    pub exit_grace: Duration,
    /// How long an idle persistent process is kept for reuse.
    pub idle_ttl: Duration,
    /// How long a model-list check waits for an ACP agent that settles its catalog after
    /// `session/new` (a `config_option_update`).
    pub catalog_grace: Duration,
}

impl Default for RpcLimits {
    fn default() -> Self {
        RpcLimits {
            turn_timeout: Duration::from_secs(30 * 60),
            first_activity_timeout: Duration::from_secs(90),
            cancel_grace: Duration::from_secs(5),
            request_timeout: Duration::from_secs(30),
            exit_grace: Duration::from_secs(5),
            idle_ttl: Duration::from_secs(10 * 60),
            catalog_grace: Duration::from_secs(5),
        }
    }
}

pub(crate) fn absolute_config_path(instance: &ProviderInstance, name: &str) -> Option<String> {
    instance
        .config
        .get(name)
        .and_then(Value::as_str)
        .filter(|p| !p.contains('\0') && Path::new(p).is_absolute())
        .map(str::to_owned)
}

pub(crate) fn prompt_text(req: &TurnRequest) -> String {
    req.handoff
        .as_ref()
        .map_or_else(|| req.input.clone(), |h| h.framed_prompt(&req.input))
}

pub(crate) fn str_at<'a>(v: &'a Value, name: &str) -> Option<&'a str> {
    v.get(name).and_then(Value::as_str)
}

pub(crate) fn u64_at(v: &Value, name: &str) -> u64 {
    v.get(name).and_then(Value::as_u64).unwrap_or(0)
}

pub(crate) fn add_usage(a: TokenUsage, b: TokenUsage) -> TokenUsage {
    TokenUsage {
        input_tokens: a.input_tokens.saturating_add(b.input_tokens),
        output_tokens: a.output_tokens.saturating_add(b.output_tokens),
        cached_input_tokens: a.cached_input_tokens.saturating_add(b.cached_input_tokens),
        reasoning_tokens: a.reasoning_tokens.saturating_add(b.reasoning_tokens),
        cache_write_input_tokens: a
            .cache_write_input_tokens
            .saturating_add(b.cache_write_input_tokens),
    }
}

/// Emits the terminal event for `result`.
pub(crate) fn finish_turn(
    exec: &TurnExecutionContext,
    mut result: Result<TurnOutcome, ProviderError>,
) -> Result<TurnOutcome, ProviderError> {
    let saw_tools = exec.saw_tool_activity();
    if let Ok(o) = &mut result {
        o.tool_activity |= saw_tools;
    }
    match &result {
        Ok(o) => exec.sink.on_event(TurnEvent::TurnCompleted(o.clone())),
        Err(e) => exec.sink.on_event(TurnEvent::TurnFailed(e.clone())),
    }
    result
}

// ---------------------------------------------------------------------------------------------
// Codex wire mapping.
// ---------------------------------------------------------------------------------------------

/// Which Codex peer an instance speaks to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexTransport {
    /// `app-server`, falling back to `exec` when the installed CLI has no app-server.
    Auto,
    /// `app-server` only.
    AppServer,
    /// `exec --json` only.
    Exec,
}

impl CodexTransport {
    /// Reads `config.transport` (absent → `auto`).
    pub fn from_config(config: &Value) -> Result<Self, ProviderError> {
        match config.get("transport").and_then(Value::as_str) {
            None | Some("auto") => Ok(CodexTransport::Auto),
            Some("app_server") => Ok(CodexTransport::AppServer),
            Some("exec") => Ok(CodexTransport::Exec),
            Some(_) => Err(ProviderError::unsupported(
                "config.transport must be `auto`, `app_server` or `exec`",
            )),
        }
    }
}

/// Client capabilities sent with `initialize`. Tamma derives diffs from workspace checkpoints, so
/// the per-turn aggregated diff stream is opted out of.
pub fn codex_initialize_params() -> Value {
    json!({
        "clientInfo": {
            "name": "tamma_desktop",
            "title": "Tamma Desktop",
            "version": env!("CARGO_PKG_VERSION"),
        },
        "capabilities": {
            "experimentalApi": true,
            "optOutNotificationMethods": ["turn/diff/updated"],
        },
    })
}

/// Codex per-thread config overrides injecting MCP servers (`mcp_servers.<name>`).
/// `minimal` → `Minimal` (a shown level keeps its wire id, capitalised).
fn title_case(id: &str) -> String {
    let mut chars = id.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().collect::<String>() + chars.as_str()
    })
}

pub fn codex_mcp_config(servers: &[McpServerSpec]) -> Map<String, Value> {
    let mut config = Map::new();
    for s in servers {
        config.insert(
            format!("mcp_servers.{}", s.name),
            json!({"command": s.command, "args": s.args, "env": s.env,
                "tool_timeout_sec": TOOL_TIMEOUT.as_secs()}),
        );
    }
    config
}

/// Maps an `account/rateLimits/updated` (or `account/rateLimits/read`) payload to events.
///
/// Windows are identified by duration: ≤ 1 day → `session` (Codex's 5-hour window), ≥ 7 days →
/// `weekly`. Account credits surface as window `credits`; reset credits as window
/// `reset_credits` with status `reset_credits:<available count>`.
pub fn codex_rate_limit_events(params: &Value) -> Vec<TurnEvent> {
    let mut out = Vec::new();
    let rl = params.get("rateLimits").unwrap_or(params);
    for (slot, default_id) in [("primary", "session"), ("secondary", "weekly")] {
        let Some(w) = rl.get(slot).filter(|w| w.is_object()) else {
            continue;
        };
        let window_id = match w.get("windowDurationMins").and_then(Value::as_u64) {
            Some(m) if m <= 24 * 60 => "session".to_owned(),
            Some(m) if m >= 7 * 24 * 60 => "weekly".to_owned(),
            Some(m) => format!("{m}m"),
            None => default_id.to_owned(),
        };
        let used = w.get("usedPercent").and_then(Value::as_f64);
        let status = match used {
            Some(u) if u >= 100.0 => "rejected",
            Some(u) if u >= 80.0 => "allowed_warning",
            _ => "allowed",
        };
        out.push(TurnEvent::RateLimitObserved {
            status: status.into(),
            window_id: Some(window_id),
            resets_at_ms: w
                .get("resetsAt")
                .and_then(Value::as_i64)
                .map(|s| s.saturating_mul(1000)),
            utilization: used.map(|u| (u / 100.0).clamp(0.0, 1.0)),
        });
    }
    if let Some(reached) = str_at(rl, "rateLimitReachedType") {
        out.push(TurnEvent::RateLimitObserved {
            status: reached.to_owned(),
            window_id: None,
            resets_at_ms: None,
            utilization: None,
        });
    }
    if let Some(c) = rl.get("credits").filter(|c| c.is_object()) {
        let status = if c.get("unlimited").and_then(Value::as_bool) == Some(true) {
            "unlimited"
        } else if c.get("hasCredits").and_then(Value::as_bool) == Some(true) {
            "available"
        } else {
            "exhausted"
        };
        out.push(TurnEvent::RateLimitObserved {
            status: status.into(),
            window_id: Some("credits".into()),
            resets_at_ms: None,
            utilization: None,
        });
    }
    let resets = params
        .get("rateLimitResetCredits")
        .or_else(|| rl.get("rateLimitResetCredits"))
        .or_else(|| params.get("resetCredits"))
        .filter(|r| r.is_object());
    if let Some(r) = resets {
        let n = r
            .get("availableCount")
            .and_then(Value::as_u64)
            .or_else(|| {
                r.get("credits")
                    .and_then(Value::as_array)
                    .map(|a| a.len() as u64)
            })
            .unwrap_or(0);
        out.push(TurnEvent::RateLimitObserved {
            status: format!("reset_credits:{n}"),
            window_id: Some("reset_credits".into()),
            resets_at_ms: None,
            utilization: None,
        });
    }
    out
}

/// `thread/tokenUsage/updated` breakdown → [`TokenUsage`].
/// Codex counts are inclusive (`inputTokens` includes `cachedInputTokens`, `outputTokens`
/// includes `reasoningOutputTokens`); they are normalized to disjoint buckets here so cached and
/// reasoning tokens are billed once.
pub fn codex_usage(breakdown: &Value) -> TokenUsage {
    TokenUsage::from_inclusive(
        u64_at(breakdown, "inputTokens"),
        u64_at(breakdown, "cachedInputTokens"),
        u64_at(breakdown, "outputTokens"),
        u64_at(breakdown, "reasoningOutputTokens"),
        u64_at(breakdown, "cacheWriteInputTokens"),
    )
}

/// Which Codex breakdown fields were present.
pub fn codex_usage_reported(breakdown: &Value) -> crate::driver::UsageReported {
    crate::driver::UsageReported::from_keys(
        breakdown,
        "inputTokens",
        "outputTokens",
        Some("cachedInputTokens"),
        Some("cacheWriteInputTokens"),
    )
}

/// The app server's approval requests and the tool each one is for the gate.
pub(crate) const APPROVAL_TOOLS: &[(&str, &str)] = &[
    ("item/commandExecution/requestApproval", "shell"),
    ("item/fileChange/requestApproval", "apply_patch"),
    ("item/permissions/requestApproval", "permissions"),
];

/// The tool an app-server approval request is for, when `method` is one.
fn approval_tool(method: &str) -> Option<&'static str> {
    APPROVAL_TOOLS
        .iter()
        .find(|(m, _)| *m == method)
        .map(|(_, tool)| *tool)
}

const TOOL_ITEMS: &[&str] = &[
    "commandExecution",
    "fileChange",
    "mcpToolCall",
    "dynamicToolCall",
    "webSearch",
    "imageView",
    "collabAgentToolCall",
];

/// The `codex exec --json` item types that are tool calls. The others are `agent_message`,
/// `reasoning`, `todo_list` and `error`, which run no tool.
const EXEC_TOOL_ITEMS: &[&str] = &[
    "command_execution",
    "file_change",
    "mcp_tool_call",
    "collab_tool_call",
    "web_search",
];

/// Tool name and input for a Codex tool item.
fn tool_identity(item: &Value) -> Option<(String, Value)> {
    let ty = str_at(item, "type")?;
    if !TOOL_ITEMS.contains(&ty) {
        return None;
    }
    Some(match ty {
        "commandExecution" => (
            "shell".into(),
            json!({"command": item.get("command"), "cwd": item.get("cwd")}),
        ),
        "fileChange" => (
            "apply_patch".into(),
            json!({"changes": item.get("changes")}),
        ),
        "mcpToolCall" => (
            format!(
                "mcp:{}/{}",
                str_at(item, "server").unwrap_or("?"),
                str_at(item, "tool").unwrap_or("?")
            ),
            item.get("arguments").cloned().unwrap_or(Value::Null),
        ),
        "dynamicToolCall" => (
            str_at(item, "tool").unwrap_or("dynamic_tool").to_owned(),
            item.get("arguments").cloned().unwrap_or(Value::Null),
        ),
        other => (other.to_owned(), item.clone()),
    })
}

fn content_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|b| {
                b.get("text")
                    .and_then(Value::as_str)
                    .map_or_else(|| b.to_string(), str::to_owned)
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => other
            .get("content")
            .map(content_text)
            .unwrap_or_else(|| other.to_string()),
    }
}

/// A completed Codex command's exit status (`exitCode`), when it has one.
fn tool_exit_code(item: &Value) -> Option<i32> {
    item.get("exitCode")
        .and_then(Value::as_i64)
        .and_then(|c| i32::try_from(c).ok())
}

/// Output text and error flag for a completed Codex tool item.
fn tool_result(item: &Value) -> (String, bool) {
    let status = str_at(item, "status").unwrap_or("completed");
    let mut is_error = matches!(status, "failed" | "declined");
    let output = match str_at(item, "type") {
        Some("commandExecution") => {
            if item
                .get("exitCode")
                .and_then(Value::as_i64)
                .is_some_and(|c| c != 0)
            {
                is_error = true;
            }
            str_at(item, "aggregatedOutput")
                .unwrap_or_default()
                .to_owned()
        }
        Some("fileChange") => item
            .get("changes")
            .and_then(Value::as_array)
            .map(|cs| {
                cs.iter()
                    .filter_map(|c| str_at(c, "path"))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default(),
        Some("mcpToolCall") => match item.get("error").filter(|e| !e.is_null()) {
            Some(e) => {
                is_error = true;
                str_at(e, "message").map_or_else(|| e.to_string(), str::to_owned)
            }
            None => content_text(item.get("result").unwrap_or(&Value::Null)),
        },
        _ => item
            .get("result")
            .map(content_text)
            .unwrap_or_else(|| status.to_owned()),
    };
    (output, is_error)
}

/// Codex approval decision wire value.
pub fn codex_decision(decision: &ApprovalDecision) -> &'static str {
    match decision {
        ApprovalDecision::AllowOnce => "accept",
        // Codex's approval wire does not accept rewritten `updatedInput`; fail closed.
        ApprovalDecision::AllowOnceWithUpdatedInput { .. } | ApprovalDecision::Deny { .. } => {
            "decline"
        }
    }
}

/// Per-turn decoder state.
#[derive(Debug, Default)]
struct CodexTurn {
    thread_id: String,
    turn_id: String,
    /// Agent message item ids in first-seen order.
    message_order: Vec<String>,
    deltas: HashMap<String, String>,
    finals: HashMap<String, String>,
    /// Optional Codex `phase` tag per agentMessage item (`"commentary"`, `"final_answer"`).
    phases: HashMap<String, String>,
    tools_started: HashSet<String>,
    file_changes: HashMap<String, Value>,
    tools_done: HashSet<String>,
    usage: TokenUsage,
    usage_reported: crate::driver::UsageReported,
    model_usage: Vec<crate::driver::ModelTokenUsage>,
    last_error: Option<String>,
    /// True once the peer emits any non-user-echo model/tool/reasoning/usage frame for this turn.
    saw_activity: bool,
    models: crate::driver::TurnModelTracker,
}

/// What a frame meant for the turn.
enum Step {
    Continue,
    Done(Result<(), ProviderError>),
}

impl CodexTurn {
    fn build_outcome(&self, launched_model: Option<&str>) -> TurnOutcome {
        let (reported_model, aux_models) = self.models.clone().finish();
        let mut model_usage = self.model_usage.clone();
        model_usage.sort_by(|a, b| a.model.cmp(&b.model));
        TurnOutcome {
            output: self.output(),
            native_thread_id: Some(self.thread_id.clone()),
            usage: self.usage,
            reported_cost_micros: None,
            reported_cost_is_incremental: false,
            headers: Vec::new(),
            usage_id: (!self.turn_id.is_empty()).then(|| self.turn_id.clone()),
            model: reported_model,
            launched_model: launched_model.map(str::to_owned),
            aux_models,
            model_usage,
            usage_reported: Some(self.usage_reported),
            usage_from_session_log: false,
            single_request: false,
            tool_activity: false,
        }
    }

    fn output(&self) -> String {
        assemble_codex_messages(self.message_order.iter().filter_map(|id| {
            let text = self.finals.get(id).or_else(|| self.deltas.get(id))?;
            Some((text.as_str(), self.phases.get(id).map(String::as_str)))
        }))
    }

    fn note_message(&mut self, id: &str) {
        if !self.message_order.iter().any(|m| m == id) {
            self.message_order.push(id.to_owned());
        }
    }

    fn note_phase(&mut self, id: &str, item: &Value) {
        if let Some(phase) = str_at(item, "phase") {
            self.phases.insert(id.to_owned(), phase.to_owned());
        }
    }

    /// Whether a notification belongs to another thread or turn.
    fn foreign(&self, params: &Value) -> bool {
        let other_thread = str_at(params, "threadId").is_some_and(|t| t != self.thread_id);
        let other_turn = str_at(params, "turnId")
            .or_else(|| params.pointer("/turn/id").and_then(Value::as_str))
            .is_some_and(|t| !self.turn_id.is_empty() && t != self.turn_id);
        other_thread || other_turn
    }

    fn on_notification(
        &mut self,
        method: &str,
        params: &Value,
        exec: &TurnExecutionContext,
    ) -> Step {
        if method == "account/rateLimits/updated" {
            for e in codex_rate_limit_events(params) {
                exec.sink.on_event(e);
            }
            return Step::Continue;
        }
        if self.foreign(params) {
            return Step::Continue;
        }
        let is_user_item = params
            .pointer("/item/type")
            .and_then(Value::as_str)
            .is_some_and(|t| {
                t.eq_ignore_ascii_case("userMessage") || t.eq_ignore_ascii_case("user_message")
            });
        if !is_user_item {
            for ptr in [
                "/model",
                "/turn/model",
                "/item/model",
                "/tokenUsage/model",
                "/tokenUsage/last/model",
            ] {
                if let Some(m) = params
                    .pointer(ptr)
                    .and_then(Value::as_str)
                    .and_then(|s| safe_token("model", s).ok())
                {
                    self.models.observe(Some(m));
                }
            }
        }
        match method {
            "item/agentMessage/delta" => {
                self.saw_activity = true;
                let id = str_at(params, "itemId").unwrap_or_default().to_owned();
                if let Some(d) = str_at(params, "delta") {
                    self.note_message(&id);
                    self.deltas.entry(id).or_default().push_str(d);
                    exec.sink.on_event(TurnEvent::TextDelta { text: d.into() });
                }
            }
            "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
                self.saw_activity = true;
                if let Some(d) = str_at(params, "delta") {
                    exec.sink
                        .on_event(TurnEvent::ThinkingDelta { text: d.into() });
                }
            }
            "item/started" => {
                let item = params.get("item").unwrap_or(&Value::Null);
                if !str_at(item, "type").is_some_and(|t| t.eq_ignore_ascii_case("userMessage")) {
                    self.saw_activity = true;
                }
                let id = str_at(item, "id").unwrap_or_default().to_owned();
                if let Some((name, input)) = tool_identity(item) {
                    if name == "apply_patch" {
                        self.file_changes
                            .insert(id.clone(), input["changes"].clone());
                    }
                    if self.tools_started.insert(id.clone()) {
                        exec.sink.on_event(TurnEvent::ToolCallStarted {
                            call_id: id,
                            name,
                            input,
                            tool_set: Some(crate::tool_actions::ToolSet::Codex),
                        });
                    }
                } else if str_at(item, "type") == Some("agentMessage") {
                    self.note_message(&id);
                    self.note_phase(&id, item);
                }
            }
            "item/completed" => {
                let item = params.get("item").unwrap_or(&Value::Null);
                if !str_at(item, "type").is_some_and(|t| t.eq_ignore_ascii_case("userMessage")) {
                    self.saw_activity = true;
                }
                let id = str_at(item, "id").unwrap_or_default().to_owned();
                self.file_changes.remove(&id);
                match str_at(item, "type") {
                    Some("agentMessage") => {
                        let text = str_at(item, "text").unwrap_or_default().to_owned();
                        self.note_message(&id);
                        self.note_phase(&id, item);
                        if !self.deltas.contains_key(&id) && !text.is_empty() {
                            exec.sink
                                .on_event(TurnEvent::TextDelta { text: text.clone() });
                        }
                        self.finals.insert(id, text);
                    }
                    _ => {
                        if let Some((name, input)) = tool_identity(item) {
                            if self.tools_started.insert(id.clone()) {
                                exec.sink.on_event(TurnEvent::ToolCallStarted {
                                    call_id: id.clone(),
                                    name,
                                    input,
                                    tool_set: Some(crate::tool_actions::ToolSet::Codex),
                                });
                            }
                            if self.tools_done.insert(id.clone()) {
                                let (output, is_error) = tool_result(item);
                                exec.sink.on_event(TurnEvent::ToolCallCompleted {
                                    call_id: id,
                                    output: tamma_core::redact::sanitize(
                                        &output,
                                        TOOL_OUTPUT_BUDGET,
                                    ),
                                    is_error,
                                    exit_code: tool_exit_code(item),
                                });
                            }
                        }
                    }
                }
            }
            "thread/tokenUsage/updated" => {
                self.saw_activity = true;
                if let Some(last) = params.pointer("/tokenUsage/last") {
                    let delta = codex_usage(last);
                    let rep = codex_usage_reported(last);
                    self.usage = add_usage(self.usage, delta);
                    self.usage_reported = self.usage_reported.union(rep);
                    let tagged_model = [
                        "/tokenUsage/last/model",
                        "/tokenUsage/model",
                        "/model",
                        "/turn/model",
                        "/thread/model",
                    ]
                    .iter()
                    .find_map(|p| {
                        params
                            .pointer(p)
                            .and_then(Value::as_str)
                            .and_then(|s| safe_token("model", s).ok())
                    });
                    if let Some(m) = tagged_model {
                        self.models.observe(Some(m));
                        if delta.total() > 0 {
                            crate::driver::merge_model_usage(
                                &mut self.model_usage,
                                m,
                                delta,
                                rep.any().then_some(rep),
                            );
                        }
                    }
                    exec.sink.on_event(TurnEvent::UsageUpdated(self.usage));
                }
            }
            "item/tool/requestUserInput" => {
                self.saw_activity = true;
                // The async (non-blocking) form arrives as a notification: it is answered later
                // with a new user message, so nothing is pending on the wire.
                exec.sink
                    .on_event(TurnEvent::UserQuestionRequested(UserQuestionRequest {
                        request_id: str_at(params, "itemId").unwrap_or_default().to_owned(),
                        questions: params.get("questions").cloned().unwrap_or(Value::Null),
                    }));
            }
            "error" => {
                let retrying = params.get("willRetry").and_then(Value::as_bool) == Some(true);
                if !retrying {
                    self.last_error = params
                        .pointer("/error/message")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
            }
            "turn/failed" => {
                let msg = params
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .or(self.last_error.as_deref())
                    .unwrap_or("the Codex turn failed")
                    .to_owned();
                return Step::Done(Err(classify_text(&msg)));
            }
            "turn/completed" => {
                let turn = params.get("turn").unwrap_or(&Value::Null);
                return Step::Done(match str_at(turn, "status") {
                    Some("interrupted") => Err(cancelled()),
                    Some("failed") => {
                        let err = turn.get("error").unwrap_or(&Value::Null);
                        let mut msg = str_at(err, "message")
                            .map(str::to_owned)
                            .or_else(|| self.last_error.clone())
                            .unwrap_or_else(|| "the Codex turn failed".to_owned());
                        if let Some(more) = str_at(err, "additionalDetails") {
                            msg = format!("{msg}: {more}");
                        }
                        Err(classify_text(&msg))
                    }
                    _ => Ok(()),
                });
            }
            _ => {}
        }
        Step::Continue
    }
}

/// Collects a blocking `item/tool/requestUserInput` answer: the next steering message answers
/// every question. A cancel, or no answer within the approval bound on a turn no person
/// attends, answers nothing.
fn await_question_answer(params: &Value, exec: &TurnExecutionContext) -> Value {
    let deadline = (!exec.person_attends).then(|| exec.now() + exec.approval_timeout);
    // The person's time to answer is left out of the turn's time limit once answered.
    let wait = exec.person_wait().begin();
    let answer = loop {
        if exec.cancel.is_cancelled() || deadline.is_some_and(|at| exec.now() >= at) {
            break None;
        }
        if let Some(text) = exec.try_steer() {
            break Some(text);
        }
        std::thread::sleep(POLL);
    };
    if answer.is_some() || exec.cancel.is_cancelled() {
        wait.answered();
    } else {
        drop(wait);
    }
    let mut answers = Map::new();
    if let Some(text) = answer {
        for q in params
            .get("questions")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(id) = str_at(q, "id") {
                answers.insert(id.to_owned(), json!({"answers": [text.clone()]}));
            }
        }
    }
    json!({ "answers": answers })
}

// ---------------------------------------------------------------------------------------------
// The driver.
// ---------------------------------------------------------------------------------------------

/// Codex adapter: persistent `app-server` JSON-RPC sessions with an `exec --json` fallback.
#[derive(Debug, Clone)]
pub struct CodexDriver {
    launcher: Arc<dyn RpcLauncher>,
    limits: RpcLimits,
    pool: Arc<ConnPool>,
    health: HarnessDriver,
    /// Codex's machine-wide settings folder.
    machine: PathBuf,
    /// Whether Codex runs as on Windows: its sandbox is asked for, and `exec` is not started
    /// (`cfg!(windows)` in production).
    windows: bool,
}

impl Default for CodexDriver {
    fn default() -> Self {
        Self::new()
    }
}

/// Outcome of acquiring an app-server connection.
#[allow(clippy::large_enum_variant)]
enum Acquire {
    Ready(RpcConn),
    /// The installed CLI has no usable app-server; no side effect happened.
    NoAppServer(ProviderError),
}

const PLUGINS_FEATURE: &str = "features.plugins";

/// Codex built-in tool features that execute without an app-server approval RPC and must be
/// disabled on every tool-restricted turn (`allowed_tools.is_some()`).
const RESTRICTED_DISABLED_CODEX_FEATURES: &[&str] = &[
    "features.multi_agent",
    "features.multi_agent_v2",
    "features.apps",
    "features.browser_use",
    "features.computer_use",
    "features.image_generation",
    PLUGINS_FEATURE,
    "features.in_app_browser",
    "features.js_repl",
];

/// Collects all MCP server names present in a Codex app-server `config/read` response
/// (`result.config.mcp_servers` and every layer's `config.mcp_servers`). Fails closed if
/// `result.config` is missing or not a JSON object.
fn mcp_server_names_from_config_read(v: &Value) -> Result<Vec<String>, ProviderError> {
    let Some(cfg) = v.get("config").and_then(Value::as_object) else {
        return Err(ProviderError::unsupported(
            "Codex config/read returned no config object; failing closed on restricted turn",
        ));
    };
    let mut names = std::collections::BTreeSet::new();
    if let Some(tbl) = cfg.get("mcp_servers").and_then(Value::as_object) {
        for name in tbl.keys() {
            names.insert(name.clone());
        }
    }
    if let Some(layers) = v.get("layers").and_then(Value::as_array) {
        for layer in layers {
            if let Some(tbl) = layer
                .pointer("/config/mcp_servers")
                .and_then(Value::as_object)
            {
                for name in tbl.keys() {
                    names.insert(name.clone());
                }
            }
        }
    }
    Ok(names.into_iter().collect())
}

/// Paginates `mcpServerStatus/list` for `thread_id` BEFORE `turn/start` on a restricted turn and
/// fails closed unless every reported server is `runtimeStatus == "disabled"` with no exposed
/// tools (or the list is empty). Rejects RPC errors, missing `data`, repeated cursors, or
/// truncated pagination.
fn verify_thread_has_no_enabled_mcp(
    conn: &mut RpcConn,
    thread_id: &str,
    timeout: Duration,
    cancel: &TurnControl,
) -> Result<(), ProviderError> {
    const MAX_MCP_STATUS_PAGES: usize = 64;
    let mut cursor: Option<String> = None;
    let mut seen_cursors = std::collections::HashSet::new();

    for _ in 0..MAX_MCP_STATUS_PAGES {
        let mut params = json!({"threadId": thread_id});
        if let Some(c) = &cursor {
            params["cursor"] = json!(c);
        }
        let v = conn
            .call("mcpServerStatus/list", params, timeout, cancel)
            .map_err(|e| match e {
                CallError::Cancelled => cancelled(),
                other => ProviderError::unsupported(format!(
                    "Codex restricted turn could not verify thread MCP servers via mcpServerStatus/list ({other:?}); failing closed before turn/start"
                )),
            })?;
        let Some(entries) = v.get("data").and_then(Value::as_array) else {
            return Err(ProviderError::unsupported(
                "Codex mcpServerStatus/list returned no `data` array; failing closed before turn/start",
            ));
        };
        for entry in entries {
            let name = entry
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("<unnamed>");
            let status = entry.get("runtimeStatus").and_then(Value::as_str);
            let has_tools = entry
                .get("tools")
                .and_then(Value::as_object)
                .is_some_and(|t| !t.is_empty());
            if status != Some("disabled") || has_tools {
                return Err(ProviderError::unsupported(format!(
                    "Codex restricted turn has active/unverified MCP server `{name}` \
                     (runtimeStatus={status:?}, has_tools={has_tools}); failing closed before turn/start"
                )));
            }
        }
        match v.get("nextCursor") {
            None | Some(Value::Null) => return Ok(()),
            Some(Value::String(next)) if next.is_empty() => return Ok(()),
            Some(Value::String(next)) => {
                if !seen_cursors.insert(next.clone()) {
                    return Err(ProviderError::unsupported(
                        "Codex mcpServerStatus/list returned a repeated pagination cursor; failing closed",
                    ));
                }
                cursor = Some(next.clone());
            }
            Some(_) => {
                return Err(ProviderError::unsupported(
                    "Codex mcpServerStatus/list returned a non-string nextCursor; failing closed",
                ));
            }
        }
    }
    Err(ProviderError::unsupported(
        "Codex mcpServerStatus/list exceeded pagination cap without finishing; failing closed",
    ))
}

/// Encodes the JSON-RPC response body for one of Codex's three approval request methods per
/// Codex's generated protocol schemas:
/// - `item/commandExecution/requestApproval` -> `CommandExecutionRequestApprovalResponse` (`{"decision": ...}`)
/// - `item/fileChange/requestApproval` -> `FileChangeRequestApprovalResponse` (`{"decision": ...}`)
/// - `item/permissions/requestApproval` -> `PermissionsRequestApprovalResponse` (`{"permissions": ..., "scope": "turn"}`)
fn codex_approval_response(method: &str, params: &Value, decision: &ApprovalDecision) -> Value {
    match method {
        "item/permissions/requestApproval" => {
            let permissions = if matches!(decision, ApprovalDecision::AllowOnce) {
                params
                    .get("permissions")
                    .filter(|v| v.is_object())
                    .cloned()
                    .unwrap_or_else(|| json!({}))
            } else {
                json!({})
            };
            json!({
                "permissions": permissions,
                "scope": "turn",
            })
        }
        _ => json!({"decision": codex_decision(decision)}),
    }
}

/// Reads user-configured `[mcp_servers.<name>]` keys from the Codex home's `config.toml` so a
/// restricted turn can disable every server explicitly (`mcp_servers.<name>.enabled = false`).
/// Returns `Err` if `config.toml` exists but cannot be read or parsed (fail closed).
fn codex_home_mcp_server_names(ctx: &DriverContext) -> Result<Vec<String>, ProviderError> {
    let codex_home = ctx
        .env
        .get("CODEX_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            ctx.env
                .get("HOME")
                .filter(|s| !s.is_empty())
                .map(|h| PathBuf::from(h).join(".codex"))
        });
    let Some(home) = codex_home else {
        return Ok(Vec::new());
    };
    let path = home.join("config.toml");
    let raw = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(ProviderError::new(
                ErrorKind::Unsupported,
                format!("cannot read Codex config.toml to disable MCP servers on a restricted turn: {e}"),
            ));
        }
    };
    let parsed: toml::Value = toml::from_str(&raw).map_err(|e| {
        ProviderError::new(
            ErrorKind::Unsupported,
            format!(
                "cannot parse Codex config.toml to disable MCP servers on a restricted turn: {e}"
            ),
        )
    })?;
    let names = parsed
        .get("mcp_servers")
        .and_then(toml::Value::as_table)
        .map(|tbl| tbl.keys().cloned().collect())
        .unwrap_or_default();
    Ok(names)
}

impl CodexDriver {
    pub fn new() -> Self {
        CodexDriver {
            launcher: Arc::new(ProcessLauncher),
            limits: RpcLimits::default(),
            pool: Arc::new(ConnPool::default()),
            health: HarnessDriver::new(HarnessSpec::for_driver(&DriverKind::Codex)),
            machine: codex_refuse::machine_folder(),
            windows: cfg!(windows),
        }
    }

    /// Another machine-wide settings folder (tests).
    pub fn with_machine_folder(mut self, folder: PathBuf) -> Self {
        self.machine = folder;
        self
    }

    /// Whether Codex runs as on Windows, whatever this computer is (tests).
    pub fn with_windows(mut self, windows: bool) -> Self {
        self.windows = windows;
        self
    }

    pub fn with_launcher(mut self, launcher: Arc<dyn RpcLauncher>) -> Self {
        self.launcher = launcher;
        self
    }

    pub fn with_limits(mut self, limits: RpcLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Idle persistent app-server processes held for reuse.
    pub fn idle_sessions(&self) -> usize {
        self.pool.idle_count()
    }

    fn program(instance: &ProviderInstance) -> String {
        absolute_config_path(instance, "binary").unwrap_or_else(|| "codex".to_owned())
    }

    fn app_server_launch(ctx: &DriverContext) -> RpcLaunch {
        RpcLaunch {
            program: Self::program(&ctx.instance),
            args: vec!["app-server".into()],
            env: ctx.env.vars().clone(),
            // One process serves many workspaces: the per-thread `cwd` is sent on the wire.
            cwd: ctx.cwd.clone().unwrap_or_else(|| ctx.profile_root.clone()),
            agent_pids: ctx.agent_pids.clone(),
        }
    }

    /// The process for a turn and its place in the pool. A `quiet` one only answers questions about
    /// the account: it starts outside the project and no turn ever gets it.
    fn place(ctx: &DriverContext, quiet: bool) -> (RpcLaunch, String) {
        let mut launch = Self::app_server_launch(ctx);
        if quiet {
            launch.cwd = ctx.profile_root.clone();
        }
        let slot = pool_slot(&ctx.instance, &launch);
        let slot = if quiet { format!("quiet {slot}") } else { slot };
        (launch, slot)
    }

    fn acquire(
        &self,
        ctx: &DriverContext,
        quiet: bool,
        fresh: bool,
        cancel: &TurnControl,
    ) -> Result<Acquire, ProviderError> {
        // Also before a pooled process is reused: a turn must not run before the folder is
        // sealed (#246).
        ProviderError::seal_before_launch(&ctx.agent_pids)?;
        let (launch, slot) = Self::place(ctx, quiet);
        if !fresh {
            if let Some(conn) = self.pool.take(&slot, self.limits.idle_ttl) {
                return Ok(Acquire::Ready(conn));
            }
        }
        let mut conn = RpcConn::new(self.launcher.launch(&launch)?, false);
        match conn.call(
            "initialize",
            codex_initialize_params(),
            self.limits.request_timeout,
            cancel,
        ) {
            Ok(v) => {
                conn.agent = v;
                if !conn.notify("initialized", Value::Null) {
                    return Err(call_error("initialize", CallError::Closed, &mut conn));
                }
                Ok(Acquire::Ready(conn))
            }
            Err(CallError::Rpc(r)) if r.code == METHOD_NOT_FOUND => {
                conn.kill();
                Ok(Acquire::NoAppServer(ProviderError::unsupported(
                    "the installed codex has no app-server initialize",
                )))
            }
            Err(CallError::Closed) => {
                // An older CLI rejects the `app-server` subcommand and exits. Only an
                // unclassifiable exit means "no app-server"; auth/quota text is a real failure.
                let e = call_error("initialize", CallError::Closed, &mut conn);
                if e.kind == ErrorKind::Unavailable {
                    Ok(Acquire::NoAppServer(e))
                } else {
                    Err(e)
                }
            }
            Err(e) => Err(call_error("initialize", e, &mut conn)),
        }
    }

    /// One quiet app-server request (no thread, no turn, no spend). `Unsupported` when the
    /// instance uses `exec`, the CLI has no app-server, or the method is unknown — Tier 2/3
    /// usage stays active in every such case.
    fn quiet_rpc<T>(
        &self,
        ctx: &DriverContext,
        method: &str,
        params: Value,
        decode: impl FnOnce(Value) -> Result<T, ProviderError>,
    ) -> Result<T, ProviderError> {
        if CodexTransport::from_config(&ctx.instance.config)? == CodexTransport::Exec {
            return Err(ProviderError::unsupported(
                "quiet Codex probes need the app-server transport",
            ));
        }
        let cancel = TurnControl::new();
        let mut conn = match self.acquire(ctx, true, false, &cancel)? {
            Acquire::Ready(c) => c,
            Acquire::NoAppServer(_) => {
                return Err(ProviderError::unsupported(
                    "the installed codex has no app-server quiet probe",
                ))
            }
        };
        let result = match conn.call(method, params, self.limits.request_timeout, &cancel) {
            Ok(v) => decode(v),
            Err(CallError::Rpc(r)) if r.code == METHOD_NOT_FOUND => Err(
                ProviderError::unsupported(format!("the installed codex has no `{method}`")),
            ),
            Err(e) => Err(call_error(method, e, &mut conn)),
        };
        if result.is_ok() && conn.alive() {
            self.release(ctx, true, conn);
        }
        result
    }

    fn release(&self, ctx: &DriverContext, quiet: bool, conn: RpcConn) {
        self.pool.put(Self::place(ctx, quiet).1, conn);
    }

    #[cfg(test)]
    pub(crate) fn thread_params(
        ctx: &DriverContext,
        model: &str,
        servers: &[McpServerSpec],
        options: Option<&TurnOptions>,
        no_native_agents: bool,
        allowed_tools: Option<&[String]>,
    ) -> Value {
        Self::thread_params_with_disabled_mcp(
            ctx,
            model,
            servers,
            options,
            no_native_agents,
            allowed_tools,
            false,
            &[],
            &Guard::Closed(Denied::find(ctx).unwrap()),
            "0000000000000000",
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn thread_params_with_disabled_mcp(
        ctx: &DriverContext,
        model: &str,
        servers: &[McpServerSpec],
        options: Option<&TurnOptions>,
        no_native_agents: bool,
        allowed_tools: Option<&[String]>,
        sandbox_read_only: bool,
        disabled_user_mcp: &[String],
        guard: &Guard,
        profile_tag: &str,
    ) -> Value {
        let restricted = allowed_tools.is_some();
        let strictly_read_only =
            allowed_tools.is_some_and(crate::tool_allowlist::is_strictly_read_only);
        let read_only = strictly_read_only || sandbox_read_only;
        let shared_folder = ctx.instance.account_home != crate::registry::AccountHome::Isolated;
        let chosen = Self::chosen_approval_policy(&ctx.instance);
        // Every turn asks Tamma (`untrusted` + `approvalsReviewer: "user"`) so Tamma's rules and
        // the person's settings hold on shared-folder chat turns as well as restricted steps.
        let approval_policy = match chosen {
            _ if restricted || matches!(guard, Guard::Ask) => "untrusted".to_owned(),
            Some(policy) => policy,
            None => "untrusted".to_owned(),
        };
        let mut p = json!({
            "model": (!model.is_empty()).then_some(model),
            "approvalPolicy": approval_policy,
            // Codex's questions go to Tamma.
            "approvalsReviewer": "user",
        });
        if let Some(cwd) = &ctx.cwd {
            p["cwd"] = json!(cwd.to_string_lossy());
        }
        // On a restricted turn, never inject MCP servers (Codex `mcpToolCall` runs without an
        // app-server approval RPC) and disable web search, sub-agents, apps, and user-configured
        // MCP servers from `CODEX_HOME/config.toml`.
        let mut config = if restricted {
            Map::new()
        } else {
            codex_mcp_config(servers)
        };
        // Plugins are off in Tamma's turns.
        config.insert(PLUGINS_FEATURE.into(), json!(false));
        if restricted {
            config.insert("web_search".into(), json!("disabled"));
            for feature in RESTRICTED_DISABLED_CODEX_FEATURES {
                config.insert((*feature).into(), json!(false));
            }
            for name in disabled_user_mcp {
                config.insert(format!("mcp_servers.{name}.enabled"), json!(false));
            }
        }
        let roots = &ctx.sandbox_write_roots;
        let base = if read_only || (!shared_folder && roots.is_empty()) {
            ":read-only"
        } else {
            ":workspace"
        };
        match guard {
            // The person's `config.toml` must not loosen the sandbox (for example to
            // `danger-full-access`): Tamma says which permission profile applies.
            Guard::Closed(denied) => {
                let writes: &[PathBuf] = if read_only { &[] } else { roots };
                config.extend(profile_config(base, denied, writes, profile_tag));
            }
            // Native read-only sandbox (defense in depth).
            Guard::Ask if read_only => p["sandbox"] = json!(READ_ONLY_SANDBOX),
            // Codex's own defaults, which are read-only.
            Guard::Ask if base == ":read-only" => {}
            Guard::Ask => {
                config.extend(profile_config(base, &Denied::default(), roots, profile_tag));
            }
        }
        if let Some(level) = options.and_then(|o| o.reasoning_effort.as_deref()) {
            config.insert("model_reasoning_effort".into(), json!(level));
        }
        // An Orchestrator turn's sub-agents run on threads of their own: Codex starts none.
        if no_native_agents {
            for feature in ["features.multi_agent", "features.multi_agent_v2"] {
                config.insert(feature.into(), json!(false));
            }
        }
        if !config.is_empty() {
            p["config"] = Value::Object(config);
        }
        p
    }

    /// `config.approval_policy` when it is a plain token; otherwise Codex asks Tamma.
    fn chosen_approval_policy(instance: &ProviderInstance) -> Option<String> {
        instance
            .config
            .get("approval_policy")
            .and_then(Value::as_str)
            .and_then(|p| safe_token("approval policy", p).ok())
            .map(str::to_owned)
    }

    /// How this turn's commands are kept from the closed files. `windows` as for this computer.
    fn guard(
        &self,
        conn: &mut RpcConn,
        ctx: &DriverContext,
        exec: &TurnExecutionContext,
        windows: bool,
    ) -> Result<Guard, ProviderError> {
        if windows {
            let mut params = json!({});
            if let Some(cwd) = &ctx.cwd {
                params["cwd"] = json!(cwd.to_string_lossy());
            }
            let effective = conn
                .call(
                    "config/read",
                    params,
                    self.limits.request_timeout,
                    &exec.cancel,
                )
                .map_err(|e| call_error("config/read", e, conn))?;
            if !elevated_sandbox(&effective) {
                return Ok(Guard::Ask);
            }
        }
        Ok(Guard::Closed(Denied::find(ctx)?))
    }

    /// Starts, resumes or forks the native thread; returns its id, the model it runs, and
    /// whether the thread uses a Tamma permission profile (`tamma-*`).
    fn open_thread(
        &self,
        conn: &mut RpcConn,
        ctx: &DriverContext,
        req: &TurnRequest,
        model: &str,
        servers: &[McpServerSpec],
        exec: &TurnExecutionContext,
    ) -> Result<(String, Option<String>, bool), ProviderError> {
        let disabled_user_mcp = if req.allowed_tools.is_some() {
            // Read the effective Codex config (including trusted project `.codex/config.toml`
            // and system/user layers) for the real turn `cwd` via `config/read` before starting
            // the thread. Fail closed if `config/read` fails so no project-level ungated MCP
            // server can slip through.
            let mut read_params = json!({"includeLayers": true});
            if let Some(cwd) = &ctx.cwd {
                read_params["cwd"] = json!(cwd.to_string_lossy());
            }
            let effective = conn
                .call(
                    "config/read",
                    read_params,
                    self.limits.request_timeout,
                    &exec.cancel,
                )
                .map_err(|e| {
                    let inner = call_error("config/read", e, conn);
                    ProviderError::new(
                        ErrorKind::Unsupported,
                        format!(
                            "cannot read effective Codex config to disable ungated MCP servers on a restricted turn: {}",
                            inner.message
                        ),
                    )
                })?;
            let mut all = std::collections::BTreeSet::new();
            for name in mcp_server_names_from_config_read(&effective)? {
                all.insert(name);
            }
            for name in codex_home_mcp_server_names(ctx)? {
                all.insert(name);
            }
            all.into_iter().collect()
        } else {
            Vec::new()
        };
        let guard = self.guard(conn, ctx, exec, self.windows)?;
        if matches!(&guard, Guard::Closed(denied) if denied.closed_npmrc) {
            exec.mark_npmrc_closed();
        }
        let mut params = Self::thread_params_with_disabled_mcp(
            ctx,
            model,
            servers,
            req.options.as_ref(),
            req.no_native_agents,
            req.allowed_tools.as_deref(),
            req.sandbox_read_only,
            &disabled_user_mcp,
            &guard,
            &conn.profile_tag,
        );
        if req.require_approval_gate {
            params["approvalPolicy"] = json!("untrusted");
            params["approvalsReviewer"] = json!("user");
        }
        let method = match req.native_thread_id.as_deref() {
            Some(id) => {
                params["threadId"] = json!(safe_token("native thread id", id)?);
                if req.fork_session {
                    "thread/fork"
                } else {
                    "thread/resume"
                }
            }
            None if req.fork_session => {
                return Err(ProviderError::unsupported(
                    "forking requires a native session to fork from",
                ))
            }
            None => "thread/start",
        };
        let wanted = wanted_profile(&params).map(str::to_owned);
        let expected_read_only = req.sandbox_read_only
            || req
                .allowed_tools
                .as_deref()
                .is_some_and(crate::tool_allowlist::is_strictly_read_only)
            || (ctx.instance.account_home == crate::registry::AccountHome::Isolated
                && ctx.sandbox_write_roots.is_empty());
        let expected_network = false;
        let guard_tmp_dir = match &guard {
            Guard::Closed(denied) => denied.tmp_dir(),
            Guard::Ask => None,
        };
        let v = conn
            .call(method, params, self.limits.request_timeout, &exec.cancel)
            .map_err(|e| call_error(method, e, conn))?;
        // `thread/resume` leaves a thread that is still loaded as it was.
        if wanted.is_some()
            && v.pointer("/activePermissionProfile/id")
                .and_then(Value::as_str)
                != wanted.as_deref()
        {
            conn.kill();
            return Err(ProviderError::unsupported(OTHER_PROFILE));
        }
        if !sandbox_matches_request(
            &v,
            expected_read_only,
            expected_network,
            ctx.cwd.as_deref(),
            &ctx.sandbox_write_roots,
            guard_tmp_dir,
        ) {
            conn.kill();
            return Err(codex_refuse::refuse(
                "Tamma did not start Codex: Codex opened the thread with broader file or network access than Tamma asked for. Use another tool for this project."
                    .into(),
            ));
        }
        let id = v
            .pointer("/thread/id")
            .and_then(Value::as_str)
            .or_else(|| str_at(&v, "threadId"))
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ProviderError::new(
                    ErrorKind::Unknown,
                    format!("{method} returned no thread id"),
                )
                .uncertain()
            })?;
        if req.allowed_tools.is_some() {
            verify_thread_has_no_enabled_mcp(conn, id, self.limits.request_timeout, &exec.cancel)?;
        }
        // Emit SessionInventory from Codex's thread/start record so callers (including the
        // blocks.v1 short contract trial, CONTRACT 115) can verify whether a readable tool list
        // was reported and whether any disallowed tool is offered.
        let tools_val = v.get("tools").or_else(|| v.pointer("/thread/tools"));
        let tools_arr = tools_val.and_then(Value::as_array);
        let tools_reported = tools_arr.is_some();
        let tools_count = tools_arr.map_or(0, Vec::len);
        let tool_names: Vec<String> = tools_arr
            .into_iter()
            .flatten()
            .filter_map(|x| {
                x.as_str()
                    .or_else(|| x.get("name").and_then(Value::as_str))
                    .map(str::to_owned)
            })
            .collect();
        exec.sink.on_event(TurnEvent::SessionInventory(
            crate::driver::SessionInventory {
                tools_reported,
                tools: tools_count,
                tool_names,
                ..Default::default()
            },
        ));
        // The model the thread actually runs (the account default when none was asked for).
        let model = str_at(&v, "model")
            .and_then(|m| safe_token("model", m).ok())
            .map(str::to_owned);
        let has_tamma_profile = wanted
            .as_deref()
            .is_some_and(|p| p.starts_with(TAMMA_PROFILE));
        Ok((id.to_owned(), model, has_tamma_profile))
    }

    /// [`codex_refuse::check`] and its version now that Codex runs. Ends the process on a refusal.
    fn refuse_own_settings(
        &self,
        ctx: &DriverContext,
        conn: &mut RpcConn,
    ) -> Result<(), ProviderError> {
        self.refuse_own_settings_with_web_gate(ctx, conn, false)
    }

    fn refuse_own_settings_with_web_gate(
        &self,
        ctx: &DriverContext,
        conn: &mut RpcConn,
        strict_no_web: bool,
    ) -> Result<(), ProviderError> {
        codex_refuse::check_version(str_at(&conn.agent, "userAgent").unwrap_or_default())
            .and_then(|()| {
                codex_refuse::check_with_web_gate(ctx, &self.machine, false, strict_no_web)
            })
            .inspect_err(|_| conn.kill())
    }

    /// What `--version` of the program `exec` would run prints, asked in the same folder with the
    /// same environment: `exec` itself doesn't say its version.
    fn exec_version(
        &self,
        ctx: &DriverContext,
        cancel: &TurnControl,
    ) -> Result<String, ProviderError> {
        let launch = RpcLaunch {
            args: vec!["--version".into()],
            ..Self::app_server_launch(ctx)
        };
        let mut conn = RpcConn::new(self.launcher.launch(&launch)?, false);
        conn.close_stdin();
        let started = Instant::now();
        let mut said = String::new();
        loop {
            if cancel.is_cancelled() {
                conn.kill();
                return Err(cancelled());
            }
            if started.elapsed() >= self.limits.request_timeout {
                conn.kill();
                break;
            }
            match conn.chan.lines.recv_timeout(POLL) {
                // A wrapper can print a line of its own first.
                Ok(line) if said.is_empty() && line.starts_with("codex-cli ") => {
                    line.trim().clone_into(&mut said);
                }
                Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    conn.finish(self.limits.exit_grace);
                    break;
                }
            }
        }
        Ok(said)
    }

    /// Runs one app-server turn on `conn`. Returns the result and whether `conn` is reusable.
    fn app_server_turn(
        &self,
        conn: &mut RpcConn,
        ctx: &DriverContext,
        req: &TurnRequest,
        exec: &TurnExecutionContext,
    ) -> (Result<TurnOutcome, ProviderError>, bool) {
        let started = Instant::now();
        let model = match super::harness::optional_model(&req.model) {
            Ok(m) => m,
            Err(e) => return (Err(e), true),
        };
        let servers = merge_servers(&ctx.mcp_servers, &req.mcp_servers);
        if let Err(e) = validate_servers(&servers) {
            return (Err(e), true);
        }
        let (thread_id, thread_model, has_tamma_profile) =
            match self.open_thread(conn, ctx, req, model.unwrap_or_default(), &servers, exec) {
                Ok(opened) => opened,
                Err(e) => {
                    let reusable = conn.alive();
                    return (Err(e), reusable);
                }
            };
        let strict_no_web = req.require_builtin_web_disabled
            && req
                .allowed_tools
                .as_deref()
                .is_some_and(|t| !crate::tool_allowlist::allows_web_tools(t));
        // Codex has read its files now: look again. A refusal ends the process.
        if let Err(e) = self.refuse_own_settings_with_web_gate(ctx, conn, strict_no_web) {
            return (Err(e), false);
        }
        exec.sink.on_event(TurnEvent::SessionStarted {
            native_thread_id: thread_id.clone(),
        });
        let mut turn_params = json!({
            "threadId": thread_id,
            "model": model,
            "input": [{"type": "text", "text": prompt_text(req), "text_elements": []}],
        });
        if let Some(cwd) = &ctx.cwd {
            turn_params["cwd"] = json!(cwd);
        }
        if req.allowed_tools.is_some() || req.require_approval_gate {
            turn_params["approvalPolicy"] = json!("untrusted");
            turn_params["approvalsReviewer"] = json!("user");
        }
        if let Some(tools) = req.allowed_tools.as_deref() {
            // When the thread already runs under a `tamma-` profile, that profile extends
            // `:read-only` without network and carries the closed-paths list; sending
            // `sandboxPolicy` on `turn/start` could replace the profile. Keep it only where
            // there is no `tamma-` profile.
            if (crate::tool_allowlist::is_strictly_read_only(tools) || req.sandbox_read_only)
                && !has_tamma_profile
            {
                turn_params["sandboxPolicy"] = json!({
                    "type": "readOnly",
                    "networkAccess": false,
                });
            }
        }
        let turn = match conn.call(
            "turn/start",
            turn_params,
            self.limits.request_timeout,
            &exec.cancel,
        ) {
            Ok(v) => v,
            Err(e) => {
                let err = call_error("turn/start", e, conn);
                let reusable = conn.alive();
                return (Err(err), reusable);
            }
        };
        let mut st = CodexTurn {
            thread_id: thread_id.clone(),
            turn_id: turn
                .pointer("/turn/id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            ..CodexTurn::default()
        };
        st.models.observe(thread_model.as_deref());
        for ptr in ["/turn/model", "/model"] {
            if let Some(m) = turn
                .pointer(ptr)
                .and_then(Value::as_str)
                .and_then(|s| safe_token("model", s).ok())
            {
                st.models.observe(Some(m));
            }
        }
        let turn_started = Instant::now();
        let mut interrupted_at: Option<Instant> = None;

        let attach_codex_partial = |mut e: ProviderError, st: &CodexTurn| -> ProviderError {
            if e.partial_outcome.is_some() || (st.usage.total() == 0 && st.model_usage.is_empty()) {
                return e;
            }
            e = e.with_partial_outcome(st.build_outcome(model));
            e
        };
        let done = loop {
            let now = Instant::now();
            if exec.cancel.is_cancelled() && interrupted_at.is_none() {
                conn.snapshot_descendants();
                conn.request(
                    "turn/interrupt",
                    json!({"threadId": st.thread_id, "turnId": st.turn_id}),
                );
                interrupted_at = Some(now);
            }
            if let Some(at) = interrupted_at {
                if now.duration_since(at) >= self.limits.cancel_grace {
                    conn.kill();
                    return (Err(attach_codex_partial(cancelled(), &st)), false);
                }
            }
            if !st.saw_activity
                && !self.limits.first_activity_timeout.is_zero()
                && exec.turn_time(turn_started) >= self.limits.first_activity_timeout
            {
                conn.kill();
                return (
                    Err(attach_codex_partial(
                        ProviderError::new(
                            ErrorKind::Unavailable,
                            "the Codex app-server stalled before producing any response",
                        ),
                        &st,
                    )),
                    false,
                );
            }
            if exec.turn_time(started) >= self.limits.turn_timeout {
                conn.kill();
                return (
                    Err(attach_codex_partial(
                        ProviderError::new(ErrorKind::Unavailable, "turn timed out").uncertain(),
                        &st,
                    )),
                    false,
                );
            }
            if interrupted_at.is_none() {
                while let Some(text) = exec.try_steer() {
                    conn.request(
                        "turn/steer",
                        json!({
                            "threadId": st.thread_id,
                            "expectedTurnId": st.turn_id,
                            "input": [{"type": "text", "text": text, "text_elements": []}],
                        }),
                    );
                }
            }
            let frame = match conn.read(POLL) {
                Ok(f) => f,
                Err(ReadErr::Timeout) => continue,
                Err(ReadErr::Closed) => {
                    let stderr = conn.kill_and_stderr();
                    if interrupted_at.is_some() {
                        return (Err(attach_codex_partial(cancelled(), &st)), false);
                    }
                    let mut e = if stderr.trim().is_empty() {
                        ProviderError::new(
                            ErrorKind::Unavailable,
                            "the Codex app-server exited mid-turn",
                        )
                    } else {
                        classify_stderr(&stderr)
                    };
                    if e.kind == ErrorKind::Unknown {
                        e.kind = ErrorKind::Unavailable;
                    }
                    return (Err(attach_codex_partial(e.uncertain(), &st)), false);
                }
            };
            match frame {
                Frame::Notification { method, params } => {
                    if let Step::Done(r) = st.on_notification(&method, &params, exec) {
                        break r;
                    }
                }
                Frame::Request { id, method, params } => {
                    if !st.foreign(&params) {
                        st.saw_activity = true;
                    }
                    self.answer_request(
                        conn,
                        &st,
                        &id,
                        &method,
                        &params,
                        interrupted_at,
                        exec,
                        req.allowed_tools.as_deref(),
                        ctx.cwd.as_deref(),
                    );
                }
                // Responses to steer / interrupt requests carry nothing the turn needs.
                Frame::Response { .. } => {}
            }
        };
        if interrupted_at.is_some() || exec.cancel.is_cancelled() {
            conn.cleanup_live_descendants();
        }
        let result = done
            .map(|()| st.build_outcome(model))
            .map_err(|e| attach_codex_partial(e, &st));
        let reusable = conn.alive();
        (result, reusable)
    }

    #[allow(clippy::too_many_arguments)]
    fn answer_request(
        &self,
        conn: &mut RpcConn,
        st: &CodexTurn,
        id: &Value,
        method: &str,
        params: &Value,
        interrupted_at: Option<Instant>,
        exec: &TurnExecutionContext,
        allowed_tools: Option<&[String]>,
        cwd: Option<&Path>,
    ) {
        match method {
            m if approval_tool(m).is_some() => {
                let tool_name = approval_tool(m).unwrap_or_default();
                let mut input = params.clone();
                if tool_name == "apply_patch"
                    && !st.foreign(params)
                    && input.get("changes").is_none()
                {
                    if let Some(changes) =
                        str_at(params, "itemId").and_then(|id| st.file_changes.get(id))
                    {
                        input["changes"] = changes.clone();
                    }
                }
                let req = ApprovalRequest {
                    request_id: match id {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    },
                    tool_name: tool_name.into(),
                    input,
                    tool_use_id: str_at(params, "itemId").map(str::to_owned),
                    suggestions: None,
                    tool_set: Some(crate::tool_actions::ToolSet::Codex),
                };
                crate::tool_actions::log_if_unknown("codex", &req);
                exec.sink
                    .on_event(TurnEvent::ApprovalRequested(req.clone()));
                let decision =
                    if interrupted_at.is_some() || exec.cancel.is_cancelled() || st.foreign(params)
                    {
                        ApprovalDecision::deny("the turn is being cancelled")
                    } else {
                        crate::tool_allowlist::decide(exec, allowed_tools, cwd, &req)
                    };
                conn.respond(id, codex_approval_response(method, params, &decision));
            }
            "item/tool/requestUserInput" => {
                exec.sink
                    .on_event(TurnEvent::UserQuestionRequested(UserQuestionRequest {
                        request_id: str_at(params, "itemId")
                            .map_or_else(|| id.to_string(), str::to_owned),
                        questions: params.get("questions").cloned().unwrap_or(Value::Null),
                    }));
                let blocking = params.get("isBlocking").and_then(Value::as_bool) == Some(true);
                let answer = if blocking && interrupted_at.is_none() {
                    await_question_answer(params, exec)
                } else {
                    json!({"answers": {}})
                };
                conn.respond(id, answer);
            }
            _ => {
                conn.respond_error(id, METHOD_NOT_FOUND, "not supported by this Tamma session");
            }
        }
    }

    fn run_app_server(
        &self,
        ctx: &DriverContext,
        req: &TurnRequest,
        exec: &TurnExecutionContext,
        transport: CodexTransport,
    ) -> Result<TurnOutcome, ProviderError> {
        // Identifiers and MCP specs are validated before any process is touched.
        super::harness::optional_model(&req.model)?;
        if let Some(id) = &req.native_thread_id {
            safe_token("native thread id", id)?;
        } else if req.fork_session {
            return Err(ProviderError::unsupported(
                "forking requires a native session to fork from",
            ));
        }
        if let Some(tools) = req.allowed_tools.as_deref() {
            if !crate::tool_allowlist::allows_full_read_set(tools) {
                return Err(ProviderError::unsupported(
                    "Codex app-server requires the full read/grep/glob set on restricted turns (built-in safe read/search commands run without approval)",
                ));
            }
        }
        validate_servers(&merge_servers(&ctx.mcp_servers, &req.mcp_servers))?;
        let strict_no_web = req.require_builtin_web_disabled
            && req
                .allowed_tools
                .as_deref()
                .is_some_and(|t| !crate::tool_allowlist::allows_web_tools(t));
        let mut fresh = false;
        for attempt in 0..2 {
            // Before any process, also a pooled one; again once the thread is loaded.
            codex_refuse::check_with_web_gate(ctx, &self.machine, false, strict_no_web)?;
            let mut conn = match self.acquire(ctx, false, fresh, &exec.cancel)? {
                Acquire::Ready(c) => c,
                Acquire::NoAppServer(_)
                    if transport == CodexTransport::Auto
                        && !req.fork_session
                        && req.allowed_tools.is_none()
                        && !req.sandbox_read_only
                        && !req.require_approval_gate =>
                {
                    return self.run_exec(ctx, req, exec);
                }
                Acquire::NoAppServer(e) => return Err(e),
            };
            if let Some(pid) = conn.pid() {
                exec.record_agent_pid(pid);
            }
            self.refuse_own_settings_with_web_gate(ctx, &mut conn, strict_no_web)?;
            let (result, reusable) = self.app_server_turn(&mut conn, ctx, req, exec);
            if reusable {
                self.release(ctx, false, conn);
            }
            let zero_activity_stall = !reusable
                && matches!(
                    &result,
                    Err(e)
                        if e.kind == ErrorKind::Unavailable
                            && !e.outcome_uncertain
                            && e.message.contains("stalled before producing any response")
                );
            let other_profile = matches!(&result, Err(e) if e.message == OTHER_PROFILE);
            if attempt == 0 && (zero_activity_stall || other_profile) && !exec.cancel.is_cancelled()
            {
                fresh = other_profile;
                continue;
            }
            return result;
        }
        unreachable!("loop returns on attempt 1")
    }

    /// `exec --json` argv. Untrusted text never reaches the option parser: values are bound with
    /// `--opt=value` and the prompt follows `--`.
    pub(crate) fn exec_args(
        req: &TurnRequest,
        servers: &[McpServerSpec],
        write_roots: &[PathBuf],
        shared_folder: bool,
        denied: &Denied,
        edits: bool,
    ) -> Result<Vec<String>, ProviderError> {
        let model = super::harness::optional_model(&req.model)?;
        let mut a: Vec<String> = vec![
            "exec".into(),
            "--json".into(),
            "--skip-git-repo-check".into(),
        ];
        if let Some(model) = model {
            a.push(format!("--model={model}"));
        }
        // As for an app-server thread.
        a.push(format!("--config={PLUGINS_FEATURE}=false"));
        // As for an app-server thread, but `exec` can't ask, so there is no more network than
        // it has on its own.
        let base = if edits && (shared_folder || !write_roots.is_empty()) {
            ":workspace"
        } else {
            ":read-only"
        };
        let write_roots = if edits { write_roots } else { &[] };
        let tag = random_profile_tag();
        for (k, v) in profile_config(base, denied, write_roots, &tag) {
            a.push(format!("--config={k}={}", toml_line(&v)));
        }
        for s in servers {
            let toml_str = |v: &str| Value::String(v.to_owned()).to_string();
            a.push(format!(
                "--config=mcp_servers.{}.command={}",
                s.name,
                toml_str(&s.command)
            ));
            a.push(format!(
                "--config=mcp_servers.{}.args={}",
                s.name,
                Value::from(s.args.clone())
            ));
            a.push(format!(
                "--config=mcp_servers.{}.tool_timeout_sec={}",
                s.name,
                TOOL_TIMEOUT.as_secs()
            ));
            if !s.env.is_empty() {
                let pairs = s
                    .env
                    .iter()
                    .map(|(k, v)| format!("{} = {}", toml_str(k), toml_str(v)))
                    .collect::<Vec<_>>()
                    .join(", ");
                a.push(format!("--config=mcp_servers.{}.env={{{pairs}}}", s.name));
            }
        }
        if let Some(level) = req
            .options
            .as_ref()
            .and_then(|o| o.reasoning_effort.as_deref())
        {
            a.push(format!(
                "--config=model_reasoning_effort={}",
                Value::String(safe_token("effort", level)?.to_owned())
            ));
        }
        a.push("--".into());
        a.push(prompt_text(req));
        Ok(a)
    }

    /// The single-shot `codex exec --json` fallback (streams JSONL events as they arrive).
    fn run_exec(
        &self,
        ctx: &DriverContext,
        req: &TurnRequest,
        exec: &TurnExecutionContext,
    ) -> Result<TurnOutcome, ProviderError> {
        if req.fork_session {
            return Err(ProviderError::unsupported(
                "native session fork needs the Codex app-server transport",
            ));
        }
        let servers = merge_servers(&ctx.mcp_servers, &req.mcp_servers);
        validate_servers(&servers)?;
        if self.windows {
            return Err(codex_refuse::refuse(
                "Tamma did not start Codex: on Windows, `codex exec` can't ask before a command runs. Remove `transport` from this account's settings, or use another tool."
                    .into(),
            ));
        }
        // `exec` can't ask about a hook: every one counts.
        codex_refuse::check(ctx, &self.machine, true)?;
        codex_refuse::check_version(&self.exec_version(ctx, &exec.cancel)?)?;
        let denied = Denied::find(ctx)?;
        if denied.closed_npmrc {
            exec.mark_npmrc_closed();
        }
        let launch = RpcLaunch {
            program: Self::program(&ctx.instance),
            args: Self::exec_args(
                req,
                &servers,
                &ctx.sandbox_write_roots,
                ctx.instance.account_home != crate::registry::AccountHome::Isolated,
                &denied,
                // Nobody is asked: only what the dial lets the agent do on its own, and never
                // writable on a read-only step.
                !req.sandbox_read_only
                    && !req
                        .allowed_tools
                        .as_deref()
                        .is_some_and(crate::tool_allowlist::is_strictly_read_only)
                    && ctx.dial.is_none_or(|dial| {
                        tamma_decide::matrix::effective_level("fs.write")
                            .is_some_and(|(level, _)| level <= dial)
                    }),
            )?,
            env: ctx.env.vars().clone(),
            cwd: ctx.cwd.clone().unwrap_or_else(|| ctx.profile_root.clone()),
            agent_pids: ctx.agent_pids.clone(),
        };
        let mut conn = RpcConn::new(self.launcher.launch(&launch)?, false);
        if let Some(pid) = conn.pid() {
            exec.record_agent_pid(pid);
        }
        conn.close_stdin();
        let started = Instant::now();
        let mut kept = String::new();
        let mut tools = HashSet::new();
        let mut stream_models = crate::driver::TurnModelTracker::default();
        let mut last_usage = TokenUsage::default();
        let mut last_reported = crate::driver::UsageReported::default();
        let mut exec_model_usage: Vec<crate::driver::ModelTokenUsage> = Vec::new();
        let launched = super::harness::optional_model(&req.model)?.map(str::to_owned);
        let attach_exec_partial = |mut e: ProviderError,
                                   usage: TokenUsage,
                                   reported: crate::driver::UsageReported,
                                   models: &crate::driver::TurnModelTracker,
                                   model_usage: &[crate::driver::ModelTokenUsage],
                                   launched: &Option<String>|
         -> ProviderError {
            if e.partial_outcome.is_some() || (usage.total() == 0 && model_usage.is_empty()) {
                return e;
            }
            let (primary, aux) = models.clone().finish();
            let mut mu = model_usage.to_vec();
            mu.sort_by(|a, b| a.model.cmp(&b.model));
            e = e.with_partial_outcome(TurnOutcome {
                usage,
                model: primary,
                launched_model: launched.clone(),
                aux_models: aux,
                model_usage: mu,
                usage_reported: reported.any().then_some(reported),
                ..TurnOutcome::default()
            });
            e
        };
        loop {
            if exec.cancel.is_cancelled() {
                conn.kill();
                return Err(attach_exec_partial(
                    cancelled(),
                    last_usage,
                    last_reported,
                    &stream_models,
                    &exec_model_usage,
                    &launched,
                ));
            }
            if exec.turn_time(started) >= self.limits.turn_timeout {
                conn.kill();
                return Err(attach_exec_partial(
                    ProviderError::new(ErrorKind::Unavailable, "turn timed out").uncertain(),
                    last_usage,
                    last_reported,
                    &stream_models,
                    &exec_model_usage,
                    &launched,
                ));
            }
            let line = match conn.chan.lines.recv_timeout(POLL) {
                Ok(l) => l,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };
            let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            let ty = str_at(&v, "type").unwrap_or_default().to_owned();
            let item = v.get("item").unwrap_or(&Value::Null);
            let item_ty = str_at(item, "type").unwrap_or_default();
            let item_id = str_at(item, "id").unwrap_or_default().to_owned();
            // Record model observations from every non-user event BEFORE filtering `kept`, so
            // frames like `turn.started` establish the authoritative primary model.
            if !item_ty.eq_ignore_ascii_case("user_message")
                && !item_ty.eq_ignore_ascii_case("userMessage")
            {
                for ptr in ["/model", "/turn/model", "/thread/model", "/item/model"] {
                    if let Some(m) = v
                        .pointer(ptr)
                        .and_then(Value::as_str)
                        .and_then(|s| safe_token("model", s).ok())
                    {
                        stream_models.observe(Some(m));
                    }
                }
            }
            match ty.as_str() {
                "thread.started" => {
                    // Codex has read its files now: look again.
                    if let Err(e) = codex_refuse::check(ctx, &self.machine, true) {
                        conn.kill();
                        return Err(e);
                    }
                    if let Some(id) = str_at(&v, "thread_id") {
                        exec.sink.on_event(TurnEvent::SessionStarted {
                            native_thread_id: id.to_owned(),
                        });
                    }
                }
                "item.started" if EXEC_TOOL_ITEMS.contains(&item_ty) => {
                    if tools.insert(item_id.clone()) {
                        exec.sink.on_event(TurnEvent::ToolCallStarted {
                            call_id: item_id,
                            name: item_ty.to_owned(),
                            input: item.clone(),
                            tool_set: Some(crate::tool_actions::ToolSet::Codex),
                        });
                    }
                }
                "item.completed" => match item_ty {
                    "agent_message" => {
                        if let Some(t) = str_at(item, "text") {
                            exec.sink.on_event(TurnEvent::TextDelta { text: t.into() });
                        }
                    }
                    "reasoning" => {
                        if let Some(t) = str_at(item, "text") {
                            exec.sink
                                .on_event(TurnEvent::ThinkingDelta { text: t.into() });
                        }
                    }
                    // Only a real tool call counts as one: an `error` item (such as missing
                    // model metadata) or a plan update is no work done.
                    t if EXEC_TOOL_ITEMS.contains(&t) => {
                        let output = str_at(item, "aggregated_output")
                            .map_or_else(|| item.to_string(), str::to_owned);
                        let is_error = str_at(item, "status") == Some("failed")
                            || item
                                .get("exit_code")
                                .and_then(Value::as_i64)
                                .is_some_and(|c| c != 0);
                        exec.sink.on_event(TurnEvent::ToolCallCompleted {
                            call_id: item_id,
                            output: tamma_core::redact::sanitize(&output, TOOL_OUTPUT_BUDGET),
                            is_error,
                            exit_code: item
                                .get("exit_code")
                                .and_then(Value::as_i64)
                                .and_then(|c| i32::try_from(c).ok()),
                        });
                    }
                    _ => {}
                },
                _ => {}
            }
            if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
                // Codex exec JSONL counts are inclusive just like app-server (`input_tokens`
                // includes `cached_input_tokens`, `output_tokens` includes
                // `reasoning_output_tokens`), so normalize with `TokenUsage::from_inclusive`.
                let u_val = TokenUsage::from_inclusive(
                    u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0),
                    u.get("cached_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0),
                    u.get("reasoning_output_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    0,
                );
                let u_rep = crate::driver::UsageReported::from_keys(
                    u,
                    "input_tokens",
                    "output_tokens",
                    Some("cached_input_tokens"),
                    None,
                );
                if u_val.total() > 0 {
                    last_usage = add_usage(last_usage, u_val);
                    last_reported = last_reported.union(u_rep);
                    let u_model = ["/usage/model", "/model", "/turn/model", "/item/model"]
                        .iter()
                        .find_map(|p| {
                            v.pointer(p)
                                .and_then(Value::as_str)
                                .and_then(|s| safe_token("model", s).ok())
                        });
                    if let Some(m) = u_model {
                        crate::driver::merge_model_usage(
                            &mut exec_model_usage,
                            m,
                            u_val,
                            u_rep.any().then_some(u_rep),
                        );
                    }
                }
            }
            // Keep only what the final parse needs (tool output is not buffered).
            let wanted = match ty.as_str() {
                "item.completed" => item_ty == "agent_message",
                t => matches!(
                    t,
                    "thread.started" | "turn.started" | "turn.completed" | "turn.failed" | "error"
                ),
            };
            if wanted {
                kept.push_str(line.trim());
                kept.push('\n');
            }
        }
        let stderr = conn.finish(self.limits.exit_grace);
        match parse_codex_events(&kept) {
            Ok(mut o) => {
                stream_models.merge(o.model.as_deref(), &o.aux_models);
                let (primary, aux) = stream_models.finish();
                o.model = primary;
                o.aux_models = aux;
                if o.model_usage.is_empty() && !exec_model_usage.is_empty() {
                    exec_model_usage.sort_by(|a, b| a.model.cmp(&b.model));
                    o.model_usage = exec_model_usage;
                }
                if o.launched_model.is_none() {
                    o.launched_model = launched;
                }
                exec.sink.on_event(TurnEvent::UsageUpdated(o.usage));
                Ok(o)
            }
            Err(e) if e.kind == ErrorKind::Unknown && !stderr.trim().is_empty() => {
                let mut c = classify_stderr(&stderr);
                c.outcome_uncertain = c.kind == ErrorKind::Unknown;
                Err(attach_exec_partial(
                    c,
                    last_usage,
                    last_reported,
                    &stream_models,
                    &exec_model_usage,
                    &launched,
                ))
            }
            Err(e) => Err(attach_exec_partial(
                e,
                last_usage,
                last_reported,
                &stream_models,
                &exec_model_usage,
                &launched,
            )),
        }
    }

    /// Rolls back via `thread/turns/list` + `thread/revert` on app-servers without
    /// `thread/rollback`.
    fn revert_turns(
        &self,
        conn: &mut RpcConn,
        thread_id: &str,
        turns: u32,
        cancel: &TurnControl,
    ) -> Result<(), ProviderError> {
        let mut remaining = turns;
        let mut before: Option<String> = None;
        let mut cursor = Value::Null;
        let mut seen = HashSet::new();
        while remaining > 0 {
            if !seen.insert(cursor.to_string()) {
                return Err(ProviderError::new(
                    ErrorKind::Unknown,
                    "thread history pagination repeated a cursor",
                ));
            }
            let page = conn
                .call(
                    "thread/turns/list",
                    json!({
                        "threadId": thread_id,
                        "cursor": cursor,
                        "limit": remaining.min(100),
                        "sortDirection": "desc",
                        "itemsView": "summary",
                    }),
                    self.limits.request_timeout,
                    cancel,
                )
                .map_err(|e| call_error("thread/turns/list", e, conn))?;
            for t in page
                .get("data")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                before = str_at(t, "id").map(str::to_owned);
                remaining -= 1;
                if remaining == 0 {
                    break;
                }
            }
            cursor = page.get("nextCursor").cloned().unwrap_or(Value::Null);
            if cursor.is_null() {
                break;
            }
        }
        let Some(before) = before else {
            return Ok(());
        };
        conn.call(
            "thread/revert",
            json!({"threadId": thread_id, "beforeTurnId": before}),
            self.limits.request_timeout,
            cancel,
        )
        .map(|_| ())
        .map_err(|e| call_error("thread/revert", e, conn))
    }
}

/// `model_reasoning_effort` for the reasoning models: the `gpt-5` family also offers
/// `minimal`. Other models have no reasoning dial.
pub(crate) fn model_options(model: &str) -> Vec<ModelOption> {
    let m = model.to_ascii_lowercase();
    let levels: &[&str] = if m.starts_with("gpt-5") || m.starts_with("gpt-6") || m.contains("codex")
    {
        &["minimal", "low", "medium", "high"]
    } else if m.starts_with('o') && m.chars().nth(1).is_some_and(|c| c.is_ascii_digit()) {
        &["low", "medium", "high"]
    } else {
        return Vec::new();
    };
    vec![ModelOption {
        id: "reasoning_effort".into(),
        label: "Reasoning effort".into(),
        kind: ModelOptionKind::Select,
        choices: levels
            .iter()
            .map(|id| ModelOptionChoice {
                id: (*id).into(),
                label: title_case(id),
                is_default: *id == "medium",
            })
            .collect(),
    }]
}

impl ProviderDriver for CodexDriver {
    fn mcp_access(&self) -> crate::driver::McpAccess {
        crate::driver::McpAccess::HarnessConfig
    }

    fn capabilities(&self, ctx: &DriverContext) -> Capabilities {
        match CodexTransport::from_config(&ctx.instance.config) {
            Ok(CodexTransport::Exec) => {
                let mut c = Capabilities::none(Protocol::CliStructured);
                c.structured_turns = true;
                c.streaming = true;
                c.handoff_injection = true;
                c.cancellation = true;
                c.notes.push(
                    "transport: codex exec --json (no approval channel: tool-restricted turns fail closed)"
                        .into(),
                );
                c
            }
            Ok(t) => {
                let mut c = Capabilities::none(Protocol::AppServerRpc);
                c.structured_turns = true;
                c.streaming = true;
                c.handoff_injection = true;
                c.native_resume = true;
                c.native_fork = true;
                c.native_rollback = true;
                c.cancellation = true;
                c.usage_probe = true;
                c.model_discovery = true;
                c.enforces_tool_allowlist = true;
                c.tool_allowlist_requires_read = true;
                c.asks_before_actions = true;
                c.disables_builtin_web_tools = true;
                c.notes.push(if t == CodexTransport::Auto {
                    "transport: persistent codex app-server (exec fallback when unavailable and unrestricted)"
                        .into()
                } else {
                    "transport: persistent codex app-server".into()
                });
                c.notes.push(
                    "tool allowlist enforced via app-server approvals (approvalsReviewer=user, MCP/web_search/collab/apps disabled, read-only sandbox on strictly read-only steps; zero-read allowlists fail closed)"
                        .into(),
                );
                c
            }
            Err(e) => {
                let mut c = Capabilities::none(Protocol::AppServerRpc);
                c.notes.push(e.message);
                c
            }
        }
    }

    fn health(&self, ctx: &DriverContext) -> HealthReport {
        self.health.health(ctx)
    }

    /// Quiet Tier-1 probe: `account/rateLimits/read` on the app-server (no thread or turn).
    fn probe_usage(
        &self,
        ctx: &DriverContext,
    ) -> Result<crate::usage::UsageSnapshot, ProviderError> {
        let program = Self::program(&ctx.instance);
        let args = ["login", "status"].map(String::from);
        if crate::setup::run_status_command(ctx, &program, &args).state
            == crate::setup::AuthState::Required
        {
            return Err(ProviderError::new(
                ErrorKind::AuthExpired,
                "Sign in to Codex to check limits",
            ));
        }
        self.quiet_rpc(ctx, "account/rateLimits/read", Value::Null, |result| {
            crate::probers::codex_rate_limits_snapshot(
                &result,
                crate::clock::Clock::now_ms(&crate::clock::SystemClock),
            )
        })
    }

    /// Explicit catalog refresh: paged `model/list` on the app-server.
    fn discover_models(&self, ctx: &DriverContext) -> Result<Vec<String>, ProviderError> {
        let mut out: Vec<String> = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..8 {
            let params = match &cursor {
                Some(c) => json!({"cursor": c}),
                None => json!({}),
            };
            let page = self.quiet_rpc(ctx, "model/list", params, Ok)?;
            for id in crate::probers::model_ids(&page) {
                if !out.contains(&id) {
                    out.push(id);
                }
            }
            cursor = page
                .get("nextCursor")
                .and_then(Value::as_str)
                .filter(|c| !c.is_empty() && c.len() <= 512)
                .map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        Ok(out)
    }

    fn run_turn(
        &self,
        ctx: &DriverContext,
        req: &TurnRequest,
    ) -> Result<TurnOutcome, ProviderError> {
        let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
        let mut result = self.run_turn_streaming(ctx, req, &exec);
        let saw_tools = exec.saw_tool_activity();
        match &mut result {
            Ok(o) => o.tool_activity |= saw_tools,
            Err(e) if saw_tools => e.outcome_uncertain = true,
            Err(_) => {}
        }
        result
    }

    fn run_turn_streaming(
        &self,
        ctx: &DriverContext,
        req: &TurnRequest,
        exec: &TurnExecutionContext,
    ) -> Result<TurnOutcome, ProviderError> {
        if let Err(e) =
            crate::driver::validate_restrictions(req.allowed_tools.as_deref(), req.max_turns)
        {
            return finish_turn(exec, Err(e));
        }
        if exec.cancel.is_cancelled() {
            return finish_turn(
                exec,
                Err(ProviderError::new(
                    ErrorKind::Cancelled,
                    "turn cancelled before dispatch",
                )),
            );
        }
        let result = CodexTransport::from_config(&ctx.instance.config).and_then(|t| match t {
            CodexTransport::Exec => {
                req.reject_restricted("the Codex exec transport")?;
                self.run_exec(ctx, req, exec)
            }
            t => self.run_app_server(ctx, req, exec, t),
        });
        finish_turn(exec, result)
    }

    fn fork_session(
        &self,
        ctx: &DriverContext,
        req: &TurnRequest,
        exec: &TurnExecutionContext,
    ) -> Result<TurnOutcome, ProviderError> {
        let mut forked = req.clone();
        forked.fork_session = true;
        self.run_turn_streaming(ctx, &forked, exec)
    }

    fn rollback_session(
        &self,
        ctx: &DriverContext,
        native_thread_id: &str,
        turns: u32,
    ) -> Result<(), ProviderError> {
        if CodexTransport::from_config(&ctx.instance.config)? == CodexTransport::Exec {
            return Err(ProviderError::unsupported(
                "native rollback needs the Codex app-server transport",
            ));
        }
        let thread_id = safe_token("native thread id", native_thread_id)?.to_owned();
        if turns == 0 {
            return Ok(());
        }
        codex_refuse::check(ctx, &self.machine, false)?;
        let cancel = TurnControl::new();
        let mut conn = match self.acquire(ctx, false, false, &cancel)? {
            Acquire::Ready(c) => c,
            Acquire::NoAppServer(e) => return Err(e),
        };
        self.refuse_own_settings(ctx, &mut conn)?;
        let resumed = conn
            .call(
                "thread/resume",
                json!({"threadId": thread_id}),
                self.limits.request_timeout,
                &cancel,
            )
            .map_err(|e| call_error("thread/resume", e, &mut conn));
        let result = resumed.and_then(|_| {
            // Codex has read its files now: look again.
            self.refuse_own_settings(ctx, &mut conn)?;
            match conn.call(
                "thread/rollback",
                json!({"threadId": thread_id, "numTurns": turns}),
                self.limits.request_timeout,
                &cancel,
            ) {
                Ok(_) => Ok(()),
                Err(CallError::Rpc(r)) if r.code == METHOD_NOT_FOUND => {
                    self.revert_turns(&mut conn, &thread_id, turns, &cancel)
                }
                Err(e) => Err(call_error("thread/rollback", e, &mut conn)),
            }
        });
        // Not kept: the thread is loaded there without the settings a turn gives it.
        conn.kill();
        result
    }
}

#[cfg(test)]
mod shared_folder_tests {
    use super::*;
    use crate::launch_env::LaunchEnv;
    use crate::profiles::ProfileLayout;
    use crate::registry::{AccountHome, InstanceSpec, Registry};

    fn ctx(home: AccountHome) -> (tempfile::TempDir, DriverContext) {
        let tmp = tempfile::tempdir().unwrap();
        let layout = ProfileLayout::new(tmp.path().join("providers")).unwrap();
        let mut reg = Registry::default();
        let inst = reg
            .create(
                InstanceSpec {
                    account_home: home,
                    instance_id: "codex".into(),
                    driver: "codex".into(),
                    ..InstanceSpec::default()
                },
                1,
            )
            .unwrap()
            .clone();
        let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
        let home_str = tmp.path().to_string_lossy().into_owned();
        let env = LaunchEnv::build(
            &inst,
            &profile,
            &[
                ("HOME".into(), home_str.clone()),
                ("USERPROFILE".into(), home_str),
            ],
            None,
        );
        let ctx = DriverContext {
            instance: inst,
            env,
            profile_root: profile.root,
            cwd: None,
            mcp_servers: Vec::new(),
            agent_pids: tamma_core::agent_pids::AgentPidRegistry::new(),
            sandbox_write_roots: Vec::new(),
            read_roots: Vec::new(),
            dial: None,
        };
        (tmp, ctx)
    }

    /// The profile `p` selects: its name and what is set for `key` in it.
    fn profile(p: &Value) -> impl Fn(&str) -> Value + '_ {
        let name = wanted_profile(p).expect("a profile");
        assert!(name.starts_with(TAMMA_PROFILE), "{p}");
        // A `sandbox` field would replace the profile.
        assert!(p.get("sandbox").is_none(), "{p}");
        move |key: &str| p["config"][format!("permissions.{name}.{key}")].clone()
    }

    #[test]
    fn each_account_gets_a_profile_of_tammas() {
        for (home, base) in [
            (AccountHome::System, ":workspace"),
            (
                AccountHome::Custom("/home/dev/.codex-work".into()),
                ":workspace",
            ),
            (AccountHome::Isolated, ":read-only"),
        ] {
            let (_tmp, ctx) = ctx(home.clone());
            let p = CodexDriver::thread_params(&ctx, "gpt-5", &[], None, false, None);
            let set = profile(&p);
            assert_eq!(set("extends"), base, "{home:?}: {p}");
            // Network is always off for Codex commands.
            assert_eq!(set("network.enabled"), false, "{home:?}: {p}");
            assert!(
                set("network.allow_local_binding").is_null(),
                "{home:?}: {p}"
            );
            // Every turn asks Tamma so Tamma's rules hold on shared-folder turns too.
            assert_eq!(p["approvalPolicy"], "untrusted", "{home:?}");
            assert_eq!(p["approvalsReviewer"], "user", "{p}");
        }
        // Network stays off even when an explicit approval policy is configured.
        let (_tmp, mut ctx) = ctx(AccountHome::Isolated);
        ctx.instance.config = json!({"approval_policy": "never"});
        let p = CodexDriver::thread_params(&ctx, "gpt-5", &[], None, false, None);
        assert_eq!(p["approvalPolicy"], "never");
        assert_eq!(profile(&p)("network.enabled"), false, "{p}");
    }

    /// Reading steps (`sandbox_read_only: true`, e.g. `research`) force `:read-only` even when
    /// `allowed_tools` includes shell reads, and keep network off.
    #[test]
    fn reading_step_forces_read_only_profile_and_no_network() {
        let (_tmp, ctx) = ctx(AccountHome::System);
        let tools = ["Read", "Grep", "Glob", "Bash"].map(str::to_owned);
        let guard = Guard::Closed(Denied::find(&ctx).unwrap());
        let p = CodexDriver::thread_params_with_disabled_mcp(
            &ctx,
            "gpt-5",
            &[],
            None,
            false,
            Some(&tools),
            true,
            &[],
            &guard,
            "0000000000000000",
        );
        let set = profile(&p);
        assert_eq!(set("extends"), ":read-only", "{p}");
        assert_eq!(set("network.enabled"), false, "{p}");
        assert_eq!(p["approvalPolicy"], "untrusted", "{p}");
        // Per-run temp dir is writable and wired into TMPDIR/TEMP/TMP.
        let tmp = match &guard {
            Guard::Closed(d) => d.tmp_dir().expect("per-run tmp dir").to_path_buf(),
            Guard::Ask => unreachable!(),
        };
        assert_eq!(
            set("filesystem")[tmp.to_string_lossy().as_ref()],
            "write",
            "{p}"
        );
        assert_eq!(
            p["config"]["shell_environment_policy.set.TMPDIR"],
            json!(tmp.to_string_lossy())
        );
    }

    #[test]
    fn sandbox_matches_request_allows_only_tmp_dir_on_read_only_steps() {
        let tmp = PathBuf::from("/state/codex-tmp/run1");
        let cwd = PathBuf::from("/home/dev/proj");
        let ok_ro = json!({
            "sandbox": {
                "type": "workspaceWrite",
                "writableRoots": ["/state/codex-tmp/run1"],
                "networkAccess": false,
                "excludeTmpdirEnvVar": true,
                "excludeSlashTmp": true,
            }
        });
        assert!(sandbox_matches_request(
            &ok_ro,
            true,
            false,
            Some(&cwd),
            &[],
            Some(&tmp),
        ));
        let bad_omitted_roots = json!({
            "sandbox": {
                "type": "workspaceWrite",
                "networkAccess": false,
            }
        });
        assert!(!sandbox_matches_request(
            &bad_omitted_roots,
            true,
            false,
            Some(&cwd),
            &[],
            Some(&tmp),
        ));
        let bad_empty_ws = json!({
            "sandbox": {
                "type": "workspaceWrite",
                "writableRoots": [],
                "networkAccess": false,
            }
        });
        assert!(!sandbox_matches_request(
            &bad_empty_ws,
            true,
            false,
            Some(&cwd),
            &[],
            Some(&tmp),
        ));
        let bad_cwd = json!({
            "sandbox": {
                "type": "workspaceWrite",
                "writableRoots": ["/home/dev/proj"],
                "networkAccess": false,
            }
        });
        assert!(!sandbox_matches_request(
            &bad_cwd,
            true,
            false,
            Some(&cwd),
            &[],
            Some(&tmp),
        ));
        let bad_net = json!({
            "sandbox": {
                "type": "readOnly",
                "networkAccess": true,
            }
        });
        assert!(!sandbox_matches_request(
            &bad_net,
            true,
            false,
            Some(&cwd),
            &[],
            Some(&tmp),
        ));
    }

    /// The name says what is in the profile, so a thread that runs an older list is noticed.
    #[test]
    fn another_list_is_another_profile() {
        let name = |base: &str, denied: &[&str], roots: &[PathBuf]| {
            let config = profile_config(base, &Denied::of(denied), roots, "0000000000000000");
            config[0].1.as_str().unwrap().to_owned()
        };
        let one = name(":workspace", &["/a/.env"], &[]);
        assert_eq!(one, name(":workspace", &["/a/.env"], &[]));
        // Distinct tags produce distinct profile names for the exact same list.
        let other_tag = profile_config(
            ":workspace",
            &Denied::of(&["/a/.env"]),
            &[],
            &random_profile_tag(),
        )[0]
        .1
        .as_str()
        .unwrap()
        .to_owned();
        assert_ne!(one, other_tag);
        for other in [
            name(":workspace", &["/a/.env", "/a/b/.env"], &[]),
            name(":workspace", &["/a/.env"], &["/w".into()]),
            name(":read-only", &["/a/.env"], &[]),
        ] {
            assert_ne!(one, other);
        }
    }

    /// `TAMMA_SANDBOX_WRITE_ROOTS`: every Codex thread may write in the project and the roots,
    /// whatever folder the account signs in from.
    #[test]
    fn write_roots_become_codex_writable_roots() {
        for home in [
            AccountHome::System,
            AccountHome::Custom("/home/dev/.codex-work".into()),
            AccountHome::Isolated,
        ] {
            let (_tmp, mut ctx) = ctx(home.clone());
            ctx.sandbox_write_roots = vec!["/bench/out".into(), "/bench/cache".into()];
            let p = CodexDriver::thread_params(&ctx, "gpt-5", &[], None, false, None);
            let set = profile(&p);
            assert_eq!(set("extends"), ":workspace", "{home:?}: {p}");
            for root in ["/bench/out", "/bench/cache"] {
                assert_eq!(set("filesystem")[root], "write", "{home:?}: {p}");
            }
        }
    }

    #[test]
    fn exec_gets_the_same_closed_files() {
        let req = TurnRequest::new("wf", "a", "gpt-5", "go");
        let denied = Denied::of(&["/p/a \"b\"/.env"]);
        let roots = [PathBuf::from("/bench/a b")];
        for (roots, shared, edits, base) in [
            (&[][..], true, true, ":workspace"),
            (&[][..], false, true, ":read-only"),
            (&roots[..], true, true, ":workspace"),
            (&roots[..], false, true, ":workspace"),
            // The dial is below edits in the project.
            (&[][..], true, false, ":read-only"),
            (&roots[..], true, false, ":read-only"),
        ] {
            let args = CodexDriver::exec_args(&req, &[], roots, shared, &denied, edits).unwrap();
            let prompt = args.iter().position(|a| a == "--").unwrap();
            // As Codex reads them: a key, `=` and a TOML value.
            let config: toml::Table = args[..prompt]
                .iter()
                .filter_map(|a| a.strip_prefix("--config="))
                .map(|a| a.split_once('=').unwrap())
                .map(|(k, v)| {
                    let v: toml::Table = toml::from_str(&format!("v = {v}")).unwrap();
                    (k.to_owned(), v["v"].clone())
                })
                .collect();
            let name = config["default_permissions"].as_str().unwrap();
            let get = |k: &str| config.get(&format!("permissions.{name}.{k}"));
            assert_eq!(get("extends").unwrap().as_str(), Some(base));
            let files = get("filesystem").unwrap();
            assert_eq!(files["/p/a \"b\"/.env"].as_str(), Some("deny"));
            assert_eq!(
                files.get("/bench/a b").is_some(),
                edits && !roots.is_empty()
            );
            assert_eq!(
                get("network.enabled").and_then(toml::Value::as_bool),
                Some(false),
                "{args:?}"
            );
            assert!(!args.iter().any(|a| a.starts_with("--sandbox")));
        }
    }

    /// Windows without Codex's elevated sandbox: no closed paths, which would stop commands
    /// there, and `approvalPolicy: "untrusted"`.
    #[test]
    fn where_codex_cant_close_files_every_command_asks() {
        for (effective, elevated) in [
            (json!({"config": {}}), false),
            (
                json!({"config": {"windows": {"sandbox": "unelevated"}}}),
                false,
            ),
            (
                json!({"config": {"windows": {"sandbox": "elevated"}}}),
                true,
            ),
            (
                json!({"config": {"features": {"elevated_windows_sandbox": true}}}),
                true,
            ),
            (
                json!({"config": {"windows": {"sandbox": "unelevated"},
                    "features": {"elevated_windows_sandbox": true}}}),
                false,
            ),
        ] {
            assert_eq!(elevated_sandbox(&effective), elevated, "{effective}");
        }
        let params = |home: AccountHome, tools: Option<&[String]>| {
            let (_tmp, mut ctx) = ctx(home);
            // Not even an account's own setting changes it.
            ctx.instance.config = json!({"approval_policy": "never"});
            let guard = Guard::Ask;
            CodexDriver::thread_params_with_disabled_mcp(
                &ctx,
                "m",
                &[],
                None,
                false,
                tools,
                false,
                &[],
                &guard,
                "0000000000000000",
            )
        };
        let p = params(AccountHome::System, None);
        assert_eq!(p["approvalPolicy"], "untrusted");
        assert_eq!(profile(&p)("extends"), ":workspace");
        assert!(profile(&p)("filesystem").is_null(), "{p}");
        let p = params(AccountHome::Isolated, None);
        assert_eq!(p["approvalPolicy"], "untrusted");
        assert_eq!((wanted_profile(&p), p.get("sandbox")), (None, None));
        let read = ["Read", "Grep", "Glob"].map(str::to_owned);
        let p = params(AccountHome::System, Some(&read));
        assert_eq!(p["sandbox"], READ_ONLY_SANDBOX);
        assert_eq!(wanted_profile(&p), None);
    }

    #[test]
    fn an_orchestrator_turn_turns_codex_sub_agents_off() {
        let (_tmp, ctx) = ctx(AccountHome::Isolated);
        let p = CodexDriver::thread_params(&ctx, "gpt-5", &[], None, true, None);
        assert_eq!(p["config"]["features.multi_agent"], false, "{p}");
        assert_eq!(p["config"]["features.multi_agent_v2"], false, "{p}");
        let p = CodexDriver::thread_params(&ctx, "gpt-5", &[], None, false, None);
        assert!(p["config"].get("features.multi_agent").is_none(), "{p}");
    }

    #[test]
    fn ui_directives_and_commentary_never_corrupt_final_json_reply() {
        let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
        let mut st = CodexTurn {
            thread_id: "th-1".into(),
            turn_id: "tu-1".into(),
            ..CodexTurn::default()
        };
        // Intermediate commentary with braces AND a Codex UI leaf directive.
        st.on_notification(
            "item/completed",
            &json!({
                "threadId": "th-1",
                "turnId": "tu-1",
                "item": {
                    "type": "agentMessage",
                    "id": "m1",
                    "phase": "commentary",
                    "text": "Checked /api/groups/{id}\n::browser-complete{title=\"Could not access browser\"}"
                }
            }),
            &exec,
        );
        // Terminal answer, even with a stray UI directive before the JSON object.
        st.on_notification(
            "item/completed",
            &json!({
                "threadId": "th-1",
                "turnId": "tu-1",
                "item": {
                    "type": "agentMessage",
                    "id": "m2",
                    "phase": "final_answer",
                    "text": "::browser-complete{title=\"Confirmed browser access unavailable\"}\n{\"status\":\"succeeded\"}"
                }
            }),
            &exec,
        );
        assert_eq!(st.output(), "{\"status\":\"succeeded\"}");

        // Legacy/phaseless messages still join in order, with UI directives dropped.
        let mut legacy = CodexTurn {
            thread_id: "th-2".into(),
            turn_id: "tu-2".into(),
            ..CodexTurn::default()
        };
        legacy.on_notification(
            "item/completed",
            &json!({
                "threadId": "th-2",
                "turnId": "tu-2",
                "item": {
                    "type": "agentMessage",
                    "id": "m1",
                    "text": "Tests passed.\n::browser-complete{title=\"Attempted local browser verification\"}"
                }
            }),
            &exec,
        );
        legacy.on_notification(
            "item/completed",
            &json!({
                "threadId": "th-2",
                "turnId": "tu-2",
                "item": {
                    "type": "agentMessage",
                    "id": "m2",
                    "text": "{\"status\":\"succeeded\"}"
                }
            }),
            &exec,
        );
        assert_eq!(legacy.output(), "Tests passed.\n{\"status\":\"succeeded\"}");

        // Fenced code blocks and Rust paths are untouched.
        let fenced = "```md\n::browser-complete{title=\"example\"}\n```\n::std::fmt::Result";
        assert_eq!(
            crate::drivers::harness::strip_codex_ui_directives(fenced),
            fenced
        );

        // `codex exec --json` uses the exact same phase + directive assembly.
        let jsonl = [
            json!({"type": "thread.started", "thread_id": "th-3"}).to_string(),
            json!({"type": "item.completed", "item": {"type": "agent_message", "phase": "commentary", "text": "::browser-complete{title=\"x\"}\nWorking on {id}"}}).to_string(),
            json!({"type": "item.completed", "item": {"type": "agent_message", "phase": "final_answer", "text": "::browser-complete{title=\"y\"}\n{\"status\":\"succeeded\"}"}}).to_string(),
            json!({"type": "turn.completed", "usage": {"input_tokens": 10, "output_tokens": 5}}).to_string(),
        ]
        .join("\n");
        let parsed = parse_codex_events(&jsonl).unwrap();
        assert_eq!(parsed.output, "{\"status\":\"succeeded\"}");
    }
}

#[cfg(test)]
mod notification_tests;

#[cfg(test)]
mod question_tests {
    use super::*;

    /// A question waits for a person as long as they take. On a turn no person attends it
    /// ends with the approval bound.
    #[test]
    fn a_question_waits_for_the_person_however_long_they_take() {
        let params = json!({"questions": [{"id": "which"}]});
        for attends in [true, false] {
            let mut exec = TurnExecutionContext::default().with_person_attending(attends);
            let answer = exec.steer_channel();
            let exec = Arc::new(exec);
            let asked = {
                let (exec, params) = (exec.clone(), params.clone());
                std::thread::spawn(move || await_question_answer(&params, &exec))
            };
            let give_up = Instant::now() + Duration::from_secs(10);
            while !exec.person_wait().waiting() {
                assert!(Instant::now() < give_up, "no question");
                std::thread::yield_now();
            }
            exec.person_wait().advance(Duration::from_secs(72 * 3600));
            std::thread::sleep(Duration::from_millis(300));
            assert_eq!(asked.is_finished(), !attends);
            let _ = answer.send("sqlite".into());
            let got = asked.join().unwrap();
            assert_eq!(got.to_string().contains("sqlite"), attends, "{got}");
        }
    }

    #[test]
    fn restricted_thread_params_sets_web_search_disabled() {
        let tmp = tempfile::tempdir().unwrap();
        let layout = crate::profiles::ProfileLayout::new(tmp.path().join("providers")).unwrap();
        let mut reg = crate::registry::Registry::default();
        let inst = reg
            .create(
                crate::registry::InstanceSpec {
                    account_home: crate::registry::AccountHome::Isolated,
                    instance_id: "codex-param-test".into(),
                    driver: "codex".into(),
                    ..crate::registry::InstanceSpec::default()
                },
                1,
            )
            .unwrap()
            .clone();
        let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
        let env = crate::launch_env::LaunchEnv::build(&inst, &profile, &[], None);
        let ctx = DriverContext {
            instance: inst,
            env,
            profile_root: profile.root,
            cwd: Some(tmp.path().to_path_buf()),
            mcp_servers: Vec::new(),
            agent_pids: tamma_core::agent_pids::AgentPidRegistry::new(),
            sandbox_write_roots: Vec::new(),
            read_roots: Vec::new(),
            dial: None,
        };
        let tools = vec!["read".to_owned(), "grep".to_owned(), "glob".to_owned()];
        let params = CodexDriver::thread_params_with_disabled_mcp(
            &ctx,
            "gpt-5.3-codex",
            &[],
            None,
            false,
            Some(&tools),
            true,
            &[],
            &Guard::Ask,
            "0000000000000000",
        );
        assert_eq!(params["config"]["web_search"], json!("disabled"));
    }
}
