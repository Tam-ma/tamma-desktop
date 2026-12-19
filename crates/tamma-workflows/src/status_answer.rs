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
//! 5. `fix-stale` (`orchestrator` bookkeeping): flag every stale PR body/doc/label via
//!    `STATUS.STALE.FLAGGED` and persist structured follow-up items in run outputs.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::engine::{StageDef, Step, WorkflowDefinition, WorkflowRow};
use crate::error::Result;
use crate::events::ev;
use crate::orc::{record_message, OrcMessage};
use crate::repo_hygiene::LocalOp;
use crate::service::{receipt_lookup, receipt_store};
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
pub const STALE_FLAGGED_EVENT: &str = "STATUS.STALE.FLAGGED";
pub const ANSWERED_EVENT: &str = "STATUS.ANSWERED";
/// Maximum gather retries when the deterministic claim-source check finds unsourced claims.
pub const MAX_GATHER_LOOPS: u32 = 3;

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
}

/// Classification output from step 1 (`classify`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusClassification {
    pub question: String,
    pub subject_tokens: Vec<String>,
    pub sources_to_read: Vec<LiveSourceKind>,
    /// The one part of the answer the question asks for ("what's waiting on me?" → Waiting),
    /// or every part when `None`.
    #[serde(default)]
    pub focus: Option<ClaimBucket>,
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
    }
}

/// Longest message (in words) still read as a status question: a long message is a request
/// that may mention status, not a question about it.
const MAX_STATUS_QUESTION_WORDS: usize = 24;

/// Orchestrator flow-selection rule: returns `true` for status-shaped questions asked by a
/// person so they ALWAYS route to `status-answer` rather than a direct LLM reply.
///
/// Deliberately narrow: the message must be short and shaped like a question (a question mark
/// or an interrogative opening), must not open with a request ("make", "change", "can you"),
/// and must not be about the product's own status UI or code ("status code", "status panel").
/// A miss falls through to the Orchestrator's normal turn, which costs less than hijacking a
/// request.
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

    // Arabic status questions (the app ships an Arabic locale).
    if [
        "ما الحالة",
        "ما حالة",
        "ما هي حالة",
        "وين وصلنا",
        "أين وصلنا",
        "اين وصلنا",
        "ماذا ينتظر",
        "ما الذي ينتظر",
        "ما المنتظر",
        "هل انتهى",
        "هل انتهت",
        "هل تم",
        "ماذا بعد",
        "ما التالي",
    ]
    .iter()
    .any(|p| lower.contains(p))
    {
        return true;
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

    let interrogative = [
        "what",
        "who",
        "where",
        "why",
        "how",
        "when",
        "which",
        "is ",
        "are ",
        "has ",
        "have ",
        "did ",
        "does ",
        "do ",
        "was ",
        "were ",
        "any ",
        "anything ",
        "status",
    ]
    .iter()
    .any(|w| lower.starts_with(w));
    if !(interrogative || lower.ends_with('?')) {
        return false;
    }

    // Explicit status-shaped patterns from D15-26.
    let direct_phrases = [
        "what's waiting",
        "whats waiting",
        "what is waiting",
        "who is waiting",
        "waiting on me",
        "waiting on us",
        "blocked on me",
        "what's blocked",
        "what is blocked",
        "did we decide",
        "have we decided",
        "was it decided",
        "has it been decided",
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
        "what's the status",
        "whats the status",
        "what is the status",
        "status of ",
        "status update",
        "project status",
        "where are we on",
        "where do we stand",
        "what's done",
        "whats done",
        "what is done",
        "what's next",
        "whats next",
        "what is next",
        "what comes next",
        "any open decisions",
        "any pending decisions",
        "any pending approvals",
        "are the plans waiting",
        "is anything running",
        "what's running",
        "what is running",
    ];
    if direct_phrases.iter().any(|p| lower.contains(p)) {
        return true;
    }
    // "How's D15 going?", "how is the PR going?"
    if (lower.starts_with("how's ") || lower.starts_with("hows ") || lower.starts_with("how is "))
        && (lower.contains(" going") || lower.contains(" coming along"))
    {
        return true;
    }
    // "Where is the PR for D14 at?"
    if lower.starts_with("where is ") && (lower.ends_with(" at?") || lower.ends_with(" at")) {
        return true;
    }

    // Pattern: "is <work item> done/finished/merged/decided/running/blocked/waiting?" Only
    // about the work: a run, a story, a PR, a decision… ("is this function complete?" is not).
    let starts_status_q = lower.starts_with("is ")
        || lower.starts_with("are ")
        || lower.starts_with("has ")
        || lower.starts_with("have ")
        || lower.starts_with("did ")
        || lower.starts_with("was ")
        || lower.starts_with("were ");
    let asks_state = [
        "done",
        "finished",
        "merged",
        "decided",
        "approved",
        "landed",
        "blocked",
        "waiting",
        "stopped",
        "paused",
        "running",
        "in progress",
        "still open",
        "ready to merge",
        "complete",
        "completed",
        "shipped",
        "released",
    ]
    .iter()
    .any(|kw| contains_word(&lower, kw));
    let about_work = [
        "it",
        "run",
        "runs",
        "build",
        "ci",
        "pr",
        "prs",
        "pull request",
        "story",
        "stories",
        "task",
        "tasks",
        "epic",
        "issue",
        "ticket",
        "workflow",
        "plan",
        "spec",
        "design",
        "decision",
        "review",
        "release",
        "deploy",
        "deployment",
        "sprint",
        "job",
        "pipeline",
        "branch",
        "feature",
        "migration",
        "everything",
        "anything",
        "work",
    ]
    .iter()
    .any(|w| contains_word(&lower, w))
        || has_work_ref(&lower);

    starts_status_q && asks_state && about_work
}

