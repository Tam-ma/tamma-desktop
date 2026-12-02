//! D4-6 — the at-most-once schedule ledger.
//!
//! Triggers (5-field cron in UTC or a fixed UTC offset, file / Git / webhook events, and manual
//! run-now) produce **occurrences**, each identified by `(schedule, kind, source_key)` under a
//! `UNIQUE` constraint. An occurrence is *claimed* in its own committed transaction before
//! anything is dispatched; a second claim of the same key is a no-op. After a crash, a claim
//! that never reached `dispatched` becomes `unknown` and is surfaced — never silently re-run.
//! Cron occurrences evaluated later than the misfire grace window are recorded as `missed`
//! (visible in history) and handled per the schedule's misfire policy.
//!
//! Limitations (documented): only UTC and fixed offsets (no tz database / DST rules);
//! webhook payload signature verification is deferred to the D7 ingress layer — this ledger
//! only enforces delivery dedupe and expiry.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use time::{Date, Duration as TimeDuration, OffsetDateTime, PrimitiveDateTime, Time, UtcOffset};

use crate::docs::parse;
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::governance::Decision;
use crate::service::{new_id, receipt_lookup, receipt_store, rfc3339_ms, stable_id, Workflows};

/// One parsed cron field (allowed values as a bitset).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Field(u64);

impl Field {
    fn has(self, v: u32) -> bool {
        v < 64 && self.0 & (1 << v) != 0
    }
}

/// A parsed 5-field cron expression (`min hour day-of-month month day-of-week`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cron {
    minute: Field,
    hour: Field,
    dom: Field,
    month: Field,
    dow: Field,
    dom_any: bool,
    dow_any: bool,
}

fn parse_field(raw: &str, min: u32, max: u32, name: &str) -> std::result::Result<Field, String> {
    let mut bits = 0u64;
    for part in raw.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((r, s)) => (
                r,
                s.parse::<u32>()
                    .map_err(|_| format!("bad step in {name}: {part:?}"))?,
            ),
            None => (part, 1),
        };
        if step == 0 {
            return Err(format!("zero step in {name}"));
        }
        let (lo, hi) = if range == "*" {
            (min, max)
        } else if let Some((a, b)) = range.split_once('-') {
            let a = a
                .parse::<u32>()
                .map_err(|_| format!("bad {name} value {a:?}"))?;
            let b = b
                .parse::<u32>()
                .map_err(|_| format!("bad {name} value {b:?}"))?;
            (a, b)
        } else {
            let v = range
                .parse::<u32>()
                .map_err(|_| format!("bad {name} value {range:?}"))?;
            (v, if part.contains('/') { max } else { v })
        };
        if lo < min || hi > max || lo > hi {
            return Err(format!("{name} out of range [{min}, {max}]: {part:?}"));
        }
        let mut v = lo;
        while v <= hi {
            bits |= 1 << v;
            v += step;
        }
    }
    Ok(Field(bits))
}

impl Cron {
    pub fn parse(expr: &str) -> std::result::Result<Cron, String> {
        let parts: Vec<&str> = expr.split_whitespace().collect();
        if parts.len() != 5 {
            return Err(
                "cron needs exactly 5 fields: minute hour day-of-month month day-of-week".into(),
            );
        }
        let mut dow = parse_field(parts[4], 0, 7, "day-of-week")?;
        if dow.has(7) {
            dow = Field((dow.0 | 1) & !(1 << 7));
        }
        Ok(Cron {
            minute: parse_field(parts[0], 0, 59, "minute")?,
            hour: parse_field(parts[1], 0, 23, "hour")?,
            dom: parse_field(parts[2], 1, 31, "day-of-month")?,
            month: parse_field(parts[3], 1, 12, "month")?,
            dow,
            dom_any: parts[2] == "*",
            dow_any: parts[4] == "*",
        })
    }

    fn day_matches(&self, d: Date) -> bool {
        if !self.month.has(u32::from(u8::from(d.month()))) {
            return false;
        }
        let dom = self.dom.has(u32::from(d.day()));
        let dow = self
            .dow
            .has(u32::from(d.weekday().number_days_from_sunday()));
        match (self.dom_any, self.dow_any) {
            (true, true) => true,
            (false, true) => dom,
            (true, false) => dow,
            // Vixie semantics: both restricted → either matches.
            (false, false) => dom || dow,
        }
    }

