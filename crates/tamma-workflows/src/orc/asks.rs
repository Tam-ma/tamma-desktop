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
use tamma_core::ErrorCode;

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
/// Why a reply that is not the person's first one to a step's command is not taken.
const STEP_COMMAND_ASKED_AGAIN: &str = "That chat message may answer something else that was written after the question, so nothing was decided. The question is in the main chat again: do not repeat it or ask another one, end your turn, and pass on the person's next reply.";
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
    /// Decided on its card only (an issue filing): the wake-up offers no chat path, and
    /// `chat.ask` refuses to put it to the person.
    pub card_only: bool,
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
    // Only a requirements or coding/debugging question takes the person's chat reply; a stopped
    // run's card and an issue filing are decided on the card.
    let in_chat = if matches!(ask.kind, REQUIREMENTS | DEVRUN) && !ask.card_only {
        format!(
            "ask them in chat with chat.ask (passing structured questions and suggested options, and workflow_id {wf_id} and wait_id {wait_id} so their reply can answer it) and pass their answer on with workflow.answer (person_message_id), or ",
            wf_id = wf.workflow_id,
            wait_id = ask.wait_id,
        )
    } else {
        String::new()
    };
    // The person's own answers are passed on only where their chat reply may answer (#1113's
    // contract): a card-only wait names no chat reply at all.
    let persons_answers = if in_chat.is_empty() {
        ""
    } else {
        "; answers [{question_id, answer}] only for the person's own words, passed on with person_message_id"
    };
    text.push_str(&format!(
        "\nAnswer it yourself with workflow.answer (workflow_id {wf_id}, choice one of [{options}], and assumptions [{{about, chose, keeps_existing, why, ask_id, changes}}] for each choice you make (with an answer or a change, never with approve), with ask_id set to the open question it answers and keeps_existing false when it changes what the system does today, or note with your guidance{persons_answers}) whenever the request, the run's documents or your own knowledge settle it; the run goes on at once. When answering any detail the person did not specify, never invent extra blocking or rejection rules that narrow an explicit rule or rejection list in the original request. Only when a decision is genuinely the person's (a product choice only they can make), {in_chat}give them the card with workflow.ask_person (workflow_id {wf_id}). Never tell the person to answer a card for you.",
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
            "card_only": ask.card_only,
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

fn in_folder(folder: &str) -> String {
    if folder.is_empty() {
        String::new()
    } else {
        format!(" (in {})", clip(folder))
    }
}

/// Writes the question about a step's held `command` in the main chat: the showing the
/// person's reply is read against, in place of any earlier one.
fn show_step_command(
    tx: &Connection,
    wf: &WorkflowRow,
    id: &str,
    command: &str,
    folder: &str,
    now: &str,
) -> Result<()> {
    let folder = in_folder(folder);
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
    crate::inputs::forget(tx, SHOWN_SCOPE, &key(STEP_COMMAND, id))?;
    record_wait_shown(tx, STEP_COMMAND, id, id, &wf.project_id, &shown, None)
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
    show_step_command(tx, wf, &id, &command, &ask.folder, now)?;
    let folder = in_folder(&ask.folder);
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
    // The turn this wakes is told of the question: its closing words are no later one
    // ([`excused_turn`]).
    if let Some(mut shown) = crate::inputs::kept(tx, SHOWN_SCOPE, &k)? {
        shown["turn_message_id"] = json!(message_id);
        crate::inputs::keep(tx, SHOWN_SCOPE, &k, &shown)?;
    }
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

/// A held wait a `chat.ask` names, ready to be put to the person ([`held_for_ask`]).
pub(crate) struct AskedWait {
    kind: String,
    id: String,
    wait_id: String,
    workflow_id: String,
    project_id: String,
    /// The document digest, when the wait is a requirements approval.
    approval: Option<String>,
}

/// Whether the wake-up `message_id` holds a question for the Orchestrator that has not gone
/// to the person yet.
pub(crate) fn wake_holds_ask(tx: &Connection, message_id: &str) -> Result<bool> {
    Ok(!held_where(tx, "message_id", message_id)?.is_empty())
}

/// What a `chat.ask` naming `workflow_id` and `wait_id` may do.
pub(crate) enum ForAsk {
    /// No run holds that wait for the Orchestrator.
    NotHeld,
    /// A question already asked in chat that the person has replied to since: their reply is
    /// passed on or the card is the next step, never the same question again.
    Replied,
    /// A wait decided on its card only (an issue filing).
    CardOnly,
    /// Already asked in chat, with no reply yet: asking again would make the person's reply
    /// to the first question look like a reply to a later one.
    AlreadyAsked,
    Held(AskedWait),
}

/// Whether `chat.ask` in `project` may put held wait `wait_id` of run `workflow_id` to the
/// person.
pub(crate) fn held_for_ask(
    tx: &Connection,
    project: &str,
    workflow_id: &str,
    wait_id: &str,
) -> Result<ForAsk> {
    let Some((_, held)) = held_where(tx, "workflow_id", workflow_id)?
        .into_iter()
        .find(|(_, e)| e["wait_id"].as_str() == Some(wait_id) && e["project_id"] == project)
    else {
        return Ok(ForAsk::NotHeld);
    };
    if held["card_only"] == true {
        return Ok(ForAsk::CardOnly);
    }
    let text = |field: &str| held[field].as_str().unwrap_or_default().to_owned();
    let (kind, id, project_id) = (text("kind"), text("id"), text("project_id"));
    let approval = if kind == REQUIREMENTS {
        crate::requirements::driver::approval_document_sha256(tx, &id)?
    } else {
        None
    };
    // Already asked in chat (the same wait, and for an approval the same document): never
    // asked again, so the person's reply to the first question stays their first reply.
    if let Some(shown) = crate::inputs::kept(tx, SHOWN_SCOPE, &key(&kind, &id))?.filter(|e| {
        e["wait_id"].as_str() == Some(wait_id)
            && (approval.is_none() || e["document_sha256"].as_str() == approval.as_deref())
    }) {
        // A message recorded after the question counts as a reply; one written before it was
        // shown (it waited in the queue) does not.
        let replied: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM orc_messages
             WHERE project_id = ?1 AND channel = 'chat' AND direction = 'inbound'
               AND kind = 'user' AND json_extract(body, '$.person') = 1 AND seq > ?2
               AND (json_extract(body, '$.seen_seq') IS NULL
                    OR json_extract(body, '$.seen_seq') >= ?2))",
            params![project_id, shown["shown_seq"].as_i64().unwrap_or(i64::MAX)],
            |r| r.get(0),
        )?;
        return Ok(if replied {
            ForAsk::Replied
        } else {
            ForAsk::AlreadyAsked
        });
    }
    Ok(ForAsk::Held(AskedWait {
        kind,
        id,
        wait_id: wait_id.to_owned(),
        workflow_id: workflow_id.to_owned(),
        project_id,
        approval,
    }))
}

impl AskedWait {
    /// What the person always sees under an approval question: how to approve, and where to
    /// read what they approve (a reply approves only the version shown when it was asked), in
    /// the language of the `question` it goes under (the Orchestrator writes to the person in
    /// theirs).
    pub(crate) fn approval_line(&self, question: &str) -> Option<String> {
        self.approval.as_ref().map(|_| {
            let link = crate::status_answer::desktop_link(Some(&self.workflow_id), None);
            if reads_arabic(question) {
                format!(
                    "\n\nللموافقة على المتطلبات كما هي الآن، ردّ بكلمة واحدة: «موافق». اقرأها هنا: {link}"
                )
            } else {
                format!(
                    "\n\nTo approve the requirements as they are now, reply with the single word \"approve\". Read them here: {link}"
                )
            }
        })
    }

    /// The approving answer to suggest under an approval question, in its language: the
    /// exact word, so the suggestion the person picks approves.
    pub(crate) fn approving_option(&self, question: &str) -> Option<&'static str> {
        self.approval.as_ref().map(|_| {
            if reads_arabic(question) {
                "موافق"
            } else {
                "approve"
            }
        })
    }

    /// Records the wait as shown by the question `asked_message_id`, with the document as it
    /// is now for an approval, so the person's reply after it can be passed on with
    /// `workflow.answer`.
    pub(crate) fn record_shown(&self, tx: &Connection, asked_message_id: &str) -> Result<()> {
        record_wait_shown(
            tx,
            &self.kind,
            &self.id,
            &self.wait_id,
            &self.project_id,
            asked_message_id,
            self.approval.as_deref(),
        )
    }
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
/// approvals, its exact `document_sha256`) became visibly shown in `project_id`'s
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
    let document_sha256 = document_sha256.filter(|s| !s.is_empty());
    // The same wait and document shown again (its card after a chat question) keeps the first
    // showing: a decision from chat is the person's first reply after it, and showing it again
    // must not make a later reply (after they wrote something else) look like the first.
    if let Some(earlier) = crate::inputs::kept(tx, SHOWN_SCOPE, &key(kind, id))? {
        if earlier["wait_id"].as_str() == Some(wait_id)
            && earlier["document_sha256"].as_str() == document_sha256
        {
            return Ok(());
        }
    }
    let mut entry = json!({
        "wait_id": wait_id,
        "project_id": project_id,
        "shown_message_id": shown_message_id,
        "shown_seq": shown_seq,
    });
    if let Some(sha) = document_sha256 {
        entry["document_sha256"] = json!(sha);
    }
    crate::inputs::keep(tx, SHOWN_SCOPE, &key(kind, id), &entry)
}

