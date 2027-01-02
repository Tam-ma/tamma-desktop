//! D4-2 durable bookmarks and the D4-5 Task View inbox.
//!
//! A bookmark is one suspended gate. Its identity is derived from
//! `(workflow, generation, gate, subject, subject revision, attempt)` with an unambiguous
//! encoding, so re-opening the same gate after a restart finds the same row. Consumption is a
//! conditional update (`closed_at IS NULL`) inside the writer transaction: exactly one response
//! wins. Task items are the human-facing projection of open bookmarks; each carries a
//! revision, and a response must name the revision it saw (first completion wins, stale or
//! competing responses get `Conflict`, an identical retry replays its receipt).

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::canonical::canonical_json;
use crate::docs::parse;
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::service::{receipt_lookup, receipt_store, Workflows};

/// One durable gate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Bookmark {
    pub bookmark_id: String,
    pub workflow_id: String,
    pub generation: i64,
    pub gate: String,
    pub subject_id: String,
    pub subject_revision: String,
    pub attempt: i64,
    pub request: Value,
    pub response_schema: String,
    pub opened_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consumed_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<Value>,
}

impl Bookmark {
    pub fn is_open(&self) -> bool {
        self.closed_at.is_none()
    }
}

/// Deterministic bookmark identity.
pub fn bookmark_id(
    workflow_id: &str,
    generation: i64,
    gate: &str,
    subject_id: &str,
    subject_revision: &str,
    attempt: i64,
) -> String {
    let key = json!([
        workflow_id,
        generation,
        gate,
        subject_id,
        subject_revision,
        attempt
    ]);
    let digest = Sha256::digest(canonical_json(&key).as_bytes());
    format!("bm-{}", &hex::encode(digest)[..32])
}

const SELECT_BOOKMARK: &str = "SELECT bookmark_id, workflow_id, generation, gate, subject_id,
    subject_revision, attempt, request, response_schema, opened_at, closed_at, consumed_by,
    response FROM bookmarks";

fn row_to_bookmark(r: &rusqlite::Row<'_>) -> rusqlite::Result<Bookmark> {
    let request: String = r.get(7)?;
    let response: Option<String> = r.get(12)?;
    Ok(Bookmark {
        bookmark_id: r.get(0)?,
        workflow_id: r.get(1)?,
        generation: r.get(2)?,
        gate: r.get(3)?,
        subject_id: r.get(4)?,
        subject_revision: r.get(5)?,
        attempt: r.get(6)?,
        request: serde_json::from_str(&request).unwrap_or(Value::Null),
        response_schema: r.get(8)?,
        opened_at: r.get(9)?,
        closed_at: r.get(10)?,
        consumed_by: r.get(11)?,
        response: response.and_then(|s| serde_json::from_str(&s).ok()),
    })
}

pub(crate) fn get_bookmark(conn: &Connection, id: &str) -> Result<Option<Bookmark>> {
    Ok(conn
        .query_row(
            &format!("{SELECT_BOOKMARK} WHERE bookmark_id = ?1"),
            [id],
            row_to_bookmark,
        )
        .optional()?)
}

/// All bookmarks for `(workflow_id, generation, gate, subject_id)`, newest attempt first.
pub(crate) fn bookmarks_for_subject(
    conn: &Connection,
    workflow_id: &str,
    generation: i64,
    gate: &str,
    subject_id: &str,
) -> Result<Vec<Bookmark>> {
    let mut stmt = conn.prepare(&format!(
        "{SELECT_BOOKMARK} WHERE workflow_id = ?1 AND generation = ?2 AND gate = ?3 AND subject_id = ?4
         ORDER BY attempt DESC"
    ))?;
    let rows = stmt
        .query_map(
            params![workflow_id, generation, gate, subject_id],
            row_to_bookmark,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// All bookmarks for `(workflow_id, gate, subject_id)` across every generation, newest first.
pub(crate) fn bookmarks_for_subject_all_generations(
    conn: &Connection,
    workflow_id: &str,
    gate: &str,
    subject_id: &str,
) -> Result<Vec<Bookmark>> {
    let mut stmt = conn.prepare(&format!(
        "{SELECT_BOOKMARK} WHERE workflow_id = ?1 AND gate = ?2 AND subject_id = ?3
         ORDER BY generation DESC, attempt DESC"
    ))?;
    let rows = stmt
        .query_map(params![workflow_id, gate, subject_id], row_to_bookmark)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// A bookmark the caller's transaction has just written or found. Bookmarks are never deleted
/// or rekeyed, so a missing row is a database error like any other.
pub(crate) fn require_bookmark(conn: &Connection, id: &str) -> Result<Bookmark> {
    Ok(conn.query_row(
        &format!("{SELECT_BOOKMARK} WHERE bookmark_id = ?1"),
        [id],
        row_to_bookmark,
    )?)
}

/// Gate coordinates.
#[derive(Debug, Clone)]
pub(crate) struct Gate<'a> {
    pub workflow_id: &'a str,
    pub generation: i64,
    pub gate: &'a str,
    pub subject_id: &'a str,
    pub subject_revision: &'a str,
    pub attempt: i64,
}

impl Gate<'_> {
    pub fn id(&self) -> String {
        bookmark_id(
            self.workflow_id,
            self.generation,
            self.gate,
            self.subject_id,
            self.subject_revision,
            self.attempt,
        )
    }
}

/// Opens a gate (idempotent: re-opening returns the existing bookmark). Returns
/// `(bookmark, newly_opened)`.
pub(crate) fn open_bookmark(
    conn: &Connection,
    g: &Gate<'_>,
    request: &Value,
    response_schema: &str,
    now: &str,
) -> Result<(Bookmark, bool)> {
    let id = g.id();
    if let Some(existing) = get_bookmark(conn, &id)? {
        return Ok((existing, false));
    }
    conn.execute(
        "INSERT INTO bookmarks (bookmark_id, workflow_id, generation, gate, subject_id,
            subject_revision, attempt, request, response_schema, opened_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            id,
            g.workflow_id,
            g.generation,
            g.gate,
            g.subject_id,
            g.subject_revision,
            g.attempt,
            serde_json::to_string(request)?,
            response_schema,
            now
        ],
    )?;
    ev(
        "WORKFLOW.BOOKMARK.OPENED",
        json!({
            "workflow_id": g.workflow_id,
            "status": "waiting",
            "bookmark_id": id,
            "gate": g.gate,
            "subject_id": g.subject_id,
            "subject_revision": g.subject_revision,
            "attempt": g.attempt,
            "generation": g.generation,
        }),
    )
    .tag("workflowId", g.workflow_id)
    .emit(conn)?;
    Ok((require_bookmark(conn, &id)?, true))
}

/// Who answered a card, as `WORKFLOW.BOOKMARK.CONSUMED` names it, from a closed set: the
/// decision module that decided for Tamma within the autonomy dial (`rules`, `local_model`,
/// `fast_decisions`, `llm_judged`: the response's `decider`), the `orchestrator`, `tamma` itself (a card
/// superseded by Tamma's own state, or closed by the finished tutorial), or the `person`. Any
/// other principal is a person's, `local` included (the default `by` of a person's answer).
pub(crate) fn answered_by(principal: &str, response: &Value) -> &'static str {
    use tamma_decide::decision::DeciderKind;
    match serde_json::from_value::<DeciderKind>(response["decider"].clone()) {
        Ok(DeciderKind::User) => return "person",
        Ok(DeciderKind::Rules) => return "rules",
        Ok(DeciderKind::LocalModel) => return "local_model",
        Ok(DeciderKind::FastDecisions) => return "fast_decisions",
        Ok(DeciderKind::Orchestrator) => return "orchestrator",
        Ok(DeciderKind::LlmJudged) => return "llm_judged",
        Err(_) => {}
    }
    if response["decision"] == "superseded" || principal == "tutorial" {
        "tamma"
    } else if principal.starts_with("orc:") {
        "orchestrator"
    } else {
        "person"
    }
}

/// Conditional consumption: `true` iff this call won the gate.
pub(crate) fn consume_bookmark(
    conn: &Connection,
    id: &str,
    principal: &str,
    response: &Value,
    now: &str,
) -> Result<bool> {
    let changed = conn.execute(
        "UPDATE bookmarks SET closed_at = ?2, consumed_by = ?3, response = ?4
         WHERE bookmark_id = ?1 AND closed_at IS NULL",
        params![id, now, principal, serde_json::to_string(response)?],
    )?;
    if changed == 1 {
        if let Some(b) = get_bookmark(conn, id)? {
            ev(
                "WORKFLOW.BOOKMARK.CONSUMED",
                json!({
                    "workflow_id": b.workflow_id,
                    "status": "resumed",
                    "bookmark_id": id,
                    "gate": b.gate,
                    "consumed_by": principal,
                    "answered_by": answered_by(principal, response),
                    "decision": response.get("decision").cloned().unwrap_or(Value::Null),
                }),
            )
            .tag("workflowId", &b.workflow_id)
            .emit(conn)?;
        }
    }
    Ok(changed == 1)
}

