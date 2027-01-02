//! The provider driver contract (D3-2 AC1).
//!
//! A [`ProviderDriver`] runs inside an already-verified instance context (isolated launch env
//! and profile). It describes its [`Capabilities`] up front, normalizes every native failure into
//! the [`ErrorKind`] taxonomy at the integration boundary, and keeps native session handles
//! opaque. Quiet operations (`health`, `probe_usage`) never start a model session, invoke hooks,
//! open a login browser or create a paid turn.

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

use serde::{Deserialize, Serialize};

use crate::handoff::ContextHandoff;
use crate::launch_env::LaunchEnv;
use crate::registry::ProviderInstance;
use crate::usage::{UsageSnapshot, WindowKind};
use tamma_decide::matrix::InheritedEnv;

/// Normalized error taxonomy. Error *text* never drives routing; this kind does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// A plan/session/weekly quota is exhausted (optionally window-qualified).
    QuotaExhausted,
    /// Short-term rate limiting (transient).
    RateLimited,
    /// The account must sign in again.
    AuthExpired,
    /// Transport / process / service unavailable (transient).
    Unavailable,
    /// The request does not fit the model's context window.
    ContextOverflow,
    /// The provider refused the request itself as malformed (HTTP 400/422): another account
    /// would refuse the same request, so it never goes to the next one.
    InvalidRequest,
    /// A provider-side or local spend cap refused the request.
    BudgetExceeded,
    /// The driver does not support the requested operation (no effect happened).
    Unsupported,
    /// The operation was cancelled by the operator.
    Cancelled,
    /// This account's setup cannot run with the installed tool, so nothing was started (e.g. a
    /// separate Antigravity account on an `agy` that shares one sign-in). Not a sign-in
    /// problem: the account is set aside, with [`ProviderError::code`] saying why.
    CannotRun,
    /// The account cannot serve the model the turn asked for ("model is unavailable", "model
    /// not found", HTTP 404): another model or account takes the work, and this account's
    /// model is set aside for a while ([`crate::usage::UsageState::model_unavailable`]).
    ModelUnavailable,
    /// The disk ran out of space ("No space left on device", ENOSPC): the typed
    /// [`tamma_core::disk_full::OUTCOME`]. Another account would hit the same disk, so the work
    /// never moves on by itself; the turn stops and offers the cleanup
    /// ([`tamma_core::disk_full::CLEANUP_ACTION`]).
    DiskFull,
    Unknown,
}

impl ErrorKind {
    pub fn is_transient(self) -> bool {
        matches!(self, ErrorKind::RateLimited | ErrorKind::Unavailable)
    }

    /// The account stopped for a reason another account does not share: the work moves on and
    /// continues there, even when tools already ran (the next account is told what was done).
    pub fn hands_over_mid_work(self) -> bool {
        matches!(
            self,
            ErrorKind::QuotaExhausted | ErrorKind::ModelUnavailable
        )
    }
}

impl ProviderError {
    /// [`ErrorKind::hands_over_mid_work`], or Tamma stopped the turn because its tool did not
    /// ask: the work so far is kept and another account goes on with it.
    pub fn hands_over_mid_work(&self) -> bool {
        self.kind.hands_over_mid_work() || self.code == Some(ReasonCode::ClaudeCodeDidNotAsk)
    }
}

/// A stable reason the app translates for an error, as its wire code (e.g. `agy_sign_in_unconfirmed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasonCode {
    /// A separate Antigravity account whose own sign-in could not be confirmed before a prompt.
    AgySignInUnconfirmed,
    /// On Windows, a message with a line break can't go through the tool's `.cmd` file
    /// ([`crate::detect::MULTILINE_THROUGH_BATCH`]).
    MultilineThroughBatchShim,
    /// The account's tool refused the turn because a payment is past due ("Claude Code can't
    /// use your Claude subscription, usually because a payment is past due"). The account is
    /// set aside ([`ErrorKind::CannotRun`]) and the next one takes the work.
    BillingPastDue,
    /// The account's tool refused the turn because its subscription or plan can't be used
    /// (expired, cancelled, a deactivated workspace or organization). Set aside like
    /// [`Self::BillingPastDue`].
    SubscriptionUnusable,
    /// The account's tool is not signed in ([`ErrorKind::AuthExpired`]).
    NotSignedIn,
    /// The account's sign-in expired or was revoked ([`ErrorKind::AuthExpired`]).
    SignInExpired,
    /// The installed Claude Code is too old for Tamma's approvals ([`ErrorKind::CannotRun`]).
    ClaudeCodeOutdated,
    /// A setting on this computer keeps Claude Code from asking Tamma first
    /// ([`ErrorKind::CannotRun`]).
    ClaudeCodeManaged,
    /// Claude Code (or its SDK bridge) did not say which settings it runs with
    /// ([`ErrorKind::CannotRun`]).
    ClaudeCodeNoAnswer,
    /// Claude Code used a tool without asking Tamma: the turn was stopped
    /// ([`ErrorKind::CannotRun`]).
    ClaudeCodeDidNotAsk,
    /// The tool was not started because of an entry in its own files. The next account takes the turn; this one is not set aside.
    OwnToolSettings,
    /// The provider completed a turn with an empty reply (no text and no tool activity).
    EmptyReply,
    /// A code from a newer build.
    #[serde(other)]
    Other,
}

impl ReasonCode {
    pub fn as_str(self) -> &'static str {
        match self {
            ReasonCode::AgySignInUnconfirmed => "agy_sign_in_unconfirmed",
            ReasonCode::MultilineThroughBatchShim => "multiline_through_batch_shim",
            ReasonCode::BillingPastDue => "billing_past_due",
            ReasonCode::SubscriptionUnusable => "subscription_unusable",
            ReasonCode::NotSignedIn => "not_signed_in",
            ReasonCode::SignInExpired => "sign_in_expired",
            ReasonCode::ClaudeCodeOutdated => "claude_code_outdated",
            ReasonCode::ClaudeCodeManaged => "claude_code_managed",
            ReasonCode::ClaudeCodeNoAnswer => "claude_code_no_answer",
            ReasonCode::ClaudeCodeDidNotAsk => "claude_code_did_not_ask",
            ReasonCode::OwnToolSettings => "own_tool_settings",
            ReasonCode::EmptyReply => "empty_reply",
            ReasonCode::Other => "other",
        }
    }
}

/// Whether a set-aside code (`UsageState::cannot_run`) is the account's own billing refusal.
/// A quiet usage check or a setup check that finds the tool installed does not lift it: the
/// tool would refuse the next turn the same way. A sign-in, a changed account or a restart
/// does.
pub fn is_billing_refusal(code: &str) -> bool {
    code == ReasonCode::BillingPastDue.as_str() || code == ReasonCode::SubscriptionUnusable.as_str()
}

/// Whether a set-aside code is a refusal of Claude Code's own approvals. A quiet usage or setup
/// check does not lift it: only another installed tool ([`ProviderDriver::installed_tool`]) or
/// the person's own check does.
pub fn is_approvals_refusal(code: &str) -> bool {
    [
        ReasonCode::ClaudeCodeOutdated,
        ReasonCode::ClaudeCodeManaged,
        ReasonCode::ClaudeCodeNoAnswer,
        ReasonCode::ClaudeCodeDidNotAsk,
    ]
    .iter()
    .any(|c| c.as_str() == code)
}

/// A normalized driver failure.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderError {
    pub kind: ErrorKind,
    /// Redacted, bounded diagnostic text.
    pub message: String,
    #[serde(default)]
    pub window_id: Option<String>,
    #[serde(default)]
    pub window_kind: Option<WindowKind>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub resets_at_ms: Option<i64>,
    #[serde(default)]
    pub retry_after_ms: Option<i64>,
    /// How trustworthy `resets_at_ms` is, when it was read from the error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_source: Option<crate::limits::ResetSource>,
    /// The native effect may or may not have happened (e.g. reply lost after send).
    #[serde(default)]
    pub outcome_uncertain: bool,
    /// A stable reason code the app translates, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<ReasonCode>,
    /// Partial turn usage/model/cost accumulated before a later step/round failed
    /// (for example round 1 of an HTTP tool loop succeeded and charged tokens, then
    /// round 2 returned HTTP 500). Carried into in-process failure settlement only;
    /// never serialized into `TurnFailed` or failure event payloads.
    #[serde(skip)]
    pub partial_outcome: Option<Box<TurnOutcome>>,
}

impl ProviderError {
    /// The pre-launch step every agent process and turn takes: seals an unattended data
    /// folder before anything runs ([`AgentPidRegistry::ensure_sealed`]); refuses on failure.
    ///
    /// [`AgentPidRegistry::ensure_sealed`]: tamma_core::agent_pids::AgentPidRegistry::ensure_sealed
    pub fn seal_before_launch(
        pids: &tamma_core::agent_pids::AgentPidRegistry,
    ) -> Result<(), ProviderError> {
        pids.ensure_sealed().map_err(|e| {
            ProviderError::new(
                ErrorKind::Unavailable,
                format!("cannot close unattended setup before starting an agent: {e}"),
            )
        })
    }

    pub fn new(kind: ErrorKind, message: impl AsRef<str>) -> Self {
        ProviderError {
            kind,
            message: tamma_core::redact::sanitize(message.as_ref(), 1024),
            window_id: None,
            window_kind: None,
            model: None,
            resets_at_ms: None,
            retry_after_ms: None,
            reset_source: None,
            outcome_uncertain: false,
            code: None,
            partial_outcome: None,
        }
    }

    /// Attaches partial usage/model/cost observed before this error occurred so failure
    /// settlement records what was actually spent.
    pub fn with_partial_outcome(mut self, outcome: TurnOutcome) -> Self {
        self.partial_outcome = Some(Box::new(outcome));
        self
    }

    /// The account's own tool refused the turn for its billing or sign-in
    /// ([`crate::drivers::harness::account_refusal`]): billing → [`ErrorKind::CannotRun`],
    /// sign-in → [`ErrorKind::AuthExpired`], with the code saying which.
    pub fn refused(code: ReasonCode, message: impl AsRef<str>) -> Self {
        let kind = match code {
            ReasonCode::NotSignedIn | ReasonCode::SignInExpired => ErrorKind::AuthExpired,
            _ => ErrorKind::CannotRun,
        };
        Self::new(kind, message).with_code(code)
    }

    /// Adds a stable reason code the app translates.
    pub fn with_code(mut self, code: ReasonCode) -> Self {
        self.code = Some(code);
        self
    }

    /// Fills the reset time of a limit error from its raw text and response headers (headers
    /// win; an existing reset time is kept). Other kinds are returned unchanged.
    pub fn with_reset_from(
        mut self,
        text: &str,
        headers: &[(String, String)],
        now_ms: i64,
    ) -> Self {
        if !matches!(
            self.kind,
            ErrorKind::QuotaExhausted | ErrorKind::RateLimited
        ) || self.resets_at_ms.is_some()
        {
            return self;
        }
        if let Some(at) = crate::limits::reset_from_headers(headers, now_ms) {
            self.resets_at_ms = Some(at);
            self.reset_source = Some(crate::limits::ResetSource::Exact);
        } else if let Some(hint) = crate::limits::reset_from_text(text, now_ms) {
            self.resets_at_ms = hint.resets_at_ms;
            self.reset_source = Some(hint.source);
        }
        self
    }

    pub fn unsupported(what: impl AsRef<str>) -> Self {
        Self::new(ErrorKind::Unsupported, what)
    }

    /// A quota error qualified by window.
    pub fn quota(window_id: &str, kind: WindowKind, resets_at_ms: Option<i64>) -> Self {
        let mut e = Self::new(
            ErrorKind::QuotaExhausted,
            format!("{window_id} quota exhausted"),
        );
        e.window_id = Some(window_id.to_owned());
        e.window_kind = Some(kind);
        e.resets_at_ms = resets_at_ms;
        e
    }

    pub fn uncertain(mut self) -> Self {
        self.outcome_uncertain = true;
        self
    }

    /// A short-lived sign-in token expired; the tool renews it the next time it runs. Not a
    /// signed-out account: last-good readings stay, marked stale.
    pub fn token_lapsed(tool: &str) -> Self {
        Self::new(
            ErrorKind::Unavailable,
            format!("{TOKEN_LAPSED}: {tool} renews it the next time it runs"),
        )
    }

    pub fn is_token_lapsed(&self) -> bool {
        self.kind == ErrorKind::Unavailable && self.message.starts_with(TOKEN_LAPSED)
    }
}

/// Message prefix of [`ProviderError::token_lapsed`].
pub const TOKEN_LAPSED: &str = "sign-in token lapsed";

impl std::fmt::Display for ProviderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)
    }
}

/// Wire protocol the adapter speaks to its harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    /// Official CLI structured (JSON / JSONL) output.
    CliStructured,
    /// Official app-server JSON-RPC.
    AppServerRpc,
    /// Agent Client Protocol over stdio.
    Acp,
    /// Direct HTTP API.
    Http,
    /// Deterministic scripted shim (tests and simulations).
    Scripted,
}

/// Per-instance, per-installed-runtime capability snapshot. Unsupported operations fail before
/// any effect.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Capabilities {
    pub protocol: Protocol,
    pub structured_turns: bool,
    pub model_discovery: bool,
    pub streaming: bool,
    pub usage_probe: bool,
    pub handoff_injection: bool,
    pub native_resume: bool,
    pub native_fork: bool,
    pub native_rollback: bool,
    pub cancellation: bool,
    pub reset_credits: bool,
    pub quiet_health: bool,
    /// Turns carrying [`TurnRequest::allowed_tools`] are genuinely restricted to that tool set
    /// (enforced by the harness itself, not merely requested in the prompt). A driver that
    /// reports `false` fails a tool-restricted turn closed before any effect.
    #[serde(default)]
    pub enforces_tool_allowlist: bool,
    /// Tool-allowlist enforcement holds only for an **empty** allowlist: the transport runs no
    /// local tools at all (direct HTTP APIs), so it cannot grant a named harness tool.
    #[serde(default)]
    pub tool_allowlist_empty_only: bool,
    /// Tool-allowlist enforcement holds only when `allowed_tools` permits reads: harnesses whose
    /// approval policy (e.g. Codex `untrusted`) still allow built-in safe read-only commands
    /// without an approval RPC cannot guarantee zero-tool (`allowed_tools: []`) enforcement.
    #[serde(default)]
    pub tool_allowlist_requires_read: bool,
    /// Turns carrying [`TurnRequest::max_turns`] stop after that many model turns (agentic
    /// steps). A driver that reports `false` fails a turn-budgeted turn closed before any effect.
    #[serde(default)]
    pub enforces_max_turns: bool,
    /// The driver wraps every agent shell command it runs in Tamma's verified OS sandbox when
    /// one is active for the turn (`CLAUDE_CODE_SHELL_PREFIX` for Claude Code `stream_json`).
    /// Drivers that report `false` (Codex, ACP without client terminal, etc.) keep
    /// `sandbox_verified = false` (strict fail-closed).
    #[serde(default)]
    pub supports_command_sandbox: bool,
    /// Whether this driver, in the transport/mode it will actually start in, asks Tamma for
    /// approval before executing commands or file edits. Defaults to `false` (unknown = no).
    #[serde(default)]
    pub asks_before_actions: bool,
    /// Whether this driver can disable its built-in web search/fetch tools for restricted steps
    /// whose `allowed_tools` omits web tools. Defaults to `false` (unknown = cannot disable).
    #[serde(default)]
    pub disables_builtin_web_tools: bool,
    /// Human-readable notes (version gates, unsupported reasons).
    #[serde(default)]
    pub notes: Vec<String>,
}

impl Capabilities {
    pub fn none(protocol: Protocol) -> Self {
        Capabilities {
            protocol,
            structured_turns: false,
            model_discovery: false,
            streaming: false,
            usage_probe: false,
            handoff_injection: false,
            native_resume: false,
            native_fork: false,
            native_rollback: false,
            cancellation: false,
            reset_credits: false,
            quiet_health: true,
            enforces_tool_allowlist: false,
            tool_allowlist_empty_only: false,
            tool_allowlist_requires_read: false,
            enforces_max_turns: false,
            supports_command_sandbox: false,
            asks_before_actions: false,
            disables_builtin_web_tools: false,
            notes: Vec::new(),
        }
    }

    /// Whether this driver can genuinely enforce the given turn restrictions.
    ///
    /// Only `allowed_tools` participates in account selection: `max_turns` never excludes a
    /// driver or account (drivers that enforce `max_turns` natively apply it when present;
    /// others run with no turn limit, and the hub logs a WARN when one was set).
    pub fn satisfies(&self, allowed_tools: Option<&[String]>) -> bool {
        self.satisfies_request(allowed_tools, false)
    }

    /// Whether this driver can genuinely enforce `allowed_tools`, and when
    /// `require_builtin_web_disabled` is set and `allowed_tools` omits web tools, also disable its
    /// built-in web tools before the turn starts.
    pub fn satisfies_request(
        &self,
        allowed_tools: Option<&[String]>,
        require_builtin_web_disabled: bool,
    ) -> bool {
        match allowed_tools {
            None => true,
            Some(tools) => {
                let web_ok = !require_builtin_web_disabled
                    || crate::tool_allowlist::allows_web_tools(tools)
                    || self.disables_builtin_web_tools;
                self.enforces_tool_allowlist
                    && (tools.is_empty() || !self.tool_allowlist_empty_only)
                    && (!self.tool_allowlist_requires_read
                        || crate::tool_allowlist::allows_full_read_set(tools))
                    && web_ok
            }
        }
    }
}

