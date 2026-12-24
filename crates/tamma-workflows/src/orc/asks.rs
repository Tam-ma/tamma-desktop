//! Orchestrator-first asks: only the Orchestrator involves the person.
//!
//! A question one of the Orchestrator's runs asks goes to the Orchestrator first:
//!
//! - a coding or debugging run's wait (`DEVRUN.RUN.WAITING`: the same result again, a
//!   debugging question, …),
//! - the requirements questions or the approval of the requirements
//!   (`REQUIREMENTS.RUN.WAITING`),
//! - the card of a coding or debugging run that stopped (`WORKFLOW.LIFECYCLE.ESCALATED`).
//!
//! One more kind is held here but is never the Orchestrator's to answer: a workflow step's
//! shell command the rules held ([`STEP_COMMAND`], [`hold_step_command`]). Its question goes
//! straight to the person in the main chat (no card, in either chat), the step's call waits
//! for their answer, and only their own reply, passed on with `workflow.answer` and its
//! `person_message_id`, answers it. That answer is remembered as the person's decision for
//! exactly that command (its key from [`tamma_decide::approval_memory::shape_key`]) and resumes
//! the waiting call. The Orchestrator's own `workflow.answer` is refused.
//!
//! The ask is held: no card reaches the person, and the Orchestrator is woken with the
//! question (`run.asks`). It answers with `workflow.answer` (recorded as answered by the
//! Orchestrator, never as the person), or decides the person is needed: it asks them in chat,
//! or gives them the card with `workflow.ask_person`. A wake-up that ends with the ask still
//! held (the turn did neither, failed, or was cut off by a restart) gives the person the card:
//! an ask is never left with nobody to answer it.
//!
//! Only these asks are held or answered here. Human-only floors (governance changes, peer
//! messages, `always_escalate` gates, a not-done run's confirmations, the test command
//! question) never go through this module: `workflow.answer` finds nothing else to answer.

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use crate::engine::WorkflowRow;
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::service::Workflows;

/// Where held asks are kept ([`crate::inputs::keep`]), keyed by [`key`].
pub(crate) const SCOPE: &str = "orc.held_ask";
/// A coding or debugging run's wait (keyed by the run).
pub(crate) const DEVRUN: &str = "devrun";
/// A requirements run's wait (keyed by the run).
pub(crate) const REQUIREMENTS: &str = "requirements";
/// The card of a coding or debugging run that stopped (keyed by its bookmark).
pub(crate) const ESCALATION: &str = "escalation";
/// A workflow step's shell command the rules held, for the person in the main chat (keyed by
/// the run, the step and the command's remembered-decision key).
pub(crate) const STEP_COMMAND: &str = "step_command";
/// Who answered, as events and receipts record it.
pub(crate) const BY: &str = "orchestrator";
/// Who answered when the Orchestrator forwards a verified person chat reply.
pub(crate) const PERSON: &str = "person";
/// Where each wait's "shown to person" sequence (and optional version digest) is kept.
const SHOWN_SCOPE: &str = "orc.wait_shown";
/// Person chat message ids already consumed to answer a wait (single-use).
const USED_PERSON_REPLY_SCOPE: &str = "orc.used_person_reply";
/// The wake-up's kind.
pub(crate) const WAKE_KIND: &str = "run.asks";
/// Why the woken turn cannot start another run for the same work.
const REASON: &str = "This run is still open and waits on a question held for you. Answer it with workflow.answer, or give it to the person with workflow.ask_person.";
/// Why the woken turn cannot start another run for the same work, while a step's command
/// waits for the person.
const STEP_COMMAND_REASON: &str = "This run is still open: one of its steps waits on the person's answer to a command, in the main chat.";
/// Why the Orchestrator's own allow of a step's command is refused: it may only refuse.
const STEP_COMMAND_PERSON_ONLY: &str = "Only the person can allow this command: it is already in the main chat. When they reply, pass their reply on with workflow.answer and person_message_id. You may refuse it yourself (choice deny, without person_message_id): nothing is remembered, and the question stays with the person.";
/// Why an answer to a step's command whose step moved on is refused.
const STEP_COMMAND_MOVED_ON: &str = "The step that asked has moved on since, so this answer is not kept: nothing was remembered, and the command is asked again if a step needs it.";
/// The most of one question's text a wake-up carries.
const MAX_TEXT: usize = 1200;

pub(crate) fn key(kind: &str, id: &str) -> String {
    format!("{kind}:{id}")
}

/// A question a run holds for the Orchestrator.
pub(crate) struct Ask<'a> {
    pub kind: &'static str,
    /// The devrun or requirements run, or the escalation's bookmark.
    pub id: &'a str,
    /// The wait it answers (a run's wait id, or the bookmark id).
    pub wait_id: &'a str,
    /// The devrun or requirements run, for the Orchestrator to name.
    pub run_id: &'a str,
    /// `coding`, `debug`, `requirements`.
    pub flow: &'a str,
    pub stage: &'a str,
    pub reason: Option<&'a str>,
    pub question: &'a str,
    /// `[{id, text, options}]`.
    pub questions: Value,
    pub options: Vec<String>,
    /// What the person is told when the ask reaches them.
    pub note: &'a str,
    /// An escalation's card, created once the ask reaches the person.
    pub task: Value,
    /// Drafted requirements document waiting for approval, when `kind == REQUIREMENTS` and
    /// `stage == "approve"`. Stored locally in the wake-up context (never in events) and
    /// delivered fenced to the Orchestrator turn so it never approves blind.
    pub draft_document: Option<&'a str>,
}

