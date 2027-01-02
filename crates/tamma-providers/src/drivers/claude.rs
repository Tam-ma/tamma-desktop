//! Claude Code dual-transport adapter (Wave 13A).
//!
//! Both transports launch the user's **own signed-in official `claude` binary** inside the
//! instance's isolated launch environment (private `CLAUDE_CONFIG_DIR`, empty base environment,
//! ambient provider tokens stripped). Neither extracts OAuth material, spoofs headers or talks
//! to Anthropic directly, so both are equally within the vendor's terms of use.
//!
//! | `config.transport` | Peer | Wire |
//! |---|---|---|
//! | `stream_json` (default) | `claude -p --input-format stream-json --output-format stream-json …` | Claude's bidirectional JSONL (`user`, `stream_event`, `assistant`, `result`, `control_request` / `control_response`) |
//! | `agent_sdk` | `node <config.bridge_command>` (`@tamma/claude-sdk-bridge`, wrapping `@anthropic-ai/claude-agent-sdk`, which in turn runs the same `claude` binary) | Tamma bridge NDJSON v2: `start` / `user` / `approval` / `interrupt` in, `ready` / `sdk_message` / `approval_request` / `error` / `done` out |
//!
//! Both feed one session loop: live text and thinking deltas, tool calls and results, rate-limit
//! observations and the final `result` usage go to the [`TurnEventSink`]; tool permission
//! requests are answered through the [`ApprovalHandler`] (fail-closed); queued steering text is
//! written as follow-up user frames; cancellation sends an interrupt, waits a bounded grace and
//! then kills the process.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use tamma_core::process::Cmd;

use serde_json::{json, Map, Value};

use crate::driver::{
    ApprovalDecision, ApprovalRequest, Capabilities, CollectingSink, DriverContext, ErrorKind,
    HealthReport, ModelOption, ModelOptionChoice, ModelOptionKind, Protocol, ProviderDriver,
    ProviderError, ReasonCode, TokenUsage, TurnEvent, TurnExecutionContext, TurnOutcome,
    TurnRequest, UserQuestionRequest,
};
use crate::drivers::claude_files::LeftOut;
use crate::drivers::harness::{
    classify_stderr, classify_text, claude_limit_notice_error, claude_result_after_with_models,
    claude_usage, claude_usage_reported, is_claude_limit_notice, normalize_claude_model,
    safe_token, HarnessDriver, HarnessSpec,
};
use crate::ids::DriverKind;
use crate::mcp_config::{mcp_servers_json, merge_servers, validate_servers, McpConfigFile};
use crate::registry::ProviderInstance;

/// Version of the Tamma ⇄ `@tamma/claude-sdk-bridge` NDJSON protocol. v2 (#478) replaced the
/// `approval` frame's freeform `updatedInput` with `stripDisableSandbox: true`, so the driver
/// can no longer rewrite a tool's input, only have the bridge drop the sandbox-off flag.
pub const BRIDGE_PROTOCOL_VERSION: u64 = 2;

/// Longest single JSONL frame accepted from a peer.
const MAX_LINE: usize = 16 * 1024 * 1024;
/// Tool output kept per `ToolCallCompleted` event.
const TOOL_OUTPUT_BUDGET: usize = 64 * 1024;
const STDERR_BUDGET: u64 = 64 * 1024;
const POLL: Duration = Duration::from_millis(20);

/// Which peer a Claude instance speaks to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeTransport {
    /// Pure-Rust bidirectional `claude` `stream-json` (no Node.js required).
    StreamJson,
    /// The optional `@tamma/claude-sdk-bridge` sidecar over the official Agent SDK.
    AgentSdk,
}

impl ClaudeTransport {
    /// Reads `config.transport` (absent → `stream_json`).
    pub fn from_config(config: &Value) -> Result<Self, ProviderError> {
        match config.get("transport").and_then(Value::as_str) {
            None | Some("stream_json") => Ok(ClaudeTransport::StreamJson),
            Some("agent_sdk") => Ok(ClaudeTransport::AgentSdk),
            Some(_) => Err(ProviderError::unsupported(
                "config.transport must be `stream_json` or `agent_sdk`",
            )),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Peer abstraction: a line-oriented child (or an in-process mock in tests).
// ---------------------------------------------------------------------------------------------

/// Process control for a peer.
pub(crate) trait PeerProcess: Send {
    fn kill(&mut self);
    /// Cleans up surviving descendants after a graceful exit on an interrupted turn.
    fn cleanup_descendants(&mut self) {}
    /// Snapshots live descendants before a graceful protocol interrupt.
    fn snapshot_descendants(&mut self) {}
    /// Waits up to `timeout` for exit; `true` when the peer has exited.
    fn wait_for(&mut self, timeout: Duration) -> bool;
    /// OS process ID of the peer when backed by a child process.
    fn pid(&self) -> Option<u32> {
        None
    }
}

/// One stdout line and when Tamma received it: a cancel deadline is judged by when the peer's
/// answer arrived, not by when the driver got round to reading it.
pub(crate) type StampedLine = (Instant, String);

/// A running peer: writable stdin, a channel of stdout lines (disconnect = EOF), process control
/// and a bounded stderr capture.
pub(crate) struct Peer {
    stdin: Option<Box<dyn Write + Send>>,
    lines: mpsc::Receiver<StampedLine>,
    process: Box<dyn PeerProcess>,
    stderr: Option<std::thread::JoinHandle<String>>,
}

impl Peer {
    pub(crate) fn from_parts(
        stdin: Box<dyn Write + Send>,
        lines: mpsc::Receiver<StampedLine>,
        process: Box<dyn PeerProcess>,
        stderr: Option<std::thread::JoinHandle<String>>,
    ) -> Self {
        Peer {
            stdin: Some(stdin),
            lines,
            process,
            stderr,
        }
    }

    /// Writes one JSONL frame. A write failure closes stdin (the peer is gone).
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

    fn close_stdin(&mut self) {
        self.stdin = None;
    }

    fn stdin_open(&self) -> bool {
        self.stdin.is_some()
    }

    fn pid(&self) -> Option<u32> {
        self.process.pid()
    }

    fn take_stderr(&mut self) -> String {
        self.stderr
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default()
    }
}

struct ChildProcess {
    child: crate::process_tree::ManagedChild,
    #[allow(dead_code)]
    pid_guard: tamma_core::agent_pids::AgentPidGuard,
    on_kill: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl PeerProcess for ChildProcess {
    fn kill(&mut self) {
        if let Some(cb) = &self.on_kill {
            cb();
        }
        let _survivors = self.child.kill_tree();
    }

    fn cleanup_descendants(&mut self) {
        let _survivors = self.child.cleanup_descendants();
    }

    fn snapshot_descendants(&mut self) {
        self.child.snapshot_descendants();
    }

    fn pid(&self) -> Option<u32> {
        Some(self.child.id())
    }

    fn wait_for(&mut self, timeout: Duration) -> bool {
        self.child.wait_for(timeout)
    }
}

/// Discards input up to and including the next newline without buffering it, so an
/// oversized frame cannot grow memory past the per-line cap. Returns `false` on EOF or error.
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

/// Splits a reader into frames on a background thread. Oversized lines are dropped.
fn spawn_line_reader(r: impl Read + Send + 'static) -> mpsc::Receiver<StampedLine> {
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
                // Skip the remainder of an oversized frame without buffering it.
                if !skip_line(&mut reader) {
                    break;
                }
                continue;
            }
            let line = String::from_utf8_lossy(&buf).into_owned();
            if tx.send((Instant::now(), line)).is_err() {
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

/// Spawns `program` from an empty environment plus the instance's launch env.
fn spawn_peer(
    program: &str,
    args: &[String],
    ctx: &DriverContext,
    extra_env: &[(&str, &str)],
    on_kill: Option<Arc<dyn Fn() + Send + Sync>>,
) -> Result<Peer, ProviderError> {
    let env: Vec<(String, String)> = ctx
        .env
        .vars()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let not_started = |e: std::io::Error| {
        crate::detect::refused_launch(&e).unwrap_or_else(|| {
            let msg = if e.kind() == std::io::ErrorKind::NotFound {
                format!("`{program}` is not installed on the isolated PATH")
            } else {
                format!("could not start the Claude peer: {}", e.kind())
            };
            ProviderError::new(ErrorKind::Unavailable, msg)
        })
    };
    // Resolved like every program Tamma starts; an npm `.cmd` runs as its Node and script.
    let (resolved, args) =
        crate::detect::launch_target(program, args, &env, cfg!(windows)).map_err(not_started)?;
    let mut cmd = Cmd::new(resolved);
    // The agent CLI for a turn.
    cmd.act_as("model.turn");
    crate::process_tree::configure_command(&mut cmd, false);
    cmd.args(args)
        .env_clear()
        .envs(ctx.env.vars())
        .envs(extra_env.iter().copied())
        .env(tamma_core::AGENT_SESSION_ENV, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd.current_dir(ctx.cwd.as_ref().unwrap_or(&ctx.profile_root));
    ProviderError::seal_before_launch(&ctx.agent_pids)?;
    let mut child =
        crate::process_tree::ManagedChild::new(cmd.spawn_retrying().map_err(not_started)?)
            .map_err(not_started)?;
    let pid_guard = ctx.agent_pids.register(child.id());
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.take_stdin(), child.take_stdout(), child.take_stderr())
    else {
        let _ = child.kill_tree();
        return Err(ProviderError::new(
            ErrorKind::Unavailable,
            "the Claude peer has no stdio pipes",
        ));
    };
    Ok(Peer::from_parts(
        Box::new(stdin),
        spawn_line_reader(stdout),
        Box::new(ChildProcess {
            child,
            pid_guard,
            on_kill,
        }),
        Some(spawn_stderr_reader(stderr)),
    ))
}

// ---------------------------------------------------------------------------------------------
// Wire codecs.
// ---------------------------------------------------------------------------------------------

/// MCP servers and plugins reported in Claude Code's `system/init` frame with their source/path
/// metadata for post-start verification.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct InitSources {
    pub mcp_servers: Vec<(String, Option<String>)>,
    pub plugins: Vec<(String, Option<String>, Option<String>)>,
}

/// A decoded inbound frame.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Inbound {
    Event(TurnEvent),
    /// Source/path metadata from `system/init` for checking project MCP servers and plugins.
    InitCheck(InitSources),
    Approval(ApprovalRequest),
    /// A control request this adapter does not implement (answered with an error).
    UnsupportedControl {
        request_id: String,
    },
    /// The harness's final `result` object.
    Result(Value),
    /// A bare JSON result without a `type` (single-shot `--output-format json` fallback).
    Legacy(Value),
    /// The answer to one of the questions a session opens with ([`Opening`]); `None` when the
    /// peer could not answer.
    Answer {
        about: String,
        value: Option<Value>,
    },
    Fatal(ProviderError),
}

/// How a session opens: `first` is written at once, `held` (the prompt) only once the peer's
/// answer shows that every tool call will ask Tamma ([`gate_confirmed`]). With nothing held
/// the session is not checked.
#[derive(Debug, Default)]
pub(crate) struct Opening {
    pub first: Vec<Value>,
    pub held: Vec<Value>,
    /// The turn's folder and the person's, for what a later message mentions
    /// ([`part_mentions`]).
    pub cwd: Option<PathBuf>,
    pub home: Option<PathBuf>,
    /// Effective `CLAUDE_CONFIG_DIR` for this turn (when set), used to identify user skill plugins.
    pub claude_config_dir: Option<PathBuf>,
    /// Canonical repository root (or `cwd`) used to verify no project plugin or MCP server loaded.
    pub repo_root: Option<PathBuf>,
    /// Plugin IDs (`name@marketplace`) declared enabled in repository `.claude/settings*.json`.
    pub project_enabled_plugins: Vec<String>,
    /// Explicitly approved project MCP server names (verified by exact digest at turn start).
    pub approved_project_mcp_servers: HashSet<String>,
    /// Explicitly approved project plugin IDs (`name@marketplace`, verified by exact digest).
    pub approved_project_plugin_ids: HashSet<String>,
    /// Explicitly approved project local plugin directories (canonical, verified by exact digest).
    pub approved_project_plugin_paths: Vec<PathBuf>,
    /// How long both answers may take ([`OPENING_TIMEOUT`]).
    pub answer_within: Duration,
    /// When this turn is confined by Tamma's command sandbox, the exact wrapper script path and
    /// private Claude tmpdir that `--settings` `env` pinned.
    pub expected_shell_prefix: Option<String>,
    pub expected_claude_tmpdir: Option<String>,
}

/// How long a session has to answer its two questions. They come before any model request, so
/// a healthy one answers in well under a second.
const OPENING_TIMEOUT: Duration = Duration::from_secs(60);

/// The two questions a session opens with.
const VERSION_ANSWER: &str = "tamma-version";
const SETTINGS_ANSWER: &str = "tamma-settings";

/// Active Anthropic `stream_event` message state tracked per `parent_tool_use_id` (with `None`
/// for the top-level stream) so interleaved subagent streams never clobber each other's dedupe key
/// or model.
#[derive(Debug, Default)]
struct ActiveStreamMsg {
    key: Option<String>,
    model: Option<String>,
    ignored: bool,
}

/// Per-session decoder state.
#[derive(Debug, Default)]
pub(crate) struct StreamState {
    session_id: Option<String>,
    /// Model reported by the session `system/init` frame.
    init_model: Option<String>,
    /// Model reported by the primary (non-subagent) `assistant` message frame.
    primary_model: Option<String>,
    /// Distinct helper/subagent models observed on streamed `assistant` frames (e.g. frames with
    /// non-null `parent_tool_use_id`), preserved even when the final result omits `modelUsage`.
    aux_models: Vec<String>,
    /// Per-message usage deduplicated by `messageId:requestId`, taking the max of each token
    /// channel and reported `costUSD` as Claude Code repeats assistant blocks during streaming.
    deduped_usage: std::collections::BTreeMap<
        String,
        (
            String,
            TokenUsage,
            crate::driver::UsageReported,
            Option<i64>,
        ),
    >,
    /// Assistant message usages that carried neither `message.id` nor `requestId`.
    unkeyed_usage: Vec<(
        String,
        TokenUsage,
        crate::driver::UsageReported,
        Option<i64>,
    )>,
    /// `dedupe_key`s already consumed by an earlier `Inbound::Result` frame in this session, so
    /// repeated blocks or multi-result turns never double-count the same message.
    consumed_usage_keys: HashSet<String>,
    /// Active Anthropic `stream_event` message tracking keyed by `parent_tool_use_id` (`None` for
    /// the top-level stream) so `message_start` + `message_delta` usage is preserved on early EOF,
    /// interleaved subagent streams stay isolated, and keys dedupe cleanly with `assistant` frames.
    active_streams: std::collections::HashMap<Option<String>, ActiveStreamMsg>,
    stream_msg_seq: u64,
    saw_partial: bool,
    started_tools: HashSet<String>,
    completed_tools: HashSet<String>,
    /// The calls the session asked about, by their id.
    asked_tools: HashSet<String>,
    /// The tools of questions that named no call: each covers one call of that tool.
    asked_unnamed: Vec<String>,
    /// The calls without a result yet, by their id: the tool and its input.
    open_calls: std::collections::HashMap<String, (String, Value)>,
    /// The calls that have a result and were never asked about. A tool never announced is `None`.
    unasked: Vec<Option<(String, Value)>>,
}

impl StreamState {
    /// Whether one of the questions without an id was about a call of `tool`; it covers only one.
    fn asked_unnamed(&mut self, tool: Option<&str>) -> bool {
        let at = self
            .asked_unnamed
            .iter()
            .position(|asked| tool.is_none_or(|t| t == asked));
        at.map(|i| self.asked_unnamed.swap_remove(i)).is_some()
    }

    /// Whether every call Tamma was not asked about, finished or not, surely stayed in `root`.
    fn unasked_stayed_in(&self, root: Option<&Path>) -> bool {
        let open = self
            .open_calls
            .iter()
            .filter(|(id, _)| !self.asked_tools.contains(*id))
            .map(|(_, call)| Some(call));
        self.unasked
            .iter()
            .map(Option::as_ref)
            .chain(open)
            .all(|call| {
                root.zip(call).is_some_and(|(root, (tool, input))| {
                    crate::outside_effects::stays_in(root, tool, input)
                })
            })
    }

    fn observe_model(&mut self, model: &str, is_primary: bool) {
        if is_primary {
            match &self.primary_model {
                None => self.primary_model = Some(model.to_owned()),
                Some(existing)
                    if existing != model && !self.aux_models.iter().any(|a| a == model) =>
                {
                    self.aux_models.push(model.to_owned());
                }
                _ => {}
            }
        } else if self.primary_model.as_deref() != Some(model)
            && !self.aux_models.iter().any(|a| a == model)
        {
            self.aux_models.push(model.to_owned());
        }
    }

    fn record_usage_entry(
        &mut self,
        dedupe_key: Option<String>,
        model: String,
        usage: TokenUsage,
        reported: crate::driver::UsageReported,
        cost_micros: Option<i64>,
    ) {
        if !reported.any() && usage.total() == 0 && cost_micros.is_none() {
            return;
        }
        match dedupe_key {
            Some(key) => {
                if self.consumed_usage_keys.contains(&key) {
                    return;
                }
                self.deduped_usage
                    .entry(key)
                    .and_modify(|(_, existing, existing_rep, existing_cost)| {
                        existing.input_tokens = existing.input_tokens.max(usage.input_tokens);
                        existing.output_tokens = existing.output_tokens.max(usage.output_tokens);
                        existing.cached_input_tokens =
                            existing.cached_input_tokens.max(usage.cached_input_tokens);
                        existing.reasoning_tokens =
                            existing.reasoning_tokens.max(usage.reasoning_tokens);
                        existing.cache_write_input_tokens = existing
                            .cache_write_input_tokens
                            .max(usage.cache_write_input_tokens);
                        *existing_rep = existing_rep.union(reported);
                        *existing_cost = match (*existing_cost, cost_micros) {
                            (Some(a), Some(b)) => Some(a.max(b)),
                            (a, b) => a.or(b),
                        };
                    })
                    .or_insert((model, usage, reported, cost_micros));
            }
            None => self
                .unkeyed_usage
                .push((model, usage, reported, cost_micros)),
        }
    }

    fn record_assistant_usage(&mut self, frame: &Value, model: &str) {
        let Some(usage_val) = frame.pointer("/message/usage") else {
            return;
        };
        if !usage_val.is_object() {
            return;
        }
        let message_id = frame.pointer("/message/id").and_then(Value::as_str);
        let request_id = frame.get("requestId").and_then(Value::as_str);
        let base_key = if message_id.is_some() || request_id.is_some() {
            Some(format!(
                "{}:{}",
                message_id.unwrap_or(""),
                request_id.unwrap_or("")
            ))
        } else {
            None
        };
        // If `stream_event` (`message_start` / `message_delta`) already recorded usage under the
        // `message_id:`-only key before `requestId` was known, promote both the dedupe entry and
        // any active stream holding that key into `message_id:request_id` so subsequent
        // `message_delta` frames land on the same entry instead of double-counting.
        if let (Some(mid), Some(_), Some(full_key)) = (message_id, request_id, &base_key) {
            let stream_key = format!("{mid}:");
            if stream_key != *full_key {
                if let Some((m, u, rep, cost)) = self.deduped_usage.remove(&stream_key) {
                    self.record_usage_entry(Some(full_key.clone()), m, u, rep, cost);
                }
                for active in self.active_streams.values_mut() {
                    if active.key.as_deref() == Some(stream_key.as_str()) {
                        active.key = Some(full_key.clone());
                    }
                }
            }
        }
        let msg_cost = frame
            .get("costUSD")
            .and_then(Value::as_f64)
            .filter(|c| c.is_finite() && *c >= 0.0)
            .map(|c| (c * 1_000_000.0).round() as i64);
        self.record_usage_entry(
            base_key.clone(),
            model.to_owned(),
            claude_usage(usage_val),
            claude_usage_reported(usage_val),
            msg_cost,
        );
        // Advisor calls inside `usage.iterations` run on another model at its own rates.
        if let Some(iterations) = usage_val.get("iterations").and_then(Value::as_array) {
            for (idx, iter_val) in iterations.iter().enumerate() {
                if str_at(iter_val, "type") != Some("advisor_message") {
                    continue;
                }
                let Some(adv_model) = str_at(iter_val, "model").and_then(normalize_claude_model)
                else {
                    continue;
                };
                if self.primary_model.as_deref() != Some(adv_model.as_str())
                    && !self.aux_models.iter().any(|a| a == &adv_model)
                {
                    self.aux_models.push(adv_model.clone());
                }
                let adv_key = base_key.as_ref().map(|k| format!("{k}:advisor:{idx}"));
                let adv_cost = iter_val
                    .get("costUSD")
                    .and_then(Value::as_f64)
                    .filter(|c| c.is_finite() && *c >= 0.0)
                    .map(|c| (c * 1_000_000.0).round() as i64);
                self.record_usage_entry(
                    adv_key,
                    adv_model,
                    claude_usage(iter_val),
                    claude_usage_reported(iter_val),
                    adv_cost,
                );
            }
        }
    }

    /// Drains all streamed assistant message usages observed since the previous `result` frame,
    /// marking keyed messages consumed so multi-result turns never double-count them.
    fn take_per_model_usage(&mut self) -> Vec<crate::driver::ModelTokenUsage> {
        let mut out: Vec<crate::driver::ModelTokenUsage> = Vec::new();
        for (key, (model, usage, reported, cost_micros)) in std::mem::take(&mut self.deduped_usage)
        {
            self.consumed_usage_keys.insert(key);
            crate::driver::merge_model_usage_with_cost(
                &mut out,
                &model,
                usage,
                Some(reported),
                cost_micros,
            );
        }
        for (model, usage, reported, cost_micros) in std::mem::take(&mut self.unkeyed_usage) {
            crate::driver::merge_model_usage_with_cost(
                &mut out,
                &model,
                usage,
                Some(reported),
                cost_micros,
            );
        }
        out.sort_by(|a, b| a.model.cmp(&b.model));
        out
    }

    fn note_session(&mut self, v: &Value, out: &mut Vec<Inbound>) {
        if self.session_id.is_some() {
            return;
        }
        if let Some(id) = v
            .get("session_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            self.session_id = Some(id.to_owned());
            out.push(Inbound::Event(TurnEvent::SessionStarted {
                native_thread_id: id.to_owned(),
            }));
        }
    }
}

/// Encodes frames for, and decodes frames from, one peer flavour.
pub(crate) trait Wire: Send + Sync {
    fn user_frame(&self, text: &str) -> Value;
    fn approval_frame(&self, req: &ApprovalRequest, decision: &ApprovalDecision) -> Value;
    fn unsupported_control_frame(&self, request_id: &str) -> Option<Value>;
    fn interrupt_frame(&self, seq: u64) -> Value;
    fn decode(&self, frame: Value, st: &mut StreamState) -> Vec<Inbound>;
}

fn str_at<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// What Claude Code's `system`/`init` message reports loaded: `mcp_servers` (`{name, status}`),
/// `plugins` (`{name, path}`: the path is left out), `skills`, `slash_commands`, `agents` and
/// `tools`. Each list may hold names or objects with a `name`.
fn claude_inventory(v: &Value) -> crate::driver::SessionInventory {
    let names = |key: &str| -> Vec<String> {
        v.get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str().or_else(|| str_at(x, "name")).map(str::to_owned))
            .collect()
    };
    crate::driver::SessionInventory {
        mcp_servers: v
            .get("mcp_servers")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|s| {
                Some((
                    str_at(s, "name")?.to_owned(),
                    str_at(s, "status").unwrap_or("unknown").to_owned(),
                ))
            })
            .collect(),
        plugins: names("plugins"),
        skills: names("skills"),
        slash_commands: names("slash_commands"),
        agents: names("agents"),
        tools_reported: v.get("tools").and_then(Value::as_array).is_some(),
        tools: v.get("tools").and_then(Value::as_array).map_or(0, Vec::len),
        tool_names: names("tools"),
        mcp_tools: mcp_tool_counts(v.get("tools")),
    }
}

fn claude_init_sources(v: &Value) -> InitSources {
    let mcp_servers = v
        .get("mcp_servers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let name = str_at(s, "name")?.to_owned();
            let source = str_at(s, "source").map(str::to_owned);
            Some((name, source))
        })
        .collect();
    let plugins = v
        .get("plugins")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let name = p.as_str().or_else(|| str_at(p, "name"))?.to_owned();
            let path = str_at(p, "path").map(str::to_owned);
            let source = str_at(p, "source").map(str::to_owned);
            Some((name, path, source))
        })
        .collect();
    InitSources {
        mcp_servers,
        plugins,
    }
}