/// Upper bound on [`TurnRequest::allowed_tools`] entries.
pub const MAX_ALLOWED_TOOLS: usize = 64;
/// Upper bound on one allowlisted tool name.
pub const MAX_TOOL_NAME_BYTES: usize = 128;

/// Validates turn restrictions: `max_turns` must be `>= 1`; the allowlist holds at most
/// [`MAX_ALLOWED_TOOLS`] non-empty names of at most [`MAX_TOOL_NAME_BYTES`] bytes made of
/// `[A-Za-z0-9_.:*-]` (tool names reach harness option parsers, so nothing else is accepted).
pub fn validate_restrictions(
    allowed_tools: Option<&[String]>,
    max_turns: Option<u16>,
) -> Result<(), ProviderError> {
    if max_turns == Some(0) {
        return Err(ProviderError::new(
            ErrorKind::Unsupported,
            "max_turns must be at least 1",
        ));
    }
    if let Some(tools) = allowed_tools {
        if tools.len() > MAX_ALLOWED_TOOLS {
            return Err(ProviderError::unsupported(
                "allowed_tools has too many entries",
            ));
        }
        if tools.iter().any(|t| !valid_tool_name(t)) {
            return Err(ProviderError::unsupported(
                "allowed_tools entries must be 1-128 bytes of [A-Za-z0-9_.:*-]",
            ));
        }
    }
    Ok(())
}

/// One allowlisted tool name (see [`validate_restrictions`]).
pub fn valid_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_TOOL_NAME_BYTES
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:*-".contains(&b))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthStatus {
    Healthy,
    Degraded,
    Unavailable,
    Unknown,
}

/// Quiet health report: version/protocol only, never a session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HealthReport {
    pub status: HealthStatus,
    #[serde(default)]
    pub version: Option<String>,
    pub detail: String,
}

/// Verified instance context handed to every driver call.
#[derive(Debug, Clone)]
pub struct DriverContext {
    pub instance: ProviderInstance,
    pub env: LaunchEnv,
    pub profile_root: PathBuf,
    /// Working directory for the harness (the workflow's worktree when known).
    pub cwd: Option<PathBuf>,
    /// Instance-level MCP servers (e.g. `tamma mcp`) injected into every session through an
    /// isolated, per-session config file — never through the user's global harness config.
    pub mcp_servers: Vec<McpServerSpec>,
    /// Registry tracking spawned provider child PIDs for this daemon instance.
    pub agent_pids: tamma_core::agent_pids::AgentPidRegistry,
    /// `TAMMA_SANDBOX_WRITE_ROOTS` for this turn, resolved and checked by the hub
    /// ([`tamma_core::sandbox_write_roots`]); empty when unset. A driver with a sandbox of its
    /// own passes them on as the only extra folders it may write (Codex: its `workspace-write`
    /// sandbox's writable roots).
    pub sandbox_write_roots: Vec<PathBuf>,
    /// Folders outside [`Self::cwd`] the turn may read
    /// ([`crate::approvals::ReadPolicy::read_roots`]), for a driver that keeps other folders closed.
    pub read_roots: Vec<PathBuf>,
    /// The automation dial, for a driver that can't ask during the turn.
    pub dial: Option<u8>,
}

/// A stdio MCP server Tamma injects into a harness session.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerSpec {
    /// Server name as the harness sees it (a plain token).
    pub name: String,
    /// Executable (absolute path, or a name resolved on the isolated `PATH`).
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Extra environment for the server process. Never carries credentials.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

impl std::fmt::Debug for McpServerSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpServerSpec")
            .field("name", &self.name)
            .field("command", &self.command)
            .field("env_keys", &self.env.keys())
            .finish_non_exhaustive()
    }
}

impl McpServerSpec {
    pub fn new(name: impl Into<String>, command: impl Into<String>) -> Self {
        McpServerSpec {
            name: name.into(),
            command: command.into(),
            args: Vec::new(),
            env: BTreeMap::new(),
        }
    }

    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }
}

/// Reasoning options a person chose for one turn. Each field is the id of a choice the model
/// advertises through [`ProviderDriver::model_options`]; `None` keeps the tool's own default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnOptions {
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub fast_mode: Option<bool>,
}

impl TurnOptions {
    pub fn is_empty(&self) -> bool {
        self.reasoning_effort.is_none() && self.fast_mode.is_none()
    }
}

/// One option a model supports, as shown in the message box (`provider.account.list` →
/// `model_options`). `select` offers fixed choices (one may be the tool's default); `boolean`
/// is a switch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelOption {
    pub id: String,
    pub label: String,
    #[serde(rename = "type")]
    pub kind: ModelOptionKind,
    #[serde(default)]
    pub choices: Vec<ModelOptionChoice>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelOptionKind {
    Select,
    Boolean,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelOptionChoice {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub is_default: bool,
}

impl ModelOption {
    /// The choice ids a select offers, or on/off for a boolean.
    pub fn choice_ids(&self) -> Vec<&str> {
        match self.kind {
            ModelOptionKind::Select => self.choices.iter().map(|c| c.id.as_str()).collect(),
            ModelOptionKind::Boolean => vec!["true", "false"],
        }
    }
}

/// The reasoning options the account's driver can apply to `model` on a turn, in the order they
/// are shown. Empty when the model has none. Read from the instance's configuration only: no
/// driver is built, no process is started and no request is made, so `provider.account.list`
/// stays a cheap read even while a driver is busy.
pub fn model_options(
    kind: &crate::ids::DriverKind,
    config: &serde_json::Value,
    model: &str,
) -> Vec<ModelOption> {
    match kind {
        crate::ids::DriverKind::ClaudeAgent => crate::drivers::claude::model_options(config, model),
        crate::ids::DriverKind::Codex => crate::drivers::codex::model_options(model),
        crate::ids::DriverKind::OpenAiApi => crate::drivers::http_api::model_options(model),
        _ => Vec::new(),
    }
}

/// `Err(what)` when a chosen option is not one the model advertises, or picks a choice it
/// does not offer. The model's own list is the only source of truth.
pub fn check_turn_options(options: &TurnOptions, supported: &[ModelOption]) -> Result<(), String> {
    for (id, chosen) in [
        ("reasoning_effort", options.reasoning_effort.as_deref()),
        (
            "fast_mode",
            options.fast_mode.map(|b| if b { "true" } else { "false" }),
        ),
    ] {
        let Some(chosen) = chosen else { continue };
        let Some(option) = supported.iter().find(|o| o.id == id) else {
            return Err(format!("`{id}` is not an option of this model"));
        };
        if !option.choice_ids().contains(&chosen) {
            return Err(format!("`{chosen}` is not a `{id}` level of this model"));
        }
    }
    Ok(())
}

/// What a fallback model keeps of a turn's options: a chosen option the model advertises
/// (with that choice) stays; the rest is dropped and named. Never fails the turn.
pub fn trim_turn_options(
    options: &TurnOptions,
    supported: &[ModelOption],
    name_of: &dyn Fn(&str) -> String,
) -> (Option<TurnOptions>, Vec<String>) {
    // Each chosen option as `(id, the choice as the model lists it, whether it is a boolean)`.
    let chosen = [
        (
            "reasoning_effort",
            options.reasoning_effort.as_deref(),
            false,
        ),
        (
            "fast_mode",
            options.fast_mode.map(|b| if b { "true" } else { "false" }),
            true,
        ),
    ];
    let mut kept = TurnOptions::default();
    let mut dropped = Vec::new();
    for (id, value, boolean) in chosen
        .into_iter()
        .filter_map(|(id, v, b)| v.map(|v| (id, v, b)))
    {
        let keeps = supported
            .iter()
            .find(|o| o.id == id)
            .is_some_and(|o| o.choice_ids().contains(&value));
        if !keeps {
            dropped.push(name_of(id));
        } else if boolean {
            kept.fast_mode = Some(value == "true");
        } else {
            kept.reasoning_effort = Some(value.to_owned());
        }
    }
    (if kept.is_empty() { None } else { Some(kept) }, dropped)
}

/// One turn dispatch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnRequest {
    pub workflow_id: String,
    pub attempt_id: String,
    pub model: String,
    /// The user's original input, always carried separately from injected context.
    pub input: String,
    /// Context for missed runs (none when native coverage is complete).
    #[serde(default)]
    pub handoff: Option<ContextHandoff>,
    /// Opaque native thread to resume, when compatible.
    #[serde(default)]
    pub native_thread_id: Option<String>,
    #[serde(default)]
    pub max_output_tokens: Option<u64>,
    /// Per-turn MCP servers (merged after [`DriverContext::mcp_servers`]; a later name wins).
    #[serde(default)]
    pub mcp_servers: Vec<McpServerSpec>,
    /// Branch `native_thread_id` into a new native session instead of appending to it.
    #[serde(default)]
    pub fork_session: bool,
    /// Tool allowlist: `None` = unrestricted (a normal user turn); `Some(vec![])` = no tools at
    /// all; `Some(names)` = only these tools. A restriction, never a hint: drivers that cannot
    /// enforce it fail the turn closed with [`ErrorKind::Unsupported`] before any effect.
    #[serde(default)]
    pub allowed_tools: Option<Vec<String>>,
    /// Hard budget of model turns (agentic steps), `>= 1`. Same fail-closed contract.
    #[serde(default)]
    pub max_turns: Option<u16>,
    /// Reasoning options the person chose for this turn (see [`ProviderDriver::model_options`]).
    #[serde(default)]
    pub options: Option<TurnOptions>,
    /// The turn may start no native sub-agent (Claude's `Task` / `Agent`, Codex's collab
    /// agents): an Orchestrator turn, whose sub-agents run on threads of their own.
    #[serde(default)]
    pub no_native_agents: bool,
    /// The turn loads only Tamma's MCP servers ([`DriverContext::mcp_servers`] and
    /// [`Self::mcp_servers`]), none of the harness's own: a workflow stage (reviewer,
    /// implementer, ...), not the person's chat. The person's servers and connectors are theirs
    /// to use in their chat; a stage has no use for them, and a harness waits for each one to
    /// connect before the turn starts.
    #[serde(default)]
    pub own_mcp_only: bool,
    /// [`DriverContext::cwd`] is a private folder made for this attempt, not a project: nothing
    /// is approved ahead because it is there, no session is resumed or kept, and a harness with
    /// settings of its own loads none of the person's ([`crate::hub::TurnSpec::private_folder`]).
    #[serde(default)]
    pub private_folder: bool,
    /// Reading-only step whose shell commands must not write to the project folder.
    #[serde(default)]
    pub sandbox_read_only: bool,
    /// Turn requires a driver that asks Tamma before executing commands or file edits
    /// ([`Capabilities::asks_before_actions`]); drivers without an approval gate are never started.
    #[serde(default)]
    pub require_approval_gate: bool,
    /// When `allowed_tools` omits web tools, require a driver that disables its built-in web
    /// tools before the turn starts ([`Capabilities::disables_builtin_web_tools`]).
    #[serde(default)]
    pub require_builtin_web_disabled: bool,
    /// Turn asked for OS command sandboxing: fail closed if the hub's command sandbox is active
    /// and this driver supports confinement, yet policy/verification/launcher setup fails.
    #[serde(default)]
    pub require_command_sandbox: bool,
}

impl TurnRequest {
    /// A plain turn with no handoff, resume, MCP servers or fork.
    pub fn new(
        workflow_id: impl Into<String>,
        attempt_id: impl Into<String>,
        model: impl Into<String>,
        input: impl Into<String>,
    ) -> Self {
        TurnRequest {
            workflow_id: workflow_id.into(),
            attempt_id: attempt_id.into(),
            model: model.into(),
            input: input.into(),
            handoff: None,
            native_thread_id: None,
            max_output_tokens: None,
            mcp_servers: Vec::new(),
            fork_session: false,
            allowed_tools: None,
            max_turns: None,
            options: None,
            no_native_agents: false,
            own_mcp_only: false,
            private_folder: false,
            sandbox_read_only: false,
            require_approval_gate: false,
            require_builtin_web_disabled: false,
            require_command_sandbox: false,
        }
    }

    /// Whether this turn carries a tool allowlist restriction (`max_turns` alone does not
    /// restrict which drivers may run the turn: drivers without a native turn cap run with no
    /// turn limit).
    pub fn is_restricted(&self) -> bool {
        self.allowed_tools.is_some()
    }

    /// Fails a tool-restricted or approval-gated turn closed for a driver/transport that cannot
    /// enforce a tool allowlist or ask before actions. Call it before spawning, connecting or
    /// sending anything.
    pub fn reject_restricted(&self, transport: &str) -> Result<(), ProviderError> {
        if self.is_restricted() || self.require_approval_gate {
            return Err(ProviderError::unsupported(format!(
                "{transport} cannot enforce a tool allowlist or approval gate; the turn was not started"
            )));
        }
        Ok(())
    }

    /// Whether `tool` is permitted by the allowlist (always for an unrestricted turn).
    pub fn tool_permitted(&self, tool: &str) -> bool {
        self.allowed_tools
            .as_ref()
            .is_none_or(|tools| tools.iter().any(|t| t == tool))
    }
}

/// Token counts in **disjoint** buckets: `input_tokens` excludes cache reads and cache writes,
/// `output_tokens` excludes `reasoning_tokens`. Drivers normalize at their boundary:
///
/// | Source | Reports | Normalization |
/// |---|---|---|
/// | Claude Code / Anthropic API | disjoint (`input_tokens`, `cache_read_input_tokens`, `cache_creation_input_tokens`, `output_tokens`) | none |
/// | OpenAI APIs (chat, responses) | prompt incl. cached, completion incl. reasoning | [`TokenUsage::from_inclusive`] |
/// | Codex (`exec --json`, app-server) | same inclusive semantics as the OpenAI API | [`TokenUsage::from_inclusive`] |
/// | Ollama | prompt / eval counts, no cache or reasoning | none |
/// | Kimi Code session log | disjoint (`inputOther`, `inputCacheRead`, `inputCacheCreation`, `output`) | none |
/// | Gemini CLI | `stats.input` excludes `cached` | uses `input`, not `input_tokens` |
/// | OpenCode | disjoint `tokens.input` / `cache.read` / `cache.write`, `output` / `reasoning` | none |
/// | Cursor / Pi | input and output only | none |
/// | ACP `Usage` | the spec does not say whether `inputTokens` includes cached reads; agents seen so far report disjoint counts | none |
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_input_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
    /// Prompt-cache writes (Claude `cache_creation_input_tokens`), billed at the input rate.
    #[serde(default)]
    pub cache_write_input_tokens: u64,
}

/// Which [`TokenUsage`] fields the tool actually reported (a reported zero is a real zero).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UsageReported {
    pub input: bool,
    pub output: bool,
    pub cache_read: bool,
    pub cache_write: bool,
}

impl UsageReported {
    pub fn all() -> Self {
        UsageReported {
            input: true,
            output: true,
            cache_read: true,
            cache_write: true,
        }
    }

    /// The fields present (as numbers) in a usage object, under the given key names.
    pub fn from_keys(
        usage: &serde_json::Value,
        input: &str,
        output: &str,
        cache_read: Option<&str>,
        cache_write: Option<&str>,
    ) -> Self {
        let has = |k: Option<&str>| k.is_some_and(|k| usage.get(k).is_some_and(|v| v.is_u64()));
        UsageReported {
            input: has(Some(input)),
            output: has(Some(output)),
            cache_read: has(cache_read),
            cache_write: has(cache_write),
        }
    }

    /// Fallback when a driver does not say: a non-zero field was reported, a zero is unknown.
    pub fn inferred(u: &TokenUsage) -> Self {
        UsageReported {
            input: u.input_tokens > 0,
            output: u.output_tokens > 0 || u.reasoning_tokens > 0,
            cache_read: u.cached_input_tokens > 0,
            cache_write: u.cache_write_input_tokens > 0,
        }
    }

    pub fn union(self, o: Self) -> Self {
        UsageReported {
            input: self.input || o.input,
            output: self.output || o.output,
            cache_read: self.cache_read || o.cache_read,
            cache_write: self.cache_write || o.cache_write,
        }
    }

    pub fn any(&self) -> bool {
        self.input || self.output || self.cache_read || self.cache_write
    }
}

impl TokenUsage {
    /// Normalizes OpenAI-style *inclusive* counts (prompt tokens that include cached reads,
    /// output tokens that include reasoning) into the disjoint buckets every consumer bills:
    /// `input_tokens` excludes cache reads and `output_tokens` excludes reasoning, so each token
    /// is billed exactly once (cache reads at the cache rate, reasoning at the output rate).
    pub fn from_inclusive(
        input_incl_cached: u64,
        cached: u64,
        output_incl_reasoning: u64,
        reasoning: u64,
        cache_write: u64,
    ) -> Self {
        TokenUsage {
            input_tokens: input_incl_cached.saturating_sub(cached),
            output_tokens: output_incl_reasoning.saturating_sub(reasoning),
            cached_input_tokens: cached,
            reasoning_tokens: reasoning,
            cache_write_input_tokens: cache_write,
        }
    }

