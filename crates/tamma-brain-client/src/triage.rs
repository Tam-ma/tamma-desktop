//! Strict allowlist and sanitization for `desktop-triage` Brain cell requests and receipts.
//!
//! Mirrors Tam-ma/tamma PR #608 (`DesktopTriagePolicy`, `TriageDecision`, `TriageLabels`,
//! `BrainCellDtos.TriageReceipt`): the cell holds stage names, counters and closed label
//! values only. Issue titles, bodies, comments, human labels, paths, file names and free text
//! never leave this computer in `desktop-triage` requests or receipts.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::driver::{CallOutcome, CallStatus};
use crate::protocol::{ActionOutcome, IssueContext, ReceiptStatus, StepReceipt};

/// Brain cell workflow ID for Desktop triage (`DesktopTriagePolicy.WorkflowId`).
pub const DESKTOP_TRIAGE_WORKFLOW_ID: &str = "desktop-triage";

/// Tracker marker set while triage runs and removed when it ends (`TriageLabels.Triaging`).
pub const TRIAGING_LABEL: &str = "tamma:triaging";

/// Fixed placeholder title sent on `desktop-triage` run starts (`DesktopTriagePolicy.SafeIssueJson`).
pub const SAFE_TRIAGE_ISSUE_TITLE: &str = "Desktop triage issue";

/// All non-terminal stage IDs of `desktop-triage` (PR #608 + D15-2 canonical pentester and
/// 5-role split review panel; `decision.review.security` kept as legacy v1/v2 alias).
pub const DESKTOP_TRIAGE_STAGES: &[&str] = &[
    "triage.mark",
    "triage.context",
    "ambiguity.score",
    "ambiguity.ask",
    "ambiguity.fold",
    "decision.ac",
    "decision.draft",
    "decision.review.developer",
    "decision.review.tester",
    "decision.review.pentester",
    "decision.review.security",
    "decision.review.devops",
    "split.decompose",
    "split.review.product_owner",
    "split.review.tester",
    "split.review.pentester",
    "split.review.devops",
    "split.decide",
    "split.create",
    "labels.write",
    "triage.unmark",
];

/// Top-level `StepReceipt` fields allowed for `desktop-triage`.
pub const ALLOWED_RECEIPT_FIELDS: &[&str] = &[
    "status",
    "review_approved",
    "triage",
    "executed_role",
    "action_outcome",
];

/// Nested `triage` fields allowed inside a `desktop-triage` receipt.
pub const ALLOWED_TRIAGE_FIELDS: &[&str] = &[
    "clarity",
    "kind",
    "priority",
    "automation",
    "split",
    "child_count",
    "cause_unknown",
];

/// Closed `triage.clarity` values (`ambiguity.score`).
pub const ALLOWED_CLARITIES: &[&str] = &["clear", "ambiguous"];

/// Closed `triage.kind` values (`TriageKind` in PR #608).
pub const ALLOWED_KINDS: &[&str] = &[
    "ui-bug",
    "backend-bug",
    "security-bug",
    "feature",
    "docs",
    "design",
    "test",
    "investigation",
    "chore",
    "question",
];

/// Closed `triage.priority` values (`TriagePriority.ToLabel` in PR #608).
pub const ALLOWED_PRIORITIES: &[&str] = &["p0", "p1", "p2", "p3"];

/// Closed `triage.automation` values (`TriageAutomation.ToLabel` in PR #608).
pub const ALLOWED_AUTOMATIONS: &[&str] = &["auto", "assist", "needs-human"];

/// Closed set of `tamma:` labels defined by PR #608 (`TriageLabels` + `TriageVocabulary`).
pub const ALLOWED_TAMMA_LABELS: &[&str] = &[
    "tamma:triaging",
    "tamma:split",
    "tamma:auto",
    "tamma:assist",
    "tamma:needs-human",
    "tamma:error",
    "tamma:p0",
    "tamma:p1",
    "tamma:p2",
    "tamma:p3",
    "tamma:ui-bug",
    "tamma:backend-bug",
    "tamma:security-bug",
    "tamma:feature",
    "tamma:docs",
    "tamma:design",
    "tamma:test",
    "tamma:investigation",
    "tamma:chore",
    "tamma:question",
    "tamma:cause-unknown",
];

