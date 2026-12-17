//! Extra official-harness adapters (Wave 13C): OpenCode, Pi, Cursor CLI and Gemini CLI.
//!
//! Each adapter launches the user's **own** installed harness inside the instance's isolated
//! launch environment (empty base env, private profile) and reads its documented structured
//! output through a line-oriented peer — the same testable pattern as the Claude adapter. The
//! peer is created by a [`PeerConnector`], so tests (and future sidecars) can substitute an
//! in-process mock.
//!
//! | Driver | Launch | Wire |
//! |---|---|---|
//! | `opencode` | `opencode run --format=json --model=… [--session=…] -- <prompt>` (default) or a Tamma-owned `opencode serve` bridge (`config.transport = "serve_bridge"`, absolute `config.bridge_command`) | JSONL part events (`step_start`, `text`, `reasoning`, `tool_use`, `step_finish`, `error`) plus server-bus events (`message.part.delta`, `permission.asked`, `session.idle`, `session.error`) |
//! | `pi` | `pi --mode rpc --model … [--session <file> \| --fork <file>]` | Pi RPC JSONL (`prompt` / `steer` / `abort` / `get_state` in; `message_update`, `tool_execution_*`, `extension_ui_request`, `agent_end`, `response` out) |
//! | `cursor` | `cursor-agent --print --output-format=stream-json --model=… [--resume=…] -- <prompt>` | stream-json (`system`, `assistant`, `tool_call`, `result`) |
//! | `gemini` | `gemini --output-format=stream-json --model=… [--resume=…] --prompt=<prompt>` | stream-json (`init`, `message`, `tool_use`, `tool_result`, `error`, `result`) |
//!
//! Untrusted text never reaches an option parser: identifiers must be plain tokens, session file
//! paths must be absolute, and prompts are bound after `--`, with `--opt=value` or sent as JSON.
//!
//! OpenCode scoping: MCP servers are injected through `OPENCODE_CONFIG_CONTENT` under per-thread
//! names (`tamma-mcp-<thread>`), so threads sharing a directory never replace each other's entry,
//! and every approval reply is `once` — an "allow for session" decision becomes Tamma's own rule
//! for the session instead of widening OpenCode's project-wide grants.

use std::collections::{HashMap, HashSet};
use std::fmt::Debug;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use tamma_core::process::Cmd;

use serde_json::{json, Map, Value};

use crate::driver::{
    ApprovalDecision, ApprovalRequest, Capabilities, CollectingSink, DriverContext, ErrorKind,
    HealthReport, McpServerSpec, Protocol, ProviderDriver, ProviderError, TokenUsage, TurnEvent,
    TurnExecutionContext, TurnOutcome, TurnRequest,
};
use crate::drivers::claude::SessionLimits;
use crate::drivers::harness::{classify_text, safe_token, HarnessDriver, HarnessSpec};
use crate::ids::DriverKind;
use crate::mcp_config::{merge_servers, validate_servers, McpConfigFile};

const MAX_LINE: usize = 16 * 1024 * 1024;
const TOOL_OUTPUT_BUDGET: usize = 64 * 1024;
const STDERR_BUDGET: u64 = 64 * 1024;
const POLL: Duration = Duration::from_millis(20);

// ---------------------------------------------------------------------------------------------
// Peer transport.
// ---------------------------------------------------------------------------------------------

/// Process control for a running peer.
pub trait PeerControl: Send {
    fn kill(&mut self);
    /// Waits up to `timeout` for exit; `true` once the peer has exited.
    fn wait_for(&mut self, timeout: Duration) -> bool;
    /// OS process ID of the peer when backed by a child process.
    fn pid(&self) -> Option<u32> {
        None
    }
}

/// A connected peer: writable stdin, stdout lines (channel disconnect = EOF), process control and
/// an optional bounded stderr capture.
pub struct PeerIo {
    pub stdin: Option<Box<dyn Write + Send>>,
    pub lines: mpsc::Receiver<String>,
    pub control: Box<dyn PeerControl>,
    pub stderr: Option<std::thread::JoinHandle<String>>,
}

impl Debug for PeerIo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PeerIo")
            .field("stdin_open", &self.stdin.is_some())
            .finish_non_exhaustive()
    }
}

impl PeerIo {
    /// Writes one JSONL frame; a failed write closes stdin.
    fn send(&mut self, frame: &Value) -> bool {
        let Some(w) = self.stdin.as_mut() else {
            return false;
        };
        let mut line = frame.to_string();
        line.push('\n');
        let ok = w
            .write_all(line.as_bytes())
            .and_then(|()| w.flush())
            .is_ok();
        if !ok {
            self.stdin = None;
        }
        ok
    }

    fn take_stderr(&mut self) -> String {
        self.stderr
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default()
    }
}

/// What to launch for one turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerLaunch {
    pub program: String,
    pub args: Vec<String>,
    /// Extra variables layered over the instance launch env (never credentials).
    pub env: Vec<(String, String)>,
    pub cwd: PathBuf,
}

/// Creates peers. The default [`ProcessConnector`] spawns a child process.
pub trait PeerConnector: Send + Sync + Debug {
    fn connect(&self, launch: &PeerLaunch, ctx: &DriverContext) -> Result<PeerIo, ProviderError>;
}

/// Spawns the harness from an empty environment plus the instance launch env.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessConnector;

struct ChildControl(
    Child,
    #[allow(dead_code)] tamma_core::agent_pids::AgentPidGuard,
);

impl PeerControl for ChildControl {
    fn kill(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }

    fn pid(&self) -> Option<u32> {
        Some(self.0.id())
    }

    fn wait_for(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            match self.0.try_wait() {
                Ok(Some(_)) | Err(_) => return true,
                Ok(None) if Instant::now() >= deadline => return false,
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }
}

/// Discards input through the next newline without buffering it.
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

/// Splits a reader into lines on a background thread; oversized lines are dropped.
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

fn spawn_stderr_reader(mut r: impl Read + Send + 'static) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut r).take(STDERR_BUDGET).read_to_end(&mut buf);
        let _ = std::io::copy(&mut r, &mut std::io::sink());
        String::from_utf8_lossy(&buf).into_owned()
    })
}

