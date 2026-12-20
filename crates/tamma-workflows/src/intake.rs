//! Work on an issue: intake and an up-front automation verdict.
//!
//! "Work on issue #123" (typed in chat, called as the `issue.work` tool, or fired by an issue
//! watcher with `start_work`) runs one intake for the caller's project:
//!
//! 1. **Resolve** the reference in the project's tracker ([`IssueRef`]).
//! 2. **Read** the issue in full through the governed `issue.read` tool.
//! 3. **Verdict** — combine a clarity check, the issue's risk and a rules-only dry run of every
//!    planned step against the project's automation level (the decision module's
//!    `forecast_plan`), and say exactly one of:
//!    * `Fully automatic`
//!    * `Automatic with pauses at: <steps>`
//!    * `Needs you first: <questions>`
//!
//!    The verdict goes to the project's chat and, as a comment, to the issue (itself a governed
//!    `issue.update`).
//! 4. **Start** the "Fix and merge" flow unless the person is needed first. Every step names a
//!    role (`Plan (architect)`), never a provider. The run's own gates still apply as it goes:
//!    the verdict is a forecast, not a bypass.
//! 5. **Progress** — [`Workflows::intake_tick`] posts a short update to the chat and the issue
//!    when the run waits for the person, finishes or stops.
//! 6. **Close** only when the completion check says the work is done: the run's
//!    `WORKFLOW.COMPLETION.CHECKED` verdict, applied by [`Workflows::intake_completion_checked`]
//!    right after the run completes (the ticker catches up after a restart). Only `all_done`
//!    permits one close, taken atomically when the close is sent; until then neither Tamma nor
//!    an agent can close the issue (a person still can). A run resumed after "not finished" or
//!    a failure is followed again, and its next check posts and closes under its own number.
//!
//! Start-work triggers queue every issue they find in the same transaction that records the
//! trigger, so a restart loses none of a batch. One drain starts queued issues: it claims each
//! start atomically against the limits (two runs per project, four in all, counting starts in
//! progress and live runs only), takes the project with the fewest runs first and, within a
//! project, the oldest issue. A start cut off by a restart is recovered by the ticker.
//!
//! Events carry metadata only (verdict kind, counts, ids); issue text stays in the tracker,
//! the chat transcript and the run's own brief.

use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Value};

use crate::decision::{planned_action_from_catalog, DecisionKind, PlanVerdict, PlannedAction};
use crate::engine::{definition, stage_title, StageDef};
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::governance::shipped_catalog;
use crate::issues::{fence_untrusted, Issue, IssueRef, TammaTriage, UNTRUSTED_NOTE};
use crate::orc::{ensure_orc, record_message, OrcMessage};
use crate::service::{new_id, Workflows};
use crate::tools::ToolCaller;

/// The flow intake starts.
pub const INTAKE_DEFINITION: &str = "adl.issue-to-pr";

/// People's labels that mean "not ready to work on yet". Intake asks about them only for an
/// issue Tamma has not triaged: once triage gave it a kind and an automation level, people's
/// labels are hints and only the tracker's blocked-by relation holds the work back.
const NOT_READY_LABELS: &[&str] = &[
    "needs-info",
    "needs info",
    "needs-triage",
    "question",
    "discussion",
    "blocked",
    "wontfix",
    "duplicate",
];

/// Labels that make an issue high-risk: the person decides before work starts.
const HIGH_RISK_LABELS: &[&str] = &[
    "security",
    "breaking",
    "breaking-change",
    "migration",
    "data-loss",
    "critical",
];
/// Words that show the expected result is written down.
const EXPECTATION_MARKERS: &[&str] = &[
    "expected",
    "should",
    "acceptance",
    "steps to reproduce",
    "- [ ]",
    "must",
    "so that",
];

/// Shortest issue description Tamma treats as enough to plan from.
const MIN_BODY_CHARS: usize = 40;

/// The verdict's headline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VerdictKind {
    FullyAutomatic,
    AutomaticWithPauses,
    NeedsYouFirst,
}

impl VerdictKind {
    pub fn as_str(self) -> &'static str {
        match self {
            VerdictKind::FullyAutomatic => "fully_automatic",
            VerdictKind::AutomaticWithPauses => "automatic_with_pauses",
            VerdictKind::NeedsYouFirst => "needs_you_first",
        }
    }
}

/// The up-front verdict for one issue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IntakeVerdict {
    pub kind: VerdictKind,
    /// Steps that will wait for the person (`Automatic with pauses at: …`).
    pub pauses: Vec<String>,
    /// What the person must answer first (`Needs you first: …`).
    pub questions: Vec<String>,
    /// The label that made the issue high-risk, if any.
    pub risk: Option<String>,
    /// The headline, exactly as shown.
    pub headline: String,
}

/// Questions the issue must answer before planning (deterministic; no model).
pub fn clarity_questions(issue: &Issue) -> Vec<String> {
    let mut out = Vec::new();
    let body = issue.body.trim();
    if issue.title.trim().is_empty() {
        out.push("What is this issue about? It has no title.".to_owned());
    }
    if body.chars().count() < MIN_BODY_CHARS {
        out.push("What should change, and how will we know it works? The description is too short to plan from.".to_owned());
    } else {
        let lower = body.to_lowercase();
        if !EXPECTATION_MARKERS.iter().any(|m| lower.contains(m)) {
            out.push(
                "What is the expected result? The issue does not say what done looks like."
                    .to_owned(),
            );
        }
    }
    if !TammaTriage::from_labels(&issue.labels).is_triaged() {
        for label in &issue.labels {
            let l = label.to_lowercase();
            if NOT_READY_LABELS.contains(&l.as_str()) {
                out.push(format!(
                    "The issue is labelled \"{label}\". Is it ready to work on?"
                ));
            }
        }
    }
    if issue.blocked {
        out.push("Another issue blocks this one. Should it be worked on anyway?".to_owned());
    }
    if issue.state == "closed" {
        out.push("The issue is closed. Should it be reopened and worked on?".to_owned());
    }
    out
}

/// The label that makes an issue high-risk, if any.
pub fn issue_risk(issue: &Issue) -> Option<String> {
    issue
        .labels
        .iter()
        .find(|l| HIGH_RISK_LABELS.contains(&l.to_lowercase().as_str()))
        .cloned()
}

/// Combines the clarity check, risk and the automation forecast into one verdict.
pub fn verdict(
    questions: Vec<String>,
    risk: Option<String>,
    forecast: &crate::decision::PlanForecast,
) -> IntakeVerdict {
    let mut questions = questions;
    if let Some(label) = &risk {
        questions.push(format!(
            "The issue is labelled \"{label}\". Should Tamma go ahead with it?"
        ));
    }
    if forecast.verdict == PlanVerdict::NeedsYouFirst {
        if let Some(first) = forecast.pauses.first() {
            questions.push(format!(
                "May Tamma go ahead with \"{}\"? It needs your OK at the current automation level.",
                first.step
            ));
        }
    }
    let pauses: Vec<String> = forecast
        .pause_steps()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let kind = if !questions.is_empty() {
        VerdictKind::NeedsYouFirst
    } else if pauses.is_empty() {
        VerdictKind::FullyAutomatic
    } else {
        VerdictKind::AutomaticWithPauses
    };
    let headline = match kind {
        VerdictKind::FullyAutomatic => "Fully automatic".to_owned(),
        VerdictKind::AutomaticWithPauses => {
            format!("Automatic with pauses at: {}", pauses.join(", "))
        }
        VerdictKind::NeedsYouFirst => format!("Needs you first: {}", questions.join(" ")),
    };
    IntakeVerdict {
        kind,
        pauses,
        questions,
        risk,
        headline,
    }
}

