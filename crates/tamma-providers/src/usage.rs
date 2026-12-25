//! Universal 3-tier usage & limits (D3-3).
//!
//! Every observation normalizes into [`UsageWindow`]s tagged with a [`Provenance`]:
//!
//! 1. `upstream_probe` — quiet read-only quota endpoints / CLI status RPCs (Tier 1);
//! 2. `passive_telemetry` — `x-ratelimit-*` / `retry-after` headers and verified limit errors
//!    captured from completed or failed turns (Tier 2);
//! 3. `local_plan_limit` — user-configured rolling caps (`5h`, daily, weekly, monthly) evaluated
//!    against the local usage samples (Tier 3).
//!
//! [`UsageState`] is the per-account reducer: full probes replace Tier-1 windows, sparse probes
//! merge by stable window id, older or previous-credential-generation samples are rejected, a
//! failed probe keeps last-good readings marked stale, and `unsupported` clears only Tier 1 so
//! Tier 2/3 keep the account visible. Hard quota blocks are tracked separately from bars and
//! persist until a *verified* recovery observation — a past `resetsAt` alone never restores
//! capacity.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::HubError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowKind {
    Session,
    Daily,
    Weekly,
    Monthly,
    Custom,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provenance {
    UpstreamProbe,
    PassiveTelemetry,
    LocalPlanLimit,
}

impl Provenance {
    /// UI badge.
    pub fn badge(self) -> &'static str {
        match self {
            Provenance::UpstreamProbe => "Live",
            Provenance::PassiveTelemetry => "Observed",
            Provenance::LocalPlanLimit => "Local Plan",
        }
    }
}

fn default_provenance() -> Provenance {
    Provenance::UpstreamProbe
}

/// One normalized usage window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageWindow {
    pub id: String,
    pub kind: WindowKind,
    #[serde(default)]
    pub label: String,
    /// Used share in `[0, 100]`.
    pub used_percent: f64,
    #[serde(default)]
    pub resets_at_ms: Option<i64>,
    #[serde(default)]
    pub window_duration_mins: Option<u32>,
    /// Restricts the window to one model (model-scoped weekly caps).
    #[serde(default)]
    pub model_scope: Option<String>,
    /// A limit shared by a named group of models (Antigravity reports one set of windows for
    /// its Gemini models and another for its Claude and GPT models).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<WindowGroup>,
    #[serde(default = "default_provenance")]
    pub provenance: Provenance,
}

/// The models one limit is shared by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowGroup {
    /// The name the tool shows for the group, e.g. "Gemini Models".
    pub name: String,
    /// The account's model ids in the group. Empty when they could not be matched: the limit
    /// then counts for every model, which may hold work back but never sends it to a model
    /// that has run out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
}

impl UsageWindow {
    pub fn validate(&self) -> Result<(), HubError> {
        if self.id.is_empty() || self.id.len() > 64 || self.id.chars().any(char::is_control) {
            return Err(HubError::invalid("usage window ids must be 1-64 bytes"));
        }
        if !self.used_percent.is_finite() || !(0.0..=100.0).contains(&self.used_percent) {
            return Err(HubError::invalid(format!(
                "usage window `{}` has used_percent outside [0, 100]",
                self.id
            )));
        }
        Ok(())
    }

    /// Whether the window counts for the whole account: it has no model scope and either no
    /// model group or a group whose models are unknown.
    pub fn counts_for_every_model(&self) -> bool {
        self.model_scope.is_none() && self.group.as_ref().is_none_or(|g| g.models.is_empty())
    }

    /// Whether the window constrains `model` (unscoped windows constrain every model).
    pub fn applies_to(&self, model: Option<&str>) -> bool {
        let model = model.map(str::trim).filter(|m| !m.is_empty());
        if let (Some(group), Some(m)) = (&self.group, model) {
            if !group.models.is_empty() && !group.models.iter().any(|g| g == m) {
                return false;
            }
        }
        match (&self.model_scope, model) {
            (None, _) => true,
            (Some(scope), Some(m)) => model_scope_matches(scope, m),
            (Some(_), None) => false,
        }
    }
}

/// Matches a window's `model_scope` (exact model ID or single-token Claude family name such as
/// `"opus"` / `"sonnet"` / `"haiku"`) against a requested model identifier.
fn model_scope_matches(scope: &str, model: &str) -> bool {
    let scope = scope.trim();
    let model = model.trim();
    if scope.is_empty() || model.is_empty() {
        return false;
    }
    if scope.eq_ignore_ascii_case(model) {
        return true;
    }
    let bare = model.rsplit('/').next().unwrap_or(model);
    if scope.eq_ignore_ascii_case(bare) {
        return true;
    }
    if !scope.contains(['-', '_', '/', ' ']) {
        return bare
            .split(['-', '_', ' '])
            .any(|tok| tok.eq_ignore_ascii_case(scope));
    }
    false
}

/// One redeemable reset credit as displayed to the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResetCredit {
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub window_id: Option<String>,
    #[serde(default)]
    pub expires_at_ms: Option<i64>,
}

/// A Tier-1 probe result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageSnapshot {
    pub checked_at_ms: i64,
    /// A full snapshot replaces every Tier-1 window; a sparse one merges by id.
    #[serde(default = "yes")]
    pub full: bool,
    #[serde(default)]
    pub windows: Vec<UsageWindow>,
    #[serde(default)]
    pub reset_credits: Vec<ResetCredit>,
    #[serde(default)]
    pub zero_spend_cap: Option<bool>,
    /// `upstream_probe` (default) for real quota endpoints / status RPCs. `passive_telemetry`
    /// marks a rollup of rate-limit headers captured during an explicit read-only request
    /// (e.g. a `GET /v1/models` catalog refresh): its windows feed Tier 2, Tier 1 stays
    /// unsupported and nothing is cleared.
    #[serde(default = "default_provenance")]
    pub source: Provenance,
    /// Non-quota runtime metadata (local engine version, loaded models, VRAM, throughput).
    #[serde(default)]
    pub runtime: Option<serde_json::Value>,
    /// When the plan renews (or stays active until), where the tool exposes it.
    #[serde(default)]
    pub renewal: Option<PlanRenewal>,
}

/// A plan's next renewal, as exposed by the tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanRenewal {
    pub at_ms: i64,
    /// `renews` (a billing cycle) or `active_until` (a paid-through date).
    pub kind: String,
    /// `reported` by the tool, or `estimated` (e.g. a monthly cycle from the sign-up date).
    pub source: String,
}

/// Why last-good readings are shown stale.
pub const STALE_SIGN_IN_LAPSED: &str = "sign_in_lapsed";

impl UsageSnapshot {
    /// An empty full Tier-1 snapshot observed at `checked_at_ms`.
    pub fn new(checked_at_ms: i64) -> Self {
        UsageSnapshot {
            checked_at_ms,
            full: true,
            windows: Vec::new(),
            reset_credits: Vec::new(),
            zero_spend_cap: None,
            source: Provenance::UpstreamProbe,
            runtime: None,
            renewal: None,
        }
    }

    /// A Tier-2 rollup of rate-limit headers observed at `checked_at_ms`.
    pub fn passive(checked_at_ms: i64, headers: &[(String, String)]) -> Self {
        UsageSnapshot {
            full: false,
            windows: windows_from_headers(headers, checked_at_ms),
            source: Provenance::PassiveTelemetry,
            ..UsageSnapshot::new(checked_at_ms)
        }
    }
}

fn yes() -> bool {
    true
}

/// Tier-2 windows from `x-ratelimit-*` / `anthropic-ratelimit-*` response headers.
pub fn windows_from_headers(headers: &[(String, String)], now_ms: i64) -> Vec<UsageWindow> {
    let get = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim().to_owned())
    };
    let mut out: BTreeMap<String, UsageWindow> = BTreeMap::new();
    for unit in ["requests", "tokens", "input-tokens", "output-tokens"] {
        for (limit_h, remaining_h, reset_h) in [
            (
                format!("x-ratelimit-limit-{unit}"),
                format!("x-ratelimit-remaining-{unit}"),
                format!("x-ratelimit-reset-{unit}"),
            ),
            (
                format!("anthropic-ratelimit-{unit}-limit"),
                format!("anthropic-ratelimit-{unit}-remaining"),
                format!("anthropic-ratelimit-{unit}-reset"),
            ),
        ] {
            let (Some(limit), Some(remaining)) = (get(&limit_h), get(&remaining_h)) else {
                continue;
            };
            let (Ok(limit), Ok(remaining)) = (limit.parse::<f64>(), remaining.parse::<f64>())
            else {
                continue;
            };
            if !(limit.is_finite() && remaining.is_finite()) || limit <= 0.0 {
                continue;
            }
            let used = (100.0 * (1.0 - remaining / limit)).clamp(0.0, 100.0);
            let resets = get(&reset_h).and_then(|r| parse_reset(&r, now_ms));
            let id = format!("passive:{unit}");
            out.insert(
                id.clone(),
                UsageWindow {
                    id,
                    kind: WindowKind::Other,
                    label: format!("Rate limit ({unit})"),
                    used_percent: used,
                    resets_at_ms: resets,
                    window_duration_mins: None,
                    model_scope: None,
                    group: None,
                    provenance: Provenance::PassiveTelemetry,
                },
            );
        }
    }
    out.into_values().collect()
}

/// Why Tier-1 data is absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum Unavailability {
    Unsupported,
    AuthRequired,
    ProbeFailed { message: String },
}

