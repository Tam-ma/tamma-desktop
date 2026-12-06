//! The optional Juice budget: how many Juice credits a project's designer may spend in one
//! calendar month (UTC) without asking first.
//!
//! * **No budget (the default).** Making a design asks every time (`design.generation.create`
//!   is an always-ask action).
//! * **Budget set.** When the rules ask before a design, the budget answers that ask while the
//!   design fits in what is left this month. The design that would go over asks again, and the
//!   answer says the budget is used up.
//! * **Only that ask.** The budget answers nothing else: sharing a design, deleting one, or
//!   any other action asks as before. A refusal (the action turned off) is never answered, and
//!   neither is an ask a person's own rule adds ([`managed`]).
//!
//! Every answer the budget gives is on record like a person's: the rules' ask
//! (`DECISION.AUDIT.MADE`) and the budget's answer to it (`DESIGN.BUDGET.APPROVED`: which rule,
//! who set the budget, the cost and what is left). Every design Juice may have charged for is
//! recorded as `DESIGN.BUDGET.SPENT`, whoever approved it, so the setting shows used and
//! remaining for the month. A design is counted as one credit (see [`credits_for`]).

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use time::{Month, OffsetDateTime};

use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::service::Workflows;

/// The registry action the budget answers for. No other action is ever answered by it.
pub const BUDGET_ACTION: &str = "design.generation.create";
/// The largest budget a person can set, in credits per month.
pub const MAX_CREDITS: u64 = 100_000;
/// Where the setting lives in Tamma Desktop (Settings → section/page).
pub const SETTINGS_PAGE: &str = "agents/design-budget";

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS design_budgets (
    project_id TEXT PRIMARY KEY,
    credits INTEGER NOT NULL,
    set_by TEXT NOT NULL,
    set_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS design_spend (
    spend_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    period TEXT NOT NULL,
    credits INTEGER NOT NULL,
    answered_by TEXT NOT NULL,
    decision_id TEXT NOT NULL,
    outcome TEXT NOT NULL,
    at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS design_spend_period ON design_spend(project_id, period);
";

/// The credits one create asks Juice for: one per design (`count`, 1 to 4, default 1).
pub fn credits_for(args: &Value) -> u64 {
    args["count"].as_u64().unwrap_or(1)
}

/// The calendar month (UTC) `now_ms` falls in, as `YYYY-MM`, and when the next one starts.
pub fn period(now_ms: i64) -> Result<(String, String)> {
    let at = OffsetDateTime::from_unix_timestamp_nanos(i128::from(now_ms) * 1_000_000)
        .map_err(|_| WorkflowError::internal("this computer's clock is outside the calendar"))?;
    let (year, month) = (at.year(), at.month());
    let (next_year, next_month) = match month {
        Month::December => (year + 1, Month::January),
        m => (year, m.next()),
    };
    Ok((
        format!("{year:04}-{:02}", u8::from(month)),
        format!("{next_year:04}-{:02}-01T00:00:00Z", u8::from(next_month)),
    ))
}

/// A project's budget this month.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Budget {
    /// Credits per month, or `None` when no budget is set.
    pub limit: Option<u64>,
    pub set_by: Option<String>,
    /// Credits recorded as spent this month.
    pub used: u64,
    pub period: String,
}

impl Budget {
    pub fn remaining(&self) -> Option<u64> {
        self.limit.map(|limit| limit.saturating_sub(self.used))
    }

    /// The budget fields every answer carries (never JSON null: an absent value is left out).
    fn facts(&self) -> Value {
        let mut out = json!({"used": self.used, "period": self.period});
        if let (Some(limit), Some(remaining)) = (self.limit, self.remaining()) {
            out["limit"] = json!(limit);
            out["remaining"] = json!(remaining);
        }
        out
    }
}

pub(crate) fn load(conn: &Connection, project_id: &str, period: &str) -> Result<Budget> {
    let row: Option<(i64, String)> = conn
        .query_row(
            "SELECT credits, set_by FROM design_budgets WHERE project_id = ?1",
            [project_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let used: i64 = conn.query_row(
        "SELECT COALESCE(SUM(credits), 0) FROM design_spend WHERE project_id = ?1 AND period = ?2",
        params![project_id, period],
        |r| r.get(0),
    )?;
    let (limit, set_by) = match row {
        Some((credits, by)) => (u64::try_from(credits).ok(), Some(by)),
        None => (None, None),
    };
    Ok(Budget {
        limit,
        set_by,
        used: u64::try_from(used).unwrap_or(0),
        period: period.to_owned(),
    })
}

/// What the budget says about one ask before a design.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// No budget is set: the person answers.
    None(Budget),
    /// A managed rule asks here (a person's own always-ask rule, or the automation tutorial is
    /// not finished): the budget does not answer.
    Managed(Budget),
    /// The design would go over what is left this month.
    UsedUp(Budget),
    /// The budget answers: the design fits.
    Within(Budget),
}

impl Verdict {
    pub fn answered(&self) -> bool {
        matches!(self, Verdict::Within(_))
    }

    /// What a held or approved answer says about the budget. `settings` names the page that
    /// lets the person stop being asked, only where setting a budget would.
    pub fn to_json(&self) -> Value {
        let (state, budget) = match self {
            Verdict::None(b) => ("none", b),
            Verdict::Managed(b) => ("managed", b),
            Verdict::UsedUp(b) => ("used_up", b),
            Verdict::Within(b) => ("within", b),
        };
        let mut out = budget.facts();
        out["state"] = json!(state);
        if matches!(self, Verdict::None(_) | Verdict::UsedUp(_)) {
            out["settings"] = json!(SETTINGS_PAGE);
        }
        out
    }

    /// The line a held design adds to its answer.
    pub fn message(&self) -> &'static str {
        match self {
            Verdict::None(_) => "Making a design spends Juice credits, so it needs your OK. Set a Juice budget in Settings to stop being asked.",
            Verdict::UsedUp(_) => "The Juice budget for this month is used up, so this design needs your OK. Raise the budget in Settings, or wait for next month.",
            Verdict::Managed(_) | Verdict::Within(_) => "Making a design spends Juice credits, so it needs your OK.",
        }
    }
}

/// True when a managed rule asks before a design whatever the budget says.
fn managed(conn: &Connection) -> Result<bool> {
    if !crate::tutorial::automation_allowed(conn)? {
        return Ok(true);
    }
    let policy = crate::policy::load_stored_policy(conn)?;
    Ok(policy
        .always_escalate
        .iter()
        .any(|f| f.source != "shipped" && is_create(&f.action_key)))
}

fn is_create(key: &str) -> bool {
    key == BUDGET_ACTION || crate::governance::canonical_action_id(key) == Some(BUDGET_ACTION)
}

/// One budget answer to record with the ask it answers.
pub(crate) struct Ask<'a> {
    pub project_id: &'a str,
    pub decision_id: &'a str,
    pub credits: u64,
    pub now_ms: i64,
}