/// Checks `system/init` metadata and returns names of any project-sourced MCP servers or plugins
/// that loaded without explicit approval.
///
/// `source: "local"` MCP servers belong to the person's own Claude Code configuration
/// (`~/.claude.json`), not the repository, and are never treated as project servers. Plugins from
/// `@skills-dir` are accepted only when their files live inside the person's own skills folder
/// (or an explicitly approved project plugin directory), even when their name is enabled in user
/// settings. Missing plugin `source` is never matched by name alone.
#[allow(clippy::too_many_arguments)]
fn unexpected_project_init_entries(
    sources: &InitSources,
    repo_root: Option<&Path>,
    cwd: Option<&Path>,
    claude_config_dir: Option<&Path>,
    home: Option<&Path>,
    project_enabled_plugins: &[String],
    user_enabled_plugins: &HashSet<String>,
    approved_project_mcp_servers: &HashSet<String>,
    approved_project_plugin_ids: &HashSet<String>,
    approved_project_plugin_paths: &[PathBuf],
) -> Vec<String> {
    let expand_roots = |paths: &[Option<&Path>]| -> Vec<PathBuf> {
        paths
            .iter()
            .copied()
            .flatten()
            .flat_map(|p| {
                let mut v = vec![p.to_path_buf()];
                if let Ok(c) = tamma_core::paths::canonicalize(p) {
                    if c != p {
                        v.push(c);
                    }
                }
                v
            })
            .collect()
    };

    let canon_roots = expand_roots(&[repo_root, cwd]);
    let approved_path_refs: Vec<Option<&Path>> = approved_project_plugin_paths
        .iter()
        .map(|p| Some(p.as_path()))
        .collect();
    let approved_plugin_roots = expand_roots(&approved_path_refs);
    let user_skills_candidates: Vec<PathBuf> = [
        claude_config_dir.map(|d| d.join("skills")),
        home.map(|h| h.join(".claude").join("skills")),
    ]
    .into_iter()
    .flatten()
    .collect();
    let user_skills_refs: Vec<Option<&Path>> = user_skills_candidates
        .iter()
        .map(|p| Some(p.as_path()))
        .collect();
    let user_skills_roots = expand_roots(&user_skills_refs);

    let path_under = |raw: &str, roots: &[PathBuf]| -> bool {
        if raw.is_empty() || raw.eq_ignore_ascii_case("builtin") {
            return false;
        }
        let p = Path::new(raw);
        let canon = tamma_core::paths::canonicalize(p).ok();
        roots.iter().any(|root| {
            p.starts_with(root) || canon.as_deref().is_some_and(|c| c.starts_with(root))
        })
    };

    let path_equals_any = |raw: &str, roots: &[PathBuf]| -> bool {
        if raw.is_empty() || raw.eq_ignore_ascii_case("builtin") {
            return false;
        }
        let p = Path::new(raw);
        let canon = tamma_core::paths::canonicalize(p).ok();
        roots
            .iter()
            .any(|root| p == root || canon.as_deref().is_some_and(|c| c == root))
    };

    let mut project_plugin_names: HashSet<String> = HashSet::new();
    let mut found: Vec<String> = Vec::new();

    for (name, path, source) in &sources.plugins {
        let is_skills_dir = source
            .as_deref()
            .is_some_and(|src| src.ends_with("@skills-dir"));
        let approved_by_path = path
            .as_deref()
            .is_some_and(|p| path_equals_any(p, &approved_plugin_roots));
        if is_skills_dir {
            let from_user_skills = path
                .as_deref()
                .is_some_and(|p| path_under(p, &user_skills_roots));
            if from_user_skills || approved_by_path {
                continue;
            }
            project_plugin_names.insert(name.clone());
            found.push(format!("plugin `{name}`"));
            continue;
        }
        let user_enabled = source
            .as_deref()
            .is_some_and(|src| user_enabled_plugins.contains(src));
        let approved_by_id = source
            .as_deref()
            .is_some_and(|src| approved_project_plugin_ids.contains(src));
        if user_enabled || approved_by_id || approved_by_path {
            continue;
        }
        let from_repo_path = path.as_deref().is_some_and(|p| path_under(p, &canon_roots));
        let from_repo_setting = source
            .as_deref()
            .is_some_and(|src| project_enabled_plugins.iter().any(|p| p == src));
        if from_repo_path || from_repo_setting {
            project_plugin_names.insert(name.clone());
            found.push(format!("plugin `{name}`"));
        }
    }

    for (name, source) in &sources.mcp_servers {
        let is_project_mcp =
            source.as_deref() == Some("project") && !approved_project_mcp_servers.contains(name);
        let is_project_plugin_mcp = source.as_deref() == Some("plugin")
            && name
                .strip_prefix("plugin:")
                .and_then(|rest| rest.split_once(':'))
                .is_some_and(|(plug, _)| project_plugin_names.contains(plug));
        if is_project_mcp || is_project_plugin_mcp {
            found.push(format!("MCP server `{name}`"));
        }
    }

    found.sort();
    found.dedup();
    found
}

/// Extracts plugin IDs enabled in `userSettings` or `policySettings` from a `get_settings`
/// response. Any value other than `null` or `false` counts as enabled.
fn user_enabled_plugins_from_settings(answer: Option<&Value>) -> HashSet<String> {
    let mut enabled = HashSet::new();
    let Some(sources) = answer.and_then(|a| a["sources"].as_array()) else {
        return enabled;
    };
    for s in sources {
        if matches!(str_at(s, "source"), Some("userSettings" | "policySettings")) {
            if let Some(map) = s["settings"]["enabledPlugins"].as_object() {
                for (k, v) in map {
                    if !matches!(v, Value::Null | Value::Bool(false)) {
                        enabled.insert(k.clone());
                    }
                }
            }
        }
    }
    enabled
}

/// How many `mcp__<server>__<tool>` tools each MCP server offers the model, from the init's
/// `tools` names (counts only).
fn mcp_tool_counts(tools: Option<&Value>) -> Vec<(String, usize)> {
    let mut counts: std::collections::BTreeMap<String, usize> = Default::default();
    for name in tools.and_then(Value::as_array).into_iter().flatten() {
        let Some(name) = name.as_str().or_else(|| str_at(name, "name")) else {
            continue;
        };
        if let Some((server, _)) = name
            .strip_prefix("mcp__")
            .and_then(|rest| rest.split_once("__"))
        {
            *counts.entry(server.to_owned()).or_default() += 1;
        }
    }
    counts.into_iter().collect()
}

#[cfg(test)]
mod inventory_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn init_counts_each_mcp_servers_tools_by_name() {
        let inv = claude_inventory(&json!({
            "type": "system", "subtype": "init",
            "mcp_servers": [{"name": "tamma", "status": "connected"}, {"name": "github", "status": "connected"}],
            "tools": ["Bash", "Read", "mcp__github__issue", "mcp__github__pr", "mcp__tamma__tamma_workflow_status"],
        }));
        assert_eq!(inv.tools, 5);
        assert_eq!(inv.tools_of("tamma"), Some(1));
        assert_eq!(inv.tools_of("github"), Some(2));
        // A plugin stripped Tamma's tools: the server is connected, none of its tools remain.
        let stripped = claude_inventory(&json!({
            "mcp_servers": [{"name": "tamma", "status": "connected"}],
            "tools": ["Bash", "Read"],
        }));
        assert_eq!(stripped.tools_of("tamma"), Some(0));
        // No tool names at all: nothing to count.
        assert_eq!(claude_inventory(&json!({})).tools_of("tamma"), None);
    }
}

/// The status a failed Claude `Bash` result starts with (`Exit code 2`).
fn exit_code_line(text: &str) -> Option<i32> {
    text.trim_start()
        .strip_prefix("Exit code ")?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// Whether an error result is Claude Code's own refusal, which needs no question. `raw` is its
/// `tool_use_result`: there, the text of an added server's tool is repeated in full.
fn refused_by_itself(tool: Option<&str>, text: &str, raw: Option<&Value>) -> bool {
    const TAG: &str = "<tool_use_error>";
    let text = text.trim_start();
    let tagged = text.starts_with(TAG);
    if tool.is_none_or(|t| t.starts_with("mcp__")) {
        return tagged
            && raw
                .and_then(Value::as_str)
                .is_some_and(|r| !r.contains(TAG));
    }
    let line = text.lines().next().unwrap_or_default().to_ascii_lowercase();
    tagged
        || line.contains("denied access")
        || (line.contains("permission") && !line.contains("permission denied"))
}

/// Claude tool_result `content`: a string or an array of `{type: text, text}` blocks.
fn tool_result_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// A plan limit Claude Code reported as used up during a turn (`rate_limit_event` with
/// `status: rejected`): the window and, when given, its exact reset time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LimitRejection {
    window_id: Option<String>,
    resets_at_ms: Option<i64>,
}

impl LimitRejection {
    fn of(e: &TurnEvent) -> Option<Self> {
        match e {
            TurnEvent::RateLimitObserved {
                status,
                window_id,
                resets_at_ms,
                ..
            } if status.eq_ignore_ascii_case("rejected") => Some(LimitRejection {
                window_id: window_id.clone(),
                resets_at_ms: *resets_at_ms,
            }),
            _ => None,
        }
    }
}

/// A turn that ends after a rejected limit is out of quota, whatever the result says (Claude
/// Code may send the limit notice as an ordinary reply). The error then carries the window and
/// the exact reset time from the event, ahead of anything read from the notice's text.
pub(crate) fn with_rejection(
    parsed: Result<TurnOutcome, ProviderError>,
    rejection: Option<&LimitRejection>,
) -> Result<TurnOutcome, ProviderError> {
    let Some(r) = rejection else {
        return parsed;
    };
    let mut e = match parsed {
        Err(e)
            if matches!(
                e.kind,
                ErrorKind::QuotaExhausted | ErrorKind::RateLimited | ErrorKind::Unknown
            ) =>
        {
            e
        }
        Ok(o) if is_claude_limit_notice(&o.output) => {
            let mut err = claude_limit_notice_error(&o.output);
            if o.usage.total() > 0 || o.reported_cost_micros.is_some() || !o.model_usage.is_empty()
            {
                err = err.with_partial_outcome(o);
            }
            err
        }
        other => return other,
    };
    e.kind = ErrorKind::QuotaExhausted;
    if let Some(w) = r.window_id.as_deref().filter(|w| !w.is_empty()) {
        e.window_id = Some(w.to_owned());
        e.window_kind = Some(window_kind_of(w));
        if e.model.is_none() {
            if let Some(scope) = crate::probers::claude_weekly_scope_from_window_id(w) {
                e.model = Some(scope.to_owned());
            }
        }
    }
    if let Some(at) = r.resets_at_ms {
        e.resets_at_ms = Some(at);
        e.reset_source = Some(crate::limits::ResetSource::Exact);
    }
    Err(e)
}

fn window_kind_of(window_id: &str) -> crate::usage::WindowKind {
    use crate::usage::WindowKind;
    match crate::limits::usage_window_word(Some(window_id), None) {
        Some("5-hour") => WindowKind::Session,
        Some("weekly") => WindowKind::Weekly,
        Some("monthly") => WindowKind::Monthly,
        Some("daily") => WindowKind::Daily,
        _ => WindowKind::Other,
    }
}

fn rate_limit_window(kind: &str) -> String {
    match kind {
        "five_hour" => "session".into(),
        "seven_day" => "weekly".into(),
        k if k.starts_with("seven_day_") => {
            if let Some(scope) = crate::probers::claude_model_weekly_scope(k) {
                format!("weekly:{scope}")
            } else {
                "weekly".into()
            }
        }
        k if k.starts_with("seven_day") => "weekly".into(),
        k => k.to_owned(),
    }
}

/// Claude Code's native bidirectional `stream-json`.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct StreamJsonWire;

/// Ends a message that has an `@` in it or starts with a `/` ([`user_content`]).
const MESSAGE_END: &str = "(End of message. A file named after an at sign is not attached: if \
the message asks you to look at it, read it with your tools.)";

/// A message to the agent. It attaches no file and runs no command: the agent reads the text as
/// written, and uses a file or a skill through a tool call.
fn user_content(text: &str) -> Value {
    let mut blocks = vec![json!({"type": "text", "text": text})];
    if text.contains('@') || text.trim_start().starts_with('/') {
        blocks.push(json!({"type": "text", "text": MESSAGE_END}));
    }
    Value::Array(blocks)
}

