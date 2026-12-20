//! #976 B: Stop acts at once, without the model. Today Stop cancels one live provider turn: the
//! reply still waits for that provider, actions the model already asked for still run, and a
//! typed "stop" waits in the queue behind the reply it is meant to stop.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::VecDeque;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Barrier, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use common::{open_after_tutorial, Harness};
use serde_json::{json, Value};
use tamma_workflows::ports::{ChatModel, ChatReply, ChatRequest, PortError, ToolCall};
use tamma_workflows::Workflows;

const WAIT: Duration = Duration::from_secs(10);
/// What the model says once it is let go: never shown after a Stop.
const LATE: &str = "Here is the late answer.";

fn reply(text: &str, tool_calls: Vec<ToolCall>) -> ChatReply {
    ChatReply {
        models: Default::default(),
        text: text.into(),
        tool_calls,
        provider_instance_id: None,
        output_tokens: 1,
    }
}

/// A model that does not react to a Stop: each held turn says it began, then stays silent
/// until the test lets it answer. Turns of runs and wake-ups (a key of their own) are not held.
#[derive(Debug)]
struct Silent {
    hold: Mutex<usize>,
    answers: Mutex<VecDeque<ChatReply>>,
    began: Mutex<Sender<String>>,
    release: Mutex<Receiver<()>>,
    texts: Mutex<Vec<String>>,
}

struct Handle {
    began: Receiver<String>,
    release: Sender<()>,
}

impl Silent {
    fn new(hold: usize) -> (Arc<Silent>, Handle) {
        let (began_tx, began) = channel();
        let (release, release_rx) = channel();
        let model = Silent {
            hold: Mutex::new(hold),
            answers: Mutex::new(VecDeque::new()),
            began: Mutex::new(began_tx),
            release: Mutex::new(release_rx),
            texts: Mutex::new(Vec::new()),
        };
        (Arc::new(model), Handle { began, release })
    }

    fn answer_next(&self, r: ChatReply) {
        self.answers.lock().unwrap().push_back(r);
    }

    fn texts(&self) -> Vec<String> {
        self.texts.lock().unwrap().clone()
    }
}

impl ChatModel for Silent {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        if req.workflow_id.is_some() {
            return Ok(reply("Noted.", vec![]));
        }
        self.texts.lock().unwrap().push(req.text.clone());
        let held = {
            let mut hold = self.hold.lock().unwrap();
            let held = *hold > 0;
            *hold = hold.saturating_sub(1);
            held
        };
        let _ = self.began.lock().unwrap().send(req.text.clone());
        if held {
            let _ = self.release.lock().unwrap().recv_timeout(WAIT);
        }
        let next = self.answers.lock().unwrap().pop_front();
        Ok(next.unwrap_or_else(|| reply(LATE, vec![])))
    }
}