/// A rejected rate-limit event reported by a tool without an explicit utilization percentage.
/// Kept separately from [`UsageWindow`] so Tamma never invents a `100%` number when the CLI
/// did not report one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedRejection {
    pub window_id: String,
    pub kind: WindowKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at_ms: Option<i64>,
    pub observed_at_ms: i64,
}

/// A confirmed hard quota block (verified error or a probe showing 100%).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HardBlock {
    #[serde(default)]
    pub window_id: Option<String>,
    #[serde(default)]
    pub kind: Option<WindowKind>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub resets_at_ms: Option<i64>,
    pub observed_at_ms: i64,
    /// `turn_error` or `upstream_probe`.
    pub source: String,
    /// Whether a post-reset recovery trial was already used for this block.
    #[serde(default)]
    pub recovery_trial_used: bool,
    /// How trustworthy `resets_at_ms` is (`None` on blocks stored before this field).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_source: Option<crate::limits::ResetSource>,
    /// When the last recovery trial ran (trials are spaced by
    /// [`crate::limits::RECHECK_MIN_GAP_MS`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_trial_ms: Option<i64>,
    /// The person pressed Try again: routing may send ONE turn of exactly this work (its
    /// routing id: a run's workflow id, a thread id, or Try again's own check) to this account,
    /// even before its reset time. [`ANY_WORK`] when nothing was waiting: the next task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_pass_for: Option<String>,
}

impl HardBlock {
    /// Whether routing may send this block's one recovery trial now (routing, the dry run and
    /// [`crate::hub::ProviderHub::ready_to_resume`] all ask this): its reset time has passed;
    /// the account has no quiet usage read, or the provider gave that reset time exactly;
    /// nothing was observed at or after the reset (a fresh read still at 100% wins); and no
    /// trial ran for this reset time yet ([`crate::limits::RECHECK_MIN_GAP_MS`] apart).
    pub fn recovery_trial_due(&self, probe_supported: Option<bool>, now_ms: i64) -> bool {
        let Some(reset) = self.resets_at_ms else {
            return false;
        };
        let exact = self.reset_source == Some(crate::limits::ResetSource::Exact);
        let fresh_reset = self
            .last_trial_ms
            .is_none_or(|t| t < reset && now_ms - t >= crate::limits::RECHECK_MIN_GAP_MS);
        reset <= now_ms
            && (probe_supported == Some(false) || exact)
            && self.observed_at_ms < reset
            && fresh_reset
    }
}

/// [`HardBlock::manual_pass_for`] when nothing was waiting: whichever task comes next.
pub const ANY_WORK: &str = "*";

/// Which limit notices are standing for an account, so each fires once per account and
/// window: "out" when it runs out, "back" when it comes back.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimitNotices {
    /// The window announced as used up (`any` when the window is unknown).
    #[serde(default)]
    pub out: Option<String>,
    /// The window last seen nearly used up (shown as a warning; cleared by a reset).
    #[serde(default)]
    pub near: Option<String>,
}

/// Classified transient failure streak (circuit breaker input).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TransientStreak {
    pub count: u32,
    pub first_at_ms: i64,
    #[serde(default)]
    pub cooldown_until_ms: Option<i64>,
}

/// Rolling period of a Tier-3 plan cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanPeriod {
    #[serde(rename = "5h")]
    FiveHour,
    Daily,
    Weekly,
    Monthly,
}

impl PlanPeriod {
    pub fn minutes(self) -> u32 {
        match self {
            PlanPeriod::FiveHour => 300,
            PlanPeriod::Daily => 1_440,
            PlanPeriod::Weekly => 10_080,
            PlanPeriod::Monthly => 43_200,
        }
    }

    fn kind(self) -> WindowKind {
        match self {
            PlanPeriod::FiveHour => WindowKind::Session,
            PlanPeriod::Daily => WindowKind::Daily,
            PlanPeriod::Weekly => WindowKind::Weekly,
            PlanPeriod::Monthly => WindowKind::Monthly,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanUnit {
    Tokens,
    Requests,
    UsdMicros,
}

impl PlanUnit {
    pub fn label(self) -> &'static str {
        match self {
            PlanUnit::Tokens => "tokens",
            PlanUnit::Requests => "requests",
            PlanUnit::UsdMicros => "usd_micros",
        }
    }
}

/// A user-configured rolling cap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanLimit {
    pub id: String,
    pub period: PlanPeriod,
    pub unit: PlanUnit,
    pub cap: u64,
}

impl PlanLimit {
    pub fn validate(&self) -> Result<(), HubError> {
        if self.id.is_empty() || self.id.len() > 64 || self.cap == 0 {
            return Err(HubError::invalid(
                "plan limits need a 1-64 byte id and a positive cap",
            ));
        }
        Ok(())
    }
}

/// One completed turn's local usage sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageSample {
    pub at_ms: i64,
    pub tokens: u64,
    pub requests: u64,
    pub cost_micros: i64,
}

const MAX_SAMPLES: usize = 20_000;
/// At most this many observed (Tier-2) windows are kept per account.
pub const MAX_PASSIVE: usize = 32;
const SAMPLE_RETENTION_MS: i64 = 31 * 24 * 3_600_000;

/// Result of applying one probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeApply {
    Accepted,
    RejectedStaleGeneration,
    RejectedOutOfOrder,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct ProbeEffects {
    /// A hard block was cleared by verified evidence.
    pub recovered: bool,
    /// A Tier-1 window reached 100% and created a hard block.
    pub newly_exhausted: bool,
    /// A reset happened since the last reading (a block cleared, or a window that was nearly
    /// used up dropped back below [`crate::limits::NEAR_PCT`]).
    pub reset: Option<crate::limits::ResetDetection>,
    /// The window that reset and its expected reset time, when known.
    pub reset_window: Option<String>,
    pub expected_reset_ms: Option<i64>,
}

/// One dashboard meter (`{pct, resetsAt, observedAt}`; `pct: null` = unknown).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize)]
pub struct Meter {
    pub pct: Option<f64>,
    #[serde(rename = "resetsAt")]
    pub resets_at: Option<i64>,
    #[serde(rename = "observedAt")]
    pub observed_at: Option<i64>,
}

/// Per-account usage reducer state.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageState {
    pub credential_generation: u64,
    /// Tier-1 windows by id.
    #[serde(default)]
    pub upstream: BTreeMap<String, UsageWindow>,
    /// Tier-2 windows by id.
    #[serde(default)]
    pub passive: BTreeMap<String, UsageWindow>,
    #[serde(default)]
    pub last_checked_ms: Option<i64>,
    #[serde(default)]
    pub last_success_ms: Option<i64>,
    #[serde(default)]
    pub passive_observed_ms: Option<i64>,
    #[serde(default)]
    pub stale: bool,
    #[serde(default)]
    pub unavailable: Option<Unavailability>,
    /// Why this account cannot run with its tool as installed (a stable code, e.g.
    /// `agy_sign_in_unconfirmed`). Kept in memory only: it is checked again after a restart.
    #[serde(skip)]
    pub cannot_run: Option<String>,
    /// When `cannot_run` was last set. A billing refusal ([`crate::driver::is_billing_refusal`])
    /// lapses [`BILLING_RECHECK_MS`] after it ([`Self::cannot_run_at`]): the person may have
    /// paid, so one turn tries the account again.
    #[serde(skip)]
    pub cannot_run_since_ms: Option<i64>,
    /// The program that ran when `cannot_run` was set
    /// ([`crate::driver::ProviderDriver::installed_tool`]).
    #[serde(skip)]
    pub cannot_run_tool: Option<String>,
    /// The account's harness hides Tamma's own MCP tools from the model (its own plugin or
    /// config), as its last completed turns showed ([`crate::mcp_visibility`]). Cleared by a
    /// turn that sees them.
    #[serde(
        default,
        skip_serializing_if = "crate::mcp_visibility::ToolsHidden::is_empty"
    )]
    pub tools_hidden: crate::mcp_visibility::ToolsHidden,
    /// The person was told that their tool's hooks do not run in Tamma.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hooks_off_told: bool,
    /// The files the person was last told were left out of a turn.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_out_told: Vec<String>,
    /// `Some(false)` once a probe reported unsupported.
    #[serde(default)]
    pub probe_supported: Option<bool>,
    #[serde(default)]
    pub reset_credits: Vec<ResetCredit>,
    #[serde(default)]
    pub zero_spend_cap: Option<bool>,
    #[serde(default)]
    pub hard_block: Option<HardBlock>,
    /// Rejected rate-limit windows reported during a turn (keyed by window id) so exhaustion
    /// and its reset time are preserved without fabricating a utilization percentage.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub rejected_windows: BTreeMap<String, ObservedRejection>,
    #[serde(default)]
    pub transient: TransientStreak,
    #[serde(default)]
    pub samples: Vec<UsageSample>,
    /// Last non-quota runtime metadata reported by a probe (local engines).
    #[serde(default)]
    pub runtime: Option<serde_json::Value>,
    /// Last plan renewal date reported by a probe.
    #[serde(default)]
    pub renewal: Option<PlanRenewal>,
    /// Why `stale` is set, when known (e.g. [`STALE_SIGN_IN_LAPSED`]).
    #[serde(default)]
    pub stale_reason: Option<String>,
    /// When the account was last re-checked because its reading was stale or its reset time
    /// passed (see [`crate::limits`]).
    #[serde(default)]
    pub last_recheck_ms: Option<i64>,
    /// Standing limit notices (de-duplication).
    #[serde(default)]
    pub notices: LimitNotices,
    /// When the person last pressed Try again for this account (at most once a minute).
    #[serde(default)]
    pub last_manual_try_ms: Option<i64>,
    /// Models this account said it cannot serve ("model is unavailable", HTTP 404), each until
    /// when it is set aside ([`MODEL_UNAVAILABLE_FOR_MS`] after the failure). Routing passes
    /// over that entry until then, so a retry never lands on the same account and model.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub unavailable_models: BTreeMap<String, i64>,
}