/// `"work on issue #123"`, `"fix ENG-12"`, `"pick up <link>"` → the issue reference.
pub fn parse_work_request(text: &str) -> Option<String> {
    let t = text.trim().trim_end_matches(['.', '!', '?']).trim();
    let lower = t.to_lowercase();
    let mut rest = None;
    for prefix in [
        "please work on ",
        "work on ",
        "start work on ",
        "start working on ",
        "start on ",
        "pick up ",
        "take on ",
        "fix ",
    ] {
        if lower.starts_with(prefix) {
            rest = Some(t[prefix.len()..].trim());
            break;
        }
    }
    let rest = rest?;
    let named_issue = rest.to_lowercase().starts_with("issue ");
    let rest = if named_issue { rest[6..].trim() } else { rest };
    if rest.is_empty() || rest.split_whitespace().count() != 1 {
        return None;
    }
    // "fix 404" is about an error code, and "fix utf-8" about an encoding: without the word
    // "issue", only a reference that cannot mean anything else counts.
    let unambiguous = rest.contains('#') || rest.starts_with("https://");
    let bare_number = rest.chars().all(|c| c.is_ascii_digit());
    let fix = lower.starts_with("fix ");
    if !named_issue && (bare_number || (fix && !unambiguous)) {
        return None;
    }
    IssueRef::parse(rest).ok().map(|_| rest.to_owned())
}

/// A stable workflow `issue_id` for an issue reference (`github:acme-app-7`).
fn stable_issue_id(tracker: &str, display: &str) -> String {
    let body: String = display
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let id = format!("{tracker}:{}", body.trim_matches('-'));
    id.chars().take(120).collect()
}

/// The one key an issue has in its project's intake records, however it was named.
///
/// A project's issue tools only reach the project's own GitHub repository (the tracker refuses
/// any other), so `#7`, `acme/app#7` and an issue link are the same issue: `#7`. Linear keys
/// are compared without case, and a local issue keeps its own `local#12`.
///
/// Use it only for an issue the tracker already resolved: a reference naming another
/// repository must reach the tracker as written, so the tracker can refuse it.
pub fn intake_key(issue: &IssueRef) -> String {
    match (issue.tracker, issue.number, &issue.key) {
        (crate::issues::Tracker::Linear, _, Some(key)) => {
            let key = key.to_ascii_uppercase();
            match key.rsplit_once('-') {
                Some((team, n)) => match n.parse::<u64>() {
                    Ok(n) => format!("{team}-{n}"),
                    Err(_) => key,
                },
                None => key,
            }
        }
        (crate::issues::Tracker::Local, _, _) => issue.display(),
        (_, Some(n), _) => format!("#{n}"),
        _ => issue.display(),
    }
}

/// An issue title as one bounded line (for chat; never for a prompt).
fn one_line(s: &str, max: usize) -> String {
    let joined: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    tamma_core::redact::sanitize(&joined, max)
}

/// The note after a chat message about posting on the issue, by the `issue.update` outcome.
fn post_note(status: &str, close: bool) -> &'static str {
    match (status, close) {
        ("completed", _) => "",
        ("needs_you", true) => " (Closing the issue needs your OK at the current automation level.)",
        ("needs_you", false) => {
            " (Posting this on the issue needs your OK at the current automation level.)"
        }
        ("denied", _) => {
            " (Not posted on the issue: updating issues is turned off in this project's automation settings.)"
        }
        _ => " (Tamma could not post this on the issue.)",
    }
}

fn tracker_name(issue: &IssueRef) -> &'static str {
    issue.tracker.as_str()
}

fn clip(s: &str, max: usize) -> String {
    tamma_core::redact::truncate_to_budget(s, max).into_owned()
}

/// How intake was started (recorded for the Activity view; metadata only).
fn origin_of(caller: &ToolCaller) -> &'static str {
    match caller {
        ToolCaller::Tamma { .. } => "tamma",
        ToolCaller::Agent { .. } => "agent",
        ToolCaller::Person { .. } => "person",
    }
}

/// One intake row.
#[derive(Debug, Clone)]
struct IntakeRow {
    intake_id: String,
    project_id: String,
    issue: String,
    attempt: i64,
    state: String,
    workflow_id: Option<String>,
    last_status: Option<String>,
    claimed_at_ms: Option<i64>,
    /// The tracker the issue was found in (`github`, `linear`, `local`).
    tracker: String,
}

impl IntakeRow {
    /// The issue, in the tracker it was stored with: a stored `#7` stays this project's GitHub
    /// issue even if the project's trackers change, and never becomes another tracker's `#7`.
    fn issue_ref(&self) -> Option<IssueRef> {
        let tracker = match self.tracker.as_str() {
            "github" => crate::issues::Tracker::Github,
            "linear" => crate::issues::Tracker::Linear,
            "local" => crate::issues::Tracker::Local,
            _ => return None,
        };
        IssueRef::stored(tracker, &self.issue).ok()
    }

    /// [`Self::issue_ref`] as a tool argument that parses back to the same issue.
    fn issue_arg(&self) -> String {
        self.issue_ref()
            .map_or_else(|| self.issue.clone(), |r| r.to_arg())
    }
}

const INTAKE_COLUMNS: &str = "intake_id, project_id, issue, attempt, state, workflow_id, last_status, claimed_at_ms, tracker";

fn intake_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<IntakeRow> {
    Ok(IntakeRow {
        intake_id: r.get(0)?,
        project_id: r.get(1)?,
        issue: r.get(2)?,
        attempt: r.get(3)?,
        state: r.get(4)?,
        workflow_id: r.get(5)?,
        last_status: r.get(6)?,
        claimed_at_ms: r.get(7)?,
        tracker: r.get(8)?,
    })
}

fn load_intake(
    conn: &rusqlite::Connection,
    project_id: &str,
    issue: &str,
) -> Result<Option<IntakeRow>> {
    Ok(conn
        .query_row(
            &format!("SELECT {INTAKE_COLUMNS} FROM intakes WHERE project_id = ?1 AND issue = ?2"),
            params![project_id, issue],
            intake_row,
        )
        .optional()?)
}

/// An intake the caller has claimed or just written. The product never deletes or rekeys an
/// intake, so a missing row is a database error like any other.
fn require_intake(conn: &rusqlite::Connection, project_id: &str, issue: &str) -> Result<IntakeRow> {
    Ok(conn.query_row(
        &format!("SELECT {INTAKE_COLUMNS} FROM intakes WHERE project_id = ?1 AND issue = ?2"),
        params![project_id, issue],
        intake_row,
    )?)
}

/// Intake states in which the issue is already being worked on (a new request is a no-op).
const ACTIVE: &[&str] = &["running", "awaiting_check", "closing"];
/// A start or a close that has not settled after this long was cut off by a restart.
const STALE_CLAIM_MS: i64 = 10 * 60_000;

fn is_active(row: &IntakeRow, now_ms: i64) -> bool {
    ACTIVE.contains(&row.state.as_str())
        || (row.state == "starting"
            && row
                .claimed_at_ms
                .is_some_and(|at| now_ms - at < STALE_CLAIM_MS))
}

/// The run an attempt's start already created, from `workflow.start`'s receipt (a start cut
/// off between creating its run and recording it on the intake).
fn started_run(tx: &rusqlite::Connection, intake_id: &str, attempt: i64) -> Result<Option<String>> {
    let response: Option<String> = tx
        .query_row(
            "SELECT response FROM receipts WHERE scope = 'workflow.start' AND command_id = ?1",
            [format!("{intake_id}-{attempt}")],
            |r| r.get(0),
        )
        .optional()?;
    Ok(response
        .and_then(|r| serde_json::from_str::<Value>(&r).ok())
        .and_then(|v| v["workflow_id"].as_str().map(str::to_owned)))
}

/// The start-work queue starts at most this many runs at once in one project, and at most
/// [`MAX_RUNS_TOTAL`] across projects. A run counts while it is being started or is running
/// and alive (driven now, or changed within [`STALE_CLAIM_MS`]): a run nothing drives any
/// more cannot hold a place forever.
const MAX_RUNS_PER_PROJECT: usize = 2;
const MAX_RUNS_TOTAL: usize = 4;

