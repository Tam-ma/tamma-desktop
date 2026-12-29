//! #976 A: the project chat's message queue. Today Send is off while the Orchestrator replies
//! (the Composer's `sending || session` guard), and a daemon restart mid-reply leaves the
//! message unanswered with nothing to show for it. Here every message is stored at once, kept
//! in order, editable and removable until it is picked up, read in a turn of its own, and kept
//! across a restart or a stop; a turn that was cut off is shown, never run a second time.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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
            // Hold until the test releases the gate (or drops `GateHandle` on panic).
            // Never use a wall-clock timeout here: slow runners can take longer than WAIT to
            // fill the queue, which would drain the turn early and hide `CHAT.QUEUE.FULL`.
            let _ = self.release.lock().unwrap().recv();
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

/// The queue as a daemon that went away leaves it: a message picked up stays picked up, since
/// no later write to it lands.
struct Gone(rusqlite::Connection);

impl Gone {
    fn after_pick_up(h: &Harness) -> Self {
        let db = db(h);
        db.execute_batch(
            "CREATE TRIGGER gone BEFORE UPDATE OF state ON chat_queue WHEN OLD.state = 'picked'
             BEGIN SELECT RAISE(ABORT, 'the daemon is gone'); END;",
        )
        .unwrap();
        Gone(db)
    }

    fn back(self) {
        self.0.execute_batch("DROP TRIGGER gone;").unwrap();
    }
}

fn db(h: &Harness) -> rusqlite::Connection {
    rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap()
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
fn messages_sent_during_a_reply_wait_and_each_gets_its_own_turn_in_order() {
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
    // One turn each, in the order they were sent: joined, two messages could mean something
    // neither of them says ("approve" and "thanks").
    assert_eq!(
        chat.texts(),
        ["First question", "Also check the docs", "And the changelog"]
    );
    assert!(items(&wf).is_empty(), "{:?}", items(&wf));
    let submitted = h.events_of("ORC.MESSAGE.SUBMITTED");
    assert_eq!(submitted.len(), 3, "{submitted:?}");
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
        .orc_queue_edit(
            json!({"project_id": "proj", "queue_id": first["queue_id"], "text": "x"}),
            true,
        )
        .unwrap_err();
    assert!(e.message.contains("picked it up"), "{}", e.message);
    let e = wf
        .orc_queue_remove(
            json!({"project_id": "proj", "queue_id": first["queue_id"]}),
            true,
        )
        .unwrap_err();
    assert!(e.message.contains("picked it up"), "{}", e.message);

    wf.orc_queue_edit(
        json!({"project_id": "proj", "queue_id": second["queue_id"], "text": "Use version 3"}),
        true,
    )
    .unwrap();
    wf.orc_queue_remove(
        json!({"project_id": "proj", "queue_id": third["queue_id"]}),
        true,
    )
    .unwrap();
    // An empty edit is refused, like an empty message.
    assert!(wf
        .orc_queue_edit(
            json!({"project_id": "proj", "queue_id": second["queue_id"], "text": "  "}),
            true
        )
        .is_err());

    gate.release.send(()).unwrap();
    runner.join();
    assert_eq!(chat.texts(), ["Start the release", "Use version 3"]);
    let e = wf
        .orc_queue_edit(
            json!({"project_id": "proj", "queue_id": second["queue_id"], "text": "y"}),
            true,
        )
        .unwrap_err();
    assert!(e.message.contains("read it"), "{}", e.message);
    let e = wf
        .orc_queue_remove(
            json!({"project_id": "proj", "queue_id": "no-such-message"}),
            true,
        )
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
            true,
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
    assert_eq!(chat.texts(), ["Rename the save button", "And its label"]);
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
                // Include a read-only lookup alongside workflow.start so the orchestrator
                // takes a second model round (a single workflow.start finishes in plain code).
                tool_calls: vec![
                    ToolCall {
                        tool: "workflow.start".into(),
                        args: json!({"definition_id": "adl.triage", "issue_id": "ISSUE-7"}),
                    },
                    ToolCall {
                        tool: "workflow.list".into(),
                        args: json!({}),
                    },
                ],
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
        // The daemon is gone mid-reply: nothing after that is written to the queue.
        let gone = Gone::after_pick_up(&h);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            enqueue(&wf, TRIAGE);
        }));
        assert_eq!(states(&wf), [(TRIAGE.to_owned(), "picked".to_owned())]);
        gone.back();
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

    // Sending it again is the person's choice: a new turn of its own, which may start the work
    // again once the first run is over.
    db(&h)
        .execute("UPDATE workflows SET status = 'completed'", [])
        .unwrap();
    wf.orc_queue_send_again(
        json!({"project_id": "proj", "queue_id": listed[0]["queue_id"]}),
        true,
    )
    .unwrap();
    assert!(read_message() >= 1);
    assert_eq!(submitted(), 2);
    assert!(items(&wf).is_empty());
    assert_eq!(started(), 2);
    let e = wf
        .orc_queue_send_again(
            json!({"project_id": "proj", "queue_id": listed[0]["queue_id"]}),
            true,
        )
        .unwrap_err();
    assert!(e.message.contains("could not read"), "{}", e.message);
}

