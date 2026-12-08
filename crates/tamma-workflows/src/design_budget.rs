//! The optional Juice budget: how many US dollars of Juice designs a project's designer may
//! spend in one calendar month (UTC) without asking first.
//!
//! * **No budget (the default).** Making a design asks every time (`design.generation.create`
//!   is an always-ask action).
//! * **Budget set.** When the rules ask before a design, the budget answers that ask while the
//!   whole create (all `count` designs) fits in what is left this month. The create that would
//!   go over asks again, and the answer says the budget is used up.
//! * **Only that ask.** The budget answers nothing else: sharing a design, deleting one, or
//!   any other action asks as before. A refusal is never answered.
//!
//! **Money.** Juice bills in US dollars. Each create's spend is the drop in the account's
//! `balance_usd` across the call (`get_account` before and after, a read-only call). When that
//! cannot be measured, it is `count` × the per-design price Tamma last learned (from the
//! account, from a `402 INSUFFICIENT_FUNDS` answer's `estimated_per_design_usd`, or from an
//! earlier measured drop). Every spend records which of the two it was. Amounts are kept in
//! micro-dollars.
//!
//! Every answer the budget gives is on record like a person's: the rules' ask
//! (`DECISION.AUDIT.MADE`) and the budget's answer to it (`DESIGN.BUDGET.APPROVED`). Every create
//! Juice may have charged for is `DESIGN.BUDGET.SPENT`, whoever approved it.
//!
//! **Allow on the card.** A design step's create that is held for the person stops the step
//! ([`hold`]); answering Allow on that card approves exactly that create ([`allow_held`]), which
//! the step runs once before its next turn ([`Workflows::run_allowed_design`]).

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use time::{Month, OffsetDateTime};

use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::service::Workflows;

/// The registry action the budget answers for. No other action is ever answered by it.
pub const BUDGET_ACTION: &str = "design.generation.create";
/// The largest budget a person can set, in US dollars per month.
pub const MAX_USD: u64 = 10_000;
const MICROS: u64 = 1_000_000;
/// The largest per-design price Tamma keeps: the largest budget. A larger one is never learned,
/// and a stored one is unreadable (a create's estimate must fit what can be recorded).
const MAX_PRICE_MICROS: u64 = MAX_USD * MICROS;
/// Where the setting lives in Tamma Desktop (Settings → section/page).
pub const SETTINGS_PAGE: &str = "automation/design-budget";

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS design_budgets (
    project_id TEXT PRIMARY KEY,
    limit_micros INTEGER NOT NULL,
    set_by TEXT NOT NULL,
    set_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS design_spend (
    spend_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    period TEXT NOT NULL,
    designs INTEGER NOT NULL,
    usd_micros INTEGER NOT NULL,
    source TEXT NOT NULL,
    answered_by TEXT NOT NULL,
    decision_id TEXT NOT NULL,
    outcome TEXT NOT NULL,
    at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS design_spend_period ON design_spend(project_id, period);
CREATE TABLE IF NOT EXISTS design_price (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    per_design_micros INTEGER NOT NULL,
    source TEXT NOT NULL,
    at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS design_held (
    workflow_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    args TEXT NOT NULL,
    decision_id TEXT NOT NULL,
    allowed_by TEXT,
    at TEXT NOT NULL
);
";

/// The designs one create makes, each billed on its own (`count`, 1 to 4, default 1).
pub fn designs_for(args: &Value) -> u64 {
    args["count"].as_u64().unwrap_or(1)
}

/// A non-negative US dollar amount in micro-dollars.
pub fn usd_micros(value: &Value) -> Option<u64> {
    let usd = value.as_f64().filter(|v| v.is_finite() && *v >= 0.0)?;
    // In range by the filter and the cap: the largest is far below u64::MAX micro-dollars.
    let micros = (usd * MICROS as f64).round();
    (micros <= u64::MAX as f64 / 2.0).then_some(micros as u64)
}

/// Micro-dollars as a US dollar number.
pub fn usd(micros: u64) -> Value {
    json!(micros as f64 / MICROS as f64)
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

/// What `get_account` said about money.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Account {
    pub balance: Option<u64>,
    pub per_design: Option<u64>,
}

impl Account {
    pub fn read(value: &Value) -> Account {
        Account {
            balance: usd_micros(&value["balance_usd"]),
            per_design: usd_micros(&value["estimated_per_design_usd"]),
        }
    }
}

/// How a spend was worked out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The account balance dropped by this much across the call.
    Measured,
    /// `count` × the last known per-design price.
    Estimated,
    /// Neither could be had: the designs are counted, the dollars are not known.
    Unknown,
}

impl Source {
    pub const fn as_str(self) -> &'static str {
        match self {
            Source::Measured => "measured",
            Source::Estimated => "estimated",
            Source::Unknown => "unknown",
        }
    }
}

/// What a create spent by the balance: the drop, when the balance was read before and after
/// it and fell.
pub fn measured(before: Option<u64>, after: Option<u64>) -> Option<u64> {
    match (before, after) {
        (Some(b), Some(a)) if b > a => Some(b - a),
        _ => None,
    }
}

/// What a create is put on record at before it is sent: designs × the known price, or $0
/// with nothing known.
pub fn estimate(designs: u64, price: Option<u64>) -> (u64, Source) {
    match price {
        Some(p) => (p.saturating_mul(designs), Source::Estimated),
        None => (0, Source::Unknown),
    }
}

/// A budget the person set: micro-dollars per month, and who set it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limit {
    pub micros: u64,
    pub set_by: String,
}

