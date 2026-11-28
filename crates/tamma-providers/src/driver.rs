//! The provider driver contract (D3-2 AC1).
//!
//! A [`ProviderDriver`] runs inside an already-verified instance context (isolated launch env
//! and profile). It describes its [`Capabilities`] up front, normalizes every native failure into
//! the [`ErrorKind`] taxonomy at the integration boundary, and keeps native session handles
//! opaque. Quiet operations (`health`, `probe_usage`) never start a model session, invoke hooks,
//! open a login browser or create a paid turn.

use std::fmt::Debug;
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::handoff::ContextHandoff;
use crate::launch_env::LaunchEnv;
use crate::registry::ProviderInstance;
use crate::usage::{UsageSnapshot, WindowKind};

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
    /// A provider-side or local spend cap refused the request.
    BudgetExceeded,
    /// The driver does not support the requested operation (no effect happened).
    Unsupported,
    /// The operation was cancelled by the operator.
    Cancelled,
    Unknown,
}

impl ErrorKind {
    pub fn is_transient(self) -> bool {
        matches!(self, ErrorKind::RateLimited | ErrorKind::Unavailable)
    }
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
    /// The native effect may or may not have happened (e.g. reply lost after send).
    #[serde(default)]
    pub outcome_uncertain: bool,
}

impl ProviderError {
    pub fn new(kind: ErrorKind, message: impl AsRef<str>) -> Self {
        ProviderError {
            kind,
            message: tamma_core::redact::sanitize(message.as_ref(), 1024),
            window_id: None,
            window_kind: None,
            model: None,
            resets_at_ms: None,
            retry_after_ms: None,
            outcome_uncertain: false,
        }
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
}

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
            notes: Vec::new(),
        }
    }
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_input_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
}

impl TokenUsage {
    pub fn total(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.cached_input_tokens)
            .saturating_add(self.reasoning_tokens)
    }
}

/// A completed turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnOutcome {
    pub output: String,
    #[serde(default)]
    pub native_thread_id: Option<String>,
    #[serde(default)]
    pub usage: TokenUsage,
    /// Provider-reported charge in micro-USD (authoritative over local estimates).
    #[serde(default)]
    pub reported_cost_micros: Option<i64>,
    /// Response headers for Tier-2 passive telemetry.
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    /// Stable provider usage id for idempotent ledger entries.
    #[serde(default)]
    pub usage_id: Option<String>,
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

/// The driver contract. Calls are blocking; the daemon runs them on blocking threads without
/// holding the hub lock.
pub trait ProviderDriver: Send + Sync + Debug {
    fn capabilities(&self, ctx: &DriverContext) -> Capabilities;

    /// Quiet health: version/protocol probe only.
    fn health(&self, ctx: &DriverContext) -> HealthReport;

    /// Quiet Tier-1 usage probe.
    fn probe_usage(&self, _ctx: &DriverContext) -> Result<UsageSnapshot, ProviderError> {
        Err(ProviderError::unsupported(
            "usage probing is not supported by this driver",
        ))
    }

    fn run_turn(
        &self,
        ctx: &DriverContext,
        req: &TurnRequest,
    ) -> Result<TurnOutcome, ProviderError>;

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
