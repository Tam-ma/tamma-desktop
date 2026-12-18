//! Adversarial coverage for agent-to-agent messaging (AGENT-THREAD-MESSAGING.md §5).
//!
//! Complements `agent_messaging.rs` (identity, wrapper, settings, basic waits) with the cases
//! an attacker or a runaway agent would try: spoofed sender fields on every write path,
//! forged / revoked / superseded credentials, exact hop and rate boundaries, text and wait
//! clamps, and concurrent senders and waiters.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{ok, Fx};
use serde_json::{json, Value};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use tamma_core::ErrorCode;
use tamma_threads::{Governance, ProviderPort, Result, Threads, TurnRequest, TurnResult};

#[derive(Debug)]
struct Provider {
    started: mpsc::Sender<TurnRequest>,
    /// Per-thread release channels, so several parked turns never steal each other's signal.
    releases: Arc<Mutex<std::collections::HashMap<String, Vec<mpsc::Sender<()>>>>>,
}

impl ProviderPort for Provider {
    fn inventory(&self) -> Result<Vec<Value>> {
        Ok(vec![])
    }
    fn turn(&self, req: &TurnRequest) -> Result<TurnResult> {
        let (tx, rx) = mpsc::channel();
        self.releases
            .lock()
            .unwrap()
            .entry(req.route.clone())
            .or_default()
            .push(tx);
        self.started.send(req.clone()).unwrap();
        rx.recv_timeout(Duration::from_secs(60)).unwrap();
        Ok(TurnResult {
            status: "completed".into(),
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

/// One thread runtime whose provider turns park until the test releases them, exactly like
/// `agent_messaging.rs` but reusable across the security scenarios below.
struct Harness {
    fx: Fx,
    t: Arc<Threads>,
    started: mpsc::Receiver<TurnRequest>,
    releases: Arc<Mutex<std::collections::HashMap<String, Vec<mpsc::Sender<()>>>>>,
}

impl Harness {
    fn new() -> Self {
        let (tx, started) = mpsc::channel();
        let releases: Arc<Mutex<std::collections::HashMap<String, Vec<mpsc::Sender<()>>>>> =
            Arc::default();
        let fx = Fx::new();
        let mut cfg = fx.config();
        cfg.providers = Arc::new(Provider {
            started: tx,
            releases: releases.clone(),
        });
        cfg.governance = Arc::new(Policy("human"));
        let t = Arc::new(Threads::open(cfg, fx.sink()).unwrap());
        Self {
            fx,
            t,
            started,
            releases,
        }
    }

    fn root(&self, project: &str) -> String {
        ok(
            &self.t,
            "thread.create",
            json!({"title":"Thread","project_id":project,"repo_path":self.fx.repo_str()}),
        )["thread_id"]
            .as_str()
            .unwrap()
            .into()
    }

    /// Drives `id` on a background thread; returns the join handle and the parked request.
    fn start(&self, id: &str) -> (std::thread::JoinHandle<()>, TurnRequest) {
        let t = self.t.clone();
        let id = id.to_owned();
        let join = std::thread::spawn(move || t.drive(&id).unwrap());
        (
            join,
            self.started.recv_timeout(Duration::from_secs(10)).unwrap(),
        )
    }

    /// Unblocks the thread's currently parked provider turn (waiting for one to park).
    fn release(&self, id: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(tx) = self
                .releases
                .lock()
                .unwrap()
                .get_mut(id)
                .and_then(|v| v.pop())
            {
                let _ = tx.send(());
                return;
            }
            assert!(
                Instant::now() < deadline,
                "thread {id} has no parked provider turn to release"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn end(&self, id: &str, join: std::thread::JoinHandle<()>) {
        self.release(id);
        join.join().unwrap();
    }

    /// A thread with one running attempt; returns `(thread, token, join)`.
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

fn msg(target: &str, token: &str) -> Value {
    json!({"thread_id":target,"mode":"queue","text":"peer request","agent_token":token})
}

fn invalid_params(t: &Threads, method: &str, params: Value) {
    let err = t.call(method, "attacker", params).unwrap_err();
    assert_eq!(
        err.code,
        ErrorCode::InvalidParams,
        "{method} accepted a spoofed field: {}",
        err.message
    );
}

#[test]
fn client_supplied_identity_fields_are_rejected_on_every_write_path() {
    let h = Harness::new();
    let target = h.root("p");
    let (a, token, join) = h.agent();
    let other = h.root("p");

    // A caller cannot name its own sender — not on send, queue or steer, and not even when it
    // also holds a genuine token: the params are rejected before the token is ever resolved.
    for method in ["thread.send", "thread.queue", "thread.steer"] {
        for p in [
            json!({"thread_id":target,"text":"x","sender_kind":"agent"}),
            json!({"thread_id":target,"text":"x","sender_thread_id":a}),
            json!({"thread_id":target,"text":"x","sender_thread_id":other}),
            json!({"thread_id":target,"text":"x","sender_attempt_id":"att-spoof"}),
            json!({"thread_id":target,"text":"x","agent_token":token,"sender_thread_id":other}),
            json!({"thread_id":target,"text":"x","agent_token":token,"sender_kind":"user"}),
            json!({"thread_id":target,"text":"x","agent_token":token,"hop":0}),
        ] {
            invalid_params(&h.t, method, p);
        }
    }
    // `thread.interrupt` is not an agent path at all: no token, no sender fields.
    for p in [
        json!({"thread_id":target,"text":"x","agent_token":token}),
        json!({"thread_id":target,"text":"x","sender_thread_id":other}),
        json!({"thread_id":target,"text":"x","sender_kind":"agent"}),
    ] {
        invalid_params(&h.t, "thread.interrupt", p);
    }
    invalid_params(
        &h.t,
        "thread.wait",
        json!({"thread_id":target,"agent_token":token,"sender_thread_id":other}),
    );
    // Nothing was recorded as an agent send.
    let items = ok(&h.t, "thread.messages", json!({"thread_id":target}));
    assert_eq!(items["messages"].as_array().unwrap().len(), 0);
    h.end(&a, join);
    assert!(h.fx.rejected().is_empty());
}

#[test]
fn forged_revoked_and_superseded_tokens_fail_closed() {
    let h = Harness::new();
    let target = h.root("p");
    let (a, token, join) = h.agent();

    // Nobody minted these.
    let forged = format!("tamma_agent_{}", "0".repeat(64));
    for bad in [forged.as_str(), "tamma_agent_", "not-a-token", ""] {
        assert_eq!(
            common::err_code(&h.t, "thread.send", msg(&target, bad)),
            "AGENT_TOKEN_INVALID",
            "`{bad}` must never be treated as a valid sender"
        );
    }
    assert_eq!(
        common::err_code(
            &h.t,
            "thread.wait",
            json!({"thread_id":target,"agent_token":forged,"timeout_ms":1000})
        ),
        "AGENT_TOKEN_INVALID"
    );

    // A token from another thread's *finished* attempt is revoked at attempt end.
    let (other, other_token, other_join) = h.agent();
    h.end(&other, other_join);
    assert_eq!(
        common::err_code(&h.t, "thread.send", msg(&target, &other_token)),
        "AGENT_TOKEN_INVALID"
    );

    // Superseding the attempt with an interrupt revokes its token, and an agent cannot drive
    // the interrupt itself (that path takes no token).
    let out = ok(
        &h.t,
        "thread.interrupt",
        json!({"thread_id":a,"text":"restart it"}),
    );
    assert_eq!(out["superseded_attempts"], 1);
    assert_eq!(
        common::err_code(&h.t, "thread.send", msg(&target, &token)),
        "AGENT_TOKEN_INVALID",
        "a superseded attempt's token must be dead"
    );
    // The interrupted drive resumes on the revised instruction, so release both turns.
    h.release(&a);
    h.end(&a, join);

    let items = ok(&h.t, "thread.messages", json!({"thread_id":target}));
    assert_eq!(items["messages"].as_array().unwrap().len(), 0);
    assert!(h.fx.rejected().is_empty());
}

#[test]
fn hop_boundary_is_exact_and_resets_with_a_fresh_attempt() {
    let h = Harness::new();
    let a = h.root("p");
    let b = h.root("p");
    ok(&h.t, "thread.queue", json!({"thread_id":a,"text":"start"}));

    for depth in 1..=9 {
        let (source, target) = if depth % 2 == 1 { (&a, &b) } else { (&b, &a) };
        let (join, req) = h.start(source);
        let p = msg(target, req.agent_token.unwrap().expose());
        if depth <= 8 {
            ok(&h.t, "thread.send", p);
            let page = ok(&h.t, "thread.messages", json!({"thread_id":target}));
            assert_eq!(page["messages"][0]["hop"], depth, "hop {depth} must land");
        } else {
            assert_eq!(
                common::err_code(&h.t, "thread.send", p),
                "AGENT_HOP_LIMIT",
                "hop 9 must be refused"
            );
        }
        h.end(source, join);
    }

    // Hop is attempt-scoped: a new attempt that consumes only a user message starts at hop 0
    // and may send again even though this thread relayed hop-8 messages moments ago.
    ok(
        &h.t,
        "thread.queue",
        json!({"thread_id":a,"text":"fresh user work"}),
    );
    let (join, req) = h.start(&a);
    ok(
        &h.t,
        "thread.send",
        msg(&b, req.agent_token.unwrap().expose()),
    );
    let page = ok(&h.t, "thread.messages", json!({"thread_id":b}));
    assert_eq!(page["messages"][0]["body"], "peer request");
    assert_eq!(
        page["messages"][0]["hop"], 1,
        "depth restarts with the attempt"
    );
    h.end(&a, join);
    assert!(h.fx.rejected().is_empty());
}

#[test]
fn rate_limit_is_exact_per_sender_and_rolls_off() {
    let h = Harness::new();
    let target = h.root("p");
    let (a, token, join) = h.agent();

    // Exactly 30 sends land on the rolling window.
    for i in 1..=30 {
        ok(
            &h.t,
            "thread.send",
            json!({"thread_id":target,"mode":"queue","text":format!("note {i}"),"agent_token":token}),
        );
    }
    let page = ok(&h.t, "thread.messages", json!({"thread_id":target}));
    assert_eq!(page["messages"].as_array().unwrap().len(), 30);

    // The 31st is refused with a bounded retry hint.
    let err =
        h.t.call("thread.send", "attacker", msg(&target, &token))
            .unwrap_err();
    assert_eq!(err.stable_code(), Some("AGENT_RATE_LIMITED"));
    let retry = err.data.as_ref().unwrap()["retry_after_ms"]
        .as_i64()
        .unwrap();
    assert!(
        (1..=600_000).contains(&retry),
        "retry_after_ms {retry} must fit the 10-minute window"
    );

    // The budget is per sender thread: a second agent is unaffected.
    let (other, other_token, other_join) = h.agent();
    ok(&h.t, "thread.send", msg(&target, &other_token));

    // And the window really rolls: once the 30 sends age past 10 minutes they stop counting.
    let db = rusqlite::Connection::open(h.fx.home.join("threads/threads.sqlite")).unwrap();
    db.execute(
        "UPDATE thread_messages SET created_at = datetime('now', '-11 minutes')
         WHERE sender_thread_id = ?1",
        [&a],
    )
    .unwrap();
    drop(db);
    ok(&h.t, "thread.send", msg(&target, &token));

    h.end(&other, other_join);
    h.end(&a, join);
    let page = ok(&h.t, "thread.messages", json!({"thread_id":target}));
    assert_eq!(page["messages"].as_array().unwrap().len(), 32);
    assert!(h.fx.rejected().is_empty());
}

#[test]
fn text_and_restart_boundaries_hold_on_agent_paths() {
    let h = Harness::new();
    let target = h.root("p");
    let (sender, token, join) = h.agent();

    // Exactly 32 KiB passes through and is stored verbatim.
    let exact = "x".repeat(32 * 1024);
    let out = ok(
        &h.t,
        "thread.send",
        json!({"thread_id":target,"mode":"queue","text":exact,"agent_token":token}),
    );
    let page = ok(&h.t, "thread.messages", json!({"thread_id":target}));
    let m = &page["messages"][0];
    assert_eq!(m["message_id"], out["message_id"]);
    assert_eq!(m["body"].as_str().unwrap().len(), 32 * 1024);

    // One byte over, or nothing but whitespace, is refused.
    let over = json!({"thread_id":target,"text":"x".repeat(32 * 1024 + 1),"agent_token":token});
    invalid_params(&h.t, "thread.send", over);
    invalid_params(
        &h.t,
        "thread.send",
        json!({"thread_id":target,"text":"   ","agent_token":token}),
    );

    // `restart` is never offered to an agent, on any of the three write paths.
    for method in ["thread.send", "thread.queue", "thread.steer"] {
        let err =
            h.t.call(
                method,
                "attacker",
                json!({"thread_id":target,"text":"again","mode":"restart","agent_token":token}),
            )
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidParams, "{method}");
        assert!(
            err.message.contains("agents cannot restart"),
            "{method}: {}",
            err.message
        );
    }
    // Without a token the same call is a legitimate user restart.
    ok(
        &h.t,
        "thread.send",
        json!({"thread_id":target,"text":"again","mode":"restart"}),
    );
    h.end(&sender, join);
    assert!(h.fx.rejected().is_empty());
}

#[test]
fn wait_timeout_clamps_at_both_ends() {
    let h = Harness::new();
    let idle = h.root("p");

    for bad in [0u64, 999, 600_001, u64::MAX] {
        invalid_params(
            &h.t,
            "thread.wait",
            json!({"thread_id":idle,"timeout_ms":bad}),
        );
    }
    // Both exact bounds are accepted. The maximum returns at once on a drained thread, so the
    // test never blocks for ten minutes.
    let max = ok(
        &h.t,
        "thread.wait",
        json!({"thread_id":idle,"timeout_ms":600_000}),
    );
    assert_eq!(max["timed_out"], false);

    // The minimum is honoured on a busy thread.
    let busy = h.root("p");
    ok(
        &h.t,
        "thread.queue",
        json!({"thread_id":busy,"text":"work"}),
    );
    let (join, _) = h.start(&busy);
    let started = Instant::now();
    let out = ok(
        &h.t,
        "thread.wait",
        json!({"thread_id":busy,"timeout_ms":1000}),
    );
    assert_eq!(out["timed_out"], true);
    assert_eq!(out["work_state"], "working");
    assert!(
        started.elapsed() >= Duration::from_secs(1) && started.elapsed() < Duration::from_secs(3),
        "waited {:?} for a 1s timeout",
        started.elapsed()
    );
    h.end(&busy, join);
    assert!(h.fx.rejected().is_empty());
}

#[test]
fn many_agents_can_send_to_one_target_concurrently() {
    let h = Harness::new();
    let target = h.root("p");

    const AGENTS: usize = 8;
    let mut live = Vec::new();
    for _ in 0..AGENTS {
        let (id, token, join) = h.agent();
        live.push((id, token, join));
    }

    let t = h.t.clone();
    let senders: Vec<_> = live
        .iter()
        .map(|(id, token, _)| {
            let t = t.clone();
            let target = target.clone();
            let id = id.clone();
            let token = token.clone();
            std::thread::spawn(move || {
                ok(&t, "thread.send", msg(&target, &token));
                id
            })
        })
        .collect();
    let delivered: std::collections::BTreeSet<String> =
        senders.into_iter().map(|s| s.join().unwrap()).collect();
    assert_eq!(delivered.len(), AGENTS);
    for (id, _, join) in live {
        assert!(delivered.contains(&id), "{id}'s send did not land");
        h.end(&id, join);
    }

    let page = ok(&h.t, "thread.messages", json!({"thread_id":target}));
    let rows = page["messages"].as_array().unwrap();
    assert_eq!(rows.len(), AGENTS, "every concurrent send landed");
    let mut ordinals: Vec<i64> = rows
        .iter()
        .map(|m| m["ordinal"].as_i64().unwrap())
        .collect();
    ordinals.sort_unstable();
    ordinals.dedup();
    assert_eq!(ordinals.len(), AGENTS, "ordinals are unique");
    let senders: std::collections::BTreeSet<String> = rows
        .iter()
        .map(|m| m["sender_thread_id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(senders.len(), AGENTS);
    assert!(rows.iter().all(|m| m["sender_kind"] == "agent"));
    assert!(rows.iter().all(|m| m["hop"] == 1));
    assert_eq!(h.fx.count("THREAD.AGENT_MESSAGE.SENT"), AGENTS);
    assert!(h.fx.rejected().is_empty());
}

#[test]
fn two_waiters_on_one_thread_both_wake() {
    let h = Harness::new();
    let target = h.root("p");
    ok(
        &h.t,
        "thread.queue",
        json!({"thread_id":target,"text":"work"}),
    );
    let (join, _) = h.start(&target);

    let mut waiters = Vec::new();
    for _ in 0..2 {
        let t = h.t.clone();
        let target = target.clone();
        waiters.push(std::thread::spawn(move || {
            ok(
                &t,
                "thread.wait",
                json!({"thread_id":target,"timeout_ms":20_000}),
            )
        }));
    }
    std::thread::sleep(Duration::from_millis(150));
    h.end(&target, join);
    for waiter in waiters {
        let out = waiter.join().unwrap();
        assert_eq!(out["timed_out"], false);
        assert_eq!(out["last_attempt"]["output"], "turn output");
    }
    assert!(h.fx.rejected().is_empty());
}

#[test]
fn the_credential_never_appears_in_events_transcripts_or_details() {
    let h = Harness::new();
    let target = h.root("p");
    let (a, token, join) = h.agent();

    // Drive the whole messaging surface: a send, a wait, a transcript read and thread details.
    ok(&h.t, "thread.send", msg(&target, &token));
    let wait = ok(
        &h.t,
        "thread.wait",
        json!({"thread_id":target,"timeout_ms":1000}),
    );
    assert_eq!(wait["timed_out"], true);
    let transcript = ok(&h.t, "thread.messages", json!({"thread_id":target}));
    assert_eq!(transcript["messages"][0]["sender_kind"], "agent");
    let sender_detail = ok(&h.t, "thread.get", json!({"thread_id":a}));
    let target_detail = ok(&h.t, "thread.get", json!({"thread_id":target}));

    // While the attempt is still live the daemon persists only the digest, never the
    // credential itself.
    let db = rusqlite::Connection::open(h.fx.home.join("threads/threads.sqlite")).unwrap();
    let mut stmt = db.prepare("SELECT token_hash FROM agent_tokens").unwrap();
    let digests: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<std::result::Result<_, _>>()
        .unwrap();
    drop(stmt);
    drop(db);
    assert!(!digests.is_empty(), "the token was minted");
    for digest in digests {
        assert!(!digest.is_empty());
        assert!(!token.contains(&digest));
    }
    let db_bytes = std::fs::read(h.fx.home.join("threads/threads.sqlite")).unwrap();
    let wal = h.fx.home.join("threads/threads.sqlite-wal");
    let mut on_disk = String::from_utf8_lossy(&db_bytes).into_owned();
    if let Ok(extra) = std::fs::read(&wal) {
        on_disk.push_str(&String::from_utf8_lossy(&extra));
    }
    assert!(!on_disk.contains(&token), "the raw token is on disk");
    h.end(&a, join);

    for (surface, v) in [
        ("thread.wait", &wait),
        ("thread.messages", &transcript),
        ("thread.get (sender)", &sender_detail),
        ("thread.get (target)", &target_detail),
    ] {
        let text = v.to_string();
        assert!(
            !text.contains(&token),
            "{surface} leaked the agent token: {text}"
        );
    }
    for e in h.fx.seen.lock().unwrap().events.clone() {
        let text = format!("{} {} {:?}", e.event_type, e.payload, e.tags);
        assert!(
            !text.contains(&token),
            "{} leaked the agent token: {text}",
            e.event_type
        );
    }
    assert!(h.fx.rejected().is_empty());
}

#[test]
fn a_waiter_wakes_when_the_thread_is_cancelled() {
    let h = Harness::new();
    let target = h.root("p");
    ok(
        &h.t,
        "thread.queue",
        json!({"thread_id":target,"text":"work"}),
    );
    let (join, _) = h.start(&target);

    let t = h.t.clone();
    let target_clone = target.clone();
    let waiter = std::thread::spawn(move || {
        ok(
            &t,
            "thread.wait",
            json!({"thread_id":target_clone,"timeout_ms":30_000}),
        )
    });
    std::thread::sleep(Duration::from_millis(150));
    ok(
        &h.t,
        "thread.cancel",
        json!({"thread_id":target,"reason":"no longer needed"}),
    );
    let out = waiter.join().unwrap();
    assert_eq!(out["timed_out"], false, "the wait ended, not the timeout");
    assert_eq!(out["work_state"], "cancelled");
    h.end(&target, join);
    assert!(h.fx.rejected().is_empty());
}

#[test]
fn agent_history_reads_enforce_strict_project_scoping_and_scrub_secrets() {
    let h = Harness::new();
    let secret = ["gh", "p_", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6"].concat();
    let fake_home = format!("/{}/alice", "Users");
    let same_target = h.root("p");
    ok(
        &h.t,
        "thread.queue",
        json!({
            "thread_id": same_target,
            "text": format!(
                "Same project note with leaked {secret} token at {fake_home}/private/repo and /etc/secret.conf in src/lib.rs \u{202E}\x07ok"
            ),
        }),
    );
    let other_target = h.root("other-project");
    ok(
        &h.t,
        "thread.queue",
        json!({
            "thread_id": other_target,
            "text": "TOP_SECRET_OTHER_PROJECT_MESSAGE",
        }),
    );
    let (agent_a, token, join) = h.agent();

    // Cross-project thread.messages, thread.get, and thread.tree are rejected with SCOPE_MISMATCH
    // and never leak cross-project content.
    for method in ["thread.messages", "thread.get", "thread.tree"] {
        let e =
            h.t.call(
                method,
                "local:test",
                json!({"thread_id": other_target, "agent_token": token}),
            )
            .unwrap_err();
        assert_eq!(
            e.code,
            tamma_core::ErrorCode::InvalidRequest,
            "{method}: expected InvalidRequest"
        );
        assert_eq!(
            e.stable_code(),
            Some(tamma_threads::error::codes::SCOPE),
            "{method}: expected SCOPE_MISMATCH"
        );
        assert!(!e.message.contains("TOP_SECRET_OTHER_PROJECT_MESSAGE"));
    }

    // Cross-project thread.list is rejected when another project_id is requested, and forced to
    // the caller's project when project_id is omitted.
    let list_cross =
        h.t.call(
            "thread.list",
            "local:test",
            json!({"project_id": "other-project", "agent_token": token}),
        )
        .unwrap_err();
    assert_eq!(list_cross.code, tamma_core::ErrorCode::InvalidRequest);
    assert_eq!(
        list_cross.stable_code(),
        Some(tamma_threads::error::codes::SCOPE)
    );
    let list_scoped = ok(&h.t, "thread.list", json!({"agent_token": token}));
    let threads = list_scoped["threads"].as_array().unwrap();
    assert!(!threads.is_empty());
    assert!(
        threads.iter().all(|t| t["project_id"] == "p"),
        "agent list must only return own project threads: {list_scoped}"
    );
    assert!(
        !list_scoped.to_string().contains(&other_target),
        "other project thread leaked: {list_scoped}"
    );

    // Same-project reads succeed and scrub secrets, home paths, and BiDi/control characters.
    let same_msgs = ok(
        &h.t,
        "thread.messages",
        json!({"thread_id": same_target, "agent_token": token}),
    );
    let body = same_msgs["messages"][0]["body"].as_str().unwrap();
    assert!(!body.contains(&secret), "secret was not scrubbed");
    assert!(body.contains("[REDACTED]"), "redaction marker missing");
    assert!(!body.contains(&fake_home), "home path was not scrubbed");
    assert!(
        !body.contains("/etc/secret.conf"),
        "local absolute path was not scrubbed"
    );
    assert!(
        body.contains("src/lib.rs"),
        "relative repo path must remain intact"
    );
    assert!(
        !body.contains('\u{202E}'),
        "BiDi override char was not stripped"
    );
    assert!(!body.contains('\x07'), "control char was not stripped");
    let same_get = ok(
        &h.t,
        "thread.get",
        json!({"thread_id": same_target, "agent_token": token}),
    );
    assert_eq!(same_get["thread"]["project_id"], "p");
    let same_tree = ok(
        &h.t,
        "thread.tree",
        json!({"thread_id": same_target, "agent_token": token}),
    );
    assert_eq!(same_tree["root"]["thread_id"], same_target);

    // Non-agent (user/daemon) reads without agent_token still work across projects.
    let user_other = ok(&h.t, "thread.messages", json!({"thread_id": other_target}));
    assert!(user_other["messages"][0]["body"]
        .as_str()
        .unwrap()
        .contains("TOP_SECRET_OTHER_PROJECT_MESSAGE"));

    // Direct thread_history port: same project works, cross-project rejected, secret/path/BiDi scrubbed.
    let hist =
        h.t.thread_history("p", None, Some(&same_target), false, None, 50)
            .unwrap();
    assert_eq!(hist["found"], true);
    assert_eq!(hist["thread"]["thread_id"], same_target);
    let hist_str = hist.to_string();
    assert!(
        !hist_str.contains(&secret),
        "secret leaked in thread_history"
    );
    assert!(
        !hist_str.contains(&fake_home),
        "home path leaked in thread_history"
    );
    assert!(
        !hist_str.contains("/etc/secret.conf"),
        "local absolute path leaked in thread_history"
    );
    assert!(
        hist_str.contains("src/lib.rs"),
        "relative repo path missing in thread_history"
    );
    assert!(
        !hist_str.contains('\u{202E}'),
        "BiDi char leaked in thread_history"
    );
    let hist_cross =
        h.t.thread_history("p", None, Some(&other_target), false, None, 50)
            .unwrap_err();
    assert_eq!(
        hist_cross.stable_code(),
        Some(tamma_threads::error::codes::SCOPE)
    );

    // Root thread with no predecessor returns found: false cleanly.
    let no_pred =
        h.t.thread_history("p", Some(&agent_a), None, true, None, 50)
            .unwrap();
    assert_eq!(no_pred["found"], false);
    assert_eq!(no_pred["messages"], json!([]));

    // Workflow-scoped Orchestrator lookup without thread_id succeeds cleanly instead of failing
    // with "thread_id is required when not calling from an agent thread", while keeping strict
    // project isolation and still rejecting calls that pass neither thread_id nor workflow_id.
    let wf_none = h
        .t
        .thread_history_for_workflow("p", None, None, Some("wf-no-threads-yet"), false, None, 50)
        .unwrap();
    assert_eq!(wf_none["found"], false);
    assert_eq!(wf_none["messages"], json!([]));

    let linked = h.root("p");
    let db = rusqlite::Connection::open(h.fx.home.join("threads/threads.sqlite")).unwrap();
    db.execute(
        "UPDATE threads SET root_workflow_id=?1 WHERE thread_id=?2",
        ["wf-linked-1", &linked],
    )
    .unwrap();
    let wf_found =
        h.t.thread_history_for_workflow("p", None, None, Some("wf-linked-1"), false, None, 50)
            .unwrap();
    assert_eq!(wf_found["found"], true, "{wf_found}");
    assert_eq!(wf_found["thread"]["thread_id"], linked);

    // Cross-project workflow lookup sees nothing from project "p".
    let wf_other_project = h
        .t
        .thread_history_for_workflow("other-p", None, None, Some("wf-linked-1"), false, None, 50)
        .unwrap();
    assert_eq!(wf_other_project["found"], false, "{wf_other_project}");

    // Without thread_id or workflow_id outside an agent thread, the error still triggers.
    let missing_ids =
        h.t.thread_history_for_workflow("p", None, None, None, false, None, 50)
            .unwrap_err();
    assert!(
        missing_ids
            .message
            .contains("thread_id is required when not calling from an agent thread"),
        "{missing_ids:?}"
    );

    // An agent calling thread.history with workflow_id but without thread_id still resolves its
    // own predecessor/parent thread, not an unrelated workflow-linked thread.
    let parent_thread = h.root("p");
    let child_thread = h.root("p");
    db.execute(
        "UPDATE threads SET parent_thread_id=?1 WHERE thread_id=?2",
        [&parent_thread, &child_thread],
    )
    .unwrap();
    let agent_pred =
        h.t.thread_history_for_workflow(
            "p",
            Some(&child_thread),
            None,
            Some("wf-linked-1"),
            false,
            None,
            50,
        )
        .unwrap();
    assert_eq!(agent_pred["found"], true, "{agent_pred}");
    assert_eq!(
        agent_pred["thread"]["thread_id"], parent_thread,
        "agent with caller_thread_id must still resolve its predecessor thread"
    );

    // Invalid token is rejected on history reads.
    let bad =
        h.t.call(
            "thread.messages",
            "local:test",
            json!({"thread_id": same_target, "agent_token": "tamma_agent_bad"}),
        )
        .unwrap_err();
    assert_eq!(
        bad.stable_code(),
        Some(tamma_threads::error::codes::AGENT_TOKEN_INVALID)
    );

    h.end(&agent_a, join);
    assert!(h.fx.rejected().is_empty());
}
