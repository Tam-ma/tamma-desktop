//! Engine 15: a Tamma AI run's wait (the issue cycle's asks) with an option the flow flags
//! `orchestrator` goes to the Orchestrator first, on any run (here a person's own run, not one
//! the Orchestrator started). It sees only the flagged options, plus giving the person the card;
//! it may pick only a flagged one. A wait with no flagged option reaches the person as before.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use rusqlite::Connection;
use serde_json::{json, Value};
use tamma_workflows::ports::{ChatReply, ToolCall};
use tamma_workflows::requirements::WaitChoice;
use tamma_workflows::service::{CloudPlanner, CloudWait};
use tamma_workflows::{engine::WorkflowRow, Result, Workflows};

const RUN: &str = "server-run";
const CHILD: &str = "server-child";
const WAIT: &str = "wait-checks-7";

/// An answer the host sent: run, wait, choice and note.
type Answer = (String, String, String, Option<String>);

/// A Brain host whose run (`RUN`) waits at `verify` in its child (`CHILD`). Its statuses run
/// out after a few polls (the daemon is stopping), so the drive ends and leaves the wait open.
struct Brain {
    statuses: Mutex<VecDeque<&'static str>>,
    wait: Mutex<Option<CloudWait>>,
    started: Mutex<Option<WorkflowRow>>,
    holds: Mutex<Vec<(String, String, bool)>>,
    answers: Mutex<Vec<Answer>>,
    /// Reading the wait fails (Tamma AI cannot be reached).
    unreadable: Mutex<bool>,
}

impl Brain {
    fn new(flagged: &[&str]) -> Arc<Self> {
        let choice = |id: &str, label: &str| {
            WaitChoice::new(id, label).for_orchestrator(flagged.contains(&id))
        };
        Arc::new(Brain {
            statuses: Mutex::new(["awaiting_human"; 3].into_iter().collect()),
            wait: Mutex::new(Some(CloudWait {
                run_id: CHILD.into(),
                wait_id: WAIT.into(),
                stage_id: "verify".into(),
                question: "The change still fails the done checks. Allow one more repair round?"
                    .into(),
                options: vec![
                    choice("repair", "Allow one more repair round"),
                    choice("abort", "Cancel request"),
                ],
            })),
            started: Mutex::new(None),
            holds: Mutex::new(Vec::new()),
            answers: Mutex::new(Vec::new()),
            unreadable: Mutex::new(false),
        })
    }

    fn holds(&self) -> Vec<(String, String, bool)> {
        self.holds.lock().unwrap().clone()
    }
}

impl CloudPlanner for Brain {
    fn enabled(&self) -> Result<bool> {
        Ok(true)
    }
    fn validate_request(&self, _: &str) -> Result<()> {
        Ok(())
    }
    fn start(&self, row: &WorkflowRow, _: &str) -> Result<String> {
        *self.started.lock().unwrap() = Some(row.clone());
        Ok(RUN.into())
    }
    fn status(&self, _: &str) -> Result<String> {
        match self.statuses.lock().unwrap().pop_front() {
            Some(s) => Ok(s.to_owned()),
            None => Err(tamma_workflows::WorkflowError::coded(
                tamma_core::ErrorCode::Conflict,
                tamma_workflows::ports::DAEMON_STOPPING,
                "Restart",
            )),
        }
    }
    fn cancel(&self, _: &str) -> Result<()> {
        Ok(())
    }
    fn orchestrator_wait(&self, run_id: &str) -> Result<Option<CloudWait>> {
        assert_eq!(run_id, RUN, "asked under the run the work drives");
        if *self.unreadable.lock().unwrap() {
            return Err(tamma_workflows::WorkflowError::coded(
                tamma_core::ErrorCode::Internal,
                "BRAIN.UNREACHABLE",
                "Tamma AI cannot be reached.",
            ));
        }
        Ok(self
            .wait
            .lock()
            .unwrap()
            .clone()
            .filter(|w| w.options.iter().any(|o| o.orchestrator)))
    }
    fn hold_wait(&self, run_id: &str, wait_id: &str, held: bool) -> bool {
        self.holds
            .lock()
            .unwrap()
            .push((run_id.into(), wait_id.into(), held));
        self.wait.lock().unwrap().is_some()
    }
    fn answer_wait(
        &self,
        run_id: &str,
        wait_id: &str,
        choice: &str,
        note: Option<&str>,
    ) -> Result<()> {
        // Takes every answer: what is refused is refused by the code under test.
        self.answers.lock().unwrap().push((
            run_id.into(),
            wait_id.into(),
            choice.into(),
            note.map(str::to_owned),
        ));
        *self.wait.lock().unwrap() = None;
        Ok(())
    }
}

