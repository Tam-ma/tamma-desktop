//! `tamma` — the Pure-Rust native CLI and ratatui TUI for TammaDesktop (story D11-5).
//!
//! A thin client of `tammad`: every effect is a daemon RPC over the authenticated local
//! socket / Named Pipe, and the CLI never opens SQLite itself.
//!
//! * [`cli`] — `clap` command surface.
//! * [`session`] — daemon discovery, attach and auto-bootstrap.
//! * [`model`] — client-side projection model, dial and decision commands.
//! * [`commands`] — non-interactive commands producing human + `--json` output.
//! * [`ops`] — headless scripting (D1-2) and control-plane families (D1-4).
//! * [`stream`] — `logs` / `daemon logs`, optionally following.
//! * [`handoff`] — bidirectional CLI ↔ Desktop live handoff (D1-5).
//! * [`tui`] — interactive ratatui TUI and the headless service client.
//! * [`unattended`] — setting up a marked data folder without Tamma Desktop.
//! * [`exit`] — exit codes and structured errors.
#![cfg_attr(test, allow(clippy::disallowed_types))]

pub mod chat;
pub mod cli;
pub mod commands;
mod decision_export;
pub mod desktop;
pub mod exit;
pub mod flow;
pub mod format;
pub mod governance;
pub mod handoff;
pub mod hooks;
pub mod model;
pub mod ops;
mod secrets_guard;
pub mod session;
pub mod stream;
pub mod timing;
pub mod tui;
pub mod unattended;
mod watch_commands;

use serde_json::json;
use tamma_core::StateRoot;
use tammad::{DaemonConfig, StartError};

use crate::cli::{Cli, Command, DaemonAction, HandoffTarget, StartMode, ThreadsAction};
use crate::commands::{Ctx, Outcome};
use crate::exit::CliError;

fn runtime_error(error: std::io::Error) -> CliError {
    CliError::internal(format!("cannot start runtime: {error}"))
}

fn worker_error(error: tokio::task::JoinError) -> CliError {
    CliError::internal(error.to_string())
}

fn runtime() -> Result<tokio::runtime::Runtime, CliError> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(runtime_error)
}

