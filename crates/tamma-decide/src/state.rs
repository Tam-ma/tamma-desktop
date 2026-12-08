//! Strictly typed abstract decision states.
//!
//! Every field of these states is a closed enum, boolean, or count — never free text, code,
//! commands, file paths, issue text, review comments, failure logs, or user messages. In
//! `full` context mode a point's real text travels beside its state, as untrusted data
//! (`crate::point_context`), never inside it.
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Abstract category of a touched file, classified locally from its path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    Src,
    Test,
    Config,
    Ci,
    Docs,
    Other,
}

impl FileKind {
    /// Classifies a repository path into an abstract category locally.
    /// The input path is never retained.
    pub fn classify_path(path: &str) -> Self {
        let norm = path.replace('\\', "/");
        let lower = norm.trim().to_ascii_lowercase();
        let file_name = lower.rsplit('/').next().unwrap_or(lower.as_str());

        if lower.contains("/.github/")
            || lower.starts_with(".github/")
            || lower.contains("/.circleci/")
            || lower.starts_with(".circleci/")
            || lower.contains("/.buildkite/")
            || lower.starts_with(".buildkite/")
            || file_name.contains("gitlab-ci")
            || file_name == "jenkinsfile"
            || file_name.starts_with("azure-pipelines")
        {
            return Self::Ci;
        }

        if lower.starts_with("docs/")
            || lower.contains("/docs/")
            || lower.ends_with(".md")
            || lower.ends_with(".mdx")
            || lower.ends_with(".rst")
            || lower.ends_with(".txt")
            || file_name.starts_with("readme")
            || file_name.starts_with("changelog")
            || file_name.starts_with("license")
        {
            return Self::Docs;
        }

        if lower.starts_with("test/")
            || lower.starts_with("tests/")
            || lower.contains("/test/")
            || lower.contains("/tests/")
            || lower.contains("/__tests__/")
            || file_name.contains(".test.")
            || file_name.contains(".spec.")
            || file_name.contains("_test.")
            || file_name.contains("_spec.")
            || file_name.starts_with("test_")
        {
            return Self::Test;
        }

        if lower.ends_with(".toml")
            || lower.ends_with(".yaml")
            || lower.ends_with(".yml")
            || lower.ends_with(".json")
            || lower.ends_with(".ini")
            || lower.ends_with(".cfg")
            || lower.ends_with(".conf")
            || lower.ends_with(".lock")
            || file_name.starts_with(".env")
            || file_name == "makefile"
            || file_name == "dockerfile"
            || file_name.starts_with("dockerfile.")
            || file_name.starts_with("tsconfig")
            || file_name.starts_with(".eslint")
            || file_name.starts_with(".prettier")
        {
            return Self::Config;
        }

        if matches!(
            file_name.rsplit_once('.').map(|(_, ext)| ext),
            Some(
                "rs" | "ts"
                    | "tsx"
                    | "js"
                    | "jsx"
                    | "mjs"
                    | "cjs"
                    | "svelte"
                    | "py"
                    | "go"
                    | "java"
                    | "kt"
                    | "kts"
                    | "swift"
                    | "c"
                    | "cc"
                    | "cpp"
                    | "h"
                    | "hpp"
                    | "rb"
                    | "php"
                    | "cs"
                    | "css"
                    | "scss"
                    | "html"
                    | "sql"
                    | "sh"
                    | "zsh"
                    | "bash"
            )
        ) {
            return Self::Src;
        }

        Self::Other
    }
}

/// Coarse size bucket (never exact prompt/file text).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SizeBucket {
    Tiny,
    Small,
    Medium,
    Large,
    Huge,
}

impl SizeBucket {
    pub fn from_chars(chars: usize) -> Self {
        match chars {
            0..=199 => Self::Tiny,
            200..=999 => Self::Small,
            1_000..=3_999 => Self::Medium,
            4_000..=15_999 => Self::Large,
            _ => Self::Huge,
        }
    }

    pub fn from_lines(lines: usize) -> Self {
        match lines {
            0..=3 => Self::Tiny,
            4..=15 => Self::Small,
            16..=60 => Self::Medium,
            61..=200 => Self::Large,
            _ => Self::Huge,
        }
    }
}

/// Coarse duration bucket for a failed operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DurationBucket {
    Under5s,
    Under30s,
    Under2m,
    Under10m,
    Over10m,
}