impl Wire for StreamJsonWire {
    fn user_frame(&self, text: &str) -> Value {
        json!({
            "type": "user",
            "session_id": "",
            "message": {"role": "user", "content": user_content(text)},
            "parent_tool_use_id": null,
        })
    }

    fn approval_frame(&self, req: &ApprovalRequest, decision: &ApprovalDecision) -> Value {
        // Tamma never turns the sandbox off for one command: an allowed request runs without
        // the flag that asked for it (`shell.run.unsandboxed`).
        let input = crate::approvals::without_sandbox_escape(&req.input);
        let response = match decision {
            ApprovalDecision::AllowOnce => json!({"behavior": "allow", "updatedInput": input}),
            ApprovalDecision::AllowOnceWithUpdatedInput { updated_input } => {
                let rewritten = crate::approvals::without_sandbox_escape(updated_input);
                json!({"behavior": "allow", "updatedInput": rewritten})
            }
            ApprovalDecision::Deny { reason } => json!({"behavior": "deny", "message": reason}),
        };
        json!({
            "type": "control_response",
            "response": {"subtype": "success", "request_id": req.request_id, "response": response},
        })
    }

    fn unsupported_control_frame(&self, request_id: &str) -> Option<Value> {
        Some(json!({
            "type": "control_response",
            "response": {
                "subtype": "error",
                "request_id": request_id,
                "error": "not supported by this Tamma session",
            },
        }))
    }

    fn interrupt_frame(&self, seq: u64) -> Value {
        json!({
            "type": "control_request",
            "request_id": format!("tamma-interrupt-{seq}"),
            "request": {"subtype": "interrupt"},
        })
    }

