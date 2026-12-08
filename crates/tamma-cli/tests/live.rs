//! Live round-trips against a real `tammad` (in-process or spawned by the CLI itself).
#![allow(clippy::disallowed_types)]
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::io::{BufRead, BufReader};
use std::process::Stdio;
use std::time::Duration;

use common::*;
use serde_json::{json, Value};
use tamma_cli::session;
use tamma_cli::tui::net::{self, NetCommand, NetConfig, NetEvent};
use tamma_store::SyncResponse;
use tokio::sync::mpsc;

const WAIT: Duration = Duration::from_secs(10);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn status_ping_and_daemon_status() {
    let home = Home::new();
    let daemon = home.start().await;
    seed(&mut client(&daemon).await).await;

    let out = tamma_async(home.path(), &["status", "--json"]).await;
    assert_eq!(code(&out), 0, "{}", String::from_utf8_lossy(&out.stderr));
    let v = stdout_json(&out);
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["ok"], true);
    assert_eq!(v["command"], "status");
    assert_eq!(v["daemon"]["running"], true);
    assert_eq!(v["daemon"]["bootstrapped"], false);
    assert_eq!(v["daemon"]["pid"], std::process::id());
    assert_eq!(v["daemon"]["store_id"], daemon.info.store_id.as_str());
    assert_eq!(v["daemon"]["protocol"], json!({"major": 1, "minor": 0}));
    assert_eq!(v["inbox"]["pending"], 1);
    assert_eq!(v["workflows"]["total"], 2);
    assert_eq!(v["providers"]["total"], 1);
    assert_eq!(v["autonomy"]["value"], 75);
    assert_eq!(v["autonomy"]["source"], "default");

    let out = tamma_async(home.path(), &["status"]).await;
    let human = String::from_utf8_lossy(&out.stdout);
    assert!(human.contains("● running"), "{human}");
    assert!(human.contains("1 pending decision(s)"));

    let out = tamma_async(home.path(), &["status", "--workflow", "wf-1", "--json"]).await;
    let v = stdout_json(&out);
    assert_eq!(v["workflow"]["status"], "running");
    assert_eq!(v["workflow"]["pending_decisions"][0]["id"], "ap-1");
    let out = tamma_async(home.path(), &["status", "--workflow", "nope", "--json"]).await;
    assert_eq!(code(&out), 6);
    assert_eq!(stdout_json(&out)["error"]["workflowId"], "nope");

    let out = tamma_async(home.path(), &["daemon", "ping", "--json"]).await;
    assert_eq!(code(&out), 0);
    let v = stdout_json(&out);
    assert_eq!(v["pong"], true);
    assert!(v["rtt_us"].as_u64().is_some());

    let out = tamma_async(home.path(), &["daemon", "status", "--json"]).await;
    assert_eq!(code(&out), 0);
    assert_eq!(stdout_json(&out)["daemon"]["running"], true);

    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inbox_decisions_and_conflicts() {
    let home = Home::new();
    let daemon = home.start().await;
    seed(&mut client(&daemon).await).await;

    let out = tamma_async(home.path(), &["inbox", "--json"]).await;
    assert_eq!(code(&out), 0);
    let v = stdout_json(&out);
    assert_eq!(v["count"], 1);
    assert_eq!(v["items"][0]["id"], "ap-1");
    assert_eq!(v["items"][0]["kind"], "approval");
    assert_eq!(v["items"][0]["state"], "request_pending");
    assert_eq!(v["items"][0]["workflowId"], "wf-1");
    assert_eq!(v["items"][0]["title"], "Merge PR #12");

    let out = tamma_async(home.path(), &["inbox", "--state", "all", "--json"]).await;
    assert_eq!(stdout_json(&out)["count"], 2);
    let out = tamma_async(home.path(), &["inbox", "--state", "approved", "--json"]).await;
    assert_eq!(stdout_json(&out)["items"][0]["id"], "ap-0");

    let out = tamma_async(home.path(), &["inbox"]).await;
    let table = String::from_utf8_lossy(&out.stdout);
    assert!(table.starts_with("ID"), "{table}");
    assert!(table.contains("Merge PR #12"));

    // CLI cannot directly approve/reject inbox items (only Tamma Desktop holds authority).
    let out = tamma_async(home.path(), &["inbox", "approve", "ap-1", "--json"]).await;
    assert_eq!(code(&out), 9);
    assert_eq!(
        stdout_json(&out)["error"]["daemonCode"],
        "GOVERNANCE.USER_SESSION_REQUIRED"
    );

    let reject = tamma_async(
        home.path(),
        &[
            "inbox",
            "reject",
            "ap-1",
            "--feedback",
            "fixture feedback",
            "--json",
        ],
    )
    .await;
    assert_eq!(code(&reject), 9);
    assert_eq!(
        stdout_json(&reject)["error"]["daemonCode"],
        "GOVERNANCE.USER_SESSION_REQUIRED"
    );

    // Desktop capability session approves `ap-1`, and the CLI inbox/replay reflect it.
    let mut desktop = client(&daemon).await;
    let m = tamma_cli::model::load(&mut desktop).await.unwrap();
    let item = m
        .inbox(&tamma_cli::model::StateFilter::All)
        .into_iter()
        .find(|i| i.id == "ap-1")
        .unwrap();
    tamma_cli::model::decide(
        &mut desktop,
        &item,
        tamma_cli::model::Decision::Approve,
        None,
    )
    .await
    .unwrap();

    let out = tamma_async(home.path(), &["inbox", "--json"]).await;
    assert_eq!(stdout_json(&out)["count"], 0);

    // Second decision on a resolved item via Desktop conflicts instead of faking success.
    let err = tamma_cli::model::decide(
        &mut desktop,
        &item,
        tamma_cli::model::Decision::Reject,
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(err.exit, tamma_cli::exit::Exit::Conflict);

    // The decision is in the event trail with its tags.
    let out = tamma_async(home.path(), &["replay", "wf-1", "--json"]).await;
    let v = stdout_json(&out);
    let last = v["events"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["type"], "APPROVAL.RESPOND.COMPLETED");

    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_decision_loses_on_the_dcb_boundary() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    seed(&mut c).await;
    let mut m = tamma_cli::model::load(&mut c).await.unwrap();
    let item = m.pending_decisions().remove(0);
    // Desktop answers first…
    submit(
        &mut c,
        "APPROVAL.RESPOND.COMPLETED",
        json!({"approval_id": "ap-1", "status": "rejected"}),
        json!([{"key": "approvalId", "value": "ap-1"}]),
    )
    .await;
    // …so the CLI's stale view of the item conflicts instead of overwriting it.
    let err = tamma_cli::model::decide(&mut c, &item, tamma_cli::model::Decision::Approve, None)
        .await
        .unwrap_err();
    assert_eq!(err.exit, tamma_cli::exit::Exit::Conflict);
    m = tamma_cli::model::load(&mut c).await.unwrap();
    assert_eq!(m.row("approvals", "ap-1").unwrap().status, "rejected");
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dial_accounts_and_threads() {
    let home = Home::new();
    let daemon = home.start().await;
    seed(&mut client(&daemon).await).await;

    let out = tamma_async(home.path(), &["dial", "--json"]).await;
    assert_eq!(stdout_json(&out)["autonomy"]["value"], 75);
    assert_eq!(stdout_json(&out)["autonomy"]["source"], "default");
    let st = tamma_async(home.path(), &["status", "--json"]).await;
    assert_eq!(stdout_json(&st)["autonomy"]["value"], 75);
    // Keep a Desktop capability session connected so `tamma dial 92` creates a pending approval
    // card that Desktop approves via `task.respond`.
    let mut g = client(&daemon).await;
    let (st, raw) = tamma_pty_async(home.path(), &["dial", "92", "--json"], &[], "", "").await;
    assert_eq!(st, 0, "{raw}");
    let v = pty_json(&raw);
    assert_eq!(v["pending"], true);
    assert_eq!(v["updated"], false);
    assert_eq!(v["desktopConnected"], true);
    assert_eq!(v["autonomy"]["value"], 75);
    let task_id = v["taskId"].as_str().unwrap().to_owned();
    let rev = v["revision"].as_i64().unwrap();
    // Dial is still 75 until Desktop allows the card.
    assert_eq!(
        g.call("governance.dial.get", json!({})).await.unwrap()["value"],
        75
    );
    g.call(
        "task.respond",
        json!({
            "task_id": task_id,
            "expected_revision": rev,
            "command_id": tamma_core::CommandId::generate().to_string(),
            "response": "accept",
        }),
    )
    .await
    .unwrap();
    // governance.dial.get agrees with CLI dial and status after Desktop approval.
    let gov = g.call("governance.dial.get", json!({})).await.unwrap();
    assert_eq!(gov["value"], 92);
    let st2 = tamma_async(home.path(), &["status", "--json"]).await;
    assert_eq!(stdout_json(&st2)["autonomy"]["value"], 92);
    let (st, raw) = tamma_pty_async(
        home.path(),
        &["dial", "75", "--document-type", "plan", "--json"],
        &[],
        "",
        "",
    )
    .await;
    assert_eq!(st, 0, "{raw}");
    let v = pty_json(&raw);
    assert_eq!(v["pending"], true);
    g.call(
        "task.respond",
        json!({
            "task_id": v["taskId"].as_str().unwrap(),
            "expected_revision": v["revision"].as_i64().unwrap(),
            "command_id": tamma_core::CommandId::generate().to_string(),
            "response": "accept",
        }),
    )
    .await
    .unwrap();
    let plan = tamma_async(home.path(), &["dial", "--document-type", "plan", "--json"]).await;
    assert_eq!(stdout_json(&plan)["autonomy"]["value"], 75);
    assert_eq!(stdout_json(&plan)["autonomy"]["documentType"], "plan");
    // Per-document override does not change the global value…
    let out = tamma_async(home.path(), &["dial"]).await;
    let human = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        human.lines().next().unwrap_or_default(),
        "dial 92 (global, source: daemon)"
    );
    // The always-escalate floor is displayed and never lowered by the dial.
    assert!(human.contains("always-escalate floors"), "{human}");
    // …and other document types fall back to it.
    let out = tamma_async(home.path(), &["dial", "--document-type", "adr", "--json"]).await;
    assert_eq!(stdout_json(&out)["autonomy"]["value"], 92);

    let out = tamma_async(home.path(), &["accounts", "--usage", "--json"]).await;
    let v = stdout_json(&out);
    assert_eq!(v["count"], 1);
    assert_eq!(v["accounts"][0]["id"], "claude_work");
    assert_eq!(v["accounts"][0]["usage"][0]["state"]["used_pct"], 42);
    let raw = String::from_utf8_lossy(&out.stdout);
    assert!(
        !raw.contains("super-secret-value-123"),
        "secret leaked: {raw}"
    );
    let out = tamma_async(home.path(), &["accounts", "--usage"]).await;
    let table = String::from_utf8_lossy(&out.stdout);
    assert!(table.contains("weekly 42%"), "{table}");
    assert!(!table.contains("super-secret"));

    let out = tamma_async(home.path(), &["threads", "--json"]).await;
    let v = stdout_json(&out);
    assert_eq!(v["count"], 2);
    assert_eq!(v["threads"][0]["id"], "wf-1", "most recently active first");

    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replay_reads_existing_history() {
    let home = Home::new();
    let daemon = home.start().await;
    seed(&mut client(&daemon).await).await;

    let out = tamma_async(home.path(), &["replay", "wf-1", "--json"]).await;
    assert_eq!(code(&out), 0);
    let v = stdout_json(&out);
    assert_eq!(v["replay"], true);
    assert_eq!(v["workflowId"], "wf-1");
    let events = v["events"].as_array().unwrap();
    assert_eq!(events.len(), 5); // start, approval request, three steps
    assert!(events.iter().all(|e| e["tags"]
        .as_array()
        .unwrap()
        .contains(&json!({"key": "workflowId", "value": "wf-1"}))));
    let seqs: Vec<u64> = events
        .iter()
        .map(|e| e["seq"].as_str().unwrap().parse().unwrap())
        .collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "ordered by seq");

    let after = seqs[2].to_string();
    let out = tamma_async(
        home.path(),
        &["replay", "wf-1", "--after-seq", &after, "--json"],
    )
    .await;
    let v = stdout_json(&out);
    assert_eq!(v["count"], 2);
    let out = tamma_async(home.path(), &["replay", "wf-1", "--limit", "1", "--json"]).await;
    assert_eq!(stdout_json(&out)["count"], 1);
    let through = seqs[1].to_string();
    let out = tamma_async(
        home.path(),
        &["replay", "wf-1", "--through-seq", &through, "--json"],
    )
    .await;
    assert_eq!(stdout_json(&out)["count"], 2);

    let out = tamma_async(home.path(), &["replay", "wf-1"]).await;
    let human = String::from_utf8_lossy(&out.stdout);
    assert!(human.contains("read-only"));
    assert!(
        human
            .lines()
            .any(|l| l.contains("WORKFLOW.STEP.COMPLETED") && l.contains("message=step 2")),
        "{human}"
    );

    let out = tamma_async(home.path(), &["replay", "wf-404", "--json"]).await;
    assert_eq!(code(&out), 6);
    let out = tamma_async(
        home.path(),
        &["replay", "wf-1", "--after-seq", "5", "--through-seq", "5"],
    )
    .await;
    assert_eq!(code(&out), 2);

    daemon.shutdown().await;
}

/// More history than the 128-event replay window: hydration goes through the snapshot path
/// and must produce the same inbox as the delta path.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn snapshot_hydration_matches_delta() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    seed(&mut c).await;
    let delta_model = tamma_cli::model::load(&mut c).await.unwrap();
    for i in 0..140 {
        submit(
            &mut c,
            "LOG.WRITE.COMPLETED",
            json!({"line": format!("noise {i}")}),
            json!([]),
        )
        .await;
    }
    let snap_model = tamma_cli::model::load(&mut c).await.unwrap();
    assert!(snap_model.head > delta_model.head);
    assert_eq!(snap_model.tables, delta_model.tables);

    let out = tamma_async(home.path(), &["inbox", "--json"]).await;
    assert_eq!(stdout_json(&out)["items"][0]["id"], "ap-1");
    daemon.shutdown().await;
}

