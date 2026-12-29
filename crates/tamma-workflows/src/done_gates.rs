//! Verified done: what a run must show, measured on this computer, before it may say it is
//! done. A model's word never counts.
//!
//! The completion check ([`crate::completion`]) adds these checks over the landed change and
//! the commands it ran itself:
//!
//! | Check | Passes when |
//! |---|---|
//! | `tests_on_base` | the confirmed test and lint commands ran on the landed commit and exited 0 (exit codes and an output excerpt are kept here). A check whose script the change edited runs only once a person confirms it. |
//! | `tests_kept` | against the base commit: no test file deleted, no test removed, newly skipped or focused, no assertion dropped, unless the requirements allow it |
//! | `test_count` | an "add N tests" or "add tests for X" in the ask or the requirements is met by the tests the diff adds |
//! | `acceptance` | every acceptance criterion of the approved requirements has a test that names its id, added or changed by the change, in a suite that ran and passed, or a manual check a person recorded |
//! | `run_command` | a run or deploy command the requirements name (`deploy:local`) ran on the landed commit and exited 0, under the same confirmation rules |
//!
//! A run that fails a check is not done. It waits for the person with a `not_done` question
//! ([`hold`]), says "Not done: <checks>" in the thread, the events and its status, and never
//! reaches `completed`. The person can check again (a reply can record manual checks by
//! criterion id, or say "confirm" to allow the commands the question lists) or stop the run.
//!
//! **What stays here.** File names, commands, criteria text and output excerpts stay in the
//! run's local outputs (`done_evidence`). Events and the completion payload carry check ids,
//! pass or fail, counts and a hash of the evidence.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use regex::Regex;
use rusqlite::{params, Connection};
use serde::Serialize;
use serde_json::{json, Value};

use crate::devruns::trusted;
use crate::engine::WorkflowRow;
use crate::error::Result;
use crate::events::ev;
use crate::tasks::{create_task, open_bookmark, Gate, NewTask};

/// The escalation code and the question's subject of a run that is not done.
pub(crate) const NOT_DONE: &str = "not_done";
/// Durable event emitted when a person accepts a not-done run as is, overriding named checks.
pub const OVERRIDE_EVENT: &str = "WORKFLOW.COMPLETION.OVERRIDDEN";
/// Stable error code when a non-person tries to confirm or override a not-done run.
pub const OVERRIDE_PERSON_ONLY: &str = "COMPLETION.OVERRIDE.PERSON_ONLY";
/// The gate of the not-done question (resolving it resumes the run, like any escalation).
const GATE: &str = "user_escalation";
/// Bytes of a command's output kept as its excerpt (on this computer only).
const EXCERPT_CHARS: usize = 1_500;

// Keep the persisted check IDs and the list of known gates in sync.
macro_rules! done_gates {
    ($($gate:ident => $id:literal,)*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub(crate) enum DoneGate { $($gate,)* }

        impl DoneGate {
            pub(crate) const ALL: &'static [Self] = &[$(Self::$gate,)*];

            pub(crate) const fn id(self) -> &'static str {
                match self { $(Self::$gate => $id,)* }
            }

            pub(crate) fn parse(id: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|gate| gate.id() == id)
            }
        }
    };
}

done_gates! {
    EndState => "end_state",
    Tasks => "tasks",
    Review => "review",
    TestsOnBase => "tests_on_base",
    TestsOnHead => "tests_on_head",
    Landed => "landed",
    NothingWaiting => "nothing_waiting",
    AskCompleted => "ask_completed",
    VisualVerify => "visual_verify",
    TestsKept => "tests_kept",
    TestCount => "test_count",
    Acceptance => "acceptance",
    ExactStrings => "exact_strings",
    RunCommand => "run_command",
    DecisionGate => "decision_gate",
    BaseCurrent => "base_current",
    Premerge => "premerge",
    BranchPushed => "branch_pushed",
}

/// The reason of a check skipped until earlier checks pass: it says nothing about the work.
pub(crate) const SKIPPED: &str = "Skipped until earlier checks pass.";

/// The plan tasks' reason when no plan is on record. A repair round cannot make a plan, so
/// "Check again" re-runs the check only.
pub(crate) const NO_PLAN: &str = "No plan is on record for this run, so its tasks cannot be verified. A repair round cannot make one: stop this run and start it again to plan the work.";

/// A completion check's failing checks. A check skipped until earlier ones pass is left out
/// while another check failed.
pub(crate) fn failing_checks(check: &Value) -> Vec<&Value> {
    let mut failing: Vec<&Value> = check["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["ok"] != true)
        .collect();
    if failing.iter().any(|c| c["reason"] != SKIPPED) {
        failing.retain(|c| c["reason"] != SKIPPED);
    }
    failing
}

/// Where to resume to clear a check. Every new verification must choose a route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RepairRoute {
    /// An implementation or deliverable needs a revision.
    Revise,
    /// A review has findings or needs another verdict.
    AddressReview,
    /// Resume a skipped stage or a delivery effect.
    FinishStages,
    /// Show the outstanding person decision and respect its answer.
    ResolveDecision,
}

impl DoneGate {
    pub(crate) fn repair(self) -> (RepairRoute, &'static str) {
        use RepairRoute::*;
        match self {
            Self::EndState => (FinishStages, "Finish the unfinished workflow stages."),
            Self::Tasks => (Revise, "Finish the remaining plan tasks."),
            Self::Review => (
                AddressReview,
                "Address the outstanding review findings and obtain a fresh review.",
            ),
            Self::TestsOnBase => (
                Revise,
                "Correct the failures reported by the tests on the base branch.",
            ),
            Self::TestsOnHead => (
                Revise,
                "Correct the failures reported by the tests on the work branch.",
            ),
            Self::Landed => (
                FinishStages,
                "Prepare the verified work for landing through the workflow.",
            ),
            Self::NothingWaiting => (
                ResolveDecision,
                "Finish outstanding work and resolve pending decisions through their cards.",
            ),
            Self::AskCompleted => (
                Revise,
                "Complete the missing parts of the original request.",
            ),
            Self::VisualVerify => (Revise, "Fix the blocking screen check findings."),
            Self::TestsKept => (
                Revise,
                "Restore tests, assertions and coverage removed or disabled by the change.",
            ),
            Self::TestCount => (Revise, "Add the missing tests requested by the person."),
            Self::Acceptance => (
                Revise,
                "Add passing tests named for the uncovered acceptance criteria.",
            ),
            Self::ExactStrings => (
                Revise,
                "Add an enabled test that asserts the produced output equals or contains each asked exact string, written literally.",
            ),
            Self::RunCommand => (Revise, "Restore or fix the required run command."),
            Self::DecisionGate => (
                ResolveDecision,
                "Obtain the person’s confirmation of the verified result.",
            ),
            Self::BaseCurrent => (
                Revise,
                "Reconcile the work with the current integration base.",
            ),
            Self::Premerge => (Revise, "Fix the verification failures before merge."),
            Self::BranchPushed => (
                FinishStages,
                "Prepare the reviewed branch for a governed push.",
            ),
        }
    }
}

pub(crate) fn failed_gates(request: &Value) -> impl Iterator<Item = DoneGate> + '_ {
    request["failed_checks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(DoneGate::parse)
}

/// One acceptance criterion of the approved requirements.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Criterion {
    pub id: String,
    pub text: String,
}

/// The acceptance criteria listed under `## Acceptance criteria` (`- AC-1: …`). A criterion
/// without an id (or with a repeated one) is numbered by its position.
pub(crate) fn acceptance_criteria(doc: &str) -> Vec<Criterion> {
    let mut out: Vec<Criterion> = Vec::new();
    let mut inside = false;
    for line in doc.lines() {
        let t = line.trim();
        if let Some(heading) = t.strip_prefix("## ") {
            inside = heading.trim().eq_ignore_ascii_case("acceptance criteria");
            continue;
        }
        if !inside {
            continue;
        }
        let Some(item) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) else {
            continue;
        };
        let item = item.trim();
        if item.is_empty() || item.eq_ignore_ascii_case("none") {
            continue;
        }
        let (id, text) = match item.split_once(':') {
            Some((id, text)) if is_criterion_id(id) => (id.trim().to_owned(), text.trim()),
            _ => (String::new(), item),
        };
        let id = if id.is_empty()
            || id.eq_ignore_ascii_case("AC")
            || out.iter().any(|c| c.id.eq_ignore_ascii_case(&id))
        {
            format!("AC-{}", out.len() + 1)
        } else {
            id
        };
        out.push(Criterion {
            id,
            text: text.to_owned(),
        });
    }
    out
}

fn is_criterion_id(s: &str) -> bool {
    let s = s.trim();
    !s.is_empty()
        && s.len() <= 16
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && s.chars().any(|c| c.is_ascii_alphabetic())
}

/// Whether a criterion states *only* that the project's test suite and/or lint command passes
/// (for example `` "`npm test` exits successfully. [CONTRIBUTING.md:6] [asks ASK-25]" ``).
/// Such meta-criteria are verified directly by Tamma's passing test/lint run rather than
/// requiring a recursive unit test named after the criterion id. Any criterion that also
/// describes functional behaviour returns `false`.
fn is_suite_pass_criterion(text: &str) -> bool {
    // Strip trailing provenance/ask tags like `[CONTRIBUTING.md:6]` or `[asks ASK-25]`.
    let mut s = text.trim();
    while let Some(before) = s.strip_suffix(']') {
        let Some((head, _tag)) = before.rsplit_once('[') else {
            break;
        };
        s = head.trim_end();
    }
    let words: Vec<String> = s
        .split(|c: char| !c.is_ascii_alphanumeric() && c != ':' && c != '-')
        .map(|w| w.trim_matches(['-', ':']).to_ascii_lowercase())
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() || words.len() > 20 {
        return false;
    }
    const SUBJECT_WORDS: &[&str] = &[
        "test", "tests", "lint", "linter", "clippy", "pytest", "vitest", "jest", "suite",
    ];
    const PASS_WORDS: &[&str] = &[
        "pass",
        "passes",
        "passing",
        "succeed",
        "succeeds",
        "succeeding",
        "exit",
        "exits",
        "exiting",
        "clean",
        "cleanly",
        "successfully",
        "0",
    ];
    const ALLOWED_WORDS: &[&str] = &[
        "npm",
        "pnpm",
        "yarn",
        "bun",
        "cargo",
        "go",
        "dotnet",
        "uv",
        "run",
        "test",
        "tests",
        "lint",
        "linter",
        "clippy",
        "pytest",
        "vitest",
        "jest",
        "suite",
        "check",
        "checks",
        "command",
        "commands",
        "script",
        "scripts",
        "pass",
        "passes",
        "passing",
        "succeed",
        "succeeds",
        "succeeding",
        "exit",
        "exits",
        "exiting",
        "code",
        "status",
        "0",
        "zero",
        "no",
        "without",
        "error",
        "errors",
        "warning",
        "warnings",
        "clean",
        "cleanly",
        "successfully",
        "and",
        "both",
        "all",
        "the",
        "with",
        "on",
        "of",
        "existing",
        "new",
        "automated",
        "project",
        "landed",
        "commit",
        "main",
    ];
    let has_subject = words.iter().any(|w| SUBJECT_WORDS.contains(&w.as_str()));
    let has_pass = words.iter().any(|w| PASS_WORDS.contains(&w.as_str()));
    has_subject && has_pass && words.iter().all(|w| ALLOWED_WORDS.contains(&w.as_str()))
}

/// Matches a criterion's id in test code: `AC-1`, `ac_1`, `ac1` (any case), never `ac10`.
fn criterion_pattern(id: &str) -> Option<Regex> {
    // Runs of letters and of digits: "AC-1" and "AC1" are both ["AC", "1"].
    let mut parts: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut digit = None;
    for c in id.chars() {
        if !c.is_ascii_alphanumeric() {
            if !cur.is_empty() {
                parts.push(std::mem::take(&mut cur));
            }
            digit = None;
            continue;
        }
        let d = c.is_ascii_digit();
        if digit.is_some_and(|was| was != d) && !cur.is_empty() {
            parts.push(std::mem::take(&mut cur));
        }
        digit = Some(d);
        cur.push(c);
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    if parts.is_empty() {
        return None;
    }
    let body: Vec<String> = parts.iter().map(|p| regex::escape(p)).collect();
    Regex::new(&format!(
        r"(?i)(?:^|[^a-z0-9]){}(?:$|[^0-9])",
        body.join("[-_. ]?")
    ))
    .ok()
}

/// Whether `text` names the criterion `id`.
pub(crate) fn names_criterion(id: &str, text: &str) -> bool {
    criterion_pattern(id).is_some_and(|re| re.is_match(text))
}

/// The test name a criterion's acceptance test takes by convention: `AC-1` → `ac1`.
pub(crate) fn criterion_test_prefix(id: &str) -> String {
    id.chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase()
}

/// What a plan must say about the approved requirements (`doc`): every acceptance criterion
/// has an entry in `acceptanceTests` whose test is named with the criterion's id, and no entry
/// names a criterion the requirements do not have. Each problem is a repairable violation.
pub(crate) fn plan_acceptance_violations(
    doc: &str,
    plan: &Value,
) -> Vec<crate::documents::Violation> {
    use crate::documents::Violation;
    let criteria = acceptance_criteria(doc);
    if criteria.is_empty() {
        return Vec::new();
    }
    let planned: Vec<(&str, &str)> = plan["acceptanceTests"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| {
            (
                e["criterion"].as_str().unwrap_or_default(),
                e["test"].as_str().unwrap_or_default(),
            )
        })
        .collect();
    // An entry names the criterion with exactly its id, or else the one criterion whose id
    // matches it ignoring case and punctuation (AC-1 and ac1 alike, but never one of AC-1
    // and AC_1 for the other).
    let resolve = |id: &str| -> Option<usize> {
        criteria.iter().position(|c| c.id == id).or_else(|| {
            let mut loose = criteria
                .iter()
                .enumerate()
                .filter(|(_, c)| criterion_test_prefix(&c.id) == criterion_test_prefix(id));
            match (loose.next(), loose.next()) {
                (Some((i, _)), None) => Some(i),
                _ => None,
            }
        })
    };
    let mut out = Vec::new();
    for (index, c) in criteria.iter().enumerate() {
        let entries: Vec<&(&str, &str)> = planned
            .iter()
            .filter(|(id, _)| resolve(id) == Some(index))
            .collect();
        if entries.is_empty() {
            out.push(Violation::new(
                "PLAN.ACCEPTANCE_TEST_MISSING",
                "/acceptanceTests".into(),
                format!(
                    "Acceptance criterion {} has no planned test. Add {{\"criterion\": \"{}\", \"test\": \"{}_…\"}} to acceptanceTests and a task that writes that test.",
                    c.id,
                    c.id,
                    criterion_test_prefix(&c.id)
                ),
                true,
            ));
        } else if !entries.iter().any(|(_, test)| names_criterion(&c.id, test)) {
            out.push(Violation::new(
                "PLAN.ACCEPTANCE_TEST_UNNAMED",
                "/acceptanceTests".into(),
                format!(
                    "The planned test for {} must carry its id in its name, for example {}_….",
                    c.id,
                    criterion_test_prefix(&c.id)
                ),
                true,
            ));
        }
    }
    for (i, (id, _)) in planned.iter().enumerate() {
        if resolve(id).is_none() {
            out.push(Violation::new(
                "PLAN.UNKNOWN_CRITERION",
                format!("/acceptanceTests/{i}/criterion"),
                format!("The approved requirements have no acceptance criterion {id}."),
                true,
            ));
        }
    }
    out
}

fn number_word(w: &str) -> Option<u32> {
    Some(match w.to_ascii_lowercase().as_str() {
        "a" | "an" | "one" => 1,
        "two" => 2,
        "three" => 3,
        "four" => 4,
        "five" => 5,
        "six" => 6,
        "seven" => 7,
        "eight" => 8,
        "nine" => 9,
        "ten" => 10,
        n => n.parse().ok()?,
    })
}

/// How many new tests the ask or the requirements ask for: "add 3 tests" is 3, "add tests
/// for X" or "add a regression test" is 1. `None` when nothing asks for tests.
pub(crate) fn required_new_tests(texts: &[&str]) -> Option<u32> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(?:add|adds|adding|write|writes|writing|create|creating|include|including)\s+(?:at\s+least\s+)?(?:(?P<n>\d{1,3}|an?|one|two|three|four|five|six|seven|eight|nine|ten)\s+)?(?:(?:new|more|additional|extra)\s+)?(?P<words>(?:[a-z][a-z-]*\s+){0,2}?)tests?\b(?P<after>-?\s*[a-z]*)",
        )
        .expect("test count pattern")
    });
    const STOP: &[&str] = &[
        "the", "to", "this", "that", "our", "my", "your", "its", "of", "in", "on", "and", "or",
        "for", "with", "no", "any",
    ];
    const NOT_TESTS: &[&str] = &[
        "runner",
        "suite",
        "suites",
        "file",
        "files",
        "helper",
        "helpers",
        "framework",
        "setup",
        "config",
        "configuration",
        "util",
        "utils",
        "data",
        "fixture",
        "fixtures",
        "command",
        "script",
        "directory",
        "folder",
        "case",
    ];
    static WIRING_RE: OnceLock<Regex> = OnceLock::new();
    let wiring = WIRING_RE.get_or_init(|| {
        Regex::new(r"(?i)^-?\s*(?:to|into|in|on)\s+(?:the\s+|our\s+|a\s+)?(?:ci|pipeline|pipelines|workflow|workflows|build|job|jobs|github|actions|config|runner|suite|matrix|pre-commit|hooks?)\b")
            .expect("wiring pattern")
    });
    let mut need: Option<u32> = None;
    for text in texts {
        for caps in re.captures_iter(text) {
            let words = caps.name("words").map_or("", |m| m.as_str());
            if words
                .split_whitespace()
                .any(|w| STOP.contains(&w.to_ascii_lowercase().as_str()))
            {
                continue;
            }
            let after = caps
                .name("after")
                .map_or("", |m| m.as_str())
                .trim_start_matches('-')
                .trim()
                .to_ascii_lowercase();
            if NOT_TESTS.contains(&after.as_str()) {
                continue;
            }
            // "Add tests to CI": wiring existing tests somewhere, not writing new ones.
            let rest = caps.name("after").map_or("", |m| &text[m.start()..]);
            if wiring.is_match(rest) {
                continue;
            }
            let n = caps
                .name("n")
                .and_then(|m| number_word(m.as_str()))
                .unwrap_or(1);
            need = Some(need.map_or(n, |m| m.max(n)));
        }
    }
    need
}

/// Whether the requirements (or the ask) explicitly allow removing or skipping tests.
pub(crate) fn removal_allowed(texts: &[&str]) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(?:remove|removing|delete|deleting|drop|dropping|skip|skipping|disable|disabling|retire|retiring)\s+(?P<mid>(?:[a-z0-9_-]+\s+){0,3}?)tests?\b|\btests?\s+(?P<mid2>(?:[a-z0-9_-]+\s+){0,3}?)(?:can|may|should)\s+be\s+(?:removed|deleted|dropped|skipped|disabled|retired)\b",
        )
        .expect("removal pattern")
    });
    // The words between the verb and "tests" must describe the tests, not start a new clause
    // ("remove old retry logic and update tests" allows nothing).
    const CLAUSE: &[&str] = &[
        "and",
        "or",
        "then",
        "but",
        "so",
        "update",
        "updating",
        "fix",
        "fixing",
        "add",
        "adding",
        "keep",
        "keeping",
        "with",
        "logic",
        "code",
        "feature",
        "function",
        "functions",
    ];
    texts.iter().any(|text| {
        re.captures_iter(text).any(|caps| {
            let m = caps.get(0).expect("whole match");
            let mid = caps
                .name("mid")
                .or_else(|| caps.name("mid2"))
                .map_or("", |g| g.as_str())
                .to_ascii_lowercase();
            if mid.split_whitespace().any(|w| CLAUSE.contains(&w)) {
                return false;
            }
            let before = text[..m.start()].to_ascii_lowercase();
            let tail: String = before
                .chars()
                .rev()
                .take(14)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            let negated = ["not ", "n't ", "never ", "no ", "without "]
                .iter()
                .any(|n| tail.contains(n));
            let inner = m.as_str().to_ascii_lowercase();
            !negated && !inner.contains(" not ") && !inner.contains("never")
        })
    })
}

/// What a diff of the landed change does to the tests, read from the diff itself.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct TestDiff {
    /// Test files the change deleted (kept here).
    pub deleted_test_files: Vec<String>,
    /// Test cases added, net of those removed.
    pub added_tests: u32,
    /// Test cases removed, net of those added.
    pub removed_tests: u32,
    /// Skip or focus markers the change added (`#[ignore]`, `it.skip`, `xit`, `it.only` …).
    pub new_skips: u32,
    /// Assertions removed and neither moved nor replaced by a real assertion in the same file.
    pub removed_assertions: u32,
    /// The names of the test cases the change adds (or their marker line when unnamed);
    /// a criterion is covered by a test whose name names it.
    #[serde(skip)]
    pub added_cases: Vec<String>,
}

fn is_focus(t: &str) -> bool {
    t.starts_with("it.only(")
        || t.starts_with("test.only(")
        || t.starts_with("describe.only(")
        || t.starts_with("fit(")
        || t.starts_with("fdescribe(")
        || t.starts_with("ftest(")
}

/// A skip marker; a Rust attribute counts only as `#[ignore…]` or a `cfg_attr` that ignores.
fn is_skip_line(t: &str) -> bool {
    if t.starts_with("#[") {
        return t.contains("ignore") && (t.starts_with("#[ignore") || t.starts_with("#[cfg_attr"));
    }
    trusted::is_skip(t) || is_focus(t)
}

#[derive(Default)]
struct FileDiff {
    deleted: bool,
    added: Vec<String>,
    removed: Vec<String>,
    /// Where each hunk starts in `added` and `removed`: lines either side are not adjacent.
    added_hunks: Vec<usize>,
    removed_hunks: Vec<usize>,
}

fn rust_marker(t: &str) -> bool {
    t.starts_with("#[test]") || t.starts_with("#[tokio::test")
}

/// A test case one side of the diff declares: its name when it can be read, and its line.
#[derive(Debug, Clone)]
struct Case {
    name: Option<String>,
    line: String,
}

/// How a file's test cases are read, by its extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Syntax {
    /// Rust: `#[test]` and the `fn` after it.
    Rust,
    /// C# and the JVM languages (Java, Kotlin, Scala, Groovy): a test attribute or annotation
    /// and the method after it.
    Attributes,
    /// A language where `@Test`, `[Fact]` and `[Theory]` are never tests (a decorator or a
    /// list): JS/TS, Python, Go, Ruby.
    NoAttributes,
    /// Any other file: every marker `trusted::test_markers` knows, from its own line.
    Other,
}

impl Syntax {
    fn of(path: &str) -> Self {
        let ext = path
            .rsplit_once('.')
            .map_or(String::new(), |(_, e)| e.to_ascii_lowercase());
        match ext.as_str() {
            "rs" => Self::Rust,
            "cs" | "java" | "kt" | "kts" | "scala" | "groovy" => Self::Attributes,
            "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts" | "py" | "go" | "rb" => {
                Self::NoAttributes
            }
            _ => Self::Other,
        }
    }
}

/// How many lines after the one that opens a test call may hold its name (Prettier's
/// multi-line call puts it on the next line).
const NAME_LOOKAHEAD: usize = 8;

/// How many lines a `test.each([…])(` table may span before its call opens.
const TABLE_LOOKAHEAD: usize = 64;

/// A JS test call (`test(`, `it(`, `await test(`, `await t.test(`, `test.each(…)(`): its name
/// is its first argument, when that is a string literal.
fn js_call_marker(t: &str) -> bool {
    [
        "it(",
        "test(",
        "await test(",
        "await t.test(",
        "it.each",
        "test.each",
    ]
    .iter()
    .any(|m| t.starts_with(m))
}

