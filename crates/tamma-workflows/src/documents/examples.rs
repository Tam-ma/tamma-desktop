//! Built-in valid and invalid examples for every document type.
//!
//! Embedded at compile time from the shared golden corpus in `packages/document-contracts`
//! (the SaaS-exported parity fixtures), so examples cannot drift from the contract. Used for
//! prompt contracts, registry drift gates and the deterministic scripted agent.

use std::collections::HashMap;
use std::sync::OnceLock;

use serde_json::Value;

use super::{DocumentTypeKey, ReferenceSets};

macro_rules! fixture {
    ($path:literal) => {
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../packages/document-contracts/fixtures/",
            $path
        ))
    };
}

/// A Desktop-only kind's fixture (`crates/tamma-workflows/fixtures/documents`).
macro_rules! desktop_fixture {
    ($path:literal) => {
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/fixtures/documents/",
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
        K::WorkBrief => "",
        K::Epic => desktop_fixture!("epic/valid/invoice-export.json"),
        K::Stories => desktop_fixture!("stories/valid/two-stories.json"),
        K::Nfr => desktop_fixture!("nfr/valid/invoice-export.json"),
        K::Components => desktop_fixture!("components/valid/invoice-export.json"),
    }
}

fn work_brief_example(for_prompt: bool) -> Value {
    use DocumentTypeKey as K;
    let plan = if for_prompt {
        input(raw_prompt(K::Plan))
    } else {
        input(raw_valid(K::Plan))
    };
    let mut test_spec = input(raw_valid(K::TestSpec));
    if let Some(cases) = test_spec["cases"].as_array_mut() {
        let task_ids: Vec<String> = plan["tasks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t["id"].as_str().map(str::to_owned))
            .collect();
        for (i, case) in cases.iter_mut().enumerate() {
            if let Some(id) = task_ids.get(i).or_else(|| task_ids.first()) {
                case["taskId"] = Value::String(id.clone());
            }
        }
    }
    serde_json::json!({
        "findings": input(raw_valid(K::Findings)),
        "ambiguity": input(raw_valid(K::AmbiguityAssessment)),
        "plan": plan,
        "testSpec": test_spec,
    })
}

/// The example a prompt shows, where it is fuller than [`raw_valid`]: it must pass every check
/// the step producing it runs, not only the body contract. A design brief has the sections
/// `ux_design::validate_brief` requires; a plan names a test for each acceptance criterion.
fn raw_prompt(key: DocumentTypeKey) -> &'static str {
    use DocumentTypeKey as K;
    match key {
        K::Plan => fixture!("plan/valid/acceptance-tests.json"),
        K::UxSpec => fixture!("ux-spec/valid/design-brief.json"),
        _ => raw_valid(key),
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
        K::WorkBrief => "",
        K::Epic => desktop_fixture!("epic/invalid/scope-overlap.json"),
        K::Stories => desktop_fixture!("stories/invalid/unresolved-dependency.json"),
        K::Nfr => desktop_fixture!("nfr/invalid/duplicate-id.json"),
        K::Components => desktop_fixture!("components/invalid/unresolved-dependency.json"),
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
    if key == DocumentTypeKey::WorkBrief {
        return work_brief_example(false);
    }
    input(raw_valid(key))
}

/// What a prompt marks an example's text with.
pub const EXAMPLE_MARK: &str = "(example) ";

/// The example body a prompt shows for `key`: [`valid_example`] with [`EXAMPLE_MARK`] before
/// every string that keeps the body valid with it. It still passes every check, and a reply
/// that copies it is told apart from one written for the task (`DOCUMENT.EXAMPLE_COPIED`)
/// without rejecting the plain example the scripted agents reply with.
pub fn prompt_example(key: DocumentTypeKey) -> &'static Value {
    static MARKED: OnceLock<HashMap<DocumentTypeKey, Value>> = OnceLock::new();
    &MARKED.get_or_init(|| {
        DocumentTypeKey::ALL
            .iter()
            .map(|k| (*k, marked(*k)))
            .collect()
    })[&key]
}

fn marked(key: DocumentTypeKey) -> Value {
    let plain = if key == DocumentTypeKey::WorkBrief {
        work_brief_example(true)
    } else {
        input(raw_prompt(key))
    };
    let mut body = plain.clone();
    // Puts `changed` at `at` when the body stays valid with it; says whether it did.
    let try_change = |body: &mut Value, at: &str, changed: Value| {
        let slot = body
            .pointer_mut(at)
            .expect("the pointer was read from this body");
        let plain = std::mem::replace(slot, changed);
        let valid = super::body_violations(key, body, &ReferenceSets::default()).is_empty();
        if !valid {
            *body
                .pointer_mut(at)
                .expect("the pointer was read from this body") = plain;
        }
        valid
    };
    let mut strings = Vec::new();
    leaf_pointers(&body, String::new(), &mut strings, &Value::is_string);
    for at in strings
        .into_iter()
        .filter(|at| !names_project_part(key, at))
    {
        let text = body
            .pointer(&at)
            .and_then(Value::as_str)
            .unwrap_or_default();
        let marked = Value::String(format!("{EXAMPLE_MARK}{text}"));
        try_change(&mut body, &at, marked);
    }
    // No free text takes the mark (a sprint plan is ids and hours): one count moves by one,
    // so a copy is still told apart.
    if body == plain {
        let mut counts = Vec::new();
        leaf_pointers(&body, String::new(), &mut counts, &Value::is_u64);
        for at in counts {
            let n = body
                .pointer(&at)
                .and_then(Value::as_u64)
                .unwrap_or_default();
            if try_change(&mut body, &at, Value::from(n + 1)) {
                break;
            }
        }
    }
    body
}

