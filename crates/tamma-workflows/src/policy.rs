//! D4-5 governance service: the persisted autonomy policy, `governance.dial.*` and
//! `governance.policy.check`.
//!
//! The policy is one row (`policy.id = 1`) holding an [`AutonomyPolicy`] snapshot. Every change
//! bumps `policyGeneration` (CAS with `expected_generation`), commits with its
//! `POLICY.AUTONOMY.CHANGED` event, and is validated by the same sweep the contracts define.
//! Shipped AlwaysHuman floors are re-imposed on every write, so no client can remove them.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::docs::parse;
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::governance::{
    resolve_threshold, shipped_catalog, validate_dial, validate_policy, AutonomyPolicy, Decision,
    ResolvedThreshold, ALWAYS_HUMAN, DIAL_MAX, DIAL_MIN,
};
use crate::service::{receipt_lookup, receipt_store, Workflows};
use crate::tasks::{create_task, open_bookmark, Gate, NewTask};

/// `meta` key holding when saved per-action custom levels were dropped (the one-time notice).
pub(crate) const CUSTOM_LEVELS_REMOVED_KEY: &str = "policy.custom_levels_removed_at";

/// The policy row exactly as stored (the shipped default until the first write).
fn load_stored_policy(conn: &Connection) -> Result<AutonomyPolicy> {
    let body: Option<String> = conn
        .query_row("SELECT body FROM policy WHERE id = 1", [], |r| r.get(0))
        .optional()?;
    match body {
        Some(b) => Ok(serde_json::from_str(&b)?),
        None => Ok(AutonomyPolicy::default()),
    }
}

/// The current policy. Per-action custom levels were removed, so any still stored are ignored
/// here: Tamma always uses its built-in levels.
pub(crate) fn load_policy(conn: &Connection) -> Result<AutonomyPolicy> {
    Ok(load_stored_policy(conn)?.without_custom_levels())
}

/// Why a stranded per-document approval card was closed (shown on the card).
pub(crate) const CUSTOM_LEVELS_REMOVED_NOTE: &str =
    "Per-action custom levels were removed; Tamma now uses its built-in levels.";

/// Drops saved per-action custom levels from the stored policy (at open) and records when,
/// so Desktop can show a one-time notice. The removal is audited with a metadata-only
/// `POLICY.CUSTOM_LEVELS.DROPPED` event (counts, never the dropped values). Pending approval
/// cards that asked for a per-document level can no longer be applied, so they are closed
/// with a plain note. Returns whether saved levels were dropped.
pub(crate) fn drop_custom_levels(conn: &Connection, now: &str) -> Result<bool> {
    let tx = conn.unchecked_transaction()?;
    let stored = load_stored_policy(&tx)?;
    let counts = [
        stored.document_overrides.len(),
        stored.group_assignments.len(),
        stored.action_assignments.len(),
        stored.custom_floors(),
    ];
    // Only a real removal migrates, audits and raises the notice.
    let dropped = counts.iter().any(|n| *n > 0);
    if dropped {
        let mut next = stored.clone().without_custom_levels();
        next.policy_generation += 1;
        store_policy(&tx, &next, now)?;
        tx.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![CUSTOM_LEVELS_REMOVED_KEY, now],
        )?;
        ev(
            "POLICY.CUSTOM_LEVELS.DROPPED",
            json!({
                "value": next.global_dial,
                "policyGeneration": next.policy_generation,
                "documentOverrides": counts[0],
                "groupAssignments": counts[1],
                "actionAssignments": counts[2],
                "addedFloors": counts[3],
                "changedBy": "tamma:migration",
            }),
        )
        .tag("policy", "autonomy")
        .emit(&tx)?;
    }
    close_stranded_level_requests(&tx, now)?;
    tx.commit()?;
    Ok(dropped)
}