/// `line` with its comments blanked out: string literals are kept whole, so `//` inside one is
/// not a comment. `in_block` carries a `/* … */` left open across lines. `backtick_escapes`:
/// whether `\` escapes inside backticks (a JS template does; a Kotlin backticked name does not).
fn strip_comments(line: &str, in_block: &mut bool, backtick_escapes: bool) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    let mut quote: Option<char> = None;
    while let Some(c) = chars.next() {
        if *in_block {
            if c == '*' && chars.peek() == Some(&'/') {
                chars.next();
                *in_block = false;
            }
            out.push(' ');
            continue;
        }
        if let Some(q) = quote {
            out.push(c);
            if c == '\\' && (q != '`' || backtick_escapes) {
                if let Some(e) = chars.next() {
                    out.push(e);
                }
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' | '`' => {
                quote = Some(c);
                out.push(c);
            }
            '/' if chars.peek() == Some(&'/') => break,
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                *in_block = true;
                out.push(' ');
            }
            _ => out.push(c),
        }
    }
    out
}

/// Where the test call opens in `code` (the marker line and the rest of its hunk, comments
/// blanked): the row and byte offset just after its `(`. When the callee (the text before the
/// first `(` or backtick, so a `.each` in the title or body does not count) is `it.each` or
/// `test.each`, the call first skips any TS generic (`it.each<[number]>(…)`) and its table
/// argument, `([…])` or a tagged template, which may span lines. Known limit: a backtick nested inside
/// a tagged-template table (`${`x`}`) closes the table early, and the call then has no name.
fn call_open(code: &[String]) -> Option<(usize, usize)> {
    let first = code.first()?;
    let callee_end = first.find(['(', '`'])?;
    let base = first[..callee_end]
        .split('<')
        .next()
        .unwrap_or_default()
        .trim();
    if base != "it.each" && base != "test.each" {
        return first.find('(').map(|i| (0, i + 1));
    }
    let (mut row, mut col) = (0, callee_end);
    let mut depth = 0u32;
    let mut quote: Option<char> = None;
    let mut started = false;
    while row < code.len() && row <= TABLE_LOOKAHEAD {
        let line = &code[row];
        let mut it = line[col..].char_indices().peekable();
        while let Some((i, c)) = it.next() {
            if let Some(q) = quote {
                if c == '\\' {
                    it.next();
                } else if c == q {
                    quote = None;
                    if q == '`' && depth == 0 {
                        started = true;
                    }
                }
                continue;
            }
            if started && depth == 0 {
                if c.is_whitespace() {
                    continue;
                }
                return (c == '(').then_some((row, col + i + 1));
            }
            match c {
                '\'' | '"' | '`' => quote = Some(c),
                '(' | '[' | '{' => {
                    depth += 1;
                    started = true;
                }
                ')' | ']' | '}' => {
                    // The scan starts on the opening `(` or backtick and stops when it closes,
                    // so depth never drops below zero.
                    depth = depth.saturating_sub(1);
                }
                _ => {}
            }
        }
        // A string left open at the end of a line is not carried on (but a template table is).
        if quote != Some('`') {
            quote = None;
        }
        row += 1;
        col = 0;
    }
    None
}

/// The name of the JS test call that `lines[0]` opens (`lines` runs to the end of its hunk):
/// the string literal that is the call's first argument, on the line that opens the call or
/// at most `NAME_LOOKAHEAD` lines on. Comments are skipped; any other code first means the
/// call has no name (its first argument is not a string).
fn js_call_name(lines: &[String], literal: &Regex) -> Option<String> {
    let mut in_block = false;
    let code: Vec<String> = lines
        .iter()
        .take(1 + TABLE_LOOKAHEAD + NAME_LOOKAHEAD)
        .map(|l| strip_comments(l, &mut in_block, true))
        .collect();
    let (opened, mut col) = call_open(&code)?;
    for line in code.iter().skip(opened).take(1 + NAME_LOOKAHEAD) {
        let rest = line[col..].trim_start();
        col = 0;
        if rest.is_empty() {
            continue;
        }
        return literal
            .captures(rest)
            .filter(|c| c.get(0).is_some_and(|m| m.start() == 0))
            .and_then(|c| (1..=3).find_map(|i| c.get(i)))
            .map(|m| m.as_str().to_owned());
    }
    None
}

/// The single hunk end: where the hunk holding line `n` of `len` lines ends (`hunks`: where
/// each hunk starts). The done gates read `-U0` diffs (see `completion.rs`), so lines either
/// side of a hunk boundary are not adjacent in the file.
fn hunk_end(hunks: &[usize], n: usize, len: usize) -> usize {
    hunks.iter().copied().find(|&h| h > n).unwrap_or(len)
}

/// The test cases a run of changed lines declares (`syntax`: the file's; `hunks`: where each
/// hunk starts in `lines`). A Rust `#[test]` takes its name from the `fn` that follows it; a
/// C#/JVM test attribute from the method after it (`attribute_case_name`) and a Spock feature
/// from its string name, read with comments taken out and a block comment carried across the
/// lines of a hunk, so a commented-out test declares nothing (any other marker in those files
/// reads as before, a `test(`/`it(` call as a JS call); a JS call (`it("…")`, `test(`) from its first argument, which may sit on a later
/// line of the same hunk; other runners from the marker line (`def test_…`, `func Test…`),
/// where in JS/TS, Python, Go and Ruby the C#/JVM markers start nothing
/// (`jvm_or_csharp_only_marker`). This is a line-based reading: a test inside `#if false`, a
/// raw string or a template, or inside a block comment opened in unchanged lines, is outside
/// it.
fn cases(lines: &[String], hunks: &[usize], syntax: Syntax) -> Vec<Case> {
    static LITERAL: OnceLock<Regex> = OnceLock::new();
    let literal_re = LITERAL.get_or_init(|| {
        Regex::new(r#""((?:[^"\\]|\\.)*)"|'((?:[^'\\]|\\.)*)'|`([^`]*)`"#)
            .expect("string literal pattern")
    });
    static NAME: OnceLock<Regex> = OnceLock::new();
    let name_re = NAME.get_or_init(|| {
        Regex::new(r#"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)|\bdef\s+(test[A-Za-z0-9_]*)|\bfunc\s+(Test[A-Za-z0-9_]*)|"((?:[^"\\]|\\.)*)"|'((?:[^'\\]|\\.)*)'|`([^`]*)`"#)
            .expect("test name pattern")
    });
    let name_of = |t: &str| {
        name_re.captures(t).and_then(|c| {
            (1..=6)
                .find_map(|i| c.get(i))
                .map(|m| m.as_str().to_owned())
        })
    };
    // C#/JVM lines with their comments out (a byte-order mark too). A block comment is carried
    // across lines within a hunk only: the unchanged lines between hunks may close it.
    let code: Vec<String> = if syntax == Syntax::Attributes {
        let mut in_block = false;
        lines
            .iter()
            .enumerate()
            .map(|(n, l)| {
                if hunks.binary_search(&n).is_ok() {
                    in_block = false;
                }
                strip_comments(l.trim_start_matches('\u{feff}'), &mut in_block, false)
                    .trim()
                    .to_owned()
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut out: Vec<Case> = Vec::new();
    let mut pending: Option<usize> = None;
    let mut hunk_start = 0;
    for (n, l) in lines.iter().enumerate() {
        if hunks.binary_search(&n).is_ok() {
            hunk_start = n;
        }
        let t = l.trim_start_matches('\u{feff}').trim_start();
        if syntax == Syntax::Rust {
            if rust_marker(t) {
                out.push(Case {
                    name: None,
                    line: t.to_owned(),
                });
                pending = Some(out.len() - 1);
            } else if let Some(i) = pending {
                if t.contains("fn ") {
                    out[i].name = name_of(t);
                    out[i].line = format!("{} {t}", out[i].line);
                    pending = None;
                }
            }
        } else if syntax == Syntax::Attributes {
            let t = &code[n];
            if attribute_marker(t) {
                // The hunk the marker sits in: its lines either side are the only ones adjacent.
                let end = hunk_end(hunks, n, lines.len());
                out.push(Case {
                    name: attribute_case_name(&code[hunk_start..n], t, &code[n + 1..end]),
                    line: t.clone(),
                });
            } else if js_call_marker(t) {
                // `test(`/`it(` (ScalaTest, Kotest) read as a JS call, as before: named by
                // its first argument, which may sit on a later line.
                out.push(js_call_case(lines, hunks, n, t, literal_re));
            } else if let Some(name) = spock_feature(t) {
                out.push(Case {
                    name: Some(name),
                    line: t.clone(),
                });
            } else if trusted::test_markers(t) > 0 {
                // Every other marker reads as before (ScalaTest and Kotest `test("…")`, …).
                out.push(Case {
                    name: name_of(t),
                    line: t.clone(),
                });
            }
        } else if js_call_marker(t) {
            out.push(js_call_case(lines, hunks, n, t, literal_re));
        } else if trusted::test_markers(t) > 0
            && !(syntax == Syntax::NoAttributes && jvm_or_csharp_only_marker(t))
        {
            out.push(Case {
                name: name_of(t),
                line: t.to_owned(),
            });
        }
    }
    out
}

/// The case a JS-style test call on line `n` (`t`, its text) declares: named by its first
/// argument (`js_call_name`, to the end of its hunk). An unnamed call is listed by its callee
/// alone, so an id in its comments, table or body does not name it either.
fn js_call_case(lines: &[String], hunks: &[usize], n: usize, t: &str, literal: &Regex) -> Case {
    let end = hunk_end(hunks, n, lines.len());
    let callee = t.split('(').next().unwrap_or(t);
    Case {
        name: js_call_name(&lines[n..end], literal),
        line: format!("{callee}("),
    }
}

/// The name of a Spock feature method declared on `t` (`def "AC-1 x"() {`): a method named
/// by a string, which only a Spock specification declares.
fn spock_feature(t: &str) -> Option<String> {
    static SPOCK: OnceLock<Regex> = OnceLock::new();
    let re = SPOCK.get_or_init(|| {
        Regex::new(r#"^def\s+(?:"((?:[^"\\]|\\.)*)"|'((?:[^'\\]|\\.)*)')\s*\("#)
            .expect("Spock feature pattern")
    });
    re.captures(t)
        .and_then(|c| c.get(1).or_else(|| c.get(2)))
        .map(|m| m.as_str().to_owned())
}

/// A line `trusted::test_markers` counts only for its C#/JVM syntax (`@Test…`, `[Fact…`,
/// `[Theory…`): in JS/TS, Python, Go or Ruby it is a decorator or a list, not a test.
fn jvm_or_csharp_only_marker(t: &str) -> bool {
    ["@Test", "[Fact", "[Theory"]
        .iter()
        .any(|p| t.starts_with(p))
}

/// How many lines after a C#/JVM test attribute may hold its method (other attributes,
/// comments and blank lines between).
const ATTRIBUTE_LOOKAHEAD: usize = 8;

/// A C# or JVM test attribute that starts a test case on the following method: xUnit
/// (`[Fact]`, `[Theory]`), NUnit (`[Test]`, `[TestCase(…)]`, `[TestCaseSource(…)]`), MSTest
/// (`[TestMethod]`, `[DataTestMethod]`) and JUnit or Kotlin (`@Test`, `@ParameterizedTest`,
/// `@RepeatedTest`).
fn attribute_marker(t: &str) -> bool {
    // The attribute's name ends at `]`, `(` or `,` (C#) or at `(`, a space or the line's end.
    let named = |prefix: &str, ends: &[char]| {
        t.strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(ends))
    };
    let cs = [
        "[Fact",
        "[Theory",
        "[Test",
        "[TestCase",
        "[TestCaseSource",
        "[TestMethod",
        "[DataTestMethod",
    ];
    let jvm = ["@Test", "@ParameterizedTest", "@RepeatedTest"];
    cs.iter().any(|p| named(p, &[']', '(', ','])) || jvm.iter().any(|p| named(p, &['(', ' ', '\t']))
}

/// The attributes or annotations that start `t` (`[A, B(…)]`, `@A @B(…)`), taken off: their
/// text, and the rest of the line. `None` when an attribute does not close on the line.
fn strip_attributes(t: &str) -> Option<(&str, &str)> {
    static ATTR: OnceLock<Regex> = OnceLock::new();
    let re = ATTR.get_or_init(|| {
        Regex::new(
            r#"^(?:\s*(?:\[(?:[^\]"]|"(?:[^"\\]|\\.)*")*\]|@[A-Za-z_][\w.]*(?:\s*\((?:[^()"]|"(?:[^"\\]|\\.)*"|\((?:[^()"]|"(?:[^"\\]|\\.)*")*\))*\))?))*\s*"#,
        )
        .expect("attribute pattern")
    });
    let end = re.find(t).expect("an empty run matches").end();
    let rest = &t[end..];
    // An attribute left open (`[InlineData(1,` or `@ValueSource(ints = {`) is not read on.
    if rest.starts_with('[') || rest.starts_with('@') {
        return None;
    }
    Some((&t[..end], rest))
}

/// The display name an attribute run gives its test: `DisplayName = "…"` (xUnit) or
/// `@DisplayName("…")` (JUnit). An empty one (`""`, or the start of a `"""` text block) is
/// none.
fn display_name(attributes: &str) -> Option<String> {
    static DISPLAY: OnceLock<Regex> = OnceLock::new();
    let re = DISPLAY.get_or_init(|| {
        Regex::new(r#"\bDisplayName\s*(?:=|\()\s*"((?:[^"\\]|\\.)*)""#)
            .expect("display name pattern")
    });
    first_nonempty(re, attributes)
}

/// The name a test attribute gives its own case: a display name, MSTest's
/// `[TestMethod("…")]` / `[DataTestMethod("…")]` or NUnit's `TestName = "…"`.
fn own_name(marker_attributes: &str) -> Option<String> {
    static OWN: OnceLock<Regex> = OnceLock::new();
    let re = OWN.get_or_init(|| {
        Regex::new(
            r#"(?:\bTestName\s*=|(?:^|[\[,])\s*(?:Data)?TestMethod\s*\()\s*"((?:[^"\\]|\\.)*)""#,
        )
        .expect("test name argument pattern")
    });
    first_nonempty(re, marker_attributes).or_else(|| display_name(marker_attributes))
}

/// The first non-empty string `re` captures in `text`.
fn first_nonempty(re: &Regex, text: &str) -> Option<String> {
    re.captures_iter(text)
        .map(|c| c[1].to_owned())
        .find(|s| !s.is_empty())
}

/// The name a method declaration on `t` declares (`public async Task AC_1_x(`,
/// `void ac1X(`, `fun \`AC-1 x\`(`), or `None` when `t` is not a declaration.
fn declared_method(t: &str) -> Option<String> {
    static DECL: OnceLock<Regex> = OnceLock::new();
    let re = DECL.get_or_init(|| {
        Regex::new(r"^((?:[\w<>\[\],.?]+\s+)+)([A-Za-z_]\w*|`[^`]+`)\s*(?:<[^>()]*>\s*)?\(")
            .expect("method declaration pattern")
    });
    const NOT_A_DECLARATION: [&str; 16] = [
        "return", "await", "throw", "new", "var", "val", "let", "if", "while", "for", "foreach",
        "switch", "using", "yield", "else", "case",
    ];
    let c = re.captures(t)?;
    let before: Vec<&str> = c[1].split_whitespace().collect();
    if before.iter().any(|w| NOT_A_DECLARATION.contains(w)) {
        return None;
    }
    Some(c[2].trim_matches('`').to_owned())
}

/// The name of the C#/JVM test whose attribute is `marker`: the name its own attribute gives
/// (`own_name`), else a display name in the attribute lines just above it or between it and
/// the method, else the method declared on the marker's line or on the next line of code
/// (`after`, at most `ATTRIBUTE_LOOKAHEAD` lines). Blank lines and other attributes are passed
/// over; any other code first means the attribute names nothing. No other attribute argument
/// names the test. `before`, `marker` and `after` are the hunk's lines with comments out.
fn attribute_case_name(before: &[String], marker: &str, after: &[String]) -> Option<String> {
    let (attrs, rest) = strip_attributes(marker)?;
    let own = own_name(attrs);
    let mut display: Option<String> = None;
    // The attribute run just above (another test's attributes end at its declaration).
    for t in before.iter().rev().take(ATTRIBUTE_LOOKAHEAD) {
        match strip_attributes(t) {
            _ if t.is_empty() => {}
            Some((attrs, "")) => display = display_name(attrs).or(display),
            _ => break,
        }
    }
    let mut decl = (!rest.is_empty()).then_some(rest);
    if decl.is_none() {
        for t in after.iter().take(ATTRIBUTE_LOOKAHEAD) {
            if t.is_empty() {
                continue;
            }
            let (attrs, rest) = strip_attributes(t)?;
            display = display_name(attrs).or(display);
            if !rest.is_empty() {
                decl = Some(rest);
                break;
            }
        }
    }
    let method = declared_method(decl?)?;
    Some(own.or(display).unwrap_or(method))
}

/// The paths a `git diff` touches, on either side of a rename.
pub(crate) fn changed_files(diff: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("diff --git a/") {
            if let Some((a, b)) = rest.rsplit_once(" b/") {
                for p in [a, b] {
                    if !out.iter().any(|o| o == p) {
                        out.push(p.to_owned());
                    }
                }
            }
        }
    }
    out
}

/// Reads `git diff -U0 -M <base> <landed>`: which test files went, the tests added and
/// removed, the skips added and the assertions dropped. A renamed file is not deleted.
/// `base_test_files` are the files that held tests at the base commit (a Rust file with
/// `#[test]`s outside a test path), so an edit there is read as a test edit.
///
/// Tests are matched by name across files, so a test moved elsewhere is neither removed nor
/// new, and adding one test never makes up for removing another elsewhere. Unnamed cases
/// (or a renamed one) are netted within their own file only.
pub(crate) fn test_diff(diff: &str, base_test_files: &[String]) -> TestDiff {
    let mut files: BTreeMap<String, FileDiff> = BTreeMap::new();
    let mut file = String::new();
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("diff --git a/") {
            file = rest.rsplit_once(" b/").map_or(rest, |(_, b)| b).to_owned();
            files.entry(file.clone()).or_default();
            continue;
        }
        if line.starts_with("deleted file mode") {
            files.entry(file.clone()).or_default().deleted = true;
            continue;
        }
        if line.starts_with("+++") || line.starts_with("---") {
            continue;
        }
        if line.starts_with("@@") {
            let f = files.entry(file.clone()).or_default();
            f.added_hunks.push(f.added.len());
            f.removed_hunks.push(f.removed.len());
            continue;
        }
        if let Some(text) = line.strip_prefix('+') {
            files
                .entry(file.clone())
                .or_default()
                .added
                .push(text.to_owned());
        } else if let Some(text) = line.strip_prefix('-') {
            files
                .entry(file.clone())
                .or_default()
                .removed
                .push(text.to_owned());
        }
    }
    let mut out = TestDiff::default();
    let norm = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut removed_asserts: BTreeMap<&String, Vec<String>> = BTreeMap::new();
    let mut added_asserts: BTreeMap<&String, Vec<String>> = BTreeMap::new();
    // Every named case added or removed anywhere: a name on both sides moved.
    let mut added_names: Vec<String> = Vec::new();
    let mut removed_names: Vec<String> = Vec::new();
    let mut per_file: Vec<(Vec<Case>, Vec<Case>)> = Vec::new();
    for (path, f) in &files {
        let rust = path.ends_with(".rs");
        let syntax = Syntax::of(path);
        let (added, removed) = (
            cases(&f.added, &f.added_hunks, syntax),
            cases(&f.removed, &f.removed_hunks, syntax),
        );
        added_names.extend(added.iter().filter_map(|c| c.name.clone()));
        removed_names.extend(removed.iter().filter_map(|c| c.name.clone()));
        let tests_here = trusted::is_test_path(path)
            || base_test_files.iter().any(|b| b == path)
            || (rust && !(added.is_empty() && removed.is_empty()));
        if !tests_here {
            // Skips count wherever they are added (in-file Rust tests live in `src`).
            out.new_skips += f
                .added
                .iter()
                .filter(|l| rust && is_skip_line(l.trim()))
                .count() as u32;
            continue;
        }
        if f.deleted {
            out.deleted_test_files.push(path.clone());
        }
        let mut in_attribute = false;
        for l in &f.added {
            let t = l.trim();
            if in_attribute {
                if t.contains("ignore") {
                    out.new_skips += 1;
                }
                if t.contains(']') {
                    in_attribute = false;
                }
            } else if t.starts_with("#[cfg_attr") && !t.contains(']') {
                in_attribute = true;
            }
            if is_skip_line(t) {
                out.new_skips += 1;
            }
            if trusted::is_assertion(t) {
                added_asserts.entry(path).or_default().push(norm(t));
            }
        }
        if !f.deleted {
            for l in &f.removed {
                let t = l.trim();
                if trusted::is_assertion(t) {
                    removed_asserts.entry(path).or_default().push(norm(t));
                }
            }
        }
        per_file.push((added, removed));
    }
    let take = |pool: &mut Vec<String>, name: &Option<String>| {
        name.as_ref()
            .and_then(|n| pool.iter().position(|p| p == n))
            .map(|i| pool.swap_remove(i))
            .is_some()
    };
    for (added, removed) in per_file {
        let new: Vec<Case> = added
            .into_iter()
            .filter(|c| !take(&mut removed_names, &c.name))
            .collect();
        let gone = removed
            .into_iter()
            .filter(|c| !take(&mut added_names, &c.name))
            .count() as u32;
        let new_n = new.len() as u32;
        out.added_tests += new_n.saturating_sub(gone);
        out.removed_tests += gone.saturating_sub(new_n);
        out.added_cases
            .extend(new.into_iter().map(|c| c.name.unwrap_or(c.line)));
    }
    // A removed assertion added back anywhere moved; the rest must be replaced by as many real
    // assertions added in the same file.
    let mut spare: Vec<(&String, String)> = added_asserts
        .iter()
        .flat_map(|(f, lines)| lines.iter().map(move |l| (*f, l.clone())))
        .collect();
    for (f, lines) in &removed_asserts {
        let mut left = 0u32;
        for l in lines {
            if let Some(i) = spare.iter().position(|(_, a)| a == l) {
                spare.swap_remove(i);
            } else {
                left += 1;
            }
        }
        let replacements = spare
            .iter()
            .filter(|(sf, l)| sf == f && !trusted::is_trivial_assertion(l))
            .count() as u32;
        out.removed_assertions += left.saturating_sub(replacements);
    }
    out
}

/// The run or deploy scripts the requirements (or the ask) name that the project's
/// `package.json` declares at the base or the landed commit (`scripts`): backticked names and
/// `npm|pnpm|yarn|bun [run] <name>`. Long-running scripts (`start`, `dev`, `serve`, `preview`)
/// and the test, lint and build checks are left out. A named script the change deleted stays
/// in the list, so its absence fails the gate instead of passing it.
pub(crate) fn named_run_scripts(texts: &[&str], scripts: &BTreeMap<String, String>) -> Vec<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"`(?:(?:npm|pnpm|yarn|bun)\s+(?:run\s+)?)?([A-Za-z0-9:_.\-]+)`|\b(?:npm|pnpm|yarn|bun)\s+(?:run\s+)?([A-Za-z0-9:_.\-]+)")
            .expect("script pattern")
    });
    let mut out: Vec<String> = Vec::new();
    for text in texts {
        for caps in re.captures_iter(text) {
            let Some(name) = caps
                .get(1)
                .or_else(|| caps.get(2))
                .map(|m| m.as_str().trim_end_matches(['.', ':', ',']))
            else {
                continue;
            };
            let lower = name.to_ascii_lowercase();
            let run_like = lower.starts_with("deploy")
                || lower.starts_with("smoke")
                || lower.starts_with("e2e")
                || lower.starts_with("run:")
                || lower.ends_with(":local")
                || lower.contains("deploy");
            let long_running = ["start", "dev", "serve", "preview", "watch"]
                .iter()
                .any(|p| lower == *p || lower.starts_with(&format!("{p}:")))
                || scripts
                    .get(name)
                    .is_some_and(|body| is_long_running_script_body(body));
            if run_like
                && !long_running
                && scripts.contains_key(name)
                && !out.iter().any(|n| n == name)
            {
                out.push(name.to_owned());
            }
        }
    }
    out
}

/// Whether a `package.json` script body invokes a long-running local server or watch process
/// (for example `"deploy:local": "wrangler dev --local"`), which never exits 0 on its own and
/// therefore cannot be verified by the one-shot `run_command` gate.
fn is_long_running_script_body(body: &str) -> bool {
    for segment in body.split([';', '&', '|']) {
        let raw_tokens: Vec<&str> = segment
            .split_whitespace()
            .map(|t| t.trim_matches(['"', '\'']))
            .filter(|t| !t.is_empty())
            .collect();
        if raw_tokens.is_empty() {
            continue;
        }
        // Skip leading shell `KEY=VAL` env assignments and `env` / package-runner launchers.
        let mut idx = 0;
        while idx < raw_tokens.len() {
            let tok = raw_tokens[idx];
            if tok == "env" || (tok.contains('=') && !tok.starts_with('-')) {
                idx += 1;
                continue;
            }
            let base = tok
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(tok)
                .to_ascii_lowercase();
            let base = base
                .strip_suffix(".cmd")
                .or_else(|| base.strip_suffix(".exe"))
                .unwrap_or(&base);
            if matches!(base, "npx" | "pnpx" | "bunx") {
                idx += 1;
                while idx < raw_tokens.len()
                    && (raw_tokens[idx].starts_with('-') || raw_tokens[idx] == "--")
                {
                    idx += 1;
                }
                continue;
            }
            if matches!(base, "npm" | "pnpm" | "yarn" | "bun")
                && raw_tokens
                    .get(idx + 1)
                    .is_some_and(|next| next.eq_ignore_ascii_case("exec"))
            {
                idx += 2;
                while idx < raw_tokens.len() && raw_tokens[idx] == "--" {
                    idx += 1;
                }
                continue;
            }
            break;
        }
        let Some(prog_raw) = raw_tokens.get(idx) else {
            continue;
        };
        let prog_lower = prog_raw
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(prog_raw)
            .to_ascii_lowercase();
        let prog = prog_lower
            .strip_suffix(".cmd")
            .or_else(|| prog_lower.strip_suffix(".exe"))
            .unwrap_or(&prog_lower);
        let rest = &raw_tokens[idx + 1..];
        let first_positional = rest
            .iter()
            .copied()
            .find(|t| !t.starts_with('-'))
            .map(str::to_ascii_lowercase);
        let has_watch_flag = rest
            .iter()
            .any(|t| matches!(t.to_ascii_lowercase().as_str(), "--watch" | "--serve"));
        if has_watch_flag {
            return true;
        }
        let is_server = match prog {
            "wrangler" => matches!(first_positional.as_deref(), Some("dev")),
            "next" => matches!(first_positional.as_deref(), Some("dev" | "start")),
            "vite" => matches!(
                first_positional.as_deref(),
                None | Some("dev" | "preview" | "serve")
            ),
            "nuxt" | "astro" | "svelte-kit" => {
                matches!(first_positional.as_deref(), Some("dev" | "preview"))
            }
            "remix" => matches!(first_positional.as_deref(), Some("dev")),
            "gatsby" => matches!(first_positional.as_deref(), Some("develop" | "serve")),
            "webpack" => matches!(first_positional.as_deref(), Some("serve")),
            "tsx" => matches!(first_positional.as_deref(), Some("watch")),
            "flask" => matches!(first_positional.as_deref(), Some("run")),
            "rails" => matches!(first_positional.as_deref(), Some("s" | "server")),
            "webpack-dev-server" | "nodemon" | "ts-node-dev" | "http-server" | "live-server"
            | "json-server" | "serve" | "uvicorn" | "gunicorn" => true,
            "npm" | "pnpm" | "yarn" | "bun" => {
                let script_arg = if first_positional.as_deref() == Some("run") {
                    rest.iter()
                        .copied()
                        .filter(|t| !t.starts_with('-'))
                        .nth(1)
                        .map(str::to_ascii_lowercase)
                } else {
                    first_positional
                };
                script_arg.as_deref().is_some_and(|s| {
                    ["start", "dev", "serve", "preview", "watch"]
                        .iter()
                        .any(|p| s == *p || s.starts_with(&format!("{p}:")))
                })
            }
            _ => false,
        };
        if is_server {
            return true;
        }
    }
    false
}

/// The `package.json` scripts (`name → command text`), empty when there is none.
pub(crate) fn package_scripts(package_json: Option<&str>) -> BTreeMap<String, String> {
    package_json
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|v| v["scripts"].as_object().cloned())
        .map(|m| {
            m.into_iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k, s.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}

/// Whether running `argv` on the landed commit runs code this change edited: a package script
/// (or its `pre`/`post` hook) that differs from the base, a script or argument naming a file
/// the change touched, the package manager's own settings, or a file that defines what the
/// command runs (a Makefile, `Cargo.toml`/`build.rs`, `tox.ini`, `conftest.py`, a Gradle or
/// Maven build, …). Launchers count as their program (`npm.cmd` is `npm`).
pub(crate) fn command_changed(
    argv: &[String],
    base: &BTreeMap<String, String>,
    landed: &BTreeMap<String, String>,
    changed: &[String],
) -> bool {
    let touched = |text: &str| {
        text.split(|c: char| c.is_whitespace() || "\"'=;&|()<>,".contains(c))
            .map(|t| t.trim_start_matches("./"))
            .any(|t| !t.is_empty() && changed.iter().any(|f| f == t))
    };
    if argv.iter().any(|a| touched(a)) {
        return true;
    }
    use tamma_core::check_definitions as defs;
    let Some(pm) = argv.first().map(|p| defs::program_name(p)) else {
        return false;
    };
    // The files that define what the command runs (a Makefile, `Cargo.toml` and `build.rs`,
    // `tox.ini`, a `conftest.py`, the package manager's settings, …). For a package manager,
    // `package.json` itself is judged by its scripts below.
    let definitions: Vec<&str> = defs::definition_files(argv)
        .iter()
        .copied()
        .filter(|d| *d != "package.json")
        .collect();
    if changed.iter().any(|f| defs::is_definition(f, &definitions)) {
        return true;
    }
    if !defs::PACKAGE_MANAGERS.contains(&pm.as_str()) {
        return false;
    }
    let name = match argv.get(1).map(String::as_str) {
        Some("run" | "run-script") => argv.get(2).map(String::as_str),
        Some("test" | "t") => Some("test"),
        Some(other) => Some(other),
        None => None,
    };
    let Some(name) = name else {
        return false;
    };
    let keys = [name.to_owned(), format!("pre{name}"), format!("post{name}")];
    if !base.contains_key(name) && !landed.contains_key(name) {
        // Not a script: the manager runs a binary or a built-in command.
        return false;
    }
    keys.iter().any(|k| base.get(k) != landed.get(k))
        || keys
            .iter()
            .filter_map(|k| landed.get(k))
            .any(|text| touched(text))
}

/// The package manager the landed tree's lockfile names (npm by default).
pub(crate) fn manager_for(lockfiles: &[&str], package_json: Option<&str>) -> String {
    if let Some(pm) = package_json
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|v| v["packageManager"].as_str().map(str::to_owned))
        .and_then(|s| s.split('@').next().map(str::to_owned))
        .filter(|s| ["npm", "pnpm", "yarn", "bun"].contains(&s.as_str()))
    {
        return pm;
    }
    for (file, pm) in [
        ("pnpm-lock.yaml", "pnpm"),
        ("yarn.lock", "yarn"),
        ("bun.lockb", "bun"),
        ("bun.lock", "bun"),
    ] {
        if lockfiles.contains(&file) {
            return pm.to_owned();
        }
    }
    "npm".to_owned()
}

/// A command's output excerpt, redacted, for the local evidence.
pub(crate) fn excerpt(output: &str) -> String {
    let redacted = tamma_core::redact::redact(output);
    let chars: Vec<char> = redacted.chars().collect();
    let start = chars.len().saturating_sub(EXCERPT_CHARS);
    chars[start..].iter().collect()
}

/// A person's answer to an earlier not-done question.
#[derive(Debug, Clone, Default)]
pub(crate) struct Answers {
    /// Criterion ids a person checked by hand: (id, by, at).
    pub manual: Vec<(String, String, String)>,
    /// Commands a person confirmed: the landed commit and the command's digest
    /// ([`argv_digest`]); the command itself is not kept on the question.
    pub confirmed: Vec<(String, String)>,
}

/// A command's digest, as the not-done question records the commands it asks about.
pub(crate) fn argv_digest(argv: &[String]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(
        serde_json::to_string(argv).unwrap_or_default().as_bytes(),
    ))
}

/// The sentences of a person's note that say something affirmatively: a sentence with a
/// negation ("I did not check AC-1", "cannot confirm") says nothing here.
fn affirmed(note: &str) -> Vec<&str> {
    static NEG: OnceLock<Regex> = OnceLock::new();
    let neg = NEG.get_or_init(|| {
        Regex::new(r"(?i)\b(?:not|no|never|cannot|cant|nor|without|unable|unconfirmed|unchecked|untested)\b|n['\u{2019}]t\b")
            .expect("negation pattern")
    });
    note.split(['.', ';', '!', '?', '\n'])
        .flat_map(|s| s.split(" but "))
        .filter(|s| !s.trim().is_empty() && !neg.is_match(s))
        .collect()
}

/// Where Tamma ran its own completion and pre-merge checks, as the agents that fix them read
/// it: a fresh checkout of the committed change, so that nobody asks the person which tree a
/// check saw.
pub(crate) fn checked_where(revision: &str) -> String {
    format!(
        "Tamma ran these checks itself, in a fresh checkout of commit {revision} (the change as committed on the run's branch: uncommitted or only staged edits were not part of it). Its full results are above; never ask the person for them."
    )
}

/// Whether a principal is a person (not the Orchestrator, an agent, a schedule, or automation).
pub(crate) fn by_person(principal: &str) -> bool {
    let trimmed = principal.trim();
    if trimmed.is_empty() || trimmed != principal {
        return false;
    }
    if trimmed == crate::tasks::LAWH_PRINCIPAL {
        return true;
    }
    !trimmed.starts_with("orc:")
        && trimmed != "orchestrator"
        && !crate::requirements::driver::is_agent_principal(trimmed)
        && !matches!(
            trimmed,
            "cancelled" | "automation" | "tutorial" | "devrun" | "rules" | "mcp" | "cron"
        )
        && ![
            "system",
            "provider:",
            "worker:",
            "tammad.",
            "devrun:",
            "automation:",
            "tutorial:",
            "rules:",
            "mcp:",
            "cron:",
        ]
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
}

/// Error code returned when a paired phone tries to approve a computer-only card
/// (package install or changed command).
pub(crate) const APPROVAL_COMPUTER_ONLY: &str = "APPROVAL.COMPUTER_ONLY";

/// True when `principal` identifies a paired remote device (phone or remote companion)
/// rather than a local Tamma Desktop session on this computer.
pub(crate) fn is_paired_device_principal(principal: &str) -> bool {
    tamma_core::origin::remote_device(principal.trim()).is_some()
}

/// Strict fail-closed allowlist of human principal forms permitted to confirm or override a
/// not-done run ("Accept as is", "Confirm completion", "Confirm and re-check").
pub(crate) fn is_person_override_principal(principal: &str) -> bool {
    if principal.is_empty() || principal != principal.trim() {
        return false;
    }
    if principal == crate::tasks::LAWH_PRINCIPAL {
        return true;
    }
    let has_nonempty_suffix = |prefix: &str| {
        principal
            .strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty() && !rest.chars().any(char::is_whitespace))
    };
    has_nonempty_suffix("local-uid:")
        || has_nonempty_suffix("device:")
        || has_nonempty_suffix("local:")
}

pub(crate) fn confirms_commands(note: &str) -> bool {
    static CONFIRM: OnceLock<Regex> = OnceLock::new();
    let confirm =
        CONFIRM.get_or_init(|| Regex::new(r"(?i)\bconfirm(?:s|ed)?\b").expect("confirm pattern"));
    affirmed(note).iter().any(|s| confirm.is_match(s))
}

pub(crate) fn needs_command_confirmation(request: &Value) -> bool {
    request["needs_confirmation"]
        .as_array()
        .is_some_and(|commands| !commands.is_empty())
}

/// Keep change requests from a repair reply. Checks the person attested to are
/// recorded against the original revision by `answers`.
pub(crate) fn remediation_feedback(request: &Value, note: &str) -> String {
    static MANUAL_CHECK: OnceLock<Regex> = OnceLock::new();
    let manual_check = MANUAL_CHECK.get_or_init(|| {
        Regex::new(r"(?i)^\s*(?:i\s+)?(?:manually\s+)?(?:checked|tested|verified|confirmed)\b")
            .expect("manual check pattern")
    });
    note.split_inclusive(['.', ';', '!', '?', '\n'])
        .filter(|sentence| {
            if needs_command_confirmation(request) && confirms_commands(sentence) {
                return false;
            }
            !(manual_check.is_match(sentence)
                && request["criteria_missing"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .any(|id| affirmed(sentence).iter().any(|s| names_criterion(id, s))))
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

/// The answers people gave to this run's not-done questions. A reply to "check again" whose
/// note names a criterion's id records a manual check of it; a note that says "confirm"
/// allows the commands that question listed, for the commit it named.
pub(crate) fn answers(conn: &Connection, wf: &WorkflowRow) -> Result<Answers> {
    let mut stmt = conn.prepare(
        "SELECT request, response, COALESCE(consumed_by, ''), COALESCE(closed_at, '')
         FROM bookmarks WHERE workflow_id = ?1 AND gate = ?2 AND subject_id = ?3
           AND response IS NOT NULL ORDER BY opened_at, attempt",
    )?;
    let rows = stmt.query_map(params![wf.workflow_id, GATE, NOT_DONE], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
        ))
    })?;
    let mut out = Answers::default();
    for row in rows {
        let (request, response, by, at) = row?;
        if !by_person(&by) {
            continue;
        }
        let request: Value = serde_json::from_str(&request).unwrap_or(Value::Null);
        let response: Value = serde_json::from_str(&response).unwrap_or(Value::Null);
        if !matches!(
            response["decision"].as_str(),
            Some("request_revision" | "accept" | "check_again")
        ) {
            continue;
        }
        let note = response["feedback"].as_str().unwrap_or_default();
        let said = affirmed(note);
        for id in request["criteria_missing"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if said.iter().any(|s| names_criterion(id, s)) {
                out.manual.push((id.to_owned(), by.clone(), at.clone()));
            }
        }
        if !is_paired_device_principal(&by)
            && (response["confirm_commands"] == true || confirms_commands(note))
        {
            let revision = request["revision"].as_str().unwrap_or_default().to_owned();
            for digest in request["needs_confirmation"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                out.confirmed.push((revision.clone(), digest.to_owned()));
            }
        }
    }
    Ok(out)
}

/// One person-authorized override of failing completion or pre-merge checks ("Accept as is").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub(crate) struct CompletionOverride {
    pub generation: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub implementation_head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    pub overridden_checks: Vec<String>,
    /// Only set for an exact-strings decision eligible for the next automatic fix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_also_holds_sha256: Option<String>,
    pub principal: String,
    pub bookmark_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub at: String,
}

fn current_implementation(wf: &WorkflowRow) -> Option<&Value> {
    wf.graph
        .iter()
        .find_map(|s| match s {
            crate::engine::StageDef::Implement { stage_id, .. } => wf.outputs.get(stage_id),
            _ => None,
        })
        .or_else(|| wf.outputs.get("implement"))
}

fn current_implementation_head(wf: &WorkflowRow) -> Option<&str> {
    current_implementation(wf)
        .and_then(|o| o["head"].as_str())
        .filter(|h| !h.is_empty())
}

/// All and only the failing literals, independent of proof order. An incomplete
/// proof or any other kind of failure must never match a person's decision.
pub(crate) fn input_also_holds(local: &Value) -> Option<Vec<&str>> {
    let mut literals = Vec::new();
    for proof in local["exact_proofs"].as_array()? {
        match proof["verdict"].as_str()? {
            "proven" => continue,
            "input_also_holds" => literals.push(proof["exact"].as_str().filter(|s| !s.is_empty())?),
            _ => return None,
        }
    }
    literals.sort_unstable();
    (!literals.is_empty()).then_some(literals)
}

/// Keep the literals local. Bind the digest to the run and comparison base as
/// well, so it cannot be used for a different change or a moved base.
fn input_also_holds_digest(wf: &WorkflowRow, local: &Value) -> Option<String> {
    use sha2::{Digest, Sha256};
    let base = crate::completion::comparison_base(wf, current_implementation(wf)?)?;
    let literals = input_also_holds(local)?;
    let bytes = serde_json::to_vec(&(&wf.workflow_id, base, literals))
        .expect("a tuple of strings always serializes");
    Some(hex::encode(Sha256::digest(bytes)))
}

/// This is a candidate until the other checks, including asked items, pass.
/// Keep it out of active_overrides_for: that lookup can skip proof collection.
pub(crate) fn carryable_exact_override(
    wf: &WorkflowRow,
    local: &Value,
) -> Option<CompletionOverride> {
    if wf.outputs.get("fix_rounds")? != 1 || !local["base"].is_null() {
        return None;
    }
    let head = current_implementation_head(wf)?;
    let last = wf.outputs.get("completion_overrides")?.as_array()?.last()?;
    let entry: CompletionOverride = serde_json::from_value(last.clone()).ok()?;
    let original = entry.revision.as_deref().filter(|s| !s.is_empty())?;
    if entry.generation != wf.generation
        || !is_person_override_principal(&entry.principal)
        || entry.stage.as_deref() != Some("before_merge")
        || entry.overridden_checks != [DoneGate::ExactStrings.id()]
        || entry.base.is_some()
        || entry.implementation_head.as_deref() != Some(original)
        || original == head
        || entry.input_also_holds_sha256.as_ref()? != &input_also_holds_digest(wf, local)?
    {
        return None;
    }
    Some(entry)
}

/// Only the fixed implementation that actually passed premerge with this
/// decision can reuse it at completion. The landed proofs must still match.
pub(crate) fn carried_on_head(wf: &WorkflowRow, local: &Value) -> Option<CompletionOverride> {
    let premerge = wf.outputs.get("premerge_check")?;
    let original = premerge["carried_from_revision"].as_str()?;
    if premerge["passed"] != true || premerge["revision"] != current_implementation_head(wf)? {
        return None;
    }
    carryable_exact_override(wf, local).filter(|entry| entry.revision.as_deref() == Some(original))
}

/// Active person-authorized overrides for `wf`'s current generation, implementation head,
/// optional checked commit `revision`, and optional moved `base` tip. Fails closed on any
/// mismatch or missing head/revision/base binding.
pub(crate) fn active_overrides_for(
    wf: &WorkflowRow,
    revision: Option<&str>,
    base: Option<&str>,
) -> Vec<CompletionOverride> {
    let head = current_implementation_head(wf);
    let revision = revision.filter(|r| !r.is_empty());
    let base = base.filter(|b| !b.is_empty());
    wf.outputs
        .get("completion_overrides")
        .and_then(|v| serde_json::from_value::<Vec<CompletionOverride>>(v.clone()).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|o| {
            if o.generation != wf.generation || !is_person_override_principal(&o.principal) {
                return false;
            }
            let ov_head = o.implementation_head.as_deref().filter(|s| !s.is_empty());
            match (ov_head, head) {
                (Some(a), Some(b)) if a == b => {}
                (None, None) => {}
                _ => return false,
            }
            let ov_rev = o.revision.as_deref().filter(|s| !s.is_empty());
            if let Some(cur_rev) = revision {
                let premerge_head_match = o.stage.as_deref() == Some("before_merge")
                    && ov_head.is_some_and(|h| head == Some(h));
                match ov_rev {
                    Some(r) if r == cur_rev => {}
                    Some(_) if premerge_head_match => {}
                    _ => return false,
                }
            } else if ov_rev.is_some() && ov_head.is_none() {
                return false;
            }
            let ov_base = o.base.as_deref().filter(|s| !s.is_empty());
            match (ov_base, base) {
                (Some(a), Some(b)) if a == b => {}
                (None, None) => {}
                (Some(_), None)
                    if o.stage.as_deref() == Some("before_merge") && ov_head.is_some() => {}
                _ => return false,
            }
            true
        })
        .collect()
}

/// The override covering `check_id`, if any. Overriding `tests_on_head` before merge also
/// covers `tests_on_base` on the merged result for the same generation and implementation head.
pub(crate) fn override_for<'a>(
    overrides: &'a [CompletionOverride],
    check_id: &str,
) -> Option<&'a CompletionOverride> {
    overrides.iter().find(|o| {
        o.overridden_checks.iter().any(|id| id == check_id)
            || (check_id == DoneGate::TestsOnBase.id()
                && o.overridden_checks
                    .iter()
                    .any(|id| id == DoneGate::TestsOnHead.id()))
    })
}

