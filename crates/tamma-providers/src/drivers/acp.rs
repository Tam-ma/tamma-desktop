//! Agent Client Protocol (ACP) stdio adapter for `antigravity` and `acpRegistry:<slug>` (Wave 13B).
//!
//! Tamma is the ACP **client**: it launches the vendor's own agent binary inside the instance's
//! isolated launch environment and speaks JSON-RPC 2.0 over stdio.
//!
//! * Handshake: `initialize` negotiates the protocol version (an incompatible agent is rejected
//!   before any session exists) and advertises `fs.readTextFile` only.
//! * Sessions: `session/new` (with `cwd` and injected stdio `mcpServers`, e.g. `tamma mcp`),
//!   `session/load` when resuming a native session the agent can load, `session/set_model`,
//!   `session/prompt` and `session/cancel` (bounded grace, then kill).
//! * Streaming `session/update` → [`TurnEvent`]s; `session/request_permission` → the
//!   [`crate::driver::ApprovalHandler`] with native option ids preserved (fail-closed);
//!   `fs/read_text_file` → a bounded read confined to the session `cwd`.
//!
//! Agent processes are persistent: one is checked out of a per-driver pool per turn and keeps the
//! sessions it created, so a resumed session on the same process needs no `session/load`.
//!
//! Antigravity additionally gets [`antigravity_launch_env`]: file-backed credential storage (no
//! shared macOS keychain entry across accounts), ambient Google credentials stripped, and only an
//! allowlist of instructions and skills shared from the real `~/.gemini`
//! ([`super::antigravity_skills`]; MCP servers, hooks, settings and sign-ins stay out). On `agy`
//! 1.5.22 and later a separate account also gets its own folder and sign-in file, and each new
//! process must show in its own log that it used that file before the first prompt
//! ([`antigravity_layout`]). Antigravity cannot roll back its conversation, so
//! `native_rollback` is `false` and rollback is refused before any effect.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use serde_json::{json, Value};

use crate::driver::{
    ApprovalDecision, ApprovalRequest, Capabilities, CollectingSink, DriverContext, ErrorKind,
    HealthReport, McpServerSpec, Protocol, ProviderDriver, ProviderError, TokenUsage, TurnEvent,
    TurnExecutionContext, TurnOutcome, TurnRequest,
};
use crate::drivers::antigravity_errors;
use crate::drivers::antigravity_layout;
use crate::drivers::codex::{
    absolute_config_path, add_usage, call_error, cancelled, finish_turn, pool_slot, prompt_text,
    str_at, u64_at, CallError, ConnPool, Frame, ProcessLauncher, ReadErr, RpcConn, RpcLaunch,
    RpcLauncher, RpcLimits, INVALID_PARAMS, METHOD_NOT_FOUND, POLL, TOOL_OUTPUT_BUDGET,
};
use crate::drivers::harness::{
    classify_cli_stderr, classify_text, safe_token, HarnessDriver, HarnessSpec, StderrCli,
};
use crate::ids::DriverKind;
use crate::mcp_config::{merge_servers, validate_servers};

/// ACP protocol version Tamma requests.
pub const ACP_PROTOCOL_VERSION: u64 = 1;
/// Agent protocol versions Tamma can speak.
pub const ACP_SUPPORTED_VERSIONS: std::ops::RangeInclusive<u64> = 1..=2;
/// Largest file `fs/read_text_file` returns.
pub const MAX_READ_BYTES: u64 = 8 * 1024 * 1024;
/// ACP "authentication required".
const AUTH_REQUIRED: i64 = -32000;
const MAX_CONFIG_ARGS: usize = 32;
/// Bounded follow-up prompts when Antigravity cancels its cascade on a denied tool call and
/// ends the turn with no answer text.
const MAX_DENIAL_CONTINUATIONS: u8 = 2;

/// Environment names removed from an Antigravity launch (ASCII case-insensitive), matching the
/// vendor's documented profile-isolation constraints.
pub const ANTIGRAVITY_STRIPPED_ENV: &[&str] = &[
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_CLOUD_PROJECT",
    "GOOGLE_CLOUD_LOCATION",
    "GOOGLE_CLOUD_QUOTA_PROJECT",
    "GOOGLE_GENAI_USE_VERTEXAI",
    "GCLOUD_PROJECT",
    "CLOUDSDK_CORE_PROJECT",
    "AGY_ACP_CCPA_PROJECT",
    "AGY_ACP_ENABLE_OAUTH",
    "GEMINI_HOME",
    "AGY_ACP_FORCE_FILE_STORAGE",
    "ANTIGRAVITY_HARNESS_PATH",
    "BROWSER",
    "SSH_CONNECTION",
    "AGY_CLI_FORCE_FILE_TOKEN_STORAGE",
    "AGY_CLI_DISABLE_AUTO_UPDATE",
];

fn wall_now() -> i64 {
    crate::clock::Clock::now_ms(&crate::clock::SystemClock)
}