/// The requirements thread's replies (`reply_kind`) that only say how to answer the approval:
/// the generic-yes reply and the "where does this go?" card. [`not_first_reply`] reads them.
pub(crate) const HOW_TO_ANSWER: [&str; 2] = ["not_exact", "ask"];

/// Why the person's message at `msg_seq` is not their first reply to a decision shown at
/// `shown_seq`, if it is not: a decision is taken only from the reply right after it.
/// - Tamma asked anything in chat in between: a `chat.ask` or a start proposal's card. The
///   message may answer that.
/// - Tamma wrote anything in chat in between, in any turn but `excused_turn` (the one that made
///   the showing, [`excused_turn`]): plain words ("Open a PR?") may ask something too. That
///   turn's own words are excused only when they carry no question mark (`?`, `؟`); a question
///   written without one is a known limit.
/// - The person wrote anything else in between: Tamma's reply to that may have asked them
///   something in plain words. Only a message the requirements thread answered with how to
///   answer the approval ([`HOW_TO_ANSWER`]: how to approve, or the card asking where a held
///   message goes, once that message is no longer held) does not count. A message still held
///   may be a change the person is waiting on ("Could you please also cover refunds?"), so it
///   counts; a held list that cannot be read counts too. Any other reply, the run's own
///   included (a change it took), leaves it counting.
pub(crate) fn not_first_reply(
    tx: &Connection,
    project_id: &str,
    shown_seq: i64,
    excused_turn: Option<&str>,
    msg_seq: i64,
) -> Result<Option<&'static str>> {
    // `?4` (the excused turn) is bound only for the filter that reads it.
    let between = |direction: &str, filter: &str| -> Result<bool> {
        let sql = format!(
            "SELECT EXISTS(SELECT 1 FROM orc_messages m
             WHERE m.project_id = ?1 AND m.channel = 'chat' AND m.direction = '{direction}'
               AND {filter} AND m.seq > ?2 AND m.seq < ?3)"
        );
        Ok(if filter.contains("?4") {
            tx.query_row(
                &sql,
                params![project_id, shown_seq, msg_seq, excused_turn],
                |r| r.get(0),
            )?
        } else {
            tx.query_row(&sql, params![project_id, shown_seq, msg_seq], |r| r.get(0))?
        })
    };
    if between(
        "outbound",
        "((m.kind = 'orc' AND json_extract(m.body, '$.asks') = 1) OR m.kind = 'start.proposal')",
    )? {
        return Ok(Some(
            "Tamma asked another question in chat after this one, so that chat message answers the later question, not this decision. Give the person the card with workflow.ask_person.",
        ));
    }
    if between(
        "outbound",
        "m.kind IN ('orc', 'orc.unavailable')
         AND NOT (?4 IS NOT NULL AND m.causation_id = ?4
             AND instr(COALESCE(json_extract(m.body, '$.text'), ''), '?') = 0
             AND instr(COALESCE(json_extract(m.body, '$.text'), ''), '؟') = 0)",
    )? {
        return Ok(Some(
            "Tamma wrote something else in chat after this question, so that chat message may answer what Tamma wrote, not this decision. Give the person the card with workflow.ask_person.",
        ));
    }
    let how_to_answer = HOW_TO_ANSWER
        .iter()
        .map(|k| format!("'{k}'"))
        .collect::<Vec<_>>()
        .join(", ");
    if between(
        "inbound",
        &format!(
            "m.kind = 'user' AND json_extract(m.body, '$.person') = 1
             AND NOT EXISTS(SELECT 1 FROM orc_messages r
                 WHERE r.causation_id = m.message_id AND r.direction = 'outbound'
                   AND json_extract(r.body, '$.run_id') IS NOT NULL
                   AND json_extract(r.body, '$.reply_kind') IN ({how_to_answer})
                   AND NOT (json_extract(r.body, '$.reply_kind') = 'ask'
                       AND EXISTS(SELECT 1 FROM requirements_data d
                           WHERE d.run_id = json_extract(r.body, '$.run_id')
                             AND (NOT json_valid(COALESCE(d.held_message, '[]'))
                                  OR EXISTS(SELECT 1 FROM json_each(d.held_message) h
                                      WHERE json_extract(h.value, '$.message_id') = m.message_id)))))"
        ),
    )? {
        return Ok(Some(
            "That chat message is not the person's first reply to this question: they wrote something else in between, so it may answer something else. Give the person the card with workflow.ask_person.",
        ));
    }
    Ok(None)
}

