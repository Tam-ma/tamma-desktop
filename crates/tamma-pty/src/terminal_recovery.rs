#![allow(clippy::unwrap_used)]
use super::*;
use crate::{PtySupervisor, SpawnRequest, SupervisorConfig};
use std::panic::{catch_unwind, AssertUnwindSafe};

fn poison<T>(mutex: &Mutex<T>) {
    assert!(catch_unwind(AssertUnwindSafe(|| {
        let _guard = mutex.lock().unwrap();
        panic!("interrupted owner");
    }))
    .is_err());
}

#[test]
fn poisoned_terminal_locks_still_allow_input_resize_and_removal() {
    let dir = tempfile::tempdir().unwrap();
    let supervisor = PtySupervisor::new(
        SupervisorConfig::default(),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    poison(&supervisor.terminals);
    poison(&supervisor.events);
    let (sender, receiver) = std::sync::mpsc::channel();
    supervisor.set_event_sink(Arc::new(move |e| {
        let _ = sender.send(e);
    }));
    let t = supervisor
        .spawn(
            dir.path().into(),
            SpawnRequest {
                argv: Some(vec!["/bin/cat".into()]),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(format!("{t:?}").contains(t.id()));
    assert!(format!("{supervisor:?}").contains(&supervisor.session_generation().to_string()));
    poison(&t.inner);
    poison(&t.writer);
    poison(&t.master);
    poison(&t.killer);
    let grant = t
        .acquire_lease(1, "writer", Duration::from_secs(30), false)
        .unwrap();
    let size = TermSize {
        rows: 36,
        cols: 120,
    };
    t.resize(1, grant.fence, 1, size).unwrap();
    assert_eq!(t.write(1, grant.fence, 2, b"hello\n").unwrap(), 6);
    assert_eq!(supervisor.list()[0].size, size);
    let exit = t.kill().unwrap();
    assert!(exit.killed);
    loop {
        if let TerminalEvent::Exited { exit: recorded, .. } =
            receiver.recv_timeout(Duration::from_secs(5)).unwrap()
        {
            assert_eq!(recorded, exit);
            break;
        }
    }
    supervisor.remove(t.id()).unwrap();
    assert!(supervisor.list().is_empty());
}

#[test]
fn pty_allocation_and_acquisition_failures_reach_the_spawn_caller() {
    let dir = tempfile::tempdir().unwrap();
    let pids = tamma_core::agent_pids::AgentPidRegistry::new();
    let ctx = || SpawnContext {
        id: "test-terminal".into(),
        session_generation: 1,
        max_lines: 8,
        max_bytes: 1024,
        grace: Duration::ZERO,
        events: None,
        agent_pids: pids.clone(),
    };
    let mut spec = SpawnSpec {
        login: false,
        user_opened: false,
        cwd: dir.path().into(),
        argv: vec![],
        env: vec![],
        size: TermSize::default(),
        workflow_id: None,
        worktree_id: None,
    };
    let unavailable = |_| Err("fixture PTY allocation failure");
    assert!(matches!(
        Terminal::spawn_with(spec.clone(), ctx(), unavailable),
        Err(PtyError::Invalid(_))
    ));
    spec.argv.push("/bin/cat".into());
    assert!(
        matches!(Terminal::spawn_with(spec.clone(), ctx(), unavailable), Err(PtyError::Spawn(detail)) if detail == "openpty: fixture PTY allocation failure")
    );
    assert!(!pids.ever_registered());
    let mut reserved_writer = None;
    let result = Terminal::spawn_with(spec, ctx(), |size| {
        let pair = portable_pty::native_pty_system().openpty(size)?;
        // This OS pair has already handed out its single writer. Starting the child
        // succeeds, but the supervisor cannot finish acquiring its handles.
        reserved_writer = Some(pair.master.take_writer()?);
        Ok::<_, Box<dyn std::error::Error>>(pair)
    });
    assert!(matches!(result, Err(PtyError::Spawn(reason)) if reason.starts_with("writer:")));
    assert!(pids.ever_registered());
    assert!(pids.snapshot().is_empty());
}

#[test]
fn terminal_list_is_sorted_and_operations_after_handle_loss_return_the_terminal_id() {
    let dir = tempfile::tempdir().unwrap();
    let supervisor = PtySupervisor::new(
        SupervisorConfig::default(),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    let spawn = || {
        supervisor
            .spawn(
                dir.path().into(),
                SpawnRequest {
                    argv: Some(vec!["/bin/cat".into()]),
                    ..Default::default()
                },
            )
            .unwrap()
    };
    let first = spawn();
    let second = spawn();
    let mut expected = [first.id(), second.id()];
    expected.sort();
    assert_eq!(
        supervisor
            .list()
            .into_iter()
            .map(|info| info.terminal_id)
            .collect::<Vec<_>>(),
        expected
    );
    let grant = first
        .acquire_lease(1, "fixture", Duration::from_secs(30), false)
        .unwrap();
    // Keep the underlying OS pair open while the terminal loses its handles.
    let _writer = first.writer.lock().unwrap().take().unwrap();
    let _master = first.master.lock().unwrap().take().unwrap();
    assert!(
        matches!(first.write(1, grant.fence, 1, b"x"), Err(PtyError::Exited(id)) if id == first.id())
    );
    assert!(
        matches!(first.resize(1, grant.fence, 2, TermSize::default()), Err(PtyError::Exited(id)) if id == first.id())
    );
    supervisor.shutdown();
    assert!(first.exit().is_some() && second.exit().is_some());
}

fn observe_failed_resize() -> (TermSize, TermSize) {
    let dir = tempfile::tempdir().unwrap();
    let sup = PtySupervisor::new(
        SupervisorConfig::default(),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    let terminal = sup
        .spawn(
            dir.path().into(),
            SpawnRequest {
                argv: Some(vec!["/bin/cat".into()]),
                ..Default::default()
            },
        )
        .unwrap();
    let grant = terminal
        .acquire_lease(1, "fixture", Duration::from_secs(30), false)
        .unwrap();
    let size = TermSize { rows: 31, cols: 89 };
    let result = terminal.resize_with(1, grant.fence, 1, size, |_, _| {
        Err("fixture driver resize failure")
    });
    let actual = terminal
        .master
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .get_size()
        .unwrap();
    let published = sup.list()[0].size;
    sup.shutdown();
    assert!(
        matches!(result, Err(PtyError::Io(error)) if error.to_string() == "fixture driver resize failure")
    );
    (
        TermSize {
            rows: actual.rows,
            cols: actual.cols,
        },
        published,
    )
}

#[test]
fn a_driver_resize_failure_reaches_the_caller_and_keeps_the_kernel_size() {
    let (actual, _) = observe_failed_resize();
    assert_eq!(actual, TermSize::default());
}

#[test]
fn a_failed_resize_preserves_the_size_reported_to_other_clients() {
    let (actual, published) = observe_failed_resize();
    assert_eq!(published, actual);
}

#[test]
fn a_successful_resize_publishes_the_size_and_a_lost_master_keeps_the_last_one() {
    let dir = tempfile::tempdir().unwrap();
    let sup = PtySupervisor::new(
        SupervisorConfig::default(),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    let terminal = sup
        .spawn(
            dir.path().into(),
            SpawnRequest {
                argv: Some(vec!["/bin/cat".into()]),
                ..Default::default()
            },
        )
        .unwrap();
    let grant = terminal
        .acquire_lease(1, "fixture", Duration::from_secs(30), false)
        .unwrap();
    let rejected = terminal.resize_with(
        1,
        grant.fence,
        1,
        TermSize { rows: 31, cols: 89 },
        |_, _| Err("fixture driver resize failure"),
    );
    assert!(matches!(rejected, Err(PtyError::Io(_))));
    assert_eq!(terminal.info().size, TermSize::default());

    // A later accepted resize updates both the kernel PTY and the reported size.
    let accepted = TermSize {
        rows: 40,
        cols: 120,
    };
    terminal.resize(1, grant.fence, 2, accepted).unwrap();
    let kernel = terminal
        .master
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .get_size()
        .unwrap();
    assert_eq!((kernel.rows, kernel.cols), (accepted.rows, accepted.cols));
    assert_eq!(terminal.info().size, accepted);
    assert_eq!(sup.list()[0].size, accepted);

    // Losing the master handle fails the resize without overwriting the published size.
    let _master = terminal.master.lock().unwrap().take().unwrap();
    let err = terminal
        .resize(
            1,
            grant.fence,
            3,
            TermSize {
                rows: 50,
                cols: 130,
            },
        )
        .unwrap_err();
    assert!(matches!(err, PtyError::Exited(id) if id == terminal.id()));
    assert_eq!(terminal.info().size, accepted);
    sup.shutdown();
}