/// How long a model an account said it cannot serve is set aside on that account.
pub const MODEL_UNAVAILABLE_FOR_MS: i64 = 60 * 60 * 1000;

/// How long a billing refusal sets an account aside before one turn tries it again (the
/// person may have paid). A new refusal sets it aside for as long again.
pub const BILLING_RECHECK_MS: i64 = 15 * 60 * 1000;

impl UsageState {
    /// Why this account can't run at `now`, if it can't ([`Self::cannot_run`]). A billing
    /// refusal older than [`BILLING_RECHECK_MS`] no longer counts: the next turn tries it.
    pub fn cannot_run_at(&self, now: i64) -> Option<&str> {
        let code = self.cannot_run.as_deref()?;
        let lapsed = crate::driver::is_billing_refusal(code)
            && self
                .cannot_run_since_ms
                .is_some_and(|since| now.saturating_sub(since) >= BILLING_RECHECK_MS);
        (!lapsed).then_some(code)
    }

    /// Sets the account aside (`Some`) or lets it run again (`None`), from `now`.
    pub fn set_cannot_run(&mut self, code: Option<String>, now: i64) {
        self.cannot_run_since_ms = code.as_ref().map(|_| now);
        self.cannot_run = code;
        self.cannot_run_tool = None;
    }

    /// Sets the account aside for `code`, its tool being `tool`. A refusal of its approvals
    /// stays over another one, which could clear by itself.
    pub fn refuse(&mut self, code: String, tool: Option<String>, now: i64) {
        let approvals = |code: &str| crate::driver::is_approvals_refusal(code);
        if self.cannot_run.as_deref().is_some_and(approvals)
            && !approvals(&code)
            && self.stays_set_aside(tool.as_deref())
        {
            return;
        }
        self.set_cannot_run(Some(code), now);
        self.cannot_run_tool = tool;
    }

    /// Whether a quiet check that found the tool working leaves the account set aside
    /// (`tool`: the program installed now).
    pub fn stays_set_aside(&self, tool: Option<&str>) -> bool {
        self.cannot_run.as_deref().is_some_and(|code| {
            crate::driver::is_billing_refusal(code)
                || (crate::driver::is_approvals_refusal(code)
                    && match (self.cannot_run_tool.as_deref(), tool) {
                        (Some(then), Some(now)) => then == now,
                        _ => true,
                    })
        })
    }

    pub fn new(credential_generation: u64) -> Self {
        UsageState {
            credential_generation,
            ..UsageState::default()
        }
    }

    /// Re-auth: every prior-generation reading and block is invalidated.
    pub fn reauth(&mut self, generation: u64) {
        let samples = std::mem::take(&mut self.samples);
        *self = UsageState::new(generation);
        self.samples = samples;
    }

    /// Applies a Tier-1 probe result (D3-3 AC1/AC2).
    pub fn apply_probe(
        &mut self,
        mut snapshot: UsageSnapshot,
        generation: u64,
    ) -> Result<(ProbeApply, ProbeEffects), HubError> {
        if generation != self.credential_generation {
            return Ok((ProbeApply::RejectedStaleGeneration, ProbeEffects::default()));
        }
        if self
            .last_checked_ms
            .is_some_and(|last| snapshot.checked_at_ms < last)
        {
            return Ok((ProbeApply::RejectedOutOfOrder, ProbeEffects::default()));
        }
        if snapshot.runtime.is_some() {
            self.runtime = snapshot.runtime.take();
        }
        if snapshot.renewal.is_some() {
            self.renewal = snapshot.renewal.take();
        }
        if snapshot.source == Provenance::PassiveTelemetry {
            for w in &mut snapshot.windows {
                w.validate()?;
                w.provenance = Provenance::PassiveTelemetry;
            }
            self.last_checked_ms = Some(snapshot.checked_at_ms);
            if !snapshot.windows.is_empty() {
                self.passive_observed_ms = Some(snapshot.checked_at_ms);
            }
            for w in snapshot.windows {
                self.passive.insert(w.id.clone(), w);
            }
            self.prune_passive(snapshot.checked_at_ms);
            // Tier 1 stays unsupported; previous readings and blocks are untouched.
            if self.upstream.is_empty() {
                self.unavailable = Some(Unavailability::Unsupported);
                self.probe_supported = Some(false);
            }
            self.stale = false;
            self.stale_reason = None;
            return Ok((ProbeApply::Accepted, ProbeEffects::default()));
        }
        for w in &mut snapshot.windows {
            w.validate()?;
            w.provenance = Provenance::UpstreamProbe;
        }
        // Windows that were nearly used up before this reading (reset detection).
        let near_before: Vec<UsageWindow> = self
            .upstream
            .values()
            .filter(|w| w.used_percent >= crate::limits::NEAR_PCT)
            .cloned()
            .collect();
        if snapshot.full {
            self.upstream.clear();
            self.rejected_windows.retain(|id, _| {
                snapshot
                    .windows
                    .iter()
                    .any(|w| w.id == *id && w.used_percent >= 100.0)
            });
        }
        for w in &snapshot.windows {
            if w.used_percent < 100.0 {
                self.rejected_windows.remove(&w.id);
            }
            self.upstream.insert(w.id.clone(), w.clone());
        }
        self.prune_passive(snapshot.checked_at_ms);
        self.last_checked_ms = Some(snapshot.checked_at_ms);
        self.last_success_ms = Some(snapshot.checked_at_ms);
        self.stale = false;
        self.stale_reason = None;
        self.unavailable = None;
        self.probe_supported = Some(true);
        if snapshot.full || !snapshot.reset_credits.is_empty() {
            self.reset_credits = snapshot.reset_credits.clone();
        }
        if snapshot.zero_spend_cap.is_some() {
            self.zero_spend_cap = snapshot.zero_spend_cap;
        }

        let mut effects = ProbeEffects::default();
        // A full reading by model group (Antigravity) is the whole story: the block is derived
        // from it alone. A group that is used up holds back only its models (see
        // [`Self::group_out`]); the whole account stays out only while every group is.
        let grouped = snapshot.full && snapshot.windows.iter().any(|w| w.group.is_some());
        let newer = self
            .hard_block
            .as_ref()
            .is_some_and(|b| snapshot.checked_at_ms > b.observed_at_ms);
        if grouped && newer {
            match self.account_out_window().cloned() {
                Some(w) => {
                    if let Some(b) = &mut self.hard_block {
                        if b.window_id.as_deref() != Some(w.id.as_str()) {
                            b.recovery_trial_used = false;
                            b.last_trial_ms = None;
                        }
                        b.window_id = Some(w.id.clone());
                        b.kind = Some(w.kind);
                        b.model = None;
                        b.resets_at_ms = w.resets_at_ms;
                        b.reset_source = Some(if w.resets_at_ms.is_some() {
                            crate::limits::ResetSource::Exact
                        } else {
                            crate::limits::ResetSource::Unknown
                        });
                        b.observed_at_ms = snapshot.checked_at_ms;
                        b.source = "upstream_probe".into();
                    }
                }
                None => self.clear_block(snapshot.checked_at_ms, &mut effects),
            }
        }
        if let Some(block) = &self.hard_block {
            if !grouped
                && snapshot.checked_at_ms > block.observed_at_ms
                && self.block_cleared_by(block, &snapshot)
            {
                self.clear_block(snapshot.checked_at_ms, &mut effects);
            }
        }
        // Still limited after the expected reset: keep the block, with the newer reset time. A
        // block from an error that named no window adopts the full window that resets last.
        if let Some(block) = &mut self.hard_block {
            if !grouped && snapshot.checked_at_ms > block.observed_at_ms {
                let model = block.model.clone();
                // Another model group's window says nothing about this block's model.
                let full = || {
                    snapshot.windows.iter().filter(|w| {
                        w.used_percent >= 100.0
                            && (w.group.is_none() || w.applies_to(model.as_deref()))
                    })
                };
                let unnamed = block.window_id.is_none()
                    && matches!(block.kind, None | Some(WindowKind::Other));
                let matched = full()
                    .find(|w| {
                        block.window_id.as_deref() == Some(w.id.as_str())
                            || (!unnamed && block.kind == Some(w.kind))
                    })
                    .or_else(|| {
                        unnamed
                            .then(|| full().max_by_key(|w| w.resets_at_ms.unwrap_or(i64::MIN)))
                            .flatten()
                    });
                if let Some(w) = matched {
                    if unnamed {
                        block.window_id = Some(w.id.clone());
                        block.kind = Some(w.kind);
                    }
                    if w.resets_at_ms.is_some() {
                        block.resets_at_ms = w.resets_at_ms;
                        block.reset_source = Some(crate::limits::ResetSource::Exact);
                    }
                    block.observed_at_ms = snapshot.checked_at_ms;
                }
            }
        }
        if effects.reset.is_none() {
            // A nearly-used-up window reset: it fell well below the line, or its reset time
            // passed and the window moved on. A rolling window wobbling around 90% is neither.
            let now = snapshot.checked_at_ms;
            if let Some(before) = near_before.iter().find(|b| {
                self.upstream.get(&b.id).is_some_and(|w| {
                    let dropped = w.used_percent <= b.used_percent - crate::limits::RESET_DROP_PCT
                        && w.used_percent < crate::limits::NEAR_PCT;
                    let rolled = w.used_percent < crate::limits::NEAR_PCT
                        && b.resets_at_ms.is_some_and(|r| r <= now)
                        && w.resets_at_ms
                            .zip(b.resets_at_ms)
                            .is_some_and(|(n, o)| n > o);
                    dropped || rolled
                })
            }) {
                effects.reset = Some(crate::limits::ResetDetection::at(
                    before.resets_at_ms,
                    snapshot.checked_at_ms,
                ));
                effects.reset_window = Some(before.id.clone());
                effects.expected_reset_ms = before.resets_at_ms;
            }
        }
        if self.hard_block.is_none() {
            if let Some(w) = self.account_out_window() {
                self.hard_block = Some(HardBlock {
                    window_id: Some(w.id.clone()),
                    kind: Some(w.kind),
                    model: w.model_scope.clone(),
                    resets_at_ms: w.resets_at_ms,
                    observed_at_ms: snapshot.checked_at_ms,
                    source: "upstream_probe".into(),
                    recovery_trial_used: false,
                    reset_source: Some(if w.resets_at_ms.is_some() {
                        crate::limits::ResetSource::Exact
                    } else {
                        crate::limits::ResetSource::Unknown
                    }),
                    last_trial_ms: None,
                    manual_pass_for: None,
                });
                effects.reset = None;
                effects.reset_window = None;
                effects.expected_reset_ms = None;
                effects.newly_exhausted = !effects.recovered;
                if effects.recovered {
                    // A different window is now exhausted: not a recovery after all.
                    effects.recovered = false;
                }
            }
        }
        Ok((ProbeApply::Accepted, effects))
    }

