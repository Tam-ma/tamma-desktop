//! The local store of debug and coding runs (`workflows.sqlite`, schema 12).
//!
//! `dev_runs` is what the thread and the ongoing-workflows list read: the run, its kind,
//! workflow and engine, the work run and stage it serves, the stage, what it waits for and the
//! token to continue it with. It is written on every directive and receipt, so a restart
//! resumes the run at the same step.
//!
//! `dev_run_data` and `dev_run_docs` hold what never leaves this computer: the bug report or
//! the task, the worktree, the hypotheses, the experiments, the evidence and every document.
//! Nothing in them goes into events or to the server.

use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

use crate::error::{Result, WorkflowError};
use crate::requirements::ReqWait;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS dev_runs (
    run_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    workflow_id TEXT NOT NULL,
    engine TEXT NOT NULL,
    remote_run_id TEXT,
    parent_run_id TEXT,
    work_workflow_id TEXT,
    work_stage TEXT,
    project_id TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    wire_thread_id TEXT NOT NULL,
    wire_project_id TEXT,
    request_id TEXT,
    origin TEXT NOT NULL,
    status TEXT NOT NULL,
    phase TEXT NOT NULL,
    stage TEXT NOT NULL,
    step_seq INTEGER NOT NULL DEFAULT 0,
    waiting_for TEXT NOT NULL,
    wait TEXT,
    round INTEGER NOT NULL DEFAULT 0,
    bookmark_token TEXT,
    pending_receipt TEXT,
    pending_choice TEXT,
    pending_answer TEXT,
    choice_at_ms INTEGER,
    choice_command_id TEXT,
    answered_by TEXT,
    answered_on_device_id TEXT,
    outcome_code TEXT,
    result TEXT,
    last_error TEXT,
    started_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS dev_runs_open ON dev_runs (status, project_id);
CREATE INDEX IF NOT EXISTS dev_runs_work ON dev_runs (work_workflow_id);
CREATE INDEX IF NOT EXISTS dev_runs_parent ON dev_runs (parent_run_id);
CREATE TABLE IF NOT EXISTS dev_run_data (
    run_id TEXT PRIMARY KEY REFERENCES dev_runs (run_id) ON DELETE CASCADE,
    request TEXT NOT NULL,
    labels TEXT NOT NULL DEFAULT '[]',
    worktree TEXT,
    facts TEXT NOT NULL DEFAULT '{}'
);
CREATE TABLE IF NOT EXISTS dev_run_docs (
    doc_id INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id TEXT NOT NULL REFERENCES dev_runs (run_id) ON DELETE CASCADE,
    stage TEXT NOT NULL,
    step_seq INTEGER NOT NULL,
    kind TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    byte_len INTEGER NOT NULL,
    body TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS dev_run_docs_run ON dev_run_docs (run_id, stage);
";

pub(crate) use crate::requirements::store::{phase, status};

/// One run as the store holds it. Tokens, pending calls and wire ids are never serialized.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DevRunRow {
    pub run_id: String,
    pub kind: String,
    pub workflow_id: String,
    pub engine: String,
    pub remote_run_id: Option<String>,
    /// The coding run a debug hand-off serves.
    pub parent_run_id: Option<String>,
    pub work_workflow_id: Option<String>,
    pub work_stage: Option<String>,
    pub project_id: String,
    pub thread_id: String,
    #[serde(skip)]
    pub wire_thread_id: String,
    #[serde(skip)]
    pub wire_project_id: Option<String>,
    #[serde(skip)]
    pub request_id: Option<String>,
    pub origin: String,
    pub status: String,
    pub phase: String,
    pub stage: String,
    pub step_seq: u32,
    pub waiting_for: String,
    pub wait: Option<ReqWait>,
    pub round: u32,
    #[serde(skip)]
    pub bookmark_token: Option<String>,
    #[serde(skip)]
    pub pending_receipt: Option<String>,
    #[serde(skip)]
    pub pending_choice: Option<String>,
    #[serde(skip)]
    pub pending_answer: Option<String>,
    #[serde(skip)]
    pub choice_at_ms: Option<i64>,
    #[serde(skip)]
    pub choice_command_id: Option<String>,
    pub answered_by: Option<String>,
    /// The computer or phone the answer came from (`dev-…` here, or a paired device's id).
    pub answered_on_device_id: Option<String>,
    pub outcome_code: Option<String>,
    /// The `complete` body (document hashes and the coding result).
    pub result: Option<serde_json::Value>,
    pub last_error: Option<String>,
    pub started_at_ms: i64,
    pub updated_at_ms: i64,
}

const SELECT: &str = "SELECT run_id, kind, workflow_id, engine, remote_run_id, parent_run_id,
    work_workflow_id, work_stage, project_id, thread_id, wire_thread_id, wire_project_id,
    request_id, origin, status, phase, stage, step_seq, waiting_for, wait, round, bookmark_token,
    pending_receipt, pending_choice, pending_answer, choice_at_ms, choice_command_id,
    answered_by, outcome_code, result, last_error, started_at_ms, updated_at_ms,
    answered_on_device_id
    FROM dev_runs";

fn row(r: &Row<'_>) -> rusqlite::Result<DevRunRow> {
    let wait: Option<String> = r.get(19)?;
    let result: Option<String> = r.get(29)?;
    Ok(DevRunRow {
        run_id: r.get(0)?,
        kind: r.get(1)?,
        workflow_id: r.get(2)?,
        engine: r.get(3)?,
        remote_run_id: r.get(4)?,
        parent_run_id: r.get(5)?,
        work_workflow_id: r.get(6)?,
        work_stage: r.get(7)?,
        project_id: r.get(8)?,
        thread_id: r.get(9)?,
        wire_thread_id: r.get(10)?,
        wire_project_id: r.get(11)?,
        request_id: r.get(12)?,
        origin: r.get(13)?,
        status: r.get(14)?,
        phase: r.get(15)?,
        stage: r.get(16)?,
        step_seq: r.get(17)?,
        waiting_for: r.get(18)?,
        wait: wait.and_then(|w| serde_json::from_str(&w).ok()),
        round: r.get(20)?,
        bookmark_token: r.get(21)?,
        pending_receipt: r.get(22)?,
        pending_choice: r.get(23)?,
        pending_answer: r.get(24)?,
        choice_at_ms: r.get(25)?,
        choice_command_id: r.get(26)?,
        answered_by: r.get(27)?,
        outcome_code: r.get(28)?,
        result: result.and_then(|s| serde_json::from_str(&s).ok()),
        last_error: r.get(30)?,
        started_at_ms: r.get(31)?,
        updated_at_ms: r.get(32)?,
        answered_on_device_id: r.get(33)?,
    })
}

pub(crate) fn find(conn: &Connection, run_id: &str) -> Result<Option<DevRunRow>> {
    Ok(conn
        .query_row(&format!("{SELECT} WHERE run_id = ?1"), [run_id], row)
        .optional()?)
}

pub(crate) fn load(conn: &Connection, run_id: &str) -> Result<DevRunRow> {
    find(conn, run_id)?
        .ok_or_else(|| WorkflowError::not_found("No debugging or coding run with that id."))
}

/// Whether `row` is active and waiting for an app update.
pub(crate) fn is_update_waiting(conn: &Connection, row: &DevRunRow) -> Result<bool> {
    if row.status != status::ACTIVE || row.last_error.is_none() {
        return Ok(false);
    }
    match data(conn, &row.run_id) {
        Ok(d) => Ok(crate::inputs::is_update_required_code(
            d.facts.last_error_code.as_deref(),
        )),
        // An older release or a restored store can lack the run's data: nothing says it waits
        // for an update.
        Err(e) if e.code == tamma_core::ErrorCode::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// The open runs of a work run (a cancelled work run ends them).
pub(crate) fn open_for_work(conn: &Connection, work_id: &str) -> Result<Vec<DevRunRow>> {
    let mut stmt = conn.prepare(&format!(
        "{SELECT} WHERE work_workflow_id = ?1 AND status = 'active'
         ORDER BY (parent_run_id IS NOT NULL), started_at_ms, rowid"
    ))?;
    let rows = stmt
        .query_map([work_id], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Every run id (active or ended, with no global row cap) linked to `work_id`.
pub(crate) fn run_ids_for_work(conn: &Connection, work_id: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT run_id FROM dev_runs WHERE work_workflow_id = ?1 ORDER BY started_at_ms ASC, rowid ASC",
    )?;
    let ids = stmt
        .query_map([work_id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(ids)
}

/// The local facts of every coding run a work run started, oldest first, ended ones included.
pub(crate) fn facts_of_work(conn: &Connection, work_id: &str) -> Result<Vec<Facts>> {
    let mut stmt = conn.prepare(
        "SELECT d.facts FROM dev_run_data d
         JOIN dev_runs r ON r.run_id = d.run_id
         WHERE r.work_workflow_id = ?1
         ORDER BY r.started_at_ms, r.rowid",
    )?;
    let facts = stmt
        .query_map([work_id], |r| r.get::<_, String>(0))?
        .map(|raw| raw.map(|raw| facts_from_json(&raw)))
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(facts)
}

/// The run a work run's stage started for one attempt (`work_stage` names the stage and the
/// attempt), if it started one: a retry after a crash reuses it instead of starting another.
pub(crate) fn for_work_stage(
    conn: &Connection,
    work_id: &str,
    work_stage: &str,
) -> Result<Option<DevRunRow>> {
    use rusqlite::OptionalExtension;
    Ok(conn
        .query_row(
            &format!(
                "{SELECT} WHERE work_workflow_id = ?1 AND work_stage = ?2 AND parent_run_id IS NULL
                 ORDER BY started_at_ms DESC, run_id DESC LIMIT 1"
            ),
            [work_id, work_stage],
            row,
        )
        .optional()?)
}

/// The run of `kind` this computer holds for a server run, newest first.
pub(crate) fn by_remote(
    conn: &Connection,
    kind: &str,
    remote_run_id: &str,
) -> Result<Option<DevRunRow>> {
    Ok(conn
        .query_row(
            &format!(
                "{SELECT} WHERE kind = ?1 AND remote_run_id = ?2 AND engine <> 'local'
                 ORDER BY started_at_ms DESC, run_id DESC LIMIT 1"
            ),
            [kind, remote_run_id],
            row,
        )
        .optional()?)
}

/// The debug hand-offs of a coding run, newest first.
pub(crate) fn children(conn: &Connection, parent: &str) -> Result<Vec<DevRunRow>> {
    let mut stmt = conn.prepare(&format!(
        "{SELECT} WHERE parent_run_id = ?1 ORDER BY started_at_ms DESC, run_id DESC"
    ))?;
    let rows = stmt
        .query_map([parent], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub(crate) fn list(
    conn: &Connection,
    project_id: Option<&str>,
    thread_id: Option<&str>,
    work_workflow_id: Option<&str>,
    open_only: bool,
    limit: usize,
) -> Result<Vec<DevRunRow>> {
    let mut stmt = conn.prepare(&format!(
        "{SELECT} WHERE (?1 IS NULL OR project_id = ?1)
           AND (?2 IS NULL OR thread_id = ?2)
           AND (?3 IS NULL OR work_workflow_id = ?3)
           AND (?4 = 0 OR status = 'active')
         ORDER BY updated_at_ms DESC, run_id LIMIT ?5"
    ))?;
    let rows = stmt
        .query_map(
            params![
                project_id,
                thread_id,
                work_workflow_id,
                i64::from(open_only),
                i64::try_from(limit).unwrap_or(200)
            ],
            row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Runs cancelled here whose server run is not confirmed ended yet.
pub(crate) fn cancel_pending(conn: &Connection) -> Result<Vec<DevRunRow>> {
    let mut stmt = conn.prepare(&format!(
        "{SELECT} WHERE status = 'cancelled' AND engine <> 'local' AND bookmark_token IS NOT NULL
         ORDER BY updated_at_ms LIMIT 50"
    ))?;
    let rows = stmt
        .query_map([], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The server confirmed the end of a run cancelled here.
pub(crate) fn forget_token(conn: &Connection, run_id: &str, token: &str) -> Result<()> {
    conn.execute(
        "UPDATE dev_runs SET bookmark_token = NULL
         WHERE run_id = ?1 AND bookmark_token = ?2 AND status <> 'active'",
        params![run_id, token],
    )?;
    Ok(())
}

/// A new run row plus its local data row.
#[derive(Debug)]
pub(crate) struct NewRun<'a> {
    pub run_id: &'a str,
    pub kind: &'a str,
    pub workflow_id: &'a str,
    pub engine: &'a str,
    pub parent_run_id: Option<&'a str>,
    pub work_workflow_id: Option<&'a str>,
    pub work_stage: Option<&'a str>,
    pub project_id: &'a str,
    pub thread_id: &'a str,
    pub wire_thread_id: &'a str,
    pub wire_project_id: Option<&'a str>,
    pub request_id: Option<&'a str>,
    pub origin: &'a str,
    pub request: &'a str,
    pub labels: &'a [String],
    pub worktree: Option<&'a str>,
    pub facts: &'a Facts,
    pub now_ms: i64,
}

pub(crate) fn insert(conn: &Connection, n: &NewRun<'_>) -> Result<()> {
    conn.execute(
        "INSERT INTO dev_runs (run_id, kind, workflow_id, engine, parent_run_id,
            work_workflow_id, work_stage, project_id, thread_id, wire_thread_id, wire_project_id,
            request_id, origin, status, phase, stage, waiting_for, started_at_ms, updated_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 'active', 'start',
            'start', 'step', ?14, ?14)",
        params![
            n.run_id,
            n.kind,
            n.workflow_id,
            n.engine,
            n.parent_run_id,
            n.work_workflow_id,
            n.work_stage,
            n.project_id,
            n.thread_id,
            n.wire_thread_id,
            n.wire_project_id,
            n.request_id,
            n.origin,
            n.now_ms
        ],
    )?;
    conn.execute(
        "INSERT INTO dev_run_data (run_id, request, labels, worktree, facts)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            n.run_id,
            n.request,
            serde_json::to_string(n.labels)?,
            n.worktree,
            serde_json::to_string(n.facts)?
        ],
    )?;
    Ok(())
}

/// One hypothesis as this computer keeps it (its text never leaves).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HypothesisNote {
    pub id: String,
    pub rank: u32,
    pub round: u32,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub evidence_for: String,
    #[serde(default)]
    pub evidence_against: String,
    #[serde(default)]
    pub experiment: String,
    /// `untested`, `confirmed`, `ruled_out` or `inconclusive`.
    #[serde(default)]
    pub status: String,
}

/// One experiment as this computer keeps it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExperimentNote {
    pub hypothesis_id: String,
    pub round: u32,
    #[serde(default)]
    pub prediction: String,
    pub result: String,
    #[serde(default)]
    pub evidence: String,
}

/// A test run Desktop made itself (counts parsed from the runner's output).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunCounts {
    pub passed: bool,
    #[serde(default)]
    pub total: Option<u32>,
    #[serde(default)]
    pub failed: Option<u32>,
    #[serde(default)]
    pub compile_error: bool,
    /// The failed build is a missing symbol, with test files that parse (red's missing code).
    #[serde(default)]
    pub missing_code: bool,
    /// Where the counts came from: `report` (the runner's machine-readable report) or
    /// `heuristic` (its printed output); `None` for a run saved before it was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// One red result Tamma did not accept, kept with its step: what the next attempt was told
/// and the test run it was measured from. Local only, like the rest of [`Facts`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedRefusalRecord {
    pub step_seq: u32,
    /// [`super::trusted::RedRefusal::code`].
    pub code: String,
    /// The note the next red attempt was given.
    pub note: String,
    /// The tests the note names (undeclared failing tests, or new tests that already pass).
    #[serde(default)]
    pub names: Vec<String>,
    /// Tamma's own test run, at most [`RedRefusalRecord::MAX_OUTPUT_BYTES`] of its end.
    pub output: String,
}

impl RedRefusalRecord {
    pub const MAX_OUTPUT_BYTES: usize = 256 * 1024;
}

/// What Tamma read from one of its own test runs ([`super::trusted::measured_inputs`]), kept
/// in the run's data so a refusal or a failed check can be proven from the store. Its event
/// (`DEVRUN.TESTS.MEASURED`) carries only the counts and closed codes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeasuredRecord {
    pub step_seq: u32,
    pub stage: String,
    /// The tests by name and count, the source and the output's redacted end, plus what the
    /// stage judged from them (red's undeclared tests and re-run, green's failing guards).
    pub inputs: serde_json::Value,
}

impl MeasuredRecord {
    /// The most records a run keeps (the newest).
    pub const MAX_KEPT: usize = 32;
}

/// A coding check a step could not run on this computer, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnavailableCheck {
    pub stage: String,
    pub id: String,
    pub why: String,
    /// The check must pass for the stage to pass, so it was recorded as failed (not skipped).
    pub required: bool,
}

/// One test-contract change approved by `red_review`: records the accepted red-test hash and
/// the stated reason (e.g. a conflicting unrequested test fix, or a requirement-cited update to
/// an existing tracked test's expectation).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovedRedChange {
    pub sha256: String,
    pub reason: String,
}

/// What a stage that wrote no document of its own keeps, so a later step that names the stage
/// in `reads_stages` still reads why it ended as it did (its receipt, notes and checks).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepResult {
    pub step_seq: u32,
    pub body: String,
    /// How many documents the run had saved when this was kept, so a read can tell which of
    /// the two is newer. `None` on a result kept before this was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docs_saved: Option<usize>,
}

/// The most of one [`StepResult`] kept.
pub const MAX_STEP_RESULT: usize = 16 * 1024;

/// A deterministic test or lint run recorded against a specific worktree code fingerprint so
/// subsequent stages (`VERIFY`, `SELF_REVIEW`, etc.) reuse the verified result instead of
/// re-running the same command when the code has not changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedCommandRun {
    pub worktree_sha256: String,
    pub command: Vec<String>,
    pub outcome: crate::ports::CommandOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<super::runner_report::RunnerReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_source: Option<String>,
}

/// The person's and Tamma's words of a run before an automatic answer added its own.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WordsBefore {
    pub answers: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// What a run keeps on this computer besides its documents: the closed values the UI shows
/// and the local text the next stages need. Never sent, never in events.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Facts {
    /// The project's pinned test and lint commands (from the work run).
    #[serde(default)]
    pub test_command: Option<Vec<String>>,
    #[serde(default)]
    pub lint_command: Option<Vec<String>>,
    /// Confirmed build command for deterministic `VERIFY` in one-session mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_command: Option<Vec<String>>,
    /// Start a local coding run in one-session mode (`SESSION = "tdd"`).
    #[serde(default)]
    pub single_session: bool,
    /// Set when `SESSION` (`"tdd"`) fell back to staged `RED` after its red measurement was
    /// refused: before staged `RED` runs, Tamma resets the session's non-test production changes
    /// back to `base_oid` while preserving its test files.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub session_fallback_reset_pending: bool,
    #[serde(default)]
    pub is_bug: bool,
    /// When set, this coding run skipped `design` and `red` to fix reviewer or person-revision
    /// send-back findings directly from `green`. Closed code: `"diff_review"` or
    /// `"person_revision"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_fix_reason: Option<String>,
    /// The commit the run's change is measured against.
    #[serde(default)]
    pub base_oid: Option<String>,
    /// The work as the review that sent it back saw it, recorded once, before a direct fix's
    /// first turn: what its new tests must fail on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewed_revision: Option<super::regression_proof::ReviewedRevision>,
    /// What Tamma saw of a direct fix's new tests on that revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regression_proof: Option<super::regression_proof::RegressionProof>,
    /// What the run's earlier rounds showed: a self-review that sends the fix back starts a new
    /// round, with a `reviewed_revision` and a `regression_proof` of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regression_earlier: Option<super::regression_proof::RegressionProof>,
    /// The fix was self-reviewed since its last turn: a turn that follows is a new round.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fix_self_reviewed: bool,
    /// The test command whose run with the fix reached the proof's time limit: a project that
    /// is that slow (one that compiles) is not timed again for each later version of the fix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regression_fix_timed_out: Option<Vec<String>>,
    /// The current step's brief (from the policy that runs the run).
    #[serde(default)]
    pub brief: String,
    /// The earlier stages the current step reads (see `DevDecision::Execute::reads_stages`).
    /// Stage ids only; the results stay in `dev_run_docs`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads_stages: Vec<String>,
    /// The newest [`StepResult`] of each stage that wrote no document, by stage id.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub step_results: std::collections::BTreeMap<String, StepResult>,
    /// Every issue this run filed or reused, in the order filed (the run result's
    /// `filed_issues`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filed_issues: Vec<super::receipt::FiledIssue>,
    /// Per-run opaque random 64-hex wire tokens keyed by root-cause document SHA-256, so the
    /// same root cause sends the same opaque token while neither the text nor its plain hash
    /// ever leaves this computer.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub root_cause_wire_tokens: std::collections::BTreeMap<String, String>,
    /// The tail of Desktop's last test run (local; the next prompt and a debug hand-off read it).
    #[serde(default)]
    pub last_test_output: Option<String>,
    /// Where Tamma's last test run's verdicts came from: `report:<runner>` (the runner's
    /// machine-readable report) or `heuristic` (its printed output).
    #[serde(default)]
    pub last_test_source: Option<String>,
    /// Last executed test run keyed by worktree code fingerprint and exact command argv.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_test_run: Option<CachedCommandRun>,
    /// Last executed lint run keyed by worktree code fingerprint and exact command argv.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_lint_run: Option<CachedCommandRun>,
    // --- debug ---
    #[serde(default)]
    pub environment: Option<String>,
    #[serde(default)]
    pub reproduced: Option<bool>,
    #[serde(default)]
    pub evidence_level: Option<String>,
    #[serde(default)]
    pub hypotheses: Vec<HypothesisNote>,
    #[serde(default)]
    pub experiments: Vec<ExperimentNote>,
    #[serde(default)]
    pub masking: Vec<String>,
    #[serde(default)]
    pub matches_root_cause: Option<bool>,
    #[serde(default)]
    pub debug_checks: Vec<(String, String, String)>,
    /// Intake questions in this computer's wording, and the person's answers.
    #[serde(default)]
    pub questions: Vec<crate::requirements::ReqQuestion>,
    #[serde(default)]
    pub answers: Vec<String>,
    // --- coding ---
    #[serde(default)]
    pub baseline: Option<RunCounts>,
    /// The failing tests the run before red names (local: test names from the project).
    #[serde(default)]
    pub baseline_failing: Option<Vec<String>>,
    /// Every test the run before red names, passing or failing (see
    /// [`super::trusted::ran_tests`]).
    #[serde(default)]
    pub baseline_ran: Option<Vec<String>>,
    #[serde(default)]
    pub baseline_step: u32,
    #[serde(default)]
    pub dirty_before: Vec<(String, String)>,
    #[serde(default)]
    pub red_files: Vec<String>,
    /// Every test file the run keeps unchanged from red on: the red files and each test file
    /// git tracked then (helpers and fixtures too). A run recorded before this was kept is
    /// loaded with its `red_files` here. Not guarded: test settings in a manifest
    /// (`[[test]] test = false` in Cargo.toml, `jest` in package.json). Hashing the whole
    /// manifest would count the dependencies green rightly adds as an edit to the tests.
    #[serde(default)]
    pub guarded_test_files: Vec<String>,
    /// `guarded_test_files` as red recorded them (`red_guarded_files` in the driver): green
    /// adds the tracked test files and helpers it changed to this list, never to the files it
    /// had, so a change reverted leaves the guarded files as red's again. Empty for a run
    /// recorded before it was kept: green then adds to the files it has.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub red_guarded_files: Vec<String>,
    /// Pre-existing git-tracked test files captured at `red`, kept distinct from newly written
    /// `red_files` so the tracked-test guard can enforce requirement citations and anti-weakening
    /// checks specifically on pre-existing tracked tests.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tracked_test_files: Vec<String>,
    /// Pre-existing tracked test files modified by the current `green`/`session` attempt that
    /// passed the deterministic citation and anti-weakening guard and are up for `red_review`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_tracked_test_files: Vec<String>,
    /// Exact names of newly written tests observed running (and not skipped) at `red`, so
    /// conflict detection requires every new test to run and pass before flagging a conflict.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub red_new_tests: Vec<String>,
    /// The run's red hash was recorded before the guarded files were kept, over each whole file
    /// as read (no line-end change, no test part): it is checked the same way, so a run resumed
    /// across the upgrade does not read as an edit of its tests.
    #[serde(default)]
    pub whole_file_red_hash: bool,
    /// Tamma's own lint run after verify rewrote the guarded tests (a fixing formatter): the
    /// hash after it, and verify's hash before it. A later step that left them as the linter
    /// did reports verify's hash, so the formatter's change is not counted as the agent's.
    #[serde(default)]
    pub lint_red_hash: Option<(String, Option<String>)>,
    #[serde(default)]
    pub red_tests_sha256: Option<String>,
    /// True once this Desktop build recorded `red_tests_sha256` on a run: lets remote (`brain`)
    /// runs safely restore unreasoned/rejected edits without clobbering a run resumed from an
    /// older Desktop whose stored `red_tests_sha256` still points at the original RED snapshot.
    #[serde(default)]
    pub remote_red_hash_tracked: bool,
    /// The proposed red-test hash submitted from `green` (or `session`) with a
    /// `red_change_reason` while a remote (`brain`) coding run waits for `red_review` to accept
    /// or reject it — kept across failed attempts just like `coding::State`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed_red_tests_sha256: Option<String>,
    /// The stated reason that accompanied `proposed_red_tests_sha256`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed_red_change_reason: Option<String>,
    /// The guarded-test hash the last green or session attempt left, when Tamma's own guard
    /// checked it and refused nothing, and it changes no pre-existing tracked test: the only
    /// edit a decision on red tests edited without a reason may approve (fail closed: an edit
    /// with another hash, such as one verify refused, may only be restored).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub red_edit_approvable: Option<String>,
    /// What the last green or session attempt's edit of the red tests changed, in words, for
    /// the decision on it (see [`RedEditChanges`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub red_edit_changes: Option<RedEditChanges>,
    /// The guarded files the last step's edit of the red tests changed, as the files themselves
    /// show it against red's record (Tam-ma/tamma#875): what the refusal names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub red_edit_differences: Vec<super::refusal_check::FileDifference>,
    /// Refusals Tamma's check of the files did not confirm: Tamma's own faults, with names and
    /// hashes only, each recorded once as `DEVRUN.REFUSAL.UNCONFIRMED`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refusal_faults: Vec<RefusalFault>,
    /// This step's edit the hashes show and the files do not (Tam-ma/tamma#875), for the step's
    /// receipt: its own hash and what the local policy judges it by. Never kept.
    #[serde(skip)]
    pub unconfirmed_red_edit: Option<UnconfirmedRedHash>,
    /// Every test-contract change approved by `red_review` on this run, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub approved_red_changes: Vec<ApprovedRedChange>,
    /// Pre-existing baseline tests that failed after `green` while every newly written red test
    /// passed — the signature of a conflict between a frozen new test (or unrequested design
    /// change) and existing behaviour.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub existing_test_conflict: Vec<String>,
    /// Working-tree git blob snapshot of every pre-existing tracked test file and tracked test
    /// helper captured when the run started (before the model runs). Used as the comparison and
    /// restore baseline so uncommitted user edits are never overwritten or misattributed to the
    /// model, and files whose `#[cfg(test)]` module is later deleted stay tracked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub base_tracked_snapshot: Vec<(String, Option<String>)>,
    /// True when pre-run baseline snapshotting encountered an unreadable regular file: never
    /// fall back to restoring from the committed `base` tree when the snapshot is incomplete.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub base_tracked_snapshot_incomplete: bool,
    /// True once full base-revision test & transitive-helper discovery has been computed and
    /// cached in `tracked_test_files` for this run.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub base_discovery_done: bool,
    /// True once the run has recorded what was there before it: `dirty_before` and the snapshot
    /// of those files, next to `base_oid`. Taken when the run starts (#1153); a run an earlier
    /// version started has none.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pre_run_recorded: bool,
    /// Where the copy of each file the last refusal put back is kept (`<file>: git cat-file -p
    /// <id>`, or a link's target): the whole list, which the step's note may count instead.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub put_back_copies: Vec<String>,
    /// Transient escalation reason when a changed existing tracked test cannot be verified
    /// against the base implementation (no runnable test command, or base fails to build).
    #[serde(skip)]
    pub base_verify_escalation: Option<String>,
    /// Persistent restore journal written to the run store BEFORE in-place base verification
    /// swaps working-tree files to their `base` versions. Cleared once restored; if the process
    /// crashes or is cancelled mid-verification, the next drive/cancel replays it first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_verify_journal: Option<BaseVerifyJournal>,
    /// Original assertions from pre-existing tracked tests that were removed or modified relative
    /// to the pre-run baseline. `red_review` must approve every entry item by item with its AC.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_tracked_assertions: Vec<super::tracked_guard::ChangedAssertion>,
    /// The guarded test files as they were at each red hash a step may be held to: red's, and
    /// a green change with a reason a reviewer may accept. Tamma puts them back when a step
    /// edits them without a reason, or the reviewer rejects the change (newest last).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub red_snapshots: Vec<RedSnapshot>,
    /// What Tamma put back of the red tests before a step (its prompt names the files).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub red_restored: Option<RedRestore>,
    /// The red hash the run is held to now (red's, or a change the reviewer accepted), read
    /// from the local policy before each step: a snapshot for it is never pruned.
    #[serde(skip)]
    pub held_red_sha256: Option<String>,
    /// The working time of the step whose receipt waits to be sent (ms), charged to the run
    /// once the policy takes it.
    #[serde(default)]
    pub pending_work_ms: i64,
    /// The run's working time so far (ms): its steps' measured time, never its waits.
    #[serde(default)]
    pub work_ms: i64,
    #[serde(default)]
    pub tests_written: Option<u32>,
    #[serde(default)]
    pub tests_failed: Option<u32>,
    /// Why Tamma did not accept red's last measured result, `None` once it is accepted.
    #[serde(default)]
    pub red_refused: Option<super::trusted::RedRefusal>,
    /// Whether the last review left a critical or security finding open; `None` before one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_critical: Option<bool>,
    /// The question (its wait id) only the person answers from here on: an automatic
    /// answer was not taken, or debugging ended without a root cause.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persons_wait: Option<String>,
    /// What `answers` and `notes` held before the last automatic answer's words, to take them
    /// back when the answer is not taken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words_before_auto: Option<WordsBefore>,
    /// The filing (its command id) this computer asked the person to approve through the
    /// server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_issue_asked: Option<String>,
    /// The filing (its command id) the person approved at the run's card on this computer.
    /// Only this approval files a step sent again: a resent step alone is not one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_issue_approved: Option<String>,
    /// Why the last filing failed (`no_permission`, `no_token` or `failed`; see
    /// [`crate::deferred_issue::failure`]), shown on the run's card. Never the tracker's message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_issue_failure: Option<String>,
    /// Every red result Tamma did not accept, oldest first.
    #[serde(default)]
    pub red_refusals: Vec<RedRefusalRecord>,
    /// Pinned engine >=3 local flow definition for this run, so store refreshes mid-run never
    /// change the flow steps, bounds, or routing of an active run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declarative_flow: Option<crate::shared_flows::SharedFlow>,
    /// Pinned SHA-256 digest of `declarative_flow` (persisted explicitly because
    /// `SharedFlow::sha256` is `#[serde(skip)]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declarative_flow_sha256: Option<String>,
    /// Step metadata of the currently active declarative/Brain 2.0.0 step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_meta: Option<super::StepMeta>,
    /// Cached passing `verify_gate` result bound to a worktree fingerprint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_cache: Option<super::worktree_floors::VerifyCache>,
    /// Carries forward worktree mutation signals from an interrupted turn (`DAEMON_STOPPING` /
    /// `WAITING_FOR_LIMITS`) so the resumed turn still invalidates prior verification even if it
    /// makes no further edits.
    #[serde(default)]
    pub pending_worktree_changed: bool,
    /// Carries forward UI mutation signals from an interrupted turn.
    #[serde(default)]
    pub pending_ui_changed: bool,
    /// What Tamma read from its own test runs at red, green and verify, newest last.
    #[serde(default)]
    pub measured: Vec<MeasuredRecord>,
    #[serde(default)]
    pub tests_passed: Option<bool>,
    #[serde(default)]
    pub lint_passed: Option<bool>,
    #[serde(default)]
    pub coding_checks: Vec<(String, String, String)>,
    /// Checks a coding step said it could not run on this computer (no browser, device or
    /// service), with why: an optional one was skipped (sent as `n/a`), a required one failed.
    #[serde(default)]
    pub unavailable_checks: Vec<UnavailableCheck>,
    #[serde(default)]
    pub red_change_reason: Option<String>,
    /// The debug hand-off's confirmed root cause (for green's next attempt).
    #[serde(default)]
    pub root_cause: Option<String>,
    /// The debug hand-off's fix and how it verified it (green's next attempt reads it).
    #[serde(default)]
    pub debug_fix: Option<String>,
    /// What the person answered about missing programs before this run started (a debug
    /// hand-off's coding run's answers): its policy starts with them.
    #[serde(default)]
    pub answered_tools: super::missing_tool::Answered,
    /// The tail of Desktop's last lint run (local; the next prompt reads it).
    #[serde(default)]
    pub last_lint_output: Option<String>,
    /// Whether Desktop ran the project's tests (and saw their result) at the stage that last
    /// needed them: `Some(false)` when that stage had no test command to run, so the run never
    /// claims the tests passed or failed (see `driver::measure_coding`).
    #[serde(default)]
    pub tests_ran: Option<bool>,
    /// The same for the lint command.
    #[serde(default)]
    pub lint_ran: Option<bool>,
    /// The agent's shell failures in a row, across turns (see [`super::shell`]).
    #[serde(default)]
    pub shell_failures: Vec<super::shell::ShellFailure>,
    // --- both ---
    /// Who wrote the run's turns, as stored before the kinds of model were named:
    /// (provider instance, a model of unnamed kind). Read for the accounts only; their models
    /// are unknown. Never written now ([`Self::turn_authors`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authors: Vec<(String, String)>,
    /// Who wrote the run's turns: the account and the turn's models by kind.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub turn_authors: Vec<crate::ports::TurnAuthor>,
    /// The model's notes of the last step (shown in the next revision prompt).
    #[serde(default)]
    pub notes: Option<String>,
    /// Monotonic continuation counter incremented whenever a retention-pruned remote run
    /// (`unknown_instance`) is restarted from local state so `start` uses a fresh idempotency key.
    #[serde(default)]
    pub restart_seq: u32,
    /// Consecutive `unknown_instance` restarts without reaching an active remote step or wait.
    #[serde(default)]
    pub consecutive_unknown_instance: u32,
    /// Earliest timestamp (ms) before retrying another remote restart after repeated 404s.
    #[serde(default)]
    pub retry_after_ms: Option<i64>,
    /// Turns of step `interrupted_step` that were stopped before they finished; each ran the
    /// step again without a receipt (capped by the driver).
    #[serde(default)]
    pub interrupted_step: u32,
    #[serde(default)]
    pub interrupted_turns: u32,
    /// Closed error code of the current stall (e.g. `IMPLEMENT.DEPS.PENDING`), cleared on recovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error_code: Option<String>,
    /// Structured closed-code/count details of the current stall (e.g. pending dep approval metadata),
    /// cleared on recovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error_data: Option<serde_json::Value>,
    /// Whether the thread already received the waiting-for-update note since the last advance.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub update_wait_noted: bool,
    /// Active provider session for the current coding round + routing role so same-role,
    /// same-model stages within one coding round continue the same session without re-reading
    /// files. Always ignored by reviews and cleared when a new round begins or a turn fails.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round_session: Option<RoundCodingSession>,
}

