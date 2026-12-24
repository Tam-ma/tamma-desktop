//! Per-turn usage and equivalent-cost records (`COST.TURN.RECORDED`).
//!
//! Every completed turn — agent turns, Tamma's own chat turns, Tamma AI steps and fast
//! decisions — appends one [`TurnUsageRecord`] to the local event store, and so does an agent
//! turn that failed or was cancelled after it reported spending tokens; such a turn counts in
//! `turns` like any other. A record is priced
//! once, when it is written, from the [`Pricing`] in force; it stores the table version and the
//! unit prices it used, and [`summarize`] only adds stored amounts, so a newer table never
//! re-prices history.
//!
//! Unknown is not zero: a token count the tool did not report is [`TokenCount::NOT_REPORTED`]
//! (serialized as `"not_reported"`), totals count such turns separately, and a cost built on
//! missing counts is marked [`CostBasis::Estimated`].

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::cost::{format_usd, Micros};
use crate::driver::{TokenUsage, UsageReported};
use crate::pricing::{micros_per_mtok, PriceSource, Pricing, UnitPrices};

/// Record schema version.
pub const RECORD_VERSION: u32 = 1;

/// A token count that may not have been reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TokenCount(pub Option<u64>);

impl TokenCount {
    pub const NOT_REPORTED: TokenCount = TokenCount(None);

    pub fn reported(n: u64) -> Self {
        TokenCount(Some(n))
    }

    pub fn get(self) -> Option<u64> {
        self.0
    }
}

impl Serialize for TokenCount {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Some(n) => s.serialize_u64(n),
            None => s.serialize_str("not_reported"),
        }
    }
}

impl<'de> Deserialize<'de> for TokenCount {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        match serde_json::Value::deserialize(d)? {
            serde_json::Value::Number(n) => n
                .as_u64()
                .map(TokenCount::reported)
                .ok_or_else(|| serde::de::Error::custom("token counts are non-negative integers")),
            serde_json::Value::String(s) if s == "not_reported" => Ok(TokenCount::NOT_REPORTED),
            serde_json::Value::Null => Ok(TokenCount::NOT_REPORTED),
            other => Err(serde::de::Error::custom(format!(
                "expected a token count or \"not_reported\", got {other}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnTokens {
    pub input: TokenCount,
    pub output: TokenCount,
    pub cache_read: TokenCount,
    pub cache_write: TokenCount,
    /// Reasoning tokens the tool reported separately from `output` (billed at the output rate).
    #[serde(default)]
    pub reasoning: TokenCount,
}

impl TurnTokens {
    /// Driver usage plus which fields the tool actually reported. Without explicit flags a
    /// zero is treated as unknown, never as a real zero.
    pub fn from_usage(u: &TokenUsage, reported: Option<UsageReported>) -> Self {
        let r = reported.unwrap_or_else(|| UsageReported::inferred(u));
        let pick = |flag: bool, n: u64| {
            if flag {
                TokenCount::reported(n)
            } else {
                TokenCount::NOT_REPORTED
            }
        };
        TurnTokens {
            input: pick(r.input, u.input_tokens),
            output: pick(r.output, u.output_tokens),
            cache_read: pick(r.cache_read, u.cached_input_tokens),
            cache_write: pick(r.cache_write, u.cache_write_input_tokens),
            reasoning: if u.reasoning_tokens > 0 {
                TokenCount::reported(u.reasoning_tokens)
            } else {
                TokenCount::NOT_REPORTED
            },
        }
    }

    pub fn any_reported(&self) -> bool {
        [self.input, self.output, self.cache_read, self.cache_write]
            .iter()
            .any(|t| t.0.is_some())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CostBasis {
    /// Every billed token kind was reported and the model has an exact, published list price.
    ListPrice,
    /// Not a plain list price: the model's price is unknown (no cost is stored), a family
    /// price, a derived price, a possible long-context tier, or unreported billed tokens.
    /// [`TurnUsageRecord::cost_notes`] says which.
    Estimated,
    /// The tool reported no billed token counts at all.
    NotReported,
}

/// How the recorded model was determined.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelSource {
    /// The tool reported the model it ran.
    Reported,
    /// The model Tamma asked for.
    Selected,
    /// The account's default model, resolved against its discovered model list.
    AccountDefault,
    /// The first model in the account's discovered list.
    Catalog,
    /// Nothing better was known; a stable placeholder naming the tool.
    #[default]
    Unresolved,
}

/// Where the token counts came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageSource {
    /// Reported by the tool for this turn.
    Turn,
    /// Read from the tool's own session log after the turn.
    SessionLog,
    /// Nothing was reported.
    None,
}

/// Whether the harness reported tokens split per model or as one combined total.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenBreakdown {
    /// The harness reported token counts per model (stored in `modelUsage`).
    PerModel,
    /// The harness reported only a single total with no per-model split.
    SingleTotal,
}

/// How a turn's or per-model record's cost was determined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CostSource {
    /// Cost reported directly by the provider harness.
    ProviderReported,
    /// Priced from the harness-reported token counts × that model's published/override rates.
    ModelPriced,
    /// Neither a provider-reported cost nor a model rate was available (shown as unknown, never $0).
    Unpriced,
}

/// One model's harness-reported token counts and per-model cost inside a turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PricedModelUsage {
    pub model: String,
    #[serde(default)]
    pub usage: TokenUsage,
    /// Which token channels the harness actually reported on this model entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported: Option<crate::driver::UsageReported>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_micros: Option<Micros>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<String>,
    pub cost_source: CostSource,
}

/// One turn's usage and equivalent cost, as stored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnUsageRecord {
    pub record_version: u32,
    /// Unique per turn (the attempt id, or a decision correlation id).
    pub turn_id: String,
    pub at_ms: i64,
    #[serde(default)]
    pub project_id: Option<String>,
    /// The run (workflow) this turn belongs to, when any.
    #[serde(default)]
    pub run_id: Option<String>,
    /// The canonical role whose model list ran the turn ([`crate::roles::recorded_role`]:
    /// `orchestrator`, `developer`, `product_owner`, ..., or a name that is no role such as
    /// `decisions`). Records written before D15-1 hold the former page ids (`chat`, `lead`,
    /// `writer`).
    pub role: String,
    /// The agent (thread, Tamma AI role or service) that took the turn.
    pub agent_id: String,
    pub account_id: String,
    pub provider: String,
    /// `subscription`, `api` or `local`.
    pub billing: String,
    /// Never empty (see [`ModelSource`]).
    pub model: String,
    #[serde(default)]
    pub model_source: ModelSource,
    pub tokens: TurnTokens,
    pub usage_source: UsageSource,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub equivalent_cost_micros: Option<Micros>,
    #[serde(default)]
    pub equivalent_cost_usd: Option<String>,
    pub cost_basis: CostBasis,
    pub price_table_version: String,
    #[serde(default)]
    pub price_source: Option<PriceSource>,
    /// The priced model the unit prices belong to.
    #[serde(default)]
    pub price_model: Option<String>,
    pub unit_prices_per_mtok: UnitPrices,
    /// What the tool itself said the turn cost, when it says.
    #[serde(default)]
    pub provider_reported_cost_usd: Option<String>,
    /// Why the cost is not a plain list price (see [`cost_note`]); empty for a list price.
    #[serde(default)]
    pub cost_notes: Vec<String>,
    /// The context tier the unit prices come from (its prompt threshold), when one applied.
    #[serde(default)]
    pub price_tier_above_tokens: Option<u64>,
    /// Where the turn sat in its run and how it was routed (see [`TurnTrace`]).
    #[serde(default, flatten)]
    pub trace: TurnTrace,
}

