//! The step receipt the debug and coding flows read: the wire shape Tamma AI's
//! `desktop-debug` and `desktop-coding` cells take (`StepReceipt` with its `debug` and
//! `coding` parts). Only closed values, ids, counts and document hashes: the symptom, the
//! hypotheses, the evidence text and the code stay on this computer.

use serde::{Deserialize, Serialize};

/// What kind of document a receipt reports (its text stays here; only the hash goes out).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocKind {
    Plan,
    Patch,
    Review,
    TestReport,
    Summary,
    Other,
}

impl DocKind {
    pub fn as_str(self) -> &'static str {
        match self {
            DocKind::Plan => "plan",
            DocKind::Patch => "patch",
            DocKind::Review => "review",
            DocKind::TestReport => "test_report",
            DocKind::Summary => "summary",
            DocKind::Other => "other",
        }
    }
}

/// A document by its digest: kind, sha256 and size. `summary` is always empty on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocSummary {
    pub kind: DocKind,
    pub sha256: String,
    pub byte_len: u64,
    #[serde(default)]
    pub summary: String,
}

impl DocSummary {
    /// The digest of a document's text.
    pub fn of(kind: DocKind, text: &str) -> Self {
        DocSummary {
            kind,
            sha256: crate::requirements::stages::sha256_hex(text.as_bytes()),
            byte_len: text.len() as u64,
            summary: String::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Succeeded,
    Failed,
    NeedsRevision,
    Blocked,
}

/// The outcome of a governed action a step took (a commit).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionOutcome {
    Done,
    NeedsApproval,
    Denied,
}

/// One question of a debug intake (same limits as requirements).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireQuestion {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub text: String,
    #[serde(default)]
    pub options: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebugCheck {
    pub check: String,
    pub status: String,
    #[serde(default)]
    pub commands: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HypothesisRef {
    pub id: String,
    pub rank: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExperimentResult {
    pub id: String,
    pub result: String,
    #[serde(default)]
    pub predicted: bool,
    #[serde(default)]
    pub variables: u32,
}

/// `desktop-debug`'s receipt part.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebugReceipt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub questions: Option<Vec<WireQuestion>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reproduced: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hypotheses: Option<Vec<HypothesisRef>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub results: Option<Vec<ExperimentResult>>,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodingCheck {
    pub id: String,
    pub status: String,
    #[serde(default)]
    pub evidence: String,
}

/// `desktop-coding`'s receipt part. The counts and the hash are Desktop's own, from the test
/// run and the files on disk.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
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
    /// In one-session mode (`SESSION = "tdd"`), the hash of the guarded test files at `HEAD`
    /// (after the implementation), compared against `red_tests_sha256` (hashed at the red
    /// tree). Local only; omitted when not set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_red_tests_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub red_change_reason: Option<String>,
    /// Tamma's own, never the agent's: the new tests red declared that its run shows passing,
    /// as the test files name them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub already_passing: Option<Vec<String>>,
}

/// A program a step needs that is not installed and that it could not install in the run
/// folder: its name and why not, in the agent's words. Local only: never sent to the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingTool {
    pub tool: String,
    pub why: String,
}

/// One step's receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepReceipt {
    pub status: Status,
    #[serde(default)]
    pub documents: Vec<DocSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tests_passed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lint_passed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_approved: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_outcome: Option<ActionOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debug: Option<DebugReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coding: Option<CodingReceipt>,
    /// The turn was stopped before it finished (past the driver's free re-runs): the failed
    /// status is not the agent's answer. Set by the driver only; never sent to the server.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub turn_stopped: bool,
    /// A blocked step's missing program (set by the reply reader; never sent to the server).
    #[serde(default, skip_serializing)]
    pub missing_tool: Option<MissingTool>,
}

impl StepReceipt {
    pub fn with_status(status: Status) -> Self {
        StepReceipt {
            status,
            documents: Vec::new(),
            tests_passed: None,
            lint_passed: None,
            review_approved: None,
            action_outcome: None,
            debug: None,
            coding: None,
            turn_stopped: false,
            missing_tool: None,
        }
    }

    /// A blocked step that needs `tool`, which it could not install because of `why`.
    pub fn missing(tool: &str, why: &str) -> Self {
        StepReceipt {
            missing_tool: Some(MissingTool {
                tool: tool.to_owned(),
                why: why.to_owned(),
            }),
            ..Self::with_status(Status::Blocked)
        }
    }

    /// The receipt of a turn stopped before it finished.
    pub fn stopped() -> Self {
        StepReceipt {
            turn_stopped: true,
            ..Self::with_status(Status::Failed)
        }
    }

    pub fn succeeded() -> Self {
        Self::with_status(Status::Succeeded)
    }

    /// How the step ended, as the server's step activity reads a receipt: a succeeded receipt
    /// with a `false` gate (tests, lint, review) is a revision; a commit that needs approval
    /// or was denied is its own outcome.
    pub fn outcome(&self) -> Outcome {
        match self.status {
            Status::Blocked => return Outcome::Blocked,
            Status::Failed => return Outcome::Failed,
            Status::NeedsRevision => return Outcome::NeedsRevision,
            Status::Succeeded => {}
        }
        match self.action_outcome {
            Some(ActionOutcome::NeedsApproval) => return Outcome::NeedsApproval,
            Some(ActionOutcome::Denied) => return Outcome::Denied,
            _ => {}
        }
        if [self.tests_passed, self.lint_passed, self.review_approved].contains(&Some(false)) {
            Outcome::NeedsRevision
        } else {
            Outcome::Succeeded
        }
    }
}

/// How a step ended (the server's `WaitForDesktopStepActivity` outcomes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Succeeded,
    NeedsRevision,
    Failed,
    Blocked,
    NeedsApproval,
    Denied,
}

/// A 64-character hex digest.
pub fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outcomes_follow_the_server_step_activity() {
        let mut r = StepReceipt::succeeded();
        assert_eq!(r.outcome(), Outcome::Succeeded);
        r.review_approved = Some(false);
        assert_eq!(r.outcome(), Outcome::NeedsRevision);
        r.review_approved = None;
        r.action_outcome = Some(ActionOutcome::NeedsApproval);
        assert_eq!(r.outcome(), Outcome::NeedsApproval);
        r.action_outcome = Some(ActionOutcome::Denied);
        assert_eq!(r.outcome(), Outcome::Denied);
        assert_eq!(
            StepReceipt::with_status(Status::Blocked).outcome(),
            Outcome::Blocked
        );
    }

    #[test]
    fn the_wire_shape_matches_the_server() {
        let mut r = StepReceipt::succeeded();
        r.documents.push(DocSummary::of(DocKind::TestReport, "ok"));
        r.coding = Some(CodingReceipt {
            tests_written: Some(2),
            ..CodingReceipt::default()
        });
        let v = serde_json::to_value(&r).unwrap_or_default();
        assert_eq!(v["status"], "succeeded");
        assert_eq!(v["documents"][0]["kind"], "test_report");
        assert_eq!(v["documents"][0]["byte_len"], 2);
        assert_eq!(v["coding"]["tests_written"], 2);
        assert!(v.get("tests_passed").is_none());
        assert!(v["coding"].get("tests_failed").is_none());
    }
}
