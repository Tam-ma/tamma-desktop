//! #1290: a run failed, one of Tamma's wake-ups asked the person how to go on, and another
//! wake-up started the work again seconds later without an answer. The person's open question
//! (or start card) comes first now: checked in the transaction that starts or resumes the run.
//!
//! Two turns at once are put in order by a gate, never by a wait: [`Meanwhile`] runs the other
//! turn while the model of the first one is answering.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use common::Harness;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use tamma_workflows::engine::WorkflowRow;
use tamma_workflows::ports::{ChatModel, ChatReply, ChatRequest, PortError, ToolCall};
use tamma_workflows::{WorkflowError, Workflows};

const ORC: &str = "orc:proj:orc-test";
const PERSON: &str = "local:test";

type Then = Box<dyn FnOnce() + Send>;
/// One way the person sets work going.
type Way = fn(&Setup);

/// Answers as scripted, and runs what the test set while the next answer is written.
#[derive(Default)]
struct Meanwhile {
    scripted: Arc<tamma_workflows::ports::ScriptedChat>,
    then: Mutex<Option<Then>>,
}

impl std::fmt::Debug for Meanwhile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Meanwhile")
    }
}

impl ChatModel for Meanwhile {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        let reply = self.scripted.reply(req);
        let then = self.then.lock().unwrap().take();
        if let Some(then) = then {
            then();
        }
        reply
    }
}

struct Setup {
    h: Harness,
    repo: PathBuf,
    wf: Arc<Workflows>,
    chat: Arc<Meanwhile>,
    woken: Arc<Mutex<Vec<String>>>,
}