    pub fn total(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.cached_input_tokens)
            .saturating_add(self.reasoning_tokens)
            .saturating_add(self.cache_write_input_tokens)
    }
}

/// Per-model token breakdown reported by a provider for one turn (e.g. Claude `modelUsage`,
/// multi-model session logs, or multi-round HTTP tool loops).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelTokenUsage {
    pub model: String,
    #[serde(default)]
    pub usage: TokenUsage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported: Option<UsageReported>,
    /// Per-model cost reported directly by the harness (micro-USD), when provided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_cost_micros: Option<i64>,
}

/// Accumulates a per-model token breakdown into `into`, merging entries for the same model.
pub fn merge_model_usage(
    into: &mut Vec<ModelTokenUsage>,
    model: &str,
    usage: TokenUsage,
    reported: Option<UsageReported>,
) {
    merge_model_usage_with_cost(into, model, usage, reported, None);
}

/// Like [`merge_model_usage`], also accumulating harness-reported per-model cost (micro-USD).
pub fn merge_model_usage_with_cost(
    into: &mut Vec<ModelTokenUsage>,
    model: &str,
    usage: TokenUsage,
    reported: Option<UsageReported>,
    reported_cost_micros: Option<i64>,
) {
    let model = model.trim();
    if model.is_empty() {
        return;
    }
    if let Some(existing) = into.iter_mut().find(|e| {
        e.model == model
            && (e.reported_cost_micros.is_some() == reported_cost_micros.is_some()
                || (e.reported_cost_micros.is_none() && e.usage.total() == 0)
                || (reported_cost_micros.is_none() && usage.total() == 0))
    }) {
        existing.usage.input_tokens = existing
            .usage
            .input_tokens
            .saturating_add(usage.input_tokens);
        existing.usage.output_tokens = existing
            .usage
            .output_tokens
            .saturating_add(usage.output_tokens);
        existing.usage.cached_input_tokens = existing
            .usage
            .cached_input_tokens
            .saturating_add(usage.cached_input_tokens);
        existing.usage.reasoning_tokens = existing
            .usage
            .reasoning_tokens
            .saturating_add(usage.reasoning_tokens);
        existing.usage.cache_write_input_tokens = existing
            .usage
            .cache_write_input_tokens
            .saturating_add(usage.cache_write_input_tokens);
        existing.reported = match (existing.reported, reported) {
            (Some(a), Some(b)) => Some(a.union(b)),
            (a, b) => a.or(b),
        };
        existing.reported_cost_micros = match (existing.reported_cost_micros, reported_cost_micros)
        {
            (Some(a), Some(b)) => Some(a.saturating_add(b)),
            (a, b) => a.or(b),
        };
    } else {
        into.push(ModelTokenUsage {
            model: model.to_owned(),
            usage,
            reported,
            reported_cost_micros,
        });
    }
}

/// Reconciles overlapping per-model reports for the *same* turn boundary (e.g. Claude `result`
/// `modelUsage` overlapping with streamed `assistant` message usage):
/// - Distinct streamed groups for the same model (e.g. one message carrying `costUSD` and another
///   without `costUSD`) are never collapsed via `.max()`, and a partial `costUSD` is never
///   promoted to cover tokens from messages that omitted `costUSD`.
/// - When `base` (`result.modelUsage`) reports tokens exceeding the streamed sum for a model,
///   any uncovered remainder stays its own unpriced entry for that model.
pub fn reconcile_model_usage(base: &mut Vec<ModelTokenUsage>, overlay: &[ModelTokenUsage]) {
    if overlay.is_empty() {
        return;
    }
    let mut overlay_by_model: std::collections::BTreeMap<String, Vec<ModelTokenUsage>> =
        std::collections::BTreeMap::new();
    for ov in overlay {
        let model = ov.model.trim();
        if model.is_empty() {
            continue;
        }
        overlay_by_model
            .entry(model.to_owned())
            .or_default()
            .push(ov.clone());
    }

    let mut out: Vec<ModelTokenUsage> = Vec::new();
    for mut b in std::mem::take(base) {
        let model = b.model.trim().to_owned();
        if model.is_empty() {
            continue;
        }
        let Some(ovs) = overlay_by_model.remove(&model) else {
            out.push(b);
            continue;
        };
        let mut ov_sum = TokenUsage::default();
        let mut ov_rep: Option<UsageReported> = None;
        let mut charged_sum = TokenUsage::default();
        let mut charged_rep: Option<UsageReported> = None;
        let mut uncharged_rep: Option<UsageReported> = None;
        let mut any_ov_cost = false;
        let mut ov_cost_sum: i64 = 0;
        for ov in &ovs {
            ov_sum.input_tokens = ov_sum.input_tokens.saturating_add(ov.usage.input_tokens);
            ov_sum.output_tokens = ov_sum.output_tokens.saturating_add(ov.usage.output_tokens);
            ov_sum.cached_input_tokens = ov_sum
                .cached_input_tokens
                .saturating_add(ov.usage.cached_input_tokens);
            ov_sum.reasoning_tokens = ov_sum
                .reasoning_tokens
                .saturating_add(ov.usage.reasoning_tokens);
            ov_sum.cache_write_input_tokens = ov_sum
                .cache_write_input_tokens
                .saturating_add(ov.usage.cache_write_input_tokens);
            ov_rep = match (ov_rep, ov.reported) {
                (Some(a), Some(r)) => Some(a.union(r)),
                (a, r) => a.or(r),
            };
            if let Some(c) = ov.reported_cost_micros {
                any_ov_cost = true;
                ov_cost_sum = ov_cost_sum.saturating_add(c);
                charged_sum.input_tokens = charged_sum
                    .input_tokens
                    .saturating_add(ov.usage.input_tokens);
                charged_sum.output_tokens = charged_sum
                    .output_tokens
                    .saturating_add(ov.usage.output_tokens);
                charged_sum.cached_input_tokens = charged_sum
                    .cached_input_tokens
                    .saturating_add(ov.usage.cached_input_tokens);
                charged_sum.reasoning_tokens = charged_sum
                    .reasoning_tokens
                    .saturating_add(ov.usage.reasoning_tokens);
                charged_sum.cache_write_input_tokens = charged_sum
                    .cache_write_input_tokens
                    .saturating_add(ov.usage.cache_write_input_tokens);
                charged_rep = match (charged_rep, ov.reported) {
                    (Some(a), Some(r)) => Some(a.union(r)),
                    (a, r) => a.or(r),
                };
            } else if ov.usage.total() > 0 {
                uncharged_rep = match (uncharged_rep, ov.reported) {
                    (Some(a), Some(r)) => Some(a.union(r)),
                    (a, r) => a.or(r),
                };
            }
        }
        if b.reported_cost_micros.is_some() {
            // Only tokens explicitly covered by `b` or charged overlay messages belong to `b`'s
            // reported charge. Excess tokens from uncharged messages for the same model must stay
            // in a separate unpriced entry so they are priced from their own tokens (or marked
            // unknown) instead of being silently absorbed into `b`'s cost.
            if b.usage.total() == 0 && !any_ov_cost && ovs.len() == 1 {
                b.usage = ov_sum;
                b.reported = match (b.reported, ov_rep) {
                    (Some(a), Some(r)) => Some(a.union(r)),
                    (a, r) => a.or(r),
                };
                out.push(b);
            } else {
                b.usage.input_tokens = b.usage.input_tokens.max(charged_sum.input_tokens);
                b.usage.output_tokens = b.usage.output_tokens.max(charged_sum.output_tokens);
                b.usage.cached_input_tokens = b
                    .usage
                    .cached_input_tokens
                    .max(charged_sum.cached_input_tokens);
                b.usage.reasoning_tokens =
                    b.usage.reasoning_tokens.max(charged_sum.reasoning_tokens);
                b.usage.cache_write_input_tokens = b
                    .usage
                    .cache_write_input_tokens
                    .max(charged_sum.cache_write_input_tokens);
                if any_ov_cost {
                    b.reported_cost_micros = b.reported_cost_micros.map(|c| c.max(ov_cost_sum));
                }
                let uncovered = TokenUsage {
                    input_tokens: ov_sum.input_tokens.saturating_sub(b.usage.input_tokens),
                    output_tokens: ov_sum.output_tokens.saturating_sub(b.usage.output_tokens),
                    cached_input_tokens: ov_sum
                        .cached_input_tokens
                        .saturating_sub(b.usage.cached_input_tokens),
                    reasoning_tokens: ov_sum
                        .reasoning_tokens
                        .saturating_sub(b.usage.reasoning_tokens),
                    cache_write_input_tokens: ov_sum
                        .cache_write_input_tokens
                        .saturating_sub(b.usage.cache_write_input_tokens),
                };
                let b_extra_rep = if uncovered.total() == 0 {
                    ov_rep
                } else {
                    charged_rep
                };
                b.reported = match (b.reported, b_extra_rep) {
                    (Some(a), Some(r)) => Some(a.union(r)),
                    (a, r) => a.or(r),
                };
                out.push(b);
                if uncovered.total() > 0 {
                    merge_model_usage_with_cost(
                        &mut out,
                        &model,
                        uncovered,
                        uncharged_rep.or(ov_rep),
                        None,
                    );
                }
            }
        } else if !any_ov_cost {
            b.usage.input_tokens = b.usage.input_tokens.max(ov_sum.input_tokens);
            b.usage.output_tokens = b.usage.output_tokens.max(ov_sum.output_tokens);
            b.usage.cached_input_tokens =
                b.usage.cached_input_tokens.max(ov_sum.cached_input_tokens);
            b.usage.reasoning_tokens = b.usage.reasoning_tokens.max(ov_sum.reasoning_tokens);
            b.usage.cache_write_input_tokens = b
                .usage
                .cache_write_input_tokens
                .max(ov_sum.cache_write_input_tokens);
            b.reported = match (b.reported, ov_rep) {
                (Some(a), Some(r)) => Some(a.union(r)),
                (a, r) => a.or(r),
            };
            out.push(b);
        } else {
            let rem = TokenUsage {
                input_tokens: b.usage.input_tokens.saturating_sub(ov_sum.input_tokens),
                output_tokens: b.usage.output_tokens.saturating_sub(ov_sum.output_tokens),
                cached_input_tokens: b
                    .usage
                    .cached_input_tokens
                    .saturating_sub(ov_sum.cached_input_tokens),
                reasoning_tokens: b
                    .usage
                    .reasoning_tokens
                    .saturating_sub(ov_sum.reasoning_tokens),
                cache_write_input_tokens: b
                    .usage
                    .cache_write_input_tokens
                    .saturating_sub(ov_sum.cache_write_input_tokens),
            };
            out.extend(ovs);
            if rem.total() > 0 {
                merge_model_usage_with_cost(&mut out, &model, rem, b.reported, None);
            }
        }
    }
    for (_model, ovs) in overlay_by_model {
        out.extend(ovs);
    }
    out.sort_by(|a, b| a.model.cmp(&b.model));
    *base = out;
}

/// A completed turn.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TurnOutcome {
    pub output: String,
    #[serde(default)]
    pub native_thread_id: Option<String>,
    #[serde(default)]
    pub usage: TokenUsage,
    /// Provider-reported charge in micro-USD (authoritative over local estimates).
    #[serde(default)]
    pub reported_cost_micros: Option<i64>,
    /// True when `reported_cost_micros` is already an incremental turn cost (e.g. summed from
    /// per-message assistant `costUSD`) rather than a cumulative session total (`total_cost_usd`).
    /// Prevents Claude session-watermark subtraction on resumed incremental turns.
    #[serde(default)]
    pub reported_cost_is_incremental: bool,
    /// Response headers for Tier-2 passive telemetry.
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    /// Stable provider usage id for idempotent ledger entries.
    #[serde(default)]
    pub usage_id: Option<String>,
    /// The primary model the tool says it ran (provider-reported only; `None` when not
    /// reported or when evidence across multiple models is ambiguous). Never replaced by a
    /// higher-token helper model and never filled from `launched_model`.
    #[serde(default)]
    pub model: Option<String>,
    /// The model Tamma launched the turn with (from the request / CLI flag / `set_model`),
    /// kept separate from the provider-reported `model`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launched_model: Option<String>,
    /// Helper or subagent models billed alongside the primary `model` in the same turn
    /// (e.g. Claude Code `modelUsage` entries other than the primary model).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aux_models: Vec<String>,
    /// Per-model token breakdown when the provider reports per-model usage (e.g. Claude
    /// `modelUsage`), so mixed-model turns price each model once and sum rather than pricing all
    /// tokens under one model.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_usage: Vec<ModelTokenUsage>,
    /// Which usage fields the tool reported. `None`: inferred (zeros are unknown).
    #[serde(default)]
    pub usage_reported: Option<UsageReported>,
    /// Where the counts came from when not the turn itself (e.g. the tool's session log).
    #[serde(default)]
    pub usage_from_session_log: bool,
    /// The turn was exactly one model request (its prompt size is known per request).
    #[serde(default)]
    pub single_request: bool,
    /// True if any tool or command activity was observed during the turn (including drivers that
    /// manage their own internal execution context such as non-streaming ACP).
    #[serde(default)]
    pub tool_activity: bool,
}

/// Tracks the authoritative provider-reported primary model across a turn and collects any
/// distinct helper/secondary models in `aux`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnModelTracker {
    pub primary: Option<String>,
    pub aux: Vec<String>,
}

impl TurnModelTracker {
    /// Observes a model reported by the provider during the turn. The first non-empty reported
    /// model establishes `primary`; subsequent distinct models are recorded in `aux` rather than
    /// overwriting `primary`.
    pub fn observe(&mut self, model: Option<&str>) {
        let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) else {
            return;
        };
        match &self.primary {
            None => {
                self.aux.retain(|a| a != m);
                self.primary = Some(m.to_owned());
            }
            Some(p) if p == m => {}
            Some(_) => {
                if !self.aux.iter().any(|a| a == m) {
                    self.aux.push(m.to_owned());
                }
            }
        }
    }

    /// Records a helper/secondary model without ever promoting it to `primary`.
    pub fn observe_aux(&mut self, model: Option<&str>) {
        let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) else {
            return;
        };
        if self.primary.as_deref() == Some(m) {
            return;
        }
        if !self.aux.iter().any(|a| a == m) {
            self.aux.push(m.to_owned());
        }
    }

    /// Merges another turn's reported `(primary, aux)` into this tracker, preserving this
    /// tracker's existing primary when already set.
    pub fn merge(&mut self, primary: Option<&str>, aux: &[String]) {
        self.observe(primary);
        for m in aux {
            self.observe_aux(Some(m.as_str()));
        }
    }

    pub fn finish(mut self) -> (Option<String>, Vec<String>) {
        self.aux.sort();
        self.aux.dedup();
        (self.primary, self.aux)
    }
}

/// Confirmed reset-credit redemption outcomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RedeemOutcome {
    Reset,
    NothingToReset,
    NoCredit,
    AlreadyRedeemed,
}

/// How a driver's sessions reach Tamma's own `tamma` MCP server, through which an agent lists
/// and calls the person's added MCP servers (`tamma_mcp_list_servers`, `tamma_mcp_list_tools`,
/// `tamma_mcp_call`). Every registered driver must have one (the registry's structural test).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpAccess {
    /// The harness launches `tamma` (and only Tamma's servers) from the per-session config
    /// Tamma writes for it.
    HarnessConfig,
    /// Tamma hosts the model's tool loop itself and calls `tamma`'s tools in-process.
    HostedToolLoop,
    /// The driver gives its sessions no MCP server.
    None,
}

/// The driver contract. Calls are blocking; the daemon runs them on blocking threads without
/// holding the hub lock.
pub trait ProviderDriver: Send + Sync + Debug {
    fn capabilities(&self, ctx: &DriverContext) -> Capabilities;

    /// How this driver's sessions reach the `tamma` MCP server ([`McpAccess`]). A driver that
    /// does not say has none, and the registry's structural test fails.
    fn mcp_access(&self) -> McpAccess {
        McpAccess::None
    }

    /// Quiet health: version/protocol probe only.
    fn health(&self, ctx: &DriverContext) -> HealthReport;

    /// Quiet Tier-1 usage probe.
    fn probe_usage(&self, _ctx: &DriverContext) -> Result<UsageSnapshot, ProviderError> {
        Err(ProviderError::unsupported(
            "usage probing is not supported by this driver",
        ))
    }

    /// The read the person asked for (Try again): like [`Self::probe_usage`], but never
    /// answered from a cached reading.
    fn probe_usage_fresh(&self, ctx: &DriverContext) -> Result<UsageSnapshot, ProviderError> {
        self.probe_usage(ctx)
    }

    /// Which program the account runs now: another value after an update. Files are only looked
    /// at, nothing starts. `None` when the driver does not say.
    fn installed_tool(&self, _ctx: &DriverContext) -> Option<String> {
        None
    }

    /// True when [`Self::probe_usage`] starts the provider's model (it may spend quota), not
    /// a plain account read. Background re-checks skip such probes until the person has
    /// finished the automation tutorial.
    fn probe_runs_model(&self) -> bool {
        false
    }

    /// True for a driver that lists static CLI aliases instead of querying the account.
    fn catalog_is_builtin(&self) -> bool {
        false
    }