/// Queues the issues a start-work trigger found, inside the transaction that records the
/// trigger and moves the watcher's cursor, in the order they were found. An issue Tamma took
/// on before (in any state) is left alone, so Tamma's own comments never start another round.
pub(crate) fn enqueue_in(
    tx: &rusqlite::Connection,
    project_id: &str,
    repo: Option<&str>,
    keys: &[String],
    now: &str,
) -> Result<usize> {
    let mut queued = 0;
    for key in keys {
        let named = match repo.filter(|r| !r.is_empty() && key.starts_with('#')) {
            Some(repo) => format!("{repo}{key}"),
            None => key.clone(),
        };
        let Ok(reference) = IssueRef::parse(&named) else {
            continue;
        };
        let issue = intake_key(&reference);
        let intake_id = format!("intake-{}", new_id());
        let inserted = tx.execute(
            "INSERT INTO intakes (intake_id, project_id, issue, tracker, attempt, verdict, state,
                queue_seq, origin, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, 0, 'queued', 'queued',
                (SELECT COALESCE(MAX(queue_seq), 0) + 1 FROM intakes), 'tamma', ?5, ?5)
             ON CONFLICT (project_id, issue) DO NOTHING",
            params![intake_id, project_id, issue, tracker_name(&reference), now],
        )?;
        if inserted == 1 {
            queued += 1;
            let row = IntakeRow {
                intake_id,
                project_id: project_id.to_owned(),
                issue,
                attempt: 0,
                state: "queued".to_owned(),
                workflow_id: None,
                last_status: None,
                claimed_at_ms: None,
                tracker: tracker_name(&reference).to_owned(),
            };
            ev(
                "ORC.INTAKE.UPDATED",
                intake_payload(&row, json!({"status": "queued"})),
            )
            .tag("projectId", project_id)
            .tag("intakeId", &row.intake_id)
            .emit(tx)?;
        }
    }
    Ok(queued)
}

fn intake_payload(row: &IntakeRow, extra: Value) -> Value {
    let mut payload = json!({
        "projectId": row.project_id,
        "intakeId": row.intake_id,
        "issue": row.issue,
        "state": row.state,
        "attempt": row.attempt,
    });
    if let Some(w) = &row.workflow_id {
        payload["workflowId"] = json!(w);
    }
    if let (Some(o), Value::Object(e)) = (payload.as_object_mut(), extra) {
        o.extend(e);
    }
    payload
}

/// A finished-but-not-done or stopped issue run was resumed (`workflow.resume`, inside its
/// transaction): the intake follows the run again, so the run's next completion check applies
/// to it. The resume cleared the run's earlier verdict, and a restart cannot split the two.
pub(crate) fn follow_resumed_run(
    tx: &rusqlite::Connection,
    workflow_id: &str,
    now: &str,
) -> Result<()> {
    let row = tx
        .query_row(
            &format!(
                "SELECT {INTAKE_COLUMNS} FROM intakes
                 WHERE workflow_id = ?1 AND state IN ('not_done', 'stopped', 'awaiting_check')"
            ),
            [workflow_id],
            intake_row,
        )
        .optional()?;
    let Some(mut row) = row else {
        return Ok(());
    };
    tx.execute(
        "UPDATE intakes SET state = 'running', last_status = 'running', done = 0,
            progress_seq = progress_seq + 1, updated_at = ?2
         WHERE intake_id = ?1",
        params![row.intake_id, now],
    )?;
    row.state = "running".to_owned();
    ev(
        "ORC.INTAKE.UPDATED",
        intake_payload(&row, json!({"status": "running", "resumed": true})),
    )
    .tag("projectId", &row.project_id)
    .tag("intakeId", &row.intake_id)
    .emit(tx)
}

/// How an issue close went, for the intake's close permit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CloseOutcome {
    Closed,
    /// The tracker refused before acting: the permit is restored.
    Refused,
    /// The outcome is unknown: the intake waits for [`Workflows::intake_tick`] to check.
    Unknown,
}

impl Workflows {
    /// The project's Tamma as a tool caller (for progress updates and triggers).
    fn tamma_caller(&self, project_id: &str) -> Result<ToolCaller> {
        let now = self.now();
        let orc_id = self.tx(|tx| ensure_orc(tx, project_id, &now))?;
        Ok(ToolCaller::Tamma {
            project_id: project_id.to_owned(),
            orc_id,
        })
    }

    /// Posts one Tamma message to the project's chat.
    fn intake_say(&self, project_id: &str, text: &str) -> Result<()> {
        let now = self.now();
        self.tx(|tx| {
            let orc_id = ensure_orc(tx, project_id, &now)?;
            let id = record_message(
                tx,
                &OrcMessage {
                    channel: "chat",
                    direction: "outbound",
                    project_id,
                    kind: "intake",
                    body: json!({"text": text}),
                    correlation_id: None,
                    causation_id: None,
                },
                &now,
            )?;
            ev(
                "ORC.MESSAGE.APPENDED",
                json!({"projectId": project_id, "text": text, "author": "orc", "messageId": id}),
            )
            .tag("projectId", project_id)
            .tag("orcId", &orc_id)
            .emit(tx)
        })
    }

    /// Posts to the chat from a background path: a failed post is logged, and the work for
    /// other issues goes on.
    fn intake_say_or_log(&self, project_id: &str, text: &str) {
        if let Err(e) = self.intake_say(project_id, text) {
            tracing::warn!(error = %e, "could not post an issue update to the project chat");
        }
    }

    /// Comments on the issue through the governed `issue.update` tool. Returns the tool status
    /// (`completed`, `needs_you`, `denied`) or `failed`.
    ///
    /// A person asking for work confirmed taking on the issue, not every post on it: their
    /// comments go out unconfirmed, so `issue.update`'s own level still decides.
    fn intake_comment(
        &self,
        caller: &ToolCaller,
        issue: &str,
        comment: &str,
        command_id: &str,
        close: bool,
    ) -> String {
        let caller = match caller {
            ToolCaller::Person {
                project_id,
                principal,
                ..
            } => ToolCaller::Person {
                project_id: project_id.clone(),
                principal: principal.clone(),
                confirmed: false,
            },
            other => other.clone(),
        };
        let mut args = json!({"issue": issue, "comment": comment, "command_id": command_id});
        if close {
            args["state"] = json!("closed");
        }
        match self.builtin_tool_call(&caller, "issue.update", args) {
            Ok(v) => v["status"].as_str().unwrap_or("failed").to_owned(),
            Err(_) => "failed".to_owned(),
        }
    }

    fn intake_event(&self, ty: &'static str, row: &IntakeRow, extra: Value) -> Result<()> {
        let payload = intake_payload(row, extra);
        self.tx(|tx| {
            ev(ty, payload.clone())
                .tag("projectId", &row.project_id)
                .tag("intakeId", &row.intake_id)
                .emit(tx)
        })
    }

    /// The forecast of every planned step of the intake flow at the project's current
    /// automation level (rules only: no audit events, no remote decider, nothing runs).
    pub fn intake_forecast(&self) -> Result<crate::decision::PlanForecast> {
        // The shipped catalog always holds the intake flow (`engine::catalog`).
        let def = definition(INTAKE_DEFINITION).expect("the shipped catalog has the intake flow");
        let policy = self.read(crate::policy::load_policy)?;
        let dial = policy.global_dial;
        let catalog = shipped_catalog();
        let mut planned: Vec<PlannedAction> = def
            .stages
            .iter()
            .map(|stage| {
                let kind = match stage {
                    StageDef::Lifecycle { spec, .. }
                        if spec.document_type == crate::documents::DocumentTypeKey::Plan =>
                    {
                        DecisionKind::PlanAcceptance
                    }
                    StageDef::Lifecycle { .. } => DecisionKind::ReviewAcceptance,
                    _ => DecisionKind::ToolApproval,
                };
                planned_action_from_catalog(
                    format!("{} ({})", stage_title(stage.id()), stage.agent()),
                    kind,
                    catalog,
                    &policy,
                    &stage.action_key(),
                    dial,
                )
            })
            .collect();
        planned.push(planned_action_from_catalog(
            "Update the issue (Tamma)",
            DecisionKind::ToolApproval,
            catalog,
            &policy,
            "tool:issue.update",
            dial,
        ));
        Ok(crate::decision::forecast_planned_actions(dial, &planned))
    }

