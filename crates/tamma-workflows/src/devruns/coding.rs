//! The coding policy: a field-for-field port of Tamma's `DesktopCodingPolicy` (Tam-ma/tamma
//! #628), so a code task without a seat (`adl.coding`) follows the rules the server applies to
//! `desktop-coding`.
//!
//! ```text
//! design      (developer/plan-implementation) conventions, error handling, logging, observability, data
//! red         (tester/write-tests)            tests that FAIL, for the right reason, counted from the real run
//! green       (developer/implement-feature | implement-fix) make red pass without editing the red tests
//!   red tests changed + reason → red_review (senior_developer/code-review): accept → on | reject → green
//! refactor    (developer/refactor)            everything green, red tests untouched
//! verify      (build/test/lint, then tester/verify-change) run it; logs, traces, data
//! self_review (developer/self-review)         the checklist against the design notes
//! → complete with the tests, the checks and the documents
//!
//! green (or a verify failure sent back to green) fails 3 times → WAIT needs_debug:
//!   retry (with the root cause) → green | abort → escalate. At most 2 debug rounds; a
//!   hand-off for the same failure as the last one escalates instead of debugging it again,
//!   and the debug run's steps and time count against this run's budget.
//! A commit that needs approval or is denied escalates (action_needs_approval / action_denied).
//! An n/a on error_handling, logging, logs or data needs a reason Desktop checks
//! (no_write_or_fail_path against the diff, or repo_rule against the repository); one it
//! cannot check is recorded as failed, so the step runs again with a note that says why.
//! ```
//!
//! This computer runs the root form on protocol v2: a spent green budget pauses with
//! `needs_debug`, and Desktop runs the debug flow and answers.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::missing_tool::{self, MISSING_TOOL};
use super::receipt::{
    is_sha256, CodingReceipt, DocKind, DocSummary, MissingTool, Outcome, ReviewIssue, StepReceipt,
};
use super::review_loop::{self, Assessment, ReviewLoop, Verdict};
use super::DevDecision;
use crate::requirements::policy::PendingWait;
use crate::requirements::{ReqWait, WaitChoice};

pub const WORKFLOW_ID: &str = "desktop-coding";
pub const LOCAL_WORKFLOW_ID: &str = "adl.coding";

pub const DESIGN: &str = "design";
pub const RED: &str = "red";
pub const GREEN: &str = "green";
pub const RED_REVIEW: &str = "red_review";
pub const REFACTOR: &str = "refactor";
pub const VERIFY: &str = "verify";
pub const SELF_REVIEW: &str = "self_review";
/// One-session TDD stage: design, red tests, green implementation, refactor, and
/// docs/config self-review checks in one agent session (local only).
pub const SESSION: &str = "tdd";
/// Every stage of the flow.
pub const STAGE_IDS: [&str; 7] = [
    DESIGN,
    RED,
    GREEN,
    RED_REVIEW,
    REFACTOR,
    VERIFY,
    SELF_REVIEW,
];
const COMPLETE: &str = "complete";
const ESCALATE: &str = "escalate";
const HALT: &str = "halt";

/// Whether moving `from` → `to` goes back in the flow: a later stage sent the work back.
/// The one-session stage stands where green does.
fn sent_back(from: &str, to: &str) -> bool {
    let at = |s: &str| {
        STAGE_IDS
            .iter()
            .position(|x| *x == if s == SESSION { GREEN } else { s })
    };
    matches!((at(from), at(to)), (Some(f), Some(t)) if t < f)
}

pub const MAX_STEPS: u32 = 40;
/// The working time a run spends before it asks the person whether to go on (its own steps and
/// its debug runs; time spent waiting on the person does not count).
pub const MAX_WORK_MS: i64 = 2 * 60 * 60 * 1_000;
pub const DEFAULT_MAX_GREEN_ATTEMPTS: u32 = 3;
/// Self-review rounds before the runaway guard asks for a decision. A last resort: a run that
/// keeps making progress normally finishes well before it (see [`review_loop`]).
pub const DEFAULT_REVIEW_ROUND_CAP: u32 = review_loop::DEFAULT_MAX_ROUNDS;

/// The self-review loop is stuck: a second round in a row made no progress (see
/// [`review_loop::judge`]). The Orchestrator decides when it has the authority, else the person.
pub const REVIEW_STUCK: &str = "stuck";
/// The runaway guard: more self-review rounds than the cap, though they still progressed.
/// Decided the same way as [`REVIEW_STUCK`].
pub const ROUND_CAP_REACHED: &str = "round_cap_reached";
/// Re-design with a direction, then go on (the Orchestrator's choice; the person's card offers
/// a direction only).
pub const CHOICE_REPLAN: &str = "replan";
/// Done: the open findings are an accepted limitation, recorded as a known issue.
pub const CHOICE_KNOWN_ISSUE: &str = "known_issue";
/// Done with a known issue, and its fix runs next.
pub const CHOICE_KNOWN_ISSUE_FIX_NEXT: &str = "known_issue_fix_next";
/// Done, the fix deferred as tech debt.
pub const CHOICE_TECH_DEBT: &str = "tech_debt";
/// Defer as tech debt, and its fix runs next.
pub const CHOICE_TECH_DEBT_FIX_NEXT: &str = "tech_debt_fix_next";
/// Green's attempts passed the tests but edited the frozen red tests without a reason, until
/// its budget ran out. Not a failure debugging can find a root cause for: the Orchestrator
/// decides when it has the authority, else the person, whether the edit stands or the tests
/// are restored and coding tries again.
pub const RED_TESTS_EDITED: &str = "red_tests_edited";
/// Put the red tests back as red wrote them and try again (with a direction).
pub const CHOICE_RESTORE_RED_TESTS: &str = "restore_red_tests";
/// The edited tests stand, with the decider's reason: what an approving red review does.
pub const CHOICE_APPROVE_RED_EDIT: &str = "approve_red_edit";
/// A hand-off debug run sent the work back to coding with a direction, without a root cause.
pub const CHOICE_BACK_TO_CODING: &str = super::debug::CHOICE_BACK_TO_CODING;
/// Who decided a stuck review.
pub const BY_ORCHESTRATOR: &str = "orchestrator";
pub const BY_PERSON: &str = "person";

/// Whether a wait is a stuck or capped self-review's decision.
pub fn is_review_decision(reason: Option<&str>) -> bool {
    matches!(reason, Some(REVIEW_STUCK | ROUND_CAP_REACHED))
}

/// Whether a wait is the decision on red tests edited without a reason.
pub fn is_red_edit_decision(reason: Option<&str>) -> bool {
    reason == Some(RED_TESTS_EDITED)
}

/// How a decision on edited red tests was resolved, for the `RED.EDIT.RESOLVED` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedEditResolution {
    /// `restore_red_tests` or `approve_red_edit`.
    pub decision: String,
    /// `orchestrator` or `person`.
    pub by: String,
    /// The direction (restore) or the reason (approve).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// One judged self-review round, for the card and the `REVIEW.LOOP.ROUND_JUDGED` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundJudged {
    pub round: u32,
    /// `progress`, `try_different`, `stuck` or `round_cap_reached`.
    pub verdict: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repeated: Vec<String>,
    /// `checked` or `skipped` (a round without a test count or a change hash).
    pub tests_count_check: String,
    pub change_check: String,
}

/// How a stuck or capped review was resolved, for the `REVIEW.LOOP.RESOLVED` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopResolution {
    /// The stop it answered: `stuck` or `round_cap_reached`.
    pub on: String,
    /// `direction`, `replan`, `known_issue`, `tech_debt` or `cancel`.
    pub decision: String,
    /// `orchestrator` or `person`.
    pub by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
}

/// An open finding's rating, by id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rated {
    pub id: String,
    #[serde(flatten)]
    pub assessment: Assessment,
}

/// How a stuck or capped review ended the run (a known issue or tech debt).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewDecision {
    /// `known_issue` or `tech_debt`.
    pub deferred_as: String,
    /// `backlog` or `fix_next`.
    pub fix_when: String,
    /// `orchestrator` or `person`.
    pub deferred_by: String,
    /// `p0`–`p3` from the assessment, when the findings were rated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
    /// The stop it answered: `stuck` or `round_cap_reached`.
    pub on: String,
    /// The decider's reason, or for tech debt its suggested fix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The open findings (ids and closed values) and their ratings (with the reviewer's floor).
    pub findings: Vec<ReviewIssue>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assessment: Vec<Rated>,
    /// What the assessment recommended (`revise`, `tech_debt` or `known_issue`) and when.
    pub recommended: String,
    pub recommended_when: String,
}

pub const MAX_DEBUG_ROUNDS: u32 = 2;
pub const DEFAULT_WAIT_SECS: u64 = 3_600;
pub const MAX_CHECKS: usize = 16;
pub const MIN_EVIDENCE_CHARS: usize = 8;
pub const MAX_EVIDENCE_CHARS: usize = 1_000;
pub const MAX_REASON_CHARS: usize = 500;
pub const MAX_NOTES_CHARS: usize = 2_000;

pub const CHOICE_RETRY: &str = "retry";
/// Try again with the person's guidance (at a [`super::debug::REPEATING`] wait).
pub const CHOICE_MORE_INFO: &str = "more_info";
pub const CHOICE_ABORT: &str = "abort";
pub const NEEDS_DEBUG: &str = "needs_debug";
/// The debug run a hand-off started ended without a confirmed root cause (escalated, halted,
/// failed): the coding run escalates with it instead of retrying the same way.
pub const DEBUG_ESCALATED: &str = "debug_escalated";
/// Green failed the same way again after a debug round for that failure.
pub const REPEATING_DEBUG_HANDOFF: &str = "repeating_debug_handoff";
/// The run spent its [`MAX_DEBUG_ROUNDS`].
pub const DEBUG_ROUNDS_SPENT: &str = "debug_rounds_spent";
/// Why an attempt failed when Tamma ran the tests itself and saw them fail: on green's budget
/// one of the two results that count toward a debug hand-off (with [`VERIFY_CHECK_FAILED`]).
/// Every other code there but [`TURN_STOPPED`] is a refusal, with its own count of
/// `max_green_attempts`: spent, the person is asked, never debugging.
pub const TESTS_NOT_PASSING: &str = "tests_not_passing";
/// Why a verify failed when it reported a checklist item other than lint failed: a measured
/// failure, as [`TESTS_NOT_PASSING`] is, recorded as `verify:check_failed` with the failed
/// items named.
pub const VERIFY_CHECK_FAILED: &str = "check_failed";
/// Why a verify failed when lint was the only checklist item it reported failed: a refusal,
/// sent back to the fixing stage, never to debugging.
pub const LINT_FAILED: &str = "lint_failed";
/// A step reported it is blocked: asked at once (never counted), and the result the person's
/// answer to that ask is to.
pub const BLOCKED: &str = "blocked";
/// The wait when green's count of refusals is spent (any mix of them): the person says how to
/// go on, never debugging.
pub const RETRIES_EXHAUSTED: &str = "retries_exhausted";
/// Why an attempt failed when its turn was stopped before it finished.
pub const TURN_STOPPED: &str = "turn_stopped";

pub const STATUSES: &[&str] = &["done", "n/a", "failed"];
pub const FAIL_REASONS: &[&str] = &["assertion", "missing_code", "test_error", "environment"];
/// The label the issue cycle puts on a revision child.
pub const REVISION_LABEL: &str = "tamma:revision";
/// Send-back reason when a code review (`diff_review`) sends work back to fix directly.
pub const SENDBACK_DIFF_REVIEW: &str = "diff_review";
/// Send-back reason when a person requests a revision on a review / implementation card.
pub const SENDBACK_PERSON_REVISION: &str = "person_revision";
/// Send-back reason when the Orchestrator's model judged a done-check fix round (a pre-merge
/// fix round or a "Not done" repair) small enough to fix directly.
pub const SENDBACK_CHECK_FIX: &str = "check_fix";
/// The stages skipped when a send-back coding run fixes directly from `green`.
pub const DIRECT_FIX_SKIPPED_STAGES: &[&str] = &[DESIGN, RED];

/// Normalises and validates a closed direct-fix send-back reason (`"diff_review"`,
/// `"person_revision"` or `"check_fix"`). Any other value returns `None` (fails closed to full test-first).
pub fn valid_sendback_reason(reason: &str) -> Option<&'static str> {
    match reason.trim() {
        SENDBACK_DIFF_REVIEW => Some(SENDBACK_DIFF_REVIEW),
        SENDBACK_PERSON_REVISION => Some(SENDBACK_PERSON_REVISION),
        SENDBACK_CHECK_FIX => Some(SENDBACK_CHECK_FIX),
        _ => None,
    }
}

/// Verify or self-review changed the red tests: they check the work, so nothing after green
/// may change them.
pub const RED_TESTS_CHANGED_LATE_NOTE: &str = "The red tests changed after green, and only green may change them, with a reason a reviewer accepts. Restore them and make the code pass them.";
/// A revision run that adds no tests, in a project where Tamma found no test file to keep
/// unchanged: nothing would show that later steps left the tests alone, so red writes one.
pub const NO_TESTS_TO_KEEP_NOTE: &str = "Tamma found no test file in the project to keep unchanged, so nothing would show that the later steps left the tests alone. Add a test that covers this change and fails until it is made.";
/// Green's note when Tamma has no hash of the red test files to compare (it hashes them after
/// every step from red on; the agent never computes one).
pub const RED_HASH_MISSING_NOTE: &str = "Tamma could not hash the red test files after this step, so it cannot tell whether they were edited. Keep the red tests in their files and run the tests again.";

/// The checklist items deterministic `VERIFY` checks in one-session mode (no agent turn).
pub const SINGLE_SESSION_VERIFY_CHECKS: &[&str] = &["build", "tests", "lint"];
/// The checklist items a one-session direct-fix send-back (`SESSION` with `direct_fix_reason`)
/// must cover (skipping `design` and `red` items, matching PR C's direct-fix send-back policy).
pub const DIRECT_FIX_SESSION_CHECKS: &[&str] = &[
    "red_tests_pass",
    "design_followed",
    "behaviour_kept",
    "docs",
    "config",
];

/// The checklist items each stage's receipt must cover in `single_session` mode or standard mode.
pub fn required_checks_for(stage: &str, single_session: bool) -> &'static [&'static str] {
    required_checks_for_mode(stage, single_session, false)
}

/// The checklist items each stage's receipt must cover for a given `(single_session, direct_fix)`
/// mode.
pub fn required_checks_for_mode(
    stage: &str,
    single_session: bool,
    direct_fix: bool,
) -> &'static [&'static str] {
    if single_session && direct_fix && stage == SESSION {
        DIRECT_FIX_SESSION_CHECKS
    } else if single_session && stage == VERIFY {
        SINGLE_SESSION_VERIFY_CHECKS
    } else {
        required_checks(stage)
    }
}

/// The checklist items each stage's receipt must cover, with evidence.
pub fn required_checks(stage: &str) -> &'static [&'static str] {
    match stage {
        SESSION => &[
            "conventions",
            "error_handling",
            "logging",
            "observability",
            "data",
            "acceptance",
            "edge_cases",
            "invalid_input",
            "failure_paths",
            "logs_traces",
            "red_tests_pass",
            "design_followed",
            "behaviour_kept",
            "docs",
            "config",
        ],
        DESIGN => &[
            "conventions",
            "error_handling",
            "logging",
            "observability",
            "data",
        ],
        RED => &[
            "acceptance",
            "edge_cases",
            "invalid_input",
            "failure_paths",
            "logs_traces",
        ],
        GREEN => &["red_tests_pass", "design_followed"],
        REFACTOR => &["behaviour_kept"],
        VERIFY => &["build", "tests", "lint", "run", "logs", "traces", "data"],
        SELF_REVIEW => &[
            "error_handling",
            "logging",
            "traces",
            "data",
            "tests",
            "docs",
            "config",
        ],
        _ => &[],
    }
}

/// Items that must be `done`; every other item may be `n/a` with the reason as evidence.
pub fn must_be_done(stage: &str, id: &str) -> bool {
    matches!(
        (stage, id),
        (SESSION, "acceptance" | "red_tests_pass" | "behaviour_kept")
            | (RED, "acceptance")
            | (GREEN, "red_tests_pass")
            | (REFACTOR, "behaviour_kept")
            | (VERIFY, "tests")
    )
}

/// Why a red test must fail, said whenever red is sent back for tests that already pass.
pub const RED_MUST_FAIL_RULE: &str = "A red test must fail before the change is made: a test that already passes checks behaviour the code already has, so it cannot show the change is needed, and green could leave the task undone with every test passing. Rewrite each one so it checks what this task changes and fails until that change is made.";

/// The note that sends red back when `passing` of its `written` new tests already pass,
/// naming each one Tamma could tell from the run.
fn already_passing_note(passing: u32, written: u32, names: Option<&[String]>) -> String {
    let verb = if passing == 1 { "passes" } else { "pass" };
    match names.filter(|n| !n.is_empty()) {
        Some(names) => {
            let list: Vec<String> = names.iter().map(|n| format!("`{n}`")).collect();
            format!(
                "{passing} of the {written} new tests already {verb} before any code change: {}. {RED_MUST_FAIL_RULE}",
                list.join(", ")
            )
        }
        None => format!(
            "{passing} of the {written} new tests already {verb} before any code change; Tamma could not tell which from the run. {RED_MUST_FAIL_RULE}"
        ),
    }
}

/// Items whose `n/a` needs a reason Tamma checks ([`NaReason`]): error handling, logging and
/// data safety. A free-text reason ("lint forbids console") is not enough.
/// How the note on an `n/a` Tamma did not accept begins ([`super::trusted::na_refusal`]). The
/// item is recorded as failed so the step is sent back, and named in the receipt's
/// `na_refused`: Tamma's refusal of the claim, not a check that ran and failed.
pub fn na_not_accepted(id: &str) -> String {
    format!("`{id}` n/a was not accepted:")
}

pub fn na_needs_check(id: &str) -> bool {
    matches!(id, "error_handling" | "logging" | "logs" | "data")
}

/// The reply status for a check the step could not run on this computer. It never reaches the
/// cell: [`may_be_unavailable`] says whether it is sent as `n/a` (skipped) or `failed`.
pub const UNAVAILABLE: &str = "unavailable";

/// The checks a step may skip because this computer lacks what they need: verify's `run` (a
/// browser, a device or an outside service to run the change against) and `traces` (a tracing
/// backend to see them in). Every other check stays failed when it could not run: verify's
/// `data` and `logs` keep Tamma's own n/a check, its tests and lint are run by Tamma, and
/// nothing outside verify depends on this computer.
pub const UNAVAILABLE_IDS: &[&str] = &["run", "traces"];

/// Whether a check that could not run here may be skipped ([`UNAVAILABLE_IDS`] at verify).
pub fn may_be_unavailable(stage: &str, id: &str) -> bool {
    stage == VERIFY && UNAVAILABLE_IDS.contains(&id)
}

/// The reply's name for each [`NaReason`] kind.
pub const NA_NO_WRITE_OR_FAIL_PATH: &str = "no_write_or_fail_path";
pub const NA_REPO_RULE: &str = "repo_rule";

/// Why an item is `n/a`, in a form Tamma checks against the change and the repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NaReason {
    /// The change touches no code path that writes or fails (checked against the run's diff).
    NoWriteOrFailPath,
    /// A repository rule rules the item out: `quote` is the rule's text in `file`.
    RepoRule { file: String, quote: String },
}

/// An `n/a` on an item [`na_needs_check`] names, with the reason the reply gave (`None`: no
/// reason Tamma can check).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NaClaim {
    pub id: String,
    pub reason: Option<NaReason>,
}

/// What each checklist item asks for (shown in the step brief).
pub fn check_text(stage: &str, id: &str) -> &'static str {
    match (stage, id) {
        (DESIGN | SESSION, "conventions") => "read the code around the change and the project's conventions; name the patterns this change follows",
        (DESIGN | SESSION, "error_handling") => "error handling, in the new code and in the existing code the change edits or relies on (each function it changes or directly calls, and the paths its acceptance criteria run through, such as saving and reloading): which failures are expected, what is retried, what fails closed, what the user sees; name each swallowed error on those paths (a catch that drops the error or returns a default without telling anyone) and put its fix in these design notes for green to make, or say why not",
        (DESIGN | SESSION, "logging") => "logging: what is logged at which level, with structured fields, no secrets or personal data, through the project's existing logger; where the project has no logger, where each failure on the existing paths the change edits or relies on is reported instead (stderr, a message on the page). \"The project has no logger\" alone is no reason to report nothing",
        (DESIGN | SESSION, "observability") => "observability: the traces, spans or metrics the new path adds (or why none)",
        (DESIGN | SESSION, "data") => "data: inputs, edge cases, invalid data, migrations or data-shape changes, backward compatibility. Ensure committed state changes only after the write succeeds, including in memory and caches. Preserve existing behaviour for unsaved work (edits the person made that are not yet written, held in memory or on screen) unless asked to change it",
        (RED | SESSION, "acceptance") => "a test for each acceptance criterion of the task, named with the criterion's id (AC-1 → `ac1_…`, as the plan's acceptanceTests lists it); Tamma counts a criterion as tested only by a test that carries its id",
        (RED | SESSION, "edge_cases") => "tests for the edge cases named in the design notes, and for items changed by the same operation conflicting with each other: when one operation changes several items at once, a test where the changed items clash with one another, not only with items it leaves alone (a series move whose moved bookings overlap each other)",
        (RED | SESSION, "invalid_input") => "tests for invalid input",
        (RED | SESSION, "failure_paths") => "tests that the error handling works: each expected failure gives the designed result",
        // In one session the same turn writes the code and its log lines.
        (SESSION, "logs_traces") => "tests for the log lines and traces your change emits, also when the project tests none yet (`n/a` only when it emits none)",
        (RED, "logs_traces") => "tests for the logs and traces emitted, where the project tests them (or why not)",
        (GREEN | SESSION, "red_tests_pass") => "the red tests pass, with the run that shows it",
        (GREEN | SESSION, "design_followed") => "the change follows the design notes: error handling, logging, observability, data",
        (REFACTOR | SESSION, "behaviour_kept") => "behaviour unchanged: the full test run is green after the refactor",
        (VERIFY, "build") => "the project's build passes",
        (VERIFY, "tests") => "the full test suite passes",
        (VERIFY, "lint") => "the project's linter passes",
        (VERIFY, "run") => "the change was run and its real output checked, not only the tests",
        (VERIFY, "logs") => "the logs it produces were read: no noise, no secrets, errors logged once with context",
        (VERIFY, "traces") => "the traces or metrics it adds show up",
        (VERIFY, "data") => "read back the data written and apply and revert any migration. Force a write to fail and check that committed state and its cached copies stay unchanged and unsaved work behaves as requested",
        (SELF_REVIEW, "error_handling") => "error handling matches the design notes, in the new code and in the existing code the change edits or relies on; no swallowed errors on those paths",
        (SELF_REVIEW, "logging") => "logging matches the design notes: each failure on the existing paths the change edits or relies on is reported where a person or an operator sees it; no secrets or personal data",
        (SELF_REVIEW, "traces") => "traces and metrics match the design notes",
        (SELF_REVIEW, "data") => "data handling, migrations and compatibility match the design notes. Check that committed state changes only after the write succeeds, including in memory and caches, and unsaved work behaves as requested",
        (SELF_REVIEW, "tests") => "tests cover the acceptance criteria, edge cases, invalid input and failure paths",
        (SELF_REVIEW | SESSION, "docs") => "docs and comments are updated where behaviour or usage changed",
        (SELF_REVIEW | SESSION, "config") => "config and environment changes are documented and have safe defaults",
        _ => "",
    }
}

/// The prompt-store cell `(role, action)` of a stage.
pub fn stage_prompt(stage: &str, is_bug: bool) -> Option<(&'static str, &'static str)> {
    stage_prompt_for(stage, is_bug, false)
}

/// The prompt-store cell `(role, action)` of a stage, accounting for direct-fix send-back mode
/// where `SESSION` skips `design` + `red` and uses `implement-fix` instead of `implement-tdd`.
pub fn stage_prompt_for(
    stage: &str,
    is_bug: bool,
    direct_fix: bool,
) -> Option<(&'static str, &'static str)> {
    Some(match stage {
        SESSION if direct_fix => ("developer", "implement-fix"),
        SESSION => ("developer", "implement-tdd"),
        DESIGN => ("developer", "plan-implementation"),
        RED => ("tester", "write-tests"),
        GREEN if is_bug => ("developer", "implement-fix"),
        GREEN => ("developer", "implement-feature"),
        RED_REVIEW => ("senior_developer", "code-review"),
        REFACTOR => ("developer", "refactor"),
        VERIFY => ("tester", "verify-change"),
        SELF_REVIEW => ("developer", "self-review"),
        _ => return None,
    })
}

const NON_CODE_KINDS: &[&str] = &[
    "docs",
    "chore",
    "design",
    "investigation",
    "question",
    "test",
];
const BUG_KINDS: &[&str] = &["ui-bug", "backend-bug", "security-bug"];
const KINDS: &[&str] = &[
    "feature",
    "ui-bug",
    "backend-bug",
    "security-bug",
    "docs",
    "chore",
    "design",
    "investigation",
    "question",
    "test",
];

/// The task kind from its labels: a `tamma:<kind>` label wins over a bare kind label.
pub fn kind_of(labels: &[String]) -> Option<&'static str> {
    let norm = |l: &str| l.trim().to_ascii_lowercase();
    let prefixed = labels
        .iter()
        .filter_map(|l| norm(l).strip_prefix("tamma:").map(str::to_owned));
    let bare = labels
        .iter()
        .map(|l| norm(l))
        .filter(|l| !l.starts_with("tamma:"));
    prefixed
        .chain(bare)
        .find_map(|k| KINDS.iter().find(|x| **x == k).copied())
}

/// A code task (the issue cycle delegates it to `desktop-coding`); no kind label is code.
pub fn is_code_task(labels: &[String]) -> bool {
    kind_of(labels).is_none_or(|k| !NON_CODE_KINDS.contains(&k))
}

/// A bug task: green fixes instead of building.
pub fn is_bug_task(labels: &[String]) -> bool {
    kind_of(labels).is_some_and(|k| BUG_KINDS.contains(&k))
        || labels.iter().any(|l| l.trim().eq_ignore_ascii_case("bug"))
}

/// One checklist item a stage reported, kept without its evidence text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckState {
    pub stage_id: String,
    pub id: String,
    pub status: String,
}

/// Why the step about to run is a run again, as `DEVRUN.RUN.STEPPED` records it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rerun {
    /// A closed code: the step's own failure code (`evidence_missing`, `receipt_unreadable`,
    /// `tests_already_pass`, `tests_not_passing`, `red_change_rejected`, `step_failed`,
    /// `turn_stopped`, ...), or `root_cause_given` / `person_guidance` when a person's answer
    /// sends the step back.
    pub reason: String,
    /// The step whose result sent the run back, when it is not the step that runs (a failed
    /// verify runs green again).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub of: Option<String>,
    /// How many attempts of this step's budget have failed so far.
    pub attempt: u32,
}

/// Adds `sha` to a list of remembered edits once.
fn remember(list: &mut Vec<String>, sha: &str) {
    if !list.iter().any(|s| s == sha) {
        list.push(sha.to_owned());
    }
}

/// One run's policy state (persisted as JSON; the local engine's run token).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub stage: String,
    /// Set when the next step runs again, and why (see [`Rerun`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rerun: Option<Rerun>,
    #[serde(default)]
    pub is_bug: bool,
    #[serde(default)]
    pub is_revision_run: bool,
    /// One-session coding run: starts at `SESSION` (`"tdd"`), deterministic `VERIFY` ends the
    /// run without `SELF_REVIEW`. Local only.
    #[serde(default)]
    pub single_session: bool,
    /// How many times `SESSION` (`"tdd"`) has retried a refused red measurement before falling
    /// back to staged `RED`.
    #[serde(default)]
    pub session_red_retries: u8,
    /// A direct fix was sent back once for new tests that pass on the reviewed revision.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub regression_sent_back: bool,
    /// When set, this coding run skipped `design` and `red` to fix reviewer or person
    /// send-back findings directly from `green` (or `SESSION` when `single_session` is set).
    /// Closed code: `"diff_review"` or `"person_revision"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_fix_reason: Option<String>,
    /// Stages skipped at the start of this run (e.g. `["design", "red"]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_stages: Vec<String>,
    pub steps: u32,
    #[serde(default)]
    pub attempts: BTreeMap<String, u32>,
    /// Why each spent attempt of a budget failed, as closed codes (the escalation names them).
    #[serde(default)]
    pub failures: BTreeMap<String, Vec<String>>,
    pub max_green_attempts: u32,
    #[serde(default)]
    pub last_notes: Option<String>,
    #[serde(default)]
    pub is_revision: bool,
    #[serde(default)]
    pub red_tests_sha256: Option<String>,
    #[serde(default)]
    pub tests_written: u32,
    #[serde(default)]
    pub red_tests_failed: u32,
    #[serde(default)]
    pub red_rewrites: u32,
    #[serde(default)]
    pub proposed_red_tests_sha256: Option<String>,
    #[serde(default)]
    pub proposed_red_change_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub approved_red_changes: Vec<super::store::ApprovedRedChange>,
    #[serde(default)]
    pub red_tests_changed: bool,
    #[serde(default)]
    pub refactor_done: bool,
    #[serde(default)]
    pub debug_rounds: u32,
    /// The failure the last debug hand-off was for (a closed code, its stage prefix dropped):
    /// the next hand-off for the same failure escalates instead of debugging it again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_debug_failure: Option<String>,
    /// The steps the run's debug hand-offs took: they count against [`MAX_STEPS`].
    #[serde(default)]
    pub debug_steps: u32,
    /// Working time so far, in ms: each step's turn and Tamma's checks after it, as the driver
    /// timed them, and each debug run's (time waiting on the person, paused for account limits
    /// or across a restart is left out). Counted against [`MAX_WORK_MS`].
    #[serde(default)]
    pub work_ms: i64,
    /// `work_ms` when the person last chose to go on past the limits.
    #[serde(default)]
    pub work_base_ms: i64,
    #[serde(default)]
    pub checks: Vec<CheckState>,
    #[serde(default)]
    pub documents: Vec<DocSummary>,
    #[serde(default)]
    pub pending: Option<PendingWait>,
    #[serde(default)]
    pub wait_seq: u32,
    pub wait_secs: u64,
    #[serde(default)]
    pub last_stage: Option<String>,
    /// The later stage that sent the work back to the current one (a review that asked for
    /// changes, a failed verification): the step reads its newest saved result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_back_by: Option<String>,
    #[serde(default)]
    pub reason_code: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    /// The checklist items the latest receipt with gaps had no evidence for (closed ids).
    #[serde(default)]
    pub last_gaps: Vec<String>,
    /// The steps spent ([`State::spent`]) when the person last chose to go on past
    /// [`MAX_STEPS`].
    #[serde(default)]
    pub steps_base: u32,
    /// The result the person last answered at a [`super::debug::REPEATING`] wait: got again
    /// right after the answer, the stage is not tried again unchanged (the #479 cap survives
    /// the answer).
    #[serde(default)]
    pub answered_result: Option<String>,
    /// What the person answered about programs a step needed and could not install (in this
    /// run and the runs of its chain): asked once, and the checks they chose to skip.
    #[serde(default)]
    pub tools: missing_tool::Answered,
    /// Every finding the self-review rounds have raised so far (ids and closed values). Later
    /// rounds re-check these and the code the latest fix touched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_review_baseline: Option<Vec<ReviewIssue>>,
    /// Self-review findings that did not block: passed on as notes, not fixed now.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub review_notes: Vec<ReviewIssue>,
    /// The runaway guard ([`DEFAULT_REVIEW_ROUND_CAP`], kept to 1–50).
    #[serde(default = "default_review_round_cap")]
    pub max_review_rounds: u32,
    /// The self-review loop's memory: rounds, strikes, ids, counts and hashes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_loop: Option<ReviewLoop>,
    /// Every judged self-review round, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub review_tried: Vec<RoundJudged>,
    /// The open blocking findings of the last rejecting review.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub review_open: Vec<ReviewIssue>,
    /// The direction a stuck review goes on with: every later fix and review is told it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_direction: Option<String>,
    /// Who gave `review_direction` (`person` or `orchestrator`). Only a person's direction may
    /// drop a critical or security finding as out of scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_direction_by: Option<String>,
    /// Directions the Orchestrator has given this run (it may give one; then done or a person).
    #[serde(default)]
    pub review_orc_directions: u32,
    /// Who is answering the review or red-edit decision being applied (set by the driver with
    /// the answer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_answer_by: Option<String>,
    /// The last attempt edited the red tests without a reason while they passed: the hash of
    /// the guarded test files as it left them, what a [`RED_TESTS_EDITED`] decision approves.
    /// Cleared by any other result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unreasoned_red_tests_sha256: Option<String>,
    /// What the reply that left that edit standing did not deliver (it was blocked, failed,
    /// asked for a revision or lacked evidence), in Tamma's words. Approving the edit accepts
    /// the change to the tests only: the fixing stage then runs again for this, held to the
    /// approved tests. Set by each advance, `None` for a reply refused only for the edit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub red_edit_missing: Option<String>,
    /// Green's attempts whose tests Tamma ran itself and saw fail (at green, the session or
    /// verify), as stage-prefixed [`TESTS_NOT_PASSING`] codes (and verify's
    /// [`VERIFY_CHECK_FAILED`]): only these count toward a debug hand-off and reach it, never a
    /// refusal. An answer to a wait or a debug round starts it again; a decision on a red edit
    /// leaves it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub measured_failures: Vec<String>,
    /// Green's attempts refused for anything but a measured failure (a turn stopped before it
    /// finished aside), as stage-prefixed codes: their own count of `max_green_attempts`, spent
    /// it asks the person. Started again where [`Self::measured_failures`] is, and by a decision
    /// on a red edit.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refusals: Vec<String>,
    /// The checklist items each of [`Self::measured_failures`] reported failed, at the same
    /// index (empty for a failing test run; a [`VERIFY_CHECK_FAILED`]'s names its items).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_check_items: Vec<Vec<String>>,
    /// The person is asked about a blocked step (the [`super::debug::REPEATING`] wait): their
    /// answer is to that, not to a wave of results.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub blocked_asked: bool,
    /// The measured failure the receipt being judged is ([`TESTS_NOT_PASSING`] or
    /// [`VERIFY_CHECK_FAILED`]), if it is one: set and spent within one `advance`.
    #[serde(skip)]
    measured_failure: Option<&'static str>,
    /// The checklist items the verify receipt being judged reported failed (lint aside): set
    /// and spent within one `advance`.
    #[serde(skip)]
    failed_items: Vec<String>,
    /// The hashes of the unreasoned edits restored so far, in order. An edit made again is no
    /// progress: the Orchestrator may restore only an edit not among them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub red_edit_restored: Vec<String>,
    /// The hashes of edits the review of a test change rejected. The Orchestrator may not
    /// approve one of them again; the person may.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub red_edit_rejected: Vec<String>,
    /// Every resolved [`RED_TESTS_EDITED`] decision, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub red_edit_resolutions: Vec<RedEditResolution>,
    /// Every resolved stuck or capped review, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub review_resolutions: Vec<LoopResolution>,
    /// How a stuck or capped review ended the run (a known issue or tech debt).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_decision: Option<ReviewDecision>,
    /// The clock of the receipt or answer being applied (stamps a wait's expiry).
    #[serde(skip)]
    now_ms: i64,
}

/// What blocks a self-review, and how it reports its findings: the cell's `SelfReviewRules`
/// (Tamma PR #743) word for word, but for its last sentence ([`CELL_RULES_MEASURES`]): on this
/// computer Tamma runs the tests and hashes the change itself, so the agent is not asked for them.
pub const SELF_REVIEW_RULES: &str = "Report every finding in review_issues as {\"id\", \"severity\", \"category\"}: id is short and stable (letters, digits, _ or -); a new finding gets an id not used before in this run, and an earlier finding keeps its id when you see it again; severity is blocking | major | minor | nit; category is acceptance (an acceptance criterion is not met) | plan (the design notes are not followed) | regression (existing behaviour broke) | security | edge_case | test | maintainability | style | documentation | performance | other. Only these block: a security finding, or a major or blocking finding in acceptance, plan or regression. Report review_approved: false only when one of those is open, with the findings in notes; otherwise report review_approved: true and still list the other findings: they are passed on as notes, not fixed now. Do not look for edge cases the task, its acceptance criteria and the design notes did not ask for. A failing test always blocks: report tests_passed: false. Report everything at once: when you find a problem, look for every other place with the same pattern (the sibling function, the other branch, the other direction) and report each instance now, not in a later round.";
/// The sentence the cell's rules end with, which this computer leaves out (it measures both).
pub const CELL_RULES_MEASURES: &str = "Report coding.tests_total (tests passing in the full run) and coding.change_sha256 (sha256 of `git diff base...HEAD`).";
/// Local only: the reviewer rates each finding, since a local Orchestrator answers with a choice
/// and a reason, not a rating. Named as the cell's assessment (Tamma PR #743).
pub const SELF_REVIEW_RISK: &str = "For each finding in review_issues also give assessment: {\"impact\": data_loss | wrong_results | broken_feature | degraded | cosmetic | internal, \"probability\": common | specific_inputs | rare | theoretical, \"severity\": critical | major | minor | trivial, \"workaround\", \"detectable\", \"reversible\", \"by_design\" (true or false), and a short impact_reason, probability_reason and severity_reason}. A finding you do not rate is treated as critical if the review gets stuck.";
/// The fix brief's whole-class instruction (the cell's `FixWholeClassNote`).
const FIX_WHOLE_CLASS_NOTE: &str = " Fix each finding everywhere the same pattern occurs (for example the same bug in a sibling function), not only the line named, and add a test for each place you fix.";
/// The fix brief after failing tests at self-review (the cell's `SelfReviewTestsFailedNote`).
const SELF_REVIEW_TESTS_FAILED_NOTE: &str =
    "Self-review found failing tests. Make the full suite pass without editing the red tests.";

fn default_review_round_cap() -> u32 {
    DEFAULT_REVIEW_ROUND_CAP
}

/// How an `n/a` on error handling, logging or data is given (shown in the step brief).
pub const NA_RULE: &str = "An n/a on error_handling, logging, logs or data needs a reason Tamma can check, in the item's `na`: {\"kind\": \"no_write_or_fail_path\"} when the change touches no code that writes or fails (Tamma reads the run's change from git), or {\"kind\": \"repo_rule\", \"file\": \"a document, config file or linter config the repository tracks at the run's base, unchanged by this run\", \"quote\": \"the rule's own words in that file\"}. The quote must forbid something (never, must not, do not, forbid, or a linter's no-… rule) and name what it is about (console, log or print for logging; throw, catch, error or exception for error handling; write, store, persist, save or database for data). Code that already logs disproves a logging rule; for error handling and data, a touched line that writes or fails means the item applies. At design there is no change yet: mark the item done with the plan, or cite a repo_rule. An n/a Tamma cannot check is sent back.";
pub const DEBUG_NOTE: &str = "Debugging found the root cause of the failing runs (the root cause is given below). Fix that cause; do not edit the red tests.";
/// The attempts of a stage's wave outside green's budget (green's measured failures and
/// refusals count to `max_green_attempts`).
const STAGE_ATTEMPTS: u32 = 3;
const LINT_FAILED_NOTE: &str = "Verification found lint failing (the only check that failed). Fix the lint findings without editing the red tests.";
const VERIFY_FAILED_NOTE: &str = "Verification failed (build, full suite, lint, or the run checks). Fix the cause without editing the red tests.";
const DESIGN_NOTES_MISSING_NOTE: &str = "The reply had no design notes. Give the notes in full in `document`; later steps get only what is there.";
/// Why the Orchestrator's answer to a red-edit card is no choice it has.
pub const RED_EDIT_CHOICES: &str = "That is not one of the choices: this card decides an edit of the failing tests written first. Answer restore_red_tests with your direction, approve_red_edit with the reason the change is right, or give it to the person with workflow.ask_person.";
/// The same for the person's answer.
pub const RED_EDIT_CHOICES_PERSON: &str = "That is not one of the choices: this card decides an edit of the failing tests written first. Restore the tests and try again, approve the change with its reason, or stop the run.";
pub const RED_TESTS_EDITED_NOTE: &str = "The red tests were edited without a stated reason. Restore them and make them pass by changing the code.";
/// How the note starts when Tamma put the red tests back before a step itself.
pub const RED_TESTS_RESTORED: &str = "Tamma restored the frozen red test file(s)";
/// Refactor changed the red tests.
pub const REFACTOR_CHANGED_RED_NOTE: &str =
    "The refactor changed the red tests. Restore them; refactor the code only.";
/// Why an attempt failed when Tamma could not run the tests (so it cannot say they failed).
pub const TESTS_NOT_RUN: &str = "tests_not_run";
const TESTS_NOT_RUN_NOTE: &str = "Tamma could not run the project's tests, so it cannot tell whether they pass. Nothing here says the tests failed; check that the test command can run.";
pub const RED_CHANGE_REJECTED_NOTE: &str = "The reviewer did not accept the change to the red tests. Restore them and make them pass by changing the code.";

/// What a measured failure is, as a debug hand-off states it.
const MEASURED_RULE: &str =
    "Tamma ran the project's test command itself and it did not pass; its output is below.";
/// What a verification's failed check is, as a debug hand-off states it.
const CHECK_FAILED_RULE: &str =
    "The verification reported a checklist item other than lint failed, with its evidence.";

/// The verdict on red's result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedVerdict {
    /// No counts: the run could not be read.
    NoRunEvidence,
    /// A reason other than a failing assertion or missing code: Tamma's run refused the
    /// tests (its failing count is then 0, which says nothing about whether they pass).
    WrongReason,
    /// Counted tests, judged by [`counted_verdict`].
    Counted(CountedVerdict),
}

/// The verdict on red's counted tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CountedVerdict {
    Accepted {
        written: u32,
        failed: u32,
    },
    /// The run shows no new tests (red may have changed no file, so there is nothing to hash).
    NoNewTests,
    AlreadyPassing {
        written: u32,
        failed: u32,
    },
    /// The counts cannot be checked: no changed test file Tamma hashed, no test report, or more
    /// failing new tests than new tests.
    Unchecked,
}

/// Red counts only when the tests ran and every new test failed for the right reason. The one
/// ordering both the agent's next attempt ([`judge_red`]) and the card
/// ([`super::trusted::red_refusal`]) are judged by: a run that cannot be read, then a reason
/// other than a failing assertion or missing code, then the counts ([`counted_verdict`]).
pub fn red_verdict(
    written: Option<u32>,
    failed: Option<u32>,
    reason: Option<&str>,
    hashed: bool,
    reported: bool,
) -> RedVerdict {
    let (Some(written), Some(failed)) = (written, failed) else {
        return RedVerdict::NoRunEvidence;
    };
    if !matches!(reason, Some("assertion" | "missing_code")) {
        return RedVerdict::WrongReason;
    }
    RedVerdict::Counted(counted_verdict(written, failed, hashed, reported))
}

/// Counted tests: no new tests, then the evidence, then whether every new test fails.
pub fn counted_verdict(written: u32, failed: u32, hashed: bool, reported: bool) -> CountedVerdict {
    if written == 0 {
        return CountedVerdict::NoNewTests;
    }
    if failed > written || !hashed || !reported {
        return CountedVerdict::Unchecked;
    }
    if failed < written {
        return CountedVerdict::AlreadyPassing { written, failed };
    }
    CountedVerdict::Accepted { written, failed }
}

/// The note a red attempt judged `verdict` is sent back with (`None` when it is accepted):
/// the state machine sends it, and the run keeps it with each refused red step.
pub(crate) fn red_revise_note(verdict: &RedVerdict, c: &CodingReceipt) -> Option<String> {
    Some(match verdict {
        RedVerdict::Counted(CountedVerdict::Accepted { .. }) => return None,
        RedVerdict::Counted(CountedVerdict::AlreadyPassing { written, failed }) => {
            already_passing_note(written - failed, *written, c.already_passing.as_deref())
        }
        RedVerdict::WrongReason => format!("Tamma's test run did not accept the new tests as failing for the missing behaviour ({}). Fix what Tamma's note on the run names, so each new test fails on an assertion or on code that does not exist yet.", c.fail_reason.as_deref().unwrap_or("none reported")),
        RedVerdict::Counted(CountedVerdict::NoNewTests) => "Tamma's test run shows no new tests: as many tests ran as before red. Add the failing tests for this task to the project's test files.".into(),
        RedVerdict::NoRunEvidence => "The receipt does not show a real test run. Run the tests and report fail_reason and the run output as a test_report document.".into(),
        RedVerdict::Counted(CountedVerdict::Unchecked) => "Tamma found no changed test file or no test report to check the new tests against, or more new tests failed than were added. Write the new failing tests in the project's test files and run them.".into(),
    })
}

/// Whether a revision run moves on from red with `refusal`, which a first run is sent back
/// for: no new tests (with a hash of the test files to keep), or new tests that already pass.
/// The driver reads it so the card, the event and the run's refusals say what the policy did.
pub fn revision_accepts(refusal: &super::trusted::RedRefusal, hashed: bool) -> bool {
    use super::trusted::RedRefusal;
    match refusal {
        RedRefusal::NoNewTests => hashed,
        RedRefusal::TestsAlreadyPass { .. } => true,
        _ => false,
    }
}

/// [`red_verdict`] on a red receipt.
pub fn judge_red(receipt: &StepReceipt) -> RedVerdict {
    let c = receipt.coding.clone().unwrap_or_default();
    red_verdict(
        c.tests_written,
        c.tests_failed,
        c.fail_reason.as_deref(),
        c.red_tests_sha256.is_some(),
        receipt
            .documents
            .iter()
            .any(|d| d.kind == DocKind::TestReport && d.byte_len > 0),
    )
}

/// The checklist items of `stage` the receipt does not show as done with evidence.
pub fn evidence_gaps(stage: &str, coding: Option<&CodingReceipt>) -> Vec<String> {
    evidence_gaps_for(stage, false, coding)
}

/// [`evidence_gaps`] with `single_session` mode (where `VERIFY` requires only build, tests, lint).
pub fn evidence_gaps_for(
    stage: &str,
    single_session: bool,
    coding: Option<&CodingReceipt>,
) -> Vec<String> {
    evidence_gaps_for_mode(stage, single_session, false, coding, true)
}

/// With `failed_is_gap` false, a `failed` item with evidence is not a gap (a self-review whose
/// finding list says what failed).
fn evidence_gaps_for_mode(
    stage: &str,
    single_session: bool,
    direct_fix: bool,
    coding: Option<&CodingReceipt>,
    failed_is_gap: bool,
) -> Vec<String> {
    let reported = coding.and_then(|c| c.checks.clone()).unwrap_or_default();
    required_checks_for_mode(stage, single_session, direct_fix)
        .iter()
        .filter(|id| match reported.iter().rev().find(|c| c.id == **id) {
            None => true,
            Some(c) => {
                c.evidence.trim().chars().count() < MIN_EVIDENCE_CHARS
                    || (c.status == "failed" && failed_is_gap)
                    || (c.status == "n/a" && must_be_done(stage, id))
            }
        })
        .map(|id| (*id).to_owned())
        .collect()
}

/// Whether a receipt is inside the cell's limits (the server answers `400` otherwise).
pub fn receipt_valid(receipt: &StepReceipt) -> bool {
    if receipt.documents.iter().any(|d| !is_sha256(&d.sha256)) {
        return false;
    }
    let Some(c) = &receipt.coding else {
        return true;
    };
    let id_ok = |id: &str| {
        let mut chars = id.chars();
        id.len() <= 32
            && chars.next().is_some_and(|f| f.is_ascii_lowercase())
            && chars.all(|x| x.is_ascii_lowercase() || x == '_')
    };
    c.checks.iter().flatten().count() <= MAX_CHECKS
        && c.checks.iter().flatten().all(|x| {
            id_ok(&x.id)
                && STATUSES.contains(&x.status.as_str())
                && x.evidence.chars().count() <= MAX_EVIDENCE_CHARS
        })
        && c.fail_reason
            .as_deref()
            .is_none_or(|r| FAIL_REASONS.contains(&r))
        && c.red_tests_sha256.as_deref().is_none_or(is_sha256)
        && c.head_red_tests_sha256.as_deref().is_none_or(is_sha256)
        && c.red_change_reason
            .as_deref()
            .is_none_or(|r| r.chars().count() <= MAX_REASON_CHARS)
}

fn truncate(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

impl State {
    /// A new root run at `design`.
    pub fn initial(labels: &[String], wait_secs: u64) -> Self {
        State {
            stage: DESIGN.into(),
            rerun: None,
            is_bug: is_bug_task(labels),
            is_revision_run: labels
                .iter()
                .any(|l| l.trim().eq_ignore_ascii_case(REVISION_LABEL)),
            single_session: false,
            session_red_retries: 0,
            regression_sent_back: false,
            direct_fix_reason: None,
            skipped_stages: Vec::new(),
            steps: 0,
            attempts: BTreeMap::new(),
            failures: BTreeMap::new(),
            max_green_attempts: DEFAULT_MAX_GREEN_ATTEMPTS,
            last_notes: None,
            is_revision: false,
            red_tests_sha256: None,
            tests_written: 0,
            red_tests_failed: 0,
            red_rewrites: 0,
            proposed_red_tests_sha256: None,
            proposed_red_change_reason: None,
            approved_red_changes: Vec::new(),
            red_tests_changed: false,
            refactor_done: false,
            debug_rounds: 0,
            last_debug_failure: None,
            debug_steps: 0,
            work_ms: 0,
            work_base_ms: 0,
            checks: Vec::new(),
            documents: Vec::new(),
            pending: None,
            wait_seq: 0,
            wait_secs: if wait_secs == 0 {
                DEFAULT_WAIT_SECS
            } else {
                wait_secs.clamp(1, 86_400)
            },
            last_stage: None,
            sent_back_by: None,
            reason_code: None,
            message: None,
            last_gaps: Vec::new(),
            steps_base: 0,
            answered_result: None,
            tools: missing_tool::Answered::default(),
            self_review_baseline: None,
            review_notes: Vec::new(),
            max_review_rounds: DEFAULT_REVIEW_ROUND_CAP,
            review_loop: None,
            review_tried: Vec::new(),
            review_open: Vec::new(),
            review_direction: None,
            review_direction_by: None,
            review_orc_directions: 0,
            review_answer_by: None,
            unreasoned_red_tests_sha256: None,
            measured_failures: Vec::new(),
            refusals: Vec::new(),
            failed_check_items: Vec::new(),
            red_edit_missing: None,
            blocked_asked: false,
            measured_failure: None,
            failed_items: Vec::new(),
            red_edit_restored: Vec::new(),
            red_edit_rejected: Vec::new(),
            red_edit_resolutions: Vec::new(),
            review_resolutions: Vec::new(),
            review_decision: None,
            now_ms: 0,
        }
    }

    /// A new root run in one-session mode, starting at `tdd` (`SESSION`).
    pub fn initial_session(labels: &[String], wait_secs: u64) -> Self {
        let mut s = Self::initial(labels, wait_secs);
        s.stage = SESSION.into();
        s.single_session = true;
        s
    }

    /// A one-session send-back coding run that fixes directly from `SESSION` (`"tdd"`),
    /// skipping `design` and `red` and completing through deterministic zero-agent `VERIFY`.
    /// Only accepts closed send-back reasons ([`SENDBACK_DIFF_REVIEW`] or
    /// [`SENDBACK_PERSON_REVISION`]); anything else fails closed to full test-first at `design`.
    pub fn initial_session_direct_fix(labels: &[String], wait_secs: u64, reason: &str) -> Self {
        if let Some(valid) = valid_sendback_reason(reason) {
            let mut s = Self::initial_session(labels, wait_secs);
            s.is_revision_run = true;
            s.direct_fix_reason = Some(valid.to_owned());
            s.skipped_stages = DIRECT_FIX_SKIPPED_STAGES
                .iter()
                .map(|st| (*st).to_owned())
                .collect();
            return s;
        }
        Self::initial(labels, wait_secs)
    }

    /// A send-back coding run that fixes directly from `green`, skipping `design` and `red`.
    /// Only accepts closed send-back reasons ([`SENDBACK_DIFF_REVIEW`] or
    /// [`SENDBACK_PERSON_REVISION`]); anything else fails closed to full test-first at `design`.
    pub fn initial_direct_fix(labels: &[String], wait_secs: u64, reason: &str) -> Self {
        let mut s = Self::initial(labels, wait_secs);
        if let Some(valid) = valid_sendback_reason(reason) {
            s.stage = GREEN.into();
            s.is_revision_run = true;
            s.direct_fix_reason = Some(valid.to_owned());
            s.skipped_stages = DIRECT_FIX_SKIPPED_STAGES
                .iter()
                .map(|st| (*st).to_owned())
                .collect();
        }
        s
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self.stage.as_str(), COMPLETE | ESCALATE | HALT)
    }

    /// The steps the run spent: its own and its debug hand-offs'.
    pub fn spent(&self) -> u32 {
        self.steps.saturating_add(self.debug_steps)
    }

    /// The note a step gets when Tamma put the red test `files` back before it (it replaces
    /// the "restore them" note: Tamma already did).
    pub fn red_restored_note(stage: &str, files: &[String]) -> String {
        let list = files
            .iter()
            .map(|f| format!("`{f}`"))
            .collect::<Vec<_>>()
            .join(", ");
        if stage == REFACTOR {
            format!("{RED_TESTS_RESTORED} ({list}) to their red version. Refactor the code only; leave those files as they are now.")
        } else {
            format!("{RED_TESTS_RESTORED} ({list}) to their red version. Make them pass by changing the code, or if a red test is genuinely wrong, change it and explain why in `red_change_reason` so a reviewer can decide.")
        }
    }

    /// Counts work against this run's budget: a step's measured time (`steps` 0: its own steps
    /// are counted as they advance), or a finished debug hand-off's steps and working time.
    pub fn charge_work(&mut self, steps: u32, work_ms: i64) {
        self.debug_steps = self.debug_steps.saturating_add(steps);
        self.work_ms = self.work_ms.saturating_add(work_ms.max(0));
    }

    /// Whether the run spent its steps or its working time since the person last let it go on.
    fn over_budget(&self) -> bool {
        self.spent().saturating_sub(self.steps_base) >= MAX_STEPS
            || self.work_ms.saturating_sub(self.work_base_ms) >= MAX_WORK_MS
    }

    /// The person chose to go on: the budgets count from here.
    fn rebase_budget(&mut self) {
        self.steps_base = self.spent();
        self.work_base_ms = self.work_ms;
    }

    pub fn decision(&self) -> DevDecision {
        if let Some(w) = &self.pending {
            return DevDecision::Await(ReqWait {
                wait_id: w.wait_id.clone(),
                stage_id: self.stage.clone(),
                kind: w.kind.clone(),
                reason_code: Some(w.reason_code.clone()),
                question: w.question.clone(),
                options: w.options.clone(),
                questions: Vec::new(),
                action_key: None,
                assumed: false,
                assumption_reason: None,
                expires_at_ms: (w.expires_at_ms > 0).then_some(w.expires_at_ms),
            });
        }
        match self.stage.as_str() {
            COMPLETE => DevDecision::Complete {
                body: json!({
                    "stage_id": "complete",
                    "assumed": false,
                    "coding": self.result(),
                }),
            },
            HALT => DevDecision::Halt {
                code: self.reason_code.clone().unwrap_or_else(|| "halted".into()),
                message: self.message.clone().unwrap_or_else(|| "halted".into()),
            },
            ESCALATE => DevDecision::Escalate {
                stage_id: self.last_stage.clone().unwrap_or_else(|| "done".into()),
                reason_code: self
                    .reason_code
                    .clone()
                    .unwrap_or_else(|| "escalated".into()),
                message: self.message.clone().unwrap_or_else(|| "escalated".into()),
            },
            stage => DevDecision::Execute {
                stage_id: stage.to_owned(),
                step_seq: self.steps + 1,
                brief: self.brief(),
                round: self.debug_rounds,
                brain_role: None,
                file_issue: None,
                reads_stages: self.sent_back_by.iter().cloned().collect(),
                step_meta: None,
            },
        }
    }

    /// The `complete` body's `coding` result.
    pub fn result(&self) -> serde_json::Value {
        let mut out = json!({
            "tests_written": self.tests_written,
            "red_tests_failed": self.red_tests_failed,
            "red_rewrites": self.red_rewrites,
            "red_tests_changed": self.red_tests_changed,
            "debug_rounds": self.debug_rounds,
            "debug_steps": self.debug_steps,
            "checks": self.checks,
            "documents": self.documents,
        });
        if !self.skipped_stages.is_empty() {
            out["skipped_stages"] = json!(self.skipped_stages);
        }
        if !self.review_notes.is_empty() {
            out["review_notes"] = json!(self.review_notes);
        }
        if let Some(d) = &self.review_decision {
            // As the cell's coding result: deferred_as, fix_when, deferred_by, priority.
            out["deferred_as"] = json!(d.deferred_as);
            out["fix_when"] = json!(d.fix_when);
            out["deferred_by"] = json!(d.deferred_by);
            if let Some(p) = &d.priority {
                out["priority"] = json!(p);
            }
            out["review_decision"] = json!(d);
            out["outcome"] = json!(match d.deferred_as.as_str() {
                CHOICE_KNOWN_ISSUE => "done_known_issue",
                _ => "done_tech_debt",
            });
        }
        if let Some(reason) = &self.direct_fix_reason {
            out["sendback_reason"] = json!(reason);
        }
        out
    }

    pub fn advance(&self, receipt: Option<&StepReceipt>, now_ms: i64) -> State {
        let judged = receipt.and_then(|r| self.judged_by_held_hash(r));
        let receipt = judged.as_ref().or(receipt);
        let mut next = self.advance_inner(receipt, now_ms);
        next.measured_failure = None;
        next.failed_items.clear();
        if next.stage != self.stage {
            next.sent_back_by = sent_back(&self.stage, &next.stage).then(|| self.stage.clone());
        }
        // The backstop: a run that keeps going without finishing asks the person, whatever
        // mix of results kept it going. A run that finishes on its last allowed step is done:
        // the limit only stops a run that would need another step.
        if !next.is_terminal() && next.pending.is_none() && next.over_budget() {
            return next.step_limit_wait();
        }
        next
    }

    /// The receipt as this policy judges it when Tamma's check of the files found no guarded
    /// file that differs from red's record though the hash did (Tam-ma/tamma#875): the step's
    /// red-test hash read as the one the run is held to, so the step goes on and spends no
    /// attempt. `None` when the receipt says no such thing.
    fn judged_by_held_hash(&self, receipt: &StepReceipt) -> Option<StepReceipt> {
        let held = receipt
            .coding
            .as_ref()?
            .red_edit_unconfirmed
            .as_ref()?
            .held_sha256
            .clone();
        let mut judged = receipt.clone();
        let c = judged.coding.as_mut()?;
        if self.stage == SESSION && self.direct_fix_reason.is_none() {
            c.head_red_tests_sha256 = Some(held);
        } else {
            c.red_tests_sha256 = Some(held);
        }
        Some(judged)
    }

    fn advance_inner(&self, receipt: Option<&StepReceipt>, now_ms: i64) -> State {
        if self.is_terminal() {
            return self.clone();
        }
        let mut next = self.clone();
        next.steps += 1;
        next.pending = None;
        next.rerun = None;
        next.now_ms = now_ms;
        next.red_edit_missing = None;
        let outcome = receipt.map_or(Outcome::Failed, StepReceipt::outcome);
        let stage = self.stage.clone();
        // A green or session attempt that changed the red tests and said why keeps that reason,
        // whatever its result: a flaky run that sends it back does not lose it (the next attempt
        // that passes with the same tests goes to the reviewer with it).
        if matches!(stage.as_str(), GREEN | SESSION) {
            if let Some(c) = receipt.and_then(|r| r.coding.as_ref()) {
                let reason = c
                    .red_change_reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|r| !r.is_empty());
                let candidate = if stage == SESSION {
                    c.head_red_tests_sha256.as_ref()
                } else {
                    c.red_tests_sha256.as_ref()
                };
                let accepted = self
                    .red_tests_sha256
                    .as_ref()
                    .or(c.red_tests_sha256.as_ref());
                if let (Some(sha), Some(reason)) = (candidate, reason) {
                    if accepted != Some(sha) {
                        next.proposed_red_tests_sha256 = Some(sha.clone());
                        next.proposed_red_change_reason = Some(truncate(reason, MAX_REASON_CHARS));
                    }
                }
            }
        }
        // Only Tamma's own run of the tests failing is a measured failure, or a verify that
        // reported a checklist item other than lint failed; the agent's word about its tests or
        // no run at all is none.
        let (failed_checks, lint_failed) = Self::verify_failed_checks(&stage, receipt);
        next.measured_failure = if matches!(stage.as_str(), GREEN | SESSION | VERIFY)
            && receipt.is_some_and(|r| r.tests_measured && r.tests_passed == Some(false))
        {
            Some(TESTS_NOT_PASSING)
        } else if !failed_checks.is_empty() {
            Some(VERIFY_CHECK_FAILED)
        } else {
            None
        };
        let any_check_failed = !failed_checks.is_empty();
        next.failed_items = failed_checks;
        let fix_stage = if self.single_session { SESSION } else { GREEN };
        // A verify that reported a check failed goes back to the fixing stage, whatever else
        // its receipt lacks: a check other than lint is a measured failure (its tests' own
        // failure wins), lint alone a refusal the fixing stage fixes, never debugging.
        if (any_check_failed || lint_failed)
            && !matches!(
                outcome,
                Outcome::Blocked | Outcome::NeedsApproval | Outcome::Denied
            )
            && !receipt.is_some_and(|r| r.turn_stopped)
        {
            let (note, code) = if any_check_failed {
                (VERIFY_FAILED_NOTE, VERIFY_CHECK_FAILED)
            } else {
                (LINT_FAILED_NOTE, LINT_FAILED)
            };
            return next.revise(VERIFY, fix_stage, Some(note), true, code);
        }
        match outcome {
            // Blocked is asked at once, never counted: by Tamma's own refusal of an edit of the
            // red tests, the edit is decided (not a program to install, whatever the reply
            // named); by a missing program, the person is asked for it; by anything else, the
            // person is asked how to go on.
            Outcome::Blocked => {
                next.measured_failure = None;
                // Set from this attempt alone: an edit restored since is no edit now.
                next.unreasoned_red_tests_sha256 = next.standing_red_edit(&stage, receipt);
                if next.unreasoned_red_tests_sha256.is_some() {
                    next.red_edit_missing = Some("The step reported that it is blocked.".into());
                    return next.red_edit_wait("The step reported that it is blocked. ");
                }
                if let Some(t) = receipt.and_then(|r| r.missing_tool.as_ref()) {
                    return next.missing_tool(t);
                }
                return next.blocked_wait();
            }
            Outcome::NeedsApproval => {
                let m = format!("The {stage} step's commit needs approval.");
                return next.terminal(ESCALATE, "action_needs_approval", &m);
            }
            Outcome::Denied => {
                let m = format!("The {stage} step's commit was denied.");
                return next.terminal(ESCALATE, "action_denied", &m);
            }
            Outcome::Succeeded => {}
            // In first-run SESSION, when the agent succeeded and Tamma saw tests fail at HEAD,
            // judge red first so a refused red falls back to RED instead of looping on
            // tests_not_passing. Direct-fix SESSION skips red completely and revises SESSION.
            Outcome::NeedsRevision
                if stage == SESSION
                    && self.direct_fix_reason.is_none()
                    && receipt.is_some_and(|r| {
                        r.status == super::receipt::Status::Succeeded
                            && r.tests_passed == Some(false)
                    }) => {}
            // A self-review that answered (approved or not, tests green or not) is judged by
            // its findings and the progress since the last round (`judge_self_review`), not
            // sent back for the rejection alone.
            Outcome::NeedsRevision
                if stage == SELF_REVIEW && receipt.is_some_and(Self::is_review_answer) => {}
            Outcome::Failed | Outcome::NeedsRevision => {
                let code = match (receipt, outcome) {
                    (None, _) => "receipt_unreadable",
                    (Some(r), _) if r.turn_stopped => TURN_STOPPED,
                    // The revision is the tests' own answer: Tamma saw them fail.
                    (Some(r), Outcome::NeedsRevision) if r.tests_passed == Some(false) => {
                        "tests_not_passing"
                    }
                    (_, Outcome::NeedsRevision) => "needs_revision",
                    _ => "step_failed",
                };
                // A failed or revised reply with the tests passing and the red tests still edited:
                // the edit is what stands in the way, as at an attempt refused for it, and what
                // the reply did not deliver stays open after an approval.
                next.unreasoned_red_tests_sha256 = matches!(code, "step_failed" | "needs_revision")
                    .then(|| next.standing_red_edit(&stage, receipt))
                    .flatten();
                if next.unreasoned_red_tests_sha256.is_some() {
                    next.red_edit_missing = Some(if code == "step_failed" {
                        "The step reported that it failed.".into()
                    } else {
                        "The step reported that it needs a revision.".into()
                    });
                }
                return match stage.as_str() {
                    GREEN => next.revise(GREEN, GREEN, None, true, code),
                    SESSION => {
                        let note = (self.direct_fix_reason.is_some()
                            && code == "tests_not_passing")
                            .then_some("The tests do not pass yet.");
                        next.revise(SESSION, SESSION, note, true, code)
                    }
                    VERIFY => next.revise(VERIFY, fix_stage, Some(VERIFY_FAILED_NOTE), true, code),
                    // Only the reviewer's own "no" rejects the edit, read from its verdict and
                    // not from the code shown (failing tests show `tests_not_passing`); a
                    // review step that failed, stopped or gave no receipt judged nothing.
                    RED_REVIEW => {
                        let rejected = receipt.is_some_and(|r| {
                            !r.turn_stopped
                                && r.status != super::receipt::Status::Failed
                                && r.review_approved == Some(false)
                        });
                        next.red_review_rejected(fix_stage, code, rejected)
                    }
                    SELF_REVIEW => next.revise(SELF_REVIEW, GREEN, None, true, code),
                    s => next.revise(s, s, None, true, code),
                };
            }
        }
        let Some(receipt) = receipt else {
            return next.revise(&stage, &stage, None, true, "receipt_unreadable");
        };
        // In SESSION with tests failing at HEAD, judge red before evidence_gaps so a refused red
        // falls back to RED and a red-accepted failure revises SESSION with tests_not_passing
        // (matching GREEN's order rather than reporting red_tests_pass as evidence_missing).
        // In single-session deterministic VERIFY when the test command could not start
        // (`tests_passed` is `None`), skip evidence_gaps so VERIFY routes back to SESSION with
        // `TESTS_NOT_RUN` instead of looping `VERIFY -> VERIFY` on `evidence_missing`.
        // A self-review that rejected the work with a finding list is judged by its findings
        // first, as the cell does: a blocking finding goes back to green with the baseline set,
        // and the evidence is checked (and merged) only when the review completes.
        if stage == SELF_REVIEW && Self::is_listed_rejection(receipt) {
            return next.judge_self_review(self, receipt);
        }
        // An approved self-review is judged by its JSON `review_approved` + `review_issues` and
        // Tamma's own recorded check results (and still enforces the frozen-test hash guard
        // below): it must never be rerun with `evidence_missing` because its prose checklist
        // lacks words or marks a non-blocking item failed (v0.1.69 benchmark turns 46–51).
        if !(stage == SESSION
            && self.direct_fix_reason.is_none()
            && receipt.tests_passed == Some(false))
            && !(self.single_session && stage == VERIFY && receipt.tests_passed.is_none())
            && !(stage == SELF_REVIEW && receipt.review_approved == Some(true))
        {
            let gaps = evidence_gaps_for_mode(
                &stage,
                self.single_session,
                self.direct_fix_reason.is_some(),
                receipt.coding.as_ref(),
                true,
            );
            if !gaps.is_empty() {
                // With the red tests edited and no reason, the edit stands in the way too, and the
                // evidence stays open after an approval. Set from this attempt alone: an edit an
                // earlier attempt made and Tamma since restored is no longer there.
                next.unreasoned_red_tests_sha256 = next.standing_red_edit(&stage, Some(receipt));
                if next.unreasoned_red_tests_sha256.is_some() {
                    next.red_edit_missing =
                        Some(format!("The evidence is missing for: {}.", gaps.join(", ")));
                }
                return next.evidence_missing(&stage, gaps);
            }
        }
        next.merge_checks(&stage, receipt.coding.as_ref());
        next.merge_documents(receipt);
        let c = receipt.coding.clone().unwrap_or_default();
        match stage.as_str() {
            SESSION => {
                // Direct-fix send-back (`diff_review` / `person_revision`) skips `design` and
                // `red`: verify green tests on HEAD and proceed straight to deterministic VERIFY.
                if self.direct_fix_reason.is_some() {
                    if receipt.tests_passed.is_none() {
                        return next.revise(
                            SESSION,
                            SESSION,
                            Some(TESTS_NOT_RUN_NOTE),
                            true,
                            TESTS_NOT_RUN,
                        );
                    }
                    if receipt.tests_passed != Some(true) {
                        return next.revise(
                            SESSION,
                            SESSION,
                            Some("The tests do not pass yet."),
                            true,
                            "tests_not_passing",
                        );
                    }
                    if let Some(again) = next.regression_retry(SESSION, &c) {
                        return again;
                    }
                    next.refactor_done = true;
                    return next.after_green();
                }
                // 1. Judge red with the same verdict rules as RED. If red is refused, fall back
                //    cleanly to the separate RED step with the refusal reason.
                let verdict = judge_red(receipt);
                let red_accepted = match (self.is_revision_run, verdict) {
                    (true, RedVerdict::Counted(CountedVerdict::NoNewTests)) => {
                        if c.red_tests_sha256.is_none() {
                            next.last_notes = Some(NO_TESTS_TO_KEEP_NOTE.into());
                            if self.session_red_retries == 0 {
                                next.session_red_retries = 1;
                                next.stage = SESSION.into();
                                next.is_revision = true;
                                next.rerun = Some(Rerun {
                                    reason: "no_tests_to_keep".into(),
                                    of: None,
                                    attempt: 1,
                                });
                                return next;
                            }
                            let mut s = next.go(RED);
                            s.single_session = false;
                            s.refactor_done = false;
                            s.proposed_red_tests_sha256 = None;
                            s.proposed_red_change_reason = None;
                            s.is_revision = true;
                            s.rerun = Some(Rerun {
                                reason: "no_tests_to_keep".into(),
                                of: Some(SESSION.into()),
                                attempt: 1,
                            });
                            return s;
                        }
                        if next.red_tests_sha256.is_none() {
                            next.red_tests_sha256.clone_from(&c.red_tests_sha256);
                        }
                        true
                    }
                    (
                        true,
                        RedVerdict::Counted(CountedVerdict::AlreadyPassing { written, failed }),
                    ) => {
                        if next.red_tests_sha256.is_none() {
                            next.red_tests_sha256.clone_from(&c.red_tests_sha256);
                        }
                        next.tests_written = written;
                        next.red_tests_failed = failed;
                        true
                    }
                    (_, RedVerdict::Counted(CountedVerdict::Accepted { written, failed })) => {
                        if next.red_tests_sha256.is_none() {
                            next.red_tests_sha256.clone_from(&c.red_tests_sha256);
                        }
                        next.tests_written = written;
                        next.red_tests_failed = failed;
                        true
                    }
                    _ => false,
                };
                if !red_accepted {
                    let note = red_revise_note(&verdict, &c);
                    let code = match verdict {
                        RedVerdict::Counted(CountedVerdict::AlreadyPassing { .. }) => {
                            next.red_rewrites += 1;
                            "tests_already_pass"
                        }
                        RedVerdict::WrongReason => {
                            next.red_rewrites += 1;
                            "wrong_fail_reason"
                        }
                        RedVerdict::Counted(CountedVerdict::NoNewTests) => "no_new_tests",
                        RedVerdict::NoRunEvidence => "no_run_evidence",
                        RedVerdict::Counted(CountedVerdict::Unchecked) => "no_evidence",
                        RedVerdict::Counted(CountedVerdict::Accepted { .. }) => unreachable!(),
                    };
                    if let Some(n) = note {
                        next.last_notes = Some(n);
                    }
                    // Allow one in-place SESSION retry so a fixable red refusal keeps the
                    // session's implementation intact; only fall back to staged RED (which
                    // drops production changes back to base) if the retry is also refused.
                    if self.session_red_retries == 0 {
                        next.session_red_retries = 1;
                        next.stage = SESSION.into();
                        next.is_revision = true;
                        next.rerun = Some(Rerun {
                            reason: code.into(),
                            of: None,
                            attempt: 1,
                        });
                        return next;
                    }
                    let mut s = next.go(RED);
                    s.single_session = false;
                    s.refactor_done = false;
                    s.proposed_red_tests_sha256 = None;
                    s.proposed_red_change_reason = None;
                    s.is_revision = true;
                    s.rerun = Some(Rerun {
                        reason: code.into(),
                        of: Some(SESSION.into()),
                        attempt: 1,
                    });
                    return s;
                }
                // 2. Red is accepted: apply the same green and red-test-hash checks as GREEN,
                //    then transition straight to VERIFY (refactor is part of SESSION).
                if receipt.tests_passed.is_none() {
                    return next.revise(
                        SESSION,
                        SESSION,
                        Some(TESTS_NOT_RUN_NOTE),
                        true,
                        TESTS_NOT_RUN,
                    );
                }
                if receipt.tests_passed != Some(true) {
                    return next.revise(
                        SESSION,
                        SESSION,
                        Some("The red tests do not pass yet."),
                        true,
                        "tests_not_passing",
                    );
                }
                next.refactor_done = true;
                let Some(accepted) = next.red_tests_sha256.clone() else {
                    return next.after_green();
                };
                let Some(sha) = c.head_red_tests_sha256.clone() else {
                    return next.revise(
                        SESSION,
                        SESSION,
                        Some(RED_HASH_MISSING_NOTE),
                        true,
                        "red_hash_missing",
                    );
                };
                if sha == accepted {
                    return next.after_green();
                }
                let reason = c
                    .red_change_reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|r| !r.is_empty())
                    .map(|r| truncate(r, MAX_REASON_CHARS))
                    .or_else(|| {
                        (self.proposed_red_tests_sha256.as_deref() == Some(sha.as_str()))
                            .then(|| self.proposed_red_change_reason.clone())
                            .flatten()
                    });
                match reason {
                    None => {
                        next.proposed_red_tests_sha256 = None;
                        next.proposed_red_change_reason = None;
                        next.unreasoned_red_tests_sha256 = Some(sha);
                        next.revise(
                            SESSION,
                            SESSION,
                            Some(RED_TESTS_EDITED_NOTE),
                            true,
                            "red_tests_edited",
                        )
                    }
                    Some(reason) => {
                        next.proposed_red_tests_sha256 = Some(sha);
                        next.proposed_red_change_reason = Some(reason);
                        next.is_revision = false;
                        next.go(RED_REVIEW)
                    }
                }
            }
            // The notes every later step builds on: without them the step runs again.
            DESIGN
                if !receipt
                    .documents
                    .iter()
                    .any(|d| d.kind == DocKind::Plan && d.byte_len > 0) =>
            {
                next.revise(
                    DESIGN,
                    DESIGN,
                    Some(DESIGN_NOTES_MISSING_NOTE),
                    true,
                    "design_notes_missing",
                )
            }
            DESIGN => next.go(RED),
            RED => {
                // Judged first: a revision is never let past an old test that broke or went
                // missing, or a run Tamma could not read, because it added no tests.
                let verdict = judge_red(receipt);
                if let (true, RedVerdict::Counted(CountedVerdict::NoNewTests)) =
                    (self.is_revision_run, verdict)
                {
                    // Never accepted unchecked: with no hash, red writes a test to keep.
                    if c.red_tests_sha256.is_none() {
                        return next.revise(
                            RED,
                            RED,
                            Some(NO_TESTS_TO_KEEP_NOTE),
                            true,
                            "no_tests_to_keep",
                        );
                    }
                    next.red_tests_sha256 = c.red_tests_sha256;
                    return next.go(GREEN);
                }
                // A revision's new tests may pin what the change already does (a done check
                // that asks for a test of a string the code already shows): they pass from
                // the start, and that shows no less than the no tests a revision may add.
                if let (
                    true,
                    RedVerdict::Counted(CountedVerdict::AlreadyPassing { written, failed }),
                ) = (self.is_revision_run, verdict)
                {
                    next.red_tests_sha256 = c.red_tests_sha256;
                    next.tests_written = written;
                    next.red_tests_failed = failed;
                    return next.go(GREEN);
                }
                let note = red_revise_note(&verdict, &c);
                match verdict {
                    RedVerdict::Counted(CountedVerdict::Accepted { written, failed }) => {
                        next.red_tests_sha256 = c.red_tests_sha256;
                        next.tests_written = written;
                        next.red_tests_failed = failed;
                        next.go(GREEN)
                    }
                    RedVerdict::Counted(CountedVerdict::AlreadyPassing { .. }) => {
                        next.red_rewrites += 1;
                        next.revise(RED, RED, note.as_deref(), true, "tests_already_pass")
                    }
                    RedVerdict::WrongReason => {
                        next.red_rewrites += 1;
                        next.revise(RED, RED, note.as_deref(), true, "wrong_fail_reason")
                    }
                    RedVerdict::Counted(CountedVerdict::NoNewTests) => {
                        next.revise(RED, RED, note.as_deref(), true, "no_new_tests")
                    }
                    RedVerdict::NoRunEvidence => {
                        next.revise(RED, RED, note.as_deref(), true, "no_run_evidence")
                    }
                    RedVerdict::Counted(CountedVerdict::Unchecked) => {
                        next.revise(RED, RED, note.as_deref(), true, "no_evidence")
                    }
                }
            }
            GREEN => {
                // Tamma could not run the tests: the attempt says so, never that they failed.
                if receipt.tests_passed.is_none() {
                    return next.revise(
                        GREEN,
                        GREEN,
                        Some(TESTS_NOT_RUN_NOTE),
                        true,
                        TESTS_NOT_RUN,
                    );
                }
                if receipt.tests_passed != Some(true) {
                    let note = if self.direct_fix_reason.is_some() {
                        "The tests do not pass yet."
                    } else {
                        "The red tests do not pass yet."
                    };
                    return next.revise(GREEN, GREEN, Some(note), true, "tests_not_passing");
                }
                if let Some(again) = next.regression_retry(GREEN, &c) {
                    return again;
                }
                let Some(accepted) = self.red_tests_sha256.clone() else {
                    return next.after_green();
                };
                let Some(sha) = c.red_tests_sha256.clone() else {
                    return next.revise(
                        GREEN,
                        GREEN,
                        Some(RED_HASH_MISSING_NOTE),
                        true,
                        "red_hash_missing",
                    );
                };
                if sha == accepted {
                    return next.after_green();
                }
                // The reason given now, or the one an earlier attempt gave for these very
                // tests (its run failed, so it never reached the reviewer).
                let reason = c
                    .red_change_reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|r| !r.is_empty())
                    .map(|r| truncate(r, MAX_REASON_CHARS))
                    .or_else(|| {
                        (self.proposed_red_tests_sha256.as_deref() == Some(sha.as_str()))
                            .then(|| self.proposed_red_change_reason.clone())
                            .flatten()
                    });
                match reason {
                    // Edited again without a reason: Tamma restores the red tests before the
                    // next attempt, so no earlier reason stands.
                    None => {
                        next.proposed_red_tests_sha256 = None;
                        next.proposed_red_change_reason = None;
                        next.unreasoned_red_tests_sha256 = Some(sha);
                        next.revise(
                            GREEN,
                            GREEN,
                            Some(RED_TESTS_EDITED_NOTE),
                            true,
                            "red_tests_edited",
                        )
                    }
                    Some(reason) => {
                        next.proposed_red_tests_sha256 = Some(sha);
                        next.proposed_red_change_reason = Some(reason);
                        next.is_revision = false;
                        next.go(RED_REVIEW)
                    }
                }
            }
            RED_REVIEW => {
                if receipt.review_approved != Some(true) {
                    return next.red_review_rejected(fix_stage, "red_change_rejected", true);
                }
                let accepted = next.proposed_red_tests_sha256.take();
                let reason = next.proposed_red_change_reason.take().unwrap_or_default();
                if let Some(sha) = accepted {
                    next.approved_red_changes
                        .push(super::store::ApprovedRedChange {
                            sha256: sha.clone(),
                            reason,
                        });
                    next.red_tests_sha256 = Some(sha);
                }
                next.red_tests_changed = true;
                // An approved edit came with a reply that did not deliver everything: the change
                // to the tests is accepted, the reply is not, and the fixing stage runs again for
                // the rest, held to the approved tests (tamma #876).
                if let Some(open) = self.red_edit_missing.clone() {
                    let mut back = next.go(fix_stage);
                    back.is_revision = true;
                    back.last_notes = Some(truncate(
                        &format!("The change to the red tests was approved. Keep them as they are now. Still open: {open}"),
                        MAX_NOTES_CHARS,
                    ));
                    return back;
                }
                next.after_green()
            }
            REFACTOR => {
                // Tamma could not run the tests: the attempt says so, never that they failed.
                if receipt.tests_passed.is_none() {
                    return next.revise(
                        REFACTOR,
                        REFACTOR,
                        Some(TESTS_NOT_RUN_NOTE),
                        true,
                        TESTS_NOT_RUN,
                    );
                }
                if receipt.tests_passed != Some(true) {
                    return next.revise(REFACTOR, REFACTOR, Some("Tests are not green after the refactor. Keep the behaviour and the tests green."), true, "tests_not_passing");
                }
                if self.red_tests_sha256.is_some() && c.red_tests_sha256 != self.red_tests_sha256 {
                    return next.revise(
                        REFACTOR,
                        REFACTOR,
                        Some(REFACTOR_CHANGED_RED_NOTE),
                        true,
                        "red_tests_edited",
                    );
                }
                next.refactor_done = true;
                next.go(VERIFY)
            }
            VERIFY | SELF_REVIEW
                if self.red_tests_sha256.is_some()
                    && c.red_tests_sha256 != self.red_tests_sha256 =>
            {
                let to = if stage == VERIFY && self.single_session {
                    SESSION
                } else {
                    GREEN
                };
                // Verify spends green's budget: an edit the decision may approve, when the tests
                // passed with it. (Self-review spends its own.)
                next.unreasoned_red_tests_sha256 = c
                    .red_tests_sha256
                    .clone()
                    .filter(|_| stage == VERIFY && receipt.tests_passed == Some(true));
                next.revise(
                    &stage,
                    to,
                    Some(RED_TESTS_CHANGED_LATE_NOTE),
                    true,
                    "red_tests_edited",
                )
            }
            VERIFY => {
                let to = if self.single_session { SESSION } else { GREEN };
                // Tamma could not run the tests: the attempt says so, never that they failed.
                if receipt.tests_passed.is_none() {
                    return next.revise(VERIFY, to, Some(TESTS_NOT_RUN_NOTE), true, TESTS_NOT_RUN);
                }
                if receipt.tests_passed != Some(true) {
                    return next.revise(
                        VERIFY,
                        to,
                        Some(VERIFY_FAILED_NOTE),
                        true,
                        "tests_not_passing",
                    );
                }
                if self.single_session {
                    return next.terminal(
                        COMPLETE,
                        "completed",
                        "The change is tested and verified.",
                    );
                }
                next.go(SELF_REVIEW)
            }
            SELF_REVIEW => next.judge_self_review(self, receipt),
            other => {
                let m = format!("Unknown coding stage '{other}'.");
                next.terminal(ESCALATE, "unknown_stage", &m)
            }
        }
    }

    /// Notes the receipt carried (shown in the next revision brief).
    pub fn with_notes(mut self, notes: Option<&str>) -> State {
        if let Some(n) = notes.map(str::trim).filter(|n| !n.is_empty()) {
            self.last_notes = Some(truncate(n, MAX_NOTES_CHARS));
        }
        self
    }

    /// The answer to a `needs_debug` wait: `retry` with the root cause, or `abort`; `None`
    /// is the wait's expiry.
    pub fn apply_human(&self, choice: Option<&str>, answer: Option<&str>, now_ms: i64) -> State {
        if self.is_terminal() {
            return self.clone();
        }
        let mut next = self.clone();
        next.pending = None;
        next.rerun = None;
        next.now_ms = now_ms;
        let Some(choice) = choice else {
            return self.clone();
        };
        if self.pending.is_none() {
            return next.terminal(
                ESCALATE,
                "unexpected_response",
                "The run was not waiting for an answer.",
            );
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|w| is_red_edit_decision(Some(&w.reason_code)))
        {
            let c = choice.trim().to_ascii_lowercase();
            return next.apply_red_edit_decision(&c, answer);
        }
        if let Some(code) = self
            .pending
            .as_ref()
            .map(|w| w.reason_code.clone())
            .filter(|c| is_review_decision(Some(c)))
        {
            let c = choice.trim().to_ascii_lowercase();
            return next.apply_review_decision(&code, &c, answer);
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|w| w.reason_code == MISSING_TOOL)
        {
            // Skip the checks that need the program, or try again with the person's
            // alternative: either way the step runs again, told what the person chose.
            let c = choice.trim().to_ascii_lowercase();
            match c.as_str() {
                // The brief carries the skip note from now on.
                missing_tool::CHOICE_PROCEED => next.tools.skip_last(),
                CHOICE_MORE_INFO => {
                    if let Some(a) = answer.map(str::trim).filter(|a| !a.is_empty()) {
                        let n = format!("The person's guidance: {a}");
                        next.last_notes = Some(truncate(&n, MAX_NOTES_CHARS));
                    }
                }
                _ => return next.terminal(HALT, "stopped", "Stopped by the person."),
            }
            next.rebase_budget();
            let key = Self::budget_key(&self.stage).to_owned();
            next.attempts.insert(key.clone(), 0);
            next.failures.remove(&key);
            if key == GREEN {
                next.restart_counts();
            }
            next.is_revision = true;
            return next;
        }
        if self.pending.as_ref().is_some_and(|w| {
            w.reason_code == super::debug::REPEATING
                || w.reason_code == RETRIES_EXHAUSTED
                || w.reason_code == missing_tool::SAME_AFTER_ANSWER
        }) {
            if choice.trim().eq_ignore_ascii_case(CHOICE_MORE_INFO) {
                next.rebase_budget();
                let key = Self::budget_key(&self.stage).to_owned();
                // The result the person answered: the block they were asked about, or the one
                // result a wave (on green's budget, its refusals) got throughout.
                let answered = if key == GREEN {
                    Some(&self.refusals)
                } else {
                    self.failures.get(&key)
                };
                let again = self
                    .pending
                    .as_ref()
                    .is_some_and(|w| w.reason_code == missing_tool::SAME_AFTER_ANSWER);
                next.answered_result = if self.blocked_asked {
                    Some(BLOCKED.to_owned())
                } else if again {
                    // Asked again for the very result answered before: it is still the one.
                    self.answered_result.clone()
                } else {
                    answered.and_then(|codes| {
                        codes
                            .first()
                            .filter(|c| codes.iter().all(|x| x == *c))
                            .cloned()
                    })
                };
                next.blocked_asked = false;
                next.attempts.insert(key.clone(), 0);
                next.failures.remove(&key);
                if key == GREEN {
                    next.restart_counts();
                }
                next.is_revision = true;
                // Self-review starts over too (its wait leaves the run at green, so the reset
                // above is green's): a fresh baseline and a full budget, so the guidance is
                // tried before any last-attempt settle.
                next.self_review_baseline = None;
                next.attempts.remove(SELF_REVIEW);
                next.failures.remove(SELF_REVIEW);
                if let Some(a) = answer.map(str::trim).filter(|a| !a.is_empty()) {
                    next.last_notes = Some(truncate(
                        &format!("The person's guidance: {a}"),
                        MAX_NOTES_CHARS,
                    ));
                }
                next.rerun = Some(Rerun {
                    reason: "person_guidance".into(),
                    of: None,
                    attempt: 0,
                });
                return next;
            }
            return next.terminal(HALT, "stopped", "Stopped by the person.");
        }
        let back_to_coding = answer
            .map(str::trim)
            .filter(|a| !a.is_empty() && choice.trim().eq_ignore_ascii_case(CHOICE_BACK_TO_CODING));
        if let Some(d) = back_to_coding {
            // The debug run found no root cause, but its decider sent the work back to coding
            // with a direction: a debug round, spent like one that found a cause.
            let note = format!(
                "Debugging sent the work back to coding without a root cause. Direction: {}",
                truncate(d, MAX_NOTES_CHARS)
            );
            let mut next = next.retry_green_with_root_cause(note);
            if let Some(r) = next.rerun.as_mut() {
                r.reason = CHOICE_BACK_TO_CODING.into();
            }
            if next.over_budget() {
                return next.step_limit_wait();
            }
            return next;
        }
        match choice.trim().to_ascii_lowercase().as_str() {
            CHOICE_RETRY => match answer.map(str::trim).filter(|a| !a.is_empty()) {
                None => next.needs_debug_wait("A retry needs the root cause as its answer. "),
                Some(a) => {
                    let note = format!("Root cause: {}", truncate(a, MAX_NOTES_CHARS));
                    let next = next.retry_green_with_root_cause(note);
                    // The debug run's steps and time were charged: past the budget, the
                    // person decides before green runs again.
                    if next.over_budget() {
                        return next.step_limit_wait();
                    }
                    next
                }
            },
            // A stop with a summary is the hand-off's: its debug run ended without a root
            // cause, and the summary says which run and how it ended.
            _ => match answer.map(str::trim).filter(|a| !a.is_empty()) {
                Some(summary) => next.terminal(
                    ESCALATE,
                    DEBUG_ESCALATED,
                    &truncate(summary, MAX_NOTES_CHARS),
                ),
                None => next.terminal(
                    ESCALATE,
                    NEEDS_DEBUG,
                    "The implementation keeps failing; it needs debugging.",
                ),
            },
        }
    }

    pub fn cancel(&self) -> State {
        if self.is_terminal() {
            return self.clone();
        }
        let mut next = self.clone();
        next.pending = None;
        next.terminal(HALT, "cancelled", "Cancelled by the user.")
    }

    /// A self-review that rejected the work and listed its findings, with the tests not
    /// failing: a failed checklist item is then not an evidence gap (the list says what failed).
    fn is_listed_rejection(r: &StepReceipt) -> bool {
        r.status == super::receipt::Status::Succeeded
            && !r.turn_stopped
            && r.review_approved == Some(false)
            && r.tests_passed != Some(false)
            && r.review_issues.is_some()
    }

    /// A self-review that gave its verdict (the tests may have failed).
    fn is_review_answer(r: &StepReceipt) -> bool {
        r.status == super::receipt::Status::Succeeded
            && !r.turn_stopped
            && r.review_approved.is_some()
    }

    /// Where a self-review leads. What blocks follows Tamma PR #739: a security finding, or a
    /// major finding tied to an acceptance criterion, the plan or a regression; anything else
    /// is a note. How long the loop runs follows progress, not a count ([`review_loop::judge`],
    /// the cell's `DesktopReviewProgress`, Tamma PR #743):
    /// - Nothing blocks: complete, the findings kept as notes.
    /// - Progress: the next fix round, with no limit but the runaway guard.
    /// - The first round without progress: a fix round told why, and to take another approach.
    /// - A second in a row: stuck ([`REVIEW_STUCK`]); past the cap, [`ROUND_CAP_REACHED`]. Both
    ///   ask for a decision, the Orchestrator's first when it has the authority.
    fn judge_self_review(self, before: &State, receipt: &StepReceipt) -> State {
        // No `review_approved` is no answer: back to green, whatever the list says (the cell's
        // `answered`), so a reply that leaves the field out and lists only nits cannot pass.
        if receipt.review_approved.is_none() {
            return self.revise(SELF_REVIEW, GREEN, None, true, "review_not_approved");
        }
        let tests_failed = receipt.tests_passed == Some(false);
        if !tests_failed {
            match &receipt.review_issues {
                None if receipt.review_approved == Some(true) => {
                    return self.complete_self_review(receipt, Vec::new());
                }
                Some(list) if !list.iter().any(ReviewIssue::is_blocking) => {
                    return self.complete_self_review(receipt, list.clone());
                }
                _ => {}
            }
        }
        let issues = receipt.review_issues.clone().unwrap_or_default();
        let blocking: Vec<ReviewIssue> =
            issues.iter().filter(|i| i.is_blocking()).cloned().collect();
        let ids: Option<Vec<String>> = receipt
            .review_issues
            .as_ref()
            .map(|_| blocking.iter().map(|i| i.id.clone()).collect());
        let measured = receipt.coding.as_ref();
        let (verdict, l) = review_loop::judge(
            before.review_loop.as_ref(),
            ids.as_deref(),
            !tests_failed,
            measured.and_then(|c| c.tests_total),
            measured.and_then(|c| c.change_sha256.as_deref()),
            before.max_review_rounds,
        );
        let mut next = self;
        let mut seen = before.self_review_baseline.clone().unwrap_or_default();
        for i in &issues {
            if !seen.iter().any(|b| b.id == i.id) {
                seen.push(i.clone());
            }
        }
        next.self_review_baseline = Some(seen);
        next.review_notes = issues
            .iter()
            .filter(|i| !i.is_blocking())
            .cloned()
            .collect();
        if ids.is_some() {
            next.review_open = blocking.clone();
        }
        let check = |done: bool| if done { "checked" } else { "skipped" }.to_owned();
        next.review_tried.push(RoundJudged {
            round: l.rounds,
            verdict: verdict.as_str().into(),
            reason: l.last_reason.clone(),
            repeated: l.repeated.clone(),
            tests_count_check: check(l.tests_count_checked),
            change_check: check(l.change_checked),
        });
        next.review_loop = Some(l.clone());
        let prefix = match verdict {
            Verdict::Stuck => return next.review_decision_wait(REVIEW_STUCK, ""),
            Verdict::CapReached => return next.review_decision_wait(ROUND_CAP_REACHED, ""),
            Verdict::TryDifferent => Some(review_loop::different_approach_note(&l)),
            Verdict::Progress => None,
        };
        let note = next.fix_note(&blocking, tests_failed, prefix.as_deref());
        let code = format!(
            "self_review_{}",
            l.last_reason.as_deref().unwrap_or("blocking")
        );
        next.send_back_from_review(&note, &code, l.rounds)
    }

    /// The note a fix round gets after a rejecting review (the cell's wording): the findings,
    /// fix every place and test every place; after a round without progress, why it was
    /// rejected and to take another approach first.
    fn fix_note(
        &self,
        blocking: &[ReviewIssue],
        tests_failed: bool,
        prefix: Option<&str>,
    ) -> String {
        let mut n = prefix.map(|p| format!("{p} ")).unwrap_or_default();
        if !blocking.is_empty() {
            n.push_str(&format!(
                "Self-review found blocking findings: {}. Fix these first.{FIX_WHOLE_CLASS_NOTE}",
                describe(blocking.iter())
            ));
        } else if tests_failed {
            n.push_str(SELF_REVIEW_TESTS_FAILED_NOTE);
        } else {
            n.push_str(&format!("Self-review rejected the change without a finding list. Read its notes on this computer and fix what it found.{FIX_WHOLE_CLASS_NOTE}"));
        }
        if !self.review_notes.is_empty() {
            n.push_str(&format!(
                " Noted, not required now: {}.",
                describe(self.review_notes.iter())
            ));
        }
        if let Some(d) = &self.review_direction {
            n.push_str(&format!(" Keep to this direction: {d}"));
        }
        truncate(&n, MAX_NOTES_CHARS)
    }

    /// Back to green from a rejecting review. No fixed budget is spent: progress decides.
    fn send_back_from_review(mut self, note: &str, code: &str, round: u32) -> State {
        self.rerun = Some(Rerun {
            reason: code.to_owned(),
            of: Some(SELF_REVIEW.to_owned()),
            attempt: round,
        });
        self.last_notes = Some(note.to_owned());
        self.stage = GREEN.into();
        self.is_revision = true;
        self
    }

    /// The open findings' ratings, with the reviewer's view as a floor (`None`: some open
    /// finding is unrated, or the review gave no ids).
    pub fn review_assessment(&self) -> Option<Vec<(String, Assessment)>> {
        if self.review_open.is_empty() {
            return None;
        }
        review_loop::assess(&self.review_open)
    }

    /// What the assessment recommends, and when.
    fn review_recommendation(&self) -> (&'static str, &'static str) {
        let a = self.review_assessment();
        (
            review_loop::recommend(a.as_deref()),
            review_loop::recommend_when(a.as_deref()),
        )
    }

    /// Whether only a person may accept the open findings as done: one is critical (after the
    /// reviewer's floor), they are unrated, or the last round left them unknown (no finding
    /// ids, or failing or fewer tests).
    /// The cell's `DirectionForReview`. A person may drop findings as out of scope (they may
    /// also accept critical work as done). The Orchestrator may not: under its direction every
    /// critical or security finding still blocks, whatever the direction says.
    fn direction_for_review(&self, d: &str) -> String {
        if self.review_direction_by.as_deref() == Some(BY_PERSON) {
            format!(" The work carries on under this direction from the person; judge it by it (a finding it drops as out of scope does not block): \"{d}\".")
        } else {
            format!(" The work carries on under this direction from the Orchestrator: \"{d}\". It does not change what blocks: every critical or security finding still blocks, even one the direction calls out of scope.")
        }
    }

    pub fn review_needs_person_to_accept(&self) -> bool {
        // The last round gave no finding ids, or its tests failed or shrank: what is open now
        // is not known, so the earlier ratings cannot decide that the work is done.
        let stale = self.review_loop.as_ref().is_some_and(|l| {
            matches!(
                l.last_reason.as_deref(),
                Some(review_loop::NO_IDS | review_loop::TESTS_REGRESSED)
            )
        });
        if stale {
            return true;
        }
        match self.review_assessment() {
            None => true,
            Some(a) => a.iter().any(|(_, x)| review_loop::is_critical(x)),
        }
    }

    /// Whether the Orchestrator can do anything with this stuck review: give its one direction,
    /// or accept within its authority. If not, the card goes straight to the person.
    pub fn orchestrator_can_settle(&self) -> bool {
        self.review_orc_directions == 0 || !self.review_needs_person_to_accept()
    }

    /// The Orchestrator's answer to a stuck review, checked against its authority (the cell's
    /// settle rules): a person-only cancel; a direction needs text and is given once per run;
    /// a critical or unrated finding is never accepted as done by it; going against the
    /// recommendation needs a reason. `Err` says why, in words for its next turn.
    pub fn orchestrator_may_decide(&self, choice: &str, note: Option<&str>) -> Result<(), String> {
        let note = note.map(str::trim).filter(|n| !n.is_empty());
        let (recommended, _) = self.review_recommendation();
        match choice {
            CHOICE_ABORT => Err("Only the person can cancel the run: give it to them with workflow.ask_person.".into()),
            CHOICE_RETRY | CHOICE_REPLAN if note.is_none() => {
                Err("A direction needs text: give it as the note.".into())
            }
            CHOICE_RETRY | CHOICE_REPLAN if self.review_orc_directions > 0 => Err(
                "You gave this run its one direction already: accept it as done (if you may) or give it to the person with workflow.ask_person.".into(),
            ),
            CHOICE_RETRY | CHOICE_REPLAN => Ok(()),
            CHOICE_KNOWN_ISSUE | CHOICE_KNOWN_ISSUE_FIX_NEXT | CHOICE_TECH_DEBT | CHOICE_TECH_DEBT_FIX_NEXT => {
                if self.review_needs_person_to_accept() {
                    return Err("A finding is critical, not rated, or not known after the last round (no finding ids, or failing tests), so only a person can accept the work as done: give a direction, or give it to the person with workflow.ask_person.".into());
                }
                let kind = if choice.starts_with(CHOICE_TECH_DEBT) { CHOICE_TECH_DEBT } else { CHOICE_KNOWN_ISSUE };
                if kind != recommended && note.is_none() {
                    return Err(format!(
                        "The assessment recommends: {}. Going against it needs your reason in the note.",
                        review_loop::option_label(recommended)
                    ));
                }
                Ok(())
            }
            _ => Err("That is not one of the choices.".into()),
        }
    }

    /// The decision a stuck or capped review asks for (the cell's `DesktopLoopSettle` card):
    /// the open findings with their ratings, what was tried, and every option, the
    /// recommended one first. `prefix` says why it is asked again, when it is.
    fn review_decision_wait(mut self, code: &str, prefix: &str) -> State {
        let assessed = self.review_assessment();
        let (recommended, when) = self.review_recommendation();
        let mut q = String::from(prefix);
        q.push_str(match code {
            ROUND_CAP_REACHED => "Self-review was still making progress but reached the runaway guard (the round cap).",
            _ => "Self-review is stuck: two rounds in a row made no progress.",
        });
        if self.review_open.is_empty() {
            q.push_str(" The review gave no finding ids.");
        } else {
            q.push_str(&format!(
                " Open findings: {}.",
                describe(self.review_open.iter())
            ));
        }
        match &assessed {
            Some(a) => q.push_str(&format!(
                " Risk (the reviewer's words, untrusted): {}. Recommended: {}, {when}.",
                a.iter()
                    .map(|(id, x)| review_loop::describe(id, x))
                    .collect::<Vec<_>>()
                    .join("; "),
                review_loop::option_label(recommended),
            )),
            None => q.push_str(" The findings were not rated."),
        }
        q.push_str(&format!(" Tried: {}.", self.tried_text()));
        if self.review_needs_person_to_accept() {
            q.push_str(" A finding is critical or not rated, so only a person can accept the work as done.");
        }
        q.push_str(
            " Give the agents a direction, record it as a known issue, or defer it as tech debt?",
        );
        let options = person_options(recommended, when);
        self.wait_seq += 1;
        let stage = self.stage.clone();
        self.stage = GREEN.into();
        self.is_revision = true;
        self.pending = Some(PendingWait {
            wait_id: format!("wait-{stage}-{}", self.wait_seq),
            kind: "escalation".into(),
            reason_code: code.into(),
            question: truncate(&q, 4_000),
            options,
            questions: Vec::new(),
            action_key: None,
            assumed: false,
            assumption_reason: None,
            expires_at_ms: 0,
        });
        self
    }

    /// What each round came to, for the card.
    fn tried_text(&self) -> String {
        let rounds: Vec<String> = self
            .review_tried
            .iter()
            .map(|r| match &r.reason {
                Some(why) => format!("round {}: {} ({why})", r.round, r.verdict),
                None => format!("round {}: {}", r.round, r.verdict),
            })
            .collect();
        if rounds.is_empty() {
            "nothing yet".into()
        } else {
            rounds.join("; ")
        }
    }

    /// The answer to a stuck or capped review (the cell's `DesktopLoopSettle.Answer`). Only an
    /// explicit cancel cancels; a direction without text, a typo or an empty answer asks again.
    fn apply_review_decision(mut self, code: &str, choice: &str, answer: Option<&str>) -> State {
        let by = self
            .review_answer_by
            .take()
            .unwrap_or_else(|| BY_PERSON.into());
        let text = answer
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .map(|a| truncate(a, MAX_NOTES_CHARS));
        let resolved = |s: &mut State, decision: &str, direction: Option<String>| {
            s.review_resolutions.push(LoopResolution {
                on: code.into(),
                decision: decision.into(),
                by: by.clone(),
                direction,
            });
        };
        let (kind, when) = match choice {
            CHOICE_RETRY | CHOICE_REPLAN => {
                let Some(d) = text else {
                    self.pending = None;
                    return self.review_decision_wait(
                        code,
                        "A direction needs text: write it as the answer. ",
                    );
                };
                let replan = choice == CHOICE_REPLAN;
                resolved(
                    &mut self,
                    if replan { "replan" } else { "direction" },
                    Some(d.clone()),
                );
                if by == BY_ORCHESTRATOR {
                    self.review_orc_directions += 1;
                }
                self.review_loop = self.review_loop.as_ref().map(review_loop::after_direction);
                self.review_direction = Some(d.clone());
                self.review_direction_by = Some(by.clone());
                let who = if by == BY_ORCHESTRATOR {
                    "Orchestrator"
                } else {
                    "person"
                };
                let open = if self.review_open.is_empty() {
                    String::new()
                } else {
                    format!(" Open findings: {}.", describe(self.review_open.iter()))
                };
                let then = if replan {
                    " Write new design notes that follow it; keep the red tests.".to_owned()
                } else {
                    FIX_WHOLE_CLASS_NOTE.to_owned()
                };
                self.last_notes = Some(truncate(
                    &format!("The self-review loop was stuck. Direction from the {who}: {d}.{open}{then}"),
                    MAX_NOTES_CHARS,
                ));
                self.pending = None;
                self.stage = if replan { DESIGN.into() } else { GREEN.into() };
                self.is_revision = true;
                self.rerun = Some(Rerun {
                    reason: if replan {
                        "replan_given"
                    } else {
                        "direction_given"
                    }
                    .into(),
                    of: Some(SELF_REVIEW.into()),
                    attempt: 0,
                });
                return self;
            }
            CHOICE_KNOWN_ISSUE => (CHOICE_KNOWN_ISSUE, review_loop::WHEN_BACKLOG),
            CHOICE_KNOWN_ISSUE_FIX_NEXT => (CHOICE_KNOWN_ISSUE, review_loop::WHEN_FIX_NEXT),
            CHOICE_TECH_DEBT => (CHOICE_TECH_DEBT, review_loop::WHEN_BACKLOG),
            CHOICE_TECH_DEBT_FIX_NEXT => (CHOICE_TECH_DEBT, review_loop::WHEN_FIX_NEXT),
            CHOICE_ABORT => {
                resolved(&mut self, "cancel", None);
                return self.terminal(HALT, "stopped", "Stopped by the person.");
            }
            other => {
                self.pending = None;
                let why = if other.is_empty() {
                    "No option was chosen. ".to_owned()
                } else {
                    format!("\"{}\" is not one of the options. ", truncate(other, 40))
                };
                return self.review_decision_wait(code, &why);
            }
        };
        let assessed = self.review_assessment();
        let (recommended, recommended_when) = self.review_recommendation();
        resolved(&mut self, kind, None);
        let findings = self.review_open.clone();
        self.review_decision = Some(ReviewDecision {
            deferred_as: kind.into(),
            fix_when: when.into(),
            deferred_by: by.clone(),
            priority: review_loop::priority(assessed.as_deref()).map(str::to_owned),
            on: code.into(),
            reason: text,
            findings: findings.clone(),
            assessment: assessed
                .unwrap_or_default()
                .into_iter()
                .map(|(id, assessment)| Rated { id, assessment })
                .collect(),
            recommended: recommended.into(),
            recommended_when: recommended_when.into(),
        });
        let mut notes = findings;
        notes.append(&mut self.review_notes);
        self.review_notes = notes;
        self.pending = None;
        let queued = if when == review_loop::WHEN_FIX_NEXT {
            "fix queued next"
        } else {
            "backlog"
        };
        let message = if kind == CHOICE_KNOWN_ISSUE {
            format!("Done with a known issue ({queued}): the open self-review findings are recorded as an accepted limitation.")
        } else {
            format!("Done, deferred as tech debt ({queued}): the open self-review findings are recorded with a suggested fix.")
        };
        self.terminal(COMPLETE, "completed", &message)
    }

    /// The self-review passes with `notes` kept for the parent and the PR. A listed rejection
    /// reaches here before any evidence check: it must still show evidence for its checklist
    /// (a failed item is allowed, the finding list says what failed), and its checks and
    /// documents are merged now.
    fn complete_self_review(mut self, receipt: &StepReceipt, notes: Vec<ReviewIssue>) -> State {
        if Self::is_listed_rejection(receipt) {
            let gaps = evidence_gaps_for_mode(
                SELF_REVIEW,
                self.single_session,
                self.direct_fix_reason.is_some(),
                receipt.coding.as_ref(),
                false,
            );
            if !gaps.is_empty() {
                // As at any attempt missing evidence: only an edit this attempt left standing.
                self.unreasoned_red_tests_sha256 =
                    self.standing_red_edit(SELF_REVIEW, Some(receipt));
                if self.unreasoned_red_tests_sha256.is_some() {
                    self.red_edit_missing =
                        Some(format!("The evidence is missing for: {}.", gaps.join(", ")));
                }
                return self.evidence_missing(SELF_REVIEW, gaps);
            }
            self.merge_checks(SELF_REVIEW, receipt.coding.as_ref());
            self.merge_documents(receipt);
        }
        let message = if notes.is_empty() {
            "The change is tested and reviewed."
        } else {
            "The change is tested and reviewed; the self-review findings that do not block are noted."
        };
        self.review_notes = notes;
        self.terminal(COMPLETE, "completed", message)
    }

    /// The review of a test change did not accept the proposed edit, and the step that made it
    /// goes again. When the reviewer `rejected` it, the edit is remembered, and restored as any
    /// refused edit is (the Orchestrator may not send the same edit back to the review, see
    /// `red_edit_rejected_before`).
    fn red_review_rejected(mut self, fix_stage: &str, code: &str, rejected: bool) -> State {
        if let Some(sha) = self.proposed_red_tests_sha256.clone().filter(|_| rejected) {
            remember(&mut self.red_edit_rejected, &sha);
            remember(&mut self.red_edit_restored, &sha);
        }
        self.revise(
            RED_REVIEW,
            fix_stage,
            Some(RED_CHANGE_REJECTED_NOTE),
            false,
            code,
        )
    }

    /// A direct fix whose new tests pass on the reviewed revision too runs again once, told
    /// their names. It spends no attempt: the fix itself passed. `None` when there is nothing
    /// to send back, or it was already: a test for something that already worked may be right.
    fn regression_retry(&self, stage: &str, c: &CodingReceipt) -> Option<State> {
        let names = c.passes_on_reviewed.as_deref().filter(|n| !n.is_empty())?;
        if self.direct_fix_reason.is_none() || self.regression_sent_back {
            return None;
        }
        let mut s = self.clone().go(stage);
        s.regression_sent_back = true;
        s.is_revision = true;
        s.last_notes = Some(super::regression_proof::sent_back_note(names));
        s.rerun = Some(Rerun {
            reason: super::regression_proof::PASSES_ON_REVIEWED.into(),
            of: None,
            attempt: 1,
        });
        Some(s)
    }

    fn after_green(mut self) -> State {
        // Past green: a reason kept for tests that never went to the reviewer is spent.
        self.proposed_red_tests_sha256 = None;
        self.proposed_red_change_reason = None;
        let to = if self.refactor_done { VERIFY } else { REFACTOR };
        self.go(to)
    }

    fn go(mut self, stage: &str) -> State {
        self.rerun = None;
        self.unreasoned_red_tests_sha256 = None;
        self.stage = stage.into();
        self.is_revision = false;
        self.answered_result = None;
        self
    }

    /// A step blocked by a program it could not install: the person is asked once; blocked by
    /// a missing program after that answer (whatever it is called), the run escalates instead
    /// of asking again or looping.
    fn missing_tool(mut self, t: &MissingTool) -> State {
        if self.tools.any() {
            let m = missing_tool::still_missing_message(&t.tool);
            return self.terminal(ESCALATE, missing_tool::STILL_MISSING, &m);
        }
        self.tools.ask(t);
        self.is_revision = true;
        self.wait_seq += 1;
        let stage = self.stage.clone();
        self.pending = Some(PendingWait {
            wait_id: format!("wait-{stage}-{}", self.wait_seq),
            kind: "escalation".into(),
            reason_code: MISSING_TOOL.into(),
            question: missing_tool::question(stage_label(&stage, false), t),
            options: missing_tool::options(t),
            questions: Vec::new(),
            action_key: None,
            assumed: false,
            assumption_reason: None,
            expires_at_ms: 0,
        });
        self
    }

    /// Green's two counts start again (an answer to a wait, a debug round).
    fn restart_counts(&mut self) {
        self.measured_failures.clear();
        self.failed_check_items.clear();
        self.refusals.clear();
    }

    /// What a verify receipt reports failed: the checklist items other than lint that did (a
    /// measured failure), and whether lint did with nothing else failing (Tamma's own lint run
    /// included). Neither at any other stage.
    fn verify_failed_checks(stage: &str, receipt: Option<&StepReceipt>) -> (Vec<String>, bool) {
        let Some(r) = receipt.filter(|_| stage == VERIFY) else {
            return (Vec::new(), false);
        };
        let refused: &[String] = r
            .coding
            .as_ref()
            .and_then(|c| c.na_refused.as_deref())
            .unwrap_or_default();
        let failed: Vec<&str> = r
            .coding
            .as_ref()
            .and_then(|c| c.checks.as_ref())
            .into_iter()
            .flatten()
            .filter(|c| c.status == "failed")
            // An `n/a` Tamma did not accept is a refusal of the claim: the evidence rule sends
            // verify back for it, never a measured failure.
            .filter(|c| !refused.contains(&c.id))
            .map(|c| c.id.as_str())
            .collect();
        let other: Vec<String> = failed
            .iter()
            .filter(|id| **id != "lint")
            .map(|id| (*id).to_owned())
            .collect();
        let lint = other.is_empty() && (failed.contains(&"lint") || r.lint_passed == Some(false));
        (other, lint)
    }

    /// A step reported it is blocked (by no program to install and no edit of the red tests):
    /// the person is asked at once how to go on, no attempt counted. Blocked again after their
    /// answer, they are asked again, as the same result after an answer.
    fn blocked_wait(mut self) -> State {
        let stage = self.stage.clone();
        if self.answered_result.as_deref() == Some(BLOCKED) {
            self.blocked_asked = true;
            return self.same_after_answer_wait(&stage);
        }
        self.wait_seq += 1;
        self.is_revision = true;
        self.blocked_asked = true;
        self.pending = Some(PendingWait {
            wait_id: format!("wait-{stage}-{}", self.wait_seq),
            kind: "escalation".into(),
            reason_code: super::debug::REPEATING.into(),
            question: format!("{}: the step reported it is blocked. Tamma stopped instead of trying again the same way. Tell it what to change and it tries again, or stop.", stage_label(&stage, false)),
            options: vec![
                WaitChoice::new(CHOICE_MORE_INFO, "Try again with my guidance"),
                WaitChoice::new(CHOICE_ABORT, "Stop"),
            ],
            questions: Vec::new(),
            action_key: None,
            assumed: false,
            assumption_reason: None,
            expires_at_ms: 0,
        });
        self
    }

    /// The very result the person answered came back right after their answer: they are asked
    /// again at once (tamma #873's `same_result_after_answer`), no attempt spent, and the run
    /// goes on from their next answer; it never ends the run. With an unexplained edit of the
    /// red tests standing, that edit's own card is asked again instead.
    fn same_after_answer_wait(mut self, from: &str) -> State {
        if self.unreasoned_red_tests_sha256.is_some() {
            return self.red_edit_wait("The same result again after the answer. ");
        }
        self.wait_seq += 1;
        self.is_revision = true;
        let stage = self.stage.clone();
        self.pending = Some(PendingWait {
            wait_id: format!("wait-{stage}-{}", self.wait_seq),
            kind: "escalation".into(),
            reason_code: missing_tool::SAME_AFTER_ANSWER.into(),
            question: format!("{}: the same result again right after your answer. Tamma did not try the same way again. Tell it what to change and it tries again, or stop.", stage_label(from, false)),
            options: vec![
                WaitChoice::new(CHOICE_MORE_INFO, "Try again with my guidance"),
                WaitChoice::new(CHOICE_ABORT, "Stop"),
            ],
            questions: Vec::new(),
            action_key: None,
            assumed: false,
            assumption_reason: None,
            expires_at_ms: 0,
        });
        self
    }

    fn budget_key(stage: &str) -> &str {
        match stage {
            SESSION | VERIFY | RED_REVIEW => GREEN,
            s => s,
        }
    }

    /// The receipt left checklist items without evidence: the stage runs again.
    fn evidence_missing(mut self, stage: &str, gaps: Vec<String>) -> State {
        let note = format!("The receipt is missing evidence for: {}. Report each checklist item with the commands run and a summary of their output.", gaps.join(", "));
        self.last_gaps = gaps;
        self.revise(stage, stage, Some(&note), true, "evidence_missing")
    }

    /// Spends one attempt of `from`'s budget, failed for `code`, and goes to `to` as a
    /// revision. On green's budget a measured failure counts toward debugging and any other
    /// result but a stopped turn is a refusal with its own count; elsewhere a wave of
    /// attempts asks the person when it got one result throughout.
    fn revise(
        mut self,
        from: &str,
        to: &str,
        note: Option<&str>,
        keep_proposal: bool,
        code: &str,
    ) -> State {
        let key = Self::budget_key(from).to_owned();
        // On green's budget what Tamma measured names the result, whatever the reply said (a
        // failed or revised reply, or one missing evidence, whose tests Tamma saw fail is a
        // failing run; a blocked one never comes here), and a failure Tamma did not see is no
        // measurement. A turn stopped before it finished is neither.
        let measured = std::mem::take(&mut self.measured_failure).filter(|_| key == GREEN);
        let given = code;
        let code = match (code, measured) {
            (TURN_STOPPED, _) => TURN_STOPPED,
            (_, Some(m)) => m,
            (TESTS_NOT_PASSING, None) if key == GREEN => "needs_revision",
            (c, None) => c,
        };
        let measured = measured.filter(|_| code != TURN_STOPPED);
        // Only an attempt refused for this very edit leaves something to approve, or a failed,
        // revised or unevidenced one that left it standing (`advance_inner` sets it for those).
        // A code this function renamed (a failure Tamma did not see is a revision) was not the
        // one the hash was set for.
        if code != given
            || !matches!(
                code,
                RED_TESTS_EDITED | "step_failed" | "needs_revision" | "evidence_missing"
            )
        {
            self.unreasoned_red_tests_sha256 = None;
        }
        if self.unreasoned_red_tests_sha256.is_none() {
            self.red_edit_missing = None;
        }
        // A verify or review failure spends green's budget: its code says which stage it was.
        let recorded = if from == key {
            code.to_owned()
        } else {
            format!("{from}:{code}")
        };
        // The person answered this very result: trying the same way again would loop, so they
        // are asked again at once, no attempt spent (tamma #873).
        if self.answered_result.as_deref() == Some(recorded.as_str()) {
            self.stage = to.into();
            return self.same_after_answer_wait(from);
        }
        let used = self.attempts.get(&key).copied().unwrap_or(0) + 1;
        self.attempts.insert(key.clone(), used);
        self.rerun = Some(Rerun {
            reason: code.to_owned(),
            of: (from != to).then(|| from.to_owned()),
            attempt: used,
        });
        self.answered_result = None;
        if key == GREEN {
            if measured.is_some() {
                let items = std::mem::take(&mut self.failed_items);
                self.failed_check_items.push(items);
                self.measured_failures.push(recorded.clone());
            } else if code != TURN_STOPPED {
                self.refusals.push(recorded.clone());
            }
        }
        self.failures.entry(key.clone()).or_default().push(recorded);
        if let Some(n) = note {
            self.last_notes = Some(n.to_owned());
        }
        if !keep_proposal {
            self.proposed_red_tests_sha256 = None;
            self.proposed_red_change_reason = None;
        }
        if key == GREEN {
            self.stage = to.into();
            self.is_revision = true;
            let max = self.max_green_attempts as usize;
            // Only Tamma's own failing runs start debugging, and only a budget of them:
            // refusals in between spend no part of it.
            if measured.is_some() {
                if self.measured_failures.len() >= max {
                    return self.debug_handoff();
                }
                return self;
            }
            // Refusals have their own count of the same size: spent, the person decides,
            // never debugging. The tests passed and only the edit of the red tests stood in
            // the way: a decision on the edit.
            if self.refusals.len() >= max {
                if self.unreasoned_red_tests_sha256.is_some() {
                    return self.red_edit_wait("");
                }
                return self.refusals_wait(from);
            }
            return self;
        }
        if used >= STAGE_ATTEMPTS {
            // The same result at every attempt of the wave: another wave would get it again.
            // A failed reply and a turn error are results (`step_failed`); only a turn stopped
            // before it finished is not, and keeps going (bounded by `MAX_STEPS`).
            let codes = self.failures.get(&key).cloned().unwrap_or_default();
            if codes.len() >= super::debug::MAX_SAME_RESULTS as usize
                && codes.iter().all(|c| *c == codes[0])
                && !codes[0].ends_with(TURN_STOPPED)
            {
                self.stage = to.into();
                self.is_revision = true;
                return self.repeating_wait(from, &codes[0], used);
            }
            // Wave boundary: reset the per-stage attempt counter and keep working with a
            // reflection note instead of terminating unfinished work.
            let reflection = format!(
                "The {from} stage did not succeed after {used} attempts{}. Re-examine the failure cause and try a fresh approach.",
                self.failures_of(&key)
            );
            self.attempts.insert(key.clone(), 0);
            self.failures.remove(&key);
            self.last_notes = Some(match self.last_notes.take() {
                Some(prev) if !prev.trim().is_empty() => {
                    truncate(&format!("{prev}\n{reflection}"), MAX_NOTES_CHARS)
                }
                _ => truncate(&reflection, MAX_NOTES_CHARS),
            });
            self.stage = to.into();
            self.is_revision = true;
            return self;
        }
        self.stage = to.into();
        self.is_revision = true;
        self
    }

    /// Green's budget of measured failures is spent (the last attempt one of them, so there is
    /// a failure to reproduce): debugging, unless the run already spent its debug rounds or the
    /// last round was for this same failure (debugging it again would loop).
    fn debug_handoff(mut self) -> State {
        let failure = self.dominant_green_failure();
        if self.debug_rounds >= MAX_DEBUG_ROUNDS {
            let m = format!(
                "{} The run already had {} debug rounds; Tamma stopped instead of debugging again.",
                self.measured_failures_text(),
                self.debug_rounds
            );
            return self.terminal(ESCALATE, DEBUG_ROUNDS_SPENT, &m);
        }
        if self.debug_rounds > 0 && failure.is_some() && failure == self.last_debug_failure {
            let m = format!(
                "{} The last debug round was for this same failure ({}); Tamma stopped instead of debugging it again.",
                self.measured_failures_text(),
                failure.as_deref().unwrap_or_default()
            );
            return self.terminal(ESCALATE, REPEATING_DEBUG_HANDOFF, &m);
        }
        self.last_debug_failure = failure;
        self.needs_debug_wait("")
    }

    /// The edit of the red tests a green or session attempt left standing: Tamma's run of the
    /// tests passed with it, it differs from the red tests the run is held to, and no reason
    /// came with it. `None` at any other stage.
    fn standing_red_edit(&self, stage: &str, receipt: Option<&StepReceipt>) -> Option<String> {
        let r = receipt?;
        if r.tests_passed != Some(true) {
            return None;
        }
        let c = r.coding.as_ref()?;
        let (sha, accepted) = match stage {
            // Only a red Tamma judged holds the run: an unjudged one is no record to edit.
            SESSION => (
                c.head_red_tests_sha256.as_ref()?,
                self.red_tests_sha256.as_ref()?,
            ),
            GREEN => (
                c.red_tests_sha256.as_ref()?,
                self.red_tests_sha256.as_ref()?,
            ),
            _ => return None,
        };
        let reasoned = c
            .red_change_reason
            .as_deref()
            .is_some_and(|r| !r.trim().is_empty())
            || self.proposed_red_tests_sha256.as_ref() == Some(sha);
        (sha != accepted && !reasoned).then(|| sha.clone())
    }

    /// The failure most of green's measured failures ended with (the latest on a tie), without
    /// the stage that sent green back (`verify:tests_not_passing` is `tests_not_passing`). A
    /// refusal is never one of them.
    fn dominant_green_failure(&self) -> Option<String> {
        let bare = |c: &str| -> String { c.split_once(':').map_or(c, |(_, c)| c).to_owned() };
        let codes: Vec<String> = self.measured_failures.iter().map(|c| bare(c)).collect();
        let count = |c: &String| codes.iter().filter(|x| *x == c).count();
        let top = codes.iter().map(count).max()?;
        codes.iter().rev().find(|c| count(c) == top).cloned()
    }

    /// Why each attempt of a budget failed, in order: "attempt 1: evidence_missing; …".
    /// Empty when no code was kept; numbered from the budget's spent attempts, so a run
    /// that recorded codes only for its later attempts names them by their own numbers.
    fn failures_of(&self, key: &str) -> String {
        let codes = self
            .failures
            .get(key)
            .map(Vec::as_slice)
            .unwrap_or_default();
        if codes.is_empty() {
            return String::new();
        }
        let used = self.attempts.get(key).copied().unwrap_or(0) as usize;
        let first = used.saturating_sub(codes.len()) + 1;
        let list = codes
            .iter()
            .enumerate()
            .map(|(i, code)| format!("attempt {}: {code}", first + i))
            .collect::<Vec<_>>()
            .join("; ");
        format!(" ({list})")
    }

    fn needs_debug_wait(mut self, prefix: &str) -> State {
        self.wait_seq += 1;
        self.stage = if self.single_session { SESSION } else { GREEN }.into();
        // `0` means no deadline (consistent with server `await_human` contract).
        let expires_at_ms = 0;
        self.pending = Some(PendingWait {
            wait_id: format!("wait-{GREEN}-{}", self.wait_seq),
            kind: "escalation".into(),
            reason_code: NEEDS_DEBUG.into(),
            question: format!(
                "{prefix}{} Debug it and retry with the root cause, or stop?",
                self.measured_failures_text()
            ),
            options: vec![
                WaitChoice::new(CHOICE_RETRY, "Retry with the root cause"),
                WaitChoice::new(CHOICE_ABORT, "Stop the run"),
            ],
            questions: Vec::new(),
            action_key: None,
            assumed: false,
            assumption_reason: None,
            expires_at_ms,
        });
        self
    }

    /// Green spent its budget and its last attempt passed the tests but edited the frozen red
    /// tests without a reason: the edit is decided, by the Orchestrator when it has the
    /// authority, else the person (the driver holds the wait for it, as a stuck review's). The
    /// tests are restored and coding tries again, or the edit is approved as an approving red
    /// review would. `prefix` says why it is asked again, when it is.
    fn red_edit_wait(mut self, prefix: &str) -> State {
        self.wait_seq += 1;
        self.stage = if self.single_session { SESSION } else { GREEN }.into();
        self.is_revision = true;
        let failures = self.green_failures_text();
        let sep = if failures.is_empty() { "" } else { " " };
        let question = format!(
            "{prefix}{failures}{sep}The last attempt passed the tests but changed the failing tests written first, which are frozen, without saying why. Restore them and try again with a direction, or approve the change with its reason for the review of a test change to judge?"
        );
        self.pending = Some(PendingWait {
            wait_id: format!("wait-{GREEN}-{}", self.wait_seq),
            kind: "escalation".into(),
            reason_code: RED_TESTS_EDITED.into(),
            question: truncate(&question, 4_000),
            options: vec![
                WaitChoice::new(CHOICE_RESTORE_RED_TESTS, "Restore the tests and try again"),
                WaitChoice::new(CHOICE_APPROVE_RED_EDIT, "Approve the change to the tests"),
                WaitChoice::new(CHOICE_ABORT, "Stop the run"),
            ],
            questions: Vec::new(),
            action_key: None,
            assumed: false,
            assumption_reason: None,
            expires_at_ms: 0,
        });
        self
    }

    /// The last attempt made an edit already restored before: restoring it again is no
    /// progress.
    fn red_edit_repeats(&self) -> bool {
        self.unreasoned_red_tests_sha256
            .as_ref()
            .is_some_and(|sha| self.red_edit_restored.contains(sha))
    }

    /// The review of a test change rejected the last attempt's edit before: approving it again
    /// would only send it back to that review.
    fn red_edit_rejected_before(&self) -> bool {
        self.unreasoned_red_tests_sha256
            .as_ref()
            .is_some_and(|sha| self.red_edit_rejected.contains(sha))
    }

    /// Whether the Orchestrator can do anything with this red-edit decision: restore an edit
    /// not restored before, or approve one the review has not rejected (`approvable`: the wait
    /// still offers approval). If not, the card goes straight to the person.
    pub fn orchestrator_can_settle_red_edit(&self, approvable: bool) -> bool {
        !self.red_edit_repeats() || (approvable && !self.red_edit_rejected_before())
    }

    /// The Orchestrator's answer to a red-edit decision, checked against its authority (as a
    /// stuck review's): a person-only cancel; a direction or a reason as its note; no restore of
    /// an edit restored before. `Err` says why, in words for its next turn.
    pub fn orchestrator_may_decide_red_edit(
        &self,
        choice: &str,
        note: Option<&str>,
    ) -> Result<(), String> {
        let note = note.map(str::trim).filter(|n| !n.is_empty());
        match choice {
            CHOICE_ABORT => Err("Only the person can cancel the run: give it to them with workflow.ask_person.".into()),
            CHOICE_RESTORE_RED_TESTS | CHOICE_APPROVE_RED_EDIT if note.is_none() => Err(
                "Give your direction (restore) or the reason the change is right (approve) as the note.".into(),
            ),
            CHOICE_RESTORE_RED_TESTS if self.red_edit_repeats() => Err(
                "The tests were restored from this same change before, and the attempts made it again: approve the change (if it is right) or give it to the person with workflow.ask_person.".into(),
            ),
            CHOICE_APPROVE_RED_EDIT if self.red_edit_rejected_before() => Err(
                "The review of a test change rejected this same change before: restore the tests (if you have not already) or give it to the person with workflow.ask_person.".into(),
            ),
            CHOICE_RESTORE_RED_TESTS | CHOICE_APPROVE_RED_EDIT => Ok(()),
            _ => Err(RED_EDIT_CHOICES.into()),
        }
    }

    /// The answer to a [`RED_TESTS_EDITED`] decision. Restore: green (or the session) runs
    /// again with a fresh budget, the tests put back by Tamma first, told the direction.
    /// Approve: the edit goes to the review of a test change with the reason, as an edit that
    /// came with one does; accepted, the run is held to it, rejected, green goes again. A
    /// reason-less approval, a typo or an empty answer asks again.
    fn apply_red_edit_decision(mut self, choice: &str, answer: Option<&str>) -> State {
        let by = self
            .review_answer_by
            .take()
            .unwrap_or_else(|| BY_PERSON.into());
        let text = answer
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .map(|a| truncate(a, MAX_NOTES_CHARS));
        let who = if by == BY_ORCHESTRATOR {
            "Orchestrator"
        } else {
            "person"
        };
        match choice {
            CHOICE_RESTORE_RED_TESTS => {
                if let Some(sha) = self.unreasoned_red_tests_sha256.take() {
                    remember(&mut self.red_edit_restored, &sha);
                }
                self.red_edit_resolutions.push(RedEditResolution {
                    decision: CHOICE_RESTORE_RED_TESTS.into(),
                    by: by.clone(),
                    note: text.clone(),
                });
                let mut n = format!("The {who} decided that the failing tests written first stay as red wrote them: Tamma restores them before this attempt. Make them pass by changing the code; do not edit them.");
                if let Some(d) = &text {
                    n.push_str(&format!(" Direction from the {who}: {d}"));
                }
                self.last_notes = Some(truncate(&n, MAX_NOTES_CHARS));
                self.attempts.insert(GREEN.into(), 0);
                self.failures.remove(GREEN);
                // The decision settles the refusals; the failing runs Tamma measured stand.
                self.refusals.clear();
                self.red_edit_missing = None;
                // The result answered: an unexplained edit of the red tests right after the
                // restore is the same result again, asked at once (tamma #873). It is recorded
                // as the attempt after the restore records it: a session attempt spends green's
                // budget under its own stage's name.
                self.answered_result = Some(if self.single_session {
                    format!("{SESSION}:{RED_TESTS_EDITED}")
                } else {
                    RED_TESTS_EDITED.into()
                });
                self.stage = if self.single_session { SESSION } else { GREEN }.into();
                self.is_revision = true;
                self.rerun = Some(Rerun {
                    reason: "red_tests_restored".into(),
                    of: None,
                    attempt: 0,
                });
                self
            }
            CHOICE_APPROVE_RED_EDIT => {
                let (Some(sha), Some(reason)) = (self.unreasoned_red_tests_sha256.clone(), text)
                else {
                    return self
                        .red_edit_wait("Approving the change needs its reason as the answer. ");
                };
                self.red_edit_resolutions.push(RedEditResolution {
                    decision: CHOICE_APPROVE_RED_EDIT.into(),
                    by,
                    note: Some(reason.clone()),
                });
                self.proposed_red_tests_sha256 = Some(sha);
                self.proposed_red_change_reason = Some(format!("{reason} (approved by the {who})"));
                // A rejected review sends green back on a fresh budget, never to debugging.
                self.attempts.insert(GREEN.into(), 0);
                self.failures.remove(GREEN);
                // Approving accepts the change: it clears the refusals and leaves the failing
                // runs Tamma measured (tamma #876).
                self.refusals.clear();
                self.is_revision = false;
                self.go(RED_REVIEW)
            }
            CHOICE_ABORT => self.terminal(HALT, "stopped", "Stopped by the person."),
            other => {
                let why = if other.is_empty() {
                    "No option was chosen. ".to_owned()
                } else {
                    format!(
                        "\"{}\" is not one of the options: this card decides the change to the failing tests written first. Restore them, approve the change, or stop. ",
                        truncate(other, 40)
                    )
                };
                self.red_edit_wait(&why)
            }
        }
    }

    /// What happened at the attempts that spent green's budget, from their recorded codes: it
    /// says the tests failed only for attempts whose tests Tamma ran and saw fail, and that it
    /// could not run them when it could not. The test results themselves are added by the
    /// driver from its own runs.
    pub fn green_failures_text(&self) -> String {
        let codes = self.failures.get(GREEN).cloned().unwrap_or_default();
        // Asked at once (a blocked step): no attempt to name.
        if codes.is_empty() {
            return String::new();
        }
        if codes
            .iter()
            .all(|c| c == "tests_not_passing" || c.ends_with(":tests_not_passing"))
        {
            return format!("The change failed its tests {} times.", codes.len());
        }
        let mut grouped: Vec<(String, usize)> = Vec::new();
        for code in &codes {
            let text = self.failure_text(code);
            match grouped.iter_mut().find(|(t, _)| *t == text) {
                Some((_, n)) => *n += 1,
                None => grouped.push((text, 1)),
            }
        }
        let parts: Vec<String> = grouped
            .into_iter()
            .map(|(t, n)| {
                if n == 1 {
                    t
                } else {
                    format!("{t} ({n} times)")
                }
            })
            .collect();
        format!(
            "The change did not get through {} attempts: {}.",
            codes.len(),
            parts.join("; ")
        )
    }

    /// What a debug hand-off is told failed: only Tamma's own failing runs of the tests, where
    /// they failed, never a refusal.
    pub fn measured_failures_text(&self) -> String {
        let n = self.measured_failures.len();
        let mut places: Vec<(String, usize)> = Vec::new();
        for code in &self.measured_failures {
            let text = self.failure_text(code);
            match places.iter_mut().find(|(t, _)| *t == text) {
                Some((_, k)) => *k += 1,
                None => places.push((text, 1)),
            }
        }
        let places: Vec<String> = places
            .into_iter()
            .map(|(t, k)| {
                if k == 1 {
                    t
                } else {
                    format!("{t} ({k} times)")
                }
            })
            .collect();
        // A verify's failed check is its report, not a run of Tamma's.
        let tests_only = self
            .measured_failures
            .iter()
            .all(|c| c.ends_with(TESTS_NOT_PASSING));
        let (what, whose) = if tests_only {
            ("its tests", " in Tamma's own runs")
        } else {
            ("its checks", "")
        };
        format!(
            "The change failed {what} {n} time{}{whose}: {}.",
            if n == 1 { "" } else { "s" },
            places.join("; ")
        )
    }

    /// Tamma's own record of each measured failure, numbered, with what Tamma ran: what a debug
    /// hand-off carries so that nobody asks the person for it. Refusals are not in it.
    pub fn measured_record(&self) -> Vec<String> {
        self.measured_failures
            .iter()
            .enumerate()
            .map(|(i, code)| {
                if !code.ends_with(VERIFY_CHECK_FAILED) {
                    return format!(
                        "Failing run {}: {}. {MEASURED_RULE}",
                        i + 1,
                        self.failure_text(code)
                    );
                }
                let items = self.failed_check_items[i].join(", ");
                format!(
                    "Failing run {}: {} ({items}). {CHECK_FAILED_RULE}",
                    i + 1,
                    self.failure_text(code)
                )
            })
            .collect()
    }

    fn failure_text(&self, code: &str) -> String {
        let (stage, code) = code.split_once(':').unwrap_or((GREEN, code));
        let place = match stage {
            SESSION => "the coding session",
            VERIFY => "verification",
            SELF_REVIEW => "the self-review",
            RED_REVIEW => "the review of the test change",
            REFACTOR => "the refactor",
            RED => "the failing tests",
            DESIGN => "the design notes",
            _ => "the change",
        };
        match code {
            TESTS_NOT_RUN => "Tamma could not run the tests".to_owned(),
            "tests_not_passing" => format!("the tests failed at {place}"),
            "evidence_missing" if !self.last_gaps.is_empty() => format!(
                "{place} did not show evidence for {}",
                self.last_gaps.join(", ")
            ),
            "evidence_missing" => format!("{place} did not show its evidence"),
            VERIFY_CHECK_FAILED => format!("{place} reported a check failed"),
            LINT_FAILED => format!("lint failed at {place}"),
            "review_not_approved" => format!("{place} found more to fix"),
            "red_change_rejected" => "the change to the failing tests was rejected".to_owned(),
            "red_tests_edited" => "the failing tests were edited".to_owned(),
            "red_hash_missing" => "the failing tests could not be checked".to_owned(),
            "no_tests_to_keep" => "the project had no test file to keep unchanged".to_owned(),
            "wrong_fail_reason" => {
                "the new tests were not accepted as failing for the missing behaviour".to_owned()
            }
            "tests_already_pass" => "some of the new tests already passed".to_owned(),
            "no_run_evidence" => "the reply did not show a test run".to_owned(),
            "no_new_tests" => "the test run had no new tests".to_owned(),
            "no_evidence" => "there was no changed test file or test report to check".to_owned(),
            "receipt_unreadable" => format!("the reply at {place} could not be read"),
            "step_failed" => format!(
                "{place} failed: the agent reported it failed, or its turn ended with an error"
            ),
            TURN_STOPPED => format!("the turn at {place} was stopped before it finished"),
            _ => format!("{place} failed ({code})"),
        }
    }

    /// Waits for the person after a wave of attempts at `from` that all got the same result.
    fn repeating_wait(mut self, from: &str, code: &str, used: u32) -> State {
        self.wait_seq += 1;
        let stage = self.stage.clone();
        let what = self.failure_text(&if from == Self::budget_key(from) {
            format!("{from}:{code}")
        } else {
            code.to_owned()
        });
        self.pending = Some(PendingWait {
            wait_id: format!("wait-{stage}-{}", self.wait_seq),
            kind: "escalation".into(),
            reason_code: super::debug::REPEATING.into(),
            question: format!("{}: the same result {used} times in a row ({what}). Tamma stopped instead of trying again the same way. Tell it what to change and it tries again, or stop.", stage_label(from, false)),
            options: vec![
                WaitChoice::new(CHOICE_MORE_INFO, "Try again with my guidance"),
                WaitChoice::new(CHOICE_ABORT, "Stop"),
            ],
            questions: Vec::new(),
            action_key: None,
            assumed: false,
            assumption_reason: None,
            expires_at_ms: 0,
        });
        self
    }

    /// Waits for the person after green's count of refusals is spent, whatever mix of them
    /// ([`RETRIES_EXHAUSTED`]): the same refusal throughout is named once, a mix names each.
    fn refusals_wait(mut self, from: &str) -> State {
        let n = self.refusals.len();
        let mut grouped: Vec<(String, usize)> = Vec::new();
        for code in &self.refusals {
            let text = self.failure_text(code);
            match grouped.iter_mut().find(|(t, _)| *t == text) {
                Some((_, k)) => *k += 1,
                None => grouped.push((text, 1)),
            }
        }
        let what = match grouped.as_slice() {
            [(one, _)] => format!("the same refusal {n} times in a row ({one})"),
            _ => {
                let list = grouped
                    .into_iter()
                    .map(|(t, k)| {
                        if k == 1 {
                            t
                        } else {
                            format!("{t} ({k} times)")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("; ");
                format!("{n} refused attempts ({list})")
            }
        };
        self.wait_seq += 1;
        let stage = self.stage.clone();
        self.pending = Some(PendingWait {
            wait_id: format!("wait-{stage}-{}", self.wait_seq),
            kind: "escalation".into(),
            reason_code: RETRIES_EXHAUSTED.into(),
            question: truncate(&format!("{}: Tamma got {what}. A refusal is no failure to debug; Tamma stopped instead of trying again the same way. Tell it what to change and it tries again, or stop.", stage_label(from, false)), 4_000),
            options: vec![
                WaitChoice::new(CHOICE_MORE_INFO, "Try again with my guidance"),
                WaitChoice::new(CHOICE_ABORT, "Stop"),
            ],
            questions: Vec::new(),
            action_key: None,
            assumed: false,
            assumption_reason: None,
            expires_at_ms: 0,
        });
        self
    }

    /// Waits for the person after [`MAX_STEPS`] steps without finishing.
    fn step_limit_wait(mut self) -> State {
        self.wait_seq += 1;
        let stage = self.stage.clone();
        let steps = self.spent().saturating_sub(self.steps_base);
        let minutes = self.work_ms.saturating_sub(self.work_base_ms) / 60_000;
        let debug = if self.debug_steps > 0 {
            ", its debug runs included"
        } else {
            ""
        };
        self.pending = Some(PendingWait {
            wait_id: format!("wait-{stage}-{}", self.wait_seq),
            kind: "escalation".into(),
            reason_code: super::debug::REPEATING.into(),
            question: format!("{}: the run took {steps} steps without finishing ({minutes} minutes of work{debug}). Tamma stopped instead of going on the same way. Tell it what to change and it tries again, or stop.", stage_label(&stage, false)),
            options: vec![
                WaitChoice::new(CHOICE_MORE_INFO, "Try again with my guidance"),
                WaitChoice::new(CHOICE_ABORT, "Stop"),
            ],
            questions: Vec::new(),
            action_key: None,
            assumed: false,
            assumption_reason: None,
            expires_at_ms: 0,
        });
        self
    }

    fn retry_green_with_root_cause(mut self, note: String) -> State {
        self.rerun = Some(Rerun {
            reason: "root_cause_given".into(),
            of: None,
            attempt: self.attempts.get(GREEN).copied().unwrap_or(0),
        });
        self.stage = if self.single_session { SESSION } else { GREEN }.into();
        self.is_revision = true;
        self.last_notes = Some(note);
        self.debug_rounds += 1;
        self.attempts.insert(GREEN.into(), 0);
        self.failures.remove(GREEN);
        self.restart_counts();
        self
    }

    fn merge_checks(&mut self, stage: &str, coding: Option<&CodingReceipt>) {
        let required =
            required_checks_for_mode(stage, self.single_session, self.direct_fix_reason.is_some());
        let mut reported: Vec<CheckState> = Vec::new();
        for c in coding.and_then(|c| c.checks.clone()).unwrap_or_default() {
            if !required.contains(&c.id.as_str()) {
                continue;
            }
            reported.retain(|x| x.id != c.id);
            reported.push(CheckState {
                stage_id: stage.into(),
                id: c.id,
                status: c.status,
            });
        }
        self.checks.retain(|c| c.stage_id != stage);
        self.checks.extend(reported);
    }

    fn merge_documents(&mut self, receipt: &StepReceipt) {
        for d in &receipt.documents {
            self.documents.retain(|x| x.kind != d.kind);
            self.documents.push(d.clone());
        }
    }

    fn terminal(mut self, stage: &str, reason: &str, message: &str) -> State {
        self.last_stage = Some(std::mem::replace(&mut self.stage, stage.into()));
        self.reason_code = Some(reason.into());
        self.message = Some(message.into());
        self.pending = None;
        self
    }

    /// The step brief: the prompt, the goal, the checklist and any revision notes. The task's
    /// text is not in it (the stage runner adds it on this computer).
    pub fn brief(&self) -> String {
        let Some((role, action)) =
            stage_prompt_for(&self.stage, self.is_bug, self.direct_fix_reason.is_some())
        else {
            return String::new();
        };
        let mut b = format!("# Coding: {}\n\nUse the {role} `{action}` prompt. {}\n\nUse the project's own tools and commands (its test runner, logger, tracer, build and linter); this step says what must be true, not which tool to use. Batch independent file reads and edits into parallel tool calls in a single turn rather than emitting one small edit per turn.\n\n", self.stage, self.goal());
        let checks = required_checks_for_mode(
            &self.stage,
            self.single_session,
            self.direct_fix_reason.is_some(),
        );
        b.push_str(&self.report_rules());
        if !checks.is_empty() {
            b.push_str("## Checklist\n\nReport each item in coding.checks as {\"id\", \"status\": \"done\" | \"n/a\" | \"failed\", \"evidence\"}. Keep each `evidence` value to one short line, at most about 15 words: the test file and test name, or the command and its result, not just `passed` (for n/a, the reason). Do not explain the change there. Report every item: one without evidence is sent back.\n\n");
            if checks.iter().any(|id| na_needs_check(id)) {
                b.push_str(NA_RULE);
                b.push_str("\n\n");
            }
            for id in checks {
                let text = match (self.direct_fix_reason.is_some(), self.stage.as_str(), *id) {
                    (true, GREEN | SESSION, "red_tests_pass") => {
                        "all tests (including any tests added or updated for the findings) pass, with the run that shows it"
                    }
                    (true, GREEN | SESSION, "design_followed") => {
                        "the fix addresses the send-back findings and follows the earlier design notes (error handling, logging, observability, data) where present"
                    }
                    _ => check_text(&self.stage, id),
                };
                b.push_str(&format!("- `{id}`: {text}"));
                if must_be_done(&self.stage, id) {
                    b.push_str(" (must be done)");
                }
                b.push('\n');
            }
            b.push('\n');
        }
        for note in self.tools.notes() {
            b.push_str(&format!("{note}\n\n"));
        }
        if self.is_revision {
            let attempt = self
                .attempts
                .get(Self::budget_key(&self.stage))
                .copied()
                .unwrap_or(0)
                .max(1);
            b.push_str(&format!("\n## Revision {attempt}\n\nThe previous attempt was not accepted. Address this before anything else.\n"));
            if let Some(n) = self.last_notes.as_deref().filter(|n| !n.trim().is_empty()) {
                b.push_str(&format!("\n> {}\n", n.replace('\n', "\n> ")));
            }
        }
        b
    }

    /// What the final reply holds. The checks' evidence is only hashed and a one-session run's
    /// `document` is read by the person alone, so both are short. The answers to a review's
    /// findings go in `notes`, the one place they are read from.
    fn report_rules(&self) -> String {
        let mut r = String::new();
        if self.stage == SESSION {
            r.push_str("Keep the final reply short: it is written after the work is done. `document`: at most 6 short lines: decisions the diff does not show and why, and known limits. Tamma and the reviewer read the diff and the test output themselves, so list no files, tests, commands or results there. ");
            r.push_str(if self.direct_fix_reason.is_some() {
                "`notes`: one short line for each finding, `<id> - fixed: <how>` or `<id> - out of scope: <why>`, then only what the next attempt must know. "
            } else {
                "`notes`: only what the next attempt must know. "
            });
        }
        if writes_tests(&self.stage) {
            r.push_str(TEST_GAPS_RULE);
            r.push(' ');
            r.push_str(crate::undecided::REPORT_RULE);
        }
        if r.is_empty() {
            return r;
        }
        format!("## Report\n\n{}\n\n", r.trim_end())
    }

    fn goal(&self) -> String {
        match self.stage.as_str() {
            SESSION if self.direct_fix_reason.is_some() => format!("This is a direct fix round (skipping `design` and `red`) addressing the send-back findings below. Fix the reported issues in the implementation, following the earlier design notes where present, add or change tests as needed to cover the findings without breaking existing tests, refactor for clarity, and check docs/config. {REGRESSION_RULE} Report tests_passed from the full run."),
            SESSION => {
                let mut g = String::from("Complete the task test-first in one session: (1) design — read the surrounding code and conventions and decide error handling, logging, observability and data handling; (2) red — write lean, fast, in-process tests matching the project's existing test style covering every acceptance criterion (named with its criterion's id, e.g. AC-1 → `ac1_…`), edge cases, invalid input, failure paths and logs/traces (test modules, HTTP handlers, Worker fetch/Durable Objects, and UI logic directly via in-process calls or lightweight stubs instead of writing custom headless-browser/CDP harnesses or spawning dev servers such as `wrangler dev` or `vite` inside unit tests), leaving existing passing test assertions unchanged (add new test cases for new or changed behaviour rather than modifying existing tests, since Tamma runs your test diff on top of the unmodified base code to verify red and editing an existing test causes `old_test_broke`). Give every test a plain static string literal title: never `${...}` template interpolation, a loop variable or a computed title, and never an unnamed test, since Tamma tells new tests from old ones by their titles and refuses red when it cannot name a failing test. Run them to confirm each new test except a planned guard fails for missing behaviour (a test the plan's acceptanceTests marks `\"constraint\": true` is a guard: name it exactly as the plan lists it; it passes now and must still pass after the change; any other new test that already passes before the change gets red sent back, so add no extra regression tests that pass now); tests must not read git history (such as `git show`), the network, or files outside the project — verify existing behaviour by running it; do not commit them, or anything later: the run's git folder is read-only to you, and Tamma makes the commits itself; (3) green — implement the task against those design decisions so every test passes without editing the red tests (if a red test is genuinely wrong, explain why in coding.red_change_reason so a reviewer can decide); keep existing UI forms and controls unchanged unless the request asks to modify them (never add unrequested extra inputs to existing forms), and place helper text or dynamic hints outside `<label>` (linked via `aria-describedby`), never nested inside `<label>`; (4) refactor — clean up the code while keeping all tests green and leaving the red tests untouched; (5) docs and config — update docs, comments and config defaults where behaviour or usage changed. Verify via the project's test suite, linter, and fast in-process checks; once the full test suite and linter pass once cleanly and docs/config are updated, finish promptly — do not run repeated multi-iteration test soak loops, launch dev servers (such as `npm start` or `wrangler dev`) for manual loopback smoke checks, leave background servers running, probe external/browser MCP tools (Tamma runs automated visual browser verification right after implement), or reorganize already-passing test helpers. Tamma measures the red tests itself on the base code plus your new test files and measures green on the working tree, so do not compute hashes or report test counts.");
                if self.is_revision_run {
                    g.push_str(" This is a revision: when the findings change no behaviour (naming, comments, structure), add no tests and give the existing tests that cover the change as the acceptance evidence; Tamma then keeps those tests unchanged as it would new red tests.");
                }
                g
            }
            DESIGN => "Write the design notes for this task before any code: read the surrounding code, existing tests for every module you plan to modify, and the project's conventions, then decide the error handling, the logging, the observability and the data handling. Keep all existing behaviour and existing test contracts unchanged unless the request or approved requirements explicitly ask to change them; if the requirements explicitly ask to change an existing behaviour covered by an existing test, record which existing test(s) are superseded and cite the requirement so `red`, `green`, and `red_review` can handle the contract change explicitly. Run no tests here: the red step runs them. Give the notes in full in `document`: Tamma keeps them on this computer and gives them to every later step (red, green, refactor, review). Change no files.".into(),
            RED => {
                let mut g = String::from("Write the failing tests for this task from the design notes: the acceptance tests, the edge cases, invalid input, the failure paths (the error handling actually works) and the logs and traces emitted where the project tests them. Keep existing behaviour and existing passing test assertions unchanged unless the requirements explicitly ask to change them, and leave existing tracked test files untouched during `red` (editing an existing test in `red` breaks it against unmodified base code and causes `old_test_broke`). Never write a new test that contradicts an existing passing test for an unrequested behaviour change. When the requirements explicitly ask to change an existing behaviour covered by an existing test, write the new failing test for the requested behaviour here in `red` (leaving the existing test untouched so it still passes on base code) and update the superseded existing test in `green` with a `red_change_reason` citing that requirement so `red_review` can approve and record it. Run them with the project's own test command and read the output. Name each acceptance test with its criterion's id (AC-1 → `ac1_…`, as the plan's acceptanceTests lists it). Give every test a plain static string literal title: never `${...}` template interpolation, a loop variable or a computed title, and never an unnamed test, since Tamma tells new tests from old ones by their titles and refuses red when it cannot name a failing test. Each new test except a planned guard must fail because the behaviour is missing (an assertion, or code that does not exist yet), not because the test is broken. A test the plan's acceptanceTests marks `\"constraint\": true` is a guard: name it exactly as the plan lists it. It must pass before and after the change. Tests must not read git history (such as `git show`), the network, or files outside the project; verify existing behaviour by running it. Report coding.fail_reason (assertion | missing_code) and the run output as a test_report document; when Tamma runs the project's test command itself, its own run decides both. Tamma counts the tests written and failing from its own run, so do not report counts or tests_passed. Tamma hashes the red test files itself and records the hash, so do not compute or report one.");
                if self.is_revision_run {
                    g.push_str(" This is a revision: when the findings change no behaviour (naming, comments, structure), add no tests and give the existing tests that cover the change as the acceptance evidence; Tamma then keeps those tests unchanged as it would new red tests.");
                }
                g
            }
            GREEN if self.direct_fix_reason.is_some() => format!("This is a direct fix round (skipping `design` and `red`) addressing the send-back findings below. Fix the reported issues in the implementation, following the earlier design notes where present, and add or change tests as needed to cover the findings without breaking existing tests. {REGRESSION_RULE} Report tests_passed from the run."),
            GREEN => "Make the red tests pass by implementing the task against the design notes. Leave the red tests and existing tracked test files unchanged by default: Tamma hashes them after this step and compares the hash with red's, so do not compute or report one. Two reviewer-gated routes exist via coding.red_change_reason → red_review: (1) if a newly written red test is genuinely wrong or conflicts with an existing tracked test because of an unrequested behaviour change, keep the existing tracked test unchanged, fix the conflicting new red test (and implementation) so all tests pass, and explain the conflict in coding.red_change_reason; (2) only when the requirements explicitly ask to change an existing behaviour asserted by an existing tracked test, update that superseded expectation alongside the implementation and cite the specific requirement (e.g. AC-id) in coding.red_change_reason so red_review can approve and record the contract change. Never weaken or change an existing tracked test without an explicit requirement citation. Report tests_passed from the run.".into(),
            RED_REVIEW => format!("The implementation changed guarded test files (sha256 {} → {}) and gave this reason: \"{}\". Review only that change: accept it (review_approved: true) when (1) a newly written red test was wrong or conflicted with an existing tracked test because of an unrequested behaviour change and the updated test still covers the acceptance criteria, OR (2) an existing tracked test's expectation was updated because the requirements explicitly ask for that behaviour change, the reason cites that specific requirement, and no unrelated assertions were weakened. Reject it (review_approved: false) if it weakens acceptance coverage or alters/weakens an existing tracked test without an explicit requirement citation. Change no files.",
                self.red_tests_sha256.as_deref().unwrap_or(""), self.proposed_red_tests_sha256.as_deref().unwrap_or(""), self.proposed_red_change_reason.as_deref().unwrap_or("")),
            REFACTOR if self.direct_fix_reason.is_some() => "Refactor the changed code for clarity without changing behaviour. Keep every test green without weakening tests. Report tests_passed from the full run.".into(),
            REFACTOR => "Refactor the new code for clarity without changing behaviour. Keep every test green and leave the red tests unchanged (Tamma checks their hash itself; do not compute one). Report tests_passed from the full run.".into(),
            VERIFY => "Run the project's own build, full test suite and linter, then run the change itself and check the real output: read the logs it produces, confirm its traces or metrics show up, and read back the data it writes (apply and revert a migration where there is one). Prefer in-process verification (project test runner, in-process scripts, or local browser checks) and shut down any server you started using its own process handle/PID rather than `pkill -f` or external `curl -X POST` probes. If an optional manual probe command is denied while build, tests, and lint pass, use an alternative in-process verification method or explain the limitation clearly instead of reporting `blocked`. Report tests_passed and lint_passed. Change no files.".into(),
            SELF_REVIEW => {
                let mut g = format!("Review the whole change (`git diff base...HEAD`) as its author against the design notes and the checklist. Give the diff summary and the test list in `document`. {SELF_REVIEW_RULES} {SELF_REVIEW_RISK}");
                // The cell's `RecheckOnly`: every blocking id any round raised.
                if let Some(l) = self.review_loop.as_ref().filter(|l| !l.seen_ids.is_empty()) {
                    g.push_str(&format!(" This is a re-check. Re-check every earlier finding ({}) and keep their ids, and review everything the latest fix touched for the same kind of problem. Add a new finding only if it blocks.", l.seen_ids.join(", ")));
                }
                // The cell's `DirectionForReview`.
                if let Some(d) = &self.review_direction {
                    g.push_str(&self.direction_for_review(d));
                }
                g
            }
            _ => String::new(),
        }
    }
}

/// What a direct fix is told of its regression tests: write them, and leave the proof to Tamma.
const REGRESSION_RULE: &str = "For each finding that changes behaviour, add a regression test that fails without the fix and passes with it, with a plain static title. Do not prove the failing half yourself (no copy, checkout or run of the old code), whatever other guidance says: after this step Tamma runs the new tests on the reviewed revision and on your fix, with a short time limit. A new test that passes on the reviewed revision comes back to you once, by name. Tamma reports what it saw, also when it could not run that check and the tests are not proven: say nothing yourself about whether they are proven.";

/// The stages whose turn chooses its tests' data and setup.
pub fn writes_tests(stage: &str) -> bool {
    matches!(stage, SESSION | RED | GREEN)
}

/// Tests written around a known behaviour hide it (#1234), and so does a planned test that is
/// missing: the turn says so and the reviewer judges it (see [`super::test_gaps`]).
const TEST_GAPS_RULE: &str = "`avoided`: did you pick a test's date, size, order or setup so that a behaviour you know of would not get in its way (for example a small file, because the code refuses large ones)? Then one line for each: the behaviour, and which tests avoid it. The reviewer checks that behaviour against the request. It is not for untested cases, nor for a behaviour a test does check. Never drop it to be short; give `[]` when there is none. `tests_not_written`: write every test the plan names. One that is missing all the same is a gap the reviewer judges, and no reason given here excuses it: name it and say why it is missing. Give `[]` when all are written.";

/// Findings as `id (severity, category)`, comma-separated (ids and closed values only).
fn describe<'a>(issues: impl Iterator<Item = &'a ReviewIssue>) -> String {
    issues
        .map(|i| format!("{} ({}, {})", i.id, i.severity, i.category))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The person's choices at a stuck review (the cell's `DesktopLoopSettle.PersonOptions`): continue
/// with a direction, tech debt and known issue (each backlog or fix next), cancel; the
/// recommended group first, its `when` first.
fn person_options(recommended: &str, when: &str) -> Vec<WaitChoice> {
    let next = when == review_loop::WHEN_FIX_NEXT;
    let pair = |backlog: WaitChoice, fix_next: WaitChoice| {
        if next {
            vec![fix_next, backlog]
        } else {
            vec![backlog, fix_next]
        }
    };
    let group = |k: &str| match k {
        review_loop::TECH_DEBT => pair(
            WaitChoice::new(CHOICE_TECH_DEBT, "Done, defer as tech debt (backlog)"),
            WaitChoice::new(
                CHOICE_TECH_DEBT_FIX_NEXT,
                "Done, defer as tech debt and fix it next",
            ),
        ),
        review_loop::KNOWN_ISSUE => pair(
            WaitChoice::new(CHOICE_KNOWN_ISSUE, "Done with a known issue (backlog)"),
            WaitChoice::new(
                CHOICE_KNOWN_ISSUE_FIX_NEXT,
                "Done with a known issue and fix it next",
            ),
        ),
        _ => vec![WaitChoice::new(
            CHOICE_RETRY,
            "Continue with my direction (write it as the answer)",
        )],
    };
    let mut order: Vec<&str> = vec![recommended];
    for k in [
        review_loop::REVISE,
        review_loop::TECH_DEBT,
        review_loop::KNOWN_ISSUE,
    ] {
        if !order.contains(&k) {
            order.push(k);
        }
    }
    let mut options: Vec<WaitChoice> = order.into_iter().flat_map(group).collect();
    options.push(WaitChoice::new(CHOICE_ABORT, "Cancel the run"));
    options
}

/// A short label for the stage, for the thread's status line.
pub fn stage_label(stage: &str, waiting_for_human: bool) -> &'static str {
    // A coding run waits on the person only when it stopped repeating a result.
    if waiting_for_human {
        return "Waiting for your guidance";
    }
    match stage {
        SESSION => "Writing tests and implementing the change",
        DESIGN => "Writing the design notes",
        RED => "Writing failing tests",
        GREEN => "Making the tests pass",
        RED_REVIEW => "Reviewing a test change",
        REFACTOR => "Refactoring",
        VERIFY => "Running and checking the change",
        SELF_REVIEW => "Self-review",
        _ => "Coding",
    }
}

#[cfg(test)]
mod tests {
    use super::super::receipt::{ActionOutcome, CodingCheck, Status};
    use super::*;

    const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SHA2: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const SHA3: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

    fn checks(stage: &str) -> Vec<CodingCheck> {
        required_checks(stage)
            .iter()
            .map(|id| CodingCheck {
                id: (*id).into(),
                status: "done".into(),
                evidence: "ran the project's tests: all green".into(),
            })
            .collect()
    }

    fn ok(stage: &str, coding: CodingReceipt) -> StepReceipt {
        let mut r = StepReceipt {
            coding: Some(CodingReceipt {
                checks: Some(checks(stage)),
                ..coding
            }),
            ..StepReceipt::succeeded()
        };
        if stage == DESIGN {
            r.documents
                .push(DocSummary::of(DocKind::Plan, "Design notes."));
        }
        r
    }

    fn rerun(s: &State) -> (Option<&str>, Option<&str>, u32) {
        let r = s.rerun.as_ref().expect("the step runs again and says why");
        (Some(r.reason.as_str()), r.of.as_deref(), r.attempt)
    }

    #[test]
    fn a_step_that_runs_again_for_missing_evidence_says_so() {
        let mut bare = ok(DESIGN, CodingReceipt::default());
        bare.coding = Some(CodingReceipt::default());
        let again = State::initial(&[], 0).advance(Some(&bare), 0);
        assert_eq!(again.stage, DESIGN);
        assert_eq!(rerun(&again), (Some("evidence_missing"), None, 1));
    }

    #[test]
    fn a_step_that_runs_again_for_an_unreadable_receipt_says_so() {
        let again = State::initial(&[], 0).advance(None, 0);
        assert_eq!(again.stage, DESIGN);
        assert_eq!(rerun(&again), (Some("receipt_unreadable"), None, 1));
    }

    #[test]
    fn red_that_runs_again_because_its_new_tests_already_pass_says_so() {
        let s = State::initial(&[], 0).advance(Some(&ok(DESIGN, CodingReceipt::default())), 0);
        assert!(s.rerun.is_none(), "moving on is not a run again");
        let again = s.advance(Some(&red(3, 1, "assertion")), 0);
        assert_eq!(again.stage, RED);
        assert_eq!(rerun(&again), (Some("tests_already_pass"), None, 1));
        // The next accepted step is a plain step again.
        let green = again.advance(Some(&red(3, 3, "missing_code")), 0);
        assert_eq!(green.stage, GREEN);
        assert!(green.rerun.is_none());
    }

    #[test]
    fn green_that_runs_again_after_a_failed_verify_names_verify() {
        let s = at_green().advance(Some(&green(true, SHA)), 0);
        let s = s.advance(
            Some(&StepReceipt {
                tests_passed: Some(true),
                ..ok(
                    REFACTOR,
                    CodingReceipt {
                        red_tests_sha256: Some(SHA.into()),
                        ..CodingReceipt::default()
                    },
                )
            }),
            0,
        );
        assert_eq!(s.stage, VERIFY);
        let again = s.advance(
            Some(&StepReceipt {
                tests_passed: Some(false),
                tests_measured: true,
                ..ok(VERIFY, CodingReceipt::default())
            }),
            0,
        );
        assert_eq!(again.stage, GREEN);
        assert_eq!(rerun(&again), (Some("tests_not_passing"), Some(VERIFY), 1));
    }

    #[test]
    fn green_that_runs_again_after_red_review_asks_for_changes_says_so() {
        let s = at_green().advance(
            Some(&StepReceipt {
                tests_passed: Some(true),
                ..ok(
                    GREEN,
                    CodingReceipt {
                        red_tests_sha256: Some(SHA2.into()),
                        red_change_reason: Some("the old test was wrong".into()),
                        ..CodingReceipt::default()
                    },
                )
            }),
            0,
        );
        assert_eq!(s.stage, RED_REVIEW);
        let again = s.advance(
            Some(&StepReceipt {
                review_approved: Some(false),
                ..ok(RED_REVIEW, CodingReceipt::default())
            }),
            0,
        );
        assert_eq!(again.stage, GREEN);
        assert_eq!(rerun(&again), (Some("needs_revision"), Some(RED_REVIEW), 1));
    }

    #[test]
    fn green_sent_back_by_the_person_says_who_sent_it() {
        let mut s = at_green();
        for _ in 0..s.max_green_attempts {
            s = s.advance(Some(&green(false, SHA)), 0);
        }
        assert!(s.pending.is_some(), "the person is asked to debug");
        let root = s.apply_human(Some(CHOICE_RETRY), Some("the cache was stale"), 0);
        assert_eq!(root.stage, GREEN);
        assert_eq!(rerun(&root).0, Some("root_cause_given"));
        // A repeating step the person sends back with guidance.
        let mut r = State::initial(&[], 0);
        while r.pending.is_none() {
            r = r.advance(None, 0);
        }
        let guided = r.apply_human(Some(CHOICE_MORE_INFO), Some("read the README"), 0);
        assert_eq!(rerun(&guided), (Some("person_guidance"), None, 0));
        // An unchanged state keeps no reason across a plain answer.
        assert!(State::initial(&[], 0).rerun.is_none());
    }

    #[test]
    fn design_moves_on_only_with_its_notes() {
        let mut bare = ok(DESIGN, CodingReceipt::default());
        bare.documents.clear();
        let again = State::initial(&[], 0).advance(Some(&bare), 0);
        assert_eq!(again.stage, DESIGN);
        assert!(again.brief().contains("The reply had no design notes."));
        let red = State::initial(&[], 0).advance(Some(&ok(DESIGN, CodingReceipt::default())), 0);
        assert_eq!(red.stage, RED);
    }

    fn red(written: u32, failed: u32, reason: &str) -> StepReceipt {
        let mut r = ok(
            RED,
            CodingReceipt {
                tests_written: Some(written),
                tests_failed: Some(failed),
                fail_reason: Some(reason.into()),
                red_tests_sha256: Some(SHA.into()),
                ..CodingReceipt::default()
            },
        );
        r.documents
            .push(DocSummary::of(DocKind::TestReport, "test result: FAILED"));
        r
    }

    /// A green attempt whose tests Tamma ran itself (`passed` or not).
    fn green(passed: bool, sha: &str) -> StepReceipt {
        StepReceipt {
            tests_passed: Some(passed),
            tests_measured: true,
            ..ok(
                GREEN,
                CodingReceipt {
                    red_tests_sha256: Some(sha.into()),
                    ..CodingReceipt::default()
                },
            )
        }
    }

    fn at_green() -> State {
        let s = State::initial(&[], 0).advance(Some(&ok(DESIGN, CodingReceipt::default())), 0);
        assert_eq!(s.stage, RED);
        let s = s.advance(Some(&red(3, 3, "missing_code")), 0);
        assert_eq!(s.stage, GREEN);
        assert_eq!(s.tests_written, 3);
        s
    }

    /// What the driver records on every step after red: Tamma's hash of the red tests.
    fn hashed() -> CodingReceipt {
        CodingReceipt {
            red_tests_sha256: Some(SHA.into()),
            ..CodingReceipt::default()
        }
    }

    fn at_verify() -> State {
        let s = at_green().advance(Some(&green(true, SHA)), 0);
        let s = s.advance(
            Some(&StepReceipt {
                tests_passed: Some(true),
                ..ok(REFACTOR, hashed())
            }),
            0,
        );
        assert_eq!(s.stage, VERIFY);
        s
    }

    /// Verify and self-review may not change the red tests either: a weakened red test could
    /// make the run pass (a reviewer's probe replaced one at verify and the run completed).
    #[test]
    fn verify_or_self_review_that_change_the_red_tests_go_back_to_green() {
        let changed = CodingReceipt {
            red_tests_sha256: Some(SHA2.into()),
            ..CodingReceipt::default()
        };
        let s = at_verify().advance(
            Some(&StepReceipt {
                tests_passed: Some(true),
                lint_passed: Some(true),
                ..ok(VERIFY, changed.clone())
            }),
            0,
        );
        assert_eq!(s.stage, GREEN);
        assert_eq!(s.failures[GREEN], ["verify:red_tests_edited"]);
        assert!(
            s.brief().contains(RED_TESTS_CHANGED_LATE_NOTE),
            "{}",
            s.brief()
        );

        let at_review = at_verify().advance(
            Some(&StepReceipt {
                tests_passed: Some(true),
                lint_passed: Some(true),
                ..ok(VERIFY, hashed())
            }),
            0,
        );
        assert_eq!(at_review.stage, SELF_REVIEW);
        let s = at_review.advance(
            Some(&StepReceipt {
                review_approved: Some(true),
                ..ok(SELF_REVIEW, changed)
            }),
            0,
        );
        assert_eq!(s.stage, GREEN);
        assert_eq!(s.failures[SELF_REVIEW], ["red_tests_edited"]);
    }

    /// Roombook-move: a series move checked each moved booking against the others it left
    /// alone, never against each other, and red had no test for it. Red's brief asks for one.
    #[test]
    fn the_red_brief_asks_for_tests_where_items_changed_together_conflict() {
        let red = State::initial(&[], 0).advance(Some(&ok(DESIGN, CodingReceipt::default())), 0);
        assert_eq!(red.stage, RED);
        let brief = red.brief();
        assert!(
            brief.contains("items changed by the same operation conflicting with each other"),
            "{brief}"
        );
        assert!(
            brief.contains("a series move whose moved bookings overlap each other"),
            "{brief}"
        );
    }

    #[test]
    fn the_full_tdd_path_completes_with_the_result() {
        let s = at_green().advance(Some(&green(true, SHA)), 0);
        assert_eq!(s.stage, REFACTOR);
        let s = s.advance(
            Some(&StepReceipt {
                tests_passed: Some(true),
                ..ok(
                    REFACTOR,
                    CodingReceipt {
                        red_tests_sha256: Some(SHA.into()),
                        ..CodingReceipt::default()
                    },
                )
            }),
            0,
        );
        assert_eq!(s.stage, VERIFY);
        let verify = StepReceipt {
            tests_passed: Some(true),
            lint_passed: Some(true),
            ..ok(VERIFY, hashed())
        };
        let review = StepReceipt {
            review_approved: Some(true),
            ..ok(SELF_REVIEW, hashed())
        };
        // The step backstop: a step that brings the run to its limit with work still to do
        // pauses it, even when that step succeeded.
        let mut at_limit = s.clone();
        at_limit.steps = MAX_STEPS - 1;
        let paused = at_limit.advance(Some(&verify), 0);
        assert_eq!(paused.stage, SELF_REVIEW);
        let wait = paused
            .pending
            .as_ref()
            .expect("the backstop asks the person");
        assert!(
            wait.question
                .contains(&format!("{MAX_STEPS} steps without finishing")),
            "{}",
            wait.question
        );
        let s = s.advance(Some(&verify), 0);
        assert_eq!(s.stage, SELF_REVIEW);
        // A step that finishes the run at the limit completes it: there is no next step.
        let mut at_limit = s.clone();
        at_limit.steps = MAX_STEPS - 1;
        let done = at_limit.advance(Some(&review), 0);
        assert_eq!(done.steps, MAX_STEPS);
        assert!(done.pending.is_none(), "{:?}", done.pending);
        assert!(matches!(done.decision(), DevDecision::Complete { .. }));
        let s = s.advance(Some(&review), 0);
        let DevDecision::Complete { body } = s.decision() else {
            panic!("not complete");
        };
        assert_eq!(body["coding"]["tests_written"], 3);
        assert_eq!(body["coding"]["red_tests_failed"], 3);
        assert!(body["coding"]["checks"]
            .as_array()
            .is_some_and(|c| c.len() > 10));
    }

    /// Roombook-move: red #1 was sent back with "3 of the 45 new tests already pass" and red #2
    /// with "1 of the 54", naming none of them, and red ran three times. The first note names
    /// every passing test and says why a red test must fail.
    #[test]
    fn red_sent_back_for_passing_tests_names_each_one_and_says_why() {
        let s = State::initial(&[], 0).advance(Some(&ok(DESIGN, CodingReceipt::default())), 0);
        let back = |written, failed, names: &[&str]| {
            let mut r = red(written, failed, "assertion");
            if let Some(c) = r.coding.as_mut() {
                c.already_passing = Some(names.iter().map(|n| (*n).to_owned()).collect());
            }
            s.advance(Some(&r), 0)
        };
        let red1 = back(
            45,
            42,
            &[
                "ac13_move_of_unknown_or_cancelled_booking_is_404",
                "ac24_new_acceptance_tests_present",
                "ac25_package_json_unchanged_constraints",
            ],
        );
        assert_eq!((red1.stage.as_str(), red1.red_rewrites), (RED, 1));
        assert_eq!(
            red1.last_notes.as_deref(),
            Some(
                "3 of the 45 new tests already pass before any code change: \
                 `ac13_move_of_unknown_or_cancelled_booking_is_404`, `ac24_new_acceptance_tests_present`, \
                 `ac25_package_json_unchanged_constraints`. A red test must fail before the change is made: \
                 a test that already passes checks behaviour the code already has, so it cannot show the \
                 change is needed, and green could leave the task undone with every test passing. Rewrite \
                 each one so it checks what this task changes and fails until that change is made."
            )
        );
        assert!(red1
            .brief()
            .contains("`ac25_package_json_unchanged_constraints`"));
        let red2 = back(
            54,
            53,
            &["ac2_free_utc_hour_on_fall_back_night_is_accepted"],
        );
        let note = red2.last_notes.unwrap_or_default();
        assert!(
            note.starts_with("1 of the 54 new tests already passes before any code change: `ac2_free_utc_hour_on_fall_back_night_is_accepted`. A red test must fail"),
            "{note}"
        );
        // A run that does not say which tests passed still gets the count and the rule.
        let unnamed = back(3, 1, &[]).last_notes.unwrap_or_default();
        assert_eq!(
            unnamed,
            format!("2 of the 3 new tests already pass before any code change; Tamma could not tell which from the run. {RED_MUST_FAIL_RULE}")
        );
    }

    /// A revision run that adds no tests is accepted only with Tamma's hash of the tests it
    /// keeps; with none, red is sent back to write one.
    #[test]
    fn a_revision_without_tests_or_a_hash_is_sent_back_to_red() {
        let s = State::initial(&[REVISION_LABEL.into()], 0)
            .advance(Some(&ok(DESIGN, CodingReceipt::default())), 0);
        let none = |sha: Option<&str>| {
            let mut r = red(0, 0, "assertion");
            if let Some(c) = r.coding.as_mut() {
                c.red_tests_sha256 = sha.map(str::to_owned);
            }
            r
        };
        let back = s.clone().advance(Some(&none(None)), 0);
        assert_eq!(back.stage, RED);
        assert_eq!(back.last_notes.as_deref(), Some(NO_TESTS_TO_KEEP_NOTE));
        assert_eq!(back.failures[RED], ["no_tests_to_keep"]);
        let kept = s.advance(Some(&none(Some(SHA))), 0);
        assert_eq!(
            (kept.stage.as_str(), kept.red_tests_sha256.as_deref()),
            (GREEN, Some(SHA))
        );
    }

    /// gridcalc-sort, v0.1.54: the done check sent the work back for a test of a string the
    /// code already showed. The repair's new tests passed from the start, as they must, and
    /// red refused them four times as "already pass" until the run stopped. A revision run
    /// moves on with them; a first run is still sent back, and the driver records no refusal
    /// for what a revision accepts.
    #[test]
    fn a_revision_s_new_tests_may_already_pass() {
        let design = |labels: &[String]| {
            State::initial(labels, 0).advance(Some(&ok(DESIGN, CodingReceipt::default())), 0)
        };
        let revision = design(&[REVISION_LABEL.into()]).advance(Some(&red(6, 0, "assertion")), 0);
        assert_eq!(
            (
                revision.stage.as_str(),
                revision.tests_written,
                revision.red_tests_failed
            ),
            (GREEN, 6, 0)
        );
        assert_eq!(revision.red_tests_sha256.as_deref(), Some(SHA));
        let first = design(&[]).advance(Some(&red(6, 0, "assertion")), 0);
        assert_eq!(
            (first.stage.as_str(), first.failures[RED].as_slice()),
            (RED, ["tests_already_pass".to_owned()].as_slice())
        );
        use super::super::trusted::RedRefusal;
        let passing = RedRefusal::TestsAlreadyPass {
            passing: 6,
            written: 6,
        };
        assert!(revision_accepts(&passing, true));
        assert!(revision_accepts(&RedRefusal::NoNewTests, true));
        assert!(!revision_accepts(&RedRefusal::NoNewTests, false));
        assert!(!revision_accepts(&RedRefusal::OldTestMissing, true));
    }

    /// Review of PR #627, finding 6: a revision that adds no tests moves on only when red's
    /// run is otherwise accepted: an old test that broke or went missing (Tamma's run refused,
    /// `test_error`), or a reply with no run, is sent back as on a first run.
    #[test]
    fn a_revision_without_tests_is_not_let_past_a_refused_run() {
        let s = State::initial(&[REVISION_LABEL.into()], 0)
            .advance(Some(&ok(DESIGN, CodingReceipt::default())), 0);
        let broke = s.clone().advance(Some(&red(0, 0, "test_error")), 0);
        assert_eq!(broke.stage, RED);
        assert_eq!(broke.failures[RED], ["wrong_fail_reason"]);
        let unread = s.clone().advance(
            Some(&ok(
                RED,
                CodingReceipt {
                    tests_written: Some(0),
                    red_tests_sha256: Some(SHA.into()),
                    ..CodingReceipt::default()
                },
            )),
            0,
        );
        assert_eq!(unread.stage, RED);
        assert_eq!(unread.failures[RED], ["no_run_evidence"]);
        let kept = s.advance(Some(&red(0, 0, "assertion")), 0);
        assert_eq!(kept.stage, GREEN);
    }

    #[test]
    fn red_must_fail_for_the_right_reason_counted_from_the_run() {
        let s = State::initial(&[], 0).advance(Some(&ok(DESIGN, CodingReceipt::default())), 0);
        let passing = s.advance(Some(&red(3, 1, "assertion")), 0);
        assert_eq!((passing.stage.as_str(), passing.red_rewrites), (RED, 1));
        assert!(passing
            .brief()
            .contains("2 of the 3 new tests already pass"));
        let wrong = s.advance(Some(&red(2, 2, "test_error")), 0);
        assert_eq!(wrong.stage, RED);
        // Refused by Tamma's own run (its count of the new failing tests is 0): never "already
        // pass", which the run's output would contradict.
        assert_eq!(
            judge_red(&red(72, 0, "test_error")),
            RedVerdict::WrongReason
        );
        let refused = s.advance(Some(&red(72, 0, "test_error")), 0);
        assert!(
            !refused.brief().contains("already pass"),
            "{}",
            refused.brief()
        );
        let mut no_report = red(2, 2, "assertion");
        no_report.documents.clear();
        assert_eq!(
            judge_red(&no_report),
            RedVerdict::Counted(CountedVerdict::Unchecked)
        );
        assert_eq!(
            judge_red(&red(0, 0, "assertion")),
            RedVerdict::Counted(CountedVerdict::NoNewTests)
        );
        // A refusal measured with no new tests is still the refusal (red removed an old test).
        assert_eq!(judge_red(&red(0, 0, "test_error")), RedVerdict::WrongReason);
        // Red changed no file: nothing to hash, and the run shows no new tests.
        let mut unchanged = red(0, 0, "assertion");
        if let Some(c) = unchanged.coding.as_mut() {
            c.red_tests_sha256 = None;
        }
        assert_eq!(
            judge_red(&unchanged),
            RedVerdict::Counted(CountedVerdict::NoNewTests)
        );
        assert_eq!(
            judge_red(&red(3, 3, "assertion")),
            RedVerdict::Counted(CountedVerdict::Accepted {
                written: 3,
                failed: 3
            })
        );
        assert_eq!(
            judge_red(&red(2, 3, "assertion")),
            RedVerdict::Counted(CountedVerdict::Unchecked)
        );
        let mut no_counts = red(0, 0, "assertion");
        if let Some(c) = no_counts.coding.as_mut() {
            c.tests_written = None;
        }
        assert_eq!(judge_red(&no_counts), RedVerdict::NoRunEvidence);
    }

    #[test]
    fn genuine_red_failures_roll_into_a_fresh_wave_with_reflection() {
        let s = State::initial(&[], 0).advance(Some(&ok(DESIGN, CodingReceipt::default())), 0);
        let mut no_report = red(4, 4, "assertion");
        no_report.documents.clear();
        let s = s.advance(Some(&red(4, 1, "assertion")), 0);
        assert_eq!((s.stage.as_str(), s.attempts[RED]), (RED, 1));
        let s = s.advance(Some(&red(4, 4, "test_error")), 0);
        assert_eq!((s.stage.as_str(), s.attempts[RED]), (RED, 2));
        let s = s.advance(Some(&no_report), 0);
        assert_eq!(s.stage, RED);
        assert_eq!(s.attempts[RED], 0);
        assert!(s.is_revision);
        let notes = s.last_notes.as_deref().unwrap_or_default();
        assert!(
            notes.contains(
                "The red stage did not succeed after 3 attempts (attempt 1: tests_already_pass; \
                 attempt 2: wrong_fail_reason; attempt 3: no_evidence)."
            ),
            "{notes}"
        );
    }

    #[test]
    fn wave_reflection_names_failed_turns_and_missing_evidence_by_code_only() {
        let s = State::initial(&[], 0).advance(Some(&ok(DESIGN, CodingReceipt::default())), 0);
        // A reply with no checklist (the run's evidence text never reaches the reflection note).
        let mut bare = red(2, 2, "assertion");
        if let Some(c) = bare.coding.as_mut() {
            c.checks = None;
        }
        let s = s.advance(Some(&bare), 0);
        assert!(s.brief().contains("missing evidence for: acceptance"));
        let s = s.advance(Some(&StepReceipt::with_status(Status::Failed)), 0);
        let s = s.advance(None, 0);
        assert_eq!(s.stage, RED);
        let notes = s.last_notes.as_deref().unwrap_or_default();
        assert!(
            notes.contains(
                "The red stage did not succeed after 3 attempts (attempt 1: evidence_missing; \
                 attempt 2: step_failed; attempt 3: receipt_unreadable)."
            ),
            "{notes}"
        );
    }

    #[test]
    fn a_resumed_run_numbers_its_kept_codes_from_the_attempts_spent() {
        let s = State::initial(&[], 0).advance(Some(&ok(DESIGN, CodingReceipt::default())), 0);
        // A run from before the codes existed: two red attempts spent, no codes kept.
        let mut v = serde_json::to_value(&s).unwrap();
        v.as_object_mut().unwrap().remove("failures");
        v["attempts"] = json!({RED: 2});
        let old: State = serde_json::from_value(v).unwrap();
        assert!(old.failures.is_empty());
        let done = old.advance(Some(&red(4, 1, "assertion")), 0);
        assert_eq!(done.stage, RED);
        assert!(done.last_notes.as_deref().unwrap_or_default().contains(
            "The red stage did not succeed after 3 attempts (attempt 3: tests_already_pass)."
        ));
        // With nothing kept at all the message has no list.
        let mut none = done.clone();
        none.failures.clear();
        assert_eq!(none.failures_of(RED), "");
    }

    #[test]
    fn a_red_run_with_many_new_failing_tests_is_accepted() {
        let s = State::initial(&[], 0).advance(Some(&ok(DESIGN, CodingReceipt::default())), 0);
        let s = s.advance(Some(&red(33, 33, "assertion")), 0);
        assert_eq!((s.stage.as_str(), s.tests_written), (GREEN, 33));
        assert!(s.failures.is_empty());
    }

    #[test]
    fn a_debug_retry_starts_the_green_failures_afresh() {
        let mut s = at_green();
        for _ in 0..DEFAULT_MAX_GREEN_ATTEMPTS {
            s = s.advance(Some(&green(false, SHA)), 0);
        }
        assert_eq!(s.failures[GREEN].len(), 3);
        let s = s.apply_human(
            Some(CHOICE_RETRY),
            Some("The cache key ignores the locale."),
            0,
        );
        assert!(!s.failures.contains_key(GREEN));
    }

    /// The record a debug hand-off carries is Tamma's own failing runs, numbered, with what
    /// Tamma ran: the refused attempts in between are not in it (the owner's rule: refusals do
    /// not start debugging and are not what it is given).
    #[test]
    fn the_debug_record_holds_only_the_measured_failures() {
        let mut s = State::initial(&[], 0);
        s.failures.insert(
            GREEN.into(),
            vec![
                "red_tests_edited".into(),
                format!("{VERIFY}:tests_not_passing"),
                "receipt_unreadable".into(),
                "tests_not_passing".into(),
            ],
        );
        s.measured_failures = vec![
            format!("{VERIFY}:tests_not_passing"),
            "tests_not_passing".into(),
        ];
        let record = s.measured_record();
        assert_eq!(record.len(), 2, "{record:?}");
        assert!(
            record[0].starts_with("Failing run 1: the tests failed at verification.")
                && record[0].contains("Tamma ran the project's test command itself"),
            "{record:?}"
        );
        assert!(record[1].starts_with("Failing run 2: the tests failed at the change."));
        for line in &record {
            assert!(
                !line.contains("edited") && !line.contains("could not be read"),
                "{line}"
            );
        }
    }

    #[test]
    fn edited_red_tests_need_a_reason_and_a_reviewer() {
        let s = at_green();
        let silent = s.advance(Some(&green(true, SHA2)), 0);
        assert_eq!(silent.stage, GREEN);
        assert!(silent.brief().contains("edited without a stated reason"));
        let mut why = green(true, SHA2);
        if let Some(c) = &mut why.coding {
            c.red_change_reason = Some("The test asserted the wrong unit.".into());
        }
        let review = s.advance(Some(&why), 0);
        assert_eq!(review.stage, RED_REVIEW);
        assert!(review.brief().contains(SHA2));
        let accepted = review.advance(
            Some(&StepReceipt {
                review_approved: Some(true),
                ..StepReceipt::succeeded()
            }),
            0,
        );
        assert_eq!(accepted.stage, REFACTOR);
        assert_eq!(accepted.red_tests_sha256.as_deref(), Some(SHA2));
        assert!(accepted.red_tests_changed);
    }

    /// Green with no hash of the red files (Tamma could not hash them) is sent back with a note
    /// that asks for nothing the agent would compute.
    #[test]
    fn green_without_tammas_red_hash_is_sent_back_without_asking_the_agent_for_one() {
        let mut bare = green(true, SHA);
        if let Some(c) = &mut bare.coding {
            c.red_tests_sha256 = None;
        }
        let s = at_green().advance(Some(&bare), 0);
        assert_eq!(s.stage, GREEN);
        assert_eq!(s.failures[GREEN], ["red_hash_missing"]);
        let brief = s.brief();
        assert!(brief.contains(RED_HASH_MISSING_NOTE), "{brief}");
        assert!(!brief.contains("red_tests_sha256"), "{brief}");
    }

    /// v0.1.44 gridcalc-sort: the agent spent 4 approvals hashing the red
    /// files with printf/cat loops, a hash Tamma overwrote with its own. No step asks for it.
    #[test]
    fn no_step_brief_asks_the_agent_for_the_red_tests_hash() {
        let mut s = State::initial(&[], 0);
        for stage in [DESIGN, RED, GREEN, REFACTOR, VERIFY, SELF_REVIEW] {
            s.stage = stage.into();
            let brief = s.brief();
            assert!(!brief.contains("red_tests_sha256"), "{stage}: {brief}");
        }
        for stage in [RED, GREEN, REFACTOR] {
            s.stage = stage.into();
            assert!(s.brief().contains("do not compute"), "{stage}");
        }
    }

    /// A stage that gets the same result at every attempt of a wave asks the person instead of
    /// starting another wave: with what keeps happening, a retry with guidance, or a stop.
    #[test]
    fn a_wave_with_the_same_result_every_time_asks_the_person() {
        let no_notes = || {
            let mut r = ok(DESIGN, CodingReceipt::default());
            r.documents.clear();
            r
        };
        let mut s = State::initial(&[], 0);
        for _ in 0..3 {
            assert!(s.pending.is_none());
            s = s.advance(Some(&no_notes()), 0);
        }
        let DevDecision::Await(w) = s.decision() else {
            panic!("no wait: {s:?}");
        };
        assert_eq!(
            w.reason_code.as_deref(),
            Some(super::super::debug::REPEATING)
        );
        assert!(w.question.contains("3 times in a row"), "{}", w.question);
        let ids: Vec<&str> = w.options.iter().map(|o| o.id.as_str()).collect();
        assert_eq!(ids, [CHOICE_MORE_INFO, CHOICE_ABORT]);
        // Retry with guidance: the stage runs again with the person's words and a fresh budget.
        let retry = s.apply_human(
            Some(CHOICE_MORE_INFO),
            Some("Write the plan as a document."),
            0,
        );
        assert!(retry.pending.is_none() && !retry.is_terminal());
        assert_eq!(retry.stage, DESIGN);
        assert!(retry.brief().contains("Write the plan as a document."));
        // The same result right after the answer is not tried again unchanged (#479 survives
        // the answer): the person is asked again at once, no attempt spent (tamma #873), and
        // the run goes on from that answer; it never ends there.
        let again = retry.advance(Some(&no_notes()), 0);
        assert!(!again.is_terminal(), "{again:?}");
        let w = again.pending.as_ref().expect("asked again");
        assert_eq!(w.reason_code, missing_tool::SAME_AFTER_ANSWER);
        assert!(
            w.question.contains("right after your answer"),
            "{}",
            w.question
        );
        let ids: Vec<&str> = w.options.iter().map(|o| o.id.as_str()).collect();
        assert_eq!(ids, [CHOICE_MORE_INFO, CHOICE_ABORT]);
        assert_eq!(
            again.attempts.get(DESIGN).copied().unwrap_or(0),
            0,
            "no attempt spent"
        );
        let goes_on = again.apply_human(Some(CHOICE_MORE_INFO), Some("Use a table."), 0);
        assert!(
            goes_on.pending.is_none() && !goes_on.is_terminal(),
            "{goes_on:?}"
        );
        assert_eq!(goes_on.stage, DESIGN);
        assert!(goes_on.brief().contains("Use a table."));
        // Still the same: asked again, never an end.
        let asked = goes_on.advance(Some(&no_notes()), 0);
        assert_eq!(
            asked.pending.as_ref().map(|w| w.reason_code.as_str()),
            Some(missing_tool::SAME_AFTER_ANSWER)
        );
        assert!(!asked.is_terminal());
        let stopped = asked.apply_human(Some(CHOICE_ABORT), None, 0);
        assert_eq!(stopped.reason_code.as_deref(), Some("stopped"));
        // A different result after the answer is new work: the budget started over.
        let moved = retry.advance(Some(&StepReceipt::with_status(Status::Failed)), 0);
        assert!(moved.pending.is_none() && !moved.is_terminal(), "{moved:?}");
        assert_eq!(moved.answered_result, None);
        // Stop ends the run.
        let stopped = s.apply_human(Some(CHOICE_ABORT), None, 0);
        assert!(stopped.is_terminal());
        assert_eq!(stopped.reason_code.as_deref(), Some("stopped"));
    }

    /// The tabby-currency loop (v0.1.44): a check needed `wrangler`, which was not installed and
    /// could not be installed. The run asks once, says what is needed and why it could not be
    /// installed, and the answer changes what happens next: skipping the checks that need it
    /// reaches the next turns, and a step blocked by the same program after the answer is
    /// neither tried again unchanged nor asked about again.
    #[test]
    fn a_missing_program_is_asked_about_once_and_the_answer_is_acted_on() {
        let blocked = StepReceipt::missing("wrangler", "a global install was refused");
        let s = State::initial(&[], 0).advance(Some(&blocked), 0);
        let DevDecision::Await(w) = s.decision() else {
            panic!("no wait: {s:?}");
        };
        assert_eq!(
            w.reason_code.as_deref(),
            Some(MISSING_TOOL),
            "asked at once"
        );
        assert!(
            w.question.contains("needs wrangler")
                && w.question.contains("because a global install was refused"),
            "{}",
            w.question
        );
        let ids: Vec<&str> = w.options.iter().map(|o| o.id.as_str()).collect();
        assert_eq!(
            ids,
            [missing_tool::CHOICE_PROCEED, CHOICE_MORE_INFO, CHOICE_ABORT]
        );

        // Skip: the step runs again, told to report the wrangler checks as n/a.
        let skipped = s.apply_human(Some(missing_tool::CHOICE_PROCEED), None, 0);
        assert!(skipped.pending.is_none() && !skipped.is_terminal());
        assert_eq!(skipped.tools.skipped, ["wrangler"]);
        assert!(
            skipped
                .brief()
                .contains("skip the checks that need wrangler"),
            "{}",
            skipped.brief()
        );
        // Blocked by wrangler again: no second question, no unchanged retry.
        let again = skipped.advance(Some(&blocked), 0);
        assert!(again.is_terminal() && again.pending.is_none(), "{again:?}");
        assert_eq!(
            again.reason_code.as_deref(),
            Some(missing_tool::STILL_MISSING)
        );
        assert_eq!(again.wait_seq, 1, "asked exactly once");
        // The same program spelled another way, or another program: still no second question.
        for spelled in [
            "npx wrangler",
            "wrangler@4",
            "./node_modules/.bin/wrangler",
            "wrangler dev",
            "miniflare",
        ] {
            let other = skipped
                .clone()
                .advance(Some(&StepReceipt::missing(spelled, "offline")), 0);
            assert_eq!(
                (other.reason_code.as_deref(), other.wait_seq),
                (Some(missing_tool::STILL_MISSING), 1),
                "{spelled}"
            );
        }

        // An alternative: the person's words reach the next turn; the same block still ends it.
        let alt = s.apply_human(
            Some(CHOICE_MORE_INFO),
            Some("Use node src/worker.mjs instead."),
            0,
        );
        assert!(alt.brief().contains("Use node src/worker.mjs instead."));
        assert!(alt.tools.skipped.is_empty());
        // An alternative with no words: the step runs again with nothing more to read.
        let silent = s.apply_human(Some(CHOICE_MORE_INFO), Some("  "), 0);
        assert!(
            silent.pending.is_none() && silent.last_notes.is_none(),
            "{silent:?}"
        );
        let alt_again = alt.advance(Some(&StepReceipt::missing("Wrangler", "offline")), 0);
        assert_eq!(
            alt_again.reason_code.as_deref(),
            Some(missing_tool::STILL_MISSING)
        );

        // Stop ends the run.
        let stopped = s.apply_human(Some(CHOICE_ABORT), None, 0);
        assert_eq!(stopped.reason_code.as_deref(), Some("stopped"));
        // A block that names no program is asked about at once too: how to go on.
        let plain =
            State::initial(&[], 0).advance(Some(&StepReceipt::with_status(Status::Blocked)), 0);
        assert_eq!(
            plain.pending.as_ref().map(|w| w.reason_code.as_str()),
            Some(super::super::debug::REPEATING)
        );
        assert!(plain.tools.asked.is_empty());
    }

    /// The roombook loop (v0.1.42): red refused the same way at every attempt ran 33 times.
    /// Red is capped like every stage: after three identical refusals it asks the person, in
    /// words, with a way forward besides stopping.
    #[test]
    fn a_red_step_refused_the_same_way_three_times_asks_the_person() {
        let mut s = State::initial(&[], 0).advance(Some(&ok(DESIGN, CodingReceipt::default())), 0);
        for _ in 0..3 {
            assert!(s.pending.is_none() && s.stage == RED, "{s:?}");
            s = s.advance(Some(&red(72, 0, "test_error")), 0);
        }
        let DevDecision::Await(w) = s.decision() else {
            panic!("no wait: {s:?}");
        };
        assert_eq!(
            w.reason_code.as_deref(),
            Some(super::super::debug::REPEATING)
        );
        assert_eq!(w.stage_id, RED);
        assert!(
            w.question.starts_with("Writing failing tests: the same result 3 times in a row (the new tests were not accepted as failing for the missing behaviour)."),
            "{}",
            w.question
        );
        let ids: Vec<&str> = w.options.iter().map(|o| o.id.as_str()).collect();
        assert_eq!(ids, [CHOICE_MORE_INFO, CHOICE_ABORT]);
        let retry = s.apply_human(
            Some(CHOICE_MORE_INFO),
            Some("Give the looped tests literal titles."),
            0,
        );
        assert_eq!((retry.stage.as_str(), retry.pending.is_none()), (RED, true));
        assert!(retry
            .brief()
            .contains("Give the looped tests literal titles."));
    }

    #[test]
    fn red_refusals_read_as_words_not_codes() {
        let s = State::initial(&[], 0);
        for (code, text) in [
            (
                "red:wrong_fail_reason",
                "the new tests were not accepted as failing for the missing behaviour",
            ),
            (
                "red:tests_already_pass",
                "some of the new tests already passed",
            ),
            ("red:no_run_evidence", "the reply did not show a test run"),
            ("red:no_new_tests", "the test run had no new tests"),
            (
                "red:no_evidence",
                "there was no changed test file or test report to check",
            ),
        ] {
            assert_eq!(s.failure_text(code), text);
        }
    }

    /// The card and event say why red was refused ([`super::super::trusted::red_refusal`]);
    /// the agent is told by the step that follows ([`State::advance`]). For every result Tamma
    /// can measure, with or without a changed test file and a test report, the two agree.
    #[test]
    fn the_card_and_the_agent_agree_on_every_measured_result() {
        use super::super::trusted::{red_refusal, Counted, RedCounts, RedRefusal, Refusal};
        let refused = |written, reason| RedCounts::Refused { written, reason };
        let counted = |written, failed, reason| RedCounts::Counted {
            written,
            failed,
            reason,
        };
        let at_red = State::initial(&[], 0).advance(Some(&ok(DESIGN, CodingReceipt::default())), 0);
        for rc in [
            counted(3, 3, Counted::Assertion),
            counted(2, 2, Counted::MissingCode),
            counted(3, 1, Counted::Assertion),
            counted(2, 3, Counted::Assertion),
            counted(0, 0, Counted::Assertion),
            refused(0, Refusal::OldTestMissing),
            refused(2, Refusal::OldTestMissing),
            refused(
                2,
                Refusal::OldTestBroke {
                    undeclared: vec!["totals".into()],
                },
            ),
            refused(2, Refusal::Unnamed),
            RedCounts::Unread,
        ] {
            for (hashed, reported) in [(true, true), (false, true), (true, false), (false, false)] {
                // The receipt as the driver builds it from the counts.
                let reason = rc.receipt_reason();
                let mut receipt = ok(
                    RED,
                    CodingReceipt {
                        tests_written: rc.tests_written(),
                        tests_failed: rc.tests_failed(),
                        fail_reason: Some(reason.into()),
                        red_tests_sha256: hashed.then(|| SHA.into()),
                        ..CodingReceipt::default()
                    },
                );
                if reported {
                    receipt
                        .documents
                        .push(DocSummary::of(DocKind::TestReport, "test result: FAILED"));
                }
                // What the driver puts on the card.
                let card = red_refusal(&rc, hashed, reported);
                let next = at_red.advance(Some(&receipt), 0);
                let told = next
                    .failures
                    .get(RED)
                    .and_then(|f| f.last())
                    .map(String::as_str);
                let want = match &card {
                    None => None,
                    Some(RedRefusal::NoNewTests) => Some("no_new_tests"),
                    Some(RedRefusal::TestsAlreadyPass { .. }) => Some("tests_already_pass"),
                    Some(RedRefusal::TestError) => Some("no_run_evidence"),
                    Some(RedRefusal::NoEvidence) => Some("no_evidence"),
                    Some(
                        RedRefusal::OldTestBroke { .. }
                        | RedRefusal::OldTestMissing
                        | RedRefusal::Unnamed,
                    ) => Some("wrong_fail_reason"),
                };
                assert_eq!(
                    told, want,
                    "{rc:?} hashed={hashed} reported={reported} card={card:?}"
                );
                assert_eq!(
                    next.stage == GREEN,
                    card.is_none(),
                    "{rc:?} {hashed} {reported}"
                );
            }
        }
    }

    /// Mixed results keep the waves going (each wave reflects on what failed).
    #[test]
    fn a_wave_with_different_results_keeps_working() {
        let mut s = State::initial(&[], 0);
        let mut no_notes = ok(DESIGN, CodingReceipt::default());
        no_notes.documents.clear();
        s = s.advance(Some(&no_notes), 0);
        s = s.advance(Some(&StepReceipt::with_status(Status::Failed)), 0);
        s = s.advance(Some(&no_notes), 0);
        assert!(s.pending.is_none() && !s.is_terminal());
        assert_eq!(s.stage, DESIGN);
    }

    /// The hand-off is given only Tamma's failing runs: an attempt it could not run the tests
    /// for spends no part of the debug budget and is not in the question debugging reads.
    #[test]
    fn the_hand_off_says_only_what_tamma_saw_fail() {
        let mut s = at_green();
        s = s.advance(Some(&green(false, SHA)), 0);
        let mut not_run = green(true, SHA);
        not_run.tests_passed = None;
        s = s.advance(Some(&not_run), 0);
        s = s.advance(Some(&green(false, SHA)), 0);
        assert!(s.pending.is_none(), "two failing runs: no hand-off yet");
        assert_eq!((s.stage.as_str(), s.measured_failures.len()), (GREEN, 2));
        s = s.advance(Some(&green(false, SHA)), 0);
        let DevDecision::Await(w) = s.decision() else {
            panic!("no wait");
        };
        assert_eq!(w.reason_code.as_deref(), Some(NEEDS_DEBUG));
        assert!(
            w.question.contains("failed its tests 3 times")
                && w.question
                    .contains("the tests failed at the change (3 times)"),
            "{}",
            w.question
        );
        assert!(!w.question.contains("could not run"), "{}", w.question);
    }

    #[test]
    fn the_third_green_failure_asks_for_a_root_cause() {
        let mut s = at_green();
        for _ in 0..DEFAULT_MAX_GREEN_ATTEMPTS {
            s = s.advance(Some(&green(false, SHA)), 0);
        }
        let DevDecision::Await(w) = s.decision() else {
            panic!("no wait");
        };
        assert_eq!(w.reason_code.as_deref(), Some(NEEDS_DEBUG));
        let ids: Vec<&str> = w.options.iter().map(|o| o.id.as_str()).collect();
        assert_eq!(ids, [CHOICE_RETRY, CHOICE_ABORT]);
        // A retry without the root cause asks again.
        let again = s.apply_human(Some(CHOICE_RETRY), Some("  "), 0);
        assert!(again.pending.is_some());
        let retry = s.apply_human(
            Some(CHOICE_RETRY),
            Some("The cache key ignores the locale."),
            0,
        );
        assert_eq!((retry.stage.as_str(), retry.debug_rounds), (GREEN, 1));
        assert!(retry
            .brief()
            .contains("Root cause: The cache key ignores the locale."));
        assert_eq!(
            s.apply_human(Some(CHOICE_ABORT), None, 0)
                .reason_code
                .as_deref(),
            Some(NEEDS_DEBUG)
        );
    }

    #[test]
    fn a_commit_needing_approval_or_denied_escalates() {
        let s = at_green();
        let mut r = green(true, SHA);
        r.action_outcome = Some(ActionOutcome::NeedsApproval);
        assert_eq!(
            s.advance(Some(&r), 0).reason_code.as_deref(),
            Some("action_needs_approval")
        );
        r.action_outcome = Some(ActionOutcome::Denied);
        assert_eq!(
            s.advance(Some(&r), 0).reason_code.as_deref(),
            Some("action_denied")
        );
    }

    /// A verify whose agent could not open a browser for `run` or reach a tracer passes when the
    /// tests and lint pass: the unavailable checks are skipped, not failed, so verify does not
    /// send the work back to green (which would spend green's budget on nothing to change).
    fn required_checks_all() -> Vec<(&'static str, &'static str)> {
        STAGE_IDS
            .iter()
            .flat_map(|st| required_checks(st).iter().map(move |id| (*st, *id)))
            .collect()
    }

    #[test]
    fn verify_passes_when_only_checks_that_could_not_run_here_are_missing() {
        use crate::devruns::stages::read_reply;
        use crate::devruns::Kind;
        let raw = serde_json::json!({"status": "succeeded", "checks": [
            {"id": "build", "status": "done", "evidence": "npm run build: ok"},
            {"id": "tests", "status": "done", "evidence": "npm test: 46 passed"},
            {"id": "lint", "status": "done", "evidence": "npm run lint: clean"},
            {"id": "run", "status": "unavailable", "evidence": "no browser to open the page"},
            {"id": "logs", "status": "n/a", "evidence": "the change logs nothing"},
            {"id": "traces", "status": "unavailable", "evidence": "no trace collector here"},
            {"id": "data", "status": "n/a", "evidence": "the change writes no data"}
        ]})
        .to_string();
        let mut r = read_reply(Kind::Coding, VERIFY, 0, &raw, &Default::default()).receipt;
        r.tests_passed = Some(true);
        r.lint_passed = Some(true);
        if let Some(c) = r.coding.as_mut() {
            c.red_tests_sha256 = Some(SHA.into());
        }
        let s = at_verify().advance(Some(&r), 0);
        assert_eq!(s.stage, SELF_REVIEW, "{:?}", s.failures);
        for (stage, id) in required_checks_all() {
            assert_eq!(
                may_be_unavailable(stage, id),
                stage == VERIFY && matches!(id, "run" | "traces"),
                "{stage} {id}"
            );
        }
    }

    #[test]
    fn verify_accepts_na_with_a_reason_but_tests_must_be_done() {
        let mut v = ok(VERIFY, CodingReceipt::default());
        v.tests_passed = Some(true);
        if let Some(cs) = v.coding.as_mut().and_then(|c| c.checks.as_mut()) {
            for c in cs
                .iter_mut()
                .filter(|c| c.id == "build" || c.id == "lint" || c.id == "run")
            {
                c.status = "n/a".into();
                c.evidence = "No build step: an interpreted project.".into();
            }
        }
        assert!(evidence_gaps(VERIFY, v.coding.as_ref()).is_empty());
        if let Some(cs) = v.coding.as_mut().and_then(|c| c.checks.as_mut()) {
            for c in cs.iter_mut().filter(|c| c.id == "tests") {
                c.status = "n/a".into();
            }
        }
        assert_eq!(evidence_gaps(VERIFY, v.coding.as_ref()), ["tests"]);
    }

    /// The data checks distinguish committed state from unsaved work, and the steps
    /// with an error handling, logging or data item say how an n/a on them is given.
    #[test]
    fn data_checks_ask_for_write_then_state_and_na_needs_a_checkable_reason() {
        for stage in [DESIGN, SESSION, VERIFY, SELF_REVIEW] {
            let data = check_text(stage, "data");
            assert!(data.contains("unsaved work"), "{stage}");
            if stage == VERIFY {
                assert!(data.contains("Force a write to fail"));
                assert!(data.contains("committed state and its cached copies stay unchanged"));
            } else {
                assert!(
                    data.contains("committed state changes only after the write succeeds"),
                    "{stage}"
                );
            }
            let b = State::initial(&[], DEFAULT_WAIT_SECS).go(stage).brief();
            assert!(b.contains(NA_RULE), "{stage}");
        }
        for stage in [RED, GREEN, REFACTOR] {
            let b = State::initial(&[], DEFAULT_WAIT_SECS).go(stage).brief();
            assert!(!b.contains(NA_RULE), "{stage}");
        }
        assert!(["error_handling", "logging", "logs", "data"]
            .into_iter()
            .all(na_needs_check));
        assert!(!na_needs_check("traces") && !na_needs_check("lint"));
    }

    /// The turn that writes the code and its log lines is not told that a project without log
    /// tests excuses it: with that wording it skipped them.
    #[test]
    fn one_session_tests_its_log_lines_and_names_planned_tests_it_left_out() {
        let b = State::initial(&[], DEFAULT_WAIT_SECS).go(SESSION).brief();
        let line = b
            .lines()
            .find(|l| l.starts_with("- `logs_traces`"))
            .expect("the check is asked for");
        assert!(
            line.contains("also when the project tests none yet"),
            "{line}"
        );
        assert!(line.contains("`n/a` only when it emits none"), "{line}");
        // A planned test that was not written is a gap to judge, not one a line here excuses.
        assert!(b.contains("write every test the plan names"));
        assert!(b.contains("a gap the reviewer judges, and no reason given here excuses it"));
    }

    #[test]
    fn kinds_follow_the_labels() {
        let l = |xs: &[&str]| xs.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
        assert!(is_code_task(&l(&[])));
        assert!(!is_code_task(&l(&["tamma:docs"])));
        // A tamma:<kind> label wins over a bare one.
        assert!(is_code_task(&l(&["docs", "tamma:feature"])));
        assert!(!is_code_task(&l(&["feature", "tamma:chore"])));
        assert!(is_bug_task(&l(&["tamma:backend-bug"])));
        assert!(is_bug_task(&l(&["bug"])));
        assert!(!is_bug_task(&l(&["tamma:feature"])));
    }

    fn session_receipt(
        written: u32,
        failed: u32,
        reason: &str,
        red_sha: &str,
        head_sha: Option<&str>,
        passed: bool,
        change_reason: Option<&str>,
    ) -> StepReceipt {
        let mut r = StepReceipt {
            tests_passed: Some(passed),
            tests_measured: true,
            ..ok(
                SESSION,
                CodingReceipt {
                    tests_written: Some(written),
                    tests_failed: Some(failed),
                    fail_reason: Some(reason.into()),
                    red_tests_sha256: Some(red_sha.into()),
                    head_red_tests_sha256: head_sha.map(str::to_owned),
                    red_change_reason: change_reason.map(str::to_owned),
                    ..CodingReceipt::default()
                },
            )
        };
        r.documents
            .push(DocSummary::of(DocKind::TestReport, "test result: FAILED"));
        r
    }

    /// Gridcalc run 7: the one-session agent added regression tests that pass before the
    /// change, believing any guard may pass; red was sent back as "already pass" and the
    /// retry cost two minutes. The session brief carries the same guard rule as red's.
    #[test]
    fn the_session_brief_says_only_plan_guards_may_pass_before_the_change() {
        let s = State::initial_session(&[], 0);
        let brief = s.brief();
        assert!(
            brief.contains(
                "`\"constraint\": true` is a guard: name it exactly as the plan lists it"
            ),
            "{brief}"
        );
        assert!(
            brief.contains(
                "any other new test that already passes before the change gets red sent back"
            ),
            "{brief}"
        );
        // Gridcalc runs 7 and 8: the agent cannot write the run's git folder, so a brief
        // asking for commit A cost failed commits, a "blocked" reply and a second turn.
        assert!(brief.contains("do not commit them"), "{brief}");
        assert!(!brief.contains("commit A"), "{brief}");
    }

    #[test]
    fn single_session_transitions_session_verify_complete() {
        let s = State::initial_session(&[], 0);
        assert_eq!(s.stage, SESSION);
        assert!(s.single_session);
        assert_eq!(
            stage_prompt(SESSION, false),
            Some(("developer", "implement-tdd"))
        );
        assert_eq!(
            stage_prompt(SESSION, true),
            Some(("developer", "implement-tdd"))
        );
        assert_eq!(State::budget_key(SESSION), GREEN);
        assert!(s.brief().contains("implement-tdd"));
        assert!(s.brief().contains(NA_RULE));

        let verify = s.advance(
            Some(&session_receipt(
                3,
                3,
                "assertion",
                SHA,
                Some(SHA),
                true,
                None,
            )),
            0,
        );
        assert_eq!(verify.stage, VERIFY);
        assert_eq!(verify.tests_written, 3);
        assert_eq!(verify.red_tests_failed, 3);
        assert_eq!(verify.red_tests_sha256.as_deref(), Some(SHA));
        assert!(verify.refactor_done);

        let done = verify.advance(
            Some(&StepReceipt {
                tests_passed: Some(true),
                lint_passed: Some(true),
                ..ok(VERIFY, hashed())
            }),
            0,
        );
        assert!(matches!(done.decision(), DevDecision::Complete { .. }));
        assert_eq!(done.stage, COMPLETE);
    }

    #[test]
    fn single_session_red_refused_falls_back_to_red() {
        let s = State::initial_session(&[], 0);
        let mut refused = session_receipt(3, 1, "assertion", SHA, Some(SHA), true, None);
        if let Some(c) = refused.coding.as_mut() {
            c.already_passing = Some(vec!["ac1_already_passes".into()]);
        }
        // First red refusal stays in SESSION for one retry, preserving single_session and the
        // session's implementation while carrying the exact refusal note.
        let retry = s.advance(Some(&refused), 0);
        assert_eq!(retry.stage, SESSION);
        assert!(retry.single_session);
        assert_eq!(retry.session_red_retries, 1);
        assert_eq!(retry.red_rewrites, 1);
        assert!(retry.is_revision);
        assert!(
            retry
                .last_notes
                .as_deref()
                .is_some_and(|n| n.contains("ac1_already_passes") && n.contains(RED_MUST_FAIL_RULE)),
            "{:?}",
            retry.last_notes
        );
        assert_eq!(rerun(&retry), (Some("tests_already_pass"), None, 1));

        // Second red refusal falls back cleanly to staged RED and clears single_session.
        let next = retry.advance(Some(&refused), 0);
        assert_eq!(next.stage, RED);
        assert!(!next.single_session);
        assert_eq!(next.red_rewrites, 2);
        assert!(next.is_revision);
        assert!(
            next.last_notes
                .as_deref()
                .is_some_and(|n| n.contains("ac1_already_passes") && n.contains(RED_MUST_FAIL_RULE)),
            "{:?}",
            next.last_notes
        );
        assert_eq!(rerun(&next), (Some("tests_already_pass"), Some(SESSION), 1));
    }

    #[test]
    fn single_session_red_test_changed_with_reason_goes_to_red_review() {
        let s = State::initial_session(&[], 0);
        let review = s.advance(
            Some(&session_receipt(
                2,
                2,
                "assertion",
                SHA,
                Some(SHA2),
                true,
                Some("the test asserted an outdated error code"),
            )),
            0,
        );
        assert_eq!(review.stage, RED_REVIEW);
        assert_eq!(review.red_tests_sha256.as_deref(), Some(SHA));
        assert_eq!(review.proposed_red_tests_sha256.as_deref(), Some(SHA2));
        assert_eq!(
            review.proposed_red_change_reason.as_deref(),
            Some("the test asserted an outdated error code")
        );

        // Accepting the review advances straight to VERIFY (refactor was part of SESSION).
        let verify = review.advance(
            Some(&StepReceipt {
                review_approved: Some(true),
                ..ok(RED_REVIEW, CodingReceipt::default())
            }),
            0,
        );
        assert_eq!(verify.stage, VERIFY);
        assert_eq!(verify.red_tests_sha256.as_deref(), Some(SHA2));
        assert!(verify.red_tests_changed);

        // Rejecting the review sends single-session work back to SESSION.
        let rejected = review.advance(
            Some(&StepReceipt {
                review_approved: Some(false),
                ..ok(RED_REVIEW, CodingReceipt::default())
            }),
            0,
        );
        assert_eq!(rejected.stage, SESSION);
        assert_eq!(
            rerun(&rejected),
            (Some("needs_revision"), Some(RED_REVIEW), 1)
        );
    }

    #[test]
    fn single_session_shares_green_budget_for_debug_handoff() {
        let mut s = State::initial_session(&[], 0);
        for _ in 0..s.max_green_attempts {
            s = s.advance(
                Some(&session_receipt(
                    2,
                    2,
                    "assertion",
                    SHA,
                    Some(SHA),
                    false,
                    None,
                )),
                0,
            );
        }
        assert!(
            s.pending
                .as_ref()
                .is_some_and(|w| w.reason_code == NEEDS_DEBUG),
            "{:?}",
            s.pending
        );
        let retried = s.apply_human(Some(CHOICE_RETRY), Some("null pointer in parser"), 0);
        assert_eq!(retried.stage, SESSION);
        assert_eq!(rerun(&retried).0, Some("root_cause_given"));
    }

    #[test]
    fn direct_fix_starts_at_green_records_skipped_stages_and_completes_through_self_review() {
        for reason in [SENDBACK_DIFF_REVIEW, SENDBACK_PERSON_REVISION] {
            let s = State::initial_direct_fix(&[REVISION_LABEL.into()], 0, reason);
            assert_eq!(s.stage, GREEN);
            assert!(s.is_revision_run);
            assert_eq!(s.direct_fix_reason.as_deref(), Some(reason));
            assert_eq!(s.skipped_stages, vec![DESIGN, RED]);
            assert!(s.red_tests_sha256.is_none());

            let brief = s.brief();
            assert!(
                brief.contains("direct fix round (skipping `design` and `red`)"),
                "{brief}"
            );
            assert!(brief.contains("add or change tests as needed"), "{brief}");

            // Green may edit tests freely (no frozen red hash) as long as tests pass.
            let mut g = ok(GREEN, CodingReceipt::default());
            g.tests_passed = Some(true);
            let s = s.advance(Some(&g), 0);
            assert_eq!(s.stage, REFACTOR);
            assert!(s.brief().contains("without weakening tests"));

            let mut rf = ok(REFACTOR, CodingReceipt::default());
            rf.tests_passed = Some(true);
            let s = s.advance(Some(&rf), 0);
            assert_eq!(s.stage, VERIFY);

            // Verify failure still sends back to green (not weakened).
            let mut v_fail = ok(VERIFY, CodingReceipt::default());
            v_fail.tests_passed = Some(false);
            v_fail.tests_measured = true;
            let retry = s.advance(Some(&v_fail), 0);
            assert_eq!(retry.stage, GREEN);
            assert_eq!(rerun(&retry), (Some("tests_not_passing"), Some(VERIFY), 1));

            // Passing green after refactor_done returns directly to verify.
            let s = retry.advance(Some(&g), 0);
            assert_eq!(s.stage, VERIFY);

            let mut v_ok = ok(VERIFY, CodingReceipt::default());
            v_ok.tests_passed = Some(true);
            let s = s.advance(Some(&v_ok), 0);
            assert_eq!(s.stage, SELF_REVIEW);

            let mut sr = ok(SELF_REVIEW, CodingReceipt::default());
            sr.review_approved = Some(true);
            let done = s.advance(Some(&sr), 0);
            assert_eq!(done.stage, COMPLETE);
            let res = done.result();
            assert_eq!(res["skipped_stages"], json!(["design", "red"]));
            assert_eq!(res["sendback_reason"], json!(reason));
        }
    }

    #[test]
    fn direct_fix_with_unknown_reason_fails_closed_to_full_test_first() {
        for bad in ["", "completion_remediation", "not_done", "done_check"] {
            let s = State::initial_direct_fix(&[REVISION_LABEL.into()], 0, bad);
            assert_eq!(s.stage, DESIGN, "bad reason `{bad}` must not skip design");
            assert!(s.direct_fix_reason.is_none());
            assert!(s.skipped_stages.is_empty());
            assert!(s.result().get("skipped_stages").is_none());
            assert!(s.result().get("sendback_reason").is_none());
        }
    }

    #[test]
    fn single_session_missing_head_red_hash_revises_with_red_hash_missing() {
        let s = State::initial_session(&[], 0);
        // Red hash is present (from commit A), but head_red_tests_sha256 is None: must NOT
        // silently fall back to commit A's hash and pass; must revise with `red_hash_missing`.
        let r = session_receipt(2, 2, "assertion", SHA, None, true, None);
        let next = s.advance(Some(&r), 0);
        assert_eq!(next.stage, SESSION);
        assert!(next.is_revision);
        assert_eq!(rerun(&next), (Some("red_hash_missing"), None, 1));
        assert_eq!(next.last_notes.as_deref(), Some(RED_HASH_MISSING_NOTE));
    }

    #[test]
    fn single_session_red_refusal_clears_single_session_for_full_fallback() {
        let s = State::initial_session(&[], 0);
        let refused = session_receipt(2, 0, "assertion", SHA, Some(SHA), true, None);
        let retry = s.advance(Some(&refused), 0);
        assert_eq!(retry.stage, SESSION);
        assert!(retry.single_session);
        let at_red = retry.advance(Some(&refused), 0);
        assert_eq!(at_red.stage, RED);
        assert!(
            !at_red.single_session,
            "falling back from SESSION to RED must clear single_session"
        );

        // Full multi-step fallback path: RED -> GREEN -> REFACTOR -> VERIFY (fail -> GREEN) ->
        // VERIFY (pass -> SELF_REVIEW) -> COMPLETE.
        let mut red_ok = ok(
            RED,
            CodingReceipt {
                tests_written: Some(2),
                tests_failed: Some(2),
                fail_reason: Some("assertion".into()),
                red_tests_sha256: Some(SHA.into()),
                ..Default::default()
            },
        );
        red_ok
            .documents
            .push(DocSummary::of(DocKind::TestReport, "red failed"));
        let at_green = at_red.advance(Some(&red_ok), 0);
        assert_eq!(at_green.stage, GREEN);

        let mut green_ok = ok(
            GREEN,
            CodingReceipt {
                red_tests_sha256: Some(SHA.into()),
                ..Default::default()
            },
        );
        green_ok.tests_passed = Some(true);
        let at_refactor = at_green.advance(Some(&green_ok), 0);
        assert_eq!(at_refactor.stage, REFACTOR);

        let mut refactor_ok = ok(
            REFACTOR,
            CodingReceipt {
                red_tests_sha256: Some(SHA.into()),
                ..Default::default()
            },
        );
        refactor_ok.tests_passed = Some(true);
        let at_verify = at_refactor.advance(Some(&refactor_ok), 0);
        assert_eq!(at_verify.stage, VERIFY);

        // VERIFY failure on fallback path MUST go back to GREEN, not SESSION.
        let mut verify_fail = ok(
            VERIFY,
            CodingReceipt {
                red_tests_sha256: Some(SHA.into()),
                ..Default::default()
            },
        );
        verify_fail.tests_passed = Some(false);
        let retry_green = at_verify.advance(Some(&verify_fail), 0);
        assert_eq!(retry_green.stage, GREEN);

        let at_verify2 = retry_green.advance(Some(&green_ok), 0);
        assert_eq!(at_verify2.stage, VERIFY);

        // VERIFY pass on fallback path MUST go to SELF_REVIEW, not COMPLETE.
        let mut verify_ok = ok(
            VERIFY,
            CodingReceipt {
                red_tests_sha256: Some(SHA.into()),
                ..Default::default()
            },
        );
        verify_ok.tests_passed = Some(true);
        let at_self_review = at_verify2.advance(Some(&verify_ok), 0);
        assert_eq!(at_self_review.stage, SELF_REVIEW);

        let mut sr_ok = ok(
            SELF_REVIEW,
            CodingReceipt {
                red_tests_sha256: Some(SHA.into()),
                ..Default::default()
            },
        );
        sr_ok.review_approved = Some(true);
        let done = at_self_review.advance(Some(&sr_ok), 0);
        assert_eq!(done.stage, COMPLETE);
    }

    #[test]
    fn single_session_verify_tests_not_run_routes_to_session_not_evidence_missing() {
        let s = State::initial_session(&[], 0);
        let r = session_receipt(2, 2, "assertion", SHA, Some(SHA), true, None);
        let at_verify = s.advance(Some(&r), 0);
        assert_eq!(at_verify.stage, VERIFY);
        assert!(at_verify.single_session);

        // Deterministic VERIFY when the test command could not start (`!ran(o)`): empty checks,
        // `tests_passed: None`, `status: Succeeded`. Must route VERIFY -> SESSION with
        // `TESTS_NOT_RUN` (never loop VERIFY -> VERIFY on `evidence_missing`).
        let not_started = StepReceipt {
            tests_passed: None,
            coding: Some(CodingReceipt {
                red_tests_sha256: Some(SHA.into()),
                ..Default::default()
            }),
            ..StepReceipt::succeeded()
        };
        let next = at_verify.advance(Some(&not_started), 0);
        assert_eq!(next.stage, SESSION);
        assert_eq!(rerun(&next), (Some(TESTS_NOT_RUN), Some(VERIFY), 1));
    }

    #[test]
    fn single_session_direct_fix_skips_design_and_red_and_completes_through_verify() {
        for reason in [SENDBACK_DIFF_REVIEW, SENDBACK_PERSON_REVISION] {
            let s = State::initial_session_direct_fix(&[REVISION_LABEL.into()], 0, reason);
            assert_eq!(s.stage, SESSION);
            assert!(s.single_session);
            assert!(s.is_revision_run);
            assert_eq!(s.direct_fix_reason.as_deref(), Some(reason));
            assert_eq!(s.skipped_stages, vec![DESIGN, RED]);
            assert!(s.red_tests_sha256.is_none());

            let brief = s.brief();
            assert_eq!(
                stage_prompt_for(SESSION, false, true),
                Some(("developer", "implement-fix"))
            );
            assert!(
                brief.contains("Use the developer `implement-fix` prompt."),
                "{brief}"
            );
            assert!(!brief.contains("implement-tdd"), "{brief}");
            assert!(!brief.contains("commit A"), "{brief}");
            assert!(
                brief.contains("direct fix round (skipping `design` and `red`)"),
                "{brief}"
            );

            // Failing tests revise SESSION (never fall back to RED).
            let fail = StepReceipt {
                tests_passed: Some(false),
                tests_measured: true,
                coding: Some(CodingReceipt {
                    checks: Some(
                        DIRECT_FIX_SESSION_CHECKS
                            .iter()
                            .map(|id| CodingCheck {
                                id: (*id).into(),
                                status: "done".into(),
                                evidence: "checked against the project's test run".into(),
                            })
                            .collect(),
                    ),
                    ..Default::default()
                }),
                ..StepReceipt::succeeded()
            };
            let retried = s.advance(Some(&fail), 0);
            assert_eq!(retried.stage, SESSION);
            assert_eq!(rerun(&retried), (Some("tests_not_passing"), None, 1));

            // Passing HEAD goes straight to deterministic VERIFY without requiring red_tests_sha256.
            let mut pass = fail.clone();
            pass.tests_passed = Some(true);
            let at_verify = retried.advance(Some(&pass), 0);
            assert_eq!(at_verify.stage, VERIFY);
            assert!(at_verify.single_session);

            // VERIFY failure returns to SESSION.
            let mut v_fail = StepReceipt {
                tests_passed: Some(false),
                coding: Some(CodingReceipt {
                    checks: Some(
                        SINGLE_SESSION_VERIFY_CHECKS
                            .iter()
                            .map(|id| CodingCheck {
                                id: (*id).into(),
                                status: "done".into(),
                                evidence: "checked against the project's test run".into(),
                            })
                            .collect(),
                    ),
                    ..Default::default()
                }),
                ..StepReceipt::succeeded()
            };
            let back = at_verify.advance(Some(&v_fail), 0);
            assert_eq!(back.stage, SESSION);

            // Passing VERIFY completes without SELF_REVIEW and records skipped_stages + sendback_reason.
            let at_verify2 = back.advance(Some(&pass), 0);
            v_fail.tests_passed = Some(true);
            let done = at_verify2.advance(Some(&v_fail), 0);
            assert_eq!(done.stage, COMPLETE);
            let res = done.result();
            assert_eq!(res["skipped_stages"], json!(["design", "red"]));
            assert_eq!(res["sendback_reason"], json!(reason));
        }

        // Unknown reason fails closed to full test-first DESIGN.
        for bad in ["", "completion_remediation", "not_done"] {
            let s = State::initial_session_direct_fix(&[REVISION_LABEL.into()], 0, bad);
            assert_eq!(s.stage, DESIGN);
            assert!(!s.single_session);
            assert!(s.direct_fix_reason.is_none());
            assert!(s.skipped_stages.is_empty());
        }
    }

    /// Gridcalc run 10: verify failed three times with `step_failed` while the tests pass. No
    /// test failed, so no debug run: the same result throughout asks the person.
    #[test]
    fn a_failed_verify_with_nothing_failing_asks_the_person_and_starts_no_debug_run() {
        let mut ref_ok = ok(
            REFACTOR,
            CodingReceipt {
                red_tests_sha256: Some(SHA.into()),
                ..Default::default()
            },
        );
        ref_ok.tests_passed = Some(true);
        let mut s = at_green();
        s = s.advance(Some(&green(true, SHA)), 0);
        s = s.advance(Some(&ref_ok), 0);
        assert_eq!(s.stage, VERIFY);
        for _ in 0..DEFAULT_MAX_GREEN_ATTEMPTS {
            s = s.advance(Some(&StepReceipt::with_status(Status::Failed)), 0);
            if s.pending.is_none() && s.stage == GREEN {
                // The refactor is done: green goes straight back to verify.
                s = s.advance(Some(&green(true, SHA)), 0);
                assert_eq!(s.stage, VERIFY);
            }
        }
        assert_eq!(s.failures[GREEN], ["verify:step_failed"; 3]);
        assert!(s.measured_failures.is_empty());
        let w = s.pending.as_ref().expect("the person is asked");
        assert_eq!(w.reason_code, RETRIES_EXHAUSTED);
        assert!(w.question.contains("verification failed"), "{}", w.question);
    }

    /// A test whose title Tamma cannot read as written (a `${…}` title with little fixed text,
    /// a variable, no title) cannot be told from an old test, so red is refused as `unnamed`
    /// and the run falls back to staged red. Every prompt that writes tests asks for static
    /// titles, in the same words.
    #[test]
    fn test_writing_prompts_ask_for_static_test_titles() {
        const RULE: &str = "Give every test a plain static string literal title: never `${...}` template interpolation, a loop variable or a computed title, and never an unnamed test, since Tamma tells new tests from old ones by their titles and refuses red when it cannot name a failing test.";
        let session_goal = State::initial_session(&[], 0).goal();
        assert!(session_goal.contains(RULE), "{session_goal}");
        let mut red_state = State::initial(&[], 0);
        red_state.stage = RED.into();
        let red_goal = red_state.goal();
        assert!(red_goal.contains(RULE), "{red_goal}");
        assert!(
            crate::role_prompts::IMPLEMENT_TDD_PROMPT.contains(RULE),
            "{}",
            crate::role_prompts::IMPLEMENT_TDD_PROMPT
        );
    }

    #[test]
    fn test_writing_prompts_forbid_reading_git_history_or_external_files() {
        let session_goal = State::initial_session(&[], 0).goal();
        assert!(
            session_goal.contains("git history")
                && session_goal.contains("files outside the project"),
            "{session_goal}"
        );
        let mut red_state = State::initial(&[], 0);
        red_state.stage = RED.into();
        let red_goal = red_state.goal();
        assert!(
            red_goal.contains("git history") && red_goal.contains("files outside the project"),
            "{red_goal}"
        );
        assert!(
            crate::role_prompts::IMPLEMENT_TDD_PROMPT.contains("git history")
                && crate::role_prompts::IMPLEMENT_TDD_PROMPT.contains("files outside the project"),
        );
    }

    // ── Self-review findings (the rules of Tamma PR #739) ────────────────

    fn issue(id: &str, severity: &str, category: &str) -> ReviewIssue {
        ReviewIssue {
            id: id.into(),
            severity: severity.into(),
            category: category.into(),
            assessment: None,
        }
    }

    fn at_self_review() -> State {
        let s = at_verify().advance(
            Some(&StepReceipt {
                tests_passed: Some(true),
                lint_passed: Some(true),
                ..ok(VERIFY, hashed())
            }),
            0,
        );
        assert_eq!(s.stage, SELF_REVIEW);
        s
    }

    /// A self-review with the tests green that reports `issues`.
    fn self_review(approved: bool, issues: Vec<ReviewIssue>) -> StepReceipt {
        StepReceipt {
            tests_passed: Some(true),
            review_approved: Some(approved),
            review_issues: Some(issues),
            ..ok(SELF_REVIEW, hashed())
        }
    }

    /// A run sent back to green by self-review goes through green and verify to self-review again.
    fn back_to_self_review(s: State) -> State {
        assert_eq!(s.stage, GREEN, "{:?}", s.failures);
        let s = s.advance(Some(&green(true, SHA)), 0);
        assert_eq!(s.stage, VERIFY);
        let s = s.advance(
            Some(&StepReceipt {
                tests_passed: Some(true),
                lint_passed: Some(true),
                ..ok(VERIFY, hashed())
            }),
            0,
        );
        assert_eq!(s.stage, SELF_REVIEW);
        s
    }

    /// Plays one self-review round per entry, going back through green between them, until the
    /// run leaves the loop (it completes, or asks the person).
    fn rounds(rounds: &[(bool, Vec<ReviewIssue>)]) -> State {
        let mut s = at_self_review();
        for (i, (approved, issues)) in rounds.iter().enumerate() {
            if i > 0 {
                s = back_to_self_review(s);
            }
            s = s.advance(Some(&self_review(*approved, issues.clone())), 0);
            if s.stage != GREEN || s.pending.is_some() {
                break;
            }
        }
        s
    }

    /// Benchmark cmp7: each self-review raised a new edge case nobody asked for (floating-point
    /// cancellation in SUM, then in AVERAGE, then a NaN sort key) with the tests green, and
    /// rejected the work every time until the run ran out of attempts. An edge case is a note.
    #[test]
    fn cmp7_new_edge_cases_with_green_tests_complete_with_notes() {
        let s = rounds(&[
            (false, vec![issue("sum-fp-cancel", "major", "edge_case")]),
            (false, vec![issue("avg-fp-cancel", "major", "edge_case")]),
            (false, vec![issue("nan-sort-key", "major", "edge_case")]),
        ]);
        assert_eq!(s.stage, COMPLETE, "{:?} {:?}", s.failures, s.pending);
        assert_eq!(s.reason_code.as_deref(), Some("completed"));
        assert_eq!(
            s.review_notes,
            [issue("sum-fp-cancel", "major", "edge_case")]
        );
        let result = s.result();
        assert_eq!(result["review_notes"][0]["id"], "sum-fp-cancel");
        assert_eq!(result["review_notes"][0]["category"], "edge_case");
    }

    #[test]
    fn a_major_finding_tied_to_a_criterion_the_plan_or_a_regression_blocks() {
        for category in ["acceptance", "plan", "regression"] {
            for severity in ["major", "blocking", "high"] {
                let s = at_self_review().advance(
                    Some(&self_review(false, vec![issue("f1", severity, category)])),
                    0,
                );
                assert_eq!(s.stage, GREEN, "{severity} {category}");
                assert_eq!(
                    rerun(&s),
                    (Some("self_review_blocking"), Some(SELF_REVIEW), 1)
                );
                let notes = s.last_notes.clone().unwrap_or_default();
                assert!(
                    notes.contains(&format!("f1 ({severity}, {category})")),
                    "{notes}"
                );
            }
            // A minor one is a note.
            let s = at_self_review().advance(
                Some(&self_review(false, vec![issue("f1", "minor", category)])),
                0,
            );
            assert_eq!(s.stage, COMPLETE, "minor {category}");
        }
    }

    #[test]
    fn a_security_finding_blocks_at_any_severity_even_when_approved() {
        for severity in ["nit", "minor", "major"] {
            let s = at_self_review().advance(
                Some(&self_review(
                    true,
                    vec![issue("sec-1", severity, "security")],
                )),
                0,
            );
            assert_eq!(s.stage, GREEN, "{severity}");
            assert_eq!(rerun(&s).0, Some("self_review_blocking"));
        }
    }

    #[test]
    fn a_blocked_round_names_its_notes_and_the_next_round_rechecks_only_the_earlier_ids() {
        let s = at_self_review().advance(
            Some(&self_review(
                false,
                vec![
                    issue("ac2-empty", "major", "acceptance"),
                    issue("naming", "nit", "style"),
                ],
            )),
            0,
        );
        assert_eq!(s.stage, GREEN);
        assert_eq!(s.review_notes, [issue("naming", "nit", "style")]);
        let notes = s.last_notes.clone().unwrap_or_default();
        assert!(
            notes.contains("Noted, not required now: naming (nit, style)"),
            "{notes}"
        );
        let again = back_to_self_review(s);
        let brief = again.brief();
        assert!(
            brief.contains("Re-check every earlier finding (ac2-empty) and keep their ids"),
            "{brief}"
        );
        assert!(brief.contains(SELF_REVIEW_RULES), "{brief}");
        // The first round has no re-check line.
        assert!(!at_self_review().brief().contains("This is a re-check"));
    }

    #[test]
    fn failing_tests_at_self_review_still_go_back_to_green() {
        let s = at_self_review().advance(
            Some(&StepReceipt {
                tests_passed: Some(false),
                ..self_review(false, vec![issue("x", "minor", "style")])
            }),
            0,
        );
        assert_eq!(s.stage, GREEN);
        assert_eq!(rerun(&s).0, Some("self_review_tests_regressed"));
    }

    #[test]
    fn without_a_finding_list_an_approval_completes_and_a_rejection_is_a_setback() {
        let mut rejected = self_review(false, Vec::new());
        rejected.review_issues = None;
        let s = at_self_review().advance(Some(&rejected), 0);
        assert_eq!(s.stage, GREEN);
        assert_eq!(rerun(&s).0, Some("self_review_no_ids"));
        rejected.review_approved = Some(true);
        let s = at_self_review().advance(Some(&rejected), 0);
        assert_eq!(s.stage, COMPLETE);
    }

    /// A checklist item the review marks failed is not a missing-evidence gap when the finding
    /// list says what failed (the cell's `failedIsGap: false`), and an approved self-review is
    /// judged by its JSON `review_approved` + `review_issues` and Tamma's own recorded checks
    /// rather than re-running for `evidence_missing` when prose or a non-blocking check fails.
    #[test]
    fn a_failed_checklist_item_explained_by_the_findings_is_not_a_gap() {
        let mut r = self_review(false, vec![issue("nan", "major", "edge_case")]);
        let checks = r.coding.as_mut().and_then(|c| c.checks.as_mut()).unwrap();
        checks[0].status = "failed".into();
        let s = at_self_review().advance(Some(&r), 0);
        assert_eq!(s.stage, COMPLETE, "{:?}", s.last_notes);
        // An approving review with only non-blocking notes completes instead of looping on
        // `evidence_missing` even when a checklist item is marked failed or omitted.
        r.review_approved = Some(true);
        let s = at_self_review().advance(Some(&r), 0);
        assert_eq!(s.stage, COMPLETE, "{:?}", s.last_notes);
        assert!(s.rerun.is_none(), "{:?}", s.rerun);
    }

    /// Reproduces v0.1.69 Astra benchmark turns 46–51: `self_review` returned
    /// `review_approved: true` with 3 minor issues and `"docs": "failed"` / `"tests": "failed"`
    /// in its prose checklist (or omitted checks altogether) while Tamma's own recorded test run
    /// passed (`tests_passed: Some(true)`). It must complete immediately without looping on
    /// `evidence_missing`, while blocking issues or failing recorded tests still send back.
    #[test]
    fn approved_self_review_turns_46_to_51_completes_without_evidence_missing_loop() {
        // Turn 46: review_approved = true, 3 minor non-blocking issues, "docs": "failed"
        let mut turn_46 = self_review(
            true,
            vec![
                issue("series-move-comment", "minor", "style"),
                issue("error-wording", "minor", "style"),
                issue("doc-note", "minor", "style"),
            ],
        );
        if let Some(checks) = turn_46.coding.as_mut().and_then(|c| c.checks.as_mut()) {
            for chk in checks.iter_mut() {
                if chk.id == "docs" || chk.id == "tests" {
                    chk.status = "failed".into();
                }
            }
        }
        let s = at_self_review().advance(Some(&turn_46), 0);
        assert_eq!(
            s.stage, COMPLETE,
            "approved self_review with minor issues and failed prose checks must complete: {:?}",
            s.last_notes
        );
        assert!(s.rerun.is_none(), "{:?}", s.rerun);
        assert_eq!(s.review_notes.len(), 3);

        // Approved self_review with no prose checklist items at all (checks: None) also completes
        // when Tamma's recorded tests passed.
        let mut no_checks = self_review(true, vec![]);
        if let Some(c) = no_checks.coding.as_mut() {
            c.checks = None;
        }
        let s_no_checks = at_self_review().advance(Some(&no_checks), 0);
        assert_eq!(
            s_no_checks.stage, COMPLETE,
            "approved self_review without prose checks must complete: {:?}",
            s_no_checks.last_notes
        );

        // Guardrails remain intact: a blocking issue or failing recorded tests still route to GREEN.
        let blocking = self_review(true, vec![issue("ac-1", "major", "acceptance")]);
        let s_block = at_self_review().advance(Some(&blocking), 0);
        assert_eq!(s_block.stage, GREEN);

        let mut failed_tests = self_review(true, vec![]);
        failed_tests.tests_passed = Some(false);
        let s_fail = at_self_review().advance(Some(&failed_tests), 0);
        assert_eq!(s_fail.stage, GREEN);
    }

    // ── Progress-based self-review (Tamma PR #743's rule) ────────────────

    /// A self-review round as Tamma measured it: its findings, the test count and the change.
    fn reviewed(
        approved: bool,
        issues: Option<Vec<ReviewIssue>>,
        tests: u32,
        change: &str,
    ) -> StepReceipt {
        let mut r = StepReceipt {
            tests_passed: Some(true),
            review_approved: Some(approved),
            review_issues: issues,
            ..ok(SELF_REVIEW, hashed())
        };
        let c = r.coding.get_or_insert_with(Default::default);
        c.tests_total = Some(tests);
        c.change_sha256 = Some(change.into());
        r
    }

    /// Plays self-review rounds (going back through green between them) until the run leaves
    /// the loop: it completes, waits on someone, or stops.
    fn review_rounds(rounds: Vec<StepReceipt>) -> State {
        let mut s = at_self_review();
        for (i, r) in rounds.into_iter().enumerate() {
            if i > 0 {
                s = back_to_self_review(s);
            }
            s = s.advance(Some(&r), 0);
            if s.stage != GREEN || s.pending.is_some() {
                break;
            }
        }
        s
    }

    fn rate(impact: &str, probability: &str, severity: &str) -> Assessment {
        Assessment {
            impact: impact.into(),
            probability: probability.into(),
            severity: severity.into(),
            workaround: Some(true),
            detectable: None,
            reversible: None,
            by_design: false,
            impact_reason: "IMPACT_WHY".into(),
            probability_reason: "PROB_WHY".into(),
            severity_reason: "SEV_WHY".into(),
        }
    }

    /// A major acceptance finding with a rating.
    fn rated(id: &str, a: Assessment) -> ReviewIssue {
        ReviewIssue {
            assessment: Some(a),
            ..issue(id, "major", "acceptance")
        }
    }

    /// The same finding after a fix and after a different approach: stuck.
    fn stuck_on(f: ReviewIssue) -> State {
        let s = review_rounds(vec![
            reviewed(false, Some(vec![f.clone()]), 40, "c1"),
            reviewed(false, Some(vec![f.clone()]), 41, "c2"),
            reviewed(false, Some(vec![f]), 42, "c3"),
        ]);
        assert_eq!(
            s.pending.as_ref().map(|w| w.reason_code.as_str()),
            Some(REVIEW_STUCK),
            "{:?}",
            s.review_tried
        );
        s
    }

    fn option_ids(s: &State) -> Vec<String> {
        s.pending
            .as_ref()
            .unwrap()
            .options
            .iter()
            .map(|o| o.id.clone())
            .collect()
    }

    fn answer(s: &State, by: &str, choice: &str, text: Option<&str>) -> State {
        let mut s = s.clone();
        s.review_answer_by = Some(by.into());
        s.apply_human(Some(choice), text, 0)
    }

    /// Benchmark cmp7: every round fixed its finding and found the next one (SUM, then AVERAGE,
    /// then a NaN sort key), the tests grew 40 → 42 → 44, and the run still stopped after three
    /// attempts. Each round made progress, so the run goes on until the review approves.
    #[test]
    fn cmp7_a_run_that_fixes_each_finding_goes_on_until_the_review_approves() {
        let s = review_rounds(vec![
            reviewed(
                false,
                Some(vec![issue("sum-fp", "major", "acceptance")]),
                40,
                "c1",
            ),
            reviewed(
                false,
                Some(vec![issue("avg-fp", "major", "acceptance")]),
                42,
                "c2",
            ),
            reviewed(
                false,
                Some(vec![issue("nan-sort", "major", "acceptance")]),
                44,
                "c3",
            ),
            reviewed(true, Some(vec![]), 46, "c4"),
        ]);
        assert_eq!(s.stage, COMPLETE, "{:?} {:?}", s.failures, s.pending);
        let verdicts: Vec<&str> = s.review_tried.iter().map(|r| r.verdict.as_str()).collect();
        assert_eq!(verdicts, ["progress", "progress", "progress"]);
        assert!(s.review_tried[1..]
            .iter()
            .all(|r| r.tests_count_check == "checked" && r.change_check == "checked"));
    }

    #[test]
    fn each_no_progress_round_first_takes_a_different_approach_then_is_stuck() {
        let f = || issue("sum-fp", "major", "acceptance");
        let g = || issue("other", "major", "acceptance");
        for (second, reason) in [
            (
                reviewed(false, Some(vec![f()]), 41, "c2"),
                review_loop::FINDING_REPEATED,
            ),
            (
                reviewed(false, Some(vec![g()]), 39, "c2"),
                review_loop::TESTS_REGRESSED,
            ),
            (
                reviewed(false, Some(vec![g()]), 41, "c1"),
                review_loop::NO_CHANGE,
            ),
            (
                StepReceipt {
                    tests_passed: Some(false),
                    ..reviewed(false, Some(vec![g()]), 41, "c2")
                },
                review_loop::TESTS_REGRESSED,
            ),
            (reviewed(false, None, 41, "c2"), review_loop::NO_IDS),
        ] {
            let s = review_rounds(vec![reviewed(false, Some(vec![f()]), 40, "c1"), second]);
            assert_eq!(s.stage, GREEN, "{reason}");
            assert_eq!(rerun(&s).0, Some(format!("self_review_{reason}").as_str()));
            let notes = s.last_notes.clone().unwrap_or_default();
            assert!(
                notes.starts_with("The previous fix was rejected: ")
                    && notes.contains("take a different approach"),
                "{notes}"
            );
            // No progress again right after: stuck.
            let s = s.advance(Some(&green(true, SHA)), 0);
            let s = s.advance(
                Some(&StepReceipt {
                    tests_passed: Some(true),
                    lint_passed: Some(true),
                    ..ok(VERIFY, hashed())
                }),
                0,
            );
            let s = s.advance(Some(&reviewed(false, Some(vec![f()]), 41, "c3")), 0);
            assert_eq!(
                s.pending.as_ref().map(|w| w.reason_code.as_str()),
                Some(REVIEW_STUCK),
                "{reason}"
            );
        }
    }

    #[test]
    fn a_repeat_followed_by_a_successful_alternative_goes_on() {
        let s = review_rounds(vec![
            reviewed(
                false,
                Some(vec![issue("sum-fp", "major", "acceptance")]),
                40,
                "c1",
            ),
            reviewed(
                false,
                Some(vec![issue("sum-fp", "major", "acceptance")]),
                41,
                "c2",
            ),
            reviewed(
                false,
                Some(vec![issue("avg-fp", "major", "acceptance")]),
                42,
                "c3",
            ),
            reviewed(true, Some(vec![]), 43, "c4"),
        ]);
        assert_eq!(s.stage, COMPLETE, "{:?}", s.review_tried);
        let verdicts: Vec<&str> = s.review_tried.iter().map(|r| r.verdict.as_str()).collect();
        assert_eq!(verdicts, ["progress", "try_different", "progress"]);
    }

    #[test]
    fn findings_that_alternate_are_stuck_not_left_to_the_cap() {
        let a = || Some(vec![issue("a", "major", "acceptance")]);
        let b = || Some(vec![issue("b", "major", "acceptance")]);
        let s = review_rounds(vec![
            reviewed(false, a(), 40, "c1"),
            reviewed(false, b(), 41, "c2"),
            reviewed(false, a(), 42, "c3"),
            reviewed(false, b(), 43, "c4"),
        ]);
        assert_eq!(
            s.pending.as_ref().map(|w| w.reason_code.as_str()),
            Some(REVIEW_STUCK)
        );
    }

    #[test]
    fn the_round_cap_is_a_runaway_guard_with_its_own_reason() {
        let mut s = at_self_review();
        s.max_review_rounds = 3;
        let mut n = 0;
        while s.pending.is_none() {
            if n > 0 {
                s = back_to_self_review(s);
            }
            s = s.advance(
                Some(&reviewed(
                    false,
                    Some(vec![issue(&format!("f{n}"), "major", "acceptance")]),
                    40 + n,
                    &format!("c{n}"),
                )),
                0,
            );
            n += 1;
            assert!(n <= 4, "the cap never asked");
        }
        let w = s.pending.as_ref().unwrap();
        assert_eq!(w.reason_code, ROUND_CAP_REACHED);
        assert_eq!(n, 4);
        assert!(w.question.contains("runaway guard"), "{}", w.question);
        assert!(!w.question.contains("stuck"), "{}", w.question);
        // A direction starts the count again.
        let s = answer(
            &s,
            BY_PERSON,
            CHOICE_RETRY,
            Some("Keep going, the end is near."),
        );
        assert_eq!(s.stage, GREEN);
        assert_eq!(s.review_loop.as_ref().unwrap().rounds, 0);
    }

    #[test]
    fn the_card_shows_the_assessment_and_every_option_the_recommended_first() {
        // Low and unlikely: a known issue first. The reviewer called it major,
        // and that is a floor: priority p1, so it is fixed next.
        let s = stuck_on(rated("cosmetic-x", rate("cosmetic", "rare", "trivial")));
        assert_eq!(
            option_ids(&s),
            [
                CHOICE_KNOWN_ISSUE_FIX_NEXT,
                CHOICE_KNOWN_ISSUE,
                CHOICE_RETRY,
                CHOICE_TECH_DEBT_FIX_NEXT,
                CHOICE_TECH_DEBT,
                CHOICE_ABORT
            ]
        );
        let q = &s.pending.as_ref().unwrap().question;
        assert!(
            q.contains("cosmetic-x: impact cosmetic (IMPACT_WHY); probability rare (PROB_WHY)"),
            "{q}"
        );
        assert!(
            q.contains("Recommended: record as a known issue, fix_next."),
            "{q}"
        );
        assert!(q.contains("Tried: round 1: progress; round 2: try_different (finding_repeated); round 3: stuck (finding_repeated)."), "{q}");
        assert!(q.contains("untrusted"), "{q}");
        // Real impact but unlikely, rated major: tech debt, fixed next.
        let s = stuck_on(rated("sum-fp", rate("broken_feature", "rare", "major")));
        assert_eq!(
            option_ids(&s)[..3],
            [CHOICE_TECH_DEBT_FIX_NEXT, CHOICE_TECH_DEBT, CHOICE_RETRY]
        );
        // Critical: a direction first; the person may still accept it.
        let s = stuck_on(rated("loss", rate("data_loss", "common", "critical")));
        assert_eq!(option_ids(&s)[0], CHOICE_RETRY);
        assert!(option_ids(&s).contains(&CHOICE_TECH_DEBT.to_owned()));
        assert!(s
            .pending
            .as_ref()
            .unwrap()
            .question
            .contains("only a person can accept"));
    }

    #[test]
    fn a_direction_resumes_the_loop_and_reaches_the_next_fix_and_review() {
        let s = stuck_on(rated("sum-fp", rate("broken_feature", "rare", "major")));
        let direction = "Sum in integer cents, then format once.";
        let s = answer(&s, BY_ORCHESTRATOR, CHOICE_RETRY, Some(direction));
        assert_eq!(s.stage, GREEN);
        assert!(s.pending.is_none());
        assert_eq!(s.review_orc_directions, 1);
        assert_eq!(
            s.review_resolutions
                .last()
                .map(|r| (r.decision.as_str(), r.by.as_str())),
            Some(("direction", BY_ORCHESTRATOR))
        );
        assert!(s.brief().contains(direction), "{}", s.brief());
        let notes = s.last_notes.clone().unwrap();
        assert!(
            notes.starts_with("The self-review loop was stuck. Direction from the Orchestrator: "),
            "{notes}"
        );
        let again = back_to_self_review(s);
        assert!(
            again.brief().contains(&format!(
                "direction from the Orchestrator: \"{direction}\". It does not change what blocks"
            )),
            "{}",
            again.brief()
        );
        // The same finding coming back after the direction still counts against it.
        let again = again.advance(
            Some(&reviewed(
                false,
                Some(vec![rated(
                    "sum-fp",
                    rate("broken_feature", "rare", "major"),
                )]),
                43,
                "c4",
            )),
            0,
        );
        assert_eq!(rerun(&again).0, Some("self_review_finding_repeated"));
    }

    #[test]
    fn a_replan_goes_back_to_design_with_the_direction() {
        let s = stuck_on(rated("sum-fp", rate("broken_feature", "rare", "major")));
        let s = answer(
            &s,
            BY_ORCHESTRATOR,
            CHOICE_REPLAN,
            Some("Model money as integer cents."),
        );
        assert_eq!(s.stage, DESIGN);
        assert!(s
            .last_notes
            .as_deref()
            .unwrap()
            .contains("Write new design notes that follow it; keep the red tests."));
        assert_eq!(s.review_resolutions.last().unwrap().decision, "replan");
    }

    #[test]
    fn done_with_a_known_issue_or_tech_debt_completes_with_the_decision_recorded() {
        let s = stuck_on(rated("sum-fp", rate("broken_feature", "rare", "major")));
        let done = answer(
            &s,
            BY_ORCHESTRATOR,
            CHOICE_TECH_DEBT_FIX_NEXT,
            Some("Round to cents at the edge."),
        );
        assert_eq!(done.stage, COMPLETE);
        let r = done.result();
        assert_eq!(
            (
                r["deferred_as"].as_str(),
                r["fix_when"].as_str(),
                r["deferred_by"].as_str(),
                r["priority"].as_str()
            ),
            (
                Some("tech_debt"),
                Some("fix_next"),
                Some("orchestrator"),
                Some("p1")
            )
        );
        assert_eq!(r["outcome"], "done_tech_debt");
        assert_eq!(
            r["review_decision"]["assessment"][0]["impact_reason"],
            "IMPACT_WHY"
        );
        assert_eq!(r["review_notes"][0]["id"], "sum-fp");
        assert!(done.message.as_deref().unwrap().contains("fix queued next"));
        let ki = answer(&s, BY_PERSON, CHOICE_KNOWN_ISSUE, None);
        let r = ki.result();
        assert_eq!(
            (
                r["deferred_as"].as_str(),
                r["fix_when"].as_str(),
                r["deferred_by"].as_str()
            ),
            (Some("known_issue"), Some("backlog"), Some("person"))
        );
        assert_eq!(r["outcome"], "done_known_issue");
    }

    #[test]
    fn only_an_explicit_cancel_cancels_and_a_direction_needs_text() {
        let s = stuck_on(rated("sum-fp", rate("broken_feature", "rare", "major")));
        for (choice, text, says) in [
            (CHOICE_RETRY, None, "A direction needs text"),
            ("aprove", None, "\"aprove\" is not one of the options"),
            ("", None, "No option was chosen"),
        ] {
            let again = answer(&s, BY_PERSON, choice, text);
            let w = again.pending.as_ref().expect("asks again");
            assert_eq!(w.reason_code, REVIEW_STUCK);
            assert!(w.question.starts_with(says), "{}", w.question);
            assert_ne!(w.wait_id, s.pending.as_ref().unwrap().wait_id);
        }
        let stopped = answer(&s, BY_PERSON, CHOICE_ABORT, None);
        assert_eq!(stopped.stage, HALT);
        assert_eq!(
            stopped.review_resolutions.last().unwrap().decision,
            "cancel"
        );
    }

    #[test]
    fn the_orchestrator_decides_only_within_its_authority() {
        let s = stuck_on(rated("sum-fp", rate("broken_feature", "rare", "major")));
        assert!(s.orchestrator_can_settle());
        assert!(s
            .orchestrator_may_decide(CHOICE_ABORT, Some("stop"))
            .unwrap_err()
            .contains("Only the person can cancel"));
        assert!(s
            .orchestrator_may_decide(CHOICE_RETRY, None)
            .unwrap_err()
            .contains("needs text"));
        assert!(s
            .orchestrator_may_decide(CHOICE_RETRY, Some("do x"))
            .is_ok());
        assert!(
            s.orchestrator_may_decide(CHOICE_TECH_DEBT, None).is_ok(),
            "the recommendation needs no reason"
        );
        // Going against the recommendation needs a reason.
        assert!(s
            .orchestrator_may_decide(CHOICE_KNOWN_ISSUE, None)
            .unwrap_err()
            .contains("needs your reason"));
        assert!(s
            .orchestrator_may_decide(CHOICE_KNOWN_ISSUE, Some("by design: cents only"))
            .is_ok());
        // One direction per run.
        let mut used = s.clone();
        used.review_orc_directions = 1;
        assert!(used
            .orchestrator_may_decide(CHOICE_RETRY, Some("again"))
            .unwrap_err()
            .contains("one direction"));
        assert!(
            used.orchestrator_can_settle(),
            "it can still accept non-critical findings"
        );
        // Critical, or unrated: never accepted as done by the Orchestrator.
        let c = stuck_on(rated("loss", rate("data_loss", "common", "major")));
        assert!(c
            .orchestrator_may_decide(CHOICE_TECH_DEBT, Some("ship it"))
            .unwrap_err()
            .contains("only a person can accept"));
        assert!(c
            .orchestrator_may_decide(CHOICE_RETRY, Some("use a transaction"))
            .is_ok());
        let unrated = stuck_on(issue("x", "major", "acceptance"));
        assert!(unrated
            .orchestrator_may_decide(CHOICE_KNOWN_ISSUE, Some("fine"))
            .is_err());
        let mut done_with_it = c.clone();
        done_with_it.review_orc_directions = 1;
        assert!(!done_with_it.orchestrator_can_settle());
    }

    #[test]
    fn the_reviewers_view_is_a_floor_security_is_critical() {
        // The reviewer rated it trivial and cosmetic; the category is security: critical.
        let f = ReviewIssue {
            assessment: Some(rate("cosmetic", "theoretical", "trivial")),
            ..issue("sql-inject", "minor", "appsec")
        };
        let s = stuck_on(f);
        assert!(s.review_needs_person_to_accept());
        assert!(s
            .orchestrator_may_decide(CHOICE_KNOWN_ISSUE, Some("unlikely"))
            .is_err());
        assert_eq!(option_ids(&s)[0], CHOICE_RETRY);
        // The person may still accept it: recorded as theirs.
        let done = answer(
            &s,
            BY_PERSON,
            CHOICE_KNOWN_ISSUE,
            Some("Internal tool, no user input."),
        );
        assert_eq!(done.stage, COMPLETE);
        assert_eq!(done.result()["priority"], "p0");
    }

    #[test]
    fn only_a_persons_direction_may_drop_a_critical_or_security_finding() {
        // The Orchestrator's direction cannot make the reviewer drop a security finding as out
        // of scope: under it every critical or security finding still blocks.
        let s = stuck_on(rated("sqli", rate("security", "rare", "major")));
        let direction = "Only fix the report page; leave the query layer.";
        let orc = back_to_self_review(answer(&s, BY_ORCHESTRATOR, CHOICE_RETRY, Some(direction)));
        let brief = orc.brief();
        assert!(
            brief.contains("every critical or security finding still blocks"),
            "{brief}"
        );
        assert!(!brief.contains("does not block"), "{brief}");
        // A person may accept critical work as done, so their direction may drop it.
        let person = back_to_self_review(answer(&s, BY_PERSON, CHOICE_RETRY, Some(direction)));
        let brief = person.brief();
        assert!(
            brief.contains(&format!("from the person; judge it by it (a finding it drops as out of scope does not block): \"{direction}\"")),
            "{brief}"
        );
    }

    #[test]
    fn a_stale_rating_never_lets_the_orchestrator_accept() {
        // The first round rated its finding low; the later rounds gave no finding ids, so what
        // is open now is not known. Only a person can accept that as done.
        let low = || rated("cosmetic-x", rate("cosmetic", "rare", "trivial"));
        let s = review_rounds(vec![
            reviewed(false, Some(vec![low()]), 40, "c1"),
            reviewed(false, None, 41, "c2"),
            reviewed(false, None, 42, "c3"),
        ]);
        assert_eq!(
            s.pending.as_ref().map(|w| w.reason_code.as_str()),
            Some(REVIEW_STUCK)
        );
        assert!(s.review_needs_person_to_accept());
        assert!(s
            .orchestrator_may_decide(CHOICE_KNOWN_ISSUE, Some("low"))
            .is_err());
        // The same when the last round's tests failed.
        let mut red = reviewed(false, Some(vec![low()]), 42, "c3");
        red.tests_passed = Some(false);
        let s = review_rounds(vec![
            reviewed(false, Some(vec![low()]), 40, "c1"),
            reviewed(false, Some(vec![low()]), 41, "c2"),
            red,
        ]);
        assert!(s.pending.is_some(), "{:?}", s.review_tried);
        assert!(s.review_needs_person_to_accept());
        assert!(s
            .orchestrator_may_decide(CHOICE_TECH_DEBT, Some("low"))
            .is_err());
    }

    #[test]
    fn the_fix_and_review_prompts_ask_for_every_place_at_once() {
        let s = review_rounds(vec![reviewed(
            false,
            Some(vec![issue("sum-fp", "major", "acceptance")]),
            40,
            "c1",
        )]);
        let notes = s.last_notes.clone().unwrap();
        assert!(notes.contains(FIX_WHOLE_CLASS_NOTE.trim()), "{notes}");
        let brief = at_self_review().brief();
        assert!(
            brief.contains(SELF_REVIEW_RULES) && brief.contains(SELF_REVIEW_RISK),
            "{brief}"
        );
        assert!(SELF_REVIEW_RULES.contains("report each instance now, not in a later round"));
        assert!(
            !brief.contains(CELL_RULES_MEASURES),
            "Tamma measures the tests and the change itself"
        );
        let again = back_to_self_review(s);
        assert!(again.brief().contains("Re-check every earlier finding (sum-fp) and keep their ids, and review everything the latest fix touched"), "{}", again.brief());
    }

    /// The cell's `A_receipt_without_review_approved_never_passes_even_with_only_minor_findings`:
    /// a reply that leaves `review_approved` out is no answer, whatever its list says.
    #[test]
    fn a_receipt_without_review_approved_never_passes_even_with_only_minor_findings() {
        let mut r = self_review(true, vec![issue("temp_dirs", "minor", "test")]);
        r.review_approved = None;
        let s = at_self_review().advance(Some(&r), 0);
        assert_eq!(s.stage, GREEN, "{:?}", s.failures);
        assert!(s.is_revision);
        assert_eq!(
            rerun(&s),
            (Some("review_not_approved"), Some(SELF_REVIEW), 1)
        );
        assert!(s.review_notes.is_empty());
    }

    /// Findings are judged before the evidence: a listed rejection with a blocking finding and
    /// no checklist evidence goes back to green with the finding named and the baseline set,
    /// not to `evidence_missing`. The evidence is checked when the review completes.
    #[test]
    fn a_blocking_finding_is_judged_before_missing_evidence() {
        let mut r = self_review(false, vec![issue("ac2", "major", "acceptance")]);
        r.coding.as_mut().unwrap().checks = None;
        let s = at_self_review().advance(Some(&r), 0);
        assert_eq!(s.stage, GREEN, "{:?}", s.failures);
        assert_eq!(
            rerun(&s),
            (Some("self_review_blocking"), Some(SELF_REVIEW), 1)
        );
        assert_eq!(
            s.self_review_baseline,
            Some(vec![issue("ac2", "major", "acceptance")])
        );
        let notes = s.last_notes.clone().unwrap_or_default();
        assert!(notes.contains("ac2 (major, acceptance)"), "{notes}");
        // Nothing blocking: the review would complete, so its evidence is checked now.
        let mut r = self_review(false, vec![issue("nan", "major", "edge_case")]);
        r.coding.as_mut().unwrap().checks = None;
        let s = at_self_review().advance(Some(&r), 0);
        assert_eq!(s.stage, SELF_REVIEW);
        assert_eq!(rerun(&s).0, Some("evidence_missing"));
        assert!(!s.last_gaps.is_empty());
    }

    /// #819's `a_new_plan_finding_on_the_last_attempt_does_not_settle`, under the progress
    /// rule: nothing settles on a count, so a new plan finding after a repeated one is another
    /// fix round at green, never a completed run.
    #[test]
    fn a_new_plan_finding_after_a_repeated_one_is_another_fix_round() {
        let s = rounds(&[
            (false, vec![issue("p1", "major", "plan")]),
            (false, vec![issue("p1", "major", "plan")]),
            (false, vec![issue("p2", "major", "plan")]),
        ]);
        assert_eq!(s.stage, GREEN, "{:?}", s.failures);
        assert!(s.pending.is_none());
    }

    #[test]
    fn session_goal_and_builtin_tdd_prompt_keep_document_compact_and_avoid_soak_loops() {
        let goal = State::initial_session(&[], 0).goal();
        assert!(
            goal.contains("repeated multi-iteration test soak loops"),
            "SESSION goal should avoid redundant soak loops: {goal}"
        );
        assert!(
            crate::role_prompts::IMPLEMENT_TDD_PROMPT
                .contains("repeated multi-iteration test soak loops"),
            "IMPLEMENT_TDD_PROMPT should avoid redundant soak loops"
        );
        // The brief alone says how long the document is: two limits read as neither.
        let brief = State::initial_session(&[], 0).brief();
        assert!(
            brief.contains("`document`: at most 6 short lines"),
            "{brief}"
        );
        for text in [goal.as_str(), crate::role_prompts::IMPLEMENT_TDD_PROMPT] {
            assert!(!text.contains("KiB"), "{text}");
        }
    }

    /// The answers to a review's findings are read from `notes` alone in a one-session run
    /// (`coding_revision_replies`), so the fix turn is told to put them there.
    #[test]
    fn a_fix_turn_answers_each_finding_in_notes_and_no_turn_drops_what_its_tests_avoid() {
        let mut fix = State::initial_session(&[], 0);
        assert!(!fix.brief().contains("<id> - fixed"));
        fix.direct_fix_reason = Some(SENDBACK_DIFF_REVIEW.into());
        let brief = fix.brief();
        assert!(
            brief.contains("`notes`: one short line for each finding, `<id> - fixed: <how>`"),
            "{brief}"
        );
        for id in required_checks_for_mode(SESSION, true, true) {
            assert!(brief.contains(&format!("- `{id}`:")), "{id} is still asked");
        }
        for (stage, asked) in [(SESSION, true), (RED, true), (GREEN, true), (VERIFY, false)] {
            fix.stage = stage.into();
            assert_eq!(
                fix.brief().contains("Never drop it to be short"),
                asked,
                "{stage}"
            );
        }
    }

    #[test]
    fn coding_brief_requests_concise_checklist_evidence_and_batched_edits() {
        let brief = State::initial_session(&[], 0).brief();
        assert!(
            brief.contains("one short line, at most about 15 words"),
            "brief should ask for one-line checklist evidence: {brief}"
        );
        assert!(
            brief.contains("Batch independent file reads and edits into parallel tool calls"),
            "brief should encourage batching independent reads and edits: {brief}"
        );
    }

    // Green passes but edits the frozen red tests without a reason (the v0.1.66 benchmark run:
    // three attempts, 32 of 32 passing each, each refused as `red_tests_edited`, then a debug
    // hand-off that had no way back). The edit is decided, never debugged.

    fn edited_three_times() -> State {
        let mut s = at_green();
        for _ in 0..DEFAULT_MAX_GREEN_ATTEMPTS {
            s = s.advance(Some(&green(true, SHA2)), 0);
        }
        s
    }

    fn decide(s: &State, by: &str, choice: &str, note: Option<&str>) -> State {
        let mut s = s.clone();
        s.review_answer_by = Some(by.into());
        s.apply_human(Some(choice), note, 0)
    }

    /// The person said restore, and the attempt right after it edits the red tests again
    /// without a reason: the same result right after an answer, so the red-edit card is asked
    /// again at once (tamma #873), no attempt spent and no refusal counted. Any other result
    /// after the restore is counted as usual.
    #[test]
    fn an_edit_right_after_a_restore_asks_its_card_again_at_once() {
        for by in [BY_PERSON, BY_ORCHESTRATOR] {
            let restored = decide(
                &edited_three_times(),
                by,
                CHOICE_RESTORE_RED_TESTS,
                Some("Keep them."),
            );
            assert_eq!(restored.answered_result.as_deref(), Some(RED_TESTS_EDITED));
            let again = restored.advance(Some(&green(true, SHA2)), 0);
            let w = again.pending.as_ref().expect("asked again");
            assert_eq!(w.reason_code, RED_TESTS_EDITED, "{by}");
            assert!(
                w.question
                    .starts_with("The same result again after the answer."),
                "{by}"
            );
            assert_eq!(again.attempts.get(GREEN).copied().unwrap_or(0), 0, "{by}");
            assert!(again.refusals.is_empty(), "{by}");
            assert_eq!(again.unreasoned_red_tests_sha256.as_deref(), Some(SHA2));
            // Failing tests after the restore are a measured failure, green goes again.
            let failed = restored.advance(Some(&green(false, SHA)), 0);
            assert!(failed.pending.is_none(), "{by}: {:?}", failed.pending);
            assert_eq!(failed.measured_failures.len(), 1, "{by}");
            assert_eq!(failed.answered_result, None, "{by}");
        }
    }

    /// An edit refused, then gone (Tamma restored the red tests), then two attempts missing
    /// evidence with the red tests as red wrote them: the third refusal asks about the
    /// refusals, never the red-edit card for an edit that is no longer there (whose approval
    /// would hold the run to a hash no file matches).
    #[test]
    fn an_edit_since_restored_opens_no_red_edit_card_after_evidence_gaps() {
        let mut s = at_green().advance(Some(&green(true, SHA2)), 0);
        assert_eq!(s.unreasoned_red_tests_sha256.as_deref(), Some(SHA2));
        for _ in 0..2 {
            let mut gap = green(true, SHA);
            gap.coding.as_mut().unwrap().checks = None;
            s = s.advance(Some(&gap), 0);
        }
        assert_eq!(
            s.failures[GREEN],
            [RED_TESTS_EDITED, "evidence_missing", "evidence_missing"]
        );
        assert_eq!(s.unreasoned_red_tests_sha256, None);
        assert_eq!(s.red_edit_missing, None);
        let w = s.pending.as_ref().expect("the person is asked");
        assert_eq!(w.reason_code, RETRIES_EXHAUSTED, "not the red-edit card");
    }

    /// The restore answer in a one-session run (the benchmark's): the same edit right after it
    /// is the same result again, asked at once, as at green. A session attempt is recorded under
    /// its stage's name (`tdd:`), so the answered result is too.
    #[test]
    fn in_a_session_an_edit_right_after_a_restore_asks_its_card_again_at_once() {
        let mut s = State::initial_session(&[], 0);
        for _ in 0..DEFAULT_MAX_GREEN_ATTEMPTS {
            s = s.advance(Some(&benchmark_session(Status::Succeeded)), 0);
        }
        assert_eq!(
            s.pending.as_ref().map(|w| w.reason_code.as_str()),
            Some(RED_TESTS_EDITED)
        );
        let restored = decide(&s, BY_PERSON, CHOICE_RESTORE_RED_TESTS, None);
        assert_eq!(restored.stage, SESSION);
        assert_eq!(
            restored.answered_result.as_deref(),
            Some("tdd:red_tests_edited")
        );
        let again = restored.advance(Some(&benchmark_session(Status::Succeeded)), 0);
        let w = again.pending.as_ref().expect("asked again");
        assert_eq!(w.reason_code, RED_TESTS_EDITED);
        assert!(
            w.question
                .starts_with("The same result again after the answer."),
            "{}",
            w.question
        );
        assert_eq!(again.attempts.get(GREEN).copied().unwrap_or(0), 0);
        assert!(again.refusals.is_empty());
    }

    /// Tamma's check of the files found no guarded file that differs from red's record, though
    /// the step's hash did (Tam-ma/tamma#875): the receipt keeps the step's own hash and says
    /// so, and this policy judges the step by the held hash: it goes on and spends no attempt.
    /// Without the fact the same hash is an edit of the red tests.
    #[test]
    fn an_edit_the_files_do_not_confirm_is_judged_by_the_held_hash() {
        let unconfirmed = |stage: &str| {
            let mut r = green(true, SHA2);
            if stage != GREEN {
                r = StepReceipt {
                    tests_passed: Some(true),
                    ..ok(
                        stage,
                        CodingReceipt {
                            red_tests_sha256: Some(SHA2.into()),
                            ..CodingReceipt::default()
                        },
                    )
                };
            }
            r.coding.as_mut().unwrap().red_edit_unconfirmed =
                Some(super::super::receipt::UnconfirmedRedEdit {
                    held_sha256: SHA.into(),
                    files: vec!["data/rooms.json".into()],
                });
            r
        };
        let s = at_green().advance(Some(&unconfirmed(GREEN)), 0);
        assert_eq!(s.stage, REFACTOR);
        assert!(
            s.failures.get(GREEN).is_none_or(Vec::is_empty),
            "{}",
            s.failures.get(GREEN).map_or(0, Vec::len)
        );
        assert_eq!(
            s.red_tests_sha256.as_deref(),
            Some(SHA),
            "still held to red's"
        );
        let s = s.advance(Some(&unconfirmed(REFACTOR)), 0);
        assert_eq!(s.stage, VERIFY);
        // The same hash without the fact: an edit of the red tests.
        let refused = at_green().advance(Some(&green(true, SHA2)), 0);
        assert_eq!(rerun(&refused).0, Some(RED_TESTS_EDITED));
    }

    #[test]
    fn green_that_passes_but_edits_the_red_tests_asks_for_a_decision_not_debugging() {
        let s = edited_three_times();
        assert_eq!(s.failures[GREEN], ["red_tests_edited"; 3]);
        let w = s.pending.as_ref().expect("a decision");
        assert_eq!(w.reason_code, RED_TESTS_EDITED);
        assert_ne!(w.reason_code, NEEDS_DEBUG);
        let ids: Vec<&str> = w.options.iter().map(|o| o.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                CHOICE_RESTORE_RED_TESTS,
                CHOICE_APPROVE_RED_EDIT,
                CHOICE_ABORT
            ]
        );
        assert!(w
            .question
            .contains("the failing tests were edited (3 times)"));
        assert_eq!(s.stage, GREEN);
        assert_eq!(s.unreasoned_red_tests_sha256, Some(SHA2.into()));
        assert!(
            matches!(s.decision(), DevDecision::Await(ref w) if w.reason_code.as_deref() == Some(RED_TESTS_EDITED))
        );
        // One session: the same decision, and it goes back to the session.
        let mut one = State::initial_session(&[], 0);
        for _ in 0..one.max_green_attempts {
            one = one.advance(
                Some(&session_receipt(
                    2,
                    2,
                    "assertion",
                    SHA,
                    Some(SHA2),
                    true,
                    None,
                )),
                0,
            );
        }
        assert_eq!(
            one.pending.as_ref().map(|w| w.reason_code.as_str()),
            Some(RED_TESTS_EDITED),
            "{one:?}"
        );
        let back = decide(&one, BY_PERSON, CHOICE_RESTORE_RED_TESTS, None);
        assert_eq!(back.stage, SESSION);
    }

    #[test]
    fn the_last_attempt_decides_whether_the_edit_or_debugging_comes_next() {
        // Failing twice, then passing with an edit: two failing runs and one refusal, each its
        // own count, neither spent: green runs again.
        let mut s = at_green();
        s = s.advance(Some(&green(false, SHA)), 0);
        s = s.advance(Some(&green(false, SHA)), 0);
        s = s.advance(Some(&green(true, SHA2)), 0);
        assert!(s.pending.is_none() && !s.is_terminal(), "{:?}", s.pending);
        assert_eq!((s.measured_failures.len(), s.refusals.len()), (2, 1));
        // The edit twice more spends the refusals' count: the edit is what stands in the way.
        s = s.advance(Some(&green(true, SHA2)), 0);
        s = s.advance(Some(&green(true, SHA2)), 0);
        assert_eq!(
            s.pending.as_ref().map(|w| w.reason_code.as_str()),
            Some(RED_TESTS_EDITED)
        );
        // Either decision settles the refusals and leaves the two failing runs: one more is
        // the budget, and debugging.
        for choice in [CHOICE_APPROVE_RED_EDIT, CHOICE_RESTORE_RED_TESTS] {
            let d = decide(&s, BY_PERSON, choice, Some("The criterion needs it."));
            assert!(d.pending.is_none(), "{choice}: {:?}", d.pending);
            assert!(d.refusals.is_empty(), "{choice}");
            assert_eq!(d.measured_failures.len(), 2, "{choice}");
        }
        let restored = decide(&s, BY_PERSON, CHOICE_RESTORE_RED_TESTS, None);
        let failed = restored.advance(Some(&green(false, SHA)), 0);
        assert_eq!(
            failed.pending.as_ref().map(|w| w.reason_code.as_str()),
            Some(NEEDS_DEBUG)
        );
        // Editing twice, then failing: one failing run is no budget of them, so no debugging
        // yet; green runs again.
        let mut s = at_green();
        s = s.advance(Some(&green(true, SHA2)), 0);
        s = s.advance(Some(&green(true, SHA2)), 0);
        s = s.advance(Some(&green(false, SHA)), 0);
        assert_eq!(s.unreasoned_red_tests_sha256, None);
        assert!(s.pending.is_none() && !s.is_terminal());
        assert_eq!((s.stage.as_str(), s.measured_failures.len()), (GREEN, 1));
        // A green that gets through leaves nothing to decide.
        let s = at_green()
            .advance(Some(&green(true, SHA2)), 0)
            .advance(Some(&green(true, SHA)), 0);
        assert_eq!(
            (s.stage.as_str(), s.unreasoned_red_tests_sha256.clone()),
            (REFACTOR, None)
        );
    }

    // The 0.1.70 benchmark run `cod-01a2a395` (stage `tdd`, one session): every attempt passed
    // the suite (40/40) and was refused as `red_tests_edited`. The third reported `blocked` with
    // the missing tool "read access to Tamma's red-test record", the Orchestrator answered that
    // card `proceed` at 15:56:32 and Tamma's comparison refused twice more, then a `failed` reply
    // cleared the edit and the run went to a debug hunt with nothing failing.

    /// A session attempt as the benchmark's: red 17 of 40 failing, the suite then passing, and
    /// the red tests hashed differently at the head (`SHA2`) from red's record (`SHA`).
    fn benchmark_session(status: Status) -> StepReceipt {
        let mut r = session_receipt(17, 17, "assertion", SHA, Some(SHA2), true, None);
        r.status = status;
        r.tests_measured = true;
        r
    }

    /// Green refused as `red_tests_edited`, and Tamma restored the tests; the next reply is
    /// blocked, naming no tool, with the tests as red wrote them; the person answers; blocked
    /// again. That is the same result after the answer, never the red-edit card for an edit that
    /// is gone: the blocked attempt sets the hash from itself alone.
    #[test]
    fn a_blocked_reply_after_a_restored_edit_asks_the_same_result_not_the_red_edit_card() {
        let s = at_green().advance(Some(&green(true, SHA2)), 0);
        assert_eq!(rerun(&s).0, Some(RED_TESTS_EDITED));
        assert_eq!(s.unreasoned_red_tests_sha256.as_deref(), Some(SHA2));
        let mut blocked = green(false, SHA);
        blocked.status = Status::Blocked;
        let s = s.advance(Some(&blocked), 0);
        assert_eq!(s.unreasoned_red_tests_sha256, None);
        assert_eq!(
            s.pending.as_ref().map(|w| w.reason_code.as_str()),
            Some(super::super::debug::REPEATING)
        );
        let retry = s.apply_human(Some(CHOICE_MORE_INFO), Some("Say what blocks you."), 0);
        assert!(retry.pending.is_none() && !retry.is_terminal());
        let again = retry.advance(Some(&blocked), 0);
        assert_eq!(
            again.pending.as_ref().map(|w| w.reason_code.as_str()),
            Some(missing_tool::SAME_AFTER_ANSWER)
        );
        assert_eq!(again.unreasoned_red_tests_sha256, None);
        assert!(again.red_edit_missing.is_none());
    }

    fn refused_twice() -> State {
        let mut s = State::initial_session(&[], 0);
        for _ in 0..2 {
            s = s.advance(Some(&benchmark_session(Status::Succeeded)), 0);
        }
        // The budget's own record names the stage (`tdd:`); what leaves the policy (the
        // rerun reason, a wait's reason code) is the bare code.
        assert_eq!(s.failures[GREEN], ["tdd:red_tests_edited"; 2]);
        assert_eq!(rerun(&s).0, Some(RED_TESTS_EDITED));
        s
    }

    #[test]
    fn a_step_blocked_by_tamma_s_refusal_is_the_red_edit_decision_not_a_missing_program() {
        let mut blocked = benchmark_session(Status::Blocked);
        blocked.missing_tool = Some(super::super::receipt::MissingTool {
            tool: "read access to Tamma's red-test record".into(),
            why: "the finding was on Tamma's side".into(),
        });
        let s = refused_twice().advance(Some(&blocked), 0);
        let w = s.pending.as_ref().expect("a decision");
        assert_eq!(w.reason_code, RED_TESTS_EDITED, "not a missing-tool card");
        assert!(s.tools.asked.is_empty(), "no program was asked about");
        assert_eq!(s.unreasoned_red_tests_sha256.as_deref(), Some(SHA2));

        // The 15:56:32 answer: `proceed` is no choice on this card, so it is refused with the
        // reason, never accepted and then ignored.
        assert_eq!(
            s.orchestrator_may_decide_red_edit("proceed", Some("skip only the edit comparison")),
            Err(RED_EDIT_CHOICES.into())
        );
        let again = decide(
            &s,
            BY_ORCHESTRATOR,
            "proceed",
            Some("skip only the edit comparison"),
        );
        let w = again.pending.as_ref().expect("asked again");
        assert_eq!(w.reason_code, RED_TESTS_EDITED);
        assert!(w.question.contains("is not one of the options"));
        assert_eq!(again.stage, SESSION);
        assert_eq!(again.attempts, s.attempts, "no attempt ran on that answer");
        assert!(again.tools.skipped.is_empty(), "no check was skipped");
        assert_eq!(again.unreasoned_red_tests_sha256.as_deref(), Some(SHA2));
        assert!(again.red_edit_resolutions.is_empty());
    }

    #[test]
    fn a_failed_reply_after_two_refused_edits_with_the_suite_passing_asks_for_the_red_edit_decision(
    ) {
        let s = refused_twice().advance(Some(&benchmark_session(Status::Failed)), 0);
        assert_eq!(
            s.failures[GREEN],
            [
                "tdd:red_tests_edited",
                "tdd:red_tests_edited",
                "tdd:step_failed"
            ]
        );
        let w = s.pending.as_ref().expect("a decision");
        assert_eq!(
            w.reason_code, RED_TESTS_EDITED,
            "the edit is decided, not debugged"
        );
        assert!(!w.question.contains("tdd:"), "the card says it in words");
        assert_eq!(s.unreasoned_red_tests_sha256.as_deref(), Some(SHA2));
        // A failed reply whose tests Tamma saw fail is no edit to decide, and one failing run
        // after two refusals is no debug budget: the session runs again.
        let mut failing = benchmark_session(Status::Failed);
        failing.tests_passed = Some(false);
        let s = refused_twice().advance(Some(&failing), 0);
        assert_eq!(s.unreasoned_red_tests_sha256, None);
        assert_eq!(s.measured_failures, ["tdd:tests_not_passing"]);
        assert!(s.pending.is_none() && !s.is_terminal());
        assert_eq!(s.stage, SESSION);
        assert_eq!(rerun(&s).0, Some(TESTS_NOT_PASSING));
    }

    // The owner's rule (refusals do not start debugging, bugs do): only Tamma's own failing
    // runs count toward a debug hand-off; refusals keep their own decisions and limits.

    /// Refusals alone, however many, never start debugging: the same refusal throughout asks
    /// the person (`debug::MAX_SAME_RESULTS`), mixed ones keep the waves going.
    #[test]
    fn refusals_alone_never_start_debugging() {
        let mut s = at_green();
        for _ in 0..DEFAULT_MAX_GREEN_ATTEMPTS {
            let mut no_hash = green(true, SHA);
            no_hash.coding.as_mut().unwrap().red_tests_sha256 = None;
            s = s.advance(Some(&no_hash), 0);
        }
        assert_eq!(s.failures[GREEN], ["red_hash_missing"; 3]);
        assert!(s.measured_failures.is_empty());
        assert_eq!(
            s.pending.as_ref().map(|w| w.reason_code.as_str()),
            Some(RETRIES_EXHAUSTED)
        );
        // Mixed refusals spend the same count, and the person is asked with each named:
        // never a hand-off.
        let mut s = at_green();
        s = s.advance(Some(&green(true, SHA2)), 0);
        let mut not_run = green(true, SHA);
        not_run.tests_passed = None;
        s = s.advance(Some(&not_run), 0);
        assert!(s.pending.is_none() && !s.is_terminal(), "{:?}", s.pending);
        let mut no_hash = green(true, SHA);
        no_hash.coding.as_mut().unwrap().red_tests_sha256 = None;
        s = s.advance(Some(&no_hash), 0);
        assert_eq!(
            s.refusals,
            [RED_TESTS_EDITED, TESTS_NOT_RUN, "red_hash_missing"]
        );
        assert!(s.measured_failures.is_empty());
        let w = s.pending.as_ref().expect("the person is asked");
        assert_eq!(w.reason_code, RETRIES_EXHAUSTED);
        assert!(
            w.question.contains("3 refused attempts") && w.question.contains("no failure to debug"),
            "{}",
            w.question
        );
        // The person's answer starts a new count: the first refusal after it is retried.
        let mut s = s.apply_human(Some(CHOICE_MORE_INFO), Some("Hash the tests."), 0);
        assert!(s.pending.is_none() && s.refusals.is_empty());
        s = s.advance(Some(&not_run), 0);
        assert!(s.pending.is_none() && !s.is_terminal(), "{:?}", s.pending);
        assert_eq!((s.stage.as_str(), s.refusals.len()), (GREEN, 1));
        // A turn stopped before it finished is no refusal: it spends neither count.
        let mut s = at_green();
        for _ in 0..DEFAULT_MAX_GREEN_ATTEMPTS + 1 {
            s = s.advance(Some(&StepReceipt::stopped()), 0);
        }
        assert!(s.pending.is_none() && !s.is_terminal(), "{:?}", s.pending);
        assert!(s.refusals.is_empty() && s.measured_failures.is_empty());
    }

    /// A budget of failing runs with refusals in between: debugging, and it is told only the
    /// failing runs.
    #[test]
    fn a_budget_of_failing_runs_with_refusals_between_starts_debugging() {
        let mut s = at_green();
        for r in [
            green(false, SHA),
            green(true, SHA2),
            green(false, SHA),
            green(true, SHA2),
        ] {
            s = s.advance(Some(&r), 0);
            assert!(s.pending.is_none(), "{:?}", s.pending);
        }
        assert_eq!(s.measured_failures.len(), 2);
        s = s.advance(Some(&green(false, SHA)), 0);
        let w = s.pending.as_ref().expect("a hand-off");
        assert_eq!(w.reason_code, NEEDS_DEBUG);
        assert!(
            w.question.contains("failed its tests 3 times"),
            "{}",
            w.question
        );
        assert!(!w.question.contains("edited"), "{}", w.question);
        assert_eq!(s.measured_record().len(), 3);
        assert_eq!(s.last_debug_failure.as_deref(), Some(TESTS_NOT_PASSING));
    }

    /// Failing twice, then a failed reply with the suite passing and no edit: that reply is no
    /// failing run, so the budget is not spent and no debug run starts (the 0.1.70 benchmark's
    /// `dbg-01a2a39f` hunted with nothing failing).
    #[test]
    fn a_failed_reply_with_nothing_failing_starts_no_debug_run() {
        let mut s = at_green();
        s = s.advance(Some(&green(false, SHA)), 0);
        s = s.advance(Some(&green(false, SHA)), 0);
        let mut passed = green(true, SHA);
        passed.status = Status::Failed;
        s = s.advance(Some(&passed), 0);
        assert!(s.pending.is_none() && !s.is_terminal(), "{:?}", s.pending);
        assert_eq!((s.stage.as_str(), s.measured_failures.len()), (GREEN, 2));
        // Its next run failing, the budget is spent: debugging.
        s = s.advance(Some(&green(false, SHA)), 0);
        assert_eq!(
            s.pending.as_ref().map(|w| w.reason_code.as_str()),
            Some(NEEDS_DEBUG)
        );
    }

    /// One session whose red Tamma never judged (every attempt failed): a passing suite with
    /// a hash unlike the unjudged red's is no edit of a record, so no red-edit card. Nothing
    /// fails, so no debug run either: the same result throughout asks the person.
    #[test]
    fn an_unjudged_red_is_no_record_to_edit_and_the_person_decides() {
        let mut s = State::initial_session(&[], 0);
        for _ in 0..s.max_green_attempts {
            s = s.advance(Some(&benchmark_session(Status::Failed)), 0);
        }
        assert_eq!(s.red_tests_sha256, None, "red was never judged");
        assert_eq!(s.failures[GREEN], ["tdd:step_failed"; 3]);
        assert_eq!(s.unreasoned_red_tests_sha256, None);
        assert_eq!(
            s.pending.as_ref().map(|w| w.reason_code.as_str()),
            Some(RETRIES_EXHAUSTED),
            "neither the red-edit card nor a hand-off"
        );
    }

    /// Tamma refused the attempt itself (red: an old test went missing, and the suite fails)
    /// and the reply says it is blocked, naming a tool. Tamma cannot tell a tool that is really
    /// missing from one that is not without guessing from words, so the person sees the
    /// missing-tool card for the reply as reported. Nothing is counted. "Proceed" skips only the
    /// named tool, never Tamma's check: the next attempt with the same refusal is refused again.
    #[test]
    fn a_blocked_reply_naming_a_tool_after_tamma_s_refusal_shows_the_card_and_the_refusal_stands() {
        let refused = session_receipt(17, 17, "old_test_missing", SHA, Some(SHA), false, None);
        let mut blocked = refused.clone();
        blocked.status = Status::Blocked;
        blocked.missing_tool = Some(super::super::receipt::MissingTool {
            tool: "read access to Tamma's red-test record".into(),
            why: "Tamma says an old test is missing".into(),
        });
        let s = State::initial_session(&[], 0).advance(Some(&blocked), 0);
        assert_eq!(
            s.pending.as_ref().map(|w| w.reason_code.as_str()),
            Some(MISSING_TOOL)
        );
        assert_eq!(s.tools.asked.len(), 1);
        assert!(s.attempts.is_empty() && s.failures.is_empty());
        assert!(s.measured_failures.is_empty() && s.refusals.is_empty());
        assert_eq!(s.stage, SESSION);

        // "Proceed" skips the tool; the session runs again, and Tamma's refusal still stands.
        let proceed = s.apply_human(Some(missing_tool::CHOICE_PROCEED), None, 0);
        assert!(proceed.pending.is_none() && !proceed.is_terminal());
        assert_eq!(proceed.stage, SESSION);
        let again = proceed.clone().advance(Some(&refused), 0);
        assert!(!again.is_terminal());
        assert_eq!(again.stage, SESSION, "not past the session");
        assert!(again.pending.is_none());
        assert!(again
            .last_notes
            .as_deref()
            .is_some_and(|n| n.contains("old_test_missing")));
        // Exactly what a run that never saw the card gets for the same receipt.
        let never_asked = State::initial_session(&[], 0).advance(Some(&refused), 0);
        assert_eq!(again.stage, never_asked.stage);
        assert_eq!(again.last_notes, never_asked.last_notes);
        let spent = |st: &State| {
            st.attempts
                .iter()
                .filter(|(_, n)| **n > 0)
                .map(|(k, n)| (k.clone(), *n))
                .collect::<Vec<_>>()
        };
        assert_eq!(spent(&again), spent(&never_asked));
        assert_eq!(again.failures, never_asked.failures);
        assert_eq!(again.refusals, never_asked.refusals);
        assert_eq!(again.measured_failures, never_asked.measured_failures);

        // The same blocked reply after the answer names a tool already asked about: the run
        // ends, and the person can start it again.
        let ended = proceed.advance(Some(&blocked), 0);
        assert!(ended.is_terminal());
        assert_eq!(
            ended.reason_code.as_deref(),
            Some(missing_tool::STILL_MISSING)
        );
    }

    /// A blocked reply that names no tool asks the person how to go on, counted toward nothing;
    /// blocked again right after the answer is asked again at once as the same result after the
    /// answer, a wait the run goes on from.
    #[test]
    fn a_blocked_reply_naming_no_tool_is_asked_again_after_the_answer() {
        let mut blocked = session_receipt(17, 17, "old_test_missing", SHA, Some(SHA), false, None);
        blocked.status = Status::Blocked;
        let s = State::initial_session(&[], 0).advance(Some(&blocked), 0);
        let w = s.pending.as_ref().expect("asked at once");
        assert_eq!(w.reason_code, super::super::debug::REPEATING);
        assert!(s.tools.asked.is_empty());
        assert!(s.attempts.is_empty() && s.failures.is_empty());
        assert!(s.measured_failures.is_empty() && s.refusals.is_empty());
        let retry = s.apply_human(Some(CHOICE_MORE_INFO), Some("Keep the old test."), 0);
        assert!(retry.pending.is_none() && !retry.is_terminal());
        assert_eq!(retry.stage, SESSION);
        assert!(retry.brief().contains("Keep the old test."));
        let again = retry.advance(Some(&blocked), 0);
        assert!(!again.is_terminal());
        assert_eq!(
            again.pending.as_ref().map(|w| w.reason_code.as_str()),
            Some(missing_tool::SAME_AFTER_ANSWER)
        );
        let goes_on = again.apply_human(Some(CHOICE_MORE_INFO), Some("Read the record."), 0);
        assert!(goes_on.pending.is_none() && !goes_on.is_terminal());
        assert_eq!(goes_on.stage, SESSION);
        assert_eq!(goes_on.answered_result.as_deref(), Some(BLOCKED));
    }

    /// With no test command the agent's word is no measurement: a failure it reports is no
    /// failing run (`needs_revision`), so it never spends the debug budget.
    #[test]
    fn a_failure_tamma_did_not_measure_is_never_called_one() {
        let mut s = at_green();
        for _ in 0..DEFAULT_MAX_GREEN_ATTEMPTS {
            let mut said = green(false, SHA);
            said.tests_measured = false;
            s = s.advance(Some(&said), 0);
        }
        assert_eq!(s.failures[GREEN], ["needs_revision"; 3]);
        assert!(s.measured_failures.is_empty());
        assert_eq!(
            s.pending.as_ref().map(|w| w.reason_code.as_str()),
            Some(RETRIES_EXHAUSTED)
        );
    }

    /// A verify receipt reporting checklist item `id` failed, the tests passing.
    fn verify_with_failed(id: &str) -> StepReceipt {
        let mut r = StepReceipt {
            tests_passed: Some(true),
            tests_measured: true,
            ..ok(VERIFY, hashed())
        };
        for c in r.coding.as_mut().unwrap().checks.as_mut().unwrap() {
            if c.id == id {
                c.status = "failed".into();
            }
        }
        r
    }

    /// The server's list (tamma #873): a verify that reports a checklist item other than lint
    /// failed is a measured failure, back to green; a budget of them is debugging.
    #[test]
    fn a_verify_check_other_than_lint_failing_is_a_measured_failure() {
        let mut s = at_verify();
        for i in 0..DEFAULT_MAX_GREEN_ATTEMPTS {
            s = s.advance(Some(&verify_with_failed("build")), 0);
            if i + 1 < DEFAULT_MAX_GREEN_ATTEMPTS {
                assert!(s.pending.is_none(), "{:?}", s.pending);
                assert_eq!(s.stage, GREEN);
                assert_eq!(rerun(&s).0, Some(VERIFY_CHECK_FAILED));
                assert_eq!(rerun(&s).1, Some(VERIFY));
                s = s.advance(Some(&green(true, SHA)), 0);
                assert_eq!(s.stage, VERIFY);
            }
        }
        assert_eq!(s.measured_failures, ["verify:check_failed"; 3]);
        assert_eq!(s.failed_check_items, [["build"]; 3]);
        assert!(s.refusals.is_empty());
        let w = s.pending.as_ref().expect("a hand-off");
        assert_eq!(w.reason_code, NEEDS_DEBUG);
        assert!(
            w.question.contains("failed its checks 3 times"),
            "{}",
            w.question
        );
        let record = &s.measured_record()[0];
        assert!(
            record.contains("(build)") && record.contains(CHECK_FAILED_RULE),
            "{record}"
        );
        // Its tests failing in Tamma's own run wins: that is the failure.
        let mut both = verify_with_failed("build");
        both.tests_passed = Some(false);
        let s = at_verify().advance(Some(&both), 0);
        assert_eq!(s.measured_failures, ["verify:tests_not_passing"]);
        // Every failed item but lint is named.
        let mut two = verify_with_failed("run");
        for c in two.coding.as_mut().unwrap().checks.as_mut().unwrap() {
            if c.id == "logs" || c.id == "lint" {
                c.status = "failed".into();
            }
        }
        let s = at_verify().advance(Some(&two), 0);
        assert_eq!(s.failed_check_items, [["run", "logs"]]);
        assert_eq!(rerun(&s).0, Some(VERIFY_CHECK_FAILED));
    }

    /// The same result right after the person's answer with an unexplained edit of the red
    /// tests standing (a failed reply whose tests pass, the red tests changed with no reason):
    /// the red-test card is asked again at once, not the general question.
    #[test]
    fn the_same_result_after_an_answer_with_an_unexplained_red_edit_asks_its_card() {
        // Three failed replies, the red tests as red wrote them: refusals, then the question.
        let mut s = at_green();
        let failed = || StepReceipt {
            status: Status::Failed,
            ..green(true, SHA)
        };
        for _ in 0..DEFAULT_MAX_GREEN_ATTEMPTS {
            s = s.advance(Some(&failed()), 0);
        }
        assert_eq!(
            s.pending.as_ref().map(|w| w.reason_code.as_str()),
            Some(RETRIES_EXHAUSTED)
        );
        let s = s.apply_human(Some(CHOICE_MORE_INFO), Some("Finish the move."), 0);
        assert_eq!(s.answered_result.as_deref(), Some("step_failed"));
        // The same failed reply, now with the red tests edited and no reason.
        let edited = StepReceipt {
            status: Status::Failed,
            ..green(true, SHA2)
        };
        let s = s.advance(Some(&edited), 0);
        assert!(!s.is_terminal(), "{s:?}");
        let w = s.pending.as_ref().expect("the card");
        assert_eq!(w.reason_code, RED_TESTS_EDITED);
        assert!(
            w.question
                .starts_with("The same result again after the answer."),
            "{}",
            w.question
        );
        assert_eq!(s.unreasoned_red_tests_sha256.as_deref(), Some(SHA2));
    }

    /// One-session verify is Tamma's own run (`devrun_verify_deterministic`): with no test
    /// command configured, its build failing is a failed `build` check on a receipt that says
    /// nothing about the tests. That is a measured failure (`verify:check_failed`), back to the
    /// session. A build that could not start records no check (`driver.rs`, `measure_coding`):
    /// a refusal, never counted toward debugging.
    #[test]
    fn a_one_session_verify_whose_own_build_fails_is_a_measured_failure() {
        let at_verify = || {
            let s = State::initial_session(&[], 0).advance(
                Some(&session_receipt(
                    3,
                    3,
                    "assertion",
                    SHA,
                    Some(SHA),
                    true,
                    None,
                )),
                0,
            );
            assert_eq!(s.stage, VERIFY);
            s
        };
        let own_verify = |build: Option<&str>| {
            let mut r = StepReceipt {
                status: Status::NeedsRevision,
                tests_passed: None,
                tests_measured: false,
                ..ok(VERIFY, hashed())
            };
            let checks = r.coding.as_mut().unwrap().checks.as_mut().unwrap();
            checks.retain(|c| c.id != "build");
            if let Some(status) = build {
                checks.push(CodingCheck {
                    id: "build".into(),
                    status: status.into(),
                    evidence: "error[E0425]: cannot find value `greet` in this scope".into(),
                });
            }
            r
        };
        let s = at_verify().advance(Some(&own_verify(Some("failed"))), 0);
        assert_eq!(s.stage, SESSION);
        assert_eq!(s.measured_failures, ["verify:check_failed"]);
        assert_eq!(s.failed_check_items, [["build"]]);
        assert!(s.refusals.is_empty());
        assert_eq!(rerun(&s).0, Some(VERIFY_CHECK_FAILED));
        // The build command could not start: nothing measured, a refusal.
        let s = at_verify().advance(Some(&own_verify(None)), 0);
        assert_eq!(s.stage, SESSION);
        assert!(s.measured_failures.is_empty(), "{:?}", s.measured_failures);
        assert_eq!(s.refusals.len(), 1, "{:?}", s.refusals);
    }

    /// An `n/a` Tamma did not accept is recorded as a failed item, but it is Tamma's refusal of
    /// the claim: verify runs again for its evidence, nothing measured.
    #[test]
    fn an_na_tamma_did_not_accept_at_verify_is_no_measured_failure() {
        let mut r = verify_with_failed("data");
        // As the driver records it: the item's evidence a hash of the note, the refusal named.
        for c in r.coding.as_mut().unwrap().checks.as_mut().unwrap() {
            if c.id == "data" {
                c.evidence = format!("sha256:{}", "e".repeat(64));
            }
        }
        // Without the refusal named, the same receipt is a measured failure.
        let measured = at_verify().advance(Some(&r), 0);
        assert_eq!(measured.measured_failures, ["verify:check_failed"]);
        r.coding.as_mut().unwrap().na_refused = Some(vec!["data".into()]);
        let s = at_verify().advance(Some(&r), 0);
        assert_eq!(s.stage, VERIFY);
        assert!(s.measured_failures.is_empty(), "{:?}", s.measured_failures);
        assert_eq!(s.refusals, ["verify:evidence_missing"]);
    }

    /// The server's list: lint the only check verify reported failed goes back to green to be
    /// fixed, never to debugging; its own count spent, the person is asked.
    #[test]
    fn lint_alone_failing_at_verify_goes_back_to_green_and_never_to_debugging() {
        let mut s = at_verify();
        for i in 0..DEFAULT_MAX_GREEN_ATTEMPTS {
            s = s.advance(Some(&verify_with_failed("lint")), 0);
            if i + 1 < DEFAULT_MAX_GREEN_ATTEMPTS {
                assert!(s.pending.is_none(), "{:?}", s.pending);
                assert_eq!(s.stage, GREEN);
                assert_eq!(rerun(&s).0, Some(LINT_FAILED));
                s = s.advance(Some(&green(true, SHA)), 0);
            }
        }
        assert_eq!(s.refusals, ["verify:lint_failed"; 3]);
        assert!(s.measured_failures.is_empty());
        let w = s.pending.as_ref().expect("the person is asked");
        assert_eq!(w.reason_code, RETRIES_EXHAUSTED);
        assert!(
            w.question.contains("lint failed at verification"),
            "{}",
            w.question
        );
        // Tamma's own lint run failing (no checklist item) is the same refusal.
        let mut own = StepReceipt {
            tests_passed: Some(true),
            lint_passed: Some(false),
            tests_measured: true,
            ..StepReceipt::with_status(Status::Failed)
        };
        own.coding = Some(hashed());
        let s = at_verify().advance(Some(&own), 0);
        assert_eq!((s.stage.as_str(), rerun(&s).0), (GREEN, Some(LINT_FAILED)));
    }

    /// The server's list: blocked is asked at once and counted toward nothing, even with the
    /// tests failing in Tamma's own run.
    #[test]
    fn a_blocked_green_is_asked_at_once_and_counted_toward_nothing() {
        let mut blocked = green(false, SHA);
        blocked.status = Status::Blocked;
        let s = at_green().advance(Some(&blocked), 0);
        let w = s.pending.as_ref().expect("asked at once");
        assert_eq!(w.reason_code, super::super::debug::REPEATING);
        assert!(s.measured_failures.is_empty() && s.refusals.is_empty());
        assert!(!s.attempts.contains_key(GREEN));
        assert!(s.blocked_asked);
    }

    fn red_review_approves() -> StepReceipt {
        StepReceipt {
            review_approved: Some(true),
            ..ok(RED_REVIEW, CodingReceipt::default())
        }
    }

    /// The engine's rule (tamma #876): blocked green with the red tests edited and no reason is
    /// asked at once (no count spent), and approving accepts only the change to the tests: the
    /// blocked reply is not accepted, so green runs again for it, held to the approved tests.
    #[test]
    fn approving_a_blocked_green_s_edit_accepts_the_tests_only_and_green_runs_again() {
        let mut blocked = green(true, SHA2);
        blocked.status = Status::Blocked;
        let s = at_green().advance(Some(&blocked), 0);
        let w = s.pending.as_ref().expect("asked at once");
        assert_eq!(w.reason_code, RED_TESTS_EDITED);
        let ids: Vec<&str> = w.options.iter().map(|o| o.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                CHOICE_RESTORE_RED_TESTS,
                CHOICE_APPROVE_RED_EDIT,
                CHOICE_ABORT
            ]
        );
        assert!(s.refusals.is_empty() && !s.attempts.contains_key(GREEN));
        assert!(
            w.question
                .starts_with("The step reported that it is blocked. The last attempt passed"),
            "{}",
            w.question
        );
        let approved = decide(
            &s,
            BY_PERSON,
            CHOICE_APPROVE_RED_EDIT,
            Some("AC2 renames it."),
        );
        assert_eq!(approved.stage, RED_REVIEW);
        let reviewed = approved.advance(Some(&red_review_approves()), 0);
        assert_eq!(
            (
                reviewed.stage.as_str(),
                reviewed.red_tests_sha256.as_deref()
            ),
            (GREEN, Some(SHA2)),
            "green again, held to the approved tests"
        );
        assert!(reviewed.is_revision);
        let notes = reviewed.last_notes.clone().unwrap_or_default();
        assert!(
            notes.contains("Still open: The step reported that it is blocked."),
            "{notes}"
        );
        // Green delivering with the approved tests goes on.
        let on = reviewed.advance(Some(&green(true, SHA2)), 0);
        assert_eq!(on.stage, REFACTOR);
    }

    /// Approving the edit of a reply refused only for it accepts the reply with it; a reply that
    /// lacked evidence is not accepted, and green runs again for the evidence.
    #[test]
    fn approving_an_edit_accepts_the_reply_only_when_nothing_else_was_open() {
        let s = edited_three_times();
        let a = decide(
            &s,
            BY_PERSON,
            CHOICE_APPROVE_RED_EDIT,
            Some("AC2 renames it."),
        );
        let reviewed = a.advance(Some(&red_review_approves()), 0);
        assert_eq!(reviewed.stage, REFACTOR, "nothing was open");

        let mut bare = green(true, SHA2);
        bare.coding.as_mut().unwrap().checks = None;
        let mut s = at_green();
        for _ in 0..DEFAULT_MAX_GREEN_ATTEMPTS {
            s = s.advance(Some(&bare), 0);
        }
        assert_eq!(
            s.pending.as_ref().map(|w| w.reason_code.as_str()),
            Some(RED_TESTS_EDITED)
        );
        assert_eq!(s.refusals, ["evidence_missing"; 3]);
        let a = decide(
            &s,
            BY_PERSON,
            CHOICE_APPROVE_RED_EDIT,
            Some("AC2 renames it."),
        );
        let reviewed = a.advance(Some(&red_review_approves()), 0);
        assert_eq!(reviewed.stage, GREEN);
        let notes = reviewed.last_notes.clone().unwrap_or_default();
        assert!(
            notes.contains("Still open: The evidence is missing for:"),
            "{notes}"
        );
    }

    #[test]
    fn restoring_runs_green_again_with_a_fresh_budget_and_the_direction() {
        let s = edited_three_times();
        let d = "Keep greets() exact.";
        let r = decide(&s, BY_ORCHESTRATOR, CHOICE_RESTORE_RED_TESTS, Some(d));
        assert!(r.pending.is_none());
        assert_eq!((r.stage.as_str(), r.is_revision), (GREEN, true));
        assert_eq!(r.attempts[GREEN], 0);
        assert!(!r.failures.contains_key(GREEN));
        assert_eq!(
            r.red_tests_sha256.as_deref(),
            Some(SHA),
            "red's tests still hold"
        );
        assert_eq!(r.unreasoned_red_tests_sha256, None);
        assert_eq!(r.red_edit_restored, [SHA2]);
        assert_eq!(rerun(&r), (Some("red_tests_restored"), None, 0));
        let notes = r.last_notes.clone().unwrap();
        assert!(
            notes.contains("The Orchestrator decided") && notes.contains(d),
            "{notes}"
        );
        assert_eq!(
            r.red_edit_resolutions,
            [RedEditResolution {
                decision: CHOICE_RESTORE_RED_TESTS.into(),
                by: BY_ORCHESTRATOR.into(),
                note: Some(d.into())
            }]
        );
        // The person may restore without words.
        let p = decide(&s, BY_PERSON, CHOICE_RESTORE_RED_TESTS, Some("  "));
        assert_eq!(p.red_edit_restored, [SHA2]);
        let notes = p.last_notes.clone().unwrap();
        assert!(
            notes.contains("The person decided") && !notes.contains("Direction"),
            "{notes}"
        );
        // Who answered is taken once: a later answer is the person's unless the driver says.
        assert_eq!(r.review_answer_by, None);
    }

    /// Approving does not stand in for the review of a test change: the edit goes to that
    /// review with the decider's reason, as an edit that came with a reason does, and the
    /// reviewer judges it. Accepted, the run is held to it; rejected, green goes again.
    #[test]
    fn approving_sends_the_edit_to_the_review_of_a_test_change() {
        let s = edited_three_times();
        let why = "AC-2 asks only for a non-empty greeting.";
        let a = decide(&s, BY_ORCHESTRATOR, CHOICE_APPROVE_RED_EDIT, Some(why));
        assert!(a.pending.is_none());
        assert_eq!(a.stage, RED_REVIEW);
        assert_eq!(a.proposed_red_tests_sha256.as_deref(), Some(SHA2));
        let reason = a.proposed_red_change_reason.clone().unwrap();
        assert!(
            reason.contains(why) && reason.contains("Orchestrator"),
            "{reason}"
        );
        assert!(a.brief().contains(why));
        assert_eq!(
            a.red_tests_sha256.as_deref(),
            Some(SHA),
            "held to red's tests until the review accepts the edit"
        );
        assert!(a.approved_red_changes.is_empty());
        assert_eq!(a.red_edit_resolutions[0].decision, CHOICE_APPROVE_RED_EDIT);
        let review = |approved: bool| StepReceipt {
            review_approved: Some(approved),
            ..ok(RED_REVIEW, CodingReceipt::default())
        };
        // Accepted: the run is held to the edited tests from now on.
        let accepted = a.advance(Some(&review(true)), 0);
        assert_eq!(accepted.stage, REFACTOR);
        assert_eq!(accepted.red_tests_sha256.as_deref(), Some(SHA2));
        assert!(accepted.red_tests_changed);
        assert_eq!(accepted.approved_red_changes.len(), 1);
        assert_eq!(accepted.approved_red_changes[0].sha256, SHA2);
        assert!(accepted.approved_red_changes[0].reason.contains(why));
        let r = accepted.advance(
            Some(&StepReceipt {
                tests_passed: Some(true),
                ..ok(
                    REFACTOR,
                    CodingReceipt {
                        red_tests_sha256: Some(SHA2.into()),
                        ..CodingReceipt::default()
                    },
                )
            }),
            0,
        );
        assert_eq!(r.stage, VERIFY);
        // Rejected: back to green the usual way, on a fresh budget, never to debugging.
        let rejected = a.advance(Some(&review(false)), 0);
        assert!(rejected.pending.is_none());
        assert_eq!(rejected.stage, GREEN);
        assert_eq!(
            rerun(&rejected),
            (Some("needs_revision"), Some(RED_REVIEW), 1)
        );
        assert_eq!(rejected.red_tests_sha256.as_deref(), Some(SHA));
        assert!(rejected.approved_red_changes.is_empty());
        // The rejected edit is remembered (and Tamma restores it, as any refused edit): made
        // again, the Orchestrator may neither approve nor restore it, so the person decides.
        assert_eq!(rejected.red_edit_rejected, [SHA2]);
        assert_eq!(rejected.red_edit_restored, [SHA2]);
        // The rejection spent green's first attempt: the rest of the budget, exactly, makes the
        // same edit before the decision comes back.
        let mut again = rejected;
        for _ in 1..DEFAULT_MAX_GREEN_ATTEMPTS {
            assert!(again.pending.is_none());
            again = again.advance(Some(&green(true, SHA2)), 0);
        }
        assert_eq!(
            again.pending.as_ref().unwrap().reason_code,
            RED_TESTS_EDITED
        );
        let refused = again
            .orchestrator_may_decide_red_edit(CHOICE_APPROVE_RED_EDIT, Some("still right"))
            .unwrap_err();
        assert!(refused.contains("workflow.ask_person"), "{refused}");
        assert!(!again.orchestrator_can_settle_red_edit(true));
        // A new edit is the Orchestrator's to decide again.
        let mut other = again.clone();
        other.unreasoned_red_tests_sha256 = Some(SHA3.into());
        assert!(other
            .orchestrator_may_decide_red_edit(CHOICE_APPROVE_RED_EDIT, Some("r"))
            .is_ok());
        assert!(other.orchestrator_can_settle_red_edit(true));
        // The person may still decide it, approval included; rejected again, it is remembered
        // once. A restore of it is remembered once too.
        let by_person = decide(
            &again,
            BY_PERSON,
            CHOICE_APPROVE_RED_EDIT,
            Some("I checked it"),
        );
        assert_eq!(by_person.stage, RED_REVIEW);
        let twice = by_person.advance(Some(&review(false)), 0);
        assert_eq!(
            (twice.red_edit_rejected.len(), twice.red_edit_restored.len()),
            (1, 1)
        );
        let restored = decide(&again, BY_PERSON, CHOICE_RESTORE_RED_TESTS, None);
        assert_eq!(restored.red_edit_restored, [SHA2]);
        // A review that answered without a verdict did not accept the edit: it is rejected as by
        // a "no", and remembered.
        let silent = a.advance(
            Some(&StepReceipt {
                review_approved: None,
                ..ok(RED_REVIEW, CodingReceipt::default())
            }),
            0,
        );
        assert_eq!(silent.stage, GREEN);
        assert_eq!(silent.red_edit_rejected, [SHA2]);
    }

    /// A review step that failed, stopped or gave no receipt judged nothing: the edit is not
    /// remembered as rejected, nor approved. Green goes again with red's tests, the same edit is
    /// refused as any unreasoned one, and the decision may approve it again (for a review).
    #[test]
    fn a_review_step_that_failed_rejects_nothing_and_approves_nothing() {
        let a = decide(
            &edited_three_times(),
            BY_ORCHESTRATOR,
            CHOICE_APPROVE_RED_EDIT,
            Some("AC-2 asks only for a non-empty greeting."),
        );
        assert_eq!(a.stage, RED_REVIEW);
        let failed = StepReceipt {
            status: Status::Failed,
            ..ok(RED_REVIEW, CodingReceipt::default())
        };
        let stopped = StepReceipt {
            turn_stopped: true,
            ..failed.clone()
        };
        for (receipt, code) in [
            (Some(&failed), "step_failed"),
            (Some(&stopped), TURN_STOPPED),
            (None, "receipt_unreadable"),
        ] {
            let s = a.advance(receipt, 0);
            assert_eq!(s.stage, GREEN, "{code}");
            assert_eq!(rerun(&s).0, Some(code));
            assert!(s.red_edit_rejected.is_empty(), "{code}");
            assert!(s.red_edit_restored.is_empty(), "{code}");
            assert!(s.approved_red_changes.is_empty(), "{code}");
            assert_eq!(s.red_tests_sha256.as_deref(), Some(SHA), "{code}");
            // The failed review is a refusal; a stopped turn counts toward nothing.
            let counted = usize::from(code != TURN_STOPPED);
            assert_eq!(s.refusals.len(), counted, "{code}");
            let mut back = s;
            for _ in counted..DEFAULT_MAX_GREEN_ATTEMPTS as usize {
                assert!(back.pending.is_none(), "{code}");
                back = back.advance(Some(&green(true, SHA2)), 0);
            }
            assert_eq!(
                back.pending.as_ref().map(|w| w.reason_code.as_str()),
                Some(RED_TESTS_EDITED),
                "{code}"
            );
            assert_eq!(back.red_tests_sha256.as_deref(), Some(SHA), "{code}");
            assert!(back
                .orchestrator_may_decide_red_edit(CHOICE_APPROVE_RED_EDIT, Some("r"))
                .is_ok());
        }
    }

    /// A review that said no while the tests failed is still a rejection: it is recorded by
    /// the verdict, not by the code the rerun shows.
    #[test]
    fn a_review_that_said_no_with_failing_tests_rejects_the_edit() {
        let a = decide(
            &edited_three_times(),
            BY_ORCHESTRATOR,
            CHOICE_APPROVE_RED_EDIT,
            Some("AC-2 asks only for a non-empty greeting."),
        );
        let no = StepReceipt {
            review_approved: Some(false),
            tests_passed: Some(false),
            ..ok(RED_REVIEW, CodingReceipt::default())
        };
        let s = a.advance(Some(&no), 0);
        assert_eq!(s.stage, GREEN);
        // The reviewer's word that the tests fail is no run Tamma measured.
        assert_eq!(rerun(&s).0, Some("needs_revision"));
        assert_eq!(s.red_edit_rejected, [SHA2]);
        assert_eq!(s.red_edit_restored, [SHA2]);
        assert!(s.approved_red_changes.is_empty());
        assert_eq!(s.red_tests_sha256.as_deref(), Some(SHA));
    }

    /// What the decisions remember survives the bookmark the run is kept in.
    #[test]
    fn restored_and_rejected_edits_survive_the_bookmark() {
        let mut s = edited_three_times();
        s.red_edit_restored = vec![SHA2.into()];
        s.red_edit_rejected = vec![SHA3.into()];
        let back: State = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.red_edit_restored, [SHA2]);
        assert_eq!(back.red_edit_rejected, [SHA3]);
        assert_eq!(back.unreasoned_red_tests_sha256.as_deref(), Some(SHA2));
        // An older bookmark without them reads as none.
        let mut v = serde_json::to_value(&s).unwrap();
        v.as_object_mut().unwrap().remove("red_edit_restored");
        v.as_object_mut().unwrap().remove("red_edit_rejected");
        let old: State = serde_json::from_value(v).unwrap();
        assert!(old.red_edit_restored.is_empty() && old.red_edit_rejected.is_empty());
    }

    #[test]
    fn approving_needs_a_reason_and_anything_else_asks_again() {
        let s = edited_three_times();
        let seq = s.wait_seq;
        let bare = decide(&s, BY_PERSON, CHOICE_APPROVE_RED_EDIT, None);
        let w = bare.pending.as_ref().expect("asked again");
        assert_eq!(w.reason_code, RED_TESTS_EDITED);
        assert!(w
            .question
            .starts_with("Approving the change needs its reason"));
        assert_eq!(bare.wait_seq, seq + 1);
        assert_eq!(bare.red_tests_sha256.as_deref(), Some(SHA));
        assert!(
            bare.unreasoned_red_tests_sha256.is_some(),
            "still there to approve"
        );
        let typo = decide(&s, BY_PERSON, "aprove", Some("x"));
        assert!(typo
            .pending
            .as_ref()
            .unwrap()
            .question
            .starts_with("\"aprove\" is not one"));
        let empty = decide(&s, BY_PERSON, " ", None);
        assert!(empty
            .pending
            .as_ref()
            .unwrap()
            .question
            .starts_with("No option was chosen"));
        let stop = decide(&s, BY_PERSON, CHOICE_ABORT, None);
        assert_eq!(
            (stop.stage.as_str(), stop.reason_code.as_deref()),
            (HALT, Some("stopped"))
        );
    }

    #[test]
    fn the_orchestrator_decides_edited_red_tests_within_its_authority() {
        let s = edited_three_times();
        assert!(s
            .orchestrator_may_decide_red_edit(CHOICE_ABORT, Some("stop"))
            .is_err());
        assert!(s
            .orchestrator_may_decide_red_edit(CHOICE_RESTORE_RED_TESTS, None)
            .is_err());
        assert!(s
            .orchestrator_may_decide_red_edit(CHOICE_APPROVE_RED_EDIT, Some(" "))
            .is_err());
        assert!(s
            .orchestrator_may_decide_red_edit("other", Some("x"))
            .is_err());
        assert!(s
            .orchestrator_may_decide_red_edit(CHOICE_RESTORE_RED_TESTS, Some("d"))
            .is_ok());
        assert!(s
            .orchestrator_may_decide_red_edit(CHOICE_APPROVE_RED_EDIT, Some("r"))
            .is_ok());
        assert!(s.orchestrator_can_settle_red_edit(true));
        assert!(s.orchestrator_can_settle_red_edit(false));
        // It may restore again while the attempts make a new edit each time ...
        // (an edit right after a restore is asked about at once).
        let restore_then = |by: &str, sha: &str| {
            let again = decide(&s, by, CHOICE_RESTORE_RED_TESTS, Some("d"))
                .advance(Some(&green(true, sha)), 0);
            assert_eq!(
                again.pending.as_ref().unwrap().reason_code,
                RED_TESTS_EDITED
            );
            again
        };
        let new_edit = restore_then(BY_ORCHESTRATOR, SHA3);
        assert!(new_edit
            .orchestrator_may_decide_red_edit(CHOICE_RESTORE_RED_TESTS, Some("d"))
            .is_ok());
        assert!(new_edit.orchestrator_can_settle_red_edit(false));
        let third = decide(
            &new_edit,
            BY_ORCHESTRATOR,
            CHOICE_RESTORE_RED_TESTS,
            Some("d"),
        );
        assert_eq!(third.red_edit_restored, [SHA2, SHA3]);
        // ... but the same edit made again is no progress: approve it, or the person decides.
        let same = restore_then(BY_ORCHESTRATOR, SHA2);
        let refused = same
            .orchestrator_may_decide_red_edit(CHOICE_RESTORE_RED_TESTS, Some("d"))
            .unwrap_err();
        assert!(refused.contains("workflow.ask_person"), "{refused}");
        assert!(same
            .orchestrator_may_decide_red_edit(CHOICE_APPROVE_RED_EDIT, Some("r"))
            .is_ok());
        assert!(same.orchestrator_can_settle_red_edit(true));
        assert!(!same.orchestrator_can_settle_red_edit(false));
        // Whoever restored it: the person's restore of that edit counts too.
        let after_person = restore_then(BY_PERSON, SHA2);
        assert!(after_person
            .orchestrator_may_decide_red_edit(CHOICE_RESTORE_RED_TESTS, Some("d"))
            .is_err());
    }

    #[test]
    fn an_edit_verify_refused_with_passing_tests_is_decided_and_reviewed_back_into_verify() {
        let verify_edit = |passed: Option<bool>| StepReceipt {
            tests_passed: passed,
            ..ok(
                VERIFY,
                CodingReceipt {
                    red_tests_sha256: Some(SHA2.into()),
                    ..CodingReceipt::default()
                },
            )
        };
        // Green again (the refactor is done): on to verify.
        let to_verify = |s: State| s.advance(Some(&green(true, SHA)), 0);
        let mut s = at_verify();
        for i in 0..DEFAULT_MAX_GREEN_ATTEMPTS {
            if i > 0 {
                s = to_verify(s);
                assert_eq!(s.stage, VERIFY);
            }
            s = s.advance(Some(&verify_edit(Some(true))), 0);
        }
        assert_eq!(s.failures[GREEN], ["verify:red_tests_edited"; 3]);
        assert_eq!(s.pending.as_ref().unwrap().reason_code, RED_TESTS_EDITED);
        assert_eq!(s.unreasoned_red_tests_sha256.as_deref(), Some(SHA2));
        // Approved, it goes to the review of a test change, and accepted, back to verify (the
        // refactor is done).
        let a = decide(&s, BY_PERSON, CHOICE_APPROVE_RED_EDIT, Some("fine"));
        assert_eq!(a.stage, RED_REVIEW);
        let a = a.advance(
            Some(&StepReceipt {
                review_approved: Some(true),
                ..ok(RED_REVIEW, CodingReceipt::default())
            }),
            0,
        );
        assert_eq!(
            (a.stage.as_str(), a.red_tests_sha256.as_deref()),
            (VERIFY, Some(SHA2))
        );
        // With no word that the tests passed it is no edit to decide, and nothing failed: the
        // same refusal throughout asks the person.
        let mut s = at_verify();
        for i in 0..DEFAULT_MAX_GREEN_ATTEMPTS {
            if i > 0 {
                s = to_verify(s);
            }
            s = s.advance(Some(&verify_edit(None)), 0);
        }
        assert_eq!(s.failures[GREEN], ["verify:red_tests_edited"; 3]);
        assert_eq!(s.unreasoned_red_tests_sha256, None);
        assert_eq!(s.pending.as_ref().unwrap().reason_code, RETRIES_EXHAUSTED);
    }

    /// A debug hand-off sent the work back to coding with a direction: green runs again with it,
    /// and the round counts as a debug round.
    #[test]
    fn back_to_coding_from_a_debug_hand_off_retries_green_with_the_direction() {
        let mut s = at_green();
        for _ in 0..DEFAULT_MAX_GREEN_ATTEMPTS {
            s = s.advance(Some(&green(false, SHA)), 0);
        }
        assert_eq!(s.pending.as_ref().unwrap().reason_code, NEEDS_DEBUG);
        let d = "Lower-case the greeting.";
        let back = s.apply_human(Some(CHOICE_BACK_TO_CODING), Some(d), 0);
        assert!(back.pending.is_none());
        assert_eq!((back.stage.as_str(), back.debug_rounds), (GREEN, 1));
        assert!(!back.failures.contains_key(GREEN));
        assert_eq!(rerun(&back).0, Some(CHOICE_BACK_TO_CODING));
        let notes = back.last_notes.clone().unwrap();
        assert!(notes.contains("Debugging sent the work back to coding") && notes.contains(d));
        // Without a direction it is a stop, as a hand-off that found nothing.
        let none = s.apply_human(Some(CHOICE_BACK_TO_CODING), Some(" "), 0);
        assert_eq!(
            (none.stage.as_str(), none.reason_code.as_deref()),
            (ESCALATE, Some(NEEDS_DEBUG))
        );
        // Past the run's budget the person decides before green runs again.
        let mut spent = s.clone();
        spent.charge_work(0, MAX_WORK_MS);
        let held = spent.apply_human(Some(CHOICE_BACK_TO_CODING), Some(d), 0);
        assert_eq!(
            held.pending.as_ref().map(|w| w.reason_code.as_str()),
            Some(super::super::debug::REPEATING)
        );
    }
}