/// The Task View responses. `Retry` only answers a "no independent reviewer" card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskResponse {
    Accept,
    RequestRevision,
    Reject,
    Escalate,
    Retry,
}

impl TaskResponse {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskResponse::Accept => "accept",
            TaskResponse::RequestRevision => "request_revision",
            TaskResponse::Reject => "reject",
            TaskResponse::Escalate => "escalate",
            TaskResponse::Retry => "retry",
        }
    }
}

/// A Task View inbox item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskItem {
    pub task_id: String,
    pub bookmark_id: String,
    /// `acceptance` | `clarification` | `action` | `escalation` | `reviewer`.
    pub kind: String,
    pub workflow_id: String,
    pub issue_id: String,
    pub project_id: String,
    pub title: String,
    pub summary: String,
    pub subject: Value,
    pub action_key: String,
    pub reason: String,
    /// `normal` | `always_escalate` | `escalated`.
    pub severity: String,
    pub revision: i64,
    /// `pending` | `resolved` | `cancelled`.
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_by: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

const SELECT_TASK: &str = "SELECT task_id, bookmark_id, kind, workflow_id, issue_id, project_id,
    title, summary, subject, action_key, reason, severity, revision, state, response,
    resolved_by, created_at, updated_at FROM tasks";

fn row_to_task(r: &rusqlite::Row<'_>) -> rusqlite::Result<TaskItem> {
    let subject: String = r.get(8)?;
    let response: Option<String> = r.get(14)?;
    Ok(TaskItem {
        task_id: r.get(0)?,
        bookmark_id: r.get(1)?,
        kind: r.get(2)?,
        workflow_id: r.get(3)?,
        issue_id: r.get(4)?,
        project_id: r.get(5)?,
        title: r.get(6)?,
        summary: r.get(7)?,
        subject: serde_json::from_str(&subject).unwrap_or(Value::Null),
        action_key: r.get(9)?,
        reason: r.get(10)?,
        severity: r.get(11)?,
        revision: r.get(12)?,
        state: r.get(13)?,
        response: response.and_then(|s| serde_json::from_str(&s).ok()),
        resolved_by: r.get(15)?,
        created_at: r.get(16)?,
        updated_at: r.get(17)?,
    })
}

pub(crate) fn get_task(conn: &Connection, id: &str) -> Result<Option<TaskItem>> {
    Ok(conn
        .query_row(
            &format!("{SELECT_TASK} WHERE task_id = ?1"),
            [id],
            row_to_task,
        )
        .optional()?)
}

/// A task the caller's transaction has just written: a missing row is a database error.
fn require_task(conn: &Connection, id: &str) -> Result<TaskItem> {
    Ok(conn.query_row(
        &format!("{SELECT_TASK} WHERE task_id = ?1"),
        [id],
        row_to_task,
    )?)
}

pub(crate) fn task_for_bookmark(conn: &Connection, bookmark_id: &str) -> Result<Option<TaskItem>> {
    Ok(conn
        .query_row(
            &format!("{SELECT_TASK} WHERE bookmark_id = ?1"),
            [bookmark_id],
            row_to_task,
        )
        .optional()?)
}

/// Fields of a new inbox item.
#[derive(Debug, Clone)]
pub(crate) struct NewTask {
    pub kind: &'static str,
    pub workflow_id: String,
    pub issue_id: String,
    pub project_id: String,
    pub title: String,
    pub summary: String,
    pub subject: Value,
    pub action_key: String,
    pub reason: String,
    pub always_escalate: bool,
}

/// Task kind of the retired "Who should review this work?" question (see
/// `engine::close_reviewer_question`).
pub const REVIEWER_TASK: &str = "reviewer";

fn options_for(kind: &str, escalated: bool, subject: &Value, summary: &str, reason: &str) -> Value {
    if subject["kind"] == crate::done_gates::NOT_DONE {
        let confirm = subject["needs_confirmation"] == true;
        let confirm_completion = subject["confirm_completion"] == true;
        // Not recommended when checking again cannot pass (the Orchestrator said so, or the
        // same checks already failed again): recommending it would only loop.
        let retry = subject["retry_recommended"] != false;
        let mut options = vec![
            json!({"id": "request_revision", "label": "Check again", "votes": 0, "recommended": !confirm && !confirm_completion && retry}),
            json!({"id": "reject", "label": "Stop run", "votes": 0, "recommended": false}),
        ];
        if confirm_completion {
            options.insert(0, json!({"id": "accept", "label": "Confirm completion", "votes": 0, "recommended": true}));
        } else if confirm {
            options.insert(0, json!({"id": "accept", "label": "Confirm and re-check", "votes": 0, "recommended": true}));
        } else {
            options.insert(
                1,
                json!({"id": "accept", "label": "Accept as is", "votes": 0, "recommended": false}),
            );
        }
        return json!(options);
    }
    if kind == "governance_change" || kind == crate::orc::peer::PEER_GATE {
        return json!([
            {"id": "accept", "label": "Allow", "votes": 0, "recommended": false},
            {"id": "reject", "label": "Deny", "votes": 0, "recommended": false},
        ]);
    }
    if kind == crate::asked::TASK_KIND {
        // Keeping what the person asked is the safe choice; dropping it asks to confirm.
        return json!([
            {"id": "accept", "label": "Keep it", "votes": 0, "recommended": true},
            {"id": "reject", "label": "Drop it", "votes": 0, "recommended": false},
        ]);
    }
    if kind == crate::test_command::KIND {
        return json!([
            {"id": "accept", "label": "Confirm", "votes": 0, "recommended": true},
            {"id": "request_revision", "label": "Edit", "votes": 0, "recommended": false},
            {"id": "reject", "label": "Decline", "votes": 0, "recommended": false},
        ]);
    }
    if kind == REVIEWER_TASK {
        // Only a question left open by an earlier version (reviews no longer ask): the run
        // closes it itself on its next step.
        return json!([
            {"id": "accept", "label": "Review it myself", "votes": 0, "recommended": true},
            {"id": "retry", "label": "Try again", "votes": 0, "recommended": false},
            {"id": "reject", "label": "Cancel", "votes": 0, "recommended": false},
        ]);
    }
    // A Juice design held for the person: Allow runs exactly that design once.
    if kind == "escalation" && subject["evidence"]["designBudget"].is_object() {
        return json!([
            {"id": "accept", "label": "Allow this design", "votes": 0, "recommended": true},
            {"id": "request_revision", "label": "Reply in your own words", "votes": 0, "recommended": false},
            {"id": "reject", "label": "Reject", "votes": 0, "recommended": false},
        ]);
    }
    let accept_label = if kind == "escalation" {
        "Approve and continue"
    } else {
        "Accept"
    };
    // A step that ran out of repairs: only a well-formed draft it kept can be approved as it
    // is. Without one, "Approve and continue" would only run the step again.
    let validation_exhausted = kind == "escalation"
        && (reason == crate::documents::LifecycleOutcome::ValidationExhausted.as_str()
            || subject["evidence"]["can_accept"].is_boolean());
    let can_accept = !validation_exhausted || subject["evidence"]["can_accept"] == true;
    let recommended = if subject["verdict"] == "request_changes"
        || validation_exhausted
        || (kind == "escalation" && summary.contains("Request a revision or reject"))
    {
        "request_revision"
    } else {
        "accept"
    };
    let all = [
        ("accept", accept_label),
        ("request_revision", "Request revision"),
        ("reject", "Reject"),
        ("escalate", "Escalate"),
    ];
    Value::Array(
        all.iter()
            .filter(|(id, _)| {
                !((kind == "escalation" || escalated || subject["computer_only"] == true)
                    && *id == "escalate")
            })
            .filter(|(id, _)| can_accept || *id != "accept")
            .map(|(id, label)| {
                json!({"id": id, "label": label, "votes": 0, "recommended": *id == recommended})
            })
            .collect(),
    )
}

/// An agent's question: its own options, plus replying in your own words or telling it to stop.
fn help_options(subject: &Value) -> Value {
    let mut out: Vec<Value> = subject["options"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|o| json!({"id": o["id"], "label": o["label"], "votes": 0, "recommended": o["recommended"] == true}))
        .collect();
    out.push(json!({"id": "request_revision", "label": "Reply in your own words", "votes": 0, "recommended": false}));
    out.push(json!({"id": "reject", "label": "Tell it to stop", "votes": 0, "recommended": false}));
    Value::Array(out)
}

/// The options a waiting task's card offers, as Desktop shows them: each with its `id`,
/// `label` and whether it is `recommended`.
pub fn offered_options(task: &Value) -> Value {
    let kind = task["kind"].as_str().unwrap_or_default();
    let subject = &task["subject"];
    if kind == crate::orc::agent::HELP_GATE {
        help_options(subject)
    } else {
        let escalated = kind == "escalation" || subject.get("escalated_from").is_some();
        options_for(
            kind,
            escalated,
            subject,
            task["summary"].as_str().unwrap_or_default(),
            task["reason"].as_str().unwrap_or_default(),
        )
    }
}