impl PeerConnector for ProcessConnector {
    fn connect(&self, launch: &PeerLaunch, ctx: &DriverContext) -> Result<PeerIo, ProviderError> {
        let not_started = |e: std::io::Error| {
            crate::detect::refused_launch(&e).unwrap_or_else(|| {
                let msg = if e.kind() == std::io::ErrorKind::NotFound {
                    format!("`{}` is not installed on the isolated PATH", launch.program)
                } else {
                    format!("could not start the harness: {}", e.kind())
                };
                ProviderError::new(ErrorKind::Unavailable, msg)
            })
        };
        let mut env: Vec<(String, String)> = ctx
            .env
            .vars()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (k, v) in &launch.env {
            env.retain(|(ek, _)| !ek.eq_ignore_ascii_case(k));
            env.push((k.clone(), v.clone()));
        }
        // Resolved like every program Tamma starts; an npm `.cmd` runs as its Node and script
        // (Gemini, OpenCode and Cursor take the message as an argument).
        let (resolved, args) =
            crate::detect::launch_target(&launch.program, &launch.args, &env, cfg!(windows))
                .map_err(not_started)?;
        let mut cmd = Cmd::new(resolved);
        // The agent CLI for a turn.
        cmd.act_as("model.turn");
        cmd.args(args)
            .env_clear()
            .envs(ctx.env.vars())
            .envs(launch.env.iter().map(|(k, v)| (k, v)))
            .env(tamma_core::AGENT_SESSION_ENV, "1")
            .current_dir(&launch.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        ProviderError::seal_before_launch(&ctx.agent_pids)?;
        let mut child = cmd.spawn_retrying().map_err(not_started)?;
        let pid_guard = ctx.agent_pids.register(child.id());
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ProviderError::new(
                ErrorKind::Unavailable,
                "the harness has no stdio pipes",
            ));
        };
        Ok(PeerIo {
            stdin: Some(Box::new(stdin)),
            lines: spawn_line_reader(stdout),
            control: Box::new(ChildControl(child, pid_guard)),
            stderr: Some(spawn_stderr_reader(stderr)),
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Codecs.
// ---------------------------------------------------------------------------------------------

/// How a turn ended, as reported by the harness.
#[derive(Debug, Clone, Default, PartialEq)]
struct Final {
    usage: Option<TokenUsage>,
    cost_micros: Option<i64>,
    /// Used only when no text deltas streamed.
    output: Option<String>,
    native_thread_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
enum Inbound {
    Event(TurnEvent),
    Approval(ApprovalRequest),
    /// A frame the codec needs written back (e.g. a state query).
    Send(Value),
    Done(Result<Final, ProviderError>),
}

trait Codec: Send {
    /// Whether the harness reads protocol frames from stdin for the whole turn. When `false`,
    /// stdin is closed right after the opening frames (some CLIs read stdin until EOF).
    fn interactive(&self) -> bool;
    /// Whether the codec is still waiting for the peer to confirm its effective pre-execution
    /// permission policy before sending the prompt (fail-closed two-phase handshake).
    fn awaiting_policy_confirmation(&self) -> bool {
        false
    }
    fn decode(&mut self, frame: Value) -> Vec<Inbound>;
    fn approval_frame(
        &self,
        _req: &ApprovalRequest,
        _decision: &ApprovalDecision,
    ) -> Option<Value> {
        None
    }
    fn interrupt_frame(&mut self) -> Option<Value> {
        None
    }
    fn steer_frame(&mut self, _text: &str) -> Option<Value> {
        None
    }
    /// The verdict when stdout ends without an explicit terminal frame.
    fn on_eof(&mut self) -> Option<Result<Final, ProviderError>> {
        None
    }
}

fn s_at<'a>(v: &'a Value, ptr: &str) -> Option<&'a str> {
    v.pointer(ptr).and_then(Value::as_str)
}

fn n_at(v: &Value, ptr: &str) -> u64 {
    v.pointer(ptr).and_then(Value::as_u64).unwrap_or(0)
}

fn usd_micros(v: Option<&Value>) -> Option<i64> {
    v.and_then(Value::as_f64)
        .filter(|c| c.is_finite() && *c >= 0.0)
        .map(|c| (c * 1_000_000.0).round() as i64)
}

fn add_usage(a: TokenUsage, b: TokenUsage) -> TokenUsage {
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

fn tool_output(v: Option<&Value>) -> String {
    let text = match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|i| {
                i.get("text")
                    .and_then(Value::as_str)
                    .map_or_else(|| i.to_string(), str::to_owned)
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Some(other) => other.to_string(),
    };
    tamma_core::redact::sanitize(&text, TOOL_OUTPUT_BUDGET)
}

/// Emits `SessionStarted` once.
#[derive(Debug, Default)]
struct SessionNote(Option<String>);

impl SessionNote {
    fn note(&mut self, id: Option<&str>, out: &mut Vec<Inbound>) {
        if self.0.is_some() {
            return;
        }
        if let Some(id) = id.filter(|s| !s.is_empty()) {
            self.0 = Some(id.to_owned());
            out.push(Inbound::Event(TurnEvent::SessionStarted {
                native_thread_id: id.to_owned(),
            }));
        }
    }
}

// --- OpenCode --------------------------------------------------------------------------------

#[derive(Debug, Default)]
struct OpenCodeCodec {
    interactive: bool,
    /// When `true` (restricted `serve_bridge` turn), the bridge MUST explicitly confirm that
    /// the running OpenCode server + session applied the effective `permission: {"*": "ask"}`
    /// policy BEFORE Desktop sends the prompt frame.
    require_permission_policy: bool,
    permission_policy_confirmed: bool,
    /// Prompt held back until effective policy is confirmed on the actual server + session.
    deferred_prompt: Option<String>,
    /// Requested session id on resume (`req.native_thread_id`), if any. On restricted turns,
    /// policy confirmation and every subsequent event must match this session id.
    expected_session: Option<String>,
    session: SessionNote,
    /// Characters already emitted per text/reasoning part id.
    streamed: HashMap<String, usize>,
    tools_started: HashSet<String>,
    tools_done: HashSet<String>,
    usage: TokenUsage,
    cost: Option<i64>,
    saw_step_finish: bool,
}

/// True only when an OpenCode effective permission map sets `"*": "ask"` and contains no
/// `"allow"` override that could bypass pre-execution permission prompts.
fn opencode_policy_enforces_ask(policy: &Value) -> bool {
    let Some(obj) = policy.as_object() else {
        return false;
    };
    if obj.get("*").and_then(Value::as_str) != Some("ask") {
        return false;
    }
    obj.values()
        .all(|v| matches!(v.as_str(), Some("ask" | "deny")))
}

impl OpenCodeCodec {
    /// Emits the not-yet-streamed suffix of a part's full text.
    fn part_text(&mut self, part_id: &str, full: &str, thinking: bool, out: &mut Vec<Inbound>) {
        let seen = self.streamed.get(part_id).copied().unwrap_or(0);
        let tail = full.get(seen..).unwrap_or_default();
        if tail.is_empty() {
            return;
        }
        self.streamed.insert(part_id.to_owned(), full.len());
        out.push(Inbound::Event(if thinking {
            TurnEvent::ThinkingDelta { text: tail.into() }
        } else {
            TurnEvent::TextDelta { text: tail.into() }
        }));
    }

    fn part_delta(&mut self, part_id: &str, delta: &str, thinking: bool, out: &mut Vec<Inbound>) {
        if delta.is_empty() {
            return;
        }
        *self.streamed.entry(part_id.to_owned()).or_insert(0) += delta.len();
        out.push(Inbound::Event(if thinking {
            TurnEvent::ThinkingDelta { text: delta.into() }
        } else {
            TurnEvent::TextDelta { text: delta.into() }
        }));
    }

    fn tool_part(&mut self, part: &Value, out: &mut Vec<Inbound>) {
        let id = s_at(part, "/callID")
            .or_else(|| s_at(part, "/id"))
            .unwrap_or_default()
            .to_owned();
        let state = part.get("state").unwrap_or(&Value::Null);
        if self.tools_started.insert(id.clone()) {
            out.push(Inbound::Event(TurnEvent::ToolCallStarted {
                call_id: id.clone(),
                name: s_at(part, "/tool").unwrap_or_default().into(),
                input: state.get("input").cloned().unwrap_or(Value::Null),
                tool_set: Some(crate::tool_actions::ToolSet::OpenCode),
            }));
        }
        let status = s_at(state, "/status").unwrap_or_default();
        if matches!(status, "completed" | "error") && self.tools_done.insert(id.clone()) {
            let is_error = status == "error";
            let output = if is_error {
                state.get("error")
            } else {
                state.get("output")
            };
            out.push(Inbound::Event(TurnEvent::ToolCallCompleted {
                call_id: id,
                output: tool_output(output),
                is_error,
                exit_code: None,
            }));
        }
    }

    /// Adds a step's tokens and reports the turn's running total, so a turn that fails after a
    /// step still has what it spent recorded.
    fn step_finish(&mut self, part: &Value, out: &mut Vec<Inbound>) {
        self.saw_step_finish = true;
        let t = part.get("tokens").unwrap_or(&Value::Null);
        self.usage = add_usage(
            self.usage,
            TokenUsage {
                input_tokens: n_at(t, "/input"),
                output_tokens: n_at(t, "/output"),
                cached_input_tokens: n_at(t, "/cache/read"),
                reasoning_tokens: n_at(t, "/reasoning"),
                cache_write_input_tokens: n_at(t, "/cache/write"),
            },
        );
        if let Some(c) = usd_micros(part.get("cost")) {
            self.cost = Some(self.cost.unwrap_or(0).saturating_add(c));
        }
        out.push(Inbound::Event(TurnEvent::UsageUpdated(self.usage)));
    }

    fn final_outcome(&self) -> Final {
        Final {
            usage: Some(self.usage),
            cost_micros: self.cost,
            output: None,
            native_thread_id: self.session.0.clone(),
        }
    }

    fn finish(&self) -> Inbound {
        Inbound::Done(Ok(self.final_outcome()))
    }

    fn error(err: &Value) -> ProviderError {
        // OpenCode's missing-model error has no message, only its name and the provider and
        // model: it is one by its name, whatever ids it carries. They go in the message (string
        // ids only, without control characters), never into what is classified, so a model
        // named `gpt-9-quota` doesn't read as a spent quota.
        if s_at(err, "/name") == Some("ProviderModelNotFoundError") {
            let ids: Vec<&str> = ["/data/providerID", "/data/modelID"]
                .iter()
                .filter_map(|at| s_at(err, at))
                .collect();
            let ids: String = ids.join("/").chars().filter(|c| !c.is_control()).collect();
            let msg = if ids.is_empty() {
                "ProviderModelNotFoundError".to_owned()
            } else {
                format!("ProviderModelNotFoundError: {ids}")
            };
            return ProviderError::new(ErrorKind::ModelUnavailable, msg);
        }
        let msg = s_at(err, "/data/message")
            .or_else(|| s_at(err, "/message"))
            .or_else(|| s_at(err, "/name"))
            .unwrap_or("OpenCode reported an error");
        if s_at(err, "/name") == Some("MessageAbortedError") {
            return ProviderError::new(ErrorKind::Cancelled, msg).uncertain();
        }
        let mut e = classify_text(msg);
        if s_at(err, "/name") == Some("ProviderAuthError") {
            e.kind = ErrorKind::AuthExpired;
        }
        e
    }
}

/// Recursively collects every distinct non-empty `sessionID` / `sessionId` / `session_id` value
/// appearing anywhere in an OpenCode JSON frame. Returns `Err` on malformed (empty or non-string)
/// session id fields so restricted turns never act on conflicting or spoofed envelopes.
fn collect_frame_session_ids(v: &Value) -> Result<Vec<String>, String> {
    fn walk(v: &Value, out: &mut Vec<String>) -> Result<(), String> {
        match v {
            Value::Object(map) => {
                for (k, val) in map {
                    if matches!(k.as_str(), "sessionID" | "sessionId" | "session_id") {
                        match val {
                            Value::String(s) if !s.is_empty() => {
                                if !out.iter().any(|existing| existing == s) {
                                    out.push(s.clone());
                                }
                            }
                            Value::Null => {}
                            _ => {
                                return Err(format!(
                                    "malformed `{k}` value in OpenCode frame: {val}"
                                ));
                            }
                        }
                    } else {
                        walk(val, out)?;
                    }
                }
            }
            Value::Array(items) => {
                for item in items {
                    walk(item, out)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(v, &mut out)?;
    Ok(out)
}

impl Codec for OpenCodeCodec {
    fn interactive(&self) -> bool {
        self.interactive
    }

    fn awaiting_policy_confirmation(&self) -> bool {
        self.require_permission_policy && !self.permission_policy_confirmed
    }

    fn decode(&mut self, v: Value) -> Vec<Inbound> {
        let mut out = Vec::new();
        let kind = s_at(&v, "/type").unwrap_or_default().to_owned();
        let props = v.get("properties").cloned().unwrap_or(Value::Null);
        // Extract session identity ONLY from real protocol-level session fields — NEVER from
        // arbitrary nested `metadata` objects.
        let protocol_session = s_at(&v, "/sessionID")
            .or_else(|| s_at(&props, "/sessionID"))
            .or_else(|| s_at(&v, "/part/sessionID"))
            .or_else(|| s_at(&props, "/part/sessionID"))
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if self.require_permission_policy {
            // Recursive scan is strictly a conflict/spoof detector: reject any frame carrying
            // malformed session fields, more than one distinct session id anywhere in the JSON
            // tree, or any session id disagreeing with the bound/requested session.
            let sids = match collect_frame_session_ids(&v) {
                Ok(sids) => sids,
                Err(msg) => {
                    out.push(Inbound::Done(Err(ProviderError::unsupported(format!(
                        "OpenCode serve_bridge sent `{kind}` with {msg}; failing closed"
                    )))));
                    return out;
                }
            };
            if sids.len() > 1 {
                out.push(Inbound::Done(Err(ProviderError::unsupported(format!(
                    "OpenCode serve_bridge sent `{kind}` with conflicting sessionIDs {sids:?}; failing closed"
                )))));
                return out;
            }
            let bound = self
                .session
                .0
                .as_deref()
                .or(self.expected_session.as_deref());
            if let Some(expected) = bound {
                if let Some(actual) = protocol_session
                    .as_deref()
                    .or_else(|| sids.first().map(String::as_str))
                {
                    if actual != expected {
                        out.push(Inbound::Done(Err(ProviderError::unsupported(format!(
                            "OpenCode serve_bridge sent `{kind}` for mismatched session `{actual}` \
                             (expected `{expected}`); failing closed"
                        )))));
                        return out;
                    }
                }
            }
        }
        let frame_session = protocol_session;
        self.session.note(frame_session.as_deref(), &mut out);
        let part = v
            .get("part")
            .or_else(|| props.get("part"))
            .cloned()
            .unwrap_or(Value::Null);
        match kind.as_str() {
            "permission.policy" | "ready" => {
                let policy = v
                    .get("effective")
                    .or_else(|| props.get("effective"))
                    .or_else(|| v.get("permissionPolicy"))
                    .or_else(|| props.get("permissionPolicy"))
                    .or_else(|| v.get("permission"))
                    .or_else(|| props.get("permission"));
                if let Some(p) = policy {
                    if opencode_policy_enforces_ask(p) {
                        if self.require_permission_policy {
                            let policy_sid = s_at(&props, "/sessionID")
                                .or_else(|| s_at(&v, "/sessionID"))
                                .filter(|s| !s.is_empty());
                            let Some(confirmed_sid) = policy_sid else {
                                out.push(Inbound::Done(Err(ProviderError::unsupported(
                                    "OpenCode serve_bridge confirmed permission policy without carrying its protocol-level sessionID; failing closed before sending prompt",
                                ))));
                                return out;
                            };
                            if let Some(expected) = self.expected_session.as_deref() {
                                if confirmed_sid != expected {
                                    out.push(Inbound::Done(Err(ProviderError::unsupported(
                                        format!(
                                            "OpenCode serve_bridge confirmed policy for session `{confirmed_sid}` instead of requested `{expected}`; failing closed before sending prompt"
                                        ),
                                    ))));
                                    return out;
                                }
                            }
                            if self.session.0.as_deref() != Some(confirmed_sid) {
                                out.push(Inbound::Done(Err(ProviderError::unsupported(format!(
                                    "OpenCode serve_bridge confirmed policy for session `{confirmed_sid}` instead of established `{:?}`; failing closed before sending prompt",
                                    self.session.0
                                )))));
                                return out;
                            }
                        }
                        self.permission_policy_confirmed = true;
                        if let Some(prompt) = self.deferred_prompt.take() {
                            let mut frame = json!({"type": "prompt", "text": prompt});
                            if let Some(sid) = &self.session.0 {
                                frame["sessionID"] = json!(sid);
                            }
                            out.push(Inbound::Send(frame));
                        }
                    } else if self.require_permission_policy {
                        out.push(Inbound::Done(Err(ProviderError::unsupported(format!(
                            "OpenCode serve_bridge effective permission policy does not enforce `{{\"*\": \"ask\"}}` (got {p}); failing closed without sending prompt"
                        )))));
                    }
                } else if self.require_permission_policy {
                    out.push(Inbound::Done(Err(ProviderError::unsupported(format!(
                        "OpenCode serve_bridge sent `{kind}` without an effective permission policy object; failing closed without sending prompt"
                    )))));
                }
            }
            "text" | "reasoning" => {
                if self.require_permission_policy && !self.permission_policy_confirmed {
                    out.push(Inbound::Done(Err(ProviderError::unsupported(
                        "OpenCode serve_bridge did not confirm effective `permission: {\"*\": \"ask\"}` policy before turn output (e.g. reused server without overlay); failing closed",
                    ))));
                    return out;
                }
                let id = s_at(&part, "/id").unwrap_or("part").to_owned();
                let text = s_at(&part, "/text").unwrap_or_default().to_owned();
                self.part_text(&id, &text, kind == "reasoning", &mut out);
            }
            "message.part.delta" => {
                if self.require_permission_policy && !self.permission_policy_confirmed {
                    out.push(Inbound::Done(Err(ProviderError::unsupported(
                        "OpenCode serve_bridge did not confirm effective `permission: {\"*\": \"ask\"}` policy before turn output (e.g. reused server without overlay); failing closed",
                    ))));
                    return out;
                }
                let id = s_at(&props, "/partID").unwrap_or("part").to_owned();
                let field = s_at(&props, "/field").unwrap_or("text");
                let delta = s_at(&props, "/delta").unwrap_or_default().to_owned();
                self.part_delta(&id, &delta, field == "reasoning", &mut out);
            }
            "message.part.updated" => {
                if self.require_permission_policy && !self.permission_policy_confirmed {
                    out.push(Inbound::Done(Err(ProviderError::unsupported(
                        "OpenCode serve_bridge did not confirm effective `permission: {\"*\": \"ask\"}` policy before turn activity (e.g. reused server without overlay); failing closed",
                    ))));
                    return out;
                }
                match s_at(&part, "/type") {
                    Some("text") | Some("reasoning") => {
                        let id = s_at(&part, "/id").unwrap_or("part").to_owned();
                        let thinking = s_at(&part, "/type") == Some("reasoning");
                        if let Some(d) = s_at(&props, "/delta") {
                            let d = d.to_owned();
                            self.part_delta(&id, &d, thinking, &mut out);
                        } else {
                            let text = s_at(&part, "/text").unwrap_or_default().to_owned();
                            self.part_text(&id, &text, thinking, &mut out);
                        }
                    }
                    Some("tool") => self.tool_part(&part, &mut out),
                    Some("step-finish") => self.step_finish(&part, &mut out),
                    _ => {}
                }
            }
            "tool_use" => {
                if self.require_permission_policy && !self.permission_policy_confirmed {
                    out.push(Inbound::Done(Err(ProviderError::unsupported(
                        "OpenCode serve_bridge did not confirm effective `permission: {\"*\": \"ask\"}` policy before tool execution (e.g. reused server without overlay); failing closed",
                    ))));
                    return out;
                }
                self.tool_part(&part, &mut out);
            }
            "step_finish" => {
                if self.require_permission_policy && !self.permission_policy_confirmed {
                    out.push(Inbound::Done(Err(ProviderError::unsupported(
                        "OpenCode serve_bridge did not confirm effective `permission: {\"*\": \"ask\"}` policy before step completion; failing closed",
                    ))));
                    return out;
                }
                self.step_finish(&part, &mut out);
            }
            "permission.asked" | "permission.updated" => {
                if self.require_permission_policy && !self.permission_policy_confirmed {
                    out.push(Inbound::Done(Err(ProviderError::unsupported(
                        "OpenCode serve_bridge did not confirm effective `permission: {\"*\": \"ask\"}` policy before permission prompts; failing closed",
                    ))));
                    return out;
                }
                let p = if props.is_null() { &v } else { &props };
                if self.require_permission_policy {
                    let req_sid = s_at(p, "/sessionID")
                        .or_else(|| s_at(&v, "/sessionID"))
                        .filter(|s| !s.is_empty());
                    if req_sid.is_none() || req_sid != self.session.0.as_deref() {
                        out.push(Inbound::Done(Err(ProviderError::unsupported(format!(
                            "OpenCode serve_bridge sent `{kind}` without matching protocol-level bound session `{:?}` (got `{req_sid:?}`); failing closed before answering approval",
                            self.session.0
                        )))));
                        return out;
                    }
                }
                let id = s_at(p, "/id").unwrap_or_default().to_owned();
                let req = ApprovalRequest {
                    request_id: id,
                    tool_name: s_at(p, "/permission")
                        .or_else(|| s_at(p, "/type"))
                        .unwrap_or("permission")
                        .into(),
                    input: json!({
                        "patterns": p.get("patterns").cloned().unwrap_or(Value::Null),
                        "metadata": p.get("metadata").cloned().unwrap_or(Value::Null),
                    }),
                    tool_use_id: s_at(p, "/tool/callID").map(str::to_owned),
                    suggestions: None,
                    tool_set: Some(crate::tool_actions::ToolSet::OpenCode),
                };
                crate::tool_actions::log_if_unknown("opencode", &req);
                out.push(Inbound::Approval(req));
            }
            "error" => out.push(Inbound::Done(Err(Self::error(
                v.get("error").unwrap_or(&Value::Null),
            )))),
            "session.error" => out.push(Inbound::Done(Err(Self::error(
                props.get("error").unwrap_or(&Value::Null),
            )))),
            "session.idle" | "done" => {
                if self.require_permission_policy && !self.permission_policy_confirmed {
                    out.push(Inbound::Done(Err(ProviderError::unsupported(
                        "OpenCode serve_bridge completed without confirming effective `permission: {\"*\": \"ask\"}` policy; failing closed",
                    ))));
                } else {
                    out.push(self.finish());
                }
            }
            _ => {}
        }
        out
    }

    /// Always `once`: OpenCode stores "always" grants project-wide.
    fn approval_frame(&self, req: &ApprovalRequest, decision: &ApprovalDecision) -> Option<Value> {
        let reply = if decision.is_allow() {
            "once"
        } else {
            "reject"
        };
        let mut f =
            json!({"type": "permission.reply", "requestID": req.request_id, "reply": reply});
        if let ApprovalDecision::Deny { reason } = decision {
            f["message"] = json!(reason);
        }
        Some(f)
    }

    fn interrupt_frame(&mut self) -> Option<Value> {
        self.interactive.then(|| json!({"type": "abort"}))
    }

    fn steer_frame(&mut self, text: &str) -> Option<Value> {
        self.interactive
            .then(|| json!({"type": "prompt", "text": text}))
    }

    /// `opencode run` exits once the session idles; a finished step is its completion signal.
    /// For restricted `serve_bridge`, EOF before confirming effective permission policy fails
    /// closed with `ErrorKind::Unsupported` (e.g. legacy bridge exiting when `start` omits `text`).
    fn on_eof(&mut self) -> Option<Result<Final, ProviderError>> {
        if self.require_permission_policy && !self.permission_policy_confirmed {
            return Some(Err(ProviderError::unsupported(
                "OpenCode serve_bridge exited without confirming effective `permission: {\"*\": \"ask\"}` policy (legacy bridge?); failing closed without sending prompt",
            )));
        }
        (!self.interactive && self.saw_step_finish).then(|| Ok(self.final_outcome()))
    }
}

/// OpenCode's permission names (`permission.asked`): its `write`, `patch` and `multiedit`
/// tools ask under `edit`.
#[cfg(test)]
pub(crate) const OPENCODE_TOOLS: &[&str] = &[
    "bash",
    "read",
    "edit",
    "glob",
    "grep",
    "list",
    "lsp",
    "task",
    "todowrite",
    "todoread",
    "webfetch",
    "websearch",
    "codesearch",
    "skill",
    "external_directory",
    "doom_loop",
];

// --- Pi --------------------------------------------------------------------------------------

/// Pi's built-in tools, as its confirm dialogs name them (`Allow <tool>?`).
#[cfg(test)]
pub(crate) const PI_TOOLS: &[&str] = &["read", "bash", "edit", "write", "grep", "find", "ls"];

const PI_PROMPT_ID: &str = "tamma-prompt";
const PI_STATE_ID: &str = "tamma-state";

#[derive(Debug, Default)]
struct PiCodec {
    usage: TokenUsage,
    cost: Option<i64>,
    failure: Option<ProviderError>,
    awaiting_state: bool,
    seq: u64,
    tools_started: HashSet<String>,
}

impl PiCodec {
    fn next_id(&mut self, prefix: &str) -> String {
        self.seq += 1;
        format!("{prefix}-{}", self.seq)
    }

    fn finish(&mut self, session_file: Option<String>, out: &mut Vec<Inbound>) {
        if let Some(f) = &session_file {
            out.push(Inbound::Event(TurnEvent::SessionStarted {
                native_thread_id: f.clone(),
            }));
        }
        out.push(Inbound::Done(match self.failure.take() {
            Some(e) => Err(e),
            None => Ok(Final {
                usage: Some(self.usage),
                cost_micros: self.cost,
                output: None,
                native_thread_id: session_file,
            }),
        }));
    }
}

impl Codec for PiCodec {
    fn interactive(&self) -> bool {
        true
    }

    fn decode(&mut self, v: Value) -> Vec<Inbound> {
        let mut out = Vec::new();
        match s_at(&v, "/type").unwrap_or_default() {
            "message_update" => {
                let ev = v.get("assistantMessageEvent").unwrap_or(&Value::Null);
                let delta = s_at(ev, "/delta").unwrap_or_default();
                if delta.is_empty() {
                    return out;
                }
                match s_at(ev, "/type") {
                    Some("text_delta") => {
                        out.push(Inbound::Event(TurnEvent::TextDelta { text: delta.into() }))
                    }
                    Some("thinking_delta") => {
                        out.push(Inbound::Event(TurnEvent::ThinkingDelta {
                            text: delta.into(),
                        }));
                    }
                    _ => {}
                }
            }
            "message_end" => {
                let m = v.get("message").unwrap_or(&Value::Null);
                if s_at(m, "/role") != Some("assistant") {
                    return out;
                }
                let u = m.get("usage").unwrap_or(&Value::Null);
                let step = TokenUsage {
                    input_tokens: n_at(u, "/input"),
                    output_tokens: n_at(u, "/output"),
                    cached_input_tokens: n_at(u, "/cacheRead"),
                    reasoning_tokens: 0,
                    cache_write_input_tokens: n_at(u, "/cacheWrite"),
                };
                self.usage = add_usage(self.usage, step);
                out.push(Inbound::Event(TurnEvent::UsageUpdated(self.usage)));
                if let Some(c) = usd_micros(u.pointer("/cost/total")) {
                    self.cost = Some(self.cost.unwrap_or(0).saturating_add(c));
                }
                if s_at(m, "/stopReason") == Some("error") {
                    self.failure = Some(classify_text(
                        s_at(m, "/errorMessage").unwrap_or("Pi reported a model error"),
                    ));
                } else if s_at(m, "/stopReason") == Some("aborted") {
                    self.failure = Some(
                        ProviderError::new(ErrorKind::Cancelled, "Pi aborted the turn").uncertain(),
                    );
                }
            }
            "tool_execution_start" => {
                let id = s_at(&v, "/toolCallId").unwrap_or_default().to_owned();
                if self.tools_started.insert(id.clone()) {
                    out.push(Inbound::Event(TurnEvent::ToolCallStarted {
                        call_id: id,
                        name: s_at(&v, "/toolName").unwrap_or("tool").into(),
                        input: v.get("args").cloned().unwrap_or(Value::Null),
                        tool_set: Some(crate::tool_actions::ToolSet::Pi),
                    }));
                }
            }
            "tool_execution_end" => out.push(Inbound::Event(TurnEvent::ToolCallCompleted {
                call_id: s_at(&v, "/toolCallId").unwrap_or_default().into(),
                output: tool_output(v.pointer("/result/content").or_else(|| v.get("result"))),
                is_error: v.get("isError").and_then(Value::as_bool).unwrap_or(false),
                exit_code: None,
            })),
            "extension_ui_request" => {
                let id = s_at(&v, "/id").unwrap_or_default().to_owned();
                if s_at(&v, "/method") == Some("confirm") {
                    let title = s_at(&v, "/title").unwrap_or_default();
                    let named = title
                        .strip_prefix("Allow ")
                        .and_then(|t| t.strip_suffix('?'))
                        .filter(|t| !t.is_empty() && !t.contains(' '));
                    let tool = named.unwrap_or("confirm");
                    let req = ApprovalRequest {
                        request_id: id,
                        tool_name: tool.into(),
                        input: json!({"title": title, "message": v.get("message")}),
                        tool_use_id: None,
                        suggestions: None,
                        tool_set: Some(crate::tool_actions::ToolSet::Pi),
                    };
                    crate::tool_actions::log_if_unknown("pi", &req);
                    out.push(Inbound::Approval(req));
                } else {
                    // Free-form dialogs (select / input / editor) are declined in unattended turns.
                    out.push(Inbound::Send(
                        json!({"type": "extension_ui_response", "id": id, "cancelled": true}),
                    ));
                }
            }
            "agent_end" | "agent_settled" if !self.awaiting_state => {
                self.awaiting_state = true;
                out.push(Inbound::Send(
                    json!({"type": "get_state", "id": PI_STATE_ID}),
                ));
            }
            "response" => {
                let id = s_at(&v, "/id").unwrap_or_default();
                let ok = v.get("success").and_then(Value::as_bool).unwrap_or(false);
                if id == PI_STATE_ID {
                    let file = s_at(&v, "/data/sessionFile").map(str::to_owned);
                    self.finish(file, &mut out);
                } else if id == PI_PROMPT_ID && !ok {
                    out.push(Inbound::Done(Err(classify_text(
                        s_at(&v, "/error").unwrap_or("Pi rejected the prompt"),
                    ))));
                }
            }
            _ => {}
        }
        out
    }

    fn approval_frame(&self, req: &ApprovalRequest, decision: &ApprovalDecision) -> Option<Value> {
        Some(json!({
            "type": "extension_ui_response",
            "id": req.request_id,
            "confirmed": decision.is_allow(),
        }))
    }

    fn interrupt_frame(&mut self) -> Option<Value> {
        let id = self.next_id("tamma-abort");
        Some(json!({"type": "abort", "id": id}))
    }

    fn steer_frame(&mut self, text: &str) -> Option<Value> {
        let id = self.next_id("tamma-steer");
        Some(json!({"type": "steer", "id": id, "message": text}))
    }
}

// --- Cursor CLI ------------------------------------------------------------------------------

#[derive(Debug, Default)]
struct CursorCodec {
    session: SessionNote,
    tools_started: HashSet<String>,
}

/// `{"readToolCall": {"args": …, "result": …}}` → (`read`, inner object).
fn cursor_tool(tool_call: &Value) -> (String, Value) {
    match tool_call.as_object().and_then(|m| m.iter().next()) {
        Some((k, inner)) => (
            k.strip_suffix("ToolCall").unwrap_or(k).to_owned(),
            inner.clone(),
        ),
        None => ("tool".to_owned(), Value::Null),
    }
}

impl Codec for CursorCodec {
    fn interactive(&self) -> bool {
        false
    }

    fn decode(&mut self, v: Value) -> Vec<Inbound> {
        let mut out = Vec::new();
        self.session.note(s_at(&v, "/session_id"), &mut out);
        match s_at(&v, "/type").unwrap_or_default() {
            "assistant" => {
                let blocks = v
                    .pointer("/message/content")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                for b in blocks {
                    if s_at(&b, "/type") == Some("text") {
                        if let Some(t) = s_at(&b, "/text").filter(|t| !t.is_empty()) {
                            out.push(Inbound::Event(TurnEvent::TextDelta { text: t.into() }));
                        }
                    }
                }
            }
            "thinking" => {
                if let Some(t) = s_at(&v, "/text").filter(|t| !t.is_empty()) {
                    out.push(Inbound::Event(TurnEvent::ThinkingDelta { text: t.into() }));
                }
            }
            "tool_call" => {
                let id = s_at(&v, "/call_id").unwrap_or_default().to_owned();
                let (name, inner) = cursor_tool(v.get("tool_call").unwrap_or(&Value::Null));
                if self.tools_started.insert(id.clone()) {
                    out.push(Inbound::Event(TurnEvent::ToolCallStarted {
                        call_id: id.clone(),
                        name,
                        input: inner.get("args").cloned().unwrap_or(Value::Null),
                        // Cursor and Gemini run headless and never ask Tamma, so no tool set
                        // maps their names (`tool_actions`): their calls are read as the
                        // gate's own shapes, or as an unknown tool.
                        tool_set: None,
                    }));
                }
                if s_at(&v, "/subtype") == Some("completed") {
                    let result = inner.get("result").unwrap_or(&Value::Null);
                    let is_error = result.get("error").is_some();
                    let payload = result
                        .get("success")
                        .or_else(|| result.get("error"))
                        .or(Some(result));
                    out.push(Inbound::Event(TurnEvent::ToolCallCompleted {
                        call_id: id,
                        output: tool_output(payload),
                        is_error,
                        exit_code: None,
                    }));
                }
            }
            "result" => {
                let text = s_at(&v, "/result").unwrap_or_default();
                if v.get("is_error").and_then(Value::as_bool).unwrap_or(false)
                    || s_at(&v, "/subtype").is_some_and(|s| s != "success")
                {
                    let msg = if text.is_empty() {
                        s_at(&v, "/error").unwrap_or("cursor-agent reported an error")
                    } else {
                        text
                    };
                    out.push(Inbound::Done(Err(classify_text(msg))));
                } else {
                    let u = v.get("usage").unwrap_or(&Value::Null);
                    let usage = u.is_object().then(|| TokenUsage {
                        input_tokens: n_at(u, "/inputTokens"),
                        output_tokens: n_at(u, "/outputTokens"),
                        cached_input_tokens: n_at(u, "/cacheReadTokens"),
                        reasoning_tokens: 0,
                        cache_write_input_tokens: n_at(u, "/cacheWriteTokens"),
                    });
                    out.push(Inbound::Done(Ok(Final {
                        usage,
                        cost_micros: None,
                        output: Some(text.to_owned()),
                        native_thread_id: self.session.0.clone(),
                    })));
                }
            }
            "error" => out.push(Inbound::Done(Err(classify_text(
                s_at(&v, "/message")
                    .or_else(|| s_at(&v, "/error/message"))
                    .unwrap_or("cursor-agent reported an error"),
            )))),
            _ => {}
        }
        out
    }
}

// --- Gemini CLI ------------------------------------------------------------------------------

#[derive(Debug, Default)]
struct GeminiCodec {
    session: SessionNote,
    last_error: Option<String>,
}

impl Codec for GeminiCodec {
    fn interactive(&self) -> bool {
        false
    }

    fn decode(&mut self, v: Value) -> Vec<Inbound> {
        let mut out = Vec::new();
        self.session.note(s_at(&v, "/session_id"), &mut out);
        match s_at(&v, "/type").unwrap_or_default() {
            "message" if s_at(&v, "/role") == Some("assistant") => {
                if let Some(t) = s_at(&v, "/content").filter(|t| !t.is_empty()) {
                    out.push(Inbound::Event(TurnEvent::TextDelta { text: t.into() }));
                }
            }
            "thought" | "thinking" => {
                if let Some(t) = s_at(&v, "/content").filter(|t| !t.is_empty()) {
                    out.push(Inbound::Event(TurnEvent::ThinkingDelta { text: t.into() }));
                }
            }
            "tool_use" => out.push(Inbound::Event(TurnEvent::ToolCallStarted {
                call_id: s_at(&v, "/tool_id").unwrap_or_default().into(),
                name: s_at(&v, "/tool_name").unwrap_or("tool").into(),
                input: v.get("parameters").cloned().unwrap_or(Value::Null),
                // No tool set, as for Cursor above.
                tool_set: None,
            })),
            "tool_result" => {
                let is_error = s_at(&v, "/status") == Some("error");
                let payload = if is_error {
                    v.pointer("/error/message").or_else(|| v.get("output"))
                } else {
                    v.get("output")
                };
                out.push(Inbound::Event(TurnEvent::ToolCallCompleted {
                    call_id: s_at(&v, "/tool_id").unwrap_or_default().into(),
                    output: tool_output(payload),
                    is_error,
                    exit_code: None,
                }));
            }
            "error" => {
                self.last_error = s_at(&v, "/message").map(str::to_owned);
            }
            "result" => {
                if s_at(&v, "/status") == Some("success") {
                    let s = v.get("stats").unwrap_or(&Value::Null);
                    let cached = n_at(s, "/cached");
                    let input = s
                        .get("input")
                        .and_then(Value::as_u64)
                        .unwrap_or_else(|| n_at(s, "/input_tokens").saturating_sub(cached));
                    let usage = s.is_object().then(|| TokenUsage {
                        input_tokens: input,
                        output_tokens: n_at(s, "/output_tokens"),
                        cached_input_tokens: cached,
                        reasoning_tokens: 0,
                        cache_write_input_tokens: 0,
                    });
                    out.push(Inbound::Done(Ok(Final {
                        usage,
                        cost_micros: None,
                        output: None,
                        native_thread_id: self.session.0.clone(),
                    })));
                } else {
                    let msg = s_at(&v, "/error/message")
                        .map(str::to_owned)
                        .or_else(|| self.last_error.clone())
                        .unwrap_or_else(|| "gemini reported an error".to_owned());
                    out.push(Inbound::Done(Err(classify_text(&msg))));
                }
            }
            _ => {}
        }
        out
    }
}

// ---------------------------------------------------------------------------------------------
// The session loop.
// ---------------------------------------------------------------------------------------------

fn cancelled() -> ProviderError {
    ProviderError::new(ErrorKind::Cancelled, "turn cancelled by the operator").uncertain()
}

fn drive(
    mut peer: PeerIo,
    codec: &mut dyn Codec,
    opening: &[Value],
    exec: &TurnExecutionContext,
    limits: SessionLimits,
    allowed_tools: Option<&[String]>,
    cwd: Option<&Path>,
) -> Result<TurnOutcome, ProviderError> {
    let started = Instant::now();
    for frame in opening {
        if !peer.send(frame) {
            peer.control.kill();
            let stderr = peer.take_stderr();
            let mut e = if stderr.trim().is_empty() {
                ProviderError::new(ErrorKind::Unavailable, "the harness exited at startup")
            } else {
                classify_text(&stderr)
            };
            if e.kind == ErrorKind::Unknown {
                e.kind = ErrorKind::Unavailable;
            }
            return Err(e);
        }
    }
    if !codec.interactive() {
        peer.stdin = None;
    }
    let mut text = String::new();
    let mut native: Option<String> = None;
    let mut last_usage: Option<TokenUsage> = None;
    let mut done: Option<Result<Final, ProviderError>> = None;
    let mut interrupted_at: Option<Instant> = None;
    let policy_deadline = started + limits.turn_timeout.min(Duration::from_secs(5));

    loop {
        let now = Instant::now();
        if exec.cancel.is_cancelled() && interrupted_at.is_none() {
            interrupted_at = Some(now);
            match codec.interrupt_frame() {
                Some(f) if peer.send(&f) => {}
                _ => {
                    peer.control.kill();
                    return Err(cancelled());
                }
            }
        }
        if let Some(at) = interrupted_at {
            if now.duration_since(at) >= limits.cancel_grace {
                peer.control.kill();
                return Err(cancelled());
            }
        }
        if codec.awaiting_policy_confirmation() && now >= policy_deadline {
            peer.control.kill();
            return Err(ProviderError::unsupported(
                "OpenCode serve_bridge timed out before confirming effective `permission: {\"*\": \"ask\"}` policy (legacy bridge?); failing closed without sending prompt",
            ));
        }
        if exec.working_time(now, started) >= limits.turn_timeout {
            peer.control.kill();
            return Err(ProviderError::new(ErrorKind::Unavailable, "turn timed out").uncertain());
        }
        if done.is_none()
            && interrupted_at.is_none()
            && peer.stdin.is_some()
            && !codec.awaiting_policy_confirmation()
        {
            while let Some(steer) = exec.try_steer() {
                if let Some(f) = codec.steer_frame(&steer) {
                    peer.send(&f);
                }
            }
        }
        let line = match peer.lines.recv_timeout(POLL) {
            Ok(l) => l,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(frame) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        for inbound in codec.decode(frame) {
            match inbound {
                Inbound::Event(e) => {
                    match &e {
                        TurnEvent::TextDelta { text: t } => text.push_str(t),
                        TurnEvent::SessionStarted { native_thread_id } => {
                            native = Some(native_thread_id.clone());
                        }
                        TurnEvent::UsageUpdated(u) => last_usage = Some(*u),
                        _ => {}
                    }
                    exec.sink.on_event(e);
                }
                Inbound::Approval(req) => {
                    exec.sink
                        .on_event(TurnEvent::ApprovalRequested(req.clone()));
                    let decision = if interrupted_at.is_some() {
                        ApprovalDecision::deny("the turn is being cancelled")
                    } else if !peer.stdin.is_some() {
                        ApprovalDecision::deny(
                            "this transport cannot answer approvals; the harness applies its own non-interactive policy",
                        )
                    } else {
                        crate::tool_allowlist::decide(exec, allowed_tools, cwd, &req)
                    };
                    if let Some(f) = codec.approval_frame(&req, &decision) {
                        peer.send(&f);
                    }
                }
                Inbound::Send(f) => {
                    peer.send(&f);
                }
                Inbound::Done(r) => {
                    if done.is_none() {
                        done = Some(r);
                    }
                    peer.stdin = None;
                }
            }
        }
        if done.is_some() {
            break;
        }
    }

    peer.stdin = None;
    if !peer.control.wait_for(limits.exit_grace) {
        peer.control.kill();
    }
    let stderr = peer.take_stderr();
    if interrupted_at.is_some() {
        return Err(cancelled());
    }
    if done.is_none() {
        done = codec.on_eof();
    }
    match done {
        Some(Ok(fin)) => {
            let usage = fin.usage.or(last_usage).unwrap_or_default();
            exec.sink.on_event(TurnEvent::UsageUpdated(usage));
            let output = if text.is_empty() {
                fin.output.unwrap_or_default()
            } else {
                text
            };
            Ok(TurnOutcome {
                output,
                native_thread_id: fin.native_thread_id.or(native),
                usage,
                reported_cost_micros: fin.cost_micros,
                headers: Vec::new(),
                usage_id: None,
                model: None,
                usage_reported: None,
                usage_from_session_log: false,
                single_request: false,
                tool_activity: false,
            })
        }
        Some(Err(e)) => Err(e),
        None if !stderr.trim().is_empty() => {
            let mut e = classify_text(&stderr);
            e.outcome_uncertain = e.kind == ErrorKind::Unknown;
            Err(e)
        }
        None => Err(ProviderError::new(
            ErrorKind::Unknown,
            "the harness session ended without a result",
        )
        .uncertain()),
    }
}

// ---------------------------------------------------------------------------------------------
// The driver.
// ---------------------------------------------------------------------------------------------

/// The four extra harnesses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtraHarness {
    OpenCode,
    Pi,
    Cursor,
    Gemini,
}

impl ExtraHarness {
    pub fn from_driver(kind: &DriverKind) -> Option<Self> {
        Some(match kind {
            DriverKind::OpenCode => ExtraHarness::OpenCode,
            DriverKind::Pi => ExtraHarness::Pi,
            DriverKind::Cursor => ExtraHarness::Cursor,
            DriverKind::Gemini => ExtraHarness::Gemini,
            _ => return None,
        })
    }

    pub fn driver_kind(self) -> DriverKind {
        match self {
            ExtraHarness::OpenCode => DriverKind::OpenCode,
            ExtraHarness::Pi => DriverKind::Pi,
            ExtraHarness::Cursor => DriverKind::Cursor,
            ExtraHarness::Gemini => DriverKind::Gemini,
        }
    }

    /// Human-readable harness name.
    pub fn label(self) -> &'static str {
        match self {
            ExtraHarness::OpenCode => "the OpenCode driver",
            ExtraHarness::Pi => "the Pi driver",
            ExtraHarness::Cursor => "the Cursor CLI driver",
            ExtraHarness::Gemini => "the Gemini CLI driver",
        }
    }

    pub fn default_binary(self) -> &'static str {
        match self {
            ExtraHarness::OpenCode => "opencode",
            ExtraHarness::Pi => "pi",
            ExtraHarness::Cursor => "cursor-agent",
            ExtraHarness::Gemini => "gemini",
        }
    }
}

/// OpenCode transports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpenCodeTransport {
    Run,
    ServeBridge,
}

fn opencode_transport(config: &Value) -> Result<OpenCodeTransport, ProviderError> {
    match config.get("transport").and_then(Value::as_str) {
        None | Some("run") => Ok(OpenCodeTransport::Run),
        Some("serve_bridge") => Ok(OpenCodeTransport::ServeBridge),
        Some(_) => Err(ProviderError::unsupported(
            "config.transport must be `run` or `serve_bridge`",
        )),
    }
}

/// A prepared turn: what to launch, the opening frames and files to keep alive.
#[derive(Debug)]
pub struct PreparedTurn {
    pub launch: PeerLaunch,
    pub opening: Vec<Value>,
    mcp_file: Option<McpConfigFile>,
    codec: CodecKind,
}

#[derive(Debug, Clone)]
enum CodecKind {
    OpenCode {
        interactive: bool,
        require_permission_policy: bool,
        deferred_prompt: Option<String>,
        expected_session: Option<String>,
    },
    Pi,
    Cursor,
    Gemini,
}

impl CodecKind {
    fn build(self) -> Box<dyn Codec> {
        match self {
            CodecKind::OpenCode {
                interactive,
                require_permission_policy,
                deferred_prompt,
                expected_session,
            } => Box::new(OpenCodeCodec {
                interactive,
                require_permission_policy,
                deferred_prompt,
                expected_session,
                ..OpenCodeCodec::default()
            }),
            CodecKind::Pi => Box::new(PiCodec::default()),
            CodecKind::Cursor => Box::new(CursorCodec::default()),
            CodecKind::Gemini => Box::new(GeminiCodec::default()),
        }
    }
}

fn absolute_config_path(config: &Value, key: &str) -> Option<String> {
    config
        .get(key)
        .and_then(Value::as_str)
        .filter(|p| Path::new(p).is_absolute() && !p.chars().any(char::is_control))
        .map(str::to_owned)
}

/// Tamma's built-in Pi MCP bridge extension ([`builtin_pi_bridge`]).
pub const PI_MCP_BRIDGE: &str = include_str!("pi_mcp_bridge.mjs");

/// The built-in bridge's file name inside `<profile>/run/`.
pub const PI_MCP_BRIDGE_FILE: &str = "tamma-pi-mcp-bridge.mjs";

/// Writes Tamma's built-in Pi MCP bridge into the account's private `<profile>/run/` (only
/// when it is missing or differs) and returns its absolute path.
fn builtin_pi_bridge(profile_root: &Path) -> Result<String, ProviderError> {
    let io = |e: std::io::Error| {
        ProviderError::new(
            ErrorKind::Unavailable,
            format!("cannot write Tamma's Pi MCP bridge: {}", e.kind()),
        )
    };
    let dir = profile_root.join("run");
    let path = dir.join(PI_MCP_BRIDGE_FILE);
    if std::fs::read(&path).ok().as_deref() != Some(PI_MCP_BRIDGE.as_bytes()) {
        std::fs::create_dir_all(&dir).map_err(io)?;
        let tmp = dir.join(format!(
            ".{PI_MCP_BRIDGE_FILE}.{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::write(&tmp, PI_MCP_BRIDGE).map_err(io)?;
        if let Err(e) = std::fs::rename(&tmp, &path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(io(e));
        }
    }
    Ok(path.to_string_lossy().into_owned())
}

/// A native session handle that is a file path (Pi): absolute, no control characters.
fn safe_session_path<'a>(what: &str, v: &'a str) -> Result<&'a str, ProviderError> {
    if v.len() <= 4096
        && Path::new(v).is_absolute()
        && !v.starts_with('-')
        && !v.chars().any(char::is_control)
    {
        Ok(v)
    } else {
        Err(ProviderError::unsupported(format!(
            "{what} must be an absolute session file path"
        )))
    }
}

/// `[A-Za-z0-9_-]` slug of a thread id for per-thread MCP names (≤ 40 chars).
fn thread_slug(workflow_id: &str) -> String {
    let s: String = workflow_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(40)
        .collect();
    if s.is_empty() {
        "thread".into()
    } else {
        s
    }
}

/// The OpenCode config overlay with per-thread MCP entries (`tamma-mcp-<thread>`).
fn opencode_mcp_config(servers: &[McpServerSpec], thread: &str) -> Value {
    let mut mcp = Map::new();
    for s in servers {
        let name = if s.name == "tamma" || s.name == "tamma-mcp" {
            format!("tamma-mcp-{thread}")
        } else {
            format!("{}-{thread}", s.name)
        };
        let mut command = vec![s.command.clone()];
        command.extend(s.args.iter().cloned());
        mcp.insert(
            name,
            json!({"type": "local", "command": command, "environment": s.env, "enabled": true}),
        );
    }
    json!({ "mcp": mcp })
}

/// Adapter for one extra harness.
#[derive(Debug, Clone)]
pub struct ExtraHarnessDriver {
    harness: ExtraHarness,
    connector: Arc<dyn PeerConnector>,
    limits: SessionLimits,
}

impl ExtraHarnessDriver {
    pub fn new(harness: ExtraHarness) -> Self {
        ExtraHarnessDriver {
            harness,
            connector: Arc::new(ProcessConnector),
            limits: SessionLimits::default(),
        }
    }

    pub fn for_driver(kind: &DriverKind) -> Option<Self> {
        ExtraHarness::from_driver(kind).map(Self::new)
    }

    /// Substitutes the peer connector (tests, sidecars).
    pub fn with_connector(mut self, connector: Arc<dyn PeerConnector>) -> Self {
        self.connector = connector;
        self
    }

    pub fn with_limits(mut self, limits: SessionLimits) -> Self {
        self.limits = limits;
        self
    }

    pub fn harness(&self) -> ExtraHarness {
        self.harness
    }

    fn program(&self, ctx: &DriverContext) -> String {
        absolute_config_path(&ctx.instance.config, "binary")
            .unwrap_or_else(|| self.harness.default_binary().to_owned())
    }

    fn prompt(req: &TurnRequest) -> String {
        req.handoff
            .as_ref()
            .map_or_else(|| req.input.clone(), |h| h.framed_prompt(&req.input))
    }

    /// Validates identifiers and builds the launch, before any effect.
    pub fn prepare(
        &self,
        ctx: &DriverContext,
        req: &TurnRequest,
    ) -> Result<PreparedTurn, ProviderError> {
        let model = super::harness::optional_model(&req.model)?;
        let servers = merge_servers(&ctx.mcp_servers, &req.mcp_servers);
        validate_servers(&servers)?;
        let prompt = Self::prompt(req);
        let cwd = ctx.cwd.clone().unwrap_or_else(|| ctx.profile_root.clone());
        let config = &ctx.instance.config;
        if req.fork_session && self.harness != ExtraHarness::Pi {
            return Err(ProviderError::unsupported(format!(
                "native session fork is not supported by `{}`",
                ctx.instance.driver
            )));
        }
        let mut env = Vec::new();
        let mut mcp_file = None;
        let (program, args, opening, codec) = match self.harness {
            ExtraHarness::OpenCode => {
                let resume = req
                    .native_thread_id
                    .as_deref()
                    .map(|t| safe_token("native thread id", t))
                    .transpose()?;
                let transport = opencode_transport(config)?;
                let mut overlay = Map::new();
                if !servers.is_empty() {
                    if let Value::Object(mcp_obj) =
                        opencode_mcp_config(&servers, &thread_slug(&req.workflow_id))
                    {
                        overlay.extend(mcp_obj);
                    }
                }
                if req.allowed_tools.is_some() && transport == OpenCodeTransport::ServeBridge {
                    // Ask Tamma before executing any tool so the shared allowlist / orchestrator
                    // gate decides every call pre-execution.
                    overlay.insert("permission".into(), json!({ "*": "ask" }));
                }
                if !overlay.is_empty() {
                    env.push((
                        "OPENCODE_CONFIG_CONTENT".to_owned(),
                        Value::Object(overlay).to_string(),
                    ));
                }
                match transport {
                    OpenCodeTransport::Run => {
                        let mut a: Vec<String> = vec!["run".into(), "--format=json".into()];
                        if let Some(model) = model {
                            a.push(format!("--model={model}"));
                        }
                        if let Some(id) = resume {
                            a.push(format!("--session={id}"));
                        }
                        a.extend(["--".into(), prompt]);
                        (
                            self.program(ctx),
                            a,
                            Vec::new(),
                            CodecKind::OpenCode {
                                interactive: false,
                                require_permission_policy: false,
                                deferred_prompt: None,
                                expected_session: None,
                            },
                        )
                    }
                    OpenCodeTransport::ServeBridge => {
                        let bridge = absolute_config_path(config, "bridge_command").ok_or_else(
                            || {
                                ProviderError::unsupported(
                                    "the serve_bridge transport needs an absolute `config.bridge_command`",
                                )
                            },
                        )?;
                        let require_permission_policy = req.allowed_tools.is_some();
                        let (start, deferred_prompt) = if require_permission_policy {
                            // Two-phase handshake: do NOT send the prompt in `start`. The bridge
                            // must first confirm the effective `{"*": "ask"}` policy on the actual
                            // server + session; only then does OpenCodeCodec send `type: "prompt"`.
                            // Legacy bridges that ignore `requirePermissionPolicy` never receive
                            // the prompt and fail closed.
                            (
                                json!({
                                    "type": "start",
                                    "protocol": 2,
                                    "opencodeBinary": self.program(ctx),
                                    "model": model,
                                    "session": resume,
                                    "cwd": cwd.to_string_lossy(),
                                    "requirePermissionPolicy": { "*": "ask" },
                                    "awaitPolicyConfirmation": true,
                                }),
                                Some(prompt),
                            )
                        } else {
                            (
                                json!({
                                    "type": "start",
                                    "protocol": 1,
                                    "opencodeBinary": self.program(ctx),
                                    "model": model,
                                    "session": resume,
                                    "text": prompt,
                                    "cwd": cwd.to_string_lossy(),
                                }),
                                None,
                            )
                        };
                        (
                            bridge,
                            Vec::new(),
                            vec![start],
                            CodecKind::OpenCode {
                                interactive: true,
                                require_permission_policy,
                                deferred_prompt,
                                expected_session: resume.map(str::to_owned),
                            },
                        )
                    }
                }
            }
            ExtraHarness::Pi => {
                let mut a: Vec<String> = vec!["--mode".into(), "rpc".into()];
                if let Some(model) = model {
                    a.extend(["--model".into(), model.into()]);
                }
                if let Some(t) = req.native_thread_id.as_deref() {
                    let file = safe_session_path("native thread id", t)?;
                    a.push(
                        if req.fork_session {
                            "--fork"
                        } else {
                            "--session"
                        }
                        .into(),
                    );
                    a.push(file.into());
                } else if req.fork_session {
                    return Err(ProviderError::unsupported(
                        "forking requires a native session to fork from",
                    ));
                }
                if !servers.is_empty() {
                    // The account's own bridge when it names one; Tamma's built-in bridge
                    // otherwise, so `tamma` always reaches a Pi session.
                    let ext = match absolute_config_path(config, "mcp_extension") {
                        Some(ext) => ext,
                        None => builtin_pi_bridge(&ctx.profile_root)?,
                    };
                    let f = McpConfigFile::write(&ctx.profile_root, &servers)?;
                    env.push((
                        "TAMMA_MCP_CONFIG".to_owned(),
                        f.path().to_string_lossy().into_owned(),
                    ));
                    a.extend(["--extension".into(), ext]);
                    mcp_file = Some(f);
                }
                let opening =
                    vec![json!({"type": "prompt", "id": PI_PROMPT_ID, "message": prompt})];
                (self.program(ctx), a, opening, CodecKind::Pi)
            }
            ExtraHarness::Cursor => {
                let mut a: Vec<String> =
                    vec!["--print".into(), "--output-format=stream-json".into()];
                if let Some(model) = model {
                    a.push(format!("--model={model}"));
                }
                if let Some(t) = req.native_thread_id.as_deref() {
                    let thread = safe_token("native thread id", t)?;
                    a.push(format!("--resume={thread}"));
                }
                a.extend(["--".into(), prompt]);
                (self.program(ctx), a, Vec::new(), CodecKind::Cursor)
            }
            ExtraHarness::Gemini => {
                if !servers.is_empty() {
                    let file = McpConfigFile::write(&ctx.profile_root, &servers)?;
                    env.push((
                        "GEMINI_CLI_SYSTEM_DEFAULTS_PATH".into(),
                        file.path().to_string_lossy().into_owned(),
                    ));
                    mcp_file = Some(file);
                }
                let mut a: Vec<String> = vec!["--output-format=stream-json".into()];
                if let Some(model) = model {
                    a.push(format!("--model={model}"));
                }
                if let Some(t) = req.native_thread_id.as_deref() {
                    let thread = safe_token("native thread id", t)?;
                    a.push(format!("--resume={thread}"));
                }
                a.push(format!("--prompt={prompt}"));
                (self.program(ctx), a, Vec::new(), CodecKind::Gemini)
            }
        };
        Ok(PreparedTurn {
            launch: PeerLaunch {
                program,
                args,
                env,
                cwd,
            },
            opening,
            mcp_file,
            codec,
        })
    }
}

impl ProviderDriver for ExtraHarnessDriver {
    fn mcp_access(&self) -> crate::driver::McpAccess {
        crate::driver::McpAccess::HarnessConfig
    }

    fn discover_models(&self, ctx: &DriverContext) -> Result<Vec<String>, ProviderError> {
        let command = match self.harness {
            ExtraHarness::Pi => "--list-models",
            ExtraHarness::OpenCode => "models",
            _ => return Err(ProviderError::unsupported("no model catalog command")),
        };
        let result = super::harness::run_bounded(
            &self.program(ctx),
            &[command.into()],
            ctx,
            std::time::Duration::from_secs(10),
        )
        .map_err(|_| {
            ProviderError::new(
                ErrorKind::Unavailable,
                "could not run the model list command",
            )
        })?;
        if !result.success {
            return Err(ProviderError::new(
                ErrorKind::Unavailable,
                "model list command failed",
            ));
        }
        if self.harness == ExtraHarness::Pi {
            return match crate::detect::pi_models(&result.stdout) {
                Some(ids) if ids.is_empty() => Err(ProviderError::new(
                    ErrorKind::AuthExpired,
                    "no models configured",
                )),
                Some(ids) => Ok(ids),
                // Pi has a list; this answer is not one Tamma can read.
                None => Err(ProviderError::new(
                    ErrorKind::Unknown,
                    "Pi answered with a model list Tamma can't read",
                )),
            };
        }
        Ok(result
            .stdout
            .lines()
            .map(str::trim)
            .filter(|m| m.contains('/') && super::harness::safe_token("model", m).is_ok())
            .map(str::to_owned)
            .collect())
    }

    fn capabilities(&self, ctx: &DriverContext) -> Capabilities {
        let protocol = match self.harness {
            ExtraHarness::OpenCode | ExtraHarness::Pi => Protocol::AppServerRpc,
            ExtraHarness::Cursor | ExtraHarness::Gemini => Protocol::CliStructured,
        };
        let mut c = Capabilities::none(protocol);
        c.structured_turns = true;
        c.streaming = true;
        c.handoff_injection = true;
        c.cancellation = true;
        c.native_resume = true;
        match self.harness {
            ExtraHarness::OpenCode => match opencode_transport(&ctx.instance.config) {
                Ok(OpenCodeTransport::Run) => {
                    c.notes.push(
                        "transport: opencode run --format json (approvals follow OpenCode's non-interactive policy; tool-restricted turns fail closed)".into(),
                    );
                }
                Ok(OpenCodeTransport::ServeBridge) => {
                    c.enforces_tool_allowlist = true;
                    c.notes.push(
                        "transport: opencode serve bridge (approvals reply `once`; tool allowlist enforced via permission.asked)".into(),
                    );
                }
                Err(e) => {
                    c.structured_turns = false;
                    c.streaming = false;
                    c.notes.push(e.message);
                }
            },
            ExtraHarness::Pi => {
                c.native_fork = true;
                c.notes
                    .push("transport: pi --mode rpc (session files back resume and fork; built-in writes do not gate through confirm, so tool-restricted turns fail closed)".into());
                if absolute_config_path(&ctx.instance.config, "mcp_extension").is_none() {
                    c.notes
                        .push("MCP injection: Tamma's built-in Pi bridge extension".into());
                }
            }
            ExtraHarness::Cursor => c.notes.push(
                "transport: cursor-agent stream-json (cancellation stops the process; no approval channel, tool-restricted turns fail closed)".into(),
            ),
            ExtraHarness::Gemini => c
                .notes
                .push("transport: gemini stream-json (cancellation stops the process; no approval channel, tool-restricted turns fail closed)".into()),
        }
        c
    }

    fn health(&self, ctx: &DriverContext) -> HealthReport {
        let mut spec = HarnessSpec::for_driver(&self.harness.driver_kind());
        spec.binary = Some(self.harness.default_binary().to_owned());
        HarnessDriver::new(spec).health(ctx)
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
        // Cursor accepts session-scoped stdio servers only on its ACP transport. The context's
        // servers count too: `tamma` comes from the hub's defaults (`ctx.mcp_servers`), so a
        // turn that adds none of its own still reaches it.
        if self.harness == ExtraHarness::Cursor
            && !merge_servers(&ctx.mcp_servers, &req.mcp_servers).is_empty()
        {
            return super::acp::AcpDriver::new(DriverKind::Cursor)
                .run_turn_streaming(ctx, req, exec);
        }
        let result = (|| {
            crate::driver::validate_restrictions(req.allowed_tools.as_deref(), req.max_turns)?;
            if !self.capabilities(ctx).enforces_tool_allowlist {
                req.reject_restricted(self.harness.label())?;
            }
            if exec.cancel.is_cancelled() {
                return Err(ProviderError::new(
                    ErrorKind::Cancelled,
                    "turn cancelled before dispatch",
                ));
            }
            let prepared = self.prepare(ctx, req)?;
            let peer = self.connector.connect(&prepared.launch, ctx)?;
            if let Some(pid) = peer.control.pid() {
                exec.record_agent_pid(pid);
            }
            let mut codec = prepared.codec.build();
            let r = drive(
                peer,
                codec.as_mut(),
                &prepared.opening,
                exec,
                self.limits,
                req.allowed_tools.as_deref(),
                Some(&prepared.launch.cwd),
            );
            // The per-session MCP config lives exactly as long as the session.
            drop(prepared.mcp_file);
            r
        })();
        let mut result = result;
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_part_text_is_deduplicated_against_deltas() {
        let mut c = OpenCodeCodec::default();
        let mut events = Vec::new();
        events.extend(c.decode(json!({
            "type": "message.part.delta",
            "properties": {"sessionID": "ses_1", "partID": "p1", "field": "text", "delta": "Hel"}
        })));
        events.extend(c.decode(json!({
            "type": "text", "sessionID": "ses_1",
            "part": {"id": "p1", "type": "text", "text": "Hello"}
        })));
        let texts: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                Inbound::Event(TurnEvent::TextDelta { text }) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, vec!["Hel", "lo"]);
        assert!(matches!(
            events[0],
            Inbound::Event(TurnEvent::SessionStarted { .. })
        ));
    }

    /// Each OpenCode permission and each Pi tool, asked for through the codec's own decoder
    /// (OpenCode's `permission.asked`, Pi's `Allow <tool>?` confirm), reaches the gate with an
    /// action: none is `tool:unknown`.
    #[test]
    fn every_opencode_and_pi_tool_decoded_from_its_frame_has_an_action() {
        use crate::tool_actions::{resolve, Own, ToolAction};
        let approvals = |out: Vec<Inbound>| -> Vec<ApprovalRequest> {
            out.into_iter()
                .filter_map(|i| match i {
                    Inbound::Approval(r) => Some(r),
                    _ => None,
                })
                .collect()
        };
        for name in OPENCODE_TOOLS {
            let reqs = approvals(OpenCodeCodec::default().decode(json!({
                "type": "permission.asked",
                "properties": {"id": "per_1", "sessionID": "s", "permission": name,
                    "patterns": ["x"]}
            })));
            assert_eq!(reqs.len(), 1, "opencode `{name}`");
            assert_ne!(
                resolve(&reqs[0]),
                ToolAction::Own(Own::Unknown),
                "opencode `{name}` maps to tool:unknown"
            );
        }
        for name in PI_TOOLS {
            let reqs = approvals(PiCodec::default().decode(json!({
                "type": "extension_ui_request", "id": "ui-1", "method": "confirm",
                "title": format!("Allow {name}?"), "message": "x"
            })));
            assert_eq!(reqs.len(), 1, "pi `{name}`");
            assert_ne!(
                resolve(&reqs[0]),
                ToolAction::Own(Own::Unknown),
                "pi `{name}` maps to tool:unknown"
            );
        }
    }

    #[test]
    fn opencode_approvals_always_reply_once() {
        let c = OpenCodeCodec::default();
        let req = ApprovalRequest {
            request_id: "per_1".into(),
            tool_name: "bash".into(),
            input: Value::Null,
            tool_use_id: None,
            suggestions: None,
            tool_set: None,
        };
        assert_eq!(
            c.approval_frame(&req, &ApprovalDecision::AllowOnce)
                .unwrap()["reply"],
            "once"
        );
        assert_eq!(
            c.approval_frame(&req, &ApprovalDecision::deny("no"))
                .unwrap()["reply"],
            "reject"
        );
    }

    #[test]
    fn thread_slugs_and_mcp_overlay() {
        assert_eq!(thread_slug("wf/1 x"), "wf-1-x");
        assert_eq!(thread_slug(""), "thread");
        let overlay =
            opencode_mcp_config(&[McpServerSpec::new("tamma", "tamma").arg("mcp")], "wf-1");
        assert_eq!(
            overlay["mcp"]["tamma-mcp-wf-1"]["command"],
            json!(["tamma", "mcp"])
        );
    }

    #[test]
    fn session_paths_must_be_absolute() {
        assert!(safe_session_path("t", "relative/file.jsonl").is_err());
        assert!(safe_session_path("t", "-rf").is_err());
        let abs = std::env::temp_dir().join("s.jsonl");
        assert!(safe_session_path("t", &abs.to_string_lossy()).is_ok());
    }
}
