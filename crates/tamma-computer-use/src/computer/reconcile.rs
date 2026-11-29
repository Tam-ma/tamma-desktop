//! Replay and crash reconciliation over the durable audit history.
//!
//! Both functions are pure folds over recorded events: they never touch a desktop adapter,
//! so replay can never inject input. An action admitted without a recorded outcome may or may
//! not have reached the GUI; it is flagged *uncertain* and blocks new control until a human
//! reconciles it — it is never retried automatically.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One recorded event (type + payload).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct HistoryEvent {
    pub event_type: String,
    pub payload: Value,
}

/// An effect whose outcome is unknown.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct UncertainEffect {
    pub action_id: String,
    pub lease_id: String,
    pub window_id: u64,
    pub kind: String,
}

/// Reconciliation plan.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ReconcilePlan {
    /// Admitted, never settled and not yet flagged: emit `COMPUTER_USE.EFFECT.UNCERTAIN`.
    pub newly_uncertain: Vec<UncertainEffect>,
    /// Flagged (now or earlier) and not yet reconciled by a human.
    pub outstanding: Vec<UncertainEffect>,
}

fn s(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or_default().to_owned()
}

fn effect(payload: &Value) -> UncertainEffect {
    UncertainEffect {
        action_id: s(payload, "action_id"),
        lease_id: s(payload, "lease_id"),
        window_id: payload["window_id"].as_u64().unwrap_or(0),
        kind: s(payload, "kind"),
    }
}

/// Folds `COMPUTER_USE.*` history into a reconciliation plan.
pub fn plan(events: &[HistoryEvent]) -> ReconcilePlan {
    let mut admitted: BTreeMap<String, UncertainEffect> = BTreeMap::new();
    let mut settled = BTreeSet::new();
    let mut flagged: BTreeMap<String, UncertainEffect> = BTreeMap::new();
    let mut reconciled = BTreeSet::new();
    for e in events {
        let id = s(&e.payload, "action_id");
        if id.is_empty() {
            continue;
        }
        match e.event_type.as_str() {
            "COMPUTER_USE.ACTION.ADMITTED" => {
                admitted.insert(id, effect(&e.payload));
            }
            "COMPUTER_USE.ACTION.COMPLETED"
            | "COMPUTER_USE.ACTION.FAILED"
            | "COMPUTER_USE.ACTION.DENIED" => {
                settled.insert(id);
            }
            "COMPUTER_USE.EFFECT.UNCERTAIN" => {
                flagged.insert(id, effect(&e.payload));
            }
            "COMPUTER_USE.EFFECT.RECONCILED" => {
                reconciled.insert(id);
            }
            _ => {}
        }
    }
    let newly: Vec<UncertainEffect> = admitted
        .into_iter()
        .filter(|(id, _)| !settled.contains(id) && !flagged.contains_key(id))
        .map(|(_, e)| e)
        .collect();
    let mut outstanding: Vec<UncertainEffect> = flagged
        .into_iter()
        .filter(|(id, _)| !reconciled.contains(id))
        .map(|(_, e)| e)
        .chain(
            newly
                .iter()
                .filter(|e| !reconciled.contains(&e.action_id))
                .cloned(),
        )
        .collect();
    outstanding.sort();
    outstanding.dedup();
    ReconcilePlan {
        newly_uncertain: newly,
        outstanding,
    }
}

/// Replay summary: what history says happened. `injected` is always zero by construction.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ReplayReport {
    pub events: usize,
    pub leases_granted: usize,
    pub actions_admitted: usize,
    pub actions_completed: usize,
    pub actions_denied: usize,
    pub kill_switches: usize,
    pub pauses: usize,
    pub uncertain: usize,
    pub injected: usize,
}

/// Reconstructs a read-only view of computer-use history. Never dispatches anything.
pub fn replay(events: &[HistoryEvent]) -> ReplayReport {
    let mut r = ReplayReport {
        events: events.len(),
        ..ReplayReport::default()
    };
    for e in events {
        match e.event_type.as_str() {
            "COMPUTER_USE.LEASE.GRANTED" => r.leases_granted += 1,
            "COMPUTER_USE.ACTION.ADMITTED" => r.actions_admitted += 1,
            "COMPUTER_USE.ACTION.COMPLETED" => r.actions_completed += 1,
            "COMPUTER_USE.ACTION.DENIED" => r.actions_denied += 1,
            "COMPUTER_USE.KILL_SWITCH.ACTIVATED" => r.kill_switches += 1,
            "COMPUTER_USE.LEASE.PAUSED" => r.pauses += 1,
            _ => {}
        }
    }
    r.uncertain = plan(events).outstanding.len();
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ev(t: &str, id: &str) -> HistoryEvent {
        HistoryEvent {
            event_type: t.into(),
            payload: json!({"action_id": id, "lease_id": "l", "window_id": 7, "kind": "press"}),
        }
    }

    #[test]
    fn admitted_without_outcome_is_uncertain_once() {
        let mut h = vec![
            ev("COMPUTER_USE.ACTION.ADMITTED", "a1"),
            ev("COMPUTER_USE.ACTION.COMPLETED", "a1"),
            ev("COMPUTER_USE.ACTION.ADMITTED", "a2"),
        ];
        let p = plan(&h);
        assert_eq!(p.newly_uncertain.len(), 1);
        assert_eq!(p.newly_uncertain[0].action_id, "a2");
        h.push(ev("COMPUTER_USE.EFFECT.UNCERTAIN", "a2"));
        let p = plan(&h);
        assert!(p.newly_uncertain.is_empty());
        assert_eq!(p.outstanding.len(), 1);
        h.push(ev("COMPUTER_USE.EFFECT.RECONCILED", "a2"));
        assert!(plan(&h).outstanding.is_empty());
        assert_eq!(replay(&h).injected, 0);
    }
}