    /// Verified evidence lifted the block: the account is back.
    fn clear_block(&mut self, at_ms: i64, effects: &mut ProbeEffects) {
        let Some(block) = self.hard_block.take() else {
            return;
        };
        effects.reset = Some(crate::limits::ResetDetection::at(block.resets_at_ms, at_ms));
        effects.reset_window = block.window_id;
        effects.expected_reset_ms = block.resets_at_ms;
        self.transient = TransientStreak::default();
        effects.recovered = true;
    }

    /// Whether `model` belongs to one of the account's model groups. A model in none of them
    /// (one the tool's model list didn't name) is held to every group's limits.
    fn in_a_group(&self, model: &str) -> bool {
        self.upstream.values().any(|w| {
            w.group
                .as_ref()
                .is_some_and(|g| g.models.iter().any(|m| m == model))
        })
    }

    /// Whether the window constrains `model`, with every model group in view: a model that
    /// belongs to no group counts against all of them (fail closed).
    pub fn window_applies(&self, w: &UsageWindow, model: Option<&str>) -> bool {
        let model = model.map(str::trim).filter(|m| !m.is_empty());
        match model {
            Some(m) if w.group.is_some() && !self.in_a_group(m) => {
                w.model_scope.as_deref().is_none_or(|s| s == m)
            }
            _ => w.applies_to(model),
        }
    }

    /// The used-up window that puts the whole account out: one that counts for every model
    /// (the one that resets last), or, when every model group is used up, the group window
    /// that comes back first. One group running out leaves the others' models running.
    fn account_out_window(&self) -> Option<&UsageWindow> {
        let reset = |w: &UsageWindow| w.resets_at_ms.unwrap_or(i64::MAX);
        if let Some(w) = self
            .upstream
            .values()
            .filter(|w| w.used_percent >= 100.0 && w.counts_for_every_model())
            .max_by_key(|w| reset(w))
        {
            return Some(w);
        }
        // Each group's used-up window that resets last (`None`: the group has room).
        let mut groups: BTreeMap<&str, Option<&UsageWindow>> = BTreeMap::new();
        for w in self.upstream.values() {
            let Some(g) = &w.group else { continue };
            let slot = groups.entry(g.name.as_str()).or_insert(None);
            if w.used_percent >= 100.0 && slot.is_none_or(|s| reset(w) > reset(s)) {
                *slot = Some(w);
            }
        }
        if groups.is_empty() || groups.values().any(Option::is_none) {
            return None;
        }
        groups.into_values().flatten().min_by_key(|w| reset(w))
    }

    /// A used-up group window that still holds `model` back (its reset has not passed). Group
    /// windows don't set [`Self::hard_block`] unless every group is used up.
    pub fn group_out(&self, model: Option<&str>, now_ms: i64) -> Option<&UsageWindow> {
        self.upstream
            .values()
            .filter(|w| {
                w.group.is_some() && w.used_percent >= 100.0 && self.window_applies(w, model)
            })
            .filter(|w| w.resets_at_ms.is_none_or(|r| r > now_ms))
            .max_by_key(|w| w.resets_at_ms.unwrap_or(i64::MAX))
    }

    fn block_cleared_by(&self, block: &HardBlock, snapshot: &UsageSnapshot) -> bool {
        let by_id = snapshot
            .windows
            .iter()
            .find(|w| block.window_id.as_deref() == Some(w.id.as_str()));
        // A window of the same kind counts only when no window has the block's id, and only
        // one for every model: another group's window of that kind says nothing about it.
        let matching = by_id.or_else(|| {
            snapshot.windows.iter().find(|w| {
                block.kind.is_some()
                    && block.kind == Some(w.kind)
                    && w.model_scope == block.model
                    && w.group.is_none()
            })
        });
        match matching {
            Some(w) => w.used_percent < 100.0,
            // Only an authoritative full snapshot can clear a block it does not mention.
            None => {
                snapshot.full
                    && snapshot
                        .windows
                        .iter()
                        .filter(|w| w.group.is_none() || w.applies_to(block.model.as_deref()))
                        .all(|w| w.used_percent < 100.0)
            }
        }
    }

    /// A short-lived sign-in token lapsed (e.g. Kimi's 15-minute token, renewed only when the
    /// tool itself runs). Unlike a rejected sign-in, the account is fine: keep the last-good
    /// readings, marked stale, until the next successful check.
    pub fn probe_token_lapsed(&mut self, generation: u64, message: &str, now_ms: i64) {
        self.probe_failed(generation, message, now_ms);
        if generation == self.credential_generation {
            self.stale_reason = Some(STALE_SIGN_IN_LAPSED.into());
        }
    }

    /// A failed probe keeps same-generation last-good readings, marked stale.
    pub fn probe_failed(&mut self, generation: u64, message: &str, now_ms: i64) {
        if generation != self.credential_generation {
            return;
        }
        self.stale = true;
        self.stale_reason = None;
        self.last_checked_ms = Some(now_ms.max(self.last_checked_ms.unwrap_or(i64::MIN)));
        self.unavailable = Some(Unavailability::ProbeFailed {
            message: tamma_core::redact::sanitize(message, 512),
        });
    }

    /// Tier 1 unsupported: clear its windows; Tier 2/3 stay active.
    pub fn probe_unsupported(&mut self) {
        self.upstream.clear();
        self.stale = false;
        self.unavailable = Some(Unavailability::Unsupported);
        self.probe_supported = Some(false);
    }

    pub fn auth_required(&mut self) {
        self.upstream.clear();
        self.unavailable = Some(Unavailability::AuthRequired);
    }

    /// Records a verified hard quota error from a turn (D3-4 AC2).
    pub fn record_quota_error(
        &mut self,
        window_id: Option<String>,
        kind: Option<WindowKind>,
        model: Option<String>,
        resets_at_ms: Option<i64>,
        now_ms: i64,
    ) {
        self.hard_block = Some(HardBlock {
            window_id,
            kind,
            model,
            resets_at_ms,
            observed_at_ms: now_ms,
            source: "turn_error".into(),
            recovery_trial_used: false,
            reset_source: Some(if resets_at_ms.is_some() {
                crate::limits::ResetSource::Exact
            } else {
                crate::limits::ResetSource::Unknown
            }),
            last_trial_ms: None,
            manual_pass_for: None,
        });
    }

    /// Counts a classified transient failure. Returns `true` when the circuit opens.
    pub fn record_transient(
        &mut self,
        now_ms: i64,
        threshold: u32,
        window_ms: i64,
        cooldown_ms: i64,
        retry_after_ms: Option<i64>,
    ) -> bool {
        let t = &mut self.transient;
        if t.count == 0 || now_ms - t.first_at_ms > window_ms {
            t.count = 0;
            t.first_at_ms = now_ms;
        }
        t.count += 1;
        if t.count >= threshold.max(1) {
            let cool = cooldown_ms.max(retry_after_ms.unwrap_or(0));
            t.cooldown_until_ms = Some(now_ms + cool);
            t.count = 0;
            return true;
        }
        false
    }

    /// A verified success clears the transient streak.
    pub fn record_success(&mut self) {
        self.transient.count = 0;
    }

    pub fn circuit_open_until(&self, now_ms: i64) -> Option<i64> {
        self.transient.cooldown_until_ms.filter(|u| *u > now_ms)
    }