/// The turn that made the showing `shown` (a `SHOWN_SCOPE` record): the turn that asked it in
/// chat (its message's cause), or the one whose tool call made the run's own note show it
/// ([`stamp_showings`]). None: no turn's words are excused.
pub(crate) fn excused_turn(tx: &Connection, shown: &Value) -> Result<Option<String>> {
    if let Some(turn) = shown["turn_message_id"].as_str() {
        return Ok(Some(turn.to_owned()));
    }
    let cause: Option<Option<String>> = tx
        .query_row(
            "SELECT causation_id FROM orc_messages WHERE message_id = ?1",
            [shown["shown_message_id"].as_str().unwrap_or_default()],
            |r| r.get(0),
        )
        .optional()?;
    Ok(cause.flatten())
}

/// The last chat message's `seq` (0 when there is none).
pub(crate) fn last_seq(conn: &Connection) -> Result<i64> {
    Ok(
        conn.query_row("SELECT COALESCE(MAX(seq), 0) FROM orc_messages", [], |r| {
            r.get(0)
        })?,
    )
}

/// A tool call of turn `turn_message_id` in `project_id` ran after `after_seq`, on the
/// workflow `workflow_id` it named (or started): each wait of that workflow it made a run's own
/// note show (a showing with no cause of its own) is that turn's showing, so its closing words
/// are no later question ([`excused_turn`]). Another project's showing, or another run's that
/// posted while the call ran, keeps none; a call that names no workflow stamps nothing.
pub(crate) fn stamp_showings(
    tx: &Connection,
    after_seq: i64,
    turn_message_id: &str,
    project_id: &str,
    workflow_id: Option<&str>,
) -> Result<()> {
    let Some(workflow_id) = workflow_id else {
        return Ok(());
    };
    for (k, mut e) in crate::inputs::kept_all(tx, SHOWN_SCOPE)? {
        if e["shown_seq"].as_i64().is_none_or(|s| s <= after_seq)
            || !e["turn_message_id"].is_null()
            || e["project_id"].as_str() != Some(project_id)
            || shown_workflow(tx, &k)?.as_deref() != Some(workflow_id)
        {
            continue;
        }
        let cause: Option<Option<String>> = tx
            .query_row(
                "SELECT causation_id FROM orc_messages WHERE message_id = ?1",
                [e["shown_message_id"].as_str().unwrap_or_default()],
                |r| r.get(0),
            )
            .optional()?;
        if cause.flatten().is_none() {
            e["turn_message_id"] = json!(turn_message_id);
            crate::inputs::keep(tx, SHOWN_SCOPE, &k, &e)?;
        }
    }
    Ok(())
}

/// The workflow whose wait a `SHOWN_SCOPE` record (by its [`key`]) is: the work run of a
/// requirements, coding or debugging run, a stopped run's card's, or the one whose step holds
/// a command. `None` when it is
/// not known, which stamps nothing.
fn shown_workflow(tx: &Connection, shown_key: &str) -> Result<Option<String>> {
    let Some((kind, id)) = shown_key.split_once(':') else {
        return Ok(None);
    };
    let sql = match kind {
        REQUIREMENTS => "SELECT work_workflow_id FROM requirements_runs WHERE run_id = ?1",
        DEVRUN => "SELECT work_workflow_id FROM dev_runs WHERE run_id = ?1",
        ESCALATION => "SELECT workflow_id FROM bookmarks WHERE bookmark_id = ?1",
        STEP_COMMAND => {
            return Ok(crate::inputs::kept(tx, SCOPE, shown_key)?
                .and_then(|e| e["workflow_id"].as_str().map(str::to_owned)))
        }
        _ => return Ok(None),
    };
    Ok(tx
        .query_row(sql, [id], |r| r.get::<_, Option<String>>(0))
        .optional()?
        .flatten())
}

/// What kind of wait decision a forwarded person chat message is being used to authorize.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PersonReplyIntent {
    /// Answering clarifying questions or providing requested changes/guidance.
    Answer,
    /// Approving a hash-bound requirements document (`requirements` `approve`).
    RequirementsApprove,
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
    /// Whether this intent authorizes a discrete decision (approval/stop/retry) that must
    /// match an unambiguous, action-specific phrase and cannot be guessed when multiple waits
    /// are open concurrently in the same project.
    fn requires_unambiguous_decision(self) -> bool {
        !matches!(self, PersonReplyIntent::Answer)
    }
}