    /// Account model catalog discovery. Quiet: never sends a prompt, opens a browser or
    /// spends (an ACP agent may need a fresh session to list its models; it is deleted
    /// afterwards when the agent can). Never called by background health checks.
    /// `Unsupported` means the tool has no model list, never that the list call failed.
    fn discover_models(&self, _ctx: &DriverContext) -> Result<Vec<String>, ProviderError> {
        Err(ProviderError::unsupported(
            "model discovery is not supported by this driver",
        ))
    }

    /// Explicit sign-in status check (`provider.account.setup.check`): the harness's official
    /// quiet status command, or BYOK validation for HTTP drivers.
    fn auth_status(&self, ctx: &DriverContext) -> crate::setup::AuthStatus {
        crate::setup::default_auth_status(self, ctx)
    }

    /// Explicit, user-initiated sign-in (`provider.account.login.start`). Runs on a worker
    /// thread; reports a verification URL / device code through `progress` and honours
    /// `cancel`. Never triggered by background checks.
    fn login(
        &self,
        ctx: &DriverContext,
        cancel: &TurnControl,
        progress: &dyn Fn(crate::setup::LoginProgress),
    ) -> Result<crate::setup::LoginOutcome, ProviderError> {
        crate::setup::default_login(self, ctx, cancel, progress)
    }

    /// Runs one turn to completion. Streaming drivers implement this as
    /// [`ProviderDriver::run_turn_streaming`] with a [`CollectingSink`], so both paths share one
    /// implementation.
    fn run_turn(
        &self,
        ctx: &DriverContext,
        req: &TurnRequest,
    ) -> Result<TurnOutcome, ProviderError>;

    /// Runs one turn while streaming [`TurnEvent`]s, answering approvals through
    /// `exec.approvals` (fail-closed when absent) and honouring cancellation and steering.
    ///
    /// The default adapts a legacy (non-streaming) driver: it checks cancellation, delegates to
    /// [`ProviderDriver::run_turn`] and synthesizes the session / text / usage / terminal events
    /// from the outcome. Mid-turn steering is not available on that path.
    fn run_turn_streaming(
        &self,
        ctx: &DriverContext,
        req: &TurnRequest,
        exec: &TurnExecutionContext,
    ) -> Result<TurnOutcome, ProviderError> {
        let result = if exec.cancel.is_cancelled() {
            Err(ProviderError::new(
                ErrorKind::Cancelled,
                "turn cancelled before dispatch",
            ))
        } else if req.fork_session {
            Err(ProviderError::unsupported(
                "native session fork is not supported by this driver",
            ))
        } else {
            self.run_turn(ctx, req)
        };
        match &result {
            Ok(outcome) => replay_outcome(exec.sink.as_ref(), outcome),
            Err(e) => exec.sink.on_event(TurnEvent::TurnFailed(e.clone())),
        }
        result
    }

    /// Runs `req` as a fork of `req.native_thread_id`; the outcome carries the new native id.
    fn fork_session(
        &self,
        _ctx: &DriverContext,
        _req: &TurnRequest,
        _exec: &TurnExecutionContext,
    ) -> Result<TurnOutcome, ProviderError> {
        Err(ProviderError::unsupported(
            "native session fork is not supported by this driver",
        ))
    }

    /// Rewinds a native session by `turns` user turns.
    fn rollback_session(
        &self,
        _ctx: &DriverContext,
        _native_thread_id: &str,
        _turns: u32,
    ) -> Result<(), ProviderError> {
        Err(ProviderError::unsupported(
            "native session rollback is not supported by this driver",
        ))
    }

    /// Explicit, user-initiated reset-credit redemption.
    fn redeem_reset_credit(
        &self,
        _ctx: &DriverContext,
        _credit_id: &str,
        _window_id: Option<&str>,
    ) -> Result<RedeemOutcome, ProviderError> {
        Err(ProviderError::unsupported(
            "reset credits are not supported by this driver",
        ))
    }
}

/// Resolves the driver implementation for an instance.
pub trait DriverFactory: Send + Sync + Debug {
    fn driver(&self, instance: &ProviderInstance) -> Arc<dyn ProviderDriver>;
}

// ---------------------------------------------------------------------------------------------
// Streaming & interactive session primitives (Wave 13A).
// ---------------------------------------------------------------------------------------------

/// A harness asks to run a tool. Answered by an [`ApprovalHandler`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    /// Correlation id on the harness wire (opaque).
    pub request_id: String,
    pub tool_name: String,
    /// Tool input as the harness reported it (untrusted).
    #[serde(default)]
    pub input: serde_json::Value,
    /// The harness's tool-use id, when known.
    #[serde(default)]
    pub tool_use_id: Option<String>,
    /// Harness-proposed permission updates for an "allow for this session" answer.
    #[serde(default)]
    pub suggestions: Option<serde_json::Value>,
    /// The harness whose tool names `tool_name` is one of: the gate maps a name only within
    /// its own harness's set ([`crate::tool_actions::resolve`]). `None` for a request in one
    /// of the gate's own shapes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_set: Option<crate::tool_actions::ToolSet>,
}

/// The answer to an [`ApprovalRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum ApprovalDecision {
    AllowOnce,
    /// Allow the tool call ONLY with the app-rewritten `updated_input` (for example, adding
    /// secret-path exclusions or safe git flags). Drivers that cannot send `updatedInput` MUST
    /// fail closed and deny.
    AllowOnceWithUpdatedInput {
        updated_input: serde_json::Value,
    },
    Deny {
        reason: String,
    },
}

impl ApprovalDecision {
    pub fn allow_with_updated_input(updated_input: serde_json::Value) -> Self {
        ApprovalDecision::AllowOnceWithUpdatedInput { updated_input }
    }

    pub fn deny(reason: impl Into<String>) -> Self {
        ApprovalDecision::Deny {
            reason: reason.into(),
        }
    }

    pub fn is_allow(&self) -> bool {
        !matches!(self, ApprovalDecision::Deny { .. })
    }
}

/// The harness asks the operator a structured question (e.g. Claude's `AskUserQuestion`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserQuestionRequest {
    pub request_id: String,
    /// Questions as the harness reported them (untrusted).
    #[serde(default)]
    pub questions: serde_json::Value,
}

/// One normalized streaming event of a turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TurnEvent {
    SessionStarted {
        native_thread_id: String,
    },
    TextDelta {
        text: String,
    },
    ThinkingDelta {
        text: String,
    },
    ToolCallStarted {
        call_id: String,
        name: String,
        input: serde_json::Value,
        /// The harness whose tool names `name` is one of, as on its approval requests
        /// ([`ApprovalRequest::tool_set`]), so the call's act events name the action the gate
        /// would decide for it. Never sent to clients.
        #[serde(skip)]
        tool_set: Option<crate::tool_actions::ToolSet>,
    },
    ToolCallCompleted {
        call_id: String,
        output: String,
        is_error: bool,
        /// The command's exit status, when the harness reports one (Codex `exitCode`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
    },
    ApprovalRequested(ApprovalRequest),
    UserQuestionRequested(UserQuestionRequest),
    /// What the harness reported loaded for its session (names and statuses only).
    SessionInventory(SessionInventory),
    RateLimitObserved {
        /// Harness status (`allowed`, `allowed_warning`, `rejected`, …).
        status: String,
        #[serde(default)]
        window_id: Option<String>,
        #[serde(default)]
        resets_at_ms: Option<i64>,
        /// Fraction of the window consumed, when reported.
        #[serde(default)]
        utilization: Option<f64>,
    },
    UsageUpdated(TokenUsage),
    TurnCompleted(TurnOutcome),
    TurnFailed(ProviderError),
}

/// What a harness reported loaded for its session: its MCP servers with their status, and its
/// plugins, skills, slash commands and sub-agents by name. Names only, never their contents.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionInventory {
    /// `(server name, status)` as the harness reports it (`connected`, `failed`, `needs-auth`…).
    #[serde(default)]
    pub mcp_servers: Vec<(String, String)>,
    #[serde(default)]
    pub plugins: Vec<String>,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub slash_commands: Vec<String>,
    #[serde(default)]
    pub agents: Vec<String>,
    /// Whether the harness's session-start record included an explicit tool list (`tools` array).
    /// `false` means no readable tool list was reported (distinct from an explicitly empty list).
    #[serde(default)]
    pub tools_reported: bool,
    /// How many tools the harness offers the model.
    #[serde(default)]
    pub tools: usize,
    /// Names of tools reported by the harness at session start (when provided).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_names: Vec<String>,
    /// `(server name, how many of its tools the model is offered)`, for every MCP server the
    /// harness reported when it named its tools (`mcp__<server>__<tool>`). Counts only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_tools: Vec<(String, usize)>,
}

impl SessionInventory {
    /// How many of `server`'s tools the model is offered, when the harness named its tools
    /// (`None` when it did not).
    pub fn tools_of(&self, server: &str) -> Option<usize> {
        if self.tools == 0 {
            return None;
        }
        Some(
            self.mcp_tools
                .iter()
                .find(|(name, _)| name == server)
                .map_or(0, |(_, n)| *n),
        )
    }

    /// Built-in web search/fetch tools present in `tool_names` reported at session start.
    pub fn builtin_web_tools(&self) -> Vec<&str> {
        self.tool_names
            .iter()
            .map(String::as_str)
            .filter(|name| crate::tool_allowlist::is_builtin_web_tool_name(name))
            .collect()
    }

    /// True when the harness reported any plugin, skill, slash command or sub-agent.
    pub fn has_extensions(&self) -> bool {
        !(self.plugins.is_empty()
            && self.skills.is_empty()
            && self.slash_commands.is_empty()
            && self.agents.is_empty())
    }
}

/// Receives [`TurnEvent`]s as they happen. Must not block for long: it runs on the turn loop.
pub trait TurnEventSink: Send + Sync {
    fn on_event(&self, event: TurnEvent);
}

/// Discards every event.
#[derive(Debug, Clone, Copy, Default)]
pub struct NullSink;

impl TurnEventSink for NullSink {
    fn on_event(&self, _event: TurnEvent) {}
}

/// Records every event (used by `run_turn` on streaming drivers and by tests).
#[derive(Debug, Default)]
pub struct CollectingSink {
    events: Mutex<Vec<TurnEvent>>,
}

impl CollectingSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn events(&self) -> Vec<TurnEvent> {
        self.events.lock().map(|g| g.clone()).unwrap_or_default()
    }

    /// Concatenated text deltas.
    pub fn text(&self) -> String {
        self.events()
            .into_iter()
            .filter_map(|e| match e {
                TurnEvent::TextDelta { text } => Some(text),
                _ => None,
            })
            .collect()
    }
}

impl TurnEventSink for CollectingSink {
    fn on_event(&self, event: TurnEvent) {
        if let Ok(mut g) = self.events.lock() {
            g.push(event);
        }
    }
}

/// Adapts a closure into a [`TurnEventSink`].
pub struct FnSink<F>(pub F);

impl<F> Debug for FnSink<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FnSink")
    }
}

impl<F: Fn(TurnEvent) + Send + Sync> TurnEventSink for FnSink<F> {
    fn on_event(&self, event: TurnEvent) {
        (self.0)(event)
    }
}

/// Decides tool approvals for a session.
/// Atomic single-winner gate coordinating the caller's `approval_timeout` and a held-call
/// decision worker so a timeout and a person acceptance can never disagree.
#[derive(Debug)]
pub struct ApprovalGate {
    /// 0 = pending, 1 = worker claimed commit, 2 = caller timed out.
    state: std::sync::atomic::AtomicU8,
    /// Stable per-decision correlation key persisted on the terminal `DECISION.AUDIT.MADE` row
    /// so the caller can recover the committed decision in bounded time if the worker's channel
    /// send fails or stalls after claiming `WORKER_WON`.
    decision_key: String,
}

impl Default for ApprovalGate {
    fn default() -> Self {
        Self::new()
    }
}

impl ApprovalGate {
    const PENDING: u8 = 0;
    const WORKER_WON: u8 = 1;
    const TIMED_OUT: u8 = 2;

    pub fn new() -> Self {
        Self {
            state: std::sync::atomic::AtomicU8::new(Self::PENDING),
            decision_key: uuid::Uuid::new_v4().to_string(),
        }
    }

    /// Stable per-gate correlation key recorded on the terminal durable decision audit event.
    pub fn decision_key(&self) -> &str {
        &self.decision_key
    }

    pub fn is_timed_out(&self) -> bool {
        self.state.load(Ordering::Acquire) == Self::TIMED_OUT
    }

    /// Atomically claims the terminal commit for the decision worker (called inside the single
    /// commit transaction before recording `Proceed`). Returns `false` if the caller already
    /// timed out.
    pub fn try_claim_worker(&self) -> bool {
        self.state
            .compare_exchange(
                Self::PENDING,
                Self::WORKER_WON,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    /// Atomically claims timeout for the caller. Returns `false` if the worker already won
    /// `PENDING -> WORKER_WON`, in which case the caller should receive the committed decision.
    pub fn try_claim_timeout(&self) -> bool {
        self.state
            .compare_exchange(
                Self::PENDING,
                Self::TIMED_OUT,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }
}

pub trait ApprovalHandler: Send + Sync {
    fn decide(&self, req: &ApprovalRequest) -> ApprovalDecision;
    /// [`Self::decide`], and whether the call it allows may change something. A handler that
    /// cannot tell how a call was allowed counts every allowed call but a file read, search or
    /// listing; one with the rules says `false` only for a read the rules ran by themselves.
    fn decide_judged(&self, req: &ApprovalRequest) -> (ApprovalDecision, bool) {
        let decision = self.decide(req);
        let may_change = decision.is_allow() && !reads_files_only(req);
        (decision, may_change)
    }

    /// Optional live [`crate::approvals::ReadPolicy`] and scope root used by
    /// [`crate::tool_allowlist::decide`] so a Codex `shell` call is classified at most once under
    /// the real step policy and reused without re-walking the filesystem.
    fn allowlist_read_policy(
        &self,
        _req: &ApprovalRequest,
    ) -> Option<(crate::approvals::ReadPolicy, Option<std::path::PathBuf>)> {
        None
    }

    /// [`Self::decide_judged`] carrying the shared allowlist gate deadline and optional
    /// pre-classification computed at gate entry.
    fn decide_judged_with_gate_ctx(
        &self,
        req: &ApprovalRequest,
        _gate_ctx: &crate::tool_allowlist::AllowlistGateContext,
    ) -> (ApprovalDecision, bool) {
        self.decide_judged(req)
    }

    /// Decides a tool call that fell outside the turn's `allowed_tools` allowlist.
    ///
    /// Fails closed by default with a clear denial reason so the model can carry on.
    /// Orchestrator-backed handlers override this to consult the rules engine (<= 100 ms,
    /// no model call) to allow, deny, or escalate to the person. `gate` coordinates
    /// cancellation/timeout atomically with the worker's terminal commit transaction.
    fn decide_outside_allowlist(
        &self,
        _req: &ApprovalRequest,
        violation: &crate::tool_allowlist::AllowlistViolation,
        _gate: &ApprovalGate,
    ) -> (ApprovalDecision, bool) {
        (ApprovalDecision::deny(violation.denial_message()), false)
    }

    /// [`Self::decide_outside_allowlist`] carrying the shared allowlist gate deadline and
    /// optional pre-classification computed at gate entry.
    fn decide_outside_allowlist_with_gate_ctx(
        &self,
        req: &ApprovalRequest,
        violation: &crate::tool_allowlist::AllowlistViolation,
        gate: &ApprovalGate,
        _gate_ctx: &crate::tool_allowlist::AllowlistGateContext,
    ) -> (ApprovalDecision, bool) {
        self.decide_outside_allowlist(req, violation, gate)
    }

    /// Bounded durable recovery invoked when the decision worker already claimed `WORKER_WON`
    /// inside its commit transaction, yet did not deliver its return value over the in-memory
    /// channel within `worker_commit_grace` (e.g. thread panic, drop, or post-commit stall).
    ///
    /// Workflow-backed handlers read the committed terminal decision keyed by
    /// `gate.decision_key()` on a dedicated read connection bounded by `deadline`, so caller and
    /// durable audit log agree without ever blocking past `deadline`.
    fn recover_committed_decision(
        &self,
        _req: &ApprovalRequest,
        _gate: &ApprovalGate,
        _deadline: Instant,
    ) -> Option<(ApprovalDecision, bool)> {
        None
    }
}

/// A file read, search or listing by its tool alone (its arguments unread). Only a tool the
/// gate knows for this tool set: an unknown one may do anything.
pub fn reads_files_only(req: &ApprovalRequest) -> bool {
    matches!(
        crate::tool_actions::resolve(req),
        crate::tool_actions::ToolAction::Request(r)
            if matches!(r.tool_name.as_str(), "Read" | "Grep" | "Glob")
    )
}

/// The fail-closed default: every tool request is denied.
#[derive(Debug, Clone, Copy, Default)]
pub struct DenyAllApprovals;

impl ApprovalHandler for DenyAllApprovals {
    fn decide(&self, _req: &ApprovalRequest) -> ApprovalDecision {
        ApprovalDecision::deny("no interactive approval handler is attached to this session")
    }
}

/// Adapts a closure into an [`ApprovalHandler`].
pub struct FnApprovals<F>(pub F);

impl<F> Debug for FnApprovals<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FnApprovals")
    }
}

impl<F: Fn(&ApprovalRequest) -> ApprovalDecision + Send + Sync> ApprovalHandler for FnApprovals<F> {
    fn decide(&self, req: &ApprovalRequest) -> ApprovalDecision {
        (self.0)(req)
    }
}

/// A cloneable abort handle shared between the caller and a running turn.
#[derive(Debug, Clone, Default)]
pub struct TurnControl {
    cancelled: CancellationToken,
}

impl TurnControl {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_token(cancelled: CancellationToken) -> Self {
        Self { cancelled }
    }