    /// Until when `model` is set aside on this account because it said it cannot serve it.
    pub fn model_unavailable(&self, model: &str, now_ms: i64) -> Option<i64> {
        self.unavailable_models
            .get(model)
            .copied()
            .filter(|until| *until > now_ms)
    }

    /// Records that this account cannot serve `model` now; marks that ended are dropped.
    pub fn record_model_unavailable(&mut self, model: &str, now_ms: i64) {
        self.unavailable_models.retain(|_, until| *until > now_ms);
        self.unavailable_models
            .insert(model.to_owned(), now_ms + MODEL_UNAVAILABLE_FOR_MS);
    }

    /// Drops observed windows whose reset passed and keeps at most [`MAX_PASSIVE`] (the ones
    /// that reset last).
    pub fn prune_passive(&mut self, now_ms: i64) {
        self.passive
            .retain(|_, w| w.resets_at_ms.is_none_or(|r| r > now_ms));
        self.rejected_windows
            .retain(|_, r| r.resets_at_ms.is_none_or(|t| t > now_ms));
        while self.passive.len() > MAX_PASSIVE {
            let Some(first) = self
                .passive
                .values()
                .min_by_key(|w| w.resets_at_ms.unwrap_or(i64::MIN))
                .map(|w| w.id.clone())
            else {
                break;
            };
            self.passive.remove(&first);
        }
    }

    /// Tier 2: extracts rate-limit windows from response headers.
    pub fn ingest_headers(&mut self, headers: &[(String, String)], now_ms: i64) -> bool {
        let windows = windows_from_headers(headers, now_ms);
        let changed = !windows.is_empty();
        for w in windows {
            self.passive.insert(w.id.clone(), w);
        }
        self.prune_passive(now_ms);
        if changed {
            self.passive_observed_ms = Some(now_ms);
        }
        changed
    }

    /// The stored reset time for a limit error: the named window or a window of the same kind
    /// (as exact as the reading that stored it), else the fullest window when it is nearly used
    /// up (a guess, estimated). Only future times count.
    /// The used-up window (at 100%, reset still ahead) that binds longest, from what the
    /// provider reported: names the window of a limit error that did not say which.
    pub fn used_up_window(&self, now_ms: i64) -> Option<(String, WindowKind)> {
        let from_windows = self
            .upstream
            .values()
            .chain(self.passive.values())
            .filter(|w| {
                w.counts_for_every_model()
                    && w.used_percent >= 100.0
                    && w.resets_at_ms.is_some_and(|r| r > now_ms)
            })
            .map(|w| (w.resets_at_ms.unwrap_or(0), w.id.clone(), w.kind));
        let from_rejections = self
            .rejected_windows
            .values()
            .filter(|r| r.model_scope.is_none() && r.resets_at_ms.is_some_and(|t| t > now_ms))
            .map(|r| (r.resets_at_ms.unwrap_or(0), r.window_id.clone(), r.kind));
        from_windows
            .chain(from_rejections)
            .max_by_key(|(r, _, _)| *r)
            .map(|(_, id, kind)| (id, kind))
    }

    pub fn stored_reset_for(
        &self,
        window_id: Option<&str>,
        kind: Option<WindowKind>,
        now_ms: i64,
    ) -> Option<(i64, crate::limits::ResetSource)> {
        use crate::limits::ResetSource;
        let windows: Vec<&UsageWindow> = self
            .upstream
            .values()
            .chain(self.passive.values())
            .filter(|w| w.resets_at_ms.is_some_and(|r| r > now_ms))
            .collect();
        let exact = |w: &UsageWindow| {
            let src = if w.provenance == Provenance::LocalPlanLimit {
                ResetSource::Estimated
            } else {
                ResetSource::Exact
            };
            w.resets_at_ms.map(|r| (r, src))
        };
        if let Some(id) = window_id {
            if let Some(w) = windows.iter().find(|w| w.id == id) {
                return exact(w);
            }
            if let Some(r) = self
                .rejected_windows
                .get(id)
                .and_then(|r| r.resets_at_ms)
                .filter(|t| *t > now_ms)
            {
                return Some((r, ResetSource::Exact));
            }
        }
        if let Some(k) = kind.filter(|k| !matches!(k, WindowKind::Other | WindowKind::Custom)) {
            if let Some(w) = windows
                .iter()
                .find(|w| w.counts_for_every_model() && w.kind == k)
            {
                return exact(w);
            }
            if let Some(r) = self
                .rejected_windows
                .values()
                .find(|r| r.model_scope.is_none() && r.kind == k)
                .and_then(|r| r.resets_at_ms)
                .filter(|t| *t > now_ms)
            {
                return Some((r, ResetSource::Exact));
            }
        }
        windows
            .into_iter()
            .filter(|w| w.counts_for_every_model() && w.used_percent >= crate::limits::NEAR_PCT)
            .max_by(|a, b| a.used_percent.total_cmp(&b.used_percent))
            .and_then(|w| w.resets_at_ms)
            .map(|r| (r, ResetSource::Estimated))
    }

    /// Rate-limit state a tool reported while a turn ran (Claude's `rate_limit_event`, Codex's
    /// rate-limit snapshots, ACP quota notes). A window the quiet usage read also reports is
    /// refreshed in place; others are kept as observed windows. A rejected event without a
    /// reported utilization is kept in [`Self::rejected_windows`] without inventing `100%`.
    pub fn observe_rate_limits(&mut self, seen: &[crate::driver::ObservedRateLimit], now_ms: i64) {
        for o in seen {
            let id = o.window_id.clone().unwrap_or_else(|| "observed".into());
            if id.is_empty() || id.len() > 64 || id.chars().any(char::is_control) {
                continue;
            }
            let rejected = o.status.eq_ignore_ascii_case("rejected");
            let model_scope =
                crate::probers::claude_weekly_scope_from_window_id(&id).map(str::to_owned);
            let lc = id.to_ascii_lowercase();
            let (kind, mins) = if model_scope.is_some() {
                (WindowKind::Weekly, Some(10_080))
            } else if lc.contains("five") || lc.contains("5h") || lc == "session" {
                (WindowKind::Session, Some(300))
            } else if lc.contains("week") || lc.contains("seven") {
                (WindowKind::Weekly, Some(10_080))
            } else if lc.contains("month") {
                (WindowKind::Monthly, Some(43_200))
            } else if lc.contains("day") || lc.contains("daily") {
                (WindowKind::Daily, Some(1_440))
            } else {
                (WindowKind::Other, None)
            };
            let used = o
                .utilization
                .filter(|u| u.is_finite())
                .map(|u| (u * 100.0).clamp(0.0, 100.0));
            if rejected {
                self.rejected_windows.insert(
                    id.clone(),
                    ObservedRejection {
                        window_id: id.clone(),
                        kind,
                        model_scope: model_scope.clone(),
                        resets_at_ms: o.resets_at_ms,
                        observed_at_ms: now_ms,
                    },
                );
                if used.is_none() {
                    // Never invent a 100% reading; only refresh reset time on an existing window.
                    if let (Some(w), Some(resets)) = (self.upstream.get_mut(&id), o.resets_at_ms) {
                        w.resets_at_ms = Some(resets);
                    }
                    continue;
                }
            } else if used.is_some_and(|u| u < 100.0) || o.status.eq_ignore_ascii_case("allowed") {
                self.rejected_windows.remove(&id);
            }
            let Some(used) = used else { continue };
            if let Some(w) = self.upstream.get_mut(&id) {
                w.used_percent = used;
                if o.resets_at_ms.is_some() {
                    w.resets_at_ms = o.resets_at_ms;
                }
                continue;
            }
            let label = match model_scope.as_deref() {
                Some(scope) => crate::probers::claude_weekly_label(scope),
                None => format!("Observed ({id})"),
            };
            self.passive.insert(
                id.clone(),
                UsageWindow {
                    label,
                    id,
                    kind,
                    used_percent: used,
                    resets_at_ms: o.resets_at_ms,
                    window_duration_mins: mins,
                    model_scope,
                    group: None,
                    provenance: Provenance::PassiveTelemetry,
                },
            );
        }
        self.prune_passive(now_ms);
        if !seen.is_empty() {
            self.passive_observed_ms = Some(now_ms);
        }
    }

    /// Records one completed turn for Tier-3 plan limits (bounded retention).
    pub fn record_sample(&mut self, sample: UsageSample) {
        self.samples.push(sample);
        let floor = sample.at_ms - SAMPLE_RETENTION_MS;
        self.samples.retain(|s| s.at_ms >= floor);
        if self.samples.len() > MAX_SAMPLES {
            let excess = self.samples.len() - MAX_SAMPLES;
            self.samples.drain(..excess);
        }
    }

    /// Tier 3: evaluates plan caps against local samples. Returns `(window, used, cap)`.
    pub fn plan_windows(&self, limits: &[PlanLimit], now_ms: i64) -> Vec<(UsageWindow, u64, u64)> {
        limits
            .iter()
            .map(|l| {
                let span = i64::from(l.period.minutes()) * 60_000;
                let from = now_ms - span;
                let in_window = self
                    .samples
                    .iter()
                    .filter(|s| s.at_ms > from && s.at_ms <= now_ms);
                let used: u64 = match l.unit {
                    PlanUnit::Tokens => in_window.map(|s| s.tokens).sum(),
                    PlanUnit::Requests => in_window.map(|s| s.requests).sum(),
                    PlanUnit::UsdMicros => in_window
                        .map(|s| u64::try_from(s.cost_micros.max(0)).unwrap_or(0))
                        .sum(),
                };
                let oldest = self
                    .samples
                    .iter()
                    .filter(|s| s.at_ms > from && s.at_ms <= now_ms)
                    .map(|s| s.at_ms)
                    .min();
                let pct = (used as f64 / l.cap as f64 * 100.0).clamp(0.0, 100.0);
                (
                    UsageWindow {
                        id: format!("plan:{}", l.id),
                        kind: l.period.kind(),
                        label: format!("Plan cap ({})", l.unit.label()),
                        used_percent: pct,
                        resets_at_ms: oldest.map(|o| o + span),
                        window_duration_mins: Some(l.period.minutes()),
                        model_scope: None,
                        group: None,
                        provenance: Provenance::LocalPlanLimit,
                    },
                    used,
                    l.cap,
                )
            })
            .collect()
    }