/// Whether `stage_id` is one of the `desktop-triage` stages from PR #608.
pub fn is_desktop_triage_stage(stage_id: &str) -> bool {
    DESKTOP_TRIAGE_STAGES.contains(&stage_id)
}

/// Whether `stage_id` is a `desktop-triage` vote stage (`decision.review.<role>`,
/// `split.review.<role>`, or `split.decide`). Includes legacy `decision.review.security`.
pub fn is_desktop_triage_review_stage(stage_id: &str) -> bool {
    matches!(
        stage_id,
        "decision.review.developer"
            | "decision.review.tester"
            | "decision.review.pentester"
            | "decision.review.security"
            | "decision.review.devops"
            | "split.review.product_owner"
            | "split.review.tester"
            | "split.review.pentester"
            | "split.review.devops"
            | "split.decide"
    )
}

/// Whether `stage_id` is a deterministic `desktop-triage` bookkeeping stage (runs no AI turn,
/// so `executed_role` is always omitted on the wire).
pub fn is_desktop_triage_bookkeeping_stage(stage_id: &str) -> bool {
    matches!(
        stage_id,
        "triage.mark" | "split.create" | "labels.write" | "triage.unmark"
    )
}

fn strip_tamma_prefix(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    lower.strip_prefix("tamma:").unwrap_or(&lower).to_owned()
}

/// Normalizes a `triage.clarity` value against the closed allowlist (`clear` | `ambiguous`).
pub fn allow_clarity(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "clear" => Some("clear"),
        "ambiguous" => Some("ambiguous"),
        _ => None,
    }
}

/// Normalizes a `triage.kind` value against PR #608's closed `TriageKind` vocabulary.
pub fn allow_kind(raw: &str) -> Option<&'static str> {
    let s = strip_tamma_prefix(raw);
    ALLOWED_KINDS.iter().copied().find(|k| *k == s)
}

/// Normalizes a `triage.priority` value against PR #608's closed priority vocabulary.
pub fn allow_priority(raw: &str) -> Option<&'static str> {
    match strip_tamma_prefix(raw).as_str() {
        "p0" | "urgent" | "critical" => Some("p0"),
        "p1" | "high" => Some("p1"),
        "p2" | "normal" | "medium" => Some("p2"),
        "p3" | "low" => Some("p3"),
        _ => None,
    }
}

/// Normalizes a `triage.automation` value against PR #608's closed automation vocabulary.
pub fn allow_automation(raw: &str) -> Option<&'static str> {
    match strip_tamma_prefix(raw).as_str() {
        "auto" | "tamma-auto" => Some("auto"),
        "assist" | "tamma-assist" => Some("assist"),
        "needs-human" => Some("needs-human"),
        _ => None,
    }
}

/// Accepts only one of the closed `tamma:` labels from PR #608; drops human labels and free text.
pub fn allow_tamma_label(raw: &str) -> Option<&'static str> {
    let lower = raw.trim().to_ascii_lowercase();
    ALLOWED_TAMMA_LABELS.iter().copied().find(|l| *l == lower)
}

/// Closed-vocabulary triage report carried on a `desktop-triage` [`StepReceipt`].
///
/// Mirrors `TriageReceipt` in Tam-ma/tamma PR #608 (`BrainCellDtos.cs`). Serialization always
/// applies [`Self::sanitize`], so un-allowlisted strings can never leave this machine.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct TriageReceipt {
    #[serde(default)]
    pub clarity: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub priority: Option<String>,
    #[serde(default)]
    pub automation: Option<String>,
    #[serde(default)]
    pub split: Option<bool>,
    #[serde(default)]
    pub child_count: Option<u32>,
    /// `decision.draft`: a bug whose cause is not known (the work goes to `desktop-debug`).
    #[serde(default)]
    pub cause_unknown: Option<bool>,
}

#[derive(Serialize)]
struct WireTriageReceipt<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    clarity: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    priority: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    automation: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    split: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    child_count: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cause_unknown: Option<bool>,
}