/// Where one turn sat in its run, who took it and how it was routed: ids and values only,
/// never content. Every field is left out when it is empty or holds its usual value, so a
/// plain turn adds nothing to its record.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnTrace {
    /// The live turn's id in the turn registry, which its streamed events, tool approvals and
    /// act events carry as `turnId`. One live turn may take several attempts (`turn_id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_turn_id: Option<String>,
    /// The agent's sub-thread (`{workflow}:{stage}`, or a coding run's `{workflow}:coding`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_thread_id: Option<String>,
    /// The workflow stage the turn worked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_id: Option<String>,
    /// The step inside the stage: a requirements or coding step with its sequence number
    /// (`assess-1`, `design-1`), or a lifecycle producer attempt or review
    /// (`produce:r0:a1`, `review:r0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_id: Option<String>,
    /// The coding or requirements stage label when it differs from `stage_id` (e.g. `design`,
    /// `red`, `green`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    /// The Brain step's original raw role (e.g. `planner`, `implementer`), for debugging only.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "brainRole",
        alias = "brain_role"
    )]
    pub brain_role: Option<String>,
    /// Legacy `work_role` / `workRole` read from older stored records so totals, filters, and
    /// activity projection recover the real owner role; never serialized on new turns.
    #[serde(default, skip_serializing, rename = "work_role", alias = "workRole")]
    pub legacy_work_role: Option<String>,
    /// Legacy `routing_role` / `routingRole` read from older stored records; never serialized on
    /// new turns.
    #[serde(
        default,
        skip_serializing,
        rename = "routing_role",
        alias = "routingRole"
    )]
    pub legacy_routing_role: Option<String>,
    /// The model routing asked for, when the turn ran another (`model`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_model: Option<String>,
    /// The model Tamma launched the provider turn with, kept separate from `reported_model`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "launchedModel",
        alias = "launched_model"
    )]
    pub launched_model: Option<String>,
    /// The primary model authoritatively reported by the provider (`None` when unreported or
    /// ambiguous). Kept separate from `launched_model`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "reportedModel",
        alias = "reported_model"
    )]
    pub reported_model: Option<String>,
    /// Helper or subagent models billed alongside the primary `model` during this turn.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        rename = "auxModels",
        alias = "aux_models"
    )]
    pub aux_models: Vec<String>,
    /// Per-model token breakdown reported by the provider harness, priced per model.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        rename = "modelUsage",
        alias = "model_usage"
    )]
    pub model_usage: Vec<PricedModelUsage>,
    /// Whether the harness reported tokens per model (`"per_model"`) or as a single total with
    /// no per-model split (`"single_total"`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "tokenBreakdown",
        alias = "token_breakdown"
    )]
    pub token_breakdown: Option<TokenBreakdown>,
    /// How this turn's cost was obtained (`"provider_reported"`, `"model_priced"`, or `"unpriced"`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "costSource",
        alias = "cost_source"
    )]
    pub cost_source: Option<CostSource>,
    /// The turn resumed the provider's earlier session instead of starting a new one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub resumed: bool,
    /// The account's place in the ranking, when it was not the first (a fallback).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rank_position: Option<usize>,
    /// Why the accounts ranked ahead were passed over (`quota_exhausted`, `circuit_open`, ...;
    /// the first reason of the nearest one ahead).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    /// Time inside `duration_ms` the turn waited for a person to answer (approvals and
    /// questions), when it waited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person_wait_ms: Option<u64>,
    /// How a turn that did not complete ended (`failed`, as the turn's result says); left out
    /// for a completed turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// The error kind a turn that did not complete ended with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<crate::driver::ErrorKind>,
}

/// Facts about one finished turn, before pricing.
#[derive(Debug, Clone)]
pub struct TurnFacts {
    pub turn_id: String,
    pub at_ms: i64,
    pub project_id: Option<String>,
    pub run_id: Option<String>,
    pub role: String,
    pub agent_id: String,
    pub account_id: String,
    pub provider: String,
    pub billing: String,
    pub model: String,
    pub model_source: ModelSource,
    /// Separate pricing hint (e.g. launched or selected model) used when `model` is unresolved.
    /// Pricing via this hint always records [`cost_note::ESTIMATED_MODEL`] and [`CostBasis::Estimated`].
    pub pricing_model: Option<String>,
    /// Per-model token breakdowns reported by the provider, when available.
    pub model_usage: Vec<crate::driver::ModelTokenUsage>,
    /// Multiple models ran in this turn, but the harness reported only a single token total
    /// without a per-model split.
    pub multi_model_single_total: bool,
    pub tokens: TurnTokens,
    pub usage_source: UsageSource,
    pub duration_ms: Option<u64>,
    pub provider_reported_cost_micros: Option<Micros>,
    /// The turn was one model request, so its prompt size is that request's prompt size (and a
    /// context tier can be applied exactly).
    pub single_request: bool,
    /// How the reported numbers relate to a resumed native session.
    pub session_totals: SessionTotals,
}

/// How a turn's reported numbers relate to a resumed native session. Claude reports
/// session-wide totals (`total_cost_usd`, `modelUsage`); the hub turns them into the turn's
/// share against the session's previous totals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionTotals {
    /// The numbers are the turn's own: a new session, or a provider that reports per turn.
    TurnOwn,
    /// A resumed session's numbers less its previous totals. The reported cost is the
    /// turn's; per-model entries carry token shares and are not priced on their own. With
    /// `includes_unsettled`, the share also holds the spend of an earlier turn on the session
    /// that never settled ([`cost_note::INCLUDES_INTERRUPTED_TURN`]).
    Delta { includes_unsettled: bool },
    /// A resumed session whose previous totals are unknown: its numbers span earlier turns, so
    /// none was kept as the turn's. The turn is estimated with
    /// [`cost_note::SESSION_BASELINE_UNKNOWN`] and has no cost.
    BaselineUnknown,
    /// A resumed session whose share of the session totals disagrees with the figures its
    /// results gave for themselves: the session's counters started over and outgrew the
    /// previous totals, say. Recorded like [`SessionTotals::BaselineUnknown`], with
    /// [`cost_note::SESSION_COUNTERS_DISAGREE`] too.
    CountersDisagree,
    /// A resumed session with known previous totals whose result reported no
    /// `total_cost_usd`: its numbers span earlier turns, so none was kept as the turn's. Its
    /// spend is in the session's next total, which goes to the turn that reports it
    /// ([`cost_note::SESSION_TOTAL_NOT_REPORTED`]).
    TotalNotReported,
    /// The turn asked to resume one session and the result names another (a fork or a reset),
    /// which may carry history: its reported total is never charged as exact. Its tokens are
    /// priced per model as an estimate with [`cost_note::SESSION_CHANGED`].
    SessionChanged,
}

impl TurnUsageRecord {
    /// The canonical owner role whose model list actually ran this turn.
    ///
    /// For legacy records where a prompt cell overrode `role` (e.g. `role = "developer"`,
    /// `work_role = "architect"`, `routing_role = "planner"`) or where `role` used a legacy
    /// alias (`planner`, `implementer`, `orchestrator`), prefers `legacy_work_role`, then
    /// `legacy_routing_role`, then `role`, normalized through [`crate::roles::recorded_role`].
    pub fn effective_role(&self) -> String {
        let source = self
            .trace
            .legacy_work_role
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                self.trace
                    .legacy_routing_role
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or(self.role.as_str());
        crate::roles::recorded_role(Some(source))
    }

    /// Rewrites `self.role` in-place to [`Self::effective_role`] when reading stored records.
    pub fn normalize_role(&mut self) {
        self.role = self.effective_role();
    }

    /// The authoritative model identity for totals and UI grouping: only a provider-reported
    /// model names a model; legacy `selected`, `account_default`, `catalog`, and `unresolved`
    /// records all normalize to `"unknown"`.
    pub fn effective_model(&self) -> &str {
        if self.model_source == ModelSource::Reported {
            let trimmed = self.model.trim();
            if !trimmed.is_empty() {
                return trimmed;
            }
        }
        "unknown"
    }

    /// The effective cost of this turn in micro-USD: provider-reported cost first, else the
    /// stored per-model/table equivalent cost, else `None` (unpriced, never `$0`).
    pub fn effective_cost_micros(&self) -> Option<Micros> {
        self.provider_reported_cost_usd
            .as_deref()
            .and_then(parse_usd_micros)
            .or(self.equivalent_cost_micros)
    }

    /// Whether this turn has incomplete pricing (at least one contributing model or token bucket
    /// lacked both a provider-reported cost and a published/override rate).
    pub fn has_incomplete_pricing(&self) -> bool {
        if self.provider_reported_cost_usd.is_some()
            && self.trace.cost_source == Some(CostSource::ProviderReported)
        {
            return false;
        }
        self.cost_notes
            .iter()
            .any(|n| n == cost_note::INCOMPLETE_PRICING || n == cost_note::PRICE_UNKNOWN)
    }

    /// Populates the authoritative cost, breakdown, and reported-model fields on a
    /// `PROVIDER_RUN.FINISH.SUCCEEDED` / `PROVIDER_RUN.FINISH.FAILED` payload from this
    /// turn's single computed usage record.
    pub fn apply_to_finish_payload(&self, payload: &mut serde_json::Value) {
        payload["costMicros"] = serde_json::json!(self.equivalent_cost_micros);
        if let Some(usd) = &self.equivalent_cost_usd {
            payload["costUsd"] = serde_json::json!(usd);
        }
        if let Some(cs) = self.trace.cost_source {
            payload["costSource"] = serde_json::json!(cs);
        }
        payload["costBasis"] = serde_json::json!(self.cost_basis);
        if !self.cost_notes.is_empty() {
            payload["costNotes"] = serde_json::json!(&self.cost_notes);
        }
        if let Some(tb) = self.trace.token_breakdown {
            payload["tokenBreakdown"] = serde_json::json!(tb);
        }
        if !self.trace.model_usage.is_empty() {
            payload["modelUsage"] = serde_json::json!(&self.trace.model_usage);
        }
        if let Some(m) = &self.trace.launched_model {
            payload["launchedModel"] = serde_json::json!(m);
        }
        if self.model_source == ModelSource::Reported {
            payload["actualModel"] = serde_json::json!(&self.model);
        }
        if !self.trace.aux_models.is_empty() {
            payload["auxModels"] = serde_json::json!(&self.trace.aux_models);
        }
        payload["modelSource"] = serde_json::json!(self.model_source);
    }
}

fn parse_usd_micros(s: &str) -> Option<Micros> {
    let v: f64 = s.trim().parse().ok()?;
    (v.is_finite() && v >= 0.0).then(|| (v * 1_000_000.0).round() as Micros)
}

