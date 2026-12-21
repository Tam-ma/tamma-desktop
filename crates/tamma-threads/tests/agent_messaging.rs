//! Drive a real thread attempt while a channel-backed provider holds the turn open.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod common;
use common::{ok, Fx};
use serde_json::{json, Value};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;
use tamma_threads::{Governance, ProviderPort, Result, Threads, TurnRequest, TurnResult};

#[derive(Debug)]
struct Provider {
    started: mpsc::Sender<TurnRequest>,
    finish: Mutex<mpsc::Receiver<&'static str>>,
}

impl ProviderPort for Provider {
    fn inventory(&self) -> Result<Vec<Value>> {
        Ok(vec![])
    }
    fn turn(&self, req: &TurnRequest) -> Result<TurnResult> {
        self.started.send(req.clone()).unwrap();
        let status = self
            .finish
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(20));
        // Every test that starts a turn joins its thread, so a panic here fails that test. A
        // `Disconnected` comes only after the test itself failed and dropped its harness.
        let status = match status {
            Ok(status) => status,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                panic!("the test ended before this turn did: see the test's own failure")
            }
            Err(mpsc::RecvTimeoutError::Timeout) => panic!("the test never finished this turn"),
        };
        Ok(TurnResult {
            status: status.into(),
            output: "turn output".into(),
            instance_id: None,
            model: None,
            requested_model: None,
            reported_model: None,
            handoff: None,
            attempts: vec![],
            output_tokens: 0,
            reason: None,
        })
    }
}

#[derive(Debug)]
struct Policy(&'static str);
impl Governance for Policy {
    fn decide(&self, key: &str) -> &'static str {
        assert_eq!(key, "thread.agent_message.cross_project");
        self.0
    }
}

/// Before the automation tutorial is finished.
#[derive(Debug)]
struct TutorialUnfinished;
impl Governance for TutorialUnfinished {
    fn decide(&self, _key: &str) -> &'static str {
        "automated"
    }
    fn automation_on(&self) -> bool {
        false
    }
}

struct Harness {
    fx: Fx,
    t: Arc<Threads>,
    started: mpsc::Receiver<TurnRequest>,
    finish: mpsc::Sender<&'static str>,
}
impl Harness {
    fn new(decision: &'static str) -> Self {
        Self::with(Arc::new(Policy(decision)))
    }
    fn with(governance: Arc<dyn Governance>) -> Self {
        let fx = Fx::new();
        let (tx, started) = mpsc::channel();
        let (finish, rx) = mpsc::channel();
        let mut cfg = fx.config();
        cfg.providers = Arc::new(Provider {
            started: tx,
            finish: Mutex::new(rx),
        });
        cfg.governance = governance;
        // A host that hands threads a worktree flow: a child may work in another repository.
        cfg.worktree_flow = Some(common::flow_with_child_repos("project"));
        let t = Arc::new(Threads::open(cfg, fx.sink()).unwrap());
        Self {
            fx,
            t,
            started,
            finish,
        }
    }
    fn root(&self, project: &str) -> String {
        ok(
            &self.t,
            "thread.create",
            json!({"title":"Sender","project_id":project,"repo_path":self.fx.repo_str()}),
        )["thread_id"]
            .as_str()
            .unwrap()
            .into()
    }
    fn start(&self, id: &str) -> (std::thread::JoinHandle<()>, TurnRequest) {
        let t = self.t.clone();
        let id = id.to_owned();
        let join = std::thread::spawn(move || t.drive(&id).unwrap());
        (
            join,
            self.started.recv_timeout(Duration::from_secs(5)).unwrap(),
        )
    }
    fn end(&self, join: std::thread::JoinHandle<()>) {
        self.finish.send("completed").unwrap();
        join.join().unwrap();
    }
    fn agent(&self) -> (String, String, std::thread::JoinHandle<()>) {
        let a = self.root("p");
        ok(
            &self.t,
            "thread.queue",
            json!({"thread_id":a,"text":"start"}),
        );
        let (join, req) = self.start(&a);
        (a, req.agent_token.unwrap().expose().into(), join)
    }
}

fn message(target: &str, token: &str) -> Value {
    json!({"thread_id":target,"mode":"queue","text":"peer request","agent_token":token})
}

#[test]
fn identity_wrapper_revocation_and_limits() {
    let h = Harness::new("human");
    let b = h.root("p");
    let (a, token, join) = h.agent();
    let p = message(&b, &token);
    let receipt = ok(&h.t, "thread.send", p.clone());
    let items = ok(&h.t, "thread.messages", json!({"thread_id":b}));
    assert_eq!(items["messages"][0]["message_id"], receipt["message_id"]);
    let history =
        h.t.thread_history("p", Some(&a), Some(&b), false, None, 1)
            .unwrap();
    let newest = &history["messages"][0];
    assert_eq!(newest["message_id"], receipt["message_id"]);
    assert_eq!(newest["sender_thread_title"], "Sender");
    assert_eq!(newest["body"], "peer request");
    let m = &items["messages"][0];
    assert_eq!(m["sender_thread_id"], a);
    assert_eq!(m["sender_kind"], "agent");
    assert_eq!(m["hop"], 1);
    let detail = ok(&h.t, "thread.get", json!({"thread_id":a}));
    assert_eq!(m["sender_attempt_id"], detail["attempts"][0]["attempt_id"]);
    assert_eq!(detail["messages"][0]["sender_kind"], "user");
    assert!(!detail.to_string().contains(&token));
    assert_eq!(
        common::err_code(&h.t, "thread.send", message(&a, &token)),
        "AGENT_SELF_SEND"
    );
    assert_eq!(
        common::err_code(
            &h.t,
            "thread.wait",
            json!({"thread_id":a,"agent_token":token})
        ),
        "AGENT_SELF_WAIT"
    );
    for bad in [
        json!({"thread_id":b,"text":"x","sender_thread_id":a}),
        json!({"thread_id":b,"text":"x","mode":"restart","agent_token":token}),
    ] {
        assert_eq!(
            h.t.call("thread.send", "test", bad).unwrap_err().code,
            tamma_core::ErrorCode::InvalidParams
        );
    }
    let c = h.root("p");
    for _ in 1..30 {
        ok(&h.t, "thread.send", message(&c, &token));
    }
    let err = h.t.call("thread.send", "test", p.clone()).unwrap_err();
    assert_eq!(err.stable_code(), Some("AGENT_RATE_LIMITED"));
    assert!(err.data.unwrap()["retry_after_ms"].as_i64().unwrap() > 0);
    h.end(join);
    assert_eq!(
        common::err_code(&h.t, "thread.send", p),
        "AGENT_TOKEN_INVALID"
    );
    let (join, req) = h.start(&b);
    assert!(req
        .input
        .contains(&format!("thread \"Sender\" ({a}), not the user.")));
    assert!(req.input.ends_with("peer request"));
    h.end(join);
    assert!(h.fx.rejected().is_empty());
}