#[test]
fn a_restart_after_the_reply_finished_replays_it_without_a_second_turn() {
    let h = Harness::new();
    let (chat, _gate) = Gate::new(0);
    let wf = open_with(&h, chat.clone());
    // The daemon stops after the turn's receipt but before the queue settles: that write fails.
    let gone = Gone::after_pick_up(&h);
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
    gone.back();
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
    // The app says the limit in the person's language: the daemon gives it, the app never
    // keeps its own copy.
    assert_eq!(
        e.data,
        Some(json!({"code": "CHAT.QUEUE.FULL", "limit": tamma_workflows::orc::queue::MAX_WAITING}))
    );
    // Another project is not held back by this one.
    wf.orc_queue_enqueue(
        json!({"project_id": "other", "text": "hi"}),
        "local:test",
        None,
        true,
    )
    .unwrap();
    let long = "x".repeat(tamma_workflows::orc::MAX_TEXT_CHARS + 1);
    let e = wf
        .orc_queue_enqueue(
            json!({"project_id": "other", "text": long}),
            "local:test",
            None,
            true,
        )
        .unwrap_err();
    assert_eq!(
        e.data,
        Some(json!({"code": "CHAT.TEXT.TOO_LONG", "limit": tamma_workflows::orc::MAX_TEXT_CHARS}))
    );
    assert!(wf
        .orc_queue_enqueue(
            json!({"project_id": "other", "text": "  "}),
            "local:test",
            None,
            true
        )
        .is_err());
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
    assert_eq!(listed[0]["failure"], "other", "{listed:?}");
    assert_eq!(listed[0]["attachments"], json!(["pasted-1.txt"]));
    assert!(chat.texts().is_empty());

    std::fs::remove_file(&blocked).unwrap();
    wf.orc_queue_edit(
        json!({"project_id": "proj", "queue_id": queued["queue_id"], "text": ""}),
        true,
    )
    .unwrap();
    wf.orc_queue_send_again(
        json!({"project_id": "proj", "queue_id": queued["queue_id"]}),
        true,
    )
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
    wf.orc_queue_remove(
        json!({"project_id": "proj", "queue_id": removed["queue_id"]}),
        true,
    )
    .unwrap();
    wf.orc_queue_drain("proj").unwrap();
    let db = db(&h);
    let count = |sql: &str| db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(count("SELECT COUNT(*) FROM chat_queue"), 2);
    assert_eq!(
        count("SELECT COUNT(*) FROM chat_queue WHERE text != '' OR attachments IS NOT NULL"),
        0
    );
    runner.release();
}

/// Answers each turn with the next of `replies` (an error, or a panic), then "Noted.", and
/// keeps what each turn read and the model it was sent to.
#[derive(Debug, Default)]
struct Scripted {
    replies: Mutex<Vec<Turn>>,
    read: Mutex<Vec<(String, Option<String>)>>,
    prompts: Mutex<Vec<String>>,
    /// No account can answer ([`ChatModel::can_answer`]).
    out: AtomicBool,
    /// What the host says when asked whether it is stopping.
    stopping: Arc<AtomicBool>,
}

#[derive(Debug)]
enum Turn {
    Fails(PortError),
    /// The daemon begins to stop while the turn is live, which ends it.
    CutOff(PortError),
    Panics,
}

impl Scripted {
    /// `replies`, the last one first.
    fn new(replies: Vec<Turn>) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies),
            read: Mutex::default(),
            prompts: Mutex::default(),
            out: AtomicBool::default(),
            stopping: Arc::default(),
        })
    }

    fn texts(&self) -> Vec<String> {
        let read = self.read.lock().unwrap();
        read.iter().map(|(text, _)| text.clone()).collect()
    }
}