/// The response ids (`accept`, `request_revision`, `reject`, …) the card for `task` offers, as
/// `task.inbox` lists it: the same options Desktop's card shows, for clients that answer
/// without Desktop (`tamma unattended approvals`).
pub fn offered_responses(task: &Value) -> Vec<String> {
    offered_options(task)
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|o| o["id"].as_str().map(str::to_owned))
        .collect()
}

fn static_task_kind(kind: &str) -> &'static str {
    match kind {
        "acceptance" => "acceptance",
        "help" => "help",
        "clarification" => "clarification",
        "action" => "action",
        "governance_change" => "governance_change",
        crate::orc::peer::PEER_GATE => crate::orc::peer::PEER_GATE,
        REVIEWER_TASK => REVIEWER_TASK,
        crate::test_command::KIND => crate::test_command::KIND,
        _ => "escalation",
    }
}

/// Creates the inbox item for an open bookmark (idempotent per bookmark: redelivery after a
/// restart never duplicates it).
pub(crate) fn create_task(
    conn: &Connection,
    bookmark_id: &str,
    t: &NewTask,
    now: &str,
) -> Result<TaskItem> {
    if let Some(existing) = task_for_bookmark(conn, bookmark_id)? {
        return Ok(existing);
    }
    let task_id = format!("task-{}", &bookmark_id[3..]);
    let severity = if t.always_escalate {
        "always_escalate"
    } else {
        "normal"
    };
    conn.execute(
        "INSERT INTO tasks (task_id, bookmark_id, kind, workflow_id, issue_id, project_id, title,
            summary, subject, action_key, reason, severity, revision, state, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 1, 'pending', ?13, ?13)",
        params![
            task_id,
            bookmark_id,
            t.kind,
            t.workflow_id,
            t.issue_id,
            t.project_id,
            t.title,
            t.summary,
            serde_json::to_string(&t.subject)?,
            t.action_key,
            t.reason,
            severity,
            now
        ],
    )?;
    let mut opened = json!({
        "task_id": task_id,
        "status": "pending",
        "kind": t.kind,
        "workflow_id": t.workflow_id,
        "issue_id": t.issue_id,
        "project_id": t.project_id,
        "bookmark_id": bookmark_id,
        "action_key": t.action_key,
        "severity": severity,
        "revision": 1,
        "title": t.title,
    });
    if let Some(cmd) = t
        .subject
        .get("command")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        opened["command"] = json!(cmd);
    }
    if let Some(n) = t
        .subject
        .get("command_truncated")
        .and_then(Value::as_u64)
        .filter(|&n| n > 0)
    {
        opened["command_truncated"] = json!(n);
    }
    ev("TASK.GATE.OPENED", opened)
        .tag("workflowId", &t.workflow_id)
        .tag("issueId", &t.issue_id)
        .tag("projectId", &t.project_id)
        .emit(conn)?;
    // Desktop decision inbox (`LAWH.DECISION.PUBLISHED` in apps/desktop PROJECTED_TYPES).
    let document = if t.subject.get("kind").and_then(Value::as_str) == Some("document") {
        t.subject
            .get("id")
            .and_then(Value::as_str)
            .and_then(|doc_id| crate::docs::get_document(conn, doc_id).ok().flatten())
            .map(|doc| {
                json!({
                    "id": doc.envelope.document_id,
                    "type": doc.envelope.document_type.wire(),
                    "revision": doc.envelope.revision,
                    "body": doc.envelope.body,
                })
            })
    } else {
        None
    };
    let is_escalated = t.kind == "escalation" || t.subject.get("escalated_from").is_some();
    let mut decision_payload = json!({
        "decisionId": task_id,
        "projectId": t.project_id,
        "title": t.title,
        "summary": if t.subject["kind"] == crate::done_gates::NOT_DONE { &t.title } else { &t.summary },
        "url": "",
        "severity": severity,
        "options": if t.kind == crate::orc::agent::HELP_GATE { help_options(&t.subject) } else { options_for(t.kind, is_escalated, &t.subject, &t.summary, &t.reason) },
        "source": "task",
        "taskKind": t.kind,
        "revision": 1,
        "workflowId": t.workflow_id,
        "subject": event_subject(&t.subject),
    });
    if is_escalated {
        decision_payload["escalated"] = json!(true);
    }
    if let Some(doc) = document {
        decision_payload["document"] = doc;
    }
    if let Ok(step_titles) = crate::review_history::workflow_step_titles(conn, &t.workflow_id) {
        if !step_titles.is_empty() {
            decision_payload["stepTitles"] = json!(step_titles);
        }
    }
    ev("LAWH.DECISION.PUBLISHED", decision_payload)
        .tag("workflowId", &t.workflow_id)
        .tag("projectId", &t.project_id)
        .emit(conn)?;
    require_task(conn, &task_id)
}

/// The subject key holding a card's text for this computer only (a command with its local
/// paths shown). The task's `summary` is the copy that may leave the computer; this one is
/// dropped from every event and from every inbox read except Desktop's local one.
pub const LOCAL_SUMMARY: &str = "local_summary";

/// The subject key holding a command card's command line for this computer only (secrets hidden,
/// local paths shown). Dropped from every event and every non-local inbox read alongside
/// [`LOCAL_SUMMARY`]; events and remote reads carry `subject.command` (fully redacted).
pub const LOCAL_COMMAND: &str = "local_command";

/// How many trailing characters were omitted from [`LOCAL_COMMAND`] (desktop-local only).
pub const LOCAL_COMMAND_TRUNCATED: &str = "local_command_truncated";

/// Blocked hosts for a `deps_install_blocked` card (desktop-local only; never in events or remote reads).
pub const LOCAL_BLOCKED_HOSTS: &str = "local_blocked_hosts";

/// Default install host scope (`"project"` | `"computer"`) for a `deps_install_blocked` card (desktop-local only).
pub const LOCAL_DEFAULT_HOST_SCOPE: &str = "local_default_host_scope";

/// Whether a corporate outbound proxy was detected on this computer during the failed install (desktop-local only).
pub const LOCAL_UPSTREAM_PROXY_DETECTED: &str = "local_upstream_proxy_detected";

/// A task's subject without its local-only fields ([`LOCAL_SUMMARY`], [`LOCAL_COMMAND`],
/// [`LOCAL_COMMAND_TRUNCATED`], [`LOCAL_BLOCKED_HOSTS`], [`LOCAL_DEFAULT_HOST_SCOPE`],
/// [`LOCAL_UPSTREAM_PROXY_DETECTED`]).
fn without_local_summary(subject: &Value) -> Value {
    let mut out = subject.clone();
    if let Some(o) = out.as_object_mut() {
        o.remove(LOCAL_SUMMARY);
        o.remove(LOCAL_COMMAND);
        o.remove(LOCAL_COMMAND_TRUNCATED);
        o.remove(LOCAL_BLOCKED_HOSTS);
        o.remove(LOCAL_DEFAULT_HOST_SCOPE);
        o.remove(LOCAL_UPSTREAM_PROXY_DETECTED);
    }
    out
}

/// A task's subject as an event carries it. Requirements content, diff-settle free text
/// (raw reviewer issues and model reasons) and a not-done run's open work stay on this computer: the card reads them from the
/// local task inbox, while `LAWH.DECISION.PUBLISHED` carries closed-code metadata only.
fn event_subject(subject: &Value) -> Value {
    let subject = &without_local_summary(subject);
    if subject["kind"] == crate::git_commit_push::DEFINITION_ID {
        // The names of changed hook files, hook commands, and local checkout/branch targets
        // stay on this computer only.
        let mut out = subject.clone();
        if let Some(o) = out.as_object_mut() {
            o.remove("hook_files");
            o.remove("hook_commands");
            o.remove("checkout_key");
            o.remove("target");
            o.remove("content_hash");
        }
        return out;
    }
    if subject["kind"] == crate::done_gates::NOT_DONE {
        // The open tasks, requests and criteria stay on the card; this copy leaves them out.
        let mut out = subject.clone();
        if let Some(o) = out.as_object_mut() {
            o.remove("open");
        }
        return out;
    }
    if subject["kind"] == "requirements" {
        let mut out = subject.clone();
        if let Some(questions) = out["questions"].as_array_mut() {
            for q in questions {
                if let Some(o) = q.as_object_mut() {
                    o.remove("question");
                }
            }
        }
        return out;
    }
    if subject["kind"] == "stage" && subject.get("settle").is_some() {
        let mut out = subject.clone();
        if let Some(obj) = out.as_object_mut() {
            let count = obj
                .remove("issues")
                .and_then(|v| v.as_array().map(Vec::len))
                .unwrap_or(0);
            obj.insert("issue_count".into(), json!(count));
            if let Some(settle) = obj.get_mut("settle").and_then(Value::as_object_mut) {
                settle.remove("reason");
            }
        }
        return out;
    }
    subject.clone()
}