/// A story/epic id (`d15`, `d15-26`) or an issue/PR number (`#855`).
fn has_work_ref(lower: &str) -> bool {
    lower
        .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '#')
        .any(|tok| {
            let tok = tok.trim_matches('-');
            (tok.starts_with('#') && tok.len() > 1 && tok[1..].chars().all(|c| c.is_ascii_digit()))
                || (tok.len() > 1
                    && tok.starts_with(|c: char| c.is_ascii_alphabetic())
                    && tok
                        .chars()
                        .skip(1)
                        .take_while(|c| c.is_ascii_digit())
                        .count()
                        > 0
                    && tok.chars().filter(|c| c.is_ascii_alphabetic()).count() <= 2)
        })
}

fn contains_word(haystack: &str, needle: &str) -> bool {
    let mut start = 0;
    while let Some(idx) = haystack[start..].find(needle) {
        let abs = start + idx;
        let before_ok = abs == 0
            || !haystack[..abs]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_');
        let after = abs + needle.len();
        let after_ok = after == haystack.len()
            || !haystack[after..]
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric() || c == '_');
        if before_ok && after_ok {
            return true;
        }
        // Step past this match's first character (not byte), so non-ASCII text stays on a
        // character boundary.
        start = abs + haystack[abs..].chars().next().map_or(1, char::len_utf8);
    }
    false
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

    let focus = if [
        "waiting",
        "blocked on me",
        "pending decisions",
        "pending approvals",
        "open decisions",
        "ينتظر",
        "المنتظر",
    ]
    .iter()
    .any(|p| lower.contains(p))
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
    }
}

