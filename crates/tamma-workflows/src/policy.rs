//! D4-5 governance service: the persisted autonomy policy, `governance.dial.*` and
//! `governance.policy.check`.
//!
//! The policy is one row (`policy.id = 1`) holding an [`AutonomyPolicy`] snapshot. Every change
//! bumps `policyGeneration` (CAS with `expected_generation`), commits with its
//! `POLICY.AUTONOMY.CHANGED` event, and is validated by the same sweep the contracts define.
//! Shipped AlwaysHuman floors are re-imposed on every write, so no client can remove them.

use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::docs::parse;
use crate::documents::DocumentTypeKey;
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::governance::{
    resolve_document_acceptance, resolve_threshold, shipped_catalog, validate_dial,
    validate_policy, AutonomyPolicy, Decision, DocumentOverride, ResolvedThreshold, ALWAYS_HUMAN,
    DIAL_MAX, DIAL_MIN,
};
use crate::service::{receipt_lookup, receipt_store, Workflows};

/// The current policy (the shipped default until the first write).
pub(crate) fn load_policy(conn: &Connection) -> Result<AutonomyPolicy> {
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

fn store_policy(conn: &Connection, p: &AutonomyPolicy, now: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO policy (id, body, updated_at) VALUES (1, ?1, ?2)
         ON CONFLICT (id) DO UPDATE SET body = excluded.body, updated_at = excluded.updated_at",
        params![serde_json::to_string(p)?, now],
    )?;
    Ok(())
}

/// Routing decision for `action_key` under the current policy (`document-type:*` keys use the
/// per-document dial / acceptor override).
pub(crate) fn decide(conn: &Connection, action_key: &str) -> Result<ResolvedThreshold> {
    let policy = load_policy(conn)?;
    if let Some(wire) = action_key.strip_prefix("document-type:") {
        if let Ok(key) = DocumentTypeKey::parse(wire) {
            return Ok(resolve_document_acceptance(shipped_catalog(), &policy, key).0);
        }
    }
    Ok(resolve_threshold(
        shipped_catalog(),
        &policy,
        action_key,
        policy.global_dial,
    ))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DialSetParams {
    #[serde(default)]
    surface: Option<String>,
    #[serde(default)]
    value: Option<i64>,
    /// Replaces the per-document override set when present.
    #[serde(default)]
    document_overrides: Option<Vec<DocumentOverride>>,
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

fn resolved_json(r: &ResolvedThreshold, override_row: Option<&DocumentOverride>) -> Value {
    let mut v = serde_json::to_value(r).unwrap_or(Value::Null);
    v["explanation"] = json!(explain(r));
    if let Some(o) = override_row {
        v["document_override"] = serde_json::to_value(o).unwrap_or(Value::Null);
    }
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

impl Workflows {
    /// `governance.dial.get`.
    pub fn governance_dial_get(&self) -> Result<Value> {
        let policy = self.read(load_policy)?;
        Ok(json!({
            "value": policy.global_dial,
            "min": DIAL_MIN,
            "max": DIAL_MAX,
            "policy_generation": policy.policy_generation,
            "policy": policy,
            "catalog_version": shipped_catalog().catalog_version,
        }))
    }

    /// `governance.dial.set`: a local human's policy write (Task View / settings). Values
    /// outside 70–100 are rejected with the contract code, never clamped.
    pub fn governance_dial_set(&self, raw: Value, principal: &str) -> Result<Value> {
        let normalized = raw.clone();
        let p: DialSetParams = parse(raw)?;
        if p.value.is_none() && p.document_overrides.is_none() {
            return Err(WorkflowError::invalid(
                "pass `value` and/or `document_overrides`",
            ));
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
            if let Some(overrides) = &p.document_overrides {
                next.document_overrides = overrides.clone();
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
                "surface": p.surface.as_deref().unwrap_or("desktop"),
                "policyGeneration": next.policy_generation,
                "documentOverrides": next.document_overrides.len(),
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

    /// `governance.policy.check`: explainable, side-effect-free routing decision.
    pub fn governance_policy_check(&self, raw: Value) -> Result<Value> {
        let p: CheckParams = parse(raw)?;
        let mut policy = self.read(load_policy)?;
        if let Some(d) = p.dial {
            policy.global_dial = validate_dial(d).map_err(|_| {
                WorkflowError::invalid(format!("dial {d} is outside [{DIAL_MIN}, {DIAL_MAX}]"))
            })?;
            for o in &mut policy.document_overrides {
                o.autonomy = None;
            }
        }
        if let Some(wire) = p.action_key.strip_prefix("document-type:") {
            if let Ok(key) = DocumentTypeKey::parse(wire) {
                let (r, ov) = resolve_document_acceptance(shipped_catalog(), &policy, key);
                return Ok(resolved_json(&r, ov.as_ref()));
            }
        }
        let r = resolve_threshold(
            shipped_catalog(),
            &policy,
            &p.action_key,
            policy.global_dial,
        );
        Ok(resolved_json(&r, None))
    }
}