/// Whether the string at `at` names something the project must already have: a design brief's
/// cited files, tokens and components, and the components a screen reuses, are checked against
/// the project's files, so a mark would leave them ungrounded.
fn names_project_part(key: DocumentTypeKey, at: &str) -> bool {
    if key != DocumentTypeKey::UxSpec {
        return false;
    }
    // `/screens/<i>/components/<j>`: a reused component's name, not a new one's fields.
    let parts: Vec<&str> = at.split('/').collect();
    let reused_component = parts.len() == 5 && parts[1] == "screens" && parts[3] == "components";
    (at.starts_with("/designSystem/") && at != "/designSystem/summary") || reused_component
}

/// The JSON pointer of every leaf of `v` that `pick` takes, in document order.
fn leaf_pointers(v: &Value, at: String, out: &mut Vec<String>, pick: &dyn Fn(&Value) -> bool) {
    match v {
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                leaf_pointers(item, format!("{at}/{i}"), out, pick);
            }
        }
        Value::Object(map) => {
            for (k, item) in map {
                let k = k.replace('~', "~0").replace('/', "~1");
                leaf_pointers(item, format!("{at}/{k}"), out, pick);
            }
        }
        leaf if pick(leaf) => out.push(at),
        _ => {}
    }
}

/// An invalid example body for `key` with the violation code it must produce.
pub fn invalid_example(key: DocumentTypeKey) -> (Value, String) {
    if key == DocumentTypeKey::WorkBrief {
        let mut body = work_brief_example(false);
        body["testSpec"]["cases"][0]["taskId"] = Value::String("UNKNOWN-TASK".into());
        return (body, "TEST_SPEC.UNKNOWN_TASK".into());
    }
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
    use crate::documents::validate_body;

    /// Every type's prompt example differs from the plain example, passes every check but the
    /// copy check, and is sent back for repair when a reply copies it.
    #[test]
    fn a_reply_that_copies_the_prompt_example_is_sent_back() {
        for k in DocumentTypeKey::ALL {
            let shown = prompt_example(*k);
            assert_ne!(shown, &valid_example(*k), "{k}: nothing marked");
            // Free text carries the mark wherever a type has any that takes it; a sprint plan,
            // ids and hours only, has one count moved instead.
            let marked = shown.to_string().contains(EXAMPLE_MARK);
            assert_eq!(marked, *k != DocumentTypeKey::SprintPlan, "{k}");
            assert!(
                crate::documents::body_violations(*k, shown, &ReferenceSets::default()).is_empty(),
                "{k}"
            );
            let report = validate_body(*k, shown, &ReferenceSets::default());
            let codes: Vec<(&str, bool)> = report
                .violations
                .iter()
                .map(|v| (v.code.as_str(), v.repairable))
                .collect();
            assert_eq!(codes, vec![("DOCUMENT.EXAMPLE_COPIED", true)], "{k}");
            // The plain example the scripted agents reply with still passes.
            let plain = validate_body(*k, &valid_example(*k), &ReferenceSets::default());
            assert!(plain.violations.is_empty(), "{k}: {:?}", plain.violations);
        }
    }

    /// Each prompt example passes every check the step producing it runs, not only the body
    /// contract: a design brief passes `validate_brief` in a project holding the files it
    /// cites, and a plan passes the acceptance check against requirements with the criteria
    /// it names (v0.1.46: the shown brief broke 38 brief rules, the plan had no
    /// acceptanceTests).
    #[test]
    fn every_prompt_example_passes_the_checks_its_step_runs() {
        let project = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(project.path().join("public")).unwrap();
        std::fs::write(
            project.path().join("public/index.html"),
            "<main class=\"inbox\"><ul id=\"rows\"></ul></main>\n",
        )
        .unwrap();
        std::fs::write(
            project.path().join("public/styles.css"),
            ".inbox { padding: 16px; }\n#rows { margin: 0; }\n",
        )
        .unwrap();
        let brief = prompt_example(DocumentTypeKey::UxSpec);
        let report = crate::ux_design::validate_brief(brief, Some(project.path()));
        assert!(report.violations.is_empty(), "{:?}", report.violations);

        let plan = prompt_example(DocumentTypeKey::Plan);
        let criteria: Vec<String> = plan["acceptanceTests"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                format!(
                    "- {}: what the test checks.",
                    e["criterion"].as_str().unwrap()
                )
            })
            .collect();
        assert!(!criteria.is_empty());
        let requirements = format!("## Acceptance criteria\n{}\n", criteria.join("\n"));
        assert_eq!(
            crate::done_gates::plan_acceptance_violations(&requirements, plan),
            Vec::new()
        );
    }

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