    /// True when the latest intake of `issue` in `project_id` finished, its completion check
    /// said the work is done, and the issue has not been closed for it yet.
    pub fn intake_done(&self, project_id: &str, issue: &IssueRef) -> Result<bool> {
        let key = intake_key(issue);
        self.read(|c| {
            Ok(c.query_row(
                "SELECT 1 FROM intakes
                 WHERE project_id = ?1 AND issue = ?2 AND state = 'done' AND done = 1",
                params![project_id, key],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
        })
    }

    /// Takes the one close a "done" intake permits, atomically: two closes cannot both use
    /// it, and a close cut off by a restart is checked later ([`Self::intake_tick`]).
    pub(crate) fn intake_claim_close(&self, project_id: &str, issue: &IssueRef) -> Result<bool> {
        let key = intake_key(issue);
        let (now, now_ms) = (self.now(), self.now_ms());
        self.tx(|tx| {
            Ok(tx.execute(
                "UPDATE intakes SET state = 'closing', done = 0, claimed_at_ms = ?3, updated_at = ?4
                 WHERE project_id = ?1 AND issue = ?2 AND state = 'done' AND done = 1",
                params![project_id, key, now_ms, now],
            )? == 1)
        })
    }

    /// Settles a claimed close (see [`Self::intake_claim_close`]).
    pub(crate) fn intake_close_settled(
        &self,
        project_id: &str,
        issue: &IssueRef,
        outcome: CloseOutcome,
    ) -> Result<()> {
        let key = intake_key(issue);
        let now = self.now();
        let (state, done) = match outcome {
            CloseOutcome::Closed => ("closed", 0),
            CloseOutcome::Refused => ("done", 1),
            CloseOutcome::Unknown => return Ok(()),
        };
        self.tx(|tx| {
            tx.execute(
                "UPDATE intakes SET state = ?3, done = ?4, updated_at = ?5
                 WHERE project_id = ?1 AND issue = ?2 AND state = 'closing'",
                params![project_id, key, state, done, now],
            )?;
            Ok(())
        })
    }

    /// A person closed the issue themselves: a pending "done" is no longer needed.
    pub(crate) fn intake_mark_closed(&self, project_id: &str, issue: &IssueRef) -> Result<()> {
        let key = intake_key(issue);
        let now = self.now();
        self.tx(|tx| {
            tx.execute(
                "UPDATE intakes SET state = 'closed', done = 0, updated_at = ?3
                 WHERE project_id = ?1 AND issue = ?2 AND state = 'done'",
                params![project_id, key, now],
            )?;
            Ok(())
        })
    }

    /// One intake for `caller`'s project (already governed as `issue.work`).
    /// `claim` is the intake id the start-work queue claimed for this issue, if any: that
    /// claim is this start, not a competing one.
    pub(crate) fn intake_run(
        &self,
        caller: &ToolCaller,
        issue: &IssueRef,
        claim: Option<&str>,
        unless_open_on: Option<&str>,
    ) -> Result<Value> {
        let project_id = caller.project_id().to_owned();
        let asked = issue.display();

        // 1-2. Read the issue as it was named (governed). The tracker resolves it and refuses
        // a repository other than the project's own before anything else happens.
        let read =
            self.builtin_tool_call(caller, "issue.read", json!({"issue": issue.to_arg()}))?;
        match read["status"].as_str() {
            Some("completed") => {}
            Some("needs_you") => {
                let text = format!(
                    "Needs you first: may Tamma read {asked}? Reading issues needs your OK at the current automation level."
                );
                self.intake_say(&project_id, &text)?;
                return Ok(
                    json!({"state": "needs_you", "verdict": VerdictKind::NeedsYouFirst, "headline": text}),
                );
            }
            _ => {
                let text = format!(
                    "Tamma cannot take on {asked}: reading issues is turned off in this project's automation settings."
                );
                self.intake_say(&project_id, &text)?;
                return Ok(json!({"state": "denied", "headline": text}));
            }
        }
        let found: Issue = serde_json::from_value(json!({
            "tracker": read["result"]["tracker"],
            "reference": read["result"]["reference"],
            "title": read["result"]["title"],
            "body": read["result"]["body"],
            "state": read["result"]["state"],
            "labels": read["result"]["labels"],
            "comments": read["result"]["comments"],
            "linked_prs": read["result"]["linked_prs"],
            "url": read["result"]["url"],
            "updated_at": read["result"]["updated_at"],
            "blocked": read["result"]["blocked"].as_bool().unwrap_or(false),
        }))
        .map_err(|_| WorkflowError::invalid("the issue could not be read"))?;
        // Only now, with the tracker's own resolved reference, is the key safe to use.
        // The reference keeps the tracker that answered, so a bare `#N` stays in it.
        let resolved = IssueRef::stored(found.tracker, &found.reference)
            .or_else(|_| IssueRef::parse(&found.reference))
            .unwrap_or_else(|_| issue.clone());
        let key = intake_key(&resolved);

        // 3. Verdict: clarity + risk + rules-only forecast of every planned step, plus the
        // start itself: the same `workflow.control` gate as any other flow start. Tamma starts
        // only when that is automatic; a person asking at Tamma Desktop is the OK.
        let forecast = self.intake_forecast()?;
        let start_gate = self
            .read(|c| Ok(crate::policy::decide(c, "platform-task:workflow.control")?.decision))?;
        let person = matches!(
            caller,
            ToolCaller::Person {
                confirmed: true,
                ..
            }
        );
        let mut questions = clarity_questions(&found);
        match start_gate {
            crate::governance::Decision::Automated => {}
            crate::governance::Decision::Human if person => {}
            crate::governance::Decision::Human => questions.push(
                "May Tamma start work on this issue? Starting work needs your OK at the current automation level."
                    .to_owned(),
            ),
            crate::governance::Decision::Denied => questions.push(
                "Starting work is turned off in this project's automation settings. Should it be turned on?"
                    .to_owned(),
            ),
        }
        let v = verdict(questions, issue_risk(&found), &forecast);

        // Claim the issue in one transaction: a second request (chat and a watcher at once)
        // sees the claim and starts nothing.
        let (now, now_ms) = (self.now(), self.now_ms());
        let tracker = tracker_name(&resolved);
        let origin = origin_of(caller);
        let state = if v.kind == VerdictKind::NeedsYouFirst {
            "needs_you"
        } else {
            "starting"
        };
        let claim = self.tx(|tx| {
            let prior = load_intake(tx, &project_id, &key)?;
            match prior {
                Some(p)
                    if is_active(&p, now_ms)
                        && !(p.state == "starting" && claim == Some(p.intake_id.as_str())) =>
                {
                    return Ok(Err((p, false)))
                }
                Some(p) => {
                    // A start cut off after it created its run: follow that run, never a second.
                    if p.state == "starting" && p.workflow_id.is_none() {
                        if let Some(w) = started_run(tx, &p.intake_id, p.attempt)? {
                            tx.execute(
                                "UPDATE intakes SET state = 'running', workflow_id = ?2,
                                    last_status = 'running', updated_at = ?3
                                 WHERE intake_id = ?1 AND state = 'starting' AND attempt = ?4
                                   AND workflow_id IS NULL",
                                params![p.intake_id, w, now, p.attempt],
                            )?;
                            let followed = require_intake(tx, &project_id, &key)?;
                            return Ok(Err((followed, true)));
                        }
                    }
                    tx.execute(
                        "UPDATE intakes SET attempt = attempt + 1, verdict = ?2, state = ?3,
                            workflow_id = NULL, last_status = NULL, done = 0, claimed_at_ms = ?4,
                            origin = ?5, updated_at = ?6
                         WHERE intake_id = ?1",
                        params![p.intake_id, v.kind.as_str(), state, now_ms, origin, now],
                    )?;
                }
                None => {
                    tx.execute(
                        "INSERT INTO intakes (intake_id, project_id, issue, tracker, verdict, state,
                            claimed_at_ms, origin, created_at, updated_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
                        params![
                            format!("intake-{}", new_id()),
                            project_id,
                            key,
                            tracker,
                            v.kind.as_str(),
                            state,
                            now_ms,
                            origin,
                            now
                        ],
                    )?;
                }
            }
            require_intake(tx, &project_id, &key).map(Ok)
        })?;
        let row = match claim {
            Ok(row) => row,
            Err((active, followed)) => {
                if followed {
                    self.intake_event(
                        "ORC.INTAKE.UPDATED",
                        &active,
                        json!({"status": "running", "recovered": true}),
                    )?;
                }
                return Ok(json!({
                    "intake_id": active.intake_id, "state": active.state,
                    "workflow_id": active.workflow_id,
                    "message": format!("Tamma is already working on {key}."),
                }));
            }
        };
        // From here the claim is this call's, identified by its attempt and claim time. Any
        // error releases it (so the issue does not sit in `starting` until it goes stale).
        let token = std::cell::Cell::new(row.claimed_at_ms);
        let result = (|| -> Result<Value> {
            self.intake_event(
                "ORC.INTAKE.VERDICT",
                &row,
                json!({
                    "verdict": v.kind,
                    "pauses": v.pauses.len(),
                    "questions": v.questions.len(),
                    "risk": if v.risk.is_some() { "high" } else { "normal" },
                    "dial": forecast.dial,
                    "origin": origin,
                }),
            )?;

            // Tell the person in chat and on the issue.
            let steps: Vec<String> = definition(INTAKE_DEFINITION)
                .map(|d| {
                    d.stages
                        .iter()
                        .map(|s| format!("{} ({})", stage_title(s.id()), s.agent()))
                        .collect()
                })
                .unwrap_or_default();
            let plan_line = format!("Plan: {}.", steps.join(" → "));
            let next = match v.kind {
                VerdictKind::NeedsYouFirst => format!(
                "Tamma will not start until you answer. Then say \"work on issue {key}\" again."
            ),
                _ => "Starting now.".to_owned(),
            };
            let chat_text = format!(
                "{key}: \"{}\"\n{}\n{plan_line}\n{next}",
                one_line(&found.title, 120),
                v.headline
            );
            let comment_text = format!(
                "Tamma's up-front verdict for this issue: **{}**\n\n{plan_line}\n\n{next}",
                v.headline
            );
            let comment = self.intake_comment(
                caller,
                &resolved.to_arg(),
                &comment_text,
                &format!("{}-{}-verdict", row.intake_id, row.attempt),
                false,
            );
            let note = post_note(&comment, false);
            self.intake_say(&project_id, &format!("{chat_text}{note}"))?;

            if v.kind == VerdictKind::NeedsYouFirst {
                return Ok(json!({
                    "intake_id": row.intake_id, "state": "needs_you", "verdict": v.kind,
                    "headline": v.headline, "questions": v.questions, "comment": comment,
                }));
            }

            // 4. Start the flow (its own gates still apply at run time). The verdict above already
            // held the start back unless the `workflow.control` gate allows it for this caller; the
            // flow's start carries no check commands, so nothing else needs a proposal.
            let may_start = start_gate == crate::governance::Decision::Automated
                || (person && start_gate == crate::governance::Decision::Human);
            // Renew the claim just before the run is created. A start that lost it (it stalled
            // past the stale limit and was recovered, or a newer attempt took over) creates
            // nothing.
            if may_start {
                let renewed = self.now_ms();
                let owned = self.tx(|tx| {
                    Ok(tx.execute(
                        "UPDATE intakes SET claimed_at_ms = ?4, updated_at = ?5
                     WHERE intake_id = ?1 AND state = 'starting' AND attempt = ?2
                       AND claimed_at_ms IS ?3 AND workflow_id IS NULL",
                        params![row.intake_id, row.attempt, token.get(), renewed, self.now()],
                    )? == 1)
                })?;
                if !owned {
                    return self.intake_superseded(&project_id, &key);
                }
                token.set(Some(renewed));
            }
            let start = if may_start {
                // Issue text is written by whoever filed the issue: every agent of the flow gets it
                // fenced as data, and the run's own title names only the issue.
                let brief = format!(
                    "{UNTRUSTED_NOTE}\n\nThe issue to work on ({key}):\n{}",
                    fence_untrusted(&clip(
                        &format!("Title: {}\n\n{}", found.title.trim(), found.body.trim()),
                        8000
                    ))
                );
                let mut start = json!({
                    "definition_id": INTAKE_DEFINITION,
                    "project_id": project_id,
                    "issue_id": stable_issue_id(tracker, &found.reference),
                    "title": format!("Work on {key}"),
                    "brief": brief,
                    "wait": false,
                    "command_id": format!("{}-{}", row.intake_id, row.attempt),
                });
                // The issue gathers its requirements before planning, in the project's thread.
                if self.requirements_gate_enabled() {
                    let origin = if tracker == "linear" {
                        "connector"
                    } else {
                        "issue"
                    };
                    start["requirements"] = json!({"origin": origin, "request_id": format!("{}-{}", row.intake_id, row.attempt)});
                }
                match unless_open_on {
                    // A Tamma turn's own start: refused in its transaction while the thread's
                    // requirements run is open (#529).
                    Some(thread) => self.workflow_start_unless_requirements_open(
                        start,
                        &caller.principal(),
                        thread,
                    ),
                    None => self.workflow_start(start, &caller.principal()),
                }
            } else {
                Err(WorkflowError::invalid("Starting work needs your OK."))
            };
            let now = self.now();
            match start {
                Ok(status) => {
                    let workflow_id = status["workflow_id"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned();
                    let recorded = self.tx(|tx| {
                    Ok(tx.execute(
                        "UPDATE intakes SET state = 'running', workflow_id = ?2, last_status = 'running',
                            updated_at = ?3
                         WHERE intake_id = ?1 AND state = 'starting' AND attempt = ?4
                           AND workflow_id IS NULL",
                        params![row.intake_id, workflow_id, now, row.attempt],
                    )? == 1)
                })?;
                    if !recorded {
                        // The claim was lost while the run was being created. Unless the intake
                        // already follows this very run (recovery found its receipt), cancel it:
                        // the issue never has two runs.
                        let follows = self
                            .read(|c| load_intake(c, &project_id, &key))?
                            .and_then(|r| r.workflow_id)
                            == Some(workflow_id.clone());
                        if !follows {
                            if let Err(e) = self.workflow_cancel(
                                json!({
                                    "workflow_id": workflow_id,
                                    "reason": "Another start of this issue took over.",
                                }),
                                &caller.principal(),
                            ) {
                                tracing::warn!(error = %e, "could not cancel a superseded start");
                            }
                            return self.intake_superseded(&project_id, &key);
                        }
                    }
                    let row = self.read(|c| require_intake(c, &project_id, &key))?;
                    self.intake_event("ORC.INTAKE.UPDATED", &row, json!({"status": "running"}))?;
                    Ok(json!({
                        "intake_id": row.intake_id, "state": "running", "verdict": v.kind,
                        "headline": v.headline, "workflow_id": workflow_id, "comment": comment,
                    }))
                }
                // Nothing started; the claim is let go below and the turn reads the refusal.
                Err(e)
                    if e.stable_code()
                        == Some(crate::requirements::driver::REQUIREMENTS_OPEN_CODE) =>
                {
                    Err(e)
                }
                Err(e) => {
                    self.tx(|tx| {
                        tx.execute(
                            "UPDATE intakes SET state = 'failed', updated_at = ?2
                         WHERE intake_id = ?1 AND state = 'starting' AND attempt = ?3
                           AND workflow_id IS NULL",
                            params![row.intake_id, now, row.attempt],
                        )?;
                        Ok(())
                    })?;
                    let reason = tamma_core::redact::sanitize(&e.message, 300);
                    self.intake_say(
                        &project_id,
                        &format!("Tamma could not start work on {key}: {reason}"),
                    )?;
                    let row = self.read(|c| require_intake(c, &project_id, &key))?;
                    self.intake_event("ORC.INTAKE.UPDATED", &row, json!({"status": "failed"}))?;
                    Ok(
                        json!({"intake_id": row.intake_id, "state": "failed", "verdict": v.kind, "headline": v.headline}),
                    )
                }
            }
        })();
        if result.is_err() {
            let released = self.tx(|tx| {
                tx.execute(
                    "UPDATE intakes SET state = 'failed', updated_at = ?4
                     WHERE intake_id = ?1 AND state = 'starting' AND attempt = ?2
                       AND claimed_at_ms IS ?3 AND workflow_id IS NULL",
                    params![row.intake_id, row.attempt, token.get(), self.now()],
                )?;
                Ok(())
            });
            if let Err(e) = released {
                tracing::warn!(error = %e, "could not release an issue's start");
            }
        }
        result
    }

    /// What a start that lost its claim to another one returns: the current state, as if
    /// asked while that other start runs.
    fn intake_superseded(&self, project_id: &str, key: &str) -> Result<Value> {
        let current = self.read(|c| require_intake(c, project_id, key))?;
        Ok(json!({
            "intake_id": current.intake_id, "state": current.state,
            "workflow_id": current.workflow_id,
            "message": format!("Tamma is already working on {key}."),
        }))
    }

    /// Step 5, progress: posts a short update when an intake's run waits for the person,
    /// finishes or stops (once per change of status), and settles closes a restart cut off.
    /// Called by the host's ticker.
    pub fn intake_tick(&self) -> Result<Value> {
        // Posting progress, closing issues and starting queued work wait for the automation
        // tutorial; the changes are still there to report once it is finished.
        if !self.unprompted_work_allowed()? {
            return Ok(json!({
                "updated": [], "checked": [], "settled": 0, "recovered": 0, "started": [],
                "held": "tutorial",
            }));
        }
        // Verdicts first: a run whose check is already recorded (say the engine was cut off
        // right after committing it) goes straight to its result, with no "finished" note.
        let checked = self.intake_apply_completion_checks()?;
        let rows: Vec<IntakeRow> = self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT i.intake_id, i.project_id, i.issue, i.attempt, i.state, i.workflow_id,
                        w.status, i.claimed_at_ms, i.tracker
                 FROM intakes i JOIN workflows w ON w.workflow_id = i.workflow_id
                 WHERE i.state = 'running' AND w.status != COALESCE(i.last_status, '')",
            )?;
            // `last_status` carries the run's current status (compared and stored below).
            let rows = stmt
                .query_map([], intake_row)?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })?;
        let mut updated = Vec::new();
        for row in rows {
            let status = row.last_status.clone().unwrap_or_default();
            let (state, say) = match status.as_str() {
                "waiting" | "escalated" => (
                    "running",
                    Some(format!("Work on {} is waiting for your decision in Tamma.", row.issue)),
                ),
                "completed" => (
                    "awaiting_check",
                    Some(format!(
                        "The work on {} is finished. Tamma will close the issue once the completion check confirms it is done.",
                        row.issue
                    )),
                ),
                "failed" | "rejected" => (
                    "stopped",
                    Some(format!("Work on {} stopped before it finished.", row.issue)),
                ),
                "cancelled" => (
                    "stopped",
                    Some(format!("Work on {} was cancelled.", row.issue)),
                ),
                _ => ("running", None),
            };
            let now = self.now();
            // Each update has its own number, so a second pause is posted, not replayed.
            let seq: i64 = self.tx(|tx| {
                tx.execute(
                    "UPDATE intakes SET state = ?2, last_status = ?3, progress_seq = progress_seq + 1,
                        updated_at = ?4 WHERE intake_id = ?1",
                    params![row.intake_id, state, status, now],
                )?;
                Ok(tx.query_row(
                    "SELECT progress_seq FROM intakes WHERE intake_id = ?1",
                    [&row.intake_id],
                    |r| r.get(0),
                )?)
            })?;
            let mut current = row.clone();
            current.state = state.to_owned();
            self.intake_event("ORC.INTAKE.UPDATED", &current, json!({"status": status}))?;
            if let Some(text) = say {
                let caller = self.tamma_caller(&row.project_id)?;
                let comment = self.intake_comment(
                    &caller,
                    &row.issue_arg(),
                    &text,
                    &format!("{}-{}-{status}-{seq}", row.intake_id, row.attempt),
                    false,
                );
                let note = post_note(&comment, false);
                self.intake_say(&row.project_id, &format!("{text}{note}"))?;
            }
            updated.push(json!({"intake_id": row.intake_id, "status": status, "state": state}));
        }
        let settled = self.intake_settle_stale_closes()?;
        let recovered = self.intake_recover_stale_starts()?;
        let started = self.intake_start_queued()?;
        Ok(json!({
            "updated": updated, "checked": checked, "settled": settled,
            "recovered": recovered, "started": started,
        }))
    }