/// Cancels pending `governance_change` cards that asked for a per-document level: accepting
/// one could only fail now.
fn close_stranded_level_requests(tx: &Connection, now: &str) -> Result<usize> {
    let pending: Vec<(String, String, String)> = {
        let mut stmt = tx.prepare(
            "SELECT task_id, bookmark_id, subject FROM tasks
             WHERE kind = 'governance_change' AND state = 'pending'",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut closed = 0;
    for (task_id, bookmark_id, subject) in pending {
        let subject: Value = serde_json::from_str(&subject).unwrap_or(Value::Null);
        if requested_dial(&subject["requested"]).is_ok() {
            continue;
        }
        tx.execute(
            "UPDATE tasks SET state = 'cancelled', revision = revision + 1, updated_at = ?2
             WHERE task_id = ?1 AND state = 'pending'",
            params![task_id, now],
        )?;
        crate::tasks::consume_bookmark(
            tx,
            &bookmark_id,
            "tamma:migration",
            &json!({"decision": "closed", "reason": CUSTOM_LEVELS_REMOVED_NOTE}),
            now,
        )?;
        ev(
            "TASK.GATE.CANCELLED",
            json!({
                "task_id": task_id,
                "status": "cancelled",
                "workflow_id": "",
                "reason": CUSTOM_LEVELS_REMOVED_NOTE,
            }),
        )
        .tag("projectId", "default")
        .emit(tx)?;
        closed += 1;
    }
    Ok(closed)
}

/// Re-imposes every shipped AlwaysHuman floor (a policy can add floors, never drop shipped
/// ones).
fn with_shipped_floors(mut p: AutonomyPolicy) -> AutonomyPolicy {
    for floor in AutonomyPolicy::default().always_escalate {
        if !p
            .always_escalate
            .iter()
            .any(|f| f.action_key == floor.action_key)
        {
            p.always_escalate.push(floor);
        }
    }
    p
}

fn store_policy(conn: &Connection, p: &AutonomyPolicy, now: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO policy (id, body, updated_at) VALUES (1, ?1, ?2)
         ON CONFLICT (id) DO UPDATE SET body = excluded.body, updated_at = excluded.updated_at",
        params![serde_json::to_string(p)?, now],
    )?;
    Ok(())
}

/// Routing decision for `action_key` under the current policy (built-in levels at the global
/// dial).
pub(crate) fn decide(conn: &Connection, action_key: &str) -> Result<ResolvedThreshold> {
    let policy = load_policy(conn)?;
    Ok(resolve_threshold(
        shipped_catalog(),
        &policy,
        action_key,
        policy.global_dial,
    ))
}

/// Fixed enum of surfaces recorded in `POLICY.AUTONOMY.CHANGED` audit events.
/// Never accepts arbitrary requester-controlled strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
pub enum PolicySurface {
    #[default]
    #[serde(rename = "desktop")]
    Desktop,
    #[serde(rename = "status-bar")]
    StatusBar,
    #[serde(rename = "welcome")]
    Welcome,
    #[serde(rename = "settings")]
    Settings,
    #[serde(rename = "cli")]
    Cli,
    #[serde(rename = "tui")]
    Tui,
}

impl PolicySurface {
    pub fn as_str(self) -> &'static str {
        match self {
            PolicySurface::Desktop => "desktop",
            PolicySurface::StatusBar => "status-bar",
            PolicySurface::Welcome => "welcome",
            PolicySurface::Settings => "settings",
            PolicySurface::Cli => "cli",
            PolicySurface::Tui => "tui",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DialRequestParams {
    #[serde(default)]
    pub surface: Option<PolicySurface>,
    #[serde(default)]
    pub value: Option<i64>,
    #[serde(default)]
    pub command_id: Option<String>,
}

/// The dial request stored on a `governance_change` card. Cards opened before per-action
/// custom levels were removed carry empty `document_type` / `document_overrides` keys; those
/// are dropped, and a card that asked for a custom level is refused.
pub(crate) fn requested_dial(stored: &Value) -> Result<Value> {
    let mut v = stored.clone();
    if let Some(obj) = v.as_object_mut() {
        for key in ["document_type", "document_overrides"] {
            match obj.remove(key) {
                None | Some(Value::Null) => {}
                Some(_) => {
                    return Err(WorkflowError::invalid(
                        "per-action custom levels were removed; Tamma now uses its built-in levels",
                    ))
                }
            }
        }
    }
    Ok(v)
}

/// Applies a validated dial change inside an open SQLite transaction.
pub(crate) fn apply_requested_dial_tx(
    tx: &Connection,
    req: &DialRequestParams,
    principal: &str,
    now: &str,
) -> Result<Value> {
    let dial = match req.value {
        Some(v) => Some(validate_dial(v).map_err(|code| {
            WorkflowError::coded(
                tamma_core::ErrorCode::InvalidParams,
                "POLICY.DIAL.OUT_OF_RANGE",
                format!("dial {v} is outside [{DIAL_MIN}, {DIAL_MAX}]"),
            )
            .with_data(json!({"code": "POLICY.DIAL.OUT_OF_RANGE", "violation": code}))
        })?),
        None => None,
    };
    let current = load_policy(tx)?;
    let mut next = current.clone();
    if let Some(d) = dial {
        next.global_dial = d;
    }
    next.policy_generation = current.policy_generation + 1;
    let next = with_shipped_floors(next);
    let violations = validate_policy(&next);
    if !violations.is_empty() {
        return Err(WorkflowError::coded(
            tamma_core::ErrorCode::InvalidParams,
            "POLICY.INVALID",
            "the policy failed validation",
        )
        .with_data(json!({"code": "POLICY.INVALID", "violations": violations})));
    }
    store_policy(tx, &next, now)?;
    ev(
        "POLICY.AUTONOMY.CHANGED",
        json!({
            "value": next.global_dial,
            "previous": current.global_dial,
            "surface": req.surface.unwrap_or(PolicySurface::Cli).as_str(),
            "policyGeneration": next.policy_generation,
            "changedBy": principal,
        }),
    )
    .tag("policy", "autonomy")
    .emit(tx)?;
    Ok(json!({
        "value": next.global_dial,
        "policy_generation": next.policy_generation,
        "policy": next,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DialSetParams {
    #[serde(default)]
    surface: Option<PolicySurface>,
    #[serde(default)]
    value: Option<i64>,
    #[serde(default)]
    expected_generation: Option<u64>,
    #[serde(default)]
    command_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckParams {
    action_key: String,
    /// Evaluate against a hypothetical dial (what-if) instead of the stored one.
    #[serde(default)]
    dial: Option<i64>,
}

fn resolved_json(r: &ResolvedThreshold) -> Value {
    let mut v = serde_json::to_value(r).unwrap_or(Value::Null);
    v["explanation"] = json!(explain(r));
    v
}

fn explain(r: &ResolvedThreshold) -> String {
    let threshold = if r.min_autonomy >= ALWAYS_HUMAN {
        "AlwaysHuman".to_owned()
    } else {
        r.min_autonomy.to_string()
    };
    match r.decision {
        Decision::Automated => format!(
            "{}: automated (dial {} ≥ threshold {threshold})",
            r.action_key, r.dial
        ),
        Decision::Human if r.always_escalate => format!(
            "{}: always escalates to a human (floor applies at every dial, including 100)",
            r.action_key
        ),
        Decision::Human => format!(
            "{}: human decision (dial {} < threshold {threshold})",
            r.action_key, r.dial
        ),
        Decision::Denied if !r.escalatable => format!(
            "{}: denied (background actor cannot wait for a person)",
            r.action_key
        ),
        Decision::Denied => format!("{}: denied (disabled or unknown action)", r.action_key),
    }
}

/// The built-in level of every action, for a read-only "what runs at your level" view.
/// `level` is null for actions that always ask a person.
fn built_in_levels() -> Vec<Value> {
    shipped_catalog()
        .descriptors
        .iter()
        .map(|d| {
            json!({
                "key": d.key,
                "group": d.group,
                "label": crate::governance_labels::plain_label(&d.key).unwrap_or(&d.description),
                "kind": if d.key.starts_with("document-type:") { "document" } else { "action" },
                "level": (d.shipped_min_autonomy < ALWAYS_HUMAN).then_some(d.shipped_min_autonomy),
                "escalatable": d.escalatable,
            })
        })
        .collect()
}

impl Workflows {
    /// `governance.dial.get`.
    pub fn governance_dial_get(&self) -> Result<Value> {
        let (policy, removed_at) = self.read(|c| {
            Ok((
                load_policy(c)?,
                crate::db::meta(c, CUSTOM_LEVELS_REMOVED_KEY)?,
            ))
        })?;
        Ok(json!({
            "value": policy.global_dial,
            "custom_levels_removed_at": removed_at,
            "min": DIAL_MIN,
            "max": DIAL_MAX,
            "policy_generation": policy.policy_generation,
            "policy": policy,
            "catalog_version": shipped_catalog().catalog_version,
            "levels": built_in_levels(),
        }))
    }

    /// `governance.dial.set`: a local human's policy write (Task View / settings). Values
    /// outside 0–100 are rejected with the contract code, never clamped.
    pub fn governance_dial_set(&self, raw: Value, principal: &str) -> Result<Value> {
        let normalized = raw.clone();
        let p: DialSetParams = parse(raw)?;
        if p.value.is_none() {
            return Err(WorkflowError::invalid("pass `value`"));
        }
        let dial = match p.value {
            Some(v) => Some(validate_dial(v).map_err(|code| {
                WorkflowError::coded(
                    tamma_core::ErrorCode::InvalidParams,
                    "POLICY.DIAL.OUT_OF_RANGE",
                    format!("dial {v} is outside [{DIAL_MIN}, {DIAL_MAX}]"),
                )
                .with_data(json!({"code": "POLICY.DIAL.OUT_OF_RANGE", "violation": code}))
            })?),
            None => None,
        };
        let now = self.now();
        self.tx(|tx| {
            let receipt = match &p.command_id {
                Some(cid) => Some((cid.clone(), receipt_lookup(tx, "governance.dial.set", cid, &normalized)?)),
                None => None,
            };
            if let Some((_, (_, Some(previous)))) = &receipt {
                return Ok(previous.clone());
            }
            let current = load_policy(tx)?;
            if let Some(expected) = p.expected_generation {
                if expected != current.policy_generation {
                    return Err(WorkflowError::conflict("the policy changed since it was read").with_data(json!({
                        "code": "POLICY.GENERATION.CONFLICT",
                        "policy_generation": current.policy_generation,
                    })));
                }
            }
            let mut next = current.clone();
            if let Some(d) = dial {
                next.global_dial = d;
            }
            next.policy_generation = current.policy_generation + 1;
            let next = with_shipped_floors(next);
            let violations = validate_policy(&next);
            if !violations.is_empty() {
                return Err(WorkflowError::coded(
                    tamma_core::ErrorCode::InvalidParams,
                    "POLICY.INVALID",
                    "the policy failed validation",
                )
                .with_data(json!({"code": "POLICY.INVALID", "violations": violations})));
            }
            store_policy(tx, &next, &now)?;
            ev("POLICY.AUTONOMY.CHANGED", json!({
                "value": next.global_dial,
                "previous": current.global_dial,
                "surface": p.surface.unwrap_or(PolicySurface::Desktop).as_str(),
                "policyGeneration": next.policy_generation,
                "changedBy": principal,
            }))
            .tag("policy", "autonomy")
            .emit(tx)?;
            let response = json!({"value": next.global_dial, "policy_generation": next.policy_generation, "policy": next});
            if let Some((cid, (digest, None))) = &receipt {
                receipt_store(tx, "governance.dial.set", cid, digest, &response)?;
            }
            Ok(response)
        })
    }

    /// `governance.dial.request`: creates a pending approval card for Tamma Desktop instead of
    /// mutating the policy directly. Only a Desktop capability session can approve/apply it via
    /// `task.respond`.
    pub fn governance_dial_request(
        &self,
        raw: Value,
        principal: &str,
        desktop_connected: bool,
    ) -> Result<Value> {
        let normalized = raw.clone();
        let p: DialRequestParams = parse(raw)?;
        if p.value.is_none() {
            return Err(WorkflowError::invalid("pass `value`"));
        }
        let dial = match p.value {
            Some(v) => Some(validate_dial(v).map_err(|code| {
                WorkflowError::coded(
                    tamma_core::ErrorCode::InvalidParams,
                    "POLICY.DIAL.OUT_OF_RANGE",
                    format!("dial {v} is outside [{DIAL_MIN}, {DIAL_MAX}]"),
                )
                .with_data(json!({"code": "POLICY.DIAL.OUT_OF_RANGE", "violation": code}))
            })?),
            None => None,
        };
        let now = self.now();
        let req_id = p
            .command_id
            .clone()
            .unwrap_or_else(|| format!("gov-{}", uuid::Uuid::now_v7()));
        self.tx(|tx| {
            let receipt = match &p.command_id {
                Some(cid) => Some((
                    cid.clone(),
                    receipt_lookup(tx, "governance.dial.request", cid, &normalized)?,
                )),
                None => None,
            };
            if let Some((_, (_, Some(previous)))) = &receipt {
                return Ok(previous.clone());
            }
            let current = load_policy(tx)?;
            // Dedupe & cap pending `governance_change` cards to at most 1: a new CLI dial
            // request supersedes any existing pending `governance_change` card instead of
            // flooding the Desktop approval inbox.
            let superseded: Vec<(String, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT task_id, bookmark_id FROM tasks
                     WHERE kind = 'governance_change' AND state = 'pending'",
                )?;
                let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            for (old_task_id, old_bm_id) in &superseded {
                tx.execute(
                    "UPDATE tasks SET state = 'cancelled', revision = revision + 1, updated_at = ?2
                     WHERE task_id = ?1 AND state = 'pending'",
                    rusqlite::params![old_task_id, now],
                )?;
                let _ = crate::tasks::consume_bookmark(
                    tx,
                    old_bm_id,
                    "superseded",
                    &json!({"decision": "superseded"}),
                    &now,
                )?;
                ev(
                    "TASK.GATE.CANCELLED",
                    json!({
                        "task_id": old_task_id,
                        "status": "cancelled",
                        "workflow_id": "",
                        "reason": "superseded by newer automation level request",
                    }),
                )
                .tag("projectId", "default")
                .emit(tx)?;
            }
            let v = dial.unwrap_or(current.global_dial);
            let title = format!("The command line asks to change the automation level to {v}");
            let summary = format!(
                "Allow or deny changing the automation level from {} to {v}.",
                current.global_dial
            );
            let subject = json!({
                "kind": "governance_change",
                "requested": p,
                "current_dial": current.global_dial,
                "requested_by": principal,
            });
            let gate = Gate {
                workflow_id: "",
                generation: current.policy_generation as i64,
                gate: "governance_change",
                subject_id: &req_id,
                subject_revision: "1",
                attempt: 1,
            };
            let (bm, _) = open_bookmark(tx, &gate, &subject, "governance_change", &now)?;
            let task = create_task(
                tx,
                &bm.bookmark_id,
                &NewTask {
                    kind: "governance_change",
                    workflow_id: String::new(),
                    issue_id: String::new(),
                    project_id: "default".into(),
                    title: title.clone(),
                    summary,
                    subject,
                    action_key: "governance.dial.set".into(),
                    reason: "Requested from the command line — confirm in Tamma Desktop".into(),
                    always_escalate: true,
                },
                &now,
            )?;
            let response = json!({
                "pending": true,
                "task_id": task.task_id,
                "revision": task.revision,
                "title": title,
                "desktop_connected": desktop_connected,
                "current_dial": current.global_dial,
                "requested": p,
            });
            if let Some((cid, (digest, None))) = &receipt {
                receipt_store(tx, "governance.dial.request", cid, digest, &response)?;
            }
            Ok(response)
        })
    }

    /// `governance.policy.check`: explainable, side-effect-free routing decision.
    pub fn governance_policy_check(&self, raw: Value) -> Result<Value> {
        let p: CheckParams = parse(raw)?;
        let mut policy = self.read(load_policy)?;
        if let Some(d) = p.dial {
            policy.global_dial = validate_dial(d).map_err(|_| {
                WorkflowError::invalid(format!("dial {d} is outside [{DIAL_MIN}, {DIAL_MAX}]"))
            })?;
        }
        let r = resolve_threshold(
            shipped_catalog(),
            &policy,
            &p.action_key,
            policy.global_dial,
        );
        Ok(resolved_json(&r))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_approval_cards_apply_only_when_they_asked_for_the_dial() {
        // Cards from before the removal carry empty override keys: they still apply.
        let old = json!({"surface": "cli", "value": 80, "document_type": null, "document_overrides": null, "command_id": "c-1"});
        let cleaned = requested_dial(&old).unwrap();
        assert_eq!(
            cleaned,
            json!({"surface": "cli", "value": 80, "command_id": "c-1"})
        );
        assert!(serde_json::from_value::<DialRequestParams>(cleaned).is_ok());
        // A card that asked for a per-document level is refused with a plain reason.
        for asked in [
            json!({"value": 80, "document_type": "plan"}),
            json!({"document_overrides": [{"documentType": "plan", "acceptor": "human"}]}),
        ] {
            let err = requested_dial(&asked).unwrap_err().to_string();
            assert!(err.contains("built-in levels"), "{err}");
        }
    }
}
