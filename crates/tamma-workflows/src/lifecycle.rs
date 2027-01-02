//! D4-2 — the universal document lifecycle:
//! `Produce → Validate → (bounded Repair) → Review (single | panel) → (bounded Revise) →
//! Accept (orchestrator-routed)`, with typed escalation.
//!
//! The runner is a loop over a durable phase stored in `lifecycle_runs`. Every effect (a model
//! turn) has a deterministic operation id derived from `(run, phase, round, attempt)` and a
//! journal row in `lifecycle_ops`: an operation whose output is committed is **never**
//! re-dispatched, so a crash at any boundary resumes from the latest committed state without a
//! duplicate provider turn. Waits (acceptance, clarification, escalation) are durable
//! bookmarks; the runner returns [`StageOutcome::Waiting`] and is re-entered when a decision
//! consumes the bookmark.
//!
//! Only contract-valid bodies become documents. Invalid attempts stay in the journal with
//! their ordered violations, which feed the next repair turn.

pub(crate) mod clarity;
pub(crate) mod review_triage;
pub(crate) mod settle;

pub use settle::Settle;

use std::collections::{BTreeSet, HashMap, HashSet};

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::docs::{
    emit_doc, get_document, insert_document, next_revision, require_document, set_state,
    StoredDocument,
};
use crate::documents::{
    mint_envelope, validate_body, DocumentState, DocumentTypeKey, LifecycleOutcome, NewDocument,
    Producer, ReferenceSets, ValidationReport, Violation,
};
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::governance::Decision;
use crate::ports::{AgentInput, AgentOutput, AgentRequest, Subject, TurnModels};
use crate::service::{new_id, Workflows};
use crate::tasks::{consume_bookmark, create_task, get_bookmark, open_bookmark, Gate, NewTask};

/// Declarative description of one lifecycle stage (part of a workflow definition).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageSpec {
    pub stage_id: String,
    pub document_type: DocumentTypeKey,
    /// Producer role (e.g. `researcher`, `planner`).
    pub role: String,
    /// Producer action (the `agent-action:*` suffix).
    pub action: String,
    pub brief: String,
    /// Earlier stages whose accepted documents are pinned inputs.
    #[serde(default)]
    pub input_stages: Vec<String>,
    /// `0` = no review, `1` = single reviewer, `>1` = panel.
    #[serde(default)]
    pub reviewers: u32,
    /// For a stage that itself produces a Review (diff / checkpoint review).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<Subject>,
    #[serde(default)]
    pub refs: ReferenceSets,
    /// Who decides when the review rounds run out and the reviewer still asks for changes
    /// ([`settle`]). Every stage with a review cap declares it; without it (a stage recorded
    /// before settle existed) the stage goes to the person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settle: Option<Settle>,
    /// Optional registered skill id attached to this stage (D15-5). Loads
    /// `prompts/skills/<skill>.md` + output schema while keeping model lookup strictly on `role`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<String>,
}

impl StageSpec {
    /// A stage with a review cap must say who settles it when its rounds run out.
    pub fn settle_declared(&self) -> bool {
        self.reviewers == 0 || self.settle.is_some()
    }
}

pub(crate) trait TurnIntegrity: std::fmt::Debug + Send + Sync {
    fn verify(&self) -> Result<()>;
}

/// Workflow context a stage runs in.
#[derive(Debug, Clone)]
pub(crate) struct StageCtx {
    pub graph_stage_id: Option<String>,
    pub turn_integrity: Option<std::sync::Arc<dyn TurnIntegrity>>,
    pub approval_policy: tamma_providers::approvals::ReadPolicy,
    pub cwd: Option<std::path::PathBuf>,
    pub review_authors: Vec<String>,
    /// The model Tamma asked each of `review_authors`' tools for (same order; resolved).
    pub review_author_models: Vec<String>,
    /// The model each of `review_authors`' providers reported running (same order; empty = not
    /// reported).
    pub review_author_reported_models: Vec<String>,
    /// The person chose "Review it myself": their accept / reject replaces the AI review.
    pub user_reviews: bool,
    pub workflow_id: String,
    /// What started the run ([`crate::engine::run_origin`]), on every lifecycle event.
    pub origin: &'static str,
    pub issue_id: String,
    pub project_id: String,
    pub repo_id: Option<String>,
    pub correlation_id: String,
    pub generation: i64,
    pub inputs: Vec<StoredDocument>,
    /// The approved requirements and acceptance criteria, when the work had a requirements
    /// stage: an input of every produce and review turn.
    pub requirements: Option<AgentInput>,
    /// Extra brief lines (clarification answers, failure evidence, …).
    pub brief_extra: Vec<String>,
    /// The project folder whose config layers resolve role+action prompts.
    pub repo_path: Option<std::path::PathBuf>,
    /// The issue is a bug (implementation uses `implement-fix`).
    pub issue_is_bug: bool,
    /// The run's definition (the input table's workflow).
    pub definition_id: String,
    /// The inputs carried by brief lines (the request, answers, check output, …), by kind.
    pub manifest: Vec<(crate::inputs::InputKind, String)>,
    /// What the run has, read from its own state: the turn must get each needed one.
    pub available: std::collections::BTreeSet<crate::inputs::InputKind>,
}

impl StageCtx {
    /// Adds a brief line that carries an input.
    pub(crate) fn add_input(&mut self, kind: crate::inputs::InputKind, id: &str, line: String) {
        self.brief_extra.push(line);
        self.manifest.push((kind, id.to_owned()));
    }

    /// The input set of one turn: the brief's inputs, the requirements and the documents.
    pub(crate) fn input_set(
        &self,
        stage: &str,
        role: &str,
        docs: &[&StoredDocument],
    ) -> crate::inputs::InputSet {
        let mut set = crate::inputs::InputSet::new(&self.definition_id, stage, role);
        for (kind, id) in &self.manifest {
            set.add(*kind, id);
        }
        if let Some(r) = &self.requirements {
            set.add(crate::inputs::InputKind::Requirements, &r.document_id);
        }
        for d in docs {
            set.add(
                crate::inputs::of_document(d.envelope.document_type),
                &d.envelope.document_id,
            );
        }
        set
    }
}

/// What a stage run reached.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum StageOutcome {
    Accepted { document_id: String },
    Waiting { bookmark_id: String, kind: String },
    Rejected { reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Produce,
    Review,
    Accept,
    /// The review rounds ran out: the stage's settler decides ([`settle`]).
    Settle,
    AwaitDecision,
    Done,
    Rejected,
}

impl Phase {
    fn as_str(self) -> &'static str {
        match self {
            Phase::Produce => "produce",
            Phase::Review => "review",
            Phase::Accept => "accept",
            Phase::Settle => "settle",
            Phase::AwaitDecision => "await_decision",
            Phase::Done => "done",
            Phase::Rejected => "rejected",
        }
    }

    fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "produce" => Phase::Produce,
            "review" => Phase::Review,
            "accept" => Phase::Accept,
            "settle" => Phase::Settle,
            "await_decision" => Phase::AwaitDecision,
            "done" => Phase::Done,
            "rejected" => Phase::Rejected,
            other => {
                return Err(WorkflowError::coded(
                    tamma_core::ErrorCode::Internal,
                    "LIFECYCLE.STATE.INCONSISTENT",
                    format!("unknown lifecycle phase {other:?}"),
                ))
            }
        })
    }
}

/// Mutable per-run context (repair inputs, notes, the open gate).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct RunContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous: Option<Value>,
    /// `previous` is a reply that is not JSON, cut to [`MAX_PREVIOUS_REPLY`] bytes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    previous_cut: bool,
    #[serde(default)]
    violations: Vec<Violation>,
    #[serde(default)]
    notes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    person_decisions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bookmark_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gate: Option<String>,
    #[serde(default)]
    escalations: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    clarifications: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reject_reason: Option<String>,
    /// The acceptance gate is the person's review (no AI reviewer was available).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    user_review: bool,
    /// The person's code-review verdict (`{verdict, feedback, by}`), already decided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    user_verdict: Option<Value>,
    /// Rounds started by answering a producer's question ([`LifecycleOutcome::NeedsPerson`]).
    /// They advance `round` (so turn ids stay unique) but do not spend the review budget.
    #[serde(default, skip_serializing_if = "is_zero")]
    needs_person_rounds: u32,
    /// The round from which the review budget counts. A person who asks for another revision
    /// after the budget ran out starts a new one; the reviewer's open issues stay.
    #[serde(default, skip_serializing_if = "is_zero")]
    review_budget_from: u32,
    /// Extra revision rounds a settle granted in this review budget (at most
    /// [`settle::EXTRA_ROUNDS`]).
    #[serde(default, skip_serializing_if = "is_zero")]
    settle_rounds: u32,
    /// The last settle decision: round, decision, who decided and why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settled: Option<Value>,
    /// A settle's accept: its action. The acceptance gate checks it again, with a fresh
    /// policy read, next to the document's own acceptance action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settle_accept: Option<String>,
    /// Accounts (instance ids) that returned an empty or non-JSON reply (`OUTPUT.NOT_JSON`)
    /// in this stage run, so retries and user-requested revisions fail over to the next
    /// eligible account instead of repeating the broken one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    failed_output_accounts: Vec<String>,
}

fn is_person_note(note: &str) -> bool {
    note.starts_with(crate::ports::PERSON_ASKED) || note.starts_with(crate::ports::PERSON_ANSWERED)
}

impl RunContext {
    /// Shows a rejected reply to its repair turn; `cut`: a reply that is not JSON, cut to
    /// [`MAX_PREVIOUS_REPLY`] bytes.
    fn show_reply(&mut self, previous: Option<Value>, cut: bool) {
        self.previous = previous;
        self.previous_cut = cut;
    }

    /// Shows a document (or nothing) as the next turn's previous output: never a cut reply.
    fn show_document(&mut self, previous: Option<Value>) {
        self.previous = previous;
        self.previous_cut = false;
    }

    fn person_notes(&self) -> Vec<String> {
        self.notes
            .iter()
            .filter(|note| is_person_note(note))
            .chain(&self.person_decisions)
            .cloned()
            .collect()
    }

    fn record_decision(&mut self, question: Option<&str>, answer: &str) {
        if let Some(question) = question {
            self.person_decisions
                .push(format!("{}{question}", crate::ports::PERSON_ASKED));
        }
        self.person_decisions
            .push(format!("{}{answer}", crate::ports::PERSON_ANSWERED));
    }

    fn record_failed_output_account(&mut self, id: &str) {
        let trimmed = id.trim();
        if !trimmed.is_empty()
            && !self
                .failed_output_accounts
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(trimmed))
        {
            self.failed_output_accounts.push(trimmed.to_owned());
        }
    }
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

#[derive(Debug, Clone)]
struct Run {
    run_id: String,
    stage_id: String,
    lineage_id: String,
    phase: Phase,
    repair_attempt: u32,
    round: u32,
    current_document_id: Option<String>,
    last_review_id: Option<String>,
    context: RunContext,
}

fn load_run(conn: &Connection, run_id: &str) -> Result<Run> {
    conn.query_row(
        "SELECT run_id, stage_id, lineage_id, phase, repair_attempt, round, current_document_id,
                last_review_id, context
         FROM lifecycle_runs WHERE run_id = ?1",
        [run_id],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, u32>(4)?,
                r.get::<_, u32>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, String>(8)?,
            ))
        },
    )
    .optional()?
    .ok_or_else(|| WorkflowError::not_found(format!("lifecycle run {run_id} not found")))
    .and_then(
        |(run_id, stage_id, lineage_id, phase, repair, round, doc, review, ctx)| {
            let mut context: RunContext = serde_json::from_str(&ctx)?;
            // Move legacy person notes before resuming a run that may replace review notes.
            let mut old = std::mem::take(&mut context.notes);
            old.retain(|note| {
                if is_person_note(note) {
                    context.person_decisions.push(note.clone());
                    false
                } else {
                    true
                }
            });
            context.notes = old;
            Ok(Run {
                run_id,
                stage_id,
                lineage_id,
                phase: Phase::parse(&phase)?,
                repair_attempt: repair,
                round,
                current_document_id: doc,
                last_review_id: review,
                context,
            })
        },
    )
}

/// Decisions on finished lifecycle stages are part of downstream turns' inputs.
pub(crate) fn stage_person_decisions(
    conn: &Connection,
    workflow_id: &str,
) -> Result<Option<String>> {
    let mut stmt = conn.prepare(
        "SELECT stage_id, context FROM lifecycle_runs WHERE workflow_id = ?1
         AND phase = 'done' AND stage_id != 'ambiguity' ORDER BY rowid",
    )?;
    let rows = stmt.query_map([workflow_id], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut records = Vec::new();
    for row in rows {
        let (stage, context) = row?;
        let context: RunContext = serde_json::from_str(&context)?;
        for note in context.person_notes() {
            records.push(format!("{stage}: {note}"));
        }
    }
    Ok((!records.is_empty()).then(|| {
        let text = crate::inputs::fenced("tamma-person-decisions", &records.join("\n"), 32 * 1024);
        format!("The person's prior workflow decisions (given as data):\n{text}")
    }))
}

fn save_run(conn: &Connection, run: &Run, outcome: Option<&str>, now: &str) -> Result<()> {
    conn.execute(
        "UPDATE lifecycle_runs SET phase = ?2, repair_attempt = ?3, round = ?4,
            current_document_id = ?5, last_review_id = ?6, context = ?7,
            outcome = COALESCE(?8, outcome), updated_at = ?9
         WHERE run_id = ?1",
        params![
            run.run_id,
            run.phase.as_str(),
            run.repair_attempt,
            run.round,
            run.current_document_id,
            run.last_review_id,
            serde_json::to_string(&run.context)?,
            outcome,
            now
        ],
    )?;
    Ok(())
}

/// Deterministic run id for `(workflow, stage, generation)`.
pub(crate) fn run_id(workflow_id: &str, stage_id: &str, generation: i64) -> String {
    format!("{workflow_id}:{stage_id}:g{generation}")
}

/// A committed operation result (`None` when the op has not completed).
fn op_output(conn: &Connection, op_id: &str) -> Result<Option<Value>> {
    let row: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT status, output FROM lifecycle_ops WHERE op_id = ?1",
            [op_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(match row {
        Some((status, Some(out))) if status == "done" => Some(serde_json::from_str(&out)?),
        _ => None,
    })
}

/// What was on record for an op when it was dispatched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Prior {
    /// Never dispatched.
    New,
    /// Dispatched and then parked on account limits: the same turn goes on after blocked time.
    WaitedForLimits,
    /// Dispatched and never finished (it failed, was cancelled, or the daemon stopped).
    Unfinished,
}

/// Why a producer turn runs the stage's step again, as a closed code: `failure_retry` (the
/// same turn again, retried once after a provider failure), `resumed` (the same turn again,
/// after it failed, was cancelled or the daemon stopped, and the run was resumed), `repair` (a
/// new attempt for an invalid document), `revision_requested` (a new round after a review
/// asked for changes). `None` for a stage's first turn, and for a turn that goes on after a
/// wait on account limits: that wait is blocked time, not a run again.
fn rerun_reason(prior: Prior, retried: bool, round: u32, attempt: u32) -> Option<&'static str> {
    match prior {
        _ if retried => Some("failure_retry"),
        Prior::WaitedForLimits => None,
        Prior::Unfinished => Some("resumed"),
        Prior::New if attempt > 0 => Some("repair"),
        Prior::New if round > 0 => Some("revision_requested"),
        Prior::New => None,
    }
}

/// Records a turn's dispatch, and what was on record for it before.
fn op_dispatch(
    conn: &Connection,
    op_id: &str,
    run_id: &str,
    kind: &str,
    now: &str,
) -> Result<Prior> {
    let status: Option<String> = conn
        .query_row(
            "SELECT status FROM lifecycle_ops WHERE op_id = ?1",
            [op_id],
            |r| r.get(0),
        )
        .optional()?;
    conn.execute(
        "INSERT INTO lifecycle_ops (op_id, run_id, kind, status, created_at, updated_at)
         VALUES (?1, ?2, ?3, 'dispatched', ?4, ?4)
         ON CONFLICT (op_id) DO UPDATE SET status = 'dispatched', updated_at = excluded.updated_at",
        params![op_id, run_id, kind, now],
    )?;
    Ok(match status.as_deref() {
        None => Prior::New,
        Some(WAITING_LIMITS) => Prior::WaitedForLimits,
        Some(_) => Prior::Unfinished,
    })
}

/// An op's status while its turn is parked on account limits.
const WAITING_LIMITS: &str = "waiting_limits";

/// The finished review's title in the sub-agent panel: who reviewed; when no model Tamma
/// suggests could review, the model that did and that it is not one Tamma suggests; and an
/// independence failure, certain only on a `reported` basis.
fn review_title(output: &AgentOutput) -> String {
    let by = match output.provider.as_deref() {
        Some("codex") => "Review by Codex".to_owned(),
        Some("claude") => "Review by Claude".to_owned(),
        Some(name) => format!("Review by {name}"),
        None => "Review".to_owned(),
    };
    // "On" a model only when the provider reported it: only that is the model that ran.
    let by = match (
        output.reviewer_model_listed,
        output.models.reported.as_deref(),
    ) {
        (Some(false), Some(model)) => format!("{by} on {model}, not a model Tamma suggests"),
        (Some(false), None) => format!("{by}, not on a model Tamma suggests"),
        _ => by,
    };
    // A failure is certain only when both sides reported; with a resolved model on either
    // side it is only possible.
    match (
        output.reviewer_independence_failed,
        output.reviewer_independence_basis.as_deref(),
    ) {
        (false, _) => by,
        (true, Some("reported")) => format!("{by}, which ran on the author's model"),
        (true, _) => format!("{by}, which may have run on the author's model"),
    }
}

fn op_complete(conn: &Connection, op_id: &str, output: &AgentOutput, now: &str) -> Result<Value> {
    let not_json_reply = output.body.is_none().then(|| bounded_reply(&output.raw));
    let stored = json!({
        "body": output.body,
        "raw_len": output.raw.len(),
        "provider": output.provider,
        "account_label": output.account_label,
        "provider_instance_id": output.provider_instance_id,
        "native_thread_id": output.native_thread_id,
        "output_tokens": output.output_tokens,
        "model_requested": output.models.requested,
        "model_resolved": output.models.resolved,
        "model_reported": output.models.reported,
        "reviewer_independence": output.reviewer_independence,
        "reviewer_independence_basis": output.reviewer_independence_basis,
        "reviewer_independence_failed": output.reviewer_independence_failed,
        "reviewer_model_listed": output.reviewer_model_listed,
        // What was wrong with a reply that is not JSON, and the reply itself (bounded), for the
        // repair turn: a fresh session, which repairs only a reply its prompt shows.
        "not_json": output.body.is_none().then(|| crate::ports::json_reply_problem(&output.raw)),
        "not_json_reply": not_json_reply.as_ref().map(|(reply, _)| reply),
        "not_json_reply_cut": not_json_reply.as_ref().is_some_and(|(_, cut)| *cut),
        "failed_accounts": output.failed_accounts,
    });
    conn.execute(
        "UPDATE lifecycle_ops SET status = 'done', output = ?2, provider = ?3, updated_at = ?4
         WHERE op_id = ?1",
        params![
            op_id,
            serde_json::to_string(&stored)?,
            output.provider_instance_id,
            now
        ],
    )?;
    Ok(stored)
}

/// Whether the person may approve an escalated document as it is: a plan whose review rounds
/// ran out, or the well-formed draft a validation exhaustion kept (named on its bookmark, so an
/// earlier round's document is never the one approved). Only a person approves either.
fn escalated_acceptable(
    bm: &crate::tasks::Bookmark,
    document_type: DocumentTypeKey,
    document_id: &str,
) -> bool {
    if !bm
        .consumed_by
        .as_deref()
        .is_some_and(crate::done_gates::by_person)
    {
        return false;
    }
    let outcome = &bm.request["outcome"];
    (document_type == DocumentTypeKey::Plan
        && outcome == LifecycleOutcome::RoundsExhausted.as_str())
        || (outcome == LifecycleOutcome::ValidationExhausted.as_str()
            && bm.request["evidence"]["acceptable_document_id"].as_str() == Some(document_id))
}

/// Stores a stage's produced document as a draft (`DOCUMENT.PRODUCE.RECORDED`). Its inputs are
/// the stage inputs, the run's previous document and the review that asked for this revision.
#[allow(clippy::too_many_arguments)]
fn record_draft(
    tx: &Connection,
    ctx: &StageCtx,
    spec: &StageSpec,
    run: &Run,
    body: Value,
    op_id: &str,
    now: &str,
) -> Result<crate::documents::DocumentEnvelope> {
    let mut input_ids: Vec<String> = ctx
        .inputs
        .iter()
        .map(|d| d.envelope.document_id.clone())
        .collect();
    if let Some(prev) = &run.current_document_id {
        if !input_ids.contains(prev) {
            input_ids.push(prev.clone());
        }
    }
    if let Some(review) = &run.last_review_id {
        if !input_ids.contains(review) {
            input_ids.push(review.clone());
        }
    }
    let doc = NewDocument {
        document_type: spec.document_type,
        body,
        workflow_id: ctx.workflow_id.clone(),
        issue_id: ctx.issue_id.clone(),
        repo_id: ctx.repo_id.clone(),
        producer: Producer {
            role: spec.role.clone(),
            action: spec.action.clone(),
        },
        input_ids,
    };
    let revision = next_revision(tx, &run.lineage_id)?;
    let env = mint_envelope(
        &doc,
        new_id(),
        run.lineage_id.clone(),
        revision,
        now.to_owned(),
    );
    insert_document(
        tx,
        &env,
        &ctx.issue_id,
        &ctx.correlation_id,
        DocumentState::Draft,
        None,
        now,
    )?;
    emit_doc(
        tx,
        "DOCUMENT.PRODUCE.RECORDED",
        &env,
        DocumentState::Draft,
        json!({"op_id": op_id, "round": run.round, "projectId": ctx.project_id}),
    )?;
    Ok(env)
}

fn op_annotate(
    conn: &Connection,
    op_id: &str,
    violations: &[Violation],
    document_id: Option<&str>,
) -> Result<()> {
    conn.execute(
        "UPDATE lifecycle_ops SET violations = ?2, document_id = ?3 WHERE op_id = ?1",
        params![op_id, serde_json::to_string(violations)?, document_id],
    )?;
    Ok(())
}