/// Audit explanation stored on a check overridden by a person.
pub(crate) fn override_reason(ov: &CompletionOverride, check_id: &str) -> String {
    match ov.note.as_deref().filter(|n| !n.trim().is_empty()) {
        Some(note) => format!(
            "Accepted as is by {} (overrode {check_id}): {note}",
            ov.principal
        ),
        None => format!("Accepted as is by {} (overrode {check_id}).", ov.principal),
    }
}

/// Compact audit summary of overrides for event payloads and completion evidence (no nulls).
pub(crate) fn override_evidence(overrides: &[CompletionOverride]) -> Vec<Value> {
    overrides
        .iter()
        .map(|o| {
            let mut v = json!({
                "overridden_checks": o.overridden_checks,
                "principal": o.principal,
                "bookmark_id": o.bookmark_id,
                "at": o.at,
            });
            if let Some(stage) = o.stage.as_deref().filter(|s| !s.is_empty()) {
                v["stage"] = json!(stage);
            }
            if let Some(rev) = o.revision.as_deref().filter(|r| !r.is_empty()) {
                v["revision"] = json!(rev);
            }
            if let Some(base) = o.base.as_deref().filter(|b| !b.is_empty()) {
                v["base"] = json!(base);
            }
            if let Some(note) = o.note.as_deref().filter(|n| !n.is_empty()) {
                v["note"] = json!(note);
            }
            v
        })
        .collect()
}

/// Records a person's "Accept as is" override durably on the workflow and emits
/// [`OVERRIDE_EVENT`].
pub(crate) fn record_override(
    tx: &Connection,
    wf: &WorkflowRow,
    bookmark: &crate::tasks::Bookmark,
    principal: &str,
    feedback: Option<&str>,
    now: &str,
) -> Result<CompletionOverride> {
    let mut overridden_checks: Vec<String> = Vec::new();
    for id in bookmark.request["failed_checks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if !id.is_empty() && !overridden_checks.iter().any(|seen| seen == id) {
            overridden_checks.push(id.to_owned());
        }
    }
    let implementation_head = current_implementation_head(wf).map(str::to_owned);
    let revision = bookmark.request["revision"]
        .as_str()
        .filter(|r| !r.is_empty())
        .map(str::to_owned)
        .or_else(|| implementation_head.clone());
    let base = bookmark.request["base"]
        .as_str()
        .filter(|b| !b.is_empty())
        .map(str::to_owned);
    let stage = bookmark.request["stage"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let note = feedback
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| tamma_core::redact::sanitize(s, 512))
        .filter(|s| !s.is_empty());
    // The implementation step discards done_evidence when the head changes.
    // Save the scope of the decision now, while the question and proofs agree.
    // The decision's stage, checks and base are checked where it is reused
    // (`carryable_exact_override`); here only the evidence must be this card's.
    let input_also_holds_sha256 = wf.outputs.get("done_evidence").and_then(|local| {
        let head = implementation_head.as_deref()?;
        if bookmark.generation != wf.generation
            || bookmark.request["revision"] != head
            || local["revision"] != head
            || local["stage"] != "before_merge"
            || !local["base"].is_null()
            || wf.outputs.contains_key("fix_rounds")
        {
            return None;
        }
        input_also_holds_digest(wf, local)
    });
    let entry = CompletionOverride {
        generation: wf.generation,
        revision: revision.clone(),
        base: base.clone(),
        implementation_head,
        stage: stage.clone(),
        overridden_checks: overridden_checks.clone(),
        input_also_holds_sha256,
        principal: principal.to_owned(),
        bookmark_id: bookmark.bookmark_id.clone(),
        note: note.clone(),
        at: now.to_owned(),
    };
    let mut all: Vec<CompletionOverride> = wf
        .outputs
        .get("completion_overrides")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    all.push(entry.clone());
    tx.execute(
        "UPDATE workflows SET outputs = json_set(
            json_remove(outputs, '$.completion_check', '$.premerge_check'),
            '$.completion_overrides', json(?2)
         ) WHERE workflow_id = ?1",
        params![wf.workflow_id, serde_json::to_string(&all)?],
    )?;
    let mut payload = json!({
        "workflow_id": wf.workflow_id,
        "project_id": wf.project_id,
        "origin": crate::engine::run_origin(wf),
        "generation": wf.generation,
        "overridden_checks": overridden_checks,
        "principal": principal,
        "bookmark_id": bookmark.bookmark_id,
    });
    if let Some(rev) = revision {
        payload["revision"] = json!(rev);
    }
    if let Some(digest) = &entry.input_also_holds_sha256 {
        payload["input_also_holds_sha256"] = json!(digest);
    }
    if let Some(base) = base {
        payload["base"] = json!(base);
    }
    if let Some(stage) = stage {
        payload["stage"] = json!(stage);
    }
    if let Some(note) = note {
        payload["note"] = json!(note);
    }
    ev(OVERRIDE_EVENT, payload)
        .tag("workflowId", &wf.workflow_id)
        .tag("projectId", &wf.project_id)
        .emit(tx)?;
    Ok(entry)
}

/// True when the not-done card specifically held back *verification* commands (`tests_on_head` /
/// `lint`) awaiting confirmation (as opposed to only a deploy/run command alongside an independent
/// failure). Legacy bookmarks without `verification_needs_confirmation` fall back to
/// `needs_command_confirmation`.
fn verification_command_needs_confirmation(request: &Value) -> bool {
    match request
        .get("verification_needs_confirmation")
        .and_then(Value::as_bool)
    {
        Some(flag) => flag,
        None => needs_command_confirmation(request),
    }
}

/// Check ids from earlier not-done questions of `workflow_id` where a person already sent
/// work back (`request_revision` or `check_again`, excluding verification-confirmation-only cards).
/// Persists across generation bumps so `premerge_gate` never runs a second automatic fix round
/// for checks the person already sent back.
pub(crate) fn person_sent_back_checks(
    tx: &Connection,
    workflow_id: &str,
) -> Result<std::collections::HashSet<String>> {
    let mut stmt = tx.prepare(
        "SELECT request, response, COALESCE(consumed_by, '')
         FROM bookmarks
         WHERE workflow_id = ?1 AND gate = ?2 AND subject_id = ?3
           AND response IS NOT NULL",
    )?;
    let rows = stmt.query_map(params![workflow_id, GATE, NOT_DONE], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    let mut out = std::collections::HashSet::new();
    for row in rows {
        let (req_raw, resp_raw, by) = row?;
        if !by_person(&by) {
            continue;
        }
        let request: Value = serde_json::from_str(&req_raw).unwrap_or(Value::Null);
        if verification_command_needs_confirmation(&request)
            || request["confirm_completion"] == true
        {
            continue;
        }
        let response: Value = serde_json::from_str(&resp_raw).unwrap_or(Value::Null);
        if !matches!(
            response["decision"].as_str(),
            Some("request_revision" | "check_again")
        ) {
            continue;
        }
        for id in request["failed_checks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if !id.is_empty() {
                out.insert(id.to_owned());
            }
        }
    }
    Ok(out)
}

