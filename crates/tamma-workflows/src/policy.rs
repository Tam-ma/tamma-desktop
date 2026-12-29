//! D4-5 governance service: the persisted autonomy policy, `governance.dial.*` and
//! `governance.policy.check`.
//!
//! The policy is one row (`policy.id = 1`) holding an [`AutonomyPolicy`] snapshot. Every change
//! bumps `policyGeneration` (CAS with `expected_generation`), commits with its
//! `POLICY.AUTONOMY.CHANGED` event, and is validated by the same sweep the contracts define.
//! Shipped AlwaysHuman floors are re-imposed on every write, so no client can remove them
//! (only actions that explicitly declare a `min_level` floor in the shipped matrix — currently
//! `orc.resolve.ambiguity` — may be overridden locally, never below `min_level`).

use std::collections::BTreeMap;

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::docs::parse;
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::governance::{
    action_levels_list_with, dial_summary, resolve_threshold_with, shipped_catalog, shipped_matrix,
    validate_dial, validate_policy, ActionMatrix, AutonomyPolicy, Decision, LevelResolver,
    LevelSource, ResolvedThreshold, ShippedLevels, ALWAYS_HUMAN, DIAL_MAX, DIAL_MIN,
};
use crate::service::{receipt_lookup, receipt_store, Workflows};
use crate::tasks::{create_task, open_bookmark, Gate, NewTask};

/// Action ID governing whether the Orchestrator may answer a requirements run's ask-stage
/// questions on the person's behalf (requirements only; ships at 101 with `min_level = 100`).
pub const RESOLVE_AMBIGUITY_ACTION_KEY: &str = "orc.resolve.ambiguity";

/// Versioned acknowledgement token required when lowering a shipped always-ask (101) action
/// to `<= 100` (`[overrides].acknowledge` in `action-matrix-v2.toml`).
pub const ALWAYS_ASK_WARNING_ACK: &str = "always-ask-warning/1";

/// `meta` key holding per-account v2 action level overrides (`BTreeMap<action_id, StoredActionOverride>`).
pub const ACTION_OVERRIDES_META_KEY: &str = "policy.action_overrides";

/// One stored per-account override for a single v2 action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredActionOverride {
    pub level: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledged: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_by: Option<String>,
}

/// Whether `action` may carry a local override in this stopgap store: only unlocked actions
/// that explicitly declare a `min_level` floor in the shipped matrix (currently only
/// `orc.resolve.ambiguity`). All other actions use their built-in levels until synced
/// per-account overrides (`tamma.action-overrides/1`) land.
pub(crate) fn is_locally_overridable(action: &tamma_decide::matrix::MatrixAction) -> bool {
    !action.locked && action.min_level.is_some()
}

/// [`LevelResolver`] backed by the persisted per-account action overrides in SQLite `meta`.
///
/// Only unlocked actions that declare `min_level` in the shipped matrix (today only
/// `orc.resolve.ambiguity`) may be overridden here; every other action stays at its shipped
/// level. Any stored value below `min_level` is clamped up to `min_override_level()` when
/// loaded and again when resolved.
#[derive(Debug, Clone, Default)]
pub struct DbOverridesResolver {
    overrides: BTreeMap<String, u8>,
}

impl LevelResolver for DbOverridesResolver {
    fn effective_level(&self, matrix: &ActionMatrix, action_id: &str) -> Option<(u8, LevelSource)> {
        let action = matrix.action_by_id(action_id)?;
        if !is_locally_overridable(action) {
            return Some((action.level, LevelSource::Shipped));
        }
        if let Some(&stored) = self.overrides.get(action_id) {
            let effective = stored.clamp(action.min_override_level(), ALWAYS_HUMAN);
            return Some((effective, LevelSource::Override));
        }
        Some((action.level, LevelSource::Shipped))
    }
}

/// Loads raw stored overrides from `meta`, returning an empty map if absent or unreadable.
fn load_raw_action_overrides(conn: &Connection) -> Result<BTreeMap<String, StoredActionOverride>> {
    let raw = crate::db::meta(conn, ACTION_OVERRIDES_META_KEY)?;
    Ok(raw
        .and_then(|s| serde_json::from_str::<BTreeMap<String, StoredActionOverride>>(&s).ok())
        .unwrap_or_default())
}

