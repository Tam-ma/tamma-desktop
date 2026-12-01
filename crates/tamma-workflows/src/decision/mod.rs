//! Shared decision module interface and workflow governance adapters.
//!
//! Re-exports the pure, policy-free decision interface from [`tamma_decide::decision`]
//! (shared with `tamma-providers`) and provides SQLite outbox audit emission plus
//! adapters from the shipped [`crate::governance::ActionCatalog`] and
//! [`crate::governance::AutonomyPolicy`] to [`DecisionRequest`].

use std::collections::BTreeSet;

use rusqlite::Connection;
use tamma_decide::StageKind;

pub use tamma_decide::decision::{
    forecast_planned_actions, AbstractContext, ActionCategory, ActionEntry, ActionRef, ActionTrait,
    AuditEvent, AuditSink, ChoiceId, ChoiceOption, ChoiceSet, CollectingAuditSink, Decider,
    DeciderKind, DeciderOutcome, Decision, DecisionCounts, DecisionKind, DecisionModule,
    DecisionOutcome, DecisionReason, DecisionRequest, FnAuditSink, JevDecider, LocalContext,
    NoopAuditSink, PlanForecast, PlanVerdict, PlannedAction, PlannedPause, ReasonCode,
    RulesDecider, ALWAYS_HUMAN, CHOICE_ACCEPT, CHOICE_ALLOW_ONCE, CHOICE_ALLOW_SESSION,
    CHOICE_DEBUG, CHOICE_DENY, CHOICE_DONE, CHOICE_NOT_FINISHED, CHOICE_REJECT,
    CHOICE_REQUEST_REVISION, CHOICE_RETRY, CHOICE_STOP_ESCALATE, CHOICE_SWITCH_AGENT,
    DECISION_MADE_EVENT, DEFAULT_ACT_CONFIDENCE, DIAL_MAX, DIAL_MIN,
};

use crate::documents::DocumentTypeKey;
use crate::error::Result;
use crate::events::ev;
use crate::governance::{
    shipped_catalog, ActionCatalog, AutonomyPolicy, Decision as GovernanceDecision,
    ResolvedThreshold,
};

/// Emits one [`AuditEvent`] under [`DECISION_MADE_EVENT`] into the workflow database
/// outbox inside the caller's active SQLite transaction.
///
/// The payload carries only abstract decision fields, the closed `reasonCode` / template,
/// and the plain `action_label` — never concrete text from [`LocalContext`].
pub fn emit_decision_audit(tx: &Connection, audit: &AuditEvent) -> Result<()> {
    ev(DECISION_MADE_EVENT, audit.to_payload())
        .tag("projectId", &audit.project_id)
        .tag("workflowId", &audit.run_id)
        .tag("decisionId", &audit.audit_id)
        .emit(tx)
}

/// Converts a catalog + policy lookup into an [`ActionEntry`] and [`ActionCategory`].
///
/// Unknown catalog keys produce an unknown [`ActionEntry`] (`level: None`), which
/// [`DecisionModule`] escalates deterministically.
pub fn action_entry_from_catalog(
    catalog: &ActionCatalog,
    policy: &AutonomyPolicy,
    action_key: &str,
    dial: u8,
) -> (ActionEntry, ActionCategory, BTreeSet<ActionTrait>) {
    let Some(desc) = catalog.get(action_key) else {
        let mut traits = BTreeSet::new();
        traits.insert(ActionTrait::UnknownAction);
        return (
            ActionEntry::unknown(action_key, "Unknown action"),
            ActionCategory::Other,
            traits,
        );
    };

    let resolved = crate::governance::resolve_threshold(catalog, policy, action_key, dial);
    let category = ActionCategory::from_group(&desc.group);
    let mut traits = traits_for_risk(&desc.risk);
    if resolved.always_escalate {
        traits.insert(ActionTrait::AlwaysHuman);
    }

    let force_human = resolved.decision != GovernanceDecision::Automated
        && resolved.min_autonomy <= resolved.dial
        && resolved.min_autonomy < ALWAYS_HUMAN;
    let force_reason = if resolved.decision == GovernanceDecision::Denied {
        Some(DecisionReason::new(ReasonCode::PolicyDisabled))
    } else if force_human {
        Some(DecisionReason::new(ReasonCode::PolicyHumanRequired))
    } else {
        None
    };

    let entry = ActionEntry::known(&desc.key, &desc.description, resolved.min_autonomy)
        .with_force_human(force_human, force_reason);
    (entry, category, traits)
}

