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
pub enum ProjectAction {
    Add { path: PathBuf },
}

#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Register a local Git project.
    Project {
        #[command(subcommand)]
        action: ProjectAction,
    },
    /// Daemon/protocol health, autonomy, workflows and pending decisions.
    Status(StatusArgs),
    /// Manage the local tammad daemon.
    Daemon {
        #[command(subcommand)]
        action: DaemonAction,
    },
    /// Pending decisions and workflow inbox items.
    Inbox(InboxArgs),
    /// Show or set the autonomy dial (0-100).
    Dial(DialArgs),
    /// Provider instances, health and quota windows.
    Accounts(AccountsArgs),
    /// 5h / weekly / monthly usage and limits per account.
    Quotas(QuotasArgs),
    /// Usage & limits widget snapshot for OS widgets (macOS, Windows).
    Widget {
        #[command(subcommand)]
        action: WidgetAction,
    },
    /// Spend ledger (actual / estimated / imputed) and configured budget caps.
    Cost(CostArgs),
    /// What Tamma keeps on this computer and how much room each part takes.
    Storage(StorageArgs),
    /// Search, recall, and reindex Tamma's local multi-provider context store (Store B).
    Context {
        #[command(subcommand)]
        action: ContextAction,
    },
    /// Workflows and the durable thread tree.
    #[command(visible_alias = "thread")]
    Threads(ThreadsArgs),
    /// Read-only replay of a workflow's DCB event history.
    Replay(ReplayArgs),
    /// Where a run's time went: phases and steps, waits, repairs, delays, and each turn's
    /// agent, account and model (read-only, from the event store).
    Timing(TimingArgs),
    /// Export selected decision batches as a local, anonymized evaluation corpus.
    ExportDecisions {
        /// Private JSON index of consenting operations and their labels.
        #[arg(long)]
        index: PathBuf,
        /// Confirm permission to export these selected observations.
        #[arg(long)]
        consent: bool,
    },
    /// List shell commands Tamma could not read (unknown, opaque or unmapped), by shape and count.
    WatchCommands {
        /// Read exported `events.json` files instead of the local event store.
        #[arg(long)]
        from: Vec<PathBuf>,
    },
    /// Start or attach to the daemon-backed engine (interactive TUI by default).
    Start(StartArgs),
    /// List available workflow definitions (ids for `tamma run -d <ID>`).
    Definitions,
    /// Start a workflow headlessly (scripting parity with the TUI workflow selector).
    Run(RunArgs),
    /// Message a project's Orchestrator, read chat history, or inspect/dismiss start proposals.
    #[command(after_help = CHAT_EXAMPLES)]
    Chat(ChatArgs),
    /// Cancel a running workflow (asks for confirmation unless `--yes`).
    Stop(StopArgs),
    /// Committed event log, optionally following live events.
    Logs(LogsArgs),
    /// Layered configuration (builtin → global → repo → local).
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Import a signed legacy Tamma archive into this state root.
    Import(ImportArgs),
    /// Pair a mobile device with this daemon (requires daemon `saqr` support).
    Pair(PairArgs),
    /// Paired devices.
    Devices {
        #[command(subcommand)]
        action: DevicesAction,
    },
    /// Native Tamma Lawh pages, decisions and comments.
    Lawh {
        #[command(subcommand)]
        action: LawhAction,
    },
    /// Hand the live workflow to another surface without restarting it.
    Handoff {
        #[command(subcommand)]
        target: HandoffTarget,
    },
    /// Attach this terminal to a live workflow (Desktop "Open in terminal").
    Attach(AttachArgs),
    /// Open TammaDesktop on a workflow (or the inbox).
    Desktop(DesktopArgs),
    /// Flow definitions: check a folder of them, or print this engine's catalog. Runs offline,
    /// with no daemon and no state root.
    Flow {
        #[command(subcommand)]
        action: FlowAction,
    },
    /// Tamma AI (paid): mode switch, sign-in, device key and remote Brain workflow runs.
    /// Free mode (the default) keeps everything local and never contacts the Brain.
    Ai {
        #[command(subcommand)]
        action: AiAction,
    },
    /// Serve governed control-plane tools over MCP stdio using the running daemon.
    Mcp(McpArgs),
    /// Keep secrets out of Git: the pre-commit check and its hook.
    Secrets {
        #[command(subcommand)]
        action: SecretsAction,
    },
    /// Set up a new, empty data folder without Tamma Desktop (benchmark kits, CI): seat
    /// sign-in, the Fast-decisions key and consent, the automation level, rankings, the
    /// tutorial and Tamma AI, and answer approvals. Only in a folder marked by `tamma
    /// unattended init`; never the default ~/.tamma.
    #[command(after_help = UNATTENDED_EXIT_CODES)]
    Unattended {
        #[command(subcommand)]
        action: UnattendedAction,
    },
    /// The checks Tamma's Git hooks run. Git runs these; there is no need to run them by hand.
    #[command(hide = true)]
    Hook {
        #[command(subcommand)]
        action: HookAction,
    },
    /// The pre-commit hooks Tamma installs in your projects to block secret files.
    Hooks {
        #[command(subcommand)]
        action: HooksAction,
    },
}

#[derive(Debug, Subcommand)]
pub enum HookAction {
    /// Stop a commit whose staged files look like secrets (names only, never contents).
    PreCommit,
}

#[derive(Debug, Subcommand)]
pub enum HooksAction {
    /// Remove Tamma's pre-commit hook from every project, leaving your own hook lines. Run it
    /// before you move Tamma to the Trash on macOS; the Windows uninstaller runs it for you.
    Remove {
        /// Every project's hook (required).
        #[arg(long)]
        all: bool,
    },
}

/// What a parse error of `tamma unattended …` says instead of clap's message (which quotes
/// the offending argument, possibly a secret: `--token-stdin=<secret>`).
pub const UNATTENDED_PARSE_ERROR: &str = "invalid arguments for `tamma unattended`; secrets are \
     never accepted on the command line (see `tamma unattended --help`)";

/// Whether a parse error must be replaced by [`UNATTENDED_PARSE_ERROR`]: any real error (not
/// `--help` / `--version`) in an invocation that names `unattended`.
pub fn hides_parse_errors(args: &[std::ffi::OsString], e: &clap::Error) -> bool {
    use clap::error::ErrorKind;
    !matches!(
        e.kind(),
        ErrorKind::DisplayHelp
            | ErrorKind::DisplayVersion
            | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
    ) && args.iter().skip(1).any(|a| a == "unattended")
}