/// Loads active, canonicalized, floor-clamped local action overrides.
///
/// Only unlocked actions declaring `min_level` in the shipped matrix (today only
/// `orc.resolve.ambiguity`) are loaded; every other key (unknown, locked, or any action
/// without `min_level`) is ignored. Any stored level below `min_level` is clamped up when read.
pub fn load_action_overrides(conn: &Connection) -> Result<BTreeMap<String, StoredActionOverride>> {
    let raw = load_raw_action_overrides(conn)?;
    let matrix = shipped_matrix();
    let mut out = BTreeMap::new();
    for (id, mut entry) in raw {
        let Some(action) = matrix.resolve_action(&id) else {
            continue;
        };
        if !is_locally_overridable(action) {
            continue;
        }
        entry.level = entry.level.clamp(action.min_override_level(), ALWAYS_HUMAN);
        out.insert(action.id.clone(), entry);
    }
    Ok(out)
}

/// Builds a [`DbOverridesResolver`] from the workflow database.
pub(crate) fn load_overrides_resolver(conn: &Connection) -> Result<DbOverridesResolver> {
    let overrides = load_action_overrides(conn)?
        .into_iter()
        .map(|(k, v)| (k, v.level))
        .collect();
    Ok(DbOverridesResolver { overrides })
}

fn overrides_json(overrides: &BTreeMap<String, StoredActionOverride>) -> Value {
    let matrix = shipped_matrix();
    let mut map = serde_json::Map::new();
    for (id, entry) in overrides {
        if let Some(action) = matrix.action_by_id(id) {
            let effective = entry.level.clamp(action.min_override_level(), ALWAYS_HUMAN);
            map.insert(
                id.clone(),
                json!({
                    "level": effective,
                    "shipped_level": action.level,
                    "min_level": action.min_level,
                    "acknowledged": entry.acknowledged,
                    "set_at": entry.set_at,
                }),
            );
        }
    }
    Value::Object(map)
}

/// `meta` key holding when saved per-action custom levels were dropped (the one-time notice).
pub(crate) const CUSTOM_LEVELS_REMOVED_KEY: &str = "policy.custom_levels_removed_at";

/// Why a stranded per-document approval card was closed (shown on the card).
pub(crate) const CUSTOM_LEVELS_REMOVED_NOTE: &str =
    "Per-action custom levels were removed; Tamma now uses its built-in levels.";

/// The policy every routing decision uses: the stored policy with Tamma's built-in levels only
/// (per-action custom levels were removed, so any still stored are ignored), made to act as
/// automation level 0 until the automation tutorial is finished ([`crate::tutorial`], owner
/// decision 19).
///
/// While the tutorial is unfinished, the level is 0, so nothing runs by itself and every
/// action that can wait for a person waits in Needs you. The stored choice is kept, and
/// applies again once the tutorial is done.
pub(crate) fn load_policy(conn: &Connection) -> Result<AutonomyPolicy> {
    let policy = load_built_in_policy(conn)?;
    if crate::tutorial::automation_allowed(conn)? {
        return Ok(policy);
    }
    Ok(tutorial_gated(policy))
}

/// `policy` as it applies before the tutorial is finished.
pub fn tutorial_gated(mut policy: AutonomyPolicy) -> AutonomyPolicy {
    policy.global_dial = DIAL_MIN;
    for o in &mut policy.document_overrides {
        o.autonomy = None;
    }
    for a in &mut policy.action_assignments {
        a.min_autonomy = None;
    }
    for g in &mut policy.group_assignments {
        g.min_autonomy = None;
    }
    policy
}

/// Returns `resolver` once the tutorial is finished, or [`ShippedLevels`] while the tutorial
/// gate is closed so any v2 [`LevelResolver`] overrides (PR 2) fall back to shipped levels
/// alongside [`tutorial_gated`].
pub fn tutorial_gated_resolver(
    automation_allowed: bool,
    resolver: &dyn LevelResolver,
) -> &dyn LevelResolver {
    if automation_allowed {
        resolver
    } else {
        &ShippedLevels
    }
}

/// The stored policy as the person set it, with any saved per-action custom levels ignored
/// (Tamma uses its built-in levels only). Not tutorial-gated: the dial controls show this.
pub(crate) fn load_built_in_policy(conn: &Connection) -> Result<AutonomyPolicy> {
    Ok(load_stored_policy(conn)?.without_custom_levels())
}