    /// Every active window across the three tiers.
    pub fn all_windows(&self, limits: &[PlanLimit], now_ms: i64) -> Vec<UsageWindow> {
        let mut out: Vec<UsageWindow> = self.upstream.values().cloned().collect();
        out.extend(self.passive.values().cloned());
        out.extend(
            self.plan_windows(limits, now_ms)
                .into_iter()
                .map(|(w, _, _)| w),
        );
        out
    }

    /// Highest used share among windows constraining `model`; `None` = unknown.
    pub fn max_pct(&self, limits: &[PlanLimit], model: Option<&str>, now_ms: i64) -> Option<f64> {
        self.all_windows(limits, now_ms)
            .iter()
            .filter(|w| self.window_applies(w, model))
            // A window past its reset says nothing about now (local plan caps roll by samples).
            .filter(|w| {
                w.provenance == Provenance::LocalPlanLimit
                    || w.resets_at_ms.is_none_or(|r| r > now_ms)
            })
            .map(|w| w.used_percent)
            .fold(None, |acc: Option<f64>, p| {
                Some(acc.map_or(p, |a| a.max(p)))
            })
    }

    /// Whether a hard block constrains `model`.
    pub fn blocks(&self, model: Option<&str>) -> Option<&HardBlock> {
        let model = model.map(str::trim).filter(|m| !m.is_empty());
        self.hard_block
            .as_ref()
            .filter(|b| match (&b.model, model) {
                (None, _) => true,
                (Some(bm), Some(m)) => model_scope_matches(bm, m),
                (Some(_), None) => true,
            })
    }

    /// Dashboard meters: `(live, passive, plan_cap)`.
    pub fn meters(
        &self,
        limits: &[PlanLimit],
        now_ms: i64,
    ) -> (Meter, Meter, Option<(u64, u64, &'static str)>) {
        let top = |ws: Vec<&UsageWindow>, observed: Option<i64>| {
            ws.into_iter()
                .max_by(|a, b| a.used_percent.total_cmp(&b.used_percent))
                .map(|w| Meter {
                    pct: Some(w.used_percent),
                    resets_at: w.resets_at_ms,
                    observed_at: observed,
                })
                .unwrap_or_default()
        };
        let mut live = top(
            self.upstream
                .values()
                .filter(|w| w.model_scope.is_none())
                .collect(),
            self.last_success_ms,
        );
        if let Some(b) = self.hard_block.as_ref().filter(|b| b.model.is_none()) {
            let pct = if b.source == "upstream_probe" {
                Some(100.0)
            } else {
                b.window_id
                    .as_ref()
                    .and_then(|id| self.upstream.get(id))
                    .map(|w| w.used_percent)
                    .or(live.pct)
            };
            live = Meter {
                pct,
                resets_at: b.resets_at_ms.or(live.resets_at),
                observed_at: Some(b.observed_at_ms),
            };
        }
        let plans = self.plan_windows(limits, now_ms);
        let mut passive_ws: Vec<&UsageWindow> = self.passive.values().collect();
        passive_ws.extend(plans.iter().map(|(w, _, _)| w));
        let observed = self
            .passive_observed_ms
            .or(self.samples.last().map(|s| s.at_ms));
        let passive = top(passive_ws, observed);
        let cap = limits.first().and_then(|l| {
            plans
                .first()
                .map(|(_, used, cap)| (*used, *cap, l.unit.label()))
        });
        (live, passive, cap)
    }
}

/// Parses `retry-after`/reset header values: seconds, Go-style durations (`1m30s`, `250ms`) or
/// RFC 3339 instants.
pub fn parse_reset(raw: &str, now_ms: i64) -> Option<i64> {
    let raw = raw.trim();
    if let Ok(secs) = raw.parse::<f64>() {
        // Large values are epochs (`x-ratelimit-reset: 1764650365`), not offsets.
        return (secs.is_finite() && secs >= 0.0).then(|| {
            if secs >= 1e12 {
                secs as i64
            } else if secs >= 1e9 {
                (secs * 1000.0) as i64
            } else {
                now_ms + (secs * 1000.0) as i64
            }
        });
    }
    if let Ok(t) = time::OffsetDateTime::parse(raw, &time::format_description::well_known::Rfc3339)
    {
        return i64::try_from(t.unix_timestamp_nanos() / 1_000_000).ok();
    }
    let mut total_ms = 0f64;
    let mut num = String::new();
    let mut chars = raw.chars().peekable();
    let mut any = false;
    while let Some(c) = chars.next() {
        if c.is_ascii_digit() || c == '.' {
            num.push(c);
            continue;
        }
        let value: f64 = num.parse().ok()?;
        num.clear();
        let unit_ms = match c {
            'h' => 3_600_000.0,
            'm' if chars.peek() == Some(&'s') => {
                chars.next();
                1.0
            }
            'm' => 60_000.0,
            's' => 1_000.0,
            _ => return None,
        };
        total_ms += value * unit_ms;
        any = true;
    }
    if !num.is_empty() || !any {
        return None;
    }
    Some(now_ms + total_ms as i64)
}

/// Non-intrusive poll scheduler (D3-3 AC3): one in-flight probe per account, a global cap,
/// exponential backoff honoring `Retry-After`, and a bounded refresh near known resets. It
/// never assumes new capacity — it only decides *when* to look.
#[derive(Debug, Clone)]
pub struct ProbeScheduler {
    pub base_interval_ms: i64,
    pub max_backoff_ms: i64,
    pub reset_grace_ms: i64,
    pub max_in_flight: usize,
    entries: BTreeMap<String, SchedEntry>,
}

#[derive(Debug, Clone, Default)]
struct SchedEntry {
    next_due_ms: i64,
    in_flight: bool,
    failures: u32,
    paused: bool,
}

impl ProbeScheduler {
    pub fn new(base_interval_ms: i64, max_in_flight: usize) -> Self {
        ProbeScheduler {
            base_interval_ms,
            max_backoff_ms: base_interval_ms * 16,
            reset_grace_ms: 30_000,
            max_in_flight: max_in_flight.max(1),
            entries: BTreeMap::new(),
        }
    }

    pub fn track(&mut self, id: &str, now_ms: i64) {
        self.entries.entry(id.to_owned()).or_insert(SchedEntry {
            next_due_ms: now_ms,
            ..SchedEntry::default()
        });
    }

    pub fn set_paused(&mut self, id: &str, paused: bool) {
        if let Some(e) = self.entries.get_mut(id) {
            e.paused = paused;
        }
    }

    /// Claims due probes (marks them in flight), respecting the global cap.
    pub fn claim_due(&mut self, now_ms: i64) -> Vec<String> {
        let mut busy = self.entries.values().filter(|e| e.in_flight).count();
        let mut out = Vec::new();
        for (id, e) in &mut self.entries {
            if busy >= self.max_in_flight {
                break;
            }
            if !e.in_flight && !e.paused && e.next_due_ms <= now_ms {
                e.in_flight = true;
                busy += 1;
                out.push(id.clone());
            }
        }
        out
    }

    /// Coalesces a manual refresh: due now unless already in flight. Returns whether queued.
    pub fn request_refresh(&mut self, id: &str, now_ms: i64) -> bool {
        match self.entries.get_mut(id) {
            Some(e) if !e.in_flight => {
                e.next_due_ms = now_ms;
                true
            }
            _ => false,
        }
    }

    /// Completes a successful probe; refreshes shortly after the earliest known reset.
    pub fn complete_ok(&mut self, id: &str, now_ms: i64, resets: &[i64]) {
        let base = self.base_interval_ms + jitter(id, self.base_interval_ms / 10);
        let grace = self.reset_grace_ms;
        if let Some(e) = self.entries.get_mut(id) {
            e.in_flight = false;
            e.failures = 0;
            let mut next = now_ms + base;
            if let Some(r) = resets.iter().filter(|r| **r > now_ms).min() {
                next = next.min(r + grace);
            }
            e.next_due_ms = next;
        }
    }

    /// Completes a failed probe with exponential backoff (at least `retry_after_ms`).
    pub fn complete_err(&mut self, id: &str, now_ms: i64, retry_after_ms: Option<i64>) {
        let (base, max) = (self.base_interval_ms, self.max_backoff_ms);
        if let Some(e) = self.entries.get_mut(id) {
            e.in_flight = false;
            e.failures = e.failures.saturating_add(1);
            let exp = base.saturating_mul(1i64 << e.failures.min(16)).min(max);
            e.next_due_ms = now_ms + exp.max(retry_after_ms.unwrap_or(0));
        }
    }

