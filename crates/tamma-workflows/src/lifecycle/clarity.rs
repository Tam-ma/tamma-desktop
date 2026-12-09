//! P2: whether an issue is clear enough to plan.
//!
//! Jev reads the issue brief only in `full` context mode, as untrusted data. Acting, a
//! confident answer writes the ambiguity assessment in place of the analyst's turn; the
//! normal lifecycle then plans, opens a clarification, or escalates from it, exactly as it
//! would from the analyst's document. In `abstract` mode, or when Jev gives no usable answer
//! (an error, a timeout, low confidence or a failed check), the analyst's turn runs as today.
use super::{AgentOutput, DocumentTypeKey, StageCtx};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use tamma_decide::{
    point_context::PointContext, point_text, Answer, Candidate, ClarityState, DecisionEngine,
    DecisionMode, DecisionPoint, DecisionState, Question,
};

const QUESTION: &str = "clarity";
/// The analyst's threshold: above it, planning does not proceed.
const DOC_THRESHOLD: f64 = 0.5;

fn clarity_action(answers: &BTreeMap<String, Answer>) -> Option<Candidate> {
    let Answer::Choice {
        choice,
        probabilities,
        ..
    } = answers.get(QUESTION)?
    else {
        return None;
    };
    body(choice)?;
    Some(Candidate {
        action: choice.clone(),
        probability: *probabilities.get(choice)?,
    })
}

/// The ambiguity assessment for an action. Its text is written here, never taken from Jev or
/// from the issue.
fn body(action: &str) -> Option<Value> {
    Some(match action {
        "plan" => json!({"score": 0.0, "threshold": DOC_THRESHOLD, "ambiguities": [],
            "recommendation": "proceed"}),
        "clarify" => json!({"score": 0.75, "threshold": DOC_THRESHOLD, "ambiguities": [{
            "id": "clarity-gap", "kind": "requirement", "impact": "medium",
            "description": "What is missing or unclear in this issue before planning can start?"}],
            "recommendation": "clarify"}),
        "escalate" => json!({"score": 1.0, "threshold": DOC_THRESHOLD, "ambiguities": [{
            "id": "clarity-decision", "kind": "scope", "impact": "high",
            "description": "This issue needs a person's decision before planning can start."}],
            "recommendation": "escalate"}),
        _ => return None,
    })
}

/// The ambiguity assessment from Jev, when it acts confidently. `None` runs the analyst.
pub(super) fn assess(engine: &dyn DecisionEngine, ctx: &StageCtx) -> Option<AgentOutput> {
    let brief = crate::engine::brief_of(ctx.brief_extra.first()?)?;
    let has_findings = ctx
        .inputs
        .iter()
        .any(|d| d.envelope.document_type == DocumentTypeKey::Findings);
    let correlation = ctx
        .correlation_id
        .parse()
        .unwrap_or_else(|_| uuid::Uuid::now_v7());
    let action = decide(engine, brief, has_findings, correlation)?;
    let body = body(action)?;
    Some(AgentOutput {
        body: Some(body),
        provider: None,
        raw: String::new(),
        provider_instance_id: None,
        native_thread_id: None,
        // Decided by the decision layer, not a provider account.
        account_label: None,
        output_tokens: 0,
        models: Default::default(),
        reviewer_independence: None,
        reviewer_independence_basis: None,
        reviewer_independence_failed: false,
        reviewer_model_listed: None,
        failed_accounts: Vec::new(),
    })
}

/// Jev's confident P2 action for a brief (`plan`, `clarify` or `escalate`), or `None` (off,
/// abstract mode, nothing sendable, an error, low confidence): the model's own assessment runs.
/// Acting, it records that Jev's answer replaced the model's.
pub(crate) fn decide(
    engine: &dyn DecisionEngine,
    brief: &str,
    has_findings: bool,
    correlation: uuid::Uuid,
) -> Option<&'static str> {
    let mut point = DecisionPoint::new("P2");
    engine.configure(&mut point);
    if point.mode == DecisionMode::Off {
        return None;
    }
    if brief.trim().is_empty() {
        return None;
    }
    // Abstract mode, or nothing sendable (say the issue names a secret file): stay local.
    point.context = Some(PointContext::p2(engine.context_mode(None), brief)?);
    point.correlation_id = Some(correlation);
    point.questions.insert(
        QUESTION.into(),
        Question::Choice {
            instructions: point_text::P2_CLARITY.into(),
            criteria: point_text::P2_OPTIONS
                .map(|(id, text)| (id.into(), text.into()))
                .into(),
        },
    );
    point.map_action = Some(|_, answers| clarity_action(answers));
    let state = DecisionState::Clarity(ClarityState::of(brief, has_findings));
    let result = engine.evaluate(&point, &state);
    if point.mode != DecisionMode::Act
        || result.engine != "jev"
        || result.point_id != "P2"
        || result.fallback_reason.is_some()
    {
        return None;
    }
    let candidate = clarity_action(&result.answers)?;
    let threshold = point.thresholds.get(&candidate.action)?;
    if result.chosen_action != candidate.action
        || !(0.0..=1.0).contains(threshold)
        || candidate.probability < *threshold
    {
        return None;
    }
    let action = ["plan", "clarify", "escalate"]
        .into_iter()
        .find(|a| *a == candidate.action)?;
    // Acting, Jev's answer replaced the analyst's turn.
    engine.outcome_changed(correlation, &result.inputs_hash);
    Some(action)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::documents::validate_body;

    #[test]
    fn every_action_writes_a_valid_assessment() {
        for (n, (action, _)) in point_text::P2_OPTIONS.into_iter().enumerate() {
            let body = body(action).expect("body");
            let report = validate_body(
                DocumentTypeKey::AmbiguityAssessment,
                &body,
                &Default::default(),
            );
            assert!(report.ok, "row #{n}: {:?}", report.violations);
        }
        assert!(body("other").is_none());
    }
}
