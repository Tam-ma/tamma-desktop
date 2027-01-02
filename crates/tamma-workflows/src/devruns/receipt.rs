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

/// The issue a `file_issue` step filed or reused (the cell's `filed_issue`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FiledIssue {
    pub number: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub reused: bool,
    /// `dev_bugs` | `wiki` | `code_comment` | `changelog` | `pr_body` | `none`.
    pub doc_location: String,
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
    /// How many tests Tamma's own run of the test command counted after the step. The cell's
    /// progress check (and the local one) reads a fix round that lost tests as no progress.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tests_total: Option<u32>,
    /// The SHA-256 of Tamma's own diff against the run's base after the step. The same hash
    /// as the round before means the fix changed nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_sha256: Option<String>,
    /// Tamma's own: the checklist items recorded `failed` because Tamma did not accept their
    /// `n/a`. That is a refusal of the claim, not a check that ran and failed, so the local
    /// policy never counts it as a measured failure. Stays on this computer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub na_refused: Option<Vec<String>>,
    /// Local only: the red-test hash above differs from the one the run is held to, and Tamma's
    /// check of the files found no guarded file that differs from red's record
    /// (Tam-ma/tamma#875). The hash is the step's own; the local policy judges the step by the
    /// held one. Never sent to Tamma AI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub red_edit_unconfirmed: Option<UnconfirmedRedEdit>,
    /// Tamma's own, local only: the new tests of a direct fix that pass on the reviewed revision
    /// too, by name ([`super::regression_proof`]). Never sent to Tamma AI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passes_on_reviewed: Option<Vec<String>>,
}

/// An edit of the red tests the hashes show and the files do not ([`CodingReceipt`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnconfirmedRedEdit {
    /// The hash the run is held to, which every guarded file still matches.
    pub held_sha256: String,
    /// The guarded files red's record and the guarded list disagree on.
    pub files: Vec<String>,
}

/// One self-review finding as the cell reads it (`StepReceipt.review_issues`, Tamma PR #739):
/// its id and two closed values, never its description. The id is written by the model, so it is
/// the one free-form part, cleaned to the cell's shape: `id` matches `^[A-Za-z0-9_-]{1,32}$` and is kept
/// across rounds for the same finding; `severity` and `category` are lower-case `[a-z_-]` tokens
/// of at most 32 characters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewIssue {
    pub id: String,
    pub severity: String,
    pub category: String,
    /// The reviewer's rating of the finding (impact, probability, severity, a reason each),
    /// for a stuck review's settle. Local only: the Brain client's `ReviewIssueRef` has no such
    /// field, so it never reaches the wire (the cell's Orchestrator rates findings itself).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assessment: Option<super::review_loop::Assessment>,
}

/// The most findings a receipt carries (the cell refuses a longer list).
pub const MAX_REVIEW_ISSUES: usize = 32;
/// The longest id, severity or category (the cell refuses a longer one).
pub const MAX_REVIEW_TOKEN_CHARS: usize = 32;
/// Severities that do not block (any other, an unknown one included, is major).
pub const CLOSED_SEVERITIES: &[&str] = &["minor", "nit", "suggestion", "style", "info"];
/// Categories whose major findings block: an acceptance criterion, the plan, a regression.
pub const TIED_CATEGORIES: &[&str] = &["acceptance", "plan", "regression"];
/// A security finding blocks at any severity.
pub const SECURITY_CATEGORY: &str = "security";

impl ReviewIssue {
    /// Major: any severity but the closed ones (an unknown severity counts as major).
    pub fn is_major(&self) -> bool {
        !CLOSED_SEVERITIES.contains(&self.severity.as_str())
    }

    /// Blocks the self-review: a security finding, or a major finding tied to an acceptance
    /// criterion, the plan or a regression (the cell's `IsBlockingSelfReviewFinding`).
    pub fn is_blocking(&self) -> bool {
        super::review_loop::is_security(&self.category)
            || (self.is_major() && TIED_CATEGORIES.contains(&self.category.as_str()))
    }
}

/// An id as the cell takes it: other characters become `-`, at most 32 kept.
fn review_id(raw: &str) -> Option<String> {
    let id: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .take(MAX_REVIEW_TOKEN_CHARS)
        .collect();
    (!id.trim_matches('-').is_empty()).then_some(id)
}