/// Builds a previewable [`PlannedAction`] for a catalog action key under `policy` and `dial`.
pub fn planned_action_from_catalog(
    step: impl Into<String>,
    kind: DecisionKind,
    catalog: &ActionCatalog,
    policy: &AutonomyPolicy,
    action_key: &str,
    dial: u8,
) -> PlannedAction {
    let (entry, category, traits) = action_entry_from_catalog(catalog, policy, action_key, dial);
    let level = entry.level.unwrap_or(ALWAYS_HUMAN);
    let mut abstract_view = AbstractContext::new(&entry.action_id, category, level);
    abstract_view.traits = traits;
    PlannedAction::new(
        step,
        DecisionRequest {
            project_id: String::new(),
            run_id: String::new(),
            kind,
            action: ActionRef::from_entry(entry),
            concrete: LocalContext::default(),
            abstract_view,
            choices: ChoiceSet::for_kind(kind),
        },
    )
}

/// Builds a [`DecisionRequest`] for document acceptance routing (`route_acceptance`),
/// preserving today's exact [`ResolvedThreshold`] behaviour (including per-document
/// dial overrides, `Acceptor::Human`, disabled actions, and `ALWAYS_HUMAN` floors).
pub fn acceptance_request(
    project_id: impl Into<String>,
    run_id: impl Into<String>,
    document_type: DocumentTypeKey,
    resolved: &ResolvedThreshold,
    document_id: impl Into<String>,
    revision: u32,
    stage_id: Option<&str>,
) -> DecisionRequest {
    let kind = if document_type == DocumentTypeKey::Plan {
        DecisionKind::PlanAcceptance
    } else {
        DecisionKind::ReviewAcceptance
    };
    let action_id = document_type.action_key();
    let label = shipped_catalog()
        .get(&action_id)
        .map(|d| d.description.clone())
        .unwrap_or_else(|| format!("Accept {} document", document_type.name()));

    let mut traits = BTreeSet::new();
    traits.insert(ActionTrait::Mutating);
    if resolved.always_escalate {
        traits.insert(ActionTrait::AlwaysHuman);
    }

    let force_human = resolved.decision != GovernanceDecision::Automated
        && resolved.min_autonomy <= resolved.dial
        && resolved.min_autonomy < ALWAYS_HUMAN;
    let force_reason = if resolved.decision == GovernanceDecision::Denied {
        Some(DecisionReason::new(ReasonCode::PolicyDisabled))
    } else if force_human {
        Some(DecisionReason::new(ReasonCode::PolicyHumanRequired))
    } else {
        None
    };

    let entry = ActionEntry::known(&action_id, &label, resolved.min_autonomy)
        .with_force_human(force_human, force_reason);

    let mut abstract_view = AbstractContext::new(
        &action_id,
        ActionCategory::ReviewAndAcceptance,
        resolved.min_autonomy,
    );
    abstract_view.traits = traits;
    abstract_view.counts = DecisionCounts {
        actions: 1,
        revisions: u16::try_from(revision).unwrap_or(u16::MAX),
        ..Default::default()
    };
    abstract_view.stage = stage_id.map(StageKind::classify);

    DecisionRequest {
        project_id: project_id.into(),
        run_id: run_id.into(),
        kind,
        action: ActionRef::from_entry(entry),
        concrete: LocalContext {
            subject_id: Some(document_id.into()),
            baseline_choice: Some(ChoiceId::accept()),
            baseline_reason: Some(DecisionReason::within_dial(resolved.dial)),
            ..Default::default()
        },
        abstract_view,
        choices: ChoiceSet::for_kind(kind),
    }
}

/// Emits a human-resolution audit event when an operator resolves an acceptance task.
pub fn record_acceptance_human_resolution(
    tx: &Connection,
    project_id: &str,
    workflow_id: &str,
    action_key: &str,
    response: &str,
) -> Result<()> {
    let (choice, outcome) = match response {
        "accept" => (ChoiceId::accept(), DecisionOutcome::Proceed),
        "request_revision" => (ChoiceId::request_revision(), DecisionOutcome::Proceed),
        "reject" => (ChoiceId::reject(), DecisionOutcome::Refuse),
        _ => return Ok(()),
    };
    let kind = if action_key == "document-type:plan" {
        DecisionKind::PlanAcceptance
    } else {
        DecisionKind::ReviewAcceptance
    };
    let resolved = crate::policy::decide(tx, action_key)?;
    let label = shipped_catalog()
        .get(action_key)
        .map(|d| d.description.as_str())
        .unwrap_or("Accept document");
    let audit = AuditEvent::human_resolution(
        project_id,
        workflow_id,
        kind,
        action_key,
        label,
        resolved.min_autonomy,
        resolved.dial,
        outcome,
        choice,
    );
    emit_decision_audit(tx, &audit)
}

fn traits_for_risk(risk: &str) -> BTreeSet<ActionTrait> {
    let mut traits = BTreeSet::new();
    match risk {
        "read-only" => {
            traits.insert(ActionTrait::ReadOnly);
        }
        "mutating" => {
            traits.insert(ActionTrait::Mutating);
        }
        "command" => {
            traits.insert(ActionTrait::Command);
        }
        "destructive" => {
            traits.insert(ActionTrait::Destructive);
        }
        _ => {}
    }
    traits
}