impl Facts {
    /// The question `wait_id` is the person's from here on: an automatic answer was not taken,
    /// so its words go too.
    pub(super) fn give_wait_to_person(&mut self, wait_id: &str) {
        self.persons_wait = Some(wait_id.to_owned());
        if let Some(before) = self.words_before_auto.take() {
            self.answers.truncate(before.answers);
            self.notes = before.notes;
        }
    }
}

/// Provider session kept across non-review coding stages of the same round and routing role.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundCodingSession {
    pub round: u32,
    pub routing_role: String,
    pub account_id: String,
    pub model: String,
    pub native_thread_id: String,
}

/// Persistent restore journal for in-place base verification. Every entry stores the pre-swap
/// working-tree state of a path: `Some(oid)` for a git blob written via `hash-object -w`,
/// `Some("__tamma_symlink__:<target>")` for a symlink, or `None` if the file did not exist before.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaseVerifyJournal {
    pub worktree: String,
    pub entries: Vec<(String, Option<String>)>,
    /// SHA-256 hex digest of each file written during the base swap, so restore can detect and
    /// preserve any intervening edits made while the check ran or after a crash.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub swapped_hashes: std::collections::BTreeMap<String, String>,
}

/// An edit of the red tests, in words: the files it changed and a few of the lines each
/// removed and added, against the tests the run was held to.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedEditChanges {
    /// The edit's guarded-test hash.
    pub sha256: String,
    pub text: String,
}