/// Decides one ask before a design inside the ask's own transaction, and records the budget's
/// answer when it gives one.
pub(crate) fn answer(tx: &Connection, ask: &Ask<'_>) -> Result<Verdict> {
    let (period, _) = period(ask.now_ms)?;
    let budget = load(tx, ask.project_id, &period)?;
    let mut verdict = if managed(tx)? {
        Verdict::Managed(budget)
    } else {
        match budget.remaining() {
            None => Verdict::None(budget),
            Some(left) if ask.credits <= left => Verdict::Within(budget),
            Some(_) => Verdict::UsedUp(budget),
        }
    };
    if let Verdict::Within(b) = &mut verdict {
        let limit = b.limit.unwrap_or_default();
        ev(
            "DESIGN.BUDGET.APPROVED",
            json!({
                "projectId": ask.project_id,
                "decisionId": ask.decision_id,
                "actionId": BUDGET_ACTION,
                "answeredBy": "budget",
                "rule": "design_budget",
                "budgetSetBy": b.set_by.clone().unwrap_or_default(),
                "credits": ask.credits,
                "limit": limit,
                "used": b.used,
                "remaining": limit.saturating_sub(b.used + ask.credits),
                "period": b.period,
            }),
        )
        .tag("projectId", ask.project_id)
        .tag("decisionId", ask.decision_id)
        .emit(tx)?;
        // The approved answer shows the budget as it stands with this design in it.
        b.used += ask.credits;
    }
    Ok(verdict)
}

/// Records credits Juice may have charged for one create.
pub(crate) struct Spend<'a> {
    pub project_id: &'a str,
    pub decision_id: &'a str,
    pub credits: u64,
    pub answered_by: &'static str,
    pub outcome: &'a str,
}

fn credits_param(raw: &Value) -> Result<u64> {
    match raw.get("credits").and_then(Value::as_u64) {
        Some(n) if n <= MAX_CREDITS => Ok(n),
        _ => Err(WorkflowError::invalid(format!(
            "`credits` must be a whole number from 0 (no budget) to {MAX_CREDITS}"
        ))),
    }
}

fn project_param(raw: &Value) -> Result<String> {
    let project_id = raw["project_id"]
        .as_str()
        .ok_or_else(|| WorkflowError::invalid("`project_id` is required"))?;
    crate::service::stable_id("project_id", project_id)?;
    Ok(project_id.to_owned())
}