/// The Orchestrator's run behind `work_id`, when an ask of that run goes to the Orchestrator
/// first: a host that wakes it is installed, unprompted work is allowed, and the run is the
/// Orchestrator's own (not a schedule's occurrence). Otherwise the person gets the ask as
/// before.
pub(crate) fn mediating_run(
    tx: &Connection,
    waker: bool,
    work_id: Option<&str>,
) -> Result<Option<WorkflowRow>> {
    let Some(work_id) = work_id.filter(|w| !w.is_empty()) else {
        return Ok(None);
    };
    if !waker || !crate::tutorial::automation_allowed(tx)? {
        return Ok(None);
    }
    let exists = tx
        .query_row(
            "SELECT 1 FROM workflows WHERE workflow_id = ?1",
            [work_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if !exists {
        return Ok(None);
    }
    let wf = crate::engine::load_workflow(tx, work_id)?;
    Ok((crate::orc::orc_run(&wf) && wf.occurrence_id.is_none()).then_some(wf))
}

fn clip(text: &str) -> String {
    tamma_core::redact::sanitize(text, MAX_TEXT)
}

/// Holds `ask` for the Orchestrator and records its wake-up. Returns the wake-up's message
/// id, to dispatch once the transaction commits ([`Workflows::queue_ask_wake`]).
pub(crate) fn hold(tx: &Connection, wf: &WorkflowRow, ask: &Ask<'_>, now: &str) -> Result<String> {
    let what = match (ask.kind, ask.flow) {
        (REQUIREMENTS, _) if ask.stage == "approve" => {
            "its requirements wait for approval".to_owned()
        }
        (REQUIREMENTS, _) => "its requirements questions wait for answers".to_owned(),
        (ESCALATION, flow) => format!("its {flow} run stopped and waits for a decision"),
        (_, flow) => format!(
            "its {flow} run waits for an answer at its {} step",
            ask.stage
        ),
    };
    let reason = ask.reason.map(|r| format!(" ({r})")).unwrap_or_default();
    let mut text = format!(
        "Run {} is not done: {what}{reason}. No card has gone to the person: this question is yours. {}",
        wf.workflow_id,
        clip(ask.question)
    );
    for q in ask.questions.as_array().into_iter().flatten() {
        text.push_str(&format!(
            "\n- question {}: {}",
            q["id"].as_str().unwrap_or_default(),
            clip(q["text"].as_str().unwrap_or_default())
        ));
        let opts: Vec<&str> = q["options"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|o| o.as_str().map(str::trim).filter(|s| !s.is_empty()))
            .collect();
        if !opts.is_empty() {
            text.push_str(&format!(" (suggested answers: {})", opts.join(" | ")));
        }
    }
    if ask.draft_document.is_some_and(|d| !d.trim().is_empty()) {
        text.push_str(
            "\nThe drafted requirements are attached below (and also readable via workflow.status under requirements.document). Review them against the person's request and answers before choosing approve or change.",
        );
    }
    text.push_str(&format!(
        "\nAnswer it yourself with workflow.answer (workflow_id {wf_id}, choice one of [{options}], and assumptions [{{about, chose, keeps_existing, why, ask_id, changes}}] for each choice you make (with an answer or a change, never with approve), with ask_id set to the open question it answers and keeps_existing false when it changes what the system does today, or note with your guidance; answers [{{question_id, answer}}] only for the person's own words, passed on with person_message_id) whenever the request, the run's documents or your own knowledge settle it; the run goes on at once. When answering any detail the person did not specify, never invent extra blocking or rejection rules that narrow an explicit rule or rejection list in the original request. Only when a decision is genuinely the person's (a product choice only they can make), ask them in chat with chat.ask (passing structured questions and suggested options) and pass their answer on with workflow.answer, or give them the card with workflow.ask_person (workflow_id {wf_id}). Never tell the person to answer a card for you.",
        wf_id = wf.workflow_id,
        options = ask.options.join(", ")
    ));
    let draft_document = ask
        .draft_document
        .filter(|d| !d.trim().is_empty())
        .map(|d| {
            const SUFFIX: &str = "…[truncated]";
            let max = crate::requirements::stages::MAX_DOCUMENT_BYTES;
            if d.len() <= max {
                d.to_owned()
            } else {
                let mut cut = max.saturating_sub(SUFFIX.len());
                while cut > 0 && !d.is_char_boundary(cut) {
                    cut -= 1;
                }
                format!("{}{SUFFIX}", &d[..cut])
            }
        });
    let mut context = json!({
        "kind": ask.kind,
        "flow": ask.flow,
        "run_id": ask.run_id,
        "wait_id": ask.wait_id,
        "stage": ask.stage,
        "reason_code": ask.reason,
        "question": clip(ask.question),
        "questions": ask.questions,
        "options": ask.options,
    });
    if let Some(doc) = draft_document {
        context["draft_document"] = json!(doc);
    }
    let message_id = crate::orc::run_wake_with(tx, wf, WAKE_KIND, text, REASON, context, now)?;
    crate::inputs::keep(
        tx,
        SCOPE,
        &key(ask.kind, ask.id),
        &json!({
            "kind": ask.kind,
            "id": ask.id,
            "wait_id": ask.wait_id,
            "workflow_id": wf.workflow_id,
            "project_id": wf.project_id,
            "message_id": message_id,
            "note": ask.note,
            "task": ask.task,
        }),
    )?;
    Ok(message_id)
}

/// The held ask of one step's command: the same run, step and command (its remembered-decision
/// key) is the same question, however often the step tries it.
fn step_command_id(ask: &tamma_providers::turns::HeldCommandAsk) -> String {
    use sha2::{Digest, Sha256};
    let step = ask
        .stage_id
        .as_deref()
        .or(ask.step_id.as_deref())
        .unwrap_or_default();
    let digest = Sha256::digest(format!("{}\n{step}\n{}", ask.workflow_id, ask.key.key));
    format!("sc-{}", &hex::encode(digest)[..24])
}

/// Puts a step's held command to the person in the main chat (`ask`, its command and folder
/// already masked) and tells the Orchestrator, which never answers it. The same step asking
/// for the same command again (a retry, or after a restart) finds the question already there:
/// the waiting call is bound to it, and nothing is asked twice. Returns the wake-up's message
/// id when a new question went out, to dispatch once the transaction commits.
pub(crate) fn hold_step_command(
    tx: &Connection,
    wf: &WorkflowRow,
    ask: &tamma_providers::turns::HeldCommandAsk,
    now: &str,
) -> Result<Option<String>> {
    let id = step_command_id(ask);
    let k = key(STEP_COMMAND, &id);
    if let Some(mut e) = crate::inputs::kept(tx, SCOPE, &k)? {
        if step_command_current(tx, &e)? {
            e["turn_id"] = json!(ask.turn_id);
            e["request_id"] = json!(ask.request_id);
            crate::inputs::keep(tx, SCOPE, &k, &e)?;
            return Ok(None);
        }
        // Its step moved on and came back: a new question.
        settled(tx, STEP_COMMAND, &id)?;
    }
    let command = clip(&ask.command);
    let folder = if ask.folder.is_empty() {
        String::new()
    } else {
        format!(" (in {})", clip(&ask.folder))
    };
    let question = format!(
        "A step of run {} needs to run a command that Tamma's rules do not clear:\n`{command}`{folder}\nAllow it? Your answer is remembered for exactly this command in this project, and the step goes on at once. Reply \"allow\" or \"don't allow\".",
        wf.workflow_id
    );
    let shown = crate::orc::record_message(
        tx,
        &crate::orc::OrcMessage {
            channel: "chat",
            direction: "outbound",
            project_id: &wf.project_id,
            kind: STEP_COMMAND,
            body: json!({"text": question, "workflow_id": wf.workflow_id, "ask_id": id}),
            correlation_id: None,
            causation_id: None,
        },
        now,
    )?;
    ev(
        "ORC.MESSAGE.APPENDED",
        json!({"projectId": wf.project_id, "text": question, "author": "orc", "messageId": shown,
            "kind": STEP_COMMAND, "workflowId": wf.workflow_id}),
    )
    .tag("projectId", &wf.project_id)
    .tag("workflowId", &wf.workflow_id)
    .emit(tx)?;
    record_wait_shown(tx, STEP_COMMAND, &id, &id, &wf.project_id, &shown, None)?;
    let text = format!(
        "Run {wf_id} is not done: one of its steps waits on a command only the person may allow, and the question is already in the main chat:\n`{command}`{folder}\nOnly the person may allow it: never allow it yourself, and never tell them to answer a card. When the person replies to it, pass their reply on with workflow.answer (workflow_id {wf_id}, choice allow or deny, person_message_id the message id of their reply). Their answer is remembered for exactly this command. You may refuse it yourself, if it is outside what the run should do (choice deny, without person_message_id): the step is told, nothing is remembered, and the question stays with the person.",
        wf_id = wf.workflow_id
    );
    let context = json!({
        "kind": STEP_COMMAND,
        "workflow_id": wf.workflow_id,
        "ask_id": id,
        "command": command,
        "folder": ask.folder,
        "options": ["allow", "deny"],
        "orchestrator_may": ["deny"],
    });
    let message_id =
        crate::orc::run_wake_with(tx, wf, WAKE_KIND, text, STEP_COMMAND_REASON, context, now)?;
    crate::inputs::keep(
        tx,
        SCOPE,
        &k,
        &json!({
            "kind": STEP_COMMAND,
            "id": id,
            "wait_id": id,
            "workflow_id": wf.workflow_id,
            "project_id": wf.project_id,
            "message_id": message_id,
            "awaiting_chat": true,
            "turn_id": ask.turn_id,
            "request_id": ask.request_id,
            "stage_id": ask.stage_id,
            "step_id": ask.step_id,
            "stage_index": wf.stage_index,
            "key": ask.key,
            "command": command,
            "folder": ask.folder,
        }),
    )?;
    Ok(Some(message_id))
}

/// Whether the step that held the command `e` still waits for it: its run is open and has not
/// gone on to another stage since.
fn step_command_current(conn: &Connection, e: &Value) -> Result<bool> {
    let workflow_id = e["workflow_id"].as_str().unwrap_or_default();
    let Some((status, stage_index)) = conn
        .query_row(
            "SELECT status, stage_index FROM workflows WHERE workflow_id = ?1",
            [workflow_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()?
    else {
        return Ok(false);
    };
    Ok(
        matches!(status.as_str(), "running" | "waiting" | "escalated")
            && e["stage_index"].as_i64() == Some(stage_index),
    )
}

/// The held step command of `workflow_id` (`ask_id` picks among several), if one waits.
fn step_command_of(
    conn: &Connection,
    workflow_id: &str,
    ask_id: Option<&str>,
) -> Result<Option<String>> {
    Ok(held_where(conn, "workflow_id", workflow_id)?
        .into_iter()
        .filter(|(_, e)| e["kind"] == STEP_COMMAND)
        .filter_map(|(_, e)| e["id"].as_str().map(str::to_owned))
        .find(|id| ask_id.is_none_or(|a| a == id.as_str())))
}

/// Whether the wait `wait_id` of `(kind, id)` is held for the Orchestrator.
pub(crate) fn held(conn: &Connection, kind: &str, id: &str, wait_id: &str) -> Result<bool> {
    Ok(crate::inputs::kept(conn, SCOPE, &key(kind, id))?
        .is_some_and(|e| e["wait_id"].as_str() == Some(wait_id)))
}

/// Whether the wait `wait_id` of `(kind, id)` is currently shown to the person (either not held
/// for the Orchestrator, or held while the Orchestrator awaits their reply in chat).
pub(crate) fn awaiting_person(
    conn: &Connection,
    kind: &str,
    id: &str,
    wait_id: &str,
) -> Result<bool> {
    Ok(match crate::inputs::kept(conn, SCOPE, &key(kind, id))? {
        Some(e) if e["wait_id"].as_str() == Some(wait_id) => e["awaiting_chat"] == true,
        _ => true,
    })
}

/// One question of a run, as [`with_person`] names it.
pub(crate) fn wait_key(kind: &str, id: &str, wait_id: &str) -> String {
    format!("{kind}:{id}/{wait_id}")
}

/// Whether the wait `wait_id` of `(kind, id)` has been put to the person: on its card, or by
/// the Orchestrator in chat (as soon as its question is there, before the turn that asked ends).
fn put_to_person(conn: &Connection, kind: &str, id: &str, wait_id: &str) -> Result<bool> {
    let held = crate::inputs::kept(conn, SCOPE, &key(kind, id))?
        .filter(|e| e["wait_id"].as_str() == Some(wait_id));
    let Some(held) = held else { return Ok(true) };
    Ok(held["awaiting_chat"] == true
        || conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM orc_messages
             WHERE causation_id = ?1 AND kind = 'orc' AND json_extract(body, '$.asks') = 1)",
            [held["message_id"].as_str()],
            |r| r.get(0),
        )?)
}

/// Every question of `project`'s runs that is the person's to answer now, as [`wait_key`]s:
/// what a message written now can answer, and one written before cannot.
pub(crate) fn with_person(conn: &Connection, project: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT '{DEVRUN}', run_id, json_extract(wait, '$.wait_id') FROM dev_runs
         WHERE project_id = ?1 AND status = 'active' AND phase = 'human' AND wait IS NOT NULL
         UNION ALL
         SELECT '{REQUIREMENTS}', run_id, json_extract(wait, '$.wait_id') FROM requirements_runs
         WHERE project_id = ?1 AND status = 'active' AND phase = 'human' AND wait IS NOT NULL
         UNION ALL
         SELECT '{ESCALATION}', bookmark_id, bookmark_id FROM bookmarks
         JOIN workflows USING (workflow_id)
         WHERE workflows.project_id = ?1 AND closed_at IS NULL"
    ))?;
    let open = stmt
        .query_map([project], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = Vec::new();
    for (kind, id, wait_id) in open {
        if put_to_person(conn, &kind, &id, &wait_id)? {
            out.push(wait_key(&kind, &id, &wait_id));
        }
    }
    // A step's held command is in the main chat from the start, while its step waits.
    for (_, e) in held_where(conn, "project_id", project)? {
        if e["kind"] == STEP_COMMAND && step_command_current(conn, &e)? {
            let id = e["id"].as_str().unwrap_or_default();
            out.push(wait_key(STEP_COMMAND, id, id));
        }
    }
    Ok(out)
}

/// Whether the question `wf` stopped with was the person's to answer when they wrote.
pub(crate) fn saw_stop(written: &super::queue::Written, wf: &WorkflowRow) -> bool {
    wf.escalation
        .as_ref()
        .and_then(|e| e["user_escalation_bookmark"].as_str())
        .is_some_and(|b| written.waits.contains(&wait_key(ESCALATION, b, b)))
}

/// Refuses an answer given on a turn for a message the person wrote (`written`) before the
/// question was put to them: those words do not answer it, and the question is theirs now. One
/// nobody has put to them yet is the Orchestrator's to answer by itself, whatever message its
/// turn reads.
fn written_before(
    conn: &Connection,
    project: &str,
    written: &super::queue::Written,
    (kind, id, wait_id): (&str, &str, &str),
) -> Result<()> {
    if !put_to_person(conn, kind, id, wait_id)? {
        return Ok(());
    }
    // One still held was asked in chat, maybe more than once: the last time counts.
    let asked_again = || -> Result<bool> {
        Ok(held(conn, kind, id, wait_id)?
            && conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM orc_messages
                 WHERE project_id = ?1 AND channel = 'chat' AND kind = 'orc' AND seq > ?2
                   AND json_extract(body, '$.asks') = 1)",
                params![project, written.seen_seq],
                |r| r.get(0),
            )?)
    };
    if written.waits.contains(&wait_key(kind, id, wait_id)) && !asked_again()? {
        return Ok(());
    }
    Err(WorkflowError::invalid(WRITTEN_BEFORE))
}