impl ChatModel for Scripted {
    fn can_answer(&self, _req: &ChatRequest) -> bool {
        !self.out.load(Ordering::SeqCst)
    }

    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        let model = req.model.as_ref().map(|m| m.model.clone());
        self.read.lock().unwrap().push((req.text.clone(), model));
        self.prompts.lock().unwrap().push(req.prompt.clone());
        let next = self.replies.lock().unwrap().pop();
        match next {
            Some(Turn::Fails(e)) => return Err(e),
            Some(Turn::CutOff(e)) => {
                self.stopping.store(true, Ordering::SeqCst);
                return Err(e);
            }
            Some(Turn::Panics) => panic!("the reply broke"),
            None => {}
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

/// What a provider turn answers once the daemon is stopping: the live one is ended, and a new
/// one is refused.
fn stopping() -> Turn {
    let mut e = PortError::retryable("Tamma is stopping.");
    e.reason = Some(tamma_providers::turns::DAEMON_STOPPING.to_owned());
    Turn::Fails(e)
}

/// A turn that fails with `code`.
fn fails(code: &str) -> Turn {
    let mut e = PortError::retryable("The daemon's own words.");
    e.reason = Some(code.to_owned());
    Turn::Fails(e)
}

fn id_of(queued: &Value) -> Value {
    json!({"project_id": "proj", "queue_id": queued["queue_id"]})
}

/// Why the queue is paused, and whether it goes on by itself.
fn paused(wf: &Workflows) -> (Value, Value) {
    let list = wf.orc_queue_list(json!({"project_id": "proj"})).unwrap();
    (list["paused"].clone(), list["resumes_itself"].clone())
}

fn pair(text: &str, state: &str) -> (String, String) {
    (text.to_owned(), state.to_owned())
}

#[test]
fn a_graceful_stop_keeps_every_waiting_message_and_shows_the_cut_off_one() {
    let h = Harness::new();
    {
        let chat = Scripted::new(vec![stopping(), stopping(), stopping()]);
        let wf = open_with(&h, chat.clone());
        let runner = Runner::default();
        runner.install(&wf, false);
        for text in ["Being read", "Waits first", "Waits second"] {
            enqueue(&wf, text);
        }
        wf.orc_queue_drain("proj").unwrap();
        assert_eq!(chat.texts(), ["Being read"], "nothing new is picked up");
        assert_eq!(
            states(&wf),
            [
                pair("Being read", "interrupted"),
                pair("Waits first", "waiting"),
                pair("Waits second", "waiting"),
            ]
        );
        runner.release();
    }
    let chat = Scripted::new(vec![]);
    let wf = open_with(&h, chat.clone());
    wf.recover().unwrap();
    assert_eq!(chat.texts(), ["Waits first", "Waits second"]);
    assert_eq!(states(&wf), [pair("Being read", "interrupted")]);
}

#[test]
fn a_message_whose_reply_failed_keeps_its_text_and_files_and_says_why() {
    let h = Harness::new();
    let chat = Scripted::new(vec![Turn::Fails(PortError::retryable(
        "The provider did not answer.",
    ))]);
    let wf = open_with(&h, chat.clone());
    let runner = Runner::default();
    runner.install(&wf, false);
    let failed = wf
        .orc_queue_enqueue(
            json!({"project_id": "proj", "text": "See the log",
                   "attachments": [{"name": "pasted-1.txt", "content": "line 1\n"}]}),
            "local:test",
            None,
            true,
        )
        .unwrap();
    enqueue(&wf, "And this");
    wf.orc_queue_drain("proj").unwrap();
    // The next message still gets its turn.
    assert_eq!(chat.texts().len(), 2);
    let left = items(&wf);
    assert_eq!(states(&wf), [pair("See the log", "failed")]);
    assert_eq!(left[0]["attachments"], json!(["pasted-1.txt"]));
    assert_eq!(left[0]["failure"], "unavailable", "{left:?}");

    wf.orc_queue_send_again(
        json!({"project_id": "proj", "queue_id": failed["queue_id"]}),
        true,
    )
    .unwrap();
    wf.orc_queue_drain("proj").unwrap();
    assert!(chat.texts()[2].contains("pasted-1.txt"), "{chat:?}");
    assert!(items(&wf).is_empty());
    runner.release();
}

#[test]
fn each_message_is_read_with_its_own_model_pick_and_its_own_files() {
    let h = Harness::new();
    let chat = Scripted::new(vec![]);
    let wf = open_with(&h, chat.clone());
    let runner = Runner::default();
    runner.install(&wf, false);
    let send = |text: &str, more: Value| {
        let mut raw = json!({"project_id": "proj", "text": text});
        for (k, v) in more.as_object().unwrap() {
            raw[k] = v.clone();
        }
        wf.orc_queue_enqueue(raw, "local:test", None, true).unwrap();
    };
    let pick = |model: &str| json!({"instance_id": "acct", "model": model});
    let file = json!([{"name": "pasted-1.txt", "content": "line 1\n"}]);
    send("one", json!({"model": pick("large"), "attachments": file}));
    send("two", json!({"model": pick("small")}));
    send("three", json!({}));
    wf.orc_queue_drain("proj").unwrap();
    let read = chat.read.lock().unwrap().clone();
    let models: Vec<Option<&str>> = read.iter().map(|(_, m)| m.as_deref()).collect();
    assert_eq!(models, [Some("large"), Some("small"), None], "{read:?}");
    assert!(read[0].0.contains("pasted-1.txt"), "{read:?}");
    assert_eq!(read[1].0, "two");
    assert_eq!(read[2].0, "three");
    runner.release();
}

#[test]
fn a_reply_that_breaks_frees_the_queue_and_shows_its_message() {
    let h = Harness::new();
    let chat = Scripted::new(vec![Turn::Panics]);
    let wf = open_with(&h, chat.clone());
    let runner = Runner::default();
    runner.install(&wf, false);
    enqueue(&wf, "Breaks");
    enqueue(&wf, "Waits");
    let drained = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        wf.orc_queue_drain("proj").unwrap()
    }));
    assert_eq!(drained.ok(), Some(2), "the queue goes on after it");
    assert_eq!(chat.texts(), ["Breaks", "Waits"]);
    assert_eq!(states(&wf), [pair("Breaks", "interrupted")]);
    runner.release();
}

#[test]
fn a_write_that_fails_after_the_reply_neither_sticks_nor_forgets_what_came_meanwhile() {
    let settle = "orc.queue.settle";
    let h = Harness::new();
    let (chat, gate) = Gate::new(1);
    let wf = open_with(&h, chat.clone());
    let runner = Runner::default();
    runner.install(&wf, false);
    // A passing failure is tried again.
    h.faults.arm(settle, 1);
    gate.release.send(()).unwrap();
    enqueue(&wf, "Zeroth");
    assert_eq!(wf.orc_queue_drain("proj").unwrap(), 1);
    assert_eq!(h.faults.remaining(settle), 0, "the write was tried again");
    assert!(items(&wf).is_empty(), "{:?}", items(&wf));
    gate.began.recv_timeout(WAIT).unwrap();

    // One that outlasts the tries ends the reader, unless more came while it read.
    *chat.hold.lock().unwrap() = 1;
    enqueue(&wf, "First");
    let reader = {
        let wf = wf.clone();
        std::thread::spawn(move || wf.orc_queue_drain("proj"))
    };
    gate.began.recv_timeout(WAIT).unwrap();
    enqueue(&wf, "Second");
    assert_eq!(wf.orc_queue_drain("proj").unwrap(), 0, "one reader");
    h.faults
        .arm(settle, tamma_workflows::orc::queue::SETTLE_TRIES);
    gate.release.send(()).unwrap();
    reader.join().unwrap().unwrap();
    assert_eq!(h.faults.remaining(settle), 0);
    assert_eq!(chat.texts(), ["Zeroth", "First", "Second"]);
    assert!(items(&wf).is_empty(), "{:?}", items(&wf));
    runner.release();
}

