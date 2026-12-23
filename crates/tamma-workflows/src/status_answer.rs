//! Story D15-26 Part A: live `status-answer` workflow (`Local · Lite · Full` parity).
//!
//! Answers any person's status-shaped question ("is X done?", "what's waiting on me?",
//! "did we decide Y?", "why did the run stop?") exclusively from live sources read in the
//! current turn — never from stale PR bodies, static docs, or memory.
//!
//! Pipeline:
//! 1. `classify` (`orchestrator`): determine subject tokens and which live sources bear on it.
//! 2. `gather` (`researcher`, read-only, level 0): read live sources from the DCB event outbox,
//!    decision/task board, workflow runs & bookmarks, thread/sub-thread history, approvals,
//!    and linked tracker/PR records.
//! 3. `reconcile` (`researcher`): apply strict precedence — **live source wins over docs and
//!    PR bodies**; **newest event wins over older ones**. List every stale doc/PR body/label.
//! 4. `answer` (`orchestrator`, main-chat reply; `agent.ask.person` forbidden): synthesize
//!    Done / Waiting (and on whom) / What's next with full source links, run the deterministic
//!    computed claim-source check (NOT model-judged), and loop back to `gather` if any state
//!    claim lacks a source read in this run.
//! 5. `fix-stale` (`orchestrator` bookkeeping): update each stale PR description line or PR
//!    label at its action's own level (`forge.pr.edit`, `forge.pr.label`), through the normal
//!    action gate: under the dial it runs at once, above it the person is asked in the inbox,
//!    and a denied or declined edit is flagged instead. A stale doc, or an item with no safe
//!    edit, is flagged. Each edit records `STATUS.STALE.UPDATED`, each flag
//!    `STATUS.STALE.FLAGGED` (see [`crate::status_fix_stale`]). Today's `gather` sets no edit
//!    target (it never reads PR descriptions or labels live), so every stale item is still
//!    flagged until a live PR reader feeds this path.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::engine::{StageDef, Step, WorkflowDefinition, WorkflowRow};
use crate::error::Result;
use crate::events::ev;
use crate::orc::{record_message, OrcMessage};
use crate::repo_hygiene::LocalOp;
use crate::service::{receipt_lookup, receipt_store};
use crate::shared_flows::Primitive;
use crate::Workflows;

/// Reads a caller-supplied field. `workflow_start` nests the caller's fields under
/// `params.input`; top-level params (e.g. `brief`, `title`) are the fallback.
fn input_param<'a>(wf: &'a WorkflowRow, key: &str) -> &'a Value {
    let nested = &wf.params["input"][key];
    if nested.is_null() {
        &wf.params[key]
    } else {
        nested
    }
}

/// Full Desktop deep link for a local source: `tamma://workflow/<id>[?cursor=<seq>]` when the
/// source belongs to a run (the route `tamma desktop` and the shell handoff already accept),
/// else `tamma://inbox`.
fn desktop_link(workflow_id: Option<&str>, cursor: Option<i64>) -> String {
    let Some(id) = workflow_id.filter(|id| !id.is_empty()) else {
        return "tamma://inbox".to_owned();
    };
    let encoded: String = id
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect();
    match cursor {
        Some(seq) => format!("tamma://workflow/{encoded}?cursor={seq}"),
        None => format!("tamma://workflow/{encoded}"),
    }
}

pub const DEFINITION_ID: &str = "status-answer";
pub const DEFINITION_ALIAS: &str = "adl.status-answer";
/// The shared local flow built from the same steps (the `status.*` primitives below). Status
/// questions still run [`definition`]; the host provides this one's definition.
pub const SHARED_FLOW_ID: &str = "status.report";

/// Whether a row of `workflows` (as `table`) is a status run, as SQL: one of the ids a status
/// question runs under, or a run whose graph has a status step (a `status.*` action, or a
/// status step of the built-in definition), whatever its flow is called. The gather leaves
/// status runs out: their own rows and events would answer the question with itself. The ids
/// are constants without quotes, so they are safe as literals.
fn status_run_sql(table: &str) -> String {
    let ids = OWN_IDS
        .iter()
        .map(|id| format!("'{id}'"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "({table}.definition_id IN ({ids}) OR EXISTS (SELECT 1 FROM json_each({table}.graph) s
           WHERE json_extract(s.value, '$.action') LIKE 'status.%'
              OR json_extract(s.value, '$.op') LIKE 'status!_%' ESCAPE '!'))"
    )
}
const OWN_IDS: [&str; 3] = [DEFINITION_ID, DEFINITION_ALIAS, SHARED_FLOW_ID];
pub const STALE_FLAGGED_EVENT: &str = "STATUS.STALE.FLAGGED";
pub const STALE_UPDATED_EVENT: &str = "STATUS.STALE.UPDATED";
/// Event types follow `AGGREGATE.ACTION.STATUS`, which the event store enforces.
pub const ANSWERED_EVENT: &str = "STATUS.ANSWER.COMPLETED";
/// Maximum gathers in one run (the first and its loop-backs) when the deterministic
/// claim-source check finds unsourced claims.
pub const MAX_GATHER_LOOPS: u32 = 3;
/// The most times a flow's `status.answer` may send the run back to gather (the ceiling of
/// `max_gather_loops`).
pub const MAX_LOOP_BACKS: u32 = MAX_GATHER_LOOPS - 1;
/// The broad question Tamma Desktop's Overview asks: every part of the answer, no subject.
pub const OVERVIEW_QUESTION: &str = "What's the status?";
/// The run id an Overview check's read is made as before any run is stored
/// ([`Workflows::workflow_status_answer`]): the same for every check, so two reads of an
/// unchanged project are the same.
const UNSTORED_CHECK: &str = "status-overview-unstored";
/// `workflow.status_answer` when its run did not finish: the answer would be empty, not "nothing
/// recorded", so the caller keeps its last good answer and offers to check again.
pub const STATUS_INCOMPLETE_CODE: &str = "STATUS_ANSWER.INCOMPLETE";

/// Live source families that `gather` can read in a turn (read-only, level 0).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveSourceKind {
    EventStore,
    DecisionBoard,
    WorkflowRuns,
    ThreadHistory,
    PullRequests,
    TrackerIssues,
    Approvals,
}

impl LiveSourceKind {
    pub const ALL: [Self; 7] = [
        Self::EventStore,
        Self::DecisionBoard,
        Self::WorkflowRuns,
        Self::ThreadHistory,
        Self::PullRequests,
        Self::TrackerIssues,
        Self::Approvals,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::EventStore => "event store",
            Self::DecisionBoard => "decision board",
            Self::WorkflowRuns => "workflow runs",
            Self::ThreadHistory => "thread history",
            Self::PullRequests => "PRs & checks",
            Self::TrackerIssues => "tracker issues",
            Self::Approvals => "approvals",
        }
    }
}

/// Precedence tier used during `reconcile`: live sources ALWAYS outrank docs / PR bodies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceTier {
    /// Static documentation, PR descriptions, or cached labels (lowest authority).
    DocOrPrBody = 0,
    /// Live runtime source (event store, decision board, workflow engine, approvals).
    Live = 1,
}

/// One source record read during `gather` in this run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatheredSource {
    /// Stable identifier of this read record (referenced by claims in `answer`).
    pub source_id: String,
    /// Workflow run that performed this read (computed check verifies current run).
    pub read_in_run_id: String,
    /// Logical entity/subject key (e.g., `"decision:model-routing"`, `"run:wf-1"`, `"pr:855"`).
    pub entity_key: String,
    pub kind: LiveSourceKind,
    pub tier: SourceTier,
    /// Monotonic event sequence or revision for tie-breaking newest-wins.
    pub seq: i64,
    pub recorded_at: String,
    /// State reported by this source (e.g. `"decided"`, `"pending"`, `"completed"`, `"running"`, `"awaiting_approval"`).
    pub state: String,
    pub title: String,
    pub summary: String,
    pub waiting_on: Option<String>,
    /// Full link or canonical reference (`https://...`, `event:#42`, `run:wf-1`, `task:t-1`).
    pub link: String,
    /// For a doc, PR description or label: where the stale text is, so `fix-stale` can
    /// update it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<StaleTarget>,
}

/// Where a doc, PR description or label read in `gather` lives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StaleTarget {
    /// One line of a pull request's description.
    PrBody {
        repo: String,
        number: u64,
        /// The line as read, exactly.
        line: String,
    },
    /// A label on a pull request.
    PrLabel {
        repo: String,
        number: u64,
        label: String,
        /// The label the live state calls for, when the project has one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        live_label: Option<String>,
    },
    /// A document in the repository.
    Doc { path: String },
}

/// Classification output from step 1 (`classify`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusClassification {
    pub question: String,
    pub subject_tokens: Vec<String>,
    pub sources_to_read: Vec<LiveSourceKind>,
    /// The one part of the answer the question asks for, or every part when `None`. Waiting is
    /// set only for a broad question (no subject tokens: "what's waiting on me?"); Done
    /// ("what's done…") and Next ("what's next…") are set with or without subject tokens.
    #[serde(default)]
    pub focus: Option<ClaimBucket>,
    /// A broad "why did the run fail?": only failed work is shown, not every wait.
    #[serde(default)]
    pub failed_only: bool,
}

/// One state claim emitted in `answer`, backed by a `source_id` read in `gather`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusClaim {
    pub bucket: ClaimBucket,
    pub entity_key: String,
    pub statement: String,
    pub waiting_on: Option<String>,
    pub source_id: String,
    pub source_link: String,
    /// The recorded state behind the claim (`failed`, `waiting`…).
    #[serde(default)]
    pub state: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimBucket {
    Done,
    Waiting,
    Next,
    /// A recorded state this flow does not classify (shown as is, never guessed into a bucket).
    Other,
}

/// A stale doc, PR body, or label discovered when a live source disagrees with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaleSourceFinding {
    pub entity_key: String,
    pub stale_source_id: String,
    pub stale_link: String,
    pub stale_claim: String,
    pub live_source_id: String,
    pub live_link: String,
    pub live_state: String,
    pub suggested_action: String,
    /// What the stale source says (its state, as read).
    #[serde(default)]
    pub stale_state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<StaleTarget>,
}

/// Reconciled truth produced by step 3 (`reconcile`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconciledStatus {
    pub claims: Vec<StatusClaim>,
    pub stale_items: Vec<StaleSourceFinding>,
    pub sources_checked: Vec<String>,
    /// Sources the question needed that could not be read this turn ("could not read X").
    #[serde(default)]
    pub sources_unread: Vec<String>,
    /// Plain notes for the reader: truncated reads, sources read only from local records.
    #[serde(default)]
    pub notes: Vec<String>,
    /// The part of the answer the question asked for (see [`StatusClassification::focus`]).
    #[serde(default)]
    pub focus: Option<ClaimBucket>,
    /// Show failed work only (see [`StatusClassification::failed_only`]).
    #[serde(default)]
    pub failed_only: bool,
}

/// Deterministic result of the computed done check (step 4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputedClaimCheck {
    pub ok: bool,
    pub unsourced_claim_ids: Vec<String>,
}

/// Workflow definition for `status-answer` (5 stages, zero `agent.ask.person` steps).
pub fn definition() -> WorkflowDefinition {
    let step = |id: &str, op| StageDef::Local {
        stage_id: id.into(),
        op,
    };
    WorkflowDefinition {
        id: DEFINITION_ID.into(),
        version: 1,
        title: "Answer status from live sources".into(),
        description: "Classify → gather live sources (read-only) → reconcile (live wins over stale docs; newest event wins) → answer with computed claim-source check → flag stale docs/PR bodies.".into(),
        stages: vec![
            step("classify", LocalOp::StatusClassify),
            step("gather", LocalOp::StatusGather),
            step("reconcile", LocalOp::StatusReconcile),
            step("answer", LocalOp::StatusAnswer),
            step("fix-stale", LocalOp::StatusFixStale),
        ],
        deliverable_stage: Some("answer".into()),
        status_check: true,
    }
}

/// The status steps as primitives a shared flow calls: the same code, each a read (`fs.read`,
/// level 0) as in [`definition`]. `status.fix_stale` asks for each edit through that edit's own
/// matrix action. Their outputs give no `outcome`, so no trigger can skip on one.
const fn read_step(
    id: &'static str,
    title: &'static str,
    description: &'static str,
    after: &'static [&'static str],
    needs_own_run: bool,
) -> Primitive {
    Primitive {
        id,
        action_key: "fs.read",
        level: 0,
        mutating: false,
        title,
        description,
        outcomes: &[],
        after,
        needs_own_run,
    }
}

// Classifying a question makes the flow answer one start.
pub const CLASSIFY: Primitive = read_step(
    "status.classify",
    "Classify the status question",
    "Reads the question text and decides which live sources and sections apply. Changes nothing.",
    &[],
    true,
);
pub const GATHER: Primitive = read_step(
    "status.gather",
    "Gather the live sources",
    "Reads Tamma's own live records (tasks, runs, events, notes and linked issues) within the row limits given. Changes nothing.",
    &["status.classify"],
    false,
);
pub const RECONCILE: Primitive = read_step(
    "status.reconcile",
    "Reconcile the sources",
    "Compares the gathered live records against older docs or labels so live runtime state wins. Changes nothing.",
    &["status.gather"],
    false,
);
pub const ANSWER: Primitive = read_step(
    "status.answer",
    "Answer from the sources",
    "Builds the status reply from the reconciled sources, checking every claim against a source read in this run. Changes nothing.",
    &["status.gather", "status.reconcile"],
    false,
);
pub const FIX_STALE: Primitive = read_step(
    "status.fix_stale",
    "Fix or flag the stale sources",
    "Flags stale status sources and proposes any needed updates through each edit's own approval gate.",
    &["status.answer"],
    false,
);

/// `status.gather`'s parameters: rows read per source, newest first. The constants are the
/// ceilings; a flow may read fewer, never more.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GatherParams {
    pub task_rows: usize,
    pub run_rows: usize,
    pub event_rows: usize,
    pub note_rows: usize,
    pub link_rows: usize,
}

impl GatherParams {
    /// The ceilings, which the built-in `status-answer` (no parameters) uses.
    pub const CEILINGS: GatherParams = GatherParams {
        task_rows: TASK_ROWS,
        run_rows: RUN_ROWS,
        event_rows: EVENT_ROWS,
        note_rows: NOTE_ROWS,
        link_rows: LINK_ROWS,
    };

    /// Each limit within the code's floor and ceiling, or the first one that is not, by name.
    /// Never clamped: a flow that asks for more or less is refused when it loads.
    pub fn check(&self) -> std::result::Result<(), String> {
        let c = Self::CEILINGS;
        within(
            "status.gather",
            "task_rows",
            self.task_rows,
            MIN_ROWS,
            c.task_rows,
        )?;
        within(
            "status.gather",
            "run_rows",
            self.run_rows,
            MIN_ROWS,
            c.run_rows,
        )?;
        within(
            "status.gather",
            "event_rows",
            self.event_rows,
            MIN_ROWS,
            c.event_rows,
        )?;
        within(
            "status.gather",
            "note_rows",
            self.note_rows,
            MIN_ROWS,
            c.note_rows,
        )?;
        within(
            "status.gather",
            "link_rows",
            self.link_rows,
            MIN_ROWS,
            c.link_rows,
        )
    }
}

/// The fewest rows a flow may read per source: a safety floor (a source is always read). How
/// many make a good answer is the flow's to say.
pub const MIN_ROWS: usize = 1;
/// The shortest claim line a flow may ask for: a safety floor (a claim is never empty). How
/// long makes a good answer is the flow's to say.
pub const MIN_CLAIM_CHARS: usize = 1;

/// `value` of `step`'s `limit` within `[floor, ceiling]`, or why not.
fn within(
    step: &str,
    limit: &str,
    value: usize,
    floor: usize,
    ceiling: usize,
) -> std::result::Result<(), String> {
    if (floor..=ceiling).contains(&value) {
        Ok(())
    } else {
        Err(format!(
            "{step}'s {limit} is {value}; it must be between {floor} and {ceiling}"
        ))
    }
}

/// `status.answer`'s parameters. The constants are the ceilings; a flow may ask for less,
/// never more.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnswerParams {
    /// How many times the answer may send the run back to gather when a claim has no source:
    /// `0` gathers once and never loops back (ceiling [`MAX_LOOP_BACKS`]).
    pub max_gather_loops: u32,
    /// Most claims listed per section; the rest are counted, not dropped silently.
    pub max_claims_per_section: usize,
    /// Longest single claim line, after redaction. Source links are not shortened by it.
    pub max_claim_chars: usize,
}

impl AnswerParams {
    /// The ceilings, which the built-in `status-answer` (no parameters) uses.
    pub const CEILINGS: AnswerParams = AnswerParams {
        max_gather_loops: MAX_LOOP_BACKS,
        max_claims_per_section: MAX_CLAIMS_PER_SECTION,
        max_claim_chars: MAX_CLAIM_CHARS,
    };

    /// Each limit within the code's floor and ceiling, or the first one that is not, by name.
    /// Never clamped: a flow that asks for more or less is refused when it loads.
    pub fn check(&self) -> std::result::Result<(), String> {
        let c = Self::CEILINGS;
        let step = "status.answer";
        within(
            step,
            "max_gather_loops",
            self.max_gather_loops as usize,
            0,
            c.max_gather_loops as usize,
        )?;
        within(
            step,
            "max_claims_per_section",
            self.max_claims_per_section,
            1,
            c.max_claims_per_section,
        )?;
        within(
            step,
            "max_claim_chars",
            self.max_claim_chars,
            MIN_CLAIM_CHARS,
            c.max_claim_chars,
        )
    }
}

/// The status primitive a step of the built-in `status-answer` (a local op) runs.
fn op_action(op: LocalOp) -> Option<&'static str> {
    Some(match op {
        LocalOp::StatusClassify => "status.classify",
        LocalOp::StatusGather => "status.gather",
        LocalOp::StatusReconcile => "status.reconcile",
        LocalOp::StatusAnswer => "status.answer",
        LocalOp::StatusFixStale => "status.fix_stale",
        _ => return None,
    })
}

/// The index and id of the step of `wf` that runs status primitive `action`, whatever the flow
/// named it.
fn step_of<'a>(wf: &'a WorkflowRow, action: &str) -> Option<(usize, &'a str)> {
    wf.graph.iter().enumerate().find_map(|(i, s)| match s {
        StageDef::Action {
            stage_id,
            action: a,
            ..
        } if a == action => Some((i, stage_id.as_str())),
        StageDef::Local { stage_id, op } if op_action(*op) == Some(action) => {
            Some((i, stage_id.as_str()))
        }
        _ => None,
    })
}

/// The output of the step of `wf` that ran status primitive `action`.
pub(crate) fn output_of<'a>(wf: &'a WorkflowRow, action: &str) -> Option<&'a Value> {
    step_of(wf, action).and_then(|(_, id)| wf.outputs.get(id))
}

/// Steps that take no parameters (`status.classify`, `status.reconcile`, `status.fix_stale`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoParams {}

/// Longest message (in words) still read as a status question: a long message is a request
/// that may mention status, not a question about it.
const MAX_STATUS_QUESTION_WORDS: usize = 24;

