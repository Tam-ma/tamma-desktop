//! `desktop-debug` and `desktop-coding`: the server holds each flow's policy; every stage runs
//! on this computer. Every call but cancel needs Tamma AI on (see
//! [`BrainService::check_can_run`]). The calls carry only opaque ids, closed values, counts and
//! document digests: never the request, the bug report, the hypotheses, the evidence or the code
//! (a start's issue is a fixed title and the task's kind labels only).

use serde::{Deserialize, Serialize};

use crate::error::{BrainClientError, BrainResult};
use crate::protocol::{
    ActiveRunsRequest, ActiveRunsResponse, AnsweredBy, CancelRunRequest, DocumentSummary,
    IssueContext, NextStepRequest, NextStepResponse, RespondRequest, RunContext, StartRunRequest,
    StartRunResponse, PROTOCOL_VERSION_V2,
};
use crate::service::BrainService;
use crate::triage::ALLOWED_KINDS;

/// The server workflow that hunts a bug whose cause is unknown.
pub const DESKTOP_DEBUG_WORKFLOW_ID: &str = "desktop-debug";
/// The server workflow that writes one task test-first.
pub const DESKTOP_CODING_WORKFLOW_ID: &str = "desktop-coding";
/// The issue title a debug start sends (the request itself stays here).
pub const DEBUG_REQUEST_TITLE: &str = crate::protocol::WIRE_REQUEST_TITLE;
/// The issue title a coding start sends (the task itself stays here).
pub const CODING_REQUEST_TITLE: &str = crate::protocol::WIRE_REQUEST_TITLE;
/// The label of a review fix round.
pub const REVISION_LABEL: &str = "tamma:revision";

/// Whether a workflow id is one of the two flows.
pub fn is_dev_workflow(workflow_id: &str) -> bool {
    matches!(
        workflow_id,
        DESKTOP_DEBUG_WORKFLOW_ID | DESKTOP_CODING_WORKFLOW_ID
    )
}

/// The labels a start may carry: the task's kind (`tamma:<kind>` or a bare kind), `bug`, and
/// the revision label. Anything else (a person's own labels) stays here.
pub fn allowed_labels(labels: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in labels {
        let l = raw.trim().to_ascii_lowercase();
        let kind = l.strip_prefix("tamma:").unwrap_or(&l);
        let ok = ALLOWED_KINDS.contains(&kind) || l == "bug" || l == REVISION_LABEL;
        if ok && !out.contains(&l) && out.len() < 8 {
            out.push(l);
        }
    }
    out
}

/// Refuses flow-steering labels that `allowed_labels` no longer forwards to the server, so a
/// caller passing e.g. `--label plan-approval` gets a clear refusal instead of silent loss.
pub fn check_unsupported_start_labels(labels: &[String]) -> crate::BrainResult<()> {
    for raw in labels {
        let l = raw.trim().to_ascii_lowercase();
        let is_dropped_control = matches!(
            l.as_str(),
            "plan-approval"
                | "require-plan-approval"
                | "plan-decision"
                | "fanout"
                | "epic"
                | "tamma:plan-approval"
                | "tamma:require-plan-approval"
                | "tamma:plan-decision"
                | "tamma:epic"
                | "tamma:fanout"
        ) || l
            .strip_prefix("fanout:")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        if is_dropped_control {
            return Err(crate::BrainClientError::Invalid(format!(
                "label `{}` is not supported in this release and would be ignored; remove it before starting the run",
                raw.trim()
            )));
        }
    }
    Ok(())
}