impl DurationBucket {
    pub fn from_millis(ms: u64) -> Self {
        match ms {
            0..=4_999 => Self::Under5s,
            5_000..=29_999 => Self::Under30s,
            30_000..=119_999 => Self::Under2m,
            120_000..=599_999 => Self::Under10m,
            _ => Self::Over10m,
        }
    }
}

/// Abstract agent role category (never custom user role strings).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoleKind {
    Researcher,
    Planner,
    Architect,
    Implementer,
    Reviewer,
    Tester,
    Writer,
    Lead,
    Other,
}

impl RoleKind {
    pub fn classify(role: &str) -> Self {
        match role.trim().to_ascii_lowercase().as_str() {
            "research" | "researcher" | "analyst" => Self::Researcher,
            "plan" | "planner" => Self::Planner,
            "architect" | "designer" => Self::Architect,
            "implement" | "implementer" | "coder" | "developer" | "debugger" => Self::Implementer,
            "review" | "reviewer" => Self::Reviewer,
            "test" | "tester" | "qa" => Self::Tester,
            "writer" | "docs" | "documenter" => Self::Writer,
            "lead" | "coordinator" => Self::Lead,
            _ => Self::Other,
        }
    }
}

/// Abstract workflow stage category.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageKind {
    Research,
    Ambiguity,
    Plan,
    UxDesign,
    TestPlan,
    Implement,
    VisualVerify,
    Review,
    DiffReview,
    Triage,
    Publish,
    Other,
}

impl StageKind {
    pub fn classify(stage_id: &str) -> Self {
        let lower = stage_id.trim().to_ascii_lowercase();
        if lower.contains("diff_review") || lower.contains("diff-review") {
            Self::DiffReview
        } else if lower.contains("visual_verify") || lower.contains("visual-verify") {
            Self::VisualVerify
        } else if lower.contains("review") {
            Self::Review
        } else if lower.contains("test_plan") || lower.contains("test-plan") {
            Self::TestPlan
        } else if lower.contains("research") || lower.contains("finding") {
            Self::Research
        } else if lower.contains("ambiguity") || lower.contains("clarity") {
            Self::Ambiguity
        } else if lower.contains("ux_design") || lower.contains("ux-design") {
            Self::UxDesign
        } else if lower.contains("plan") {
            Self::Plan
        } else if lower.contains("implement") || lower.contains("code") || lower.contains("fix") {
            Self::Implement
        } else if lower.contains("triage") {
            Self::Triage
        } else if lower.contains("publish") || lower.contains("merge") || lower.contains("pr") {
            Self::Publish
        } else {
            Self::Other
        }
    }
}

/// Abstract tool category. MCP tools (`mcp__<server>__<tool>`) always collapse to `ExternalTool`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    Shell,
    Read,
    Edit,
    Web,
    ExternalTool,
    Other,
}

impl ToolKind {
    pub fn classify(tool_name: &str) -> Self {
        let trimmed = tool_name.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("mcp__") || lower.starts_with("mcp:") {
            return Self::ExternalTool;
        }
        match lower.as_str() {
            "shell" | "bash" | "exec" | "terminal" | "command" => Self::Shell,
            "read" | "glob" | "grep" | "ls" | "view" | "find" => Self::Read,
            "edit" | "write" | "multiedit" | "notebookedit" | "patch" | "apply_patch" => Self::Edit,
            "webfetch" | "websearch" | "web_fetch" | "web_search" => Self::Web,
            _ => Self::Other,
        }
    }
}

/// Abstract tool operation category (never literal command arguments or paths).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolOperation {
    GitDiff,
    GitStatus,
    GitLog,
    GitShow,
    GitReset,
    /// Makes a commit: `git commit`, `commit-tree`, `update-ref`, `rebase --continue`, ….
    GitCommit,
    GitPush,
    GitClean,
    GitOther,
    FsList,
    FsRead,
    FsSearch,
    FsDelete,
    NetFetch,
    OtherShell,
    ToolRequest,
}

/// Local deterministic permission policy outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyDisposition {
    Run,
    Ask,
    Refuse,
}

/// Abstract review verdict category.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    Approve,
    RequestChanges,
    Reject,
    Other,
}

impl ReviewVerdict {
    pub fn classify(raw: Option<&str>) -> Self {
        match raw.map(str::trim) {
            Some("approve") => Self::Approve,
            Some("request_changes") => Self::RequestChanges,
            Some("reject") => Self::Reject,
            _ => Self::Other,
        }
    }
}