/// Orchestrator flow-selection rule: returns `true` for status-shaped questions asked by a
/// person so they ALWAYS route to `status-answer` rather than a direct LLM reply.
///
/// A wrong route (a coding question answered from project records) costs more than a miss (a
/// status question answered by the normal turn), so when in doubt this says no. A status
/// question:
/// - is short, makes no request ("make …", "… can you fix it", "please fix …"; a trailing
///   "please" is fine), and is not about the product's status UI or about code;
/// - has one of these shapes, matched word by word:
///   - an opening phrase ("what's waiting", "why did the run fail", "where are we", "what's
///     next") followed by nothing, fillers ("yet", "on me") or the work ("for D15");
///   - "is/did/has/which/what/who <work> <state>": the subject's last word is the work ("the
///     PR", "D15", "the agents"; never "the run button"), "it" only as the whole subject of
///     "is/did/has/was" ("is it done?"), and the state word ends the question, give or take
///     fillers or more work ("merged into the release branch");
///   - "how's <work> going?", "where is <work> at?", "what happened to <work>?";
///   - a short whole question with only fillers after it ("status?", "are we done?", "what's
///     new?"; not "what's new in the release?");
///   - "did we decide <short name>?" (not "… to use rust", not "… on a color for the button");
/// - or, in Arabic and only after every English guard, a status phrase followed by nothing,
///   fillers or the work, with no imperative, no code noun and no English word (see
///   [`is_arabic_status_question`]).
///
/// The work is a work noun ("the PR", "the project", "the pull request"; not "the request")
/// or an id (`D15`, `D15-26`, `#855`, `ISSUE-7`; not `s3`, `x86` or `i18n`).
pub fn is_status_question(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_lowercase();
    let lower = lower.replace(['’', '‘'], "'");
    if lower.split_whitespace().count() > MAX_STATUS_QUESTION_WORDS || lower.contains('\n') {
        return false;
    }

    // Requests, even ones that mention status ("make the status panel collapsible").
    for imperative in [
        "fix ",
        "implement ",
        "build ",
        "create ",
        "add ",
        "refactor ",
        "delete ",
        "remove ",
        "update ",
        "write ",
        "merge ",
        "work on ",
        "address ",
        "run ",
        "deploy ",
        "make ",
        "change ",
        "show ",
        "rename ",
        "set ",
        "move ",
        "open ",
        "close ",
        "hide ",
        "display ",
        "please ",
        "please,",
        "can you ",
        "could you ",
        "would you ",
        "will you ",
        "let's ",
        "lets ",
        "i want ",
        "i need ",
        "we need ",
        "help ",
        "explain ",
        "start ",
        "stop ",
        "retry ",
        "restart ",
        "resume ",
        "cancel ",
        "approve ",
        "reject ",
        "review ",
        "test ",
        "check ",
        "draft ",
        "plan ",
        "design ",
        "use ",
        "put ",
        "turn ",
    ] {
        if lower.starts_with(imperative) {
            return false;
        }
    }
    // About the product's own status UI or code, not about the work.
    for topic in [
        "status code",
        "status bar",
        "status panel",
        "status icon",
        "status badge",
        "status field",
        "status column",
        "status enum",
        "status line",
        "status text",
        "status page",
        "function",
        "method",
        "()",
        "every push",
        "always",
    ] {
        if lower.contains(topic) {
            return false;
        }
    }
    // A request later in the message ("…, and can you fix it").
    if MID_REQUESTS.iter().any(|r| contains_word(&lower, r)) {
        return false;
    }

    let w = question_words(&lower);
    if w.is_empty() {
        return false;
    }
    // "Please" asks for something unless it closes the question ("what's the status please?").
    if w.iter()
        .position(|x| x == "please")
        .is_some_and(|i| i + 1 < w.len())
    {
        return false;
    }
    // Arabic, after every English guard: "ما الحالة؟ can you fix it" is a request.
    if is_arabic_status_question(&lower) {
        return true;
    }
    let w: Vec<&str> = w.iter().map(String::as_str).collect();

    // Opening phrases, then nothing, fillers, or the work.
    for opening in STRICT_OPENINGS {
        if let Some(rest) = strip_words(&w, opening) {
            if tail_is_about_the_work(rest) {
                return true;
            }
        }
    }
    // Short whole questions: only fillers may follow ("what's new in the release?" asks
    // about a release's contents, not the project's status).
    for whole in [
        "status",
        "are we done",
        "what is new",
        "anything new",
        "any news",
    ] {
        if strip_words(&w, whole).is_some_and(|rest| rest.iter().all(|x| FILLERS.contains(x))) {
            return true;
        }
    }
    // Decisions are named by anything ("did we decide model-routing?"), but by a short name
    // only: not a clause ("to use rust") or a thing in another thing ("on a color for the
    // button").
    for opening in [
        "did we decide",
        "have we decided",
        "was it decided",
        "has it been decided",
    ] {
        if let Some(rest) = strip_words(&w, opening) {
            let rest = match rest.first() {
                Some(&("on" | "about")) => &rest[1..],
                _ => rest,
            };
            let rest: Vec<&str> = rest
                .iter()
                .copied()
                .filter(|x| !FILLERS.contains(x))
                .collect();
            if !rest.is_empty()
                && rest.len() <= 4
                && rest
                    .iter()
                    .all(|x| !PREPOSITIONS.contains(x) && !CLAUSE_WORDS.contains(x))
            {
                return true;
            }
        }
    }
    // "How's D15 going?", "how is the PR coming along?"
    if let Some(rest) = strip_words(&w, "how is") {
        for end in ["going", "coming along"] {
            let end: Vec<&str> = end.split(' ').collect();
            if let Some(pos) = find_words(rest, &end) {
                if is_work_subject(&rest[..pos], false)
                    && tail_is_about_the_work(&rest[pos + end.len()..])
                {
                    return true;
                }
            }
        }
    }
    // "Where is the PR for D14 at?"
    if let Some(rest) = strip_words(&w, "where is") {
        if rest.last() == Some(&"at") && is_work_subject(&rest[..rest.len() - 1], false) {
            return true;
        }
    }
    // "What happened to the run?"
    for opening in ["what happened", "what is happening"] {
        if let Some(rest) = strip_words(&w, opening) {
            let rest = match rest.first() {
                Some(&("to" | "with" | "on" | "in")) => &rest[1..],
                _ => rest,
            };
            if is_work_subject(rest, false) {
                return true;
            }
        }
    }

    // "Is <work> done?", "which tasks are blocked?", "did the agent finish?"
    let Some(&opening) = w.first() else {
        return false;
    };
    if !matches!(
        opening,
        "is" | "are" | "has" | "have" | "did" | "was" | "were" | "which" | "what" | "who"
    ) {
        return false;
    }
    // The state word that ends the question (the last one whose tail is fillers or work).
    let state = (1..w.len()).rev().find_map(|k| {
        ASKS_STATE.iter().find_map(|s| {
            let s: Vec<&str> = s.split(' ').collect();
            if !w[k..].starts_with(&s) {
                return None;
            }
            let tail = &w[k + s.len()..];
            // "Is D15 running?" asks about the work; "what is the build running on?" asks what
            // it runs on, so after "running" only fillers may follow.
            // "What is CI running?" asks what it runs, not whether it is.
            let tail_ok = if s == ["running"] {
                opening != "what" && tail.iter().all(|x| FILLERS.contains(x))
            } else {
                tail_is_about_the_work(tail)
            };
            tail_ok.then_some(k)
        })
    });
    let Some(k) = state else {
        return false;
    };
    let it_allowed = matches!(opening, "is" | "has" | "did" | "was");
    is_work_subject(&w[1..k], it_allowed)
}

/// Opening phrases (contractions spelled out: "what's" → "what is") that make a status question
/// when followed by nothing, fillers or the work.
const STRICT_OPENINGS: [&str; 49] = [
    "what is waiting",
    "who is waiting",
    "what is blocked",
    "anything waiting",
    "anything blocked",
    "is anything running",
    "is anything waiting",
    "is anything blocked",
    "why did the run stop",
    "why did it stop",
    "why is the run stopped",
    "why is it stopped",
    "why did the workflow stop",
    "why did the run fail",
    "why did it fail",
    "why did the build fail",
    "why is ci red",
    "why is ci failing",
    "is ci green",
    "is ci red",
    "is ci passing",
    "are the checks green",
    "are checks passing",
    "did the build finish",
    "did the build pass",
    "did ci pass",
    "what is the status",
    "what is the project status",
    "what is the status update",
    "status update",
    "project status",
    "where are we",
    "where do we stand",
    "any open decisions",
    "any pending decisions",
    "any pending approvals",
    "are the plans waiting",
    "any updates",
    "any update",
    "any progress",
    "any blockers",
    "what is pending",
    "what is left",
    "what needs my attention",
    "what needs attention",
    "what is next",
    "what comes next",
    "what is done",
    "what is running",
];

/// Requests made later in a message: it asks for work, even if it opens like a question.
const MID_REQUESTS: [&str; 18] = [
    "can you",
    "could you",
    "would you",
    "will you",
    "and fix",
    "then fix",
    "fix it",
    "fix this",
    "fix that",
    "and add",
    "and change",
    "and update",
    "and make",
    "and implement",
    "and write",
    "and remove",
    "and refactor",
    "and rename",
];

/// Nouns naming the work a status question is about. A subject is about the work only when
/// its last word is one of these ("the run", not "the run button").
const WORK_NOUNS: [&str; 44] = [
    "review",
    "reviews",
    "deploy",
    "deploys",
    "job",
    "jobs",
    "feature",
    "features",
    "work",
    "run",
    "runs",
    "build",
    "builds",
    "ci",
    "pr",
    "prs",
    "story",
    "stories",
    "task",
    "tasks",
    "epic",
    "epics",
    "issue",
    "issues",
    "ticket",
    "tickets",
    "workflow",
    "workflows",
    "plan",
    "plans",
    "spec",
    "decision",
    "decisions",
    "release",
    "deployment",
    "sprint",
    "pipeline",
    "branch",
    "migration",
    "agent",
    "agents",
    "checks",
    "project",
    "projects",
];

/// State words a status question asks about.
const ASKS_STATE: [&str; 29] = [
    "done",
    "finished",
    "finish",
    "merged",
    "decided",
    "approved",
    "landed",
    "blocked",
    "waiting",
    "stopped",
    "stop",
    "paused",
    "running",
    "in progress",
    "still open",
    "ready to merge",
    "complete",
    "completed",
    "shipped",
    "released",
    "green",
    "red",
    "passing",
    "failing",
    "failed",
    "fail",
    "pass",
    "doing",
    "succeed",
];

/// Words that may follow a state word (or an opening) without changing what is asked.
const FILLERS: [&str; 22] = [
    "yet", "now", "already", "still", "today", "so", "far", "then", "please", "ok", "right", "or",
    "not", "me", "us", "you", "them", "anyone", "someone", "whom", "main", "here",
];
const PREPOSITIONS: [&str; 10] = [
    "on", "for", "to", "into", "in", "at", "of", "by", "with", "from",
];
const DETERMINERS: [&str; 10] = [
    "the", "a", "an", "this", "that", "our", "my", "your", "these", "those",
];
/// Words that make a subject a clause ("it possible to make the test", "when the request is"),
/// not a noun phrase naming the work.
const CLAUSE_WORDS: [&str; 26] = [
    "when", "if", "to", "does", "do", "did", "make", "get", "there", "way", "possible", "while",
    "because", "should", "would", "could", "can", "will", "i", "we", "how", "why", "what", "which",
    "who", "it",
];
/// Auxiliaries and adverbs around a subject ("which tasks ARE blocked", "has D15 BEEN merged").
const AUX: [&str; 14] = [
    "is", "are", "was", "were", "has", "have", "been", "being", "be", "still", "already", "all",
    "really", "finally",
];

/// The message as words, lower case, contractions spelled out ("what's" → "what is"),
/// punctuation trimmed from each word's ends ("next.js" stays one word).
fn question_words(lower: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in lower.split(|c: char| c.is_whitespace() || c == ',' || c == ';') {
        let word = raw.trim_matches(|c: char| {
            matches!(
                c,
                '?' | '!' | '.' | ':' | '(' | ')' | '"' | '\'' | '`' | '«' | '»'
            )
        });
        if word.is_empty() {
            continue;
        }
        match word {
            "what's" | "whats" => out.extend(["what".to_owned(), "is".to_owned()]),
            "how's" | "hows" => out.extend(["how".to_owned(), "is".to_owned()]),
            "where's" => out.extend(["where".to_owned(), "is".to_owned()]),
            "who's" => out.extend(["who".to_owned(), "is".to_owned()]),
            _ => out.push(word.to_owned()),
        }
    }
    out
}

/// `w` without the opening `phrase`, if it opens with it.
fn strip_words<'a, 'b>(w: &'a [&'b str], phrase: &str) -> Option<&'a [&'b str]> {
    let p: Vec<&str> = phrase.split(' ').collect();
    w.starts_with(&p).then(|| &w[p.len()..])
}

fn find_words(w: &[&str], needle: &[&str]) -> Option<usize> {
    (0..w.len()).find(|&i| w[i..].starts_with(needle))
}

/// A story/epic id, an issue/PR number, or a number right after a work noun ("run 1").
fn is_work_word(w: &[&str], i: usize) -> bool {
    let word = w[i];
    // "the pull request", never "the request" alone (an HTTP request is not the work).
    if matches!(word, "request" | "requests") {
        return i > 0 && matches!(w[i - 1], "pull" | "merge" | "change");
    }
    WORK_NOUNS.contains(&word)
        || has_work_ref(word)
        || (word.chars().all(|c| c.is_ascii_digit()) && i > 0 && WORK_NOUNS.contains(&w[i - 1]))
}

/// What may follow a state word or an opening: nothing, fillers, or more of the work
/// ("on me", "for D15", "into the release branch"). Anything else ("on port 8080", "in rust",
/// "to compile") makes it a question about something else.
fn tail_is_about_the_work(tail: &[&str]) -> bool {
    // "to" leads to the work ("merged to main", "assigned to me", "to the release branch"), never
    // to a verb: "how is the build going to run?" asks about a design, not the work's status.
    let infinitive = (0..tail.len()).any(|i| {
        tail[i] == "to"
            && tail.get(i + 1).is_some_and(|next| {
                !FILLERS.contains(next) && !DETERMINERS.contains(next) && !has_work_ref(next)
            })
    });
    if infinitive {
        return false;
    }
    (0..tail.len()).all(|i| {
        let x = tail[i];
        FILLERS.contains(&x)
            || PREPOSITIONS.contains(&x)
            || DETERMINERS.contains(&x)
            || is_work_word(tail, i)
    })
}

/// Whether `subject` names the work: a short noun phrase whose last word is a work noun or
/// id ("the PR for D15": every part's last word), or "it"/"anything" alone when `it_allowed`.
fn is_work_subject(subject: &[&str], it_allowed: bool) -> bool {
    let mut s = subject;
    while let Some((first, rest)) = s.split_first() {
        if AUX.contains(first) || DETERMINERS.contains(first) {
            s = rest;
        } else {
            break;
        }
    }
    while let Some((last, rest)) = s.split_last() {
        if AUX.contains(last) {
            s = rest;
        } else {
            break;
        }
    }
    if let [only] = s {
        if matches!(*only, "it" | "anything" | "everything") {
            return it_allowed;
        }
    }
    if s.is_empty() || s.len() > 6 || s.iter().any(|x| CLAUSE_WORDS.contains(x)) {
        return false;
    }
    // Each part ("the PR" / "D15" in "the PR for D15") ends on the work.
    let mut start = 0;
    for i in 0..=s.len() {
        if i == s.len() || PREPOSITIONS.contains(&s[i]) {
            let part = &s[start..i];
            let part_start = start;
            let Some(last) = part.len().checked_sub(1) else {
                return false;
            };
            if !is_work_word(s, part_start + last) {
                return false;
            }
            start = i + 1;
        }
    }
    true
}

/// Arabic status questions (the app ships an Arabic locale), read word by word with diacritics
/// ignored. Like English:
/// - the message opens with a status phrase, and what follows it is nothing, fillers ("من
///   فضلك", "الآن") or the work ("في المشروع", "D15"); "ما حالة" (the status of), "ما التالي"
///   (what next), "هل تم" (has … been done) and "ماذا بعد" (what after) also need the work;
/// - an imperative (اكتب, احذف, غيّر, …) or a code noun (متغير, دالة, للصفحة, …) anywhere makes
///   it something else, and so does any Latin word that is not an id ("can you fix it");
/// - proclitics (و, ف, ب, ل, لل, ال) are stripped before nouns are compared, so "للمشروع" is
///   the project and "للصفحة" the page.
fn is_arabic_status_question(lower: &str) -> bool {
    const PHRASES: [&str; 10] = [
        "ما الحالة",
        "ما هي الحالة",
        "وين وصلنا",
        "أين وصلنا",
        "اين وصلنا",
        "ماذا ينتظر",
        "ما الذي ينتظر",
        "ما المنتظر",
        "هل انتهى",
        "هل انتهت",
    ];
    const NEED_WORK: [&str; 5] = ["ما حالة", "ما هي حالة", "ما التالي", "هل تم", "ماذا بعد"];
    const WORK: [&str; 22] = [
        "المشروع",
        "العمل",
        "المهمة",
        "المهام",
        "التشغيل",
        "البناء",
        "القصة",
        "القصص",
        "المراجعة",
        "القرار",
        "القرارات",
        "الخطة",
        "الميزة",
        "الإصدار",
        "النشر",
        "الدمج",
        "الفرع",
        "الوكيل",
        "الوكلاء",
        "الاختبارات",
        "الملحمة",
        "التذكرة",
    ];
    // Words that may follow a phrase without changing what is asked.
    const FILLERS: [&str; 19] = [
        "من",
        "فضلك",
        "رجاء",
        "لو",
        "سمحت",
        "الآن",
        "الان",
        "حاليا",
        "حتى",
        "لي",
        "لنا",
        "في",
        "على",
        "عن",
        "مع",
        "إلى",
        "الى",
        "يا",
        "هنا",
    ];
    // Imperatives and requests ("من فضلك" alone is only politeness).
    const REQUESTS: [&str; 41] = [
        "اكتب",
        "اشرح",
        "احذف",
        "امسح",
        "غير",
        "عدل",
        "حدث",
        "شغل",
        "ساعدني",
        "أنشئ",
        "انشئ",
        "أصلح",
        "اصلح",
        "أضف",
        "اضف",
        "نفذ",
        "افتح",
        "أغلق",
        "اغلق",
        "انقل",
        "أعد",
        "اعد",
        "استخدم",
        "اجعل",
        "ابن",
        "ابحث",
        "راجع",
        "اختبر",
        "أوقف",
        "اوقف",
        "ألغ",
        "الغ",
        "وضح",
        "أرني",
        "ارني",
        "أريد",
        "اريد",
        "أضيف",
        "اضيف",
        "يمكنك",
        "نحتاج",
    ];
    // Code, not work: "ما حالة المتغير في الدالة؟" is a programming question.
    const CODE: [&str; 16] = [
        "متغير",
        "متغيرات",
        "دالة",
        "دوال",
        "تسلسل",
        "ملف",
        "كود",
        "شيفرة",
        "زر",
        "مستخدم",
        "مصفوفة",
        "خادم",
        "صفحة",
        "كائن",
        "مكون",
        "قائمة",
    ];

    // Arabic diacritics (fatha … sukun, shadda), the tatweel and invisible direction or joiner
    // marks do not change the word.
    let plain: String = lower
        .chars()
        .filter(|c| {
            !('\u{064B}'..='\u{0652}').contains(c)
                && *c != '\u{0640}'
                && !matches!(c, '\u{061C}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}')
        })
        .collect();
    let words: Vec<&str> = plain
        .split(|c: char| {
            c.is_whitespace() || matches!(c, '؟' | '?' | '،' | ',' | '.' | '!' | '؛' | ';' | ':')
        })
        .filter(|w| !w.is_empty())
        .collect();
    if !words.iter().any(|w| w.chars().any(is_arabic_letter)) {
        return false;
    }
    // A Latin word is fine only as an id ("ما حالة D15؟"), never as English ("… fix it").
    if words
        .iter()
        .any(|w| w.chars().any(|c| c.is_ascii_alphabetic()) && !has_work_ref(w))
    {
        return false;
    }
    let in_set = |word: &str, set: &[&str]| -> bool {
        arabic_stems(word).iter().any(|stem| {
            set.iter()
                .any(|entry| arabic_stems(entry).contains(stem) && !stem.is_empty())
        })
    };
    if words
        .iter()
        .any(|w| REQUESTS.contains(w) || in_set(w, &CODE))
    {
        return false;
    }
    let is_work = |i: usize, tail: &[&str]| {
        let w = tail[i];
        in_set(w, &WORK)
            || has_work_ref(w)
            || (w.chars().all(|c| c.is_ascii_digit()) && i > 0 && in_set(tail[i - 1], &WORK))
            // "الطلب" alone is any request or order; after "دمج"/"سحب" it is the pull request.
            || (in_set(w, &["الطلب"]) && i > 0 && in_set(tail[i - 1], &["دمج", "سحب"]))
    };
    let tail_ok =
        |tail: &[&str]| (0..tail.len()).all(|i| FILLERS.contains(&tail[i]) || is_work(i, tail));
    let has_work = |tail: &[&str]| (0..tail.len()).any(|i| is_work(i, tail));
    let strip = |phrase: &str| -> Option<Vec<&str>> {
        let p: Vec<&str> = phrase.split(' ').collect();
        words.starts_with(&p).then(|| words[p.len()..].to_vec())
    };
    PHRASES
        .iter()
        .filter_map(|p| strip(p))
        .any(|tail| tail_ok(&tail))
        || NEED_WORK
            .iter()
            .filter_map(|p| strip(p))
            .any(|tail| tail_ok(&tail) && has_work(&tail))
}

fn is_arabic_letter(c: char) -> bool {
    ('\u{0621}'..='\u{064A}').contains(&c)
}

/// A word and its forms without proclitics: "وللمشروع" → "مشروع", "المشروع" → "مشروع",
/// "بناء" stays "بناء" (its own forms are kept too, so a word that starts with ب or ل is
/// still itself).
fn arabic_stems(word: &str) -> Vec<String> {
    let mut forms = vec![word.to_owned()];
    for conj in ["و", "ف"] {
        if let Some(rest) = word.strip_prefix(conj) {
            if rest.chars().count() >= 3 {
                forms.push(rest.to_owned());
            }
        }
    }
    let mut out = forms.clone();
    for form in &forms {
        for prefix in ["بال", "كال", "لل", "ال", "ب", "ل", "ك"] {
            if let Some(rest) = form.strip_prefix(prefix) {
                if rest.chars().count() >= 2 {
                    out.push(rest.to_owned());
                }
            }
        }
    }
    out
}

/// An id naming the work: a story or epic (`d15`, `d15-26`), an issue or PR number (`#855`),
/// or a tracker key (`issue-7`, `abc-123`). Not any letter with digits: `s3`, `x86`, `m1`,
/// `k8s`, `h100` and `i18n` are things, not work.
fn has_work_ref(lower: &str) -> bool {
    const NOT_KEYS: [&str; 8] = ["utf", "sha", "iso", "rfc", "ipv", "aes", "md", "ucs"];
    lower
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '#')
        .any(|tok| {
            let tok = tok.trim_matches('-');
            if let Some(n) = tok.strip_prefix('#') {
                return !n.is_empty() && n.chars().all(|c| c.is_ascii_digit());
            }
            let digits_parts = |s: &str| {
                !s.is_empty()
                    && s.split('-')
                        .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
            };
            if let Some(rest) = tok.strip_prefix('d') {
                if digits_parts(rest) {
                    return true;
                }
            }
            match tok.split_once('-') {
                Some((key, num)) => {
                    (2..=10).contains(&key.len())
                        && key.chars().all(|c| c.is_ascii_lowercase())
                        && !NOT_KEYS.contains(&key)
                        && digits_parts(num)
                }
                None => false,
            }
        })
}

fn contains_word(haystack: &str, needle: &str) -> bool {
    word_matches(haystack, needle).next().is_some()
}

/// Start indexes of every whole-word match of `needle` (no letter, digit or `_` on either side).
fn word_matches<'a>(haystack: &'a str, needle: &'a str) -> impl Iterator<Item = usize> + 'a {
    let mut start = 0;
    std::iter::from_fn(move || {
        if needle.is_empty() {
            return None;
        }
        while let Some(idx) = haystack.get(start..)?.find(needle) {
            let abs = start + idx;
            // Step past this match's first character (not byte), so non-ASCII text stays on a
            // character boundary.
            start = abs + haystack[abs..].chars().next().map_or(1, char::len_utf8);
            let is_word = |c: char| c.is_alphanumeric() || c == '_';
            let before_ok = !haystack[..abs].chars().next_back().is_some_and(is_word);
            let after = abs + needle.len();
            let after_ok = !haystack[after..].chars().next().is_some_and(is_word);
            if before_ok && after_ok {
                return Some(abs);
            }
        }
        None
    })
}