async fn next_event(
    rx: &mut mpsc::Receiver<NetEvent>,
    pred: impl Fn(&NetEvent) -> bool,
) -> NetEvent {
    tokio::time::timeout(WAIT, async {
        loop {
            let ev = rx.recv().await.expect("worker stopped");
            if pred(&ev) {
                return ev;
            }
        }
    })
    .await
    .expect("timed out waiting for a network event")
}

/// The TUI's network worker: hydrate, stream live `events.subscribe` deltas, run commands,
/// and recover the subscription across a daemon restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subscription_streams_and_recovers() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    seed(&mut c).await;

    let s = session::try_attach_with_auth(
        &home.root,
        Some(tamma_core::UserSessionAuth::Capability {
            secret: daemon.user_session_secret().to_owned(),
        }),
    )
    .await
    .unwrap();
    let (cmd_tx, cmd_rx) = mpsc::channel(8);
    let (ev_tx, mut ev_rx) = mpsc::channel(256);
    let worker = tokio::spawn(net::run(
        home.root.clone(),
        Some(s),
        NetConfig::default(),
        cmd_rx,
        ev_tx,
    ));

    next_event(&mut ev_rx, |e| matches!(e, NetEvent::Connected { .. })).await;
    match next_event(&mut ev_rx, |e| matches!(e, NetEvent::Sync(_))).await {
        NetEvent::Sync(SyncResponse::Delta { events, .. }) => assert_eq!(events.len(), 11),
        other => panic!("{other:?}"),
    }
    next_event(&mut ev_rx, |e| matches!(e, NetEvent::Dial(_))).await;

    // Live delta from another client.
    submit(
        &mut c,
        "WORKFLOW.STEP.COMPLETED",
        json!({"workflow_id": "wf-1", "status": "running", "message": "live"}),
        json!([{"key": "workflowId", "value": "wf-1"}]),
    )
    .await;
    match next_event(&mut ev_rx, |e| matches!(e, NetEvent::Events { .. })).await {
        NetEvent::Events { events, .. } => assert_eq!(events[0].payload["message"], "live"),
        other => panic!("{other:?}"),
    }

    // Commands run on the worker without blocking the caller: `/dial 77` creates a pending
    // governance change request that Desktop (`c`) approves via `task.respond`.
    cmd_tx.send(NetCommand::SetDial(77)).await.unwrap();
    match next_event(&mut ev_rx, |e| matches!(e, NetEvent::Notice { .. })).await {
        NetEvent::Notice { ok, text } => {
            assert!(ok, "{text}");
            assert!(text.contains("requested dial 77"), "{text}");
        }
        other => panic!("{other:?}"),
    }
    let inbox = c
        .call("task.inbox", json!({"state": "pending"}))
        .await
        .unwrap();
    let card = inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["kind"] == "governance_change")
        .expect("pending governance_change card must exist");
    c.call(
        "task.respond",
        json!({
            "task_id": card["task_id"].as_str().unwrap(),
            "expected_revision": card["revision"].as_i64().unwrap(),
            "command_id": tamma_core::CommandId::generate().to_string(),
            "response": "accept",
        }),
    )
    .await
    .unwrap();
    // The worker's cursor is the high water of the last batch it delivered; track it, so the
    // resumed sync can be checked against what was really seen.
    let delivered = std::cell::Cell::new(tamma_core::Seq::default());
    let track = |e: &NetEvent| {
        if let NetEvent::Events { high_water, .. }
        | NetEvent::Sync(SyncResponse::Delta { high_water, .. }) = e
        {
            delivered.set(delivered.get().max(*high_water));
        }
    };
    let mut delta_seen = false;
    while !delta_seen {
        let ev = next_event(&mut ev_rx, |e| {
            track(e);
            matches!(e, NetEvent::Events { .. })
        })
        .await;
        match ev {
            NetEvent::Events { events, .. } => {
                delta_seen |= events
                    .iter()
                    .any(|e| e.event_type.as_str() == "POLICY.AUTONOMY.CHANGED");
            }
            _ => unreachable!(),
        }
    }

    // Daemon goes away → Reconnecting; a new daemon on the same root → resubscribed. Batches
    // still queued before the drop are delivered first, so they count as seen.
    drop(c);
    daemon.shutdown().await;
    next_event(&mut ev_rx, |e| {
        track(e);
        matches!(e, NetEvent::Reconnecting { .. })
    })
    .await;
    let seen = delivered.get();
    let daemon = home.start().await;
    next_event(&mut ev_rx, |e| matches!(e, NetEvent::Connected { .. })).await;
    match next_event(&mut ev_rx, |e| matches!(e, NetEvent::Sync(_))).await {
        // Resumed from the cursor, not from scratch: nothing already delivered is replayed.
        // Events the daemon itself recorded after the last delivered batch (while it shut down
        // or started again) were missed while disconnected, so they are in the delta, in order.
        NetEvent::Sync(SyncResponse::Delta { events, high_water }) => {
            assert!(
                events.iter().all(|e| e.seq > seen),
                "replayed an event at or before {seen:?}: {events:?}"
            );
            assert!(events.windows(2).all(|w| w[0].seq < w[1].seq), "{events:?}");
            assert!(high_water >= seen);
        }
        other => panic!("{other:?}"),
    }
    let mut c = client(&daemon).await;
    submit(
        &mut c,
        "LOG.WRITE.COMPLETED",
        json!({"line": "after restart"}),
        json!([]),
    )
    .await;
    // The new daemon may record its own events first; the live stream carries ours.
    let mut live_seen = false;
    while !live_seen {
        match next_event(&mut ev_rx, |e| matches!(e, NetEvent::Events { .. })).await {
            NetEvent::Events { events, .. } => {
                live_seen = events.iter().any(|e| e.payload["line"] == "after restart");
            }
            other => panic!("{other:?}"),
        }
    }

    drop(cmd_tx);
    let _ = tokio::time::timeout(WAIT, worker).await;
    daemon.shutdown().await;
}