/// Exit codes of `tamma unattended …` (shown in its `--help`).
pub const UNATTENDED_EXIT_CODES: &str = "\
Secrets are read from a file (--*-file PATH) or stdin (--*-stdin), the Fast-decisions key also
from TAMMA_JEV_KEY; never from the command line. They go to the daemon, which stores them where
Tamma Desktop does; they are never printed or logged.

Exit codes:
  0   success
  9   refused: not an unattended data folder (or the default ~/.tamma), or setup is
      closed because an agent has run (answering approvals stays open)
  4   bad seat token, enrollment code or Fast-decisions key
  13  network error (the key could not be checked)
  14  OS keychain unavailable
  3   the project's Tamma settings have errors (jev-reasoning on)
  6   no project has that id (jev-reasoning)
  2   usage error, including a secret given on the command line
  5   daemon unavailable";

#[derive(Debug, Subcommand)]
pub enum UnattendedAction {
    /// Mark the data folder (--home or TAMMA_HOME) unattended. It must be new or empty and
    /// must not be the default ~/.tamma.
    #[command(after_help = UNATTENDED_EXIT_CODES)]
    Init,
    /// Sign in with a seat token (free or paid seat).
    #[command(after_help = UNATTENDED_EXIT_CODES)]
    Signin {
        /// Read the seat token from this file.
        #[arg(long, value_name = "PATH", conflicts_with = "token_stdin")]
        token_file: Option<PathBuf>,
        /// Read the seat token from stdin.
        #[arg(long)]
        token_stdin: bool,
        /// Refused: a secret is never accepted on the command line.
        #[arg(hide = true, trailing_var_arg = true, allow_hyphen_values = true)]
        argv_secret: Vec<String>,
    },
    /// Sign in an owner-made test seat on this machine with its one-time enrollment code (no
    /// browser). The device key is made here and never leaves this data folder.
    #[command(after_help = UNATTENDED_EXIT_CODES)]
    Enroll {
        /// Read the enrollment code from this file.
        #[arg(long, value_name = "PATH", conflicts_with = "code_stdin")]
        code_file: Option<PathBuf>,
        /// Read the enrollment code from stdin.
        #[arg(long)]
        code_stdin: bool,
        /// A name for this device on the admin page (1-64 printable characters).
        #[arg(long, value_name = "NAME")]
        label: Option<String>,
        /// Refused: a secret is never accepted on the command line.
        #[arg(hide = true, trailing_var_arg = true, allow_hyphen_values = true)]
        argv_secret: Vec<String>,
    },
    /// Store the Fast-decisions (Jev) API key in the OS keychain and check it.
    #[command(after_help = UNATTENDED_EXIT_CODES)]
    DecisionsKey {
        /// Read the key from this file.
        #[arg(long, value_name = "PATH", conflicts_with = "key_stdin")]
        key_file: Option<PathBuf>,
        /// Read the key from stdin. Without either flag the key comes from TAMMA_JEV_KEY.
        #[arg(long)]
        key_stdin: bool,
        /// Store the key without checking it against the Fast-decisions service.
        #[arg(long)]
        no_verify: bool,
        /// Refused: a secret is never accepted on the command line.
        #[arg(hide = true, trailing_var_arg = true, allow_hyphen_values = true)]
        argv_secret: Vec<String>,
    },
    /// Give Fast-decisions consent: Fast decisions sends real code and text from your work
    /// to TypeSafe, under TypeSafe's published data terms. Secrets and secret files are never
    /// sent.
    #[command(after_help = UNATTENDED_EXIT_CODES)]
    DecisionsConsent,
    /// Set the automation level (0-100), as Tamma Desktop's automation dial does.
    #[command(after_help = UNATTENDED_EXIT_CODES)]
    AutomationLevel {
        /// The automation level.
        #[arg(value_name = "0-100")]
        level: u32,
    },
    /// Save the suggested account and model order for every kind of work without one.
    #[command(after_help = UNATTENDED_EXIT_CODES)]
    Ranking {
        /// Accept the suggested order (the only choice here).
        #[arg(long, required = true)]
        accept_suggested: bool,
    },
    /// Mark the automation tutorial finished, as finishing it in Tamma Desktop does.
    #[command(after_help = UNATTENDED_EXIT_CODES)]
    Tutorial {
        /// Finish the tutorial (the only choice here).
        #[arg(long, required = true)]
        complete: bool,
        /// The starting automation level it sets (default: the current level).
        #[arg(long, value_name = "0-100")]
        level: Option<u32>,
    },
    /// Turn Tamma AI (the paid remote workflow Brain) on or off for this data folder.
    #[command(after_help = UNATTENDED_EXIT_CODES)]
    BrainConfigure {
        #[arg(long, value_enum, value_name = "on|off")]
        tamma_ai: OnOff,
    },
    /// Choose the Tamma AI engine a paid seat's runs use, as Settings → Tamma AI does: the full
    /// Brain (the default) or Tamma AI Lite. A free seat always uses Lite. Runs already started
    /// stay on their engine.
    #[command(after_help = UNATTENDED_EXIT_CODES)]
    Engine {
        #[arg(value_enum, value_name = "lite|full")]
        engine: TammaAiEngine,
    },
    /// Accept the Tamma AI cloud workflow notice (workflow consent).
    #[command(after_help = UNATTENDED_EXIT_CODES)]
    WorkflowConsent,
    /// Let a project's Tamma ask Jev (Fast decisions) while it reasons, as the switch in
    /// Tamma Desktop's Settings → Projects does. Jev still answers only with Fast-decisions
    /// consent and a key.
    #[command(after_help = UNATTENDED_EXIT_CODES)]
    JevReasoning {
        /// The project's id (`tamma project add <path>` prints it).
        #[arg(long, value_name = "ID")]
        project: String,
        #[arg(value_enum, value_name = "on|off")]
        state: OnOff,
    },
    /// List or answer what is waiting for a person: tool approvals and workflow gates (push,
    /// pull request, merge). Also after runs have started.
    #[command(after_help = UNATTENDED_EXIT_CODES)]
    Approvals {
        #[command(subcommand)]
        action: UnattendedApprovalsAction,
    },
    /// Approve Tamma's proposal to start a run, as Start on its card in Tamma Desktop does.
    /// The proposal id is in the chat's answer (`proposal_id`). Also after runs have started.
    #[command(after_help = UNATTENDED_EXIT_CODES)]
    ApproveStart {
        /// The project the proposal belongs to.
        #[arg(long, value_name = "ID")]
        project: String,
        /// The proposal's id (positional form).
        #[arg(value_name = "PROPOSAL")]
        proposal: Option<String>,
        /// The proposal's id (flag form of PROPOSAL).
        #[arg(long = "proposal", value_name = "ID", conflicts_with = "proposal")]
        proposal_flag: Option<String>,
    },
}