impl Serialize for TriageReceipt {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let wire = WireTriageReceipt {
            clarity: self.clarity.as_deref().and_then(allow_clarity),
            kind: self.kind.as_deref().and_then(allow_kind),
            priority: self.priority.as_deref().and_then(allow_priority),
            automation: self.automation.as_deref().and_then(allow_automation),
            split: self.split,
            child_count: self.child_count,
            cause_unknown: self.cause_unknown,
        };
        wire.serialize(serializer)
    }
}

impl TriageReceipt {
    /// Returns a copy containing only allowlisted canonical values, or `None` if nothing remains.
    pub fn sanitize(&self) -> Option<Self> {
        let out = TriageReceipt {
            clarity: self
                .clarity
                .as_deref()
                .and_then(allow_clarity)
                .map(str::to_owned),
            kind: self.kind.as_deref().and_then(allow_kind).map(str::to_owned),
            priority: self
                .priority
                .as_deref()
                .and_then(allow_priority)
                .map(str::to_owned),
            automation: self
                .automation
                .as_deref()
                .and_then(allow_automation)
                .map(str::to_owned),
            split: self.split,
            child_count: self.child_count,
            cause_unknown: self.cause_unknown,
        };
        (!out.is_empty()).then_some(out)
    }

    /// True when every field is `None`.
    pub fn is_empty(&self) -> bool {
        self.clarity.is_none()
            && self.kind.is_none()
            && self.priority.is_none()
            && self.automation.is_none()
            && self.split.is_none()
            && self.child_count.is_none()
            && self.cause_unknown.is_none()
    }

    /// Builds a sanitized [`TriageReceipt`] by reading only keys in [`ALLOWED_TRIAGE_FIELDS`]
    /// from a JSON object (dropping every unknown field and every un-allowlisted label value).
    pub fn from_allowlisted_json(raw: &Value) -> Option<Self> {
        let obj = raw.as_object()?;
        let mut out = TriageReceipt::default();
        for &field in ALLOWED_TRIAGE_FIELDS {
            let Some(val) = obj.get(field) else {
                continue;
            };
            match field {
                "clarity" => out.clarity = val.as_str().and_then(allow_clarity).map(str::to_owned),
                "kind" => out.kind = val.as_str().and_then(allow_kind).map(str::to_owned),
                "priority" => {
                    out.priority = val.as_str().and_then(allow_priority).map(str::to_owned)
                }
                "automation" => {
                    out.automation = val.as_str().and_then(allow_automation).map(str::to_owned)
                }
                "split" => out.split = val.as_bool(),
                "child_count" => {
                    out.child_count = val.as_u64().and_then(|n| u32::try_from(n).ok());
                }
                "cause_unknown" => out.cause_unknown = val.as_bool(),
                _ => {}
            }
        }
        out.sanitize()
    }

    fn merge(&mut self, other: &TriageReceipt) {
        if let Some(v) = other.clarity.as_deref().and_then(allow_clarity) {
            self.clarity = Some(v.to_owned());
        }
        if let Some(v) = other.kind.as_deref().and_then(allow_kind) {
            self.kind = Some(v.to_owned());
        }
        if let Some(v) = other.priority.as_deref().and_then(allow_priority) {
            self.priority = Some(v.to_owned());
        }
        if let Some(v) = other.automation.as_deref().and_then(allow_automation) {
            self.automation = Some(v.to_owned());
        }
        if let Some(v) = other.split {
            self.split = Some(v);
        }
        if let Some(v) = other.child_count {
            self.child_count = Some(v);
        }
        if let Some(v) = other.cause_unknown {
            self.cause_unknown = Some(v);
        }
    }

    /// Keeps only the fields valid for `stage_id`, failing closed on unknown stages.
    fn filter_for_stage(&self, stage_id: &str) -> Option<Self> {
        let clean = self.sanitize()?;
        let filtered = match stage_id {
            "ambiguity.score" => TriageReceipt {
                clarity: clean.clarity,
                ..Default::default()
            },
            "decision.draft" => TriageReceipt {
                kind: clean.kind,
                priority: clean.priority,
                automation: clean.automation,
                split: clean.split,
                cause_unknown: clean.cause_unknown,
                ..Default::default()
            },
            "split.decompose" | "split.create" => TriageReceipt {
                child_count: clean.child_count,
                ..Default::default()
            },
            _ => TriageReceipt::default(),
        };
        (!filtered.is_empty()).then_some(filtered)
    }
}