type Woken = Arc<Mutex<Vec<(String, String)>>>;

/// A person's own issue-cycle run on Tamma AI (started by `local:test`, not the Orchestrator).
fn start(
    h: &common::Harness,
    repo: &std::path::Path,
    brain: Arc<Brain>,
) -> (Workflows, String, Woken) {
    start_as(h, repo, brain, "local:test")
}

/// [`start`] by `principal`.
fn start_as(
    h: &common::Harness,
    repo: &std::path::Path,
    brain: Arc<Brain>,
    principal: &str,
) -> (Workflows, String, Woken) {
    let wf = h.open();
    let woken: Woken = Arc::default();
    let sink = woken.clone();
    wf.set_waker(Arc::new(move |project: String, message: String| {
        sink.lock().unwrap().push((project, message));
    }));
    wf.set_cloud_planner(brain.clone());
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    let _ = wf.workflow_start(
        json!({"definition_id":"tamma-ai.issue-to-pr","repo_path":repo,
            "project_id":"shop","brief":"Add the invoice export.","test_command":["cargo","test"]}),
        principal,
    );
    let id = brain
        .started
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .workflow_id
        .clone();
    (wf, id, woken)
}

/// The `run.asks` wake-ups recorded for `shop`: (message id, body).
fn ask_wakes(h: &common::Harness) -> Vec<(String, Value)> {
    let db = Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let mut stmt = db
        .prepare(
            "SELECT message_id, body FROM orc_messages
             WHERE project_id = 'shop' AND channel = 'trigger' AND kind = 'run.asks' ORDER BY seq",
        )
        .unwrap();
    stmt.query_map([], |r| {
        let body: String = r.get(1)?;
        Ok((r.get(0)?, serde_json::from_str(&body).unwrap()))
    })
    .unwrap()
    .collect::<std::result::Result<_, _>>()
    .unwrap()
}

/// The person-facing "Tamma AI is waiting for your answer" notes, by run.
fn waiting_notes(h: &common::Harness) -> Vec<String> {
    h.events_of("ORC.MESSAGE.APPENDED")
        .into_iter()
        .filter(|m| m["kind"] == "tamma_ai.waiting")
        .map(|m| m["runId"].as_str().unwrap().to_owned())
        .collect()
}

/// Whether no Tamma AI question text (the wait's question or an option label) is in the
/// workflow store: those are never stored on this computer.
fn stores_no_question(h: &common::Harness) -> bool {
    let bytes = std::fs::read(h.config().dir.join("workflows.sqlite")).unwrap_or_default();
    let wal = std::fs::read(h.config().dir.join("workflows.sqlite-wal")).unwrap_or_default();
    [
        "still fails the done checks",
        "Allow one more repair round",
        "Cancel request",
    ]
    .iter()
    .all(|t| {
        ![&bytes, &wal]
            .iter()
            .any(|b| b.windows(t.len()).any(|w| w == t.as_bytes()))
    })
}

/// The prompt of the Orchestrator's turn for wake-up `message_id`.
fn wake_prompt(h: &common::Harness, message_id: &str) -> String {
    h.chat
        .calls()
        .into_iter()
        .find(|c| c.message_id == message_id)
        .map(|c| c.prompt)
        .unwrap_or_default()
}

fn orc_says(h: &common::Harness, text: &str, tool_calls: Vec<ToolCall>) {
    h.chat.push(ChatReply {
        models: Default::default(),
        text: text.into(),
        tool_calls,
        provider_instance_id: Some("scripted".into()),
        output_tokens: 1,
    });
}

fn answer(work: &str, choice: &str) -> ToolCall {
    ToolCall {
        tool: "workflow.answer".into(),
        args: json!({"workflow_id": work, "choice": choice, "note": "The checks name one failing test."}),
    }
}