/// A Tamma AI engine (`tamma unattended engine`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum TammaAiEngine {
    Lite,
    Full,
}

impl TammaAiEngine {
    pub const fn as_str(self) -> &'static str {
        match self {
            TammaAiEngine::Lite => "lite",
            TammaAiEngine::Full => "full",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum OnOff {
    On,
    Off,
}

#[derive(Debug, Subcommand)]
pub enum UnattendedApprovalsAction {
    /// What is waiting for an answer.
    #[command(after_help = UNATTENDED_EXIT_CODES)]
    List,
    /// Allow, deny or revise one waiting approval (its id from `list`). `list` shows the
    /// answers each card takes: a review escalation card (the review rounds ran out) takes
    /// `revise -m <feedback>` (one more fix round) or `deny` (stop the work), never `allow`.
    #[command(after_help = UNATTENDED_EXIT_CODES)]
    Answer {
        /// The approval's id, as `list` shows it.
        id: String,
        #[arg(value_enum)]
        decision: ApprovalAnswer,
        /// Why (recorded with a denial). With `revise`, the feedback to send (required). For a
        /// test command card, the command to confirm with `allow` (one `list` suggested, or
        /// another): it is never taken without it.
        #[arg(long, short = 'm', visible_alias = "message")]
        reason: Option<String>,
    },
}

/// An answer to a waiting approval (`tamma unattended approvals answer`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum ApprovalAnswer {
    Allow,
    Deny,
    /// Ask for a revision with feedback (`-m`), as Request revision on the card does.
    Revise,
}

impl ApprovalAnswer {
    pub const fn as_str(self) -> &'static str {
        match self {
            ApprovalAnswer::Allow => "allow",
            ApprovalAnswer::Deny => "deny",
            ApprovalAnswer::Revise => "revise",
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum SecretsAction {
    /// Fails when the staged changes add a secret file (.env…) or a secret Tamma saved.
    CheckStaged,
    /// Adds `tamma secrets check-staged` as this repository's pre-commit hook.
    InstallHook,
}

#[derive(Debug, Args)]
pub struct McpArgs {
    /// Tool profile (read_only or agent) or comma-separated allowlist. TAMMA_MCP_TOOLS narrows the selection.
    #[arg(long, value_name = "LIST")]
    pub tools: Option<String>,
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
    /// Stop (if running) and start tammad again, picking up the installed build.
    Restart,
    /// Report whether tammad is running (exit 5 when it is not).
    Status,
    /// Round-trip `daemon.ping` and report latency.
    Ping,
    /// Print the daemon's structured log (redacted JSON lines).
    Logs {
        /// Number of trailing lines to print.
        #[arg(long, short = 'n', default_value_t = 50, value_name = "N")]
        lines: usize,
        /// Keep printing new lines as they are written (Ctrl-C to stop).
        #[arg(long, short = 'f')]
        follow: bool,
    },
    /// Run the daemon in the foreground (the embedded tammad entry mode).
    Run {
        /// Mirror structured logs to stderr.
        #[arg(long)]
        log_stderr: bool,
        /// Read the Tamma Desktop session secret from stdin (the same as `tammad
        /// --user-session-stdin`): settings that only Desktop may change are then accepted
        /// from clients that present it.
        #[arg(long)]
        user_session_stdin: bool,
    },
}

#[derive(Debug, Args)]
pub struct InboxArgs {
    /// State pill: one of `pending` (default), `accepted`, `revision_requested`, `rejected`,
    /// `escalated`, `resolved`, `cancelled`, `expired`, `failed`, `all` — or an exact status.
    #[arg(long, default_value = "pending", value_name = "PILL")]
    pub state: String,

    #[command(subcommand)]
    pub action: Option<InboxAction>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RespondOption {
    Accept,
    Revise,
    Reject,
    Escalate,
}

impl RespondOption {
    /// Wire value of `task.respond.response`.
    pub fn wire(self) -> &'static str {
        match self {
            RespondOption::Accept => "accept",
            RespondOption::Revise => "request_revision",
            RespondOption::Reject => "reject",
            RespondOption::Escalate => "escalate",
        }
    }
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
    /// Resolve a Task View item (revision-checked, first completion wins).
    Respond {
        /// Task id.
        id: String,
        /// The decision to record.
        #[arg(long, value_enum)]
        option: RespondOption,
        /// Feedback (required for `revise` / `reject`) or the escalation reason.
        #[arg(long, short = 'm')]
        feedback: Option<String>,
        /// Revision you reviewed (compare-and-swap; default: the current revision).
        #[arg(long, value_name = "N")]
        revision: Option<i64>,
    },
}

#[derive(Debug, Args)]
pub struct DialArgs {
    /// New autonomy value.
    #[arg(value_parser = clap::value_parser!(u8).range(0..=100), value_name = "0-100")]
    pub value: Option<u8>,

    /// Show the effective value and its provenance (the default without VALUE).
    #[arg(long, conflicts_with = "value")]
    pub show: bool,
}

#[derive(Debug, Args)]
pub struct AccountsArgs {
    /// Include session/weekly/monthly usage windows.
    #[arg(long)]
    pub usage: bool,

    #[command(subcommand)]
    pub action: Option<AccountsAction>,
}

#[derive(Debug, Subcommand)]
pub enum AccountsAction {
    /// Check binary, isolated profile, sign-in and endpoint, with the next setup steps.
    Setup {
        /// Provider instance id.
        id: String,
    },
    /// Sign in with the provider's official login flow, in the account's isolated profile.
    Login {
        /// Provider instance id.
        id: String,
        /// Return right after starting (poll later with `tamma accounts login <id> --status`).
        #[arg(long, conflicts_with = "status")]
        no_wait: bool,
        /// Only report the latest sign-in attempt; never starts one.
        #[arg(long)]
        status: bool,
        /// Give up waiting after this many seconds (the sign-in keeps running in the daemon).
        #[arg(long, default_value_t = 900, value_name = "SECS")]
        timeout: u64,
    },
    /// Show the account's model catalog; `--refresh` asks the provider for it explicitly.
    Models {
        /// Provider instance id.
        id: String,
        #[arg(long)]
        refresh: bool,
    },
    /// Run one quiet quota probe and print the Tier 1 / 2 / 3 windows.
    Probe {
        /// Provider instance id.
        id: String,
    },
}

#[derive(Debug, Args)]
pub struct QuotasArgs {
    /// Limit to one provider instance.
    #[arg(long, value_name = "ID")]
    pub instance: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum WidgetAction {
    /// Output the content-free WidgetSnapshotV1 payload (refreshes cache when --refresh is set).
    Snapshot(WidgetSnapshotArgs),
}

#[derive(Debug, Args)]
pub struct WidgetSnapshotArgs {
    /// Request a quiet (non-model) probe of stale accounts before emitting the snapshot.
    #[arg(long)]
    pub refresh: bool,
}

#[derive(Debug, Args)]
pub struct CostArgs {
    /// Budget scope (e.g. `global`, `provider:<id>`, `workflow:<id>`).
    #[arg(long, value_name = "SCOPE")]
    pub scope: Option<String>,
}

#[derive(Debug, Args)]
pub struct StorageArgs {
    #[command(subcommand)]
    pub action: Option<StorageAction>,
}

#[derive(Debug, Subcommand)]
pub enum StorageAction {
    /// Measure everything again, in the background.
    Refresh,
    /// Clear one expendable row (`tamma storage` lists them). Shows what goes first.
    Clear {
        /// The section, e.g. `logs`.
        section: String,
        /// The row, e.g. `old_logs` or `worktree:<id>`.
        row: String,
        /// Skip the confirmation (required when stdin is not a terminal or with --json).
        #[arg(long, short = 'y')]
        yes: bool,
    },
}

#[derive(Debug, Args)]
pub struct ThreadsArgs {
    #[command(subcommand)]
    pub action: Option<ThreadsAction>,
}

#[derive(Debug, Subcommand)]
pub enum ThreadsAction {
    /// Send a user message.
    Send {
        thread_id: String,
        text: String,
        #[arg(long,default_value="auto",value_parser=["auto","queue","steer","restart"])]
        mode: String,
    },
    /// Wait for a thread or workflow to settle, with a deadline in milliseconds.
    Wait {
        /// Thread or workflow id.
        thread_id: String,
        #[arg(long,default_value_t=120000,value_parser=clap::value_parser!(u64).range(1000..=600000))]
        timeout: u64,
    },
    /// Workflows and durable threads (the default).
    List,
    /// The delegation or stage tree under one thread or workflow.
    Tree {
        /// Root thread or workflow id.
        thread_id: String,
    },
    /// Delegate a task to a child thread.
    Delegate {
        /// Parent thread id.
        parent: String,
        /// Role of the child (e.g. `implementer`, `reviewer`).
        #[arg(long)]
        role: String,
        /// Task for the child.
        #[arg(long)]
        task: String,
        /// Optional child title.
        #[arg(long)]
        title: Option<String>,
        /// Workspace isolation (`shared` or `worktree`).
        #[arg(long)]
        isolation: Option<String>,
    },
    /// Steer a running thread (delivered at the next safe point).
    Steer {
        /// Thread id.
        thread_id: String,
        /// Steering text.
        text: String,
    },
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

#[derive(Debug, Args)]
pub struct TimingArgs {
    /// Workflow (run) id.
    pub workflow_id: String,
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
pub struct RunArgs {
    /// Workflow definition id (e.g. `adl.issue-to-pr`; list with `tamma definitions` or `--list-definitions`).
    #[arg(long, short = 'd', value_name = "ID")]
    pub definition: Option<String>,
    /// List available workflow definitions and exit (same as `tamma definitions`).
    #[arg(long)]
    pub list_definitions: bool,
    /// Human title.
    #[arg(long)]
    pub title: Option<String>,
    /// Brief / prompt for the workflow.
    #[arg(long)]
    pub brief: Option<String>,
    /// Repository path the workflow operates on.
    #[arg(long, value_name = "DIR")]
    pub repo: Option<PathBuf>,
    /// A test command to suggest, e.g. --test-command "node --test". It is only offered on
    /// the project's test command card: the person confirms the command in Tamma Desktop.
    #[arg(long, num_args=1.., value_name="ARG")]
    pub test_command: Vec<String>,
    /// Lint command and arguments, e.g. --lint-command "cargo clippy --all-targets".
    #[arg(long, num_args=1.., value_name="ARG")]
    pub lint_command: Vec<String>,
    /// Issue id to work on.
    #[arg(long, value_name = "ID")]
    pub issue: Option<String>,
    /// Validate and plan without executing.
    #[arg(long)]
    pub dry_run: bool,
    /// Return right after starting instead of waiting for the workflow to pause or finish.
    #[arg(long, visible_alias = "detach")]
    pub no_wait: bool,
    /// Nobody can answer a card for this run (unattended): without a confirmed test command
    /// it ends not done (exit 8) instead of waiting on the person's card.
    #[arg(long)]
    pub no_person: bool,
}

/// Usage examples shown at the bottom of `tamma chat --help`.
pub const CHAT_EXAMPLES: &str = "\
Examples:
  # Send a message to a project's Orchestrator
  tamma chat --project default \"Fix the failing unit test\"

  # Send a message and read machine-readable JSON (reply, proposal_id, workflow_id)
  tamma chat --project default --json \"Fix the failing unit test\"

  # Approve a start proposal returned by chat (unattended data folder)
  tamma unattended approve-start --project default --proposal <proposal_id>

  # Confirm check commands directly in chat
  tamma chat --project default \"yes\" --json

  # Read recent chat history or check Orchestrator status
  tamma chat --project default --history --limit 20
  tamma chat --project default --status";

#[derive(Debug, Args)]
pub struct ChatArgs {
    /// Project id (default: the sole registered project, a unique cwd match, or `default` when none are registered).
    #[arg(long, short = 'p', value_name = "ID")]
    pub project: Option<String>,

    /// Message text to send to the project's Orchestrator.
    #[arg(value_name = "TEXT")]
    pub text: Option<String>,

    /// Message text to send (alternative to the positional TEXT argument).
    #[arg(long, short = 'm', value_name = "TEXT", conflicts_with = "text")]
    pub message: Option<String>,

    /// Read the message text from stdin.
    #[arg(long, conflicts_with_all = ["text", "message"])]
    pub stdin: bool,

    /// Idempotency key for `orc.chat` (retrying with the same id replays the previous answer).
    #[arg(
        long,
        value_name = "ID",
        conflicts_with_all = ["history", "status", "proposal", "dismiss_proposal"]
    )]
    pub command_id: Option<String>,

    /// Run id this turn's usage counts toward (e.g. a benchmark run spanning several turns).
    #[arg(
        long,
        value_name = "ID",
        conflicts_with_all = ["history", "status", "proposal", "dismiss_proposal"]
    )]
    pub run_id: Option<String>,

    /// Show recent Orchestrator chat history for the project instead of sending a message.
    #[arg(
        long,
        conflicts_with_all = ["text", "message", "stdin", "status", "proposal", "dismiss_proposal"]
    )]
    pub history: bool,