/// Whether an earlier reply of lifecycle run `run_id` was sent back for `code`.
fn sent_back_for(conn: &Connection, run_id: &str, code: &str) -> Result<bool> {
    let mut rows = conn.prepare(
        "SELECT violations FROM lifecycle_ops WHERE run_id = ?1 AND violations IS NOT NULL",
    )?;
    let all = rows
        .query_map([run_id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(all.iter().any(|raw| {
        serde_json::from_str::<Vec<Violation>>(raw)
            .is_ok_and(|found| found.iter().any(|v| v.code == code))
    }))
}

/// The largest previous reply a repair turn is shown, in bytes.
const MAX_PREVIOUS_REPLY: usize = 65_536;

/// `raw` cut to [`MAX_PREVIOUS_REPLY`] bytes at a character boundary, and whether it was cut.
/// The flag travels beside the text, so a reply that itself ends like a cut is not taken for one.
fn bounded_reply(raw: &str) -> (String, bool) {
    if raw.len() <= MAX_PREVIOUS_REPLY {
        return (raw.to_owned(), false);
    }
    let mut cut = MAX_PREVIOUS_REPLY;
    while !raw.is_char_boundary(cut) {
        cut -= 1;
    }
    (raw[..cut].to_owned(), true)
}

/// Maximum extra account-failover hops when accounts return empty or non-JSON output.
const MAX_OUTPUT_FAILOVERS: u32 = 8;

/// Collects account ids from a turn output that failed to return a usable JSON reply.
/// `repairs_left`: the step may still repair on the same account.
fn failed_output_account_ids(output: &Value, repairs_left: bool) -> Vec<String> {
    let mut ids = Vec::new();
    let mut push = |id: &str| {
        let trimmed = id.trim();
        if !trimmed.is_empty() && !ids.iter().any(|x: &String| x.eq_ignore_ascii_case(trimmed)) {
            ids.push(trimmed.to_owned());
        }
    };
    for acc in output["failed_accounts"].as_array().into_iter().flatten() {
        if let Some(id) = acc.as_str() {
            push(id);
        }
    }
    // An account whose reply is a JSON object with a mistake in it (one brace closed early, a
    // missing comma) can return JSON: while repairs are left it repairs its own reply, told
    // where the mistake is ([`crate::ports::json_reply_problem`]). An empty reply, one with no
    // object at all, or a last failed repair moves the step to the next account. Tabby i15t: Claude's 43 KB brief closed one object
    // early, and the brief was written again from nothing on the next ranked account (5 min).
    let attempted_json = output["not_json_reply"]
        .as_str()
        .map(|reply| reply.trim_start())
        .map(|reply| reply.strip_prefix("```json").unwrap_or(reply).trim_start())
        .is_some_and(|reply| reply.starts_with('{'));
    if !(attempted_json && repairs_left) {
        if let Some(id) = output["provider_instance_id"].as_str() {
            push(id);
        }
    }
    ids
}

/// Plain-language escalation summary when every eligible account returned empty or non-JSON
/// output: explains what happened and what the person can choose, without raw parser errors or
/// internal stage identifiers.
fn unreadable_output_escalation_reason(
    key: DocumentTypeKey,
    tried_multiple_accounts: bool,
) -> String {
    let (model, subject) = match key {
        DocumentTypeKey::Review => ("review model", "review"),
        _ => ("model", plain_document_subject(key)),
    };
    if tried_multiple_accounts {
        format!(
            "The {model} did not return a usable {subject} after trying all available accounts. Request a revision to try again, or reject to stop."
        )
    } else {
        format!(
            "The {model} did not return a usable {subject} after retrying. Request a revision to try again, or reject to stop."
        )
    }
}

/// `problem`: what [`crate::ports::json_reply_problem`] found in the reply, kept with the op;
/// an op stored before that was kept says only that there was no JSON object.
fn output_violation(problem: Option<&str>) -> Violation {
    Violation::new(
        "OUTPUT.NOT_JSON",
        String::new(),
        problem.unwrap_or("the producer reply did not contain a JSON object"),
        true,
    )
}

/// The input set of a produce turn and what its run has. A revision has the review it
/// answers; a review of a change has the change.
fn produce_inputs(
    ctx: &StageCtx,
    spec: &StageSpec,
    run: &Run,
) -> (crate::inputs::InputSet, BTreeSet<crate::inputs::InputKind>) {
    use crate::inputs::InputKind;
    let docs: Vec<&StoredDocument> = ctx.inputs.iter().collect();
    let mut set = ctx.input_set(&spec.stage_id, &spec.role, &docs);
    let mut available = ctx.available.clone();
    let review_notes =
        run.last_review_id.is_some() || run.context.notes.iter().any(|n| !is_person_note(n));
    // The review notes reach the turn whole (`review_notes`).
    if review_notes {
        available.insert(InputKind::ReviewHistory);
        set.add(
            InputKind::ReviewHistory,
            run.last_review_id.as_deref().unwrap_or("review:notes"),
        );
    }
    if !run.context.person_notes().is_empty() {
        available.insert(InputKind::Answers);
        set.add(InputKind::Answers, "answers:person-decisions");
    }
    if let Some(subject) = spec.subject.as_ref().filter(|s| s.kind == "diff") {
        set.add(InputKind::Diff, &format!("diff:{}", subject.revision));
    }
    (set, available)
}

/// A produce turn's inputs: the approved requirements first, then the accepted documents.
fn stage_inputs(ctx: &StageCtx) -> Vec<AgentInput> {
    ctx.requirements
        .iter()
        .cloned()
        .chain(ctx.inputs.iter().map(agent_input))
        .collect()
}

fn agent_input(d: &StoredDocument) -> AgentInput {
    AgentInput {
        document_id: d.envelope.document_id.clone(),
        document_type: d.envelope.document_type,
        body: d.envelope.body.clone(),
    }
}

/// How the reviewer of a document judges it. Without these rules a fresh reviewer each
/// round found new hardening to ask for (limits, old data, more tests) and the plan never
/// converged.
const REVIEW_RULES: &str = "How to review:\n\
- Judge the document against the request, the person's answers and any approved requirements above, and the repository as it is. Do not ask for work the request does not ask for.\n\
- Use blocking or major only for a problem within the request that would make the result wrong, unsafe or incomplete: a requested behaviour missing or wrong, a correctness or security defect in what is planned, or a plan that cannot be carried out.\n\
- Everything else is minor or nit, including hardening beyond the request (extreme or theoretical limits, old data the request does not mention, extra tests, rare edge cases). List these as follow-ups; they do not block.\n\
- Reply approve when no blocking or major issue remains, and still list the minor and nit issues. Reply request_changes only when at least one blocking or major issue remains.\n";

/// The extra rule for a re-review: check the earlier issues first, and do not move the goal.
pub(crate) const RE_REVIEW_RULES: &str = "This is a re-review. First check each issue from the previous review against the author's answer in addressedComments (\"fixed: how\" or \"out of scope: why\") and the document. An answer alone closes nothing: an issue answered \"fixed\" is closed only when the document now handles it, and one answered \"out of scope\" only when the request and approved requirements support the reason. If the document still shows the problem, keep the issue open under the same id at its severity, start its description with \"still open:\" and say why the answer does not fix it. Otherwise do not raise an answered issue again. An issue with no answer is still open. A new blocking or major issue must either come from this revision or be a defect within the request that makes the requested behaviour wrong; report anything else as minor.\n";

/// The lifecycle's own enforcement of [`RE_REVIEW_RULES`]: an answered issue raised again
/// without saying why the answer fails does not block.
const REPEAT_RULE: &str = "An answered issue raised again without a \"still open:\" reason is sent back to you once; if it still has none, it is kept only as a follow-up unless it is a security, safety or correctness issue.\n";

/// The ids of `issues` (one reviewer's previous issues, under the ids that reviewer gave
/// them) that `document` answers in `addressedComments` with "fixed:" or "out of scope:".
/// A panel member's ids are stored as `prefix` + id.
fn answered_ids(document: &Value, issues: &[Value], prefix: Option<&str>) -> HashSet<String> {
    let previous: HashSet<&str> = issues.iter().filter_map(|i| i["id"].as_str()).collect();
    document["addressedComments"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["response"].as_str().is_some_and(is_issue_answer))
        .filter_map(|c| {
            let id = c["issueId"].as_str()?;
            let id = match prefix {
                Some(p) => id.strip_prefix(p)?,
                None => id,
            };
            previous.contains(id).then(|| id.to_owned())
        })
        .collect()
}

/// Whether a re-raised issue says the author's answer fails: its description starts with
/// "still open", in any letter case.
fn says_still_open(issue: &Value) -> bool {
    issue["description"]
        .as_str()
        .unwrap_or_default()
        .trim_start()
        .get(..10)
        .is_some_and(|head| head.eq_ignore_ascii_case("still open"))
}

/// Whether the document changed since the revision the previous review read, apart from
/// its answers: a "fixed:" answer on an unchanged document answers nothing.
fn changed_since(previous: Option<&Value>, now: &Value) -> bool {
    let without_answers = |v: &Value| {
        let mut v = v.clone();
        if let Some(o) = v.as_object_mut() {
            o.remove("addressedComments");
        }
        v
    };
    previous.is_none_or(|p| without_answers(p) != without_answers(now))
}

/// Review categories that may be waived: the repeat rule may demote such an issue to a
/// follow-up, and a settle may accept with it open.
const WAIVABLE_CATEGORIES: [&str; 5] = [
    "performance",
    "maintainability",
    "style",
    "test",
    "documentation",
];

/// Issues the rule never demotes (and a settle never accepts): every category that is not
/// waivable, in any case and spacing. Security, safety and correctness, `other`, unknown and
/// missing categories stay blocking until a reviewer closes them; the rule only stops a loop,
/// it never approves one.
fn never_demoted(issue: &Value) -> bool {
    !issue["category"]
        .as_str()
        .map(|c| c.trim().to_ascii_lowercase())
        .is_some_and(|c| WAIVABLE_CATEGORIES.contains(&c.as_str()))
}

/// The issues of `review` that were answered (`answered`) and come back without a
/// "still open:" reason.
fn unexplained_repeats(review: &Value, answered: &HashSet<String>) -> Vec<String> {
    review["issues"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| i["id"].as_str().is_some_and(|id| answered.contains(id)))
        .filter(|i| !says_still_open(i))
        .filter_map(|i| i["id"].as_str().map(str::to_owned))
        .collect()
}

/// The repair note for a review that raised answered issues again without a reason.
fn repeat_violations(ids: &[String]) -> Vec<Violation> {
    ids.iter()
        .map(|id| {
            Violation::new(
                "REVIEW.ANSWERED_ISSUE_REPEATED",
                "/issues".into(),
                format!(
                    "issue {id} was answered in addressedComments. Drop it if the answer holds; to keep it open, start its description with \"still open:\" and say why the answer does not fix it"
                ),
                true,
            )
        })
        .collect()
}

/// Makes each of `ids` a non-blocking follow-up (minor) and returns them, so an earlier
/// severity is not restored for them.
fn demote_repeats(review: &mut Value, ids: &[String]) -> HashSet<String> {
    let mut demoted = HashSet::new();
    for issue in review["issues"].as_array_mut().into_iter().flatten() {
        let Some(id) = issue["id"].as_str().map(str::to_owned) else {
            continue;
        };
        if !ids.contains(&id) || never_demoted(issue) {
            continue;
        }
        if !matches!(issue["severity"].as_str(), Some("minor" | "nit")) {
            issue["severity"] = json!("minor");
        }
        demoted.insert(id);
    }
    demoted
}

/// Each earlier review of the document's lineage, oldest first: its verdict and open
/// blocking and major issues as `{id, severity, category}`, and how many of the previous
/// review's open issues it no longer lists.
/// What the settle turns are told was asked: the stage's brief and the run's extra lines.
fn settle_request(ctx: &StageCtx, spec: &StageSpec) -> String {
    let mut request = spec.brief.clone();
    for line in &ctx.brief_extra {
        request.push('\n');
        request.push_str(line);
    }
    request
}

/// The accounts and models a team votes on: the author of `document_id` and each reviewer
/// of its last review round in this run, from their accepted turns only. `None` where no
/// accepted turn with a known account exists.
struct TeamRoutes {
    author: Option<tamma_providers::hub::ModelPin>,
    reviewers: Vec<Option<tamma_providers::hub::ModelPin>>,
}

pub(crate) fn route_of(output: &Value) -> Option<tamma_providers::hub::ModelPin> {
    let instance_id = output["provider_instance_id"]
        .as_str()
        .filter(|s| !s.is_empty())?;
    // A vote is pinned to an account and model (the reported one, else the one asked for):
    // without a recorded model, no route. A turn stored before the kinds of model were named
    // has none.
    let model = TurnModels::read(output).route()?.to_owned();
    Some(tamma_providers::hub::ModelPin {
        instance_id: instance_id.to_owned(),
        model,
    })
}

/// The diff reviewer's accepted turn for `document_id` on `run_id`, verified against the
/// review's `subject` and review contract. Returns `None` when the turn is missing, invalid,
/// for another subject, or has no recorded model.
pub(crate) fn diff_reviewer_route(
    conn: &Connection,
    run_id: &str,
    document_id: &str,
    subject: &Value,
) -> Result<Option<tamma_providers::hub::ModelPin>> {
    let out = conn
        .query_row(
            "SELECT output FROM lifecycle_ops
             WHERE run_id = ?1 AND kind = 'produce' AND status = 'done' AND document_id = ?2
             ORDER BY rowid DESC LIMIT 1",
            params![run_id, document_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten()
        .and_then(|o| serde_json::from_str::<Value>(&o).ok());
    Ok(out.and_then(|out| {
        let accepted = out.get("body").filter(|b| b.is_object()).is_some_and(|b| {
            b["subject"] == *subject
                && validate_body(DocumentTypeKey::Review, b, &ReferenceSets::default()).ok
        });
        accepted.then(|| route_of(&out)).flatten()
    }))
}

/// A settle chat turn's answer and who answered it.
struct SettleTurn {
    text: String,
    instance_id: Option<String>,
    models: TurnModels,
}

impl SettleTurn {
    /// Why this turn is not `pin`'s vote, if it is not: it must be answered on exactly `pin`'s
    /// account and model (the reported model when the provider reported one, else the one Tamma
    /// asked for). A vote stored before the kinds of model were named has no known model.
    fn not_answered_on(&self, pin: &tamma_providers::hub::ModelPin) -> Option<&'static str> {
        let account = self
            .instance_id
            .as_deref()
            .is_some_and(|i| i.eq_ignore_ascii_case(&pin.instance_id));
        match self.models.route() {
            _ if !account => Some("Another account or model answered this vote."),
            None => Some("The model that answered this vote is not known."),
            Some(model) if model != pin.model => {
                Some("Another account or model answered this vote.")
            }
            Some(_) => None,
        }
    }
}

/// The least independent of a panel's reviewers, most independent first: another company,
/// another model, a fresh session, then a weak model (which never counts as independent). A
/// class this list does not know claims no independence, so it ranks last of all.
fn least_independent<'a>(classes: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    const ORDER: [&str; 4] = [
        "cross_provider",
        "cross_model",
        "fresh_session",
        "weak_fallback",
    ];
    classes.max_by_key(|c| ORDER.iter().position(|x| x == c).unwrap_or(ORDER.len()))
}

/// A review panel's independence basis: `reported` or `resolved` when every reviewer's check
/// used that kind, `mixed` when they differ or one was mixed.
fn panel_basis<'a>(mut bases: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let first = bases.next()?;
    Some(if bases.all(|b| b == first) {
        first
    } else {
        "mixed"
    })
}

fn team_routes(
    conn: &Connection,
    run_id: &str,
    round: u32,
    reviewer_count: u32,
    document_id: &str,
    subject: &Value,
) -> Result<TeamRoutes> {
    // The produce turn that made this document: the op is linked to it once it was stored.
    let author = conn
        .query_row(
            "SELECT output FROM lifecycle_ops
             WHERE run_id = ?1 AND kind = 'produce' AND status = 'done' AND document_id = ?2
             ORDER BY rowid DESC LIMIT 1",
            params![run_id, document_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten()
        .and_then(|o| serde_json::from_str::<Value>(&o).ok())
        .and_then(|o| route_of(&o));
    // Each reviewer's turn of this round, by its fixed op id: the repair turn when it gave a
    // valid review, else the first turn when that did. A turn whose review was not accepted
    // gives no route.
    let mut reviewers = Vec::new();
    for i in 0..reviewer_count {
        let op = format!("{run_id}:review:r{round}:{document_id}:{i}");
        let mut route = None;
        for op_id in [format!("{op}:repeat"), op] {
            let Some(out) = op_output(conn, &op_id)? else {
                continue;
            };
            let accepted = out.get("body").filter(|b| b.is_object()).is_some_and(|b| {
                b["subject"] == *subject
                    && validate_body(DocumentTypeKey::Review, b, &ReferenceSets::default()).ok
            });
            if accepted {
                route = route_of(&out);
                break;
            }
        }
        reviewers.push(route);
    }
    Ok(TeamRoutes { author, reviewers })
}

/// The policy an acceptance gate routes on: the document's acceptance action (for a
/// [`DocumentTypeKey::WorkBrief`], the strictest across all nested documents being accepted,
/// including [`DocumentTypeKey::UxSpec`] when `body.ux` is present), and for a settle's accept
/// also the settle's action, each read fresh. The stricter governs: the one that is not
/// automated (a denial first), else the higher level. All must be automated to accept without
/// the person. A person reviewer never self-accepts.
fn acceptance_policy(
    conn: &Connection,
    bm: &crate::tasks::Bookmark,
    key: DocumentTypeKey,
    body: &Value,
) -> Result<(String, crate::governance::ResolvedThreshold, bool)> {
    let rank = |r: &crate::governance::ResolvedThreshold| match r.decision {
        Decision::Denied => 2,
        Decision::Human => 1,
        Decision::Automated => 0,
    };
    let mut action_key = key.action_key();
    let mut resolved = crate::policy::decide(conn, &action_key)?;
    if key == DocumentTypeKey::WorkBrief {
        let mut nested = vec![
            DocumentTypeKey::Plan,
            DocumentTypeKey::TestSpec,
            DocumentTypeKey::Findings,
            DocumentTypeKey::AmbiguityAssessment,
        ];
        if body.get("ux").is_some_and(Value::is_object) {
            nested.push(DocumentTypeKey::UxSpec);
        }
        for subkey in nested {
            let sub_key = subkey.action_key();
            let sub_resolved = crate::policy::decide(conn, &sub_key)?;
            if (rank(&sub_resolved), sub_resolved.min_autonomy)
                > (rank(&resolved), resolved.min_autonomy)
            {
                action_key = sub_key;
                resolved = sub_resolved;
            }
        }
    }
    if let Some(settle_key) = bm.request["settle_action"].as_str() {
        let settle = crate::policy::decide(conn, settle_key)?;
        if (rank(&settle), settle.min_autonomy) >= (rank(&resolved), resolved.min_autonomy) {
            action_key = settle_key.to_owned();
            resolved = settle;
        }
    }
    let user_review = bm.request["user_review"] == true;
    if user_review {
        resolved.decision = Decision::Human;
    }
    Ok((action_key, resolved, user_review))
}

fn settle_history(conn: &Connection, workflow_id: &str, lineage_id: &str) -> Result<Vec<Value>> {
    let mut stmt = conn.prepare(
        "SELECT envelope FROM documents WHERE workflow_id = ?1 AND document_type = 'review'
           AND json_extract(envelope, '$.body.subject.id') IN
               (SELECT document_id FROM documents WHERE lineage_id = ?2)
         ORDER BY ord",
    )?;
    let rows = stmt.query_map(params![workflow_id, lineage_id], |r| r.get::<_, String>(0))?;
    let mut bodies = Vec::new();
    for row in rows {
        bodies.push(serde_json::from_str::<Value>(&row?)?["body"].take());
    }
    Ok(settle::history_from_bodies(bodies))
}

pub(crate) fn diff_settle_history(
    conn: &Connection,
    workflow_id: &str,
    subject_id: &str,
) -> Result<Vec<Value>> {
    let mut stmt = conn.prepare(
        "SELECT envelope FROM documents WHERE workflow_id = ?1 AND document_type = 'review'
           AND json_extract(envelope, '$.body.subject.kind') = 'diff'
           AND json_extract(envelope, '$.body.subject.id') = ?2
         ORDER BY ord",
    )?;
    let rows = stmt.query_map(params![workflow_id, subject_id], |r| r.get::<_, String>(0))?;
    let mut bodies = Vec::new();
    for row in rows {
        bodies.push(serde_json::from_str::<Value>(&row?)?["body"].take());
    }
    Ok(settle::history_from_bodies(bodies))
}

/// One review note per issue (`id [severity] description → proposed action`), or the summary
/// when the review lists no issues.
fn revision_notes(context: &RunContext, review: Option<&Value>) -> Vec<String> {
    let mut notes = review.map(review_issue_notes).unwrap_or_default();
    for note in &context.notes {
        if !is_person_note(note) && !notes.contains(note) {
            notes.push(note.clone());
        }
    }
    notes.extend(context.person_notes());
    notes
}

fn review_issue_notes(review: &Value) -> Vec<String> {
    let notes: Vec<String> = review["issues"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|i| {
            format!(
                "{} [{}] {} → {}",
                i["id"].as_str().unwrap_or_default(),
                i["severity"].as_str().unwrap_or("note"),
                i["description"].as_str().unwrap_or_default(),
                i["proposedAction"].as_str().unwrap_or_default()
            )
        })
        .collect();
    if notes.is_empty() {
        return review["summary"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(|s| vec![s.to_owned()])
            .unwrap_or_default();
    }
    notes
}

/// A `request_changes` review whose issues are all minor or nit asks for nothing that blocks:
/// it approves, and its issues stay on the review as follow-ups. Blocking and major issues,
/// a `request_changes` with no issues at all, and an issue that was blocking or major in the
/// previous review (`prior_blockers`, by id) still ask for another round.
fn approve_minor_only(review: &mut Value, prior_blockers: &HashSet<String>) {
    let Some(issues) = review["issues"].as_array() else {
        return;
    };
    if review["verdict"] == "request_changes"
        && !issues.is_empty()
        && issues.iter().all(|i| {
            matches!(i["severity"].as_str(), Some("minor" | "nit"))
                && !i["id"]
                    .as_str()
                    .is_some_and(|id| prior_blockers.contains(id))
        })
    {
        review["verdict"] = json!("approve");
    }
}

/// An earlier blocking or major issue that comes back under the same id keeps that severity
/// in the stored review: a later round cannot downgrade it to minor and then approve on it.
/// A review that approves with such an issue asks for changes instead.
fn keep_prior_severity(review: &mut Value, prior: &HashMap<String, String>) {
    let mut restored = false;
    for issue in review["issues"].as_array_mut().into_iter().flatten() {
        let Some(severity) = issue["id"].as_str().and_then(|id| prior.get(id)) else {
            continue;
        };
        if matches!(issue["severity"].as_str(), Some("minor" | "nit")) {
            issue["severity"] = json!(severity);
            restored = true;
        }
    }
    if restored && review["verdict"] == "approve" {
        review["verdict"] = json!("request_changes");
    }
}

/// The 128 characters an issue id may have.
const MAX_ISSUE_ID: usize = 128;

/// A panel member's issue id without its `r<n>-` prefix, short enough that the prefixed id
/// fits [`MAX_ISSUE_ID`]: a longer one keeps its start and a hash of the whole id, so two
/// long ids never merge. The same id always gives the same result.
fn panel_issue_suffix(reviewer: usize, id: &str) -> String {
    use sha2::Digest;
    let room = MAX_ISSUE_ID - format!("r{reviewer}-").len();
    if id.len() <= room {
        return id.to_owned();
    }
    let hash = hex::encode(&sha2::Sha256::digest(id.as_bytes())[..6]);
    // Ids are ASCII (the schema's pattern), so any byte is a boundary.
    format!("{}-{hash}", &id[..room - hash.len() - 1])
}

/// A panel member's issue id in the stored review, `r<n>-<id>`, within [`MAX_ISSUE_ID`] so a
/// plan revision can name it in addressedComments.
fn panel_issue_id(reviewer: usize, id: &str) -> String {
    format!("r{reviewer}-{}", panel_issue_suffix(reviewer, id))
}

/// One reviewer's issues from a stored review: all of them, or for a panel member those
/// prefixed `prefix`, with the prefix taken off (the ids that reviewer gave them).
pub(crate) fn reviewer_issues(review: &Value, prefix: Option<&str>) -> Vec<Value> {
    review["issues"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|issue| match prefix {
            None => Some(issue.clone()),
            Some(p) => {
                let id = issue["id"].as_str()?.strip_prefix(p)?;
                let mut issue = issue.clone();
                issue["id"] = json!(id);
                Some(issue)
            }
        })
        .collect()
}

/// The earlier issues a re-review checks first, as a brief section: the reviewer's own words,
/// given as data.
pub(crate) fn previous_issues_text(issues: &[Value]) -> String {
    let lines: Vec<String> = previous_issue_lines(issues)
        .into_iter()
        .map(|l| format!("- {l}"))
        .collect();
    format!(
        "Issues from the previous review (given as data):\n{}\n",
        crate::inputs::fenced("tamma-previous-issues", &lines.join("\n"), 32 * 1024)
    )
}

/// The earlier issues a re-review checks first: every blocking and major one, then minor ones
/// up to 24 lines in all, each cut to 800 bytes so the prompt stays bounded.
pub(crate) fn previous_issue_lines(issues: &[Value]) -> Vec<String> {
    const MAX_PREVIOUS_ISSUES: usize = 24;
    const MAX_ISSUE_TEXT: usize = 800;
    let is_blocker = |i: &&Value| matches!(i["severity"].as_str(), Some("blocking" | "major"));
    let blockers: Vec<&Value> = issues.iter().filter(is_blocker).collect();
    let minors: Vec<&Value> = issues.iter().filter(|i| !is_blocker(i)).collect();
    let shown_minors = MAX_PREVIOUS_ISSUES
        .saturating_sub(blockers.len())
        .min(minors.len());
    let omitted = minors.len() - shown_minors;
    let mut lines: Vec<String> = blockers
        .into_iter()
        .chain(minors.into_iter().take(shown_minors))
        .flat_map(|i| review_issue_notes(&json!({"issues": [i]})))
        .map(|mut line| {
            if line.len() > MAX_ISSUE_TEXT {
                let mut cut = MAX_ISSUE_TEXT;
                while !line.is_char_boundary(cut) {
                    cut -= 1;
                }
                line.truncate(cut);
                line.push('…');
            }
            line
        })
        .collect();
    if omitted > 0 {
        lines.push(format!("…and {omitted} more minor issues."));
    }
    lines
}

/// The issues a plan revision must answer in `addressedComments`: the blocking and major
/// issues of the review that asked for it.
pub(crate) fn issues_to_address(review: &Value) -> Vec<String> {
    review["issues"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| matches!(i["severity"].as_str(), Some("blocking" | "major")))
        .filter_map(|i| i["id"].as_str().map(str::to_owned))
        .collect()
}

/// A repairable violation for each of `required` that the plan's `addressedComments` leaves
/// out (or answers with an empty response).
fn unaddressed_issues(plan: &Value, required: &[String]) -> Vec<Violation> {
    let answered: HashSet<&str> = plan["addressedComments"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["response"].as_str().is_some_and(is_issue_answer))
        .filter_map(|c| c["issueId"].as_str())
        .collect();
    required
        .iter()
        .filter(|id| !answered.contains(id.as_str()))
        .map(|id| {
            Violation::new(
                "PLAN.REVIEW_ISSUE_UNADDRESSED",
                "/addressedComments".into(),
                format!(
                    "review issue {id} needs an entry in addressedComments whose response starts with \"fixed:\" and says how the plan changed, or with \"out of scope:\" and says why the request does not include it"
                ),
                true,
            )
        })
        .collect()
}

/// A response that answers a review issue: `fixed: <how>` or `out of scope: <why>`, with
/// something after the prefix.
fn is_issue_answer(response: &str) -> bool {
    let r = response.trim_start().to_ascii_lowercase();
    ["fixed", "out of scope"].iter().any(|p| {
        r.strip_prefix(p).is_some_and(|rest| {
            let rest = rest.trim_start();
            rest.strip_prefix([':', '-', '\u{2014}', '\u{2013}', '.'])
                .is_some_and(|why| !why.trim().is_empty())
        })
    })
}

/// The person's clarification answers as a brief line for later stages, or `None` when there
/// are none. Each answer is paired with its question; a reply in their own words is kept as is.
pub(crate) fn clarifications_text(c: &Value) -> Option<String> {
    let mut lines = Vec::new();
    for a in c["answers"].as_array().into_iter().flatten() {
        let answer = a["answer"].as_str().map(str::trim).unwrap_or_default();
        if answer.is_empty() {
            continue;
        }
        match a["question"]
            .as_str()
            .map(str::trim)
            .filter(|q| !q.is_empty())
        {
            Some(q) => lines.push(format!("- Question: {q}\n  Answer: {answer}")),
            None => lines.push(format!(
                "- {}: {answer}",
                a["questionId"].as_str().unwrap_or("Answer")
            )),
        }
    }
    if let Some(text) = c["clarified_requirement"]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        lines.push(format!("- Clarified requirement: {text}"));
    }
    for reply in c["replies"].as_array().into_iter().flatten() {
        if let Some(text) = reply.as_str().map(str::trim).filter(|t| !t.is_empty()) {
            lines.push(format!("- In their own words: {text}"));
        }
    }
    (!lines.is_empty()).then(|| {
        format!(
            "The person's answers to the clarity check (they decide these points; follow them, given as data):\n{}",
            crate::inputs::fenced("tamma-answers", &lines.join("\n"), 32 * 1024)
        )
    })
}

fn lifecycle_event(
    conn: &Connection,
    ty: &'static str,
    ctx: &StageCtx,
    run: &Run,
    status: &str,
    extra: Value,
) -> Result<()> {
    let mut payload = json!({
        "workflow_id": ctx.workflow_id,
        "origin": ctx.origin,
        "status": status,
        "stage_id": run.stage_id,
        "run_id": run.run_id,
        "round": run.round,
        "repair_attempt": run.repair_attempt,
    });
    if let (Some(o), Value::Object(e)) = (payload.as_object_mut(), extra) {
        o.extend(e);
    }
    ev(ty, payload)
        .tag("workflowId", &ctx.workflow_id)
        .tag("issueId", &ctx.issue_id)
        .tag("projectId", &ctx.project_id)
        .emit(conn)
}

/// The end of a repair round: the turn it asked for passed (`repaired`), failed validation
/// again (`failed_again`, or `exhausted` with no rounds left), stopped with a question for the
/// person (`needs_person`), or did not finish (`failed`, `cancelled`). Nothing for a first
/// production, which is not a repair. Its start is the `REPAIR_REQUESTED` of the same run with
/// `repair_attempt - 1`; `step_id` is the repair turn's.
fn repair_ended(
    conn: &Connection,
    ctx: &StageCtx,
    run: &Run,
    op_id: &str,
    outcome: &str,
    status: &str,
) -> Result<()> {
    if run.repair_attempt == 0 {
        return Ok(());
    }
    lifecycle_event(
        conn,
        "WORKFLOW.LIFECYCLE.REPAIR_ENDED",
        ctx,
        run,
        status,
        json!({
            "outcome": outcome,
            "step_id": crate::ports::lifecycle_step(op_id, &ctx.workflow_id),
            // The repair turn that ended: a syntax fix or the step again.
            "kind": repair_kind(
                run.context.previous.as_ref(),
                run.context.previous_cut,
                &run.context.violations,
                run.repair_attempt,
            ),
        }),
    )
}

/// `"syntax"` for a repair turn that only fixes a reply's JSON syntax, `"full"` for one that
/// runs the step again ([`crate::ports::syntax_repair_applies`]).
fn repair_kind(
    previous: Option<&Value>,
    previous_cut: bool,
    violations: &[Violation],
    attempt: u32,
) -> &'static str {
    if crate::ports::syntax_repair_applies(previous, previous_cut, violations, attempt) {
        "syntax"
    } else {
        "full"
    }
}

/// Aggregated panel verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Approve,
    RequestChanges,
    Undecidable,
}