/// Canonical role id for records: legacy `orc` is `orchestrator`; empty is `agent`.
pub fn canonical_role(role: Option<&str>) -> String {
    match role.map(str::trim).filter(|r| !r.is_empty()) {
        None => "agent".into(),
        Some(r) if r.eq_ignore_ascii_case("orc") => "orchestrator".into(),
        Some(r) => r.to_ascii_lowercase(),
    }
}

/// `sonnet` → the discovered `claude-sonnet-4-5`, when the alias names exactly one model.
/// An id that is itself in the catalog always wins (`gpt-5` never becomes `gpt-5-mini`).
fn resolve_alias(model: &str, discovered: &[String]) -> String {
    if let Some(exact) = discovered.iter().find(|m| m.eq_ignore_ascii_case(model)) {
        return exact.clone();
    }
    let lower = model.to_ascii_lowercase();
    let hits: Vec<&String> = discovered
        .iter()
        .filter(|m| {
            let m = m.to_ascii_lowercase();
            m != lower && m.contains(&lower)
        })
        .collect();
    match hits.as_slice() {
        [one] => (*one).clone(),
        _ => model.to_owned(),
    }
}

/// Resolves a non-authoritative pricing hint (e.g. launched model) against the account's
/// discovered catalog only when the alias matches unambiguously.
pub fn resolve_pricing_hint(model: &str, discovered: &[String]) -> String {
    resolve_alias(model, discovered)
}

/// The model a turn is recorded and priced by: the reported model, else the resolved one (see
/// [`ModelSource`], which says which; only `Reported` is the model that ran). Never empty.
pub fn resolve_model(
    reported: Option<&str>,
    selected: &str,
    account_default: Option<&str>,
    discovered: &[String],
    tool: &str,
) -> (String, ModelSource) {
    let clean = |s: &str| {
        let t = s.trim();
        (!t.is_empty()).then(|| t.to_owned())
    };
    if let Some(m) = reported.and_then(clean) {
        return (m, ModelSource::Reported);
    }
    let default = account_default.and_then(clean);
    if let Some(m) = clean(selected) {
        let source = if default.as_deref() == Some(m.as_str()) {
            ModelSource::AccountDefault
        } else {
            ModelSource::Selected
        };
        return (resolve_alias(&m, discovered), source);
    }
    if let Some(default) = default {
        return (
            resolve_alias(&default, discovered),
            ModelSource::AccountDefault,
        );
    }
    if let Some(m) = discovered.first().and_then(|m| clean(m)) {
        return (m, ModelSource::Catalog);
    }
    let tool = clean(tool).unwrap_or_else(|| "agent".into());
    (format!("{tool}-default"), ModelSource::Unresolved)
}

fn part(tokens: u64, usd_per_mtok: f64) -> Option<i128> {
    let num = i128::from(tokens).checked_mul(i128::from(micros_per_mtok(usd_per_mtok)))?;
    Some((num + 999_999).div_euclid(1_000_000))
}

/// Why a cost is not a plain list price (stored with the record).
pub mod cost_note {
    /// No published price for the model in the table in force.
    pub const PRICE_UNKNOWN: &str = "price_unknown";
    /// The price came from a model family, not the exact model.
    pub const FAMILY_PRICE: &str = "family_price";
    /// Some billed token kinds were not reported.
    pub const TOKENS_MISSING: &str = "tokens_missing";
    /// The tool reported no billed token counts at all.
    pub const TOKENS_NOT_REPORTED: &str = "tokens_not_reported";
    /// A price used for tokens this turn is derived, not published.
    pub const DERIVED_PRICE: &str = "derived_price";
    /// The turn's prompt total crossed a context price tier, but the turn spanned several
    /// requests whose individual prompt sizes are not known, so the standard price was used.
    pub const LONG_CONTEXT_POSSIBLE: &str = "long_context_possible";
    /// The actual model that ran was not authoritatively reported; the cost was estimated from
    /// the launched/configured model hint instead.
    pub const ESTIMATED_MODEL: &str = "estimated_model";
    /// Multiple models were observed during the turn, but the harness reported only a single
    /// combined token total without a per-model split.
    pub const SINGLE_TOTAL_MULTI_MODEL: &str = "single_total_multi_model";
    /// Some contributing model(s) in this turn were priced while another contributing model or
    /// unattributed token remainder lacked a rate, so the stored cost is only a partial total.
    pub const INCOMPLETE_PRICING: &str = "incomplete_pricing";
    /// Per-model reported entries disagreed with the provider-reported turn total; the turn's
    /// authoritative cost is the provider-reported total and entries are shown as reported.
    pub const SPLIT_MISMATCH: &str = "split_mismatch";
    /// The turn resumed a session whose previous totals are unknown, so the session-wide numbers
    /// it reported could not be split into this turn's share: its tokens and cost are unknown.
    pub const SESSION_BASELINE_UNKNOWN: &str = "session_baseline_unknown";
    /// With [`SESSION_BASELINE_UNKNOWN`]: the turn's share of its session's totals disagreed
    /// with the figures its results gave for themselves, so neither was kept as the turn's.
    pub const SESSION_COUNTERS_DISAGREE: &str = "session_counters_disagree";
    /// The turn resumed one session and the result named another, so its reported total may
    /// carry history: the cost is its tokens priced per model, an estimate.
    pub const SESSION_CHANGED: &str = "session_changed";
    /// The turn resumed a session with known previous totals but reported no session total:
    /// its cost and tokens are unknown here, and its spend goes to the session's next turn.
    pub const SESSION_TOTAL_NOT_REPORTED: &str = "session_total_not_reported";
    /// The turn's share of its session includes the spend of an earlier turn on the session
    /// that was interrupted or failed before reporting a total.
    pub const INCLUDES_INTERRUPTED_TURN: &str = "includes_interrupted_turn";
}

fn push_unique(notes: &mut Vec<String>, note: &str) {
    if !notes.iter().any(|n| n == note) {
        notes.push(note.to_owned());
    }
}

fn price_tokens_for_model(
    r: &crate::pricing::ResolvedPrice,
    tokens: TurnTokens,
    single_request: bool,
    notes: &mut Vec<String>,
    tier: &mut Option<u64>,
) -> (i128, bool, bool, UnitPrices) {
    let prompt = [tokens.input, tokens.cache_read, tokens.cache_write]
        .iter()
        .filter_map(|t| t.0)
        .fold(0u64, u64::saturating_add);
    // The highest context tier the prompt crosses.
    let crossed = r
        .tiers
        .iter()
        .filter(|t| prompt > t.above_prompt_tokens)
        .max_by_key(|t| t.above_prompt_tokens);
    let p = match crossed {
        Some(t) if single_request => {
            *tier = Some(t.above_prompt_tokens);
            UnitPrices {
                input: t.prices.input.or(r.prices.input),
                output: t.prices.output.or(r.prices.output),
                cache_read: t.prices.cache_read.or(r.prices.cache_read),
                cache_write: t.prices.cache_write.or(r.prices.cache_write),
            }
        }
        Some(_) => {
            push_unique(notes, cost_note::LONG_CONTEXT_POSSIBLE);
            r.prices
        }
        None => r.prices,
    };
    let output = match (tokens.output.0, tokens.reasoning.0) {
        (Some(o), Some(x)) => Some(o.saturating_add(x)),
        (o, x) => o.or(x),
    };
    let kinds = [
        ("input", tokens.input.0, p.input),
        ("output", output, p.output),
        ("cache_read", tokens.cache_read.0, p.cache_read),
        ("cache_write", tokens.cache_write.0, p.cache_write),
    ];
    let mut total: i128 = 0;
    let mut counted = false;
    let mut missing = false;
    let mut overflow = false;
    let mut derived_used = false;
    for (kind, tok, price) in kinds {
        let Some(price) = price else { continue };
        match tok {
            Some(n) => {
                counted = true;
                derived_used |= n > 0 && r.derived.iter().any(|d| d == kind);
                match part(n, price).and_then(|v| total.checked_add(v)) {
                    Some(t) => total = t,
                    None => overflow = true,
                }
            }
            None => missing = true,
        }
    }
    if !r.exact {
        push_unique(notes, cost_note::FAMILY_PRICE);
    }
    if missing {
        push_unique(notes, cost_note::TOKENS_MISSING);
    }
    if derived_used {
        push_unique(notes, cost_note::DERIVED_PRICE);
    }
    (total, counted, overflow, p)
}