/// Cancels the pending task of one bookmark, if any (its question no longer needs an answer).
pub(crate) fn cancel_task_for_bookmark(
    conn: &Connection,
    bookmark_id: &str,
    now: &str,
) -> Result<()> {
    let Some((task_id, workflow_id)) = conn
        .query_row(
            "SELECT task_id, workflow_id FROM tasks WHERE bookmark_id = ?1 AND state = 'pending'",
            [bookmark_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
    else {
        return Ok(());
    };
    conn.execute(
        "UPDATE tasks SET state = 'cancelled', revision = revision + 1, updated_at = ?2 WHERE task_id = ?1",
        params![task_id, now],
    )?;
    ev(
        "TASK.GATE.CANCELLED",
        json!({"task_id": task_id, "status": "cancelled", "workflow_id": workflow_id}),
    )
    .tag("workflowId", &workflow_id)
    .emit(conn)?;
    Ok(())
}

/// Cancels every pending task of a workflow (cancel / generation bump).
pub(crate) fn cancel_tasks(conn: &Connection, workflow_id: &str, now: &str) -> Result<usize> {
    let ids: Vec<String> = {
        let mut stmt =
            conn.prepare("SELECT task_id FROM tasks WHERE workflow_id = ?1 AND state = 'pending'")?;
        let rows = stmt.query_map([workflow_id], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for id in &ids {
        conn.execute(
            "UPDATE tasks SET state = 'cancelled', revision = revision + 1, updated_at = ?2 WHERE task_id = ?1",
            params![id, now],
        )?;
        ev(
            "TASK.GATE.CANCELLED",
            json!({"task_id": id, "status": "cancelled", "workflow_id": workflow_id}),
        )
        .tag("workflowId", workflow_id)
        .emit(conn)?;
    }
    Ok(ids.len())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct InboxParams {
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    workflow_id: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

/// One blocked host the person chose to allow on a `deps_install_blocked` card.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AllowInstallHostChoice {
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RespondParams {
    pub task_id: String,
    pub expected_revision: i64,
    pub command_id: String,
    pub response: TaskResponse,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedback: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Clarification answers: `[{questionId, answer}]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answers: Option<Value>,
    /// Clarified requirement text accompanying clarification answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clarified_requirement: Option<String>,
    /// Drive the resumed workflow before replying (default `true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<bool>,
    /// A help request's chosen option (`option_{n}`), with `response: accept`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<String>,
    /// The test command card: the lint command the person confirms with the test command
    /// (as typed; empty confirms none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lint_command: Option<String>,
    /// The pre-start repository confirmation card: `confirm`, `other`, or `local_only`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_choice: Option<String>,
    /// The chosen `owner/repo` when `repo_choice == "other"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// Whether "Work only on this computer" should be remembered for this project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remember_local_only: Option<bool>,
    /// Explicit person opt-in ("decide this by my settings again") to lift a run-scoped
    /// action-kind refusal lock for this task's action key. A plain `accept` without this
    /// tick clears only the exact item on this card, never the run-scoped action-kind lock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decide_by_settings_again: Option<bool>,
    /// Blocked-host card (`deps_install_blocked`): the blocked host(s) the person chose to
    /// allow before retrying the sandboxed install.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_install_hosts: Option<Vec<AllowInstallHostChoice>>,
    /// Blocked-host card (`deps_install_blocked`): explicit less-prominent choice to run this
    /// one install without sandbox protection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_unconfined: Option<bool>,
}

/// The principal Lawh answers gates as (`tammad`'s own Lawh bridge). Transport-derived
/// principals are `local-uid:*` or a remote device's, so no IPC caller can claim it.
pub const LAWH_PRINCIPAL: &str = "tammad.lawh";

/// The task kinds a caller without Tamma Desktop's session (the benchmark kit's `tamma
/// unattended approvals`) may answer: workflow gates (push, pull request, merge and other
/// actions), acceptance, questions, escalations and "Drop part of your request?" (the kit's
/// person is the one who asked; an agent still cannot answer it, see `asked::check_answer`).
/// Anything else, including an automation level request (`governance_change`), a peer
/// message (`peer_message`) and any kind added later, stays Desktop's. The kit lists only
/// these, so what it shows and what it may answer cannot drift apart.
pub const ANSWERABLE_WITHOUT_DESKTOP: &[&str] = &[
    "action",
    "acceptance",
    "clarification",
    "escalation",
    crate::orc::agent::HELP_GATE,
    REVIEWER_TASK,
    crate::test_command::KIND,
    crate::asked::TASK_KIND,
];

impl Workflows {
    /// `task.inbox`: the same projection backs listing, counts and badges.
    pub fn task_inbox(&self, raw: Value) -> Result<Value> {
        self.task_inbox_with_local_hook_details(raw, false)
    }

    pub(crate) fn task_inbox_with_local_hook_details(
        &self,
        raw: Value,
        local: bool,
    ) -> Result<Value> {
        let p: InboxParams = parse(raw)?;
        let limit = i64::try_from(p.limit.unwrap_or(50).clamp(1, 200)).unwrap_or(50);
        let state = p.state.unwrap_or_else(|| "pending".into());
        if !["pending", "resolved", "cancelled", "all"].contains(&state.as_str()) {
            return Err(WorkflowError::invalid(
                "state must be pending | resolved | cancelled | all",
            ));
        }
        let now_ms = self.now_ms();
        self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "{SELECT_TASK} WHERE (?1 = 'all' OR state = ?1) AND (?2 IS NULL OR workflow_id = ?2)
                 ORDER BY created_at, task_id LIMIT ?3"
            ))?;
            let rows = stmt.query_map(params![state, p.workflow_id, limit], row_to_task)?;
            let tasks: Vec<Value> = rows
                .collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .map(|t| -> Result<Value> {
                    let created = time::OffsetDateTime::parse(
                        &t.created_at,
                        &time::format_description::well_known::Rfc3339,
                    )
                    .map(|d| i64::try_from(d.unix_timestamp_nanos() / 1_000_000).unwrap_or(0))
                    .unwrap_or(now_ms);
                    let mut v = serde_json::to_value(&t).unwrap_or(Value::Null);
                    if !local {
                        // A card's local text is for the person at this computer only.
                        v["subject"] = without_local_summary(&t.subject);
                    }
                    if t.subject["kind"] == crate::git_commit_push::DEFINITION_ID
                        && (!local || t.state != "pending")
                    {
                        v["subject"] = event_subject(&t.subject);
                    }
                    if t.kind == crate::test_command::KIND && t.state == "pending" {
                        // The commands to confirm, for the person (never in an event).
                        let (candidates, lint) = self.test_command_candidates(c, &t);
                        v["subject"]["candidates"] = candidates;
                        v["subject"]["lint_candidates"] = lint;
                    }
                    if t.subject["kind"] == crate::done_gates::NOT_DONE {
                        let subject = &mut v["subject"];
                        if subject["needs_confirmation"].is_null() {
                            subject["needs_confirmation"] = json!(get_bookmark(c, &t.bookmark_id)?
                                .is_some_and(|bm| crate::done_gates::needs_command_confirmation(
                                    &bm.request
                                )));
                        }
                        v["options"] = options_for(&t.kind, true, subject, &t.summary, &t.reason);
                    }
                    v["age_ms"] = json!((now_ms - created).max(0));
                    v["actionable"] = json!(t.state == "pending");
                    Ok(v)
                })
                .collect::<Result<_>>()?;
            let pending: i64 = c.query_row(
                "SELECT COUNT(*) FROM tasks WHERE state = 'pending'",
                [],
                |r| r.get(0),
            )?;
            Ok(json!({"tasks": tasks, "pending_count": pending}))
        })
    }

    /// `task.respond`: revisioned, first-completion-wins.
    pub fn task_respond(&self, raw: Value, principal: &str) -> Result<Value> {
        self.task_respond_from(raw, principal, true)
    }

    /// `task.respond` from a local client; `desktop` is whether it holds Tamma Desktop's
    /// session. Without it only [`ANSWERABLE_WITHOUT_DESKTOP`] kinds may be answered, checked
    /// in the answer's own transaction, so a card created between any earlier check and this
    /// answer can never slip through.
    pub fn task_respond_from(&self, raw: Value, principal: &str, desktop: bool) -> Result<Value> {
        let p: RespondParams = parse(raw)?;
        let normalized = serde_json::to_value(&p)?;
        let now = self.now();
        let claimed_repo_waiters: std::cell::RefCell<Option<(String, Vec<u64>)>> =
            std::cell::RefCell::new(None);
        let outcome = self.tx_with_rollback(
            |tx| {
            let (digest, replay) = receipt_lookup(tx, "task.respond", &p.command_id, &normalized)?;
            if let Some(previous) = replay {
                return Ok((previous, None, true, false));
            }
            let task = get_task(tx, &p.task_id)?.ok_or_else(|| WorkflowError::not_found(format!("task {} not found", p.task_id)))?;
            if !desktop && !ANSWERABLE_WITHOUT_DESKTOP.contains(&task.kind.as_str()) {
                return Err(WorkflowError::coded(
                    tamma_core::ErrorCode::InvalidRequest,
                    "GOVERNANCE.USER_SESSION_REQUIRED",
                    "only Tamma Desktop can answer this request",
                ));
            }
            let conflict = |why: &str| {
                WorkflowError::conflict(format!("task {} {why}", task.task_id)).with_data(json!({
                    "code": "TASK.REVISION.CONFLICT",
                    "task_id": task.task_id,
                    "revision": task.revision,
                    "state": task.state,
                }))
            };
            if task.state != "pending" {
                return Err(conflict("is no longer pending"));
            }
            if task.revision != p.expected_revision {
                return Err(conflict("moved to a newer revision"));
            }
            // The project's test command question: a person's answer, stored for the project.
            if task.kind == crate::test_command::KIND {
                let response = crate::test_command::answer(self, tx, &task, &p, principal, &now)?;
                receipt_store(tx, "task.respond", &p.command_id, &digest, &response)?;
                return Ok((response, None, false, false));
            }
            // The project's repository confirmation question: Desktop-only, before coding starts.
            if task.kind == crate::repo_confirm::KIND {
                let (response, tokens) =
                    crate::repo_confirm::answer(self, tx, &task, &p, principal, desktop, &now)?;
                if !tokens.is_empty() {
                    *claimed_repo_waiters.borrow_mut() = Some((task.task_id.clone(), tokens));
                }
                receipt_store(tx, "task.respond", &p.command_id, &digest, &response)?;
                return Ok((response, None, false, false));
            }
            // An open point in the requirements or a worktree dependency install is the person's
            // to settle: never an agent's, Tamma's or a schedule's.
            crate::open_points::check_answer(tx, &task.bookmark_id, principal)?;
            crate::asked::check_answer(tx, &task.bookmark_id, principal)?;
            crate::deps::check_human_answer(tx, &task.bookmark_id, p.response, principal)?;
            crate::deferred_issue::check_person_answer(tx, &task.bookmark_id, principal)?;
            let bookmark = get_bookmark(tx, &task.bookmark_id)?;
            let not_done = bookmark.as_ref().filter(|bm| {
                bm.gate == "user_escalation" && bm.subject_id == crate::done_gates::NOT_DONE
            });
            let confirm_completion = not_done.is_some_and(|bm| bm.request["confirm_completion"] == true);
            let confirm_commands = !confirm_completion
                && p.response == TaskResponse::Accept
                && not_done.is_some_and(|bm| crate::done_gates::needs_command_confirmation(&bm.request));
            let accept_as_is =
                not_done.is_some() && p.response == TaskResponse::Accept && !confirm_completion && !confirm_commands;
            if confirm_completion
                && p.response == TaskResponse::Accept
                && !crate::done_gates::is_person_override_principal(principal)
            {
                return Err(WorkflowError::coded(
                    tamma_core::ErrorCode::InvalidRequest,
                    crate::done_gates::OVERRIDE_PERSON_ONLY,
                    "Only a person can confirm completion.",
                ));
            }
            if confirm_commands && !crate::done_gates::is_person_override_principal(principal) {
                return Err(WorkflowError::coded(
                    tamma_core::ErrorCode::InvalidRequest,
                    crate::done_gates::OVERRIDE_PERSON_ONLY,
                    "Only a person can confirm commands.",
                ));
            }
            if confirm_commands && crate::done_gates::is_paired_device_principal(principal) {
                return Err(WorkflowError::coded(
                    tamma_core::ErrorCode::InvalidRequest,
                    crate::done_gates::APPROVAL_COMPUTER_ONLY,
                    "Approve changed commands in Tamma Desktop on the computer where this run is running. From your phone you can decline, stop the run, or ask for a change.",
                ));
            }
            let is_computer_only = task.subject["computer_only"] == true
                || bookmark.as_ref().is_some_and(|bm| {
                    bm.request["computer_only"] == true
                        || bm.request["subject"]["computer_only"] == true
                });
            let computer_only = p.response == TaskResponse::Accept && is_computer_only;
            if computer_only && !crate::done_gates::is_person_override_principal(principal) {
                return Err(WorkflowError::coded(
                    tamma_core::ErrorCode::InvalidRequest,
                    crate::done_gates::OVERRIDE_PERSON_ONLY,
                    "Only a person on this computer can approve this action.",
                ));
            }
            if computer_only
                && (crate::done_gates::is_paired_device_principal(principal)
                    || principal == LAWH_PRINCIPAL)
            {
                return Err(WorkflowError::coded(
                    tamma_core::ErrorCode::InvalidRequest,
                    crate::done_gates::APPROVAL_COMPUTER_ONLY,
                    "Approve this in Tamma Desktop on the computer where this run is running. From your phone or browser you can decline, stop the run, or ask for a change.",
                ));
            }
            let is_blocked_host_gate = bookmark
                .as_ref()
                .is_some_and(|bm| bm.gate == crate::deps::GATE_BLOCKED);
            if is_blocked_host_gate && p.response == TaskResponse::Accept && !desktop {
                return Err(WorkflowError::coded(
                    tamma_core::ErrorCode::InvalidRequest,
                    "GOVERNANCE.USER_SESSION_REQUIRED",
                    "Approve blocked package sites in Tamma Desktop on the computer where this run is running.",
                ));
            }
            if accept_as_is && !crate::done_gates::is_person_override_principal(principal) {
                return Err(WorkflowError::coded(
                    tamma_core::ErrorCode::InvalidRequest,
                    crate::done_gates::OVERRIDE_PERSON_ONLY,
                    "Only a person can accept a not-done run as is.",
                ));
            }
            match p.response {
                TaskResponse::RequestRevision if task.kind == "governance_change" => {
                    return Err(WorkflowError::invalid("governance change requests can only be allowed (accept) or denied (reject)"));
                }
                TaskResponse::Escalate if task.kind == "governance_change" => {
                    return Err(WorkflowError::invalid("governance change requests can only be allowed (accept) or denied (reject)"));
                }
                TaskResponse::RequestRevision | TaskResponse::Escalate | TaskResponse::Retry
                    if task.kind == crate::orc::peer::PEER_GATE =>
                {
                    return Err(WorkflowError::invalid("peer message requests can only be allowed (accept) or denied (reject)"));
                }
                TaskResponse::RequestRevision if not_done.is_none() && p.feedback.as_deref().is_none_or(|f| f.trim().is_empty()) => {
                    return Err(WorkflowError::invalid("request_revision requires nonempty feedback"));
                }
                TaskResponse::Accept if task.kind == "clarification" && p.answers.as_ref().and_then(Value::as_array).is_none_or(Vec::is_empty) => {
                    return Err(WorkflowError::invalid("clarification answers are required"));
                }
                TaskResponse::Escalate if is_computer_only => {
                    return Err(WorkflowError::invalid(
                        "this action is already waiting for your decision on this computer and cannot be escalated",
                    ));
                }
                TaskResponse::Escalate if task.kind == "escalation" || task.subject.get("escalated_from").is_some() => {
                    return Err(WorkflowError::invalid("this task is already escalated and waiting for your decision"));
                }
                TaskResponse::Retry if task.kind != REVIEWER_TASK => {
                    return Err(WorkflowError::invalid("only a reviewer question can be tried again"));
                }
                TaskResponse::RequestRevision | TaskResponse::Escalate if task.kind == REVIEWER_TASK => {
                    return Err(WorkflowError::invalid("accept the work as it is, try the review again, or reject it"));
                }
                _ => {}
            }
            // The person's reply in their own words ("PATCH in scope") adds what it asks for
            // to their request, and the approved requirements gain a criterion for it.
            if p.response == TaskResponse::RequestRevision && crate::done_gates::by_person(principal) {
                let feedback = p.feedback.as_deref().filter(|f| !f.trim().is_empty());
                if let Some(feedback) = feedback {
                    if crate::asked::load(tx, &task.workflow_id)?.is_some() {
                        let wf = crate::engine::load_workflow(tx, &task.workflow_id)?;
                        crate::asked::add_reply(tx, &wf, &task.task_id, feedback)?;
                    }
                }
            }
            if task.kind == "governance_change" && !principal.starts_with("local-uid:") {
                return Err(WorkflowError::coded(
                    tamma_core::ErrorCode::InvalidRequest,
                    "GOVERNANCE.USER_SESSION_REQUIRED",
                    "only Tamma Desktop can approve or deny governance change requests",
                ));
            }
            if task.kind == crate::orc::peer::PEER_GATE && !principal.starts_with("local-uid:") {
                return Err(WorkflowError::coded(
                    tamma_core::ErrorCode::InvalidRequest,
                    "PEER.USER_SESSION_REQUIRED",
                    "only Tamma Desktop can approve or deny peer message requests",
                ));
            }
            if task.kind == crate::orc::agent::HELP_GATE {
                match (p.response, p.choice.as_deref()) {
                    (TaskResponse::Escalate | TaskResponse::Retry, _) => {
                        return Err(WorkflowError::invalid("this question is already waiting for your answer"));
                    }
                    (TaskResponse::Accept, Some(choice)) => {
                        let offered = task.subject["options"]
                            .as_array()
                            .is_some_and(|o| o.iter().any(|o| o["id"] == choice));
                        if !offered {
                            return Err(WorkflowError::invalid("choose one of the options the agent offered"));
                        }
                    }
                    (TaskResponse::Accept, None) => {
                        return Err(WorkflowError::invalid("choose one of the options, or reply in your own words"));
                    }
                    (_, Some(_)) => {
                        return Err(WorkflowError::invalid("an option can only be chosen with accept"));
                    }
                    _ => {}
                }
            } else if p.choice.is_some() {
                return Err(WorkflowError::invalid("choice applies only to an agent's question"));
            }
            if p.response == TaskResponse::Retry {
                // "Try again" keeps the same card open: the run checks again and closes it
                // only once a reviewer is available.
                let marker = json!({"decision": "retry", "by": principal});
                let changed = tx.execute(
                    "UPDATE tasks SET revision = revision + 1, response = ?3, updated_at = ?4
                     WHERE task_id = ?1 AND revision = ?2 AND state = 'pending'",
                    params![task.task_id, task.revision, serde_json::to_string(&marker)?, now],
                )?;
                if changed != 1 {
                    return Err(conflict("was already decided"));
                }
                let updated = get_task(tx, &task.task_id)?;
                let response = json!({"task": updated, "resumed": true});
                receipt_store(tx, "task.respond", &p.command_id, &digest, &response)?;
                return Ok((response, Some(task.workflow_id), false, false));
            }
            if p.response == TaskResponse::Escalate {
                let decision = json!({
                    "decision": "escalate",
                    "reason": p.reason,
                    "by": principal,
                    "task_revision": task.revision,
                });
                let changed = tx.execute(
                    "UPDATE tasks SET state = 'resolved', revision = revision + 1, severity = 'escalated',
                        response = ?3, resolved_by = ?4, updated_at = ?5
                     WHERE task_id = ?1 AND revision = ?2 AND state = 'pending'",
                    params![task.task_id, task.revision, serde_json::to_string(&decision)?, principal, now],
                )?;
                if changed != 1 || !crate::tasks::consume_bookmark(tx, &task.bookmark_id, principal, &decision, &now)? {
                    return Err(conflict("was already decided"));
                }
                let orig_bm = require_bookmark(tx, &task.bookmark_id)?;
                let wf = crate::engine::load_workflow(tx, &task.workflow_id)?;
                let rev_str = task.revision.to_string();
                let esc_gate = Gate {
                    workflow_id: &task.workflow_id,
                    generation: orig_bm.generation,
                    gate: "user_escalation",
                    subject_id: &task.task_id,
                    subject_revision: &rev_str,
                    attempt: 1,
                };
                let mut esc_request = json!({
                    "escalated_from_task_id": task.task_id,
                    "escalated_from_bookmark_id": task.bookmark_id,
                    "original_kind": task.kind,
                    "original_gate": orig_bm.gate,
                    "reason": p.reason,
                    "escalated_by": principal,
                });
                if let Some(scope) = orig_bm.request.get("refusal_scope") {
                    esc_request["refusal_scope"] = scope.clone();
                }
                let (esc_bm, _) = open_bookmark(tx, &esc_gate, &esc_request, &orig_bm.response_schema, &now)?;
                let mut esc_subject = match task.subject.clone() {
                    Value::Object(mut m) => {
                        // A `user_escalation` card is never polled in-place by an active inline
                        // waiter (the original driver exits cleanly on escalation): strip inline
                        // markers so startup recovery keeps the escalation alive and answering
                        // it resumes the workflow instead of assuming a live waiter exists. Keep
                        // `computer_only` and all other subject fields intact.
                        m.remove("inline_wait");
                        m.remove("daemon_start_id");
                        m.insert("escalated_from".into(), json!(task.task_id));
                        Value::Object(m)
                    }
                    other => json!({"escalated_from": task.task_id, "original": other}),
                };
                if let Some(reason) = p.reason.as_deref().filter(|r| !r.trim().is_empty()) {
                    if let Some(obj) = esc_subject.as_object_mut() {
                        obj.insert("escalation_reason".into(), json!(reason.trim()));
                    }
                }
                let escalated = |text: &str| match p.reason.as_deref().filter(|r| !r.trim().is_empty()) {
                    Some(r) => format!("Escalated ({}): {}", r.trim(), text),
                    None => format!("Escalated for your decision. {}", text),
                };
                let esc_summary = escalated(&task.summary);
                if let Some(local) = task.subject[LOCAL_SUMMARY].as_str() {
                    if let Some(obj) = esc_subject.as_object_mut() {
                        obj.insert(LOCAL_SUMMARY.into(), json!(escalated(local)));
                    }
                }
                let esc_task = create_task(
                    tx,
                    &esc_bm.bookmark_id,
                    &NewTask {
                        kind: static_task_kind(&task.kind),
                        workflow_id: task.workflow_id.clone(),
                        issue_id: task.issue_id.clone(),
                        project_id: task.project_id.clone(),
                        title: format!("Needs you: {}", task.title),
                        summary: esc_summary,
                        subject: esc_subject,
                        action_key: task.action_key.clone(),
                        reason: p.reason.clone().unwrap_or_else(|| "escalated to you".into()),
                        always_escalate: true,
                    },
                    &now,
                )?;
                let escalation_state = json!({
                    "user_escalation_bookmark": esc_bm.bookmark_id,
                    "escalated_from_bookmark_id": task.bookmark_id,
                    "escalated_from_task_id": task.task_id,
                    "task_id": esc_task.task_id,
                    "reason": p.reason,
                    "escalated_by": principal,
                });
                tx.execute(
                    "UPDATE workflows SET status = 'escalated', escalation = ?2, updated_at = ?3
                     WHERE workflow_id = ?1 AND status IN ('running', 'waiting')",
                    params![task.workflow_id, serde_json::to_string(&escalation_state)?, now],
                )?;
                ev("TASK.GATE.ESCALATED", json!({
                    "task_id": task.task_id,
                    "status": "escalated",
                    "workflow_id": task.workflow_id,
                    "revision": task.revision + 1,
                    "reason": p.reason,
                    "escalation_task_id": esc_task.task_id,
                    "resolved_by": principal,
                }))
                .tag("workflowId", &task.workflow_id)
                .tag("projectId", &task.project_id)
                .emit(tx)?;
                ev("LAWH.DECISION.LOCKED", json!({"decisionId": task.task_id, "optionId": "escalate"}))
                    .tag("workflowId", &task.workflow_id)
                    .emit(tx)?;
                crate::engine::emit_escalated_event(
                    tx,
                    &wf,
                    &esc_task.task_id,
                    &esc_bm.bookmark_id,
                    p.reason.as_deref(),
                )?;
                let updated = get_task(tx, &task.task_id)?;
                let response = json!({
                    "task": updated,
                    "escalation_task": esc_task,
                    "workflow": {"workflow_id": task.workflow_id, "status": "escalated"},
                    "resumed": false,
                });
                receipt_store(tx, "task.respond", &p.command_id, &digest, &response)?;
                return Ok((response, None, false, false));
            }
            if !is_blocked_host_gate
                && (p.allow_install_hosts.is_some() || p.run_unconfined.is_some())
            {
                return Err(WorkflowError::invalid(
                    "allow_install_hosts and run_unconfined apply only to a blocked package site card",
                ));
            }
            let mut blocked_host_action: Option<&'static str> = None;
            if is_blocked_host_gate && p.response == TaskResponse::Accept {
                let run_unconfined = p.run_unconfined == Some(true);
                let chosen = p.allow_install_hosts.as_deref().unwrap_or(&[]);
                if run_unconfined && !chosen.is_empty() {
                    return Err(WorkflowError::invalid(
                        "choose either sites to allow or run without protection, not both",
                    ));
                }
                if run_unconfined {
                    // Never run unconfined directly from the blocked-host card: route to the
                    // existing unconfined approval card with its files-and-tokens warning and tick box.
                    blocked_host_action = Some("offer_unconfined");
                } else if !chosen.is_empty() {
                    let offered = task.subject[LOCAL_BLOCKED_HOSTS]
                        .as_array()
                        .ok_or_else(|| {
                            WorkflowError::invalid("no blocked sites are listed on this card")
                        })?;
                    for pick in chosen {
                        let pick_host =
                            tamma_git::install_proxy::normalize_host(&pick.host).ok_or_else(
                                || WorkflowError::invalid("invalid host in allow_install_hosts"),
                            )?;
                        let pick_port = pick.port.unwrap_or(443);
                        let matched = offered.iter().find(|entry| {
                            entry["host"].as_str() == Some(pick_host.as_str())
                                && entry["port"].as_u64() == Some(u64::from(pick_port))
                        });
                        let Some(entry) = matched else {
                            return Err(WorkflowError::invalid(
                                "every chosen site must match a blocked site shown on this card",
                            ));
                        };
                        if entry["can_allow"] != true {
                            return Err(WorkflowError::invalid(
                                "that site cannot be added to the approved package sites list",
                            ));
                        }
                        let scope = match pick.scope.as_deref() {
                            Some(s) => crate::install_hosts::InstallHostScope::parse(s)
                                .ok_or_else(|| {
                                    WorkflowError::invalid(
                                        "scope must be 'project' or 'computer'",
                                    )
                                })?,
                            None => crate::install_hosts::DEFAULT_INSTALL_HOST_SCOPE,
                        };
                        // Only set allow_private when this card blocked the host specifically for
                        // resolving to a private/internal address; allowing an ordinary public
                        // host keeps allow_private = false so LAN/RFC1918 stays blocked.
                        let allow_private = entry["reason"].as_str() == Some("private_address");
                        crate::install_hosts::add_install_host_tx(
                            tx,
                            scope,
                            Some(&task.project_id),
                            &pick_host,
                            Some(pick_port),
                            allow_private,
                            principal,
                            &now,
                        )?;
                    }
                    blocked_host_action = Some("allow_hosts_and_retry");
                } else {
                    return Err(WorkflowError::invalid(
                        "select at least one blocked site to allow, or explicitly choose run_unconfined",
                    ));
                }
            }
            let mut decision = json!({
                "decision": p.response.as_str(),
                "feedback": p.feedback,
                "reason": p.reason,
                "answers": p.answers,
                "clarified_requirement": p.clarified_requirement,
                "by": principal,
                "task_revision": task.revision,
            });
            if let Some(action) = blocked_host_action {
                decision["action"] = json!(action);
            }
            // An answer given in Lawh carries no text, so any `feedback` or `reason` on it is
            // Tamma's wording. Marked from the principal, never the payload, so no caller can
            // hide a person's own words as Tamma's.
            if principal == LAWH_PRINCIPAL && (p.feedback.is_some() || p.reason.is_some()) {
                decision["system_note"] = json!(true);
            }
            if confirm_commands {
                decision["confirm_commands"] = json!(true);
            }
            if accept_as_is {
                decision["override_checks"] = json!(true);
            }
            let changed = tx.execute(
                "UPDATE tasks SET state = 'resolved', revision = revision + 1, response = ?3,
                    resolved_by = ?4, updated_at = ?5
                 WHERE task_id = ?1 AND revision = ?2 AND state = 'pending'",
                params![task.task_id, task.revision, serde_json::to_string(&decision)?, principal, now],
            )?;
            if changed != 1 || !crate::tasks::consume_bookmark(tx, &task.bookmark_id, principal, &decision, &now)? {
                // Rolls back the whole transaction: the competing response already won.
                return Err(conflict("was already decided"));
            }
            if task.kind == "governance_change" {
                let mut applied = None;
                if p.response == TaskResponse::Accept {
                    let req: crate::policy::DialRequestParams =
                        serde_json::from_value(crate::policy::requested_dial(&task.subject["requested"])?).map_err(|e| {
                            WorkflowError::internal(format!("malformed governance_change subject: {e}"))
                        })?;
                    applied = Some(crate::policy::apply_requested_dial_tx(tx, &req, principal, &now)?);
                }
                ev("TASK.GATE.RESOLVED", json!({
                    "task_id": task.task_id,
                    "status": p.response.as_str(),
                    "workflow_id": task.workflow_id,
                    "revision": task.revision + 1,
                    "resolved_by": principal,
                }))
                .tag("workflowId", &task.workflow_id)
                .tag("projectId", &task.project_id)
                .emit(tx)?;
                ev("LAWH.DECISION.LOCKED", json!({"decisionId": task.task_id, "optionId": p.response.as_str()}))
                    .tag("workflowId", &task.workflow_id)
                    .emit(tx)?;
                let updated = get_task(tx, &task.task_id)?;
                let mut response = json!({
                    "task": updated,
                    "resumed": false,
                    "applied": applied.is_some(),
                });
                if let Some(policy_result) = applied {
                    response["policy"] = policy_result["policy"].clone();
                    response["value"] = policy_result["value"].clone();
                    response["policy_generation"] = policy_result["policy_generation"].clone();
                }
                receipt_store(tx, "task.respond", &p.command_id, &digest, &response)?;
                return Ok((response, None, false, false));
            }
            let mut resumed_escalation = false;
            if let Some(bm) = bookmark {
                if (task.kind == "action" || bm.gate == "user_escalation")
                    && !crate::is_agent_principal(principal)
                {
                    if let Some(scope) = bm.request.get("refusal_scope") {
                        let scope_key = scope["scope_key"].as_str().unwrap_or("");
                        let checkout_key = scope["checkout_key"].as_str().unwrap_or("");
                        let action_key = scope["action_key"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .unwrap_or(&task.action_key);
                        let target = scope["target"].as_str().unwrap_or("");
                        let content_hash = scope["content_hash"].as_str().unwrap_or("");
                        match p.response {
                            TaskResponse::Reject | TaskResponse::RequestRevision => {
                                let kind = if p.choice.as_deref() == Some("left")
                                    || p.reason.as_deref() == Some("left")
                                {
                                    crate::person_refusals::RefusalKind::Left
                                } else {
                                    crate::person_refusals::RefusalKind::No
                                };
                                crate::person_refusals::record_checkout_refusal(
                                    tx,
                                    checkout_key,
                                    action_key,
                                    target,
                                    content_hash,
                                    kind,
                                    &now,
                                )?;
                                crate::person_refusals::record_run_action_kind_refusal(
                                    tx, scope_key, action_key, kind, &now,
                                )?;
                            }
                            TaskResponse::Accept => {
                                crate::person_refusals::clear_exact_checkout_refusal(
                                    tx,
                                    checkout_key,
                                    action_key,
                                    target,
                                    content_hash,
                                )?;
                                if p.decide_by_settings_again == Some(true) {
                                    crate::person_refusals::clear_run_action_kind_refusal(
                                        tx, scope_key, action_key,
                                    )?;
                                }
                            }
                            TaskResponse::Escalate | TaskResponse::Retry => {}
                        }
                    }
                }
                if bm.gate == "user_escalation" {
                    if let Some(orig_bm_id) = bm.request["escalated_from_bookmark_id"].as_str() {
                        tx.execute(
                            "UPDATE bookmarks SET response = ?2, consumed_by = ?3, closed_at = ?4 WHERE bookmark_id = ?1",
                            params![orig_bm_id, serde_json::to_string(&decision)?, principal, now],
                        )?;
                    }
                    let wf = crate::engine::load_workflow(tx, &task.workflow_id)?;
                    let moved = tx.execute(
                        "UPDATE workflows SET status = 'running', escalation = NULL, updated_at = ?2
                         WHERE workflow_id = ?1 AND status = 'escalated'",
                        params![task.workflow_id, now],
                    )?;
                    if moved == 1 {
                        resumed_escalation = true;
                        if bm.subject_id == crate::done_gates::NOT_DONE && matches!(
                            p.response, TaskResponse::RequestRevision | TaskResponse::Accept
                        ) {
                            crate::done_gates::resume(tx, &wf, &bm, principal, p.feedback.as_deref(), false, &now)?;
                            crate::intake::follow_resumed_run(tx, &task.workflow_id, &now)?;
                        }
                        let resumed = crate::engine::load_workflow(tx, &task.workflow_id)?;
                        crate::engine::emit_resumed_event(tx, &resumed, principal)?;
                    }
                }
            }
            ev("TASK.GATE.RESOLVED", json!({
                "task_id": task.task_id,
                "status": p.response.as_str(),
                "workflow_id": task.workflow_id,
                "revision": task.revision + 1,
                "resolved_by": principal,
            }))
            .tag("workflowId", &task.workflow_id)
            .tag("projectId", &task.project_id)
            .emit(tx)?;
            ev("LAWH.DECISION.LOCKED", json!({"decisionId": task.task_id, "optionId": p.response.as_str()}))
                .tag("workflowId", &task.workflow_id)
                .emit(tx)?;
            if task.kind == "acceptance" {
                if !crate::is_agent_principal(principal) {
                    let acc_scope = if task.issue_id.trim().is_empty() {
                        task.workflow_id.as_str()
                    } else {
                        task.issue_id.as_str()
                    };
                    match p.response {
                        TaskResponse::Reject | TaskResponse::RequestRevision => {
                            crate::person_refusals::record_subject_refusal(
                                tx,
                                acc_scope,
                                crate::person_refusals::RefusalSubject::Acceptance,
                                &now,
                            )?;
                        }
                        TaskResponse::Accept => {
                            crate::person_refusals::clear_subject_refusal(
                                tx,
                                acc_scope,
                                crate::person_refusals::RefusalSubject::Acceptance,
                            )?;
                        }
                        TaskResponse::Escalate | TaskResponse::Retry => {}
                    }
                }
                crate::decision::record_acceptance_human_resolution(
                    tx,
                    &task.project_id,
                    &task.workflow_id,
                    &task.action_key,
                    p.response.as_str(),
                )?;
            }
            if task.kind == crate::orc::agent::HELP_GATE {
                // The answer goes back to the asking agent through its project's agent channel;
                // the workflow itself is not waiting on this gate, so nothing is driven.
                Workflows::record_help_human_answer(
                    tx,
                    &task,
                    p.response,
                    p.choice.as_deref(),
                    p.feedback.as_deref(),
                    principal,
                    &now,
                )?;
                let updated = get_task(tx, &task.task_id)?;
                let response = json!({"task": updated, "resumed": false});
                receipt_store(tx, "task.respond", &p.command_id, &digest, &response)?;
                return Ok((response, None, false, false));
            }
            if task.kind == crate::orc::peer::PEER_GATE {
                let approved_peer = Workflows::record_peer_human_decision(
                    tx,
                    &task,
                    p.response,
                    principal,
                    &now,
                )?;
                let updated = get_task(tx, &task.task_id)?;
                let mut response = json!({"task": updated, "resumed": false});
                if let Some((proj, msg_id)) = approved_peer {
                    response["approved_peer"] = json!({"project_id": proj, "message_id": msg_id});
                }
                receipt_store(tx, "task.respond", &p.command_id, &digest, &response)?;
                return Ok((response, None, false, false));
            }
            let updated = get_task(tx, &task.task_id)?;
            let response = json!({"task": updated, "resumed": true});
            receipt_store(tx, "task.respond", &p.command_id, &digest, &response)?;
            Ok((response, Some(task.workflow_id), false, resumed_escalation))
            },
            || {
                if let Some((tid, tokens)) = claimed_repo_waiters.borrow_mut().take() {
                    self.release_repo_confirm_claims(&tid, &tokens);
                }
            },
        )?;
        let (mut response, workflow, replayed, resumed_escalation) = outcome;
        if replayed {
            response["replayed"] = json!(true);
            return Ok(response);
        }
        if let Some(project) = response["test_command"]["project_id"].as_str() {
            self.test_command_resume(project)?;
        }
        if let Some(task_id) = response["repo_confirm"]["task_id"].as_str() {
            self.repo_confirm_resume(task_id)?;
        }
        if let Some(peer) = response
            .as_object_mut()
            .and_then(|o| o.remove("approved_peer"))
        {
            if let (Some(project_id), Some(message_id)) =
                (peer["project_id"].as_str(), peer["message_id"].as_str())
            {
                let delivered = self.dispatch_approved_peer_message(project_id, message_id)?;
                response["peer"] = delivered;
            }
        }
        if let Some(wf) = workflow {
            if p.wait.unwrap_or(true) {
                // Any wait-in-place action card (`inline_wait`: cloud turns, unconfined project
                // checks, unconfined previews) is already polled by an active drive/step. Joining
                // that drive here would deadlock a client trying to answer the next inline card.
                // Never apply the `inline_wait` skip to a resumed `user_escalation`, while keeping
                // `cloud_action` identical to main (action card + running + Cloud stage) so a
                // default-wait answer does not block on a live Cloud driver holding the claim.
                let inline_wait = !resumed_escalation
                    && response["task"]["subject"].get("escalated_from").is_none()
                    && response["task"]["subject"]["inline_wait"] == true;
                let cloud_action = !inline_wait
                    && response["task"]["kind"] == "action"
                    && self.read(|db| {
                        let row = crate::engine::load_workflow(db, &wf)?;
                        Ok(row.status == "running"
                            && matches!(
                                row.graph.get(row.stage_index),
                                Some(crate::engine::StageDef::Cloud { .. })
                            ))
                    })?;
                let status = if inline_wait {
                    self.read(|db| crate::engine::load_workflow(db, &wf))
                        .map(|row| row.status)
                        .unwrap_or_else(|_| "running".into())
                } else if cloud_action {
                    "running".into()
                } else {
                    self.drive(&wf)?
                };
                response["workflow"] = json!({"workflow_id": wf, "status": status});
            } else {
                self.kick(&wf);
            }
        }
        Ok(response)
    }
}

#[cfg(test)]
mod answered_by_tests {
    use super::*;

    #[test]
    fn names_who_answered_each_card() {
        let none = json!({"decision": "accept"});
        assert_eq!(answered_by("local-uid:501", &none), "person");
        // `local` is the default `by` of a person's answer, not Tamma.
        assert_eq!(answered_by("local", &none), "person");
        assert_eq!(answered_by("orc:proj:orc-1", &none), "orchestrator");
        assert_eq!(answered_by("tutorial", &none), "tamma");
        let superseded = json!({"decision": "superseded"});
        assert_eq!(answered_by("superseded", &superseded), "tamma");
        assert_eq!(answered_by("local", &superseded), "tamma");
        // Tamma accepted within the dial on the Orchestrator's behalf: the decider answered,
        // named by the decision module's own closed set.
        for (decider, by) in [
            ("rules", "rules"),
            ("local_model", "local_model"),
            ("fast_decisions", "fast_decisions"),
            ("llm_judged", "llm_judged"),
            ("user", "person"),
        ] {
            let ruled = json!({"decision": "accept", "decider": decider});
            assert_eq!(answered_by("orc:proj:orc-1", &ruled), by, "{decider}");
        }
        // The Orchestrator's own answer to an agent's ask, whoever's principal carries it.
        let routed = json!({"decision": "accept", "decider": "orchestrator"});
        assert_eq!(answered_by("local", &routed), "orchestrator");
        // An unknown decider is never passed through.
        let odd = json!({"decision": "accept", "decider": "something-else"});
        assert_eq!(answered_by("orc:proj:orc-1", &odd), "orchestrator");
    }
}

#[cfg(test)]
mod decision_option_regression {
    use super::*;

    #[test]
    fn cards_that_request_changes_recommend_revision() {
        for (kind, subject, summary) in [
            ("acceptance", json!({"verdict": "request_changes"}), ""),
            (
                "escalation",
                json!({"kind": "lifecycle"}),
                "Request a revision or reject.",
            ),
        ] {
            let options = options_for(kind, false, &subject, summary, "");
            let recommended = options
                .as_array()
                .unwrap()
                .iter()
                .find(|o| o["recommended"] == true)
                .unwrap();
            assert_eq!(recommended["id"], "request_revision");
        }
    }

    /// A not-done card recommends "Check again" only while checking again may pass; when the
    /// Orchestrator said it cannot, or the same checks already failed again, nothing is
    /// recommended over the person's own direction. Confirming commands or completion is
    /// recommended as before, whatever the retry advice.
    #[test]
    fn not_done_cards_recommend_check_again_only_while_it_may_pass() {
        let recommended = |subject: Value| -> Vec<String> {
            options_for("escalation", true, &subject, "", "")
                .as_array()
                .unwrap()
                .iter()
                .filter(|o| o["recommended"] == true)
                .map(|o| o["label"].as_str().unwrap().to_owned())
                .collect()
        };
        let not_done = |extra: Value| {
            let mut subject =
                json!({"kind": crate::done_gates::NOT_DONE, "failed_checks": ["exact_strings"]});
            subject
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            subject
        };
        // Cards made before the advice existed have no `retry_recommended`.
        assert_eq!(recommended(not_done(json!({}))), ["Check again"]);
        assert_eq!(
            recommended(not_done(json!({"retry_recommended": true}))),
            ["Check again"]
        );
        assert!(recommended(not_done(json!({"retry_recommended": false}))).is_empty());
        let labels = |subject: Value| -> Vec<String> {
            options_for("escalation", true, &subject, "", "")
                .as_array()
                .unwrap()
                .iter()
                .map(|o| o["label"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(
            labels(not_done(json!({"retry_recommended": false}))),
            ["Check again", "Accept as is", "Stop run"]
        );
        for retry in [true, false] {
            assert_eq!(
                recommended(not_done(
                    json!({"retry_recommended": retry, "needs_confirmation": true})
                )),
                ["Confirm and re-check"]
            );
            assert_eq!(
                recommended(not_done(
                    json!({"retry_recommended": retry, "confirm_completion": true})
                )),
                ["Confirm completion"]
            );
        }
    }
}