    /// Maximum number of history entries to return with `--history`.
    #[arg(long, default_value_t = 50, value_name = "N")]
    pub limit: usize,

    /// Show the Orchestrator's status for the project (or all projects when `--project` is omitted).
    #[arg(
        long,
        conflicts_with_all = ["text", "message", "stdin", "history", "proposal", "dismiss_proposal"]
    )]
    pub status: bool,

    /// Inspect a pending start proposal by id (`orc.start_proposal`).
    #[arg(
        long,
        value_name = "PROPOSAL_ID",
        conflicts_with_all = ["text", "message", "stdin", "history", "status", "dismiss_proposal"]
    )]
    pub proposal: Option<String>,

    /// Dismiss a pending start proposal by id (`orc.dismiss_start`).
    #[arg(
        long,
        value_name = "PROPOSAL_ID",
        conflicts_with_all = ["text", "message", "stdin", "history", "status", "proposal"]
    )]
    pub dismiss_proposal: Option<String>,
}

#[derive(Debug, Args)]
pub struct StopArgs {
    /// Workflow to cancel.
    pub workflow_id: String,
    /// Skip the interactive confirmation (required when stdin is not a terminal).
    #[arg(long, short = 'y')]
    pub yes: bool,
    /// Reason recorded in the audit trail.
    #[arg(long)]
    pub reason: Option<String>,
}