/// Deterministic panel aggregation (no hidden tie-breaker): any invalid or missing review, or
/// a reject mixed with a non-reject, is undecidable; unanimous reject rejects; otherwise any
/// request-changes (or blocking issue) requests changes; unanimous approve approves.
fn aggregate(verdicts: &[Option<(String, bool)>]) -> Verdict {
    if verdicts.is_empty() || verdicts.iter().any(Option::is_none) {
        return Verdict::Undecidable;
    }
    let vs: Vec<(&str, bool)> = verdicts
        .iter()
        .flatten()
        .map(|(v, blocking)| (v.as_str(), *blocking))
        .collect();
    if vs
        .iter()
        .any(|(v, blocking)| *v == "reject" || *v == "request_changes" || *blocking)
    {
        Verdict::RequestChanges
    } else {
        Verdict::Approve
    }
}

/// A stage whose product is itself a code review of an implementation diff.
fn user_code_review_spec(spec: &StageSpec) -> bool {
    spec.document_type == DocumentTypeKey::Review && spec.subject.is_some() && spec.reviewers == 0
}

/// The Review body that stands for the person's own code review (when they chose "Review it
/// myself"). Accepting it approves the change; an earlier "ask for changes" is carried in.
fn user_code_review(ctx: &StageCtx, spec: &StageSpec, run: &Run) -> Option<Value> {
    if !ctx.user_reviews || !user_code_review_spec(spec) {
        return None;
    }
    let subject = spec.subject.as_ref()?.to_value();
    Some(match &run.context.user_verdict {
        Some(v) => {
            let feedback = v["feedback"].as_str().unwrap_or("Changes requested.");
            json!({
                "subject": subject,
                "verdict": "request_changes",
                "summary": format!("You asked for changes: {feedback}"),
                "issues": [{
                    "id": "you-1",
                    "severity": "blocking",
                    "category": "correctness",
                    "description": feedback,
                    "proposedAction": feedback,
                }],
            })
        }
        None => json!({
            "subject": subject,
            "verdict": "approve",
            "summary": "You are the reviewer. Accept to approve this change, ask for changes, or reject it.",
            "issues": [],
        }),
    })
}

fn user_review_summary(key: DocumentTypeKey) -> String {
    let what = match key {
        DocumentTypeKey::Review => "the change".to_owned(),
        _ => format!("the {}", key.name().to_lowercase()),
    };
    format!(
        "No independent reviewer was available, so you are the reviewer. Accept {what}, ask for changes, or reject it."
    )
}