/// A project's budget this month.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Budget {
    /// `None` when no budget is set.
    pub limit: Option<Limit>,
    /// Micro-dollars recorded as spent this month.
    pub used: u64,
    /// Designs recorded this month.
    pub designs: u64,
    pub period: String,
}

impl Budget {
    pub fn remaining(&self) -> Option<u64> {
        self.limit.as_ref().map(|l| self.left_of(l))
    }

    fn left_of(&self, limit: &Limit) -> u64 {
        limit.micros.saturating_sub(self.used)
    }

    /// `limit_usd` and `remaining_usd`, when a budget is set.
    fn add_limit(&self, out: &mut Value, limit_key: &str, remaining_key: &str) {
        if let Some(l) = &self.limit {
            out[limit_key] = usd(l.micros);
            out[remaining_key] = usd(self.left_of(l));
        }
    }

    /// The budget fields every answer carries (never JSON null: an absent value is left out).
    fn facts(&self) -> Value {
        let mut out =
            json!({"used_usd": usd(self.used), "designs": self.designs, "period": self.period});
        self.add_limit(&mut out, "limit_usd", "remaining_usd");
        out
    }
}

/// A stored budget record Tamma could not have written: an amount that is negative or not a
/// whole number, this month's spends adding past what can be summed, or who set the budget not
/// being text. The records were changed outside Tamma, and nothing that depends on them is
/// trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unreadable;

/// What the person and the designer are told about [`Unreadable`] records.
pub const UNREADABLE: &str = "Tamma could not read this project's Juice budget records: they hold a value Tamma never writes.";

/// What the person and the designer are told when a create's spend could not be written (a
/// locked, full or damaged database): the budget records themselves are not at fault.
pub const UNWRITTEN: &str = "Tamma could not put this design's spend on record: its database refused the write (it may be locked, full or damaged).";

/// What they are told when the budget records could not be read at all (a locked or damaged
/// database, a missing table): no stored value is at fault.
pub const UNREAD: &str = "Tamma could not read this project's Juice budget records: its database refused the read (it may be locked or damaged).";

/// What they are told when the clock gives no calendar month to count the spend in.
pub const NO_MONTH: &str = "Tamma could not tell which month this design's spend belongs to: this computer's clock reads a time outside the calendar.";

/// Why a create was not sent: its spend could not be put on record first. Every failure
/// before the send is one of these, so the caller always gets an answer, never an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotKept {
    /// The budget records hold a value Tamma never writes. Only the person can fix them.
    Unreadable,
    /// The database refused to read the records (locked, damaged, a missing table).
    Unread,
    /// The records are fine but the database refused the write (locked, full or damaged).
    Unwritten,
    /// The clock is outside the calendar, so there is no month to count the spend in.
    NoMonth,
}

impl NotKept {
    /// What went wrong, in the person's words.
    pub(crate) fn message(self) -> &'static str {
        match self {
            NotKept::Unreadable => UNREADABLE,
            NotKept::Unread => UNREAD,
            NotKept::Unwritten => UNWRITTEN,
            NotKept::NoMonth => NO_MONTH,
        }
    }

    /// What the person can do about it.
    pub(crate) fn remedy(self) -> &'static str {
        match self {
            NotKept::Unreadable => "Fix or remove the budget records",
            NotKept::Unread => "Check that Tamma can read its database",
            NotKept::Unwritten => "Check that Tamma can write to its database",
            NotKept::NoMonth => "Check this computer's date and time",
        }
    }
}