/// Executes a parsed invocation. `Ok(None)` means the command already handled its own output
/// (TUI, service mode, foreground daemon).
pub fn run(cli: Cli) -> Result<Option<Outcome>, CliError> {
    let bootstrap = !cli.no_bootstrap && !session::bootstrap_disabled_by_env();
    // Pure-local commands never resolve the state root or start a runtime.
    if let Some(Command::Desktop(args)) = &cli.command {
        return commands::desktop(args).map(Some);
    }
    // Flow tooling runs in CI: no daemon, no state root, no network.
    if let Some(Command::Flow { action }) = &cli.command {
        return flow::run(action).map(Some);
    }
    // Git's pre-commit hook and the uninstaller's cleanup: no daemon, no state root made.
    if let Some(Command::Hook {
        action: cli::HookAction::PreCommit,
    }) = &cli.command
    {
        return hooks::pre_commit().map(Some);
    }
    if let Some(Command::Hooks {
        action: cli::HooksAction::Remove { all },
    }) = &cli.command
    {
        return hooks::remove_all(session::explicit_home(cli.home.clone()), *all).map(Some);
    }
    // Checked before the state root is resolved: resolving creates files in it.
    if let Some(Command::Unattended { action }) = &cli.command {
        unattended::refuse_argv_secret(action)?;
        unattended::refuse_agent_session()?;
        let explicit = session::explicit_home(cli.home.clone());
        if matches!(action, cli::UnattendedAction::Init) {
            return unattended::init(explicit.as_deref()).map(Some);
        }
        if matches!(
            action,
            cli::UnattendedAction::Approvals { .. } | cli::UnattendedAction::ApproveStart { .. }
        ) {
            // Answering stays open once runs have started (the folder is sealed).
            unattended::check_origin(explicit.as_deref())?;
        } else {
            unattended::check(explicit.as_deref())?;
        }
    }
    let root = session::resolve_root(cli.home.clone())?;
    if let Some(Command::Mcp(args)) = &cli.command {
        return mcp_serve(root, args.tools.as_deref()).map(|()| None);
    }
    if let Some(Command::Daemon {
        action:
            DaemonAction::Run {
                log_stderr,
                user_session_stdin,
            },
    }) = &cli.command
    {
        return daemon_run(root, *log_stderr, *user_session_stdin).map(|()| None);
    }
    let ctx = Ctx { root, bootstrap };
    let json_mode = cli.json;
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
            Some(Command::Project {
                action: cli::ProjectAction::Add { path },
            }) => {
                let mut s = ctx.session().await?;
                let path = std::env::current_dir()?.join(path);
                let result = s.client.call("project.add", json!({"path":path})).await?;
                let name = ops::cell(&result, &["name"]);
                Ok(Outcome::ok(
                    "project.add",
                    result,
                    format!("Registered {name}"),
                ))
            }
            Some(Command::Status(args)) => commands::status(&ctx, args.workflow.as_deref()).await,
            Some(Command::Daemon { action }) => match action {
                DaemonAction::Start => commands::daemon_start(&ctx).await,
                DaemonAction::Stop => commands::daemon_stop(&ctx).await,
                DaemonAction::Restart => commands::daemon_restart(&ctx).await,
                DaemonAction::Status => commands::daemon_status(&ctx).await,
                DaemonAction::Ping => commands::daemon_ping(&ctx).await,
                DaemonAction::Logs { lines, follow } => {
                    return stream::daemon_logs(&ctx, lines, follow).await;
                }
                DaemonAction::Run { .. } => unreachable!("`daemon run` returned above"),
            },
            Some(Command::Inbox(args)) => commands::inbox(&ctx, &args).await,
            Some(Command::Dial(args)) => commands::dial(&ctx, &args).await,
            Some(Command::Accounts(args)) => match &args.action {
                None => commands::accounts(&ctx, &args).await,
                Some(action) => ops::accounts_action(&ctx, action).await,
            },
            Some(Command::Quotas(args)) => ops::quotas(&ctx, &args).await,
            Some(Command::Widget { action }) => match action {
                cli::WidgetAction::Snapshot(args) => ops::widget_snapshot(&ctx, &args).await,
            },
            Some(Command::Cost(args)) => ops::cost(&ctx, &args).await,
            Some(Command::Storage(args)) => ops::storage(&ctx, &args, json_mode).await,
            Some(Command::Context { action }) => ops::context(&ctx, &action).await,
            Some(Command::Threads(args)) => match args.action {
                None | Some(ThreadsAction::List) => commands::threads(&ctx).await,
                Some(action) => ops::threads_action(&ctx, &action).await,
            },
            Some(Command::ExportDecisions { index, consent }) => {
                decision_export::export(&ctx, &index, consent).await
            }
            Some(Command::WatchCommands { from }) => watch_commands::run(&ctx, &from).await,
            Some(Command::Replay(args)) => commands::replay(&ctx, &args).await,
            Some(Command::Timing(args)) => timing::timing(&ctx, &args).await,
            Some(Command::Definitions) => ops::definitions(&ctx).await,
            Some(Command::Run(args)) => ops::run(&ctx, &args).await,
            Some(Command::Chat(args)) => chat::run(&ctx, &args).await,
            Some(Command::Stop(args)) => ops::stop(&ctx, &args, json_mode).await,
            Some(Command::Logs(args)) => return stream::logs(&ctx, &args, json_mode).await,
            Some(Command::Config { action }) => ops::config(&ctx, &action).await,
            Some(Command::Import(args)) => ops::import(&ctx, &args).await,
            Some(Command::Pair(args)) => ops::pair(&ctx, &args).await,
            Some(Command::Devices { action }) => ops::devices(&ctx, &action).await,
            Some(Command::Lawh { action }) => ops::lawh(&ctx, &action).await,
            Some(Command::Ai { action }) => ops::ai(&ctx, &action).await,
            Some(Command::Handoff {
                target:
                    HandoffTarget::Desktop {
                        workflow_id,
                        tab,
                        cursor,
                        no_launch,
                    },
            }) => handoff::to_desktop(&ctx, &workflow_id, tab, cursor, no_launch).await,
            Some(Command::Attach(args)) => {
                return handoff::attach(
                    &ctx,
                    &args.workflow_id,
                    args.cursor,
                    args.pty.as_deref(),
                    args.no_tui,
                )
                .await;
            }
            Some(Command::Desktop(args)) => commands::desktop(&args),
            Some(Command::Secrets { action }) => secrets_guard::run(&ctx, &action).await,
            Some(Command::Unattended { action }) => unattended::run(&ctx, &action).await,
            Some(
                Command::Mcp(_)
                | Command::Hook { .. }
                | Command::Hooks { .. }
                | Command::Flow { .. },
            ) => {
                unreachable!("`mcp`, `hook`, `hooks` and `flow` returned above")
            }
        }?;
        Ok(Some(outcome))
    })
}