/// Whether a review came from an AI agent or a human.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewerKind {
    Agent,
    Human,
}

/// Abstract review issue severity tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueSeverity {
    Blocking,
    ShouldFix,
    Nit,
    Other,
}

impl IssueSeverity {
    pub fn classify(raw: Option<&str>) -> Self {
        match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("blocking" | "blocker" | "critical" | "error") => Self::Blocking,
            Some("should-fix" | "should_fix" | "major" | "warning" | "medium") => Self::ShouldFix,
            Some("nit" | "minor" | "style" | "suggestion" | "info" | "low") => Self::Nit,
            _ => Self::Other,
        }
    }
}

/// Abstract review issue category tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueCategory {
    Correctness,
    Security,
    Tests,
    Performance,
    Architecture,
    Style,
    Docs,
    Other,
}

impl IssueCategory {
    pub fn classify(raw: Option<&str>) -> Self {
        match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("correctness" | "bug" | "logic" | "functional") => Self::Correctness,
            Some("security" | "safety" | "auth" | "privacy") => Self::Security,
            Some("test" | "tests" | "testing" | "coverage") => Self::Tests,
            Some("performance" | "perf" | "efficiency") => Self::Performance,
            Some("architecture" | "design" | "structure" | "maintainability") => Self::Architecture,
            Some("style" | "formatting" | "naming" | "nit") => Self::Style,
            Some("docs" | "documentation" | "comments") => Self::Docs,
            _ => Self::Other,
        }
    }
}

/// Abstract metadata for one review issue (never IDs, descriptions, or paths).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewIssueTag {
    pub severity: IssueSeverity,
    pub category: IssueCategory,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_kind: Option<FileKind>,
}

/// Abstract failure classification (never error text, logs, or stack traces).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureClass {
    Compile,
    Test,
    Lint,
    Timeout,
    ToolError,
    Network,
    Other,
}

impl FailureClass {
    pub fn classify(code: &str) -> Self {
        let lower = code.trim().to_ascii_lowercase();
        if lower.contains("compile") || lower.contains("build") {
            Self::Compile
        } else if lower.contains("test") {
            Self::Test
        } else if lower.contains("lint") || lower.contains("format") || lower.contains("fmt") {
            Self::Lint
        } else if lower.contains("timeout") || lower.contains("deadline") {
            Self::Timeout
        } else if lower.contains("network")
            || lower.contains("unavailable")
            || lower.contains("rate_limited")
            || lower.contains("overloaded")
            || lower.contains("offline")
            || lower.contains("http")
            || lower.contains("connection")
        {
            Self::Network
        } else if lower.contains("tool")
            || lower.contains("provider")
            || lower.contains("auth")
            || lower.contains("workflow")
            || lower.contains("agent")
            || lower.contains("runner")
        {
            Self::ToolError
        } else {
            Self::Other
        }
    }
}

/// Abstract notification event class.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationClass {
    Finished,
    Failure,
    Approval,
}

/// P1 typed state: the chat message's coarse size. The message itself travels only as real
/// context (`full` mode); without it P1 is never sent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatIntentState {
    pub message_size: SizeBucket,
    pub line_count_bucket: SizeBucket,
}

impl ChatIntentState {
    pub fn of(message: &str) -> Self {
        Self {
            message_size: SizeBucket::from_chars(message.chars().count()),
            line_count_bucket: SizeBucket::from_lines(message.lines().count()),
        }
    }
}

/// P2 typed state: the issue brief's coarse size and whether research findings exist. The
/// issue text travels only as real context (`full` mode); without it P2 is never sent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClarityState {
    pub brief_size: SizeBucket,
    pub line_count_bucket: SizeBucket,
    pub has_findings: bool,
}

impl ClarityState {
    pub fn of(brief: &str, has_findings: bool) -> Self {
        Self {
            brief_size: SizeBucket::from_chars(brief.chars().count()),
            line_count_bucket: SizeBucket::from_lines(brief.lines().count()),
            has_findings,
        }
    }
}

/// Abstract P3 state: role category and coarse size buckets only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSizeState {
    pub role: RoleKind,
    pub task_size: SizeBucket,
    pub line_count_bucket: SizeBucket,
}

/// Abstract P4 state: action category, local policy disposition, and automation level only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalState {
    pub tool_kind: ToolKind,
    pub operation: ToolOperation,
    pub baseline: PolicyDisposition,
    pub autonomy_level: u8,
}