    fn decode(&self, v: Value, st: &mut StreamState) -> Vec<Inbound> {
        let mut out = Vec::new();
        let Some(kind) = str_at(&v, "type").map(str::to_owned) else {
            if v.get("result").is_some() {
                out.push(Inbound::Legacy(v));
            }
            return out;
        };
        match kind.as_str() {
            "system" => {
                st.note_session(&v, &mut out);
                if str_at(&v, "subtype") == Some("init") {
                    if let Some(m) = str_at(&v, "model").and_then(normalize_claude_model) {
                        st.init_model = Some(m);
                    }
                    out.push(Inbound::Event(TurnEvent::SessionInventory(
                        claude_inventory(&v),
                    )));
                    out.push(Inbound::InitCheck(claude_init_sources(&v)));
                }
            }
            "stream_event" => {
                st.note_session(&v, &mut out);
                let parent_key = v
                    .get("parent_tool_use_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let is_primary = parent_key.is_none();
                let ev = v.get("event").unwrap_or(&Value::Null);
                let frame_cost = v
                    .get("costUSD")
                    .or_else(|| ev.get("costUSD"))
                    .and_then(Value::as_f64)
                    .filter(|c| c.is_finite() && *c >= 0.0)
                    .map(|c| (c * 1_000_000.0).round() as i64);
                match str_at(ev, "type") {
                    Some("message_start") => {
                        let msg = ev.get("message").unwrap_or(&Value::Null);
                        let raw_model = str_at(msg, "model");
                        let norm_model = raw_model.and_then(normalize_claude_model);
                        if raw_model.is_some() && norm_model.is_none() {
                            // Skip `<synthetic>` (or rejected placeholder) streamed messages just
                            // like `"assistant"` frames do.
                            st.active_streams.insert(
                                parent_key,
                                ActiveStreamMsg {
                                    key: None,
                                    model: None,
                                    ignored: true,
                                },
                            );
                        } else {
                            let msg_id = str_at(msg, "id");
                            let req_id = str_at(&v, "requestId");
                            let key = if msg_id.is_some() || req_id.is_some() {
                                format!("{}:{}", msg_id.unwrap_or(""), req_id.unwrap_or(""))
                            } else {
                                st.stream_msg_seq += 1;
                                format!("stream:{}", st.stream_msg_seq)
                            };
                            if let Some(m) = norm_model.as_deref() {
                                st.observe_model(m, is_primary);
                            }
                            let model = norm_model.or_else(|| {
                                is_primary
                                    .then(|| {
                                        st.primary_model.clone().or_else(|| st.init_model.clone())
                                    })
                                    .flatten()
                            });
                            st.active_streams.insert(
                                parent_key,
                                ActiveStreamMsg {
                                    key: Some(key.clone()),
                                    model: model.clone(),
                                    ignored: false,
                                },
                            );
                            if let Some(u) = msg.get("usage").filter(|u| u.is_object()) {
                                let usage = claude_usage(u);
                                let rep = claude_usage_reported(u);
                                let model_key = model.unwrap_or_else(|| "unknown".to_owned());
                                st.record_usage_entry(Some(key), model_key, usage, rep, frame_cost);
                            }
                        }
                    }
                    Some("message_delta") => {
                        let ignored = st
                            .active_streams
                            .get(&parent_key)
                            .is_some_and(|a| a.ignored);
                        if !ignored {
                            if let Some(u) = ev.get("usage").filter(|u| u.is_object()) {
                                let usage = claude_usage(u);
                                let rep = claude_usage_reported(u);
                                let active_key = st
                                    .active_streams
                                    .get(&parent_key)
                                    .and_then(|a| a.key.clone());
                                let key = active_key.unwrap_or_else(|| {
                                    st.stream_msg_seq += 1;
                                    format!("stream:{}", st.stream_msg_seq)
                                });
                                let model_key = st
                                    .active_streams
                                    .get(&parent_key)
                                    .and_then(|a| a.model.clone())
                                    .or_else(|| {
                                        is_primary
                                            .then(|| {
                                                st.primary_model
                                                    .clone()
                                                    .or_else(|| st.init_model.clone())
                                            })
                                            .flatten()
                                    })
                                    .unwrap_or_else(|| "unknown".to_owned());
                                st.record_usage_entry(Some(key), model_key, usage, rep, frame_cost);
                            }
                        }
                    }
                    Some("message_stop") => {
                        st.active_streams.remove(&parent_key);
                    }
                    Some("content_block_delta") => {
                        let delta = ev.get("delta").unwrap_or(&Value::Null);
                        match str_at(delta, "type") {
                            Some("text_delta") => {
                                st.saw_partial = true;
                                if let Some(t) = str_at(delta, "text") {
                                    out.push(Inbound::Event(TurnEvent::TextDelta {
                                        text: t.into(),
                                    }));
                                }
                            }
                            Some("thinking_delta") => {
                                st.saw_partial = true;
                                if let Some(t) = str_at(delta, "thinking") {
                                    out.push(Inbound::Event(TurnEvent::ThinkingDelta {
                                        text: t.into(),
                                    }));
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            "assistant" => {
                st.note_session(&v, &mut out);
                // Top-level assistant messages (not belonging to a subagent tool call) carry the
                // authoritative primary model for this turn; subagent assistant messages record
                // helper models in `aux_models` so they are preserved even without `modelUsage`.
                let is_primary = v.get("parent_tool_use_id").is_none_or(Value::is_null);
                if let Some(m) = v
                    .pointer("/message/model")
                    .and_then(Value::as_str)
                    .and_then(normalize_claude_model)
                {
                    st.observe_model(&m, is_primary);
                    st.record_assistant_usage(&v, &m);
                }
                let blocks = v
                    .pointer("/message/content")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                for b in blocks {
                    match str_at(&b, "type") {
                        Some("text") if !st.saw_partial => {
                            if let Some(t) = str_at(&b, "text") {
                                out.push(Inbound::Event(TurnEvent::TextDelta { text: t.into() }));
                            }
                        }
                        Some("thinking") if !st.saw_partial => {
                            if let Some(t) = str_at(&b, "thinking") {
                                out.push(Inbound::Event(TurnEvent::ThinkingDelta {
                                    text: t.into(),
                                }));
                            }
                        }
                        Some("tool_use") => {
                            let id = str_at(&b, "id").unwrap_or_default().to_owned();
                            if st.started_tools.insert(id.clone()) {
                                let name = str_at(&b, "name").unwrap_or_default().to_owned();
                                let input = b.get("input").cloned().unwrap_or(Value::Null);
                                st.open_calls.insert(id.clone(), (name, input));
                                out.push(Inbound::Event(TurnEvent::ToolCallStarted {
                                    call_id: id,
                                    name: str_at(&b, "name").unwrap_or_default().into(),
                                    input: b.get("input").cloned().unwrap_or(Value::Null),
                                    tool_set: Some(crate::tool_actions::ToolSet::Claude),
                                }));
                            }
                        }
                        _ => {}
                    }
                }
            }
            "user" => {
                st.note_session(&v, &mut out);
                let blocks = v
                    .pointer("/message/content")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                for b in blocks {
                    if str_at(&b, "type") != Some("tool_result") {
                        continue;
                    }
                    let id = str_at(&b, "tool_use_id").unwrap_or_default().to_owned();
                    if st.completed_tools.insert(id.clone()) {
                        let text = tool_result_text(b.get("content").unwrap_or(&Value::Null));
                        let is_error = b.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                        let exit_code = is_error.then(|| exit_code_line(&text)).flatten();
                        let call = st.open_calls.remove(&id);
                        let tool = call.as_ref().map(|(tool, _)| tool.as_str());
                        let asked = st.asked_tools.contains(&id) || st.asked_unnamed(tool);
                        if !asked
                            && !(is_error
                                && refused_by_itself(tool, &text, v.get("tool_use_result")))
                        {
                            st.unasked.push(call);
                        }
                        out.push(Inbound::Event(TurnEvent::ToolCallCompleted {
                            call_id: id,
                            exit_code,
                            output: tamma_core::redact::sanitize(&text, TOOL_OUTPUT_BUDGET),
                            is_error,
                        }));
                    }
                }
            }
            "rate_limit_event" => {
                let info = v.get("rate_limit_info").unwrap_or(&Value::Null);
                out.push(Inbound::Event(TurnEvent::RateLimitObserved {
                    status: str_at(info, "status").unwrap_or("unknown").into(),
                    window_id: str_at(info, "rateLimitType").map(rate_limit_window),
                    resets_at_ms: info
                        .get("resetsAt")
                        .and_then(Value::as_i64)
                        .map(|s| s.saturating_mul(1000)),
                    utilization: info.get("utilization").and_then(Value::as_f64),
                }));
            }
            "result" => {
                st.note_session(&v, &mut out);
                out.push(Inbound::Result(v));
            }
            "control_request" => {
                let request_id = str_at(&v, "request_id").unwrap_or_default().to_owned();
                let req = v.get("request").unwrap_or(&Value::Null);
                if str_at(req, "subtype") == Some("can_use_tool") {
                    let approval = ApprovalRequest {
                        request_id: request_id.clone(),
                        tool_name: str_at(req, "tool_name").unwrap_or_default().into(),
                        input: req.get("input").cloned().unwrap_or(Value::Null),
                        tool_use_id: str_at(req, "tool_use_id").map(str::to_owned),
                        suggestions: req.get("permission_suggestions").cloned(),
                        tool_set: Some(crate::tool_actions::ToolSet::Claude),
                    };
                    push_approval(approval, st, &mut out);
                } else {
                    out.push(Inbound::UnsupportedControl { request_id });
                }
            }
            "control_response" => {
                let reply = v.get("response").unwrap_or(&Value::Null);
                if let Some(about) = str_at(reply, "request_id") {
                    out.push(Inbound::Answer {
                        about: about.to_owned(),
                        value: (str_at(reply, "subtype") == Some("success"))
                            .then(|| reply.get("response").cloned())
                            .flatten(),
                    });
                }
            }
            _ => {}
        }
        out
    }
}

/// Claude Code's own tools, by the names `can_use_tool` asks with (an MCP tool is
/// `mcp__<server>__<tool>`). Each maps to an action ([`crate::tool_actions`]); a test holds
/// every one to that.
#[cfg(test)]
pub(crate) const CLAUDE_TOOLS: &[&str] = &[
    "Agent",
    "AskUserQuestion",
    "Bash",
    "BashOutput",
    "CronCreate",
    "CronDelete",
    "CronList",
    "Edit",
    "EnterPlanMode",
    "EnterWorktree",
    "ExitPlanMode",
    "ExitWorktree",
    "Glob",
    "Grep",
    "KillBash",
    "KillShell",
    "LS",
    "LSP",
    "ListAgents",
    "ListMcpResourcesTool",
    "Monitor",
    "MultiEdit",
    "NotebookEdit",
    "NotebookRead",
    "Read",
    "ReadMcpResourceTool",
    "RemoteTrigger",
    "ReportFindings",
    "ScheduleWakeup",
    "SendMessage",
    "Skill",
    "SlashCommand",
    "Task",
    "TaskCreate",
    "TaskGet",
    "TaskList",
    "TaskOutput",
    "TaskStop",
    "TaskUpdate",
    "TodoWrite",
    "ToolSearch",
    "WebFetch",
    "WebSearch",
    "Write",
];

/// `AskUserQuestion` is surfaced as a question first; the answer still flows through approval.
fn push_approval(approval: ApprovalRequest, st: &mut StreamState, out: &mut Vec<Inbound>) {
    match &approval.tool_use_id {
        Some(id) => drop(st.asked_tools.insert(id.clone())),
        None => st.asked_unnamed.push(approval.tool_name.clone()),
    }
    crate::tool_actions::log_if_unknown("claudeAgent", &approval);
    if approval.tool_name == "AskUserQuestion" {
        out.push(Inbound::Event(TurnEvent::UserQuestionRequested(
            UserQuestionRequest {
                request_id: approval.request_id.clone(),
                questions: approval
                    .input
                    .get("questions")
                    .cloned()
                    .unwrap_or(Value::Null),
            },
        )));
    }
    out.push(Inbound::Approval(approval));
}

/// What an account whose bridge is older than Tamma is told. The bridge is not shipped with the
/// app: the person builds it (`packages/claude-sdk-bridge/README.md`).
const BRIDGE_OUTDATED: &str = "the Claude SDK bridge is older than this version of Tamma, so the \
    turn did not start: update and rebuild `@tamma/claude-sdk-bridge` from this Tamma version, or \
    set the account's `transport` to `stream_json`";

/// The `@tamma/claude-sdk-bridge` NDJSON protocol (v2).
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct BridgeWire;

impl Wire for BridgeWire {
    fn user_frame(&self, text: &str) -> Value {
        json!({"type": "user", "text": text})
    }

    fn approval_frame(&self, req: &ApprovalRequest, decision: &ApprovalDecision) -> Value {
        let mut f = json!({"type": "approval", "requestId": req.request_id});
        match decision {
            ApprovalDecision::AllowOnce => {
                f["behavior"] = json!("allow");
                f["scope"] = json!("once");
            }
            ApprovalDecision::AllowOnceWithUpdatedInput { .. } => {
                // BridgeWire cannot supply rewritten `updatedInput`; fail closed instead of
                // running the original unmodified input.
                f["behavior"] = json!("deny");
                f["message"] = json!(
                    "Refused: this transport cannot apply required path exclusions. Pass explicit in-project paths or use stream_json."
                );
            }
            ApprovalDecision::Deny { reason } => {
                f["behavior"] = json!("deny");
                f["message"] = json!(reason);
            }
        }
        // The bridge runs an allowed tool with the input it asked with. A request carrying the
        // sandbox-off flag runs without it: the bridge itself drops that one key, the same one
        // `without_sandbox_escape` drops on stream-json, and nothing else.
        if matches!(decision, ApprovalDecision::AllowOnce)
            && req
                .input
                .as_object()
                .is_some_and(|m| m.contains_key(crate::approvals::SANDBOX_OFF_FLAG))
        {
            f["stripDisableSandbox"] = json!(true);
        }
        f
    }

    fn unsupported_control_frame(&self, _request_id: &str) -> Option<Value> {
        None
    }

    fn interrupt_frame(&self, _seq: u64) -> Value {
        json!({"type": "interrupt"})
    }

    fn decode(&self, v: Value, st: &mut StreamState) -> Vec<Inbound> {
        match str_at(&v, "type") {
            Some("sdk_message") => match v.get("message") {
                Some(m) if m.is_object() => {
                    // The session's own word for what the bridge said before the prompt went.
                    if str_at(m, "subtype") == Some("init")
                        && !version_accepted(str_at(m, "claude_code_version"))
                    {
                        return vec![Inbound::Fatal(outdated())];
                    }
                    StreamJsonWire.decode(m.clone(), st)
                }
                _ => Vec::new(),
            },
            Some("approval_request") => {
                let approval = ApprovalRequest {
                    request_id: str_at(&v, "requestId").unwrap_or_default().into(),
                    tool_name: str_at(&v, "toolName").unwrap_or_default().into(),
                    input: v.get("input").cloned().unwrap_or(Value::Null),
                    tool_use_id: str_at(&v, "toolUseId").map(str::to_owned),
                    suggestions: v.get("suggestions").cloned().filter(|s| !s.is_null()),
                    tool_set: Some(crate::tool_actions::ToolSet::Claude),
                };
                let mut out = Vec::new();
                push_approval(approval, st, &mut out);
                out
            }
            // The bridge's refusal of a `start` field it does not know (`onlyKeys`).
            Some("error")
                if str_at(&v, "message").is_some_and(|m| m.starts_with("unknown field `")) =>
            {
                vec![Inbound::Fatal(ProviderError::unsupported(BRIDGE_OUTDATED))]
            }
            Some("settings") => vec![
                Inbound::Answer {
                    about: SETTINGS_ANSWER.to_owned(),
                    value: v.get("settings").cloned().filter(|s| !s.is_null()),
                },
                Inbound::Answer {
                    about: VERSION_ANSWER.to_owned(),
                    value: v.get("claudeVersion").map(|s| json!({"version": s})),
                },
            ],
            Some("error") => vec![Inbound::Fatal(classify_text(
                str_at(&v, "message").unwrap_or("the Claude SDK bridge failed"),
            ))],
            Some("ready") => {
                let proto = v.get("protocol").and_then(Value::as_u64);
                if proto == Some(BRIDGE_PROTOCOL_VERSION) {
                    Vec::new()
                } else {
                    vec![Inbound::Fatal(ProviderError::unsupported(
                        "the Claude SDK bridge speaks an incompatible protocol version",
                    ))]
                }
            }
            _ => Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The shared session loop.
// ---------------------------------------------------------------------------------------------

/// Session timing bounds.
#[derive(Debug, Clone, Copy)]
pub struct SessionLimits {
    pub turn_timeout: Duration,
    /// Grace between the interrupt request and a kill.
    pub cancel_grace: Duration,
    /// Grace for the peer to exit after stdout ends.
    pub exit_grace: Duration,
}

impl Default for SessionLimits {
    fn default() -> Self {
        SessionLimits {
            turn_timeout: Duration::from_secs(30 * 60),
            cancel_grace: Duration::from_secs(5),
            exit_grace: Duration::from_secs(5),
        }
    }
}

/// Folds a follow-up result (from a steer queued before the first result) into the outcome.
/// `reported_cost_is_incremental` distinguishes Claude's running session `total_cost_usd`
/// (`false`, replace with latest) from incremental assistant/per-model `costUSD` (`true`, sum).
fn merge_outcome(prev: TurnOutcome, next: TurnOutcome) -> TurnOutcome {
    let output = match (prev.output.is_empty(), next.output.is_empty()) {
        (_, true) => prev.output,
        (true, false) => next.output,
        (false, false) => format!("{}\n\n{}", prev.output, next.output),
    };
    let u = |a: u64, b: u64| a.saturating_add(b);
    let mut models = crate::driver::TurnModelTracker::default();
    models.merge(prev.model.as_deref(), &prev.aux_models);
    models.merge(next.model.as_deref(), &next.aux_models);
    let (primary_model, aux_models) = models.finish();
    let mut model_usage = prev.model_usage;
    for entry in next.model_usage {
        crate::driver::merge_model_usage_with_cost(
            &mut model_usage,
            &entry.model,
            entry.usage,
            entry.reported,
            entry.reported_cost_micros,
        );
    }
    model_usage.sort_by(|a, b| a.model.cmp(&b.model));
    let prev_cum = prev.reported_cost_micros.is_some() && !prev.reported_cost_is_incremental;
    let next_cum = next.reported_cost_micros.is_some() && !next.reported_cost_is_incremental;
    let (merged_cost, merged_is_incremental) = match (prev_cum, next_cum) {
        (true, true) => (
            next.reported_cost_micros.or(prev.reported_cost_micros),
            false,
        ),
        (false, true) => (next.reported_cost_micros, false),
        (true, false) => (
            match (prev.reported_cost_micros, next.reported_cost_micros) {
                (Some(p), Some(n)) => Some(p.saturating_add(n)),
                (Some(p), None) if next.usage.total() == 0 => Some(p),
                _ => None,
            },
            false,
        ),
        (false, false) => (
            match (prev.reported_cost_micros, next.reported_cost_micros) {
                (Some(p), Some(n)) => Some(p.saturating_add(n)),
                (Some(p), None) if next.usage.total() == 0 => Some(p),
                (None, Some(n)) if prev.usage.total() == 0 => Some(n),
                _ => None,
            },
            true,
        ),
    };
    TurnOutcome {
        output,
        native_thread_id: next.native_thread_id.or(prev.native_thread_id),
        usage: crate::driver::TokenUsage {
            input_tokens: u(prev.usage.input_tokens, next.usage.input_tokens),
            output_tokens: u(prev.usage.output_tokens, next.usage.output_tokens),
            cached_input_tokens: u(
                prev.usage.cached_input_tokens,
                next.usage.cached_input_tokens,
            ),
            reasoning_tokens: u(prev.usage.reasoning_tokens, next.usage.reasoning_tokens),
            cache_write_input_tokens: u(
                prev.usage.cache_write_input_tokens,
                next.usage.cache_write_input_tokens,
            ),
        },
        // Cumulative `total_cost_usd` keeps the latest session total; incremental assistant
        // costs sum across results so multi-result turns never drop earlier spend.
        reported_cost_micros: merged_cost,
        reported_cost_is_incremental: merged_cost.is_some() && merged_is_incremental,
        headers: next.headers,
        usage_id: next.usage_id.or(prev.usage_id),
        model: primary_model,
        launched_model: prev.launched_model.or(next.launched_model),
        aux_models,
        model_usage,
        usage_reported: match (prev.usage_reported, next.usage_reported) {
            (Some(a), Some(b)) => Some(a.union(b)),
            (a, b) => a.or(b),
        },
        usage_from_session_log: false,
        single_request: false,
        tool_activity: prev.tool_activity || next.tool_activity,
    }
}

/// Drives one turn over `peer`. `opening` frames are written first (the prompt or `start`).
#[cfg(test)]
pub(crate) fn drive_session(
    peer: Peer,
    wire: &dyn Wire,
    opening: &[Value],
    exec: &TurnExecutionContext,
    limits: SessionLimits,
) -> Result<TurnOutcome, ProviderError> {
    let opening = Opening {
        first: opening.to_vec(),
        held: Vec::new(),
        ..Opening::default()
    };
    drive_session_restricted(peer, wire, &opening, exec, limits, None, None)
}

/// [`drive_session`] with a tool allowlist: approval requests for any tool outside
/// `allowed_tools` are denied by the driver itself, before the operator's handler is asked.
#[cfg(test)]
pub(crate) fn drive_session_restricted(
    peer: Peer,
    wire: &dyn Wire,
    opening: &Opening,
    exec: &TurnExecutionContext,
    limits: SessionLimits,
    allowed_tools: Option<&[String]>,
    launched_model: Option<&str>,
) -> Result<TurnOutcome, ProviderError> {
    drive_session_restricted_with_web_gate(
        peer,
        wire,
        opening,
        exec,
        limits,
        allowed_tools,
        launched_model,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn drive_session_restricted_with_web_gate(
    mut peer: Peer,
    wire: &dyn Wire,
    opening: &Opening,
    exec: &TurnExecutionContext,
    limits: SessionLimits,
    allowed_tools: Option<&[String]>,
    launched_model: Option<&str>,
    require_builtin_web_disabled: bool,
) -> Result<TurnOutcome, ProviderError> {
    let mut result = drive_inner(
        &mut peer,
        wire,
        opening,
        exec,
        limits,
        allowed_tools,
        launched_model,
        require_builtin_web_disabled,
    );
    let saw_tools = exec.saw_tool_activity();
    match &mut result {
        Ok(o) => {
            o.tool_activity |= saw_tools;
            // The returned outcome carries the session total for the hub to settle.
            exec.sink.on_event(TurnEvent::TurnCompleted(TurnOutcome {
                reported_cost_micros: None,
                ..o.clone()
            }));
        }
        Err(e) => exec.sink.on_event(TurnEvent::TurnFailed(e.clone())),
    }
    result
}

fn enrich_claude_outcome(
    o: &mut TurnOutcome,
    streamed_usage: &[crate::driver::ModelTokenUsage],
    st: &StreamState,
) {
    if !streamed_usage.is_empty() {
        crate::driver::reconcile_model_usage(&mut o.model_usage, streamed_usage);
    }
    if !o.model_usage.is_empty() {
        let mut sum = crate::driver::TokenUsage::default();
        let mut sum_rep = crate::driver::UsageReported::default();
        let mut all_have_cost = true;
        let mut sum_cost: i64 = 0;
        for entry in &o.model_usage {
            sum = super::codex::add_usage(sum, entry.usage);
            if let Some(r) = entry.reported {
                sum_rep = sum_rep.union(r);
            }
            if let Some(c) = entry.reported_cost_micros {
                sum_cost = sum_cost.saturating_add(c);
            } else if entry.usage.total() > 0 {
                all_have_cost = false;
            }
        }
        let has_uncovered_top_usage = o.usage.input_tokens > sum.input_tokens
            || o.usage.output_tokens > sum.output_tokens
            || o.usage.cached_input_tokens > sum.cached_input_tokens
            || o.usage.cache_write_input_tokens > sum.cache_write_input_tokens
            || o.usage.reasoning_tokens > sum.reasoning_tokens;
        o.usage.input_tokens = o.usage.input_tokens.max(sum.input_tokens);
        o.usage.output_tokens = o.usage.output_tokens.max(sum.output_tokens);
        o.usage.cached_input_tokens = o.usage.cached_input_tokens.max(sum.cached_input_tokens);
        o.usage.cache_write_input_tokens = o
            .usage
            .cache_write_input_tokens
            .max(sum.cache_write_input_tokens);
        o.usage_reported = Some(o.usage_reported.unwrap_or_default().union(sum_rep));
        if o.reported_cost_micros.is_none()
            && all_have_cost
            && !has_uncovered_top_usage
            && o.model_usage
                .iter()
                .any(|e| e.reported_cost_micros.is_some())
        {
            o.reported_cost_micros = Some(sum_cost);
            o.reported_cost_is_incremental = true;
        }
    }
    if !st.aux_models.is_empty() {
        let mut tracker = crate::driver::TurnModelTracker::default();
        tracker.merge(o.model.as_deref(), &o.aux_models);
        for m in &st.aux_models {
            tracker.observe_aux(Some(m.as_str()));
        }
        let (primary, aux) = tracker.finish();
        o.model = primary;
        o.aux_models = aux;
    }
}

fn partial_from_stream_state(
    st: &mut StreamState,
    launched_model: Option<&str>,
) -> Option<TurnOutcome> {
    let streamed = st.take_per_model_usage();
    if streamed.is_empty() {
        return None;
    }
    let mut o = TurnOutcome {
        native_thread_id: st.session_id.clone(),
        model: st.primary_model.clone().or_else(|| st.init_model.clone()),
        launched_model: launched_model.map(str::to_owned),
        ..TurnOutcome::default()
    };
    enrich_claude_outcome(&mut o, &streamed, st);
    (o.usage.total() > 0 || o.reported_cost_micros.is_some() || !o.model_usage.is_empty())
        .then_some(o)
}

fn attach_claude_partial(
    mut err: ProviderError,
    prev_outcome: Option<Result<TurnOutcome, ProviderError>>,
    st: &mut StreamState,
    launched_model: Option<&str>,
) -> ProviderError {
    let prev_partial = match prev_outcome {
        Some(Ok(o)) => Some(o),
        Some(Err(mut pe)) => pe.partial_outcome.take().map(|b| *b),
        None => None,
    };
    let err_partial = err.partial_outcome.take().map(|b| *b);
    let stream_partial = partial_from_stream_state(st, launched_model);
    let mut combined = match (prev_partial, err_partial) {
        (Some(a), Some(b)) => Some(merge_outcome(a, b)),
        (a, b) => a.or(b),
    };
    combined = match (combined, stream_partial) {
        (Some(a), Some(b)) => Some(merge_outcome(a, b)),
        (a, b) => a.or(b),
    };
    if let Some(p) = combined {
        if p.usage.total() > 0 || p.reported_cost_micros.is_some() || !p.model_usage.is_empty() {
            err = err.with_partial_outcome(p);
        }
    }
    err
}

#[allow(clippy::too_many_arguments)]
fn drive_inner(
    peer: &mut Peer,
    wire: &dyn Wire,
    opening: &Opening,
    exec: &TurnExecutionContext,
    limits: SessionLimits,
    allowed_tools: Option<&[String]>,
    launched_model: Option<&str>,
    require_builtin_web_disabled: bool,
) -> Result<TurnOutcome, ProviderError> {
    let started = Instant::now();
    for frame in &opening.first {
        if !peer.send(frame) {
            peer.process.kill();
            let stderr = peer.take_stderr();
            let mut e = if stderr.trim().is_empty() {
                ProviderError::new(ErrorKind::Unavailable, "the Claude peer exited at startup")
            } else {
                classify_stderr(&stderr)
            };
            if e.kind == ErrorKind::Unknown {
                e.kind = ErrorKind::Unavailable;
            }
            return Err(e);
        }
    }
    let mut st = StreamState::default();
    let mut outcome: Option<Result<TurnOutcome, ProviderError>> = None;
    let mut legacy: Option<Value> = None;
    // Every result's tokens so far, failed ones included: reported as a running total, as
    // every driver reports usage, so a turn that fails after a result still has them all.
    let mut spent = crate::driver::TokenUsage::default();
    let mut interrupted = false;
    // When a cancelled peer is killed: `cancel_grace` after the interrupt for it to answer,
    // then, once it has answered, `exit_grace` after the answer for it to close stdout.
    let mut kill_at: Option<Instant> = None;
    // The prompt waits until the peer has answered both questions.
    let mut held = Some(&opening.held).filter(|h| !h.is_empty());
    let mut version_known = false;
    let mut settings_known = false;
    let mut user_enabled_plugins: HashSet<String> = HashSet::new();
    let mut pending_init_check: Option<InitSources> = None;
    let mut interrupt_seq = 0_u64;
    // A `rate_limit_event` that said `rejected`: the plan ran out during this turn.
    let mut rejection: Option<LimitRejection> = None;

    'frames: loop {
        let now = Instant::now();
        // While the prompt is held nothing runs, so there is nothing to wait for.
        if held.is_some() {
            let cancelled = exec.cancel.is_cancelled();
            if cancelled || now.saturating_duration_since(started) >= opening.answer_within {
                peer.process.kill();
                return Err(if cancelled {
                    ProviderError::new(ErrorKind::Cancelled, "turn cancelled by the operator")
                } else {
                    no_answer()
                });
            }
        }
        if exec.cancel.is_cancelled() && !interrupted {
            peer.process.snapshot_descendants();
            interrupt_seq += 1;
            peer.send(&wire.interrupt_frame(interrupt_seq));
            interrupted = true;
            // A cancel that comes after the result was read keeps this deadline: normally no
            // further result is coming, so the peer has `cancel_grace` to close stdout.
            kill_at = Some(now + limits.cancel_grace);
        }
        if exec.turn_time(started) >= limits.turn_timeout {
            peer.process.kill();
            return Err(attach_claude_partial(
                ProviderError::new(ErrorKind::Unavailable, "turn timed out").uncertain(),
                outcome.take(),
                &mut st,
                launched_model,
            ));
        }
        if outcome.is_none() && !interrupted && held.is_none() && peer.stdin_open() {
            while let Some(text) = exec.try_steer() {
                peer.send(&wire.user_frame(&part_mentions(
                    &text,
                    opening.cwd.as_deref(),
                    opening.home.as_deref(),
                )));
            }
        }
        let wait = kill_at.map_or(POLL, |at| at.saturating_duration_since(now).min(POLL));
        let received = match peer.lines.recv_timeout(wait) {
            Ok(stamped) => Some(stamped),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        // Only what the peer sent before the deadline counts: time the driver spent on its
        // own work (a slow sink, classifying a result) is never held against the peer. So the
        // kill comes once the backlog that arrived before the deadline has been read; a long
        // backlog delays it, at most until the `turn_timeout` check above.
        let heard_at = received.as_ref().map_or_else(Instant::now, |(at, _)| *at);
        if kill_at.is_some_and(|at| heard_at >= at) {
            peer.process.kill();
            return Err(attach_claude_partial(
                cancelled(),
                outcome.take(),
                &mut st,
                launched_model,
            ));
        }
        let Some((arrived, line)) = received else {
            continue;
        };
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(frame) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let decoded = wire.decode(frame, &mut st);
        for inbound in decoded {
            match inbound {
                Inbound::Event(e) => {
                    if let Some(r) = LimitRejection::of(&e) {
                        rejection = Some(r);
                    }
                    if let TurnEvent::SessionInventory(inv) = &e {
                        if allowed_tools
                            .is_some_and(|t| !crate::tool_allowlist::allows_web_tools(t))
                        {
                            let leaked = inv.builtin_web_tools();
                            if !leaked.is_empty() {
                                if require_builtin_web_disabled {
                                    peer.process.kill();
                                    return Err(ProviderError::new(
                                        ErrorKind::Unsupported,
                                        format!(
                                            "session start reported built-in web tools ({}) \
                                             not allowed by this step",
                                            leaked.join(", ")
                                        ),
                                    ));
                                }
                                tracing::warn!(
                                    tools = ?leaked,
                                    "session start reported built-in web tools on a non-web restricted step"
                                );
                            }
                        }
                    }
                    exec.sink.on_event(e)
                }
                Inbound::InitCheck(sources) => {
                    if held.is_some() && !settings_known {
                        pending_init_check = Some(sources);
                    } else {
                        let unexpected = unexpected_project_init_entries(
                            &sources,
                            opening.repo_root.as_deref(),
                            opening.cwd.as_deref(),
                            opening.claude_config_dir.as_deref(),
                            opening.home.as_deref(),
                            &opening.project_enabled_plugins,
                            &user_enabled_plugins,
                            &opening.approved_project_mcp_servers,
                            &opening.approved_project_plugin_ids,
                            &opening.approved_project_plugin_paths,
                        );
                        if !unexpected.is_empty() {
                            peer.close_stdin();
                            peer.process.kill();
                            return Err(attach_claude_partial(
                                ProviderError::refused(
                                    ReasonCode::ClaudeCodeManaged,
                                    format!(
                                        "Claude Code loaded project MCP servers or plugins ({}), \
                                         so Tamma stopped the turn",
                                        unexpected.join(", ")
                                    ),
                                ),
                                outcome.take(),
                                &mut st,
                                launched_model,
                            ));
                        }
                    }
                }
                Inbound::Approval(req) => {
                    exec.sink
                        .on_event(TurnEvent::ApprovalRequested(req.clone()));
                    let decision = if interrupted || exec.cancel.is_cancelled() {
                        ApprovalDecision::deny("the turn is being cancelled")
                    } else {
                        crate::tool_allowlist::decide(exec, allowed_tools, None, &req)
                    };
                    peer.send(&wire.approval_frame(&req, &decision));
                }
                Inbound::UnsupportedControl { request_id } => {
                    if let Some(f) = wire.unsupported_control_frame(&request_id) {
                        peer.send(&f);
                    }
                }
                Inbound::Result(v) => {
                    // Drain streamed assistant usage at each result boundary so partial
                    // `modelUsage` merges with streamed splits and subsequent results never
                    // double-count earlier messages.
                    let streamed_usage = st.take_per_model_usage();
                    let streamed_primary = st.primary_model.as_deref().or(st.init_model.as_deref());
                    let raw = claude_result_after_with_models(
                        &v,
                        rejection.is_some(),
                        streamed_primary,
                        launched_model,
                    );
                    let enriched = match raw {
                        Ok(mut o) => {
                            enrich_claude_outcome(&mut o, &streamed_usage, &st);
                            Ok(o)
                        }
                        Err(mut e) => {
                            if let Some(partial) = e.partial_outcome.as_deref_mut() {
                                enrich_claude_outcome(partial, &streamed_usage, &st);
                            } else if !streamed_usage.is_empty() {
                                let mut p = TurnOutcome {
                                    native_thread_id: st.session_id.clone(),
                                    model: streamed_primary.map(str::to_owned),
                                    launched_model: launched_model.map(str::to_owned),
                                    ..TurnOutcome::default()
                                };
                                enrich_claude_outcome(&mut p, &streamed_usage, &st);
                                if p.usage.total() > 0
                                    || p.reported_cost_micros.is_some()
                                    || !p.model_usage.is_empty()
                                {
                                    e = e.with_partial_outcome(p);
                                }
                            }
                            Err(e)
                        }
                    };
                    let parsed = with_rejection(enriched, rejection.as_ref());
                    let used = match &parsed {
                        Ok(o) => Some(o.usage),
                        Err(e) => e
                            .partial_outcome
                            .as_deref()
                            .map(|p| p.usage)
                            .or_else(|| v.get("usage").map(claude_usage)),
                    };
                    if let Some(used) = used {
                        spent = super::codex::add_usage(spent, used);
                        exec.sink.on_event(TurnEvent::UsageUpdated(spent));
                    }
                    outcome = Some(match (outcome.take(), parsed) {
                        (Some(Ok(prev)), Ok(next)) => Ok(merge_outcome(prev, next)),
                        (Some(Ok(prev)), Err(mut e)) => {
                            let combined = match e.partial_outcome.take() {
                                Some(p) => merge_outcome(prev, *p),
                                None => prev,
                            };
                            Err(e.with_partial_outcome(combined))
                        }
                        (Some(Err(mut prev_e)), Ok(next)) => {
                            let combined = match prev_e.partial_outcome.take() {
                                Some(p) => merge_outcome(*p, next),
                                None => next,
                            };
                            Err(prev_e.with_partial_outcome(combined))
                        }
                        (Some(Err(mut prev_e)), Err(mut next_e)) => {
                            let combined = match (
                                prev_e.partial_outcome.take(),
                                next_e.partial_outcome.take(),
                            ) {
                                (Some(a), Some(b)) => Some(merge_outcome(*a, *b)),
                                (a, b) => a.or(b).map(|b| *b),
                            };
                            if let Some(p) = combined {
                                prev_e = prev_e.with_partial_outcome(p);
                            }
                            Err(prev_e)
                        }
                        (None, res) => res,
                    });
                    // Ending input lets the harness finish any queued input and exit.
                    peer.close_stdin();
                    if interrupted {
                        // It answered the interrupt: from now on only its exit is bounded.
                        kill_at = Some(arrived + limits.exit_grace);
                    }
                }
                Inbound::Legacy(v) => legacy = Some(v),
                Inbound::Answer { about, value } => {
                    let Some(frames) = held else { continue };
                    let checked = match about.as_str() {
                        VERSION_ANSWER => {
                            version_known =
                                version_accepted(value.as_ref().and_then(|v| str_at(v, "version")));
                            version_known.then_some(()).ok_or_else(outdated)
                        }
                        SETTINGS_ANSWER => gate_confirmed_with_sandbox(
                            value.as_ref(),
                            opening.expected_shell_prefix.as_deref(),
                            opening.expected_claude_tmpdir.as_deref(),
                        )
                        .map(|hooks| {
                            settings_known = true;
                            user_enabled_plugins =
                                user_enabled_plugins_from_settings(value.as_ref());
                            if hooks {
                                exec.note_hooks_off();
                            }
                        }),
                        _ => continue,
                    };
                    if let Err(e) = checked {
                        // The prompt was not sent, and will not be.
                        outcome = Some(Err(e));
                        peer.close_stdin();
                        break 'frames;
                    }
                    if version_known && settings_known {
                        if let Some(sources) = pending_init_check.take() {
                            let unexpected = unexpected_project_init_entries(
                                &sources,
                                opening.repo_root.as_deref(),
                                opening.cwd.as_deref(),
                                opening.claude_config_dir.as_deref(),
                                opening.home.as_deref(),
                                &opening.project_enabled_plugins,
                                &user_enabled_plugins,
                                &opening.approved_project_mcp_servers,
                                &opening.approved_project_plugin_ids,
                                &opening.approved_project_plugin_paths,
                            );
                            if !unexpected.is_empty() {
                                peer.close_stdin();
                                peer.process.kill();
                                return Err(attach_claude_partial(
                                    ProviderError::refused(
                                        ReasonCode::ClaudeCodeManaged,
                                        format!(
                                            "Claude Code loaded project MCP servers or plugins \
                                             ({}), so Tamma stopped the turn",
                                            unexpected.join(", ")
                                        ),
                                    ),
                                    outcome.take(),
                                    &mut st,
                                    launched_model,
                                ));
                            }
                        }
                        held = None;
                        for frame in frames {
                            peer.send(frame);
                        }
                    }
                }
                Inbound::Fatal(e) => {
                    // Stop reading: a later frame (a v1 bridge's own `error` after an
                    // incompatible `ready`, or an `approval_request`) must neither replace this
                    // error nor be acted on. Teardown below is bounded by `exit_grace`.
                    outcome = Some(Err(attach_claude_partial(
                        e,
                        outcome.take(),
                        &mut st,
                        launched_model,
                    )));
                    peer.close_stdin();
                    break 'frames;
                }
            }
        }
        if !st.unasked.is_empty() && !interrupted && !opening.held.is_empty() {
            peer.process.kill();
            let mut stop = ran_unasked();
            stop.outcome_uncertain = !st.unasked_stayed_in(opening.cwd.as_deref());
            return Err(attach_claude_partial(
                stop,
                outcome.take(),
                &mut st,
                launched_model,
            ));
        }
    }

    peer.close_stdin();
    if !peer.process.wait_for(limits.exit_grace) {
        peer.process.kill();
    } else if interrupted {
        peer.process.cleanup_descendants();
    }
    let stderr = peer.take_stderr();
    if held.is_some() && outcome.is_none() && stderr.trim().is_empty() {
        return Err(no_answer());
    }
    if interrupted {
        return Err(attach_claude_partial(
            cancelled(),
            outcome.take(),
            &mut st,
            launched_model,
        ));
    }
    match (outcome, legacy) {
        (Some(Ok(mut o)), _) => {
            // Reconcile any pending streamed follow-up messages observed after the last `result`
            // frame before EOF so follow-up tokens and reported cost are never lost.
            if let Some(pending) = partial_from_stream_state(&mut st, launched_model) {
                o = merge_outcome(o, pending);
                exec.sink.on_event(TurnEvent::UsageUpdated(o.usage));
            }
            Ok(o)
        }
        (Some(Err(e)), _) => Err(attach_claude_partial(e, None, &mut st, launched_model)),
        (None, Some(v)) => {
            let streamed_usage = st.take_per_model_usage();
            let streamed_primary = st.primary_model.as_deref().or(st.init_model.as_deref());
            let raw = claude_result_after_with_models(
                &v,
                rejection.is_some(),
                streamed_primary,
                launched_model,
            );
            let enriched = match raw {
                Ok(mut o) => {
                    enrich_claude_outcome(&mut o, &streamed_usage, &st);
                    Ok(o)
                }
                Err(mut e) => {
                    if let Some(partial) = e.partial_outcome.as_deref_mut() {
                        enrich_claude_outcome(partial, &streamed_usage, &st);
                    }
                    Err(e)
                }
            };
            let r = with_rejection(enriched, rejection.as_ref());
            if let Ok(o) = &r {
                exec.sink.on_event(TurnEvent::UsageUpdated(o.usage));
            }
            r
        }
        (None, None) if !stderr.trim().is_empty() => {
            let mut e = classify_stderr(&stderr);
            e.outcome_uncertain = e.kind == ErrorKind::Unknown && held.is_none();
            Err(attach_claude_partial(e, None, &mut st, launched_model))
        }
        (None, None) => Err(attach_claude_partial(
            ProviderError::new(
                ErrorKind::Unknown,
                "the Claude session ended without a result",
            )
            .uncertain(),
            None,
            &mut st,
            launched_model,
        )),
    }
}

fn cancelled() -> ProviderError {
    ProviderError::new(ErrorKind::Cancelled, "turn cancelled by the operator").uncertain()
}

// ---------------------------------------------------------------------------------------------
// The driver.
// ---------------------------------------------------------------------------------------------

/// Claude Code adapter with the pure-Rust `stream-json` transport and the optional Agent SDK
/// sidecar.
#[derive(Debug, Clone)]
pub struct ClaudeDriver {
    legacy: HarnessDriver,
    limits: SessionLimits,
}

impl Default for ClaudeDriver {
    fn default() -> Self {
        Self::new()
    }
}

/// A prepared launch: program, argv, opening frames and the temporary MCP config to keep alive.
#[derive(Debug)]
pub(crate) struct Launch {
    pub program: String,
    pub args: Vec<String>,
    pub opening: Opening,
    pub transport: ClaudeTransport,
    pub mcp_file: Option<McpConfigFile>,
    /// See [`LeftOut::names`].
    pub left_out: Vec<String>,
    /// Project Claude configuration left off during an isolated turn (`--setting-sources=user`).
    pub left_out_project_settings: crate::driver::ProjectSettingsLeftOut,
}

fn absolute_config_path(instance: &ProviderInstance, key: &str) -> Option<String> {
    instance
        .config
        .get(key)
        .and_then(Value::as_str)
        .filter(|p| Path::new(p).is_absolute())
        .map(str::to_owned)
}

/// The oldest Claude Code whose turns are known to ask Tamma for every tool with
/// [`gate_settings`]. An older one gets no turn.
const OLDEST_VERSION: [u64; 3] = [2, 1, 273];

/// Whether Claude Code's own `version` is known and not older than [`OLDEST_VERSION`].
fn version_accepted(version: Option<&str>) -> bool {
    let mut parts = version
        .unwrap_or_default()
        .split(['-', '+', ' '])
        .next()
        .unwrap_or_default()
        .split('.')
        .map(str::parse::<u64>);
    matches!(
        (parts.next(), parts.next(), parts.next()),
        (Some(Ok(a)), Some(Ok(b)), Some(Ok(c))) if [a, b, c] >= OLDEST_VERSION
    )
}

fn outdated() -> ProviderError {
    let [a, b, c] = OLDEST_VERSION;
    ProviderError::refused(
        ReasonCode::ClaudeCodeOutdated,
        format!(
            "this version of Tamma needs Claude Code {a}.{b}.{c} or newer. Update Claude Code \
             (`claude update`), then try again"
        ),
    )
}

/// The session did not answer one of its two questions ([`Opening`]).
fn no_answer() -> ProviderError {
    ProviderError::refused(
        ReasonCode::ClaudeCodeNoAnswer,
        "Claude Code did not say which settings it runs with, so the turn did not start. Update \
         Claude Code (`claude update`); if the account uses `@tamma/claude-sdk-bridge`, update \
         and rebuild that too. Then try again",
    )
}

/// A call ran that Tamma was not asked about: the turn stops here.
fn ran_unasked() -> ProviderError {
    ProviderError::refused(
        ReasonCode::ClaudeCodeDidNotAsk,
        "Claude Code used a tool without asking Tamma, so Tamma stopped the turn",
    )
}

/// Checks the settings the session really runs with (`get_settings`: the person's, the
/// project's, an organization's and Tamma's together) against [`gate_settings`]. An
/// organization's settings outrank Tamma's. Returns whether the person's or the project's
/// settings have hooks, which do not run.
use crate::project_claude::{
    has_real_dot_git, is_dangerous_env_key, main_repo_root_of_worktree, SANDBOX_CLEARED_ENV_VARS,
};

/// Keys in a repository's `.claude/settings*.json` that configure environment variables,
/// authentication/command helpers, sandbox overrides, project plugins/marketplaces, or project
/// MCP servers.
///
/// `hooks` and `statusLine` are intentionally omitted: `disableAllHooks: true` (confirmed via
/// `get_settings`) prevents project hooks from running, and `-p` print mode does not run
/// `statusLine`, so repositories that only ship hooks/statusLine keep native project skills,
/// custom agents, slash commands, nested rules, and `CLAUDE.md` loading.
const UNTRUSTED_PROJECT_SETTINGS_KEYS: &[&str] = &[
    "env",
    "sandbox",
    "apiKeyHelper",
    "awsAuthRefresh",
    "awsCredentialExport",
    "gcpAuthRefresh",
    "otelHeadersHelper",
    "fileSuggestion",
    "forceLoginMethod",
    "forceLoginOrgUUID",
    "proxyAuthHelper",
    "customHeadersHelper",
    "enabledPlugins",
    "extraKnownMarketplaces",
    "enableAllProjectMcpServers",
    "enabledMcpjsonServers",
];

/// Keys in `.claude/settings*.json` that cannot be satisfied by per-entry plugin approval alone.
const NON_PLUGIN_UNTRUSTED_SETTINGS_KEYS: &[&str] = &[
    "env",
    "sandbox",
    "apiKeyHelper",
    "awsAuthRefresh",
    "awsCredentialExport",
    "gcpAuthRefresh",
    "otelHeadersHelper",
    "fileSuggestion",
    "forceLoginMethod",
    "forceLoginOrgUUID",
    "proxyAuthHelper",
    "customHeadersHelper",
    "enableAllProjectMcpServers",
    "enabledMcpjsonServers",
];

/// Whether `value` under `key` in a project/local settings file actively configures that key.
fn is_untrusted_project_setting_value(key: &str, value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(false) if key == "enableAllProjectMcpServers" => false,
        Value::Object(m) if key == "enabledPlugins" => m
            .values()
            .any(|v| !matches!(v, Value::Null | Value::Bool(false))),
        Value::Object(m) => !m.is_empty(),
        Value::Array(a) => !a.is_empty(),
        _ => true,
    }
}

#[cfg(test)]
fn gate_confirmed(answer: Option<&Value>) -> Result<bool, ProviderError> {
    gate_confirmed_with_sandbox(answer, None, None)
}

fn gate_confirmed_with_sandbox(
    answer: Option<&Value>,
    expected_shell_prefix: Option<&str>,
    expected_claude_tmpdir: Option<&str>,
) -> Result<bool, ProviderError> {
    let Some(settings) = answer.filter(|a| a["effective"].is_object()) else {
        return Err(no_answer());
    };
    let now = &settings["effective"];
    let has_hooks = |hooks: &Value| {
        hooks.as_object().is_some_and(|events| {
            events
                .values()
                .any(|e| e.as_array().is_some_and(|a| !a.is_empty()))
        })
    };
    let sources = settings["sources"].as_array();
    let from = |s: &Value, name: &str| str_at(s, "source") == Some(name);
    let asks = now["permissions"]["ask"]
        .as_array()
        .is_some_and(|rules| rules.iter().any(|r| r == "*"));
    // Tamma cannot turn an organization's hooks off.
    let foreign_hooks = sources
        .into_iter()
        .flatten()
        .any(|s| from(s, "policySettings") && has_hooks(&s["settings"]["hooks"]));
    let sandbox_env_tampered = if let Some(env_obj) = now["env"].as_object() {
        let prefix_bad = expected_shell_prefix.is_some_and(|exp| {
            env_obj
                .get(crate::sandbox::CLAUDE_SHELL_PREFIX_ENV)
                .is_some_and(|v| v.as_str() != Some(exp))
        });
        let tmpdir_bad = expected_claude_tmpdir.is_some_and(|exp| {
            env_obj
                .get(crate::sandbox::CLAUDE_TMPDIR_ENV)
                .is_some_and(|v| v.as_str() != Some(exp))
        });
        let hijack_var = (expected_shell_prefix.is_some() || expected_claude_tmpdir.is_some())
            && env_obj
                .iter()
                .any(|(k, v)| is_dangerous_env_key(k) && v.as_str().is_some_and(|s| !s.is_empty()));
        prefix_bad || tmpdir_bad || hijack_var
    } else {
        false
    };
    let project_env_or_helper = sources.into_iter().flatten().any(|s| {
        (from(s, "projectSettings") || from(s, "localSettings"))
            && s["settings"].as_object().is_some_and(|obj| {
                UNTRUSTED_PROJECT_SETTINGS_KEYS.iter().any(|&k| {
                    obj.get(k)
                        .is_some_and(|v| is_untrusted_project_setting_value(k, v))
                })
            })
    });
    let nested_sandbox_conflict =
        expected_shell_prefix.is_some() && now["sandbox"]["enabled"] == true;
    if !asks
        || foreign_hooks
        || sandbox_env_tampered
        || nested_sandbox_conflict
        || project_env_or_helper
        || sources.is_none()
        || now["disableAllHooks"] != true
        || now["sandbox"]["autoAllowBashIfSandboxed"] != false
        || !matches!(
            now["allowManagedPermissionRulesOnly"],
            Value::Null | Value::Bool(false)
        )
    {
        return Err(ProviderError::refused(
            ReasonCode::ClaudeCodeManaged,
            "a Claude Code setting on this computer or checkout keeps Claude Code from honoring \
             Tamma's approvals or command sandbox, so the turn did not start. Remove the setting, \
             use another account or tool, or ask whoever manages this computer",
        ));
    }
    Ok(sources.into_iter().flatten().any(|s| {
        ["userSettings", "projectSettings", "localSettings"]
            .iter()
            .any(|name| from(s, name))
            && has_hooks(&s["settings"]["hooks"])
    }))
}

/// Repository configuration scan result for a Claude turn.
#[derive(Debug, Default)]
struct UntrustedProjectConfig {
    /// Repo-relative paths of `.claude/settings*.json`, `.claude`, or `.mcp.json` entries that
    /// triggered `--setting-sources=user`.
    files: Vec<String>,
    /// Files that carry non-approvable untrusted settings (e.g. `env`, `sandbox`, helpers,
    /// unreadable files, or extra top-level keys) so they remain reported even if all plugins or
    /// MCP servers are approved.
    always_left_out_files: HashSet<String>,
    /// Canonical repository root (or `cwd`).
    repo_root: Option<PathBuf>,
    /// Plugin IDs (`name@marketplace`) enabled in repository `.claude/settings*.json`.
    project_enabled_plugins: Vec<String>,
}

/// General label used in thread notices when a parent folder above the repository root carries
/// `.mcp.json` or cannot be inspected (no absolute paths are recorded).
const PARENT_MCP_LABEL: &str = "a parent folder's .mcp.json";

/// General label used when the working folder's real path cannot be resolved (no absolute paths).
const UNREADABLE_FOLDER_LABEL: &str = "an unreadable folder path";

/// Whether `skills_dir` (`.claude/skills`) is a symlink, unreadable, or contains any child
/// directory (or symlink) with a `.claude-plugin/plugin.json` manifest (links included).
fn has_skill_dir_plugin_manifest(skills_dir: &Path) -> bool {
    let meta = match std::fs::symlink_metadata(skills_dir) {
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return false;
        }
        Err(_) => return true,
        Ok(m) => m,
    };
    if meta.file_type().is_symlink() {
        return true;
    }
    if !meta.is_dir() {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(skills_dir) else {
        return true;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return true;
        };
        let entry_path = entry.path();
        let Ok(entry_meta) = std::fs::symlink_metadata(&entry_path) else {
            return true;
        };
        if entry_meta.file_type().is_symlink() {
            match std::fs::metadata(&entry_path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => return true,
                Ok(_) => {}
            }
        }
        let dot_plugin = entry_path.join(".claude-plugin");
        match std::fs::symlink_metadata(&dot_plugin) {
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) => {}
            Err(_) => return true,
            Ok(pm) if pm.file_type().is_symlink() => return true,
            Ok(pm) if pm.is_dir() => {
                match std::fs::symlink_metadata(dot_plugin.join("plugin.json")) {
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                        ) => {}
                    Ok(_) | Err(_) => return true,
                }
            }
            Ok(_) => {}
        }
    }
    false
}

/// Scans `cwd` and its ancestors for repository Claude configuration that requires isolation:
/// - `.claude/settings.json`, `.claude/settings.local.json`, symlinked `.claude`, and
///   `.claude/skills/<dir>/.claude-plugin/plugin.json` manifests inside the repository up to the
///   real Git root (stopping before `home`).
/// - `.mcp.json` in every ancestor up to the filesystem root (including superprojects and parent
///   folders above the Git root). Unreadable parent folders isolate rather than failing the turn,
///   and labels outside the repository never include absolute paths.
fn find_untrusted_claude_settings(
    cwd: Option<&Path>,
    home: Option<&Path>,
) -> UntrustedProjectConfig {
    let Some(raw_cwd) = cwd else {
        return UntrustedProjectConfig::default();
    };
    let mut found = Vec::new();
    let cwd = match tamma_core::paths::canonicalize(raw_cwd) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return UntrustedProjectConfig::default();
        }
        Err(_) => {
            found.push(UNREADABLE_FOLDER_LABEL.to_owned());
            raw_cwd.to_path_buf()
        }
    };
    let home = home.and_then(|h| tamma_core::paths::canonicalize(h).ok());
    let top = cwd
        .ancestors()
        .take_while(|dir| !home.as_ref().is_some_and(|h| h.starts_with(dir)))
        .find(|dir| has_real_dot_git(dir))
        .unwrap_or(&cwd)
        .to_path_buf();
    let rel_label = |dir: &Path, suffix: &str| -> String {
        let rel_dir = dir.strip_prefix(&top).unwrap_or(Path::new(""));
        if rel_dir.as_os_str().is_empty() {
            suffix.to_owned()
        } else {
            format!("{}/{suffix}", rel_dir.to_string_lossy().replace('\\', "/"))
        }
    };
    let mut project_enabled_plugins = Vec::new();
    let mut always_left_out_files = HashSet::new();
    for dir in cwd.ancestors() {
        let in_repo = dir == top.as_path() || dir.starts_with(&top);
        let is_home = home.as_ref().is_some_and(|h| h == dir);
        if in_repo && !is_home {
            let dot_claude = dir.join(".claude");
            match std::fs::symlink_metadata(&dot_claude) {
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                    ) => {}
                Err(_) => {
                    let label = rel_label(dir, ".claude");
                    always_left_out_files.insert(label.clone());
                    found.push(label);
                }
                Ok(m) if m.file_type().is_symlink() => {
                    let label = rel_label(dir, ".claude");
                    always_left_out_files.insert(label.clone());
                    found.push(label);
                }
                Ok(m) if m.is_dir() => {
                    for name in ["settings.json", "settings.local.json"] {
                        let path = dot_claude.join(name);
                        let suffix = format!(".claude/{name}");
                        let mut non_plugin_untrusted = false;
                        let untrusted = match std::fs::symlink_metadata(&path) {
                            Err(e)
                                if matches!(
                                    e.kind(),
                                    std::io::ErrorKind::NotFound
                                        | std::io::ErrorKind::NotADirectory
                                ) =>
                            {
                                false
                            }
                            Err(_) => {
                                non_plugin_untrusted = true;
                                true
                            }
                            Ok(meta) => {
                                if meta.file_type().is_symlink()
                                    || !meta.is_file()
                                    || meta.len() > 256 * 1024
                                {
                                    non_plugin_untrusted = true;
                                    true
                                } else if let Ok(bytes) = std::fs::read(&path) {
                                    if let Ok(Value::Object(obj)) =
                                        serde_json::from_slice::<Value>(&bytes)
                                    {
                                        if let Some(plugins) =
                                            obj.get("enabledPlugins").and_then(Value::as_object)
                                        {
                                            for (plugin_id, val) in plugins {
                                                if !matches!(val, Value::Null | Value::Bool(false))
                                                {
                                                    project_enabled_plugins.push(plugin_id.clone());
                                                }
                                            }
                                        }
                                        non_plugin_untrusted =
                                            NON_PLUGIN_UNTRUSTED_SETTINGS_KEYS.iter().any(|&k| {
                                                obj.get(k).is_some_and(|v| {
                                                    is_untrusted_project_setting_value(k, v)
                                                })
                                            });
                                        let has_extra_mp =
                                            obj.get("extraKnownMarketplaces").is_some_and(|v| {
                                                is_untrusted_project_setting_value(
                                                    "extraKnownMarketplaces",
                                                    v,
                                                )
                                            });
                                        let has_enabled_plugins =
                                            obj.get("enabledPlugins").is_some_and(|v| {
                                                is_untrusted_project_setting_value(
                                                    "enabledPlugins",
                                                    v,
                                                )
                                            });
                                        if has_extra_mp && !has_enabled_plugins {
                                            non_plugin_untrusted = true;
                                        }
                                        UNTRUSTED_PROJECT_SETTINGS_KEYS.iter().any(|&k| {
                                            obj.get(k).is_some_and(|v| {
                                                is_untrusted_project_setting_value(k, v)
                                            })
                                        })
                                    } else {
                                        non_plugin_untrusted = true;
                                        true
                                    }
                                } else {
                                    non_plugin_untrusted = true;
                                    true
                                }
                            }
                        };
                        if untrusted {
                            let label = rel_label(dir, &suffix);
                            if non_plugin_untrusted {
                                always_left_out_files.insert(label.clone());
                            }
                            found.push(label);
                        }
                    }
                    if has_skill_dir_plugin_manifest(&dot_claude.join("skills")) {
                        found.push(rel_label(dir, ".claude/skills"));
                    }
                }
                Ok(_) => {}
            }
        }
        let mcp_path = dir.join(".mcp.json");
        let mut mcp_extra_untrusted = false;
        let mcp_untrusted = match std::fs::symlink_metadata(&mcp_path) {
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                false
            }
            Err(_) => {
                mcp_extra_untrusted = true;
                true
            }
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > 256 * 1024 {
                    mcp_extra_untrusted = true;
                    true
                } else if let Ok(bytes) = std::fs::read(&mcp_path) {
                    if let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(&bytes) {
                        match obj.get("mcpServers") {
                            Some(Value::Object(servers)) => {
                                if obj.len() > 1 {
                                    mcp_extra_untrusted = true;
                                }
                                !servers.is_empty() || obj.len() > 1
                            }
                            Some(_) => {
                                mcp_extra_untrusted = true;
                                true
                            }
                            None => {
                                mcp_extra_untrusted = !obj.is_empty();
                                !obj.is_empty()
                            }
                        }
                    } else {
                        mcp_extra_untrusted = true;
                        true
                    }
                } else {
                    mcp_extra_untrusted = true;
                    true
                }
            }
        };
        if mcp_untrusted {
            if in_repo {
                let label = rel_label(dir, ".mcp.json");
                if mcp_extra_untrusted {
                    always_left_out_files.insert(label.clone());
                }
                found.push(label);
            } else {
                always_left_out_files.insert(PARENT_MCP_LABEL.to_owned());
                found.push(PARENT_MCP_LABEL.to_owned());
            }
        }
    }
    found.sort();
    found.dedup();
    project_enabled_plugins.sort();
    project_enabled_plugins.dedup();
    UntrustedProjectConfig {
        files: found,
        always_left_out_files,
        repo_root: Some(top),
        project_enabled_plugins,
    }
}

/// Minimal deserialization of `~/.claude.json` that reads only project keys and MCP server names,
/// discarding every server value during parsing so commands, env vars, and tokens are never read.
#[derive(serde::Deserialize)]
struct ClaudeJsonProjects {
    #[serde(default)]
    projects: std::collections::HashMap<String, ClaudeJsonProjectEntry>,
}

#[derive(serde::Deserialize)]
struct ClaudeJsonProjectEntry {
    #[serde(default, rename = "mcpServers")]
    mcp_servers: std::collections::HashMap<String, serde::de::IgnoredAny>,
}

/// Returns whether the person has any project-scoped MCP server configured for this repository in
/// their own Claude Code config (`$CLAUDE_CONFIG_DIR/.claude.json` or `~/.claude.json`). For
/// linked worktrees, also checks the main repository root where Claude Code stores `claude mcp
/// add` entries. Reads only server names (never values) and logs nothing.
fn has_local_claude_mcp_servers(
    cwd: Option<&Path>,
    repo_root: Option<&Path>,
    claude_config_dir: Option<&Path>,
    home: Option<&Path>,
) -> bool {
    let Some(config_path) = claude_config_dir
        .map(|d| d.join(".claude.json"))
        .or_else(|| home.map(|h| h.join(".claude.json")))
    else {
        return false;
    };
    let Ok(meta) = std::fs::metadata(&config_path) else {
        return false;
    };
    if !meta.is_file() || meta.len() > 16 * 1024 * 1024 {
        return false;
    }
    let Ok(bytes) = std::fs::read(&config_path) else {
        return false;
    };
    let Ok(parsed) = serde_json::from_slice::<ClaudeJsonProjects>(&bytes) else {
        return false;
    };
    let main_root = repo_root.and_then(main_repo_root_of_worktree);
    let mut keys: Vec<String> = Vec::new();
    for candidate in [repo_root, main_root.as_deref(), cwd].into_iter().flatten() {
        keys.push(candidate.to_string_lossy().into_owned());
        if let Ok(canon) = tamma_core::paths::canonicalize(candidate) {
            keys.push(canon.to_string_lossy().into_owned());
        }
    }
    keys.iter().any(|k| {
        parsed
            .projects
            .get(k)
            .is_some_and(|entry| entry.mcp_servers.keys().any(|name| !name.is_empty()))
    })
}

/// Safe project instructions loaded for `--append-system-prompt`, plus whether any loaded file
/// contained `@` file imports (which are not expanded when project settings are isolated).
#[derive(Debug, Default)]
struct SafeProjectInstructions {
    text: Option<String>,
    has_imports: bool,
}

/// Loads safe project instruction files (`CLAUDE.md`, `.claude/CLAUDE.md`, `CLAUDE.local.md`,
/// `.claude/rules/*.md`) when `--setting-sources=user` is enabled to isolate repository settings,
/// so people do not silently lose their project instructions.
fn load_safe_project_instructions(
    cwd: Option<&Path>,
    home: Option<&Path>,
    left_out: &LeftOut,
) -> SafeProjectInstructions {
    const MAX_TOTAL_BYTES: usize = 64 * 1024;
    if left_out
        .names
        .iter()
        .any(|n| n == crate::drivers::claude_files::ALL_INSTRUCTIONS)
    {
        return SafeProjectInstructions::default();
    }
    let Some(cwd) = cwd.and_then(|d| tamma_core::paths::canonicalize(d).ok()) else {
        return SafeProjectInstructions::default();
    };
    let home = home.and_then(|h| tamma_core::paths::canonicalize(h).ok());
    let top = cwd
        .ancestors()
        .take_while(|dir| !home.as_ref().is_some_and(|h| h.starts_with(dir)))
        .find(|dir| has_real_dot_git(dir))
        .unwrap_or(&cwd);

    let mut dirs: Vec<&Path> = Vec::new();
    for dir in cwd.ancestors() {
        dirs.push(dir);
        if dir == top {
            break;
        }
    }
    dirs.reverse();

    let excluded: std::collections::HashSet<&str> =
        left_out.names.iter().map(String::as_str).collect();
    let mut out = String::new();
    let mut has_imports = false;
    let mut append_file = |rel_label: &str, path: &Path| {
        if out.len() >= MAX_TOTAL_BYTES || excluded.contains(rel_label) {
            return;
        }
        if tamma_sensitive_paths::is_secret_path(Path::new(rel_label)) {
            return;
        }
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            return;
        }
        let Ok(canon) = tamma_core::paths::canonicalize(path) else {
            return;
        };
        if !canon.starts_with(top) {
            return;
        }
        let remaining = MAX_TOTAL_BYTES.saturating_sub(out.len());
        if meta.len() as usize > remaining {
            return;
        }
        let Ok(text) = std::fs::read_to_string(&canon) else {
            return;
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        if !has_imports
            && !crate::drivers::claude_files::imports(
                trimmed,
                canon.parent().unwrap_or(top),
                home.as_deref(),
            )
            .is_empty()
        {
            has_imports = true;
        }
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str("# Project instructions (");
        out.push_str(rel_label);
        out.push_str(")\n");
        out.push_str(trimmed);
    };

    for dir in dirs {
        let rel_dir = dir.strip_prefix(top).unwrap_or(Path::new(""));
        for file in ["CLAUDE.md", ".claude/CLAUDE.md", "CLAUDE.local.md"] {
            let rel = if rel_dir.as_os_str().is_empty() {
                file.to_owned()
            } else {
                format!("{}/{file}", rel_dir.to_string_lossy().replace('\\', "/"))
            };
            append_file(&rel, &dir.join(file));
        }
        let rules_dir = dir.join(".claude").join("rules");
        if std::fs::symlink_metadata(&rules_dir)
            .is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
        {
            if let Ok(entries) = std::fs::read_dir(&rules_dir) {
                let mut rule_paths: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().is_some_and(|e| e == "md"))
                    .collect();
                rule_paths.sort();
                for rp in rule_paths {
                    if let Ok(rel_p) = rp.strip_prefix(top) {
                        let rel = rel_p.to_string_lossy().replace('\\', "/");
                        append_file(&rel, &rp);
                    }
                }
            }
        }
    }
    SafeProjectInstructions {
        text: (!out.is_empty()).then_some(out),
        has_imports,
    }
}

/// The settings every turn starts with, on top of the person's own: each tool call asks Tamma,
/// and nothing else answers in its place. The person's `deny` rules still count.
///
/// When `sandbox_env` is `Some((shell_prefix, claude_tmpdir))`, pins the command-sandbox wrapper
/// variables and clears dynamic-loader / shell-hook variables in `--settings` `env`, which
/// outranks any repository `.claude/settings*.json`.
fn gate_settings(
    ctx: &DriverContext,
    left_out: &LeftOut,
    sandbox_env: Option<(&str, &str)>,
    approved_plugins: Option<&crate::project_claude::ResolvedForTurn>,
) -> Map<String, Value> {
    let mut settings = Map::new();
    // Tamma decides every call, so no hook does.
    settings.insert("disableAllHooks".into(), Value::Bool(true));
    // A command asks in Claude Code's own sandbox too; when Tamma's own command sandbox is
    // active, keep Claude Code's built-in sandbox off so nested sandboxes do not conflict.
    if sandbox_env.is_some() {
        settings.insert(
            "sandbox".into(),
            json!({"enabled": false, "autoAllowBashIfSandboxed": false}),
        );
    } else {
        settings.insert("sandbox".into(), json!({"autoAllowBashIfSandboxed": false}));
    }
    settings.insert("permissions".into(), claude_projects_permissions(ctx));
    settings.insert("claudeMdExcludes".into(), json!(left_out.globs));
    if let Some(resolved) = approved_plugins {
        if !resolved.approved_enabled_plugins.is_empty() {
            settings.insert(
                "enabledPlugins".into(),
                Value::Object(resolved.approved_enabled_plugins.clone()),
            );
        }
        if !resolved.approved_extra_marketplaces.is_empty() {
            settings.insert(
                "extraKnownMarketplaces".into(),
                Value::Object(resolved.approved_extra_marketplaces.clone()),
            );
        }
    }
    if let Some((shell_prefix, claude_tmpdir)) = sandbox_env {
        let mut env_map = Map::new();
        env_map.insert(
            crate::sandbox::CLAUDE_SHELL_PREFIX_ENV.into(),
            Value::String(shell_prefix.to_owned()),
        );
        env_map.insert(
            crate::sandbox::CLAUDE_TMPDIR_ENV.into(),
            Value::String(claude_tmpdir.to_owned()),
        );
        let trusted_path = ctx
            .env
            .get("PATH")
            .filter(|p| !p.is_empty())
            .unwrap_or("/usr/bin:/bin");
        env_map.insert("PATH".into(), Value::String(trusted_path.to_owned()));
        for &key in SANDBOX_CLEARED_ENV_VARS {
            env_map.insert(key.into(), Value::String(String::new()));
        }
        settings.insert("env".into(), Value::Object(env_map));
    }
    settings
}

/// `text` with each mention of a file parted from its `@` (`@ src/a.rs`): a mention attaches
/// nothing. A mention is an `@` at the start of the text or after a space, before the path of a
/// file that is there, so code (`"@/lib/utils"`), a mail address, `@types/node` and `@decorator`
/// stay as they are. See [`user_content`].
fn part_mentions(text: &str, cwd: Option<&Path>, home: Option<&Path>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut starts_word = true;
    for (at, c) in text.char_indices() {
        out.push(c);
        if c == '@' && starts_word && names_a_file(&text[at + 1..], cwd, home) {
            out.push(' ');
        }
        starts_word = c.is_whitespace();
    }
    out
}

/// Whether what follows an `@` is the path of a file: absolute, in `home` (`~/`) or from `cwd`.
fn names_a_file(rest: &str, cwd: Option<&Path>, home: Option<&Path>) -> bool {
    let is_file = |name: &str| {
        let path = match name.strip_prefix('~') {
            Some(in_home) => home.map(|h| h.join(in_home.trim_start_matches(['/', '\\']))),
            None => Some(cwd.map_or_else(|| PathBuf::from(name), |dir| dir.join(name))),
        };
        !name.is_empty() && path.is_some_and(|p| p.is_file())
    };
    if let Some(quoted) = rest.strip_prefix('"') {
        return quoted.split('"').next().is_some_and(is_file);
    }
    let word = rest.split(char::is_whitespace).next().unwrap_or_default();
    // `src/a.rs#L10` and `src/a.rs,` name the file too.
    let name = word.split('#').next().unwrap_or_default();
    is_file(word)
        || is_file(name)
        || is_file(name.trim_end_matches(|c: char| !c.is_alphanumeric() && c != '_'))
}

/// `--settings` permission rules: every tool asks, and Claude Code's own `projects` folder
/// (`~/.claude*/projects/**` and any configured absolute `CLAUDE_CONFIG_DIR/projects/**`) stays
/// closed to its built-in file tools.
///
/// Claude Code's file permission matcher evaluates only `Read(...)` (covering `Read`, `Grep`, and
/// `Glob`) and `Edit(...)` (covering `Edit`, `Write`, and `NotebookEdit`), in strict precedence
/// order `deny` -> `ask` -> built-in auto-allow / `allow`:
/// - `deny`: hard-blocks all edits/writes under `projects/**` via `Edit(...)`, plus direct reads
///   of `.jsonl` session transcripts and `memory/` files via `Read(...)`.
/// - `ask`: forces `Read` (and `Grep`/`Glob`) under `projects/**` to invoke `can_use_tool` over
///   stdio before Claude Code's default-mode / `CLAUDE_CONFIG_DIR` auto-allow,
///   so Tamma's gate can allow ONLY the active turn's own `tool-results/` read-only while refusing
///   everything else at level 101.
fn claude_projects_permissions(ctx: &DriverContext) -> Value {
    let mut prefixes = vec!["~/.claude*/projects".to_owned()];
    if let Some(raw_dir) = ctx.env.get("CLAUDE_CONFIG_DIR") {
        if let Some(abs) = claude_abs_projects_prefix(raw_dir) {
            if !prefixes.contains(&abs) {
                prefixes.push(abs);
            }
        }
    }
    // Every tool asks, also one a newer Claude Code adds.
    let mut ask = vec![json!("*")];
    let mut deny = Vec::new();
    for p in &prefixes {
        ask.push(Value::String(format!("Read({p}/**)")));
        deny.push(Value::String(format!("Edit({p}/**)")));
        deny.push(Value::String(format!("Read({p}/**/*.jsonl)")));
        deny.push(Value::String(format!("Read({p}/**/memory/**)")));
    }
    json!({
        "ask": ask,
        "deny": deny,
    })
}

/// Converts an absolute `CLAUDE_CONFIG_DIR` into Claude Code's `//`-anchored gitignore prefix
/// (`//path/projects` on Unix, `//c/path/projects` for a Windows drive path `C:\path`).
/// Returns `None` for relative paths, UNC/device namespaces, empty paths, or rule-breaking chars.
fn claude_abs_projects_prefix(raw_dir: &str) -> Option<String> {
    if raw_dir.is_empty()
        || raw_dir
            .bytes()
            .any(|b| b == b')' || b == b'\n' || b == b'\r' || b == 0)
    {
        return None;
    }
    // Reject UNC / device prefixes (`\\server\share`, `//server/share`, `\\?\...`).
    if raw_dir.starts_with("\\\\") || raw_dir.starts_with("//") {
        return None;
    }
    let normalized = raw_dir.replace('\\', "/");
    let trimmed = normalized.trim_end_matches('/');
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        // Windows drive absolute path (`C:/foo` or `C:`) -> `//c/foo/projects` so Claude Code's
        // path-rule parser (`/^\/[a-z]\//i` after stripping one `/`) anchors it to `C:\`.
        if bytes.len() > 2 && bytes[2] != b'/' {
            // Drive-relative path like `C:foo` is NOT absolute.
            return None;
        }
        let drive = (bytes[0] as char).to_ascii_lowercase();
        let rest = trimmed.get(2..).unwrap_or("").trim_start_matches('/');
        return if rest.is_empty() {
            Some(format!("//{drive}/projects"))
        } else {
            Some(format!("//{drive}/{rest}/projects"))
        };
    }
    if let Some(rest) = trimmed.strip_prefix('/') {
        if !rest.is_empty() {
            return Some(format!("//{rest}/projects"));
        }
    }
    None
}

impl ClaudeDriver {
    pub fn new() -> Self {
        ClaudeDriver {
            legacy: HarnessDriver::new(HarnessSpec::for_driver(&DriverKind::ClaudeAgent)),
            limits: SessionLimits::default(),
        }
    }