/// Strips issue titles, bodies and human labels from a `desktop-triage` start request so only
/// fixed eligibility labels from PR #608 cross the wire.
pub fn sanitize_desktop_triage_issue(issue: &IssueContext) -> IssueContext {
    let mut labels = Vec::new();
    for raw in &issue.labels {
        if let Some(allowed) = allow_tamma_label(raw) {
            if !labels.iter().any(|existing| existing == allowed) {
                labels.push(allowed.to_owned());
            }
        }
    }
    IssueContext {
        title: SAFE_TRIAGE_ISSUE_TITLE.to_owned(),
        summary: String::new(),
        labels,
        language: None,
    }
}

/// Enforces the `desktop-triage` receipt field allowlist and closed label allowlist on an
/// existing [`StepReceipt`].
///
/// Only `status`, `review_approved` (on vote stages), `executed_role` (on AI turns; omitted on
/// bookkeeping and unknown stages), permitted `action_outcome` (`done` / `denied`), and the
/// stage's allowlisted `triage` fields survive.
/// Documents, notes, tests/lint flags, child summaries, unknown fields and un-allowlisted label
/// values are dropped.
pub fn sanitize_desktop_triage_receipt(stage_id: &str, receipt: &StepReceipt) -> StepReceipt {
    let review_approved = if is_desktop_triage_review_stage(stage_id) {
        receipt.review_approved
    } else {
        None
    };
    let triage = receipt
        .triage
        .as_ref()
        .and_then(|t| t.filter_for_stage(stage_id));
    let executed_role =
        if is_desktop_triage_stage(stage_id) && !is_desktop_triage_bookkeeping_stage(stage_id) {
            receipt.executed_role
        } else {
            None
        };
    let action_outcome = receipt
        .action_outcome
        .filter(|o| matches!(o, ActionOutcome::Done | ActionOutcome::Denied));
    StepReceipt {
        filed_issue: None,
        status: receipt.status,
        documents: Vec::new(),
        tests_passed: None,
        lint_passed: None,
        review_approved,
        notes: None,
        child_summaries: Vec::new(),
        triage,
        changed: None,
        action_outcome,
        action_key: None,
        requirements: None,
        debug: None,
        coding: None,
        review_issues: None,
        executed_role,
        acceptance: None,
        result: None,
        report: std::collections::BTreeMap::new(),
        hashes: std::collections::BTreeMap::new(),
        items: None,
        calls: None,
        reason_code: None,
        votes: None,
        targets: None,
    }
}

/// Builds a sanitized `desktop-triage` [`StepReceipt`] from arbitrary JSON by reading only
/// [`ALLOWED_RECEIPT_FIELDS`] and [`ALLOWED_TRIAGE_FIELDS`], dropping every unknown field
/// (titles, bodies, comments, paths, file names, free text) and every unknown label value.
pub fn sanitize_desktop_triage_receipt_json(stage_id: &str, raw: &Value) -> StepReceipt {
    let obj = raw.as_object();
    let status = obj
        .and_then(|m| m.get("status"))
        .and_then(|v| serde_json::from_value::<ReceiptStatus>(v.clone()).ok())
        .unwrap_or(ReceiptStatus::Failed);
    let review_approved = obj
        .and_then(|m| m.get("review_approved"))
        .and_then(Value::as_bool);
    let triage = obj
        .and_then(|m| m.get("triage"))
        .and_then(TriageReceipt::from_allowlisted_json);
    let executed_role = obj
        .and_then(|m| m.get("executed_role"))
        .and_then(|v| serde_json::from_value::<crate::protocol::CanonicalRole>(v.clone()).ok());
    let action_outcome = obj
        .and_then(|m| m.get("action_outcome"))
        .and_then(|v| serde_json::from_value::<ActionOutcome>(v.clone()).ok());
    sanitize_desktop_triage_receipt(
        stage_id,
        &StepReceipt {
            filed_issue: None,
            status,
            documents: Vec::new(),
            tests_passed: None,
            lint_passed: None,
            review_approved,
            notes: None,
            child_summaries: Vec::new(),
            triage,
            changed: None,
            action_outcome,
            action_key: None,
            requirements: None,
            debug: None,
            coding: None,
            review_issues: None,
            executed_role,
            acceptance: None,
            result: None,
            report: std::collections::BTreeMap::new(),
            hashes: std::collections::BTreeMap::new(),
            items: None,
            calls: None,
            reason_code: None,
            votes: None,
            targets: None,
        },
    )
}

