//! D4/ADL workflow gate bindings and the single-consume resume outbox.
//!
//! A binding pins `(workspace, project, decision_id, revision, document_digest,
//! workflow_generation, bookmark)` and is only accepted for a page version produced by the
//! typed document publisher — an arbitrary HTML publication cannot create or settle a gate.
//! When the decision settles (verified human answers on the bound revision, current document
//! digest), the settling transaction inserts exactly one `gate_outbox` row. The host drains it
//! through a [`GateResumer`]; before resuming, the binding, digest and every agreeing
//! decider's current authority are rechecked, and the row is consumed with a conditional
//! update, so a replayed or reordered drain resumes the workflow at most once.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::authz::{load_project, project_level, Ctx, Need, Role};
use crate::error::{LawhError, Result};
use crate::events::ev;
use crate::ids::new_id;
use crate::service::Lawh;

/// Workflow responses a decision option may map to.
pub const GATE_RESPONSES: &[&str] = &["accept", "reject", "request_revision"];

/// `lawh.gate_bind` parameters.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GateBind {
    #[serde(default)]
    pub project: Option<String>,
    pub page: String,
    pub decision_key: String,
    pub workflow_id: String,
    pub workflow_generation: i64,
    pub bookmark_id: String,
    pub task_id: String,
    pub task_revision: i64,
    #[serde(default = "default_schema")]
    pub response_schema: String,
    /// option id → workflow response.
    pub response_map: std::collections::BTreeMap<String, String>,
}

fn default_schema() -> String {
    "acceptance-decision/v1".into()
}

/// One pending resume handed to the host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GateResume {
    pub tenant_id: String,
    pub resume_id: String,
    pub binding_id: String,
    pub project_id: String,
    pub page_id: String,
    pub decision_id: String,
    pub revision: i64,
    pub document_digest: String,
    pub workflow_id: String,
    pub workflow_generation: i64,
    pub bookmark_id: String,
    pub task_id: String,
    pub task_revision: i64,
    pub option_id: String,
    pub response: String,
    /// Verified human receipt: agreeing deciders and their answer ids.
    pub receipt: Value,
}

impl GateResume {
    /// Deterministic command id for the downstream workflow call (idempotent redelivery).
    pub fn command_id(&self) -> String {
        format!("lawh-gate-{}", self.resume_id)
    }
}

/// Host port that performs the actual workflow resume.
pub trait GateResumer: Send + Sync {
    fn resume(&self, r: &GateResume) -> std::result::Result<Value, String>;
}