#[derive(Debug, Args)]
pub struct LogsArgs {
    /// Only events of this workflow.
    #[arg(long, value_name = "ID")]
    pub workflow: Option<String>,
    /// Exclusive lower bound (default: the last `--tail` events).
    #[arg(long, value_name = "N")]
    pub after_seq: Option<u64>,
    /// How many recent events to print before following.
    #[arg(long, default_value_t = 50, value_name = "N")]
    pub tail: u64,
    /// Keep streaming live events (JSON lines with `--json`) until Ctrl-C.
    #[arg(long, short = 'f')]
    pub follow: bool,
}

#[derive(Debug, Subcommand)]
pub enum ConfigAction {
    /// The effective merged configuration.
    Resolve {
        /// Repository whose `.tamma` layer participates.
        #[arg(long, value_name = "DIR")]
        repo: Option<PathBuf>,
        /// Only one top-level section.
        #[arg(long)]
        section: Option<String>,
    },
    /// Every layer with its provenance.
    Layers {
        #[arg(long, value_name = "DIR")]
        repo: Option<PathBuf>,
    },
    /// Validate the merged config, or a candidate TOML file.
    Validate {
        #[arg(long, value_name = "DIR")]
        repo: Option<PathBuf>,
        /// Candidate `config.toml` to validate instead of the live layers.
        #[arg(long, value_name = "FILE")]
        file: Option<PathBuf>,
    },
    /// Set one key in the local (or repo) layer. VALUE is parsed as JSON, else as a string.
    Set {
        /// Dotted key path, e.g. `autonomy.dial`.
        path: String,
        /// New value.
        value: String,
        /// Layer to write (`local` default, or `repo`).
        #[arg(long)]
        scope: Option<String>,
        #[arg(long, value_name = "DIR")]
        repo: Option<PathBuf>,
        /// Compare-and-swap generation from `config resolve`.
        #[arg(long, value_name = "N")]
        expected_generation: Option<i64>,
    },
}

#[derive(Debug, Args)]
pub struct ImportArgs {
    /// Signed legacy archive.
    pub archive: PathBuf,
    /// Verify and plan without writing.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct PairArgs {
    /// Print the one-time pairing payload (sensitive while valid).
    #[arg(long)]
    pub show_payload: bool,
}