    /// The shortest gap in minutes between two consecutive runs, at any time. A fixed offset
    /// has no daylight saving, so every run day has the same times: the gap is the tightest one
    /// within a day, or the one across midnight when two consecutive days both run. Days are
    /// scanned over one full 400-year Gregorian cycle from `from_ms`, after which the calendar
    /// (weekdays included) repeats, so a day-of-month and day-of-week pair that lines up only
    /// once a decade is still found. `None` when no two runs fall on the same or consecutive
    /// days (they are then at least a day apart).
    pub fn min_gap_minutes(&self, from_ms: i64, offset: UtcOffset) -> Option<i64> {
        let times: Vec<i64> = (0..24u32)
            .filter(|h| self.hour.has(*h))
            .flat_map(|h| {
                (0..60u32)
                    .filter(|m| self.minute.has(*m))
                    .map(move |m| i64::from(h * 60 + m))
            })
            .collect();
        let (first, last) = (*times.first()?, *times.last()?);
        let within = times.windows(2).map(|w| w[1] - w[0]).min();
        let mut day = OffsetDateTime::from_unix_timestamp(from_ms.div_euclid(1000))
            .ok()?
            .to_offset(offset)
            .date();
        let mut across = None;
        let mut prev_ran = false;
        // 146,097 days: one Gregorian cycle (cheap: a bit test per day).
        for _ in 0..146_097 {
            let runs = self.day_matches(day);
            if runs && prev_ran {
                across = Some(24 * 60 - last + first);
                break;
            }
            prev_ran = runs;
            match day.next_day() {
                Some(next) => day = next,
                // The end of the calendar: what was found so far stands.
                None => break,
            }
        }
        match (within, across) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// First fire time strictly after `after_ms` (UTC ms), evaluated in `offset`. Searches at
    /// most ~5 years ahead.
    pub fn next_after(&self, after_ms: i64, offset: UtcOffset) -> Option<i64> {
        let start = OffsetDateTime::from_unix_timestamp(after_ms.div_euclid(1000))
            .ok()?
            .to_offset(offset)
            .replace_second(0)
            .ok()?
            + TimeDuration::minutes(1);
        let mut day = start.date();
        for _ in 0..(366 * 5) {
            if self.day_matches(day) {
                let first_day = day == start.date();
                for h in 0..24u8 {
                    if !self.hour.has(u32::from(h)) || (first_day && h < start.hour()) {
                        continue;
                    }
                    for m in 0..60u8 {
                        if !self.minute.has(u32::from(m))
                            || (first_day && h == start.hour() && m < start.minute())
                        {
                            continue;
                        }
                        let t = PrimitiveDateTime::new(day, Time::from_hms(h, m, 0).ok()?)
                            .assume_offset(offset);
                        return i64::try_from(t.unix_timestamp_nanos() / 1_000_000).ok();
                    }
                }
            }
            day = day.next_day()?;
        }
        None
    }
}

/// `UTC`, `Z`, or a fixed `±HH:MM` offset.
pub fn parse_offset(raw: &str) -> std::result::Result<UtcOffset, String> {
    if raw.eq_ignore_ascii_case("utc") || raw == "Z" {
        return Ok(UtcOffset::UTC);
    }
    let bytes = raw.as_bytes();
    let ok = bytes.len() == 6 && matches!(bytes[0], b'+' | b'-') && bytes[3] == b':';
    let parse = |s: &str| s.parse::<i8>().map_err(|_| format!("bad offset {raw:?}"));
    if !ok {
        return Err(format!("timezone must be UTC or a fixed ±HH:MM offset (tz database names are not supported): {raw:?}"));
    }
    let sign = if bytes[0] == b'-' { -1 } else { 1 };
    UtcOffset::from_hms(sign * parse(&raw[1..3])?, sign * parse(&raw[4..6])?, 0)
        .map_err(|e| e.to_string())
}

/// A schedule trigger.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Trigger {
    Cron {
        expr: String,
        #[serde(default = "utc")]
        tz: String,
    },
    /// A file change reported by the daemon's watcher (`source_key` = path + content digest).
    File { path_glob: String },
    /// A ref update (`source_key` = `<ref>@<sha>`).
    Git { r#ref: String },
    /// A webhook delivery (`source_key` = delivery id); deliveries older than `ttl_ms` expire.
    Webhook {
        #[serde(default = "default_ttl")]
        ttl_ms: i64,
    },
}

fn utc() -> String {
    "UTC".into()
}

fn default_ttl() -> i64 {
    300_000
}

impl Trigger {
    fn kind(&self) -> &'static str {
        match self {
            Trigger::Cron { .. } => "cron",
            Trigger::File { .. } => "file",
            Trigger::Git { .. } => "git",
            Trigger::Webhook { .. } => "webhook",
        }
    }