/// A project's budget this month and the known per-design price, read together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct State {
    pub budget: Budget,
    pub price: Option<u64>,
}

/// Reads the project's budget this month and the price, or says the records are unreadable.
/// Every value read below is checked first (its type, its sign, the month's sums), so no read
/// below can fail on a stored value.
pub(crate) fn state(
    conn: &Connection,
    project_id: &str,
    period: &str,
) -> Result<std::result::Result<State, Unreadable>> {
    let negative: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM design_budgets WHERE project_id = ?1
                       AND (typeof(limit_micros) <> 'integer' OR limit_micros < 0
                            OR typeof(set_by) <> 'text'))
             OR EXISTS(SELECT 1 FROM design_spend WHERE project_id = ?1 AND period = ?2
                       AND (typeof(usd_micros) <> 'integer' OR typeof(designs) <> 'integer'
                            OR usd_micros < 0 OR designs < 0))
             OR (SELECT COALESCE(TOTAL(usd_micros), 0) >= 9.0e18 OR COALESCE(TOTAL(designs), 0) >= 9.0e18
                 FROM design_spend WHERE project_id = ?1 AND period = ?2)",
        params![project_id, period],
        |r| r.get(0),
    )?;
    if negative {
        return Ok(Err(Unreadable));
    }
    // `set_by` is read as bytes: text that is not UTF-8 is still `text` to SQLite.
    let row: Option<(u64, Vec<u8>)> = conn
        .query_row(
            "SELECT limit_micros, set_by FROM design_budgets WHERE project_id = ?1",
            [project_id],
            |r| Ok((r.get(0)?, r.get_ref(1)?.as_bytes()?.to_vec())),
        )
        .optional()?;
    let limit = match row.map(|(micros, set_by)| (micros, String::from_utf8(set_by))) {
        None => None,
        Some((micros, Ok(set_by))) => Some(Limit { micros, set_by }),
        Some((_, Err(_))) => return Ok(Err(Unreadable)),
    };
    // A create Juice refused is on record as not charged and counts for nothing.
    let (used, designs): (u64, u64) = conn.query_row(
        "SELECT COALESCE(SUM(usd_micros), 0), COALESCE(SUM(designs), 0) FROM design_spend
         WHERE project_id = ?1 AND period = ?2 AND outcome <> 'not_charged'",
        params![project_id, period],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let Ok(price) = checked_price(conn)? else {
        return Ok(Err(Unreadable));
    };
    Ok(Ok(State {
        budget: Budget {
            limit,
            used,
            designs,
            period: period.to_owned(),
        },
        price,
    }))
}

/// The stored per-design price: a whole number above $0 and at most the largest budget, or
/// unreadable (a price of $0 would make every create free; a larger one cannot be recorded).
fn checked_price(conn: &Connection) -> Result<std::result::Result<Option<u64>, Unreadable>> {
    let row: Option<Option<u64>> = conn
        .query_row(
            "SELECT CASE WHEN typeof(per_design_micros) = 'integer' AND per_design_micros > 0
                              AND per_design_micros <= ?1 THEN per_design_micros END
             FROM design_price WHERE id = 1",
            [MAX_PRICE_MICROS],
            |r| r.get(0),
        )
        .optional()?;
    Ok(match row {
        None => Ok(None),
        Some(Some(price)) => Ok(Some(price)),
        Some(None) => Err(Unreadable),
    })
}

/// [`state`] for an RPC answer: unreadable records are the call's error, in plain words.
fn readable(conn: &Connection, project_id: &str, period: &str) -> Result<State> {
    state(conn, project_id, period)?.map_err(|Unreadable| WorkflowError::internal(UNREADABLE))
}

fn learn_price(conn: &Connection, micros: u64, source: &str, now: &str) -> Result<()> {
    // A design is never free: a price of $0 (or one that rounds to it) would let every create
    // fit any budget, so it is not learned and the price stays unknown (the budget then asks).
    // One above the largest budget is not a price Tamma keeps either.
    if micros == 0 || micros > MAX_PRICE_MICROS {
        return Ok(());
    }
    conn.execute(
        "INSERT INTO design_price (id, per_design_micros, source, at) VALUES (1, ?1, ?2, ?3)
         ON CONFLICT(id) DO UPDATE SET per_design_micros = ?1, source = ?2, at = ?3",
        params![micros, source, now],
    )?;
    Ok(())
}