#[test]
fn one_command_id_is_one_message_however_often_it_arrives() {
    let h = Harness::new();
    let chat = Scripted::new(vec![Turn::Fails(PortError::retryable("No answer."))]);
    let wf = open_with(&h, chat.clone());
    let runner = Runner::default();
    runner.install(&wf, false);
    let send = |text: &str| {
        wf.orc_queue_enqueue(
            json!({"project_id": "proj", "text": text, "command_id": "cmd-1"}),
            "local:test",
            None,
            true,
        )
    };
    let first = send("Rename the button").unwrap();
    // The same id with other text is another message: refused, never answered as if stored.
    let e = send("Rename the label").unwrap_err();
    assert_eq!(e.stable_code(), Some("CHAT.QUEUE.COMMAND_REUSED"), "{e}");
    // Changing the waiting message does not make the late retry a new one.
    let queue_id = first["queue_id"].clone();
    wf.orc_queue_edit(
        json!({"project_id": "proj", "queue_id": queue_id, "text": "Rename both"}),
        true,
    )
    .unwrap();
    assert_eq!(send("Rename the button").unwrap()["queue_id"], queue_id);
    wf.orc_queue_drain("proj").unwrap();
    assert_eq!(states(&wf), [pair("Rename both", "failed")]);
    wf.orc_queue_send_again(json!({"project_id": "proj", "queue_id": queue_id}), true)
        .unwrap();
    // Nor does sending it again.
    let late = send("Rename the button").unwrap();
    assert_eq!(late["queue_id"], queue_id, "{late}");
    assert_eq!(late["replayed"], true);
    wf.orc_queue_drain("proj").unwrap();
    assert_eq!(chat.texts(), ["Rename both", "Rename both"]);
    assert_eq!(send("Rename the button").unwrap()["replayed"], true);
    assert!(items(&wf).is_empty());
    runner.release();
}