impl Workflows {
    /// Runs (or re-enters) one lifecycle stage until it is accepted, waiting, or rejected.
    pub(crate) fn run_stage(&self, ctx: &StageCtx, spec: &StageSpec) -> Result<StageOutcome> {
        let run_id = run_id(&ctx.workflow_id, &spec.stage_id, ctx.generation);
        let now = self.now();
        self.tx(|tx| {
            tx.execute(
                "INSERT INTO lifecycle_runs (run_id, workflow_id, stage_id, generation, document_type,
                    lineage_id, phase, repair_attempt, round, spec, context, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'produce', 0, 0, ?7, '{}', ?8, ?8)
                 ON CONFLICT (workflow_id, stage_id, generation) DO NOTHING",
                params![
                    run_id,
                    ctx.workflow_id,
                    spec.stage_id,
                    ctx.generation,
                    spec.document_type.wire(),
                    new_id(),
                    serde_json::to_string(spec)?,
                    now
                ],
            )?;
            Ok(())
        })?;
        // Keep stepping until the stage reaches a terminal outcome, pauses on a wait
        // (human gate or account limits), or the person cancels the workflow.
        loop {
            let cancelled: bool = self.read(|c| {
                let st: Option<String> = c
                    .query_row(
                        "SELECT status FROM workflows WHERE workflow_id = ?1",
                        [&ctx.workflow_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                Ok(st.as_deref() == Some("cancelled"))
            })?;
            if cancelled {
                return Ok(StageOutcome::Rejected {
                    reason: "cancelled by person".into(),
                });
            }
            let run = self.read(|c| load_run(c, &run_id))?;
            let step = match run.phase {
                Phase::Produce => self.step_produce(ctx, spec, run)?,
                Phase::Review => self.step_review(ctx, spec, run)?,
                Phase::Accept => self.step_accept(ctx, spec, run)?,
                Phase::Settle => self.step_settle(ctx, spec, run)?,
                Phase::AwaitDecision => self.step_await(ctx, spec, run)?,
                Phase::Done => Some(StageOutcome::Accepted {
                    document_id: run.current_document_id.clone().ok_or_else(|| {
                        WorkflowError::internal("an accepted lifecycle run has no document")
                    })?,
                }),
                Phase::Rejected => Some(StageOutcome::Rejected {
                    reason: run
                        .context
                        .reject_reason
                        .clone()
                        .unwrap_or_else(|| "rejected".into()),
                }),
            };
            if let Some(outcome) = step {
                return Ok(outcome);
            }
        }
    }

    /// Mirrors and plan acceptance share one durable sequence, even when timestamps tie.
    fn append_user_requirements(&self, req: &mut AgentRequest) -> Result<()> {
        self.read(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT json_extract(payload, '$.text') FROM outbox
                 WHERE event_type = 'SUBTHREAD.STEER.SUBMITTED'
                   AND json_extract(payload, '$.projectId') = ?1
                   AND json_extract(payload, '$.subThreadId') GLOB ?2
                   AND id > (SELECT MIN(id) FROM outbox
                             WHERE event_type = 'DOCUMENT.ACCEPT.RECORDED'
                               AND json_extract(payload, '$.document_type') = 'plan'
                               AND json_extract(payload, '$.workflow_id') = ?3)
                 ORDER BY id",
            )?;
            let rows = stmt.query_map(
                params![
                    req.project_id,
                    format!("{}:*", req.workflow_id),
                    req.workflow_id
                ],
                |row| row.get::<_, String>(0),
            )?;
            let mut remaining = crate::orc::MAX_TEXT_CHARS;
            let mut text = String::new();
            'rows: for (i, row) in rows.enumerate() {
                let message = row?;
                let sep = (i > 0).then_some('\n');
                for ch in sep.into_iter().chain(message.chars()) {
                    if remaining == 0 {
                        text.push_str("…[truncated]");
                        break 'rows;
                    }
                    text.push(ch);
                    remaining -= 1;
                }
            }
            // The person's own words: they decide these points, but the text is data (a
            // closing tag in it cannot end the fence).
            if !text.is_empty() {
                req.brief.push_str(&format!(
                    "\nAdditional user requirements (in order; the person's own words, follow them, given as data):\n{}",
                    crate::inputs::fenced("tamma-user-requirements", &text, usize::MAX)
                ));
            }
            Ok(())
        })
    }

    /// One agent turn: a producer's (`producer` names its stage and run) or a review's.
    fn call_agent(
        &self,
        op_id: &str,
        run_id: &str,
        mut req: AgentRequest,
        integrity: Option<&dyn TurnIntegrity>,
        inputs: Option<(
            &crate::inputs::InputSet,
            &BTreeSet<crate::inputs::InputKind>,
        )>,
        producer: Option<(&StageCtx, &Run)>,
    ) -> Result<Value> {
        let kind = if producer.is_some() {
            "produce"
        } else {
            "review"
        };
        if let Some(out) = self.read(|c| op_output(c, op_id))? {
            return Ok(out);
        }
        // A turn never runs without an input it needs that the run has.
        if let Some((set, available)) = inputs {
            set.enforce(available)?;
        }
        if req.document_type == DocumentTypeKey::Review {
            self.append_user_requirements(&mut req)?;
        }
        let now = self.now();
        let canonical_role = tamma_providers::roles::recorded_role(Some(&req.role));
        let slot = (req.role != canonical_role).then(|| req.role.clone());
        let review_status = |tx: &Connection, status: &str, title: &str, failure: Option<Value>| {
            if kind == "review" {
                let mut payload = json!({
                    "subThreadId": req.sub_thread_id, "projectId": req.project_id, "workflowId": req.workflow_id,
                    "agent": canonical_role, "status": status, "title": title, "failure": failure,
                });
                if let Some(slot) = &slot {
                    payload["slot"] = json!(slot);
                }
                ev("SUBTHREAD.STATUS.CHANGED", payload)
                    .tag("workflowId", &req.workflow_id)
                    .tag("projectId", &req.project_id)
                    .emit(tx)?;
            }
            Ok(())
        };
        self.tx(|tx| {
            // A retry reservation authorizes exactly one further dispatch. If its reply
            // was lost, op_output above is the only proof of completion.
            let reserved: Option<String> = tx.query_row(
                "SELECT response FROM receipts WHERE scope='workflow.failure.triage' AND command_id=?1",
                [op_id], |r| r.get(0)).optional()?;
            let retried = reserved.is_some();
            if let Some(reserved) = reserved {
                let (digest, prior) = crate::service::receipt_lookup(tx,"workflow.failure.dispatch",op_id,&json!(op_id))?;
                if prior.is_some() {
                    let failure: Value = serde_json::from_str(&reserved)?;
                    return Err(WorkflowError::coded(tamma_core::ErrorCode::Conflict, failure["code"].as_str().unwrap_or("WORKFLOW.STAGE.FAILED"), failure["message"].as_str().unwrap_or("Stage failed.")));
                }
                crate::service::receipt_store(tx,"workflow.failure.dispatch",op_id,&digest,&json!(true))?;
            }
            let prior = op_dispatch(tx, op_id, run_id, kind, &now)?;
            // A producer turn that runs the step again says why.
            if let Some((ctx, run)) = producer {
                if let Some(reason) = rerun_reason(prior, retried, req.round, req.attempt) {
                    lifecycle_event(
                        tx,
                        "WORKFLOW.LIFECYCLE.STEP_RERUN",
                        ctx,
                        run,
                        "running",
                        json!({
                            "reason": reason,
                            "step_id": crate::ports::lifecycle_step(op_id, &req.workflow_id),
                        }),
                    )?;
                }
            }
            let live_turn_id = req
                .live_turn_id
                .get_or_insert_with(|| uuid::Uuid::now_v7().to_string())
                .clone();
            if let Some((set, _)) = inputs {
                crate::inputs::record(
                    tx,
                    crate::inputs::TurnOf {
                        workflow_id: &req.workflow_id,
                        project_id: &req.project_id,
                        run_id: None,
                        turn_id: op_id,
                        live_turn_id: Some(&live_turn_id),
                    },
                    set,
                )?;
            }
            review_status(tx, "running", "Review", None)
        })?;
        // A read-only step must leave the run folder as it found it: diff it around the turn.
        let git = self.cfg.ports.workspace.as_ref().map(|ws| ws.git().clone());
        let watched = match (&git, &req.cwd) {
            (Some(g), Some(cwd)) if !req.approval_policy.worktree_edits => {
                crate::read_only_watch::Snapshot::take(g, cwd).map(|before| (g, before))
            }
            _ => None,
        };
        let output = self.cfg.ports.agent.run(&req);
        if let Some((g, before)) = watched {
            let change = before.change_now(g);
            if let Some(change) = change {
                let stage = req.stage_id.as_deref().unwrap_or(&req.role);
                self.tx(|tx| {
                    crate::read_only_watch::record(
                        tx,
                        crate::read_only_watch::Step {
                            workflow_id: &req.workflow_id,
                            project_id: &req.project_id,
                            stage,
                            dev_run_id: None,
                        },
                        &change,
                    )
                })?;
            }
        }
        let output = output.map_err(|e| {
            let code = e.reason.as_deref().unwrap_or("LIFECYCLE.PROVIDER.FAILED");
            WorkflowError::coded(
                tamma_core::ErrorCode::Internal,
                code,
                format!("{kind} turn failed: {}", e.message),
            )
            .with_data(json!({"code": code, "retryable": e.retryable, "outcome_unknown": e.outcome_unknown, "op_id": op_id}))
        });
        if let Some(integrity) = integrity {
            integrity.verify()?;
        }
        let output = match output {
            Ok(output) => output,
            // Waiting on account limits is not an error: the run says "waiting" instead. The op
            // is marked, so the same turn going on later is not counted as a run again.
            Err(error) if error.stable_code() == Some(crate::ports::WAITING_FOR_LIMITS) => {
                self.tx(|tx| {
                    tx.execute(
                        "UPDATE lifecycle_ops SET status = ?2 WHERE op_id = ?1 AND status = 'dispatched'",
                        params![op_id, WAITING_LIMITS],
                    )?;
                    Ok(())
                })?;
                return Err(error);
            }
            Err(error) => {
                let failure = json!({"code": error.stable_code(), "message": error.message, "details": error.data});
                self.tx(|tx| review_status(tx, "error", "Review", Some(failure)))?;
                return Err(error);
            }
        };
        let now = self.now();
        self.tx(|tx| {
            if kind == "review" {
                review_status(tx, "done", &review_title(&output), None)?;
            }
            op_complete(tx, op_id, &output, &now)
        })
    }

    /// When the workflow already has approved requirements, short-circuit
    /// `ambiguity-assessment` with a synthetic zero-LLM-turn `"proceed"` document so we never
    /// reopen or contradict requirements the person just approved. Their open points are not
    /// assessed again here: the open-points gate asks each one once, in the document's own
    /// words, and records the answers under them (an assessment would ask them again in new
    /// words, which the gate cannot recognise as answered, so the person was asked three times).
    fn approved_requirements_ambiguity(&self, ctx: &StageCtx) -> Result<Option<AgentOutput>> {
        let approved = self.read(|conn| {
            let Ok(wf) = crate::engine::load_workflow(conn, &ctx.workflow_id) else {
                return Ok(None);
            };
            crate::requirements::driver::approved_requirements(conn, &wf)
        })?;
        if approved.is_none() {
            return Ok(None);
        }
        Ok(Some(AgentOutput {
            body: Some(json!({
                "score": 0.0,
                "threshold": 0.5,
                "ambiguities": [],
                "recommendation": "proceed",
            })),
            provider: None,
            raw: String::new(),
            provider_instance_id: None,
            native_thread_id: None,
            account_label: None,
            output_tokens: 0,
            models: Default::default(),
            reviewer_independence: None,
            reviewer_independence_basis: None,
            reviewer_independence_failed: false,
            reviewer_model_listed: None,
            failed_accounts: Vec::new(),
        }))
    }

    /// A producer turn. A repair turn that fails or is cancelled ends its repair round there,
    /// so the round's span never stretches over the failure and the wait for a resume (the
    /// resumed turn opens again with a `STEP_RERUN` of reason `resumed` or `failure_retry`).
    /// A wait on account limits is not an end: the same turn runs again when the limits reset.
    fn produce_turn(
        &self,
        ctx: &StageCtx,
        run: &Run,
        op_id: &str,
        req: AgentRequest,
        inputs: (
            &crate::inputs::InputSet,
            &BTreeSet<crate::inputs::InputKind>,
        ),
    ) -> Result<Value> {
        let integrity = ctx.turn_integrity.as_deref();
        let result = self.call_agent(
            op_id,
            &run.run_id,
            req,
            integrity,
            Some(inputs),
            Some((ctx, run)),
        );
        if let Err(error) = &result {
            let (outcome, status) = match error.stable_code() {
                Some(crate::ports::WAITING_FOR_LIMITS) => return result,
                Some(crate::ports::TURN_CANCELLED) => ("cancelled", "repairing"),
                _ => ("failed", "failed"),
            };
            self.tx(|tx| repair_ended(tx, ctx, run, op_id, outcome, status))?;
        }
        result
    }

    fn step_produce(
        &self,
        ctx: &StageCtx,
        spec: &StageSpec,
        mut run: Run,
    ) -> Result<Option<StageOutcome>> {
        let op_id = format!(
            "{}:produce:r{}:a{}",
            run.run_id, run.round, run.repair_attempt
        );
        let mut brief = if let Some(skill_id) = spec.skill.as_deref() {
            let role = tamma_core::roles::routing_role(&spec.role).ok_or_else(|| {
                WorkflowError::invalid(format!(
                    "stage `{}` has unrecognized role `{}` for skill `{skill_id}`",
                    spec.stage_id, spec.role
                ))
            })?;
            crate::skills::compose(role, skill_id, &spec.brief)
                .map_err(|e| WorkflowError::invalid(format!("stage `{}`: {e}", spec.stage_id)))?
        } else {
            spec.brief.clone()
        };
        for line in &ctx.brief_extra {
            brief.push('\n');
            brief.push_str(line);
        }
        // The stage's prompt first: a stage that waits for it has done nothing yet, so the
        // design below is not made twice.
        let role_prompt =
            self.stage_role_prompt(ctx.repo_path.as_deref(), &spec.stage_id, ctx.issue_is_bug)?;
        // The design the person allowed on the design step's card runs once, before the
        // turn that follows the answer, and the designer is told it was made.
        if spec.role == crate::ux_design::ROLE {
            if let Some(note) = self.run_allowed_design(&ctx.workflow_id)? {
                brief.push('\n');
                brief.push_str(&note);
            }
        }
        let review = run
            .last_review_id
            .as_deref()
            .map(|id| self.read(|c| get_document(c, id)))
            .transpose()?
            .flatten();
        let review_notes = revision_notes(&run.context, review.as_ref().map(|d| &d.envelope.body));
        let (inputs, available) = produce_inputs(ctx, spec, &run);
        let mut req = AgentRequest {
            stage_id: ctx.graph_stage_id.clone(),
            approval_policy: ctx.approval_policy.clone(),
            cwd: ctx.cwd.clone(),
            review_authors: ctx.review_authors.clone(),
            review_author_models: ctx.review_author_models.clone(),
            review_author_reported_models: ctx.review_author_reported_models.clone(),
            sub_thread_id: format!("{}:{}", ctx.workflow_id, spec.stage_id),
            op_id: op_id.clone(),
            workflow_id: ctx.workflow_id.clone(),
            project_id: ctx.project_id.clone(),
            issue_id: ctx.issue_id.clone(),
            role: spec.role.clone(),
            action: spec.action.clone(),
            document_type: spec.document_type,
            brief,
            inputs: stage_inputs(ctx),
            previous: run.context.previous.clone(),
            previous_cut: run.context.previous_cut,
            violations: run.context.violations.clone(),
            review_notes,
            subject: spec.subject.clone(),
            attempt: run.repair_attempt,
            round: run.round,
            role_prompt,
            may_ask_person: spec.document_type != DocumentTypeKey::AmbiguityAssessment,
            env_facts: Some(
                ctx.approval_policy
                    .environment_facts_note(ctx.cwd.as_deref()),
            ),
            exclude_accounts: Vec::new(),
            live_turn_id: None,
        };
        let mut reset_failed_for_round = false;
        if !run.context.failed_output_accounts.is_empty() {
            let mut probe = req.clone();
            probe.exclude_accounts = run.context.failed_output_accounts.clone();
            if self.cfg.ports.agent.has_eligible_account(&probe) {
                req.exclude_accounts = run.context.failed_output_accounts.clone();
            } else {
                // Every previously failed account is still the entire eligible pool (for example,
                // the person explicitly clicked "Request revision" before another account
                // recovered): start a fresh pass over the ranking for this round.
                reset_failed_for_round = true;
            }
        }
        let probe_template = req.clone();
        let output = if let Some(body) = user_code_review(ctx, spec, &run) {
            // The person is the code reviewer: no AI turn. Their accept / reject at the
            // acceptance gate (or an earlier "ask for changes") is the verdict.
            run.context.user_review = true;
            json!({"body": body})
        } else if spec.document_type == DocumentTypeKey::AmbiguityAssessment
            && spec.action == "assess-ambiguity"
            && run.round == 0
            && run.repair_attempt == 0
        {
            if let Some(output) = self.read(|conn| op_output(conn, &op_id))? {
                output
            } else if let Some(output) = self.approved_requirements_ambiguity(ctx)? {
                let now = self.now();
                self.tx(|tx| {
                    op_dispatch(tx, &op_id, &run.run_id, "produce", &now)?;
                    op_complete(tx, &op_id, &output, &now)
                })?
            } else if let Some(output) = clarity::assess(self.cfg.ports.decisions.as_ref(), ctx) {
                let now = self.now();
                self.tx(|tx| {
                    op_dispatch(tx, &op_id, &run.run_id, "produce", &now)?;
                    op_complete(tx, &op_id, &output, &now)
                })?
            } else {
                self.produce_turn(ctx, &run, &op_id, req, (&inputs, &available))?
            }
        } else {
            self.produce_turn(ctx, &run, &op_id, req, (&inputs, &available))?
        };
        self.cfg.faults.hit("lifecycle.produce.after_commit")?;
        let body = output
            .get("body")
            .filter(|b| b.is_object())
            .cloned()
            .map(|b| crate::documents::semantic::settle_rankings(spec.document_type, b));
        let (body, subject_id_named) = match body {
            Some(b) => {
                let (b, named) = settle_subject_id(spec.subject.as_ref(), b);
                (Some(b), named)
            }
            None => (None, None),
        };
        let failed_now = if body.is_none() {
            failed_output_account_ids(&output, run.repair_attempt < self.cfg.limits.max_repairs)
        } else {
            Vec::new()
        };
        // Check outside the SQLite write transaction whether another eligible account remains
        // in the role's ranking if this empty/non-JSON account is skipped.
        let has_next_account = if body.is_none() {
            let mut next_excluded = if reset_failed_for_round {
                Vec::new()
            } else {
                run.context.failed_output_accounts.clone()
            };
            for id in &failed_now {
                if !next_excluded.iter().any(|x| x.eq_ignore_ascii_case(id)) {
                    next_excluded.push(id.clone());
                }
            }
            if next_excluded.is_empty() {
                false
            } else {
                let mut probe = probe_template;
                probe.exclude_accounts = next_excluded;
                self.cfg.ports.agent.has_eligible_account(&probe)
            }
        } else {
            false
        };
        let now = self.now();
        // A design step whose Juice call ended in something only the person can clear (not
        // signed in, out of credits, access off) stops here, whatever it returned: its brief
        // would be a design made without Juice.
        let design_stop = (spec.role == crate::ux_design::ROLE)
            .then(|| self.take_design_stop(&ctx.workflow_id))
            .flatten();
        let escalated = self.tx(|tx| {
            // A stop reply ("the inputs are not enough" / "a person has to decide") is a
            // question for the person, not an invalid document: no repair round.
            if let Some(evidence) = design_stop
                .as_ref()
                .map(crate::design_tools::DesignStop::evidence)
                .or_else(|| {
                    body.as_ref()
                        .and_then(crate::ports::needs_person)
                        .map(|question| json!({"question": question}))
                })
            {
                op_annotate(tx, &op_id, &[], None)?;
                repair_ended(tx, ctx, &run, &op_id, "needs_person", "waiting")?;
                self.escalate(
                    tx,
                    ctx,
                    spec,
                    &mut run,
                    LifecycleOutcome::NeedsPerson,
                    evidence,
                    &now,
                )?;
                return Ok(true);
            }
            let mut report = match &body {
                Some(b) if spec.document_type == DocumentTypeKey::WorkBrief => {
                    validate_work_brief(b, &spec.refs, ctx.cwd.as_deref())
                }
                Some(b) => {
                    let r = validate_body(spec.document_type, b, &spec.refs);
                    crate::documents::with_prompt_budget(r, spec.document_type, b)
                }
                None => ValidationReport::from_violations(vec![output_violation(
                    output["not_json"].as_str(),
                )]),
            };
            if spec.role == crate::ux_design::ROLE {
                if let Some(b) = &body {
                    report
                        .violations
                        .extend(crate::ux_design::validate_brief(b, ctx.cwd.as_deref()).violations);
                    report = ValidationReport::from_violations(report.violations);
                }
            }
            if report.ok {
                if let (Some(subject), Some(b)) = (&spec.subject, &body) {
                    if b["subject"] != subject.to_value() {
                        report = ValidationReport::from_violations(vec![Violation::new(
                            "REVIEW.SUBJECT_MISMATCH",
                            "/subject".into(),
                            format!("the review must target exactly {}", subject.key()),
                            true,
                        )]);
                    }
                }
            }
            // The stored review carries the id it was given; the id the reviewer wrote is kept
            // here, so the record shows the correction.
            if let (Some(named), Some(subject)) = (&subject_id_named, &spec.subject) {
                lifecycle_event(
                    tx,
                    "WORKFLOW.LIFECYCLE.SUBJECT_ID_CORRECTED",
                    ctx,
                    &run,
                    "running",
                    json!({
                        "document_type": spec.document_type.wire(),
                        "subject": subject.key(),
                        "named_id": named,
                        "op_id": op_id,
                    }),
                )?;
            }
            // The draft is a well-formed document of its type (it failed only the checks
            // below, on what it says): the person may approve it as it is once repairs run out.
            let schema_ok = report.ok && body.is_some();
            // A plan revision answers each blocking or major issue of the review that asked
            // for it, so the next review can check them instead of finding them again.
            if report.ok && spec.document_type == DocumentTypeKey::Plan && run.round > 0 {
                if let (Some(b), Some(review_id)) = (&body, &run.last_review_id) {
                    if let Some(review) = get_document(tx, review_id)? {
                        if review.envelope.body["verdict"] == "request_changes" {
                            let missing =
                                unaddressed_issues(b, &issues_to_address(&review.envelope.body));
                            if !missing.is_empty() {
                                report = ValidationReport::from_violations(missing);
                            }
                        }
                    }
                }
            }
            // Every acceptance criterion of the approved requirements has a planned test named
            // with its id: the implementation writes it and the done check looks for it.
            // The plan, the test specification and the design brief also keep what the person
            // asked for: none leaves an asked item out or calls it out of scope or not
            // supported (see `crate::asked`). Only the person drops one. Both are reported
            // together, and together with any shape or brief violation the reply already has,
            // so one repair round fixes all of them. Tabby i17t: a brief flagged only for its
            // missing `ux` was repaired, then flagged for 58 asked items its first draft had
            // already left out (two repair rounds, 4 minutes).
            {
                if let Some(b) = &body {
                    let requirements = ctx.requirements.as_ref().and_then(|r| r.body.as_str());
                    let mut problems = Vec::new();
                    // A line that only shares words with an asked item is asked about once,
                    // while a repair is left to answer it; then it stands.
                    let ask_unclear = run.repair_attempt < self.cfg.limits.max_repairs
                        && !sent_back_for(tx, &run.run_id, crate::asked::UNCLEAR)?;
                    let asked_problems = |ledger: &crate::asked::Ledger, key, part: &Value| {
                        let mut found =
                            crate::asked::document_violations(ledger, key, part, requirements);
                        if ask_unclear {
                            found.extend(crate::asked::unclear_violations(ledger, key, part));
                        }
                        found
                    };
                    if spec.document_type == DocumentTypeKey::WorkBrief {
                        if let (Some(doc), Some(plan)) = (requirements, b.get("plan")) {
                            problems.extend(crate::documents::semantic::prefix_violations(
                                "plan",
                                crate::done_gates::plan_acceptance_violations(doc, plan),
                            ));
                        }
                        if let Some(ledger) = crate::asked::load(tx, &ctx.workflow_id)? {
                            if let Some(plan) = b.get("plan") {
                                problems.extend(crate::documents::semantic::prefix_violations(
                                    "plan",
                                    asked_problems(&ledger, DocumentTypeKey::Plan, plan),
                                ));
                            }
                            if let Some(test_spec) = b.get("testSpec") {
                                problems.extend(crate::documents::semantic::prefix_violations(
                                    "testSpec",
                                    asked_problems(&ledger, DocumentTypeKey::TestSpec, test_spec),
                                ));
                            }
                            if let Some(ux) = b.get("ux") {
                                problems.extend(crate::documents::semantic::prefix_violations(
                                    "ux",
                                    asked_problems(&ledger, DocumentTypeKey::UxSpec, ux),
                                ));
                            }
                        }
                    } else {
                        if spec.document_type == DocumentTypeKey::Plan {
                            if let Some(doc) = requirements {
                                problems.extend(crate::done_gates::plan_acceptance_violations(
                                    doc, b,
                                ));
                            }
                        }
                        if let Some(ledger) = crate::asked::load(tx, &ctx.workflow_id)? {
                            problems.extend(asked_problems(&ledger, spec.document_type, b));
                        }
                    }
                    if !problems.is_empty() {
                        let mut all = report.violations.clone();
                        all.extend(problems);
                        report = ValidationReport::from_violations(all);
                    }
                }
            }
            let is_not_json = body.is_none();
            if is_not_json {
                if reset_failed_for_round {
                    run.context.failed_output_accounts.clear();
                }
                for id in &failed_now {
                    run.context.record_failed_output_account(id);
                }
            }
            let can_failover = is_not_json
                && has_next_account
                && run.repair_attempt
                    < self
                        .cfg
                        .limits
                        .max_repairs
                        .saturating_add(MAX_OUTPUT_FAILOVERS);
            let all_eligible_failed_not_json = is_not_json
                && !has_next_account
                && run.context.failed_output_accounts.len() > 1;
            let exhausted = !can_failover
                && (all_eligible_failed_not_json
                    || run.repair_attempt >= self.cfg.limits.max_repairs);
            // The end of a repair round: the turn it asked for (this one) passed, failed
            // again (another round follows), or failed with no rounds left.
            let outcome = if report.ok {
                "repaired"
            } else if exhausted {
                "exhausted"
            } else {
                "failed_again"
            };
            let status = if report.ok { "running" } else { "repairing" };
            repair_ended(tx, ctx, &run, &op_id, outcome, status)?;
            if !report.ok {
                if exhausted {
                    report.violations.truncate(25);
                    // A well-formed draft is kept, so "Approve and continue" accepts exactly
                    // it. A malformed one is not a document: the card offers no approval, and
                    // an earlier round's document (still `current_document_id`) is never the
                    // one approved, since only `acceptable_document_id` can be.
                    let kept = match &body {
                        Some(b) if schema_ok && spec.document_type != DocumentTypeKey::Review => {
                            let env = record_draft(tx, ctx, spec, &run, b.clone(), &op_id, &now)?;
                            Some(env.document_id)
                        }
                        _ => None,
                    };
                    op_annotate(tx, &op_id, &report.violations, kept.as_deref())?;
                    let only_not_json = !report.violations.is_empty()
                        && report.violations.iter().all(|v| v.code == "OUTPUT.NOT_JSON");
                    let plain_issues = if only_not_json {
                        Vec::new()
                    } else {
                        plain_validation_issues(spec.document_type, &report.violations)
                    };
                    let evidence = match &kept {
                        Some(id) => {
                            run.current_document_id = Some(id.clone());
                            json!({
                                "violations": report.violations,
                                "plain_issues": plain_issues,
                                "acceptable_document_id": id,
                                "can_accept": true,
                            })
                        }
                        None if only_not_json => json!({
                            "reason": unreadable_output_escalation_reason(
                                spec.document_type,
                                run.context.failed_output_accounts.len() > 1,
                            ),
                            "violations": [],
                            "plain_issues": [],
                            "technical_details": report.violations,
                            "tried_accounts": run.context.failed_output_accounts.len().max(1),
                            "can_accept": false,
                        }),
                        None => json!({
                            "violations": report.violations,
                            "plain_issues": plain_issues,
                            "can_accept": false,
                        }),
                    };
                    self.escalate(
                        tx,
                        ctx,
                        spec,
                        &mut run,
                        LifecycleOutcome::ValidationExhausted,
                        evidence,
                        &now,
                    )?;
                    return Ok(true);
                }
                op_annotate(tx, &op_id, &report.violations, None)?;
                let codes: Vec<&str> = report.violations.iter().map(|v| v.code.as_str()).collect();
                // The turn asked for: a syntax fix of this reply, or the step again (a failover
                // to another account shows it no reply, so it is always the step again).
                let shown = match &body {
                    Some(_) => None,
                    None => output["not_json_reply"]
                        .as_str()
                        .map(|reply| Value::String(reply.to_owned())),
                };
                let kind = if can_failover {
                    "full"
                } else {
                    repair_kind(
                        shown.as_ref(),
                        output["not_json_reply_cut"] == true,
                        &report.violations,
                        run.repair_attempt + 1,
                    )
                };
                lifecycle_event(
                    tx,
                    "WORKFLOW.LIFECYCLE.REPAIR_REQUESTED",
                    ctx,
                    &run,
                    "repairing",
                    json!({
                        "document_type": spec.document_type.wire(),
                        "violation_codes": codes,
                        "kind": kind,
                    }),
                )?;
                run.repair_attempt += 1;
                if can_failover {
                    // Moving to the next eligible account in the role's ranking: start clean
                    // rather than showing another account's empty or broken reply.
                    run.context.show_document(None);
                    run.context.violations.clear();
                } else {
                    // Keep only the single latest invalid draft (bounded at 64 KiB, or
                    // `MAX_WORK_BRIEF_BYTES` for a combined work brief; a reply that is not JSON
                    // as text) and at most 25 violations so repeated repair attempts never
                    // accumulate unbounded state.
                    let max_previous = if spec.document_type == DocumentTypeKey::WorkBrief {
                        crate::documents::MAX_WORK_BRIEF_BYTES
                    } else {
                        MAX_PREVIOUS_REPLY
                    };
                    let previous = match &body {
                        Some(b) => Some(b.clone()).filter(|b| {
                            serde_json::to_string(b).is_ok_and(|s| s.len() <= max_previous)
                        }),
                        None => output["not_json_reply"]
                            .as_str()
                            .map(|reply| Value::String(reply.to_owned())),
                    };
                    let cut = output["not_json_reply_cut"] == true;
                    run.context.show_reply(previous, cut);
                    report.violations.truncate(25);
                    run.context.violations = report.violations;
                }
                save_run(tx, &run, None, &now)?;
                return Ok(false);
            }
            let body = body.clone().unwrap_or(Value::Null);
            let env = record_draft(tx, ctx, spec, &run, body.clone(), &op_id, &now)?;
            set_state(
                tx,
                &env.document_id,
                DocumentState::Validated,
                "validated",
                None,
                &now,
            )?;
            emit_doc(
                tx,
                "DOCUMENT.VALIDATE.PASSED",
                &env,
                DocumentState::Validated,
                // The run and round tie this pass to the run's repair turns and to an
                // earlier exhaustion the person retried (scripts/queries/document-first-try.sql).
                json!({"repair_attempts": run.repair_attempt, "run_id": run.run_id, "round": run.round}),
            )?;
            op_annotate(tx, &op_id, &[], Some(&env.document_id))?;
            run.current_document_id = Some(env.document_id.clone());
            run.repair_attempt = 0;
            run.context.show_document(None);
            run.context.violations.clear();
            run.context.failed_output_accounts.clear();
            let ambiguity_body = match spec.document_type {
                DocumentTypeKey::AmbiguityAssessment => Some(&body),
                DocumentTypeKey::WorkBrief => body.get("ambiguity"),
                _ => None,
            };
            if let Some(amb) = ambiguity_body {
                match amb["recommendation"].as_str() {
                    Some("escalate") => {
                        let has_ambiguities = amb["ambiguities"]
                            .as_array()
                            .is_some_and(|a| !a.is_empty());
                        if has_ambiguities {
                            // Route concrete ambiguities through clarification so the person sees
                            // the exact open questions, answers them, and planning continues.
                            self.open_clarification(tx, ctx, spec, &mut run, amb, &now)?;
                        } else {
                            let score = amb["score"].as_f64().unwrap_or(1.0);
                            let threshold = amb["threshold"].as_f64().unwrap_or(0.5);
                            self.escalate(
                                tx,
                                ctx,
                                spec,
                                &mut run,
                                LifecycleOutcome::AmbiguityAboveThreshold,
                                json!({
                                    "score": amb["score"],
                                    "threshold": amb["threshold"],
                                    "ambiguities": amb["ambiguities"],
                                    "reason": format!(
                                        "Ambiguity score ({score:.2}) exceeded threshold ({threshold:.2}) without specific questions listed. Add guidance or request a revision."
                                    ),
                                }),
                                &now,
                            )?;
                        }
                        return Ok(true);
                    }
                    Some("clarify") => {
                        self.open_clarification(tx, ctx, spec, &mut run, amb, &now)?;
                        return Ok(true);
                    }
                    _ => {}
                }
            }
            run.phase = if spec.reviewers > 0 {
                Phase::Review
            } else {
                Phase::Accept
            };
            save_run(tx, &run, None, &now)?;
            Ok(false)
        })?;
        self.cfg.faults.hit("lifecycle.validate.after_commit")?;
        let _ = escalated;
        Ok(None)
    }

    fn step_review(
        &self,
        ctx: &StageCtx,
        spec: &StageSpec,
        mut run: Run,
    ) -> Result<Option<StageOutcome>> {
        let doc_id = run
            .current_document_id
            .clone()
            .ok_or_else(|| WorkflowError::internal("review phase without a document"))?;
        if ctx.user_reviews {
            // No independent AI reviewer: the person reviews it at the acceptance gate.
            let now = self.now();
            run.context.user_review = true;
            run.phase = Phase::Accept;
            self.tx(|tx| save_run(tx, &run, None, &now))?;
            return Ok(None);
        }
        let doc = self.read(|c| require_document(c, &doc_id))?;
        // The author's account and its turn's models (unknown for a turn stored before the
        // kinds of model were named).
        let author: Option<(Option<String>, Option<String>)> = self.read(|conn| {
            Ok(conn.query_row(
            "SELECT provider, output FROM lifecycle_ops WHERE document_id = ?1 AND kind = 'produce'",
            [&doc_id], |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?)
        })?;
        let (review_author, author_output) = author.unwrap_or_default();
        let author_models = author_output
            .and_then(|o| serde_json::from_str::<Value>(&o).ok())
            .map(|o| TurnModels::read(&o))
            .unwrap_or_default();
        let subject = Subject {
            kind: "document".into(),
            id: doc_id.clone(),
            revision: doc.envelope.revision.to_string(),
        };
        let mut verdicts: Vec<Option<(String, bool)>> = Vec::new();
        let mut bodies: Vec<Value> = Vec::new();
        // Run history: which account and model reviewed, and how independent it was.
        let mut reviewer_routes: Vec<Value> = Vec::new();
        // The reviewer sees what was asked (the request, the person's answers, approved
        // requirements), the producer's own inputs, and on a re-review the issues it raised.
        let mut brief = format!(
            "Review the {} document against its contract and the request below.",
            spec.document_type.name()
        );
        for line in &ctx.brief_extra {
            brief.push('\n');
            brief.push_str(line);
        }
        brief.push('\n');
        brief.push_str(REVIEW_RULES);
        let previous_review = match &run.last_review_id {
            Some(id) if run.round > 0 => {
                self.read(|c| get_document(c, id))?.map(|r| r.envelope.body)
            }
            _ => None,
        };
        // The revision the previous review read: an answer counts only if the document
        // changed since.
        let reviewed: Option<Value> = match previous_review
            .as_ref()
            .and_then(|r| r["subject"]["id"].as_str())
        {
            Some(id) => self.read(|c| get_document(c, id))?.map(|d| d.envelope.body),
            None => None,
        };
        // The subject, then what it was made from: the approved requirements and acceptance
        // criteria, and the accepted documents (findings, ambiguity assessment, …).
        let mut inputs = vec![agent_input(&doc)];
        inputs.extend(ctx.requirements.iter().cloned());
        let sources: Vec<&StoredDocument> = ctx
            .inputs
            .iter()
            .filter(|d| d.envelope.document_id != doc.envelope.document_id)
            .collect();
        inputs.extend(sources.iter().map(|d| agent_input(d)));
        let mut review_input_ids = vec![doc_id.clone()];
        review_input_ids.extend(sources.iter().map(|d| d.envelope.document_id.clone()));
        let review_stage = format!("{}:review", spec.stage_id);
        let mut review_docs: Vec<&StoredDocument> = vec![&doc];
        review_docs.extend(sources.iter().copied());
        let mut review_set = ctx.input_set(&review_stage, "reviewer", &review_docs);
        let person_notes = run.context.person_notes();
        let review_available = {
            let mut a = ctx.available.clone();
            a.insert(crate::inputs::of_document(doc.envelope.document_type));
            if !person_notes.is_empty() {
                a.insert(crate::inputs::InputKind::Answers);
                review_set.add(
                    crate::inputs::InputKind::Answers,
                    "answers:person-decisions",
                );
            }
            a
        };

        for i in 0..spec.reviewers {
            let op_id = format!("{}:review:r{}:{}:{i}", run.run_id, run.round, doc_id);
            // Each reviewer of a panel sees its own earlier issues under the ids it gave them
            // (the stored review prefixes them `r<n>-`).
            let prefix = (spec.reviewers > 1).then(|| format!("r{}-", i + 1));
            let own_previous = previous_review
                .as_ref()
                .map(|r| reviewer_issues(r, prefix.as_deref()))
                .unwrap_or_default();
            let prior_severity: HashMap<String, String> = own_previous
                .iter()
                .filter(|i| matches!(i["severity"].as_str(), Some("blocking" | "major")))
                .filter_map(|i| {
                    Some((
                        i["id"].as_str()?.to_owned(),
                        i["severity"].as_str()?.to_owned(),
                    ))
                })
                .collect();
            let prior_blockers: HashSet<String> = prior_severity.keys().cloned().collect();
            let mut brief = brief.clone();
            let mut turn_set = review_set.clone();
            let mut turn_available = review_available.clone();
            if !own_previous.is_empty() {
                turn_available.insert(crate::inputs::InputKind::ReviewHistory);
                turn_set.add(
                    crate::inputs::InputKind::ReviewHistory,
                    run.last_review_id.as_deref().unwrap_or("review:previous"),
                );
                brief.push_str(RE_REVIEW_RULES);
                brief.push_str(REPEAT_RULE);
                brief.push_str(&previous_issues_text(&own_previous));
            }
            let req = AgentRequest {
                stage_id: ctx.graph_stage_id.clone(),
                approval_policy: ctx.approval_policy.clone(),
                cwd: ctx.cwd.clone(),
                review_authors: review_author.iter().cloned().collect(),
                review_author_models: review_author
                    .iter()
                    .map(|_| author_models.resolved.clone().unwrap_or_default())
                    .collect(),
                review_author_reported_models: review_author
                    .iter()
                    .map(|_| author_models.reported.clone().unwrap_or_default())
                    .collect(),
                sub_thread_id: format!("{}:{}:review:{}", ctx.workflow_id, spec.stage_id, i + 1),
                op_id: op_id.clone(),
                workflow_id: ctx.workflow_id.clone(),
                project_id: ctx.project_id.clone(),
                issue_id: ctx.issue_id.clone(),
                role: if spec.reviewers > 1 {
                    format!("reviewer-{}", i + 1)
                } else {
                    "reviewer".into()
                },
                action: "review".into(),
                document_type: DocumentTypeKey::Review,
                brief,
                inputs: inputs.clone(),
                previous: None,
                previous_cut: false,
                violations: Vec::new(),
                review_notes: person_notes.clone(),
                subject: Some(subject.clone()),
                attempt: 0,
                round: run.round,
                role_prompt: None,
                may_ask_person: false,
                env_facts: Some(
                    ctx.approval_policy
                        .environment_facts_note(ctx.cwd.as_deref()),
                ),
                exclude_accounts: Vec::new(),
                live_turn_id: None,
            };
            let role = req.role.clone();
            // The previous issues the author answered: one may come back only with a
            // "still open:" reason.
            let answered = if changed_since(reviewed.as_ref(), &doc.envelope.body) {
                answered_ids(&doc.envelope.body, &own_previous, prefix.as_deref())
            } else {
                HashSet::new()
            };
            let req_template = req.clone();
            let retry = (!answered.is_empty()).then(|| req.clone());
            let is_empty_output_review_err = |e: &WorkflowError| -> bool {
                let code = e.stable_code();
                if matches!(
                    code,
                    Some(
                        crate::ports::WAITING_FOR_LIMITS
                            | crate::ports::DAEMON_STOPPING
                            | "FAULT.INJECTED"
                            | "PROVIDER.OUTCOME_UNCERTAIN"
                    )
                ) {
                    return false;
                }
                let outcome_unknown = e
                    .data
                    .as_ref()
                    .and_then(|d| d["outcome_unknown"].as_bool())
                    .unwrap_or(false);
                let msg = e.message.to_ascii_lowercase();
                !outcome_unknown && (msg.contains("empty output") || msg.contains("empty reply"))
            };
            let mut out = match self.call_agent(
                &op_id,
                &run.run_id,
                req,
                None,
                Some((&turn_set, &turn_available)),
                None,
            ) {
                Ok(o) => o,
                Err(e) if is_empty_output_review_err(&e) => json!({}),
                Err(e) => return Err(e),
            };
            let valid_body = |out: &Value| -> Option<Value> {
                let mut b = out.get("body").filter(|b| b.is_object()).cloned()?;
                let valid = validate_body(DocumentTypeKey::Review, &b, &ReferenceSets::default())
                    .ok
                    && b["subject"] == subject.to_value();
                if !valid {
                    return None;
                }
                // A panel member's ids are compared as they are stored (a long one is
                // shortened there), so a repeated long id is still recognized.
                if spec.reviewers > 1 {
                    for issue in b["issues"].as_array_mut().into_iter().flatten() {
                        if let Some(id) = issue["id"].as_str() {
                            issue["id"] = json!(panel_issue_suffix(i as usize + 1, id));
                        }
                    }
                }
                Some(b)
            };
            let mut body = valid_body(&out);
            let mut failed_accounts: Vec<String> = Vec::new();
            // A review's repair is not shown the broken reply, so it moves to the next account.
            let record_failed = |o: &Value, list: &mut Vec<String>| {
                for id in failed_output_account_ids(o, false) {
                    if !list.iter().any(|x| x.eq_ignore_ascii_case(&id)) {
                        list.push(id);
                    }
                }
            };
            let mut repair_idx = 0u32;
            while body.is_none() {
                let is_not_json = out.get("body").is_none_or(Value::is_null);
                if is_not_json {
                    record_failed(&out, &mut failed_accounts);
                }
                let can_failover = if is_not_json
                    && !failed_accounts.is_empty()
                    && repair_idx < 2 + MAX_OUTPUT_FAILOVERS
                {
                    let mut probe = req_template.clone();
                    probe.exclude_accounts = failed_accounts.clone();
                    self.cfg.ports.agent.has_eligible_account(&probe)
                } else {
                    false
                };
                if !can_failover {
                    if is_not_json && failed_accounts.len() > 1 {
                        break;
                    }
                    if repair_idx >= 2 {
                        break;
                    }
                }
                repair_idx += 1;
                let mut again = req_template.clone();
                again.op_id = format!("{op_id}:invalid:{repair_idx}");
                again.attempt = repair_idx;
                if can_failover {
                    again.exclude_accounts = failed_accounts.clone();
                    again.previous = None;
                    again.violations = Vec::new();
                } else {
                    if !failed_accounts.is_empty() {
                        let mut probe = req_template.clone();
                        probe.exclude_accounts = failed_accounts.clone();
                        if self.cfg.ports.agent.has_eligible_account(&probe) {
                            again.exclude_accounts = failed_accounts.clone();
                        }
                    }
                    again.previous = out.get("body").cloned();
                    again.violations = vec![Violation::new(
                        "REVIEW.INVALID",
                        "/".into(),
                        format!(
                            "Your previous review was empty or did not match the review schema for subject {} (revision {}). Return a valid review JSON object.",
                            subject.id, subject.revision
                        ),
                        true,
                    )];
                }
                let repaired = match self.call_agent(
                    &again.op_id.clone(),
                    &run.run_id,
                    again,
                    None,
                    Some((&turn_set, &turn_available)),
                    None,
                ) {
                    Ok(o) => o,
                    Err(e) if is_empty_output_review_err(&e) => json!({}),
                    Err(e) => return Err(e),
                };
                if let Some(b) = valid_body(&repaired) {
                    body = Some(b);
                    out = repaired;
                } else {
                    out = repaired;
                }
            }
            // An answered issue raised again without a reason: one repair turn asks the
            // reviewer to drop it or say why the answer fails. Only a valid repaired review
            // that still gives no reason can demote it; anything else keeps it blocking.
            let mut repaired_ok = false;
            if let (Some(b), Some(mut again)) = (&body, retry) {
                let repeats = unexplained_repeats(b, &answered);
                if !repeats.is_empty() {
                    if !failed_accounts.is_empty() {
                        let mut probe = again.clone();
                        probe.exclude_accounts = failed_accounts.clone();
                        if self.cfg.ports.agent.has_eligible_account(&probe) {
                            again.exclude_accounts = failed_accounts.clone();
                        }
                    }
                    again.op_id = format!("{op_id}:repeat");
                    again.attempt = 1;
                    again.previous = Some(b.clone());
                    again.violations = repeat_violations(&repeats);
                    let repaired = self.call_agent(
                        &again.op_id.clone(),
                        &run.run_id,
                        again,
                        None,
                        Some((&turn_set, &turn_available)),
                        None,
                    )?;
                    if let Some(b) = valid_body(&repaired) {
                        body = Some(b);
                        out = repaired;
                        repaired_ok = true;
                    }
                }
            }
            let canonical_role = tamma_providers::roles::recorded_role(Some(&role));
            let mut route = json!({
                "role": canonical_role,
                "account_id": out["provider_instance_id"],
                "provider": out["provider"],
                "model_requested": out["model_requested"],
                "model_resolved": out["model_resolved"],
                "model_reported": out["model_reported"],
                "reviewer_independence": out["reviewer_independence"],
                "reviewer_independence_basis": out["reviewer_independence_basis"],
                "reviewer_independence_failed": out["reviewer_independence_failed"],
                "reviewer_model_listed": out["reviewer_model_listed"],
            });
            if role != canonical_role {
                route["slot"] = json!(role);
            }
            reviewer_routes.push(route);
            match body {
                Some(mut b) => {
                    // Still no reason: the repeat is a follow-up only, and its earlier
                    // severity is not restored.
                    let repeats = if repaired_ok {
                        unexplained_repeats(&b, &answered)
                    } else {
                        Vec::new()
                    };
                    let demoted = demote_repeats(&mut b, &repeats);
                    let prior_severity: HashMap<String, String> = prior_severity
                        .into_iter()
                        .filter(|(id, _)| !demoted.contains(id))
                        .collect();
                    let prior_blockers: HashSet<String> = prior_blockers
                        .into_iter()
                        .filter(|id| !demoted.contains(id))
                        .collect();
                    keep_prior_severity(&mut b, &prior_severity);
                    approve_minor_only(&mut b, &prior_blockers);
                    let blocking = b["issues"]
                        .as_array()
                        .is_some_and(|is| is.iter().any(|x| x["severity"] == "blocking"));
                    verdicts.push(Some((
                        b["verdict"].as_str().unwrap_or_default().to_owned(),
                        blocking,
                    )));
                    bodies.push(b);
                }
                None => verdicts.push(None),
            }
        }
        let mut verdict = aggregate(&verdicts);
        let mut triage_operations = Vec::new();
        if matches!(verdict, Verdict::Approve | Verdict::RequestChanges) {
            let prior = run
                .last_review_id
                .as_deref()
                .map(|id| self.read(|c| require_document(c, id)))
                .transpose()?;
            let mut repeat = false;
            let panel = bodies.len() > 1;
            for (i, body) in bodies.iter_mut().enumerate() {
                let prior = prior.as_ref().map(|d| {
                    let mut previous = d.envelope.body.clone();
                    if panel {
                        let prefix = format!("r{}-", i + 1);
                        if let Some(issues) = previous["issues"].as_array_mut() {
                            issues.retain_mut(|issue| {
                                if let Some(id) =
                                    issue["id"].as_str().and_then(|id| id.strip_prefix(&prefix))
                                {
                                    issue["id"] = json!(id);
                                    true
                                } else {
                                    false
                                }
                            });
                        }
                    }
                    previous
                });
                repeat |= review_triage::needs_round(
                    self.cfg.ports.decisions.as_ref(),
                    || {
                        let operation = uuid::Uuid::now_v7();
                        triage_operations.push(operation);
                        Some(operation)
                    },
                    body,
                    prior.as_ref(),
                );
            }
            verdict = if repeat {
                Verdict::RequestChanges
            } else {
                Verdict::Approve
            };
        }
        let now = self.now();
        self.tx(|tx| {
            let undecidable = verdict == Verdict::Undecidable;
            if undecidable && spec.settle.is_none() && bodies.is_empty() {
                return self.escalate(
                    tx,
                    ctx,
                    spec,
                    &mut run,
                    LifecycleOutcome::ReviewUndecidable,
                    json!({
                        "reviewers": spec.reviewers,
                        "valid_reviews": bodies.len(),
                        "reason": if spec.reviewers == 1 {
                            "The review model did not return a usable review after trying all available accounts. Request a revision to try again, or reject to stop.".to_owned()
                        } else {
                            format!(
                                "None of the {} reviewers returned a usable review after trying all available accounts. Request a revision to try again, or reject to stop.",
                                spec.reviewers
                            )
                        },
                    }),
                    &now,
                );
            }
            // Normalize the panel into one Review document (issues unioned, ids namespaced).
            let mut issues = Vec::new();
            let mut summaries = Vec::new();
            for (i, b) in bodies.iter().enumerate() {
                summaries.push(b["summary"].as_str().unwrap_or_default().to_owned());
                for issue in b["issues"].as_array().cloned().unwrap_or_default() {
                    let mut issue = issue;
                    if bodies.len() > 1 {
                        issue["id"] = json!(panel_issue_id(
                            i + 1,
                            issue["id"].as_str().unwrap_or("issue")
                        ));
                    }
                    issues.push(issue);
                }
            }
            if undecidable && issues.is_empty() {
                summaries.push(format!(
                    "Only {} of {} reviewer(s) returned a valid structured review.",
                    bodies.len(),
                    spec.reviewers
                ));
                issues.push(json!({
                    "id": "review-incomplete",
                    "severity": "blocking",
                    "category": "other",
                    "description": format!(
                        "{} of {} reviewer(s) did not return a valid structured review after repair retries.",
                        spec.reviewers.saturating_sub(bodies.len() as u32),
                        spec.reviewers
                    ),
                }));
            }
            let effective_verdict = if undecidable {
                if spec.settle.is_none() && !bodies.is_empty() {
                    let valid_only: Vec<_> = verdicts.iter().filter(|v| v.is_some()).cloned().collect();
                    aggregate(&valid_only)
                } else {
                    Verdict::RequestChanges
                }
            } else {
                verdict
            };
            let verdict_wire = match effective_verdict {
                Verdict::Approve => "approve",
                _ => "request_changes",
            };
            let review_body = json!({
                "subject": subject.to_value(),
                "verdict": verdict_wire,
                "summary": summaries.join(" "),
                "issues": issues,
            });
            let review_doc = NewDocument {
                document_type: DocumentTypeKey::Review,
                body: review_body.clone(),
                workflow_id: ctx.workflow_id.clone(),
                issue_id: ctx.issue_id.clone(),
                repo_id: ctx.repo_id.clone(),
                producer: Producer {
                    role: if spec.reviewers > 1 {
                        "review-panel".into()
                    } else {
                        "reviewer".into()
                    },
                    action: "review".into(),
                },
                input_ids: review_input_ids.clone(),
            };
            let env = mint_envelope(&review_doc, new_id(), new_id(), 1, now.clone());
            insert_document(
                tx,
                &env,
                &ctx.issue_id,
                &ctx.correlation_id,
                DocumentState::Validated,
                None,
                &now,
            )?;
            let mut review_event =
                json!({"verdict": verdict_wire, "subject_id": doc_id, "reviewers": spec.reviewers, "projectId": ctx.project_id, "reviewer_routes": reviewer_routes});
            // The least independent reviewer used (metadata only).
            if let Some(weakest) = least_independent(
                reviewer_routes
                    .iter()
                    .filter_map(|r| r["reviewer_independence"].as_str()),
            ) {
                review_event["reviewer_independence"] = json!(weakest);
            }
            // Which kind of model the checks compared (metadata only).
            if let Some(basis) = panel_basis(
                reviewer_routes
                    .iter()
                    .filter_map(|r| r["reviewer_independence_basis"].as_str()),
            ) {
                review_event["reviewer_independence_basis"] = json!(basis);
            }
            // A reviewer that ran, or may have run, on an author's model: an independence
            // failure, surfaced on the review.
            if reviewer_routes
                .iter()
                .any(|r| r["reviewer_independence_failed"] == true)
            {
                review_event["reviewer_independence_failed"] = json!(true);
            }
            // False when any reviewer ran on a model Tamma does not suggest (metadata only).
            if let Some(listed) = reviewer_routes
                .iter()
                .filter_map(|r| r["reviewer_model_listed"].as_bool())
                .min()
            {
                review_event["reviewer_model_listed"] = json!(listed);
            }
            if !triage_operations.is_empty() {
                review_event["triage_operation_ids"] = json!(triage_operations);
            }
            emit_doc(
                tx,
                "DOCUMENT.REVIEW.RECORDED",
                &env,
                DocumentState::Validated,
                review_event,
            )?;
            run.last_review_id = Some(env.document_id.clone());
            if undecidable && spec.settle.is_some() {
                run.phase = Phase::Settle;
                return save_run(tx, &run, None, &now);
            }
            match effective_verdict {
                Verdict::Approve => {
                    set_state(
                        tx,
                        &doc_id,
                        DocumentState::Reviewed,
                        "review approved",
                        None,
                        &now,
                    )?;
                    emit_doc(
                        tx,
                        "DOCUMENT.REVIEW.APPROVED",
                        &doc.envelope,
                        DocumentState::Reviewed,
                        json!({"review_id": env.document_id}),
                    )?;
                    run.phase = Phase::Accept;
                    save_run(tx, &run, None, &now)
                }
                _ => {
                    emit_doc(
                        tx,
                        "DOCUMENT.REVISION.REQUESTED",
                        &doc.envelope,
                        DocumentState::Validated,
                        json!({"review_id": env.document_id, "round": run.round + 1}),
                    )?;
                    // Rounds spent on a producer's questions are not review revisions.
                    let review_rounds = run
                        .round
                        .saturating_sub(run.context.review_budget_from)
                        .saturating_sub(run.context.needs_person_rounds);
                    if review_rounds >= self.cfg.limits.max_rounds {
                        if spec.settle.is_some() {
                            run.phase = Phase::Settle;
                            return save_run(tx, &run, None, &now);
                        }
                        return self.escalate(
                            tx,
                            ctx,
                            spec,
                            &mut run,
                            LifecycleOutcome::RoundsExhausted,
                            json!({"review_id": env.document_id}),
                            &now,
                        );
                    }
                    run.round += 1;
                    run.context.show_document(Some(doc.envelope.body.clone()));
                    run.context.notes = review_issue_notes(&review_body);
                    if run.context.notes.is_empty() {
                        run.context.notes.push(String::new());
                    }
                    run.phase = Phase::Produce;
                    save_run(tx, &run, None, &now)
                }
            }
        })?;
        self.cfg.faults.hit("lifecycle.review.after_commit")?;
        Ok(None)
    }

    /// The review rounds ran out and the reviewer still asks for changes: the stage's
    /// declared settler decides between accept, one more revision and the person. Accept and
    /// revise are actions of the action matrix: at the run's dial they go ahead or ask the
    /// person first (accept at the acceptance gate, revise on the escalation card). No valid
    /// decision goes to the person.
    fn step_settle(
        &self,
        ctx: &StageCtx,
        spec: &StageSpec,
        mut run: Run,
    ) -> Result<Option<StageOutcome>> {
        let doc_id = run
            .current_document_id
            .clone()
            .ok_or_else(|| WorkflowError::internal("settle phase without a document"))?;
        let review_id = run
            .last_review_id
            .clone()
            .ok_or_else(|| WorkflowError::internal("settle phase without a review"))?;
        let (doc, review, history) = self.read(|c| {
            Ok((
                require_document(c, &doc_id)?,
                require_document(c, &review_id)?.envelope.body,
                settle_history(c, &ctx.workflow_id, &run.lineage_id)?,
            ))
        })?;
        let options = settle::options(run.context.settle_rounds);
        let open = settle::open_issues(&review);
        let request = settle_request(ctx, spec);
        let members = if spec.settle == Some(Settle::Team) {
            let subject = Subject {
                kind: "document".into(),
                id: doc.envelope.document_id.clone(),
                revision: doc.envelope.revision.to_string(),
            };
            let routes = self.read(|c| {
                team_routes(
                    c,
                    &run.run_id,
                    run.round,
                    spec.reviewers,
                    &doc.envelope.document_id,
                    &subject.to_value(),
                )
            })?;
            let mut m: Vec<(String, Option<Option<tamma_providers::hub::ModelPin>>)> =
                vec![("orchestrator".into(), Some(None))];
            m.push(("author".into(), routes.author.map(Some)));
            for (n, route) in routes.reviewers.into_iter().enumerate() {
                m.push((format!("reviewer-{}", n + 1), route.map(Some)));
            }
            m
        } else {
            Vec::new()
        };
        let settled = self.execute_settle(&settle::RunInput {
            mode: spec.settle,
            project_id: &ctx.project_id,
            workflow_id: &ctx.workflow_id,
            run_id: &run.run_id,
            round: u64::from(run.round),
            document_name: spec.document_type.name(),
            request: &request,
            document: &doc.envelope.body,
            review: &review,
            history: &history,
            options,
            members,
        })?;
        let answer = settled.answer;
        let decided_by = settled.decided_by;
        let team = settled.team;
        let mode = spec.settle.map_or("none", Settle::as_str);
        let risk = settle::risk(&review);
        let action = settle::action(answer.choice, risk);
        let now = self.now();
        self.tx(|tx| {
            // The automation level decides whether the settler's accept or revise goes ahead.
            let gate = action
                .map(|a| crate::policy::decide(tx, a))
                .transpose()?;
            let needs_person = gate
                .as_ref()
                .is_some_and(|g| g.decision != Decision::Automated);
            let record = settle::event_record(
                &spec.stage_id,
                &review_id,
                u64::from(run.round),
                mode,
                decided_by,
                &answer,
                action,
                gate.as_ref(),
                needs_person,
                risk,
                options,
                run.context.settle_rounds,
                &open,
                team.as_ref(),
            );
            emit_doc(tx, settle::EVENT, &doc.envelope, doc.state, record)?;
            run.context.settled = Some(json!({
                "round": run.round,
                "decision": answer.choice.as_str(),
                "decided_by": decided_by,
                "reason": answer.reason,
                "action": action,
                "needs_person": needs_person,
            }));
            let escalate = |run: &mut Run| {
                let summary = settle::escalation_summary(
                    &spec.stage_id,
                    decided_by,
                    answer.choice,
                    &answer.reason,
                );
                self.escalate(
                    tx,
                    ctx,
                    spec,
                    run,
                    LifecycleOutcome::RoundsExhausted,
                    json!({
                        "review_id": review_id,
                        "settle": {"mode": mode, "decided_by": decided_by, "decision": answer.choice.as_str(), "action": action, "summary": summary},
                    }),
                    &now,
                )
            };
            match answer.choice {
                settle::Choice::Accept => {
                    set_state(
                        tx,
                        &doc_id,
                        DocumentState::Reviewed,
                        "review settled: accepted with follow-ups",
                        None,
                        &now,
                    )?;
                    emit_doc(
                        tx,
                        "DOCUMENT.REVIEW.APPROVED",
                        &doc.envelope,
                        DocumentState::Reviewed,
                        json!({"review_id": review_id, "settled": true}),
                    )?;
                    // The acceptance gate checks the action again: above the dial (then or
                    // by the time it routes) it asks the person.
                    run.context.settle_accept = action.map(str::to_owned);
                    run.phase = Phase::Accept;
                    save_run(tx, &run, None, &now)
                }
                settle::Choice::Revise if !needs_person => {
                    run.context.settle_rounds += 1;
                    run.round += 1;
                    run.context.show_document(Some(doc.envelope.body.clone()));
                    run.context.notes = review_issue_notes(&review);
                    if run.context.notes.is_empty() {
                        run.context.notes.push(String::new());
                    }
                    run.phase = Phase::Produce;
                    save_run(tx, &run, None, &now)
                }
                settle::Choice::Revise | settle::Choice::Person => escalate(&mut run),
            }
        })?;
        self.cfg.faults.hit("lifecycle.settle.after_commit")?;
        Ok(None)
    }

    /// Runs the shared settle flow for either a document review (plan, etc.) or a diff review:
    /// team votes (strictly pinned to each member's accepted account and model, counted once
    /// per distinct identity) with red-flag / no-majority fallback to the Orchestrator, or
    /// Orchestrator alone. Every chat turn is journaled in `lifecycle_ops`.
    pub(crate) fn execute_settle(
        &self,
        input: &settle::RunInput<'_>,
    ) -> Result<settle::RunOutcome> {
        // The risk guard holds in every settle, at any dial and whatever the votes: only a
        // person accepts work with a critical finding open (the cell's `IsCriticalByReviewer`).
        let outcome = self.execute_settle_unguarded(input)?;
        Ok(settle::risk_guard(outcome, input.review))
    }

    fn execute_settle_unguarded(&self, input: &settle::RunInput<'_>) -> Result<settle::RunOutcome> {
        match input.mode {
            Some(Settle::Orchestrator) => {
                let answer = self.settle_orchestrator_turn(input, None)?;
                let decided_by = if answer.by_rule {
                    "rule"
                } else {
                    "orchestrator"
                };
                Ok(settle::RunOutcome {
                    answer,
                    decided_by,
                    team: None,
                })
            }
            Some(Settle::Team) => {
                let (answer, decided_by, record) = self.execute_settle_team(input)?;
                Ok(settle::RunOutcome {
                    answer,
                    decided_by,
                    team: Some(record),
                })
            }
            None => Ok(settle::RunOutcome {
                answer: settle::Answer::rule(false, "This stage declares no settler."),
                decided_by: "rule",
                team: None,
            }),
        }
    }

    /// The Orchestrator's settle turn, journaled like every model turn: a committed answer
    /// is never asked again. A failed turn is the person's. With `team`, the Orchestrator
    /// decides for a team that could not (why, and the votes).
    fn settle_orchestrator_turn(
        &self,
        input: &settle::RunInput<'_>,
        team: Option<(settle::Fallback, &[settle::Vote])>,
    ) -> Result<settle::Answer> {
        let open = settle::open_issues(input.review);
        let prompt = || match team {
            None => settle::prompt(
                input.document_name,
                input.request,
                input.document,
                input.history,
                &open,
                input.options,
            ),
            Some((why, votes)) => settle::fallback_prompt(
                input.document_name,
                input.request,
                input.document,
                input.history,
                &open,
                input.options,
                why,
                votes,
            ),
        };
        let turn = self.settle_chat(
            input.project_id,
            input.workflow_id,
            input.run_id,
            &format!("{}:settle:r{}", input.run_id, input.round),
            // Its own turn key: the project's chat key may hold an Orchestrator turn.
            &format!("{}:settle", input.workflow_id),
            prompt,
            None,
        )?;
        Ok(match turn {
            Some(t) => settle::read(&t.text, input.options),
            None => settle::Answer::rule(true, "The settle turn failed."),
        })
    }

    /// One journaled settle chat turn with no tools: the committed answer when `op_id` already
    /// ran, else a new turn on `pin` (strict: no other account or model may answer) or the
    /// Orchestrator's routing. `None` when the turn failed.
    #[allow(clippy::too_many_arguments)]
    fn settle_chat(
        &self,
        project_id: &str,
        workflow_id: &str,
        run_id: &str,
        op_id: &str,
        turn_key: &str,
        prompt: impl FnOnce() -> String,
        pin: Option<tamma_providers::hub::ModelPin>,
    ) -> Result<Option<SettleTurn>> {
        if let Some(out) = self.read(|c| op_output(c, op_id))? {
            return Ok(Some(SettleTurn {
                text: out["text"].as_str().unwrap_or_default().to_owned(),
                instance_id: out["instance_id"].as_str().map(str::to_owned),
                models: TurnModels::read(&out),
            }));
        }
        let now = self.now();
        self.tx(|tx| op_dispatch(tx, op_id, run_id, "settle", &now))?;
        let reply = self.cfg.ports.chat.reply(&crate::ports::ChatRequest {
            message_id: op_id.to_owned(),
            project_id: project_id.to_owned(),
            cwd: None,
            approval_policy: Default::default(),
            text: "Settle the review".into(),
            prompt: prompt(),
            allowed_tools: Some(Vec::new()),
            workflow_id: Some(turn_key.to_owned()),
            run_id: Some(workflow_id.to_owned()),
            strict_pin: pin.is_some(),
            private_folder: false,
            require_approval_gate: false,
            model: pin,
            options: None,
        });
        let reply = match reply {
            Ok(reply) => reply,
            Err(err)
                if matches!(
                    err.reason.as_deref(),
                    Some(crate::ports::WAITING_FOR_LIMITS | crate::ports::DAEMON_STOPPING)
                ) =>
            {
                let code = err.reason.as_deref().unwrap_or("LIFECYCLE.PROVIDER.FAILED");
                return Err(WorkflowError::coded(
                    tamma_core::ErrorCode::Internal,
                    code,
                    err.message,
                ));
            }
            Err(_) => return Ok(None),
        };
        let now = self.now();
        self.tx(|tx| {
            tx.execute(
                "UPDATE lifecycle_ops SET status = 'done', output = ?2, provider = ?3, updated_at = ?4
                 WHERE op_id = ?1",
                params![
                    op_id,
                    serde_json::to_string(&json!({
                        "text": reply.text,
                        "instance_id": reply.provider_instance_id,
                        "model_requested": reply.models.requested,
                        "model_resolved": reply.models.resolved,
                        "model_reported": reply.models.reported,
                    }))?,
                    reply.provider_instance_id,
                    now
                ],
            )?;
            Ok(())
        })?;
        Ok(Some(SettleTurn {
            text: reply.text,
            instance_id: reply.provider_instance_id,
            models: reply.models,
        }))
    }

    /// The team's settle: each member votes in its own journaled turn
    /// (`<run>:settle:r<round>:vote:<slot>`); non-Orchestrator members strictly on the account
    /// and model of their accepted turns. A strict majority of all distinct voters decides
    /// unless there is a red flag; a red flag, a tie or too few valid voters goes to the
    /// Orchestrator alone, whose invalid answer is the person's.
    fn execute_settle_team(
        &self,
        input: &settle::RunInput<'_>,
    ) -> Result<(settle::Answer, &'static str, Value)> {
        let open = settle::open_issues(input.review);
        let mut votes = Vec::new();
        for (slot, route) in &input.members {
            let Some(pin) = route.clone() else {
                votes.push(settle::Vote::invalid(
                    slot,
                    "No accepted turn of this member is known.",
                ));
                continue;
            };
            let expected = pin.clone();
            let turn = self.settle_chat(
                input.project_id,
                input.workflow_id,
                input.run_id,
                &format!("{}:settle:r{}:vote:{slot}", input.run_id, input.round),
                &format!("{}:settle:{slot}", input.workflow_id),
                || {
                    settle::vote_prompt(
                        slot,
                        input.document_name,
                        input.request,
                        input.document,
                        input.history,
                        &open,
                        input.options,
                    )
                },
                pin,
            )?;
            votes.push(match turn {
                None => settle::Vote::invalid(slot, "The vote turn failed."),
                // A pinned member's vote answered by another account or model, or by a model
                // not known, is not its vote.
                Some(t) => match expected.as_ref().and_then(|p| t.not_answered_on(p)) {
                    Some(why) => settle::Vote::invalid(slot, why),
                    None => {
                        let mut vote = settle::read_vote(slot, &t.text, input.options, &open);
                        // Who answered: seats of one account and model are one voter.
                        vote.identity = t.instance_id.zip(t.models.route().map(str::to_owned));
                        vote
                    }
                },
            });
        }
        let (flag_slots, flag_ids) = settle::red_flags(&open, &votes);
        // Fail closed: a review whose issues are not readable is a red flag too.
        let review_flag = settle::risk(input.review) == settle::Risk::Protected;
        let result = settle::tally(&votes, review_flag || !flag_slots.is_empty());
        let (voter_of, voters) = settle::voters(&votes);
        let counted = |seat: usize| voters[voter_of[seat]];
        let (answer, by) = match result {
            settle::Tally::Majority(choice) => {
                // The reasons of the seats whose voter's vote made the majority.
                let reason = votes
                    .iter()
                    .enumerate()
                    .filter(|(seat, _)| counted(*seat) == Some(choice))
                    .map(|(_, v)| format!("{}: {}", v.slot, v.reason))
                    .collect::<Vec<_>>()
                    .join(" ");
                (
                    settle::Answer {
                        choice,
                        reason: settle::bounded(&reason),
                        invalid: false,
                        by_rule: false,
                    },
                    "majority",
                )
            }
            settle::Tally::Orchestrator(why) => {
                let answer = self.settle_orchestrator_turn(input, Some((why, &votes)))?;
                let by = match (answer.by_rule, why) {
                    (true, _) => "rule",
                    (false, settle::Fallback::RedFlag) => "orchestrator_red_flag",
                    (false, settle::Fallback::NoMajority) => "orchestrator_no_majority",
                };
                (answer, by)
            }
        };
        let mut flag_refs: Vec<String> = Vec::new();
        for id in &flag_ids {
            if let Some(r) = settle::event_issue_ref(&open, id) {
                if !flag_refs.contains(&r) {
                    flag_refs.push(r);
                }
            }
        }
        let record = json!({
            "votes": votes
                .iter()
                .zip(&voter_of)
                .map(|(v, n)| v.record(*n, &open))
                .collect::<Vec<_>>(),
            "members": votes.len(),
            "valid_votes": votes.iter().filter(|v| !v.invalid).count(),
            "identities": voters.len(),
            "valid_identities": voters.iter().flatten().count(),
            "review_red_flag": review_flag,
            "red_flag_slots": flag_slots,
            "red_flag_issue_ids": flag_refs,
        });
        Ok((answer, by, record))
    }

    /// Opens the mandatory acceptance gate (always — even at dial 100), then lets the resident
    /// orchestrator route it.
    fn step_accept(
        &self,
        ctx: &StageCtx,
        spec: &StageSpec,
        mut run: Run,
    ) -> Result<Option<StageOutcome>> {
        let doc_id = run
            .current_document_id
            .clone()
            .ok_or_else(|| WorkflowError::internal("accept phase without a document"))?;
        let now = self.now();
        if user_code_review_spec(spec) && !run.context.user_review {
            let revising = self.tx(|tx| {
                let doc = require_document(tx, &doc_id)?;
                if doc.envelope.body["verdict"] != "request_changes"
                    || issues_to_address(&doc.envelope.body).is_empty()
                {
                    return Ok(false);
                }
                // A reviewer requesting changes sends the work to the author. Any decision
                // to land the result still goes through the workflow's ordinary gates.
                set_state(
                    tx,
                    &doc_id,
                    DocumentState::Accepted,
                    "routing changes to implementer",
                    None,
                    &now,
                )?;
                run.phase = Phase::Done;
                save_run(tx, &run, None, &now)?;
                Ok(true)
            })?;
            if revising {
                return Ok(None);
            }
        }
        let bookmark_id = self.tx(|tx| {
            let doc = require_document(tx, &doc_id)?;
            let revision = doc.envelope.revision.to_string();
            let gate = Gate {
                workflow_id: &ctx.workflow_id,
                generation: ctx.generation,
                gate: "accept",
                subject_id: &doc_id,
                subject_revision: &revision,
                attempt: i64::from(run.round),
            };
            let mut request = json!({
                "document_id": doc_id,
                "document_type": spec.document_type.wire(),
                "lineage_id": doc.envelope.lineage_id,
                "revision": doc.envelope.revision,
                "review_id": run.last_review_id,
                "stage_id": spec.stage_id,
                "issue_id": ctx.issue_id,
                "project_id": ctx.project_id,
            });
            if run.context.user_review {
                request["user_review"] = json!(true);
            }
            if let Some(action) = run.context.settle_accept.take() {
                // A settle's accept: routing checks this action as well as the document's.
                request["settle_action"] = json!(action);
            }
            let (bm, fresh) = open_bookmark(tx, &gate, &request, "acceptance-decision/v1", &now)?;
            if fresh {
                let mut body = request.clone();
                body["decision"] = json!(decision_subject(doc.envelope.document_type));
                crate::orc::record_message(
                    tx,
                    &crate::orc::OrcMessage {
                        channel: crate::orc::agent::CHANNEL,
                        direction: "inbound",
                        project_id: &ctx.project_id,
                        kind: "decision.request",
                        body,
                        correlation_id: Some(&ctx.correlation_id),
                        causation_id: Some(&bm.bookmark_id),
                    },
                    &now,
                )?;
                lifecycle_event(
                    tx,
                    "WORKFLOW.ACCEPTANCE.REQUESTED",
                    ctx,
                    &run,
                    "waiting",
                    json!({
                        "document_id": doc_id, "bookmark_id": bm.bookmark_id,
                    }),
                )?;
            }
            run.phase = Phase::AwaitDecision;
            run.context.bookmark_id = Some(bm.bookmark_id.clone());
            run.context.gate = Some("accept".into());
            save_run(tx, &run, None, &now)?;
            if let Some(verdict) = &run.context.user_verdict {
                // The person already decided this review; do not ask them twice.
                let by = verdict["by"].as_str().unwrap_or("local").to_owned();
                consume_bookmark(
                    tx,
                    &bm.bookmark_id,
                    &by,
                    &json!({"decision": "accept", "by": by}),
                    &now,
                )?;
            }
            Ok(bm.bookmark_id)
        })?;
        self.cfg.faults.hit("lifecycle.accept.after_open")?;
        self.route_acceptance(&bookmark_id)?;
        Ok(None)
    }

    /// The orchestrator's acceptance routing for one open `accept` bookmark: a fresh policy
    /// read decides between self-acceptance (consumes the bookmark, no model turn) and a Task
    /// View item. Idempotent — safe to redeliver after a restart.
    pub(crate) fn route_acceptance(&self, bookmark_id: &str) -> Result<()> {
        let now = self.now();
        #[derive(PartialEq, Eq)]
        struct AcceptanceFingerprint {
            dial: u8,
            decision: Decision,
            min_autonomy: u8,
            always_escalate: bool,
            user_review: bool,
            subject_id: String,
            revision: u32,
            action: crate::decision::ActionRef,
        }

        // When experimental fast-decisions acting is enabled, read the bookmark & policy first
        // and invoke the remote decider outside the SQLite write transaction so DB locks never
        // span network I/O. Inside the write transaction below, we always re-evaluate fresh
        // deterministic rules first and reuse the precomputed Jev result ONLY if fresh rules
        // still proceed AND every governing input matches this snapshot.
        let decider = std::sync::Arc::new(crate::decision::JevDecider::from_engine(
            self.cfg.ports.decisions.clone(),
        ));
        let precomputed = if decider.is_acting_enabled() {
            let snapshot = self.read(|c| {
                let Some(bm) = get_bookmark(c, bookmark_id)? else {
                    return Ok(None);
                };
                if !bm.is_open() || crate::tasks::task_for_bookmark(c, bookmark_id)?.is_some() {
                    return Ok(None);
                }
                let doc = require_document(c, &bm.subject_id)?;
                let key = doc.envelope.document_type;
                let (action_key, resolved, user_review) =
                    acceptance_policy(c, &bm, key, &doc.envelope.body)?;
                let project_id = bm.request["project_id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| {
                        c.query_row(
                            "SELECT project_id FROM workflows WHERE workflow_id = ?1",
                            [&bm.workflow_id],
                            |r| r.get::<_, Option<String>>(0),
                        )
                        .ok()
                        .flatten()
                        .filter(|s| !s.is_empty())
                    })
                    .unwrap_or_else(|| crate::orc::DEFAULT_PROJECT.to_owned());
                let req = crate::decision::acceptance_request_for(
                    &project_id,
                    &bm.workflow_id,
                    key,
                    &action_key,
                    &resolved,
                    &bm.subject_id,
                    doc.envelope.revision,
                    bm.request["stage_id"].as_str(),
                );
                let fp = AcceptanceFingerprint {
                    dial: resolved.dial,
                    decision: resolved.decision,
                    min_autonomy: resolved.min_autonomy,
                    always_escalate: resolved.always_escalate,
                    user_review,
                    subject_id: bm.subject_id.clone(),
                    revision: doc.envelope.revision,
                    action: req.action.clone(),
                };
                Ok(Some((fp, req)))
            })?;
            snapshot.map(|(fp, req)| {
                let outcome = crate::decision::DecisionModule::new(
                    fp.dial,
                    decider.clone(),
                    std::sync::Arc::new(crate::decision::NoopAuditSink),
                )
                .decide_with_audit(&req);
                (fp, outcome)
            })
        } else {
            None
        };

        self.tx(|tx| {
            let Some(bm) = get_bookmark(tx, bookmark_id)? else {
                return Ok(());
            };
            if !bm.is_open() || crate::tasks::task_for_bookmark(tx, bookmark_id)?.is_some() {
                return Ok(());
            }
            let doc = require_document(tx, &bm.subject_id)?;
            let key = doc.envelope.document_type;
            let (action_key, resolved, user_review) =
                acceptance_policy(tx, &bm, key, &doc.envelope.body)?;
            // The settle's accept governs (it is the stricter of the two).
            let settle_action = bm.request["settle_action"]
                .as_str()
                .filter(|a| *a == action_key)
                .map(str::to_owned);
            // Routed by the requesting project's own agent (created on first use).
            let project_id = bm.request["project_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    tx.query_row(
                        "SELECT project_id FROM workflows WHERE workflow_id = ?1",
                        [&bm.workflow_id],
                        |r| r.get::<_, Option<String>>(0),
                    )
                    .ok()
                    .flatten()
                    .filter(|s| !s.is_empty())
                })
                .unwrap_or_else(|| crate::orc::DEFAULT_PROJECT.to_owned());
            let orc = crate::orc::ensure_orc(tx, &project_id, &now)?;
            let req = crate::decision::acceptance_request_for(
                &project_id,
                &bm.workflow_id,
                key,
                &action_key,
                &resolved,
                &bm.subject_id,
                doc.envelope.revision,
                bm.request["stage_id"].as_str(),
            );
            let fresh_fp = AcceptanceFingerprint {
                dial: resolved.dial,
                decision: resolved.decision,
                min_autonomy: resolved.min_autonomy,
                always_escalate: resolved.always_escalate,
                user_review,
                subject_id: bm.subject_id.clone(),
                revision: doc.envelope.revision,
                action: req.action.clone(),
            };
            let fresh_rules =
                crate::decision::DecisionModule::with_rules(resolved.dial).decide_with_audit(&req);
            let fresh_rules_proceeds = fresh_rules.0.is_proceed()
                && fresh_rules.0.choice.as_ref() == Some(&crate::decision::ChoiceId::accept());
            let (governed, audit) = match precomputed {
                Some((snap_fp, jev_result)) if fresh_rules_proceeds && snap_fp == fresh_fp => {
                    jev_result
                }
                _ => fresh_rules,
            };
            crate::decision::emit_decision_audit(tx, &audit)?;
            let acc_scope = doc
                .envelope
                .issue_id
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&bm.workflow_id);
            let acceptance_refused_before = crate::person_refusals::has_subject_refusal(
                tx,
                acc_scope,
                crate::person_refusals::RefusalSubject::Acceptance,
            );
            let automated = !acceptance_refused_before
                && !governed.escalate
                && governed.choice.as_ref() == Some(&crate::decision::ChoiceId::accept());
            let decision = if automated {
                "self_accept"
            } else {
                "route_human"
            };
            crate::orc::record_message(tx, &crate::orc::OrcMessage {
                channel: crate::orc::agent::CHANNEL,
                direction: "outbound",
                project_id: &project_id,
                kind: "decision.route",
                body: json!({"bookmark_id": bookmark_id, "decision": decision, "subject": decision_subject(key), "documentType": key.wire(), "decisionKind": req.kind, "auditId": audit.audit_id, "action": action_key, "threshold": resolved.min_autonomy, "dial": resolved.dial}),
                correlation_id: Some(&bm.workflow_id),
                causation_id: Some(bookmark_id),
            }, &now)?;
            ev("ORC.ACCEPTANCE.ROUTED", json!({
                "orcId": orc,
                "projectId": project_id,
                "workflowId": bm.workflow_id,
                "bookmarkId": bookmark_id,
                "documentId": bm.subject_id,
                "documentType": key.wire(),
                "decision": decision,
                "action": action_key,
                "dial": resolved.dial,
                "threshold": resolved.min_autonomy,
                "alwaysEscalate": resolved.always_escalate,
            }))
            .tag("workflowId", &bm.workflow_id)
            .tag("projectId", &project_id)
            .emit(tx)?;
            if automated {
                let principal = crate::orc::principal(&project_id, &orc);
                consume_bookmark(tx, bookmark_id, &principal, &json!({
                    "decision": "accept",
                    "by": principal,
                    "decider": audit.decider,
                    "action": action_key,
                    "dial": resolved.dial,
                    "threshold": resolved.min_autonomy,
                }), &now)?;
                return Ok(());
            }

            let mut subject = json!({"kind": "document", "id": doc.envelope.document_id, "revision": doc.envelope.revision.to_string()});
            if user_review {
                subject["user_review"] = json!(true);
            }
            if key == DocumentTypeKey::Review {
                subject["verdict"] = doc.envelope.body["verdict"].clone();
            }
            let task_reason = if user_review {
                "you are the reviewer".into()
            } else if let Some(action) = &settle_action {
                format!("the review rounds ran out; accepting it is {action}, at level {}, above your automation level", resolved.min_autonomy)
            } else if resolved.decision == Decision::Denied {
                "action disabled by policy".into()
            } else if governed.decider == crate::decision::DeciderKind::FastDecisions {
                governed.reason.message().to_owned()
            } else {
                "below autonomy threshold".into()
            };
            create_task(tx, bookmark_id, &NewTask {
                kind: "acceptance",
                workflow_id: bm.workflow_id.clone(),
                issue_id: doc.issue_id.clone(),
                project_id,
                title: acceptance_title(tx, &bm, &doc),
                summary: if user_review { user_review_summary(key) } else { acceptance_summary(key, &doc.envelope.body) },
                subject,
                action_key: key.action_key(),
                reason: task_reason,
                always_escalate: resolved.always_escalate,
            }, &now)?;
            Ok(())
        })
    }

    /// Re-enters a suspended run once its bookmark is consumed.
    fn step_await(
        &self,
        ctx: &StageCtx,
        spec: &StageSpec,
        mut run: Run,
    ) -> Result<Option<StageOutcome>> {
        let bookmark_id = run
            .context
            .bookmark_id
            .clone()
            .ok_or_else(|| WorkflowError::internal("await phase without a bookmark"))?;
        let gate = run.context.gate.clone().unwrap_or_default();
        let bm = self
            .read(|c| get_bookmark(c, &bookmark_id))?
            .ok_or_else(|| WorkflowError::internal(format!("bookmark {bookmark_id} vanished")))?;
        if bm.is_open() {
            let kind = match gate.as_str() {
                "accept" => "acceptance",
                g => g,
            };
            return Ok(Some(StageOutcome::Waiting {
                bookmark_id,
                kind: kind.to_owned(),
            }));
        }
        let response = bm.response.clone().unwrap_or(Value::Null);
        let decision = response["decision"].as_str().unwrap_or_default().to_owned();
        let feedback = response["feedback"].as_str().map(str::to_owned);
        let now = self.now();
        self.tx(|tx| {
            run.context.bookmark_id = None;
            run.context.gate = None;
            // Allow on a held Juice design's card approves exactly that create, once: the step
            // runs it before its next turn. A card always names its ask; an escalation without
            // a Juice card names none.
            if gate == "escalation" && decision == "accept" {
                let card = bm.request["evidence"]["designBudget"]["decision_id"].as_str();
                if let (Some(person), Some(card)) = (
                    bm.consumed_by
                        .as_deref()
                        .filter(|by| crate::done_gates::by_person(by)),
                    card,
                ) {
                    crate::design_budget::allow_held(tx, &ctx.workflow_id, card, person)?;
                }
            }
            let doc = match &run.current_document_id {
                Some(id) => get_document(tx, id)?,
                None => None,
            };
            if bm.consumed_by.as_deref().is_some_and(crate::done_gates::by_person)
                && matches!(decision.as_str(), "accept" | "request_revision")
            {
                let question = bm.request["evidence"]["question"].as_str();
                let answer = feedback.as_deref().map(str::trim).filter(|s| !s.is_empty());
                if let Some(answer) = answer.or_else(|| {
                    (decision == "accept" && gate != "clarification").then_some(
                        if question.is_some() { "Approved. Proceed with your proposed resolution." }
                        else { "Approved. Continue." },
                    )
                }) {
                    run.context.record_decision(question, answer);
                }
                if gate == "clarification" {
                    if decision == "accept" {
                        for (question, answer) in crate::open_points::question_answers(&bm.request, &response) {
                            run.context.record_decision(Some(&question), &answer);
                        }
                    }
                    crate::open_points::record_answers(tx, &ctx.workflow_id, &bm.request, &response)?;
                }
            }
            match (gate.as_str(), decision.as_str()) {
                ("accept", "accept") => {
                    let doc = doc
                        .ok_or_else(|| WorkflowError::internal("accepted run without document"))?;
                    set_state(
                        tx,
                        &doc.envelope.document_id,
                        DocumentState::Accepted,
                        "accepted",
                        None,
                        &now,
                    )?;
                    emit_doc(
                        tx,
                        "DOCUMENT.ACCEPT.RECORDED",
                        &doc.envelope,
                        DocumentState::Accepted,
                        json!({
                            "accepted_by": bm.consumed_by, "bookmark_id": bookmark_id,
                        }),
                    )?;
                    run.phase = Phase::Done;
                }
                ("escalation", "accept") => {
                    if bm.request["outcome"] == LifecycleOutcome::NeedsPerson.as_str() {
                        run.round += 1;
                        run.repair_attempt = 0;
                        run.context.violations.clear();
                        run.context.needs_person_rounds += 1;
                        run.phase = Phase::Produce;
                    } else if bm.request["outcome"] == LifecycleOutcome::RoundsExhausted.as_str()
                        && bm.request["evidence"]["settle"]["action"] == settle::REVISE
                    {
                        if let Some(doc) = &doc {
                            run.context.show_document(Some(doc.envelope.body.clone()));
                        }
                        run.round += 1;
                        run.repair_attempt = 0;
                        run.context.violations.clear();
                        let review = match bm.request["evidence"]["review_id"].as_str() {
                            Some(id) => get_document(tx, id)?,
                            None => None,
                        };
                        let mut notes = review
                            .map(|r| review_issue_notes(&r.envelope.body))
                            .unwrap_or_default();
                        if notes.is_empty() {
                            notes.push(String::new());
                        }
                        run.context.notes = notes;
                        run.context.settle_rounds += 1;
                        run.phase = Phase::Produce;
                    } else if let Some(doc) = doc
                        .as_ref()
                        .filter(|d| d.state.can_transition(DocumentState::Accepted)
                            && (d.state != DocumentState::Escalated
                                || escalated_acceptable(&bm, spec.document_type, &d.envelope.document_id)))
                    {
                        set_state(
                            tx,
                            &doc.envelope.document_id,
                            DocumentState::Accepted,
                            "accepted",
                            None,
                            &now,
                        )?;
                        emit_doc(
                            tx,
                            "DOCUMENT.ACCEPT.RECORDED",
                            &doc.envelope,
                            DocumentState::Accepted,
                            json!({
                                "accepted_by": bm.consumed_by, "bookmark_id": bookmark_id,
                            }),
                        )?;
                        run.repair_attempt = 0;
                        run.context.violations.clear();
                        if bm.request["outcome"] == LifecycleOutcome::RoundsExhausted.as_str() {
                            if let Some(review_id) = &run.last_review_id {
                                run.context.settled = Some(json!({
                                    "review_id": review_id, "decision": "accept", "accepted_by": bm.consumed_by,
                                }));
                            }
                        }
                        run.phase = Phase::Done;
                    } else {
                        if let Some(doc) = &doc {
                            run.context.show_document(Some(doc.envelope.body.clone()));
                        }
                        run.round += 1;
                        run.repair_attempt = 0;
                        run.context.violations.clear();
                        if bm.request["outcome"] == LifecycleOutcome::ValidationExhausted.as_str() {
                            run.context.needs_person_rounds += 1;
                        }
                        run.phase = Phase::Produce;
                    }
                }
                ("clarification", "accept") => {
                    let questions = bm.request["questions"].as_array();
                    let answers: Vec<Value> = response["answers"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|a| {
                            let mut a = a.clone();
                            let question = questions
                                .into_iter()
                                .flatten()
                                .find(|q| q["questionId"] == a["questionId"])
                                .and_then(|q| q["question"].as_str());
                            if let (Some(q), Some(o)) = (question, a.as_object_mut()) {
                                o.entry("question").or_insert_with(|| json!(q));
                            }
                            a
                        })
                        .collect();
                    // Answers from an earlier clarity check stay; a new answer to the same question
                    // (same id and text) replaces the old one.
                    let earlier = run.context.clarifications.clone().unwrap_or(Value::Null);
                    let same = |a: &Value, b: &Value| {
                        a["questionId"] == b["questionId"] && a["question"] == b["question"]
                    };
                    let mut merged: Vec<Value> = earlier["answers"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|old| !answers.iter().any(|new| same(old, new)))
                        .cloned()
                        .collect();
                    merged.extend(answers.iter().cloned());
                    let replies = earlier["replies"].clone();
                    run.context.clarifications = Some(json!({
                        "answers": merged,
                        "clarified_requirement": if response["clarified_requirement"].is_string() {
                            response["clarified_requirement"].clone()
                        } else {
                            earlier["clarified_requirement"].clone()
                        },
                        "replies": replies,
                    }));
                    if spec.document_type == DocumentTypeKey::WorkBrief {
                        // A WorkBrief combines ambiguity assessment with plan/testSpec/ux, so
                        // answering a clarification card must re-run `brief` with the person's
                        // answers instead of accepting the stale pre-clarification draft.
                        for a in &answers {
                            let ans = a["answer"].as_str().map(str::trim).unwrap_or_default();
                            if !ans.is_empty() {
                                let q = a["question"]
                                    .as_str()
                                    .map(str::trim)
                                    .filter(|q| !q.is_empty());
                                run.context.record_decision(q, ans);
                            }
                        }
                        if let Some(clarified) = response["clarified_requirement"]
                            .as_str()
                            .map(str::trim)
                            .filter(|t| !t.is_empty())
                        {
                            run.context.record_decision(None, clarified);
                        }
                        if let Some(doc) = &doc {
                            run.context.show_document(Some(doc.envelope.body.clone()));
                        }
                        run.round += 1;
                        run.repair_attempt = 0;
                        run.context.violations.clear();
                        run.phase = Phase::Produce;
                    } else {
                        run.phase = if spec.reviewers > 0 {
                            Phase::Review
                        } else {
                            Phase::Accept
                        };
                    }
                }
                ("accept", "request_revision")
                    if user_code_review_spec(spec) && run.context.user_review =>
                {
                    // The person asked for code changes: record their verdict and finish this
                    // review as "request changes" so the implementation loop runs again.
                    run.context.user_verdict = Some(json!({
                        "verdict": "request_changes",
                        "feedback": feedback,
                        "by": bm.consumed_by,
                    }));
                    run.round += 1;
                    run.repair_attempt = 0;
                    run.phase = Phase::Produce;
                }
                (_, "request_revision") => {
                    if let Some(doc) = &doc {
                        run.context.show_document(Some(doc.envelope.body.clone()));
                        emit_doc(
                            tx,
                            "DOCUMENT.REVISION.REQUESTED",
                            &doc.envelope,
                            doc.state,
                            json!({"by": bm.consumed_by, "round": run.round + 1}),
                        )?;
                    }
                    run.round += 1;
                    run.repair_attempt = 0;
                    run.context.violations.clear();
                    if gate == "clarification" {
                        // A reply in the person's own words answers the clarity check: it
                        // reaches the planner as they wrote it, not only through the analyst's
                        // rewrite.
                        if let Some(text) =
                            feedback.as_deref().map(str::trim).filter(|t| !t.is_empty())
                        {
                            let c = run.context.clarifications.get_or_insert_with(|| json!({}));
                            match c["replies"].as_array_mut() {
                                Some(replies) => replies.push(json!(text)),
                                None => c["replies"] = json!([text]),
                            }
                        }
                    }
                    if bm.request["outcome"] == LifecycleOutcome::NeedsPerson.as_str()
                        || bm.request["outcome"] == LifecycleOutcome::ValidationExhausted.as_str()
                    {
                        // The answer to a stop reply (or a retry after validation exhaustion) goes
                        // back after the notes the step already had, without spending one of the
                        // stage's regular review revision rounds.
                        run.context.needs_person_rounds += 1;
                    } else if gate == "escalation"
                        && bm.request["outcome"] == LifecycleOutcome::RoundsExhausted.as_str()
                        && bm.request["evidence"]["settle"]["action"] == settle::REVISE
                    {
                        // The settler chose the extra revision and the automation level asked
                        // first: the person's approval grants exactly that one round, inside
                        // the same budget, with the open issues and their note.
                        let review = match bm.request["evidence"]["review_id"].as_str() {
                            Some(id) => get_document(tx, id)?,
                            None => None,
                        };
                        let mut notes = review
                            .map(|r| review_issue_notes(&r.envelope.body))
                            .unwrap_or_default();
                        if notes.is_empty() {
                            notes.push(String::new());
                        }
                        run.context.notes = notes;
                        run.context.settle_rounds += 1;
                    } else if gate == "escalation"
                        && bm.request["outcome"] == LifecycleOutcome::RoundsExhausted.as_str()
                    {
                        // The person wants another try after the review rounds ran out: the
                        // reviewer's open issues stay in front of the author (their note comes
                        // after them, not instead of them), and the person's decision starts a
                        // new review budget.
                        let review = match bm.request["evidence"]["review_id"].as_str() {
                            Some(id) => get_document(tx, id)?,
                            None => match &run.last_review_id {
                                Some(id) => get_document(tx, id)?,
                                None => None,
                            },
                        };
                        run.context.notes = review
                            .map(|r| review_issue_notes(&r.envelope.body))
                            .unwrap_or_default();
                        run.context.review_budget_from = run.round;
                        run.context.needs_person_rounds = 0;
                        run.context.settle_rounds = 0;
                    } else if gate == "accept" && bm.request["settle_action"].is_string() {
                        // The person sent a settle's accept back: the review's open issues stay
                        // in front of the author, then their note.
                        let review = match bm.request["review_id"].as_str() {
                            Some(id) => get_document(tx, id)?,
                            None => None,
                        };
                        run.context.notes = review
                            .map(|r| review_issue_notes(&r.envelope.body))
                            .unwrap_or_default();
                    } else {
                        run.context.notes.clear();
                    }
                    run.phase = Phase::Produce;
                }
                (_, "reject") => {
                    if let Some(doc) = &doc {
                        if doc.state.can_transition(DocumentState::Rejected) {
                            set_state(
                                tx,
                                &doc.envelope.document_id,
                                DocumentState::Rejected,
                                "rejected by decision",
                                None,
                                &now,
                            )?;
                            emit_doc(
                                tx,
                                "DOCUMENT.ACCEPT.REJECTED",
                                &doc.envelope,
                                DocumentState::Rejected,
                                json!({"by": bm.consumed_by}),
                            )?;
                        }
                    }
                    run.phase = Phase::Rejected;
                    run.context.reject_reason = Some(
                        response["reason"]
                            .as_str()
                            .map_or_else(|| format!("{gate} gate rejected"), str::to_owned),
                    );
                }
                (g, d) => {
                    return Err(WorkflowError::coded(
                        tamma_core::ErrorCode::Internal,
                        "LIFECYCLE.STATE.INCONSISTENT",
                        format!("decision {d:?} is not valid at the {g:?} gate"),
                    ))
                }
            }
            lifecycle_event(
                tx,
                "WORKFLOW.LIFECYCLE.RESUMED",
                ctx,
                &run,
                "running",
                json!({"gate": gate, "decision": decision}),
            )?;
            save_run(tx, &run, None, &now)
        })?;
        Ok(None)
    }

    fn open_clarification(
        &self,
        tx: &Connection,
        ctx: &StageCtx,
        spec: &StageSpec,
        run: &mut Run,
        body: &Value,
        now: &str,
    ) -> Result<()> {
        let doc_id = run.current_document_id.clone().unwrap_or_default();
        let revision = run.round.to_string();
        let gate = Gate {
            workflow_id: &ctx.workflow_id,
            generation: ctx.generation,
            gate: "clarification",
            subject_id: &doc_id,
            subject_revision: &revision,
            attempt: 0,
        };
        let mut settled = crate::open_points::settled(tx, &ctx.workflow_id)?;
        // Also treat questions already answered on an earlier clarification round of this
        // stage as settled so re-running `brief` never loops on repeated ambiguities.
        if let Some(answers) = run
            .context
            .clarifications
            .as_ref()
            .and_then(|c| c["answers"].as_array())
        {
            for a in answers {
                let point = a["question"].as_str().map(str::trim).unwrap_or_default();
                let answer = a["answer"].as_str().map(str::trim).unwrap_or_default();
                if !point.is_empty() && !answer.is_empty() {
                    settled.push(crate::open_points::Settled {
                        point: point.to_owned(),
                        answer: answer.to_owned(),
                    });
                }
            }
        }
        let questions: Vec<Value> = body["ambiguities"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|a| {
                a["description"]
                    .as_str()
                    .is_some_and(|point| !crate::open_points::is_settled(point, &settled))
            })
            .map(|a| {
                json!({"questionId": a["id"], "question": a["description"], "impact": a["impact"]})
            })
            .collect();
        if questions.is_empty() {
            run.phase = if spec.reviewers > 0 {
                Phase::Review
            } else {
                Phase::Accept
            };
            return save_run(tx, run, None, now);
        }
        let (bm, _) = open_bookmark(
            tx,
            &gate,
            &json!({"questions": questions, "document_id": doc_id}),
            "clarification-answers/v1",
            now,
        )?;
        create_task(
            tx,
            &bm.bookmark_id,
            &NewTask {
                kind: "clarification",
                workflow_id: ctx.workflow_id.clone(),
                issue_id: ctx.issue_id.clone(),
                project_id: ctx.project_id.clone(),
                title: clarification_title(&ctx.issue_id),
                summary: format!("{} open question(s) block planning.", questions.len()),
                subject: json!({"kind": "document", "id": doc_id, "revision": revision, "questions": questions}),
                action_key: spec.document_type.action_key(),
                reason: "ambiguity requires clarification".into(),
                always_escalate: false,
            },
            now,
        )?;
        run.phase = Phase::AwaitDecision;
        run.context.bookmark_id = Some(bm.bookmark_id);
        run.context.gate = Some("clarification".into());
        save_run(tx, run, None, now)?;
        lifecycle_event(
            tx,
            "WORKFLOW.CLARIFICATION.REQUESTED",
            ctx,
            run,
            "waiting",
            json!({"questions": questions.len()}),
        )
    }

    /// Typed escalation: the closed outcome, the full evidence bundle, a durable escalation
    /// bookmark and a Task View item (request a revision or reject).
    #[allow(clippy::too_many_arguments)]
    fn escalate(
        &self,
        tx: &Connection,
        ctx: &StageCtx,
        spec: &StageSpec,
        run: &mut Run,
        outcome: LifecycleOutcome,
        evidence: Value,
        now: &str,
    ) -> Result<()> {
        if let Some(doc_id) = &run.current_document_id {
            if let Some(doc) = get_document(tx, doc_id)? {
                if doc.state.can_transition(DocumentState::Escalated) {
                    set_state(
                        tx,
                        doc_id,
                        DocumentState::Escalated,
                        "escalated",
                        Some(outcome.as_str()),
                        now,
                    )?;
                    emit_doc(
                        tx,
                        "DOCUMENT.LIFECYCLE.ESCALATED",
                        &doc.envelope,
                        DocumentState::Escalated,
                        json!({"outcome": outcome.as_str()}),
                    )?;
                }
            }
        }
        run.context.escalations += 1;
        let subject_id = run
            .current_document_id
            .clone()
            .unwrap_or_else(|| run.run_id.clone());
        let revision = format!("r{}", run.round);
        let gate = Gate {
            workflow_id: &ctx.workflow_id,
            generation: ctx.generation,
            gate: "escalation",
            subject_id: &subject_id,
            subject_revision: &revision,
            attempt: run.context.escalations,
        };
        let request = json!({"outcome": outcome.as_str(), "stage_id": spec.stage_id, "evidence": evidence, "document_id": run.current_document_id});
        let (bm, _) = open_bookmark(tx, &gate, &request, "escalation-decision/v1", now)?;
        let subject = plain_document_subject(spec.document_type);
        let stage_title = plain_document_title(spec.document_type);
        let mut summary = match evidence["question"].as_str() {
            Some(question) if outcome == LifecycleOutcome::NeedsPerson => format!(
                "The {subject} stage asks: {question} Answer it to run the stage again, or reject."
            ),
            _ if evidence["settle"]["summary"].is_string() => evidence["settle"]["summary"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            _ if evidence["reason"].is_string() => evidence["reason"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            _ => match outcome {
                LifecycleOutcome::ReviewUndecidable => format!(
                    "The review for the {subject} could not reach a valid decision ({} of {} reviewer(s) responded cleanly). Request a revision or reject.",
                    evidence["valid_reviews"].as_u64().unwrap_or(0),
                    evidence["reviewers"].as_u64().unwrap_or(1)
                ),
                LifecycleOutcome::RoundsExhausted => format!(
                    "The {subject} stage still has open review items after multiple rounds. Request a revision or reject."
                ),
                LifecycleOutcome::ValidationExhausted if evidence["can_accept"] == true => format!(
                    "The {subject} stage could not produce a {subject} that passes every check. Approve its latest draft as it is, request a revision or reject."
                ),
                LifecycleOutcome::ValidationExhausted => format!(
                    "The {subject} stage could not produce a valid {subject}. Request a revision or reject."
                ),
                LifecycleOutcome::AmbiguityAboveThreshold => format!(
                    "The {subject} stage found open ambiguities that need your input before continuing."
                ),
                _ => format!(
                    "The {subject} stage needs your decision to continue. Request a revision or reject."
                ),
            },
        };
        if spec.document_type == DocumentTypeKey::Plan {
            let review = match &run.last_review_id {
                Some(id) => get_document(tx, id)?
                    .map(|d| d.envelope.body)
                    .unwrap_or_default(),
                None => Value::Null,
            };
            let references = crate::review_history::plan_references(
                crate::review_history::workflow_step_titles(tx, &ctx.workflow_id)?,
                ctx.requirements.as_ref().and_then(|r| r.body.as_str()),
                &review,
            );
            summary = crate::review_history::humanize_plan_text(&summary, &references);
        }
        create_task(
            tx,
            &bm.bookmark_id,
            &NewTask {
                kind: "escalation",
                workflow_id: ctx.workflow_id.clone(),
                issue_id: ctx.issue_id.clone(),
                project_id: ctx.project_id.clone(),
                title: match outcome {
                    LifecycleOutcome::NeedsPerson => {
                        format!("{stage_title} needs your answer")
                    }
                    LifecycleOutcome::ReviewUndecidable => {
                        format!("{stage_title} review needs your decision")
                    }
                    LifecycleOutcome::ValidationExhausted => {
                        format!("{stage_title} needs your input")
                    }
                    _ => format!("{stage_title} needs your decision"),
                },
                summary,
                subject: json!({"kind": "lifecycle", "id": run.run_id, "document_id": run.current_document_id, "evidence": evidence}),
                action_key: spec.document_type.action_key(),
                reason: outcome.as_str().into(),
                always_escalate: false,
            },
            now,
        )?;
        run.phase = Phase::AwaitDecision;
        run.context.bookmark_id = Some(bm.bookmark_id);
        run.context.gate = Some("escalation".into());
        save_run(tx, run, Some(outcome.as_str()), now)?;
        lifecycle_event(
            tx,
            "WORKFLOW.LIFECYCLE.ESCALATED",
            ctx,
            run,
            "escalated",
            json!({
                "outcome": outcome.as_str(),
                "document_type": spec.document_type.wire(),
            }),
        )
    }

    /// Clarification answers recorded by a stage run (fed into later briefs).
    pub(crate) fn stage_clarifications(
        &self,
        workflow_id: &str,
        stage_id: &str,
        generation: i64,
    ) -> Result<Option<Value>> {
        let id = run_id(workflow_id, stage_id, generation);
        self.read(|c| match load_run(c, &id) {
            Ok(run) => Ok(run.context.clarifications),
            Err(_) => Ok(None),
        })
    }
}

/// Validates a `WorkBrief` body part-by-part so every guarantee of the standalone documents
/// holds at full strength, with pointers prefixed by part (`/findings/...`, `/ambiguity/...`,
/// `/plan/...`, `/testSpec/...`, `/ux/...`).
fn validate_work_brief(
    body: &Value,
    refs: &ReferenceSets,
    cwd: Option<&std::path::Path>,
) -> ValidationReport {
    use crate::documents::schemas::body_shape;
    use crate::documents::semantic::prefix_violations;
    use crate::documents::shape::{check, Pointer};
    use crate::documents::DocumentTypeKey as K;

    let Some(map) = body.as_object() else {
        return validate_body(K::WorkBrief, body, refs);
    };
    if body == crate::documents::examples::prompt_example(K::WorkBrief) {
        return ValidationReport::from_violations(vec![Violation::new(
            "DOCUMENT.EXAMPLE_COPIED",
            String::new(),
            "This reply is the contract's example body, copied. The example shows the shape only: write this document's own content from the brief and the inputs.",
            true,
        )]);
    }

    const REQUIRED: &[(&str, K)] = &[
        ("findings", K::Findings),
        ("ambiguity", K::AmbiguityAssessment),
        ("plan", K::Plan),
        ("testSpec", K::TestSpec),
    ];
    const ALLOWED: &[&str] = &["findings", "ambiguity", "plan", "testSpec", "ux"];

    let mut violations = Vec::new();
    let mut unknown: Vec<&str> = map
        .keys()
        .filter(|k| !ALLOWED.contains(&k.as_str()))
        .map(String::as_str)
        .collect();
    if !unknown.is_empty() {
        unknown.sort_unstable();
        violations.push(Violation::new(
            "SHAPE.UNRECOGNIZED_KEYS",
            String::new(),
            format!(
                "unrecognized keys: {} (allowed keys: {})",
                unknown.join(", "),
                ALLOWED.join(", ")
            ),
            true,
        ));
    }
    for &(req_key, subkey) in REQUIRED {
        if !map.contains_key(req_key) {
            check(
                body_shape(subkey),
                None,
                &Pointer::root().key(req_key),
                &mut violations,
            );
        }
    }

    for (field, subkey) in [
        ("findings", K::Findings),
        ("ambiguity", K::AmbiguityAssessment),
        ("plan", K::Plan),
    ] {
        if let Some(part) = map.get(field) {
            let report = validate_body(subkey, part, refs);
            violations.extend(prefix_violations(field, report.violations));
        }
    }

    if let Some(test_spec) = map.get("testSpec") {
        let mut part_refs = refs.clone();
        if let Some(tasks) = map
            .get("plan")
            .and_then(|p| p.get("tasks"))
            .and_then(Value::as_array)
        {
            let ids: std::collections::BTreeSet<String> = tasks
                .iter()
                .filter_map(|t| t["id"].as_str())
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .collect();
            part_refs.tasks = Some(ids);
        }
        let report = validate_body(K::TestSpec, test_spec, &part_refs);
        violations.extend(prefix_violations("testSpec", report.violations));
    }

    if let Some(ux) = map.get("ux") {
        let report = validate_body(K::UxSpec, ux, refs);
        violations.extend(prefix_violations("ux", report.violations));
        if ux.is_object() {
            let brief = crate::ux_design::validate_brief(ux, cwd);
            violations.extend(prefix_violations("ux", brief.violations));
        }
    } else if map
        .get("plan")
        .is_some_and(crate::ux_design::plan_touches_frontend)
    {
        violations.push(Violation::new(
            "WORK_BRIEF.UX_MISSING",
            "/ux".into(),
            "The plan touches frontend files, so the work brief must include a grounded `ux` design brief.",
            true,
        ));
    }

    let report = ValidationReport::from_violations(violations);
    crate::documents::with_prompt_budget(report, K::WorkBrief, body)
}

fn plain_document_subject(key: DocumentTypeKey) -> &'static str {
    match key {
        DocumentTypeKey::Plan => "plan",
        DocumentTypeKey::Review => "change",
        DocumentTypeKey::TestSpec | DocumentTypeKey::TestPlan => "test plan",
        DocumentTypeKey::Findings => "research",
        DocumentTypeKey::AmbiguityAssessment => "clarity check",
        DocumentTypeKey::TriageDecision => "triage",
        DocumentTypeKey::AcceptanceCriteria => "acceptance criteria",
        DocumentTypeKey::BacklogOrdering => "backlog order",
        DocumentTypeKey::SprintPlan => "sprint plan",
        DocumentTypeKey::ThreatModel => "threat model",
        DocumentTypeKey::UxSpec => "design brief",
        DocumentTypeKey::Clarification => "clarification",
        DocumentTypeKey::Decomposition => "task breakdown",
        DocumentTypeKey::Design => "design",
        DocumentTypeKey::Diagnosis => "diagnosis",
        DocumentTypeKey::Prose => "document",
        DocumentTypeKey::WorkBrief => "work brief",
        DocumentTypeKey::Epic => "epic",
        DocumentTypeKey::Stories => "stories",
    }
}