#[test]
fn an_issue_cycle_wait_with_a_flagged_option_asks_the_orchestrator_first() {
    let (h, repo) = common::Harness::new().with_git();
    let brain = Brain::new(&["repair"]);
    let (wf, work, woken) = start(&h, &repo, brain.clone());

    // Held for the Orchestrator: hidden from the person, no "waiting for you" note, and the
    // Orchestrator of the run's project is woken with only the flagged option.
    assert_eq!(brain.holds()[0], (CHILD.into(), WAIT.into(), true));
    assert!(
        waiting_notes(&h).is_empty(),
        "a held wait left a waiting-for-you note"
    );
    let wakes = ask_wakes(&h);
    assert_eq!(wakes.len(), 1, "held once, not once per poll");
    let (message_id, body) = &wakes[0];
    assert_eq!(
        woken.lock().unwrap().as_slice(),
        [("shop".to_owned(), message_id.clone())]
    );
    let ask = &body["ask"];
    assert_eq!(ask["kind"], "brain");
    assert_eq!(ask["run_id"], CHILD);
    assert_eq!(ask["wait_id"], WAIT);
    assert_eq!(ask["options"], json!(["repair", "ask_person"]));
    assert_eq!(ask["flagged"], true);
    assert!(stores_no_question(&h), "a Tamma AI question was stored");
    let text = body["text"].as_str().unwrap();
    assert!(
        text.contains("pick only these options: repair"),
        "the Orchestrator is not told it may pick only the flagged option"
    );

    // An unflagged option is refused; the flagged one is sent as the Orchestrator's answer.
    orc_says(&h, "Stopping it.", vec![answer(&work, "abort")]);
    orc_says(&h, "Another repair round.", vec![answer(&work, "repair")]);
    orc_says(&h, "Done.", vec![]);
    let out = wf.orc_wake("shop", message_id).unwrap();
    // The turn reads the question live: the flagged option's label, never the other's.
    let prompt = wake_prompt(&h, message_id);
    assert!(
        prompt.contains("Allow one more repair round?") && prompt.contains("repair (Allow"),
        "the turn does not show the question and the flagged option"
    );
    assert!(
        !prompt.contains("Cancel request"),
        "an unflagged option is offered"
    );
    assert!(stores_no_question(&h), "a Tamma AI question was stored");
    let results = out["tool_results"].as_array().unwrap();
    assert_eq!(
        results[0]["status"], "failed",
        "the unflagged answer was not refused"
    );
    assert!(
        results[0]["reason"]
            .as_str()
            .unwrap()
            .contains("Only the person can give this answer"),
        "the unflagged answer was refused for another reason"
    );
    assert_eq!(
        results[1]["status"], "completed",
        "the flagged answer did not complete"
    );
    assert_eq!(
        results[1]["result"]["answered_by"], "orchestrator",
        "the flagged answer was not recorded as the Orchestrator's"
    );
    assert_eq!(
        brain.answers.lock().unwrap().as_slice(),
        [(
            CHILD.to_owned(),
            WAIT.to_owned(),
            "repair".to_owned(),
            Some("The checks name one failing test.".to_owned())
        )]
    );
    // Answered: nothing was given to the person.
    assert!(waiting_notes(&h).is_empty());
    assert!(brain.holds().iter().all(|(_, _, held)| *held));
}

#[test]
fn the_orchestrator_can_give_the_person_the_card_with_every_option() {
    let (h, repo) = common::Harness::new().with_git();
    let brain = Brain::new(&["repair"]);
    let (wf, work, _) = start(&h, &repo, brain.clone());
    let (message_id, _) = ask_wakes(&h).remove(0);
    orc_says(
        &h,
        "This is the person's call.",
        vec![answer(&work, "ask_person")],
    );
    orc_says(&h, "I gave it to you.", vec![]);
    let out = wf.orc_wake("shop", &message_id).unwrap();
    assert_eq!(
        out["tool_results"][0]["status"], "completed",
        "ask_person did not complete"
    );
    assert_eq!(
        out["tool_results"][0]["result"]["questions_given_to_person"], 1,
        "ask_person did not give the person the question"
    );
    // Shown again, with the note that the run waits for them; nothing was answered.
    assert_eq!(
        brain.holds().last().unwrap(),
        &(CHILD.into(), WAIT.into(), false)
    );
    assert_eq!(waiting_notes(&h), [RUN]);
    assert!(brain.answers.lock().unwrap().is_empty());
    // Given to the person, it is never held again (a later drive polls it again).
    brain.statuses.lock().unwrap().push_back("awaiting_human");
    let _ = wf.drive(&work);
    assert!(brain.statuses.lock().unwrap().is_empty(), "polled again");
    assert_eq!(ask_wakes(&h).len(), 1);
}