    fn validate(&self) -> Result<()> {
        match self {
            Trigger::Cron { expr, tz } => {
                Cron::parse(expr).map_err(|e| {
                    WorkflowError::coded(
                        tamma_core::ErrorCode::InvalidParams,
                        "SCHEDULE.CRON.INVALID",
                        e,
                    )
                })?;
                parse_offset(tz).map_err(|e| {
                    WorkflowError::coded(
                        tamma_core::ErrorCode::InvalidParams,
                        "SCHEDULE.TZ.UNSUPPORTED",
                        e,
                    )
                })?;
            }
            Trigger::File { path_glob } if path_glob.is_empty() || path_glob.len() > 512 => {
                return Err(WorkflowError::invalid(
                    "`path_glob` must be 1–512 characters",
                ))
            }
            Trigger::Git { r#ref } if r#ref.is_empty() || r#ref.len() > 256 => {
                return Err(WorkflowError::invalid("`ref` must be 1–256 characters"))
            }
            Trigger::Webhook { ttl_ms } if !(1_000..=86_400_000).contains(ttl_ms) => {
                return Err(WorkflowError::invalid(
                    "`ttl_ms` must be in [1000, 86400000]",
                ))
            }
            _ => {}
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Schedule {
    pub schedule_id: String,
    pub version: i64,
    pub project_id: String,
    pub definition_id: String,
    pub trigger: Trigger,
    pub input: Value,
    pub enabled: bool,
    /// `skip` | `queue_one`.
    pub overlap: String,
    /// `skip` | `run_latest`.
    pub misfire: String,
    pub cursor_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

const SELECT_SCHEDULE: &str =
    "SELECT schedule_id, version, project_id, definition_id, trigger, input,
    enabled, overlap, misfire, cursor_ms, last_error, created_at, updated_at FROM schedules";

fn row_to_schedule(r: &rusqlite::Row<'_>) -> rusqlite::Result<Schedule> {
    let trigger: String = r.get(4)?;
    let input: String = r.get(5)?;
    Ok(Schedule {
        schedule_id: r.get(0)?,
        version: r.get(1)?,
        project_id: r.get(2)?,
        definition_id: r.get(3)?,
        trigger: serde_json::from_str(&trigger).unwrap_or(Trigger::Webhook {
            ttl_ms: default_ttl(),
        }),
        input: serde_json::from_str(&input).unwrap_or(Value::Null),
        enabled: r.get::<_, i64>(6)? != 0,
        overlap: r.get(7)?,
        misfire: r.get(8)?,
        cursor_ms: r.get(9)?,
        last_error: r.get(10)?,
        created_at: r.get(11)?,
        updated_at: r.get(12)?,
    })
}

fn load_schedule(conn: &Connection, id: &str) -> Result<Schedule> {
    conn.query_row(
        &format!("{SELECT_SCHEDULE} WHERE schedule_id = ?1"),
        [id],
        row_to_schedule,
    )
    .optional()?
    .ok_or_else(|| WorkflowError::not_found(format!("schedule {id} not found")))
}

fn sched_event(
    conn: &Connection,
    ty: &'static str,
    s: &Schedule,
    status: &str,
    extra: Value,
) -> Result<()> {
    let mut payload = json!({"scheduleId": s.schedule_id, "status": status, "projectId": s.project_id, "definitionId": s.definition_id, "version": s.version});
    if let (Some(o), Value::Object(e)) = (payload.as_object_mut(), extra) {
        o.extend(e);
    }
    ev(ty, payload)
        .tag("scheduleId", &s.schedule_id)
        .tag("projectId", &s.project_id)
        .emit(conn)
}

/// Keys a schedule's `input` may set on the started workflow.
const INPUT_KEYS: &[&str] = &[
    "issue_id",
    "repo_id",
    "repo_path",
    "base_ref",
    "test_command",
    "lint_command",
    "brief",
    "title",
    "dry_run",
    "input",
];

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CreateParams {
    definition_id: String,
    trigger: Trigger,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    schedule_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    overlap: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    misfire: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    command_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScheduleRef {
    schedule_id: String,
    #[serde(default)]
    expected_version: Option<i64>,
    #[serde(default)]
    command_id: Option<String>,
    #[serde(default)]
    wait: Option<bool>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TriggerParams {
    schedule_id: String,
    source_key: String,
    /// When the event happened (webhook expiry), UTC ms; defaults to now.
    #[serde(default)]
    occurred_at_ms: Option<i64>,
    #[serde(default)]
    detail: Option<Value>,
    #[serde(default)]
    wait: Option<bool>,
}

/// Claim outcome.
enum Claim {
    Claimed(String),
    Duplicate(String),
}

impl Workflows {
    fn claim(
        &self,
        s: &Schedule,
        kind: &str,
        source_key: &str,
        scheduled_for_ms: i64,
        state: &str,
        detail: Value,
    ) -> Result<Claim> {
        let now = self.now();
        self.tx(|tx| {
            if let Some(existing) = tx
                .query_row(
                    "SELECT occurrence_id FROM occurrences WHERE schedule_id = ?1 AND kind = ?2 AND source_key = ?3",
                    params![s.schedule_id, kind, source_key],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            {
                return Ok(Claim::Duplicate(existing));
            }
            let id = format!("occ-{}", new_id());
            tx.execute(
                "INSERT INTO occurrences (occurrence_id, schedule_id, kind, source_key, scheduled_for_ms, state, command_id, detail, claimed_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?1, ?7, ?8, ?8)",
                params![id, s.schedule_id, kind, source_key, scheduled_for_ms, state, serde_json::to_string(&detail)?, now],
            )?;
            let ty = match state {
                "missed" => "SCHEDULE.OCCURRENCE.MISSED",
                "skipped_overlap" => "SCHEDULE.OCCURRENCE.SKIPPED",
                "queued" => "SCHEDULE.OCCURRENCE.QUEUED",
                "expired" => "SCHEDULE.OCCURRENCE.EXPIRED",
                _ => "SCHEDULE.OCCURRENCE.CLAIMED",
            };
            sched_event(tx, ty, s, state, json!({"occurrenceId": id, "kind": kind, "scheduledFor": rfc3339_ms(scheduled_for_ms)}))?;
            Ok(Claim::Claimed(id))
        })
    }

    /// Whether an earlier occurrence of this schedule still has an active workflow.
    fn overlapping(&self, s: &Schedule) -> Result<bool> {
        // A repository check already going for the project (from any trigger) counts too.
        if s.definition_id == crate::repo_hygiene::DEFINITION_ID
            && self.hygiene_active(&s.project_id)?.is_some()
        {
            return Ok(true);
        }
        let schedule_id = &s.schedule_id;
        self.read(|c| {
            let n: i64 = c.query_row(
                "SELECT COUNT(*) FROM occurrences o JOIN workflows w ON w.workflow_id = o.workflow_id
                 WHERE o.schedule_id = ?1 AND w.status IN ('running', 'waiting')",
                [schedule_id],
                |r| r.get(0),
            )?;
            Ok(n > 0)
        })
    }

    /// Dispatches a claimed occurrence: governance (background actor), then a workflow start
    /// keyed by the occurrence id (a retried start replays its receipt).
    fn dispatch(&self, s: &Schedule, occurrence_id: &str, wait: bool) -> Result<Value> {
        self.cfg.faults.hit("schedule.after_claim")?;
        let now = self.now();
        let decision = self.read(|c| crate::policy::decide(c, "automation:schedule.dispatch"))?;
        if decision.decision != Decision::Automated {
            // Until the automation tutorial is finished, scheduled work waits rather than being
            // dropped; the tick starts it once automation is on.
            if !self.read(crate::tutorial::automation_allowed)? {
                self.tx(|tx| {
                    let changed = tx.execute(
                        "UPDATE occurrences SET state = 'queued', updated_at = ?2 WHERE occurrence_id = ?1 AND state <> 'queued'",
                        params![occurrence_id, now],
                    )?;
                    if changed == 0 {
                        return Ok(());
                    }
                    sched_event(tx, "SCHEDULE.OCCURRENCE.QUEUED", s, "queued", json!({"occurrenceId": occurrence_id, "reason": "tutorial"}))
                })?;
                return Ok(
                    json!({"occurrence_id": occurrence_id, "state": "queued", "reason": "tutorial"}),
                );
            }
            self.tx(|tx| {
                tx.execute("UPDATE occurrences SET state = 'denied', updated_at = ?2 WHERE occurrence_id = ?1", params![occurrence_id, now])?;
                sched_event(tx, "SCHEDULE.OCCURRENCE.DENIED", s, "denied", json!({"occurrenceId": occurrence_id}))
            })?;
            return Ok(json!({"occurrence_id": occurrence_id, "state": "denied"}));
        }
        let mut start = json!({
            "definition_id": s.definition_id,
            "project_id": s.project_id,
            "occurrence_id": occurrence_id,
            "command_id": occurrence_id,
            "wait": wait,
        });
        if let Some(input) = s.input.as_object() {
            for (k, v) in input {
                start[k] = v.clone();
            }
        }
        if s.definition_id == crate::repo_hygiene::DEFINITION_ID {
            // A removed project is never scanned again: the occurrence ends quietly.
            let Some(repo) = self.hygiene_folder(&s.project_id)? else {
                self.tx(|tx| {
                    tx.execute(
                        "UPDATE occurrences SET state = 'skipped', updated_at = ?2 WHERE occurrence_id = ?1",
                        params![occurrence_id, now],
                    )?;
                    sched_event(tx, "SCHEDULE.OCCURRENCE.SKIPPED", s, "skipped", json!({"occurrenceId": occurrence_id, "reason": "project-removed"}))
                })?;
                return Ok(json!({"occurrence_id": occurrence_id, "state": "skipped"}));
            };
            start["repo_path"] = json!(repo.to_string_lossy());
        }
        let started = match self.workflow_start(start, &format!("schedule:{}", s.schedule_id)) {
            Ok(v) => v,
            Err(e) => {
                let now = self.now();
                self.tx(|tx| {
                    tx.execute(
                        "UPDATE occurrences SET state = 'failed', detail = ?2, updated_at = ?3 WHERE occurrence_id = ?1",
                        params![occurrence_id, serde_json::to_string(&json!({"error": e.message}))?, now],
                    )?;
                    tx.execute("UPDATE schedules SET last_error = ?2 WHERE schedule_id = ?1", params![s.schedule_id, e.message])?;
                    sched_event(tx, "SCHEDULE.OCCURRENCE.FAILED", s, "failed", json!({"occurrenceId": occurrence_id}))
                })?;
                return Err(e);
            }
        };
        let workflow_id = started["workflow_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let now = self.now();
        self.tx(|tx| {
            tx.execute(
                "UPDATE occurrences SET state = 'dispatched', workflow_id = ?2, updated_at = ?3 WHERE occurrence_id = ?1 AND state IN ('claimed', 'queued')",
                params![occurrence_id, workflow_id, now],
            )?;
            sched_event(tx, "SCHEDULE.OCCURRENCE.DISPATCHED", s, "dispatched", json!({"occurrenceId": occurrence_id, "workflowId": workflow_id}))
        })?;
        let status = started["status"].as_str().unwrap_or("running").to_owned();
        Ok(
            json!({"occurrence_id": occurrence_id, "state": "dispatched", "workflow_id": workflow_id, "workflow_status": status}),
        )
    }

    /// Claims and (unless overlapping) dispatches one occurrence.
    fn fire(
        &self,
        s: &Schedule,
        kind: &str,
        source_key: &str,
        at_ms: i64,
        detail: Value,
        wait: bool,
    ) -> Result<Value> {
        let overlap = self.overlapping(s)?;
        let state = if !overlap {
            "claimed"
        } else if s.overlap == "queue_one" && !self.has_queued(&s.schedule_id)? {
            "queued"
        } else {
            "skipped_overlap"
        };
        match self.claim(s, kind, source_key, at_ms, state, detail)? {
            Claim::Duplicate(id) => Ok(json!({"occurrence_id": id, "state": "duplicate"})),
            Claim::Claimed(id) if state == "claimed" => self.dispatch(s, &id, wait),
            Claim::Claimed(id) => Ok(json!({"occurrence_id": id, "state": state})),
        }
    }

    fn has_queued(&self, schedule_id: &str) -> Result<bool> {
        self.read(|c| {
            let n: i64 = c.query_row(
                "SELECT COUNT(*) FROM occurrences WHERE schedule_id = ?1 AND state = 'queued'",
                [schedule_id],
                |r| r.get(0),
            )?;
            Ok(n >= i64::from(self.cfg.limits.max_queued_occurrences))
        })
    }

    /// `schedule.create`.
    pub fn schedule_create(&self, raw: Value, principal: &str) -> Result<Value> {
        let p: CreateParams = parse(raw)?;
        let normalized = serde_json::to_value(&p)?;
        p.trigger.validate()?;
        if crate::engine::definition(&p.definition_id).is_none() {
            return Err(WorkflowError::coded(
                tamma_core::ErrorCode::InvalidParams,
                "WORKFLOW.DEFINITION.UNKNOWN",
                format!("unknown workflow definition {:?}", p.definition_id),
            ));
        }
        let overlap = p.overlap.clone().unwrap_or_else(|| "skip".into());
        let misfire = p.misfire.clone().unwrap_or_else(|| "run_latest".into());
        if !["skip", "queue_one"].contains(&overlap.as_str())
            || !["skip", "run_latest"].contains(&misfire.as_str())
        {
            return Err(WorkflowError::invalid(
                "overlap ∈ {skip, queue_one}; misfire ∈ {skip, run_latest}",
            ));
        }
        let input = p.input.clone().unwrap_or_else(|| json!({}));
        let Some(obj) = input.as_object() else {
            return Err(WorkflowError::invalid("`input` must be an object"));
        };
        if let Some(bad) = obj.keys().find(|k| !INPUT_KEYS.contains(&k.as_str())) {
            return Err(WorkflowError::invalid(format!(
                "`input.{bad}` is not a workflow start field"
            )));
        }
        let schedule_id = p
            .schedule_id
            .clone()
            .unwrap_or_else(|| format!("sch-{}", new_id()));
        stable_id("schedule_id", &schedule_id)?;
        let project = p.project_id.clone().unwrap_or_else(|| "default".into());
        stable_id("project_id", &project)?;
        let now = self.now();
        let now_ms = self.now_ms();
        self.tx(|tx| {
            if let Some(cid) = &p.command_id {
                if let (_, Some(previous)) = receipt_lookup(tx, "schedule.create", cid, &normalized)? {
                    return Ok(previous);
                }
            }
            let inserted = tx.execute(
                "INSERT INTO schedules (schedule_id, version, project_id, definition_id, trigger, input, enabled, overlap, misfire, cursor_ms, created_at, updated_at)
                 VALUES (?1, 1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10) ON CONFLICT DO NOTHING",
                params![schedule_id, project, p.definition_id, serde_json::to_string(&p.trigger)?, serde_json::to_string(&input)?,
                    i64::from(p.enabled.unwrap_or(true)), overlap, misfire, now_ms, now],
            )?;
            if inserted == 0 {
                return Err(WorkflowError::conflict(format!("schedule {schedule_id} already exists")));
            }
            let s = load_schedule(tx, &schedule_id)?;
            sched_event(tx, "SCHEDULE.DEFINITION.CREATED", &s, if s.enabled { "enabled" } else { "paused" }, json!({"trigger": s.trigger.kind(), "createdBy": principal}))?;
            let response = json!({"schedule": s});
            if let Some(cid) = &p.command_id {
                let (digest, _) = receipt_lookup(tx, "schedule.create", cid, &normalized)?;
                receipt_store(tx, "schedule.create", cid, &digest, &response)?;
            }
            Ok(response)
        })
    }

    /// `schedule.list`.
    pub fn schedule_list(&self, _raw: Value) -> Result<Value> {
        self.read(|c| {
            let mut stmt = c.prepare(&format!("{SELECT_SCHEDULE} ORDER BY created_at, schedule_id LIMIT 200"))?;
            let rows = stmt.query_map([], row_to_schedule)?.collect::<rusqlite::Result<Vec<_>>>()?;
            let mut out = Vec::new();
            for s in rows {
                let mut v = serde_json::to_value(&s)?;
                if let Trigger::Cron { expr, tz } = &s.trigger {
                    if let (Ok(c), Ok(off)) = (Cron::parse(expr), parse_offset(tz)) {
                        v["next_run"] = json!(c.next_after(s.cursor_ms, off).map(rfc3339_ms));
                    }
                }
                let missed: i64 = c.query_row("SELECT COUNT(*) FROM occurrences WHERE schedule_id = ?1 AND state IN ('missed', 'unknown')", [&s.schedule_id], |r| r.get(0))?;
                v["attention"] = json!(missed);
                out.push(v);
            }
            Ok(json!({"schedules": out}))
        })
    }

    fn set_enabled(&self, raw: Value, enabled: bool, principal: &str) -> Result<Value> {
        let p: ScheduleRef = parse(raw)?;
        let scope = if enabled {
            "schedule.resume"
        } else {
            "schedule.pause"
        };
        let normalized =
            json!({"schedule_id": p.schedule_id, "expected_version": p.expected_version});
        let now = self.now();
        let now_ms = self.now_ms();
        self.tx(|tx| {
            if let Some(cid) = &p.command_id {
                if let (_, Some(previous)) = receipt_lookup(tx, scope, cid, &normalized)? {
                    return Ok(previous);
                }
            }
            let s = load_schedule(tx, &p.schedule_id)?;
            if p.expected_version.is_some_and(|v| v != s.version) {
                return Err(WorkflowError::conflict("the schedule changed since it was read").with_data(json!({"code": "SCHEDULE.VERSION.CONFLICT", "version": s.version})));
            }
            if s.enabled != enabled {
                // Resuming does not backfill the paused window: those times were intentionally
                // not run (the pause itself is the visible record).
                tx.execute(
                    "UPDATE schedules SET enabled = ?2, version = version + 1, cursor_ms = CASE WHEN ?2 = 1 THEN ?3 ELSE cursor_ms END, updated_at = ?4 WHERE schedule_id = ?1",
                    params![s.schedule_id, i64::from(enabled), now_ms, now],
                )?;
                let s = load_schedule(tx, &p.schedule_id)?;
                sched_event(tx, if enabled { "SCHEDULE.DEFINITION.RESUMED" } else { "SCHEDULE.DEFINITION.PAUSED" }, &s, if enabled { "enabled" } else { "paused" }, json!({"by": principal}))?;
            }
            let response = json!({"schedule": load_schedule(tx, &p.schedule_id)?});
            if let Some(cid) = &p.command_id {
                let (digest, _) = receipt_lookup(tx, scope, cid, &normalized)?;
                receipt_store(tx, scope, cid, &digest, &response)?;
            }
            Ok(response)
        })
    }

    /// `schedule.pause`.
    pub fn schedule_pause(&self, raw: Value, principal: &str) -> Result<Value> {
        self.set_enabled(raw, false, principal)
    }

    /// `schedule.resume`.
    pub fn schedule_resume(&self, raw: Value, principal: &str) -> Result<Value> {
        self.set_enabled(raw, true, principal)
    }

    /// `schedule.run_now`: a manual occurrence keyed by `command_id` (a retried request is the
    /// same occurrence). Works while paused — pausing stops triggers, not explicit requests.
    pub fn schedule_run_now(&self, raw: Value, _principal: &str) -> Result<Value> {
        let p: ScheduleRef = parse(raw)?;
        let s = self.read(|c| load_schedule(c, &p.schedule_id))?;
        let key = p.command_id.clone().unwrap_or_else(new_id);
        stable_id("command_id", &key)?;
        self.fire(
            &s,
            "manual",
            &key,
            self.now_ms(),
            json!({"manual": true}),
            p.wait.unwrap_or(false),
        )
    }

    /// `schedule.history`.
    pub fn schedule_history(&self, raw: Value) -> Result<Value> {
        let p: ScheduleRef = parse(raw)?;
        let limit = i64::try_from(p.limit.unwrap_or(50).clamp(1, 500)).unwrap_or(50);
        self.read(|c| {
            load_schedule(c, &p.schedule_id)?;
            let mut stmt = c.prepare(
                "SELECT occurrence_id, kind, source_key, scheduled_for_ms, state, workflow_id, detail, claimed_at, updated_at
                 FROM occurrences WHERE schedule_id = ?1 ORDER BY scheduled_for_ms DESC, claimed_at DESC LIMIT ?2",
            )?;
            let rows = stmt
                .query_map(params![p.schedule_id, limit], |r| {
                    let detail: Option<String> = r.get(6)?;
                    Ok(json!({
                        "occurrence_id": r.get::<_, String>(0)?,
                        "kind": r.get::<_, String>(1)?,
                        "source_key": r.get::<_, String>(2)?,
                        "scheduled_for": rfc3339_ms(r.get::<_, i64>(3)?),
                        "state": r.get::<_, String>(4)?,
                        "workflow_id": r.get::<_, Option<String>>(5)?,
                        "detail": detail.and_then(|d| serde_json::from_str::<Value>(&d).ok()),
                        "claimed_at": r.get::<_, String>(7)?,
                        "updated_at": r.get::<_, String>(8)?,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(json!({"occurrences": rows}))
        })
    }

    /// `schedule.trigger`: ingests a file / Git / webhook event for a schedule of that kind.
    pub fn schedule_trigger(&self, raw: Value) -> Result<Value> {
        let p: TriggerParams = parse(raw)?;
        if p.source_key.is_empty()
            || p.source_key.len() > 256
            || p.source_key.chars().any(char::is_control)
        {
            return Err(WorkflowError::invalid(
                "`source_key` must be 1–256 printable characters",
            ));
        }
        let s = self.read(|c| load_schedule(c, &p.schedule_id))?;
        if !s.enabled {
            return Ok(json!({"state": "paused"}));
        }
        let now_ms = self.now_ms();
        let at = p.occurred_at_ms.unwrap_or(now_ms);
        match &s.trigger {
            Trigger::Cron { .. } => {
                return Err(WorkflowError::invalid(
                    "cron schedules are fired by the ticker; use schedule.run_now",
                ))
            }
            Trigger::Webhook { ttl_ms } if now_ms - at > *ttl_ms => {
                return match self.claim(
                    &s,
                    "webhook",
                    &p.source_key,
                    at,
                    "expired",
                    json!({"age_ms": now_ms - at}),
                )? {
                    Claim::Duplicate(id) => Ok(json!({"occurrence_id": id, "state": "duplicate"})),
                    Claim::Claimed(id) => Ok(json!({"occurrence_id": id, "state": "expired"})),
                };
            }
            _ => {}
        }
        let kind = s.trigger.kind();
        self.fire(
            &s,
            kind,
            &p.source_key,
            at,
            p.detail.unwrap_or(Value::Null),
            p.wait.unwrap_or(false),
        )
    }

    /// Evaluates every enabled cron schedule up to now. Late occurrences (beyond the misfire
    /// grace) are recorded `missed`; with `run_latest` the newest missed time still runs once.
    /// Also dispatches a `queued` occurrence once its overlap clears.
    pub fn schedule_tick(&self) -> Result<Value> {
        let now_ms = self.now_ms();
        let grace = self.cfg.limits.misfire_grace_ms;
        let schedules = self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "{SELECT_SCHEDULE} WHERE enabled = 1 ORDER BY schedule_id"
            ))?;
            let rows = stmt
                .query_map([], row_to_schedule)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })?;
        let mut fired = Vec::new();
        let automation_on = self.read(crate::tutorial::automation_allowed)?;
        for s in schedules {
            // Waiting occurrences stay queued until the tutorial is finished.
            let queued = if automation_on {
                self.read(|c| {
                    Ok(c.query_row("SELECT occurrence_id FROM occurrences WHERE schedule_id = ?1 AND state = 'queued' ORDER BY scheduled_for_ms LIMIT 1", [&s.schedule_id], |r| r.get::<_, String>(0)).optional()?)
                })?
            } else {
                None
            };
            if let Some(queued) = queued {
                if !self.overlapping(&s)? {
                    let now = self.now();
                    self.tx(|tx| {
                        tx.execute("UPDATE occurrences SET state = 'claimed', updated_at = ?2 WHERE occurrence_id = ?1", params![queued, now])?;
                        Ok(())
                    })?;
                    fired.push(self.dispatch(&s, &queued, false)?);
                }
            }
            let Trigger::Cron { expr, tz } = &s.trigger else {
                continue;
            };
            let (Ok(cron), Ok(offset)) = (Cron::parse(expr), parse_offset(tz)) else {
                continue;
            };
            let mut due = Vec::new();
            let mut t = s.cursor_ms;
            while let Some(next) = cron.next_after(t, offset) {
                if next > now_ms || due.len() >= 1_000 {
                    break;
                }
                due.push(next);
                t = next;
            }
            let latest_late = due.iter().rev().find(|d| now_ms - **d > grace).copied();
            for d in &due {
                let key = d.to_string();
                let late = now_ms - d > grace;
                if late
                    && !(s.misfire == "run_latest"
                        && Some(*d) == latest_late
                        && due.last() == Some(d))
                {
                    self.claim(
                        &s,
                        "cron",
                        &key,
                        *d,
                        "missed",
                        json!({"late_ms": now_ms - d}),
                    )?;
                    continue;
                }
                fired.push(self.fire(&s, "cron", &key, *d, json!({"late": late}), false)?);
            }
            let now = self.now();
            self.tx(|tx| {
                tx.execute("UPDATE schedules SET cursor_ms = MAX(cursor_ms, ?2), updated_at = ?3 WHERE schedule_id = ?1", params![s.schedule_id, now_ms, now])?;
                Ok(())
            })?;
        }
        Ok(json!({"fired": fired}))
    }

    /// Restart hook: claims that never reached `dispatched` become `unknown` (at-most-once —
    /// surfaced, never re-run), unless the started workflow proves they were dispatched.
    pub(crate) fn schedule_recover(&self) -> Result<usize> {
        let now = self.now();
        self.tx(|tx| {
            let rows: Vec<(String, String)> = {
                let mut stmt = tx.prepare("SELECT occurrence_id, schedule_id FROM occurrences WHERE state = 'claimed'")?;
                let r = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
                r
            };
            let mut unknown = 0;
            for (occ, sid) in rows {
                let s = load_schedule(tx, &sid)?;
                let wf: Option<String> = tx
                    .query_row("SELECT workflow_id FROM workflows WHERE occurrence_id = ?1", [&occ], |r| r.get(0))
                    .optional()?;
                if let Some(wf) = wf {
                    tx.execute("UPDATE occurrences SET state = 'dispatched', workflow_id = ?2, updated_at = ?3 WHERE occurrence_id = ?1", params![occ, wf, now])?;
                    sched_event(tx, "SCHEDULE.OCCURRENCE.DISPATCHED", &s, "dispatched", json!({"occurrenceId": occ, "workflowId": wf, "recovered": true}))?;
                } else {
                    tx.execute("UPDATE occurrences SET state = 'unknown', updated_at = ?2 WHERE occurrence_id = ?1", params![occ, now])?;
                    sched_event(tx, "SCHEDULE.OCCURRENCE.UNKNOWN", &s, "unknown", json!({"occurrenceId": occ}))?;
                    unknown += 1;
                }
            }
            Ok(unknown)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: i64 = 60_000;

    #[test]
    fn the_shortest_gap_between_runs_is_exact() {
        // 2026-11-27 (a Friday), 00:00 UTC.
        let from = 1_795_737_600_000;
        let gap = |expr: &str| {
            Cron::parse(expr)
                .unwrap()
                .min_gap_minutes(from, UtcOffset::UTC)
        };
        assert_eq!(gap("* * * * *"), Some(1));
        assert_eq!(gap("*/15 9-17 * * 1-5"), Some(15));
        // One run a day, every day: a day apart.
        assert_eq!(gap("30 6 * * *"), Some(24 * 60));
        // 23:59 then 00:00 the next day.
        assert_eq!(gap("0,59 0,23 * * *"), Some(1));
        // Only across a month boundary (the 31st, then the 1st).
        assert_eq!(gap("0,59 0,23 31,1 * *"), Some(1));
        // Weekends only: Saturday 23:59 then Sunday 00:00.
        assert_eq!(gap("0,59 0,23 * * 0,6"), Some(1));
        // Never on consecutive days, once a day: no gap under a day.
        assert_eq!(gap("0 12 * * 1,3,5"), None);
        // January 1st or any Monday (either matches): Sunday Jan 1st then Monday Jan 2nd lines
        // up only in 2034, beyond a few years' scan.
        assert_eq!(gap("0,58 0,23 1 1 1"), Some(2));
    }

    #[test]
    fn cron_fields_and_next_fire() {
        let c = Cron::parse("*/15 9-17 * * 1-5").expect("cron");
        // 2026-11-27 is a Friday. 09:07 UTC → 09:15.
        let base = OffsetDateTime::parse(
            "2026-11-27T09:07:00Z",
            &time::format_description::well_known::Rfc3339,
        )
        .expect("ts");
        let ms = base.unix_timestamp() * 1000;
        assert_eq!(c.next_after(ms, UtcOffset::UTC), Some(ms + 8 * MIN));
        // Friday 17:45 → Monday 09:00.
        let fri = ms + (8 * 60 + 38) * MIN;
        let mon = c.next_after(fri, UtcOffset::UTC).expect("next");
        assert_eq!(rfc3339_ms(mon), "2026-11-30T09:00:00.000Z");
        assert!(Cron::parse("61 * * * *").is_err());
        assert!(Cron::parse("* * *").is_err());
        assert!(Cron::parse("*/0 * * * *").is_err());
        assert_eq!(
            Cron::parse("0 0 * * 7").expect("sun"),
            Cron::parse("0 0 * * 0").expect("sun")
        );
    }

    #[test]
    fn fixed_offsets_only() {
        let off = parse_offset("+02:00").expect("offset");
        let c = Cron::parse("0 9 * * *").expect("cron");
        let ms = c.next_after(0, off).expect("next");
        assert_eq!(rfc3339_ms(ms), "1970-01-01T07:00:00.000Z");
        assert!(parse_offset("Europe/Berlin").is_err());
        assert_eq!(parse_offset("utc").expect("utc"), UtcOffset::UTC);
    }
}
