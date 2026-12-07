//! Structured decisions: canonical wording digests, immutable revision history, multi-decider
//! agreement with compare-and-swap answers, and the authorized Inbox projection.
//!
//! Publish transitions (applied atomically inside the version commit):
//!
//! | Prior state | Same wording | Changed wording | Key missing |
//! |---|---|---|---|
//! | (new key) | — | revision 1, `open` | — |
//! | `open` | retained | new revision, `open` | `withdrawn` |
//! | `answered` | retained | new revision, `stale` (settled answer kept visible) | `withdrawn` |
//! | `stale` | retained | new revision, `stale` | `withdrawn` |
//! | `withdrawn` (returning key) | new revision restored to `answered` only if this wording was previously resolved (provenance `restoredFrom`); otherwise `open` | | stays withdrawn |

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::authz::{
    authorize_project, load_project, project_level, readable_projects, Ctx, Need, Project, Role,
};
use crate::crypto::sha256_hex;
use crate::error::{LawhError, Result};
use crate::events::ev;
use crate::ids::new_id;
use crate::service::Lawh;

/// One option in a decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OptionSpec {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<String>,
}

/// One manifest decision. The **first** option is presented as recommended; nothing is
/// preselected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionSpec {
    pub key: String,
    pub question: String,
    #[serde(default)]
    pub context: String,
    pub options: Vec<OptionSpec>,
    /// Per-decision agreement threshold (defaults to the project setting).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold: Option<i64>,
}

impl DecisionSpec {
    /// Canonical wording (question, context, ordered options) — threshold excluded.
    pub fn wording(&self) -> Value {
        json!({
            "question": self.question,
            "context": self.context,
            "options": self.options.iter().map(|o| json!({"id": o.id, "label": o.label, "detail": o.detail, "cost": o.cost.clone().unwrap_or_default()})).collect::<Vec<_>>(),
        })
    }

    pub fn digest(&self) -> String {
        format!(
            "sha256:{}",
            sha256_hex(self.wording().to_string().as_bytes())
        )
    }
}

/// Validates manifest decisions.
pub fn validate_specs(specs: &[DecisionSpec]) -> Result<()> {
    if specs.len() > 50 {
        return Err(LawhError::invalid("at most 50 decisions per page"));
    }
    let mut keys = BTreeSet::new();
    for d in specs {
        crate::ids::check_id("decision key", &d.key)?;
        if !keys.insert(d.key.as_str()) {
            return Err(LawhError::invalid("duplicate decision key"));
        }
        if d.question.trim().is_empty()
            || d.question.chars().count() > 500
            || d.context.chars().count() > 4000
        {
            return Err(LawhError::invalid(
                "decision question must be 1..=500 chars, context <= 4000",
            ));
        }
        if d.options.is_empty() || d.options.len() > 12 {
            return Err(LawhError::invalid("a decision has 1..=12 options"));
        }
        let mut ids = BTreeSet::new();
        for o in &d.options {
            crate::ids::check_id("option id", &o.id)?;
            if !ids.insert(o.id.as_str())
                || o.label.trim().is_empty()
                || o.label.chars().count() > 200
                || o.detail.chars().count() > 2000
            {
                return Err(LawhError::invalid(
                    "option ids must be unique with 1..=200 char labels",
                ));
            }
        }
        if let Some(t) = d.threshold {
            if !(1..=5).contains(&t) {
                return Err(LawhError::invalid("threshold must be 1..=5"));
            }
        }
    }
    Ok(())
}

struct DecisionRow {
    decision_id: String,
    project_id: String,
    page_id: String,
    key: String,
    current_revision: i64,
    status: String,
    threshold: Option<i64>,
    answer_seq: i64,
    effective_option: Option<String>,
    effective_revision: Option<i64>,
    restored_from: Option<i64>,
}

const DECISION_COLS: &str = "decision_id, project_id, page_id, key, current_revision, status, threshold, answer_seq, effective_option, effective_revision, restored_from";