/// Drops saved per-action custom levels from the stored policy (at open) and records when,
/// so Desktop can show a one-time notice. The removal is audited with a metadata-only
/// `POLICY.CUSTOM_LEVELS.DROPPED` event (counts, never the dropped values). Pending approval
/// cards that asked for a per-document level can no longer be applied, so they are closed
/// with a plain note. Returns whether saved levels were dropped.
pub(crate) fn drop_custom_levels(conn: &Connection, now: &str) -> Result<bool> {
    let tx = conn.unchecked_transaction()?;
    let stored = load_stored_policy(&tx)?;
    let matrix = shipped_matrix();
    let raw_overrides = load_raw_action_overrides(&tx)?;
    let mut kept_overrides = BTreeMap::new();
    let mut dropped_overrides = 0usize;
    for (id, mut entry) in raw_overrides {
        if let Some(action) = matrix
            .resolve_action(&id)
            .filter(|a| is_locally_overridable(a))
        {
            entry.level = entry.level.clamp(action.min_override_level(), ALWAYS_HUMAN);
            kept_overrides.insert(action.id.clone(), entry);
        } else {
            dropped_overrides += 1;
        }
    }
    let counts = [
        stored.document_overrides.len(),
        stored.group_assignments.len(),
        stored.action_assignments.len() + dropped_overrides,
        stored.custom_floors(),
    ];
    // Only a real removal migrates, audits and raises the notice.
    let dropped = counts.iter().any(|n| *n > 0);
    if dropped {
        let mut next = stored.clone().without_custom_levels();
        next.policy_generation += 1;
        store_policy(&tx, &next, now)?;
        if dropped_overrides > 0 {
            tx.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                params![
                    ACTION_OVERRIDES_META_KEY,
                    serde_json::to_string(&kept_overrides)?
                ],
            )?;
        }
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

/// The policy row exactly as stored (the shipped default until the first write). Routing
/// decisions use [`load_policy`]; the dial controls use [`load_built_in_policy`].
fn load_stored_policy(conn: &Connection) -> Result<AutonomyPolicy> {
    let body: Option<String> = conn
        .query_row("SELECT body FROM policy WHERE id = 1", [], |r| r.get(0))
        .optional()?;
    match body {
        Some(b) => Ok(serde_json::from_str(&b)?),
        None => Ok(AutonomyPolicy::default()),
    }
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

fn table_exists(conn: &Connection, name: &str) -> Result<bool> {
    let found: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [name],
        |r| r.get(0),
    )?;
    Ok(found > 0)
}

fn sync_run_dial_floors(conn: &Connection, prev_dial: u8, new_dial: u8, now: &str) -> Result<()> {
    if new_dial == prev_dial || !table_exists(conn, "run_dial_floors")? {
        return Ok(());
    }
    let mut open_ids: Vec<String> = Vec::new();
    if table_exists(conn, "workflows")? {
        let mut stmt = conn.prepare(
            "SELECT workflow_id FROM workflows WHERE status IN ('pending', 'running', 'waiting', 'escalated')",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for id in rows {
            open_ids.push(id?);
        }
    }
    for table in ["dev_runs", "requirements_runs"] {
        if table_exists(conn, table)? {
            let sql =
                format!("SELECT run_id, work_workflow_id FROM {table} WHERE status = 'active'");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })?;
            for row in rows {
                let (run_id, work_wf) = row?;
                if !run_id.is_empty() {
                    open_ids.push(run_id);
                }
                if let Some(wf_id) = work_wf.filter(|s| !s.is_empty()) {
                    open_ids.push(wf_id);
                }
            }
        }
    }

    // Prune rows belonging to runs that are no longer open.
    let existing: Vec<String> = {
        let mut stmt = conn.prepare("SELECT workflow_id FROM run_dial_floors")?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    for id in existing {
        if !open_ids.contains(&id) {
            conn.execute("DELETE FROM run_dial_floors WHERE workflow_id = ?1", [id])?;
        }
    }

    if new_dial < prev_dial {
        for id in open_ids {
            conn.execute(
                "INSERT INTO run_dial_floors (workflow_id, lowered_dial, updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(workflow_id) DO UPDATE SET
                    lowered_dial = excluded.lowered_dial,
                    updated_at = excluded.updated_at",
                params![id, i64::from(new_dial), now],
            )?;
        }
    } else if new_dial >= DIAL_MAX {
        conn.execute("DELETE FROM run_dial_floors", [])?;
    } else {
        // Update stored floor to the raised dial and let the pre-start gate compare against
        // each turn's required work level (no hardcoded level threshold duplicated here).
        conn.execute(
            "UPDATE run_dial_floors SET lowered_dial = ?1, updated_at = ?2",
            params![i64::from(new_dial), now],
        )?;
    }
    Ok(())
}

fn store_policy(conn: &Connection, p: &AutonomyPolicy, now: &str) -> Result<()> {
    let prev_dial = load_built_in_policy(conn)?.global_dial;
    conn.execute(
        "INSERT INTO policy (id, body, updated_at) VALUES (1, ?1, ?2)
         ON CONFLICT (id) DO UPDATE SET body = excluded.body, updated_at = excluded.updated_at",
        params![serde_json::to_string(p)?, now],
    )?;
    sync_run_dial_floors(conn, prev_dial, p.global_dial, now)?;
    Ok(())
}

/// Routing decision for `action_key` under the current policy (accepts both v2 IDs and
/// legacy v1 aliases; effective levels via per-account overrides at the global dial).
pub(crate) fn decide(conn: &Connection, action_key: &str) -> Result<ResolvedThreshold> {
    let resolver = load_overrides_resolver(conn)?;
    decide_with_resolver(conn, action_key, &resolver)
}

/// [`decide`] with `action_key` at `level` instead of its shipped level (an action whose level
/// is worked out from what it would do). Every other rule is the action's own: a locked
/// action, a floor, the tutorial. A `level` of [`ALWAYS_HUMAN`] always asks a person.
pub(crate) fn decide_at_level(
    conn: &Connection,
    action_key: &str,
    level: u8,
) -> Result<ResolvedThreshold> {
    let resolved = match tamma_decide::matrix::shipped_matrix()
        .canonical_action_id(action_key)
        .map(str::to_owned)
    {
        Some(id) => decide_with_resolver(conn, action_key, &AtLevel { id, level })?,
        None => decide(conn, action_key)?,
    };
    Ok(keep_always_human(resolved, level))
}

/// `r` with the [`ALWAYS_HUMAN`] floor kept when `level` is at it.
fn keep_always_human(mut r: ResolvedThreshold, level: u8) -> ResolvedThreshold {
    if level < ALWAYS_HUMAN || r.min_autonomy >= ALWAYS_HUMAN {
        return r;
    }
    r.min_autonomy = ALWAYS_HUMAN;
    r.always_escalate = true;
    r.automated = false;
    r.decision = if r.enabled && r.escalatable {
        Decision::Human
    } else {
        Decision::Denied
    };
    r
}

/// One action at a given level; every other action at its shipped level.
#[derive(Debug)]
struct AtLevel {
    id: String,
    level: u8,
}

impl LevelResolver for AtLevel {
    fn effective_level(
        &self,
        matrix: &tamma_decide::matrix::ActionMatrix,
        action_id: &str,
    ) -> Option<(u8, tamma_decide::matrix::LevelSource)> {
        if action_id == self.id {
            return Some((self.level, tamma_decide::matrix::LevelSource::Shipped));
        }
        ShippedLevels.effective_level(matrix, action_id)
    }
}

/// Like [`decide`], routing through a pluggable v2 [`LevelResolver`] while enforcing the
/// tutorial gate on both the policy dial and the level resolver.
pub fn decide_with_resolver(
    conn: &Connection,
    action_key: &str,
    resolver: &dyn LevelResolver,
) -> Result<ResolvedThreshold> {
    let allowed = crate::tutorial::automation_allowed(conn)?;
    let stored = load_built_in_policy(conn)?;
    let policy = if allowed {
        stored
    } else {
        tutorial_gated(stored)
    };
    let effective_resolver = tutorial_gated_resolver(allowed, resolver);
    Ok(resolve_threshold_with(
        shipped_catalog(),
        &policy,
        action_key,
        policy.global_dial,
        effective_resolver,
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
    #[serde(rename = "tutorial")]
    Tutorial,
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
            PolicySurface::Tutorial => "tutorial",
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
    let current = load_built_in_policy(tx)?;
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

/// The effective level of every action, with a plain label, for Settings → Automation → Autonomy
/// (`built_in_levels` on `governance.dial.get`). `level` is null for actions that always ask a
/// person.
fn built_in_levels_with(resolver: &dyn LevelResolver) -> Vec<Value> {
    let matrix = shipped_matrix();
    shipped_catalog()
        .descriptors
        .iter()
        .map(|d| {
            let act = matrix.action_by_id(&d.key);
            let (eff, src) = matrix
                .effective_level_with(&d.key, resolver)
                .unwrap_or((d.shipped_min_autonomy, LevelSource::Shipped));
            let min_level = act.and_then(|a| a.min_level);
            let locked = act.is_some_and(|a| a.locked);
            json!({
                "key": d.key,
                "group": d.group,
                "label": crate::governance_labels::plain_label(&d.key).unwrap_or(&d.description),
                "kind": if crate::governance_labels::is_document_acceptance(&d.key) { "document" } else { "action" },
                "level": (eff < ALWAYS_HUMAN).then_some(eff),
                "shipped_level": (d.shipped_min_autonomy < ALWAYS_HUMAN).then_some(d.shipped_min_autonomy),
                "min_level": min_level,
                "overridden": src == LevelSource::Override,
                "locked": locked,
                "escalatable": d.escalatable,
            })
        })
        .collect()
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

impl Workflows {
    /// Effective automation dial (respects the tutorial gate; fails closed to 0 on read error).
    /// Reads on the dedicated WAL read-only connection so live dial lookups never block on an
    /// unrelated writer holding the write mutex.
    pub fn effective_dial(&self) -> u8 {
        self.read_readonly(load_policy)
            .map_or(DIAL_MIN, |p| p.global_dial)
    }

    /// Returns the persisted lowered autonomy dial for `workflow_id` if the dial was decreased
    /// while that run was open. Propagates storage errors so callers fail closed on writing turns
    /// when the database cannot be read.
    pub fn lowered_dial_for(&self, workflow_id: &str) -> Result<Option<u8>> {
        if workflow_id.is_empty() {
            return Ok(None);
        }
        self.read(|c| {
            let raw: Option<i64> = c
                .query_row(
                    "SELECT lowered_dial FROM run_dial_floors WHERE workflow_id = ?1",
                    [workflow_id],
                    |r| r.get(0),
                )
                .optional()?;
            match raw {
                None => Ok(None),
                Some(v) => {
                    let dial = u8::try_from(v)
                        .ok()
                        .filter(|&d| (DIAL_MIN..=DIAL_MAX).contains(&d))
                        .ok_or_else(|| {
                            WorkflowError::internal(format!(
                                "invalid stored lowered_dial value {v} for workflow {workflow_id}"
                            ))
                        })?;
                    Ok(Some(dial))
                }
            }
        })
    }

    /// Resolves `action_key` through the full autonomy policy resolver (respecting the tutorial
    /// gate, global dial, built-in levels, and `always_escalate` floors).
    pub fn decide_action(&self, action_key: &str) -> Result<ResolvedThreshold> {
        self.read(|c| decide(c, action_key))
    }

    /// True ONLY when the full policy resolver returns [`Decision::Automated`] for `action_key`.
    /// Fails closed to `false` on any storage or resolution error.
    pub fn action_auto_allowed(&self, action_key: &str) -> bool {
        matches!(
            self.decide_action(action_key),
            Ok(resolved) if resolved.decision == Decision::Automated
        )
    }

    /// `governance.dial.get`.
    pub fn governance_dial_get(&self) -> Result<Value> {
        let (policy, tutorial, removed_at, overrides, resolver) = self.read(|c| {
            let overrides = load_action_overrides(c)?;
            let resolver = DbOverridesResolver {
                overrides: overrides
                    .iter()
                    .map(|(k, v)| (k.clone(), v.level))
                    .collect(),
            };
            Ok((
                load_built_in_policy(c)?,
                crate::tutorial::automation_allowed(c)?,
                crate::db::meta(c, CUSTOM_LEVELS_REMOVED_KEY)?,
                overrides,
                resolver,
            ))
        })?;
        Ok(json!({
            "value": policy.global_dial,
            "custom_levels_removed_at": removed_at,
            // Until the tutorial is finished, every decision is made at level 0.
            "effective_value": if tutorial { policy.global_dial } else { DIAL_MIN },
            "automation_paused_for_tutorial": !tutorial,
            "min": DIAL_MIN,
            "max": DIAL_MAX,
            "policy_generation": policy.policy_generation,
            "policy": policy,
            "catalog_version": shipped_catalog().catalog_version,
            "matrix_version": shipped_matrix().version,
            "levels": action_levels_list_with(&resolver),
            "dial_summary": dial_summary(),
            "built_in_levels": built_in_levels_with(&resolver),
            "action_overrides": overrides_json(&overrides),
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
            let current = load_built_in_policy(tx)?;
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
            let current = load_built_in_policy(tx)?;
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

    /// `governance.tutorial.status`: whether the automation tutorial is finished, and whether
    /// automation is paused until it is.
    pub fn governance_tutorial_status(&self) -> Result<Value> {
        let record = self.read(crate::tutorial::record)?;
        Ok(crate::tutorial::status_json(record.as_ref()))
    }

    /// `governance.tutorial.levels`: the action matrix's levels, which the tutorial builds its
    /// lists from.
    pub fn governance_tutorial_levels(&self) -> Result<Value> {
        Ok(crate::tutorial::levels_json())
    }

    /// `governance.tutorial.complete`: a person finished the automation tutorial in Tamma
    /// Desktop. Records the ticks, the version and the time, and sets the automation level to
    /// the starting level they chose, in one transaction. Only the Desktop session may call it.
    pub fn governance_tutorial_complete(&self, raw: Value, principal: &str) -> Result<Value> {
        let p: crate::tutorial::CompleteParams = parse(raw)?;
        crate::tutorial::validate(&p)?;
        let level = validate_dial(p.level).map_err(|code| {
            WorkflowError::coded(
                tamma_core::ErrorCode::InvalidParams,
                "POLICY.DIAL.OUT_OF_RANGE",
                format!("level {} is outside [{DIAL_MIN}, {DIAL_MAX}]", p.level),
            )
            .with_data(json!({"code": "POLICY.DIAL.OUT_OF_RANGE", "violation": code}))
        })?;
        let now = self.now();
        let record = self.tx(|tx| {
            let current = load_built_in_policy(tx)?;
            let mut next = current.clone();
            next.global_dial = level;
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
            ev(
                "POLICY.AUTONOMY.CHANGED",
                json!({
                    "value": next.global_dial,
                    "previous": current.global_dial,
                    "surface": PolicySurface::Tutorial.as_str(),
                    "policyGeneration": next.policy_generation,
                    "changedBy": principal,
                }),
            )
            .tag("policy", "autonomy")
            .emit(tx)?;
            let record = crate::tutorial::TutorialRecord {
                version: p.version,
                level,
                ticks: p.ticks.clone(),
                completed_at: now.clone(),
                completed_by: principal.to_owned(),
                synced_to_account: false,
            };
            crate::tutorial::store(tx, &record)?;
            ev(
                "POLICY.TUTORIAL.COMPLETED",
                json!({
                    "version": record.version,
                    "level": record.level,
                    "completedAt": record.completed_at,
                    "changedBy": principal,
                }),
            )
            .tag("policy", "tutorial")
            .emit(tx)?;
            Ok(record)
        })?;
        crate::tutorial::account_sync_hook(&record);
        // Wake-ups recorded while the tutorial was unfinished start now; schedules and limits
        // waits pick up on the next tick.
        if let Err(e) = self.redeliver_recorded_triggers() {
            tracing::warn!(error = %e, "starting held wake-ups failed");
        }
        Ok(json!({
            "value": level,
            "status": crate::tutorial::status_json(Some(&record)),
        }))
    }

    /// `governance.action_override.list`: active per-account action overrides (floor-clamped).
    pub fn governance_action_override_list(&self) -> Result<Value> {
        let overrides = self.read(load_action_overrides)?;
        Ok(json!({ "overrides": overrides_json(&overrides) }))
    }

    /// `governance.action_override.set`: set or clear a local level override for an action that
    /// declares `min_level` in the shipped matrix (currently only `orc.resolve.ambiguity`).
    /// Desktop only (see the daemon's governance gate).
    ///
    /// Enforces:
    /// - locked actions cannot be overridden (`POLICY.OVERRIDE.LOCKED`);
    /// - actions without a matrix `min_level` cannot be overridden locally
    ///   (`POLICY.OVERRIDE.NOT_ALLOWED`);
    /// - `level` must be in `[min_override_level(), 101]` (`POLICY.OVERRIDE.OUT_OF_RANGE` /
    ///   `POLICY.OVERRIDE.BELOW_MIN_LEVEL`);
    /// - lowering a shipped level-101 action to `<= 100` requires
    ///   `acknowledged = "always-ask-warning/1"` (`POLICY.OVERRIDE.ACK_REQUIRED`).
    ///
    /// Passing `level: null` or the action's shipped level clears the override.
    pub fn governance_action_override_set(&self, raw: Value, principal: &str) -> Result<Value> {
        #[derive(Debug, Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Params {
            action_id: String,
            #[serde(default)]
            level: Option<i64>,
            #[serde(default)]
            acknowledged: Option<String>,
        }
        let p: Params = parse(raw)?;
        let matrix = shipped_matrix();
        let Some(action) = matrix.resolve_action(&p.action_id) else {
            return Err(WorkflowError::coded(
                tamma_core::ErrorCode::InvalidParams,
                "POLICY.OVERRIDE.UNKNOWN_ACTION",
                format!("unknown action `{}`", p.action_id),
            )
            .with_data(json!({"code": "POLICY.OVERRIDE.UNKNOWN_ACTION"})));
        };
        if action.locked {
            return Err(WorkflowError::coded(
                tamma_core::ErrorCode::InvalidParams,
                "POLICY.OVERRIDE.LOCKED",
                format!("`{}` is locked and always asks", action.id),
            )
            .with_data(json!({"code": "POLICY.OVERRIDE.LOCKED", "action_id": action.id})));
        }
        if !is_locally_overridable(action) {
            return Err(WorkflowError::coded(
                tamma_core::ErrorCode::InvalidParams,
                "POLICY.OVERRIDE.NOT_ALLOWED",
                format!(
                    "`{}` uses its built-in level and cannot be overridden locally",
                    action.id
                ),
            )
            .with_data(json!({"code": "POLICY.OVERRIDE.NOT_ALLOWED", "action_id": action.id})));
        }
        let desired: Option<u8> = match p.level {
            None => None,
            Some(v) => {
                if !(1..=i64::from(ALWAYS_HUMAN)).contains(&v) {
                    return Err(WorkflowError::coded(
                        tamma_core::ErrorCode::InvalidParams,
                        "POLICY.OVERRIDE.OUT_OF_RANGE",
                        format!("override level {v} is outside [1, {ALWAYS_HUMAN}]"),
                    )
                    .with_data(json!({"code": "POLICY.OVERRIDE.OUT_OF_RANGE"})));
                }
                let lvl = u8::try_from(v).unwrap_or(ALWAYS_HUMAN);
                let min_allowed = action.min_override_level();
                if lvl < min_allowed {
                    return Err(WorkflowError::coded(
                        tamma_core::ErrorCode::InvalidParams,
                        "POLICY.OVERRIDE.BELOW_MIN_LEVEL",
                        format!(
                            "`{}` cannot be overridden below {min_allowed} (got {lvl})",
                            action.id
                        ),
                    )
                    .with_data(json!({
                        "code": "POLICY.OVERRIDE.BELOW_MIN_LEVEL",
                        "action_id": action.id,
                        "min_level": min_allowed,
                        "level": lvl,
                    })));
                }
                if action.level == ALWAYS_HUMAN
                    && lvl <= DIAL_MAX
                    && p.acknowledged.as_deref() != Some(ALWAYS_ASK_WARNING_ACK)
                {
                    return Err(WorkflowError::coded(
                        tamma_core::ErrorCode::InvalidParams,
                        "POLICY.OVERRIDE.ACK_REQUIRED",
                        format!(
                            "lowering `{}` from always-ask requires acknowledging `{ALWAYS_ASK_WARNING_ACK}`",
                            action.id
                        ),
                    )
                    .with_data(json!({
                        "code": "POLICY.OVERRIDE.ACK_REQUIRED",
                        "action_id": action.id,
                        "acknowledge": ALWAYS_ASK_WARNING_ACK,
                    })));
                }
                (lvl != action.level).then_some(lvl)
            }
        };
        let now = self.now();
        self.tx(|tx| {
            let mut raw_map = load_raw_action_overrides(tx)?;
            let prev = raw_map
                .get(&action.id)
                .map(|e| e.level.clamp(action.min_override_level(), ALWAYS_HUMAN))
                .unwrap_or(action.level);
            // Keep only locally overridable canonical actions (dropping any disallowed keys).
            raw_map.retain(|k, _| {
                k == &action.id
                    || matrix
                        .resolve_action(k)
                        .is_some_and(|a| is_locally_overridable(a) && a.id != action.id)
            });
            let (effective, source) = match desired {
                Some(lvl) => {
                    raw_map.insert(
                        action.id.clone(),
                        StoredActionOverride {
                            level: lvl,
                            acknowledged: p.acknowledged.clone(),
                            set_at: Some(now.clone()),
                            set_by: Some(principal.to_owned()),
                        },
                    );
                    (lvl, LevelSource::Override)
                }
                None => {
                    raw_map.remove(&action.id);
                    (action.level, LevelSource::Shipped)
                }
            };
            tx.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                params![ACTION_OVERRIDES_META_KEY, serde_json::to_string(&raw_map)?],
            )?;
            let mut payload = json!({
                "actionId": action.id,
                "level": effective,
                "previousLevel": prev,
                "shippedLevel": action.level,
                "source": source,
                "changedBy": principal,
            });
            if let Some(ack) = p.acknowledged.as_deref().filter(|_| desired.is_some()) {
                payload["acknowledged"] = json!(ack);
            }
            ev("POLICY.ACTION_OVERRIDE.CHANGED", payload)
                .tag("policy", "autonomy")
                .emit(tx)?;
            let active = load_action_overrides(tx)?;
            Ok(json!({
                "action_id": action.id,
                "level": effective,
                "shipped_level": action.level,
                "min_level": action.min_level,
                "source": source,
                "overrides": overrides_json(&active),
            }))
        })
    }

    /// `governance.policy.check`: explainable, side-effect-free routing decision.
    pub fn governance_policy_check(&self, raw: Value) -> Result<Value> {
        let p: CheckParams = parse(raw)?;
        // A what-if check shows what the level would do once automation is on.
        let (mut policy, resolver, tutorial_done) = self.read(|c| {
            let pol = if p.dial.is_some() {
                load_built_in_policy(c)?
            } else {
                load_policy(c)?
            };
            let res = load_overrides_resolver(c)?;
            let done = crate::tutorial::automation_allowed(c)?;
            Ok((pol, res, done))
        })?;
        if let Some(d) = p.dial {
            policy.global_dial = validate_dial(d).map_err(|_| {
                WorkflowError::invalid(format!("dial {d} is outside [{DIAL_MIN}, {DIAL_MAX}]"))
            })?;
        }
        let eff_resolver: &dyn LevelResolver = if p.dial.is_some() {
            &resolver
        } else {
            tutorial_gated_resolver(tutorial_done, &resolver)
        };
        let r = resolve_threshold_with(
            shipped_catalog(),
            &policy,
            &p.action_key,
            policy.global_dial,
            eff_resolver,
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

    #[test]
    fn dial_floor_persists_between_turns_across_restart_and_clears_when_raised() {
        let dir = tempfile::tempdir().unwrap();
        let db_dir = dir.path().join("workflows");
        crate::tutorial::testing::seed_finished(&db_dir).unwrap();
        let open_wf = || {
            let cfg = crate::WorkflowsConfig::new(
                db_dir.clone(),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            );
            Workflows::open(cfg, crate::events::null_sink()).unwrap()
        };

        let wf = open_wf();
        // Start at dial 80 and insert open workflow rows (pending + running, no active turn).
        wf.governance_dial_set(json!({"value": 80}), "desktop")
            .unwrap();
        wf.tx(|tx| {
            for (wf_id, st) in [("wf-open", "running"), ("wf-pending", "pending")] {
                tx.execute(
                    "INSERT INTO workflows (
                        workflow_id, definition_id, definition_version, issue_id, project_id,
                        correlation_id, status, stage_index, generation, dry_run,
                        params, graph, accepted, outputs, created_at, updated_at
                    ) VALUES (
                        ?1, 'adl.issue-to-pr', 1, 'ISSUE-1', 'proj-1',
                        'corr-1', ?2, 0, 1, 0,
                        '{}', '[]', '{}', '{}', '2026-12-29T00:00:00.000Z', '2026-12-29T00:00:00.000Z'
                    )",
                    params![wf_id, st],
                )?;
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(wf.lowered_dial_for("wf-open").unwrap(), None);
        assert_eq!(wf.lowered_dial_for("wf-pending").unwrap(), None);

        // 1) Lower dial between turns (80 -> 20): open and pending workflows record floor 20.
        wf.governance_dial_set(json!({"value": 20}), "desktop")
            .unwrap();
        assert_eq!(wf.lowered_dial_for("wf-open").unwrap(), Some(20));
        assert_eq!(wf.lowered_dial_for("wf-pending").unwrap(), Some(20));
        // A workflow that was not open when the dial decreased has no floor.
        assert_eq!(wf.lowered_dial_for("wf-started-later").unwrap(), None);

        // 2) Restart (drop and reopen from the same SQLite directory): floor persists.
        drop(wf);
        let wf = open_wf();
        assert_eq!(wf.effective_dial(), 20);
        assert_eq!(wf.lowered_dial_for("wf-open").unwrap(), Some(20));
        assert_eq!(wf.lowered_dial_for("wf-pending").unwrap(), Some(20));

        // 3) Raise dial partially (20 -> 30): floor updates to 30.
        wf.governance_dial_set(json!({"value": 30}), "desktop")
            .unwrap();
        assert_eq!(wf.lowered_dial_for("wf-open").unwrap(), Some(30));

        // 4) Raise dial to 60: floor updates to 60 (above writing work_level 40).
        wf.governance_dial_set(json!({"value": 60}), "desktop")
            .unwrap();
        assert_eq!(wf.lowered_dial_for("wf-open").unwrap(), Some(60));

        // Reopen again to confirm updated state persists.
        drop(wf);
        let wf = open_wf();
        assert_eq!(wf.lowered_dial_for("wf-open").unwrap(), Some(60));

        // 5) Once a workflow ends and the dial changes again, its row is pruned.
        wf.tx(|tx| {
            tx.execute(
                "UPDATE workflows SET status = 'completed' WHERE workflow_id = 'wf-open'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        wf.governance_dial_set(json!({"value": 70}), "desktop")
            .unwrap();
        assert_eq!(wf.lowered_dial_for("wf-open").unwrap(), None);
    }
}