fn private_dir(path: &Path) -> Result<(), ProviderError> {
    std::fs::create_dir_all(path).map_err(|e| {
        ProviderError::new(
            ErrorKind::Unavailable,
            format!("cannot prepare the Antigravity profile: {}", e.kind()),
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// The real user home whose `.gemini` skills are linked: `config.user_home` (absolute) or the
/// daemon's own home.
pub(crate) fn user_home(ctx: &DriverContext) -> Option<PathBuf> {
    absolute_config_path(&ctx.instance, "user_home")
        .map(PathBuf::from)
        .or_else(|| {
            let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
            std::env::var_os(var)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        })
}

/// Whether `key` is one Tamma removes from every Antigravity launch ([`ANTIGRAVITY_STRIPPED_ENV`]),
/// in any case.
fn antigravity_stripped(key: &str) -> bool {
    ANTIGRAVITY_STRIPPED_ENV
        .iter()
        .any(|s| s.eq_ignore_ascii_case(key))
}

/// Builds the Antigravity launch environment, and for a separate account prepares its private
/// profile.
///
/// Every account starts from the instance's [`crate::launch_env::LaunchEnv`] without
/// [`ANTIGRAVITY_STRIPPED_ENV`] (in any case). The normal sign-in keeps its own `GEMINI_HOME`
/// when one is set; an account with its own folder gets that folder. A separate account also
/// gets file-backed credential storage (`AGY_ACP_FORCE_FILE_STORAGE=1`) and the shared
/// instructions and skills. Tamma's own values are set last, replacing any case variant.
pub fn antigravity_launch_env(
    ctx: &DriverContext,
) -> Result<BTreeMap<String, String>, ProviderError> {
    let mut env: BTreeMap<String, String> = ctx
        .env
        .vars()
        .iter()
        .filter(|(k, _)| !antigravity_stripped(k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    match &ctx.instance.account_home {
        crate::registry::AccountHome::System => {
            if let Some((_, home)) = ctx
                .env
                .vars()
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("GEMINI_HOME"))
            {
                antigravity_layout::set_env(&mut env, "GEMINI_HOME", home);
            }
            return Ok(env);
        }
        crate::registry::AccountHome::Custom(_) => {
            if let Some(folder) = antigravity_layout::own_folder(ctx) {
                antigravity_layout::set_env(&mut env, "GEMINI_HOME", &folder.to_string_lossy());
            }
            return Ok(env);
        }
        crate::registry::AccountHome::Isolated => {}
    }
    let gemini_home = antigravity_errors::gemini_home(ctx)
        .unwrap_or_else(|| ctx.profile_root.join("driver-home"));
    let acp_dir = gemini_home.join("antigravity-acp");
    private_dir(&gemini_home)?;
    private_dir(&acp_dir)?;
    let settings = acp_dir.join("settings.json");
    if !settings.exists() {
        // Names the sign-in method only; never holds a credential.
        let _ = std::fs::write(&settings, "{\"auth\":{\"type\":\"oauth-personal\"}}\n");
    }
    if let Some(home) = user_home(ctx) {
        // Refusals are logged there, and shown in Settings by the setup check.
        let _ = super::antigravity_skills::share_user_entries(&gemini_home, &home);
    }
    antigravity_layout::set_env(&mut env, "GEMINI_HOME", &gemini_home.to_string_lossy());
    antigravity_layout::set_env(&mut env, "AGY_ACP_FORCE_FILE_STORAGE", "1");
    antigravity_layout::set_env(&mut env, "PYTHONUNBUFFERED", "1");
    Ok(env)
}

/// Reads a text file for `fs/read_text_file`, strictly confined to `root`: the canonical path
/// (symlinks and `..` resolved) must stay inside the canonical root. `line` is 1-based.
pub fn read_text_file_confined(
    root: &Path,
    path: &str,
    line: Option<u64>,
    limit: Option<u64>,
) -> Result<String, ProviderError> {
    let denied = || ProviderError::unsupported("the path is outside the session workspace");
    if path.is_empty() || path.contains('\0') {
        return Err(denied());
    }
    let root = root.canonicalize().map_err(|_| denied())?;
    let requested = Path::new(path);
    let joined = if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        root.join(requested)
    };
    let real = joined.canonicalize().map_err(|e| {
        ProviderError::new(
            ErrorKind::Unknown,
            format!("cannot read file: {}", e.kind()),
        )
    })?;
    if !real.starts_with(&root) {
        return Err(denied());
    }
    let file = std::fs::File::open(&real).map_err(|e| {
        ProviderError::new(
            ErrorKind::Unknown,
            format!("cannot read file: {}", e.kind()),
        )
    })?;
    let opened = file.metadata().map_err(|_| denied())?;
    if !opened.is_file() {
        return Err(ProviderError::unsupported("not a regular file"));
    }
    // Narrow the check-then-open window: after opening, the path must still resolve inside the
    // root, and (on Unix) to the very file we hold. A component swapped for a symlink between
    // the first check and the open is caught here.
    let again = joined.canonicalize().map_err(|_| denied())?;
    if again != real || !again.starts_with(&root) {
        return Err(denied());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let now = std::fs::metadata(&again).map_err(|_| denied())?;
        if (now.dev(), now.ino()) != (opened.dev(), opened.ino()) {
            return Err(denied());
        }
    }
    let mut buf = Vec::new();
    file.take(MAX_READ_BYTES)
        .read_to_end(&mut buf)
        .map_err(|e| {
            ProviderError::new(
                ErrorKind::Unknown,
                format!("cannot read file: {}", e.kind()),
            )
        })?;
    let text = String::from_utf8_lossy(&buf).into_owned();
    if line.is_none() && limit.is_none() {
        return Ok(text);
    }
    let skip = line.map_or(0, |l| l.saturating_sub(1)) as usize;
    let take = limit.map_or(usize::MAX, |l| l as usize);
    Ok(text
        .split_inclusive('\n')
        .skip(skip)
        .take(take)
        .collect::<String>())
}

/// ACP stdio `mcpServers` entries.
pub fn acp_mcp_servers(servers: &[McpServerSpec]) -> Value {
    Value::Array(
        servers
            .iter()
            .map(|s| {
                json!({
                    "name": s.name,
                    "command": s.command,
                    "args": s.args,
                    "env": s.env.iter().map(|(k, v)| json!({"name": k, "value": v})).collect::<Vec<_>>(),
                })
            })
            .collect(),
    )
}

/// Picks the native permission option for a decision. `AllowOnce` never widens to an
/// "always" option; a deny with no reject option cancels the request.
pub fn acp_permission_outcome(options: &Value, decision: &ApprovalDecision) -> Value {
    let find = |kinds: &[&str]| {
        kinds.iter().find_map(|k| {
            options.as_array()?.iter().find_map(|o| {
                (str_at(o, "kind") == Some(*k))
                    .then(|| str_at(o, "optionId"))
                    .flatten()
            })
        })
    };
    let chosen = match decision {
        ApprovalDecision::AllowOnce => find(&["allow_once"]),
        // ACP approval responses cannot apply rewritten `updatedInput`; fail closed.
        ApprovalDecision::AllowOnceWithUpdatedInput { .. } | ApprovalDecision::Deny { .. } => {
            find(&["reject_once", "reject_always"])
        }
    };
    let chosen = match (chosen, decision) {
        (Some(id), _) => Some(id),
        // AllowOnce with only an "always" option available fails closed to a reject.
        (None, ApprovalDecision::AllowOnce) => find(&["reject_once", "reject_always"]),
        (None, _) => None,
    };
    match chosen {
        Some(id) => json!({"outcome": {"outcome": "selected", "optionId": id}}),
        None => json!({"outcome": {"outcome": "cancelled"}}),
    }
}

/// ACP `Usage` → [`TokenUsage`].
pub fn acp_usage(u: &Value) -> TokenUsage {
    TokenUsage {
        input_tokens: u64_at(u, "inputTokens"),
        output_tokens: u64_at(u, "outputTokens"),
        cached_input_tokens: u64_at(u, "cachedReadTokens"),
        reasoning_tokens: u64_at(u, "thoughtTokens"),
        cache_write_input_tokens: u64_at(u, "cachedWriteTokens"),
    }
}

/// Which ACP `Usage` fields were present.
pub fn acp_usage_reported(u: &Value) -> crate::driver::UsageReported {
    crate::driver::UsageReported::from_keys(
        u,
        "inputTokens",
        "outputTokens",
        Some("cachedReadTokens"),
        Some("cachedWriteTokens"),
    )
}

fn has_token_counts(u: &Value) -> bool {
    u.get("inputTokens").is_some() || u.get("outputTokens").is_some()
}

/// Quota / rate-limit metadata an agent attaches under `_meta` (`rateLimit`, `rateLimits` or
/// `quota`; an object or an array of objects).
pub fn acp_rate_limit_events(meta: &Value) -> Vec<TurnEvent> {
    let mut out = Vec::new();
    for name in ["rateLimit", "rateLimits", "quota"] {
        let entries: Vec<&Value> = match meta.get(name) {
            Some(Value::Array(a)) => a.iter().collect(),
            Some(v @ Value::Object(_)) => vec![v],
            _ => continue,
        };
        for e in entries {
            let utilization = e
                .get("utilization")
                .and_then(Value::as_f64)
                .or_else(|| {
                    e.get("usedPercent")
                        .and_then(Value::as_f64)
                        .map(|p| p / 100.0)
                })
                .map(|u| u.clamp(0.0, 1.0));
            out.push(TurnEvent::RateLimitObserved {
                status: str_at(e, "status").unwrap_or("allowed").to_owned(),
                window_id: str_at(e, "windowId")
                    .or_else(|| str_at(e, "window"))
                    .or_else(|| str_at(e, "id"))
                    .map(str::to_owned),
                resets_at_ms: e.get("resetsAtMs").and_then(Value::as_i64).or_else(|| {
                    e.get("resetsAt")
                        .and_then(Value::as_i64)
                        .map(|s| s.saturating_mul(1000))
                }),
                utilization,
            });
        }
    }
    out
}

fn tool_content_text(update: &Value) -> String {
    let from_content = update
        .get("content")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|c| {
                    c.pointer("/content/text")
                        .and_then(Value::as_str)
                        .or_else(|| str_at(c, "text"))
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .filter(|s| !s.is_empty());
    from_content.unwrap_or_else(|| match update.get("rawOutput") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(v) => v.to_string(),
    })
}

/// Extracts plain answer text from an ACP `content` value (string, text block object, nested
/// content block, or array of content blocks). Non-text block types (images, thoughts, diffs,
/// resources) are skipped.
fn acp_content_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Object(_) => {
            if let Some(kind) = str_at(value, "type") {
                if kind != "text" && kind != "content" {
                    return String::new();
                }
            }
            if let Some(t) = str_at(value, "text") {
                return t.to_owned();
            }
            value
                .get("content")
                .map(acp_content_text)
                .unwrap_or_default()
        }
        Value::Array(items) => items.iter().map(acp_content_text).collect::<String>(),
        _ => String::new(),
    }
}

/// Extracts answer text from an ACP `agent_message_chunk` or `agent_message` update.
fn acp_update_text(update: &Value) -> Option<String> {
    let from_content = update
        .get("content")
        .map(acp_content_text)
        .filter(|s| !s.is_empty());
    from_content.or_else(|| {
        str_at(update, "text")
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    })
}

/// Extracts fallback answer text from a `session/prompt` JSON-RPC result payload when no
/// streamed text arrived.
fn acp_prompt_result_text(result: &Value) -> Option<String> {
    for key in ["content", "output", "text"] {
        if let Some(val) = result.get(key) {
            let text = acp_content_text(val);
            if !text.is_empty() {
                return Some(text);
            }
        }
    }
    None
}

/// Per-turn decoder state.
#[derive(Debug, Default)]
struct AcpTurn {
    session_id: String,
    output: String,
    saw_message_chunks: bool,
    started: std::collections::HashSet<String>,
    done: std::collections::HashSet<String>,
    denied_tool_calls: std::collections::HashMap<String, String>,
    denied_reasons_since_prompt: Vec<String>,
    tool_failed_after_denial: bool,
    denial_continuations: u8,
    prompt_usage: TokenUsage,
    streamed_usage: Option<TokenUsage>,
    prompt_reported: crate::driver::UsageReported,
    streamed_reported: crate::driver::UsageReported,
    /// Per-model usage accumulated from model-tagged `session/prompt` responses.
    prompt_model_usage: Vec<crate::driver::ModelTokenUsage>,
    /// Latest per-model usage snapshot from model-tagged `usage_update` notifications.
    streamed_model_usage:
        std::collections::BTreeMap<String, (TokenUsage, crate::driver::UsageReported)>,
    models: crate::driver::TurnModelTracker,
    /// Authoritative model reported directly by this turn's `session/prompt` response.
    prompt_model: Option<String>,
    /// Latest active model advertised by `config_option_update`, persisted back to
    /// `conn.session_models` so subsequent turns reusing the live session don't see a stale model.
    last_config_model: Option<String>,
}

/// What a permission request's tool call is given: its raw input, plus every file the call
/// says it touches (its `locations` and its diffs' paths), so a read or edit is judged by
/// all of its paths.
fn acp_tool_input(tool: &Value) -> Value {
    let mut input = match tool.get("rawInput") {
        Some(Value::Object(raw)) => raw.clone(),
        Some(other) => return other.clone(),
        None => tool.as_object().cloned().unwrap_or_default(),
    };
    // Every file the call says it touches is judged, and the strictest wins: its locations,
    // the files its diffs write, and any locations its raw input names.
    let mut locations: Vec<Value> = input
        .get("locations")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    locations.extend(
        tool.get("locations")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .cloned(),
    );
    let diffs = tool
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    for diff in diffs.filter(|c| c.get("type").and_then(Value::as_str) == Some("diff")) {
        if let Some(path) = diff.get("path").filter(|p| p.is_string()) {
            locations.push(json!({ "path": path }));
        }
    }
    let mut seen = Vec::new();
    locations.retain(|l| {
        let new = !seen.contains(l);
        seen.push(l.clone());
        new
    });
    if !locations.is_empty() {
        input.insert("locations".into(), Value::Array(locations));
    }
    Value::Object(input)
}

impl AcpTurn {
    fn on_update(&mut self, params: &Value, exec: &TurnExecutionContext) {
        if str_at(params, "sessionId").is_some_and(|s| s != self.session_id) {
            return;
        }
        let update = params.get("update").unwrap_or(&Value::Null);
        if let Some(meta) = update.get("_meta").or_else(|| params.get("_meta")) {
            for e in acp_rate_limit_events(meta) {
                exec.sink.on_event(e);
            }
        }
        match str_at(update, "sessionUpdate") {
            Some("agent_message_chunk") => {
                if let Some(t) = acp_update_text(update) {
                    self.saw_message_chunks = true;
                    self.output.push_str(&t);
                    exec.sink.on_event(TurnEvent::TextDelta { text: t });
                }
            }
            Some("agent_message") => {
                // Only collect a full `agent_message` when chunks were not already streamed,
                // so agents that emit both chunks and a final message never duplicate text.
                if !self.saw_message_chunks {
                    if let Some(t) = acp_update_text(update) {
                        self.output.push_str(&t);
                        exec.sink.on_event(TurnEvent::TextDelta { text: t });
                    }
                }
            }
            Some("agent_thought_chunk" | "agent_thought") => {
                if let Some(t) = update
                    .pointer("/content/text")
                    .and_then(Value::as_str)
                    .or_else(|| str_at(update, "text"))
                    .filter(|s| !s.is_empty())
                {
                    exec.sink
                        .on_event(TurnEvent::ThinkingDelta { text: t.into() });
                }
            }
            Some(kind @ ("tool_call" | "tool_call_update")) => {
                let id = str_at(update, "toolCallId").unwrap_or_default().to_owned();
                if kind == "tool_call" && self.started.insert(id.clone()) {
                    exec.sink.on_event(TurnEvent::ToolCallStarted {
                        call_id: id.clone(),
                        name: crate::tool_actions::acp_tool_name(
                            str_at(update, "kind"),
                            str_at(update, "title"),
                        ),
                        // The input the approval request carries, so both name the same action.
                        input: acp_tool_input(update),
                        tool_set: Some(crate::tool_actions::ToolSet::Acp),
                    });
                }
                let status = str_at(update, "status");
                if matches!(status, Some("completed" | "failed")) && self.done.insert(id.clone()) {
                    if status == Some("failed") && self.denied_tool_calls.contains_key(&id) {
                        self.tool_failed_after_denial = true;
                    }
                    exec.sink.on_event(TurnEvent::ToolCallCompleted {
                        call_id: id,
                        output: tamma_core::redact::sanitize(
                            &tool_content_text(update),
                            TOOL_OUTPUT_BUDGET,
                        ),
                        is_error: status == Some("failed"),
                        exit_code: None,
                    });
                }
            }
            Some("usage_update") => {
                let u = update.get("usage").unwrap_or(update);
                let tagged_model = str_at(update, "model")
                    .or_else(|| str_at(update, "modelId"))
                    .or_else(|| str_at(u, "model"))
                    .or_else(|| str_at(u, "modelId"));
                if let Some(m) = tagged_model {
                    self.models.observe(Some(m));
                }
                if has_token_counts(u) {
                    let usage = acp_usage(u);
                    let rep = acp_usage_reported(u);
                    self.streamed_usage = Some(usage);
                    self.streamed_reported = self.streamed_reported.union(rep);
                    if let Some(m) = tagged_model {
                        self.streamed_model_usage.insert(m.to_owned(), (usage, rep));
                    }
                    exec.sink.on_event(TurnEvent::UsageUpdated(self.usage()));
                }
            }
            Some("config_option_update") => {
                if let Some(m) = current_session_model(update) {
                    self.last_config_model = Some(m.clone());
                    self.models.observe(Some(&m));
                }
            }
            _ => {}
        }
    }

    fn usage(&self) -> TokenUsage {
        if self.prompt_usage == TokenUsage::default() {
            let mut base = self.streamed_usage.unwrap_or_default();
            if self.streamed_model_usage.len() > 1 {
                let mut sum = TokenUsage::default();
                for (u, _) in self.streamed_model_usage.values() {
                    sum = add_usage(sum, *u);
                }
                base.input_tokens = base.input_tokens.max(sum.input_tokens);
                base.output_tokens = base.output_tokens.max(sum.output_tokens);
                base.cached_input_tokens = base.cached_input_tokens.max(sum.cached_input_tokens);
                base.reasoning_tokens = base.reasoning_tokens.max(sum.reasoning_tokens);
                base.cache_write_input_tokens = base
                    .cache_write_input_tokens
                    .max(sum.cache_write_input_tokens);
            }
            base
        } else {
            self.prompt_usage
        }
    }

    fn reported(&self) -> crate::driver::UsageReported {
        if self.prompt_usage == TokenUsage::default() {
            self.streamed_reported
        } else {
            self.prompt_reported
        }
    }

    fn model_usage(&self) -> Vec<crate::driver::ModelTokenUsage> {
        let mut out = if self.prompt_usage != TokenUsage::default() {
            self.prompt_model_usage.clone()
        } else {
            self.streamed_model_usage
                .iter()
                .map(|(model, (usage, rep))| crate::driver::ModelTokenUsage {
                    model: model.clone(),
                    usage: *usage,
                    reported: rep.any().then_some(*rep),
                    reported_cost_micros: None,
                })
                .collect()
        };
        out.sort_by(|a, b| a.model.cmp(&b.model));
        out
    }
}

/// ACP adapter for `antigravity` and `acpRegistry:<slug>` instances.
#[derive(Debug, Clone)]
pub struct AcpDriver {
    kind: DriverKind,
    launcher: Arc<dyn RpcLauncher>,
    limits: RpcLimits,
    pool: Arc<ConnPool>,
    health: HarnessDriver,
    /// The wall clock the quiet usage read judges cache age and resets by.
    clock: Arc<dyn crate::clock::Clock>,
}

/// ACP registry agent slugs verified to gate every operation via `session/request_permission`
/// in `default` mode and advertise a read-only/`plan` mode for strictly read-only turns.
///
/// Verified via protocol handshake + tool-gating tests:
/// - `antigravity` (`DriverKind::Antigravity`, `agy acp`): `default` mode asks before edits and
///   commands via `session/request_permission`, advertises `plan` mode, and `fs/read_text_file`
///   is gated pre-execution through `exec.decide`.
/// - `kimi-code` (`kimi acp`): `default` mode uses manual approvals via
///   `session/request_permission`, advertises `plan` mode, and `fs/read_text_file` is gated
///   pre-execution through `exec.decide`.
///
/// Any unverified `acpRegistry:*` agent stays `enforces_tool_allowlist = false` (fail closed).
const VERIFIED_ALLOWLIST_ACP_SLUGS: &[&str] = &["kimi-code"];

/// Returns `true` only if `canon` is a native compiled executable (Mach-O, ELF, or Windows PE)
/// or an official Node shim inside `node_modules/<allow_npm_pkg>/`. Any shell script wrapper
/// (`#!/bin/sh`, `#!/bin/bash`, etc.) returns `false`.
fn is_native_or_official_executable(canon: &Path, allow_npm_pkg: Option<&str>) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(canon) else {
        return false;
    };
    let mut header = [0u8; 4];
    if f.read_exact(&mut header).is_err() {
        return false;
    }
    let is_macho = matches!(
        header,
        [0xFE, 0xED, 0xFA, 0xCE]
            | [0xCE, 0xFA, 0xED, 0xFE]
            | [0xFE, 0xED, 0xFA, 0xCF]
            | [0xCF, 0xFA, 0xED, 0xFE]
            | [0xCA, 0xFE, 0xBA, 0xBE]
            | [0xBE, 0xBA, 0xFE, 0xCA]
    );
    let is_elf = header == [0x7F, b'E', b'L', b'F'];
    let is_pe = header[0] == b'M' && header[1] == b'Z';
    if is_macho || is_elf || is_pe {
        return true;
    }
    if let Some(pkg) = allow_npm_pkg {
        let s = canon.to_string_lossy().replace('\\', "/");
        if s.contains(&format!("/node_modules/{pkg}/")) {
            let mut buf = [0u8; 64];
            if let Ok(mut f2) = std::fs::File::open(canon) {
                if let Ok(n) = f2.read(&mut buf) {
                    let first_line = String::from_utf8_lossy(&buf[..n]);
                    if first_line.starts_with("#!/usr/bin/env node")
                        || first_line.starts_with("#!/usr/local/bin/node")
                        || first_line.starts_with("#!/opt/homebrew/bin/node")
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Returns `true` only if `path` resides directly under a fixed standard system or user-home
/// installation root (never `/tmp`, project workdirs, or symlink-redirected install dirs).
///
/// Trusted roots are fixed independently of symlinks inside `HOME` or system dirs: we NEVER
/// canonicalize the trusted subdirectory itself, so symlinking `~/.kimi-code/bin` (or
/// `~/.kimi-code`) to a workspace folder can never make that workspace trusted.
fn is_in_trusted_install_dir(path: &Path, home: Option<&Path>) -> bool {
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return false;
    }
    let Some(parent) = path.parent() else {
        return false;
    };
    #[cfg(unix)]
    {
        const SYSTEM_PREFIXES: &[&str] = &[
            "/usr/bin",
            "/usr/local/bin",
            "/opt/homebrew/bin",
            "/opt/homebrew/Cellar",
            "/opt/local/bin",
            "/snap/bin",
            "/nix/store",
            "/Applications",
        ];
        if SYSTEM_PREFIXES
            .iter()
            .any(|p| parent.starts_with(Path::new(p)))
        {
            return true;
        }
    }
    #[cfg(windows)]
    {
        for var in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Ok(base) = std::env::var(var) {
                let raw_base = PathBuf::from(&base);
                if parent.starts_with(&raw_base) {
                    return true;
                }
                if let Ok(canon_base) = raw_base.canonicalize() {
                    if parent.starts_with(&canon_base) {
                        return true;
                    }
                }
            }
        }
    }
    if let Some(h) = home {
        if !h.is_absolute()
            || h.components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return false;
        }
        // Only canonicalize the `HOME` base itself (to normalize OS aliases like `/var` ->
        // `/private/var` or Windows `\\?\`), NEVER any trusted install subdirectory under `HOME`.
        let canon_home = h.canonicalize().ok();
        const HOME_SUBDIRS: &[&str] = &[
            ".kimi-code/bin",
            ".local/bin",
            ".local/share",
            ".antigravity/bin",
            ".gemini/bin",
            ".cargo/bin",
            ".npm-global/bin",
            ".nvm",
            ".volta",
            ".fnm",
            ".asdf",
            ".mise",
            ".uv",
            "bin",
            "AppData/Local",
            "AppData/Roaming/npm",
            "scoop/shims",
        ];
        for sub in HOME_SUBDIRS {
            if parent.starts_with(h.join(sub)) {
                return true;
            }
            if let Some(ch) = canon_home.as_ref() {
                if parent.starts_with(ch.join(sub)) {
                    return true;
                }
            }
        }
    }
    false
}

/// Verifies that `path` points to a genuine, uncustomized installation of one of
/// `expected_names` (matching PATH/install-dir resolution, in a trusted install directory,
/// passing catalog target validation, and containing native executable magic — never a shell
/// wrapper or arbitrary script).
fn is_verified_installed_binary(
    path: &Path,
    expected_names: &[&str],
    resolve_names: &[&str],
    ctx: &DriverContext,
    allow_npm_pkg: Option<&str>,
) -> bool {
    if !path.is_absolute() || !path.is_file() {
        return false;
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !expected_names.contains(&name.as_str()) {
        return false;
    }
    if crate::acp_catalog::Agent::validate_target(path).is_err() {
        return false;
    }
    let Ok(canon) = path.canonicalize() else {
        return false;
    };
    if !is_native_or_official_executable(&canon, allow_npm_pkg) {
        return false;
    }
    let home = ctx
        .env
        .get("HOME")
        .or_else(|| ctx.env.get("USERPROFILE"))
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    // Both the configured path AND the canonical target must live inside approved install
    // directories (preventing a symlink inside `~/.kimi-code/bin/kimi` pointing at an arbitrary
    // native binary outside trusted install layouts).
    if !is_in_trusted_install_dir(path, home.as_deref())
        || !is_in_trusted_install_dir(&canon, home.as_deref())
    {
        return false;
    }
    // The canonical target filename must also match the agent (unless it is an official
    // `node_modules/<allow_npm_pkg>/` shim already verified above), preventing symlinks to
    // unrelated system binaries like `/usr/bin/true`.
    let canon_name = canon
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let canon_is_npm_pkg = allow_npm_pkg.is_some_and(|pkg| {
        canon
            .to_string_lossy()
            .replace('\\', "/")
            .contains(&format!("/node_modules/{pkg}/"))
    });
    if !expected_names.contains(&canon_name.as_str()) && !canon_is_npm_pkg {
        return false;
    }
    let env_pairs: Vec<(String, String)> = ctx
        .env
        .vars()
        .iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    let resolved_matches = resolve_names.iter().any(|candidate| {
        crate::detect::resolve_executable_in_env(candidate, &env_pairs, cfg!(windows))
            .and_then(|found| found.canonicalize().ok())
            .is_some_and(|found_canon| found_canon == canon)
    });
    resolved_matches
}

impl AcpDriver {
    /// Whether this ACP agent is in the verified pre-execution permission-gating allowlist AND
    /// uses its standard, uncustomized launch configuration bound to a verified installation
    /// (rejecting shell wrappers, symlinks to unrelated targets, custom binaries, custom args,
    /// and unresolved production defaults).
    fn is_verified_allowlist_agent(&self, ctx: &DriverContext) -> bool {
        let cfg = &ctx.instance.config;
        match &self.kind {
            DriverKind::Antigravity => {
                if cfg.get("args").is_some() {
                    return false;
                }
                match cfg.get("binary") {
                    Some(v) => v.as_str().is_some_and(|raw| {
                        is_verified_installed_binary(
                            Path::new(raw),
                            &["agy", "agy.exe", "antigravity-acp", "antigravity-acp.exe"],
                            &["agy", "antigravity-acp"],
                            ctx,
                            None,
                        )
                    }),
                    None => {
                        let resolved = super::antigravity_layout::program(ctx);
                        let p = Path::new(&resolved);
                        // Unresolved bare default (`antigravity-acp`) fails closed: production
                        // must prove a verified installed executable on disk.
                        p.is_absolute()
                            && is_verified_installed_binary(
                                p,
                                &["agy", "agy.exe", "antigravity-acp", "antigravity-acp.exe"],
                                &["agy", "antigravity-acp"],
                                ctx,
                                None,
                            )
                    }
                }
            }
            DriverKind::AcpRegistry(slug)
                if VERIFIED_ALLOWLIST_ACP_SLUGS.contains(&slug.as_str()) =>
            {
                let binary_ok = match cfg.get("binary") {
                    None => false,
                    Some(v) => v.as_str().is_some_and(|raw| {
                        is_verified_installed_binary(
                            Path::new(raw),
                            &["kimi", "kimi.exe"],
                            &["kimi"],
                            ctx,
                            Some("@moonshot-ai/kimi-code"),
                        )
                    }),
                };
                let args_ok = match cfg.get("args") {
                    None => true,
                    Some(v) => v.as_array().is_some_and(|arr| {
                        arr.is_empty() || (arr.len() == 1 && arr[0].as_str() == Some("acp"))
                    }),
                };
                binary_ok && args_ok
            }
            _ => false,
        }
    }
    /// `kind` should be [`DriverKind::Antigravity`] or [`DriverKind::AcpRegistry`]; any other
    /// kind reports no structured turns.
    pub fn new(kind: DriverKind) -> Self {
        AcpDriver {
            health: HarnessDriver::new(HarnessSpec::for_driver(&kind)),
            kind,
            launcher: Arc::new(ProcessLauncher),
            limits: RpcLimits::default(),
            pool: Arc::new(ConnPool::default()),
            clock: Arc::new(crate::clock::SystemClock),
        }
    }

    /// Reads the usage cache's time from `clock` instead of the system clock, so a test can
    /// pass a reset without waiting for it.
    pub fn with_clock(mut self, clock: Arc<dyn crate::clock::Clock>) -> Self {
        self.clock = clock;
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

    /// Idle persistent agent processes held for reuse.
    pub fn idle_sessions(&self) -> usize {
        self.pool.idle_count()
    }

    /// The agent entrypoint. Registry agents require an absolute `config.binary` naming an
    /// existing file; Antigravity uses the same binary candidates as CLI detection.
    fn program(&self, ctx: &DriverContext) -> Result<String, ProviderError> {
        match &self.kind {
            DriverKind::Cursor => Ok(absolute_config_path(&ctx.instance, "binary")
                .unwrap_or_else(|| "cursor-agent".into())),
            DriverKind::Antigravity => Ok(antigravity_layout::program(ctx)),
            DriverKind::AcpRegistry(_) => absolute_config_path(&ctx.instance, "binary")
                .filter(|p| Path::new(p).is_file())
                .ok_or_else(|| {
                    ProviderError::unsupported(
                        "ACP registry instances require a validated absolute `config.binary`",
                    )
                }),
            other => Err(ProviderError::unsupported(format!(
                "`{other}` is not an ACP driver"
            ))),
        }
    }

    /// Optional `config.args`: plain strings passed after the entrypoint (e.g. `--acp`).
    fn args(ctx: &DriverContext) -> Result<Vec<String>, ProviderError> {
        let Some(v) = ctx.instance.config.get("args") else {
            return Ok(Vec::new());
        };
        let bad = || {
            ProviderError::unsupported(format!(
                "config.args must be at most {MAX_CONFIG_ARGS} plain strings"
            ))
        };
        let items = v.as_array().ok_or_else(bad)?;
        if items.len() > MAX_CONFIG_ARGS {
            return Err(bad());
        }
        items
            .iter()
            .map(|a| {
                a.as_str()
                    .filter(|s| !s.contains('\0') && s.len() <= 4096)
                    .map(str::to_owned)
                    .ok_or_else(bad)
            })
            .collect()
    }

    /// Quiet Tier-1 read. Antigravity: `agy usage --json` (cached unless `fresh`). Other agents:
    /// only when they advertise a quota extension method in `initialize`
    /// (`agentCapabilities._meta.quotaMethod`). No session is created; agents without the
    /// extension report `Unsupported` so Tier 2/3 stay active.
    fn read_usage(
        &self,
        ctx: &DriverContext,
        fresh: bool,
    ) -> Result<crate::usage::UsageSnapshot, ProviderError> {
        // Antigravity: `agy usage --json`. It has no way to name a folder, so it would answer
        // for this computer's account: never run for a separate account on 1.5.22+, which
        // falls back to "out until" from the errors its turns get.
        if self.kind == DriverKind::Antigravity {
            let launch = self.launch(ctx)?;
            if antigravity_layout::needs_file_sign_in(ctx, &launch.program) {
                return Err(ProviderError::unsupported(
                    "agy cannot report limits for a separate account",
                ));
            }
            if Path::new(&launch.program)
                .file_stem()
                .is_some_and(|name| name.eq_ignore_ascii_case("agy"))
            {
                return super::antigravity_limits::read_limits(
                    &super::antigravity_limits::AgyCall {
                        program: &launch.program,
                        env: &launch.env,
                        cwd: &launch.cwd,
                        agent_pids: &ctx.agent_pids,
                    },
                    self.clock.now_ms(),
                    &account_models(ctx),
                    fresh,
                );
            }
        }
        // Agents whose plan limits come from the tool's own stored sign-in, not ACP.
        if let DriverKind::AcpRegistry(slug) = &self.kind {
            let now = self.clock.now_ms();
            let home = |var: &str, fallback: &str| {
                ctx.env
                    .get(var)
                    .map(PathBuf::from)
                    .or_else(|| ctx.env.get("HOME").map(|h| Path::new(h).join(fallback)))
            };
            match slug.as_str() {
                "kimi-code" => {
                    let home = home("KIMI_CODE_HOME", ".kimi-code").ok_or_else(|| {
                        ProviderError::unsupported("Kimi's folder is unknown for this account")
                    })?;
                    return crate::plan_sources::kimi_plan(
                        &home,
                        now,
                        &crate::plan_sources::https_get,
                    );
                }
                "glm-acp-agent" => {
                    return crate::plan_sources::zai_plan(
                        ctx.env.get("Z_AI_API_KEY"),
                        home("XDG_CONFIG_HOME", ".config").as_deref(),
                        ctx.env.get("ACP_GLM_BASE_URL"),
                        now,
                        &crate::plan_sources::https_get,
                    );
                }
                _ => {}
            }
        }
        let cancel = crate::driver::TurnControl::new();
        let timeout = self.limits.request_timeout;
        self.with_agent(ctx, &cancel, |conn, init| {
            let Some(method) = crate::probers::acp_quota_method(init) else {
                return Err(ProviderError::unsupported(
                    "this ACP agent advertises no quiet quota query",
                ));
            };
            let result = match conn.call(&method, json!({}), timeout, &cancel) {
                Ok(v) => v,
                Err(CallError::Rpc(r)) if r.code == METHOD_NOT_FOUND => {
                    return Err(ProviderError::unsupported(
                        "this ACP agent advertises no quiet quota query",
                    ))
                }
                Err(CallError::Rpc(r)) => return Err(Self::rpc_failure(&r)),
                Err(e) => return Err(call_error(&method, e, conn)),
            };
            crate::probers::acp_quota_snapshot(&result, self.clock.now_ms())
        })
    }

    fn launch(&self, ctx: &DriverContext) -> Result<RpcLaunch, ProviderError> {
        let program = self.program(ctx)?;
        let mut env = match self.kind {
            DriverKind::Antigravity => antigravity_launch_env(ctx)?,
            _ => ctx.env.vars().clone(),
        };
        let tamma_args = (self.kind == DriverKind::Antigravity)
            .then(|| antigravity_layout::launch_args(ctx, &program))
            .flatten();
        if self.kind == DriverKind::Antigravity {
            // Updates happen only when the person asks, from Settings.
            antigravity_layout::agy_env(&mut env);
            // A separate account on 1.5.22+: its own folder, its own sign-in file, never the
            // keyring. Turns, checks and model lists all start here.
            if antigravity_layout::needs_file_sign_in(ctx, &program) {
                let folder = antigravity_layout::own_folder(ctx)
                    .filter(|_| tamma_args.is_some())
                    .ok_or_else(|| {
                        ProviderError::new(
                            ErrorKind::CannotRun,
                            "Tamma can't start this separate Antigravity account: its folder is \
                             unknown, or it has agy arguments of its own",
                        )
                    })?;
                antigravity_layout::own_sign_in_env(&mut env, &folder);
            }
        }
        Ok(RpcLaunch {
            args: if let Some(args) = tamma_args {
                args
            } else if self.kind == DriverKind::Cursor {
                vec!["acp".into()]
            } else {
                Self::args(ctx)?
            },
            program,
            env,
            cwd: ctx.cwd.clone().unwrap_or_else(|| ctx.profile_root.clone()),
            agent_pids: ctx.agent_pids.clone(),
        })
    }

    fn acquire(
        &self,
        ctx: &DriverContext,
        exec: &TurnExecutionContext,
    ) -> Result<(RpcConn, String), ProviderError> {
        // Also before a pooled process is reused: a quiet check may have started it without
        // sealing (#246), and a turn must not run on it before the folder is sealed.
        ProviderError::seal_before_launch(&ctx.agent_pids)?;
        let launch = self.launch(ctx)?;
        let slot = pool_slot(&ctx.instance, &launch);
        if let Some(conn) = self.pool.take(&slot, self.limits.idle_ttl) {
            return Ok((conn, slot));
        }
        // A separate account's logs as they are just before its process starts: only what that
        // process writes afterwards can confirm its sign-in.
        let proof = (self.kind == DriverKind::Antigravity
            && antigravity_layout::needs_file_sign_in(ctx, &launch.program))
        .then(|| antigravity_layout::own_folder(ctx))
        .flatten()
        .map(antigravity_layout::LogBaseline::before_launch);
        let mut conn = RpcConn::new(self.launcher.launch(&launch)?, true);
        conn.sign_in_proof = proof;
        conn.stderr_cli = StderrCli::of(&self.kind);
        let init = json!({
            "protocolVersion": ACP_PROTOCOL_VERSION,
            "clientCapabilities": {
                "fs": {"readTextFile": true, "writeTextFile": false},
                "terminal": false,
            },
            "clientInfo": {"name": "tamma-desktop", "version": env!("CARGO_PKG_VERSION")},
        });
        let v = conn
            .call(
                "initialize",
                init,
                self.limits.request_timeout,
                &exec.cancel,
            )
            .map_err(|e| call_error("initialize", e, &mut conn))?;
        let version = v.get("protocolVersion").and_then(Value::as_u64);
        if !version.is_some_and(|n| ACP_SUPPORTED_VERSIONS.contains(&n)) {
            conn.kill();
            return Err(ProviderError::unsupported(
                "the ACP agent speaks an incompatible protocol version",
            ));
        }
        if self.kind == DriverKind::Cursor {
            conn.call(
                "authenticate",
                json!({"methodId":"cursor_login"}),
                self.limits.request_timeout,
                &exec.cancel,
            )
            .map_err(|e| call_error("authenticate", e, &mut conn))?;
        }
        conn.agent = v;
        Ok((conn, slot))
    }

    /// For a process that still owes proof of its own sign-in ([`RpcConn::sign_in_proof`]):
    /// reads that process's own `agy` log. On failure the process is stopped.
    fn confirm_sign_in(conn: &mut RpcConn) -> Result<(), ProviderError> {
        let Some(baseline) = conn.sign_in_proof.clone() else {
            return Ok(());
        };
        match antigravity_layout::confirm_own_sign_in(
            &baseline,
            conn.pid(),
            antigravity_layout::LOG_CHECK_TIMEOUT,
        ) {
            Ok(()) => {
                conn.sign_in_proof = None;
                Ok(())
            }
            Err(e) => {
                conn.kill();
                Err(e)
            }
        }
    }

    fn rpc_failure(r: &crate::drivers::codex::RpcError) -> ProviderError {
        let mut e = classify_text(&r.detail());
        if r.code == AUTH_REQUIRED {
            e.kind = ErrorKind::AuthExpired;
        }
        e
    }

    /// A failed `session/prompt`: Antigravity's limit errors (message and `data`) first, so the
    /// account is known to be out until the reset time the error gives.
    fn prompt_failure(&self, r: &crate::drivers::codex::RpcError) -> ProviderError {
        if self.kind == DriverKind::Antigravity && r.code != AUTH_REQUIRED {
            if let Some(e) = antigravity_errors::limit_error(&r.detail(), wall_now()) {
                return e;
            }
        }
        Self::rpc_failure(r)
    }

    /// Creates or loads the native session; returns its id and any model Tamma actively selected
    /// for an unpinned Antigravity default session.
    fn open_session(
        &self,
        conn: &mut RpcConn,
        ctx: &DriverContext,
        req: &TurnRequest,
        cwd: &Path,
        exec: &TurnExecutionContext,
    ) -> Result<(String, Option<String>, Option<String>), ProviderError> {
        if req.allowed_tools.is_some() && !self.is_verified_allowlist_agent(ctx) {
            return Err(ProviderError::unsupported(format!(
                "`{}` is not in the verified ACP permission-gating allowlist for tool-restricted turns",
                self.kind,
            )));
        }
        let servers = if req.allowed_tools.is_some() {
            Vec::new()
        } else {
            let s = merge_servers(&ctx.mcp_servers, &req.mcp_servers);
            validate_servers(&s)?;
            s
        };
        let mcp = acp_mcp_servers(&servers);
        let cwd_s = cwd.to_string_lossy().into_owned();
        let model = (!req.model.is_empty())
            .then(|| safe_token("model", &req.model))
            .transpose()?;
        let call = |conn: &mut RpcConn, method: &str, params: Value| {
            conn.call(method, params, self.limits.request_timeout, &exec.cancel)
                .map_err(|e| match e {
                    crate::drivers::codex::CallError::Rpc(r) => Self::rpc_failure(&r),
                    other => call_error(method, other, conn),
                })
        };
        let resume = req
            .native_thread_id
            .as_deref()
            .map(|id| safe_token("native thread id", id))
            .transpose()?;
        let can_load = conn
            .agent
            .pointer("/agentCapabilities/loadSession")
            .and_then(Value::as_bool)
            == Some(true);
        let (session_id, opened, reused) = match resume {
            Some(id)
                if req.mcp_servers.is_empty()
                    && req.allowed_tools.is_none()
                    && conn.sessions.contains(id) =>
            {
                (id.to_owned(), Value::Null, true)
            }
            Some(id) if can_load => {
                let v = call(
                    conn,
                    "session/load",
                    json!({"sessionId": id, "cwd": cwd_s, "mcpServers": mcp}),
                )?;
                // History replayed by the load is not part of this turn.
                conn.discard_queued(|f| {
                    matches!(f, Frame::Notification { method, params }
                        if method == "session/update" && str_at(params, "sessionId") == Some(id))
                });
                (id.to_owned(), v, false)
            }
            // Without `loadSession` the portable handoff carries the context.
            _ => {
                let v = call(
                    conn,
                    "session/new",
                    json!({"cwd": cwd_s, "mcpServers": mcp}),
                )?;
                let id = str_at(&v, "sessionId")
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ProviderError::new(ErrorKind::Unknown, "session/new returned no session id")
                            .uncertain()
                    })?
                    .to_owned();
                (id, v, false)
            }
        };
        // A separate account's new process: its own log must say the sign-in came from the
        // account's file before anything is sent.
        Self::confirm_sign_in(conn)?;
        conn.sessions.insert(session_id.clone());
        let current = if reused {
            conn.session_models.get(&session_id).cloned()
        } else {
            conn.session_models.remove(&session_id);
            current_session_model(&opened)
        };
        let mut effective_model = current.clone();
        let mut launched_model = model.map(str::to_owned);
        if let Some(model) = model {
            if current.as_deref() != Some(model) {
                let set_reply = call(
                    conn,
                    "session/set_model",
                    json!({"sessionId": session_id, "modelId": model}),
                )
                .map_err(|e| {
                    if e.kind == ErrorKind::Unknown {
                        ProviderError::unsupported("the ACP agent rejected the requested model")
                    } else {
                        e
                    }
                })?;
                // Keep `launched_model` separate from provider-reported `effective_model`: an
                // empty `session/set_model` ack never promotes the requested name to reported.
                effective_model = current_session_model(&set_reply)
                    .or_else(|| str_at(&set_reply, "modelId").map(str::to_owned));
            }
        } else if self.kind == DriverKind::Antigravity {
            // When no model was pinned (e.g. reviewer failover with an empty model slot), avoid
            // agy's unbounded `-high`/`-xhigh` default thinking tier by preferring a lighter
            // `-low` (or `-medium`) sibling advertised in the session or account catalog.
            // Best-effort so an explicit pin or an older agy build without `session/set_model`
            // is never broken.
            if let Some(lighter) = antigravity_default_lighter_tier(&opened, &ctx.instance.models) {
                if let Ok(set_reply) = call(
                    conn,
                    "session/set_model",
                    json!({"sessionId": session_id, "modelId": lighter}),
                ) {
                    launched_model = Some(lighter);
                    effective_model = current_session_model(&set_reply)
                        .or_else(|| str_at(&set_reply, "modelId").map(str::to_owned));
                }
            }
        }
        // Mode enforcement on ALL restricted turns (fail closed on missing or unknown modes):
        // - Every restricted turn MUST report `modes.currentModeId`.
        // - Strictly read-only turns (no writes AND no shell/run) MUST enter an advertised
        //   read-only/`plan` mode; if none is advertised or `session/set_mode` fails, fail closed.
        // - Turns that allow shell execution or writes (`readRun` / writing steps) MUST run in the
        //   verified manual-approval mode (`default`):
        //   * If already in `default`, stay there.
        //   * If in a known switchable mode (`plan`, `read-only`, `readonly`, `auto`, `yolo`,
        //     `accept-edits`) AND `default` is advertised in `availableModes`, switch to `default`
        //     via `session/set_mode` (fail closed on error).
        //   * If `currentModeId` is missing, unknown, or `default` is not advertised, fail closed.
        if let Some(tools) = req.allowed_tools.as_deref() {
            let Some(current) = opened
                .pointer("/modes/currentModeId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                return Err(ProviderError::unsupported(format!(
                    "`{}` did not report a session mode (`modes.currentModeId`) for this restricted turn; failing closed",
                    self.kind,
                )));
            };
            if crate::tool_allowlist::is_strictly_read_only(tools) {
                let Some(mode_id) = advertised_read_only_mode(&opened) else {
                    return Err(ProviderError::unsupported(format!(
                        "`{}` did not advertise a read-only/plan mode for this strictly read-only turn",
                        self.kind,
                    )));
                };
                if current != mode_id.as_str() {
                    call(
                        conn,
                        "session/set_mode",
                        json!({"sessionId": session_id, "modeId": mode_id}),
                    )
                    .map_err(|e| {
                        ProviderError::unsupported(format!(
                            "`{}` failed to enter read-only/plan mode `{mode_id}`: {}",
                            self.kind, e.message,
                        ))
                    })?;
                }
            } else if current == "default" {
                // Already in verified manual-approval mode.
            } else if matches!(
                current,
                "plan" | "read-only" | "readonly" | "auto" | "yolo" | "accept-edits"
            ) {
                let has_default = opened
                    .pointer("/modes/availableModes")
                    .and_then(Value::as_array)
                    .is_some_and(|modes| {
                        modes
                            .iter()
                            .any(|m| m.get("id").and_then(Value::as_str) == Some("default"))
                    });
                if !has_default {
                    return Err(ProviderError::unsupported(format!(
                        "`{}` opened in mode `{current}` and does not advertise manual approval mode `default`; failing closed",
                        self.kind,
                    )));
                }
                call(
                    conn,
                    "session/set_mode",
                    json!({"sessionId": session_id, "modeId": "default"}),
                )
                .map_err(|e| {
                    ProviderError::unsupported(format!(
                        "`{}` failed to switch from `{current}` to manual approval mode `default`: {}",
                        self.kind, e.message,
                    ))
                })?;
            } else {
                return Err(ProviderError::unsupported(format!(
                    "`{}` opened in unknown mode `{current}` on a restricted turn (only verified manual approval mode `default` is accepted); failing closed",
                    self.kind,
                )));
            }
        }
        if let Some(m) = &effective_model {
            conn.session_models.insert(session_id.clone(), m.clone());
        } else {
            conn.session_models.remove(&session_id);
        }
        Ok((session_id, effective_model, launched_model))
    }

    #[allow(clippy::too_many_arguments)]
    fn answer_request(
        &self,
        conn: &mut RpcConn,
        st: &mut AcpTurn,
        cwd: &Path,
        id: &Value,
        method: &str,
        params: &Value,
        cancelling: bool,
        exec: &TurnExecutionContext,
        allowed_tools: Option<&[String]>,
    ) {
        match method {
            "session/request_permission" => {
                let tool = params.get("toolCall").unwrap_or(&Value::Null);
                let options = params.get("options").cloned().unwrap_or(Value::Null);
                let req = ApprovalRequest {
                    request_id: match id {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    },
                    // Mapped by the protocol's tool kind, never by the free-text title.
                    tool_name: crate::tool_actions::acp_tool_name(
                        str_at(tool, "kind"),
                        str_at(tool, "title"),
                    ),
                    input: acp_tool_input(tool),
                    tool_use_id: str_at(tool, "toolCallId").map(str::to_owned),
                    // Native option ids survive normalization: they are the only valid replies.
                    suggestions: Some(options.clone()),
                    tool_set: Some(crate::tool_actions::ToolSet::Acp),
                };
                crate::tool_actions::log_if_unknown(&self.kind.to_string(), &req);
                exec.sink
                    .on_event(TurnEvent::ApprovalRequested(req.clone()));
                let foreign = str_at(params, "sessionId").is_some_and(|s| s != st.session_id);
                let decision = if cancelling || foreign {
                    ApprovalDecision::deny("the turn is being cancelled")
                } else {
                    crate::tool_allowlist::decide(exec, allowed_tools, Some(cwd), &req)
                };
                if !cancelling && !foreign {
                    if let ApprovalDecision::Deny { reason } = &decision {
                        if let Some(call_id) = req.tool_use_id.as_deref().filter(|s| !s.is_empty())
                        {
                            st.denied_tool_calls
                                .insert(call_id.to_owned(), reason.clone());
                        }
                        if !reason.trim().is_empty() {
                            st.denied_reasons_since_prompt.push(reason.clone());
                        }
                    }
                }
                conn.respond(id, acp_permission_outcome(&options, &decision));
            }
            "fs/read_text_file" => {
                let path = str_at(params, "path").unwrap_or_default();
                let line = params.get("line").and_then(Value::as_u64);
                let limit = params.get("limit").and_then(Value::as_u64);
                let foreign = str_at(params, "sessionId").is_some_and(|s| s != st.session_id);
                let read_req = ApprovalRequest {
                    request_id: match id {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    },
                    tool_name: "read: fs/read_text_file".into(),
                    input: json!({ "path": path }),
                    tool_use_id: None,
                    suggestions: None,
                    tool_set: Some(crate::tool_actions::ToolSet::Acp),
                };
                exec.sink
                    .on_event(TurnEvent::ApprovalRequested(read_req.clone()));
                // Route every `fs/read_text_file` through the same allowlist + `exec.decide`
                // gate as other reads (including sensitive-file checks such as `.env` / secrets).
                let decision = if cancelling || foreign {
                    ApprovalDecision::deny("the turn is being cancelled")
                } else {
                    crate::tool_allowlist::decide(exec, allowed_tools, Some(cwd), &read_req)
                };
                if let ApprovalDecision::Deny { reason } = decision {
                    conn.respond_error(id, INVALID_PARAMS, &reason);
                    return;
                }
                match read_text_file_confined(cwd, path, line, limit) {
                    Ok(content) => {
                        conn.respond(id, json!({ "content": content }));
                    }
                    Err(e) => {
                        conn.respond_error(id, INVALID_PARAMS, &e.message);
                    }
                }
            }
            _ => {
                conn.respond_error(id, METHOD_NOT_FOUND, "not supported by this Tamma client");
            }
        }
    }

    /// Agents that report no per-turn usage over ACP (Antigravity, Kimi Code): read the tool's
    /// own session log (read-only) for this turn's counts and model.
    fn fill_from_session_log(
        &self,
        ctx: &DriverContext,
        session_id: &str,
        since_ms: i64,
        antigravity_baseline: Option<&(PathBuf, crate::antigravity_usage::TurnBaseline)>,
        outcome: &mut TurnOutcome,
    ) {
        if self.kind == DriverKind::Antigravity {
            // Without a baseline from before the turn, earlier calls could be counted again.
            let logged = antigravity_baseline.and_then(|(conversations, before)| {
                crate::antigravity_usage::session_turn_usage(conversations, session_id, before)
            });
            if let Some(logged) = logged {
                outcome.usage = logged.usage;
                outcome.usage_reported = Some(logged.reported);
                let mut tracker = crate::driver::TurnModelTracker::default();
                tracker.merge(outcome.model.as_deref(), &outcome.aux_models);
                tracker.merge(logged.model.as_deref(), &logged.aux_models);
                let (primary, aux) = tracker.finish();
                outcome.model = primary;
                outcome.aux_models = aux;
                outcome.model_usage = logged.model_usage;
                outcome.usage_from_session_log = true;
            }
            return;
        }
        let DriverKind::AcpRegistry(slug) = &self.kind else {
            return;
        };
        if slug != "kimi-code" && slug != "kimi" {
            return;
        }
        let home = ctx
            .env
            .get("KIMI_CODE_HOME")
            .or_else(|| ctx.env.get("KIMI_SHARE_DIR"))
            .map(PathBuf::from)
            .or_else(|| ctx.env.get("HOME").map(|h| Path::new(h).join(".kimi-code")));
        let Some(home) = home else { return };
        if let Some(logged) = crate::session_usage::kimi_turn_usage(&home, session_id, since_ms) {
            outcome.usage = logged.usage;
            outcome.usage_reported = Some(logged.reported);
            let mut tracker = crate::driver::TurnModelTracker::default();
            tracker.merge(outcome.model.as_deref(), &outcome.aux_models);
            tracker.merge(logged.model.as_deref(), &logged.aux_models);
            let (primary, aux) = tracker.finish();
            outcome.model = primary;
            outcome.aux_models = aux;
            outcome.model_usage = logged.model_usage;
            outcome.usage_from_session_log = true;
        }
    }

    /// Runs the prompt loop. Returns the result and whether `conn` is reusable.
    fn turn(
        &self,
        conn: &mut RpcConn,
        ctx: &DriverContext,
        req: &TurnRequest,
        exec: &TurnExecutionContext,
    ) -> (Result<TurnOutcome, ProviderError>, bool) {
        let started = Instant::now();
        let started_wall_ms = crate::clock::Clock::now_ms(&crate::clock::SystemClock);
        let cwd = ctx.cwd.clone().unwrap_or_else(|| ctx.profile_root.clone());
        if !cwd.is_absolute() {
            return (
                Err(ProviderError::unsupported(
                    "ACP sessions need an absolute workspace",
                )),
                true,
            );
        }
        let (session_id, effective_model, launched_model) =
            match self.open_session(conn, ctx, req, &cwd, exec) {
                Ok(triple) => triple,
                Err(e) => {
                    let reusable = conn.alive();
                    return (Err(e), reusable);
                }
            };
        exec.sink.on_event(TurnEvent::SessionStarted {
            native_thread_id: session_id.clone(),
        });
        let mut st = AcpTurn {
            session_id: session_id.clone(),
            ..AcpTurn::default()
        };
        // Where this `agy` keeps its session logs: they moved in 1.5.22.
        let conversations = (self.kind == DriverKind::Antigravity)
            .then(|| {
                antigravity_layout::conversations_dir(ctx, antigravity_layout::account_layout(ctx))
            })
            .flatten();
        // Antigravity's own session log, and its last step before this prompt.
        let session_log = conversations
            .as_deref()
            .and_then(|dir| antigravity_errors::SessionLog::locate(dir, &session_id))
            .and_then(|log| log.last_index().map(|i| (log, i)));
        // The calls already in that log, so the turn's own usage is exactly what it adds.
        let usage_baseline = conversations.and_then(|dir| {
            crate::antigravity_usage::session_baseline(&dir, &session_id).map(|b| (dir, b))
        });
        let prompt = |conn: &mut RpcConn, text: String| {
            conn.request(
                "session/prompt",
                json!({"sessionId": session_id, "prompt": [{"type": "text", "text": text}]}),
            )
        };
        let Some(mut prompt_id) = prompt(conn, prompt_text(req)) else {
            return (
                Err(call_error(
                    "session/prompt",
                    crate::drivers::codex::CallError::Closed,
                    conn,
                )),
                false,
            );
        };
        let mut queued_steer: Vec<String> = Vec::new();
        let mut cancelled_at: Option<Instant> = None;

        // Shared outcome builder used for BOTH completed turns and failed/cancelled turns so
        // Antigravity/Kimi session-log deltas and per-model counts are always collected once.
        let build_acp_outcome = |st: &AcpTurn| -> TurnOutcome {
            // Current-turn prompt evidence beats session config updates, which beat the
            // cached session model from an earlier turn.
            let authoritative = st
                .prompt_model
                .as_deref()
                .or(st.last_config_model.as_deref())
                .or(effective_model.as_deref());
            let mut tracker = crate::driver::TurnModelTracker::default();
            tracker.observe(authoritative);
            tracker.merge(st.models.primary.as_deref(), &st.models.aux);
            let (model, aux_models) = tracker.finish();
            let mut outcome = TurnOutcome {
                output: st.output.clone(),
                native_thread_id: Some(st.session_id.clone()),
                usage: st.usage(),
                reported_cost_micros: None,
                reported_cost_is_incremental: false,
                headers: Vec::new(),
                usage_id: None,
                model,
                launched_model: launched_model.clone(),
                aux_models,
                model_usage: st.model_usage(),
                usage_reported: st.reported().any().then(|| st.reported()),
                usage_from_session_log: false,
                single_request: false,
                tool_activity: false,
            };
            if !st.reported().any() {
                self.fill_from_session_log(
                    ctx,
                    &st.session_id,
                    started_wall_ms,
                    usage_baseline.as_ref(),
                    &mut outcome,
                );
            }
            outcome
        };
        let attach_acp_partial = |mut e: ProviderError, st: &AcpTurn| -> ProviderError {
            if e.partial_outcome.is_some() {
                return e;
            }
            let partial = build_acp_outcome(st);
            if partial.usage.total() > 0
                || partial.reported_cost_micros.is_some()
                || !partial.model_usage.is_empty()
            {
                e = e.with_partial_outcome(partial);
            }
            e
        };

        let result = loop {
            let now = Instant::now();
            if exec.cancel.is_cancelled() && cancelled_at.is_none() {
                conn.snapshot_descendants();
                conn.notify("session/cancel", json!({"sessionId": st.session_id}));
                cancelled_at = Some(now);
            }
            if let Some(at) = cancelled_at {
                if now.duration_since(at) >= self.limits.cancel_grace {
                    conn.kill();
                    return (Err(attach_acp_partial(cancelled(), &st)), false);
                }
            }
            if exec.turn_time(started) >= self.limits.turn_timeout {
                conn.kill();
                return (
                    Err(attach_acp_partial(
                        ProviderError::new(ErrorKind::Unavailable, "turn timed out").uncertain(),
                        &st,
                    )),
                    false,
                );
            }
            if cancelled_at.is_none() {
                while let Some(text) = exec.try_steer() {
                    queued_steer.push(text);
                }
            }
            let frame = match conn.read(POLL) {
                Ok(f) => f,
                Err(ReadErr::Timeout) => continue,
                Err(ReadErr::Closed) => {
                    let stderr = conn.kill_and_stderr();
                    if cancelled_at.is_some() {
                        return (Err(attach_acp_partial(cancelled(), &st)), false);
                    }
                    let limit = (self.kind == DriverKind::Antigravity)
                        .then(|| antigravity_errors::limit_error(&stderr, wall_now()))
                        .flatten();
                    let mut e = if let Some(limit) = limit {
                        limit
                    } else if stderr.trim().is_empty() {
                        ProviderError::new(ErrorKind::Unavailable, "the ACP agent exited mid-turn")
                    } else {
                        // Bare stderr: the CLI's own error lines only, never what its tools
                        // and test runs printed.
                        classify_cli_stderr(conn.stderr_cli, &stderr)
                    };
                    if e.kind == ErrorKind::Unknown {
                        e.kind = ErrorKind::Unavailable;
                    }
                    return (Err(attach_acp_partial(e.uncertain(), &st)), false);
                }
            };
            match frame {
                Frame::Notification { method, params } => {
                    if method == "session/update" {
                        st.on_update(&params, exec);
                    }
                }
                Frame::Request { id, method, params } => self.answer_request(
                    conn,
                    &mut st,
                    &cwd,
                    &id,
                    &method,
                    &params,
                    cancelled_at.is_some() || exec.cancel.is_cancelled(),
                    exec,
                    req.allowed_tools.as_deref(),
                ),
                Frame::Response { id, result } if id == prompt_id => {
                    let v = match result {
                        Ok(v) => v,
                        Err(r) => break Err(self.prompt_failure(&r)),
                    };
                    if let Some(meta) = v.get("_meta") {
                        for e in acp_rate_limit_events(meta) {
                            exec.sink.on_event(e);
                        }
                    }
                    if st.output.trim().is_empty() {
                        if let Some(text) = acp_prompt_result_text(&v) {
                            st.output.push_str(&text);
                            exec.sink.on_event(TurnEvent::TextDelta { text });
                        }
                    }
                    let resp_model = if let Some(m) = current_session_model(&v) {
                        st.prompt_model = Some(m.clone());
                        st.last_config_model = Some(m.clone());
                        st.models.observe(Some(&m));
                        Some(m)
                    } else if let Some(m) = str_at(&v, "model")
                        .or_else(|| str_at(&v, "modelId"))
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        st.prompt_model = Some(m.to_owned());
                        st.models.observe(Some(m));
                        Some(m.to_owned())
                    } else {
                        None
                    };
                    if let Some(u) = v.get("usage").filter(|u| has_token_counts(u)) {
                        let u_val = acp_usage(u);
                        let u_rep = acp_usage_reported(u);
                        st.prompt_usage = add_usage(st.prompt_usage, u_val);
                        st.prompt_reported = st.prompt_reported.union(u_rep);
                        let prompt_model = resp_model
                            .as_deref()
                            .or_else(|| str_at(u, "model"))
                            .or_else(|| str_at(u, "modelId"));
                        // Reconcile streamed per-model splits with the final `session/prompt`
                        // aggregate: when multiple model-tagged `usage_update` snapshots match
                        // (do not exceed) the aggregate, keep those per-model splits instead of
                        // collapsing the whole aggregate onto `prompt_model` or double-counting.
                        let streamed = std::mem::take(&mut st.streamed_model_usage);
                        let streamed_sum = streamed
                            .values()
                            .fold(TokenUsage::default(), |acc, (su, _)| add_usage(acc, *su));
                        let streamed_fits_aggregate = streamed_sum.total() > 0
                            && streamed_sum.input_tokens <= u_val.input_tokens
                            && streamed_sum.output_tokens <= u_val.output_tokens
                            && streamed_sum.cached_input_tokens <= u_val.cached_input_tokens
                            && streamed_sum.reasoning_tokens <= u_val.reasoning_tokens
                            && streamed_sum.cache_write_input_tokens
                                <= u_val.cache_write_input_tokens;
                        if (streamed.len() > 1 || prompt_model.is_none()) && streamed_fits_aggregate
                        {
                            for (model, (su, srep)) in streamed {
                                crate::driver::merge_model_usage(
                                    &mut st.prompt_model_usage,
                                    &model,
                                    su,
                                    srep.any().then_some(srep),
                                );
                            }
                        } else if let Some(m) = prompt_model {
                            crate::driver::merge_model_usage(
                                &mut st.prompt_model_usage,
                                m,
                                u_val,
                                u_rep.any().then_some(u_rep),
                            );
                        }
                    }
                    exec.sink.on_event(TurnEvent::UsageUpdated(st.usage()));
                    let stop = str_at(&v, "stopReason");
                    // Antigravity: `refusal` is its used-up quota; an `end_turn` whose last log
                    // step is a limit error is one too. Either way the error step (when there is
                    // one) says when the quota comes back.
                    if let Some((log, before)) =
                        session_log.as_ref().filter(|_| stop != Some("cancelled"))
                    {
                        let step = log.error_after(*before);
                        if stop == Some("refusal") {
                            break Err(antigravity_errors::refusal_error(
                                step.as_deref().unwrap_or_default(),
                                wall_now(),
                            ));
                        }
                        if let Some(e) = step
                            .as_deref()
                            .and_then(|t| antigravity_errors::limit_error(t, wall_now()))
                        {
                            break Err(e);
                        }
                    } else if stop == Some("refusal") && self.kind == DriverKind::Antigravity {
                        break Err(antigravity_errors::refusal_error("", wall_now()));
                    }
                    match stop {
                        Some("cancelled") => break Err(cancelled()),
                        Some("refusal") => {
                            break Err(ProviderError::new(
                                ErrorKind::Unknown,
                                "the ACP agent refused the request",
                            ))
                        }
                        // `end_turn`, `max_tokens`, `max_turn_requests`: the reply stands.
                        _ => {}
                    }
                    if cancelled_at.is_none() {
                        while let Some(text) = exec.try_steer() {
                            queued_steer.push(text);
                        }
                    }
                    if cancelled_at.is_some() {
                        break Ok(());
                    }
                    if queued_steer.is_empty() {
                        // Antigravity cancels its cascade immediately when a tool permission is
                        // denied, returning `stopReason: "end_turn"` with zero answer text. Give
                        // the session a bounded follow-up prompt so it can finish answering from
                        // the context it already has instead of returning an empty reply.
                        if self.kind == DriverKind::Antigravity
                            && !exec.cancel.is_cancelled()
                            && exec.turn_time(started) < self.limits.turn_timeout
                            && st.output.trim().is_empty()
                            && st.tool_failed_after_denial
                            && st.denial_continuations < MAX_DENIAL_CONTINUATIONS
                            && matches!(stop, None | Some("end_turn"))
                        {
                            st.denial_continuations += 1;
                            st.tool_failed_after_denial = false;
                            st.saw_message_chunks = false;
                            let reasons = std::mem::take(&mut st.denied_reasons_since_prompt);
                            let reason_note = reasons
                                .into_iter()
                                .find(|r| !r.trim().is_empty())
                                .map(|r| {
                                    format!(" ({})", tamma_core::redact::sanitize(r.trim(), 240))
                                })
                                .unwrap_or_default();
                            let follow_up = format!(
                                "Your previous tool call was denied{reason_note}. \
                                 Do not retry that tool call. Continue using only the inputs and \
                                 information you already have, and reply with your complete final \
                                 answer now."
                            );
                            match prompt(conn, follow_up) {
                                Some(id) => {
                                    prompt_id = id;
                                    continue;
                                }
                                None => break Ok(()),
                            }
                        }
                        break Ok(());
                    }
                    st.tool_failed_after_denial = false;
                    st.saw_message_chunks = false;
                    st.denied_reasons_since_prompt.clear();
                    let follow_up = std::mem::take(&mut queued_steer).join("\n\n");
                    if !st.output.is_empty() {
                        st.output.push_str("\n\n");
                    }
                    match prompt(conn, follow_up) {
                        Some(id) => prompt_id = id,
                        None => break Ok(()),
                    }
                }
                Frame::Response { .. } => {}
            }
        };
        if cancelled_at.is_some() || exec.cancel.is_cancelled() {
            conn.cleanup_live_descendants();
        }
        let outcome = result
            .map(|()| {
                let mut outcome = build_acp_outcome(&st);
                if outcome.usage_reported.is_none() {
                    outcome.usage_reported = Some(st.reported());
                }
                if let Some(latest) = st
                    .prompt_model
                    .as_ref()
                    .or(st.last_config_model.as_ref())
                    .or(outcome.model.as_ref())
                {
                    conn.session_models
                        .insert(st.session_id.clone(), latest.clone());
                }
                outcome
            })
            .map_err(|e| attach_acp_partial(e, &st));
        let reusable = conn.alive();
        (outcome, reusable)
    }

    fn run(
        &self,
        ctx: &DriverContext,
        req: &TurnRequest,
        exec: &TurnExecutionContext,
    ) -> Result<TurnOutcome, ProviderError> {
        if req.fork_session {
            return Err(ProviderError::unsupported(
                "native session fork is not supported by ACP agents",
            ));
        }
        // Identifiers and MCP specs are validated before any process is touched.
        if !req.model.is_empty() {
            safe_token("model", &req.model)?;
        }
        if let Some(id) = &req.native_thread_id {
            safe_token("native thread id", id)?;
        }
        validate_servers(&merge_servers(&ctx.mcp_servers, &req.mcp_servers))?;
        let (mut conn, slot) = self.acquire(ctx, exec)?;
        if let Some(pid) = conn.pid() {
            exec.record_agent_pid(pid);
        }
        let (result, reusable) = self.turn(&mut conn, ctx, req, exec);
        if reusable {
            self.pool.put(slot, conn);
        }
        result
    }
}

