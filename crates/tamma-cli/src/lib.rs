//! `tamma` — the Pure-Rust native CLI and ratatui TUI for TammaDesktop (story D11-5).
//!
//! A thin client of `tammad`: every effect is a daemon RPC over the authenticated local
//! socket / Named Pipe, and the CLI never opens SQLite itself.
//!
//! * [`cli`] — `clap` command surface.
//! * [`session`] — daemon discovery, attach and auto-bootstrap.
//! * [`model`] — client-side projection model, dial and decision commands.
//! * [`commands`] — non-interactive commands producing human + `--json` output.
//! * [`tui`] — interactive ratatui TUI and the headless service client.
//! * [`exit`] — exit codes and structured errors.

pub mod cli;
pub mod commands;
pub mod desktop;
pub mod exit;
pub mod format;
pub mod model;
pub mod session;
pub mod tui;

use std::time::Duration;

use serde_json::json;
use tamma_core::StateRoot;
use tammad::{DaemonConfig, StartError};

use crate::cli::{Cli, Command, DaemonAction, StartMode};
use crate::commands::{Ctx, Outcome};
use crate::exit::CliError;

fn runtime() -> Result<tokio::runtime::Runtime, CliError> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| CliError::internal(format!("cannot start runtime: {e}")))
}

/// Executes a parsed invocation. `Ok(None)` means the command already handled its own output
/// (TUI, service mode, foreground daemon).
pub fn run(cli: Cli) -> Result<Option<Outcome>, CliError> {
    let bootstrap = !cli.no_bootstrap && !session::bootstrap_disabled_by_env();
    // Pure-local commands never resolve the state root or start a runtime.
    if let Some(Command::Desktop(args)) = &cli.command {
        return commands::desktop(args).map(Some);
    }
    let root = session::resolve_root(cli.home.clone())?;
    if let Some(Command::Daemon {
        action: DaemonAction::Run { log_stderr },
    }) = &cli.command
    {
        return daemon_run(root, *log_stderr).map(|()| None);
    }
    let ctx = Ctx { root, bootstrap };
    let rt = runtime()?;
    rt.block_on(async move {
        let outcome = match cli.command {
            None => {
                tui::run_interactive(ctx.root, ctx.bootstrap, None).await?;
                return Ok(None);
            }
            Some(Command::Start(args)) => {
                if args.mode == Some(StartMode::Service) {
                    tui::run_service(ctx.root, ctx.bootstrap).await?;
                } else {
                    tui::run_interactive(ctx.root, ctx.bootstrap, args.attach).await?;
                }
                return Ok(None);
            }
            Some(Command::Status(args)) => commands::status(&ctx, args.workflow.as_deref()).await,
            Some(Command::Daemon { action }) => match action {
                DaemonAction::Start => commands::daemon_start(&ctx).await,
                DaemonAction::Stop => commands::daemon_stop(&ctx).await,
                DaemonAction::Status => commands::daemon_status(&ctx).await,
                DaemonAction::Ping => commands::daemon_ping(&ctx).await,
                DaemonAction::Run { .. } => unreachable_run(),
            },
            Some(Command::Inbox(args)) => commands::inbox(&ctx, &args).await,
            Some(Command::Dial(args)) => commands::dial(&ctx, &args).await,
            Some(Command::Accounts(args)) => commands::accounts(&ctx, &args).await,
            Some(Command::Threads) => commands::threads(&ctx).await,
            Some(Command::Replay(args)) => commands::replay(&ctx, &args).await,
            Some(Command::Desktop(args)) => commands::desktop(&args),
        }?;
        Ok(Some(outcome))
    })
}

fn unreachable_run() -> Result<Outcome, CliError> {
    Err(CliError::internal(
        "`daemon run` is dispatched before the runtime starts",
    ))
}

/// `tamma daemon run`: the embedded tammad entry mode, in the foreground.
fn daemon_run(root: StateRoot, log_stderr: bool) -> Result<(), CliError> {
    if let Err(e) = tammad::logging::init(&root, log_stderr) {
        eprintln!("warning: logging disabled: {e}");
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| CliError::internal(format!("cannot start runtime: {e}")))?;
    rt.block_on(async move {
        let daemon = match tammad::start(DaemonConfig::new(root.clone())).await {
            Ok(d) => d,
            Err(StartError::AlreadyRunning { .. }) => {
                // Lost a concurrent cold-start race: confirm the winner answers, then exit.
                let s = session::wait_for_daemon(&root, Duration::from_secs(10)).await?;
                println!(
                    "{}",
                    json!({"status": "already_running", "pid": s.info.pid, "endpoint": s.info.endpoint})
                );
                return Ok(());
            }
            Err(e) => return Err(CliError::unavailable(format!("tammad failed to start: {e}"))),
        };
        println!(
            "{}",
            json!({
                "status": "ready",
                "pid": daemon.info.pid,
                "endpoint": daemon.info.endpoint,
                "store_id": daemon.info.store_id,
            })
        );
        let token = daemon.shutdown_token();
        tokio::select! {
            _ = tui::shutdown_signal() => token.cancel(),
            _ = token.cancelled() => {}
        }
        daemon.wait().await;
        Ok(())
    })
}