    /// Completed runs whose completion check is recorded: apply each verdict once. A run that
    /// was "not finished" and goes on again is followed again.
    fn intake_apply_completion_checks(&self) -> Result<Vec<Value>> {
        let (ready, resumed): (Vec<String>, Vec<(String, String)>) = self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT i.workflow_id FROM intakes i JOIN workflows w ON w.workflow_id = i.workflow_id
                 WHERE i.state IN ('running', 'awaiting_check') AND (w.status = 'completed' OR (w.status = 'escalated' AND json_extract(w.escalation, '$.code') = 'not_done'))
                   AND json_extract(w.outputs, '$.completion_check.verdict') IS NOT NULL",
            )?;
            let ready = stmt
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            // Normally `follow_resumed_run` moves these with the resume itself.
            let mut stmt = c.prepare(
                "SELECT i.intake_id, w.status FROM intakes i JOIN workflows w ON w.workflow_id = i.workflow_id
                 WHERE i.state IN ('not_done', 'stopped')
                   AND w.status IN ('running', 'waiting', 'escalated')
                   AND COALESCE(json_extract(w.escalation, '$.code'), '') != 'not_done'",
            )?;
            let resumed = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            Ok((ready, resumed))
        })?;
        let now = self.now();
        for (intake_id, status) in resumed {
            self.tx(|tx| {
                tx.execute(
                    "UPDATE intakes SET state = 'running', last_status = ?2, done = 0,
                        progress_seq = progress_seq + 1, updated_at = ?3
                     WHERE intake_id = ?1 AND state IN ('not_done', 'stopped')",
                    params![intake_id, status, now],
                )?;
                Ok(())
            })?;
        }
        let mut checked = Vec::new();
        for workflow_id in ready {
            match self.intake_completion_checked(&workflow_id) {
                Ok(v) => checked.push(v),
                // Another caller applied it first.
                Err(e) if e.code == tamma_core::ErrorCode::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(checked)
    }

    /// A close cut off by a restart: look at the issue. Closed settles it; still open ends
    /// the permit, and the person closes it or asks for the work again.
    fn intake_settle_stale_closes(&self) -> Result<usize> {
        let cutoff = self.now_ms() - STALE_CLAIM_MS;
        let rows: Vec<IntakeRow> = self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {INTAKE_COLUMNS} FROM intakes
                 WHERE state = 'closing' AND COALESCE(claimed_at_ms, 0) < ?1"
            ))?;
            let rows = stmt
                .query_map([cutoff], intake_row)?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })?;
        let mut settled = 0;
        for row in rows {
            let Some(issue) = row.issue_ref() else {
                continue;
            };
            let ctx = crate::issues::IssueContext {
                project_id: row.project_id.clone(),
                repo_path: self.known_project_folder(&row.project_id)?,
                tracked_repos: Vec::new(),
            };
            // A tracker that cannot answer now is asked again on the next tick.
            let Ok(found) = self.issue_sources().read(&ctx, &issue) else {
                continue;
            };
            let closed = found.state == "closed";
            let now = self.now();
            self.tx(|tx| {
                tx.execute(
                    "UPDATE intakes SET state = ?2, done = 0, updated_at = ?3
                     WHERE intake_id = ?1 AND state = 'closing'",
                    params![
                        row.intake_id,
                        if closed {
                            "closed"
                        } else {
                            "close_unconfirmed"
                        },
                        now
                    ],
                )?;
                Ok(())
            })?;
            if !closed {
                self.intake_say(
                    &row.project_id,
                    &format!(
                        "Tamma could not confirm that {} was closed. Close it yourself, or ask Tamma to work on it again.",
                        row.issue
                    ),
                )?;
            }
            settled += 1;
        }
        Ok(settled)
    }

    /// Step 6: applies the run's completion check (`WORKFLOW.COMPLETION.CHECKED`, recorded on
    /// the run when it completed). Only the verdict `all_done` lets Tamma close the issue;
    /// `not_finished` leaves it open with a note. It applies once, to the intake's current run,
    /// and only to a completed run with a recorded verdict: a replay, a stale run or a run
    /// still going is refused. The engine calls it right after committing a completed run;
    /// [`Self::intake_tick`] applies any verdict that call missed.
    pub fn intake_completion_checked(&self, workflow_id: &str) -> Result<Value> {
        let now = self.now();
        let (mut row, done, seq): (IntakeRow, bool, i64) = self.tx(|tx| {
            let found = tx
                .query_row(
                    "SELECT i.intake_id, i.project_id, i.issue, i.attempt, i.state, i.workflow_id,
                            i.last_status, i.claimed_at_ms, i.tracker,
                            json_extract(w.outputs, '$.completion_check.verdict')
                     FROM intakes i JOIN workflows w ON w.workflow_id = i.workflow_id
                     WHERE i.workflow_id = ?1 AND i.state IN ('running', 'awaiting_check')
                       AND (w.status = 'completed' OR (w.status = 'escalated' AND json_extract(w.escalation, '$.code') = 'not_done'))",
                    [workflow_id],
                    |r| Ok((intake_row(r)?, r.get::<_, Option<String>>(9)?)),
                )
                .optional()?;
            let Some((row, Some(verdict))) = found else {
                return Err(WorkflowError::not_found(
                    "no finished issue run is waiting for its completion check",
                ));
            };
            let done = crate::completion::is_completed_verdict(Some(verdict.as_str()));
            let state = if done { "done" } else { "not_done" };
            tx.execute(
                "UPDATE intakes SET state = ?3, done = ?4, progress_seq = progress_seq + 1,
                    updated_at = ?5
                 WHERE intake_id = ?1 AND workflow_id = ?2",
                params![row.intake_id, workflow_id, state, i64::from(done), now],
            )?;
            // A resumed run gets a later check: each one posts under its own number.
            let seq: i64 = tx.query_row(
                "SELECT progress_seq FROM intakes WHERE intake_id = ?1",
                [&row.intake_id],
                |r| r.get(0),
            )?;
            Ok((row, done, seq))
        })?;
        row.state = if done { "done" } else { "not_done" }.to_owned();
        self.intake_event("ORC.INTAKE.UPDATED", &row, json!({"done": done}))?;
        let caller = self.tamma_caller(&row.project_id)?;
        let (text, close) = if done {
            (
                format!(
                    "The completion check confirmed the work on {} is done. Closing the issue.",
                    row.issue
                ),
                true,
            )
        } else {
            (
                format!(
                    "The completion check found work still to do on {}, so the issue stays open.",
                    row.issue
                ),
                false,
            )
        };
        let comment = self.intake_comment(
            &caller,
            &row.issue_arg(),
            &text,
            &format!("{}-{}-check-{seq}", row.intake_id, row.attempt),
            close,
        );
        let note = post_note(&comment, close);
        self.intake_say(&row.project_id, &format!("{text}{note}"))?;
        // Closed only when the tracker really closed it (the close permit settled `closed`).
        let closed = close
            && self
                .read(|c| load_intake(c, &row.project_id, &row.issue))?
                .is_some_and(|r| r.state == "closed");
        if closed {
            row.state = "closed".to_owned();
            self.intake_event("ORC.INTAKE.UPDATED", &row, json!({"closed": true}))?;
        }
        Ok(json!({"intake_id": row.intake_id, "state": row.state, "closed": closed}))
    }

    /// A start-work trigger fired. Its issues were queued with the trigger itself
    /// ([`enqueue_in`]); this starts what the queue has room for. Exactly once per trigger
    /// message; whatever it cannot start now, the tick starts later.
    pub(crate) fn intake_trigger(&self, project_id: &str, message_id: &str) -> Result<Value> {
        let claimed = self.tx(|tx| {
            Ok(tx.execute(
                "UPDATE orc_messages SET state = 'waking'
                 WHERE message_id = ?1 AND project_id = ?2 AND channel = 'trigger'
                   AND state = 'recorded'",
                params![message_id, project_id],
            )? == 1)
        })?;
        if !claimed {
            return Ok(json!({"state": "already_handled"}));
        }
        let started = self.intake_start_queued()?;
        self.tx(|tx| {
            tx.execute(
                "UPDATE orc_messages SET state = 'handled' WHERE message_id = ?1",
                [message_id],
            )?;
            Ok(())
        })?;
        Ok(json!({"state": "handled", "started": started}))
    }

    /// Takes on one claimed queued issue through the governed `issue.work`.
    fn intake_take_on(&self, row: &IntakeRow) -> Result<String> {
        let caller = self.tamma_caller(&row.project_id)?;
        let issue = &row.issue;
        Ok(
            match self.builtin_tool_call_claimed(
                &caller,
                "issue.work",
                json!({"issue": row.issue_arg()}),
                Some(&row.intake_id),
            ) {
                Ok(v) if v["status"] == "completed" => {
                    v["result"]["state"].as_str().unwrap_or("done").to_owned()
                }
                Ok(v) if v["status"] == "needs_you" => {
                    self.intake_say_or_log(
                        &row.project_id,
                        &format!(
                            "A watcher found {issue}. Starting work on it needs your OK at the current automation level. Say \"work on issue {issue}\" to start."
                        ),
                    );
                    "needs_you".to_owned()
                }
                Ok(v) => v["status"].as_str().unwrap_or("denied").to_owned(),
                Err(e) => {
                    self.intake_say_or_log(
                        &row.project_id,
                        &format!(
                            "Tamma could not take on {issue}: {}",
                            tamma_core::redact::sanitize(&e.message, 300)
                        ),
                    );
                    "failed".to_owned()
                }
            },
        )
    }

    /// Claims the next queued issue there is room to start, in one transaction with the count
    /// it checks, so concurrent drains never overshoot. Fair across projects: the project with
    /// the fewest runs goes first (ties: whose oldest queued issue is older), and within a
    /// project the oldest queued issue goes first.
    fn intake_claim_queued(&self) -> Result<Option<IntakeRow>> {
        let driving: std::collections::HashSet<String> = crate::service::lock(&self.driving)
            .keys()
            .cloned()
            .collect();
        let (now, now_ms) = (self.now(), self.now_ms());
        let fresh_ms = now_ms - STALE_CLAIM_MS;
        let fresh = crate::service::rfc3339_ms(fresh_ms);
        self.tx(|tx| {
            let mut active: std::collections::HashMap<String, usize> =
                std::collections::HashMap::new();
            let mut stmt = tx.prepare(
                "SELECT workflow_id, project_id, updated_at FROM workflows WHERE status = 'running'",
            )?;
            let running = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for (workflow_id, project_id, updated_at) in running {
                if driving.contains(&workflow_id) || updated_at >= fresh {
                    *active.entry(project_id).or_default() += 1;
                }
            }
            let mut stmt = tx.prepare(
                "SELECT project_id FROM intakes
                 WHERE state = 'starting' AND workflow_id IS NULL AND COALESCE(claimed_at_ms, 0) >= ?1",
            )?;
            let starting = stmt
                .query_map([fresh_ms], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for project_id in starting {
                *active.entry(project_id).or_default() += 1;
            }
            if active.values().sum::<usize>() >= MAX_RUNS_TOTAL {
                return Ok(None);
            }
            let mut stmt = tx.prepare(&format!(
                "SELECT {INTAKE_COLUMNS}, COALESCE(queue_seq, 0) FROM intakes WHERE state = 'queued'
                 ORDER BY COALESCE(queue_seq, 0), created_at, intake_id"
            ))?;
            let queued = stmt
                .query_map([], |r| Ok((intake_row(r)?, r.get::<_, i64>(9)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            // The head of each project's queue, then the fairest project with room.
            let mut heads: Vec<(usize, i64, IntakeRow)> = Vec::new();
            for (row, seq) in queued {
                if heads.iter().any(|(_, _, h)| h.project_id == row.project_id) {
                    continue;
                }
                let running = active.get(&row.project_id).copied().unwrap_or(0);
                if running < MAX_RUNS_PER_PROJECT {
                    heads.push((running, seq, row));
                }
            }
            heads.sort_by_key(|h| (h.0, h.1));
            let Some((_, _, mut row)) = heads.into_iter().next() else {
                return Ok(None);
            };
            let moved = tx.execute(
                "UPDATE intakes SET state = 'starting', claimed_at_ms = ?2, updated_at = ?3
                 WHERE intake_id = ?1 AND state = 'queued'",
                params![row.intake_id, now_ms, now],
            )?;
            if moved != 1 {
                return Ok(None);
            }
            row.state = "starting".to_owned();
            row.claimed_at_ms = Some(now_ms);
            Ok(Some(row))
        })
    }

    /// Starts queued issues while there is room (see [`Self::intake_claim_queued`]), then
    /// tells the person once about each issue still waiting.
    fn intake_start_queued(&self) -> Result<Vec<Value>> {
        let mut started = Vec::new();
        // Bounded: each pass claims one issue, and each issue leaves the queue.
        for _ in 0..256 {
            let Some(row) = self.intake_claim_queued()? else {
                break;
            };
            let outcome = self.intake_take_on(&row).unwrap_or_else(|e| {
                tracing::warn!(error = %e, "a queued issue could not be taken on");
                "failed".to_owned()
            });
            // A start held for the person, refused or failed before intake claimed the issue
            // releases the queue's claim: the issue waits for the person to ask, like any
            // other. (Once intake has claimed it, intake itself releases it on an error.)
            let now = self.now();
            self.tx(|tx| {
                tx.execute(
                    "UPDATE intakes SET state = ?3, updated_at = ?4
                     WHERE intake_id = ?1 AND state = 'starting' AND claimed_at_ms = ?2
                       AND workflow_id IS NULL",
                    params![
                        row.intake_id,
                        row.claimed_at_ms,
                        if outcome == "needs_you" {
                            "needs_you"
                        } else {
                            "failed"
                        },
                        now
                    ],
                )?;
                Ok(())
            })?;
            started.push(json!({"issue": row.issue, "outcome": outcome}));
        }
        let waiting: Vec<IntakeRow> = self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {INTAKE_COLUMNS} FROM intakes WHERE state = 'queued' AND queue_noted = 0
                 ORDER BY COALESCE(queue_seq, 0), intake_id"
            ))?;
            let rows = stmt
                .query_map([], intake_row)?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })?;
        for row in waiting {
            let first = self.tx(|tx| {
                Ok(tx.execute(
                    "UPDATE intakes SET queue_noted = 1 WHERE intake_id = ?1 AND queue_noted = 0",
                    [&row.intake_id],
                )? == 1)
            })?;
            if first {
                self.intake_say_or_log(
                    &row.project_id,
                    &format!(
                        "A watcher found {}. Tamma will start on it when earlier work finishes.",
                        row.issue
                    ),
                );
            }
        }
        Ok(started)
    }

    /// A start cut off by a restart (`starting` past [`STALE_CLAIM_MS`], no run recorded).
    /// If its run was in fact created, the intake follows it. Otherwise an issue a watcher
    /// queued goes back to the queue, and any other start (a person's or Tamma's own request)
    /// ends as failed with a note, so it is never re-run under another caller.
    fn intake_recover_stale_starts(&self) -> Result<usize> {
        let (now, cutoff) = (self.now(), self.now_ms() - STALE_CLAIM_MS);
        // Read and settle in one transaction; each change is guarded by the attempt and the
        // stale claim it saw, so a fresh claim is never undone.
        let settled: Vec<IntakeRow> = self.tx(|tx| {
            let stale: Vec<(IntakeRow, bool)> = {
                let mut stmt = tx.prepare(&format!(
                    "SELECT {INTAKE_COLUMNS},
                            COALESCE(origin = 'tamma' AND queue_seq IS NOT NULL, 0)
                     FROM intakes
                     WHERE state = 'starting' AND workflow_id IS NULL
                       AND COALESCE(claimed_at_ms, 0) < ?1"
                ))?;
                let rows = stmt
                    .query_map([cutoff], |r| Ok((intake_row(r)?, r.get::<_, bool>(9)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                rows
            };
            let mut settled = Vec::new();
            for (mut row, queued) in stale {
                let workflow_id = started_run(tx, &row.intake_id, row.attempt)?;
                let state = match (&workflow_id, queued) {
                    (Some(_), _) => "running",
                    (None, true) => "queued",
                    (None, false) => "failed",
                };
                let moved = tx.execute(
                    "UPDATE intakes SET state = ?2, workflow_id = ?3,
                        last_status = CASE WHEN ?3 IS NULL THEN last_status ELSE 'running' END,
                        claimed_at_ms = CASE WHEN ?2 = 'queued' THEN NULL ELSE claimed_at_ms END,
                        updated_at = ?4
                     WHERE intake_id = ?1 AND state = 'starting' AND workflow_id IS NULL
                       AND attempt = ?5 AND COALESCE(claimed_at_ms, 0) < ?6",
                    params![row.intake_id, state, workflow_id, now, row.attempt, cutoff],
                )?;
                if moved == 1 {
                    row.state = state.to_owned();
                    row.workflow_id = workflow_id;
                    settled.push(row);
                }
            }
            Ok(settled)
        })?;
        for row in &settled {
            if row.state == "failed" {
                self.intake_say_or_log(
                    &row.project_id,
                    &format!(
                        "Starting work on {0} was cut off when Tamma stopped. Say \"work on issue {0}\" to try again.",
                        row.issue
                    ),
                );
            }
            self.intake_event(
                "ORC.INTAKE.UPDATED",
                row,
                json!({"status": row.state, "recovered": true}),
            )?;
        }
        Ok(settled.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::issues::Tracker;

    fn issue(body: &str, labels: &[&str]) -> Issue {
        Issue {
            tracker: Tracker::Github,
            reference: "acme/app#7".into(),
            title: "Login button does nothing".into(),
            body: body.into(),
            state: "open".into(),
            labels: labels.iter().map(|l| (*l).to_owned()).collect(),
            comments: vec![],
            linked_prs: vec![],
            url: String::new(),
            updated_at: String::new(),
            parent: None,
            children: vec![],
            triaging: false,
            blocked: false,
            source_alert: None,
        }
    }

    #[test]
    fn every_name_of_an_issue_has_one_intake_key() {
        for raw in [
            "#7",
            "acme/app#7",
            "ACME/app#7",
            "https://github.com/acme/app/issues/7",
        ] {
            assert_eq!(intake_key(&IssueRef::parse(raw).unwrap()), "#7", "{raw}");
        }
        assert_eq!(intake_key(&IssueRef::parse("eng-12").unwrap()), "ENG-12");
        assert_eq!(intake_key(&IssueRef::parse("ENG-012").unwrap()), "ENG-12");
        // A local issue never shares a key with the GitHub issue of the same number.
        assert_eq!(intake_key(&IssueRef::parse("local#7").unwrap()), "local#7");
    }

    #[test]
    fn work_requests_are_recognised_only_when_they_name_one_issue() {
        assert_eq!(
            parse_work_request("work on issue #123").as_deref(),
            Some("#123")
        );
        assert_eq!(
            parse_work_request("Please work on ENG-12.").as_deref(),
            Some("ENG-12")
        );
        assert_eq!(
            parse_work_request("fix acme/app#7").as_deref(),
            Some("acme/app#7")
        );
        assert_eq!(parse_work_request("work on the login page"), None);
        // Bare numbers and look-alikes are not issues unless the message says so.
        assert_eq!(parse_work_request("fix 404"), None);
        assert_eq!(parse_work_request("fix utf-8"), None);
        assert_eq!(parse_work_request("fix ENG-12"), None);
        assert_eq!(parse_work_request("work on 12"), None);
        assert_eq!(parse_work_request("fix issue 404").as_deref(), Some("404"));
        assert_eq!(parse_work_request("fix #404").as_deref(), Some("#404"));
        assert_eq!(parse_work_request("work on #12 and #13"), None);
        assert_eq!(parse_work_request("what is issue #12 about?"), None);
    }

    #[test]
    fn clarity_needs_a_description_and_an_expected_result() {
        assert!(!clarity_questions(&issue("", &[])).is_empty());
        let vague = issue(
            "Something is off with the login flow on some browsers sometimes.",
            &[],
        );
        assert_eq!(clarity_questions(&vague).len(), 1);
        let clear = issue(
            "Clicking Sign in on Safari does nothing. Expected: the dashboard opens.",
            &[],
        );
        assert!(clarity_questions(&clear).is_empty());
        let parked = issue(
            "Clicking Sign in on Safari does nothing. Expected: the dashboard opens.",
            &["needs-info"],
        );
        assert_eq!(clarity_questions(&parked).len(), 1);
        assert_eq!(
            issue_risk(&issue("", &["Security"])).as_deref(),
            Some("Security")
        );
    }

    #[test]
    fn issue_ids_are_stable_identifiers() {
        let id = stable_issue_id("github", "acme/app#7");
        assert_eq!(id, "github:acme-app-7");
        assert!(crate::documents::schemas::is_stable_id(&id));
        assert!(crate::documents::schemas::is_stable_id(&stable_issue_id(
            "linear", "ENG-12"
        )));
    }
}