/// A step's red-test hash the files did not confirm (see `Facts::unconfirmed_red_edit`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnconfirmedRedHash {
    /// The hash the step's files gave.
    pub step_sha256: String,
    /// What the receipt says of it.
    pub fact: super::receipt::UnconfirmedRedEdit,
}

/// A refusal Tamma's check of the files did not confirm (Tam-ma/tamma#875): the hash a step's
/// files gave differed from the one the run is held to, and no file differed from red's record.
/// Names and hashes only, never content.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefusalFault {
    pub step_seq: u32,
    pub stage: String,
    /// The refusal that did not stand (`red_tests_edited`).
    pub check: String,
    /// The hash the run is held to.
    pub held_sha256: String,
    /// The hash the step's files gave.
    pub step_sha256: String,
    /// The guarded files the two lists disagree on: in red's record and not guarded now, or
    /// guarded now and not in red's record.
    pub files: Vec<String>,
    /// Whether its event was recorded.
    #[serde(default)]
    pub recorded: bool,
}

impl RefusalFault {
    /// Faults kept per run (the oldest go first; each was recorded when it went). A storage
    /// floor that bounds the stored facts. No step is judged by this list, so dropping an old
    /// fault changes no outcome; a pair of hashes dropped and met again is recorded again.
    pub const MAX_KEPT: usize = 20;
}