/// Prices one turn with `pricing` (see [`CostBasis`] and [`cost_note`] for the rules).
pub fn price_turn(pricing: &Pricing, f: TurnFacts) -> TurnUsageRecord {
    let mut notes: Vec<String> = Vec::new();
    let mut tier: Option<u64> = None;
    let mut priced_entries: Vec<PricedModelUsage> = Vec::new();
    let mut all_entries_provider_reported = false;

    match f.session_totals {
        SessionTotals::SessionChanged => push_unique(&mut notes, cost_note::SESSION_CHANGED),
        SessionTotals::CountersDisagree => {
            push_unique(&mut notes, cost_note::SESSION_COUNTERS_DISAGREE);
        }
        _ => {}
    }
    let session_delta = matches!(f.session_totals, SessionTotals::Delta { .. });
    let unsplit_note = match f.session_totals {
        SessionTotals::BaselineUnknown | SessionTotals::CountersDisagree => {
            Some(cost_note::SESSION_BASELINE_UNKNOWN)
        }
        SessionTotals::TotalNotReported => Some(cost_note::SESSION_TOTAL_NOT_REPORTED),
        _ => None,
    };
    let (resolved, mut cost, mut basis, prices) = if let Some(note) = unsplit_note {
        push_unique(&mut notes, note);
        (None, None, CostBasis::Estimated, UnitPrices::default())
    } else if !f.model_usage.is_empty() {
        let mut sum_input = 0u64;
        let mut sum_output = 0u64;
        let mut sum_cache_read = 0u64;
        let mut sum_cache_write = 0u64;
        let mut sum_reasoning = 0u64;
        for entry in &f.model_usage {
            sum_input = sum_input.saturating_add(entry.usage.input_tokens);
            sum_output = sum_output.saturating_add(entry.usage.output_tokens);
            sum_cache_read = sum_cache_read.saturating_add(entry.usage.cached_input_tokens);
            sum_cache_write = sum_cache_write.saturating_add(entry.usage.cache_write_input_tokens);
            sum_reasoning = sum_reasoning.saturating_add(entry.usage.reasoning_tokens);
        }
        let mut total: i128 = 0;
        let mut counted = false;
        let mut overflow = false;
        let mut any_unpriced = false;
        let mut any_provider_reported_entry = false;
        let mut all_nonzero_provider_reported = true;
        let mut chosen_resolved: Option<crate::pricing::ResolvedPrice> = None;
        let mut chosen_prices = UnitPrices::default();
        let single_entry_req = f.single_request && f.model_usage.len() == 1;

        for entry in &f.model_usage {
            // Keep channel availability strictly per message/model entry; never mark a channel
            // reported on one model just because another model or top-level field reported it.
            let entry_tokens = TurnTokens::from_usage(&entry.usage, entry.reported);
            // A resumed session's share has its cost on the turn: a model's tokens are not
            // priced into a split that could disagree with it.
            let res = (!session_delta)
                .then(|| pricing.resolve(&entry.model))
                .flatten();
            let mut model_priced_cost: Option<Micros> = None;
            if let Some(ref res) = res {
                let mut entry_notes = Vec::new();
                let (sub_total, sub_counted, sub_overflow, sub_prices) = price_tokens_for_model(
                    res,
                    entry_tokens,
                    single_entry_req,
                    &mut entry_notes,
                    &mut tier,
                );
                if entry.reported_cost_micros.is_none() {
                    for n in entry_notes {
                        push_unique(&mut notes, &n);
                    }
                }
                if !sub_overflow && sub_counted {
                    model_priced_cost = Micros::try_from(sub_total).ok();
                } else if sub_overflow {
                    overflow = true;
                }
                let is_primary = f.model_source == ModelSource::Reported
                    && entry.model.eq_ignore_ascii_case(&f.model);
                if chosen_resolved.is_none() || is_primary {
                    chosen_resolved = Some(res.clone());
                    chosen_prices = sub_prices;
                }
            }

            let (entry_cost, entry_source) = if let Some(rep) = entry.reported_cost_micros {
                any_provider_reported_entry = true;
                (Some(rep), CostSource::ProviderReported)
            } else if let Some(mc) = model_priced_cost {
                if entry.usage.total() > 0 {
                    all_nonzero_provider_reported = false;
                }
                (Some(mc), CostSource::ModelPriced)
            } else {
                if entry.usage.total() > 0 || f.model_usage.len() == 1 {
                    all_nonzero_provider_reported = false;
                    if f.provider_reported_cost_micros.is_none() {
                        push_unique(&mut notes, cost_note::PRICE_UNKNOWN);
                        any_unpriced = true;
                    }
                }
                (None, CostSource::Unpriced)
            };

            if let Some(c) = entry_cost {
                counted = true;
                match total.checked_add(i128::from(c)) {
                    Some(t) => total = t,
                    None => overflow = true,
                }
            }
            priced_entries.push(PricedModelUsage {
                model: entry.model.clone(),
                usage: entry.usage,
                reported: entry.reported,
                cost_micros: entry_cost,
                cost_usd: entry_cost.map(format_usd),
                cost_source: entry_source,
            });
        }
        all_entries_provider_reported =
            any_provider_reported_entry && all_nonzero_provider_reported;

        // Residual top-level tokens that exceed the per-model sum mean the harness omitted model
        // attribution for those tokens: keep them as their own `"unknown"` unpriced entry instead
        // of inventing a model rate or silently dropping them from per-model consumers.
        let has_remainder = [
            (f.tokens.input.0, sum_input),
            (f.tokens.output.0, sum_output),
            (f.tokens.cache_read.0, sum_cache_read),
            (f.tokens.cache_write.0, sum_cache_write),
            (f.tokens.reasoning.0, sum_reasoning),
        ]
        .into_iter()
        .any(|(top, sum)| top.is_some_and(|t| t > sum));
        if has_remainder {
            all_entries_provider_reported = false;
            let rem_val = |top: TokenCount, sum: u64| top.0.map_or(0, |t| t.saturating_sub(sum));
            let rem_usage = TokenUsage {
                input_tokens: rem_val(f.tokens.input, sum_input),
                output_tokens: rem_val(f.tokens.output, sum_output),
                cached_input_tokens: rem_val(f.tokens.cache_read, sum_cache_read),
                cache_write_input_tokens: rem_val(f.tokens.cache_write, sum_cache_write),
                reasoning_tokens: rem_val(f.tokens.reasoning, sum_reasoning),
            };
            let rem_reported = crate::driver::UsageReported {
                input: f.tokens.input.0.is_some(),
                output: f.tokens.output.0.is_some(),
                cache_read: f.tokens.cache_read.0.is_some(),
                cache_write: f.tokens.cache_write.0.is_some(),
            };
            priced_entries.push(PricedModelUsage {
                model: "unknown".to_owned(),
                usage: rem_usage,
                reported: rem_reported.any().then_some(rem_reported),
                cost_micros: None,
                cost_usd: None,
                cost_source: CostSource::Unpriced,
            });
            if f.provider_reported_cost_micros.is_none() {
                push_unique(&mut notes, cost_note::PRICE_UNKNOWN);
                any_unpriced = true;
            }
        }

        let cost = (counted && !overflow)
            .then(|| Micros::try_from(total).ok())
            .flatten();
        if any_unpriced && cost.is_some() {
            push_unique(&mut notes, cost_note::INCOMPLETE_PRICING);
        }
        let basis = match cost {
            None => {
                if !f.tokens.any_reported() {
                    push_unique(&mut notes, cost_note::TOKENS_NOT_REPORTED);
                    CostBasis::NotReported
                } else {
                    CostBasis::Estimated
                }
            }
            Some(_) if notes.is_empty() => CostBasis::ListPrice,
            Some(_) => CostBasis::Estimated,
        };
        (chosen_resolved, cost, basis, chosen_prices)
    } else {
        let pricing_key = f.pricing_model.as_deref().unwrap_or(&f.model);
        let resolved = pricing.resolve(pricing_key);
        let (cost, basis, prices) = match &resolved {
            None => {
                if f.provider_reported_cost_micros.is_none() {
                    push_unique(&mut notes, cost_note::PRICE_UNKNOWN);
                }
                let basis = if f.tokens.any_reported() {
                    CostBasis::Estimated
                } else {
                    push_unique(&mut notes, cost_note::TOKENS_NOT_REPORTED);
                    CostBasis::NotReported
                };
                (None, basis, UnitPrices::default())
            }
            Some(r) => {
                let (total, counted, overflow, p) =
                    price_tokens_for_model(r, f.tokens, f.single_request, &mut notes, &mut tier);
                let cost = (counted && !overflow)
                    .then(|| Micros::try_from(total).ok())
                    .flatten();
                if cost.is_some() && f.model_source != ModelSource::Reported {
                    push_unique(&mut notes, cost_note::ESTIMATED_MODEL);
                }
                if cost.is_some() && f.multi_model_single_total {
                    push_unique(&mut notes, cost_note::SINGLE_TOTAL_MULTI_MODEL);
                }
                let basis = match cost {
                    None => {
                        push_unique(&mut notes, cost_note::TOKENS_NOT_REPORTED);
                        CostBasis::NotReported
                    }
                    Some(_) if notes.is_empty() => CostBasis::ListPrice,
                    Some(_) => CostBasis::Estimated,
                };
                (cost, basis, p)
            }
        };
        (resolved, cost, basis, prices)
    };

    // Provider-reported cost is authoritative over table pricing (provider -> model price -> unknown).
    // Never rewrite any entry's reported cost and never allocate/distribute a turn-level cost
    // across model entries:
    // - If a single named model ran the whole turn, tie the reported total to that entry.
    // - If entries have their own reported costs that disagree with the turn total (e.g. $0.30 +
    //   $0.20 vs $0.42, or $0.30 + unpriced helper vs $0.42), show entries as reported and flag
    //   `split_mismatch` — never add both, never compute a share.
    // - If no entry has a reported cost (a completely untied turn-level total), keep that reported
    //   total as its own `"unknown"` entry and leave uncovered model entries unpriced.
    if let Some(rep_cost) = f.provider_reported_cost_micros {
        if !priced_entries.is_empty() {
            if priced_entries.len() == 1
                && priced_entries[0].cost_source != CostSource::ProviderReported
                && priced_entries[0].model != "unknown"
            {
                priced_entries[0].cost_micros = Some(rep_cost);
                priced_entries[0].cost_usd = Some(format_usd(rep_cost));
                priced_entries[0].cost_source = CostSource::ProviderReported;
            } else {
                // Keep each entry's own cost (whether provider-reported or priced from its own
                // tokens); never erase an entry's priced cost and never compute shares. When no
                // entry has a cost at all, attach the untied turn total under `"unknown"`;
                // otherwise keep the authoritative turn total and flag `split_mismatch` whenever
                // entries disagree with it or leave any entry unpriced.
                let any_entry_cost = priced_entries.iter().any(|e| e.cost_micros.is_some());
                let any_entry_unpriced = priced_entries.iter().any(|e| e.cost_micros.is_none());
                let entry_cost_sum: i64 = priced_entries
                    .iter()
                    .filter_map(|e| e.cost_micros)
                    .fold(0i64, |acc, v| acc.saturating_add(v));
                if !any_entry_cost {
                    priced_entries.push(PricedModelUsage {
                        model: "unknown".to_owned(),
                        usage: TokenUsage::default(),
                        reported: Some(crate::driver::UsageReported::all()),
                        cost_micros: Some(rep_cost),
                        cost_usd: Some(format_usd(rep_cost)),
                        cost_source: CostSource::ProviderReported,
                    });
                } else if entry_cost_sum != rep_cost || any_entry_unpriced {
                    push_unique(&mut notes, cost_note::SPLIT_MISMATCH);
                }
            }
        }
        notes.retain(|n| n != cost_note::PRICE_UNKNOWN && n != cost_note::INCOMPLETE_PRICING);
        cost = Some(rep_cost);
        if basis != CostBasis::NotReported && notes.is_empty() {
            basis = CostBasis::ListPrice;
        }
    }
    // The share is still exact: the note says whose spend it holds, not that it is estimated.
    if f.session_totals
        == (SessionTotals::Delta {
            includes_unsettled: true,
        })
    {
        push_unique(&mut notes, cost_note::INCLUDES_INTERRUPTED_TURN);
    }

    let token_breakdown = if !priced_entries.is_empty() {
        Some(TokenBreakdown::PerModel)
    } else if f.tokens.any_reported() {
        Some(TokenBreakdown::SingleTotal)
    } else {
        None
    };
    let cost_source = if f.provider_reported_cost_micros.is_some() || all_entries_provider_reported
    {
        Some(CostSource::ProviderReported)
    } else if cost.is_some() {
        Some(CostSource::ModelPriced)
    } else {
        Some(CostSource::Unpriced)
    };
    TurnUsageRecord {
        record_version: RECORD_VERSION,
        turn_id: f.turn_id,
        at_ms: f.at_ms,
        project_id: f.project_id,
        run_id: f.run_id,
        role: f.role,
        agent_id: f.agent_id,
        account_id: f.account_id,
        provider: f.provider,
        billing: f.billing,
        model: f.model,
        model_source: f.model_source,
        tokens: f.tokens,
        usage_source: f.usage_source,
        duration_ms: f.duration_ms,
        equivalent_cost_micros: cost,
        equivalent_cost_usd: cost.map(format_usd),
        cost_basis: basis,
        price_table_version: pricing.version().to_owned(),
        price_source: resolved.as_ref().map(|r| r.source),
        price_model: resolved.map(|r| r.model),
        cost_notes: notes,
        price_tier_above_tokens: tier,
        unit_prices_per_mtok: prices,
        provider_reported_cost_usd: f.provider_reported_cost_micros.map(format_usd),
        trace: TurnTrace {
            model_usage: priced_entries,
            token_breakdown,
            cost_source,
            ..TurnTrace::default()
        },
    }
}

