#![allow(clippy::disallowed_types)]
use tamma_decide::{
    ChatIntentState, ClarityState, DurationBucket, FailureClass, FileKind, IssueCategory,
    IssueSeverity, ReviewVerdict, RoleKind, SizeBucket, StageKind, ToolKind,
};

// The exhaustive match makes adding a category without a classification example a compile error.
macro_rules! classify_cases {
    ($kind:ident, $classify:expr, {$($variant:ident => $input:expr),+ $(,)?}) => {{
        for expected in [$($kind::$variant),+] {
            let input = match expected { $($kind::$variant => $input),+ };
            assert_eq!($classify(input), expected, "{input:?}");
        }
    }}
}

#[test]
fn roles_stages_and_failures_map_to_the_workflow_state_vocabulary() {
    classify_cases!(RoleKind, RoleKind::classify, {
        Researcher => "analyst", Planner => "plan", Architect => "designer", Implementer => " debugger ",
        Reviewer => "review", Tester => "QA", Writer => "docs", Lead => "coordinator", Other => ""
    });
    classify_cases!(StageKind, StageKind::classify, {
        Research => "findings", Ambiguity => "clarity", Plan => "plan", UxDesign => "ux-design",
        TestPlan => "test_plan", Implement => "code", VisualVerify => "visual-verify", Review => "review",
        DiffReview => "diff-review", Triage => "triage", Publish => "merge", Other => ""
    });
    classify_cases!(FailureClass, FailureClass::classify, {
        Compile => "build", Test => "unit tests", Lint => "format", Timeout => "deadline",
        ToolError => "runner", Network => "connection", Other => ""
    });
}

#[test]
fn review_labels_and_tool_names_map_to_closed_categories() {
    classify_cases!(ReviewVerdict, ReviewVerdict::classify, {
        Approve => Some(" approve "), RequestChanges => Some("request_changes"), Reject => Some("reject"), Other => None
    });
    classify_cases!(IssueCategory, IssueCategory::classify, {
        Correctness => Some("logic"), Security => Some("privacy"), Tests => Some("coverage"),
        Performance => Some("perf"), Architecture => Some("structure"), Style => Some("naming"),
        Docs => Some("documentation"), Other => None
    });
    classify_cases!(IssueSeverity, IssueSeverity::classify, {
        Blocking => Some("critical"), ShouldFix => Some("warning"), Nit => Some("low"), Other => None
    });
    classify_cases!(ToolKind, ToolKind::classify, {
        Shell => "terminal", Read => "glob", Edit => "patch", Web => "web_search",
        ExternalTool => "mcp__example__read", Other => ""
    });
    classify_cases!(FileKind, FileKind::classify_path, {
        Src => "src/main.rs", Test => "src/example.spec.ts", Config => "Cargo.lock",
        Ci => ".github/workflows/check.yml", Docs => "docs/index.md", Other => "icon.png"
    });
}

#[test]
fn text_sizes_count_characters_and_lines_at_every_boundary() {
    use SizeBucket::*;
    for bucket in [Tiny, Small, Medium, Large, Huge] {
        let (chars, lines) = match bucket {
            Tiny => (0..=199, 0..=3),
            Small => (200..=999, 4..=15),
            Medium => (1000..=3999, 16..=60),
            Large => (4000..=15999, 61..=200),
            Huge => (16000..=16001, 201..=202),
        };
        for n in [*chars.start(), *chars.end()] {
            let text = "é".repeat(n);
            assert_eq!(ChatIntentState::of(&text).message_size, bucket);
            assert_eq!(ClarityState::of(&text, false).brief_size, bucket);
        }
        for n in [*lines.start(), *lines.end()] {
            let text = "a\r\n".repeat(n);
            let clarity = ClarityState::of(&text, true);
            assert_eq!(clarity.line_count_bucket, bucket);
            assert!(clarity.has_findings);
            assert_eq!(ChatIntentState::of(&text).line_count_bucket, bucket);
        }
    }
}

#[test]
fn failure_durations_classify_both_ends_of_each_bucket() {
    classify_cases!(DurationBucket, DurationBucket::from_millis, {
        Under5s => 0, Under30s => 5000, Under2m => 30000, Under10m => 120000, Over10m => 600000
    });
    classify_cases!(DurationBucket, DurationBucket::from_millis, {
        Under5s => 4999, Under30s => 29999, Under2m => 119999, Under10m => 599999, Over10m => u64::MAX
    });
}

#[test]
fn each_decision_kind_offers_the_documented_choices_in_restrictiveness_order() {
    use tamma_decide::decision::{ChoiceSet, DecisionKind::*};
    for kind in [
        ToolApproval,
        PlanAcceptance,
        ReviewAcceptance,
        Failure,
        HelpRequest,
        Completion,
        PeerRequest,
    ] {
        let expected: &[&str] = match kind {
            ToolApproval => &["allow_once", "deny"],
            PlanAcceptance => &["accept", "request_revision"],
            ReviewAcceptance => &["accept", "request_revision", "reject"],
            Failure => &["retry", "debug", "switch_agent", "stop_escalate"],
            HelpRequest => &[],
            Completion => &["done", "not_finished"],
            PeerRequest => &["accept", "deny"],
            // The workflow forks (#204) rank alike; see `tests/workflow_forks.rs`.
            TriageSize | FailureRecovery | ReviewResult | VerifyRepair | NotificationLevel => {
                unreachable!("not listed above")
            }
        };
        let choices = ChoiceSet::for_kind(kind);
        assert_eq!(choices.kind, kind);
        let ids: Vec<_> = choices.options.iter().map(|o| o.id.as_str()).collect();
        assert_eq!(ids, expected, "{kind}");
        for (left, a) in choices.options.iter().enumerate() {
            for (right, b) in choices.options.iter().enumerate() {
                assert_eq!(
                    choices.is_at_least_as_restrictive(&a.id, &b.id),
                    left >= right
                );
            }
        }
    }
}