#[test]
fn an_agent_token_identifies_its_thread_and_project_only() {
    let h = Harness::new("human");
    let (a, token, join) = h.agent();
    let (thread, project) = h.t.agent_identity(&token).unwrap();
    assert_eq!(thread, a);
    assert_eq!(project, "p");
    assert!(h.t.agent_identity("tamma_agent_not-a-real-token").is_err());
    h.end(join);
}

/// The hook setup of an agent's checkout is recorded when its thread is made, and comes back
/// with the checkout (the agent's commits compare against it).
#[test]
fn an_agents_checkout_carries_its_hook_baseline() {
    let h = Harness::new("human");
    let (id, token, join) = h.agent();
    let checkout = h.t.agent_checkout(&token).unwrap().unwrap();
    // Its own worktree, made from the person's repository.
    assert_ne!(
        std::fs::canonicalize(&checkout.path).unwrap(),
        std::fs::canonicalize(&h.fx.repo).unwrap()
    );
    assert_eq!(
        std::fs::canonicalize(checkout.original.as_ref().unwrap()).unwrap(),
        std::fs::canonicalize(&h.fx.repo).unwrap()
    );
    let baseline = checkout.hook_baseline.expect("recorded at creation");
    assert!(baseline["base"].is_string(), "{baseline}");
    assert!(baseline["hooks_dir"].is_string(), "{baseline}");
    // Older thread databases may not have recorded a hook baseline for this checkout.
    let db = rusqlite::Connection::open(h.fx.home.join("threads/threads.sqlite")).unwrap();
    db.execute(
        "DELETE FROM thread_hook_baselines WHERE thread_id=?1",
        [&id],
    )
    .unwrap();
    let restored = h.t.agent_checkout(&token).unwrap().unwrap();
    assert_eq!(restored.path, checkout.path);
    assert_eq!(restored.original, checkout.original);
    assert!(restored.hook_baseline.is_none());
    assert!(h.t.agent_checkout("tamma_agent_not-a-real-token").is_err());
    h.end(join);
}

#[test]
fn hop_depth_follows_consumed_messages() {
    let h = Harness::new("automated");
    let a = h.root("p");
    let b = h.root("p");
    ok(&h.t, "thread.queue", json!({"thread_id":a,"text":"start"}));
    for depth in 1..=9 {
        let (source, target) = if depth % 2 == 1 { (&a, &b) } else { (&b, &a) };
        let (join, req) = h.start(source);
        let p = message(target, req.agent_token.unwrap().expose());
        if depth <= 8 {
            ok(&h.t, "thread.send", p);
        } else {
            assert_eq!(common::err_code(&h.t, "thread.send", p), "AGENT_HOP_LIMIT");
        }
        h.end(join);
    }
}

#[test]
fn settings_and_governance_gate_cross_project_delivery() {
    for decision in ["human", "automated"] {
        let h = Harness::new(decision);
        let target = h.root("another-project");
        let (_, token, join) = h.agent();
        let p = message(&target, &token);
        assert_eq!(
            common::err_code(&h.t, "thread.send", p.clone()),
            "AGENT_MESSAGING_DISABLED"
        );
        ok(
            &h.t,
            "config.set_local",
            json!({"path":"agents.messaging.cross_project","value":true}),
        );
        if decision == "human" {
            assert_eq!(
                common::err_code(&h.t, "thread.send", p.clone()),
                "AGENT_MESSAGE_NEEDS_APPROVAL"
            );
        } else {
            ok(&h.t, "thread.send", p.clone());
        }
        ok(
            &h.t,
            "config.set_local",
            json!({"path":"agents.messaging.enabled","value":false}),
        );
        assert_eq!(
            common::err_code(&h.t, "thread.send", p.clone()),
            "AGENT_MESSAGING_DISABLED"
        );
        let db = rusqlite::Connection::open(h.fx.home.join("threads/threads.sqlite")).unwrap();
        db.execute("UPDATE agent_tokens SET expires_at=unixepoch()-1", [])
            .unwrap();
        assert_eq!(
            common::err_code(&h.t, "thread.send", p),
            "AGENT_TOKEN_INVALID"
        );
        h.end(join);
    }
}

#[test]
fn waits_expire_and_wake_on_commit() {
    let h = Harness::new("human");
    let a = h.root("p");
    let id = ok(&h.t, "thread.queue", json!({"thread_id":a,"text":"work"}))["message_id"].clone();
    let (join, _) = h.start(&a);
    let start = std::time::Instant::now();
    assert_eq!(
        ok(
            &h.t,
            "thread.wait",
            json!({"thread_id":a,"timeout_ms":1000})
        )["timed_out"],
        true
    );
    assert!(start.elapsed() < Duration::from_secs(2));
    let t = h.t.clone();
    let waiter = std::thread::spawn(move || {
        ok(
            &t,
            "thread.wait",
            json!({"thread_id":a,"timeout_ms":5000,"after_message_id":id}),
        )
    });
    h.end(join);
    let result = waiter.join().unwrap();
    assert_eq!(result["timed_out"], false);
    assert_eq!(result["last_attempt"]["output"], "turn output");
}

