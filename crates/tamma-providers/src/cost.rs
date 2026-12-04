//! Local cost ledger, budgets and spending guards (D3-6).
//!
//! Money is fixed-point micro-USD (`i64`), never floating point. The ledger keeps three
//! distinct buckets:
//!
//! * `actual_usd` — provider-reported charges (authoritative);
//! * `estimated_usd` — locally calculated API spend from a pinned price-book version;
//! * `imputed_subscription_value_usd` — what subscription usage *would* have cost. It is
//!   reported separately and never counts against a cash budget.
//!
//! Paid (API-billed) turns must reserve a conservative finite estimate against every applicable
//! hard cap (global, project, workflow) **before** dispatch. Unknown estimates are denied while
//! a hard cap is active. Settlement pins the reservation's period keys, so a period boundary
//! can never move an in-flight charge into another bucket.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::clock::period_keys;
use crate::driver::TokenUsage;
use crate::error::HubError;

pub type Micros = i64;

/// Formats micro-USD as a decimal string (`1234567` → `"1.234567"`).
pub fn format_usd(m: Micros) -> String {
    let sign = if m < 0 { "-" } else { "" };
    let a = m.unsigned_abs();
    format!("{sign}{}.{:06}", a / 1_000_000, a % 1_000_000)
}

/// Rates in micro-USD per million tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Price {
    pub input_per_mtok: Micros,
    pub output_per_mtok: Micros,
    #[serde(default)]
    pub cached_input_per_mtok: Micros,
}

impl Price {
    /// Deterministic cost, rounded up to the next micro-USD.
    pub fn cost(&self, u: &TokenUsage) -> Option<Micros> {
        let part = |tokens: u64, rate: Micros| -> Option<i128> {
            let num = i128::from(tokens).checked_mul(i128::from(rate))?;
            Some((num + 999_999).div_euclid(1_000_000))
        };
        let total = part(
            u.input_tokens.saturating_add(u.cache_write_input_tokens),
            self.input_per_mtok,
        )?
        .checked_add(part(
            u.output_tokens.saturating_add(u.reasoning_tokens),
            self.output_per_mtok,
        )?)?
        .checked_add(part(u.cached_input_tokens, self.cached_input_per_mtok)?)?;
        Micros::try_from(total).ok()
    }
}

/// An immutable, versioned price book keyed by model id.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PriceBook {
    pub version: String,
    pub models: BTreeMap<String, Price>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Bucket {
    ActualUsd,
    EstimatedUsd,
    ImputedSubscriptionValueUsd,
}

