//! Ordered provider chains, compatible model tiers and candidate eligibility (D3-4).
//!
//! A [`ProviderChain`] is an ordered list of `(instance, model)` entries for a scope (project,
//! role, task type, phase). The most specific matching chain wins:
//! project+role+phase → project+role → … → global default (see [`ChainScope::specificity`]).
//! Each chain carries a [`SwitchPolicy`]: the automatic-switch mode, a preemptive threshold,
//! and return on recovery. Switching subscriptions within one company requires real exhaustion.
//!
//! [`evaluate`] is pure: given an [`Oracle`] over registry/usage/budget state it returns one
//! [`CandidateDecision`] per entry with every exclusion reason, so a selection episode is fully
//! explainable and replayable.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::HubError;
use crate::ids::Billing;
use crate::registry::{InstanceState, ProviderInstance, Registry};
use crate::usage::{PlanLimit, UsageState};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwitchMode {
    /// Automatically switch only to entries in the same compatible model tier.
    #[default]
    AutoWithinTier,
    /// Automatically switch to any eligible entry in the chain.
    AutoAnyInChain,
    /// Suspend and propose the next candidate for explicit approval.
    AskBeforeSwitch,
    /// Never switch automatically.
    PinNeverSwitch,
}

fn d_threshold() -> f64 {
    95.0
}
fn d_true() -> bool {
    true
}
fn d_trip() -> u32 {
    3
}
fn d_window() -> u64 {
    300
}
fn d_cooldown() -> u64 {
    300
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RoleModels {
    pub allow: Vec<String>,
    pub deny: Vec<String>,
}

impl RoleModels {
    pub(crate) fn permits(&self, instance: &ProviderInstance, model: &str) -> bool {
        let vendor = instance.driver.vendor();
        let provider = instance.driver.display_provider();
        let matches = |rule: &String| {
            let (base, account) = rule
                .split_once('#')
                .map_or((rule.as_str(), None), |(b, a)| (b, Some(a)));
            if let Some(id) = account.and_then(|id| id.strip_suffix("#default")) {
                return id.eq_ignore_ascii_case(instance.instance_id.as_str())
                    && instance.default_model.as_deref() == Some(model)
                    && [vendor.as_str(), provider.as_str()]
                        .iter()
                        .any(|p| base.strip_suffix("/default") == Some(*p));
            }
            if account.is_some_and(|id| !id.eq_ignore_ascii_case(instance.instance_id.as_str())) {
                return false;
            }
            for prefix in [&vendor, &provider] {
                if base == prefix
                    || base.strip_prefix(prefix).and_then(|s| s.strip_prefix('/')) == Some(model)
                {
                    return true;
                }
            }
            model.contains('/')
                && (base == model || model.split_once('/').is_some_and(|(p, _)| base == p))
        };
        // An opaque CLI default cannot establish eligibility for a model-specific policy.
        if model.is_empty() && self.allow.iter().chain(&self.deny).any(|r| r.contains('/')) {
            return false;
        }
        !self.deny.iter().any(matches) && (self.allow.is_empty() || self.allow.iter().any(matches))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SwitchPolicy {
    #[serde(default)]
    pub mode: SwitchMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_models: Option<RoleModels>,
    /// Preemptively leave an account at or above this used share.
    #[serde(default = "d_threshold")]
    pub preemptive_threshold_pct: f64,
    /// Return to the higher-priority entry at the next safe boundary after verified recovery.
    #[serde(default = "d_true")]
    pub auto_return_on_recovery: bool,
    #[serde(default = "d_trip")]
    pub transient_failures_to_trip: u32,
    #[serde(default = "d_window")]
    pub transient_window_secs: u64,
    #[serde(default = "d_cooldown")]
    pub cooldown_secs: u64,
}

impl Default for SwitchPolicy {
    fn default() -> Self {
        SwitchPolicy {
            mode: SwitchMode::default(),
            role_models: None,
            preemptive_threshold_pct: d_threshold(),
            auto_return_on_recovery: true,
            transient_failures_to_trip: d_trip(),
            transient_window_secs: d_window(),
            cooldown_secs: d_cooldown(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChainScope {
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub task_type: Option<String>,
    #[serde(default)]
    pub phase: Option<String>,
}

impl ChainScope {
    /// Precedence weight: project (8) > role (4) > task type (2) > phase (1).
    pub fn specificity(&self) -> u8 {
        u8::from(self.project.is_some()) * 8
            + u8::from(self.role.is_some()) * 4
            + u8::from(self.task_type.is_some()) * 2
            + u8::from(self.phase.is_some())
    }

    fn matches(&self, req: &RoutingRequest) -> bool {
        fn m(scope: &Option<String>, actual: &Option<String>) -> bool {
            scope.is_none() || scope == actual
        }
        let role = match (&self.role, &req.role) {
            (None, _) => true,
            (Some(scope), Some(actual)) => same_role(scope, actual),
            (Some(_), None) => false,
        };
        m(&self.project, &req.project)
            && role
            && m(&self.task_type, &req.task_type)
            && m(&self.phase, &req.phase)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChainEntry {
    pub instance_id: String,
    pub model: String,
    /// Compatible Model Tier id (defaults to the tier listing this model, if any).
    #[serde(default)]
    pub tier: Option<String>,
    /// Roles / task types this entry may serve (empty = all).
    #[serde(default)]
    pub allow_roles: Vec<String>,
    /// Roles / task types this entry must never serve.
    #[serde(default)]
    pub deny_roles: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderChain {
    pub id: String,
    #[serde(default)]
    pub scope: ChainScope,
    pub entries: Vec<ChainEntry>,
    #[serde(default)]
    pub policy: SwitchPolicy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelTier {
    pub id: String,
    pub models: Vec<String>,
}

/// All chains plus tier classification, versioned by `revision`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ChainConfig {
    pub revision: u64,
    pub tiers: BTreeMap<String, ModelTier>,
    pub chains: BTreeMap<String, ProviderChain>,
    /// The switching settings ("When one runs out") for routing without a saved chain, and
    /// for every role ranking saved later.
    #[serde(default)]
    pub default_policy: SwitchPolicy,
    /// The one-time roles setup ([`crate::roles::inherited_rankings`]) has run.
    #[serde(default)]
    pub roles_set_up: bool,
    /// Roles (canonical role ids) that setup ranked from the person's existing choices,
    /// until they save their roles: the app says so once and points to the Roles page.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles_setup_notice: Vec<String>,
    /// Projects whose own order without a role was left unused when roles were set up, until
    /// the person saves their roles.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles_setup_unused_projects: Vec<String>,
    /// For each role with a saved ranking, the accounts (fold keys) it has been offered:
    /// a signed-in account is appended to a role once, and one the person took out is never
    /// added again ([`crate::roles::offer_accounts`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub role_offers: BTreeMap<String, std::collections::BTreeSet<String>>,
    /// `role_offers` was seeded from the rankings saved before it existed (once).
    #[serde(default)]
    pub role_offers_seeded: bool,
    /// Rankings, offers and notices saved under older role names were moved to the 15
    /// canonical roles (once: [`crate::roles::migrate_legacy_roles`]).
    #[serde(default)]
    pub roles_canonical: bool,
    /// Recent appends (newest last, a few kept) for the app's one-time notice.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles_appended: Vec<RolesAppended>,
    /// Rankings that older steps merged into when they moved to one canonical role (the
    /// developer's from the implementer's, debugger's and repairer's, ...): each older order
    /// as it was saved, until the person saves their roles, so they can check the merged one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles_merged: Vec<RolesMerged>,
}

/// Several older orders that became one canonical role's ranking for one scope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RolesMerged {
    /// The canonical role and scope of the ranking they became.
    pub scope: ChainScope,
    /// Each older order, the one the ranking kept first.
    pub orders: Vec<MergedOrder>,
}

/// One older order as it was saved: the step (role name) it ranked and its entries in order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MergedOrder {
    pub from: String,
    pub entries: Vec<ChainEntry>,
}

/// An account appended as the last fallback of some roles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RolesAppended {
    pub instance_id: String,
    /// The account's name as the app shows it.
    pub account: String,
    /// Canonical role ids it was appended to.
    pub work_roles: Vec<String>,
    /// The chains revision the append produced.
    pub revision: u64,
}

/// The switching settings people choose under "When one runs out". They apply to every chain
/// and leave each chain's accounts, models and role rules alone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SwitchingSettings {
    pub mode: SwitchMode,
    pub preemptive_threshold_pct: f64,
    pub auto_return_on_recovery: bool,
}

/// What a selection is for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutingRequest {
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub task_type: Option<String>,
    #[serde(default)]
    pub phase: Option<String>,
    /// Long work (an agent's task rather than a quick reply): an account that is nearly used
    /// up ([`crate::limits::NEAR_PCT`]) is avoided when another account can run.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub long_task: bool,
    /// The work this routing is for (a run's workflow id or a thread id): a Try again pass
    /// is used only by the work it was given to.
    #[serde(skip)]
    pub work_id: Option<String>,
}

/// Two role names of the same kind of work (see [`crate::roles::canonical_role`]).
fn same_role(a: &str, b: &str) -> bool {
    a == b || crate::roles::canonical_role(a) == crate::roles::canonical_role(b)
}

fn valid_ref(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control)
}

impl ChainConfig {
    /// The tier for an entry: explicit, else the first tier listing its model.
    pub fn tier_of(&self, entry: &ChainEntry) -> Option<String> {
        entry.tier.clone().or_else(|| {
            self.tiers
                .values()
                .find(|t| t.models.iter().any(|m| m == &entry.model))
                .map(|t| t.id.clone())
        })
    }

    /// Validates and upserts one chain (and optionally the tier table) under CAS.
    pub fn upsert(
        &mut self,
        chain: ProviderChain,
        tiers: Option<Vec<ModelTier>>,
        expected_revision: Option<u64>,
        registry: &Registry,
    ) -> Result<u64, HubError> {
        if let Some(r) = expected_revision {
            if r != self.revision {
                return Err(HubError::conflict(format!(
                    "stale chain configuration: revision is {}, not {r}",
                    self.revision
                ))
                .with_data(serde_json::json!({"current_revision": self.revision})));
            }
        }
        let mut next_tiers = self.tiers.clone();
        if let Some(tiers) = tiers {
            next_tiers.clear();
            for t in tiers {
                if !valid_ref(&t.id)
                    || t.models.is_empty()
                    || t.models.iter().any(|m| !valid_ref(m))
                {
                    return Err(HubError::invalid(format!("invalid model tier `{}`", t.id)));
                }
                if next_tiers.insert(t.id.clone(), t).is_some() {
                    return Err(HubError::invalid("duplicate model tier id"));
                }
            }
        }
        let mut errors = Vec::new();
        if !valid_ref(&chain.id) {
            errors.push("chain id must be 1-128 bytes".to_owned());
        }
        if chain.entries.is_empty() || chain.entries.len() > 64 {
            errors.push("a chain needs 1-64 entries".to_owned());
        }
        let p = &chain.policy;
        if !p.preemptive_threshold_pct.is_finite()
            || !(1.0..=100.0).contains(&p.preemptive_threshold_pct)
        {
            errors.push("preemptive_threshold_pct must be within [1, 100]".to_owned());
        }
        let mut seen = std::collections::BTreeSet::new();
        for (i, e) in chain.entries.iter().enumerate() {
            let harness_default = e.model.is_empty()
                && registry
                    .get(&e.instance_id)
                    .is_some_and(|i| i.billing == Billing::Subscription);
            if !harness_default && !crate::probers::valid_model_id(&e.model) {
                errors.push(format!("entries[{i}]: model must be 1-128 bytes"));
            }
            if !seen.insert((e.instance_id.to_ascii_lowercase(), e.model.clone())) {
                errors.push(format!(
                    "entries[{i}]: duplicate ({}, {})",
                    e.instance_id, e.model
                ));
            }
            match registry.get(&e.instance_id) {
                None => errors.push(format!(
                    "entries[{i}]: unknown provider instance `{}`",
                    e.instance_id
                )),
                Some(inst) if inst.state == InstanceState::Removed => {
                    errors.push(format!(
                        "entries[{i}]: provider instance `{}` was removed",
                        e.instance_id
                    ));
                }
                Some(_) => {}
            }
            if let Some(t) = &e.tier {
                match next_tiers.get(t) {
                    None => errors.push(format!("entries[{i}]: unknown model tier `{t}`")),
                    Some(tier) if !tier.models.contains(&e.model) => errors.push(format!(
                        "entries[{i}]: model `{}` is not classified in tier `{t}`",
                        e.model
                    )),
                    Some(_) => {}
                }
            }
        }
        if !errors.is_empty() {
            return Err(HubError::invalid("invalid provider chain")
                .with_data(serde_json::json!({"errors": errors})));
        }
        self.tiers = next_tiers;
        self.chains.insert(chain.id.clone(), chain);
        self.revision += 1;
        Ok(self.revision)
    }

    /// Removes one chain under CAS. Removing an unknown id is a no-op that does not bump the
    /// revision (so a retried reset is harmless). Routing falls back to the next most
    /// specific chain on the next selection.
    pub fn remove(&mut self, id: &str, expected_revision: Option<u64>) -> Result<bool, HubError> {
        if let Some(r) = expected_revision {
            if r != self.revision {
                return Err(HubError::conflict(format!(
                    "stale chain configuration: revision is {}, not {r}",
                    self.revision
                ))
                .with_data(serde_json::json!({"current_revision": self.revision})));
            }
        }
        if self.chains.remove(id).is_none() {
            return Ok(false);
        }
        self.revision += 1;
        Ok(true)
    }

    /// Sets the switching settings on every chain and on routing without a saved chain, under
    /// CAS. Entries (rankings) and role rules are never touched.
    pub fn set_switching(
        &mut self,
        settings: &SwitchingSettings,
        expected_revision: Option<u64>,
    ) -> Result<u64, HubError> {
        if let Some(r) = expected_revision {
            if r != self.revision {
                return Err(HubError::conflict(format!(
                    "stale chain configuration: revision is {}, not {r}",
                    self.revision
                ))
                .with_data(serde_json::json!({"current_revision": self.revision})));
            }
        }
        let pct = settings.preemptive_threshold_pct;
        if !pct.is_finite() || !(1.0..=100.0).contains(&pct) {
            return Err(HubError::invalid(
                "preemptive_threshold_pct must be within [1, 100]",
            ));
        }
        let apply = |p: &mut SwitchPolicy| {
            p.mode = settings.mode;
            p.preemptive_threshold_pct = pct;
            p.auto_return_on_recovery = settings.auto_return_on_recovery;
        };
        apply(&mut self.default_policy);
        for chain in self.chains.values_mut() {
            apply(&mut chain.policy);
        }
        self.revision += 1;
        Ok(self.revision)
    }

    /// Whether this kind of work (`req.role`) has a ranking saved for it. The one predicate
    /// for "ranked": the Roles view, the start checks and turn routing all use it.
    pub fn is_ranked(&self, req: &RoutingRequest) -> bool {
        self.resolve_role_ranking(req).is_some()
    }

    /// The most specific saved chain scoped to `req.role` itself (a ranking for that kind of
    /// work). A chain without a role never counts, even though it would route the turn.
    pub fn resolve_role_ranking(&self, req: &RoutingRequest) -> Option<&ProviderChain> {
        let role = req.role.as_deref()?;
        self.chains
            .values()
            .filter(|c| {
                c.scope.role.as_deref().is_some_and(|r| same_role(r, role)) && c.scope.matches(req)
            })
            .max_by(|a, b| {
                a.scope
                    .specificity()
                    .cmp(&b.scope.specificity())
                    .then_with(|| b.id.cmp(&a.id))
            })
    }

    /// The chain that routes `req`: its role's ranking ([`Self::resolve_role_ranking`]).
    /// Turns, `chain.get`, picks, model sizing and the Roles view all resolve through this one
    /// predicate, so a chain without a role never outranks (or stands in for) a ranking.
    pub fn resolve(&self, req: &RoutingRequest) -> Option<&ProviderChain> {
        self.resolve_role_ranking(req)
    }
}

/// Why a candidate cannot be selected.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum Exclusion {
    UnknownInstance,
    Removed,
    Disabled,
    SignOutPending,
    AuthRequired,
    UnknownDriver,
    RoleDenied {
        role: String,
    },
    ModelNotServed,
    TierIncompatible {
        required: Option<String>,
        actual: Option<String>,
    },
    QuotaExhausted {
        #[serde(skip_serializing_if = "Option::is_none")]
        window: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        resets_at_ms: Option<i64>,
    },
    /// Soft: at/over the preemptive threshold.
    OverThreshold {
        used_pct: f64,
        threshold_pct: f64,
    },
    CircuitOpen {
        until_ms: i64,
    },
    BudgetDenied {
        detail: String,
    },
    #[serde(alias = "same_vendor_rotation")]
    ActiveSubscriptionHasQuota {
        vendor: String,
    },
    /// The turn carries a tool allowlist / turn budget this account's driver cannot enforce.
    RestrictionsUnenforced,
    /// The account cannot run with its tool as installed; `code` says why.
    CannotRun {
        code: String,
    },
    /// The turn's prompt and reply do not fit this model's context window
    /// ([`crate::suggestions::context_tokens`]; an unknown size counts as small).
    ContextTooSmall {
        needed_tokens: u64,
        window_tokens: u64,
    },
    /// The account said it cannot serve this model; it is set aside until `until_ms`.
    ModelUnavailable {
        until_ms: i64,
    },
}

impl Exclusion {
    /// Soft exclusions may be overridden when no hard-eligible candidate exists.
    pub fn is_soft(&self) -> bool {
        matches!(self, Exclusion::OverThreshold { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CandidateDecision {
    pub position: usize,
    pub instance_id: String,
    pub model: String,
    #[serde(default)]
    pub tier: Option<String>,
    pub eligible: bool,
    pub exclusions: Vec<Exclusion>,
    #[serde(default)]
    pub next_eligible_at_ms: Option<i64>,
    /// Eligible only as the one bounded post-reset recovery trial (no probe support).
    #[serde(default)]
    pub recovery_trial: bool,
}

impl CandidateDecision {
    pub fn hard_eligible(&self) -> bool {
        self.exclusions.iter().all(Exclusion::is_soft)
    }
}

/// State lookups needed to evaluate eligibility.
pub trait Oracle {
    fn instance(&self, id: &str) -> Option<&ProviderInstance>;
    fn usage(&self, id: &str) -> Option<&UsageState>;
    fn limits(&self, id: &str) -> &[PlanLimit];
    /// Budget admission check for a paid candidate (`Err(detail)` when denied).
    fn budget(&self, instance: &ProviderInstance, model: &str) -> Result<(), String>;
    fn now_ms(&self) -> i64;
    /// Why the account's tool was not started earlier in this turn (a stable code), when that
    /// holds for the rest of the turn only.
    fn not_started(&self, _instance: &ProviderInstance) -> Option<String> {
        None
    }
    /// Whether `instance` can enforce the turn's tool allowlist / turn budget (always `true`
    /// for an unrestricted turn).
    fn enforces_restrictions(&self, _instance: &ProviderInstance) -> bool {
        true
    }
    /// Tokens the turn needs from `entry`'s context window: its prompt and room for the reply.
    /// `None` when the selection is not for a turn (nothing to fit), or when the person chose
    /// this entry themselves (by name in the ranking, a pick or a pin): their choice stands.
    fn context_needed(&self, _entry: &ChainEntry) -> Option<u64> {
        None
    }
}

pub(crate) fn sibling_subscriptions(a: &ProviderInstance, b: &ProviderInstance) -> bool {
    a.instance_id != b.instance_id
        && a.billing == Billing::Subscription
        && b.billing == Billing::Subscription
        && a.driver.vendor() == b.driver.vendor()
}

/// Context of an automatic switch away from `from` (enables the vendor guard).
#[derive(Debug, Clone)]
pub struct SwitchContext<'a> {
    pub from: &'a ProviderInstance,
    pub from_tier: Option<String>,
    pub exhausted: bool,
    /// `from` is past its usage threshold: its sibling subscriptions may take the work (each
    /// still under its own threshold, which `exhausted` alone sets aside).
    pub past_threshold: bool,
    /// `from`'s context window is too small for this turn's prompt: it cannot run the turn
    /// whatever quota it has left, so its sibling subscriptions are not set aside for it.
    pub too_small: bool,
}

/// Evaluates every chain entry (pure).
pub fn evaluate(
    config: &ChainConfig,
    chain: &ProviderChain,
    req: &RoutingRequest,
    oracle: &dyn Oracle,
    switch: Option<&SwitchContext<'_>>,
) -> Vec<CandidateDecision> {
    let now = oracle.now_ms();
    let policy = &chain.policy;
    // A more specific project chain must still respect the role policy saved in Settings.
    let studio_policy = req
        .role
        .as_ref()
        .and_then(|role| config.chains.get(&format!("desktop-{role}")))
        .and_then(|c| c.policy.role_models.as_ref());
    chain
        .entries
        .iter()
        .enumerate()
        .map(|(position, e)| {
            let tier = config.tier_of(e);
            let mut ex = Vec::new();
            let mut next = None;
            let mut trial = false;
            match oracle.instance(&e.instance_id) {
                None => ex.push(Exclusion::UnknownInstance),
                Some(inst) => {
                    match inst.state {
                        InstanceState::Removed => ex.push(Exclusion::Removed),
                        InstanceState::SignOutPending => ex.push(Exclusion::SignOutPending),
                        InstanceState::AuthRequired => ex.push(Exclusion::AuthRequired),
                        InstanceState::Active => {}
                    }
                    if !inst.enabled && inst.state != InstanceState::Removed {
                        ex.push(Exclusion::Disabled);
                    }
                    if !inst.driver.is_known() {
                        ex.push(Exclusion::UnknownDriver);
                    }
                    if let Some(code) = oracle
                        .usage(&e.instance_id)
                        .and_then(|u| u.cannot_run_at(now).map(str::to_owned))
                        .or_else(|| oracle.not_started(inst))
                    {
                        ex.push(Exclusion::CannotRun { code });
                    }
                    if !oracle.enforces_restrictions(inst) {
                        ex.push(Exclusion::RestrictionsUnenforced);
                    }
                    if let Some(needed) = oracle.context_needed(e) {
                        let window = crate::suggestions::context_tokens(inst, &e.model);
                        if needed > window {
                            ex.push(Exclusion::ContextTooSmall {
                                needed_tokens: needed,
                                window_tokens: window,
                            });
                        }
                    }
                    // A built-in catalog is a suggestion, not an account entitlement list.
                    if !inst.catalog_builtin
                        && !e.model.is_empty()
                        && !inst.models.is_empty()
                        && !inst.models.contains(&e.model)
                    {
                        ex.push(Exclusion::ModelNotServed);
                    }
                    if policy
                        .role_models
                        .iter()
                        .chain(studio_policy)
                        .any(|policy| !policy.permits(inst, &e.model))
                    {
                        ex.push(Exclusion::RoleDenied {
                            role: req.role.clone().unwrap_or_default(),
                        });
                    }
                    // A rule names a role by any of its names: `implementer` and `developer`
                    // are one role (stored rules are moved to canonical names once).
                    for role in [&req.role, &req.task_type].into_iter().flatten() {
                        let named = |list: &[String]| list.iter().any(|r| same_role(r, role));
                        let denied = named(&e.deny_roles)
                            || (!e.allow_roles.is_empty() && !named(&e.allow_roles));
                        if denied {
                            ex.push(Exclusion::RoleDenied { role: role.clone() });
                        }
                    }
                    let mut ignore_threshold = false;
                    if let Some(sw) = switch {
                        if policy.mode == SwitchMode::AutoWithinTier && tier != sw.from_tier {
                            ex.push(Exclusion::TierIncompatible {
                                required: sw.from_tier.clone(),
                                actual: tier.clone(),
                            });
                        }
                        let same_vendor_subs = sibling_subscriptions(sw.from, inst);
                        ignore_threshold = same_vendor_subs && sw.exhausted;
                        if same_vendor_subs && !sw.exhausted && !sw.past_threshold && !sw.too_small
                        {
                            ex.push(Exclusion::ActiveSubscriptionHasQuota {
                                vendor: inst.driver.vendor(),
                            });
                        }
                    }
                    if let Some(u) = oracle.usage(&e.instance_id) {
                        // Resolve an unpinned entry ("") to the account's default model before
                        // checking per-model / model-group limits so an exhausted sibling group
                        // does not block a known default model, while an opaque default (None)
                        // still fails closed.
                        let effective_model = inst.effective_model(&e.model);
                        if let Some(b) = u.blocks(effective_model) {
                            // With no quiet usage read, the account is tried again once its reset
                            // time has passed: one turn per reset time, recorded when it is sent.
                            // With no reset time known it waits (never repeated blind turns). A
                            // reset time the provider gave exactly ends the block at that time
                            // for every account; a quiet usage read may confirm it sooner, and a
                            // read after the reset that still shows it used up wins. Or the
                            // person pressed Try again: the next piece of work tries it.
                            let can_trial = b.recovery_trial_due(u.probe_supported, now)
                                || b.manual_pass_for.as_deref().is_some_and(|p| {
                                    p == crate::usage::ANY_WORK || req.work_id.as_deref() == Some(p)
                                });
                            if can_trial {
                                trial = true;
                            } else {
                                ex.push(Exclusion::QuotaExhausted {
                                    window: b.window_id.clone(),
                                    resets_at_ms: b.resets_at_ms,
                                });
                                next = b.resets_at_ms.filter(|r| *r > now);
                            }
                        } else if let Some(w) = u.group_out(effective_model, now) {
                            // This model's group is used up; the account's other groups may
                            // still have room.
                            ex.push(Exclusion::QuotaExhausted {
                                window: Some(w.id.clone()),
                                resets_at_ms: w.resets_at_ms,
                            });
                            next = w.resets_at_ms.filter(|r| *r > now);
                        }
                        let unavail_until = effective_model
                            .and_then(|m| u.model_unavailable(m, now))
                            .into_iter()
                            .chain(u.model_unavailable(&e.model, now))
                            .max();
                        if let Some(until) = unavail_until {
                            ex.push(Exclusion::ModelUnavailable { until_ms: until });
                            next = Some(next.map_or(until, |n: i64| n.max(until)));
                        }
                        if let Some(until) = u.circuit_open_until(now) {
                            ex.push(Exclusion::CircuitOpen { until_ms: until });
                            next = Some(next.map_or(until, |n: i64| n.max(until)));
                        }
                        if let Some(pct) =
                            u.max_pct(oracle.limits(&e.instance_id), effective_model, now)
                        {
                            let threshold = if req.long_task {
                                policy.preemptive_threshold_pct.min(crate::limits::NEAR_PCT)
                            } else {
                                policy.preemptive_threshold_pct
                            };
                            if !ignore_threshold
                                && pct >= threshold
                                && u.blocks(effective_model).is_none()
                                && u.group_out(effective_model, now).is_none()
                            {
                                ex.push(Exclusion::OverThreshold {
                                    used_pct: pct,
                                    threshold_pct: threshold,
                                });
                            }
                        }
                    }
                    if ex.iter().all(Exclusion::is_soft) {
                        if let Err(detail) = oracle.budget(inst, &e.model) {
                            ex.push(Exclusion::BudgetDenied { detail });
                        }
                    }
                }
            }
            CandidateDecision {
                position,
                instance_id: e.instance_id.clone(),
                model: e.model.clone(),
                tier,
                eligible: ex.is_empty(),
                exclusions: ex,
                next_eligible_at_ms: next,
                recovery_trial: trial,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_settings_never_touch_rankings_or_role_rules() {
        let entry = |id: &str, model: &str| ChainEntry {
            instance_id: id.into(),
            model: model.into(),
            tier: None,
            allow_roles: vec![],
            deny_roles: vec!["reviewer".into()],
        };
        let mut cfg = ChainConfig::default();
        let mut chain = ProviderChain {
            id: "desktop-developer".into(),
            scope: ChainScope {
                role: Some("developer".into()),
                ..Default::default()
            },
            entries: vec![entry("claude_work", "opus"), entry("codex_pro", "")],
            policy: SwitchPolicy::default(),
        };
        chain.policy.role_models = Some(RoleModels {
            allow: vec!["claude".into()],
            deny: vec![],
        });
        cfg.chains.insert(chain.id.clone(), chain.clone());
        cfg.revision = 4;
        let settings = SwitchingSettings {
            mode: SwitchMode::AutoAnyInChain,
            preemptive_threshold_pct: 85.0,
            auto_return_on_recovery: false,
        };
        assert!(
            cfg.set_switching(&settings, Some(3)).is_err(),
            "stale revision is refused"
        );
        assert_eq!(cfg.set_switching(&settings, Some(4)).unwrap(), 5);
        let saved = &cfg.chains["desktop-developer"];
        assert_eq!(saved.entries, chain.entries, "rankings untouched");
        assert_eq!(
            saved.policy.role_models, chain.policy.role_models,
            "role rules untouched"
        );
        assert_eq!(saved.policy.mode, SwitchMode::AutoAnyInChain);
        assert!((saved.policy.preemptive_threshold_pct - 85.0).abs() < f64::EPSILON);
        assert!(!saved.policy.auto_return_on_recovery);
        // Routing without a saved order follows the same settings.
        assert!((cfg.default_policy.preemptive_threshold_pct - 85.0).abs() < f64::EPSILON);
        let bad = SwitchingSettings {
            preemptive_threshold_pct: 0.0,
            ..settings
        };
        assert!(cfg.set_switching(&bad, None).is_err());
    }
    use crate::registry::InstanceSpec;

    struct O<'a> {
        reg: &'a Registry,
        usage: BTreeMap<String, UsageState>,
        budget_denied: Vec<String>,
    }

    impl Oracle for O<'_> {
        fn instance(&self, id: &str) -> Option<&ProviderInstance> {
            self.reg.get(id)
        }
        fn usage(&self, id: &str) -> Option<&UsageState> {
            self.usage.get(id)
        }
        fn limits(&self, _id: &str) -> &[PlanLimit] {
            &[]
        }
        fn budget(&self, inst: &ProviderInstance, _m: &str) -> Result<(), String> {
            if self.budget_denied.contains(&inst.instance_id.to_string()) {
                Err("cap".into())
            } else {
                Ok(())
            }
        }
        fn now_ms(&self) -> i64 {
            1_000
        }
    }

    fn reg() -> Registry {
        let mut r = Registry::default();
        for (id, d) in [
            ("claude-work", "claude"),
            ("claude-personal", "claude"),
            ("codex-work", "codex"),
            ("api-anthropic", "anthropicApi"),
        ] {
            r.create(
                InstanceSpec {
                    instance_id: id.into(),
                    driver: d.into(),
                    ..InstanceSpec::default()
                },
                0,
            )
            .unwrap();
        }
        r
    }

    fn entry(id: &str, model: &str) -> ChainEntry {
        ChainEntry {
            instance_id: id.into(),
            model: model.into(),
            tier: None,
            allow_roles: vec![],
            deny_roles: vec![],
        }
    }

    fn chain(id: &str, scope: ChainScope, entries: Vec<ChainEntry>) -> ProviderChain {
        ProviderChain {
            id: id.into(),
            scope,
            entries,
            policy: SwitchPolicy::default(),
        }
    }

    #[test]
    fn an_account_that_cannot_run_is_left_out_with_its_reason() {
        let r = reg();
        let mut cfg = ChainConfig::default();
        let c = chain(
            "c",
            ChainScope::default(),
            vec![entry("claude-work", "opus"), entry("codex-work", "gpt")],
        );
        cfg.upsert(c.clone(), None, None, &r).unwrap();
        let mut blocked = UsageState::new(0);
        blocked.cannot_run = Some("agy_sign_in_unconfirmed".into());
        let o = O {
            reg: &r,
            usage: BTreeMap::from([("claude-work".to_owned(), blocked)]),
            budget_denied: Vec::new(),
        };
        let d = evaluate(&cfg, &c, &RoutingRequest::default(), &o, None);
        assert!(!d[0].eligible);
        assert_eq!(
            d[0].exclusions,
            vec![Exclusion::CannotRun {
                code: "agy_sign_in_unconfirmed".into()
            }]
        );
        assert_eq!(
            serde_json::to_value(&d[0].exclusions[0]).unwrap(),
            serde_json::json!({"reason": "cannot_run", "code": "agy_sign_in_unconfirmed"})
        );
        assert!(d[1].eligible, "the next account takes the work");
    }

    #[test]
    fn chain_precedence_and_account_identity() {
        let r = reg();
        let mut cfg = ChainConfig::default();
        cfg.upsert(
            chain(
                "default",
                ChainScope::default(),
                vec![entry("codex-work", "gpt")],
            ),
            None,
            Some(0),
            &r,
        )
        .unwrap();
        let role = ChainScope {
            role: Some("coder".into()),
            ..ChainScope::default()
        };
        cfg.upsert(
            chain(
                "coder",
                role,
                vec![
                    entry("claude-work", "opus"),
                    entry("claude-personal", "opus"),
                ],
            ),
            None,
            None,
            &r,
        )
        .unwrap();
        let proj = ChainScope {
            project: Some("p1".into()),
            role: Some("coder".into()),
            ..ChainScope::default()
        };
        cfg.upsert(
            chain("p1-coder", proj, vec![entry("claude-personal", "opus")]),
            None,
            None,
            &r,
        )
        .unwrap();
        assert_eq!(cfg.revision, 3);
        let req = |p: Option<&str>, role: Option<&str>| RoutingRequest {
            project: p.map(Into::into),
            role: role.map(Into::into),
            ..RoutingRequest::default()
        };
        assert_eq!(
            cfg.resolve(&req(Some("p1"), Some("coder"))).unwrap().id,
            "p1-coder"
        );
        assert_eq!(
            cfg.resolve(&req(Some("p2"), Some("coder"))).unwrap().id,
            "coder"
        );
        // A chain without a role never routes a kind of work: only a ranking does.
        assert!(cfg.resolve(&req(None, Some("reviewer"))).is_none());
        // Structured configuration errors.
        let err = cfg
            .upsert(
                chain(
                    "bad",
                    ChainScope::default(),
                    vec![
                        entry("nope", "m"),
                        entry("codex-work", "gpt"),
                        entry("codex-work", "gpt"),
                    ],
                ),
                None,
                None,
                &r,
            )
            .unwrap_err();
        let errors = err.data.unwrap()["errors"].as_array().unwrap().len();
        assert_eq!(errors, 2);
        assert!(cfg
            .upsert(
                chain("x", ChainScope::default(), vec![entry("codex-work", "gpt")]),
                None,
                Some(1),
                &r
            )
            .is_err());
    }

    #[test]
    fn removing_a_project_chain_falls_back_to_the_role_chain() {
        let r = reg();
        let mut cfg = ChainConfig::default();
        let role = ChainScope {
            role: Some("orchestrator".into()),
            ..ChainScope::default()
        };
        let proj = ChainScope {
            project: Some("shop".into()),
            ..role.clone()
        };
        cfg.upsert(
            chain("global", role, vec![entry("codex-work", "gpt")]),
            None,
            None,
            &r,
        )
        .unwrap();
        cfg.upsert(
            chain("shop", proj, vec![entry("claude-work", "opus")]),
            None,
            None,
            &r,
        )
        .unwrap();
        let req = RoutingRequest {
            project: Some("shop".into()),
            role: Some("orchestrator".into()),
            ..RoutingRequest::default()
        };
        assert_eq!(cfg.resolve(&req).unwrap().id, "shop");
        assert!(cfg.remove("shop", Some(1)).is_err(), "stale revision");
        assert!(cfg.remove("shop", Some(2)).unwrap());
        assert_eq!(cfg.revision, 3);
        assert_eq!(cfg.resolve(&req).unwrap().id, "global");
        assert!(!cfg.remove("shop", None).unwrap(), "retry is a no-op");
        assert_eq!(cfg.revision, 3);
    }

    #[test]
    fn tiers_roles_vendor_guard_and_budget() {
        let r = reg();
        let mut cfg = ChainConfig::default();
        let tiers = vec![
            ModelTier {
                id: "frontier".into(),
                models: vec!["opus".into(), "gpt".into()],
            },
            ModelTier {
                id: "standard".into(),
                models: vec!["sonnet".into()],
            },
        ];
        let mut e_ux = entry("codex-work", "gpt");
        e_ux.deny_roles = vec!["coding".into()];
        let c = chain(
            "c",
            ChainScope::default(),
            vec![
                entry("claude-work", "opus"),
                entry("claude-personal", "opus"),
                e_ux,
                entry("claude-work", "sonnet"),
                entry("api-anthropic", "opus"),
            ],
        );
        cfg.upsert(c.clone(), Some(tiers), None, &r).unwrap();
        let o = O {
            reg: &r,
            usage: BTreeMap::new(),
            budget_denied: vec!["api-anthropic".into()],
        };
        let from = r.get("claude-work").unwrap();
        let sw = SwitchContext {
            from,
            from_tier: Some("frontier".into()),
            exhausted: false,
            past_threshold: false,
            too_small: false,
        };
        let req = RoutingRequest {
            task_type: Some("coding".into()),
            ..RoutingRequest::default()
        };
        let d = evaluate(&cfg, &c, &req, &o, Some(&sw));
        // Another subscription requires exhaustion on the active account.
        assert!(d[1]
            .exclusions
            .iter()
            .any(|x| matches!(x, Exclusion::ActiveSubscriptionHasQuota { .. })));
        // ...or the active account past its threshold: then a sibling may take the work.
        let past = SwitchContext {
            past_threshold: true,
            ..sw.clone()
        };
        assert!(!evaluate(&cfg, &c, &req, &o, Some(&past))[1]
            .exclusions
            .iter()
            .any(|x| matches!(x, Exclusion::ActiveSubscriptionHasQuota { .. })));
        // Role deny.
        assert!(d[2]
            .exclusions
            .iter()
            .any(|x| matches!(x, Exclusion::RoleDenied { .. })));
        // Tier incompatibility.
        assert!(d[3]
            .exclusions
            .iter()
            .any(|x| matches!(x, Exclusion::TierIncompatible { .. })));
        // Subscription → paid API of the same vendor is allowed by the guard, but budget vetoes it.
        assert!(!d[4]
            .exclusions
            .iter()
            .any(|x| matches!(x, Exclusion::ActiveSubscriptionHasQuota { .. })));
        assert!(d[4]
            .exclusions
            .iter()
            .any(|x| matches!(x, Exclusion::BudgetDenied { .. })));
        // Unknown observation is not a block.
        assert!(d[0].eligible);
    }

    /// #589: a running subscription account too small for the turn's prompt cannot run it,
    /// whatever quota it has left, so it does not set aside a sibling subscription that holds the
    /// prompt. While it holds the prompt, the sibling stays set aside. The vendor's API account
    /// is never set aside by this guard, and every other exclusion still applies.
    #[test]
    fn a_too_small_active_subscription_does_not_set_aside_a_sibling_that_fits() {
        struct Sized<'a> {
            inner: O<'a>,
            needed: u64,
        }
        impl Oracle for Sized<'_> {
            fn instance(&self, id: &str) -> Option<&ProviderInstance> {
                self.inner.instance(id)
            }
            fn usage(&self, id: &str) -> Option<&UsageState> {
                self.inner.usage(id)
            }
            fn limits(&self, id: &str) -> &[PlanLimit] {
                self.inner.limits(id)
            }
            fn budget(&self, inst: &ProviderInstance, m: &str) -> Result<(), String> {
                self.inner.budget(inst, m)
            }
            fn now_ms(&self) -> i64 {
                self.inner.now_ms()
            }
            fn context_needed(&self, _entry: &ChainEntry) -> Option<u64> {
                Some(self.needed)
            }
        }
        let window = |r: &mut Registry, id: &str, tokens: u64| {
            r.get_mut(id).unwrap().config = serde_json::json!({ "context_tokens": tokens });
        };
        let set_aside = |d: &CandidateDecision| {
            d.exclusions
                .iter()
                .any(|x| matches!(x, Exclusion::ActiveSubscriptionHasQuota { .. }))
        };
        let too_small = |d: &CandidateDecision| {
            d.exclusions
                .iter()
                .any(|x| matches!(x, Exclusion::ContextTooSmall { .. }))
        };
        let c = chain(
            "c",
            ChainScope::default(),
            vec![
                entry("claude-work", "opus"),
                entry("claude-personal", "opus"),
                entry("api-anthropic", "opus"),
            ],
        );
        let run = |r: &Registry, needed: u64| {
            let mut cfg = ChainConfig::default();
            cfg.upsert(c.clone(), None, None, r).unwrap();
            let o = Sized {
                inner: O {
                    reg: r,
                    usage: BTreeMap::new(),
                    budget_denied: Vec::new(),
                },
                needed,
            };
            let req = RoutingRequest::default();
            let plain = evaluate(&cfg, &c, &req, &o, None);
            // As the hub builds it: the running account's own fit decides `too_small`.
            let sw = SwitchContext {
                from: r.get("claude-work").unwrap(),
                from_tier: None,
                exhausted: false,
                past_threshold: false,
                too_small: too_small(&plain[0]),
            };
            evaluate(&cfg, &c, &req, &o, Some(&sw))
        };

        // The running subscription is too small; its sibling and the API account hold it.
        let mut r = reg();
        window(&mut r, "claude-work", 16_000);
        let d = run(&r, 50_000);
        assert!(too_small(&d[0]), "{:?}", d[0]);
        assert!(
            d[1].eligible,
            "the sibling that fits takes the turn: {:?}",
            d[1]
        );
        assert!(d[2].eligible, "{:?}", d[2]);

        // Control: the running subscription holds the prompt; the sibling stays set aside.
        let d = run(&r, 1_000);
        assert!(d[0].eligible, "{:?}", d[0]);
        assert_eq!(
            d[1].exclusions,
            vec![Exclusion::ActiveSubscriptionHasQuota {
                vendor: "anthropic".into()
            }]
        );
        assert!(
            d[2].eligible,
            "the API account is never set aside: {:?}",
            d[2]
        );

        // Every subscription is too small: only the API account fits, and it takes the turn.
        window(&mut r, "claude-personal", 16_000);
        let d = run(&r, 50_000);
        assert!(too_small(&d[1]) && !set_aside(&d[1]), "{:?}", d[1]);
        assert!(d[2].eligible, "{:?}", d[2]);

        // An API account too small too is still kept out for its size.
        window(&mut r, "api-anthropic", 16_000);
        let d = run(&r, 50_000);
        assert!(d.iter().all(|d| too_small(d) && !d.eligible), "{d:?}");

        // A sibling that fits but is switched off is still kept out for that.
        let mut r = reg();
        window(&mut r, "claude-work", 16_000);
        r.get_mut("claude-personal").unwrap().enabled = false;
        let d = run(&r, 50_000);
        assert_eq!(d[1].exclusions, vec![Exclusion::Disabled]);
    }

    #[test]
    fn blank_entry_resolves_account_default_model_before_group_quota() {
        use crate::usage::{Provenance, UsageSnapshot, UsageWindow, WindowGroup, WindowKind};

        let mut reg = Registry::default();
        let spec = InstanceSpec {
            instance_id: "agy".into(),
            driver: "antigravity".into(),
            billing: Some(Billing::Subscription),
            models: vec![
                "gemini-4-neon-medium".into(),
                "claude-opus-5-5-medium".into(),
            ],
            ..InstanceSpec::default()
        };
        reg.create(spec, 1).unwrap();

        let group_window =
            |id: &str, group: &str, models: &[&str], pct: f64, resets: i64| UsageWindow {
                id: id.into(),
                kind: WindowKind::Weekly,
                label: id.into(),
                used_percent: pct,
                resets_at_ms: Some(resets),
                window_duration_mins: Some(7 * 24 * 60),
                model_scope: None,
                group: Some(WindowGroup {
                    name: group.into(),
                    models: models.iter().map(|m| (*m).to_owned()).collect(),
                }),
                provenance: Provenance::UpstreamProbe,
            };

        let make_usage = |gemini_pct: f64, third_party_pct: f64| {
            let mut u = UsageState::new(1);
            u.apply_probe(
                UsageSnapshot {
                    checked_at_ms: 1_000,
                    full: true,
                    windows: vec![
                        group_window(
                            "agy:gemini-weekly",
                            "Gemini Models",
                            &["gemini-4-neon-medium"],
                            gemini_pct,
                            50_000,
                        ),
                        group_window(
                            "agy:3p-weekly",
                            "Claude and GPT models",
                            &["claude-opus-5-5-medium"],
                            third_party_pct,
                            60_000,
                        ),
                    ],
                    reset_credits: vec![],
                    zero_spend_cap: None,
                    source: Provenance::UpstreamProbe,
                    runtime: None,
                    renewal: None,
                },
                1,
            )
            .unwrap();
            u
        };

        let eval = |r: &Registry, model: &str, usage: UsageState| {
            let c = chain("c", ChainScope::default(), vec![entry("agy", model)]);
            let mut cfg = ChainConfig::default();
            cfg.upsert(c.clone(), None, None, r).unwrap();
            let o = O {
                reg: r,
                usage: BTreeMap::from([("agy".into(), usage)]),
                budget_denied: Vec::new(),
            };
            evaluate(&cfg, &c, &RoutingRequest::default(), &o, None)
                .pop()
                .unwrap()
        };

        // 1. No default model on the account: blank entry still fails closed across all groups.
        let d = eval(&reg, "", make_usage(40.0, 100.0));
        assert!(!d.eligible, "opaque default must fail closed: {d:?}");
        assert_eq!(
            d.exclusions,
            vec![Exclusion::QuotaExhausted {
                window: Some("agy:3p-weekly".into()),
                resets_at_ms: Some(60_000),
            }]
        );

        // 2. Account default_model in the healthy Gemini group: blank entry stays eligible
        //    even though the unrelated Claude/GPT group is exhausted.
        reg.get_mut("agy").unwrap().default_model = Some("gemini-4-neon-medium".into());
        let d = eval(&reg, "", make_usage(40.0, 100.0));
        assert!(
            d.eligible,
            "default model in healthy group should stay eligible: {d:?}"
        );

        // 3. Unrelated group over preemptive threshold (98% < 100%) must not push the default
        //    model's healthy group over threshold either.
        let d = eval(&reg, "", make_usage(40.0, 98.0));
        assert!(
            d.eligible,
            "unrelated group near threshold must not trigger OverThreshold: {d:?}"
        );

        // 4. Explicit entry model still overrides default_model and hits the exhausted group.
        let d = eval(&reg, "claude-opus-5-5-medium", make_usage(40.0, 100.0));
        assert!(!d.eligible, "{d:?}");
        assert_eq!(
            d.exclusions,
            vec![Exclusion::QuotaExhausted {
                window: Some("agy:3p-weekly".into()),
                resets_at_ms: Some(60_000),
            }]
        );

        // 5. Account default_model in the exhausted 3p group: blank entry is excluded.
        reg.get_mut("agy").unwrap().default_model = Some("claude-opus-5-5-medium".into());
        let d = eval(&reg, "", make_usage(40.0, 100.0));
        assert!(!d.eligible, "{d:?}");
        assert_eq!(
            d.exclusions,
            vec![Exclusion::QuotaExhausted {
                window: Some("agy:3p-weekly".into()),
                resets_at_ms: Some(60_000),
            }]
        );

        // 6. Account config.model fallback also resolves when default_model is None.
        let inst = reg.get_mut("agy").unwrap();
        inst.default_model = None;
        inst.config = serde_json::json!({ "model": "gemini-4-neon-medium" });
        let d = eval(&reg, "", make_usage(40.0, 100.0));
        assert!(
            d.eligible,
            "config.model in healthy group should stay eligible: {d:?}"
        );

        // 7. Model-specific hard block and model_unavailable on the resolved default model
        //    are enforced for a blank entry (never fail open).
        let mut blocked = make_usage(40.0, 40.0);
        blocked.record_quota_error(
            Some("agy:gemini-weekly".into()),
            Some(WindowKind::Weekly),
            Some("gemini-4-neon-medium".into()),
            Some(50_000),
            1_000,
        );
        let d = eval(&reg, "", blocked);
        assert!(
            !d.eligible,
            "hard block on resolved default must exclude blank entry: {d:?}"
        );
        assert_eq!(
            d.exclusions,
            vec![Exclusion::QuotaExhausted {
                window: Some("agy:gemini-weekly".into()),
                resets_at_ms: Some(50_000),
            }]
        );

        let mut unavail = make_usage(40.0, 40.0);
        unavail.record_model_unavailable("gemini-4-neon-medium", 1_000);
        let d = eval(&reg, "", unavail);
        assert!(
            !d.eligible,
            "model_unavailable on resolved default must exclude blank entry: {d:?}"
        );
        assert!(matches!(
            d.exclusions.as_slice(),
            [Exclusion::ModelUnavailable { .. }]
        ));
    }

    // ---- review probes (PR #888) ----
    fn probe_setup(default: Option<&str>) -> Registry {
        let mut reg = Registry::default();
        reg.create(
            InstanceSpec {
                instance_id: "agy".into(),
                driver: "antigravity".into(),
                billing: Some(Billing::Subscription),
                models: vec!["gem".into(), "opus".into(), "orphan".into()],
                ..InstanceSpec::default()
            },
            1,
        )
        .unwrap();
        reg.get_mut("agy").unwrap().default_model = default.map(str::to_owned);
        reg
    }

    fn probe_usage(gem: f64, tp: f64) -> UsageState {
        use crate::usage::{Provenance, UsageSnapshot, UsageWindow, WindowGroup, WindowKind};
        let w = |id: &str, g: &str, m: &str, pct: f64| UsageWindow {
            id: id.into(),
            kind: WindowKind::Weekly,
            label: id.into(),
            used_percent: pct,
            resets_at_ms: Some(60_000),
            window_duration_mins: Some(60),
            model_scope: None,
            group: Some(WindowGroup {
                name: g.into(),
                models: vec![m.into()],
            }),
            provenance: Provenance::UpstreamProbe,
        };
        let mut u = UsageState::new(1);
        u.apply_probe(
            UsageSnapshot {
                checked_at_ms: 1_000,
                full: true,
                windows: vec![w("g", "Gemini", "gem", gem), w("t", "3p", "opus", tp)],
                reset_credits: vec![],
                zero_spend_cap: None,
                source: Provenance::UpstreamProbe,
                runtime: None,
                renewal: None,
            },
            1,
        )
        .unwrap();
        u
    }

    fn probe_eval(r: &Registry, model: &str, u: UsageState) -> CandidateDecision {
        let c = chain("c", ChainScope::default(), vec![entry("agy", model)]);
        let mut cfg = ChainConfig::default();
        cfg.upsert(c.clone(), None, None, r).unwrap();
        let o = O {
            reg: r,
            usage: BTreeMap::from([("agy".into(), u)]),
            budget_denied: vec![],
        };
        evaluate(&cfg, &c, &RoutingRequest::default(), &o, None)
            .pop()
            .unwrap()
    }

    /// hub.rs records ModelUnavailable under `d.selection.model`, which is "" for a blank entry.
    #[test]
    fn probe_unavailable_recorded_under_blank_key_is_still_honoured() {
        let r = probe_setup(Some("gem"));
        let mut u = probe_usage(10.0, 10.0);
        u.record_model_unavailable("", 1_000); // what hub.rs:10335 does for a blank selection
        let d = probe_eval(&r, "", u);
        assert!(
            !d.eligible,
            "blank entry re-offered right after ModelUnavailable: {d:?}"
        );
    }

    /// The decision model stays "" after resolution (hub resolves `TurnRequest.model` at launch).
    #[test]
    fn probe_selection_model_stays_blank() {
        let r = probe_setup(Some("gem"));
        let d = probe_eval(&r, "", probe_usage(10.0, 100.0));
        assert!(d.eligible);
        assert_eq!(d.model, "");
    }

    #[test]
    fn probe_default_in_no_group_fails_closed() {
        let r = probe_setup(Some("orphan"));
        let d = probe_eval(&r, "", probe_usage(10.0, 100.0));
        assert!(!d.eligible, "{d:?}");
    }

    #[test]
    fn probe_whitespace_default_fails_closed() {
        let r = probe_setup(Some("   "));
        let d = probe_eval(&r, "", probe_usage(10.0, 100.0));
        assert!(!d.eligible, "{d:?}");
    }

    #[test]
    fn probe_no_default_fails_closed_and_threshold() {
        let r = probe_setup(None);
        assert!(!probe_eval(&r, "", probe_usage(10.0, 100.0)).eligible);
        // 3p at 98% with no default: OverThreshold should still fire (fail closed).
        let d = probe_eval(&r, "", probe_usage(10.0, 98.0));
        assert!(!d.eligible, "{d:?}");
    }

    #[test]
    fn probe_model_scoped_block_on_default_and_on_blank() {
        let r = probe_setup(Some("gem"));
        let mut u = probe_usage(10.0, 10.0);
        u.record_quota_error(None, None, Some("gem".into()), Some(50_000), 1_000);
        assert!(!probe_eval(&r, "", u).eligible);
        let r = probe_setup(None);
        let mut u = probe_usage(10.0, 10.0);
        u.record_quota_error(None, None, Some("gem".into()), Some(50_000), 1_000);
        assert!(
            !probe_eval(&r, "", u).eligible,
            "model-scoped block, unknown default: fail closed"
        );
    }
}