/// Abstract P5 state: counts, tags, file kinds, and reviewer kind only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewTriageState {
    pub verdict: ReviewVerdict,
    pub reviewer_kind: ReviewerKind,
    pub total_issues: u16,
    pub blocking_count: u16,
    pub should_fix_count: u16,
    pub nit_count: u16,
    pub prior_blocker_count: u16,
    pub same_subject_as_prior: bool,
    pub file_kinds_touched: BTreeSet<FileKind>,
    pub issues: Vec<ReviewIssueTag>,
    pub prior_blockers: Vec<ReviewIssueTag>,
}

/// Abstract P6 state: failure class, attempt count, stage category, touched file kinds, and duration bucket.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailureTriageState {
    pub failure_class: FailureClass,
    pub attempt_count: u16,
    pub stage: StageKind,
    pub stage_mutating: bool,
    pub touched_file_kinds: BTreeSet<FileKind>,
    pub duration: DurationBucket,
    pub retryable: bool,
    pub outcome_unknown: bool,
}

/// Abstract P7 state: event class only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationState {
    pub event_class: NotificationClass,
}

/// Strictly abstract state for shared decision-module evaluations (`JevDecider`, §12).
///
/// Contains only canonical shipped v2 action IDs (never arbitrary strings), closed enums,
/// autonomy levels, dial, traits, counts, and option count — zero commands, paths, names,
/// code, or `when` facts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleDecisionState {
    pub decision_kind: crate::decision::DecisionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_id: Option<String>,
    pub category: crate::decision::ActionCategory,
    pub level: u8,
    #[serde(default)]
    pub shipped_level: u8,
    #[serde(default)]
    pub level_source: crate::matrix::LevelSource,
    pub dial: u8,
    #[serde(default)]
    pub scope: crate::matrix::ActionScope,
    #[serde(default)]
    pub undo: crate::matrix::ActionUndo,
    #[serde(default)]
    pub affects: crate::matrix::ActionAffects,
    #[serde(default)]
    pub cost: crate::matrix::ActionCost,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub traits: BTreeSet<crate::decision::ActionTrait>,
    #[serde(default)]
    pub matched_by: crate::matrix::MatchedBy,
    #[serde(default)]
    pub facts_unknown: u16,
    #[serde(default)]
    pub counts: crate::decision::DecisionCounts,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<StageKind>,
    pub option_count: u8,
    /// Closed facts of a workflow fork (#204); absent for every other decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork: Option<crate::decision::ForkFacts>,
}

/// Strictly typed abstract state — the only data that can cross the network boundary to TypeSafe.
/// Contains zero free-text string fields so concrete content cannot be added by accident.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DecisionState {
    ChatIntent(ChatIntentState),
    Clarity(ClarityState),
    ModelSize(ModelSizeState),
    Approval(ApprovalState),
    ReviewTriage(ReviewTriageState),
    FailureTriage(FailureTriageState),
    Notification(NotificationState),
    Module(ModuleDecisionState),
    /// An orchestrator reasoning request; its abstract text travels in the question.
    Reasoning(crate::ReasoningState),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifiers_strip_concrete_paths_and_mcp_names() {
        assert_eq!(
            FileKind::classify_path("src/secret_billing.rs"),
            FileKind::Src
        );
        assert_eq!(
            FileKind::classify_path("tests/secret_billing_test.rs"),
            FileKind::Test
        );
        assert_eq!(
            FileKind::classify_path("apps/desktop/src/foo.test.ts"),
            FileKind::Test
        );
        assert_eq!(FileKind::classify_path("Cargo.toml"), FileKind::Config);
        assert_eq!(
            FileKind::classify_path(".github/workflows/ci.yml"),
            FileKind::Ci
        );
        assert_eq!(
            FileKind::classify_path("docs/user-guide/secret.md"),
            FileKind::Docs
        );
        assert_eq!(FileKind::classify_path("assets/logo.png"), FileKind::Other);

        assert_eq!(ToolKind::classify("Bash"), ToolKind::Shell);
        assert_eq!(ToolKind::classify("shell"), ToolKind::Shell);
        assert_eq!(
            ToolKind::classify("mcp__acme_corp__deploy_prod"),
            ToolKind::ExternalTool
        );
        assert_eq!(
            ToolKind::classify("MCP__internal__secret"),
            ToolKind::ExternalTool
        );
        assert_eq!(ToolKind::classify("custom_secret_tool"), ToolKind::Other);
    }
}