#[test]
fn every_refusal_has_a_code_the_message_box_can_explain() {
    let h = Harness::new();
    let (chat, gate) = Gate::new(1);
    let wf = open_with(&h, chat);
    let runner = Runner::default();
    runner.install(&wf, true);
    let picked = enqueue(&wf, "Picked up");
    gate.began.recv_timeout(WAIT).unwrap();
    let waiting = enqueue(&wf, "Waiting");
    let removed = enqueue(&wf, "Removed");
    let id = |v: &Value| json!({"project_id": "proj", "queue_id": v["queue_id"]});
    let edit = |v: &Value, text: &str| {
        let mut raw = id(v);
        raw["text"] = json!(text);
        wf.orc_queue_edit(raw, true).unwrap_err()
    };
    wf.orc_queue_remove(id(&removed), true).unwrap();
    let long = "x".repeat(tamma_workflows::orc::MAX_TEXT_CHARS + 1);
    let refused = [
        (edit(&picked, "x"), "CHAT.QUEUE.PICKED"),
        (
            wf.orc_queue_remove(id(&picked), true).unwrap_err(),
            "CHAT.QUEUE.PICKED",
        ),
        (edit(&removed, "x"), "CHAT.QUEUE.REMOVED"),
        (edit(&waiting, &long), "CHAT.TEXT.TOO_LONG"),
        (
            wf.orc_queue_enqueue(
                json!({"project_id": "proj", "text": long}),
                "local:test",
                None,
                true,
            )
            .unwrap_err(),
            "CHAT.TEXT.TOO_LONG",
        ),
    ];
    for (e, code) in refused {
        assert_eq!(e.stable_code(), Some(code), "{e}");
    }
    for n in 1..tamma_workflows::orc::queue::MAX_WAITING {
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
    assert_eq!(e.stable_code(), Some("CHAT.QUEUE.FULL"), "{e}");
    gate.release.send(()).unwrap();
    runner.join();
    assert_eq!(edit(&picked, "x").stable_code(), Some("CHAT.QUEUE.READ"));
    runner.release();
}

/// Tamma's own question is answered by its model, so the model must know that a waiting "ok"
/// came before it.
#[test]
fn a_turn_says_when_its_message_was_written_before_tammas_latest_words() {
    let h = Harness::new();
    let chat = Scripted::new(vec![]);
    let wf = open_with(&h, chat.clone());
    let runner = Runner::default();
    runner.install(&wf, false);
    enqueue(&wf, "Deploy it?");
    enqueue(&wf, "ok");
    wf.orc_queue_drain("proj").unwrap();
    enqueue(&wf, "yes");
    wf.orc_queue_drain("proj").unwrap();
    let prompts = chat.prompts.lock().unwrap().clone();
    let says = |n: usize| prompts[n].contains("does not answer, approve or confirm anything");
    assert_eq!([says(0), says(1), says(2)], [false, true, false]);
    assert!(prompts[2].contains("User: yes"), "{}", prompts[2]);
    runner.release();
}

/// The same for the messages Tamma handles without a chat turn: an issue it could not take on,
/// and a status check that did not finish.
#[test]
fn a_request_tamma_could_not_carry_out_keeps_its_text() {
    let h = Harness::new();
    let chat = Scripted::new(vec![]);
    let wf = open_with(&h, chat.clone());
    let runner = Runner::default();
    runner.install(&wf, false);
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    // No issue source is connected here.
    enqueue(&wf, "work on issue #12");
    wf.orc_queue_drain("proj").unwrap();
    h.faults.arm("workflow.stage.after_commit", 1);
    enqueue(&wf, "What's waiting on me?");
    wf.orc_queue_drain("proj").unwrap();
    assert_eq!(h.faults.remaining("workflow.stage.after_commit"), 0);
    assert_eq!(
        states(&wf),
        [
            pair("work on issue #12", "failed"),
            pair("What's waiting on me?", "failed"),
        ]
    );
    assert!(chat.texts().is_empty(), "{chat:?}");
    runner.release();
}

/// #980 second review: an outage of the accounts belongs to no message. The one being read says
/// so; the rest keep waiting, across a restart too, and are read once an account is back.
#[test]
fn an_account_outage_fails_one_message_and_the_rest_wait_for_an_account() {
    use tamma_workflows::ports::{
        NO_ACCOUNT, PROVIDERS_UNAVAILABLE, QUOTA_EXHAUSTED, WAITING_FOR_LIMITS,
    };
    for code in [
        QUOTA_EXHAUSTED,
        PROVIDERS_UNAVAILABLE,
        NO_ACCOUNT,
        WAITING_FOR_LIMITS,
    ] {
        let h = Harness::new();
        let chat = Scripted::new(vec![fails(code), fails(code), fails(code)]);
        chat.out.store(true, Ordering::SeqCst);
        let wf = open_with(&h, chat.clone());
        let runner = Runner::default();
        runner.install(&wf, false);
        for text in ["one", "two", "three"] {
            enqueue(&wf, text);
        }
        wf.orc_queue_drain("proj").unwrap();
        let one_failed = [
            pair("one", "failed"),
            pair("two", "waiting"),
            pair("three", "waiting"),
        ];
        assert_eq!(states(&wf), one_failed, "{code}");
        assert_eq!(items(&wf)[0]["failure"], code);
        assert_eq!(paused(&wf), (json!(code), json!(true)));
        // Nothing that asks for the queue to be read spends another message meanwhile.
        wf.orc_queue_drain("proj").unwrap();
        wf.chat_queue_tick().unwrap();
        wf.orc_queue_drain("proj").unwrap();
        assert_eq!(states(&wf), one_failed, "{code}");
        runner.release();
        drop(wf);

        let wf = open_with(&h, chat.clone());
        wf.recover().unwrap();
        assert_eq!(states(&wf), one_failed, "{code}: after a restart");
        // An account is back: the tick reads on by itself.
        chat.replies.lock().unwrap().clear();
        chat.out.store(false, Ordering::SeqCst);
        wf.chat_queue_tick().unwrap();
        assert_eq!(chat.texts(), ["one", "two", "three"], "{code}");
        assert_eq!(states(&wf), [pair("one", "failed")], "{code}");
        assert_eq!(paused(&wf).0, Value::Null);
    }
}

/// When Tamma cannot tell that the cause is over (a full disk, or an account that looks ready
/// and is not), it does not spend one message a minute finding out: the person says when.
#[test]
fn a_queue_paused_with_no_sign_of_recovery_waits_for_the_person() {
    use tamma_workflows::ports::QUOTA_EXHAUSTED;
    for code in ["disk_full", QUOTA_EXHAUSTED] {
        let h = Harness::new();
        let chat = Scripted::new(vec![fails(code)]);
        let wf = open_with(&h, chat.clone());
        let runner = Runner::default();
        runner.install(&wf, false);
        let first = enqueue(&wf, "one");
        enqueue(&wf, "two");
        wf.orc_queue_drain("proj").unwrap();
        runner.install(&wf, true);
        enqueue(&wf, "three");
        wf.chat_queue_tick().unwrap();
        runner.join();
        assert_eq!(chat.texts(), ["one"], "{code}");
        assert_eq!(paused(&wf), (json!(code), json!(false)));
        // Only the person goes on, as for their other queued words.
        let e = wf
            .orc_queue_resume(json!({"project_id": "proj"}), false)
            .unwrap_err();
        assert_eq!(e.stable_code(), Some("CHAT.QUEUE.PERSON_ONLY"), "{e}");
        wf.orc_queue_resume(json!({"project_id": "proj"}), true)
            .unwrap();
        runner.join();
        assert_eq!(chat.texts(), ["one", "two", "three"], "{code}");
        assert_eq!(paused(&wf).0, Value::Null);
        wf.orc_queue_send_again(id_of(&first), true).unwrap();
        runner.join();
        assert!(items(&wf).is_empty(), "{:?}", items(&wf));
        runner.release();
    }
}

/// Send again on the failed message is a way to go on too, and keeps the order.
#[test]
fn sending_the_failed_message_again_resumes_a_paused_queue_in_order() {
    let h = Harness::new();
    let chat = Scripted::new(vec![fails(tamma_workflows::ports::QUOTA_EXHAUSTED)]);
    chat.out.store(true, Ordering::SeqCst);
    let wf = open_with(&h, chat.clone());
    let runner = Runner::default();
    runner.install(&wf, false);
    let first = enqueue(&wf, "one");
    enqueue(&wf, "two");
    wf.orc_queue_drain("proj").unwrap();
    wf.orc_queue_send_again(id_of(&first), true).unwrap();
    wf.orc_queue_drain("proj").unwrap();
    assert_eq!(chat.texts(), ["one", "one", "two"]);
    assert!(items(&wf).is_empty(), "{:?}", items(&wf));
    runner.release();
}

/// #980 second review: the acknowledgement was lost, the person took the stored copy back and
/// presses Send on the draft. Answering "already stored" would drop their words.
#[test]
fn a_send_after_its_stored_copy_was_removed_is_never_called_sent() {
    let h = Harness::new();
    let chat = Scripted::new(vec![]);
    let wf = open_with(&h, chat.clone());
    let runner = Runner::default();
    runner.install(&wf, false);
    let send = |id: &str| {
        wf.orc_queue_enqueue(
            json!({"project_id": "proj", "text": "Rename the button", "command_id": id}),
            "local:test",
            None,
            true,
        )
    };
    let stored = send("cmd-1").unwrap();
    wf.orc_queue_remove(id_of(&stored), true).unwrap();
    let e = send("cmd-1").unwrap_err();
    assert_eq!(e.stable_code(), Some("CHAT.QUEUE.REMOVED"), "{e}");
    // The message box sends it under a new id.
    assert_eq!(send("cmd-2").unwrap()["replayed"], false);
    wf.orc_queue_drain("proj").unwrap();
    assert_eq!(chat.texts(), ["Rename the button"]);
    runner.release();
}

/// A command id stands for the whole message: the same words to another model are another one.
#[test]
fn one_command_id_never_stands_for_two_model_picks() {
    let h = Harness::new();
    let wf = open_with(&h, Scripted::new(vec![]));
    let runner = Runner::default();
    runner.install(&wf, false);
    let send = |more: Value| {
        let mut raw = json!({"project_id": "proj", "text": "Plan it", "command_id": "cmd-1"});
        for (k, v) in more.as_object().unwrap() {
            raw[k] = v.clone();
        }
        wf.orc_queue_enqueue(raw, "local:test", None, true)
    };
    let large = json!({"instance_id": "acct", "model": "large"});
    let first = json!({"model": large, "options": {"reasoning_effort": "high"}});
    send(first.clone()).unwrap();
    assert_eq!(send(first).unwrap()["replayed"], true);
    for other in [
        json!({}),
        json!({"model": {"instance_id": "acct", "model": "small"}, "options": {"reasoning_effort": "high"}}),
        json!({"model": large, "options": {"reasoning_effort": "low"}}),
    ] {
        let e = send(other.clone()).unwrap_err();
        assert_eq!(
            e.stable_code(),
            Some("CHAT.QUEUE.COMMAND_REUSED"),
            "{other}"
        );
    }
    runner.release();
}

/// Stop reply ends that reply only, and the queue knows it was stopped, not refused.
#[test]
fn a_stopped_reply_is_told_apart_from_one_the_provider_failed() {
    let h = Harness::new();
    let chat = Scripted::new(vec![fails(tamma_workflows::ports::TURN_CANCELLED)]);
    let wf = open_with(&h, chat.clone());
    let runner = Runner::default();
    runner.install(&wf, false);
    enqueue(&wf, "stop me");
    enqueue(&wf, "and this");
    wf.orc_queue_drain("proj").unwrap();
    assert_eq!(states(&wf), [pair("stop me", "failed")]);
    assert_eq!(items(&wf)[0]["failure"], "cancelled");
    assert_eq!(chat.texts(), ["stop me", "and this"]);
    runner.release();
}

/// The live turn the stopping daemon ends answers `cancelled`, like a person's Stop: only the
/// daemon's own word that it is stopping tells them apart.
#[test]
fn a_live_turn_the_stopping_daemon_ends_is_cut_off_and_nothing_more_is_read() {
    let h = Harness::new();
    let mut cancelled = PortError::retryable("The provider did not complete the reply.");
    cancelled.reason = Some(tamma_workflows::ports::TURN_CANCELLED.to_owned());
    let chat = Scripted::new(vec![Turn::CutOff(cancelled)]);
    let wf = open_with(&h, chat.clone());
    let stopping = chat.stopping.clone();
    wf.set_chat_queue_stopping(Arc::new(move || stopping.load(Ordering::SeqCst)));
    let runner = Runner::default();
    runner.install(&wf, false);
    enqueue(&wf, "being read");
    enqueue(&wf, "waits");
    wf.orc_queue_drain("proj").unwrap();
    assert_eq!(chat.texts(), ["being read"]);
    assert_eq!(
        states(&wf),
        [pair("being read", "interrupted"), pair("waits", "waiting")]
    );
    runner.release();
}

/// A database error that outlasts the tries leaves the message "being read" with no reader: the
/// tick settles it, without a new message and without a second turn.
#[test]
fn the_tick_settles_a_message_a_database_error_left_being_read() {
    let h = Harness::new();
    let chat = Scripted::new(vec![]);
    let wf = open_with(&h, chat.clone());
    let runner = Runner::default();
    runner.install(&wf, false);
    enqueue(&wf, "hello");
    h.faults.arm(
        "orc.queue.settle",
        tamma_workflows::orc::queue::SETTLE_TRIES,
    );
    wf.orc_queue_drain("proj").unwrap_err();
    assert_eq!(states(&wf), [pair("hello", "picked")]);
    runner.install(&wf, true);
    wf.chat_queue_tick().unwrap();
    runner.join();
    assert!(items(&wf).is_empty(), "{:?}", items(&wf));
    assert_eq!(chat.texts(), ["hello"]);
    runner.release();
}

/// A reply that fails after it started a run: the row says so, and sending the message again
/// does not start the same work beside it while that run is open.
#[test]
fn sending_again_never_starts_the_work_of_a_failed_reply_twice() {
    let h = Harness::new();
    let chat = StartsThenFails::new();
    let wf = open_with(&h, chat);
    let runner = Runner::default();
    runner.install(&wf, false);
    let started = || h.events_of("WORKFLOW.RUN.STARTED").len();
    let run_is = |status: &str| {
        db(&h)
            .execute("UPDATE workflows SET status = ?1", [status])
            .unwrap();
    };
    let queued = enqueue(&wf, TRIAGE);
    wf.orc_queue_drain("proj").unwrap();
    assert_eq!(states(&wf), [pair(TRIAGE, "failed")]);
    assert_eq!(started(), 1);
    run_is("waiting");
    assert_eq!(items(&wf)[0]["started"], true);
    let again = || {
        wf.orc_queue_send_again(id_of(&queued), true).unwrap();
        wf.orc_queue_drain("proj").unwrap();
        started()
    };
    assert_eq!(again(), 1, "the run it started is still open");
    // It failed again, having started nothing itself: what the first reply started still counts.
    assert_eq!(items(&wf)[0]["started"], true);
    run_is("cancelled");
    assert_eq!(items(&wf)[0]["started"], false);
    assert_eq!(again(), 2, "the person may have it done again");
    runner.release();
}

/// Starts a triage run on every message, then fails to finish the reply.
#[derive(Debug)]
struct StartsThenFails(AtomicUsize);

impl StartsThenFails {
    fn new() -> Arc<Self> {
        Arc::new(Self(AtomicUsize::new(0)))
    }
}

impl ChatModel for StartsThenFails {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        if req.text != TRIAGE || self.0.fetch_add(1, Ordering::SeqCst) % 2 == 1 {
            return Err(PortError::retryable("No answer."));
        }
        Ok(ChatReply {
            models: Default::default(),
            text: String::new(),
            // Include a read-only lookup alongside workflow.start so the orchestrator
            // takes a second model round (a single workflow.start finishes in plain code).
            tool_calls: vec![
                ToolCall {
                    tool: "workflow.start".into(),
                    args: json!({"definition_id": "adl.triage", "issue_id": "ISSUE-7"}),
                },
                ToolCall {
                    tool: "workflow.list".into(),
                    args: json!({}),
                },
            ],
            provider_instance_id: None,
            output_tokens: 1,
        })
    }
}