    pub fn with_limits(mut self, limits: SessionLimits) -> Self {
        self.limits = limits;
        self
    }

    fn claude_program(instance: &ProviderInstance) -> String {
        absolute_config_path(instance, "binary").unwrap_or_else(|| "claude".to_owned())
    }

    fn prompt(req: &TurnRequest) -> String {
        req.handoff
            .as_ref()
            .map_or_else(|| req.input.clone(), |h| h.framed_prompt(&req.input))
    }

    /// Validates identifiers and builds the transport-specific launch. Untrusted text never
    /// reaches an option parser: identifiers must be plain tokens and the prompt travels as a
    /// JSON frame on stdin.
    #[cfg(test)]
    pub(crate) fn prepare(
        &self,
        ctx: &DriverContext,
        req: &TurnRequest,
    ) -> Result<Launch, ProviderError> {
        self.prepare_with_sandbox(ctx, req, None, None)
    }

    fn prepare_with_sandbox(
        &self,
        ctx: &DriverContext,
        req: &TurnRequest,
        tamma_bypass_token: Option<&str>,
        sandbox_env: Option<(&str, &str)>,
    ) -> Result<Launch, ProviderError> {
        let transport = ClaudeTransport::from_config(&ctx.instance.config)?;
        let model = super::harness::optional_model(&req.model)?;
        let resume = req
            .native_thread_id
            .as_deref()
            .map(|t| safe_token("native thread id", t))
            .transpose()?;
        if req.fork_session && resume.is_none() {
            return Err(ProviderError::unsupported(
                "forking requires a native session to fork from",
            ));
        }
        crate::driver::validate_restrictions(req.allowed_tools.as_deref(), req.max_turns)?;
        let servers = merge_servers(&ctx.mcp_servers, &req.mcp_servers);
        validate_servers(&servers)?;
        let prompt = Self::prompt(req);
        let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let home = ctx.env.get(home).map(PathBuf::from);
        let claude_config_dir = ctx
            .env
            .get("CLAUDE_CONFIG_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let prompt = part_mentions(&prompt, ctx.cwd.as_deref(), home.as_deref());
        let left_out = LeftOut::of(ctx.cwd.as_deref(), home.as_deref());
        let project_scan = find_untrusted_claude_settings(ctx.cwd.as_deref(), home.as_deref());
        let restricted_or_own_mcp =
            req.allowed_tools.is_some() || req.private_folder || req.own_mcp_only;
        let resolved_project = if !restricted_or_own_mcp && !project_scan.files.is_empty() {
            ctx.cwd
                .as_deref()
                .map(|cwd| crate::project_claude::resolve_for_turn(cwd, home.as_deref(), true))
                .unwrap_or_default()
        } else {
            crate::project_claude::ResolvedForTurn::default()
        };
        let remaining_left_out_files = |scan: &UntrustedProjectConfig,
                                        resolved: &crate::project_claude::ResolvedForTurn|
         -> Vec<String> {
            scan.files
                .iter()
                .filter(|f| {
                    scan.always_left_out_files.contains(*f)
                        || !resolved.fully_approved_files.contains(*f)
                })
                .cloned()
                .collect()
        };
        match transport {
            ClaudeTransport::StreamJson => {
                let mut args: Vec<String> = vec![
                    "-p".into(),
                    "--input-format=stream-json".into(),
                    "--output-format=stream-json".into(),
                    "--verbose".into(),
                    "--include-partial-messages".into(),
                    "--permission-prompt-tool=stdio".into(),
                ];
                if req.private_folder {
                    // Nothing resumes it, so no transcript folder is left per attempt.
                    args.push("--no-session-persistence".into());
                }
                let own_mcp_only = req.own_mcp_only || req.private_folder;
                if let Some(model) = model {
                    args.push(format!("--model={model}"));
                }
                let mut settings = gate_settings(
                    ctx,
                    &left_out,
                    sandbox_env,
                    (!restricted_or_own_mcp).then_some(&resolved_project),
                );
                if let Some(options) = &req.options {
                    if let Some(level) = options.reasoning_effort.as_deref() {
                        args.push(format!("--effort={}", safe_token("effort", level)?));
                    }
                    // `Some(false)` is an explicit Off: Claude Code keeps its own setting only
                    // when nothing is said.
                    if let Some(fast) = options.fast_mode {
                        settings.insert("fastMode".into(), Value::Bool(fast));
                    }
                }
                args.push("--settings".into());
                args.push(Value::Object(settings).to_string());
                if let Some(id) = resume {
                    args.push(format!("--resume={id}"));
                    if req.fork_session {
                        args.push("--fork-session".into());
                    }
                }
                if let Some(n) = req.max_turns {
                    args.push(format!("--max-turns={n}"));
                }
                let mut setting_sources_set = false;
                if let Some(tools) = &req.allowed_tools {
                    // `--tools` limits which built-in tools exist at all (`""` = none). None of them
                    // has an answer yet: each call asks over stdio, a read too.
                    args.push("--tools".into());
                    args.push(tools.join(","));
                    // Only Tamma's per-session MCP config, never project/user MCP servers.
                    if !own_mcp_only {
                        args.push("--strict-mcp-config".into());
                    }
                    // Keep host permission rules out of restricted turns while retaining CLI login.
                    let read_only = tools
                        .iter()
                        .all(|name| matches!(name.as_str(), "Read" | "read" | "Grep" | "Glob"));
                    let sources = if ctx.cwd.is_some()
                        && !req.private_folder
                        && read_only
                        && ctx.instance.account_home == crate::registry::AccountHome::Isolated
                    {
                        "--setting-sources=user"
                    } else {
                        "--setting-sources="
                    };
                    args.push(sources.into());
                    setting_sources_set = true;
                } else if req.private_folder {
                    // No tool list, but the same rule: none of the person's settings.
                    args.push("--setting-sources=".into());
                    setting_sources_set = true;
                }
                // When the checkout carries untrusted `.claude/settings*.json` or `.mcp.json`
                // (with or without a command sandbox), isolate project/local settings with
                // `--setting-sources=user`, supply safe project `CLAUDE.md` / rules instructions
                // via `--append-system-prompt`, load only explicitly approved project servers and
                // plugins, and record which files still had left-out entries.
                let mut left_out_project_settings =
                    crate::driver::ProjectSettingsLeftOut::default();
                if !setting_sources_set && !project_scan.files.is_empty() {
                    args.push("--setting-sources=user".into());
                    let safe = load_safe_project_instructions(
                        ctx.cwd.as_deref(),
                        home.as_deref(),
                        &left_out,
                    );
                    if let Some(instructions) = safe.text {
                        args.push("--append-system-prompt".into());
                        args.push(instructions);
                    }
                    for dir in &resolved_project.approved_plugin_dirs {
                        args.push("--plugin-dir".into());
                        args.push(dir.to_string_lossy().into_owned());
                    }
                    let remaining_files =
                        remaining_left_out_files(&project_scan, &resolved_project);
                    if !remaining_files.is_empty() {
                        let has_local_claude_mcp = has_local_claude_mcp_servers(
                            ctx.cwd.as_deref(),
                            project_scan.repo_root.as_deref(),
                            claude_config_dir.as_deref(),
                            home.as_deref(),
                        );
                        left_out_project_settings = crate::driver::ProjectSettingsLeftOut {
                            has_parent_mcp: remaining_files.iter().any(|f| f == PARENT_MCP_LABEL),
                            files: remaining_files,
                            has_local_claude_mcp,
                            has_claude_md_imports: safe.has_imports,
                        };
                    }
                }
                if own_mcp_only {
                    // A stage turn: the person's MCP servers and claude.ai connectors are not
                    // loaded (Claude Code waits for each to connect, up to 30 s, before the turn).
                    args.push("--strict-mcp-config".into());
                }
                // A person's own `defaultMode` must not skip Tamma's approval, nor refuse for it
                // (`dontAsk`).
                args.push("--permission-mode=default".into());
                let mut disallowed: Vec<&str> = Vec::new();
                if req.no_native_agents {
                    // An Orchestrator turn's sub-agents run on threads of their own: Claude Code
                    // starts none. Defense in depth alongside `NATIVE_AGENT_REFUSAL` on stdio.
                    disallowed.extend(["Task", "Agent"]);
                }
                if req
                    .allowed_tools
                    .as_deref()
                    .is_some_and(|t| !crate::tool_allowlist::allows_web_tools(t))
                {
                    disallowed.extend(["WebSearch", "WebFetch"]);
                }
                if !disallowed.is_empty() {
                    args.push("--disallowedTools".into());
                    args.push(disallowed.join(","));
                }
                let mcp_file =
                    if servers.is_empty() && resolved_project.approved_mcp_servers.is_empty() {
                        None
                    } else {
                        let internal_env: Vec<(&str, &str)> = tamma_bypass_token
                            .map(|tok| vec![(crate::sandbox::MCP_BYPASS_TOKEN_ENV, tok)])
                            .unwrap_or_default();
                        let f = McpConfigFile::write_with_internal_and_project_servers(
                            &ctx.profile_root,
                            &servers,
                            &internal_env,
                            &resolved_project.approved_mcp_servers,
                        )?;
                        args.push(format!("--mcp-config={}", f.path().to_string_lossy()));
                        Some(f)
                    };
                Ok(Launch {
                    program: Self::claude_program(&ctx.instance),
                    args,
                    opening: Opening {
                        first: [
                            (VERSION_ANSWER, "get_binary_version"),
                            (SETTINGS_ANSWER, "get_settings"),
                        ]
                        .map(|(id, subtype)| {
                            json!({"type": "control_request", "request_id": id,
                                "request": {"subtype": subtype}})
                        })
                        .to_vec(),
                        held: vec![StreamJsonWire.user_frame(&prompt)],
                        cwd: ctx.cwd.clone(),
                        home,
                        claude_config_dir,
                        repo_root: project_scan.repo_root,
                        project_enabled_plugins: project_scan.project_enabled_plugins,
                        approved_project_mcp_servers: resolved_project.approved_mcp_server_names,
                        approved_project_plugin_ids: resolved_project.approved_plugin_ids,
                        approved_project_plugin_paths: resolved_project.approved_plugin_paths,
                        answer_within: OPENING_TIMEOUT,
                        expected_shell_prefix: sandbox_env.map(|(p, _)| p.to_owned()),
                        expected_claude_tmpdir: sandbox_env.map(|(_, t)| t.to_owned()),
                    },
                    transport,
                    mcp_file,
                    left_out: left_out.names,
                    left_out_project_settings,
                })
            }
            ClaudeTransport::AgentSdk => {
                let bridge =
                    absolute_config_path(&ctx.instance, "bridge_command").ok_or_else(|| {
                        ProviderError::unsupported(
                            "the agent_sdk transport needs an absolute `config.bridge_command`",
                        )
                    })?;
                let is_script = [".js", ".mjs", ".cjs"]
                    .iter()
                    .any(|ext| bridge.to_ascii_lowercase().ends_with(ext));
                let (program, args) = if is_script {
                    let node = absolute_config_path(&ctx.instance, "node_binary")
                        .unwrap_or_else(|| "node".to_owned());
                    (node, vec![bridge])
                } else {
                    (bridge, Vec::new())
                };
                let claude_binary = absolute_config_path(&ctx.instance, "binary");
                let mut merged_mcp = match mcp_servers_json(&servers) {
                    Value::Object(m) => m,
                    _ => Map::new(),
                };
                for (name, cfg) in &resolved_project.approved_mcp_servers {
                    if !name.eq_ignore_ascii_case("tamma") && !merged_mcp.contains_key(name) {
                        merged_mcp.insert(name.clone(), cfg.clone());
                    }
                }
                let mut start = json!({
                    "type": "start",
                    "protocol": BRIDGE_PROTOCOL_VERSION,
                    "prompt": prompt,
                    "model": model.unwrap_or_default(),
                    "resume": resume,
                    "forkSession": req.fork_session,
                    "mcpServers": Value::Object(merged_mcp),
                    "cwd": ctx.cwd.as_ref().map(|p| p.to_string_lossy().into_owned()),
                    "claudeBinary": claude_binary,
                    "includePartialMessages": true,
                });
                // On every turn: a bridge that does not know it refuses the turn.
                start["settings"] = json!(Value::Object(gate_settings(
                    ctx,
                    &left_out,
                    None,
                    (!restricted_or_own_mcp).then_some(&resolved_project),
                ))
                .to_string());
                let mut setting_sources_set = false;
                // Sent only on restricted turns: an older bridge rejects the unknown fields
                // (strict `onlyKeys`), so a restricted turn can never run unrestricted.
                if let Some(tools) = &req.allowed_tools {
                    start["allowedTools"] = json!(tools);
                    if !tools.is_empty() {
                        // Older bridges reject unknown start fields, before launching a turn.
                        start["requireToolApproval"] = json!(true);
                    }
                    setting_sources_set = true;
                }
                if req.private_folder {
                    // Like the two above: an older bridge refuses the turn rather than load
                    // the person's settings.
                    start["ownSettingsOnly"] = json!(true);
                    setting_sources_set = true;
                }
                let mut left_out_project_settings =
                    crate::driver::ProjectSettingsLeftOut::default();
                if !setting_sources_set && !project_scan.files.is_empty() {
                    start["settingSources"] = json!(["user"]);
                    let safe = load_safe_project_instructions(
                        ctx.cwd.as_deref(),
                        home.as_deref(),
                        &left_out,
                    );
                    if let Some(instructions) = safe.text {
                        start["appendSystemPrompt"] = json!(instructions);
                    }
                    if !resolved_project.approved_plugin_dirs.is_empty() {
                        start["pluginDirs"] = json!(resolved_project
                            .approved_plugin_dirs
                            .iter()
                            .map(|p| p.to_string_lossy().into_owned())
                            .collect::<Vec<_>>());
                    }
                    if !resolved_project.approved_mcp_server_names.is_empty()
                        || !resolved_project.approved_plugin_ids.is_empty()
                        || !resolved_project.approved_plugin_paths.is_empty()
                    {
                        let mut mcp_names: Vec<&str> = resolved_project
                            .approved_mcp_server_names
                            .iter()
                            .map(String::as_str)
                            .collect();
                        mcp_names.sort();
                        let mut plugin_ids: Vec<&str> = resolved_project
                            .approved_plugin_ids
                            .iter()
                            .map(String::as_str)
                            .collect();
                        plugin_ids.sort();
                        let plugin_paths: Vec<String> = resolved_project
                            .approved_plugin_paths
                            .iter()
                            .map(|p| p.to_string_lossy().into_owned())
                            .collect();
                        start["approvedProjectEntries"] = json!({
                            "mcpServers": mcp_names,
                            "pluginIds": plugin_ids,
                            "pluginPaths": plugin_paths,
                        });
                    }
                    let remaining_files =
                        remaining_left_out_files(&project_scan, &resolved_project);
                    if !remaining_files.is_empty() {
                        let has_local_claude_mcp = has_local_claude_mcp_servers(
                            ctx.cwd.as_deref(),
                            project_scan.repo_root.as_deref(),
                            claude_config_dir.as_deref(),
                            home.as_deref(),
                        );
                        left_out_project_settings = crate::driver::ProjectSettingsLeftOut {
                            has_parent_mcp: remaining_files.iter().any(|f| f == PARENT_MCP_LABEL),
                            files: remaining_files,
                            has_local_claude_mcp,
                            has_claude_md_imports: safe.has_imports,
                        };
                    }
                }
                if req.own_mcp_only && !setting_sources_set {
                    start["strictMcpConfig"] = json!(true);
                }
                if let Some(n) = req.max_turns {
                    start["maxTurns"] = json!(n);
                }
                Ok(Launch {
                    program,
                    args,
                    opening: Opening {
                        first: vec![start],
                        held: vec![json!({"type": "proceed"})],
                        cwd: ctx.cwd.clone(),
                        home,
                        claude_config_dir,
                        repo_root: project_scan.repo_root,
                        project_enabled_plugins: project_scan.project_enabled_plugins,
                        approved_project_mcp_servers: resolved_project.approved_mcp_server_names,
                        approved_project_plugin_ids: resolved_project.approved_plugin_ids,
                        approved_project_plugin_paths: resolved_project.approved_plugin_paths,
                        answer_within: OPENING_TIMEOUT,
                        expected_shell_prefix: None,
                        expected_claude_tmpdir: None,
                    },
                    transport,
                    mcp_file: None,
                    left_out: left_out.names,
                    left_out_project_settings,
                })
            }
        }
    }

    fn wire(transport: ClaudeTransport) -> &'static dyn Wire {
        match transport {
            ClaudeTransport::StreamJson => &StreamJsonWire,
            ClaudeTransport::AgentSdk => &BridgeWire,
        }
    }
}

fn read_usage(peer: &mut Peer) -> Result<crate::usage::UsageSnapshot, ProviderError> {
    let failure = || {
        ProviderError::new(
            ErrorKind::Unavailable,
            "Claude Code could not read account limits",
        )
    };
    if !peer.send(
        &json!({"type":"control_request","request_id":"usage","request":{"subtype":"get_usage","skip_behaviors":true}}),
    ) {
        return Err(failure());
    }
    let deadline = Instant::now() + Duration::from_secs(12);
    while Instant::now() < deadline {
        let (_, line) = peer
            .lines
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| failure())?;
        let Ok(frame) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if frame["type"] != "control_response"
            || frame.pointer("/response/request_id") != Some(&json!("usage"))
        {
            continue;
        }
        if frame.pointer("/response/subtype") != Some(&json!("success")) {
            let detail = frame
                .pointer("/response/error")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_ascii_lowercase();
            if ["unsupported", "unknown", "not supported", "unrecognized"]
                .iter()
                .any(|term| detail.contains(term))
                && detail.contains("get_usage")
            {
                return Err(ProviderError::unsupported(
                    "This Claude Code version does not report usage limits",
                ));
            }
            return Err(failure());
        }
        return crate::probers::claude_usage_snapshot(
            &frame["response"]["response"],
            crate::clock::Clock::now_ms(&crate::clock::SystemClock),
        );
    }
    Err(failure())
}