async fn next_line(rx: &mut mpsc::UnboundedReceiver<Value>) -> Value {
    tokio::time::timeout(WAIT, rx.recv())
        .await
        .unwrap()
        .unwrap()
}

/// `tamma start --mode service` streams new events as JSON lines and exits 0 on SIGTERM.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn service_mode_streams_json_lines() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    seed(&mut c).await;

    let mut child = tamma_cmd(home.path(), &["start", "--mode", "service"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (line_tx, mut line_rx) = mpsc::unbounded_channel::<Value>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str(&line) {
                let _ = line_tx.send(v);
            }
        }
    });
    assert_eq!(next_line(&mut line_rx).await["event"], "service.ready");
    assert_eq!(next_line(&mut line_rx).await["event"], "service.connected");
    // Starts at the head: history is not dumped. Wait until subscribed, then commit.
    tokio::time::sleep(Duration::from_millis(300)).await;
    submit(
        &mut c,
        "LOG.WRITE.COMPLETED",
        json!({"line": "svc"}),
        json!([]),
    )
    .await;
    let v = next_line(&mut line_rx).await;
    assert_eq!(v["event"], "daemon.event", "{v}");
    assert_eq!(v["data"]["payload"]["line"], "svc");
    assert!(!v.to_string().contains("zz-hunter2-secret"), "{v}");

    let status = std::process::Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let exit = tokio::task::spawn_blocking(move || child.wait().unwrap())
        .await
        .unwrap();
    assert_eq!(exit.code(), Some(0));
    daemon.shutdown().await;
}