impl Bucket {
    pub fn counts_as_cash(self) -> bool {
        !matches!(self, Bucket::ImputedSubscriptionValueUsd)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerEntry {
    pub entry_id: u64,
    pub usage_id: String,
    pub attempt_id: String,
    pub instance_id: String,
    pub workflow_id: String,
    #[serde(default)]
    pub project_id: Option<String>,
    pub bucket: Bucket,
    pub amount_micros: Micros,
    #[serde(default)]
    pub price_version: Option<String>,
    pub day: String,
    pub month: String,
    pub at_ms: i64,
    /// Entry this one corrects (append-only adjustments).
    #[serde(default)]
    pub corrects: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Period {
    Daily,
    Monthly,
    Lifetime,
}

/// Budget scope wire form: `global`, `project:<id>` or `workflow:<id>`.
pub fn validate_scope(scope: &str) -> Result<(), HubError> {
    let ok = scope == "global"
        || scope
            .strip_prefix("project:")
            .or_else(|| scope.strip_prefix("workflow:"))
            .is_some_and(|id| {
                !id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control)
            });
    if ok {
        Ok(())
    } else {
        Err(HubError::invalid(format!(
            "budget scope `{scope}` must be `global`, `project:<id>` or `workflow:<id>`"
        )))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Budget {
    pub scope: String,
    pub period: Period,
    #[serde(default)]
    pub hard_limit_micros: Option<Micros>,
    #[serde(default)]
    pub soft_limit_micros: Option<Micros>,
    pub currency: String,
    pub version: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HoldState {
    Held,
    /// The effect's outcome is unknown (e.g. restart mid-turn): the hold is retained.
    Uncertain,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reservation {
    pub attempt_id: String,
    pub instance_id: String,
    pub workflow_id: String,
    #[serde(default)]
    pub project_id: Option<String>,
    pub amount_micros: Micros,
    pub day: String,
    pub month: String,
    pub created_at_ms: i64,
    pub state: HoldState,
}

/// A refused paid admission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetDenial {
    pub scope: String,
    pub period: Period,
    pub reason: String,
    #[serde(default)]
    pub limit_micros: Option<Micros>,
    pub spent_micros: Micros,
    pub held_micros: Micros,
    #[serde(default)]
    pub estimate_micros: Option<Micros>,
}

/// A soft-limit crossing (fired once per scope, period key, budget version).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetAlert {
    pub scope: String,
    pub period: Period,
    pub period_key: String,
    pub soft_limit_micros: Micros,
    pub spent_micros: Micros,
    pub budget_version: u64,
}

/// Attribution for one charge.
#[derive(Debug, Clone)]
pub struct Attribution<'a> {
    pub attempt_id: &'a str,
    pub instance_id: &'a str,
    pub workflow_id: &'a str,
    pub project_id: Option<&'a str>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CostLedger {
    pub price_book: PriceBook,
    pub entries: Vec<LedgerEntry>,
    /// Keyed by `scope|period`.
    pub budgets: BTreeMap<String, Budget>,
    pub reservations: BTreeMap<String, Reservation>,
    pub alerts_fired: BTreeSet<String>,
    next_entry: u64,
}

fn budget_key(scope: &str, period: Period) -> String {
    format!("{scope}|{period:?}")
}

fn period_key(period: Period, day: &str, month: &str) -> String {
    match period {
        Period::Daily => day.to_owned(),
        Period::Monthly => month.to_owned(),
        Period::Lifetime => "lifetime".to_owned(),
    }
}

impl CostLedger {
    /// Estimates a paid turn from the pinned price book.
    pub fn estimate(
        &self,
        model: &str,
        input_tokens: u64,
        max_output_tokens: Option<u64>,
    ) -> Option<Micros> {
        let price = self.price_book.models.get(model)?;
        price.cost(&TokenUsage {
            input_tokens,
            output_tokens: max_output_tokens?,
            cached_input_tokens: 0,
            reasoning_tokens: 0,
            cache_write_input_tokens: 0,
        })
    }

    pub fn set_price_book(&mut self, book: PriceBook) -> Result<(), HubError> {
        if book.version.is_empty() {
            return Err(HubError::invalid("price books need a version"));
        }
        if book
            .models
            .values()
            .any(|p| p.input_per_mtok < 0 || p.output_per_mtok < 0 || p.cached_input_per_mtok < 0)
        {
            return Err(HubError::invalid("prices must be non-negative"));
        }
        self.price_book = book;
        Ok(())
    }

    /// Creates or replaces one budget, bumping its version.
    pub fn set_budget(
        &mut self,
        scope: &str,
        period: Period,
        hard: Option<Micros>,
        soft: Option<Micros>,
        currency: &str,
    ) -> Result<Budget, HubError> {
        validate_scope(scope)?;
        if currency != "USD" {
            return Err(HubError::invalid(
                "only USD budgets are supported (no versioned conversion policy configured)",
            ));
        }
        if hard.is_some_and(|h| h < 0) || soft.is_some_and(|s| s < 0) {
            return Err(HubError::invalid("budget limits must be non-negative"));
        }
        let key = budget_key(scope, period);
        let version = self.budgets.get(&key).map_or(1, |b| b.version + 1);
        let b = Budget {
            scope: scope.to_owned(),
            period,
            hard_limit_micros: hard,
            soft_limit_micros: soft,
            currency: currency.to_owned(),
            version,
        };
        self.budgets.insert(key, b.clone());
        Ok(b)
    }

    fn scopes_for(workflow_id: &str, project_id: Option<&str>) -> Vec<String> {
        let mut s = vec!["global".to_owned(), format!("workflow:{workflow_id}")];
        if let Some(p) = project_id {
            s.push(format!("project:{p}"));
        }
        s
    }

    fn entry_in_scope(e: &LedgerEntry, scope: &str) -> bool {
        scope == "global"
            || scope.strip_prefix("workflow:") == Some(e.workflow_id.as_str())
            || (scope.strip_prefix("project:").is_some()
                && scope.strip_prefix("project:") == e.project_id.as_deref())
    }

    fn res_in_scope(r: &Reservation, scope: &str) -> bool {
        scope == "global"
            || scope.strip_prefix("workflow:") == Some(r.workflow_id.as_str())
            || (scope.strip_prefix("project:").is_some()
                && scope.strip_prefix("project:") == r.project_id.as_deref())
    }

    /// Cash spent (actual + estimated, net of corrections) in a scope/period key.
    pub fn spent(&self, scope: &str, period: Period, key: &str) -> Micros {
        self.entries
            .iter()
            .filter(|e| e.bucket.counts_as_cash() && Self::entry_in_scope(e, scope))
            .filter(|e| period_key(period, &e.day, &e.month) == key)
            .map(|e| e.amount_micros)
            .sum()
    }

    pub fn held(&self, scope: &str, period: Period, key: &str) -> Micros {
        self.reservations
            .values()
            .filter(|r| Self::res_in_scope(r, scope))
            .filter(|r| period_key(period, &r.day, &r.month) == key)
            .map(|r| r.amount_micros)
            .sum()
    }

    /// Whether a project's monthly spend has reached a limit the person set for it (the
    /// matrix's `[spend]`): spent plus held this month, against the project's monthly hard or
    /// soft limit.
    pub fn project_month_over_limit(&self, project_id: &str, now_ms: i64) -> bool {
        let (day, month) = period_keys(now_ms);
        let scope = format!("project:{project_id}");
        self.budgets
            .values()
            .filter(|b| b.scope == scope && b.period == Period::Monthly)
            .any(|b| {
                let Some(limit) = b.hard_limit_micros.or(b.soft_limit_micros) else {
                    return false;
                };
                let key = period_key(b.period, &day, &month);
                self.spent(&b.scope, b.period, &key)
                    .saturating_add(self.held(&b.scope, b.period, &key))
                    >= limit
            })
    }

    /// Whether any hard cap applies to this attribution.
    pub fn hard_caps_apply(&self, workflow_id: &str, project_id: Option<&str>) -> bool {
        let scopes = Self::scopes_for(workflow_id, project_id);
        self.budgets
            .values()
            .any(|b| b.hard_limit_micros.is_some() && scopes.contains(&b.scope))
    }

    /// Checks (without reserving) whether a paid admission fits every hard cap.
    pub fn check(
        &self,
        workflow_id: &str,
        project_id: Option<&str>,
        estimate: Option<Micros>,
        now_ms: i64,
    ) -> Result<(), BudgetDenial> {
        let (day, month) = period_keys(now_ms);
        let scopes = Self::scopes_for(workflow_id, project_id);
        for b in self.budgets.values().filter(|b| scopes.contains(&b.scope)) {
            let Some(limit) = b.hard_limit_micros else {
                continue;
            };
            let key = period_key(b.period, &day, &month);
            let spent = self.spent(&b.scope, b.period, &key);
            let held = self.held(&b.scope, b.period, &key);
            let Some(est) = estimate else {
                return Err(BudgetDenial {
                    scope: b.scope.clone(),
                    period: b.period,
                    reason:
                        "no finite cost estimate for this paid candidate under an active hard cap"
                            .into(),
                    limit_micros: Some(limit),
                    spent_micros: spent,
                    held_micros: held,
                    estimate_micros: None,
                });
            };
            if spent.saturating_add(held).saturating_add(est) > limit {
                return Err(BudgetDenial {
                    scope: b.scope.clone(),
                    period: b.period,
                    reason: format!(
                        "estimated {} USD would exceed the {} hard cap of {} USD (spent {}, held {})",
                        format_usd(est),
                        b.scope,
                        format_usd(limit),
                        format_usd(spent),
                        format_usd(held)
                    ),
                    limit_micros: Some(limit),
                    spent_micros: spent,
                    held_micros: held,
                    estimate_micros: Some(est),
                });
            }
        }
        Ok(())
    }

    /// Atomically checks every applicable hard cap and holds the estimate (D3-6 AC3).
    pub fn reserve(
        &mut self,
        attr: &Attribution<'_>,
        estimate: Option<Micros>,
        now_ms: i64,
    ) -> Result<(), BudgetDenial> {
        self.check(attr.workflow_id, attr.project_id, estimate, now_ms)?;
        let (day, month) = period_keys(now_ms);
        self.reservations.insert(
            attr.attempt_id.to_owned(),
            Reservation {
                attempt_id: attr.attempt_id.to_owned(),
                instance_id: attr.instance_id.to_owned(),
                workflow_id: attr.workflow_id.to_owned(),
                project_id: attr.project_id.map(str::to_owned),
                amount_micros: estimate.unwrap_or(0),
                day,
                month,
                created_at_ms: now_ms,
                state: HoldState::Held,
            },
        );
        Ok(())
    }

    /// Releases a hold without charging (failed attempt with a known-zero outcome).
    pub fn release(&mut self, attempt_id: &str) {
        self.reservations.remove(attempt_id);
    }

    /// Keeps a hold for an effect whose outcome is unknown.
    pub fn mark_uncertain(&mut self, attempt_id: &str) {
        if let Some(r) = self.reservations.get_mut(attempt_id) {
            r.state = HoldState::Uncertain;
        }
    }

    /// After a restart, every surviving hold is uncertain until reconciled.
    pub fn holds_uncertain_after_restart(&mut self) {
        for r in self.reservations.values_mut() {
            r.state = HoldState::Uncertain;
        }
    }

    fn push(&mut self, mut e: LedgerEntry) -> u64 {
        self.next_entry += 1;
        e.entry_id = self.next_entry;
        self.entries.push(e);
        self.next_entry
    }

    /// Records a charge idempotently by `usage_id`. A reported (actual) charge supersedes an
    /// earlier estimate for the same usage with an append-only correction. Returns whether the
    /// ledger changed. Period keys come from the attempt's reservation when present.
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &mut self,
        attr: &Attribution<'_>,
        usage_id: &str,
        bucket: Bucket,
        amount: Micros,
        price_version: Option<String>,
        now_ms: i64,
    ) -> bool {
        let (day, month) = self
            .reservations
            .get(attr.attempt_id)
            .map(|r| (r.day.clone(), r.month.clone()))
            .unwrap_or_else(|| period_keys(now_ms));
        let same: Vec<LedgerEntry> = self
            .entries
            .iter()
            .filter(|e| e.usage_id == usage_id && e.corrects.is_none())
            .cloned()
            .collect();
        if same
            .iter()
            .any(|e| e.bucket == bucket || e.bucket == Bucket::ActualUsd)
        {
            // Duplicate notification, or an estimate arriving after the authoritative charge.
            return false;
        }
        let base = LedgerEntry {
            entry_id: 0,
            usage_id: usage_id.to_owned(),
            attempt_id: attr.attempt_id.to_owned(),
            instance_id: attr.instance_id.to_owned(),
            workflow_id: attr.workflow_id.to_owned(),
            project_id: attr.project_id.map(str::to_owned),
            bucket,
            amount_micros: amount,
            price_version,
            day,
            month,
            at_ms: now_ms,
            corrects: None,
        };
        if bucket == Bucket::ActualUsd {
            for est in same.iter().filter(|e| e.bucket == Bucket::EstimatedUsd) {
                let mut correction = est.clone();
                correction.amount_micros = -est.amount_micros;
                correction.corrects = Some(est.entry_id);
                correction.at_ms = now_ms;
                self.push(correction);
            }
        }
        self.push(base);
        true
    }

    /// Settles an attempt: releases its hold and returns newly crossed soft limits.
    pub fn settle(&mut self, attr: &Attribution<'_>, now_ms: i64) -> Vec<BudgetAlert> {
        let pinned = self
            .reservations
            .remove(attr.attempt_id)
            .map(|r| (r.day, r.month))
            .unwrap_or_else(|| period_keys(now_ms));
        let scopes = Self::scopes_for(attr.workflow_id, attr.project_id);
        let mut alerts = Vec::new();
        let budgets: Vec<Budget> = self
            .budgets
            .values()
            .filter(|b| scopes.contains(&b.scope))
            .cloned()
            .collect();
        for b in budgets {
            let Some(soft) = b.soft_limit_micros else {
                continue;
            };
            let key = period_key(b.period, &pinned.0, &pinned.1);
            let spent = self.spent(&b.scope, b.period, &key);
            let fired_key = format!("{}|{:?}|{key}|v{}", b.scope, b.period, b.version);
            if spent >= soft && self.alerts_fired.insert(fired_key) {
                alerts.push(BudgetAlert {
                    scope: b.scope.clone(),
                    period: b.period,
                    period_key: key,
                    soft_limit_micros: soft,
                    spent_micros: spent,
                    budget_version: b.version,
                });
            }
        }
        alerts
    }

    /// Bucket totals, optionally filtered by scope.
    pub fn totals(&self, scope: Option<&str>) -> BTreeMap<Bucket, Micros> {
        let mut t: BTreeMap<Bucket, Micros> = [
            (Bucket::ActualUsd, 0),
            (Bucket::EstimatedUsd, 0),
            (Bucket::ImputedSubscriptionValueUsd, 0),
        ]
        .into_iter()
        .collect();
        for e in &self.entries {
            if scope.is_none_or(|s| Self::entry_in_scope(e, s)) {
                *t.entry(e.bucket).or_insert(0) += e.amount_micros;
            }
        }
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attr<'a>(attempt: &'a str, wf: &'a str, project: Option<&'a str>) -> Attribution<'a> {
        Attribution {
            attempt_id: attempt,
            instance_id: "api",
            workflow_id: wf,
            project_id: project,
        }
    }

    #[test]
    fn price_math_and_usage_dedup() {
        let p = Price {
            input_per_mtok: 3_000_000,
            output_per_mtok: 15_000_000,
            cached_input_per_mtok: 300_000,
        };
        let u = TokenUsage {
            input_tokens: 1_000,
            output_tokens: 1_000,
            cached_input_tokens: 1_000,
            reasoning_tokens: 0,
            cache_write_input_tokens: 0,
        };
        assert_eq!(p.cost(&u), Some(3_000 + 15_000 + 300));
        // Rounds up fractional micros.
        let tiny = TokenUsage {
            input_tokens: 1,
            ..TokenUsage::default()
        };
        assert_eq!(p.cost(&tiny), Some(3));
        let huge = Price {
            input_per_mtok: i64::MAX,
            output_per_mtok: i64::MAX,
            cached_input_per_mtok: 0,
        };
        let big = TokenUsage {
            input_tokens: u64::MAX,
            output_tokens: u64::MAX,
            ..TokenUsage::default()
        };
        assert_eq!(huge.cost(&big), None, "overflow is unknown, not wrapped");
        assert_eq!(format_usd(1_234_567), "1.234567");
        assert_eq!(format_usd(-5), "-0.000005");

        let mut l = CostLedger::default();
        let a = attr("t1", "wf", None);
        assert!(l.record(&a, "u1", Bucket::EstimatedUsd, 500, Some("v1".into()), 0));
        assert!(
            !l.record(&a, "u1", Bucket::EstimatedUsd, 500, None, 0),
            "dup ignored"
        );
        assert!(
            l.record(&a, "u1", Bucket::ActualUsd, 420, None, 0),
            "late invoice"
        );
        assert!(!l.record(&a, "u1", Bucket::ActualUsd, 420, None, 0));
        assert!(
            !l.record(&a, "u1", Bucket::EstimatedUsd, 999, None, 0),
            "estimate after actual"
        );
        let t = l.totals(None);
        assert_eq!(t[&Bucket::ActualUsd], 420);
        assert_eq!(t[&Bucket::EstimatedUsd], 0, "estimate corrected out");
        let (day, _) = period_keys(0);
        assert_eq!(l.spent("global", Period::Daily, &day), 420);
        assert_eq!(l.estimate("unknown-model", 10, Some(10)), None);
    }

    #[test]
    fn subscription_value_separate_from_cash() {
        let mut l = CostLedger::default();
        let a = attr("t1", "wf", Some("p"));
        l.record(
            &a,
            "u1",
            Bucket::ImputedSubscriptionValueUsd,
            9_000_000,
            None,
            0,
        );
        l.record(&a, "u2", Bucket::ActualUsd, 1_000, None, 0);
        assert_eq!(l.spent("project:p", Period::Lifetime, "lifetime"), 1_000);
        assert_eq!(
            l.totals(Some("project:p"))[&Bucket::ImputedSubscriptionValueUsd],
            9_000_000
        );
    }

    #[test]
    fn concurrent_dual_scope_reservations() {
        let mut l = CostLedger::default();
        l.set_budget("project:p", Period::Daily, Some(1_000), Some(500), "USD")
            .unwrap();
        l.set_budget("workflow:w1", Period::Daily, Some(700), None, "USD")
            .unwrap();
        assert!(l
            .set_budget("project:p", Period::Daily, None, None, "EUR")
            .is_err());
        // Each fits alone; together they exceed the workflow cap.
        l.reserve(&attr("a1", "w1", Some("p")), Some(400), 0)
            .unwrap();
        let d = l
            .reserve(&attr("a2", "w1", Some("p")), Some(400), 0)
            .unwrap_err();
        assert_eq!(d.scope, "workflow:w1");
        // Another workflow in the same project still sees the project cap with the hold.
        l.reserve(&attr("a3", "w2", Some("p")), Some(600), 0)
            .unwrap();
        let d = l
            .reserve(&attr("a4", "w2", Some("p")), Some(1), 0)
            .unwrap_err();
        assert_eq!(d.scope, "project:p");
        // Unknown estimate under a hard cap is denied.
        let d = l
            .reserve(&attr("a5", "w3", Some("p")), None, 0)
            .unwrap_err();
        assert!(d.reason.contains("finite"));
        // Exact cap is allowed; settle fires the soft alert exactly once.
        l.release("a3");
        let a1 = attr("a1", "w1", Some("p"));
        l.record(&a1, "u-a1", Bucket::ActualUsd, 600, None, 0);
        let alerts = l.settle(&a1, 0);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].scope, "project:p");
        assert!(l.settle(&a1, 0).is_empty());
        l.reserve(&attr("a6", "w9", Some("p")), Some(400), 0)
            .unwrap();
    }

    #[test]
    fn late_usage_restart_and_period_rollover() {
        let mut l = CostLedger::default();
        l.set_budget("global", Period::Daily, Some(10_000), None, "USD")
            .unwrap();
        let day1_end = 1_795_910_399_000; // 2026-11-28T23:59:59Z
        let a = attr("a1", "wf", None);
        l.reserve(&a, Some(1_000), day1_end).unwrap();
        l.holds_uncertain_after_restart();
        assert_eq!(l.reservations["a1"].state, HoldState::Uncertain);
        // Settles after midnight but stays in the reserved day's bucket.
        l.record(&a, "u1", Bucket::ActualUsd, 900, None, day1_end + 5_000);
        l.settle(&a, day1_end + 5_000);
        assert_eq!(l.spent("global", Period::Daily, "2026-11-28"), 900);
        assert_eq!(l.spent("global", Period::Daily, "2026-11-29"), 0);
        assert!(l.reservations.is_empty());
    }
}