fn normalize_chat_phrase(text: &str) -> String {
    // Quotes and guillemets around the words ("approve", «موافق») are not part of them.
    // One full stop or exclamation mark at the end ends the sentence; a comma or "..." leaves
    // it open ("approve, …"), so it stays and the words are not exact.
    const QUOTES: [char; 8] = ['"', '\'', '“', '”', '‘', '’', '«', '»'];
    let unquoted = text.trim_matches(|c: char| c.is_whitespace() || QUOTES.contains(&c));
    let ended = unquoted
        .strip_suffix(['.', '!'])
        .filter(|rest| !rest.ends_with('.'))
        .unwrap_or(unquoted);
    ended
        .trim_matches(|c: char| c.is_whitespace() || QUOTES.contains(&c))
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

/// Why a chat reply that is not an exact approval did not approve the requirements, and what
/// the Orchestrator does with it in the same turn (never asking the questions again).
const NOT_AN_EXACT_APPROVAL: &str = "That chat message is not an exact approval, so it did not approve the requirements. Do not ask the questions again. In one line, tell the person what you understood from it, then: if they agreed, give them the approval card with workflow.ask_person (one click confirms); if they asked for a change (\"yes, but …\"), pass it on with workflow.answer, choice change, their words as note and the same person_message_id; if they said no or not yet, approve nothing and tell them the requirements wait for them.";

/// Only an explicit approval word, as the whole message, approves requirements from chat: a
/// wrong approval costs more than one more click. "yes, go ahead", "looks good", "lgtm", "ship
/// it" or "agreed", and anything more ("Approve: no", "Approve with …", "موافق: لا تعتمد"),
/// is not an approval as-is: the Orchestrator says what it understood and gives the person
/// the card ([`NOT_AN_EXACT_APPROVAL`]).
fn matches_requirements_approve(norm: &str) -> bool {
    let norm = plain_alef(norm);
    APPROVAL_WORDS.iter().any(|w| plain_alef(w) == norm)
}

/// The explicit approval words: each one, as the whole message, approves.
const APPROVAL_WORDS: &[&str] = &[
    "approve",
    "approved",
    "i approve",
    "موافق",
    "أوافق",
    "اعتمد",
];

/// Words of a message that reads as a yes without approving: "Looks good", "yes, approve",
/// "Approve as described", «نعم، موافق». Under an approval none of them is the exact word
/// ([`is_exact_approval`]). Only words that agree by themselves: a function word ("is",
/// "this", "it") agrees only inside one of [`AGREEING_PHRASES`], so "is this the plan" is no
/// yes. Policy kept in code for now: moving it to a flow or prompt is tracked for 0.1.72.
const AGREEING_WORDS: &[&str] = &[
    "approve",
    "approved",
    "yes",
    "please",
    "ok",
    "okay",
    "looks",
    "good",
    "great",
    "lgtm",
    "sounds",
    "agreed",
    "fine",
    "sure",
    "thanks",
    "نعم",
    "تمام",
    "ممتاز",
    "موافق",
    "اوافق",
    "اعتمد",
    "شكرا",
];

/// Two words that agree together ("looks good to me", "ship it", "approve as described").
const AGREEING_PHRASES: &[[&str; 2]] = &[
    ["i", "approve"],
    ["i", "agree"],
    ["go", "ahead"],
    ["to", "me"],
    ["ship", "it"],
    ["approve", "it"],
    ["approve", "them"],
    ["as", "described"],
    ["as", "written"],
    ["the", "requirements"],
    ["these", "requirements"],
    ["the", "plan"],
    ["this", "plan"],
    ["thank", "you"],
];

/// Whether every word of `text` is an agreeing word ([`AGREEING_WORDS`]) or part of an
/// agreeing phrase ([`AGREEING_PHRASES`]), alef forms read as one.
pub(crate) fn only_agreeing_words(text: &str) -> bool {
    let lower = plain_alef(&text.to_lowercase());
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let mut i = 0;
    while i < words.len() {
        if words.get(i + 1).is_some_and(|next| {
            AGREEING_PHRASES
                .iter()
                .any(|[a, b]| *a == words[i] && b == next)
        }) {
            i += 2;
        } else if AGREEING_WORDS.contains(&words[i]) {
            i += 1;
        } else {
            return false;
        }
    }
    !words.is_empty()
}

/// What an approval is about ("the plan", «المتطلبات»): a question naming one asks about the
/// approval. A word list in code for now; tamma-desktop#1157 moves it, with [`AGREEING_WORDS`],
/// into flows.
pub(crate) const APPROVAL_SUBJECTS: [&str; 4] = ["plan", "requirements", "الخطة", "المتطلبات"];

/// Whether `text` says a word of an approval ([`APPROVAL_WORDS`]) or names what is approved
/// ([`APPROVAL_SUBJECTS`]): a question that does ("Is this approved?", "Is this the plan?") is
/// held as a question, never taken as a change. Courtesy and other agreeing words ("please",
/// "fine", "thanks") are not about the approval: "Could you please also cover refunds?" asks
/// for a change.
pub(crate) fn mentions_agreement(text: &str) -> bool {
    let approval_word = |w: &str| {
        // The one-word approvals ("i approve" says "approve", and "i" is no approval word).
        APPROVAL_WORDS
            .iter()
            .filter(|a| !a.contains(' '))
            .any(|a| plain_alef(a) == w)
    };
    plain_alef(&text.to_lowercase())
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| approval_word(w) || APPROVAL_SUBJECTS.contains(&w))
}

/// Whether `text` reads as an approval without being the exact word: it starts with an
/// approval word ("approve, thanks", «موافق شكرا») or says only agreeing words ("yes, approve").
pub(crate) fn near_approval(text: &str) -> bool {
    starts_with_approval_word(text) || only_agreeing_words(text)
}

/// `text` with every alef form (أ إ آ) written as the plain alef: "اوافق" is "أوافق".
fn plain_alef(text: &str) -> String {
    text.chars()
        .map(|c| {
            if matches!(c, 'أ' | 'إ' | 'آ') {
                'ا'
            } else {
                c
            }
        })
        .collect()
}

/// Whether the suggested answer `option` starts with an approval word ("Approve as described",
/// "موافق مع ملاحظة"): under an approval only the exact word is offered.
pub(crate) fn starts_with_approval_word(option: &str) -> bool {
    let norm = plain_alef(&normalize_chat_phrase(option));
    APPROVAL_WORDS.iter().any(|w| {
        norm.strip_prefix(&plain_alef(w))
            .is_some_and(|rest| rest.is_empty() || !rest.starts_with(char::is_alphanumeric))
    })
}

/// Whether the whole of `text` is an explicit approval word ([`matches_requirements_approve`]):
/// the one list for a reply the Orchestrator passes on and for one the person writes in the
/// requirements thread.
pub(crate) fn is_exact_approval(text: &str) -> bool {
    matches_requirements_approve(&normalize_chat_phrase(text))
}