/// A severity or category as the cell takes it: lower case, spaces as `_`, `[a-z_-]` only.
fn review_token(raw: &str) -> Option<String> {
    let t: String = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_whitespace() { '_' } else { c })
        .filter(|c| c.is_ascii_lowercase() || *c == '_' || *c == '-')
        .take(MAX_REVIEW_TOKEN_CHARS)
        .collect();
    (!t.is_empty()).then_some(t)
}

/// Reads a reply's `review_issues` into the shape the cell accepts. `None` when it is missing,
/// not a list, or an item lacks an id, a severity or a category: the cell then treats the
/// review as giving no finding list (the old rule), as Tamma's own policy does. A repeated id
/// keeps one entry, the blocking one if either blocks; past 32 entries the blocking ones are
/// kept first.
pub fn read_review_issues(v: &serde_json::Value) -> Option<Vec<ReviewIssue>> {
    let list = v.as_array()?;
    let mut out: Vec<ReviewIssue> = Vec::new();
    for item in list {
        let field = |k: &str| item[k].as_str();
        let issue = ReviewIssue {
            id: field("id").and_then(review_id)?,
            severity: field("severity").and_then(review_token)?,
            category: field("category").and_then(review_token)?,
            assessment: super::review_loop::Assessment::read(&item["assessment"]),
        };
        match out.iter_mut().find(|i| i.id == issue.id) {
            Some(seen) => {
                if issue.is_blocking() && !seen.is_blocking() {
                    *seen = issue;
                }
            }
            None => out.push(issue),
        }
    }
    if out.len() > MAX_REVIEW_ISSUES {
        out.sort_by_key(|i| !i.is_blocking());
        out.truncate(MAX_REVIEW_ISSUES);
    }
    Some(out)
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
    /// Self-review: every finding, as ids and closed values (see [`ReviewIssue`]). The cell
    /// blocks only on the ones that [`ReviewIssue::is_blocking`] and keeps the rest as notes.
    /// `None` when the review gave no readable list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_issues: Option<Vec<ReviewIssue>>,
    /// A short closed reason for the server (`unsupported` on a `file_issue` step).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// `file_issue`: the issue filed or reused (with `action_outcome: done`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filed_issue: Option<FiledIssue>,
    /// The turn was stopped before it finished (past the driver's free re-runs): the failed
    /// status is not the agent's answer. Set by the driver only; never sent to the server.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub turn_stopped: bool,
    /// A blocked step's missing program (set by the reply reader; never sent to the server).
    #[serde(default, skip_serializing)]
    pub missing_tool: Option<MissingTool>,
    /// True when Tamma's own worktree fingerprint observed file changes in this step (local only).
    #[serde(default, skip_serializing)]
    pub worktree_changed: bool,
    /// True when Tamma's own worktree inspection observed UI/frontend file changes (local only).
    #[serde(default, skip_serializing)]
    pub ui_changed: bool,
    /// True when `tests_passed` is Tamma's own measurement: it ran the test command and saw it
    /// end. Otherwise it is the agent's report, or nothing ran. Set by the driver only, and kept
    /// with the receipt the step leaves for a resumed advance (it decides what a failure
    /// counts toward); never sent to the server (`tests_passed` goes only when it is set).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tests_measured: bool,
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
            review_issues: None,
            notes: None,
            filed_issue: None,
            turn_stopped: false,
            missing_tool: None,
            worktree_changed: false,
            ui_changed: false,
            tests_measured: false,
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

    /// A resumed advance reads the receipt the step left (`pending_receipt`): whether Tamma
    /// measured the tests itself must survive it, or a failure Tamma saw is read as a refusal.
    #[test]
    fn whether_tamma_measured_the_tests_survives_the_kept_receipt() {
        let mut r = StepReceipt::with_status(Status::Failed);
        r.tests_passed = Some(false);
        assert!(!serde_json::to_string(&r)
            .unwrap()
            .contains("tests_measured"));
        r.tests_measured = true;
        let kept: StepReceipt = serde_json::from_str(&serde_json::to_string(&r).unwrap()).unwrap();
        assert!(kept.tests_measured);
        assert_eq!(kept.tests_passed, Some(false));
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

    #[test]
    fn review_issues_are_cleaned_to_the_shape_the_cell_accepts() {
        let v = serde_json::json!([
            {"id": "AC-2 empty", "severity": " Major ", "category": "Edge Case", "text": "kept here"},
            {"id": "sec_1", "severity": "minor", "category": "security"},
            {"id": "sec_1", "severity": "nit", "category": "style"},
        ]);
        let list = read_review_issues(&v).unwrap();
        assert_eq!(
            list,
            [
                ReviewIssue {
                    id: "AC-2-empty".into(),
                    severity: "major".into(),
                    category: "edge_case".into(),
                    assessment: None,
                },
                // A repeated id keeps one entry: the blocking one.
                ReviewIssue {
                    id: "sec_1".into(),
                    severity: "minor".into(),
                    category: "security".into(),
                    assessment: None,
                },
            ]
        );
        assert!(!list[0].is_blocking());
        assert!(list[1].is_blocking());
        // Missing, not a list, or an item without its closed values: no list.
        assert!(read_review_issues(&serde_json::Value::Null).is_none());
        assert!(read_review_issues(&serde_json::json!("none")).is_none());
        assert!(
            read_review_issues(&serde_json::json!([{"id": "x", "severity": "major"}])).is_none()
        );
        assert!(read_review_issues(
            &serde_json::json!([{"id": "!!", "severity": "major", "category": "plan"}])
        )
        .is_none());
        assert_eq!(read_review_issues(&serde_json::json!([])), Some(Vec::new()));
    }

    #[test]
    fn a_long_review_list_keeps_its_blocking_findings_within_the_cells_limits() {
        let mut items: Vec<serde_json::Value> = (0..40)
            .map(|i| serde_json::json!({"id": format!("n{i}"), "severity": "minor", "category": "style"}))
            .collect();
        items.push(serde_json::json!({"id": "x".repeat(50), "severity": "major", "category": "regression".repeat(4)}));
        items.push(serde_json::json!({"id": "plan1", "severity": "major", "category": "plan"}));
        let list = read_review_issues(&serde_json::Value::Array(items)).unwrap();
        assert_eq!(list.len(), MAX_REVIEW_ISSUES);
        assert!(list.iter().any(|i| i.id == "plan1"));
        assert!(list
            .iter()
            .all(|i| i.id.len() <= 32 && i.severity.len() <= 32 && i.category.len() <= 32));
    }

    #[test]
    fn review_issues_go_on_the_wire_only_when_given() {
        let mut r = StepReceipt::succeeded();
        let v = serde_json::to_value(&r).unwrap_or_default();
        assert!(v.get("review_issues").is_none());
        r.review_issues = Some(vec![ReviewIssue {
            id: "p1".into(),
            severity: "major".into(),
            category: "plan".into(),
            assessment: None,
        }]);
        let v = serde_json::to_value(&r).unwrap_or_default();
        assert_eq!(
            v["review_issues"],
            serde_json::json!([{"id": "p1", "severity": "major", "category": "plan"}])
        );
        let back: StepReceipt = serde_json::from_value(v).unwrap();
        assert_eq!(back, r);
    }

    /// A repeated id keeps the blocking entry even when the non-blocking one comes first.
    #[test]
    fn a_repeated_id_keeps_the_blocking_entry_when_it_comes_second() {
        let v = serde_json::json!([
            {"id": "d1", "severity": "nit", "category": "style"},
            {"id": "d1", "severity": "major", "category": "plan"},
            {"id": "d1", "severity": "minor", "category": "other"},
        ]);
        let list = read_review_issues(&v).unwrap();
        assert_eq!(
            list,
            [ReviewIssue {
                id: "d1".into(),
                severity: "major".into(),
                category: "plan".into(),
                assessment: None,
            }]
        );
        assert!(list[0].is_blocking());
    }

    /// Ids and tokens past 32 characters are cut to 32, a blocking finding's id included.
    #[test]
    fn long_ids_and_tokens_are_cut_to_32_characters() {
        let long_id = "p".repeat(40);
        let long_token = format!("plan{}", "x".repeat(40));
        let v = serde_json::json!([
            {"id": long_id, "severity": "major", "category": "plan"},
            {"id": "t1", "severity": long_token, "category": long_token},
        ]);
        let list = read_review_issues(&v).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, "p".repeat(MAX_REVIEW_TOKEN_CHARS));
        assert!(list[0].is_blocking());
        let cut = format!("plan{}", "x".repeat(MAX_REVIEW_TOKEN_CHARS - 4));
        assert_eq!(list[1].severity, cut);
        assert_eq!(list[1].category, cut);
    }
}