/// Step 3 (`reconcile`): pure deterministic reconciliation.
///
/// Precedence rules:
/// 1. Live source (`SourceTier::Live`) ALWAYS wins over static docs / PR bodies (`SourceTier::DocOrPrBody`).
/// 2. Within the same tier, newest event wins (`seq` descending, then `recorded_at` descending).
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
                .then_with(|| b.recorded_at.cmp(&a.recorded_at))
                .then_with(|| b.seq.cmp(&a.seq))
                .then_with(|| a.source_id.cmp(&b.source_id))
        });

        let winner = group[0];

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
                    });
                }
            }
        }

        // Cancelled or superseded work is not status: it is left out, not filed as next.
        let Some(bucket) = state_to_bucket(&winner.state) else {
            continue;
        };
        let statement = if winner.summary.is_empty() {
            format!("{} — {}", winner.title, winner.state)
        } else {
            format!("{} — {} ({})", winner.title, winner.state, winner.summary)
        };
        claims.push(StatusClaim {
            bucket,
            entity_key,
            statement,
            waiting_on: if bucket == ClaimBucket::Waiting {
                winner
                    .waiting_on
                    .clone()
                    .or_else(|| Some("not recorded".into()))
            } else {
                None
            },
            source_id: winner.source_id.clone(),
            source_link: winner.link.clone(),
        });
    }

    ReconciledStatus {
        claims,
        stale_items,
        sources_checked,
        sources_unread: Vec::new(),
        notes: Vec::new(),
        focus: None,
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

/// Most claims listed per section; the rest are counted, not dropped silently.
const MAX_CLAIMS_PER_SECTION: usize = 12;
/// Longest single claim line, after redaction.
const MAX_CLAIM_CHARS: usize = 300;

fn clean(text: &str) -> String {
    tamma_core::redact::strip_control_and_bidi(&tamma_core::redact::sanitize(
        &text.replace('\n', " "),
        MAX_CLAIM_CHARS,
    ))
}

/// Render the main-chat status answer with explicit Done / Waiting / What's next / Stale sections
/// and full source links on every single claim. Never guesses when unknown.
pub fn render_answer(reconciled: &ReconciledStatus, question: &str) -> String {
    let wanted = |b: ClaimBucket| reconciled.focus.is_none_or(|f| f == b);
    let pick = |b: ClaimBucket| -> Vec<&StatusClaim> {
        if !wanted(b) {
            return Vec::new();
        }
        reconciled.claims.iter().filter(|c| c.bucket == b).collect()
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
        let checked = if reconciled.sources_checked.is_empty() {
            "live project sources".to_owned()
        } else {
            reconciled.sources_checked.join(", ")
        };
        let what = match reconciled.focus {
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
        for c in claims.iter().take(MAX_CLAIMS_PER_SECTION) {
            if waiting {
                let who = c.waiting_on.as_deref().unwrap_or("not recorded");
                out.push_str(&format!(
                    "- {} [waiting on: {}] (source: {})\n",
                    clean(&c.statement),
                    clean(who),
                    c.source_link
                ));
            } else {
                out.push_str(&format!(
                    "- {} (source: {})\n",
                    clean(&c.statement),
                    c.source_link
                ));
            }
        }
        if claims.len() > MAX_CLAIMS_PER_SECTION {
            out.push_str(&format!(
                "- …and {} more\n",
                claims.len() - MAX_CLAIMS_PER_SECTION
            ));
        }
    };
    section("Done", &done, false);
    section("Waiting", &waiting, true);
    section("Next", &next, false);
    section("Other activity", &other, false);
    if !reconciled.stale_items.is_empty() {
        out.push_str("\n**Stale docs / PR bodies flagged**\n");
        for s in reconciled.stale_items.iter().take(MAX_CLAIMS_PER_SECTION) {
            out.push_str(&format!(
                "- {} — live source {} shows `{}` (stale: {})\n",
                s.stale_link,
                s.live_link,
                clean(&s.live_state),
                clean(&s.stale_claim)
            ));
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
/// Rows read per source. Filters run in SQL first, so the limit only cuts genuinely older rows,
/// and a cut is said in the answer.
const TASK_ROWS: usize = 200;
const RUN_ROWS: usize = 200;
const EVENT_ROWS: usize = 300;
const NOTE_ROWS: usize = 50;
const LINK_ROWS: usize = 100;

struct GatherCtx<'a> {
    run_id: &'a str,
    project_id: &'a str,
    tokens: &'a [String],
}

/// What one source read gave: its records, and a note when the read hit its row limit.
struct SourceRead {
    sources: Vec<GatheredSource>,
    truncated: Option<String>,
}

fn truncation_note(rows: usize, limit: usize, what: &str) -> Option<String> {
    (rows >= limit).then(|| format!("Searched the newest {limit} {what} only."))
}

/// Decisions, approvals and other cards (`tasks`): every pending card first, then the newest.
fn gather_tasks(c: &rusqlite::Connection, ctx: &GatherCtx<'_>) -> Result<SourceRead> {
    let mut stmt = c.prepare(
        "SELECT task_id, kind, workflow_id, issue_id, title, summary, state, resolved_by, revision, updated_at
         FROM tasks WHERE project_id = ?1
         ORDER BY CASE WHEN state = 'pending' THEN 0 ELSE 1 END, updated_at DESC LIMIT ?2",
    )?;
    let rows = stmt
        .query_map(params![ctx.project_id, TASK_ROWS as i64], |r| {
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
    let truncated = truncation_note(rows.len(), TASK_ROWS, "cards and decisions");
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
        let norm_state = match state.as_str() {
            "resolved" => "decided",
            other => other,
        };
        out.push(GatheredSource {
            source_id: format!("task:{task_id}"),
            read_in_run_id: ctx.run_id.to_owned(),
            entity_key: if !issue_id.is_empty() {
                format!("decision:{issue_id}")
            } else {
                format!("task:{task_id}")
            },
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
            // A pending card is answered by a person in this project.
            waiting_on: (norm_state == "pending").then(|| "You".into()),
            link: desktop_link(Some(&task_wf_id), None),
        });
    }
    Ok(SourceRead {
        sources: out,
        truncated,
    })
}

/// Workflow runs: the newest run per issue only (a retried issue's old failed run is history),
/// never a status-answer run.
fn gather_runs(c: &rusqlite::Connection, ctx: &GatherCtx<'_>) -> Result<SourceRead> {
    let pending_cards: BTreeSet<String> = {
        let mut q = c.prepare(
            "SELECT DISTINCT workflow_id FROM tasks WHERE project_id = ?1 AND state = 'pending'",
        )?;
        let ids = q
            .query_map([ctx.project_id], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<_, _>>()?;
        ids
    };
    let mut stmt = c.prepare(
        "SELECT workflow_id, definition_id, issue_id, status, stage_index, escalation, updated_at
         FROM workflows WHERE project_id = ?1 AND workflow_id != ?2 AND definition_id != ?3
         ORDER BY updated_at DESC, workflow_id DESC LIMIT ?4",
    )?;
    let rows = stmt
        .query_map(
            params![ctx.project_id, ctx.run_id, DEFINITION_ID, RUN_ROWS as i64],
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
    let truncated = truncation_note(rows.len(), RUN_ROWS, "runs");
    let mut seen_issues = BTreeSet::new();
    let mut out = Vec::new();
    for (wf_id, def_id, issue_id, status, stage_idx, escalation, updated_at) in rows {
        // Rows are newest first: a later row for the same issue was replaced.
        if !issue_id.is_empty() && !seen_issues.insert(issue_id.clone()) {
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
        });
    }
    Ok(SourceRead {
        sources: out,
        truncated,
    })
}

/// The event store: this project's events, minus chat traffic and status-answer runs (their
/// own events would otherwise fill the window). A run's events share its `run:` key, so the run
/// row and its newest event reconcile into one claim.
fn gather_events(c: &rusqlite::Connection, ctx: &GatherCtx<'_>) -> Result<SourceRead> {
    let mut stmt = c.prepare(
        "SELECT o.id, o.event_type, o.payload, o.created_at FROM outbox o
         WHERE (json_extract(o.payload, '$.projectId') = ?1
                OR json_extract(o.payload, '$.project_id') = ?1)
           AND o.event_type NOT LIKE 'ORC.MESSAGE.%'
           AND o.event_type NOT LIKE 'STATUS.%'
           AND COALESCE(json_extract(o.payload, '$.workflowId'),
                        json_extract(o.payload, '$.workflow_id'), '') NOT IN
               (SELECT workflow_id FROM workflows WHERE project_id = ?1 AND definition_id = ?2)
         ORDER BY o.id DESC LIMIT ?3",
    )?;
    let rows = stmt
        .query_map(
            params![ctx.project_id, DEFINITION_ID, EVENT_ROWS as i64],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        )?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let truncated = truncation_note(rows.len(), EVENT_ROWS, "events");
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
        });
    }
    Ok(SourceRead {
        sources: out,
        truncated,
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
        .query_map(params![ctx.project_id, NOTE_ROWS as i64], |r| {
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
    let truncated = truncation_note(rows.len(), NOTE_ROWS, "thread notes");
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
        });
    }
    Ok(SourceRead {
        sources: out,
        truncated,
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
        .query_map(params![ctx.project_id, LINK_ROWS as i64], |r| {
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
    let truncated = truncation_note(rows.len(), LINK_ROWS, "linked issues");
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
        let link = pr_url.map_or_else(|| desktop_link(None, None), str::to_owned);
        let norm_state = match state.as_str() {
            "done" => "done",
            "needs_you" | "failed" => "waiting",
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
            waiting_on: (norm_state == "waiting").then(|| "You".into()),
            link,
        });
    }
    Ok(SourceRead {
        sources: out,
        truncated,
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
        match op {
            LocalOp::StatusClassify => self.status_classify(wf),
            LocalOp::StatusGather => self.status_gather(wf),
            LocalOp::StatusReconcile => self.status_reconcile(wf),
            LocalOp::StatusAnswer => self.status_answer_step(wf, stage_id),
            LocalOp::StatusFixStale => self.status_fix_stale(wf),
            _ => unreachable!("non-status LocalOp dispatched to run_status_answer"),
        }
    }

    fn status_classify(&self, wf: &WorkflowRow) -> Result<Step> {
        let question = input_param(wf, "question")
            .as_str()
            .or_else(|| input_param(wf, "brief").as_str())
            .or_else(|| input_param(wf, "title").as_str())
            .unwrap_or("What is the current status?");
        let classification = classify_question(question);
        Ok(Step::Done {
            capture: Some(json!({"owner_role": "orchestrator", "stage": "classify"})),
            document_id: None,
            output: Some(serde_json::to_value(classification)?),
        })
    }

    fn status_gather(&self, wf: &WorkflowRow) -> Result<Step> {
        let classification: StatusClassification = wf
            .outputs
            .get("classify")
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
        let ctx = GatherCtx {
            run_id: &run_id,
            project_id: &wf.project_id,
            tokens: &classification.subject_tokens,
        };

        let mut gathered: Vec<GatheredSource> = Vec::new();
        // Labels of the sources actually read, and of those that could not be.
        let mut checked: Vec<String> = Vec::new();
        let mut unread: Vec<String> = Vec::new();
        let mut notes: Vec<String> = Vec::new();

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
                    gathered.push(src);
                }
            }
        }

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
        checked.sort();
        checked.dedup();
        unread.sort();
        unread.dedup();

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
            })),
        })
    }

    fn status_reconcile(&self, wf: &WorkflowRow) -> Result<Step> {
        let gather_out = wf.outputs.get("gather").cloned().unwrap_or(Value::Null);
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

        // Test-only hook: inject an unverified draft claim on loop 1 so contract tests
        // can verify that the deterministic claim-source check catches it and loops back to gather.
        let loop_num = gather_out.get("loop").and_then(Value::as_u64).unwrap_or(1);
        #[cfg(test)]
        if loop_num == 1 {
            if let Ok(extra) = serde_json::from_value::<StatusClaim>(
                input_param(wf, "inject_unsourced_claim_on_first_pass").clone(),
            ) {
                reconciled.claims.push(extra);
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

    fn status_answer_step(&self, wf: &WorkflowRow, _stage_id: &str) -> Result<Step> {
        let gather_out = wf.outputs.get("gather").cloned().unwrap_or(Value::Null);
        let gathered: Vec<GatheredSource> = gather_out
            .get("sources")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let loop_num = gather_out.get("loop").and_then(Value::as_u64).unwrap_or(1) as u32;
        let mut reconciled: ReconciledStatus = wf
            .outputs
            .get("reconcile")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or(ReconciledStatus {
                claims: Vec::new(),
                stale_items: Vec::new(),
                sources_checked: Vec::new(),
                sources_unread: Vec::new(),
                notes: Vec::new(),
                focus: None,
            });

        // Deterministic computed done check (NOT model-judged).
        let check = verify_claims_backed_by_gather(&wf.workflow_id, &reconciled.claims, &gathered);
        if !check.ok && loop_num < MAX_GATHER_LOOPS {
            // Loop back to stage 1 (`gather`) to re-read live sources.
            let gather_index = wf
                .graph
                .iter()
                .position(|s| s.id() == "gather")
                .unwrap_or(1);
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
        let reply = render_answer(&reconciled, question);
        let final_check =
            verify_claims_backed_by_gather(&wf.workflow_id, &reconciled.claims, &gathered);

        self.tx(|tx| {
            ev(
                ANSWERED_EVENT,
                json!({
                    "projectId": wf.project_id,
                    "workflowId": wf.workflow_id,
                    "claims": reconciled.claims.len(),
                    "staleCount": reconciled.stale_items.len(),
                    "gatherLoops": loop_num,
                    "computedCheckOk": final_check.ok,
                }),
            )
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
                "computed_check": final_check,
                "gather_loops": loop_num,
            })),
        })
    }

    fn status_fix_stale(&self, wf: &WorkflowRow) -> Result<Step> {
        let stale_items: Vec<StaleSourceFinding> = wf
            .outputs
            .get("answer")
            .and_then(|v| v.get("stale_items"))
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();

        if !stale_items.is_empty() {
            self.tx(|tx| {
                for item in &stale_items {
                    ev(
                        STALE_FLAGGED_EVENT,
                        json!({
                            "projectId": wf.project_id,
                            "workflowId": wf.workflow_id,
                            "entityKey": item.entity_key,
                            "staleSourceId": item.stale_source_id,
                            "staleLink": item.stale_link,
                            "liveSourceId": item.live_source_id,
                            "liveLink": item.live_link,
                            "liveState": item.live_state,
                            "suggestedAction": item.suggested_action,
                        }),
                    )
                    .tag("projectId", &wf.project_id)
                    .tag("workflowId", &wf.workflow_id)
                    .emit(tx)?;
                }
                Ok(())
            })?;
        }

        Ok(Step::Done {
            capture: Some(json!({
                "owner_role": "orchestrator",
                "bookkeeping": true,
                "flagged": stale_items.len(),
            })),
            document_id: None,
            output: Some(json!({
                "flagged_count": stale_items.len(),
                "follow_ups": stale_items,
            })),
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
        let reply = match wf.outputs.get("answer").and_then(|v| v["reply"].as_str()) {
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
        let stale_count = wf
            .outputs
            .get("fix-stale")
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

            let response = json!({
                "message_id": message_id,
                "reply_id": reply_id,
                "reply": reply,
                "workflow_id": workflow_id,
                "definition_id": DEFINITION_ID,
                "stale_flagged": stale_count,
                "replayed": false,
            });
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
                },
                StatusClaim {
                    bucket: ClaimBucket::Waiting,
                    entity_key: "e3".into(),
                    statement: "Guessed claim".into(),
                    waiting_on: Some("You".into()),
                    source_id: "hallucinated".into(),
                    source_link: "https://example.invalid".into(),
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
            "status?",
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
                status TEXT, stage_index INTEGER, escalation TEXT, updated_at TEXT);
             CREATE TABLE outbox (id INTEGER PRIMARY KEY, event_type TEXT, payload TEXT, created_at TEXT);",
        )
        .unwrap();
        c
    }

    #[test]
    fn a_second_status_question_still_sees_the_project_events() {
        let c = scratch_db();
        c.execute(
            "INSERT INTO workflows VALUES ('wf-real','adl.feature','D15-1','p1','running',2,NULL,'2026-12-18T09:00:00Z')",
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
                "INSERT INTO workflows VALUES (?1,'status-answer','status-x','p1','completed',4,NULL,'2026-12-18T10:00:00Z')",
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
            "INSERT INTO workflows VALUES ('wf-old','adl.feature','D1','p1','failed',1,NULL,'2026-12-17T00:00:00Z');
             INSERT INTO workflows VALUES ('wf-new','adl.feature','D1','p1','waiting',2,NULL,'2026-12-18T00:00:00Z');
             INSERT INTO workflows VALUES ('wf-card','adl.feature','D2','p1','waiting',2,NULL,'2026-12-18T00:00:00Z');
             INSERT INTO tasks VALUES ('t1','decision','wf-card','D2','p1','Approve plan','','pending',NULL,1,'2026-12-18T00:00:00Z');",
        )
        .unwrap();
        let ctx = GatherCtx {
            run_id: "wf-now",
            project_id: "p1",
            tokens: &[],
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
        let all = render_answer(&r, "status?");
        assert!(
            all.contains("**Other activity**") && all.contains("title d"),
            "{all}"
        );
        assert!(all.contains("[waiting on: not recorded]"), "{all}");
        r.focus = Some(ClaimBucket::Waiting);
        let waiting = render_answer(&r, "What's waiting on me?");
        assert!(
            waiting.contains("title b") && !waiting.contains("title a"),
            "{waiting}"
        );
    }
}