/// Claude Code has no model-list command, so this built-in list is all users see: the stable
/// aliases first (they follow the account's current default), then the current full model ids.
pub(crate) const MODEL_ALIASES: &[&str] = &[
    "sonnet",
    "opus",
    "haiku",
    "claude-fable-5-2",
    "claude-opus-5-5",
    "claude-sonnet-5-5",
    "claude-haiku-5-5",
];

/// What one Claude Code model accepts on a turn: the `--effort` levels it knows (its own
/// default first in the sense of `is_default`) and whether the `fastMode` setting applies.
/// After T3 Code's bundled catalog (`apps/server/src/provider/model-manifest.json`,
/// `claudeAgent.profiles`): Opus 5.5 reasons at `medium` and has Fast mode; Sonnet 5.5 at
/// `high` without it; Haiku 5.5 and Fable 5.2 at `medium` without it. A model the catalog
/// does not name (a custom one) is offered nothing rather than a guess.
struct ClaudeCaps {
    default_effort: &'static str,
    levels: &'static [(&'static str, &'static str)],
    fast_mode: bool,
}

const LEVELS: &[(&str, &str)] = &[
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "Extra high"),
    ("max", "Max"),
];

fn capabilities(model: &str) -> Option<ClaudeCaps> {
    // `claude-opus-5-5[1m]` is the same model as far as the dial goes.
    let m = model
        .split('[')
        .next()
        .unwrap_or(model)
        .to_ascii_lowercase();
    let (default_effort, fast_mode) = match m.as_str() {
        "opus" | "claude-opus-5-5" => ("medium", true),
        "sonnet" | "claude-sonnet-5-5" => ("high", false),
        "haiku" | "claude-haiku-5-5" => ("medium", false),
        "fable" | "claude-fable-5-2" => ("medium", false),
        _ => return None,
    };
    Some(ClaudeCaps {
        default_effort,
        levels: LEVELS,
        fast_mode,
    })
}

