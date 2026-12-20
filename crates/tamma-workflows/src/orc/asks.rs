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
/// Who answered, as events and receipts record it.
pub(crate) const BY: &str = "orchestrator";
/// The wake-up's kind.
pub(crate) const WAKE_KIND: &str = "run.asks";
/// Why the woken turn cannot start another run for the same work.
const REASON: &str = "This run is still open and waits on a question held for you. Answer it with workflow.answer, or give it to the person with workflow.ask_person.";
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
        "\nAnswer it yourself with workflow.answer (workflow_id {wf_id}, choice one of [{options}], and answers [{{question_id, answer}}] or note with your guidance) whenever the request, the run's documents or your own knowledge settle it; the run goes on at once. When answering any detail the person did not specify, never invent extra blocking or rejection rules that narrow an explicit rule or rejection list in the original request. Only when a decision is genuinely the person's (a product choice only they can make), ask them in chat with chat.ask (passing structured questions and suggested options) and pass their answer on with workflow.answer, or give them the card with workflow.ask_person (workflow_id {wf_id}). Never tell the person to answer a card for you.",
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

/// Drops the hold on `(kind, id)`: it was answered.
pub(crate) fn settled(conn: &Connection, kind: &str, id: &str) -> Result<()> {
    crate::inputs::forget(conn, SCOPE, &key(kind, id))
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

/// The one ask of `workflow_id` the Orchestrator may answer (`run_id` picks among several):
/// a coding or debugging run's wait (not a hand-off to debugging, which answers itself), a
/// requirements wait, or the card of a coding or debugging run that stopped, held for it or
/// already shown to the person. Nothing else: no governance change, peer message, not-done
/// confirmation or `always_escalate` gate is ever found here.
fn target(conn: &Connection, workflow_id: &str, run_id: Option<&str>) -> Result<Option<Target>> {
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
        // A broken agent shell is the person's to check before trying again.
        if let Some(wait) = row.wait.as_ref().filter(|w| {
            row.phase == crate::requirements::store::phase::HUMAN
                && row.waiting_for == "human"
                && w.reason_code.as_deref() != Some(crate::devruns::shell::CANNOT_RUN_COMMANDS)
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
        let found = self.read(|c| {
            // Only the Orchestrator's own run, never a person's or a schedule's occurrence.
            let Some(wf) = mediating_run(c, true, Some(workflow_id))? else {
                return Err(WorkflowError::invalid(
                    "This run is not yours: its questions are the person's to answer.",
                ));
            };
            let found = target(c, workflow_id, args["run_id"].as_str())?;
            if let (Some(found), Some(written)) = (&found, written) {
                written_before(c, &wf.project_id, written, found.wait())?;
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
                let v = self.devruns_answer(raw, principal, BY)?;
                Ok(json!({"answered": DEVRUN, "run_id": run_id, "answered_by": BY, "run": v}))
            }
            Target::Requirements(run_id, wait_id) => {
                let choice = choice.ok_or_else(|| WorkflowError::invalid("choice is required"))?;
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
                let v = self.requirements_answer_by(&run_id, &wait_id, &choice, args, note, BY)?;
                Ok(json!({"answered": REQUIREMENTS, "run_id": run_id, "answered_by": BY, "run": v}))
            }
            Target::Escalation(bookmark) => {
                let choice = choice.unwrap_or_else(|| "request_revision".into());
                self.answer_escalation(workflow_id, &bookmark, &choice, note, principal)
            }
        }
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