/// Called inside the answer transaction when a decision settles.
#[allow(clippy::too_many_arguments)]
pub(crate) fn on_settled(
    conn: &Connection,
    tenant_id: &str,
    decision_id: &str,
    revision: i64,
    page_id: &str,
    option: &str,
    deciders: &[(String, String)],
    now: i64,
) -> Result<()> {
    let digest: Option<String> = conn
        .query_row(
            "SELECT s.digest FROM pages p JOIN publication_sources s ON s.tenant_id = p.tenant_id AND s.page_id = p.page_id AND s.version = p.current_version
             WHERE p.tenant_id = ?1 AND p.page_id = ?2",
            params![tenant_id, page_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(digest) = digest else {
        return Ok(());
    };
    let bindings: Vec<(String, String)> = {
        let mut stmt = conn.prepare(
            "SELECT binding_id, response_map FROM gate_bindings WHERE tenant_id = ?1 AND decision_id = ?2 AND revision = ?3 AND document_digest = ?4 AND state = 'waiting'",
        )?;
        let rows = stmt.query_map(params![tenant_id, decision_id, revision, digest], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for (binding_id, map) in bindings {
        let map: std::collections::BTreeMap<String, String> = serde_json::from_str(&map)?;
        let Some(response) = map.get(option) else {
            continue;
        };
        let receipt = json!({
            "kind": "lawh-verified-human-receipt/v1",
            "decisionId": decision_id, "revision": revision, "optionId": option, "documentDigest": digest,
            "deciders": deciders.iter().map(|(a, id)| json!({"accountId": a, "answerId": id})).collect::<Vec<_>>(),
            "settledAt": now,
        });
        conn.execute("UPDATE gate_bindings SET state = 'settled' WHERE tenant_id = ?1 AND binding_id = ?2 AND state = 'waiting'", params![tenant_id, binding_id])?;
        conn.execute(
            "INSERT OR IGNORE INTO gate_outbox (tenant_id, resume_id, binding_id, option_id, response, receipt, state, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', ?7)",
            params![tenant_id, new_id("gr", now), binding_id, option, response, receipt.to_string(), now],
        )?;
    }
    Ok(())
}

impl Lawh {
    /// Binds a typed publication's decision to a waiting workflow bookmark.
    pub fn gate_bind(&self, ctx: &Ctx, p: GateBind) -> Result<Value> {
        ctx.actor.human()?;
        for v in p.response_map.values() {
            if !GATE_RESPONSES.contains(&v.as_str()) {
                return Err(LawhError::invalid(
                    "response_map values must be accept | reject | request_revision",
                ));
            }
        }
        for (field, v) in [
            ("workflow_id", &p.workflow_id),
            ("bookmark_id", &p.bookmark_id),
            ("task_id", &p.task_id),
        ] {
            if v.is_empty() || v.len() > 128 || v.chars().any(char::is_control) {
                return Err(LawhError::invalid(format!(
                    "{field} must be 1..=128 characters"
                )));
            }
        }
        let now = self.now();
        let mut lookup = json!({"page": p.page});
        if let Some(pr) = &p.project {
            lookup["project"] = json!(pr);
        }
        self.tx(|tx| {
            let (project, page) = self.resolve_page(tx, ctx, &lookup, Need::Decide)?;
            let source: Option<(String, String)> = tx
                .query_row(
                    "SELECT document_id, digest FROM publication_sources WHERE tenant_id = ?1 AND page_id = ?2 AND version = ?3",
                    params![ctx.tid(), page.page_id, page.current_version],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let (document_id, digest) = source.ok_or_else(|| {
                LawhError::coded_invalid("LAWH.GATE.UNTYPED_PUBLICATION", "only typed document publications can bind a workflow gate")
            })?;
            let decision_id = Self::decision_id_for(tx, ctx.tid(), &page.page_id, &p.decision_key)?;
            let (revision, status, wording): (i64, String, String) = tx.query_row(
                "SELECT d.current_revision, d.status, r.wording FROM decisions d JOIN decision_revisions r
                 ON r.tenant_id = d.tenant_id AND r.decision_id = d.decision_id AND r.revision = d.current_revision
                 WHERE d.tenant_id = ?1 AND d.decision_id = ?2",
                params![ctx.tid(), decision_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            if status == "withdrawn" {
                return Err(LawhError::conflict("LAWH.DECISION.WITHDRAWN", "decision was withdrawn"));
            }
            let wording: Value = serde_json::from_str(&wording)?;
            let options: Vec<String> = wording["options"].as_array().map(|a| a.iter().filter_map(|o| o["id"].as_str().map(str::to_owned)).collect()).unwrap_or_default();
            if options.iter().any(|o| !p.response_map.contains_key(o)) || p.response_map.keys().any(|k| !options.contains(k)) {
                return Err(LawhError::invalid("response_map must map exactly the decision's options"));
            }
            let binding_id = new_id("gb", now);
            tx.execute(
                "INSERT INTO gate_bindings (tenant_id, binding_id, project_id, page_id, decision_id, revision, document_id, document_digest, workflow_id, workflow_generation,
                    bookmark_id, task_id, task_revision, response_schema, response_map, state, created_by, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, 'waiting', ?16, ?17)",
                params![
                    ctx.tid(), binding_id, project.project_id, page.page_id, decision_id, revision, document_id, digest,
                    p.workflow_id, p.workflow_generation, p.bookmark_id, p.task_id, p.task_revision, p.response_schema,
                    serde_json::to_string(&p.response_map)?, ctx.actor.id(), now
                ],
            )?;
            ev("READING_ROOM.GATE.BOUND", ctx.tid(), json!({"bindingId": binding_id, "decisionId": decision_id, "revision": revision, "workflowId": p.workflow_id, "documentDigest": digest}))
                .project(&project.project_id)
                .tag("pageId", &page.page_id)
                .tag("workflowId", &p.workflow_id)
                .emit(tx, now)?;
            Ok(json!({"bindingId": binding_id, "decisionId": decision_id, "revision": revision, "documentDigest": digest, "state": "waiting"}))
        })
    }

    /// Bindings and resume state visible to the caller.
    pub fn gates(&self, ctx: &Ctx, p: Value) -> Result<Value> {
        let workflow = p
            .get("workflow_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        self.read(|c| {
            let readable: Vec<String> = crate::authz::readable_projects(c, ctx)?.into_iter().map(|p| p.project_id).collect();
            let mut stmt = c.prepare(
                "SELECT b.binding_id, b.project_id, b.page_id, b.decision_id, b.revision, b.workflow_id, b.task_id, b.state, o.state, o.response
                 FROM gate_bindings b LEFT JOIN gate_outbox o ON o.tenant_id = b.tenant_id AND o.binding_id = b.binding_id
                 WHERE b.tenant_id = ?1 AND (?2 IS NULL OR b.workflow_id = ?2) ORDER BY b.created_at, b.binding_id",
            )?;
            let rows = stmt.query_map(params![ctx.tid(), workflow], |r| {
                Ok((
                    r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, i64>(4)?,
                    r.get::<_, String>(5)?, r.get::<_, String>(6)?, r.get::<_, String>(7)?, r.get::<_, Option<String>>(8)?, r.get::<_, Option<String>>(9)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (bid, project, page, decision, rev, wf, task, state, resume, response) = row?;
                if !readable.contains(&project) {
                    continue;
                }
                out.push(json!({"bindingId": bid, "projectId": project, "pageId": page, "decisionId": decision, "revision": rev,
                    "workflowId": wf, "taskId": task, "state": state, "resumeState": resume, "response": response}));
            }
            Ok(json!({"gates": out}))
        })
    }

    /// Pending resumes across tenants (host drain).
    pub fn pending_gate_resumes(&self) -> Result<Vec<GateResume>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT o.tenant_id, o.resume_id, o.binding_id, b.project_id, b.page_id, b.decision_id, b.revision, b.document_digest, b.workflow_id,
                        b.workflow_generation, b.bookmark_id, b.task_id, b.task_revision, o.option_id, o.response, o.receipt
                 FROM gate_outbox o JOIN gate_bindings b ON b.tenant_id = o.tenant_id AND b.binding_id = o.binding_id
                 WHERE o.state = 'pending' ORDER BY o.created_at, o.resume_id",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(GateResume {
                    tenant_id: r.get(0)?, resume_id: r.get(1)?, binding_id: r.get(2)?, project_id: r.get(3)?, page_id: r.get(4)?,
                    decision_id: r.get(5)?, revision: r.get(6)?, document_digest: r.get(7)?, workflow_id: r.get(8)?,
                    workflow_generation: r.get(9)?, bookmark_id: r.get(10)?, task_id: r.get(11)?, task_revision: r.get(12)?,
                    option_id: r.get(13)?, response: r.get(14)?,
                    receipt: serde_json::from_str(&r.get::<_, String>(15)?).unwrap_or(Value::Null),
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Rechecks binding currency and decider authority right before resuming.
    fn validate_resume(
        conn: &Connection,
        r: &GateResume,
    ) -> Result<std::result::Result<(), &'static str>> {
        let row: Option<(String, Option<String>, Option<i64>, i64)> = conn
            .query_row(
                "SELECT d.status, d.effective_option, d.effective_revision, d.current_revision FROM decisions d WHERE d.tenant_id = ?1 AND d.decision_id = ?2",
                params![r.tenant_id, r.decision_id],
                |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?, x.get(3)?)),
            )
            .optional()?;
        let Some((status, opt, eff_rev, cur_rev)) = row else {
            return Ok(Err("decision-missing"));
        };
        if status != "answered"
            || cur_rev != r.revision
            || eff_rev != Some(r.revision)
            || opt.as_deref() != Some(r.option_id.as_str())
        {
            return Ok(Err("decision-changed"));
        }
        let digest: Option<String> = conn
            .query_row(
                "SELECT s.digest FROM pages p JOIN publication_sources s ON s.tenant_id = p.tenant_id AND s.page_id = p.page_id AND s.version = p.current_version
                 WHERE p.tenant_id = ?1 AND p.page_id = ?2",
                params![r.tenant_id, r.page_id],
                |x| x.get(0),
            )
            .optional()?;
        if digest.as_deref() != Some(r.document_digest.as_str()) {
            return Ok(Err("document-changed"));
        }
        let Some(project) = load_project(conn, &r.tenant_id, &r.project_id)? else {
            return Ok(Err("project-missing"));
        };
        let deciders = r.receipt["deciders"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if deciders.is_empty() {
            return Ok(Err("receipt-empty"));
        }
        for d in deciders {
            let Some(account) = d["accountId"].as_str() else {
                return Ok(Err("receipt-invalid"));
            };
            if project_level(conn, &r.tenant_id, account, &project)?
                .is_none_or(|l| l < Role::Decider)
            {
                return Ok(Err("decider-revoked"));
            }
        }
        Ok(Ok(()))
    }

    /// Drains pending resumes through `resumer`; returns how many were consumed.
    pub fn drain_gates(&self, resumer: &dyn GateResumer) -> Result<usize> {
        let mut consumed = 0;
        for r in self.pending_gate_resumes()? {
            let verdict = self.read(|c| Self::validate_resume(c, &r))?;
            let now = self.now();
            if let Err(reason) = verdict {
                self.finish_resume(&r, "rejected", json!({"reason": reason}), now)?;
                continue;
            }
            self.cfg.faults.hit("gate.before_resume")?;
            let outcome = match resumer.resume(&r) {
                Ok(v) => v,
                Err(code) => {
                    // Transient: keep it pending for the next drain (never log the payload).
                    tracing::warn!(resume_id = %r.resume_id, code = %code, "gate resume deferred");
                    continue;
                }
            };
            self.cfg.faults.hit("gate.after_resume")?;
            if self.finish_resume(&r, "consumed", outcome, now)? {
                consumed += 1;
            }
        }
        self.flush();
        Ok(consumed)
    }

    fn finish_resume(&self, r: &GateResume, state: &str, result: Value, now: i64) -> Result<bool> {
        self.tx(|tx| {
            let n = tx.execute(
                "UPDATE gate_outbox SET state = ?3, result = ?4, consumed_at = ?5 WHERE tenant_id = ?1 AND resume_id = ?2 AND state = 'pending'",
                params![r.tenant_id, r.resume_id, state, result.to_string(), now],
            )?;
            if n != 1 {
                return Ok(false);
            }
            if state == "consumed" {
                tx.execute("UPDATE gate_bindings SET state = 'consumed' WHERE tenant_id = ?1 AND binding_id = ?2", params![r.tenant_id, r.binding_id])?;
            }
            ev("READING_ROOM.GATE.RESUMED", &r.tenant_id, json!({
                "bindingId": r.binding_id, "resumeId": r.resume_id, "decisionId": r.decision_id, "revision": r.revision,
                "workflowId": r.workflow_id, "response": r.response, "outcome": state,
            }))
            .project(&r.project_id)
            .tag("pageId", &r.page_id)
            .tag("workflowId", &r.workflow_id)
            .emit(tx, now)?;
            Ok(true)
        })
    }
}