fn open(h: &Harness, repo: &Path) -> (Arc<Workflows>, Arc<Meanwhile>, Arc<Mutex<Vec<String>>>) {
    let chat = Arc::new(Meanwhile {
        scripted: h.chat.clone(),
        then: Mutex::default(),
    });
    let mut cfg = h.config();
    cfg.ports.chat = chat.clone();
    let events = h.events.clone();
    let wf = Workflows::open(
        cfg,
        Arc::new(move |e: &tamma_workflows::WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    wf.confirm_caller_test_commands_for_tests();
    h.seed_finished_tutorial();
    let woken: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = woken.clone();
    wf.set_waker(Arc::new(move |_, message| {
        sink.lock().unwrap().push(message)
    }));
    let folder = repo.to_path_buf();
    wf.set_project_folder(Arc::new(move |_| Ok(Some(folder.clone()))));
    (Arc::new(wf), chat, woken)
}

fn setup() -> Setup {
    let (h, repo) = Harness::new().with_git();
    let (wf, chat, woken) = open(&h, &repo);
    wf.governance_dial_set(json!({"value": 100}), PERSON)
        .unwrap();
    Setup {
        h,
        repo,
        wf,
        chat,
        woken,
    }
}

fn call(tool: &str, args: Value) -> ToolCall {
    ToolCall {
        tool: tool.into(),
        args,
    }
}

fn says(tool_calls: Vec<ToolCall>) -> ChatReply {
    ChatReply {
        models: Default::default(),
        text: String::new(),
        tool_calls,
        provider_instance_id: Some("scripted".into()),
        output_tokens: 1,
    }
}

fn ask() -> ToolCall {
    call("chat.ask", json!({"question": "How should this go on?"}))
}

fn start() -> ToolCall {
    call(
        "workflow.start",
        json!({"definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-1"}),
    )
}

/// A start that needs the person's card: its test command was never confirmed.
fn start_on_card() -> ToolCall {
    call(
        "workflow.start",
        json!({"definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-1", "test_command": ["true"]}),
    )
}

fn run_schedule() -> ToolCall {
    call("schedule.run_now", json!({"schedule_id": "nightly"}))
}

fn resume(run: &str) -> ToolCall {
    call("workflow.resume", json!({"workflow_id": run}))
}

impl Setup {
    fn db(&self) -> Connection {
        Connection::open(self.h.base.join("state/workflows/workflows.sqlite")).unwrap()
    }

    /// A run of the Orchestrator's that fails cleanly at its first step. Returns its id.
    fn failed_run(&self) -> String {
        let status = self
            .wf
            .workflow_start(
                json!({
                    "definition_id": "adl.issue-to-pr", "project_id": "proj",
                    "repo_path": self.repo, "base_ref": "refs/heads/does-not-exist",
                    "input": {"original_request": "Fix the duration parser"},
                }),
                ORC,
            )
            .unwrap();
        assert_eq!(status["status"], "failed", "{status}");
        status["workflow_id"].as_str().unwrap().to_owned()
    }

    /// The wake-ups recorded for the failures of `run`, in order.
    fn wakes(&self, run: &str) -> Vec<String> {
        self.db()
            .prepare(
                "SELECT message_id FROM orc_messages WHERE channel = 'trigger'
                 AND kind = 'run.failed' AND json_extract(body, '$.workflow_id') = ?1 ORDER BY seq",
            )
            .unwrap()
            .query_map([run], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// Another failure of `run`, recorded before anyone read about the first one.
    fn second_wake(&self, run: &str) -> String {
        let id = format!("{}-again", self.wakes(run)[0]);
        self.db()
            .execute(
                "INSERT INTO orc_messages (message_id, channel, direction, project_id, kind, body,
                    correlation_id, causation_id, state, created_at)
                 SELECT ?2, channel, direction, project_id, kind, body, correlation_id,
                        causation_id, 'recorded', created_at
                 FROM orc_messages WHERE message_id = ?1",
                params![self.wakes(run)[0], id],
            )
            .unwrap();
        id
    }

    /// A wake-up that names no run (a watch the person set up).
    fn watch_wake(&self, id: &str) -> String {
        self.db()
            .execute(
                "INSERT INTO orc_messages (message_id, channel, direction, project_id, kind, body,
                    state, created_at)
                 VALUES (?1, 'trigger', 'inbound', 'proj', 'watch.fired',
                    '{\"text\":\"Something changed.\"}', 'recorded', '2026-11-28T00:00:00Z')",
                [id],
            )
            .unwrap();
        id.to_owned()
    }

    fn state(&self, message: &str) -> (String, Value) {
        self.db()
            .query_row(
                "SELECT state, body FROM orc_messages WHERE message_id = ?1",
                [message],
                |r| Ok((r.get(0)?, r.get::<_, String>(1)?)),
            )
            .map(|(s, b)| (s, serde_json::from_str(&b).unwrap()))
            .unwrap()
    }

    fn runs(&self) -> usize {
        self.db()
            .query_row("SELECT COUNT(*) FROM workflows", [], |r| r.get::<_, i64>(0))
            .unwrap()
            .try_into()
            .unwrap()
    }

    fn resumes(&self) -> usize {
        self.h.events_of("WORKFLOW.RUN.RESUMED").len()
    }

    fn cards(&self, state: &str) -> usize {
        self.db()
            .query_row(
                "SELECT COUNT(*) FROM orc_messages WHERE kind = 'start.proposal' AND state = ?1",
                [state],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
            .try_into()
            .unwrap()
    }

    fn wake(&self, message: &str, reply: Vec<ToolCall>) -> Value {
        self.h.chat.push(says(reply));
        self.wf.orc_wake("proj", message).unwrap()
    }

    /// The person writes, in Tamma Desktop.
    fn person(&self, text: &str, reply: Vec<ToolCall>) -> Value {
        self.h.chat.push(says(reply));
        self.wf
            .orc_project_chat_from(
                json!({"text": text, "project_id": "proj"}),
                PERSON,
                Some(("proj".into(), self.repo.to_string_lossy().into_owned())),
                true,
            )
            .unwrap()
    }
}

/// The start or resume at `at` was refused because the person comes first.
fn refused(out: &Value, at: usize, words: &str) {
    let r = &out["tool_results"][at];
    assert_eq!(r["status"], "failed", "{out}");
    let reason = r["reason"].as_str().unwrap();
    assert!(reason.contains(words), "{reason}");
    assert!(reason.contains("end your turn"), "{reason}");
}

/// The order seen first: the question is stored, then the other turn starts the work.
#[test]
fn a_question_stored_a_moment_before_the_start_is_seen() {
    let s = setup();
    let run = s.failed_run();
    let wake = s.wakes(&run)[0].clone();
    let watch = s.watch_wake("watch-1");
    let (wf, chat) = (s.wf.clone(), s.h.chat.clone());
    for (at, act) in [start(), start_on_card(), resume(&run)]
        .into_iter()
        .enumerate()
    {
        s.db()
            .execute(
                "UPDATE orc_messages SET state = 'recorded' WHERE message_id IN (?1, ?2)",
                params![wake, watch],
            )
            .unwrap();
        s.db()
            .execute("DELETE FROM orc_messages WHERE kind = 'orc'", [])
            .unwrap();
        let (wf, chat, watch) = (wf.clone(), chat.clone(), watch.clone());
        *s.chat.then.lock().unwrap() = Some(Box::new(move || {
            chat.push(says(vec![ask()]));
            wf.orc_wake("proj", &watch).unwrap();
        }));
        let out = s.wake(&wake, vec![act]);
        refused(&out, 0, "not clear that it is about other work");
        assert_eq!(
            (s.runs(), s.resumes(), s.cards("recorded")),
            (1, 0, 0),
            "{at}"
        );
    }
}

/// The other order: a start card waits, and no wake-up starts the work past it.
#[test]
fn a_waiting_start_card_is_never_replaced_by_a_wake_up() {
    let s = setup();
    let run = s.failed_run();
    let second = s.second_wake(&run);
    let out = s.wake(&s.wakes(&run)[0], vec![start_on_card()]);
    assert_eq!(
        out["tool_results"][0]["status"], "approval_required",
        "{out}"
    );
    // The same work: no turn at all.
    let turns = s.h.chat.calls().len();
    s.wf.orc_wake("proj", &second).unwrap();
    assert_eq!(s.h.chat.calls().len(), turns);
    let (state, body) = s.state(&second);
    assert_eq!(
        (state.as_str(), &body["joined"]),
        ("handled", &json!("with_person"))
    );
    // A wake-up that names no run could be about it.
    let out = s.wake(&s.watch_wake("watch-1"), vec![start(), start_on_card()]);
    refused(&out, 0, "not clear that it is about other work");
    refused(&out, 1, "not clear that it is about other work");
    assert_eq!((s.runs(), s.cards("recorded")), (1, 1));
}

/// A wake-up that asked starts nothing afterwards, and a turn on a person's message that asked
/// resumes nothing.
#[test]
fn a_turn_that_asked_starts_nothing_afterwards() {
    let s = setup();
    let run = s.failed_run();
    let out = s.wake(
        &s.wakes(&run)[0],
        vec![ask(), resume(&run), start(), start_on_card()],
    );
    for at in 1..4 {
        refused(&out, at, "in this turn");
    }
    let out = s.person("What now?", vec![ask(), resume(&run)]);
    refused(&out, 1, "in this turn");
    assert_eq!((s.runs(), s.resumes(), s.cards("recorded")), (1, 0, 0));
}

/// New work the person asks for starts beside a question of the same turn ("please confirm the
/// checks").
#[test]
fn new_work_starts_beside_a_question_of_the_same_turn() {
    let s = setup();
    let out = s.person("Add a booking list", vec![ask(), start()]);
    assert_eq!(out["tool_results"][1]["status"], "completed", "{out}");
    assert_eq!(s.runs(), 1);
}

/// With a question about a failed run open, a turn that asks once more starts nothing. The
/// person's next message starts the work.
#[test]
fn an_open_question_about_a_failed_run_holds_a_start_beside_another_question() {
    let s = setup();
    let run = s.failed_run();
    s.wake(&s.wakes(&run)[0], vec![ask()]);
    let out = s.person("Add a booking list", vec![ask(), start(), start_on_card()]);
    refused(&out, 1, "still stopped");
    refused(&out, 2, "still stopped");
    assert_eq!((s.runs(), s.cards("recorded")), (1, 0));
    let out = s.person("The booking list, please.", vec![start()]);
    assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
    assert_eq!(s.runs(), 2);
}

/// "Leave it stopped" still counts in such a turn, until that work goes on.
#[test]
fn a_no_holds_a_start_beside_another_question() {
    let s = setup();
    let run = s.failed_run();
    s.wake(&s.wakes(&run)[0], vec![ask()]);
    s.person("Leave it stopped for now.", vec![]);
    let out = s.person("What is left to do?", vec![ask(), start()]);
    refused(&out, 1, "still stopped");
    assert_eq!((s.runs(), s.resumes()), (1, 0));
}

/// That hold ends once a turn on a later message of the person started or resumed work, on
/// whatever way: a new run isn't chained to the failed one, which stays failed for good. A
/// wake-up is held as before.
#[test]
fn a_hold_ends_once_a_later_message_started_work() {
    let ways: [(&str, Way); 5] = [
        ("yes, as a new run", |s| {
            let out = s.person("Yes, start it again.", vec![start()]);
            assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
        }),
        ("leave it, then a new request", |s| {
            s.person("Leave it stopped for now.", vec![]);
            let out = s.person("Add a booking list", vec![start()]);
            assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
        }),
        ("another run goes on", |s| {
            let other = s.failed_run();
            let out = s.person("Continue the other one.", vec![resume(&other)]);
            assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
        }),
        ("a card, approved", |s| {
            let out = s.person("Add a booking list", vec![start_on_card()]);
            let card = out["tool_results"][0]["proposal_id"].as_str().unwrap();
            // The card alone starts nothing, so the hold stands.
            let held = s.person("What is left to do?", vec![ask(), start()]);
            refused(&held, 1, "still stopped");
            s.wf.orc_approve_start(json!({"project_id": "proj", "proposal_id": card}), PERSON)
                .unwrap();
        }),
        ("a schedule", |s| {
            s.wf.schedule_create(
                json!({"schedule_id": "nightly", "project_id": "proj",
                    "definition_id": "adl.triage", "input": {"brief": "Triage."},
                    "trigger": {"kind": "cron", "expr": "0 3 * * *"}}),
                PERSON,
            )
            .unwrap();
            let out = s.person("Run the nightly check now.", vec![run_schedule()]);
            assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
        }),
    ];
    for (way, go) in ways {
        let s = setup();
        let run = s.failed_run();
        s.wake(&s.wakes(&run)[0], vec![ask()]);
        go(&s);
        let before = s.runs();
        let out = s.person("Add an export", vec![ask(), start()]);
        assert_eq!(
            out["tool_results"][1]["status"], "completed",
            "{way}: {out}"
        );
        assert_eq!(s.runs(), before + 1, "{way}");
        let out = s.wake(&s.watch_wake("watch-1"), vec![resume(&run)]);
        refused(&out, 0, "about this work");
        // A new question about a stopped run holds again.
        let next = s.failed_run();
        s.wake(&s.wakes(&next)[0], vec![ask()]);
        let out = s.person("What is left to do?", vec![ask(), start()]);
        refused(&out, 1, "still stopped");
    }
}

/// A wake-up's own start is no answer of the person's: the hold stands.
#[test]
fn a_start_of_a_wake_up_does_not_end_the_hold() {
    let s = setup();
    let run = s.failed_run();
    s.wake(&s.wakes(&run)[0], vec![ask()]);
    s.person("Leave it stopped for now.", vec![]);
    let out = s.wake(&s.watch_wake("watch-1"), vec![start()]);
    assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
    let out = s.person("What is left to do?", vec![ask(), start()]);
    refused(&out, 1, "still stopped");
}

/// A second failure of the same work joins the first: no turn of its own once the person was
/// asked, also after a restart.
#[test]
fn a_second_failure_joins_an_open_question_also_after_a_restart() {
    let mut s = setup();
    let run = s.failed_run();
    let second = s.second_wake(&run);
    s.wake(&s.wakes(&run)[0], vec![ask()]);
    (s.wf, s.chat, s.woken) = open(&s.h, &s.repo);
    let turns = s.h.chat.calls().len();
    s.wf.orc_wake("proj", &second).unwrap();
    assert_eq!(s.h.chat.calls().len(), turns);
    assert_eq!(s.state(&second).0, "handled");
    let out = s.wake(&s.watch_wake("watch-1"), vec![resume(&run)]);
    refused(&out, 0, "about this work");
    assert_eq!((s.runs(), s.resumes()), (1, 0));
}

/// While one wake-up reads about a work, another failure of it waits. It gets its turn when the
/// first one is over, however that ended.
#[test]
fn one_wake_up_at_a_time_reads_about_a_work() {
    let s = setup();
    let run = s.failed_run();
    let (first, second) = (s.wakes(&run)[0].clone(), s.second_wake(&run));
    s.woken.lock().unwrap().clear();
    let (wf, other) = (s.wf.clone(), second.clone());
    let held = Arc::new(Mutex::new(Value::Null));
    let seen = held.clone();
    *s.chat.then.lock().unwrap() = Some(Box::new(move || {
        *seen.lock().unwrap() = wf.orc_wake("proj", &other).unwrap();
        panic!("the turn died");
    }));
    s.h.chat.push(says(vec![]));
    let (wf, message) = (s.wf.clone(), first.clone());
    let died = std::thread::spawn(move || wf.orc_wake("proj", &message)).join();
    assert!(died.is_err());
    assert_eq!(held.lock().unwrap()["held"], "same_work");
    assert_eq!(s.state(&second).0, "recorded");
    // The turn that died blocks nothing: the second one was sent off, and reads.
    assert_eq!(*s.woken.lock().unwrap(), vec![second.clone()]);
    let out = s.wake(&second, vec![resume(&run)]);
    assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
    assert_eq!(s.resumes(), 1);
}

/// "Leave it stopped" answers the question, and Tamma still starts nothing by itself.
#[test]
fn a_no_keeps_the_work_stopped_until_the_person_starts_it() {
    let s = setup();
    let run = s.failed_run();
    s.wake(&s.wakes(&run)[0], vec![ask()]);
    s.person("Leave it stopped for now.", vec![]);
    let out = s.wake(&s.watch_wake("watch-1"), vec![resume(&run)]);
    refused(&out, 0, "about this work");
    assert_eq!(s.resumes(), 0);
    // Other work a watch starts is not held back by a question the person answered.
    let out = s.wake(&s.watch_wake("watch-2"), vec![start()]);
    assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
    // The person continues it: that is never held back, and when it fails again the old
    // question is over.
    s.wf.workflow_resume(json!({"workflow_id": run}), PERSON)
        .unwrap();
    assert_eq!(s.resumes(), 1);
    let wakes = s.wakes(&run);
    assert_eq!(wakes.len(), 2);
    let out = s.wake(&wakes[1], vec![resume(&run)]);
    assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
}

/// The person's yes in chat goes through the Orchestrator's turn.
#[test]
fn a_yes_in_chat_continues_the_work() {
    let s = setup();
    let run = s.failed_run();
    s.wake(&s.wakes(&run)[0], vec![ask()]);
    let out = s.person("Yes, try it again.", vec![resume(&run)]);
    assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
    assert_eq!(s.resumes(), 1);
}

/// Words written before the question was asked don't answer it: they continue nothing and start
/// nothing, by any tool. What the person writes next does.
#[test]
fn a_message_written_before_the_question_does_not_answer_it() {
    let acts: [fn(&str) -> ToolCall; 5] = [
        resume,
        |_| start(),
        |_| start_on_card(),
        |_| call("issue.work", json!({"issue": "#1"})),
        |_| run_schedule(),
    ];
    for act in acts {
        let s = setup();
        let run = s.failed_run();
        let (wf, chat, wake) = (s.wf.clone(), s.h.chat.clone(), s.wakes(&run)[0].clone());
        *s.chat.then.lock().unwrap() = Some(Box::new(move || {
            chat.push(says(vec![ask()]));
            wf.orc_wake("proj", &wake).unwrap();
        }));
        let out = s.person("How is it going?", vec![act(&run)]);
        refused(&out, 0, "before they were asked");
        assert_eq!(
            (s.runs(), s.resumes(), s.cards("recorded")),
            (1, 0, 0),
            "{out}"
        );
        let out = s.person("Start it again, please.", vec![start()]);
        assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
    }
}

/// Two runs of different work: a question about one doesn't hold up the other, and neither
/// takes the other's card away.
#[test]
fn unrelated_runs_do_not_hold_each_other_up() {
    let s = setup();
    let (one, two, three) = (s.failed_run(), s.failed_run(), s.failed_run());
    s.wake(&s.wakes(&one)[0], vec![ask()]);
    let out = s.wake(&s.wakes(&two)[0], vec![start_on_card()]);
    assert_eq!(
        out["tool_results"][0]["status"], "approval_required",
        "{out}"
    );
    let out = s.wake(&s.wakes(&three)[0], vec![start_on_card()]);
    assert_eq!(
        out["tool_results"][0]["status"], "approval_required",
        "{out}"
    );
    assert_eq!(s.cards("recorded"), 2);
    // A run of its own work, started without a card.
    let four = s.failed_run();
    let before = s.runs();
    let out = s.wake(&s.wakes(&four)[0], vec![start()]);
    assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
    assert_eq!((s.runs(), s.cards("recorded")), (before + 1, 2));
    // The window is told to leave the waiting cards as they are.
    let told = |ty| s.h.events_of(ty).last().unwrap()["keepsCards"].clone();
    assert_eq!(told("ORC.TOOL.APPROVAL_REQUIRED"), true);
    assert_eq!(told("ORC.TOOL.COMPLETED"), true);
}

/// A run the person cancelled or continued since is not started a second time.
#[test]
fn a_failure_whose_work_went_on_starts_nothing() {
    let s = setup();
    let run = s.failed_run();
    let second = s.second_wake(&run);
    let out = s.wake(&s.wakes(&run)[0], vec![start()]);
    assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
    let (turns, runs) = (s.h.chat.calls().len(), s.runs());
    s.wf.orc_wake("proj", &second).unwrap();
    assert_eq!((s.h.chat.calls().len(), s.runs()), (turns, runs));
    assert_eq!(s.state(&second).1["joined"], "moved_on");
}

/// Tamma AI refuses every start.
#[derive(Debug)]
struct Refuses;

impl tamma_workflows::service::CloudPlanner for Refuses {
    fn enabled(&self) -> tamma_workflows::Result<bool> {
        Ok(true)
    }
    fn validate_request(&self, _: &str) -> tamma_workflows::Result<()> {
        Ok(())
    }
    fn start(&self, _: &WorkflowRow, _: &str) -> tamma_workflows::Result<String> {
        Err(WorkflowError::invalid("The run could not start."))
    }
    fn status(&self, _: &str) -> tamma_workflows::Result<String> {
        Ok("failed".into())
    }
    fn cancel(&self, _: &str) -> tamma_workflows::Result<()> {
        Ok(())
    }
}

/// A failed Tamma AI run is neither continued nor done with a local flow without the person.
#[test]
fn a_failed_tamma_ai_run_asks_before_it_goes_on_or_moves_here() {
    let s = setup();
    s.wf.set_cloud_planner(Arc::new(Refuses));
    let status =
        s.wf.workflow_start(
            json!({
                "definition_id": "tamma-ai.issue-to-pr", "project_id": "proj",
                "repo_path": s.repo, "brief": "Add a greeting.", "title": "Add greeting",
                "input": {"original_request": "Add a greeting."},
            }),
            ORC,
        )
        .unwrap();
    assert_eq!(status["status"], "failed", "{status}");
    let run = status["workflow_id"].as_str().unwrap();
    assert_eq!(s.resumes(), 0);
    let wakes = s.wakes(run);
    assert_eq!(wakes.len(), 1);
    assert_eq!(s.state(&wakes[0]).1["must_ask"], true);
    let out = s.wake(
        &wakes[0],
        vec![
            resume(run),
            start(),
            call("issue.work", json!({"issue": "#1"})),
            ask(),
        ],
    );
    for at in 0..3 {
        assert_eq!(out["tool_results"][at]["status"], "denied", "{out}");
    }
    assert_eq!(out["tool_results"][3]["status"], "completed", "{out}");
    assert_eq!((s.runs(), s.resumes()), (1, 0));
    // The person's answer decides, either way.
    let out = s.person("Yes, do it on this computer.", vec![start()]);
    assert_ne!(out["tool_results"][0]["status"], "denied", "{out}");
}