/// The app's copy of the queue changes with every `ORC.QUEUE.CHANGED`.
fn resumed(h: &Harness) -> Vec<Value> {
    h.events_of("ORC.QUEUE.CHANGED")
        .into_iter()
        .filter(|e| e["state"] == "resumed")
        .collect()
}

/// #980 third review: a pause lifted without a word left the app's banner up until the next
/// message was picked, and a press of Try now left no record.
#[test]
fn lifting_a_pause_tells_the_app_both_when_an_account_is_back_and_when_the_person_says_so() {
    use tamma_workflows::ports::QUOTA_EXHAUSTED;
    // An account is back, and the tick sees it.
    let h = Harness::new();
    let chat = Scripted::new(vec![fails(QUOTA_EXHAUSTED)]);
    chat.out.store(true, Ordering::SeqCst);
    let wf = open_with(&h, chat.clone());
    enqueue(&wf, "one");
    enqueue(&wf, "two");
    assert_eq!(paused(&wf), (json!(QUOTA_EXHAUSTED), json!(true)));
    wf.chat_queue_tick().unwrap();
    assert!(resumed(&h).is_empty(), "no account yet");
    chat.out.store(false, Ordering::SeqCst);
    wf.chat_queue_tick().unwrap();
    assert_eq!(paused(&wf).0, Value::Null);
    assert_eq!(
        resumed(&h),
        [json!({"projectId": "proj", "state": "resumed"})]
    );

    // The person presses Try now.
    let h = Harness::new();
    let chat = Scripted::new(vec![fails("disk_full")]);
    let wf = open_with(&h, chat.clone());
    enqueue(&wf, "one");
    enqueue(&wf, "two");
    assert_eq!(paused(&wf), (json!("disk_full"), json!(false)));
    assert!(resumed(&h).is_empty());
    wf.orc_queue_resume(json!({"project_id": "proj"}), true)
        .unwrap();
    assert_eq!(chat.texts(), ["one", "two"]);
    assert_eq!(
        resumed(&h),
        [json!({"projectId": "proj", "state": "resumed"})]
    );
    // Nothing to lift: nothing to say.
    wf.orc_queue_resume(json!({"project_id": "proj"}), true)
        .unwrap();
    assert_eq!(resumed(&h).len(), 1);
}