/// The guarded test files at one red hash: each file's git blob (`None`: the file was missing).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedSnapshot {
    pub sha256: String,
    pub files: Vec<(String, Option<String>)>,
    /// The guarded paths left out of `files` because a symlink stood there (it is guarded on
    /// its own). `None`: kept before Tamma recorded them, so which were left out is unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symlinks: Option<Vec<String>>,
}

impl RedSnapshot {
    /// Snapshots kept per run: red's first one always stays.
    pub const MAX_KEPT: usize = 6;
}

/// What Tamma put back of the red tests before step `step_seq`: the files it restored, and the
/// ones that still differ that it left (it could not write them, or they hold product code
/// beside inline tests).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedRestore {
    pub step_seq: u32,
    pub restored: Vec<String>,
    #[serde(default)]
    pub left: Vec<String>,
    /// Directory outside the git worktree where overwritten test edits were preserved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_dir: Option<String>,
}

/// The local data of a run.
#[derive(Debug, Clone, Default)]
pub(crate) struct LocalData {
    pub request: String,
    pub labels: Vec<String>,
    pub worktree: Option<String>,
    pub facts: Facts,
}

pub(crate) fn data(conn: &Connection, run_id: &str) -> Result<LocalData> {
    conn.query_row(
        "SELECT request, labels, worktree, facts FROM dev_run_data WHERE run_id = ?1",
        [run_id],
        |r| {
            Ok(LocalData {
                request: r.get(0)?,
                labels: serde_json::from_str(&r.get::<_, String>(1)?).unwrap_or_default(),
                worktree: r.get(2)?,
                facts: facts_from_json(&r.get::<_, String>(3)?),
            })
        },
    )
    .optional()?
    .ok_or_else(|| WorkflowError::not_found("No debugging or coding run with that id."))
}