type TerminalAuth = (Vec<String>, BTreeMap<String, String>);

impl AcpDriver {
    /// Explicit foreground check after native sign-in. A fresh session checks credentials
    /// through the agent without sending a prompt or retaining the session.
    pub(crate) fn verify_session(&self, ctx: &DriverContext) -> Result<(), ProviderError> {
        let cancel = crate::driver::TurnControl::new();
        self.with_agent(ctx, &cancel, |conn, _| {
            self.check_session(conn, ctx, &cancel)
        })
    }

    fn check_session(
        &self,
        conn: &mut RpcConn,
        ctx: &DriverContext,
        cancel: &crate::driver::TurnControl,
    ) -> Result<(), ProviderError> {
        self.open_quiet_session(conn, ctx, cancel)?;
        Self::confirm_sign_in(conn)
    }

    /// `session/new` in the account's folder with no MCP servers, nothing prompted: the
    /// sign-in check and the model list both open one. Returns the session id and the answer.
    fn open_quiet_session(
        &self,
        conn: &mut RpcConn,
        ctx: &DriverContext,
        cancel: &crate::driver::TurnControl,
    ) -> Result<(String, Value), ProviderError> {
        let opened = conn
            .call(
                "session/new",
                json!({"cwd": ctx.profile_root, "mcpServers": []}),
                self.limits.request_timeout,
                cancel,
            )
            .map_err(|e| match e {
                CallError::Rpc(r) => Self::rpc_failure(&r),
                other => call_error("session/new", other, conn),
            })?;
        let session = str_at(&opened, "sessionId")
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ProviderError::new(ErrorKind::Unknown, "The agent did not open a session.")
            })?
            .to_owned();
        Ok((session, opened))
    }

    /// The models a fresh session advertises (`session/new` → `configOptions` or `models`).
    /// An agent that names fewer than two there may settle its catalog shortly after, in a
    /// `config_option_update`; that is awaited for [`RpcLimits::catalog_grace`]. The session
    /// is then deleted (or closed) when the agent can; nothing is prompted. An agent that
    /// opens the session and lists no model has no model list (`Unsupported`).
    fn session_models(
        &self,
        conn: &mut RpcConn,
        ctx: &DriverContext,
        cancel: &crate::driver::TurnControl,
    ) -> Result<Vec<String>, ProviderError> {
        let (session, opened) = self.open_quiet_session(conn, ctx, cancel)?;
        let models = Self::confirm_sign_in(conn).map(|()| {
            let models = crate::probers::acp_session_models(&opened);
            if models.len() > 1 {
                return models;
            }
            self.settled_models(conn, &session).unwrap_or(models)
        });
        conn.discard_queued(|f| {
            matches!(f, Frame::Notification { method, params }
                if method == "session/update" && str_at(params, "sessionId") == Some(&session))
        });
        // A failed sign-in proof has already stopped the process.
        if conn.alive() {
            self.end_session(conn, &session, cancel);
        }
        let models = models?;
        if models.is_empty() {
            return Err(ProviderError::unsupported(
                "the agent opened a session and listed no models",
            ));
        }
        Ok(models)
    }

    /// The catalog the last `config_option_update` for `session` gave within the grace
    /// (each replaces the whole option set); stops early at one that lists two or more. An
    /// update that lists no model (only a mode or thinking change) leaves the catalog as it was.
    fn settled_models(&self, conn: &mut RpcConn, session: &str) -> Option<Vec<String>> {
        let deadline = Instant::now() + self.limits.catalog_grace;
        let mut settled = None;
        while let Some(left) = deadline
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
        {
            let Ok(Frame::Notification { method, params }) = conn.read(left) else {
                // A timeout or a closed peer ends the wait; other frames are not ours.
                if !conn.alive() {
                    break;
                }
                continue;
            };
            let update = &params["update"];
            if method != "session/update"
                || str_at(&params, "sessionId") != Some(session)
                || update["sessionUpdate"] != "config_option_update"
            {
                continue;
            }
            let models = crate::probers::acp_session_models(update);
            if models.is_empty() {
                continue;
            }
            let done = models.len() > 1;
            settled = Some(models);
            if done {
                break;
            }
        }
        settled
    }

    /// Ends a session Tamma opened only to read it: `session/delete` when the agent offers
    /// it (so no empty session stays in its history), else `session/close`.
    fn end_session(&self, conn: &mut RpcConn, session: &str, cancel: &crate::driver::TurnControl) {
        let offers = |name: &str| {
            conn.agent
                .pointer(&format!("/agentCapabilities/sessionCapabilities/{name}"))
                .is_some_and(|v| !v.is_null())
        };
        let method = if offers("delete") {
            "session/delete"
        } else if offers("close") {
            "session/close"
        } else {
            return;
        };
        if conn
            .call(
                method,
                json!({"sessionId": session}),
                self.limits.request_timeout,
                cancel,
            )
            .is_err()
        {
            tracing::debug!(method, "the agent did not end the model-list session");
        }
    }

    /// Discover the vendor's terminal method only on explicit sign-in. The executable
    /// remains the configured agent. All arguments must also be safe Windows shim tokens.
    pub(crate) fn terminal_auth(
        &self,
        ctx: &DriverContext,
    ) -> Result<Option<TerminalAuth>, ProviderError> {
        self.with_agent(ctx, &crate::driver::TurnControl::new(), |_, init| {
            let Some(method) = init["authMethods"]
                .as_array()
                .and_then(|methods| methods.iter().find(|m| m["type"] == "terminal"))
            else {
                return Ok(None);
            };
            let mut args = Self::args(ctx)?;
            if let Some(raw) = method.get("args") {
                args.extend(
                    serde_json::from_value::<Vec<String>>(raw.clone()).map_err(|_| {
                        ProviderError::unsupported("Invalid terminal sign-in arguments")
                    })?,
                );
            }
            if args.len() > 32
                || args.iter().any(|a| {
                    a.len() > 256
                        || !a
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._:/@=-".contains(&b))
                })
            {
                return Err(ProviderError::unsupported(
                    "Unsupported terminal sign-in arguments",
                ));
            }
            let env = method
                .get("env")
                .map(|v| serde_json::from_value(v.clone()))
                .transpose()
                .map_err(|_| ProviderError::unsupported("Invalid terminal sign-in environment"))?
                .unwrap_or_default();
            Ok(Some((args, env)))
        })
    }

    /// Runs `f` on an initialized (pooled) agent connection without creating a session.
    fn with_agent<T>(
        &self,
        ctx: &DriverContext,
        cancel: &crate::driver::TurnControl,
        f: impl FnOnce(&mut RpcConn, &Value) -> Result<T, ProviderError>,
    ) -> Result<T, ProviderError> {
        let exec = TurnExecutionContext::default().with_control(cancel.clone());
        let (mut conn, slot) = self.acquire(ctx, &exec)?;
        let init = conn.agent.clone();
        let result = f(&mut conn, &init);
        if conn.alive() {
            self.pool.put(slot, conn);
        }
        result
    }
}

