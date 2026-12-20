//! #976 A: the project chat's message queue. Today Send is off while the Orchestrator replies
//! (the Composer's `sending || session` guard), and a daemon restart mid-reply leaves the
//! message unanswered with nothing to show for it. Here every message is stored at once, kept
//! in order, editable and removable until it is picked up, read together in the next turn, and
//! kept across a restart; a turn a restart cut off is shown, never run a second time.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Barrier, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use common::{open_after_tutorial, Harness};
use serde_json::{json, Value};
use tamma_workflows::ports::{ChatModel, ChatReply, ChatRequest, PortError, ToolCall};
use tamma_workflows::Workflows;

const WAIT: Duration = Duration::from_secs(10);

/// A chat model that answers every turn, holding the first `hold` turns until released, and
/// tells the test when a turn begins (with the text it reads).
#[derive(Debug)]
struct Gate {
    hold: Mutex<usize>,
    began: Mutex<Sender<String>>,
    release: Mutex<Receiver<()>>,
    texts: Mutex<Vec<String>>,
}

struct GateHandle {
    began: Receiver<String>,
    release: Sender<()>,
}

impl Gate {
    fn new(hold: usize) -> (Arc<Gate>, GateHandle) {
        let (began_tx, began_rx) = channel();
        let (release_tx, release_rx) = channel();
        (
            Arc::new(Gate {
                hold: Mutex::new(hold),
                began: Mutex::new(began_tx),
                release: Mutex::new(release_rx),
                texts: Mutex::new(Vec::new()),
            }),
            GateHandle {
                began: began_rx,
                release: release_tx,
            },
        )
    }

    fn texts(&self) -> Vec<String> {
        self.texts.lock().unwrap().clone()
    }
}

impl ChatModel for Gate {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        self.texts.lock().unwrap().push(req.text.clone());
        let _ = self.began.lock().unwrap().send(req.text.clone());
        let held = {
            let mut hold = self.hold.lock().unwrap();
            let held = *hold > 0;
            *hold = hold.saturating_sub(1);
            held
        };
        if held {
            let _ = self.release.lock().unwrap().recv_timeout(WAIT);
        }
        Ok(ChatReply {
            models: Default::default(),
            text: "Noted.".into(),
            tool_calls: vec![],
            provider_instance_id: None,
            output_tokens: 1,
        })
    }
}

/// The daemon's runner, as threads the test can wait for.
#[derive(Clone, Default)]
struct Runner {
    wf: Arc<Mutex<Option<Workflows>>>,
    threads: Arc<Mutex<Vec<JoinHandle<()>>>>,
    kicks: Arc<AtomicUsize>,
}

impl Runner {
    fn install(&self, wf: &Workflows, run: bool) {
        *self.wf.lock().unwrap() = Some(wf.clone());
        let me = self.clone();
        wf.set_chat_queue_runner(Arc::new(move |project: String| {
            me.kicks.fetch_add(1, Ordering::SeqCst);
            if !run {
                return;
            }
            let wf = me.wf.lock().unwrap().clone().unwrap();
            me.threads.lock().unwrap().push(std::thread::spawn(move || {
                wf.orc_queue_drain(&project).unwrap();
            }));
        }));
    }

    /// Waits for every drain started so far (and those they start).
    fn join(&self) {
        loop {
            let next = self.threads.lock().unwrap().pop();
            match next {
                Some(t) => t.join().unwrap(),
                None => break,
            }
        }
    }