fn decision_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<DecisionRow> {
    Ok(DecisionRow {
        decision_id: r.get(0)?,
        project_id: r.get(1)?,
        page_id: r.get(2)?,
        key: r.get(3)?,
        current_revision: r.get(4)?,
        status: r.get(5)?,
        threshold: r.get(6)?,
        answer_seq: r.get(7)?,
        effective_option: r.get(8)?,
        effective_revision: r.get(9)?,
        restored_from: r.get(10)?,
    })
}

fn load_decision(
    conn: &Connection,
    tenant_id: &str,
    decision_id: &str,
) -> Result<Option<DecisionRow>> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT {DECISION_COLS} FROM decisions WHERE tenant_id = ?1 AND decision_id = ?2"
            ),
            params![tenant_id, decision_id],
            decision_row,
        )
        .optional()?)
}

#[allow(clippy::too_many_arguments)]
fn insert_revision(
    conn: &Connection,
    tenant_id: &str,
    decision_id: &str,
    revision: i64,
    spec: &DecisionSpec,
    page_version: i64,
    resolved: Option<&str>,
    now: i64,
) -> Result<()> {
    conn.execute(
        "INSERT INTO decision_revisions (tenant_id, decision_id, revision, digest, wording, page_version, resolved_option, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![tenant_id, decision_id, revision, spec.digest(), spec.wording().to_string(), page_version, resolved, now],
    )?;
    Ok(())
}