/// Why words written before a question was put to the person do not answer it.
const WRITTEN_BEFORE: &str = "The person wrote this message before that question was put to them, so it is no answer to it. The question stays theirs: say so, and leave it to them.";

/// Refuses `workflow.resume` of a run `wf` that stopped with the person's question (its
/// not-done card) on a turn for words written (`written`) before it stopped: resuming takes the
/// card as answered, as the "Address …" shortcut does, and only words written with it in view
/// may. `wf` is read in the transaction that would release it.
pub(crate) fn resume_after_stop(
    wf: &WorkflowRow,
    written: Option<&super::queue::Written>,
) -> Result<()> {
    let Some(written) = written else {
        return Ok(());
    };
    // Exactly the card `done_gates::release` would take as answered: a not-done card of a run
    // stopped for the person, not one held for the Orchestrator.
    let card = wf.escalation.as_ref().is_some_and(|e| {
        e["code"] == crate::done_gates::NOT_DONE && e["user_escalation_bookmark"].is_string()
    });
    if wf.status == "escalated"
        && card
        && !crate::done_gates::held_for_orchestrator(wf)
        && !saw_stop(written, wf)
    {
        return Err(WorkflowError::invalid(WRITTEN_BEFORE));
    }
    Ok(())
}

/// Formats a wait's main-chat note so the person sees the question text, structured questions,
/// suggested options, and available choices right away (not only a generic headline).
/// `include_question_body` can be set `false` for waits whose `wait.question` holds raw shell
/// output or diff text that stays on the card rather than in `ORC.MESSAGE.APPENDED`.
pub(crate) fn format_wait_chat_note(
    headline: &str,
    wait: &crate::requirements::ReqWait,
    include_question_body: bool,
) -> String {
    let mut out = headline.trim().to_owned();
    if include_question_body {
        if !wait.questions.is_empty() {
            for q in &wait.questions {
                let text = tamma_core::redact::sanitize_history_text(&q.text, MAX_TEXT);
                if text.trim().is_empty() {
                    continue;
                }
                out.push_str(&format!("\n- {}: {}", q.id, text.trim()));
                let opts: Vec<String> = q
                    .options
                    .iter()
                    .map(|o| tamma_core::redact::sanitize_history_text(o, 200))
                    .map(|o| o.trim().to_owned())
                    .filter(|o| !o.is_empty())
                    .collect();
                if !opts.is_empty() {
                    out.push_str(&format!(" ({})", opts.join(" | ")));
                }
            }
        } else {
            let q_text = tamma_core::redact::sanitize_history_text(&wait.question, MAX_TEXT);
            let trimmed = q_text.trim();
            if !trimmed.is_empty() && !out.contains(trimmed) {
                out.push_str(&format!("\n{trimmed}"));
            }
        }
    }
    if !wait.options.is_empty() {
        let choices: Vec<String> = wait
            .options
            .iter()
            .map(|o| {
                let label = o.label.trim();
                if label.is_empty() || label.eq_ignore_ascii_case(&o.id) {
                    o.id.clone()
                } else {
                    format!("{label} ({})", o.id)
                }
            })
            .collect();
        out.push_str(&format!("\nChoices: {}", choices.join(", ")));
    }
    out
}

/// Records the `orc_messages` sequence at which `(kind, id, wait_id)` (and, for hash-bound
/// approvals, its exact `document_sha256` / approval key) became visibly shown in `project_id`'s
/// main chat (`shown_message_id`). Never fabricates a shown record when no message was posted.
pub(crate) fn record_wait_shown(
    tx: &Connection,
    kind: &str,
    id: &str,
    wait_id: &str,
    project_id: &str,
    shown_message_id: &str,
    document_sha256: Option<&str>,
) -> Result<()> {
    let Some(shown_seq): Option<i64> = tx
        .query_row(
            "SELECT seq FROM orc_messages WHERE message_id = ?1 AND project_id = ?2",
            params![shown_message_id, project_id],
            |r| r.get(0),
        )
        .optional()?
    else {
        return Ok(());
    };
    let mut entry = json!({
        "wait_id": wait_id,
        "project_id": project_id,
        "shown_message_id": shown_message_id,
        "shown_seq": shown_seq,
    });
    if let Some(sha) = document_sha256.filter(|s| !s.is_empty()) {
        entry["document_sha256"] = json!(sha);
    }
    crate::inputs::keep(tx, SHOWN_SCOPE, &key(kind, id), &entry)
}

/// What kind of wait decision a forwarded person chat message is being used to authorize.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PersonReplyIntent {
    /// Answering clarifying questions or providing requested changes/guidance.
    Answer,
    /// Approving a hash-bound requirements document (`requirements` `approve`).
    RequirementsApprove,
    /// Approving a hash-bound deferred issue filing (`devruns` `file_issue` `approve`).
    FileIssueApprove,
    /// Declining a deferred issue filing (`devruns` `file_issue` `skip`).
    FileIssueSkip,
    /// Stopping/cancelling an open run (`devruns` `abort`).
    StopRun,
    /// Retrying after a person-only stop (`shell::CANNOT_RUN_COMMANDS` / `base_verification_unavailable`).
    RetryRun,
    /// Allowing a step's held command ([`STEP_COMMAND`]).
    AllowCommand,
    /// Refusing a step's held command ([`STEP_COMMAND`]).
    RefuseCommand,
}

impl PersonReplyIntent {
    /// Whether this intent authorizes a discrete decision (approval/stop/retry/skip) that must
    /// match an unambiguous, action-specific phrase and cannot be guessed when multiple waits
    /// are open concurrently in the same project.
    fn requires_unambiguous_decision(self) -> bool {
        !matches!(self, PersonReplyIntent::Answer)
    }
}