/// Stored facts. A run recorded before `guarded_test_files` was kept guards its red files: red
/// always guards at least those, so an empty list beside red files is such a run, and its red
/// hash was taken over the whole files as read (`Facts::whole_file_red_hash`).
fn facts_from_json(raw: &str) -> Facts {
    let mut facts: Facts = serde_json::from_str(raw).unwrap_or_default();
    if facts.guarded_test_files.is_empty() && !facts.red_files.is_empty() {
        facts.guarded_test_files.clone_from(&facts.red_files);
        facts.whole_file_red_hash = true;
    }
    facts
}

pub(crate) fn save_facts(conn: &Connection, run_id: &str, facts: &Facts) -> Result<()> {
    conn.execute(
        "UPDATE dev_run_data SET facts = ?2 WHERE run_id = ?1",
        params![run_id, serde_json::to_string(facts)?],
    )?;
    Ok(())
}

/// One local document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LocalDoc {
    pub stage: String,
    pub step_seq: u32,
    pub kind: String,
    pub sha256: String,
    pub byte_len: u64,
    pub body: String,
}

pub(crate) fn add_doc(conn: &Connection, run_id: &str, doc: &LocalDoc, now_ms: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO dev_run_docs (run_id, stage, step_seq, kind, sha256, byte_len, body,
            created_at_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            run_id,
            doc.stage,
            doc.step_seq,
            doc.kind,
            doc.sha256,
            i64::try_from(doc.byte_len).unwrap_or(i64::MAX),
            doc.body,
            now_ms
        ],
    )?;
    Ok(())
}