/// The start body of a debug or coding run.
pub fn start_request(
    workflow_id: &str,
    context: RunContext,
    labels: &[String],
    client_request_id: &str,
) -> StartRunRequest {
    let title = if workflow_id == DESKTOP_DEBUG_WORKFLOW_ID {
        DEBUG_REQUEST_TITLE
    } else {
        CODING_REQUEST_TITLE
    };
    StartRunRequest {
        workflow_id: workflow_id.to_owned(),
        issue: IssueContext {
            title: title.to_owned(),
            summary: String::new(),
            labels: allowed_labels(labels),
            language: None,
        },
        client_request_id: Some(client_request_id.to_owned()),
        protocol_version: Some(PROTOCOL_VERSION_V2.to_owned()),
        run_context: Some(context),
        // A step sent back reads the newest saved result of each stage it names
        // (`reads_stages`), read on this computer.
        capabilities: Some(vec![
            crate::protocol::CAPABILITY_FILE_ISSUE.to_owned(),
            crate::protocol::CAPABILITY_OPTIONAL_MAX_TURNS.to_owned(),
            crate::protocol::CAPABILITY_READS_STAGES.to_owned(),
            crate::protocol::CAPABILITY_SETTLE_CHOICES.to_owned(),
            crate::protocol::CAPABILITY_PRIVATE_RUN_SCRATCH.to_owned(),
        ]),
        follow_up_of: None,
        client_facts: None,
        inputs: std::collections::BTreeMap::new(),
    }
}

// ---------------------------------------------------------------------------------------------
// Receipt parts (`StepReceipt.debug`, `StepReceipt.coding`): the cells' closed shapes.

