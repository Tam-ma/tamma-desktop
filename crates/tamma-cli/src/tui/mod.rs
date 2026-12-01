//! Interactive ratatui TUI and the headless `start --mode service` client.
//!
//! The render loop multiplexes terminal input and network updates with `tokio::select!` and
//! only redraws when one of them arrives; all IPC runs in the [`net`] worker so a slow daemon
//! never freezes input.
//! Terminal state (raw mode, alternate screen, cursor) is restored on every exit path: normal
//! quit, error return, SIGTERM, and panics (via ratatui's panic hook).

pub mod app;
pub mod net;
pub mod ui;

use std::io::{IsTerminal, Write};

use crossterm::event::{Event, EventStream, KeyEventKind};
use futures_util::StreamExt;
use serde_json::json;
use tamma_core::StateRoot;
use tokio::sync::mpsc;

use crate::exit::CliError;
use crate::session;
use app::App;
use net::{NetConfig, NetEvent};

/// Restores the terminal when dropped.
struct RestoreGuard;

impl Drop for RestoreGuard {
    fn drop(&mut self) {
        ratatui::restore();
    }
}

/// Resolves on SIGTERM (Unix) — Ctrl-C arrives as a key event in raw mode.
async fn terminate_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            term.recv().await;
            return;
        }
    }
    std::future::pending::<()>().await;
}

/// Resolves on SIGINT or SIGTERM.
pub(crate) async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let (Ok(mut term), Ok(mut int)) = (
            signal(SignalKind::terminate()),
            signal(SignalKind::interrupt()),
        ) {
            tokio::select! {
                _ = term.recv() => {}
                _ = int.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

/// Runs the interactive TUI until the user quits. Closing the TUI detaches; it never stops the
/// daemon or a workflow.
pub async fn run_interactive(
    root: StateRoot,
    bootstrap: bool,
    attach: Option<String>,
) -> Result<(), CliError> {
    run_attached(root, bootstrap, attach, None).await
}

/// [`run_interactive`] resuming the visible stream after a handoff `cursor`.
pub async fn run_attached(
    root: StateRoot,
    bootstrap: bool,
    attach: Option<String>,
    cursor: Option<tamma_core::Seq>,
) -> Result<(), CliError> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err(CliError::usage(
            "the interactive TUI needs a terminal; use `tamma status`, `tamma inbox --json` or \
             `tamma start --mode service` when redirecting IO",
        ));
    }
    // Attach (and bootstrap) before taking over the screen so failures print normally.
    let user_session = !crate::governance::is_agent_session();
    let session = if user_session {
        session::connect_user_session(&root, bootstrap).await?
    } else {
        session::connect(&root, bootstrap).await?
    };
    let (cmd_tx, cmd_rx) = mpsc::channel(32);
    let (ev_tx, mut ev_rx) = mpsc::channel(512);
    let worker = tokio::spawn(net::run(
        root,
        Some(session),
        NetConfig {
            user_session,
            ..NetConfig::default()
        },
        cmd_rx,
        ev_tx,
    ));

    let mut terminal = ratatui::try_init()?;
    let _guard = RestoreGuard;
    if let Some(wf) = &attach {
        let _ = cmd_tx.try_send(net::NetCommand::Stages(wf.clone()));
    }
    let mut app = App::new(attach);
    if let Some(c) = cursor {
        app.stream_floor = c;
    }
    let mut keys = EventStream::new();
    let mut terminate = std::pin::pin!(terminate_signal());

    let result = loop {
        if let Err(e) = terminal.draw(|f| ui::render(f, &app)) {
            break Err(CliError::from(e));
        }
        tokio::select! {
            key = keys.next() => match key {
                Some(Ok(Event::Key(k))) if k.kind == KeyEventKind::Press => {
                    if let Some(cmd) = app.on_key(k) {
                        if cmd_tx.try_send(cmd).is_err() {
                            app.on_net(NetEvent::Notice { ok: false, text: "busy; try again".into() });
                        }
                    }
                }
                Some(Ok(_)) => {} // resize / focus / mouse: redraw
                Some(Err(e)) => break Err(CliError::from(e)),
                None => break Ok(()),
            },
            ev = ev_rx.recv() => match ev {
                Some(ev) => {
                    app.on_net(ev);
                    // Coalesce bursts into one redraw.
                    while let Ok(ev) = ev_rx.try_recv() {
                        app.on_net(ev);
                    }
                }
                None => break Err(CliError::internal("network worker stopped")),
            },
            _ = &mut terminate => break Ok(()),
        }
        if app.should_quit {
            break Ok(());
        }
    };
    drop(cmd_tx);
    worker.abort();
    result
}

/// Headless service client: prints one JSON object per line (ready, connection changes and
/// every newly committed event) until SIGINT/SIGTERM, then exits 0. Stopping it never stops
/// the shared daemon.
pub async fn run_service(root: StateRoot, bootstrap: bool) -> Result<(), CliError> {
    let session = session::connect(&root, bootstrap).await?;
    let ready = json!({
        "event": "service.ready",
        "pid": session.info.pid,
        "store_id": session.info.store_id,
        "bootstrapped": session.bootstrapped,
    });
    let (cmd_tx, cmd_rx) = mpsc::channel(4);
    let (ev_tx, mut ev_rx) = mpsc::channel(512);
    let worker = tokio::spawn(net::run(
        root,
        Some(session),
        NetConfig {
            start_at_head: true,
            user_session: false,
        },
        cmd_rx,
        ev_tx,
    ));
    let mut out = std::io::stdout();
    let mut emit = move |v: serde_json::Value| -> bool {
        writeln!(out, "{v}").and_then(|_| out.flush()).is_ok()
    };
    emit(ready);
    let mut shutdown = std::pin::pin!(shutdown_signal());
    loop {
        let line = tokio::select! {
            _ = &mut shutdown => break,
            ev = ev_rx.recv() => match ev {
                None => break,
                Some(ev) => ev,
            },
        };
        let ok = match line {
            NetEvent::Connected { head, store_id, .. } => {
                emit(json!({"event": "service.connected", "head": head, "store_id": store_id}))
            }
            NetEvent::Reconnecting { attempt, reason } => {
                emit(json!({"event": "service.reconnecting", "attempt": attempt, "reason": reason}))
            }
            NetEvent::Sync(tamma_store::SyncResponse::Delta { events, .. })
            | NetEvent::Events { events, .. } => events.into_iter().all(|e| {
                emit(json!({"event": "daemon.event", "data": crate::format::redacted_event(&e)}))
            }),
            NetEvent::Sync(tamma_store::SyncResponse::Snapshot {
                high_water, reason, ..
            }) => emit(
                json!({"event": "service.snapshot", "high_water": high_water, "reason": reason}),
            ),
            NetEvent::Notice { ok: false, text } => {
                emit(json!({"event": "service.error", "message": text}))
            }
            _ => true,
        };
        if !ok {
            break; // stdout closed
        }
    }
    drop(cmd_tx);
    worker.abort();
    Ok(())
}