#[test]
fn live_steer_advances_depth_before_the_provider_reads_it() {
    let h = Harness::new("human");
    let (source, token, source_join) = h.agent();
    let target = h.root("p");
    ok(
        &h.t,
        "thread.queue",
        json!({"thread_id":target,"text":"first"}),
    );
    let (target_join, req) = h.start(&target);
    let received = ok(
        &h.t,
        "thread.send",
        json!({"thread_id":target,"text":"change course","agent_token":token}),
    );
    assert_eq!(received["outcome"], "steered");
    let input = req.execution.try_steer().unwrap();
    assert!(input.contains(&source));
    assert!(input.ends_with("change course"));
    assert!(req.execution.try_steer().is_none());
    let third = h.root("p");
    ok(
        &h.t,
        "thread.send",
        message(&third, req.agent_token.unwrap().expose()),
    );
    assert_eq!(
        ok(&h.t, "thread.messages", json!({"thread_id":third}))["messages"][0]["hop"],
        2
    );
    h.finish.send("completed").unwrap();
    h.finish.send("completed").unwrap();
    source_join.join().unwrap();
    target_join.join().unwrap();
}

#[test]
fn a_transcript_cursor_survives_new_arrivals() {
    let h = Harness::new("human");
    let thread = h.root("p");
    let queue = |body| {
        ok(
            &h.t,
            "thread.queue",
            json!({"thread_id":thread,"text":body}),
        )
    };
    let first = queue("first")["message_id"].clone();
    queue("second");
    let page = ok(
        &h.t,
        "thread.messages",
        json!({"thread_id":thread,"limit":1}),
    );
    queue("third");
    let earlier = ok(
        &h.t,
        "thread.messages",
        json!({"thread_id":thread,"before_ordinal":page["messages"][0]["ordinal"]}),
    );
    assert_eq!(earlier["messages"].as_array().unwrap().len(), 1);
    assert_eq!(earlier["messages"][0]["message_id"], first);
}

