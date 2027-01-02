//! `ProviderHub`: the single coordinator for provider accounts, routing, failover, handoff,
//! quota observations, credit redemption and spend admission.
//!
//! All state lives behind one mutex and is persisted atomically to
//! `TAMMA_HOME/providers/state.json` after every mutation. Driver calls (turns, probes, health,
//! redemption) run **without** the lock; their results are applied afterwards under an attempt
//! fence, so a stale callback can never mutate a workflow that has moved on. Every state change
//! emits `PROVIDER.*` events through the [`EventSink`] in commit order.

#[cfg(test)]
mod env_tests;
#[cfg(test)]
#[cfg(unix)]
mod quiet_check_tests;

#[cfg(test)]
#[cfg(unix)]
mod tool_lookup_tests;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::chains::{
    evaluate, sibling_subscriptions, CandidateDecision, ChainConfig, ChainEntry, Exclusion,
    ModelTier, Oracle, ProviderChain, RoutingRequest, SwitchContext, SwitchMode,
};
use crate::clock::{rfc3339, Clock, SystemClock};
use crate::cost::{format_usd, Attribution, Bucket, CostLedger, Micros, Period, PriceBook};
use crate::credits::{CreditLedger, Redemption, RedemptionStatus};
use crate::driver::{
    check_turn_options, model_options, trim_turn_options, Capabilities, DriverContext,
    DriverFactory, ErrorKind, HealthReport, McpServerSpec, ProviderError, RedeemOutcome,
    TokenUsage, TurnExecutionContext, TurnOptions, TurnOutcome, TurnRequest,
};
use crate::drivers::OfficialDriverFactory;
use crate::error::HubError;
use crate::events::{self as ev, EventSink, ProviderEvent};
use crate::handoff::{
    CanonicalRun, ContextHandoff, HandoffStatus, Interruption, Lineage, SuppliedContext,
};
use crate::ids::{Billing, DriverKind, ProviderInstanceId};
use crate::launch_env::LaunchEnv;
use crate::lease::AttemptCoordinator;
use crate::profiles::ProfileLayout;
use crate::registry::{
    CredentialBinding, InstanceSpec, InstanceState, InstanceUpdateSpec, ProviderInstance, Registry,
};
use crate::roles::Standing;
use crate::setup::{LoginOutcome, LoginRegistry, LoginView};
use crate::usage::{PlanLimit, ProbeApply, Unavailability, UsageSample, UsageState, UsageWindow};

/// 2: removing an account frees its id (version 1 kept a tombstone that blocked it forever).
const STATE_VERSION: u32 = 2;

/// Beside `state.json`: the file as a version from before the 15 canonical roles saved it,
/// kept once when this version first moves its rankings, so that version can be restored.
pub const PRE_CANONICAL_BACKUP: &str = "state.pre-roles-canonical.json";

/// Where provider processes inherit their base environment from.
#[derive(Debug, Clone)]
pub enum AmbientEnv {
    /// The daemon's own process environment (filtered through the allowlist).
    Process,
    /// A fixed environment (tests, simulations).
    Fixed(Vec<(String, String)>),
}

/// Hub construction parameters.
#[derive(Debug, Clone)]
pub struct HubConfig {
    /// `TAMMA_HOME/providers`.
    pub providers_dir: PathBuf,
    pub factory: Arc<dyn DriverFactory>,
    pub clock: Arc<dyn Clock>,
    pub ambient: AmbientEnv,
    /// MCP servers injected into **every** launched harness session through the isolated
    /// per-session config (e.g. the `tamma mcp` control-plane bridge resolved by `tammad`).
    /// A per-turn server with the same name wins.
    pub default_mcp_servers: Vec<McpServerSpec>,
    /// Secret providers for Settings credential variables (`None`: not available).
    pub secrets: Option<Arc<tamma_secrets::SecretRegistry>>,
    /// Where accounts' secret variables are kept (the OS keychain in `tammad`).
    pub env_secrets: Arc<dyn crate::env_secrets::EnvSecretStore>,
    /// Checks that a saved sign-in exists in the system keychain, without reading it (the
    /// real keychain in `tammad`; never in tests).
    pub sign_in_keychain: Arc<dyn crate::sign_ins::KeychainItems>,
}

impl HubConfig {
    pub fn new(providers_dir: PathBuf) -> Self {
        HubConfig {
            providers_dir,
            factory: Arc::new(OfficialDriverFactory),
            clock: Arc::new(SystemClock),
            ambient: AmbientEnv::Process,
            default_mcp_servers: Vec::new(),
            secrets: None,
            env_secrets: Arc::new(crate::env_secrets::NoKeychain),
            sign_in_keychain: Arc::new(crate::sign_ins::NoKeychainItems),
        }
    }

    /// Sets the MCP servers injected into every harness session.
    pub fn with_default_mcp_servers(mut self, servers: Vec<McpServerSpec>) -> Self {
        self.default_mcp_servers = servers;
        self
    }

    pub fn for_state_root(root: &tamma_core::StateRoot) -> Self {
        Self::new(root.path().join("providers"))
    }
}

/// One routed `(instance, model)` choice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selection {
    pub instance_id: String,
    pub model: String,
    #[serde(default)]
    pub tier: Option<String>,
    pub position: usize,
}

/// A workflow parked because no candidate may run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Suspension {
    /// `all_candidates_unavailable`, `approval_required` or `pinned_never_switch`.
    pub reason: String,
    /// Actionable explanation.
    pub detail: String,
    #[serde(default)]
    pub next_eligible_at_ms: Option<i64>,
    #[serde(default)]
    pub proposed: Option<Selection>,
    pub decisions: Vec<CandidateDecision>,
    pub at_ms: i64,
    /// Accounts held back only by their limits (out of usage, cooling down or nearly used up):
    /// the work waits for one of them to come back. Empty when the wait needs a person (sign
    /// in, budget, approval, a role or tier rule), which never resumes on its own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting_on: Vec<String>,
    /// [`SWITCH_OFFERED`]: this offer's id. Accepting names it, so only the offer the person
    /// saw is taken; the same offer made again (another message while it stands) keeps it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer_id: Option<String>,
    /// [`SWITCH_OFFERED`]: the stopped turn's output cap, so accepting checks the offered
    /// account's budget the way that turn would have.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
}

/// Per-workflow routing state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowRoute {
    #[serde(default)]
    pub review_authors: Vec<String>,
    /// The models Tamma asked `review_authors`' tools for (same order; their resolved models),
    /// so a later switch back still knows which reviewer is independent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub review_author_models: Vec<String>,
    /// The current entry was chosen for one turn only ([`TurnSpec::start_at`]): the next
    /// turn starts from the top of the ranking again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub one_turn: bool,
    /// The current entry was picked by the person (`provider.routing.select`) for the next
    /// turn only: that turn keeps it, and the one after starts from the ranking again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub picked: bool,
    /// The person accepted Tamma's offer of the current entry ([`ProviderHub::accept_switch`]):
    /// it is their choice, so it keeps running there, even on a weak model, until routing
    /// moves off it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub accepted: bool,
    pub workflow_id: String,
    pub request: RoutingRequest,
    pub task: String,
    #[serde(default)]
    pub project_id: Option<String>,
    pub chain_id: String,
    pub chain_revision: u64,
    #[serde(default)]
    pub current: Option<Selection>,
    /// The current entry is a fallback (eligible for automatic return).
    #[serde(default)]
    pub via_failover: bool,
    /// Preserve an explicit model switch until ordinary routing moves off that entry.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub manual_model: bool,
    #[serde(default)]
    pub suspended: Option<Suspension>,
    #[serde(default)]
    pub stage_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwitchReason {
    Exhausted,
    Preemptive,
    Recovered,
    Manual,
    Error,
}

impl SwitchReason {
    /// The Desktop `FailoverReason` wire value.
    pub fn wire(self) -> &'static str {
        match self {
            SwitchReason::Exhausted => "exhausted",
            SwitchReason::Preemptive => "preemptive",
            SwitchReason::Recovered => "recovered",
            SwitchReason::Manual => "manual",
            SwitchReason::Error => "error",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct AcpLoginIdentity {
    binary: String,
    folder: Option<String>,
    credential_generation: u64,
}

impl AcpLoginIdentity {
    fn from_context(ctx: &DriverContext) -> Option<Self> {
        if !matches!(ctx.instance.driver, crate::ids::DriverKind::AcpRegistry(_)) {
            return None;
        }
        let binary = ctx.instance.config["binary"].as_str()?;
        if !std::path::Path::new(binary).is_absolute() {
            return None;
        }
        let folder = ctx
            .instance
            .driver
            .profile_env_var()
            .and_then(|var| ctx.env.get(var))
            .or_else(|| {
                ctx.env
                    .get(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            })
            .map(str::to_owned);
        Some(Self {
            binary: binary.into(),
            folder,
            credential_generation: ctx.instance.credential_generation,
        })
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct HubState {
    version: u32,
    registry: Registry,
    /// Generations last verified by an explicit ACP sign-in or foreground session check.
    #[serde(default)]
    verified_acp_logins: BTreeMap<String, AcpLoginIdentity>,
    usage: BTreeMap<String, UsageState>,
    chains: ChainConfig,
    routes: BTreeMap<String, WorkflowRoute>,
    lineages: BTreeMap<String, Lineage>,
    /// Last Claude cost totals by account and native session, stored alongside the ledger.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    claude_cost_totals: BTreeMap<String, BTreeMap<String, Micros>>,
    #[serde(default)]
    pending_switches: BTreeMap<String, PendingSwitch>,
    credits: CreditLedger,
    cost: CostLedger,
    /// Removed accounts and key changes (history only; never shown, never blocks an id).
    #[serde(default)]
    history: crate::account_history::AccountHistory,
    /// Ids of removed accounts whose profile folder still has to be deleted.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pending_purges: std::collections::BTreeSet<String>,
    /// Keychain entries (addresses only) of removed or replaced secret variables that could
    /// not be deleted yet; retried on start and on every account change.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pending_secret_deletes: std::collections::BTreeSet<crate::env_secrets::EnvSecretKey>,
    /// By ranking (chain id): the entry its latest turn went to, so a fallback record names
    /// the account the work left.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    last_ran: BTreeMap<String, Selection>,
    /// The person turned local servers (`net.listen.local`) off: agent commands get the sandbox
    /// as it was before, with no listening and no loopback beyond the run's own ports. (The
    /// name predates local servers for every command; it is kept so saved settings still load.)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    local_test_server_off: bool,
}

#[derive(Debug)]
struct LiveAttemptControl {
    workflow_id: String,
    instance_fold: String,
    work_level: Option<u8>,
    control: crate::driver::TurnControl,
    revocation_reason: crate::driver::RevocationReasonSlot,
}

struct Inner {
    probing: std::collections::BTreeSet<String>,
    state: HubState,
    attempts: AttemptCoordinator,
    /// Active turn cancellation controls keyed by `attempt_id`, registered under `Inner`
    /// before launching any driver so disable/remove/sign-out/dial-lowering cancel every
    /// admitted turn (including direct `hub.run_turn_streaming` callers like `brain_exec`)
    /// with zero lock-gap race.
    live_controls: BTreeMap<String, LiveAttemptControl>,
    /// Workflows whose running writing turn was stopped by [`ProviderHub::cancel_turns_below_dial`],
    /// mapped to the lowered dial value, so retries of that workflow cannot immediately restart
    /// writing work at the lower level until the dial is raised back.
    lowered_workflows: BTreeMap<String, u8>,
    /// One gate per account name (case-folded): held by a model refresh for as long as it
    /// works in the account's folder, and by [`ProviderHub::remove`] until the folder is gone.
    /// Kept after a removal, so a name's gate never changes under someone waiting for it.
    catalog_locks: BTreeMap<String, Arc<Mutex<()>>>,
    observed_cli_auth: BTreeMap<String, (u64, crate::setup::AuthState)>,
    /// Accounts last found signed in (by any check this process ran), with the credentials
    /// checked (`credential_generation`, `instance_nonce`). Any later check that does not find
    /// them signed in clears the entry. The only source of [`ProviderHub::known_signed_in`],
    /// read by the Roles append, which never runs a vendor's CLI itself.
    seen_signed_in: BTreeMap<String, (u64, String)>,
    /// What this process last had to say about an account's hooks and left-out files. Only
    /// [`ProviderHub::notice_posted`] marks it as told, so a restart before that says it again.
    account_notes: BTreeMap<String, AccountNotes>,
}

#[derive(Debug, Default)]
struct AccountNotes {
    hooks_off: bool,
    left_out: Vec<String>,
}

/// Credential supplied at registration or replacement. Secret values are never echoed.
#[derive(Clone, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum CredentialSpec {
    /// Store this secret in the instance vault.
    Inline { value: String },
    /// Explicitly read this ambient variable at launch.
    Env { var: String },
}

impl CredentialSpec {
    fn validate(&self) -> Result<(), HubError> {
        match self {
            Self::Inline { value } => crate::profiles::validate_secret(value),
            Self::Env { var }
                if var.is_empty()
                    || var.len() > 128
                    || !var.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') =>
            {
                Err(HubError::invalid(
                    "credential env var name must be [A-Za-z0-9_]{1,128}",
                ))
            }
            Self::Env { .. } => Ok(()),
        }
    }
}

impl std::fmt::Debug for CredentialSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CredentialSpec::Inline { .. } => f.write_str("Inline([REDACTED])"),
            CredentialSpec::Env { var } => write!(f, "Env({var})"),
        }
    }
}

/// `provider.account.env.set`: one of an account's agent variables, plain or secret.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvSetSpec {
    pub instance_id: String,
    #[serde(default)]
    pub expected_generation: Option<u64>,
    pub name: String,
    pub value: String,
    /// Kept in the system keychain and never shown again.
    #[serde(default)]
    pub secret: bool,
}

impl std::fmt::Debug for EnvSetSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnvSetSpec")
            .field("instance_id", &self.instance_id)
            .field("name", &self.name)
            .field("secret", &self.secret)
            .field("value", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

/// `provider.account.env.remove`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvRemoveSpec {
    pub instance_id: String,
    #[serde(default)]
    pub expected_generation: Option<u64>,
    pub name: String,
}

/// Prepared PTY launch spec for running an instance's official CLI login in a terminal.
#[derive(Debug, Clone)]
pub struct LoginTerminalLaunch {
    pub instance_id: String,
    pub cwd: PathBuf,
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// What `provider.cli.install` starts: the provider's documented command (shown to the person),
/// and exactly the program, arguments and environment that run it.
#[derive(Debug, Clone)]
pub struct CliInstallLaunch {
    pub command: String,
    /// Installing is agreeing to the provider's terms (the person always confirms).
    pub terms_on_install: bool,
    pub cwd: PathBuf,
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// `provider.detect` params: probe either a registered `instance_id` (inside its isolated
/// profile) or a bare `driver` (against the host environment, e.g. in the Add Provider wizard).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DetectSpec {
    #[serde(default)]
    pub instance_id: Option<String>,
    #[serde(default)]
    pub driver: Option<String>,
    #[serde(default)]
    pub binary: Option<String>,
}

/// `provider.account.register` params.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisterSpec {
    #[serde(default)]
    pub account_home: crate::registry::AccountHome,
    pub instance_id: String,
    pub driver: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default)]
    pub plan: Option<String>,
    #[serde(default)]
    pub billing: Option<Billing>,
    #[serde(default)]
    pub accent_color: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub config: Option<Value>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub plan_limits: Vec<PlanLimit>,
    #[serde(default)]
    pub credential: Option<CredentialSpec>,
}

impl RegisterSpec {
    fn split(self) -> (InstanceSpec, Option<CredentialSpec>) {
        (
            InstanceSpec {
                account_home: self.account_home,
                instance_id: self.instance_id,
                driver: self.driver,
                display_name: self.display_name,
                account: self.account,
                plan: self.plan,
                billing: self.billing,
                accent_color: self.accent_color,
                enabled: self.enabled,
                models: self.models,
                config: self.config,
                env: self.env,
                plan_limits: self.plan_limits,
            },
            self.credential,
        )
    }
}

/// Routing parameters shared by simulate/select/turn.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteSpec {
    #[serde(default)]
    pub workflow_id: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub task_type: Option<String>,
    #[serde(default)]
    pub phase: Option<String>,
    #[serde(default)]
    pub task: Option<String>,
    #[serde(default)]
    pub estimated_input_tokens: Option<u64>,
    #[serde(default)]
    pub max_output_tokens: Option<u64>,
    /// Explicit user-initiated switch target.
    #[serde(default)]
    pub target_instance_id: Option<String>,
    #[serde(default)]
    pub target_model: Option<String>,
}

impl RouteSpec {
    fn request(&self) -> RoutingRequest {
        RoutingRequest {
            project: self.project_id.clone(),
            // Like a turn: no role is Chat work, which follows the Chat ranking.
            role: Some(self.role.clone().unwrap_or_else(|| "orchestrator".into())),
            task_type: self.task_type.clone(),
            phase: self.phase.clone(),
            long_task: false,
            work_id: self.workflow_id.clone(),
        }
    }
}

/// Where a turn sits in its run, for its usage record ([`crate::turn_usage::TurnTrace`]).
/// Ids and role names only.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnPlace {
    /// The step inside the stage (`assess-1`, `design-1`, `produce:r0:a1`).
    pub step_id: Option<String>,
    /// The stage label when it differs from `stage_id` (e.g. coding stage `design`, `red`, `green`).
    pub stage: Option<String>,
    /// The Brain step's original raw role (e.g. `planner`, `implementer`), for debugging only.
    pub brain_role: Option<String>,
    /// The agent's sub-thread.
    pub sub_thread_id: Option<String>,
    /// The turn registry's id for the live turn (its streamed and act events' `turnId`).
    pub live_turn_id: Option<String>,
}

/// The turn a handoff preview ([`ProviderHub::plan_handoff_for`]) is for: the same switches
/// a [`TurnSpec`] makes about what its turn is handed.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct HandoffStep {
    /// The turn starts a fresh session (as [`TurnSpec::fresh_session`]).
    #[serde(default)]
    pub fresh_session: bool,
    /// The step's stage (as [`TurnSpec::stage_id`]): a fresh step is handed only its own
    /// stopped attempts.
    #[serde(default)]
    pub stage_id: Option<String>,
    /// The turn is a review: it never carries the author's conversation.
    #[serde(default)]
    pub review: bool,
}

/// `provider.turn.run` params.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnSpec {
    /// Workflow stage identity, bound by the owning runtime.
    #[serde(skip)]
    pub stage_id: Option<String>,
    /// The rest of the turn's place in its run, bound by the owning runtime and the turn
    /// registry for the turn's usage record (see [`TurnPlace`]).
    #[serde(skip)]
    pub place: TurnPlace,
    /// A report-only follow-up belongs to the exact account and native session
    /// that made the edits. Never replay it against a fallback account.
    #[serde(skip)]
    pub required_session: Option<(String, String)>,
    /// Best-effort native session continuation within one coding round: when this turn is NOT
    /// a review and routing selects the exact `(account_id, launched_model)` whose driver
    /// supports native resume, resume `native_thread_id` directly (without failing closed if
    /// failover selects another account or model). Not settable over `provider.turn.run`.
    #[serde(skip)]
    pub resume_session_if_same: Option<(String, String, String)>,
    #[serde(skip)]
    pub approval_policy: crate::approvals::ReadPolicy,
    /// Canonical project or managed worktree root selected by the owning subsystem.
    /// IPC callers cannot select a provider process directory directly.
    #[serde(skip)]
    pub cwd: Option<PathBuf>,
    #[serde(default)]
    pub review_authors: Vec<String>,
    /// The model Tamma asked each of `review_authors`' tools for (same order; missing = the
    /// account's default): their resolved models. Decides whether a same-provider reviewer is a
    /// different model when a side reported nothing.
    #[serde(default)]
    pub review_author_models: Vec<String>,
    /// The model each of `review_authors`' providers reported running (same order; empty = not
    /// reported). When every author and the reviewer reported one, independence is judged on
    /// these instead ([`crate::roles::check_independence`]).
    #[serde(default)]
    pub review_author_reported_models: Vec<String>,
    /// Start this one turn at this entry of the role's ranking (a review panel member's
    /// model family, or a person's live switch). Ignored when the entry is not in the ranking
    /// or cannot run; never saved, so the next turn follows the ranking again.
    #[serde(default)]
    pub start_at: Option<StartAt>,
    #[serde(skip)]
    pub mcp_servers: Vec<McpServerSpec>,
    pub workflow_id: String,
    pub input: String,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    /// The run (workflow) the turn belongs to, for usage totals. Defaults to none: a route
    /// (`workflow_id`) is not necessarily a run (threads are their own routes).
    #[serde(default)]
    pub run_id: Option<String>,
    /// The agent taking the turn (thread id, Tamma AI role, …). Defaults to the route.
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub task_type: Option<String>,
    #[serde(default)]
    pub phase: Option<String>,
    #[serde(default)]
    pub task: Option<String>,
    #[serde(default)]
    pub estimated_input_tokens: Option<u64>,
    #[serde(default)]
    pub max_output_tokens: Option<u64>,
    /// Workspace checkpoint this run starts from (D2-3).
    #[serde(default)]
    pub checkpoint_id: Option<String>,
    /// Keep the turn's input and output out of persisted lineage (Tamma AI remote steps:
    /// their compiled briefs are volatile and must never be written to disk). Not settable
    /// over `provider.turn.run`.
    #[serde(skip)]
    pub ephemeral: bool,
    /// Start a fresh native session: never resume the route's session or hand it the route's
    /// earlier turns. A workflow step's prompt carries everything the step needs, so resuming
    /// only piles earlier steps' prompts into one context until the agent compacts it and
    /// loses the inputs it was just given (a benchmark implementer lost its acceptance
    /// criteria that way and searched its own transcript for them). The turn is still recorded
    /// on the route, so a follow-up that names its session (`required_session`) resumes it.
    /// Not settable over `provider.turn.run`.
    #[serde(skip)]
    pub fresh_session: bool,
    /// Tool allowlist (`Some(vec![])` = no tools; `None` = unrestricted). Only accounts whose
    /// driver genuinely enforces it are routed to; with none available the turn fails closed
    /// (`provider_turn.restrictions_unenforced`).
    #[serde(default)]
    pub allowed_tools: Option<Vec<String>>,
    /// Hard model-turn budget (`>= 1`), same routing contract as `allowed_tools`.
    #[serde(default)]
    pub max_turns: Option<u16>,
    /// Runs this turn on the account and model the person chose from the message box, ahead
    /// of the routing order for this one turn. The account must still be admissible.
    #[serde(default)]
    pub model: Option<ModelPin>,
    /// Reasoning options for that model; checked against the driver's advertised options.
    #[serde(default)]
    pub options: Option<TurnOptions>,
    /// Long work (an agent's task): avoid an account that is nearly used up when another
    /// account can run.
    #[serde(default)]
    pub long_task: bool,
    /// Try again's check of one account: run only on the pinned account (never another one,
    /// no ranking needed), and report its failure instead of following the order.
    #[serde(skip)]
    pub strict_pin: bool,
    /// What happens when the account runs out of usage (see [`QuotaSwitch`]).
    #[serde(default)]
    pub quota_switch: QuotaSwitch,
    /// Accounts (instance ids) excluded from selection for this turn (e.g. accounts that already
    /// returned an empty or non-JSON reply for this workflow step). Not settable over
    /// `provider.turn.run`.
    #[serde(skip)]
    pub exclude_accounts: Vec<String>,
    /// The turn names no folder and only answers its prompt (the visual check's planner, fix
    /// sizing): each attempt runs in a private folder of its own, removed when it ends, with
    /// none of the person's own settings loaded, and resumes no session. Only the driver and
    /// the sandbox get that folder: the approval rules still see a turn with no folder, so every
    /// call asks. Ignored when `cwd` is set. Not settable over `provider.turn.run`.
    #[serde(skip)]
    pub private_folder: bool,
    /// Requires a driver that asks Tamma before executing commands or file edits
    /// ([`crate::driver::Capabilities::asks_before_actions`]). When set, if the primary selected
    /// account cannot ask, the turn stops with [`APPROVAL_GATE_REQUIRED`] naming the program and
    /// which configured programs can run it (never silently switching), and no fallback or
    /// resumed turn may ever start an account that cannot ask. Not settable over
    /// `provider.turn.run`.
    #[serde(skip)]
    pub require_approval_gate: bool,
    /// When `allowed_tools` omits web tools, require a driver that disables its built-in web
    /// tools before the turn starts. Not settable over `provider.turn.run`.
    #[serde(skip)]
    pub require_builtin_web_disabled: bool,
    /// Turn asked for OS command sandboxing (e.g. a folder-backed thread turn): when the hub has
    /// an active command sandbox and the selected driver supports confinement, fail closed if the
    /// scratch folder is missing and cannot be recreated or if sandbox policy/verification fails.
    /// Not settable over `provider.turn.run`.
    #[serde(skip)]
    pub require_command_sandbox: bool,
}

/// The account change admitted by governance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwitchKind {
    InFallback,
    OutsideFallback,
}

/// A switch request bound to an authorized project and role by its owner.
#[derive(Debug, Clone)]
pub struct SwitchRouteSpec {
    pub workflow_id: String,
    pub project_id: String,
    pub role: String,
    pub stage_id: Option<String>,
    pub target_instance_id: Option<String>,
    pub target_model: Option<String>,
    pub next_fallback: bool,
    pub allow_outside_fallback: bool,
    /// Recheck the governance classification when committing the previewed switch.
    pub authorized_kind: Option<SwitchKind>,
    pub context: Option<SuppliedContext>,
}

#[derive(Debug, Clone)]
pub struct SwitchPreview {
    pub selection: Selection,
    pub kind: SwitchKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingSwitch {
    id: String,
    role: String,
    project_id: String,
    stage_id: Option<String>,
    selection: Selection,
    kind: SwitchKind,
    context: Option<SuppliedContext>,
}

impl PendingSwitch {
    fn matches_turn(&self, spec: &TurnSpec, request: &RoutingRequest) -> bool {
        spec.required_session.is_none()
            && spec.model.is_none()
            && spec.project_id.as_ref() == Some(&self.project_id)
            && request.role.as_ref() == Some(&self.role)
            && self.stage_id == spec.stage_id
    }
}

/// What a turn does when its account runs out of usage.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaSwitch {
    /// Move on to the next ranked account that has usage left, within the routing rules, and
    /// record it ([`ev::QUOTA_FELL_BACK`]). Agents, workflows and unattended folders.
    #[default]
    Automatic,
    /// Stop and offer the next ranked account ([`ev::QUOTA_SWITCH_OFFERED`]); only the person
    /// switches ([`ProviderHub::accept_switch`]). Tamma's chat no longer uses it: the chat
    /// falls back on its own and says so. In an unattended data folder nobody is there to
    /// answer, so it is automatic there.
    Offer,
}

/// The suspension reason of a chat turn whose account ran out: a switch is offered.
pub const SWITCH_OFFERED: &str = "switch_offered";

/// The suspension reason of a turn whose only runnable choice is a weak model
/// ([`Standing::Weak`]): Tamma asks the person instead of running it. The turn's result also
/// carries it as `error.kind`, with the explanation as `error.message`, so a workflow step
/// stops and asks.
pub const WEAKER_MODEL_ONLY: &str = "weaker_model_only";
/// Suspension reason: no candidate can run, and some would but for the prompt not fitting its
/// context window (and none waits for a reset). Shortening the prompt or ranking a
/// larger-window model is the way on; nothing resumes it by itself.
pub const CONTEXT_TOO_SMALL: &str = "context_too_small";

/// Planning and coding: work a weak model never does unless the person ranked it by name.
fn plans_or_codes(routing_role: Option<&str>) -> bool {
    // DevOps shared the developer's ranking on the grouped Roles page, and still counts.
    matches!(
        crate::roles::recorded_role(routing_role).as_str(),
        "architect" | "developer" | "devops"
    )
}

/// `provider.routing.switch.accept` params: the account Tamma's chat offered.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcceptSwitchSpec {
    pub workflow_id: String,
    /// The offer's id (`quota.switch_to.offer_id`): only that offer is taken.
    pub offer_id: String,
    pub instance_id: String,
    /// The offered model; missing is the empty model, never "any".
    #[serde(default)]
    pub model: Option<String>,
}

/// The account and model one turn is pinned to (`TurnSpec::model`). An empty `model` is the
/// account's own default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelPin {
    pub instance_id: String,
    #[serde(default)]
    pub model: String,
}

/// Standing sandbox instruction added to every tool-capable turn with a working directory.
/// Claude's allow reply carries no message field (and a deny stops the command), so the turn
/// starts knowing the sandbox stays on and `dangerouslyDisableSandbox` is ignored.
pub const SANDBOX_STANDING_LINE_LOOPBACK: &str =
    "Sandbox: the sandbox stays on for every command, dangerouslyDisableSandbox does nothing, and listening on loopback is allowed.";
/// Standing sandbox instruction when the person has turned local servers off.
pub const SANDBOX_STANDING_LINE_NO_LOOPBACK: &str =
    "Sandbox: the sandbox stays on for every command, and dangerouslyDisableSandbox does nothing.";

fn turn_request_input(
    cwd: Option<&std::path::Path>,
    tools_enabled: bool,
    local_servers: bool,
    input: &str,
) -> String {
    match cwd {
        None => input.to_owned(),
        Some(p) if tools_enabled => {
            let sandbox_line = if local_servers {
                SANDBOX_STANDING_LINE_LOOPBACK
            } else {
                SANDBOX_STANDING_LINE_NO_LOOPBACK
            };
            format!(
                "Project working directory: {}\n{sandbox_line}\n{input}",
                p.display()
            )
        }
        Some(p) => format!("Project working directory: {}\n{input}", p.display()),
    }
}

/// What a turn routes by. A turn without a role is Chat work: it follows the Chat ranking.
fn turn_request(spec: &TurnSpec) -> RoutingRequest {
    RoutingRequest {
        project: spec.project_id.clone(),
        role: Some(spec.role.clone().unwrap_or_else(|| "orchestrator".into())),
        task_type: spec.task_type.clone(),
        phase: spec.phase.clone(),
        long_task: spec.long_task,
        work_id: Some(spec.workflow_id.clone()),
    }
}

/// Why a pinned account could not be admitted: the first exclusion the selection reported
/// (`quota_exhausted`, `auth_required`, `budget_denied`, …), or `cannot_run`.
fn pin_exclusion(err: &HubError) -> String {
    let first = err
        .data
        .as_ref()
        .and_then(|d| d["exclusions"].as_array())
        .and_then(|xs| xs.first());
    // An account that cannot run says why with its own code.
    first
        .and_then(|x| x["code"].as_str())
        .or_else(|| first.and_then(|x| x["reason"].as_str()))
        .unwrap_or("cannot_run")
        .to_owned()
}

/// The account's tool was not started because of an entry in its own files.
fn own_settings_refused(err: &ProviderError) -> bool {
    err.code == Some(crate::driver::ReasonCode::OwnToolSettings)
}

/// Beside the account's own key in a turn's excluded set: why it is there
/// ([`own_settings_refused`]).
fn own_settings_key(inst: &ProviderInstance) -> String {
    entry_key(inst, "\u{0}own_tool_settings")
}

/// The account's tool was not started in this turn ([`own_settings_refused`]).
fn own_settings_exclusion(x: &Exclusion) -> bool {
    matches!(x, Exclusion::CannotRun { code }
        if code == crate::driver::ReasonCode::OwnToolSettings.as_str())
}

/// Says in a stopped turn's per-account list why a tool was not started ([`own_settings_refused`]):
/// which file, and what the person can do. Returns those words.
fn tell_own_settings(accounts: &mut [Value], attempts: &[Value]) -> Option<String> {
    let mut told = None;
    for a in attempts
        .iter()
        .filter(|a| a["error"]["code"] == crate::driver::ReasonCode::OwnToolSettings.as_str())
    {
        let why = &a["error"]["message"];
        told = told.or_else(|| why.as_str().map(str::to_owned));
        if let Some(entry) = accounts
            .iter_mut()
            .find(|x| x["account_id"] == a["instance_id"])
        {
            entry["state"] = json!("cannot_run");
            entry["code"] = a["error"]["code"].clone();
            entry["detail"] = why.clone();
        }
    }
    told
}

fn pin_error_reason(err: &ProviderError) -> String {
    if err.kind == ErrorKind::CannotRun || own_settings_refused(err) {
        return err
            .code
            .map_or("cannot_run", crate::driver::ReasonCode::as_str)
            .to_owned();
    }
    match err.kind {
        ErrorKind::QuotaExhausted => "quota_exhausted",
        ErrorKind::ModelUnavailable => "model_unavailable",
        ErrorKind::AuthExpired => "auth_required",
        ErrorKind::BudgetExceeded => "budget_denied",
        ErrorKind::RateLimited | ErrorKind::Unavailable => "unavailable",
        ErrorKind::ContextOverflow => "context_overflow",
        ErrorKind::DiskFull => "disk_full",
        ErrorKind::Unsupported => "unsupported",
        ErrorKind::Cancelled
        | ErrorKind::CannotRun
        | ErrorKind::InvalidRequest
        | ErrorKind::Unknown => "error",
    }
    .to_owned()
}

/// A turn is `Cancelled` only when Tamma stopped it (its control was cancelled). A tool that
/// aborted the turn on its own (an ACP `cancelled` stop, a Codex `interrupted` turn, an
/// OpenCode `MessageAbortedError`, a Pi `aborted` stop) failed for its own reasons: callers
/// treat a cancelled turn as not the agent's failure and run it again.
fn stopped_only_by_tamma(
    mut err: ProviderError,
    exec: Option<&crate::driver::TurnExecutionContext>,
) -> ProviderError {
    if err.kind == ErrorKind::Cancelled && !exec.is_some_and(|e| e.cancel.is_cancelled()) {
        err.kind = ErrorKind::Unknown;
        err.message = format!("the tool stopped the turn on its own: {}", err.message);
    }
    err
}

/// Why a pinned account could not run, in the words the chat shows.
fn pin_fallback_phrase(reason: &str) -> &'static str {
    match reason {
        "quota_exhausted" => "is out of quota",
        "auth_required" => "needs to sign in again",
        "budget_denied" => "is over its budget",
        "model_unavailable" => "cannot use that model",
        "claude_code_outdated" => "needs a newer Claude Code",
        "claude_code_managed" => {
            "has a Claude Code setting that keeps Tamma from being asked first"
        }
        "claude_code_no_answer" => "didn't answer Tamma's check",
        "claude_code_did_not_ask" => "used a tool without asking Tamma",
        "own_tool_settings" => "was not started",
        crate::drivers::antigravity_layout::SIGN_IN_UNCONFIRMED_CODE => {
            "couldn't confirm it was using its own sign-in"
        }
        _ => "cannot run right now",
    }
}

/// An account as a chat note names it: "Codex (personal)", or its id when it is unknown.
fn account_note_label(inner: &Inner, id: &str) -> String {
    inner
        .state
        .registry
        .get(id)
        .map(|i| {
            let tool = if i.display_name.is_empty() {
                i.driver.display_provider().to_owned()
            } else {
                i.display_name.clone()
            };
            if i.account_label.is_empty() {
                tool
            } else {
                format!("{tool} ({})", i.account_label)
            }
        })
        .unwrap_or_else(|| id.to_owned())
}

/// "Claude (work) is out until Dec 5 04:59; continuing on Codex (personal)." The note a turn
/// carries when it moved on its own off an account that ran out of usage (the provider
/// notice's words, [`ev::QUOTA_FELL_BACK`]), so the chat says it and never offers a switch.
fn quota_fallback_note(inner: &Inner, fallback: &Value, now: i64) -> String {
    let from = account_note_label(inner, fallback["from"].as_str().unwrap_or_default());
    let to = account_note_label(inner, fallback["to"].as_str().unwrap_or_default());
    match fallback["resets_at_ms"].as_i64().filter(|at| *at > now) {
        Some(at) => format!(
            "{from} is out until {}; continuing on {to}.",
            crate::limits::local_time_label(at)
        ),
        None => format!("{from} is out of usage; continuing on {to}."),
    }
}

/// "Tamma did not start Codex: your Codex hooks.json has a hook, …. Continuing on Claude (work)
/// sonnet." Said on every turn another model took because a tool was not started for its own
/// files ([`own_settings_refused`]); each reason once. `None` when that did not happen.
fn own_settings_note(
    inner: &Inner,
    attempts: &[Value],
    pin_note: Option<&str>,
    to: &Selection,
) -> Option<String> {
    let mut reasons: Vec<&str> = Vec::new();
    for a in attempts
        .iter()
        .filter(|a| a["error"]["code"] == crate::driver::ReasonCode::OwnToolSettings.as_str())
    {
        let why = crate::drivers::codex_refuse::reason_only(
            a["error"]["message"].as_str().unwrap_or_default(),
        );
        if !why.is_empty() && !reasons.contains(&why) {
            reasons.push(why);
        }
    }
    if reasons.is_empty() {
        return None;
    }
    let why = reasons.join(" ");
    Some(match pin_note {
        // It already says who answers.
        Some(note) => format!("{note} {why}"),
        None => {
            let on = format!(
                "{} {}",
                account_note_label(inner, &to.instance_id),
                to.model
            );
            format!("{why} Continuing on {}.", on.trim_end())
        }
    })
}

/// "Your chosen account is out of quota; switched to Codex (personal) gpt-5 instead." Written
/// before the turn runs, so it names the account and the model Tamma asks for (requested),
/// never a model that ran.
fn pin_fallback_note(
    inner: &Inner,
    fallback: &Value,
    fallback_instance: &str,
    requested_model: &str,
) -> String {
    let label = |id: &str| account_note_label(inner, id);
    let chosen = fallback["instance_id"].as_str().unwrap_or_default();
    let reason = fallback["reason"].as_str().unwrap_or("cannot_run");
    let mut note = format!(
        "Your chosen account {} {}; switched to {}{} instead",
        label(chosen),
        pin_fallback_phrase(reason),
        label(fallback_instance),
        if requested_model.is_empty() {
            String::new()
        } else {
            format!(" {requested_model}")
        }
    );
    // Options the fallback model does not support were dropped: say which.
    let dropped: Vec<&str> = fallback["dropped_options"]
        .as_array()
        .map(|xs| xs.iter().filter_map(|x| x.as_str()).collect())
        .unwrap_or_default();
    match dropped.as_slice() {
        [] => {}
        [one] => note.push_str(&format!("; {one} isn't available there")),
        [first, last] => note.push_str(&format!("; {first} and {last} aren't available there")),
        [rest @ .., last] => note.push_str(&format!(
            "; {} and {last} aren't available there",
            rest.join(", ")
        )),
    }
    note.push('.');
    note
}

/// The name of a turn option when the pinned model's own label cannot be read.
fn pin_option_name(id: &str) -> &'static str {
    match id {
        "reasoning_effort" => "Reasoning effort",
        "fast_mode" => "Fast mode",
        _ => "an option",
    }
}

/// Resolves the `ModelOption` list used for automatic role-default `TurnOptions` when the
/// selected chain entry left `model` blank (meaning "use the account's default model").
///
/// Explicit user pins are still validated against `model_options(..., &selection.model)`; this
/// fallback only lets unpinned turns pick their role's default reasoning effort when an account
/// like `claude-Hamza` runs on its CLI default model (`selection.model == ""`).
fn default_turn_option_candidates(
    inst: &ProviderInstance,
    selected_model: &str,
) -> Vec<crate::driver::ModelOption> {
    if !selected_model.trim().is_empty() {
        return model_options(&inst.driver, &inst.config, selected_model);
    }
    if let Some(m) = inst
        .default_model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        return model_options(&inst.driver, &inst.config, m);
    }
    if let Some(m) = inst
        .config
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        return model_options(&inst.driver, &inst.config, m);
    }
    match inst.driver {
        DriverKind::ClaudeAgent => {
            if inst.models.is_empty()
                || inst
                    .models
                    .iter()
                    .any(|m| !model_options(&inst.driver, &inst.config, m).is_empty())
            {
                // `claude::model_options` also gates on `StreamJson` transport, so the
                // `agent_sdk` bridge still returns `Vec::new()`.
                model_options(&inst.driver, &inst.config, "opus")
            } else {
                Vec::new()
            }
        }
        DriverKind::Codex => inst
            .models
            .iter()
            .find_map(|m| {
                let opts = model_options(&inst.driver, &inst.config, m);
                (!opts.is_empty()).then_some(opts)
            })
            .unwrap_or_else(|| {
                if inst.models.is_empty() {
                    model_options(&inst.driver, &inst.config, "gpt-5")
                } else {
                    Vec::new()
                }
            }),
        _ => Vec::new(),
    }
}

/// Default reasoning effort when the caller did not pin explicit `TurnOptions`, by the
/// canonical role the turn routes as (older names such as `implementer`, `planner`,
/// `security` or `lead` read as theirs: [`crate::roles::routing_role`]):
/// - Structured, non-coding roles (`orchestrator`, `product_owner`, `architect`, `reviewer`,
///   `researcher`, `ux_designer`, `tech_writer`, `scrum_master`, `support`): `"low"` whenever
///   the selected model advertises it, so chat, requirements, planning briefs and diff reviews
///   stay responsive instead of spending heavy reasoning budgets on small structured turns.
/// - Roles that code, test or operate systems (`developer`, `devops`, `sre`, `dba`, `tester`)
///   and security review (`pentester`, where shallow reasoning costs the most): `"medium"`
///   whenever the model advertises it (the catalog default for Claude Opus 5.5 and Codex
///   GPT-5/6, so CLI defaults do not silently escalate unpinned coding turns to
///   `high`/`xhigh`).
fn default_role_turn_options(
    role: Option<&str>,
    supported: &[crate::driver::ModelOption],
) -> Option<TurnOptions> {
    use crate::roles::CanonicalRole as R;
    let role = role.map(str::trim).filter(|r| !r.is_empty())?;
    let desired = match crate::roles::routing_role(role)? {
        R::Orchestrator
        | R::ProductOwner
        | R::Architect
        | R::Reviewer
        | R::Researcher
        | R::UxDesigner
        | R::TechWriter
        | R::ScrumMaster
        | R::Support => "low",
        R::Developer | R::Devops | R::Sre | R::Dba | R::Tester | R::Pentester => "medium",
    };
    let has_desired = supported
        .iter()
        .find(|opt| opt.id == "reasoning_effort")
        .is_some_and(|opt| opt.choice_ids().contains(&desired));
    has_desired.then(|| TurnOptions {
        reasoning_effort: Some(desired.into()),
        fast_mode: None,
    })
}

/// Key of one `(account, model)` entry in a turn's exclusion set (an account alone is its
/// fold key).
fn entry_key(inst: &ProviderInstance, model: &str) -> String {
    entry_key_of(inst.instance_id.as_str(), model)
}

fn entry_key_of(instance_id: &str, model: &str) -> String {
    format!("{}\u{0}{model}", instance_id.to_ascii_lowercase())
}

/// A review turn: it names the authors, or it is reviewer or `pentester` (security review)
/// work. Reviews never resume or are handed another session's conversation.
fn is_review(spec: &TurnSpec) -> bool {
    !spec.review_authors.is_empty()
        || matches!(
            crate::roles::recorded_role(spec.role.as_deref()).as_str(),
            "reviewer" | "pentester"
        )
}

/// A review attempt that changed nothing, so its work can always be given to the next reviewer,
/// even when its own outcome is unknown: the turn may not edit the worktree, and the attempt
/// was allowed no call but reading files (nothing a person or a session grant let through).
fn is_read_only_review(spec: &TurnSpec, exec: Option<&TurnExecutionContext>) -> bool {
    is_review(spec)
        && !spec.approval_policy.worktree_edits
        && !exec.is_some_and(TurnExecutionContext::allowed_side_effects)
}

/// How many failed reviewers the "no reviewer is left" message names, and how long each one's
/// account id and error may be (bytes), so the message stays short however long the ranking.
const NO_REVIEWER_NAMED: usize = 4;
const NO_REVIEWER_ID_BYTES: usize = 40;
const NO_REVIEWER_ERROR_BYTES: usize = 100;

/// A review turn that stopped because every reviewer it could use was set aside by its own
/// failure in this turn (an error the hub could not name, or one that cannot take the review):
/// a failed turn saying no reviewer is left and why. `None` when any reviewer stopped for
/// something a person or a reset fixes (signed out, over budget, out of usage); that
/// suspension stands.
fn no_reviewer_left(
    spec: &TurnSpec,
    suspended: &Value,
    attempts: &[Value],
    excluded: &BTreeSet<String>,
) -> Option<Value> {
    let last = attempts.last()?;
    if suspended["suspension"]["reason"] != "all_candidates_unavailable" {
        return None;
    }
    let caller_excluded: BTreeSet<String> = spec
        .exclude_accounts
        .iter()
        .map(|id| id.to_ascii_lowercase())
        .collect();
    let only_review_failures = is_review(spec)
        && attempts.iter().all(|a| a["outcome"] == "failed")
        && suspended["suspension"]["decisions"]
            .as_array()
            .into_iter()
            .flatten()
            .all(|d| {
                let id = d["instance_id"].as_str().unwrap_or_default();
                let id_lower = id.to_ascii_lowercase();
                let model = d["model"].as_str().unwrap_or_default();
                if caller_excluded.contains(&id_lower) {
                    return true;
                }
                let empty_reply_for_id = attempts.iter().any(|a| {
                    a["empty_reply"] == true
                        && a["instance_id"]
                            .as_str()
                            .is_some_and(|i| i.eq_ignore_ascii_case(id))
                });
                if empty_reply_for_id {
                    return true;
                }
                excluded.contains(&entry_key_of(id, model)) && !excluded.contains(&id_lower)
            });
    if !only_review_failures {
        return None;
    }
    let mut why: Vec<String> = attempts
        .iter()
        .take(NO_REVIEWER_NAMED)
        .map(|a| {
            format!(
                "{}: {}",
                tamma_core::redact::sanitize(
                    a["instance_id"].as_str().unwrap_or_default(),
                    NO_REVIEWER_ID_BYTES
                ),
                tamma_core::redact::sanitize(
                    a["error"]["message"].as_str().unwrap_or_default(),
                    NO_REVIEWER_ERROR_BYTES
                )
            )
        })
        .collect();
    if let Some(more) = attempts
        .len()
        .checked_sub(NO_REVIEWER_NAMED)
        .filter(|n| *n > 0)
    {
        why.push(format!("and {more} more"));
    }
    let mut error = last["error"].clone();
    error["message"] = json!(format!(
        "No reviewer is left to take the review; every ranked reviewer failed ({}).",
        why.join("; ")
    ));
    Some(json!({
        "workflow_id": spec.workflow_id,
        "status": "failed",
        "error": error,
        "selected": Value::Null,
        "attempts": attempts,
        "reconcile_required": false,
    }))
}

/// One ranked entry a single turn starts at (see [`TurnSpec::start_at`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartAt {
    pub instance_id: String,
    /// Empty: any model of that account in the ranking.
    #[serde(default)]
    pub model: String,
}

/// Structured reason carried by [`HubError::data`] when no account can enforce a restricted
/// turn.
pub const RESTRICTIONS_UNENFORCED: &str = "provider_turn.restrictions_unenforced";
/// Structured reason carried by [`HubError::data`] when a turn requires a provider that asks
/// before running commands or editing files and the selected program (or all candidates) cannot.
pub const APPROVAL_GATE_REQUIRED: &str = "provider_turn.approval_gate_required";
/// A turn was refused because its route (`workflow_id`) already has a live turn: one route key
/// holds one live turn. A caller that must not wait (a person's message to the Orchestrator)
/// runs on a key of its own instead.
pub const ROUTE_BUSY: &str = "route_busy";
/// The Orchestrator's routing role: its turns start no native sub-agent.
pub const ORCHESTRATOR_ROLE: &str = "orchestrator";
/// Marks an Orchestrator background agent's own key: `orc-{project}:quest:{id}`.
pub const QUEST_KEY: &str = ":quest:";
/// Marks an Orchestrator wake-up turn's own key: `orc-{project}:wake:{message id}`.
pub const WAKE_KEY: &str = ":wake:";
/// Prefix of the key an agent's help reply is written on.
pub const HELP_KEY_PREFIX: &str = "orc-help-";
/// Prefix of the key a peer-message reply is written on.
pub const PEER_KEY_PREFIX: &str = "orc-peer-";
/// Prefix of the key the Orchestrator's model judges an unclear agent ask on
/// ([`crate::orchestrator_judge::judge_key`]).
pub const JUDGE_KEY_PREFIX: &str = "orc-judge-";

/// A key the person's own messages to the Orchestrator run on: the project's chat key, or a
/// message's own key when the chat key is busy. Background agents, wake-ups, help replies,
/// peer replies and judge turns run on keys of their own.
pub fn is_person_chat_key(key: &str) -> bool {
    key.starts_with("orc-")
        && !key.starts_with(HELP_KEY_PREFIX)
        && !key.starts_with(PEER_KEY_PREFIX)
        && !key.starts_with(JUDGE_KEY_PREFIX)
        && !key.contains(QUEST_KEY)
        && !key.contains(WAKE_KEY)
}

/// `provider.routing.chain.set` params.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChainSetSpec {
    pub chain: ProviderChain,
    #[serde(default)]
    pub additional_chains: Vec<ProviderChain>,
    #[serde(default)]
    pub tiers: Option<Vec<ModelTier>>,
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

/// `provider.roles.get` params.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RolesGetSpec {
    #[serde(default)]
    pub project_id: Option<String>,
    /// The roles the page lists: the active tier's (`SettingsRoles(T)`, set by the daemon from
    /// its flow registry, never by the caller). `None` lists all 15.
    #[serde(skip)]
    pub visible: Option<Vec<crate::roles::CanonicalRole>>,
}

/// One kind of work's ranking (`provider.roles.set`).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleRanking {
    /// A canonical role id (`developer`, `product_owner`, …; see
    /// [`crate::roles::CanonicalRole`]).
    pub role: String,
    pub entries: Vec<crate::chains::ChainEntry>,
    /// The role's allow / deny rules. Omitted: the rules already saved are kept.
    #[serde(default)]
    pub rules: Option<crate::chains::RoleModels>,
}

/// No account can do the work: none is registered (or none can run).
fn no_ready_provider() -> HubError {
    HubError::not_found("No AI provider is ready yet. Sign in to Claude, Codex or another provider in Settings → AI accounts.").with_data(json!({"reason":"provider_turn.no_ready_provider"}))
}

/// `provider.roles.set` params.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RolesSetSpec {
    pub roles: Vec<RoleRanking>,
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

/// `provider.routing.switching.set` params: the "When one runs out" settings, the one place
/// switching is saved (rankings are saved only by `provider.roles.set`).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SwitchingSetSpec {
    pub mode: crate::chains::SwitchMode,
    pub preemptive_threshold_pct: f64,
    pub auto_return_on_recovery: bool,
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

/// `provider.routing.chain.remove` params.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChainRemoveSpec {
    pub chain_id: String,
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

/// `provider.quota.redeem` params.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RedeemSpec {
    pub command_id: String,
    pub instance_id: String,
    pub credit_id: String,
    #[serde(default)]
    pub window_id: Option<String>,
}

/// `provider.budget.set` params.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BudgetSetSpec {
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub period: Option<Period>,
    #[serde(default)]
    pub hard_limit_micros: Option<Micros>,
    #[serde(default)]
    pub soft_limit_micros: Option<Micros>,
    #[serde(default)]
    pub currency: Option<String>,
    #[serde(default)]
    pub prices: Option<PriceBook>,
}

#[derive(Debug, Clone, Default)]
struct SwitchInfo {
    from: Option<Selection>,
    to: Option<Selection>,
    reason: Option<SwitchReason>,
}

#[derive(Debug, Clone)]
enum Outcome {
    Kept {
        selection: Selection,
        resumed: bool,
    },
    Switched(SwitchInfo),
    Suspended {
        suspension: Suspension,
        newly: bool,
        blocked: Option<Selection>,
    },
}

#[derive(Debug, Clone)]
struct Episode {
    workflow_id: String,
    /// The routing role (`orchestrator`, `developer`, …), for the fallback record.
    role: Option<String>,
    task: String,
    chain_id: String,
    chain_revision: u64,
    decisions: Vec<CandidateDecision>,
    outcome: Outcome,
    /// The entry this ranking's previous turn went to, before this one.
    ran_before: Option<Selection>,
    /// Where each entry of the chain stands, by [`Selection::position`].
    standing: Vec<Standing>,
}

impl Episode {
    fn selection(&self) -> Option<&Selection> {
        match &self.outcome {
            Outcome::Kept { selection, .. } => Some(selection),
            Outcome::Switched(s) => s.to.as_ref(),
            Outcome::Suspended { .. } => None,
        }
    }

    fn view(&self) -> Value {
        let (status, switch, suspension) = match &self.outcome {
            Outcome::Kept { .. } => ("selected", Value::Null, Value::Null),
            Outcome::Switched(s) => (
                "selected",
                json!({
                    "from": s.from.as_ref().map(|f| f.instance_id.clone()),
                    "reason": s.reason.map(SwitchReason::wire),
                    "kind": s.reason,
                }),
                Value::Null,
            ),
            Outcome::Suspended { suspension, .. } => ("suspended", Value::Null, json!(suspension)),
        };
        let mut view = json!({
            "workflow_id": self.workflow_id,
            "status": status,
            "selected": self.selection(),
            "switch": switch,
            "suspension": suspension,
            "chain_id": self.chain_id,
            "chain_revision": self.chain_revision,
            "decisions": self.decisions,
        });
        if let Outcome::Suspended { suspension, .. } = &self.outcome {
            if matches!(
                suspension.reason.as_str(),
                WEAKER_MODEL_ONLY | CONTEXT_TOO_SMALL
            ) {
                view["error"] = json!({"kind": suspension.reason, "message": suspension.detail});
            }
        }
        view
    }
}

struct EpisodeInput<'a> {
    review_authors: &'a [String],
    review_author_models: &'a [String],
    fallback: Option<&'a ProviderChain>,
    workflow_id: &'a str,
    request: &'a RoutingRequest,
    task: &'a str,
    project_id: Option<&'a str>,
    input_tokens: u64,
    max_output_tokens: Option<u64>,
    budget_excluded: &'a BTreeSet<String>,
    manual: Option<(&'a str, Option<&'a str>)>,
    /// The account and model a turn was pinned to from the message box: admitted for this
    /// one turn even when the routing order does not list it.
    pin: Option<(&'a str, &'a str)>,
    /// This turn only: start at this ranked entry when it can run (see [`TurnSpec::start_at`]).
    start_at: Option<&'a StartAt>,
    /// Accounts (fold keys) that cannot enforce this turn's restrictions.
    unenforcing: Option<&'a BTreeSet<String>>,
    /// When the current account ran out, offer the next one instead of switching
    /// ([`QuotaSwitch::Offer`]).
    offer_switch: bool,
    /// The offer the person accepted ([`ProviderHub::accept_switch`]): landing on it is their
    /// choice, so a weak model they accepted runs.
    accepted: Option<&'a Selection>,
    /// A strict pin ([`TurnSpec::strict_pin`] with a model): the one-entry pinned chain is
    /// authoritative; no other chain or role policy adds to it or filters it.
    strict: bool,
}

struct StateOracle<'a> {
    st: &'a HubState,
    now: i64,
    workflow_id: &'a str,
    project_id: Option<&'a str>,
    input_tokens: u64,
    max_output_tokens: Option<u64>,
    excluded: &'a BTreeSet<String>,
    unenforcing: Option<&'a BTreeSet<String>>,
    /// Entries the person chose themselves (account fold key, model; `None`: any model of the
    /// account): never skipped for their context size.
    chosen: Vec<(String, Option<String>)>,
}

impl Oracle for StateOracle<'_> {
    fn not_started(&self, inst: &ProviderInstance) -> Option<String> {
        self.excluded.contains(&own_settings_key(inst)).then(|| {
            crate::driver::ReasonCode::OwnToolSettings
                .as_str()
                .to_owned()
        })
    }
    fn enforces_restrictions(&self, inst: &ProviderInstance) -> bool {
        self.unenforcing
            .is_none_or(|u| !u.contains(&inst.instance_id.fold_key()))
    }
    fn instance(&self, id: &str) -> Option<&ProviderInstance> {
        self.st.registry.get(id)
    }
    fn usage(&self, id: &str) -> Option<&UsageState> {
        self.st.usage.get(&id.to_ascii_lowercase())
    }
    fn limits(&self, id: &str) -> &[PlanLimit] {
        self.st
            .registry
            .get(id)
            .map(|i| i.plan_limits.as_slice())
            .unwrap_or(&[])
    }
    fn budget(&self, inst: &ProviderInstance, model: &str) -> Result<(), String> {
        if self.excluded.contains(&inst.instance_id.fold_key()) {
            return Err("budget admission denied earlier in this selection episode".into());
        }
        if self.excluded.contains(&entry_key(inst, model)) {
            return Err("this model could not take the review; the next reviewer is tried".into());
        }
        if inst.billing != Billing::Api {
            return Ok(());
        }
        let estimate = self
            .st
            .cost
            .estimate(model, self.input_tokens, self.max_output_tokens);
        self.st
            .cost
            .check(self.workflow_id, self.project_id, estimate, self.now)
            .map_err(|d| d.reason)
    }
    fn now_ms(&self) -> i64 {
        self.now
    }
    fn context_needed(&self, entry: &ChainEntry) -> Option<u64> {
        let chosen = self.chosen.iter().any(|(id, model)| {
            entry.instance_id.eq_ignore_ascii_case(id)
                && model.as_ref().is_none_or(|m| *m == entry.model)
        });
        (self.input_tokens > 0 && !chosen).then(|| {
            self.input_tokens.saturating_add(
                self.max_output_tokens
                    .unwrap_or(crate::suggestions::REPLY_RESERVE_TOKENS),
            )
        })
    }
}

fn switch_chain(state: &HubState, request: &RoutingRequest) -> Result<ProviderChain, HubError> {
    if !state.chains.is_ranked(request) {
        return Err(crate::roles::needs_ranking(
            request.project.as_deref(),
            &[&crate::roles::recorded_role(request.role.as_deref())],
        ));
    }
    state.resolve_turn_chain(request, None, &[], &[], false)
}

fn switch_candidates(
    state: &HubState,
    chain: &ProviderChain,
    request: &RoutingRequest,
    workflow_id: &str,
    now: i64,
) -> Vec<CandidateDecision> {
    evaluate(
        &state.chains,
        chain,
        request,
        &StateOracle {
            st: state,
            now,
            workflow_id,
            project_id: request.project.as_deref(),
            input_tokens: 0,
            max_output_tokens: Some(if request.role.as_deref() == Some("orchestrator") {
                4096
            } else {
                8192
            }),
            excluded: &BTreeSet::new(),
            unenforcing: None,
            chosen: Vec::new(),
        },
        None,
    )
}

fn preview_route_switch(
    state: &HubState,
    spec: &SwitchRouteSpec,
    now: i64,
    turn: Option<(&TurnSpec, &RoutingRequest)>,
) -> Result<SwitchPreview, HubError> {
    if spec.workflow_id.is_empty()
        || spec.workflow_id.len() > 128
        || spec.next_fallback == spec.target_instance_id.is_some()
        || (spec.next_fallback && spec.target_model.is_some())
    {
        return Err(HubError::invalid(
            "Choose either an account (and optional model) or next_fallback.",
        ));
    }
    let route = state.routes.get(&spec.workflow_id);
    if route.is_some_and(|r| r.project_id.as_ref() != Some(&spec.project_id)) {
        return Err(HubError::conflict(
            "The route belongs to a different project.",
        ));
    }
    let request = RoutingRequest {
        project: Some(spec.project_id.clone()),
        role: Some(spec.role.clone()),
        ..Default::default()
    };
    let mut chain = switch_chain(state, &request)?;
    let candidates = switch_candidates(state, &chain, &request, &spec.workflow_id, now);
    // The configured ranking determines the action class. Reviewer ordering can add other
    // models to that ranking for dispatch, so include those when comparing independence.
    let review = turn
        .map(|(spec, _)| {
            (
                spec.review_authors.as_slice(),
                spec.review_author_models.as_slice(),
            )
        })
        .or_else(|| {
            route
                .filter(|r| r.request.role == request.role && r.stage_id == spec.stage_id)
                .map(|r| {
                    (
                        r.review_authors.as_slice(),
                        r.review_author_models.as_slice(),
                    )
                })
        })
        .filter(|(accounts, _)| !accounts.is_empty());
    let authors =
        review.map(|(ids, models)| crate::roles::Authors::resolve(&state.registry, ids, models));
    let independence = |id: &str, model: &str| {
        let authors = authors.as_ref()?;
        let account = state.registry.get(id)?;
        let author_account = authors
            .known
            .iter()
            .any(|a| a.account.instance_id.as_str().eq_ignore_ascii_case(id));
        Some((
            crate::roles::class_of(account, model, &authors.known),
            author_account,
        ))
    };
    let best_reviewer = if let Some((ids, models)) = review {
        let review_request = turn.map_or(&request, |(_, request)| request);
        let review_chain = state.resolve_turn_chain(review_request, None, ids, models, false)?;
        switch_candidates(state, &review_chain, review_request, &spec.workflow_id, now)
            .iter()
            .filter(|d| d.hard_eligible())
            .filter_map(|d| independence(&d.instance_id, &d.model))
            .min()
    } else {
        None
    };
    let independent = |d: &CandidateDecision| {
        best_reviewer.is_none_or(|best| {
            independence(&d.instance_id, &d.model).is_some_and(|rank| rank <= best)
        })
    };
    let enforce_independence = |d: &CandidateDecision| {
        if independent(d) {
            Ok(())
        } else {
            Err(HubError::conflict(
                "A more independent reviewer is available. Choose that account or model.",
            ))
        }
    };
    let eligible = |d: &&CandidateDecision| d.hard_eligible();
    let in_fallback = |d: &CandidateDecision| SwitchPreview {
        selection: sel_of(d),
        kind: SwitchKind::InFallback,
    };
    let Some(target) = &spec.target_instance_id else {
        let current = route
            .filter(|r| r.request.role == request.role && r.stage_id == spec.stage_id)
            .and_then(|r| r.current.as_ref());
        return candidates
            .iter()
            .filter(eligible)
            .filter(|d| independent(d))
            .find(|d| {
                current.is_none_or(|c| {
                    !c.instance_id.eq_ignore_ascii_case(&d.instance_id) || c.model != d.model
                })
            })
            .map(in_fallback)
            .ok_or_else(|| {
                HubError::conflict("No other eligible fallback candidate is available.")
            });
    };
    let instance = state.registry.live(target)?;
    let requested_model = spec.target_model.as_ref().map(|model| {
        if model.is_empty() {
            instance.default_model.as_deref().unwrap_or("")
        } else {
            model
        }
    });
    let mut matching = candidates.iter().filter(|d| {
        d.instance_id.eq_ignore_ascii_case(target)
            && requested_model.is_none_or(|m| {
                m == d.model || instance.effective_model(&d.model).is_some_and(|em| em == m)
            })
    });
    if let Some(first) = matching.next() {
        let mut entries = std::iter::once(first).chain(matching);
        if let Some(entry) = entries.clone().filter(eligible).find(|d| independent(d)) {
            return Ok(in_fallback(entry));
        }
        if let Some(entry) = entries.find(eligible) {
            enforce_independence(entry)?;
        }
        return Err(
            HubError::conflict(format!("Switch target `{target}` cannot run now."))
                .with_data(json!({"exclusions": first.exclusions})),
        );
    }
    if !spec.allow_outside_fallback {
        return Err(HubError::conflict(format!(
            "`{target}` is outside the role's fallback ranking."
        ))
        .with_data(json!({"reason": "outside_fallback"})));
    }
    if let Some(available) = candidates.iter().find(eligible) {
        return Err(HubError::conflict(format!(
            "Fallback candidate `{}` is still available.",
            available.instance_id
        )));
    }
    let ranked = state.account_rankings(request.project.as_deref());
    if ranked.get(&instance.instance_id.fold_key()) == Some(&false) {
        return Err(HubError::conflict(
            "The target account is ranked only in another project.",
        ));
    }
    let model = requested_model
        .or(instance.default_model.as_deref())
        .unwrap_or("");
    if !model.is_empty()
        && !instance
            .models
            .iter()
            .chain(&instance.custom_models)
            .any(|id| id == model)
    {
        return Err(HubError::invalid(
            "The target account does not offer that model.",
        ));
    }
    chain.entries = vec![ChainEntry {
        instance_id: instance.instance_id.to_string(),
        model: model.to_owned(),
        tier: None,
        allow_roles: Vec::new(),
        deny_roles: Vec::new(),
    }];
    let target = &switch_candidates(state, &chain, &request, &spec.workflow_id, now)[0];
    if !target.hard_eligible() {
        return Err(HubError::conflict(format!(
            "Switch target `{}` cannot run now.",
            target.instance_id
        ))
        .with_data(json!({"exclusions": target.exclusions})));
    }
    enforce_independence(target)?;
    Ok(SwitchPreview {
        selection: sel_of(target),
        kind: SwitchKind::OutsideFallback,
    })
}

/// The `(account, model)` pairs a saved chain names (entries with a model), account ids folded.
fn named_entries(chain: &ProviderChain) -> Vec<(String, String)> {
    chain
        .entries
        .iter()
        .filter(|e| !e.model.trim().is_empty())
        .map(|e| (e.instance_id.to_ascii_lowercase(), e.model.clone()))
        .collect()
}

/// Whether the saved ranking named `entry`'s exact model for its account.
fn names(named: &[(String, String)], entry: &ChainEntry) -> bool {
    named
        .iter()
        .any(|(id, model)| entry.instance_id.eq_ignore_ascii_case(id) && *model == entry.model)
}

/// The handoff as it may be kept on disk or shown in an event. A Tamma AI step (`ephemeral`)
/// keeps nothing of what it was handed: no summary, no supplied context, and only runs the
/// lineage itself keeps (`head`), never the attempts carried to it from memory.
fn kept_handoff(h: &ContextHandoff, ephemeral: bool, head: u64) -> ContextHandoff {
    let mut kept = h.clone();
    if ephemeral {
        kept.summary.clear();
        kept.supplied_context = None;
        kept.covered_runs.retain(|o| *o <= head);
        kept.through_ordinal = kept.through_ordinal.min(head);
    }
    kept
}

/// An attempt that stopped partway, as a run of the request's lineage: what it did, for the
/// account that takes the request next.
fn interruption_run(
    spec: &TurnSpec,
    d: &Dispatch,
    interruption: Interruption,
    now: i64,
) -> CanonicalRun {
    CanonicalRun {
        ordinal: 0,
        instance_id: d.selection.instance_id.clone(),
        model: d.selection.model.clone(),
        native_thread_id: None,
        input: String::new(),
        output: interruption.describe(&d.selection.instance_id, &d.selection.model),
        checkpoint_id: spec.checkpoint_id.clone(),
        at_ms: now,
        handoff_id: None,
        interrupted: Some(interruption),
    }
}

/// What a handoff tells the account that continues an interrupted attempt (for the event).
/// The account this turn's routing moved the work off, when it switched: the switch's own
/// `from`, else (a first route that passed over a used-up account) the account the work left.
/// `None` when the route was kept: the handoff then comes from the runs it carries.
fn switched_from(e: &Episode, to: &Selection) -> Option<String> {
    match &e.outcome {
        Outcome::Switched(SwitchInfo {
            from: Some(from), ..
        }) => Some(from.instance_id.clone()),
        Outcome::Switched(SwitchInfo {
            from: None,
            reason: None,
            ..
        }) => HubState::work_left(e, to).map(|d| d.instance_id.clone()),
        _ => None,
    }
}

/// The account that ran the newest run a handoff carries: the account the work comes from.
/// The same account as the target is a routine turn handed its own history, not a switch.
fn handed_from(lineage: &Lineage, covered: &[u64]) -> Option<String> {
    lineage
        .runs
        .iter()
        .rev()
        .find(|r| covered.contains(&r.ordinal))
        .map(|r| r.instance_id.clone())
}

fn continued_run(lineage: &Lineage, covered: &[u64]) -> Value {
    lineage
        .runs
        .iter()
        .rev()
        .filter(|r| covered.contains(&r.ordinal))
        .find_map(|r| {
            r.interrupted.as_ref().map(|i| {
                json!({
                    "fromInstanceId": r.instance_id, "fromModel": r.model, "reason": i.reason,
                    "branch": i.branch, "filesChanged": i.file_count(), "commandsRun": i.commands(),
                    "toolCalls": i.tools.len() + i.more_tools,
                })
            })
        })
        .unwrap_or(Value::Null)
}

fn reason_from(exclusions: &[Exclusion]) -> SwitchReason {
    if exclusions
        .iter()
        .any(|e| matches!(e, Exclusion::QuotaExhausted { .. }))
    {
        SwitchReason::Exhausted
    } else if exclusions.iter().all(Exclusion::is_soft) {
        SwitchReason::Preemptive
    } else {
        SwitchReason::Error
    }
}

/// Why routing passed over the accounts ranked ahead of `position`: the first reason of the
/// nearest one that could not run. `None` for the first account, or when every account ahead
/// could run (a turn started further down the ranking on purpose).
fn fallback_reason(decisions: &[CandidateDecision], position: usize) -> Option<String> {
    decisions
        .iter()
        .filter(|d| d.position < position && !d.eligible)
        .max_by_key(|d| d.position)
        .and_then(|d| d.exclusions.first())
        .and_then(|x| match x {
            Exclusion::CannotRun { code } if own_settings_exclusion(x) => Some(code.clone()),
            _ => serde_json::to_value(x)
                .ok()
                .and_then(|v| v["reason"].as_str().map(str::to_owned)),
        })
}

/// Accounts routing passed over because of their limits, with the reason (metadata only).
fn skipped_accounts(decisions: &[CandidateDecision]) -> Vec<Value> {
    decisions
        .iter()
        .filter(|d| !d.eligible)
        .filter_map(|d| {
            d.exclusions.iter().find_map(|x| match x {
                Exclusion::QuotaExhausted {
                    window,
                    resets_at_ms,
                } => Some(json!({
                    "accountId": d.instance_id, "reason": "out_of_usage",
                    "window": window, "resetsAt": resets_at_ms,
                })),
                Exclusion::OverThreshold {
                    used_pct,
                    threshold_pct,
                } => Some(json!({
                    "accountId": d.instance_id, "reason": "nearly_used_up",
                    "usedPct": used_pct.round(), "thresholdPct": threshold_pct,
                })),
                Exclusion::CircuitOpen { until_ms } => Some(json!({
                    "accountId": d.instance_id, "reason": "cooling_down", "until": until_ms,
                })),
                _ => None,
            })
        })
        .collect()
}

/// The window and reset time a candidate was passed over for running out, when it was.
fn quota_exclusion(d: &CandidateDecision) -> Option<(Option<String>, Option<i64>)> {
    d.exclusions.iter().find_map(|x| match x {
        Exclusion::QuotaExhausted {
            window,
            resets_at_ms,
        } => Some((window.clone(), *resets_at_ms)),
        _ => None,
    })
}

/// Marks `inst` out after a quota error from it: the block every later selection sees, with
/// the best reset time known. Recorded on the first such error, whether or not the turn may
/// have done work, so the next turn never goes to an account that just said it is out.
fn record_quota_error(inner: &mut Inner, inst: &ProviderInstance, err: &ProviderError, now: i64) {
    let u = inner.state.usage_mut(inst);
    let trial_used = u.hard_block.is_some();
    // An estimate read from error text never replaces a reading the provider
    // gave exactly; with no time at all, the stored window's own reset is used.
    use crate::limits::ResetSource;
    // An error that names no window (Codex's "usage limit") is the window the
    // provider's own rate-limit report shows used up.
    let (window_id, window_kind) = match &err.window_id {
        Some(w) => (Some(w.clone()), err.window_kind),
        None => match u.used_up_window(now) {
            Some((w, k)) => (Some(w), Some(k)),
            None => (None, err.window_kind),
        },
    };
    let stored = u.stored_reset_for(window_id.as_deref(), window_kind, now);
    let parsed = err
        .resets_at_ms
        .filter(|r| *r > now)
        .map(|r| (r, err.reset_source.unwrap_or(ResetSource::Exact)));
    // The block this error replaces may already hold the provider's exact time.
    let held = u.hard_block.as_ref().and_then(|b| {
        b.resets_at_ms
            .filter(|r| *r > now && b.reset_source == Some(ResetSource::Exact))
            .map(|r| (r, ResetSource::Exact))
    });
    let stored = match (stored, held) {
        (Some((r, ResetSource::Exact)), _) => Some((r, ResetSource::Exact)),
        (_, Some(h)) => Some(h),
        (other, None) => other,
    };
    let (resets, source) = match (parsed, stored) {
        (Some((r, ResetSource::Exact)), _) => (Some(r), ResetSource::Exact),
        (Some(_), Some((r, ResetSource::Exact))) => (Some(r), ResetSource::Exact),
        (Some((r, src)), _) => (Some(r), src),
        (None, Some((r, src))) => (Some(r), src),
        (None, None) => (None, ResetSource::Unknown),
    };
    let last_trial = u.hard_block.as_ref().and_then(|b| b.last_trial_ms);
    let model = err.model.clone().or_else(|| {
        window_id
            .as_deref()
            .and_then(crate::probers::claude_weekly_scope_from_window_id)
            .map(str::to_owned)
    });
    u.record_quota_error(window_id, window_kind, model, resets, now);
    if let Some(b) = &mut u.hard_block {
        b.recovery_trial_used = trial_used;
        b.reset_source = Some(source);
        b.last_trial_ms = last_trial;
    }
}

/// About how many tokens `text` is, rounded up: four ASCII characters a token, and one token
/// for every other character (CJK text runs near one token a character).
fn estimate_tokens(text: &str) -> u64 {
    let (ascii, other) = text.chars().fold((0u64, 0u64), |(a, o), c| {
        if c.is_ascii() {
            (a + 1, o)
        } else {
            (a, o + 1)
        }
    });
    (ascii.div_ceil(4) + other).max(1)
}

/// A reply with no content, as an out-of-quota agent may return in place of an error: once
/// invisible characters ([`invisible`]: controls, every format character, Hangul and Braille
/// blanks) and ANSI escape sequences, bare code-fence lines
/// (a fence marker with at most a language tag) and empty `<think>`/`<thinking>` blocks are
/// taken out, nothing but whitespace, or a JSON value with nothing to read ([`blank`]). A
/// fenced block holding only whitespace is empty too: the fences are all it says.
fn contentless(output: &str) -> bool {
    let mut text: String = without_ansi_escapes(output)
        .chars()
        .filter(|c| !invisible(*c))
        .collect();
    text = without_empty_think_blocks(&text);
    let text: String = text
        .lines()
        .filter(|l| !bare_fence(l))
        .collect::<Vec<_>>()
        .join("\n");
    let text = text.trim();
    text.is_empty() || serde_json::from_str::<Value>(text).is_ok_and(|v| blank(&v))
}

/// Every Unicode format character (general category Cf, Unicode 15.1), as inclusive ranges.
pub(crate) const FORMAT_CHARS: &[(char, char)] = &[
    ('\u{00AD}', '\u{00AD}'),
    ('\u{0600}', '\u{0605}'),
    ('\u{061C}', '\u{061C}'),
    ('\u{06DD}', '\u{06DD}'),
    ('\u{070F}', '\u{070F}'),
    ('\u{0890}', '\u{0891}'),
    ('\u{08E2}', '\u{08E2}'),
    ('\u{180E}', '\u{180E}'),
    ('\u{200B}', '\u{200F}'),
    ('\u{202A}', '\u{202E}'),
    ('\u{2060}', '\u{2064}'),
    ('\u{2066}', '\u{206F}'),
    ('\u{FEFF}', '\u{FEFF}'),
    ('\u{FFF9}', '\u{FFFB}'),
    ('\u{110BD}', '\u{110BD}'),
    ('\u{110CD}', '\u{110CD}'),
    ('\u{13430}', '\u{1343F}'),
    ('\u{1BCA0}', '\u{1BCA3}'),
    ('\u{1D173}', '\u{1D17A}'),
    ('\u{E0001}', '\u{E0001}'),
    ('\u{E0020}', '\u{E007F}'),
];

/// Characters that draw as nothing though they are not format characters: the combining
/// grapheme joiner, the Hangul fillers and the Braille blank.
pub(crate) const BLANK_CHARS: &[char] = &[
    '\u{034F}', '\u{115F}', '\u{1160}', '\u{3164}', '\u{FFA0}', '\u{2800}',
];

/// A character a reader cannot see: a control character other than whitespace (NUL, ESC), a
/// format character, or a blank one.
fn invisible(c: char) -> bool {
    (c.is_control() && !c.is_whitespace())
        || FORMAT_CHARS.iter().any(|(lo, hi)| (*lo..=*hi).contains(&c))
        || BLANK_CHARS.contains(&c)
}

/// `text` without terminal escape sequences: CSI (`ESC [`, parameter and intermediate bytes,
/// then a final byte, as in a colour reset `\u{1b}[0m`), OSC (`ESC ]` up to BEL or `ESC \`,
/// as in a window title) and a charset designation (`ESC (` and one ASCII byte, as in
/// `ESC (B`). A CSI cut short ends at the first byte that cannot belong to it, so the text
/// after it is kept; an OSC that meets another ESC or a line end before its end is left as
/// text. A lone ESC is left for [`invisible`]. One forward pass: each OSC reads only up to
/// where it stops.
fn without_ansi_escapes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let after = &rest[c.len_utf8()..];
        if c != '\u{1b}' {
            out.push(c);
            rest = after;
            continue;
        }
        let mut next = after.chars();
        match (next.next(), next.next()) {
            (Some('['), _) => {
                let body = &after[1..];
                let params = body
                    .find(|c: char| !('\u{20}'..='\u{3f}').contains(&c))
                    .unwrap_or(body.len());
                let tail = &body[params..];
                rest = match tail.chars().next() {
                    Some(f) if ('@'..='~').contains(&f) => &tail[1..],
                    _ => tail,
                };
            }
            (Some(']'), _) => {
                let body = &after[1..];
                let stop = body.find(['\u{7}', '\u{1b}', '\n']);
                let end = stop.and_then(|i| match body.as_bytes()[i] {
                    0x07 => Some(i + 1),
                    0x1b if body.as_bytes().get(i + 1) == Some(&b'\\') => Some(i + 2),
                    _ => None,
                });
                if let Some(end) = end {
                    rest = &body[end..];
                } else {
                    out.push(c);
                    rest = after;
                }
            }
            (Some('(' | ')' | '*' | '+'), Some('\u{20}'..='\u{7e}')) => rest = &after[2..],
            _ => {
                out.push(c);
                rest = after;
            }
        }
    }
    out
}

/// `text` without `<think>…</think>` and `<thinking>…</thinking>` blocks (any case) that hold
/// only whitespace, nested ones included, in one pass: a closing tag drops the matching open
/// tag when only whitespace lies between them in what is kept so far.
fn without_empty_think_blocks(text: &str) -> String {
    const TAGS: [(&str, &str); 2] = [("<think>", "</think>"), ("<thinking>", "</thinking>")];
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    'scan: while let Some(c) = rest.chars().next() {
        if c == '<' {
            for (open, close) in TAGS {
                let closes = rest
                    .as_bytes()
                    .get(..close.len())
                    .is_some_and(|b| b.eq_ignore_ascii_case(close.as_bytes()));
                if !closes {
                    continue;
                }
                let kept = out.trim_end().len();
                let opened = kept >= open.len()
                    && out.as_bytes()[kept - open.len()..kept]
                        .eq_ignore_ascii_case(open.as_bytes());
                if opened {
                    out.truncate(kept - open.len());
                    rest = &rest[close.len()..];
                    continue 'scan;
                }
            }
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// A line that is only a code-fence marker (three or more backticks or tildes) with at most a
/// language tag: "```", "```rust", "~~~". A fence with code on the same line is content.
fn bare_fence(line: &str) -> bool {
    let l = line.trim();
    let Some(mark) = l.chars().next().filter(|c| matches!(c, '`' | '~')) else {
        return false;
    };
    let tag = l.trim_start_matches(mark);
    l.len() - tag.len() >= 3
        && tag
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-' | '.' | '#'))
}

/// A JSON value with nothing to read: null, a blank string, or a list of such, in any
/// nesting. A bare `null` or `[]` reply says nothing (no question was named), unlike a field
/// set to them. An object has nothing to read only when it is `{}` or a text holder whose
/// text is blank (`{"text": ""}`, `{"result": null}`, `{"content": []}`, `[{"type": "text",
/// "text": ""}]`): any other field set to `null` or `[]` is a structured answer of "none" (a
/// review's `{"verdict": null, "findings": []}`), and any other field (`{"type": "bug"}`)
/// says something, so the caller reads it.
fn blank(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(t) => t.trim().is_empty(),
        Value::Array(a) => a.iter().all(blank),
        Value::Object(m) => {
            let part = m.contains_key("text")
                || m.contains_key("content")
                || m.get("type").is_some_and(|t| t == "text");
            m.iter()
                .all(|(k, v)| (part && k == "type") || blank_field(k, v))
        }
        Value::Bool(_) | Value::Number(_) => false,
    }
}

/// An object's field `key` with nothing to read: a blank string, or a list or an object of
/// nothing to read. `null`, `[]` and `{}` are an answer of "none" (`{"issues": {}}` as much as
/// `{"issues": []}`), except in a text holder (`text`, `content`, `result`), where they are
/// text that is not there.
fn blank_field(key: &str, v: &Value) -> bool {
    let holder = matches!(key, "text" | "content" | "result");
    match v {
        Value::Array(a) if a.is_empty() => holder,
        Value::Object(m) if m.is_empty() => holder,
        Value::Null => holder,
        other => blank(other),
    }
}

/// Whether a candidate was passed over for its limits: out of usage or nearly used up.
fn limits_exclusion(d: &CandidateDecision) -> bool {
    d.exclusions.iter().any(|x| {
        matches!(
            x,
            Exclusion::QuotaExhausted { .. } | Exclusion::OverThreshold { .. }
        )
    })
}

/// The record of a higher-ranked account/model being skipped because its driver cannot enforce
/// the turn's tool allowlist or turn budget: closed metadata only (account ids, models, role,
/// chain, reason — never free-form task or prompt text).
fn restrictions_skipped_event(
    e: &Episode,
    from: &CandidateDecision,
    to: &Selection,
) -> ProviderEvent {
    ProviderEvent::new(
        ev::RESTRICTIONS_SKIPPED,
        json!({
            "workflowId": e.workflow_id,
            "role": crate::roles::recorded_role(e.role.as_deref()),
            "chainId": e.chain_id,
            "chainRevision": e.chain_revision,
            "fromAccountId": from.instance_id,
            "fromModel": from.model,
            "fromPosition": from.position,
            "toAccountId": to.instance_id,
            "toModel": to.model,
            "toPosition": to.position,
            "reason": "restrictions_unenforced",
        }),
    )
    .tag(ev::TAG_WORKFLOW, e.workflow_id.as_str())
    .tag(ev::TAG_INSTANCE, from.instance_id.as_str())
}

/// The record of work moving off a used-up account: account ids, model, window and reset time
/// only (never an account label or email).
fn fell_back_event(
    e: &Episode,
    from: &CandidateDecision,
    to: &Selection,
    mode: &str,
) -> ProviderEvent {
    let quota = quota_exclusion(from);
    // Why the work left: the account ran out, or its usage passed the switching threshold.
    let reason = if quota.is_some() {
        "out_of_usage"
    } else {
        "nearly_used_up"
    };
    let (window, resets_at) = quota.unwrap_or_default();
    ProviderEvent::new(
        ev::QUOTA_FELL_BACK,
        json!({
            "workflowId": e.workflow_id, "role": crate::roles::recorded_role(e.role.as_deref()), "mode": mode,
            "fromAccountId": from.instance_id, "fromModel": from.model, "fromReason": reason,
            "toAccountId": to.instance_id, "toModel": to.model, "toPosition": to.position,
            "window": window, "resetsAt": resets_at,
            "chainId": e.chain_id, "chainRevision": e.chain_revision,
        }),
    )
    .tag(ev::TAG_WORKFLOW, e.workflow_id.as_str())
    .tag(ev::TAG_INSTANCE, to.instance_id.as_str())
}

fn exclusion_label(e: &Exclusion) -> String {
    match e {
        Exclusion::QuotaExhausted {
            window,
            resets_at_ms,
        } => format!(
            "quota exhausted{}{}",
            window
                .as_deref()
                .map(|w| format!(" ({w})"))
                .unwrap_or_default(),
            resets_at_ms
                .map(|r| format!(", resets {}", rfc3339(r)))
                .unwrap_or_default()
        ),
        Exclusion::BudgetDenied { detail } => format!("budget veto: {detail}"),
        Exclusion::CircuitOpen { until_ms } => format!("cooling down until {}", rfc3339(*until_ms)),
        Exclusion::ActiveSubscriptionHasQuota { vendor } => {
            format!("the active {vendor} subscription has not reached its limit")
        }
        Exclusion::TierIncompatible { required, .. } => format!(
            "outside compatible tier {}",
            required.as_deref().unwrap_or("(untiered)")
        ),
        Exclusion::RoleDenied { role } => format!("denied for `{role}`"),
        Exclusion::RestrictionsUnenforced => {
            "cannot enforce the turn's tool allowlist / turn budget".into()
        }
        Exclusion::OverThreshold {
            used_pct,
            threshold_pct,
        } => {
            format!("{used_pct:.0}% used (threshold {threshold_pct:.0}%)")
        }
        Exclusion::UnknownInstance => "unknown_instance".into(),
        Exclusion::Removed => "removed".into(),
        Exclusion::Disabled => "disabled".into(),
        Exclusion::SignOutPending => "sign_out_pending".into(),
        Exclusion::AuthRequired => "auth_required".into(),
        Exclusion::UnknownDriver => "unknown_driver".into(),
        Exclusion::ModelNotServed => "model_not_served".into(),
        x if own_settings_exclusion(x) => "not started because of its own files".into(),
        Exclusion::CannotRun { .. } => "cannot_run".into(),
        Exclusion::ContextTooSmall {
            needed_tokens,
            window_tokens,
        } => format!(
            "the prompt needs about {needed_tokens} tokens; its context holds {window_tokens}"
        ),
        Exclusion::ModelUnavailable { until_ms } => {
            format!("model unavailable until {}", rfc3339(*until_ms))
        }
    }
}

/// How a candidate kept out by an exclusion can come back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Recovery {
    /// It passes on its own: a used-up window resets, a circuit closes, a model set aside
    /// returns.
    OnItsOwn,
    /// A person clears it: signs in, raises the budget, switches the account on, installs or
    /// repairs its tool.
    Person,
    /// Not for this turn: the account is gone or unknown, cannot serve the role, model, tier
    /// or restrictions, is signing out, gives way to its vendor's subscription, or is too
    /// small for the prompt.
    Never,
}

/// Every exclusion kind in exactly one [`Recovery`] group. No catch-all arm: a new kind does
/// not compile until it is placed.
fn recovery(x: &Exclusion) -> Recovery {
    match x {
        Exclusion::QuotaExhausted { .. }
        | Exclusion::OverThreshold { .. }
        | Exclusion::CircuitOpen { .. }
        | Exclusion::ModelUnavailable { .. } => Recovery::OnItsOwn,
        Exclusion::AuthRequired
        | Exclusion::BudgetDenied { .. }
        | Exclusion::Disabled
        | Exclusion::CannotRun { .. } => Recovery::Person,
        Exclusion::UnknownInstance
        | Exclusion::Removed
        | Exclusion::SignOutPending
        | Exclusion::UnknownDriver
        | Exclusion::RoleDenied { .. }
        | Exclusion::ModelNotServed
        | Exclusion::TierIncompatible { .. }
        | Exclusion::ActiveSubscriptionHasQuota { .. }
        | Exclusion::RestrictionsUnenforced
        | Exclusion::ContextTooSmall { .. } => Recovery::Never,
    }
}

/// Whether the engine waits on this candidate to come back: it ran out or tripped, and
/// nothing but its limits keeps it out (the accounts a suspension lists in `waiting_on`).
fn waits_on_reset(d: &CandidateDecision) -> bool {
    let limited = d.exclusions.iter().any(|x| {
        matches!(
            x,
            Exclusion::QuotaExhausted { .. } | Exclusion::CircuitOpen { .. }
        )
    });
    let only_limits = d.exclusions.iter().all(|x| {
        matches!(
            x,
            Exclusion::QuotaExhausted { .. }
                | Exclusion::CircuitOpen { .. }
                | Exclusion::OverThreshold { .. }
        )
    });
    limited && only_limits
}

fn suspension(
    reason: &str,
    chain_id: &str,
    decisions: &[CandidateDecision],
    proposed: Option<Selection>,
    now: i64,
) -> Suspension {
    // Candidates whose window is too small for the prompt: (needed, window). Whatever else
    // keeps them out, coming back would not make the prompt fit.
    let size = |d: &CandidateDecision| {
        d.exclusions.iter().find_map(|x| match x {
            Exclusion::ContextTooSmall {
                needed_tokens,
                window_tokens,
            } => Some((*needed_tokens, *window_tokens)),
            _ => None,
        })
    };
    // The most any too-small candidate needed, and the largest window among them.
    let too_small = decisions
        .iter()
        .filter_map(size)
        .reduce(|a, b| (a.0.max(b.0), a.1.max(b.1)));
    // A candidate kept out only by what passes on its own (a used up window, a tripped circuit,
    // a model set aside for a while) gives the retry time, and one that a person can also clear
    // (a sign-in, a budget raise) still holds the prompt. A too-small one is neither. With none
    // of them, the prompt is too big for every model that could run it.
    let passes = |x: &Exclusion| recovery(x) == Recovery::OnItsOwn;
    let person_clears = |x: &Exclusion| recovery(x) == Recovery::Person;
    let next = decisions
        .iter()
        .filter(|d| d.exclusions.iter().all(passes))
        .filter_map(|d| d.next_eligible_at_ms)
        .min();
    let recoverable = decisions
        .iter()
        .any(|d| d.exclusions.iter().all(|x| passes(x) || person_clears(x)));
    // Too small for every model that could run it: the sizes travel with the reason.
    let too_small_for_all =
        too_small.filter(|_| reason == "all_candidates_unavailable" && !recoverable);
    let reason = if too_small_for_all.is_some() {
        CONTEXT_TOO_SMALL
    } else {
        reason
    };
    let parts: Vec<String> = decisions
        .iter()
        .map(|d| {
            let why: Vec<String> = d.exclusions.iter().map(exclusion_label).collect();
            format!(
                "{} / {}: {}",
                d.instance_id,
                d.model,
                if why.is_empty() {
                    "eligible".into()
                } else {
                    why.join("; ")
                }
            )
        })
        .collect();
    let lead = if let Some((needed, largest)) = too_small_for_all {
        format!(
            "The prompt needs about {needed} tokens but the largest available model in chain \
             `{chain_id}` holds {largest}: shorten the prompt or rank a larger-window model by \
             name in Settings → AI accounts → Roles."
        )
    } else {
        match reason {
            "approval_required" => format!(
                "Switching is set to ask first in chain `{chain_id}`; approve {} with an explicit switch.",
                proposed
                    .as_ref()
                    .map(|p| format!("`{}`", p.instance_id))
                    .unwrap_or_else(|| "a target".into())
            ),
            SWITCH_OFFERED => format!(
                "The current account in chain `{chain_id}` is out of usage; switch to {} to continue.",
                proposed
                    .as_ref()
                    .map(|p| format!("`{}`", p.instance_id))
                    .unwrap_or_else(|| "the next account".into())
            ),
            WEAKER_MODEL_ONLY => format!(
                "Only a much weaker model is left in chain `{chain_id}`: {}. Tamma will not use it \
                 without you. To let it do this work, rank it by name for this role in Settings → \
                 Agents → Roles; or wait for a stronger account to come back, then try again.",
                proposed
                    .as_ref()
                    .map(|p| if p.model.is_empty() {
                        format!("`{}` on its default model", p.instance_id)
                    } else {
                        format!("`{}` on `{}`", p.instance_id, p.model)
                    })
                    .unwrap_or_else(|| "a weak model".into())
            ),
            "pinned_never_switch" => format!(
                "Chain `{chain_id}` is pinned (never switch) and its current account cannot run."
            ),
            _ => format!("All candidates in chain `{chain_id}` are unavailable."),
        }
    };
    let any =
        |test: fn(&Exclusion) -> bool| decisions.iter().any(|d| d.exclusions.iter().any(test));
    let action = if reason == CONTEXT_TOO_SMALL {
        ""
    } else if any(own_settings_exclusion) && !any(|x| matches!(x, Exclusion::BudgetDenied { .. })) {
        // Beside "not started because of its own files", the budget would sound like the reason.
        " Redeem a reset credit, add or re-authenticate an account, or switch manually."
    } else {
        " Redeem a reset credit, raise the budget, add or re-authenticate an account, or switch manually."
    };
    let when = next
        .map(|n| format!(" Next eligible retry: {}.", rfc3339(n)))
        .unwrap_or_default();
    let mut waiting_on: Vec<String> = Vec::new();
    // A question for the person never resumes on its own when an account comes back.
    if !matches!(
        reason,
        "approval_required" | SWITCH_OFFERED | WEAKER_MODEL_ONLY | CONTEXT_TOO_SMALL
    ) {
        for d in decisions {
            if waits_on_reset(d) && !waiting_on.contains(&d.instance_id) {
                waiting_on.push(d.instance_id.clone());
            }
        }
    }
    Suspension {
        reason: reason.into(),
        detail: format!("{lead} {}.{when}{action}", parts.join(" | ")),
        next_eligible_at_ms: next,
        proposed,
        decisions: decisions.to_vec(),
        at_ms: now,
        waiting_on,
        offer_id: None,
        max_output_tokens: None,
    }
}

/// The canonical role whose model list ran the turn ([`crate::roles::recorded_role`]).
fn recorded_role(spec: &TurnSpec) -> String {
    crate::roles::recorded_role(spec.role.as_deref())
}

/// The usage record's [`crate::turn_usage::TurnTrace`]: where the turn sat in its run and how
/// it was routed, leaving out what is empty or usual.
fn turn_trace(
    spec: &TurnSpec,
    d: &Dispatch,
    record: &crate::turn_usage::TurnUsageRecord,
    outcome: &TurnOutcome,
) -> crate::turn_usage::TurnTrace {
    let nonempty = |s: &Option<String>| s.clone().filter(|s| !s.is_empty());
    let mut aux: Vec<String> = outcome
        .aux_models
        .iter()
        .filter(|m| {
            !m.is_empty()
                && (record.model_source != crate::turn_usage::ModelSource::Reported
                    || m.as_str() != record.model.as_str())
        })
        .cloned()
        .collect();
    aux.sort();
    aux.dedup();
    let launched_model = outcome
        .launched_model
        .clone()
        .filter(|s| !s.is_empty())
        .or_else(|| (!d.request.model.is_empty()).then(|| d.request.model.clone()));
    let reported_model = (record.model_source == crate::turn_usage::ModelSource::Reported)
        .then(|| record.model.clone());
    crate::turn_usage::TurnTrace {
        live_turn_id: nonempty(&spec.place.live_turn_id),
        sub_thread_id: nonempty(&spec.place.sub_thread_id),
        stage_id: nonempty(&spec.stage_id),
        step_id: nonempty(&spec.place.step_id),
        stage: nonempty(&spec.place.stage),
        brain_role: nonempty(&spec.place.brain_role),
        legacy_work_role: None,
        legacy_routing_role: None,
        requested_model: (!d.selection.model.is_empty() && d.selection.model != record.model)
            .then(|| d.selection.model.clone()),
        launched_model,
        reported_model,
        aux_models: aux,
        model_usage: record.trace.model_usage.clone(),
        token_breakdown: record.trace.token_breakdown,
        cost_source: record.trace.cost_source,
        resumed: d
            .request
            .native_thread_id
            .as_deref()
            .is_some_and(|s| !s.is_empty()),
        rank_position: (d.selection.position > 0).then_some(d.selection.position),
        fallback_reason: d.fallback_reason.clone(),
        person_wait_ms: (d.person_wait_ms > 0).then_some(d.person_wait_ms),
    }
}

/// Populates cost, breakdown, and three-kind model fields on `PROVIDER_RUN.FINISH.SUCCEEDED` /
/// `PROVIDER_RUN.FINISH.FAILED` from the turn's single computed [`TurnUsageRecord`].
fn attach_finish_cost_and_models(
    payload: &mut Value,
    record: &crate::turn_usage::TurnUsageRecord,
    d: &Dispatch,
    inst: &ProviderInstance,
) -> crate::model_kinds::TurnModels {
    record.apply_to_finish_payload(payload);
    // The three kinds of model, never filled from one another (`crate::model_kinds`).
    let (resolved, resolved_source) = crate::turn_usage::resolve_model(
        None,
        &d.selection.model,
        inst.default_model.as_deref(),
        &inst.models,
        &inst.driver.display_provider(),
    );
    let resolved =
        (resolved_source != crate::turn_usage::ModelSource::Unresolved).then_some(resolved);
    let reported = (record.model_source == crate::turn_usage::ModelSource::Reported)
        .then(|| record.model.clone());
    let models = crate::model_kinds::TurnModels::new(
        Some(&d.selection.model),
        resolved.as_deref(),
        reported.as_deref(),
    );
    if let Some(m) = &models.requested {
        payload["requestedModel"] = json!(m);
    }
    if let Some(m) = &models.resolved {
        payload["resolvedModel"] = json!(m);
    }
    payload["resolvedModelSource"] = json!(resolved_source);
    models
}

/// `COST.TURN.RECORDED` for one turn's usage record, tagged with its account, run and project.
fn usage_recorded(
    record: &crate::turn_usage::TurnUsageRecord,
    spec: &TurnSpec,
    inst: &ProviderInstance,
) -> ProviderEvent {
    let mut recorded = ProviderEvent::new(ev::TURN_USAGE_RECORDED, json!(record))
        .tag(ev::TAG_INSTANCE, inst.instance_id.as_str());
    if let Some(run) = &record.run_id {
        recorded = recorded.tag(ev::TAG_WORKFLOW, run.clone());
    }
    if let Some(p) = &spec.project_id {
        recorded = recorded.tag(ev::TAG_PROJECT, p.clone());
    }
    recorded
}

/// The structured fail-closed error for a restricted turn no account can enforce.
/// Run history for one completed turn: the owner's role whose model list ran it, the account
/// that did it (and its place in the ranking) and its models by kind. Metadata only.
fn role_resolved_event(
    spec: &TurnSpec,
    d: &Dispatch,
    inst: &ProviderInstance,
    models: &crate::model_kinds::TurnModels,
    trace: &crate::turn_usage::TurnTrace,
    review: Option<crate::roles::IndependenceCheck>,
    reviewer_model_listed: Option<bool>,
) -> ProviderEvent {
    let role = recorded_role(spec);
    let mut e = ProviderEvent::new(
        ev::ROLE_RESOLVED,
        json!({
            "workflowId": spec.workflow_id,
            "runId": spec.run_id,
            "role": role,
            "accountId": inst.instance_id,
            "provider": inst.driver.display_provider(),
            "requestedModel": models.requested,
            "resolvedModel": models.resolved,
            "actualModel": models.reported,
            "rankPosition": d.selection.position,
            "fellBack": d.selection.position > 0,
            "reviewer_independence": review.map(|r| r.independence),
            "reviewer_independence_basis": review.map(|r| r.basis),
            "reviewer_independence_failed": review.map(|r| r.failed),
            "reviewer_model_listed": reviewer_model_listed,
        }),
    );
    if let Some(m) = trace.launched_model.as_deref().filter(|s| !s.is_empty()) {
        e.payload["launchedModel"] = json!(m);
    }
    if !trace.aux_models.is_empty() {
        e.payload["auxModels"] = json!(&trace.aux_models);
    }
    if let Some(brain_role) = spec.place.brain_role.as_deref().filter(|s| !s.is_empty()) {
        e.payload["brainRole"] = json!(brain_role);
    }
    if let Some(stage) = spec
        .place
        .stage
        .as_deref()
        .or(spec.stage_id.as_deref())
        .filter(|s| !s.is_empty())
    {
        e.payload["stage"] = json!(stage);
    }
    e = e
        .tag(
            ev::TAG_WORKFLOW,
            spec.run_id
                .clone()
                .filter(|r| !r.is_empty())
                .unwrap_or_else(|| spec.workflow_id.clone()),
        )
        .tag(ev::TAG_INSTANCE, inst.instance_id.as_str());
    if let Some(p) = &spec.project_id {
        e = e.tag(ev::TAG_PROJECT, p.clone());
    }
    e
}

/// A `TAMMA_SANDBOX_WRITE_ROOTS` value Tamma refuses: the error names the folder at fault.
fn write_roots_refused(err: &tamma_core::sandbox_write_roots::WriteRootsError) -> HubError {
    HubError::invalid(format!("{err}; the turn did not start")).with_data(json!({
        "code": err.code(),
        "path": err.path().to_string_lossy(),
    }))
}

fn restrictions_unenforced(attempts: &[Value]) -> HubError {
    HubError::invalid(
        "no healthy provider account can enforce this turn's tool allowlist / turn budget",
    )
    .with_data(json!({
        "reason": RESTRICTIONS_UNENFORCED,
        "error_kind": ErrorKind::Unsupported,
        "attempts": attempts,
    }))
}

fn program_display_label(inst: &ProviderInstance) -> String {
    let name = inst.display_name.trim();
    if name.is_empty() {
        inst.instance_id.as_str().to_owned()
    } else {
        name.to_owned()
    }
}

fn approval_gate_required(
    rejected_program: &str,
    eligible_programs: &[String],
    attempts: &[Value],
) -> HubError {
    let message = if eligible_programs.is_empty() {
        format!(
            "{rejected_program} cannot run this step because it does not ask before running \
             commands or editing files, and none of your other set-up programs can. Set up a \
             program that asks before actions (such as Claude Code, Codex, or OpenCode serve) to \
             continue."
        )
    } else {
        format!(
            "{rejected_program} cannot run this step because it does not ask before running \
             commands or editing files. Switch to one of your set-up programs that can: {}.",
            eligible_programs.join(", ")
        )
    };
    HubError::invalid(message).with_data(json!({
        "reason": APPROVAL_GATE_REQUIRED,
        "error_kind": ErrorKind::Unsupported,
        "rejected_program": rejected_program,
        "eligible_programs": eligible_programs,
        "attempts": attempts,
    }))
}

fn sel_of(d: &CandidateDecision) -> Selection {
    Selection {
        instance_id: d.instance_id.clone(),
        model: d.model.clone(),
        tier: d.tier.clone(),
        position: d.position,
    }
}

impl HubState {
    fn take_claude_watermark(&mut self, account: &str, session: &str) -> Option<Micros> {
        let sessions = self.claude_cost_totals.get_mut(account)?;
        let total = sessions.remove(session);
        if sessions.is_empty() {
            self.claude_cost_totals.remove(account);
        }
        total
    }

    fn prune_claude_watermarks(&mut self, inst: &ProviderInstance, latest: Option<&str>) {
        const MAX_SESSIONS_PER_ACCOUNT: usize = 256;
        let account = inst.instance_id.fold_key();
        let Some(sessions) = self.claude_cost_totals.get_mut(&account) else {
            return;
        };
        let live: std::collections::BTreeSet<_> = self
            .lineages
            .values()
            .filter_map(|lineage| {
                lineage.compatible_thread(inst.instance_id.as_str(), inst.credential_generation)
            })
            .map(|thread| thread.native_thread_id.as_str())
            .collect();
        sessions.retain(|session, _| !session.is_empty() && live.contains(session.as_str()));
        // Keep the just-completed session when the account has more resumable threads
        // than the cache can hold. Evicted sessions use an estimate on their next turn.
        if sessions.len() > MAX_SESSIONS_PER_ACCOUNT {
            let latest = latest.and_then(|session| sessions.remove_entry(session));
            let limit = MAX_SESSIONS_PER_ACCOUNT - usize::from(latest.is_some());
            while sessions.len() > limit {
                sessions.pop_first();
            }
            sessions.extend(latest);
        }
        if sessions.is_empty() {
            self.claude_cost_totals.remove(&account);
        }
    }

    fn claude_turn_cost(
        &mut self,
        dispatch: &Dispatch,
        outcome: &TurnOutcome,
        resumable: bool,
    ) -> Option<Micros> {
        let inst = &dispatch.ctx.instance;
        let resumed_session = dispatch
            .request
            .native_thread_id
            .as_deref()
            .filter(|s| !s.is_empty());
        let result_session = outcome
            .native_thread_id
            .as_deref()
            .filter(|s| !s.is_empty());
        let total = outcome.reported_cost_micros;
        let Some(session) = result_session.or(resumed_session) else {
            return total;
        };
        let account = inst.instance_id.fold_key();
        // Incremental turn costs (e.g. summed assistant `costUSD` without a session-wide
        // `total_cost_usd`) are already per-turn: never subtract a prior session watermark, and
        // advance the cumulative session watermark by known incremental charges so a subsequent
        // cumulative `total_cost_usd` still computes the exact delta.
        if outcome.reported_cost_is_incremental {
            let next_watermark = match (resumable, total, resumed_session) {
                (true, Some(inc), None) => Some(inc),
                (true, Some(inc), Some(resumed)) if resumed == session => dispatch
                    .prior_watermark
                    .map(|prev| prev.saturating_add(inc)),
                _ => None,
            };
            if let Some(wm) = next_watermark {
                self.claude_cost_totals
                    .entry(account)
                    .or_default()
                    .insert(session.to_owned(), wm);
            } else {
                self.take_claude_watermark(&account, session);
            }
            self.prune_claude_watermarks(inst, Some(session));
            return total;
        }
        if let Some(total) = total.filter(|_| resumable) {
            self.claude_cost_totals
                .entry(account)
                .or_default()
                .insert(session.to_owned(), total);
        } else {
            // A later delta would include a turn whose total we could not retain.
            self.take_claude_watermark(&account, session);
        }
        self.prune_claude_watermarks(inst, Some(session));
        match resumed_session {
            None => total,
            Some(resumed) if resumed == session => total
                .zip(dispatch.prior_watermark)
                .and_then(|(total, prev)| total.checked_sub(prev))
                .filter(|delta| *delta >= 0),
            // Claude can report a different session after a reset. Seed its baseline.
            Some(_) => None,
        }
    }

    /// Map each ranked account to whether any of its chains is usable by this project.
    fn account_rankings(&self, project: Option<&str>) -> BTreeMap<String, bool> {
        let mut ranked = BTreeMap::new();
        for chain in self.chains.chains.values() {
            let usable =
                project.is_none_or(|p| chain.scope.project.as_deref().is_none_or(|cp| cp == p));
            for entry in &chain.entries {
                *ranked
                    .entry(entry.instance_id.to_ascii_lowercase())
                    .or_default() |= usable;
            }
        }
        ranked
    }

    /// Whether `id` is still the very account some work was started for: the same add (nonce)
    /// and the same credentials. Late work of a removed account, or of credentials since
    /// replaced, must not touch what is there now.
    fn same_account(&self, id: &str, credential_generation: u64, nonce: &str) -> bool {
        self.registry.live(id).is_ok_and(|i| {
            i.credential_generation == credential_generation && i.instance_nonce == nonce
        })
    }

    /// Drops everything kept for a removed account, so a new account that reuses its id starts
    /// clean: usage and limits, a remembered ACP sign-in, its places in rankings and project
    /// orders (and rules naming it), routing that points at it, and native sessions it could
    /// resume. Work it authored is no longer attributed to the id (a reviewer can't claim to be
    /// independent of an author it can't find). Returns the chain events to emit.
    fn forget_account(&mut self, inst: &ProviderInstance) -> Vec<ProviderEvent> {
        let id = inst.instance_id.as_str();
        let fold = inst.instance_id.fold_key();
        let is = |other: &str| other.eq_ignore_ascii_case(id);
        self.usage.remove(&fold);
        self.claude_cost_totals.remove(&fold);
        self.verified_acp_logins.remove(&fold);
        self.credits.by_command.retain(|_, r| !is(&r.instance_id));

        let names_it = |rule: &String| {
            rule.split_once('#')
                .map(|(_, account)| account.strip_suffix("#default").unwrap_or(account))
                .is_some_and(is)
        };
        let mut changed: Vec<(String, Option<ProviderChain>)> = Vec::new();
        for (chain_id, chain) in &mut self.chains.chains {
            let before = chain.clone();
            chain.entries.retain(|e| !is(&e.instance_id));
            if let Some(rules) = chain.policy.role_models.as_mut() {
                rules.allow.retain(|r| !names_it(r));
                rules.deny.retain(|r| !names_it(r));
            }
            if *chain != before {
                changed.push((chain_id.clone(), Some(chain.clone())));
            }
        }
        if let Some(rules) = self.chains.default_policy.role_models.as_mut() {
            rules.allow.retain(|r| !names_it(r));
            rules.deny.retain(|r| !names_it(r));
        }
        // An account added again later under this id is a new account: offer it again.
        for offered in self.chains.role_offers.values_mut() {
            offered.remove(&fold);
        }
        self.chains.roles_appended.retain(|a| !is(&a.instance_id));
        for (chain_id, chain) in &mut changed {
            if chain.as_ref().is_some_and(|c| c.entries.is_empty()) {
                self.chains.chains.remove(chain_id.as_str());
                *chain = None;
            }
        }
        if !changed.is_empty() {
            self.chains.revision += 1;
        }

        // Routing: never continue on, wait for, or count as an author an account that is gone.
        let gone = format!("removed:{}", inst.instance_nonce);
        for route in self.routes.values_mut() {
            if route.current.as_ref().is_some_and(|c| is(&c.instance_id)) {
                route.current = None;
                route.via_failover = false;
                route.manual_model = false;
            }
            for author in &mut route.review_authors {
                if is(author) {
                    author.clone_from(&gone);
                }
            }
            if let Some(suspended) = route.suspended.as_mut() {
                suspended.waiting_on.retain(|w| !is(w));
                if suspended
                    .proposed
                    .as_ref()
                    .is_some_and(|p| is(&p.instance_id))
                {
                    suspended.proposed = None;
                }
            }
        }
        // Native sessions belong to the removed account; never resume them on a new one.
        for lineage in self.lineages.values_mut() {
            lineage.threads.retain(|t| !is(&t.instance_id));
        }

        let revision = self.chains.revision;
        changed
            .into_iter()
            .map(|(chain_id, chain)| {
                ProviderEvent::new(
                    ev::CHAIN_UPDATED,
                    json!({"chainId": chain_id, "revision": revision, "chain": chain, "tiers": self.chains.tiers}),
                )
            })
            .collect()
    }

    fn usage_mut(&mut self, inst: &ProviderInstance) -> &mut UsageState {
        self.usage
            .entry(inst.instance_id.fold_key())
            .or_insert_with(|| UsageState::new(inst.credential_generation))
    }

    fn lineage_mut(&mut self, wf: &str) -> &mut Lineage {
        self.lineages
            .entry(wf.to_owned())
            .or_insert_with(|| Lineage::new(wf))
    }

    fn check_lineage_project(&self, wf: &str, project_id: Option<&str>) -> Result<(), HubError> {
        let target_project = project_id.filter(|p| !p.is_empty());
        if let Some(existing) = self.lineages.get(wf) {
            if existing.project_id.is_some() && existing.project_id.as_deref() != target_project {
                return Err(HubError::conflict(
                    "workflow lineage belongs to another project",
                ));
            }
        }
        Ok(())
    }

    fn lineage_mut_for_project(
        &mut self,
        wf: &str,
        project_id: Option<&str>,
    ) -> Result<&mut Lineage, HubError> {
        self.check_lineage_project(wf, project_id)?;
        let target_project = project_id.filter(|p| !p.is_empty()).map(str::to_owned);
        if let Some(existing) = self.lineages.get(wf) {
            if existing.project_id.is_none() && target_project.is_some() {
                // Never adopt unowned legacy lineage into a project; start an isolated lineage
                // for this project if legacy history already exists.
                let has_legacy_history = !existing.runs.is_empty()
                    || !existing.threads.is_empty()
                    || !existing.handoffs.is_empty();
                if has_legacy_history {
                    let mut fresh = Lineage::new(wf);
                    fresh.project_id = target_project;
                    self.lineages.insert(wf.to_owned(), fresh);
                    return Ok(self.lineage_mut(wf));
                }
            }
        }
        let lineage = self.lineage_mut(wf);
        if lineage.project_id.is_none() {
            lineage.project_id = target_project;
        }
        Ok(lineage)
    }

    /// What keeps `inst` from running work, if anything ([`crate::health`]). A verified
    /// sign-in failure comes first, then a setup that cannot run, then being out of usage,
    /// then a service resting after repeated errors.
    fn health_issue(
        &self,
        inst: &ProviderInstance,
        now: i64,
    ) -> Option<crate::health::HealthIssue> {
        use crate::health::HealthIssue;
        let u = self.usage.get(&inst.instance_id.fold_key());
        let sign_in = inst.state == InstanceState::AuthRequired
            || u.is_some_and(|u| {
                matches!(u.unavailable, Some(Unavailability::AuthRequired))
                    || u.cannot_run.as_deref()
                        == Some(crate::drivers::antigravity_layout::SIGN_IN_UNCONFIRMED_CODE)
            });
        if sign_in {
            return Some(HealthIssue::SignIn);
        }
        match self.account_status(inst, now) {
            "cannot_run" => Some(HealthIssue::CannotRun),
            "exhausted" => Some(HealthIssue::Out),
            "cooldown" => Some(HealthIssue::Unreachable),
            // The limits say it is used up even when no turn has hit the wall yet (what the
            // status bar shows as out).
            _ if u.is_some_and(|u| {
                crate::limits::status(u, &inst.plan_limits, now).state
                    == crate::limits::LimitState::Out
            }) =>
            {
                Some(HealthIssue::Out)
            }
            // It runs, but without Tamma's tools: the least of the issues.
            _ if u.is_some_and(|u| u.tools_hidden.is_hidden()) => Some(HealthIssue::ToolsHidden),
            _ => None,
        }
    }

    /// The first ready account ranked after `inst`: chains that rank it, the Chat ranking
    /// first, then shared rankings before project ones (or every ranking when none ranks
    /// it). Ready means turned on, able to run and with no [`HubState::health_issue`].
    fn ready_fallback(
        &self,
        inst: &ProviderInstance,
        now: i64,
    ) -> Option<crate::health::NamedAccount> {
        let me = inst.instance_id.as_str();
        let ranks_me = |c: &&crate::chains::ProviderChain| {
            c.entries
                .iter()
                .any(|e| e.instance_id.eq_ignore_ascii_case(me))
        };
        let mut chains: Vec<&crate::chains::ProviderChain> =
            self.chains.chains.values().filter(ranks_me).collect();
        if chains.is_empty() {
            chains = self.chains.chains.values().collect();
        }
        chains.sort_by_key(|c| {
            (
                crate::roles::recorded_role(c.scope.role.as_deref()) != "orchestrator",
                c.scope.project.is_some(),
                c.id.clone(),
            )
        });
        chains
            .into_iter()
            .flat_map(|c| c.entries.iter())
            .filter(|e| !e.instance_id.eq_ignore_ascii_case(me))
            .filter_map(|e| self.registry.live(&e.instance_id).ok())
            .find(|other| {
                account_can_run(self, other, now)
                    && !self
                        .health_issue(other, now)
                        .is_some_and(crate::health::HealthIssue::blocks_work)
            })
            .map(named_account)
    }

    fn account_status(&self, inst: &ProviderInstance, now: i64) -> &'static str {
        let u = self.usage.get(&inst.instance_id.fold_key());
        if u.is_some_and(|u| u.cannot_run_at(now).is_some()) {
            "cannot_run"
        } else if u.is_some_and(|u| u.hard_block.as_ref().is_some_and(|b| b.model.is_none())) {
            "exhausted"
        } else if u.is_some_and(|u| u.circuit_open_until(now).is_some()) {
            "cooldown"
        } else if self.routes.values().any(|r| {
            r.current.as_ref().is_some_and(|c| {
                c.instance_id
                    .eq_ignore_ascii_case(inst.instance_id.as_str())
            })
        }) {
            "active"
        } else {
            "standby"
        }
    }

    /// The Desktop projection's account payload (`PROVIDER.QUOTA.*`).
    fn account_payload(&self, inst: &ProviderInstance, now: i64) -> Value {
        let u = self.usage.get(&inst.instance_id.fold_key());
        let (live, passive, cap) = u
            .map(|u| u.meters(&inst.plan_limits, now))
            .unwrap_or_default();
        let label = if inst.account_label.is_empty() {
            inst.display_name.clone()
        } else {
            inst.account_label.clone()
        };
        json!({
            "provider_instance_id": inst.instance_id,
            "accountId": inst.instance_id,
            "provider": inst.driver.display_provider(),
            "vendor": inst.driver.vendor(),
            "account": label,
            "plan": inst.plan,
            "status": self.account_status(inst, now),
            "live": live,
            "passive": passive,
            "planCap": cap.map(|(used, cap, unit)| json!({"used": used, "cap": cap, "unit": unit})),
            "models": inst.models,
            "driver": inst.driver.wire(),
            "billing": inst.billing,
            "credentialGeneration": inst.credential_generation,
            "stale": u.is_some_and(|u| u.stale),
            "limits": u.map(|u| crate::limits::status(u, &inst.plan_limits, now)),
        })
    }

    fn account_event(
        &self,
        ty: &'static str,
        inst: &ProviderInstance,
        now: i64,
        extra: Value,
    ) -> ProviderEvent {
        let mut payload = self.account_payload(inst, now);
        if let (Some(p), Value::Object(extra)) = (payload.as_object_mut(), extra) {
            for (k, v) in extra {
                p.insert(k, v);
            }
        }
        ProviderEvent::new(ty, payload).tag(ev::TAG_INSTANCE, inst.instance_id.as_str())
    }

    /// Posts the "out" notice once when an account runs out and the "back" notice once when it
    /// comes back (de-duplicated by account and window), and records a detected reset with how
    /// it was detected. Metadata only.
    fn limit_notices(
        &mut self,
        inst: &ProviderInstance,
        reset: Option<(crate::limits::ResetDetection, Option<String>, Option<i64>)>,
        recovered: bool,
        now: i64,
    ) -> Vec<ProviderEvent> {
        use crate::limits::LimitState;
        let Some(u) = self.usage.get_mut(&inst.instance_id.fold_key()) else {
            return Vec::new();
        };
        let status = crate::limits::status(u, &inst.plan_limits, now);
        let key = status.window_id.clone().unwrap_or_else(|| "any".into());
        let mut post_out = false;
        let mut post_back = false;
        if status.state == LimitState::Out {
            match u.notices.out.as_deref() {
                // One outage: an unnamed "out" that a later reading names is the same outage.
                Some(o) if o == key || o == "any" || key == "any" => {
                    if o == "any" {
                        u.notices.out = Some(key);
                    }
                }
                _ => {
                    u.notices.out = Some(key);
                    post_out = true;
                }
            }
            u.notices.near = None;
        } else {
            // "Back" only ends an announced outage, and only when the account is known to run:
            // usable (ok or nearly used up) or a verified recovery. A reading that merely
            // expired (unknown) is not "back".
            let usable = matches!(status.state, LimitState::Ok | LimitState::Near);
            if u.notices.out.is_some() && (usable || recovered) {
                u.notices.out = None;
                post_back = true;
            }
            // Nearly used up is a badge, never a notice.
            u.notices.near = (status.state == LimitState::Near).then_some(key);
        }
        let mut out = Vec::new();
        if let Some((how, window, expected)) = &reset {
            out.push(self.account_event(
                ev::LIMIT_RESET_DETECTED,
                inst,
                now,
                json!({
                    "windowId": window,
                    "detection": how,
                    "expectedResetsAt": expected,
                    "detectedAt": now,
                }),
            ));
        }
        if post_out || post_back {
            out.push(self.account_event(
                ev::LIMIT_NOTICE,
                inst,
                now,
                json!({
                    "notice": if post_out { "out" } else { "back" },
                    "window": status.window,
                    "windowId": status.window_id,
                    "resetsAt": status.resets_at_ms,
                    "resetSource": status.source,
                    "detection": reset.as_ref().map(|(how, _, _)| *how),
                }),
            ));
        }
        out
    }

    /// Current account status by id (`removed` for tombstones / unknown ids).
    fn status_of(&self, id: &str, now: i64) -> &'static str {
        match self.registry.get(id) {
            Some(i) if i.state != InstanceState::Removed => self.account_status(i, now),
            _ => "removed",
        }
    }

    fn account_update(&self, id: &str, now: i64) -> Option<ProviderEvent> {
        self.registry
            .get(id)
            .filter(|i| i.state != InstanceState::Removed)
            .map(|i| self.account_event(ev::QUOTA_UPDATED, i, now, json!({})))
    }

    /// A threshold can favor another company or a paid key. A company's subscription accounts
    /// are compared together, in ranking order, at the company's earliest place: its first
    /// runnable candidate, or `running` (the account the turn runs on, which is not a
    /// candidate) when that ranks earlier. An account past its threshold ranks behind every
    /// same-company account under it, and only after those does the ranking fall to another
    /// company. An account near its limit takes no work while a sibling has room.
    ///
    /// A threshold never trades a model for a weaker one ([`Standing`], by position in
    /// `standing`): an eligible candidate is passed over when an account that can still run,
    /// ranked before it (or `staying`, where the turn already runs), stands higher. The turn
    /// then stays on that account until it really runs out.
    fn preferred<'a>(
        &self,
        candidates: impl Iterator<Item = &'a CandidateDecision>,
        standing: &[Standing],
        staying: Option<Standing>,
        running: Option<(usize, &ProviderInstance)>,
    ) -> Option<&'a CandidateDecision> {
        let runnable: Vec<(&CandidateDecision, &ProviderInstance)> = candidates
            .filter(|d| d.hard_eligible())
            .map(|d| self.registry.get(&d.instance_id).map(|inst| (d, inst)))
            .collect::<Option<_>>()?;
        let subscription = |inst: &ProviderInstance| inst.billing == Billing::Subscription;
        // Each company's subscription candidates, in ranking order.
        let mut companies: BTreeMap<_, Vec<&CandidateDecision>> = BTreeMap::new();
        for (d, inst) in runnable.iter().filter(|(_, inst)| subscription(inst)) {
            companies.entry(inst.driver.vendor()).or_default().push(d);
        }
        // The visiting order: each company's accounts all come in at its earliest place,
        // counting the running account's place. One past its threshold is not eligible, so it
        // only keeps the tier floor for the rest.
        let running = running.filter(|(_, inst)| subscription(inst));
        let mut order: Vec<&CandidateDecision> = Vec::new();
        let mut place = |order: &mut Vec<&'a CandidateDecision>, vendor| {
            if let Some(group) = companies.remove(&vendor) {
                order.extend(group);
            }
        };
        for (d, inst) in &runnable {
            if let Some((_, r)) = running.filter(|(at, _)| *at < d.position) {
                place(&mut order, r.driver.vendor());
            }
            if subscription(inst) {
                place(&mut order, inst.driver.vendor());
            } else {
                order.push(d);
            }
        }
        let mut floor = staying;
        for candidate in order {
            let stands = standing[candidate.position];
            if candidate.eligible && floor.is_none_or(|f| stands <= f) {
                return Some(candidate);
            }
            floor = Some(floor.map_or(stands, |f| f.min(stands)));
        }
        None
    }

    /// The chain a turn routes by, as saved (defaults not filled in, nothing reordered).
    fn saved_turn_chain<'a>(
        &'a self,
        request: &RoutingRequest,
        fallback: Option<&'a ProviderChain>,
        strict: bool,
    ) -> Option<&'a ProviderChain> {
        // A strict pin's one-entry chain is the whole chain: no role's chain replaces it.
        if strict {
            fallback
        } else {
            self.chains.resolve(request).or(fallback)
        }
    }

    /// Resolves the effective chain and applies the reviewer-independence order identically for
    /// both routing episodes and the restriction gate. A review never fails for want of a
    /// second provider: see [`crate::roles::reviewer_order`].
    fn resolve_turn_chain(
        &self,
        request: &RoutingRequest,
        fallback: Option<&ProviderChain>,
        review_authors: &[String],
        review_author_models: &[String],
        strict: bool,
    ) -> Result<ProviderChain, HubError> {
        self.resolve_turn_chain_standing(
            request,
            fallback,
            review_authors,
            review_author_models,
            strict,
        )
        .map(|(chain, _)| chain)
    }

    /// [`Self::resolve_turn_chain`], with where each entry stands ([`Standing`]) by position.
    /// An entry is named when the saved ranking names its exact model.
    fn resolve_turn_chain_standing(
        &self,
        request: &RoutingRequest,
        fallback: Option<&ProviderChain>,
        review_authors: &[String],
        review_author_models: &[String],
        strict: bool,
    ) -> Result<(ProviderChain, Vec<Standing>), HubError> {
        let mut chain = self
            .saved_turn_chain(request, fallback, strict)
            .cloned()
            .ok_or_else(no_ready_provider)?;
        let named = named_entries(&chain);
        for entry in &mut chain.entries {
            if entry.model.is_empty() {
                if let Some(model) = self
                    .registry
                    .get(&entry.instance_id)
                    .and_then(|i| i.default_model.as_ref())
                {
                    entry.model.clone_from(model);
                }
            }
        }
        let is_named = |e: &ChainEntry| names(&named, e);
        let entries = std::mem::take(&mut chain.entries);
        chain.entries = if review_authors.is_empty() {
            crate::roles::fallback_order(&self.registry, entries, is_named)
        } else {
            let authors = crate::roles::Authors::resolve(
                &self.registry,
                review_authors,
                review_author_models,
            );
            let rules = chain.policy.role_models.clone();
            crate::roles::reviewer_order(
                &self.registry,
                entries,
                &authors,
                is_named,
                |account, model| rules.as_ref().is_none_or(|r| r.permits(account, model)),
            )
        };
        let standing = chain
            .entries
            .iter()
            .map(|e| crate::roles::entry_standing(&self.registry, e, names(&named, e)))
            .collect();
        Ok((chain, standing))
    }

    /// How independent the reviewer on `account` is from the turn's authors, each side judged
    /// on its reported model where it has one and its resolved model otherwise (`None` for
    /// other turns).
    fn review_check(
        &self,
        account: &ProviderInstance,
        resolved: &str,
        reported: Option<&str>,
        spec: &TurnSpec,
        weak: bool,
    ) -> Option<crate::roles::IndependenceCheck> {
        if spec.review_authors.is_empty() {
            return None;
        }
        let check = crate::roles::check_independence(
            &self.registry,
            account,
            resolved,
            reported,
            &spec.review_authors,
            &spec.review_author_models,
            &spec.review_author_reported_models,
        );
        // A weak reviewer is weak whatever its company: independence is never bought with a
        // weak model, so this comes before the company comparison.
        Some(if weak {
            crate::roles::IndependenceCheck {
                independence: crate::roles::ReviewerIndependence::WeakFallback,
                ..check
            }
        } else {
            check
        })
    }

    /// For a review: whether the selected reviewer runs a model Tamma suggests
    /// ([`crate::suggestions::listed_model`]); `false` means no suggested model could review
    /// and the run says so. `None` for other turns.
    fn reviewer_model_listed(
        &self,
        selection: &Selection,
        review_authors: &[String],
    ) -> Option<bool> {
        if review_authors.is_empty() {
            return None;
        }
        let account = self.registry.get(&selection.instance_id)?;
        Some(crate::suggestions::listed_model(account, &selection.model))
    }

    /// Account preference (fold keys, best first) for a stage the user gave no order: the
    /// Chat (Tamma) account for the project first, then the order the user saved for other
    /// roles. Never the account id order.
    fn default_preference(&self, request: &RoutingRequest) -> Vec<String> {
        let chat = RoutingRequest {
            project: request.project.clone(),
            role: Some("orchestrator".into()),
            ..RoutingRequest::default()
        };
        let mut out: Vec<String> = Vec::new();
        // The project's own Tamma chain outranks the global one (`resolve` picks the most
        // specific match). Other projects' chains never leak into this project's order.
        let chat_chain = self.chains.resolve(&chat);
        let this_project = |c: &&ProviderChain| {
            c.scope
                .project
                .as_ref()
                .is_none_or(|p| request.project.as_ref() == Some(p))
        };
        let all = || self.chains.chains.values().filter(this_project);
        let saved = all().filter(|c| c.id.starts_with("desktop-")).chain(all());
        for chain in chat_chain.into_iter().chain(saved) {
            for entry in &chain.entries {
                let key = entry.instance_id.to_ascii_lowercase();
                if !out.contains(&key) {
                    out.push(key);
                }
            }
        }
        out
    }

    /// Runs one selection episode and updates the workflow route (pure w.r.t. drivers).
    fn episode(&mut self, now: i64, inp: &EpisodeInput<'_>) -> Result<Episode, HubError> {
        let (mut chain, mut standing) = self.resolve_turn_chain_standing(
            inp.request,
            inp.fallback,
            inp.review_authors,
            inp.review_author_models,
            inp.strict,
        )?;
        // A pinned turn runs on its model first; the configured order follows it as fallback.
        let manual = match inp.pin {
            Some((target, model)) => {
                if !chain
                    .entries
                    .iter()
                    .any(|e| e.instance_id.eq_ignore_ascii_case(target) && e.model == model)
                {
                    chain.entries.insert(
                        0,
                        ChainEntry {
                            instance_id: target.to_owned(),
                            model: model.to_owned(),
                            tier: None,
                            allow_roles: Vec::new(),
                            deny_roles: Vec::new(),
                        },
                    );
                    standing.insert(0, Standing::Known);
                }
                Some((target, Some(model)))
            }
            None => inp.manual,
        };
        // An entry the person picked for this turn is their choice, whatever it is.
        if let Some((target, model)) = manual {
            for (s, e) in standing.iter_mut().zip(&chain.entries) {
                if e.instance_id.eq_ignore_ascii_case(target) && model.is_none_or(|m| e.model == m)
                {
                    *s = Standing::Known;
                }
            }
        }
        let revision = self.chains.revision;
        let prev = self.routes.get(inp.workflow_id).cloned();
        let picked = prev.as_ref().is_some_and(|r| r.picked) && inp.manual.is_none();
        let was_suspended = prev.as_ref().is_some_and(|r| r.suspended.is_some());
        // A different role or subject starts its own selection in the configured order.
        let mut current = prev
            .as_ref()
            .filter(|r| {
                r.request.role == inp.request.role
                    && r.chain_id == chain.id
                    && r.review_authors == inp.review_authors
            })
            .and_then(|r| r.current.clone());
        if let Some(c) = &mut current {
            match chain.entries.iter().position(|e| {
                e.instance_id.eq_ignore_ascii_case(&c.instance_id) && e.model == c.model
            }) {
                Some(p) => c.position = p,
                None => current = None,
            }
        }
        // An entry chosen for one turn only does not carry over: start from the ranking.
        if prev.as_ref().is_some_and(|r| r.one_turn) && inp.manual.is_none() {
            current = None;
        }
        let via_failover = current.is_some() && prev.as_ref().is_some_and(|r| r.via_failover);
        // Where the work stood before this turn: a question about a weaker model keeps it there.
        let stood = current.clone();

        // The person's own choices: models the saved ranking names, and this turn's pick or pin.
        let mut chosen: Vec<(String, Option<String>)> = self
            .saved_turn_chain(inp.request, inp.fallback, inp.strict)
            .map(named_entries)
            .unwrap_or_default()
            .into_iter()
            .map(|(id, model)| (id, Some(model)))
            .collect();
        if let Some((target, model)) = manual {
            chosen.push((target.to_ascii_lowercase(), model.map(str::to_owned)));
        }
        let oracle = StateOracle {
            st: &*self,
            now,
            workflow_id: inp.workflow_id,
            project_id: inp.project_id,
            input_tokens: inp.input_tokens,
            max_output_tokens: inp.max_output_tokens,
            excluded: inp.budget_excluded,
            unenforcing: inp.unenforcing,
            chosen,
        };
        // A strict pin is not filtered by any role's policy: the pinned entry is the turn.
        let unscoped;
        let eval_request = if inp.strict {
            unscoped = RoutingRequest {
                role: None,
                task_type: None,
                ..inp.request.clone()
            };
            &unscoped
        } else {
            inp.request
        };
        let plain = evaluate(&self.chains, &chain, eval_request, &oracle, None);
        let policy = &chain.policy;
        let auto = matches!(
            policy.mode,
            SwitchMode::AutoWithinTier | SwitchMode::AutoAnyInChain
        );
        let mut decisions = plain.clone();

        // A turn that starts at a given ranked entry, when that entry can run now. Otherwise
        // ordinary selection: the ranking decides and falls back down the list.
        let start = manual
            .is_none()
            .then_some(inp.start_at)
            .flatten()
            .and_then(|s| {
                chain
                    .entries
                    .iter()
                    .position(|e| {
                        e.instance_id.eq_ignore_ascii_case(&s.instance_id)
                            && (s.model.is_empty() || e.model == s.model)
                    })
                    .filter(|&p| plain[p].hard_eligible())
            });
        let started_here = start.is_some();

        let mut outcome = if let Some(pos) = start {
            let d = &plain[pos];
            match current {
                Some(c) if c.position == pos => Outcome::Kept {
                    selection: c,
                    resumed: was_suspended,
                },
                from => Outcome::Switched(SwitchInfo {
                    from,
                    to: Some(sel_of(d)),
                    reason: Some(SwitchReason::Manual),
                }),
            }
        } else if let Some((target, model)) = manual {
            let pos = chain
                .entries
                .iter()
                .position(|e| {
                    e.instance_id.eq_ignore_ascii_case(target) && model.is_none_or(|m| e.model == m)
                })
                .ok_or_else(|| {
                    HubError::invalid(format!(
                        "`{target}` is not an entry of chain `{}`",
                        chain.id
                    ))
                })?;
            let d = &plain[pos];
            if !d.hard_eligible() {
                return Err(HubError::conflict(format!(
                    "manual switch target `{target}` cannot run now"
                ))
                .with_data(json!({"exclusions": d.exclusions})));
            }
            match current {
                Some(c) if c.position == pos => Outcome::Kept {
                    selection: c,
                    resumed: was_suspended,
                },
                from => Outcome::Switched(SwitchInfo {
                    from,
                    to: Some(sel_of(d)),
                    reason: Some(SwitchReason::Manual),
                }),
            }
        } else if let Some(cur) = current.clone() {
            let curd = plain[cur.position].clone();
            let sw = match self.registry.get(&cur.instance_id) {
                Some(fi) => evaluate(
                    &self.chains,
                    &chain,
                    inp.request,
                    &oracle,
                    Some(&SwitchContext {
                        from: fi,
                        from_tier: cur.tier.clone(),
                        // An account that cannot serve its model, was excluded for this turn, or
                        // was refused by its own tool (billing, sign-in) is out the same way a
                        // used-up one is: its siblings may take over.
                        exhausted: curd.exclusions.iter().any(|e| {
                            matches!(
                                e,
                                Exclusion::QuotaExhausted { .. }
                                    | Exclusion::ModelUnavailable { .. }
                                    | Exclusion::CannotRun { .. }
                                    | Exclusion::AuthRequired
                            )
                        }) || inp
                            .budget_excluded
                            .contains(&cur.instance_id.to_ascii_lowercase())
                            || inp
                                .budget_excluded
                                .contains(&entry_key_of(&cur.instance_id, &cur.model)),
                        // A running account past its threshold yields to a sibling under
                        // its own, the same as on a first turn.
                        past_threshold: curd
                            .exclusions
                            .iter()
                            .any(|e| matches!(e, Exclusion::OverThreshold { .. })),
                        // An account too small for the prompt cannot run this turn: its
                        // remaining quota does not keep a sibling that holds it out (#589).
                        // Unless another of its own ranked models holds the prompt and may
                        // take the turn: then the work stays on this account.
                        too_small: curd
                            .exclusions
                            .iter()
                            .any(|e| matches!(e, Exclusion::ContextTooSmall { .. }))
                            && !plain.iter().any(|d| {
                                d.position != cur.position
                                    && d.instance_id.eq_ignore_ascii_case(&cur.instance_id)
                                    && d.eligible
                                    && (policy.mode != SwitchMode::AutoWithinTier
                                        || d.tier == cur.tier)
                            }),
                    }),
                ),
                None => plain.clone(),
            };
            decisions = sw.clone();
            if curd.hard_eligible() {
                let here = Some(standing[cur.position]);
                // Where the turn runs: its company's accounts are compared at its place.
                let running = self
                    .registry
                    .get(&cur.instance_id)
                    .map(|inst| (cur.position, inst));
                let back = (via_failover && policy.auto_return_on_recovery)
                    .then(|| self.preferred(sw.iter().take(cur.position), &standing, here, None))
                    .flatten();
                if let Some(b) = back {
                    Outcome::Switched(SwitchInfo {
                        from: Some(cur),
                        to: Some(sel_of(b)),
                        reason: Some(SwitchReason::Recovered),
                    })
                } else if !curd.eligible && auto {
                    match self.preferred(
                        sw.iter().filter(|d| d.position != cur.position),
                        &standing,
                        here,
                        running,
                    ) {
                        Some(t) => Outcome::Switched(SwitchInfo {
                            from: Some(cur),
                            to: Some(sel_of(t)),
                            reason: Some(SwitchReason::Preemptive),
                        }),
                        None => Outcome::Kept {
                            selection: cur,
                            resumed: was_suspended,
                        },
                    }
                } else {
                    Outcome::Kept {
                        selection: cur,
                        resumed: was_suspended,
                    }
                }
            } else {
                let reason = reason_from(&curd.exclusions);
                let from = self.registry.get(&cur.instance_id);
                let sibling = |d: &CandidateDecision| {
                    from.zip(self.registry.get(&d.instance_id))
                        .is_some_and(|(a, b)| sibling_subscriptions(a, b))
                };
                // Advance through this company's accounts before revisiting a recovered one.
                let advance = reason == SwitchReason::Exhausted
                    && sw[cur.position + 1..]
                        .iter()
                        .any(|d| d.eligible && sibling(d));
                let candidate = self
                    .preferred(
                        sw.iter().filter(|d| {
                            d.position != cur.position
                                && !(advance && d.position < cur.position && sibling(d))
                        }),
                        &standing,
                        None,
                        from.map(|inst| (cur.position, inst)),
                    )
                    .or_else(|| {
                        sw.iter()
                            .find(|d| d.position != cur.position && d.hard_eligible())
                    })
                    .map(sel_of);
                match (policy.mode, candidate) {
                    (SwitchMode::PinNeverSwitch, _) => Outcome::Suspended {
                        // Pinned: only the pinned account can end this wait.
                        suspension: {
                            let mut held =
                                suspension("pinned_never_switch", &chain.id, &sw, None, now);
                            held.waiting_on.retain(|id| id == &cur.instance_id);
                            held
                        },
                        newly: !was_suspended,
                        blocked: Some(cur),
                    },
                    (SwitchMode::AskBeforeSwitch, c) => Outcome::Suspended {
                        suspension: suspension("approval_required", &chain.id, &sw, c, now),
                        newly: !was_suspended,
                        blocked: Some(cur),
                    },
                    // Tamma's chat never leaves a used-up account on its own: it offers the
                    // account ordinary routing would move to, and the person decides.
                    (_, Some(t)) if inp.offer_switch && reason == SwitchReason::Exhausted => {
                        Outcome::Suspended {
                            suspension: suspension(SWITCH_OFFERED, &chain.id, &sw, Some(t), now),
                            newly: !was_suspended,
                            blocked: Some(cur),
                        }
                    }
                    (_, Some(t)) => Outcome::Switched(SwitchInfo {
                        from: Some(cur),
                        to: Some(t),
                        reason: Some(reason),
                    }),
                    (_, None) => Outcome::Suspended {
                        suspension: suspension(
                            "all_candidates_unavailable",
                            &chain.id,
                            &sw,
                            None,
                            now,
                        ),
                        newly: !was_suspended,
                        blocked: Some(cur),
                    },
                }
            }
        } else {
            match self
                .preferred(plain.iter(), &standing, None, None)
                .or_else(|| plain.iter().find(|d| d.hard_eligible()))
            {
                // Tamma's chat on its first turn, with a used-up account ranked ahead: the same
                // offer as when it was already on that account; the person decides.
                Some(d)
                    if inp.offer_switch
                        && plain[..d.position]
                            .iter()
                            .any(|x| quota_exclusion(x).is_some()) =>
                {
                    let out = plain[..d.position]
                        .iter()
                        .find(|x| quota_exclusion(x).is_some())
                        .map(sel_of);
                    Outcome::Suspended {
                        suspension: suspension(
                            SWITCH_OFFERED,
                            &chain.id,
                            &plain,
                            Some(sel_of(d)),
                            now,
                        ),
                        newly: !was_suspended,
                        blocked: out,
                    }
                }
                Some(d) => Outcome::Switched(SwitchInfo {
                    from: None,
                    to: Some(sel_of(d)),
                    reason: None,
                }),
                None => Outcome::Suspended {
                    suspension: suspension(
                        "all_candidates_unavailable",
                        &chain.id,
                        &plain,
                        None,
                        now,
                    ),
                    newly: !was_suspended,
                    blocked: None,
                },
            }
        };

        // Only a weak model is left (or reached by plain order): Tamma says so and asks the
        // person instead of letting it run. Planning and coding never run on one the person
        // did not rank by name; other work asks only when something stronger was ranked.
        let weak = |sel: &Selection| standing[sel.position] == Standing::Weak;
        let ranked_stronger = standing.iter().any(|s| *s < Standing::Weak);
        let same = |a: &Selection, b: &Selection| {
            a.instance_id.eq_ignore_ascii_case(&b.instance_id) && a.model == b.model
        };
        let accepted_before = prev
            .as_ref()
            .filter(|r| r.accepted)
            .and_then(|r| r.current.clone());
        let accepted_by_person = |sel: &Selection| {
            inp.accepted.is_some_and(|a| same(a, sel))
                || accepted_before.as_ref().is_some_and(|a| same(a, sel))
        };
        let chosen_by_person =
            |sel: &Selection| manual.is_some() || started_here || accepted_by_person(sel);
        let landed = match &outcome {
            Outcome::Kept { selection, .. } => Some(selection.clone()),
            Outcome::Switched(s) => s.to.clone(),
            Outcome::Suspended { .. } => None,
        };
        if let Some(sel) = landed.filter(|sel| {
            weak(sel)
                && !chosen_by_person(sel)
                && (plans_or_codes(inp.request.role.as_deref()) || ranked_stronger)
        }) {
            outcome = Outcome::Suspended {
                suspension: suspension(WEAKER_MODEL_ONLY, &chain.id, &decisions, Some(sel), now),
                newly: !was_suspended,
                blocked: stood.filter(|s| !weak(s)),
            };
        }
        let on_accepted = match &outcome {
            Outcome::Kept { selection, .. } => accepted_by_person(selection),
            Outcome::Switched(s) => s.to.as_ref().is_some_and(accepted_by_person),
            Outcome::Suspended { .. } => false,
        };

        if let Outcome::Suspended {
            suspension: offer,
            blocked,
            ..
        } = &mut outcome
        {
            if offer.reason == SWITCH_OFFERED {
                offer.max_output_tokens = inp.max_output_tokens;
                let same = prev
                    .as_ref()
                    .filter(|r| r.current.as_ref() == blocked.as_ref())
                    .and_then(|r| r.suspended.as_ref())
                    .filter(|p| p.reason == SWITCH_OFFERED && p.proposed == offer.proposed)
                    .and_then(|p| p.offer_id.clone());
                offer.offer_id = Some(same.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()));
            }
        }

        // A turn pinned from the message box is a one-off: it never becomes the conversation's
        // route, so the next unpinned turn re-resolves the configured order (and the pick
        // cannot leak to another sender on the same route).
        let ran_before = self.last_ran.get(&chain.id).cloned();
        // Only a turn (it always carries a prompt estimate) records where the work went; an
        // idle-route sweep or an accepted switch does not.
        if let Some(sel) = match &outcome {
            Outcome::Kept { selection, .. } => Some(selection),
            Outcome::Switched(s) => s.to.as_ref(),
            Outcome::Suspended { .. } => None,
        }
        .filter(|_| inp.input_tokens > 0)
        {
            self.last_ran.insert(chain.id.clone(), sel.clone());
        }
        if inp.pin.is_some() {
            return Ok(Episode {
                workflow_id: inp.workflow_id.to_owned(),
                role: inp.request.role.clone(),
                task: inp.task.to_owned(),
                chain_id: chain.id,
                chain_revision: revision,
                decisions,
                outcome,
                ran_before,
                standing,
            });
        }
        let route = self
            .routes
            .entry(inp.workflow_id.to_owned())
            .or_insert_with(|| WorkflowRoute {
                review_authors: Vec::new(),
                review_author_models: Vec::new(),
                one_turn: false,
                picked: false,
                accepted: false,
                workflow_id: inp.workflow_id.to_owned(),
                request: inp.request.clone(),
                task: String::new(),
                project_id: None,
                chain_id: chain.id.clone(),
                chain_revision: revision,
                current: None,
                via_failover: false,
                manual_model: false,
                suspended: None,
                stage_id: None,
            });
        // An explicit model (a manual switch or a pin) is kept: model sizing leaves it alone.
        if let Some((_, model)) = manual {
            route.manual_model = model.is_some();
        } else if route.request != *inp.request || matches!(outcome, Outcome::Switched(_)) {
            route.manual_model = false;
        }
        route.review_authors = inp.review_authors.to_vec();
        route.review_author_models = inp.review_author_models.to_vec();
        // A person's pick is never pinned: it does the next turn, then the ranking decides.
        route.one_turn = started_here || picked;
        route.picked = inp.manual.is_some();
        route.accepted = on_accepted;
        route.request = inp.request.clone();
        route.task = inp.task.to_owned();
        route.project_id = inp.project_id.map(str::to_owned);
        route.chain_id = chain.id.clone();
        route.chain_revision = revision;
        match &outcome {
            Outcome::Kept { selection, .. } => {
                route.current = Some(selection.clone());
                route.suspended = None;
            }
            Outcome::Switched(s) => {
                route.current = s.to.clone();
                let pos = s.to.as_ref().map_or(0, |t| t.position);
                route.via_failover = match s.reason {
                    Some(
                        SwitchReason::Exhausted | SwitchReason::Preemptive | SwitchReason::Error,
                    ) => true,
                    Some(SwitchReason::Manual) => false,
                    Some(SwitchReason::Recovered) | None => pos > 0,
                };
                route.suspended = None;
            }
            Outcome::Suspended {
                suspension,
                blocked,
                ..
            } => {
                route.suspended = Some(suspension.clone());
                if blocked.is_some() {
                    route.current = blocked.clone();
                }
            }
        }
        Ok(Episode {
            workflow_id: inp.workflow_id.to_owned(),
            role: inp.request.role.clone(),
            task: inp.task.to_owned(),
            chain_id: chain.id,
            chain_revision: revision,
            decisions,
            outcome,
            ran_before,
            standing,
        })
    }

    /// What Tamma's chat shows when an account is out of usage: the product, the window, the
    /// reset time and the sentence, and the account it may switch to. Account ids only.
    fn quota_notice(
        &self,
        workflow_id: &str,
        account: &str,
        window: Option<String>,
        resets_at_ms: Option<i64>,
        switch_to: Option<(&Selection, &str)>,
        now: i64,
    ) -> Value {
        let inst = self.registry.get(account);
        let provider = inst.map(|i| i.driver.product_name()).unwrap_or_default();
        let block = inst
            .and_then(|i| self.usage.get(&i.instance_id.fold_key()))
            .and_then(|u| u.hard_block.as_ref());
        let window = window.or_else(|| block.and_then(|b| b.window_id.clone()));
        let kind = block.and_then(|b| b.kind);
        let resets_at_ms = resets_at_ms
            .or_else(|| block.and_then(|b| b.resets_at_ms))
            .filter(|r| *r > now);
        json!({
            "workflow_id": workflow_id,
            "account_id": account,
            "provider": provider,
            "window": window,
            "window_word": crate::limits::usage_window_word(window.as_deref(), kind),
            "resets_at_ms": resets_at_ms,
            "message": crate::limits::out_of_usage_sentence(&provider, window.as_deref(), kind, resets_at_ms, now),
            "switch_to": switch_to.map(|(t, offer_id)| json!({"instance_id": t.instance_id, "model": t.model, "position": t.position, "offer_id": offer_id})),
        })
    }

    /// Every account a turn could have run on and why it can't now, in ranking order, one
    /// entry per account: `{account_id, provider, name, state, code?, resets_at_ms?}`.
    /// `provider` is the product ("Claude"), so the chat can list accounts per provider;
    /// `state` is `out`, `cannot_run` (with `code`, e.g. `billing_past_due`), `sign_in`,
    /// `unreachable`, `model_unavailable`, `budget`, `off`, `near` or `unavailable`
    /// ([`tell_own_settings`] adds `detail`). Empty when
    /// the turn stopped for a question to the person (an offer, a weaker model, a prompt too
    /// big), which says so itself.
    fn unavailable_accounts(&self, e: &Episode, now: i64) -> Vec<Value> {
        let Outcome::Suspended { suspension, .. } = &e.outcome else {
            return Vec::new();
        };
        if matches!(
            suspension.reason.as_str(),
            SWITCH_OFFERED | WEAKER_MODEL_ONLY | CONTEXT_TOO_SMALL | "approval_required"
        ) {
            return Vec::new();
        }
        // (rank, state, code, until): the lower the rank, the more it says about the account.
        type Why = (u8, &'static str, Option<String>, Option<i64>);
        let why = |d: &CandidateDecision| -> Option<Why> {
            d.exclusions
                .iter()
                .map(|x| match x {
                    Exclusion::CannotRun { code } => (0, "cannot_run", Some(code.clone()), None),
                    Exclusion::AuthRequired | Exclusion::SignOutPending => {
                        (1, "sign_in", None, None)
                    }
                    Exclusion::QuotaExhausted { resets_at_ms, .. } => {
                        (2, "out", None, *resets_at_ms)
                    }
                    Exclusion::CircuitOpen { until_ms } => {
                        (3, "unreachable", None, Some(*until_ms))
                    }
                    Exclusion::ModelUnavailable { until_ms } => {
                        (4, "model_unavailable", None, Some(*until_ms))
                    }
                    Exclusion::BudgetDenied { .. } => (5, "budget", None, None),
                    Exclusion::Disabled => (6, "off", None, None),
                    Exclusion::OverThreshold { .. } => (8, "near", None, None),
                    _ => (7, "unavailable", None, None),
                })
                .min_by_key(|w| w.0)
        };
        let mut out: Vec<(String, Why)> = Vec::new();
        for d in &suspension.decisions {
            let Some(w) = why(d) else { continue };
            let key = d.instance_id.to_ascii_lowercase();
            match out.iter_mut().find(|(k, _)| *k == key) {
                Some((_, kept)) if w.0 < kept.0 => *kept = w,
                Some(_) => {}
                None => out.push((key, w)),
            }
        }
        out.into_iter()
            .filter_map(|(key, (_, state, code, until))| {
                let inst = self.registry.get(&key)?;
                // A used-up account's reset: the one its exclusion gave, else its block's.
                let block = self
                    .usage
                    .get(&inst.instance_id.fold_key())
                    .and_then(|u| u.hard_block.as_ref())
                    .and_then(|b| b.resets_at_ms);
                let until = until
                    .or(if state == "out" { block } else { None })
                    .filter(|t| *t > now);
                Some(json!({
                    "account_id": inst.instance_id,
                    "provider": inst.driver.product_name(),
                    "name": named_account(inst).display_name(),
                    "state": state,
                    "code": code,
                    "resets_at_ms": until,
                }))
            })
            .collect()
    }

    /// [`Self::quota_notice`] for a turn that stopped because its account (or every account)
    /// is out of usage; `None` when it stopped for another reason.
    fn episode_quota_notice(&self, e: &Episode, now: i64) -> Option<Value> {
        let Outcome::Suspended {
            suspension,
            blocked,
            ..
        } = &e.outcome
        else {
            return None;
        };
        let out = blocked
            .as_ref()
            .and_then(|b| {
                suspension
                    .decisions
                    .iter()
                    .find(|d| d.position == b.position)
            })
            .filter(|d| quota_exclusion(d).is_some())
            .or_else(|| {
                suspension
                    .decisions
                    .iter()
                    .find(|d| quota_exclusion(d).is_some())
            })?;
        let (window, resets_at) = quota_exclusion(out)?;
        let offer = (suspension.reason == SWITCH_OFFERED)
            .then(|| {
                suspension
                    .proposed
                    .as_ref()
                    .zip(suspension.offer_id.as_deref())
            })
            .flatten();
        Some(self.quota_notice(
            &e.workflow_id,
            &out.instance_id,
            window,
            resets_at,
            offer,
            now,
        ))
    }

    /// Events for an episode (`announce_recovery` turns a switch-back into the projected
    /// `PROVIDER.QUOTA.RECOVERED` with `switchedFrom`).
    /// The account a first selection that landed on `to` moved work away from: of the
    /// accounts ranked ahead that were passed over for their limits, the one this ranking's
    /// previous turn went to ([`Episode::ran_before`]), else one only nearly used up (the
    /// threshold moved the work; a used-up account was not taking it), else the first.
    fn work_left<'e>(e: &'e Episode, to: &Selection) -> Option<&'e CandidateDecision> {
        let passed: Vec<&CandidateDecision> = e
            .decisions
            .iter()
            .filter(|d| d.position < to.position && !d.eligible && limits_exclusion(d))
            .collect();
        let ran_last = |d: &&CandidateDecision| {
            e.ran_before.as_ref().is_some_and(|c| {
                c.instance_id.eq_ignore_ascii_case(&d.instance_id) && c.model == d.model
            })
        };
        passed
            .iter()
            .copied()
            .find(ran_last)
            .or_else(|| {
                passed
                    .iter()
                    .copied()
                    .find(|d| quota_exclusion(d).is_none())
            })
            .or(passed.first().copied())
    }

    fn episode_events(&self, e: &Episode, now: i64, announce_recovery: bool) -> Vec<ProviderEvent> {
        let mut out = Vec::new();
        let wf = e.workflow_id.as_str();
        let audit = json!({
            "workflowId": wf,
            "task": e.task,
            "chainId": e.chain_id,
            "chainRevision": e.chain_revision,
            "decisions": e.decisions,
        });
        match &e.outcome {
            Outcome::Kept { selection, resumed } => {
                if *resumed {
                    out.push(
                        ProviderEvent::new(
                            ev::ROUTING_SELECTED,
                            json!({"workflowId": wf, "instanceId": selection.instance_id, "model": selection.model, "resumed": true, "chainId": e.chain_id, "chainRevision": e.chain_revision}),
                        )
                        .tag(ev::TAG_WORKFLOW, wf)
                        .tag(ev::TAG_INSTANCE, &selection.instance_id),
                    );
                    out.extend(self.account_update(&selection.instance_id, now));
                }
            }
            Outcome::Switched(s) => {
                let Some(to) = &s.to else { return out };
                match (&s.from, s.reason) {
                    (None, _) => {
                        out.push(
                            ProviderEvent::new(
                                ev::ROUTING_SELECTED,
                                json!({
                                    "workflowId": wf, "task": e.task, "instanceId": to.instance_id,
                                    "model": to.model, "tier": to.tier, "position": to.position,
                                    "chainId": e.chain_id, "chainRevision": e.chain_revision,
                                    "decisions": e.decisions,
                                    "skipped": skipped_accounts(&e.decisions),
                                }),
                            )
                            .tag(ev::TAG_WORKFLOW, wf)
                            .tag(ev::TAG_INSTANCE, &to.instance_id),
                        );
                        // Routing passed over an account ranked ahead for its limits (used
                        // up, or nearly): a fallback, from the account the work left.
                        if s.reason.is_none() {
                            if let Some(passed_over) = Self::work_left(e, to) {
                                out.push(fell_back_event(e, passed_over, to, "automatic"));
                            }
                            if let Some(skipped) = e.decisions.iter().find(|d| {
                                d.position < to.position
                                    && !d.eligible
                                    && d.exclusions
                                        .iter()
                                        .any(|x| matches!(x, Exclusion::RestrictionsUnenforced))
                            }) {
                                out.push(restrictions_skipped_event(e, skipped, to));
                            }
                        }
                    }
                    (Some(from), Some(reason)) => {
                        let restrictions_skipped = e
                            .decisions
                            .iter()
                            .find(|d| {
                                d.position == from.position
                                    && !d.eligible
                                    && d.exclusions
                                        .iter()
                                        .any(|x| matches!(x, Exclusion::RestrictionsUnenforced))
                            })
                            .or_else(|| {
                                e.decisions.iter().find(|d| {
                                    d.position < to.position
                                        && !d.eligible
                                        && d.exclusions
                                            .iter()
                                            .any(|x| matches!(x, Exclusion::RestrictionsUnenforced))
                                })
                            });
                        let from_only_restrictions = restrictions_skipped.is_some_and(|d| {
                            d.position == from.position
                                && !d.exclusions.is_empty()
                                && d.exclusions
                                    .iter()
                                    .all(|x| matches!(x, Exclusion::RestrictionsUnenforced))
                        });
                        if let Some(skipped) = restrictions_skipped {
                            out.push(restrictions_skipped_event(e, skipped, to));
                        }
                        if !from_only_restrictions
                            && matches!(
                                reason,
                                SwitchReason::Exhausted
                                    | SwitchReason::Preemptive
                                    | SwitchReason::Error
                            )
                        {
                            let mut t = audit.clone();
                            if let Some(o) = t.as_object_mut() {
                                o.insert("from".into(), json!(from.instance_id));
                                o.insert("to".into(), json!(to.instance_id));
                                o.insert("cause".into(), json!(reason));
                                o.insert("provider_instance_id".into(), json!(from.instance_id));
                                o.insert(
                                    "status".into(),
                                    json!(self.status_of(&from.instance_id, now)),
                                );
                            }
                            out.push(
                                ProviderEvent::new(ev::FAILOVER_TRIGGERED, t)
                                    .tag(ev::TAG_WORKFLOW, wf)
                                    .tag(ev::TAG_INSTANCE, &from.instance_id),
                            );
                        }
                        if reason == SwitchReason::Exhausted {
                            if let Some(d) =
                                e.decisions.iter().find(|d| d.position == from.position)
                            {
                                out.push(fell_back_event(e, d, to, "automatic"));
                            }
                        }
                        match (reason, self.registry.get(&from.instance_id)) {
                            (SwitchReason::Exhausted, Some(fi)) => {
                                let block = self
                                    .usage
                                    .get(&fi.instance_id.fold_key())
                                    .and_then(|u| u.hard_block.clone());
                                out.push(
                                    self.account_event(
                                        ev::QUOTA_EXHAUSTED,
                                        fi,
                                        now,
                                        json!({
                                            "status": "exhausted", "to": to.instance_id, "task": e.task,
                                            "workflowId": wf, "window": block.as_ref().and_then(|b| b.window_id.clone()),
                                            "resetsAt": block.as_ref().and_then(|b| b.resets_at_ms),
                                        }),
                                    )
                                    .tag(ev::TAG_WORKFLOW, wf),
                                );
                            }
                            (SwitchReason::Recovered, _) if announce_recovery => {
                                if let Some(ti) = self.registry.get(&to.instance_id) {
                                    out.push(
                                        self.account_event(
                                            ev::QUOTA_RECOVERED,
                                            ti,
                                            now,
                                            json!({"switchedFrom": from.instance_id, "task": e.task, "workflowId": wf}),
                                        )
                                        .tag(ev::TAG_WORKFLOW, wf),
                                    );
                                }
                            }
                            _ if from_only_restrictions => {}
                            _ => {
                                out.push(
                                    ProviderEvent::new(
                                        ev::FAILOVER_SWITCHED,
                                        json!({
                                            "provider_instance_id": to.instance_id,
                                            "status": self.status_of(&to.instance_id, now),
                                            "from": from.instance_id, "to": to.instance_id,
                                            "reason": reason.wire(), "kind": reason, "task": e.task,
                                            "workflowId": wf, "model": to.model,
                                        }),
                                    )
                                    .tag(ev::TAG_WORKFLOW, wf)
                                    .tag(ev::TAG_INSTANCE, &to.instance_id),
                                );
                            }
                        }
                        if reason == SwitchReason::Recovered {
                            out.push(
                                ProviderEvent::new(
                                    ev::SWITCHBACK_COMPLETED,
                                    json!({"provider_instance_id": to.instance_id, "status": self.status_of(&to.instance_id, now), "workflowId": wf, "from": from.instance_id, "to": to.instance_id, "model": to.model, "task": e.task, "chainId": e.chain_id, "chainRevision": e.chain_revision}),
                                )
                                .tag(ev::TAG_WORKFLOW, wf)
                                .tag(ev::TAG_INSTANCE, &to.instance_id),
                            );
                        }
                        out.extend(self.account_update(&from.instance_id, now));
                    }
                    (Some(_), None) => {}
                }
                out.extend(self.account_update(&to.instance_id, now));
            }
            Outcome::Suspended {
                suspension,
                newly,
                blocked,
            } => {
                if *newly && suspension.reason == SWITCH_OFFERED {
                    if let (Some(b), Some(to)) = (blocked, &suspension.proposed) {
                        let (window, resets_at) = suspension
                            .decisions
                            .iter()
                            .find(|d| d.position == b.position)
                            .and_then(quota_exclusion)
                            .unwrap_or_default();
                        out.push(
                            ProviderEvent::new(
                                ev::QUOTA_SWITCH_OFFERED,
                                json!({
                                    "workflowId": wf, "role": crate::roles::recorded_role(e.role.as_deref()),
                                    "fromAccountId": b.instance_id, "fromModel": b.model,
                                    "toAccountId": to.instance_id, "toModel": to.model,
                                    "toPosition": to.position,
                                    "window": window, "resetsAt": resets_at,
                                }),
                            )
                            .tag(ev::TAG_WORKFLOW, wf)
                            .tag(ev::TAG_INSTANCE, b.instance_id.as_str()),
                        );
                    }
                }
                if *newly {
                    if let Some(b) = blocked {
                        let quota = suspension.decisions.iter().any(|d| {
                            d.position == b.position
                                && d.exclusions
                                    .iter()
                                    .any(|x| matches!(x, Exclusion::QuotaExhausted { .. }))
                        });
                        if let (true, Some(bi)) = (quota, self.registry.get(&b.instance_id)) {
                            out.push(
                                self.account_event(ev::QUOTA_EXHAUSTED, bi, now, json!({"status": "exhausted", "task": e.task, "workflowId": wf}))
                                    .tag(ev::TAG_WORKFLOW, wf),
                            );
                        }
                    }
                    // Pre-admission hard budget vetoes are budget evidence in their own right.
                    for d in &suspension.decisions {
                        for x in &d.exclusions {
                            if let Exclusion::BudgetDenied { detail } = x {
                                out.push(
                                    ProviderEvent::new(
                                        ev::BUDGET_DENIED,
                                        json!({"workflowId": wf, "accountId": d.instance_id, "model": d.model, "stage": "admission", "detail": detail}),
                                    )
                                    .tag(ev::TAG_WORKFLOW, wf)
                                    .tag(ev::TAG_INSTANCE, d.instance_id.clone()),
                                );
                            }
                        }
                    }
                    let mut p = audit;
                    if let Some(o) = p.as_object_mut() {
                        o.insert("reason".into(), json!(suspension.reason));
                        o.insert("detail".into(), json!(suspension.detail));
                        o.insert(
                            "nextEligibleAt".into(),
                            json!(suspension.next_eligible_at_ms),
                        );
                        o.insert("proposed".into(), json!(suspension.proposed));
                    }
                    out.push(
                        ProviderEvent::new(ev::ROUTING_SUSPENDED, p).tag(ev::TAG_WORKFLOW, wf),
                    );
                }
            }
        }
        out
    }
}

/// The handshake nonces of running attempts ([`ProviderHub::note_mcp_handshake`]).
#[derive(Debug, Clone, Default)]
struct HandshakeSlots(Arc<Mutex<BTreeMap<String, Option<usize>>>>);

impl HandshakeSlots {
    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, Option<usize>>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A fresh nonce, registered until the returned slot is dropped.
    fn arm(&self) -> HandshakeSlot {
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        self.lock().insert(nonce.clone(), None);
        HandshakeSlot {
            slots: self.clone(),
            nonce,
        }
    }

    /// Records the first report for an armed nonce; anything else is ignored.
    fn report(&self, nonce: &str, tools: usize) {
        if let Some(slot) = self.lock().get_mut(nonce) {
            if slot.is_none() {
                *slot = Some(tools);
            }
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.lock().len()
    }
}

/// One attempt's armed nonce. Dropping it (the attempt ended, failed or unwound) removes it.
#[derive(Debug)]
struct HandshakeSlot {
    slots: HandshakeSlots,
    nonce: String,
}

impl HandshakeSlot {
    /// How many tools `tamma mcp` listed for the attempt, if it reported; ends the slot.
    fn take(self) -> Option<usize> {
        self.slots.lock().get(&self.nonce).copied().flatten()
    }
}

impl Drop for HandshakeSlot {
    fn drop(&mut self) {
        self.slots.lock().remove(&self.nonce);
    }
}

/// The `max_turns` a turn's driver is given: the turn's own when the driver enforces it.
/// Otherwise the driver runs with no turn limit, and a `max_turns` that was set is logged at WARN
/// with the driver and the value, never dropped silently.
fn forwarded_max_turns(driver: &DriverKind, enforces: bool, max_turns: Option<u16>) -> Option<u16> {
    match max_turns {
        Some(n) if !enforces => {
            tracing::warn!(
                driver = ?driver,
                max_turns = n,
                "this driver cannot enforce max_turns; the turn runs with no turn limit"
            );
            None
        }
        other => other,
    }
}

#[cfg(test)]
mod forwarded_max_turns_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn logged(f: impl FnOnce() -> Option<u16>) -> (Option<u16>, String) {
        #[derive(Clone)]
        struct Sink(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Sink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let logs = Arc::new(Mutex::new(Vec::new()));
        let sink = Sink(logs.clone());
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_ansi(false)
            .with_writer(move || sink.clone())
            .finish();
        let out = tracing::subscriber::with_default(subscriber, f);
        let text = String::from_utf8_lossy(&logs.lock().unwrap()).into_owned();
        (out, text)
    }

    #[test]
    fn an_unenforced_max_turns_is_dropped_with_a_warn_naming_driver_and_value() {
        let (out, logs) = logged(|| forwarded_max_turns(&DriverKind::Codex, false, Some(7)));
        assert_eq!(out, None);
        assert!(
            logs.contains("WARN") && logs.contains("Codex") && logs.contains("max_turns=7"),
            "{logs}"
        );
    }

    #[test]
    fn an_enforced_or_absent_max_turns_passes_through_without_a_warn() {
        let (out, logs) = logged(|| forwarded_max_turns(&DriverKind::ClaudeAgent, true, Some(7)));
        assert_eq!(out, Some(7));
        let (none, more) = logged(|| forwarded_max_turns(&DriverKind::Codex, false, None));
        assert_eq!(none, None);
        assert!(logs.is_empty() && more.is_empty(), "{logs}{more}");
    }
}

#[cfg(test)]
mod handshake_slot_tests {
    use super::HandshakeSlots;

    #[test]
    fn only_an_armed_nonce_is_recorded_once_and_unknown_ones_never_evict_it() {
        let slots = HandshakeSlots::default();
        let slot = slots.arm();
        for i in 0..5_000 {
            slots.report(&format!("bogus-{i}"), 99);
        }
        assert_eq!(slots.len(), 1, "unknown nonces are never added");
        slots.report(&slot.nonce, 14);
        slots.report(&slot.nonce, 0);
        assert_eq!(slot.take(), Some(14), "single use: the first report stands");
        assert_eq!(slots.len(), 0);
        // A slot dropped without being taken (an early return, an unwind) is removed too.
        let dropped = slots.arm();
        let nonce = dropped.nonce.clone();
        drop(dropped);
        slots.report(&nonce, 3);
        assert_eq!(slots.len(), 0);
        // Unreported: none.
        assert_eq!(slots.arm().take(), None);
    }
}

/// The provider coordinator.
pub struct ProviderHub {
    pub decisions: Arc<dyn tamma_decide::DecisionEngine>,
    inner: Mutex<Inner>,
    layout: ProfileLayout,
    state_path: PathBuf,
    factory: Arc<dyn DriverFactory>,
    clock: Arc<dyn Clock>,
    ambient: AmbientEnv,
    sink: EventSink,
    default_mcp_servers: Vec<McpServerSpec>,
    /// Registry tracking spawned provider child PIDs for this daemon instance.
    pub agent_pids: tamma_core::agent_pids::AgentPidRegistry,
    secrets: Option<Arc<tamma_secrets::SecretRegistry>>,
    logins: LoginRegistry,
    /// Random per-install salt for stored sign-in identity hashes (`identity-salt`).
    identity_salt: [u8; 32],
    /// API list prices for per-turn equivalent cost (shipped table + this install's overrides).
    pricing: crate::pricing::Pricing,
    /// Accounts' secret variables (the OS keychain in `tammad`).
    env_secrets: Arc<dyn crate::env_secrets::EnvSecretStore>,
    /// Secret values already read this run, by keychain entry name (each name includes the
    /// generation, so a replaced value is never served from here). Never persisted.
    env_secret_cache: Mutex<BTreeMap<String, String>>,
    /// The handshake nonces of attempts now running ([`crate::mcp_visibility`]), each with how
    /// many tools `tamma mcp` listed once it reported (`None` until then). Only a nonce an
    /// attempt armed is ever in here: an unknown one is ignored, so nothing a caller sends
    /// can evict a running attempt's. Never persisted.
    mcp_handshakes: HandshakeSlots,
    sign_in_keychain: Arc<dyn crate::sign_ins::KeychainItems>,
    /// This daemon runs in a data folder of unattended origin (benchmark kits, CI): nobody is
    /// there to accept an offered switch, so every turn falls back on its own.
    unattended: std::sync::atomic::AtomicBool,
    /// Startup-verified OS command sandbox (macOS Seatbelt when `tammad`'s self-test passed).
    /// `None` on unsupported OSes or when verification failed (strict fail-closed).
    sandbox: std::sync::RwLock<Option<Arc<crate::sandbox::CommandSandbox>>>,
    /// Why `sandbox` is `None` when no host command sandbox is active (`unsupported_os` or
    /// `startup_failed`).
    sandbox_unavailable_reason: std::sync::RwLock<Option<crate::sandbox::NoSandboxReason>>,
    /// Set by [`ProviderHub::close`] once the daemon drains: nothing is written to
    /// `state.json` after it, so a thread still running (a model refresh past the drain's
    /// timeout, a sign-in) can't overwrite what the next daemon on this folder opens and saves.
    closed: std::sync::atomic::AtomicBool,
    /// Model refreshes started in the background after an account change, which
    /// [`ProviderHub::close`] waits for.
    background_refreshes: Mutex<Vec<std::thread::JoinHandle<()>>>,
    /// Mirrors `HubState::local_test_server_off`, read at dispatch without the hub lock.
    local_test_server_off: std::sync::atomic::AtomicBool,
    /// Central pre-start gate evaluated before every AI attempt (first start, retry, failover,
    /// resume, Orchestrator, chat, queue, and workflow turns).
    pre_start_gate: Mutex<Arc<dyn crate::pre_start::PreStartGate>>,
}

impl std::fmt::Debug for ProviderHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderHub")
            .field("providers_dir", &self.layout.root())
            .finish_non_exhaustive()
    }
}

/// A prepared turn dispatch (lock released while the driver runs).
struct Dispatch {
    ctx: DriverContext,
    driver: Arc<dyn crate::driver::ProviderDriver>,
    request: TurnRequest,
    fence: crate::lease::AttemptFence,
    selection: Selection,
    credential_generation: u64,
    /// Project monthly spend-limit state observed BEFORE this attempt reserved its own hold.
    spend_over_limit_before_hold: bool,
    /// Taken from durable state before a Claude resume and used only on verified success.
    prior_watermark: Option<Micros>,
    /// When the driver was handed the turn (for the usage record's duration).
    started_at_ms: i64,
    /// The same moment, for the person-wait clock.
    started: std::time::Instant,
    /// Time the turn waited for a person, read from its execution context as it settles.
    person_wait_ms: u64,
    /// Why routing passed over the accounts ranked ahead of the selected one.
    fallback_reason: Option<String>,
    /// The selected entry stands [`Standing::Weak`]: a review on it records
    /// [`crate::roles::ReviewerIndependence::WeakFallback`].
    weak: bool,
    /// The canonical role this attempt was admitted as: the role of the routing request its
    /// episode resolved the ranking for (each failover attempt is admitted anew). `None` only
    /// for a name that is no role (a turn routed by a custom name such as `decisions`).
    executed_role: Option<crate::roles::CanonicalRole>,
    /// Candidate `(sandbox, run_root, scratch)` for this dispatch when the daemon holds a
    /// verified sandbox and the selected driver supports command wrapping. Verified outside the
    /// hub lock right before dispatch.
    sandbox_candidate: Option<(Arc<crate::sandbox::CommandSandbox>, PathBuf, PathBuf)>,
    /// Reason this attempt runs without Tamma's command sandbox when shell commands are allowed
    /// and `sandbox_candidate` is `None`, paired with whether the driver asks Tamma before running
    /// commands (`Capabilities::asks_before_actions`).
    no_sandbox_reason: Option<(crate::sandbox::NoSandboxReason, bool)>,
    /// The folder of a [`TurnSpec::private_folder`] attempt, removed when the attempt's
    /// dispatch is dropped.
    _own_folder: Option<tamma_core::private_dir::PrivateDirGuard>,
}

impl ProviderHub {
    /// Opens (or initializes) the hub under `config.providers_dir`.
    pub fn open(
        config: HubConfig,
        sink: EventSink,
        agent_pids: tamma_core::agent_pids::AgentPidRegistry,
    ) -> Result<Self, HubError> {
        let layout = ProfileLayout::new(config.providers_dir.clone())?;
        let state_path = config.providers_dir.join("state.json");
        // The file as an older version saved it, kept once before the roles move to the 15
        // canonical roles (see below).
        let mut older_bytes: Option<Vec<u8>> = None;
        let mut state: HubState = match std::fs::read(&state_path) {
            Ok(b) => {
                older_bytes = Some(b.clone());
                let mut saved: Value = serde_json::from_slice(&b)?;
                // Checked before reading the rest: a newer version may have changed its shape.
                if saved["version"]
                    .as_u64()
                    .is_some_and(|v| v > u64::from(STATE_VERSION))
                {
                    return Err(newer_state_error());
                }
                if let Some(chains) = saved
                    .pointer_mut("/chains/chains")
                    .and_then(Value::as_object_mut)
                {
                    for chain in chains.values_mut() {
                        if let Some(policy) = chain.get_mut("policy").and_then(Value::as_object_mut)
                        {
                            policy.remove("allow_same_vendor_rotation");
                        }
                    }
                }
                serde_json::from_value(saved)?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => HubState {
                version: STATE_VERSION,
                ..HubState::default()
            },
            Err(e) => return Err(e.into()),
        };
        let migrated = match state.version {
            1 => {
                // Tombstones become hidden past-account records and their ids are freed.
                let removed = state.registry.take_tombstones();
                let mut events = Vec::new();
                for inst in &removed {
                    state
                        .history
                        .record_removed(inst, inst.removed_at_ms.unwrap_or(inst.created_at_ms));
                    if inst.pending_cleanup {
                        state.pending_purges.insert(inst.instance_id.to_string());
                    }
                    events.extend(state.forget_account(inst));
                }
                state.version = STATE_VERSION;
                events
            }
            STATE_VERSION => {
                state.registry.take_tombstones();
                Vec::new()
            }
            other => {
                tracing::warn!(version = other, "unsupported provider state version");
                return Err(newer_state_error());
            }
        };
        // Holds from before a restart belong to effects whose outcome is unknown.
        state.cost.holds_uncertain_after_restart();
        let accounts: Vec<_> = state.claude_cost_totals.keys().cloned().collect();
        for account in accounts {
            match state.registry.live(&account).cloned() {
                Ok(inst) if inst.driver == DriverKind::ClaudeAgent => {
                    state.prune_claude_watermarks(&inst, None);
                }
                _ => {
                    state.claude_cost_totals.remove(&account);
                }
            }
        }
        let identity_salt = load_identity_salt(&config.providers_dir.join("identity-salt"))?;
        let pricing = crate::pricing::Pricing::load(&config.providers_dir).unwrap_or_else(|e| {
            tracing::warn!(error = %e.message, "ignoring the price override file");
            crate::pricing::Pricing::shipped()
        });
        let local_test_server_off = std::sync::atomic::AtomicBool::new(state.local_test_server_off);
        let hub = ProviderHub {
            decisions: Arc::new(tamma_decide::RulesEngine),
            inner: Mutex::new(Inner {
                probing: Default::default(),
                state,
                attempts: AttemptCoordinator::default(),
                live_controls: BTreeMap::new(),
                lowered_workflows: BTreeMap::new(),
                catalog_locks: BTreeMap::new(),
                observed_cli_auth: BTreeMap::new(),
                seen_signed_in: BTreeMap::new(),
                account_notes: BTreeMap::new(),
            }),
            layout,
            state_path,
            factory: config.factory,
            clock: config.clock,
            ambient: config.ambient,
            sink,
            default_mcp_servers: config.default_mcp_servers,
            agent_pids,
            secrets: config.secrets,
            logins: LoginRegistry::default(),
            identity_salt,
            pricing,
            env_secrets: config.env_secrets,
            env_secret_cache: Mutex::new(BTreeMap::new()),
            mcp_handshakes: HandshakeSlots::default(),
            sign_in_keychain: config.sign_in_keychain,
            unattended: std::sync::atomic::AtomicBool::new(false),
            sandbox: std::sync::RwLock::new(None),
            sandbox_unavailable_reason: std::sync::RwLock::new(None),
            closed: std::sync::atomic::AtomicBool::new(false),
            background_refreshes: Mutex::new(Vec::new()),
            local_test_server_off,
            pre_start_gate: Mutex::new(Arc::new(crate::pre_start::DefaultPreStartGate)),
        };
        {
            let mut inner = hub.lock();
            // Retry cleanup owed by earlier sign-outs.
            let pending: Vec<ProviderInstanceId> = inner
                .state
                .registry
                .list(true)
                .into_iter()
                .filter(|i| i.pending_cleanup)
                .map(|i| i.instance_id.clone())
                .collect();
            for id in pending {
                if hub.layout.purge(&id).is_ok() {
                    if let Some(i) = inner.state.registry.get_mut(id.as_str()) {
                        i.pending_cleanup = false;
                    }
                }
            }
            // ...and by earlier removals.
            hub.retry_purges(&mut inner);
            hub.retry_secret_deletes(&mut inner);
            let mut setup = migrated;
            // Once: rankings saved under older role names move to the canonical roles before
            // anything reads them as roles. The older version cannot read what this writes,
            // so its file is kept first, once, for it to be restored.
            if !inner.state.chains.roles_canonical {
                if let Some(bytes) = &older_bytes {
                    // Kept once: a copy already there is never replaced. Anything else under
                    // its name fails the write, and the hub does not open rather than move the
                    // rankings with no copy kept.
                    let backup = hub.state_path.with_file_name(PRE_CANONICAL_BACKUP);
                    if !backup.is_file() {
                        crate::persist::write_bytes_atomic(&backup, bytes).map_err(|e| {
                            HubError::internal(format!(
                                "could not keep {PRE_CANONICAL_BACKUP} before moving the roles: {}",
                                e.message
                            ))
                        })?;
                    }
                }
            }
            drop(older_bytes);
            crate::roles::migrate_legacy_roles(&mut inner.state.chains);
            setup.extend(Self::set_up_roles(&mut inner.state.chains));
            // Once: what each saved role was already offered, so only accounts in no role yet
            // (and accounts added from now on) are appended to the saved rankings.
            crate::roles::seed_role_offers(&mut inner.state.chains);
            hub.save(&inner)?;
            drop(inner);
            hub.emit(setup);
        }
        Ok(hub)
    }

    /// Once, when this version first opens someone's saved state: ranks the kinds of work
    /// added since their choices were saved ([`crate::roles::inherited_rankings`]), so an
    /// upgrade never stops work, and keeps a notice for the app to show until they save their
    /// roles. Returns the events to emit (metadata only).
    fn set_up_roles(chains: &mut ChainConfig) -> Vec<ProviderEvent> {
        if chains.roles_set_up {
            return Vec::new();
        }
        chains.roles_set_up = true;
        let crate::roles::RolesSetup {
            added,
            unused_project_orders,
        } = crate::roles::inherited_rankings(chains);
        if added.is_empty() && unused_project_orders.is_empty() {
            return Vec::new();
        }
        chains
            .roles_setup_unused_projects
            .clone_from(&unused_project_orders);
        let mut routing: Vec<String> = Vec::new();
        let mut work: Vec<String> = Vec::new();
        for chain in &added {
            let role = chain.scope.role.clone().unwrap_or_default();
            let id = crate::roles::canonical_role(&role);
            if !work.contains(&id) {
                work.push(id);
            }
            if !routing.contains(&role) {
                routing.push(role);
            }
            chains.chains.insert(chain.id.clone(), chain.clone());
        }
        if !added.is_empty() {
            chains.revision += 1;
        }
        chains.roles_setup_notice.clone_from(&work);
        let mut events: Vec<ProviderEvent> = added
            .iter()
            .map(|c| {
                ProviderEvent::new(
                    ev::CHAIN_UPDATED,
                    json!({"chainId": c.id, "revision": chains.revision, "chain": c, "tiers": chains.tiers}),
                )
            })
            .collect();
        events.push(ProviderEvent::new(
            ev::ROLES_SET_UP,
            json!({"workRoles": work, "routingRoles": routing, "chains": added.len(), "unusedProjectOrders": unused_project_orders, "revision": chains.revision}),
        ));
        events
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The provider account and model of `workflow_id`'s live attempt, if one is running
    /// (run history records which provider/model the requesting agent used).
    pub fn active_attempt(&self, workflow_id: &str) -> Option<crate::lease::ActiveAttempt> {
        self.lock().attempts.active(workflow_id).cloned()
    }

    fn save(&self, inner: &Inner) -> Result<(), HubError> {
        // Closed (checked under the hub lock `inner` comes from, which `close` takes to set
        // it): the folder may already belong to the next daemon.
        if self.closed.load(std::sync::atomic::Ordering::SeqCst) {
            tracing::debug!("provider state not saved: the hub is closed");
            return Ok(());
        }
        crate::persist::write_atomic(&self.state_path, &inner.state)
    }

    /// Ends this hub's writes, for a daemon that is draining, within about `timeout`:
    /// - waits for the model refreshes [`Self::schedule_catalog_refresh`] started, so what
    ///   they found is saved;
    /// - from then on never writes `state.json`; other threads still running (a sign-in, say)
    ///   are not waited for, only kept from saving;
    /// - waits for a save already under way to end, by taking the hub lock.
    ///
    /// Each wait gives up at the deadline with a warning, so a stuck refresh or lock holder
    /// can't hang the drain. Without this a refresh (or a sign-in) finishing after the drain
    /// saved this hub's state over the folder the next daemon had opened.
    pub fn close(&self, timeout: std::time::Duration) {
        let deadline = std::time::Instant::now() + timeout;
        let running = std::mem::take(
            &mut *self
                .background_refreshes
                .lock()
                .unwrap_or_else(|p| p.into_inner()),
        );
        for refresh in running {
            while !refresh.is_finished() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            if refresh.is_finished() {
                let _ = refresh.join();
            } else {
                tracing::warn!("a model refresh was still running when the provider hub closed");
            }
        }
        // Set before the lock is taken: every save checks it under the lock, so one that
        // starts from here on writes nothing, and the lock below waits out one under way.
        self.closed.store(true, std::sync::atomic::Ordering::SeqCst);
        loop {
            match self.inner.try_lock() {
                Ok(_) | Err(std::sync::TryLockError::Poisoned(_)) => return,
                Err(std::sync::TryLockError::WouldBlock) => {}
            }
            if std::time::Instant::now() >= deadline {
                tracing::warn!("the provider hub was still locked when it closed");
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// Whether [`Self::close`] has run: the hub no longer writes `state.json`.
    pub fn is_closed(&self) -> bool {
        self.closed.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn emit(&self, events: Vec<ProviderEvent>) {
        for e in events {
            (self.sink)(e.normalized());
        }
    }

    fn now(&self) -> i64 {
        self.clock.now_ms()
    }

    /// Installs the host's live pre-start gate evaluated inside `run_turn_inner` before every
    /// AI attempt.
    pub fn set_pre_start_gate(&self, gate: Arc<dyn crate::pre_start::PreStartGate>) {
        *self
            .pre_start_gate
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = gate;
    }

    fn pre_start_gate(&self) -> Arc<dyn crate::pre_start::PreStartGate> {
        self.pre_start_gate
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Whether `project_id` has passed its monthly spend limit (B11): a paid action then
    /// becomes `spend.over_limit`, which always asks.
    pub fn project_spend_over_limit(&self, project_id: Option<&str>) -> bool {
        let Some(project) = project_id.filter(|p| !p.is_empty()) else {
            return false;
        };
        let now = self.now();
        self.lock()
            .state
            .cost
            .project_month_over_limit(project, now)
    }

    /// API list prices (USD per million tokens) of the models an account lists and of its
    /// default model, keyed by the model id as the account names it. Resolved through the same
    /// price table and aliases as every turn's equivalent cost; a model without a price is
    /// absent (never guessed).
    fn model_prices(&self, inst: &ProviderInstance) -> serde_json::Map<String, Value> {
        inst.models
            .iter()
            .chain(&inst.custom_models)
            .chain(inst.default_model.as_ref())
            .filter(|m| !m.trim().is_empty())
            .filter_map(|m| {
                let p = self.pricing.resolve(m)?;
                Some((
                    m.clone(),
                    json!({"model": p.model, "input": p.prices.input, "output": p.prices.output}),
                ))
            })
            .collect()
    }

    /// Redacted instance view returned over RPC.
    fn instance_view(&self, inst: &ProviderInstance) -> Value {
        let credential = match &inst.credential {
            None => json!({"source": "harness_login"}),
            Some(CredentialBinding::Vault { reference }) => {
                json!({"source": "vault", "backend": reference.backend, "generation": reference.generation})
            }
            Some(CredentialBinding::AmbientEnv { var }) => json!({"source": "env", "var": var}),
        };
        json!({
            "instance_id": inst.instance_id,
            "driver": inst.driver.wire(),
            "provider": inst.driver.display_provider(),
            "vendor": inst.driver.vendor(),
            "family": inst.driver.family(),
            "display_name": inst.display_name,
            "account": inst.account_label,
            "plan": inst.plan,
            "billing": inst.billing,
            "accent_color": inst.accent_color,
            "enabled": inst.enabled,
            "state": inst.state,
            "models": inst.models,
            "custom_models": inst.custom_models,
            "default_model": inst.default_model,
            "model_prices": self.model_prices(inst),
            "discovered_at_ms": inst.discovered_at_ms,
            "catalog_builtin": inst.catalog_builtin,
            "discovery_error": inst.discovery_error,
            "config": inst.config,
            "env_keys": inst.env.keys().collect::<Vec<_>>(),
            "environment": Self::environment_view(inst),
            "credential": credential,
            "account_home": inst.account_home,
            "profile_env": inst.driver.profile_env_var(),
            "account_folder": crate::account_folder::AccountFolders { layout: &self.layout, ambient: &self.ambient_vars() }.display(&inst.account_home, &inst.driver, &inst.instance_id),
            "account_folder_source": (inst.account_home == crate::registry::AccountHome::System)
                .then(|| crate::account_folder::AccountFolders { layout: &self.layout, ambient: &self.ambient_vars() }.normal_source(&inst.driver))
                .flatten(),
            "plan_limits": inst.plan_limits,
            "config_generation": inst.config_generation,
            "credential_generation": inst.credential_generation,
            "created_at_ms": inst.created_at_ms,
            "removed_at_ms": inst.removed_at_ms,
            "pending_cleanup": inst.pending_cleanup,
        })
    }

    fn ambient_vars(&self) -> Vec<(String, String)> {
        match &self.ambient {
            // "Normal sign-in" is the tool's default folder however Tamma was launched.
            // Started by launchd or Finder, `USER` or `HOME` can be missing.
            AmbientEnv::Process => {
                let mut vars = crate::launch_env::with_user_and_home(
                    tamma_core::tool_folders::without_tool_folder_vars(
                        std::env::vars_os().filter_map(|(k, v)| {
                            Some((k.into_string().ok()?, v.into_string().ok()?))
                        }),
                    ),
                );
                // The latest tool PATH (the login shell's, on a Mac started from the Dock).
                tamma_core::tool_path::apply_to_vars(&mut vars);
                vars
            }
            AmbientEnv::Fixed(v) => tamma_core::tool_folders::without_tool_folder_vars(v.clone()),
        }
    }

    /// [`Self::ambient_vars`], with the tool `PATH` refreshed when none of `names` is found in
    /// it: a tool installed since is found before a run or a check, without restarting Tamma.
    /// Never waits for the login shell (callers may hold the hub's lock): the install folders
    /// are merged again at once, and the shell is read again in the background for next time.
    fn ambient_finding(&self, names: &[&str]) -> Vec<(String, String)> {
        let ambient = self.ambient_vars();
        let found = names.iter().any(|n| {
            crate::detect::resolve_executable_in_env(n, &ambient, cfg!(windows)).is_some()
        });
        if found || names.is_empty() || !matches!(self.ambient, AmbientEnv::Process) {
            return ambient;
        }
        tamma_core::tool_path::refresh_without_waiting();
        // Read again either way: another caller may have refreshed it meanwhile.
        self.ambient_vars()
    }

    /// `provider.signins.detect`: sign-ins already on this computer that a new account can use
    /// instead of signing in again, each with the account already using it, if any. Read-only:
    /// nothing is saved, logged or put in an event, and no secret is read (see
    /// [`crate::sign_ins`]). `inherited` holds the tool folder variables Tamma Desktop was
    /// started with.
    pub fn detect_sign_ins(&self, inherited: &[(String, String)]) -> Result<Value, HubError> {
        let ambient = self.ambient_vars();
        let env = |key: &str| {
            ambient
                .iter()
                .rev()
                .find(|(k, v)| k.eq_ignore_ascii_case(key) && !v.is_empty())
                .map(|(_, v)| PathBuf::from(v))
        };
        let Some(home) = env(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) else {
            return Ok(json!({ "sign_ins": [] }));
        };
        let xdg = env("XDG_CONFIG_HOME").filter(|p| p.is_absolute());
        let inherited: Vec<(String, String)> = inherited
            .iter()
            .filter(|(k, _)| tamma_core::tool_folders::is_tool_folder_var(k))
            .take(16)
            .cloned()
            .collect();
        let found = crate::sign_ins::detect(&crate::sign_ins::Probe {
            home: &home,
            xdg_config_home: xdg.as_deref(),
            inherited: &inherited,
            keychain: self.sign_in_keychain.as_ref(),
        });
        let inner = self.lock();
        let folders = crate::account_folder::AccountFolders {
            layout: &self.layout,
            ambient: &ambient,
        };
        let same = |a: &std::path::Path, b: &std::path::Path| match (
            crate::account_folder::resolved(a),
            crate::account_folder::resolved(b),
        ) {
            (Ok(a), Ok(b)) => {
                crate::account_folder::identity(&a) == crate::account_folder::identity(&b)
            }
            _ => false,
        };
        let rows: Vec<Value> = found
            .iter()
            .map(|f| {
                // The same rule as `AccountFolders::validate`: one account per tool on the
                // normal sign-in (a catalog adapter counts as its tool), and one account per
                // folder whatever its tool.
                let tool = f
                    .driver
                    .and_then(|d| crate::ids::DriverKind::parse(d).ok())
                    .map(|d| d.system_tool())
                    .or_else(|| crate::sign_ins::system_tool_of(f.variable).map(str::to_owned));
                let used_by = inner.state.registry.list(false).into_iter().find(|other| {
                    let same_normal = f.home == crate::registry::AccountHome::System
                        && other.account_home == crate::registry::AccountHome::System
                        && tool.as_deref() == Some(other.driver.system_tool().as_str());
                    same_normal
                        || folders
                            .folder(&other.account_home, &other.driver, &other.instance_id)
                            .filter(|p| p.is_absolute())
                            .is_some_and(|folder| same(&folder, &f.folder))
                });
                json!({
                    "variable": f.variable,
                    "driver": f.driver,
                    "account_home": f.home,
                    "folder": crate::sign_ins::shown_folder(&f.folder, &home),
                    "email": f.email,
                    "saved_key": f.saved_key,
                    "used_by": used_by.map(|o| json!({
                        "instance_id": o.instance_id,
                        "display_name": o.display_name,
                    })),
                })
            })
            .collect();
        Ok(json!({ "sign_ins": rows }))
    }

    /// Builds the verified driver context (isolated profile, restricted env, resolved secret).
    fn context(&self, inst: &ProviderInstance) -> Result<DriverContext, HubError> {
        self.build_context(inst, true)
    }

    /// [`Self::context`] for a quiet check only: a sign-in status command, a model list, a
    /// version check or capabilities (no model, prompt or tools). Its processes are tracked
    /// like any other; they don't seal an unattended data folder (#246), as reading the roles
    /// or adding an account is still setup, unless the account could make them run something
    /// else ([`Self::check_pids`]). Never used for a turn, a sign-in or an agent session.
    fn quiet_context(&self, inst: &ProviderInstance) -> Result<DriverContext, HubError> {
        let mut ctx = self.context(inst)?;
        ctx.agent_pids = self.check_pids(inst);
        Ok(ctx)
    }

    /// The registry a quiet check of `inst` runs its programs through: the non-sealing
    /// [`for_quiet_checks`](tamma_core::agent_pids::AgentPidRegistry::for_quiet_checks) view
    /// only when the account runs Tamma's built-in commands alone
    /// ([`ProviderInstance::runs_builtin_commands`]). An account with its own program,
    /// arguments, status command or variables could run a model or anything else: its checks
    /// seal first, as a turn does.
    fn check_pids(&self, inst: &ProviderInstance) -> tamma_core::agent_pids::AgentPidRegistry {
        if inst.runs_builtin_commands() {
            self.agent_pids.for_quiet_checks()
        } else {
            self.agent_pids.clone()
        }
    }

    /// The same context without any secret: the keychain is never read, and no API key or
    /// secret variable is in the environment. For anything that may run a program the request
    /// names (detection) or that only signs in (the sign-in terminal).
    fn context_without_secrets(&self, inst: &ProviderInstance) -> Result<DriverContext, HubError> {
        self.build_context(inst, false)
    }

    fn build_context(
        &self,
        inst: &ProviderInstance,
        with_secrets: bool,
    ) -> Result<DriverContext, HubError> {
        if let crate::registry::AccountHome::Custom(path) = &inst.account_home {
            crate::account_folder::check_custom_path(path)?;
            if !path.is_dir() {
                return Err(HubError::invalid(
                    "The selected account folder is unavailable",
                ));
            }
        }
        let profile = self.layout.ensure(&inst.instance_id, &inst.driver)?;
        let ambient = match inst.config.get("binary").and_then(Value::as_str) {
            Some(own) => self.ambient_finding(&[own]),
            None => self.ambient_finding(crate::detect::driver_binary_candidates(&inst.driver)),
        };
        let folders = crate::account_folder::AccountFolders {
            layout: &self.layout,
            ambient: &ambient,
        };
        folders.check_host_folder(&inst.account_home, &inst.driver)?;
        folders.prepare_codex(&inst.account_home, &inst.driver, &inst.instance_id)?;
        let secret = match inst.credential.as_ref().filter(|_| with_secrets) {
            Some(CredentialBinding::Vault { reference }) => {
                Some(self.layout.resolve_secret(&inst.instance_id, reference)?)
            }
            Some(CredentialBinding::AmbientEnv { var }) => Some(
                ambient
                    .iter()
                    .find(|(k, _)| k == var)
                    .map(|(_, v)| v.clone())
                    .ok_or_else(|| {
                        HubError::not_found(format!(
                            "explicitly bound variable `{var}` is not set for `{}`",
                            inst.instance_id
                        ))
                    })?,
            ),
            None => None,
        };
        let account_secrets = if with_secrets {
            self.account_secrets(inst)?
        } else {
            Vec::new()
        };
        // Resolve the installation against the host even for a separate login.
        // Pass the resolved program through the same override used by driver runs.
        let mut runtime = inst.clone();
        let candidates = crate::detect::driver_binary_candidates(&inst.driver);
        let agent = Self::acp_agent(&inst.driver)?;
        let configured = inst
            .config
            .get("binary")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let configured = if let Some(agent) = agent {
            let program = agent.program(configured)?;
            // Reconstruct at launch, including accounts persisted by older builds.
            runtime.config = json!({"binary":program,"args":agent.args});
            // The reviewed recipe's variables, then the account's own plain ones from Settings.
            let mut env = agent.env.clone();
            for (k, v) in &inst.env {
                env.retain(|existing, _| !existing.eq_ignore_ascii_case(k));
                env.insert(k.clone(), v.clone());
            }
            runtime.env = env;
            Some(program)
        } else {
            configured
        };
        if let Some(path) = configured
            .into_iter()
            .chain(candidates.iter().copied().filter(|_| configured.is_none()))
            .find_map(|name| {
                crate::detect::resolve_executable_in_env(name, &ambient, cfg!(windows))
            })
        {
            if agent.is_some() {
                crate::acp_catalog::Agent::validate_target(&path)?;
            }
            if runtime.config.is_null() || runtime.config.is_object() {
                runtime.config["binary"] = json!(path);
            }
        }
        let env = LaunchEnv::build(&runtime, &profile, &ambient, secret.as_deref())
            .with_account_secrets(&account_secrets);
        let env = if with_secrets {
            env
        } else {
            env.without_secrets(inst.secret_env.keys())
        };
        Ok(DriverContext {
            env,
            instance: runtime,
            profile_root: profile.root,
            cwd: None,
            mcp_servers: self.default_mcp_servers.clone(),
            agent_pids: self.agent_pids.clone(),
            sandbox_write_roots: Vec::new(),
            read_roots: Vec::new(),
            dial: None,
        })
    }

    /// The MCP servers injected into every harness session.
    pub fn default_mcp_servers(&self) -> &[McpServerSpec] {
        &self.default_mcp_servers
    }

    /// `tamma mcp` was asked for its tools by the harness of the running attempt that handed
    /// it `nonce` ([`crate::mcp_visibility::HANDSHAKE_ENV`]), and listed `tools`. Single use;
    /// a nonce no running attempt armed is ignored (nothing is added).
    pub fn note_mcp_handshake(&self, nonce: &str, tools: usize) {
        self.mcp_handshakes.report(nonce.trim(), tools);
    }

    /// Gives the attempt's `tamma` server a fresh handshake nonce, for harnesses judged by it
    /// ([`crate::mcp_visibility`]). Returns whether `tamma` is among the attempt's servers, and
    /// the armed slot (removed when dropped, whatever ends the attempt).
    fn arm_mcp_handshake(
        &self,
        ctx: &DriverContext,
        request: &mut TurnRequest,
    ) -> (bool, Option<HandshakeSlot>) {
        use crate::mcp_visibility::{HANDSHAKE_ENV, TAMMA_SERVER};
        let merged = crate::mcp_config::merge_servers(&ctx.mcp_servers, &request.mcp_servers);
        let Some(tamma) = merged.into_iter().find(|s| s.name == TAMMA_SERVER) else {
            return (false, None);
        };
        if !crate::mcp_visibility::lists_every_configured_server(
            &ctx.instance.driver,
            &ctx.instance.config,
        ) {
            return (true, None);
        }
        let slot = self.mcp_handshakes.arm();
        let nonce = slot.nonce.clone();
        match request
            .mcp_servers
            .iter_mut()
            .find(|s| s.name == TAMMA_SERVER)
        {
            Some(own) => {
                own.env.insert(HANDSHAKE_ENV.into(), nonce.clone());
            }
            None => {
                let mut own = tamma;
                own.env.insert(HANDSHAKE_ENV.into(), nonce.clone());
                request.mcp_servers.push(own);
            }
        }
        (true, Some(slot))
    }

    /// Says once per account that its tool's own hooks do not run in Tamma.
    fn note_hooks_off(&self, inner: &mut Inner, id: &str) {
        let Some(inst) = inner.state.registry.live(id).ok().cloned() else {
            return;
        };
        let told = inner.state.usage_mut(&inst).hooks_off_told;
        let notes = inner.account_notes.entry(inst.instance_id.fold_key());
        if told || std::mem::replace(&mut notes.or_default().hooks_off, true) {
            return;
        }
        self.emit(vec![ProviderEvent::new(
            ev::ACCOUNT_HOOKS_OFF,
            json!({"accountId": inst.instance_id}),
        )
        .tag(ev::TAG_INSTANCE, inst.instance_id.as_str())]);
    }

    /// Names the files left out of a turn, once until they change.
    fn note_files_left_out(&self, inner: &mut Inner, id: &str, files: Vec<String>) {
        const NAMED: usize = 5;
        let Some(inst) = inner.state.registry.live(id).ok().cloned() else {
            return;
        };
        let files: Vec<String> = files.into_iter().take(64).collect();
        if files.is_empty() || inner.state.usage_mut(&inst).left_out_told == files {
            return;
        }
        let notes = inner.account_notes.entry(inst.instance_id.fold_key());
        let notes = notes.or_default();
        if notes.left_out == files {
            return;
        }
        notes.left_out.clone_from(&files);
        let more = files.len().saturating_sub(NAMED);
        self.emit(vec![ProviderEvent::new(
            ev::ACCOUNT_FILES_LEFT_OUT,
            json!({"accountId": inst.instance_id, "files": &files[..files.len() - more],
                "more": more}),
        )
        .tag(ev::TAG_INSTANCE, inst.instance_id.as_str())]);
    }

    /// Whether the person was told that this account's hooks don't run.
    pub fn hooks_off_told(&self, id: &str) -> bool {
        let inner = self.lock();
        let inst = inner.state.registry.live(id).ok();
        inst.and_then(|i| inner.state.usage.get(&i.instance_id.fold_key()))
            .is_some_and(|u| u.hooks_off_told)
    }

    /// The person has been told, in the chat, that this account's hooks don't run (`files`
    /// `None`) or that `files` were left out: it is not said again.
    pub fn notice_posted(&self, id: &str, files: Option<&[String]>) {
        let mut guard = self.lock();
        let inner = &mut *guard;
        let Some(inst) = inner.state.registry.live(id).ok().cloned() else {
            return;
        };
        let key = inst.instance_id.fold_key();
        // The notice names the first few of them.
        let left_out = files.and_then(|named| {
            let all = &inner.account_notes.get(&key)?.left_out;
            all.starts_with(named).then(|| all.clone())
        });
        let usage = inner.state.usage_mut(&inst);
        match (files, left_out) {
            (None, _) => usage.hooks_off_told = true,
            (Some(_), Some(all)) => usage.left_out_told = all,
            (Some(_), None) => return,
        }
        if let Err(e) = self.save(inner) {
            tracing::warn!(error = %e, "could not save what an account's notice said");
        }
    }

    /// Records what a completed attempt showed about Tamma's own tools on its account, and
    /// says so when the account starts or stops hiding them.
    fn note_tamma_tools(
        &self,
        inner: &mut Inner,
        dispatch: &Dispatch,
        attempt: &crate::mcp_visibility::Attempt<'_>,
        now: i64,
    ) {
        let verdict = crate::mcp_visibility::judge(attempt);
        let Some(inst) = inner
            .state
            .registry
            .live(&dispatch.selection.instance_id)
            .ok()
            .cloned()
        else {
            return;
        };
        let usage = inner.state.usage_mut(&inst);
        if !usage.tools_hidden.apply(verdict, now) {
            return;
        }
        let hidden = usage.tools_hidden.reason;
        if let Some(reason) = hidden {
            tracing::warn!(
                account = inst.instance_id.as_str(),
                reason = reason.as_str(),
                "the account's harness hides Tamma's tools from the model"
            );
        }
        self.emit(vec![ProviderEvent::new(
            ev::ACCOUNT_TOOLS_HIDDEN,
            json!({
                "accountId": inst.instance_id,
                "hidden": hidden.is_some(),
                "reason": hidden.map(crate::mcp_visibility::HiddenReason::as_str),
            }),
        )
        .tag(ev::TAG_INSTANCE, inst.instance_id.as_str())]);
    }

    fn bind_credential(
        &self,
        inst: &ProviderInstance,
        spec: &CredentialSpec,
        generation: u64,
    ) -> Result<CredentialBinding, HubError> {
        match spec {
            CredentialSpec::Inline { value } => Ok(CredentialBinding::Vault {
                reference: self
                    .layout
                    .stage_secret(&inst.instance_id, generation, value)?,
            }),
            CredentialSpec::Env { var } => Ok(CredentialBinding::AmbientEnv { var: var.clone() }),
        }
    }

    // ----------------------------------------------------------------- accounts (D3-1)

    /// Refresh the ACP catalog on demand when Settings opens.
    pub fn acp_agents(&self) -> Result<Value, HubError> {
        Ok(serde_json::to_value(crate::acp_catalog::catalog(
            self.layout.root(),
            true,
        ))?)
    }

    fn acp_agent(
        kind: &crate::ids::DriverKind,
    ) -> Result<Option<&'static crate::acp_catalog::Agent>, HubError> {
        let crate::ids::DriverKind::AcpRegistry(slug) = kind else {
            return Ok(None);
        };
        crate::acp_catalog::trusted(slug)
            .map(Some)
            .ok_or_else(|| HubError::invalid("This agent has no reviewed local launch recipe."))
    }

    /// `provider.account.register`.
    pub fn register(self: &Arc<Self>, mut spec: RegisterSpec) -> Result<Value, HubError> {
        let now = self.now();
        if let Some(agent) = Self::acp_agent(&crate::ids::DriverKind::parse(&spec.driver)?)? {
            let binary = spec.config.as_ref().and_then(|c| c["binary"].as_str());
            agent.program(binary)?;
            spec.config = binary.map(|bin| json!({"binary":bin}));
            spec.env.clear();
        }
        let mut inner = self.lock();
        let (mut instance_spec, credential) = spec.split();
        self.retry_secret_deletes(&mut inner);
        // A removed account's folder must be gone before its id is used again.
        let parsed_id = ProviderInstanceId::parse(&instance_spec.instance_id)?;
        if inner.state.registry.live(parsed_id.as_str()).is_err() {
            let pending = inner
                .state
                .pending_purges
                .iter()
                .find(|p| p.eq_ignore_ascii_case(parsed_id.as_str()))
                .cloned();
            if let Some(pending) = pending {
                self.layout.purge(&parsed_id).map_err(|_| {
                    HubError::conflict(
                        "The files of a removed account with this name couldn't be cleared yet. Try again, or use a different name.",
                    )
                })?;
                inner.state.pending_purges.remove(&pending);
            }
        }
        let mut registry = inner.state.registry.clone();
        let ambient = self.ambient_vars();
        // The program set when adding an account passes the same check as one chosen later.
        self.check_chosen_binary(
            instance_spec
                .config
                .as_ref()
                .and_then(|c| c.get("binary"))
                .and_then(Value::as_str),
            &ambient,
        )?;
        let folders = crate::account_folder::AccountFolders {
            layout: &self.layout,
            ambient: &ambient,
        };
        folders.validate(
            &mut instance_spec.account_home,
            &crate::ids::DriverKind::parse(&instance_spec.driver)?,
            &ProviderInstanceId::parse(&instance_spec.instance_id)?,
            &registry,
        )?;
        let mut inst = registry.create(instance_spec, now)?.clone();
        if let Some(c) = &credential {
            c.validate()?;
        }
        crate::account_folder::create_custom(&inst.account_home)?;
        self.layout.ensure(&inst.instance_id, &inst.driver)?;
        folders.prepare_codex(&inst.account_home, &inst.driver, &inst.instance_id)?;
        if let Some(c) = &credential {
            let binding = self.bind_credential(&inst, c, inst.credential_generation)?;
            inst.credential = Some(binding.clone());
            if let Some(i) = registry.get_mut(inst.instance_id.as_str()) {
                i.credential = Some(binding);
            }
        }
        // The hidden history key: an API key's fingerprint now; a login once a status check
        // reports one; a random id for a tool that can report neither.
        inst.account_key = match &credential {
            Some(c) => self.credential_account_key(&inst, c),
            None if inst.driver.family() == crate::ids::DriverFamily::LocalInference => {
                Some(format!("random:{}", uuid::Uuid::new_v4()))
            }
            None => None,
        };
        if let Some(i) = registry.get_mut(inst.instance_id.as_str()) {
            i.account_key.clone_from(&inst.account_key);
        }
        if inst.account_key.is_some() {
            inner.state.history.record_key(&inst, now);
        }
        inner.state.registry = registry;
        inner.state.usage.insert(
            inst.instance_id.fold_key(),
            UsageState::new(inst.credential_generation),
        );
        self.save(&inner)?;
        let view = self.instance_view(&inst);
        let events = vec![
            ProviderEvent::new(
                ev::ACCOUNT_REGISTERED,
                json!({
                    "provider_instance_id": inst.instance_id,
                    "status": inner.state.account_status(&inst, now),
                    "accountId": inst.instance_id, "driver": inst.driver.wire(),
                    "provider": inst.driver.display_provider(), "vendor": inst.driver.vendor(),
                    "billing": inst.billing, "enabled": inst.enabled,
                    "configGeneration": inst.config_generation,
                    "credentialSource": view["credential"]["source"],
                }),
            )
            .tag(ev::TAG_INSTANCE, inst.instance_id.as_str()),
            inner
                .state
                .account_event(ev::QUOTA_UPDATED, &inst, now, json!({})),
        ];
        self.emit(events);
        drop(inner);
        if inst.driver.is_known() {
            self.schedule_catalog_refresh(inst.instance_id);
        }
        Ok(view)
    }

    /// Tool and account names suitable for a stored review by this instance.
    pub fn reviewer_identity(&self, id: &str) -> Option<(String, String)> {
        let inner = self.lock();
        let account = inner.state.registry.get(id)?;
        let label = if account.account_label.is_empty() {
            &account.display_name
        } else {
            &account.account_label
        };
        Some((account.driver.display_provider(), label.clone()))
    }

    /// Stores the signed-in identity hash a status check reported for `inst` (cleared when the
    /// check says the folder is signed out). Ignored when the credentials changed meanwhile.
    fn record_identity(&self, inst: &ProviderInstance, auth: &crate::setup::AuthStatus) {
        use crate::setup::AuthState;
        if auth.state != AuthState::Authenticated {
            self.note_signed_in(inst, false);
        }
        let next = match (auth.state, &auth.identity) {
            (AuthState::Authenticated, Some(key)) => Some(crate::registry::AuthIdentity {
                hash: key.salted_hash(&self.identity_salt),
                credential_generation: inst.credential_generation,
            }),
            // Signed out: the folder no longer has an identity.
            (AuthState::Required, _) => None,
            // Unknown / not reported: keep the last known identity.
            _ => return,
        };
        // The same login at the same provider is the same account in history, even if it is
        // removed and added again; another login (or the same email at another provider) isn't.
        let key = match (auth.state, &auth.identity) {
            (AuthState::Authenticated, Some(key)) => {
                Some(key.account_key(&self.identity_salt, &inst.driver.system_tool()))
            }
            _ => None,
        };
        let now = self.now();
        let mut inner = self.lock();
        let inner = &mut *inner;
        let Ok(current) = inner.state.registry.live_mut(inst.instance_id.as_str()) else {
            return;
        };
        // Generations never repeat for an id, so this also rejects work of a removed account.
        if current.credential_generation != inst.credential_generation
            || current.instance_nonce != inst.instance_nonce
        {
            return;
        }
        let key_changed = key.is_some() && current.account_key != key;
        if current.auth_identity == next && !key_changed {
            return;
        }
        current.auth_identity = next;
        if key_changed {
            current.account_key = key;
            let snapshot = current.clone();
            inner.state.history.record_key(&snapshot, now);
        }
        if self.save(inner).is_err() {
            tracing::warn!("could not save the account sign-in identity");
        }
    }

    /// Re-reads one account's sign-in status and records its identity (after sign-in or when
    /// independence must be decided). Runs the harness's quiet status command.
    pub fn refresh_identity(&self, id: &str) {
        let Ok((inst, ctx)) = self.live_quiet_context(id) else {
            return;
        };
        if self.acp_verified(&ctx) {
            return;
        }
        let auth = self.factory.driver(&inst).auth_status(&ctx);
        self.record_identity(&inst, &auth);
    }

    /// `provider.account.list`. Each account also carries `model_options`: the reasoning
    /// options its driver can apply per discovered model (models with none are left out).
    pub fn list(&self, include_removed: bool) -> Value {
        let inner = self.lock();
        let now = self.now();
        let accounts: Vec<Value> = inner
            .state
            .registry
            .list(include_removed)
            .into_iter()
            .map(|i| {
                let mut v = self.instance_view(i);
                if let Some(o) = v.as_object_mut() {
                    o.insert("status".into(), json!(inner.state.account_status(i, now)));
                    let mut options = serde_json::Map::new();
                    for model in i.models.iter() {
                        let supported = model_options(&i.driver, &i.config, model);
                        if !supported.is_empty() {
                            options.insert(model.clone(), json!(supported));
                        }
                    }
                    // The account's own default (an empty model id) is only offered options when
                    // the account names that default; otherwise what it runs is unknown.
                    if let Some(default_model) = i.default_model.as_ref() {
                        let supported = model_options(&i.driver, &i.config, default_model);
                        if !supported.is_empty() {
                            options.insert(String::new(), json!(supported));
                        }
                    }
                    o.insert("model_options".into(), Value::Object(options));
                }
                v
            })
            .collect();
        json!({"accounts": accounts, "normal_folders": self.normal_folders()})
    }

    /// The folder "Normal sign-in" uses for each tool, and the session variable that redirects
    /// it when one does, so the add form can name the real folder before any account exists.
    pub fn normal_folders(&self) -> Value {
        let ambient = self.ambient_vars();
        let folders = crate::account_folder::AccountFolders {
            layout: &self.layout,
            ambient: &ambient,
        };
        let Ok(id) = ProviderInstanceId::parse("normal") else {
            return json!({});
        };
        let mut out = serde_json::Map::new();
        let drivers = [
            "claudeAgent",
            "codex",
            "antigravity",
            "opencode",
            "cursor",
            "gemini",
            "pi",
            "acpRegistry:codex-acp",
            "acpRegistry:gemini",
            "acpRegistry:glm-acp-agent",
            "acpRegistry:kimi-code",
            "acpRegistry:kimi",
            "acpRegistry:qwen-code",
        ];
        for wire in drivers {
            let Ok(driver) = crate::ids::DriverKind::parse(wire) else {
                continue;
            };
            if let Some(folder) =
                folders.display(&crate::registry::AccountHome::System, &driver, &id)
            {
                out.insert(
                    wire.to_owned(),
                    json!({"folder": folder, "source": folders.normal_source(&driver)}),
                );
            }
        }
        Value::Object(out)
    }

    /// `provider.account.remove`: tombstone, fence in-flight attempts, purge the profile.
    /// Removes an account. Its id is free straight away: anything kept for it is dropped
    /// ([`HubState::forget_account`]), its work in flight is fenced, and a hidden past-account
    /// record keeps history attributable.
    pub fn remove(&self, id: &str, expected_generation: Option<u64>) -> Result<Value, HubError> {
        // A model refresh works in the account's folder: its agent may have files open there
        // (which Windows can't delete) or write there after the folder is gone. Wait for the
        // one that is running, and keep the next one out until the account is gone, by holding
        // the gate it runs under (the same one for this name before and after the removal).
        let gate = ProviderInstanceId::parse(id).ok().map(|parsed| {
            self.lock()
                .catalog_locks
                .entry(parsed.fold_key())
                .or_default()
                .clone()
        });
        let _no_refresh = gate
            .as_ref()
            .map(|gate| gate.lock().unwrap_or_else(|e| e.into_inner()));
        let now = self.now();
        let mut inner = self.lock();
        let mut inst = inner.state.registry.remove(id, expected_generation)?;
        let fold = inst.instance_id.fold_key();
        Self::fence_instance(&mut inner, inst.instance_id.as_str());
        let mut events = inner.state.forget_account(&inst);
        inner.observed_cli_auth.remove(&fold);
        inner.seen_signed_in.remove(&fold);
        inner.probing.remove(&fold);
        inner.state.history.record_removed(&inst, now);
        inner
            .state
            .pending_secret_deletes
            .extend(inst.secret_keys());
        self.retry_secret_deletes(&mut inner);
        let purged = self.layout.purge(&inst.instance_id).is_ok();
        if !purged {
            inner
                .state
                .pending_purges
                .insert(inst.instance_id.to_string());
        }
        self.save(&inner)?;
        drop(inner);
        self.logins.cancel_for(inst.instance_id.as_str());
        inst.state = crate::registry::InstanceState::Removed;
        inst.enabled = false;
        inst.removed_at_ms = Some(now);
        inst.pending_cleanup = !purged;
        events.insert(
            0,
            ProviderEvent::new(
                ev::ACCOUNT_REMOVED,
                json!({"provider_instance_id": inst.instance_id, "status": "removed", "accountId": inst.instance_id, "configGeneration": inst.config_generation, "pendingCleanup": !purged}),
            )
            .tag(ev::TAG_INSTANCE, inst.instance_id.as_str()),
        );
        self.emit(events);
        Ok(self.instance_view(&inst))
    }

    /// Whether `remove(id, expected_generation)` would be accepted right now (so a caller can
    /// stop what runs in the account's folder before it is deleted).
    pub fn check_removable(
        &self,
        id: &str,
        expected_generation: Option<u64>,
    ) -> Result<(), HubError> {
        let inner = self.lock();
        inner
            .state
            .registry
            .check_generation(id, expected_generation)?;
        inner.state.registry.live(id).map(|_| ())
    }

    /// The private folder Tamma keeps for an account (login terminals run inside it).
    pub fn account_dir(&self, id: &str) -> Option<std::path::PathBuf> {
        ProviderInstanceId::parse(id)
            .ok()
            .map(|id| self.layout.instance_dir(&id))
    }

    /// Deletes profile folders that earlier removals could not.
    fn retry_purges(&self, inner: &mut Inner) {
        let pending: Vec<String> = inner.state.pending_purges.iter().cloned().collect();
        for id in pending {
            let done = match ProviderInstanceId::parse(&id) {
                Ok(parsed) => {
                    inner.state.registry.live(&id).is_ok() || self.layout.purge(&parsed).is_ok()
                }
                Err(_) => true,
            };
            if done {
                inner.state.pending_purges.remove(&id);
            }
        }
    }

    /// The history key a credential gives an API-key account (never the key itself).
    fn credential_account_key(
        &self,
        inst: &ProviderInstance,
        spec: &CredentialSpec,
    ) -> Option<String> {
        let vendor = inst.driver.system_tool();
        let secret = match spec {
            CredentialSpec::Inline { value } => value.clone(),
            CredentialSpec::Env { var } => self
                .ambient_vars()
                .into_iter()
                .find(|(k, _)| k == var)
                .map(|(_, v)| v)?,
        };
        Some(crate::setup::api_key_account_key(
            &self.identity_salt,
            &vendor,
            &secret,
        ))
    }

    /// The account `instance_id` meant at `at_ms` (history attribution for events that carry
    /// only the id). Internal: the key is never returned over RPC.
    pub fn account_at(
        &self,
        instance_id: &str,
        at_ms: i64,
    ) -> Option<crate::account_history::AccountAt> {
        let inner = self.lock();
        inner
            .state
            .history
            .account_at(&inner.state.registry, instance_id, at_ms)
    }

    /// Fences every live attempt on `id`, including pinned turns that never had a route.
    fn cancel_live_instance(inner: &mut Inner, id: &str) -> usize {
        let fold = id.to_ascii_lowercase();
        let mut count = 0;
        for entry in inner.live_controls.values() {
            if entry.instance_fold == fold && !entry.control.is_cancelled() {
                *entry
                    .revocation_reason
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()) = Some("account_revoked");
                entry.control.cancel();
                count += 1;
            }
        }
        count
    }

    fn fence_instance(inner: &mut Inner, id: &str) -> Vec<String> {
        let workflows = inner.attempts.workflows_on(id);
        for wf in &workflows {
            inner.attempts.fence(wf);
        }
        Self::cancel_live_instance(inner, id);
        workflows
    }

    /// Cancels every active hub turn (including direct `brain_exec` turns) whose `work_level`
    /// is no longer allowed after the automation dial was lowered from `prev_dial` to `new_dial`.
    /// Raising or keeping the dial never cancels running turns.
    pub fn cancel_turns_below_dial(&self, prev_dial: u8, new_dial: u8) -> usize {
        let mut inner = self.lock();
        if new_dial >= prev_dial {
            if new_dial >= 100 {
                inner.lowered_workflows.clear();
            } else {
                for floor in inner.lowered_workflows.values_mut() {
                    *floor = new_dial;
                }
            }
            return 0;
        }
        let mut stopped_workflows = Vec::new();
        let mut count = 0;
        for entry in inner.live_controls.values() {
            if entry.work_level.is_some_and(|min| new_dial < min) {
                stopped_workflows.push(entry.workflow_id.clone());
                if !entry.control.is_cancelled() {
                    *entry
                        .revocation_reason
                        .lock()
                        .unwrap_or_else(|p| p.into_inner()) = Some("level_lowered");
                    entry.control.cancel();
                    count += 1;
                }
            }
        }
        for wf_id in stopped_workflows {
            inner.lowered_workflows.insert(wf_id, new_dial);
        }
        count
    }

    /// Replaces an instance credential: stage the new generation, then switch the reference.
    /// A failed stage leaves the previous credential usable.
    pub fn set_credential(
        &self,
        id: &str,
        expected_generation: Option<u64>,
        spec: CredentialSpec,
    ) -> Result<Value, HubError> {
        let now = self.now();
        let mut inner = self.lock();
        inner
            .state
            .registry
            .check_generation(id, expected_generation)?;
        let inst = inner.state.registry.live(id)?.clone();
        let next_gen = inst.credential_generation + 1;
        spec.validate()?;
        let binding = self.bind_credential(&inst, &spec, next_gen)?;
        let key = self.credential_account_key(&inst, &spec);
        let fenced = Self::fence_instance(&mut inner, id);
        let (updated, key_changed) = {
            let i = inner.state.registry.live_mut(id)?;
            i.credential = Some(binding.clone());
            i.credential_generation = next_gen;
            i.config_generation += 1;
            if i.state == InstanceState::AuthRequired {
                i.state = InstanceState::Active;
            }
            let key_changed = key.is_some() && i.account_key != key;
            if key_changed {
                i.account_key = key;
            }
            (i.clone(), key_changed)
        };
        if key_changed {
            inner.state.history.record_key(&updated, now);
        }
        inner
            .state
            .claude_cost_totals
            .remove(&updated.instance_id.fold_key());
        inner.state.usage_mut(&updated).reauth(next_gen);
        let keep = match binding {
            CredentialBinding::Vault { reference } => Some(reference.generation),
            CredentialBinding::AmbientEnv { .. } => None,
        };
        let _ = self.layout.prune_secrets(&updated.instance_id, keep);
        self.save(&inner)?;
        self.emit(vec![
            ProviderEvent::new(
                ev::CREDENTIAL_REPLACED,
                json!({"provider_instance_id": updated.instance_id, "status": inner.state.account_status(&updated, now), "accountId": updated.instance_id, "credentialGeneration": next_gen, "fencedWorkflows": fenced}),
            )
            .tag(ev::TAG_INSTANCE, updated.instance_id.as_str()),
            inner.state.account_event(ev::QUOTA_UPDATED, &updated, now, json!({})),
        ]);
        Ok(self.instance_view(&updated))
    }

    /// The account's variables for Settings: plain ones with their values, secret ones only as
    /// "set". Never a secret value.
    fn environment_view(inst: &ProviderInstance) -> Value {
        let mut rows: Vec<Value> = inst
            .env
            .iter()
            .map(|(name, value)| json!({"name": name, "secret": false, "value": value}))
            .chain(
                inst.secret_env
                    .keys()
                    .map(|name| json!({"name": name, "secret": true, "set": true})),
            )
            .collect();
        rows.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        Value::Array(rows)
    }

    /// Reads the account's secret variables for one launch. A value missing from the keychain
    /// (or a reference that no longer reads) stops the launch with a plain message (the account
    /// never silently runs without it). Every value is handed to the secret guard, so it is
    /// scrubbed from turn events, logs and approvals.
    fn account_secrets(&self, inst: &ProviderInstance) -> Result<Vec<(String, String)>, HubError> {
        let mut out = Vec::with_capacity(inst.secret_env.len());
        for (name, reference) in &inst.secret_env {
            let value = self.account_secret(inst, name, reference)?;
            tamma_secrets::guard::remember(&value);
            tamma_secrets::guard::remember_secret_env_name(name);
            out.push((name.clone(), value));
        }
        Ok(out)
    }

    /// One secret variable's value: Tamma's keychain entry (cached), or the reference the
    /// person keeps elsewhere, read through the secret providers each time.
    fn account_secret(
        &self,
        inst: &ProviderInstance,
        name: &str,
        reference: &crate::env_secrets::SecretEnvRef,
    ) -> Result<String, HubError> {
        if let Some(r) = &reference.reference {
            return self
                .secret_registry()?
                .resolve(r)
                .map(|v| v.expose().to_owned())
                .map_err(|e| {
                    HubError::not_found(format!(
                        "{name} for {} could not be read from where it is kept: {}",
                        inst.display_name, e.message
                    ))
                });
        }
        let key = inst.secret_key(name, reference.generation);
        let entry = key.entry_name();
        let cached = self
            .env_secret_cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&entry)
            .cloned();
        if let Some(v) = cached {
            return Ok(v);
        }
        let v = self.env_secrets.get(&key)?.ok_or_else(|| {
            HubError::not_found(format!(
                "The saved value of {name} for {} is missing from the system keychain. Set it again in Settings.",
                inst.display_name
            ))
        })?;
        self.env_secret_cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(entry, v.clone());
        Ok(v)
    }

    fn secret_registry(&self) -> Result<&Arc<tamma_secrets::SecretRegistry>, HubError> {
        self.secrets
            .as_ref()
            .ok_or_else(|| HubError::invalid("secret references are not available here"))
    }

    /// Settings only (`provider.account.secret_env.set`): sets a secret variable for one
    /// account. A typed value is saved like [`set_env`](Self::set_env) with `secret` (the
    /// system keychain, under a new credential generation); a `{provider, reference}` (a
    /// 1Password item, or a keychain entry of the person's own) is checked to read, and only
    /// the reference is kept. Answers with the names, "set" and the last 4 characters.
    pub fn set_secret_env(
        &self,
        id: &str,
        name: &str,
        value: &tamma_secrets::SecretInput,
    ) -> Result<Value, HubError> {
        let (value, external) = match value {
            tamma_secrets::SecretInput::Plain(v) => (v.clone(), None),
            tamma_secrets::SecretInput::Reference(r) => {
                crate::env_secrets::check_name(name.trim(), true)?;
                self.secret_registry()?
                    .resolve_user_reference(r)
                    .map_err(|e| HubError::invalid(e.message))?;
                (String::new(), Some(r.clone()))
            }
        };
        self.set_env_with(
            EnvSetSpec {
                instance_id: id.to_owned(),
                expected_generation: None,
                name: name.to_owned(),
                value,
                secret: true,
            },
            external,
        )?;
        self.secret_env_status(id)
    }

    /// Settings only (`provider.account.secret_env.remove`): removes a secret variable (and
    /// Tamma's keychain entry for it; a reference's item is the person's and stays).
    pub fn remove_secret_env(&self, id: &str, name: &str) -> Result<Value, HubError> {
        self.remove_env(EnvRemoveSpec {
            instance_id: id.to_owned(),
            expected_generation: None,
            name: name.to_owned(),
        })?;
        self.secret_env_status(id)
    }

    /// Settings only (`provider.account.secret_env.list`): an account's secret variables —
    /// "set", whether the value reads, its last 4 characters and where it is kept. Never the
    /// value.
    pub fn secret_env_status(&self, id: &str) -> Result<Value, HubError> {
        let inst = self.lock().state.registry.live(id)?.clone();
        let vars: Vec<Value> = inst
            .secret_env
            .iter()
            .map(|(name, r)| {
                let read = self.account_secret(&inst, name, r).ok();
                // Readable is whether it resolved: a short key has no last 4 to show.
                let readable = read.is_some();
                let last4 = read
                    .and_then(|v| tamma_secrets::SecretValue::new(v).ok())
                    .and_then(|v| v.last4());
                json!({
                    "name": name,
                    "set": true,
                    "readable": readable,
                    "last4": last4,
                    "provider": r
                        .reference
                        .as_ref()
                        .map_or(tamma_secrets::keychain::ID, |r| r.provider.as_str()),
                })
            })
            .collect();
        Ok(json!({"instance_id": inst.instance_id, "vars": vars}))
    }

    /// Deletes keychain entries owed by removed accounts and replaced values. Failures stay
    /// queued for the next try.
    fn retry_secret_deletes(&self, inner: &mut Inner) {
        let pending: Vec<_> = inner.state.pending_secret_deletes.iter().cloned().collect();
        for key in pending {
            self.env_secret_cache
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&key.entry_name());
            if self.env_secrets.delete(&key).is_ok() {
                inner.state.pending_secret_deletes.remove(&key);
            }
        }
    }

    /// `provider.account.env.set`: sets one of an account's agent variables. A secret value is
    /// saved in the system keychain first (under a new credential generation); only then does
    /// the account point at it, and the value it replaces is deleted. Plain values are kept in
    /// the account settings. Answers with the account view, which never includes a secret.
    pub fn set_env(&self, spec: EnvSetSpec) -> Result<Value, HubError> {
        self.set_env_with(spec, None)
    }

    /// [`set_env`](Self::set_env); with `external`, a secret variable points at that reference
    /// (already checked to read) and nothing is saved in the keychain.
    fn set_env_with(
        &self,
        spec: EnvSetSpec,
        external: Option<tamma_secrets::SecretReference>,
    ) -> Result<Value, HubError> {
        let secret = spec.secret || external.is_some();
        let now = self.now();
        let mut inner = self.lock();
        inner
            .state
            .registry
            .check_generation(&spec.instance_id, spec.expected_generation)?;
        let old = inner.state.registry.live(&spec.instance_id)?.clone();
        let name = spec.name.trim().to_owned();
        crate::env_secrets::check_name(&name, secret)?;
        let value = if secret {
            spec.value.trim().to_owned()
        } else {
            spec.value.clone()
        };
        if external.is_none() {
            crate::env_secrets::check_value(&name, &value, secret)?;
        }
        let same = |k: &String| k.eq_ignore_ascii_case(&name);
        let count = old
            .env
            .keys()
            .chain(old.secret_env.keys())
            .filter(|k| !same(k))
            .count();
        if count >= crate::env_secrets::MAX_ACCOUNT_VARS {
            return Err(HubError::invalid(format!(
                "An account can have at most {} variables.",
                crate::env_secrets::MAX_ACCOUNT_VARS
            )));
        }
        self.retry_secret_deletes(&mut inner);
        let replaced: Vec<_> = old
            .secret_env
            .iter()
            .filter(|(k, _)| same(k))
            .map(|(k, r)| old.secret_key(k, r.generation))
            .collect();
        let credentials_change = secret || !replaced.is_empty();
        let next_gen = old.credential_generation + 1;
        let staged = if spec.secret && external.is_none() {
            let key = old.secret_key(&name, next_gen);
            self.env_secrets.set(&key, &value)?;
            Some(key)
        } else {
            None
        };
        let updated = {
            let i = inner.state.registry.live_mut(&spec.instance_id)?;
            i.env.retain(|k, _| !same(k));
            i.secret_env.retain(|k, _| !same(k));
            match (&staged, &external) {
                (Some(_), _) => {
                    i.secret_env.insert(
                        name.clone(),
                        crate::env_secrets::SecretEnvRef {
                            backend: self.env_secrets.backend().into(),
                            generation: next_gen,
                            reference: None,
                        },
                    );
                }
                (None, Some(r)) => {
                    i.secret_env.insert(
                        name.clone(),
                        crate::env_secrets::SecretEnvRef {
                            backend: "reference".into(),
                            generation: next_gen,
                            reference: Some(r.clone()),
                        },
                    );
                }
                (None, None) => {
                    i.env.insert(name.clone(), value.clone());
                }
            }
            if credentials_change {
                i.credential_generation = next_gen;
                if i.state == InstanceState::AuthRequired {
                    i.state = InstanceState::Active;
                }
            }
            i.config_generation += 1;
            i.clone()
        };
        if let Err(e) = self.save_or_roll_back(&mut inner, old, &updated, &replaced) {
            // Nothing points at the new value: take it back out and keep the old settings.
            if let Some(key) = &staged {
                if self.env_secrets.delete(key).is_err() {
                    inner.state.pending_secret_deletes.insert(key.clone());
                }
            }
            return Err(e);
        }
        if let Some(key) = &staged {
            self.env_secret_cache
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(key.entry_name(), value);
        }
        self.finish_env_change(&mut inner, &updated, replaced, credentials_change, now)
    }

    /// `provider.account.env.remove`: removes one of an account's agent variables (a secret
    /// one's keychain entry too).
    pub fn remove_env(&self, spec: EnvRemoveSpec) -> Result<Value, HubError> {
        let now = self.now();
        let mut inner = self.lock();
        inner
            .state
            .registry
            .check_generation(&spec.instance_id, spec.expected_generation)?;
        let old = inner.state.registry.live(&spec.instance_id)?.clone();
        let name = spec.name.trim();
        let same = |k: &String| k.eq_ignore_ascii_case(name);
        let replaced: Vec<_> = old
            .secret_env
            .iter()
            .filter(|(k, _)| same(k))
            .map(|(k, r)| old.secret_key(k, r.generation))
            .collect();
        if replaced.is_empty() && !old.env.keys().any(same) {
            return Err(HubError::not_found(format!(
                "{} has no variable with that name.",
                old.display_name
            )));
        }
        let credentials_change = !replaced.is_empty();
        let updated = {
            let i = inner.state.registry.live_mut(&spec.instance_id)?;
            i.env.retain(|k, _| !same(k));
            i.secret_env.retain(|k, _| !same(k));
            if credentials_change {
                i.credential_generation += 1;
            }
            i.config_generation += 1;
            i.clone()
        };
        // Saved (with the entries to delete queued) before anything is deleted: if saving
        // fails, the account keeps its value and the keychain entry is untouched.
        self.save_or_roll_back(&mut inner, old, &updated, &replaced)?;
        self.finish_env_change(&mut inner, &updated, replaced, credentials_change, now)
    }

    /// Saves an account's changed variables with the replaced keychain entries queued for
    /// deletion. If saving fails, the account goes back to `old` and nothing stays queued.
    fn save_or_roll_back(
        &self,
        inner: &mut MutexGuard<'_, Inner>,
        old: ProviderInstance,
        updated: &ProviderInstance,
        replaced: &[crate::env_secrets::EnvSecretKey],
    ) -> Result<(), HubError> {
        // Invalidate the old credentials' baselines in the same write as the generation.
        let account = old.instance_id.fold_key();
        let watermarks = (old.credential_generation != updated.credential_generation)
            .then(|| inner.state.claude_cost_totals.remove(&account))
            .flatten();
        inner
            .state
            .pending_secret_deletes
            .extend(replaced.iter().cloned());
        if let Err(e) = self.save(inner) {
            if let Some(watermarks) = watermarks {
                inner.state.claude_cost_totals.insert(account, watermarks);
            }
            if let Some(i) = inner.state.registry.get_mut(old.instance_id.as_str()) {
                *i = old;
            }
            for key in replaced {
                inner.state.pending_secret_deletes.remove(key);
            }
            return Err(e);
        }
        Ok(())
    }

    /// After an account's variables changed: queue and delete replaced keychain entries, stop
    /// work still running with the old credentials, save and tell listeners (names only).
    fn finish_env_change(
        &self,
        inner: &mut MutexGuard<'_, Inner>,
        updated: &ProviderInstance,
        replaced: Vec<crate::env_secrets::EnvSecretKey>,
        credentials_change: bool,
        now: i64,
    ) -> Result<Value, HubError> {
        inner.state.pending_secret_deletes.extend(replaced);
        self.retry_secret_deletes(inner);
        let mut fenced = Vec::new();
        if credentials_change {
            fenced = Self::fence_instance(inner, updated.instance_id.as_str());
            inner
                .state
                .usage_mut(updated)
                .reauth(updated.credential_generation);
        } else {
            inner.state.usage_mut(updated).probe_supported = None;
        }
        self.save(inner)?;
        let status = inner.state.account_status(updated, now);
        let mut events = vec![ProviderEvent::new(
            ev::ACCOUNT_UPDATED,
            json!({
                "provider_instance_id": updated.instance_id,
                "status": status,
                "accountId": updated.instance_id,
                "displayName": updated.display_name,
                "accentColor": updated.accent_color,
                "enabled": updated.enabled,
                "configGeneration": updated.config_generation,
            }),
        )
        .tag(ev::TAG_INSTANCE, updated.instance_id.as_str())];
        if credentials_change {
            events.push(
                ProviderEvent::new(
                    ev::CREDENTIAL_REPLACED,
                    json!({"provider_instance_id": updated.instance_id, "status": status, "accountId": updated.instance_id, "credentialGeneration": updated.credential_generation, "fencedWorkflows": fenced}),
                )
                .tag(ev::TAG_INSTANCE, updated.instance_id.as_str()),
            );
        }
        events.push(
            inner
                .state
                .account_event(ev::QUOTA_UPDATED, updated, now, json!({})),
        );
        self.emit(events);
        let mut view = self.instance_view(updated);
        if let Some(o) = view.as_object_mut() {
            o.insert("status".into(), json!(status));
        }
        Ok(view)
    }

    /// Signs one account out: close admission, fence its attempts, clear credentials and the
    /// private profile. Other accounts are untouched. Faulted cleanup is retryable.
    pub fn sign_out(&self, id: &str) -> Result<Value, HubError> {
        let now = self.now();
        let mut inner = self.lock();
        let gen = {
            let i = inner.state.registry.live_mut(id)?;
            i.state = InstanceState::SignOutPending;
            i.credential = None;
            i.credential_generation += 1;
            i.config_generation += 1;
            i.credential_generation
        };
        let fenced = Self::fence_instance(&mut inner, id);
        let inst = inner.state.registry.live(id)?.clone();
        inner
            .state
            .claude_cost_totals
            .remove(&inst.instance_id.fold_key());
        inner.state.usage_mut(&inst).reauth(gen);
        let cleaned = self.layout.purge(&inst.instance_id).and_then(|()| {
            self.layout
                .ensure(&inst.instance_id, &inst.driver)
                .map(|_| ())
        });
        {
            let i = inner.state.registry.live_mut(id)?;
            match &cleaned {
                Ok(()) => {
                    i.state = InstanceState::AuthRequired;
                    i.pending_cleanup = false;
                }
                Err(_) => i.pending_cleanup = true,
            }
        }
        self.save(&inner)?;
        let inst = inner.state.registry.live(id)?.clone();
        self.emit(vec![
            ProviderEvent::new(
                ev::ACCOUNT_SIGNED_OUT,
                json!({"provider_instance_id": inst.instance_id, "status": "signed_out", "accountId": inst.instance_id, "credentialGeneration": gen, "fencedWorkflows": fenced, "cleanupPending": inst.pending_cleanup}),
            )
            .tag(ev::TAG_INSTANCE, inst.instance_id.as_str()),
            inner.state.account_event(ev::QUOTA_UPDATED, &inst, now, json!({})),
        ]);
        cleaned?;
        Ok(self.instance_view(&inst))
    }

    /// `provider.account.status`: registry view, usage, quiet health and capabilities.
    pub fn status(&self, id: &str) -> Result<Value, HubError> {
        let (inst, ctx) = {
            let inner = self.lock();
            let inst = inner.state.registry.live(id)?.clone();
            let ctx = self.quiet_context(&inst);
            (inst, ctx)
        };
        let driver = self.factory.driver(&inst);
        let (health, caps): (Option<HealthReport>, Option<Capabilities>) = match &ctx {
            Ok(ctx) => (Some(driver.health(ctx)), Some(driver.capabilities(ctx))),
            Err(_) => (None, None),
        };
        let inner = self.lock();
        let now = self.now();
        let usage = self.usage_view(&inner.state, &inst, now);
        Ok(json!({
            "account": self.instance_view(&inst),
            "status": inner.state.account_status(&inst, now),
            "usage": usage,
            "health": health,
            "capabilities": caps,
            "context_error": ctx.err().map(|e| e.message),
            "isolation": {
                "profile_dir": self.layout.instance_dir(&inst.instance_id),
                "env_keys": self.context(&inst).map(|c| c.env.vars().keys().cloned().collect::<Vec<_>>()).unwrap_or_default(),
            },
        }))
    }

    // ----------------------------------------------------------------- usage (D3-3)

    fn usage_view(&self, st: &HubState, inst: &ProviderInstance, now: i64) -> Value {
        let empty = UsageState::new(inst.credential_generation);
        let u = st.usage.get(&inst.instance_id.fold_key()).unwrap_or(&empty);
        let windows: Vec<Value> = u
            .all_windows(&inst.plan_limits, now)
            .into_iter()
            .map(|w: UsageWindow| {
                let badge = w.provenance.badge();
                let mut v = json!(w);
                if let Some(o) = v.as_object_mut() {
                    o.insert("badge".into(), json!(badge));
                }
                v
            })
            .collect();
        let (live, passive, cap) = u.meters(&inst.plan_limits, now);
        let payload = st.account_payload(inst, now);
        json!({
            "instance_id": inst.instance_id,
            "status": st.account_status(inst, now),
            "credential_generation": u.credential_generation,
            "enabled": inst.enabled,
            "check_enabled": inst.enabled && inst.state == InstanceState::Active,
            "checked_at_ms": u.last_checked_ms.max(u.passive_observed_ms),
            "last_success_ms": u.last_success_ms,
            "stale": u.stale,
            "stale_reason": u.stale_reason,
            "renewal": u.renewal,
            // An account that cannot run says so (and why) instead of any older reason; a
            // signed-out account says it needs sign-in even before a usage check noticed.
            "unavailable": match u.cannot_run_at(now) {
                Some(code) => json!({"reason": "cannot_run", "code": code}),
                None if inst.state == InstanceState::AuthRequired => {
                    json!(Unavailability::AuthRequired)
                }
                None => json!(u.unavailable),
            },
            "probe_supported": u.probe_supported,
            // The harness hides Tamma's own tools from the model (#677).
            "tools_hidden": u.tools_hidden.reason.map(|reason| json!({
                "reason": reason,
                "since_ms": u.tools_hidden.since_ms,
            })),
            "windows": windows,
            "hard_block": u.hard_block,
            "rejected_windows": u
                .rejected_windows
                .values()
                .filter(|r| r.resets_at_ms.is_none_or(|t| t > now))
                .collect::<Vec<_>>(),
            "circuit_open_until_ms": u.circuit_open_until(now),
            "reset_credits": u.reset_credits,
            "zero_spend_cap": u.zero_spend_cap,
            "runtime": u.runtime,
            "live": live,
            "passive": passive,
            "plan_cap": cap.map(|(used, cap, unit)| json!({"used": used, "cap": cap, "unit": unit})),
            "limits": crate::limits::status(u, &inst.plan_limits, now),
            "projection": payload,
        })
    }

    /// `provider.quota.snapshot`.
    pub fn quota_snapshot(&self, id: Option<&str>) -> Result<Value, HubError> {
        let inner = self.lock();
        let now = self.now();
        let accounts: Vec<Value> = match id {
            Some(id) => vec![self.usage_view(&inner.state, inner.state.registry.live(id)?, now)],
            None => inner
                .state
                .registry
                .list(false)
                .into_iter()
                .map(|i| self.usage_view(&inner.state, i, now))
                .collect(),
        };
        Ok(json!({"accounts": accounts}))
    }

    /// `provider.limits`: every account's limits — state, used share, binding window, reset
    /// time and how sure that time is. Metadata only (no credentials, no message text).
    pub fn limits_view(&self) -> Value {
        self.limits_view_for(None)
    }

    /// One account's health for the person ([`crate::health`]): its issue, when an `out`
    /// account comes back, and the first ready account ranked after it, which takes its work
    /// meanwhile. `None` for an unknown or removed account. Takes the hub lock: never call it
    /// from the event sink.
    pub fn account_health(&self, id: &str) -> Option<crate::health::AccountHealth> {
        let inner = self.lock();
        let now = self.now();
        let st = &inner.state;
        let inst = st.registry.live(id).ok()?;
        let issue = st.health_issue(inst, now);
        let resets_at_ms = (issue == Some(crate::health::HealthIssue::Out))
            .then(|| {
                let empty = UsageState::new(inst.credential_generation);
                let u = st.usage.get(&inst.instance_id.fold_key()).unwrap_or(&empty);
                crate::limits::status(u, &inst.plan_limits, now).resets_at_ms
            })
            .flatten();
        // Why an account can't run (e.g. `billing_past_due`), so the chat names it.
        let code = (issue == Some(crate::health::HealthIssue::CannotRun))
            .then(|| {
                st.usage
                    .get(&inst.instance_id.fold_key())
                    .and_then(|u| u.cannot_run_at(now).map(str::to_owned))
            })
            .flatten();
        Some(crate::health::AccountHealth {
            account: named_account(inst),
            enabled: inst.enabled,
            issue,
            code,
            resets_at_ms,
            // Tamma keeps using an account that hides its tools: nothing takes its work.
            fallback: issue
                .filter(|i| i.blocks_work())
                .and_then(|_| st.ready_fallback(inst, now)),
        })
    }

    /// [`ProviderHub::limits_view`] scoped to the project's own and shared rankings, plus
    /// enabled unranked accounts. Accounts ranked exclusively for other projects are hidden.
    pub fn limits_view_for(&self, project: Option<&str>) -> Value {
        let inner = self.lock();
        let now = self.now();
        let ranked = inner.state.account_rankings(project);
        let accounts: Vec<Value> = inner
            .state
            .registry
            .list(false)
            .into_iter()
            .filter_map(|inst| {
                let in_fallback_list = account_visibility(inst, &ranked, project)?;
                let empty = UsageState::new(inst.credential_generation);
                let u = inner
                    .state
                    .usage
                    .get(&inst.instance_id.fold_key())
                    .unwrap_or(&empty);
                let s = crate::limits::status(u, &inst.plan_limits, now);
                Some(json!({
                    "accountId": inst.instance_id,
                    "account": account_label(inst),
                    "provider": inst.driver.display_provider(),
                    "driver": inst.driver.wire(),
                    "inFallbackList": in_fallback_list,
                    "canRun": account_can_run(&inner.state, inst, now),
                    "state": s.state,
                    "usedPct": s.used_pct.map(f64::round),
                    "window": s.window,
                    "resetsAt": s.resets_at_ms.map(rfc3339),
                    "resetsAtMs": s.resets_at_ms,
                    "resetSource": s.source,
                    "checkedAt": s.checked_at_ms.map(rfc3339),
                    "stale": s.stale,
                    "canAutoCheck": s.can_auto_check,
                }))
            })
            .collect();
        json!({
            "now": rfc3339(now),
            "nearlyUsedUpPct": crate::limits::NEAR_PCT,
            "accounts": accounts,
        })
    }

    /// Model metadata for the same accounts as [`ProviderHub::limits_view_for`].
    /// Refresh failures are reported on the affected account. The account scope is
    /// checked again after discovery because a ranking can change while a probe is out.
    pub fn models_view_for(
        &self,
        project: Option<&str>,
        account_id: Option<&str>,
        provider: Option<&str>,
        refresh: bool,
    ) -> Value {
        let matches = |inst: &ProviderInstance| {
            account_id.is_none_or(|id| inst.instance_id.as_str().eq_ignore_ascii_case(id))
                && provider.is_none_or(|p| {
                    inst.driver.display_provider().eq_ignore_ascii_case(p)
                        || inst.driver.wire().eq_ignore_ascii_case(p)
                })
        };
        let mut failed = BTreeMap::new();
        if refresh {
            let targets: Vec<_> = {
                let inner = self.lock();
                let ranked = inner.state.account_rankings(project);
                inner
                    .state
                    .registry
                    .list(false)
                    .into_iter()
                    .filter(|inst| {
                        inst.enabled
                            && inst.state == InstanceState::Active
                            && matches(inst)
                            && account_visibility(inst, &ranked, project).is_some()
                    })
                    .map(|inst| (inst.instance_id.clone(), inst.instance_nonce.clone()))
                    .collect()
            };
            for (id, nonce) in targets {
                if self
                    .refresh_account_models(id.as_str(), Some((project, &nonce)))
                    .is_err()
                {
                    failed.insert(id, nonce);
                }
            }
        }
        let inner = self.lock();
        let ranked = inner.state.account_rankings(project);
        let accounts: Vec<_> = inner
            .state
            .registry
            .list(false)
            .into_iter()
            .filter(|inst| matches(inst))
            .filter_map(|inst| {
                let in_fallback_list = account_visibility(inst, &ranked, project)?;
                let refresh_failed = inst.enabled
                    && inst.state == InstanceState::Active
                    && failed.get(&inst.instance_id) == Some(&inst.instance_nonce);
                let mut models: Vec<_> = inst
                    .models
                    .iter()
                    .map(String::as_str)
                    .filter(|m| safe_model_metadata(m))
                    .collect();
                let use_builtin = refresh_failed && models.is_empty();
                if use_builtin {
                    models.extend_from_slice(known_models(&inst.driver));
                }
                let discovery_error = if refresh_failed {
                    Some("the models could not be refreshed".to_owned())
                } else {
                    inst.discovery_error.as_deref().map(|detail| {
                        if contains_location(detail) {
                            "the models could not be refreshed".to_owned()
                        } else {
                            tamma_core::redact::sanitize(detail, 128)
                        }
                    })
                };
                Some(json!({
                    "accountId": inst.instance_id,
                    "account": account_label(inst),
                    "provider": inst.driver.display_provider(),
                    "driver": inst.driver.wire(),
                    "canRun": account_can_run(&inner.state, inst, self.now()),
                    "inFallbackList": in_fallback_list,
                    "models": models,
                    "defaultModel": inst.default_model.as_deref().filter(|m| safe_model_metadata(m)),
                    "customModels": inst.custom_models.iter().filter(|m| safe_model_metadata(m)).collect::<Vec<_>>(),
                    "catalogBuiltin": inst.catalog_builtin || use_builtin,
                    "discoveredAt": inst.discovered_at_ms.map(rfc3339),
                    "discoveryError": discovery_error,
                }))
            })
            .collect();
        json!({"now": rfc3339(self.now()), "refreshed": refresh, "accounts": accounts})
    }

    /// `provider.limits.try_again`: the person asks whether an out-of-usage account is back.
    ///
    /// * A quiet usage read answers when the account has one (no lock-out: it costs nothing).
    /// * An API account (HTTP) gets ONE tiny request through the normal governed turn path —
    ///   budget reservation, usage and cost recording, streamed — on that account only.
    /// * A CLI or agent tool gets no synthetic turn at all: its block lets the next piece of
    ///   work through once (`manual_pass`), and the caller resumes the oldest work waiting on
    ///   it through the normal path (`status: "next_task"`). That work, the person's own, is
    ///   the check; if it hits the limit again the account waits again.
    ///
    /// The request and next-task paths run at most once a minute per account.
    pub fn limit_try_again(&self, id: &str) -> Result<Value, HubError> {
        let gap = crate::limits::MANUAL_TRY_GAP_MS;
        let (inst, quiet) = {
            let inner = self.lock();
            let inst = inner.state.registry.live(id)?.clone();
            if !inst.enabled || inst.state != InstanceState::Active {
                return Err(HubError::conflict(
                    "this account is signed out or turned off; sign in or turn it on first",
                ));
            }
            let quiet = inner
                .state
                .usage
                .get(&inst.instance_id.fold_key())
                .is_none_or(|u| u.probe_supported != Some(false));
            (inst, quiet)
        };
        let account = inst.instance_id.to_string();
        self.person_checks(&account)?;
        if quiet {
            let v = self.probe_with(&account, true)?;
            // The read turned out to be unsupported: fall through to the next way to check.
            if v["usage"]["probe_supported"] != false {
                // A read that could not be made (network, sign-in, another check in flight)
                // says nothing about the limit.
                let unreadable = v["applied"].is_null()
                    || matches!(
                        v["usage"]["unavailable"]["reason"].as_str(),
                        Some("probe_failed" | "auth_required" | "cannot_run")
                    );
                let out = v["usage"]["limits"]["state"] == "out";
                return Ok(json!({
                    "status": if unreadable { "failed" } else if out { "still_out" } else { "back" },
                    "method": "usage_read",
                    "limits": v["usage"]["limits"],
                }));
            }
        }
        let probe_id = format!("limits-try-{}", inst.instance_id.fold_key());
        let http = matches!(
            inst.driver.family(),
            crate::ids::DriverFamily::ApiKey | crate::ids::DriverFamily::LocalInference
        );
        let model = inst
            .default_model
            .clone()
            .or_else(|| inst.models.first().cloned())
            .unwrap_or_default();
        if http && model.is_empty() {
            return Ok(json!({"status": "failed", "reason": "no_model",
                "message": "Choose a default model for this account first."}));
        }
        {
            let mut guard = self.lock();
            let inner = &mut *guard;
            let now = self.now();
            // Still the same account the check started for (not removed and added again, and
            // not signed in again meanwhile).
            if !inner
                .state
                .same_account(&account, inst.credential_generation, &inst.instance_nonce)
            {
                return Err(account_changed());
            }
            let current = inner.state.registry.live(&account)?.clone();
            let u = inner.state.usage_mut(&current);
            if let Some(last) = u.last_manual_try_ms.filter(|t| now - t < gap) {
                return Ok(json!({"status": "too_soon", "retryAfterMs": last + gap - now}));
            }
            u.last_manual_try_ms = Some(now);
            let Some(block) = u.hard_block.as_mut() else {
                self.save(inner)?;
                return Ok(json!({"status": "back", "method": "not_blocked"}));
            };
            // A CLI or agent tool: the caller picks the waiting work and grants it the pass
            // ([`ProviderHub::grant_try_pass`]). An API account: the pass is for this check
            // only, so no other turn can take it.
            if http {
                block.manual_pass_for = Some(probe_id.clone());
            }
            self.save(inner)?;
        }
        if !http {
            return Ok(json!({"status": "next_task", "method": "waiting_work"}));
        }
        // An API account: one tiny request, governed and recorded like any turn.
        let mut spec: TurnSpec = serde_json::from_value(json!({
            "workflow_id": probe_id,
            "input": "This is a quick availability check. Reply with the single word: ok",
            "task": "Availability check",
            "max_output_tokens": 16,
            "model": {"instance_id": account, "model": model},
        }))
        .map_err(|e| HubError::internal(format!("try again spec: {e}")))?;
        spec.ephemeral = true;
        spec.strict_pin = true;
        let exec = TurnExecutionContext::default();
        let v = self.run_turn_streaming(spec, &exec);
        // Whatever happened, the pass is spent.
        let now = self.now();
        let limits = {
            let mut guard = self.lock();
            let inner = &mut *guard;
            if !inner
                .state
                .same_account(&account, inst.credential_generation, &inst.instance_nonce)
            {
                return Err(account_changed());
            }
            let current = inner.state.registry.live(&account)?.clone();
            let u = inner.state.usage_mut(&current);
            if let Some(b) = u.hard_block.as_mut() {
                if b.manual_pass_for.as_deref() == Some(probe_id.as_str()) {
                    b.manual_pass_for = None;
                }
            }
            let limits = crate::limits::status(u, &current.plan_limits, now);
            self.save(inner)?;
            limits
        };
        let status = match &v {
            Ok(r) if r["status"] == "completed" => "back",
            Ok(r) if r["error"]["kind"] == "quota_exhausted" || r["status"] == "suspended" => {
                "still_out"
            }
            _ => "failed",
        };
        let reason = match &v {
            Err(e) => Some(tamma_core::redact::sanitize(&e.message, 300)),
            Ok(r) if status == "failed" => r["error"]["kind"].as_str().map(str::to_owned),
            Ok(_) => None,
        };
        Ok(json!({"status": status, "method": "small_request", "limits": limits, "reason": reason}))
    }

    /// Try again on a CLI or agent tool: lets ONE turn of `work` (a run's workflow id or a
    /// thread id; `None` = whichever task comes next) through this out-of-usage account. The
    /// pass is spent when that turn is sent.
    pub fn grant_try_pass(&self, id: &str, work: Option<&str>) -> Result<(), HubError> {
        let mut guard = self.lock();
        let inner = &mut *guard;
        let current = inner.state.registry.live(id)?.clone();
        if let Some(b) = inner.state.usage_mut(&current).hard_block.as_mut() {
            b.manual_pass_for = Some(work.unwrap_or(crate::usage::ANY_WORK).to_owned());
            self.save(inner)?;
        }
        Ok(())
    }

    /// Whether work waiting on these accounts (a suspension's `waiting_on`) may try again now:
    /// one of them can run — no limit holds it back, or routing will try it once now
    /// ([`crate::usage::HardBlock::recovery_trial_due`]). Unknown, removed, signed-out or disabled
    /// accounts never count. Call after [`ProviderHub::recheck_stale`] so readings are fresh.
    pub fn ready_to_resume(&self, accounts: &[String]) -> bool {
        let inner = self.lock();
        let now = self.now();
        accounts.iter().any(|id| {
            let Some(inst) = inner.state.registry.get(id) else {
                return false;
            };
            if !inst.enabled || inst.state != InstanceState::Active {
                return false;
            }
            let Some(u) = inner.state.usage.get(&inst.instance_id.fold_key()) else {
                return true;
            };
            if u.circuit_open_until(now).is_some() {
                return false;
            }
            match &u.hard_block {
                None => true,
                Some(b) => b.recovery_trial_due(u.probe_supported, now),
            }
        })
    }

    /// Re-checks every account whose "out" or "nearly used up" reading is stale or whose reset
    /// time has passed, through its quiet usage read, at most once per
    /// [`crate::limits::RECHECK_MIN_GAP_MS`] per account. Accounts with no quiet read are
    /// re-checked by routing's recovery trial instead. Returns the accounts that came back.
    pub fn recheck_stale(&self) -> Vec<String> {
        self.recheck_stale_where(true)
    }

    /// [`Self::recheck_stale`] using only plain account reads: an account whose usage probe
    /// starts the model (and may spend quota) is left for later. For background re-checks
    /// before the person has finished the automation tutorial.
    pub fn recheck_stale_without_model(&self) -> Vec<String> {
        self.recheck_stale_where(false)
    }

    fn recheck_stale_where(&self, model_probes: bool) -> Vec<String> {
        let due: Vec<String> = {
            let mut guard = self.lock();
            let inner = &mut *guard;
            let now = self.now();
            let mut due = Vec::new();
            for inst in inner.state.registry.list(false) {
                if !inst.enabled || inst.state != InstanceState::Active {
                    continue;
                }
                let key = inst.instance_id.fold_key();
                let Some(u) = inner.state.usage.get(&key) else {
                    continue;
                };
                if u.probe_supported != Some(false)
                    && !inner.probing.contains(&key)
                    && crate::limits::recheck_due(u, &inst.plan_limits, now)
                    && (model_probes || !self.factory.driver(inst).probe_runs_model())
                {
                    due.push((key, inst.instance_id.to_string()));
                }
            }
            for (key, _) in &due {
                if let Some(u) = inner.state.usage.get_mut(key) {
                    u.last_recheck_ms = Some(now);
                }
            }
            if !due.is_empty() {
                if let Err(e) = self.save(inner) {
                    tracing::warn!(error = %e, "could not save limit re-check times");
                }
            }
            due.into_iter().map(|(_, id)| id).collect()
        };
        let mut back = Vec::new();
        for id in due {
            match self.probe(&id) {
                Ok(v) if v["recovered"] == true => back.push(id),
                Ok(_) => {}
                Err(e) => tracing::debug!(account = %id, error = %e, "limit re-check failed"),
            }
        }
        back
    }

    /// Reads, quietly, the limits of each fallback account in this turn's ranking that Tamma
    /// has never read, before the turn can go to it: an account that is already out is then
    /// skipped instead of tried. Only a plain account read (never one that starts the model and
    /// may spend quota), at most once per [`crate::limits::RECHECK_MIN_GAP_MS`] per account.
    fn read_unread_fallback_limits(
        &self,
        req: &RoutingRequest,
        fallback: Option<&ProviderChain>,
        strict: bool,
    ) {
        let due: Vec<String> = {
            let mut guard = self.lock();
            let inner = &mut *guard;
            let now = self.now();
            let Ok(chain) = inner
                .state
                .resolve_turn_chain(req, fallback, &[], &[], strict)
            else {
                return;
            };
            let mut due: Vec<ProviderInstance> = Vec::new();
            for entry in chain.entries.iter().skip(1) {
                let Some(inst) = inner.state.registry.get(&entry.instance_id) else {
                    continue;
                };
                let key = inst.instance_id.fold_key();
                let unread = inner.state.usage.get(&key).is_none_or(|u| {
                    u.last_checked_ms.is_none()
                        && u.probe_supported != Some(false)
                        && u.last_recheck_ms
                            .is_none_or(|t| now - t >= crate::limits::RECHECK_MIN_GAP_MS)
                });
                if inst.enabled
                    && inst.state == InstanceState::Active
                    && unread
                    && !inner.probing.contains(&key)
                    && !self.factory.driver(inst).probe_runs_model()
                    && !due.iter().any(|d| d.instance_id == inst.instance_id)
                {
                    due.push(inst.clone());
                }
            }
            for inst in &due {
                inner.state.usage_mut(inst).last_recheck_ms = Some(now);
            }
            if !due.is_empty() {
                if let Err(e) = self.save(inner) {
                    tracing::warn!(error = %e, "could not save limit read times");
                }
            }
            due.into_iter().map(|i| i.instance_id.to_string()).collect()
        };
        for id in due {
            if let Err(e) = self.probe(&id) {
                tracing::debug!(account = %id, error = %e, "limit read before first use failed");
            }
        }
    }

    /// `provider.quota.probe`: one quiet Tier-1 probe, reduced and projected. A verified
    /// recovery switches idle fallback workflows back at this safe boundary.
    pub fn probe(&self, id: &str) -> Result<Value, HubError> {
        self.probe_with(id, false)
    }

    /// [`Self::probe`] the person asked for: an account set aside for its approvals is tried
    /// again on the next turn, which sets it aside again if nothing changed.
    pub fn probe_for_person(&self, id: &str) -> Result<Value, HubError> {
        self.person_checks(id)?;
        self.probe(id)
    }

    fn person_checks(&self, id: &str) -> Result<(), HubError> {
        let now = self.now();
        let mut inner = self.lock();
        let inst = inner.state.registry.live(id)?.clone();
        let usage = inner.state.usage_mut(&inst);
        if !usage
            .cannot_run
            .as_deref()
            .is_some_and(crate::driver::is_approvals_refusal)
        {
            return Ok(());
        }
        usage.set_cannot_run(None, now);
        let event = inner
            .state
            .account_event(ev::QUOTA_UPDATED, &inst, now, json!({}));
        drop(inner);
        self.emit(vec![event]);
        Ok(())
    }

    /// [`Self::probe`]; `fresh` (Try again) skips any reading the tool cached.
    fn probe_with(&self, id: &str, fresh: bool) -> Result<Value, HubError> {
        let (inst, ctx) = {
            let mut inner = self.lock();
            let inst = inner.state.registry.live(id)?.clone();
            let key = inst.instance_id.fold_key();
            if inst.state != InstanceState::Active || inner.probing.contains(&key) {
                return Ok(
                    json!({"applied": null, "recovered": false, "usage": self.usage_view(&inner.state, &inst, self.now())}),
                );
            }
            let ctx = self.context(&inst)?;
            inner.probing.insert(key);
            (inst, ctx)
        };
        // Drivers stamp a reading when it arrives, but it may describe usage from before a
        // quota error seen meanwhile. Date it no later than the probe's start, so a reading
        // older than that error can never clear the block it caused.
        let probe_started_at = self.now();
        let driver = self.factory.driver(&inst);
        let result = if fresh {
            driver.probe_usage_fresh(&ctx)
        } else {
            driver.probe_usage(&ctx)
        }
        .map(|mut snap| {
            snap.checked_at_ms = snap.checked_at_ms.min(probe_started_at);
            if snap.renewal.is_none() {
                snap.renewal = self.plan_renewal(&inst, self.now());
            }
            snap
        });
        let tool = driver.installed_tool(&ctx);
        let now = self.now();
        let mut inner = self.lock();
        let inner = &mut *inner;
        inner.probing.remove(&inst.instance_id.fold_key());
        let current = inner.state.registry.live(id)?.clone();
        let gen = inst.credential_generation;
        if gen != current.credential_generation
            || inst.config != current.config
            || inst.env != current.env
            || inst.account_home != current.account_home
            || inst.enabled != current.enabled
            || current.state != InstanceState::Active
        {
            return Ok(
                json!({"applied": null, "recovered": false, "usage": self.usage_view(&inner.state, &current, now)}),
            );
        }
        let mut events = Vec::new();
        let mut apply = None;
        let mut recovered = false;
        let mut reset = None;
        // The probe got as far as the tool (whatever it answered): the account can run again,
        // e.g. after agy was downgraded. A refusal records its reason below.
        // An unsupported check never ran the tool, so it says nothing either way. Some refusals
        // stay: a usage read can work while the tool still refuses every turn.
        if !matches!(&result, Err(e) if matches!(e.kind, ErrorKind::CannotRun | ErrorKind::Unsupported))
            && !inner
                .state
                .usage_mut(&current)
                .stays_set_aside(tool.as_deref())
        {
            inner.state.usage_mut(&current).cannot_run = None;
        }
        match result {
            Ok(snap) => {
                let full = snap.full;
                let listed: Vec<String> = snap.reset_credits.iter().map(|c| c.id.clone()).collect();
                let (a, effects) = inner.state.usage_mut(&current).apply_probe(snap, gen)?;
                apply = Some(a);
                if full && a == ProbeApply::Accepted {
                    for cmd in
                        inner
                            .state
                            .credits
                            .reconcile(&current.instance_id.fold_key(), &listed, now)
                    {
                        if let Some(r) = inner.state.credits.get(&cmd) {
                            events.push(
                                ProviderEvent::new(ev::CREDIT_REDEEMED, json!({"accountId": r.instance_id, "creditId": r.credit_id, "commandId": r.command_id, "status": r.status, "reconciled": true}))
                                    .tag(ev::TAG_INSTANCE, r.instance_id.clone()),
                            );
                        }
                    }
                }
                recovered = effects.recovered;
                reset = effects
                    .reset
                    .map(|how| (how, effects.reset_window.clone(), effects.expected_reset_ms));
            }
            Err(e) => match e.kind {
                ErrorKind::Unsupported => {
                    let usage = inner.state.usage_mut(&current);
                    usage.last_checked_ms = Some(now);
                    usage.probe_unsupported();
                }
                ErrorKind::CannotRun => {
                    inner.state.usage_mut(&current).last_checked_ms = Some(now);
                    self.set_aside(inner, &current, &e, now);
                }
                ErrorKind::AuthExpired => {
                    inner.seen_signed_in.remove(&current.instance_id.fold_key());
                    inner.state.usage_mut(&current).last_checked_ms = Some(now);
                    inner.state.usage_mut(&current).auth_required();
                    if let Ok(i) = inner.state.registry.live_mut(id) {
                        i.state = InstanceState::AuthRequired;
                    }
                }
                _ if e.is_token_lapsed() => inner
                    .state
                    .usage_mut(&current)
                    .probe_token_lapsed(gen, &e.message, now),
                _ => inner
                    .state
                    .usage_mut(&current)
                    .probe_failed(gen, &e.message, now),
            },
        }
        if recovered {
            events.extend(self.switch_back_idle(inner, &current, now));
        } else {
            events.extend(inner.state.account_update(id, now));
        }
        events.extend(inner.state.limit_notices(&current, reset, recovered, now));
        self.save(inner)?;
        let view = self.usage_view(&inner.state, inner.state.registry.live(id)?, now);
        self.emit(events);
        Ok(json!({"applied": apply, "recovered": recovered, "usage": view}))
    }

    /// After a verified recovery of `inst`, re-evaluates every idle fallback workflow at this
    /// safe boundary. The first switch-back is announced as `PROVIDER.QUOTA.RECOVERED` with
    /// `switchedFrom`; in-flight workflows switch back at their next turn boundary.
    fn switch_back_idle(
        &self,
        inner: &mut Inner,
        inst: &ProviderInstance,
        now: i64,
    ) -> Vec<ProviderEvent> {
        let mut events = Vec::new();
        let candidates: Vec<WorkflowRoute> = inner
            .state
            .routes
            .values()
            .filter(|r| {
                r.via_failover
                    && !inner.attempts.in_flight(&r.workflow_id)
                    && r.current.as_ref().is_some_and(|c| {
                        !c.instance_id
                            .eq_ignore_ascii_case(inst.instance_id.as_str())
                    })
            })
            .cloned()
            .collect();
        let mut announced = false;
        let none = BTreeSet::new();
        for r in candidates {
            let inp = EpisodeInput {
                review_authors: &r.review_authors,
                review_author_models: &r.review_author_models,
                fallback: None,
                workflow_id: &r.workflow_id,
                request: &r.request,
                task: &r.task,
                project_id: r.project_id.as_deref(),
                input_tokens: 0,
                max_output_tokens: None,
                budget_excluded: &none,
                manual: None,
                start_at: None,
                unenforcing: None,
                pin: None,
                offer_switch: false,
                accepted: None,
                strict: false,
            };
            let Ok(e) = inner.state.episode(now, &inp) else {
                continue;
            };
            let back_to_inst = matches!(&e.outcome, Outcome::Switched(s)
                if s.reason == Some(SwitchReason::Recovered)
                    && s.to.as_ref().is_some_and(|t| t.instance_id.eq_ignore_ascii_case(inst.instance_id.as_str())));
            events.extend(
                inner
                    .state
                    .episode_events(&e, now, back_to_inst && !announced),
            );
            announced |= back_to_inst;
        }
        if !announced {
            if let Some(i) = inner.state.registry.get(inst.instance_id.as_str()) {
                events.push(
                    inner
                        .state
                        .account_event(ev::QUOTA_RECOVERED, i, now, json!({})),
                );
            }
        }
        events
    }

    /// `provider.quota.redeem`: explicit, idempotent reset-credit redemption.
    pub fn redeem(&self, spec: RedeemSpec) -> Result<Value, HubError> {
        uuid::Uuid::parse_str(&spec.command_id)
            .map_err(|_| HubError::invalid("command_id must be a UUID"))?;
        let now = self.now();
        let (inst, ctx) = {
            let mut inner = self.lock();
            if let Some(prev) = inner.state.credits.get(&spec.command_id).cloned() {
                let same = prev.instance_id.eq_ignore_ascii_case(&spec.instance_id)
                    && prev.credit_id == spec.credit_id
                    && prev.window_id == spec.window_id;
                if !same {
                    return Err(HubError::new(
                        tamma_core::ErrorCode::CommandIdReuse,
                        "command_id was already used for a different redemption",
                    ));
                }
                return Ok(json!({"redemption": prev, "replayed": true}));
            }
            let inst = inner.state.registry.live(&spec.instance_id)?.clone();
            let fold = inst.instance_id.fold_key();
            let mut record = Redemption {
                command_id: spec.command_id.clone(),
                instance_id: inst.instance_id.to_string(),
                credit_id: spec.credit_id.clone(),
                window_id: spec.window_id.clone(),
                credential_generation: inst.credential_generation,
                status: RedemptionStatus::Uncertain,
                dispatched: false,
                requested_at_ms: now,
                resolved_at_ms: Some(now),
                detail: None,
            };
            if let Some(blocking) = inner
                .state
                .credits
                .blocking(&fold, &spec.credit_id)
                .cloned()
            {
                record.status = if blocking.status == RedemptionStatus::Uncertain {
                    RedemptionStatus::Uncertain
                } else {
                    RedemptionStatus::AlreadyRedeemed
                };
                record.detail = Some(format!(
                    "credit already handled by command {}",
                    blocking.command_id
                ));
                inner.state.credits.insert(record.clone());
                self.save(&inner)?;
                return Ok(json!({"redemption": record, "replayed": false}));
            }
            let listed = inner.state.usage.get(&fold).and_then(|u| {
                u.reset_credits
                    .iter()
                    .find(|c| c.id == spec.credit_id)
                    .cloned()
            });
            let valid = listed.filter(|c| c.expires_at_ms.is_none_or(|x| x > now));
            if valid.is_none() {
                record.status = RedemptionStatus::NoCredit;
                record.detail = Some(
                    "credit is not among the displayed, unexpired reset credits; probe first"
                        .into(),
                );
                inner.state.credits.insert(record.clone());
                self.save(&inner)?;
                return Ok(json!({"redemption": record, "replayed": false}));
            }
            // Durable intent before dispatch: a competing request now sees `Uncertain`.
            record.dispatched = true;
            record.resolved_at_ms = None;
            inner.state.credits.insert(record);
            self.save(&inner)?;
            let ctx = self.context(&inst)?;
            (inst, ctx)
        };
        let result = self.factory.driver(&inst).redeem_reset_credit(
            &ctx,
            &spec.credit_id,
            spec.window_id.as_deref(),
        );
        let now = self.now();
        let record = {
            let mut inner = self.lock();
            let same = inner.state.same_account(
                &spec.instance_id,
                inst.credential_generation,
                &inst.instance_nonce,
            );
            let Some(r) = inner
                .state
                .credits
                .by_command
                .get_mut(&spec.command_id)
                .filter(|r| same && r.credential_generation == inst.credential_generation)
            else {
                // The account was removed (its records with it) or signed in again meanwhile.
                return Err(HubError::conflict(
                    "the account was removed while its credit was being used",
                ));
            };
            match &result {
                Ok(o) => {
                    r.status = match o {
                        RedeemOutcome::Reset => RedemptionStatus::Reset,
                        RedeemOutcome::NothingToReset => RedemptionStatus::NothingToReset,
                        RedeemOutcome::NoCredit => RedemptionStatus::NoCredit,
                        RedeemOutcome::AlreadyRedeemed => RedemptionStatus::AlreadyRedeemed,
                    };
                    r.resolved_at_ms = Some(now);
                }
                Err(e) if e.outcome_uncertain || e.kind.is_transient() => {
                    r.status = RedemptionStatus::Uncertain;
                    r.detail = Some(format!(
                        "outcome unknown ({}); will reconcile from the next usage observation",
                        e.message
                    ));
                }
                Err(e) => {
                    r.status = RedemptionStatus::NotApplied;
                    r.resolved_at_ms = Some(now);
                    r.detail = Some(e.message.clone());
                }
            }
            let r = r.clone();
            self.save(&inner)?;
            let ty = if r.status == RedemptionStatus::Uncertain {
                ev::CREDIT_UNCERTAIN
            } else {
                ev::CREDIT_REDEEMED
            };
            self.emit(vec![ProviderEvent::new(
                ty,
                json!({"accountId": r.instance_id, "creditId": r.credit_id, "windowId": r.window_id, "commandId": r.command_id, "status": r.status}),
            )
            .tag(ev::TAG_INSTANCE, r.instance_id.clone())]);
            r
        };
        // Refresh after a confirmed reset (never implicit redemption, just observation).
        let same_account = self
            .lock()
            .state
            .registry
            .live(&spec.instance_id)
            .is_ok_and(|i| i.credential_generation == inst.credential_generation);
        let refresh = if record.status == RedemptionStatus::Reset && same_account {
            self.probe(&spec.instance_id).ok()
        } else {
            None
        };
        Ok(json!({"redemption": record, "replayed": false, "refresh": refresh}))
    }

    // ----------------------------------------------------------------- routing (D3-4)

    /// `provider.routing.chain.set`.
    pub fn set_chain(&self, spec: ChainSetSpec) -> Result<Value, HubError> {
        self.write_chains(|_| Ok(spec), |_, _| {})
    }

    /// Saves the chains `plan` makes from the current state as [`Self::set_chain`] does, after
    /// `also` has changed the same new routing config: planned, changed and saved under one
    /// lock and in one save, so nothing reads or writes the rankings in between.
    fn write_chains(
        &self,
        plan: impl FnOnce(&Inner) -> Result<ChainSetSpec, HubError>,
        also: impl FnOnce(&Inner, &mut crate::chains::ChainConfig),
    ) -> Result<Value, HubError> {
        let mut inner = self.lock();
        let inner = &mut *inner;
        let spec = plan(inner)?;
        let chain_id = spec.chain.id.clone();
        let mut updated = inner.state.chains.clone();
        updated.upsert(
            spec.chain,
            spec.tiers,
            spec.expected_revision,
            &inner.state.registry,
        )?;
        let mut ids = vec![chain_id.clone()];
        for chain in spec.additional_chains {
            if ids.contains(&chain.id) {
                return Err(HubError::invalid("duplicate fallback order"));
            }
            ids.push(chain.id.clone());
            updated.upsert(chain, None, None, &inner.state.registry)?;
        }
        also(inner, &mut updated);
        let revision = updated.revision;
        let previous = std::mem::replace(&mut inner.state.chains, updated);
        if let Err(error) = self.save(inner) {
            inner.state.chains = previous;
            return Err(error);
        }
        let chain = inner.state.chains.chains.get(&chain_id).cloned();
        self.emit(ids.iter().map(|id| ProviderEvent::new(
            ev::CHAIN_UPDATED,
            json!({"chainId": id, "revision": revision, "chain": inner.state.chains.chains.get(id), "tiers": inner.state.chains.tiers}),
        )).collect());
        Ok(json!({"revision": revision, "chain": chain, "tiers": inner.state.chains.tiers}))
    }

    /// `provider.routing.switching.set`: the "When one runs out" settings on every chain and
    /// on role rankings saved later, without touching any chain's accounts, models or role
    /// rules. Saved even before anything is ranked.
    pub fn set_switching(&self, spec: SwitchingSetSpec) -> Result<Value, HubError> {
        let mut inner = self.lock();
        let inner = &mut *inner;
        let mut updated = inner.state.chains.clone();
        let settings = crate::chains::SwitchingSettings {
            mode: spec.mode,
            preemptive_threshold_pct: spec.preemptive_threshold_pct,
            auto_return_on_recovery: spec.auto_return_on_recovery,
        };
        let revision = updated.set_switching(&settings, spec.expected_revision)?;
        let previous = std::mem::replace(&mut inner.state.chains, updated);
        if let Err(error) = self.save(inner) {
            inner.state.chains = previous;
            return Err(error);
        }
        self.emit(inner.state.chains.chains.keys().map(|id| ProviderEvent::new(
            ev::CHAIN_UPDATED,
            json!({"chainId": id, "revision": revision, "chain": inner.state.chains.chains.get(id), "tiers": inner.state.chains.tiers}),
        )).collect());
        Ok(
            json!({"revision": revision, "chains": inner.state.chains.chains.len(), "policy": inner.state.chains.default_policy}),
        )
    }

    /// `provider.routing.chain.remove`: drops one chain (e.g. a project's own Tamma model, so
    /// the project follows the global choice again).
    pub fn remove_chain(&self, spec: ChainRemoveSpec) -> Result<Value, HubError> {
        let mut inner = self.lock();
        let inner = &mut *inner;
        let mut updated = inner.state.chains.clone();
        let removed = updated.remove(&spec.chain_id, spec.expected_revision)?;
        if !removed {
            return Ok(json!({"revision": updated.revision, "removed": false}));
        }
        let revision = updated.revision;
        let previous = std::mem::replace(&mut inner.state.chains, updated);
        if let Err(error) = self.save(inner) {
            inner.state.chains = previous;
            return Err(error);
        }
        self.emit(vec![ProviderEvent::new(
            ev::CHAIN_UPDATED,
            json!({"chainId": spec.chain_id, "revision": revision, "chain": Value::Null, "tiers": inner.state.chains.tiers}),
        )]);
        Ok(json!({"revision": revision, "removed": true}))
    }

    // This chain is ephemeral. Probe without holding the hub lock, then run the same
    // admission checks as an explicit chain when the caller reacquires it.
    fn default_chain(&self, request: &RoutingRequest) -> Option<ProviderChain> {
        let policy = {
            let inner = self.lock();
            if inner.state.chains.is_ranked(request) {
                return None;
            }
            inner.state.chains.default_policy.clone()
        };
        let entries = self.signed_in_entries(request);
        (!entries.is_empty()).then(|| ProviderChain {
            id: "signed-in-providers".into(),
            scope: Default::default(),
            entries,
            policy,
        })
    }

    /// [`crate::roles::NEEDS_RANKING`] when accounts exist but none is ranked for this kind of
    /// work. Whatever the account's billing (subscription or API key), Tamma never picks one on
    /// the person's behalf. With no account at all, routing reports that none is ready.
    fn ranking_error(&self, req: &RoutingRequest) -> Option<HubError> {
        let inner = self.lock();
        let unranked =
            !inner.state.registry.list(false).is_empty() && !inner.state.chains.is_ranked(req);
        unranked.then(|| {
            crate::roles::needs_ranking(
                req.project.as_deref(),
                &[&crate::roles::recorded_role(req.role.as_deref())],
            )
        })
    }

    /// Signed-in subscription accounts in the suggested order: the project's Chat account
    /// first, then the order saved for other roles, then Claude / Codex / Gemini in the order
    /// added (#119). Each on its default model.
    fn signed_in_entries(&self, request: &RoutingRequest) -> Vec<crate::chains::ChainEntry> {
        self.signed_in_accounts(request)
            .into_iter()
            .map(|inst| crate::chains::ChainEntry {
                instance_id: inst.instance_id.to_string(),
                model: String::new(),
                tier: None,
                allow_roles: vec![],
                deny_roles: vec![],
            })
            .collect()
    }

    /// The signed-in subscription accounts of [`Self::signed_in_entries`], in that order.
    /// Probes sign-in status without holding the hub lock.
    fn signed_in_accounts(&self, request: &RoutingRequest) -> Vec<ProviderInstance> {
        let accounts: Vec<_> = {
            let inner = self.lock();
            let preferred = inner.state.default_preference(request);
            let mut accounts: Vec<_> = inner
                .state
                .registry
                .list(false)
                .into_iter()
                .filter(|i| i.admissible() && i.billing == Billing::Subscription)
                .cloned()
                .collect();
            accounts.sort_by_cached_key(|i| {
                let key = i.instance_id.fold_key();
                (
                    preferred
                        .iter()
                        .position(|p| *p == key)
                        .unwrap_or(usize::MAX),
                    default_driver_rank(&i.driver),
                    i.created_at_ms,
                    key,
                )
            });
            accounts
        };
        accounts
            .into_iter()
            .filter(|inst| self.is_signed_in(inst))
            .collect()
    }

    /// Whether a subscription account is signed in (its tool says so, or its registry agent
    /// sign-in was verified). Probes without holding the hub lock.
    fn is_signed_in(&self, inst: &ProviderInstance) -> bool {
        if !inst.admissible() || inst.billing != Billing::Subscription {
            return false;
        }
        let Ok(ctx) = self.quiet_context(inst) else {
            return false;
        };
        let signed_in = self.acp_verified(&ctx) || {
            let auth = self.factory.driver(inst).auth_status(&ctx);
            self.record_identity(inst, &auth);
            auth.state == crate::setup::AuthState::Authenticated
        };
        self.note_signed_in(inst, signed_in);
        signed_in
    }

    /// Remembers what a sign-in check found for `inst`'s credentials. Signed in is kept only
    /// while they are still the account's (same generation and nonce); anything else forgets.
    fn note_signed_in(&self, inst: &ProviderInstance, signed_in: bool) {
        let mut inner = self.lock();
        Self::note_signed_in_locked(&mut inner, inst, signed_in);
    }

    fn note_signed_in_locked(inner: &mut Inner, inst: &ProviderInstance, signed_in: bool) {
        let key = inst.instance_id.fold_key();
        let current = inner.state.same_account(
            inst.instance_id.as_str(),
            inst.credential_generation,
            &inst.instance_nonce,
        );
        if signed_in && current {
            inner.seen_signed_in.insert(
                key,
                (inst.credential_generation, inst.instance_nonce.clone()),
            );
        } else {
            inner.seen_signed_in.remove(&key);
        }
    }

    /// Whether `inst` is known to be signed in without asking its CLI or touching its folder:
    /// the last sign-in check this process ran on these credentials found it signed in.
    fn known_signed_in(inner: &Inner, inst: &ProviderInstance) -> bool {
        inner.seen_signed_in.get(&inst.instance_id.fold_key())
            == Some(&(inst.credential_generation, inst.instance_nonce.clone()))
    }

    /// Appends signed-in accounts to the end of the saved role rankings that were never
    /// offered them ([`crate::roles::offer_accounts`]), saves, and tells the app. Nothing else
    /// in a saved ranking changes.
    fn offer_accounts(&self, signed_in: &[ProviderInstance]) {
        if signed_in.is_empty() {
            return;
        }
        let mut inner = self.lock();
        let events = self.offer_accounts_locked(&mut inner, signed_in);
        drop(inner);
        self.emit(events);
    }

    /// [`Self::offer_accounts`] under the caller's lock, returning the events to send once it
    /// is released.
    ///
    /// `signed_in` was checked without the lock, so each is offered only as it stands here:
    /// still here, choosable, and known to be signed in on its current credentials
    /// ([`Self::known_signed_in`]). One that signed out or was disabled since is not offered
    /// (and so not counted as offered): it is offered once it can be.
    fn offer_accounts_locked(
        &self,
        inner: &mut Inner,
        signed_in: &[ProviderInstance],
    ) -> Vec<ProviderEvent> {
        let known: Vec<ProviderInstance> = inner
            .state
            .registry
            .list(false)
            .into_iter()
            .cloned()
            .collect();
        let live: Vec<ProviderInstance> = signed_in
            .iter()
            .filter_map(|i| known.iter().find(|k| k.instance_id == i.instance_id))
            .filter(|k| {
                k.admissible()
                    && k.billing == Billing::Subscription
                    && Self::known_signed_in(inner, k)
            })
            .cloned()
            .collect();
        let before = inner.state.chains.clone();
        let appended = crate::roles::offer_accounts(
            &mut inner.state.chains,
            &known,
            &live,
            &self.pricing,
            |i| {
                if i.account_label.is_empty() {
                    i.display_name.clone()
                } else {
                    i.account_label.clone()
                }
            },
        );
        if inner.state.chains == before {
            return Vec::new();
        }
        if self.save(inner).is_err() {
            tracing::warn!("could not save the roles an account was added to");
            inner.state.chains = before;
            return Vec::new();
        }
        let chains = &inner.state.chains;
        let mut events: Vec<ProviderEvent> = chains
            .chains
            .iter()
            .filter(|(id, c)| before.chains.get(*id) != Some(*c))
            .map(|(id, c)| {
                ProviderEvent::new(
                    ev::CHAIN_UPDATED,
                    json!({"chainId": id, "revision": chains.revision, "chain": c, "tiers": chains.tiers}),
                )
            })
            .collect();
        events.extend(appended.iter().map(|a| {
            ProviderEvent::new(
                ev::ROLES_ACCOUNT_APPENDED,
                json!({"accountId": a.instance_id, "workRoles": a.work_roles, "revision": a.revision}),
            )
            .tag(ev::TAG_INSTANCE, a.instance_id.as_str())
        }));
        events
    }

    /// After an account is added or signs in: when it is signed in, offers it to the saved
    /// role rankings (see [`Self::offer_accounts`]).
    ///
    /// Only what is already known counts ([`Self::known_signed_in`]: the last sign-in check of
    /// these credentials, or a sign-in Tamma verified): this never runs the vendor's CLI, which
    /// may write into the person's sign-in folder. An account not known yet is offered when the
    /// Roles page next reads the view.
    ///
    /// Only for the credentials `(generation, nonce)` the caller worked on: an account changed
    /// or replaced meanwhile is left for its own check. Checked and offered under one lock.
    fn offer_account(&self, id: &str, generation: u64, nonce: &str) {
        let mut inner = self.lock();
        let Ok(inst) = inner.state.registry.live(id) else {
            return;
        };
        if inst.credential_generation != generation || inst.instance_nonce != nonce {
            return;
        }
        let inst = inst.clone();
        let events = self.offer_accounts_locked(&mut inner, std::slice::from_ref(&inst));
        drop(inner);
        self.emit(events);
    }

    /// `provider.roles.get`: each role the page lists (`spec.visible`, in
    /// [`crate::roles::CanonicalRole::ALL`]'s order) with its saved ranking (or none), its allow /
    /// deny rules, and what is suggested for it (`suggested_by_role`, from the signed-in
    /// accounts and the models they list; see [`crate::suggestions`]). `suggested` is the
    /// signed-in order on each account's default model: what a role the rule table does not
    /// match falls back to, kept for older readers.
    pub fn roles(&self, spec: RolesGetSpec) -> Value {
        use crate::roles::CanonicalRole;
        let visible: Vec<CanonicalRole> = CanonicalRole::ALL
            .into_iter()
            .filter(|r| spec.visible.as_ref().is_none_or(|v| v.contains(r)))
            .collect();
        let base = RoutingRequest {
            project: spec.project_id.clone(),
            ..RoutingRequest::default()
        };
        let accounts = self.signed_in_accounts(&base);
        // A signed-in account no saved ranking was offered yet (added while the app was
        // closed, or before this version) becomes their last fallback.
        self.offer_accounts(&accounts);
        let suggested: Vec<crate::chains::ChainEntry> = accounts
            .iter()
            .map(|inst| crate::chains::ChainEntry {
                instance_id: inst.instance_id.to_string(),
                model: String::new(),
                tier: None,
                allow_roles: vec![],
                deny_roles: vec![],
            })
            .collect();
        // The reviewer is suggested against the developer the person saved, when they did.
        let saved_developer: Option<(ProviderInstance, String)> = {
            let inner = self.lock();
            inner
                .state
                .chains
                .resolve_role_ranking(&RoutingRequest {
                    role: Some(CanonicalRole::Developer.as_str().to_owned()),
                    ..base.clone()
                })
                .and_then(|c| c.entries.first())
                .and_then(|e| {
                    let account = inner.state.registry.get(&e.instance_id)?;
                    Some((account.clone(), e.model.clone()))
                })
        };
        let by_role = crate::suggestions::suggest(
            crate::suggestions::SuggestionTable::shipped(),
            &accounts,
            &self.pricing,
            saved_developer
                .as_ref()
                .map(|(account, model)| crate::suggestions::Developer { account, model }),
        );
        let inner = self.lock();
        let chains = &inner.state.chains;
        // Only a ranking saved for the role itself counts: a chain without a role would still
        // route the turn, but nobody chose it for this kind of work.
        let saved_for = |role: &str| {
            chains.resolve_role_ranking(&RoutingRequest {
                role: Some(role.to_owned()),
                ..base.clone()
            })
        };
        let entry_view =
            |e: &crate::chains::ChainEntry| json!({"instance_id": e.instance_id, "model": e.model});
        let roles: Vec<Value> = visible
            .iter()
            .map(|role| {
                let saved = saved_for(role.as_str());
                json!({
                    "id": role.as_str(),
                    "saved": saved.is_some(),
                    "entries": saved.map_or_else(Vec::new, |c| c.entries.iter().map(entry_view).collect()),
                    "rules": saved.and_then(|c| c.policy.role_models.clone()),
                })
            })
            .collect();
        let needs_ranking = roles.iter().any(|r| r["saved"] == false);
        let fallback: Vec<Value> = suggested.iter().map(entry_view).collect();
        let suggested_by_role: serde_json::Map<String, Value> = visible
            .iter()
            .map(|role| {
                let s = by_role.get(role.as_str()).cloned().unwrap_or_default();
                let specific = s.family.is_some();
                let entries = if s.entries.is_empty() {
                    fallback.clone()
                } else {
                    s.entries.iter().map(|e| json!(e)).collect()
                };
                (
                    role.as_str().to_owned(),
                    json!({
                        "entries": entries,
                        "specific": specific,
                        "family": s.family,
                        "label": s.label,
                        "reason": s.reason,
                    }),
                )
            })
            .collect();
        json!({
            "revision": chains.revision,
            "roles": roles,
            "suggested": fallback,
            "suggested_by_role": suggested_by_role,
            "needs_ranking": needs_ranking,
            // Set up from the person's existing choices on upgrade: say so until they save.
            "setup_notice": chains.roles_setup_notice,
            "setup_unused_projects": chains.roles_setup_unused_projects,
            // Accounts recently appended as the last fallback of saved roles (the app says so once).
            "appended": chains.roles_appended,
            // Older orders that became one role's ranking on upgrade, each as saved: the app
            // shows them until the person saves their roles.
            "merged": chains
                .roles_merged
                .iter()
                .map(|m| json!({"role": m.scope.role, "project": m.scope.project, "orders": m.orders}))
                .collect::<Vec<_>>(),
        })
    }

    /// Roles (canonical ids in `only`, or all 15) that no saved chain routes for this project.
    /// Work that needs one of them must not start: see [`crate::roles::NEEDS_RANKING`].
    /// With no account at all there is nothing to rank: the work itself reports that no
    /// account is ready (Settings → AI accounts → Accounts).
    pub fn missing_rankings(
        &self,
        project_id: Option<&str>,
        only: Option<&[&str]>,
    ) -> Vec<&'static str> {
        let inner = self.lock();
        if inner.state.registry.list(false).is_empty() {
            return Vec::new();
        }
        crate::roles::CanonicalRole::ALL
            .into_iter()
            .map(crate::roles::CanonicalRole::as_str)
            .filter(|id| only.is_none_or(|ids| ids.contains(id)))
            .filter(|id| {
                !inner.state.chains.is_ranked(&RoutingRequest {
                    project: project_id.map(str::to_owned),
                    role: Some((*id).to_owned()),
                    ..RoutingRequest::default()
                })
            })
            .collect()
    }

    /// Fails with [`crate::roles::NEEDS_RANKING`] when any of these roles (or all, when
    /// `None`) has no saved ranking for the project.
    pub fn require_rankings(
        &self,
        project_id: Option<&str>,
        only: Option<&[&str]>,
    ) -> Result<(), HubError> {
        let missing = self.missing_rankings(project_id, only);
        if missing.is_empty() {
            Ok(())
        } else {
            Err(crate::roles::needs_ranking(project_id, &missing))
        }
    }

    /// For one workflow or Tamma AI run: fails when no account exists at all, or when a role
    /// its steps use (any name: `implementer` is `developer`) has no ranking for the project
    /// (`None`: the global rankings). Only those roles: work never waits on a kind of work it
    /// does not do.
    pub fn require_ready_for(
        &self,
        project_id: Option<&str>,
        routing_roles: &[&str],
    ) -> Result<(), HubError> {
        let inner = self.lock();
        if inner.state.registry.list(false).is_empty() {
            return Err(no_ready_provider());
        }
        let mut missing: Vec<crate::roles::CanonicalRole> = Vec::new();
        for role in routing_roles {
            let ranked = inner.state.chains.is_ranked(&RoutingRequest {
                project: project_id.map(str::to_owned),
                role: Some((*role).to_owned()),
                ..RoutingRequest::default()
            });
            if !ranked {
                if let Some(canonical) = crate::roles::routing_role(role) {
                    if !missing.contains(&canonical) {
                        missing.push(canonical);
                    }
                }
            }
        }
        if missing.is_empty() {
            Ok(())
        } else {
            // Named in the Roles page's order, the orchestrator first.
            missing.sort();
            let ids: Vec<&str> = missing.iter().map(|r| r.as_str()).collect();
            Err(crate::roles::needs_ranking(project_id, &ids))
        }
    }

    /// [`crate::roles::NEEDS_RANKING`] for a turn whose kind of work nobody ranked, checked
    /// before anything starts (a streamed turn fails at once instead of on its worker).
    pub fn require_turn_ranked(&self, spec: &TurnSpec) -> Result<(), HubError> {
        self.ranking_error(&turn_request(spec)).map_or(Ok(()), Err)
    }

    /// Whether at least one eligible account can run `spec` right now after honoring
    /// `spec.exclude_accounts`, `spec.review_authors`, quotas, context limits, restrictions and
    /// weak-model rules. Pure read over hub state (dispatches no turn and mutates no route).
    pub fn has_eligible_account(&self, spec: &TurnSpec) -> bool {
        let req = turn_request(spec);
        let strict = spec.strict_pin && spec.model.is_some();
        if !spec.strict_pin && self.ranking_error(&req).is_some() {
            return false;
        }
        let fallback = match (&spec.model, spec.strict_pin) {
            (Some(pin), true) => Some(ProviderChain {
                id: "try-again".into(),
                scope: Default::default(),
                entries: vec![ChainEntry {
                    instance_id: pin.instance_id.clone(),
                    model: pin.model.clone(),
                    tier: None,
                    allow_roles: Vec::new(),
                    deny_roles: Vec::new(),
                }],
                policy: Default::default(),
            }),
            _ => self.default_chain(&req),
        };
        let Ok(unenforcing) = self.restriction_gate(spec, &req, fallback.as_ref(), None) else {
            return false;
        };
        let input_tokens = spec
            .estimated_input_tokens
            .unwrap_or_else(|| estimate_tokens(&spec.input))
            .max(1);
        let excluded: BTreeSet<String> = spec
            .exclude_accounts
            .iter()
            .map(|id| id.to_ascii_lowercase())
            .collect();
        let now = self.now();
        let guard = self.lock();
        let state = &guard.state;
        let Ok((chain, standing)) = state.resolve_turn_chain_standing(
            &req,
            fallback.as_ref(),
            &spec.review_authors,
            &spec.review_author_models,
            strict,
        ) else {
            return false;
        };
        let chosen: Vec<(String, Option<String>)> = state
            .saved_turn_chain(&req, fallback.as_ref(), strict)
            .map(named_entries)
            .unwrap_or_default()
            .into_iter()
            .map(|(id, model)| (id, Some(model)))
            .collect();
        let oracle = StateOracle {
            st: state,
            now,
            workflow_id: &spec.workflow_id,
            project_id: spec.project_id.as_deref(),
            input_tokens,
            max_output_tokens: spec.max_output_tokens,
            excluded: &excluded,
            unenforcing: unenforcing.as_ref(),
            chosen,
        };
        let unscoped;
        let eval_request = if strict {
            unscoped = RoutingRequest {
                role: None,
                task_type: None,
                ..req.clone()
            };
            &unscoped
        } else {
            &req
        };
        let plain = evaluate(&state.chains, &chain, eval_request, &oracle, None);
        let current = state
            .routes
            .get(&spec.workflow_id)
            .filter(|r| {
                r.request.role == req.role
                    && r.chain_id == chain.id
                    && r.review_authors == spec.review_authors
                    && !r.one_turn
            })
            .and_then(|r| r.current.as_ref());
        let decisions = if let Some(cur) = current {
            if let Some(pos) = chain.entries.iter().position(|e| {
                e.instance_id.eq_ignore_ascii_case(&cur.instance_id) && e.model == cur.model
            }) {
                let curd = &plain[pos];
                if !curd.hard_eligible() {
                    if matches!(
                        chain.policy.mode,
                        SwitchMode::PinNeverSwitch | SwitchMode::AskBeforeSwitch
                    ) {
                        return false;
                    }
                    match state.registry.get(&cur.instance_id) {
                        Some(fi) => evaluate(
                            &state.chains,
                            &chain,
                            eval_request,
                            &oracle,
                            Some(&SwitchContext {
                                from: fi,
                                from_tier: cur.tier.clone(),
                                exhausted: curd.exclusions.iter().any(|e| {
                                    matches!(
                                        e,
                                        Exclusion::QuotaExhausted { .. }
                                            | Exclusion::ModelUnavailable { .. }
                                            | Exclusion::CannotRun { .. }
                                            | Exclusion::AuthRequired
                                    )
                                }) || excluded
                                    .contains(&cur.instance_id.to_ascii_lowercase())
                                    || excluded
                                        .contains(&entry_key_of(&cur.instance_id, &cur.model)),
                                past_threshold: curd
                                    .exclusions
                                    .iter()
                                    .any(|e| matches!(e, Exclusion::OverThreshold { .. })),
                                too_small: curd
                                    .exclusions
                                    .iter()
                                    .any(|e| matches!(e, Exclusion::ContextTooSmall { .. }))
                                    && !plain.iter().any(|d| {
                                        d.position != pos
                                            && d.instance_id.eq_ignore_ascii_case(&cur.instance_id)
                                            && d.eligible
                                            && (chain.policy.mode != SwitchMode::AutoWithinTier
                                                || d.tier == cur.tier)
                                    }),
                            }),
                        ),
                        None => plain,
                    }
                } else {
                    plain
                }
            } else {
                plain
            }
        } else {
            plain
        };
        let ranked_stronger = standing.iter().any(|s| *s < Standing::Weak);
        decisions.iter().any(|d| {
            d.hard_eligible()
                && !(standing[d.position] == Standing::Weak
                    && (plans_or_codes(req.role.as_deref()) || ranked_stronger))
        })
    }

    /// Returns the canonical lowercase provider vendor for `account_id` if present in the
    /// registry, or `None` if unknown.
    pub fn account_vendor(&self, account_id: &str) -> Option<String> {
        self.lock()
            .state
            .registry
            .get(account_id)
            .map(|inst| inst.driver.vendor().to_ascii_lowercase())
    }

    /// Returns every registered account id whose provider vendor is in `vendors` (case-insensitive).
    pub fn accounts_for_vendors(&self, vendors: &BTreeSet<String>) -> Vec<String> {
        if vendors.is_empty() {
            return Vec::new();
        }
        let guard = self.lock();
        guard
            .state
            .registry
            .list(true)
            .into_iter()
            .filter(|inst| vendors.contains(&inst.driver.vendor().to_ascii_lowercase()))
            .map(|inst| inst.instance_id.as_str().to_owned())
            .collect()
    }

    /// Returns every registered account id whose provider vendor matches any author in
    /// `author_accounts`, for strict cross-provider seat exclusion (Engine 10).
    ///
    /// Returns `Some(Vec::new())` when `author_accounts` is empty. Returns `None` if any author
    /// account id cannot be resolved in the registry (fail closed: when an author's provider is
    /// unknown, no seat can prove it uses a different provider).
    pub fn author_vendor_accounts(&self, author_accounts: &[String]) -> Option<Vec<String>> {
        if author_accounts.is_empty() {
            return Some(Vec::new());
        }
        let guard = self.lock();
        let registry = &guard.state.registry;
        let mut author_vendors = BTreeSet::new();
        for author_id in author_accounts {
            let account = registry.get(author_id)?;
            author_vendors.insert(account.driver.vendor().to_ascii_lowercase());
        }
        let excluded = registry
            .list(true)
            .into_iter()
            .filter(|inst| author_vendors.contains(&inst.driver.vendor().to_ascii_lowercase()))
            .map(|inst| inst.instance_id.as_str().to_owned())
            .collect();
        Some(excluded)
    }

    /// Returns `true` iff `account_id` is registered and its provider vendor differs from every
    /// author in `author_accounts`. Returns `true` when `author_accounts` is empty, and `false`
    /// (fail closed) if `account_id` or any author cannot be resolved in the registry.
    pub fn is_different_provider_from_authors(
        &self,
        account_id: &str,
        author_accounts: &[String],
    ) -> bool {
        if author_accounts.is_empty() {
            return true;
        }
        let guard = self.lock();
        let registry = &guard.state.registry;
        let Some(selected) = registry.get(account_id) else {
            return false;
        };
        let selected_vendor = selected.driver.vendor();
        for author_id in author_accounts {
            let Some(author) = registry.get(author_id) else {
                return false;
            };
            if author
                .driver
                .vendor()
                .eq_ignore_ascii_case(&selected_vendor)
            {
                return false;
            }
        }
        true
    }

    /// [`crate::roles::NEEDS_RANKING`] when this routing role has no ranking for the project
    /// (and accounts exist): a delegated or messaged thread asks before it starts.
    pub fn require_role_ranked(
        &self,
        project_id: &str,
        routing_role: &str,
    ) -> Result<(), HubError> {
        let req = RoutingRequest {
            project: Some(project_id.to_owned()),
            role: Some(routing_role.to_owned()),
            ..RoutingRequest::default()
        };
        self.ranking_error(&req).map_or(Ok(()), Err)
    }

    /// For work that can spend money or call out (workflows, Tamma AI runs): fails when no
    /// account exists at all (nothing could do the work), else as [`Self::require_rankings`].
    pub fn require_ready(
        &self,
        project_id: Option<&str>,
        only: Option<&[&str]>,
    ) -> Result<(), HubError> {
        if self.lock().state.registry.list(false).is_empty() {
            return Err(no_ready_provider());
        }
        self.require_rankings(project_id, only)
    }

    /// `provider.roles.set`: saves one or more roles' rankings (each keeping its switching
    /// policy, and its allow / deny rules unless new ones are given), and/or the switching policy of every saved role ranking — which
    /// never changes who is ranked.
    pub fn set_roles(&self, spec: RolesSetSpec) -> Result<Value, HubError> {
        if spec.roles.is_empty() || spec.roles.len() > crate::roles::CanonicalRole::ALL.len() {
            return Err(HubError::invalid("choose a ranking for 1-15 roles"));
        }
        // The person has now chosen their roles: the setup notice has done its job, and every
        // account they could choose from counts as offered (left out on purpose stays out).
        // One they could not choose yet (not signed in, disabled, set aside for its sign-in)
        // is offered once it can be: it was never left out.
        //
        // Planned from, and recorded with the rankings in, one locked state: switching
        // settings read under an earlier lock would overwrite any changed since, and a role
        // saved without its offers would be seen for the first time by an account appended
        // meanwhile (a sign-in check or a catalog refresh finishing), which counts every
        // account there as offered.
        self.write_chains(
            |inner| {
                let mut chains = Vec::new();
                for ranking in &spec.roles {
                    // Only a canonical name: an older one (`lead`, `chat`, `triager`) may
                    // stand for several roles or none the page lists.
                    let role =
                        crate::roles::CanonicalRole::parse(&ranking.role).ok_or_else(|| {
                            HubError::invalid(format!("unknown role `{}`", ranking.role))
                        })?;
                    if chains
                        .iter()
                        .any(|c: &ProviderChain| c.scope.role.as_deref() == Some(role.as_str()))
                    {
                        return Err(HubError::invalid("each role can be ranked once"));
                    }
                    // A first ranking takes the switching settings already chosen.
                    let mut written =
                        crate::roles::ranking_chain(&inner.state.chains, role, &ranking.entries);
                    if let Some(rules) = &ranking.rules {
                        let any = !rules.allow.is_empty() || !rules.deny.is_empty();
                        written.policy.role_models = any.then(|| rules.clone());
                    }
                    chains.push(written);
                }
                let first = chains.remove(0);
                Ok(ChainSetSpec {
                    chain: first,
                    additional_chains: chains,
                    tiers: None,
                    expected_revision: spec.expected_revision,
                })
            },
            |inner, config| {
                let choosable: Vec<String> = inner
                    .state
                    .registry
                    .list(false)
                    .into_iter()
                    .filter(|i| {
                        i.admissible()
                            && (i.billing != Billing::Subscription
                                || Self::known_signed_in(inner, i))
                    })
                    .map(|i| i.instance_id.fold_key())
                    .collect();
                config.roles_setup_notice.clear();
                config.roles_setup_unused_projects.clear();
                config.roles_merged.clear();
                for ranking in &spec.roles {
                    let chosen = ranking.entries.iter().filter_map(|e| {
                        ProviderInstanceId::parse(&e.instance_id)
                            .ok()
                            .map(|id| id.fold_key())
                    });
                    config
                        .role_offers
                        .entry(ranking.role.clone())
                        .or_default()
                        .extend(choosable.iter().cloned().chain(chosen));
                }
            },
        )
    }

    pub fn effective_chain(&self, spec: RouteSpec) -> Value {
        let req = spec.request();
        let fallback = self.default_chain(&req);
        let inner = self.lock();
        let configured = inner.state.chains.resolve(&req);
        let ranked = inner.state.chains.is_ranked(&req);
        json!({"chain": if ranked { configured } else { fallback.as_ref().or(configured) }, "automatic": !ranked, "revision": inner.state.chains.revision})
    }

    /// Marks this daemon's data folder as of unattended origin (benchmark kits, CI): a turn
    /// that would offer a switch ([`QuotaSwitch::Offer`]) falls back on its own instead, and
    /// records it the same way as an agent's ([`ev::QUOTA_FELL_BACK`]).
    pub fn set_unattended(&self, unattended: bool) {
        self.unattended
            .store(unattended, std::sync::atomic::Ordering::SeqCst);
    }

    /// Attaches (or clears) the startup-verified OS command sandbox (`#316`). Only a verified
    /// [`crate::sandbox::CommandSandbox`] enables per-turn confinement and `sandbox_verified`.
    pub fn set_sandbox(&self, sandbox: Option<Arc<crate::sandbox::CommandSandbox>>) {
        if sandbox.is_some() {
            *self
                .sandbox_unavailable_reason
                .write()
                .unwrap_or_else(|p| p.into_inner()) = None;
        }
        *self.sandbox.write().unwrap_or_else(|p| p.into_inner()) = sandbox;
    }

    /// Records why the daemon has no startup-verified OS command sandbox (`unsupported_os` or
    /// `startup_failed`).
    pub fn set_sandbox_unavailable(&self, reason: Option<crate::sandbox::NoSandboxReason>) {
        *self
            .sandbox_unavailable_reason
            .write()
            .unwrap_or_else(|p| p.into_inner()) = reason;
    }

    fn sandbox_unavailable_reason(&self) -> crate::sandbox::NoSandboxReason {
        self.sandbox_unavailable_reason
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .unwrap_or_else(|| {
                if cfg!(unix) {
                    crate::sandbox::NoSandboxReason::StartupFailed
                } else {
                    crate::sandbox::NoSandboxReason::UnsupportedOs
                }
            })
    }

    /// `provider.sandbox.local_server`: whether agent commands may run local servers and reach
    /// them (`net.listen.local`, on by default, never asked), and what that reaches on this
    /// computer's sandbox (`host_loopback`, `private`, `unsupported`, or `none` when no sandbox
    /// passed its self-test).
    pub fn local_test_server(&self) -> Value {
        let reach = self.sandbox().map_or("none", |sb| sb.local_server().code());
        json!({"enabled": self.local_test_server_enabled(), "reach": reach})
    }

    /// Whether a turn's confined commands, and Tamma's own confined runs of the project
    /// checks, may run local servers and reach them (the person's setting, on by default).
    pub fn local_test_server_enabled(&self) -> bool {
        !self
            .local_test_server_off
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// `provider.sandbox.local_server.set`: turns local servers on or off. Off restores the
    /// sandbox as it was before `net.listen.local`: no command listens, and none reaches this
    /// computer's loopback beyond the run's own ports. Applies from the next turn.
    pub fn set_local_test_server(&self, enabled: bool) -> Result<Value, HubError> {
        let mut inner = self.lock();
        let previous = inner.state.local_test_server_off;
        inner.state.local_test_server_off = !enabled;
        if let Err(error) = self.save(&inner) {
            inner.state.local_test_server_off = previous;
            return Err(error);
        }
        self.local_test_server_off
            .store(!enabled, std::sync::atomic::Ordering::SeqCst);
        drop(inner);
        Ok(self.local_test_server())
    }

    /// Where [`own_turn_folder`] makes the folders of turns that name none: the sandbox's state
    /// root where one confines turns, else Tamma's folder as the providers folder shows it (its
    /// parent when it is `<state root>/providers`, as in the daemon), the folder the daemon's
    /// startup sweep clears ([`sweep_own_turn_folders`]).
    fn own_turn_folders_root(&self) -> PathBuf {
        if let Some(sb) = self.confining_sandbox() {
            return sb.state_root().to_path_buf();
        }
        let root = self.layout.root();
        match root.parent() {
            Some(parent) if root.file_name().is_some_and(|n| n == "providers") => {
                parent.to_path_buf()
            }
            _ => root.to_path_buf(),
        }
    }

    /// The daemon's startup-verified OS command sandbox, if available on this host.
    pub fn sandbox(&self) -> Option<Arc<crate::sandbox::CommandSandbox>> {
        self.sandbox
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// The sandbox that confines what runs agent-written code on this host: the agent's own
    /// shell commands (a turn whose driver wraps them) and Tamma's own runs of the project
    /// checks (TAM-110). `None` where neither is confined: no sandbox passed the startup
    /// self-test, or Windows, where the backend starts but a turn's commands are never
    /// confined (`verify_turn` is Unix only). Where this is `None`, a check of code an agent
    /// may have written must not run at `test.run` unasked.
    pub fn confining_sandbox(&self) -> Option<Arc<crate::sandbox::CommandSandbox>> {
        if cfg!(unix) {
            self.sandbox()
        } else {
            None
        }
    }

    /// Whether `spec` stops and offers the next account when its account runs out.
    fn offers_switch(&self, spec: &TurnSpec) -> bool {
        spec.quota_switch == QuotaSwitch::Offer
            && !spec.strict_pin
            && !self.unattended.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// `provider.routing.switch.accept`: the person takes the account Tamma's chat offered
    /// when its account ran out (Desktop only; never an agent). The conversation moves to it
    /// as an ordinary fallback, so it returns to its first account once that one recovers.
    /// Refused when nothing is offered or the offer no longer stands (the first account came
    /// back, or routing would now pick another account): nothing changes then.
    pub fn accept_switch(&self, spec: AcceptSwitchSpec) -> Result<Value, HubError> {
        let changed = |detail: &str| {
            HubError::conflict(detail.to_owned())
                .with_data(json!({"reason": "switch_offer_changed"}))
        };
        // The offer this conversation stands on, when it is the one the person saw (its id,
        // account and exact model): the account it offers and the stopped turn's output cap.
        let standing =
            |route: Option<&WorkflowRoute>| -> Result<(Selection, Option<u64>), HubError> {
                let offer = route
                    .and_then(|r| r.suspended.as_ref())
                    .filter(|s| s.reason == SWITCH_OFFERED)
                    .ok_or_else(|| {
                        changed("No account switch is waiting for this conversation.")
                    })?;
                let offered = offer.proposed.clone().ok_or_else(|| {
                    changed("No account switch is waiting for this conversation.")
                })?;
                if offer.offer_id.as_deref() != Some(spec.offer_id.as_str())
                    || !offered.instance_id.eq_ignore_ascii_case(&spec.instance_id)
                    || spec.model.as_deref().unwrap_or("") != offered.model
                {
                    return Err(changed(
                        "Tamma now offers a different account; check the latest message.",
                    ));
                }
                Ok((offered, offer.max_output_tokens))
            };
        let request = {
            let inner = self.lock();
            let route = inner.state.routes.get(&spec.workflow_id);
            standing(route)?;
            route.map(|r| r.request.clone())
        };
        let fallback = request.as_ref().and_then(|r| self.default_chain(r));
        let now = self.now();
        let mut guard = self.lock();
        let inner = &mut *guard;
        if inner.attempts.in_flight(&spec.workflow_id) {
            return Err(HubError::conflict(format!(
                "workflow `{}` has a live attempt; switch when it ends",
                spec.workflow_id
            )));
        }
        // Checked again under this lock: a turn may have ended or replaced the offer while the
        // lock was released.
        let Some(route) = inner.state.routes.get(&spec.workflow_id).cloned() else {
            return Err(changed(
                "No account switch is waiting for this conversation.",
            ));
        };
        let (offered, max_output_tokens) = standing(Some(&route))?;
        if request.as_ref() != Some(&route.request) {
            return Err(changed(
                "Tamma now offers a different account; check the latest message.",
            ));
        }
        let none = BTreeSet::new();
        let input = EpisodeInput {
            review_authors: &route.review_authors,
            review_author_models: &route.review_author_models,
            fallback: fallback.as_ref(),
            workflow_id: &spec.workflow_id,
            request: &route.request,
            task: &route.task,
            project_id: route.project_id.as_deref(),
            input_tokens: 0,
            max_output_tokens,
            budget_excluded: &none,
            manual: None,
            start_at: None,
            unenforcing: None,
            pin: None,
            offer_switch: false,
            accepted: Some(&offered),
            strict: false,
        };
        // Dry run first: the switch happens only when routing still moves to the offered account.
        let mut copy: HubState = serde_json::from_slice(&serde_json::to_vec(&inner.state)?)?;
        let preview = copy.episode(now, &input)?;
        let lands = matches!(&preview.outcome, Outcome::Switched(s)
            if s.reason == Some(SwitchReason::Exhausted)
                && s.to.as_ref().is_some_and(|t| t.instance_id.eq_ignore_ascii_case(&offered.instance_id) && t.model == offered.model));
        if !lands {
            return Err(changed(
                "The offer no longer stands: the first account may be back, or another account is next.",
            ));
        }
        let e = inner.state.episode(now, &input)?;
        let mut events = inner.state.episode_events(&e, now, false);
        for event in &mut events {
            if event.event_type == ev::QUOTA_FELL_BACK {
                event.payload["mode"] = json!("accepted");
            }
        }
        self.save(inner)?;
        self.emit(events);
        Ok(e.view())
    }

    /// `provider.routing.simulate`: a dry-run episode on a copy of the state.
    pub fn simulate(&self, spec: RouteSpec) -> Result<Value, HubError> {
        let inner = self.lock();
        let json = serde_json::to_vec(&inner.state)?;
        drop(inner);
        let mut copy: HubState = serde_json::from_slice(&json)?;
        let wf = spec
            .workflow_id
            .clone()
            .unwrap_or_else(|| "simulation".into());
        let req = spec.request();
        let none = BTreeSet::new();
        let fallback = self.default_chain(&req);
        let e = copy.episode(
            self.now(),
            &EpisodeInput {
                review_authors: &[],
                review_author_models: &[],
                fallback: fallback.as_ref(),
                workflow_id: &wf,
                request: &req,
                task: spec.task.as_deref().unwrap_or(""),
                project_id: spec.project_id.as_deref(),
                input_tokens: spec.estimated_input_tokens.unwrap_or(0),
                max_output_tokens: spec.max_output_tokens,
                budget_excluded: &none,
                manual: spec
                    .target_instance_id
                    .as_deref()
                    .map(|t| (t, spec.target_model.as_deref())),
                start_at: None,
                unenforcing: None,
                pin: None,
                offer_switch: false,
                accepted: None,
                strict: false,
            },
        )?;
        let mut v = e.view();
        // The same exclusions real routing uses: which accounts are out (and until when), and
        // the account the work would fall back to.
        let exhausted: Vec<Value> = e
            .decisions
            .iter()
            .filter_map(|d| {
                let (window, resets_at) = quota_exclusion(d)?;
                Some(json!({
                    "instance_id": d.instance_id, "model": d.model, "position": d.position,
                    "window": window, "resets_at_ms": resets_at,
                }))
            })
            .collect();
        let fallback = e.selection().and_then(|to| {
            let out = e
                .decisions
                .iter()
                .filter(|d| d.position < to.position)
                .find(|d| quota_exclusion(d).is_some())?;
            Some(json!({
                "instance_id": to.instance_id, "model": to.model, "position": to.position,
                "instead_of": out.instance_id,
            }))
        });
        if let Some(o) = v.as_object_mut() {
            o.insert("dry_run".into(), json!(true));
            o.insert("exhausted".into(), json!(exhausted));
            o.insert("fallback".into(), json!(fallback));
        }
        Ok(v)
    }

    /// Whether a configured role ranking has any account that can run now.
    pub fn fallback_exhausted(
        &self,
        role: &str,
        project_id: Option<&str>,
    ) -> Result<bool, HubError> {
        self.recheck_stale();
        let request = RoutingRequest {
            project: project_id.map(str::to_owned),
            role: Some(role.to_owned()),
            ..Default::default()
        };
        let inner = self.lock();
        let chain = switch_chain(&inner.state, &request)?;
        Ok(
            !switch_candidates(&inner.state, &chain, &request, "", self.now())
                .iter()
                .any(CandidateDecision::hard_eligible),
        )
    }

    /// The last stage and role on a project's route, used to identify the agent that stalled.
    pub fn route_role(&self, id: &str, project: &str, stage: &str) -> Option<String> {
        self.lock()
            .state
            .routes
            .get(id)
            .filter(|r| {
                r.project_id.as_deref() == Some(project) && r.stage_id.as_deref() == Some(stage)
            })
            .and_then(|r| r.request.role.clone())
    }

    /// Read-only admission preview for the governing caller.
    pub fn preview_switch(&self, spec: &SwitchRouteSpec) -> Result<SwitchPreview, HubError> {
        self.recheck_stale();
        preview_route_switch(&self.lock().state, spec, self.now(), None)
    }

    /// Set the route's next safe turn. Persist the switch and its context atomically; a live
    /// attempt keeps its original fence and can never be interrupted by this operation.
    pub fn switch_route(&self, spec: SwitchRouteSpec) -> Result<Value, HubError> {
        let now = self.now();
        let mut inner = self.lock();
        let preview = preview_route_switch(&inner.state, &spec, now, None)?;
        if spec
            .authorized_kind
            .is_some_and(|kind| kind != preview.kind)
        {
            return Err(HubError::conflict(
                "The fallback ranking changed. Request the switch again.",
            ));
        }
        let in_flight = inner.attempts.in_flight(&spec.workflow_id);
        let switch = PendingSwitch {
            id: uuid::Uuid::now_v7().to_string(),
            role: spec.role,
            project_id: spec.project_id,
            stage_id: spec.stage_id,
            selection: preview.selection,
            kind: preview.kind,
            context: spec.context.map(SuppliedContext::sanitize_and_bound),
        };
        let previous = inner
            .state
            .pending_switches
            .insert(spec.workflow_id.clone(), switch.clone());
        let route_before = inner.state.routes.get(&spec.workflow_id).cloned();
        if !in_flight {
            if let Some(route) = inner
                .state
                .routes
                .get_mut(&spec.workflow_id)
                .filter(|route| {
                    route.request.role.as_ref() == Some(&switch.role)
                        && route.stage_id == switch.stage_id
                })
            {
                route.suspended = None;
                route.current = Some(switch.selection.clone());
                route.one_turn = true;
                route.picked = false;
                route.via_failover = false;
            }
        }
        if let Err(error) = self.save(&inner) {
            inner.state.pending_switches.remove(&spec.workflow_id);
            if let Some(previous) = previous {
                inner
                    .state
                    .pending_switches
                    .insert(spec.workflow_id.clone(), previous);
            }
            if let Some(route) = route_before {
                inner.state.routes.insert(spec.workflow_id, route);
            }
            return Err(error);
        }
        let result = json!({
            "workflow_id": spec.workflow_id, "stage_id": switch.stage_id,
            "selected": switch.selection, "switch_kind": switch.kind,
            "scheduled_for_next_turn": in_flight,
        });
        drop(inner);
        self.emit(vec![ProviderEvent::new(
            ev::ROUTE_SWITCHED,
            json!({
                "workflowId": spec.workflow_id, "projectId": switch.project_id,
                "stageId": switch.stage_id, "role": crate::roles::recorded_role(Some(&switch.role)),
                "instanceId": switch.selection.instance_id, "switchKind": switch.kind,
                "scheduledForNextTurn": in_flight,
            }),
        )
        .tag(ev::TAG_WORKFLOW, &spec.workflow_id)
        .tag(ev::TAG_INSTANCE, &switch.selection.instance_id)]);
        Ok(result)
    }

    /// Whether `pin` can still run: its account is live (not removed) and offers the model
    /// (an empty model is the account's default).
    pub fn serves(&self, pin: &ModelPin) -> bool {
        let inner = self.lock();
        let Ok(inst) = inner.state.registry.live(&pin.instance_id) else {
            return false;
        };
        let model = if pin.model.is_empty() {
            inst.default_model.as_deref().unwrap_or_default()
        } else {
            pin.model.as_str()
        };
        model.is_empty()
            || inst.models.iter().any(|m| m == model)
            || inst.custom_models.iter().any(|m| m == model)
    }

    /// The account and model a route's next turn was switched to, while that switch waits.
    pub fn pending_switch(&self, workflow_id: &str) -> Option<ModelPin> {
        self.lock()
            .state
            .pending_switches
            .get(workflow_id)
            .map(|switch| ModelPin {
                instance_id: switch.selection.instance_id.clone(),
                model: switch.selection.model.clone(),
            })
    }

    /// Where a route's next turn goes when nothing pins it: its pending switch, else the entry
    /// it is on (unless that entry was for one turn only), else the first live entry of its
    /// role's ranking.
    pub fn next_turn_pin(&self, spec: RouteSpec) -> Option<ModelPin> {
        let candidate = if let Some(wf) = spec.workflow_id.as_deref() {
            let inner = self.lock();
            inner
                .state
                .pending_switches
                .get(wf)
                .map(|switch| &switch.selection)
                .or_else(|| {
                    inner
                        .state
                        .routes
                        .get(wf)
                        .filter(|r| !r.one_turn)
                        .and_then(|r| r.current.as_ref())
                })
                .map(|selection| {
                    let model = inner
                        .state
                        .registry
                        .get(&selection.instance_id)
                        .and_then(|inst| inst.effective_model(&selection.model))
                        .unwrap_or(&selection.model)
                        .to_owned();
                    ModelPin {
                        instance_id: selection.instance_id.clone(),
                        model,
                    }
                })
        } else {
            None
        };
        if let Some(pin) = candidate.filter(|p| self.serves(p)) {
            return Some(pin);
        }
        let chain = self.effective_chain(spec);
        chain["chain"]["entries"]
            .as_array()?
            .iter()
            .filter_map(|entry| {
                Some(ModelPin {
                    instance_id: entry["instance_id"].as_str()?.to_owned(),
                    model: entry["model"].as_str().unwrap_or_default().to_owned(),
                })
            })
            .find(|pin| self.serves(pin))
    }

    /// Drops what the hub keeps for a key used once (a background agent's, a wake-up's or a
    /// busy message's own key) after its turn: its route, lineage and any pending switch. A
    /// key with a live attempt is left alone.
    pub fn forget_route(&self, workflow_id: &str) -> Result<(), HubError> {
        let mut inner = self.lock();
        if inner.attempts.in_flight(workflow_id) {
            return Ok(());
        }
        let route = inner.state.routes.remove(workflow_id);
        let lineage = inner.state.lineages.remove(workflow_id);
        let switch = inner.state.pending_switches.remove(workflow_id);
        if route.is_none() && lineage.is_none() && switch.is_none() {
            return Ok(());
        }
        self.save(&inner)
    }

    /// `provider.routing.select`: an admission episode at a safe boundary (or an explicit
    /// manual switch when `target_instance_id` is given).
    pub fn select(&self, spec: RouteSpec) -> Result<Value, HubError> {
        let wf = spec
            .workflow_id
            .clone()
            .ok_or_else(|| HubError::invalid("workflow_id is required"))?;
        let req = spec.request();
        // An explicit pick is still one of the role's ranked entries, and lasts one turn.
        if let Some(e) = self.ranking_error(&req) {
            return Err(e);
        }
        let fallback = self.default_chain(&req);
        let now = self.now();
        let mut inner = self.lock();
        let inner = &mut *inner;
        if inner.attempts.in_flight(&wf) {
            return Err(HubError::conflict(format!(
                "workflow `{wf}` has a live attempt; selection happens at the next safe boundary"
            )));
        }
        let none = BTreeSet::new();
        let e = inner.state.episode(
            now,
            &EpisodeInput {
                review_authors: &[],
                review_author_models: &[],
                fallback: fallback.as_ref(),
                workflow_id: &wf,
                request: &req,
                task: spec.task.as_deref().unwrap_or(""),
                project_id: spec.project_id.as_deref(),
                input_tokens: spec.estimated_input_tokens.unwrap_or(0),
                max_output_tokens: spec.max_output_tokens,
                budget_excluded: &none,
                manual: spec
                    .target_instance_id
                    .as_deref()
                    .map(|t| (t, spec.target_model.as_deref())),
                start_at: None,
                unenforcing: None,
                pin: None,
                offer_switch: false,
                accepted: None,
                strict: false,
            },
        )?;
        self.save(inner)?;
        let events = inner.state.episode_events(&e, now, false);
        let view = e.view();
        self.emit(events);
        Ok(view)
    }

    // ----------------------------------------------------------------- handoff (D3-5)

    /// `provider.handoff.plan`: what a switch to `target` would inject (read-only), for a turn
    /// that continues the route's session.
    pub fn plan_handoff(
        &self,
        workflow_id: &str,
        target: &str,
    ) -> Result<ContextHandoff, HubError> {
        self.plan_handoff_for(workflow_id, target, &HandoffStep::default())
    }

    /// What a switch to `target` would inject into the next turn of `workflow_id` (read-only),
    /// carried and left out exactly as that turn's run would: a fresh-session step (a workflow
    /// step) is handed only its own stage's attempts stopped since the last finished run and
    /// resumes no native session; a review is handed nothing.
    pub fn plan_handoff_for(
        &self,
        workflow_id: &str,
        target: &str,
        step: &HandoffStep,
    ) -> Result<ContextHandoff, HubError> {
        let inst = {
            let inner = self.lock();
            inner.state.registry.live(target)?.clone()
        };
        let ctx = self.context(&inst)?;
        let caps = self.factory.driver(&inst).capabilities(&ctx);
        let inner = self.lock();
        let lineage = if step.review {
            Lineage::new(workflow_id)
        } else {
            let full = inner
                .state
                .lineages
                .get(workflow_id)
                .cloned()
                .unwrap_or_else(|| Lineage::new(workflow_id));
            if step.fresh_session {
                full.pending_interruptions(step.stage_id.as_deref())
            } else {
                full
            }
        };
        Ok(lineage.plan(
            uuid::Uuid::now_v7().to_string(),
            inst.instance_id.as_str(),
            inst.credential_generation,
            caps.native_resume && caps.handoff_injection,
            self.now(),
        ))
    }

    /// Canonical lineage for a workflow.
    pub fn lineage(&self, workflow_id: &str) -> Option<Lineage> {
        self.lock().state.lineages.get(workflow_id).cloned()
    }

    /// Canonical lineage for a workflow strictly scoped to `project_id`.
    ///
    /// Returns `None` if the lineage does not exist, belongs to another project, or is a legacy
    /// lineage whose `project_id` was never recorded (fail-closed; never falls back to routes).
    pub fn lineage_for_project(&self, project_id: &str, workflow_id: &str) -> Option<Lineage> {
        if project_id.is_empty() {
            return None;
        }
        let inner = self.lock();
        let lineage = inner.state.lineages.get(workflow_id)?;
        if lineage.project_id.as_deref() != Some(project_id) {
            return None;
        }
        Some(lineage.clone())
    }

    // ----------------------------------------------------------------- turns

    /// `provider.turn.run`: admission → budget hold → handoff → fenced dispatch → settle,
    /// failing over across the chain on classified quota/transient/auth/budget outcomes.
    pub fn run_turn(&self, spec: TurnSpec) -> Result<Value, HubError> {
        self.run_turn_inner(spec, None)
    }

    /// `provider.turn.start` backend: the same admission → failover → settle pipeline as
    /// [`ProviderHub::run_turn`], but each dispatch streams through
    /// [`crate::driver::ProviderDriver::run_turn_streaming`] with `exec`'s sink, interactive
    /// approvals, steering channel and cancellation. Blocking; the turn registry runs it on a
    /// worker thread.
    pub fn run_turn_streaming(
        &self,
        spec: TurnSpec,
        exec: &TurnExecutionContext,
    ) -> Result<Value, HubError> {
        self.run_turn_inner(spec, Some(exec))
    }

    fn run_turn_inner(
        &self,
        spec: TurnSpec,
        exec: Option<&TurnExecutionContext>,
    ) -> Result<Value, HubError> {
        // Every turn, with or without a subprocess (`http_api`), seals an unattended data
        // folder before it is admitted; refuse when that fails.
        self.agent_pids.ensure_sealed().map_err(|e| {
            HubError::internal(format!(
                "cannot close unattended setup before starting a turn: {e}"
            ))
        })?;
        if spec.workflow_id.is_empty() || spec.workflow_id.len() > 128 {
            return Err(HubError::invalid("workflow_id must be 1-128 bytes"));
        }
        let cwd = spec.cwd.as_deref().map(validated_turn_root).transpose()?;
        // The commit a tool-using turn starts from: when its account stops partway, the one
        // that continues is told what changed since (commits made partway included).
        let step_base = cwd
            .as_deref()
            .filter(|_| exec.is_some() && !is_review(&spec))
            .and_then(crate::continuation::base_commit);
        let req = turn_request(&spec);
        // Never route on a stale "out" or "nearly used up" reading: re-check it first.
        self.recheck_stale();
        let task = spec
            .task
            .clone()
            .unwrap_or_else(|| tamma_core::redact::sanitize(&spec.input, 120));
        let input_tokens = spec
            .estimated_input_tokens
            .unwrap_or_else(|| estimate_tokens(&spec.input))
            .max(1);
        // No ranking is saved for this kind of work: never pick an account on the person's
        // behalf. The caller asks (Settings → AI accounts → Roles).
        let ranking_error = (!spec.strict_pin)
            .then(|| self.ranking_error(&req))
            .flatten();
        // Try again's check runs on the pinned account alone, whatever the rankings say.
        let fallback = match (&spec.model, spec.strict_pin) {
            (Some(pin), true) => Some(ProviderChain {
                id: "try-again".into(),
                scope: Default::default(),
                entries: vec![ChainEntry {
                    instance_id: pin.instance_id.clone(),
                    model: pin.model.clone(),
                    tier: None,
                    allow_roles: Vec::new(),
                    deny_roles: Vec::new(),
                }],
                policy: Default::default(),
            }),
            _ if ranking_error.is_none() => self.default_chain(&req),
            _ => None,
        };
        // A pinned turn names a live account and a model that account discovered; an empty
        // model is the account's own default. The pin holds for the first admission only: once
        // that account cannot run, the turn follows the configured order and says so.
        let mut pin: Option<(String, String)> = match &spec.model {
            Some(pin) => {
                let inner = self.lock();
                let inst = inner.state.registry.live(&pin.instance_id)?;
                let model = if pin.model.is_empty() {
                    inst.default_model.clone().unwrap_or_default()
                } else {
                    pin.model.clone()
                };
                // A built-in catalog is a suggestion, not an entitlement list: an explicit
                // model must be one this account lists, discovered or added by the person.
                if !model.is_empty()
                    && !inst.models.contains(&model)
                    && !inst.custom_models.contains(&model)
                {
                    return Err(HubError::invalid(format!(
                        "`{model}` is not a model of account `{}`",
                        inst.instance_id
                    )));
                }
                Some((inst.instance_id.to_string(), model))
            }
            None => None,
        };
        let pending = self
            .lock()
            .state
            .pending_switches
            .get(&spec.workflow_id)
            .filter(|p| {
                p.matches_turn(&spec, &req)
                    || (spec.project_id.as_ref() == Some(&p.project_id)
                        && p.stage_id.is_some()
                        && spec.stage_id.is_some()
                        && p.stage_id != spec.stage_id)
            })
            .cloned();
        let restriction = self.restriction_gate(
            &spec,
            &req,
            fallback.as_ref(),
            pending.as_ref().filter(|p| p.matches_turn(&spec, &req)),
        );
        let offer = self.offers_switch(&spec);
        let strict = spec.strict_pin && spec.model.is_some();
        let mut budget_excluded: BTreeSet<String> = spec
            .exclude_accounts
            .iter()
            .map(|id| id.to_ascii_lowercase())
            .collect();
        let mut attempts: Vec<Value> = Vec::new();
        // A Tamma AI step's attempts that stopped partway: its brief and work are never kept
        // on disk (`ephemeral`), so the next account is handed them from memory only.
        let mut carried: Vec<CanonicalRun> = Vec::new();
        // Set when the pinned account could not run and the turn fell back to the order.
        let mut pin_fallback: Option<Value> = None;
        // Set when the turn moved on its own off an account that ran out of usage.
        let mut quota_fallback: Option<Value> = None;
        let pinned = pin.clone();
        self.read_unread_fallback_limits(&req, fallback.as_ref(), strict);
        // Counted on the chain a turn really walks (a review adds other models to it).
        let max_rounds = {
            let inner = self.lock();
            inner
                .state
                .resolve_turn_chain(
                    &req,
                    fallback.as_ref(),
                    &spec.review_authors,
                    &spec.review_author_models,
                    strict,
                )
                .map_or(1, |c| c.entries.len() + 2)
        };
        for _ in 0..max_rounds {
            let mut dispatch = {
                let now = self.now();
                let mut guard = self.lock();
                let inner = &mut *guard;
                if inner.attempts.in_flight(&spec.workflow_id) {
                    return Err(HubError::conflict(format!(
                        "workflow `{}` already has a live attempt",
                        spec.workflow_id
                    ))
                    .with_data(json!({"reason": ROUTE_BUSY})));
                }
                // Refuse cross-project writes to either the primary or `#review` lineage BEFORE
                // consuming pending switches, reserving budget, or dispatching to the provider.
                inner
                    .state
                    .check_lineage_project(&spec.workflow_id, spec.project_id.as_deref())?;
                if is_review(&spec) {
                    let review_key = format!("{}#review", spec.workflow_id);
                    inner
                        .state
                        .check_lineage_project(&review_key, spec.project_id.as_deref())?;
                }
                // A pending pick authorizes one matching boundary. Persist its removal
                // even if admission fails or ordinary routing runs on a different account.
                let taken = if attempts.is_empty()
                    && pending.as_ref().is_some_and(|p| {
                        inner
                            .state
                            .pending_switches
                            .get(&spec.workflow_id)
                            .is_some_and(|stored| stored.id == p.id)
                    }) {
                    inner.state.pending_switches.remove(&spec.workflow_id)
                } else {
                    None
                };
                if let Some(taken) = &taken {
                    if let Err(error) = self.save(inner) {
                        inner
                            .state
                            .pending_switches
                            .insert(spec.workflow_id.clone(), taken.clone());
                        return Err(error);
                    }
                }
                if let Some(error) = ranking_error {
                    return Err(error);
                }
                let unenforcing = restriction.as_ref().map_err(Clone::clone)?;
                macro_rules! episode_input {
                    ($pin:expr) => {
                        EpisodeInput {
                            review_authors: &spec.review_authors,
                            review_author_models: &spec.review_author_models,
                            fallback: fallback.as_ref(),
                            workflow_id: &spec.workflow_id,
                            request: &req,
                            task: &task,
                            project_id: spec.project_id.as_deref(),
                            input_tokens,
                            max_output_tokens: spec.max_output_tokens,
                            budget_excluded: &budget_excluded,
                            manual: None,
                            start_at: spec.start_at.as_ref(),
                            unenforcing: unenforcing.as_ref(),
                            pin: $pin,
                            offer_switch: offer,
                            accepted: None,
                            strict,
                        }
                    };
                }
                let pending_here = taken.as_ref().filter(|pending| {
                    pending.matches_turn(&spec, &req)
                        && preview_route_switch(
                            &inner.state,
                            &SwitchRouteSpec {
                                workflow_id: spec.workflow_id.clone(),
                                project_id: pending.project_id.clone(),
                                role: pending.role.clone(),
                                stage_id: pending.stage_id.clone(),
                                target_instance_id: Some(pending.selection.instance_id.clone()),
                                target_model: Some(pending.selection.model.clone()),
                                next_fallback: false,
                                allow_outside_fallback: pending.kind == SwitchKind::OutsideFallback,
                                authorized_kind: None,
                                context: None,
                            },
                            now,
                            Some((&spec, &req)),
                        )
                        .is_ok_and(|p| p.kind == pending.kind)
                });
                let switched_pin = pending_here
                    .map(|p| (p.selection.instance_id.as_str(), p.selection.model.as_str()));
                // A review left with no reviewer is a failed turn, not a suspension: the route
                // goes back to how it stood before this round.
                let route_before = inner.state.routes.get(&spec.workflow_id).cloned();
                let (e, dispatched_switch) = match inner.state.episode(
                    now,
                    &episode_input!(switched_pin
                        .or_else(|| pin.as_ref().map(|(i, m)| (i.as_str(), m.as_str())))),
                ) {
                    Ok(e) => (e, switched_pin.is_some()),
                    // The pinned account cannot run now (out of quota, signed out, over
                    // budget): this turn follows the configured order instead of failing.
                    Err(_) if switched_pin.is_some() => {
                        (inner.state.episode(now, &episode_input!(None))?, false)
                    }
                    Err(err) if pin.is_some() && !spec.strict_pin => {
                        pin_fallback = Some(json!({
                            "instance_id": pin.as_ref().map(|(i, _)| i),
                            "model": pin.as_ref().map(|(_, m)| m),
                            "reason": pin_exclusion(&err),
                        }));
                        pin = None;
                        (inner.state.episode(now, &episode_input!(None))?, false)
                    }
                    Err(err) => return Err(err),
                };
                if !dispatched_switch && pin.is_none() {
                    if let Some(route) = inner.state.routes.get_mut(&spec.workflow_id) {
                        route.stage_id.clone_from(&spec.stage_id);
                    }
                }
                let mut events = inner.state.episode_events(&e, now, false);
                // Work moved on its own off an account that ran out: the completed turn says
                // so ([`quota_fallback_note`]), so a chat reply opens with it.
                if let Some(moved) = events.iter().find(|event| {
                    event.event_type == ev::QUOTA_FELL_BACK
                        && event.payload["mode"] == "automatic"
                        && event.payload["fromReason"] == "out_of_usage"
                }) {
                    // A second hop in the same turn (A, then B, ran out: on to C) keeps the
                    // first account and when it resets; only where the work went changes.
                    match quota_fallback.as_mut() {
                        Some(first) => first["to"] = moved.payload["toAccountId"].clone(),
                        None => {
                            quota_fallback = Some(json!({
                                "from": moved.payload["fromAccountId"],
                                "to": moved.payload["toAccountId"],
                                "resets_at_ms": moved.payload["resetsAt"],
                            }));
                        }
                    }
                }
                let Some(selection) = e.selection().cloned() else {
                    let mut v = e.view();
                    let all_empty_replies = v["suspension"]["reason"]
                        == "all_candidates_unavailable"
                        && !attempts.is_empty()
                        && attempts
                            .iter()
                            .all(|a| a["outcome"] == "failed" && a["empty_reply"] == true);
                    if let Some(failed) = no_reviewer_left(&spec, &v, &attempts, &budget_excluded) {
                        match route_before {
                            Some(before) => {
                                inner.state.routes.insert(spec.workflow_id.clone(), before);
                            }
                            None => {
                                inner.state.routes.remove(&spec.workflow_id);
                            }
                        }
                        self.save(inner)?;
                        return Ok(failed);
                    }
                    if all_empty_replies {
                        match route_before {
                            Some(before) => {
                                inner.state.routes.insert(spec.workflow_id.clone(), before);
                            }
                            None => {
                                inner.state.routes.remove(&spec.workflow_id);
                            }
                        }
                        self.save(inner)?;
                        let error = attempts
                            .last()
                            .map(|a| a["error"].clone())
                            .unwrap_or_else(|| {
                                json!({"kind": "unavailable", "message": "provider completed with an empty reply"})
                            });
                        return Ok(json!({
                            "workflow_id": spec.workflow_id,
                            "status": "failed",
                            "error": error,
                            "selected": Value::Null,
                            "attempts": attempts,
                            "reconcile_required": false,
                        }));
                    }
                    self.save(inner)?;
                    self.emit(events);
                    if let Some(o) = v.as_object_mut() {
                        o.insert("attempts".into(), json!(attempts));
                        // No account can run the turn: every one of them and why, so the person
                        // hears it in the chat at once ([`HubState::unavailable_accounts`]).
                        let mut accounts = inner.state.unavailable_accounts(&e, now);
                        if let Some(why) = tell_own_settings(&mut accounts, &attempts) {
                            let detail = o["suspension"]["detail"].as_str().unwrap_or_default();
                            let detail = json!(format!("{why} {detail}"));
                            // The question about a weaker model has the same text.
                            if o.contains_key("error") {
                                o["error"]["message"] = detail.clone();
                            }
                            o["suspension"]["detail"] = detail;
                        }
                        let mut quota = inner.state.episode_quota_notice(&e, now);
                        if !accounts.is_empty() {
                            if let Some(q) = quota.as_mut() {
                                q["accounts"] = json!(accounts);
                            }
                            o.insert(
                                "accounts_text".into(),
                                json!(crate::health::accounts_lines(&accounts)),
                            );
                            o.insert("accounts".into(), json!(accounts));
                        }
                        if let Some(q) = quota {
                            o.insert("quota".into(), q);
                        }
                    }
                    return Ok(v);
                };
                let inst = inner.state.registry.live(&selection.instance_id)?.clone();
                // Options come from the WebView: only what the model's driver advertises runs.
                // A pinned turn that fell back keeps what the fallback model supports; the rest
                // is dropped and named in the note, never held against the turn.
                let supported = model_options(&inst.driver, &inst.config, &selection.model);
                let options = match &spec.options {
                    Some(options) if pin_fallback.is_some() => {
                        let (kept, dropped) = trim_turn_options(options, &supported, &|id| {
                            pinned
                                .as_ref()
                                .and_then(|(instance_id, model)| {
                                    inner.state.registry.get(instance_id).map(|i| {
                                        model_options(&i.driver, &i.config, model)
                                            .into_iter()
                                            .find(|o| o.id == id)
                                            .map(|o| o.label)
                                    })
                                })
                                .flatten()
                                .unwrap_or_else(|| pin_option_name(id).to_owned())
                        });
                        if let Some(fallback) = pin_fallback.as_mut().and_then(Value::as_object_mut)
                        {
                            fallback.insert("dropped_options".into(), json!(dropped));
                        }
                        kept
                    }
                    Some(options) => {
                        check_turn_options(options, &supported).map_err(HubError::invalid)?;
                        Some(options.clone())
                    }
                    None => {
                        let default_supported =
                            if supported.is_empty() && selection.model.trim().is_empty() {
                                default_turn_option_candidates(&inst, &selection.model)
                            } else {
                                supported
                            };
                        default_role_turn_options(spec.role.as_deref(), &default_supported)
                    }
                };
                let fence = inner.attempts.begin(
                    &spec.workflow_id,
                    inst.instance_id.as_str(),
                    &selection.model,
                    now,
                )?;
                let estimate = (inst.billing == Billing::Api)
                    .then(|| {
                        inner.state.cost.estimate(
                            &selection.model,
                            input_tokens,
                            spec.max_output_tokens,
                        )
                    })
                    .flatten();
                let spend_over_limit_before_hold = spec
                    .project_id
                    .as_deref()
                    .filter(|p| !p.is_empty())
                    .is_some_and(|p| inner.state.cost.project_month_over_limit(p, now));
                if inst.billing == Billing::Api {
                    let attr = Attribution {
                        attempt_id: &fence.attempt_id,
                        instance_id: inst.instance_id.as_str(),
                        workflow_id: &spec.workflow_id,
                        project_id: spec.project_id.as_deref(),
                    };
                    let hard = inner
                        .state
                        .cost
                        .hard_caps_apply(&spec.workflow_id, spec.project_id.as_deref());
                    let reserve = if hard {
                        inner.state.cost.reserve(&attr, estimate, now)
                    } else {
                        inner.state.cost.reserve(&attr, estimate.or(Some(0)), now)
                    };
                    if let Err(denial) = reserve {
                        let _ = inner.attempts.finish(&fence);
                        budget_excluded.insert(inst.instance_id.fold_key());
                        events.push(
                            ProviderEvent::new(
                                ev::BUDGET_DENIED,
                                json!({"workflowId": spec.workflow_id, "accountId": inst.instance_id, "model": selection.model, "denial": denial}),
                            )
                            .tag(ev::TAG_WORKFLOW, spec.workflow_id.clone())
                            .tag(ev::TAG_INSTANCE, inst.instance_id.as_str()),
                        );
                        attempts.push(
                            json!({"instance_id": inst.instance_id, "outcome": "budget_denied"}),
                        );
                        self.save(inner)?;
                        self.emit(events);
                        continue;
                    }
                }
                let mut ctx = match self.context(&inst) {
                    Ok(c) => c,
                    Err(err) => {
                        let _ = inner.attempts.finish(&fence);
                        inner.state.cost.release(&fence.attempt_id);
                        self.save(inner)?;
                        self.emit(events);
                        return Err(err);
                    }
                };
                ctx.cwd = cwd.clone();
                // `TAMMA_SANDBOX_WRITE_ROOTS`, read for each attempt. A value that names a
                // folder that is not absolute or not there refuses the turn (fail closed).
                match tamma_core::sandbox_write_roots::from_env() {
                    Ok(roots) => {
                        ctx.sandbox_write_roots = roots.unwrap_or_default();
                        ctx.read_roots.clone_from(&spec.approval_policy.read_roots);
                        ctx.dial = Some(spec.approval_policy.dial);
                        // Only Claude Code (its shell commands, on macOS) and Codex take the
                        // roots; say so when another driver runs a turn with them set.
                        if !ctx.sandbox_write_roots.is_empty()
                            && !matches!(inst.driver, DriverKind::ClaudeAgent | DriverKind::Codex)
                        {
                            tracing::warn!(
                                instance_id = inst.instance_id.as_str(),
                                driver = ?inst.driver,
                                "TAMMA_SANDBOX_WRITE_ROOTS is set but this driver cannot cap writes; the turn runs without the cap"
                            );
                        }
                    }
                    Err(err) => {
                        let _ = inner.attempts.finish(&fence);
                        inner.state.cost.release(&fence.attempt_id);
                        self.save(inner)?;
                        self.emit(events);
                        return Err(write_roots_refused(&err));
                    }
                }
                // A4: the run's scratch folder is the agent's temporary folder, so its temp
                // files stay in the run's data; the real `/tmp` stays outside the run. If a
                // requested scratch folder under Tamma's state root disappeared (for example,
                // removed by a sibling/parent operation), try to recreate it safely via
                // `ensure_private_dir` before failing closed.
                let mut scratch_dir = spec
                    .approval_policy
                    .scratch_dir
                    .as_deref()
                    .filter(|d| {
                        d.is_absolute()
                            && std::fs::symlink_metadata(d).is_ok_and(|m| m.file_type().is_dir())
                    })
                    .map(PathBuf::from);
                if scratch_dir.is_none() {
                    if let (Some(sb), Some(wanted)) =
                        (self.sandbox(), spec.approval_policy.scratch_dir.as_deref())
                    {
                        if let Ok(rel) = wanted.strip_prefix(sb.state_root()) {
                            let segs: Option<Vec<&str>> = rel
                                .components()
                                .map(|c| match c {
                                    std::path::Component::Normal(s) => s.to_str(),
                                    _ => None,
                                })
                                .collect();
                            if let Some(segs) = segs.filter(|s| !s.is_empty()) {
                                if let Ok(dir) = tamma_core::private_dir::ensure_private_dir(
                                    sb.state_root(),
                                    &segs,
                                )
                                .and_then(tamma_core::paths::canonicalize)
                                {
                                    scratch_dir = Some(dir);
                                }
                            }
                        }
                    }
                }
                // A `private_folder` turn: an empty folder for this attempt with a temp folder
                // in it, for the driver and the sandbox only (`cwd`, which the approval rules
                // and Git readings use, stays none). It cannot be made: the turn does not start.
                let private = spec.private_folder && cwd.is_none();
                let own_folder = if private {
                    let made = own_turn_folder(&self.own_turn_folders_root()).and_then(|f| {
                        let temp = f.path().join(OWN_TURN_TEMP);
                        std::fs::create_dir(&temp).ok().map(|()| (f, temp))
                    });
                    if made.is_none() {
                        let _ = inner.attempts.finish(&fence);
                        inner.state.cost.release(&fence.attempt_id);
                        self.save(inner)?;
                        self.emit(events);
                        return Err(HubError::internal(
                            "could not make a private folder for this turn; it did not start",
                        ));
                    }
                    made
                } else {
                    None
                };
                let (own_folder, turn_root, scratch_dir) = match own_folder {
                    Some((folder, temp)) => {
                        let root = folder.path().to_path_buf();
                        ctx.cwd = Some(root.clone());
                        (Some(folder), Some(root), Some(temp))
                    }
                    None => (None, cwd.clone(), scratch_dir),
                };
                if let Some(dir) = &scratch_dir {
                    ctx.env = ctx.env.with_scratch_dir(dir);
                }
                if let Some(e) = exec {
                    e.record_xdg_config_home(ctx.env.get("XDG_CONFIG_HOME"));
                    e.record_inherited_env(
                        ctx.env.vars().iter().map(|(k, v)| (k.as_str(), v.as_str())),
                    );
                    e.record_claude_config_dir(ctx.env.get("CLAUDE_CONFIG_DIR"));
                }
                let driver = self.factory.driver(&inst);
                let caps = driver.capabilities(&ctx);
                let sandbox_candidate = if caps.supports_command_sandbox {
                    match (self.sandbox(), &turn_root, &scratch_dir) {
                        (Some(sb), Some(run_root), Some(scratch)) => {
                            Some((sb, run_root.clone(), scratch.clone()))
                        }
                        (Some(_), Some(_), None) if spec.require_command_sandbox => {
                            let _ = inner.attempts.finish(&fence);
                            inner.state.cost.release(&fence.attempt_id);
                            self.save(inner)?;
                            self.emit(events);
                            return Err(HubError::internal(
                                "this turn's sandbox scratch folder is unavailable; the turn did not start",
                            ));
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                if (spec.require_approval_gate && !caps.asks_before_actions)
                    || !caps.satisfies_request(
                        spec.allowed_tools.as_deref(),
                        spec.require_builtin_web_disabled,
                    )
                {
                    // Defence in depth: routing already excluded non-enforcing accounts, but
                    // capabilities can change between the gate and dispatch. Never dispatch.
                    let _ = inner.attempts.finish(&fence);
                    inner.state.cost.release(&fence.attempt_id);
                    self.save(inner)?;
                    self.emit(events);
                    if spec.require_approval_gate && !caps.asks_before_actions {
                        return Err(approval_gate_required(
                            &program_display_label(&inst),
                            &[],
                            &attempts,
                        ));
                    }
                    return Err(restrictions_unenforced(&attempts));
                }
                // A recovery trial is recorded once it will really be sent (after the budget
                // reservation and the account's context), so a trial that then fails still
                // counts and the next one waits for the next reset time.
                if e.decisions
                    .iter()
                    .any(|d| d.position == selection.position && d.recovery_trial)
                {
                    if let Some(b) = inner.state.usage_mut(&inst).hard_block.as_mut() {
                        b.recovery_trial_used = true;
                        b.last_trial_ms = Some(now);
                        b.manual_pass_for = None;
                    }
                }
                // A review starts a fresh session: it never resumes or is handed the author's
                // conversation, whichever account it lands on — even when the caller named no
                // authors (any reviewer-role turn). So does a turn that asks for one, except
                // that it is handed what an attempt at the same step did before it stopped.
                // Any other turn gets the lineage, with only this request's stopped attempts.
                let lineage = if !is_review(&spec) {
                    match inner
                        .state
                        .lineage_mut_for_project(&spec.workflow_id, spec.project_id.as_deref())
                    {
                        Ok(l) if spec.fresh_session => {
                            l.pending_interruptions(spec.stage_id.as_deref())
                        }
                        Ok(l) => l.for_request(&crate::handoff::request_key(&spec.input)),
                        Err(err) => {
                            let _ = inner.attempts.finish(&fence);
                            inner.state.cost.release(&fence.attempt_id);
                            self.save(inner)?;
                            self.emit(events);
                            return Err(err);
                        }
                    }
                } else {
                    Lineage::new(&spec.workflow_id)
                };
                let mut lineage = lineage;
                // What the lineage keeps on disk ends here: anything after it was carried from
                // memory for a Tamma AI step and never appears in a record or an event.
                let kept_head = lineage.head();
                for run in &carried {
                    lineage.record_run(run.clone(), inst.credential_generation, None);
                }
                // A CLI finds a session by its folder, and a private folder is new each
                // attempt: such a turn is planned with no session to resume, so it is handed
                // every earlier run of its work.
                let native_resume = caps.native_resume && !private;
                let mut handoff = lineage.plan(
                    uuid::Uuid::now_v7().to_string(),
                    inst.instance_id.as_str(),
                    inst.credential_generation,
                    native_resume && caps.handoff_injection,
                    now,
                );
                let applied_switch = pending_here.filter(|pending| {
                    dispatched_switch
                        && selection
                            .instance_id
                            .eq_ignore_ascii_case(&pending.selection.instance_id)
                        && selection.model == pending.selection.model
                });
                if let Some(pending) = applied_switch {
                    handoff.generator = "orchestrator_handoff".into();
                    handoff.supplied_context.clone_from(&pending.context);
                }
                if spec
                    .required_session
                    .as_ref()
                    .is_some_and(|(account, session)| {
                        account != inst.instance_id.as_str()
                            || handoff.target_native_thread_id.as_ref() != Some(session)
                    })
                {
                    let _ = inner.attempts.finish(&fence);
                    inner.state.cost.release(&fence.attempt_id);
                    self.save(inner)?;
                    return Err(HubError::conflict("The coding session is unavailable")
                        .with_data(json!({"reason":"report_session_unavailable"})));
                }
                if handoff.has_prompt() {
                    // A Tamma AI step's event names no step detail and no carried run.
                    let shown = kept_handoff(&handoff, spec.ephemeral, kept_head);
                    let continues = if spec.ephemeral {
                        Value::Null
                    } else {
                        continued_run(&lineage, &handoff.covered_runs)
                    };
                    events.push(
                        ProviderEvent::new(
                            ev::HANDOFF_PREPARED,
                            json!({
                                "workflowId": spec.workflow_id, "handoffId": shown.handoff_id,
                                "targetInstanceId": shown.target_instance_id, "strategy": shown.strategy,
                                "coveredRuns": shown.covered_runs, "throughOrdinal": shown.through_ordinal,
                                "checkpointId": shown.checkpoint_id, "resumesNativeThread": shown.target_native_thread_id.is_some(),
                                "summaryBytes": handoff.summary.len(), "generator": shown.generator,
                                "continues": continues,
                                "fromInstanceId": switched_from(&e, &selection)
                                    .or_else(|| handed_from(&lineage, &shown.covered_runs)),
                            }),
                        )
                        .tag(ev::TAG_WORKFLOW, spec.workflow_id.clone())
                        .tag(ev::TAG_INSTANCE, inst.instance_id.as_str()),
                    );
                }
                let sandbox_read_only = spec.approval_policy.sandbox_read_only
                    || spec
                        .allowed_tools
                        .as_deref()
                        .is_some_and(crate::tool_allowlist::is_strictly_read_only);
                let local_server =
                    self.local_test_server_enabled() && !private && !sandbox_read_only;
                let tools_enabled = spec.allowed_tools.as_deref() != Some(&[]);
                let no_sandbox_reason = compute_no_sandbox_reason(
                    spec.allowed_tools.as_deref(),
                    sandbox_candidate.is_some(),
                    caps.supports_command_sandbox,
                    self.sandbox().is_some(),
                    || self.sandbox_unavailable_reason(),
                    turn_root.is_some(),
                )
                .map(|reason| (reason, caps.asks_before_actions));
                let launched_model = inst
                    .effective_model(&selection.model)
                    .unwrap_or(&selection.model)
                    .to_owned();
                let continued_native_thread = if !is_review(&spec)
                    && handoff.target_native_thread_id.is_none()
                    && native_resume
                {
                    spec.resume_session_if_same
                        .as_ref()
                        .filter(|(acct, model, thread_id)| {
                            !thread_id.is_empty()
                                && acct == inst.instance_id.as_str()
                                && model == launched_model.as_str()
                        })
                        .map(|(_, _, thread_id)| thread_id.clone())
                } else {
                    None
                };
                let request = TurnRequest {
                    workflow_id: spec.workflow_id.clone(),
                    attempt_id: fence.attempt_id.clone(),
                    model: launched_model,
                    input: turn_request_input(
                        cwd.as_deref(),
                        tools_enabled,
                        local_server,
                        &spec.input,
                    ),
                    native_thread_id: handoff
                        .target_native_thread_id
                        .clone()
                        .or(continued_native_thread),
                    handoff: handoff.has_prompt().then_some(handoff),
                    max_output_tokens: spec.max_output_tokens,
                    mcp_servers: spec.mcp_servers.clone(),
                    fork_session: false,
                    allowed_tools: spec.allowed_tools.clone(),
                    max_turns: forwarded_max_turns(
                        &inst.driver,
                        caps.enforces_max_turns,
                        spec.max_turns,
                    ),
                    options,
                    no_native_agents: spec.role.as_deref() == Some(ORCHESTRATOR_ROLE),
                    own_mcp_only: crate::roles::recorded_role(spec.role.as_deref())
                        != "orchestrator",
                    private_folder: private,
                    sandbox_read_only,
                    require_approval_gate: spec.require_approval_gate,
                    require_builtin_web_disabled: spec.require_builtin_web_disabled,
                    require_command_sandbox: spec.require_command_sandbox,
                };
                if exec.is_some_and(|e| e.cancel.is_cancelled()) {
                    let _ = inner.attempts.finish(&fence);
                    inner.state.cost.release(&fence.attempt_id);
                    self.save(inner)?;
                    self.emit(events);
                    return Ok(json!({
                        "workflow_id": spec.workflow_id,
                        "status": "cancelled",
                        "selected": selection,
                        "attempts": attempts,
                    }));
                }
                let route_before = applied_switch.map(|_| {
                    inner.state.routes.insert(
                        spec.workflow_id.clone(),
                        WorkflowRoute {
                            review_authors: spec.review_authors.clone(),
                            review_author_models: spec.review_author_models.clone(),
                            one_turn: true,
                            picked: false,
                            accepted: false,
                            workflow_id: spec.workflow_id.clone(),
                            request: req.clone(),
                            task: task.clone(),
                            project_id: spec.project_id.clone(),
                            chain_id: e.chain_id.clone(),
                            chain_revision: e.chain_revision,
                            current: Some(selection.clone()),
                            via_failover: false,
                            manual_model: true,
                            suspended: None,
                            stage_id: spec.stage_id.clone(),
                        },
                    )
                });
                // A dispatched resume may advance Claude's total even if no result reaches
                // settlement. Persist the invalidation before giving the driver the turn.
                let account = inst.instance_id.fold_key();
                let resumed_session = request
                    .native_thread_id
                    .as_deref()
                    .filter(|s| !s.is_empty() && inst.driver == DriverKind::ClaudeAgent);
                let prior_watermark = resumed_session
                    .and_then(|session| inner.state.take_claude_watermark(&account, session));
                if let Err(error) = self.save(inner) {
                    if let Some((session, total)) = resumed_session.zip(prior_watermark) {
                        inner
                            .state
                            .claude_cost_totals
                            .entry(account)
                            .or_default()
                            .insert(session.to_owned(), total);
                    }
                    if let Some(previous) = route_before {
                        inner.state.routes.remove(&spec.workflow_id);
                        if let Some(route) = previous {
                            inner.state.routes.insert(spec.workflow_id.clone(), route);
                        }
                    }
                    let _ = inner.attempts.finish(&fence);
                    inner.state.cost.release(&fence.attempt_id);
                    return Err(error);
                }
                self.emit(events);
                let fallback_reason = fallback_reason(&e.decisions, selection.position);
                let weak = e.standing.get(selection.position) == Some(&Standing::Weak);
                let executed_role =
                    crate::roles::routing_role(e.role.as_deref().unwrap_or(ORCHESTRATOR_ROLE));
                if let Some(exec_ctx) = exec {
                    let work_level = (spec.approval_policy.worktree_edits
                        || spec.role.as_deref().is_some_and(|r| {
                            matches!(
                                crate::roles::recorded_role(Some(r)).as_str(),
                                "developer"
                                    | "coding"
                                    | "coder"
                                    | "implementer"
                                    | "debugging"
                                    | "debugger"
                                    | "fixer"
                            )
                        }))
                    .then_some(40u8);
                    inner.live_controls.insert(
                        fence.attempt_id.clone(),
                        LiveAttemptControl {
                            workflow_id: spec.workflow_id.clone(),
                            instance_fold: inst.instance_id.fold_key(),
                            work_level,
                            control: exec_ctx.cancel.clone(),
                            revocation_reason: exec_ctx.revocation_reason_slot(),
                        },
                    );
                }
                Dispatch {
                    ctx,
                    driver,
                    request,
                    fence,
                    selection,
                    credential_generation: inst.credential_generation,
                    spend_over_limit_before_hold,
                    prior_watermark,
                    started_at_ms: self.now(),
                    started: std::time::Instant::now(),
                    person_wait_ms: 0,
                    fallback_reason,
                    weak,
                    executed_role,
                    sandbox_candidate,
                    no_sandbox_reason,
                    _own_folder: own_folder,
                }
            };

            struct LiveControlGuard<'a> {
                hub: &'a ProviderHub,
                attempt_id: String,
            }
            impl Drop for LiveControlGuard<'_> {
                fn drop(&mut self) {
                    self.hub.lock().live_controls.remove(&self.attempt_id);
                }
            }
            let _live_control_guard = LiveControlGuard {
                hub: self,
                attempt_id: dispatch.fence.attempt_id.clone(),
            };

            if let Some(e) = exec {
                e.reset_tool_activity();
                e.sandbox_controller().reset_for_attempt();
                // The CLI this attempt runs, for its session start (its version as kept: a
                // reading runs in the background, never on the turn's path).
                e.record_cli(Self::turn_cli(&dispatch.ctx));
                e.record_active_account(dispatch.ctx.instance.instance_id.as_str());
                if let Some((sb, run_root, scratch)) = dispatch.sandbox_candidate.take() {
                    let built = if dispatch.request.sandbox_read_only {
                        sb.build_read_only_turn_policy(&run_root, &scratch)
                    } else {
                        let write_roots = &dispatch.ctx.sandbox_write_roots;
                        let write_roots =
                            (!write_roots.is_empty()).then_some(write_roots.as_slice());
                        sb.build_turn_policy(&run_root, &scratch, write_roots)
                    };
                    match built {
                        Ok((policy, read_only)) => {
                            match sb.verify_turn(&policy) {
                                Ok(receipt) => {
                                    tracing::debug!(
                                        backend = receipt.backend().code(),
                                        spawn_id = receipt.spawn_id(),
                                        "turn sandbox verified for dispatch"
                                    );
                                    // A private-folder or read-only turn only reads/answers: it runs
                                    // no servers.
                                    let local_server = self.local_test_server_enabled()
                                        && !dispatch.request.private_folder
                                        && !dispatch.request.sandbox_read_only;
                                    e.sandbox_controller().set_prepared(
                                        crate::sandbox::PreparedTurnSandbox {
                                            sandbox: sb,
                                            policy,
                                            read_only,
                                            receipt,
                                            local_server,
                                        },
                                    );
                                }
                                Err(err) => {
                                    if spec.require_command_sandbox {
                                        tracing::warn!(
                                            code = err.code(),
                                            "turn sandbox verification failed; failing closed"
                                        );
                                        let mut inner = self.lock();
                                        let _ = inner.attempts.finish(&dispatch.fence);
                                        inner.state.cost.release(&dispatch.fence.attempt_id);
                                        let _ = self.save(&inner);
                                        let msg = match err.protected_symlink_name() {
                                        Some(name) => format!(
                                            "command sandbox cannot protect `{name}` because it is \
                                             a symbolic link inside a writable checkout folder on \
                                             Linux (confined commands could remove or replace the \
                                             link); replace the `{name}` symlink with a real file \
                                             or folder, or run read-only"
                                        ),
                                        None => "command sandbox verification failed for this turn; \
                                                 it did not start"
                                            .to_owned(),
                                    };
                                        return Err(HubError::internal(msg));
                                    }
                                    e.sandbox_controller().note_no_sandbox(
                                        crate::sandbox::NoSandboxReason::TurnSetupFailed,
                                    );
                                    tracing::warn!(
                                        code = err.code(),
                                        "turn sandbox verification failed; staying unverified"
                                    );
                                }
                            }
                        }
                        Err(err) => {
                            if spec.require_command_sandbox {
                                tracing::warn!(
                                    code = err.code(),
                                    "turn sandbox policy rejected; failing closed"
                                );
                                let mut inner = self.lock();
                                let _ = inner.attempts.finish(&dispatch.fence);
                                inner.state.cost.release(&dispatch.fence.attempt_id);
                                let _ = self.save(&inner);
                                return Err(HubError::internal(
                                    "command sandbox policy could not be built for this turn; it did not start",
                                ));
                            }
                            e.sandbox_controller()
                                .note_no_sandbox(crate::sandbox::NoSandboxReason::TurnSetupFailed);
                            tracing::warn!(
                                code = err.code(),
                                "turn sandbox policy rejected; staying unverified"
                            );
                        }
                    }
                } else if let Some((reason, asks)) = dispatch.no_sandbox_reason {
                    e.sandbox_controller()
                        .note_no_sandbox_with_approval(reason, asks);
                }
            }

            let pre_start_verdict = {
                let is_metered_api = dispatch.ctx.instance.billing == Billing::Api;
                let driver_wire = dispatch.ctx.instance.driver.wire();
                let write_turn = spec.approval_policy.worktree_edits
                    || spec.role.as_deref().is_some_and(|r| {
                        matches!(
                            crate::roles::recorded_role(Some(r)).as_str(),
                            "developer"
                                | "coding"
                                | "coder"
                                | "implementer"
                                | "debugging"
                                | "debugger"
                                | "fixer"
                        )
                    });
                let lowered_dial = self
                    .lock()
                    .lowered_workflows
                    .get(&spec.workflow_id)
                    .copied();
                let work_level = write_turn.then_some(40u8);
                let gate = self.pre_start_gate();
                gate.check(&crate::pre_start::PreStartRequest {
                    workflow_id: &spec.workflow_id,
                    project_id: spec.project_id.as_deref(),
                    role: spec.role.as_deref(),
                    stage_id: spec.stage_id.as_deref(),
                    instance_id: dispatch.ctx.instance.instance_id.as_str(),
                    driver: &driver_wire,
                    is_metered_api,
                    attempt_index: attempts.len(),
                    write_turn,
                    work_level,
                    lowered_dial,
                    spend_over_limit: dispatch.spend_over_limit_before_hold,
                })
            };
            if let crate::pre_start::PreStartVerdict::Deny { code, message } = pre_start_verdict {
                let mut inner = self.lock();
                let _ = inner.attempts.finish(&dispatch.fence);
                inner.state.cost.release(&dispatch.fence.attempt_id);
                let _ = self.save(&inner);
                return Err(HubError::conflict(message.clone()).with_data(
                    crate::pre_start::PreStartVerdict::denial_payload(code, &message),
                ));
            }

            let (tamma_configured, handshake) =
                self.arm_mcp_handshake(&dispatch.ctx, &mut dispatch.request);
            let result = crate::mcp_config::private_agent_config(
                &dispatch.ctx.profile_root,
                &mut dispatch.request.mcp_servers,
            )
            .and_then(|_file| match exec {
                Some(e) => dispatch
                    .driver
                    .run_turn_streaming(&dispatch.ctx, &dispatch.request, e),
                None => dispatch.driver.run_turn(&dispatch.ctx, &dispatch.request),
            })
            .map_err(|e| stopped_only_by_tamma(e, exec));

            // Only fail over on empty zero-work output for strictly tool-disabled turns or
            // read-only review turns where we have positive proof that no tool activity ran.
            // Never replay a turn that may have executed side-effecting tools.
            let tool_events = exec.is_some_and(TurnExecutionContext::take_tool_activity)
                || matches!(&result, Ok(o) if o.tool_activity);
            // A call the attempt was allowed that may change something counts as work done,
            // even when no tool event streamed before the turn ended.
            let tool_activity =
                tool_events || exec.is_some_and(TurnExecutionContext::allowed_side_effects);
            // A call that may have changed something outside the worktree (a push, a post, a
            // publish): the next account could not see it there and might do it again.
            let reached_outside = exec.is_some_and(TurnExecutionContext::reached_outside);
            let safe_to_replay =
                spec.allowed_tools.as_deref() == Some(&[]) || is_read_only_review(&spec, exec);
            // A reply with nothing in it is a failed turn, never a finished one: the step must
            // not advance on it. It fails over when the turn provably did no work; otherwise it
            // stops (the work may have changed files) and the caller asks.
            // A reply that is only a tool call never fails: the turn ran tools. Output tokens
            // with no text and no tool call is a silent reply (the budget went to hidden
            // reasoning, or the reply was cut off or filtered).
            // An allowed change with no tool event is not a tool-only reply: it fails, and as
            // it may have changed something it stops rather than replays.
            let empty_reply = (!tool_events || is_read_only_review(&spec, exec))
                && matches!(&result, Ok(outcome) if contentless(&outcome.output));
            let empty_no_work = empty_reply && safe_to_replay;
            let (result, failed_outcome) = if empty_reply {
                let mut err = ProviderError::new(
                    ErrorKind::Unavailable,
                    "provider completed with an empty reply",
                )
                .with_code(crate::driver::ReasonCode::EmptyReply);
                err.outcome_uncertain = !empty_no_work;
                (Err(err), result.ok())
            } else {
                (result, None)
            };
            // A tool-using attempt that stopped partway: what it did, read before the hub lock
            // (Git runs here), for whichever account takes the request next. Not when a person
            // cancelled it, or it failed for a reason nobody knows: nothing continues those.
            let mut interruption = match &result {
                Err(err)
                    if tool_activity
                        && !is_review(&spec)
                        && !matches!(err.kind, ErrorKind::Cancelled | ErrorKind::Unknown) =>
                {
                    let tools = exec
                        .map(TurnExecutionContext::take_tool_log)
                        .unwrap_or_default();
                    let workspace = cwd
                        .as_deref()
                        .map(|dir| crate::continuation::workspace(dir, step_base.as_deref()))
                        .unwrap_or_default();
                    Some(
                        Interruption::new(
                            err.kind,
                            spec.stage_id.clone(),
                            workspace.files_changed,
                            tools,
                        )
                        .with_workspace(workspace.branch, step_base.clone())
                        .for_request(&spec.input),
                    )
                }
                _ => None,
            };

            let observed = exec.map(|e| e.take_rate_limits()).unwrap_or_default();
            let tamma_tools = exec
                .map(TurnExecutionContext::take_tamma_tools)
                .unwrap_or_default();
            let hooks_off = exec.is_some_and(TurnExecutionContext::take_hooks_off);
            let left_out = exec
                .map(TurnExecutionContext::take_files_left_out)
                .unwrap_or_default();
            let handshake_armed = handshake.is_some();
            let listed = handshake.and_then(HandshakeSlot::take);
            // Taken after every attempt, so the next attempt starts from none.
            let spent = exec.and_then(TurnExecutionContext::take_usage);
            let now = self.now();
            let mut guard = self.lock();
            let inner = &mut *guard;
            if hooks_off {
                self.note_hooks_off(inner, &dispatch.selection.instance_id);
            }
            self.note_files_left_out(inner, &dispatch.selection.instance_id, left_out);
            if !observed.is_empty() {
                // Only the account this turn ran on (generations never repeat for an id, so a
                // removed account's late limits never land on a new one under the same name).
                if let Some(i) = inner
                    .state
                    .registry
                    .live(&dispatch.selection.instance_id)
                    .ok()
                    .filter(|i| {
                        i.credential_generation == dispatch.ctx.instance.credential_generation
                            && i.instance_nonce == dispatch.ctx.instance.instance_nonce
                    })
                    .cloned()
                {
                    inner
                        .state
                        .usage_mut(&i)
                        .observe_rate_limits(&observed, now);
                }
            }
            let finished = inner.attempts.finish(&dispatch.fence).is_ok();
            if !finished
                || !inner.state.same_account(
                    &dispatch.selection.instance_id,
                    dispatch.credential_generation,
                    &dispatch.ctx.instance.instance_nonce,
                )
            {
                inner.state.cost.mark_uncertain(&dispatch.fence.attempt_id);
                self.save(inner)?;
                return Err(HubError::conflict(
                    "the attempt was superseded (account removed, signed out or re-fenced); its late result was discarded",
                ));
            }
            // The time the attempt waited on a person, for its usage record whether it finished
            // or failed (a failed attempt's duration includes the wait too).
            if let Some(e) = exec {
                let waited = e
                    .person_wait()
                    .waited_between(Some(dispatch.started), e.now());
                dispatch.person_wait_ms = u64::try_from(waited.as_millis()).unwrap_or(u64::MAX);
            }
            match result {
                Ok(outcome) => {
                    self.note_tamma_tools(
                        inner,
                        &dispatch,
                        &crate::mcp_visibility::Attempt {
                            tamma_configured,
                            restricted: spec.allowed_tools.is_some(),
                            driver: &dispatch.ctx.instance.driver,
                            seen: &tamma_tools,
                            listed,
                            handshake_armed,
                        },
                        now,
                    );
                    let mut v = self.settle_success(inner, &spec, &dispatch, outcome, now)?;
                    attempts.push(json!({"instance_id": dispatch.selection.instance_id, "outcome": "completed"}));
                    if let Some(o) = v.as_object_mut() {
                        o.insert("attempts".into(), json!(attempts));
                        let mut own_pin_note = None;
                        if let Some(mut fallback) = pin_fallback.take() {
                            fallback["note"] = json!(pin_fallback_note(
                                inner,
                                &fallback,
                                &dispatch.selection.instance_id,
                                &dispatch.selection.model
                            ));
                            if fallback["reason"]
                                == crate::driver::ReasonCode::OwnToolSettings.as_str()
                            {
                                own_pin_note = fallback["note"].as_str().map(str::to_owned);
                            }
                            o.insert("pin_fallback".into(), fallback);
                        } else if let Some(mut fallback) = quota_fallback.take() {
                            // The account it moved to may have been passed over too.
                            fallback["to"] = json!(dispatch.selection.instance_id);
                            fallback["note"] = json!(quota_fallback_note(inner, &fallback, now));
                            o.insert("quota_fallback".into(), fallback);
                        }
                        if let Some(note) = own_settings_note(
                            inner,
                            &attempts,
                            own_pin_note.as_deref(),
                            &dispatch.selection,
                        ) {
                            o.insert("own_settings_note".into(), json!(note));
                        }
                    }
                    return Ok(v);
                }
                Err(mut err) => {
                    // After tools ran, the request moves on only when that is safe: a read-only
                    // review changed nothing, and an account that ran out of usage or cannot
                    // use its model stopped cleanly — the next one continues the same task in
                    // the same folder, told what was done. Anything else waits for a person.
                    // A read-only review hands over even when its outcome is unknown (the
                    // session ended without a result): it had nothing to apply. Never an
                    // attempt that may have changed something outside the worktree.
                    // A review whose tool acted without asking is not known to be read-only.
                    let read_only_review = is_read_only_review(&spec, exec)
                        && !(err.code == Some(crate::driver::ReasonCode::ClaudeCodeDidNotAsk)
                            && err.outcome_uncertain);
                    let hands_over = tool_activity
                        && !reached_outside
                        && (read_only_review
                            || (!err.outcome_uncertain
                                && interruption.is_some()
                                && err.hands_over_mid_work()
                                && spec.required_session.is_none()));
                    if !hands_over {
                        err.outcome_uncertain |= tool_activity;
                    }
                    if let Some(i) = interruption.take() {
                        let run = interruption_run(&spec, &dispatch, i, now);
                        if spec.ephemeral {
                            carried.push(run);
                        } else {
                            self.record_interruption(inner, &spec, &dispatch, run)?;
                        }
                    }
                    let failed_outcome =
                        failed_outcome.or_else(|| err.partial_outcome.take().map(|b| *b));
                    let rotate = self.settle_failure(
                        inner,
                        &spec,
                        &dispatch,
                        &err,
                        now,
                        &mut budget_excluded,
                        empty_no_work,
                        tool_activity && !hands_over,
                        read_only_review,
                        spent,
                        failed_outcome,
                    )?;
                    let mut attempt = json!({"instance_id": dispatch.selection.instance_id, "outcome": "failed", "error": err});
                    if empty_reply {
                        attempt["empty_reply"] = json!(true);
                    }
                    attempts.push(attempt);
                    if !rotate {
                        let quota = (err.kind == ErrorKind::QuotaExhausted).then(|| {
                            inner.state.quota_notice(
                                &spec.workflow_id,
                                &dispatch.selection.instance_id,
                                err.window_id.clone(),
                                err.resets_at_ms,
                                None,
                                now,
                            )
                        });
                        let mut failed = json!({
                            "workflow_id": spec.workflow_id,
                            "status": "failed",
                            "error": err,
                            "selected": dispatch.selection,
                            "attempts": attempts,
                            "reconcile_required": err.outcome_uncertain || tool_activity,
                            "quota": quota,
                        });
                        if reached_outside {
                            failed["reached_outside"] = json!(true);
                        }
                        return Ok(failed);
                    }
                    if spec.strict_pin {
                        let mut failed = json!({
                            "workflow_id": spec.workflow_id,
                            "status": "failed",
                            "error": err,
                            "selected": dispatch.selection,
                            "attempts": attempts,
                        });
                        if own_settings_refused(&err) {
                            let inst = &dispatch.ctx.instance;
                            let mut accounts = [json!({
                                "account_id": inst.instance_id,
                                "provider": inst.driver.product_name(),
                                "name": named_account(inst).display_name(),
                            })];
                            tell_own_settings(&mut accounts, &attempts);
                            failed["accounts_text"] =
                                json!(crate::health::accounts_lines(&accounts));
                            failed["accounts"] = json!(accounts);
                        }
                        return Ok(failed);
                    }
                    // The pinned account failed mid-turn: the retry follows the configured
                    // order (settle_failure already recorded the block and the exclusion).
                    if let Some((instance_id, model)) = pin.take() {
                        pin_fallback = Some(json!({
                            "instance_id": instance_id,
                            "model": model,
                            "reason": pin_error_reason(&err),
                        }));
                    }
                }
            }
        }
        Err(HubError::internal("failover round limit reached"))
    }

    /// Validates a restricted turn and returns the accounts (fold keys) whose driver cannot
    /// enforce it — `None` for an unrestricted turn. Fails closed with
    /// [`RESTRICTIONS_UNENFORCED`] when no usable account in the effective candidate chain can
    /// enforce the restrictions. Capabilities are read without the hub lock (they may build
    /// contexts).
    /// True if at least one currently admissible (enabled, non-removed) account has a
    /// transport that asks Tamma before running commands or editing files (`asks_before_actions`)
    /// and can enforce a read-only tool allowlist for Tamma's completion checks.
    pub fn has_approval_gated_account(&self) -> bool {
        let instances: Vec<ProviderInstance> = {
            let inner = self.lock();
            inner
                .state
                .registry
                .list(false)
                .into_iter()
                .cloned()
                .collect()
        };
        let read_only = vec!["read".to_owned(), "grep".to_owned(), "glob".to_owned()];
        instances.iter().any(|inst| {
            inst.admissible()
                && self
                    .context(inst)
                    .map(|ctx| {
                        let caps = self.factory.driver(inst).capabilities(&ctx);
                        caps.asks_before_actions && caps.satisfies(Some(&read_only))
                    })
                    .unwrap_or(false)
        })
    }

    /// True if an account uses a local HTTP driver whose active context window is unknown and
    /// may silently drop leading prompt tokens while returning HTTP 200 (`Ollama`, `LmStudio`).
    pub fn is_local_unknown_window_account(&self, account_id: &str) -> bool {
        let inner = self.lock();
        inner.state.registry.get(account_id).is_some_and(|inst| {
            matches!(
                inst.driver,
                crate::ids::DriverKind::Ollama | crate::ids::DriverKind::LmStudio
            )
        })
    }

    /// True if at least one admissible account delivers prompts via stdin/JSON-RPC/HTTP rather
    /// than command-line `argv`.
    pub fn has_non_argv_admissible_account(&self) -> bool {
        let inner = self.lock();
        inner
            .state
            .registry
            .list(false)
            .into_iter()
            .any(|inst| inst.admissible() && !Self::is_argv_prompt_driver(inst))
    }

    /// Account IDs of currently admissible accounts that deliver prompts via command-line
    /// `argv` (`cursor`, `gemini`, or `opencode` without `serve_bridge`).
    pub fn argv_prompt_account_ids(&self) -> Vec<String> {
        let inner = self.lock();
        inner
            .state
            .registry
            .list(false)
            .into_iter()
            .filter(|inst| inst.admissible() && Self::is_argv_prompt_driver(inst))
            .map(|inst| inst.instance_id.as_str().to_owned())
            .collect()
    }

    fn is_argv_prompt_driver(inst: &ProviderInstance) -> bool {
        match inst.driver {
            crate::ids::DriverKind::Cursor | crate::ids::DriverKind::Gemini => true,
            crate::ids::DriverKind::OpenCode => {
                inst.config.get("transport").and_then(Value::as_str) != Some("serve_bridge")
            }
            _ => false,
        }
    }

    /// True if any currently admissible (enabled, non-removed) account delivers prompts via
    /// command-line arguments (`argv`) rather than stdin/JSON-RPC/HTTP (`opencode` without
    /// `serve_bridge`, `cursor`, or `gemini`).
    pub fn has_argv_prompt_account(&self) -> bool {
        let inner = self.lock();
        inner
            .state
            .registry
            .list(false)
            .into_iter()
            .any(|inst| inst.admissible() && Self::is_argv_prompt_driver(inst))
    }

    /// Byte cap for review and pre-merge diffs:
    /// - macOS: always 256 KB (argv handles >600 KB on macOS).
    /// - Linux / Windows: 256 KB unless an admissible argv-based CLI account (`cursor`,
    ///   `gemini`, `opencode` CLI) is enabled, in which case 48 KB (Linux) or 12 KB (Windows)
    ///   so even a quote-heavy JSON-escaped diff plus prompt stays under OS argv limits
    ///   (Linux 128 KB/arg, Windows 32 KB CreateProcessW).
    pub fn review_diff_limit(&self) -> usize {
        #[cfg(target_os = "macos")]
        {
            256 * 1024
        }
        #[cfg(not(target_os = "macos"))]
        {
            if self.has_argv_prompt_account() {
                #[cfg(windows)]
                {
                    12 * 1024
                }
                #[cfg(not(windows))]
                {
                    48 * 1024
                }
            } else {
                256 * 1024
            }
        }
    }

    fn restriction_gate(
        &self,
        spec: &TurnSpec,
        req: &RoutingRequest,
        fallback: Option<&ProviderChain>,
        pending: Option<&PendingSwitch>,
    ) -> Result<Option<BTreeSet<String>>, HubError> {
        if spec.allowed_tools.is_none() && spec.max_turns.is_none() && !spec.require_approval_gate {
            return Ok(None);
        }
        crate::driver::validate_restrictions(spec.allowed_tools.as_deref(), spec.max_turns)
            .map_err(|e| {
                let reason = if spec.max_turns == Some(0) {
                    "provider_turn.invalid_turn_budget"
                } else {
                    "provider_turn.invalid_tool_allowlist"
                };
                HubError::invalid(e.message).with_data(json!({ "reason": reason }))
            })?;
        // `max_turns` alone never excludes any account or driver: drivers that enforce it
        // natively apply it, and others run without a turn cap.
        if spec.allowed_tools.is_none() && !spec.require_approval_gate {
            return Ok(None);
        }
        let strict = spec.strict_pin && spec.model.is_some();
        let (instances, candidate_ids, route_current_id) = {
            let inner = self.lock();
            let mut candidate_ids: Vec<String> = inner
                .state
                .resolve_turn_chain(
                    req,
                    fallback,
                    &spec.review_authors,
                    &spec.review_author_models,
                    strict,
                )
                .map(|c| {
                    let studio_policy = req
                        .role
                        .as_ref()
                        .filter(|_| !strict)
                        .and_then(|role| inner.state.chains.chains.get(&format!("desktop-{role}")))
                        .and_then(|ch| ch.policy.role_models.as_ref());
                    c.entries
                        .into_iter()
                        .filter(|e| {
                            let role_ok = strict
                                || [&req.role, &req.task_type]
                                    .into_iter()
                                    .flatten()
                                    .all(|role| {
                                        !e.deny_roles.contains(role)
                                            && (e.allow_roles.is_empty()
                                                || e.allow_roles.contains(role))
                                    });
                            role_ok
                                && inner
                                    .state
                                    .registry
                                    .get(&e.instance_id)
                                    .is_some_and(|inst| {
                                        let model_ok = inst.catalog_builtin
                                            || e.model.is_empty()
                                            || inst.models.is_empty()
                                            || inst.models.contains(&e.model);
                                        let role_model_ok = c
                                            .policy
                                            .role_models
                                            .iter()
                                            .chain(studio_policy)
                                            .all(|policy| policy.permits(inst, &e.model));
                                        inst.admissible() && model_ok && role_model_ok
                                    })
                        })
                        .map(|e| e.instance_id)
                        .collect()
                })
                .unwrap_or_default();
            if let Some(pending) = pending {
                candidate_ids.insert(0, pending.selection.instance_id.clone());
            }
            let route_current_id = inner
                .state
                .routes
                .get(&spec.workflow_id)
                .and_then(|r| r.current.as_ref())
                .map(|sel| sel.instance_id.clone());
            let instances: Vec<ProviderInstance> = inner
                .state
                .registry
                .list(false)
                .into_iter()
                .cloned()
                .collect();
            (instances, candidate_ids, route_current_id)
        };
        let mut unenforcing = BTreeSet::new();
        let mut usable = false;
        let mut asks_keys: BTreeSet<String> = BTreeSet::new();
        let mut eligible_labels: Vec<String> = Vec::new();
        for inst in &instances {
            let (asks, enforces) = self
                .context(inst)
                .map(|ctx| {
                    let caps = self.factory.driver(inst).capabilities(&ctx);
                    let asks = caps.asks_before_actions;
                    let enforces = (!spec.ephemeral || caps.cancellation)
                        && (!spec.require_approval_gate || asks)
                        && caps.satisfies_request(
                            spec.allowed_tools.as_deref(),
                            spec.require_builtin_web_disabled,
                        );
                    (asks, enforces)
                })
                .unwrap_or((false, false));
            if asks {
                asks_keys.insert(inst.instance_id.fold_key());
            }
            if !enforces {
                unenforcing.insert(inst.instance_id.fold_key());
            } else {
                if inst.admissible() {
                    let label = program_display_label(inst);
                    if !eligible_labels.contains(&label) {
                        eligible_labels.push(label);
                    }
                }
                if candidate_ids
                    .iter()
                    .any(|c| c.eq_ignore_ascii_case(inst.instance_id.as_str()))
                {
                    usable = true;
                }
            }
        }
        // When `require_approval_gate` is set, never silently switch away from a primary
        // program that cannot ask before actions: stop before starting and tell the person
        // which program cannot be used and which of their set-up programs can. Skip removed
        // or inadmissible `route.current` so normal failover can run on an active asking account.
        if spec.require_approval_gate {
            let active_route_id = route_current_id.as_deref().filter(|rid| {
                instances
                    .iter()
                    .any(|i| i.instance_id.as_str().eq_ignore_ascii_case(rid) && i.admissible())
            });
            let primary_id = spec
                .model
                .as_ref()
                .map(|m| m.instance_id.as_str())
                .or_else(|| pending.map(|p| p.selection.instance_id.as_str()))
                .or_else(|| spec.start_at.as_ref().map(|s| s.instance_id.as_str()))
                .or(active_route_id)
                .or_else(|| candidate_ids.first().map(String::as_str));
            if let Some(pid) = primary_id {
                if let Some(primary_inst) = instances
                    .iter()
                    .find(|i| i.instance_id.as_str().eq_ignore_ascii_case(pid) && i.admissible())
                {
                    if !asks_keys.contains(&primary_inst.instance_id.fold_key()) {
                        return Err(approval_gate_required(
                            &program_display_label(primary_inst),
                            &eligible_labels,
                            &[],
                        ));
                    }
                }
            }
        }
        if !usable && !candidate_ids.is_empty() {
            if spec.require_approval_gate {
                let first_non_asking = candidate_ids.iter().find_map(|pid| {
                    instances.iter().find(|i| {
                        i.instance_id.as_str().eq_ignore_ascii_case(pid)
                            && i.admissible()
                            && !asks_keys.contains(&i.instance_id.fold_key())
                    })
                });
                if let Some(inst) = first_non_asking {
                    return Err(approval_gate_required(
                        &program_display_label(inst),
                        &eligible_labels,
                        &[],
                    ));
                }
            }
            return Err(restrictions_unenforced(&[]));
        }
        Ok(Some(unenforcing))
    }

    fn settle_success(
        &self,
        inner: &mut Inner,
        spec: &TurnSpec,
        d: &Dispatch,
        mut outcome: TurnOutcome,
        now: i64,
    ) -> Result<Value, HubError> {
        let inst = inner
            .state
            .registry
            .get(&d.selection.instance_id)
            .cloned()
            .ok_or_else(|| HubError::internal("instance vanished"))?;
        if inst.driver == DriverKind::ClaudeAgent {
            outcome.native_thread_id = outcome.native_thread_id.take().filter(|s| !s.is_empty());
        }
        // Record lineage before pruning watermarks so the new session is eligible to resume.
        let run = CanonicalRun {
            ordinal: 0,
            instance_id: inst.instance_id.to_string(),
            model: d.selection.model.clone(),
            // A private-folder turn's session went with its folder: none is kept to resume.
            native_thread_id: outcome
                .native_thread_id
                .clone()
                .filter(|_| !d.request.private_folder),
            input: if spec.ephemeral {
                String::new()
            } else {
                spec.input.clone()
            },
            output: if spec.ephemeral {
                String::new()
            } else {
                outcome.output.clone()
            },
            checkpoint_id: spec.checkpoint_id.clone(),
            at_ms: now,
            handoff_id: None,
            interrupted: None,
        };
        // Reviews have their own lineage and always start a fresh session.
        let review = is_review(spec);
        let lineage_key = if review {
            format!("{}#review", spec.workflow_id)
        } else {
            spec.workflow_id.clone()
        };
        let lineage = inner
            .state
            .lineage_mut_for_project(&lineage_key, spec.project_id.as_deref())?;
        // A Tamma AI step keeps nothing of what it was handed (see [`kept_handoff`]).
        let head = lineage.head();
        let applied = d
            .request
            .handoff
            .as_ref()
            .map(|h| kept_handoff(h, spec.ephemeral, head));
        let ordinal = lineage.record_run(run, d.credential_generation, applied.as_ref());
        if inst.driver == DriverKind::ClaudeAgent {
            outcome.reported_cost_micros =
                inner
                    .state
                    .claude_turn_cost(d, &outcome, !review && !spec.ephemeral);
        }
        let mut events = Vec::new();
        // Single pricing pass for this turn: `turn_usage_record` computes per-model harness costs
        // (honoring provider-reported cost -> per-model rates -> unknown), and feeds the ledger,
        // `COST.TURN.RECORDED`, and `PROVIDER_RUN.FINISH.SUCCEEDED` with that exact same result.
        let effective_pricing = self.pricing_with_price_book(&inner.state.cost.price_book);
        let record =
            self.turn_usage_record_with_pricing(&effective_pricing, spec, d, &inst, &outcome, now);
        let stored_cost = record.effective_cost_micros();
        let cash = match inst.billing {
            Billing::Api => stored_cost.unwrap_or(0),
            _ => 0,
        };
        let recovered = {
            let u = inner.state.usage_mut(&inst);
            u.ingest_headers(&outcome.headers, now);
            u.record_sample(UsageSample {
                at_ms: now,
                tokens: outcome.usage.total(),
                requests: 1,
                cost_micros: cash,
            });
            u.record_success();
            // A turn that ran on a blocked account (the recovery trial) proves it is back.
            let model = d.selection.model.as_str();
            let cleared = u
                .hard_block
                .take_if(|b| b.model.as_deref().is_none_or(|m| m == model));
            cleared.map(|b| {
                (
                    crate::limits::ResetDetection::at(b.resets_at_ms, now),
                    b.window_id,
                    b.resets_at_ms,
                )
            })
        };
        let limit_events =
            inner
                .state
                .limit_notices(&inst, recovered.clone(), recovered.is_some(), now);
        let recovered = recovered.is_some();
        let mut ledger_events = Vec::new();
        self.settle_turn_ledger(
            inner,
            spec,
            d,
            &inst,
            &outcome,
            &record,
            now,
            false,
            &mut events,
            &mut ledger_events,
        );
        let mut completed = ProviderEvent::new(
                ev::TURN_COMPLETED,
                json!({
                    "workflowId": spec.workflow_id, "accountId": inst.instance_id, "model": d.selection.model,
                    "role": recorded_role(spec),
                    "attemptId": d.fence.attempt_id, "ordinal": ordinal, "usage": outcome.usage,
                    "handoffId": d.request.handoff.as_ref().map(|h| h.handoff_id.clone()),
                    "resumedNativeThread": d.request.native_thread_id.is_some(),
                }),
            )
            .tag(ev::TAG_WORKFLOW, spec.workflow_id.clone())
            .tag(ev::TAG_INSTANCE, inst.instance_id.as_str());
        let models = attach_finish_cost_and_models(&mut completed.payload, &record, d, &inst);
        let review = inner.state.review_check(
            &inst,
            models.resolved.as_deref().unwrap_or_default(),
            models.reported.as_deref(),
            spec,
            d.weak,
        );
        if let Some(review) = review {
            completed.payload["reviewer_independence"] = json!(review.independence);
            completed.payload["reviewer_independence_basis"] = json!(review.basis);
            completed.payload["reviewer_independence_failed"] = json!(review.failed);
        }
        // Whether the reviewer's model is one Tamma suggests: the reported model, else the
        // resolved one.
        let reviewer_model_listed = inner.state.reviewer_model_listed(
            &Selection {
                model: models.route().unwrap_or_default().to_owned(),
                ..d.selection.clone()
            },
            &spec.review_authors,
        );
        if let Some(listed) = reviewer_model_listed {
            completed.payload["reviewer_model_listed"] = json!(listed);
        }
        events.push(completed);
        events.push(role_resolved_event(
            spec,
            d,
            &inst,
            &models,
            &record.trace,
            review,
            reviewer_model_listed,
        ));
        events.push(usage_recorded(&record, spec, &inst));
        events.extend(ledger_events);
        if recovered {
            events.push(inner.state.account_event(
                ev::QUOTA_RECOVERED,
                &inst,
                now,
                json!({"recoveryTrial": true}),
            ));
        } else {
            events.extend(inner.state.account_update(inst.instance_id.as_str(), now));
        }
        events.extend(limit_events);
        self.save(inner)?;
        self.emit(events);
        Ok(json!({
            "workflow_id": spec.workflow_id,
            "status": "completed",
            "selected": d.selection,
            // The role the dispatch that ran was admitted as (D15-1 `executed_role`).
            "executed_role": d.executed_role,
            "provider": inst.driver.display_provider(),
            "vendor": inst.driver.vendor(),
            "output": outcome.output,
            "native_thread_id": outcome
                .native_thread_id
                .clone()
                .filter(|_| !d.request.private_folder),
            "ordinal": ordinal,
            "usage": outcome.usage,
            "handoff": applied,
            "model_requested": models.requested,
            "model_resolved": models.resolved,
            "model_launched": record.trace.launched_model,
            "model_reported": models.reported,
            "aux_models": record.trace.aux_models,
            "reviewer_independence": review.map(|r| r.independence),
            "reviewer_independence_basis": review.map(|r| r.basis),
            "reviewer_independence_failed": review.map(|r| r.failed),
            "reviewer_model_listed": reviewer_model_listed,
        }))
    }

    /// Records one turn's single computed cost into `CostLedger`, settles (or marks uncertain)
    /// its reservation, and produces any `BUDGET_ALERTED` / `COST.RECORDED` events. Shared by
    /// both successful turns and failed attempts that spent tokens.
    #[allow(clippy::too_many_arguments)]
    fn settle_turn_ledger(
        &self,
        inner: &mut Inner,
        spec: &TurnSpec,
        d: &Dispatch,
        inst: &ProviderInstance,
        outcome: &TurnOutcome,
        record: &crate::turn_usage::TurnUsageRecord,
        now: i64,
        keep_uncertain_hold: bool,
        alert_events: &mut Vec<ProviderEvent>,
        cost_events: &mut Vec<ProviderEvent>,
    ) {
        let stored_cost = record.effective_cost_micros();
        let cost_is_provider_reported =
            record.trace.cost_source == Some(crate::turn_usage::CostSource::ProviderReported);
        let usage_id = outcome
            .usage_id
            .clone()
            .unwrap_or_else(|| format!("attempt:{}", d.fence.attempt_id));
        let attr = Attribution {
            attempt_id: &d.fence.attempt_id,
            instance_id: inst.instance_id.as_str(),
            workflow_id: &spec.workflow_id,
            project_id: spec.project_id.as_deref(),
        };
        let price_version = Some(inner.state.cost.price_book.version.clone())
            .filter(|v| !v.is_empty())
            .or_else(|| Some(record.price_table_version.clone()));
        let mut ledger = None;
        match inst.billing {
            Billing::Api => {
                let (bucket, amount) = match stored_cost {
                    Some(a) if cost_is_provider_reported => (Some(Bucket::ActualUsd), a),
                    Some(e) => (Some(Bucket::EstimatedUsd), e),
                    None => (None, 0),
                };
                if let Some(b) = bucket {
                    inner.state.cost.record(
                        &attr,
                        &usage_id,
                        b,
                        amount,
                        price_version.clone(),
                        now,
                    );
                    ledger = Some((b, amount));
                }
                if keep_uncertain_hold {
                    inner.state.cost.mark_uncertain(&d.fence.attempt_id);
                } else {
                    for alert in inner.state.cost.settle(&attr, now) {
                        alert_events.push(
                            ProviderEvent::new(
                                ev::BUDGET_ALERTED,
                                json!({"alert": alert, "workflowId": spec.workflow_id}),
                            )
                            .tag(ev::TAG_WORKFLOW, spec.workflow_id.clone()),
                        );
                    }
                }
            }
            Billing::Subscription => {
                if keep_uncertain_hold {
                    inner.state.cost.mark_uncertain(&d.fence.attempt_id);
                } else {
                    inner.state.cost.release(&d.fence.attempt_id);
                }
                if let Some(v) = stored_cost {
                    inner.state.cost.record(
                        &attr,
                        &usage_id,
                        Bucket::ImputedSubscriptionValueUsd,
                        v,
                        if !cost_is_provider_reported {
                            price_version.clone()
                        } else {
                            None
                        },
                        now,
                    );
                    ledger = Some((Bucket::ImputedSubscriptionValueUsd, v));
                }
            }
            Billing::Local => {
                if keep_uncertain_hold {
                    inner.state.cost.mark_uncertain(&d.fence.attempt_id);
                } else {
                    inner.state.cost.release(&d.fence.attempt_id);
                }
            }
        }
        if let Some((bucket, amount)) = ledger {
            let mut e = ProviderEvent::new(
                ev::COST_RECORDED,
                json!({
                    "workflowId": spec.workflow_id,
                    "accountId": inst.instance_id,
                    "usageId": usage_id,
                    "bucket": bucket,
                    "amountMicros": amount,
                    "amountUsd": format_usd(amount),
                    "priceVersion": price_version,
                }),
            )
            .tag(ev::TAG_WORKFLOW, spec.workflow_id.clone())
            .tag(ev::TAG_INSTANCE, inst.instance_id.as_str());
            if let Some(p) = &spec.project_id {
                e = e.tag(ev::TAG_PROJECT, p.clone());
            }
            cost_events.push(e);
        }
    }

    fn pricing_with_price_book(&self, book: &crate::cost::PriceBook) -> crate::pricing::Pricing {
        if book.models.is_empty() {
            return self.pricing.clone();
        }
        let mut overrides = self.pricing.overrides().to_vec();
        for (model, price) in &book.models {
            let entry = crate::pricing::PriceOverride {
                model: model.clone(),
                prices: crate::pricing::UnitPrices {
                    input: Some(price.input_per_mtok as f64 / 1_000_000.0),
                    output: Some(price.output_per_mtok as f64 / 1_000_000.0),
                    cache_read: Some(price.cached_input_per_mtok as f64 / 1_000_000.0),
                    cache_write: Some(price.input_per_mtok as f64 / 1_000_000.0),
                },
            };
            if let Some(existing) = overrides
                .iter_mut()
                .find(|o| o.model.eq_ignore_ascii_case(model))
            {
                *existing = entry;
            } else {
                overrides.push(entry);
            }
        }
        crate::pricing::Pricing::new(self.pricing.table().clone(), overrides)
    }

    /// The usage and equivalent-cost record for one turn: completed, or failed after it spent
    /// tokens.
    fn turn_usage_record_with_pricing(
        &self,
        pricing: &crate::pricing::Pricing,
        spec: &TurnSpec,
        d: &Dispatch,
        inst: &ProviderInstance,
        outcome: &TurnOutcome,
        now: i64,
    ) -> crate::turn_usage::TurnUsageRecord {
        use crate::turn_usage::{
            price_turn, resolve_model, resolve_pricing_hint, ModelSource, TurnFacts, TurnTokens,
            UsageSource,
        };
        let reported = outcome
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let (model, model_source, pricing_model) = match reported {
            Some(m) => (m, ModelSource::Reported, None),
            None => {
                // Never claim a selected, launched, or catalog model actually ran. Keep the
                // actual model identity "unknown" and pass any launched/configured hint solely
                // as a separate pricing key (which always marks the cost Estimated).
                let launched_hint = outcome
                    .launched_model
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|m| resolve_pricing_hint(m, &inst.models));
                let pricing_key = launched_hint.or_else(|| {
                    let (resolved, src) = resolve_model(
                        None,
                        &d.selection.model,
                        inst.default_model.as_deref(),
                        &inst.models,
                        &inst.driver.display_provider(),
                    );
                    (src != ModelSource::Unresolved).then_some(resolved)
                });
                ("unknown".to_owned(), ModelSource::Unresolved, pricing_key)
            }
        };
        let tokens = TurnTokens::from_usage(&outcome.usage, outcome.usage_reported);
        let usage_source = if !tokens.any_reported() {
            UsageSource::None
        } else if outcome.usage_from_session_log {
            UsageSource::SessionLog
        } else {
            UsageSource::Turn
        };
        let billing = match inst.billing {
            Billing::Api => "api",
            Billing::Subscription => "subscription",
            Billing::Local => "local",
        };
        let mut record = price_turn(
            pricing,
            TurnFacts {
                turn_id: d.fence.attempt_id.clone(),
                at_ms: now,
                project_id: spec.project_id.clone(),
                run_id: spec.run_id.clone().filter(|r| !r.is_empty()),
                role: recorded_role(spec),
                agent_id: spec
                    .agent_id
                    .clone()
                    .filter(|a| !a.is_empty())
                    .unwrap_or_else(|| spec.workflow_id.clone()),
                account_id: inst.instance_id.to_string(),
                provider: inst.driver.display_provider(),
                billing: billing.into(),
                model,
                model_source,
                pricing_model,
                model_usage: outcome.model_usage.clone(),
                multi_model_single_total: outcome.model_usage.is_empty()
                    && !outcome.aux_models.is_empty(),
                tokens,
                usage_source,
                duration_ms: u64::try_from(now.saturating_sub(d.started_at_ms)).ok(),
                provider_reported_cost_micros: outcome.reported_cost_micros,
                single_request: outcome.single_request,
            },
        );
        record.trace = turn_trace(spec, d, &record, outcome);
        record
    }

    /// The plan renewal date from the tool's own stored sign-in, where it exposes one.
    fn plan_renewal(&self, inst: &ProviderInstance, now: i64) -> Option<crate::usage::PlanRenewal> {
        let folder = crate::account_folder::AccountFolders {
            layout: &self.layout,
            ambient: &self.ambient_vars(),
        }
        .folder(&inst.account_home, &inst.driver, &inst.instance_id)?;
        match &inst.driver {
            crate::ids::DriverKind::Codex => crate::plan_sources::codex_renewal(&folder, now),
            crate::ids::DriverKind::ClaudeAgent => {
                crate::plan_sources::claude_renewal(&folder, now)
            }
            _ => None,
        }
    }

    /// The price table in force (version, models and this install's overrides).
    pub fn pricing(&self) -> &crate::pricing::Pricing {
        &self.pricing
    }

    /// Records an attempt that stopped partway as a run of the request's lineage, so every
    /// account that takes the request (or a later step) next is handed what it did.
    fn record_interruption(
        &self,
        inner: &mut Inner,
        spec: &TurnSpec,
        d: &Dispatch,
        run: CanonicalRun,
    ) -> Result<(), HubError> {
        inner
            .state
            .lineage_mut_for_project(&spec.workflow_id, spec.project_id.as_deref())?
            .record_run(run, d.credential_generation, None);
        Ok(())
    }

    /// Applies a failed attempt. Returns whether the coordinator should fail over.
    #[allow(clippy::too_many_arguments)]
    fn settle_failure(
        &self,
        inner: &mut Inner,
        spec: &TurnSpec,
        d: &Dispatch,
        err: &ProviderError,
        now: i64,
        budget_excluded: &mut BTreeSet<String>,
        force_rotate: bool,
        tool_activity: bool,
        read_only_review: bool,
        spent: Option<TokenUsage>,
        failed_outcome: Option<TurnOutcome>,
    ) -> Result<bool, HubError> {
        let inst = inner
            .state
            .registry
            .get(&d.selection.instance_id)
            .cloned()
            .ok_or_else(|| HubError::internal("instance vanished"))?;
        if let Some(h) = &d.request.handoff {
            let status = if err.outcome_uncertain {
                HandoffStatus::Pending
            } else {
                HandoffStatus::Failed
            };
            if let Ok(lineage) = inner
                .state
                .lineage_mut_for_project(&spec.workflow_id, spec.project_id.as_deref())
            {
                let head = lineage.head();
                lineage.record_unconsumed(&kept_handoff(h, spec.ephemeral, head), status);
            }
        }
        let policy = inner
            .state
            .chains
            .chains
            .get(
                &inner
                    .state
                    .routes
                    .get(&spec.workflow_id)
                    .map(|r| r.chain_id.clone())
                    .unwrap_or_default(),
            )
            .map(|c| c.policy.clone())
            .unwrap_or_default();
        let rotate = if err.outcome_uncertain && !read_only_review {
            // Never resubmit a possibly-applied effect elsewhere before reconciliation; the
            // account that said it is out is still marked out. A read-only review has no
            // effect to apply, so it goes on to the next reviewer below.
            match err.kind {
                ErrorKind::QuotaExhausted => record_quota_error(inner, &inst, err, now),
                ErrorKind::CannotRun => self.set_aside(inner, &inst, err, now),
                _ => {}
            }
            false
        } else {
            match err.kind {
                ErrorKind::QuotaExhausted => {
                    record_quota_error(inner, &inst, err, now);
                    true
                }
                ErrorKind::RateLimited | ErrorKind::Unavailable => {
                    let tripped = inner.state.usage_mut(&inst).record_transient(
                        now,
                        policy.transient_failures_to_trip,
                        i64::try_from(policy.transient_window_secs).unwrap_or(300) * 1000,
                        i64::try_from(policy.cooldown_secs).unwrap_or(300) * 1000,
                        err.retry_after_ms,
                    );
                    if force_rotate {
                        budget_excluded.insert(inst.instance_id.fold_key());
                        true
                    } else {
                        tripped
                    }
                }
                ErrorKind::AuthExpired => {
                    inner.seen_signed_in.remove(&inst.instance_id.fold_key());
                    inner.state.usage_mut(&inst).auth_required();
                    if let Ok(i) = inner.state.registry.live_mut(inst.instance_id.as_str()) {
                        i.state = InstanceState::AuthRequired;
                    }
                    true
                }
                // Set aside (not signed out): the next account takes the work.
                ErrorKind::CannotRun => {
                    self.set_aside(inner, &inst, err, now);
                    true
                }
                // Only this turn moves on: the account itself is fine, and in another project
                // (or once the entry is gone) the next turn runs on it again.
                ErrorKind::Unsupported if own_settings_refused(err) => {
                    budget_excluded.insert(inst.instance_id.fold_key());
                    budget_excluded.insert(own_settings_key(&inst));
                    true
                }
                // Only this turn moves on: the account itself is fine, and in another project
                // (or once the entry is gone) the next turn runs on it again.
                ErrorKind::Unsupported if own_settings_refused(err) => {
                    budget_excluded.insert(inst.instance_id.fold_key());
                    budget_excluded.insert(own_settings_key(&inst));
                    true
                }
                ErrorKind::BudgetExceeded => {
                    budget_excluded.insert(inst.instance_id.fold_key());
                    true
                }
                // The next model or account takes the work; this account is not offered the
                // model again for a while (not this turn, not the next ones).
                ErrorKind::ModelUnavailable => {
                    let unavailable_key = inst
                        .effective_model(&d.selection.model)
                        .unwrap_or(&d.selection.model);
                    inner
                        .state
                        .usage_mut(&inst)
                        .record_model_unavailable(unavailable_key, now);
                    budget_excluded.insert(entry_key(&inst, &d.selection.model));
                    true
                }
                // A reviewer that cannot take the review (a model the upstream says is
                // unavailable, one added only for a single-provider review) gives way to the
                // next ranked reviewer, down to the same model in a fresh session; one failing
                // reviewer never ends the review.
                ErrorKind::Unsupported | ErrorKind::Unknown if is_review(spec) => {
                    budget_excluded.insert(entry_key(&inst, &d.selection.model));
                    true
                }
                // A full disk is this computer's, not the account's: another account would
                // hit the same disk. The turn stops with the typed `disk.full` outcome.
                ErrorKind::ContextOverflow
                | ErrorKind::DiskFull
                | ErrorKind::InvalidRequest
                | ErrorKind::Unsupported
                | ErrorKind::Cancelled
                | ErrorKind::Unknown => false,
            }
        };
        // Never replay a turn on another account after tool activity it cannot hand over.
        let rotate = rotate && !tool_activity;
        let mut failed_ev = ProviderEvent::new(
            ev::TURN_FAILED,
            json!({
                "workflowId": spec.workflow_id, "accountId": inst.instance_id, "model": d.selection.model,
                "role": recorded_role(spec),
                "attemptId": d.fence.attempt_id, "error": err, "failover": rotate,
                // A full disk says what frees space: never a silent failure.
                "diskFull": (err.kind == ErrorKind::DiskFull)
                    .then(tamma_core::disk_full::outcome_json),
            }),
        )
        .tag(ev::TAG_WORKFLOW, spec.workflow_id.clone())
        .tag(ev::TAG_INSTANCE, inst.instance_id.as_str());
        let mut alert_events = Vec::new();
        let mut cost_events = Vec::new();
        let mut usage_event = None;
        // Tokens/costs a failed or cancelled turn already spent (including contentless provider
        // replies that carried a reported model and cost) go through the exact same pricing,
        // ledger settlement, and finish-event reporting as successful turns.
        let settled_outcome = match (failed_outcome, spent) {
            (Some(mut outcome), extra_usage) => {
                if outcome.usage.total() == 0 {
                    if let Some(u) = extra_usage {
                        outcome.usage = u;
                    }
                }
                if inst.driver == DriverKind::ClaudeAgent {
                    outcome.native_thread_id =
                        outcome.native_thread_id.take().filter(|s| !s.is_empty());
                    outcome.reported_cost_micros = inner.state.claude_turn_cost(
                        d,
                        &outcome,
                        !is_review(spec) && !spec.ephemeral,
                    );
                }
                Some(outcome)
            }
            (None, Some(usage)) => Some(TurnOutcome {
                output: String::new(),
                native_thread_id: None,
                usage,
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
                tool_activity,
            }),
            (None, None) => None,
        };
        if let Some(outcome) = settled_outcome {
            let effective_pricing = self.pricing_with_price_book(&inner.state.cost.price_book);
            let record = self.turn_usage_record_with_pricing(
                &effective_pricing,
                spec,
                d,
                &inst,
                &outcome,
                now,
            );
            if record.tokens.any_reported() || record.effective_cost_micros().is_some() {
                let cash = match inst.billing {
                    Billing::Api => record.effective_cost_micros().unwrap_or(0),
                    _ => 0,
                };
                inner.state.usage_mut(&inst).record_sample(UsageSample {
                    at_ms: now,
                    tokens: outcome.usage.total(),
                    requests: 1,
                    cost_micros: cash,
                });
                self.settle_turn_ledger(
                    inner,
                    spec,
                    d,
                    &inst,
                    &outcome,
                    &record,
                    now,
                    err.outcome_uncertain,
                    &mut alert_events,
                    &mut cost_events,
                );
                failed_ev.payload["usage"] = json!(outcome.usage);
                let _ = attach_finish_cost_and_models(&mut failed_ev.payload, &record, d, &inst);
                usage_event = Some(usage_recorded(&record, spec, &inst));
            } else if err.outcome_uncertain {
                inner.state.cost.mark_uncertain(&d.fence.attempt_id);
            } else {
                inner.state.cost.release(&d.fence.attempt_id);
            }
        } else if err.outcome_uncertain {
            inner.state.cost.mark_uncertain(&d.fence.attempt_id);
        } else {
            inner.state.cost.release(&d.fence.attempt_id);
        }
        let mut events = alert_events;
        events.push(failed_ev);
        if let Some(ev) = usage_event {
            events.push(ev);
        }
        events.extend(cost_events);
        events.extend(inner.state.account_update(inst.instance_id.as_str(), now));
        if err.kind == ErrorKind::QuotaExhausted && !err.outcome_uncertain {
            events.extend(inner.state.limit_notices(&inst, None, false, now));
        }
        self.save(inner)?;
        self.emit(events);
        Ok(rotate)
    }

    // ----------------------------------------------------------------- budget (D3-6)

    /// `provider.budget.status`.
    pub fn budget_status(&self, scope: Option<&str>) -> Result<Value, HubError> {
        if let Some(s) = scope {
            crate::cost::validate_scope(s)?;
        }
        Ok(self.budget_report(scope))
    }

    /// The budget report for a scope already validated (or for every scope with `None`).
    pub fn budget_report(&self, scope: Option<&str>) -> Value {
        let inner = self.lock();
        let now = self.now();
        let (day, month) = crate::clock::period_keys(now);
        let c = &inner.state.cost;
        let totals: BTreeMap<String, Value> = c
            .totals(scope)
            .into_iter()
            .map(|(b, m)| {
                let key = serde_json::to_value(b)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default();
                (key, json!({"micros": m, "usd": format_usd(m)}))
            })
            .collect();
        let budgets: Vec<Value> = c
            .budgets
            .values()
            .filter(|b| scope.is_none_or(|s| s == b.scope))
            .map(|b| {
                let key = match b.period {
                    Period::Daily => day.clone(),
                    Period::Monthly => month.clone(),
                    Period::Lifetime => "lifetime".into(),
                };
                let spent = c.spent(&b.scope, b.period, &key);
                let held = c.held(&b.scope, b.period, &key);
                json!({
                    "budget": b, "period_key": key,
                    "spent_micros": spent, "spent_usd": format_usd(spent),
                    "held_micros": held, "held_usd": format_usd(held),
                    "remaining_micros": b.hard_limit_micros.map(|h| h - spent - held),
                })
            })
            .collect();
        json!({
            "currency": "USD",
            "totals": totals,
            "budgets": budgets,
            "reservations": c.reservations.values().collect::<Vec<_>>(),
            "price_book_version": c.price_book.version,
            "note": "imputed_subscription_value_usd is informational and never counts against cash budgets",
        })
    }

    /// `provider.budget.set`.
    pub fn budget_set(&self, spec: BudgetSetSpec) -> Result<Value, HubError> {
        let mut inner = self.lock();
        let mut cost = inner.state.cost.clone();
        let mut out = json!({});
        if let Some(book) = spec.prices {
            let version = book.version.clone();
            cost.set_price_book(book)?;
            out["price_book_version"] = json!(version);
        }
        if let Some(scope) = &spec.scope {
            let b = cost.set_budget(
                scope,
                spec.period.unwrap_or(Period::Monthly),
                spec.hard_limit_micros,
                spec.soft_limit_micros,
                spec.currency.as_deref().unwrap_or("USD"),
            )?;
            out["budget"] = json!(b);
        }
        if out.as_object().is_some_and(|o| o.is_empty()) {
            return Err(HubError::invalid(
                "provide a budget `scope` and/or a `prices` price book",
            ));
        }
        let previous = std::mem::replace(&mut inner.state.cost, cost);
        if let Err(err) = self.save(&inner) {
            inner.state.cost = previous;
            return Err(err);
        }
        self.emit(vec![ProviderEvent::new(ev::BUDGET_UPDATED, out.clone())]);
        Ok(out)
    }
}

// ----------------------------------------------------------------- setup & sign-in (Wave 13D)

/// Most models persisted from one catalog refresh.
const MAX_CATALOG_MODELS: usize = 500;

impl ProviderHub {
    fn live_context(&self, id: &str) -> Result<(ProviderInstance, DriverContext), HubError> {
        let inner = self.lock();
        let inst = inner.state.registry.live(id)?.clone();
        let ctx = self.context(&inst)?;
        Ok((inst, ctx))
    }

    /// [`Self::live_context`] for a quiet check (see [`Self::quiet_context`]).
    fn live_quiet_context(&self, id: &str) -> Result<(ProviderInstance, DriverContext), HubError> {
        let inner = self.lock();
        let inst = inner.state.registry.live(id)?.clone();
        let ctx = self.quiet_context(&inst)?;
        Ok((inst, ctx))
    }

    /// [`Self::live_context`] without any secret (see [`Self::context_without_secrets`]).
    fn live_context_without_secrets(
        &self,
        id: &str,
    ) -> Result<(ProviderInstance, DriverContext), HubError> {
        let inner = self.lock();
        let inst = inner.state.registry.live(id)?.clone();
        let ctx = self.context_without_secrets(&inst)?;
        Ok((inst, ctx))
    }

    fn acp_verified(&self, ctx: &DriverContext) -> bool {
        ctx.instance.state == InstanceState::Active
            && AcpLoginIdentity::from_context(ctx).is_some_and(|key| {
                self.lock()
                    .state
                    .verified_acp_logins
                    .get(&ctx.instance.instance_id.fold_key())
                    == Some(&key)
            })
    }

    pub fn verify_acp_session(&self, id: &str) -> Result<Value, HubError> {
        let (inst, ctx) = self.live_context(id)?;
        if !matches!(inst.driver, crate::ids::DriverKind::AcpRegistry(_)) {
            return Err(HubError::invalid("Expected a registry agent."));
        }
        let identity = AcpLoginIdentity::from_context(&ctx)
            .ok_or_else(|| HubError::invalid("Install the agent before signing in."))?;
        let result = crate::drivers::AcpDriver::new(inst.driver.clone()).verify_session(&ctx);
        let mut inner = self.lock();
        let current = inner.state.registry.live_mut(id)?;
        if AcpLoginIdentity::from_context(&self.context(current)?).as_ref() != Some(&identity) {
            return Err(HubError::conflict("The account changed during sign-in."));
        }
        let key = current.instance_id.fold_key();
        match result {
            Ok(()) => {
                if current.state == InstanceState::AuthRequired {
                    current.state = InstanceState::Active;
                    current.config_generation += 1;
                }
                let current = current.clone();
                let usage = inner.state.usage_mut(&current);
                usage.probe_supported = None;
                if usage.unavailable == Some(Unavailability::AuthRequired) {
                    usage.unavailable = None;
                }
                inner.state.verified_acp_logins.insert(key, identity);
                self.save(&inner)?;
                Ok(json!({"verified":true}))
            }
            Err(e) => {
                inner.state.verified_acp_logins.remove(&key);
                inner.seen_signed_in.remove(&key);
                self.save(&inner)?;
                Err(HubError::invalid(e.message))
            }
        }
    }

    /// `provider.account.setup.check`: explicit binary / profile / auth / endpoint check with
    /// the recommended ToS-safe setup steps. Read-only: it never changes the instance state.
    pub fn setup_check(&self, id: &str) -> Result<Value, HubError> {
        let (inst, ctx) = self.live_quiet_context(id)?;
        let driver = self.factory.driver(&inst);
        let health = driver.health(&ctx);
        let auth = if let Some(mut status) = crate::setup::own_sign_in_file_status(&ctx) {
            // The file being there is not enough after a stop or a refused sign-in.
            if self.own_sign_in_blocked(&inst) {
                self.note_signed_in(&inst, false);
                status = crate::setup::AuthStatus::new(
                    crate::setup::AuthState::Required,
                    "Sign in to this account again.",
                );
                status.code =
                    Some(crate::drivers::antigravity_layout::SIGN_IN_UNCONFIRMED_CODE.to_owned());
            }
            status
        } else if self.acp_verified(&ctx) {
            crate::setup::AuthStatus::new(
                crate::setup::AuthState::Authenticated,
                "Verified through the agent.",
            )
        } else {
            let auth = driver.auth_status(&ctx);
            self.record_identity(&inst, &auth);
            auth
        };
        let mut report = crate::setup::setup_report(&ctx, &health, auth);
        // What a separate Antigravity account leaves out of the person's own instructions and
        // skills, and why: said here, never left silent.
        if inst.driver == crate::ids::DriverKind::Antigravity
            && inst.account_home == crate::registry::AccountHome::Isolated
        {
            if let Some(home) = crate::drivers::acp::user_home(&ctx) {
                let refused = crate::drivers::antigravity_skills::refused_entries(&home);
                if !refused.is_empty() {
                    report.steps.push(crate::setup::SetupStep {
                        id: "shared_files".into(),
                        title: "Some of your instructions or skills aren't shared".into(),
                        detail: refused
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(". "),
                        command: None,
                        done: false,
                    });
                }
            }
        }
        let mut v = serde_json::to_value(&report)?;
        if let Some(o) = v.as_object_mut() {
            o.insert("instance_state".into(), json!(inst.state));
            o.insert("health".into(), json!(health));
            o.insert(
                "pending_login".into(),
                json!(self
                    .logins
                    .latest_for(inst.instance_id.as_str())
                    .filter(|l| l.status == crate::setup::LoginStatus::Pending)),
            );
        }
        Ok(v)
    }

    /// `provider.account.login.start`: starts the instance's official sign-in on a worker
    /// thread and returns the pending session immediately. A second start while one is pending
    /// returns that session. A verified completion clears `AuthRequired`.
    pub fn login_start(self: &Arc<Self>, id: &str) -> Result<Value, HubError> {
        let (inst, ctx) = self.live_context(id)?;
        let method = crate::setup::login_method(&inst.driver);
        let (view, control, fresh) =
            self.logins
                .begin(inst.instance_id.as_str(), method, self.now());
        if fresh {
            let weak: Weak<Self> = Arc::downgrade(self);
            let driver = self.factory.driver(&inst);
            let login_id = view.login_id.clone();
            let generation = inst.credential_generation;
            let nonce = inst.instance_nonce.clone();
            let identity = AcpLoginIdentity::from_context(&ctx);
            // A separate Antigravity account on agy 1.5.22+ signs in with a pasted code.
            let code_inbox = (inst.driver == crate::ids::DriverKind::Antigravity
                && crate::drivers::antigravity_layout::account_needs_file_sign_in(&ctx))
            .then(|| self.logins.inbox(&view.login_id))
            .flatten();
            let spawned = std::thread::Builder::new()
                .name("tamma-provider-login".into())
                .spawn(move || {
                    let progress_weak = weak.clone();
                    let progress_id = login_id.clone();
                    let progress = move |p: crate::setup::LoginProgress| {
                        if let Some(hub) = progress_weak.upgrade() {
                            hub.logins.progress(&progress_id, &p);
                        }
                    };
                    let result = match &code_inbox {
                        Some(inbox) => crate::drivers::antigravity_login::run(
                            &ctx,
                            &control,
                            inbox,
                            crate::drivers::antigravity_login::BrowserHelper::this_program()
                                .as_ref(),
                            crate::drivers::antigravity_login::SIGN_IN_TIMEOUT,
                            &progress,
                        ),
                        None => driver.login(&ctx, &control, &progress),
                    };
                    if let Some(hub) = weak.upgrade() {
                        let instance_id = ctx.instance.instance_id.to_string();
                        // Only a sign-in that was applied to this very account: a stale one
                        // (removed account, replaced credentials) never triggers a check.
                        if hub.finish_login(&login_id, generation, &nonce, identity, result) {
                            hub.refresh_identity(&instance_id);
                        }
                    }
                });
            if spawned.is_err() {
                let err = ProviderError::new(ErrorKind::Unavailable, "cannot start sign-in");
                self.logins.finish(&view.login_id, &Err(err), self.now());
            }
        }
        let current = self.logins.get(&view.login_id).unwrap_or(view);
        Ok(json!({"login": current, "started": fresh}))
    }

    /// Records how a sign-in ended. Returns whether a verified sign-in was applied.
    fn finish_login(
        &self,
        login_id: &str,
        generation: u64,
        nonce: &str,
        identity: Option<AcpLoginIdentity>,
        result: Result<LoginOutcome, ProviderError>,
    ) -> bool {
        // A removed account's sign-ins are dropped from the registry: nothing to apply.
        let Some(view) = self.logins.get(login_id) else {
            return false;
        };
        let now = self.now();
        let mut applied = false;
        let result = result.and_then(|outcome| {
            if outcome.verified {
                self.apply_login(&view, generation, nonce, identity, &outcome, now)
                    .map_err(|e| ProviderError::new(ErrorKind::Unknown, e.message))?;
                applied = true;
            }
            Ok(outcome)
        });
        self.logins.finish(login_id, &result, self.now());
        applied
    }

    /// Applies a verified sign-in: `AuthRequired` → `Active`, clears the auth-required usage
    /// marker and fills an empty model list from the validation answer.
    fn apply_login(
        &self,
        view: &LoginView,
        generation: u64,
        nonce: &str,
        identity: Option<AcpLoginIdentity>,
        outcome: &LoginOutcome,
        now: i64,
    ) -> Result<(), HubError> {
        let mut guard = self.lock();
        let inner = &mut *guard;
        let id = view.instance_id.as_str();
        let inst = {
            let i = inner.state.registry.live_mut(id)?;
            if i.credential_generation != generation
                || i.instance_nonce != nonce
                || (matches!(i.driver, crate::ids::DriverKind::AcpRegistry(_))
                    && (identity.is_none()
                        || AcpLoginIdentity::from_context(&self.context(i)?) != identity))
            {
                return Err(HubError::conflict(
                    "the credential changed while signing in; start sign-in again",
                ));
            }
            let was = i.state;
            if i.state == InstanceState::AuthRequired {
                i.state = InstanceState::Active;
            }
            if i.models.is_empty() && !outcome.models.is_empty() {
                i.models = sanitize_catalog(&outcome.models);
            }
            if was != i.state {
                i.config_generation += 1;
            }
            i.clone()
        };
        {
            let u = inner.state.usage_mut(&inst);
            u.probe_supported = None;
            // Signed in again: an account set aside for its sign-in is tried again.
            u.cannot_run = None;
            if u.unavailable == Some(Unavailability::AuthRequired) {
                u.unavailable = None;
            }
        }
        if let Some(identity) = identity {
            inner
                .state
                .verified_acp_logins
                .insert(inst.instance_id.fold_key(), identity);
        }
        // Verified for exactly these credentials (checked above, under this lock).
        Self::note_signed_in_locked(inner, &inst, true);
        self.save(inner)?;
        let status = inner.state.account_status(&inst, now);
        self.emit(vec![
            ProviderEvent::new(
                ev::ACCOUNT_LOGIN_COMPLETED,
                json!({
                    "provider_instance_id": inst.instance_id, "status": status,
                    "accountId": inst.instance_id, "loginId": view.login_id,
                    "method": view.method, "verified": outcome.verified,
                    "configGeneration": inst.config_generation,
                }),
            )
            .tag(ev::TAG_INSTANCE, inst.instance_id.as_str()),
            inner
                .state
                .account_event(ev::QUOTA_UPDATED, &inst, now, json!({})),
        ]);
        drop(guard);
        self.refresh_after_change(id);
        Ok(())
    }

    /// `provider.account.login.status`: by `login_id`, or the instance's latest session.
    pub fn login_status(
        &self,
        login_id: Option<&str>,
        instance_id: Option<&str>,
    ) -> Result<Value, HubError> {
        let view = match (login_id, instance_id) {
            (Some(l), _) => self.logins.get(l),
            (None, Some(i)) => {
                self.lock().state.registry.live(i)?;
                self.logins.latest_for(i)
            }
            (None, None) => return Err(HubError::invalid("pass login_id or instance_id")),
        };
        let view = view.ok_or_else(|| HubError::not_found("no sign-in session found"))?;
        let state = self
            .lock()
            .state
            .registry
            .get(&view.instance_id)
            .map(|i| i.state);
        Ok(json!({"login": view, "instance_state": state}))
    }

    /// `provider.account.login.cancel`.
    pub fn login_cancel(&self, login_id: &str) -> Result<Value, HubError> {
        Ok(json!({"login": self.logins.cancel(login_id)?}))
    }

    /// The `agy` an Antigravity account runs, the environment to ask it with (no secrets), and
    /// the registry a version check of it runs through ([`Self::check_pids`]).
    #[allow(clippy::type_complexity)]
    fn agy_program(
        &self,
        id: &str,
    ) -> Result<
        (
            String,
            Vec<(String, String)>,
            tamma_core::agent_pids::AgentPidRegistry,
        ),
        HubError,
    > {
        let (inst, ctx) = self.live_context_without_secrets(id)?;
        if inst.driver != crate::ids::DriverKind::Antigravity {
            return Err(HubError::invalid("this account doesn't use agy"));
        }
        let program = crate::drivers::antigravity_layout::program(&ctx);
        let env: Vec<(String, String)> = ctx.env.vars().clone().into_iter().collect();
        let resolved = crate::detect::resolve_executable_in_env(&program, &env, cfg!(windows))
            .filter(|p| p.file_stem().is_some_and(|s| s.eq_ignore_ascii_case("agy")))
            .ok_or_else(|| HubError::not_found(crate::detect::not_found_detail("agy")))?;
        Ok((
            resolved.to_string_lossy().into_owned(),
            env,
            self.check_pids(&inst),
        ))
    }

    fn agy_installed_version(
        program: &str,
        env: &[(String, String)],
        pids: &tamma_core::agent_pids::AgentPidRegistry,
    ) -> Option<String> {
        let mut env = env.to_vec();
        crate::drivers::antigravity_layout::agy_env_pairs(&mut env);
        let out = crate::detect::run_version_probe(program, &env, None, pids).ok()?;
        crate::detect::parse_cli_version(&out.stdout, &out.stderr, out.success)
    }

    /// `provider.account.agy.version`: the installed `agy` version, at once, and the newest one
    /// listed only when a recent reading is kept (never fetched here: `provider.account.agy.hint`
    /// does that). Nothing is updated.
    pub fn agy_version(&self, id: &str) -> Result<Value, HubError> {
        let (program, env, pids) = self.agy_program(id)?;
        let installed = Self::agy_installed_version(&program, &env, &pids);
        let listed = crate::drivers::agy_updates::cached_hint();
        Ok(Self::agy_hint_json(installed, listed))
    }

    /// `provider.account.agy.hint`: like `provider.account.agy.version`, reading the newest
    /// listed version when no recent reading is kept: from the updater service `agy` reads,
    /// else the public changelog ([`crate::drivers::agy_updates::latest_hint`]).
    pub fn agy_hint(&self, id: &str) -> Result<Value, HubError> {
        let (program, env, pids) = self.agy_program(id)?;
        let installed = Self::agy_installed_version(&program, &env, &pids);
        let listed = crate::drivers::agy_updates::latest_hint();
        Ok(Self::agy_hint_json(installed, Some(listed)))
    }

    /// `listed`: `None` when the newest listed version hasn't been read yet. `listed_source`
    /// says where it was read: `updater` (the service `agy` reads) or `changelog`.
    fn agy_hint_json(
        installed: Option<String>,
        listed: Option<Option<crate::drivers::agy_updates::Listed>>,
    ) -> Value {
        let found = listed.clone().flatten();
        let newer = matches!((&installed, &found), (Some(i), Some(l))
            if crate::drivers::agy_updates::is_newer(i, &l.version));
        json!({
            "installed": installed,
            "latest_listed": found.as_ref().map(|l| l.version.clone()),
            "listed_source": found.as_ref().map(|l| l.source),
            "hint_read": listed.is_some(),
            "newer_listed": newer,
        })
    }

    /// `provider.account.agy.update`: runs `agy update` once, because the person pressed
    /// **Update agy**. Tamma never updates `agy` on its own.
    pub fn agy_update(&self, id: &str) -> Result<Value, HubError> {
        let (program, env, _) = self.agy_program(id)?;
        // Changes the program: never a quiet check.
        crate::drivers::agy_updates::run_update(
            &program,
            &env,
            crate::drivers::agy_updates::UPDATE_TIMEOUT,
            &self.agent_pids,
        )
        .map_err(|e| HubError::internal(e.message))?;
        Ok(
            json!({"updated": true, "installed": Self::agy_installed_version(&program, &env, &self.agent_pids)}),
        )
    }

    /// `provider.account.login.submit_code`: the code from the Google page, for a pending
    /// sign-in that waits for one. It goes only to `agy`: never to an event, a log or an error.
    pub fn login_submit_code(&self, login_id: &str, code: &str) -> Result<Value, HubError> {
        Ok(json!({"login": self.logins.submit_code(login_id, code)?}))
    }

    fn schedule_catalog_refresh(self: &Arc<Self>, id: ProviderInstanceId) {
        let hub = self.clone();
        let refresh = std::thread::spawn(move || hub.refresh_after_change(id.as_str()));
        let mut running = self
            .background_refreshes
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        running.retain(|r| !r.is_finished());
        running.push(refresh);
    }

    // Account creation and verified sign-in have already committed. Report catalog
    // failures independently so a refresh cannot change their outcome.
    fn refresh_after_change(&self, id: &str) {
        let started_for = self
            .lock()
            .state
            .registry
            .live(id)
            .ok()
            .map(|i| (i.credential_generation, i.instance_nonce.clone()));
        let Some((generation, nonce)) = started_for else {
            return;
        };
        let refresh_failed = self.models_refresh(id).is_err();
        // Signed in (newly added or signed in again): it joins the saved rankings as their
        // last fallback, on the models it now lists.
        self.offer_account(id, generation, &nonce);
        if refresh_failed {
            tracing::warn!("could not complete account model discovery");
            self.note_discovery_failure(id, generation, &nonce);
        }
    }

    /// Marks a failed catalog refresh on the account it ran for, and never on a new account
    /// that has since taken its name (or on credentials replaced meanwhile).
    fn note_discovery_failure(&self, id: &str, generation: u64, nonce: &str) {
        let mut inner = self.lock();
        if !inner.state.same_account(id, generation, nonce) {
            return;
        }
        if let Ok(i) = inner.state.registry.live_mut(id) {
            i.discovery_error =
                Some("the catalog could not be saved; refresh models to try again".into());
            let inst = i.clone();
            let _ = self.save(&inner);
            self.emit(vec![inner.state.account_event(
                ev::ACCOUNT_MODELS_REFRESHED,
                &inst,
                self.now(),
                json!({}),
            )]);
        }
    }

    pub fn refresh_stale_catalogs(&self) {
        let now = self.now();
        let ids: Vec<_> = self
            .lock()
            .state
            .registry
            .list(false)
            .into_iter()
            .filter(|i| {
                i.enabled
                    && (i.models.is_empty()
                        || i.discovered_at_ms
                            .is_none_or(|t| now.saturating_sub(t) >= 86_400_000))
            })
            .map(|i| i.instance_id.clone())
            .collect();
        for id in ids {
            if self.models_refresh(id.as_str()).is_err() {
                tracing::warn!(
                    "account changed or could not be saved during startup model refresh"
                );
            }
        }
    }

    /// `provider.account.models.refresh`: explicit catalog discovery, persisted to the
    /// instance (bounded, deduplicated) and announced to the projection.
    pub fn models_refresh(&self, id: &str) -> Result<Value, HubError> {
        self.refresh_account_models(id, None)
    }

    fn refresh_account_models(
        &self,
        id: &str,
        scope: Option<(Option<&str>, &str)>,
    ) -> Result<Value, HubError> {
        // Registration, sign-in, startup, and manual refresh may overlap. Serialize
        // probes for this account only, taking a fresh credential snapshot in turn.
        let gate = {
            let mut inner = self.lock();
            let key = inner.state.registry.live(id)?.instance_id.fold_key();
            inner.catalog_locks.entry(key).or_default().clone()
        };
        let _probe = gate.lock().unwrap_or_else(|e| e.into_inner());
        let inst = {
            let inner = self.lock();
            let inst = inner.state.registry.live(id)?;
            if let Some((project, nonce)) = scope {
                let ranked = inner.state.account_rankings(project);
                if inst.instance_nonce != nonce
                    || !inst.enabled
                    || inst.state != InstanceState::Active
                    || account_visibility(inst, &ranked, project).is_none()
                {
                    return Err(HubError::conflict("the account changed before refresh"));
                }
            }
            inst.clone()
        };
        let driver = self.factory.driver(&inst);
        // Only the error's kind is kept: what an agent says (its RPC error text, its stderr)
        // can name the person, their account or a session, and never reaches the log or the
        // reason the account shows.
        let result = self
            .quiet_context(&inst)
            .map_err(|_| DiscoveryFailure::NotPrepared)
            .and_then(|ctx| {
                driver
                    .discover_models(&ctx)
                    .map_err(|e| DiscoveryFailure::Call(e.kind))
            });
        let result = result.map(|models| {
            let mut models = sanitize_catalog(&models);
            if scope.is_some() {
                models.retain(|model| safe_model_metadata(model));
            }
            models
        });
        let (mut models, error) = match result {
            Ok(models) if !models.is_empty() => (models, None),
            result => {
                let failure = result.err().unwrap_or(DiscoveryFailure::Empty);
                let reason = failure.reason();
                tracing::warn!(?failure, reason, "model discovery failed");
                (
                    known_models(&inst.driver)
                        .iter()
                        .map(|m| (*m).to_owned())
                        .collect(),
                    Some(reason.to_owned()),
                )
            }
        };
        let now = self.now();
        let mut guard = self.lock();
        let inner = &mut *guard;
        let (previous, inst, changed) = {
            let i = inner.state.registry.live_mut(id)?;
            if i.instance_nonce != inst.instance_nonce
                || i.credential_generation != inst.credential_generation
                || i.config != inst.config
                || (scope.is_some() && (!i.enabled || i.state != InstanceState::Active))
            {
                return Err(HubError::conflict(
                    "the account changed during the refresh; refresh again",
                ));
            }
            let previous = i.clone();
            // Migrate full Claude model IDs saved before custom models were tracked.
            if i.driver == crate::ids::DriverKind::ClaudeAgent && i.discovered_at_ms.is_none() {
                for model in &i.models {
                    if !models.contains(model) && !i.custom_models.contains(model) {
                        i.custom_models.push(model.clone());
                    }
                }
            }
            // A failed governed read can still return the last live catalog for this account.
            let keep_cached = scope.is_some()
                && error.is_some()
                && !i.catalog_builtin
                && i.discovered_at_ms.is_some()
                && !i.models.is_empty();
            if keep_cached {
                models.clone_from(&i.models);
            }
            i.catalog_builtin = !keep_cached && (error.is_some() || driver.catalog_is_builtin());
            i.discovery_error = error;
            if !keep_cached {
                i.discovered_at_ms = Some(now);
            }
            if let Some(default) = &i.default_model {
                if !models.contains(default) {
                    models.push(default.clone());
                }
            }
            for model in &i.custom_models {
                if !models.contains(model) {
                    models.push(model.clone());
                }
            }
            let changed = i.models != models;
            if changed {
                i.models = models.clone();
                i.config_generation += 1;
            }
            (previous, i.clone(), changed)
        };
        if let Err(err) = self.save(inner) {
            *inner.state.registry.live_mut(id)? = previous;
            return Err(err);
        }
        let status = inner.state.account_status(&inst, now);
        self.emit(vec![
            ProviderEvent::new(
                ev::ACCOUNT_MODELS_REFRESHED,
                json!({
                    "provider_instance_id": inst.instance_id, "status": status,
                    "accountId": inst.instance_id, "modelCount": models.len(),
                    "changed": changed, "configGeneration": inst.config_generation,
                }),
            )
            .tag(ev::TAG_INSTANCE, inst.instance_id.as_str()),
            inner
                .state
                .account_event(ev::QUOTA_UPDATED, &inst, now, json!({})),
        ]);
        Ok(json!({
            "instance_id": inst.instance_id,
            "models": models,
            "changed": changed,
            "config_generation": inst.config_generation,
        }))
    }

    /// The one check for a program set by path, when an account is added and when it is
    /// edited ([`crate::detect::resolve_chosen_program`]): a local absolute path to a program
    /// Tamma can start, outside Tamma's folder and its worktrees. A plain name (`claude`) is
    /// looked up when it runs.
    fn check_chosen_binary(
        &self,
        binary: Option<&str>,
        ambient: &[(String, String)],
    ) -> Result<(), HubError> {
        let Some(path) = binary.map(str::trim).filter(|b| !b.is_empty()) else {
            return Ok(());
        };
        if tamma_core::tool_path::is_bare_program_name(path) {
            return Ok(());
        }
        let mut excluded = tamma_core::tool_path::excluded_roots();
        let root = self.layout.root();
        excluded.push(root.to_path_buf());
        // `<Tamma's folder>/providers`: the whole of Tamma's folder (worktrees included).
        if root.file_name().is_some_and(|n| n == "providers") {
            excluded.extend(root.parent().map(std::path::Path::to_path_buf));
        }
        crate::detect::resolve_chosen_program(path, ambient, cfg!(windows), &excluded)
            .map(|_| ())
            .map_err(|e| HubError::invalid(e.message(cfg!(windows))))
    }

    /// `provider.account.update`: edits mutable instance settings (`display_name`, `enabled`,
    /// `accent_color`, `binary`, `models`) with CAS on `expected_generation`.
    pub fn update(&self, mut spec: InstanceUpdateSpec) -> Result<Value, HubError> {
        let now = self.now();
        let mut inner = self.lock();
        inner
            .state
            .registry
            .check_generation(&spec.instance_id, spec.expected_generation)?;
        let old = inner.state.registry.live(&spec.instance_id)?;
        if let Some(path) = spec.binary.as_deref() {
            if let Some(agent) = Self::acp_agent(&old.driver)? {
                agent.program(Some(path))?;
            }
        }
        let old_generation = old.credential_generation;
        let previous_binary = old.config.get("binary").cloned();
        let changing_folder = spec.account_home.is_some();
        let ambient = self.ambient_vars();
        // A program chosen by hand passes the same checks as one found by name.
        self.check_chosen_binary(spec.binary.as_deref(), &ambient)?;
        let folders = crate::account_folder::AccountFolders {
            layout: &self.layout,
            ambient: &ambient,
        };
        if let Some(home) = &mut spec.account_home {
            folders.validate(home, &old.driver, &old.instance_id, &inner.state.registry)?;
        }
        let mut registry = inner.state.registry.clone();
        let inst = registry.update(spec)?.clone();
        if changing_folder {
            crate::account_folder::create_custom(&inst.account_home)?;
            if inst.driver.profile_env_var() == Some("CODEX_HOME")
                && inst.account_home == crate::registry::AccountHome::Isolated
            {
                self.layout.ensure(&inst.instance_id, &inst.driver)?;
                folders.prepare_codex(&inst.account_home, &inst.driver, &inst.instance_id)?;
            }
        }
        inner.state.registry = registry;
        if !inst.enabled {
            Self::cancel_live_instance(&mut inner, inst.instance_id.as_str());
        }
        if old_generation != inst.credential_generation {
            Self::fence_instance(&mut inner, inst.instance_id.as_str());
            let account = inst.instance_id.fold_key();
            inner.state.claude_cost_totals.remove(&account);
            inner
                .state
                .usage
                .insert(account, UsageState::new(inst.credential_generation));
        } else if previous_binary.as_ref() != inst.config.get("binary") {
            inner.state.usage_mut(&inst).probe_supported = None;
        }
        // A changed account is tried again; one that still cannot run is set aside again.
        inner.state.usage_mut(&inst).cannot_run = None;
        self.save(&inner)?;
        let status = inner.state.account_status(&inst, now);
        self.emit(vec![
            ProviderEvent::new(
                ev::ACCOUNT_UPDATED,
                json!({
                    "provider_instance_id": inst.instance_id,
                    "status": status,
                    "accountId": inst.instance_id,
                    "displayName": inst.display_name,
                    "accentColor": inst.accent_color,
                    "enabled": inst.enabled,
                    "configGeneration": inst.config_generation,
                }),
            )
            .tag(ev::TAG_INSTANCE, inst.instance_id.as_str()),
            inner
                .state
                .account_event(ev::QUOTA_UPDATED, &inst, now, json!({})),
        ]);
        let mut view = self.instance_view(&inst);
        if let Some(o) = view.as_object_mut() {
            o.insert("status".into(), json!(status));
        }
        Ok(view)
    }

    /// Records why an account cannot run (`None` when it can), for routing, the limits and the
    /// account list, and tells the app when that changed. Kept in memory only.
    /// Whether a separate Antigravity account must sign in again before it runs: its last
    /// launch could not confirm its own sign-in, or its sign-in was refused. Only a completed
    /// sign-in ([`Self::apply_login`]) or a changed account lifts this.
    fn own_sign_in_blocked(&self, observed: &ProviderInstance) -> bool {
        let inner = self.lock();
        let Ok(current) = inner.state.registry.live(observed.instance_id.as_str()) else {
            return false;
        };
        current.state == InstanceState::AuthRequired
            || inner
                .state
                .usage
                .get(&current.instance_id.fold_key())
                .and_then(|u| u.cannot_run.as_deref())
                == Some(crate::drivers::antigravity_layout::SIGN_IN_UNCONFIRMED_CODE)
    }

    fn installed_tool(&self, inst: &ProviderInstance) -> Option<String> {
        let ctx = self.context_without_secrets(inst).ok()?;
        self.factory.driver(inst).installed_tool(&ctx)
    }

    /// Set aside for what its tool answered, with the program that was installed then.
    fn set_aside(&self, inner: &mut Inner, inst: &ProviderInstance, err: &ProviderError, now: i64) {
        let tool = self.installed_tool(inst);
        let code = err
            .code
            .map_or("cannot_run", crate::driver::ReasonCode::as_str);
        let usage = inner.state.usage_mut(inst);
        usage.refuse(code.to_owned(), tool, now);
    }

    fn note_cannot_run(&self, observed: &ProviderInstance, code: Option<&str>, tool: Option<&str>) {
        let now = self.now();
        let mut inner = self.lock();
        let Ok(current) = inner.state.registry.live(observed.instance_id.as_str()) else {
            return;
        };
        if current.config_generation != observed.config_generation {
            return;
        }
        let current = current.clone();
        let usage = inner.state.usage_mut(&current);
        let code = code.map(str::to_owned);
        // A setup check that finds the tool installed says nothing about what a turn on it is
        // refused for.
        if usage.cannot_run == code || (code.is_none() && usage.stays_set_aside(tool)) {
            return;
        }
        match code {
            Some(code) => usage.refuse(code, tool.map(str::to_owned), now),
            None => usage.set_cannot_run(None, now),
        }
        let event = inner
            .state
            .account_event(ev::QUOTA_UPDATED, &current, now, json!({}));
        drop(inner);
        self.emit(vec![event]);
    }

    /// The person pressed Continue or "check again": every account its own tool refused for
    /// billing ([`crate::driver::is_billing_refusal`]) is tried again on the next turn (they
    /// may have paid), and so is one whose tool was replaced since. A new refusal sets it
    /// aside again. Returns the accounts lifted.
    pub fn recheck_refused_accounts(&self) -> Vec<String> {
        let now = self.now();
        let mut inner = self.lock();
        let refused: Vec<ProviderInstance> = inner
            .state
            .registry
            .list(false)
            .into_iter()
            .filter(|inst| {
                let Some(usage) = inner.state.usage.get(&inst.instance_id.fold_key()) else {
                    return false;
                };
                usage.cannot_run.as_deref().is_some_and(|code| {
                    crate::driver::is_billing_refusal(code)
                        || (crate::driver::is_approvals_refusal(code)
                            && !usage.stays_set_aside(self.installed_tool(inst).as_deref()))
                })
            })
            .cloned()
            .collect();
        let mut events = Vec::new();
        for inst in &refused {
            inner.state.usage_mut(inst).set_cannot_run(None, now);
            events.push(
                inner
                    .state
                    .account_event(ev::QUOTA_UPDATED, inst, now, json!({})),
            );
        }
        drop(inner);
        if !events.is_empty() {
            self.emit(events);
        }
        refused
            .into_iter()
            .map(|i| i.instance_id.to_string())
            .collect()
    }

    fn observe_cli_auth(
        self: &Arc<Self>,
        observed: &ProviderInstance,
        auth: crate::setup::AuthState,
    ) -> Result<(), HubError> {
        use crate::setup::AuthState;
        let changed = {
            let mut inner = self.lock();
            let current = inner.state.registry.live(observed.instance_id.as_str())?;
            if current.credential_generation != observed.credential_generation
                || current.config != observed.config
            {
                return Ok(());
            }
            let previous = inner.observed_cli_auth.insert(
                observed.instance_id.fold_key(),
                (observed.credential_generation, auth),
            );
            let previous =
                previous.filter(|(generation, _)| *generation == observed.credential_generation);
            previous.is_some_and(|(_, state)| state != AuthState::Authenticated)
                || (previous.is_none() && observed.discovery_error.is_some())
                || observed.state == InstanceState::AuthRequired
        };
        self.note_signed_in(observed, auth == AuthState::Authenticated);
        if auth == AuthState::Authenticated {
            self.recover_cli_login(observed)?;
            if changed {
                self.schedule_catalog_refresh(observed.instance_id.clone());
            } else {
                // Checked and signed in: it joins the saved rankings it was never offered.
                self.offer_account(
                    observed.instance_id.as_str(),
                    observed.credential_generation,
                    &observed.instance_nonce,
                );
            }
        }
        Ok(())
    }

    /// Clear a previous authentication failure only for the exact configuration probed.
    fn recover_cli_login(&self, observed: &ProviderInstance) -> Result<(), HubError> {
        if observed.state != InstanceState::AuthRequired {
            return Ok(());
        }
        let mut inner = self.lock();
        let inst = inner
            .state
            .registry
            .live_mut(observed.instance_id.as_str())?;
        if inst.config_generation != observed.config_generation
            || inst.credential_generation != observed.credential_generation
            || inst.state != InstanceState::AuthRequired
        {
            return Ok(());
        }
        inst.state = InstanceState::Active;
        inst.config_generation += 1;
        let inst = inst.clone();
        let usage = inner.state.usage_mut(&inst);
        if usage.unavailable == Some(Unavailability::AuthRequired) {
            usage.unavailable = None;
        }
        self.save(&inner)?;
        self.emit(vec![inner.state.account_event(
            ev::ACCOUNT_UPDATED,
            &inst,
            self.now(),
            json!({"configGeneration":inst.config_generation}),
        )]);
        Ok(())
    }

    /// `provider.detect`: real PATH/shim lookup, `--version`, and quiet auth check.
    ///
    /// When `instance_id` is provided, probes using that instance's isolated profile and
    /// configured binary override (unless `binary` is explicitly supplied). Otherwise probes
    /// `driver` against the daemon's host environment.
    pub fn detect(self: &Arc<Self>, spec: DetectSpec) -> Result<Value, HubError> {
        let now = self.now();
        // Settings checks each tool when it opens: read the tool PATH again (once for the
        // whole burst), so a tool installed since is found without restarting Tamma.
        if matches!(self.ambient, AmbientEnv::Process) {
            tamma_core::tool_path::refresh(tamma_core::tool_path::CACHE_AGE);
        }
        if let Some(id) = spec.instance_id.as_deref() {
            // Detection may run a program the request names: it never gets a secret.
            let (inst, ctx) = self.live_context_without_secrets(id)?;
            let override_bin = spec
                .binary
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| ctx.instance.config.get("binary").and_then(Value::as_str));
            let env_vars: Vec<(String, String)> = ctx
                .env
                .vars()
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            if let Some(agent) = Self::acp_agent(&inst.driver)? {
                agent.program(override_bin)?;
                if let Some(path) = override_bin.and_then(|bin| {
                    crate::detect::resolve_executable_in_env(bin, &env_vars, cfg!(windows))
                }) {
                    crate::acp_catalog::Agent::validate_target(&path)?;
                }
            }
            // A program the request names is never a quiet check.
            let pids = if spec.binary.as_deref().is_some_and(|b| !b.trim().is_empty()) {
                self.agent_pids.clone()
            } else {
                self.check_pids(&inst)
            };
            let mut result = crate::detect::detect_account(
                &inst.driver,
                override_bin,
                &env_vars,
                Some(&ctx.profile_root),
                crate::drivers::antigravity_layout::wants_own_sign_in(&inst.account_home),
                crate::drivers::antigravity_layout::own_folder(&ctx).as_deref(),
                now,
                &pids,
            );
            let same_binary = spec
                .binary
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none_or(|bin| {
                    Some(bin) == ctx.instance.config.get("binary").and_then(Value::as_str)
                        || Some(bin) == inst.config.get("binary").and_then(Value::as_str)
                });
            let cannot_run = result.auth_state == crate::setup::AuthState::CannotRun;
            // A separate Antigravity account on agy 1.5.22+: its sign-in file decides only
            // whether it may be signed in. Detection never lifts a stop from its last launch
            // or a refused sign-in: only a completed sign-in does.
            let code_flow = result.login_flow.as_deref() == Some("code");
            if code_flow && self.own_sign_in_blocked(&inst) {
                self.note_signed_in(&inst, false);
                result.auth_state = crate::setup::AuthState::Required;
                result.auth_reason =
                    Some(crate::drivers::antigravity_layout::SIGN_IN_UNCONFIRMED_CODE.to_owned());
                result.auth_detail = "Sign in to this account again.".to_owned();
            } else {
                if result.installed
                    && same_binary
                    && !cannot_run
                    && !code_flow
                    && self.acp_verified(&ctx)
                {
                    result.auth_state = crate::setup::AuthState::Authenticated;
                }
                if same_binary {
                    self.note_cannot_run(
                        &inst,
                        result.auth_reason.as_deref().filter(|_| cannot_run),
                        self.factory.driver(&inst).installed_tool(&ctx).as_deref(),
                    );
                    self.observe_cli_auth(&inst, result.auth_state)?;
                }
            }
            let mut val = serde_json::to_value(&result)?;
            if let Some(o) = val.as_object_mut() {
                o.insert("instance_id".into(), json!(inst.instance_id));
                // Not signed in, but turns get a key from the account's Environment. Only the
                // saved names are looked at: no value is read.
                if result.auth_state == crate::setup::AuthState::Required
                    && inst
                        .secret_env
                        .keys()
                        .any(|k| crate::launch_env::looks_like_credential(k))
                {
                    o.insert("uses_api_key".into(), json!(true));
                }
            }
            return Ok(val);
        }

        let driver_raw = spec
            .driver
            .as_deref()
            .ok_or_else(|| HubError::invalid("pass `instance_id` or `driver`"))?;
        let driver = crate::ids::DriverKind::parse(driver_raw)?;
        let env_vars = self.ambient_vars();
        let mut env_vars = env_vars;
        let mut binary = spec.binary;
        // The vendor's own program with the built-in commands is a quiet check; a program the
        // request names is not.
        let pids = if binary.as_deref().is_some_and(|b| !b.trim().is_empty()) {
            self.agent_pids.clone()
        } else {
            self.agent_pids.for_quiet_checks()
        };
        if let Some(agent) = Self::acp_agent(&driver)? {
            let name = agent.program(binary.as_deref())?;
            let path = crate::detect::resolve_executable_in_env(name, &env_vars, cfg!(windows));
            if let Some(path) = &path {
                crate::acp_catalog::Agent::validate_target(path)?;
            }
            binary = Some(path.map_or_else(|| name.to_owned(), |p| p.display().to_string()));
            env_vars.retain(|(k, _)| crate::launch_env::allowed_ambient(k));
        }
        let result =
            crate::detect::detect_driver(&driver, binary.as_deref(), &env_vars, None, now, &pids);
        Ok(serde_json::to_value(&result)?)
    }

    /// The provider CLI a turn on `ctx`'s account runs, found as its driver finds it: the
    /// account's chosen absolute `binary`, else the driver's own program on its PATH, or the
    /// Agent SDK's own CLI. Its version is the kept reading: nothing is run here.
    fn turn_cli(ctx: &crate::driver::DriverContext) -> crate::detect::TurnCli {
        let env: Vec<(String, String)> = ctx.env.vars().clone().into_iter().collect();
        let bundled = ctx.instance.driver == crate::ids::DriverKind::ClaudeAgent
            && matches!(
                crate::drivers::claude::ClaudeTransport::from_config(&ctx.instance.config),
                Ok(crate::drivers::claude::ClaudeTransport::AgentSdk)
            );
        crate::detect::turn_cli(
            &ctx.instance.driver,
            crate::drivers::codex::absolute_config_path(&ctx.instance, "binary").as_deref(),
            bundled,
            &env,
            &ctx.agent_pids.for_quiet_checks(),
        )
    }

    /// `provider.cli.install.plan`: the reviewed install command for `driver` on this computer,
    /// shown to the person before anything runs (see [`crate::cli_install`]).
    pub fn cli_install_plan(
        &self,
        driver: &str,
    ) -> Result<crate::cli_install::InstallPlan, HubError> {
        let recipe = Self::cli_install_recipe(driver)?;
        let env = self.ambient_vars();
        let node = self.cli_install_node(recipe, &env);
        Ok(crate::cli_install::InstallPlan::new(
            recipe,
            recipe.launch(&env),
            crate::cli_install::running_elevated(),
            node,
        ))
    }

    /// [`crate::cli_install::Recipe::node_shortfall`], reading `node --version` the way tool
    /// versions are read.
    fn cli_install_node(
        &self,
        recipe: &crate::cli_install::Recipe,
        env: &[(String, String)],
    ) -> Option<crate::cli_install::NodeShortfall> {
        recipe.node_shortfall(env, |node| {
            let out = crate::detect::run_probe_command(
                &node.display().to_string(),
                &["--version".to_owned()],
                env,
                None,
                crate::detect::VERSION_PROBE_TIMEOUT,
                &self.agent_pids.for_quiet_checks(),
            )
            .ok()?;
            crate::detect::parse_cli_version(&out.stdout, &out.stderr, out.success)
        })
    }

    /// What `provider.cli.install` starts for `driver`: the reviewed command in the person's own
    /// environment (with the latest tool PATH), from their home folder.
    pub fn cli_install_launch(&self, driver: &str) -> Result<CliInstallLaunch, HubError> {
        let recipe = Self::cli_install_recipe(driver)?;
        let env = self.ambient_vars();
        let launch = recipe
            .launch(&env)
            .map_err(|e| HubError::not_found(e.message()))?;
        if let Some(short) = self.cli_install_node(recipe, &env) {
            return Err(HubError::not_found(short.message()));
        }
        let home = env
            .iter()
            .find(|(k, _)| {
                k.eq_ignore_ascii_case(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            })
            .map(|(_, v)| PathBuf::from(v))
            .filter(|p| p.is_dir())
            .unwrap_or_else(|| self.layout.root().to_path_buf());
        Ok(CliInstallLaunch {
            command: recipe.documented.to_owned(),
            terms_on_install: recipe.terms_on_install,
            cwd: home,
            argv: launch.argv,
            env: launch.env,
        })
    }

    fn cli_install_recipe(driver: &str) -> Result<&'static crate::cli_install::Recipe, HubError> {
        let driver = crate::ids::DriverKind::parse(driver)?;
        crate::cli_install::Platform::current()
            .and_then(|p| crate::cli_install::recipe(&driver, p))
            .ok_or_else(crate::cli_install::no_recipe)
    }

    /// Whether direct verified installation for `driver` requires terms-on-install confirmation.
    /// Fails closed (`true`) if the recipe table cannot be read for this platform.
    pub fn cli_install_direct_terms_on_install(driver: &str) -> Result<bool, HubError> {
        let parsed = crate::ids::DriverKind::parse(driver)?;
        if !crate::direct_install::is_supported(&parsed) {
            return Err(HubError::not_found(
                "Direct verified installation is only available for Antigravity and Codex.",
            ));
        }
        Ok(Self::cli_install_recipe(driver)
            .map(|r| r.terms_on_install)
            .unwrap_or(true))
    }

    /// Downloads, verifies (SHA-512/SHA-256), and installs the official CLI binary for `driver`
    /// (`antigravity` or `codex`) into the standard per-user tool directory.
    pub fn cli_install_direct(
        &self,
        driver: &str,
    ) -> Result<crate::direct_install::DirectInstallResult, HubError> {
        let parsed = crate::ids::DriverKind::parse(driver)?;
        let target =
            crate::direct_install::DirectDriver::from_driver(&parsed).ok_or_else(|| {
                HubError::not_found(
                    "Direct verified installation is only available for Antigravity and Codex.",
                )
            })?;
        let env = self.ambient_vars();
        crate::direct_install::install(target, &env)
    }

    /// Prepares an isolated PTY launch for running an instance's official CLI login command.
    pub fn login_terminal_launch(&self, id: &str) -> Result<LoginTerminalLaunch, HubError> {
        self.prepare_login_terminal(id)?
            .ok_or_else(|| HubError::invalid("Use this agent’s ACP sign-in flow."))
    }

    /// None selects the agent's own authenticate RPC instead of a PTY.
    pub fn prepare_login_terminal(
        &self,
        id: &str,
    ) -> Result<Option<LoginTerminalLaunch>, HubError> {
        // A sign-in terminal never gets a secret, and a locked keychain never blocks sign-in.
        let (inst, ctx) = self.live_context_without_secrets(id)?;
        let mut env_vars: Vec<(String, String)> = ctx
            .env
            .vars()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let binary_override = ctx.instance.config.get("binary").and_then(Value::as_str);
        let candidates = crate::detect::driver_binary_candidates(&inst.driver);
        let resolved = if let Some(ov) = binary_override.filter(|s| !s.trim().is_empty()) {
            crate::detect::resolve_executable_in_env(ov, &env_vars, cfg!(windows))
                .ok_or_else(|| HubError::not_found(crate::detect::not_found_detail(ov)))?
        } else {
            candidates
                .iter()
                .find_map(|cand| {
                    crate::detect::resolve_executable_in_env(cand, &env_vars, cfg!(windows))
                })
                .ok_or_else(|| {
                    let name = candidates.first().copied().unwrap_or("CLI");
                    HubError::not_found(crate::detect::not_found_detail(name))
                })?
        };
        // A separate account on agy 1.5.22+ never signs in from a terminal (that would use this
        // computer's sign-in): it pastes the code from the Google page (`login_start`).
        if inst.driver == crate::ids::DriverKind::Antigravity
            && crate::drivers::antigravity_layout::needs_file_sign_in(
                &ctx,
                &resolved.to_string_lossy(),
            )
        {
            return Ok(None);
        }
        if inst.driver == crate::ids::DriverKind::Antigravity {
            // Updates happen only when the person asks, from Settings.
            crate::drivers::antigravity_layout::agy_env_pairs(&mut env_vars);
        }
        let path = resolved.to_string_lossy();
        let login_args: Vec<String> =
            if let Some(args) = crate::detect::driver_login_args(&inst.driver) {
                crate::detect::login_args_for_binary(&inst.driver, &path, args)
                    .iter()
                    .map(|s| s.to_string())
                    .collect()
            } else if matches!(inst.driver, crate::ids::DriverKind::AcpRegistry(_)) {
                let agent = crate::drivers::AcpDriver::new(inst.driver.clone());
                let Some((args, env)) = agent
                    .terminal_auth(&ctx)
                    .map_err(|e| HubError::invalid(e.message))?
                else {
                    return Ok(None);
                };
                let recipe = Self::acp_agent(&inst.driver)?
                    .ok_or_else(|| HubError::invalid("Missing agent recipe"))?;
                if env.iter().any(|(k, v)| recipe.env.get(k) != Some(v)) {
                    return Err(HubError::invalid(
                        "Unsupported terminal sign-in environment.",
                    ));
                }
                args
            } else {
                return Err(HubError::invalid("This provider has no CLI login command."));
            };
        let mut argv = Vec::with_capacity(login_args.len() + 1);
        if cfg!(windows) && crate::detect::is_windows_batch_shim(&resolved) {
            argv.push("cmd.exe".into());
            argv.push("/D".into());
            argv.push("/V:OFF".into());
            argv.push("/C".into());
            // Keep the quoted filename out of portable-pty's C-style argv quoting.
            env_vars.push(("TAMMA_LOGIN_SHIM".into(), format!("\"{path}\"")));
            argv.push("@%TAMMA_LOGIN_SHIM%".into());
        } else {
            argv.push(resolved.to_string_lossy().into_owned());
        }
        argv.extend(login_args);
        {
            let mut inner = self.lock();
            inner.observed_cli_auth.insert(
                inst.instance_id.fold_key(),
                (inst.credential_generation, crate::setup::AuthState::Unknown),
            );
            // Signing in again: not known to be signed in until it is checked.
            inner.seen_signed_in.remove(&inst.instance_id.fold_key());
        }
        Ok(Some(LoginTerminalLaunch {
            instance_id: inst.instance_id.to_string(),
            cwd: ctx.profile_root,
            argv,
            env: env_vars,
        }))
    }
}

/// This install's identity salt: read from `path`, or created (32 random bytes, owner-only).
/// Work for an account outlived it: the account was removed (perhaps added again under the same
/// name) or signed in again meanwhile. Nothing is written.
fn account_changed() -> HubError {
    HubError::conflict("This account changed while the check ran. Try again.")
}

/// Saved state from a newer Tamma: say so plainly, and never touch it.
fn newer_state_error() -> HubError {
    HubError::invalid("This data was saved by a newer version of Tamma. Update Tamma to open it.")
}

fn load_identity_salt(path: &std::path::Path) -> Result<[u8; 32], HubError> {
    if let Ok(text) = std::fs::read_to_string(path) {
        if let Ok(bytes) = hex::decode(text.trim()) {
            if let Ok(salt) = <[u8; 32]>::try_from(bytes.as_slice()) {
                return Ok(salt);
            }
        }
    }
    let mut salt = [0u8; 32];
    getrandom::getrandom(&mut salt)
        .map_err(|_| HubError::internal("could not create the identity salt"))?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, hex::encode(salt))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(salt)
}

/// Without any saved order, the main coding tools come first (in the order the user added
/// them); everything else follows.
fn default_driver_rank(driver: &crate::ids::DriverKind) -> u8 {
    use crate::ids::DriverKind::*;
    match driver {
        ClaudeAgent => 0,
        Codex => 1,
        Gemini => 2,
        _ => 3,
    }
}

/// `Some(in_fallback_list)` for accounts visible to the caller.
fn account_visibility(
    inst: &ProviderInstance,
    ranked: &BTreeMap<String, bool>,
    project: Option<&str>,
) -> Option<bool> {
    match ranked.get(&inst.instance_id.fold_key()) {
        Some(true) => Some(true),
        Some(false) => None,
        None if project.is_none() || inst.enabled => Some(false),
        None => None,
    }
}

fn account_can_run(state: &HubState, inst: &ProviderInstance, now: i64) -> bool {
    inst.enabled
        && inst.state == InstanceState::Active
        && state
            .usage
            .get(&inst.instance_id.fold_key())
            .is_none_or(|u| u.cannot_run_at(now).is_none())
}

fn named_account(inst: &ProviderInstance) -> crate::health::NamedAccount {
    crate::health::NamedAccount {
        account_id: inst.instance_id.to_string(),
        provider: inst.driver.display_provider(),
        account: account_label(inst),
    }
}

fn account_label(inst: &ProviderInstance) -> String {
    let label = if inst.account_label.is_empty() {
        &inst.display_name
    } else {
        &inst.account_label
    };
    if contains_location(label) {
        return inst.instance_id.to_string();
    }
    tamma_core::redact::redact(label)
}

/// Why a model list is missing. It carries only what Tamma knows (the error's kind), so the
/// log and the account's reason are always Tamma's own words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiscoveryFailure {
    /// The list call answered with no model Tamma keeps.
    Empty,
    /// The account's environment could not be prepared; no list call ran.
    NotPrepared,
    /// The list call failed with this kind.
    Call(ErrorKind),
}

impl DiscoveryFailure {
    /// As the account shows it: "no model list" only for a tool that has none (`Unsupported`).
    fn reason(self) -> &'static str {
        match self {
            DiscoveryFailure::Empty => "the provider returned no models",
            DiscoveryFailure::NotPrepared => "the account could not be prepared",
            DiscoveryFailure::Call(kind) => match kind {
                ErrorKind::AuthExpired => "not signed in",
                ErrorKind::CannotRun => "this account can't run with the installed version",
                ErrorKind::Unsupported => "the tool does not provide a model list",
                ErrorKind::RateLimited => "too many requests",
                ErrorKind::Unavailable => "the provider is unavailable",
                _ => "the list call failed",
            },
        }
    }
}

fn contains_location(text: &str) -> bool {
    text.split(|c: char| c.is_whitespace() || "=()[]{}\"',;".contains(c))
        .any(|part| {
            (part.len() > 1 && part.starts_with('/'))
                || [":/", "~/", "./", "/..", "\\"]
                    .iter()
                    .any(|marker| part.contains(marker))
        })
}

fn safe_model_metadata(model: &str) -> bool {
    crate::probers::valid_model_id(model)
        && !contains_location(model)
        && tamma_core::redact::redact(model) == model
}

#[cfg(test)]
mod model_metadata_tests {
    use super::{contains_location, safe_model_metadata, DiscoveryFailure};

    #[test]
    fn wrapped_or_prefixed_paths_are_filtered_from_account_metadata() {
        for text in [
            "Work (/example/alice/.claude)",
            "home=/example/alice",
            "dir=~/creds",
            "\"/example/alice\"",
            "path=C:/Example/alice",
            "diskC:/Example/alice",
            "foo/../../etc/passwd",
            "vendor/..",
            "file:/etc/passwd",
            "folder=[{('/example/alice')}],",
            "path=foo/./creds",
        ] {
            assert!(contains_location(text), "{text}");
            assert!(!safe_model_metadata(text), "{text}");
        }
        assert!(!contains_location("Work / Personal"));
        for model in ["vendor/model", "vendor/model:tag", "vendor/model:v1.2"] {
            assert!(safe_model_metadata(model), "{model}");
        }
    }

    /// "No model list" only for a tool that has none; a failed call or a failed preparation
    /// says so, signed out says so.
    #[test]
    fn a_missing_model_list_says_why() {
        use crate::driver::ErrorKind;
        let call = |kind| DiscoveryFailure::Call(kind).reason();
        assert_eq!(
            DiscoveryFailure::Empty.reason(),
            "the provider returned no models"
        );
        assert_eq!(
            DiscoveryFailure::NotPrepared.reason(),
            "the account could not be prepared"
        );
        assert_eq!(
            call(ErrorKind::Unsupported),
            "the tool does not provide a model list"
        );
        assert_eq!(call(ErrorKind::AuthExpired), "not signed in");
        assert_eq!(
            call(ErrorKind::CannotRun),
            "this account can't run with the installed version"
        );
        assert_eq!(call(ErrorKind::RateLimited), "too many requests");
        assert_eq!(call(ErrorKind::Unavailable), "the provider is unavailable");
        for kind in [
            ErrorKind::Unknown,
            ErrorKind::QuotaExhausted,
            ErrorKind::InvalidRequest,
            ErrorKind::Cancelled,
        ] {
            assert_eq!(call(kind), "the list call failed", "{kind:?}");
        }
    }
}

/// Bounded, deduplicated, order-preserving catalog.
// Claude Code aliases, Codex model/list, agy models, Gemini CLI model aliases,
// and opencode models. These are usable CLI identifiers, independent of entitlement.
fn known_models(driver: &crate::ids::DriverKind) -> &'static [&'static str] {
    use crate::ids::DriverKind::*;
    match driver {
        ClaudeAgent => crate::drivers::claude::MODEL_ALIASES,
        Codex => &["gpt-6.2-sol", "gpt-6.2-astra"],
        // https://geminicli.com/docs/cli/model/
        Gemini => &["gemini-2.5-pro", "gemini-2.5-flash"],
        Antigravity => &[
            "gemini-4-neon-medium",
            "gemini-4-neon-high",
            "gemini-4-carbon-medium",
        ],
        OpenCode => &["opencode/big-pickle", "opencode/beam-free"],
        _ => &[],
    }
}

fn sanitize_catalog(models: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for m in models {
        if crate::probers::valid_model_id(m) && !out.contains(m) {
            out.push(m.clone());
            if out.len() >= MAX_CATALOG_MODELS {
                break;
            }
        }
    }
    out
}

/// Where turns that name no folder get theirs ([`own_turn_folder`]), under Tamma's folder (the
/// state root: the only place outside a run a turn policy accepts as a run or scratch folder).
/// The daemon clears it at startup ([`sweep_own_turn_folders`]).
const OWN_TURN_FOLDERS: &str = "turn-scratch";

/// The temp folder inside a turn's own folder ([`own_turn_folder`]): its `TMPDIR`.
const OWN_TURN_TEMP: &str = "tmp";

/// A new, empty, private (`0700` on Unix) folder for one attempt of a turn that names none, so
/// the command sandbox can confine it. Removed, with whatever the turn left in it, when the
/// returned guard drops. `None` (logged) when it cannot be made: the turn then does not start.
fn own_turn_folder(
    state_root: &std::path::Path,
) -> Option<tamma_core::private_dir::PrivateDirGuard> {
    let made = tamma_core::private_dir::ensure_private_dir(state_root, &[OWN_TURN_FOLDERS])
        .and_then(|parent| {
            tamma_core::private_dir::PrivateDirGuard::create_new(
                &parent,
                &format!("turn-{}", uuid::Uuid::now_v7()),
            )
        });
    match made {
        Ok(guard) => Some(guard),
        Err(err) => {
            tracing::warn!(error = %err, "could not make a folder for a turn that names none; it does not start");
            None
        }
    }
}

/// Whether `name` is one [`own_turn_folder`] makes: `turn-` and a UUIDv7 in its usual form.
fn is_own_turn_folder_name(name: &str) -> bool {
    name.strip_prefix("turn-").is_some_and(|id| {
        uuid::Uuid::parse_str(id).is_ok_and(|u| u.get_version_num() == 7 && u.to_string() == id)
    })
}

/// Clears what turns left in `<state_root>/turn-scratch/` ([`own_turn_folder`]) when the
/// daemon stopped mid-turn. Call it once at startup, after the single-instance lock is taken
/// and before the hub can dispatch a turn: a folder a live attempt holds would otherwise go.
/// Only entries named `turn-<uuid7>` directly inside it are touched: a folder is removed with
/// what is in it, never following a link at any level; a link is removed as a link, its target
/// left alone; anything else stays. Returns how many entries were removed (logged as a count,
/// never a path).
pub fn sweep_own_turn_folders(state_root: &std::path::Path) -> usize {
    let Ok(root) = tamma_core::paths::canonicalize(state_root) else {
        return 0;
    };
    let names = match tamma_core::private_dir::list_real_child_names(&root, &[OWN_TURN_FOLDERS]) {
        Ok(names) => names,
        Err(_) => {
            tracing::warn!("could not read the folder of turns that name none; left as it is");
            return 0;
        }
    };
    let (mut removed, mut kept) = (0usize, 0usize);
    for name in names.iter().filter(|n| is_own_turn_folder_name(n)) {
        // A real folder of ours: removed through open folders, refusing links at every level.
        let gone = tamma_core::private_dir::remove_private_dir(&root, &[OWN_TURN_FOLDERS, name])
            .is_ok()
            || {
                // A link with that name: unlink the link itself (never its target).
                let path = root.join(OWN_TURN_FOLDERS).join(name);
                std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink())
                    && std::fs::remove_file(&path).is_ok()
            };
        if gone {
            removed += 1;
        } else {
            kept += 1;
        }
    }
    if removed + kept > 0 {
        tracing::info!(
            removed,
            kept,
            "cleared the folders turns left behind when Tamma last stopped"
        );
        // One act for the whole sweep: the folder and the counts, never the names in it.
        tamma_core::act_own::record(tamma_core::act_own::OwnAct::state_swept(
            &root.join(OWN_TURN_FOLDERS),
            removed,
            kept,
        ));
    }
    removed
}

/// The owner supplies its authorized canonical root. Reject a removed root, a file,
/// or a new symlink redirecting the launch outside that root.
fn validated_turn_root(root: &std::path::Path) -> Result<PathBuf, HubError> {
    let path = tamma_core::paths::canonicalize(root)
        .map_err(|e| HubError::invalid(format!("invalid turn directory: {e}")))?;
    if !path.is_dir() || path != tamma_core::paths::simplified(root) {
        return Err(HubError::invalid(
            "turn directory must be a canonical project or worktree root",
        ));
    }
    Ok(path)
}

#[cfg(test)]
mod own_turn_folder_tests {
    use super::*;

    fn turn_name() -> String {
        format!("turn-{}", uuid::Uuid::now_v7())
    }

    #[test]
    fn names_are_turn_and_a_uuid7_in_its_usual_form() {
        let id = uuid::Uuid::now_v7();
        assert!(is_own_turn_folder_name(&format!("turn-{id}")));
        assert!(!is_own_turn_folder_name(&format!(
            "turn-{}",
            uuid::Uuid::new_v4()
        )));
        assert!(!is_own_turn_folder_name(&format!("turn-{}", id.simple())));
        assert!(!is_own_turn_folder_name(&format!(
            "turn-{}",
            id.to_string().to_uppercase()
        )));
        assert!(!is_own_turn_folder_name(&format!("x-{id}")));
        assert!(!is_own_turn_folder_name("turn-"));
    }

    /// A folder a turn left (with a file in it) goes at startup; other entries stay.
    #[test]
    fn a_leftover_turn_folder_is_removed_and_nothing_else() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let parent =
            tamma_core::private_dir::ensure_private_dir(&state, &[OWN_TURN_FOLDERS]).unwrap();
        let left = parent.join(turn_name());
        std::fs::create_dir_all(left.join("nested")).unwrap();
        std::fs::write(left.join("nested").join("file"), b"x").unwrap();
        let other = parent.join("keep-me");
        std::fs::create_dir(&other).unwrap();
        let a_file = parent.join(turn_name());
        std::fs::write(&a_file, b"not a folder").unwrap();

        assert_eq!(sweep_own_turn_folders(&state), 1);
        assert!(!left.exists());
        assert!(other.is_dir(), "only turn-<uuid7> entries are touched");
        assert!(a_file.is_file(), "only folders and links are removed");
        assert_eq!(sweep_own_turn_folders(&state), 0);
        // No folder at all: nothing to do.
        assert_eq!(sweep_own_turn_folders(&state.join("missing")), 0);
    }

    /// A sweep that acts is recorded as one `ACT.STATE.REMOVED` with counts only: the
    /// folder, how many it removed and kept, never the names in it. A sweep with nothing to
    /// do records nothing.
    #[test]
    fn a_sweep_is_recorded_as_one_act_with_its_counts() {
        use tamma_core::act_events as act;
        let _lock = tamma_core::act_own::test_lock();
        let tmp = tempfile::tempdir().unwrap();
        let state = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let parent =
            tamma_core::private_dir::ensure_private_dir(&state, &[OWN_TURN_FOLDERS]).unwrap();
        let mine = format!("{}\0", parent.to_string_lossy());
        let (sink, seen) = tamma_core::act_own::collect_where(
            |id| tamma_decide::matrix::effective_level(id).map(|(level, _)| level),
            move |a| a.key.starts_with(&mine),
        );
        let names = [turn_name(), turn_name()];
        for name in &names {
            std::fs::create_dir(parent.join(name)).unwrap();
        }

        assert_eq!(sweep_own_turn_folders(&state), 2);
        assert_eq!(sweep_own_turn_folders(&state), 0);
        assert!(tamma_core::act_own::flush());
        drop(sink);
        let events = seen.lock().unwrap().clone();
        assert_eq!(events.len(), 1, "one act per sweep that acts");
        let e = &events[0];
        assert_eq!(e.event_type, act::STATE_REMOVED);
        let p = &e.payload;
        assert_eq!(p["actionId"], "fs.delete");
        assert_eq!(p["status"], "ok");
        assert_eq!(
            (p["removed"].as_u64(), p["kept"].as_u64()),
            (Some(2), Some(0))
        );
        let shown = act::shown_path(&parent.to_string_lossy(), None);
        assert_eq!(p["path"], shown.as_str());
        let text = p.to_string();
        assert!(
            names.iter().all(|n| !text.contains(n.as_str())),
            "no folder name is in the event"
        );
        assert!(
            act::content_keys(p).is_empty(),
            "content keys {:?}",
            act::content_keys(p)
        );
    }

    /// A link with a turn folder's name is removed as a link: what it points at stays.
    #[cfg(unix)]
    #[test]
    fn a_link_is_removed_and_its_target_stays() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let state = base.join("state");
        let outside = base.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("keep"), b"x").unwrap();
        let parent =
            tamma_core::private_dir::ensure_private_dir(&state, &[OWN_TURN_FOLDERS]).unwrap();
        let link = parent.join(turn_name());
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        assert_eq!(sweep_own_turn_folders(&state), 1);
        assert!(
            std::fs::symlink_metadata(&link).is_err(),
            "the link is gone"
        );
        assert!(outside.join("keep").is_file(), "its target is untouched");
    }

    /// `turn-scratch` itself a link (here, to a folder holding a turn folder's name): the sweep
    /// cannot list it without following the link, so it touches nothing and reports none.
    #[cfg(unix)]
    #[test]
    fn a_turn_scratch_link_is_left_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let state = base.join("state");
        let outside = base.join("outside");
        let theirs = outside.join(turn_name());
        std::fs::create_dir_all(&theirs).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        std::os::unix::fs::symlink(&outside, state.join(OWN_TURN_FOLDERS)).unwrap();

        assert_eq!(sweep_own_turn_folders(&state), 0);
        assert!(theirs.is_dir(), "nothing behind the link is removed");
        assert!(std::fs::symlink_metadata(state.join(OWN_TURN_FOLDERS))
            .unwrap()
            .file_type()
            .is_symlink());
    }

    /// The folder a dispatch makes is one the sweep would clear: the sweep only runs before
    /// any turn can start (`tammad` `open_sandbox`, before the hub opens).
    #[test]
    fn own_turn_folders_are_what_the_sweep_clears() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let made = own_turn_folder(&state).unwrap();
        let parent = state.join(OWN_TURN_FOLDERS);
        let name = made
            .path()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        assert!(is_own_turn_folder_name(&name));
        std::mem::forget(made); // as a daemon that stopped mid-turn leaves it
        assert_eq!(sweep_own_turn_folders(&state), 1);
        assert!(!parent.join(name).exists());
    }
}

#[cfg(test)]
mod turn_directory_tests {
    use super::*;
    #[test]
    fn accepts_only_existing_canonical_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let normal = tamma_core::paths::simplified(&root);
        assert_eq!(validated_turn_root(&root).unwrap(), normal);
        assert_eq!(validated_turn_root(normal).unwrap(), normal);
        let file = root.join("file");
        std::fs::write(&file, b"x").unwrap();
        assert!(validated_turn_root(&file).is_err());
        assert!(validated_turn_root(&root.join("missing")).is_err());
        #[cfg(unix)]
        {
            let alias = root.join("redirect");
            std::os::unix::fs::symlink(root.parent().unwrap(), &alias).unwrap();
            assert!(validated_turn_root(&alias).is_err());
        }
    }
}

#[cfg(test)]
mod fallback_reason_tests {
    use super::*;

    fn decision(position: usize, exclusions: Vec<Exclusion>) -> CandidateDecision {
        CandidateDecision {
            position,
            instance_id: format!("acct-{position}"),
            model: String::new(),
            tier: None,
            eligible: exclusions.is_empty(),
            exclusions,
            next_eligible_at_ms: None,
            recovery_trial: false,
        }
    }

    #[test]
    fn names_why_the_nearest_account_ahead_was_passed_over() {
        let decisions = vec![
            decision(0, vec![Exclusion::AuthRequired]),
            decision(
                1,
                vec![Exclusion::QuotaExhausted {
                    window: Some("weekly".into()),
                    resets_at_ms: None,
                }],
            ),
            decision(2, vec![]),
            decision(3, vec![Exclusion::CircuitOpen { until_ms: 1 }]),
        ];
        assert_eq!(fallback_reason(&decisions, 0), None, "the first account");
        assert_eq!(
            fallback_reason(&decisions, 2).as_deref(),
            Some("quota_exhausted")
        );
        assert_eq!(
            fallback_reason(&decisions, 1).as_deref(),
            Some("auth_required")
        );
        // Every account ahead could run: started further down on purpose, no reason.
        assert_eq!(fallback_reason(&decisions[2..], 3), None);
    }
}

#[cfg(test)]
mod account_reuse_tests {
    mod login_result_tests;
    use super::*;
    use crate::setup::{AuthState, AuthStatus};

    fn hub(dir: &std::path::Path) -> Arc<ProviderHub> {
        hub_with(dir, crate::drivers::ScriptedFactory::new())
    }

    #[test]
    fn turns_get_local_servers_unless_the_person_turned_them_off() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        // On by default: no ask, and nothing for the person to do.
        assert!(hub.local_test_server_enabled());
        // The off switch: turns are prepared without local servers, as before.
        hub.set_local_test_server(false).unwrap();
        assert!(!hub.local_test_server_enabled());
        hub.set_local_test_server(true).unwrap();
        assert!(hub.local_test_server_enabled());
    }

    #[test]
    fn tool_turns_carry_the_standing_sandbox_instruction() {
        let dir = tempfile::tempdir().unwrap();
        let with_loopback = turn_request_input(Some(dir.path()), true, true, "Run the tests.");
        assert!(
            with_loopback.contains("sandbox stays on"),
            "{with_loopback}"
        );
        assert!(
            with_loopback.contains("dangerouslyDisableSandbox does nothing"),
            "{with_loopback}"
        );
        assert!(
            with_loopback.contains("listening on loopback is allowed"),
            "{with_loopback}"
        );
        assert!(with_loopback.ends_with("Run the tests."));

        let without_loopback = turn_request_input(Some(dir.path()), true, false, "Run the tests.");
        assert!(
            without_loopback.contains("sandbox stays on"),
            "{without_loopback}"
        );
        assert!(
            without_loopback.contains("dangerouslyDisableSandbox does nothing"),
            "{without_loopback}"
        );
        assert!(
            !without_loopback.contains("listening on loopback is allowed"),
            "{without_loopback}"
        );

        // Tool-less turns and turns without a checkout do not get shell/sandbox instructions.
        let toolless = turn_request_input(Some(dir.path()), false, true, "Vote.");
        assert!(
            !toolless.contains("dangerouslyDisableSandbox"),
            "{toolless}"
        );
        let no_cwd = turn_request_input(None, true, true, "Review the diff.");
        assert_eq!(no_cwd, "Review the diff.");

        // End-to-end through `ProviderHub::run_turn`: the driver receives the standing line
        // when `cwd` is set and tools are enabled, and updates when local servers are toggled.
        let factory = crate::drivers::ScriptedFactory::new();
        let hub = hub_with(dir.path(), factory.clone());
        let reg: RegisterSpec = serde_json::from_value(json!({
            "instance_id": "claude-main",
            "driver": "claude",
            "account": "dev@example.com",
            "account_home": "isolated",
            "display_name": "Claude",
            "models": ["m"],
        }))
        .unwrap();
        hub.register(reg).unwrap();
        let chain: ChainSetSpec = serde_json::from_value(json!({
            "chain": {
                "id": "coding",
                "scope": { "role": "implementer" },
                "entries": [{ "instance_id": "claude-main", "model": "m" }],
            }
        }))
        .unwrap();
        hub.set_chain(chain).unwrap();
        let canonical = tamma_core::paths::canonicalize(dir.path()).unwrap();
        let mut s1: TurnSpec = serde_json::from_value(json!({
            "workflow_id": "wf-sb", "role": "implementer", "input": "Run tests."
        }))
        .unwrap();
        s1.cwd = Some(canonical);
        hub.run_turn(s1.clone()).unwrap();
        hub.set_local_test_server(false).unwrap();
        hub.run_turn(s1).unwrap();
        let reqs = factory.account("claude-main").requests();
        assert_eq!(reqs.len(), 2);
        assert!(
            reqs[0].input.contains(SANDBOX_STANDING_LINE_LOOPBACK),
            "{}",
            reqs[0].input
        );
        assert!(
            reqs[1].input.contains(SANDBOX_STANDING_LINE_NO_LOOPBACK),
            "{}",
            reqs[1].input
        );
        assert!(
            !reqs[1].input.contains("listening on loopback is allowed"),
            "{}",
            reqs[1].input
        );
    }

    #[test]
    fn invalid_combined_budget_edits_preserve_the_ledger() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let before = hub.budget_status(None).unwrap();
        for edit in [
            json!({"prices": {"version": "new", "models": {}}, "scope": "project:test", "currency": "EUR"}),
            json!({"prices": {"version": "", "models": {}}, "scope": "project:test", "hard_limit_micros": 5}),
        ] {
            let spec = serde_json::from_value(edit).unwrap();
            assert!(hub.budget_set(spec).is_err());
            assert_eq!(hub.budget_status(None).unwrap(), before);
        }
    }

    /// Every turn takes the pre-launch seal step first, even one that would start no
    /// subprocess (here: no account at all), and a failed seal refuses the turn.
    #[test]
    fn every_turn_seals_first_and_a_failed_seal_refuses_it() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let runs = Arc::new(AtomicUsize::new(0));
        let fail = Arc::new(AtomicBool::new(true));
        let (r, f) = (runs.clone(), fail.clone());
        hub.agent_pids.set_seal_hook(move || {
            r.fetch_add(1, Ordering::SeqCst);
            if f.load(Ordering::SeqCst) {
                Err(std::io::Error::other("read-only folder"))
            } else {
                Ok(())
            }
        });
        let spec = || -> TurnSpec {
            serde_json::from_value(
                json!({"workflow_id": "wf", "input": "hi", "role": "implementer"}),
            )
            .unwrap()
        };
        let refused = hub.run_turn(spec()).unwrap_err();
        assert!(refused.message.contains("unattended setup"), "{refused:?}");
        assert!(hub.agent_pids.ever_registered());
        fail.store(false, Ordering::SeqCst);
        let later = hub.run_turn(spec()).unwrap_err();
        assert!(!later.message.contains("unattended setup"), "{later:?}");
        assert_eq!(runs.load(Ordering::SeqCst), 2);
        assert!(hub.agent_pids.snapshot().is_empty());
        // Sealed now: later turns skip the step.
        let _ = hub.run_turn(spec());
        assert_eq!(runs.load(Ordering::SeqCst), 2);
    }

    fn hub_with(
        dir: &std::path::Path,
        factory: Arc<crate::drivers::ScriptedFactory>,
    ) -> Arc<ProviderHub> {
        open_hub(dir, factory, Arc::new(|_| {}))
    }

    /// Like [`hub_with`], with each account model refresh reported to the returned receiver by
    /// instance id, so a test can [`wait_for_refresh`].
    fn hub_reporting_refreshes(
        dir: &std::path::Path,
        factory: Arc<crate::drivers::ScriptedFactory>,
    ) -> (Arc<ProviderHub>, std::sync::mpsc::Receiver<String>) {
        let (refreshed, done) = std::sync::mpsc::channel();
        let hub = open_hub(
            dir,
            factory,
            Arc::new(move |e| {
                if e.event_type == ev::ACCOUNT_MODELS_REFRESHED {
                    if let Some(id) = e.payload["provider_instance_id"].as_str() {
                        let _ = refreshed.send(id.to_owned());
                    }
                }
            }),
        );
        (hub, done)
    }

    fn open_hub(
        dir: &std::path::Path,
        factory: Arc<crate::drivers::ScriptedFactory>,
        sink: EventSink,
    ) -> Arc<ProviderHub> {
        let mut config = HubConfig::new(dir.join("providers"));
        config.factory = factory;
        config.ambient = AmbientEnv::Fixed(vec![("HOME".into(), dir.display().to_string())]);
        Arc::new(
            ProviderHub::open(
                config,
                sink,
                tamma_core::agent_pids::AgentPidRegistry::new(),
            )
            .unwrap(),
        )
    }

    /// Waits for the model refresh that adding `id` starts in the background. That refresh's
    /// driver call would otherwise take "the next call" a test scripts, and its result would
    /// land on the account while the test asserts on it.
    fn wait_for_refresh(done: &std::sync::mpsc::Receiver<String>, id: &str) {
        assert_eq!(
            done.recv_timeout(std::time::Duration::from_secs(30))
                .unwrap(),
            id
        );
    }

    fn add(hub: &Arc<ProviderHub>, id: &str) {
        hub.register(
            serde_json::from_value(
                json!({"instance_id": id, "driver": "claude", "account_home": "isolated"}),
            )
            .unwrap(),
        )
        .unwrap();
    }

    /// Closing the hub (the daemon's drain) waits for a model refresh still running, so what it
    /// found is saved, and from then on never writes `state.json`. A save after the drain wrote
    /// this hub's state over the folder the next daemon had opened (`roles_required`
    /// `a_projects_order_without_a_role_stays_unused_after_the_upgrade` on Windows, where the
    /// refresh outlived the drain).
    #[test]
    fn closing_waits_for_a_running_refresh_and_then_never_saves() {
        let dir = tempfile::tempdir().unwrap();
        let factory = crate::drivers::ScriptedFactory::new();
        let (hub, refreshed) = hub_reporting_refreshes(dir.path(), factory.clone());
        let (started_tx, started) = std::sync::mpsc::channel::<()>();
        let (finish_tx, finish) = std::sync::mpsc::channel::<()>();
        factory.account("claude").during_next_discovery(move || {
            started_tx.send(()).unwrap();
            let _ = finish.recv_timeout(std::time::Duration::from_secs(30));
        });
        add(&hub, "claude");
        started
            .recv_timeout(std::time::Duration::from_secs(30))
            .unwrap();
        let closer = {
            let hub = hub.clone();
            std::thread::spawn(move || hub.close(std::time::Duration::from_secs(30)))
        };
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            !closer.is_finished(),
            "the hub closed while a model refresh was still running"
        );
        finish_tx.send(()).unwrap();
        closer.join().unwrap();
        // The refresh finished before the close returned.
        wait_for_refresh(&refreshed, "claude");

        // The next daemon owns the file now: nothing this hub does changes it.
        let state_path = dir.path().join("providers").join("state.json");
        let next = br#"{"written_by":"the next daemon"}"#;
        std::fs::write(&state_path, next).unwrap();
        hub.set_local_test_server(false).unwrap();
        assert!(!hub.local_test_server_enabled());
        assert_eq!(std::fs::read(&state_path).unwrap(), next);
    }

    /// A refresh still running at the drain's deadline is left behind with a warning: `close`
    /// returns at its timeout, and what the refresh finds later is not saved.
    #[test]
    fn closing_leaves_a_refresh_past_its_timeout_behind_and_it_saves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let factory = crate::drivers::ScriptedFactory::new();
        let (hub, refreshed) = hub_reporting_refreshes(dir.path(), factory.clone());
        let (started_tx, started) = std::sync::mpsc::channel::<()>();
        let (finish_tx, finish) = std::sync::mpsc::channel::<()>();
        factory.account("claude").during_next_discovery(move || {
            started_tx.send(()).unwrap();
            let _ = finish.recv_timeout(std::time::Duration::from_secs(30));
        });
        add(&hub, "claude");
        started
            .recv_timeout(std::time::Duration::from_secs(30))
            .unwrap();
        let state_path = dir.path().join("providers").join("state.json");
        let before = std::fs::read(&state_path).unwrap();
        let began = std::time::Instant::now();
        hub.close(std::time::Duration::from_millis(200));
        assert!(
            began.elapsed() < std::time::Duration::from_secs(10),
            "close waited {:?} past its 200 ms timeout",
            began.elapsed()
        );
        assert!(hub.is_closed());
        // The refresh ends now; its save comes before its event, and writes nothing.
        finish_tx.send(()).unwrap();
        wait_for_refresh(&refreshed, "claude");
        assert_eq!(std::fs::read(&state_path).unwrap(), before);
    }

    /// A thread holding the hub lock (stuck, or slow) can't hang the drain: `close` gives up on
    /// the lock at its timeout, and the holder's own save, if it makes one, writes nothing.
    #[test]
    fn closing_returns_while_another_thread_holds_the_hub_lock() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let (held_tx, held) = std::sync::mpsc::channel::<()>();
        let (release_tx, release) = std::sync::mpsc::channel::<()>();
        let holder = {
            let hub = hub.clone();
            std::thread::spawn(move || {
                let inner = hub.lock();
                held_tx.send(()).unwrap();
                let _ = release.recv_timeout(std::time::Duration::from_secs(30));
                hub.save(&inner)
            })
        };
        held.recv_timeout(std::time::Duration::from_secs(30))
            .unwrap();
        let state_path = dir.path().join("providers").join("state.json");
        let before = std::fs::read(&state_path).unwrap();
        let began = std::time::Instant::now();
        hub.close(std::time::Duration::from_millis(200));
        assert!(
            began.elapsed() < std::time::Duration::from_secs(10),
            "close waited {:?} for the hub lock past its 200 ms timeout",
            began.elapsed()
        );
        assert!(hub.is_closed());
        release_tx.send(()).unwrap();
        holder.join().unwrap().unwrap();
        assert_eq!(std::fs::read(&state_path).unwrap(), before);
    }

    #[test]
    fn an_account_that_cannot_run_says_why_in_the_chat_note() {
        let code = crate::drivers::antigravity_layout::SIGN_IN_UNCONFIRMED_CODE;
        let err = HubError::invalid("x")
            .with_data(json!({"exclusions": [{"reason": "cannot_run", "code": code}]}));
        assert_eq!(pin_exclusion(&err), code);
        let failed = crate::drivers::antigravity_layout::sign_in_unconfirmed();
        assert_eq!(pin_error_reason(&failed), code);
        assert_eq!(
            pin_fallback_phrase(code),
            "couldn't confirm it was using its own sign-in"
        );
        assert_eq!(
            pin_error_reason(&ProviderError::new(ErrorKind::AuthExpired, "x")),
            "auth_required"
        );
        let unavailable = pin_error_reason(&ProviderError::new(ErrorKind::ModelUnavailable, "x"));
        assert_eq!(unavailable, "model_unavailable");
        assert_eq!(pin_fallback_phrase(&unavailable), "cannot use that model");
    }

    fn signed_in(email: &str) -> AuthStatus {
        let mut status = AuthStatus::new(AuthState::Authenticated, "signed in");
        status.identity = crate::setup::identity_key(Some(email), None);
        status
    }

    /// A sign-in found for a replaced account is never the new account's, and an offer made
    /// for the old credentials is dropped: only the new account's own check lets it join.
    #[test]
    fn a_replaced_account_is_not_offered_on_the_old_ones_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let factory = crate::drivers::ScriptedFactory::new();
        let (hub, refreshed) = hub_reporting_refreshes(dir.path(), factory.clone());
        add(&hub, "first");
        wait_for_refresh(&refreshed, "first");
        add(&hub, "claude");
        wait_for_refresh(&refreshed, "claude");
        hub.set_roles(
            serde_json::from_value(json!({"roles": [
                {"role": "orchestrator", "entries": [{"instance_id": "first", "model": ""}]}
            ]}))
            .unwrap(),
        )
        .unwrap();
        let stale = hub.lock().state.registry.live("claude").unwrap().clone();
        // The new account's own check (its background model refresh) offers it to the
        // rankings. It is held until the old account's late sign-in and offer were checked.
        let (release, held) = std::sync::mpsc::channel::<()>();
        factory.account("claude").during_next_discovery(move || {
            let _ = held.recv_timeout(std::time::Duration::from_secs(30));
        });
        hub.remove("claude", None).unwrap();
        add(&hub, "claude");
        let fresh = hub.lock().state.registry.live("claude").unwrap().clone();
        let chat = |hub: &ProviderHub| {
            hub.lock().state.chains.chains["desktop-orchestrator"]
                .entries
                .iter()
                .map(|e| e.instance_id.clone())
                .collect::<Vec<_>>()
        };
        // The old account's sign-in, finishing late, is not recorded for the new one.
        hub.note_signed_in(&stale, true);
        assert!(!ProviderHub::known_signed_in(&hub.lock(), &fresh));
        // Even once the new one is signed in, an offer for the old credentials does nothing.
        hub.note_signed_in(&fresh, true);
        hub.offer_account("claude", stale.credential_generation, &stale.instance_nonce);
        assert_eq!(chat(&hub), ["first"]);
        // The new account's own check lets it join (its offer follows the refresh's event).
        release.send(()).unwrap();
        wait_for_refresh(&refreshed, "claude");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while chat(&hub) != ["first", "claude"] {
            assert!(std::time::Instant::now() < deadline, "{:?}", chat(&hub));
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        hub.offer_account("claude", fresh.credential_generation, &fresh.instance_nonce);
        assert_eq!(chat(&hub), ["first", "claude"]);
    }

    /// Removing an account waits for the model refresh still running in its folder. The agent
    /// listing models works there: on Windows its open files can't be deleted, and elsewhere
    /// it could write the folder back after the removal, where nothing would ever delete it.
    #[test]
    fn removal_waits_for_the_model_refresh_running_in_the_account_folder() {
        let dir = tempfile::tempdir().unwrap();
        let factory = crate::drivers::ScriptedFactory::new();
        let (hub, _refreshed) = hub_reporting_refreshes(dir.path(), factory.clone());
        let folder = hub.account_dir("claude").unwrap();
        let (out_tx, out) = std::sync::mpsc::channel::<()>();
        let (removed_tx, removed) = std::sync::mpsc::channel::<()>();
        let (done_tx, done) = std::sync::mpsc::channel::<()>();
        let home = folder.join("home");
        factory.account("claude").during_next_discovery(move || {
            // Like an agent's own session file, open for the whole call.
            let open = std::fs::File::create(home.join("session.log")).unwrap();
            out_tx.send(()).unwrap();
            // A removal that doesn't wait for this call is over by now; one that waits is not.
            let _ = removed.recv_timeout(std::time::Duration::from_secs(2));
            std::fs::create_dir_all(&home).unwrap();
            std::fs::write(home.join("models.json"), "[]").unwrap();
            drop(open);
            done_tx.send(()).unwrap();
        });
        add(&hub, "claude");
        out.recv_timeout(std::time::Duration::from_secs(30))
            .unwrap();
        let remover = {
            let hub = hub.clone();
            std::thread::spawn(move || {
                let view = hub.remove("claude", None);
                let _ = removed_tx.send(());
                view
            })
        };
        let view = remover.join().unwrap().unwrap();
        done.recv_timeout(std::time::Duration::from_secs(30))
            .unwrap();
        assert_eq!(view["pending_cleanup"], false);
        assert!(!folder.exists());
        assert!(hub.lock().state.pending_purges.is_empty());
    }

    /// Work started for a removed account (here: a sign-in check that finishes late) never
    /// lands on a new account that reuses its name.
    #[test]
    fn late_work_of_a_removed_account_cannot_touch_the_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        add(&hub, "claude");
        let stale = hub.lock().state.registry.live("claude").unwrap().clone();
        hub.remove("claude", None).unwrap();
        add(&hub, "claude");
        hub.record_identity(&stale, &signed_in("old@example.invalid"));
        let fresh = hub.lock().state.registry.live("claude").unwrap().clone();
        assert_ne!(fresh.instance_nonce, stale.instance_nonce);
        assert!(fresh.credential_generation > stale.credential_generation);
        assert_eq!(fresh.auth_identity, None);
        assert_eq!(fresh.account_key, None);
        // The new account's own check is accepted.
        hub.record_identity(&fresh, &signed_in("new@example.invalid"));
        assert!(hub
            .lock()
            .state
            .registry
            .live("claude")
            .unwrap()
            .account_key
            .is_some());
    }

    /// `claude` and `claude-acp` are the same provider's sign-in: one history key per login.
    /// Codex is another provider: the same email is another account.
    #[test]
    fn the_history_key_follows_the_provider_not_the_adapter() {
        // A fresh random salt each run (no fixed value ever flows into a salt).
        let salt: Vec<u8> = [uuid::Uuid::new_v4(), uuid::Uuid::new_v4()]
            .iter()
            .flat_map(|u| *u.as_bytes())
            .collect();
        let login = crate::setup::identity_key(Some("me@example.invalid"), None).unwrap();
        let key = |driver: &str| {
            login.account_key(
                &salt,
                &crate::ids::DriverKind::parse(driver).unwrap().system_tool(),
            )
        };
        assert_eq!(key("claude"), key("acpRegistry:claude-acp"));
        assert_ne!(key("claude"), key("codex"));
        assert_eq!(key("codex"), key("acpRegistry:codex-acp"));
        // Unambiguous fields: moving bytes between the provider and the login changes the key.
        assert_ne!(
            crate::setup::account_key(&salt, "ab", "c"),
            crate::setup::account_key(&salt, "a", "bc")
        );
    }

    fn snapshot(hub: &ProviderHub, id: &str) -> ProviderInstance {
        hub.lock().state.registry.live(id).unwrap().clone()
    }

    /// Remove `claude` and add it again from inside the next driver call of the kind `during`
    /// arms, while that call is still out. The returned flag says whether it ran.
    fn replace_during_next(
        factory: &crate::drivers::ScriptedFactory,
        hub: &Arc<ProviderHub>,
        during: fn(&crate::drivers::scripted::ScriptedAccount, Box<dyn FnOnce() + Send>),
    ) -> Arc<std::sync::atomic::AtomicBool> {
        let weak = Arc::downgrade(hub);
        let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = ran.clone();
        during(
            &factory.account("claude"),
            Box::new(move || {
                let hub = weak.upgrade().unwrap();
                hub.remove("claude", None).unwrap();
                add(&hub, "claude");
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
            }),
        );
        ran
    }

    /// A pinned turn (no route) is fenced too, and nothing of it can settle on a new account.
    #[test]
    fn pinned_turns_of_a_removed_account_are_fenced() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        add(&hub, "claude");
        let old = snapshot(&hub, "claude");
        let fence = {
            let now = hub.now();
            let mut inner = hub.lock();
            assert!(!inner.state.routes.contains_key("pinned-wf"));
            inner
                .attempts
                .begin("pinned-wf", "claude", "m", now)
                .unwrap()
        };
        hub.remove("claude", None).unwrap();
        assert!(!hub.lock().attempts.validate(&fence));
        add(&hub, "claude");
        assert!(!hub.lock().state.same_account(
            "claude",
            old.credential_generation,
            &old.instance_nonce
        ));
        let new = snapshot(&hub, "claude");
        assert!(hub.lock().state.same_account(
            "claude",
            new.credential_generation,
            &new.instance_nonce
        ));
    }

    #[test]
    fn model_view_scrubs_saved_discovery_errors() {
        let dir = tempfile::tempdir().unwrap();
        let factory = crate::drivers::ScriptedFactory::new();
        let (hub, refreshed) = hub_reporting_refreshes(dir.path(), factory);
        add(&hub, "claude");
        wait_for_refresh(&refreshed, "claude");
        for (detail, hidden) in [
            (
                "catalog unavailable (file:/private/credentials)",
                "/private/credentials",
            ),
            ("denied: token=test-canary", "test-canary"),
        ] {
            hub.lock()
                .state
                .registry
                .live_mut("claude")
                .unwrap()
                .discovery_error = Some(detail.into());
            let view = hub.models_view_for(Some("shop"), Some("claude"), None, false);
            let error = view["accounts"][0]["discoveryError"].as_str().unwrap();
            assert!(
                !error.contains(hidden),
                "saved diagnostic exposed sensitive text"
            );
        }
    }

    #[test]
    fn a_failed_refresh_never_marks_a_new_account() {
        let dir = tempfile::tempdir().unwrap();
        let factory = crate::drivers::ScriptedFactory::new();
        // Each new account's own refresh succeeds; only the stale failure must not mark it.
        factory.account("claude").set_models(Ok(vec!["m".into()]));
        let (hub, refreshed) = hub_reporting_refreshes(dir.path(), factory);
        add(&hub, "claude");
        wait_for_refresh(&refreshed, "claude");
        let old = snapshot(&hub, "claude");
        hub.remove("claude", None).unwrap();
        add(&hub, "claude");
        wait_for_refresh(&refreshed, "claude");
        hub.note_discovery_failure("claude", old.credential_generation, &old.instance_nonce);
        assert_eq!(snapshot(&hub, "claude").discovery_error, None);
        let new = snapshot(&hub, "claude");
        hub.note_discovery_failure("claude", new.credential_generation, &new.instance_nonce);
        assert!(snapshot(&hub, "claude").discovery_error.is_some());
    }

    /// A removed account's sign-ins are forgotten: never shown for a new account under its
    /// name, and a late one is never applied (or followed by a sign-in check).
    #[test]
    fn sign_ins_of_a_removed_account_are_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        add(&hub, "claude");
        let old = snapshot(&hub, "claude");
        let (view, _, fresh) =
            hub.logins
                .begin("claude", crate::setup::LoginMethod::OfficialCli, hub.now());
        assert!(fresh);
        hub.remove("claude", None).unwrap();
        add(&hub, "claude");
        assert!(hub.logins.get(&view.login_id).is_none());
        assert!(hub.logins.latest_for("claude").is_none());
        let outcome = crate::setup::LoginOutcome {
            verified: true,
            detail: "signed in".into(),
            models: Vec::new(),
        };
        assert!(!hub.finish_login(
            &view.login_id,
            old.credential_generation,
            &old.instance_nonce,
            None,
            Ok(outcome),
        ));
    }

    #[test]
    fn a_credit_used_by_a_removed_account_never_lands_on_the_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let factory = crate::drivers::ScriptedFactory::new();
        let (hub, refreshed) = hub_reporting_refreshes(dir.path(), factory.clone());
        add(&hub, "claude");
        wait_for_refresh(&refreshed, "claude");
        factory.account("claude").set_credits(&["c1"]);
        {
            let inst = snapshot(&hub, "claude");
            let mut inner = hub.lock();
            inner.state.usage_mut(&inst).reset_credits = vec![crate::usage::ResetCredit {
                id: "c1".into(),
                label: "reset".into(),
                window_id: None,
                expires_at_ms: None,
            }];
        }
        let replaced = replace_during_next(&factory, &hub, |a, f| a.during_next_redeem(f));
        let result = hub.redeem(
            serde_json::from_value(json!({
                "command_id": "7d3f6f0e-4a8b-4d2c-9e1f-0a1b2c3d4e5f",
                "instance_id": "claude", "credit_id": "c1"
            }))
            .unwrap(),
        );
        assert!(result.is_err(), "{result:?}");
        assert!(replaced.load(std::sync::atomic::Ordering::SeqCst));
        let inner = hub.lock();
        assert!(inner.state.credits.by_command.is_empty());
        assert!(inner
            .state
            .usage
            .get("claude")
            .is_none_or(|u| u.reset_credits.is_empty()));
    }

    #[test]
    fn try_again_of_a_removed_account_never_touches_the_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let factory = crate::drivers::ScriptedFactory::new();
        let (hub, refreshed) = hub_reporting_refreshes(dir.path(), factory.clone());
        add(&hub, "claude");
        wait_for_refresh(&refreshed, "claude");
        // The quiet usage read turns out unsupported, so the check falls through to the step
        // that stamps the account.
        factory
            .account("claude")
            .set_probe(Err(ProviderError::unsupported("no usage read")));
        let replaced = replace_during_next(&factory, &hub, |a, f| a.during_next_probe(f));
        // Either the read's own check or the re-check before stamping stops it; the new
        // account is never stamped and never reported as back.
        let tried = hub.limit_try_again("claude");
        assert!(
            tried.as_ref().map_or(true, |v| v["status"] != "back"),
            "{tried:?}"
        );
        assert!(replaced.load(std::sync::atomic::Ordering::SeqCst));
        let inner = hub.lock();
        assert!(inner
            .state
            .usage
            .get("claude")
            .is_none_or(|u| u.last_manual_try_ms.is_none() && u.hard_block.is_none()));
    }
}

#[cfg(all(test, unix))]
mod own_sign_in_tests {
    use super::*;
    use crate::drivers::antigravity_layout::{
        SIGN_IN_UNCONFIRMED_CODE, TAMMA_APP_DATA_DIR, TOKEN_FILE_NAME,
    };
    use std::os::unix::fs::PermissionsExt;

    /// A separate Antigravity account on agy 1.5.22 whose own sign-in file is in place, but
    /// whose last launch could not confirm it, or whose sign-in was refused. Opening Settings
    /// never lifts either: the account keeps asking to sign in again and stays out of turns.
    #[test]
    fn detection_never_lifts_a_sign_in_stop() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let agy = home.join("agy");
        tamma_core::spawn_retry::write_executable(
            &agy,
            "#!/bin/sh\n[ \"$1\" = --version ] && { echo 1.5.22; exit 0; }\nexit 1\n",
        )
        .unwrap();
        let mut config = HubConfig::new(home.join(".tamma/providers"));
        config.ambient = AmbientEnv::Fixed(vec![("HOME".into(), home.display().to_string())]);
        let hub = Arc::new(
            ProviderHub::open(
                config,
                Arc::new(|_| {}),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            )
            .unwrap(),
        );
        hub.register(
            serde_json::from_value(json!({
                "instance_id": "agy-work", "driver": "antigravity",
                "account_home": {"custom": "~/.gemini-work"}, "config": {"binary": agy}
            }))
            .unwrap(),
        )
        .unwrap();
        let folder = home.join(".gemini-work").join(TAMMA_APP_DATA_DIR);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(TOKEN_FILE_NAME), "not looked at").unwrap();
        std::fs::set_permissions(
            folder.join(TOKEN_FILE_NAME),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        let detect = || {
            hub.detect(serde_json::from_value(json!({"instance_id": "agy-work"})).unwrap())
                .unwrap()
        };
        let cannot_run = || {
            let inner = hub.lock();
            let inst = inner.state.registry.live("agy-work").unwrap().clone();
            inner
                .state
                .usage
                .get(&inst.instance_id.fold_key())
                .and_then(|u| u.cannot_run.clone())
        };
        let state = || hub.lock().state.registry.live("agy-work").unwrap().state;
        assert_eq!(detect()["auth_state"], "authenticated");

        // 1. Stopped before its prompt: the file is there, but it must sign in again.
        {
            let mut inner = hub.lock();
            let inst = inner.state.registry.live("agy-work").unwrap().clone();
            inner.state.usage_mut(&inst).cannot_run = Some(SIGN_IN_UNCONFIRMED_CODE.to_owned());
        }
        for _ in 0..2 {
            let status = detect();
            assert_eq!(status["auth_state"], "required");
            assert_eq!(status["auth_reason"], SIGN_IN_UNCONFIRMED_CODE);
            assert_eq!(status["login_flow"], "code");
            let setup = hub.setup_check("agy-work").unwrap();
            assert_eq!(setup["auth"]["state"], "required");
            assert_eq!(setup["auth"]["code"], SIGN_IN_UNCONFIRMED_CODE);
            assert_eq!(cannot_run().as_deref(), Some(SIGN_IN_UNCONFIRMED_CODE));
        }

        // 2. Its sign-in was refused (the agent answered "sign in"): it stays that way.
        {
            let mut inner = hub.lock();
            let inst = inner.state.registry.live("agy-work").unwrap().clone();
            inner.state.usage_mut(&inst).cannot_run = None;
            inner.state.registry.live_mut("agy-work").unwrap().state = InstanceState::AuthRequired;
        }
        for _ in 0..2 {
            let status = detect();
            assert_eq!(status["auth_state"], "required");
            assert_eq!(status["auth_reason"], SIGN_IN_UNCONFIRMED_CODE);
            assert_eq!(state(), InstanceState::AuthRequired);
        }
    }

    /// Finding Claude Code installed does not lift a refusal of a turn on it; another
    /// installed version does.
    #[cfg(unix)]
    #[test]
    fn detection_lifts_no_refusal_of_the_same_claude_code() {
        let temp = tempfile::tempdir().unwrap();
        let claude = temp.path().join("claude");
        let install = |version: &str| {
            let script = format!("#!/bin/sh\necho '{version}'\n");
            tamma_core::spawn_retry::write_executable(&claude, script).unwrap();
        };
        install("2.1.300 (Claude Code)");
        let mut config = HubConfig::new(temp.path().join("state"));
        config.ambient =
            AmbientEnv::Fixed(vec![("HOME".into(), temp.path().display().to_string())]);
        let hub = Arc::new(
            ProviderHub::open(
                config,
                Arc::new(|_| {}),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            )
            .unwrap(),
        );
        hub.register(
            serde_json::from_value(json!({
                "instance_id": "work", "driver": "claude", "config": {"binary": claude}
            }))
            .unwrap(),
        )
        .unwrap();
        {
            let mut inner = hub.lock();
            let inst = inner.state.registry.live("work").unwrap().clone();
            let refusal = ProviderError::refused(crate::driver::ReasonCode::ClaudeCodeManaged, "x");
            hub.set_aside(&mut inner, &inst, &refusal, 1);
        }
        let set_aside = || {
            hub.detect(serde_json::from_value(json!({"instance_id": "work"})).unwrap())
                .unwrap();
            hub.lock().state.usage["work"].cannot_run.is_some()
        };
        assert!(set_aside());
        assert!(set_aside());
        install("2.1.301 (Claude Code), newer");
        assert!(!set_aside());
    }

    /// Instructions or skills that lead to sign-ins are left out, and the setup check says so.
    #[test]
    fn the_setup_check_says_what_isnt_shared() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::create_dir_all(home.join(".gemini/config")).unwrap();
        std::os::unix::fs::symlink(home.join(".ssh"), home.join(".gemini/config/skills")).unwrap();
        // The program set when adding the account must be one Tamma can start.
        std::fs::write(home.join("agy"), b"").unwrap();
        std::fs::set_permissions(
            home.join("agy"),
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        let mut config = HubConfig::new(home.join(".tamma/providers"));
        config.ambient = AmbientEnv::Fixed(vec![("HOME".into(), home.display().to_string())]);
        let hub = Arc::new(
            ProviderHub::open(
                config,
                Arc::new(|_| {}),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            )
            .unwrap(),
        );
        hub.register(
            serde_json::from_value(json!({
                "instance_id": "agy-work", "driver": "antigravity", "account_home": "isolated",
                "config": {"binary": home.join("agy"), "user_home": home}
            }))
            .unwrap(),
        )
        .unwrap();
        let setup = hub.setup_check("agy-work").unwrap();
        let steps = setup["steps"].as_array().unwrap();
        let step = steps.iter().find(|s| s["id"] == "shared_files").unwrap();
        assert_eq!(step["done"], false);
        assert_eq!(
            step["detail"],
            "~/.gemini/config/skills isn't shared: it leads into, or holds, a folder with \
             sign-ins or keys"
        );
    }

    /// Every agy run from Settings has automatic updates off: the status check, the version,
    /// the hint and the sign-in terminal. Only **Update agy** runs `agy update`.
    #[test]
    fn every_agy_run_has_automatic_updates_off() {
        use crate::drivers::antigravity_layout::DISABLE_AUTO_UPDATE_ENV;
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let agy = home.join("agy");
        let runs = home.join("runs.log");
        tamma_core::spawn_retry::write_executable(
            &agy,
            format!(
                "#!/bin/sh\necho \"${{{DISABLE_AUTO_UPDATE_ENV}:-unset}} $*\" >> '{}'\n\
                 [ \"$1\" = --version ] && {{ echo 1.5.21; exit 0; }}\n\
                 [ \"$1\" = models ] && {{ printf 'gemini-test\\tTest\\n'; exit 0; }}\nexit 0\n",
                runs.display()
            ),
        )
        .unwrap();
        let mut config = HubConfig::new(home.join(".tamma/providers"));
        config.ambient = AmbientEnv::Fixed(vec![("HOME".into(), home.display().to_string())]);
        let hub = Arc::new(
            ProviderHub::open(
                config,
                Arc::new(|_| {}),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            )
            .unwrap(),
        );
        hub.register(
            serde_json::from_value(json!({
                "instance_id": "agy-normal", "driver": "antigravity", "account_home": "system",
                "config": {"binary": agy}
            }))
            .unwrap(),
        )
        .unwrap();
        hub.detect(serde_json::from_value(json!({"instance_id": "agy-normal"})).unwrap())
            .unwrap();
        hub.agy_version("agy-normal").unwrap();
        // The setup check asks agy too (`--version` and `models`).
        let _ = std::fs::remove_file(&runs);
        hub.setup_check("agy-normal").unwrap();
        let ran = std::fs::read_to_string(&runs).unwrap_or_default();
        assert!(ran.lines().any(|l| l == "true --version"), "{ran}");
        assert!(ran.lines().any(|l| l == "true models"), "{ran}");
        assert!(ran.lines().all(|l| l.starts_with("true ")), "{ran}");
        let terminal = hub.prepare_login_terminal("agy-normal").unwrap().unwrap();
        assert!(terminal
            .env
            .iter()
            .any(|(k, v)| k == DISABLE_AUTO_UPDATE_ENV && v == "true"));
        let ran = std::fs::read_to_string(&runs).unwrap();
        assert!(!ran.is_empty(), "{ran}");
        assert!(ran.lines().all(|l| l.starts_with("true ")), "{ran}");

        // The update itself runs as agy would on its own.
        hub.agy_update("agy-normal").unwrap();
        assert!(std::fs::read_to_string(&runs)
            .unwrap()
            .lines()
            .any(|l| l == "unset update"));
    }

    #[test]
    fn exclusion_label_matches_serialized_reason_for_all_default_variants() {
        let cases = [
            Exclusion::UnknownInstance,
            Exclusion::Removed,
            Exclusion::Disabled,
            Exclusion::SignOutPending,
            Exclusion::AuthRequired,
            Exclusion::UnknownDriver,
            Exclusion::ModelNotServed,
            Exclusion::CannotRun {
                code: "missing".into(),
            },
        ];
        for exclusion in &cases {
            let expected = serde_json::to_value(exclusion)
                .unwrap()
                .get("reason")
                .and_then(Value::as_str)
                .unwrap()
                .to_owned();
            assert_eq!(exclusion_label(exclusion), expected);
        }
    }

    #[test]
    fn pin_fallback_note_formats_dropped_options_for_all_counts() {
        let dir = tempfile::tempdir().unwrap();
        let hub = ProviderHub::open(
            HubConfig::new(dir.path().to_path_buf()),
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap();
        let inner = hub.lock();
        let make = |dropped: Value| {
            pin_fallback_note(
                &inner,
                &json!({
                    "instance_id": "a",
                    "reason": "quota_exhausted",
                    "dropped_options": dropped,
                }),
                "b",
                "m1",
            )
        };
        assert_eq!(
            make(json!([])),
            "Your chosen account a is out of quota; switched to b m1 instead."
        );
        assert_eq!(
            make(json!(["Fast mode"])),
            "Your chosen account a is out of quota; switched to b m1 instead; Fast mode isn't available there."
        );
        assert_eq!(
            make(json!(["Fast mode", "Reasoning effort"])),
            "Your chosen account a is out of quota; switched to b m1 instead; Fast mode and Reasoning effort aren't available there."
        );
        assert_eq!(
            make(json!(["Fast mode", "Reasoning effort", "Extra"])),
            "Your chosen account a is out of quota; switched to b m1 instead; Fast mode, Reasoning effort and Extra aren't available there."
        );
    }
}

#[cfg(test)]
mod routing_view_tests;

#[cfg(test)]
mod r14_findings {
    use super::*;

    fn decision(
        position: usize,
        exclusions: Vec<Exclusion>,
        next: Option<i64>,
    ) -> CandidateDecision {
        CandidateDecision {
            position,
            instance_id: format!("acct-{position}"),
            model: String::new(),
            tier: None,
            eligible: exclusions.is_empty(),
            exclusions,
            next_eligible_at_ms: next,
            recovery_trial: false,
        }
    }

    fn out_no_reset() -> Exclusion {
        Exclusion::QuotaExhausted {
            window: None,
            resets_at_ms: None,
        }
    }

    fn small() -> Exclusion {
        Exclusion::ContextTooSmall {
            needed_tokens: 50_000,
            window_tokens: 16_000,
        }
    }

    // r19 U3: the sizes travel with the reason. Across several too-small candidates the words
    // give the most any needed and the largest window, wherever in the ranking they are.
    #[test]
    fn r19_too_small_words_give_the_most_needed_and_the_largest_window() {
        let sized = |needed_tokens, window_tokens| Exclusion::ContextTooSmall {
            needed_tokens,
            window_tokens,
        };
        let decisions = vec![
            decision(0, vec![sized(40_000, 16_000)], None),
            decision(1, vec![sized(60_000, 32_000)], None),
            decision(2, vec![sized(50_000, 8_000)], None),
        ];
        let s = suspension("all_candidates_unavailable", "c", &decisions, None, 0);
        assert_eq!(s.reason, CONTEXT_TOO_SMALL);
        assert!(
            s.detail.starts_with("The prompt needs about 60000 tokens")
                && s.detail.contains("in chain `c` holds 32000:"),
            "{}",
            s.detail
        );
    }

    // r14: `waited_on` is "any candidate has a QuotaExhausted exclusion", but the engine only
    // waits on an account whose exclusions are ALL limits (`waiting_on`). A candidate that is
    // out of quota AND too small for the prompt is never waited on, and waiting would not
    // make it fit. With every other candidate too small too, nothing is waited on and the
    // suspension is `all_candidates_unavailable` with an empty `waiting_on`: it never
    // resumes, and it says "redeem a credit" about a prompt no model can hold.
    #[test]
    fn r14_out_of_quota_and_too_small_is_still_context_too_small() {
        let decisions = vec![
            decision(0, vec![out_no_reset(), small()], None),
            decision(1, vec![small()], None),
        ];
        let s = suspension("all_candidates_unavailable", "c", &decisions, None, 0);
        assert!(
            s.reason == CONTEXT_TOO_SMALL || !s.waiting_on.is_empty(),
            "reason {:?}, waiting_on {:?}: the step waits on nobody and is not called too small",
            s.reason,
            s.waiting_on
        );
    }

    // r14: the same, with a candidate that is out of quota and also denied the role.
    #[test]
    fn r14_out_of_quota_and_role_denied_is_not_a_wait() {
        let decisions = vec![
            decision(
                0,
                vec![out_no_reset(), Exclusion::RoleDenied { role: "dev".into() }],
                None,
            ),
            decision(1, vec![small()], None),
        ];
        let s = suspension("all_candidates_unavailable", "c", &decisions, None, 0);
        assert!(
            s.reason == CONTEXT_TOO_SMALL || !s.waiting_on.is_empty(),
            "reason {:?}, waiting_on {:?}",
            s.reason,
            s.waiting_on
        );
    }

    // r14: the author's claim, in one ranking: out of quota with no reset (fits), too small,
    // and a tripped circuit. A circuit's end time makes `next` Some, so the reason stays
    // all_candidates_unavailable and both limited accounts are waited on.
    #[test]
    fn r14_quota_too_small_and_circuit_open_in_one_ranking() {
        let decisions = vec![
            decision(0, vec![out_no_reset()], None),
            decision(1, vec![small()], None),
            decision(
                2,
                vec![Exclusion::CircuitOpen { until_ms: 5_000 }],
                Some(5_000),
            ),
        ];
        let s = suspension("all_candidates_unavailable", "c", &decisions, None, 0);
        assert_eq!(s.reason, "all_candidates_unavailable");
        assert_eq!(
            s.waiting_on,
            vec!["acct-0".to_string(), "acct-2".to_string()]
        );
        assert_eq!(s.next_eligible_at_ms, Some(5_000));
    }
}

#[cfg(test)]
mod r15_findings {
    use super::*;

    fn decision(
        position: usize,
        exclusions: Vec<Exclusion>,
        next: Option<i64>,
    ) -> CandidateDecision {
        CandidateDecision {
            position,
            instance_id: format!("acct-{position}"),
            model: String::new(),
            tier: None,
            eligible: exclusions.is_empty(),
            exclusions,
            next_eligible_at_ms: next,
            recovery_trial: false,
        }
    }

    fn out(resets_at_ms: Option<i64>) -> Exclusion {
        Exclusion::QuotaExhausted {
            window: None,
            resets_at_ms,
        }
    }

    fn small() -> Exclusion {
        Exclusion::ContextTooSmall {
            needed_tokens: 50_000,
            window_tokens: 16_000,
        }
    }

    fn waits_on_nobody_and_is_not_too_small(s: &Suspension) -> bool {
        s.reason != CONTEXT_TOO_SMALL && s.waiting_on.is_empty()
    }

    // r15: `too_small` keeps a candidate only when ALL its exclusions are ContextTooSmall (the
    // `try_fold` returns None on any other one), so a ranking whose every candidate is out of
    // quota AND too small (one account, the commonest chain) has an empty `too_small`, no
    // waited-on candidate, and stays `all_candidates_unavailable` with `waiting_on` empty:
    // the r14 hang, one candidate over.
    #[test]
    fn r15_every_candidate_out_of_quota_and_too_small_is_context_too_small() {
        for decisions in [
            vec![decision(0, vec![out(None), small()], None)],
            vec![
                decision(0, vec![out(None), small()], None),
                decision(1, vec![out(None), small()], None),
            ],
        ] {
            let s = suspension("all_candidates_unavailable", "c", &decisions, None, 0);
            assert!(
                !waits_on_nobody_and_is_not_too_small(&s),
                "{} candidates: reason {:?}, waiting_on {:?}: nobody is waited on and the step \
                 is not called too small",
                decisions.len(),
                s.reason,
                s.waiting_on
            );
        }
    }

    // A candidate the prompt fits that comes back at a known time (its model set aside until
    // then) is the retry, not a reason to call the prompt too big.
    #[test]
    fn a_fitting_model_back_later_is_the_retry_not_too_small() {
        let decisions = vec![
            decision(
                0,
                vec![Exclusion::ModelUnavailable { until_ms: 7_000 }],
                Some(7_000),
            ),
            decision(1, vec![small()], None),
        ];
        let s = suspension("all_candidates_unavailable", "c", &decisions, None, 0);
        assert_eq!(s.reason, "all_candidates_unavailable");
        assert_eq!(s.next_eligible_at_ms, Some(7_000));
    }

    // r15: the same with a reset time known. `next` is the min over ALL candidates, including
    // one that is out of quota and too small, so a reset time on a candidate nobody waits on
    // keeps `next` Some, the reason stays all_candidates_unavailable, `waiting_on` is empty and
    // the detail promises "Next eligible retry" for an account the prompt will not fit.
    #[test]
    fn r15_a_reset_time_on_a_too_small_account_is_no_wait() {
        let decisions = vec![
            decision(0, vec![out(Some(5_000)), small()], Some(5_000)),
            decision(1, vec![small()], None),
        ];
        let s = suspension("all_candidates_unavailable", "c", &decisions, None, 0);
        assert!(
            !waits_on_nobody_and_is_not_too_small(&s),
            "reason {:?}, waiting_on {:?}, next {:?}",
            s.reason,
            s.waiting_on,
            s.next_eligible_at_ms
        );
    }
}

#[cfg(test)]
mod r16_findings {
    use super::*;

    fn decision(
        position: usize,
        exclusions: Vec<Exclusion>,
        next: Option<i64>,
    ) -> CandidateDecision {
        CandidateDecision {
            position,
            instance_id: format!("acct-{position}"),
            model: String::new(),
            tier: None,
            eligible: exclusions.is_empty(),
            exclusions,
            next_eligible_at_ms: next,
            recovery_trial: false,
        }
    }

    fn small() -> Exclusion {
        Exclusion::ContextTooSmall {
            needed_tokens: 50_000,
            window_tokens: 16_000,
        }
    }

    // r16: `next` is the min reset time over every candidate the prompt fits, whether or not
    // it can ever run. An account that is out of quota with a known reset AND denied the role
    // fits the prompt, has a reset time, and is never waited on (`waits_on_reset` needs only
    // limits). `r14_out_of_quota_and_role_denied_is_not_a_wait` pins the no-reset-time case
    // to `context_too_small`; add a reset time to the same denied account and the reason
    // flips to `all_candidates_unavailable`, `waiting_on` is empty (the run fails on it, it
    // is not a limits wait) and the detail promises "Next eligible retry" for an account that
    // is denied the role and a prompt the other account cannot hold.
    #[test]
    fn r16_a_role_denied_account_with_a_reset_time_is_no_retry() {
        let denied = Exclusion::RoleDenied { role: "dev".into() };
        let decisions = vec![
            decision(
                0,
                vec![
                    Exclusion::QuotaExhausted {
                        window: None,
                        resets_at_ms: Some(5_000),
                    },
                    denied,
                ],
                Some(5_000),
            ),
            decision(1, vec![small()], None),
        ];
        let s = suspension("all_candidates_unavailable", "c", &decisions, None, 0);
        assert!(
            s.reason == CONTEXT_TOO_SMALL || !s.waiting_on.is_empty(),
            "reason {:?}, waiting_on {:?}, next {:?}: nobody is waited on and the step is not \
             called too small; detail: {}",
            s.reason,
            s.waiting_on,
            s.next_eligible_at_ms,
            s.detail
        );
    }

    // A tripped circuit with its usage over the threshold passes on its own: its end time is
    // the retry, and the prompt is not too big.
    #[test]
    fn a_tripped_account_over_its_threshold_is_the_retry() {
        let decisions = vec![
            decision(
                0,
                vec![
                    Exclusion::CircuitOpen { until_ms: 5_000 },
                    Exclusion::OverThreshold {
                        used_pct: 95.0,
                        threshold_pct: 90.0,
                    },
                ],
                Some(5_000),
            ),
            decision(1, vec![small()], None),
        ];
        let s = suspension("all_candidates_unavailable", "c", &decisions, None, 0);
        assert_eq!(s.reason, "all_candidates_unavailable");
        assert_eq!(s.next_eligible_at_ms, Some(5_000));
    }

    // A prompt too big for every model that could run it promises no retry: neither a denied
    // account's reset time nor a too-small account's is one.
    #[test]
    fn a_too_small_turn_promises_no_retry() {
        let out = |at| Exclusion::QuotaExhausted {
            window: None,
            resets_at_ms: Some(at),
        };
        for decisions in [
            vec![
                decision(
                    0,
                    vec![out(5_000), Exclusion::RoleDenied { role: "dev".into() }],
                    Some(5_000),
                ),
                decision(1, vec![small()], None),
            ],
            vec![decision(0, vec![out(6_000), small()], Some(6_000))],
        ] {
            let s = suspension("all_candidates_unavailable", "c", &decisions, None, 0);
            assert_eq!(s.reason, CONTEXT_TOO_SMALL, "{}", s.detail);
            assert_eq!(s.next_eligible_at_ms, None, "{}", s.detail);
            assert!(!s.detail.contains("Next eligible retry"), "{}", s.detail);
        }
    }

    // r16: a candidate the prompt fits that needs a person (sign in, a budget raise) is no
    // "prompt too big for every model": the turn becomes `context_too_small`, a fatal stop
    // that says "the largest available model holds 16000 tokens: shorten the prompt" while a
    // model that holds the prompt is one sign-in or budget raise away, and drops the
    // "re-authenticate an account / raise the budget" action the other reason carries.
    #[test]
    fn r16_a_fitting_account_that_needs_a_person_is_not_too_small() {
        for needs_person in [
            Exclusion::AuthRequired,
            Exclusion::BudgetDenied {
                detail: "over the daily budget".into(),
            },
        ] {
            let decisions = vec![
                decision(0, vec![needs_person.clone()], None),
                decision(1, vec![small()], None),
            ];
            let s = suspension("all_candidates_unavailable", "c", &decisions, None, 0);
            assert_ne!(
                s.reason, CONTEXT_TOO_SMALL,
                "{needs_person:?}: a model that fits is one fix away; detail: {}",
                s.detail
            );
        }
    }
}

#[cfg(test)]
mod r17_findings {
    use super::*;

    fn decision(position: usize, exclusions: Vec<Exclusion>) -> CandidateDecision {
        CandidateDecision {
            position,
            instance_id: format!("acct-{position}"),
            model: String::new(),
            tier: None,
            eligible: exclusions.is_empty(),
            exclusions,
            next_eligible_at_ms: None,
            recovery_trial: false,
        }
    }

    fn small() -> Exclusion {
        Exclusion::ContextTooSmall {
            needed_tokens: 50_000,
            window_tokens: 16_000,
        }
    }

    // Every exclusion kind and its group; `recovery` has no catch-all arm, so a new kind must
    // be placed (and added here) before it compiles.
    #[test]
    fn every_exclusion_kind_is_in_one_recovery_group() {
        use Recovery::{Never, OnItsOwn, Person};
        let table = [
            (
                Exclusion::QuotaExhausted {
                    window: None,
                    resets_at_ms: None,
                },
                OnItsOwn,
            ),
            (
                Exclusion::OverThreshold {
                    used_pct: 95.0,
                    threshold_pct: 90.0,
                },
                OnItsOwn,
            ),
            (Exclusion::CircuitOpen { until_ms: 1 }, OnItsOwn),
            (Exclusion::ModelUnavailable { until_ms: 1 }, OnItsOwn),
            (Exclusion::AuthRequired, Person),
            (Exclusion::BudgetDenied { detail: "d".into() }, Person),
            (Exclusion::Disabled, Person),
            (
                Exclusion::CannotRun {
                    code: "cli_missing".into(),
                },
                Person,
            ),
            (Exclusion::UnknownInstance, Never),
            (Exclusion::Removed, Never),
            (Exclusion::SignOutPending, Never),
            (Exclusion::UnknownDriver, Never),
            (Exclusion::RoleDenied { role: "dev".into() }, Never),
            (Exclusion::ModelNotServed, Never),
            (
                Exclusion::TierIncompatible {
                    required: None,
                    actual: None,
                },
                Never,
            ),
            (
                Exclusion::ActiveSubscriptionHasQuota { vendor: "v".into() },
                Never,
            ),
            (Exclusion::RestrictionsUnenforced, Never),
            (
                Exclusion::ContextTooSmall {
                    needed_tokens: 2,
                    window_tokens: 1,
                },
                Never,
            ),
        ];
        for (x, group) in table {
            assert_eq!(recovery(&x), group, "{x:?}");
        }
    }

    // r17: the fix names AuthRequired and BudgetDenied as what "a person clears", but a
    // candidate the prompt fits that the person has switched off (Disabled), or whose tool is
    // not installed (CannotRun), is cleared by a person the same way: enable it, install the
    // CLI. Beside a too-small account the turn is still called `context_too_small` ("the
    // largest available model holds 16000 tokens: shorten the prompt") and the action line
    // (add or re-authenticate an account, ...) is dropped.
    #[test]
    fn r17_a_fitting_account_a_person_can_switch_on_or_install_is_not_too_small() {
        for fix in [
            Exclusion::Disabled,
            Exclusion::CannotRun {
                code: "cli_missing".into(),
            },
        ] {
            let decisions = vec![decision(0, vec![fix.clone()]), decision(1, vec![small()])];
            let s = suspension("all_candidates_unavailable", "c", &decisions, None, 0);
            assert_ne!(
                s.reason, CONTEXT_TOO_SMALL,
                "{fix:?}: a model that fits is one step away; detail: {}",
                s.detail
            );
        }
    }

    #[test]
    fn default_role_turn_options_sets_low_for_non_coding_and_medium_for_coding_when_supported() {
        let codex_opts = model_options(&DriverKind::Codex, &json!({}), "gpt-6.2-astra");
        for role in [
            "orchestrator",
            "orc",
            "chat",
            "product_owner",
            "planner",
            "reviewer",
            "reviewer-1",
            "researcher",
            "analyst",
            "triager",
            "lead",
            "architect",
            "ux_designer",
            "ux-designer",
            "writer",
            "tech-writer",
            "tech_writer",
            "scrum_master",
            "support",
        ] {
            assert_eq!(
                default_role_turn_options(Some(role), &codex_opts),
                Some(TurnOptions {
                    reasoning_effort: Some("low".into()),
                    fast_mode: None,
                }),
                "role={role}"
            );
        }
        for role in [
            "developer",
            "implementer",
            "debugger",
            "repairer",
            "devops",
            "tester",
            "qa",
            "qa-lead",
            "coder",
            "security",
            "SECURITY",
            "pentester",
            "sre",
            "dba",
        ] {
            assert_eq!(
                default_role_turn_options(Some(role), &codex_opts),
                Some(TurnOptions {
                    reasoning_effort: Some("medium".into()),
                    fast_mode: None,
                }),
                "role={role}"
            );
        }
        assert_eq!(default_role_turn_options(None, &codex_opts), None);
        assert_eq!(default_role_turn_options(Some(""), &codex_opts), None);
        assert_eq!(
            default_role_turn_options(Some("decisions"), &codex_opts),
            None
        );
        let unsupported = model_options(&DriverKind::Codex, &json!({}), "gpt-4o");
        assert_eq!(
            default_role_turn_options(Some("orchestrator"), &unsupported),
            None
        );
        assert_eq!(
            default_role_turn_options(Some("developer"), &unsupported),
            None
        );
    }

    #[test]
    fn default_turn_option_candidates_resolves_empty_model_for_stream_json_and_respects_bridge() {
        let claude_inst: ProviderInstance = serde_json::from_value(json!({
            "instance_id": "claude-default",
            "driver": "claudeAgent",
            "display_name": "Claude Default",
            "account_label": "default",
            "plan": "max",
            "billing": "subscription",
            "enabled": true,
            "models": ["claude-opus-5-5", "claude-sonnet-5-5"],
            "default_model": null,
            "config": {},
            "config_generation": 1,
            "credential_generation": 1,
            "state": "active",
            "created_at_ms": 0
        }))
        .unwrap();

        // Empty selected model on Claude StreamJson resolves effort options so role defaults apply.
        let opts = default_turn_option_candidates(&claude_inst, "");
        assert_eq!(
            default_role_turn_options(Some("architect"), &opts),
            Some(TurnOptions {
                reasoning_effort: Some("low".into()),
                fast_mode: None,
            })
        );
        assert_eq!(
            default_role_turn_options(Some("implementer"), &opts),
            Some(TurnOptions {
                reasoning_effort: Some("medium".into()),
                fast_mode: None,
            })
        );
        assert_eq!(
            default_role_turn_options(Some("developer"), &opts),
            Some(TurnOptions {
                reasoning_effort: Some("medium".into()),
                fast_mode: None,
            })
        );

        // Bridge transport (`agent_sdk`) still offers no effort options.
        let mut bridge_inst = claude_inst.clone();
        bridge_inst.config = json!({"transport": "agent_sdk"});
        assert!(default_turn_option_candidates(&bridge_inst, "").is_empty());

        // Unsupported explicit `default_model` stays empty (never guesses).
        let mut legacy_inst = claude_inst.clone();
        legacy_inst.default_model = Some("claude-3-opus".into());
        assert!(default_turn_option_candidates(&legacy_inst, "").is_empty());

        // Unsupported explicit `selected_model` stays empty.
        assert!(default_turn_option_candidates(&claude_inst, "claude-3-opus").is_empty());
    }

    #[test]
    fn author_vendor_exclusion_blocks_all_same_vendor_accounts_and_fails_closed_on_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = HubConfig::new(dir.path().to_path_buf());
        cfg.factory = crate::drivers::ScriptedFactory::new();
        cfg.ambient = crate::AmbientEnv::Fixed(vec![
            ("HOME".into(), dir.path().to_string_lossy().into_owned()),
            (
                "USERPROFILE".into(),
                dir.path().to_string_lossy().into_owned(),
            ),
        ]);
        cfg.env_secrets = Arc::new(crate::env_secrets::MemoryEnvSecrets::default());
        cfg.sign_in_keychain = Arc::new(crate::sign_ins::NoKeychainItems);
        let hub = Arc::new(
            ProviderHub::open(
                cfg,
                crate::events::null_sink(),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            )
            .unwrap(),
        );
        hub.register(
            serde_json::from_value(json!({
                "instance_id": "claude-work",
                "driver": "claude",
                "account_home": "isolated",
                "models": ["opus"]
            }))
            .unwrap(),
        )
        .unwrap();
        hub.register(
            serde_json::from_value(json!({
                "instance_id": "claude-alt",
                "driver": "anthropicApi",
                "account_home": "isolated",
                "models": ["sonnet"]
            }))
            .unwrap(),
        )
        .unwrap();
        hub.register(
            serde_json::from_value(json!({
                "instance_id": "codex-work",
                "driver": "codex",
                "account_home": "isolated",
                "models": ["gpt-5"]
            }))
            .unwrap(),
        )
        .unwrap();

        // Empty authors excludes nothing and permits any registered account.
        assert_eq!(hub.author_vendor_accounts(&[]), Some(Vec::new()));
        assert!(hub.is_different_provider_from_authors("claude-work", &[]));

        // Author on `claude-work` (anthropic) excludes BOTH `claude-work` and `claude-alt`
        // (anthropicApi), while leaving `codex-work` (openai) eligible.
        let excluded = hub
            .author_vendor_accounts(&["claude-work".into()])
            .expect("known author");
        assert!(excluded.iter().any(|id| id == "claude-work"));
        assert!(excluded.iter().any(|id| id == "claude-alt"));
        assert!(!excluded.iter().any(|id| id == "codex-work"));

        assert!(!hub.is_different_provider_from_authors("claude-work", &["claude-work".into()]));
        assert!(!hub.is_different_provider_from_authors("claude-alt", &["claude-work".into()]));
        assert!(hub.is_different_provider_from_authors("codex-work", &["claude-work".into()]));

        // Unknown author fails closed.
        assert_eq!(hub.author_vendor_accounts(&["removed-author".into()]), None);
        assert!(!hub.is_different_provider_from_authors("codex-work", &["removed-author".into()]));
        assert!(!hub.is_different_provider_from_authors("unknown-seat", &["claude-work".into()]));
    }

    #[test]
    fn no_sandbox_reason_skips_non_shell_turns_and_folderless_turns() {
        use crate::sandbox::NoSandboxReason;

        let read_only = vec!["Read".to_owned(), "Grep".to_owned(), "Glob".to_owned()];
        let with_shell = vec!["Read".to_owned(), "Bash".to_owned()];
        let empty: Vec<String> = Vec::new();

        // Turns that cannot run shell commands never report a no-sandbox reason.
        assert_eq!(
            compute_no_sandbox_reason(
                Some(&empty),
                false,
                false,
                false,
                || NoSandboxReason::StartupFailed,
                true,
            ),
            None
        );
        assert_eq!(
            compute_no_sandbox_reason(
                Some(&read_only),
                false,
                false,
                false,
                || NoSandboxReason::StartupFailed,
                true,
            ),
            None
        );

        // Missing workspace folder (`has_turn_root = false`) with a working host sandbox and
        // sandbox-capable tool must NOT be reported as `TurnSetupFailed`.
        assert_eq!(
            compute_no_sandbox_reason(
                None,
                false,
                true,
                true,
                || NoSandboxReason::StartupFailed,
                false,
            ),
            None
        );

        // Folder-backed turn where scratch setup was unavailable -> `TurnSetupFailed`.
        assert_eq!(
            compute_no_sandbox_reason(
                None,
                false,
                true,
                true,
                || NoSandboxReason::StartupFailed,
                true,
            ),
            Some(NoSandboxReason::TurnSetupFailed)
        );

        // Shell-capable turn with unsupported tool or unavailable host sandbox reports the reason.
        assert_eq!(
            compute_no_sandbox_reason(
                Some(&with_shell),
                false,
                false,
                true,
                || NoSandboxReason::StartupFailed,
                true,
            ),
            Some(NoSandboxReason::ToolUnsupported)
        );
        assert_eq!(
            compute_no_sandbox_reason(
                None,
                false,
                true,
                false,
                || NoSandboxReason::UnsupportedOs,
                true,
            ),
            Some(NoSandboxReason::UnsupportedOs)
        );
        assert_eq!(
            compute_no_sandbox_reason(
                None,
                true,
                true,
                true,
                || NoSandboxReason::StartupFailed,
                true,
            ),
            None
        );
    }
}

/// Computes the no-sandbox reason for an attempt before dispatch.
/// Returns `None` when the turn cannot run shell commands, when a sandbox candidate is ready,
/// or when the turn simply has no workspace folder (`has_turn_root == false`) while the host
/// sandbox and tool both support sandboxing.
fn compute_no_sandbox_reason(
    allowed_tools: Option<&[String]>,
    has_sandbox_candidate: bool,
    supports_command_sandbox: bool,
    has_host_sandbox: bool,
    unavailable_reason: impl FnOnce() -> crate::sandbox::NoSandboxReason,
    has_turn_root: bool,
) -> Option<crate::sandbox::NoSandboxReason> {
    let can_run_commands = allowed_tools.is_none_or(crate::tool_allowlist::allows_shell);
    if !can_run_commands || has_sandbox_candidate {
        None
    } else if !supports_command_sandbox {
        Some(crate::sandbox::NoSandboxReason::ToolUnsupported)
    } else if !has_host_sandbox {
        Some(unavailable_reason())
    } else if has_turn_root {
        Some(crate::sandbox::NoSandboxReason::TurnSetupFailed)
    } else {
        None
    }
}
