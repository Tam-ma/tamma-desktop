//! Shared decision module interface and workflow governance adapters.
//!
//! Re-exports the pure, policy-free decision interface from [`tamma_decide::decision`]
//! (shared with `tamma-providers`) and provides SQLite outbox audit emission plus
//! adapters from the shipped [`crate::governance::ActionCatalog`] and
//! [`crate::governance::AutonomyPolicy`] to [`DecisionRequest`].

mod forks;

use std::collections::BTreeSet;

use rusqlite::Connection;
use tamma_decide::StageKind;

pub use tamma_decide::decision::{
    asks_person, decide_fork, fork_choice_label, ForkAsk, ForkFacts, ForkOutcome, ForkSource,
    WorkflowFork, CHOICE_ANSWER, CHOICE_ASK_PERSON, CHOICE_DECLINE, CHOICE_FIX, CHOICE_LARGE,
    CHOICE_MEDIUM, CHOICE_NORMAL, CHOICE_ONCE_MORE, CHOICE_QUIET, CHOICE_REPAIR, CHOICE_REPLAN,
    CHOICE_SMALL, CHOICE_SPLIT, CHOICE_STOP_AND_ASK, CHOICE_URGENT,
};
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

pub use forks::{ForkStep, FORK_RECEIPT_SCOPE};

use crate::documents::DocumentTypeKey;
use crate::error::Result;
use crate::events::ev;
use crate::governance::{
    shipped_catalog, shipped_matrix, ActionCatalog, AutonomyPolicy, Decision as GovernanceDecision,
    LevelSource, ResolvedThreshold, ThresholdSource,
};

/// Emits one [`AuditEvent`] under [`DECISION_MADE_EVENT`] into the workflow database
/// outbox inside the caller's active SQLite transaction.
///
/// The payload carries only abstract decision fields, the closed `reasonCode` / template,
/// and the plain `action_label` — never concrete text from [`LocalContext`].
pub fn emit_decision_audit(tx: &Connection, audit: &AuditEvent) -> Result<()> {
    emit_decision_audit_with_extra(tx, audit, &[])
}

/// Like [`emit_decision_audit`], attaching extra closed metadata fields (such as `step`,
/// `toolCall`, `actionKey`, `decisionMs`) to the `DECISION.AUDIT.MADE` payload.
pub fn emit_decision_audit_with_extra(
    tx: &Connection,
    audit: &AuditEvent,
    extra: &[(&str, serde_json::Value)],
) -> Result<()> {
    emit_decision_audit_with_extra_keyed(tx, audit, extra).map(drop)
}

/// Like [`emit_decision_audit_with_extra`], returning the outbox `event_key` UUID written inside
/// the caller's active transaction so the caller can stamp commit-time `decisionMs` before commit.
pub fn emit_decision_audit_with_extra_keyed(
    tx: &Connection,
    audit: &AuditEvent,
    extra: &[(&str, serde_json::Value)],
) -> Result<uuid::Uuid> {
    let mut payload = audit.to_payload();
    if let Some(obj) = payload.as_object_mut() {
        for (k, v) in extra {
            obj.insert((*k).to_owned(), v.clone());
        }
    }
    ev(DECISION_MADE_EVENT, payload)
        .tag("projectId", &audit.project_id)
        .tag("workflowId", &audit.run_id)
        .tag("decisionId", &audit.audit_id)
        .emit_keyed(tx)
}

/// Converts a catalog + policy lookup into an [`ActionEntry`], [`ActionCategory`], and v2 traits.
///
/// Resolves both v2 IDs and legacy v1 aliases through `action-matrix-v2.toml`.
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
    let mut traits = shipped_matrix()
        .action_by_id(&desc.key)
        .map(|a| a.traits.to_action_traits())
        .unwrap_or_else(|| traits_for_risk(&desc.risk));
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
    let mut abstract_view = if let Some(act) = shipped_matrix().resolve_action(&entry.action_id) {
        let src = if level == act.level {
            LevelSource::Shipped
        } else {
            LevelSource::Override
        };
        AbstractContext::from_matrix_action(act, level, src)
    } else {
        AbstractContext::new(&entry.action_id, category, level)
    };
    abstract_view.traits.extend(traits);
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
/// using the v2 `doc.accept.*` action and populating all §12 Jev abstract context fields.
pub fn acceptance_request(
    project_id: impl Into<String>,
    run_id: impl Into<String>,
    document_type: DocumentTypeKey,
    resolved: &ResolvedThreshold,
    document_id: impl Into<String>,
    revision: u32,
    stage_id: Option<&str>,
) -> DecisionRequest {
    acceptance_request_for(
        project_id,
        run_id,
        document_type,
        &document_type.action_key(),
        resolved,
        document_id,
        revision,
        stage_id,
    )
}

/// [`acceptance_request`] governed by `action_key` (its `resolved` policy) instead of the
/// document type's own acceptance action: a settle's accept, when it is the stricter.
#[allow(clippy::too_many_arguments)]
pub fn acceptance_request_for(
    project_id: impl Into<String>,
    run_id: impl Into<String>,
    document_type: DocumentTypeKey,
    action_key: &str,
    resolved: &ResolvedThreshold,
    document_id: impl Into<String>,
    revision: u32,
    stage_id: Option<&str>,
) -> DecisionRequest {
    let kind = if matches!(
        document_type,
        DocumentTypeKey::Plan | DocumentTypeKey::WorkBrief
    ) {
        DecisionKind::PlanAcceptance
    } else {
        DecisionKind::ReviewAcceptance
    };
    let legacy_key = action_key.to_owned();
    let matrix_action = shipped_matrix().resolve_action(&legacy_key);
    let action_id = matrix_action
        .map(|a| a.id.clone())
        .unwrap_or_else(|| legacy_key.clone());
    let label = matrix_action
        .map(|a| a.about.clone())
        .or_else(|| {
            shipped_catalog()
                .get(&legacy_key)
                .map(|d| d.description.clone())
        })
        .unwrap_or_else(|| format!("Accept {} document", document_type.name()));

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

    let level_source = match resolved.source {
        ThresholdSource::ActionOverride => LevelSource::Override,
        ThresholdSource::Shipped | ThresholdSource::AlwaysEscalateFloor => LevelSource::Shipped,
    };
    let mut abstract_view = if let Some(act) = matrix_action {
        AbstractContext::from_matrix_action(act, resolved.min_autonomy, level_source)
    } else {
        AbstractContext::new(
            &action_id,
            ActionCategory::ReviewAndAcceptance,
            resolved.min_autonomy,
        )
    };
    abstract_view.traits.insert(ActionTrait::Mutating);
    if resolved.always_escalate {
        abstract_view.traits.insert(ActionTrait::AlwaysHuman);
    }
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
    let canonical = shipped_matrix()
        .canonical_action_id(action_key)
        .unwrap_or(action_key);
    let kind = if canonical == "doc.accept.plan" {
        DecisionKind::PlanAcceptance
    } else {
        DecisionKind::ReviewAcceptance
    };
    let resolved = crate::policy::decide(tx, canonical)?;
    let label = shipped_catalog()
        .get(canonical)
        .map(|d| d.description.as_str())
        .unwrap_or("Accept document");
    let audit = AuditEvent::human_resolution(
        project_id,
        workflow_id,
        kind,
        canonical,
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