/// Each turn proposes or starts a triage in its first reply; the reply after the tool results
/// fails `fail_first` times, then answers.
#[derive(Debug)]
struct StartsEachTurn {
    fail_first: AtomicUsize,
}

impl StartsEachTurn {
    fn new(fail_first: usize) -> Arc<Self> {
        Arc::new(Self {
            fail_first: AtomicUsize::new(fail_first),
        })
    }
}

impl ChatModel for StartsEachTurn {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        if !req.prompt.contains("Tool request:") {
            return Ok(ChatReply {
                models: Default::default(),
                text: String::new(),
                tool_calls: vec![ToolCall {
                    tool: "workflow.start".into(),
                    args: json!({"definition_id": "adl.triage", "issue_id": "ISSUE-7"}),
                }],
                provider_instance_id: None,
                output_tokens: 1,
            });
        }
        let left = self.fail_first.load(Ordering::SeqCst);
        if left > 0 {
            self.fail_first.store(left - 1, Ordering::SeqCst);
            return Err(PortError::retryable("No answer."));
        }
        Ok(ChatReply {
            models: Default::default(),
            text: "Done.".into(),
            tool_calls: vec![],
            provider_instance_id: None,
            output_tokens: 1,
        })
    }
}

/// #980 third review: the run starts in one transaction and its record in the turn in a later
/// one. A daemon that dies in between must not let Send again start the same work twice.
#[test]
fn a_run_started_just_before_the_daemon_died_still_counts_after_a_restart() {
    let h = Harness::new();
    let started = || h.events_of("WORKFLOW.RUN.STARTED").len();
    let queued = {
        let wf = open_with(&h, StartsEachTurn::new(0));
        h.faults.arm("orc.tool.before_record", 1);
        let queued = enqueue(&wf, TRIAGE);
        assert_eq!(h.faults.remaining("orc.tool.before_record"), 0);
        assert_eq!(started(), 1);
        assert_eq!(states(&wf), [pair(TRIAGE, "failed")]);
        queued
    };
    db(&h)
        .execute("UPDATE workflows SET status = 'waiting'", [])
        .unwrap();
    let wf = open_with(&h, StartsEachTurn::new(0));
    wf.recover().unwrap();
    assert_eq!(items(&wf)[0]["started"], true, "{:?}", items(&wf));
    wf.orc_queue_send_again(id_of(&queued), true).unwrap();
    assert_eq!(started(), 1, "one run");
    assert!(items(&wf).is_empty(), "{:?}", items(&wf));
}