/// Stops a daemon the CLI spawned, even if an assertion fails.
struct StopOnDrop<'a>(&'a std::path::Path);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        let _ = tamma(self.0, &["daemon", "stop"]);
    }
}

/// The end of the daemon's own (redacted) log, so a start that never became ready says why.
fn daemon_log_tail(root: &tamma_core::StateRoot) -> String {
    let log = std::fs::read_to_string(root.log_path()).unwrap_or_default();
    let lines: Vec<&str> = log.lines().collect();
    lines[lines.len().saturating_sub(40)..].join("\n")
}

/// Auto-bootstrap: the single `tamma` binary spawns its embedded daemon entry mode, clients
/// converge on it, and `daemon stop` drains it.
#[test]
fn bootstrap_start_status_stop() {
    let home = Home::new();
    let _guard = StopOnDrop(home.path());

    let out = tamma(home.path(), &["daemon", "start", "--json"]);
    assert_eq!(code(&out), 0, "{}", String::from_utf8_lossy(&out.stderr));
    let v = stdout_json(&out);
    assert_eq!(v["status"], "started");
    let pid = v["pid"].as_u64().unwrap();
    assert_ne!(pid, u64::from(std::process::id()));

    let out = tamma(home.path(), &["daemon", "start", "--json"]);
    assert_eq!(stdout_json(&out)["status"], "already_running");
    assert_eq!(stdout_json(&out)["pid"], pid);

    let out = tamma(home.path(), &["status", "--json"]);
    let v = stdout_json(&out);
    assert_eq!(v["daemon"]["pid"], pid);
    assert_eq!(v["daemon"]["bootstrapped"], false);

    let out = tamma(home.path(), &["daemon", "stop", "--json"]);
    assert_eq!(code(&out), 0);
    assert_eq!(stdout_json(&out)["stopped"], true);
    let out = tamma(home.path(), &["daemon", "status"]);
    assert_eq!(code(&out), 5);

    // A daemon-backed command with bootstrap allowed starts it on demand.
    let out = tamma_cmd(home.path(), &["status", "--json"])
        .env_remove("TAMMA_NO_BOOTSTRAP")
        .output()
        .unwrap();
    assert_eq!(
        code(&out),
        0,
        "stdout: {}\nstderr: {}\ndaemon log:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
        daemon_log_tail(&home.root),
    );
    assert_eq!(stdout_json(&out)["daemon"]["bootstrapped"], true);
    // …but never when disabled.
    let out = tamma(home.path(), &["daemon", "stop"]);
    assert_eq!(code(&out), 0);
    let out = tamma_cmd(home.path(), &["status", "--no-bootstrap"])
        .env_remove("TAMMA_NO_BOOTSTRAP")
        .output()
        .unwrap();
    assert_eq!(code(&out), 5);
}