// -------------------------------------------------------------------------------------------
// Totals.
// -------------------------------------------------------------------------------------------

/// A totals dimension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupBy {
    Run,
    Role,
    Agent,
    Account,
    Project,
    Model,
    /// UTC calendar day (`2026-11-30`).
    Day,
    /// ISO week, UTC (`2026-W49`).
    Week,
}

impl GroupBy {
    pub const ALL: [GroupBy; 8] = [
        GroupBy::Run,
        GroupBy::Role,
        GroupBy::Agent,
        GroupBy::Account,
        GroupBy::Project,
        GroupBy::Model,
        GroupBy::Day,
        GroupBy::Week,
    ];

    fn key(self, r: &TurnUsageRecord) -> String {
        let or_none = |v: &Option<String>| v.clone().unwrap_or_else(|| "none".into());
        match self {
            GroupBy::Run => or_none(&r.run_id),
            GroupBy::Role => r.effective_role(),
            GroupBy::Agent => r.agent_id.clone(),
            GroupBy::Account => r.account_id.clone(),
            GroupBy::Project => or_none(&r.project_id),
            GroupBy::Model => r.effective_model().to_owned(),
            GroupBy::Day => crate::clock::period_keys(r.at_ms).0,
            GroupBy::Week => iso_week(r.at_ms),
        }
    }
}

/// `YYYY-Www` for a Unix-millisecond instant (UTC).
pub fn iso_week(ms: i64) -> String {
    let dt = time::OffsetDateTime::from_unix_timestamp(ms.div_euclid(1000))
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
    let (year, week, _) = dt.date().to_iso_week_date();
    format!("{year:04}-W{week:02}")
}

/// Reported token sums plus how many turns left each kind unreported.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenTotals {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub reasoning: u64,
    pub input_not_reported: u64,
    pub output_not_reported: u64,
    pub cache_read_not_reported: u64,
    pub cache_write_not_reported: u64,
}

/// One totals row.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Totals {
    pub key: String,
    pub turns: u64,
    pub tokens: TokenTotals,
    /// Sum of the stored equivalent costs (turns without one add nothing).
    pub equivalent_cost_micros: Micros,
    pub equivalent_cost_usd: String,
    pub list_price_turns: u64,
    pub estimated_turns: u64,
    pub not_reported_turns: u64,
    /// Turns whose model had no price in the table in force (no cost was added for them).
    #[serde(default)]
    pub price_unknown_turns: u64,
    /// Turns whose pricing is incomplete (at least one contributing model or token bucket lacked
    /// both a provider-reported cost and a rate).
    #[serde(default)]
    pub incomplete_pricing_turns: u64,
    /// Turns that carried a known cost (reported or priced, even if $0.00). Distinguishes a true
    /// $0.00 total from a bucket where no turn had a known cost (`0` -> render `"unknown"`).
    #[serde(default)]
    pub cost_known_turns: u64,
    /// Turns that resumed a session whose previous totals were lost: their cost and tokens are
    /// unknown, so the cost of a bucket that holds one is incomplete.
    #[serde(default)]
    pub session_baseline_unknown_turns: u64,
    /// Turns whose cost includes the spend of an earlier, interrupted turn of their session
    /// (which may have belonged to another run).
    #[serde(default)]
    pub includes_interrupted_turns: u64,
    /// Turns that resumed a session and were answered under another one: their cost is an
    /// estimate from their tokens.
    #[serde(default)]
    pub session_changed_turns: u64,
    /// Those models' ids (sorted, at most 32), so the table can be filled in.
    #[serde(default)]
    pub unpriced_models: Vec<String>,
    pub duration_ms: u64,
    /// Price-table versions the summed records were priced with.
    pub price_table_versions: Vec<String>,
}

impl Totals {
    fn add(&mut self, r: &TurnUsageRecord) {
        let t = &mut self.tokens;
        let sum = |count: TokenCount, total: &mut u64, missing: &mut u64| match count.0 {
            Some(n) => *total = total.saturating_add(n),
            None => *missing += 1,
        };
        sum(r.tokens.input, &mut t.input, &mut t.input_not_reported);
        sum(r.tokens.output, &mut t.output, &mut t.output_not_reported);
        sum(
            r.tokens.cache_read,
            &mut t.cache_read,
            &mut t.cache_read_not_reported,
        );
        sum(
            r.tokens.cache_write,
            &mut t.cache_write,
            &mut t.cache_write_not_reported,
        );
        if let Some(n) = r.tokens.reasoning.0 {
            t.reasoning = t.reasoning.saturating_add(n);
        }
        self.turns += 1;
        let effective = r.effective_cost_micros();
        if effective.is_some() {
            self.cost_known_turns += 1;
        }
        self.equivalent_cost_micros = self
            .equivalent_cost_micros
            .saturating_add(effective.unwrap_or(0));
        match r.cost_basis {
            CostBasis::ListPrice => self.list_price_turns += 1,
            CostBasis::Estimated => self.estimated_turns += 1,
            CostBasis::NotReported => self.not_reported_turns += 1,
        }
        if r.has_incomplete_pricing() {
            self.incomplete_pricing_turns += 1;
        }
        let noted = |note: &str| r.cost_notes.iter().any(|n| n == note);
        if noted(cost_note::SESSION_BASELINE_UNKNOWN) {
            self.session_baseline_unknown_turns += 1;
        }
        if noted(cost_note::INCLUDES_INTERRUPTED_TURN) {
            self.includes_interrupted_turns += 1;
        }
        if noted(cost_note::SESSION_CHANGED) {
            self.session_changed_turns += 1;
        }
        if r.cost_notes.iter().any(|n| n == cost_note::PRICE_UNKNOWN) {
            self.price_unknown_turns += 1;
            let unpriced_from_splits: Vec<&str> = r
                .trace
                .model_usage
                .iter()
                .filter(|e| {
                    e.cost_source == CostSource::Unpriced
                        && (e.usage.total() > 0 || r.trace.model_usage.len() == 1)
                })
                .map(|e| e.model.as_str())
                .collect();
            if unpriced_from_splits.is_empty() {
                let model = r.effective_model().to_owned();
                if self.unpriced_models.len() < 32 && !self.unpriced_models.contains(&model) {
                    self.unpriced_models.push(model);
                    self.unpriced_models.sort();
                }
            } else {
                for m in unpriced_from_splits {
                    if self.unpriced_models.len() < 32
                        && !self.unpriced_models.iter().any(|x| x == m)
                    {
                        self.unpriced_models.push(m.to_owned());
                        self.unpriced_models.sort();
                    }
                }
            }
        }
        self.duration_ms = self.duration_ms.saturating_add(r.duration_ms.unwrap_or(0));
        if !self.price_table_versions.contains(&r.price_table_version) {
            self.price_table_versions
                .push(r.price_table_version.clone());
            self.price_table_versions.sort();
        }
    }

