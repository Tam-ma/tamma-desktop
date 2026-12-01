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
//!    role (`Plan (planner)`), never a provider. The run's own gates still apply as it goes:
//!    the verdict is a forecast, not a bypass.
//! 5. **Progress** — [`Workflows::intake_tick`] posts a short update to the chat and the issue
//!    when the run waits for the person, finishes or stops.
//! 6. **Close** only when the completion check says the work is done:
//!    [`Workflows::intake_completion_checked`] is the hook for that check. Until it reports
//!    `done`, neither Tamma nor an agent can close the issue (see `guard_issue_update`).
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
use crate::issues::{Issue, IssueRef};
use crate::orc::{ensure_orc, record_message, OrcMessage};
use crate::service::{new_id, Workflows};
use crate::tools::ToolCaller;

/// The flow intake starts.
pub const INTAKE_DEFINITION: &str = "adl.issue-to-pr";

/// Labels that mean "not ready to work on yet".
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
    for label in &issue.labels {
        let l = label.to_lowercase();
        if NOT_READY_LABELS.contains(&l.as_str()) {
            out.push(format!(
                "The issue is labelled \"{label}\". Is it ready to work on?"
            ));
        }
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
    let rest = if rest.to_lowercase().starts_with("issue ") {
        rest[6..].trim()
    } else {
        rest
    };
    if rest.is_empty() || rest.split_whitespace().count() != 1 {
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
/// are compared without case.
pub fn intake_key(issue: &IssueRef) -> String {
    match (issue.tracker, issue.number, &issue.key) {
        (crate::issues::Tracker::Linear, _, Some(key)) => key.to_ascii_uppercase(),
        (_, Some(n), _) => format!("#{n}"),
        _ => issue.display(),
    }
}

fn tracker_name(issue: &IssueRef) -> &'static str {
    match issue.tracker {
        crate::issues::Tracker::Github => "github",
        crate::issues::Tracker::Linear => "linear",
    }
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
}

fn load_intake(
    conn: &rusqlite::Connection,
    project_id: &str,
    issue: &str,
) -> Result<Option<IntakeRow>> {
    Ok(conn
        .query_row(
            "SELECT intake_id, project_id, issue, attempt, state, workflow_id, last_status
             FROM intakes WHERE project_id = ?1 AND issue = ?2",
            params![project_id, issue],
            |r| {
                Ok(IntakeRow {
                    intake_id: r.get(0)?,
                    project_id: r.get(1)?,
                    issue: r.get(2)?,
                    attempt: r.get(3)?,
                    state: r.get(4)?,
                    workflow_id: r.get(5)?,
                    last_status: r.get(6)?,
                })
            },
        )
        .optional()?)
}

/// Intake states in which the issue is already being worked on (a new request is a no-op).
const ACTIVE: &[&str] = &["running", "awaiting_check"];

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

    /// Comments on the issue through the governed `issue.update` tool. Returns the tool status
    /// (`completed`, `needs_you`, `denied`) or `failed`.
    fn intake_comment(
        &self,
        caller: &ToolCaller,
        issue: &str,
        comment: &str,
        command_id: &str,
        close: bool,
    ) -> String {
        let mut args = json!({"issue": issue, "comment": comment, "command_id": command_id});
        if close {
            args["state"] = json!("closed");
        }
        match self.builtin_tool_call(caller, "issue.update", args) {
            Ok(v) => v["status"].as_str().unwrap_or("failed").to_owned(),
            Err(_) => "failed".to_owned(),
        }
    }

    fn intake_event(&self, ty: &'static str, row: &IntakeRow, extra: Value) -> Result<()> {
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
        let def = definition(INTAKE_DEFINITION)
            .ok_or_else(|| WorkflowError::invalid("the issue flow is unavailable"))?;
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
    /// said the work is done, and the issue has not been closed for it yet. A new intake of
    /// the issue, or the close itself, clears it.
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

    /// The issue was closed (by anyone): its finished intake no longer permits a close.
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
    pub(crate) fn intake_run(&self, caller: &ToolCaller, issue: &IssueRef) -> Result<Value> {
        let project_id = caller.project_id().to_owned();
        let key = intake_key(issue);
        if let Some(row) = self.read(|c| load_intake(c, &project_id, &key))? {
            if ACTIVE.contains(&row.state.as_str()) {
                return Ok(json!({
                    "intake_id": row.intake_id, "state": row.state, "workflow_id": row.workflow_id,
                    "message": format!("Tamma is already working on {key}."),
                }));
            }
        }
        let display = key.clone();

        // 2. Read the issue in full (governed).
        let read = self.builtin_tool_call(caller, "issue.read", json!({"issue": key}))?;
        if read["status"] != "completed" {
            let text = format!(
                "Needs you first: may Tamma read {display}? Reading issues needs your OK at the current automation level."
            );
            self.intake_say(&project_id, &text)?;
            return Ok(
                json!({"state": "needs_you", "verdict": VerdictKind::NeedsYouFirst, "headline": text}),
            );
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
        }))
        .map_err(|_| WorkflowError::invalid("the issue could not be read"))?;

        // 3. Verdict: clarity + risk + rules-only forecast of every planned step, plus the
        // start itself: the same `workflow.control` gate as any other flow start. Tamma or an
        // agent starts only when that is automatic; a person asking at Tamma Desktop is the OK.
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

        let now = self.now();
        let tracker = tracker_name(issue);
        let origin = origin_of(caller);
        let state = if v.kind == VerdictKind::NeedsYouFirst {
            "needs_you"
        } else {
            "starting"
        };
        let row = self.tx(|tx| {
            let prior = load_intake(tx, &project_id, &display)?;
            match prior {
                Some(p) => {
                    tx.execute(
                        "UPDATE intakes SET attempt = attempt + 1, verdict = ?2, state = ?3,
                            workflow_id = NULL, last_status = NULL, done = 0, origin = ?4,
                            updated_at = ?5
                         WHERE intake_id = ?1",
                        params![p.intake_id, v.kind.as_str(), state, origin, now],
                    )?;
                }
                None => {
                    tx.execute(
                        "INSERT INTO intakes (intake_id, project_id, issue, tracker, verdict, state,
                            origin, created_at, updated_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
                        params![
                            format!("intake-{}", new_id()),
                            project_id,
                            display,
                            tracker,
                            v.kind.as_str(),
                            state,
                            origin,
                            now
                        ],
                    )?;
                }
            }
            load_intake(tx, &project_id, &display)?
                .ok_or_else(|| WorkflowError::internal("intake row missing"))
        })?;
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
            VerdictKind::NeedsYouFirst => {
                "Tamma will not start until you answer. Then say \"work on issue ".to_owned()
                    + &display
                    + "\" again."
            }
            _ => "Starting now.".to_owned(),
        };
        let chat_text = format!(
            "{display}: {}\n{}\n{plan_line}\n{next}",
            found.title.trim(),
            v.headline
        );
        let comment_text = format!(
            "Tamma's up-front verdict for this issue: **{}**\n\n{plan_line}\n\n{next}",
            v.headline
        );
        let comment = self.intake_comment(
            caller,
            &display,
            &comment_text,
            &format!("{}-{}-verdict", row.intake_id, row.attempt),
            false,
        );
        let note = match comment.as_str() {
            "completed" => "",
            "needs_you" => {
                "\n(Posting this on the issue needs your OK at the current automation level.)"
            }
            _ => "\n(Tamma could not post this on the issue.)",
        };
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
        let start = if !may_start {
            Err(WorkflowError::invalid("Starting work needs your OK."))
        } else {
            let brief = clip(
                &format!("{}\n\n{}", found.title.trim(), found.body.trim()),
                8000,
            );
            self.workflow_start(
                json!({
                    "definition_id": INTAKE_DEFINITION,
                    "project_id": project_id,
                    "issue_id": stable_issue_id(tracker, &found.reference),
                    "title": clip(found.title.trim(), 200),
                    "brief": brief,
                    "wait": false,
                    "command_id": format!("{}-{}", row.intake_id, row.attempt),
                }),
                &caller.principal(),
            )
        };
        let now = self.now();
        match start {
            Ok(status) => {
                let workflow_id = status["workflow_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                self.tx(|tx| {
                    tx.execute(
                        "UPDATE intakes SET state = 'running', workflow_id = ?2, last_status = 'running',
                            updated_at = ?3 WHERE intake_id = ?1",
                        params![row.intake_id, workflow_id, now],
                    )?;
                    Ok(())
                })?;
                let row = self
                    .read(|c| load_intake(c, &project_id, &display))?
                    .ok_or_else(|| WorkflowError::internal("intake row missing"))?;
                self.intake_event("ORC.INTAKE.UPDATED", &row, json!({"status": "running"}))?;
                Ok(json!({
                    "intake_id": row.intake_id, "state": "running", "verdict": v.kind,
                    "headline": v.headline, "workflow_id": workflow_id, "comment": comment,
                }))
            }
            Err(e) => {
                self.tx(|tx| {
                    tx.execute(
                        "UPDATE intakes SET state = 'failed', updated_at = ?2 WHERE intake_id = ?1",
                        params![row.intake_id, now],
                    )?;
                    Ok(())
                })?;
                let reason = tamma_core::redact::sanitize(&e.message, 300);
                self.intake_say(
                    &project_id,
                    &format!("Tamma could not start work on {display}: {reason}"),
                )?;
                let row = self
                    .read(|c| load_intake(c, &project_id, &display))?
                    .ok_or_else(|| WorkflowError::internal("intake row missing"))?;
                self.intake_event("ORC.INTAKE.UPDATED", &row, json!({"status": "failed"}))?;
                Ok(
                    json!({"intake_id": row.intake_id, "state": "failed", "verdict": v.kind, "headline": v.headline}),
                )
            }
        }
    }

    /// Step 5, progress: posts a short update when an intake's run waits for the person,
    /// finishes or stops (at most once per status). Called by the host's ticker.
    pub fn intake_tick(&self) -> Result<Value> {
        let rows: Vec<IntakeRow> = self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT i.intake_id, i.project_id, i.issue, i.attempt, i.state, i.workflow_id,
                        i.last_status, w.status
                 FROM intakes i JOIN workflows w ON w.workflow_id = i.workflow_id
                 WHERE i.state = 'running' AND w.status != COALESCE(i.last_status, '')",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(IntakeRow {
                        intake_id: r.get(0)?,
                        project_id: r.get(1)?,
                        issue: r.get(2)?,
                        attempt: r.get(3)?,
                        state: r.get(4)?,
                        workflow_id: r.get(5)?,
                        // The run's current status (compared and stored below).
                        last_status: r.get(7)?,
                    })
                })?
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
            self.tx(|tx| {
                tx.execute(
                    "UPDATE intakes SET state = ?2, last_status = ?3, updated_at = ?4 WHERE intake_id = ?1",
                    params![row.intake_id, state, status, now],
                )?;
                Ok(())
            })?;
            let mut current = row.clone();
            current.state = state.to_owned();
            self.intake_event("ORC.INTAKE.UPDATED", &current, json!({"status": status}))?;
            if let Some(text) = say {
                let caller = self.tamma_caller(&row.project_id)?;
                let comment = self.intake_comment(
                    &caller,
                    &row.issue,
                    &text,
                    &format!("{}-{}-{status}", row.intake_id, row.attempt),
                    false,
                );
                let note = if comment == "completed" {
                    ""
                } else {
                    " (Not posted on the issue: updating it needs your OK.)"
                };
                self.intake_say(&row.project_id, &format!("{text}{note}"))?;
            }
            updated.push(json!({"intake_id": row.intake_id, "status": status, "state": state}));
        }
        Ok(json!({"updated": updated}))
    }

    /// Step 6, the **completion-check hook**: the completion check (its
    /// `WORKFLOW.COMPLETION.CHECKED` result, when it lands) calls this for a finished run.
    /// Only `done == true` lets Tamma close the issue; anything else leaves it open with a note.
    pub fn intake_completion_checked(&self, workflow_id: &str, done: bool) -> Result<Value> {
        let row: Option<IntakeRow> = self.read(|c| {
            Ok(c.query_row(
                "SELECT intake_id, project_id, issue, attempt, state, workflow_id, last_status
                 FROM intakes WHERE workflow_id = ?1",
                [workflow_id],
                |r| {
                    Ok(IntakeRow {
                        intake_id: r.get(0)?,
                        project_id: r.get(1)?,
                        issue: r.get(2)?,
                        attempt: r.get(3)?,
                        state: r.get(4)?,
                        workflow_id: r.get(5)?,
                        last_status: r.get(6)?,
                    })
                },
            )
            .optional()?)
        })?;
        let Some(mut row) = row else {
            return Err(WorkflowError::not_found("no issue intake for this run"));
        };
        let now = self.now();
        let state = if done { "done" } else { "not_done" };
        self.tx(|tx| {
            tx.execute(
                "UPDATE intakes SET state = ?2, done = ?3, updated_at = ?4 WHERE intake_id = ?1",
                params![row.intake_id, state, i64::from(done), now],
            )?;
            Ok(())
        })?;
        row.state = state.to_owned();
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
            &row.issue,
            &text,
            &format!("{}-{}-check", row.intake_id, row.attempt),
            close,
        );
        let note = match (comment.as_str(), close) {
            ("completed", _) => "",
            (_, true) => " (Closing the issue needs your OK at the current automation level.)",
            _ => " (Not posted on the issue: updating it needs your OK.)",
        };
        self.intake_say(&row.project_id, &format!("{text}{note}"))?;
        let closed = close && comment == "completed";
        if closed {
            // The close used up this attempt's permission to close (see `intake_mark_closed`).
            row.state = "closed".to_owned();
            self.intake_event("ORC.INTAKE.UPDATED", &row, json!({"closed": true}))?;
        }
        Ok(json!({"intake_id": row.intake_id, "state": row.state, "closed": closed}))
    }

    /// A start-work trigger fired: take on each matched issue through the same `issue.work`
    /// gate and verdict as a request typed in chat. Exactly once per trigger message.
    pub(crate) fn intake_trigger(&self, project_id: &str, message_id: &str) -> Result<Value> {
        let body: Option<Value> = self.tx(|tx| {
            let row: Option<(String, String)> = tx
                .query_row(
                    "SELECT body, state FROM orc_messages
                     WHERE message_id = ?1 AND project_id = ?2 AND channel = 'trigger'",
                    params![message_id, project_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            match row {
                Some((body, state)) if state == "recorded" => {
                    tx.execute(
                        "UPDATE orc_messages SET state = 'waking' WHERE message_id = ?1",
                        [message_id],
                    )?;
                    Ok(Some(serde_json::from_str(&body)?))
                }
                _ => Ok(None),
            }
        })?;
        let Some(body) = body else {
            return Ok(json!({"state": "already_handled"}));
        };
        let caller = self.tamma_caller(project_id)?;
        let repo = body["repo"].as_str().unwrap_or_default().to_owned();
        let mut results = Vec::new();
        for key in body["keys"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let issue = if key.starts_with('#') && !repo.is_empty() {
                format!("{repo}{key}")
            } else {
                key.to_owned()
            };
            let outcome = match self.builtin_tool_call(
                &caller,
                "issue.work",
                json!({"issue": issue}),
            ) {
                Ok(v) if v["status"] == "completed" => {
                    v["result"]["state"].as_str().unwrap_or("done").to_owned()
                }
                Ok(v) if v["status"] == "needs_you" => {
                    self.intake_say(
                        project_id,
                        &format!(
                            "\"{}\" found {issue}. Starting work on it needs your OK at the current automation level. Say \"work on issue {issue}\" to start.",
                            body["label"].as_str().unwrap_or("A watcher")
                        ),
                    )?;
                    "needs_you".to_owned()
                }
                Ok(v) => v["status"].as_str().unwrap_or("denied").to_owned(),
                Err(e) => {
                    self.intake_say(
                        project_id,
                        &format!(
                            "Tamma could not take on {issue}: {}",
                            tamma_core::redact::sanitize(&e.message, 300)
                        ),
                    )?;
                    "failed".to_owned()
                }
            };
            results.push(json!({"issue": issue, "outcome": outcome}));
        }
        self.tx(|tx| {
            tx.execute(
                "UPDATE orc_messages SET state = 'handled' WHERE message_id = ?1",
                [message_id],
            )?;
            Ok(())
        })?;
        Ok(json!({"state": "handled", "results": results}))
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