/// `tamma mcp`: the control-plane MCP stdio server. Stdout carries only JSON-RPC; it owns its
/// blocking daemon bridge, so it runs outside the CLI's async runtime.
fn mcp_serve(root: StateRoot, tools: Option<&str>) -> Result<(), CliError> {
    let policy = match tools {
        Some(list) => tamma_mcp::ToolPolicy::from_allowlist(list).and_then(|policy| {
            match std::env::var("TAMMA_MCP_TOOLS") {
                Ok(env) => Ok(policy.narrow(tamma_mcp::ToolPolicy::from_allowlist(&env)?)),
                Err(_) => Ok(policy),
            }
        }),
        None => tamma_mcp::ToolPolicy::from_env(),
    }
    .map_err(CliError::usage)?;
    tamma_mcp::serve_stdio(root, policy)
        .map_err(|e| CliError::internal(format!("mcp stdio failed: {e}")))
}

/// `tamma daemon run`: the embedded tammad entry mode, in the foreground.
fn daemon_run(root: StateRoot, log_stderr: bool, user_session_stdin: bool) -> Result<(), CliError> {
    // Before any worker thread starts (it sets this process's own TMPDIR): share `tammad`'s macOS
    // TCC-protected `TMPDIR` sanitization on the CLI cold-start daemon path.
    #[cfg(target_os = "macos")]
    let replaced_tmpdir_source = tammad::macos_tmpdir::sanitize_process_tmpdir();
    if let Err(e) = tammad::logging::init(&root, log_stderr) {
        eprintln!("warning: logging disabled: {e}");
    }
    #[cfg(target_os = "macos")]
    if let Some(source) = replaced_tmpdir_source {
        tammad::macos_tmpdir::log_replacement(source);
    }
    let user_session_secret = if user_session_stdin {
        use std::io::Read as _;
        let mut raw = String::new();
        std::io::stdin()
            .take(512)
            .read_to_string(&mut raw)
            .map_err(|e| {
                CliError::usage(format!("cannot read the session secret from stdin: {e}"))
            })?;
        Some(tammad::UserSessionSecret::from_raw(&raw).map_err(CliError::usage)?)
    } else {
        None
    };
    // Local time zone for zone-less reset times, read before any worker thread starts.
    tammad::capture_local_offset();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(runtime_error)?;
    // Desktop's consent surface may be named through the environment (same as `tammad`).
    let consent =
        tammad::resolve_consent_executable(None, std::env::var_os(tammad::CONSENT_EXECUTABLE_ENV));
    let config = DaemonConfig::new(root.clone())
        .with_native_consent_executable(consent)
        .with_user_session_secret(user_session_secret);
    rt.block_on(async move {
        let daemon = match tammad::start(config).await {
            Ok(d) => d,
            Err(StartError::AlreadyRunning { .. }) => {
                // Lost a concurrent cold-start race: confirm the winner answers, then exit.
                let s = session::wait_for_daemon(&root, session::bootstrap_timeout()).await?;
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

#[cfg(test)]
#[path = "../tests/unit/process_errors.rs"]
mod process_error_tests;