/// Step 1 (`classify`): determine subject tokens and which live sources bear on the question.
pub fn classify_question(question: &str) -> StatusClassification {
    let lower = question.to_lowercase().replace(['’', '‘'], "'");
    let stop: BTreeSet<&str> = [
        "is",
        "are",
        "was",
        "were",
        "has",
        "have",
        "did",
        "do",
        "does",
        "what",
        "whats",
        "who",
        "why",
        "where",
        "when",
        "which",
        "how",
        "hows",
        "the",
        "a",
        "an",
        "on",
        "me",
        "us",
        "we",
        "it",
        "of",
        "for",
        "to",
        "in",
        "at",
        "by",
        "and",
        "or",
        "with",
        "from",
        "about",
        "this",
        "that",
        "there",
        "yet",
        "now",
        "our",
        "my",
        "you",
        "your",
        "be",
        "been",
        "done",
        "status",
        "waiting",
        "decided",
        "decide",
        "stop",
        "stopped",
        "next",
        "still",
        "any",
        "anything",
        "everything",
        "open",
        "pending",
        "run",
        "running",
        "workflow",
        "plans",
        "plan",
        "project",
        "going",
        "coming",
        "along",
        "comes",
        "update",
        "stand",
        "blocked",
        "finished",
        "finish",
        "complete",
        "completed",
        "merged",
        "approved",
        "landed",
        "green",
        "red",
        "fail",
        "failed",
        "failing",
        "pass",
        "passed",
        "passing",
        "checks",
        "check",
        "decisions",
        "approvals",
        "ready",
        "updates",
        "happened",
        "doing",
        "agents",
        "agent",
        "tasks",
        "task",
        "build",
        "broken",
        // Arabic question and status words: "ما حالة المشروع؟" is a broad question.
        "ما",
        "ماذا",
        "هل",
        "هي",
        "هو",
        "حالة",
        "الحالة",
        "وضع",
        "الوضع",
        "المشروع",
        "العمل",
        "أين",
        "اين",
        "وين",
        "وصلنا",
        "الذي",
        "ينتظر",
        "المنتظر",
        "ينتظرني",
        "التالي",
        "بعد",
        "تم",
        "انتهى",
        "انتهت",
        "في",
        "على",
        "من",
        "إلى",
        "الى",
        "عن",
        "هذا",
        "هذه",
        "الآن",
        "الان",
        "حتى",
        "كل",
        "شيء",
        "لنا",
        "لي",
        "نحن",
        "المهام",
        "المهمة",
        "القرارات",
    ]
    .into_iter()
    .collect();

    // Subject tokens: words of three letters or more, or ids with a digit (`d15`, `#855`).
    // Two-letter words such as "ci" or "ui" would match nearly every record.
    let mut subject_tokens = Vec::new();
    for raw in lower.split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_' && c != '#') {
        let tok = raw.trim_matches(|c: char| c == '-' || c == '_' || c == '#');
        let keep =
            tok.chars().count() >= 3 || (tok.len() >= 2 && tok.chars().any(|c| c.is_ascii_digit()));
        if keep && !stop.contains(tok) && !subject_tokens.iter().any(|t| t == tok) {
            subject_tokens.push(tok.to_owned());
        }
    }

    // The part of the answer asked for:
    // - Waiting (and failed-only for "fail"/"red"/"broken") only for a broad question, one with
    //   no subject tokens: "is D15 still waiting?" shows D15 whatever its state, so a finished
    //   D15 is shown as done, not hidden.
    // - Done for "what's done…" and Next for "what's next…", with or without subject tokens:
    //   "what's next for D15?" shows only D15's next work.
    // - Otherwise every part.
    let broad = subject_tokens.is_empty();
    let asks_failure = broad
        && ["fail", "failed", "failing", "red", "broken", "فشل", "فشلت"]
            .iter()
            .any(|w| contains_word(&lower, w));
    let focus = if broad
        && ([
            "waiting",
            "blocked",
            "blockers",
            "pending",
            "attention",
            "pending decisions",
            "pending approvals",
            "open decisions",
            "ينتظر",
            "المنتظر",
        ]
        .iter()
        .any(|p| lower.contains(p))
            || asks_failure
            || ["stop", "stopped"].iter().any(|w| contains_word(&lower, w)))
    {
        Some(ClaimBucket::Waiting)
    } else if ["what's done", "whats done", "what is done"]
        .iter()
        .any(|p| lower.contains(p))
    {
        Some(ClaimBucket::Done)
    } else if [
        "what's next",
        "whats next",
        "what is next",
        "what comes next",
        "ما التالي",
        "ماذا بعد",
    ]
    .iter()
    .any(|p| lower.contains(p))
    {
        Some(ClaimBucket::Next)
    } else {
        None
    };

    // Always include the core live truth sources; prioritize specific ones mentioned.
    let mut sources = BTreeSet::new();
    sources.insert(LiveSourceKind::EventStore);
    sources.insert(LiveSourceKind::DecisionBoard);
    sources.insert(LiveSourceKind::WorkflowRuns);
    sources.insert(LiveSourceKind::Approvals);
    if [
        "pr", "prs", "pull", "ci", "merge", "merged", "checks", "build",
    ]
    .iter()
    .any(|w| contains_word(&lower, w))
        || lower.contains('#')
    {
        sources.insert(LiveSourceKind::PullRequests);
    }
    if [
        "thread", "threads", "chat", "message", "messages", "agent", "agents",
    ]
    .iter()
    .any(|w| contains_word(&lower, w))
    {
        sources.insert(LiveSourceKind::ThreadHistory);
    }
    if [
        "issue", "issues", "story", "stories", "epic", "ticket", "tickets",
    ]
    .iter()
    .any(|w| contains_word(&lower, w))
        || has_work_ref(&lower)
    {
        sources.insert(LiveSourceKind::TrackerIssues);
    }
    // Broad status questions check every source.
    if subject_tokens.is_empty()
        || lower.contains("waiting")
        || lower.contains("status")
        || lower.contains("where are we")
        || lower.contains("what's done")
        || lower.contains("what is done")
    {
        for kind in LiveSourceKind::ALL {
            sources.insert(kind);
        }
    }

    StatusClassification {
        question: question.trim().to_owned(),
        subject_tokens,
        sources_to_read: sources.into_iter().collect(),
        focus,
        failed_only: asks_failure,
    }
}

/// Step 3 (`reconcile`): pure deterministic reconciliation.
///
/// Precedence rules:
/// 1. Live source (`SourceTier::Live`) ALWAYS wins over static docs / PR bodies (`SourceTier::DocOrPrBody`).
/// 2. Within the same tier, the newest record wins (`recorded_at` as parsed time, descending,
///    then `seq` descending).
/// 3. Whenever a `DocOrPrBody` source disagrees with a winning `Live` source for the same
///    `entity_key`, it is emitted in `stale_items` for `fix-stale`.
pub fn reconcile_sources(
    sources: &[GatheredSource],
    sources_checked: Vec<String>,
) -> ReconciledStatus {
    let mut by_entity: BTreeMap<String, Vec<&GatheredSource>> = BTreeMap::new();
    for s in sources {
        by_entity.entry(s.entity_key.clone()).or_default().push(s);
    }

    let mut claims = Vec::new();
    let mut stale_items = Vec::new();

    for (entity_key, mut group) in by_entity {
        // Live beats docs; then the newest record wins. Time decides across sources (a run row
        // and its events); the sequence breaks ties within one source.
        group.sort_by(|a, b| {
            b.tier
                .cmp(&a.tier)
                .then_with(|| cmp_recorded_at(&b.recorded_at, &a.recorded_at))
                // At the same time the run row wins over its event (the row has the detail);
                // sequence numbers only order records of one source.
                .then_with(|| {
                    let row = |s: &GatheredSource| s.kind == LiveSourceKind::WorkflowRuns;
                    row(b).cmp(&row(a))
                })
                .then_with(|| {
                    if a.kind == b.kind {
                        b.seq.cmp(&a.seq)
                    } else {
                        std::cmp::Ordering::Equal
                    }
                })
                .then_with(|| a.source_id.cmp(&b.source_id))
        });

        let winner = group[0];
        // A run's newer event moves its state on, but an event carries no title and does not
        // say who a wait is on: those stay the run row's.
        let row = (winner.kind == LiveSourceKind::EventStore)
            .then(|| {
                group
                    .iter()
                    .find(|s| s.kind == LiveSourceKind::WorkflowRuns && s.tier == SourceTier::Live)
            })
            .flatten();
        let title = row.map_or(&winner.title, |r| &r.title);
        let winner_waiting_on = row.map_or(&winner.waiting_on, |r| &r.waiting_on);

        // Flag any doc / PR body that disagrees with a live winner.
        if winner.tier == SourceTier::Live {
            for candidate in &group[1..] {
                if candidate.tier == SourceTier::DocOrPrBody
                    && !states_agree(&winner.state, &candidate.state)
                {
                    stale_items.push(StaleSourceFinding {
                        entity_key: entity_key.clone(),
                        stale_source_id: candidate.source_id.clone(),
                        stale_link: candidate.link.clone(),
                        stale_claim: format!(
                            "{}: {} ({})",
                            candidate.title, candidate.summary, candidate.state
                        ),
                        live_source_id: winner.source_id.clone(),
                        live_link: winner.link.clone(),
                        live_state: winner.state.clone(),
                        suggested_action: format!(
                            "Update or flag {} (currently says '{}'; live source {} reports '{}')",
                            candidate.link, candidate.state, winner.link, winner.state
                        ),
                        stale_state: candidate.state.clone(),
                        target: candidate.target.clone(),
                    });
                }
            }
        }

        // Cancelled or superseded work is not status: it is left out, not filed as next.
        let Some(bucket) = state_to_bucket(&winner.state) else {
            continue;
        };
        let statement = if winner.summary.is_empty() {
            format!("{title} — {}", winner.state)
        } else {
            format!("{title} — {} ({})", winner.state, winner.summary)
        };
        claims.push(StatusClaim {
            bucket,
            entity_key,
            statement,
            waiting_on: if bucket == ClaimBucket::Waiting {
                winner_waiting_on
                    .clone()
                    .or_else(|| Some("not recorded".into()))
            } else {
                None
            },
            source_id: winner.source_id.clone(),
            source_link: winner.link.clone(),
            state: winner.state.clone(),
        });
    }

    ReconciledStatus {
        claims,
        stale_items,
        sources_checked,
        sources_unread: Vec::new(),
        notes: Vec::new(),
        focus: None,
        failed_only: false,
    }
}

/// Compares two record times as time, not text: run rows store `…:00.123Z` and events
/// `…:00Z`, which sort wrongly as strings. Unparseable times sort before parseable ones,
/// and compare as text among themselves.
fn cmp_recorded_at(a: &str, b: &str) -> std::cmp::Ordering {
    let parse = |s: &str| {
        time::OffsetDateTime::parse(s.trim(), &time::format_description::well_known::Rfc3339).ok()
    };
    match (parse(a), parse(b)) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(_), None) => std::cmp::Ordering::Greater,
        (None, Some(_)) => std::cmp::Ordering::Less,
        (None, None) => a.cmp(b),
    }
}

fn states_agree(live: &str, stale: &str) -> bool {
    let norm = |s: &str| s.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    let a = norm(live);
    let b = norm(stale);
    if a == b {
        return true;
    }
    // Canonical equivalence classes.
    let done_like = |x: &str| {
        matches!(
            x,
            "done" | "completed" | "decided" | "approved" | "resolved" | "merged"
        )
    };
    let wait_like = |x: &str| {
        matches!(
            x,
            "pending"
                | "waiting"
                | "awaiting_approval"
                | "awaiting_owner_approval"
                | "escalated"
                | "open"
        )
    };
    (done_like(&a) && done_like(&b)) || (wait_like(&a) && wait_like(&b))
}

/// The answer bucket for a recorded state; `None` for work that no longer counts (cancelled,
/// superseded, expired). An unknown state is shown under Other, never guessed into Next.
fn state_to_bucket(state: &str) -> Option<ClaimBucket> {
    Some(match state.trim().to_ascii_lowercase().as_str() {
        "done" | "completed" | "decided" | "approved" | "resolved" | "merged"
        | "dry_run_completed" => ClaimBucket::Done,
        "waiting"
        | "pending"
        | "escalated"
        | "blocked"
        | "failed"
        | "rejected"
        | "needs_you"
        | "awaiting_approval"
        | "awaiting_owner_approval" => ClaimBucket::Waiting,
        "running" | "working" | "in_progress" | "queued" | "started" | "todo" | "planned"
        | "open" => ClaimBucket::Next,
        "cancelled" | "canceled" | "superseded" | "expired" | "dismissed" => return None,
        _ => ClaimBucket::Other,
    })
}

/// Deterministic computed done check (NOT model-judged):
/// verifies EVERY state claim in `claims` references a `source_id` actually read in `gather`
/// during `current_run_id`. Any unsourced or cross-run claim fails the check.
pub fn verify_claims_backed_by_gather(
    current_run_id: &str,
    claims: &[StatusClaim],
    gathered: &[GatheredSource],
) -> ComputedClaimCheck {
    let valid_ids: BTreeSet<&str> = gathered
        .iter()
        .filter(|g| g.read_in_run_id == current_run_id && !g.source_id.trim().is_empty())
        .map(|g| g.source_id.as_str())
        .collect();

    let mut unsourced = Vec::new();
    for c in claims {
        if c.source_id.trim().is_empty()
            || c.source_link.trim().is_empty()
            || !valid_ids.contains(c.source_id.as_str())
        {
            unsourced.push(format!("{}:{}", c.entity_key, c.source_id));
        }
    }

    ComputedClaimCheck {
        ok: unsourced.is_empty(),
        unsourced_claim_ids: unsourced,
    }
}

/// The ceiling of `max_claims_per_section`.
const MAX_CLAIMS_PER_SECTION: usize = 12;
/// The ceiling of `max_claim_chars`, and the length of a source link whatever the flow says: a
/// cut link opens nothing.
const MAX_CLAIM_CHARS: usize = 300;

fn clean(text: &str, max_chars: usize) -> String {
    tamma_core::redact::strip_control_and_bidi(&tamma_core::redact::sanitize(
        &text.replace('\n', " "),
        max_chars,
    ))
}

/// Render the main-chat status answer with explicit Done / Waiting / What's next / Stale sections
/// and full source links on every single claim. Never guesses when unknown.
pub fn render_answer(
    reconciled: &ReconciledStatus,
    question: &str,
    limits: &AnswerParams,
) -> String {
    let clean = |text: &str| clean(text, limits.max_claim_chars);
    let link = |text: &str| self::clean(text, MAX_CLAIM_CHARS);
    let listed = limits.max_claims_per_section;
    let wanted = |b: ClaimBucket| reconciled.focus.is_none_or(|f| f == b);
    let pick = |b: ClaimBucket| -> Vec<&StatusClaim> {
        if !wanted(b) {
            return Vec::new();
        }
        reconciled
            .claims
            .iter()
            .filter(|c| c.bucket == b)
            .filter(|c| {
                !reconciled.failed_only
                    || matches!(
                        c.state.trim().to_ascii_lowercase().as_str(),
                        "failed" | "rejected"
                    )
            })
            .collect()
    };
    let done = pick(ClaimBucket::Done);
    let waiting = pick(ClaimBucket::Waiting);
    let next = pick(ClaimBucket::Next);
    let other = pick(ClaimBucket::Other);

    let mut footer = String::new();
    if !reconciled.sources_unread.is_empty() {
        footer.push_str(&format!(
            "\nCould not read: {}.",
            reconciled.sources_unread.join(", ")
        ));
    }
    for note in &reconciled.notes {
        footer.push_str(&format!("\n{note}"));
    }

    if done.is_empty() && waiting.is_empty() && next.is_empty() && other.is_empty() {
        // Nothing read means nothing known: never say "nothing is waiting" from no records.
        if reconciled.sources_checked.is_empty() {
            return format!(
                "Could not read this project's records, so there is no status for \"{}\" yet.{footer}",
                clean(question)
            );
        }
        let checked = reconciled.sources_checked.join(", ");
        let what = match reconciled.focus {
            Some(ClaimBucket::Waiting) if reconciled.failed_only => "Nothing has failed",
            Some(ClaimBucket::Waiting) => "Nothing is waiting",
            Some(ClaimBucket::Done) => "Nothing finished",
            Some(ClaimBucket::Next) => "Nothing queued",
            _ => "No matching events, decisions, runs, or tasks",
        };
        return format!(
            "Not found in {checked} for \"{}\". {what} in this project's records.{footer}",
            clean(question)
        );
    }

    let mut out = String::new();
    out.push_str("**Live status**\n");
    let mut section = |title: &str, claims: &[&StatusClaim], waiting: bool| {
        if claims.is_empty() {
            return;
        }
        out.push_str(&format!("\n**{title}**\n"));
        for c in claims.iter().take(listed) {
            if waiting {
                let who = c.waiting_on.as_deref().unwrap_or("not recorded");
                out.push_str(&format!(
                    "- {} [waiting on: {}] (source: {})\n",
                    clean(&c.statement),
                    clean(who),
                    link(&c.source_link)
                ));
            } else {
                out.push_str(&format!(
                    "- {} (source: {})\n",
                    clean(&c.statement),
                    link(&c.source_link)
                ));
            }
        }
        if claims.len() > listed {
            out.push_str(&format!("- …and {} more\n", claims.len() - listed));
        }
    };
    section("Done", &done, false);
    section("Waiting", &waiting, true);
    section("Next", &next, false);
    section("Other activity", &other, false);
    if !reconciled.stale_items.is_empty() {
        out.push_str("\n**Stale docs / PR bodies flagged**\n");
        // Every item `status.fix_stale` edits or asks about is named, whatever the limit; the
        // ones it only flags fill the room left, and the rest are counted. Items stay in the
        // order they were gathered.
        let edits = |s: &StaleSourceFinding| {
            matches!(
                crate::status_fix_stale::plan_fix(s),
                crate::status_fix_stale::StaleFix::Edit { .. }
            )
        };
        let mut room =
            listed.saturating_sub(reconciled.stale_items.iter().filter(|s| edits(s)).count());
        let mut unlisted = 0usize;
        for s in &reconciled.stale_items {
            if !edits(s) {
                if room == 0 {
                    unlisted += 1;
                    continue;
                }
                room -= 1;
            }
            out.push_str(&format!(
                "- {} — live source {} shows `{}` (stale: {})\n",
                link(&s.stale_link),
                link(&s.live_link),
                clean(&s.live_state),
                clean(&s.stale_claim)
            ));
        }
        if unlisted > 0 {
            out.push_str(&format!("- …and {unlisted} more only flagged\n"));
        }
    }
    out.push_str(&footer);
    out.trim_end().to_owned()
}

/// Whether a record bears on the question: any subject token appears in it as a whole word
/// (so "pr" never matches "project"). No tokens means a broad question: every record bears.
fn matches_subject(tokens: &[String], text: &str) -> bool {
    if tokens.is_empty() {
        return true;
    }
    let lower = text.to_lowercase();
    tokens.iter().any(|t| contains_word(&lower, t))
}

/// Label for the local `issue_links` records (tracker and PR links Tamma keeps on this computer).
const LOCAL_LINKS_LABEL: &str = "linked issues & PRs (local records)";
/// Rows read per source, newest first. SQL filters by project (and reads pending cards first);
/// the subject-token match runs afterwards, in Rust, on the rows the limit let through. So a
/// question about one subject can miss an older matching row past the limit: when a read hits
/// its limit the answer says so ("Searched the newest N … only.").
const TASK_ROWS: usize = 200;
const RUN_ROWS: usize = 200;
const EVENT_ROWS: usize = 300;
const NOTE_ROWS: usize = 50;
const LINK_ROWS: usize = 100;

struct GatherCtx<'a> {
    run_id: &'a str,
    project_id: &'a str,
    tokens: &'a [String],
    rows: GatherParams,
}

/// What one source read gave: its records, and a note when the read hit its row limit.
#[derive(Default)]
struct SourceRead {
    sources: Vec<GatheredSource>,
    truncated: Option<String>,
    /// Runs left out on purpose (replaced by a newer run of the same issue and flow).
    superseded: Vec<String>,
    /// Plain notes for the reader ("run wf-old was replaced by wf-new").
    notes: Vec<String>,
}

/// Everything `status.gather` read ([`Workflows::gather_live`]).
#[derive(Serialize)]
struct LiveRead {
    gathered: Vec<GatheredSource>,
    checked: Vec<String>,
    unread: Vec<String>,
    notes: Vec<String>,
}

fn truncation_note(rows: usize, limit: usize, what: &str) -> Option<String> {
    (rows >= limit).then(|| format!("Searched the newest {limit} {what} only."))
}