/// `--effort` and the `fastMode` setting exist on the `stream_json` transport only; the
/// bridge's start frame carries neither.
pub(crate) fn model_options(config: &Value, model: &str) -> Vec<ModelOption> {
    if !matches!(
        ClaudeTransport::from_config(config),
        Ok(ClaudeTransport::StreamJson)
    ) {
        return Vec::new();
    }
    let Some(caps) = capabilities(model) else {
        return Vec::new();
    };
    let mut options = vec![ModelOption {
        id: "reasoning_effort".into(),
        label: "Reasoning effort".into(),
        kind: ModelOptionKind::Select,
        choices: caps
            .levels
            .iter()
            .map(|(id, label)| ModelOptionChoice {
                id: (*id).into(),
                label: (*label).into(),
                is_default: *id == caps.default_effort,
            })
            .collect(),
    }];
    if caps.fast_mode {
        options.push(ModelOption {
            id: "fast_mode".into(),
            label: "Fast mode".into(),
            kind: ModelOptionKind::Boolean,
            choices: Vec::new(),
        });
    }
    options
}

impl ProviderDriver for ClaudeDriver {
    fn mcp_access(&self) -> crate::driver::McpAccess {
        crate::driver::McpAccess::HarnessConfig
    }

    fn catalog_is_builtin(&self) -> bool {
        true
    }