    /// Requests cancellation: drivers interrupt gracefully, then kill after a bounded grace.
    pub fn cancel(&self) {
        self.cancelled.cancel();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.is_cancelled()
    }
}

/// Default bound on how long a turn waits for an approval decision before denying. The time a
/// person is being asked is not part of it ([`PersonWaitClock`]).
pub const DEFAULT_APPROVAL_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Default bounded grace window for receiving a worker's in-memory result after the worker
/// already claimed `WORKER_WON` inside its commit transaction, before falling back to bounded
/// durable recovery from SQLite.
pub const DEFAULT_WORKER_COMMIT_GRACE: Duration = Duration::from_secs(2);

/// How long after the worker's commit grace a caller still reads the store for a decision the
/// worker committed but did not deliver: one absolute deadline ([`recovery_deadline`]).
const RECOVERY_READ_WINDOW: Duration = Duration::from_millis(250);

/// The single absolute deadline of a caller's durable recovery read, `grace_deadline` being
/// when the worker's commit grace ends: a late read's result is discarded after it.
fn recovery_deadline(grace_deadline: Instant) -> Instant {
    grace_deadline + RECOVERY_READ_WINDOW
}

/// How often a wait for a decision looks at the clock again.
const DECISION_POLL: Duration = Duration::from_millis(100);

/// The time a turn spent waiting for a person: approvals and questions a person was asked.
/// Overlapping waits count once. A wait counts while it is open and, once closed, only when
/// the person ended it, by an answer or a cancel (a timed-out ask is the turn's own time).
#[derive(Debug, Default)]
pub struct PersonWaitClock {
    state: Mutex<WaitState>,
    /// How far tests have moved the clock on.
    #[cfg(any(test, feature = "test-fixtures"))]
    moved_ms: std::sync::atomic::AtomicU64,
}

#[derive(Debug, Default)]
struct WaitState {
    next: u64,
    open: BTreeMap<u64, Instant>,
    answered: Vec<(Instant, Instant)>,
}

/// One open wait; dropped without [`PersonWait::answered`] it is not credited.
#[derive(Debug)]
pub struct PersonWait<'a> {
    clock: &'a PersonWaitClock,
    id: u64,
}

impl PersonWait<'_> {
    /// The person answered: the wait is credited.
    pub fn answered(self) {
        let now = self.clock.now();
        self.answered_at(now);
    }

    fn answered_at(self, at: Instant) {
        self.clock.close(self.id, Some(at));
        std::mem::forget(self);
    }
}

impl Drop for PersonWait<'_> {
    fn drop(&mut self) {
        self.clock.close(self.id, None);
    }
}

impl PersonWaitClock {
    fn lock(&self) -> std::sync::MutexGuard<'_, WaitState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The time now, by which every wait for a person and every turn limit is measured.
    pub fn now(&self) -> Instant {
        #[cfg(any(test, feature = "test-fixtures"))]
        {
            Instant::now() + Duration::from_millis(self.moved_ms.load(Ordering::SeqCst))
        }
        #[cfg(not(any(test, feature = "test-fixtures")))]
        Instant::now()
    }

    /// Moves the clock on by `by`, instead of waiting. Tests only.
    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn advance(&self, by: Duration) {
        let ms = u64::try_from(by.as_millis()).unwrap_or(u64::MAX);
        self.moved_ms.fetch_add(ms, Ordering::SeqCst);
    }

    /// Whether a person is being asked now.
    pub(crate) fn waiting(&self) -> bool {
        !self.lock().open.is_empty()
    }

    /// Opens a wait for a person, starting now.
    pub fn begin(&self) -> PersonWait<'_> {
        self.begin_at(self.now())
    }

    fn begin_at(&self, at: Instant) -> PersonWait<'_> {
        let mut st = self.lock();
        st.next += 1;
        let id = st.next;
        st.open.insert(id, at);
        PersonWait { clock: self, id }
    }

    fn close(&self, id: u64, answered_at: Option<Instant>) {
        let mut st = self.lock();
        if let (Some(start), Some(end)) = (st.open.remove(&id), answered_at) {
            st.answered.push((start, end));
        }
    }

    /// The person-wait time up to `now`: answered waits and the ones still open, overlaps
    /// counted once.
    pub fn waited(&self, now: Instant) -> Duration {
        self.waited_between(None, now)
    }

    /// The person-wait time inside `[since, now]` (`None`: from the first wait). Each wait is
    /// clamped to the window, so a wait answered for an earlier attempt of the turn (another
    /// account after a failover, which restarts its own clock) never counts for a later one.
    pub fn waited_between(&self, since: Option<Instant>, now: Instant) -> Duration {
        let st = self.lock();
        let mut spans: Vec<(Instant, Instant)> = st
            .answered
            .iter()
            .copied()
            .chain(st.open.values().map(|s| (*s, now)))
            .filter_map(|(start, end)| {
                let start = since.map_or(start, |f| start.max(f));
                let end = end.min(now);
                (end > start).then_some((start, end))
            })
            .collect();
        drop(st);
        spans.sort();
        let mut total = Duration::ZERO;
        let mut current: Option<(Instant, Instant)> = None;
        for (start, end) in spans {
            match current {
                Some((s, e)) if start <= e => current = Some((s, e.max(end))),
                Some((s, e)) => {
                    total += e.saturating_duration_since(s);
                    current = Some((start, end));
                }
                None => current = Some((start, end)),
            }
        }
        if let Some((s, e)) = current {
            total += e.saturating_duration_since(s);
        }
        total
    }
}

/// Details about repository Claude configuration left off during an isolated turn
/// (`--setting-sources=user`), so the thread can tell the person once.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectSettingsLeftOut {
    /// Files or general parent-folder labels that triggered project-settings isolation.
    pub files: Vec<String>,
    /// Whether the person also has project-scoped MCP servers in their Claude Code config
    /// (`~/.claude.json`) that `--setting-sources=user` leaves off for this project.
    pub has_local_claude_mcp: bool,
    /// Whether loaded project `CLAUDE.md` / rules files contain `@` file imports, which are not
    /// expanded when project settings are isolated.
    pub has_claude_md_imports: bool,
    /// Whether isolation was triggered (at least in part) by a parent folder's `.mcp.json`.
    pub has_parent_mcp: bool,
}

impl ProjectSettingsLeftOut {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

/// Interactive plumbing for one streaming turn.
pub struct TurnExecutionContext {
    pub sink: Arc<dyn TurnEventSink>,
    /// Rate-limit state the tool reported during the turn (copied off the event stream).
    rate_limits: Arc<Mutex<Vec<ObservedRateLimit>>>,
    /// See [`Self::note_hooks_off`].
    hooks_off: Arc<AtomicBool>,
    /// See [`Self::note_files_left_out`].
    left_out: Arc<Mutex<Vec<String>>>,
    /// See [`Self::note_project_settings_left_out`].
    left_out_project_settings: Arc<Mutex<ProjectSettingsLeftOut>>,
    /// True once any tool call event has been streamed during the current attempt.
    tool_activity: Arc<AtomicBool>,
    /// True once the current attempt was allowed a tool call that may change something
    /// (anything but reading files): its work can no longer be called read-only.
    side_effects_allowed: Arc<AtomicBool>,
    /// True once the current attempt started a tool call that may have changed something
    /// outside its worktree ([`crate::outside_effects::reaches_outside`]): a push, a post, a
    /// publish. Kept apart from the bounded tool log, so it survives the log's cap.
    reached_outside: Arc<AtomicBool>,
    /// The tools the current attempt used, in order (bounded): what a next account is told
    /// when this attempt stops partway.
    tool_log: Arc<Mutex<ToolLog>>,
    /// The turn's tokens so far: the last `UsageUpdated` (no driver emits deltas, only running
    /// totals), so a turn that fails or is cancelled still has its spent tokens recorded. Cursor,
    /// Gemini and the HTTP drivers report usage only when the turn ends, so a failed turn of
    /// theirs records none.
    usage: Arc<Mutex<Option<TokenUsage>>>,
    /// What the current attempt showed about Tamma's own MCP tools ([`crate::mcp_visibility`]).
    tamma_tools: Arc<Mutex<crate::mcp_visibility::TammaToolsSeen>>,
    /// `None` fails closed: every approval request is denied.
    pub approvals: Option<Arc<dyn ApprovalHandler>>,
    pub cancel: TurnControl,
    steer: Option<Mutex<mpsc::Receiver<String>>>,
    durable_steer: Option<Box<dyn Fn() -> Option<String> + Send + Sync>>,
    pub approval_timeout: Duration,
    /// A person can answer this turn's questions, however long they take.
    pub(crate) person_attends: bool,
    /// Bounded grace window after a decision worker claims `WORKER_WON` before recovering the
    /// committed decision from durable storage (never blocks indefinitely).
    pub worker_commit_grace: Duration,
    /// The turn's time waiting for a person, which its time limit leaves out (capped).
    person_wait: Arc<PersonWaitClock>,
    /// Per-turn verified OS sandbox controller shared with the approval evaluator.
    sandbox: Arc<crate::sandbox::TurnSandboxController>,
    /// Anchor (PID + start time) recorded for the spawned agent process of this turn.
    agent_anchor: crate::run_ports::TurnAnchorSlot,
    /// Effective `XDG_CONFIG_HOME` passed to the child process via `LaunchEnv` (so approval
    /// checks inspect `$XDG_CONFIG_HOME/.curlrc` and `$XDG_CONFIG_HOME/wgetrc`).
    xdg_config_home: Arc<Mutex<Option<PathBuf>>>,
    claude_config_dir: Arc<Mutex<Option<PathBuf>>>,
    /// The environment the agent's shell inherits: its `LaunchEnv` together with this process's
    /// own ([`Self::record_inherited_env`]), for the approval checks' classifier.
    inherited_env: InheritedEnvSlot,
    /// The provider CLI this dispatch runs, for the turn's `ACT.SESSION.STARTED`.
    cli: CliSlot,
    /// The provider account instance id currently executing this turn.
    active_account: ActiveAccountSlot,
    /// Revocation reason set atomically before cancelling `cancel` when an account is revoked
    /// or the automation dial is lowered below the turn's work level.
    revocation_reason: RevocationReasonSlot,
    /// True when the driver closed an existing `~/.npmrc` file for this turn (Codex closed list).
    npmrc_closed: Arc<AtomicBool>,
}

/// The environment the agent's shell inherits, once the turn's launch recorded it
/// ([`TurnExecutionContext::record_inherited_env`]); shared with the turn's approval policy.
pub type InheritedEnvSlot = Arc<Mutex<Option<InheritedEnv>>>;

/// Where the hub leaves the CLI a turn's dispatch runs, shared with the turn's act recorder.
pub type CliSlot = Arc<Mutex<Option<crate::detect::TurnCli>>>;

/// The provider account instance id currently executing this turn, updated before each attempt
/// (including failover) so account disable/remove/sign-out can cancel live turns immediately.
pub type ActiveAccountSlot = Arc<Mutex<Option<String>>>;

/// Shared slot recording why a running turn was cancelled by a live revocation (`account_revoked`
/// or `level_lowered`), written BEFORE cancelling `TurnControl` so `finish` always sees it.
pub type RevocationReasonSlot = Arc<Mutex<Option<&'static str>>>;

impl Debug for TurnExecutionContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurnExecutionContext")
            .field("approvals", &self.approvals.is_some())
            .field("cancelled", &self.cancel.is_cancelled())
            .field("steerable", &self.steer.is_some())
            .field("approval_timeout", &self.approval_timeout)
            .finish_non_exhaustive()
    }
}

impl Default for TurnExecutionContext {
    fn default() -> Self {
        Self::new(Arc::new(NullSink))
    }
}

/// One rate-limit report a tool streamed during a turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObservedRateLimit {
    pub status: String,
    pub window_id: Option<String>,
    pub resets_at_ms: Option<i64>,
    pub utilization: Option<f64>,
}

/// The tool calls of one attempt: the newest [`TOOL_LOG_MAX`], and how many older ones were
/// dropped to keep it at that.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolLog {
    pub calls: Vec<ToolLogEntry>,
    pub dropped: usize,
}

/// One tool call of an attempt, as a next account is told about it: the tool, what it was
/// aimed at (a command, a path, or its input's keys and values) and how it ended. Bounded,
/// redacted text only ([`crate::record_text::shown`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolLogEntry {
    pub call_id: String,
    pub name: String,
    /// The whole command a shell tool ran, the path a file tool used, or else the input's
    /// keys and values (`key: value, …`); empty when the input had nothing to show.
    pub target: String,
    /// `None` while the call had not finished when the attempt stopped.
    pub outcome: Option<ToolOutcome>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOutcome {
    pub is_error: bool,
    /// The first line of the tool's output (bounded).
    pub first_line: String,
}

/// Calls kept per attempt (the newest are kept).
pub const TOOL_LOG_MAX: usize = 64;
/// Longest command kept (all its lines, redacted).
const TOOL_COMMAND_MAX: usize = 500;
const TOOL_TEXT_MAX: usize = 200;
/// Longest value kept for one key of an input summary.
const TOOL_VALUE_MAX: usize = 60;

/// A string field, or an argv array joined with spaces.
fn text_field(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Array(parts) => Some(
            parts
                .iter()
                .filter_map(serde_json::Value::as_str)
                .collect::<Vec<_>>()
                .join(" "),
        ),
        _ => None,
    }
}

/// What a tool call was aimed at: the whole command, a path, or else a summary of its input's
/// keys and values, so a call to any tool says what it did.
fn tool_target(input: &serde_json::Value) -> String {
    use crate::record_text::{shown, HIDDEN};
    if let Some(command) = ["command", "cmd"]
        .iter()
        .find_map(|k| text_field(&input[*k]))
    {
        return crate::record_command::shown_command(&command, TOOL_COMMAND_MAX);
    }
    if let Some(path) = ["file_path", "path", "notebook_path", "pattern", "url"]
        .iter()
        .find_map(|k| text_field(&input[*k]))
    {
        return shown(&path, TOOL_TEXT_MAX);
    }
    let serde_json::Value::Object(map) = input else {
        return match input {
            serde_json::Value::Null => String::new(),
            serde_json::Value::String(s) => shown(s, TOOL_TEXT_MAX),
            other => shown(&other.to_string(), TOOL_TEXT_MAX),
        };
    };
    let parts: Vec<String> = map
        .iter()
        .map(|(key, value)| {
            let name = shown(key, TOOL_VALUE_MAX);
            if crate::record_text::is_secret_name(key) {
                return format!("{name}: {HIDDEN}");
            }
            let value = match value {
                serde_json::Value::String(s) => format!("\"{}\"", shown(s, TOOL_VALUE_MAX)),
                serde_json::Value::Array(items) => format!("[{} item(s)]", items.len()),
                serde_json::Value::Object(_) => "{…}".to_owned(),
                other => other.to_string(),
            };
            format!("{name}: {value}")
        })
        .collect();
    let summary = parts.join(", ");
    if summary.chars().count() <= TOOL_TEXT_MAX {
        summary
    } else {
        let mut cut: String = summary.chars().take(TOOL_TEXT_MAX - 1).collect();
        cut.push('…');
        cut
    }
}

/// Passes every event on and keeps a copy of rate-limit reports and the turn's latest usage
/// for the usage store.
struct RateLimitTap {
    inner: Arc<dyn TurnEventSink>,
    seen: Arc<Mutex<Vec<ObservedRateLimit>>>,
    tool_activity: Arc<AtomicBool>,
    reached_outside: Arc<AtomicBool>,
    tool_log: Arc<Mutex<ToolLog>>,
    usage: Arc<Mutex<Option<TokenUsage>>>,
    tamma_tools: Arc<Mutex<crate::mcp_visibility::TammaToolsSeen>>,
}