    fn release(&self) {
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

fn enqueue(wf: &Workflows, text: &str) -> Value {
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

fn states(wf: &Workflows) -> Vec<(String, String)> {
    items(wf)
        .iter()
        .map(|i| {
            (
                i["text"].as_str().unwrap().to_owned(),
                i["state"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[test]
fn messages_sent_during_a_reply_wait_in_order_and_are_read_together_next() {
    let h = Harness::new();
    let (chat, gate) = Gate::new(1);
    let wf = open_with(&h, chat.clone());
    let runner = Runner::default();
    runner.install(&wf, true);

    let first = enqueue(&wf, "First question");
    assert_eq!(first["state"], "waiting", "{first}");
    assert_eq!(first["position"], 1, "{first}");
    assert_eq!(gate.began.recv_timeout(WAIT).unwrap(), "First question");

    // Tamma is replying: Send still stores each message at once, in order.
    let second = enqueue(&wf, "Also check the docs");
    let third = enqueue(&wf, "And the changelog");
    assert_eq!(second["position"], 1, "{second}");
    assert_eq!(third["position"], 2, "{third}");
    assert_eq!(
        states(&wf),
        [
            ("First question".to_owned(), "picked".to_owned()),
            ("Also check the docs".to_owned(), "waiting".to_owned()),
            ("And the changelog".to_owned(), "waiting".to_owned()),
        ]
    );

    gate.release.send(()).unwrap();
    runner.join();
    // Two turns: the first message, then both that piled up, read together.
    assert_eq!(
        chat.texts(),
        ["First question", "Also check the docs\n\nAnd the changelog"]
    );
    assert!(items(&wf).is_empty(), "{:?}", items(&wf));
    let submitted = h.events_of("ORC.MESSAGE.SUBMITTED");
    assert_eq!(submitted.len(), 2, "{submitted:?}");
    // Queue events carry ids and state only, never the person's text.
    let changes = h.events_of("ORC.QUEUE.CHANGED");
    assert_eq!(changes.len(), 9, "{changes:?}");
    for e in &changes {
        let mut keys: Vec<&String> = e.as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(keys, ["projectId", "queueId", "state"], "{e}");
    }
    runner.release();
}

#[test]
fn a_waiting_message_can_be_edited_or_removed_until_it_is_picked_up() {
    let h = Harness::new();
    let (chat, gate) = Gate::new(1);
    let wf = open_with(&h, chat.clone());
    let runner = Runner::default();
    runner.install(&wf, true);

    let first = enqueue(&wf, "Start the release");
    gate.began.recv_timeout(WAIT).unwrap();
    let second = enqueue(&wf, "Use version 2");
    let third = enqueue(&wf, "Never mind this one");

    // The picked-up message is no longer the person's to change.
    let e = wf
        .orc_queue_edit(json!({"project_id": "proj", "queue_id": first["queue_id"], "text": "x"}))
        .unwrap_err();
    assert!(e.message.contains("picked it up"), "{}", e.message);
    let e = wf
        .orc_queue_remove(json!({"project_id": "proj", "queue_id": first["queue_id"]}))
        .unwrap_err();
    assert!(e.message.contains("picked it up"), "{}", e.message);

    wf.orc_queue_edit(
        json!({"project_id": "proj", "queue_id": second["queue_id"], "text": "Use version 3"}),
    )
    .unwrap();
    wf.orc_queue_remove(json!({"project_id": "proj", "queue_id": third["queue_id"]}))
        .unwrap();
    // An empty edit is refused, like an empty message.
    assert!(wf
        .orc_queue_edit(json!({"project_id": "proj", "queue_id": second["queue_id"], "text": "  "}))
        .is_err());

    gate.release.send(()).unwrap();
    runner.join();
    assert_eq!(chat.texts(), ["Start the release", "Use version 3"]);
    let e = wf
        .orc_queue_edit(json!({"project_id": "proj", "queue_id": second["queue_id"], "text": "y"}))
        .unwrap_err();
    assert!(e.message.contains("read it"), "{}", e.message);
    let e = wf
        .orc_queue_remove(json!({"project_id": "proj", "queue_id": "no-such-message"}))
        .unwrap_err();
    assert!(e.message.contains("No queued message"), "{}", e.message);
    runner.release();
}

#[test]
fn an_edit_racing_the_pick_up_has_exactly_one_winner() {
    for round in 0..8 {
        let h = Harness::new();
        let (chat, _gate) = Gate::new(0);
        let wf = open_with(&h, chat.clone());
        let runner = Runner::default();
        runner.install(&wf, false);
        let queued = enqueue(&wf, "original");
        let barrier = Arc::new(Barrier::new(2));
        let (wf2, b2) = (wf.clone(), barrier.clone());
        let drain = std::thread::spawn(move || {
            b2.wait();
            wf2.orc_queue_drain("proj").unwrap();
        });
        barrier.wait();
        let edit = wf.orc_queue_edit(
            json!({"project_id": "proj", "queue_id": queued["queue_id"], "text": "edited"}),
        );
        drain.join().unwrap();
        // Whatever won, the turn read exactly what the queue said it would.
        match edit {
            Ok(_) => assert_eq!(chat.texts(), ["edited"], "round {round}"),
            Err(e) => {
                assert!(
                    e.message.contains("can no longer be changed"),
                    "{}",
                    e.message
                );
                assert_eq!(chat.texts(), ["original"], "round {round}");
            }
        }
        runner.release();
    }
}

#[test]
fn waiting_messages_survive_a_restart_and_are_read_after_it() {
    let h = Harness::new();
    let (chat, _gate) = Gate::new(0);
    {
        let wf = open_with(&h, chat.clone());
        let runner = Runner::default();
        // The daemon stops before its runner reads the queue.
        runner.install(&wf, false);
        enqueue(&wf, "Rename the save button");
        enqueue(&wf, "And its label");
        assert_eq!(runner.kicks.load(Ordering::SeqCst), 2);
        runner.release();
    }
    assert!(chat.texts().is_empty());
    let wf = open_with(&h, chat.clone());
    let report = wf.recover().unwrap();
    assert_eq!(report["chat_queues_resumed"], 1, "{report}");
    assert_eq!(chat.texts(), ["Rename the save button\n\nAnd its label"]);
    assert!(items(&wf).is_empty());
}

/// Starts a triage run when it reads the person's message; then, if it `dies`, stops
/// mid-reply, as a daemon stopped while Tamma answers.
#[derive(Debug)]
struct StartsATriage {
    dies: bool,
    texts: Mutex<Vec<String>>,
}

impl StartsATriage {
    fn new(dies: bool) -> Arc<Self> {
        Arc::new(Self {
            dies,
            texts: Mutex::new(Vec::new()),
        })
    }
}

impl ChatModel for StartsATriage {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        let first = {
            let mut texts = self.texts.lock().unwrap();
            texts.push(req.text.clone());
            texts.iter().filter(|t| *t == TRIAGE).count() == 1 && req.text == TRIAGE
        };
        if first {
            return Ok(ChatReply {
                models: Default::default(),
                text: "Starting a triage.".into(),
                tool_calls: vec![ToolCall {
                    tool: "workflow.start".into(),
                    args: json!({"definition_id": "adl.triage", "issue_id": "ISSUE-7"}),
                }],
                provider_instance_id: None,
                output_tokens: 1,
            });
        }
        assert!(!self.dies, "the daemon stopped mid-reply");
        Ok(ChatReply {
            models: Default::default(),
            text: "Noted.".into(),
            tool_calls: vec![],
            provider_instance_id: None,
            output_tokens: 1,
        })
    }
}

const TRIAGE: &str = "Triage ISSUE-7 please";

#[test]
fn a_restart_mid_reply_never_runs_the_turn_again_and_shows_it_for_the_person() {
    let h = Harness::new();
    {
        let wf = open_with(&h, StartsATriage::new(true));
        let died = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            enqueue(&wf, TRIAGE);
        }));
        assert!(died.is_err());
    }
    let started = || h.events_of("WORKFLOW.RUN.STARTED").len();
    assert_eq!(started(), 1);

    // Reading the message again would start a second run.
    let chat = StartsATriage::new(false);
    let wf = open_with(&h, chat.clone());
    wf.recover().unwrap();
    // The cut-off turn already started a run: it is not run again, and the person sees it.
    assert_eq!(started(), 1);
    // (The model may be asked for the run's own steps; never for the person's message.)
    let read_message = || {
        let texts = chat.texts.lock().unwrap();
        texts.iter().filter(|t| *t == TRIAGE).count()
    };
    assert_eq!(read_message(), 0);
    let submitted = || h.events_of("ORC.MESSAGE.SUBMITTED").len();
    assert_eq!(submitted(), 1);
    let listed = items(&wf);
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0]["state"], "interrupted");
    assert!(listed[0]["reason"]
        .as_str()
        .unwrap()
        .contains("Send it again"));

    // Sending it again is the person's choice: a new turn of its own.
    wf.orc_queue_send_again(json!({"project_id": "proj", "queue_id": listed[0]["queue_id"]}))
        .unwrap();
    assert!(read_message() >= 1);
    assert_eq!(submitted(), 2);
    assert!(items(&wf).is_empty());
    assert_eq!(started(), 2);
    let e = wf
        .orc_queue_send_again(json!({"project_id": "proj", "queue_id": listed[0]["queue_id"]}))
        .unwrap_err();
    assert!(e.message.contains("could not read"), "{}", e.message);
}

#[test]
fn a_restart_after_the_reply_finished_replays_it_without_a_second_turn() {
    let h = Harness::new();
    let (chat, _gate) = Gate::new(0);
    let wf = open_with(&h, chat.clone());
    // The daemon stops after the turn's receipt but before the queue settles: that write fails.
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER stop_before_settling BEFORE UPDATE OF state ON chat_queue_batches
         BEGIN SELECT RAISE(ABORT, 'the daemon stopped'); END;",
    )
    .unwrap();
    let queued = wf
        .orc_queue_enqueue(
            json!({"project_id": "proj", "text": "hello", "command_id": "cmd-1"}),
            "local:test",
            None,
            true,
        )
        .unwrap();
    assert_eq!(chat.texts(), ["hello"]);
    assert_eq!(states(&wf), [("hello".to_owned(), "picked".to_owned())]);
    db.execute_batch("DROP TRIGGER stop_before_settling;")
        .unwrap();
    drop(wf);
    let wf = open_with(&h, chat.clone());
    wf.recover().unwrap();
    assert_eq!(chat.texts(), ["hello"]);
    assert!(items(&wf).is_empty());
    // The same command id again is the message already stored.
    let again = wf
        .orc_queue_enqueue(
            json!({"project_id": "proj", "text": "hello", "command_id": "cmd-1"}),
            "local:test",
            None,
            true,
        )
        .unwrap();
    assert_eq!(again["queue_id"], queued["queue_id"]);
    assert_eq!(again["replayed"], true);
    assert_eq!(chat.texts(), ["hello"]);
}

#[test]
fn the_queue_refuses_what_it_cannot_hold_and_never_drops_a_message() {
    let h = Harness::new();
    let (chat, _gate) = Gate::new(0);
    let wf = open_with(&h, chat.clone());
    let runner = Runner::default();
    runner.install(&wf, false);
    for n in 0..tamma_workflows::orc::queue::MAX_WAITING {
        enqueue(&wf, &format!("message {n}"));
    }
    let e = wf
        .orc_queue_enqueue(
            json!({"project_id": "proj", "text": "one more"}),
            "local:test",
            None,
            true,
        )
        .unwrap_err();
    assert!(e.message.contains("already waiting"), "{}", e.message);
    // Another project is not held back by this one.
    wf.orc_queue_enqueue(
        json!({"project_id": "other", "text": "hi"}),
        "local:test",
        None,
        true,
    )
    .unwrap();
    let long = "x".repeat(tamma_workflows::orc::MAX_TEXT_CHARS + 1);
    assert!(wf
        .orc_queue_enqueue(
            json!({"project_id": "other", "text": long}),
            "local:test",
            None,
            true
        )
        .is_err());
    assert!(wf
        .orc_queue_enqueue(
            json!({"project_id": "other", "text": "  "}),
            "local:test",
            None,
            true
        )
        .is_err());
    // A batch stops at the chat's own limit for one message, and at a change of author.
    let half = "y".repeat(tamma_workflows::orc::MAX_TEXT_CHARS / 2);
    for (who, text) in [
        ("local:test", &half),
        ("local:test", &half),
        ("local:b", &half),
    ] {
        wf.orc_queue_enqueue(
            json!({"project_id": "third", "text": text}),
            who,
            None,
            true,
        )
        .unwrap();
    }
    assert_eq!(wf.orc_queue_drain("third").unwrap(), 3);
    assert_eq!(chat.texts().len(), 3);
    runner.release();
}

#[test]
fn a_message_tamma_could_not_read_shows_why_and_can_be_sent_again() {
    let h = Harness::new();
    let (chat, _gate) = Gate::new(0);
    let wf = open_with(&h, chat.clone());
    let runner = Runner::default();
    runner.install(&wf, false);
    let queued = wf
        .orc_queue_enqueue(
            json!({"project_id": "proj", "text": "See the log",
                   "attachments": [{"name": "pasted-1.txt", "content": "line 1\n"}]}),
            "local:test",
            None,
            true,
        )
        .unwrap();
    // Its attachment cannot be written: the turn fails before Tamma reads it.
    let blocked = h.config().dir.join("attachments").join("proj");
    std::fs::create_dir_all(blocked.parent().unwrap()).unwrap();
    std::fs::write(&blocked, "not a folder").unwrap();
    wf.orc_queue_drain("proj").unwrap();
    let listed = items(&wf);
    assert_eq!(listed[0]["state"], "failed", "{listed:?}");
    assert!(listed[0]["reason"].as_str().unwrap().contains("attachment"));
    assert_eq!(listed[0]["attachments"], json!(["pasted-1.txt"]));
    assert!(chat.texts().is_empty());

    std::fs::remove_file(&blocked).unwrap();
    wf.orc_queue_edit(json!({"project_id": "proj", "queue_id": queued["queue_id"], "text": ""}))
        .unwrap();
    wf.orc_queue_send_again(json!({"project_id": "proj", "queue_id": queued["queue_id"]}))
        .unwrap();
    wf.orc_queue_drain("proj").unwrap();
    assert_eq!(chat.texts().len(), 1);
    assert!(items(&wf).is_empty());
    runner.release();
}

#[test]
fn two_projects_may_use_the_same_command_id() {
    let h = Harness::new();
    let (chat, _gate) = Gate::new(0);
    let wf = open_with(&h, chat.clone());
    for project in ["proj", "other"] {
        wf.orc_queue_enqueue(
            json!({"project_id": project, "text": format!("hi from {project}"), "command_id": "cmd-1"}),
            "local:test",
            None,
            true,
        )
        .unwrap();
        let left = wf.orc_queue_list(json!({"project_id": project})).unwrap();
        assert_eq!(left["items"], json!([]), "{left}");
    }
    assert_eq!(chat.texts(), ["hi from proj", "hi from other"]);
}

#[test]
fn the_queue_keeps_no_text_or_files_of_a_read_or_removed_message() {
    let h = Harness::new();
    let (chat, _gate) = Gate::new(0);
    let wf = open_with(&h, chat);
    let runner = Runner::default();
    runner.install(&wf, false);
    let send = |text: &str| {
        wf.orc_queue_enqueue(
            json!({"project_id": "proj", "text": text,
                   "attachments": [{"name": "pasted-1.txt", "content": "line 1\n"}]}),
            "local:test",
            None,
            true,
        )
        .unwrap()
    };
    let removed = send("take this back");
    send("read this");
    wf.orc_queue_remove(json!({"project_id": "proj", "queue_id": removed["queue_id"]}))
        .unwrap();
    wf.orc_queue_drain("proj").unwrap();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let count = |sql: &str| db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(count("SELECT COUNT(*) FROM chat_queue"), 2);
    assert_eq!(
        count("SELECT COUNT(*) FROM chat_queue WHERE text != '' OR attachments IS NOT NULL"),
        0
    );
    assert_eq!(
        count("SELECT COUNT(*) FROM chat_queue_batches WHERE raw != ''"),
        0
    );
    runner.release();
}