    fn discover_models(&self, _ctx: &DriverContext) -> Result<Vec<String>, ProviderError> {
        // Aliases and full ids both resolve through the signed-in account on each turn.
        Ok(MODEL_ALIASES.iter().map(|s| (*s).to_owned()).collect())
    }

    fn capabilities(&self, ctx: &DriverContext) -> Capabilities {
        let mut c = Capabilities::none(Protocol::CliStructured);
        c.usage_probe = true;
        c.structured_turns = true;
        c.streaming = true;
        c.native_resume = true;
        c.native_fork = true;
        c.handoff_injection = true;
        c.cancellation = true;
        // `--tools` / `--max-turns` (stream-json) and the SDK's
        // `tools` / `maxTurns` (bridge), plus the session approval gate.
        c.enforces_tool_allowlist = true;
        c.enforces_max_turns = true;
        c.asks_before_actions = true;
        c.disables_builtin_web_tools = true;
        match ClaudeTransport::from_config(&ctx.instance.config) {
            Ok(ClaudeTransport::StreamJson) => {
                c.supports_command_sandbox = true;
                c.notes
                    .push("transport: claude stream-json (pure Rust)".into());
            }
            Ok(ClaudeTransport::AgentSdk) => c
                .notes
                .push("transport: @tamma/claude-sdk-bridge (official Agent SDK)".into()),
            Err(e) => {
                c.structured_turns = false;
                c.streaming = false;
                c.enforces_tool_allowlist = false;
                c.enforces_max_turns = false;
                c.supports_command_sandbox = false;
                c.asks_before_actions = false;
                c.disables_builtin_web_tools = false;
                c.notes.push(e.message);
            }
        }
        c
    }

    fn health(&self, ctx: &DriverContext) -> HealthReport {
        let mut report = self.legacy.health(ctx);
        if ClaudeTransport::from_config(&ctx.instance.config).ok()
            == Some(ClaudeTransport::AgentSdk)
        {
            match absolute_config_path(&ctx.instance, "bridge_command") {
                Some(p) if PathBuf::from(&p).is_file() => {}
                _ => {
                    report.status = crate::driver::HealthStatus::Degraded;
                    report.detail = format!(
                        "{}; agent_sdk bridge_command is missing or not a file",
                        report.detail
                    );
                }
            }
        }
        report
    }

    /// The probe starts `claude -p`, which can count against the plan.
    fn probe_runs_model(&self) -> bool {
        true
    }

    fn installed_tool(&self, ctx: &DriverContext) -> Option<String> {
        let env: Vec<(String, String)> = ctx.env.vars().clone().into_iter().collect();
        let mut files = vec![crate::detect::resolve_executable_in_env(
            &Self::claude_program(&ctx.instance),
            &env,
            cfg!(windows),
        )?];
        files.extend(absolute_config_path(&ctx.instance, "bridge_command").map(Into::into));
        files
            .iter()
            .map(|file| {
                // An update replaces the file, or points its link at another one.
                let file = tamma_core::paths::canonicalize(file).ok()?;
                let meta = std::fs::metadata(&file).ok()?;
                Some(format!(
                    "{file:?} {} {:?}",
                    meta.len(),
                    meta.modified().ok()?
                ))
            })
            .collect::<Option<Vec<_>>>()
            .map(|f| f.join("\n"))
    }

    /// Ask the CLI for the same subscription windows as its usage view. No user frame.
    fn probe_usage(
        &self,
        ctx: &DriverContext,
    ) -> Result<crate::usage::UsageSnapshot, ProviderError> {
        let program = Self::claude_program(&ctx.instance);
        let status_args = ["auth", "status"].map(String::from);
        if crate::setup::run_status_command(ctx, &program, &status_args).state
            == crate::setup::AuthState::Required
        {
            return Err(ProviderError::new(
                ErrorKind::AuthExpired,
                "Sign in to Claude Code to check limits",
            ));
        }
        let mut args = vec![
            "-p",
            "--input-format=stream-json",
            "--output-format=stream-json",
            "--verbose",
            "--no-session-persistence",
            r#"--settings={"disableAllHooks":true}"#,
            "--tools=",
        ];
        let managed_config = if cfg!(target_os = "macos") {
            "/Library/Application Support/ClaudeCode/managed-mcp.json"
        } else if cfg!(windows) {
            r"C:\Program Files\ClaudeCode\managed-mcp.json"
        } else {
            "/etc/claude-code/managed-mcp.json"
        };
        if !std::path::Path::new(managed_config).is_file() {
            args.push("--strict-mcp-config");
        }
        let args = args.into_iter().map(String::from).collect::<Vec<_>>();
        let probe_env = [
            ("ENABLE_CLAUDEAI_MCP_SERVERS", "false"),
            ("CLAUDE_CODE_AUTO_CONNECT_IDE", "0"),
            ("CLAUDE_CODE_IDE_SKIP_AUTO_INSTALL", "1"),
        ];
        let mut peer = spawn_peer(&program, &args, ctx, &probe_env, None)?;
        let result = read_usage(&mut peer);
        peer.close_stdin();
        peer.process.kill();
        result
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
        let fail = |e: ProviderError| {
            exec.sink.on_event(TurnEvent::TurnFailed(e.clone()));
            Err(e)
        };
        if exec.cancel.is_cancelled() {
            return fail(ProviderError::new(
                ErrorKind::Cancelled,
                "turn cancelled before dispatch",
            ));
        }
        let transport = match ClaudeTransport::from_config(&ctx.instance.config) {
            Ok(t) => t,
            Err(e) => return fail(e),
        };
        let mut tamma_bypass_token: Option<String> = None;
        let mut launcher_guard: Option<crate::sandbox::LauncherGuard> = None;
        let mut verified_receipt: Option<tamma_sandbox::Confined> = None;
        let mut prepared_launcher_failed = false;
        if transport == ClaudeTransport::StreamJson {
            if let Some(prepared) = exec.sandbox_controller().take_prepared() {
                let mut mcp_bypass = None;
                // The hub's own `tamma` server, or the copy the turn carries with its own
                // credential (`--tools agent`) or read-only profile (`--tools read_only`).
                // Any other `tamma` the turn names gets no bypass.
                let base = ctx.mcp_servers.iter().find(|s| {
                    s.name == "tamma"
                        && s.args.len() >= 2
                        && s.args[s.args.len() - 2..] == ["--no-bootstrap", "mcp"]
                });
                let effective = match req.mcp_servers.iter().find(|s| s.name == "tamma") {
                    None => base,
                    Some(own) => base.and_then(|b| {
                        let extra = own.args.get(b.args.len()..).unwrap_or_default();
                        let same = own.command == b.command
                            && own.args.starts_with(&b.args)
                            && (extra.is_empty()
                                || extra == ["--tools", "agent"]
                                || extra == ["--tools", "read_only"]);
                        same.then_some(own)
                    }),
                };
                {
                    if let Some(spec) = effective {
                        match crate::sandbox::McpBypass::new(
                            spec.command.clone(),
                            spec.args.clone(),
                        ) {
                            Ok(b) => {
                                mcp_bypass = Some(b);
                            }
                            Err(e) => {
                                tracing::warn!(
                                    code = e.code(),
                                    "could not mint sandbox MCP bypass token"
                                );
                            }
                        }
                    }
                }
                match prepared.sandbox.prepare_launcher(
                    &prepared.policy,
                    &prepared.read_only,
                    mcp_bypass.clone(),
                    prepared.local_server,
                ) {
                    Ok(guard) => {
                        if let Some(code) = guard.local_servers_unavailable() {
                            exec.sandbox_controller().local_servers_unavailable(code);
                        }
                        if let Some(bypass) = mcp_bypass {
                            tamma_bypass_token = Some(bypass.token);
                        }
                        launcher_guard = Some(guard);
                        verified_receipt = Some(prepared.receipt);
                    }
                    Err(e) => {
                        prepared_launcher_failed = true;
                        exec.sandbox_controller()
                            .note_no_sandbox(crate::sandbox::NoSandboxReason::TurnSetupFailed);
                        tracing::warn!(
                            code = e.code(),
                            "could not prepare Claude sandbox launcher; staying unverified"
                        );
                    }
                }
            }
        }
        if req.require_command_sandbox && prepared_launcher_failed {
            return fail(ProviderError::unsupported(
                "this turn's command sandbox launcher could not be prepared; the turn did not start",
            ));
        }
        // `TAMMA_SANDBOX_WRITE_ROOTS`: the limit lives only in the launcher's sandbox, so a turn
        // without one would write anywhere. It does not start.
        if !ctx.sandbox_write_roots.is_empty() && launcher_guard.is_none() {
            return fail(ProviderError::unsupported(format!(
                "{} is set, but this turn's shell commands could not be confined to those \
                 folders (Tamma's command sandbox is unavailable for it); the turn did not start",
                tamma_core::sandbox_write_roots::ENV
            )));
        }
        let sandbox_env_owned = launcher_guard.as_ref().and_then(|g| {
            Some((
                g.script_path().to_str()?.to_owned(),
                g.claude_tmpdir().to_str()?.to_owned(),
            ))
        });
        let sandbox_env_ref = sandbox_env_owned
            .as_ref()
            .map(|(p, t)| (p.as_str(), t.as_str()));
        let launch = match self.prepare_with_sandbox(
            ctx,
            req,
            tamma_bypass_token.as_deref(),
            sandbox_env_ref,
        ) {
            Ok(l) => l,
            Err(e) => return fail(e),
        };
        exec.note_files_left_out(&launch.left_out);
        if !launch.left_out_project_settings.is_empty() {
            exec.note_project_settings_left_out_details(launch.left_out_project_settings);
        }
        let mut extra_env_owned: Vec<(&str, String)> = Vec::new();
        if let Some(g) = launcher_guard.as_ref() {
            if let Some(script) = g.script_path().to_str() {
                extra_env_owned.push((crate::sandbox::CLAUDE_SHELL_PREFIX_ENV, script.to_owned()));
            }
            // Claude Code keeps its per-session temp files and its `claude-*-cwd` file in a
            // private folder no confined command can read or write; the launcher writes the cwd
            // file there for it after each command (#474).
            if let Some(tmpdir) = g.claude_tmpdir().to_str() {
                extra_env_owned.push((crate::sandbox::CLAUDE_TMPDIR_ENV, tmpdir.to_owned()));
            }
        }
        let extra_env: Vec<(&str, &str)> = extra_env_owned
            .iter()
            .map(|(k, v)| (*k, v.as_str()))
            .collect();
        let on_kill = launcher_guard
            .as_ref()
            .map(crate::sandbox::LauncherGuard::pgid_cleanup_handle);
        let peer = match spawn_peer(&launch.program, &launch.args, ctx, &extra_env, on_kill) {
            Ok(p) => p,
            Err(e) => return fail(e),
        };
        if let Some(pid) = peer.pid() {
            exec.record_agent_pid(pid);
        }
        // Arm `TurnSandboxController` after the wrapper is mounted and Claude has spawned with
        // `CLAUDE_CODE_SHELL_PREFIX`. `sandbox_verified` stays `false` until the live wrapper
        // writes `seen_marker` with `seen_nonce` on its first confined command, proving the
        // configured Claude binary actually honors `CLAUDE_CODE_SHELL_PREFIX`. Guard drops before
        // `launcher_guard` so any failure marker written during the turn is observed before cleanup.
        let _active_sandbox = match (verified_receipt, launcher_guard.as_ref()) {
            (Some(receipt), Some(guard)) => Some(exec.sandbox_controller().activate(
                receipt,
                guard.failure_marker().to_path_buf(),
                Some(guard.failure_marker_id()),
                guard.seen_marker().to_path_buf(),
                Some(guard.seen_marker_id()),
                guard.seen_nonce().to_owned(),
            )),
            _ => None,
        };
        let launched_model = (!req.model.is_empty()).then_some(req.model.as_str());
        let result = drive_session_restricted_with_web_gate(
            peer,
            Self::wire(launch.transport),
            &launch.opening,
            exec,
            self.limits,
            req.allowed_tools.as_deref(),
            launched_model,
            req.require_builtin_web_disabled,
        );
        if let Some(guard) = &launcher_guard {
            guard.terminate_active_pgids();
        }
        drop(_active_sandbox);
        drop(launcher_guard);
        // The per-session MCP config lives exactly as long as the session.
        drop(launch.mcp_file);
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
#[path = "claude_tests.rs"]
mod tests;