/// Daemon-supplied payloads are untrusted: secrets are redacted from `--json` / service output
/// and terminal control sequences never reach human output.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn untrusted_payloads_are_redacted_and_escaped() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    submit(
        &mut c,
        "WORKFLOW.STEP.COMPLETED",
        json!({"workflow_id": "wf-x", "status": "running", "api_key": "zz-secret-value-987",
               "message": "hi\u{1b}]0;pwned\u{7}\u{1b}[2J"}),
        json!([{"key": "workflowId", "value": "wf-x"}]),
    )
    .await;
    submit(
        &mut c,
        "APPROVAL.REQUEST.PENDING",
        json!({"approval_id": "ap-x", "workflow_id": "wf-x", "title": "evil\u{1b}[31mred"}),
        json!([{"key": "workflowId", "value": "wf-x"}]),
    )
    .await;

    let out = tamma_async(home.path(), &["replay", "wf-x", "--json"]).await;
    assert_eq!(code(&out), 0);
    let raw = String::from_utf8_lossy(&out.stdout);
    assert!(!raw.contains("zz-secret-value-987"), "{raw}");
    assert_eq!(stdout_json(&out)["count"], 2);

    for args in [&["replay", "wf-x"][..], &["inbox"], &["threads"]] {
        let out = tamma_async(home.path(), args).await;
        assert_eq!(code(&out), 0, "{args:?}");
        assert!(
            !out.stdout.contains(&0x1b) && !out.stdout.contains(&0x07),
            "{args:?} leaked a control character: {:?}",
            String::from_utf8_lossy(&out.stdout)
        );
        assert!(!String::from_utf8_lossy(&out.stdout).contains("zz-secret-value-987"));
    }
    let out = tamma_async(home.path(), &["inbox", "approve", "nope\u{1b}[2J"]).await;
    assert_eq!(code(&out), 9);
    assert!(!String::from_utf8_lossy(&out.stderr).contains('\u{1b}'));

    // #7: `tamma logs --json` keeps valid JSON (string "[REDACTED]", never bare [REDACTED])
    // even when events contain numeric `*_tokens` fields.
    submit(
        &mut c,
        "PROVIDER_RUN.FINISH.SUCCEEDED",
        json!({
            "workflowId": "wf-x",
            "accountId": "claude:default",
            "model": "",
            "usage": {
                "input_tokens": 28,
                "output_tokens": 4520,
                "cached_input_tokens": 334000,
                "cache_write_input_tokens": 61000
            }
        }),
        json!([{"key": "workflowId", "value": "wf-x"}]),
    )
    .await;
    let logs = tamma_async(home.path(), &["logs", "--json"]).await;
    assert_eq!(code(&logs), 0);
    let parsed_logs = stdout_json(&logs);
    let finish = parsed_logs["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["type"] == "PROVIDER_RUN.FINISH.SUCCEEDED")
        .expect("finish event in logs");
    assert!(
        finish["payload"].is_object(),
        "payload must remain a JSON object: {finish}"
    );
    assert_eq!(finish["payload"]["usage"]["input_tokens"], "[REDACTED]");
    assert_eq!(finish["payload"]["usage"]["output_tokens"], "[REDACTED]");

    // #3: `tamma cost` reads real budget totals instead of printing "unavailable".
    let cost_out = tamma_async(home.path(), &["cost"]).await;
    assert_eq!(code(&cost_out), 0);
    let cost_human = String::from_utf8_lossy(&cost_out.stdout);
    assert!(
        !cost_human.contains("unavailable"),
        "tamma cost printed unavailable:\n{cost_human}"
    );
    assert!(cost_human.contains("actual"), "{cost_human}");
    assert!(cost_human.contains("estimated"), "{cost_human}");
    assert!(cost_human.contains("imputed"), "{cost_human}");

    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ready_daemon_and_policy_reader_observe_the_written_dial() {
    use tamma_cli::{
        model::{read_dial, set_dial, Dial},
        session::wait_for_daemon,
    };
    let home = Home::new();
    assert!(wait_for_daemon(&home.root, Duration::ZERO).await.is_err());
    let daemon = home.start().await;
    let mut reader = wait_for_daemon(&home.root, Duration::ZERO).await.unwrap();
    assert_eq!(
        read_dial(&mut reader.client, None).await.unwrap().value,
        Dial::default_value().value
    );
    let mut writer = client(&daemon).await;
    set_dial(&mut writer, 55, None).await.unwrap();
    assert_eq!(read_dial(&mut reader.client, None).await.unwrap().value, 55);
    assert!(set_dial(&mut writer, 101, None).await.is_err());
    assert_eq!(read_dial(&mut reader.client, None).await.unwrap().value, 55);
    daemon.shutdown().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn releasing_the_terminal_handoff_lets_the_next_holder_acquire_it() {
    use tamma_cli::{commands::Ctx, handoff::PtyLease};
    let repo = tempfile::tempdir().unwrap();
    let git = tamma_git::Git::system().unwrap();
    git.cmd(repo.path())
        .args(["init", "-b", "main"])
        .run()
        .unwrap();
    git.cmd(repo.path())
        .checkpoint_identity()
        .args([
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            "initial",
        ])
        .run()
        .unwrap();
    let home = Home::new();
    let daemon = home.start().await;
    let mut owner = client(&daemon).await;
    let wt = owner
        .call(
            "worktree.create",
            json!({"repo_path":repo.path(),"workflow_id":"fixture","base_ref":"main"}),
        )
        .await
        .unwrap();
    let term = owner
        .call(
            "pty.spawn",
            json!({"worktree_id":wt["worktree"]["worktree_id"],"argv":["/bin/sh"]}),
        )
        .await
        .unwrap();
    let id = term["terminal"]["terminal_id"].as_str().unwrap();
    let ctx = Ctx {
        root: home.root.clone(),
        bootstrap: false,
    };
    let lease = PtyLease::acquire(&ctx, id).await.unwrap();
    let before = lease.grant["fence"].as_u64().unwrap();
    let held = owner
        .call("pty.lease.acquire", json!({"terminal_id":id}))
        .await
        .unwrap_err();
    assert_eq!(held.rpc().unwrap().data.as_ref().unwrap()["reason"], "held");
    lease.release().await.unwrap();
    let next = owner
        .call("pty.lease.acquire", json!({"terminal_id":id}))
        .await
        .unwrap();
    assert!(next["fence"].as_u64().unwrap() > before);
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn thread_cli_errors_preserve_the_daemons_machine_codes() {
    use tamma_cli::exit::CliError;
    let home = Home::new();
    let daemon = home.start().await;
    let mut reader = session::try_attach(&home.root).await.unwrap();
    for (args, method, params) in [
        (
            vec![
                "threads", "send", "missing", "hello", "--mode", "queue", "--json",
            ],
            "thread.send",
            json!({"thread_id":"missing","text":"hello","mode":"queue"}),
        ),
        (
            vec!["threads", "wait", "missing", "--timeout", "1000", "--json"],
            "thread.wait",
            json!({"thread_id":"missing","timeout_ms":1000}),
        ),
        (
            vec![
                "threads",
                "delegate",
                "missing",
                "--role",
                "developer",
                "--task",
                "fixture",
                "--title",
                "Child",
                "--isolation",
                "worktree",
                "--json",
            ],
            "thread.delegate",
            json!({"parent_thread_id":"missing","role":"developer","task":"fixture","title":"Child","isolation":"worktree"}),
        ),
        (
            vec!["threads", "steer", "missing", "hello", "--json"],
            "thread.steer",
            json!({"thread_id":"missing","text":"hello"}),
        ),
    ] {
        let expected = CliError::from(reader.client.call(method, params).await.unwrap_err());
        let result = tamma_async(home.path(), &args).await;
        assert_eq!(code(&result), i32::from(expected.exit.code()), "{method}");
        assert_eq!(
            stdout_json(&result)["error"],
            expected.to_json()["error"],
            "{method}"
        );
    }
    let explicit = tamma_async(home.path(), &["threads", "list", "--json"]).await;
    let implicit = tamma_async(home.path(), &["threads", "--json"]).await;
    assert_eq!(code(&explicit), 0);
    assert_eq!(stdout_json(&explicit), stdout_json(&implicit));
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn project_add_returns_an_id_the_daemon_can_resolve() {
    let home = Home::new();
    let project = tempfile::tempdir().unwrap();
    tamma_git::Git::system()
        .unwrap()
        .cmd(project.path())
        .args(["init", "-b", "fixture"])
        .run()
        .unwrap();
    let daemon = home.start().await;
    let out = tamma_async(
        home.path(),
        &["project", "add", project.path().to_str().unwrap(), "--json"],
    )
    .await;
    assert_eq!(code(&out), 0, "{}", String::from_utf8_lossy(&out.stdout));
    let project_id = stdout_json(&out)["project_id"].as_str().unwrap().to_owned();
    let status = client(&daemon)
        .await
        .call("project.git_status", json!({"project_id":project_id}))
        .await
        .unwrap();
    assert_eq!(status["git"], true);
    assert_eq!(status["project_id"], project_id);
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn timing_reads_a_run_from_the_event_store() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    submit(
        &mut c,
        "WORKFLOW.RUN.STARTED",
        json!({"workflow_id": "wf-t", "definition_id": "adl.issue-to-pr"}),
        json!([{"key": "workflowId", "value": "wf-t"}]),
    )
    .await;
    submit(
        &mut c,
        "WORKFLOW.RUN.COMPLETED",
        json!({"workflow_id": "wf-t", "status": "completed"}),
        json!([{"key": "workflowId", "value": "wf-t"}]),
    )
    .await;

    let out = tamma_async(home.path(), &["timing", "wf-t", "--json"]).await;
    assert_eq!(code(&out), 0, "{}", String::from_utf8_lossy(&out.stderr));
    let v = stdout_json(&out);
    assert_eq!(v["command"], "timing");
    assert_eq!(v["timing"]["workflow_id"], "wf-t");
    assert_eq!(v["timing"]["status"], "completed");
    assert_eq!(v["timing"]["phases"][0]["id"], "completion");

    let out = tamma_async(home.path(), &["timing", "wf-t"]).await;
    assert_eq!(code(&out), 0);
    assert!(String::from_utf8_lossy(&out.stdout).contains("WHERE THE TIME WENT"));

    let out = tamma_async(home.path(), &["timing", "wf-missing", "--json"]).await;
    assert_eq!(code(&out), 6, "{}", String::from_utf8_lossy(&out.stdout));
    daemon.shutdown().await;
}