/// Whether `text` is written in Arabic, by its first letter (a code or a name in Latin letters
/// later in an Arabic sentence leaves it Arabic, and the other way round): then the words Tamma
/// adds to it are Arabic too.
pub(crate) fn reads_arabic(text: &str) -> bool {
    text.chars()
        .find(|c| c.is_alphabetic())
        .is_some_and(crate::status_answer::is_arabic_letter)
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
    match intent {
        PersonReplyIntent::Answer => true,
        PersonReplyIntent::RequirementsApprove => matches_requirements_approve(&norm),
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
    let person_text = verify_person_reply(
        tx,
        kind,
        id,
        wait_id,
        project_id,
        message_id,
        intent,
        required_document_sha256,
    )?;
    let msg_id = message_id.trim();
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
    let receipt = tamma_core::redact::sanitize_history_text(&person_text, MAX_TEXT);
    Ok(PersonReply {
        words: person_text,
        receipt,
    })
}

/// A person's chat message verified to answer a wait ([`verify_and_consume_person_reply`]).
pub(crate) struct PersonReply {
    /// Their exact words, as recorded: compared and kept on this computer.
    pub words: String,
    /// The sanitized, clipped copy for the outward tool receipt.
    pub receipt: String,
}

/// Why [`verify_person_reply`] refused a chat message (`data.code`; the other refusals carry
/// none): it was not shown in chat, or the message came before it was.
pub(crate) const REPLY_NOT_SHOWN: &str = "ORC.PERSON_REPLY.NOT_SHOWN";
/// The message is not the person's first reply to what was shown ([`not_first_reply`]).
pub(crate) const REPLY_NOT_FIRST: &str = "ORC.PERSON_REPLY.NOT_FIRST";
/// The message approves another version of the document than the one open now.
pub(crate) const REPLY_OLD_VERSION: &str = "ORC.PERSON_REPLY.OLD_VERSION";
/// More than one decision was open when the person wrote or is open now, or which one is not
/// known.
pub(crate) const REPLY_AMBIGUOUS: &str = "ORC.PERSON_REPLY.AMBIGUOUS";
/// The message already decided something.
pub(crate) const REPLY_USED: &str = "ORC.PERSON_REPLY.USED";

/// Every check of [`verify_and_consume_person_reply`], consuming nothing: the person's words
/// when chat message `message_id` may decide `(kind, id, wait_id)` for `intent`. The
/// requirements thread reads the same gate before it takes an approval word.
#[allow(clippy::too_many_arguments)]
pub(crate) fn verify_person_reply(
    tx: &Connection,
    kind: &str,
    id: &str,
    wait_id: &str,
    project_id: &str,
    message_id: &str,
    intent: PersonReplyIntent,
    required_document_sha256: Option<&str>,
) -> Result<String> {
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
        return Err(WorkflowError::coded(
            ErrorCode::InvalidParams,
            REPLY_NOT_SHOWN,
            "This question has not been shown to the person in main chat yet, so a chat message cannot answer it for them.",
        ));
    };
    let shown_seq = shown["shown_seq"].as_i64().unwrap_or(i64::MAX);
    let seen_seq = body["seen_seq"].as_i64();
    // A message recorded after the question counts as a reply to it (the person may have
    // written it while the question was reaching them); one they wrote before it was shown
    // (`seen_seq`, it waited in the queue) does not.
    let after_shown = msg_seq > shown_seq && seen_seq.is_none_or(|s| s >= shown_seq);
    if !after_shown {
        return Err(WorkflowError::coded(
            ErrorCode::InvalidParams,
            REPLY_NOT_SHOWN,
            "That chat message was sent before this question (or this version) was shown to the person, so it cannot answer it.",
        ));
    }
    if intent.requires_unambiguous_decision() {
        let excused = excused_turn(tx, &shown)?;
        if let Some(why) = not_first_reply(tx, project_id, shown_seq, excused.as_deref(), msg_seq)?
        {
            return Err(WorkflowError::coded(
                ErrorCode::InvalidParams,
                REPLY_NOT_FIRST,
                why,
            ));
        }
    }
    if let Some(expected_sha) = required_document_sha256 {
        let shown_sha = shown["document_sha256"].as_str();
        if expected_sha.is_empty() || shown_sha != Some(expected_sha) {
            return Err(WorkflowError::coded(
                ErrorCode::InvalidParams,
                REPLY_OLD_VERSION,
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
            WorkflowError::coded(
                ErrorCode::InvalidParams,
                REPLY_AMBIGUOUS,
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
            return Err(WorkflowError::coded(
                ErrorCode::InvalidParams,
                REPLY_AMBIGUOUS,
                "More than one question or approval was open in this project when the person wrote (or is open now), so a chat message cannot unambiguously authorize this decision. Ask the person to confirm on the card directly.",
            ));
        }
    }
    if !matches_person_reply_intent(person_text, intent) {
        if intent == PersonReplyIntent::RequirementsApprove {
            return Err(WorkflowError::invalid(NOT_AN_EXACT_APPROVAL));
        }
        return Err(WorkflowError::invalid(
            "That chat message does not clearly authorize or answer this decision. Ask the person again instead of citing an unrelated, negative, or ambiguous message.",
        ));
    }
    if crate::inputs::kept(tx, USED_PERSON_REPLY_SCOPE, msg_id)?.is_some() {
        return Err(WorkflowError::coded(
            ErrorCode::InvalidParams,
            REPLY_USED,
            "That chat message was already used to answer a question.",
        ));
    }
    Ok(person_text.to_owned())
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

/// Whether the turn answering `turn_message_id` asked one of `workflow_id`'s held waits in
/// chat: that turn waits for the person's reply and does not also give them the card.
pub(crate) fn asked_in_chat_this_turn(
    conn: &Connection,
    workflow_id: &str,
    turn_message_id: &str,
) -> Result<bool> {
    for (_, e) in held_where(conn, "workflow_id", workflow_id)? {
        let (kind, id) = (
            e["kind"].as_str().unwrap_or_default(),
            e["id"].as_str().unwrap_or_default(),
        );
        let Some(shown) = crate::inputs::kept(conn, SHOWN_SCOPE, &key(kind, id))?
            .filter(|s| s["wait_id"] == e["wait_id"])
        else {
            continue;
        };
        let asked_by: Option<Option<String>> = conn
            .query_row(
                "SELECT causation_id FROM orc_messages WHERE message_id = ?1",
                [shown["shown_message_id"].as_str().unwrap_or_default()],
                |r| r.get(0),
            )
            .optional()?;
        if asked_by.flatten().as_deref() == Some(turn_message_id) {
            return Ok(true);
        }
    }
    Ok(false)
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
            // Only the hold goes, and first: what the release shows (the card, the work run's
            // sub-thread) reads the wait as the person's. The wait is not answered, so its
            // first showing stays (a decision from chat is the person's first reply after it;
            // [`settled`] clears it).
            crate::inputs::forget(tx, SCOPE, &k)?;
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
        });
        let answered = match answered {
            // A step's command has no card to fall back on: the question goes to the chat again,
            // so the person's next reply is the first one to it. Citing the same old message
            // again does not repeat it (it is from before the new question).
            Err(e)
                if e.data
                    .as_ref()
                    .is_some_and(|d| d["code"] == REPLY_NOT_FIRST) =>
            {
                self.tx(|tx| {
                    let k = key(STEP_COMMAND, ask_id);
                    let Some(held) = crate::inputs::kept(tx, SCOPE, &k)? else {
                        return Ok(());
                    };
                    let wf = crate::engine::load_workflow(tx, workflow_id)?;
                    show_step_command(
                        tx,
                        &wf,
                        ask_id,
                        held["command"].as_str().unwrap_or_default(),
                        held["folder"].as_str().unwrap_or_default(),
                        &now,
                    )
                })?;
                return Err(WorkflowError::coded(
                    ErrorCode::InvalidParams,
                    REPLY_NOT_FIRST,
                    STEP_COMMAND_ASKED_AGAIN,
                ));
            }
            other => other?,
        };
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
mod first_reply_tests {
    use super::*;

    /// A chat message: id, direction, kind, body, and the message it answers.
    type Row = (
        &'static str,
        &'static str,
        &'static str,
        Value,
        Option<&'static str>,
    );

    /// The decision shown (`shown`, caused by `shown_cause`; `stamped`: the turn whose tool
    /// call made a run's note show it), then `rows`, then the person's "approve": whether
    /// `not_first_reply` refuses it.
    fn refused_stamped(shown_cause: Option<&str>, stamped: Option<&str>, rows: Vec<Row>) -> bool {
        refused_held(shown_cause, stamped, rows, None)
    }

    /// [`refused_stamped`], with run `r` holding `held` (its `held_message`) when given.
    fn refused_held(
        shown_cause: Option<&str>,
        stamped: Option<&str>,
        rows: Vec<Row>,
        held: Option<&str>,
    ) -> bool {
        let dir = tempfile::tempdir().unwrap();
        let conn = crate::db::open(&dir.path().join("workflows.sqlite"), "2026-01-01").unwrap();
        if let Some(held) = held {
            conn.execute(
                "INSERT INTO requirements_runs
                 (run_id, workflow_id, engine, project_id, thread_id, wire_thread_id, origin,
                  status, phase, stage, waiting_for, max_rounds, started_at_ms, updated_at_ms)
                 VALUES ('r','desktop-requirements','local','p','t','wire-t','chat','active',
                  'human','approve','person',2,0,0)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO requirements_data (run_id, request, held_message)
                 VALUES ('r', '-', ?1)",
                [held],
            )
            .unwrap();
        }
        let add = |id: &str, direction: &str, kind: &str, body: Value, cause: Option<&str>| {
            conn.execute(
                "INSERT INTO orc_messages (message_id, channel, direction, project_id, kind, body,
                     causation_id, state, created_at)
                 VALUES (?1, 'chat', ?2, 'p', ?3, ?4, ?5, 'handled', '2026-01-01')",
                params![id, direction, kind, body.to_string(), cause],
            )
            .unwrap();
            conn.last_insert_rowid()
        };
        add(
            "trigger",
            "inbound",
            "user",
            json!({"text": "-", "person": true}),
            None,
        );
        let shown = add(
            "shown",
            "outbound",
            "orc",
            json!({"text": "The requirements", "asks": true}),
            shown_cause,
        );
        for (id, direction, kind, body, cause) in rows {
            add(id, direction, kind, body, cause);
        }
        let approve = add(
            "approve",
            "inbound",
            "user",
            json!({"text": "approve", "person": true}),
            None,
        );
        let mut record = json!({"shown_message_id": "shown", "shown_seq": shown});
        if let Some(turn) = stamped {
            record["turn_message_id"] = json!(turn);
        }
        let excused = excused_turn(&conn, &record).unwrap();
        not_first_reply(&conn, "p", shown, excused.as_deref(), approve)
            .unwrap()
            .is_some()
    }

    fn refused(shown_cause: Option<&str>, rows: Vec<Row>) -> bool {
        refused_stamped(shown_cause, None, rows)
    }

    fn person(id: &'static str) -> Row {
        (
            id,
            "inbound",
            "user",
            json!({"text": "make it PDF, not CSV", "person": true}),
            None,
        )
    }

    fn run_reply(body: Value) -> Row {
        ("reply", "outbound", "reply", body, Some("between"))
    }

    /// Shepherd ruling: only the thread's replies on how to answer the approval leave the
    /// person's next message their first reply; any other reply, the run's own included, does not.
    #[test]
    fn only_a_reply_on_how_to_answer_the_approval_keeps_the_next_message_the_first_reply() {
        for (case, kind) in HOW_TO_ANSWER.into_iter().enumerate() {
            let reply = run_reply(json!({"text": "-", "run_id": "r", "reply_kind": kind}));
            assert!(
                !refused(None, vec![person("between"), reply]),
                "case {case}"
            );
        }
        for (case, body) in [
            json!({"text": "-", "run_id": "r", "reply_kind": "change"}),
            json!({"text": "-", "run_id": "r", "reply_kind": "answer"}),
            json!({"text": "-", "run_id": "r", "reply_kind": "ask_after_failed_answer"}),
            json!({"text": "-", "run_id": "r"}),
            json!({"text": "-", "reply_kind": "not_exact"}),
            json!({"text": "-"}),
        ]
        .into_iter()
        .enumerate()
        {
            assert!(
                refused(None, vec![person("between"), run_reply(body)]),
                "case {case}"
            );
        }
        assert!(refused(None, vec![person("between")]), "no reply at all");
    }

    /// Fable #1109 review, M2: the "where does this go?" card excuses the held message only
    /// once it is no longer held. Still held, it may be a change the person waits on, so their
    /// "approve" after it is not their first reply; a held list that cannot be read counts too.
    #[test]
    fn a_message_still_held_behind_the_where_does_this_go_card_is_not_excused() {
        let rows = || {
            vec![
                person("between"),
                run_reply(json!({"text": "-", "run_id": "r", "reply_kind": "ask"})),
            ]
        };
        let held = json!([{"message_id": "between", "text": "-", "person": true}]).to_string();
        assert!(refused_held(None, None, rows(), Some(&held)), "case=held");
        assert!(
            refused_held(None, None, rows(), Some("not json")),
            "case=unreadable"
        );
        let other = json!([{"message_id": "other", "text": "-", "person": true}]).to_string();
        assert!(
            !refused_held(None, None, rows(), Some(&other)),
            "case=routed"
        );
        assert!(!refused_held(None, None, rows(), Some("[]")), "case=empty");
    }

    fn tamma(cause: &'static str, text: &str) -> Row {
        (
            "tamma",
            "outbound",
            "orc",
            json!({"text": text}),
            Some(cause),
        )
    }

    /// Fable H1, M1 and H-A: anything Tamma writes in chat after the question, in any turn but
    /// the one that made the showing, leaves the next message no first reply: its answer to a
    /// held message the person sent on ("Shall I start a second run?"), or a wake-up's "Open a
    /// PR?", even when that turn started before the question.
    #[test]
    fn tamma_writing_in_another_turn_after_the_question_leaves_no_first_reply() {
        let held = run_reply(json!({"text": "-", "run_id": "r", "reply_kind": "ask"}));
        assert!(
            refused(
                None,
                vec![
                    person("between"),
                    held,
                    tamma("between", "Shall I start a second run?")
                ]
            ),
            "Tamma's turn on the held message"
        );
        // The trigger came before the showing, but this turn did not make it.
        assert!(
            refused(Some("trigger"), vec![tamma("wake", "All set.")]),
            "another turn's plain words"
        );
        assert!(
            refused(None, vec![tamma("trigger", "All set.")]),
            "a run's note showed it, and no turn's tool call made that"
        );
        // Another run's wake-up asks in plain words and ends before the reply.
        assert!(
            refused_stamped(
                None,
                Some("trigger"),
                vec![tamma("wake-other-run", "Open a PR?")]
            ),
            "another run's wake-up"
        );
        let unavailable: Row = (
            "tamma",
            "outbound",
            "orc.unavailable",
            json!({"text": "Tamma is not available."}),
            Some("wake"),
        );
        assert!(
            refused(Some("trigger"), vec![unavailable]),
            "orc.unavailable"
        );
    }

    /// Fable H-A and M-A: the turn that made the showing may close with words after it, unless
    /// they carry a question mark (`?`, `؟`); a question written without one is a known limit.
    #[test]
    fn only_the_showing_turns_words_without_a_question_mark_are_excused() {
        assert!(
            !refused(
                Some("trigger"),
                vec![tamma("trigger", "The requirements are above.")]
            ),
            "the asking turn's closing words"
        );
        // Shell-stop: a run's own note showed it, in the turn whose tool call answered the last
        // wait (stamped by that call).
        assert!(
            !refused_stamped(None, Some("trigger"), vec![tamma("trigger", "Moved on.")]),
            "the stamped turn's closing words"
        );
        for (case, text) in ["Open a PR?", "هل أفتح طلب دمج؟"].into_iter().enumerate()
        {
            assert!(
                refused(Some("trigger"), vec![tamma("trigger", text)]),
                "asking turn, case {case}"
            );
            assert!(
                refused_stamped(None, Some("trigger"), vec![tamma("trigger", text)]),
                "stamped turn, case {case}"
            );
        }
    }

    /// Any question in chat after the showing, the showing turn's own included, and a start
    /// proposal's card leave the next message no first reply.
    #[test]
    fn a_later_question_or_proposal_card_leaves_no_first_reply() {
        let ask: Row = (
            "ask2",
            "outbound",
            "orc",
            json!({"text": "Which format?", "asks": true}),
            Some("trigger"),
        );
        assert!(
            refused(Some("trigger"), vec![ask]),
            "the same turn's chat.ask"
        );
        let card: Row = (
            "card",
            "outbound",
            "start.proposal",
            json!({"proposal_id": "x"}),
            None,
        );
        assert!(
            refused(Some("trigger"), vec![card]),
            "a start proposal's card"
        );
    }

    /// A tool call stamps its turn only on the showings it made with no cause of their own (a
    /// run's note), of the workflow it named, in its project: an older showing, one a turn
    /// asked itself, another workflow's (a background run posting while the call ran, Fable
    /// #1109 L9) and another project's keep theirs; a call naming no workflow stamps nothing.
    #[test]
    fn a_tool_call_stamps_only_the_causeless_showings_it_made() {
        let dir = tempfile::tempdir().unwrap();
        let conn = crate::db::open(&dir.path().join("workflows.sqlite"), "2026-01-01").unwrap();
        for (run, workflow) in [
            ("old", "wf"),
            ("note", "wf"),
            ("asked", "wf"),
            ("background", "wf-other"),
            ("elsewhere", "wf"),
        ] {
            conn.execute(
                "INSERT INTO dev_runs (run_id, kind, workflow_id, engine, work_workflow_id,
                     project_id, thread_id, wire_thread_id, origin, status, phase, stage,
                     waiting_for, started_at_ms, updated_at_ms)
                 VALUES (?1, 'coding', 'desktop-coding', 'local', ?2, 'p', 't', 'wire-t',
                     'chat', 'active', 'human', 'code', 'person', 0, 0)",
                params![run, workflow],
            )
            .unwrap();
        }
        let add = |id: &str, cause: Option<&str>| {
            conn.execute(
                "INSERT INTO orc_messages (message_id, channel, direction, project_id, kind, body,
                     causation_id, state, created_at)
                 VALUES (?1, 'chat', 'outbound', 'p', 'devrun', '{}', ?2, 'handled', '2026-01-01')",
                params![id, cause],
            )
            .unwrap();
            conn.last_insert_rowid()
        };
        let show_in = |project: &str, run: &str, msg: &str, seq: i64| {
            let e = json!({"wait_id": "w", "project_id": project, "shown_message_id": msg, "shown_seq": seq});
            crate::inputs::keep(&conn, SHOWN_SCOPE, &key("devrun", run), &e).unwrap();
        };
        let show = |run: &str, msg: &str, seq: i64| show_in("p", run, msg, seq);
        let old = add("old", None);
        show("old", "old", old);
        let before = last_seq(&conn).unwrap();
        let note = add("note", None);
        show("note", "note", note);
        let asked = add("asked", Some("other-turn"));
        show("asked", "asked", asked);
        let background = add("background", None);
        show("background", "background", background);
        let elsewhere = add("elsewhere", None);
        show_in("p2", "elsewhere", "elsewhere", elsewhere);
        stamp_showings(&conn, before, "turn-none", "p", None).unwrap();
        stamp_showings(&conn, before, "turn", "p", Some("wf")).unwrap();
        let turn = |run: &str| {
            let e = crate::inputs::kept(&conn, SHOWN_SCOPE, &key("devrun", run))
                .unwrap()
                .unwrap();
            excused_turn(&conn, &e).unwrap()
        };
        assert_eq!(turn("note").as_deref(), Some("turn"), "the call's note");
        assert_eq!(turn("old"), None, "an older showing");
        assert_eq!(turn("asked").as_deref(), Some("other-turn"), "an asked one");
        assert_eq!(turn("background"), None, "another workflow's");
        assert_eq!(turn("elsewhere"), None, "another project's");
    }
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

    /// Only an explicit approval word as the whole message approves ("approve", "I approve",
    /// bare "موافق"): an agreeing phrase, a negation, a question, a change or any clause after
    /// the word never reads as approval as-is.
    #[test]
    fn approve_approves_only_as_the_whole_message() {
        let approves =
            |t: &str| matches_person_reply_intent(t, PersonReplyIntent::RequirementsApprove);
        for (case, yes) in [
            "approve",
            "Approved.",
            "  I Approve! ",
            "موافق",
            "أوافق",
            "اعتمد",
        ]
        .into_iter()
        .enumerate()
        {
            assert!(approves(yes), "case {case}");
        }
        for (case, no) in [
            // Agreeing, but no approval word on its own.
            "Approve as described",
            "approve as written",
            "approve it",
            "yes, approve",
            "yes, go ahead",
            "looks good",
            "LGTM",
            "ship it",
            "agreed",
            "don't approve as written",
            "do not approve as described",
            "approve as written? not yet",
            "approve but change X",
            "approve as written but change the time zone",
            "1. Approve as described\n2. Use UTC",
            // An approval phrase with any clause after it.
            "Approve: no",
            "Approve - not yet",
            "approve. not really",
            "Approve with both choices: use UTC",
            "Approve: use the original series order",
            "موافق: لا تعتمد",
            "موافق، بس غيّر الاسم",
            "اعتمد: لا",
            // Natural yes, no, and yes-but: none approves by itself.
            "yes, looks good, go ahead",
            "تمام، كمّل",
            "no, not yet",
            "لا، مش الآن",
            "yes but rename the file",
            "تمام بس غيّر الاسم",
        ]
        .into_iter()
        .enumerate()
        {
            assert!(!approves(no), "case {case}");
        }
        // Quotes, guillemets and alef forms are not part of the word.
        for (case, yes) in [
            "\"approve\"",
            "“Approved.”",
            "«موافق»",
            "اوافق",
            "'I approve'",
            "approve!",
        ]
        .into_iter()
        .enumerate()
        {
            assert!(is_exact_approval(yes), "case {case}");
        }
        // Only one full stop or exclamation mark ends it: a comma or "..." leaves it open.
        for (case, no) in ["approve,", "approve...", "موافق،", "approve!!"]
            .into_iter()
            .enumerate()
        {
            assert!(!is_exact_approval(no), "case {case}");
            assert!(near_approval(no), "case {case}");
        }
        for (case, near) in [
            "Yes, approve as described",
            "Looks good",
            "نعم، موافق",
            "إعتمد تمام",
        ]
        .into_iter()
        .enumerate()
        {
            assert!(near_approval(near), "case {case}");
        }
        for (case, not_near) in [
            "I want changes",
            "CSV",
            "Drop the PDF criterion",
            "is this the plan",
            "it is the requirements",
            "is it",
        ]
        .into_iter()
        .enumerate()
        {
            assert!(!near_approval(not_near), "case {case}");
        }
        for (case, near) in [
            "Looks good to me",
            "I approve these requirements",
            "ship it",
            "go ahead, thank you",
        ]
        .into_iter()
        .enumerate()
        {
            assert!(only_agreeing_words(near), "case {case}");
        }
    }

    /// #1109 review (Fable, LOW 9 and MEDIUM 3): the language is the first letter's, and a
    /// suggested answer that starts with an approval word is one.
    #[test]
    fn language_goes_by_the_first_letter_and_options_by_their_first_word() {
        assert!(reads_arabic("«هل توافق على متطلبات CSV؟»"));
        assert!(reads_arabic("2. هل توافق؟"));
        assert!(!reads_arabic("Approve the «موافق» list?"));
        assert!(!reads_arabic("123 ؟"));
        assert_eq!(plain_alef("أوافق إذن آخر"), "اوافق اذن اخر");
        for (case, yes) in [
            "Approve as described",
            "approve",
            "Approved.",
            "موافق على كل شيء",
            "اوافق",
        ]
        .into_iter()
        .enumerate()
        {
            assert!(starts_with_approval_word(yes), "case {case}");
        }
        for (case, no) in [
            "Approver list",
            "I want changes (I'll explain)",
            "approvals later",
            "أريد تغييرات",
        ]
        .into_iter()
        .enumerate()
        {
            assert!(!starts_with_approval_word(no), "case {case}");
        }
    }

    /// #1109 review (Fable, MEDIUM 2 and LOW 12): `chat.ask` may put a held wait to the person
    /// only in the run's own project, and never an issue filing, which is decided on its card.
    #[test]
    fn a_held_wait_is_asked_in_chat_only_in_its_project_and_never_when_card_only() {
        let dir = tempfile::tempdir().unwrap();
        let conn = crate::db::open(&dir.path().join("workflows.sqlite"), "2026-01-01").unwrap();
        let held = |id: &str, card_only: bool| {
            crate::inputs::keep(
                &conn,
                SCOPE,
                &key(DEVRUN, id),
                &json!({"kind": DEVRUN, "id": id, "wait_id": format!("wait-{id}"),
                    "workflow_id": format!("wf-{id}"), "project_id": "proj",
                    "message_id": "m-1", "note": "", "task": null, "card_only": card_only}),
            )
            .unwrap();
        };
        held("a", false);
        held("b", true);
        assert!(matches!(
            held_for_ask(&conn, "proj", "wf-a", "wait-a").unwrap(),
            ForAsk::Held(_)
        ));
        assert!(matches!(
            held_for_ask(&conn, "other", "wf-a", "wait-a").unwrap(),
            ForAsk::NotHeld
        ));
        assert!(matches!(
            held_for_ask(&conn, "proj", "wf-a", "wait-b").unwrap(),
            ForAsk::NotHeld
        ));
        assert!(matches!(
            held_for_ask(&conn, "proj", "wf-b", "wait-b").unwrap(),
            ForAsk::CardOnly
        ));
    }
}