    fn add_model_split(
        &mut self,
        r: &TurnUsageRecord,
        entry: &PricedModelUsage,
        first_for_model_in_turn: bool,
        first_known_cost_for_model_in_turn: bool,
    ) {
        let entry_tokens = TurnTokens::from_usage(&entry.usage, entry.reported);
        let t = &mut self.tokens;
        let sum = |count: TokenCount, total: &mut u64, missing: &mut u64| match count.0 {
            Some(n) => *total = total.saturating_add(n),
            None => *missing += 1,
        };
        sum(entry_tokens.input, &mut t.input, &mut t.input_not_reported);
        sum(
            entry_tokens.output,
            &mut t.output,
            &mut t.output_not_reported,
        );
        sum(
            entry_tokens.cache_read,
            &mut t.cache_read,
            &mut t.cache_read_not_reported,
        );
        sum(
            entry_tokens.cache_write,
            &mut t.cache_write,
            &mut t.cache_write_not_reported,
        );
        if let Some(n) = entry_tokens.reasoning.0 {
            t.reasoning = t.reasoning.saturating_add(n);
        }
        if first_for_model_in_turn {
            self.turns += 1;
            let noted = |note: &str| r.cost_notes.iter().any(|n| n == note);
            if noted(cost_note::INCLUDES_INTERRUPTED_TURN) {
                self.includes_interrupted_turns += 1;
            }
            if noted(cost_note::SESSION_CHANGED) {
                self.session_changed_turns += 1;
            }
        }
        if first_known_cost_for_model_in_turn {
            self.cost_known_turns += 1;
        }
        self.equivalent_cost_micros = self
            .equivalent_cost_micros
            .saturating_add(entry.cost_micros.unwrap_or(0));
        match entry.cost_source {
            CostSource::ProviderReported => {
                if first_for_model_in_turn {
                    self.list_price_turns += 1;
                }
            }
            CostSource::ModelPriced => {
                if first_for_model_in_turn {
                    match r.cost_basis {
                        CostBasis::ListPrice => self.list_price_turns += 1,
                        CostBasis::Estimated => self.estimated_turns += 1,
                        CostBasis::NotReported => self.not_reported_turns += 1,
                    }
                }
            }
            // A resumed Claude turn's token shares carry no cost of their own: the cost is the
            // provider-reported share on the turn, so they are not unpriced models.
            CostSource::Unpriced if r.trace.cost_source == Some(CostSource::ProviderReported) => {
                if first_for_model_in_turn {
                    match r.cost_basis {
                        CostBasis::ListPrice => self.list_price_turns += 1,
                        CostBasis::Estimated => self.estimated_turns += 1,
                        CostBasis::NotReported => self.not_reported_turns += 1,
                    }
                }
            }
            CostSource::Unpriced => {
                if entry.usage.total() > 0 {
                    if first_for_model_in_turn {
                        self.estimated_turns += 1;
                    }
                    self.price_unknown_turns += 1;
                    self.incomplete_pricing_turns += 1;
                    if self.unpriced_models.len() < 32
                        && !self.unpriced_models.contains(&entry.model)
                    {
                        self.unpriced_models.push(entry.model.clone());
                        self.unpriced_models.sort();
                    }
                } else if first_for_model_in_turn {
                    self.not_reported_turns += 1;
                }
            }
        }
        if !self.price_table_versions.contains(&r.price_table_version) {
            self.price_table_versions
                .push(r.price_table_version.clone());
            self.price_table_versions.sort();
        }
    }

    fn finish(mut self) -> Self {
        self.equivalent_cost_usd = format_usd(self.equivalent_cost_micros);
        self
    }
}

/// Filter for [`summarize`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TotalsFilter {
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    /// Inclusive lower bound, Unix ms.
    #[serde(default)]
    pub since_ms: Option<i64>,
    /// Exclusive upper bound, Unix ms.
    #[serde(default)]
    pub until_ms: Option<i64>,
}

impl TotalsFilter {
    pub fn matches(&self, r: &TurnUsageRecord) -> bool {
        let eq = |want: &Option<String>, have: Option<&str>| {
            want.as_deref().is_none_or(|w| Some(w) == have)
        };
        let role_matches = self
            .role
            .as_deref()
            .is_none_or(|w| crate::roles::recorded_role(Some(w)) == r.effective_role());
        eq(&self.project_id, r.project_id.as_deref())
            && eq(&self.run_id, r.run_id.as_deref())
            && eq(&self.account_id, Some(&r.account_id))
            && role_matches
            && self.since_ms.is_none_or(|s| r.at_ms >= s)
            && self.until_ms.is_none_or(|u| r.at_ms < u)
    }
}

/// Totals for the filtered records: the overall row plus one row list per requested dimension.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub total: Totals,
    pub groups: BTreeMap<GroupBy, Vec<Totals>>,
}