/// Builds a `desktop-triage` [`StepReceipt`] from executed step outcomes at the point the
/// receipt is constructed, enforcing the field allowlist and PR #608 label allowlist.
///
/// Artifact bytes, document summaries, notes, paths, file names, issue titles/bodies and any
/// unknown label values are never included in the returned receipt.
pub fn build_desktop_triage_receipt(stage_id: &str, outcomes: Vec<CallOutcome>) -> StepReceipt {
    let mut status = ReceiptStatus::Succeeded;
    let rank = |s: ReceiptStatus| match s {
        ReceiptStatus::Succeeded => 0,
        ReceiptStatus::NeedsRevision => 1,
        ReceiptStatus::Failed => 2,
        ReceiptStatus::Blocked => 3,
    };
    let mut review_approved: Option<bool> = None;
    let mut triage = TriageReceipt::default();
    let mut executed_role = None;
    for o in outcomes {
        executed_role = o.executed_role.or(executed_role);
        let s = match o.status {
            CallStatus::Succeeded => ReceiptStatus::Succeeded,
            CallStatus::NeedsRevision => ReceiptStatus::NeedsRevision,
            CallStatus::Failed => ReceiptStatus::Failed,
            CallStatus::Blocked => ReceiptStatus::Blocked,
        };
        if rank(s) > rank(status) {
            status = s;
        }
        review_approved = match (review_approved, o.review_approved) {
            (None, next) => next,
            (acc, None) => acc,
            (Some(a), Some(b)) => Some(a && b),
        };
        if let Some(t) = &o.triage {
            triage.merge(t);
        }
    }
    let candidate = StepReceipt {
        filed_issue: None,
        status,
        documents: Vec::new(),
        tests_passed: None,
        lint_passed: None,
        review_approved,
        notes: None,
        child_summaries: Vec::new(),
        triage: triage.sanitize(),
        changed: None,
        action_outcome: None,
        action_key: None,
        requirements: None,
        debug: None,
        coding: None,
        review_issues: None,
        executed_role,
        acceptance: None,
        result: None,
        report: std::collections::BTreeMap::new(),
        hashes: std::collections::BTreeMap::new(),
        items: None,
        calls: None,
        reason_code: None,
        votes: None,
        targets: None,
    };
    sanitize_desktop_triage_receipt(stage_id, &candidate)
}