#[derive(Debug, Subcommand)]
pub enum DevicesAction {
    /// Paired devices (non-secret metadata only).
    List,
    /// Approve a pending pairing request (after comparing the code shown on the phone).
    Approve {
        /// Pairing request id or the requesting device id (see `tamma devices list`).
        /// Base64url ids may start with `-`, so hyphen-leading values are accepted here.
        #[arg(allow_hyphen_values = true)]
        id: String,
        /// The 4-character code the phone shows; a mismatch rejects the request.
        #[arg(long)]
        sas: Option<String>,
    },
    /// Revoke a device and invalidate its remote sessions.
    Revoke {
        /// Device id (base64url; may start with `-`).
        #[arg(allow_hyphen_values = true)]
        id: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum AiAction {
    /// Mode (Free / Tamma AI), Brain URL, device id + thumbprint and sign-in state.
    Status,
    /// Turn Tamma AI on (remote multi-stage workflows via the cloud Brain).
    Enable,
    /// Turn Tamma AI off: back to the Basic Local Orchestrator, zero cloud calls.
    Disable,
    /// Sign in to Tamma Desktop. By default this starts the browser sign-in: open the printed
    /// link, confirm the code, and the daemon receives the seat itself (nothing secret ever
    /// passes through this terminal). For headless / CI use, `--token-stdin` (or the
    /// `TAMMA_SEAT_JWT` environment variable) stores a seat value directly — never from an
    /// argument, so it cannot leak through the process list or shell history.
    Login {
        /// Read the seat sign-in value from stdin (headless / CI).
        #[arg(long, conflicts_with_all = ["no_wait", "status", "label"])]
        token_stdin: bool,
        /// Start the browser sign-in and return right away (check with `--status`).
        #[arg(long, conflicts_with = "status")]
        no_wait: bool,
        /// Only report the latest browser sign-in; never starts one.
        #[arg(long)]
        status: bool,
        /// Device label shown on the approval page.
        #[arg(long)]
        label: Option<String>,
        /// Give up waiting after this many seconds (the sign-in keeps running in the daemon).
        #[arg(long, default_value_t = 900, value_name = "SECS")]
        timeout: u64,
    },
    /// Sign out: revoke the refresh value at the identity portal and remove the session.
    Logout,
    /// This device's Tamma AI key.
    Device {
        #[command(subcommand)]
        action: AiDeviceAction,
    },
    /// Remote Brain workflow runs (server-side playbooks only).
    Run {
        #[command(subcommand)]
        action: AiRunAction,
    },
}

#[derive(Debug, Subcommand)]
pub enum AiDeviceAction {
    /// Register this device's key with Tamma AI.
    Register {
        /// Human-readable device label.
        #[arg(long)]
        label: Option<String>,
    },
    /// Revoke a device (default: this one).
    Revoke {
        /// Device id to revoke (may start with `-`).
        #[arg(long, allow_hyphen_values = true)]
        device_id: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum AiRunAction {
    /// Start a server-side playbook for an issue.
    Start {
        /// Server-side workflow (playbook) id, e.g. `feature.v1`.
        workflow_id: String,
        /// Issue title.
        #[arg(long)]
        title: String,
        /// Issue summary.
        #[arg(long)]
        summary: Option<String>,
        /// Issue label (repeatable).
        #[arg(long = "label", value_name = "LABEL")]
        labels: Vec<String>,
        /// Accepted for compatibility. Repository language stays local.
        #[arg(long)]
        language: Option<String>,
        /// Wait for the run (and its sub-workflows) to finish.
        #[arg(long)]
        wait: bool,
        /// Nobody can answer a card for this run (unattended): when the project has no
        /// confirmed test command, the run ends not done instead of asking.
        #[arg(long)]
        no_person: bool,
    },
    /// One run's opaque status and its child sub-workflows.
    Status { run_id: String },
    /// Recent remote runs.
    List {
        #[arg(long, value_name = "N")]
        limit: Option<u32>,
    },
    /// Cancel a live run.
    Cancel { run_id: String },
    /// Questions and approvals a run (or one of its child runs) is waiting on; every paused
    /// run's when no run id is given.
    Pending { run_id: Option<String> },
    /// Answer one waiting question or approval. Only ids go on the command line: any answer
    /// text comes from `--answer-file` or `--answer-stdin` and is sent to Tamma AI only.
    Respond {
        /// The run (or child run) that is waiting.
        run_id: String,
        /// The wait id shown by `tamma ai run pending`.
        wait_id: String,
        /// The chosen option id.
        choice: String,
        /// Read the answer text from this file.
        #[arg(long, value_name = "PATH", conflicts_with = "answer_stdin")]
        answer_file: Option<PathBuf>,
        /// Read the answer text from stdin.
        #[arg(long)]
        answer_stdin: bool,
        /// Record the answer as given by an automation (`auto`) instead of a person (`user`).
        #[arg(long, value_enum, default_value_t = AnsweredByArg::User)]
        answered_by: AnsweredByArg,
    },
    /// Every Fast-decisions (Jev) call of a run: point, mode, answer (ids and probabilities
    /// only), whether it changed the outcome, tokens and cost. Read from this computer.
    JevCalls { run_id: String },
    /// A run's events from Tamma AI (ids and outcomes only).
    Events {
        run_id: String,
        /// Only events after this sequence number.
        #[arg(long, value_name = "SEQ")]
        after: Option<u32>,
    },
}

/// Who answered a waiting run (recorded by Tamma AI for audit only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum AnsweredByArg {
    User,
    Auto,
}

#[derive(Debug, Subcommand)]
pub enum LawhAction {
    /// Published pages.
    Pages {
        /// Workspace id or slug (default: personal).
        #[arg(long)]
        workspace: Option<String>,
        /// Filter by page status.
        #[arg(long)]
        status: Option<String>,
        #[arg(long, value_name = "N")]
        limit: Option<u32>,
    },
    /// Decisions across readable projects (or one page).
    Decisions {
        #[arg(long)]
        workspace: Option<String>,
        /// Only this page.
        #[arg(long)]
        page: Option<String>,
        /// Filter by decision status (e.g. `open`).
        #[arg(long)]
        status: Option<String>,
    },
    /// Answer a decision (compare-and-swap on revision and answer sequence).
    Answer {
        /// Decision id.
        decision_id: String,
        /// Option to choose.
        #[arg(long)]
        option: String,
        #[arg(long)]
        workspace: Option<String>,
        /// Notes attached to the answer.
        #[arg(long)]
        notes: Option<String>,
        /// Revision you reviewed (default: current).
        #[arg(long, value_name = "N")]
        revision: Option<i64>,
        /// Last answer sequence you observed (default: current).
        #[arg(long, value_name = "N")]
        expected_seq: Option<i64>,
    },
    /// Comment threads on a page.
    Comments {
        /// Page id.
        page: String,
        #[arg(long)]
        workspace: Option<String>,
    },
}

/// Canvas mode Desktop should open on after a handoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum HandoffTab {
    Thread,
    Pr,
    Diff,
    Lawh,
    Terminal,
}

impl HandoffTab {
    pub fn as_str(self) -> &'static str {
        match self {
            HandoffTab::Thread => "thread",
            HandoffTab::Pr => "pr",
            HandoffTab::Diff => "diff",
            HandoffTab::Lawh => "lawh",
            HandoffTab::Terminal => "terminal",
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum HandoffTarget {
    /// Focus TammaDesktop on the same live workflow at the current cursor.
    Desktop {
        /// Workflow to hand off.
        workflow_id: String,
        /// Canvas mode to open.
        #[arg(long, value_enum, default_value = "thread")]
        tab: HandoffTab,
        /// Hand off at this cursor instead of the workflow's current head.
        #[arg(long, value_name = "SEQ")]
        cursor: Option<u64>,
        /// Print the deep link without launching Desktop.
        #[arg(long)]
        no_launch: bool,
    },
}

#[derive(Debug, Args)]
pub struct AttachArgs {
    /// Workflow to attach to.
    pub workflow_id: String,
    /// Resume the stream after this sequence (no events at or before it are replayed twice).
    #[arg(long, value_name = "SEQ")]
    pub cursor: Option<u64>,
    /// Claim an unheld workflow terminal lease for the session.
    #[arg(long, value_name = "TERMINAL_ID")]
    pub pty: Option<String>,
    /// Verify the attachment and print it instead of opening the TUI.
    #[arg(long)]
    pub no_tui: bool,
}

#[derive(Debug, Clone, Subcommand)]
pub enum FlowAction {
    /// Check folders of `<id>/<major.minor.patch>.json` definitions. Exit 0: no findings;
    /// 1: findings; 2: a folder or index could not be read. Output names ids, versions,
    /// hashes and JSON pointers, never a definition's values.
    Check {
        /// Folders to check, merged (an id in two of them is a finding).
        #[arg(required = true, value_name = "FOLDER")]
        folders: Vec<PathBuf>,
        /// What was published before: a folder like the ones checked, or a store index.
        /// Repeat to merge several. Published versions must be here unchanged.
        #[arg(long, value_name = "FOLDER|INDEX")]
        against: Vec<PathBuf>,
    },
    /// Print the engine API version, the definition schema and the action catalog.
    Engine,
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
            Some(Command::Attach(a)) => !a.no_tui,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Subcommand)]
pub enum ContextAction {
    /// Full-text search across stored provider turns, tool calls, and decisions.
    Search {
        /// Free-text search query.
        query: String,
        /// Restrict to one project id (defaults to active project unless --all-projects is set).
        #[arg(long)]
        project: Option<String>,
        /// Search across every project in the local context store.
        #[arg(long)]
        all_projects: bool,
        /// Maximum number of hits to show (1-100).
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Recover structured context (working state, files touched, decisions, parent chain).
    Recall {
        /// Project id to recall context from.
        #[arg(long, default_value = "default")]
        project: String,
        /// Optional specific thread key (`t:<id>` or `w:<workflow_id>`).
        #[arg(long)]
        thread: Option<String>,
        /// Skip ancestor/previous session chain.
        #[arg(long)]
        no_parent: bool,
    },
    /// Rebuild the SQLite FTS5 search index from immutable on-disk context segments.
    Reindex {
        /// Rebuild only one project id (omit to rebuild all projects).
        #[arg(long)]
        project: Option<String>,
    },
    /// List recorded context threads for a project.
    Threads {
        /// Project id to list threads for.
        #[arg(long, default_value = "default")]
        project: String,
        /// Maximum number of threads to list.
        #[arg(long, default_value_t = 30)]
        limit: usize,
    },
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
    fn mcp_subcommand_parses_tool_allowlist() {
        let cli = parse(&[
            "--home",
            "/srv/t",
            "--no-bootstrap",
            "mcp",
            "--tools",
            "all",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Mcp(McpArgs { tools: Some(ref t) })) if t == "all"
        ));
        assert!(!cli.is_interactive());
        assert!(matches!(
            parse(&["mcp"]).unwrap().command,
            Some(Command::Mcp(McpArgs { tools: None }))
        ));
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
        assert!(parse(&["dial", "0"]).unwrap().command.is_some());
        assert!(parse(&["dial", "70"]).unwrap().command.is_some());
        assert!(parse(&["dial", "100"]).is_ok());
        for bad in ["-1", "101", "abc", "-5"] {
            let err = parse(&["dial", bad]).unwrap_err();
            assert_eq!(err.exit_code(), 2, "{bad}");
        }
        assert!(parse(&["dial", "80", "--show"]).is_err());
    }

    #[test]
    fn leading_dash_device_ids_parse_for_approve_and_revoke() {
        const ID: &str = "-abc123_XYZ";
        let approve = |args: &[&str]| match parse(args).map(|c| c.command) {
            Ok(Some(Command::Devices {
                action: DevicesAction::Approve { id, sas },
            })) => (id, sas),
            other => panic!("approve did not parse: {other:?}"),
        };
        assert_eq!(approve(&["devices", "approve", ID]), (ID.to_owned(), None));
        let (id, sas) = approve(&["devices", "approve", ID, "--sas", "K7QX"]);
        assert_eq!((id.as_str(), sas.as_deref()), (ID, Some("K7QX")));
        let (id, sas) = approve(&["--json", "devices", "approve", "--sas", "K7QX", "--", ID]);
        assert_eq!((id.as_str(), sas.as_deref()), (ID, Some("K7QX")));

        for args in [
            &["devices", "revoke", ID][..],
            &["devices", "--json", "revoke", "--", ID][..],
        ] {
            match parse(args).map(|c| c.command) {
                Ok(Some(Command::Devices {
                    action: DevicesAction::Revoke { id },
                })) => assert_eq!(id, ID),
                other => panic!("revoke did not parse: {other:?}"),
            }
        }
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
        match parse(&["timing", "wf-1"]).unwrap().command {
            Some(Command::Timing(t)) => assert_eq!(t.workflow_id, "wf-1"),
            other => panic!("{other:?}"),
        }
        assert!(parse(&["timing"]).is_err());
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
        for sub in ["start", "stop", "restart", "status", "ping", "logs", "run"] {
            assert!(parse(&["daemon", sub]).is_ok(), "{sub}");
        }
        assert!(parse(&["daemon"]).is_err());
        assert!(parse(&["daemon", "explode"]).is_err());
    }

    #[test]
    fn d1_command_families_parse() {
        let ok = [
            vec!["daemon", "restart"],
            vec!["daemon", "logs", "-n", "5"],
            vec!["definitions"],
            vec!["run", "--list-definitions"],
            vec!["run", "-d", "issue-to-pr", "--title", "x", "--dry-run"],
            vec!["run", "-d", "issue-to-pr", "--no-wait"],
            vec!["run", "-d", "issue-to-pr", "--detach"],
            vec!["stop", "wf-1", "--yes"],
            vec!["logs", "--workflow", "wf-1", "--follow"],
            vec!["config", "resolve", "--section", "autonomy"],
            vec!["config", "layers"],
            vec!["config", "validate", "--file", "/tmp/c.toml"],
            vec!["config", "set", "autonomy.dial", "90"],
            vec!["import", "/tmp/a.tar", "--dry-run"],
            vec!["threads"],
            vec!["threads", "tree", "th-1"],
            vec![
                "threads", "delegate", "th-1", "--role", "reviewer", "--task", "t",
            ],
            vec!["threads", "steer", "th-1", "focus on tests"],
            vec!["inbox", "respond", "t-1", "--option", "revise", "-m", "why"],
            vec!["quotas"],
            vec!["cost", "--scope", "global"],
            vec!["pair"],
            vec!["devices", "list"],
            vec!["devices", "revoke", "dev-1"],
            vec!["devices", "approve", "req-1", "--sas", "AB12"],
            vec!["lawh", "pages"],
            vec!["lawh", "decisions", "--status", "open"],
            vec!["lawh", "answer", "dc-1", "--option", "a"],
            vec!["lawh", "comments", "pg-1"],
            vec!["handoff", "desktop", "wf-1", "--tab", "diff", "--no-launch"],
            vec!["attach", "wf-1", "--cursor", "42", "--pty", "term-1"],
            vec!["ai", "status"],
            vec!["ai", "enable"],
            vec!["ai", "disable"],
            vec!["ai", "login", "--token-stdin"],
            vec!["ai", "login"],
            vec!["ai", "login", "--no-wait", "--label", "laptop"],
            vec!["ai", "login", "--status"],
            vec!["ai", "logout"],
            vec!["ai", "device", "register", "--label", "laptop"],
            vec!["ai", "device", "revoke", "--device-id", "dev-1"],
            vec![
                "ai",
                "run",
                "start",
                "feature.v1",
                "--title",
                "Fix",
                "--label",
                "bug",
                "--label",
                "p1",
                "--language",
                "rust",
                "--wait",
            ],
            vec!["ai", "run", "status", "run-1"],
            vec!["ai", "run", "list", "--limit", "5"],
            vec!["ai", "run", "cancel", "run-1"],
        ];
        for args in ok {
            assert!(parse(&args).is_ok(), "{args:?}");
        }
        assert!(parse(&["inbox", "respond", "t-1", "--option", "maybe"]).is_err());
        // The seat value is never accepted as an argument (process-list / history leak).
        assert!(parse(&["ai", "login", "a.b.c"]).is_err());
        assert!(parse(&["ai", "login", "--token", "x"]).is_err());
        assert!(parse(&["ai", "login", "--token-stdin", "--no-wait"]).is_err());
        assert!(parse(&["ai", "login", "--no-wait", "--status"]).is_err());
        // No custom workflow definitions: only a server-side id plus issue fields.
        assert!(parse(&[
            "ai",
            "run",
            "start",
            "feature.v1",
            "--title",
            "t",
            "--definition",
            "f.yaml"
        ])
        .is_err());
        assert!(parse(&["handoff", "desktop", "wf-1", "--tab", "bogus"]).is_err());
        assert!(parse(&["attach", "wf-1", "--cursor", "-1"]).is_err());
        assert!(parse(&["attach", "wf-1"]).unwrap().is_interactive());
        assert!(!parse(&["attach", "wf-1", "--no-tui"])
            .unwrap()
            .is_interactive());
    }

    #[test]
    fn chat_messages_and_parity_flags_parse_without_collision() {
        // Normal chat messages whose words match flag names must NEVER be misparsed.
        for word in ["yes", "status", "history", "proposal", "dismiss"] {
            let cli = parse(&["chat", "--project", "p1", word]).unwrap();
            assert!(!cli.is_interactive());
            match cli.command {
                Some(Command::Chat(args)) => {
                    assert_eq!(args.project.as_deref(), Some("p1"));
                    assert_eq!(args.text.as_deref(), Some(word));
                    assert!(!args.history);
                    assert!(!args.status);
                    assert!(args.proposal.is_none());
                    assert!(args.dismiss_proposal.is_none());
                }
                other => panic!("expected Chat for `{word}`, got {other:?}"),
            }
        }

        // Global `--json` works before or after `chat` and its arguments.
        let before = parse(&["--json", "chat", "-p", "p1", "Fix the bug"]).unwrap();
        let after = parse(&["chat", "--project", "p1", "Fix the bug", "--json"]).unwrap();
        assert!(before.json && after.json);

        // Alternative message sources: `--message` / `-m` and `--stdin`.
        match parse(&[
            "chat",
            "--project",
            "p1",
            "-m",
            "hello",
            "--command-id",
            "c1",
            "--run-id",
            "r1",
        ])
        .unwrap()
        .command
        {
            Some(Command::Chat(args)) => {
                assert_eq!(args.message.as_deref(), Some("hello"));
                assert_eq!(args.command_id.as_deref(), Some("c1"));
                assert_eq!(args.run_id.as_deref(), Some("r1"));
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            parse(&["chat", "--project", "p1", "--stdin"])
                .unwrap()
                .command,
            Some(Command::Chat(ChatArgs { stdin: true, .. }))
        ));

        // Parity flags: `--history`, `--status`, `--proposal`, `--dismiss-proposal`.
        match parse(&["chat", "--project", "p1", "--history", "--limit", "10"])
            .unwrap()
            .command
        {
            Some(Command::Chat(args)) => {
                assert!(args.history);
                assert_eq!(args.limit, 10);
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            parse(&["chat", "--status"]).unwrap().command,
            Some(Command::Chat(ChatArgs {
                status: true,
                project: None,
                ..
            }))
        ));
        assert!(matches!(
            parse(&["chat", "--project", "p1", "--proposal", "prop-1"]).unwrap().command,
            Some(Command::Chat(ChatArgs { proposal: Some(ref id), .. })) if id == "prop-1"
        ));
        assert!(matches!(
            parse(&["chat", "--project", "p1", "--dismiss-proposal", "prop-1"]).unwrap().command,
            Some(Command::Chat(ChatArgs { dismiss_proposal: Some(ref id), .. })) if id == "prop-1"
        ));

        // Conflicting modes and send-only flags fail with exit 2.
        for bad in [
            &["chat", "hi", "--message", "bye"][..],
            &["chat", "hi", "--stdin"][..],
            &["chat", "hi", "--history"][..],
            &["chat", "hi", "--status"][..],
            &["chat", "--history", "--status"][..],
            &["chat", "--proposal", "p", "--dismiss-proposal", "p"][..],
            &["chat", "--command-id", "c1", "--history"][..],
            &["chat", "--command-id", "c1", "--status"][..],
            &["chat", "--command-id", "c1", "--proposal", "p1"][..],
            &["chat", "--command-id", "c1", "--dismiss-proposal", "p1"][..],
            &["chat", "--run-id", "r1", "--history"][..],
            &["chat", "--run-id", "r1", "--status"][..],
            &["chat", "--run-id", "r1", "--proposal", "p1"][..],
            &["chat", "--run-id", "r1", "--dismiss-proposal", "p1"][..],
        ] {
            let err = parse(bad).unwrap_err();
            assert_eq!(err.exit_code(), 2, "{bad:?}");
        }

        // `tamma unattended approve-start` accepts both positional and `--proposal` forms.
        assert!(matches!(
            parse(&["unattended", "approve-start", "--project", "p1", "prop-1"])
                .unwrap()
                .command,
            Some(Command::Unattended {
                action: UnattendedAction::ApproveStart {
                    ref project,
                    proposal: Some(ref p),
                    proposal_flag: None,
                }
            }) if project == "p1" && p == "prop-1"
        ));
        assert!(matches!(
            parse(&["unattended", "approve-start", "--project", "p1", "--proposal", "prop-1"])
                .unwrap()
                .command,
            Some(Command::Unattended {
                action: UnattendedAction::ApproveStart {
                    ref project,
                    proposal: None,
                    proposal_flag: Some(ref p),
                }
            }) if project == "p1" && p == "prop-1"
        ));
        assert!(parse(&[
            "unattended",
            "approve-start",
            "--project",
            "p1",
            "prop-1",
            "--proposal",
            "prop-2"
        ])
        .is_err());
    }

    #[test]
    fn unknown_flags_are_usage_errors() {
        let err = parse(&["status", "--bogus"]).unwrap_err();
        assert_eq!(err.exit_code(), 2);
    }
}
