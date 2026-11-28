//! `clap` v4 command surface (design §5).

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

/// Tamma — terminal control plane for the local tammad engine.
///
/// With no command, opens the interactive TUI (same as `tamma start`).
#[derive(Debug, Parser)]
#[command(
    name = "tamma",
    version,
    about,
    long_about = None,
    propagate_version = true,
    disable_help_subcommand = true
)]
pub struct Cli {
    /// State root (default: $TAMMA_HOME, then ~/.tamma).
    #[arg(long, global = true, value_name = "DIR")]
    pub home: Option<PathBuf>,

    /// Emit one versioned JSON object on stdout (diagnostics go to stderr).
    #[arg(long, global = true)]
    pub json: bool,

    /// Never start tammad automatically (also: TAMMA_NO_BOOTSTRAP=1).
    #[arg(long, global = true)]
    pub no_bootstrap: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Daemon/protocol health, autonomy, workflows and pending decisions.
    Status(StatusArgs),
    /// Manage the local tammad daemon.
    Daemon {
        #[command(subcommand)]
        action: DaemonAction,
    },
    /// Pending decisions and workflow inbox items.
    Inbox(InboxArgs),
    /// Show or set the autonomy dial (70-100).
    Dial(DialArgs),
    /// Provider instances, health and quota windows.
    Accounts(AccountsArgs),
    /// Workflows and sub-threads known to the daemon.
    Threads,
    /// Read-only replay of a workflow's DCB event history.
    Replay(ReplayArgs),
    /// Start or attach to the daemon-backed engine (interactive TUI by default).
    Start(StartArgs),
    /// Open TammaDesktop on a workflow (or the inbox).
    Desktop(DesktopArgs),
}

#[derive(Debug, Args)]
pub struct StatusArgs {
    /// Focus a single workflow.
    #[arg(long, value_name = "ID")]
    pub workflow: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum DaemonAction {
    /// Start tammad in the background (no-op when already running).
    Start,
    /// Request a graceful shutdown and wait for the drain.
    Stop,
    /// Report whether tammad is running (exit 5 when it is not).
    Status,
    /// Round-trip `daemon.ping` and report latency.
    Ping,
    /// Run the daemon in the foreground (the embedded tammad entry mode).
    Run {
        /// Mirror structured logs to stderr.
        #[arg(long)]
        log_stderr: bool,
    },
}

#[derive(Debug, Args)]
pub struct InboxArgs {
    /// State pill: `pending` (default), `all`, or an exact status such as `approved`.
    #[arg(long, default_value = "pending", value_name = "PILL")]
    pub state: String,

    #[command(subcommand)]
    pub action: Option<InboxAction>,
}

#[derive(Debug, Subcommand)]
pub enum InboxAction {
    /// Approve a pending decision.
    Approve {
        /// Decision (approval) id.
        id: String,
    },
    /// Reject a pending decision, preserving feedback in the event trail.
    Reject {
        /// Decision (approval) id.
        id: String,
        /// Why it was rejected.
        #[arg(long, short = 'm')]
        feedback: Option<String>,
    },
}

#[derive(Debug, Args)]
pub struct DialArgs {
    /// New global (or per-document) autonomy value.
    #[arg(value_parser = clap::value_parser!(u8).range(70..=100), value_name = "70-100")]
    pub value: Option<u8>,

    /// Show the effective value and its provenance (the default without VALUE).
    #[arg(long, conflicts_with = "value")]
    pub show: bool,

    /// Apply to one document type instead of globally.
    #[arg(long, value_name = "KEY")]
    pub document_type: Option<String>,
}

#[derive(Debug, Args)]
pub struct AccountsArgs {
    /// Include session/weekly/monthly usage windows.
    #[arg(long)]
    pub usage: bool,
}

#[derive(Debug, Args)]
pub struct ReplayArgs {
    /// Workflow to replay.
    pub workflow_id: String,

    /// Exclusive lower bound: only events with seq greater than N.
    #[arg(long, value_name = "N", default_value_t = 0)]
    pub after_seq: u64,

    /// Inclusive upper bound (pins the replay to a fixed head).
    #[arg(long, value_name = "N")]
    pub through_seq: Option<u64>,

