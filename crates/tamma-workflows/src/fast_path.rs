//! Small-task fast path: combines `research`, `ambiguity`, `plan`, `test_spec` (and optional
//! `ux_design`) into a single `brief` stage producing a [`DocumentTypeKey::WorkBrief`].
//!
//! All validators, done gates, asked-item checks, UX grounding checks and ambiguity
//! clarification cards run at full strength on each nested part; on acceptance the `WorkBrief`
//! splits into the standard per-stage accepted documents so every downstream stage works
//! unchanged.

use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use crate::documents::{DocumentTypeKey, ReferenceSets};
use crate::engine::{StageDef, StartParams};
use crate::lifecycle::{Settle, StageSpec};

pub(crate) mod investigation;

/// Stage id of the combined small-task planning stage.
pub const STAGE_ID: &str = "brief";
const PLANNER: &str = "planner";

/// Maximum request/brief length (in Unicode scalar values) eligible for the automatic heuristic.
pub const MAX_BRIEF_CHARS: usize = 12_000;

/// Maximum tracked file count in the repository eligible for the automatic heuristic.
pub const MAX_TRACKED_FILES: usize = 300;

const BRIEF_PROMPT: &str = "Produce one combined `work-brief` JSON document with `findings`, `ambiguity`, `plan`, `testSpec`, and (whenever `plan.tasks[].files` touches frontend/UI files) a grounded `ux` design brief. Score `ambiguity` from 0.0 to 1.0 against the internal threshold 0.5 (never ask the person for a threshold); set `recommendation` to `clarify` or `escalate` if genuine ambiguities block implementation. Bind every `testSpec.cases[].taskId` to a task id in `plan.tasks`. Give each `plan.tasks[].title` a short name of at most 200 characters; put the detail in its `testIntent` (at most 2,000) or in `plan.summary`. When approved requirements have acceptance criteria, cover every criterion in `plan.acceptanceTests` and deliver every asked item. Copy exact strings from the `tamma-exact-strings` list and acceptance criteria byte for byte, including spaces, quotes and arrows. In `testSpec`, put the literal in `expected` and describe unrelated rules such as case-insensitive sorting in `behavior`. Keep every field crisp and concise without repeating the requirements verbatim, keeping the whole brief compact (~5–8 KiB total): 3–5 one-line `findings` citing only key files, 3–5 crisp `plan.tasks` with concise 1-sentence `testIntent`, one short 1-sentence `testSpec` case per task (do not duplicate `plan.acceptanceTests` as long essays), and ultra-concise 1-phrase `ux` entries. Design `plan.acceptanceTests` and `testSpec` for fast, in-process unit/handler tests matching the project's existing test runner — test modules, HTTP handlers, Worker fetch/Durable Objects, and UI logic directly via in-process calls or lightweight stubs instead of spawning dev servers (`wrangler dev`, `vite`, etc.) or building headless-browser/CDP harnesses inside unit tests (Tamma runs automated headless browser checks in `visual_verify`). Do not edit project files.";

/// Builds the single `brief` stage replacing `research`, `ambiguity`, `plan`, and `test_spec`.
pub fn stage() -> StageDef {
    StageDef::Lifecycle {
        spec: Box::new(StageSpec {
            stage_id: STAGE_ID.into(),
            document_type: DocumentTypeKey::WorkBrief,
            role: PLANNER.into(),
            action: "plan-work".into(),
            brief: BRIEF_PROMPT.into(),
            input_stages: Vec::new(),
            reviewers: 0,
            subject: None,
            refs: ReferenceSets::default(),
            settle: Some(Settle::Team),
            skill: None,
        }),
        review_of: None,
    }
}

/// Reads the explicit `input.size` hint, if provided as a non-empty string.
fn input_size(p: &StartParams) -> Option<&str> {
    p.input
        .as_ref()
        .and_then(|i| i.get("size"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// True when the caller explicitly requested `input.size = "small"`.
pub(crate) fn explicit_small(p: &StartParams) -> bool {
    input_size(p).is_some_and(|s| s.eq_ignore_ascii_case("small"))
}

/// True when the request mentions migration, security, or multi-service work that must stay
/// on the full multi-stage planning path.
pub fn mentions_excluded_work(text: &str) -> bool {
    static MIGRATION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)\b((?:database|db|sql|sqlite|postgres(?:ql)?|mysql|table|column|schema)\s+(?:migration|migrations|change|upgrade|alter)|migrat(?:e|es|ed|ing)\s+(?:the\s+|our\s+)?(?:postgres(?:ql)?|mysql|sqlite|sql|database|db|schema|tables?|production)|alembic|flyway|liquibase|prisma\s+migrate|diesel\s+migration|sqlx\s+migrate|data\s+backfill)\b",
        )
        .expect("migration regex compiles")
    });
    static SECURITY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)\b(security|vulnerabilit(?:y|ies)|cve-\d+|auth(?:entication|orization)?|oauth|oidc|jwt|saml|rbac|abac|acl|encrypt(?:ion|ed|ing)?|decrypt(?:ion|ed|ing)?|cryptograph(?:y|ic)|hmac|tls|ssl|xss|csrf|ssrf|sqli|sql\s+injection|sandbox(?:ing)?|secret(?:s)?\s+(?:rotation|storage|keychain|leak|scan)|keychain|privilege\s+escalation|threat\s+model)\b",
        )
        .expect("security regex compiles")
    });
    static MULTI_SERVICE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)\b(multi[- ]?service|microservices?|cross[- ]?service|cross[- ]?repo|multi[- ]?repo|distributed\s+(?:lock|transaction|trace|tracing|consensus)|message\s+(?:broker|queue)|kafka|rabbitmq|nats|grpc|service\s+mesh|federat(?:ed|ion)|event\s+bus)\b",
        )
        .expect("multi-service regex compiles")
    });
    MIGRATION.is_match(text) || SECURITY.is_match(text) || MULTI_SERVICE.is_match(text)
}

