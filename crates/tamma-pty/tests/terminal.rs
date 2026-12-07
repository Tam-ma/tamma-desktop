//! D2-4 acceptance fixtures on native Unix PTYs.
#![allow(clippy::disallowed_types)]
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use tamma_pty::{
    validate_cwd, Cursor, LeaseError, PtyError, PtySupervisor, ResetReason, SpawnRequest,
    SupervisorConfig, TermSize, Terminal, TerminalEvent,
};

const WAIT: Duration = Duration::from_secs(15);
const TTL: Duration = Duration::from_secs(30);

fn workspace() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let canonical = tamma_core::paths::canonicalize(dir.path()).unwrap();
    (dir, canonical)
}

fn sh(sup: &PtySupervisor, cwd: &std::path::Path) -> Arc<Terminal> {
    sup.spawn(
        cwd.to_path_buf(),
        SpawnRequest {
            argv: Some(vec!["/bin/sh".into()]),
            env: vec![("PS1".into(), "$ ".into()), ("ENV".into(), String::new())],
            size: Some(TermSize {
                rows: 30,
                cols: 100,
            }),
            ..SpawnRequest::default()
        },
    )
    .unwrap()
}

/// Reads from `cursor` until the accumulated new output contains `needle`.
fn read_until(t: &Terminal, cursor: &mut Option<Cursor>, needle: &str) -> String {
    let deadline = Instant::now() + WAIT;
    let mut seen = Vec::new();
    loop {
        let page = t.read(cursor.as_ref(), 256 * 1024);
        seen.extend_from_slice(&page.data);
        *cursor = Some(Cursor {
            epoch: page.epoch.clone(),
            offset: page.next,
        });
        let text = String::from_utf8_lossy(&seen).into_owned();
        if text.contains(needle) {
            return text;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {needle:?}; got {text:?}"
        );
        if !page.more {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn wait_exit(t: &Terminal) -> tamma_pty::ExitInfo {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(e) = t.exit() {
            return e;
        }
        assert!(Instant::now() < deadline, "terminal did not exit");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn processes_matching(pattern: &str) -> Vec<String> {
    let out = std::process::Command::new("ps")
        .args(["-A", "-o", "pid=", "-o", "command="])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.contains(pattern) && !l.contains("ps -A"))
        .map(str::to_owned)
        .collect()
}

fn wait_gone(pattern: &str) {
    let deadline = Instant::now() + WAIT;
    while !processes_matching(pattern).is_empty() {
        assert!(
            Instant::now() < deadline,
            "orphans survived: {:?}",
            processes_matching(pattern)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn native_spawn_resize_and_failed_start() {
    let (_dir, ws) = workspace();
    let sup = PtySupervisor::new(
        SupervisorConfig::default(),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    let t = sh(&sup, &ws);
    assert!(t.pid().is_some());
    let lease = t.acquire_lease(1, "tester", TTL, false).unwrap();
    t.write(1, lease.fence, 1, b"pwd; stty size\n").unwrap();
    let mut cur = None;
    let out = read_until(&t, &mut cur, "30 100");
    assert!(out.contains(ws.to_str().unwrap()), "{out}");

    t.resize(
        1,
        lease.fence,
        2,
        TermSize {
            rows: 40,
            cols: 120,
        },
    )
    .unwrap();
    t.write(1, lease.fence, 3, b"stty size\n").unwrap();
    read_until(&t, &mut cur, "40 120");
    assert_eq!(
        t.info().size,
        TermSize {
            rows: 40,
            cols: 120
        }
    );

    // A start failure propagates and leaves nothing registered.
    let err = sup
        .spawn(
            ws.clone(),
            SpawnRequest {
                argv: Some(vec!["/definitely/not/a/shell".into()]),
                ..SpawnRequest::default()
            },
        )
        .unwrap_err();
    assert!(matches!(err, PtyError::Spawn(_)), "{err}");
    assert_eq!(sup.list().len(), 1);
    assert!(matches!(
        sup.spawn(
            ws.clone(),
            SpawnRequest {
                argv: Some(vec![]),
                ..Default::default()
            }
        ),
        Err(PtyError::Invalid(_))
    ));
    let bad_size = SpawnRequest {
        size: Some(TermSize { rows: 0, cols: 80 }),
        ..Default::default()
    };
    assert!(matches!(
        sup.spawn(ws.clone(), bad_size),
        Err(PtyError::Invalid(_))
    ));

    // Workspace validation.
    assert!(validate_cwd(&ws, std::slice::from_ref(&ws)).is_ok());
    let sub = ws.join("sub");
    std::fs::create_dir(&sub).unwrap();
    assert_eq!(validate_cwd(&sub, std::slice::from_ref(&ws)).unwrap(), sub);
    assert!(matches!(
        validate_cwd(&ws, std::slice::from_ref(&sub)),
        Err(PtyError::InvalidCwd(_))
    ));
    assert!(matches!(
        validate_cwd(&ws.join("missing"), std::slice::from_ref(&ws)),
        Err(PtyError::InvalidCwd(_))
    ));
    assert!(matches!(
        validate_cwd(std::path::Path::new("relative"), std::slice::from_ref(&ws)),
        Err(PtyError::InvalidCwd(_))
    ));

    let exit = t.kill().unwrap();
    assert!(exit.killed);
}

#[test]
fn ring_bounds_and_resume_gap() {
    let (_dir, ws) = workspace();
    let sup = PtySupervisor::new(
        SupervisorConfig::default(),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );

    // 6,000 lines: bounded to 5,000 with an exact retained offset.
    let lines = sup
        .spawn(
            ws.clone(),
            SpawnRequest {
                argv: Some(vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    "i=0; while [ $i -lt 6000 ]; do echo row$i; i=$((i+1)); done; echo DONE; sleep 30"
                        .into(),
                ]),
                ..Default::default()
            },
        )
        .unwrap();
    let start = lines.read(None, 64);
    let early = Cursor {
        epoch: start.epoch.clone(),
        offset: 0,
    };
    let mut cur = None;
    read_until(&lines, &mut cur, "DONE");
    let page = lines.read(Some(&early), 1024);
    let info = lines.info();
    assert!(info.retained_from > 0, "the ring trimmed");
    assert_eq!(page.reset.as_ref().unwrap().reason, ResetReason::Expired);
    assert_eq!(
        page.from, info.retained_from,
        "resync starts at the retained offset"
    );
    assert!(page.decoder_reset);
    // Count retained LF-delimited lines exactly.
    let mut all = Vec::new();
    let mut c = Some(Cursor {
        epoch: info.epoch.clone(),
        offset: info.retained_from,
    });
    loop {
        let p = lines.read(c.as_ref(), 512 * 1024);
        all.extend_from_slice(&p.data);
        c = Some(Cursor {
            epoch: p.epoch,
            offset: p.next,
        });
        if !p.more {
            break;
        }
    }
    assert_eq!(all.iter().filter(|b| **b == b'\n').count(), 5_000);
    assert_eq!(info.head - info.retained_from, all.len() as u64);

    // Wrong epoch is reset, not misapplied.
    let fake = Cursor {
        epoch: "not-this-process".into(),
        offset: info.head,
    };
    let page = lines.read(Some(&fake), 16);
    assert_eq!(page.reset.unwrap().reason, ResetReason::WrongEpoch);
    let ahead = Cursor {
        epoch: info.epoch.clone(),
        offset: info.head + 10,
    };
    assert_eq!(
        lines.read(Some(&ahead), 16).reset.unwrap().reason,
        ResetReason::Ahead
    );
    lines.kill();

    // 8 MiB + extra bytes without a newline: cut at the byte limit, flagged partial.
    let bytes = sup
        .spawn(
            ws.clone(),
            SpawnRequest {
                argv: Some(vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    "stty -opost; head -c 8500000 /dev/zero | tr '\\000' x; printf 'é€END'; sleep 30"
                        .into(),
                ]),
                ..Default::default()
            },
        )
        .unwrap();
    let mut cur = None;
    let deadline = Instant::now() + WAIT * 2;
    loop {
        let info = bytes.info();
        if info.head >= 8_500_000 + 8 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "burst did not arrive ({})",
            info.head
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let info = bytes.info();
    assert_eq!(info.head - info.retained_from, 8 * 1024 * 1024);
    let fresh = bytes.read(None, 1024);
    assert!(fresh.partial_line_start);
    assert_eq!(fresh.from, info.retained_from);
    let tail = read_until(&bytes, &mut cur, "END");
    assert!(tail.ends_with("é€END"));
    bytes.kill();
}

#[test]
fn reattach_after_view_exit() {
    let (_dir, ws) = workspace();
    let sup = PtySupervisor::new(
        SupervisorConfig::default(),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    let t = sh(&sup, &ws);
    let pid = t.pid();

    // First UI: owns input, consumes a prefix, then goes away.
    let lease = t.acquire_lease(1, "desktop", TTL, false).unwrap();
    t.write(1, lease.fence, 1, b"echo fir''st\n").unwrap();
    let mut first_cursor = None;
    read_until(&t, &mut first_cursor, "first");
    std::thread::sleep(Duration::from_millis(200));
    let settled = t.read(first_cursor.as_ref(), 64 * 1024);
    let resume = Cursor {
        epoch: settled.epoch.clone(),
        offset: settled.next,
    };
    sup.disconnect(1);
    assert!(t.is_running(), "closing the UI leaves the shell alive");
    assert_eq!(t.info().lease_holder, None);

    // Second client: same process, only newer bytes, no duplicates.
    let lease2 = t.acquire_lease(2, "cli", TTL, false).unwrap();
    assert!(lease2.fence > lease.fence);
    t.write(2, lease2.fence, 1, b"echo sec''ond\n").unwrap();
    let mut cur = Some(resume.clone());
    let newer = read_until(&t, &mut cur, "second");
    assert!(!newer.contains("first"), "no duplicate bytes: {newer:?}");
    assert_eq!(t.pid(), pid);
    assert_eq!(t.epoch(), resume.epoch);

    // A fabricated epoch gets explicit reset metadata.
    let page = t.read(
        Some(&Cursor {
            epoch: "fabricated".into(),
            offset: 3,
        }),
        1024,
    );
    let reset = page.reset.unwrap();
    assert_eq!(reset.reason, ResetReason::WrongEpoch);
    assert_eq!(reset.requested_epoch, "fabricated");
    assert!(page.decoder_reset);
    t.kill();
}

#[test]
fn competing_terminal_writers() {
    let (_dir, ws) = workspace();
    let sup = PtySupervisor::new(
        SupervisorConfig::default(),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    let t = sh(&sup, &ws);

    // Two simultaneous acquisitions grant exactly one lease.
    let barrier = Arc::new(Barrier::new(2));
    let handles: Vec<_> = [10u64, 20]
        .into_iter()
        .map(|conn| {
            let t = t.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                t.acquire_lease(conn, "racer", TTL, false)
            })
        })
        .collect();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    let winner = results
        .iter()
        .find_map(|r| r.as_ref().ok())
        .unwrap()
        .clone();
    let loser = if winner.holder == 10 { 20 } else { 10 };
    assert!(matches!(
        t.write(loser, winner.fence, 1, b"echo NOPE\n"),
        Err(PtyError::Lease(LeaseError::NotHolder))
    ));

    t.write(winner.holder, winner.fence, 1, b"echo A''AA1\n")
        .unwrap();
    let mut observer = None; // read-only viewer: no lease at all
    read_until(&t, &mut observer, "AAA1");

    // Transfer: the old holder's in-flight frames are fenced off.
    let taken = t.acquire_lease(loser, "taker", TTL, true).unwrap();
    assert!(taken.took_over && taken.fence > winner.fence);
    let stale = t.write(winner.holder, winner.fence, 2, b"echo STALE\n");
    assert!(matches!(
        stale,
        Err(PtyError::Lease(LeaseError::StaleFence { .. }))
    ));
    let stale_resize = t.resize(
        winner.holder,
        winner.fence,
        3,
        TermSize { rows: 10, cols: 10 },
    );
    assert!(stale_resize.is_err());
    t.write(loser, taken.fence, 1, b"echo B''BB1\n").unwrap();
    // Duplicate frame numbers are rejected before reaching the shell.
    assert!(matches!(
        t.write(loser, taken.fence, 1, b"echo DUP\n"),
        Err(PtyError::Lease(LeaseError::DuplicateFrame { .. }))
    ));
    let out = read_until(&t, &mut observer, "BBB1");
    let all = String::from_utf8_lossy(&t.read(None, 1 << 20).data).into_owned();
    assert!(all.contains("AAA1") && all.contains("BBB1"), "{out}");
    assert!(!all.contains("STALE") && !all.contains("NOPE") && !all.contains("DUP"));
    assert_eq!(
        t.info().size,
        TermSize {
            rows: 30,
            cols: 100
        }
    );

    // Timeout invalidates the lease.
    let short = t
        .acquire_lease(loser, "taker", Duration::from_millis(100), false)
        .unwrap();
    std::thread::sleep(Duration::from_millis(250));
    assert!(matches!(
        t.write(loser, short.fence, 2, b"echo LATE\n"),
        Err(PtyError::Lease(LeaseError::Expired))
    ));
    t.kill();
}

#[test]
fn process_tree_exit_cleanup() {
    let (_dir, ws) = workspace();
    let sup = PtySupervisor::new(
        SupervisorConfig::default(),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    let exits = Arc::new(AtomicUsize::new(0));
    {
        let exits = exits.clone();
        sup.set_event_sink(Arc::new(move |e| {
            if matches!(e, TerminalEvent::Exited { .. }) {
                exits.fetch_add(1, Ordering::SeqCst);
            }
        }));
    }

    // Stop: child, detached grandchild and nested shell are all cleaned up.
    let t = sh(&sup, &ws);
    let l = t.acquire_lease(1, "p", TTL, false).unwrap();
    t.write(
        1,
        l.fence,
        1,
        b"sleep 3171 & (sleep 3172 &) ; sh -c 'sleep 3173' & echo rea''dy\n",
    )
    .unwrap();
    let mut cur = None;
    read_until(&t, &mut cur, "ready");
    let deadline = Instant::now() + WAIT;
    while processes_matching("sleep 317").len() < 3 {
        assert!(
            Instant::now() < deadline,
            "{:?}",
            processes_matching("sleep 317")
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let exit = sup.kill(t.id()).unwrap().unwrap();
    assert!(exit.killed && !exit.success);
    wait_gone("sleep 3171");
    wait_gone("sleep 3172");
    wait_gone("sleep 3173");

    // Natural exit: status recorded once, background job reaped, input rejected, scrollback
    // still readable.
    let t2 = sh(&sup, &ws);
    let l2 = t2.acquire_lease(1, "p", TTL, false).unwrap();
    t2.write(1, l2.fence, 1, b"sleep 3174 &\n").unwrap();
    let deadline = Instant::now() + WAIT;
    while processes_matching("sleep 3174").is_empty() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    let leader = t2.pid().unwrap();
    t2.write(1, l2.fence, 2, b"echo bye; exit 3\n").unwrap();
    let exit = wait_exit(&t2);
    assert_eq!(exit.code, 3);
    assert!(!exit.killed);
    wait_gone("sleep 3174");
    assert!(matches!(
        t2.write(1, l2.fence, 3, b"echo again\n"),
        Err(PtyError::Exited(_))
    ));
    assert!(matches!(
        t2.acquire_lease(1, "p", TTL, false),
        Err(PtyError::Exited(_))
    ));
    let post = String::from_utf8_lossy(&t2.read(None, 1 << 20).data).into_owned();
    assert!(post.contains("bye"));
    assert_eq!(t2.read(None, 16).exit.unwrap().code, 3);
    // Killing an exited terminal reports the recorded status without re-recording it.
    assert_eq!(sup.kill(t2.id()).unwrap().unwrap().code, 3);

    // PID-reuse guard: an unrelated process is never treated as part of the dead tree.
    let mut unrelated = std::process::Command::new("sleep")
        .arg("3175")
        .spawn()
        .unwrap();
    assert!(tamma_pty::process::tree_members(leader).is_empty());
    tamma_pty::process::terminate_tree(leader, Duration::from_millis(200));
    assert!(
        unrelated.try_wait().unwrap().is_none(),
        "unrelated process untouched"
    );
    unrelated.kill().unwrap();
    let _ = unrelated.wait();

    // Daemon exit: every live terminal is stopped.
    let a = sh(&sup, &ws);
    let b = sh(&sup, &ws);
    sup.shutdown();
    assert!(a.exit().is_some() && b.exit().is_some());

    let deadline = Instant::now() + WAIT;
    while exits.load(Ordering::SeqCst) < 4 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        exits.load(Ordering::SeqCst),
        4,
        "each exit recorded exactly once"
    );
    sup.remove(t2.id()).unwrap();
    assert!(matches!(sup.get(t2.id()), Err(PtyError::NotFound(_))));
}

#[tokio::test]
async fn login_spawn_associates_process_output_with_the_registered_workflow() {
    let (_dir, cwd) = workspace();
    let sup = PtySupervisor::new(
        SupervisorConfig::default(),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    let terminal = sup
        .spawn_login(
            cwd,
            SpawnRequest {
                argv: Some(vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    "printf '%s/%s' \"$FIXTURE\" \"$TAMMA_TERMINAL_ID\"".into(),
                ]),
                env: vec![("FIXTURE".into(), "login-test".into())],
                workflow_id: Some("login-run".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let expected = format!("login-test/{}", terminal.id());
    let mut output = terminal.subscribe();
    tokio::time::timeout(WAIT, async {
        while !terminal.output_closed() || terminal.exit().is_none() {
            output.changed().await.unwrap();
        }
    })
    .await
    .expect("login command finished");
    assert_eq!(
        terminal.read(None, sup.config().max_bytes).data,
        expected.as_bytes()
    );
    assert_eq!(terminal.workflow_id(), Some("login-run"));
    let info = sup.list().pop().unwrap();
    assert_eq!(info.session_generation, sup.session_generation());
    assert_eq!(info.epoch, terminal.epoch());
    assert_eq!(info.pid, terminal.pid());
    sup.remove(terminal.id()).unwrap();
    assert!(matches!(sup.get(terminal.id()), Err(PtyError::NotFound(_))));
}