    pub fn next_due(&self, id: &str) -> Option<i64> {
        self.entries.get(id).map(|e| e.next_due_ms)
    }
}

/// Deterministic per-account jitter in `[0, spread)`.
fn jitter(id: &str, spread: i64) -> i64 {
    if spread <= 0 {
        return 0;
    }
    let h = id.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    });
    i64::try_from(h % u64::try_from(spread).unwrap_or(1)).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(id: &str, kind: WindowKind, pct: f64) -> UsageWindow {
        UsageWindow {
            id: id.into(),
            kind,
            label: String::new(),
            used_percent: pct,
            resets_at_ms: Some(10_000),
            window_duration_mins: None,
            model_scope: None,
            group: None,
            provenance: Provenance::UpstreamProbe,
        }
    }

    /// A model group's window: `models` share it.
    fn gw(id: &str, group: &str, models: &[&str], pct: f64, resets: i64) -> UsageWindow {
        UsageWindow {
            group: Some(WindowGroup {
                name: group.into(),
                models: models.iter().map(|m| (*m).to_owned()).collect(),
            }),
            resets_at_ms: Some(resets),
            ..w(id, WindowKind::Session, pct)
        }
    }

    /// A model the groups don't name is held to the most restrictive one (fail closed).
    #[test]
    fn a_model_in_no_group_counts_against_every_group() {
        let mut u = UsageState::new(1);
        let reading = vec![
            gw("g", "Gemini", &["gem"], 100.0, 50_000),
            gw("o", "Other", &["gpt"], 30.0, 60_000),
        ];
        u.apply_probe(snap(1_000, true, reading), 1).unwrap();
        assert!(u.hard_block.is_none(), "one group still has room");
        assert_eq!(
            u.group_out(Some("gem"), 2_000).map(|w| w.id.as_str()),
            Some("g")
        );
        assert!(u.group_out(Some("gpt"), 2_000).is_none());
        assert_eq!(u.max_pct(&[], Some("gpt"), 2_000), Some(30.0));
        // `new-model` is in no group: out while any group is, at the highest share.
        assert_eq!(
            u.group_out(Some("new-model"), 2_000).map(|w| w.id.as_str()),
            Some("g")
        );
        assert_eq!(u.max_pct(&[], Some("new-model"), 2_000), Some(100.0));
        assert!(u.group_out(None, 2_000).is_some());
    }

    /// (A) A limit error from a turn blocks the whole account; the next full reading by group
    /// shows one group with room, so only the used-up group's models stay held back.
    #[test]
    fn a_reading_by_group_replaces_a_turn_errors_whole_account_block() {
        let mut u = UsageState::new(1);
        u.record_quota_error(None, None, None, Some(90_000), 1_000);
        let reading = vec![
            gw("g", "Gemini", &["gem"], 100.0, 50_000),
            gw("o", "Other", &["gpt"], 10.0, 60_000),
        ];
        let (_, fx) = u.apply_probe(snap(2_000, true, reading), 1).unwrap();
        assert!(fx.recovered);
        assert!(u.hard_block.is_none());
        assert!(u.blocks(Some("gpt")).is_none());
        assert!(u.group_out(Some("gpt"), 3_000).is_none());
        assert!(u.group_out(Some("gem"), 3_000).is_some());
    }

    /// (B) Every group used up blocks the account until the first comes back. When another
    /// group recovers first, the block goes; the still-used-up group holds back its models.
    #[test]
    fn a_whole_account_block_ends_when_any_group_has_room() {
        let mut u = UsageState::new(1);
        let both = vec![
            gw("g", "Gemini", &["gem"], 100.0, 50_000),
            gw("o", "Other", &["gpt"], 100.0, 60_000),
        ];
        let (_, fx) = u.apply_probe(snap(1_000, true, both), 1).unwrap();
        assert!(fx.newly_exhausted);
        let b = u.hard_block.as_ref().unwrap();
        assert_eq!(b.window_id.as_deref(), Some("g"), "the first group back");
        assert_eq!(b.resets_at_ms, Some(50_000));
        assert_eq!(b.model, None);

        // Still both out, with a later reset for Gemini: the block follows the reading.
        let later = vec![
            gw("g", "Gemini", &["gem"], 100.0, 70_000),
            gw("o", "Other", &["gpt"], 100.0, 60_000),
        ];
        u.apply_probe(snap(2_000, true, later), 1).unwrap();
        let b = u.hard_block.as_ref().unwrap();
        assert_eq!(b.window_id.as_deref(), Some("o"));
        assert_eq!(b.resets_at_ms, Some(60_000));

        // The other group recovers first (Gemini, the block's first window, is still out).
        let other_back = vec![
            gw("g", "Gemini", &["gem"], 100.0, 70_000),
            gw("o", "Other", &["gpt"], 0.0, 99_000),
        ];
        let (_, fx) = u.apply_probe(snap(3_000, true, other_back), 1).unwrap();
        assert!(fx.recovered);
        assert!(u.hard_block.is_none());
        assert!(u.group_out(Some("gpt"), 4_000).is_none());
        assert!(u.group_out(Some("gem"), 4_000).is_some());
    }

    fn snap(at: i64, full: bool, windows: Vec<UsageWindow>) -> UsageSnapshot {
        UsageSnapshot {
            checked_at_ms: at,
            full,
            windows,
            reset_credits: vec![],
            zero_spend_cap: None,
            source: Provenance::UpstreamProbe,
            runtime: None,
            renewal: None,
        }
    }

    #[test]
    fn usage_contract_and_scope_matrix() {
        let mut bad = w("weekly", WindowKind::Weekly, 101.0);
        assert!(bad.validate().is_err());
        bad.used_percent = f64::NAN;
        assert!(bad.validate().is_err());
        let mut scoped = w("weekly-opus", WindowKind::Weekly, 80.0);
        scoped.model_scope = Some("opus".into());
        let mut s = UsageState::new(1);
        let mut snapshot = snap(
            1,
            true,
            vec![w("session", WindowKind::Session, 20.0), scoped],
        );
        snapshot.zero_spend_cap = Some(true);
        s.apply_probe(snapshot, 1).unwrap();
        assert_eq!(s.max_pct(&[], Some("opus"), 1), Some(80.0));
        assert_eq!(s.max_pct(&[], Some("sonnet"), 1), Some(20.0));
        assert_eq!(s.zero_spend_cap, Some(true));
        let json: serde_json::Value =
            serde_json::from_str(r#"{"id":"m","kind":"monthly","used_percent":5}"#).unwrap();
        let parsed: UsageWindow = serde_json::from_value(json).unwrap();
        assert_eq!(
            parsed.resets_at_ms, None,
            "missing reset instant is allowed"
        );
    }

    #[test]
    fn lapsed_sign_in_keeps_last_good_readings_stale_with_renewal() {
        let mut s = UsageState::new(1);
        let mut first = snap(10, true, vec![w("weekly", WindowKind::Weekly, 40.0)]);
        first.renewal = Some(PlanRenewal {
            at_ms: 99,
            kind: "renews".into(),
            source: "reported".into(),
        });
        s.apply_probe(first, 1).unwrap();
        s.probe_token_lapsed(1, "sign-in token lapsed: Kimi renews it", 20);
        assert!(s.stale);
        assert_eq!(s.stale_reason.as_deref(), Some(STALE_SIGN_IN_LAPSED));
        assert_eq!(s.upstream["weekly"].used_percent, 40.0, "last-good kept");
        assert_eq!(s.renewal.as_ref().map(|r| r.at_ms), Some(99));
        // The next good reading clears it; an ordinary failure has no lapsed reason.
        s.apply_probe(
            snap(30, true, vec![w("weekly", WindowKind::Weekly, 45.0)]),
            1,
        )
        .unwrap();
        assert!(!s.stale);
        assert_eq!(s.stale_reason, None);
        assert_eq!(
            s.renewal.as_ref().map(|r| r.at_ms),
            Some(99),
            "kept until replaced"
        );
        s.probe_failed(1, "timeout", 40);
        assert!(s.stale);
        assert_eq!(s.stale_reason, None);
    }

    #[test]
    fn observation_merge_and_generation() {
        let mut s = UsageState::new(1);
        s.apply_probe(
            snap(
                10,
                true,
                vec![
                    w("session", WindowKind::Session, 10.0),
                    w("weekly", WindowKind::Weekly, 40.0),
                ],
            ),
            1,
        )
        .unwrap();
        // Sparse merge by id.
        s.apply_probe(
            snap(20, false, vec![w("weekly", WindowKind::Weekly, 50.0)]),
            1,
        )
        .unwrap();
        assert_eq!(s.upstream.len(), 2);
        assert_eq!(s.upstream["weekly"].used_percent, 50.0);
        // Out-of-order sample is rejected.
        let (r, _) = s
            .apply_probe(
                snap(15, true, vec![w("weekly", WindowKind::Weekly, 1.0)]),
                1,
            )
            .unwrap();
        assert_eq!(r, ProbeApply::RejectedOutOfOrder);
        // Failure keeps last-good, marked stale.
        s.probe_failed(1, "timeout token=abc123", 30);
        assert!(s.stale);
        assert_eq!(s.upstream.len(), 2);
        // Old generation rejected after re-auth, which cleared readings.
        s.reauth(2);
        assert!(s.upstream.is_empty());
        let (r, _) = s
            .apply_probe(
                snap(40, true, vec![w("weekly", WindowKind::Weekly, 1.0)]),
                1,
            )
            .unwrap();
        assert_eq!(r, ProbeApply::RejectedStaleGeneration);
        // Empty full snapshot clears bars.
        s.apply_probe(
            snap(50, true, vec![w("weekly", WindowKind::Weekly, 1.0)]),
            2,
        )
        .unwrap();
        s.apply_probe(snap(60, true, vec![]), 2).unwrap();
        assert!(s.upstream.is_empty());
        // Unsupported clears Tier 1 but keeps Tier 2.
        s.ingest_headers(
            &[
                ("x-ratelimit-limit-requests".into(), "100".into()),
                ("x-ratelimit-remaining-requests".into(), "25".into()),
                ("x-ratelimit-reset-requests".into(), "1m30s".into()),
            ],
            1_000,
        );
        s.probe_unsupported();
        assert_eq!(s.passive["passive:requests"].used_percent, 75.0);
        assert_eq!(s.passive["passive:requests"].resets_at_ms, Some(91_000));
        assert_eq!(s.max_pct(&[], None, 1_000), Some(75.0));
    }

    #[test]
    fn hard_block_needs_verified_recovery() {
        let mut s = UsageState::new(1);
        s.record_quota_error(
            Some("weekly".into()),
            Some(WindowKind::Weekly),
            None,
            Some(5_000),
            100,
        );
        assert!(s.blocks(None).is_some());
        // Sparse probe without the window does not clear it.
        let (_, e) = s
            .apply_probe(
                snap(200, false, vec![w("session", WindowKind::Session, 5.0)]),
                1,
            )
            .unwrap();
        assert!(!e.recovered);
        assert!(s.blocks(None).is_some());
        // Still exhausted.
        let (_, e) = s
            .apply_probe(
                snap(300, true, vec![w("weekly", WindowKind::Weekly, 100.0)]),
                1,
            )
            .unwrap();
        assert!(!e.recovered);
        // Verified recovery.
        let (_, e) = s
            .apply_probe(
                snap(400, true, vec![w("weekly", WindowKind::Weekly, 3.0)]),
                1,
            )
            .unwrap();
        assert!(e.recovered);
        assert!(s.blocks(None).is_none());
        // A probe at 100% creates a block by itself.
        let (_, e) = s
            .apply_probe(
                snap(500, true, vec![w("weekly", WindowKind::Weekly, 100.0)]),
                1,
            )
            .unwrap();
        assert!(e.newly_exhausted);
    }

    #[test]
    fn transient_circuit_and_plan_limits() {
        let mut s = UsageState::new(1);
        assert!(!s.record_transient(0, 3, 300_000, 60_000, None));
        assert!(!s.record_transient(1_000, 3, 300_000, 60_000, None));
        assert!(s.record_transient(2_000, 3, 300_000, 60_000, Some(120_000)));
        assert_eq!(s.circuit_open_until(2_500), Some(122_000));
        // Streak outside the window restarts.
        let mut s2 = UsageState::new(1);
        s2.record_transient(0, 3, 1_000, 60_000, None);
        s2.record_transient(10, 3, 1_000, 60_000, None);
        assert!(!s2.record_transient(5_000, 3, 1_000, 60_000, None));

        let limits = vec![PlanLimit {
            id: "5h-tokens".into(),
            period: PlanPeriod::FiveHour,
            unit: PlanUnit::Tokens,
            cap: 1_000,
        }];
        s.record_sample(UsageSample {
            at_ms: 1_000,
            tokens: 300,
            requests: 1,
            cost_micros: 0,
        });
        s.record_sample(UsageSample {
            at_ms: 2_000,
            tokens: 200,
            requests: 1,
            cost_micros: 0,
        });
        let pw = s.plan_windows(&limits, 3_000);
        assert_eq!(pw[0].1, 500);
        assert_eq!(pw[0].0.used_percent, 50.0);
        assert_eq!(pw[0].0.provenance, Provenance::LocalPlanLimit);
        // Samples age out of the rolling window.
        let later = 1_000 + 300 * 60_000 + 1;
        assert_eq!(s.plan_windows(&limits, later)[0].1, 200);
    }

    #[test]
    fn poll_backoff_and_reset_clock() {
        let mut p = ProbeScheduler::new(60_000, 1);
        p.track("a", 0);
        p.track("b", 0);
        let first = p.claim_due(0);
        assert_eq!(first.len(), 1, "global cap");
        assert!(p.claim_due(0).is_empty(), "one in flight");
        assert!(
            !p.request_refresh(&first[0], 0),
            "in-flight refresh coalesces"
        );
        p.complete_ok(&first[0], 0, &[10_000]);
        assert_eq!(p.next_due(&first[0]), Some(40_000), "refresh near reset");
        let second = p.claim_due(0);
        assert_eq!(second.len(), 1);
        p.complete_err(&second[0], 0, Some(500_000));
        assert_eq!(p.next_due(&second[0]), Some(500_000), "Retry-After honored");
        p.set_paused("a", true);
        assert!(p.claim_due(1_000_000).iter().all(|id| id != "a"));
        assert_eq!(parse_reset("250ms", 0), Some(250));
        assert_eq!(parse_reset("2", 0), Some(2_000));
        assert_eq!(parse_reset("bogus", 0), None);
    }

    #[test]
    fn opus_exhaustion_does_not_hard_block_account_or_sonnet() {
        let mut s = UsageState::new(1);
        let mut opus = w("weekly:opus", WindowKind::Weekly, 100.0);
        opus.model_scope = Some("opus".into());
        opus.resets_at_ms = Some(50_000);
        let mut sonnet = w("weekly:sonnet", WindowKind::Weekly, 20.0);
        sonnet.model_scope = Some("sonnet".into());
        sonnet.resets_at_ms = Some(50_000);
        let mut weekly = w("weekly", WindowKind::Weekly, 45.0);
        weekly.resets_at_ms = Some(50_000);

        let (_, fx) = s
            .apply_probe(snap(1_000, false, vec![weekly, opus, sonnet]), 1)
            .unwrap();
        // Model-scoped Opus exhaustion must NEVER create a whole-account hard block.
        assert!(s.hard_block.is_none());
        assert!(!fx.newly_exhausted);
        let st = crate::limits::status(&s, &[], 2_000);
        assert_eq!(st.state, crate::limits::LimitState::Ok);

        // Model-scoped hard block matches full Claude model IDs in its family, not other models.
        s.record_quota_error(
            Some("weekly:opus".into()),
            Some(WindowKind::Weekly),
            Some("opus".into()),
            Some(60_000),
            2_000,
        );
        assert!(s.blocks(Some("claude-opus-4-6")).is_some());
        assert!(s.blocks(Some("claude-sonnet-4-6")).is_none());
        // Account-wide limit status and live meter stay unaffected by an Opus-only block.
        assert_eq!(
            crate::limits::status(&s, &[], 3_000).state,
            crate::limits::LimitState::Ok
        );
        let (live, _, _) = s.meters(&[], 3_000);
        assert_eq!(live.pct, Some(45.0));
    }

    #[test]
    fn whole_account_rejection_plus_quota_error_without_utilization_never_invents_percent() {
        let mut s = UsageState::new(1);
        s.observe_rate_limits(
            &[crate::driver::ObservedRateLimit {
                status: "rejected".into(),
                window_id: Some("weekly".into()),
                resets_at_ms: Some(90_000),
                utilization: None,
            }],
            1_000,
        );
        s.record_quota_error(
            Some("weekly".into()),
            Some(WindowKind::Weekly),
            None,
            Some(90_000),
            1_000,
        );
        let st = crate::limits::status(&s, &[], 2_000);
        assert_eq!(st.state, crate::limits::LimitState::Out);
        assert_eq!(st.used_pct, None);
        assert_eq!(st.resets_at_ms, Some(90_000));
        let (live, _, _) = s.meters(&[], 2_000);
        assert_eq!(live.pct, None);
    }

    #[test]
    fn rejected_model_event_without_utilization_preserves_scope_and_never_invents_percent() {
        let mut s = UsageState::new(1);
        s.observe_rate_limits(
            &[crate::driver::ObservedRateLimit {
                status: "rejected".into(),
                window_id: Some("weekly:opus".into()),
                resets_at_ms: Some(90_000),
                utilization: None,
            }],
            1_000,
        );
        // Never invent a 100% passive window when the CLI gave no utilization number.
        assert!(!s.passive.contains_key("weekly:opus"));
        let rej = s.rejected_windows.get("weekly:opus").unwrap();
        assert_eq!(rej.model_scope.as_deref(), Some("opus"));
        assert_eq!(rej.kind, WindowKind::Weekly);
        assert_eq!(rej.resets_at_ms, Some(90_000));
        // Whole-account status is NOT marked Out by an Opus-only rejection.
        assert_eq!(
            crate::limits::status(&s, &[], 2_000).state,
            crate::limits::LimitState::Unknown
        );

        // An observed per-model event WITH utilization preserves `model_scope` and label.
        s.observe_rate_limits(
            &[crate::driver::ObservedRateLimit {
                status: "allowed_warning".into(),
                window_id: Some("weekly:sonnet".into()),
                resets_at_ms: Some(95_000),
                utilization: Some(0.84),
            }],
            2_000,
        );
        let sonnet = s.passive.get("weekly:sonnet").unwrap();
        assert_eq!(sonnet.model_scope.as_deref(), Some("sonnet"));
        assert_eq!(sonnet.label, "Sonnet weekly");
        assert!((sonnet.used_percent - 84.0).abs() < 1e-6);
    }
}