impl TurnEventSink for RateLimitTap {
    fn on_event(&self, event: TurnEvent) {
        match &event {
            TurnEvent::RateLimitObserved {
                status,
                window_id,
                resets_at_ms,
                utilization,
            } => {
                if let Ok(mut seen) = self.seen.lock() {
                    if seen.len() < 256 {
                        seen.push(ObservedRateLimit {
                            status: status.clone(),
                            window_id: window_id.clone(),
                            resets_at_ms: *resets_at_ms,
                            utilization: *utilization,
                        });
                    }
                }
            }
            TurnEvent::ToolCallStarted {
                call_id,
                name,
                input,
                tool_set,
            } => {
                self.tool_activity.store(true, Ordering::Relaxed);
                if crate::mcp_visibility::is_tamma_tool(name) {
                    if let Ok(mut seen) = self.tamma_tools.lock() {
                        seen.called = true;
                    }
                }
                if crate::outside_effects::reaches_outside(name, *tool_set, input) {
                    self.reached_outside.store(true, Ordering::Relaxed);
                }
                if let Ok(mut log) = self.tool_log.lock() {
                    if log.calls.len() == TOOL_LOG_MAX {
                        log.calls.remove(0);
                        log.dropped += 1;
                    }
                    log.calls.push(ToolLogEntry {
                        call_id: call_id.clone(),
                        name: crate::record_text::shown(name, TOOL_TEXT_MAX),
                        target: tool_target(input),
                        outcome: None,
                    });
                }
            }
            TurnEvent::ToolCallCompleted {
                call_id,
                output,
                is_error,
                ..
            } => {
                self.tool_activity.store(true, Ordering::Relaxed);
                if let Ok(mut log) = self.tool_log.lock() {
                    if let Some(entry) = log.calls.iter_mut().rev().find(|e| &e.call_id == call_id)
                    {
                        let line = output.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
                        entry.outcome = Some(ToolOutcome {
                            is_error: *is_error,
                            first_line: crate::record_text::shown(line, TOOL_TEXT_MAX),
                        });
                    }
                }
            }
            TurnEvent::UsageUpdated(u) => {
                if let Ok(mut usage) = self.usage.lock() {
                    *usage = Some(*u);
                }
            }
            TurnEvent::SessionInventory(inventory) => {
                if let Ok(mut seen) = self.tamma_tools.lock() {
                    seen.inventory = Some(inventory.clone());
                }
            }
            _ => {}
        }
        self.inner.on_event(event);
    }
}

impl TurnExecutionContext {
    pub fn new(sink: Arc<dyn TurnEventSink>) -> Self {
        let rate_limits = Arc::new(Mutex::new(Vec::new()));
        let tool_activity = Arc::new(AtomicBool::new(false));
        let reached_outside = Arc::new(AtomicBool::new(false));
        let tool_log = Arc::new(Mutex::new(ToolLog::default()));
        let usage = Arc::new(Mutex::new(None));
        let tamma_tools = Arc::new(Mutex::new(Default::default()));
        let sink: Arc<dyn TurnEventSink> = Arc::new(RateLimitTap {
            inner: sink,
            seen: rate_limits.clone(),
            tool_activity: tool_activity.clone(),
            reached_outside: reached_outside.clone(),
            tool_log: tool_log.clone(),
            usage: usage.clone(),
            tamma_tools: tamma_tools.clone(),
        });
        TurnExecutionContext {
            hooks_off: Arc::default(),
            left_out: Arc::default(),
            left_out_project_settings: Arc::default(),
            tamma_tools,
            rate_limits,
            tool_activity,
            side_effects_allowed: Arc::new(AtomicBool::new(false)),
            reached_outside,
            tool_log,
            usage,
            sink,
            approvals: None,
            cancel: TurnControl::new(),
            steer: None,
            durable_steer: None,
            approval_timeout: DEFAULT_APPROVAL_TIMEOUT,
            person_attends: false,
            worker_commit_grace: DEFAULT_WORKER_COMMIT_GRACE,
            person_wait: Arc::default(),
            sandbox: Arc::default(),
            agent_anchor: crate::run_ports::TurnAnchorSlot::new(),
            xdg_config_home: Arc::default(),
            claude_config_dir: Arc::default(),
            inherited_env: Arc::default(),
            cli: Arc::default(),
            active_account: Arc::default(),
            revocation_reason: Arc::default(),
            npmrc_closed: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Marks that this turn ran with an existing `~/.npmrc` closed by the driver's sandbox.
    pub fn mark_npmrc_closed(&self) {
        self.npmrc_closed.store(true, Ordering::Release);
    }

    /// Whether this turn ran with an existing `~/.npmrc` closed by the driver's sandbox.
    pub fn npmrc_closed(&self) -> bool {
        self.npmrc_closed.load(Ordering::Acquire)
    }

    pub fn with_worker_commit_grace(mut self, grace: Duration) -> Self {
        self.worker_commit_grace = grace;
        self
    }

    pub fn with_cli_slot(mut self, slot: CliSlot) -> Self {
        self.cli = slot;
        self
    }

    /// Records the provider CLI this dispatch runs, before running it.
    pub fn record_cli(&self, cli: crate::detect::TurnCli) {
        *self.cli.lock().unwrap_or_else(|p| p.into_inner()) = Some(cli);
    }

    pub fn with_active_account_slot(mut self, slot: ActiveAccountSlot) -> Self {
        self.active_account = slot;
        self
    }

    pub fn with_revocation_reason_slot(mut self, slot: RevocationReasonSlot) -> Self {
        self.revocation_reason = slot;
        self
    }

    pub fn revocation_reason_slot(&self) -> RevocationReasonSlot {
        self.revocation_reason.clone()
    }

    /// Records the provider account instance id running this attempt, before launching it.
    pub fn record_active_account(&self, instance_id: &str) {
        *self
            .active_account
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(instance_id.to_owned());
    }

    pub fn with_xdg_config_home_slot(mut self, slot: Arc<Mutex<Option<PathBuf>>>) -> Self {
        self.xdg_config_home = slot;
        self
    }

    /// Records the child's effective `XDG_CONFIG_HOME` from `LaunchEnv` before running a turn.
    pub fn record_xdg_config_home(&self, value: Option<&str>) {
        if let Ok(mut guard) = self.xdg_config_home.lock() {
            *guard = value.filter(|v| !v.is_empty()).map(PathBuf::from);
        }
    }

    pub fn with_inherited_env_slot(mut self, slot: InheritedEnvSlot) -> Self {
        self.inherited_env = slot;
        self
    }

    /// Records the environment the agent's shell inherits before running a turn: `launch` (the
    /// child's `LaunchEnv`) and this process's own. A name either holds counts as inherited: the
    /// shell's profile may export what the launch allowlist dropped, so the classifier is never
    /// weaker than when it read this process alone. A rule that reads a value weighs both: the
    /// launch value (or its absence) and this process's.
    pub fn record_inherited_env<'a>(&self, launch: impl IntoIterator<Item = (&'a str, &'a str)>) {
        // Exclude ONLY the exact `(key, value)` pairs injected by Tamma's own `AGENT_GIT_GUARD_ENV`
        // from the launched child view so `git_env_set` and hook checks still fail closed for any
        // ambient/host or modified `GIT_CONFIG_*` / `GIT_NO_LAZY_FETCH` variable.
        let filtered = launch
            .into_iter()
            .filter(|&(k, v)| !crate::launch_env::AGENT_GIT_GUARD_ENV.contains(&(k, v)));
        let env = InheritedEnv::launched(filtered, tamma_decide::matrix::host_disk::vars_os());
        *self
            .inherited_env
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(env);
    }

    pub fn with_claude_config_dir_slot(mut self, slot: Arc<Mutex<Option<PathBuf>>>) -> Self {
        self.claude_config_dir = slot;
        self
    }

    /// Records the child's effective `CLAUDE_CONFIG_DIR` from `LaunchEnv` before running a turn.
    pub fn record_claude_config_dir(&self, value: Option<&str>) {
        if let Ok(mut guard) = self.claude_config_dir.lock() {
            *guard = value.filter(|v| !v.is_empty()).map(PathBuf::from);
        }
    }

    /// Shares an explicit [`TurnAnchorSlot`] so the turn host sees the agent PID + start time
    /// recorded by the driver at spawn.
    pub fn with_agent_anchor(mut self, slot: crate::run_ports::TurnAnchorSlot) -> Self {
        self.agent_anchor = slot;
        self
    }

    /// Records the spawned agent process's PID and OS start time as the ancestry anchor for this
    /// turn.
    pub fn record_agent_pid(&self, pid: u32) {
        self.agent_anchor.record(pid);
    }

    /// Returns the recorded agent process anchor for this turn, if any.
    pub fn agent_anchor(&self) -> Option<crate::run_ports::ProcessAnchor> {
        self.agent_anchor.get()
    }

    pub fn with_approvals(mut self, handler: Arc<dyn ApprovalHandler>) -> Self {
        self.approvals = Some(handler);
        self
    }

    pub fn with_control(mut self, control: TurnControl) -> Self {
        self.cancel = control;
        self
    }

    /// See [`Self::person_attends`].
    pub(crate) fn with_person_attending(mut self, attends: bool) -> Self {
        self.person_attends = attends;
        self
    }

    pub fn with_approval_timeout(mut self, timeout: Duration) -> Self {
        self.approval_timeout = timeout;
        self
    }

    /// Attaches a mid-turn steering channel and returns its sender.
    pub fn steer_channel(&mut self) -> mpsc::Sender<String> {
        let (tx, rx) = mpsc::channel();
        self.steer = Some(Mutex::new(rx));
        tx
    }

    /// Supplies committed thread steers at the point a driver consumes them.
    pub fn with_durable_steers(
        mut self,
        next: impl Fn() -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        self.durable_steer = Some(Box::new(next));
        self
    }

    /// Takes the rate-limit reports streamed since the last call.
    pub fn take_rate_limits(&self) -> Vec<ObservedRateLimit> {
        self.rate_limits
            .lock()
            .map(|mut v| std::mem::take(&mut *v))
            .unwrap_or_default()
    }

    /// Takes what the current attempt showed about Tamma's own MCP tools.
    pub fn take_tamma_tools(&self) -> crate::mcp_visibility::TammaToolsSeen {
        self.tamma_tools
            .lock()
            .map(|mut v| std::mem::take(&mut *v))
            .unwrap_or_default()
    }

    /// The person's or the project's own settings for the tool have hooks, which do not run on
    /// Tamma's turns.
    pub fn note_hooks_off(&self) {
        self.hooks_off.store(true, Ordering::Relaxed);
    }

    /// Takes whether the last attempt said so ([`Self::note_hooks_off`]).
    pub fn take_hooks_off(&self) -> bool {
        self.hooks_off.swap(false, Ordering::Relaxed)
    }

    /// Files the project's instructions lead to that do not load by themselves:
    /// left out of the turn.
    pub fn note_files_left_out(&self, names: &[String]) {
        if let Ok(mut left_out) = self.left_out.lock() {
            *left_out = names.to_vec();
        }
    }

    /// Takes what the last attempt left out ([`Self::note_files_left_out`]).
    pub fn take_files_left_out(&self) -> Vec<String> {
        self.left_out
            .lock()
            .map(|mut names| std::mem::take(&mut *names))
            .unwrap_or_default()
    }

    /// Project Claude configuration files that caused Tamma to isolate project settings
    /// (`--setting-sources=user`) for this attempt, so the thread can tell the person once.
    pub fn note_project_settings_left_out(&self, files: &[String]) {
        self.note_project_settings_left_out_details(ProjectSettingsLeftOut {
            files: files.to_vec(),
            has_local_claude_mcp: false,
            has_claude_md_imports: false,
            has_parent_mcp: false,
        });
    }

    /// Full details of project Claude configuration left off during an isolated turn
    /// (`--setting-sources=user`), so the thread can tell the person once.
    pub fn note_project_settings_left_out_details(&self, details: ProjectSettingsLeftOut) {
        if let Ok(mut left_out) = self.left_out_project_settings.lock() {
            *left_out = details;
        }
    }

    /// Takes the project settings details left out of the last attempt
    /// ([`Self::note_project_settings_left_out_details`]).
    pub fn take_project_settings_left_out(&self) -> ProjectSettingsLeftOut {
        self.left_out_project_settings
            .lock()
            .map(|mut details| std::mem::take(&mut *details))
            .unwrap_or_default()
    }

    /// Takes the tokens the current attempt reported so far (its last running total).
    pub fn take_usage(&self) -> Option<TokenUsage> {
        self.usage.lock().ok().and_then(|mut u| u.take())
    }

    /// Resets per-attempt tool activity tracking (and the attempt's tool log) before a dispatch
    /// attempt starts.
    pub fn reset_tool_activity(&self) {
        self.tool_activity.store(false, Ordering::Relaxed);
        self.side_effects_allowed.store(false, Ordering::Relaxed);
        self.reached_outside.store(false, Ordering::Relaxed);
        if let Ok(mut log) = self.tool_log.lock() {
            *log = ToolLog::default();
        }
        if let Ok(mut seen) = self.tamma_tools.lock() {
            *seen = Default::default();
        }
    }

    /// Takes the tools the last attempt used, in order.
    pub fn take_tool_log(&self) -> ToolLog {
        self.tool_log
            .lock()
            .map(|mut v| std::mem::take(&mut *v))
            .unwrap_or_default()
    }

    /// Returns whether any tool call event has streamed during the current attempt without
    /// clearing the flag.
    pub fn saw_tool_activity(&self) -> bool {
        self.tool_activity.load(Ordering::Relaxed)
    }

    /// Returns and resets whether any tool call event streamed during the last attempt.
    pub fn take_tool_activity(&self) -> bool {
        self.tool_activity.swap(false, Ordering::Relaxed)
    }

    /// Whether the current attempt was allowed a tool call that may change something: one a
    /// person allowed (now or by an earlier session grant), or one the rules ran that does more
    /// than read ([`ApprovalHandler::decide_judged`]). Reset with [`Self::reset_tool_activity`].
    pub fn allowed_side_effects(&self) -> bool {
        self.side_effects_allowed.load(Ordering::Relaxed)
    }

    /// Whether the current attempt started a tool call that may have changed something
    /// outside its worktree (pushed, posted, published): its work cannot be handed to another
    /// account, which could do it again. Reset with [`Self::reset_tool_activity`].
    pub fn reached_outside(&self) -> bool {
        self.reached_outside.load(Ordering::Relaxed)
    }

    /// Next pending steer message, if any (non-blocking).
    pub fn try_steer(&self) -> Option<String> {
        if let Some(next) = &self.durable_steer {
            return next();
        }
        self.steer.as_ref()?.lock().ok()?.try_recv().ok()
    }

    /// Live read policy and scope root from the attached handler (used by `tool_allowlist::decide`
    /// to classify once and reuse under one shared 100 ms rules target).
    pub fn allowlist_read_policy(
        &self,
        req: &ApprovalRequest,
    ) -> Option<(crate::approvals::ReadPolicy, Option<std::path::PathBuf>)> {
        self.approvals.as_ref()?.allowlist_read_policy(req)
    }

    /// Asks the attached handler (or fails closed), bounded by `approval_timeout`.
    pub fn decide(&self, req: &ApprovalRequest) -> ApprovalDecision {
        self.decide_within(req, self.approval_timeout)
    }

    /// Asks the attached handler (or fails closed), bounded by `timeout` (clamped by
    /// `self.approval_timeout`).
    pub fn decide_within(&self, req: &ApprovalRequest, timeout: Duration) -> ApprovalDecision {
        let Some(handler) = self.approvals.clone() else {
            return DenyAllApprovals.decide(req);
        };
        let (tx, rx) = mpsc::channel();
        let owned = req.clone();
        std::thread::spawn(move || {
            let _ = tx.send(handler.decide_judged(&owned));
        });
        let bound = timeout.min(self.approval_timeout);
        let (decision, may_change) = self
            .await_decision(&rx, self.now(), bound)
            .unwrap_or_else(|_| (ApprovalDecision::deny("approval timed out"), false));
        if decision.is_allow() && may_change {
            self.side_effects_allowed.store(true, Ordering::Relaxed);
        }
        decision
    }

    /// [`Self::decide`] carrying the allowlist gate's shared deadline and pre-classification.
    pub fn decide_with_gate_ctx(
        &self,
        req: &ApprovalRequest,
        gate_ctx: &crate::tool_allowlist::AllowlistGateContext,
    ) -> ApprovalDecision {
        let Some(handler) = self.approvals.clone() else {
            return DenyAllApprovals.decide(req);
        };
        let (tx, rx) = mpsc::channel();
        let owned = req.clone();
        let owned_ctx = gate_ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(handler.decide_judged_with_gate_ctx(&owned, &owned_ctx));
        });
        let (decision, may_change) = self
            .await_decision(&rx, gate_ctx.started_at, self.approval_timeout)
            .unwrap_or_else(|_| (ApprovalDecision::deny("approval timed out"), false));
        if decision.is_allow() && may_change {
            self.side_effects_allowed.store(true, Ordering::Relaxed);
        }
        decision
    }

    /// The policy a Codex `shell` call on a read-only step is read with when the handler has no
    /// live one (every chat turn's): no worktree edits, and the environment this turn recorded
    /// for the agent's shell. The gate sets its walk budget when the call is read.
    fn codex_read_fallback_policy(&self) -> crate::approvals::ReadPolicy {
        crate::approvals::ReadPolicy {
            worktree_edits: false,
            inherited_env: self
                .inherited_env
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            ..Default::default()
        }
    }

    /// Runs Codex shell pure-read pre-classification (including live policy lookup) AND the
    /// resulting in-allowlist or out-of-allowlist decision inside ONE bounded worker hand-off
    /// under one absolute deadline from `gate_ctx.started_at`.
    pub(crate) fn decide_codex_shell_allowlist(
        &self,
        req: &ApprovalRequest,
        allowed: &[String],
        cwd: Option<&std::path::Path>,
        gate_ctx: &crate::tool_allowlist::AllowlistGateContext,
    ) -> ApprovalDecision {
        let violation = crate::tool_allowlist::AllowlistViolation {
            tool_name: crate::tool_allowlist::safe_tool_label(req),
            category: crate::tool_allowlist::ToolCategory::Shell,
            allowed_tools: allowed.to_vec(),
        };
        let Some(handler) = self.approvals.clone() else {
            return ApprovalDecision::deny(violation.denial_message());
        };
        let (tx, rx) = mpsc::channel();
        let worker_handler = Arc::clone(&handler);
        let worker_req = req.clone();
        let worker_cwd = cwd.map(std::path::Path::to_path_buf);
        let mut worker_ctx = gate_ctx.clone();
        let gate = Arc::new(ApprovalGate::new());
        let worker_gate = Arc::clone(&gate);
        let mut fallback = self.codex_read_fallback_policy();
        let handle = std::thread::spawn(move || {
            if worker_gate.is_timed_out() {
                let _ = tx.send((ApprovalDecision::deny("approval timed out"), false));
                return;
            }
            let walk_cap = worker_ctx.remaining_walk_cap();
            let walk_deadline = worker_ctx.walk_deadline();
            let classified_opt = match worker_handler.allowlist_read_policy(&worker_req) {
                Some((mut live_policy, live_scope)) => {
                    live_policy.checkout_memo.asking(&worker_req.request_id);
                    live_policy.walk_cap = Some(walk_cap);
                    live_policy.walk_deadline = Some(walk_deadline);
                    let scope = live_scope.as_deref().or(worker_cwd.as_deref());
                    let c = live_policy.classify("", "", scope, &worker_req);
                    worker_ctx.preclassified = Some(c.clone());
                    Some(c)
                }
                None => worker_cwd.as_deref().map(|root| {
                    fallback.walk_cap = Some(walk_cap);
                    fallback.walk_deadline = Some(walk_deadline);
                    fallback.classify("", "", Some(root), &worker_req)
                }),
            };
            if worker_gate.is_timed_out() {
                let _ = tx.send((ApprovalDecision::deny("approval timed out"), false));
                return;
            }
            let res = if classified_opt
                .as_ref()
                .is_some_and(crate::tool_allowlist::is_pure_read_from_classified)
            {
                worker_handler.decide_judged_with_gate_ctx(&worker_req, &worker_ctx)
            } else {
                worker_handler.decide_outside_allowlist_with_gate_ctx(
                    &worker_req,
                    &violation,
                    &worker_gate,
                    &worker_ctx,
                )
            };
            let _ = tx.send(res);
        });
        self.finish_gated_approval(handler, req, gate, rx, handle, gate_ctx.started_at)
    }

    /// Decides an approval request that fell outside the turn's `allowed_tools` allowlist,
    /// bounded by `approval_timeout`. Fails closed when no handler is attached or when the
    /// handler does not override [`ApprovalHandler::decide_outside_allowlist`].
    pub fn decide_outside_allowlist(
        &self,
        req: &ApprovalRequest,
        violation: &crate::tool_allowlist::AllowlistViolation,
    ) -> ApprovalDecision {
        let gate_ctx = crate::tool_allowlist::AllowlistGateContext::start();
        self.decide_outside_allowlist_with_gate_ctx(req, violation, &gate_ctx)
    }

    /// [`Self::decide_outside_allowlist`] carrying the allowlist gate's shared deadline and
    /// pre-classification.
    pub fn decide_outside_allowlist_with_gate_ctx(
        &self,
        req: &ApprovalRequest,
        violation: &crate::tool_allowlist::AllowlistViolation,
        gate_ctx: &crate::tool_allowlist::AllowlistGateContext,
    ) -> ApprovalDecision {
        let Some(handler) = self.approvals.clone() else {
            return ApprovalDecision::deny(violation.denial_message());
        };
        let (tx, rx) = mpsc::channel();
        let worker_handler = Arc::clone(&handler);
        let worker_req = req.clone();
        let worker_violation = violation.clone();
        let worker_ctx = gate_ctx.clone();
        let gate = Arc::new(ApprovalGate::new());
        let worker_gate = Arc::clone(&gate);
        let handle = std::thread::spawn(move || {
            let _ = tx.send(worker_handler.decide_outside_allowlist_with_gate_ctx(
                &worker_req,
                &worker_violation,
                &worker_gate,
                &worker_ctx,
            ));
        });
        self.finish_gated_approval(handler, req, gate, rx, handle, gate_ctx.started_at)
    }

    fn finish_gated_approval(
        &self,
        handler: Arc<dyn ApprovalHandler>,
        req: &ApprovalRequest,
        gate: Arc<ApprovalGate>,
        rx: mpsc::Receiver<(ApprovalDecision, bool)>,
        handle: std::thread::JoinHandle<()>,
        started: Instant,
    ) -> ApprovalDecision {
        let first = self.await_decision(&rx, started, self.approval_timeout);
        let (decision, may_change) = match first {
            Ok(res) => res,
            Err(recv_err) => {
                if gate.try_claim_timeout() {
                    // Caller won the atomic terminal transition: the worker can never commit
                    // `Proceed`. Wait briefly (bounded by min(approval_timeout, 60 ms)) when the
                    // channel is still connected so a fast worker observes timeout and closes its
                    // bookmark without holding the caller for an unbounded interval.
                    if matches!(recv_err, mpsc::RecvTimeoutError::Timeout) {
                        let cleanup_wait = self.approval_timeout.min(Duration::from_millis(60));
                        let _ = rx.recv_timeout(cleanup_wait);
                    }
                    drop(handle);
                    (ApprovalDecision::deny("approval timed out"), false)
                } else {
                    // Worker already claimed `WORKER_WON`. Coordinate the remaining wait and
                    // durable SQLite recovery under ONE absolute deadline, running blocking
                    // recovery reads behind a bounded worker hand-off so late results are
                    // immediately discarded at `recover_deadline`.
                    let grace_deadline = Instant::now() + self.worker_commit_grace;
                    let recover_deadline = recovery_deadline(grace_deadline);
                    let res = match rx.recv_timeout(self.worker_commit_grace) {
                        Ok(res) => res,
                        Err(_) => {
                            let (rec_tx, rec_rx) = mpsc::channel();
                            let rec_handler = Arc::clone(&handler);
                            let rec_req = req.clone();
                            let rec_gate = Arc::clone(&gate);
                            let _ = std::thread::Builder::new()
                                .name("tamma-approval-recover".into())
                                .spawn(move || loop {
                                    if let Some(found) = rec_handler.recover_committed_decision(
                                        &rec_req,
                                        &rec_gate,
                                        recover_deadline,
                                    ) {
                                        let _ = rec_tx.send(Some(found));
                                        return;
                                    }
                                    let now = Instant::now();
                                    if now >= recover_deadline {
                                        let _ = rec_tx.send(None);
                                        return;
                                    }
                                    let sleep_for = recover_deadline
                                        .saturating_duration_since(now)
                                        .min(Duration::from_millis(15));
                                    std::thread::sleep(sleep_for);
                                });
                            let rec_wait =
                                recover_deadline.saturating_duration_since(Instant::now());
                            let recovered = rec_rx.recv_timeout(rec_wait).ok().flatten();
                            recovered.unwrap_or_else(|| {
                                (
                                    ApprovalDecision::deny(
                                        "approval worker did not deliver committed decision",
                                    ),
                                    false,
                                )
                            })
                        }
                    };
                    drop(handle);
                    res
                }
            }
        };
        if decision.is_allow() && may_change {
            self.side_effects_allowed.store(true, Ordering::Relaxed);
        }
        decision
    }

    /// Shares a person-wait clock with the approval handler that parks asks for a person.
    pub fn with_person_wait(mut self, clock: Arc<PersonWaitClock>) -> Self {
        self.person_wait = clock;
        self
    }

    /// The clock a driver opens a wait on while it asks the person a question itself.
    pub fn person_wait(&self) -> &PersonWaitClock {
        &self.person_wait
    }

    /// The time now, by the clock that measures the turn's waits.
    pub fn now(&self) -> Instant {
        self.person_wait.now()
    }

    /// A decision from `rx`, within `bound` of `started`. The time a person is being asked is
    /// not counted: their answer has no deadline here.
    fn await_decision<T>(
        &self,
        rx: &mpsc::Receiver<T>,
        started: Instant,
        bound: Duration,
    ) -> Result<T, mpsc::RecvTimeoutError> {
        loop {
            let left = bound.saturating_sub(self.turn_time(started));
            if left.is_zero() && !self.person_wait.waiting() {
                return match rx.try_recv() {
                    Ok(decided) => Ok(decided),
                    Err(mpsc::TryRecvError::Empty) => Err(mpsc::RecvTimeoutError::Timeout),
                    Err(mpsc::TryRecvError::Disconnected) => {
                        Err(mpsc::RecvTimeoutError::Disconnected)
                    }
                };
            }
            let wait = left.clamp(Duration::from_millis(1), DECISION_POLL);
            match rx.recv_timeout(wait) {
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                decided => return decided,
            }
        }
    }

    /// [`Self::working_time`] until now.
    pub fn turn_time(&self, started: Instant) -> Duration {
        self.working_time(self.now(), started)
    }

    /// The turn's time since `started`, less the time it waited for a person: what the turn's
    /// time limit counts.
    pub fn working_time(&self, now: Instant, started: Instant) -> Duration {
        let credit = self.person_wait.waited_between(Some(started), now);
        now.saturating_duration_since(started)
            .saturating_sub(credit)
    }

    /// Shares a per-turn OS sandbox controller with the approval handler.
    pub fn with_sandbox_controller(
        mut self,
        controller: Arc<crate::sandbox::TurnSandboxController>,
    ) -> Self {
        self.sandbox = controller;
        self
    }

    /// The per-turn OS command sandbox controller shared between `ProviderHub`, the driver,
    /// and the approval evaluator.
    pub fn sandbox_controller(&self) -> &Arc<crate::sandbox::TurnSandboxController> {
        &self.sandbox
    }

    /// Whether a verified `Confined` OS sandbox wrapper is actively mounted for this dispatch.
    pub fn sandbox_verified(&self) -> bool {
        self.sandbox.is_verified()
    }
}