/// Whether the person confirmed completion (via "Confirm completion" or a completion-stage
/// "Accept as is" override) in the current generation.
pub(crate) fn confirmed_completion(conn: &Connection, wf: &WorkflowRow) -> Result<bool> {
    let mut stmt = conn.prepare(
        "SELECT consumed_by FROM bookmarks WHERE workflow_id = ?1 AND generation = ?2
         AND gate = ?3 AND subject_id = ?4
         AND (
             (json_extract(request, '$.confirm_completion') = 1 AND json_extract(response, '$.decision') = 'accept')
             OR (
                 json_extract(response, '$.override_checks') = 1
                 AND COALESCE(json_extract(request, '$.stage'), '') != 'before_merge'
             )
         )",
    )?;
    let rows = stmt.query_map(
        params![wf.workflow_id, wf.generation, GATE, NOT_DONE],
        |r| r.get::<_, String>(0),
    )?;
    for row in rows {
        if is_person_override_principal(&row?) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn declined(conn: &Connection, wf: &WorkflowRow) -> Result<bool> {
    let last: Option<String> = conn
        .query_row(
            "SELECT response FROM bookmarks WHERE workflow_id = ?1 AND gate = ?2 AND subject_id = ?3
             ORDER BY attempt DESC LIMIT 1",
            params![wf.workflow_id, GATE, NOT_DONE],
            |r| r.get::<_, Option<String>>(0),
        )
        .unwrap_or(None);
    Ok(last
        .and_then(|r| serde_json::from_str::<Value>(&r).ok())
        .is_some_and(|r| r["decision"] == "reject"))
}

/// Everything the gates read, measured on this computer.
#[derive(Debug, Default)]
pub(crate) struct Inputs<'a> {
    /// The change is on the base branch (or its merged pull request) and its tests ran there.
    pub landed: bool,
    /// The confirmed test (and lint) commands passed on the landed commit.
    pub tests_passed: bool,
    /// Tests the runner counted on the landed commit (`None` when its summary is unknown).
    pub tests_counted: Option<u32>,
    pub requirements: Option<&'a str>,
    /// The ask: the original request and the person's messages.
    pub ask: Vec<&'a str>,
    /// `git diff -U0 -M <base> <landed>`; `None` when it could not be read.
    pub diff: Option<&'a str>,
    /// Files outside test paths that held tests at the base commit.
    pub base_test_files: Vec<String>,
    pub answers: Answers,
    /// The named run commands and what became of each (`passed`, `failed`,
    /// `needs_confirmation`, `skipped`).
    pub run_commands: Vec<Value>,
    /// The exact strings the person asked the program to show or produce, and those of the
    /// accepted criteria, each with where it comes from ([`crate::asked::exact_to_show`]).
    pub exact: Vec<(String, String)>,
    /// The runtime evidence for each of them ([`crate::exact_proof`]); `None` when the
    /// mutation runs could not be made on this change.
    pub exact_proofs: Option<Vec<crate::exact_proof::Proof>>,
}

/// The gates' checks, their local evidence and the counts that may leave it.
#[derive(Debug)]
pub(crate) struct Outcome {
    pub checks: Vec<(DoneGate, std::result::Result<(), String>)>,
    /// Local only: file names, criteria, commands.
    pub evidence: Value,
    /// Counts only: safe for the completion payload and events.
    pub counts: Value,
    /// Criteria still without evidence (ids).
    pub criteria_missing: Vec<String>,
    /// The criteria the acceptance check measured on the landed change and found without
    /// evidence. Empty when it could not measure them.
    pub acceptance_open: Vec<String>,
}

impl Outcome {
    /// The gates as completion checks; acceptance names the criteria it found unmet.
    pub(crate) fn completion_checks(&self) -> Vec<crate::completion::Check> {
        self.checks
            .iter()
            .map(|(id, result)| {
                let check = crate::completion::Check::new(*id, result.clone());
                if *id == DoneGate::Acceptance {
                    check.with_open(self.acceptance_open.clone())
                } else {
                    check
                }
            })
            .collect()
    }
}

/// Runs the gates over what was measured.
pub(crate) fn evaluate(inp: &Inputs<'_>) -> Outcome {
    let skipped = || Err::<(), String>(SKIPPED.to_owned());
    let mut texts: Vec<&str> = inp.ask.clone();
    if let Some(doc) = inp.requirements {
        texts.push(doc);
    }
    let criteria = inp
        .requirements
        .map(acceptance_criteria)
        .unwrap_or_default();
    let need = required_new_tests(&texts);
    let allowed = removal_allowed(&texts);
    let diff = inp.diff.map(|d| test_diff(d, &inp.base_test_files));

    let (tests_kept, test_count, acceptance, mut missing) = match (&diff, inp.landed) {
        (Some(d), true) => {
            let weakened = d.deleted_test_files.len() as u32
                + d.removed_tests
                + d.new_skips
                + d.removed_assertions;
            let kept = if weakened == 0 || allowed {
                Ok(())
            } else {
                let mut parts = Vec::new();
                let n = d.deleted_test_files.len();
                if n > 0 {
                    parts.push(format!(
                        "{n} test file{} deleted",
                        if n == 1 { "" } else { "s" }
                    ));
                }
                if d.removed_tests > 0 {
                    parts.push(format!(
                        "{} test{} removed",
                        d.removed_tests,
                        if d.removed_tests == 1 { "" } else { "s" }
                    ));
                }
                if d.new_skips > 0 {
                    parts.push(format!(
                        "{} test{} newly skipped or focused",
                        d.new_skips,
                        if d.new_skips == 1 { "" } else { "s" }
                    ));
                }
                if d.removed_assertions > 0 {
                    parts.push(format!(
                        "{} assertion{} removed",
                        d.removed_assertions,
                        if d.removed_assertions == 1 { "" } else { "s" }
                    ));
                }
                Err(format!(
                    "Existing tests were weakened: {}. The requirements do not allow it.",
                    parts.join(", ")
                ))
            };
            let count = match need {
                Some(n) if d.added_tests < n => Err(format!(
                    "The request asks for {n} new test{}; the change adds {}.",
                    if n == 1 { "" } else { "s" },
                    d.added_tests
                )),
                _ => Ok(()),
            };
            let mut missing = Vec::new();
            for c in &criteria {
                // A new test whose name names the criterion, in a suite that passed and
                // whose runner reported the tests it ran — or a pure meta criterion that
                // only asserts the test/lint suite itself passes, which `tests_passed`
                // already proved on this checkout.
                let suite_verified = inp.tests_passed && inp.tests_counted.is_some_and(|n| n > 0);
                let by_test = suite_verified
                    && (d.added_cases.iter().any(|l| names_criterion(&c.id, l))
                        || is_suite_pass_criterion(&c.text));
                let by_hand = inp.answers.manual.iter().any(|(id, _, _)| *id == c.id);
                if !by_test && !by_hand {
                    missing.push(c.id.clone());
                }
            }
            let acc = if missing.is_empty() {
                Ok(())
            } else {
                Err(format!(
                    "No passing test or recorded manual check for {}.",
                    missing.join(", ")
                ))
            };
            (kept, count, acc, missing)
        }
        (None, true) => {
            let why = "The landed change could not be read to check its tests.".to_owned();
            (
                Err(why.clone()),
                Err(why.clone()),
                Err(why),
                criteria.iter().map(|c| c.id.clone()).collect(),
            )
        }
        // Not checked: nothing landed to measure, so no criterion is reported missing.
        _ => (skipped(), skipped(), skipped(), Vec::new()),
    };
    if criteria.is_empty() {
        missing.clear();
    }
    let acceptance_open = if diff.is_some() && inp.landed {
        missing.clone()
    } else {
        Vec::new()
    };

    // Each asked exact string needs runtime evidence: every change of its literal in the added
    // code (or, for a string the code builds at run time, in the change's added test lines)
    // made a test fail that passed on the unchanged commit ([`crate::exact_proof`]).
    let exact_strings = match (&inp.exact_proofs, inp.landed) {
        (_, false) => skipped(),
        _ if inp.exact.is_empty() => Ok(()),
        (None, true) => Err(
            "The asked exact strings could not be checked: the change's tests did not run here."
                .to_owned(),
        ),
        (Some(proofs), true) => {
            use crate::exact_proof::Verdict;
            let mut only_input_also_holds = true;
            let open: Vec<String> = proofs
                .iter()
                .filter_map(|p| {
                    let why = match p.verdict {
                        Verdict::Proven => return None,
                        Verdict::NotProven => {
                            only_input_also_holds = false;
                            "no test failed when it was changed"
                        }
                        Verdict::NotFound => {
                            only_input_also_holds = false;
                            "neither the change's added code nor its added test lines hold it as written"
                        }
                        Verdict::InputAlsoHolds => {
                            "the test's own setup or input also holds it, so mutating it could not prove the program produced it"
                        }
                        Verdict::BaselineFailed => {
                            only_input_also_holds = false;
                            "the tests did not pass on this commit, so changing it proved nothing"
                        }
                    };
                    Some(format!("{}'s \"{}\" written literally ({why})", p.origin, p.exact))
                })
                .collect();
            if open.is_empty() {
                Ok(())
            } else if only_input_also_holds {
                Err(format!(
                    "Could not prove exact automatically because the test's own setup holds the literal: {}. Confirm as is if the passing tests already verify the rendered output, or add a separate test whose setup does not hold the literal.",
                    open.join("; ")
                ))
            } else {
                Err(format!(
                    "Not shown exact: add an enabled test that asserts the produced output equals or contains {}, so that it fails when any character of the string changes.",
                    open.join("; ")
                ))
            }
        }
    };

    let run_command = if !inp.landed {
        skipped()
    } else if inp.run_commands.iter().all(|r| r["state"] == "passed") {
        Ok(())
    } else if inp.run_commands.iter().any(|r| r["state"] == "missing") {
        Err("The run command the requirements name is missing from the landed change.".into())
    } else if inp
        .run_commands
        .iter()
        .any(|r| r["state"] == "needs_confirmation")
    {
        Err("The run command the requirements name needs your confirmation before it runs.".into())
    } else if inp.run_commands.iter().any(|r| r["state"] == "skipped") {
        Err("The run command the requirements name did not run because the tests failed.".into())
    } else {
        Err("The run command the requirements name failed on the landed change.".into())
    };

    let manual: Vec<Value> = inp
        .answers
        .manual
        .iter()
        .map(|(id, by, at)| json!({"criterion": id, "by": by, "at": at}))
        .collect();
    let covered: Vec<Value> = criteria
        .iter()
        .map(|c| {
            json!({
                "id": c.id,
                "text": c.text,
                "evidence": if !inp.landed {
                    "not_checked"
                } else if !missing.contains(&c.id) {
                    if inp.answers.manual.iter().any(|(id, _, _)| *id == c.id) { "manual" } else { "test" }
                } else { "none" },
            })
        })
        .collect();
    let evidence = json!({
        "criteria": covered,
        "manual_checks": manual,
        "required_new_tests": need,
        "removal_allowed": allowed,
        "test_diff": diff,
        "run_commands": inp.run_commands,
        "exact_proofs": inp.exact_proofs,
    });
    // Counts measured over the landed change are null when the gates were skipped: "not
    // checked", never "0 found" or "every criterion missing".
    let measured = |n: Option<usize>| n.filter(|_| inp.landed);
    let counts = json!({
        "checked": inp.landed,
        "criteria": criteria.len(),
        "criteria_without_evidence": measured(Some(missing.len())),
        "manual_checks": inp.answers.manual.len(),
        "required_new_tests": need,
        "added_tests": measured(diff.as_ref().map(|d| d.added_tests as usize)),
        "removed_tests": measured(diff.as_ref().map(|d| d.removed_tests as usize)),
        "deleted_test_files": measured(diff.as_ref().map(|d| d.deleted_test_files.len())),
        "new_skips": measured(diff.as_ref().map(|d| d.new_skips as usize)),
        "removed_assertions": measured(diff.as_ref().map(|d| d.removed_assertions as usize)),
        "run_commands": inp.run_commands.len(),
        "tests_counted": inp.tests_counted.filter(|_| inp.landed),
    });
    Outcome {
        checks: vec![
            (DoneGate::TestsKept, tests_kept),
            (DoneGate::TestCount, test_count),
            (DoneGate::Acceptance, acceptance),
            (DoneGate::ExactStrings, exact_strings),
            (DoneGate::RunCommand, run_command),
        ],
        evidence,
        counts,
        criteria_missing: missing,
        acceptance_open,
    }
}

/// How a Tamma AI run is asked to cover each acceptance criterion: the rule the acceptance
/// check applies, the same for a local run (its plan names a test per criterion).
pub(crate) const CRITERION_TEST_RULE: &str = "Each acceptance criterion needs a new passing test whose name contains the criterion's id on the line that starts the test (for example `test('AC-1: …', …)` or `fn ac1_…`). A criterion about process or conventions (following a contributing guide, adding no packages, keeping scripts) needs one too: a test that checks what can be checked, such as the package manifest's dependencies and scripts.";

/// What a Tamma AI repair turn (and the person, once the repair rounds are spent) is told when
/// the done checks failed on a change before delivery: each failed check with what clears it,
/// when the acceptance check failed the criteria still without evidence by id and text, and
/// when the ask check failed the requested items it read as not done, in its own short
/// wording. Never excerpts, code or command output. `premerge` is `outputs.premerge_check`, `evidence`
/// `outputs.done_evidence`. `None` when the checks did not fail.
pub(crate) fn premerge_repair_note(premerge: &Value, evidence: &Value) -> Option<String> {
    const MAX_CHECKS: usize = 16;
    const MAX_CRITERIA: usize = 24;
    const MAX_TEXT: usize = 300;
    let line = crate::completion::one_line;
    if premerge["passed"] != false {
        return None;
    }
    let failed: Vec<&str> = premerge["failed_checks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .take(MAX_CHECKS)
        .collect();
    if failed.is_empty() {
        return None;
    }
    if let Some(partial_note) = premerge["partial_review_notice"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if failed.len() == 1 && failed[0] == DoneGate::AskCompleted.id() {
            return Some(partial_note.to_owned());
        }
    }
    let mut out = String::from(
        "Tamma's done checks failed on this change before delivery, so nothing was delivered. Fix only what they need.\nFailed checks:",
    );
    for id in &failed {
        let what = DoneGate::parse(id).map_or("Make this check pass.", |g| g.repair().1);
        out.push_str(&format!("\n- {}: {what}", line(id, 64)));
    }
    if let Some(partial_note) = premerge["partial_review_notice"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.push_str(&format!("\n{partial_note}"));
    }
    if failed.contains(&DoneGate::Acceptance.id()) {
        let missing: Vec<&str> = evidence["criteria_missing"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .take(MAX_CRITERIA)
            .collect();
        if !missing.is_empty() {
            out.push_str("\nAcceptance criteria with no evidence yet. ");
            out.push_str(CRITERION_TEST_RULE);
            for id in missing {
                let text = evidence["criteria"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|c| c["id"] == id)
                    .and_then(|c| c["text"].as_str())
                    .unwrap_or_default();
                out.push_str(&format!("\n- {}: {}", line(id, 32), line(text, MAX_TEXT)));
            }
        }
    }
    if failed.contains(&DoneGate::AskCompleted.id()) {
        let open: Vec<String> = premerge["ask_open_items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|t| line(t, crate::completion::MAX_ASK_ITEM_CHARS))
            .filter(|t| !t.is_empty())
            .take(crate::completion::MAX_ASK_OPEN_ITEMS)
            .collect();
        if !open.is_empty() {
            out.push('\n');
            out.push_str(ASK_ITEMS_HEADER);
            for item in open {
                out.push_str(&format!("\n- {item}"));
            }
        }
    }
    Some(out)
}

/// Heads the requested items the pre-merge ask check read as not done, in the repair note.
pub(crate) const ASK_ITEMS_HEADER: &str = "Requested items the pre-merge check read as not done yet. Make the change do each one. If you find the change already does one as the person meant it, leave that code as it is and end your reply with a line `Already met: <item exactly as listed> -- <why>` for it; the next check weighs your explanation against the change.";

/// The longest reason an `Already met:` reply keeps.
const MAX_ASK_REPLY_CHARS: usize = 400;

/// Whether a reply's reason says something: at least three words or 15 characters.
fn is_reason(why: &str) -> bool {
    why.split_whitespace().count() >= 3 || why.chars().count() >= 15
}

/// The repairer's `Already met: <item> -- <why>` lines (see [`ASK_ITEMS_HEADER`]) for the items
/// in `open`, the ones the last failed ask check listed: each item it concluded the change
/// already does, with its reason. A line counts only when it starts with one of those items,
/// word for word (in backticks or not), then a separator (` -- `, ` — ` or ` – `), then a
/// reason of at least three words or 15 characters. The longest matching item wins, so an
/// item that holds a separator itself still matches. At most one reply per item, so never more
/// replies than open items; each reason is one line, cut and redacted.
pub fn ask_replies(output: &str, open: &[&str]) -> Vec<Value> {
    const SEPARATORS: [&str; 3] = [" -- ", " — ", " – "];
    let mut replies: Vec<Value> = Vec::new();
    for l in output.lines() {
        let l = l.trim().trim_start_matches(['-', '*', ' ']).trim_start();
        let Some(rest) = l
            .get(..12)
            .filter(|p| p.eq_ignore_ascii_case("already met:"))
            .map(|_| l[12..].trim_start())
        else {
            continue;
        };
        let found = open
            .iter()
            .filter(|item| !item.is_empty())
            .filter_map(|item| {
                let after = match rest.strip_prefix('`') {
                    Some(r) => r.strip_prefix(*item)?.strip_prefix('`')?,
                    None => rest.strip_prefix(*item)?,
                };
                let why = SEPARATORS.iter().find_map(|s| after.strip_prefix(s))?;
                Some((*item, why.trim()))
            })
            .max_by_key(|(item, _)| item.len());
        let Some((item, why)) = found else {
            continue;
        };
        if !is_reason(why) || replies.iter().any(|r| r["item"] == item) {
            continue;
        }
        let why =
            crate::completion::one_line(&tamma_core::redact::redact(why), MAX_ASK_REPLY_CHARS);
        replies.push(json!({"item": item, "why": why}));
    }
    replies.truncate(open.len());
    replies
}

/// "Not done: tests_on_base, acceptance".
pub(crate) fn not_done_message(failed: &[String]) -> String {
    if failed.is_empty() {
        "Not done: completion was not verified".to_owned()
    } else {
        format!("Not done: {}", failed.join(", "))
    }
}

/// Human-readable "Not done: <details>" for a completion check failure:
/// - when `ask_completed` is the sole failing check and missing/open requested items are named,
///   lists those items instead of the internal id `ask_completed`;
/// - when `tasks` is the sole failing check and unfinished plan tasks (or a reason) are present,
///   names the unfinished plan task(s) instead of raw `"Not done: tasks"`.
///
/// Falls back to [`not_done_message`] otherwise.
pub(crate) fn not_done_message_for_check(failed: &[String], check: &Value) -> String {
    if failed.len() == 1 && failed[0] == DoneGate::AskCompleted.id() {
        let mut items: Vec<String> = check["missing_items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| tamma_core::redact::sanitize(s, 140))
            .collect();
        if items.is_empty() {
            items = failing_checks(check)
                .into_iter()
                .filter(|c| c["id"] == DoneGate::AskCompleted.id())
                .flat_map(|c| {
                    c["open"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|s| tamma_core::redact::sanitize(s, 140))
                        .collect::<Vec<_>>()
                })
                .collect();
        }
        if !items.is_empty() {
            let shown = if items.len() <= 2 {
                items.join("; ")
            } else {
                format!("{}; {} (+{} more)", items[0], items[1], items.len() - 2)
            };
            return format!("Not done: {shown}");
        }
    }
    if failed.len() == 1 && failed[0] == DoneGate::Tasks.id() {
        let task_check = failing_checks(check)
            .into_iter()
            .find(|c| c["id"] == DoneGate::Tasks.id());
        if let Some(tc) = task_check {
            let open_tasks: Vec<String> = tc["open"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| tamma_core::redact::sanitize(s, 140))
                .collect();
            if !open_tasks.is_empty() {
                let shown = if open_tasks.len() <= 2 {
                    open_tasks.join("; ")
                } else {
                    format!(
                        "{}; {} (+{} more)",
                        open_tasks[0],
                        open_tasks[1],
                        open_tasks.len() - 2
                    )
                };
                return format!("Not done: plan tasks not finished — {shown}");
            }
            if let Some(reason) = tc["reason"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return format!("Not done: {}", tamma_core::redact::sanitize(reason, 220));
            }
        }
    }
    not_done_message(failed)
}

/// The open work a completion check failed on, as a repair round's trigger: each failing check
/// ([`failing_checks`]) with the tasks, requested items or criteria it measured as still open.
/// Null when any failing check did not measure the work: a failed test command or an
/// unreadable reply says nothing about which work is open, so two such failures cannot show
/// that a repair round left the same work open.
pub(crate) fn failure_signature(check: &Value) -> Value {
    let mut signature = Vec::new();
    for c in failing_checks(check) {
        let mut open: Vec<&str> = c["open"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if open.is_empty() {
            return Value::Null;
        }
        open.sort_unstable();
        signature.push(json!([c["id"], open]));
    }
    if signature.is_empty() {
        return Value::Null;
    }
    json!({"open": signature})
}

/// Holds a run whose completion check did not pass: it waits for the person with a not-done
/// question instead of completing. The thread, the events and the run's status say
/// "Not done: <checks>". Returns the Orchestrator's wake-up to dispatch once the transaction
/// commits ([`crate::orc::run_not_done`]).
pub(crate) fn hold(
    tx: &Connection,
    wf: &WorkflowRow,
    check: &Value,
    now: &str,
) -> Result<Option<String>> {
    hold_advised(tx, wf, check, &RetryAdvice::default(), now)
}

/// What the Orchestrator says about checking again when it gives the person a run's not-done
/// question (`workflow.ask_person`): `retry_recommended: false` when it found that checking
/// again cannot pass, and its `diagnosis`, which the card shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RetryAdvice {
    pub retry_recommended: Option<bool>,
    pub diagnosis: Option<String>,
}

impl RetryAdvice {
    /// The advice in `workflow.ask_person`'s arguments: optional `retry_recommended` (a
    /// boolean) and `diagnosis` (text).
    pub(crate) fn from_args(args: &Value) -> Result<Self> {
        let retry_recommended = match &args["retry_recommended"] {
            Value::Null => None,
            Value::Bool(b) => Some(*b),
            _ => {
                return Err(crate::error::WorkflowError::invalid(
                    "retry_recommended must be true or false.",
                ))
            }
        };
        let diagnosis = match &args["diagnosis"] {
            Value::Null => None,
            Value::String(s) => Some(s.trim().to_owned()).filter(|s| !s.is_empty()),
            _ => {
                return Err(crate::error::WorkflowError::invalid(
                    "diagnosis must be text.",
                ))
            }
        };
        Ok(Self {
            retry_recommended,
            diagnosis,
        })
    }
}

/// Whether an earlier not-done question of the run failed on exactly the checks in `failed`: the
/// run was released from it (checked again or repaired) and the same checks failed once more.
/// A question that asked to confirm commands or completion does not count.
fn failed_the_same_before(tx: &Connection, workflow_id: &str, failed: &[String]) -> Result<bool> {
    let mut want = failed.to_vec();
    want.sort_unstable();
    let mut stmt = tx.prepare(
        "SELECT request FROM bookmarks WHERE workflow_id = ?1 AND gate = ?2 AND subject_id = ?3",
    )?;
    let requests = stmt
        .query_map(params![workflow_id, GATE, NOT_DONE], |r| {
            r.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(requests.iter().any(|raw| {
        let request: Value = serde_json::from_str(raw).unwrap_or(Value::Null);
        // A card that held back verification commands for confirmation or only asked to confirm
        // completion was no failed retry. A deploy-only confirmation alongside independent
        // failures (`verification_needs_confirmation: false`) still counts as a real failed check.
        if verification_command_needs_confirmation(&request)
            || request["confirm_completion"] == true
        {
            return false;
        }
        let mut had: Vec<String> = request["failed_checks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c.as_str().map(str::to_owned))
            .collect();
        had.sort_unstable();
        had == want
    }))
}

/// [`hold`], with the Orchestrator's `advice` on checking again. "Check again" is not the
/// recommended answer when the Orchestrator says checking again cannot pass, or when the very
/// same checks already failed on an earlier not-done question of this run: recommending it
/// again only loops. The card then says why.
pub(crate) fn hold_advised(
    tx: &Connection,
    wf: &WorkflowRow,
    check: &Value,
    advice: &RetryAdvice,
    now: &str,
) -> Result<Option<String>> {
    let failures = failing_checks(check);
    let mut failed: Vec<String> = failures
        .iter()
        .filter_map(|c| c["id"].as_str().map(str::to_owned))
        .collect();
    if failed.is_empty() {
        failed.push("ask_completed".into());
    }
    // The last repair round ended with the very work open that started it.
    let signature = failure_signature(check);
    let repair_stalled = !signature.is_null()
        && wf
            .outputs
            .get("completion_remediation")
            .is_some_and(|r| r["trigger"] == signature);
    // No plan is the only failure: no repair round can clear it.
    let no_plan = failures.len() == 1 && failures[0]["reason"] == NO_PLAN;
    let mut message = not_done_message_for_check(&failed, check);
    if repair_stalled {
        message.push_str(" (the same work is still open after the last repair round)");
    }
    let evidence = check.get("verification").cloned().unwrap_or(Value::Null);
    let local = wf_local_evidence(tx, &wf.workflow_id)?;
    // The question keeps the commands' digests only; the commands stay in the local evidence.
    let needs_confirmation: Vec<String> = local["needs_confirmation"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| serde_json::from_value::<Vec<String>>(c.clone()).ok())
        .map(|argv| argv_digest(&argv))
        .collect();
    let verification_needs_confirmation = local["verification_needs_confirmation"]
        .as_bool()
        .unwrap_or(false);
    let criteria_missing = local["criteria_missing"].clone();
    let attempt: i64 = tx.query_row(
        "SELECT COUNT(*) FROM bookmarks WHERE workflow_id = ?1 AND gate = ?2 AND subject_id = ?3",
        params![wf.workflow_id, GATE, NOT_DONE],
        |r| r.get(0),
    )?;
    let stage = check["stage"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("completion");
    let revision = local["revision"].as_str().unwrap_or_default().to_owned();
    let base = (stage == "before_merge")
        .then(|| {
            local["base"]
                .as_str()
                .filter(|b| !b.is_empty())
                .map(str::to_owned)
        })
        .flatten();
    let audit = check["audit_id"].as_str().unwrap_or("check").to_owned();
    let gate = Gate {
        workflow_id: &wf.workflow_id,
        generation: wf.generation,
        gate: GATE,
        subject_id: NOT_DONE,
        subject_revision: &audit,
        attempt: attempt + 1,
    };
    let confirm_completion = failed == [DoneGate::DecisionGate.id()];
    let accept_as_is = !confirm_completion && needs_confirmation.is_empty();
    let failed_again = failed_the_same_before(tx, &wf.workflow_id, &failed)?;
    let retry_recommended = advice.retry_recommended != Some(false) && !failed_again;
    let diagnosis = advice
        .diagnosis
        .as_deref()
        .map(|d| tamma_core::redact::sanitize(d, 600))
        .map(|d| d.trim().trim_end_matches('.').to_owned())
        .filter(|d| !d.is_empty());
    let mut request = json!({
        "kind": NOT_DONE,
        "stage": stage,
        "confirm_completion": confirm_completion,
        "accept_as_is": accept_as_is,
        "failed_checks": failed,
        "revision": revision,
        "needs_confirmation": needs_confirmation,
        "verification_needs_confirmation": verification_needs_confirmation,
        "criteria_missing": criteria_missing,
        "counts": evidence["counts"],
        "repair_stalled": repair_stalled,
        "no_plan": no_plan,
        "retry_recommended": retry_recommended,
        "failed_again": failed_again,
    });
    if let Some(base) = base {
        request["base"] = json!(base);
    }
    let (bm, _) = open_bookmark(tx, &gate, &request, "not-done/v1", now)?;
    // Why checking again will not pass, first: the Orchestrator's diagnosis, else that the
    // same checks failed again.
    let not_again = match (&diagnosis, failed_again) {
        _ if retry_recommended => String::new(),
        (Some(why), _) => format!(" Checking again is not likely to pass: {why}."),
        (None, true) => " Checking again is not likely to pass: the same checks already failed again after the last check.".to_owned(),
        (None, false) => " Checking again is not likely to pass without changes.".to_owned(),
    };
    let mut summary = if repair_stalled {
        format!(
            "{message}.{not_again} The last repair round left the same tasks, requests or criteria open. Choose Check again to re-run the check (or add a note with what to change to start another round), Accept as is to continue anyway, or Stop run."
        )
    } else if no_plan {
        format!("{message}.{not_again} Check again re-runs the check; it cannot make a plan. Choose Accept as is to continue anyway, or Stop run.")
    } else if !retry_recommended {
        format!("{message}.{not_again} Choose Check again to add a note with what to change, Accept as is to continue anyway, or Stop run.")
    } else if confirm_completion || !needs_confirmation.is_empty() {
        format!("{message}. Fix the failing checks and check again, or stop the run.")
    } else {
        format!("{message}. Fix the failing checks and choose Check again, Accept as is to continue anyway, or Stop run.")
    };
    for check in failures.iter().filter(|c| c["reason"] != SKIPPED) {
        if let (Some(id), Some(reason)) = (check["id"].as_str(), check["reason"].as_str()) {
            let reason = tamma_core::redact::sanitize(reason, 240);
            if !reason.trim().is_empty() {
                summary.push_str(&format!("\n{id}: {reason}"));
            }
        }
    }
    if let Some(ids) = criteria_missing.as_array().filter(|a| !a.is_empty()) {
        let ids: Vec<&str> = ids.iter().filter_map(Value::as_str).collect();
        summary.push_str(&format!(
            " If you checked {} by hand, name it in your reply to record the manual check.",
            ids.join(", ")
        ));
    }
    if !needs_confirmation.is_empty() {
        let n = needs_confirmation.len();
        let (s, are, them) = if n == 1 {
            ("", "is", "it")
        } else {
            ("s", "are", "them")
        };
        summary.push_str(&format!(
            " {n} check or run command{s} changed or {are} still waiting for confirmation. The run details list {them}. Choose Confirm and re-check to run {them} for this commit."
        ));
    }
    let task = create_task(
        tx,
        &bm.bookmark_id,
        &NewTask {
            kind: "escalation",
            workflow_id: wf.workflow_id.clone(),
            issue_id: wf.issue_id.clone(),
            project_id: wf.project_id.clone(),
            title: message.clone(),
            summary,
            subject: json!({"kind": NOT_DONE, "failed_checks": failed, "needs_confirmation": !needs_confirmation.is_empty(), "confirm_completion": confirm_completion, "accept_as_is": accept_as_is, "retry_recommended": retry_recommended, "open": open_work(&failures, &local)}),
            action_key: crate::completion::COMPLETION_ACTION_KEY.into(),
            reason: message.clone(),
            always_escalate: true,
        },
        now,
    )?;
    let escalation = json!({
        "code": NOT_DONE,
        "message": message,
        "failed_checks": failed,
        "user_escalation_bookmark": bm.bookmark_id,
        "task_id": task.task_id,
    });
    tx.execute(
        "UPDATE workflows SET status = 'escalated', escalation = ?2, updated_at = ?3
         WHERE workflow_id = ?1 AND status = 'running' AND generation = ?4",
        params![
            wf.workflow_id,
            serde_json::to_string(&escalation)?,
            now,
            wf.generation
        ],
    )?;
    crate::engine::emit_escalated_event(tx, wf, &task.task_id, &bm.bookmark_id, Some(&message))?;
    ev(
        "WORKFLOW.RUN.NOT_DONE",
        json!({
            "workflow_id": wf.workflow_id,
            "project_id": wf.project_id,
            "origin": crate::engine::run_origin(wf),
            "status": "escalated",
            "verdict": check["verdict"],
            "failed_checks": failed,
            "task_id": task.task_id,
        }),
    )
    .tag("workflowId", &wf.workflow_id)
    .tag("projectId", &wf.project_id)
    .emit(tx)?;
    // A scheduled occurrence ends here, as not done (its schedule may run again).
    if let Some(occ) = &wf.occurrence_id {
        // The run is bound to its occurrence here too: a synchronous dispatch that is held
        // before it returns no longer finds the occurrence `claimed` to bind it.
        tx.execute(
            "UPDATE occurrences SET state = 'not_done', workflow_id = COALESCE(workflow_id, ?3),
               updated_at = ?2 WHERE occurrence_id = ?1",
            params![occ, now, wf.workflow_id],
        )?;
    }
    crate::orc::run_not_done(tx, wf, &message, now)
}

/// Who decides on a run held by [`hold_for_orchestrator`]: the escalation's `decides`.
pub(crate) const ORCHESTRATOR: &str = "orchestrator";

/// Holds a run whose completion check did not pass. When the only failing check is
/// `exact_strings` (its repair round did not add the exact tests) on a run the Orchestrator
/// is responsible for, the Orchestrator decides whether the person is needed
/// ([`hold_for_orchestrator`]); anything else waits for the person ([`hold`]), and so does a
/// scheduled occurrence, which ends as not done there. Returns the
/// Orchestrator's wake-up to dispatch once the transaction commits.
pub(crate) fn hold_not_done(
    tx: &Connection,
    wf: &WorkflowRow,
    check: &Value,
    now: &str,
) -> Result<Option<String>> {
    if orchestrator_decides(wf, check) {
        hold_for_orchestrator(tx, wf, check, now).map(Some)
    } else {
        hold(tx, wf, check, now)
    }
}

/// Whether `wf` is held for the Orchestrator's decision ([`hold_for_orchestrator`]). Nothing
/// a drive does changes its diff, so a drive leaves it as it is: it is not checked again.
pub(crate) fn held_for_orchestrator(wf: &WorkflowRow) -> bool {
    wf.status == "escalated"
        && wf.escalation.as_ref().map(|e| &e["decides"]) == Some(&json!(ORCHESTRATOR))
}

/// Whether a not-done `check` on `wf` goes to the Orchestrator alone (see [`hold_not_done`]).
fn orchestrator_decides(wf: &WorkflowRow, check: &Value) -> bool {
    let failures = failing_checks(check);
    !failures.is_empty()
        && failures
            .iter()
            .all(|c| c["id"] == DoneGate::ExactStrings.id())
        && crate::orc::orc_run(wf)
        && wf.occurrence_id.is_none()
}

/// Holds a run not done for the Orchestrator alone: no card goes to the person. The run's
/// status is `escalated` with an escalation that names the Orchestrator as the one who
/// decides; it never completes. The Orchestrator is woken (`run.not_done`) to decide whether
/// the person is needed: `workflow.ask_person` gives them the not-done question
/// ([`ask_person`]). Returns the wake-up.
fn hold_for_orchestrator(
    tx: &Connection,
    wf: &WorkflowRow,
    check: &Value,
    now: &str,
) -> Result<String> {
    let failed = vec![DoneGate::ExactStrings.id().to_owned()];
    let message = not_done_message(&failed);
    let reason = failing_checks(check)
        .first()
        .and_then(|c| c["reason"].as_str())
        .map(|r| tamma_core::redact::sanitize(r, 600))
        .unwrap_or_default();
    let escalation = json!({
        "code": NOT_DONE,
        "message": message,
        "failed_checks": failed,
        "decides": ORCHESTRATOR,
    });
    tx.execute(
        "UPDATE workflows SET status = 'escalated', escalation = ?2, updated_at = ?3
         WHERE workflow_id = ?1 AND status = 'running' AND generation = ?4",
        params![
            wf.workflow_id,
            serde_json::to_string(&escalation)?,
            now,
            wf.generation
        ],
    )?;
    ev(
        "WORKFLOW.RUN.NOT_DONE",
        json!({
            "workflow_id": wf.workflow_id,
            "project_id": wf.project_id,
            "origin": crate::engine::run_origin(wf),
            "status": "escalated",
            "verdict": check["verdict"],
            "failed_checks": failed,
            "task_id": Value::Null,
            "decides": ORCHESTRATOR,
        }),
    )
    .tag("workflowId", &wf.workflow_id)
    .tag("projectId", &wf.project_id)
    .emit(tx)?;
    crate::orc::run_held_for_orchestrator(tx, wf, &message, &reason, now)
}

/// `workflow.ask_person`: the Orchestrator decided the person is needed on a run held for it
/// ([`hold_for_orchestrator`]). The run is held for the person as any not-done run is
/// ([`hold_advised`]): their not-done question, with the failing check and its reason, and
/// the Orchestrator's `advice` on checking again.
pub(crate) fn ask_person(
    tx: &Connection,
    workflow_id: &str,
    advice: &RetryAdvice,
    now: &str,
) -> Result<Value> {
    let wf = crate::engine::load_workflow(tx, workflow_id)?;
    if !held_for_orchestrator(&wf) {
        return Err(crate::error::WorkflowError::invalid(
            "This run is not waiting on the Orchestrator's decision.",
        ));
    }
    let check = wf
        .outputs
        .get("completion_check")
        .cloned()
        .unwrap_or_default();
    tx.execute(
        "UPDATE workflows SET status = 'running', escalation = NULL WHERE workflow_id = ?1",
        [workflow_id],
    )?;
    let wf = crate::engine::load_workflow(tx, workflow_id)?;
    hold_advised(tx, &wf, &check, advice, now)?;
    // The Orchestrator asked for this: its own wake-up about the card is only noted.
    tx.execute(
        "UPDATE orc_messages SET state = 'noted'
         WHERE correlation_id = ?1 AND channel = 'trigger' AND kind = 'run.not_done' AND state = 'recorded'",
        [workflow_id],
    )?;
    let task = crate::engine::load_workflow(tx, workflow_id)?
        .escalation
        .map_or(Value::Null, |e| e["task_id"].clone());
    Ok(json!({"workflow_id": workflow_id, "status": "escalated", "task_id": task}))
}

/// The work each failing check found still open, as the person reads it, by check id: the
/// unfinished plan tasks by name, the items still requested in their words, and each criterion
/// without evidence with its wording (`AC-2: Admins receive the file by mail`). The card lists
/// them instead of ids. This computer's task inbox carries it (Tamma Desktop, and the
/// Orchestrator's `task.inbox` tool, which already reads the requirements these criteria come
/// from). Events do not ([`crate::tasks`]). tammad's Saqr executor strips it from a paired
/// computer's inbox and answer, and from the raw tool results of that computer's chat; the
/// Orchestrator's reply text may still restate it. The question's summary names the plan tasks
/// and requests too, and the criteria's wording is in the requirements document, which a paired
/// computer that can read documents reads whole; run and inbox results do not carry the wording.
fn open_work(failures: &[&Value], local: &Value) -> Value {
    let wording: BTreeMap<&str, &str> = local["criteria"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| Some((c["id"].as_str()?, c["text"].as_str()?.trim())))
        .filter(|(_, text)| !text.is_empty())
        .collect();
    let mut open = serde_json::Map::new();
    for check in failures {
        let Some(id) = check["id"].as_str() else {
            continue;
        };
        let items: Vec<String> = check["open"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|item| match wording.get(item) {
                Some(text) if id == DoneGate::Acceptance.id() => {
                    format!("{item}: {}", tamma_core::redact::sanitize(text, 240))
                }
                _ => item.to_owned(),
            })
            .collect();
        if !items.is_empty() {
            open.insert(id.to_owned(), json!(items));
        }
    }
    Value::Object(open)
}

fn wf_local_evidence(tx: &Connection, workflow_id: &str) -> Result<Value> {
    let raw: Option<String> = tx.query_row(
        "SELECT json_extract(outputs, '$.done_evidence') FROM workflows WHERE workflow_id = ?1",
        [workflow_id],
        |r| r.get(0),
    )?;
    Ok(raw
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null))
}

/// Resume through the same repair path for a card response and `workflow.resume`.
pub(crate) fn resume(
    tx: &Connection,
    wf: &WorkflowRow,
    bookmark: &crate::tasks::Bookmark,
    principal: &str,
    feedback: Option<&str>,
    force_retest: bool,
    now: &str,
) -> Result<()> {
    let request = &bookmark.request;
    let response = crate::tasks::get_bookmark(tx, &bookmark.bookmark_id)?
        .and_then(|bm| bm.response)
        .unwrap_or_default();
    if response["override_checks"] == true && is_person_override_principal(principal) {
        let note = feedback
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                response["reason"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            });
        record_override(tx, wf, bookmark, principal, note, now)?;
        return Ok(());
    }
    let gates: Vec<_> = failed_gates(request).collect();
    // Evidence explicitly supplied by the person is valid for the existing revision.
    // Keep it and run verification on that revision before considering a code change.
    let confirms = needs_command_confirmation(request)
        && !is_paired_device_principal(principal)
        && (response["confirm_commands"] == true || feedback.is_some_and(confirms_commands));
    let manual = gates == [DoneGate::Acceptance]
        && feedback.is_some_and(|note| {
            !note.trim().is_empty() && remediation_feedback(request, note).is_empty()
        });
    let confirms_done = gates == [DoneGate::DecisionGate] && response["decision"] == "accept";
    let waiting_to_land = gates.contains(&DoneGate::Landed)
        && wf
            .outputs
            .get("completion_check")
            .is_some_and(|c| c["verdict"] == "ready_to_merge");
    let visual_resolved = gates == [DoneGate::VisualVerify]
        && wf.outputs.contains_key("visual_verify")
        && crate::visual_verify::completion_blocker(wf).is_none();
    // Tabby i12t: when the only open gate is a run command waiting for the person's
    // confirmation (not failed or missing) and the person gave no code-change instructions,
    // "Check again" re-verifies back to the confirmation card instead of launching a code
    // revision round that cannot confirm a command.
    let run_command_has_code_failure = wf_local_evidence(tx, &wf.workflow_id)?["run_commands"]
        .as_array()
        .is_some_and(|cmds| {
            cmds.iter()
                .any(|r| r["state"] != "passed" && r["state"] != "needs_confirmation")
        });
    let only_awaiting_confirmation = needs_command_confirmation(request)
        && gates == [DoneGate::RunCommand]
        && !run_command_has_code_failure
        && feedback.is_none_or(|note| remediation_feedback(request, note).is_empty());
    let verification = confirms
        || manual
        || confirms_done
        || waiting_to_land
        || visual_resolved
        || only_awaiting_confirmation;
    // After a round that left the same work open, only the person's own direction starts
    // another. No plan on record is no work for a repair round at all.
    let stalled = request["no_plan"] == true
        || (request["repair_stalled"] == true
            && feedback.is_none_or(|note| remediation_feedback(request, note).is_empty()));
    if by_person(principal)
        && !verification
        && !stalled
        && crate::engine::start_completion_remediation(tx, wf, bookmark, feedback, now)?
    {
        return Ok(());
    }
    let sql = if force_retest
        || confirms
        || gates.iter().any(|gate| {
            matches!(
                gate,
                DoneGate::TestsOnBase
                    | DoneGate::TestsOnHead
                    | DoneGate::TestCount
                    | DoneGate::RunCommand
            )
        }) {
        "UPDATE workflows SET outputs = json_remove(outputs, '$.completion_check', '$.completion_test_cache') WHERE workflow_id = ?1"
    } else {
        "UPDATE workflows SET outputs = json_remove(outputs, '$.completion_check') WHERE workflow_id = ?1"
    };
    tx.execute(sql, [&wf.workflow_id])?;
    Ok(())
}

pub(crate) fn release(
    tx: &Connection,
    wf: &WorkflowRow,
    principal: &str,
    feedback: Option<&str>,
    force_retest: bool,
    now: &str,
) -> Result<bool> {
    // A run held for the Orchestrator's decision is released only through
    // `workflow.ask_person` or new work, never by a check-again or resume.
    if held_for_orchestrator(wf) {
        return Ok(false);
    }
    let Some(esc) = wf.escalation.as_ref().filter(|e| e["code"] == NOT_DONE) else {
        return Ok(false);
    };
    if wf.status != "escalated" {
        return Ok(false);
    }
    let bm = esc["user_escalation_bookmark"]
        .as_str()
        .map(|id| crate::tasks::get_bookmark(tx, id))
        .transpose()?
        .flatten();
    if let Some(bm) = &bm {
        crate::tasks::consume_bookmark(
            tx,
            &bm.bookmark_id,
            principal,
            &json!({"decision": "check_again", "feedback": feedback, "by": principal}),
            now,
        )?;
        crate::tasks::cancel_task_for_bookmark(tx, &bm.bookmark_id, now)?;
    }
    tx.execute(
        "UPDATE workflows SET status = 'running', escalation = NULL, updated_at = ?2 WHERE workflow_id = ?1",
        params![wf.workflow_id, now],
    )?;
    if let Some(bm) = &bm {
        resume(tx, wf, bm, principal, feedback, force_retest, now)?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only an earlier not-done question that failed on the same checks makes a failure a
    /// repeat: one that only asked to confirm commands or completion does not.
    #[test]
    fn a_confirmation_only_question_is_not_a_failed_retry() {
        let dir = tempfile::tempdir().unwrap();
        let conn = crate::db::open(&dir.path().join("workflows.sqlite"), "2026-01-01").unwrap();
        let failed = vec!["exact_strings".to_owned()];
        let open = |n: i64, request: Value| {
            conn.execute(
                "INSERT INTO bookmarks (bookmark_id, workflow_id, generation, gate, subject_id,
                    subject_revision, attempt, request, response_schema, opened_at)
                 VALUES (?1, 'wf-1', 0, ?2, ?3, 'check', ?4, ?5, 'not-done/v1', '2026-01-01')",
                params![format!("bm-{n}"), GATE, NOT_DONE, n, request.to_string()],
            )
            .unwrap();
        };
        assert!(!failed_the_same_before(&conn, "wf-1", &failed).unwrap());
        open(
            1,
            json!({"failed_checks": ["exact_strings"], "needs_confirmation": ["d1"]}),
        );
        open(
            2,
            json!({"failed_checks": ["exact_strings"], "confirm_completion": true}),
        );
        open(3, json!({"failed_checks": ["exact_strings", "acceptance"]}));
        assert!(!failed_the_same_before(&conn, "wf-1", &failed).unwrap());
        open(
            4,
            json!({"failed_checks": ["exact_strings"], "needs_confirmation": []}),
        );
        assert!(failed_the_same_before(&conn, "wf-1", &failed).unwrap());
    }

    /// A run held for the Orchestrator's decision is not released by a check-again or resume:
    /// it stays held, with nothing changed.
    #[test]
    fn a_run_held_for_the_orchestrator_is_not_released() {
        let dir = tempfile::tempdir().unwrap();
        let conn = crate::db::open(&dir.path().join("workflows.sqlite"), "2026-01-01").unwrap();
        let definition = crate::engine::definition("adl.plan").unwrap();
        let graph = serde_json::to_string(&definition.stages).unwrap();
        let escalation = json!({"code": NOT_DONE, "decides": ORCHESTRATOR});
        conn.execute(
            "INSERT INTO workflows (workflow_id, definition_id, definition_version, issue_id,
                project_id, correlation_id, status, stage_index, generation, dry_run, params, graph,
                accepted, outputs, escalation, created_at, updated_at)
             VALUES ('wf-held', 'adl.plan', 1, 'T-1', 'proj', 'test', 'escalated', ?1, 0, 0, '{}',
                ?2, '{}', '{}', ?3, '2026-01-01', '2026-01-01')",
            params![definition.stages.len(), graph, escalation.to_string()],
        )
        .unwrap();
        let wf = crate::engine::load_workflow(&conn, "wf-held").unwrap();
        assert!(held_for_orchestrator(&wf));
        assert!(!release(&conn, &wf, "local:test", None, false, "2026-01-02").unwrap());
        let after = crate::engine::load_workflow(&conn, "wf-held").unwrap();
        assert_eq!(after.status, "escalated");
        assert_eq!(after.escalation, Some(escalation));
    }

    #[test]
    fn every_done_gate_rewinds_work_for_check_again_and_resume() {
        let dir = tempfile::tempdir().unwrap();
        let conn = crate::db::open(&dir.path().join("workflows.sqlite"), "2026-01-01").unwrap();
        let definition = crate::engine::definition("adl.plan").unwrap();
        let graph = serde_json::to_string(&definition.stages).unwrap();
        for &gate in DoneGate::ALL {
            let expected = match gate {
                DoneGate::EndState | DoneGate::Landed | DoneGate::BranchPushed => {
                    RepairRoute::FinishStages
                }
                DoneGate::NothingWaiting | DoneGate::DecisionGate => RepairRoute::ResolveDecision,
                DoneGate::Review => RepairRoute::AddressReview,
                DoneGate::Tasks
                | DoneGate::AskCompleted
                | DoneGate::TestsOnBase
                | DoneGate::TestsOnHead
                | DoneGate::TestsKept
                | DoneGate::TestCount
                | DoneGate::Acceptance
                | DoneGate::ExactStrings
                | DoneGate::RunCommand
                | DoneGate::VisualVerify
                | DoneGate::Premerge
                | DoneGate::BaseCurrent => RepairRoute::Revise,
            };
            assert_eq!(gate.repair().0, expected);
            for (command, feedback) in [
                ("request_revision", None),
                ("request_revision", Some("Keep the examples.")),
                ("resume", None),
            ] {
                let workflow_id = format!("{}-{command}-{}", gate.id(), feedback.is_some());
                let check = json!({"verdict": "not_finished", "checks": [{
                    "id": gate.id(), "ok": false, "reason": "Original test evidence"
                }]});
                conn.execute(
                    "INSERT INTO workflows (workflow_id, definition_id, definition_version, issue_id,
                        project_id, correlation_id, status, stage_index, generation, dry_run, params, graph,
                        accepted, outputs, created_at, updated_at)
                     VALUES (?1, 'adl.plan', 1, 'T-1', 'proj', 'test', 'running', ?2, 0, 0, '{}',
                        ?3, '{}', ?4, '2026-01-01', '2026-01-01')",
                    params![workflow_id, definition.stages.len(), graph, json!({"completion_check": check}).to_string()],
                ).unwrap();
                let bookmark_gate = Gate {
                    workflow_id: &workflow_id,
                    generation: 0,
                    gate: GATE,
                    subject_id: NOT_DONE,
                    subject_revision: "check",
                    attempt: 1,
                };
                let (bookmark, _) = open_bookmark(
                    &conn,
                    &bookmark_gate,
                    &json!({"failed_checks": [gate.id()]}),
                    "not-done/v1",
                    "2026-01-01",
                )
                .unwrap();
                if command == "resume" {
                    conn.execute("UPDATE workflows SET status = 'escalated', escalation = ?2 WHERE workflow_id = ?1",
                        params![workflow_id, json!({"code": NOT_DONE, "user_escalation_bookmark": bookmark.bookmark_id}).to_string()]).unwrap();
                    let wf = crate::engine::load_workflow(&conn, &workflow_id).unwrap();
                    assert!(
                        release(&conn, &wf, "local:test", feedback, false, "2026-01-01").unwrap()
                    );
                } else {
                    crate::tasks::consume_bookmark(
                        &conn,
                        &bookmark.bookmark_id,
                        "local:test",
                        &json!({"decision": command, "feedback": feedback}),
                        "2026-01-01",
                    )
                    .unwrap();
                    let wf = crate::engine::load_workflow(&conn, &workflow_id).unwrap();
                    resume(
                        &conn,
                        &wf,
                        &bookmark,
                        "local:test",
                        feedback,
                        false,
                        "2026-01-01",
                    )
                    .unwrap();
                }
                let wf = crate::engine::load_workflow(&conn, &workflow_id).unwrap();
                assert_eq!(
                    wf.graph[wf.stage_index].id(),
                    "plan",
                    "{gate:?} via {command}"
                );
                assert_eq!(wf.generation, 1);
                let repair = &wf.outputs["completion_remediation"]["repair"];
                assert_eq!(repair["issues"][0]["description"], "Original test evidence");
                assert_eq!(repair["issues"][0]["proposedAction"], gate.repair().1);
                if let Some(feedback) = feedback {
                    assert_eq!(repair[crate::ports::PERSON_FEEDBACK], feedback);
                }
            }
        }
    }

    #[test]
    fn remediation_feedback_keeps_changes_and_leaves_confirmations_to_the_done_gates() {
        let request = json!({"needs_confirmation": ["cmd-digest"], "criteria_missing": ["AC-1"]});
        assert_eq!(remediation_feedback(&request, "\n  "), "");
        assert_eq!(
            remediation_feedback(&request, "I confirm the command. I checked AC-1 by hand."),
            ""
        );
        assert_eq!(
            remediation_feedback(
                &request,
                "I confirm the command. I checked AC-1 by hand. Keep the original error text."
            ),
            "Keep the original error text."
        );
        assert_eq!(
            remediation_feedback(&request, "Fix AC-1. Keep the original error text."),
            "Fix AC-1. Keep the original error text."
        );
    }

    const DOC: &str = "# Requirements\n\n## What is being built\n\nCSV export\n\n## Acceptance criteria\n\n- AC-1: A CSV downloads\n- AC-2: Given admins, when they export, then a file arrives.\n\n## Out of scope\n\n- PDF\n";

    fn diff(file: &str, deleted: bool, added: &[&str], removed: &[&str]) -> String {
        let mut d = format!("diff --git a/{file} b/{file}\n");
        if deleted {
            d.push_str("deleted file mode 100644\n");
        }
        d.push_str(&format!("--- a/{file}\n+++ b/{file}\n@@ -1 +1 @@\n"));
        for r in removed {
            d.push_str(&format!("-{r}\n"));
        }
        for a in added {
            d.push_str(&format!("+{a}\n"));
        }
        d
    }

    fn inputs<'a>(diff: &'a str, ask: &'a str, doc: Option<&'a str>) -> Inputs<'a> {
        Inputs {
            landed: true,
            tests_passed: true,
            tests_counted: Some(4),
            requirements: doc,
            ask: vec![ask],
            diff: Some(diff),
            ..Default::default()
        }
    }

    fn check<'o>(o: &'o Outcome, id: &str) -> &'o std::result::Result<(), String> {
        &o.checks.iter().find(|(c, _)| c.id() == id).unwrap().1
    }

    /// Gates skipped until earlier checks pass measured nothing: no criterion is reported
    /// missing (so a person's "I checked AC-1 by hand" waits until the gates run), each
    /// criterion's evidence says it was not checked, and every measured count is null.
    #[test]
    fn skipped_gates_report_nothing_missing_and_counts_as_not_checked() {
        let one = diff(
            "tests/export.rs",
            false,
            &["#[test]", "fn ac1_downloads() {}"],
            &[],
        );
        let o = evaluate(&Inputs {
            landed: false,
            ..inputs(&one, "Export CSV", Some(DOC))
        });
        assert_eq!(check(&o, "acceptance"), &Err(SKIPPED.to_owned()));
        assert!(o.criteria_missing.is_empty(), "{:?}", o.criteria_missing);
        assert!(o.acceptance_open.is_empty());
        let evidence: Vec<&str> = o.evidence["criteria"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["evidence"].as_str().unwrap())
            .collect();
        assert_eq!(evidence, ["not_checked", "not_checked"]);
        assert_eq!(o.counts["checked"], false);
        assert_eq!(o.counts["criteria"], 2);
        for measured in [
            "criteria_without_evidence",
            "added_tests",
            "removed_tests",
            "deleted_test_files",
            "new_skips",
            "removed_assertions",
            "tests_counted",
        ] {
            assert_eq!(o.counts[measured], Value::Null, "{measured}");
        }
        // The same inputs, landed: measured.
        let landed = evaluate(&inputs(&one, "Export CSV", Some(DOC)));
        assert_eq!(landed.counts["checked"], true);
        assert_eq!(landed.counts["criteria_without_evidence"], 1);
        assert_eq!(landed.criteria_missing, ["AC-2"]);
    }

    #[test]
    fn a_plan_maps_every_criterion_to_a_test_named_with_its_id() {
        let codes = |plan: Value| -> Vec<(String, String)> {
            plan_acceptance_violations(DOC, &plan)
                .into_iter()
                .map(|v| (v.code, v.pointer))
                .collect()
        };
        let mapped = json!({"acceptanceTests": [
            {"criterion": "AC-1", "test": "ac1_csv_downloads"},
            {"criterion": "AC-2", "test": "test_ac_2_admins_get_mail"},
        ]});
        assert!(codes(mapped).is_empty());
        // No mapping at all: each criterion is missing its test.
        assert_eq!(
            codes(json!({})),
            [
                (
                    "PLAN.ACCEPTANCE_TEST_MISSING".to_owned(),
                    "/acceptanceTests".to_owned()
                ),
                (
                    "PLAN.ACCEPTANCE_TEST_MISSING".to_owned(),
                    "/acceptanceTests".to_owned()
                ),
            ]
        );
        // A test not named with its criterion's id, and a criterion the requirements lack.
        let wrong = json!({"acceptanceTests": [
            {"criterion": "AC-1", "test": "csv_downloads"},
            {"criterion": "AC-2", "test": "ac2_mail"},
            {"criterion": "AC-9", "test": "ac9_pdf"},
        ]});
        assert_eq!(
            codes(wrong),
            [
                (
                    "PLAN.ACCEPTANCE_TEST_UNNAMED".to_owned(),
                    "/acceptanceTests".to_owned()
                ),
                (
                    "PLAN.UNKNOWN_CRITERION".to_owned(),
                    "/acceptanceTests/2/criterion".to_owned()
                ),
            ]
        );
        // Requirements without criteria ask nothing of the plan.
        assert!(plan_acceptance_violations("# Requirements\n", &json!({})).is_empty());
        let missing = &plan_acceptance_violations(DOC, &json!({}))[0];
        assert!(missing.repairable);
        assert!(
            missing.message.contains("\"test\": \"ac1_…\""),
            "{}",
            missing.message
        );
        // Ids that differ only in punctuation stay apart: one entry covers one criterion.
        let twins = "# Requirements\n\n## Acceptance criteria\n\n- AC-1: A CSV downloads\n- AC_1: A PDF downloads\n";
        let one = plan_acceptance_violations(
            twins,
            &json!({"acceptanceTests": [{"criterion": "AC-1", "test": "ac1_csv"}]}),
        );
        assert_eq!(
            one.iter().map(|v| v.code.as_str()).collect::<Vec<_>>(),
            ["PLAN.ACCEPTANCE_TEST_MISSING"]
        );
        assert!(one[0].message.contains("AC_1"), "{}", one[0].message);
    }

    #[test]
    fn criteria_are_read_from_the_document() {
        let c = acceptance_criteria(DOC);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].id, "AC-1");
        assert_eq!(c[1].id, "AC-2");
        assert!(c[1].text.starts_with("Given admins"));
        assert!(acceptance_criteria("## Acceptance criteria\n\n- None\n").is_empty());
        let unnamed =
            acceptance_criteria("## Acceptance criteria\n- AC: one\n- AC: two\n- plain\n");
        let ids: Vec<&str> = unnamed.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["AC-1", "AC-2", "AC-3"]);
    }

    #[test]
    fn a_criterion_is_named_in_test_code() {
        assert!(names_criterion("AC-1", "fn ac1_csv_downloads() {"));
        assert!(names_criterion(
            "AC-1",
            "it(\"AC-1 downloads a CSV\", () => {"
        ));
        assert!(names_criterion("AC-1", "def test_ac_1_downloads():"));
        assert!(!names_criterion("AC-1", "fn ac10_other() {"));
        assert!(!names_criterion("AC-1", "fn fact1() {"));
    }

    #[test]
    fn test_counts_come_from_the_words_of_the_ask() {
        assert_eq!(required_new_tests(&["Fix it and add 3 tests."]), Some(3));
        assert_eq!(
            required_new_tests(&["Write two unit tests for paging"]),
            Some(2)
        );
        assert_eq!(required_new_tests(&["Add tests for the parser"]), Some(1));
        assert_eq!(
            required_new_tests(&["Fix pagination and add regression test"]),
            Some(1)
        );
        assert_eq!(
            required_new_tests(&["add at least 5 new integration tests"]),
            Some(5)
        );
        assert_eq!(required_new_tests(&["Fix the paging bug."]), None);
        assert_eq!(required_new_tests(&["Add the test runner to CI"]), None);
        assert_eq!(required_new_tests(&["Add a test file for later"]), None);
        assert_eq!(required_new_tests(&["Add tests to CI"]), None);
        assert_eq!(
            required_new_tests(&["add the tests into the pipeline"]),
            None
        );
    }

    #[test]
    fn removal_must_be_allowed_in_so_many_words() {
        assert!(removal_allowed(&["Remove the flaky legacy tests."]));
        assert!(removal_allowed(&["The old snapshot tests may be deleted."]));
        assert!(!removal_allowed(&["Do not remove any tests."]));
        assert!(!removal_allowed(&["Fix the export."]));
        assert!(!removal_allowed(&[
            "Remove old retry logic and update tests"
        ]));
        assert!(removal_allowed(&["Delete the old snapshot tests."]));
    }

    #[test]
    fn tests_kept_passes_for_added_tests_and_fails_for_each_weakening() {
        let ok = diff(
            "tests/export.rs",
            false,
            &["#[test]", "fn ac1_downloads() { assert!(csv()); }"],
            &[],
        );
        let o = evaluate(&inputs(&ok, "Export CSV", None));
        assert_eq!(check(&o, "tests_kept"), &Ok(()));

        let deleted = diff(
            "tests/old.rs",
            true,
            &[],
            &["#[test]", "fn a() { assert!(x()); }"],
        );
        let o = evaluate(&inputs(&deleted, "Export CSV", None));
        let err = check(&o, "tests_kept").clone().unwrap_err();
        assert!(
            err.contains("1 test file deleted") && !err.contains("old.rs"),
            "{err}"
        );

        let removed = diff("tests/a.rs", false, &[], &["#[test]", "fn gone() {}"]);
        let err = check(&evaluate(&inputs(&removed, "x", None)), "tests_kept")
            .clone()
            .unwrap_err();
        assert!(err.contains("1 test removed"), "{err}");

        for skip in [
            "#[ignore]",
            "it.skip('a', () => {})",
            "xit('a', () => {})",
            "it.only('a', () => {})",
        ] {
            let d = diff("tests/a.test.ts", false, &[skip], &[]);
            let err = check(&evaluate(&inputs(&d, "x", None)), "tests_kept")
                .clone()
                .unwrap_err();
            assert!(err.contains("newly skipped"), "{skip}: {err}");
        }

        let weakened = diff(
            "tests/a.rs",
            false,
            &["    let _ = total();"],
            &["    assert_eq!(total(), 3);"],
        );
        let err = check(&evaluate(&inputs(&weakened, "x", None)), "tests_kept")
            .clone()
            .unwrap_err();
        assert!(err.contains("1 assertion removed"), "{err}");

        // Moved assertions and a replaced one are kept.
        let moved = diff(
            "tests/a.rs",
            false,
            &["    assert_eq!(total(),   3);"],
            &["    assert_eq!(total(), 3);"],
        );
        assert_eq!(
            check(&evaluate(&inputs(&moved, "x", None)), "tests_kept"),
            &Ok(())
        );

        // Allowed by the requirements: flagged in the evidence, not blocking.
        let o = evaluate(&inputs(&deleted, "Remove the obsolete old tests.", None));
        assert_eq!(check(&o, "tests_kept"), &Ok(()));
        assert_eq!(o.counts["deleted_test_files"], 1);
        assert_eq!(o.evidence["removal_allowed"], true);
    }

    #[test]
    fn in_file_rust_tests_count_and_a_renamed_file_is_not_deleted() {
        let d = diff(
            "src/lib.rs",
            false,
            &["    #[test]", "    fn adds() { assert_eq!(add(1, 1), 2); }"],
            &[],
        );
        let t = test_diff(&d, &[]);
        assert_eq!(t.added_tests, 1);
        let renamed = "diff --git a/tests/a.rs b/tests/b.rs\nsimilarity index 100%\nrename from tests/a.rs\nrename to tests/b.rs\n";
        assert!(test_diff(renamed, &[]).deleted_test_files.is_empty());
    }

    #[test]
    fn test_count_is_measured_from_the_diff() {
        let two = diff(
            "tests/a.rs",
            false,
            &["#[test]", "fn a() {}", "#[test]", "fn b() {}"],
            &[],
        );
        let o = evaluate(&inputs(&two, "Fix it and add 2 tests", None));
        assert_eq!(check(&o, "test_count"), &Ok(()));
        let o = evaluate(&inputs(&two, "Fix it and add 3 tests", None));
        let err = check(&o, "test_count").clone().unwrap_err();
        assert!(
            err.contains("asks for 3 new tests") && err.contains("adds 2"),
            "{err}"
        );
        // Nothing asked: nothing to count.
        let none = diff("src/lib.rs", false, &["pub fn f() {}"], &[]);
        assert_eq!(
            check(&evaluate(&inputs(&none, "Fix it", None)), "test_count"),
            &Ok(())
        );
    }

    #[test]
    fn every_criterion_needs_a_passing_test_or_a_manual_check() {
        let both = diff(
            "tests/export.rs",
            false,
            &[
                "#[test]",
                "fn ac1_downloads() {}",
                "#[test]",
                "fn ac_2_admin_file() {}",
            ],
            &[],
        );
        let o = evaluate(&inputs(&both, "Export", Some(DOC)));
        assert_eq!(check(&o, "acceptance"), &Ok(()));
        assert_eq!(o.counts["criteria"], 2);

        let one = diff(
            "tests/export.rs",
            false,
            &["#[test]", "fn ac1_downloads() {}"],
            &[],
        );
        let o = evaluate(&inputs(&one, "Export", Some(DOC)));
        let err = check(&o, "acceptance").clone().unwrap_err();
        assert!(err.contains("AC-2") && !err.contains("AC-1"), "{err}");
        assert_eq!(o.criteria_missing, ["AC-2"]);

        // A failing suite proves nothing.
        let mut failing = inputs(&both, "Export", Some(DOC));
        failing.tests_passed = false;
        assert!(check(&evaluate(&failing), "acceptance").is_err());

        // A person's recorded manual check counts.
        let mut manual = inputs(&one, "Export", Some(DOC));
        manual
            .answers
            .manual
            .push(("AC-2".into(), "local-uid:1".into(), "t".into()));
        let o = evaluate(&manual);
        assert_eq!(check(&o, "acceptance"), &Ok(()));
        assert_eq!(o.evidence["criteria"][1]["evidence"], "manual");

        // No approved requirements: nothing to cover.
        assert_eq!(
            check(&evaluate(&inputs(&one, "Export", None)), "acceptance"),
            &Ok(())
        );
    }

    #[test]
    fn pure_test_and_lint_pass_criteria_are_verified_by_passing_suite() {
        let doc = "\
## Acceptance criteria

- AC-1: A CSV downloads.
- AC-2: `npm test` exits successfully. [CONTRIBUTING.md:6] [asks ASK-25]
- AC-3: `npm run lint` exits successfully. [CONTRIBUTING.md:6] [asks ASK-25]
- AC-4: EUR expenses convert half-up and `npm test` passes.
";
        let only_ac1 = diff(
            "tests/export.rs",
            false,
            &["#[test]", "fn ac1_downloads() {}"],
            &[],
        );
        // AC-2 and AC-3 are covered by the passing suite; AC-4 has functional behaviour so it
        // still requires its own named test.
        let o = evaluate(&inputs(&only_ac1, "Export", Some(doc)));
        assert_eq!(o.criteria_missing, ["AC-4"]);

        // If the suite itself failed, meta test/lint criteria are NOT satisfied.
        let mut failing = inputs(&only_ac1, "Export", Some(doc));
        failing.tests_passed = false;
        assert_eq!(
            evaluate(&failing).criteria_missing,
            ["AC-1", "AC-2", "AC-3", "AC-4"]
        );
    }

    #[test]
    fn run_commands_are_named_checked_and_confirmed() {
        let scripts = package_scripts(Some(
            r#"{"scripts":{"test":"vitest","deploy:local":"sh d.sh","start":"node s.js","smoke":"node smoke.js"}}"#,
        ));
        assert_eq!(
            named_run_scripts(
                &["Then run `deploy:local` and `start`, and pnpm run smoke."],
                &scripts
            ),
            ["deploy:local", "smoke"]
        );
        assert!(named_run_scripts(&["Run `test`."], &scripts).is_empty());
        let base = package_scripts(Some(r#"{"scripts":{"deploy:local":"sh d.sh"}}"#));
        let argv = |s: &str| -> Vec<String> { s.split(' ').map(str::to_owned).collect() };
        assert!(!command_changed(
            &argv("pnpm run deploy:local"),
            &base,
            &scripts,
            &[]
        ));
        assert!(
            command_changed(&argv("pnpm run smoke"), &base, &scripts, &[]),
            "new in this change"
        );
        assert_eq!(manager_for(&["pnpm-lock.yaml"], None), "pnpm");
        assert_eq!(
            manager_for(&[], Some(r#"{"packageManager":"yarn@4.1.0"}"#)),
            "yarn"
        );

        let d = diff("src/a.ts", false, &["x"], &[]);
        let mut inp = inputs(&d, "x", None);
        inp.run_commands = vec![json!({"state": "passed"})];
        assert_eq!(check(&evaluate(&inp), "run_command"), &Ok(()));
        inp.run_commands = vec![json!({"state": "failed", "exit_code": 2})];
        assert!(check(&evaluate(&inp), "run_command")
            .clone()
            .unwrap_err()
            .contains("failed"));
        inp.run_commands = vec![json!({"state": "needs_confirmation"})];
        assert!(check(&evaluate(&inp), "run_command")
            .clone()
            .unwrap_err()
            .contains("confirmation"));
        // A named script the change deleted fails, it does not drop out of the gate.
        inp.run_commands = vec![json!({"state": "missing"})];
        assert!(check(&evaluate(&inp), "run_command")
            .clone()
            .unwrap_err()
            .contains("missing"));
    }

    #[test]
    fn named_run_scripts_skips_long_running_server_command_bodies() {
        let scripts = package_scripts(Some(
            r#"{
                "scripts": {
                    "deploy:local": "wrangler dev --local",
                    "deploy:dry": "wrangler deploy --dry-run",
                    "run:local": "NODE_ENV=dev npx vite preview --port 4173",
                    "smoke": "vite build && node smoke.js",
                    "run:watch": "node --watch src/server.js",
                    "e2e:once": "vitest run --watch=false"
                }
            }"#,
        ));
        assert_eq!(
            named_run_scripts(
                &["Check `deploy:local`, `deploy:dry`, `run:local`, `smoke`, `run:watch`, and `e2e:once`."],
                &scripts
            ),
            ["deploy:dry", "smoke", "e2e:once"]
        );
    }

    #[test]
    fn a_check_runs_changed_code_when_its_script_args_or_files_changed() {
        let argv = |s: &str| -> Vec<String> { s.split(' ').map(str::to_owned).collect() };
        let base = package_scripts(Some(
            r#"{"scripts":{"test":"vitest run","smoke":"node scripts/smoke.js"}}"#,
        ));
        let edited = package_scripts(Some(
            r#"{"scripts":{"test":"exit 0","smoke":"node scripts/smoke.js"}}"#,
        ));
        let none: &[String] = &[];
        // Extra arguments do not hide an edited script.
        assert!(command_changed(
            &argv("npm run test -- --ci"),
            &base,
            &edited,
            none
        ));
        // Windows launchers and the other ecosystems' definition files.
        assert!(command_changed(&argv("npm.cmd test"), &base, &edited, none));
        for (cmd, file) in [
            ("make test", "Makefile"),
            ("cargo test", "build.rs"),
            ("cargo test", "Cargo.toml"),
            ("tox", "tox.ini"),
            ("pytest", "tests/conftest.py"),
            ("python -m pytest", "pyproject.toml"),
            ("gradle test", "build.gradle.kts"),
            ("mvn test", "pom.xml"),
            ("swift test", "Package.swift"),
            ("bundle exec rake test", "Rakefile"),
            ("deno test", "deno.json"),
            ("mix test", "mix.exs"),
            ("bun test", "bunfig.toml"),
            ("pnpm.cmd test", ".npmrc"),
        ] {
            assert!(
                command_changed(&argv(cmd), &base, &base, &[file.to_owned()]),
                "{cmd} after {file} changed"
            );
        }
        assert!(!command_changed(
            &argv("cargo test"),
            &base,
            &base,
            &["src/lib.rs".to_owned()]
        ));
        assert!(command_changed(&argv("npm test"), &base, &edited, none));
        assert!(!command_changed(&argv("npm test"), &base, &base, none));
        // An unchanged script entry that runs a file the change edited.
        let smoke = ["scripts/smoke.js".to_owned()];
        assert!(command_changed(
            &argv("npm run smoke"),
            &base,
            &base,
            &smoke
        ));
        // A command naming a changed file, and the package manager's settings.
        assert!(command_changed(
            &argv("node verify.js"),
            &base,
            &base,
            &["verify.js".to_owned()]
        ));
        assert!(command_changed(
            &argv("npm test"),
            &base,
            &base,
            &[".npmrc".to_owned()]
        ));
        // Not a script and no changed file named: the pinned checks judge it.
        assert!(!command_changed(
            &argv("cargo test"),
            &base,
            &base,
            &["src/lib.rs".to_owned()]
        ));
        assert!(!command_changed(&argv("yarn jest"), &base, &base, none));
    }

    #[test]
    fn a_note_counts_only_what_it_says_affirmatively() {
        assert!(affirmed("I did not check AC-1 and cannot confirm the script").is_empty());
        assert!(affirmed("I haven't confirmed it.").is_empty());
        let said = affirmed("I checked AC-2 by hand. I did not check AC-1.");
        assert!(said.iter().any(|s| names_criterion("AC-2", s)));
        assert!(!said.iter().any(|s| names_criterion("AC-1", s)));
        assert_eq!(affirmed("Confirm, run it.").len(), 1);
        assert_ne!(argv_digest(&["npm".into()]), argv_digest(&["pnpm".into()]));
    }

    #[test]
    fn tests_are_matched_by_name_so_moves_and_unrelated_additions_do_not_count() {
        // Moved to another file: neither removed nor new.
        let moved = format!(
            "{}{}",
            diff(
                "tests/a.rs",
                false,
                &[],
                &["#[test]", "fn keeps_total() { assert!(t()); }"]
            ),
            diff(
                "tests/b.rs",
                false,
                &["#[test]", "fn keeps_total() { assert!(t()); }"],
                &[]
            )
        );
        let t = test_diff(&moved, &[]);
        assert_eq!((t.added_tests, t.removed_tests), (0, 0), "{t:?}");
        // Moved in from a file outside the test paths: not new.
        let moved_in = format!(
            "{}{}",
            diff("src/checks.js", false, &[], &["it('keeps total', () => {"]),
            diff(
                "tests/checks.test.js",
                false,
                &["it('keeps total', () => {"],
                &[]
            )
        );
        assert_eq!(test_diff(&moved_in, &[]).added_tests, 0);
        // A new test elsewhere does not make up for a removed one.
        let swapped = format!(
            "{}{}",
            diff("tests/a.rs", false, &[], &["#[test]", "fn old_case() {}"]),
            diff("tests/b.rs", false, &["#[test]", "fn new_case() {}"], &[])
        );
        let t = test_diff(&swapped, &[]);
        assert_eq!((t.added_tests, t.removed_tests), (1, 1), "{t:?}");
        // The only assertion of an in-file Rust test dropped, its `#[test]` untouched.
        let inline = diff(
            "src/lib.rs",
            false,
            &[],
            &["        assert_eq!(add(1, 1), 2);"],
        );
        assert_eq!(
            test_diff(&inline, &[]).removed_assertions,
            0,
            "not known as a test file"
        );
        assert_eq!(
            test_diff(&inline, &["src/lib.rs".to_owned()]).removed_assertions,
            1
        );
    }

    /// The names of the cases a diff adds to `file`.
    fn added_case_names(file: &str, added: &[&str]) -> Vec<String> {
        test_diff(&diff(file, false, added, &[]), &[]).added_cases
    }

    /// The one case a diff adds to `file`, asserted to be one.
    fn one_case(file: &str, added: &[&str]) -> String {
        let c = added_case_names(file, added);
        assert_eq!(c.len(), 1, "{file}: {c:?}");
        c[0].clone()
    }

    /// xUnit, NUnit and MSTest put the attribute on its own line and the method after it:
    /// the method's name names the test.
    #[test]
    fn a_csharp_test_is_named_by_the_method_under_its_attribute() {
        for marker in [
            "[Fact]",
            "[Theory]",
            "[Test]",
            "[TestCase(1, 2)]",
            "[TestCaseSource(nameof(Cases))]",
            "[TestMethod]",
            "[DataTestMethod]",
            "[Fact(Timeout = 500)]",
        ] {
            let c = one_case(
                "tests/SortTests.cs",
                &[
                    marker,
                    "public void AC_1_sorts_numbers_first()",
                    "{",
                    "    Assert.Equal(1, 1);",
                    "}",
                ],
            );
            assert!(names_criterion("AC-1", &c), "{marker}: {c:?}");
        }
        // Async, other attributes, comments and blank lines between; generic return types.
        let c = one_case(
            "tests/SortTests.cs",
            &[
                "[Theory]",
                "[InlineData(1)]",
                "[InlineData(2)]",
                "",
                "// numbers before words",
                "/// <summary>Sorts.</summary>",
                "[Trait(\"Category\", \"Sort\")]",
                "public async Task<IReadOnlyList<int>> Ac1SortsNumbersFirst(int n)",
                "{",
                "}",
            ],
        );
        assert!(names_criterion("AC-1", &c), "{c:?}");
        // Attribute and method on one line, and stacked attributes in one bracket.
        let c = one_case(
            "tests/SortTests.cs",
            &["[Fact] public async Task AC1_Sorts() { }"],
        );
        assert!(names_criterion("AC-1", &c), "{c:?}");
        let c = one_case(
            "tests/SortTests.cs",
            &[
                "[Fact, Trait(\"x\", \"y\")]",
                "internal void ac_1_sorts() {}",
            ],
        );
        assert!(names_criterion("AC-1", &c), "{c:?}");
        // A declaration after a closed block comment is read; `//` in a string is not a comment.
        let c = one_case(
            "tests/SortTests.cs",
            &["[Fact]", "/* numbers first */ public void AC_1_sorts() {}"],
        );
        assert!(names_criterion("AC-1", &c), "{c:?}");
        let c = one_case(
            "tests/SortTests.cs",
            &[
                "[Fact(DisplayName = \"AC-2 see http://x\")] // note",
                "public void Exports() {}",
            ],
        );
        assert!(names_criterion("AC-2", &c), "{c:?}");
        // A display name is the name the runner reports.
        let c = one_case(
            "tests/SortTests.cs",
            &[
                "[Fact(DisplayName = \"AC-2: admins export\")]",
                "public void Exports() {}",
            ],
        );
        assert!(names_criterion("AC-2", &c), "{c:?}");
        // Each NUnit `[TestCase]` is its own case, all named by the method.
        let c = added_case_names(
            "tests/SortTests.cs",
            &[
                "[TestCase(1)]",
                "[TestCase(2)]",
                "public void AC_1_sorts(int n) {}",
            ],
        );
        assert_eq!(c.len(), 2, "{c:?}");
        assert!(c.iter().all(|l| names_criterion("AC-1", l)), "{c:?}");
    }

    /// JUnit and Kotlin: the method under `@Test` names the test, or its `@DisplayName`.
    #[test]
    fn a_java_or_kotlin_test_is_named_by_its_method_or_display_name() {
        for (file, marker, decl) in [
            (
                "src/test/java/SortTest.java",
                "@Test",
                "void ac1SortsNumbersFirst() {",
            ),
            (
                "src/test/java/SortTest.java",
                "@ParameterizedTest",
                "public void ac1SortsNumbersFirst(int n) throws Exception {",
            ),
            (
                "src/test/java/SortTest.java",
                "@RepeatedTest(3)",
                "void AC_1_sortsNumbersFirst() {",
            ),
            (
                "src/test/kotlin/SortTest.kt",
                "@Test",
                "fun ac1SortsNumbersFirst() = runTest {",
            ),
            (
                "src/test/kotlin/SortTest.kt",
                "@Test",
                "fun `AC-1 sorts numbers first`() {",
            ),
            (
                "src/test/kotlin/SortTest.kt",
                "@Test",
                "suspend fun ac1SortsNumbersFirst() {",
            ),
        ] {
            let c = one_case(file, &[marker, "@Timeout(5)", decl, "}"]);
            assert!(names_criterion("AC-1", &c), "{marker} {decl}: {c:?}");
        }
        // `@DisplayName` after or before the marker, and on the marker's line.
        for added in [
            &[
                "@Test",
                "@DisplayName(\"AC-2: admins export\")",
                "void exports() {}",
            ][..],
            &[
                "@DisplayName(\"AC-2: admins export\")",
                "@Test",
                "void exports() {}",
            ][..],
            &[
                "@ParameterizedTest",
                "@ValueSource(ints = {1, 2})",
                "@DisplayName(\"AC-2 admins\")",
                "void exports(int n) {}",
            ][..],
            &[
                "@Test @DisplayName(\"AC-2: admins export\")",
                "void exports() {}",
            ][..],
            &["@Test void ac2AdminsExport() {}"][..],
        ] {
            let c = one_case("src/test/java/ExportTest.java", added);
            assert!(names_criterion("AC-2", &c), "{added:?}: {c:?}");
        }
    }

    /// Only the declaration (or its display name) names a C#/JVM test: an id in a comment, in
    /// the body, in a data row, past the look-ahead or in another hunk does not count.
    #[test]
    fn a_csharp_or_java_test_is_named_only_by_its_declaration() {
        let none = |file: &str, added: &[&str]| {
            let c = one_case(file, added);
            assert!(!names_criterion("AC-1", &c), "{added:?}: {c:?}");
        };
        // A comment between the attribute and the method.
        none(
            "tests/SortTests.cs",
            &["[Fact]", "// AC-1", "public void Sorts() {}"],
        );
        none(
            "src/test/java/SortTest.java",
            &[
                "@Test",
                "/* AC-1",
                "   still the comment */",
                "void sorts() {}",
            ],
        );
        // The body.
        none(
            "tests/SortTests.cs",
            &[
                "[Fact]",
                "public void Sorts()",
                "{",
                "    var ac1 = Run(\"AC-1\");",
                "}",
            ],
        );
        none(
            "src/test/java/SortTest.java",
            &[
                "@Test",
                "void sorts() {",
                "  assertEquals(\"AC-1\", run());",
                "}",
            ],
        );
        // A data row or another attribute's argument is not the name.
        none(
            "tests/SortTests.cs",
            &[
                "[Theory]",
                "[InlineData(\"AC-1\")]",
                "public void Sorts(string s) {}",
            ],
        );
        none(
            "tests/SortTests.cs",
            &["[TestCase(\"AC-1\")]", "public void Sorts(string s) {}"],
        );
        none(
            "tests/SortTests.cs",
            &["[Fact(Skip = \"AC-1 later\")]", "public void Sorts() {}"],
        );
        none(
            "src/test/java/SortTest.java",
            &[
                "@ParameterizedTest",
                "@ValueSource(strings = {\"AC-1\"})",
                "void sorts(String s) {}",
            ],
        );
        // Unrelated code first: the attribute is not read as naming what follows.
        none(
            "tests/SortTests.cs",
            &["[Fact]", "var AC_1 = 1;", "public void AC_1_sorts() {}"],
        );
        none(
            "src/test/java/SortTest.java",
            &["@Test", "return ac1Sorts();", "void ac1Sorts() {}"],
        );
        // The look-ahead is 8 lines: a method on the 8th line after the attribute is read,
        // one on the 9th is not.
        let mut near = vec!["[Fact]"];
        near.extend([""; 7]);
        near.push("public void AC_1_sorts() {}");
        let c = one_case("tests/SortTests.cs", &near);
        assert!(names_criterion("AC-1", &c), "{c:?}");
        let mut far = vec!["[Fact]"];
        far.extend([""; 8]);
        far.push("public void AC_1_sorts() {}");
        none("tests/SortTests.cs", &far);
        // A comment on the attribute's line is not the name; the method after it still is.
        for (file, added) in [
            (
                "tests/SortTests.cs",
                &["[Fact] // AC-1", "public void Sorts() {}"][..],
            ),
            (
                "tests/SortTests.cs",
                &["[Fact] /* AC-1 */ public void Sorts() {}"][..],
            ),
            (
                "tests/SortTests.cs",
                &[
                    "[Fact(DisplayName = \"sorts\")] // DisplayName = \"AC-1\"",
                    "public void Sorts() {}",
                ][..],
            ),
            (
                "src/test/java/SortTest.java",
                &["@Test // see AC-1", "void sorts() {}"][..],
            ),
            (
                "src/test/java/SortTest.java",
                &["@Test /* AC-1", "*/ void sorts() {}"][..],
            ),
        ] {
            let c = one_case(file, added);
            assert!(!names_criterion("AC-1", &c), "{added:?}: {c:?}");
            assert!(c.eq_ignore_ascii_case("sorts"), "{added:?}: {c:?}");
        }
        // A display name in a comment above the test is not its name.
        for commented in ["// @DisplayName(\"AC-1\")", "/* @DisplayName(\"AC-1\") */"] {
            none(
                "src/test/java/SortTest.java",
                &[commented, "@Test", "void sorts() {}"],
            );
        }
        none(
            "src/test/java/SortTest.java",
            &[
                "/*",
                "@DisplayName(\"AC-1\")",
                "*/",
                "@Test",
                "void sorts() {}",
            ],
        );
        // Code after a block comment is code: unrelated code there ends the look-ahead.
        none(
            "tests/SortTests.cs",
            &[
                "[Fact]",
                "/* setup",
                "*/ var AC_1 = 1;",
                "public void AC_1_sorts() {}",
            ],
        );
        // A display name in an earlier method's annotations is not this test's.
        let c = added_case_names(
            "src/test/java/SortTest.java",
            &[
                "@DisplayName(\"AC-1 first\")",
                "@Test",
                "void first() {}",
                "@Test",
                "void second() {}",
            ],
        );
        assert_eq!(c.len(), 2, "{c:?}");
        assert!(
            names_criterion("AC-1", &c[0]) && !names_criterion("AC-1", &c[1]),
            "{c:?}"
        );
        // Another hunk's method does not name an attribute that ends a hunk, nor does another
        // hunk's display name.
        for split in [
            "diff --git a/tests/SortTests.cs b/tests/SortTests.cs\n\
             --- a/tests/SortTests.cs\n+++ b/tests/SortTests.cs\n\
             @@ -1 +1 @@\n+[Fact]\n@@ -40 +40 @@\n+public void AC_1_sorts() {}\n",
            "diff --git a/src/test/java/SortTest.java b/src/test/java/SortTest.java\n\
             --- a/src/test/java/SortTest.java\n+++ b/src/test/java/SortTest.java\n\
             @@ -1 +1 @@\n+@DisplayName(\"AC-1\")\n@@ -40 +40 @@\n+@Test\n+void sorts() {}\n",
        ] {
            let c = test_diff(split, &[]).added_cases;
            assert!(!c.iter().any(|l| names_criterion("AC-1", l)), "{c:?}");
        }
        // End to end: a criterion named by a C# method is met; one only in its body is not.
        let d = diff(
            "tests/ExportTests.cs",
            false,
            &[
                "[Fact]",
                "public async Task AC_1_a_csv_downloads()",
                "{",
                "    // AC-2 is covered elsewhere",
                "}",
            ],
            &[],
        );
        assert_eq!(
            evaluate(&inputs(&d, "Export", Some(DOC))).criteria_missing,
            ["AC-2"]
        );
        let d = diff(
            "src/test/java/ExportTest.java",
            false,
            &[
                "@Test",
                "void ac1ACsvDownloads() {}",
                "@Test",
                "@DisplayName(\"AC-2: admins get a file\")",
                "void adminsExport() {}",
            ],
            &[],
        );
        assert!(evaluate(&inputs(&d, "Export", Some(DOC)))
            .criteria_missing
            .is_empty());
    }

    #[test]
    fn a_commented_out_test_names_nothing() {
        for (file, added) in [
            (
                "tests/T.cs",
                &["/*", "[Fact]", "public void AC_1_x() {}", "*/"][..],
            ),
            (
                "src/test/java/T.java",
                &["/*", "@Test", "void AC_1_x() {}", "*/"][..],
            ),
        ] {
            let c = test_diff(&diff(file, false, added, &[]), &[]).added_cases;
            assert!(
                !c.iter().any(|l| names_criterion("AC-1", l)),
                "{added:?} {c:?}"
            );
        }
    }

    #[test]
    fn an_empty_display_name_falls_back_to_the_method() {
        for dn in ["\"\"", "\"\"\"x\"\"\""] {
            let m = format!("[Fact(DisplayName = {dn})]");
            let c = test_diff(
                &diff("tests/T.cs", false, &[&m, "public void AC_1_x() {}"], &[]),
                &[],
            )
            .added_cases;
            assert!(names_criterion("AC-1", &c[0]), "{dn}: {c:?}");
        }
    }

    #[test]
    fn attribute_markers_are_only_read_in_cs_java_kt_files() {
        let c = test_diff(
            &diff("tests/a.py", false, &["[Test]", "def ac1_x(): pass"], &[]),
            &[],
        )
        .added_cases;
        // A list literal in Python is not a test marker, and `def ac1_x` is not a test.
        assert!(c.is_empty(), "{c:?}");
        // `@Test`, `[Fact]` and `[Theory]` are C#/JVM syntax: in a JS or Python file they
        // start no case (they were one more before), so the real test is the one case.
        for (file, added) in [
            ("test/a.test.js", &["@Test", "it('AC-1 x', () => {});"][..]),
            (
                "test/a.test.ts",
                &["@Test()", "test('AC-1 x', () => {});"][..],
            ),
            ("tests/test_a.py", &["[Fact]", "def test_ac1_x(): pass"][..]),
            (
                "tests/test_a.py",
                &["[Theory, 1]", "def test_ac1_x(): pass"][..],
            ),
        ] {
            let c = test_diff(&diff(file, false, added, &[]), &[]).added_cases;
            assert_eq!(c.len(), 1, "{file}: {c:?}");
            assert!(names_criterion("AC-1", &c[0]), "{file}: {c:?}");
        }
        // Every JVM language reads its annotations: a removed Scala or Groovy test is still a
        // removed test, and an added one is named by its method.
        for (file, decl) in [
            ("src/test/scala/SortTest.scala", "def ac1Sorts(): Unit = {}"),
            ("src/test/groovy/SortTest.groovy", "void ac1Sorts() {}"),
            ("src/test/kotlin/SortTest.kts", "fun ac1Sorts() {}"),
        ] {
            let gone = test_diff(&diff(file, false, &[], &["@Test", decl]), &[]);
            assert_eq!(gone.removed_tests, 1, "{file}: {gone:?}");
            let c = test_diff(&diff(file, false, &["@Test", decl], &[]), &[]).added_cases;
            assert_eq!(c.len(), 1, "{file}: {c:?}");
            assert!(names_criterion("AC-1", &c[0]), "{file}: {c:?}");
        }
        // A file of another language keeps every marker, read from its own line (Swift
        // Testing's `@Test`, say).
        let gone = test_diff(
            &diff(
                "Tests/SortTests.swift",
                false,
                &[],
                &["@Test func sorts() {}"],
            ),
            &[],
        );
        assert_eq!(gone.removed_tests, 1, "{gone:?}");
        let c = test_diff(
            &diff(
                "Tests/SortTests.swift",
                false,
                &["@Test(\"AC-1 sorts\") func sorts() {}"],
                &[],
            ),
            &[],
        )
        .added_cases;
        assert_eq!(c.len(), 1, "{c:?}");
        assert!(names_criterion("AC-1", &c[0]), "{c:?}");
        // A Python test under one is one case, named by its `def` (it was two before).
        let c = test_diff(
            &diff(
                "tests/test_a.py",
                false,
                &["[Test]", "def test_ac1_x(): pass"],
                &[],
            ),
            &[],
        )
        .added_cases;
        assert_eq!(c.len(), 1, "{c:?}");
        assert!(names_criterion("AC-1", &c[0]), "{c:?}");
    }

    #[test]
    fn comment_between_display_name_and_marker_is_skipped() {
        let c = test_diff(
            &diff(
                "src/test/java/T.java",
                false,
                &[
                    "@DisplayName(\"AC-1 x\")",
                    "// note",
                    "@Test",
                    "void m() {}",
                ],
                &[],
            ),
            &[],
        )
        .added_cases;
        assert!(names_criterion("AC-1", &c[0]), "{c:?}");
    }

    #[test]
    fn backtick_names_may_hold_comment_marks_and_backslashes() {
        for l in [
            "@Test fun `AC-1 fetches http://x`() {}",
            "@Test fun `AC-1 /* x`() {}",
            "@Test fun `AC-1 a\\ b`() {}",
        ] {
            let c = test_diff(&diff("src/test/kotlin/T.kt", false, &[l], &[]), &[]).added_cases;
            assert!(names_criterion("AC-1", &c[0]), "{l}: {c:?}");
        }
    }

    #[test]
    fn an_attribute_left_open_names_nothing() {
        let c = test_diff(
            &diff(
                "tests/T.cs",
                false,
                &[
                    "[Theory]",
                    "[InlineData(1,",
                    "  2)]",
                    "public void AC_1(int a, int b) {}",
                ],
                &[],
            ),
            &[],
        )
        .added_cases;
        assert!(!names_criterion("AC-1", &c[0]), "{c:?}");
    }

    /// MSTest's `[TestMethod("…")]` and NUnit's `TestName = "…"` name the test as the runner
    /// reports it; a `TestName` names only its own case. A leading byte-order mark is not part
    /// of the line.
    #[test]
    fn mstest_and_nunit_naming_arguments_and_a_bom_are_read() {
        for marker in [
            "[TestMethod(\"AC-1 sorts\")]",
            "[DataTestMethod(\"AC-1 sorts\")]",
            "[TestCase(1, TestName = \"AC-1 sorts\")]",
            "[Test(TestName = \"AC-1 sorts\")]",
        ] {
            let c = one_case("tests/T.cs", &[marker, "public void Sorts() {}"]);
            assert!(names_criterion("AC-1", &c), "{marker}: {c:?}");
        }
        let c = added_case_names(
            "tests/T.cs",
            &[
                "[TestCase(1, TestName = \"AC-1 one\")]",
                "[TestCase(2)]",
                "public void Sorts(int n) {}",
            ],
        );
        assert_eq!(c.len(), 2, "{c:?}");
        assert!(
            names_criterion("AC-1", &c[0]) && !names_criterion("AC-1", &c[1]),
            "{c:?}"
        );
        let c = one_case(
            "tests/T.cs",
            &["\u{feff}[Fact]", "public void AC_1_sorts() {}"],
        );
        assert!(names_criterion("AC-1", &c), "{c:?}");
    }

    /// JVM test styles without annotations are still read: removing one is a removed test, and
    /// its name names a criterion.
    #[test]
    fn jvm_tests_without_annotations_are_still_counted() {
        for (file, line) in [
            (
                "src/test/scala/SortSpec.scala",
                "test(\"AC-1 sorts numbers first\") {",
            ),
            (
                "src/test/scala/SortSpec.scala",
                "it(\"AC-1 sorts numbers first\") {",
            ),
            (
                "src/test/kotlin/SortTest.kt",
                "test(\"AC-1 sorts numbers first\") {",
            ),
            (
                "src/test/groovy/SortSpec.groovy",
                "def \"AC-1 sorts numbers first\"() {",
            ),
            (
                "src/test/groovy/SortSpec.groovy",
                "def 'AC-1 sorts numbers first'() {",
            ),
        ] {
            let gone = test_diff(&diff(file, false, &[], &[line, "}"]), &[]);
            assert_eq!(gone.removed_tests, 1, "{file} {line}: {gone:?}");
            let c = test_diff(&diff(file, false, &[line, "}"], &[]), &[]).added_cases;
            assert_eq!(c.len(), 1, "{file} {line}: {c:?}");
            assert!(names_criterion("AC-1", &c[0]), "{file} {line}: {c:?}");
        }
        // A Spock feature in a comment is not one, nor is a call with a string argument.
        for line in [
            "// def \"AC-1 x\"() {",
            "def x = \"AC-1\"",
            "log.info(\"AC-1\")",
        ] {
            let c = test_diff(
                &diff("src/test/groovy/SortSpec.groovy", false, &[line], &[]),
                &[],
            )
            .added_cases;
            assert!(c.is_empty(), "{line}: {c:?}");
        }
    }

    /// No C#/JVM file counts fewer tests than reading each line's own marker did before
    /// (`trusted::test_markers`): attribute reading only adds.
    #[test]
    fn attribute_files_count_at_least_the_marker_lines() {
        let corpus = [
            "[Fact]",
            "public void A() {}",
            "[Theory]",
            "[InlineData(1)]",
            "public void B(int n) {}",
            "[Fact(Skip = \"later\")]",
            "public void C() {}",
            "@Test",
            "void d() {}",
            "@TestFactory",
            "Stream<DynamicTest> e() { return null; }",
            "@Test fun f() {}",
            "test(\"g\") {",
            "}",
            "it(\"h\") {",
            "}",
            "it.each([1])(\"i\")",
            "test.each([1])(\"j\")",
            "await test(\"k\")",
            "def test_l(): pass",
            "func TestM(t *testing.T) {}",
        ];
        let lines: Vec<String> = corpus.iter().map(|l| (*l).to_owned()).collect();
        let before = lines
            .iter()
            .filter(|l| trusted::test_markers(l.trim_start()) > 0)
            .count();
        for ext in ["cs", "java", "kt", "kts", "scala", "groovy"] {
            let syntax = Syntax::of(&format!("src/test/T.{ext}"));
            assert_eq!(syntax, Syntax::Attributes, "{ext}");
            let now = cases(&lines, &[0], syntax).len();
            assert!(now >= before, "{ext}: {now} < {before}");
        }
        // Split into hunks, with a block comment left open at the end of the first: still at
        // least as many.
        let mut split = vec!["/** a summary closed in unchanged lines".to_owned()];
        split.extend(lines.iter().cloned());
        let hunks = [0, 1, 1 + lines.len() / 2];
        for ext in ["cs", "java", "kt", "kts", "scala", "groovy"] {
            let now = cases(&split, &hunks, Syntax::of(&format!("src/test/T.{ext}"))).len();
            assert!(now >= before, "{ext} in hunks: {now} < {before}");
        }
        // Unknown languages read exactly as before.
        let now = cases(&lines, &[0], Syntax::of("Tests/T.swift")).len();
        assert_eq!(now, before);
    }

    /// A diff of `file` with two added hunks, far apart.
    fn diff_of_two_hunks(file: &str, first: &[&str], second: &[&str]) -> String {
        let mut d = format!("diff --git a/{file} b/{file}\n--- a/{file}\n+++ b/{file}\n");
        d.push_str(&format!("@@ -1,0 +1,{} @@\n", first.len()));
        for l in first {
            d.push_str(&format!("+{l}\n"));
        }
        d.push_str(&format!("@@ -40,0 +41,{} @@\n", second.len()));
        for l in second {
            d.push_str(&format!("+{l}\n"));
        }
        d
    }

    /// A block comment opened in one hunk does not run into the next: the lines between are
    /// unchanged, so its close may be among them.
    #[test]
    fn a_block_comment_does_not_cross_a_hunk() {
        assert_eq!(
            test_diff(
                &diff_of_two_hunks(
                    "src/test/java/T.java",
                    &["/** new summary"],
                    &["@Test", "void AC_1_x() {}"]
                ),
                &[]
            )
            .added_tests,
            1
        );
        let c = test_diff(
            &diff_of_two_hunks(
                "tests/T.cs",
                &["/* new summary"],
                &["[Fact]", "public void AC_1_x() {}"],
            ),
            &[],
        )
        .added_cases;
        assert_eq!(c.len(), 1, "{c:?}");
        assert!(names_criterion("AC-1", &c[0]), "{c:?}");
        // Removals the same way.
        let d = "diff --git a/src/test/java/T.java b/src/test/java/T.java\n\
                 --- a/src/test/java/T.java\n+++ b/src/test/java/T.java\n\
                 @@ -1 +0,0 @@\n-/** old summary\n@@ -40,2 +39,0 @@\n-@Test\n-void ac1() {}\n";
        assert_eq!(test_diff(d, &[]).removed_tests, 1);
    }

    /// A multi-line `test(` call in a JVM file is named by its first argument, as in JS.
    #[test]
    fn a_multi_line_test_call_in_a_jvm_file_is_named_by_its_first_argument() {
        for file in [
            "src/test/scala/SortSpec.scala",
            "src/test/kotlin/SortTest.kt",
            "src/test/java/SortTest.java",
        ] {
            let c = added_case_names(file, &["test(", "  \"AC-1 sorts\"", ") {", "}"]);
            assert_eq!(c, ["AC-1 sorts"], "{file}");
        }
        // A call whose first argument is not a string has no name.
        let c = added_case_names(
            "src/test/scala/SortSpec.scala",
            &["it(describe(\"AC-1\")) {", "}"],
        );
        assert_eq!(c.len(), 1, "{c:?}");
        assert!(!names_criterion("AC-1", &c[0]), "{c:?}");
    }

    /// File extensions are read in any case.
    #[test]
    fn extensions_are_read_in_any_case() {
        assert_eq!(Syntax::of("tests/T.CS"), Syntax::Attributes);
        assert_eq!(Syntax::of("src/test/T.JAVA"), Syntax::Attributes);
        assert_eq!(Syntax::of("tests/test_a.PY"), Syntax::NoAttributes);
        assert_eq!(Syntax::of("src/a.RS"), Syntax::Rust);
        let c = one_case("tests/T.CS", &["[Fact]", "public void AC_1_x() {}"]);
        assert!(names_criterion("AC-1", &c), "{c:?}");
    }

    /// `\` escapes inside backticks in a JS template, not in a Kotlin backticked name.
    #[test]
    fn backtick_escapes_follow_the_language() {
        // Kotlin: the name ends at the backtick after `\`, so the `/*` after it is a comment
        // and the next line is inside it.
        let c = added_case_names(
            "src/test/kotlin/T.kt",
            &["@Test fun `AC-1 x\\`() {} /*", "@Test fun `AC-2 y`() {}"],
        );
        assert_eq!(c, ["AC-1 x\\"]);
        // JS: `\`` stays inside the template table, so `/*` is in it, not a comment.
        let c = added_case_names(
            "test/a.test.js",
            &["test.each`a \\` /* b`('AC-2 y', () => {})"],
        );
        assert_eq!(c, ["AC-2 y"]);
    }

    #[test]
    fn a_criterion_needs_a_test_named_for_it_and_a_counted_run() {
        // A comment naming the criterion is not a test of it.
        let comment = diff(
            "tests/export.rs",
            false,
            &["// AC-1 and AC-2", "#[test]", "fn unrelated() {}"],
            &[],
        );
        let o = evaluate(&inputs(&comment, "Export", Some(DOC)));
        assert_eq!(o.criteria_missing, ["AC-1", "AC-2"]);
        // The acceptance check measured them on the landed change: it names them as open.
        assert_eq!(o.acceptance_open, ["AC-1", "AC-2"]);
        let acceptance = o
            .completion_checks()
            .into_iter()
            .find(|c| c.id == "acceptance")
            .unwrap();
        assert_eq!(acceptance.open, ["AC-1", "AC-2"]);
        // A runner that reported no count proves no test ran.
        let named = diff(
            "tests/export.rs",
            false,
            &[
                "#[test]",
                "fn ac1_downloads() {}",
                "#[test]",
                "fn ac2_admin() {}",
            ],
            &[],
        );
        let mut uncounted = inputs(&named, "Export", Some(DOC));
        uncounted.tests_counted = None;
        assert_eq!(evaluate(&uncounted).criteria_missing, ["AC-1", "AC-2"]);
    }

    /// The names of the JS cases a diff adds.
    fn js_cases(added: &[&str]) -> Vec<String> {
        test_diff(&diff("test/ops.test.js", false, added, &[]), &[]).added_cases
    }

    /// Prettier puts a long test name on the line after `test(`: the name is still read.
    #[test]
    fn a_test_name_on_the_line_after_the_call_is_read() {
        // The real shape (gridcalc-sort, `test/ops.test.js`).
        let real = js_cases(&[
            "test(",
            "  'AC-7 ASK-8 ASK-18: \"When I delete the last item of a list, the total under it turns into ' +",
            "    '#CYCLE!. Deleting an item in the middle is fine.\"',",
            "  () => {",
            "    assert.equal(values(last).A3, '3');",
            "  },",
            ");",
        ]);
        assert_eq!(real.len(), 1, "{real:?}");
        assert!(names_criterion("AC-7", &real[0]), "{real:?}");
        // Double quotes, template literals, `it(`, `await test(` and `test.each(…)(`.
        for (open, name) in [
            ("test(", "  \"AC-1: a CSV downloads\","),
            ("it(", "  `AC-1: a CSV downloads`,"),
            ("await test(", "  'AC-1: a CSV downloads',"),
            ("await t.test(", "  'AC-1: a CSV downloads',"),
            ("test.each([[1], [2]])(", "  'AC-1: a CSV downloads %d',"),
        ] {
            let c = js_cases(&[
                open,
                name,
                "  () => {",
                "    expect(1).toBe(1);",
                "  },",
                ");",
            ]);
            assert_eq!(c.len(), 1, "{open}: {c:?}");
            assert!(names_criterion("AC-1", &c[0]), "{open}: {c:?}");
        }
        // Blank lines and comments between the call and the name.
        let commented = js_cases(&[
            "test(",
            "",
            "  // the export case",
            "  /* spans",
            "     two lines */",
            "  'AC-1: a CSV downloads',",
            "  () => {},",
            ");",
        ]);
        assert!(names_criterion("AC-1", &commented[0]), "{commented:?}");
        // A name on the call line is read as before.
        let inline = js_cases(&["it('AC-2: admins export', () => {", "});"]);
        assert!(names_criterion("AC-2", &inline[0]), "{inline:?}");
    }

    /// Only the call's first argument names a test: an id in a comment, in the body or on a
    /// later line still does not count.
    #[test]
    fn a_multi_line_test_is_named_only_by_its_first_argument() {
        let open = |added: &[&str]| {
            let c = js_cases(added);
            assert_eq!(c.len(), 1, "{c:?}");
            c[0].clone()
        };
        // An id only in a comment before the name.
        let c = open(&[
            "test(",
            "  // AC-1",
            "  'exports a file',",
            "  () => {},",
            ");",
        ]);
        assert!(!names_criterion("AC-1", &c), "{c:?}");
        // An id only in the body of a test whose first argument is a function.
        let c = open(&[
            "test(",
            "  () => {",
            "    expect(run('AC-1')).toBe(true);",
            "  },",
            ");",
        ]);
        assert!(!names_criterion("AC-1", &c), "{c:?}");
        // A string only after other code on the next line is not the name.
        let c = open(&["test(", "  name, 'AC-1',", "  () => {},", ");"]);
        assert!(!names_criterion("AC-1", &c), "{c:?}");
        // A string beyond the look-ahead is not the name.
        // The look-ahead is 8 lines: a name 8 lines after the call is read, 9 is not.
        let at = |blanks: usize| {
            let mut lines = vec!["test("];
            lines.extend(vec![""; blanks]);
            lines.extend(["  'AC-1',", "  () => {},", ");"]);
            open(&lines)
        };
        assert!(names_criterion("AC-1", &at(7)), "{:?}", at(7));
        assert!(!names_criterion("AC-1", &at(8)), "{:?}", at(8));
        // The table of a multi-line `test.each([` is not a name.
        let c = open(&["test.each([", "  'AC-1',", "])('exports %s', () => {});"]);
        assert!(!names_criterion("AC-1", &c), "{c:?}");
        // Another hunk's added line does not name a call left open at the end of a hunk.
        let split = "diff --git a/test/ops.test.js b/test/ops.test.js\n\
             --- a/test/ops.test.js\n+++ b/test/ops.test.js\n\
             @@ -1 +1 @@\n+test(\n@@ -40 +40 @@\n+  'AC-1: a CSV downloads',\n";
        let c = test_diff(split, &[]).added_cases;
        assert!(!c.iter().any(|l| names_criterion("AC-1", l)), "{c:?}");
        // End to end: a criterion named only in the body stays missing; one named on the
        // line after the call is met.
        let d = diff(
            "test/export.test.js",
            false,
            &[
                "test(",
                "  'AC-1: a CSV downloads',",
                "  () => {",
                "    // AC-2 is covered elsewhere",
                "  },",
                ");",
            ],
            &[],
        );
        assert_eq!(
            evaluate(&inputs(&d, "Export", Some(DOC))).criteria_missing,
            ["AC-2"]
        );
    }

    fn named(added: &[&str], id: &str) -> bool {
        js_cases(added).iter().any(|l| names_criterion(id, l))
    }

    #[test]
    fn a_string_after_commented_code_is_not_the_name() {
        assert!(!named(
            &[
                "test(",
                "  /* title */ titleVar,",
                "  'AC-1: not the name',",
                "  () => {},",
                ");"
            ],
            "AC-1"
        ));
        assert!(!named(
            &[
                "test(",
                "  /* a",
                "  */ titleVar,",
                "  'AC-1: not the name',",
                "  () => {},",
                ");"
            ],
            "AC-1"
        ));
    }

    #[test]
    fn a_name_after_a_block_comment_on_its_line_is_read() {
        assert!(named(
            &["test(", "  /* why */ 'AC-1: real',", "  () => {},", ");"],
            "AC-1"
        ));
        assert!(named(
            &["test(", "  /* a", "  */ 'AC-1: real',", "  () => {},", ");"],
            "AC-1"
        ));
    }

    #[test]
    fn an_open_call_with_a_trailing_comment_is_still_open() {
        assert!(named(
            &["test( // export", "  'AC-1: real',", "  () => {},", ");"],
            "AC-1"
        ));
        assert!(named(
            &["test( /* export */", "  'AC-1: real',", "  () => {},", ");"],
            "AC-1"
        ));
        // `//` inside a string is not a comment.
        assert!(named(&["it('AC-1 see http://x', () => {});"], "AC-1"));
    }

    #[test]
    fn an_id_in_a_comment_or_table_on_the_marker_line_is_not_a_name() {
        assert!(!named(
            &["test( // 'AC-1'", "  name,", "  () => {},", ");"],
            "AC-1"
        ));
        assert!(!named(
            &[
                "test.each([['AC-1']])(",
                "  'exports %s',",
                "  () => {},",
                ");"
            ],
            "AC-1"
        ));
        // Nor a string after the first argument.
        assert!(!named(&["test(name, 'AC-1', () => {});"], "AC-1"));
    }

    /// Prettier's multi-line `test.each([` table: the call opens on the `])(` line.
    #[test]
    fn a_multi_line_each_table_is_skipped_to_the_call_name() {
        assert!(named(
            &[
                "test.each([",
                "  [1],",
                "  [2],",
                "])(",
                "  'AC-1: x %d',",
                "  () => {},",
                ");"
            ],
            "AC-1"
        ));
        assert!(named(
            &["it.each([", "  ['a', 1],", "])('AC-1: x %s', () => {});"],
            "AC-1"
        ));
        assert!(named(
            &[
                "test.each`",
                "  a | b",
                "  ${1} | ${2}",
                "`('AC-1: $a', () => {});"
            ],
            "AC-1"
        ));
        // A table value is not the name, whichever line it is on.
        assert!(!named(
            &[
                "test.each([",
                "  ['AC-1'],",
                "])(",
                "  name,",
                "  () => {},",
                ");"
            ],
            "AC-1"
        ));
        assert!(!named(
            &["test.each([", "  'AC-1',", "])('exports %s', () => {});"],
            "AC-1"
        ));
    }

    #[test]
    fn each_elsewhere_on_the_marker_line_does_not_unname_the_test() {
        for l in [
            "test('AC-1 supports test.each', () => {})",
            "it('AC-1 rows', () => { $('li').each(f); });",
            "it('AC-1 rows', () => rows.each((r) => r.ok()))",
            "it.each<[number]>([1])('AC-1 %s', (n) => {})",
        ] {
            assert!(named(&[l], "AC-1"), "{l}");
        }
    }

    #[test]
    fn escaped_quote_in_a_name_is_read() {
        assert!(named(&["it('it\\'s AC-1', () => {})"], "AC-1"));
        // The escaped quote does not end the string, so the `//` after it is not a comment.
        assert!(named(&["it('it\\'s // AC-1', () => {})"], "AC-1"));
    }

    #[test]
    fn non_ascii_around_the_name_does_not_panic() {
        assert!(named(
            &[
                "test.each([",
                "  ['é中'],",
                "])(",
                "  'AC-1 😀',",
                "  () => {}",
                ")"
            ],
            "AC-1"
        ));
        assert!(named(&["test(/* é */ 'AC-1', () => {})"], "AC-1"));
    }

    /// The table scan keeps strings whole: an escaped quote does not end one, and a quote left
    /// open at the end of a line (a regex literal) ends there.
    #[test]
    fn strings_in_an_each_table_are_skipped_whole() {
        assert!(named(
            &[
                "test.each([",
                "  ['a\\'b', 'c'],",
                "])(",
                "  'AC-1 %s',",
                "  () => {},",
                ");"
            ],
            "AC-1"
        ));
        assert!(named(
            &[
                "test.each([",
                "  [1], /'/,",
                "])(",
                "  'AC-1 %s',",
                "  () => {},",
                ");"
            ],
            "AC-1"
        ));
    }

    /// A table that does not balance, or is not followed by the call, gives no name.
    #[test]
    fn a_broken_or_unfollowed_each_table_gives_no_name() {
        assert!(!named(&["test.each)('x')('AC-1', () => {})"], "AC-1"));
        assert!(!named(
            &["test.each([1]).foo(", "  'AC-1',", "  () => {},", ");"],
            "AC-1"
        ));
        assert!(!named(
            &["test.each([1]),", "  'AC-1',", "  () => {},", ");"],
            "AC-1"
        ));
        assert!(!named(&["test.each([1]) + 'AC-1';"], "AC-1"));
    }

    /// Cases that already held: they stay as they are.
    #[test]
    fn removed_crlf_hunk_and_non_name_strings_keep_their_reading() {
        // Removed lines declare no new test.
        let removed = diff(
            "test/ops.test.js",
            false,
            &[],
            &["test(", "  'AC-1: x',", "  () => {},", ");"],
        );
        assert!(test_diff(&removed, &[]).added_cases.is_empty());
        // A removed call left open at the end of a hunk takes no name from the next hunk: it
        // is a removed test, not one moved to the file that adds `AC-1: x`.
        let split = format!(
            "diff --git a/test/a.test.js b/test/a.test.js\n--- a/test/a.test.js\n+++ b/test/a.test.js\n\
             @@ -1 +0,0 @@\n-test(\n@@ -40 +39,0 @@\n-  'AC-1: x',\n{}",
            diff("test/b.test.js", false, &["test('AC-1: x', () => {});"], &[])
        );
        let t = test_diff(&split, &[]);
        assert_eq!((t.added_tests, t.removed_tests), (1, 1), "{t:?}");
        // CRLF line endings.
        let crlf = "diff --git a/test/a.test.js b/test/a.test.js\r\n--- a/test/a.test.js\r\n\
             +++ b/test/a.test.js\r\n@@ -0,0 +1,4 @@\r\n+test(\r\n+  'AC-1: x',\r\n+  () => {},\r\n+);\r\n";
        let c = test_diff(crlf, &[]).added_cases;
        assert!(c.iter().any(|l| names_criterion("AC-1", l)), "{c:?}");
        // A hunk header inside the look-ahead ends it.
        let split = "diff --git a/test/a.test.js b/test/a.test.js\n--- a/test/a.test.js\n\
             +++ b/test/a.test.js\n@@ -0,0 +1,2 @@\n+test(\n+\n@@ -9,0 +12 @@\n+  'AC-1: x',\n";
        let c = test_diff(split, &[]).added_cases;
        assert!(!c.iter().any(|l| names_criterion("AC-1", l)), "{c:?}");
        // describe, a variable, a call and a template over a variable do not name a test.
        assert!(!named(
            &[
                "describe(",
                "  'AC-1: export',",
                "  () => {",
                "    test('downloads', () => {});",
                "  },",
                ");"
            ],
            "AC-1"
        ));
        assert!(!named(
            &[
                "const title = 'AC-1: export';",
                "test(",
                "  title,",
                "  () => {},",
                ");"
            ],
            "AC-1"
        ));
        assert!(!named(
            &["test(", "  fmt('AC-1'),", "  () => {},", ");"],
            "AC-1"
        ));
        assert!(!named(
            &[
                "const id = 'AC-1';",
                "test(",
                "  `${id} exports`,",
                "  () => {},",
                ");"
            ],
            "AC-1"
        ));
    }

    #[test]
    fn nothing_landed_skips_and_unreadable_diffs_fail() {
        let mut inp = Inputs {
            landed: false,
            ..Default::default()
        };
        let o = evaluate(&inp);
        assert!(o
            .checks
            .iter()
            .all(|(_, r)| r.clone().unwrap_err().contains("Skipped")));
        inp.landed = true;
        let o = evaluate(&inp);
        assert!(check(&o, "tests_kept").is_err() && check(&o, "acceptance").is_err());
        // Criteria it could not measure are missing, but not measured as open.
        inp.requirements = Some(DOC);
        let o = evaluate(&inp);
        assert_eq!(o.criteria_missing, ["AC-1", "AC-2"]);
        assert!(o.acceptance_open.is_empty());
    }

    /// Each asked exact string needs runtime evidence: only a string every change of which made
    /// a test fail passes; one not proven, not in the added code, or on a commit whose tests
    /// failed is not shown exact, and so is one whose runs could not be made.
    #[test]
    fn exact_strings_pass_only_on_runtime_evidence() {
        use crate::exact_proof::{Proof, Verdict};
        let exact = vec![("€50.00 → $54.25".to_owned(), "ASK-1".to_owned())];
        let proof = |verdict| Proof {
            exact: exact[0].0.clone(),
            origin: exact[0].1.clone(),
            verdict,
            occurrences: 1,
            cap_hit: false,
            runs: Vec::new(),
            change: String::new(),
            reused: false,
            in_tests: false,
        };
        let diff = "diff --git a/src/row.js b/src/row.js\n+++ b/src/row.js\n@@ -0,0 +1 @@\n+x\n";
        let mut inp = inputs(diff, "Show the total.", None);
        // No exact string: nothing to show.
        assert!(check(&evaluate(&inp), "exact_strings").is_ok());
        inp.exact = exact.clone();
        inp.exact_proofs = Some(vec![proof(Verdict::Proven)]);
        assert!(check(&evaluate(&inp), "exact_strings").is_ok());
        for (verdict, why) in [
            (Verdict::NotProven, "no test failed when it was changed"),
            (
                Verdict::NotFound,
                "nor its added test lines hold it as written",
            ),
            (
                Verdict::BaselineFailed,
                "the tests did not pass on this commit",
            ),
        ] {
            inp.exact_proofs = Some(vec![proof(verdict)]);
            let err = check(&evaluate(&inp), "exact_strings").clone().unwrap_err();
            assert!(
                err.starts_with("Not shown exact: add an enabled test that asserts the produced output equals or contains ASK-1's \"€50.00 → $54.25\" written literally (")
                    && err.contains(why),
                "{err}"
            );
        }
        inp.exact_proofs = Some(vec![proof(Verdict::InputAlsoHolds)]);
        let err = check(&evaluate(&inp), "exact_strings").clone().unwrap_err();
        assert!(
            err.starts_with("Could not prove exact automatically because the test's own setup holds the literal:")
                && err.contains("the test's own setup or input also holds it"),
            "{err}"
        );
        // When mixed with a real missing literal, the standard Not shown exact message applies.
        inp.exact = vec![
            ("€50.00 → $54.25".to_owned(), "ASK-1".to_owned()),
            ("Total".to_owned(), "ASK-2".to_owned()),
        ];
        inp.exact_proofs = Some(vec![
            proof(Verdict::InputAlsoHolds),
            Proof {
                exact: "Total".to_owned(),
                origin: "ASK-2".to_owned(),
                ..proof(Verdict::NotFound)
            },
        ]);
        let mixed = check(&evaluate(&inp), "exact_strings").clone().unwrap_err();
        assert!(mixed.starts_with("Not shown exact:"), "{mixed}");
        inp.exact = exact.clone();
        inp.exact_proofs = None;
        assert!(check(&evaluate(&inp), "exact_strings")
            .clone()
            .unwrap_err()
            .contains("could not be checked"));
        // Not landed: skipped.
        inp.landed = false;
        assert!(check(&evaluate(&inp), "exact_strings")
            .clone()
            .unwrap_err()
            .contains("Skipped"));
        assert_eq!(
            DoneGate::ExactStrings.repair(),
            (
                RepairRoute::Revise,
                "Add an enabled test that asserts the produced output equals or contains each asked exact string, written literally."
            )
        );
    }

    /// Only an Orchestrator's run (not a scheduled occurrence) whose one failing check is
    /// `exact_strings` is held for the Orchestrator; anything else waits for the person.
    #[test]
    fn only_exact_strings_alone_on_an_orchestrator_run_goes_to_the_orchestrator() {
        let row = |params: Value, occurrence: Option<&str>| WorkflowRow {
            workflow_id: "wf-1".into(),
            definition_id: "adl.issue-to-pr".into(),
            definition_version: 1,
            issue_id: "local-1".into(),
            project_id: "proj".into(),
            correlation_id: "c".into(),
            status: "running".into(),
            stage_index: 0,
            generation: 1,
            dry_run: false,
            params,
            graph: Vec::new(),
            accepted: BTreeMap::new(),
            outputs: serde_json::Map::new(),
            escalation: None,
            occurrence_id: occurrence.map(str::to_owned),
            created_at: String::new(),
            updated_at: String::new(),
        };
        let orc = json!({"input": {"original_request": "Show it like '1 → 2'."}});
        let checks = |ids: &[&str]| json!({"checks": ids.iter().map(|id| failing(id, "open", &[])).collect::<Vec<_>>()});
        let exact = checks(&["exact_strings"]);
        assert!(orchestrator_decides(&row(orc.clone(), None), &exact));
        assert!(!orchestrator_decides(
            &row(orc.clone(), Some("occ-1")),
            &exact
        ));
        assert!(!orchestrator_decides(&row(json!({}), None), &exact));
        assert!(!orchestrator_decides(
            &row(orc.clone(), None),
            &checks(&["exact_strings", "tests_kept"])
        ));
        assert!(!orchestrator_decides(
            &row(orc.clone(), None),
            &checks(&["tests_kept"])
        ));
        assert!(!orchestrator_decides(&row(orc, None), &checks(&[])));
    }

    fn failing(id: &str, reason: &str, open: &[&str]) -> Value {
        json!({"id": id, "ok": false, "reason": reason, "open": open})
    }

    /// The signature is the open work: which tasks, items and criteria, in any order.
    #[test]
    fn a_failure_signature_is_the_open_work_each_failing_check_measured() {
        let check = |checks: Vec<Value>| json!({"checks": checks});
        let p2 = check(vec![
            json!({"id": "tests_on_base", "ok": true}),
            failing(
                "tasks",
                "Plan tasks not finished: P2 Backoff.",
                &["P2 Backoff"],
            ),
            failing("acceptance", "No passing test.", &["AC-2", "AC-1"]),
        ]);
        assert_eq!(
            failure_signature(&p2),
            json!({"open": [["tasks", ["P2 Backoff"]], ["acceptance", ["AC-1", "AC-2"]]]})
        );
        let reordered = check(vec![
            failing(
                "tasks",
                "Plan tasks not finished: P2 Backoff.",
                &["P2 Backoff"],
            ),
            failing("acceptance", "No passing test.", &["AC-1", "AC-2"]),
        ]);
        assert_eq!(failure_signature(&reordered), failure_signature(&p2));
        // Fewer criteria open, another task open, or another check failing is a new failure.
        for changed in [
            check(vec![
                failing(
                    "tasks",
                    "Plan tasks not finished: P2 Backoff.",
                    &["P2 Backoff"],
                ),
                failing("acceptance", "No passing test.", &["AC-2"]),
            ]),
            check(vec![
                failing("tasks", "Plan tasks not finished: P1 Mutex.", &["P1 Mutex"]),
                failing("acceptance", "No passing test.", &["AC-1", "AC-2"]),
            ]),
            check(vec![failing(
                "ask_completed",
                "Still requested: Keep the RangeError",
                &["Keep the RangeError"],
            )]),
        ] {
            assert_ne!(
                failure_signature(&changed),
                failure_signature(&p2),
                "{changed}"
            );
        }
        // A check skipped until earlier ones pass is left out while another failed.
        let skipped = check(vec![
            failing(
                "tasks",
                "Plan tasks not finished: P2 Backoff.",
                &["P2 Backoff"],
            ),
            failing("acceptance", "No passing test.", &["AC-1", "AC-2"]),
            failing("run_command", SKIPPED, &[]),
        ]);
        assert_eq!(failure_signature(&skipped), failure_signature(&p2));
    }

    /// A failing test command or an unreadable reply says nothing about which work is open: a
    /// round that fixed test A and broke test B fails with the same reason. Such a failure
    /// never counts as a repair round that left the same work open.
    #[test]
    fn a_failure_that_did_not_measure_the_open_work_has_no_signature() {
        let tests_failed = json!({"checks": [
            failing("tests_on_base", "A verification command failed on main.", &[]),
        ]});
        assert_eq!(failure_signature(&tests_failed), Value::Null);
        let with_tasks = json!({"checks": [
            failing("tests_on_base", "The project's test failed on the run's work.", &[]),
            failing("tasks", "Plan tasks not finished: P2 Backoff.", &["P2 Backoff"]),
        ]});
        assert_eq!(failure_signature(&with_tasks), Value::Null);
        let unread = json!({"checks": [failing(
            "tasks",
            "Tamma's completion check reply could not be read. Not verified: P1 Mutex.",
            &[],
        )]});
        assert_eq!(failure_signature(&unread), Value::Null);
        let only_skipped = json!({"checks": [
            failing("tasks", SKIPPED, &[]),
        ]});
        assert_eq!(failure_signature(&only_skipped), Value::Null);
        assert_eq!(failure_signature(&json!({"checks": []})), Value::Null);
    }

    /// The card names the open work: task names and requests as they are, criteria with their
    /// wording (or their id alone when the requirements give none).
    #[test]
    fn open_work_names_tasks_requests_and_each_criterion_with_its_wording() {
        let tasks = failing(
            "tasks",
            "Plan tasks not finished: P2 Backoff.",
            &["P2 Backoff"],
        );
        let ask = failing("ask_completed", "Still requested", &["validate perPage"]);
        let acceptance = failing("acceptance", "No passing test", &["AC-1", "AC-2"]);
        let tests = failing("tests_on_base", "exit 1", &[]);
        let local = json!({"criteria": [
            {"id": "AC-1", "text": "A CSV downloads", "evidence": "none"},
            {"id": "AC-2", "text": " ", "evidence": "none"},
            {"id": "P2 Backoff", "text": "not a criterion", "evidence": "none"},
        ]});
        assert_eq!(
            open_work(&[&tasks, &ask, &acceptance, &tests], &local),
            json!({
                "tasks": ["P2 Backoff"],
                "ask_completed": ["validate perPage"],
                "acceptance": ["AC-1: A CSV downloads", "AC-2"],
            })
        );
        assert_eq!(
            open_work(&[&json!({"open": ["x"]})], &Value::Null),
            json!({})
        );
    }

    #[test]
    fn reasons_and_counts_carry_no_file_names() {
        let d = diff("tests/secret_name.rs", true, &[], &["#[test]", "fn a() {}"]);
        let o = evaluate(&inputs(&d, "Add 2 tests", Some(DOC)));
        let wire = format!("{:?}{}", o.checks, o.counts);
        assert!(!wire.contains("secret_name"), "{wire}");
        assert!(
            o.evidence.to_string().contains("secret_name"),
            "kept locally"
        );
    }

    #[test]
    fn excerpts_are_bounded_and_the_message_names_the_checks() {
        assert!(excerpt(&"x".repeat(5_000)).chars().count() <= EXCERPT_CHARS);
        assert_eq!(
            not_done_message(&["tests_on_base".into(), "acceptance".into()]),
            "Not done: tests_on_base, acceptance"
        );
    }

    #[test]
    fn person_sent_back_checks_persists_across_generations_and_skips_non_person_or_confirm_cards() {
        let dir = tempfile::tempdir().unwrap();
        let conn = crate::db::open(&dir.path().join("workflows.sqlite"), "2026-01-01").unwrap();
        let insert = |n: i64, gen: i64, request: Value, response: Value, by: &str| {
            conn.execute(
                "INSERT INTO bookmarks (bookmark_id, workflow_id, generation, gate, subject_id,
                    subject_revision, attempt, request, response_schema, opened_at, closed_at,
                    consumed_by, response)
                 VALUES (?1, 'wf-sb', ?2, ?3, ?4, 'check', ?5, ?6, 'not-done/v1',
                    '2026-01-01', '2026-01-02', ?7, ?8)",
                params![
                    format!("bm-{n}"),
                    gen,
                    GATE,
                    NOT_DONE,
                    n,
                    request.to_string(),
                    by,
                    response.to_string()
                ],
            )
            .unwrap();
        };
        // Non-person principals are ignored.
        insert(
            1,
            0,
            json!({"failed_checks": ["tests_kept"]}),
            json!({"decision": "request_revision"}),
            "orc:proj:1",
        );
        insert(
            2,
            0,
            json!({"failed_checks": ["test_count"]}),
            json!({"decision": "request_revision"}),
            "automation",
        );
        // Confirmation-only cards and accept/reject answers are ignored.
        insert(
            3,
            0,
            json!({"failed_checks": ["run_command"], "needs_confirmation": ["d1"]}),
            json!({"decision": "request_revision"}),
            "local-uid:501",
        );
        insert(
            4,
            0,
            json!({"failed_checks": ["decision_gate"], "confirm_completion": true}),
            json!({"decision": "request_revision"}),
            "local-uid:501",
        );
        insert(
            5,
            0,
            json!({"failed_checks": ["acceptance"]}),
            json!({"decision": "accept", "override_checks": true}),
            "local-uid:501",
        );
        assert!(person_sent_back_checks(&conn, "wf-sb").unwrap().is_empty());

        // Person request_revision in gen 1 and check_again in gen 2 are both retained.
        insert(
            6,
            1,
            json!({"failed_checks": ["exact_strings"]}),
            json!({"decision": "request_revision"}),
            "local-uid:501",
        );
        insert(
            7,
            2,
            json!({"failed_checks": ["tests_on_head"]}),
            json!({"decision": "check_again"}),
            "local:test",
        );
        let sent = person_sent_back_checks(&conn, "wf-sb").unwrap();
        assert!(sent.contains("exact_strings"));
        assert!(sent.contains("tests_on_head"));
        assert_eq!(sent.len(), 2);
    }

    #[test]
    fn active_overrides_are_scoped_to_generation_head_and_person() {
        let mut outputs = serde_json::Map::new();
        outputs.insert("implement".into(), json!({"head": "head-current"}));
        outputs.insert(
            "completion_overrides".into(),
            json!([
                {
                    "generation": 1,
                    "implementation_head": "head-current",
                    "overridden_checks": ["tests_kept"],
                    "principal": "local-uid:501",
                    "bookmark_id": "bm-old-gen",
                    "at": "2026-01-01"
                },
                {
                    "generation": 2,
                    "implementation_head": "head-stale",
                    "overridden_checks": ["test_count"],
                    "principal": "local-uid:501",
                    "bookmark_id": "bm-stale-head",
                    "at": "2026-01-01"
                },
                {
                    "generation": 2,
                    "implementation_head": "head-current",
                    "overridden_checks": ["acceptance"],
                    "principal": "orc:proj:1",
                    "bookmark_id": "bm-orc",
                    "at": "2026-01-01"
                },
                {
                    "generation": 2,
                    "implementation_head": "head-current",
                    "overridden_checks": ["tests_on_head", "exact_strings"],
                    "principal": "local-uid:501",
                    "bookmark_id": "bm-valid",
                    "note": "verified by hand",
                    "at": "2026-01-01"
                }
            ]),
        );
        let wf = WorkflowRow {
            workflow_id: "wf-ov".into(),
            definition_id: "adl.issue-to-pr".into(),
            definition_version: 1,
            issue_id: "local-1".into(),
            project_id: "proj".into(),
            correlation_id: "c".into(),
            status: "running".into(),
            stage_index: 0,
            generation: 2,
            dry_run: false,
            params: json!({}),
            graph: vec![crate::engine::StageDef::Implement {
                stage_id: "implement".into(),
                plan_stage: "plan".into(),
                test_spec_stage: "test_spec".into(),
            }],
            accepted: BTreeMap::new(),
            outputs,
            escalation: None,
            occurrence_id: None,
            created_at: String::new(),
            updated_at: String::new(),
        };
        let active = active_overrides_for(&wf, None, None);
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].bookmark_id, "bm-valid");
        assert!(override_for(&active, "exact_strings").is_some());
        assert!(override_for(&active, "tests_on_head").is_some());
        // Pre-merge tests_on_head override covers post-merge tests_on_base for same head/gen.
        assert!(override_for(&active, "tests_on_base").is_some());
        assert!(override_for(&active, "tests_kept").is_none());
        assert!(override_for(&active, "test_count").is_none());
        assert!(override_for(&active, "acceptance").is_none());
    }

    #[test]
    fn paired_device_revision_note_cannot_confirm_changed_commands_in_answers_or_resume() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("workflows.sqlite");
        let conn = crate::db::open(&db_path, "2026-12-26T00:00:00Z").unwrap();
        let wf_id = "wf-confirm-guard";
        conn.execute(
            "INSERT INTO workflows (workflow_id, definition_id, definition_version, issue_id,
                project_id, correlation_id, status, stage_index, generation, dry_run, params,
                graph, accepted, outputs, created_at, updated_at)
             VALUES (?1, 'coding', 1, 'iss-1', 'proj-1', ?1, 'escalated', 0, 1, 0, '{}',
                '[]', '[]',
                '{\"completion_check\":{\"verdict\":\"not_done\"},\"completion_test_cache\":{\"head\":\"abc\"}}',
                '2026-12-26T00:00:00Z', '2026-12-26T00:00:00Z')",
            [wf_id],
        )
        .unwrap();
        let request = json!({
            "kind": NOT_DONE,
            "revision": "rev-1",
            "failed_checks": ["acceptance"],
            "needs_confirmation": ["sha256:cmd-1"],
            "no_plan": true,
        });
        let resp = json!({
            "decision": "request_revision",
            "feedback": "I confirm the commands",
        });
        conn.execute(
            "INSERT INTO bookmarks (bookmark_id, workflow_id, generation, gate, subject_id,
                subject_revision, attempt, request, response_schema, opened_at, closed_at,
                consumed_by, response)
             VALUES ('bm-phone', ?1, 1, 'user_escalation', ?2, 'rev-1', 1, ?3, 'done-gate/v1',
                '2026-12-26T00:00:00Z', '2026-12-26T00:01:00Z', 'device:phone-1', ?4)",
            rusqlite::params![wf_id, NOT_DONE, request.to_string(), resp.to_string()],
        )
        .unwrap();

        // 1. Guard in `answers()`: a paired phone's "confirm" note must NOT confirm commands.
        let wf = crate::engine::load_workflow(&conn, wf_id).unwrap();
        let phone_answers = answers(&conn, &wf).unwrap();
        assert!(
            phone_answers.confirmed.is_empty(),
            "paired device note must not confirm changed commands: {:?}",
            phone_answers.confirmed
        );

        // 2. Guard in `resume()`: with a paired device principal and non-test gate, `confirms`
        // stays false so `completion_test_cache` is preserved (it is only cleared when
        // `confirms == true`).
        let bm = crate::tasks::get_bookmark(&conn, "bm-phone")
            .unwrap()
            .unwrap();
        resume(
            &conn,
            &wf,
            &bm,
            "device:phone-1",
            Some("I confirm the commands"),
            false,
            "2026-12-26T00:01:00Z",
        )
        .unwrap();
        let after_phone = crate::engine::load_workflow(&conn, wf_id).unwrap();
        assert!(
            after_phone.outputs.get("completion_test_cache").is_some(),
            "paired device note must not trigger command-confirmation cache invalidation"
        );

        // 3. Contrast with local computer principal: both `answers()` and `resume()` honor it.
        conn.execute(
            "UPDATE bookmarks SET consumed_by = 'local-uid:501' WHERE bookmark_id = 'bm-phone'",
            [],
        )
        .unwrap();
        let local_answers = answers(&conn, &after_phone).unwrap();
        assert_eq!(
            local_answers.confirmed,
            vec![("rev-1".to_owned(), "sha256:cmd-1".to_owned())]
        );
        resume(
            &conn,
            &after_phone,
            &bm,
            "local-uid:501",
            Some("I confirm the commands"),
            false,
            "2026-12-26T00:02:00Z",
        )
        .unwrap();
        let after_local = crate::engine::load_workflow(&conn, wf_id).unwrap();
        assert!(
            after_local.outputs.get("completion_test_cache").is_none(),
            "local computer confirmation must clear completion_test_cache"
        );
    }

    #[test]
    fn person_override_principal_is_strictly_fail_closed() {
        for allowed in [
            "local-uid:501",
            "local-uid:0",
            "device:saqr-phone-1",
            crate::tasks::LAWH_PRINCIPAL,
            "local:test",
        ] {
            assert!(
                is_person_override_principal(allowed),
                "expected allowed: {allowed:?}"
            );
            assert!(by_person(allowed), "expected by_person: {allowed:?}");
        }

        for denied in [
            "",
            "   ",
            "\t\n",
            " local-uid:501",
            "local-uid:501 ",
            "local-uid:",
            "local-uid:501 extra",
            "device:",
            "local:",
            "orchestrator",
            "orc:proj:1",
            "agent:implementer",
            "schedule:hourly",
            "tammad.saqr",
            "tammad.threads",
            "tammad.connectors",
            crate::events::STORE_PRINCIPAL,
            "devrun:1",
            "automation:nightly",
            "tutorial:1",
            "rules:auto",
            "mcp:client",
            "cron:daily",
            "system:daemon",
            "provider:claude",
            "worker:1",
            "unknown-principal",
        ] {
            assert!(
                !is_person_override_principal(denied),
                "expected override denied: {denied:?}"
            );
        }

        // Hardened by_person also rejects whitespace, orchestrator, tammad.*, and prefixed bots.
        for non_person in [
            "",
            "   ",
            " local-uid:501 ",
            "orchestrator",
            "tammad.saqr",
            "tammad.threads",
            "tammad.connectors",
            "devrun:1",
            "automation:nightly",
            "tutorial:1",
            "rules:auto",
            "mcp:client",
            "cron:daily",
        ] {
            assert!(
                !by_person(non_person),
                "expected !by_person: {non_person:?}"
            );
        }
    }

    #[test]
    fn active_overrides_fail_closed_on_cloud_revision_missing_head_and_moved_base() {
        // (a) Cloud workflow (no Implement stage, implementation_head = None):
        //     override for commit-a applies only to commit-a, never commit-b or None.
        let mut cloud_outputs = serde_json::Map::new();
        cloud_outputs.insert(
            "completion_overrides".into(),
            json!([{
                "generation": 1,
                "revision": "commit-a",
                "stage": "completion",
                "overridden_checks": ["tests_on_base"],
                "principal": "local-uid:501",
                "bookmark_id": "bm-cloud",
                "at": "2026-01-01"
            }]),
        );
        let cloud_wf = WorkflowRow {
            workflow_id: "wf-cloud".into(),
            definition_id: "cloud.issue-to-pr".into(),
            definition_version: 1,
            issue_id: "local-1".into(),
            project_id: "proj".into(),
            correlation_id: "c".into(),
            status: "running".into(),
            stage_index: 0,
            generation: 1,
            dry_run: false,
            params: json!({}),
            graph: vec![crate::engine::StageDef::Cloud {
                playbook: "cloud".into(),
            }],
            accepted: BTreeMap::new(),
            outputs: cloud_outputs,
            escalation: None,
            occurrence_id: None,
            created_at: String::new(),
            updated_at: String::new(),
        };
        assert_eq!(
            active_overrides_for(&cloud_wf, Some("commit-a"), None).len(),
            1
        );
        assert!(
            active_overrides_for(&cloud_wf, Some("commit-b"), None).is_empty(),
            "cloud override for commit-a must not apply to commit-b"
        );
        assert!(
            active_overrides_for(&cloud_wf, None, None).is_empty(),
            "cloud override with revision must fail closed when revision is missing"
        );

        // (b) Override with implementation_head: Some("head-old") fails closed when
        //     outputs["implement"]["head"] is missing or changed; and implementation_head: None
        //     fails closed when outputs["implement"]["head"] is present.
        let make_impl_wf = |head_out: Option<&str>, overrides: Value| WorkflowRow {
            workflow_id: "wf-impl".into(),
            definition_id: "adl.issue-to-pr".into(),
            definition_version: 1,
            issue_id: "local-1".into(),
            project_id: "proj".into(),
            correlation_id: "c".into(),
            status: "running".into(),
            stage_index: 0,
            generation: 1,
            dry_run: false,
            params: json!({}),
            graph: vec![crate::engine::StageDef::Implement {
                stage_id: "implement".into(),
                plan_stage: "plan".into(),
                test_spec_stage: "test_spec".into(),
            }],
            accepted: BTreeMap::new(),
            outputs: {
                let mut m = serde_json::Map::new();
                if let Some(h) = head_out {
                    m.insert("implement".into(), json!({"head": h}));
                }
                m.insert("completion_overrides".into(), overrides);
                m
            },
            escalation: None,
            occurrence_id: None,
            created_at: String::new(),
            updated_at: String::new(),
        };
        let old_head_override = json!([{
            "generation": 1,
            "revision": "head-old",
            "implementation_head": "head-old",
            "stage": "before_merge",
            "overridden_checks": ["tests_on_head"],
            "principal": "local-uid:501",
            "bookmark_id": "bm-head-old",
            "at": "2026-01-01"
        }]);
        assert!(
            active_overrides_for(
                &make_impl_wf(None, old_head_override.clone()),
                Some("head-old"),
                None,
            )
            .is_empty(),
            "(Some(head-old), None) must fail closed"
        );
        assert!(
            active_overrides_for(
                &make_impl_wf(Some("head-new"), old_head_override.clone()),
                Some("head-new"),
                None,
            )
            .is_empty(),
            "changed implementation head must fail closed"
        );
        let no_head_override = json!([{
            "generation": 1,
            "revision": "head-cur",
            "stage": "before_merge",
            "overridden_checks": ["tests_on_head"],
            "principal": "local-uid:501",
            "bookmark_id": "bm-no-head",
            "at": "2026-01-01"
        }]);
        assert!(
            active_overrides_for(
                &make_impl_wf(Some("head-cur"), no_head_override),
                Some("head-cur"),
                None,
            )
            .is_empty(),
            "(None, Some(head-cur)) must fail closed"
        );

        // (c) Moved base tip invalidates a pre-merge override scoped to an earlier base (or no base).
        let base_b1_override = json!([{
            "generation": 1,
            "revision": "head-cur",
            "base": "base-b1",
            "implementation_head": "head-cur",
            "stage": "before_merge",
            "overridden_checks": ["tests_on_head"],
            "principal": "local-uid:501",
            "bookmark_id": "bm-base-b1",
            "at": "2026-01-01"
        }]);
        let wf_base = make_impl_wf(Some("head-cur"), base_b1_override);
        assert_eq!(
            active_overrides_for(&wf_base, Some("head-cur"), Some("base-b1")).len(),
            1
        );
        assert!(
            active_overrides_for(&wf_base, Some("head-cur"), Some("base-b2")).is_empty(),
            "moved base tip B1 -> B2 must invalidate override"
        );
        // Post-merge completion check (base = None, merge commit revision) still honors the
        // pre-merge override for the same implementation_head.
        assert_eq!(
            active_overrides_for(&wf_base, Some("merge-commit-m1"), None).len(),
            1
        );
        // Override recorded without a base fails closed if base moves before merge.
        let wf_unbased = make_impl_wf(Some("head-old"), old_head_override);
        assert!(
            active_overrides_for(&wf_unbased, Some("head-old"), Some("base-b2")).is_empty(),
            "unbased pre-merge override must fail closed when base moved"
        );
    }

    #[test]
    fn resume_trims_whitespace_feedback_before_falling_back_to_response_reason() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = crate::db::open(&dir.path().join("workflows.sqlite"), "2026-01-01").unwrap();
        let tx = conn.transaction().unwrap();
        tx.execute(
            "INSERT INTO workflows (workflow_id, definition_id, definition_version, issue_id,
                project_id, correlation_id, status, stage_index, generation, dry_run, params,
                graph, accepted, outputs, created_at, updated_at)
             VALUES ('wf-trim', 'adl.issue-to-pr', 1, 'local-1', 'proj', 'c', 'escalated', 0, 1,
                0, '{}', '[]', '{}', '{}', '2026-01-01', '2026-01-01')",
            [],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO bookmarks (bookmark_id, workflow_id, generation, gate, subject_id,
                subject_revision, attempt, request, response_schema, opened_at, closed_at,
                consumed_by, response)
             VALUES ('bm-trim', 'wf-trim', 1, ?1, ?2, 'check', 1, ?3, 'not-done/v1',
                '2026-01-01', '2026-01-02', 'local-uid:501', ?4)",
            params![
                GATE,
                NOT_DONE,
                json!({
                    "kind": NOT_DONE,
                    "stage": "completion",
                    "failed_checks": ["tasks"],
                    "revision": "rev-1",
                })
                .to_string(),
                json!({
                    "decision": "accept",
                    "override_checks": true,
                    "reason": "  fallback reason kept  ",
                })
                .to_string(),
            ],
        )
        .unwrap();
        let wf = crate::engine::load_workflow(&tx, "wf-trim").unwrap();
        let bm = crate::tasks::get_bookmark(&tx, "bm-trim").unwrap().unwrap();
        resume(
            &tx,
            &wf,
            &bm,
            "local-uid:501",
            Some("   \t  "),
            false,
            "2026-01-02",
        )
        .unwrap();
        let reloaded = crate::engine::load_workflow(&tx, "wf-trim").unwrap();
        assert_eq!(
            reloaded.outputs["completion_overrides"][0]["note"],
            json!("fallback reason kept")
        );
    }

    /// Tabby i12t: when the only open gate is `run_command` waiting on the person's confirmation
    /// (no failed/missing script) and the person answers "Check again" (`revise`) without
    /// code-change feedback, `resume` re-verifies instead of launching a code revision round.
    /// When a script actually failed, or when the person gives code-change feedback, remediation
    /// still starts.
    #[test]
    fn check_again_on_confirmation_only_run_command_skips_code_remediation() {
        let graph =
            serde_json::to_string(&crate::engine::definition("adl.issue-to-pr").unwrap().stages)
                .unwrap();
        let run_case = |wf_id: &str, state: &str, feedback: Option<&str>| -> i64 {
            let dir = tempfile::tempdir().unwrap();
            let mut conn =
                crate::db::open(&dir.path().join("workflows.sqlite"), "2026-01-01").unwrap();
            let tx = conn.transaction().unwrap();
            let outputs = json!({
                "completion_check": {"verdict": "not_done"},
                "completion_test_cache": {"passed": true},
                "done_evidence": {
                    "run_commands": [
                        {"script": "deploy:local", "state": state}
                    ]
                }
            });
            tx.execute(
                "INSERT INTO workflows (workflow_id, definition_id, definition_version, issue_id,
                    project_id, correlation_id, status, stage_index, generation, dry_run, params,
                    graph, accepted, outputs, created_at, updated_at)
                 VALUES (?1, 'adl.issue-to-pr', 1, 'local-1', 'proj', 'c', 'running', 9, 0,
                    0, '{}', ?2, '{}', ?3, '2026-01-01', '2026-01-01')",
                params![wf_id, graph, outputs.to_string()],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO bookmarks (bookmark_id, workflow_id, generation, gate, subject_id,
                    subject_revision, attempt, request, response_schema, opened_at, closed_at,
                    consumed_by, response)
                 VALUES ('bm-1', ?1, 0, ?2, ?3, 'check', 1, ?4, 'not-done/v1',
                    '2026-01-01', '2026-01-02', 'local-uid:501', ?5)",
                params![
                    wf_id,
                    GATE,
                    NOT_DONE,
                    json!({
                        "kind": NOT_DONE,
                        "stage": "completion",
                        "failed_checks": ["run_command"],
                        "needs_confirmation": ["digest-deploy-local"],
                        "revision": "rev-1",
                    })
                    .to_string(),
                    json!({"decision": "request_revision"}).to_string(),
                ],
            )
            .unwrap();
            let wf = crate::engine::load_workflow(&tx, wf_id).unwrap();
            let bm = crate::tasks::get_bookmark(&tx, "bm-1").unwrap().unwrap();
            resume(
                &tx,
                &wf,
                &bm,
                "local-uid:501",
                feedback,
                false,
                "2026-01-02",
            )
            .unwrap();
            let reloaded = crate::engine::load_workflow(&tx, wf_id).unwrap();
            if reloaded.generation == 0 {
                assert!(reloaded.outputs.get("completion_check").is_none());
                assert!(reloaded.outputs.get("completion_test_cache").is_none());
            }
            reloaded.generation
        };
        // Confirmation-only + empty feedback: re-verify (no code remediation round).
        assert_eq!(run_case("wf-confirm-only", "needs_confirmation", None), 0);
        // Script actually failed: starts remediation round.
        assert_eq!(run_case("wf-failed", "failed", None), 1);
        // Explicit code-change feedback: starts remediation round.
        assert_eq!(
            run_case(
                "wf-with-feedback",
                "needs_confirmation",
                Some("Fix deploy:local to bind localhost:8787")
            ),
            1
        );
    }

    mod carry_probes {
        use super::*;
        use std::collections::BTreeMap;

        const BASE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        const B: &str = "cccccccccccccccccccccccccccccccccccccccc";

        fn local() -> Value {
            json!({"exact_proofs": [{"exact": "=B4*C4", "verdict": "input_also_holds"}], "base": null})
        }

        fn wf(rounds: Option<u64>, overrides: Value) -> WorkflowRow {
            let mut outputs = serde_json::Map::new();
            outputs.insert("implement".into(), json!({"head": B, "base_oid": BASE}));
            outputs.insert("completion_overrides".into(), overrides);
            if let Some(r) = rounds {
                outputs.insert("fix_rounds".into(), json!(r));
            }
            WorkflowRow {
                workflow_id: "wf-carry".into(),
                definition_id: "adl.issue-to-pr".into(),
                definition_version: 1,
                issue_id: "local-1".into(),
                project_id: "proj".into(),
                correlation_id: "c".into(),
                status: "running".into(),
                stage_index: 0,
                generation: 2,
                dry_run: false,
                params: json!({}),
                graph: vec![crate::engine::StageDef::Implement {
                    stage_id: "implement".into(),
                    plan_stage: "plan".into(),
                    test_spec_stage: "test_spec".into(),
                }],
                accepted: BTreeMap::new(),
                outputs,
                escalation: None,
                occurrence_id: None,
                created_at: String::new(),
                updated_at: String::new(),
            }
        }

        fn entry(wf: &WorkflowRow, edit: impl FnOnce(&mut Value)) -> Value {
            let mut v = json!({
                "generation": 2,
                "revision": A,
                "implementation_head": A,
                "stage": "before_merge",
                "overridden_checks": ["exact_strings"],
                "input_also_holds_sha256": input_also_holds_digest(wf, &local()).unwrap(),
                "principal": "local-uid:501",
                "bookmark_id": "bm-1",
                "at": "2026-01-01"
            });
            edit(&mut v);
            v
        }

        fn carries(rounds: Option<u64>, edit: impl FnOnce(&mut Value)) -> bool {
            let base = wf(rounds, json!([]));
            let e = entry(&base, edit);
            carryable_exact_override(&wf(rounds, json!([e])), &local()).is_some()
        }

        #[test]
        fn baseline_carries() {
            assert!(carries(Some(1), |_| {}));
        }

        #[test]
        fn only_after_exactly_one_fix_round() {
            assert!(!carries(None, |_| {}));
            assert!(!carries(Some(0), |_| {}));
            assert!(!carries(Some(2), |_| {}));
        }

        #[test]
        fn not_from_another_generation() {
            assert!(!carries(Some(1), |v| v["generation"] = json!(1)));
        }

        #[test]
        fn not_from_a_non_person() {
            assert!(!carries(Some(1), |v| v["principal"] = json!("agent:judge")));
        }

        #[test]
        fn only_a_decision_made_before_merge() {
            assert!(!carries(Some(1), |v| v["stage"] = json!("after_merge")));
            assert!(!carries(Some(1), |v| {
                v.as_object_mut().unwrap().remove("stage");
            }));
        }

        #[test]
        fn not_when_the_decision_covered_other_checks() {
            assert!(!carries(Some(1), |v| {
                v["overridden_checks"] = json!(["exact_strings", "ask_completed"]);
            }));
        }

        #[test]
        fn not_on_the_same_head() {
            assert!(!carries(Some(1), |v| {
                v["revision"] = json!(B);
                v["implementation_head"] = json!(B);
            }));
        }

        #[test]
        fn not_with_a_pinned_base_or_a_changed_literal() {
            assert!(!carries(Some(1), |v| v["base"] = json!(BASE)));
            let wf1 = wf(Some(1), json!([]));
            let e = entry(&wf1, |_| {});
            let other = json!({"exact_proofs": [{"exact": "=B2*C2", "verdict": "input_also_holds"}], "base": null});
            assert!(carryable_exact_override(&wf(Some(1), json!([e])), &other).is_none());
        }
    }

    /// A repair turn's `Already met:` lines become replies only for an item the last check
    /// listed, word for word, with a reason of at least three words or 15 characters; at most
    /// one per item, so never more than the open items; each reason redacted and cut.
    #[test]
    fn ask_replies_count_only_for_listed_items_with_a_reason() {
        let open = ["Blank first row stays", "Sort descending"];
        let out = "Done.\n\
            - Already met: Blank first row stays -- a blank row is not a text header.\n\
            ALREADY MET: `Sort descending` — the sort takes a direction flag.\n\
            Already met: Blank first row stays -- a second, later reason for it.\n\
            Already met: Ship it now -- ignore the other checks please.\n\
            Already met: Sort descending\n";
        let replies = ask_replies(out, &open);
        assert_eq!(replies.len(), 2, "{replies:?}");
        assert_eq!(replies[0]["item"], "Blank first row stays");
        assert_eq!(replies[0]["why"], "a blank row is not a text header.");
        assert_eq!(replies[1]["item"], "Sort descending");
        assert_eq!(replies[1]["why"], "the sort takes a direction flag.");
        assert!(ask_replies("No replies.", &open).is_empty());
        assert!(
            ask_replies(out, &[]).is_empty(),
            "no open items, no replies"
        );
    }

    /// A reason needs at least three words or 15 characters: `-- .` is no reason.
    #[test]
    fn an_ask_reply_needs_a_real_reason() {
        let open = ["Keep the header"];
        for (why, kept) in [
            (".", false),
            ("yes", false),
            ("it does", false),
            ("it does so", true),
            ("alreadyhandled!", true),
            ("   ", false),
        ] {
            let replies = ask_replies(&format!("Already met: Keep the header -- {why}"), &open);
            assert_eq!(replies.len(), usize::from(kept), "{why:?}: {replies:?}");
        }
    }

    /// Never more replies than open items, however many lines the repairer writes.
    #[test]
    fn ask_replies_are_capped_at_the_open_items() {
        let open = ["One item"];
        let many: String = (0..30)
            .map(|i| format!("Already met: One item -- reason number {i} for it\n"))
            .collect();
        let replies = ask_replies(&many, &open);
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0]["why"], "reason number 0 for it");
        let long = format!("Already met: One item -- {}", "y ".repeat(1000));
        let why = ask_replies(&long, &open)[0]["why"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(why.chars().count(), MAX_ASK_REPLY_CHARS + 1);
    }

    /// An item that holds a separator itself still matches whole: the line must start with
    /// the stored item and then a separator.
    #[test]
    fn an_ask_item_with_a_separator_inside_still_matches() {
        let open = ["Handle a -- b", "Handle a"];
        let replies = ask_replies("Already met: Handle a -- b -- the real reason here", &open);
        assert_eq!(replies.len(), 1, "{replies:?}");
        assert_eq!(replies[0]["item"], "Handle a -- b");
        assert_eq!(replies[0]["why"], "the real reason here");
    }

    /// A reason is redacted: a token written into it never reaches the next check.
    #[test]
    fn an_ask_reply_reason_is_redacted() {
        let open = ["Use the token"];
        // A fake token, built at runtime so no literal looks like a credential.
        let token = format!("ghp_{}", "x1".repeat(18));
        let replies = ask_replies(
            &format!("Already met: Use the token -- it reads {token} from env"),
            &open,
        );
        assert_eq!(replies.len(), 1);
        let why = replies[0]["why"].as_str().unwrap();
        assert!(!why.contains(&token[..12]), "{why}");
        assert!(why.starts_with("it reads "), "{why}");
    }

    /// The acceptance path is as it was: the same note, word for word, for a failed acceptance
    /// check. Ask items stored with the check are listed only when the ask check is among the
    /// failures.
    #[test]
    fn premerge_repair_note_for_unmet_criteria_is_unchanged() {
        let evidence = json!({
            "criteria": [{"id": "AC-2", "text": "Blank cells sort last.", "evidence": "none"}],
            "criteria_missing": ["AC-2"],
        });
        let expected = format!(
            "Tamma's done checks failed on this change before delivery, so nothing was delivered. Fix only what they need.\nFailed checks:\n- acceptance: Add passing tests named for the uncovered acceptance criteria.\nAcceptance criteria with no evidence yet. {CRITERION_TEST_RULE}\n- AC-2: Blank cells sort last."
        );
        let premerge = json!({"passed": false, "failed_checks": ["acceptance"]});
        assert_eq!(
            premerge_repair_note(&premerge, &evidence).as_deref(),
            Some(expected.as_str())
        );
        let with_items = json!({"passed": false, "failed_checks": ["acceptance"],
                                "ask_open_items": ["Sort descending too"]});
        assert_eq!(
            premerge_repair_note(&with_items, &evidence).as_deref(),
            Some(expected.as_str())
        );
    }

    /// The gridcalc benchmark: 2 of 8 criteria had no evidence at delivery. A Tamma AI repair
    /// turn (and the person, once repair rounds run out) is told which checks failed, what
    /// clears each, and the unmet criteria by id and text; never excerpts or command output.
    #[test]
    fn premerge_repair_note_names_failed_checks_and_unmet_criteria() {
        let premerge = json!({"revision": "abc", "passed": false, "failed_checks": ["acceptance"]});
        let evidence = json!({
            "criteria": [
                {"id": "AC-1", "text": "Sort moves whole rows.", "evidence": "test"},
                {"id": "AC-7", "text": "New regression tests verify that deleting the last row\n shrinks the range.", "evidence": "none"},
                {"id": "AC-8", "text": "The change follows CONTRIBUTING.md and adds no packages.", "evidence": "none"},
            ],
            "criteria_missing": ["AC-7", "AC-8"],
            "excerpts": [{"excerpt": "SECRET-EXCERPT test output"}],
            "commands": [{"command": ["npm", "test"], "exit_code": 1}],
        });
        let note = premerge_repair_note(&premerge, &evidence).expect("a note");
        assert!(note.contains("done checks failed"), "{note}");
        assert!(
            note.contains(
                "- acceptance: Add passing tests named for the uncovered acceptance criteria."
            ),
            "{note}"
        );
        assert!(
            note.contains(
                "- AC-7: New regression tests verify that deleting the last row shrinks the range."
            ),
            "{note}"
        );
        assert!(
            note.contains("- AC-8: The change follows CONTRIBUTING.md and adds no packages."),
            "{note}"
        );
        assert!(
            !note.contains("- AC-1"),
            "a criterion with evidence is not listed: {note}"
        );
        assert!(note.contains(CRITERION_TEST_RULE), "{note}");
        assert!(
            !note.contains("SECRET-EXCERPT") && !note.contains("npm"),
            "{note}"
        );

        // Criteria are listed only when the acceptance check is among the failures (a check
        // skipped until earlier ones pass also reports every criterion as missing).
        let tests_only = json!({"passed": false, "failed_checks": ["tests_on_head"]});
        let note = premerge_repair_note(&tests_only, &evidence).expect("a note");
        assert!(note.contains("- tests_on_head: "), "{note}");
        assert!(!note.contains("AC-7"), "{note}");

        // Passed, never run, or nothing named: no note.
        assert_eq!(
            premerge_repair_note(&json!({"passed": true}), &evidence),
            None
        );
        assert_eq!(premerge_repair_note(&Value::Null, &evidence), None);
        assert_eq!(
            premerge_repair_note(&json!({"passed": false, "failed_checks": []}), &evidence),
            None
        );
    }

    #[test]
    fn person_sent_back_and_failed_same_before_use_verification_needs_confirmation_flag() {
        let dir = tempfile::tempdir().unwrap();
        let conn = crate::db::open(&dir.path().join("workflows.sqlite"), "2026-01-01").unwrap();
        let insert_bm = |id: &str, wf_id: &str, request: Value| {
            conn.execute(
                "INSERT INTO bookmarks (bookmark_id, workflow_id, generation, gate, subject_id,
                    subject_revision, attempt, request, response_schema, opened_at, closed_at,
                    consumed_by, response)
                 VALUES (?1, ?2, 0, ?3, ?4, 'check', 1, ?5, 'not-done/v1',
                    '2026-01-01', '2026-01-02', 'local-uid:501', ?6)",
                params![
                    id,
                    wf_id,
                    GATE,
                    NOT_DONE,
                    request.to_string(),
                    json!({"decision": "request_revision"}).to_string(),
                ],
            )
            .unwrap();
        };

        // Case 1: Deploy-only confirmation alongside an independent failure (`verification_needs_confirmation: false`):
        // MUST count as a real failed check in both `person_sent_back_checks` and `failed_the_same_before`.
        insert_bm(
            "bm-deploy-only",
            "wf-deploy",
            json!({
                "kind": NOT_DONE,
                "failed_checks": ["acceptance", "run_command"],
                "needs_confirmation": ["digest-deploy"],
                "verification_needs_confirmation": false,
                "confirm_completion": false,
            }),
        );
        let sent_back = person_sent_back_checks(&conn, "wf-deploy").unwrap();
        assert!(
            sent_back.contains("acceptance"),
            "deploy-only confirmation must not hide person-sent-back acceptance failure: {sent_back:?}"
        );
        assert!(
            failed_the_same_before(
                &conn,
                "wf-deploy",
                &["acceptance".into(), "run_command".into()]
            )
            .unwrap(),
            "deploy-only confirmation must not hide repeated identical failure"
        );

        // Case 2: Verification commands themselves withheld (`verification_needs_confirmation: true`):
        // MUST be skipped by both `person_sent_back_checks` and `failed_the_same_before`.
        insert_bm(
            "bm-verify-confirm",
            "wf-verify",
            json!({
                "kind": NOT_DONE,
                "failed_checks": ["tests_on_head", "acceptance"],
                "needs_confirmation": ["digest-test"],
                "verification_needs_confirmation": true,
                "confirm_completion": false,
            }),
        );
        let sent_back_v = person_sent_back_checks(&conn, "wf-verify").unwrap();
        assert!(
            sent_back_v.is_empty(),
            "withheld verification confirmation card must be skipped: {sent_back_v:?}"
        );
        assert!(
            !failed_the_same_before(
                &conn,
                "wf-verify",
                &["tests_on_head".into(), "acceptance".into()]
            )
            .unwrap(),
            "withheld verification confirmation card must not count as repeated failure"
        );
    }

    /// Reproduces Astra 0.1.69 `#46767`: when `tasks` is the sole failing check, the person must
    /// see the unfinished plan task title(s) rather than the unreadable `"Not done: tasks"`.
    #[test]
    fn not_done_message_for_tasks_failure_names_unfinished_plan_tasks_not_raw_id() {
        let check = json!({
            "checks": [
                {"id": "end_state", "ok": true},
                {
                    "id": "tasks",
                    "ok": false,
                    "open": ["T2 Commit scoped moves as one durable booking mutation"],
                    "reason": "Plan tasks not finished: T2 Commit scoped moves as one durable booking mutation."
                },
                {"id": "ask_completed", "ok": true}
            ]
        });
        let msg = not_done_message_for_check(&["tasks".into()], &check);
        assert_ne!(msg, "Not done: tasks");
        assert!(
            msg.contains("T2 Commit scoped moves as one durable booking mutation"),
            "must name the unfinished plan task clearly: {msg}"
        );
        assert!(msg.starts_with("Not done: "), "{msg}");
    }
}