/// Every document of a run, oldest first.
/// How many documents a run has saved.
pub(crate) fn doc_count(conn: &Connection, run_id: &str) -> Result<usize> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM dev_run_docs WHERE run_id = ?1",
        [run_id],
        |r| r.get(0),
    )?;
    Ok(usize::try_from(n).unwrap_or(0))
}

pub(crate) fn docs(conn: &Connection, run_id: &str) -> Result<Vec<LocalDoc>> {
    let mut stmt = conn.prepare(
        "SELECT stage, step_seq, kind, sha256, byte_len, body FROM dev_run_docs
         WHERE run_id = ?1 ORDER BY doc_id",
    )?;
    let rows = stmt
        .query_map([run_id], |r| {
            Ok(LocalDoc {
                stage: r.get(0)?,
                step_seq: r.get(1)?,
                kind: r.get(2)?,
                sha256: r.get(3)?,
                byte_len: u64::try_from(r.get::<_, i64>(4)?).unwrap_or(0),
                body: r.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The newest document of `stage` (any kind when `kind` is `None`).
pub(crate) fn latest_doc(
    conn: &Connection,
    run_id: &str,
    stage: &str,
    kind: Option<&str>,
) -> Result<Option<LocalDoc>> {
    Ok(docs(conn, run_id)?
        .into_iter()
        .rev()
        .find(|d| d.stage == stage && kind.is_none_or(|k| d.kind == k)))
}

/// The newest document of `stage` from any root coding/debug run of `work_workflow_id`
/// (excluding debug hand-off children). Used to preserve the earlier coding run's design notes
/// on a direct-fix send-back round that skips `design`.
pub(crate) fn latest_work_doc(
    conn: &Connection,
    work_workflow_id: &str,
    stage: &str,
    kind: Option<&str>,
) -> Result<Option<LocalDoc>> {
    Ok(conn
        .query_row(
            "SELECT d.stage, d.step_seq, d.kind, d.sha256, d.byte_len, d.body
             FROM dev_run_docs d
             JOIN dev_runs r ON r.run_id = d.run_id
             WHERE r.work_workflow_id = ?1
               AND r.parent_run_id IS NULL
               AND d.stage = ?2
               AND (?3 IS NULL OR d.kind = ?3)
             ORDER BY d.doc_id DESC
             LIMIT 1",
            params![work_workflow_id, stage, kind],
            |r| {
                Ok(LocalDoc {
                    stage: r.get(0)?,
                    step_seq: r.get(1)?,
                    kind: r.get(2)?,
                    sha256: r.get(3)?,
                    byte_len: u64::try_from(r.get::<_, i64>(4)?).unwrap_or(0),
                    body: r.get(5)?,
                })
            },
        )
        .optional()?)
}

/// Writes every mutable column of `r`.
pub(crate) fn save(conn: &Connection, r: &DevRunRow) -> Result<()> {
    conn.execute(
        "UPDATE dev_runs SET remote_run_id = ?2, status = ?3, phase = ?4, stage = ?5,
            step_seq = ?6, waiting_for = ?7, wait = ?8, round = ?9, bookmark_token = ?10,
            pending_receipt = ?11, pending_choice = ?12, pending_answer = ?13,
            choice_at_ms = ?14, choice_command_id = ?15, answered_by = ?16, outcome_code = ?17,
            result = ?18, last_error = ?19, updated_at_ms = ?20, answered_on_device_id = ?21
         WHERE run_id = ?1",
        params![
            r.run_id,
            r.remote_run_id,
            r.status,
            r.phase,
            r.stage,
            r.step_seq,
            r.waiting_for,
            r.wait.as_ref().map(serde_json::to_string).transpose()?,
            r.round,
            r.bookmark_token,
            r.pending_receipt,
            r.pending_choice,
            r.pending_answer,
            r.choice_at_ms,
            r.choice_command_id,
            r.answered_by,
            r.outcome_code,
            r.result.as_ref().map(serde_json::to_string).transpose()?,
            r.last_error,
            r.updated_at_ms,
            r.answered_on_device_id,
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn facts_saved_before_the_stopped_turn_count_still_read() {
        let old = r#"{"test_command":["npm","run","test"],"baseline":{"passed":true},"notes":"x"}"#;
        let f: Facts = serde_json::from_str(old).unwrap();
        assert_eq!((f.interrupted_step, f.interrupted_turns), (0, 0));
        assert_eq!(f.notes.as_deref(), Some("x"));
    }

    /// A run that red finished before `guarded_test_files` was kept, resumed at green: it
    /// guards the red files it recorded, hashed the way they were recorded then, so an
    /// unchanged test is not called an edit.
    #[test]
    fn a_run_recorded_before_guarded_files_guards_its_red_files() {
        let old = r#"{"red_files":["tests/greet_test.rs"],"red_tests_sha256":"ab"}"#;
        let f = facts_from_json(old);
        assert_eq!(f.guarded_test_files, ["tests/greet_test.rs"]);
        // A run red has not reached, and one that kept its list, load as stored.
        assert!(facts_from_json("{}").guarded_test_files.is_empty());
        let kept = r#"{"red_files":["a_test.rs"],"guarded_test_files":["a_test.rs","b_test.rs"]}"#;
        assert_eq!(
            facts_from_json(kept).guarded_test_files,
            ["a_test.rs", "b_test.rs"]
        );
        // What red hashed then is what green hashes now: before this build, red hashed each
        // whole file as read. An inline Rust test module and CRLF line ends are where the two
        // ways differ.
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::create_dir_all(dir.path().join("tests")).unwrap();
        let cases = [
            (
                "src/lib.rs",
                "pub fn a() -> u8 { 1 }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn a() {}\n}\n",
            ),
            ("tests/greet_test.rs", "#[test]\r\nfn greets() {}\r\n"),
        ];
        for (path, body) in cases {
            std::fs::write(dir.path().join(path), body).unwrap();
            // The hash a build before this one recorded: path, NUL, whole content, NUL.
            let mut old = Vec::new();
            old.extend_from_slice(path.as_bytes());
            old.push(0);
            old.extend_from_slice(body.as_bytes());
            old.push(0);
            let recorded = crate::requirements::stages::sha256_hex(&old);
            let saved = format!(r#"{{"red_files":["{path}"],"red_tests_sha256":"{recorded}"}}"#);
            let f = facts_from_json(&saved);
            assert!(f.whole_file_red_hash, "{path}");
            assert_eq!(
                super::super::driver::red_hash(dir.path(), &f),
                Some(recorded),
                "{path}"
            );
            // A run recorded by this build keeps its own way of hashing.
            let current = format!(r#"{{"red_files":["{path}"],"guarded_test_files":["{path}"]}}"#);
            let f = facts_from_json(&current);
            assert!(!f.whole_file_red_hash);
            assert_eq!(
                super::super::driver::red_hash(dir.path(), &f),
                Some(super::super::trusted::red_tests_sha256(
                    dir.path(),
                    &[path.to_owned()]
                ))
            );
        }
    }
}