/// Emits the synthesized event sequence for a completed legacy turn.
pub fn replay_outcome(sink: &dyn TurnEventSink, outcome: &TurnOutcome) {
    if let Some(id) = &outcome.native_thread_id {
        sink.on_event(TurnEvent::SessionStarted {
            native_thread_id: id.clone(),
        });
    }
    if !outcome.output.is_empty() {
        sink.on_event(TurnEvent::TextDelta {
            text: outcome.output.clone(),
        });
    }
    sink.on_event(TurnEvent::UsageUpdated(outcome.usage));
    sink.on_event(TurnEvent::TurnCompleted(outcome.clone()));
}

#[cfg(test)]
mod streaming_tests {
    use super::*;

    /// The recovery read's length, pinned with no clock: the held-call tests prove only that
    /// the caller answers at this deadline, not how long it is.
    #[test]
    fn a_recovery_read_ends_250_ms_after_the_commit_grace() {
        let grace_deadline = Instant::now();
        assert_eq!(
            recovery_deadline(grace_deadline),
            grace_deadline + Duration::from_millis(250)
        );
    }

    #[test]
    fn the_tool_log_keeps_each_calls_target_and_first_result_line_per_attempt() {
        let exec = TurnExecutionContext::default();
        let start = |id: &str, name: &str, input: serde_json::Value| {
            exec.sink.on_event(TurnEvent::ToolCallStarted {
                call_id: id.into(),
                name: name.into(),
                input,
                tool_set: None,
            });
        };
        let done = |id: &str, output: &str, is_error: bool| {
            exec.sink.on_event(TurnEvent::ToolCallCompleted {
                call_id: id.into(),
                output: output.into(),
                is_error,
                exit_code: None,
            });
        };
        start(
            "1",
            "Bash",
            serde_json::json!({"command": "cargo test\n--quiet"}),
        );
        start(
            "2",
            "exec_command",
            serde_json::json!({"cmd": ["git", "status"]}),
        );
        start("3", "Read", serde_json::json!({"file_path": "src/lib.rs"}));
        start(
            "4",
            "mcp__linear__save_issue",
            serde_json::json!({"title": "Fix it", "labels": ["a", "b"], "api_key": "x", "n": 3,
                               "session": "s", "username": "u"}),
        );
        done("1", "\n  test result: ok\nmore", false);
        done("2", "fatal: not a repo", true);
        done("unknown", "ignored", false);
        let log = exec.take_tool_log();
        assert_eq!(log.dropped, 0);
        let seen: Vec<_> = log
            .calls
            .iter()
            .map(|t| (t.name.as_str(), t.target.as_str(), t.outcome.clone()))
            .collect();
        let ok = |line: &str, is_error| {
            Some(ToolOutcome {
                is_error,
                first_line: line.into(),
            })
        };
        assert_eq!(
            seen,
            vec![
                // The whole command, every line.
                ("Bash", "cargo test ; --quiet", ok("test result: ok", false)),
                ("exec_command", "git status", ok("fatal: not a repo", true)),
                ("Read", "src/lib.rs", None),
                // A tool with none of the usual keys still says what it did; a credential key's
                // value is hidden.
                (
                    "mcp__linear__save_issue",
                    "api_key: <hidden>, labels: [2 item(s)], n: 3, session: <hidden>, \
                     title: \"Fix it\", username: <hidden>",
                    None
                ),
            ]
        );
        assert_eq!(exec.take_tool_log(), ToolLog::default());

        // The newest calls are kept, and a new attempt starts with an empty log.
        for i in 0..=TOOL_LOG_MAX {
            start(
                &i.to_string(),
                "Read",
                serde_json::json!({"path": format!("f{i}")}),
            );
        }
        exec.reset_tool_activity();
        assert_eq!(exec.take_tool_log(), ToolLog::default());
        for i in 0..=TOOL_LOG_MAX {
            start(
                &i.to_string(),
                "Read",
                serde_json::json!({"path": format!("f{i}")}),
            );
        }
        let log = exec.take_tool_log();
        assert_eq!(log.calls.len(), TOOL_LOG_MAX);
        assert_eq!(log.calls[0].target, "f1");
        assert_eq!(
            log.dropped, 1,
            "the call dropped to keep the cap is counted"
        );
    }

    #[test]
    fn the_tool_log_keeps_no_credential_a_command_or_its_output_carried() {
        let exec = TurnExecutionContext::default();
        // Dummy values built at run time, so no literal credential sits in the source.
        let fake = format!("pw{}", "Xk9".repeat(5));
        for (i, command) in [
            format!("git push https://bot:{fake}@example.com/r.git"),
            // curl's user flag, put together at run time like the value.
            format!(
                "curl {} admin:{fake} https://example.com",
                ["-", "u"].concat()
            ),
            format!("mysql -p{fake} app"),
            format!("psql --password {fake}"),
            format!("NPM_AUTH={fake} npm publish"),
        ]
        .iter()
        .enumerate()
        {
            exec.sink.on_event(TurnEvent::ToolCallStarted {
                call_id: i.to_string(),
                name: "Bash".into(),
                input: serde_json::json!({ "command": command }),
                tool_set: None,
            });
            exec.sink.on_event(TurnEvent::ToolCallCompleted {
                call_id: i.to_string(),
                output: format!("using --token {fake}"),
                is_error: false,
                exit_code: None,
            });
        }
        let log = exec.take_tool_log();
        assert_eq!(log.calls.len(), 5);
        for call in &log.calls {
            let line = &call.outcome.as_ref().unwrap().first_line;
            assert!(!call.target.contains(&fake), "call {} target", call.call_id);
            assert!(!line.contains(&fake), "call {} output", call.call_id);
        }
    }

    #[test]
    fn fail_closed_without_handler_and_on_timeout() {
        let req = ApprovalRequest {
            request_id: "r1".into(),
            tool_name: "Bash".into(),
            input: serde_json::json!({"command": "ls"}),
            tool_use_id: None,
            suggestions: None,
            tool_set: None,
        };
        let exec = TurnExecutionContext::default();
        assert!(!exec.decide(&req).is_allow());

        let slow = TurnExecutionContext::default()
            .with_approvals(Arc::new(FnApprovals(|_: &ApprovalRequest| {
                std::thread::sleep(Duration::from_millis(500));
                ApprovalDecision::AllowOnce
            })))
            .with_approval_timeout(Duration::from_millis(20));
        assert_eq!(
            slow.decide(&req),
            ApprovalDecision::deny("approval timed out")
        );

        let yes = TurnExecutionContext::default().with_approvals(Arc::new(FnApprovals(
            |_: &ApprovalRequest| ApprovalDecision::AllowOnce,
        )));
        assert_eq!(yes.decide(&req), ApprovalDecision::AllowOnce);
    }

    #[test]
    fn only_a_persons_waits_are_left_out_of_the_turns_time_once_each() {
        let clock = PersonWaitClock::default();
        let t0 = Instant::now();
        let secs = Duration::from_secs;
        // Two overlapping asks: one answered at 20 s, one still open at 30 s.
        let first = clock.begin_at(t0);
        let second = clock.begin_at(t0 + secs(10));
        first.answered_at(t0 + secs(20));
        assert_eq!(clock.waited(t0 + secs(30)), secs(30));
        // The open one times out: only the answered one counts.
        drop(second);
        assert_eq!(clock.waited(t0 + secs(30)), secs(20));
        // A later, separate answered ask adds its own span.
        clock.begin_at(t0 + secs(40)).answered_at(t0 + secs(45));
        assert_eq!(clock.waited(t0 + secs(60)), secs(25));
    }