/// Maximum stdout buffered from `git ls-files -z` before failing closed (256 KiB easily
/// covers <= 300 tracked paths without buffering massive monorepos).
const MAX_LS_FILES_BYTES: usize = 256 * 1024;
/// Hard timeout for the `git ls-files -z` repo-size probe.
const LS_FILES_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Counts git-tracked files under `root` via `tamma-git` (`git ls-files -z`) with
/// `SAFE_OPTIONS` (disabling `core.fsmonitor`, replace refs, ext protocol, etc.), a short
/// timeout, and bounded stdout. Returns `None` when git is unavailable, `root` is not a git
/// repository, the command fails/times out, or stdout is truncated (failing closed).
fn tracked_file_count(root: &Path) -> Option<usize> {
    let git = tamma_git::Git::system()
        .ok()?
        .with_defaults(tamma_git::repo_guard::SAFE_OPTIONS);
    let (out, truncated) = git
        .cmd(root)
        .args(["ls-files", "-z"])
        .timeout(LS_FILES_TIMEOUT)
        .run_allow_fail_bounded(MAX_LS_FILES_BYTES)
        .ok()?;
    if truncated || !out.success() {
        return None;
    }
    Some(
        out.stdout
            .split(|b| *b == 0)
            .filter(|entry| !entry.is_empty())
            .count(),
    )
}

fn is_small_by_heuristic(p: &StartParams, repo_path: Option<&Path>) -> bool {
    let brief_len = p.brief.as_deref().map_or(0, |s| s.chars().count());
    let original_req = p
        .input
        .as_ref()
        .and_then(|i| i.get("original_request"))
        .and_then(Value::as_str);
    let req_len = original_req.map_or(0, |s| s.chars().count());
    if brief_len.max(req_len) > MAX_BRIEF_CHARS {
        return false;
    }

    let combined = [p.title.as_deref(), p.brief.as_deref(), original_req]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n");
    if mentions_excluded_work(&combined) {
        return false;
    }

    let Some(root) = repo_path else {
        return false;
    };
    tracked_file_count(root).is_some_and(|n| n <= MAX_TRACKED_FILES)
}

/// Applies the small-task fast path to `stages` when eligible.
///
/// Eligibility:
/// - `stages` must contain all four planning stages (`research`, `ambiguity`, `plan`, `test_spec`).
/// - If `input.size` is explicitly set to `"small"`, the fast path activates.
/// - Otherwise (including omitted `size` or any other value such as `"large"`), the fixed
///   heuristic decides from the actual request and repository: brief <= 12,000 chars, <= 300
///   tracked files, and no migration, security, or multi-service work.
///
/// When activated, replaces `research`, `ambiguity`, `plan`, `test_spec` (and any inserted
/// `ux_design` stage) with a single `brief` stage and returns `true`.
pub(crate) fn apply(stages: &mut Vec<StageDef>, p: &StartParams, repo_path: Option<&Path>) -> bool {
    const REPLACED: &[&str] = &["research", "ambiguity", "plan", "test_spec"];
    if !REPLACED
        .iter()
        .all(|id| stages.iter().any(|s| s.id() == *id))
    {
        return false;
    }

    let eligible = match input_size(p) {
        Some(s) if s.eq_ignore_ascii_case("small") => true,
        _ => is_small_by_heuristic(p, repo_path),
    };
    if !eligible {
        return false;
    }

    let insert_at = stages
        .iter()
        .position(|s| s.id() == "research")
        .unwrap_or(0);
    stages.retain(|s| !REPLACED.contains(&s.id()) && s.id() != crate::ux_design::STAGE_ID);
    stages.insert(insert_at.min(stages.len()), stage());
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gridcalc run 8: the brief gave five task titles of 384 to 791 characters (the limit is
    /// 200), and the repair cost 1m32s. The brief says where the detail goes.
    #[test]
    fn the_brief_prompt_keeps_task_titles_short() {
        assert!(
            BRIEF_PROMPT.contains("`plan.tasks[].title` a short name of at most 200 characters")
        );
        assert!(BRIEF_PROMPT.contains("put the detail in its `testIntent`"));
        assert!(BRIEF_PROMPT.contains("Keep every field crisp and concise"));
        assert!(BRIEF_PROMPT.contains("fast, in-process unit/handler tests"));
        assert!(BRIEF_PROMPT.contains("one short 1-sentence `testSpec` case per task"));
    }

    #[test]
    fn excluded_work_detector_catches_migration_security_and_multiservice() {
        for excluded in [
            "Add database migration for invoices",
            "Run schema migration to add user_id",
            "Migrate the Postgres database to v2",
            "Fix XSS vulnerability in comments",
            "Add JWT authentication to API",
            "Coordinate multi-service checkout flow",
            "Publish events to Kafka message broker",
        ] {
            assert!(
                mentions_excluded_work(excluded),
                "should exclude: {excluded}"
            );
        }
        for small in [
            "Add a sort button to gridcalc",
            "Fix greeting formatting in src/greet.rs",
            "Add dark mode toggle to settings screen",
            "Format currency rows with arrow separator",
            "Support format 3 files and fix npm run migrate for local JSON files",
        ] {
            assert!(!mentions_excluded_work(small), "should allow: {small}");
        }
    }
}