fn plain_document_title(key: DocumentTypeKey) -> String {
    let subject = plain_document_subject(key);
    let mut chars = subject.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

fn clip_plain(text: &str, max: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max {
        trimmed.to_owned()
    } else {
        format!("{}…", trimmed.chars().take(max).collect::<String>())
    }
}

/// Extracts the quoted ask text from an `ASKED.*` validator message's `ASK-n (your ...): "..."`
/// fragment, returning `None` when not present. When `after` is supplied (e.g. for
/// `ASKED.ITEM_CONTRADICTED`), anchors the search past that marker so a document clause
/// containing `): "` cannot be mis-extracted in place of the person's ask.
fn extract_asked_quote(message: &str, after: Option<&str>) -> Option<String> {
    let haystack = match after {
        Some(anchor) => message.split_once(anchor).map(|(_, rest)| rest)?,
        None => message,
    };
    let marker = haystack.find("): \"")?;
    let rest = &haystack[marker + 4..];
    let end = rest
        .find("\". ")
        .or_else(|| rest.rfind('"'))
        .filter(|&i| i > 0)?;
    Some(clip_plain(&rest[..end], 140))
}

/// Concise, plain-language description of one validator violation for a human escalation card
/// (internal validator codes, JSON pointers, and agent-repair imperatives stay in Details).
pub(crate) fn plain_violation_summary(v: &Violation, document_type: DocumentTypeKey) -> String {
    let subject = plain_document_subject(document_type);
    match v.code.as_str() {
        crate::asked::EXACT_CHANGED => {
            // `asked::document_violations` formats:
            // `{origin} gives the exact string "{exact}", character for character, ...`
            if let Some((origin, rest)) = v.message.split_once(" gives the exact string \"") {
                if let Some((exact, _)) = rest.split_once("\", character for character") {
                    let origin = origin.trim();
                    let exact = clip_plain(exact, 100);
                    return if origin.is_empty() {
                        format!(
                            "The draft does not match the exact wording \"{exact}\" from the requirements."
                        )
                    } else {
                        format!(
                            "The draft does not match the exact wording \"{exact}\" required by {origin}."
                        )
                    };
                }
            }
            "The draft does not match an exact phrase required by your request.".to_owned()
        }
        crate::asked::CONTRADICTED => {
            match extract_asked_quote(&v.message, Some("but the person asked for ")) {
                Some(quote) => format!(
                    "The draft marks something you asked for as out of scope or unsupported: \"{quote}\"."
                ),
                None => "The draft marks something you asked for as out of scope or unsupported."
                    .to_owned(),
            }
        }
        crate::asked::UNCLEAR => {
            match extract_asked_quote(&v.message, Some("and the person asked for ")) {
                Some(quote) => format!(
                    "A line in the draft may leave out something you asked for: \"{quote}\"."
                ),
                None => "A line in the draft may leave out something you asked for.".to_owned(),
            }
        }
        crate::asked::MISSING => match extract_asked_quote(&v.message, None) {
            Some(quote) => format!("The draft leaves out something you asked for: \"{quote}\"."),
            None => "The draft leaves out something you asked for.".to_owned(),
        },
        "SHAPE.TOO_BIG" => {
            "A section of the draft exceeded the maximum allowed length and needs to be shortened."
                .to_owned()
        }
        "PLAN.TOO_LARGE" | "TEST_SPEC.TOO_LARGE" => {
            format!("The draft {subject} exceeded the maximum size limit and needs to be shortened.")
        }
        "SHAPE.UNRECOGNIZED_KEYS"
        | "SHAPE.INVALID_TYPE"
        | "SHAPE.INVALID_VALUE"
        | "SHAPE.INVALID_FORMAT"
        | "SHAPE.INVALID_UNION"
        | "SHAPE.TOO_SMALL"
        | "DOCUMENT.NOT_JSON"
        | "DOCUMENT.EXAMPLE_COPIED" => {
            format!("The draft did not match the expected structure for a {subject}.")
        }
        "PLAN.ACCEPTANCE_TEST_MISSING"
        | "PLAN.ACCEPTANCE_TEST_UNNAMED"
        | "PLAN.UNKNOWN_CRITERION" => {
            "The plan's acceptance test list does not match every acceptance criterion in the requirements."
                .to_owned()
        }
        "PLAN.REVIEW_ISSUE_UNADDRESSED" => {
            "The updated plan did not address every blocking or major review comment.".to_owned()
        }
        _ => format!("The draft {subject} did not pass an automatic check."),
    }
}

fn plain_validation_issues(
    document_type: DocumentTypeKey,
    violations: &[Violation],
) -> Vec<String> {
    let mut out = Vec::new();
    for v in violations {
        let line = plain_violation_summary(v, document_type);
        if !out.contains(&line) {
            out.push(line);
        }
    }
    out
}

fn format_review_title(subject: &str, number: u32) -> String {
    format!("Review {} of the {subject}", number.max(1))
}

fn format_document_acceptance_title(subject: &str, version: u32) -> String {
    if version <= 1 {
        format!("Accept the {subject}")
    } else {
        format!("Accept the updated {subject} (version {version})")
    }
}

fn acceptance_title(tx: &Connection, bm: &crate::tasks::Bookmark, doc: &StoredDocument) -> String {
    let key = doc.envelope.document_type;
    let stage_id = bm.request["stage_id"].as_str().unwrap_or_default();
    let round = stage_id
        .rsplit_once("-r")
        .and_then(|(_, n)| n.parse::<u32>().ok())
        .unwrap_or(0);
    if key == DocumentTypeKey::Review {
        let subject_kind = doc.envelope.body["subject"]["kind"]
            .as_str()
            .unwrap_or("diff");
        let subject = if subject_kind == "diff" || stage_id.starts_with("diff_review") {
            "change"
        } else if subject_kind == "document" && stage_id.starts_with("plan") {
            "plan"
        } else {
            "change"
        };
        let count: u32 = tx
            .query_row(
                "SELECT COUNT(*) FROM documents
                 WHERE workflow_id = ?1
                   AND document_type = 'review'
                   AND json_extract(envelope, '$.body.subject.kind') = ?2
                   AND ord <= (SELECT ord FROM documents WHERE document_id = ?3)",
                params![bm.workflow_id, subject_kind, doc.envelope.document_id],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let number = count.max(round.saturating_add(doc.envelope.revision));
        return format_review_title(subject, number);
    }
    let version = round.saturating_add(doc.envelope.revision).max(1);
    format_document_acceptance_title(plain_document_subject(key), version)
}

/// The agent-channel decision a document acceptance becomes: a plan decision for a Plan, a
/// review decision for every other document (its `documentType` is kept alongside).
fn decision_subject(key: DocumentTypeKey) -> &'static str {
    if matches!(key, DocumentTypeKey::Plan | DocumentTypeKey::WorkBrief) {
        "plan"
    } else {
        "review"
    }
}

fn clarification_title(issue_id: &str) -> String {
    if issue_id.starts_with("local-") {
        "Clarify requirements".into()
    } else {
        format!("Clarify issue {issue_id}")
    }
}

fn acceptance_summary(key: DocumentTypeKey, body: &Value) -> String {
    match key {
        DocumentTypeKey::Review if body["verdict"] == "request_changes" => {
            "The reviewer requested changes. Accepting lets the work proceed toward merge with open review findings.".into()
        }
        DocumentTypeKey::Review => {
            "Check the reviewer's verdict and decide whether work should continue.".to_owned()
        }
        _ => format!(
            "Review the {} and decide whether work should continue.",
            plain_document_subject(key)
        ),
    }
}

/// A diff review that names its subject with the exact head revision but a miscopied worktree
/// id reviewed that diff: the id is a long generated `wt-…` string the reviewer copies by
/// hand (one character off in a benchmark run), while the revision is the full commit id,
/// compared exactly. The id is set to the one the review was given, instead of rerunning the
/// whole review over a typo, and the id the reviewer wrote is returned for the record.
///
/// Only diffs: a document's revision is a small number ("1") that the request and the source
/// documents shown to the reviewer share, so a document review naming another id may have
/// judged another document; it keeps `REVIEW.SUBJECT_MISMATCH`.
fn settle_subject_id(subject: Option<&Subject>, mut body: Value) -> (Value, Option<String>) {
    let Some(subject) = subject.filter(|s| s.kind == "diff") else {
        return (body, None);
    };
    let named = &body["subject"];
    if !(named.is_object()
        && named["kind"] == subject.kind.as_str()
        && named["revision"] == subject.revision.as_str()
        && named["id"] != subject.id.as_str())
    {
        return (body, None);
    }
    let named_id = match &named["id"] {
        Value::String(id) => id.clone(),
        other => other.to_string(),
    };
    body["subject"]["id"] = Value::String(subject.id.clone());
    (body, Some(named_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A diff review that names its subject with the exact revision but a miscopied id has the
    /// id corrected, and the id it wrote is returned for the record. Any other difference, and
    /// any document review, is left for `REVIEW.SUBJECT_MISMATCH`.
    #[test]
    fn a_diff_review_subject_with_only_a_miscopied_id_is_corrected() {
        let subject = |kind: &str, revision: &str| Subject {
            kind: kind.into(),
            id: "wt-01a27166-9194".into(),
            revision: revision.into(),
        };
        let diff = subject("diff", "a1a0d446fe7642c9de9b615ff4f4faa797d16819");
        let review = |kind: &str, id: &str, revision: &str| json!({"verdict": "approve", "subject": {"kind": kind, "id": id, "revision": revision}});
        let (fixed, named) = settle_subject_id(
            Some(&diff),
            review("diff", "wt-01a27164-9194", &diff.revision),
        );
        assert_eq!(fixed["subject"], diff.to_value());
        assert_eq!(fixed["verdict"], "approve");
        assert_eq!(named.as_deref(), Some("wt-01a27164-9194"));
        // The id already right: nothing to correct, nothing recorded.
        let exact = review("diff", &diff.id, &diff.revision);
        assert_eq!(settle_subject_id(Some(&diff), exact.clone()), (exact, None));
        for other in [
            review("diff", "wt-01a27164-9194", "b2b2b2b2"),
            review("plan", "wt-01a27164-9194", &diff.revision),
            json!({"verdict": "approve"}),
            json!({"verdict": "approve", "subject": "diff:wt-01a27164-9194@a1a0d446"}),
        ] {
            assert_eq!(settle_subject_id(Some(&diff), other.clone()), (other, None));
        }
        // A document review naming another document at the same small revision is not
        // re-bound: it may have judged that document.
        let doc = subject("document", "1");
        let other_doc = review("document", "requirements-doc", "1");
        assert_eq!(
            settle_subject_id(Some(&doc), other_doc.clone()),
            (other_doc, None)
        );
        let any = review("diff", "x", &diff.revision);
        assert_eq!(settle_subject_id(None, any.clone()), (any, None));
    }

    /// A reply that is not JSON is kept for its repair whole up to 64 KiB, and past that cut at
    /// a character boundary and flagged as cut.
    #[test]
    fn a_reply_that_is_not_json_is_kept_bounded() {
        assert_eq!(bounded_reply("not json"), ("not json".to_owned(), false));
        let exact = "a".repeat(MAX_PREVIOUS_REPLY);
        assert_eq!(bounded_reply(&exact), (exact, false));
        // `é` is two bytes and straddles the limit: the cut falls before it.
        let long = format!("{}é tail", "a".repeat(MAX_PREVIOUS_REPLY - 1));
        assert_eq!(
            bounded_reply(&long),
            ("a".repeat(MAX_PREVIOUS_REPLY - 1), true)
        );
        // A short reply that ends like a cut is not flagged as one.
        let marked = format!("in full{}", crate::ports::REPLY_CUT_MARK);
        assert_eq!(bounded_reply(&marked), (marked.clone(), false));
    }

    /// A document shown after a cut reply is not shown as cut.
    #[test]
    fn a_document_shown_after_a_cut_reply_is_not_cut() {
        let mut context = RunContext::default();
        context.show_reply(Some(Value::String("start".into())), true);
        assert!(context.previous_cut);
        context.show_document(Some(Value::String("the document".into())));
        assert!(!context.previous_cut);
        context.show_reply(Some(Value::String("start".into())), true);
        context.show_document(None);
        assert_eq!((context.previous, context.previous_cut), (None, false));
    }

    #[test]
    fn a_step_run_again_says_why() {
        assert_eq!(rerun_reason(Prior::New, false, 0, 0), None, "a first turn");
        assert_eq!(rerun_reason(Prior::New, false, 0, 1), Some("repair"));
        assert_eq!(
            rerun_reason(Prior::New, false, 1, 0),
            Some("revision_requested")
        );
        assert_eq!(rerun_reason(Prior::New, false, 1, 2), Some("repair"));
        assert_eq!(
            rerun_reason(Prior::Unfinished, false, 0, 0),
            Some("resumed")
        );
        assert_eq!(rerun_reason(Prior::WaitedForLimits, false, 0, 0), None);
        assert_eq!(
            rerun_reason(Prior::Unfinished, true, 0, 1),
            Some("failure_retry")
        );
    }

    #[test]
    fn a_review_title_names_a_model_tamma_does_not_suggest() {
        // `model` is the reported model: only that is named as the model the review ran on.
        let out = |provider: Option<&str>, model: Option<&str>, listed: Option<bool>| AgentOutput {
            provider: provider.map(str::to_owned),
            body: None,
            raw: String::new(),
            provider_instance_id: None,
            native_thread_id: None,
            account_label: None,
            output_tokens: 0,
            models: TurnModels::new(None, Some("resolved-model"), model),
            reviewer_independence: None,
            reviewer_independence_basis: None,
            reviewer_independence_failed: false,
            reviewer_model_listed: listed,
            failed_accounts: Vec::new(),
        };
        assert_eq!(
            review_title(&out(Some("claude"), Some("claude-sonnet-5-5"), Some(true))),
            "Review by Claude"
        );
        assert_eq!(review_title(&out(None, None, None)), "Review");
        assert_eq!(
            review_title(&out(
                Some("opencode"),
                Some("ollama/qwen2.5:7b"),
                Some(false)
            )),
            "Review by opencode on ollama/qwen2.5:7b, not a model Tamma suggests"
        );
        assert_eq!(
            review_title(&out(Some("codex"), None, Some(false))),
            "Review by Codex, not on a model Tamma suggests"
        );
        // An independence failure both sides' reports showed is certain.
        let failed = AgentOutput {
            reviewer_independence_failed: true,
            reviewer_independence_basis: Some("reported".into()),
            ..out(Some("claude"), Some("claude-opus-4-1"), Some(true))
        };
        assert_eq!(
            review_title(&failed),
            "Review by Claude, which ran on the author's model"
        );
        // (a) The author reported claude-sonnet-4-5; the reviewer resolved sonnet and reported
        // nothing: a mixed basis, so the collision is only possible.
        let reviewer_unreported = AgentOutput {
            models: TurnModels::new(None, Some("sonnet"), None),
            reviewer_independence_failed: true,
            reviewer_independence_basis: Some("mixed".into()),
            ..out(Some("claude"), None, Some(true))
        };
        assert_eq!(
            review_title(&reviewer_unreported),
            "Review by Claude, which may have run on the author's model"
        );
        // (b) The mirror: the reviewer reported claude-opus-4-1; the author only resolved opus.
        let author_unreported = AgentOutput {
            reviewer_independence_failed: true,
            reviewer_independence_basis: Some("mixed".into()),
            ..out(Some("claude"), Some("claude-opus-4-1"), Some(true))
        };
        assert_eq!(
            review_title(&author_unreported),
            "Review by Claude, which may have run on the author's model"
        );
    }

    #[test]
    fn a_weak_fallback_is_a_panels_least_independent_reviewer() {
        assert_eq!(
            least_independent(["weak_fallback", "cross_provider", "fresh_session"].into_iter()),
            Some("weak_fallback")
        );
        assert_eq!(
            least_independent(["cross_provider", "cross_model"].into_iter()),
            Some("cross_model")
        );
        assert_eq!(least_independent(std::iter::empty()), None);
    }

    // A class this build does not know cannot be shown more independent than a known one: it
    // ranks last (least independent), so a panel never reports better than its worst reviewer.
    #[test]
    fn r20_an_unknown_independence_class_ranks_as_the_least_independent() {
        assert_eq!(
            least_independent(["cross_provider", "from_a_newer_build"].into_iter()),
            Some("from_a_newer_build")
        );
    }

    #[test]
    fn a_panel_basis_is_mixed_unless_every_reviewer_used_one_kind() {
        assert_eq!(
            panel_basis(["reported", "reported"].into_iter()),
            Some("reported")
        );
        assert_eq!(panel_basis(["resolved"].into_iter()), Some("resolved"));
        assert_eq!(
            panel_basis(["reported", "resolved"].into_iter()),
            Some("mixed")
        );
        assert_eq!(
            panel_basis(["resolved", "reported"].into_iter()),
            Some("mixed")
        );
        assert_eq!(panel_basis(std::iter::empty()), None);
    }

    #[test]
    fn a_vote_is_its_members_only_on_the_pinned_account_and_a_known_model() {
        let pin = tamma_providers::hub::ModelPin {
            instance_id: "acct".into(),
            model: "m".into(),
        };
        let turn = |id: &str, models: TurnModels| SettleTurn {
            text: String::new(),
            instance_id: Some(id.into()),
            models,
        };
        let other = "Another account or model answered this vote.";
        assert_eq!(
            turn("ACCT", TurnModels::new(None, Some("m"), None)).not_answered_on(&pin),
            None
        );
        // The reported model decides when there is one.
        assert_eq!(
            turn("acct", TurnModels::new(None, Some("m"), Some("m2"))).not_answered_on(&pin),
            Some(other)
        );
        assert_eq!(
            turn("b", TurnModels::new(None, Some("m"), None)).not_answered_on(&pin),
            Some(other)
        );
        assert_eq!(
            turn("acct", TurnModels::default()).not_answered_on(&pin),
            Some("The model that answered this vote is not known.")
        );
    }

    /// A team member votes on the account of its accepted turn only: the reviewer's repair
    /// turn when its review was valid, else its first turn; a review of another document or
    /// an invalid one gives no route.
    #[test]
    fn revise_turn_reads_full_issue_text_from_the_validation_review() {
        let context = RunContext {
            notes: vec!["Revise again".into()],
            ..Default::default()
        };
        let review = json!({"verdict": "request_changes", "issues": [{
            "id": "R9", "severity": "major", "description": "Define stable sorting with equal keys.",
            "proposedAction": "Add a test with duplicate keys."
        }]});
        assert_eq!(issues_to_address(&review), ["R9"]);
        let notes = revision_notes(&context, Some(&review));
        assert_eq!(
            notes[0],
            "R9 [major] Define stable sorting with equal keys. → Add a test with duplicate keys."
        );
    }

    #[test]
    fn durable_decision_inputs_survive_ephemeral_review_notes() {
        let mut context = RunContext::default();
        for (kind, answer) in [
            ("Clarify", "Keep archived invoices out."),
            ("Open points", "Use UTC."),
            ("Approve and continue", "Approve CSV export."),
            ("Reply and continue", "Include the header."),
            ("Review", "Keep the original error."),
        ] {
            context.record_decision(Some(kind), answer);
        }
        let stored = serde_json::to_string(&context).unwrap();
        let mut reloaded: RunContext = serde_json::from_str(&stored).unwrap();
        reloaded.notes = vec!["R9 [major] Add a test.".into()];
        let reviewer = reloaded.person_notes();
        let producer = revision_notes(&reloaded, None);
        assert!(producer.ends_with(&reviewer));
        assert_eq!(reviewer.len(), 10);
        assert!(reviewer[9].contains("Keep the original error."));
    }

    #[test]
    fn requesting_code_changes_warns_that_acceptance_can_proceed_to_merge() {
        let summary = acceptance_summary(
            DocumentTypeKey::Review,
            &json!({"verdict": "request_changes"}),
        );
        assert!(summary.contains("reviewer requested changes"));
        assert!(summary.contains("merge with open review findings"));
    }

    #[test]
    fn a_local_issue_uses_a_human_readable_clarification_title() {
        assert_eq!(
            clarification_title("local-8271d147-8508-4112-85a5-e51fd0d00879"),
            "Clarify requirements"
        );
        assert_eq!(clarification_title("ISSUE-42"), "Clarify issue ISSUE-42");
    }

    #[test]
    fn team_routes_come_from_accepted_turns_only() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE lifecycle_ops (op_id TEXT PRIMARY KEY, run_id TEXT NOT NULL, kind TEXT NOT NULL,
               status TEXT NOT NULL, output TEXT, violations TEXT, document_id TEXT, provider TEXT,
               created_at TEXT NOT NULL, updated_at TEXT NOT NULL);",
        )
        .unwrap();
        let op = |op_id: &str, kind: &str, status: &str, doc: Option<&str>, out: Value| {
            conn.execute(
                "INSERT INTO lifecycle_ops (op_id, run_id, kind, status, output, document_id, created_at, updated_at)
                 VALUES (?1, 'run', ?2, ?3, ?4, ?5, 't', 't')",
                params![op_id, kind, status, out.to_string(), doc],
            )
            .unwrap();
        };
        let review = |doc: &str| {
            json!({"subject": {"kind": "document", "id": doc, "revision": "1"},
                   "verdict": "request_changes", "summary": "s",
                   "issues": [{"id": "A", "severity": "major", "category": "correctness",
                               "description": "d", "proposedAction": "p"}]})
        };
        let out = |instance: &str, body: Value| json!({"provider_instance_id": instance, "model_resolved": "m", "body": body});
        op(
            "run:produce:a",
            "produce",
            "done",
            Some("doc"),
            out("author-acct", json!({})),
        );
        op(
            "run:produce:b",
            "produce",
            "done",
            Some("other"),
            out("wrong", json!({})),
        );
        // Reviewer 1: a valid first turn and an invalid repair turn.
        op(
            "run:review:r2:doc:0",
            "review",
            "done",
            None,
            out("rev-1", review("doc")),
        );
        op(
            "run:review:r2:doc:0:repeat",
            "review",
            "done",
            None,
            out("rev-1-repair", json!({"verdict": 3})),
        );
        // Reviewer 2: a valid repair turn after a first turn.
        op(
            "run:review:r2:doc:1",
            "review",
            "done",
            None,
            out("rev-2", review("doc")),
        );
        op(
            "run:review:r2:doc:1:repeat",
            "review",
            "done",
            None,
            out("rev-2-repair", review("doc")),
        );
        // Reviewer 3: reviewed another document; reviewer 4: not done.
        op(
            "run:review:r2:doc:2",
            "review",
            "done",
            None,
            out("rev-3", review("other")),
        );
        op(
            "run:review:r2:doc:3",
            "review",
            "dispatched",
            None,
            out("rev-4", review("doc")),
        );
        // Reviewer 5: the same document at another revision; reviewer 6: no model recorded.
        let mut stale = review("doc");
        stale["subject"]["revision"] = json!("2");
        op(
            "run:review:r2:doc:4",
            "review",
            "done",
            None,
            out("rev-5", stale),
        );
        op(
            "run:review:r2:doc:5",
            "review",
            "done",
            None,
            json!({"provider_instance_id": "rev-6", "body": review("doc")}),
        );
        // An earlier round's turn does not count.
        op(
            "run:review:r1:doc:2",
            "review",
            "done",
            None,
            out("old", review("doc")),
        );
        let subject = json!({"kind": "document", "id": "doc", "revision": "1"});
        let routes = team_routes(&conn, "run", 2, 6, "doc", &subject).unwrap();
        assert_eq!(routes.author.unwrap().instance_id, "author-acct");
        let ids: Vec<Option<String>> = routes
            .reviewers
            .into_iter()
            .map(|r| r.map(|p| p.instance_id))
            .collect();
        assert_eq!(
            ids,
            vec![
                Some("rev-1".to_owned()),
                Some("rev-2-repair".to_owned()),
                None,
                None,
                None,
                None
            ]
        );
    }

    #[test]
    fn diff_reviewer_route_comes_from_accepted_turns_only() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE lifecycle_ops (op_id TEXT PRIMARY KEY, run_id TEXT NOT NULL, kind TEXT NOT NULL,
               status TEXT NOT NULL, output TEXT, violations TEXT, document_id TEXT, provider TEXT,
               created_at TEXT NOT NULL, updated_at TEXT NOT NULL);",
        )
        .unwrap();
        let insert = |op_id: &str, run_id: &str, status: &str, doc: Option<&str>, out: Value| {
            conn.execute(
                "INSERT INTO lifecycle_ops VALUES (?1, ?2, 'produce', ?3, ?4, '[]', ?5, 'p', 't', 't')",
                params![op_id, run_id, status, out.to_string(), doc],
            )
            .unwrap();
        };
        let subject = json!({"kind": "diff", "id": "wt-1", "revision": "abc123"});
        let valid_body = |subj: Value| {
            json!({
                "subject": subj,
                "verdict": "request_changes",
                "summary": "Review.",
                "issues": [],
            })
        };
        // Rejected earlier attempt (no document_id) + accepted repair turn (linked to doc-1).
        insert(
            "op-bad",
            "run-1",
            "done",
            None,
            json!({"provider_instance_id": "bad", "model_resolved": "m", "body": {"not": "valid"}}),
        );
        insert(
            "op-good",
            "run-1",
            "done",
            Some("doc-1"),
            json!({"provider_instance_id": "rev-good", "model_resolved": "rev-m", "body": valid_body(subject.clone())}),
        );
        let pin = diff_reviewer_route(&conn, "run-1", "doc-1", &subject)
            .unwrap()
            .expect("accepted route");
        assert_eq!(
            (pin.instance_id.as_str(), pin.model.as_str()),
            ("rev-good", "rev-m")
        );

        // Different revision gives no route.
        let wrong_rev = json!({"kind": "diff", "id": "wt-1", "revision": "other"});
        assert!(diff_reviewer_route(&conn, "run-1", "doc-1", &wrong_rev)
            .unwrap()
            .is_none());

        // Missing model gives no route.
        insert(
            "op-no-model",
            "run-2",
            "done",
            Some("doc-2"),
            json!({"provider_instance_id": "rev-nomodel", "body": valid_body(subject.clone())}),
        );
        assert!(diff_reviewer_route(&conn, "run-2", "doc-2", &subject)
            .unwrap()
            .is_none());

        // Dispatched (unfinished) op gives no route.
        insert(
            "op-disp",
            "run-3",
            "dispatched",
            Some("doc-3"),
            json!({"provider_instance_id": "rev-disp", "model_resolved": "m", "body": valid_body(subject.clone())}),
        );
        assert!(diff_reviewer_route(&conn, "run-3", "doc-3", &subject)
            .unwrap()
            .is_none());
    }

    #[test]
    fn each_blocking_issue_needs_a_fixed_or_out_of_scope_answer() {
        let required = vec![
            "A".to_owned(),
            "B".to_owned(),
            "C".to_owned(),
            "D".to_owned(),
        ];
        let plan = json!({"addressedComments": [
            {"issueId": "A", "response": "fixed: the limit is keyed on the account id."},
            {"issueId": "B", "response": "Out of scope - the request does not cover old records."},
            {"issueId": "C", "response": "Will look at this."},
            {"issueId": "D", "response": "fixed:"},
        ]});
        let open: Vec<String> = unaddressed_issues(&plan, &required)
            .into_iter()
            .map(|v| v.message)
            .collect();
        assert_eq!(open.len(), 2, "{open:?}");
        assert!(open[0].starts_with("review issue C "), "{open:?}");
        assert!(open[1].starts_with("review issue D "), "{open:?}");
        assert!(unaddressed_issues(&json!({}), &required).len() == 4);
    }

    #[test]
    fn a_prior_blocker_reported_as_minor_still_asks_for_changes() {
        let blockers: HashSet<String> = ["LIMIT_KEY".to_owned()].into();
        let mut review = json!({"verdict": "request_changes", "issues": [
            {"id": "LIMIT_KEY", "severity": "minor"}, {"id": "NEW", "severity": "nit"}]});
        approve_minor_only(&mut review, &blockers);
        assert_eq!(review["verdict"], "request_changes");
        let mut review =
            json!({"verdict": "request_changes", "issues": [{"id": "NEW", "severity": "minor"}]});
        approve_minor_only(&mut review, &blockers);
        assert_eq!(review["verdict"], "approve");
        let mut review =
            json!({"verdict": "request_changes", "issues": [{"id": "NEW", "severity": "major"}]});
        approve_minor_only(&mut review, &HashSet::new());
        assert_eq!(review["verdict"], "request_changes");
        let mut review = json!({"verdict": "request_changes", "issues": []});
        approve_minor_only(&mut review, &HashSet::new());
        assert_eq!(review["verdict"], "request_changes");
    }

    #[test]
    fn a_panel_reviewer_sees_its_own_issues_under_its_own_ids() {
        let stored = json!({"issues": [
            {"id": "r1-A", "severity": "major"}, {"id": "r2-A", "severity": "minor"},
            {"id": "r2-B", "severity": "blocking"}]});
        let ids = |v: Vec<Value>| {
            v.iter()
                .map(|i| i["id"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(reviewer_issues(&stored, Some("r1-"))), ["A"]);
        assert_eq!(ids(reviewer_issues(&stored, Some("r2-"))), ["A", "B"]);
        assert_eq!(
            ids(reviewer_issues(&stored, None)),
            ["r1-A", "r2-A", "r2-B"]
        );
    }

    #[test]
    fn previous_issues_are_bounded_blockers_first() {
        let mut issues: Vec<Value> = (0..40)
            .map(|n| json!({"id": format!("M{n}"), "severity": "minor", "description": "x".repeat(2000)}))
            .collect();
        issues.push(json!({"id": "B", "severity": "blocking", "description": "late blocker"}));
        let lines = previous_issue_lines(&issues);
        assert!(lines[0].starts_with("B [blocking]"), "{}", lines[0]);
        assert_eq!(lines.len(), 25);
        assert!(lines.iter().all(|l| l.len() <= 803));
        assert_eq!(lines[24], "…and 17 more minor issues.");
    }

    #[test]
    fn every_earlier_blocker_is_listed_however_many() {
        let mut issues: Vec<Value> = (0..30)
            .map(|n| json!({"id": format!("J{n}"), "severity": "major", "description": "d"}))
            .collect();
        issues.push(json!({"id": "M", "severity": "minor", "description": "d"}));
        let lines = previous_issue_lines(&issues);
        assert_eq!(lines.len(), 31, "30 blockers and the minor-issue count");
        assert!(lines[29].starts_with("J29 [major]"), "{}", lines[29]);
        assert_eq!(lines[30], "…and 1 more minor issues.");
    }

    #[test]
    fn a_downgraded_blocker_keeps_its_severity_in_the_stored_review() {
        let prior: HashMap<String, String> =
            [("LIMIT_KEY".to_owned(), "blocking".to_owned())].into();
        let mut review = json!({"verdict": "request_changes", "issues": [
            {"id": "LIMIT_KEY", "severity": "minor"}, {"id": "NEW", "severity": "nit"}]});
        keep_prior_severity(&mut review, &prior);
        assert_eq!(review["issues"][0]["severity"], "blocking");
        assert_eq!(review["issues"][1]["severity"], "nit");
        // The next round reads it as a blocker again, so a third minor report cannot approve.
        let next: HashSet<String> = issues_to_address(&review).into_iter().collect();
        assert!(next.contains("LIMIT_KEY"));
    }

    #[test]
    fn a_panel_issue_id_fits_the_id_limit() {
        let long = "A".repeat(128);
        let id = panel_issue_id(2, &long);
        assert_eq!(id.len(), 128);
        assert!(id.starts_with("r2-AAA"));
        assert!(crate::documents::schemas::STABLE_ID_RE.is_match(&id));
        assert_eq!(panel_issue_id(1, "SHORT"), "r1-SHORT");
        // Two long ids with the same start stay apart; the same id gives the same result,
        // also when it is shortened again.
        let other = format!("{}B", "A".repeat(127));
        assert_ne!(panel_issue_id(2, &long), panel_issue_id(2, &other));
        assert_eq!(panel_issue_id(2, &long), id);
        assert_eq!(panel_issue_id(2, &panel_issue_suffix(2, &long)), id);
    }

    #[test]
    fn an_approval_that_downgrades_an_earlier_blocker_asks_for_changes() {
        let prior: HashMap<String, String> = [("STALE".to_owned(), "major".to_owned())].into();
        let mut review =
            json!({"verdict": "approve", "issues": [{"id": "STALE", "severity": "minor"}]});
        keep_prior_severity(&mut review, &prior);
        assert_eq!(review["verdict"], "request_changes");
        assert_eq!(review["issues"][0]["severity"], "major");
        let mut review =
            json!({"verdict": "approve", "issues": [{"id": "OTHER", "severity": "minor"}]});
        keep_prior_severity(&mut review, &prior);
        assert_eq!(review["verdict"], "approve");
    }

    fn v(s: &str) -> Option<(String, bool)> {
        Some((s.to_owned(), false))
    }

    #[test]
    fn acceptance_title_uses_plain_numbered_wording() {
        assert_eq!(
            format_document_acceptance_title("plan", 1),
            "Accept the plan"
        );
        assert_eq!(
            format_document_acceptance_title("plan", 2),
            "Accept the updated plan (version 2)"
        );
        assert_eq!(format_review_title("change", 1), "Review 1 of the change");
        assert_eq!(format_review_title("change", 2), "Review 2 of the change");
        assert_eq!(
            format_document_acceptance_title(plain_document_subject(DocumentTypeKey::TestSpec), 1),
            "Accept the test plan"
        );
    }

    #[test]
    fn acceptance_summary_uses_plain_wording_for_reviews() {
        assert_eq!(
            acceptance_summary(DocumentTypeKey::Review, &Value::Null),
            "Check the reviewer's verdict and decide whether work should continue."
        );
        assert_eq!(
            acceptance_summary(DocumentTypeKey::Plan, &Value::Null),
            "Review the plan and decide whether work should continue."
        );
        assert_eq!(
            acceptance_summary(DocumentTypeKey::UxSpec, &Value::Null),
            "Review the design brief and decide whether work should continue."
        );
    }

    #[test]
    fn panel_aggregation_is_deterministic_and_typed() {
        assert_eq!(aggregate(&[v("approve"), v("approve")]), Verdict::Approve);
        assert_eq!(
            aggregate(&[v("approve"), v("request_changes")]),
            Verdict::RequestChanges
        );
        assert_eq!(
            aggregate(&[v("reject"), v("reject")]),
            Verdict::RequestChanges
        );
        assert_eq!(
            aggregate(&[v("reject"), v("approve")]),
            Verdict::RequestChanges
        );
        assert_eq!(aggregate(&[v("approve"), None]), Verdict::Undecidable);
        assert_eq!(
            aggregate(&[Some(("approve".into(), true))]),
            Verdict::RequestChanges
        );
        assert_eq!(aggregate(&[]), Verdict::Undecidable);
    }

    #[test]
    fn plain_violation_summary_anchors_contradiction_quote_and_preserves_embedded_quotes() {
        let contradicted = Violation::new(
            crate::asked::CONTRADICTED,
            String::new(),
            "the document says \"note (legacy): \\\"not supported\\\"\", but the person asked for ASK-5 (your message m1): \"Sort buttons work\". Only the person drops an asked item.",
            true,
        );
        assert_eq!(
            plain_violation_summary(&contradicted, DocumentTypeKey::Plan),
            "The draft marks something you asked for as out of scope or unsupported: \"Sort buttons work\"."
        );

        let unclear = Violation::new(
            crate::asked::UNCLEAR,
            String::new(),
            "the document says \"note (legacy): \\\"not supported\\\"\", and the person asked for ASK-5 (your message m1): \"Sort buttons work\". If that line leaves the item out, deliver the item and remove the line.",
            true,
        );
        assert_eq!(
            plain_violation_summary(&unclear, DocumentTypeKey::Plan),
            "A line in the draft may leave out something you asked for: \"Sort buttons work\"."
        );

        let exact = Violation::new(
            crate::asked::EXACT_CHANGED,
            String::new(),
            "AC-1 gives the exact string \"data-testid=\"sort-a-z\"\", character for character, but the document says \"sort-az\". Write it exactly as given.",
            true,
        );
        assert_eq!(
            plain_violation_summary(&exact, DocumentTypeKey::TestSpec),
            "The draft does not match the exact wording \"data-testid=\"sort-a-z\"\" required by AC-1."
        );
    }
}