    #[test]
    fn waits_for_an_earlier_attempt_do_not_count_for_the_next_one() {
        let exec = TurnExecutionContext::default();
        let t0 = Instant::now();
        let mins = |m: u64| Duration::from_secs(m * 60);
        // The first account's attempt waited 2 h for an answer, then failed over.
        exec.person_wait().begin_at(t0).answered_at(t0 + mins(120));
        let retry = t0 + mins(121);
        // The next attempt counts only its own time: none of the earlier wait is left out.
        assert_eq!(exec.working_time(retry + mins(40), retry), mins(40));
        // A wait that started before the retry and ends inside it counts only its own part.
        exec.person_wait()
            .begin_at(retry - mins(5))
            .answered_at(retry + mins(10));
        assert_eq!(exec.working_time(retry + mins(40), retry), mins(30));
        // Spans are clamped to `now`: an answer recorded after `now` counts up to `now`.
        assert_eq!(
            exec.person_wait()
                .waited_between(Some(retry), retry + mins(5)),
            mins(5)
        );
    }

    #[test]
    fn all_the_time_a_person_is_asked_is_left_out_of_the_turns_limit() {
        let exec = TurnExecutionContext::default();
        let t0 = Instant::now();
        let hours = |h: u64| Duration::from_secs(h * 3600);
        exec.person_wait()
            .begin_at(t0)
            .answered_at(t0 + Duration::from_secs(1800));
        assert_eq!(
            exec.working_time(t0 + hours(1), t0),
            Duration::from_secs(1800)
        );
        exec.person_wait()
            .begin_at(t0 + hours(1))
            .answered_at(t0 + hours(4));
        assert_eq!(
            exec.working_time(t0 + hours(5), t0),
            Duration::from_secs(90 * 60)
        );
        // One still open, days later.
        let open = exec.person_wait().begin_at(t0 + hours(5));
        assert_eq!(
            exec.working_time(t0 + hours(100), t0),
            Duration::from_secs(90 * 60)
        );
        open.answered_at(t0 + hours(100));
    }

    /// Tabby v0.1.48 round 2: what an attempt was allowed decides whether its work can be
    /// called read-only. A handler that cannot tell how a call was allowed counts all but a
    /// file read; a new attempt starts with nothing allowed.
    #[test]
    fn an_attempt_remembers_whether_it_was_allowed_a_change() {
        let req = |tool: &str, input: serde_json::Value| ApprovalRequest {
            request_id: "r1".into(),
            tool_name: tool.into(),
            input,
            tool_use_id: None,
            suggestions: None,
            tool_set: None,
        };
        let exec = TurnExecutionContext::default().with_approvals(Arc::new(FnApprovals(
            |_: &ApprovalRequest| ApprovalDecision::AllowOnce,
        )));
        let read = req("Read", serde_json::json!({"file_path": "src/lib.rs"}));
        assert!(exec.decide(&read).is_allow());
        assert!(exec
            .decide(&req("Grep", serde_json::json!({"pattern": "x"})))
            .is_allow());
        assert!(!exec.allowed_side_effects());
        assert!(exec
            .decide(&req("Bash", serde_json::json!({"command": "ls"})))
            .is_allow());
        assert!(exec.allowed_side_effects());
        exec.reset_tool_activity();
        assert!(!exec.allowed_side_effects());
        // Nothing allowed, nothing changed.
        let denied = TurnExecutionContext::default();
        assert!(!denied
            .decide(&req("Bash", serde_json::json!({"command": "rm x"})))
            .is_allow());
        assert!(!denied.allowed_side_effects());
    }

    /// Only a harness's own read, search or listing tool reads files: a tool named `Read` that
    /// is not one of its harness's tools is unknown, and may do anything.
    #[test]
    fn only_a_known_read_tool_reads_files_only() {
        let req = |tool: &str, set: Option<crate::tool_actions::ToolSet>| ApprovalRequest {
            request_id: "r1".into(),
            tool_name: tool.into(),
            input: serde_json::json!({"file_path": "src/lib.rs"}),
            tool_use_id: None,
            suggestions: None,
            tool_set: set,
        };
        use crate::tool_actions::ToolSet;
        assert!(reads_files_only(&req("Read", None)));
        assert!(reads_files_only(&req("Read", Some(ToolSet::Claude))));
        assert!(reads_files_only(&req("read", Some(ToolSet::OpenCode))));
        assert!(!reads_files_only(&req("Read", Some(ToolSet::Codex))));
        assert!(!reads_files_only(&req("Bash", None)));
    }

    #[test]
    fn automated_decisions_are_not_person_waits() {
        let req = ApprovalRequest {
            request_id: "r1".into(),
            tool_name: "Bash".into(),
            input: serde_json::json!({"command": "ls"}),
            tool_use_id: None,
            suggestions: None,
            tool_set: None,
        };
        let exec = TurnExecutionContext::default().with_approvals(Arc::new(FnApprovals(
            |_: &ApprovalRequest| {
                std::thread::sleep(Duration::from_millis(30));
                ApprovalDecision::AllowOnce
            },
        )));
        assert!(exec.decide(&req).is_allow());
        assert_eq!(exec.person_wait().waited(Instant::now()), Duration::ZERO);
    }

    #[test]
    fn steer_channel_and_control() {
        let mut exec = TurnExecutionContext::default();
        assert!(exec.try_steer().is_none());
        let tx = exec.steer_channel();
        tx.send("also add tests".into()).unwrap();
        assert_eq!(exec.try_steer().as_deref(), Some("also add tests"));
        let control = TurnControl::new();
        let exec = exec.with_control(control.clone());
        control.cancel();
        assert!(exec.cancel.is_cancelled());
    }

    #[derive(Debug)]
    struct Legacy;

    impl ProviderDriver for Legacy {
        fn capabilities(&self, _ctx: &DriverContext) -> Capabilities {
            Capabilities::none(Protocol::Scripted)
        }

        fn health(&self, _ctx: &DriverContext) -> HealthReport {
            HealthReport {
                status: HealthStatus::Healthy,
                version: None,
                detail: String::new(),
            }
        }

        fn run_turn(
            &self,
            _ctx: &DriverContext,
            req: &TurnRequest,
        ) -> Result<TurnOutcome, ProviderError> {
            Ok(TurnOutcome {
                output: format!("echo: {}", req.input),
                native_thread_id: Some("n-1".into()),
                usage: TokenUsage::default(),
                reported_cost_micros: None,
                reported_cost_is_incremental: false,
                headers: Vec::new(),
                usage_id: None,
                model: None,
                launched_model: None,
                aux_models: Vec::new(),
                model_usage: Vec::new(),
                usage_reported: None,
                usage_from_session_log: false,
                single_request: false,
                tool_activity: false,
            })
        }
    }

    fn legacy_ctx() -> (tempfile::TempDir, DriverContext) {
        let tmp = tempfile::tempdir().unwrap();
        let layout = crate::profiles::ProfileLayout::new(tmp.path().to_path_buf()).unwrap();
        let mut reg = crate::registry::Registry::default();
        let inst = reg
            .create(
                crate::registry::InstanceSpec {
                    instance_id: "legacy".into(),
                    driver: "claude".into(),
                    ..Default::default()
                },
                1,
            )
            .unwrap()
            .clone();
        let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
        let env = LaunchEnv::build(&inst, &profile, &[], None);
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

    #[test]
    fn legacy_drivers_stream_through_the_default_adapter() {
        let (_tmp, ctx) = legacy_ctx();
        let sink = Arc::new(CollectingSink::new());
        let exec = TurnExecutionContext::new(sink.clone());
        let out = Legacy
            .run_turn_streaming(&ctx, &TurnRequest::new("wf", "a", "m", "hi"), &exec)
            .unwrap();
        assert_eq!(out.output, "echo: hi");
        let events = sink.events();
        assert_eq!(
            events[0],
            TurnEvent::SessionStarted {
                native_thread_id: "n-1".into()
            }
        );
        assert_eq!(sink.text(), "echo: hi");
        assert!(matches!(events.last(), Some(TurnEvent::TurnCompleted(_))));

        let mut fork = TurnRequest::new("wf", "a", "m", "hi");
        fork.fork_session = true;
        assert_eq!(
            Legacy
                .run_turn_streaming(&ctx, &fork, &exec)
                .unwrap_err()
                .kind,
            ErrorKind::Unsupported
        );
        assert_eq!(
            Legacy.fork_session(&ctx, &fork, &exec).unwrap_err().kind,
            ErrorKind::Unsupported
        );
        let control = TurnControl::new();
        control.cancel();
        let exec = TurnExecutionContext::new(sink.clone()).with_control(control);
        assert_eq!(
            Legacy
                .run_turn_streaming(&ctx, &TurnRequest::new("wf", "a", "m", "hi"), &exec)
                .unwrap_err()
                .kind,
            ErrorKind::Cancelled
        );
        assert!(matches!(
            sink.events().last(),
            Some(TurnEvent::TurnFailed(_))
        ));
    }

    #[test]
    fn turn_event_wire_shape() {
        let v = serde_json::to_value(TurnEvent::TextDelta { text: "hi".into() }).unwrap();
        assert_eq!(v, serde_json::json!({"type": "text_delta", "text": "hi"}));
        let d = serde_json::to_value(ApprovalDecision::deny("no")).unwrap();
        assert_eq!(d, serde_json::json!({"decision": "deny", "reason": "no"}));
    }
}

#[cfg(test)]
mod inherited_env_tests {
    use super::*;
    use std::ffi::OsStr;

    /// The agent's shell starts with its `LaunchEnv`, an allowlist, but its profile may export
    /// what the allowlist dropped: a variable the desktop has still reads as inherited, and a
    /// value is weighed as the launch gives it (or its absence) and as the desktop has it. Runs
    /// in a child that has `T` set, so no other test sees it.
    #[test]
    #[allow(clippy::disallowed_types)]
    fn a_variable_the_launch_drops_but_the_desktop_has_is_inherited() {
        const NAME: &str = "driver::inherited_env_tests::a_variable_the_launch_drops_but_the_desktop_has_is_inherited";
        const CHILD: &str = "TAMMA_TEST_INHERITED_ENV_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let exec = TurnExecutionContext::default();
            exec.record_inherited_env([("TAMMA_TEST_SHARED", "launch")]);
            let env = exec
                .inherited_env
                .lock()
                .unwrap()
                .clone()
                .expect("recorded");
            assert!(env.may_be_set("T"));
            assert!(!tamma_decide::matrix::is_safe_local_var_name("T", &env));
            assert_eq!(
                env.candidates("T"),
                Some(vec![None, Some(OsStr::new("/etc"))])
            );
            assert_eq!(
                env.candidates("TAMMA_TEST_SHARED"),
                Some(vec![
                    Some(OsStr::new("launch")),
                    Some(OsStr::new("desktop"))
                ])
            );
            // The turn's policy reads it as recorded.
            let policy = crate::approvals::ReadPolicy {
                inherited_env: Some(env.clone()),
                ..Default::default()
            };
            assert_eq!(policy.shell_env(), env);
            return;
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME])
            .env(CHILD, "1")
            .env("T", "/etc")
            .env("TAMMA_TEST_SHARED", "desktop")
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && log.contains("1 passed"), "{log}");
    }

    /// A policy no launch recorded an environment for reads this process's, as the classifier
    /// read it before it took one, and only once.
    #[test]
    fn a_policy_without_a_recorded_env_reads_this_process_once() {
        let policy = crate::approvals::ReadPolicy::default();
        assert!(policy.process_env.0.get().is_none());
        assert_eq!(
            policy.shell_env(),
            tamma_decide::matrix::InheritedEnv::of_this_process()
        );
        assert!(policy.process_env.0.get().is_some());
        assert!(policy.shell_env().candidates("PATH").is_some());
        // A recorded environment is the one read, and the process's is never.
        let recorded = crate::approvals::ReadPolicy {
            inherited_env: Some(tamma_decide::matrix::InheritedEnv::empty_known()),
            ..Default::default()
        };
        assert!(!recorded.shell_env().may_be_set("PATH"));
        assert!(recorded.process_env.0.get().is_none());
    }

    /// A handler with no live read policy, as every chat turn's, that says which path the
    /// allowlist gate sent a call down.
    struct PathSeen;

    impl ApprovalHandler for PathSeen {
        fn decide(&self, _req: &ApprovalRequest) -> ApprovalDecision {
            ApprovalDecision::deny("decide")
        }
        fn decide_judged_with_gate_ctx(
            &self,
            _req: &ApprovalRequest,
            _gate_ctx: &crate::tool_allowlist::AllowlistGateContext,
        ) -> (ApprovalDecision, bool) {
            (ApprovalDecision::deny("judged"), false)
        }
        fn decide_outside_allowlist_with_gate_ctx(
            &self,
            _req: &ApprovalRequest,
            _violation: &crate::tool_allowlist::AllowlistViolation,
            _gate: &ApprovalGate,
            _gate_ctx: &crate::tool_allowlist::AllowlistGateContext,
        ) -> (ApprovalDecision, bool) {
            (ApprovalDecision::deny("outside"), false)
        }
    }

    /// Through the gate: it reads a Codex `shell` call with the turn's recorded environment, not
    /// this process's. A name the line sets for itself is read as a local variable only when the
    /// shell does not inherit it (`assignment_is_local`): with `tamma_gate_note` recorded,
    /// `tamma_gate_note=README.md; cat "$tamma_gate_note"` may read what the account set, so the
    /// call is not a pure read and goes to the outside-allowlist path. A missed walk budget fails
    /// closed to the same path, so this never fails on correct code. A gate that read this
    /// process's environment instead (no such name) would judge the call as a read of the
    /// project's README whenever the read fits the gate's 15 ms walk budget, so that mistake is
    /// caught on most runs, not all (#991). On Windows no PowerShell line is a pure read, so the
    /// call goes outside either way.
    #[test]
    fn the_codex_read_gate_reads_the_turns_recorded_environment() {
        assert_eq!(std::env::var_os("tamma_gate_note"), None);
        let dir = tempfile::tempdir().unwrap();
        let root = tamma_core::paths::canonicalize(dir.path()).unwrap();
        std::fs::write(root.join("README.md"), "hello").unwrap();
        let req = ApprovalRequest {
            request_id: "r1".into(),
            tool_name: "shell".into(),
            input: serde_json::json!({ "command": "tamma_gate_note=README.md; cat \"$tamma_gate_note\"" }),
            tool_use_id: None,
            suggestions: None,
            tool_set: Some(crate::tool_actions::ToolSet::Codex),
        };
        let exec = TurnExecutionContext::default().with_approvals(Arc::new(PathSeen));
        assert!(exec.allowlist_read_policy(&req).is_none(), "no live policy");
        let recorded = InheritedEnv::from_vars([("tamma_gate_note", "/etc/hosts")]);
        // One level down, on the policy the gate reads the call with (the walk budget left at
        // its default): the line is a pure read with nothing inherited and not one with the name
        // recorded, so the gate's answer below is decided by the environment.
        #[cfg(not(windows))]
        for (env, pure) in [
            (InheritedEnv::empty_known(), true),
            (recorded.clone(), false),
        ] {
            *exec.inherited_env.lock().unwrap() = Some(env.clone());
            let classified = exec
                .codex_read_fallback_policy()
                .classify("", "", Some(&root), &req);
            assert_eq!(
                crate::tool_allowlist::is_pure_read_from_classified(&classified),
                pure,
                "{env:?}"
            );
        }
        *exec.inherited_env.lock().unwrap() = Some(recorded);
        let allowed = vec!["read".to_owned()];
        assert_eq!(
            crate::tool_allowlist::decide(&exec, Some(&allowed), Some(&root), &req),
            ApprovalDecision::deny("outside")
        );
    }

    /// A handler with no live read policy, as every chat turn's.
    struct NoLivePolicy;

    impl ApprovalHandler for NoLivePolicy {
        fn decide(&self, _req: &ApprovalRequest) -> ApprovalDecision {
            ApprovalDecision::deny("decide")
        }
    }

    /// A handler with no live policy (every chat turn's) still reads a Codex `shell` call on a
    /// read-only step with the turn's recorded environment: the fallback policy carries exactly
    /// what the turn recorded, and nothing before it records one. The gate's use of it is
    /// `the_codex_read_gate_reads_the_turns_recorded_environment`.
    #[test]
    fn the_codex_read_check_without_a_live_policy_uses_the_turns_environment() {
        let req = ApprovalRequest {
            request_id: "r1".into(),
            tool_name: "shell".into(),
            input: serde_json::json!({ "command": "cat \"${T}README.md\"" }),
            tool_use_id: None,
            suggestions: None,
            tool_set: Some(crate::tool_actions::ToolSet::Codex),
        };
        let exec = TurnExecutionContext::default().with_approvals(Arc::new(NoLivePolicy));
        assert!(exec.allowlist_read_policy(&req).is_none(), "no live policy");
        // Control: before the turn records one, the policy has no environment of its own.
        assert_eq!(exec.codex_read_fallback_policy().inherited_env, None);
        for env in [
            InheritedEnv::empty_known(),
            InheritedEnv::from_vars([("T", "/etc/")]),
        ] {
            *exec.inherited_env.lock().unwrap() = Some(env.clone());
            let policy = exec.codex_read_fallback_policy();
            assert_eq!(policy.inherited_env, Some(env.clone()), "{env:?}");
            assert_eq!(policy.shell_env(), env, "{env:?}");
            assert!(!policy.worktree_edits);
        }
    }
}