/// Applies manifest decisions for a newly committed page version.
pub(crate) fn apply_manifest_decisions(
    conn: &Connection,
    ctx: &Ctx,
    project: &Project,
    page_id: &str,
    version: i64,
    specs: &[DecisionSpec],
    now: i64,
) -> Result<Vec<Value>> {
    let existing: Vec<DecisionRow> = {
        let mut stmt = conn.prepare(&format!(
            "SELECT {DECISION_COLS} FROM decisions WHERE tenant_id = ?1 AND page_id = ?2"
        ))?;
        let rows = stmt.query_map(params![ctx.tid(), page_id], decision_row)?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let by_key: BTreeMap<&str, &DecisionRow> =
        existing.iter().map(|d| (d.key.as_str(), d)).collect();
    let mut summary = Vec::new();
    let emit = |conn: &Connection,
                decision_id: &str,
                revision: i64,
                status: &str,
                transition: &str|
     -> Result<()> {
        ev("READING_ROOM.DECISION.REVISED", ctx.tid(), json!({"decisionId": decision_id, "pageId": page_id, "revision": revision, "status": status, "transition": transition}))
            .project(&project.project_id)
            .tag("pageId", page_id)
            .tag("decisionId", decision_id)
            .by(ctx.actor.kind())
            .emit(conn, now)?;
        Ok(())
    };
    for spec in specs {
        let digest = spec.digest();
        match by_key.get(spec.key.as_str()) {
            None => {
                let id = new_id("dc", now);
                conn.execute(
                    "INSERT INTO decisions (tenant_id, decision_id, project_id, page_id, key, current_revision, status, threshold, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, 1, 'open', ?6, ?7)",
                    params![ctx.tid(), id, project.project_id, page_id, spec.key, spec.threshold, now],
                )?;
                insert_revision(conn, ctx.tid(), &id, 1, spec, version, None, now)?;
                emit(conn, &id, 1, "open", "created")?;
                summary.push(
                    json!({"key": spec.key, "decisionId": id, "revision": 1, "status": "open"}),
                );
            }
            Some(d) => {
                let cur_digest: String = conn.query_row(
                    "SELECT digest FROM decision_revisions WHERE tenant_id = ?1 AND decision_id = ?2 AND revision = ?3",
                    params![ctx.tid(), d.decision_id, d.current_revision],
                    |r| r.get(0),
                )?;
                conn.execute(
                    "UPDATE decisions SET threshold = ?3 WHERE tenant_id = ?1 AND decision_id = ?2",
                    params![ctx.tid(), d.decision_id, spec.threshold],
                )?;
                if d.status != "withdrawn" && cur_digest == digest {
                    summary.push(json!({"key": spec.key, "decisionId": d.decision_id, "revision": d.current_revision, "status": d.status}));
                    continue;
                }
                let next = d.current_revision + 1;
                let (status, transition, resolved, restored): (
                    &str,
                    &str,
                    Option<String>,
                    Option<i64>,
                ) = if d.status == "withdrawn" {
                    let prior: Option<(i64, String)> = conn
                        .query_row(
                            "SELECT revision, resolved_option FROM decision_revisions WHERE tenant_id = ?1 AND decision_id = ?2 AND digest = ?3 AND resolved_option IS NOT NULL
                             ORDER BY revision DESC LIMIT 1",
                            params![ctx.tid(), d.decision_id, digest],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()?;
                    match prior {
                        Some((rev, opt)) => ("answered", "restored", Some(opt), Some(rev)),
                        None => ("open", "returned", None, None),
                    }
                } else if d.status == "answered" || d.status == "stale" {
                    ("stale", "reworded", None, None)
                } else {
                    ("open", "reworded", None, None)
                };
                insert_revision(
                    conn,
                    ctx.tid(),
                    &d.decision_id,
                    next,
                    spec,
                    version,
                    resolved.as_deref(),
                    now,
                )?;
                if status == "answered" {
                    conn.execute(
                        "UPDATE decisions SET current_revision = ?3, status = 'answered', effective_option = ?4, effective_revision = ?3, restored_from = ?5, updated_at = ?6
                         WHERE tenant_id = ?1 AND decision_id = ?2",
                        params![ctx.tid(), d.decision_id, next, resolved, restored, now],
                    )?;
                } else {
                    conn.execute(
                        "UPDATE decisions SET current_revision = ?3, status = ?4, restored_from = NULL, updated_at = ?5 WHERE tenant_id = ?1 AND decision_id = ?2",
                        params![ctx.tid(), d.decision_id, next, status, now],
                    )?;
                }
                // Any gate bound to an older revision can no longer be settled.
                conn.execute(
                    "UPDATE gate_bindings SET state = 'superseded' WHERE tenant_id = ?1 AND decision_id = ?2 AND revision < ?3 AND state = 'waiting'",
                    params![ctx.tid(), d.decision_id, next],
                )?;
                emit(conn, &d.decision_id, next, status, transition)?;
                let mut s = json!({"key": spec.key, "decisionId": d.decision_id, "revision": next, "status": status});
                if let Some(r) = restored {
                    s["restoredFrom"] = json!(r);
                }
                summary.push(s);
            }
        }
    }
    let wanted: BTreeSet<&str> = specs.iter().map(|s| s.key.as_str()).collect();
    for d in &existing {
        if !wanted.contains(d.key.as_str()) && d.status != "withdrawn" {
            conn.execute("UPDATE decisions SET status = 'withdrawn', updated_at = ?3 WHERE tenant_id = ?1 AND decision_id = ?2", params![ctx.tid(), d.decision_id, now])?;
            conn.execute(
                "UPDATE gate_bindings SET state = 'superseded' WHERE tenant_id = ?1 AND decision_id = ?2 AND state = 'waiting'",
                params![ctx.tid(), d.decision_id],
            )?;
            emit(
                conn,
                &d.decision_id,
                d.current_revision,
                "withdrawn",
                "withdrawn",
            )?;
            summary.push(json!({"key": d.key, "decisionId": d.decision_id, "revision": d.current_revision, "status": "withdrawn"}));
        }
    }
    Ok(summary)
}

/// `in_review` while any live decision is unsettled; `decided` once all settle.
pub(crate) fn refresh_page_status(
    conn: &Connection,
    tenant_id: &str,
    page_id: &str,
) -> Result<String> {
    let (live, settled): (i64, i64) = conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(status = 'answered' AND effective_revision = current_revision), 0)
         FROM decisions WHERE tenant_id = ?1 AND page_id = ?2 AND status != 'withdrawn'",
        params![tenant_id, page_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let status = if live == 0 {
        "draft"
    } else if settled == live {
        "decided"
    } else {
        "in_review"
    };
    conn.execute(
        "UPDATE pages SET status = ?3 WHERE tenant_id = ?1 AND page_id = ?2",
        params![tenant_id, page_id, status],
    )?;
    Ok(status.to_owned())
}

/// Accounts currently eligible to decide on a project.
pub(crate) fn eligible_deciders(
    conn: &Connection,
    tenant_id: &str,
    project: &Project,
) -> Result<Vec<String>> {
    let accounts: Vec<String> = {
        let mut stmt = conn.prepare(
            "SELECT account_id FROM memberships WHERE tenant_id = ?1 ORDER BY account_id",
        )?;
        let rows = stmt.query_map([tenant_id], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut out = Vec::new();
    for a in accounts {
        if project_level(conn, tenant_id, &a, project)?.is_some_and(|l| l >= Role::Decider) {
            out.push(a);
        }
    }
    Ok(out)
}

/// Newest answer per eligible decider for one revision: `(account, option, answer_id)`.
fn newest_votes(
    conn: &Connection,
    tenant_id: &str,
    decision_id: &str,
    revision: i64,
    eligible: &[String],
) -> Result<Vec<(String, Option<String>, String)>> {
    let mut stmt = conn.prepare(
        "SELECT account_id, option_id, answer_id FROM decision_answers a WHERE tenant_id = ?1 AND decision_id = ?2 AND revision = ?3
         AND seq = (SELECT MAX(seq) FROM decision_answers b WHERE b.tenant_id = a.tenant_id AND b.decision_id = a.decision_id AND b.revision = a.revision AND b.account_id = a.account_id)
         ORDER BY account_id",
    )?;
    let rows = stmt.query_map(params![tenant_id, decision_id, revision], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let row = row?;
        if eligible.contains(&row.0) {
            out.push(row);
        }
    }
    Ok(out)
}

fn tally(votes: &[(String, Option<String>, String)]) -> BTreeMap<String, i64> {
    let mut counts = BTreeMap::new();
    for (_, opt, _) in votes {
        if let Some(o) = opt {
            *counts.entry(o.clone()).or_insert(0) += 1;
        }
    }
    counts
}

/// `lawh.decision_answer` parameters.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AnswerParams {
    pub decision_id: String,
    pub revision: i64,
    #[serde(default)]
    pub option_id: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
    /// The last answer sequence the caller observed (compare-and-swap).
    pub expected_seq: i64,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

impl Lawh {
    fn decision_view(
        &self,
        conn: &Connection,
        ctx: &Ctx,
        d: &DecisionRow,
        project: &Project,
    ) -> Result<Value> {
        let (wording, digest): (String, String) = conn.query_row(
            "SELECT wording, digest FROM decision_revisions WHERE tenant_id = ?1 AND decision_id = ?2 AND revision = ?3",
            params![ctx.tid(), d.decision_id, d.current_revision],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let mut wording: Value = serde_json::from_str(&wording)?;
        if let Some(opts) = wording.get_mut("options").and_then(Value::as_array_mut) {
            for (i, o) in opts.iter_mut().enumerate() {
                o["recommended"] = json!(i == 0);
            }
        }
        let eligible = eligible_deciders(conn, ctx.tid(), project)?;
        let votes = newest_votes(
            conn,
            ctx.tid(),
            &d.decision_id,
            d.current_revision,
            &eligible,
        )?;
        let threshold = d.threshold.unwrap_or(project.agreement_threshold);
        let mut v = json!({
            "decisionId": d.decision_id, "pageId": d.page_id, "projectId": d.project_id, "key": d.key,
            "status": d.status, "revision": d.current_revision, "digest": digest, "wording": wording,
            "threshold": threshold, "answerSeq": d.answer_seq, "votes": tally(&votes),
            "eligibleDeciders": eligible.len(), "insufficientEligible": i64::try_from(eligible.len()).unwrap_or(0) < threshold,
        });
        if let Some(o) = &d.effective_option {
            v["effectiveOption"] = json!(o);
            v["effectiveRevision"] = json!(d.effective_revision);
        }
        if let Some(r) = d.restored_from {
            v["restoredFrom"] = json!(r);
        }
        if let crate::authz::Actor::Human(me) = &ctx.actor {
            if let Some((_, opt, _)) = votes.iter().find(|(a, _, _)| a == me) {
                v["myVote"] = json!(opt.clone().unwrap_or_default());
            }
        }
        Ok(v)
    }

    /// `lawh.decisions`: decisions on one page, or across authorized projects.
    pub fn decisions(&self, ctx: &Ctx, p: Value) -> Result<Value> {
        let status = p.get("status").and_then(Value::as_str).map(str::to_owned);
        self.read(|c| {
            let mut out = Vec::new();
            if p.get("page").is_some() {
                let (project, page) = self.resolve_page(c, ctx, &p, Need::Read)?;
                let mut stmt = c.prepare(&format!("SELECT {DECISION_COLS} FROM decisions WHERE tenant_id = ?1 AND page_id = ?2 ORDER BY key"))?;
                let rows: Vec<DecisionRow> = stmt.query_map(params![ctx.tid(), page.page_id], decision_row)?.collect::<rusqlite::Result<_>>()?;
                for d in rows.iter().filter(|d| status.as_deref().is_none_or(|s| s == d.status)) {
                    out.push(self.decision_view(c, ctx, d, &project)?);
                }
            } else {
                for project in readable_projects(c, ctx)? {
                    let mut stmt = c.prepare(&format!("SELECT {DECISION_COLS} FROM decisions WHERE tenant_id = ?1 AND project_id = ?2 ORDER BY page_id, key LIMIT 500"))?;
                    let rows: Vec<DecisionRow> = stmt.query_map(params![ctx.tid(), project.project_id], decision_row)?.collect::<rusqlite::Result<_>>()?;
                    for d in rows.iter().filter(|d| status.as_deref().is_none_or(|s| s == d.status)) {
                        out.push(self.decision_view(c, ctx, d, &project)?);
                    }
                }
            }
            Ok(json!({"decisions": out}))
        })
    }

    /// `lawh.inbox`: open/stale decisions in projects where the caller may decide, split into
    /// actionable (no vote on the current revision) and waiting-for-others.
    pub fn inbox(&self, ctx: &Ctx) -> Result<Value> {
        let me = ctx.actor.human()?.to_owned();
        self.read(|c| {
            let mut items = Vec::new();
            for project in readable_projects(c, ctx)? {
                if project_level(c, ctx.tid(), &me, &project)?.is_none_or(|l| l < Role::Decider) {
                    continue;
                }
                let mut stmt = c.prepare(&format!(
                    "SELECT {DECISION_COLS} FROM decisions WHERE tenant_id = ?1 AND project_id = ?2 AND status IN ('open', 'stale') ORDER BY updated_at, decision_id"
                ))?;
                let rows: Vec<DecisionRow> = stmt.query_map(params![ctx.tid(), project.project_id], decision_row)?.collect::<rusqlite::Result<_>>()?;
                for d in &rows {
                    let mut v = self.decision_view(c, ctx, d, &project)?;
                    let voted = v.get("myVote").is_some();
                    v["inboxState"] = json!(if voted { "waiting_for_others" } else { "actionable" });
                    items.push(v);
                }
            }
            let actionable = items.iter().filter(|i| i["inboxState"] == "actionable").count();
            Ok(json!({"items": items, "actionable": actionable, "waiting": items.len() - actionable}))
        })
    }

    /// `lawh.decision_answer`: append one human answer (CAS on revision + last sequence).
    pub fn answer(&self, ctx: &Ctx, p: AnswerParams) -> Result<Value> {
        let me = ctx.actor.human()?.to_owned();
        let notes = p.notes.clone().unwrap_or_default();
        if notes.chars().count() > 4000 {
            return Err(LawhError::invalid("notes are limited to 4000 characters"));
        }
        let request = serde_json::to_value(&p)?;
        let now = self.now();
        self.tx(|tx| {
            let (digest, replay) = Self::receipt_lookup(tx, ctx, "decision.answer", p.idempotency_key.as_deref(), &request)?;
            if let Some(prev) = replay {
                return Ok(prev);
            }
            let d = load_decision(tx, ctx.tid(), &p.decision_id)?.ok_or_else(LawhError::not_found)?;
            let project = load_project(tx, ctx.tid(), &d.project_id)?.ok_or_else(LawhError::not_found)?;
            authorize_project(tx, ctx, &project, Need::Decide)?;
            let current = |tx: &Connection| -> Result<Value> { self.decision_view(tx, ctx, &d, &project) };
            if d.status == "withdrawn" {
                return Err(LawhError::conflict("LAWH.DECISION.WITHDRAWN", "decision was withdrawn").with_data(current(tx)?));
            }
            if p.revision != d.current_revision {
                return Err(LawhError::conflict("LAWH.DECISION.REVISION_CONFLICT", "decision moved to a newer revision").with_data(current(tx)?));
            }
            if p.expected_seq != d.answer_seq {
                return Err(LawhError::conflict("LAWH.DECISION.SEQ_CONFLICT", "another answer was recorded first").with_data(current(tx)?));
            }
            let threshold = d.threshold.unwrap_or(project.agreement_threshold);
            let wording: Value = serde_json::from_str(&tx.query_row(
                "SELECT wording FROM decision_revisions WHERE tenant_id = ?1 AND decision_id = ?2 AND revision = ?3",
                params![ctx.tid(), d.decision_id, d.current_revision],
                |r| r.get::<_, String>(0),
            )?)?;
            match &p.option_id {
                None if threshold > 1 => return Err(LawhError::invalid("an option is required when agreement needs more than one decider")),
                None if notes.trim().is_empty() => return Err(LawhError::invalid("a notes-only answer needs nonempty notes")),
                Some(o) if !wording["options"].as_array().is_some_and(|a| a.iter().any(|x| x["id"] == json!(o))) => {
                    return Err(LawhError::invalid("unknown option for this revision"));
                }
                _ => {}
            }
            let seq = d.answer_seq + 1;
            let answer_id = new_id("an", now);
            tx.execute(
                "INSERT INTO decision_answers (tenant_id, answer_id, decision_id, revision, seq, account_id, option_id, notes, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![ctx.tid(), answer_id, d.decision_id, d.current_revision, seq, me, p.option_id, notes, now],
            )?;
            let changed = tx.execute(
                "UPDATE decisions SET answer_seq = ?3, updated_at = ?4 WHERE tenant_id = ?1 AND decision_id = ?2 AND answer_seq = ?5",
                params![ctx.tid(), d.decision_id, seq, now, d.answer_seq],
            )?;
            if changed != 1 {
                return Err(LawhError::conflict("LAWH.DECISION.SEQ_CONFLICT", "another answer was recorded first"));
            }
            crate::hosted::enqueue_answer(tx, ctx.tid(), &d.page_id, &d.decision_id, &answer_id, p.idempotency_key.as_deref(), now)?;
            let eligible = eligible_deciders(tx, ctx.tid(), &project)?;
            let votes = newest_votes(tx, ctx.tid(), &d.decision_id, d.current_revision, &eligible)?;
            let counts = tally(&votes);
            let settled_here = d.effective_revision == Some(d.current_revision) && d.status == "answered";
            let mut settled = None;
            if let Some(o) = &p.option_id {
                let reaches = counts.get(o).copied().unwrap_or(0) >= threshold;
                let differs = !settled_here || d.effective_option.as_deref() != Some(o.as_str());
                if reaches && differs {
                    settled = Some(o.clone());
                }
            }
            ev("READING_ROOM.ANSWER.RECORDED", ctx.tid(), json!({
                "decisionId": d.decision_id, "revision": d.current_revision, "seq": seq, "answerId": answer_id,
                "optionId": p.option_id.clone().unwrap_or_default(), "votes": counts, "threshold": threshold,
            }))
            .project(&project.project_id)
            .tag("pageId", &d.page_id)
            .tag("decisionId", &d.decision_id)
            .emit(tx, now)?;
            if let Some(opt) = &settled {
                tx.execute(
                    "UPDATE decisions SET status = 'answered', effective_option = ?3, effective_revision = ?4, restored_from = NULL WHERE tenant_id = ?1 AND decision_id = ?2",
                    params![ctx.tid(), d.decision_id, opt, d.current_revision],
                )?;
                tx.execute(
                    "UPDATE decision_revisions SET resolved_option = ?4 WHERE tenant_id = ?1 AND decision_id = ?2 AND revision = ?3",
                    params![ctx.tid(), d.decision_id, d.current_revision, opt],
                )?;
                let page_status = refresh_page_status(tx, ctx.tid(), &d.page_id)?;
                ev("READING_ROOM.DECISION.SETTLED", ctx.tid(), json!({
                    "decisionId": d.decision_id, "pageId": d.page_id, "revision": d.current_revision,
                    "optionId": opt, "agreeing": counts.get(opt).copied().unwrap_or(0), "pageStatus": page_status,
                }))
                .project(&project.project_id)
                .tag("pageId", &d.page_id)
                .tag("decisionId", &d.decision_id)
                .emit(tx, now)?;
                let deciders: Vec<(String, String)> = votes
                    .iter()
                    .filter(|(_, o, _)| o.as_deref() == Some(opt.as_str()))
                    .map(|(a, _, id)| (a.clone(), id.clone()))
                    .collect();
                crate::gates::on_settled(tx, ctx.tid(), &d.decision_id, d.current_revision, &d.page_id, opt, &deciders, now)?;
            }
            let fresh = load_decision(tx, ctx.tid(), &d.decision_id)?.ok_or_else(LawhError::not_found)?;
            let mut response = self.decision_view(tx, ctx, &fresh, &project)?;
            response["answerId"] = json!(answer_id);
            response["settled"] = json!(settled.is_some());
            Self::receipt_store(tx, ctx, "decision.answer", p.idempotency_key.as_deref(), &digest, &response, now)?;
            Ok(response)
        })
    }

    /// One decision by id (authorized).
    pub fn decision(&self, ctx: &Ctx, decision_id: &str) -> Result<Value> {
        self.read(|c| {
            let d = load_decision(c, ctx.tid(), decision_id)?.ok_or_else(LawhError::not_found)?;
            let project =
                load_project(c, ctx.tid(), &d.project_id)?.ok_or_else(LawhError::not_found)?;
            authorize_project(c, ctx, &project, Need::Read)?;
            self.decision_view(c, ctx, &d, &project)
        })
    }

    /// Decision id for a page key.
    pub(crate) fn decision_id_for(
        conn: &Connection,
        tenant_id: &str,
        page_id: &str,
        key: &str,
    ) -> Result<String> {
        conn.query_row(
            "SELECT decision_id FROM decisions WHERE tenant_id = ?1 AND page_id = ?2 AND key = ?3",
            params![tenant_id, page_id, key],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(LawhError::not_found)
    }
}