/// What the budget says about one ask before a create.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// No budget is set: the person answers.
    None(Budget),
    /// A budget is set but Tamma does not know yet what a design costs, so it cannot tell
    /// whether this one fits.
    Unpriced(Budget),
    /// The create would go over what is left this month.
    UsedUp(Budget),
    /// The budget answers: the create fits.
    Within(Budget),
}

impl Verdict {
    pub fn answered(&self) -> bool {
        self.held_message().is_none()
    }

    /// What a held or approved answer says about the budget. `settings` names the page that
    /// lets the person stop being asked, only where setting or raising a budget would.
    pub fn to_json(&self) -> Value {
        let (state, budget) = match self {
            Verdict::None(b) => ("none", b),
            Verdict::Unpriced(b) => ("unpriced", b),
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

    /// Why the create is held for the person, or None when the budget answered.
    pub fn held_message(&self) -> Option<&'static str> {
        match self {
            Verdict::None(_) => Some("Making a design spends money on Juice, so it needs your OK. Set a Juice budget in Settings to stop being asked."),
            Verdict::UsedUp(_) => Some("The Juice budget for this month is used up, so this design needs your OK. Raise the budget in Settings, or wait for next month."),
            Verdict::Unpriced(_) => Some("Tamma does not know yet what a Juice design costs, so it cannot check the budget. This design needs your OK."),
            Verdict::Within(_) => None,
        }
    }
}

/// One ask before a create, for the budget to answer.
pub(crate) struct Ask<'a> {
    pub project_id: &'a str,
    /// The rules' ask the budget answers (`DECISION.AUDIT.MADE`, outcome `escalate`).
    pub ask: &'a tamma_decide::decision::AuditEvent,
    /// The budget this month, read under the spend lock before the ask.
    pub budget: Budget,
    pub designs: u64,
    /// The whole create's expected cost, when a price is known.
    pub cost: Option<u64>,
}

/// Decides one ask before a create inside the ask's own transaction, and records the budget's
/// answer when it gives one.
pub(crate) fn answer(tx: &Connection, ask: Ask<'_>) -> Result<Verdict> {
    let budget = ask.budget;
    Ok(match (&budget.limit, ask.cost) {
        (None, _) => Verdict::None(budget),
        (Some(_), None) => Verdict::Unpriced(budget),
        (Some(limit), Some(cost)) if cost <= budget.left_of(limit) => {
            let left = budget.left_of(limit);
            let event_id = ev(
                "DESIGN.BUDGET.APPROVED",
                json!({
                    "projectId": ask.project_id,
                    "decisionId": ask.ask.audit_id,
                    "actionId": BUDGET_ACTION,
                    "answeredBy": "budget",
                    "rule": "budget",
                    "budgetSetBy": limit.set_by,
                    "designs": ask.designs,
                    "estimatedUsd": usd(cost),
                    "limitUsd": usd(limit.micros),
                    "usedUsd": usd(budget.used),
                    "remainingUsd": usd(left - cost),
                    "period": budget.period,
                }),
            )
            .tag("projectId", ask.project_id)
            .tag("decisionId", &ask.ask.audit_id)
            .emit_keyed(tx)?;
            // The same answer in the shared decision record: decider `rules`, rule `budget`.
            crate::decision::emit_decision_audit(
                tx,
                &tamma_decide::decision::AuditEvent::budget_resolution(ask.ask, event_id),
            )?;
            // The approved answer shows the budget as it stands with this create in it.
            let mut b = budget;
            b.used = b.used.saturating_add(cost);
            b.designs += ask.designs;
            Verdict::Within(b)
        }
        (Some(_), Some(_)) => Verdict::UsedUp(budget),
    })
}

/// A reserved create's spend while that create is live in this process. Dropping it (after
/// the create's own settle, or when the create ends any other way) hands an unsettled row to
/// start-up recovery.
pub(crate) struct InFlight<'a> {
    workflows: &'a Workflows,
    pub(crate) spend_id: String,
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        crate::service::lock(&self.workflows.design_in_flight).remove(&self.spend_id);
    }
}