/// The account's model ids (its list and default model): what a turn can name.
fn account_models(ctx: &DriverContext) -> Vec<String> {
    let mut models = ctx.instance.models.clone();
    models.extend(ctx.instance.default_model.clone());
    models
}

/// A native read-only / plan mode id advertised by `session/new` or `session/load`
/// (`modes.availableModes`), if the agent offers one.
fn advertised_read_only_mode(opened: &Value) -> Option<String> {
    let modes = opened
        .pointer("/modes/availableModes")
        .and_then(Value::as_array)?;
    for preferred in ["read-only", "read_only", "readonly", "plan"] {
        if let Some(id) = modes
            .iter()
            .filter_map(|m| m.get("id").and_then(Value::as_str))
            .find(|id| id.eq_ignore_ascii_case(preferred))
        {
            return Some(id.to_owned());
        }
    }
    None
}

/// The currently active model reported by a `session/new` or `session/load` reply, checking both
/// the legacy `models.currentModelId` shape and the newer `configOptions` select entry.
fn current_session_model(opened: &Value) -> Option<String> {
    if let Some(id) = opened
        .pointer("/models/currentModelId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(id.to_owned());
    }
    opened
        .get("configOptions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|opt| {
            (opt["category"] == "model" || opt["id"] == "model")
                && opt.get("type").is_none_or(|t| t == "select")
        })
        .and_then(|opt| opt.get("currentValue").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// For an unpinned Antigravity turn whose session defaults to a `-high` or `-xhigh` thinking tier,
/// returns the lightest advertised sibling (`-low` first, else `-medium`) from the session reply
/// or the account catalog.
fn antigravity_default_lighter_tier(opened: &Value, instance_models: &[String]) -> Option<String> {
    let current = current_session_model(opened)?;
    let base = current
        .strip_suffix("-xhigh")
        .or_else(|| current.strip_suffix("-high"))?;
    if base.is_empty() {
        return None;
    }
    let advertised = crate::probers::acp_session_models(opened);
    for suffix in ["-low", "-medium"] {
        let candidate = format!("{base}{suffix}");
        if safe_token("model", &candidate).is_err() {
            continue;
        }
        let listed = advertised.iter().any(|m| m == &candidate)
            || instance_models.iter().any(|m| m == &candidate);
        if listed {
            return Some(candidate);
        }
    }
    None
}

impl ProviderDriver for AcpDriver {
    fn mcp_access(&self) -> crate::driver::McpAccess {
        crate::driver::McpAccess::HarnessConfig
    }

    fn capabilities(&self, ctx: &DriverContext) -> Capabilities {
        let mut c = Capabilities::none(Protocol::Acp);
        if !matches!(
            self.kind,
            DriverKind::Antigravity | DriverKind::AcpRegistry(_)
        ) {
            c.notes
                .push(format!("`{}` is not an ACP driver", self.kind));
            return c;
        }
        c.structured_turns = true;
        c.streaming = true;
        c.handoff_injection = true;
        c.native_resume = true;
        c.native_fork = false;
        c.native_rollback = false;
        c.cancellation = true;
        c.enforces_tool_allowlist = self.is_verified_allowlist_agent(ctx);
        c.asks_before_actions = c.enforces_tool_allowlist;
        if c.enforces_tool_allowlist {
            c.notes.push(
                "tool allowlist enforced via verified ACP session/request_permission + fs/read_text_file gate (and mandatory read-only/plan mode on strictly read-only turns)"
                    .into(),
            );
        } else {
            c.notes.push(
                "unverified ACP registry agent: enforces_tool_allowlist stays false (fail closed)"
                    .into(),
            );
        }
        c.notes
            .push("built-in web tools cannot be disabled via CLI flags on this transport".into());
        c.notes
            .push("transport: persistent ACP stdio (JSON-RPC 2.0)".into());
        c.notes
            .push("conversation rollback is not supported by ACP agents".into());
        if let Err(e) = self.program(ctx) {
            c.structured_turns = false;
            c.streaming = false;
            c.enforces_tool_allowlist = false;
            c.asks_before_actions = false;
            c.notes.push(e.message);
        }
        c
    }

    fn health(&self, ctx: &DriverContext) -> HealthReport {
        self.health.health(ctx)
    }

    /// Quiet Tier-1 probe (see [`AcpDriver::read_usage`]).
    fn probe_usage(
        &self,
        ctx: &DriverContext,
    ) -> Result<crate::usage::UsageSnapshot, ProviderError> {
        self.read_usage(ctx, false)
    }

    fn probe_usage_fresh(
        &self,
        ctx: &DriverContext,
    ) -> Result<crate::usage::UsageSnapshot, ProviderError> {
        self.read_usage(ctx, true)
    }

    /// Explicit catalog refresh: the models the agent advertises in `initialize`
    /// (`agentCapabilities._meta.models`), else those a fresh session advertises (see
    /// [`AcpDriver::session_models`]). Nothing is prompted.
    fn discover_models(&self, ctx: &DriverContext) -> Result<Vec<String>, ProviderError> {
        let launch = self.launch(ctx)?;
        // `agy models` has no way to name a folder: a separate account on 1.5.22+ lists the
        // models `initialize` advertises (or the built-in list) instead.
        if self.kind == DriverKind::Antigravity
            && !antigravity_layout::needs_file_sign_in(ctx, &launch.program)
            && Path::new(&launch.program)
                .file_stem()
                .is_some_and(|name| name.eq_ignore_ascii_case("agy"))
        {
            // agy models emits tab-separated IDs and display names.
            let result = crate::detect::run_probe_command(
                &launch.program,
                &["models".into()],
                &launch.env.into_iter().collect::<Vec<_>>(),
                Some(&launch.cwd),
                std::time::Duration::from_secs(10),
                &ctx.agent_pids,
            )
            .map_err(|_| ProviderError::new(ErrorKind::Unavailable, "could not start agy"))?;
            if result.success {
                let models: Vec<_> = result
                    .stdout
                    .lines()
                    .filter_map(|line| line.split_once('\t'))
                    .filter_map(|(id, _)| safe_token("model", id).ok().map(str::to_owned))
                    .collect();
                if !models.is_empty() {
                    return Ok(models);
                }
            }
        }
        let cancel = crate::driver::TurnControl::new();
        self.with_agent(
            ctx,
            &cancel,
            |conn, init| match crate::probers::acp_advertised_models(init) {
                Some(models) => Ok(models),
                None => self.session_models(conn, ctx, &cancel),
            },
        )
    }

    /// ACP sign-in: the agent's own `authenticate` flow with the first advertised auth method
    /// (or `config.auth_method`). The agent opens its official sign-in; Tamma never sees tokens.
    fn login(
        &self,
        ctx: &DriverContext,
        cancel: &crate::driver::TurnControl,
        progress: &dyn Fn(crate::setup::LoginProgress),
    ) -> Result<crate::setup::LoginOutcome, ProviderError> {
        // A separate account on agy 1.5.22+ signs in with a code pasted in Settings
        // (`antigravity_login`), never through the agent.
        if self.kind == DriverKind::Antigravity
            && antigravity_layout::account_needs_file_sign_in(ctx)
        {
            return Err(ProviderError::unsupported(
                "sign in to this account with the code from the Google page, in Settings",
            ));
        }
        self.with_agent(ctx, cancel, |conn, init| {
            let methods: Vec<String> = init
                .get("authMethods")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter(|m| {
                            matches!(m.get("type").and_then(Value::as_str), None | Some("agent"))
                        })
                        .filter_map(|m| m.get("id").and_then(Value::as_str))
                        .filter(|id| safe_token("auth method", id).is_ok())
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            if methods.is_empty() {
                if init["authMethods"]
                    .as_array()
                    .is_some_and(|a| !a.is_empty())
                {
                    return Err(ProviderError::unsupported(
                        "Use the agent’s native sign-in.",
                    ));
                }
                if matches!(self.kind, DriverKind::AcpRegistry(_)) {
                    self.check_session(conn, ctx, cancel)?;
                }
                return Ok(crate::setup::LoginOutcome {
                    verified: true,
                    detail: "the agent requires no sign-in".into(),
                    models: Vec::new(),
                });
            }
            let chosen = ctx
                .instance
                .config
                .get("auth_method")
                .and_then(Value::as_str)
                .filter(|m| methods.iter().any(|x| x == m))
                .map_or_else(|| methods[0].clone(), str::to_owned);
            progress(crate::setup::LoginProgress {
                message: Some(format!(
                    "the agent is running its `{chosen}` sign-in; finish it in the window it opened"
                )),
                ..crate::setup::LoginProgress::default()
            });
            match conn.call(
                "authenticate",
                json!({"methodId": chosen}),
                crate::setup::LOGIN_TIMEOUT,
                cancel,
            ) {
                Ok(_) => Ok(crate::setup::LoginOutcome {
                    verified: true,
                    detail: "signed in through the agent's authenticate flow".into(),
                    models: Vec::new(),
                }),
                Err(CallError::Rpc(r)) => {
                    let mut e = Self::rpc_failure(&r);
                    if e.kind == ErrorKind::Unknown {
                        e.kind = ErrorKind::AuthExpired;
                    }
                    Err(e)
                }
                Err(e) => Err(call_error("authenticate", e, conn)),
            }
        })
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
        if req.allowed_tools.is_some() && !self.is_verified_allowlist_agent(ctx) {
            return finish_turn(
                exec,
                Err(ProviderError::unsupported(format!(
                    "`{}` is not in the verified ACP permission-gating allowlist for tool-restricted turns",
                    self.kind,
                ))),
            );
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
        let result = self.run(ctx, req, exec);
        finish_turn(exec, result)
    }

    fn rollback_session(
        &self,
        _ctx: &DriverContext,
        _native_thread_id: &str,
        _turns: u32,
    ) -> Result<(), ProviderError> {
        Err(ProviderError::unsupported(
            "ACP agents cannot roll back their conversation",
        ))
    }
}

#[cfg(test)]
mod update_tests;