    /// Stop after N events.
    #[arg(long, value_name = "N")]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum StartMode {
    /// Interactive ratatui TUI.
    Interactive,
    /// Headless foreground service client: JSON-lines event log, SIGINT/SIGTERM aware.
    Service,
}

#[derive(Debug, Args)]
pub struct StartArgs {
    /// Interactive TUI (default).
    #[arg(short = 'i', long, conflicts_with = "mode")]
    pub interactive: bool,

    /// Run mode.
    #[arg(long, value_enum, value_name = "MODE")]
    pub mode: Option<StartMode>,

    /// Attach the TUI to an existing workflow.
    #[arg(long, value_name = "WORKFLOW_ID")]
    pub attach: Option<String>,
}

#[derive(Debug, Args)]
pub struct DesktopArgs {
    /// Workflow to open (otherwise the Workflow Inbox).
    #[arg(long, value_name = "ID")]
    pub workflow: Option<String>,

    /// Print the `tamma://` route without launching Desktop.
    #[arg(long)]
    pub no_launch: bool,
}

impl Cli {
    /// `true` when this invocation needs the interactive terminal.
    pub fn is_interactive(&self) -> bool {
        match &self.command {
            None => true,
            Some(Command::Start(s)) => s.mode != Some(StartMode::Service),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("tamma").chain(args.iter().copied()))
    }

    #[test]
    fn definition_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn bare_invocation_is_interactive() {
        let cli = parse(&[]).unwrap();
        assert!(cli.command.is_none());
        assert!(cli.is_interactive());
        assert!(parse(&["start", "-i"]).unwrap().is_interactive());
        assert!(!parse(&["start", "--mode", "service"])
            .unwrap()
            .is_interactive());
        assert!(!parse(&["status"]).unwrap().is_interactive());
    }

    #[test]
    fn global_flags_work_before_and_after_the_command() {
        let a = parse(&["--json", "status"]).unwrap();
        let b = parse(&["status", "--json", "--home", "/tmp/x"]).unwrap();
        assert!(a.json && b.json);
        assert_eq!(b.home.as_deref(), Some(std::path::Path::new("/tmp/x")));
    }

    #[test]
    fn dial_range_is_enforced_by_the_parser() {
        assert!(parse(&["dial", "70"]).unwrap().command.is_some());
        assert!(parse(&["dial", "100"]).is_ok());
        for bad in ["69", "101", "abc", "-5"] {
            let err = parse(&["dial", bad]).unwrap_err();
            assert_eq!(err.exit_code(), 2, "{bad}");
        }
        assert!(parse(&["dial", "80", "--show"]).is_err());
    }

    #[test]
    fn start_modes_conflict() {
        assert!(parse(&["start", "-i", "--mode", "service"]).is_err());
        assert!(parse(&["start", "--mode", "bogus"]).is_err());
    }

    #[test]
    fn replay_and_inbox_args() {
        let cli = parse(&["replay", "wf-1", "--after-seq", "7", "--limit", "3"]).unwrap();
        match cli.command {
            Some(Command::Replay(r)) => {
                assert_eq!(r.workflow_id, "wf-1");
                assert_eq!(r.after_seq, 7);
                assert_eq!(r.limit, Some(3));
                assert_eq!(r.through_seq, None);
            }
            other => panic!("{other:?}"),
        }
        assert!(parse(&["replay"]).is_err());
        let cli = parse(&["inbox", "--state", "all"]).unwrap();
        assert!(
            matches!(cli.command, Some(Command::Inbox(InboxArgs { ref state, action: None })) if state == "all")
        );
        let cli = parse(&["inbox", "reject", "ap-1", "-m", "too risky"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Inbox(InboxArgs {
                action: Some(InboxAction::Reject { .. }),
                ..
            }))
        ));
    }

    #[test]
    fn daemon_subcommands() {
        for sub in ["start", "stop", "status", "ping", "run"] {
            assert!(parse(&["daemon", sub]).is_ok(), "{sub}");
        }
        assert!(parse(&["daemon"]).is_err());
        assert!(parse(&["daemon", "explode"]).is_err());
    }

    #[test]
    fn unknown_flags_are_usage_errors() {
        let err = parse(&["status", "--bogus"]).unwrap_err();
        assert_eq!(err.exit_code(), 2);
    }
}