/// One question of a debug intake: on the wire its text is a salted fingerprint of the
/// question and its options are numbered (`option 1`), as in `desktop-requirements`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DebugQuestion {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub text: String,
    #[serde(default)]
    pub options: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DebugCheck {
    pub check: String,
    pub status: String,
    #[serde(default)]
    pub commands: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DebugHypothesisRef {
    pub id: String,
    pub rank: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DebugExperimentResult {
    pub id: String,
    pub result: String,
    #[serde(default)]
    pub predicted: bool,
    #[serde(default)]
    pub variables: u32,
}

/// `desktop-debug` step results.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DebugReceipt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub questions: Option<Vec<DebugQuestion>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reproduced: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hypotheses: Option<Vec<DebugHypothesisRef>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub results: Option<Vec<DebugExperimentResult>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repro_passed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub masking: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matches_root_cause: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<Vec<DebugCheck>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instrumentation_added: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instrumentation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sections: Option<Vec<String>>,
}

const DEBUG_VERDICTS: &[&str] = &["ready", "clarify"];
const DEBUG_ENVIRONMENTS: &[&str] = &["local", "target_runtime", "staging", "prod"];
const DEBUG_MASKING: &[&str] = &[
    "catch_all",
    "disabled_feature",
    "skipped_test",
    "weakened_test",
    "symptom_suppressed",
];
const DEBUG_CHECKS: &[&str] = &[
    "logs",
    "data",
    "config",
    "changes",
    "traces",
    "instrumentation",
    "request_ids",
    "repro",
    "error_handling",
    "logging",
    "tracing",
    "regression_test",
    "failure_path_tests",
];
const DEBUG_CHECK_STATUSES: &[&str] = &["done", "failed", "unavailable", "not_applicable"];
const DEBUG_RESULTS: &[&str] = &["confirmed", "ruled_out", "inconclusive"];
const DEBUG_SECTIONS: &[&str] = &[
    "cause",
    "evidence",
    "ruled_out",
    "blast_radius",
    "instrumentation",
    "observability_followups",
];
const MAX_HYPOTHESES: usize = 5;
/// A wire question's text is a fingerprint (`q-` and hex); its options are numbered.
const MAX_QUESTION_CHARS: usize = 80;

fn closed(v: &Option<String>, allowed: &[&str]) -> bool {
    v.as_deref().is_none_or(|x| allowed.contains(&x))
}

/// A question's wording as the server may see it: a salted fingerprint (`q-<hex>`), never text.
fn fingerprint(text: &str) -> bool {
    (1..=MAX_QUESTION_CHARS).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn opaque_id(id: &str) -> bool {
    (1..=32).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `h1`…`h99`.
pub fn is_hypothesis_id(id: &str) -> bool {
    matches!(
        id.as_bytes(),
        [b'h', b'1'..=b'9'] | [b'h', b'1'..=b'9', b'0'..=b'9']
    )
}

impl DebugReceipt {
    /// Whether every value is one of the cell's closed values or an opaque id: nothing else
    /// may leave (a question's text must already be a fingerprint, its options numbered).
    pub fn is_closed(&self) -> bool {
        let question_ok = |q: &DebugQuestion| {
            q.id.as_deref().is_none_or(opaque_id)
                && fingerprint(&q.text)
                && q.options.len() <= 5
                && q.options
                    .iter()
                    .enumerate()
                    .all(|(i, o)| *o == format!("option {}", i + 1))
        };
        closed(&self.verdict, DEBUG_VERDICTS)
            && closed(&self.environment, DEBUG_ENVIRONMENTS)
            && self
                .questions
                .as_ref()
                .is_none_or(|qs| qs.len() <= 5 && qs.iter().all(question_ok))
            && self.hypotheses.as_ref().is_none_or(|hs| {
                hs.len() <= MAX_HYPOTHESES
                    && hs
                        .iter()
                        .all(|h| is_hypothesis_id(&h.id) && (1..=5).contains(&h.rank))
            })
            && self.results.as_ref().is_none_or(|rs| {
                rs.len() <= MAX_HYPOTHESES
                    && rs.iter().all(|r| {
                        is_hypothesis_id(&r.id)
                            && DEBUG_RESULTS.contains(&r.result.as_str())
                            && r.variables <= 100
                    })
            })
            && self
                .masking
                .as_ref()
                .is_none_or(|ms| ms.iter().all(|m| DEBUG_MASKING.contains(&m.as_str())))
            && self.checks.as_ref().is_none_or(|cs| {
                cs.len() <= DEBUG_CHECKS.len()
                    && cs.iter().all(|c| {
                        DEBUG_CHECKS.contains(&c.check.as_str())
                            && DEBUG_CHECK_STATUSES.contains(&c.status.as_str())
                            && c.commands <= 1000
                    })
            })
            && closed(&self.evidence, &["enough", "thin"])
            && closed(&self.instrumentation, &["removed", "kept"])
            && self
                .sections
                .as_ref()
                .is_none_or(|ss| ss.iter().all(|x| DEBUG_SECTIONS.contains(&x.as_str())))
    }
}

/// One coding checklist item. `evidence` leaves only as a digest reference (`sha256:<hex>`)
/// or a short closed reason: the commands and their output stay here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodingCheck {
    pub id: String,
    pub status: String,
    #[serde(default)]
    pub evidence: String,
}

/// `desktop-coding` step results. The counts and the hash are Desktop's own, from the test
/// run and the files on disk.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodingReceipt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<Vec<CodingCheck>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tests_written: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tests_failed: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fail_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub red_tests_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub red_change_reason: Option<String>,
    /// How many tests the client's own run of the test command counted after the step (the
    /// cell's progress check: a fix round must not lose tests).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tests_total: Option<u32>,
    /// The SHA-256 of the client's own diff against the run's base after the step (the cell's
    /// progress check: a fix round must change something).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_sha256: Option<String>,
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A digest reference: `sha256:<64 hex>`.
pub fn is_digest_ref(s: &str) -> bool {
    s.strip_prefix("sha256:").is_some_and(is_sha256)
}

impl CodingReceipt {
    /// Whether every value is closed: check ids, statuses, counts, the fail reason, and
    /// evidence and reasons as digest references only.
    pub fn is_closed(&self) -> bool {
        let id_ok = |id: &str| {
            (1..=32).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
        };
        self.checks.as_ref().is_none_or(|cs| {
            cs.len() <= 16
                && cs.iter().all(|c| {
                    id_ok(&c.id)
                        && matches!(c.status.as_str(), "done" | "n/a" | "failed")
                        && (c.evidence.is_empty() || is_digest_ref(&c.evidence))
                })
        }) && closed(
            &self.fail_reason,
            &["assertion", "missing_code", "test_error", "environment"],
        ) && self.red_tests_sha256.as_deref().is_none_or(is_sha256)
            && self.change_sha256.as_deref().is_none_or(is_sha256)
            && self
                .red_change_reason
                .as_deref()
                .is_none_or(|r| r.is_empty() || is_digest_ref(r))
            && self.tests_written.is_none_or(|n| n <= 10_000)
            && self.tests_failed.is_none_or(|n| n <= 10_000)
    }
}

/// What a finished coding run reports (`complete` body `coding`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodingSummary {
    #[serde(default)]
    pub tests_written: u32,
    #[serde(default)]
    pub red_tests_failed: u32,
    #[serde(default)]
    pub red_rewrites: u32,
    #[serde(default)]
    pub red_tests_changed: bool,
    #[serde(default)]
    pub debug_rounds: u32,
    #[serde(default)]
    pub documents: Vec<DocumentSummary>,
}

// ---------------------------------------------------------------------------------------------

impl BrainService {
    /// Whether a debug or coding run can start on the server now. No network I/O.
    pub fn devruns_available(&self) -> bool {
        self.check_can_run().is_ok()
    }

    /// `POST /v1/workflows/start` for `desktop-debug` or `desktop-coding`. `client_request_id`
    /// makes a retry return the same run.
    pub async fn devrun_start(
        &self,
        workflow_id: &str,
        context: RunContext,
        labels: &[String],
        client_request_id: &str,
    ) -> BrainResult<StartRunResponse> {
        self.check_can_run()?;
        if !is_dev_workflow(workflow_id) {
            return Err(BrainClientError::Invalid(
                "not a debug or coding workflow".into(),
            ));
        }
        if !context.is_bounded() {
            return Err(BrainClientError::Invalid(
                "the run context has an empty or overlong id".into(),
            ));
        }
        self.client()?
            .start_run(&start_request(
                workflow_id,
                context,
                labels,
                client_request_id,
            ))
            .await
    }

    /// `POST /v1/workflows/next-step` with a stage's receipt. A receipt part with a value
    /// outside the cell's closed set is refused here, before it leaves.
    pub async fn devrun_next_step(&self, req: &NextStepRequest) -> BrainResult<NextStepResponse> {
        self.check_can_run()?;
        let r = &req.receipt;
        if r.debug.as_ref().is_some_and(|d| !d.is_closed())
            || r.coding.as_ref().is_some_and(|c| !c.is_closed())
        {
            return Err(BrainClientError::Invalid(
                "the receipt carries a value outside the cell's closed set".into(),
            ));
        }
        self.client()?.next_step(req).await
    }

    /// `POST /v1/workflows/respond` with the person's choice, or Desktop's own answer to a
    /// `needs_debug` wait: `answer` is only ever a digest reference to the root-cause document
    /// (`root cause document sha256:<hex>`), or to the direction a run goes on with (`direction
    /// sha256:<hex>`), never a text. `answered_by` is explicit so
    /// automated / Orchestrator answers are never sent as `user`.
    pub async fn devrun_respond(
        &self,
        run_token: &str,
        wait_id: &str,
        choice: &str,
        answer: Option<&str>,
        answered_by: AnsweredBy,
    ) -> BrainResult<NextStepResponse> {
        if let Some(a) = answer {
            let ok = a
                .strip_prefix("root cause document ")
                .or_else(|| a.strip_prefix("direction document "))
                .is_some_and(is_digest_ref);
            if !ok {
                return Err(BrainClientError::Invalid(
                    "only a digest reference may answer a debug or coding wait".into(),
                ));
            }
        }
        let req = RespondRequest {
            run_token: run_token.to_owned(),
            wait_id: Some(wait_id.to_owned()),
            choice: Some(choice.to_owned()),
            answer: answer.map(str::to_owned),
            answered_by: Some(answered_by),
            reason_code: None,
            resume_state: None,
            // The person may repeat a choice Tamma AI did not take from the Orchestrator: that
            // is a new answer, never the first one sent again.
            client_request_id: Some(match answered_by {
                AnsweredBy::User => format!("{wait_id}:{choice}"),
                _ => format!("{wait_id}:{choice}:auto"),
            }),
        };
        self.check_can_run()?;
        self.client()?.respond(&req).await
    }

    /// `POST /v1/workflows/cancel`. Cleanup: it needs only the session.
    pub async fn devrun_cancel(&self, run_token: &str) -> BrainResult<NextStepResponse> {
        self.client()?
            .cancel_run(&CancelRunRequest {
                run_token: run_token.to_owned(),
            })
            .await
    }

    /// `POST /v1/workflows/active`.
    pub async fn devrun_active(&self, req: &ActiveRunsRequest) -> BrainResult<ActiveRunsResponse> {
        self.check_can_run()?;
        self.client()?.active_runs(req).await
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::protocol::{Decision, RunOrigin, StepReceipt};
    use serde_json::json;

    fn context() -> RunContext {
        RunContext {
            device_id: "dev-1".into(),
            thread_id: "t-0123".into(),
            project_id: Some("p-4567".into()),
            request_id: Some("r-89ab".into()),
            origin: RunOrigin::Issue,
        }
    }

    #[test]
    fn a_start_carries_the_fixed_title_and_the_kind_labels_only() {
        let labels = vec![
            "tamma:backend-bug".to_owned(),
            "customer: Acme".to_owned(),
            "tamma:revision".to_owned(),
            "bug".to_owned(),
        ];
        let body = serde_json::to_value(start_request(
            DESKTOP_CODING_WORKFLOW_ID,
            context(),
            &labels,
            "cod-1",
        ))
        .unwrap();
        assert_eq!(
            body["issue"],
            json!({"title": "-", "summary": "",
                "labels": ["tamma:backend-bug", "tamma:revision", "bug"]})
        );
        assert_eq!(body["protocol_version"], "v2");
        crate::client::validate_start(&start_request(
            DESKTOP_DEBUG_WORKFLOW_ID,
            context(),
            &[],
            "dbg-1",
        ))
        .unwrap();
        let dbg = start_request(DESKTOP_DEBUG_WORKFLOW_ID, context(), &[], "dbg-1");
        assert_eq!(dbg.issue.title, "-");
    }

    #[test]
    fn receipt_parts_round_trip_and_only_closed_values_pass() {
        let r: StepReceipt = serde_json::from_value(json!({"status": "succeeded",
            "debug": {"hypotheses": [{"id": "h1", "rank": 1}], "evidence": "enough",
                "checks": [{"check": "logs", "status": "done", "commands": 2}]},
            "coding": {"tests_written": 2, "tests_failed": 2, "fail_reason": "assertion",
                "red_tests_sha256": "a".repeat(64),
                "checks": [{"id": "acceptance", "status": "done", "evidence": format!("sha256:{}", "b".repeat(64))}]}}))
        .unwrap();
        assert!(r.debug.as_ref().unwrap().is_closed());
        assert!(r.coding.as_ref().unwrap().is_closed());
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["debug"]["hypotheses"][0]["id"], "h1");
        assert_eq!(v["coding"]["tests_failed"], 2);

        let leaky = DebugReceipt {
            questions: Some(vec![DebugQuestion {
                id: None,
                text: "Which export crashes for sam@example.com?".into(),
                options: vec![],
            }]),
            ..DebugReceipt::default()
        };
        assert!(!leaky.is_closed());
        // Desktop's fingerprint of the wording (`q-` and 32 hex), options by number.
        let asked = DebugReceipt {
            questions: Some(vec![DebugQuestion {
                id: Some("s1q1".into()),
                text: format!("q-{}", "c".repeat(32)),
                options: vec!["option 1".into(), "option 2".into()],
            }]),
            ..DebugReceipt::default()
        };
        assert!(asked.is_closed());
        let leaky = CodingReceipt {
            checks: Some(vec![CodingCheck {
                id: "tests".into(),
                status: "done".into(),
                evidence: "cargo test in /home/dev/shop: ok".into(),
            }]),
            ..CodingReceipt::default()
        };
        assert!(!leaky.is_closed());
        // The progress measures: a count and a hash, never a diff or a path.
        let measured = CodingReceipt {
            tests_total: Some(44),
            change_sha256: Some("e".repeat(64)),
            ..CodingReceipt::default()
        };
        assert!(measured.is_closed());
        let leaky = CodingReceipt {
            change_sha256: Some("diff --git a/src/sum.rs".into()),
            ..CodingReceipt::default()
        };
        assert!(!leaky.is_closed());
        assert!(!DebugReceipt {
            hypotheses: Some(vec![DebugHypothesisRef {
                id: "r0h1".into(),
                rank: 1
            }]),
            ..DebugReceipt::default()
        }
        .is_closed());
    }

    #[test]
    fn hypothesis_ids_reject_zero_and_leading_zeros() {
        for (id, valid) in [
            ("h0", false),
            ("h00", false),
            ("h01", false),
            ("h09", false),
            ("h", false),
            ("h1", true),
            ("h9", true),
            ("h10", true),
            ("h99", true),
            ("h100", false),
        ] {
            assert_eq!(is_hypothesis_id(id), valid, "{id}");
            let exp: DebugReceipt = serde_json::from_value(json!({
                "results": [{"id": id, "result": "confirmed"}]
            }))
            .unwrap();
            assert_eq!(exp.is_closed(), valid, "results: {id}");
            let hyp: DebugReceipt = serde_json::from_value(json!({
                "hypotheses": [{"id": id, "rank": 1}]
            }))
            .unwrap();
            assert_eq!(hyp.is_closed(), valid, "hypotheses: {id}");
        }
    }

    #[test]
    fn the_complete_bodies_carry_digests() {
        let d: Decision = serde_json::from_value(json!({"kind": "complete", "body": {
            "run_id": "run-1", "steps_executed": 11, "receipt_chain_hash": "c", "stage_id": "complete",
            "document": {"kind": "other", "sha256": "a".repeat(64), "byte_len": 10},
            "fix": {"kind": "patch", "sha256": "b".repeat(64), "byte_len": 20},
            "regression_test": {"kind": "test_report", "sha256": "c".repeat(64), "byte_len": 30}}}))
        .unwrap();
        let Decision::Complete(s) = d else {
            panic!("complete")
        };
        assert_eq!(s.fix.unwrap().byte_len, 20);
        assert_eq!(s.regression_test.unwrap().byte_len, 30);
        let d: Decision = serde_json::from_value(json!({"kind": "complete", "body": {
            "run_id": "run-2", "steps_executed": 6, "receipt_chain_hash": "c", "stage_id": "complete",
            "assumed": false, "coding": {"tests_written": 5, "red_tests_failed": 5, "red_rewrites": 0,
                "red_tests_changed": false, "debug_rounds": 1,
                "checks": [{"stage_id": "verify", "id": "logs", "status": "done"}],
                "documents": [{"kind": "test_report", "sha256": "d".repeat(64), "byte_len": 812, "summary": ""}]}}}))
        .unwrap();
        let Decision::Complete(s) = d else {
            panic!("complete")
        };
        let c = s.coding.unwrap();
        assert_eq!((c.tests_written, c.debug_rounds), (5, 1));
    }
}
