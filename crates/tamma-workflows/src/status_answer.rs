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
use crate::service::{new_id, receipt_lookup, receipt_store};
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

/// Orchestrator flow-selection rule: returns `true` for status-shaped questions asked by a
/// person so they ALWAYS route to `status-answer` rather than a direct LLM reply.
pub fn is_status_question(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    // Never hijack explicit code/work imperatives.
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
    ] {
        if lower.starts_with(imperative) {
            return false;
        }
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
    ];
    if direct_phrases.iter().any(|p| lower.contains(p)) {
        return true;
    }

    // Pattern: "is <X> done/finished/merged/decided/running/blocked/waiting?"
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
    ]
    .iter()
    .any(|kw| contains_word(&lower, kw));

    starts_status_q && asks_state
}

fn contains_word(haystack: &str, needle: &str) -> bool {
    let mut start = 0;
    while let Some(idx) = haystack[start..].find(needle) {
        let abs = start + idx;
        let before_ok = abs == 0
            || !haystack[..abs]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        let after = abs + needle.len();
        let after_ok = after == haystack.len()
            || !haystack[after..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        if before_ok && after_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

/// Step 1 (`classify`): determine subject tokens and which live sources bear on the question.
pub fn classify_question(question: &str) -> StatusClassification {
    let lower = question.to_ascii_lowercase();
    let stop: BTreeSet<&str> = [
        "is", "are", "was", "were", "has", "have", "did", "do", "does", "what", "whats", "who",
        "why", "where", "when", "the", "a", "an", "on", "me", "us", "we", "it", "of", "for", "to",
        "in", "at", "by", "done", "status", "waiting", "decided", "decide", "stop", "stopped",
        "next", "still", "any", "open", "pending", "run", "workflow", "plans", "plan", "project",
    ]
    .into_iter()
    .collect();

    let mut subject_tokens = Vec::new();
    for raw in lower.split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_' && c != '#')
    {
        let tok = raw.trim_matches(|c: char| c == '-' || c == '_');
        if tok.len() >= 2 && !stop.contains(tok) && !subject_tokens.iter().any(|t| t == tok) {
            subject_tokens.push(tok.to_owned());
        }
    }

    // Always include the core live truth sources; prioritize specific ones mentioned.
    let mut sources = BTreeSet::new();
    sources.insert(LiveSourceKind::EventStore);
    sources.insert(LiveSourceKind::DecisionBoard);
    sources.insert(LiveSourceKind::WorkflowRuns);
    sources.insert(LiveSourceKind::Approvals);
    if lower.contains("pr")
        || lower.contains("pull")
        || lower.contains("ci")
        || lower.contains("merge")
        || lower.contains('#')
    {
        sources.insert(LiveSourceKind::PullRequests);
    }
    if lower.contains("thread")
        || lower.contains("chat")
        || lower.contains("message")
        || lower.contains("agent")
    {
        sources.insert(LiveSourceKind::ThreadHistory);
    }
    if lower.contains("issue")
        || lower.contains("story")
        || lower.contains("epic")
        || lower.contains("ticket")
        || lower.contains("d1")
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
        group.sort_by(|a, b| {
            b.tier
                .cmp(&a.tier)
                .then_with(|| b.seq.cmp(&a.seq))
                .then_with(|| b.recorded_at.cmp(&a.recorded_at))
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

        let bucket = state_to_bucket(&winner.state);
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
                winner.waiting_on.clone().or_else(|| Some("person".into()))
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

fn state_to_bucket(state: &str) -> ClaimBucket {
    match state.trim().to_ascii_lowercase().as_str() {
        "done" | "completed" | "decided" | "approved" | "resolved" | "merged"
        | "dry_run_completed" => ClaimBucket::Done,
        "waiting"
        | "pending"
        | "escalated"
        | "blocked"
        | "failed"
        | "awaiting_approval"
        | "awaiting_owner_approval" => ClaimBucket::Waiting,
        _ => ClaimBucket::Next,
    }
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

/// Render the main-chat status answer with explicit Done / Waiting / What's next / Stale sections
/// and full source links on every single claim. Never guesses when unknown.
pub fn render_answer(reconciled: &ReconciledStatus, question: &str) -> String {
    let done: Vec<&StatusClaim> = reconciled
        .claims
        .iter()
        .filter(|c| c.bucket == ClaimBucket::Done)
        .collect();
    let waiting: Vec<&StatusClaim> = reconciled
        .claims
        .iter()
        .filter(|c| c.bucket == ClaimBucket::Waiting)
        .collect();
    let next: Vec<&StatusClaim> = reconciled
        .claims
        .iter()
        .filter(|c| c.bucket == ClaimBucket::Next)
        .collect();

    if done.is_empty() && waiting.is_empty() && next.is_empty() {
        let checked = if reconciled.sources_checked.is_empty() {
            "live project sources".to_owned()
        } else {
            reconciled.sources_checked.join(", ")
        };
        return format!(
            "Not found in {checked} for \"{question}\". No matching live events, decisions, runs, or tasks were recorded in this project."
        );
    }

    let mut out = String::new();
    out.push_str("**Live status**\n");

    if !done.is_empty() {
        out.push_str("\n**Done**\n");
        for c in &done {
            out.push_str(&format!("- {} (source: {})\n", c.statement, c.source_link));
        }
    }
    if !waiting.is_empty() {
        out.push_str("\n**Waiting**\n");
        for c in &waiting {
            let who = c.waiting_on.as_deref().unwrap_or("person");
            out.push_str(&format!(
                "- {} [waiting on: {}] (source: {})\n",
                c.statement, who, c.source_link
            ));
        }
    }
    if !next.is_empty() {
        out.push_str("\n**Next**\n");
        for c in &next {
            out.push_str(&format!("- {} (source: {})\n", c.statement, c.source_link));
        }
    }
    if !reconciled.stale_items.is_empty() {
        out.push_str("\n**Stale docs / PR bodies flagged**\n");
        for s in &reconciled.stale_items {
            out.push_str(&format!(
                "- {} — live source {} shows `{}` (stale: {})\n",
                s.stale_link, s.live_link, s.live_state, s.stale_claim
            ));
        }
    }
    out.trim_end().to_owned()
}

fn matches_subject(tokens: &[String], text: &str) -> bool {
    if tokens.is_empty() {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    tokens.iter().any(|t| lower.contains(t))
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
        let project_id = wf.project_id.clone();

        let mut gathered: Vec<GatheredSource> = Vec::new();
        let mut checked: Vec<String> = classification
            .sources_to_read
            .iter()
            .map(|k| k.label().to_owned())
            .collect();

        // Allow callers/tests to inject external snapshots (e.g. PR bodies / Lawh board snapshots
        // fetched by read-only tools in this turn) via params.external_sources.
        if let Some(ext) = Some(input_param(wf, "external_sources")).and_then(Value::as_array) {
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

        // Read all live SQLite sources in one consistent read transaction.
        let db_sources = self.read(|c| {
            let mut out = Vec::new();

            // 1. Live decisions & approvals (`tasks` table).
            if classification
                .sources_to_read
                .contains(&LiveSourceKind::DecisionBoard)
                || classification
                    .sources_to_read
                    .contains(&LiveSourceKind::Approvals)
            {
                let mut stmt = c.prepare(
                    "SELECT task_id, kind, workflow_id, issue_id, title, summary, state, resolved_by, revision, updated_at
                     FROM tasks WHERE project_id = ?1 ORDER BY updated_at DESC LIMIT 50",
                )?;
                let rows = stmt.query_map([&project_id], |r| {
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
                })?;
                for row in rows {
                    let (task_id, kind, task_wf_id, issue_id, title, summary, state, resolved_by, rev, updated_at) = row?;
                    let combined = format!("{task_id} {issue_id} {title} {summary}");
                    if !matches_subject(&classification.subject_tokens, &combined) {
                        continue;
                    }
                    let norm_state = match state.as_str() {
                        "resolved" => "decided",
                        "pending" => "pending",
                        other => other,
                    };
                    out.push(GatheredSource {
                        source_id: format!("task:{task_id}"),
                        read_in_run_id: run_id.clone(),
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
                        waiting_on: (norm_state == "pending").then(|| "You".into()),
                        link: desktop_link(Some(&task_wf_id), None),
                    });
                }
            }

            // 2. Workflow runs & bookmarks (excluding this status-answer run itself).
            if classification
                .sources_to_read
                .contains(&LiveSourceKind::WorkflowRuns)
            {
                let mut stmt = c.prepare(
                    "SELECT workflow_id, definition_id, issue_id, status, stage_index, escalation, updated_at
                     FROM workflows WHERE project_id = ?1 AND workflow_id != ?2 AND definition_id != 'status-answer'
                     ORDER BY updated_at DESC LIMIT 30",
                )?;
                let rows = stmt.query_map(params![&project_id, &run_id], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, String>(6)?,
                    ))
                })?;
                for row in rows {
                    let (wf_id, def_id, issue_id, status, stage_idx, escalation, updated_at) = row?;
                    let combined = format!("{wf_id} {def_id} {issue_id} {status}");
                    if !matches_subject(&classification.subject_tokens, &combined) {
                        continue;
                    }
                    let summary = escalation
                        .as_deref()
                        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                        .and_then(|v| v["message"].as_str().or(v["reason"].as_str()).map(str::to_owned))
                        .unwrap_or_else(|| format!("{def_id} at stage #{stage_idx}"));
                    out.push(GatheredSource {
                        source_id: format!("run:{wf_id}"),
                        read_in_run_id: run_id.clone(),
                        entity_key: format!("run:{wf_id}"),
                        kind: LiveSourceKind::WorkflowRuns,
                        tier: SourceTier::Live,
                        seq: stage_idx,
                        recorded_at: updated_at,
                        state: status.clone(),
                        title: if issue_id.is_empty() {
                            format!("{def_id} ({wf_id})")
                        } else {
                            format!("{issue_id} ({def_id})")
                        },
                        summary,
                        waiting_on: matches!(status.as_str(), "waiting" | "escalated")
                            .then(|| "You".into()),
                        link: desktop_link(Some(&wf_id), None),
                    });
                }
            }

            // 3. DCB event outbox (newest event wins).
            if classification
                .sources_to_read
                .contains(&LiveSourceKind::EventStore)
            {
                let status_runs: BTreeSet<String> = {
                    let mut q = c.prepare(
                        "SELECT workflow_id FROM workflows WHERE project_id = ?1 AND definition_id = ?2",
                    )?;
                    let ids = q
                        .query_map(params![project_id, DEFINITION_ID], |r| r.get::<_, String>(0))?
                        .collect::<std::result::Result<_, _>>()?;
                    ids
                };
                let mut stmt = c.prepare(
                    "SELECT id, event_type, payload, created_at FROM outbox
                     WHERE json_extract(payload, '$.projectId') = ?1
                        OR json_extract(payload, '$.project_id') = ?1
                     ORDER BY id DESC LIMIT 40",
                )?;
                let rows = stmt.query_map([&project_id], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                })?;
                for row in rows {
                    let (id, event_type, payload_str, created_at) = row?;
                    // Skip chat submission/reply noise and status-answer internal events.
                    if event_type.starts_with("ORC.MESSAGE.") || event_type.starts_with("STATUS.") {
                        continue;
                    }
                    let payload: Value = serde_json::from_str(&payload_str).unwrap_or(Value::Null);
                    let entity_id = payload["decisionId"]
                        .as_str()
                        .or_else(|| payload["workflowId"].as_str())
                        .or_else(|| payload["workflow_id"].as_str())
                        .or_else(|| payload["issueId"].as_str())
                        .or_else(|| payload["prNumber"].as_str())
                        .unwrap_or("");
                    // Never report this status-answer run (or any other) as work in progress.
                    if entity_id.is_empty() || entity_id == run_id || status_runs.contains(entity_id) {
                        continue;
                    }
                    let combined = format!("{event_type} {entity_id} {payload_str}");
                    if !matches_subject(&classification.subject_tokens, &combined) {
                        continue;
                    }
                    let state = payload["status"]
                        .as_str()
                        .or_else(|| payload["state"].as_str())
                        .unwrap_or_else(|| {
                            if event_type.ends_with(".COMPLETED") || event_type.ends_with(".DECIDED") {
                                "completed"
                            } else if event_type.ends_with(".WAITING") || event_type.ends_with(".ESCALATED") {
                                "waiting"
                            } else {
                                "running"
                            }
                        });
                    let title = payload["title"]
                        .as_str()
                        .unwrap_or(entity_id)
                        .to_owned();
                    let summary = payload["summary"]
                        .as_str()
                        .or_else(|| payload["reason"].as_str())
                        .unwrap_or(&event_type)
                        .to_owned();
                    out.push(GatheredSource {
                        source_id: format!("event:{id}"),
                        read_in_run_id: run_id.clone(),
                        entity_key: format!("event-entity:{entity_id}"),
                        kind: LiveSourceKind::EventStore,
                        tier: SourceTier::Live,
                        seq: id,
                        recorded_at: created_at,
                        state: state.to_owned(),
                        title,
                        summary,
                        waiting_on: (state == "waiting" || state == "pending").then(|| "You".into()),
                        link: desktop_link(
                            payload["workflowId"]
                                .as_str()
                                .or_else(|| payload["workflow_id"].as_str()),
                            Some(id),
                        ),
                    });
                }
            }

            // 4. Thread & sub-thread history (`orc_messages` non-user notes, e.g. inter-thread updates).
            if classification
                .sources_to_read
                .contains(&LiveSourceKind::ThreadHistory)
            {
                let mut stmt = c.prepare(
                    "SELECT seq, message_id, channel, kind, body, created_at FROM orc_messages
                     WHERE project_id = ?1 AND channel != 'chat'
                     ORDER BY seq DESC LIMIT 20",
                )?;
                let rows = stmt.query_map([&project_id], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                    ))
                })?;
                for row in rows {
                    let (seq, msg_id, channel, kind, body_str, created_at) = row?;
                    if !matches_subject(&classification.subject_tokens, &body_str) {
                        continue;
                    }
                    let body: Value = serde_json::from_str(&body_str).unwrap_or(Value::Null);
                    let text = body["text"]
                        .as_str()
                        .or_else(|| body["summary"].as_str())
                        .unwrap_or(&kind)
                        .to_owned();
                    out.push(GatheredSource {
                        source_id: format!("thread:{msg_id}"),
                        read_in_run_id: run_id.clone(),
                        entity_key: format!("thread:{channel}:{msg_id}"),
                        kind: LiveSourceKind::ThreadHistory,
                        tier: SourceTier::Live,
                        seq,
                        recorded_at: created_at,
                        state: "running".to_owned(),
                        title: format!("{channel} message"),
                        summary: text,
                        waiting_on: None,
                        link: desktop_link(None, None),
                    });
                }
            }

            // 5. Tracker / PR / cross-project handoff links (`issue_links` table).
            if classification
                .sources_to_read
                .contains(&LiveSourceKind::TrackerIssues)
                || classification
                    .sources_to_read
                    .contains(&LiveSourceKind::PullRequests)
            {
                let mut stmt = c.prepare(
                    "SELECT thread_id, issue_ref, blocked_by_project_id, blocked_by_issue_ref, pr, state, updated_at
                     FROM issue_links WHERE project_id = ?1 ORDER BY updated_at DESC LIMIT 25",
                )?;
                let rows = stmt.query_map([&project_id], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, String>(6)?,
                    ))
                })?;
                for row in rows {
                    let (thread_id, issue_ref, blocked_by_proj, blocked_by_ref, pr, state, updated_at) = row?;
                    let label = issue_ref.clone().unwrap_or_else(|| thread_id.clone());
                    let combined = format!("{thread_id} {label} {blocked_by_proj} {:?} {:?} {state}", blocked_by_ref, pr);
                    if !matches_subject(&classification.subject_tokens, &combined) {
                        continue;
                    }
                    let link = pr
                        .clone()
                        .unwrap_or_else(|| format!("thread:{thread_id}"));
                    let norm_state = match state.as_str() {
                        "done" => "done",
                        "needs_you" | "failed" => "waiting",
                        _ => "running",
                    };
                    out.push(GatheredSource {
                        source_id: format!("issue-link:{thread_id}"),
                        read_in_run_id: run_id.clone(),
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
                        summary: format!(
                            "Blocked by {} ({})",
                            blocked_by_ref.unwrap_or(blocked_by_proj),
                            state
                        ),
                        waiting_on: (norm_state == "waiting").then(|| "You".into()),
                        link,
                    });
                }
            }

            Ok(out)
        })?;

        gathered.extend(db_sources);
        checked.sort();
        checked.dedup();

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

        #[cfg_attr(not(test), allow(unused_mut))]
        let mut reconciled = reconcile_sources(&sources, sources_checked);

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

        // If still unsourced after exhausting retries, drop unsourced claims rather than guessing.
        if !check.ok {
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
        let _ = self.drive(&workflow_id)?;
        let wf = self.read(|c| crate::engine::load_workflow(c, &workflow_id))?;
        let reply = wf
            .outputs
            .get("answer")
            .and_then(|v| v["reply"].as_str())
            .unwrap_or("No live status recorded yet.")
            .to_owned();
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
            let _ = new_id();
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
}