#[test]
fn a_wait_without_a_flagged_option_goes_to_the_person_as_before() {
    let (h, repo) = common::Harness::new().with_git();
    let brain = Brain::new(&[]);
    let (_wf, _work, woken) = start(&h, &repo, brain.clone());
    assert!(ask_wakes(&h).is_empty());
    assert!(woken.lock().unwrap().is_empty());
    assert!(brain.holds().is_empty());
    assert_eq!(waiting_notes(&h), [RUN]);
}

/// On the Orchestrator's own run nothing checks a hold in front: the Brain wait's own check
/// (`brain_answer`, re-read live) refuses an option the flow did not flag, and nothing is sent.
#[test]
fn on_its_own_run_the_orchestrator_still_picks_only_a_flagged_option_of_a_brain_wait() {
    let (h, repo) = common::Harness::new().with_git();
    let brain = Brain::new(&["repair"]);
    let (wf, work, _) = start_as(&h, &repo, brain.clone(), "orc:shop:orc-test");
    let (message_id, _) = ask_wakes(&h).remove(0);
    orc_says(&h, "Stopping it.", vec![answer(&work, "abort")]);
    orc_says(&h, "Done.", vec![]);
    let out = wf.orc_wake("shop", &message_id).unwrap();
    let results = out["tool_results"].as_array().unwrap();
    assert_eq!(
        results[0]["status"], "failed",
        "the unflagged answer was not refused"
    );
    assert!(
        results[0]["reason"]
            .as_str()
            .unwrap()
            .contains("Only the person can give this answer"),
        "the unflagged answer was refused for another reason"
    );
    assert!(brain.answers.lock().unwrap().is_empty());
}

/// A person's chat reply is not passed on to a Tamma AI run's wait: that is answered on its
/// card.
#[test]
fn a_persons_chat_reply_is_not_passed_on_to_a_brain_wait() {
    let (h, repo) = common::Harness::new().with_git();
    let brain = Brain::new(&["repair"]);
    let (wf, work, _) = start(&h, &repo, brain.clone());
    let (message_id, _) = ask_wakes(&h).remove(0);
    orc_says(
        &h,
        "Passing their answer on.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": "repair", "person_message_id": "m-person-1"}),
        }],
    );
    orc_says(&h, "Done.", vec![]);
    let out = wf.orc_wake("shop", &message_id).unwrap();
    let results = out["tool_results"].as_array().unwrap();
    assert_eq!(
        results[0]["status"], "failed",
        "the chat reply was not refused"
    );
    assert!(
        results[0]["reason"]
            .as_str()
            .unwrap()
            .contains("answered on its card by the person"),
        "the chat reply was refused for another reason"
    );
    assert!(brain.answers.lock().unwrap().is_empty());
}

/// The question was answered elsewhere before the Orchestrator woke: its turn is told so, and
/// shows no question.
#[test]
fn a_held_question_answered_before_the_wake_is_shown_as_no_longer_open() {
    let (h, repo) = common::Harness::new().with_git();
    let brain = Brain::new(&["repair"]);
    let (wf, _, _) = start(&h, &repo, brain.clone());
    let (message_id, _) = ask_wakes(&h).remove(0);
    *brain.wait.lock().unwrap() = None;
    orc_says(&h, "Nothing to do.", vec![]);
    wf.orc_wake("shop", &message_id).unwrap();
    let prompt = wake_prompt(&h, &message_id);
    assert!(
        prompt.contains("no longer open"),
        "the turn is not told the question is no longer open"
    );
    assert!(
        !prompt.contains("Allow one more repair round"),
        "a closed question was shown"
    );
}

/// Tamma AI cannot be reached as the Orchestrator wakes: it is told not to answer blind.
#[test]
fn a_held_question_that_cannot_be_read_tells_the_orchestrator_not_to_answer_blind() {
    let (h, repo) = common::Harness::new().with_git();
    let brain = Brain::new(&["repair"]);
    let (wf, _, _) = start(&h, &repo, brain.clone());
    let (message_id, _) = ask_wakes(&h).remove(0);
    *brain.unreadable.lock().unwrap() = true;
    orc_says(&h, "I will wait.", vec![]);
    wf.orc_wake("shop", &message_id).unwrap();
    let prompt = wake_prompt(&h, &message_id);
    assert!(
        prompt.contains("could not be reached") && prompt.contains("ask_person"),
        "the turn is not told the question could not be read"
    );
}