/// Decisions, approvals and other cards (`tasks`): every pending card first, then the newest.
fn gather_tasks(c: &rusqlite::Connection, ctx: &GatherCtx<'_>) -> Result<SourceRead> {
    let mut stmt = c.prepare(
        "SELECT task_id, kind, workflow_id, issue_id, title, summary, state, resolved_by, revision, updated_at
         FROM tasks WHERE project_id = ?1
         ORDER BY CASE WHEN LOWER(TRIM(state)) = 'pending' THEN 0 ELSE 1 END, updated_at DESC LIMIT ?2",
    )?;
    let rows = stmt
        .query_map(params![ctx.project_id, ctx.rows.task_rows as i64], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, i64>(8)?,
                r.get::<_, String>(9)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let truncated = truncation_note(rows.len(), ctx.rows.task_rows, "cards and decisions");
    let mut out = Vec::new();
    for (
        task_id,
        kind,
        task_wf_id,
        issue_id,
        title,
        summary,
        state,
        resolved_by,
        rev,
        updated_at,
    ) in rows
    {
        let combined = format!("{task_id} {issue_id} {title} {summary}");
        if !matches_subject(ctx.tokens, &combined) {
            continue;
        }
        let lower_state = state.trim().to_ascii_lowercase();
        let norm_state = match lower_state.as_str() {
            "resolved" => "decided",
            other => other,
        };
        out.push(GatheredSource {
            source_id: format!("task:{task_id}"),
            read_in_run_id: ctx.run_id.to_owned(),
            // One claim per card: two cards on one issue (a pending one and a newer resolved
            // one, or two pending ones) are two things to show, never one.
            entity_key: format!("task:{task_id}"),
            kind: if kind == "approval" {
                LiveSourceKind::Approvals
            } else {
                LiveSourceKind::DecisionBoard
            },
            tier: SourceTier::Live,
            seq: rev,
            recorded_at: updated_at,
            state: norm_state.to_owned(),
            title,
            summary: if let Some(who) = resolved_by {
                format!("resolved by {who}")
            } else {
                summary
            },
            // A pending card waits on a person's answer in this project, and the person asking
            // is that person (Tamma is a single-owner desktop app), so "You" is the record's
            // own truth, not a guess.
            waiting_on: (norm_state == "pending").then(|| "You".into()),
            link: desktop_link(Some(&task_wf_id), None),
            target: None,
        });
    }
    Ok(SourceRead {
        sources: out,
        truncated,
        ..SourceRead::default()
    })
}

/// Runs replaced by a newer run of the same issue and flow (a retry), over every run of the
/// project, not just the newest [`RUN_ROWS`]: so an old run past the row limit cannot come back
/// through its events either. A cancelled run replaces nothing: cancelling a retry leaves the
/// earlier run's failure standing. Returns the replaced run ids, and notes naming the replaced
/// runs that bear on the question.
fn replaced_runs(
    c: &rusqlite::Connection,
    ctx: &GatherCtx<'_>,
) -> Result<(Vec<String>, Vec<String>)> {
    const MAX_NOTES: usize = 5;
    let mut stmt = c.prepare(&format!(
        "SELECT workflow_id, definition_id, issue_id, status FROM workflows
         WHERE project_id = ?1 AND workflow_id != ?2 AND NOT {}
           AND issue_id != ''
         ORDER BY updated_at DESC, workflow_id DESC",
        status_run_sql("workflows")
    ))?;
    let rows = stmt
        .query_map(params![ctx.project_id, ctx.run_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut newest: BTreeMap<(String, String), String> = BTreeMap::new();
    let mut replaced = Vec::new();
    let mut notes = Vec::new();
    let mut unnoted = 0usize;
    for (wf_id, def_id, issue_id, status) in rows {
        let key = (issue_id.clone(), def_id.clone());
        if let Some(by) = newest.get(&key) {
            if matches_subject(ctx.tokens, &format!("{wf_id} {by} {def_id} {issue_id}")) {
                if notes.len() < MAX_NOTES {
                    notes.push(format!(
                        "Not shown: run {} ({}, {}) was replaced by {}.",
                        clean(&wf_id, MAX_CLAIM_CHARS),
                        clean(&issue_id, MAX_CLAIM_CHARS),
                        clean(&def_id, MAX_CLAIM_CHARS),
                        clean(by, MAX_CLAIM_CHARS)
                    ));
                } else {
                    unnoted += 1;
                }
            }
            replaced.push(wf_id);
        } else if !matches!(
            status.to_ascii_lowercase().as_str(),
            "cancelled" | "canceled"
        ) {
            newest.insert(key, wf_id);
        }
    }
    if unnoted > 0 {
        notes.push(format!("…and {unnoted} more replaced runs not shown."));
    }
    Ok((replaced, notes))
}

/// Workflow runs: the newest run per issue and flow only (a retried issue's old failed run is
/// history, and said so in a note), never a status run.
fn gather_runs(c: &rusqlite::Connection, ctx: &GatherCtx<'_>) -> Result<SourceRead> {
    let pending_cards: BTreeSet<String> = {
        let mut q = c.prepare(
            "SELECT DISTINCT workflow_id FROM tasks WHERE project_id = ?1 AND LOWER(TRIM(state)) = 'pending'",
        )?;
        let ids = q
            .query_map([ctx.project_id], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<_, _>>()?;
        ids
    };
    let mut stmt = c.prepare(&format!(
        "SELECT workflow_id, definition_id, issue_id, status, stage_index, escalation, updated_at
         FROM workflows WHERE project_id = ?1 AND workflow_id != ?2
           AND NOT {}
         ORDER BY updated_at DESC, workflow_id DESC LIMIT ?3",
        status_run_sql("workflows")
    ))?;
    let rows = stmt
        .query_map(
            params![ctx.project_id, ctx.run_id, ctx.rows.run_rows as i64],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, String>(6)?,
                ))
            },
        )?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let truncated = truncation_note(rows.len(), ctx.rows.run_rows, "runs");
    let (superseded, notes) = replaced_runs(c, ctx)?;
    let replaced: BTreeSet<&str> = superseded.iter().map(String::as_str).collect();
    let mut out = Vec::new();
    for (wf_id, def_id, issue_id, status, stage_idx, escalation, updated_at) in rows {
        if replaced.contains(wf_id.as_str()) {
            continue;
        }
        let combined = format!("{wf_id} {def_id} {issue_id}");
        if !matches_subject(ctx.tokens, &combined) {
            continue;
        }
        let escalation: Option<Value> = escalation
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
        let summary = escalation
            .as_ref()
            .and_then(|v| {
                v["message"]
                    .as_str()
                    .or(v["reason"].as_str())
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| format!("{def_id} at stage #{stage_idx}"));
        // Who the run waits on, from its own records: a card or an escalation waits on a
        // person; a waiting run with neither waits on its own work (limits, a sub-task).
        let waiting_on = match status.as_str() {
            "escalated" => Some("You".to_owned()),
            "waiting" if pending_cards.contains(&wf_id) || escalation.is_some() => {
                Some("You".to_owned())
            }
            "waiting" => Some("the run itself (account limits or a sub-task)".to_owned()),
            "failed" => Some("You (it failed: retry or stop it)".to_owned()),
            _ => None,
        };
        out.push(GatheredSource {
            source_id: format!("run:{wf_id}"),
            read_in_run_id: ctx.run_id.to_owned(),
            entity_key: format!("run:{wf_id}"),
            kind: LiveSourceKind::WorkflowRuns,
            tier: SourceTier::Live,
            seq: stage_idx,
            recorded_at: updated_at,
            state: status,
            title: if issue_id.is_empty() {
                format!("{def_id} ({wf_id})")
            } else {
                format!("{issue_id} ({def_id})")
            },
            summary,
            waiting_on,
            link: desktop_link(Some(&wf_id), None),
            target: None,
        });
    }
    Ok(SourceRead {
        sources: out,
        truncated,
        superseded,
        notes,
    })
}

/// The event store: this project's events, minus chat traffic and status runs (their
/// own events would otherwise fill the window). A run's events share its `run:` key, so the run
/// row and its newest event reconcile into one claim.
fn gather_events(c: &rusqlite::Connection, ctx: &GatherCtx<'_>) -> Result<SourceRead> {
    let mut stmt = c.prepare(&format!(
        "SELECT o.id, o.event_type, o.payload, o.created_at FROM outbox o
         WHERE (json_extract(o.payload, '$.projectId') = ?1
                OR json_extract(o.payload, '$.project_id') = ?1)
           AND o.event_type NOT LIKE 'ORC.MESSAGE.%'
           AND o.event_type NOT LIKE 'STATUS.%'
           AND o.event_type != '{}'
           AND COALESCE(json_extract(o.payload, '$.workflowId'),
                        json_extract(o.payload, '$.workflow_id'), '') NOT IN
               (SELECT workflow_id FROM workflows WHERE project_id = ?1 AND {})
         ORDER BY o.id DESC LIMIT ?2",
        crate::orc::subthreads::PROMPT_SIZED,
        status_run_sql("workflows")
    ))?;
    let rows = stmt
        .query_map(params![ctx.project_id, ctx.rows.event_rows as i64], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let truncated = truncation_note(rows.len(), ctx.rows.event_rows, "events");
    let mut out = Vec::new();
    for (id, event_type, payload_str, created_at) in rows {
        let payload: Value = serde_json::from_str(&payload_str).unwrap_or(Value::Null);
        let workflow_id = payload["workflowId"]
            .as_str()
            .or_else(|| payload["workflow_id"].as_str());
        let entity_key = if let Some(d) = payload["decisionId"].as_str() {
            format!("event-entity:{d}")
        } else if let Some(w) = workflow_id {
            format!("run:{w}")
        } else if let Some(i) = payload["issueId"].as_str() {
            format!("event-entity:{i}")
        } else if let Some(p) = payload["prNumber"].as_str() {
            format!("event-entity:{p}")
        } else {
            continue;
        };
        if workflow_id == Some(ctx.run_id) {
            continue;
        }
        let combined = format!("{event_type} {entity_key} {payload_str}");
        if !matches_subject(ctx.tokens, &combined) {
            continue;
        }
        let state = payload["status"]
            .as_str()
            .or_else(|| payload["state"].as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| event_state(&event_type).to_owned());
        let title = payload["title"]
            .as_str()
            .or(workflow_id)
            .unwrap_or_else(|| entity_key.split_once(':').map_or("", |(_, id)| id))
            .to_owned();
        let summary = payload["summary"]
            .as_str()
            .or_else(|| payload["reason"].as_str())
            .unwrap_or(&event_type)
            .to_owned();
        out.push(GatheredSource {
            source_id: format!("event:{id}"),
            read_in_run_id: ctx.run_id.to_owned(),
            entity_key,
            kind: LiveSourceKind::EventStore,
            tier: SourceTier::Live,
            seq: id,
            recorded_at: created_at,
            // An event does not say who a wait is on.
            waiting_on: None,
            state,
            title,
            summary,
            link: desktop_link(workflow_id, Some(id)),
            target: None,
        });
    }
    Ok(SourceRead {
        sources: out,
        truncated,
        ..SourceRead::default()
    })
}

/// The state an event's type implies when its payload carries none; unknown types are shown
/// as recorded under Other, never guessed as running.
fn event_state(event_type: &str) -> &str {
    let last = event_type.rsplit('.').next().unwrap_or(event_type);
    match last {
        "COMPLETED" | "DECIDED" | "RESOLVED" | "MERGED" | "APPROVED" => "completed",
        "WAITING" | "ESCALATED" | "APPROVAL_REQUIRED" => "waiting",
        "FAILED" | "REJECTED" => "failed",
        "CANCELLED" => "cancelled",
        "STARTED" | "RESUMED" | "RETRIED" => "running",
        _ => "recorded",
    }
}

/// Thread and sub-thread notes (`orc_messages` outside the main chat): information, not a
/// state, so they are listed under Other unless the note names its state.
fn gather_thread_notes(c: &rusqlite::Connection, ctx: &GatherCtx<'_>) -> Result<SourceRead> {
    let mut stmt = c.prepare(
        "SELECT seq, message_id, channel, kind, body, created_at FROM orc_messages
         WHERE project_id = ?1 AND channel != 'chat'
         ORDER BY seq DESC LIMIT ?2",
    )?;
    let rows = stmt
        .query_map(params![ctx.project_id, ctx.rows.note_rows as i64], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let truncated = truncation_note(rows.len(), ctx.rows.note_rows, "thread notes");
    let mut out = Vec::new();
    for (seq, msg_id, channel, kind, body_str, created_at) in rows {
        if !matches_subject(ctx.tokens, &body_str) {
            continue;
        }
        let body: Value = serde_json::from_str(&body_str).unwrap_or(Value::Null);
        let text = body["text"]
            .as_str()
            .or_else(|| body["summary"].as_str())
            .unwrap_or(&kind)
            .to_owned();
        let workflow_id = body["workflow_id"]
            .as_str()
            .or_else(|| body["workflowId"].as_str());
        out.push(GatheredSource {
            source_id: format!("thread:{msg_id}"),
            read_in_run_id: ctx.run_id.to_owned(),
            entity_key: format!("thread:{channel}:{msg_id}"),
            kind: LiveSourceKind::ThreadHistory,
            tier: SourceTier::Live,
            seq,
            recorded_at: created_at,
            state: body["status"].as_str().unwrap_or("noted").to_owned(),
            title: format!("{channel} message"),
            summary: text,
            waiting_on: None,
            link: desktop_link(workflow_id, None),
            target: None,
        });
    }
    Ok(SourceRead {
        sources: out,
        truncated,
        ..SourceRead::default()
    })
}

/// Tracker and PR links Tamma keeps locally (`issue_links`). Links are full: the PR's URL when
/// it is one, else the Desktop inbox.
fn gather_issue_links(c: &rusqlite::Connection, ctx: &GatherCtx<'_>) -> Result<SourceRead> {
    let mut stmt = c.prepare(
        "SELECT thread_id, issue_ref, blocked_by_project_id, blocked_by_issue_ref, pr, state, updated_at
         FROM issue_links WHERE project_id = ?1 ORDER BY updated_at DESC LIMIT ?2",
    )?;
    let rows = stmt
        .query_map(params![ctx.project_id, ctx.rows.link_rows as i64], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let truncated = truncation_note(rows.len(), ctx.rows.link_rows, "linked issues");
    let mut out = Vec::new();
    for (thread_id, issue_ref, _blocked_by_proj, blocked_by_ref, pr, state, updated_at) in rows {
        let label = issue_ref.clone().unwrap_or_else(|| thread_id.clone());
        let combined = format!(
            "{thread_id} {label} {} {} {state}",
            blocked_by_ref.as_deref().unwrap_or(""),
            pr.as_deref().unwrap_or("")
        );
        if !matches_subject(ctx.tokens, &combined) {
            continue;
        }
        let pr_url = pr
            .as_deref()
            .filter(|p| p.starts_with("https://") || p.starts_with("http://"));
        let link = pr_url.map_or_else(
            || desktop_link(None, None),
            |url| clean(url, MAX_CLAIM_CHARS),
        );
        let norm_state = match state.trim().to_ascii_lowercase().as_str() {
            "done" => "done",
            "needs_you" => "waiting",
            // Kept as failed, so "why did … fail?" finds it.
            "failed" => "failed",
            "cancelled" => "cancelled",
            _ => "running",
        };
        // Another project's id stays out of the answer: only the blocking issue's own ref.
        let summary = match (&blocked_by_ref, pr.as_deref().filter(|_| pr_url.is_none())) {
            (Some(r), _) => format!("blocked by {r} ({state})"),
            (None, Some(p)) => format!("PR {p} ({state})"),
            (None, None) => format!("linked work ({state})"),
        };
        out.push(GatheredSource {
            source_id: format!("issue-link:{thread_id}"),
            read_in_run_id: ctx.run_id.to_owned(),
            entity_key: format!("issue:{label}"),
            kind: if pr.is_some() {
                LiveSourceKind::PullRequests
            } else {
                LiveSourceKind::TrackerIssues
            },
            tier: SourceTier::Live,
            seq: 0,
            recorded_at: updated_at,
            state: norm_state.to_owned(),
            title: label,
            summary,
            // `needs_you` and `failed` links wait on the project's owner (the person asking):
            // the link's own state names them, so "You" is recorded, not guessed.
            waiting_on: matches!(norm_state, "waiting" | "failed").then(|| "You".into()),
            link,
            target: None,
        });
    }
    Ok(SourceRead {
        sources: out,
        truncated,
        ..SourceRead::default()
    })
}

impl Workflows {
    /// Dispatch any `status-answer` `LocalOp` step.
    pub(crate) fn run_status_answer(
        &self,
        wf: &WorkflowRow,
        stage_id: &str,
        op: LocalOp,
    ) -> Result<Step> {
        // The built-in flow pins no version and gives its steps no parameters: the ceilings.
        let stamp = crate::shared_flows::FlowStamp {
            flow_id: wf.definition_id.clone(),
            flow_version: None,
            workflow_id: wf.workflow_id.clone(),
            trigger: None,
        };
        match op {
            LocalOp::StatusClassify => self.status_classify(wf, stage_id),
            LocalOp::StatusGather => self.status_gather(wf, GatherParams::CEILINGS),
            LocalOp::StatusReconcile => self.status_reconcile(wf),
            LocalOp::StatusAnswer => self.status_answer_step(wf, &stamp, AnswerParams::CEILINGS),
            LocalOp::StatusFixStale => self.status_fix_stale(wf, stage_id, &stamp),
            _ => unreachable!("non-status LocalOp dispatched to run_status_answer"),
        }
    }

    pub(crate) fn status_classify(&self, wf: &WorkflowRow, stage_id: &str) -> Result<Step> {
        let question = input_param(wf, "question")
            .as_str()
            .or_else(|| input_param(wf, "brief").as_str())
            .or_else(|| input_param(wf, "title").as_str())
            .unwrap_or("What is the current status?");
        let classification = classify_question(question);
        Ok(Step::Done {
            capture: Some(json!({"owner_role": "orchestrator", "stage": stage_id})),
            document_id: None,
            output: Some(serde_json::to_value(classification)?),
        })
    }

    pub(crate) fn status_gather(&self, wf: &WorkflowRow, rows: GatherParams) -> Result<Step> {
        let classification: StatusClassification = output_of(wf, "status.classify")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_else(|| {
                classify_question(input_param(wf, "question").as_str().unwrap_or(""))
            });
        let loop_count = wf
            .outputs
            .get("status_gather_loops")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32
            + 1;
        let run_id = wf.workflow_id.clone();
        #[allow(unused_mut)]
        let mut injected: Vec<GatheredSource> = Vec::new();
        // Tests may inject snapshots of sources this build cannot read itself (a PR body, a
        // board snapshot). Never in a real build: a caller could pass its own claims as "live".
        #[cfg(test)]
        if let Some(ext) = input_param(wf, "external_sources").as_array() {
            for (idx, item) in ext.iter().enumerate() {
                if let Ok(mut src) = serde_json::from_value::<GatheredSource>(item.clone()) {
                    if src.read_in_run_id.is_empty() {
                        src.read_in_run_id = run_id.clone();
                    }
                    if src.source_id.is_empty() {
                        src.source_id = format!("ext-{idx}");
                    }
                    injected.push(src);
                }
            }
        }
        let LiveRead {
            gathered,
            checked,
            unread,
            notes,
        } = self.gather_live(&run_id, &wf.project_id, &classification, rows, injected);

        Ok(Step::Done {
            capture: Some(json!({
                "owner_role": "researcher",
                "read_only": true,
                "access_level": 0,
                "loop": loop_count,
                "sources_count": gathered.len(),
            })),
            document_id: None,
            output: Some(json!({
                "run_id": run_id,
                "loop": loop_count,
                "sources": gathered,
                "sources_checked": checked,
                "sources_unread": unread,
                "notes": notes,
                "focus": classification.focus,
                "failed_only": classification.failed_only,
            })),
        })
    }

    /// What `status.gather` reads for `classification`, as run `run_id` of project
    /// `project_id`: every live source the question needs, each on its own (one that fails is
    /// unread, and the rest still count). Writes nothing, so it can also run with no stored
    /// run ([`Workflows::workflow_status_answer`] uses it to tell an unchanged project).
    fn gather_live(
        &self,
        run_id: &str,
        project_id: &str,
        classification: &StatusClassification,
        rows: GatherParams,
        injected: Vec<GatheredSource>,
    ) -> LiveRead {
        let ctx = GatherCtx {
            run_id,
            project_id,
            tokens: &classification.subject_tokens,
            rows,
        };

        let mut gathered = injected;
        // Labels of the sources actually read, and of those that could not be.
        let mut checked: Vec<String> = Vec::new();
        let mut unread: Vec<String> = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        let mut superseded: BTreeSet<String> = BTreeSet::new();

        let wants = |k: LiveSourceKind| classification.sources_to_read.contains(&k);
        // Each source is read on its own: one that fails is reported as unread, and the answer
        // still comes from the rest. Gather never fails the run (a failed step would open a
        // "needs your help" task, which this flow must never do).
        let mut read_source =
            |labels: &[&str], f: &dyn Fn(&rusqlite::Connection) -> Result<SourceRead>| match self
                .read(|c| f(c))
            {
                Ok(read) => {
                    checked.extend(labels.iter().map(|l| (*l).to_owned()));
                    if let Some(note) = read.truncated {
                        notes.push(note);
                    }
                    superseded.extend(read.superseded);
                    notes.extend(read.notes);
                    gathered.extend(read.sources);
                }
                Err(e) => {
                    tracing::warn!(error = %e, sources = ?labels, "status-answer: a source could not be read");
                    unread.extend(labels.iter().map(|l| (*l).to_owned()));
                }
            };

        if wants(LiveSourceKind::DecisionBoard) || wants(LiveSourceKind::Approvals) {
            read_source(
                &[
                    LiveSourceKind::DecisionBoard.label(),
                    LiveSourceKind::Approvals.label(),
                ],
                &|c| gather_tasks(c, &ctx),
            );
        }
        if wants(LiveSourceKind::WorkflowRuns) {
            read_source(&[LiveSourceKind::WorkflowRuns.label()], &|c| {
                gather_runs(c, &ctx)
            });
        }
        if wants(LiveSourceKind::EventStore) {
            read_source(&[LiveSourceKind::EventStore.label()], &|c| {
                gather_events(c, &ctx)
            });
        }
        if wants(LiveSourceKind::ThreadHistory) {
            read_source(&[LiveSourceKind::ThreadHistory.label()], &|c| {
                gather_thread_notes(c, &ctx)
            });
        }
        if wants(LiveSourceKind::TrackerIssues) || wants(LiveSourceKind::PullRequests) {
            read_source(&[LOCAL_LINKS_LABEL], &|c| gather_issue_links(c, &ctx));
            // Say plainly what was not read: this build has no live PR, CI or tracker reader.
            notes.push(
                "PRs, CI checks and tracker issues were read from this computer's linked records only, not fetched live."
                    .to_owned(),
            );
        }
        // Events update a run that has a row, or one with no row at all; never one the run read
        // left out because a newer run of its issue and flow replaced it.
        gathered.retain(|g| {
            g.kind != LiveSourceKind::EventStore
                || g.entity_key
                    .strip_prefix("run:")
                    .is_none_or(|id| !superseded.contains(id))
        });
        checked.sort();
        checked.dedup();
        unread.sort();
        unread.dedup();

        LiveRead {
            gathered,
            checked,
            unread,
            notes,
        }
    }

    pub(crate) fn status_reconcile(&self, wf: &WorkflowRow) -> Result<Step> {
        let gather_out = output_of(wf, "status.gather")
            .cloned()
            .unwrap_or(Value::Null);
        let sources: Vec<GatheredSource> = gather_out
            .get("sources")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let sources_checked: Vec<String> = gather_out
            .get("sources_checked")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();

        let mut reconciled = reconcile_sources(&sources, sources_checked);
        let list = |key: &str| -> Vec<String> {
            gather_out
                .get(key)
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default()
        };
        reconciled.sources_unread = list("sources_unread");
        reconciled.notes = list("notes");
        reconciled.focus = gather_out
            .get("focus")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .flatten();
        reconciled.failed_only = gather_out
            .get("failed_only")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        // Test-only hooks: inject an unverified draft claim on loop 1 (or on every loop) so
        // tests can verify that the deterministic claim-source check catches it and loops back
        // to gather, as many times as the flow allows.
        let loop_num = gather_out.get("loop").and_then(Value::as_u64).unwrap_or(1);
        #[cfg(test)]
        for (key, this_pass) in [
            ("inject_unsourced_claim_on_first_pass", loop_num == 1),
            ("inject_unsourced_claim_every_pass", true),
        ] {
            if let Ok(extra) = serde_json::from_value::<StatusClaim>(input_param(wf, key).clone()) {
                if this_pass {
                    reconciled.claims.push(extra);
                }
            }
        }
        #[cfg(not(test))]
        let _ = loop_num;

        Ok(Step::Done {
            capture: Some(json!({
                "owner_role": "researcher",
                "claims": reconciled.claims.len(),
                "stale_items": reconciled.stale_items.len(),
            })),
            document_id: None,
            output: Some(serde_json::to_value(reconciled)?),
        })
    }

    pub(crate) fn status_answer_step(
        &self,
        wf: &WorkflowRow,
        stamp: &crate::shared_flows::FlowStamp,
        limits: AnswerParams,
    ) -> Result<Step> {
        let gather_out = output_of(wf, "status.gather")
            .cloned()
            .unwrap_or(Value::Null);
        let gathered: Vec<GatheredSource> = gather_out
            .get("sources")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let loop_num = gather_out.get("loop").and_then(Value::as_u64).unwrap_or(1) as u32;
        let mut reconciled: ReconciledStatus = output_of(wf, "status.reconcile")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or(ReconciledStatus {
                claims: Vec::new(),
                stale_items: Vec::new(),
                sources_checked: Vec::new(),
                sources_unread: Vec::new(),
                notes: Vec::new(),
                focus: None,
                failed_only: false,
            });

        // Deterministic computed done check (NOT model-judged).
        let check = verify_claims_backed_by_gather(&wf.workflow_id, &reconciled.claims, &gathered);
        if !check.ok && loop_num.saturating_sub(1) < limits.max_gather_loops {
            // Loop back to the flow's gather step to re-read live sources.
            let (gather_index, _) = step_of(wf, "status.gather").ok_or_else(|| {
                crate::error::WorkflowError::invalid("the status flow has no status.gather step")
            })?;
            return Ok(Step::RevisitStage {
                target_index: gather_index,
                output: Some(json!({
                    "status_gather_loops": loop_num,
                    "last_claim_check": check,
                })),
            });
        }

        // If still unsourced after exhausting retries, drop unsourced claims rather than
        // guessing, and say so.
        if !check.ok {
            reconciled.notes.push(format!(
                "Left out {} statement(s) with no source read in this turn.",
                check.unsourced_claim_ids.len()
            ));
            let valid_ids: BTreeSet<&str> = gathered
                .iter()
                .filter(|g| g.read_in_run_id == wf.workflow_id)
                .map(|g| g.source_id.as_str())
                .collect();
            reconciled
                .claims
                .retain(|c| valid_ids.contains(c.source_id.as_str()) && !c.source_link.is_empty());
        }

        let question = input_param(wf, "question")
            .as_str()
            .or_else(|| input_param(wf, "brief").as_str())
            .unwrap_or("");
        let reply = render_answer(&reconciled, question, &limits);
        let final_check =
            verify_claims_backed_by_gather(&wf.workflow_id, &reconciled.claims, &gathered);

        let mut answered = serde_json::Map::new();
        answered.insert("projectId".into(), json!(wf.project_id));
        answered.insert("workflowId".into(), json!(wf.workflow_id));
        stamp.add_to(&mut answered);
        answered.insert("claims".into(), json!(reconciled.claims.len()));
        answered.insert("staleCount".into(), json!(reconciled.stale_items.len()));
        answered.insert("gatherLoops".into(), json!(loop_num));
        answered.insert("computedCheckOk".into(), json!(final_check.ok));
        self.tx(|tx| {
            ev(ANSWERED_EVENT, Value::Object(answered.clone()))
                .tag("projectId", &wf.project_id)
                .tag("workflowId", &wf.workflow_id)
                .emit(tx)?;
            Ok(())
        })?;

        Ok(Step::Done {
            capture: Some(json!({
                "owner_role": "orchestrator",
                "computed_check_ok": final_check.ok,
                "gather_loops": loop_num,
            })),
            document_id: None,
            output: Some(json!({
                "reply": reply,
                "claims": reconciled.claims,
                "stale_items": reconciled.stale_items,
                "sources_checked": reconciled.sources_checked,
                "sources_unread": reconciled.sources_unread,
                "notes": reconciled.notes,
                "computed_check": final_check,
                "gather_loops": loop_num,
            })),
        })
    }

    /// `workflow.status_answer {project_id}`: Tamma Desktop's Overview status. Runs the same
    /// `status-answer` flow a chat status question runs, for a broad question ("what's the
    /// status?"), and returns its reconciled, sourced claims and stale items. Nothing is posted
    /// to the chat and no model is asked; every claim names the source read in this run.
    ///
    /// A check first reads what the flow's gather would read, storing nothing. When that is
    /// exactly what the newest stored check read before it ran, nothing in the project changed:
    /// that check's answer stands (`unchanged: true`, its own `workflow_id`), and no run or
    /// event is stored. Otherwise a run starts, recording what was read as its
    /// `inputs_fingerprint`.
    pub fn workflow_status_answer(&self, raw: Value, principal: &str) -> Result<Value> {
        let project_id = raw["project_id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
            .ok_or_else(|| crate::error::WorkflowError::invalid("project_id is required"))?
            .to_owned();
        let read = self.gather_live(
            UNSTORED_CHECK,
            &project_id,
            &classify_question(OVERVIEW_QUESTION),
            GatherParams::CEILINGS,
            Vec::new(),
        );
        let fingerprint = hex::encode(Sha256::digest(serde_json::to_vec(&read)?));
        let last: Option<(String, Option<String>)> = self.read(|c| {
            Ok(c.query_row(
                "SELECT workflow_id, json_extract(params, '$.input.inputs_fingerprint') FROM workflows
                 WHERE project_id = ?1 AND definition_id = ?2 AND issue_id LIKE 'status-overview-%'
                   AND status = 'completed'
                 ORDER BY created_at DESC, workflow_id DESC LIMIT 1",
                params![project_id, DEFINITION_ID],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
        })?;
        if let Some((last_id, _)) = last.filter(|(_, f)| f.as_deref() == Some(fingerprint.as_str()))
        {
            let wf = self.read(|c| crate::engine::load_workflow(c, &last_id))?;
            return Ok(self.overview_answer(&project_id, &wf, true));
        }
        // Starting drives the run to its end. Its issue id is ours, so a run that started but
        // failed on the way is still found and reported as unfinished (with its id).
        let issue_id = format!("status-overview-{}", uuid::Uuid::now_v7());
        let started = self.workflow_start(
            json!({
                "definition_id": DEFINITION_ID,
                "project_id": project_id,
                "issue_id": issue_id,
                "input": { "question": OVERVIEW_QUESTION, "inputs_fingerprint": fingerprint },
            }),
            principal,
        );
        let workflow_id = match started {
            Ok(started) => started["workflow_id"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            Err(e) => {
                let found: Option<String> = self.read(|c| {
                    Ok(c.query_row(
                        "SELECT workflow_id FROM workflows WHERE issue_id = ?1 AND definition_id = ?2",
                        params![issue_id, DEFINITION_ID],
                        |r| r.get(0),
                    )
                    .ok())
                })?;
                let Some(id) = found else { return Err(e) };
                tracing::warn!(error = %e, workflow_id = id, "overview status-answer run failed");
                id
            }
        };
        let wf = self.read(|c| crate::engine::load_workflow(c, &workflow_id))?;
        if wf.status != "completed" {
            return Err(crate::error::WorkflowError::new(
                tamma_core::ErrorCode::Internal,
                format!(
                    "The status check did not finish (the run is {}).",
                    wf.status
                ),
            )
            .with_data(json!({
                "code": STATUS_INCOMPLETE_CODE,
                "workflow_id": workflow_id,
                "status": wf.status,
            })));
        }
        Ok(self.overview_answer(&project_id, &wf, false))
    }

    /// The Overview's answer from finished check `wf`; `unchanged` when it is an earlier
    /// check's answer, given again because nothing it read has changed.
    fn overview_answer(&self, project_id: &str, wf: &WorkflowRow, unchanged: bool) -> Value {
        let workflow_id = &wf.workflow_id;
        let answer = output_of(wf, "status.answer")
            .cloned()
            .unwrap_or(Value::Null);
        let list = |key: &str| match &answer[key] {
            Value::Array(items) => Value::Array(items.clone()),
            _ => json!([]),
        };
        json!({
            "project_id": project_id,
            "workflow_id": workflow_id,
            "unchanged": unchanged,
            "status": wf.status,
            "answered_at": self.now(),
            "question": OVERVIEW_QUESTION,
            "claims": list("claims"),
            "stale_items": list("stale_items"),
            "sources_checked": list("sources_checked"),
            "sources_unread": list("sources_unread"),
            "notes": list("notes"),
            "computed_check_ok": answer["computed_check"]["ok"].as_bool().unwrap_or(false),
            "link": desktop_link(Some(workflow_id.as_str()), None),
        })
    }

    /// Orchestrator chat entrypoint for status-shaped questions: starts and drives a real
    /// `status-answer` workflow run against live sources, posts the reply to the main chat,
    /// and never invokes the LLM directly from memory or asks the person.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn orc_chat_status_answer(
        &self,
        project: &str,
        orc_id: &str,
        message_id: &str,
        question: &str,
        principal: &str,
        command_id: Option<&str>,
        normalized: &Value,
    ) -> Result<Value> {
        let started = self.workflow_start(
            json!({
                "definition_id": DEFINITION_ID,
                "project_id": project,
                "issue_id": format!("status-{message_id}"),
                "input": {
                    "question": question,
                },
            }),
            principal,
        )?;
        let workflow_id = started["workflow_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        // The flow never asks the person: if it did not finish, the reply says so with a link to
        // the run, rather than pretending nothing was recorded.
        let driven = self.drive(&workflow_id);
        let wf = self.read(|c| crate::engine::load_workflow(c, &workflow_id))?;
        let answer = output_of(&wf, "status.answer").and_then(|v| v["reply"].as_str());
        let reply = match answer {
            Some(reply) => reply.to_owned(),
            None => {
                if let Err(e) = &driven {
                    tracing::warn!(error = %e, workflow_id, "status-answer run failed");
                }
                format!(
                    "Could not finish the status check: the run is {} (source: {}).",
                    wf.status,
                    desktop_link(Some(&workflow_id), None)
                )
            }
        };
        let stale_count = output_of(&wf, "status.fix_stale")
            .and_then(|v| v["flagged_count"].as_u64())
            .unwrap_or(0);

        let now = self.now();
        self.tx(|tx| {
            tx.execute(
                "UPDATE orc_messages SET state = 'handled' WHERE message_id = ?1",
                [message_id],
            )?;
            let reply_id = record_message(
                tx,
                &OrcMessage {
                    channel: "chat",
                    direction: "outbound",
                    project_id: project,
                    kind: "reply",
                    body: json!({
                        "text": reply,
                        "workflow_id": workflow_id,
                        "definition_id": DEFINITION_ID,
                    }),
                    correlation_id: command_id,
                    causation_id: Some(message_id),
                },
                &now,
            )?;
            ev(
                "ORC.MESSAGE.APPENDED",
                json!({
                    "projectId": project,
                    "author": "orc",
                    "text": reply,
                    "messageId": reply_id,
                    "workflowId": workflow_id,
                    "definitionId": DEFINITION_ID,
                }),
            )
            .tag("projectId", project)
            .tag("orcId", orc_id)
            .emit(tx)?;

            let mut response = json!({
                "message_id": message_id,
                "reply_id": reply_id,
                "reply": reply,
                "workflow_id": workflow_id,
                "definition_id": DEFINITION_ID,
                "stale_flagged": stale_count,
                "replayed": false,
            });
            if answer.is_none() {
                response["unavailable"] = json!(true);
            }
            if let Some(cid) = command_id {
                let (digest, _) = receipt_lookup(tx, "orc.chat", cid, normalized)?;
                receipt_store(tx, "orc.chat", cid, &digest, &response)?;
            }
            Ok(response)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::{ChatModel, ChatReply, ChatRequest, PortError, TurnModels};
    use crate::{null_sink, WorkflowsConfig};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[derive(Debug)]
    struct CountingChat(Arc<AtomicUsize>);

    impl ChatModel for CountingChat {
        fn reply(&self, _req: &ChatRequest) -> std::result::Result<ChatReply, PortError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(ChatReply {
                text: "direct llm reply".into(),
                tool_calls: vec![],
                provider_instance_id: Some("test".into()),
                output_tokens: 1,
                models: TurnModels::default(),
            })
        }
    }

    #[test]
    fn flow_selection_matches_status_questions_and_ignores_code_requests() {
        for q in [
            "Is D15 done?",
            "What's waiting on me?",
            "Did we decide model-routing?",
            "Why did the run stop?",
            "What is the status of PR #855?",
            "Where are we on Epic D14?",
            "Have we decided flow-catalog?",
        ] {
            assert!(is_status_question(q), "expected status question: {q}");
        }
        for non_q in [
            "Fix the login redirect bug",
            "Implement canonical model identity",
            "Refactor the right pane component",
            "Work on issue #42",
            "Add a unit test for reconcile",
        ] {
            assert!(!is_status_question(non_q), "expected non-status: {non_q}");
        }
    }

    #[test]
    fn reconcile_live_decision_beats_stale_pr_body_and_newest_event_wins() {
        let sources = vec![
            GatheredSource {
                source_id: "pr-body:855".into(),
                read_in_run_id: "wf-1".into(),
                entity_key: "decision:model-routing".into(),
                kind: LiveSourceKind::PullRequests,
                tier: SourceTier::DocOrPrBody,
                seq: 10,
                recorded_at: "2026-12-18T10:00:00Z".into(),
                state: "awaiting_owner_approval".into(),
                title: "PR #855 body".into(),
                summary: "Awaiting owner approval on Lawh".into(),
                waiting_on: Some("owner".into()),
                link: "https://github.com/Tam-ma/tamma-desktop/pull/855".into(),
                target: None,
            },
            GatheredSource {
                source_id: "lawh:pag_01MA1B76F6VXEEPRXDKGZ3ZY4R".into(),
                read_in_run_id: "wf-1".into(),
                entity_key: "decision:model-routing".into(),
                kind: LiveSourceKind::DecisionBoard,
                tier: SourceTier::Live,
                seq: 2,
                recorded_at: "2026-12-18T11:00:00Z".into(),
                state: "decided".into(),
                title: "tamma/model-routing".into(),
                summary: "Owner selected confirm-first & paid-after-subs".into(),
                waiting_on: None,
                link: "https://lawh.tamma.dev/tamma/model-routing".into(),
                target: None,
            },
            GatheredSource {
                source_id: "event:100".into(),
                read_in_run_id: "wf-1".into(),
                entity_key: "run:wf-99".into(),
                kind: LiveSourceKind::EventStore,
                tier: SourceTier::Live,
                seq: 100,
                recorded_at: "2026-12-18T09:00:00Z".into(),
                state: "running".into(),
                title: "Run wf-99".into(),
                summary: "started".into(),
                waiting_on: None,
                link: "event:#100".into(),
                target: None,
            },
            GatheredSource {
                source_id: "event:105".into(),
                read_in_run_id: "wf-1".into(),
                entity_key: "run:wf-99".into(),
                kind: LiveSourceKind::EventStore,
                tier: SourceTier::Live,
                seq: 105,
                recorded_at: "2026-12-18T09:05:00Z".into(),
                state: "completed".into(),
                title: "Run wf-99".into(),
                summary: "all checks green".into(),
                waiting_on: None,
                link: "event:#105".into(),
                target: None,
            },
        ];

        let rec = reconcile_sources(
            &sources,
            vec!["decision board".into(), "PRs & checks".into()],
        );

        let dec = rec
            .claims
            .iter()
            .find(|c| c.entity_key == "decision:model-routing")
            .expect("decision claim");
        assert_eq!(dec.bucket, ClaimBucket::Done);
        assert_eq!(dec.source_id, "lawh:pag_01MA1B76F6VXEEPRXDKGZ3ZY4R");
        assert_eq!(rec.stale_items.len(), 1);
        assert_eq!(rec.stale_items[0].stale_source_id, "pr-body:855");
        assert_eq!(rec.stale_items[0].live_state, "decided");

        let run = rec
            .claims
            .iter()
            .find(|c| c.entity_key == "run:wf-99")
            .expect("run claim");
        assert_eq!(run.bucket, ClaimBucket::Done);
        assert_eq!(run.source_id, "event:105");
    }

    #[test]
    fn computed_check_rejects_unsourced_and_cross_run_claims() {
        let gathered = vec![
            GatheredSource {
                source_id: "s-live".into(),
                read_in_run_id: "wf-current".into(),
                entity_key: "e1".into(),
                kind: LiveSourceKind::EventStore,
                tier: SourceTier::Live,
                seq: 1,
                recorded_at: "2026-12-18T12:00:00Z".into(),
                state: "completed".into(),
                title: "E1".into(),
                summary: "ok".into(),
                waiting_on: None,
                link: "event:#1".into(),
                target: None,
            },
            GatheredSource {
                source_id: "s-old-run".into(),
                read_in_run_id: "wf-previous".into(),
                entity_key: "e2".into(),
                kind: LiveSourceKind::EventStore,
                tier: SourceTier::Live,
                seq: 1,
                recorded_at: "2026-12-18T11:00:00Z".into(),
                state: "completed".into(),
                title: "E2".into(),
                summary: "old".into(),
                waiting_on: None,
                link: "event:#0".into(),
                target: None,
            },
        ];

        let ok = verify_claims_backed_by_gather(
            "wf-current",
            &[StatusClaim {
                bucket: ClaimBucket::Done,
                entity_key: "e1".into(),
                statement: "E1 done".into(),
                waiting_on: None,
                source_id: "s-live".into(),
                source_link: "event:#1".into(),
                state: "completed".into(),
            }],
            &gathered,
        );
        assert!(ok.ok);

        let bad = verify_claims_backed_by_gather(
            "wf-current",
            &[
                StatusClaim {
                    bucket: ClaimBucket::Done,
                    entity_key: "e2".into(),
                    statement: "E2 from old run".into(),
                    waiting_on: None,
                    source_id: "s-old-run".into(),
                    source_link: "event:#0".into(),
                    state: "completed".into(),
                },
                StatusClaim {
                    bucket: ClaimBucket::Waiting,
                    entity_key: "e3".into(),
                    statement: "Guessed claim".into(),
                    waiting_on: Some("You".into()),
                    source_id: "hallucinated".into(),
                    source_link: "https://example.invalid".into(),
                    state: "waiting".into(),
                },
            ],
            &gathered,
        );
        assert!(!bad.ok);
        assert_eq!(bad.unsourced_claim_ids.len(), 2);
    }

    #[test]
    fn local_sources_get_full_desktop_links() {
        assert_eq!(desktop_link(Some("wf-1"), None), "tamma://workflow/wf-1");
        assert_eq!(
            desktop_link(Some("wf-1"), Some(9)),
            "tamma://workflow/wf-1?cursor=9"
        );
        assert_eq!(
            desktop_link(Some("a b/c"), None),
            "tamma://workflow/a%20b%2Fc"
        );
        assert_eq!(desktop_link(None, Some(3)), "tamma://inbox");
        assert_eq!(desktop_link(Some(""), None), "tamma://inbox");
    }

    #[test]
    fn workflow_loops_back_to_gather_on_unsourced_claim_and_flags_stale_docs() {
        let dir = tempfile::tempdir().unwrap();
        let wfs = Workflows::open(
            WorkflowsConfig::new(
                dir.path().to_path_buf(),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            ),
            null_sink(),
        )
        .unwrap();

        let started = wfs
            .workflow_start(
                json!({
                    "definition_id": DEFINITION_ID,
                    "project_id": "proj-1",
                    "issue_id": "status-1",
                    "input": {
                        "question": "Did we decide model-routing?",
                        "external_sources": [
                            {
                                "source_id": "pr-855-body",
                                "read_in_run_id": "",
                                "entity_key": "decision:model-routing",
                                "kind": "pull_requests",
                                "tier": "doc_or_pr_body",
                                "seq": 1,
                                "recorded_at": "2026-12-18T10:00:00Z",
                                "state": "awaiting_owner_approval",
                                "title": "PR #855",
                                "summary": "PR body says awaiting approval",
                                "waiting_on": "owner",
                                "link": "https://github.com/Tam-ma/tamma-desktop/pull/855"
                            },
                            {
                                "source_id": "lawh-model-routing",
                                "read_in_run_id": "",
                                "entity_key": "decision:model-routing",
                                "kind": "decision_board",
                                "tier": "live",
                                "seq": 2,
                                "recorded_at": "2026-12-18T12:00:00Z",
                                "state": "decided",
                                "title": "tamma/model-routing",
                                "summary": "Owner approved decisions",
                                "waiting_on": null,
                                "link": "https://lawh.tamma.dev/tamma/model-routing"
                            }
                        ],
                        "inject_unsourced_claim_on_first_pass": {
                            "bucket": "waiting",
                            "entity_key": "phantom",
                            "statement": "Unsourced guess",
                            "waiting_on": "You",
                            "source_id": "never-read",
                            "source_link": "memory"
                        }
                    }
                }),
                "user:owner",
            )
            .unwrap();
        let wf_id = started["workflow_id"].as_str().unwrap().to_owned();
        let status = wfs.drive(&wf_id).unwrap();
        assert_eq!(status, "completed");

        let row = wfs
            .read(|c| crate::engine::load_workflow(c, &wf_id))
            .unwrap();
        // Computed check caught the unsourced claim on pass 1 and looped back to gather (pass 2).
        assert_eq!(row.outputs["answer"]["gather_loops"].as_u64(), Some(2));
        assert_eq!(
            row.outputs["answer"]["computed_check"]["ok"].as_bool(),
            Some(true)
        );
        let reply = row.outputs["answer"]["reply"].as_str().unwrap();
        assert!(reply.contains("tamma/model-routing"));
        assert!(reply.contains("https://lawh.tamma.dev/tamma/model-routing"));
        assert!(!reply.contains("Unsourced guess"));
        assert_eq!(row.outputs["fix-stale"]["flagged_count"].as_u64(), Some(1));

        // Zero agent.ask.person tasks were created.
        let task_count: i64 = wfs
            .read(|c| {
                Ok(c.query_row(
                    "SELECT COUNT(*) FROM tasks WHERE workflow_id = ?1",
                    [&wf_id],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(task_count, 0);

        // Stale event was emitted.
        let stale_events: i64 = wfs
            .read(|c| {
                Ok(c.query_row(
                    "SELECT COUNT(*) FROM outbox WHERE event_type = ?1",
                    [STALE_FLAGGED_EVENT],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(stale_events, 1);

        // The loop back to gather is recorded, once.
        let retried: i64 = wfs
            .read(|c| {
                Ok(c.query_row(
                    "SELECT COUNT(*) FROM outbox WHERE event_type = 'WORKFLOW.STAGE.RETRIED'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(retried, 1);
    }

    /// A made-up flow over the status steps (the app ships no definition).
    const SAMPLE_ID: &str = "sample.status.ask";
    const SAMPLE: &str = include_str!("../tests/fixtures/sample-status-flow.json");

    /// The sample definition with `edit` applied, as text.
    fn edited(edit: impl FnOnce(&mut Value)) -> String {
        let mut flow: Value = serde_json::from_str(SAMPLE).unwrap();
        edit(&mut flow);
        flow.to_string()
    }

    /// The workflows in `dir`, where every project is one the person has, in `dir`.
    fn open_wfs(dir: &tempfile::TempDir) -> Workflows {
        let wfs = Workflows::open(
            WorkflowsConfig::new(
                dir.path().to_path_buf(),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            ),
            null_sink(),
        )
        .unwrap();
        let folder = dir.path().to_path_buf();
        wfs.set_registered_project_folder(std::sync::Arc::new(move |_| Ok(Some(folder.clone()))));
        wfs
    }

    /// A claim no source read in the run backs: the answer's check never passes.
    fn unsourced() -> Value {
        json!({
            "bucket": "waiting",
            "entity_key": "phantom",
            "statement": "Unsourced guess",
            "waiting_on": "You",
            "source_id": "never-read",
            "source_link": "memory"
        })
    }

    /// Starts the sample flow `text` for proj-1 without running it.
    fn start(wfs: &Workflows, text: &str, input: Value) -> String {
        let flows = crate::shared_flows::load(&[(SAMPLE_ID, text)]);
        assert!(flows.broken.is_empty(), "{:?}", flows.broken);
        let started = wfs
            .shared_flow_run_in(
                &flows,
                json!({"flow_id": SAMPLE_ID, "trigger": "person-request", "wait": false,
                       "project_id": "proj-1", "input": input}),
                "user:owner",
            )
            .unwrap();
        started["workflow_id"].as_str().unwrap().to_owned()
    }

    fn finish(wfs: &Workflows, id: &str) -> WorkflowRow {
        assert_eq!(wfs.drive(id).unwrap(), "completed");
        wfs.read(|c| crate::engine::load_workflow(c, id)).unwrap()
    }

    fn count(wfs: &Workflows, event_type: &str) -> i64 {
        wfs.read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM outbox WHERE event_type = ?1",
                [event_type],
                |r| r.get(0),
            )?)
        })
        .unwrap()
    }

    /// `n` events of proj-1 for the gather to read.
    fn seed_events(wfs: &Workflows, n: usize) {
        wfs.tx(|tx| {
            for i in 0..n {
                ev(
                    "WORKFLOW.STAGE.COMPLETED",
                    json!({"projectId": "proj-1", "issueId": format!("D{i}")}),
                )
                .tag("projectId", "proj-1")
                .emit(tx)?;
            }
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn max_gather_loops_counts_the_loop_backs_and_stops_at_the_ceiling() {
        // 0 gathers once and never loops back; the ceiling loops back that often and stops (a
        // flow asking for more is refused when it loads).
        for (asked, gathers) in [(0, 1), (1, 2), (MAX_LOOP_BACKS, 3)] {
            let dir = tempfile::tempdir().unwrap();
            let wfs = open_wfs(&dir);
            let text = edited(|f| f["stages"][3]["params"]["max_gather_loops"] = json!(asked));
            let id = start(
                &wfs,
                &text,
                json!({"question": "Did we decide model-routing?",
                       "inject_unsourced_claim_every_pass": unsourced()}),
            );
            let row = finish(&wfs, &id);
            assert_eq!(
                row.outputs["reply"]["gather_loops"].as_u64(),
                Some(gathers),
                "max_gather_loops {asked}"
            );
            assert_eq!(
                count(&wfs, "WORKFLOW.STAGE.RETRIED"),
                i64::try_from(gathers - 1).unwrap(),
                "max_gather_loops {asked}"
            );
            // Out of loops, the unsourced claim is left out and the answer says so.
            let reply = row.outputs["reply"]["reply"].as_str().unwrap();
            assert!(!reply.contains("Unsourced guess"), "{reply}");
        }
    }

    #[test]
    fn a_flow_that_names_its_own_steps_loops_back_to_its_gather() {
        let dir = tempfile::tempdir().unwrap();
        let wfs = open_wfs(&dir);
        let id = start(
            &wfs,
            SAMPLE,
            json!({"question": "Did we decide model-routing?",
                   "inject_unsourced_claim_on_first_pass": unsourced()}),
        );
        let row = finish(&wfs, &id);
        assert_eq!(row.outputs["reply"]["gather_loops"].as_u64(), Some(2));
        assert_eq!(row.outputs["read"]["loop"].as_u64(), Some(2));
        assert_eq!(
            row.outputs["reply"]["computed_check"]["ok"].as_bool(),
            Some(true)
        );
        assert_eq!(count(&wfs, "WORKFLOW.STAGE.RETRIED"), 1);
    }

    #[test]
    fn a_flow_asking_for_fewer_rows_reads_fewer() {
        let dir = tempfile::tempdir().unwrap();
        let wfs = open_wfs(&dir);
        seed_events(&wfs, 7);
        let text = edited(|f| f["stages"][1]["params"]["event_rows"] = json!(5));
        let id = start(&wfs, &text, json!({"question": OVERVIEW_QUESTION}));
        let row = finish(&wfs, &id);
        let notes = row.outputs["read"]["notes"].to_string();
        assert!(
            notes.contains("Searched the newest 5 events only."),
            "{notes}"
        );
    }

    /// A stale PR body beside the live decision that replaced it: fix-stale flags the PR.
    fn stale_pr() -> Value {
        json!([
            {
                "source_id": "pr-855-body", "read_in_run_id": "",
                "entity_key": "decision:model-routing", "kind": "pull_requests",
                "tier": "doc_or_pr_body", "seq": 1, "recorded_at": "2026-12-18T10:00:00Z",
                "state": "awaiting_owner_approval", "title": "PR #855",
                "summary": "PR body says awaiting approval", "waiting_on": "owner",
                "link": "https://github.com/Tam-ma/tamma-desktop/pull/855"
            },
            {
                "source_id": "lawh-model-routing", "read_in_run_id": "",
                "entity_key": "decision:model-routing", "kind": "decision_board",
                "tier": "live", "seq": 2, "recorded_at": "2026-12-18T12:00:00Z",
                "state": "decided", "title": "tamma/model-routing",
                "summary": "Owner approved decisions", "waiting_on": null,
                "link": "https://lawh.tamma.dev/tamma/model-routing"
            }
        ])
    }

    /// The payloads of `event_type`, oldest first.
    fn payloads(wfs: &Workflows, event_type: &str) -> Vec<Value> {
        wfs.read(|c| {
            let mut stmt =
                c.prepare("SELECT payload FROM outbox WHERE event_type = ?1 ORDER BY rowid")?;
            let rows = stmt
                .query_map([event_type], |r| r.get::<_, String>(0))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(rows
                .iter()
                .map(|p| serde_json::from_str(p).unwrap())
                .collect())
        })
        .unwrap()
    }

    /// Rewrites run `id` to `graph`, its stored steps.
    fn set_graph(wfs: &Workflows, id: &str, graph: &[StageDef]) {
        wfs.tx(|tx| {
            tx.execute(
                "UPDATE workflows SET graph = ?2 WHERE workflow_id = ?1",
                params![id, serde_json::to_string(graph)?],
            )?;
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn the_built_in_flow_reads_and_loops_with_the_ceilings_and_names_no_version() {
        let dir = tempfile::tempdir().unwrap();
        let wfs = open_wfs(&dir);
        seed_events(&wfs, EVENT_ROWS + 1);
        let started = wfs
            .workflow_start(
                json!({"definition_id": DEFINITION_ID, "project_id": "proj-1", "wait": false,
                       "input": {"question": "What's the status of model-routing?",
                                 "external_sources": stale_pr(),
                                 "inject_unsourced_claim_every_pass": unsourced()}}),
                "user:owner",
            )
            .unwrap();
        let row = finish(&wfs, started["workflow_id"].as_str().unwrap());
        let notes = row.outputs["gather"]["notes"].to_string();
        assert!(
            notes.contains(&format!("Searched the newest {EVENT_ROWS} events only.")),
            "{notes}"
        );
        assert_eq!(
            row.outputs["answer"]["gather_loops"].as_u64(),
            Some(u64::from(MAX_GATHER_LOOPS))
        );
        // Its events name the id it ran under and no version: never a null one.
        let flagged = payloads(&wfs, STALE_FLAGGED_EVENT);
        let answered = payloads(&wfs, ANSWERED_EVENT);
        assert_eq!(flagged.len(), 1, "{flagged:?}");
        assert_eq!(answered.len(), 1, "{answered:?}");
        for payload in flagged.iter().chain(&answered) {
            assert_eq!(payload["flowId"], DEFINITION_ID, "{payload}");
            assert!(payload.get("flowVersion").is_none(), "{payload}");
        }
    }

    #[test]
    fn a_step_whose_parameters_do_not_parse_fails_instead_of_reading_the_ceilings() {
        for (step, action) in [(1, "status.gather"), (3, "status.answer")] {
            let dir = tempfile::tempdir().unwrap();
            let wfs = open_wfs(&dir);
            let id = start(&wfs, SAMPLE, json!({"question": "Is it done?"}));
            // The load never lets such parameters through: only a changed stored run has them.
            let mut row = wfs.read(|c| crate::engine::load_workflow(c, &id)).unwrap();
            let StageDef::Action { params, .. } = &mut row.graph[step] else {
                unreachable!()
            };
            *params = json!({"event_rows": "all", "max_claim_chars": "long"});
            set_graph(&wfs, &id, &row.graph);
            let _ = wfs.drive(&id);
            let row = wfs.read(|c| crate::engine::load_workflow(c, &id)).unwrap();
            assert_ne!(row.status, "completed", "{action}");
            let why = format!("{:?}", row.escalation);
            assert!(
                why.contains(&format!("parameters for {action} are not valid")),
                "{why}"
            );
            assert_eq!(count(&wfs, ANSWERED_EVENT), 0, "{action}");
        }
    }

    /// `n` waiting claims, each with a statement and a link of `len` characters or more.
    fn many_claims(n: usize, len: usize) -> ReconciledStatus {
        let claims: Vec<Value> = (0..n)
            .map(|i| {
                json!({
                    "bucket": "waiting", "entity_key": format!("e{i}"),
                    "statement": format!("claim {i} {}", "word ".repeat(len / 5)),
                    "waiting_on": "You", "source_id": format!("s{i}"),
                    "source_link": format!("https://example.test/{i}/{}", "section/".repeat(len / 8)),
                })
            })
            .collect();
        ReconciledStatus {
            claims: serde_json::from_value(json!(claims)).unwrap(),
            stale_items: Vec::new(),
            sources_checked: vec!["runs".into()],
            sources_unread: Vec::new(),
            notes: Vec::new(),
            focus: None,
            failed_only: false,
        }
    }

    /// A stale PR label `fix_stale` edits (or asks about) when `edit`; one it only flags
    /// otherwise.
    fn stale(n: u64, edit: bool) -> StaleSourceFinding {
        StaleSourceFinding {
            entity_key: format!("pr:{n}"),
            stale_source_id: format!("label:{n}"),
            stale_link: format!("https://example.invalid/pr/{n}"),
            stale_claim: "in progress".into(),
            live_source_id: format!("run:{n}"),
            live_link: format!("tamma://run/{n}"),
            live_state: "done".into(),
            suggested_action: "update the label".into(),
            stale_state: "in progress".into(),
            target: edit.then(|| StaleTarget::PrLabel {
                repo: "acme/shop".into(),
                number: n,
                label: "in-progress".into(),
                live_label: Some("done".into()),
            }),
        }
    }

    /// #967 review, item 3: the stale list names every item `fix_stale` will edit or ask about,
    /// whatever the flow's limit, and counts the flagged ones it leaves out.
    #[test]
    fn the_stale_list_names_every_item_to_be_edited_and_counts_the_rest() {
        let limits = AnswerParams {
            max_claims_per_section: 1,
            ..AnswerParams::CEILINGS
        };
        let mut status = many_claims(1, 10);
        status.stale_items = vec![
            stale(1, false),
            stale(2, true),
            stale(3, false),
            stale(4, true),
            stale(5, true),
        ];
        let out = render_answer(&status, "status?", &limits);
        for n in [2, 4, 5] {
            assert!(
                out.contains(&format!("https://example.invalid/pr/{n}")),
                "{n}: {out}"
            );
        }
        for n in [1, 3] {
            assert!(
                !out.contains(&format!("https://example.invalid/pr/{n} ")),
                "{n}: {out}"
            );
        }
        assert!(out.contains("- …and 2 more only flagged"), "{out}");
        // With room, the flagged ones are listed too, and nothing is counted.
        let all = render_answer(&status, "status?", &AnswerParams::CEILINGS);
        for n in 1..=5 {
            assert!(
                all.contains(&format!("https://example.invalid/pr/{n}")),
                "{n}: {all}"
            );
        }
        assert!(!all.contains("only flagged"), "{all}");
    }

    /// #967 re-review nit: the stale list keeps the order the items were gathered in, edited
    /// and flagged alike.
    #[test]
    fn the_stale_list_keeps_the_gathered_order() {
        let mut status = many_claims(1, 10);
        status.stale_items = vec![
            stale(1, false),
            stale(2, true),
            stale(3, false),
            stale(4, true),
        ];
        let out = render_answer(&status, "status?", &AnswerParams::CEILINGS);
        let at = |n: usize| {
            out.find(&format!("https://example.invalid/pr/{n}"))
                .unwrap_or_else(|| panic!("{n}: {out}"))
        };
        assert!(at(1) < at(2) && at(2) < at(3) && at(3) < at(4), "{out}");
    }

    #[test]
    fn the_answer_lists_and_cuts_claims_as_the_flow_asks_and_never_cuts_a_link() {
        let limits = AnswerParams {
            max_claims_per_section: 2,
            max_claim_chars: 40,
            ..AnswerParams::CEILINGS
        };
        let status = many_claims(5, 100);
        let out = render_answer(&status, "status?", &limits);
        let listed: Vec<&str> = out.lines().filter(|l| l.contains("(source: ")).collect();
        assert_eq!(listed.len(), 2, "{out}");
        assert!(out.contains("- …and 3 more"), "{out}");
        for (line, claim) in listed.iter().zip(&status.claims) {
            assert!(!line.contains(claim.statement.trim()), "{line}");
            assert!(line.contains(&claim.source_link), "{line}");
        }
        // At the ceilings the same claims are all there, whole.
        let whole = render_answer(&status, "status?", &AnswerParams::CEILINGS);
        for claim in &status.claims {
            assert!(whole.contains(claim.statement.trim()), "{whole}");
        }
        assert!(!whole.contains("more\n"), "{whole}");
    }

    #[test]
    fn the_answer_and_the_stale_flags_carry_the_flow_and_the_pinned_version() {
        let dir = tempfile::tempdir().unwrap();
        let wfs = open_wfs(&dir);
        let id = start(
            &wfs,
            SAMPLE,
            json!({"question": "Did we decide model-routing?", "external_sources": stale_pr()}),
        );
        finish(&wfs, &id);
        let flagged = payloads(&wfs, STALE_FLAGGED_EVENT);
        let answered = payloads(&wfs, ANSWERED_EVENT);
        assert_eq!(flagged.len(), 1, "{flagged:?}");
        assert_eq!(answered.len(), 1, "{answered:?}");
        for payload in flagged.iter().chain(&answered) {
            assert_eq!(payload["flowId"], SAMPLE_ID, "{payload}");
            assert_eq!(payload["flowVersion"], "3.1.4", "{payload}");
            assert_eq!(payload["workflowId"], id.as_str(), "{payload}");
        }
    }

    #[test]
    fn an_answer_whose_run_lost_its_gather_step_fails_instead_of_looping_elsewhere() {
        let dir = tempfile::tempdir().unwrap();
        let wfs = open_wfs(&dir);
        let id = start(
            &wfs,
            SAMPLE,
            json!({"question": "Is it done?", "inject_unsourced_claim_every_pass": unsourced()}),
        );
        // The load never lets a definition drop its gather: only a changed stored run can.
        let row = wfs.read(|c| crate::engine::load_workflow(c, &id)).unwrap();
        let without: Vec<StageDef> = row.graph.into_iter().filter(|s| s.id() != "read").collect();
        set_graph(&wfs, &id, &without);
        // The step's error ends the drive: the run holds it, not completed.
        let _ = wfs.drive(&id);
        let row = wfs.read(|c| crate::engine::load_workflow(c, &id)).unwrap();
        assert_ne!(row.status, "completed");
        let why = format!("{:?}", row.escalation);
        assert!(
            why.contains("the status flow has no status.gather step"),
            "{why}"
        );
    }

    #[test]
    fn a_step_naming_no_primitive_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let wfs = open_wfs(&dir);
        let id = start(&wfs, SAMPLE, json!({"question": "Is it done?"}));
        let mut row = wfs.read(|c| crate::engine::load_workflow(c, &id)).unwrap();
        if let StageDef::Action { action, .. } = &mut row.graph[0] {
            *action = "repos.erase".into();
        }
        set_graph(&wfs, &id, &row.graph);
        let _ = wfs.drive(&id);
        let row = wfs.read(|c| crate::engine::load_workflow(c, &id)).unwrap();
        assert_ne!(row.status, "completed");
        let why = format!("{:?}", row.escalation);
        assert!(
            why.contains("no primitive action named repos.erase"),
            "{why}"
        );
    }

    #[test]
    fn a_flow_asking_for_the_ceiling_of_any_source_reads_the_ceiling_and_says_so() {
        // (parameter, ceiling, what the note calls the rows, seeds ceiling + 1 rows)
        let cases: [(&str, usize, &str, &str); 3] = [
            (
                "run_rows",
                RUN_ROWS,
                "runs",
                "INSERT INTO workflows (workflow_id, definition_id, definition_version, issue_id,
                    project_id, correlation_id, status, stage_index, generation, dry_run, params,
                    graph, accepted, outputs, created_at, updated_at)
                 SELECT 'wf-seed-' || i, 'adl.plan', 1, 'D' || i, 'proj-1', 'c-' || i,
                    'completed', 0, 0, 0, '{}', '[]', '{}', '{}',
                    '2026-12-18T00:00:00Z', '2026-12-18T00:00:00Z' FROM n",
            ),
            (
                "note_rows",
                NOTE_ROWS,
                "thread notes",
                "INSERT INTO orc_messages (message_id, channel, direction, project_id, kind, body,
                    state, created_at)
                 SELECT 'm-' || i, 'thread:t-1', 'in', 'proj-1', 'note', '{\"text\":\"note\"}',
                    'sent', '2026-12-18T00:00:00Z' FROM n",
            ),
            (
                "link_rows",
                LINK_ROWS,
                "linked issues",
                "INSERT INTO issue_links (thread_id, project_id, issue_ref, blocked_by_project_id,
                    state, created_at, updated_at)
                 SELECT 't-' || i, 'proj-1', 'I-' || i, 'proj-2', 'open',
                    '2026-12-18T00:00:00Z', '2026-12-18T00:00:00Z' FROM n",
            ),
        ];
        for (param, ceiling, what, seed) in cases {
            let dir = tempfile::tempdir().unwrap();
            let wfs = open_wfs(&dir);
            wfs.tx(|tx| {
                tx.execute(
                    &format!(
                        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1) {seed}"
                    ),
                    [i64::try_from(ceiling + 1).unwrap()],
                )?;
                Ok(())
            })
            .unwrap();
            // A flow asking for more is refused when it loads.
            let text = edited(|f| f["stages"][1]["params"][param] = json!(ceiling));
            let id = start(&wfs, &text, json!({"question": OVERVIEW_QUESTION}));
            let row = finish(&wfs, &id);
            let notes = row.outputs["read"]["notes"].to_string();
            assert!(
                notes.contains(&format!("Searched the newest {ceiling} {what} only.")),
                "{param}: {notes}"
            );
        }
    }

    #[test]
    fn the_run_records_the_trigger_checked_not_the_one_in_its_input() {
        let dir = tempfile::tempdir().unwrap();
        let wfs = open_wfs(&dir);
        let id = start(
            &wfs,
            SAMPLE,
            json!({"question": "Is it done?", "trigger": "project-added"}),
        );
        let row = finish(&wfs, &id);
        assert_eq!(row.params["input"]["trigger"], "person-request");
        assert_eq!(row.params["input"]["flow_version"], "3.1.4");
    }

    #[test]
    fn an_earlier_status_run_under_any_id_is_left_out_of_every_read() {
        for own in OWN_IDS {
            let c = scratch_db();
            // Two runs of the same issue: the older would be a replaced run, the newer a run
            // to report, and both have an event.
            c.execute_batch(&format!(
                "INSERT INTO workflows (workflow_id, definition_id, issue_id, project_id, status, stage_index, escalation, updated_at) VALUES ('wf-s1','{own}','status-x','p1','failed',4,NULL,'2026-12-17T10:00:00Z');
                 INSERT INTO workflows (workflow_id, definition_id, issue_id, project_id, status, stage_index, escalation, updated_at) VALUES ('wf-s2','{own}','status-x','p1','completed',4,NULL,'2026-12-18T10:00:00Z');"
            ))
            .unwrap();
            for id in ["wf-s1", "wf-s2"] {
                c.execute(
                    "INSERT INTO outbox (event_type, payload, created_at) VALUES ('WORKFLOW.STAGE.COMPLETED', ?1, '2026-12-18T10:00:00Z')",
                    [json!({"projectId": "p1", "workflowId": id}).to_string()],
                )
                .unwrap();
            }
            let ctx = GatherCtx {
                run_id: "wf-now",
                project_id: "p1",
                tokens: &[],
                rows: GatherParams::CEILINGS,
            };
            let (replaced, notes) = replaced_runs(&c, &ctx).unwrap();
            assert!(
                replaced.is_empty() && notes.is_empty(),
                "{own}: {replaced:?}"
            );
            let runs = gather_runs(&c, &ctx).unwrap();
            assert!(runs.sources.is_empty(), "{own}: {:?}", runs.sources);
            let events = gather_events(&c, &ctx).unwrap();
            assert!(events.sources.is_empty(), "{own}: {:?}", events.sources);
        }
    }

    /// #967 review, item 1: a run is a status run by what it is (a step of its graph is a
    /// `status.*` action or a status step), whatever id its flow has.
    #[test]
    fn a_status_run_under_any_flow_id_is_left_out_of_every_read() {
        let action = json!([{"kind": "action", "stage_id": "ask", "action": "status.classify",
                             "params": {}}]);
        let local = json!([{"kind": "local", "stage_id": "gather", "op": "status_gather"}]);
        for graph in [action, local] {
            let c = scratch_db();
            for (id, status, at) in [
                ("wf-s1", "failed", "2026-12-17T10:00:00Z"),
                ("wf-s2", "completed", "2026-12-18T10:00:00Z"),
            ] {
                c.execute(
                    "INSERT INTO workflows (workflow_id, definition_id, issue_id, project_id,
                        status, stage_index, escalation, updated_at, graph)
                     VALUES (?1, 'sample.status.ask', 'status-x', 'p1', ?2, 1, NULL, ?3, ?4)",
                    params![id, status, at, graph.to_string()],
                )
                .unwrap();
                c.execute(
                    "INSERT INTO outbox (event_type, payload, created_at) VALUES ('WORKFLOW.STAGE.COMPLETED', ?1, ?2)",
                    params![json!({"projectId": "p1", "workflowId": id}).to_string(), at],
                )
                .unwrap();
            }
            // A run of another kind stays a source.
            c.execute(
                "INSERT INTO workflows (workflow_id, definition_id, issue_id, project_id, status,
                    stage_index, escalation, updated_at, graph)
                 VALUES ('wf-real', 'adl.feature', 'D1', 'p1', 'running', 1, NULL,
                    '2026-12-18T09:00:00Z',
                    '[{\"kind\":\"action\",\"stage_id\":\"find\",\"action\":\"repos.find\"}]')",
                [],
            )
            .unwrap();
            let ctx = GatherCtx {
                run_id: "wf-now",
                project_id: "p1",
                tokens: &[],
                rows: GatherParams::CEILINGS,
            };
            let (replaced, notes) = replaced_runs(&c, &ctx).unwrap();
            assert!(replaced.is_empty() && notes.is_empty(), "{replaced:?}");
            let runs = gather_runs(&c, &ctx).unwrap();
            assert_eq!(runs.sources.len(), 1, "{:?}", runs.sources);
            let events = gather_events(&c, &ctx).unwrap();
            assert!(events.sources.is_empty(), "{:?}", events.sources);
        }
    }

    #[test]
    fn task_rows_is_the_number_of_cards_read() {
        let c = scratch_db();
        for i in 0..3 {
            c.execute(
                "INSERT INTO tasks VALUES (?1,'decision','wf-1','D1','p1','Pick db','','pending',NULL,1,'2026-12-18T00:00:00Z')",
                [format!("t-{i}")],
            )
            .unwrap();
        }
        let ctx = GatherCtx {
            run_id: "wf-now",
            project_id: "p1",
            tokens: &[],
            rows: GatherParams {
                task_rows: 1,
                ..GatherParams::CEILINGS
            },
        };
        let read = gather_tasks(&c, &ctx).unwrap();
        assert_eq!(read.sources.len(), 1);
        assert_eq!(
            read.truncated.as_deref(),
            Some("Searched the newest 1 cards and decisions only.")
        );
    }

    #[test]
    fn the_overview_status_check_returns_sourced_claims_without_posting_to_chat() {
        let dir = tempfile::tempdir().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let mut cfg = WorkflowsConfig::new(
            dir.path().to_path_buf(),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        cfg.ports.chat = Arc::new(CountingChat(calls.clone()));
        let wfs = Workflows::open(cfg, null_sink()).unwrap();
        wfs.tx(|tx| {
            ev(
                "WORKFLOW.STAGE.COMPLETED",
                json!({"projectId": "proj-1", "workflowId": "wf-real", "state": "completed"}),
            )
            .tag("projectId", "proj-1")
            .tag("workflowId", "wf-real")
            .emit(tx)?;
            Ok(())
        })
        .unwrap();

        let out = wfs
            .workflow_status_answer(json!({"project_id": "proj-1"}), "local:desktop")
            .unwrap();

        assert_eq!(out["status"].as_str(), Some("completed"), "{out}");
        assert_eq!(out["project_id"].as_str(), Some("proj-1"));
        assert_eq!(out["computed_check_ok"].as_bool(), Some(true), "{out}");
        let claims = out["claims"].as_array().expect("claims");
        let run = claims
            .iter()
            .find(|c| c["entity_key"] == "run:wf-real")
            .unwrap_or_else(|| panic!("run claim missing: {out}"));
        // Every line carries the source it was read from in this run.
        assert_eq!(
            run["source_link"].as_str(),
            Some("tamma://workflow/wf-real?cursor=1"),
            "{run}"
        );
        assert!(!run["source_id"].as_str().unwrap_or_default().is_empty());
        assert!(out["sources_checked"]
            .as_array()
            .is_some_and(|s| !s.is_empty()));
        assert!(out["stale_items"].is_array());
        assert!(out["answered_at"].as_str().is_some());

        // It is a real status-answer run, it never asks the model, and the chat is untouched.
        let wf_id = out["workflow_id"].as_str().unwrap().to_owned();
        let row = wfs
            .read(|c| crate::engine::load_workflow(c, &wf_id))
            .unwrap();
        assert_eq!(row.definition_id, DEFINITION_ID);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let chat: i64 = wfs
            .read(|c| Ok(c.query_row("SELECT COUNT(*) FROM orc_messages", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(chat, 0);
    }

    /// An Overview check of a project where nothing changed since the last check stores
    /// nothing, no run and no event, and gives that check's answer again. A change in what the
    /// check reads starts a new run.
    #[test]
    fn an_unchanged_overview_status_check_stores_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let wfs = Workflows::open(
            WorkflowsConfig::new(
                dir.path().to_path_buf(),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            ),
            null_sink(),
        )
        .unwrap();
        let stage = |wf: &str| {
            wfs.tx(|tx| {
                ev(
                    "WORKFLOW.STAGE.COMPLETED",
                    json!({"projectId": "proj-1", "workflowId": wf, "state": "completed"}),
                )
                .tag("projectId", "proj-1")
                .tag("workflowId", wf)
                .emit(tx)?;
                Ok(())
            })
            .unwrap();
        };
        let stored = || -> (i64, i64) {
            wfs.read(|c| {
                Ok((
                    c.query_row("SELECT COUNT(*) FROM workflows", [], |r| r.get(0))?,
                    c.query_row("SELECT COUNT(*) FROM outbox", [], |r| r.get(0))?,
                ))
            })
            .unwrap()
        };
        let check = || {
            wfs.workflow_status_answer(json!({"project_id": "proj-1"}), "local:desktop")
                .unwrap()
        };
        stage("wf-real");
        let first = check();
        assert_eq!(first["unchanged"], false, "{first}");
        let after_first = stored();

        for _ in 0..3 {
            let again = check();
            assert_eq!(stored(), after_first, "an unchanged check stored something");
            assert_eq!(again["unchanged"], true, "{again}");
            assert_eq!(again["workflow_id"], first["workflow_id"]);
            assert_eq!(again["claims"], first["claims"]);
            assert_eq!(again["stale_items"], first["stale_items"]);
        }

        // An Orchestrator turn records its prompt's sizes: the check does not read them, so
        // each turn would otherwise make the next check a new run.
        wfs.tx(|tx| {
            ev(
                crate::orc::subthreads::PROMPT_SIZED,
                json!({"projectId": "proj-1", "orcId": "orc-1", "totalChars": 10, "sections": []}),
            )
            .tag("projectId", "proj-1")
            .tag("orcId", "orc-1")
            .emit(tx)?;
            Ok(())
        })
        .unwrap();
        let after_sizes = check();
        assert_eq!(after_sizes["unchanged"], true, "{after_sizes}");
        assert_eq!(stored(), (after_first.0, after_first.1 + 1));

        // Something the check reads changed: a new run answers.
        stage("wf-other");
        let changed = check();
        assert_eq!(changed["unchanged"], false, "{changed}");
        assert_ne!(changed["workflow_id"], first["workflow_id"]);
        assert_eq!(stored().0, after_first.0 + 1);
        assert!(changed["claims"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["entity_key"] == "run:wf-other"));
    }

    #[test]
    fn an_unfinished_overview_status_check_is_an_error_not_an_empty_answer() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = WorkflowsConfig::new(
            dir.path().to_path_buf(),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        let faults = cfg.faults.clone();
        let wfs = Workflows::open(cfg, null_sink()).unwrap();
        faults.arm("workflow.stage.after_commit", 1);
        let err = wfs
            .workflow_status_answer(json!({"project_id": "proj-1"}), "local:desktop")
            .unwrap_err();
        assert_eq!(
            err.data.as_ref().and_then(|d| d["code"].as_str()),
            Some(STATUS_INCOMPLETE_CODE)
        );
        // The run it started is named, so the person can open it.
        assert!(err
            .data
            .as_ref()
            .and_then(|d| d["workflow_id"].as_str())
            .is_some_and(|id| !id.is_empty()));
    }

    #[test]
    fn the_overview_status_check_needs_a_project() {
        let dir = tempfile::tempdir().unwrap();
        let wfs = Workflows::open(
            WorkflowsConfig::new(
                dir.path().to_path_buf(),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            ),
            null_sink(),
        )
        .unwrap();
        for raw in [
            json!({}),
            json!({"project_id": ""}),
            json!({"project_id": "a\nb"}),
        ] {
            let err = wfs
                .workflow_status_answer(raw.clone(), "local:desktop")
                .unwrap_err();
            assert!(err.message.contains("project_id"), "{raw}: {}", err.message);
        }
    }

    #[test]
    fn orc_chat_routes_status_questions_to_status_answer_without_calling_llm() {
        let dir = tempfile::tempdir().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let mut cfg = WorkflowsConfig::new(
            dir.path().to_path_buf(),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        cfg.ports.chat = Arc::new(CountingChat(calls.clone()));
        let wfs = Workflows::open(cfg, null_sink()).unwrap();

        let res = wfs
            .orc_chat(
                json!({
                    "project_id": "proj-1",
                    "text": "What's waiting on me?",
                    "command_id": "cmd-status-1"
                }),
                "user:owner",
            )
            .unwrap();

        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "LLM must not answer status questions directly"
        );
        assert_eq!(res["definition_id"].as_str(), Some(DEFINITION_ID));
        let reply = res["reply"].as_str().unwrap_or_default().to_owned();
        assert!(
            reply.contains("Not found in "),
            "reply: {reply}; res: {res}"
        );
    }

    #[test]
    fn requests_and_code_questions_that_mention_status_are_not_status_questions() {
        for non_q in [
            "Make the project status panel collapsible",
            "Change the status of the badge to green",
            "Show what's next in the sidebar",
            "What is the status code returned by foo()?",
            "Is this function complete?",
            "Are the unit tests running in CI on every push?",
            "Can you rename 'project status' to 'Overview'?",
            "The overview pane shows the project status twice and the subway map overlaps the tree when the window is narrow, and I want to refactor it so that each section owns its own scroll area",
        ] {
            assert!(!is_status_question(non_q), "expected non-status: {non_q}");
        }
        for q in [
            "Is CI green?",
            "How's D15 going?",
            "Why did the run fail?",
            "Did the build finish?",
            "Where is the PR for D14 at?",
            "Is it done?",
            "Is anything running?",
            "ما حالة D15؟",
            "ما التالي في المشروع؟",
            "What’s waiting on me?",
        ] {
            assert!(is_status_question(q), "expected status question: {q}");
        }
    }

    #[test]
    fn subject_tokens_skip_short_words_and_match_whole_words() {
        let c = classify_question("Is the PR for D15 merged?");
        assert!(
            c.subject_tokens.contains(&"d15".to_owned()),
            "{:?}",
            c.subject_tokens
        );
        assert!(
            !c.subject_tokens.contains(&"pr".to_owned()),
            "{:?}",
            c.subject_tokens
        );
        assert!(c.sources_to_read.contains(&LiveSourceKind::PullRequests));
        // "project" does not contain the word "pr"; "ci" is not a word inside "decision".
        let c = classify_question("Any open decisions on the project?");
        assert!(
            !c.sources_to_read.contains(&LiveSourceKind::PullRequests)
                || c.subject_tokens.is_empty()
        );
        assert!(matches_subject(&["d15".to_owned()], "story D15 ready"));
        assert!(!matches_subject(&["d15".to_owned()], "story D150 ready"));
        assert_eq!(
            classify_question("What's waiting on me?").focus,
            Some(ClaimBucket::Waiting)
        );
    }

    fn scratch_db() -> rusqlite::Connection {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE tasks (task_id TEXT, kind TEXT, workflow_id TEXT, issue_id TEXT, project_id TEXT,
                title TEXT, summary TEXT, state TEXT, resolved_by TEXT, revision INTEGER, updated_at TEXT);
             CREATE TABLE workflows (workflow_id TEXT, definition_id TEXT, issue_id TEXT, project_id TEXT,
                status TEXT, stage_index INTEGER, escalation TEXT, updated_at TEXT,
                graph TEXT NOT NULL DEFAULT '[]');
             CREATE TABLE outbox (id INTEGER PRIMARY KEY, event_type TEXT, payload TEXT, created_at TEXT);",
        )
        .unwrap();
        c
    }

    #[test]
    fn a_second_status_question_still_sees_the_project_events() {
        let c = scratch_db();
        c.execute(
            "INSERT INTO workflows (workflow_id, definition_id, issue_id, project_id, status, stage_index, escalation, updated_at) VALUES ('wf-real','adl.feature','D15-1','p1','running',2,NULL,'2026-12-18T09:00:00Z')",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO outbox (event_type, payload, created_at) VALUES ('WORKFLOW.STAGE.COMPLETED', ?1, '2026-12-18T09:00:00Z')",
            [json!({"projectId": "p1", "workflowId": "wf-real"}).to_string()],
        )
        .unwrap();
        // Earlier status-answer runs: many events, newer than the real one.
        for i in 0..5 {
            let id = format!("wf-status-{i}");
            c.execute(
                "INSERT INTO workflows (workflow_id, definition_id, issue_id, project_id, status, stage_index, escalation, updated_at) VALUES (?1,'status-answer','status-x','p1','completed',4,NULL,'2026-12-18T10:00:00Z')",
                [&id],
            )
            .unwrap();
            for _ in 0..(EVENT_ROWS / 4) {
                c.execute(
                    "INSERT INTO outbox (event_type, payload, created_at) VALUES ('WORKFLOW.STAGE.COMPLETED', ?1, '2026-12-18T10:00:00Z')",
                    [json!({"projectId": "p1", "workflowId": id}).to_string()],
                )
                .unwrap();
            }
        }
        let ctx = GatherCtx {
            run_id: "wf-now",
            project_id: "p1",
            tokens: &[],
            rows: GatherParams::CEILINGS,
        };
        let read = gather_events(&c, &ctx).unwrap();
        assert_eq!(read.sources.len(), 1, "{:?}", read.sources);
        assert_eq!(read.sources[0].entity_key, "run:wf-real");
        assert!(read.truncated.is_none());
    }

    #[test]
    fn an_old_pending_decision_is_read_before_newer_closed_cards() {
        let c = scratch_db();
        c.execute(
            "INSERT INTO tasks VALUES ('t-old','decision','wf-1','D14-1','p1','Pick a model','', 'pending',NULL,1,'2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        for i in 0..(TASK_ROWS + 20) {
            c.execute(
                "INSERT INTO tasks VALUES (?1,'decision','wf-1','D14-1','p1','Closed','', 'resolved','owner',1,'2026-12-18T00:00:00Z')",
                [format!("t-{i}")],
            )
            .unwrap();
        }
        let ctx = GatherCtx {
            run_id: "wf-now",
            project_id: "p1",
            tokens: &[],
            rows: GatherParams::CEILINGS,
        };
        let read = gather_tasks(&c, &ctx).unwrap();
        let old = read
            .sources
            .iter()
            .find(|s| s.source_id == "task:t-old")
            .expect("pending card read");
        assert_eq!(old.waiting_on.as_deref(), Some("You"));
        assert_eq!(
            read.truncated.as_deref(),
            Some(format!("Searched the newest {TASK_ROWS} cards and decisions only.").as_str())
        );
    }

    #[test]
    fn runs_keep_the_newest_per_issue_and_say_what_a_wait_is_on() {
        let c = scratch_db();
        c.execute_batch(
            "INSERT INTO workflows (workflow_id, definition_id, issue_id, project_id, status, stage_index, escalation, updated_at) VALUES ('wf-old','adl.feature','D1','p1','failed',1,NULL,'2026-12-17T00:00:00Z');
             INSERT INTO workflows (workflow_id, definition_id, issue_id, project_id, status, stage_index, escalation, updated_at) VALUES ('wf-new','adl.feature','D1','p1','waiting',2,NULL,'2026-12-18T00:00:00Z');
             INSERT INTO workflows (workflow_id, definition_id, issue_id, project_id, status, stage_index, escalation, updated_at) VALUES ('wf-card','adl.feature','D2','p1','waiting',2,NULL,'2026-12-18T00:00:00Z');
             INSERT INTO tasks VALUES ('t1','decision','wf-card','D2','p1','Approve plan','','pending',NULL,1,'2026-12-18T00:00:00Z');",
        )
        .unwrap();
        let ctx = GatherCtx {
            run_id: "wf-now",
            project_id: "p1",
            tokens: &[],
            rows: GatherParams::CEILINGS,
        };
        let read = gather_runs(&c, &ctx).unwrap();
        let ids: Vec<_> = read.sources.iter().map(|s| s.source_id.as_str()).collect();
        assert!(!ids.contains(&"run:wf-old"), "{ids:?}");
        let new = read
            .sources
            .iter()
            .find(|s| s.source_id == "run:wf-new")
            .unwrap();
        assert!(new
            .waiting_on
            .as_deref()
            .unwrap()
            .starts_with("the run itself"));
        let card = read
            .sources
            .iter()
            .find(|s| s.source_id == "run:wf-card")
            .unwrap();
        assert_eq!(card.waiting_on.as_deref(), Some("You"));
    }

    #[test]
    fn an_unreadable_source_is_reported_and_never_asks_the_person() {
        let dir = tempfile::tempdir().unwrap();
        let wfs = Workflows::open(
            WorkflowsConfig::new(
                dir.path().to_path_buf(),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            ),
            null_sink(),
        )
        .unwrap();
        wfs.tx(|tx| {
            tx.execute_batch("DROP TABLE issue_links")?;
            Ok(())
        })
        .unwrap();
        let res = wfs
            .orc_chat(
                json!({"project_id": "proj-1", "text": "What's the status of PR #9?", "command_id": "cmd-1"}),
                "user:owner",
            )
            .unwrap();
        let reply = res["reply"].as_str().unwrap();
        assert!(
            reply.contains(&format!("Could not read: {LOCAL_LINKS_LABEL}")),
            "{reply}"
        );
        assert!(reply.contains("not fetched live"), "{reply}");
        let wf_id = res["workflow_id"].as_str().unwrap().to_owned();
        let row = wfs
            .read(|c| crate::engine::load_workflow(c, &wf_id))
            .unwrap();
        assert_eq!(row.status, "completed");
        let tasks: i64 = wfs
            .read(|c| Ok(c.query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(tasks, 0);
    }

    #[test]
    fn the_answer_shows_what_was_asked_and_files_unknown_states_under_other() {
        let src = |id: &str, state: &str| GatheredSource {
            source_id: id.into(),
            read_in_run_id: "wf".into(),
            entity_key: format!("run:{id}"),
            kind: LiveSourceKind::WorkflowRuns,
            tier: SourceTier::Live,
            seq: 1,
            recorded_at: "2026-12-18T00:00:00Z".into(),
            state: state.into(),
            title: format!("title {id}"),
            summary: String::new(),
            waiting_on: None,
            link: format!("tamma://workflow/{id}"),
            target: None,
        };
        let sources = vec![
            src("a", "completed"),
            src("b", "waiting"),
            src("c", "cancelled"),
            src("d", "recorded"),
        ];
        let mut r = reconcile_sources(&sources, vec!["workflow runs".into()]);
        assert!(
            r.claims.iter().all(|c| c.entity_key != "run:c"),
            "cancelled work is left out"
        );
        let all = render_answer(&r, "status?", &AnswerParams::CEILINGS);
        assert!(
            all.contains("**Other activity**") && all.contains("title d"),
            "{all}"
        );
        assert!(all.contains("[waiting on: not recorded]"), "{all}");
        r.focus = Some(ClaimBucket::Waiting);
        let waiting = render_answer(&r, "What's waiting on me?", &AnswerParams::CEILINGS);
        assert!(
            waiting.contains("title b") && !waiting.contains("title a"),
            "{waiting}"
        );
    }

    #[test]
    fn reviewer_routing_probes() {
        for q in [
            "Is the build green?",
            "Where are we?",
            "Any updates?",
            "Which tasks are blocked?",
            "Who is the PR waiting on?",
            "Did the agent finish?",
            "What happened to the run?",
            "What are the agents doing?",
            "What's next?",
            "What's next for D15?",
            "What's done so far?",
            "What is running now?",
            "Is the PR merged into the release branch?",
            "Has D15 been merged yet?",
            "Is D15 still waiting?",
            "ما حالة المشروع؟",
            "هل تم دمج الطلب؟",
            "ماذا بعد في المشروع؟",
            "أين وصلنا؟",
        ] {
            assert!(is_status_question(q), "expected status question: {q}");
        }
        for non_q in [
            "What is running on port 8080?",
            "What's next.js?",
            "What's done by git rebase?",
            "Is the workflow engine running on a separate thread?",
            "Is it done in rust?",
            "Why did the build fail on windows only, and can you fix it",
            "Why did the run fail? Please fix it",
            "هل تمتلك ذاكرة؟",
            "هل تمانع؟",
            "ماذا بعد؟ أريد أن أضيف ميزة",
            "هل تم؟",
            "Look up run 1 for me.",
            "Tell me about the plan.",
        ] {
            assert!(!is_status_question(non_q), "expected non-status: {non_q}");
        }
    }

    #[test]
    fn arabic_status_words_make_a_broad_question() {
        let c = classify_question("ما حالة المشروع؟");
        assert!(c.subject_tokens.is_empty(), "{:?}", c.subject_tokens);
        let c = classify_question("ما حالة D15؟");
        assert_eq!(c.subject_tokens, vec!["d15".to_owned()]);
    }

    #[test]
    fn focus_follows_broad_questions_only() {
        // A subject is shown whatever its state.
        let c = classify_question("Is D15 still waiting?");
        assert_eq!(c.focus, None);
        let c = classify_question("Why did the run fail?");
        assert!(c.subject_tokens.is_empty(), "{:?}", c.subject_tokens);
        assert_eq!(c.focus, Some(ClaimBucket::Waiting));
        assert!(c.failed_only);
        assert_eq!(
            classify_question("Which tasks are blocked?").focus,
            Some(ClaimBucket::Waiting)
        );
    }

    fn live(id: &str, key: &str, kind: LiveSourceKind, state: &str, at: &str) -> GatheredSource {
        GatheredSource {
            source_id: id.into(),
            read_in_run_id: "wf".into(),
            entity_key: key.into(),
            kind,
            tier: SourceTier::Live,
            seq: 1,
            recorded_at: at.into(),
            state: state.into(),
            title: format!("title {id}"),
            summary: String::new(),
            waiting_on: None,
            link: format!("tamma://workflow/{id}"),
            target: None,
        }
    }

    #[test]
    fn a_newer_event_moves_the_run_state_but_keeps_its_title_and_wait() {
        let mut row = live(
            "run:wf-9",
            "run:wf-9",
            LiveSourceKind::WorkflowRuns,
            "waiting",
            // Stored with milliseconds: later than the event below as time, earlier as text.
            "2026-12-18T09:00:00.500Z",
        );
        row.title = "D15-1 (adl.feature)".into();
        row.waiting_on = Some("You".into());
        let mut ev = live(
            "event:7",
            "run:wf-9",
            LiveSourceKind::EventStore,
            "failed",
            "2026-12-18T09:00:01Z",
        );
        ev.seq = 7;
        ev.title = "wf-9".into();
        let rec = reconcile_sources(&[row.clone(), ev], vec!["workflow runs".into()]);
        let claim = &rec.claims[0];
        assert_eq!(claim.source_id, "event:7");
        assert_eq!(claim.state, "failed");
        assert!(
            claim.statement.starts_with("D15-1 (adl.feature) — failed"),
            "{}",
            claim.statement
        );
        assert_eq!(claim.waiting_on.as_deref(), Some("You"));

        // An older event (as parsed time) loses to the row even if it sorts later as text.
        let mut old = live(
            "event:8",
            "run:wf-9",
            LiveSourceKind::EventStore,
            "running",
            "2026-12-18T09:00:00Z",
        );
        old.seq = 8;
        let rec = reconcile_sources(&[row, old], vec!["workflow runs".into()]);
        assert_eq!(rec.claims[0].source_id, "run:wf-9");
    }

    #[test]
    fn events_never_bring_back_a_replaced_run() {
        let c = scratch_db();
        c.execute_batch(
            "INSERT INTO workflows (workflow_id, definition_id, issue_id, project_id, status, stage_index, escalation, updated_at) VALUES ('wf-old','adl.feature','D1','p1','failed',1,NULL,'2026-12-17T00:00:00Z');
             INSERT INTO workflows (workflow_id, definition_id, issue_id, project_id, status, stage_index, escalation, updated_at) VALUES ('wf-new','adl.feature','D1','p1','running',2,NULL,'2026-12-18T00:00:00Z');
             INSERT INTO workflows (workflow_id, definition_id, issue_id, project_id, status, stage_index, escalation, updated_at) VALUES ('wf-plan','adl.plan','D1','p1','completed',3,NULL,'2026-12-16T00:00:00Z');",
        )
        .unwrap();
        let ctx = GatherCtx {
            run_id: "wf-now",
            project_id: "p1",
            tokens: &[],
            rows: GatherParams::CEILINGS,
        };
        let read = gather_runs(&c, &ctx).unwrap();
        assert_eq!(read.superseded, vec!["wf-old".to_owned()]);
        // Another flow on the same issue is kept.
        assert!(read.sources.iter().any(|s| s.source_id == "run:wf-plan"));
    }

    #[test]
    fn a_turn_that_read_no_source_never_says_nothing_is_waiting() {
        let mut r = reconcile_sources(&[], Vec::new());
        r.focus = Some(ClaimBucket::Waiting);
        r.sources_unread = vec!["workflow runs".into()];
        let out = render_answer(&r, "What's waiting on me?", &AnswerParams::CEILINGS);
        assert!(
            out.starts_with("Could not read this project's records"),
            "{out}"
        );
        assert!(!out.contains("Nothing is waiting"), "{out}");
        assert!(out.contains("Could not read: workflow runs."), "{out}");
    }

    #[test]
    fn a_broad_failure_question_lists_failed_work_only() {
        let sources = vec![
            live(
                "a",
                "run:a",
                LiveSourceKind::WorkflowRuns,
                "failed",
                "2026-12-18T00:00:00Z",
            ),
            live(
                "b",
                "run:b",
                LiveSourceKind::WorkflowRuns,
                "waiting",
                "2026-12-18T00:00:00Z",
            ),
            live(
                "c",
                "run:c",
                LiveSourceKind::WorkflowRuns,
                "completed",
                "2026-12-18T00:00:00Z",
            ),
        ];
        let mut r = reconcile_sources(&sources, vec!["workflow runs".into()]);
        r.focus = Some(ClaimBucket::Waiting);
        r.failed_only = true;
        let out = render_answer(&r, "Why did the run fail?", &AnswerParams::CEILINGS);
        assert!(out.contains("title a"), "{out}");
        assert!(
            !out.contains("title b") && !out.contains("title c"),
            "{out}"
        );
    }

    #[test]
    fn round3_routing_probes() {
        for q in [
            "What's the status please?",
            "Any updates please?",
            "ما الحالة من فضلك؟",
            "Is it done?",
            "Did it finish?",
            "What happened to the run?",
            "Is the review red?",
            "Is the deploy green?",
            "Is the build complete?",
            "How's D15 going?",
            "How is the plan going?",
            "Where is the PR for D14 at?",
            "What is the status of PR #855?",
            "Is anything running?",
            "Why did it fail?",
            "Who is waiting on me?",
            "What's blocked for D15?",
            "ما حالة المشروع؟",
            "ما التالي في المشروع؟",
            "ما حالة D15؟",
        ] {
            assert!(is_status_question(q), "expected status question: {q}");
        }
        for non_q in [
            // "it" only as the whole subject.
            "Is it possible to make the test pass?",
            "Is there a way to make it fail?",
            "What does it do when the request is blocked?",
            "Is it possible to get this done?",
            "Which test does it fail?",
            "What is it doing?",
            "Is it done by design?",
            // Direct phrases need an end or the work.
            "Is anything running on port 8080?",
            "Why did it fail to compile in rust?",
            "Why did it stop at line 40 in gdb?",
            "What's waiting on the mutex in this code?",
            "Who is waiting on this future?",
            "What's blocked in tokio when I call block_on?",
            "What is the status of async fn in traits?",
            "What's the status quo here?",
            "Where is the config file at?",
            "Where is the login button at?",
            "How's the parser going to handle utf-8?",
            // Compound nouns are not the work.
            "What happened to the run button?",
            "Is the review button red?",
            "Is the deploy button green?",
            "Is the build script complete?",
            "Is the run command complete?",
            // "please" with a request.
            "Please tell me the status",
            "What's the status? Please fix it",
            // Arabic imperatives and code nouns.
            "اكتب دالة تعيد ما حالة المستخدم",
            "اشرح لي ما حالة المتغير",
            "احذف الملف ثم ما الحالة؟",
            "غير لون الزر. ما الحالة؟",
            "غيّر لون الزر. ما الحالة؟",
            "ما التالي في تسلسل فيبوناتشي؟",
            "ما حالة المتغير في الدالة؟",
            "ما التالي؟",
        ] {
            assert!(!is_status_question(non_q), "expected non-status: {non_q}");
        }
    }

    fn scratch_db_with_links() -> rusqlite::Connection {
        let c = scratch_db();
        c.execute_batch(
            "CREATE TABLE issue_links (thread_id TEXT, project_id TEXT, issue_ref TEXT,
                blocked_by_project_id TEXT, blocked_by_issue_ref TEXT, pr TEXT, state TEXT,
                updated_at TEXT);",
        )
        .unwrap();
        c
    }

    fn ctx_all<'a>() -> GatherCtx<'a> {
        GatherCtx {
            run_id: "wf-now",
            project_id: "p1",
            tokens: &[],
            rows: GatherParams::CEILINGS,
        }
    }

    #[test]
    fn a_pending_card_is_never_lost_to_another_card_on_its_issue() {
        let c = scratch_db();
        c.execute_batch(
            "INSERT INTO tasks VALUES ('t-pick','decision','wf-1','D1','p1','Pick db','','pending',NULL,1,'2026-12-01T00:00:00Z');
             INSERT INTO tasks VALUES ('t-done','decision','wf-1','D1','p1','Name it','','resolved','owner',1,'2026-12-18T00:00:00Z');
             INSERT INTO tasks VALUES ('t-a','decision','wf-2','D2','p1','Approve plan A','','pending',NULL,1,'2026-12-18T00:00:00Z');
             INSERT INTO tasks VALUES ('t-b','decision','wf-2','D2','p1','Approve plan B','','pending',NULL,1,'2026-12-18T00:00:00Z');",
        )
        .unwrap();
        let read = gather_tasks(&c, &ctx_all()).unwrap();
        let rec = reconcile_sources(&read.sources, vec!["decision board".into()]);
        let waiting: Vec<&str> = rec
            .claims
            .iter()
            .filter(|c| c.bucket == ClaimBucket::Waiting)
            .map(|c| c.statement.as_str())
            .collect();
        assert!(
            waiting.iter().any(|s| s.starts_with("Pick db")),
            "{waiting:?}"
        );
        assert!(
            waiting.iter().any(|s| s.starts_with("Approve plan A")),
            "{waiting:?}"
        );
        assert!(
            waiting.iter().any(|s| s.starts_with("Approve plan B")),
            "{waiting:?}"
        );
        assert!(rec
            .claims
            .iter()
            .any(|c| c.bucket == ClaimBucket::Done && c.statement.starts_with("Name it")));
    }

    #[test]
    fn a_replaced_run_is_said_and_a_cancelled_retry_keeps_the_failure() {
        let c = scratch_db();
        c.execute_batch(
            "INSERT INTO workflows (workflow_id, definition_id, issue_id, project_id, status, stage_index, escalation, updated_at) VALUES ('wf-old','adl.feature','D1','p1','failed',1,NULL,'2026-12-17T00:00:00Z');
             INSERT INTO workflows (workflow_id, definition_id, issue_id, project_id, status, stage_index, escalation, updated_at) VALUES ('wf-new','adl.feature','D1','p1','running',2,NULL,'2026-12-18T00:00:00Z');
             INSERT INTO workflows (workflow_id, definition_id, issue_id, project_id, status, stage_index, escalation, updated_at) VALUES ('wf-9old','adl.feature','D9','p1','failed',1,NULL,'2026-12-17T00:00:00Z');
             INSERT INTO workflows (workflow_id, definition_id, issue_id, project_id, status, stage_index, escalation, updated_at) VALUES ('wf-9new','adl.feature','D9','p1','cancelled',2,NULL,'2026-12-18T00:00:00Z');",
        )
        .unwrap();
        let read = gather_runs(&c, &ctx_all()).unwrap();
        assert_eq!(read.superseded, vec!["wf-old".to_owned()]);
        assert!(
            read.notes
                .iter()
                .any(|n| n.contains("wf-old") && n.contains("replaced by wf-new")),
            "{:?}",
            read.notes
        );
        let class = classify_question("Why did the run fail?");
        let mut rec = reconcile_sources(&read.sources, vec!["workflow runs".into()]);
        rec.focus = class.focus;
        rec.failed_only = class.failed_only;
        rec.notes = read.notes;
        let out = render_answer(&rec, "Why did the run fail?", &AnswerParams::CEILINGS);
        assert!(out.contains("D9 (adl.feature) — failed"), "{out}");
        assert!(!out.contains("Nothing has failed"), "{out}");
        assert!(out.contains("replaced by wf-new"), "{out}");
    }

    #[test]
    fn a_run_replaced_past_the_row_limit_stays_replaced() {
        let c = scratch_db();
        c.execute(
            "INSERT INTO workflows (workflow_id, definition_id, issue_id, project_id, status, stage_index, escalation, updated_at) VALUES ('wf-old','adl.feature','D1','p1','failed',1,NULL,'2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        for i in 0..RUN_ROWS {
            c.execute(
                "INSERT INTO workflows (workflow_id, definition_id, issue_id, project_id, status, stage_index, escalation, updated_at) VALUES (?1,'adl.feature',?2,'p1','completed',1,NULL,'2026-06-01T00:00:00Z')",
                [format!("wf-{i}"), format!("X{i}")],
            )
            .unwrap();
        }
        c.execute(
            "INSERT INTO workflows (workflow_id, definition_id, issue_id, project_id, status, stage_index, escalation, updated_at) VALUES ('wf-new','adl.feature','D1','p1','running',1,NULL,'2026-12-18T00:00:00Z')",
            [],
        )
        .unwrap();
        let read = gather_runs(&c, &ctx_all()).unwrap();
        assert!(read.superseded.contains(&"wf-old".to_owned()));
        assert!(read.truncated.is_some());
    }

    #[test]
    fn a_failed_link_shows_for_a_failure_question() {
        let c = scratch_db_with_links();
        c.execute(
            "INSERT INTO issue_links VALUES ('th-1','p1','ISSUE-7','',NULL,'https://github.com/o/r/pull/7','FAILED','2026-12-18T00:00:00Z')",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO issue_links VALUES ('th-2','p1','ISSUE-8','',NULL,NULL,'failed','2026-12-18T00:00:00Z')",
            [],
        )
        .unwrap();
        let read = gather_issue_links(&c, &ctx_all()).unwrap();
        let mut rec = reconcile_sources(&read.sources, vec![LOCAL_LINKS_LABEL.into()]);
        rec.focus = Some(ClaimBucket::Waiting);
        rec.failed_only = true;
        let out = render_answer(&rec, "Why did the run fail?", &AnswerParams::CEILINGS);
        assert!(out.contains("ISSUE-8 — failed"), "{out}");
        // A state stored in another case is still read as failed.
        let upper = GatheredSource {
            state: "FAILED".into(),
            ..read.sources[0].clone()
        };
        let mut rec = reconcile_sources(&[upper], vec![LOCAL_LINKS_LABEL.into()]);
        rec.focus = Some(ClaimBucket::Waiting);
        rec.failed_only = true;
        let out = render_answer(&rec, "Why did the run fail?", &AnswerParams::CEILINGS);
        assert!(out.contains("— FAILED"), "{out}");
    }

    #[test]
    fn at_the_same_time_the_run_row_beats_its_event() {
        let mut row = live(
            "run:wf-9",
            "run:wf-9",
            LiveSourceKind::WorkflowRuns,
            "waiting",
            "2026-12-18T09:00:00Z",
        );
        row.seq = 1;
        let mut ev = live(
            "event:99",
            "run:wf-9",
            LiveSourceKind::EventStore,
            "running",
            "2026-12-18T09:00:00.000Z",
        );
        ev.seq = 99;
        let rec = reconcile_sources(&[ev, row], vec!["workflow runs".into()]);
        assert_eq!(rec.claims[0].source_id, "run:wf-9");
    }

    #[test]
    fn round5_routing_probes() {
        for q in [
            "How's D15 going?",
            "how is the project going?",
            "Is D15 merged to main?",
            "Is D15 merged into the release branch?",
            "What's waiting on me?",
            "Is D15 running?",
            "Is anything running?",
            "ما حالة \u{200F}المشروع\u{200F}؟",
            "ما حالة D15؟",
        ] {
            assert!(is_status_question(q), "should route: {q}");
        }
        for q in [
            "how is the project going to work?",
            "how is the build going to run?",
            "how's the agent going to work?",
            "how is the agent going to plan the work?",
            "what is the build running on?",
            "what is ci running?",
            "what's the pipeline running?",
            "ما حالة الطلب؟",
            "هل انتهى الطلب؟",
        ] {
            assert!(!is_status_question(q), "should not route: {q}");
        }
    }

    #[test]
    fn round4_routing_probes() {
        for q in [
            "What's the status of the project?",
            "is the project done?",
            "how is the project going?",
            "any blockers?",
            "what's pending?",
            "what's left?",
            "what needs my attention?",
            "are we done?",
            "status?",
            "what's new?",
            "Is the pull request merged?",
            "Did we decide model-routing?",
            "Did we decide on flow-catalog?",
            "Is ISSUE-7 done?",
            "Is D15-26 done?",
            "ما التالي للمشروع؟",
            "ما الحالة؟",
            "ما الحالة من فضلك؟",
            "هل انتهى المشروع؟",
            "أين وصلنا في المشروع؟",
            "ما حالة D15؟",
            "هل تم دمج الطلب؟",
        ] {
            assert!(is_status_question(q), "expected status question: {q}");
        }
        for non_q in [
            // Arabic phrases need the end, fillers or the work after them.
            "ما هي الحالة الاجتماعية؟",
            "ما الحالة الافتراضية للمكون؟",
            "ما هي الحالة الافتراضية للـ state في React؟",
            "هل انتهى التحميل؟",
            "هل انتهى الفيلم؟",
            "هل انتهى الوقت؟",
            "هل انتهت صلاحية التوكن؟",
            "ماذا ينتظر الجيل القادم؟",
            "وين وصلنا في الدرس؟",
            "أين وصلنا في الكتاب؟",
            "ما حالة الإصدار 3 من بايثون؟",
            "ما هي الحالة المطلوبة للصفحة؟",
            // English guards run before the Arabic path.
            "ما الحالة؟ can you fix it",
            "ما حالة D15؟ implement it",
            "ما الحالة؟ please add a test",
            "ما الحالة status code function()",
            "ما الحالة؟ fix the login bug",
            // Letters with digits are not ids.
            "what's running on s3?",
            "is the build green on x86?",
            "is the build done on m1?",
            "why did the build fail on s3?",
            "is anything running on k8s?",
            "who is waiting on h100?",
            "is i18n done?",
            // "request" alone, and "what's new in …".
            "is the request done?",
            "did the request fail?",
            "what is the request doing?",
            "what's new in the release?",
            "what's new in this release?",
            "what's new in the build?",
            // Decisions with a clause or a thing in a thing.
            "did we decide to use rust?",
            "did we decide on a color for the button?",
            // "broken" is not a state asked about.
            "Is the build broken?",
        ] {
            assert!(!is_status_question(non_q), "expected non-status: {non_q}");
        }
    }

    #[test]
    fn card_states_are_read_in_any_case() {
        let c = scratch_db();
        c.execute_batch(
            "INSERT INTO tasks VALUES ('t-1','decision','wf-1','D1','p1','Pick db','','Pending',NULL,1,'2026-12-01T00:00:00Z');
             INSERT INTO workflows (workflow_id, definition_id, issue_id, project_id, status, stage_index, escalation, updated_at) VALUES ('wf-1','adl.feature','D1','p1','waiting',2,NULL,'2026-12-18T00:00:00Z');",
        )
        .unwrap();
        let read = gather_tasks(&c, &ctx_all()).unwrap();
        assert_eq!(read.sources[0].waiting_on.as_deref(), Some("You"));
        assert_eq!(read.sources[0].state, "pending");
        let runs = gather_runs(&c, &ctx_all()).unwrap();
        assert_eq!(runs.sources[0].waiting_on.as_deref(), Some("You"));
    }
}