#[test]
fn migration_upgrades_existing_message() {
    let h = Harness::new("human");
    let a = h.root("p");
    ok(
        &h.t,
        "thread.queue",
        json!({"thread_id":a,"text":"legacy message"}),
    );
    drop(h.t);
    let db = rusqlite::Connection::open(h.fx.home.join("threads/threads.sqlite")).unwrap();
    db.execute_batch("DROP TRIGGER index_message; DROP TRIGGER index_attempt; DROP TABLE thread_transcript; DROP TRIGGER revoke_attempt; DROP TABLE agent_tokens; DROP INDEX messages_sender_time;
        ALTER TABLE thread_messages DROP COLUMN sender_kind; ALTER TABLE thread_messages DROP COLUMN sender_thread_id;
        ALTER TABLE thread_messages DROP COLUMN sender_attempt_id; ALTER TABLE thread_messages DROP COLUMN hop;
        UPDATE meta SET value='1' WHERE key='schema_version';").unwrap();
    drop(db);
    let t = h.fx.threads();
    let m = &ok(&t, "thread.get", json!({"thread_id":a}))["messages"][0];
    assert_eq!(m["sender_kind"], "user");
    assert_eq!(m["hop"], 0);
    assert!(m["sender_thread_id"].is_null());
}

#[test]
fn an_agent_cannot_message_another_thread_until_the_tutorial_is_finished() {
    let h = Harness::with(Arc::new(TutorialUnfinished));
    let target = h.root("p");
    // A person still starts the sender's turn by hand.
    let (_, token, join) = h.agent();
    assert_eq!(
        common::err_code(&h.t, "thread.send", message(&target, &token)),
        "AGENT_MESSAGE_NEEDS_APPROVAL"
    );
    let items = ok(&h.t, "thread.messages", json!({"thread_id":target}));
    assert_eq!(items["messages"], json!([]), "{items}");
    h.end(join);
}

#[test]
fn a_turn_started_by_an_agent_waits_until_the_tutorial_is_finished() {
    // An agent's message arrived while automation was on (before an upgrade).
    let h = Harness::new("automated");
    let target = h.root("p");
    let (_, token, join) = h.agent();
    ok(&h.t, "thread.send", message(&target, &token));
    h.end(join);

    // After the upgrade, nothing starts the target's turn by itself.
    let (tx, started) = mpsc::channel();
    let (finish, rx) = mpsc::channel();
    let mut cfg = h.fx.config();
    cfg.providers = Arc::new(Provider {
        started: tx,
        finish: Mutex::new(rx),
    });
    cfg.governance = Arc::new(TutorialUnfinished);
    let t = Threads::open(cfg, h.fx.sink()).unwrap();
    t.drive(&target).unwrap();
    assert!(
        started.recv_timeout(Duration::from_millis(300)).is_err(),
        "no provider turn ran"
    );
    let thread = ok(&t, "thread.get", json!({"thread_id": target}))["thread"].clone();
    assert!(
        thread["last_error"]
            .as_str()
            .is_some_and(|n| n.contains("automation tutorial")),
        "{thread}"
    );

    assert_eq!(thread["work_state"], "idle", "held, not shown as working");
    // A person's own message, sent with no mode, queues (not a steer for a turn nobody
    // runs) and runs it.
    let sent = ok(
        &t,
        "thread.send",
        json!({"thread_id": target, "text": "go ahead"}),
    );
    assert_eq!(sent["mode"], "queue", "{sent}");
    let t = Arc::new(t);
    let driver = {
        let t = t.clone();
        let target = target.clone();
        std::thread::spawn(move || t.drive(&target).unwrap())
    };
    // The person's message, and the agent's one queued before it, each take a turn. Every turn
    // started is finished until the driver is done: no quiet gap is read as "no more turns",
    // since a slow runner can take longer than any gap between one turn and the next. A turn
    // waits for its finish, so once the driver is done every started turn was received here.
    let mut turns = Vec::new();
    let bound = std::time::Instant::now() + Duration::from_secs(60);
    while !driver.is_finished() {
        assert!(
            std::time::Instant::now() < bound,
            "the driver did not finish in 60 s"
        );
        if let Ok(req) = started.recv_timeout(Duration::from_millis(50)) {
            turns.push(req);
            finish.send("completed").unwrap();
        }
    }
    driver.join().unwrap();
    assert!(!turns.is_empty(), "the person's message ran the thread");
}

#[test]
fn migration_adds_who_answered_an_approval() {
    let h = Harness::new("human");
    h.root("p");
    drop(h.t);
    let db = rusqlite::Connection::open(h.fx.home.join("threads/threads.sqlite")).unwrap();
    db.execute_batch(
        "ALTER TABLE thread_approvals DROP COLUMN answered_by;
         ALTER TABLE thread_approvals DROP COLUMN answered_on_device_id;
         UPDATE meta SET value='3' WHERE key='schema_version';",
    )
    .unwrap();
    drop(db);
    drop(h.fx.threads());
    let db = rusqlite::Connection::open(h.fx.home.join("threads/threads.sqlite")).unwrap();
    let columns: Vec<String> = db
        .prepare("SELECT name FROM pragma_table_info('thread_approvals')")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert!(columns.iter().any(|c| c == "answered_by"));
    assert!(columns.iter().any(|c| c == "answered_on_device_id"));
    let version: String = db
        .query_row(
            "SELECT value FROM meta WHERE key='schema_version'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(version, tamma_threads::db::SCHEMA_VERSION.to_string());
}

#[test]
fn live_session_identity_tracks_the_active_attempt_then_expires() {
    let h = Harness::new("human");
    let (id, token, join) = h.agent();
    let session = h.t.agent_session_info(&token).unwrap();
    let detail = ok(&h.t, "thread.get", json!({"thread_id":id}));
    assert_eq!(session.thread_id, id);
    assert_eq!(session.project_id, "p");
    assert_eq!(
        session.attempt_id,
        detail["attempts"][0]["attempt_id"].as_str().unwrap()
    );
    assert_eq!(
        session.role_id,
        detail["thread"]["role_id"].as_str().unwrap()
    );
    h.end(join);
    assert_eq!(
        h.t.agent_session_info(&token).unwrap_err().stable_code(),
        Some("AGENT_TOKEN_INVALID")
    );
}

#[test]
fn a_peer_wait_records_both_ends_of_the_same_wait_in_the_event_store() {
    let h = Harness::new("human");
    let target = h.root("p");
    let (source, token, active) = h.agent();
    let result = ok(
        &h.t,
        "thread.wait",
        json!({"thread_id":target, "agent_token":token, "timeout_ms":1000}),
    );
    h.end(active);
    assert_eq!(result["timed_out"], false);
    assert_eq!(result["last_attempt"], Value::Null);
    let seen = h.fx.seen.lock().unwrap();
    let waits: Vec<_> = seen
        .events
        .iter()
        .filter(|e| e.event_type.starts_with("THREAD.AGENT_WAIT."))
        .collect();
    assert_eq!(waits.len(), 2);
    assert_eq!(waits[0].event_type, "THREAD.AGENT_WAIT.STARTED");
    assert_eq!(waits[1].event_type, "THREAD.AGENT_WAIT.FINISHED");
    let wait = waits[0].payload["waitId"].as_str().unwrap();
    assert!(!wait.is_empty());
    for event in waits {
        assert_eq!(event.payload["fromThreadId"], source);
        assert_eq!(event.payload["toThreadId"], target);
        assert_eq!(event.payload["waitId"], wait);
    }
}

#[test]
fn an_active_session_recovers_its_workflow_reference_from_the_saved_thread() {
    let h = Harness::new("human");
    let (id, token, join) = h.agent();
    let db = rusqlite::Connection::open(h.fx.home.join("threads/threads.sqlite")).unwrap();
    for (stored, expected) in [("flow-plan", Some("flow-plan")), ("", None)] {
        db.execute(
            "UPDATE threads SET root_workflow_id=?1 WHERE thread_id=?2",
            [stored, &id],
        )
        .unwrap();
        let session = h.t.agent_session_info(&token).unwrap();
        assert_eq!(session.root_workflow_id.as_deref(), expected);
        assert_eq!(session.thread_id, id);
    }
    h.end(join);
}

#[test]
fn a_suspension_without_a_reason_preserves_the_message_for_a_provider_switch() {
    let h = Harness::new("human");
    let id = h.root("p");
    let db = rusqlite::Connection::open(h.fx.home.join("threads/threads.sqlite")).unwrap();
    db.execute(
        "UPDATE threads SET options=json_set(options,'$.next_turn_start', json(?1)) WHERE thread_id=?2",
        [r#"{"instance_id":"codex-work","model":"gpt-6.2-astra"}"#, &id],
    ).unwrap();
    let queued = ok(
        &h.t,
        "thread.queue",
        json!({"thread_id":id, "text":"Review the schedule"}),
    );
    let (join, request) = h.start(&id);
    assert_eq!(
        request.start_at,
        Some(("codex-work".into(), "gpt-6.2-astra".into()))
    );
    h.finish.send("suspended").unwrap();
    join.join().unwrap();

    let params = json!({"thread_id":id});
    let detail = ok(&h.t, "thread.get", params.clone());
    assert_eq!(detail["thread"]["last_error"], "suspended: unavailable");
    assert_eq!(detail["messages"][0]["state"], "queued");
    assert_eq!(detail["attempts"][0]["state"], "suspended");
    let events = h.fx.events_of("THREAD.ATTEMPT.SUSPENDED");
    assert_eq!(events.len(), 1);
    assert!(events[0]["reason"].is_null());

    let reopened = h.fx.threads();
    let switch = ok(
        &reopened,
        "thread.switch_provider",
        json!({"thread_id":id,"instance_id":"claude-work"}),
    );
    assert_eq!(switch["provider_instance_id"], "claude-work");
    ok(&reopened, "thread.drive", params.clone());
    let resumed = ok(&reopened, "thread.get", params);
    assert!(resumed["thread"]["last_error"].is_null());
    assert_eq!(resumed["attempts"][1]["state"], "completed");
    assert_eq!(resumed["messages"][0]["message_id"], queued["message_id"]);
    assert_eq!(resumed["messages"][0]["state"], "done");
}

#[test]
fn queued_work_retains_its_saved_role_after_that_role_leaves_the_catalog() {
    let h = Harness::new("human");
    let id = h.root("p");
    ok(
        &h.t,
        "thread.queue",
        json!({"thread_id":id,"text":"Edit the draft"}),
    );
    let db = rusqlite::Connection::open(h.fx.home.join("threads/threads.sqlite")).unwrap();
    db.execute(
        "UPDATE threads SET role_id='archived-editor' WHERE thread_id=?1",
        [&id],
    )
    .unwrap();
    let (join, req) = h.start(&id);
    assert_eq!(req.role, "archived-editor");
    assert!(req.input.contains("Edit the draft"));
    h.end(join);
    let saved = ok(&h.t, "thread.get", json!({"thread_id":id}));
    assert_eq!(saved["thread"]["role_id"], "archived-editor");
    assert_eq!(saved["attempts"][0]["state"], "completed");
}

#[test]
fn an_agent_token_with_a_blank_stored_thread_or_project_has_no_identity() {
    let h = Harness::new("human");
    let (_, token, join) = h.agent();
    let db = rusqlite::Connection::open(h.fx.home.join("threads/threads.sqlite")).unwrap();
    let set = |column: &str, value: &str| {
        db.execute(&format!("UPDATE agent_tokens SET {column}=?1"), [value])
            .unwrap();
    };

    // A blank project is unbound: the built-in tools never run against project "".
    set("project_id", "");
    let err = h.t.agent_identity(&token).unwrap_err();
    assert_eq!(err.stable_code(), Some("THREAD.SCOPE_MISMATCH"));
    assert_eq!(err.message, "agent token is not bound to a project");
    set("project_id", "p");

    // A blank thread is an invalid token.
    let thread: String = db
        .query_row("SELECT thread_id FROM agent_tokens", [], |r| r.get(0))
        .unwrap();
    set("thread_id", "");
    let err = h.t.agent_identity(&token).unwrap_err();
    assert_eq!(err.stable_code(), Some("AGENT_TOKEN_INVALID"));
    set("thread_id", &thread);

    assert_eq!(h.t.agent_identity(&token).unwrap().1, "p");
    h.end(join);
}

#[test]
fn a_token_with_a_blank_stored_identity_never_widens_what_the_agent_may_reach() {
    let h = Harness::new("human");
    let (id, token, join) = h.agent();
    let db = rusqlite::Connection::open(h.fx.home.join("threads/threads.sqlite")).unwrap();
    let set = |column: &str, value: &str| {
        db.execute(&format!("UPDATE agent_tokens SET {column}=?1"), [value])
            .unwrap();
    };
    let invalid = |t: &Threads| {
        t.agent_session_info(&token)
            .unwrap_err()
            .stable_code()
            .map(str::to_owned)
    };

    // A blank project falls back to the saved thread for the session, but list and get deny it.
    set("project_id", "");
    assert_eq!(h.t.agent_session_info(&token).unwrap().project_id, "p");
    for (method, args) in [
        ("thread.list", json!({"agent_token":token})),
        ("thread.get", json!({"thread_id":id,"agent_token":token})),
    ] {
        let err = h.t.call(method, "test", args).unwrap_err();
        assert_eq!(err.stable_code(), Some("THREAD.SCOPE_MISMATCH"), "{method}");
        assert_eq!(err.message, "agent token is not bound to a project");
    }
    set("project_id", "p");

    // A blank thread or attempt makes the token invalid for a session.
    let attempt: String = db
        .query_row("SELECT attempt_id FROM agent_tokens", [], |r| r.get(0))
        .unwrap();
    set("attempt_id", "");
    assert_eq!(invalid(&h.t).as_deref(), Some("AGENT_TOKEN_INVALID"));
    set("attempt_id", &attempt);
    set("thread_id", "");
    assert_eq!(invalid(&h.t).as_deref(), Some("AGENT_TOKEN_INVALID"));
    set("thread_id", &id);
    assert_eq!(h.t.agent_session_info(&token).unwrap().attempt_id, attempt);
    h.end(join);
}

/// Governance that allows everything (the repositories' own settings decide).
#[derive(Debug)]
struct AllowAll;
impl Governance for AllowAll {
    fn decide(&self, _key: &str) -> &'static str {
        "automated"
    }
}

/// A child thread working in `api`, a repository the project recorded besides its folder.
fn child_in_api(h: &Harness) -> (String, std::path::PathBuf) {
    let api = h.fx.repo.join("api");
    std::fs::create_dir_all(&api).unwrap();
    common::git(&api, &["init", "-q", "-b", "main"]);
    for (k, v) in [
        ("user.name", "Test"),
        ("user.email", "test@example.invalid"),
        ("commit.gpgsign", "false"),
    ] {
        common::git(&api, &["config", k, v]);
    }
    std::fs::write(api.join("api.rs"), "x\n").unwrap();
    common::git(&api, &["add", "-A"]);
    common::git(&api, &["commit", "-q", "--no-verify", "-m", "init"]);
    let project = ok(&h.t, "project.add", json!({"path": h.fx.repo}))["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    ok(
        &h.t,
        "project.repos.add",
        json!({"project_id": project, "path": api}),
    );
    let parent = ok(
        &h.t,
        "thread.create",
        json!({"title": "Ship", "role": "orc", "project_id": project, "repo_path": h.fx.repo_str(), "workspace_mode": "shared"}),
    )["thread_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let d = ok(
        &h.t,
        "thread.delegate",
        json!({"parent_thread_id": parent, "role": "developer", "task": "Fix the API", "repo_path": api, "one_shot": false}),
    );
    let child = d["thread"]["thread_id"].as_str().unwrap().to_owned();
    (child, api)
}

#[test]
fn a_repository_that_turns_agent_messaging_off_gives_work_in_it_no_token() {
    let h = Harness::with(Arc::new(AllowAll));
    let (child, api) = child_in_api(&h);
    ok(
        &h.t,
        "config.set_local",
        json!({"repo_path": api, "path": "agents.messaging.enabled", "value": false}),
    );
    let (join, req) = h.start(&child);
    assert!(req.agent_token.is_none());
    h.end(join);
}

/// Sets `agents.messaging.cross_project` for the repository at `repo`, or for this computer.
fn set_cross_project(h: &Harness, repo: Option<&std::path::Path>, value: bool) {
    let mut p = json!({"path": "agents.messaging.cross_project", "value": value});
    if let Some(repo) = repo {
        p["repo_path"] = json!(repo);
    }
    ok(&h.t, "config.set_local", p);
}

/// What the person chooses for one project only (`None` takes it back): kept by Tamma, in no
/// file of the repository.
fn choose_for_project(h: &Harness, value: Option<bool>) {
    let (method, mut p) = match value {
        Some(value) => (
            "config.set_local",
            json!({"path": "agents.messaging.cross_project", "value": value}),
        ),
        None => (
            "config.reset_section",
            json!({"section": "agents.messaging.cross_project"}),
        ),
    };
    p["repo_path"] = json!(h.fx.repo);
    p["scope"] = json!("runtime");
    ok(&h.t, method, p);
}

/// The refusal's stable code and text for a cross-project send.
fn refusal(h: &Harness, target: &str, token: &str) -> (String, String) {
    let e =
        h.t.call("thread.send", "test", message(target, token))
            .expect_err("the send is refused");
    (
        e.stable_code().unwrap_or_default().to_owned(),
        e.message.clone(),
    )
}

fn off(why: &str) -> (String, String) {
    (
        "AGENT_MESSAGING_DISABLED".to_owned(),
        format!("cross-project messaging is disabled: {why}"),
    )
}

#[test]
fn another_repositorys_no_stops_a_cross_project_message_even_when_the_computer_says_yes() {
    let h = Harness::with(Arc::new(AllowAll));
    let (child, api) = child_in_api(&h);
    let target = h.root("another-project");
    let (join, req) = h.start(&child);
    let token = req.agent_token.unwrap().expose().to_owned();
    // Nobody said anything: the default is off, and no repository is blamed for it.
    assert_eq!(
        refusal(&h, &target, &token),
        off("it is off in Settings → Agents")
    );
    set_cross_project(&h, None, true);
    // `api`, where the sender works, says nothing: it does not block.
    ok(&h.t, "thread.send", message(&target, &token));
    // It says no: refused, though the whole computer says yes.
    set_cross_project(&h, Some(&api), false);
    assert_eq!(
        refusal(&h, &target, &token),
        off("the repository api turns it off")
    );
    set_cross_project(&h, Some(&api), true);
    ok(&h.t, "thread.send", message(&target, &token));
    // A file that cannot be read may hold a no to any message, so even the first check refuses.
    let dir = api.join(".tamma");
    let file = dir.join("local.toml");
    let unreadable = || {
        assert_eq!(
            refusal(&h, &target, &token),
            (
                "AGENT_MESSAGING_DISABLED".to_owned(),
                "agent messaging is disabled: the repository api has a .tamma/local.toml that \
                 cannot be read"
                    .to_owned()
            )
        );
    };
    std::fs::write(&file, "not toml [").unwrap();
    unreadable();
    // A no in a form the settings do not take is still a no.
    for text in ["agents = false\n", "[agents]\nmessaging = false\n"] {
        std::fs::write(&file, text).unwrap();
        unreadable();
    }
    // A folder where the file should be.
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    unreadable();
    std::fs::remove_dir(&file).unwrap();
    ok(&h.t, "thread.send", message(&target, &token));
    #[cfg(unix)]
    {
        use std::os::unix::fs::{symlink, PermissionsExt};
        // The file, or its folder, as a link to one that says yes.
        let elsewhere = h.fx.base.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let yes = elsewhere.join("local.toml");
        std::fs::write(&yes, "[agents.messaging]\ncross_project = true\n").unwrap();
        symlink(&yes, &file).unwrap();
        unreadable();
        std::fs::remove_file(&file).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        symlink(&elsewhere, &dir).unwrap();
        unreadable();
        std::fs::remove_file(&dir).unwrap();
        // A folder that cannot be listed (an account that reads everything sees it anyway).
        // Its permissions come back even if the check fails, so the folder can be removed.
        struct Restore(std::path::PathBuf);
        impl Drop for Restore {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
            }
        }
        std::fs::create_dir(&dir).unwrap();
        let restore = Restore(dir.clone());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read_dir(&dir).is_err() {
            unreadable();
        }
        drop(restore);
    }
    ok(&h.t, "thread.send", message(&target, &token));
    h.end(join);
}

/// The refusal of a message whose repository `name` cannot be read: it may have said no to any
/// message, so the first check refuses it.
fn cannot_be_read(name: &str) -> (String, String) {
    (
        "AGENT_MESSAGING_DISABLED".to_owned(),
        format!(
            "agent messaging is disabled: the repository {name} has a .tamma/local.toml that \
             cannot be read"
        ),
    )
}

#[test]
fn a_repository_of_the_project_that_is_gone_or_a_link_still_says_no() {
    let h = Harness::with(Arc::new(AllowAll));
    let (child, _) = child_in_api(&h);
    let web = h.fx.repo.join("services/web");
    std::fs::create_dir_all(&web).unwrap();
    common::git(&web, &["init", "-q", "-b", "main"]);
    let project = ok(&h.t, "thread.get", json!({"thread_id": child}))["thread"]["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let added = ok(
        &h.t,
        "project.repos.add",
        json!({"project_id": project, "path": web}),
    );
    let target = h.root("another-project");
    set_cross_project(&h, None, true);
    set_cross_project(&h, Some(&web), false);
    let (join, req) = h.start(&child);
    let token = req.agent_token.unwrap().expose().to_owned();
    assert_eq!(
        refusal(&h, &target, &token),
        off("the repository services/web turns it off")
    );
    // Moved away, its no may still stand.
    let moved = h.fx.base.join("moved-web");
    std::fs::rename(&web, &moved).unwrap();
    assert_eq!(refusal(&h, &target, &token), cannot_be_read("services/web"));
    std::fs::rename(&moved, &web).unwrap();
    // Swapped for a link to a repository outside the project that says yes.
    #[cfg(unix)]
    {
        let outside = h.fx.base.join("outside-web");
        std::fs::create_dir_all(outside.join(".tamma")).unwrap();
        common::git(&outside, &["init", "-q", "-b", "main"]);
        std::fs::write(
            outside.join(".tamma/local.toml"),
            "[agents.messaging]\ncross_project = true\n",
        )
        .unwrap();
        std::fs::rename(&web, &moved).unwrap();
        std::os::unix::fs::symlink(&outside, &web).unwrap();
        assert_eq!(refusal(&h, &target, &token), cannot_be_read("services/web"));
        std::fs::remove_file(&web).unwrap();
        std::fs::rename(&moved, &web).unwrap();
    }
    // Taken off the project's list, it has no say.
    ok(
        &h.t,
        "project.repos.remove",
        json!({"project_id": project, "name": added["name"]}),
    );
    ok(&h.t, "thread.send", message(&target, &token));
    h.end(join);
}

/// Runs `change` once, the next time agent messaging is worked out for a thread: after the
/// files are read and before the transaction that relies on them.
fn once_after_read(h: &Harness, change: impl Fn(&Threads) + Send + Sync + 'static) {
    let (t, done) = (
        h.t.clone(),
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
    );
    h.fx.faults.on(
        "messaging.after_read",
        Arc::new(move || {
            if !done.swap(true, std::sync::atomic::Ordering::SeqCst) {
                change(&t);
            }
        }),
    );
}

/// The refusal when something it depends on changed while a message was checked.
fn changed() -> (String, String) {
    (
        "AGENT_MESSAGING_DISABLED".to_owned(),
        "agent messaging is disabled: the project's repositories or messaging settings changed \
         while this was checked; try again"
            .to_owned(),
    )
}

#[test]
fn a_project_folder_that_is_gone_refuses_a_message_when_the_project_lists_repositories() {
    let h = Harness::with(Arc::new(AllowAll));
    let (child, _) = child_in_api(&h);
    let target = h.root("another-project");
    set_cross_project(&h, None, true);
    let (join, req) = h.start(&child);
    let token = req.agent_token.unwrap().expose().to_owned();
    let moved = h.fx.base.join("moved-away");
    std::fs::rename(&h.fx.repo, &moved).unwrap();
    assert_eq!(
        refusal(&h, &target, &token),
        (
            "PROJECT.GONE".to_owned(),
            "the project folder is not there".to_owned()
        )
    );
    std::fs::rename(&moved, &h.fx.repo).unwrap();
    ok(&h.t, "thread.send", message(&target, &token));
    h.end(join);
}

#[test]
fn a_messaging_setting_changed_while_a_message_is_checked_refuses_it() {
    let h = Harness::with(Arc::new(AllowAll));
    let (child, api) = child_in_api(&h);
    let target = h.root("another-project");
    set_cross_project(&h, None, true);
    let (join, req) = h.start(&child);
    let token = req.agent_token.unwrap().expose().to_owned();
    ok(&h.t, "thread.send", message(&target, &token));
    // What the person sets for one repository folder, kept by Tamma.
    once_after_read(&h, move |t| {
        ok(
            t,
            "config.set_local",
            json!({"repo_path": api, "path": "agents.messaging.cross_project", "value": true,
                   "scope": "runtime"}),
        );
    });
    assert_eq!(refusal(&h, &target, &token), changed());
    ok(&h.t, "thread.send", message(&target, &token));
    // The switch for the whole computer.
    once_after_read(&h, |t| {
        ok(
            t,
            "config.set_local",
            json!({"path": "agents.messaging.cross_project", "value": false}),
        );
    });
    assert_eq!(refusal(&h, &target, &token), changed());
    assert_eq!(
        refusal(&h, &target, &token),
        off("it is off in Settings → Agents")
    );
    h.end(join);
}

#[test]
fn the_threads_repositories_changed_while_a_message_is_checked_refuse_it() {
    let h = Harness::with(Arc::new(AllowAll));
    let (child, _) = child_in_api(&h);
    let target = h.root("another-project");
    set_cross_project(&h, None, true);
    let (join, req) = h.start(&child);
    let token = req.agent_token.unwrap().expose().to_owned();
    let db = h.fx.home.join("threads/threads.sqlite");
    let id = child.clone();
    once_after_read(&h, move |_| {
        let db = rusqlite::Connection::open(&db).unwrap();
        db.execute(
            "UPDATE threads SET options = json_set(options, '$.rules_repo_ids', json('[]'))
             WHERE thread_id = ?1",
            [&id],
        )
        .unwrap();
    });
    assert_eq!(refusal(&h, &target, &token), changed());
    ok(&h.t, "thread.send", message(&target, &token));
    h.end(join);
}

#[test]
fn a_wait_whose_messaging_settings_changed_while_it_was_checked_is_refused() {
    let h = Harness::with(Arc::new(AllowAll));
    let (child, _) = child_in_api(&h);
    let target = h.root("p");
    let (join, req) = h.start(&child);
    let token = req.agent_token.unwrap().expose().to_owned();
    let wait = json!({"thread_id": target, "agent_token": token, "timeout_ms": 1000});
    // Nothing changes: the wait goes.
    ok(&h.t, "thread.wait", wait.clone());
    once_after_read(&h, |t| {
        ok(
            t,
            "config.set_local",
            json!({"path": "agents.messaging.cross_project", "value": true}),
        );
    });
    let e =
        h.t.call("thread.wait", "test", wait)
            .expect_err("the wait is refused");
    assert_eq!(
        (
            e.stable_code().unwrap_or_default().to_owned(),
            e.message.clone()
        ),
        changed()
    );
    h.end(join);
}

#[test]
fn a_turn_whose_messaging_settings_changed_while_they_were_checked_gets_no_token() {
    let h = Harness::with(Arc::new(AllowAll));
    let (child, _) = child_in_api(&h);
    once_after_read(&h, |t| {
        ok(
            t,
            "config.set_local",
            json!({"path": "agents.messaging.enabled", "value": true}),
        );
    });
    let (join, req) = h.start(&child);
    assert!(req.agent_token.is_none());
    h.end(join);
}

#[test]
fn a_setting_that_cannot_be_worked_out_counts_only_when_it_is_asked() {
    let h = Harness::with(Arc::new(AllowAll));
    // The person turned agent messaging on for this project, so that setting needs nothing else.
    ok(
        &h.t,
        "config.set_local",
        json!({"repo_path": h.fx.repo, "path": "agents.messaging.enabled", "value": true,
               "scope": "runtime"}),
    );
    let (_, token, join) = h.agent();
    let peer = |project: &str| {
        ok(
            &h.t,
            "thread.create",
            json!({"title": "Peer", "project_id": project}),
        )["thread_id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let (same, other) = (peer("p"), peer("q"));
    // The project's config now breaks a governance floor: whether cross-project messages are
    // allowed cannot be worked out.
    let file = h.fx.repo.join(".tamma/local.toml");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "governance = \"none\"\n").unwrap();
    ok(&h.t, "thread.send", message(&same, &token));
    assert_eq!(refusal(&h, &other, &token).0, "CONFIG.GOVERNANCE_FLOOR");
    std::fs::remove_file(&file).unwrap();
    h.end(join);
}

#[test]
fn a_repository_list_that_changes_while_a_message_is_checked_refuses_it() {
    let h = Harness::with(Arc::new(AllowAll));
    let (child, _) = child_in_api(&h);
    let web = h.fx.repo.join("services/web");
    std::fs::create_dir_all(&web).unwrap();
    common::git(&web, &["init", "-q", "-b", "main"]);
    let project = ok(&h.t, "thread.get", json!({"thread_id": child}))["thread"]["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let target = h.root("another-project");
    set_cross_project(&h, None, true);
    set_cross_project(&h, Some(&web), false);
    let (join, req) = h.start(&child);
    let token = req.agent_token.unwrap().expose().to_owned();
    // After the sender's repositories were read and before the send is written, the project
    // records `web`, which says no.
    let (t, once) = (
        h.t.clone(),
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
    );
    h.fx.faults.on(
        "messaging.after_read",
        Arc::new(move || {
            if !once.swap(true, std::sync::atomic::Ordering::SeqCst) {
                ok(
                    &t,
                    "project.repos.add",
                    json!({"project_id": project, "path": web}),
                );
            }
        }),
    );
    assert_eq!(
        refusal(&h, &target, &token),
        (
            "AGENT_MESSAGING_DISABLED".to_owned(),
            "agent messaging is disabled: the project's repositories or messaging settings \
             changed while this was checked; try again"
                .to_owned()
        )
    );
    // Read again, `web`'s no counts.
    assert_eq!(
        refusal(&h, &target, &token),
        off("the repository services/web turns it off")
    );
    h.end(join);
}

#[test]
fn a_no_from_a_repository_the_sender_does_not_work_in_stops_it_too() {
    let h = Harness::with(Arc::new(AllowAll));
    let (child, _) = child_in_api(&h);
    let web = h.fx.repo.join("services/web");
    std::fs::create_dir_all(&web).unwrap();
    common::git(&web, &["init", "-q", "-b", "main"]);
    let project = ok(&h.t, "thread.get", json!({"thread_id": child}))["thread"]["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let added = ok(
        &h.t,
        "project.repos.add",
        json!({"project_id": project, "path": web}),
    );
    let target = h.root("another-project");
    set_cross_project(&h, None, true);
    set_cross_project(&h, Some(&web), false);
    let (join, req) = h.start(&child);
    let token = req.agent_token.unwrap().expose().to_owned();
    assert_eq!(
        refusal(&h, &target, &token),
        off("the repository services/web turns it off")
    );
    // Taken off the project's list, it no longer has a say.
    ok(
        &h.t,
        "project.repos.remove",
        json!({"project_id": project, "name": added["name"]}),
    );
    ok(&h.t, "thread.send", message(&target, &token));
    h.end(join);
}

#[test]
fn the_project_folders_own_no_wins_over_the_computers_yes() {
    let h = Harness::with(Arc::new(AllowAll));
    let target = h.root("another-project");
    let (_, token, join) = h.agent();
    set_cross_project(&h, None, true);
    ok(&h.t, "thread.send", message(&target, &token));
    set_cross_project(&h, Some(&h.fx.repo), false);
    let name = h.fx.repo.file_name().unwrap().to_string_lossy();
    assert_eq!(
        refusal(&h, &target, &token),
        off(&format!("the repository {name} turns it off"))
    );
    // Its yes does not win over the computer's no.
    set_cross_project(&h, Some(&h.fx.repo), true);
    set_cross_project(&h, None, false);
    assert_eq!(
        refusal(&h, &target, &token),
        off("it is off in Settings → Agents")
    );
    h.end(join);
}

#[test]
fn what_the_person_chose_for_this_project_wins_over_every_repository_and_the_computer() {
    let h = Harness::with(Arc::new(AllowAll));
    let (child, api) = child_in_api(&h);
    let target = h.root("another-project");
    let (join, req) = h.start(&child);
    let token = req.agent_token.unwrap().expose().to_owned();
    // The computer, the project folder and `api` all say no.
    set_cross_project(&h, None, false);
    set_cross_project(&h, Some(&h.fx.repo), false);
    set_cross_project(&h, Some(&api), false);
    choose_for_project(&h, Some(true));
    ok(&h.t, "thread.send", message(&target, &token));
    // The settings the person can look at say the same.
    let shown = ok(&h.t, "config.resolve", json!({"repo_path": h.fx.repo}));
    assert_eq!(shown["value"]["agents"]["messaging"]["cross_project"], true);
    // Taken back, the repositories count again.
    choose_for_project(&h, None);
    assert_eq!(refusal(&h, &target, &token).0, "AGENT_MESSAGING_DISABLED");
    // And a no for this project wins over a yes everywhere else.
    set_cross_project(&h, None, true);
    set_cross_project(&h, Some(&h.fx.repo), true);
    set_cross_project(&h, Some(&api), true);
    ok(&h.t, "thread.send", message(&target, &token));
    choose_for_project(&h, Some(false));
    assert_eq!(
        refusal(&h, &target, &token),
        off("it is turned off for this project on this computer")
    );
    h.end(join);
}

#[test]
fn a_repository_that_says_nothing_does_not_block_what_the_project_folder_allows() {
    let h = Harness::with(Arc::new(AllowAll));
    let (child, api) = child_in_api(&h);
    let target = h.root("another-project");
    // Only the project folder says yes (the default is no); `api` says nothing.
    set_cross_project(&h, Some(&h.fx.repo), true);
    let (join, req) = h.start(&child);
    let token = req.agent_token.unwrap().expose().to_owned();
    ok(&h.t, "thread.send", message(&target, &token));
    // Another repository's yes never replaces the project folder's no.
    set_cross_project(&h, Some(&h.fx.repo), false);
    set_cross_project(&h, Some(&api), true);
    assert_eq!(
        common::err_code(&h.t, "thread.send", message(&target, &token)),
        "AGENT_MESSAGING_DISABLED"
    );
    h.end(join);
}
