//! The steps Tamma AI's flows hand out and what a complete report of each one carries:
//! `contracts/server-steps.v1.json`, which the server's own tests read too. The mock server
//! hands these steps out, so a change on either side fails a test.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use serde::Deserialize;

use crate::protocol::{ExactCall, Role, StepReceipt};

/// The shared file.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerSteps {
    pub schema: String,
    pub flows: Vec<FlowSteps>,
}

/// One flow as it runs for an app that declares `capabilities`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FlowSteps {
    pub flow: String,
    pub capabilities: Vec<String>,
    /// The flows a stage of this one starts.
    #[serde(default)]
    pub children: Vec<ChildFlow>,
    pub steps: Vec<ServerStep>,
    /// What the flow may ask a person.
    pub questions: Vec<FlowQuestion>,
}

/// A question the flow asks at any of `stages`. The order of `choices` says nothing.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FlowQuestion {
    pub stages: Vec<String>,
    pub kind: String,
    pub reason_code: String,
    pub choices: Vec<String>,
}

/// A flow started at `stage`, and the stage it begins at itself.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChildFlow {
    pub stage: String,
    pub flow: String,
    pub begins_at: String,
}

/// One step, a complete report of it, and the parts (JSON pointers) it is not complete without.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerStep {
    pub stage: String,
    pub protocol: String,
    pub role: Role,
    pub calls: Vec<ExactCall>,
    #[serde(default)]
    pub reads_stages: Vec<String>,
    pub report: serde_json::Value,
    pub needs: Vec<String>,
}

impl ServerStep {
    /// The complete report as Desktop's own type.
    pub fn receipt(&self) -> StepReceipt {
        serde_json::from_value(self.report.clone()).expect("the shared report parses")
    }
}

/// The shared file, read once.
pub fn server_steps() -> &'static ServerSteps {
    static FILE: OnceLock<ServerSteps> = OnceLock::new();
    FILE.get_or_init(|| {
        serde_json::from_str(include_str!("../contracts/server-steps.v1.json"))
            .expect("the shared step file parses")
    })
}

/// A flow's step at `stage`, or `None` when the server has none there.
pub fn server_step(flow: &str, stage: &str) -> Option<&'static ServerStep> {
    server_steps()
        .flows
        .iter()
        .find(|f| f.flow == flow)?
        .steps
        .iter()
        .find(|s| s.stage == stage)
}

/// Whether the flow asks this question with exactly these choices, in any order.
pub fn server_asks(flow: &str, stage: &str, kind: &str, reason: &str, choices: &[&str]) -> bool {
    let asked: BTreeSet<&str> = choices.iter().copied().collect();
    server_steps()
        .flows
        .iter()
        .filter(|f| f.flow == flow)
        .flat_map(|f| &f.questions)
        .any(|q| {
            q.kind == kind
                && q.reason_code == reason
                && q.stages.iter().any(|s| s == stage)
                && q.choices
                    .iter()
                    .map(String::as_str)
                    .collect::<BTreeSet<_>>()
                    == asked
        })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn the_shared_steps_are_whole() {
        let file = server_steps();
        assert_eq!(file.schema, "tamma.server-steps.v1");
        let mut flows = HashSet::new();
        for f in &file.flows {
            assert!(flows.insert(&f.flow), "{} twice", f.flow);
            assert!(!f.capabilities.is_empty(), "{}", f.flow);
            let mut stages = HashSet::new();
            for s in &f.steps {
                let at = format!("{} {}", f.flow, s.stage);
                assert!(stages.insert(&s.stage), "{at} twice");
                assert_eq!(s.protocol, "v2", "{at}");
                for n in &s.needs {
                    assert!(s.report.pointer(n).is_some(), "{at} needs {n}");
                }
            }
            for q in &f.questions {
                let at = format!("{} {}", f.flow, q.reason_code);
                assert!(!q.stages.is_empty() && !q.kind.is_empty(), "{at}");
                let choices: HashSet<_> = q.choices.iter().collect();
                assert_eq!(choices.len(), q.choices.len(), "{at}");
                assert!(choices.len() > 1, "{at}");
            }
            for c in &f.children {
                assert!(server_step(&f.flow, &c.stage).is_some(), "{}", c.stage);
                assert!(server_step(&c.flow, &c.begins_at).is_some(), "{}", c.flow);
            }
        }
    }

    #[test]
    fn a_question_is_known_by_its_place_reason_and_choices() {
        let asks = |stage, reason, choices: &[&str]| {
            server_asks("desktop-coding", stage, "escalation", reason, choices)
        };
        assert!(asks("green", "needs_debug", &["retry", "abort"]));
        assert!(asks("green", "needs_debug", &["abort", "retry"]));
        assert!(!asks("green", "needs_debug", &["retry"]));
        assert!(!asks("design", "needs_debug", &["retry", "abort"]));
        assert!(!asks("green", "not_a_reason", &["retry", "abort"]));
    }

    /// A complete report leaves Desktop exactly as the file has it: no part is unknown to its
    /// types, refused by its checks, or dropped on the way out.
    #[test]
    fn a_complete_report_leaves_desktop_whole() {
        for f in &server_steps().flows {
            for s in &f.steps {
                let at = format!("{} {}", f.flow, s.stage);
                let mut r = s.receipt();
                assert!(r.debug.as_ref().is_none_or(|d| d.is_closed()), "{at}");
                assert!(r.coding.as_ref().is_none_or(|c| c.is_closed()), "{at}");
                if crate::triage::is_desktop_triage_stage(&s.stage) {
                    r = crate::triage::sanitize_desktop_triage_receipt(&s.stage, &r);
                }
                let sent = serde_json::to_value(&r).unwrap();
                for n in &s.needs {
                    assert_eq!(sent.pointer(n), s.report.pointer(n), "{at} {n}");
                }
                // An empty list of documents may be left out: it says the same.
                let without_empty = |mut v: serde_json::Value| {
                    if v["documents"] == serde_json::json!([]) {
                        v.as_object_mut().unwrap().remove("documents");
                    }
                    v
                };
                assert_eq!(without_empty(sent), without_empty(s.report.clone()), "{at}");
            }
        }
    }
}