impl Workflows {
    /// Records the credits one create may have spent, with its event.
    pub(crate) fn record_design_spend(&self, spend: &Spend<'_>) -> Result<()> {
        let (period, _) = period(self.now_ms())?;
        let now = self.now();
        self.tx(|tx| {
            tx.execute(
                "INSERT INTO design_spend (spend_id, project_id, period, credits, answered_by, decision_id, outcome, at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    crate::service::new_id(),
                    spend.project_id,
                    period,
                    i64::try_from(spend.credits).unwrap_or(i64::MAX),
                    spend.answered_by,
                    spend.decision_id,
                    spend.outcome,
                    now,
                ],
            )?;
            let budget = load(tx, spend.project_id, &period)?;
            let mut payload = budget.facts();
            payload["projectId"] = json!(spend.project_id);
            payload["decisionId"] = json!(spend.decision_id);
            payload["credits"] = json!(spend.credits);
            payload["answeredBy"] = json!(spend.answered_by);
            payload["outcome"] = json!(spend.outcome);
            ev("DESIGN.BUDGET.SPENT", payload)
                .tag("projectId", spend.project_id)
                .tag("decisionId", spend.decision_id)
                .emit(tx)
        })
    }

    /// `design.budget.get {project_id}`: the project's budget this month, used and remaining.
    pub fn design_budget_get(&self, raw: Value) -> Result<Value> {
        let project_id = project_param(&raw)?;
        let now_ms = self.now_ms();
        let (key, resets_at) = period(now_ms)?;
        self.read(|c| {
            Ok(budget_json(
                &project_id,
                &load(c, &project_id, &key)?,
                &key,
                &resets_at,
            ))
        })
    }

    /// `design.budget.set {project_id, credits}`: the person sets the monthly budget; 0 turns
    /// it off. Desktop only (see the daemon's governance gate).
    pub fn design_budget_set(&self, raw: Value, principal: &str) -> Result<Value> {
        let project_id = project_param(&raw)?;
        let credits = credits_param(&raw)?;
        let (key, resets_at) = period(self.now_ms())?;
        let now = self.now();
        self.tx(|tx| {
            if credits == 0 {
                tx.execute(
                    "DELETE FROM design_budgets WHERE project_id = ?1",
                    [&project_id],
                )?;
            } else {
                tx.execute(
                    "INSERT INTO design_budgets (project_id, credits, set_by, set_at) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(project_id) DO UPDATE SET credits = ?2, set_by = ?3, set_at = ?4",
                    params![project_id, i64::try_from(credits).unwrap_or(i64::MAX), principal, now],
                )?;
            }
            ev(
                "DESIGN.BUDGET.SET",
                json!({"projectId": project_id, "credits": credits, "setBy": principal, "period": "month"}),
            )
            .tag("projectId", &project_id)
            .emit(tx)?;
            Ok(budget_json(&project_id, &load(tx, &project_id, &key)?, &key, &resets_at))
        })
    }
}

fn budget_json(project_id: &str, budget: &Budget, key: &str, resets_at: &str) -> Value {
    let mut out = json!({
        "project_id": project_id,
        "period": "month",
        "period_key": key,
        "resets_at": resets_at,
        "used": budget.used,
        "max_credits": MAX_CREDITS,
    });
    match (budget.limit, budget.remaining()) {
        (Some(limit), Some(remaining)) => {
            out["state"] = json!(if remaining == 0 { "used_up" } else { "within" });
            out["credits"] = json!(limit);
            out["remaining"] = json!(remaining);
        }
        _ => out["state"] = json!("none"),
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_period_is_the_calendar_month_in_utc() {
        // 2026-11-30T23:59:59.999Z and the next millisecond.
        let last = 1_796_083_199_999;
        assert_eq!(
            period(last).unwrap(),
            ("2026-11".to_owned(), "2026-12-01T00:00:00Z".to_owned())
        );
        assert_eq!(
            period(last + 1).unwrap(),
            ("2026-12".to_owned(), "2027-01-01T00:00:00Z".to_owned())
        );
        // A clock no calendar can hold is an error, never a made-up month.
        assert!(period(i64::MAX).is_err());
    }

    #[test]
    fn a_held_design_says_why_and_points_at_the_setting_only_where_a_budget_helps() {
        let budget = Budget {
            limit: Some(3),
            set_by: Some("local:person".into()),
            used: 3,
            period: "2026-11".into(),
        };
        let none = Budget {
            limit: None,
            set_by: None,
            used: 0,
            period: "2026-11".into(),
        };
        for (verdict, state, link, says) in [
            (
                Verdict::None(none.clone()),
                "none",
                true,
                "Set a Juice budget",
            ),
            (Verdict::UsedUp(budget.clone()), "used_up", true, "used up"),
            (Verdict::Managed(none), "managed", false, "needs your OK"),
            (Verdict::Within(budget), "within", false, "needs your OK"),
        ] {
            let shown = verdict.to_json();
            assert_eq!(shown["state"], state);
            assert_eq!(shown.get("settings").is_some(), link, "{state}");
            assert!(verdict.message().contains(says), "{state}");
            assert_eq!(verdict.answered(), state == "within");
        }
    }

    #[test]
    fn a_design_costs_one_credit_per_direction() {
        assert_eq!(credits_for(&json!({"prompt": "x"})), 1);
        assert_eq!(credits_for(&json!({"prompt": "x", "count": 4})), 4);
    }

    #[test]
    fn only_making_a_design_is_answered_by_the_budget() {
        assert!(is_create("design.generation.create"));
        assert!(!is_create("design.generation.share"));
        assert!(!is_create("design.generation.delete"));
    }
}