fn normalize_chat_phrase(text: &str) -> String {
    text.trim()
        .trim_end_matches(['.', '!', '،', ','])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Pure courtesies / greetings that never answer a question or authorize any action.
fn is_pure_courtesy_or_greeting(norm: &str) -> bool {
    const NON_ANSWERS: &[&str] = &[
        "ok",
        "okay",
        "ok thanks",
        "ok, thanks",
        "okay thanks",
        "okay, thanks",
        "thanks",
        "thank you",
        "thx",
        "got it",
        "noted",
        "cool",
        "nice",
        "great",
        "cheers",
        "hello",
        "hi",
        "hey",
        "مرحبا",
        "شكرا",
        "شكراً",
    ];
    NON_ANSWERS.contains(&norm)
}

/// Exact allowlisted approval phrases plus unambiguous leading approval clauses followed by
/// open-point answers (e.g. `"Approve with both choices: …"` or `"Approve: use UTC"`).
/// Still fails closed on negations, competing proposals, questions, and cross-action phrasing.
fn matches_requirements_approve(norm: &str) -> bool {
    const EXACT: &[&str] = &[
        "approve",
        "approved",
        "i approve",
        "approve it",
        "approve them",
        "approve this",
        "approve the requirements",
        "approve these requirements",
        "approve the plan",
        "yes approve",
        "yes, approve",
        "yes approve it",
        "yes, approve it",
        "yes approve them",
        "yes, approve them",
        "yes approve these requirements",
        "yes, approve these requirements",
        "yes approve the requirements",
        "yes, approve the requirements",
        "yes, go ahead",
        "yes go ahead",
        "go ahead and approve",
        "looks good",
        "looks good to me",
        "lgtm",
        "ship it",
        "agreed",
        "موافق",
        "أوافق",
        "اعتمد",
    ];
    if EXACT.contains(&norm) {
        return true;
    }
    const DISQUALIFIERS: &[&str] = &[
        "don't approve",
        "dont approve",
        "do not approve",
        "not approve",
        "never approve",
        "not these",
        "not this",
        "not the requirements",
        "not the plan",
        "don't accept",
        "dont accept",
        "do not accept",
        "other proposal",
        "different proposal",
        "wrong proposal",
        "other plan",
        "different plan",
        "wrong plan",
        "another plan",
        "another proposal",
        "other requirements",
        "different requirements",
        "previous plan",
        "previous draft",
        "earlier plan",
        "earlier draft",
        "old plan",
        "old draft",
        "other draft",
        "other version",
        "file it",
        "stop the run",
        "stop this run",
        "hold off",
    ];
    if DISQUALIFIERS.iter().any(|d| norm.contains(d)) {
        return false;
    }
    const CLAUSE_PREFIXES: &[&str] = &[
        "approve with ",
        "approved with ",
        "i approve with ",
        "yes, approve with ",
        "yes approve with ",
        "approve:",
        "approved:",
        "i approve:",
        "yes, approve:",
        "yes approve:",
        "approve —",
        "approve –",
        "approve -",
        "approved —",
        "approved –",
        "approved -",
        "yes, approve —",
        "yes, approve –",
        "yes, approve -",
        "approve;",
        "approved;",
        "approve. ",
        "approved. ",
        "approve these requirements:",
        "approve the requirements:",
        "yes, approve these requirements:",
        "yes, approve the requirements:",
        "موافق:",
        "أوافق:",
        "اعتمد:",
    ];
    const BLOCKED_SUFFIX_WORDS: &[&str] = &[
        "instead", "wait", "waiting", "hold", "holding", "however", "except", "unless", "but",
        "pr", "pull", "issue", "issues", "ticket", "tickets", "file", "filing", "filed",
    ];
    const BLOCKED_SUFFIX_PREFIXES: &[&str] = &[
        "merg", "deploy", "publish", "push", "rotat", "releas", "rollback", "abort", "cancel",
        "reject", "skip", "reservat", "delet",
    ];
    CLAUSE_PREFIXES.iter().any(|p| {
        norm.strip_prefix(p).is_some_and(|rest| {
            let rest = rest.trim();
            if rest.is_empty()
                || rest.starts_with("the other ")
                || rest.starts_with("other ")
                || rest.starts_with("another ")
            {
                return false;
            }
            let words: Vec<&str> = rest
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| !w.is_empty())
                .collect();
            !words.iter().any(|w| {
                BLOCKED_SUFFIX_WORDS.contains(w)
                    || BLOCKED_SUFFIX_PREFIXES
                        .iter()
                        .any(|pref| w.starts_with(pref))
            })
        })
    })
}

/// Strict, action-specific intent check on a person's chat message. Rejects unrelated remarks
/// ("ok, thanks", greetings, questions, new requests, negations) and cross-action phrasing
/// (e.g. "file the issue" never approves requirements; "I never approved this" or "I approve
/// the other proposal" never matches exact allowlisted phrases).
fn matches_person_reply_intent(text: &str, intent: PersonReplyIntent) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || crate::intake::parse_work_request(trimmed).is_some() {
        return false;
    }
    let norm = normalize_chat_phrase(trimmed);
    if is_pure_courtesy_or_greeting(&norm) {
        return false;
    }
    if intent == PersonReplyIntent::Answer {
        return true;
    }
    if trimmed.contains('?') || trimmed.contains('؟') {
        return false;
    }
    match intent {
        PersonReplyIntent::Answer => true,
        PersonReplyIntent::RequirementsApprove => matches_requirements_approve(&norm),
        PersonReplyIntent::FileIssueApprove => matches!(
            norm.as_str(),
            "file it"
                | "file the issue"
                | "yes, file it"
                | "yes file it"
                | "yes, file the issue"
                | "yes file the issue"
                | "go ahead and file it"
                | "go ahead and file the issue"
                | "approve filing"
                | "approve the issue"
                | "approve"
                | "approved"
                | "i approve"
                | "موافق"
                | "أوافق"
                | "اعتمد"
        ),
        PersonReplyIntent::FileIssueSkip => matches!(
            norm.as_str(),
            "skip"
                | "skip it"
                | "skip filing"
                | "don't file it"
                | "dont file it"
                | "do not file it"
                | "don't file the issue"
                | "do not file the issue"
                | "no, don't file it"
                | "no, skip"
                | "تخطي"
        ),
        PersonReplyIntent::StopRun => matches!(
            norm.as_str(),
            "stop"
                | "stop it"
                | "stop the run"
                | "stop this run"
                | "stop this run for now"
                | "abort"
                | "abort it"
                | "abort the run"
                | "cancel"
                | "cancel it"
                | "cancel the run"
                | "cancel this run"
                | "yes, stop"
                | "yes stop"
                | "yes, stop it"
                | "yes, cancel"
                | "yes cancel"
                | "توقف"
                | "أوقف"
                | "إلغاء"
        ),
        PersonReplyIntent::RetryRun => matches!(
            norm.as_str(),
            "retry"
                | "retry it"
                | "try again"
                | "yes, retry"
                | "yes retry"
                | "yes, try again"
                | "yes try again"
                | "fixed, try again"
                | "fixed, retry"
                | "i fixed it, try again"
                | "أعد المحاولة"
        ),
        PersonReplyIntent::AllowCommand => matches!(
            norm.as_str(),
            "allow"
                | "allow it"
                | "allow this"
                | "allow the command"
                | "yes"
                | "yes, allow"
                | "yes allow"
                | "yes, allow it"
                | "yes allow it"
                | "yes, run it"
                | "yes run it"
                | "run it"
                | "go ahead and run it"
                | "approve"
                | "approved"
                | "i approve"
                | "موافق"
                | "اسمح"
        ),
        PersonReplyIntent::RefuseCommand => matches!(
            norm.as_str(),
            "deny"
                | "refuse"
                | "no"
                | "don't allow"
                | "dont allow"
                | "do not allow"
                | "don't allow it"
                | "do not allow it"
                | "don't run it"
                | "dont run it"
                | "do not run it"
                | "no, don't run it"
                | "no, don't allow it"
                | "لا"
                | "ارفض"
        ),
    }
}

