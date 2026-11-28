//! Built-in valid and invalid examples for every document type.
//!
//! Embedded at compile time from the shared golden corpus in `packages/document-contracts`
//! (the SaaS-exported parity fixtures), so examples cannot drift from the contract. Used for
//! prompt contracts, registry drift gates and the deterministic scripted agent.

use serde_json::Value;

use super::DocumentTypeKey;

macro_rules! fixture {
    ($path:literal) => {
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../packages/document-contracts/fixtures/",
            $path
        ))
    };
}

fn raw_valid(key: DocumentTypeKey) -> &'static str {
    use DocumentTypeKey as K;
    match key {
        K::Findings => fixture!("findings/valid/ranked-with-evidence.json"),
        K::AmbiguityAssessment => fixture!("ambiguity-assessment/valid/below-threshold.json"),
        K::Clarification => fixture!("clarification/valid/resolved.json"),
        K::Decomposition => fixture!("decomposition/valid/dag.json"),
        K::Plan => fixture!("plan/valid/two-tasks.json"),
        K::Design => fixture!("design/valid/two-alternatives.json"),
        K::Review => fixture!("review/valid/request-changes.json"),
        K::TriageDecision => fixture!("triage-decision/valid/accept-bug.json"),
        K::Diagnosis => fixture!("diagnosis/valid/ranked-hypotheses.json"),
        K::TestSpec => fixture!("test-spec/valid/two-cases.json"),
        K::AcceptanceCriteria => fixture!("acceptance-criteria/valid/two-criteria.json"),
        K::BacklogOrdering => fixture!("backlog-ordering/valid/ordered.json"),
        K::SprintPlan => fixture!("sprint-plan/valid/within-capacity.json"),
        K::TestPlan => fixture!("test-plan/valid/criteria-and-risks.json"),
        K::ThreatModel => fixture!("threat-model/valid/mitigated-and-accepted.json"),
        K::UxSpec => fixture!("ux-spec/valid/inbox-flow.json"),
        K::Prose => fixture!("prose/valid/postmortem.json"),
    }
}

fn raw_invalid(key: DocumentTypeKey) -> &'static str {
    use DocumentTypeKey as K;
    match key {
        K::Findings => fixture!("findings/invalid/score-out-of-range.json"),
        K::AmbiguityAssessment => {
            fixture!("ambiguity-assessment/invalid/proceed-above-threshold.json")
        }
        K::Clarification => fixture!("clarification/invalid/answer-unknown-question.json"),
        K::Decomposition => fixture!("decomposition/invalid/dependency-cycle.json"),
        K::Plan => fixture!("plan/invalid/absolute-path.json"),
        K::Design => fixture!("design/invalid/missing-recommendation.json"),
        K::Review => fixture!("review/invalid/blocking-approved.json"),
        K::TriageDecision => fixture!("triage-decision/invalid/duplicate-without-ref.json"),
        K::Diagnosis => fixture!("diagnosis/invalid/affected-file-traversal.json"),
        K::TestSpec => fixture!("test-spec/invalid/duplicate-case.json"),
        K::AcceptanceCriteria => fixture!("acceptance-criteria/invalid/bad-id-form.json"),
        K::BacklogOrdering => fixture!("backlog-ordering/invalid/position-zero.json"),
        K::SprintPlan => fixture!("sprint-plan/invalid/assigned-twice.json"),
        K::TestPlan => fixture!("test-plan/invalid/unknown-method.json"),
        K::ThreatModel => fixture!("threat-model/invalid/unknown-stride.json"),
        K::UxSpec => fixture!("ux-spec/invalid/missing-error-state.json"),
        K::Prose => fixture!("prose/invalid/blank-body.json"),
    }
}

fn input(raw: &str) -> Value {
    serde_json::from_str::<Value>(raw)
        .ok()
        .and_then(|v| v.get("input").cloned())
        .unwrap_or(Value::Null)
}

/// A valid example body for `key`.
pub fn valid_example(key: DocumentTypeKey) -> Value {
    input(raw_valid(key))
}

/// An invalid example body for `key` with the violation code it must produce.
pub fn invalid_example(key: DocumentTypeKey) -> (Value, String) {
    let raw = raw_invalid(key);
    let code = serde_json::from_str::<Value>(raw)
        .ok()
        .and_then(|v| {
            v.pointer("/expect/code")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default();
    (input(raw), code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::documents::{validate_body, ReferenceSets};

    #[test]
    fn every_type_has_a_valid_and_an_invalid_example() {
        for k in DocumentTypeKey::ALL {
            let report = validate_body(*k, &valid_example(*k), &ReferenceSets::default());
            assert!(report.ok, "{k}: {:?}", report.violations);
            let (bad, code) = invalid_example(*k);
            assert!(!code.is_empty(), "{k}");
            let report = validate_body(*k, &bad, &ReferenceSets::default());
            assert!(
                report.violations.iter().any(|v| v.code == code),
                "{k}: expected {code}, got {:?}",
                report.violations
            );
        }
    }
}