/// #980 third review: a first reply that put the work on a card for the person started no run,
/// yet the card is the same work: Send again must not propose it a second time.
#[test]
fn a_card_an_earlier_reply_proposed_counts_like_a_run_it_started() {
    let h = Harness::new();
    let wf = open_with(&h, StartsEachTurn::new(1));
    // Every start waits for the person's approval.
    wf.governance_dial_set(json!({"value": 0, "expected_generation": 0}), "local:test")
        .unwrap();
    let queued = enqueue(&wf, TRIAGE);
    assert_eq!(states(&wf), [pair(TRIAGE, "failed")]);
    let cards = h.events_of("ORC.TOOL.APPROVAL_REQUIRED");
    assert_eq!(cards.len(), 1, "{cards:?}");
    let proposal = cards[0]["proposalId"].clone();
    wf.orc_queue_send_again(id_of(&queued), true).unwrap();
    assert!(items(&wf).is_empty(), "{:?}", items(&wf));
    assert_eq!(h.events_of("ORC.TOOL.APPROVAL_REQUIRED").len(), 1);
    // The first card still waits, and starts the work once.
    wf.orc_approve_start(
        json!({"project_id": "proj", "proposal_id": proposal}),
        "local:test",
    )
    .unwrap();
    assert_eq!(h.events_of("WORKFLOW.RUN.STARTED").len(), 1);
}

/// #980 fourth review: Send again on the failed message lifts the pause, and the app hears so.
#[test]
fn sending_again_lifts_the_pause_and_tells_the_app() {
    let h = Harness::new();
    let chat = Scripted::new(vec![fails("disk_full")]);
    let wf = open_with(&h, chat.clone());
    let first = enqueue(&wf, "one");
    enqueue(&wf, "two");
    assert_eq!(paused(&wf), (json!("disk_full"), json!(false)));
    assert!(resumed(&h).is_empty());
    wf.orc_queue_send_again(id_of(&first), true).unwrap();
    assert_eq!(paused(&wf).0, Value::Null);
    assert_eq!(
        resumed(&h),
        [json!({"projectId": "proj", "state": "resumed"})]
    );
    assert_eq!(chat.texts(), ["one", "one", "two"]);
}

/// The app keeps a message's command id for at most 15 minutes (`KEEP_MS` in
/// `apps/desktop/src/lib/chat/send-ids.ts`). That is a floor only while the daemon remembers an
/// id longer: it keeps every id for good, so a retry long after is still the same message.
#[test]
fn the_daemon_remembers_a_command_id_far_longer_than_the_app_keeps_it() {
    let h = Harness::new();
    let chat = Scripted::new(vec![]);
    let wf = open_with(&h, chat.clone());
    let send = || {
        wf.orc_queue_enqueue(
            json!({"project_id": "proj", "text": "yes", "command_id": "cmd-1"}),
            "local:test",
            None,
            true,
        )
        .unwrap()
    };
    send();
    h.clock.advance(30 * 24 * 60 * 60_000);
    assert_eq!(send()["replayed"], true);
    assert_eq!(chat.texts(), ["yes"]);
}