/// Marks a person's inbound chat message as consumed when applied through direct
/// `requirements_chat` or `route_held_answer`, so the same chat message cannot be reused on a
/// concurrent wait via `workflow.answer`.
pub(crate) fn consume_person_message_if_chat(
    tx: &Connection,
    kind: &str,
    id: &str,
    wait_id: &str,
    choice: &str,
    project_id: &str,
    message_id: &str,
) -> Result<()> {
    let found: Option<(String, String, String, String, String)> = tx
        .query_row(
            "SELECT project_id, channel, direction, kind, body
             FROM orc_messages WHERE message_id = ?1",
            [message_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((msg_project, channel, direction, msg_kind, body_raw)) = found else {
        return Ok(());
    };
    let body: Value = serde_json::from_str(&body_raw).unwrap_or(Value::Null);
    if msg_project != project_id
        || channel != "chat"
        || direction != "inbound"
        || msg_kind != "user"
        || body["person"] != true
    {
        return Ok(());
    }
    if crate::inputs::kept(tx, USED_PERSON_REPLY_SCOPE, message_id)?.is_some() {
        return Err(WorkflowError::invalid(
            "That chat message was already used to answer a question.",
        ));
    }
    let exact_words = body["text"].as_str().unwrap_or_default();
    crate::inputs::keep(
        tx,
        USED_PERSON_REPLY_SCOPE,
        message_id,
        &json!({
            "kind": kind,
            "id": id,
            "wait_id": wait_id,
            "choice": choice,
            "project_id": project_id,
            "message_id": message_id,
            "person_words": exact_words,
        }),
    )
}

/// Atomically verifies inside the answer transaction that `message_id` is a real inbound
/// person chat message in `project_id` written strictly after `(kind, id, wait_id)` was
/// visibly shown in main chat (and, when `required_document_sha256` is `Some`, that exact
/// version), satisfies `intent`, is unambiguous when multiple waits are open, and has not
/// already been consumed by any route. Persists an independent local audit record with the
/// unmodified exact words and returns a sanitized outward projection for the tool receipt.
#[allow(clippy::too_many_arguments)]
pub(crate) fn verify_and_consume_person_reply(
    tx: &Connection,
    kind: &str,
    id: &str,
    wait_id: &str,
    choice: &str,
    project_id: &str,
    message_id: &str,
    intent: PersonReplyIntent,
    required_document_sha256: Option<&str>,
) -> Result<PersonReply> {
    let msg_id = message_id.trim();
    if msg_id.is_empty() {
        return Err(WorkflowError::invalid(
            "person_message_id must name a real chat message from the person.",
        ));
    }
    let found: Option<(i64, String, String, String, String, String)> = tx
        .query_row(
            "SELECT seq, project_id, channel, direction, kind, body
             FROM orc_messages WHERE message_id = ?1",
            [msg_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?;
    let Some((msg_seq, msg_project, channel, direction, msg_kind, body_raw)) = found else {
        return Err(WorkflowError::invalid(
            "person_message_id does not match any chat message. Only a real reply from the person in this project's chat can be recorded as their answer.",
        ));
    };
    let body: Value = serde_json::from_str(&body_raw).unwrap_or(Value::Null);
    if msg_project != project_id
        || channel != "chat"
        || direction != "inbound"
        || msg_kind != "user"
        || body["person"] != true
    {
        return Err(WorkflowError::invalid(
            "person_message_id must refer to an inbound chat message from the person in this project.",
        ));
    }
    let person_text = body["text"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            WorkflowError::invalid(
                "That chat message has no text from the person, so it cannot answer this question.",
            )
        })?;
    let Some(shown) = crate::inputs::kept(tx, SHOWN_SCOPE, &key(kind, id))?
        .filter(|e| e["wait_id"].as_str() == Some(wait_id))
    else {
        return Err(WorkflowError::invalid(
            "This question has not been shown to the person in main chat yet, so a chat message cannot answer it for them.",
        ));
    };
    let shown_seq = shown["shown_seq"].as_i64().unwrap_or(i64::MAX);
    let seen_seq = body["seen_seq"].as_i64();
    let after_shown = msg_seq > shown_seq && seen_seq.is_none_or(|s| s >= shown_seq);
    if !after_shown {
        return Err(WorkflowError::invalid(
            "That chat message was sent before this question (or this version) was shown to the person, so it cannot answer it.",
        ));
    }
    if let Some(expected_sha) = required_document_sha256 {
        let shown_sha = shown["document_sha256"].as_str();
        if expected_sha.is_empty() || shown_sha != Some(expected_sha) {
            return Err(WorkflowError::invalid(
                "That chat message does not approve the current version. Show the current version to the person and wait for a fresh reply.",
            ));
        }
    }
    if intent.requires_unambiguous_decision() {
        let target_key = wait_key(kind, id, wait_id);
        // Check ambiguity BOTH at message creation time (`seen_waits`, which captures every wait
        // visible to the person when they wrote — including held questions already asked in chat
        // and any sibling wait that may have closed before consumption) AND at consumption time
        // (`with_person`).
        let created_waits = body["seen_waits"].as_array().ok_or_else(|| {
            WorkflowError::invalid(
                "Cannot verify which open question this chat message answered. Ask the person to confirm on the card directly.",
            )
        })?;
        let created_unambiguous = body["seen_waits_ambiguous"] != true
            && created_waits.len() == 1
            && created_waits[0].as_str() == Some(target_key.as_str());
        let current_waits = with_person(tx, project_id)?;
        let current_unambiguous =
            current_waits.len() == 1 && current_waits[0].as_str() == target_key.as_str();
        if !created_unambiguous || !current_unambiguous {
            return Err(WorkflowError::invalid(
                "More than one question or approval was open in this project when the person wrote (or is open now), so a chat message cannot unambiguously authorize this decision. Ask the person to confirm on the card directly.",
            ));
        }
    }
    if !matches_person_reply_intent(person_text, intent) {
        return Err(WorkflowError::invalid(
            "That chat message does not clearly authorize or answer this decision. Ask the person again instead of citing an unrelated, negative, or ambiguous message.",
        ));
    }
    if crate::inputs::kept(tx, USED_PERSON_REPLY_SCOPE, msg_id)?.is_some() {
        return Err(WorkflowError::invalid(
            "That chat message was already used to answer a question.",
        ));
    }
    // Preserve the person's exact unmodified words in the local audit record alongside the
    // decision, and return a separately sanitized projection for the outward tool receipt.
    crate::inputs::keep(
        tx,
        USED_PERSON_REPLY_SCOPE,
        msg_id,
        &json!({
            "kind": kind,
            "id": id,
            "wait_id": wait_id,
            "choice": choice,
            "project_id": project_id,
            "message_id": msg_id,
            "person_words": person_text,
        }),
    )?;
    Ok(PersonReply {
        words: person_text.to_owned(),
        receipt: tamma_core::redact::sanitize_history_text(person_text, MAX_TEXT),
    })
}

/// A person's chat message verified to answer a wait ([`verify_and_consume_person_reply`]).
pub(crate) struct PersonReply {
    /// Their exact words, as recorded: compared and kept on this computer.
    pub words: String,
    /// The sanitized, clipped copy for the outward tool receipt.
    pub receipt: String,
}

/// Open requirements and devrun questions of `workflow_id` that are already with the person
/// (not held for the Orchestrator). Used by `workflow.ask_person` so it says the question is
/// already with the person and names it instead of returning an error that loops back to
/// `workflow.answer`.
pub(crate) fn open_person_questions(conn: &Connection, workflow_id: &str) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    let mut stmt = conn.prepare(
        "SELECT run_id FROM requirements_runs WHERE work_workflow_id = ?1 AND status = 'active'
         ORDER BY updated_at_ms DESC",
    )?;
    let req_runs = stmt
        .query_map([workflow_id], |r| r.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for id in req_runs {
        let row = crate::requirements::store::load(conn, &id)?;
        let Some(wait) = row
            .wait
            .as_ref()
            .filter(|_| row.phase == crate::requirements::store::phase::HUMAN)
        else {
            continue;
        };
        if held(conn, REQUIREMENTS, &id, &wait.wait_id)? {
            continue;
        }
        let questions: Vec<Value> = wait
            .questions
            .iter()
            .map(|q| json!({"id": q.id, "text": clip(&q.text), "options": q.options}))
            .collect();
        let choices: Vec<String> = wait.options.iter().map(|o| o.id.clone()).collect();
        out.push(json!({
            "kind": REQUIREMENTS,
            "run_id": id,
            "wait_id": wait.wait_id,
            "stage": row.stage,
            "question": clip(&wait.question),
            "questions": questions,
            "choices": choices,
        }));
    }
    let mut stmt = conn.prepare(
        "SELECT run_id FROM dev_runs WHERE work_workflow_id = ?1 AND status = 'active'
         ORDER BY updated_at_ms DESC",
    )?;
    let dev_runs = stmt
        .query_map([workflow_id], |r| r.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for id in dev_runs {
        let row = crate::devruns::store::load(conn, &id)?;
        let Some(wait) = row.wait.as_ref().filter(|_| {
            row.phase == crate::requirements::store::phase::HUMAN && row.waiting_for == "human"
        }) else {
            continue;
        };
        if held(conn, DEVRUN, &id, &wait.wait_id)? {
            continue;
        }
        let questions: Vec<Value> = wait
            .questions
            .iter()
            .map(|q| json!({"id": q.id, "text": clip(&q.text), "options": q.options}))
            .collect();
        let choices: Vec<String> = wait.options.iter().map(|o| o.id.clone()).collect();
        out.push(json!({
            "kind": DEVRUN,
            "run_id": id,
            "wait_id": wait.wait_id,
            "stage": row.stage,
            "reason_code": wait.reason_code,
            "question": clip(&wait.question),
            "questions": questions,
            "choices": choices,
        }));
    }
    Ok(out)
}

/// Drops the hold on `(kind, id)`: it was answered.
pub(crate) fn settled(conn: &Connection, kind: &str, id: &str) -> Result<()> {
    let k = key(kind, id);
    crate::inputs::forget(conn, SCOPE, &k)?;
    crate::inputs::forget(conn, SHOWN_SCOPE, &k)
}

/// The held asks whose `field` is `value`.
fn held_where(conn: &Connection, field: &str, value: &str) -> Result<Vec<(String, Value)>> {
    Ok(crate::inputs::kept_all(conn, SCOPE)?
        .into_iter()
        .filter(|(_, e)| e[field].as_str() == Some(value))
        .collect())
}

/// Refuses an answer the person's policy does not hand to automation: anything but an
/// automated decision for `action_key` (a dial below its level, a document set to be accepted
/// by a person, a raised level, an action set to always ask them, or one turned off).
pub(crate) fn person_only(conn: &Connection, action_key: &str) -> Result<()> {
    let r = crate::policy::decide(conn, action_key)?;
    if r.always_escalate || r.decision != crate::governance::Decision::Automated {
        return Err(WorkflowError::invalid(
            "Only the person can decide this: their settings keep it for them. Give them the question with workflow.ask_person.",
        ));
    }
    Ok(())
}

/// What `workflow.answer` answers.
enum Target {
    Devrun(String, String),
    Requirements(String, String),
    Escalation(String),
}

impl Target {
    /// Its kind, id and wait, as [`held`] takes them.
    fn wait(&self) -> (&str, &str, &str) {
        match self {
            Target::Devrun(id, wait) => (DEVRUN, id, wait),
            Target::Requirements(id, wait) => (REQUIREMENTS, id, wait),
            Target::Escalation(bookmark) => (ESCALATION, bookmark, bookmark),
        }
    }
}

fn parse_person_message_id(args: &Value) -> Result<Option<String>> {
    let raw = match (args.get("person_message_id"), args.get("message_id")) {
        (Some(v), _) if !v.is_null() => Some(v),
        (_, Some(v)) if !v.is_null() => Some(v),
        _ => None,
    };
    let Some(v) = raw else {
        return Ok(None);
    };
    let s = v
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            WorkflowError::invalid(
                "person_message_id must be a non-empty string naming the person's chat message.",
            )
        })?;
    Ok(Some(s.to_owned()))
}

/// The one ask of `workflow_id` the Orchestrator may answer (`run_id` picks among several):
/// a coding or debugging run's wait (not a hand-off to debugging, which answers itself), a
/// requirements wait, or the card of a coding or debugging run that stopped, held for it or
/// already shown to the person. Nothing else: no governance change, peer message, not-done
/// confirmation or `always_escalate` gate is ever found here.
fn target(
    conn: &Connection,
    workflow_id: &str,
    run_id: Option<&str>,
    allow_shell_stop: bool,
) -> Result<Option<Target>> {
    let picks = |id: &str| run_id.is_none_or(|r| r == id);
    let mut stmt = conn.prepare(
        "SELECT run_id FROM dev_runs WHERE work_workflow_id = ?1 AND status = 'active'
         ORDER BY updated_at_ms DESC",
    )?;
    let runs = stmt
        .query_map([workflow_id], |r| r.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for id in runs.iter().filter(|id| picks(id)) {
        let row = crate::devruns::store::load(conn, id)?;
        // A broken agent shell is the person's to check before trying again (only answerable
        // via a verified person chat reply or the card).
        if let Some(wait) = row.wait.as_ref().filter(|w| {
            row.phase == crate::requirements::store::phase::HUMAN
                && row.waiting_for == "human"
                && (allow_shell_stop
                    || w.reason_code.as_deref() != Some(crate::devruns::shell::CANNOT_RUN_COMMANDS))
        }) {
            return Ok(Some(Target::Devrun(id.clone(), wait.wait_id.clone())));
        }
    }
    let mut stmt = conn.prepare(
        "SELECT run_id FROM requirements_runs WHERE work_workflow_id = ?1 AND status = 'active'
         ORDER BY updated_at_ms DESC",
    )?;
    let runs = stmt
        .query_map([workflow_id], |r| r.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for id in runs.iter().filter(|id| picks(id)) {
        let row = crate::requirements::store::load(conn, id)?;
        if let Some(wait) = row
            .wait
            .as_ref()
            .filter(|_| row.phase == crate::requirements::store::phase::HUMAN)
        {
            return Ok(Some(Target::Requirements(id.clone(), wait.wait_id.clone())));
        }
    }
    let mut stmt = conn.prepare(
        "SELECT bookmark_id, json_extract(request, '$.devrun_id') FROM bookmarks
         WHERE workflow_id = ?1 AND gate = 'escalation' AND closed_at IS NULL
           AND json_extract(request, '$.devrun_id') IS NOT NULL
         ORDER BY opened_at DESC",
    )?;
    let open = stmt
        .query_map([workflow_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for (bookmark, devrun) in open {
        if !picks(&devrun) && !picks(&bookmark) {
            continue;
        }
        match crate::tasks::task_for_bookmark(conn, &bookmark)? {
            None => return Ok(Some(Target::Escalation(bookmark))),
            Some(t) if t.kind == "escalation" && t.severity == "normal" && t.state == "pending" => {
                return Ok(Some(Target::Escalation(bookmark)))
            }
            Some(_) => {}
        }
    }
    Ok(None)
}

impl Workflows {
    /// Whether a host that wakes the Orchestrator is installed.
    pub(crate) fn has_waker(&self) -> bool {
        crate::service::lock(&self.waker).is_some()
    }

    /// Queues a held ask's wake-up for [`Self::flush_ask_wakes`].
    pub(crate) fn queue_ask_wake(&self, project_id: &str, message_id: &str) {
        crate::service::lock(&self.ask_wakes).push((project_id.to_owned(), message_id.to_owned()));
    }

    /// Dispatches the queued wake-ups (their transactions have committed).
    pub(crate) fn flush_ask_wakes(&self) {
        let wakes = std::mem::take(&mut *crate::service::lock(&self.ask_wakes));
        for (project, message) in wakes {
            // One whose transaction rolled back left no trigger: it is dropped.
            let recorded = self.read(|c| {
                Ok(c.query_row(
                    "SELECT 1 FROM orc_messages WHERE message_id = ?1 AND channel = 'trigger'",
                    [&message],
                    |_| Ok(()),
                )
                .optional()?
                .is_some())
            });
            if recorded.unwrap_or(false) {
                self.dispatch_wake(&project, &message);
            }
        }
    }

    /// Gives the person each ask in `entries`: its card shows, and the thread says so. An ask
    /// whose wait has moved on meanwhile is only dropped.
    fn release(&self, tx: &Connection, entries: Vec<(String, Value)>, now: &str) -> Result<usize> {
        let mut released = 0;
        for (k, e) in entries {
            // A step's command is the person's already, in the main chat: nothing to give
            // them, and the question stays until they answer it.
            if e["kind"] == STEP_COMMAND {
                continue;
            }
            let id = e["id"].as_str().unwrap_or_default();
            let wait_id = e["wait_id"].as_str().unwrap_or_default();
            let note = e["note"].as_str().unwrap_or_default();
            let shown = match e["kind"].as_str() {
                Some(DEVRUN) => self.devrun_release_held(tx, id, wait_id, note, now)?,
                Some(REQUIREMENTS) => {
                    crate::requirements::driver::release_held(tx, id, wait_id, note, now)?
                }
                Some(ESCALATION) => {
                    let shown = release_escalation(tx, id, &e["task"], now)?;
                    if shown {
                        let workflow_id = e["workflow_id"].as_str().unwrap_or_default();
                        crate::engine::escalation_released(tx, workflow_id, id)?;
                    }
                    shown
                }
                _ => false,
            };
            crate::inputs::forget(tx, SCOPE, &k)?;
            released += usize::from(shown);
        }
        Ok(released)
    }

    /// After an Orchestrator turn in `project`: a wake-up's turn (`wake`) or a chat turn. What
    /// the turn left held stays held only while it asked the person in chat (`chat.ask`): their
    /// reply comes back to the Orchestrator, which passes it on with `workflow.answer`. Anything
    /// else goes to the person now, so a question never waits with nobody to answer it.
    pub(crate) fn asks_after_turn(
        &self,
        project: &str,
        wake: Option<&str>,
        asked_in_chat: bool,
    ) -> Result<usize> {
        let now = self.now();
        self.tx(|tx| {
            let entries: Vec<(String, Value)> = match wake {
                Some(message_id) => held_where(tx, "message_id", message_id)?,
                None => held_where(tx, "project_id", project)?
                    .into_iter()
                    .filter(|(_, e)| e["awaiting_chat"] == true)
                    .collect(),
            };
            if asked_in_chat {
                for (k, mut e) in entries {
                    let already = e["awaiting_chat"] == true;
                    e["awaiting_chat"] = json!(true);
                    crate::inputs::keep(tx, SCOPE, &k, &e)?;
                    if !already {
                        crate::engine::set_stage_waiting_on_person(
                            tx,
                            e["workflow_id"].as_str(),
                            true,
                            "requirements",
                        )?;
                    }
                }
                return Ok(0);
            }
            self.release(tx, entries, &now)
        })
    }

    /// The wake-up `message_id` ended (failed or cut off): whatever it left held goes to the
    /// person.
    pub(crate) fn release_asks_of_wake(&self, message_id: &str) -> Result<usize> {
        let now = self.now();
        self.tx(|tx| {
            let entries = held_where(tx, "message_id", message_id)?;
            self.release(tx, entries, &now)
        })
    }

    /// `workflow.ask_person` for a run whose asks are held for the Orchestrator: the person
    /// gets their cards. Returns how many reached the person.
    pub(crate) fn release_asks_of_workflow(
        &self,
        tx: &Connection,
        workflow_id: &str,
        now: &str,
    ) -> Result<usize> {
        let entries = held_where(tx, "workflow_id", workflow_id)?;
        self.release(tx, entries, now)
    }

    /// `workflow.answer`: the Orchestrator answers a question one of its runs asks (see the
    /// module notes), as the Orchestrator. Args: `workflow_id`; optional `run_id`; `choice`
    /// (one of the wait's choices; `request_revision` or `reject` for a stopped run's card);
    /// `answers` `[{question_id, answer}]`; `note` or `feedback` (guidance in its own words).
    /// `written`: what the person could see when they wrote the queued message this turn reads;
    /// it answers nothing put to them later ([`written_before`]).
    pub(crate) fn workflow_answer(
        &self,
        args: &Value,
        principal: &str,
        written: Option<&super::queue::Written>,
    ) -> Result<Value> {
        let workflow_id = args["workflow_id"]
            .as_str()
            .ok_or_else(|| WorkflowError::invalid("workflow_id is required"))?;
        let note = args["note"]
            .as_str()
            .or_else(|| args["feedback"].as_str())
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(str::to_owned);
        let choice = args["choice"]
            .as_str()
            .map(|c| c.trim().to_ascii_lowercase());
        let person_message_id = parse_person_message_id(args)?;
        if let Some(allow) = match choice.as_deref() {
            Some("allow") => Some(true),
            Some("deny") => Some(false),
            _ => None,
        } {
            let ask = self.read(|c| step_command_of(c, workflow_id, args["run_id"].as_str()))?;
            if let Some(ask_id) = ask {
                return self.answer_step_command(
                    workflow_id,
                    &ask_id,
                    allow,
                    person_message_id.as_deref(),
                    written,
                );
            }
        }
        let found = self.read(|c| {
            // Without a verified person chat message, only the Orchestrator's own run can be
            // answered here (never a person's or a schedule's occurrence). With a verified
            // `person_message_id`, any non-schedule run in the project can receive the person's
            // own chat reply (still checked inside the answer transaction against the run's
            // project, wait, sequence, and document hash).
            let project_id = if person_message_id.is_some() {
                let wf = crate::engine::load_workflow(c, workflow_id)?;
                if wf.occurrence_id.is_some() {
                    return Err(WorkflowError::invalid(
                        "Scheduled run questions cannot be answered here.",
                    ));
                }
                wf.project_id
            } else {
                let Some(wf) = mediating_run(c, true, Some(workflow_id))? else {
                    return Err(WorkflowError::invalid(
                        "This run is not yours: its questions are the person's to answer.",
                    ));
                };
                wf.project_id
            };
            let found = target(
                c,
                workflow_id,
                args["run_id"].as_str(),
                person_message_id.is_some(),
            )?;
            if let (Some(found), Some(written)) = (&found, written) {
                written_before(c, &project_id, written, found.wait())?;
            }
            Ok(found)
        })?;
        let Some(found) = found else {
            return Err(WorkflowError::invalid(
                "Nothing in this run waits for an answer you can give. Approvals that only the person may give (governance, pushes and merges above the autonomy dial, peer messages, a not-done run's confirmation) stay theirs.",
            ));
        };
        match found {
            Target::Devrun(run_id, wait_id) => {
                let choice = choice.ok_or_else(|| WorkflowError::invalid("choice is required"))?;
                let raw = json!({
                    "run_id": run_id,
                    "wait_id": wait_id,
                    "choice": choice,
                    "answers": args["answers"].as_array().cloned().unwrap_or_default(),
                    "note": note,
                });
                if let Some(msg_id) = person_message_id.as_deref() {
                    let (v, person_words) =
                        self.devruns_answer_from_person_chat(raw, principal, msg_id)?;
                    Ok(json!({
                        "answered": DEVRUN,
                        "run_id": run_id,
                        "answered_by": PERSON,
                        "message_id": msg_id,
                        "person_words": person_words,
                        "run": v
                    }))
                } else {
                    let v = self.devruns_answer(raw, principal, BY)?;
                    Ok(json!({"answered": DEVRUN, "run_id": run_id, "answered_by": BY, "run": v}))
                }
            }
            Target::Requirements(run_id, wait_id) => {
                let choice = choice.ok_or_else(|| WorkflowError::invalid("choice is required"))?;
                if let Some(msg_id) = person_message_id.as_deref() {
                    let (v, person_words) = self.requirements_answer_from_person_chat(
                        &run_id, &wait_id, &choice, args, note, msg_id,
                    )?;
                    Ok(json!({
                        "answered": REQUIREMENTS,
                        "run_id": run_id,
                        "answered_by": PERSON,
                        "message_id": msg_id,
                        "person_words": person_words,
                        "run": v
                    }))
                } else {
                    // Requirements ask-stage questions are gated by `orc.resolve.ambiguity`
                    // (never applies to devrun waits or escalations). Check here as well as
                    // inside `requirements_answer` so a stale hold cannot be answered by the
                    // Orchestrator when the policy keeps it for the person.
                    self.read(|c| {
                        let row = crate::requirements::store::load(c, &run_id)?;
                        if row.stage == crate::requirements::policy::ASK
                            && (choice == crate::requirements::policy::CHOICE_ANSWER
                                || choice == crate::requirements::policy::CHOICE_PROCEED)
                        {
                            person_only(c, crate::policy::RESOLVE_AMBIGUITY_ACTION_KEY)?;
                        }
                        Ok(())
                    })?;
                    let v =
                        self.requirements_answer_by(&run_id, &wait_id, &choice, args, note, BY)?;
                    Ok(
                        json!({"answered": REQUIREMENTS, "run_id": run_id, "answered_by": BY, "run": v}),
                    )
                }
            }
            Target::Escalation(bookmark) => {
                if person_message_id.is_some() {
                    return Err(WorkflowError::invalid(
                        "Forwarding a person chat reply with person_message_id is supported for requirements and coding/debugging questions; stopped-run cards are decided on the card or by the Orchestrator within policy.",
                    ));
                }
                let choice = choice.unwrap_or_else(|| "request_revision".into());
                self.answer_escalation(workflow_id, &bookmark, &choice, note, principal)
            }
        }
    }

    /// The person's answer to a step's held command, passed on from their own chat reply
    /// (`person_message_id`, verified here: a real inbound message from the person, written
    /// after the question was shown, that clearly allows or refuses it, used once). Without
    /// one it is refused: only the person answers it. The answer is remembered as the
    /// person's decision for exactly the command's key, then the waiting call resumes: allowed,
    /// exactly that call runs; refused, the agent is told and goes on. A step that moved on
    /// since (the run ended or went to another stage) drops the question and keeps nothing.
    fn answer_step_command(
        &self,
        workflow_id: &str,
        ask_id: &str,
        allow: bool,
        person_message_id: Option<&str>,
        written: Option<&super::queue::Written>,
    ) -> Result<Value> {
        use tamma_decide::approval_memory::{MemoryDecision, MemorySource, NewMemory, ShapeKey};
        use tamma_providers::turns::HeldCommandAnswer;
        let Some(msg_id) = person_message_id else {
            if allow {
                return Err(WorkflowError::invalid(STEP_COMMAND_PERSON_ONLY));
            }
            return self.orchestrator_refuses_step_command(workflow_id, ask_id);
        };
        let choice = if allow { "allow" } else { "deny" };
        let now = self.now();
        let answered = self.tx(|tx| {
            let Some(e) = crate::inputs::kept(tx, SCOPE, &key(STEP_COMMAND, ask_id))? else {
                return Err(WorkflowError::conflict("This was already answered."));
            };
            let wf = crate::engine::load_workflow(tx, workflow_id)?;
            if !step_command_current(tx, &e)? {
                settled(tx, STEP_COMMAND, ask_id)?;
                return Ok(None);
            }
            if let Some(written) = written {
                written_before(tx, &wf.project_id, written, (STEP_COMMAND, ask_id, ask_id))?;
            }
            let intent = if allow {
                PersonReplyIntent::AllowCommand
            } else {
                PersonReplyIntent::RefuseCommand
            };
            let person_words = verify_and_consume_person_reply(
                tx,
                STEP_COMMAND,
                ask_id,
                ask_id,
                choice,
                &wf.project_id,
                msg_id,
                intent,
                None,
            )?;
            let key: ShapeKey = serde_json::from_value(e["key"].clone())?;
            let entry_id = crate::approval_memory::remember(
                tx,
                &wf.project_id,
                &NewMemory {
                    key: &key,
                    decision: if allow {
                        MemoryDecision::Allow
                    } else {
                        MemoryDecision::Deny
                    },
                    source: MemorySource::Person,
                    decided_by: PERSON,
                    source_request_id: e["request_id"].as_str(),
                },
                &now,
            )?;
            ev(
                "ORC.STEP_COMMAND.ANSWERED",
                json!({
                    "workflowId": workflow_id,
                    "askId": ask_id,
                    "decision": choice,
                    "entryId": entry_id,
                    "answeredBy": PERSON,
                    "messageId": msg_id,
                }),
            )
            .tag("workflowId", workflow_id)
            .tag("projectId", &wf.project_id)
            .emit(tx)?;
            settled(tx, STEP_COMMAND, ask_id)?;
            Ok(Some((e, entry_id, person_words)))
        })?;
        let Some((e, entry_id, person_words)) = answered else {
            return Err(WorkflowError::invalid(STEP_COMMAND_MOVED_ON));
        };
        // After the answer is kept: the waiting call (if it still waits) gets it.
        let resumed = self.cfg.ports.agent.answer_held_command(
            e["turn_id"].as_str().unwrap_or_default(),
            e["request_id"].as_str().unwrap_or_default(),
            if allow {
                HeldCommandAnswer::PersonAllows
            } else {
                HeldCommandAnswer::PersonRefuses
            },
        );
        Ok(json!({
            "answered": STEP_COMMAND,
            "workflow_id": workflow_id,
            "ask_id": ask_id,
            "decision": choice,
            "answered_by": PERSON,
            "message_id": msg_id,
            "person_words": person_words.receipt,
            "remembered_as": entry_id,
            "resumed": resumed,
        }))
    }

    /// The Orchestrator's own refusal of a step's held command (the deny-only mark: it may
    /// refuse, never allow). The waiting call is refused and the step is told
    /// ([`HeldCommandAnswer::OrchestratorRefuses`]); nothing is remembered, and the question
    /// stays with the person in the main chat: their later reply is still remembered, and a
    /// new try of the command waits on it again.
    fn orchestrator_refuses_step_command(&self, workflow_id: &str, ask_id: &str) -> Result<Value> {
        use tamma_providers::turns::HeldCommandAnswer;
        let refused = self.tx(|tx| {
            let Some(e) = crate::inputs::kept(tx, SCOPE, &key(STEP_COMMAND, ask_id))? else {
                return Err(WorkflowError::conflict("This was already answered."));
            };
            let wf = crate::engine::load_workflow(tx, workflow_id)?;
            if !step_command_current(tx, &e)? {
                settled(tx, STEP_COMMAND, ask_id)?;
                return Ok(None);
            }
            ev(
                "ORC.STEP_COMMAND.REFUSED",
                json!({
                    "workflowId": workflow_id,
                    "askId": ask_id,
                    "decision": "deny",
                    "answeredBy": HeldCommandAnswer::OrchestratorRefuses.decided_by(),
                }),
            )
            .tag("workflowId", workflow_id)
            .tag("projectId", &wf.project_id)
            .emit(tx)?;
            Ok(Some(e))
        })?;
        let Some(e) = refused else {
            return Err(WorkflowError::invalid(STEP_COMMAND_MOVED_ON));
        };
        let resumed = self.cfg.ports.agent.answer_held_command(
            e["turn_id"].as_str().unwrap_or_default(),
            e["request_id"].as_str().unwrap_or_default(),
            HeldCommandAnswer::OrchestratorRefuses,
        );
        Ok(json!({
            "answered": STEP_COMMAND,
            "workflow_id": workflow_id,
            "ask_id": ask_id,
            "decision": "deny",
            "answered_by": HeldCommandAnswer::OrchestratorRefuses.decided_by(),
            "remembered_as": null,
            "still_with_the_person": true,
            "resumed": resumed,
        }))
    }

    /// A workflow step's held command reaches the project's Tamma: when its run's asks go to
    /// the Orchestrator ([`mediating_run`], the same gate as every other held ask), the question
    /// goes to the person in the main chat ([`hold_step_command`]). `false` for any other run:
    /// the call is refused as before.
    pub(crate) fn hold_step_command(
        &self,
        ask: &tamma_providers::turns::HeldCommandAsk,
    ) -> Result<bool> {
        let now = self.now();
        let waker = self.has_waker();
        let held = self.tx(|tx| {
            let Some(wf) = mediating_run(tx, waker, Some(&ask.workflow_id))? else {
                return Ok(None);
            };
            if !ask.project_id.is_empty() && ask.project_id != wf.project_id {
                return Ok(None);
            }
            let wake = hold_step_command(tx, &wf, ask, &now)?;
            Ok(Some((wf.project_id, wake)))
        })?;
        let Some((project, wake)) = held else {
            return Ok(false);
        };
        if let Some(message_id) = wake {
            self.queue_ask_wake(&project, &message_id);
        }
        Ok(true)
    }

    /// Whether the asks of `workflow_id`'s steps go to the Orchestrator ([`mediating_run`]).
    pub(crate) fn asks_in_main_chat(&self, workflow_id: &str) -> bool {
        let waker = self.has_waker();
        self.read(|c| mediating_run(c, waker, Some(workflow_id)))
            .ok()
            .flatten()
            .is_some()
    }

    /// The Orchestrator's decision on a stopped coding or debugging run's card: run it again
    /// with its guidance (`request_revision`), or stop the work (`reject`).
    fn answer_escalation(
        &self,
        workflow_id: &str,
        bookmark: &str,
        choice: &str,
        feedback: Option<String>,
        principal: &str,
    ) -> Result<Value> {
        let choice =
            match choice {
                "request_revision" | "retry" | "revise" => "request_revision",
                "reject" | "stop" | "abort" => "reject",
                _ => return Err(WorkflowError::invalid(
                    "For a stopped run, choose request_revision (with your guidance) or reject.",
                )),
            };
        if choice == "request_revision" && feedback.is_none() {
            return Err(WorkflowError::invalid(
                "Say what the run should change (note) to run it again.",
            ));
        }
        let now = self.now();
        self.tx(|tx| {
            person_only(tx, "agent-action:implement-task")?;
            let decision = json!({
                "decision": choice,
                "feedback": feedback,
                "by": principal,
                "answered_by": BY,
            });
            if let Some(task) = crate::tasks::task_for_bookmark(tx, bookmark)? {
                if task.kind != "escalation" || task.severity != "normal" {
                    return Err(WorkflowError::invalid(
                        "Only the person can decide this card. Give it to them with workflow.ask_person.",
                    ));
                }
                let changed = tx.execute(
                    "UPDATE tasks SET state = 'resolved', revision = revision + 1, response = ?3,
                        resolved_by = ?4, updated_at = ?5
                     WHERE task_id = ?1 AND revision = ?2 AND state = 'pending'",
                    params![
                        task.task_id,
                        task.revision,
                        serde_json::to_string(&decision)?,
                        principal,
                        now
                    ],
                )?;
                if changed != 1 {
                    return Err(WorkflowError::conflict("This was already answered."));
                }
                ev(
                    "TASK.GATE.RESOLVED",
                    json!({
                        "task_id": task.task_id,
                        "status": choice,
                        "workflow_id": task.workflow_id,
                        "revision": task.revision + 1,
                        "resolved_by": principal,
                        "answered_by": BY,
                    }),
                )
                .tag("workflowId", &task.workflow_id)
                .tag("projectId", &task.project_id)
                .emit(tx)?;
                ev(
                    "LAWH.DECISION.LOCKED",
                    json!({"decisionId": task.task_id, "optionId": choice}),
                )
                .tag("workflowId", &task.workflow_id)
                .emit(tx)?;
            }
            if !crate::tasks::consume_bookmark(tx, bookmark, principal, &decision, &now)? {
                return Err(WorkflowError::conflict("This was already answered."));
            }
            settled(tx, ESCALATION, bookmark)
        })?;
        let status = if self.has_kicker() {
            self.kick(workflow_id);
            "running".to_owned()
        } else {
            self.drive(workflow_id)?
        };
        Ok(json!({
            "answered": ESCALATION,
            "workflow_id": workflow_id,
            "decision": choice,
            "answered_by": BY,
            "workflow": {"workflow_id": workflow_id, "status": status},
        }))
    }
}

/// A stopped run's card reaches the person: the task held for the Orchestrator is created now.
fn release_escalation(tx: &Connection, bookmark: &str, task: &Value, now: &str) -> Result<bool> {
    let open = crate::tasks::get_bookmark(tx, bookmark)?.is_some_and(|b| b.is_open());
    if !open || task.is_null() {
        return Ok(false);
    }
    let text = |k: &str| task[k].as_str().unwrap_or_default().to_owned();
    crate::tasks::create_task(
        tx,
        bookmark,
        &crate::tasks::NewTask {
            kind: "escalation",
            workflow_id: text("workflow_id"),
            issue_id: text("issue_id"),
            project_id: text("project_id"),
            title: text("title"),
            summary: text("summary"),
            subject: task["subject"].clone(),
            action_key: text("action_key"),
            reason: text("reason"),
            always_escalate: false,
        },
        now,
    )?;
    Ok(true)
}

#[cfg(test)]
mod resume_tests {
    use super::*;
    use crate::orc::queue::Written;

    /// #980 fifth review: the floor refuses exactly what `done_gates::release` would consume.
    #[test]
    fn a_stale_resume_is_refused_only_for_the_card_release_would_consume() {
        let dir = tempfile::tempdir().unwrap();
        let conn = crate::db::open(&dir.path().join("workflows.sqlite"), "2026-01-01").unwrap();
        let graph =
            serde_json::to_string(&crate::engine::definition("adl.plan").unwrap().stages).unwrap();
        let stale = Written {
            seen_seq: 0,
            waits: vec![],
            ambiguous_when_written: false,
        };
        let mut n = 0;
        let mut refused = |escalation: Value| -> bool {
            n += 1;
            let id = format!("wf-{n}");
            conn.execute(
                "INSERT INTO workflows (workflow_id, definition_id, definition_version, issue_id,
                    project_id, correlation_id, status, stage_index, generation, dry_run, params,
                    graph, accepted, outputs, escalation, created_at, updated_at)
                 VALUES (?1, 'adl.plan', 1, 'T-1', 'proj', 'test', 'escalated', 0, 0, 0, '{}', ?2,
                    '{}', '{}', ?3, '2026-01-01', '2026-01-01')",
                params![id, graph, escalation.to_string()],
            )
            .unwrap();
            let wf = crate::engine::load_workflow(&conn, &id).unwrap();
            assert!(
                resume_after_stop(&wf, None).is_ok(),
                "no queued words: {escalation}"
            );
            resume_after_stop(&wf, Some(&stale)).is_err()
        };
        let not_done = crate::done_gates::NOT_DONE;
        assert!(refused(
            json!({"code": not_done, "user_escalation_bookmark": "bm-1"})
        ));
        // A person-escalated task card (`tasks`): resume does not answer it, so no floor.
        assert!(!refused(
            json!({"user_escalation_bookmark": "bm-2", "task_id": "t-1"})
        ));
        // Held for the Orchestrator: release leaves it alone.
        assert!(!refused(
            json!({"code": not_done, "user_escalation_bookmark": "bm-3",
            "decides": crate::done_gates::ORCHESTRATOR})
        ));
        assert!(!refused(json!({"code": not_done})));
    }
}