/// The daemon's queue runner, as threads the test can wait for.
#[derive(Clone, Default)]
struct Runner {
    wf: Arc<Mutex<Option<Workflows>>>,
    threads: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl Runner {
    fn install(wf: &Workflows) -> Runner {
        let me = Runner::default();
        *me.wf.lock().unwrap() = Some(wf.clone());
        let runner = me.clone();
        wf.set_chat_queue_runner(Arc::new(move |project: String| {
            let Some(wf) = runner.wf.lock().unwrap().clone() else {
                return;
            };
            let thread = std::thread::spawn(move || {
                let _ = wf.orc_queue_drain(&project);
            });
            runner.threads.lock().unwrap().push(thread);
        }));
        me
    }

    fn join(&self) {
        loop {
            let next = self.threads.lock().unwrap().pop();
            match next {
                Some(t) => t.join().unwrap(),
                None => break,
            }
        }
        *self.wf.lock().unwrap() = None;
    }
}

fn open_with(h: &Harness, chat: Arc<dyn ChatModel>) -> Workflows {
    let mut cfg = h.config();
    cfg.ports.chat = chat;
    let events = h.events.clone();
    open_after_tutorial(
        cfg,
        Arc::new(move |e: &tamma_workflows::WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap()
}

fn send(wf: &Workflows, text: &str) -> Value {
    wf.orc_queue_enqueue(
        json!({"project_id": "proj", "text": text}),
        "local:test",
        None,
        true,
    )
    .unwrap()
}

fn items(wf: &Workflows) -> Vec<Value> {
    wf.orc_queue_list(json!({"project_id": "proj"})).unwrap()["items"]
        .as_array()
        .unwrap()
        .clone()
}

/// The id of the reply being written, as the queue shows it.
fn live_reply(wf: &Workflows) -> Value {
    items(wf)
        .iter()
        .find(|i| i["state"] == "picked")
        .map_or(Value::Null, |i| i["reply_id"].clone())
}

fn stop(wf: &Workflows, args: Value) -> Value {
    let mut raw = json!({"project_id": "proj"});
    for (k, v) in args.as_object().unwrap() {
        raw[k] = v.clone();
    }
    wf.orc_stop(raw, "local:test").unwrap()
}

/// What Tamma said in the chat.
fn said(h: &Harness) -> Vec<Value> {
    h.events_of("ORC.MESSAGE.APPENDED")
        .into_iter()
        .filter(|e| e["author"] == "orc")
        .collect()
}

fn notices(h: &Harness) -> Vec<Value> {
    said(h)
        .into_iter()
        .filter(|e| e["stop"].is_object())
        .collect()
}

fn answered_late(h: &Harness) -> bool {
    said(h).iter().any(|e| e["text"] == LATE)
}

/// A run of `project` that is still going (it waits on its plan).
fn active_run(wf: &Workflows, project: &str, issue: &str) -> String {
    let id = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "issue_id": issue, "project_id": project, "brief": "Plan it."}),
            "local:test",
        )
        .unwrap()["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let status = run_status(wf, &id);
    assert!(
        matches!(status.as_str(), "running" | "waiting"),
        "the run is not active: {status}"
    );
    id
}

fn run_status(wf: &Workflows, id: &str) -> String {
    wf.workflow_status(json!({"workflow_id": id})).unwrap()["status"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn stop_ends_the_reply_while_the_model_stays_silent() {
    let h = Harness::new();
    let (chat, gate) = Silent::new(1);
    let wf = open_with(&h, chat.clone());
    let runner = Runner::install(&wf);
    send(&wf, "Start the release");
    gate.began.recv_timeout(WAIT).unwrap();
    let id = live_reply(&wf);
    assert!(id.is_string(), "the reply being written has no id");

    // The model has not answered and will not until it is let go below.
    let out = stop(&wf, json!({"reply_id": id}));
    assert_eq!(out["outcome"], "reply_stopped", "{out}");
    assert!(items(&wf).is_empty(), "{:?}", items(&wf));
    assert_eq!(notices(&h).len(), 1);

    gate.release.send(()).unwrap();
    runner.join();
    assert!(!answered_late(&h), "{:?}", said(&h));
    assert_eq!(notices(&h).len(), 1);
    assert!(items(&wf).is_empty(), "{:?}", items(&wf));
}

#[test]
fn no_action_begins_after_a_stop() {
    let h = Harness::new();
    let (chat, gate) = Silent::new(1);
    // The answer the model was writing when Stop was pressed asks for a run.
    chat.answer_next(reply(
        "Starting it.",
        vec![ToolCall {
            tool: "workflow.start".into(),
            args: json!({"definition_id": "adl.triage", "issue_id": "ISSUE-7"}),
        }],
    ));
    let wf = open_with(&h, chat);
    let runner = Runner::install(&wf);
    send(&wf, "Triage ISSUE-7 please");
    gate.began.recv_timeout(WAIT).unwrap();
    stop(&wf, json!({"reply_id": live_reply(&wf)}));
    gate.release.send(()).unwrap();
    runner.join();
    assert!(h.events_of("WORKFLOW.RUN.STARTED").is_empty());
    assert!(!said(&h).iter().any(|e| e["text"] == "Starting it."));
}

#[test]
fn stopping_twice_never_stops_the_next_messages_reply() {
    let h = Harness::new();
    let (chat, gate) = Silent::new(2);
    let wf = open_with(&h, chat.clone());
    let runner = Runner::install(&wf);
    send(&wf, "First question");
    gate.began.recv_timeout(WAIT).unwrap();
    let first = live_reply(&wf);
    send(&wf, "The correction");

    assert_eq!(
        stop(&wf, json!({"reply_id": first}))["outcome"],
        "reply_stopped"
    );
    assert_eq!(
        stop(&wf, json!({"reply_id": first}))["outcome"],
        "already_finished"
    );
    gate.release.send(()).unwrap();
    // The waiting message is read next; the late second click does not touch it.
    assert_eq!(gate.began.recv_timeout(WAIT).unwrap(), "The correction");
    assert_ne!(live_reply(&wf), first);
    assert_eq!(
        stop(&wf, json!({"reply_id": first}))["outcome"],
        "already_finished"
    );
    gate.release.send(()).unwrap();
    runner.join();
    assert!(answered_late(&h), "the correction was not answered");
    assert_eq!(notices(&h).len(), 1);
}

#[test]
fn a_stop_racing_the_end_of_the_reply_has_exactly_one_winner() {
    for round in 0..8 {
        let h = Harness::new();
        let (chat, gate) = Silent::new(1);
        let wf = open_with(&h, chat);
        let runner = Runner::install(&wf);
        send(&wf, "Start the release");
        gate.began.recv_timeout(WAIT).unwrap();
        let id = live_reply(&wf);
        let barrier = Arc::new(Barrier::new(2));
        let (b2, release) = (barrier.clone(), gate.release.clone());
        let letting_go = std::thread::spawn(move || {
            b2.wait();
            release.send(()).unwrap();
        });
        barrier.wait();
        let out = stop(&wf, json!({"reply_id": id}));
        letting_go.join().unwrap();
        runner.join();
        match out["outcome"].as_str().unwrap() {
            "reply_stopped" => {
                assert!(!answered_late(&h), "round {round}: stopped and answered");
                assert_eq!(notices(&h).len(), 1, "round {round}");
            }
            "already_finished" => {
                assert!(answered_late(&h), "round {round}: neither");
                assert!(notices(&h).is_empty(), "round {round}");
            }
            other => panic!("round {round}: {other}"),
        }
        assert!(items(&wf).is_empty(), "round {round}");
    }
}

#[test]
fn a_stopped_message_is_still_stopped_after_a_restart() {
    let h = Harness::new();
    let (chat, gate) = Silent::new(1);
    let wf = open_with(&h, chat);
    let runner = Runner::install(&wf);
    send(&wf, "Start the release");
    gate.began.recv_timeout(WAIT).unwrap();
    stop(&wf, json!({"reply_id": live_reply(&wf)}));

    // The daemon dies while the old reply is still silent.
    let (after, _gate) = Silent::new(0);
    let restarted = open_with(&h, after.clone());
    restarted.recover().unwrap();
    assert!(items(&restarted).is_empty(), "{:?}", items(&restarted));
    assert!(after.texts().is_empty(), "{:?}", after.texts());
    assert_eq!(notices(&h).len(), 1);

    gate.release.send(()).unwrap();
    runner.join();
}

#[test]
fn a_daemon_that_dies_before_the_stop_is_recorded_never_reads_the_message_again() {
    let h = Harness::new();
    let (chat, gate) = Silent::new(1);
    let wf = open_with(&h, chat);
    let runner = Runner::install(&wf);
    send(&wf, "Start the release");
    gate.began.recv_timeout(WAIT).unwrap();
    h.faults.arm("orc.stop.before_record", 1);
    let failed = wf.orc_stop(
        json!({"project_id": "proj", "reply_id": live_reply(&wf)}),
        "local:test",
    );
    // The person was never told it stopped.
    assert!(failed.is_err(), "{failed:?}");

    let (after, _gate) = Silent::new(0);
    let restarted = open_with(&h, after.clone());
    restarted.recover().unwrap();
    assert!(after.texts().is_empty(), "{:?}", after.texts());
    let left = items(&restarted);
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(left[0]["state"], "interrupted", "{left:?}");

    gate.release.send(()).unwrap();
    runner.join();
}

#[test]
fn a_stop_whose_record_failed_still_stops_the_reply() {
    let h = Harness::new();
    let (chat, gate) = Silent::new(1);
    let wf = open_with(&h, chat);
    let runner = Runner::install(&wf);
    send(&wf, "Start the release");
    gate.began.recv_timeout(WAIT).unwrap();
    h.faults.arm("orc.stop.before_record", 1);
    let failed = wf.orc_stop(
        json!({"project_id": "proj", "reply_id": live_reply(&wf)}),
        "local:test",
    );
    assert!(failed.is_err(), "{failed:?}");
    gate.release.send(()).unwrap();
    runner.join();
    // The daemon lived: the reply saw the flag and recorded the stop itself.
    assert!(!answered_late(&h), "{:?}", said(&h));
    assert_eq!(notices(&h).len(), 1);
    assert!(items(&wf).is_empty(), "{:?}", items(&wf));
}

#[test]
fn a_message_that_is_only_a_stop_word_is_a_stop() {
    let h = Harness::new();
    let (chat, _gate) = Silent::new(0);
    let wf = open_with(&h, chat.clone());
    let words = [
        "stop",
        "  STOP!! ",
        "/stop",
        "\"Stop.\"",
        "توقف",
        "أوقف!",
        "قف؟",
    ];
    for text in words {
        let out = send(&wf, text);
        assert_eq!(out["stop"]["outcome"], "nothing_running", "{text}: {out}");
    }
    // No turn was started, nothing was queued, and the chat shows what the person typed.
    assert!(chat.texts().is_empty(), "{:?}", chat.texts());
    assert!(items(&wf).is_empty(), "{:?}", items(&wf));
    let typed: Vec<String> = h
        .events_of("ORC.MESSAGE.SUBMITTED")
        .iter()
        .map(|e| e["text"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(typed, words.map(str::trim));
    assert_eq!(notices(&h).len(), words.len());
}

#[test]
fn a_message_with_any_other_word_or_a_file_is_not_a_stop() {
    let h = Harness::new();
    let (chat, _gate) = Silent::new(0);
    let wf = open_with(&h, chat.clone());
    for text in ["stop the export run", "nonstop", "don't stop", "stop stop"] {
        assert!(send(&wf, text)["stop"].is_null(), "{text}");
    }
    let with_file = wf
        .orc_queue_enqueue(
            json!({"project_id": "proj", "text": "stop",
                   "attachments": [{"name": "pasted-1.txt", "content": "line 1\n"}]}),
            "local:test",
            None,
            true,
        )
        .unwrap();
    assert!(with_file["stop"].is_null(), "{with_file}");
    assert_eq!(chat.texts().len(), 5, "{:?}", chat.texts());
}

#[test]
fn a_typed_stop_sent_again_stops_nothing_more() {
    let h = Harness::new();
    let (chat, _gate) = Silent::new(0);
    let wf = open_with(&h, chat);
    let typed = || {
        wf.orc_queue_enqueue(
            json!({"project_id": "proj", "text": "stop", "command_id": "cmd-1"}),
            "local:test",
            None,
            true,
        )
        .unwrap()
    };
    let first = typed();
    assert_eq!(first["stop"]["outcome"], "nothing_running", "{first}");
    let run = active_run(&wf, "proj", "ISSUE-9");
    let again = typed();
    assert_eq!(again["replayed"], true, "{again}");
    assert_ne!(run_status(&wf, &run), "cancelled");
    assert_eq!(h.events_of("ORC.MESSAGE.SUBMITTED").len(), 1);
}

#[test]
fn a_typed_stop_during_a_reply_stops_the_reply_and_names_the_run_still_going() {
    let h = Harness::new();
    let (chat, gate) = Silent::new(1);
    let wf = open_with(&h, chat);
    let run = active_run(&wf, "proj", "ISSUE-9");
    active_run(&wf, "other", "ISSUE-1");
    let runner = Runner::install(&wf);
    send(&wf, "What is left?");
    gate.began.recv_timeout(WAIT).unwrap();

    let out = send(&wf, "stop");
    assert_eq!(out["stop"]["outcome"], "reply_stopped", "{out}");
    assert_ne!(run_status(&wf, &run), "cancelled");
    let notice = notices(&h).pop().unwrap();
    let runs = notice["stop"]["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1, "{notice}");
    assert_eq!(runs[0]["workflow_id"], run.as_str());
    assert!(
        notice["text"].as_str().unwrap().contains("ISSUE-9"),
        "{notice}"
    );
    gate.release.send(()).unwrap();
    runner.join();
    assert!(!answered_late(&h));
}

#[test]
fn a_typed_stop_with_one_run_and_no_reply_stops_that_run() {
    let h = Harness::new();
    let (chat, _gate) = Silent::new(0);
    let wf = open_with(&h, chat.clone());
    let run = active_run(&wf, "proj", "ISSUE-9");
    let elsewhere = active_run(&wf, "other", "ISSUE-1");

    let out = send(&wf, "stop");
    assert_eq!(out["stop"]["outcome"], "run_stopped", "{out}");
    assert_eq!(run_status(&wf, &run), "cancelled");
    assert_ne!(run_status(&wf, &elsewhere), "cancelled");
    assert!(chat.texts().is_empty(), "{:?}", chat.texts());
    let notice = notices(&h).pop().unwrap();
    let text = notice["text"].as_str().unwrap();
    assert!(text.contains("ISSUE-9"), "{text}");
    // What the notice says about resuming is what the engine does.
    assert!(text.contains("can't be resumed"), "{text}");
    let resumed = wf.workflow_resume(json!({"workflow_id": run, "wait": false}), "local:test");
    assert!(resumed.is_err(), "{resumed:?}");
}

#[test]
fn a_typed_stop_with_several_runs_asks_which() {
    let h = Harness::new();
    let (chat, _gate) = Silent::new(0);
    let wf = open_with(&h, chat.clone());
    let one = active_run(&wf, "proj", "ISSUE-9");
    let two = active_run(&wf, "proj", "ISSUE-10");
    let three = active_run(&wf, "proj", "ISSUE-11");
    let elsewhere = active_run(&wf, "other", "ISSUE-1");

    let out = send(&wf, "stop");
    assert_eq!(out["stop"]["outcome"], "choose_run", "{out}");
    assert_eq!(out["stop"]["runs"].as_array().unwrap().len(), 3, "{out}");
    for run in [&one, &two, &three] {
        assert_ne!(run_status(&wf, run), "cancelled");
    }
    assert!(chat.texts().is_empty(), "{:?}", chat.texts());

    assert_eq!(
        stop(&wf, json!({"workflow_id": two}))["outcome"],
        "run_stopped"
    );
    assert_eq!(run_status(&wf, &two), "cancelled");
    assert_ne!(run_status(&wf, &one), "cancelled");

    assert_eq!(
        stop(&wf, json!({"all_runs": true}))["outcome"],
        "run_stopped"
    );
    assert_eq!(run_status(&wf, &one), "cancelled");
    assert_eq!(run_status(&wf, &three), "cancelled");
    assert_ne!(run_status(&wf, &elsewhere), "cancelled");

    // Another project's run is not this project's to stop.
    let refused = wf.orc_stop(
        json!({"project_id": "proj", "workflow_id": elsewhere}),
        "local:test",
    );
    assert!(refused.is_err(), "{refused:?}");
    assert_ne!(run_status(&wf, &elsewhere), "cancelled");
}