/// Adds stored records. Duplicate `turn_id`s are counted once (the first wins).
pub fn summarize<'a>(
    records: impl IntoIterator<Item = &'a TurnUsageRecord>,
    filter: &TotalsFilter,
    group_by: &[GroupBy],
) -> Summary {
    let mut seen = std::collections::HashSet::new();
    let mut total = Totals {
        key: "total".into(),
        ..Totals::default()
    };
    let mut groups: BTreeMap<GroupBy, BTreeMap<String, Totals>> = BTreeMap::new();
    for r in records {
        if !filter.matches(r) || !seen.insert(r.turn_id.clone()) {
            continue;
        }
        total.add(r);
        for g in group_by {
            if *g == GroupBy::Model && !r.trace.model_usage.is_empty() {
                let mut seen_models = std::collections::HashSet::new();
                let mut seen_known_cost = std::collections::HashSet::new();
                for entry in &r.trace.model_usage {
                    let key = entry.model.clone();
                    let first = seen_models.insert(entry.model.as_str());
                    let first_known =
                        entry.cost_micros.is_some() && seen_known_cost.insert(entry.model.as_str());
                    groups
                        .entry(*g)
                        .or_default()
                        .entry(key.clone())
                        .or_insert_with(|| Totals {
                            key,
                            ..Totals::default()
                        })
                        .add_model_split(r, entry, first, first_known);
                }
                continue;
            }
            let key = g.key(r);
            groups
                .entry(*g)
                .or_default()
                .entry(key.clone())
                .or_insert_with(|| Totals {
                    key,
                    ..Totals::default()
                })
                .add(r);
        }
    }
    Summary {
        total: total.finish(),
        groups: group_by
            .iter()
            .map(|g| {
                let rows = groups
                    .remove(g)
                    .unwrap_or_default()
                    .into_values()
                    .map(Totals::finish)
                    .collect();
                (*g, rows)
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pricing::{PriceTable, Pricing};

    fn facts(turn: &str, role: &str, model: &str, tokens: TurnTokens) -> TurnFacts {
        TurnFacts {
            turn_id: turn.into(),
            at_ms: 1_795_910_399_000,
            project_id: Some("p1".into()),
            run_id: Some("run-1".into()),
            role: role.into(),
            agent_id: format!("agent-{role}"),
            account_id: "claude-main".into(),
            provider: "anthropic".into(),
            billing: "subscription".into(),
            model: model.into(),
            model_source: ModelSource::Reported,
            pricing_model: None,
            model_usage: Vec::new(),
            multi_model_single_total: false,
            tokens,
            usage_source: UsageSource::Turn,
            duration_ms: Some(1_000),
            provider_reported_cost_micros: None,
            single_request: false,
            session_totals: SessionTotals::TurnOwn,
        }
    }

    fn full(input: u64, output: u64, read: u64, write: u64) -> TurnTokens {
        TurnTokens {
            input: TokenCount::reported(input),
            output: TokenCount::reported(output),
            cache_read: TokenCount::reported(read),
            cache_write: TokenCount::reported(write),
            reasoning: TokenCount::NOT_REPORTED,
        }
    }

    #[test]
    fn cost_uses_the_table_and_stores_version_and_unit_prices() {
        let p = Pricing::shipped();
        let r = price_turn(
            &p,
            facts(
                "t1",
                "implementer",
                "claude-sonnet-4-5",
                full(1_000_000, 100_000, 2_000_000, 10_000),
            ),
        );
        // 1M × $3 + 0.1M × $15 + 2M × $0.30 + 0.01M × $3.75.
        assert_eq!(
            r.equivalent_cost_micros,
            Some(3_000_000 + 1_500_000 + 600_000 + 37_500)
        );
        assert_eq!(r.equivalent_cost_usd.as_deref(), Some("5.137500"));
        assert_eq!(r.cost_basis, CostBasis::ListPrice);
        assert_eq!(r.price_table_version, p.version());
        assert_eq!(r.unit_prices_per_mtok.input, Some(3.0));
        assert_eq!(r.unit_prices_per_mtok.output, Some(15.0));
        assert_eq!(r.unit_prices_per_mtok.cache_read, Some(0.3));
        assert_eq!(r.unit_prices_per_mtok.cache_write, Some(3.75));
        assert_eq!(r.price_source, Some(PriceSource::Table));
    }

    #[test]
    fn not_reported_is_not_zero() {
        let u = TokenUsage {
            input_tokens: 120,
            ..TokenUsage::default()
        };
        // Without explicit flags, zeros are unknown.
        let t = TurnTokens::from_usage(&u, None);
        assert_eq!(t.input, TokenCount::reported(120));
        assert_eq!(t.output, TokenCount::NOT_REPORTED);
        assert_eq!(t.cache_read, TokenCount::NOT_REPORTED);
        let json = serde_json::to_value(t).unwrap();
        assert_eq!(json["output"], "not_reported");
        assert_ne!(json["output"], 0);
        let back: TurnTokens = serde_json::from_value(json).unwrap();
        assert_eq!(back, t);
        // A reported zero stays a zero.
        let explicit = TurnTokens::from_usage(&u, Some(UsageReported::all()));
        assert_eq!(explicit.output, TokenCount::reported(0));

        let r = price_turn(
            &Pricing::shipped(),
            facts("t", "qa", "claude-sonnet-4-5", t),
        );
        assert_eq!(
            r.cost_basis,
            CostBasis::Estimated,
            "missing tokens → estimated"
        );
        assert!(r.cost_notes.contains(&cost_note::TOKENS_MISSING.to_owned()));
        let nothing = TurnTokens::from_usage(&TokenUsage::default(), None);
        assert!(!nothing.any_reported());
        let r = price_turn(
            &Pricing::shipped(),
            facts("t", "qa", "claude-sonnet-4-5", nothing),
        );
        assert_eq!(r.cost_basis, CostBasis::NotReported);
        assert_eq!(r.equivalent_cost_micros, None);

        let s = summarize([&r], &TotalsFilter::default(), &[]);
        assert_eq!(s.total.tokens.input, 0);
        assert_eq!(s.total.tokens.input_not_reported, 1);
        assert_eq!(s.total.not_reported_turns, 1);
    }

    #[test]
    fn codex_cached_and_reasoning_tokens_are_billed_once() {
        // GLM's review probe: a 100K-token prompt, 90% served from cache, and 10K output of
        // which 8K is reasoning, on gpt-5 ($1.25 in / $10 out / $0.125 cache read per Mtok).
        let breakdown = serde_json::json!({
            "inputTokens": 100_000, "cachedInputTokens": 90_000,
            "outputTokens": 10_000, "reasoningOutputTokens": 8_000
        });
        let usage = crate::drivers::codex::codex_usage(&breakdown);
        let reported = crate::drivers::codex::codex_usage_reported(&breakdown);
        let mut f = facts(
            "t",
            "implementer",
            "gpt-5",
            TurnTokens::from_usage(&usage, Some(reported)),
        );
        f.tokens.cache_write = TokenCount::NOT_REPORTED;
        let r = price_turn(&Pricing::shipped(), f);
        // 10K × 1.25 + 90K × 0.125 + 10K × 10 = $0.12375 (not $0.31625).
        assert_eq!(r.equivalent_cost_micros, Some(123_750));
        assert_eq!(r.cost_basis, CostBasis::ListPrice);
        assert_eq!(r.tokens.input, TokenCount::reported(10_000));
        assert_eq!(r.tokens.cache_read, TokenCount::reported(90_000));
        assert_eq!(r.tokens.output, TokenCount::reported(2_000));
        assert_eq!(r.tokens.reasoning, TokenCount::reported(8_000));
    }

    #[test]
    fn unbilled_kinds_do_not_make_a_list_price_an_estimate() {
        // OpenAI models do not bill cache writes; Codex never reports them.
        let mut t = full(1_000, 100, 10, 0);
        t.cache_write = TokenCount::NOT_REPORTED;
        let r = price_turn(&Pricing::shipped(), facts("t", "implementer", "gpt-5", t));
        assert_eq!(r.cost_basis, CostBasis::ListPrice);
        assert_eq!(r.unit_prices_per_mtok.cache_write, None);
    }

    #[test]
    fn unknown_prices_are_estimated_with_a_reason_and_listed() {
        let p = Pricing::shipped();
        // Models with no price in the table: never guessed.
        let recs: Vec<TurnUsageRecord> = [
            "gpt-9-unreleased",
            "gemini-9-pro",
            "kimi-code/kimi-for-coding",
            "glm-9",
            "claude-opus-9",
        ]
        .iter()
        .map(|m| price_turn(&p, facts(m, "qa", m, full(10, 10, 0, 0))))
        .collect();
        for r in &recs {
            assert_eq!(r.cost_basis, CostBasis::Estimated, "{}", r.model);
            assert_eq!(r.cost_notes, vec![cost_note::PRICE_UNKNOWN.to_owned()]);
            assert_eq!(r.equivalent_cost_micros, None, "no guessed cost");
            assert_eq!(r.price_model, None);
        }
        let s = summarize(&recs, &TotalsFilter::default(), &[]);
        assert_eq!(s.total.price_unknown_turns, 5);
        assert_eq!(s.total.equivalent_cost_micros, 0);
        assert!(s
            .total
            .unpriced_models
            .contains(&"gpt-9-unreleased".to_owned()));
        // Unknown price and nothing reported: not reported.
        let r = price_turn(&p, facts("t", "qa", "mystery-1", TurnTokens::default()));
        assert_eq!(r.cost_basis, CostBasis::NotReported);
    }

    #[test]
    fn generated_table_prices_and_context_tiers() {
        let p = Pricing::shipped();
        let r = price_turn(
            &p,
            facts(
                "t",
                "qa",
                "claude-opus-5-5",
                full(1_000_000, 1_000_000, 1_000_000, 1_000_000),
            ),
        );
        assert_eq!(
            r.equivalent_cost_micros,
            Some(4_000_000 + 20_000_000 + 200_000 + 5_000_000)
        );
        assert_eq!(r.cost_basis, CostBasis::ListPrice);
        let r = price_turn(
            &p,
            facts(
                "t",
                "qa",
                "claude-fable-5-2",
                full(1_000_000, 1_000_000, 0, 0),
            ),
        );
        assert_eq!(r.equivalent_cost_micros, Some(48_000_000));
        // Haiku 5.5 cache prices now come from the table: a list price.
        let r = price_turn(
            &p,
            facts(
                "t",
                "qa",
                "claude-haiku-5-5",
                full(50_000, 1_000, 10_000, 0),
            ),
        );
        assert_eq!(r.cost_basis, CostBasis::ListPrice);
        assert_eq!(r.unit_prices_per_mtok.cache_read, Some(0.01));

        // A multi-request CLI turn whose prompt total crosses 100K: standard price, estimated.
        let multi = price_turn(
            &p,
            facts("t", "qa", "claude-haiku-5-5", full(150_000, 1_000, 0, 0)),
        );
        assert_eq!(multi.cost_basis, CostBasis::Estimated);
        assert_eq!(
            multi.cost_notes,
            vec![cost_note::LONG_CONTEXT_POSSIBLE.to_owned()]
        );
        assert_eq!(multi.unit_prices_per_mtok.input, Some(0.1));
        assert_eq!(multi.price_tier_above_tokens, None);
        // One request with a known 150K prompt: the tier applies exactly, at list price.
        let mut one = facts("t", "qa", "claude-haiku-5-5", full(150_000, 1_000, 0, 0));
        one.single_request = true;
        let one = price_turn(&p, one);
        assert_eq!(one.cost_basis, CostBasis::ListPrice);
        assert_eq!(one.price_tier_above_tokens, Some(100_000));
        assert_eq!(one.unit_prices_per_mtok.input, Some(0.5));
        assert_eq!(one.equivalent_cost_micros, Some(75_000 + 2_500));
        // Below the threshold nothing changes, single request or not.
        let mut small = facts("t", "qa", "gpt-6.2-astra", full(200_000, 1_000, 0, 0));
        small.single_request = true;
        let small = price_turn(&p, small);
        assert_eq!(small.price_tier_above_tokens, None);
        assert_eq!(small.unit_prices_per_mtok.input, Some(8.0));
    }

    #[test]
    fn history_is_never_repriced_with_a_newer_table() {
        let v1 = Pricing::shipped();
        let rec = price_turn(
            &v1,
            facts(
                "t1",
                "implementer",
                "claude-sonnet-4-5",
                full(1_000_000, 0, 0, 0),
            ),
        );
        let stored = serde_json::to_value(&rec).unwrap();
        let mut table = PriceTable::shipped();
        table.version = "9999-01-01.1".into();
        for m in &mut table.models {
            m.prices.input = m.prices.input.map(|p| p * 10.0);
        }
        let v2 = Pricing::new(table, Vec::new());
        let back: TurnUsageRecord = serde_json::from_value(stored).unwrap();
        let s = summarize([&back], &TotalsFilter::default(), &[]);
        assert_eq!(s.total.equivalent_cost_micros, 3_000_000);
        assert_eq!(s.total.price_table_versions, vec![v1.version().to_owned()]);
        // New turns use the new table.
        let fresh = price_turn(
            &v2,
            facts(
                "t2",
                "implementer",
                "claude-sonnet-4-5",
                full(1_000_000, 0, 0, 0),
            ),
        );
        assert_eq!(fresh.equivalent_cost_micros, Some(30_000_000));
        assert_eq!(fresh.price_table_version, "9999-01-01.1");
    }

    #[test]
    fn per_role_totals_sum_to_the_run_total_and_orchestrator_turns_count() {
        let p = Pricing::shipped();
        let recs: Vec<TurnUsageRecord> = [
            ("a", "orchestrator", full(1_000, 200, 5_000, 0)),
            ("b", "implementer", full(50_000, 9_000, 100_000, 2_000)),
            ("c", "implementer", full(10, 5, 0, 0)),
            ("d", "reviewer", full(7_000, 1_000, 0, 0)),
            ("e", "orchestrator", TurnTokens::default()),
        ]
        .into_iter()
        .map(|(id, role, t)| price_turn(&p, facts(id, role, "claude-sonnet-4-5", t)))
        .collect();
        let filter = TotalsFilter {
            run_id: Some("run-1".into()),
            ..TotalsFilter::default()
        };
        let s = summarize(&recs, &filter, &[GroupBy::Role, GroupBy::Run]);
        let roles = &s.groups[&GroupBy::Role];
        let orc = roles.iter().find(|r| r.key == "orchestrator").unwrap();
        assert_eq!(orc.turns, 2, "Tamma's own turns are counted");
        let cost: Micros = roles.iter().map(|r| r.equivalent_cost_micros).sum();
        let turns: u64 = roles.iter().map(|r| r.turns).sum();
        let input: u64 = roles.iter().map(|r| r.tokens.input).sum();
        assert_eq!(cost, s.total.equivalent_cost_micros);
        assert_eq!(turns, s.total.turns);
        assert_eq!(input, s.total.tokens.input);
        assert_eq!(
            s.groups[&GroupBy::Run][0].equivalent_cost_micros,
            s.total.equivalent_cost_micros
        );
        // Duplicates count once.
        let dup = summarize(recs.iter().chain(recs.iter()), &filter, &[]);
        assert_eq!(dup.total, s.total);
    }

    #[test]
    fn account_default_model_is_resolved_and_never_empty() {
        let discovered = vec![
            "claude-haiku-4-5".to_owned(),
            "claude-sonnet-4-5".to_owned(),
        ];
        assert_eq!(
            resolve_model(
                Some("claude-opus-4-5"),
                "",
                Some("sonnet"),
                &discovered,
                "claude"
            ),
            ("claude-opus-4-5".into(), ModelSource::Reported)
        );
        assert_eq!(
            resolve_model(None, "", Some("sonnet"), &discovered, "claude"),
            ("claude-sonnet-4-5".into(), ModelSource::AccountDefault)
        );
        assert_eq!(
            resolve_model(None, " ", None, &discovered, "claude"),
            ("claude-haiku-4-5".into(), ModelSource::Catalog)
        );
        assert_eq!(
            resolve_model(None, "", None, &[], "claude"),
            ("claude-default".into(), ModelSource::Unresolved)
        );
        // Claude Code's `opus` / `sonnet` alias, when the catalog lists several generations,
        // stays the alias, which the price table maps to the current generation.
        let gens = vec![
            "claude-opus-4-5".to_owned(),
            "claude-opus-5-5".to_owned(),
            "claude-sonnet-4-6".to_owned(),
            "claude-sonnet-5-5".to_owned(),
        ];
        let (m, _) = resolve_model(None, "opus", Some("opus"), &gens, "claude");
        assert_eq!(m, "opus");
        let p = Pricing::shipped();
        assert_eq!(p.resolve(&m).unwrap().model, "claude-opus-5-5");
        let (m, _) = resolve_model(None, "", Some("sonnet"), &gens, "claude");
        assert_eq!(p.resolve(&m).unwrap().model, "claude-sonnet-5-5");
        // The CLI-reported id always wins over an alias.
        let (m, src) = resolve_model(
            Some("claude-opus-4-8"),
            "opus",
            Some("opus"),
            &gens,
            "claude",
        );
        assert_eq!(
            (m.as_str(), src),
            ("claude-opus-4-8", ModelSource::Reported)
        );
        // An exact catalog id is never swapped for its only substring sibling.
        let codex = vec!["gpt-5".to_owned(), "gpt-5-mini".to_owned()];
        assert_eq!(
            resolve_model(None, "gpt-5", None, &codex, "codex").0,
            "gpt-5"
        );
        assert_eq!(canonical_role(Some("orc")), "orchestrator");
        assert_eq!(canonical_role(None), "agent");
    }

    #[test]
    fn legacy_design_record_merges_with_new_architect_record_in_totals_and_filter() {
        let legacy_json = serde_json::json!({
            "record_version": 1,
            "turn_id": "t-old-design",
            "at_ms": 1_700_000_000_000i64,
            "project_id": "roombook",
            "run_id": "wf-1",
            "role": "developer",
            "work_role": "architect",
            "routing_role": "planner",
            "agent_id": "wf-1",
            "account_id": "acct-architect",
            "provider": "claude",
            "billing": "subscription",
            "model": "claude-opus-4-6",
            "model_source": "reported",
            "tokens": {"input": 1000, "output": 200, "cache_read": 0, "cache_write": 0, "reasoning": "not_reported"},
            "usage_source": "turn",
            "cost_basis": "list_price",
            "price_table_version": "test",
            "unit_prices_per_mtok": {"input": 0, "output": 0, "cache_read": 0, "cache_write": 0}
        });
        let new_json = serde_json::json!({
            "record_version": 1,
            "turn_id": "t-new-design",
            "at_ms": 1_700_000_010_000i64,
            "project_id": "roombook",
            "run_id": "wf-2",
            "role": "architect",
            "brainRole": "planner",
            "stage": "design",
            "agent_id": "wf-2",
            "account_id": "acct-architect",
            "provider": "claude",
            "billing": "subscription",
            "model": "claude-opus-4-6",
            "model_source": "reported",
            "tokens": {"input": 500, "output": 100, "cache_read": 0, "cache_write": 0, "reasoning": "not_reported"},
            "usage_source": "turn",
            "cost_basis": "list_price",
            "price_table_version": "test",
            "unit_prices_per_mtok": {"input": 0, "output": 0, "cache_read": 0, "cache_write": 0}
        });
        let legacy: TurnUsageRecord = serde_json::from_value(legacy_json).unwrap();
        let fresh: TurnUsageRecord = serde_json::from_value(new_json).unwrap();
        assert_eq!(legacy.effective_role(), "architect");
        assert_eq!(fresh.effective_role(), "architect");

        // Never re-serialize legacy fields.
        let serialized = serde_json::to_value(&legacy).unwrap();
        assert!(serialized.get("work_role").is_none(), "{serialized}");
        assert!(serialized.get("routing_role").is_none(), "{serialized}");

        let s = summarize(
            [&legacy, &fresh],
            &TotalsFilter::default(),
            &[GroupBy::Role],
        );
        let roles = &s.groups[&GroupBy::Role];
        assert_eq!(
            roles.len(),
            1,
            "merged into single architect row: {roles:?}"
        );
        assert_eq!(roles[0].key, "architect");
        assert_eq!(roles[0].turns, 2);
        assert_eq!(roles[0].tokens.input, 1_500);

        let by_arch = TotalsFilter {
            role: Some("architect".into()),
            ..Default::default()
        };
        assert!(by_arch.matches(&legacy));
        assert!(by_arch.matches(&fresh));
        let by_dev = TotalsFilter {
            role: Some("developer".into()),
            ..Default::default()
        };
        assert!(!by_dev.matches(&legacy));
    }

    #[test]
    fn day_and_week_keys_are_utc() {
        let t = 1_795_910_399_000; // 2026-11-28T23:59:59Z (Saturday)
        assert_eq!(iso_week(t), "2026-W48");
        assert_eq!(iso_week(t + 2 * 86_400_000), "2026-W49");
    }
}