/// A create about to be sent, put on record first.
pub(crate) struct Reserve<'a> {
    pub project_id: &'a str,
    pub decision_id: &'a str,
    pub designs: u64,
    pub answered_by: &'static str,
}

/// What Juice did with a create that was put on record.
pub(crate) enum Charge {
    /// Juice may have charged (`ok`, or `outcome_unknown`), with the balance around the call.
    Charged {
        outcome: &'static str,
        before: Option<u64>,
        after: Option<u64>,
    },
    /// A definite refusal: nothing was made or charged.
    NotCharged,
}

/// A design step's create held for the person: the exact arguments the person allows.
pub(crate) fn hold(
    tx: &Connection,
    workflow_id: &str,
    project_id: &str,
    args: &Value,
    decision_id: &str,
    now: &str,
) -> Result<()> {
    tx.execute(
        "INSERT INTO design_held (workflow_id, project_id, args, decision_id, allowed_by, at)
         VALUES (?1, ?2, ?3, ?4, NULL, ?5)
         ON CONFLICT(workflow_id) DO UPDATE SET project_id = ?2, args = ?3, decision_id = ?4, allowed_by = NULL, at = ?5",
        params![workflow_id, project_id, args.to_string(), decision_id, now],
    )?;
    Ok(())
}

/// The person answered Allow on a held create's card: that create is approved, once. Records
/// the person's answer to the ask like any person's approval.
pub(crate) fn allow_held(
    tx: &Connection,
    workflow_id: &str,
    card_decision_id: &str,
    principal: &str,
) -> Result<()> {
    // Only the create the answered card showed: its ask's decision id must match the held one.
    let held: Option<(String, String)> = tx
        .query_row(
            "SELECT project_id, decision_id FROM design_held
             WHERE workflow_id = ?1 AND decision_id = ?2 AND allowed_by IS NULL",
            params![workflow_id, card_decision_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((project_id, decision_id)) = held else {
        return Ok(());
    };
    tx.execute(
        "UPDATE design_held SET allowed_by = ?2 WHERE workflow_id = ?1",
        params![workflow_id, principal],
    )?;
    let dial = crate::policy::load_policy(tx)?.global_dial;
    let resolution = tamma_decide::decision::AuditEvent::human_resolution(
        project_id.as_str(),
        workflow_id,
        tamma_decide::decision::DecisionKind::ToolApproval,
        BUDGET_ACTION,
        "Make a design with Juice",
        crate::governance::ALWAYS_HUMAN,
        dial,
        tamma_decide::decision::DecisionOutcome::Proceed,
        tamma_decide::decision::ChoiceId::allow_once(),
    );
    crate::decision::emit_decision_audit(tx, &resolution)?;
    ev(
        "DESIGN.APPROVAL.ALLOWED",
        json!({
            "projectId": project_id,
            "workflowId": workflow_id,
            "decisionId": decision_id,
            "resolutionId": resolution.audit_id,
            "actionId": BUDGET_ACTION,
            "answeredBy": principal,
        }),
    )
    .tag("projectId", &project_id)
    .tag("decisionId", &decision_id)
    .emit(tx)
}

/// An allowed create, taken so it runs once.
pub(crate) struct Allowed {
    pub project_id: String,
    pub args: Value,
    pub decision_id: String,
    pub allowed_by: String,
}

pub(crate) fn take_allowed(tx: &Connection, workflow_id: &str) -> Result<Option<Allowed>> {
    let row: Option<(String, String, String, String)> = tx
        .query_row(
            "SELECT project_id, args, decision_id, allowed_by FROM design_held
             WHERE workflow_id = ?1 AND allowed_by IS NOT NULL",
            [workflow_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((project_id, args, decision_id, allowed_by)) = row else {
        return Ok(None);
    };
    tx.execute(
        "DELETE FROM design_held WHERE workflow_id = ?1",
        [workflow_id],
    )?;
    Ok(Some(Allowed {
        project_id,
        args: serde_json::from_str(&args)?,
        decision_id,
        allowed_by,
    }))
}

fn usd_param(raw: &Value) -> Result<u64> {
    match raw.get("usd").and_then(usd_micros) {
        Some(micros) if micros <= MAX_USD * MICROS => Ok(micros),
        _ => Err(WorkflowError::invalid(format!(
            "`usd` must be an amount from 0 (no budget) to {MAX_USD} US dollars"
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
    /// The project's budget this month and the known price, or why it could not be had.
    pub(crate) fn design_budget_state(
        &self,
        project_id: &str,
        now_ms: i64,
    ) -> std::result::Result<State, NotKept> {
        let (key, _) = period(now_ms).map_err(|_| NotKept::NoMonth)?;
        match self.read(|c| state(c, project_id, &key)) {
            Ok(Ok(state)) => Ok(state),
            Ok(Err(Unreadable)) => Err(NotKept::Unreadable),
            Err(error) => {
                tracing::warn!(error = %error, "a Juice project's budget records could not be read");
                Err(NotKept::Unread)
            }
        }
    }

    /// Remembers a per-design price Juice told Tamma (`source` says where it came from).
    pub(crate) fn learn_design_price(&self, micros: u64, source: &str) -> Result<()> {
        let now = self.now();
        self.tx(|tx| learn_price(tx, micros, source, &now))
    }

    /// Puts a create on record before it is sent: a `pending` spend at its estimate, which
    /// counts toward the month until it is settled. A create whose record cannot be written
    /// must not be sent, and the error says why ([`NotKept`]). The spend is in flight from the
    /// moment its row is written until the returned [`InFlight`] is dropped.
    pub(crate) fn reserve_design_spend(
        &self,
        r: &Reserve<'_>,
    ) -> std::result::Result<InFlight<'_>, NotKept> {
        let (period, _) = period(self.now_ms()).map_err(|_| NotKept::NoMonth)?;
        let now = self.now();
        let spend_id = crate::service::new_id();
        // Held while the row is written, so recovery never sees it pending and not in flight.
        let mut in_flight = crate::service::lock(&self.design_in_flight);
        let kept = self.tx(|tx| {
            let price = match checked_price(tx) {
                Ok(Ok(price)) => price,
                Ok(Err(Unreadable)) => return Ok(Err(NotKept::Unreadable)),
                Err(error) => {
                    tracing::warn!(error = %error, "a Juice create's price could not be read");
                    return Ok(Err(NotKept::Unread));
                }
            };
            let (usd_micros, source) = estimate(r.designs, price);
            tx.execute(
                "INSERT INTO design_spend (spend_id, project_id, period, designs, usd_micros, source, answered_by, decision_id, outcome, at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'pending', ?9)",
                params![
                    spend_id,
                    r.project_id,
                    period,
                    r.designs,
                    usd_micros,
                    source.as_str(),
                    r.answered_by,
                    r.decision_id,
                    now,
                ],
            )?;
            Ok(Ok(()))
        });
        match kept {
            Ok(Ok(())) => {
                in_flight.insert(spend_id.clone());
                Ok(InFlight {
                    workflows: self,
                    spend_id,
                })
            }
            Ok(Err(cause)) => Err(cause),
            Err(error) => {
                tracing::warn!(error = %error, "a Juice create's spend could not be written");
                Err(NotKept::Unwritten)
            }
        }
    }

    /// Settles a create put on record by [`Self::reserve_design_spend`]: the measured drop, or
    /// else its estimate, with `DESIGN.BUDGET.SPENT`; or not charged after a definite refusal.
    /// A measured drop also teaches Tamma the per-design price. If this fails, the spend stays
    /// pending at its estimate and is settled on the next start.
    pub(crate) fn settle_design_spend(&self, spend_id: &str, charge: &Charge) -> Result<()> {
        let now = self.now();
        self.tx(|tx| {
            let (project_id, period, designs, estimated, source, answered_by, decision_id): (
                String,
                String,
                u64,
                u64,
                String,
                String,
                String,
            ) = tx.query_row(
                "SELECT project_id, period, designs, usd_micros, source, answered_by, decision_id
                 FROM design_spend WHERE spend_id = ?1 AND outcome = 'pending'",
                [spend_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )?;
            let Charge::Charged {
                outcome,
                before,
                after,
            } = charge
            else {
                tx.execute(
                    "UPDATE design_spend SET usd_micros = 0, outcome = 'not_charged', at = ?2
                     WHERE spend_id = ?1",
                    params![spend_id, now],
                )?;
                return Ok(());
            };
            let (usd_spent, source) = match measured(*before, *after) {
                Some(drop) => {
                    learn_price(tx, drop / designs, "measured", &now)?;
                    (drop, Source::Measured.as_str().to_owned())
                }
                None => (estimated, source),
            };
            tx.execute(
                "UPDATE design_spend SET usd_micros = ?2, source = ?3, outcome = ?4, at = ?5
                 WHERE spend_id = ?1",
                params![spend_id, usd_spent, source, outcome, now],
            )?;
            let mut payload = json!({
                "projectId": project_id,
                "decisionId": decision_id,
                "designs": designs,
                "spentUsd": usd(usd_spent),
                "source": source,
                "answeredBy": answered_by,
                "outcome": outcome,
                "period": period,
            });
            // The month with this create in it, when the records can be read at all: Juice may
            // have charged, so the spend is settled whatever the other records hold.
            if let Some(State { budget: month, .. }) = state(tx, &project_id, &period)
                .ok()
                .and_then(std::result::Result::ok)
            {
                payload["monthUsedUsd"] = usd(month.used);
                payload["monthDesigns"] = json!(month.designs);
                month.add_limit(&mut payload, "limitUsd", "remainingUsd");
            }
            ev("DESIGN.BUDGET.SPENT", payload)
                .tag("projectId", &project_id)
                .tag("decisionId", &decision_id)
                .emit(tx)
        })
    }

    /// On start: every create still pending (the daemon stopped, or its settle failed) may have
    /// been charged, so each is settled at its estimate as `outcome_unknown`. A create still
    /// live in this process settles its own spend, so its row is left to it. A row that cannot
    /// be settled stays pending and does not stop the others. Returns how many were settled.
    pub(crate) fn settle_pending_design_spends(&self) -> Result<usize> {
        // Held from the read to the last settle: a create joins this set as its row is written
        // and leaves it only after its own settle, so no row read here stops being pending.
        let in_flight = crate::service::lock(&self.design_in_flight);
        let pending: Vec<String> = self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT spend_id FROM design_spend WHERE outcome = 'pending' ORDER BY at",
            )?;
            let ids = stmt
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            Ok(ids)
        })?;
        let charge = Charge::Charged {
            outcome: "outcome_unknown",
            before: None,
            after: None,
        };
        let mut settled = 0;
        for id in pending.iter().filter(|id| !in_flight.contains(*id)) {
            match self.settle_design_spend(id, &charge) {
                Ok(()) => settled += 1,
                Err(error) => {
                    tracing::warn!(spend_id = %id, error = %error, "a pending Juice spend could not be settled; it stays pending at its estimate")
                }
            }
        }
        Ok(settled)
    }

    /// Holds a design step's create for the person's Allow.
    pub(crate) fn hold_design(
        &self,
        workflow_id: &str,
        project_id: &str,
        args: &Value,
        decision_id: &str,
    ) -> Result<()> {
        let now = self.now();
        self.tx(|tx| hold(tx, workflow_id, project_id, args, decision_id, &now))
    }

    /// Takes the create the person allowed for this workflow, so it runs exactly once.
    pub(crate) fn take_allowed_design(&self, workflow_id: &str) -> Result<Option<Allowed>> {
        self.tx(|tx| take_allowed(tx, workflow_id))
    }

    /// `governance.design_budget.get {project_id}`: the project's budget this month, used and
    /// remaining, in US dollars.
    pub fn design_budget_get(&self, raw: Value) -> Result<Value> {
        let project_id = project_param(&raw)?;
        let (key, resets_at) = period(self.now_ms())?;
        self.read(|c| {
            let State { budget, price } = readable(c, &project_id, &key)?;
            Ok(budget_json(&project_id, &budget, price, &key, &resets_at))
        })
    }

    /// `governance.design_budget.set {project_id, usd}`: the person sets the monthly budget in
    /// US dollars; 0 turns it off. Desktop only (see the daemon's governance gate).
    pub fn design_budget_set(&self, raw: Value, principal: &str) -> Result<Value> {
        let project_id = project_param(&raw)?;
        let limit = usd_param(&raw)?;
        // A create in progress is judged against one limit: a change waits until it is done.
        let _spending = crate::service::lock(&self.design_spend);
        let (key, resets_at) = period(self.now_ms())?;
        let now = self.now();
        self.tx(|tx| {
            if limit == 0 {
                tx.execute(
                    "DELETE FROM design_budgets WHERE project_id = ?1",
                    [&project_id],
                )?;
            } else {
                tx.execute(
                    "INSERT INTO design_budgets (project_id, limit_micros, set_by, set_at) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(project_id) DO UPDATE SET limit_micros = ?2, set_by = ?3, set_at = ?4",
                    params![project_id, limit, principal, now],
                )?;
            }
            ev(
                "DESIGN.BUDGET.SET",
                json!({"projectId": project_id, "limitUsd": usd(limit), "setBy": principal, "period": "month"}),
            )
            .tag("projectId", &project_id)
            .emit(tx)?;
            let State { budget, price } = readable(tx, &project_id, &key)?;
            Ok(budget_json(&project_id, &budget, price, &key, &resets_at))
        })
    }
}

fn budget_json(
    project_id: &str,
    budget: &Budget,
    price: Option<u64>,
    key: &str,
    resets_at: &str,
) -> Value {
    let mut out = json!({
        "project_id": project_id,
        "period": "month",
        "period_key": key,
        "resets_at": resets_at,
        "used_usd": usd(budget.used),
        "designs": budget.designs,
        "max_usd": MAX_USD,
    });
    if let Some(p) = price {
        out["per_design_usd"] = usd(p);
    }
    out["state"] = json!(match budget.remaining() {
        None => "none",
        Some(0) => "used_up",
        Some(_) => "within",
    });
    budget.add_limit(&mut out, "limit_usd", "remaining_usd");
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
    fn dollars_are_read_as_micro_dollars_and_bad_amounts_are_not_amounts() {
        assert_eq!(usd_micros(&json!(0.04)), Some(40_000));
        assert_eq!(usd_micros(&json!(12)), Some(12_000_000));
        assert_eq!(usd_micros(&json!(0)), Some(0));
        for bad in [json!(-0.01), json!("1"), Value::Null, json!(1e300)] {
            assert_eq!(usd_micros(&bad), None, "{bad}");
        }
        assert_eq!(usd(40_000), json!(0.04));
        let account = Account::read(&json!({"balance_usd": 3.5, "estimated_per_design_usd": 0.04}));
        assert_eq!(
            (account.balance, account.per_design),
            (Some(3_500_000), Some(40_000))
        );
        assert_eq!(Account::read(&json!({"credits": 3})), Account::default());
    }

    #[test]
    fn a_create_with_count_n_is_n_designs() {
        assert_eq!(designs_for(&json!({"prompt": "x"})), 1);
        assert_eq!(designs_for(&json!({"prompt": "x", "count": 4})), 4);
    }

    #[test]
    fn spend_is_the_measured_drop_or_else_the_estimate() {
        // The balance dropped: that is the spend, whatever the estimate says.
        assert_eq!(measured(Some(1_000_000), Some(910_000)), Some(90_000));
        // No drop seen (charged later, topped up, or not readable): the estimate stands.
        for (before, after) in [
            (Some(1_000_000), Some(1_000_000)),
            (Some(1_000_000), Some(2_000_000)),
            (None, Some(1)),
            (Some(1), None),
        ] {
            assert_eq!(measured(before, after), None);
        }
        assert_eq!(estimate(3, Some(40_000)), (120_000, Source::Estimated));
        assert_eq!(estimate(3, None), (0, Source::Unknown));
        for s in [Source::Measured, Source::Estimated, Source::Unknown] {
            assert!(!s.as_str().is_empty());
        }
    }

    #[test]
    fn a_held_design_says_why_and_points_at_the_setting_only_where_a_budget_helps() {
        let budget = Budget {
            limit: Some(Limit {
                micros: 3_000_000,
                set_by: "local:person".into(),
            }),
            used: 3_000_000,
            designs: 75,
            period: "2026-11".into(),
        };
        let none = Budget {
            limit: None,
            used: 0,
            designs: 0,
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
            (
                Verdict::Unpriced(budget.clone()),
                "unpriced",
                false,
                "does not know yet",
            ),
        ] {
            let shown = verdict.to_json();
            assert_eq!(shown["state"], state);
            assert_eq!(shown.get("settings").is_some(), link, "{state}");
            assert!(verdict.held_message().unwrap().contains(says), "{state}");
            assert!(!verdict.answered());
        }
        let within = Verdict::Within(budget);
        assert_eq!(within.to_json()["state"], "within");
        assert!(within.to_json().get("settings").is_none());
        assert_eq!((within.held_message(), within.answered()), (None, true));
    }
}
