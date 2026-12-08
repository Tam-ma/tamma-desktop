//! Workflow forks as Jev Choices (#204), on the workflow database.
//!
//! [`Workflows::workflow_fork`] settles one fork the caller listed as a [`ForkAsk`]: only the
//! steps its hard caps allow, the step its normal rule takes, and closed facts. While "Let fast
//! decisions act" is off nothing is asked or recorded and the rule's step is taken, exactly as
//! before. While it is on, the fork goes through the shared decision module with
//! [`JevDecider`] outside any database transaction, and then, in one transaction:
//!
//! * the module's abstract audit goes out as `DECISION.AUDIT.MADE` (ids and closed codes only),
//! * the fork's outcome is stored as a receipt (`workflow.fork`, keyed by the caller's id-only
//!   key), so a fork asked again (a restart, or a stage that runs again after a person
//!   answered) takes the step it took the first time and never asks Jev twice.
//!
//! Jev's own call is recorded as the run's usage by [`tamma_decide::DecisionEngine::evaluate_in`].

use std::sync::Arc;

use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use tamma_decide::decision::{decide_fork, ForkAsk, ForkSource, JevDecider};

use super::emit_decision_audit;
use crate::error::Result;
use crate::service::{receipt_lookup, receipt_store, Workflows};

/// Receipt scope of a settled workflow fork.
pub const FORK_RECEIPT_SCOPE: &str = "workflow.fork";

/// The step a fork took.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForkStep {
    /// Always one of the fork's allowed steps.
    pub choice: &'static str,
    pub source: ForkSource,
}

impl ForkStep {
    /// True when Jev settled the fork (it may still have picked the rule's step); false when
    /// the normal rule did, so the caller's existing path runs unchanged.
    pub fn by_jev(&self) -> bool {
        self.source != ForkSource::Rule
    }
}

/// The step a stored receipt names. A step that is no longer allowed fails closed to the
/// rule's step, settled by the rule.
fn stored_step(ask: &ForkAsk, receipt: &Value) -> ForkStep {
    let Some(choice) = receipt["choice"]
        .as_str()
        .and_then(|c| ask.allowed.iter().copied().find(|a| *a == c))
    else {
        return ForkStep {
            choice: ask.rule,
            source: ForkSource::Rule,
        };
    };
    let source = match receipt["source"].as_str() {
        Some("jev") => ForkSource::Jev,
        Some("jev_asked_person") => ForkSource::JevAskedPerson,
        Some("jev_kept_rule") => ForkSource::JevKeptRule,
        _ => ForkSource::Rule,
    };
    ForkStep { choice, source }
}

impl Workflows {
    /// Settles one workflow fork (#204). `key` names this fork of this run by ids only (run id,
    /// generation, stage id, round); `project_id` and `run_id` go on the audit and the run's
    /// Jev usage.
    pub fn workflow_fork(
        &self,
        project_id: &str,
        run_id: &str,
        key: &str,
        ask: &ForkAsk,
    ) -> Result<ForkStep> {
        let rule = ForkStep {
            choice: ask.rule,
            source: ForkSource::Rule,
        };
        let decisions = self.cfg.ports.decisions.clone();
        if !decisions.decision_module_act_enabled() {
            return Ok(rule);
        }
        let prior = self.read(|c| {
            Ok(c.query_row(
                "SELECT response FROM receipts WHERE scope = ?1 AND command_id = ?2",
                rusqlite::params![FORK_RECEIPT_SCOPE, key],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
        })?;
        if let Some(raw) = prior {
            let receipt: Value = serde_json::from_str(&raw)?;
            return Ok(stored_step(ask, &receipt));
        }
        let dial = self.effective_dial();
        let outcome = decide_fork(
            ask,
            project_id,
            run_id,
            dial,
            Arc::new(JevDecider::from_engine(decisions)),
        );
        let receipt = outcome.receipt();
        self.tx(|tx| {
            let (digest, prior) =
                receipt_lookup(tx, FORK_RECEIPT_SCOPE, key, &json!({"fork": ask.fork}))?;
            if let Some(prior) = prior {
                return Ok(stored_step(ask, &prior));
            }
            emit_decision_audit(tx, &outcome.audit)?;
            receipt_store(tx, FORK_RECEIPT_SCOPE, key, &digest, &receipt)?;
            Ok(ForkStep {
                choice: outcome.choice,
                source: outcome.source,
            })
        })
    }
}