/// Whether a remote Brain cell run still exists on the cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellRunPresence {
    /// The cell still has the run (active, waiting, or completed normally).
    Exists,
    /// The cell explicitly reported the run is missing (expired under retention or unknown).
    Missing,
    /// Could not determine (cell offline / transient error); keep local markers untouched.
    Unknown,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::Artifact;
    use crate::protocol::DocumentKind;
    use serde_json::json;
    use zeroize::Zeroizing;

    #[test]
    fn desktop_triage_receipt_never_carries_issue_text_or_paths() {
        let title_canary = "CANARY-TITLE-PAYMENT-CRASH-9f81a";
        let body_canary = "CANARY-BODY-STACKTRACE-/home/alice/repo/src/payments.rs";

        let receipt = build_desktop_triage_receipt(
            "decision.draft",
            vec![CallOutcome {
                filed_issue: None,
                status: CallStatus::Succeeded,
                artifacts: vec![Artifact {
                    kind: DocumentKind::Plan,
                    bytes: Zeroizing::new(format!("{title_canary}\n{body_canary}").into_bytes()),
                    summary: format!("summary: {title_canary}"),
                }],
                tests_passed: Some(true),
                lint_passed: Some(true),
                review_approved: Some(true),
                note: Some(format!("failed on {body_canary}")),
                local_detail: Some(format!("local detail {title_canary}")),
                triage: Some(TriageReceipt {
                    clarity: Some("clear".into()),
                    kind: Some("tamma:backend-bug".into()),
                    priority: Some("HIGH".into()),
                    automation: Some("tamma-auto".into()),
                    split: Some(false),
                    child_count: Some(3),
                    cause_unknown: None,
                }),
                changed: None,
                action_outcome: None,
                executed_role: None,
                result: None,
                report: std::collections::BTreeMap::new(),
            }],
        );

        let wire = serde_json::to_value(&receipt).unwrap();
        let text = wire.to_string();
        assert!(!text.contains(title_canary), "title leaked: {text}");
        assert!(!text.contains(body_canary), "body/path leaked: {text}");
        assert!(!text.contains("payments.rs"), "filename leaked: {text}");

        // Only allowlisted top-level fields appear on the wire.
        let top_keys: Vec<&str> = wire
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        for key in &top_keys {
            assert!(
                ALLOWED_RECEIPT_FIELDS.contains(key),
                "unexpected top-level field {key}: {wire}"
            );
        }
        assert!(wire.get("documents").is_none());
        assert!(wire.get("notes").is_none());
        assert!(wire.get("tests_passed").is_none());
        assert!(wire.get("lint_passed").is_none());
        // `review_approved` is stripped on non-review stages.
        assert!(wire.get("review_approved").is_none());
        // `decision.draft` keeps only normalized kind/priority/automation/split.
        assert_eq!(
            wire["triage"],
            json!({
                "kind": "backend-bug",
                "priority": "p1",
                "automation": "auto",
                "split": false,
            })
        );
    }

    #[test]
    fn unknown_fields_and_unknown_labels_are_dropped() {
        let title_canary = "CANARY-ISSUE-TITLE-44b2";
        let body_canary = "CANARY-ISSUE-BODY-77c9";
        let raw = json!({
            "status": "succeeded",
            "title": title_canary,
            "body": body_canary,
            "comments": ["person comment with secret"],
            "path": "/home/bob/app/Cargo.toml",
            "notes": "provider_turn.failed",
            "documents": [{"kind": "plan", "sha256": "a".repeat(64), "byte_len": 10, "summary": "plan"}],
            "triage": {
                "clarity": "maybe-unclear",
                "kind": "enhancement",
                "priority": "super-urgent",
                "automation": "ship-it",
                "split": true,
                "splitReason": body_canary,
                "reasoning": title_canary,
                "free_text": "never allowed",
                "labels": ["bug", "custom-human-label"]
            }
        });

        let receipt = sanitize_desktop_triage_receipt_json("decision.draft", &raw);
        let wire = serde_json::to_value(&receipt).unwrap();
        let text = wire.to_string();
        assert!(!text.contains(title_canary), "{text}");
        assert!(!text.contains(body_canary), "{text}");
        assert!(!text.contains("enhancement"), "{text}");
        assert!(!text.contains("super-urgent"), "{text}");
        assert!(!text.contains("ship-it"), "{text}");
        assert!(!text.contains("Cargo.toml"), "{text}");
        assert!(!text.contains("custom-human-label"), "{text}");
        assert_eq!(
            wire,
            json!({
                "status": "succeeded",
                "triage": {
                    "split": true
                }
            })
        );
    }

    #[test]
    fn direct_triage_receipt_serialization_enforces_label_allowlist() {
        let dirty = TriageReceipt {
            clarity: Some("SECRET TITLE".into()),
            kind: Some("/home/alice/secret.txt".into()),
            priority: Some("p99".into()),
            automation: Some("human-label".into()),
            split: None,
            child_count: None,
            cause_unknown: None,
        };
        assert!(dirty.sanitize().is_none());
        let receipt = StepReceipt {
            filed_issue: None,
            status: ReceiptStatus::Succeeded,
            documents: Vec::new(),
            tests_passed: None,
            lint_passed: None,
            review_approved: None,
            notes: None,
            child_summaries: Vec::new(),
            triage: Some(dirty),
            changed: None,
            action_outcome: None,
            action_key: None,
            requirements: None,
            debug: None,
            coding: None,
            review_issues: None,
            executed_role: None,
            acceptance: None,
            result: None,
            report: std::collections::BTreeMap::new(),
            hashes: std::collections::BTreeMap::new(),
            items: None,
            calls: None,
            reason_code: None,
            votes: None,
            targets: None,
        };
        let wire = serde_json::to_value(&receipt).unwrap();
        assert_eq!(wire, json!({"status": "succeeded"}));
    }

    #[test]
    fn an_unknown_cause_rides_only_on_the_decision_draft() {
        let raw = json!({"kind": "backend-bug", "cause_unknown": true, "cause": "the CSV writer"});
        let parsed = TriageReceipt::from_allowlisted_json(&raw).unwrap();
        assert_eq!(parsed.cause_unknown, Some(true));
        let draft = build_desktop_triage_receipt(
            "decision.draft",
            vec![CallOutcome {
                status: CallStatus::Succeeded,
                triage: Some(parsed.clone()),
                ..Default::default()
            }],
        );
        assert_eq!(
            serde_json::to_value(&draft).unwrap(),
            json!({"status": "succeeded", "triage": {"kind": "backend-bug", "cause_unknown": true}})
        );
        let score = build_desktop_triage_receipt(
            "ambiguity.score",
            vec![CallOutcome {
                status: CallStatus::Succeeded,
                triage: Some(parsed),
                ..Default::default()
            }],
        );
        assert_eq!(
            serde_json::to_value(&score).unwrap(),
            json!({"status": "succeeded"})
        );
        // Only a boolean counts.
        let text = TriageReceipt::from_allowlisted_json(&json!({"cause_unknown": "yes"}));
        assert!(text.is_none());
    }

    #[test]
    fn stage_allowlist_routes_each_stage_and_fails_closed_on_unknown_stage() {
        let review = build_desktop_triage_receipt(
            "decision.review.security",
            vec![CallOutcome {
                status: CallStatus::Succeeded,
                review_approved: Some(true),
                triage: Some(TriageReceipt {
                    kind: Some("security-bug".into()),
                    ..Default::default()
                }),
                ..Default::default()
            }],
        );
        assert_eq!(
            serde_json::to_value(&review).unwrap(),
            json!({"status": "succeeded", "review_approved": true})
        );

        let score = build_desktop_triage_receipt(
            "ambiguity.score",
            vec![CallOutcome {
                status: CallStatus::Succeeded,
                triage: Some(TriageReceipt {
                    clarity: Some("AMBIGUOUS".into()),
                    kind: Some("feature".into()),
                    ..Default::default()
                }),
                ..Default::default()
            }],
        );
        assert_eq!(
            serde_json::to_value(&score).unwrap(),
            json!({"status": "succeeded", "triage": {"clarity": "ambiguous"}})
        );

        let split = build_desktop_triage_receipt(
            "split.decompose",
            vec![CallOutcome {
                status: CallStatus::Succeeded,
                triage: Some(TriageReceipt {
                    child_count: Some(4),
                    cause_unknown: None,
                    kind: Some("feature".into()),
                    ..Default::default()
                }),
                ..Default::default()
            }],
        );
        assert_eq!(
            serde_json::to_value(&split).unwrap(),
            json!({"status": "succeeded", "triage": {"child_count": 4}})
        );

        let unknown = build_desktop_triage_receipt(
            "custom.unknown",
            vec![CallOutcome {
                status: CallStatus::Succeeded,
                review_approved: Some(true),
                triage: Some(TriageReceipt {
                    clarity: Some("clear".into()),
                    ..Default::default()
                }),
                ..Default::default()
            }],
        );
        assert_eq!(
            serde_json::to_value(&unknown).unwrap(),
            json!({"status": "succeeded"})
        );
    }

    #[test]
    fn sanitize_issue_strips_title_body_and_human_labels() {
        let issue = IssueContext {
            title: "CANARY-TITLE-PRIVATE".into(),
            summary: "CANARY-BODY-PRIVATE /home/dev/secret.env".into(),
            labels: vec![
                "bug".into(),
                "my-team-label".into(),
                "TAMMA:FEATURE".into(),
                "tamma:auto".into(),
                "tamma:unknown-label".into(),
            ],
            language: Some("rust".into()),
        };
        let safe = sanitize_desktop_triage_issue(&issue);
        assert_eq!(safe.title, SAFE_TRIAGE_ISSUE_TITLE);
        assert!(safe.summary.is_empty());
        assert_eq!(safe.labels, vec!["tamma:feature", "tamma:auto"]);
        assert_eq!(safe.language, None);
    }

    #[test]
    fn pentester_and_split_review_stages_accept_votes_and_executed_role_while_bookkeeping_omits_it()
    {
        use crate::protocol::CanonicalRole;
        for (stage, role) in [
            ("decision.review.developer", CanonicalRole::Developer),
            ("decision.review.tester", CanonicalRole::Tester),
            ("decision.review.pentester", CanonicalRole::Pentester),
            ("decision.review.security", CanonicalRole::Pentester),
            ("decision.review.devops", CanonicalRole::Devops),
            ("split.review.product_owner", CanonicalRole::ProductOwner),
            ("split.review.tester", CanonicalRole::Tester),
            ("split.review.pentester", CanonicalRole::Pentester),
            ("split.review.devops", CanonicalRole::Devops),
            ("split.decide", CanonicalRole::Orchestrator),
        ] {
            assert!(is_desktop_triage_stage(stage), "{stage}");
            assert!(is_desktop_triage_review_stage(stage), "{stage}");
            let r = build_desktop_triage_receipt(
                stage,
                vec![CallOutcome {
                    status: CallStatus::Succeeded,
                    review_approved: Some(true),
                    executed_role: Some(role),
                    ..Default::default()
                }],
            );
            assert_eq!(
                serde_json::to_value(&r).unwrap(),
                json!({
                    "status": "succeeded",
                    "review_approved": true,
                    "executed_role": role.as_str(),
                }),
                "{stage}"
            );
        }

        // JSON sanitizer preserves canonical `executed_role` on AI stages, drops unknown
        // strings (like `"triager"` or paths), and omits `executed_role` on bookkeeping stages.
        let from_json = sanitize_desktop_triage_receipt_json(
            "decision.review.pentester",
            &json!({"status": "succeeded", "review_approved": false, "executed_role": "pentester"}),
        );
        assert_eq!(
            serde_json::to_value(&from_json).unwrap(),
            json!({"status": "succeeded", "review_approved": false, "executed_role": "pentester"})
        );
        let bad_role = sanitize_desktop_triage_receipt_json(
            "decision.review.pentester",
            &json!({"status": "succeeded", "review_approved": true, "executed_role": "triager"}),
        );
        assert_eq!(
            serde_json::to_value(&bad_role).unwrap(),
            json!({"status": "succeeded", "review_approved": true})
        );
        let bookkeeping = sanitize_desktop_triage_receipt_json(
            "labels.write",
            &json!({"status": "succeeded", "executed_role": "orchestrator"}),
        );
        assert_eq!(
            serde_json::to_value(&bookkeeping).unwrap(),
            json!({"status": "succeeded"})
        );
    }

    #[test]
    fn triage_sanitizer_preserves_done_and_denied_outcomes_and_strips_needs_approval() {
        for (raw_outcome, expected) in [
            ("denied", Some(json!("denied"))),
            ("done", Some(json!("done"))),
            ("needs_approval", None),
        ] {
            let safe = sanitize_desktop_triage_receipt_json(
                "triage.mark",
                &json!({
                    "status": "blocked",
                    "action_outcome": raw_outcome,
                    "action_key": "push",
                    "notes": "tracker_action.denied"
                }),
            );
            let wire = serde_json::to_value(&safe).unwrap();
            assert_eq!(
                wire.get("action_outcome"),
                expected.as_ref(),
                "{raw_outcome}"
            );
            assert!(wire.get("action_key").is_none(), "{wire}");
            assert!(wire.get("notes").is_none(), "{wire}");
        }
    }
}
