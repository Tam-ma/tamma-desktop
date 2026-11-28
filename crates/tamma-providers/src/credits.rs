//! Durable, idempotent reset-credit redemption ledger (D3-3 AC5).
//!
//! Redemption is only ever an explicit user command keyed by a client `command_id`. The ledger
//! guarantees:
//!
//! * retrying the same command returns the original result without re-dispatching;
//! * reusing a `command_id` with different parameters is rejected;
//! * a credit already redeemed (or with an uncertain in-flight attempt) is never dispatched
//!   again — uncertain attempts are reconciled from the next usage observation instead of a
//!   blind resend.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RedemptionStatus {
    Reset,
    NothingToReset,
    NoCredit,
    AlreadyRedeemed,
    /// Dispatched; the outcome is unknown until reconciled.
    Uncertain,
    /// Reconciliation showed the credit was not spent (a new command may retry).
    NotApplied,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Redemption {
    pub command_id: String,
    pub instance_id: String,
    pub credit_id: String,
    #[serde(default)]
    pub window_id: Option<String>,
    pub credential_generation: u64,
    pub status: RedemptionStatus,
    /// Whether the driver was actually called for this command.
    pub dispatched: bool,
    pub requested_at_ms: i64,
    #[serde(default)]
    pub resolved_at_ms: Option<i64>,
    #[serde(default)]
    pub detail: Option<String>,
}

impl Redemption {
    /// Whether this record blocks further dispatch of the same credit.
    pub fn blocks_credit(&self) -> bool {
        matches!(
            self.status,
            RedemptionStatus::Reset
                | RedemptionStatus::AlreadyRedeemed
                | RedemptionStatus::Uncertain
        ) && self.dispatched
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CreditLedger {
    pub by_command: BTreeMap<String, Redemption>,
}

impl CreditLedger {
    pub fn get(&self, command_id: &str) -> Option<&Redemption> {
        self.by_command.get(command_id)
    }

    /// The record currently blocking `(instance, credit)`, if any.
    pub fn blocking(&self, instance_fold: &str, credit_id: &str) -> Option<&Redemption> {
        self.by_command
            .values()
            .filter(|r| {
                r.instance_id.eq_ignore_ascii_case(instance_fold) && r.credit_id == credit_id
            })
            .find(|r| r.blocks_credit())
    }

    pub fn insert(&mut self, r: Redemption) {
        self.by_command.insert(r.command_id.clone(), r);
    }

    /// Reconciles uncertain attempts for an instance from a fresh credit listing.
    /// Returns the command ids that changed.
    pub fn reconcile(
        &mut self,
        instance_fold: &str,
        listed_credit_ids: &[String],
        now_ms: i64,
    ) -> Vec<String> {
        let mut changed = Vec::new();
        for r in self.by_command.values_mut() {
            if r.instance_id.eq_ignore_ascii_case(instance_fold)
                && r.status == RedemptionStatus::Uncertain
            {
                r.status = if listed_credit_ids.contains(&r.credit_id) {
                    RedemptionStatus::NotApplied
                } else if r.dispatched {
                    RedemptionStatus::Reset
                } else {
                    // A refused competitor: the credit was spent by the dispatched command.
                    RedemptionStatus::AlreadyRedeemed
                };
                r.resolved_at_ms = Some(now_ms);
                r.detail = Some("reconciled from usage observation".into());
                changed.push(r.command_id.clone());
            }
        }
        changed
    }
}
