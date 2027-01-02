//! Desktop capability user-session and peer-PID enforcement for governance, policy, approval,
//! terminal, and trust-configuration RPCs.
//!
//! Governance mutations (autonomy dial, policy overrides, approval decisions, config/consent
//! writes, Fast-decisions credentials, `brain.configure`, `confirmed: true` human-gate overrides,
//! terminal control methods, and `provider.account.login.terminal`) are accepted
//! **ONLY** from a verified **Desktop capability session** holding the per-launch 256-bit secret
//! that Tamma Desktop delivered at daemon startup via `--user-session-stdin` (never written to
//! disk and never placed in any child-process environment).
//!
//! There is **no `CliTty` authority** on any platform. Instead, CLI governance requests (such as
//! `tamma dial <n>`) call `governance.dial.request` to open a pending approval card in Tamma
//! Desktop (`Allow` / `Deny`) that only the Desktop capability session can approve via
//! `task.respond`.
//! CLI terminal handoff can claim an unheld workflow terminal lease, with the same peer
//! ancestry check. Terminal input and takeover require a Desktop capability session.
//!
//! As defence in depth, every gated call (including `governance.dial.request`) ALSO checks the
//! caller's peer PID (`SO_PEERCRED` on Linux, `LOCAL_PEEREPID`/`LOCAL_PEERPID` on macOS,
//! `GetNamedPipeClientProcessId` on Windows) and refuses any caller equal to or descended from a
//! provider/agent process launched by `tammad` with [`CODE_AGENT_FORBIDDEN`].
//!
//! Note on paired mobile devices (Saqr): remote phone approvals arrive over the device-key-
//! authenticated Noise transport in `ipc::saqr`, not local IPC, so they do not pass through
//! `enforce_if_required` here; `tamma-workflows` independently restricts `governance_change`
//! cards to local Desktop principals (`local-uid:*`), so remote devices cannot approve CLI
//! automation-level requests either.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tamma_core::{ErrorCode, UserSessionAuth};

use super::router::ServerState;
use super::rpc::RpcError;
use super::transport::Peer;

/// Plain error code returned when a caller without a Desktop capability session invokes a gated RPC.
pub const CODE_USER_SESSION_REQUIRED: &str = "GOVERNANCE.USER_SESSION_REQUIRED";
/// Plain error code returned when a provider/agent process (or any descendant) invokes a gated RPC.
pub const CODE_AGENT_FORBIDDEN: &str = "GOVERNANCE.AGENT_FORBIDDEN";

/// Verified user-session state attached to one IPC connection.
///
/// Only [`UserSessionKind::DesktopCapability`] grants authority for governance, approval,
/// terminal I/O, or trust-configuration mutations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UserSessionKind {
    /// Ordinary local IPC peer without the Desktop capability.
    #[default]
    None,
    /// Tamma Desktop verified via the daemon's per-launch 256-bit capability secret.
    DesktopCapability,
}

/// Per-launch capability secret held in memory by `tammad` and Desktop.
///
/// Never logged, never serialized to disk, never placed in any child-process environment, and
/// `Debug` is redacted.
#[derive(Clone)]
pub struct UserSessionSecret(Arc<str>);

impl std::fmt::Debug for UserSessionSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("UserSessionSecret(<redacted>)")
    }
}

impl UserSessionSecret {
    /// Generates a fresh 256-bit random hex capability secret from the OS RNG.
    pub fn generate() -> Self {
        let minted = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        UserSessionSecret(Arc::from(minted))
    }

    /// Parses a caller-supplied capability secret (e.g. from `--user-session-stdin`).
    pub fn from_raw(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        let valid = trimmed.len() >= 32
            && trimmed.len() <= 256
            && trimmed.bytes().all(|b| b.is_ascii_alphanumeric());
        if !valid {
            return Err(
                "user session capability secret must be 32-256 ASCII alphanumeric chars".into(),
            );
        }
        Ok(UserSessionSecret(Arc::from(trimmed.to_owned())))
    }

    /// Raw capability secret string for in-process callers (tests and Desktop bootstrap).
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Constant-time comparison against a presented capability secret.
    pub fn verifies(&self, presented: &str) -> bool {
        let (a, b) = (self.0.as_bytes(), presented.as_bytes());
        if a.len() != b.len() {
            return false;
        }
        a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
    }
}

/// Whether the peer is an agent process (or a descendant of one). Fails closed: a peer whose
/// process cannot be identified counts as an agent.
pub(crate) async fn peer_is_agent(state: &ServerState, peer: &Peer) -> bool {
    let Some(pid) = peer.pid else {
        return true;
    };
    let agent_pids = state.agent_pids.clone();
    let extra = state.extra_agent_pids_snapshot();
    tokio::task::spawn_blocking(move || is_agent_descendant(pid, &agent_pids, &extra))
        .await
        .unwrap_or(true)
}

/// Evaluates an optional `user_session` proof presented during `daemon.hello`.
pub(crate) async fn authenticate_hello(
    state: &ServerState,
    peer: &Peer,
    auth: Option<&UserSessionAuth>,
) -> UserSessionKind {
    let Some(auth) = auth else {
        return UserSessionKind::None;
    };
    if !peer.principal.as_str().starts_with("local-uid:") {
        return UserSessionKind::None;
    }
    let Some(pid) = peer.pid else {
        // Fail closed when the OS could not identify the peer process (e.g. Windows
        // `GetNamedPipeClientProcessId` failure): never grant a Desktop capability session.
        tracing::warn!(
            principal = %peer.principal.as_str(),
            "refusing user_session authentication for peer with unknown PID"
        );
        return UserSessionKind::None;
    };
    let agent_pids = state.agent_pids.clone();
    let extra = state.extra_agent_pids_snapshot();
    let is_agent =
        tokio::task::spawn_blocking(move || is_agent_descendant(pid, &agent_pids, &extra))
            .await
            .unwrap_or(true);
    if is_agent {
        return UserSessionKind::None;
    }
    match auth {
        UserSessionAuth::Capability { secret } => {
            if state.user_session_secret.verifies(secret) {
                UserSessionKind::DesktopCapability
            } else {
                UserSessionKind::None
            }
        }
        UserSessionAuth::Unsupported => UserSessionKind::None,
    }
}

/// Config keys whose mutations are explicit governance changes requiring a verified Desktop
/// user session (all `config.set_local` / `config.reset_section` calls require the Desktop
/// session; these keys carry explicit governance descriptions and regression coverage).
pub const GOVERNANCE_CONFIG_KEYS: &[&str] = &[
    "config.autonomy",
    "decisions.consent",
    "decisions.act_enabled",
];

const BENCHMARK_RUN_ACTION: &str = "set a benchmark run's Fast-decisions settings";

/// Returns `Some(human_action_description)` when `(method, params)` mutates governance,
/// policy, overrides, approval decisions, trust configuration, terminals, or login PTYs and
/// therefore requires a verified Desktop capability session.
pub(crate) fn required_action(method: &str, raw: Option<&Value>) -> Option<&'static str> {
    match method {
        "governance.dial.set" => Some("change the automation level or policy overrides"),
        "governance.action_override.set" => Some("change an action's automation level"),
        // Environment labels decide how much a person must approve on a server or database.
        "governance.environments.set" => Some("label environments"),
        // Finishing the tutorial turns automation on at the chosen level.
        "governance.tutorial.complete" => Some("finish the automation tutorial"),
        // Which sites may receive a secret, and which asked for who the caller is: only the
        // person sees or changes them (the list names hosts, so reading is Desktop's too).
        "governance.hosts.list" => Some("see the sites approved for secrets"),
        "governance.hosts.grant" => Some("approve a site for secrets"),
        "governance.hosts.revoke" => Some("revoke a site approved for secrets"),
        "governance.hosts.clear" => Some("clear a site from the warn or block list"),
        // Package install proxy sites (TAM-174): only the person on this computer sees or changes them.
        "governance.install_hosts.list" => Some("see approved package install sites"),
        "governance.install_hosts.add" => Some("add an approved package install site"),
        "governance.install_hosts.remove" => Some("remove an approved package install site"),
        "worktree.deps_retry" => Some("retry a worktree dependency install"),
        // A project's remembered approval decisions: only the person sees or removes them.
        "governance.memory.list" => Some("see remembered approval decisions"),
        "governance.memory.remove" => Some("remove a remembered approval decision"),
        // The Juice budget lets the designer spend money without asking: only the person
        // sets it, never an agent. Reading it (used and remaining) is open.
        "governance.design_budget.set" => Some("set the Juice budget"),
        // Erasing a project's or the person's local data destroys its key for good: only the
        // person decides, from Tamma Desktop; never an agent, the CLI or the autonomy policy.
        "storage.erase_project" => Some("erase a project's local data"),
        "storage.erase_user" => Some("erase your local data"),
        "task.respond" => Some("respond to approval tasks"),
        "orc.approve_start" => Some("approve workflow starts"),
        "orc.dismiss_start" => Some("dismiss workflow starts"),
        // Local only: the start proposal carries the project folder path and proposed commands.
        "orc.start_proposal" => Some("see a start proposal's commands and folder"),
        // Local only: names in the project folder, which the run's record leaves out.
        "workflow.nested_changes" => Some("see which nested repositories hold back a run"),
        "repo.hygiene.run" => Some("run a repository check"),
        // A project's repository list holds folders and remote addresses: only the person
        // looks for, sees, adds or takes out its repositories, from Tamma Desktop.
        "workflow.shared.run" => Some("look for a project's repositories"),
        "project.repos.list" => Some("see a project's repository folders"),
        "project.repos.add" | "project.repos.remove" => Some("change a project's repositories"),
        "repo.hygiene.proposal" => Some("see a repository check's file list"),
        "repo.hygiene.keep" | "repo.hygiene.replaced" => Some("change a repository check"),
        "provider.turn.approval.respond" => Some("respond to tool approvals"),
        "thread.respond" => Some("respond to thread approvals"),
        "thread.delegate" if has_confirmed_flag(raw) => Some("confirm a human-gated delegation"),
        "config.set_local"
            if raw.and_then(|v| v.get("path")).and_then(Value::as_str)
                == Some("decisions.act_enabled") =>
        {
            Some("change whether fast decisions may act")
        }
        "config.set_local" | "config.reset_section" => {
            Some("change configuration or consent settings")
        }
        // Jev reasoning sends model-written text to a paid service: only the person (Desktop,
        // or `tamma unattended jev-reasoning` while setup is open), never an agent.
        "project.jev_reasoning.set" => Some("turn Jev reasoning on or off for a project"),
        // `git.init` from Desktop is the person's own click ("Make this a Git repo"), never an
        // agent's: Tamma asks for one through `project_create` with `git`, which the dial gates.
        "project.git_init" => Some("make a project's folder a Git repository"),
        // Which programs a project's own Git settings may start: only the person in Tamma
        // Desktop, at every level. Reading them is theirs too: the text is the project's own.
        "project.git_programs.get" => Some("read the programs a project's git settings name"),
        "project.git_programs.answer" => {
            Some("say whether a project's git settings may start programs")
        }
        // Which project MCP servers and plugins may run in Claude turns: only the person in Tamma
        // Desktop on this computer, at every level. Reading them is theirs too.
        "project.claude_extensions.get" => Some("read a project's Claude MCP servers and plugins"),
        "project.claude_extensions.answer" => {
            Some("approve or turn off a project's Claude MCP servers and plugins")
        }
        // The check that keeps secret files out of the person's own commits: only the person
        // turns it off, never an agent (it would take the guard off its own commits).
        "secret_hook.set" | "project.secret_hook.set" => {
            Some("turn the pre-commit secret check on or off")
        }
        // An agent must never rewrite the prompts other agents run with.
        "config.prompt_set" | "config.prompt_reset" => Some("change agent prompts"),
        "decision.key.set" | "decision.key.clear" | "decision.key.verify" => {
            Some("manage or verify Fast-decisions credentials")
        }
        // The Juice sign-in is the person's: an agent never connects, disconnects or reads
        // how the sign-in stands. Agents reach Juice only through the governed designer tools.
        m if m.starts_with("connector.juice.") => Some("manage the Juice sign-in"),
        // The MCP servers the person adds hold commands, addresses and keys: only the person
        // sees (even masked) or changes them, from Tamma Desktop. Agents reach the servers
        // only through Tamma's `tamma` tools, each call decided by the turn's approvals.
        m if super::mcp::is_management(m) => Some("manage MCP servers"),
        "brain.workflow_consent" => Some("grant cloud workflow consent"),
        "secret.request.list" | "secret.request.answer" => Some("see or answer secret requests"),
        // A connector sign-in probes the host the call names with the credential at once: a
        // secret from a private card (`secret_ref`) must never be sent where an agent points
        // it, so only the person connects an account with one.
        "connector.account.bind"
            if raw.is_some_and(|v| v.to_string().contains(crate::secrets::REF_PREFIX)) =>
        {
            Some("connect an account with a secret from a private card")
        }
        // A paused Tamma AI run may be waiting to approve a push, a pull request or a merge:
        // an agent must never answer it, its own or another's.
        "brain.run.respond" => Some("answer a Tamma AI question or approval"),
        // Tamma's requirements questions: only the person answers them (an agent never
        // answers its own question), says where a held message goes, or cancels the run.
        "requirements.respond" | "requirements.route" => {
            Some("answer Tamma's requirements questions")
        }
        "requirements.cancel" => Some("cancel gathering requirements"),
        // A debugging or coding run's questions (could not reproduce, no root cause, intake):
        // only the person answers them or stops the run; an agent never answers its own wait.
        "devruns.respond" => Some("answer Tamma's debugging questions"),
        "devruns.cancel" => Some("cancel a debugging or coding run"),
        // A held step (its last turn may have changed the workspace) runs again only once the
        // person has checked the workspace.
        "devruns.retry" => Some("run a held debugging or coding step again"),
        "brain.configure" => Some("change Tamma AI service configuration"),
        "remote.config.set" => Some("change remote access settings"),
        "device.pair.start" => Some("start device pairing"),
        "device.pair.approve" => Some("approve remote device pairing"),
        "device.peer.configure" => Some("configure paired computer settings"),
        "device.peer.connect" | "device.peer.complete" => Some("pair another computer"),
        "remote.pair.handshake" | "remote.session.open" | "remote.envelope.ingest" => {
            Some("access remote transport methods")
        }
        "lawh.decision_answer" | "reading_room.decision_answer" => {
            Some("answer approval decisions")
        }
        // A one-time browser sign-in link to the person's hosted Lawh.
        "lawh.hosted_open" => Some("open Lawh in the browser"),
        "provider.account.login.terminal" => Some("open a provider sign-in terminal"),
        // `account.credentials.change`: signing in is something only the person does.
        "provider.account.login.submit_code" => Some("sign in to an account"),
        // `provider.cli.install`: installs software for the person, who sees the command first.
        "provider.cli.install" | "provider.cli.install.direct" => {
            Some("install a provider's command-line tool")
        }
        // Its plan says whether Tamma runs as an administrator, where npm is and how the dial
        // decides: only Settings shows it, never an agent.
        "provider.cli.install.plan" => Some("see a provider tool's install command"),
        // Changes the program every Antigravity account runs.
        "provider.account.agy.update" => Some("update agy"),
        // `account.credentials.change` (locked): an account's agent variables hold its API keys,
        // and a plain one (a base URL) can redirect where a key is sent.
        "provider.account.env.set" | "provider.account.env.remove" => {
            Some("change an account's credentials")
        }
        // Also `account.credentials.change`: a credential, a sign-out, and the account's settings
        // (its program among them: the next check or turn runs it with the account's secrets).
        "provider.account.credential.set" | "provider.account.signout" => {
            Some("change an account's credentials")
        }
        "provider.account.update" | "provider.account.remove" => {
            Some("change or remove an account")
        }
        // An account names the program Tamma runs for it, and its checks run that program:
        // never an agent's to add (#253). Unattended setup may add one only with Tamma's
        // built-in commands ([`unattended_setup`]).
        "provider.account.register" => Some("add an account"),
        // Checking a program the request names (rather than the account's own).
        "provider.detect"
            if raw
                .and_then(|v| v.get("binary"))
                .and_then(Value::as_str)
                .is_some_and(|b| !b.trim().is_empty()) =>
        {
            Some("check a different program for an account")
        }
        // Lists the sign-ins on this computer with their emails: only for Settings.
        "provider.signins.detect" => Some("see the sign-ins on this computer"),
        // Role rankings are routing chains: every write to a chain changes who does the work,
        // so none of them may come from an agent or a client without the Desktop session.
        "provider.roles.set" | "provider.routing.chain.set" | "provider.routing.chain.remove" => {
            Some("change which accounts do each kind of work")
        }
        // A person's pick of the account for a workflow's next turn.
        "provider.routing.select" => Some("choose which account does the next turn"),
        // Taking the account Tamma's chat offered when its account ran out: only the person.
        "provider.routing.switch.accept" => Some("switch Tamma's chat to another account"),
        "provider.routing.switching.set" => Some("change how Tamma switches AI accounts"),
        "provider.sandbox.local_server.set" => Some("turn local servers on or off"),
        // A person's check of an out-of-usage account: it may send one small real request.
        "provider.limits.try_again" => Some("check whether an account is available again"),
        // The person's own check of an account: it lifts what set the account aside.
        "provider.quota.probe"
            if raw
                .and_then(|v| v.get("person"))
                .is_some_and(|v| !v.is_null() && v != &json!(false)) =>
        {
            Some("give a set-aside account work again")
        }
        // A benchmark run's Jev act thresholds and context mode: never from an agent. (With a
        // turn pick as well, the pick's Desktop-only rule below applies.)
        "orc.chat"
            if raw.and_then(|v| v.get("jev")).is_some_and(|v| !v.is_null())
                && !names_turn_pick(raw) =>
        {
            Some(BENCHMARK_RUN_ACTION)
        }
        // A person's pick of the account, model or options for one turn (the message box, a
        // live switch). The ranking is still checked; only Desktop may make the pick.
        "orc.chat" | "orc.queue.enqueue" | "provider.turn.run" if names_turn_pick(raw) => {
            Some("choose the account or model for a turn")
        }
        "thread.switch_provider" => Some("choose which account does a thread's next turn"),
        "pty.lease.handoff" => None,
        m if m.starts_with("provider.account.secret_env.") => {
            Some("see or change account credentials")
        }
        m if m.starts_with("pty.") => Some("control daemon terminals"),
        "command.submit" if submit_contains_governance_event(raw) => {
            Some("submit governance or approval events")
        }
        m if super::connectors::handles(m) && has_confirmed_flag(raw) => {
            Some("confirm a human-gated connector action")
        }
        m if m.starts_with("orc.tool.") && has_confirmed_flag(raw) => {
            Some("confirm a Tamma tool call")
        }
        _ => None,
    }
}

/// Methods open to any non-agent local peer, but never to an agent (or a descendant of one):
/// what each would let an agent do. Filing a dial request; storing a seat sign-in (`tamma ai
/// login --token-stdin`, `tamma unattended signin`); enrolling an owner-made test seat with a
/// one-time code (`tamma unattended enroll`); starting work or scheduling it directly
/// (`tamma run`), which takes its commands from the caller instead of the Orchestrator's
/// governed proposal that a person approves.
pub(crate) fn request_only_action(method: &str) -> Option<&'static str> {
    match method {
        "governance.dial.request" => Some("request automation level changes"),
        // Agents and the Orchestrator remove one only through their governed tool.
        "worktree.remove" => Some("remove a working copy"),
        "pty.lease.handoff" => Some("claim or release a workflow terminal handoff lease"),
        "brain.auth.set_session" => Some("store a Tamma AI sign-in"),
        // Signing in spends the sign-in service's refresh token in the keychain; signing out
        // deletes it. Devices are the person's to link and unlink.
        "brain.login.start" => Some("sign in to Tamma AI"),
        "brain.login.cancel" => Some("cancel a Tamma AI sign-in"),
        "brain.logout" => Some("sign out of Tamma AI"),
        "brain.auth.clear_session" => Some("clear the Tamma AI sign-in"),
        "brain.device.register" => Some("link this device to Tamma AI"),
        "brain.device.revoke" => Some("unlink a Tamma AI device"),
        "brain.auth.enroll_test_seat" => Some("enroll a Tamma AI test seat"),
        // `orc.chat` is the person's conversation with the Orchestrator; agents must use
        // `tamma_ask_orchestrator` (`orc.tool.orc.ask` / `orc.agent.request`), never impersonate
        // the person or post into another project's chat.
        "orc.chat" => Some("send chat messages as the person"),
        // The person's own waiting messages: only they send, change or take one back.
        "orc.queue.enqueue" | "orc.queue.send_again" | "orc.queue.resume" => {
            Some("send chat messages as the person")
        }
        "orc.queue.edit" | "orc.queue.remove" => Some("change the person's waiting chat messages"),
        "orc.queue.list" => Some("read the person's waiting chat messages"),
        "workflow.start" => Some("start work directly"),
        // The Overview's status check starts a (read-only) `status-answer` run: the person's
        // Desktop asks for it, an agent asks its Orchestrator instead.
        "workflow.status_answer" => Some("start a status check"),
        "schedule.create" => Some("schedule work"),
        // Clearing what Tamma keeps is the person's choice (Desktop) or the autonomy policy's
        // (`tamma storage clear`), never an agent's.
        "storage.clear" => Some("clear Tamma's storage"),
        // Whether a repository's staged changes hold a secret Tamma holds: for the person's
        // pre-commit hook (`tamma secrets check-staged`). To an agent it would be a yes/no oracle
        // for held values and a file list for any folder.
        "secret.guard.check_staged" => Some("check staged changes for secrets"),
        _ => None,
    }
}

/// Whether a turn request names its own account, model, options or starting entry.
fn names_turn_pick(raw: Option<&Value>) -> bool {
    ["model", "options", "start_at"]
        .iter()
        .any(|k| raw.and_then(|v| v.get(*k)).is_some_and(|v| !v.is_null()))
}

fn has_confirmed_flag(raw: Option<&Value>) -> bool {
    raw.and_then(|v| v.get("confirmed"))
        .and_then(Value::as_bool)
        == Some(true)
}

fn submit_contains_governance_event(raw: Option<&Value>) -> bool {
    let Some(events) = raw.and_then(|v| v.get("events")).and_then(Value::as_array) else {
        return false;
    };
    events.iter().any(|ev| {
        let ty = ev.get("type").and_then(Value::as_str).unwrap_or("");
        ty.starts_with("POLICY.")
            || ty.starts_with("ACTION.POLICY.")
            || ty.starts_with("APPROVAL.RESPOND.")
            || ty.starts_with("TASK.GATE.")
            // Only the daemon records a project's Jev reasoning change (#245).
            || ty.starts_with("PROJECT.JEV_REASONING.")
            // Only the daemon records a project's registration and its Git repository being
            // made: a forged one would light up Git features for a folder without Git.
            || ty.starts_with("PROJECT.REGISTRATION.")
            || ty.starts_with("PROJECT.GIT.")
            || ty.starts_with("PROJECT.CLAUDE.")
            // Only the daemon records a site approved for secrets, caller-info list, or install proxy.
            || ty.starts_with("NET.HOST.")
            || ty.starts_with("NET.INSTALL_HOST.")
            || ty.starts_with("NET.CALLER_INFO.")
            // Only the daemon records a remembered approval decision or its removal.
            || ty.starts_with("APPROVAL.MEMORY.")
            // Only the daemon records a Juice budget, its answers, the money spent and a
            // held design the person allowed.
            || ty.starts_with("DESIGN.BUDGET.")
            || ty.starts_with("DESIGN.APPROVAL.")
            // Only the daemon records what a storage clear removed.
            || ty.starts_with("STORAGE.")
    })
}

/// Enforces both Layer 3 (peer PID ancestry check) and Layer 1 (Desktop capability session)
/// for any governance, approval, terminal, or trust-configuration RPC.
///
/// `governance.dial.request` is allowed for non-agent local peers so the CLI can file a pending
/// approval card for Tamma Desktop, but still refuses any agent descendant with
/// [`CODE_AGENT_FORBIDDEN`].
pub(crate) async fn enforce_if_required(
    state: &ServerState,
    peer: &Peer,
    method: &str,
    raw: Option<&Value>,
) -> Result<(), RpcError> {
    let action = required_action(method, raw);
    let request_only = request_only_action(method);
    if action.is_none() && request_only.is_none() {
        return Ok(());
    }
    let Some(pid) = peer.pid else {
        // Fail closed when peer PID cannot be determined (never silently skip ancestry checks,
        // especially on Windows Named Pipes if `GetNamedPipeClientProcessId` fails).
        let desc = action
            .or(request_only)
            .unwrap_or("request automation level changes");
        tracing::warn!(
            principal = %peer.principal.as_str(),
            method,
            "refusing governance or terminal RPC from peer with unknown PID"
        );
        return Err(RpcError::new(
            ErrorCode::InvalidRequest,
            format!("cannot verify caller identity to {desc}"),
        )
        .with_data(json!({"code": CODE_AGENT_FORBIDDEN})));
    };
    let agent_pids = state.agent_pids.clone();
    let extra = state.extra_agent_pids_snapshot();
    let is_agent =
        tokio::task::spawn_blocking(move || is_agent_descendant(pid, &agent_pids, &extra))
            .await
            .unwrap_or(true);
    if is_agent {
        let desc = action
            .or(request_only)
            .unwrap_or("request automation level changes");
        tracing::warn!(
            peer_pid = pid,
            method,
            "refusing governance or terminal RPC from a provider/agent descendant process"
        );
        return Err(RpcError::new(
            ErrorCode::InvalidRequest,
            format!("agent sessions cannot {desc}"),
        )
        .with_data(json!({"code": CODE_AGENT_FORBIDDEN})));
    }
    let Some(action) = action else {
        return Ok(());
    };
    if unattended_open(state) && unattended_setup(method, raw) {
        return Ok(());
    }
    match peer.user_session {
        UserSessionKind::DesktopCapability => Ok(()),
        UserSessionKind::None if unattended_answer_allowed(state, method, raw) => Ok(()),
        // The benchmark kit (a plain local client, already known not to be an agent) starts
        // its runs in a benchmark folder; the decision service refuses them anywhere else.
        UserSessionKind::None if state.unattended_origin && action == BENCHMARK_RUN_ACTION => {
            Ok(())
        }
        UserSessionKind::None => Err(user_session_required(action)),
    }
}

/// Whether unattended setup is still open: the folder was unattended at start, and no agent
/// process has run since (once one has, the folder is sealed for good).
fn unattended_open(state: &ServerState) -> bool {
    state.unattended
        && !state.agent_pids.ever_registered()
        && state.extra_agent_pids_snapshot().is_empty()
        && !tamma_core::unattended::is_sealed(state.state_root.path())
}

/// The Desktop-only calls a non-agent local client may make in an unattended data folder
/// (`tamma unattended`), each only in the shape Tamma Desktop (or the command) sends and only
/// for this data folder (never a repository's file). Nothing else is opened.
fn unattended_setup(method: &str, raw: Option<&Value>) -> bool {
    let field = |k: &str| raw.and_then(|v| v.get(k)).filter(|v| !v.is_null());
    let level = |k: &str| {
        field(k)
            .and_then(Value::as_u64)
            .is_some_and(|n| n <= u64::from(tamma_workflows::governance::DIAL_MAX))
    };
    match method {
        "decision.key.set" | "decision.key.verify" => true,
        "config.set_local" => {
            field("path").and_then(Value::as_str) == Some("decisions.consent")
                && field("value") == Some(&Value::Bool(true))
                && field("repo_path").is_none()
                && field("scope").is_none_or(|s| s.as_str() == Some("runtime"))
        }
        // `tamma unattended automation-level <n>`: the global level only (no per-document
        // overrides), recorded as set from the CLI.
        "governance.dial.set" => {
            only_keys(raw, &["value", "surface"])
                && level("value")
                // Required: without it the change would be recorded as made in Desktop.
                && field("surface").and_then(Value::as_str) == Some("cli")
        }
        // `tamma unattended tutorial --complete`; the daemon checks the ticks themselves.
        "governance.tutorial.complete" => {
            only_keys(raw, &["version", "level", "ticks"])
                && level("level")
                && field("ticks").is_some_and(Value::is_array)
        }
        // `tamma unattended ranking --accept-suggested`: rankings only, never allow / deny
        // rules, as Desktop's "Use the suggested order" sends them.
        "provider.roles.set" => {
            only_keys(raw, &["roles", "expected_revision"])
                && field("roles")
                    .and_then(Value::as_array)
                    .is_some_and(|roles| {
                        roles.iter().all(|r| {
                            only_keys(Some(r), &["role", "entries"])
                                && r["entries"].as_array().is_some_and(|entries| {
                                    entries
                                        .iter()
                                        .all(|e| only_keys(Some(e), &["instance_id", "model"]))
                                })
                        })
                    })
        }
        // `tamma unattended brain-configure --tamma-ai on|off` and `tamma unattended engine
        // lite|full`: Tamma AI on or off, and a paid seat's engine, as Desktop sends them;
        // never the Brain URL.
        "brain.configure" => {
            let engine = field("engine");
            let enabled = field("tamma_ai_enabled");
            only_keys(raw, &["tamma_ai_enabled", "engine"])
                && (engine.is_some() || enabled.is_some())
                && enabled.is_none_or(Value::is_boolean)
                && engine.is_none_or(|e| matches!(e.as_str(), Some("lite" | "full")))
        }
        // `tamma unattended workflow-consent`.
        "brain.workflow_consent" => only_keys(raw, &[]),
        // Adding an account (the kit's Codex, OpenCode or ACP account) with Tamma's built-in
        // commands only: no program, arguments, status or sign-in command of its own, no
        // variables and no credential (both are Desktop's: `account.credentials.change`).
        "provider.account.register" => {
            only_keys(
                raw,
                &[
                    "instance_id",
                    "driver",
                    "account_home",
                    "display_name",
                    "account",
                    "plan",
                    "billing",
                    "accent_color",
                    "enabled",
                    "models",
                    "plan_limits",
                    "config",
                ],
            ) && field("config").is_none_or(|c| {
                c.is_object() && !tamma_providers::registry::has_launch_overrides(c)
            })
        }
        // `tamma unattended jev-reasoning --project <id> on|off`: one registered project's
        // switch, as Desktop's Settings sends it (stored in Tamma's own runtime config).
        "project.jev_reasoning.set" => {
            only_keys(raw, &["project_id", "enabled"])
                && field("project_id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| !id.trim().is_empty())
                && field("enabled").is_some_and(Value::is_boolean)
        }
        _ => false,
    }
}

/// `raw` is absent or an object whose keys are all in `allowed`.
fn only_keys(raw: Option<&Value>, allowed: &[&str]) -> bool {
    match raw {
        None | Some(Value::Null) => true,
        Some(Value::Object(m)) => m.keys().all(|k| allowed.contains(&k.as_str())),
        Some(_) => false,
    }
}

/// Whether a plain local client, already known not to be an agent process (checked above),
/// may answer without Tamma Desktop (#207, #216, #247): a Tamma AI question
/// (`brain.run.respond`), a tool approval (`provider.turn.approval.respond`), a workflow task
/// (`task.respond`, the project's test command question included) or Tamma's proposal to
/// start a run (`orc.approve_start`). A kit never sets a test command itself: the person
/// answers Tamma's question for it. Only when this daemon started in a data folder of
/// unattended origin (the benchmark kit, before or after its runs started), decided at start
/// ([`ServerState::unattended_origin`]), never from files now. Which tasks such a client may
/// answer is decided inside the answer's own transaction (`Workflows::task_respond_from`, an
/// allowlist of kinds), never here: a separate read before it would race the card being
/// created. A start proposal is read the same way, inside `orc.approve_start`, and only a
/// `start.proposal` row of that project can be approved.
fn unattended_answer_allowed(state: &ServerState, method: &str, raw: Option<&Value>) -> bool {
    state.unattended_origin
        && match method {
            // Once only: "Always allow / refuse this in this project" is the person's alone,
            // from Tamma Desktop, since it answers every later request of that shape.
            "provider.turn.approval.respond" => matches!(
                raw.and_then(|v| v.get("decision")).and_then(Value::as_str),
                Some("allow_once" | "deny")
            ),
            "brain.run.respond"
            | "task.respond"
            | "requirements.respond"
            | "requirements.route"
            | "devruns.respond" => true,
            // `tamma unattended approve-start`: exactly what Desktop's "Start" sends.
            "orc.approve_start" => {
                only_keys(raw, &["project_id", "proposal_id"])
                    && ["project_id", "proposal_id"].iter().all(|k| {
                        raw.and_then(|v| v.get(*k))
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.is_empty())
                    })
            }
            _ => false,
        }
}

fn user_session_required(action: &str) -> RpcError {
    RpcError::new(
        ErrorCode::InvalidRequest,
        format!("only Tamma Desktop can {action}"),
    )
    .with_data(json!({"code": CODE_USER_SESSION_REQUIRED}))
}

/// Classification for OS process-table snapshot failures during peer-PID ancestry checks.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SnapshotError {
    /// Retryable transient failure (e.g. Win32 `ERROR_BAD_LENGTH` while processes spawn/exit).
    Transient(Option<i32>),
    /// Non-retryable failure; fail closed immediately.
    Permanent(Option<i32>),
}

/// Bounded retry budget for transient process-table snapshot failures.
#[cfg_attr(any(target_os = "linux", target_os = "macos"), allow(dead_code))]
const PROCESS_SNAPSHOT_MAX_ATTEMPTS: usize = 5;

#[cfg_attr(any(target_os = "linux", target_os = "macos"), allow(dead_code))]
fn default_snapshot_retry_delay(attempt: usize) -> Duration {
    // 5ms, 10ms, 20ms, 40ms (bounded ~75ms worst case before failing closed).
    let shift = u32::try_from(attempt.saturating_sub(1)).unwrap_or(3).min(3);
    Duration::from_millis(5u64 << shift)
}

/// Retries a process-table snapshot up to `max_attempts` on [`SnapshotError::Transient`].
/// Stops immediately on [`SnapshotError::Permanent`] and returns `None` if all retries fail.
#[cfg_attr(any(target_os = "linux", target_os = "macos"), allow(dead_code))]
pub(crate) fn snapshot_parents_with_retry<F>(
    max_attempts: usize,
    retry_delay: impl Fn(usize) -> Duration,
    mut fetch: F,
) -> Option<HashMap<u32, u32>>
where
    F: FnMut() -> Result<HashMap<u32, u32>, SnapshotError>,
{
    let limit = max_attempts.max(1);
    for attempt in 1..=limit {
        match fetch() {
            Ok(parents) => return Some(parents),
            Err(SnapshotError::Transient(code)) if attempt < limit => {
                tracing::debug!(
                    attempt,
                    max_attempts = limit,
                    os_error = ?code,
                    "transient process-table snapshot failure; retrying"
                );
                let delay = retry_delay(attempt);
                if !delay.is_zero() {
                    std::thread::sleep(delay);
                }
            }
            Err(err) => {
                tracing::warn!(
                    attempt,
                    ?err,
                    "process-table snapshot failed; failing closed for agent ancestry check"
                );
                return None;
            }
        }
    }
    None
}

/// Walks `parents` upward from `pid` checking whether any ancestor is in `tracked`.
///
/// When `creation_time` returns timestamps for both `cur` and `ppid` and `ppid` was created
/// strictly *after* `cur`, `cur`'s real parent has exited and the OS recycled `ppid` for a newer
/// process (a real parent cannot be created after its child), so the ancestry chain terminates.
/// Whenever creation time is unavailable for a tracked `ppid`, this remains strictly fail-closed.
#[cfg_attr(any(target_os = "linux", target_os = "macos"), allow(dead_code))]
fn walk_parents_intersects(
    pid: u32,
    parents: &HashMap<u32, u32>,
    tracked: &HashSet<u32>,
    min_root_ppid: u32,
    mut creation_time: impl FnMut(u32) -> Option<u64>,
) -> bool {
    if !parents.contains_key(&pid) {
        // Fail closed if the peer itself is missing from the snapshot (truncated snapshot or
        // peer exited mid-check while an agent process is active).
        return true;
    }
    let mut cur = pid;
    let mut cur_ctime = creation_time(cur);
    let mut visited = HashSet::new();
    visited.insert(cur);
    for _ in 0..64 {
        let Some(&ppid) = parents.get(&cur) else {
            return false;
        };
        if ppid <= min_root_ppid || ppid == cur || !visited.insert(ppid) {
            return false;
        }
        let ppid_ctime = creation_time(ppid);
        if let (Some(child_t), Some(parent_t)) = (cur_ctime, ppid_ctime) {
            if parent_t > child_t {
                return false;
            }
        }
        if tracked.contains(&ppid) {
            return true;
        }
        cur = ppid;
        cur_ctime = ppid_ctime;
    }
    false
}

/// Runs a bounded-retry process-table snapshot and checks ancestry; fails closed (`true`) if the
/// snapshot cannot be obtained.
#[cfg_attr(any(target_os = "linux", target_os = "macos"), allow(dead_code))]
fn ancestry_intersects_with_snapshot<F>(
    pid: u32,
    tracked: &HashSet<u32>,
    min_root_ppid: u32,
    max_attempts: usize,
    retry_delay: impl Fn(usize) -> Duration,
    fetch: F,
    creation_time: impl FnMut(u32) -> Option<u64>,
) -> bool
where
    F: FnMut() -> Result<HashMap<u32, u32>, SnapshotError>,
{
    let Some(parents) = snapshot_parents_with_retry(max_attempts, retry_delay, fetch) else {
        // Fail closed when a provider process is active and the process table cannot be read.
        return true;
    };
    walk_parents_intersects(pid, &parents, tracked, min_root_ppid, creation_time)
}

/// Returns `true` when `pid` is a tracked provider/agent process or descends from one.
pub(crate) fn is_agent_descendant(
    pid: u32,
    agent_pids: &tamma_core::agent_pids::AgentPidRegistry,
    extra_agent_pids: &HashSet<u32>,
) -> bool {
    let mut tracked = agent_pids.snapshot();
    tracked.extend(extra_agent_pids.iter().copied());
    if tracked.is_empty() {
        return false;
    }
    if tracked.contains(&pid) {
        return true;
    }
    ancestry_intersects(pid, &tracked)
}

/// The provider/agent process `pid` belongs to: `pid` itself when tracked, else its nearest
/// tracked ancestor. Secret requests and single-use refs are bound to it, so another agent
/// cannot act for this one even if it knows a turn id.
pub(crate) fn agent_root(
    pid: u32,
    agent_pids: &tamma_core::agent_pids::AgentPidRegistry,
    extra_agent_pids: &HashSet<u32>,
) -> Option<u32> {
    let mut tracked = agent_pids.snapshot();
    tracked.extend(extra_agent_pids.iter().copied());
    if tracked.contains(&pid) {
        return Some(pid);
    }
    if tracked.is_empty() {
        return None;
    }
    let parent = parent_lookup()?;
    let mut cur = pid;
    let mut visited = HashSet::from([cur]);
    for _ in 0..64 {
        let ppid = parent(cur)?;
        if ppid <= 1 || !visited.insert(ppid) {
            return None;
        }
        if tracked.contains(&ppid) {
            return Some(ppid);
        }
        cur = ppid;
    }
    None
}

type ParentLookup = Box<dyn Fn(u32) -> Option<u32>>;

#[cfg(target_os = "linux")]
fn parent_lookup() -> Option<ParentLookup> {
    Some(Box::new(linux_ppid))
}

/// macOS: kernel-backed `proc_pidinfo(PROC_PIDT_SHORTBSDINFO)` via [`super::macos_peer::ppid`],
/// avoiding setuid `/bin/ps` which fails with `EPERM` inside macOS Seatbelt (`sandbox-exec`).
#[cfg(target_os = "macos")]
fn parent_lookup() -> Option<ParentLookup> {
    Some(Box::new(super::macos_peer::ppid))
}

/// Other Unix / BSD: one `ps` snapshot with #139's bounded retry; `None` (fail closed: the
/// caller is not identified as an agent and is refused) when the table can't be read.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn parent_lookup() -> Option<ParentLookup> {
    let parents = snapshot_parents_with_retry(
        PROCESS_SNAPSHOT_MAX_ATTEMPTS,
        default_snapshot_retry_delay,
        try_ps_parents,
    )?;
    Some(Box::new(move |p| parents.get(&p).copied()))
}

/// Windows: the toolhelp snapshot with #139's bounded retry (fail closed on failure), and its
/// recycled-PID rule: a parent created after its child is not the real parent, so the walk stops.
#[cfg(windows)]
fn parent_lookup() -> Option<ParentLookup> {
    let parents = snapshot_parents_with_retry(
        PROCESS_SNAPSHOT_MAX_ATTEMPTS,
        default_snapshot_retry_delay,
        super::win_peer::try_process_parents,
    )?;
    Some(Box::new(move |p| {
        let pp = parents.get(&p).copied().filter(|pp| *pp != 0)?;
        let child = super::win_peer::process_creation_time(p);
        let parent = super::win_peer::process_creation_time(pp);
        match (child, parent) {
            (Some(c), Some(t)) if t > c => None,
            _ => Some(pp),
        }
    }))
}

#[cfg(not(any(unix, windows)))]
fn parent_lookup() -> Option<ParentLookup> {
    None
}

/// Walks `ppid_of` upward from `pid` checking whether any ancestor is in `tracked`.
///
/// If the peer itself (`step == 0`) cannot be read (e.g. peer exited immediately after sending a
/// request or `/proc` is restricted while an agent is active), this fails closed (`true`), matching
/// the snapshot-based Windows check. Missing higher ancestors terminate the walk (`false`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn walk_ppid_chain(
    pid: u32,
    tracked: &HashSet<u32>,
    mut ppid_of: impl FnMut(u32) -> Option<u32>,
) -> bool {
    let mut cur = pid;
    let mut visited = HashSet::new();
    visited.insert(cur);
    for step in 0..64 {
        let Some(ppid) = ppid_of(cur) else {
            return step == 0;
        };
        if ppid <= 1 || ppid == cur || !visited.insert(ppid) {
            return false;
        }
        if tracked.contains(&ppid) {
            return true;
        }
        cur = ppid;
    }
    false
}

#[cfg(target_os = "linux")]
fn ancestry_intersects(pid: u32, tracked: &HashSet<u32>) -> bool {
    walk_ppid_chain(pid, tracked, linux_ppid)
}

#[cfg(target_os = "linux")]
fn linux_ppid(pid: u32) -> Option<u32> {
    let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = raw.rsplit_once(')')?.1;
    // Fields after `(comm)`: 0=state, 1=ppid, 2=pgrp, 3=session, 4=tty_nr
    after_comm.split_whitespace().nth(1)?.parse().ok()
}

/// Outcome of walking a caller's parent chain on macOS (`libproc`).
///
/// Unlike Linux `/proc/<pid>/stat`, any unreadable intermediate ancestor (process exited
/// mid-walk, cross-user restriction, or incomplete `proc_pidinfo` return) yields
/// [`ChainAncestry::Indeterminate`] so callers fail closed instead of skipping tracked
/// ancestors higher in the tree.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChainAncestry {
    /// A tracked provider/agent ancestor was found.
    Tracked,
    /// Reached PID `<= 1` cleanly with every intermediate ancestor verified.
    Clean,
    /// Ancestry could not be established; callers must deny governance access.
    Indeterminate,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn classify_ppid_chain(
    pid: u32,
    tracked: &HashSet<u32>,
    mut ppid_of: impl FnMut(u32) -> Option<u32>,
) -> ChainAncestry {
    let mut cur = pid;
    let mut visited = HashSet::new();
    visited.insert(cur);
    for _ in 0..64 {
        let Some(ppid) = ppid_of(cur) else {
            return ChainAncestry::Indeterminate;
        };
        if ppid <= 1 {
            return ChainAncestry::Clean;
        }
        if ppid == cur || !visited.insert(ppid) {
            return ChainAncestry::Indeterminate;
        }
        if tracked.contains(&ppid) {
            return ChainAncestry::Tracked;
        }
        cur = ppid;
    }
    ChainAncestry::Indeterminate
}

#[cfg(target_os = "macos")]
fn ancestry_intersects(pid: u32, tracked: &HashSet<u32>) -> bool {
    matches!(
        classify_ppid_chain(pid, tracked, super::macos_peer::ppid),
        ChainAncestry::Tracked | ChainAncestry::Indeterminate
    )
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn try_ps_parents() -> Result<HashMap<u32, u32>, SnapshotError> {
    ps_parents("ps".as_ref())
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn ps_parents(program: &std::ffi::OsStr) -> Result<HashMap<u32, u32>, SnapshotError> {
    let out = tamma_core::process::Cmd::new(program)
        .args(["-A", "-o", "pid=", "-o", "ppid="])
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LC_ALL", "C")
        .output()
        .map_err(|e| {
            if matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
            ) {
                SnapshotError::Transient(e.raw_os_error())
            } else {
                SnapshotError::Permanent(e.raw_os_error())
            }
        })?;
    if !out.status.success() {
        return Err(SnapshotError::Transient(out.status.code()));
    }
    let mut parents = HashMap::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let mut it = line.split_whitespace();
        if let (Some(p), Some(pp)) = (
            it.next().and_then(|s| s.parse::<u32>().ok()),
            it.next().and_then(|s| s.parse::<u32>().ok()),
        ) {
            parents.insert(p, pp);
        }
    }
    if parents.is_empty() {
        return Err(SnapshotError::Transient(None));
    }
    Ok(parents)
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn ancestry_intersects(pid: u32, tracked: &HashSet<u32>) -> bool {
    ancestry_intersects_with_snapshot(
        pid,
        tracked,
        1,
        PROCESS_SNAPSHOT_MAX_ATTEMPTS,
        default_snapshot_retry_delay,
        try_ps_parents,
        |_| None,
    )
}

#[cfg(windows)]
fn ancestry_intersects(pid: u32, tracked: &HashSet<u32>) -> bool {
    ancestry_intersects_with_snapshot(
        pid,
        tracked,
        0,
        PROCESS_SNAPSHOT_MAX_ATTEMPTS,
        default_snapshot_retry_delay,
        super::win_peer::try_process_parents,
        super::win_peer::process_creation_time,
    )
}

#[cfg(not(any(unix, windows)))]
fn ancestry_intersects(_pid: u32, _tracked: &HashSet<u32>) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_verifies_and_redacts_debug() {
        let s = UserSessionSecret::generate();
        assert!(s.verifies(s.as_str()));
        assert!(!s.verifies("wrong"));
        assert!(!format!("{s:?}").contains(s.as_str()));
    }

    #[test]
    fn only_desktop_manages_mcp_servers_and_agents_reach_them_through_tammas_tools() {
        for method in [
            "mcp.servers.list",
            "mcp.servers.add",
            "mcp.servers.oauth.start",
        ] {
            assert_eq!(
                required_action(method, None),
                Some("manage MCP servers"),
                "{method}"
            );
        }
        // Agents list and call added servers through Tamma's `tamma` server: each call is
        // decided by the calling turn's approvals, not by the person's session.
        for method in ["mcp.list_servers", "mcp.list_tools", "mcp.call"] {
            assert!(required_action(method, None).is_none(), "{method}");
        }
    }

    #[test]
    fn required_action_covers_all_governance_and_terminal_mutations() {
        // The repository check changes files and names them: agents and callers without the
        // app's session are refused.
        for method in [
            "repo.hygiene.run",
            "repo.hygiene.proposal",
            "repo.hygiene.keep",
            "repo.hygiene.replaced",
            "workflow.shared.run",
            "project.repos.list",
            "project.repos.add",
            "project.repos.remove",
        ] {
            assert!(required_action(method, None).is_some(), "{method}");
        }
        for method in [
            "governance.dial.set",
            "governance.environments.set",
            "governance.tutorial.complete",
            "mcp.servers.list",
            "mcp.servers.add",
            "mcp.servers.update",
            "mcp.servers.remove",
            "mcp.servers.set_enabled",
            "mcp.servers.import",
            "mcp.servers.oauth.start",
            "mcp.servers.oauth.cancel",
            "mcp.servers.oauth.disconnect",
            "task.respond",
            "orc.approve_start",
            "orc.dismiss_start",
            "orc.start_proposal",
            "workflow.nested_changes",
            "provider.turn.approval.respond",
            "thread.respond",
            "config.set_local",
            "config.reset_section",
            "config.prompt_set",
            "config.prompt_reset",
            "decision.key.set",
            "decision.key.clear",
            "decision.key.verify",
            "storage.erase_project",
            "storage.erase_user",
            "connector.juice.status",
            "connector.juice.sign_in.start",
            "connector.juice.sign_in.cancel",
            "connector.juice.key.set",
            "connector.juice.sign_out",
            "brain.workflow_consent",
            "brain.configure",
            "brain.run.respond",
            "remote.config.set",
            "device.pair.start",
            "device.pair.approve",
            "device.peer.configure",
            "device.peer.connect",
            "device.peer.complete",
            "remote.pair.handshake",
            "remote.session.open",
            "remote.envelope.ingest",
            "lawh.decision_answer",
            "reading_room.decision_answer",
            "provider.account.login.terminal",
            "provider.account.login.submit_code",
            "provider.account.agy.update",
            "provider.cli.install",
            "provider.cli.install.direct",
            "provider.cli.install.plan",
            "provider.account.env.set",
            "provider.account.env.remove",
            "provider.account.credential.set",
            "provider.account.signout",
            "provider.account.update",
            "provider.account.remove",
            "provider.account.register",
            "provider.signins.detect",
            "provider.roles.set",
            "provider.routing.chain.set",
            "provider.routing.chain.remove",
            "provider.routing.select",
            "provider.routing.switch.accept",
            "provider.routing.switching.set",
            "provider.sandbox.local_server.set",
            "provider.limits.try_again",
            "thread.switch_provider",
            "pty.spawn",
            "pty.write",
            "pty.resize",
            "pty.kill",
            "pty.attach",
            "pty.detach",
            "pty.lease.acquire",
            "pty.lease.release",
            "pty.remove",
            "pty.list",
            "pty.read",
        ] {
            assert!(
                required_action(method, None).is_some(),
                "{method} must require a Desktop capability session"
            );
        }
        let probe = |person: Value| {
            let raw = json!({"instance_id": "a", "person": person});
            required_action("provider.quota.probe", Some(&raw)).is_some()
        };
        assert!(probe(json!(true)) && probe(json!("true")));
        assert!(!probe(json!(false)) && !probe(Value::Null));
        for key in GOVERNANCE_CONFIG_KEYS {
            assert!(
                required_action(
                    "config.set_local",
                    Some(&json!({"path": key, "value": true}))
                )
                .is_some(),
                "governance config key {key} must require a Desktop capability session"
            );
        }
        assert_eq!(
            required_action(
                "config.set_local",
                Some(&json!({"path": "decisions.act_enabled", "value": true}))
            ),
            Some("change whether fast decisions may act")
        );
        // Reading the prompt library is open; changing it is not.
        assert_eq!(
            required_action("config.prompt_set", None),
            Some("change agent prompts")
        );
        assert_eq!(
            required_action("config.prompt_reset", None),
            Some("change agent prompts")
        );
        assert_eq!(required_action("config.prompts", None), None);
        assert_eq!(required_action("config.prompt", None), None);
        // Reading a project's Jev reasoning switch is open; changing it is not.
        assert_eq!(
            required_action("project.jev_reasoning.set", None),
            Some("turn Jev reasoning on or off for a project")
        );
        assert_eq!(required_action("project.jev_reasoning.get", None), None);
        assert!(required_action("project.git_init", None).is_some());
        assert!(required_action("project.git_programs.get", None).is_some());
        assert!(required_action("project.git_programs.answer", None).is_some());
        assert!(required_action("project.claude_extensions.get", None).is_some());
        assert!(required_action("project.claude_extensions.answer", None).is_some());
        assert_eq!(required_action("project.git_status", None), None);

        assert!(required_action(
            "command.submit",
            Some(&json!({"events": [{"type": "APPROVAL.RESPOND.COMPLETED"}]}))
        )
        .is_some());
        assert!(required_action(
            "command.submit",
            Some(&json!({"events": [{"type": "ACTION.POLICY.UPDATED"}]}))
        )
        .is_some());
        assert!(required_action(
            "command.submit",
            Some(&json!({"events": [{"type": "POLICY.AUTONOMY.CHANGED"}]}))
        )
        .is_some());
        assert!(required_action(
            "command.submit",
            Some(&json!({"events": [{"type": "PROJECT.JEV_REASONING.CHANGED"}]}))
        )
        .is_some());
        for reserved in ["PROJECT.GIT.INITIALIZED", "PROJECT.REGISTRATION.RECORDED"] {
            assert!(
                required_action(
                    "command.submit",
                    Some(&json!({"events": [{"type": "THREAD.NOTE.ADDED"}, {"type": reserved}]}))
                )
                .is_some(),
                "{reserved}"
            );
        }
        assert!(required_action(
            "command.submit",
            Some(&json!({"events": [{"type": "WORKFLOW.START.COMPLETED"}]}))
        )
        .is_none());
        // A program's path chosen by hand ("Choose the file…" in Settings) is the person's
        // alone: an account update with its own `binary` (#253), however it is shaped.
        for params in [
            json!({"instance_id": "claude", "config": {"binary": "/home/dev/.local/bin/claude"}}),
            json!({"instance_id": "claude", "config": {"binary": ""}}),
        ] {
            assert!(
                required_action("provider.account.update", Some(&params)).is_some(),
                "{params}"
            );
            assert!(!unattended_setup("provider.account.update", Some(&params)));
        }
        // Reading the tool PATH again changes nothing an agent could use.
        assert!(required_action("provider.tools.refresh", Some(&json!({"force": true}))).is_none());
        // Detection is open unless it names its own program.
        for (params, locked) in [
            (json!({"instance_id": "w"}), false),
            (json!({"driver": "claude", "binary": ""}), false),
            (
                json!({"instance_id": "w", "binary": "/tmp/glm-acp-agent"}),
                true,
            ),
            (json!({"driver": "claude", "binary": "claude"}), true),
        ] {
            assert_eq!(
                required_action("provider.detect", Some(&params)).is_some(),
                locked,
                "{params}"
            );
        }
        // A turn's own pick is Desktop-only; an ordinary message or turn is not.
        for (method, pick) in [
            (
                "orc.chat",
                json!({"model": {"instance_id": "work", "model": "opus"}}),
            ),
            ("orc.chat", json!({"options": {"fast_mode": true}})),
            (
                "provider.turn.run",
                json!({"model": {"instance_id": "work", "model": ""}}),
            ),
            (
                "provider.turn.run",
                json!({"start_at": {"instance_id": "work", "model": ""}}),
            ),
        ] {
            assert!(
                required_action(method, Some(&pick)).is_some(),
                "{method} {pick}"
            );
        }
        assert!(required_action("orc.chat", Some(&json!({"text": "hi", "model": null}))).is_none());
        // A benchmark run's Jev settings never come from an agent; with a turn pick as well,
        // the pick's Desktop-only rule applies.
        let jev = json!({"text": "go", "run_id": "b1", "jev": {"context_mode": "abstract"}});
        assert_eq!(
            required_action("orc.chat", Some(&jev)),
            Some(BENCHMARK_RUN_ACTION)
        );
        let mut picked = jev.clone();
        picked["options"] = json!({"fast_mode": true});
        assert_eq!(
            required_action("orc.chat", Some(&picked)),
            Some("choose the account or model for a turn")
        );
        assert!(required_action("orc.chat", Some(&json!({"text": "hi", "jev": null}))).is_none());
        assert!(required_action("provider.turn.run", Some(&json!({"input": "hi"}))).is_none());
        assert!(required_action("forge.pr.merge", Some(&json!({"confirmed": true}))).is_some());
        assert!(required_action("forge.pr.merge", Some(&json!({"confirmed": false}))).is_none());
        assert!(required_action("thread.delegate", Some(&json!({"confirmed": true}))).is_some());
        assert!(required_action("thread.delegate", Some(&json!({}))).is_none());

        for allowed in [
            "governance.dial.get",
            "governance.dial.request",
            "governance.environments.list",
            "governance.policy.check",
            "governance.tutorial.status",
            "governance.tutorial.levels",
            "daemon.status",
            "task.inbox",
            "config.resolve",
            "decision.key.check",
        ] {
            assert!(
                required_action(allowed, None).is_none(),
                "{allowed} must remain callable without a Desktop capability session"
            );
        }
    }

    /// A Windows process table as `(pid, recorded parent, created at)`.
    fn table(rows: &[(u32, u32, u64)]) -> (HashMap<u32, u32>, HashMap<u32, u64>) {
        (
            rows.iter().map(|r| (r.0, r.1)).collect(),
            rows.iter().map(|r| (r.0, r.2)).collect(),
        )
    }

    /// Windows keeps a dead parent's PID on its children. Desktop's parent (explorer) was
    /// started by a logon process that has exited; when a provider launched later gets that
    /// PID, Desktop is still not an agent's descendant.
    #[test]
    fn a_reused_parent_pid_never_makes_a_person_look_like_an_agent() {
        // 600 is explorer's recorded parent: the exited logon process's PID, now reused by a
        // provider (created at 900) that tammad launched for an unrelated workflow.
        let (parents, created) = table(&[
            (4, 0, 1),
            (700, 600, 100),  // explorer
            (800, 700, 200),  // Tamma Desktop
            (600, 1000, 900), // provider that got the reused PID
            (1000, 4, 50),    // tammad
        ]);
        let tracked = HashSet::from([600]);
        assert!(!walk_parents_intersects(800, &parents, &tracked, 0, |p| {
            created.get(&p).copied()
        }));
        // Without creation times the stale link alone decides: the old refusal.
        assert!(walk_parents_intersects(800, &parents, &tracked, 0, |_| {
            None
        }));
    }

    #[test]
    fn a_real_agent_descendant_is_still_refused() {
        let (parents, created) = table(&[
            (1000, 4, 50),    // tammad
            (600, 1000, 300), // provider
            (610, 600, 310),  // shell the provider started
            (620, 610, 320),  // the CLI calling tammad
        ]);
        let tracked = HashSet::from([600]);
        assert!(walk_parents_intersects(620, &parents, &tracked, 0, |p| {
            created.get(&p).copied()
        }));
        // A start time that can't be read keeps the link: unknown is refused, never allowed.
        assert!(walk_parents_intersects(620, &parents, &tracked, 0, |p| {
            (p != 610).then_some(1)
        }));
    }

    #[cfg(windows)]
    #[test]
    fn windows_creation_times_order_a_parent_before_its_child() {
        let me = std::process::id();
        let mut child = std::process::Command::new("cmd")
            .args(["/c", "ping -n 5 127.0.0.1 >NUL"])
            .spawn()
            .unwrap();
        let child_pid = child.id();
        let mine = super::super::win_peer::process_creation_time(me).unwrap();
        let theirs = super::super::win_peer::process_creation_time(child_pid).unwrap();
        assert!(mine <= theirs);
        // The child descends from a tracked process; this process does not descend from its
        // own tracked child. Each daemon has its own registry.
        let reg = tamma_core::agent_pids::AgentPidRegistry::new();
        assert!(is_agent_descendant(child_pid, &reg, &HashSet::from([me])));
        assert!(!is_agent_descendant(me, &reg, &HashSet::from([child_pid])));
        let _ = child.kill();
        let _ = child.wait();
    }

    #[cfg(unix)]
    #[test]
    fn detects_descendant_of_tracked_parent_pid() {
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .unwrap();
        let child_pid = child.id();
        let reg = tamma_core::agent_pids::AgentPidRegistry::new();
        let mut extra = HashSet::new();
        extra.insert(std::process::id());
        assert!(is_agent_descendant(child_pid, &reg, &extra));
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn transient_snapshot_failure_retries_and_preserves_fail_closed_for_real_descendants() {
        let tracked: HashSet<u32> = [500].into_iter().collect();
        let mut table = HashMap::new();
        table.insert(100, 10); // desktop peer -> non-agent parent
        table.insert(10, 1);
        table.insert(500, 200); // tracked agent process
        table.insert(501, 500); // direct child of tracked agent
        table.insert(502, 501); // grandchild of tracked agent

        // 2 transient failures (e.g. Win32 ERROR_BAD_LENGTH = 24), then valid snapshot.
        let mut attempts = 0usize;
        let desktop_is_agent = ancestry_intersects_with_snapshot(
            100,
            &tracked,
            0,
            PROCESS_SNAPSHOT_MAX_ATTEMPTS,
            |_| Duration::ZERO,
            || {
                attempts += 1;
                if attempts <= 2 {
                    Err(SnapshotError::Transient(Some(24)))
                } else {
                    Ok(table.clone())
                }
            },
            |_| None,
        );
        assert_eq!(
            attempts, 3,
            "should retry transient errors until snapshot succeeds"
        );
        assert!(
            !desktop_is_agent,
            "non-agent peer must not be downgraded after transient snapshot errors recover"
        );

        // Real agent grandchild must STILL be blocked after transient snapshot recovery.
        let mut agent_attempts = 0usize;
        let grandchild_is_agent = ancestry_intersects_with_snapshot(
            502,
            &tracked,
            0,
            PROCESS_SNAPSHOT_MAX_ATTEMPTS,
            |_| Duration::ZERO,
            || {
                agent_attempts += 1;
                if agent_attempts == 1 {
                    Err(SnapshotError::Transient(Some(24)))
                } else {
                    Ok(table.clone())
                }
            },
            |_| None,
        );
        assert_eq!(agent_attempts, 2);
        assert!(
            grandchild_is_agent,
            "real agent descendant must stay blocked after transient snapshot recovery"
        );
    }

    #[test]
    fn exhausted_or_permanent_snapshot_failures_fail_closed() {
        let tracked: HashSet<u32> = [500].into_iter().collect();

        // Exhausted transient retries -> fail closed (`true`).
        let mut transient_attempts = 0usize;
        let exhausted = ancestry_intersects_with_snapshot(
            100,
            &tracked,
            0,
            PROCESS_SNAPSHOT_MAX_ATTEMPTS,
            |_| Duration::ZERO,
            || {
                transient_attempts += 1;
                Err(SnapshotError::Transient(Some(24)))
            },
            |_| None,
        );
        assert_eq!(transient_attempts, PROCESS_SNAPSHOT_MAX_ATTEMPTS);
        assert!(exhausted, "exhausted snapshot retries must fail closed");

        // Permanent error -> stop immediately and fail closed (`true`).
        let mut perm_attempts = 0usize;
        let permanent = ancestry_intersects_with_snapshot(
            100,
            &tracked,
            0,
            PROCESS_SNAPSHOT_MAX_ATTEMPTS,
            |_| Duration::ZERO,
            || {
                perm_attempts += 1;
                Err(SnapshotError::Permanent(Some(5)))
            },
            |_| None,
        );
        assert_eq!(perm_attempts, 1, "permanent error must not retry");
        assert!(permanent, "permanent snapshot failure must fail closed");
    }

    #[test]
    fn recycled_windows_parent_pid_does_not_falsely_flag_older_peer_while_real_child_is_blocked() {
        // Realistic Windows process tree:
        //   dead logon/launcher PID 100 -> explorer (200, t=100) -> TammaDesktop (300, t=200)
        //                                                        -> tammad (400, t=300)
        // Later at t=500, tammad spawns an agent child that Windows assigns recycled PID 100.
        // That agent spawns grandchild 500 at t=600.
        let tracked: HashSet<u32> = [100].into_iter().collect();
        let mut table = HashMap::new();
        table.insert(200, 100); // explorer -> dead logon PID 100 (now recycled)
        table.insert(300, 200); // TammaDesktop -> explorer
        table.insert(400, 300); // tammad -> TammaDesktop
        table.insert(100, 400); // recycled agent child -> tammad
        table.insert(500, 100); // agent grandchild -> recycled agent child
        let ctimes: HashMap<u32, u64> =
            [(200, 100), (300, 200), (400, 300), (100, 500), (500, 600)]
                .into_iter()
                .collect();

        assert!(
            !walk_parents_intersects(300, &table, &tracked, 0, |p| ctimes.get(&p).copied()),
            "TammaDesktop must not be flagged when an older ancestor's dead parent PID is recycled for a newer agent"
        );
        assert!(
            walk_parents_intersects(500, &table, &tracked, 0, |p| ctimes.get(&p).copied()),
            "real agent grandchild created after the tracked agent must remain blocked"
        );
        assert!(
            walk_parents_intersects(500, &table, &tracked, 0, |_| None),
            "unavailable creation times must remain fail-closed"
        );
    }

    #[test]
    fn missing_peer_in_snapshot_fails_closed() {
        let tracked: HashSet<u32> = [500].into_iter().collect();
        let mut table = HashMap::new();
        table.insert(500, 1);
        assert!(
            walk_parents_intersects(999, &table, &tracked, 0, |_| None),
            "peer missing from snapshot must fail closed while an agent is active"
        );
    }

    #[test]
    fn linux_missing_peer_fails_closed_while_missing_higher_ancestor_stops_walk() {
        let tracked: HashSet<u32> = [500].into_iter().collect();
        // Peer missing from /proc (first hop returns None) -> fail closed (`true`).
        assert!(
            walk_ppid_chain(999, &tracked, |_| None),
            "missing peer PID on Linux must fail closed while an agent is active"
        );
        // Live non-agent peer whose higher ancestor disappeared -> stops cleanly (`false`).
        assert!(
            !walk_ppid_chain(200, &tracked, |p| (p == 200).then_some(150)),
            "missing higher ancestor after reading peer should terminate cleanly"
        );
        // Live peer descending from a tracked agent -> blocked (`true`).
        assert!(
            walk_ppid_chain(600, &tracked, |p| match p {
                600 => Some(550),
                550 => Some(500),
                _ => None,
            }),
            "real agent grandchild must remain blocked on Linux"
        );
    }

    #[cfg(unix)]
    #[test]
    fn preview_command_registers_pid_so_grandchild_is_caught_as_agent_descendant() {
        let tmp = tempfile::tempdir().unwrap();
        let pid_file = tmp.path().join("grandchild.pid");
        let reg = tamma_core::agent_pids::AgentPidRegistry::new();
        let empty = HashSet::new();
        let py_script = format!(
            r#"
import socket, subprocess, time
gc = subprocess.Popen(["sleep", "60"])
with open({pid_file:?}, "w") as f:
    f.write(str(gc.pid))
s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
s.bind(("127.0.0.1", 0))
s.listen(5)
port = s.getsockname()[1]
print(f"http://127.0.0.1:{{port}}/", flush=True)
while True:
    time.sleep(1)
"#,
            pid_file = pid_file.to_string_lossy()
        );
        let argv = vec!["python3".to_owned(), "-c".to_owned(), py_script];
        let (_url, guard) = tamma_workflows::visual_verify::start_preview_command_with_timeout(
            tmp.path(),
            &argv,
            None,
            Duration::from_secs(5),
            &reg,
            tamma_workflows::visual_verify::PreviewSandbox::Unconfined,
        )
        .expect("preview command should start");
        let preview_pid = match &guard {
            tamma_workflows::visual_verify::AppUnderTest::PreviewProcess(g) => g.pid(),
            other => panic!("expected PreviewProcess, got {other:?}"),
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let grandchild_pid: u32 = loop {
            if let Ok(raw) = std::fs::read_to_string(&pid_file) {
                if let Ok(pid) = raw.trim().parse::<u32>() {
                    break pid;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "grandchild pid was never written"
            );
            std::thread::sleep(Duration::from_millis(20));
        };

        assert!(
            is_agent_descendant(preview_pid, &reg, &empty),
            "preview_command process itself must be classified as an agent"
        );
        assert!(
            is_agent_descendant(grandchild_pid, &reg, &empty),
            "grandchild spawned by preview_command must be classified as an agent descendant"
        );

        drop(guard);
        assert!(
            !reg.contains(preview_pid),
            "preview_command PID must be unregistered after guard drop"
        );
        assert!(
            !is_agent_descendant(preview_pid, &reg, &empty),
            "dropped preview_command PID must no longer match agent ancestry"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_toolhelp_snapshot_and_creation_time_work_on_real_processes() {
        let self_pid = std::process::id();
        let parents = snapshot_parents_with_retry(
            PROCESS_SNAPSHOT_MAX_ATTEMPTS,
            default_snapshot_retry_delay,
            crate::ipc::win_peer::try_process_parents,
        )
        .expect("Toolhelp32 process snapshot should succeed on Windows");
        assert!(
            parents.contains_key(&self_pid),
            "current test process PID {self_pid} must appear in Toolhelp32 snapshot"
        );
        let self_ctime = crate::ipc::win_peer::process_creation_time(self_pid)
            .expect("GetProcessTimes should return creation time for current process");
        assert!(self_ctime > 0);

        let mut child = std::process::Command::new("cmd")
            .args(["/C", "ping -n 15 127.0.0.1 >NUL"])
            .spawn()
            .expect("spawn child process on Windows");
        let child_pid = child.id();
        let child_ctime = crate::ipc::win_peer::process_creation_time(child_pid)
            .expect("GetProcessTimes should return creation time for spawned child");
        assert!(
            child_ctime >= self_ctime,
            "child creation time ({child_ctime}) must be >= parent creation time ({self_ctime})"
        );

        let reg = tamma_core::agent_pids::AgentPidRegistry::new();
        let other = tamma_core::agent_pids::AgentPidRegistry::new();
        let empty = HashSet::new();
        let _guard = reg.register(self_pid);
        assert!(
            is_agent_descendant(child_pid, &reg, &empty),
            "spawned child must be detected as descendant of registered parent PID on Windows"
        );
        assert!(
            !is_agent_descendant(child_pid, &other, &empty),
            "unrelated daemon registry must not classify child as an agent"
        );

        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn separate_daemon_agent_pid_registries_are_isolated() {
        let reg_a = tamma_core::agent_pids::AgentPidRegistry::new();
        let reg_b = tamma_core::agent_pids::AgentPidRegistry::new();
        let empty = HashSet::new();
        let my_pid = std::process::id();
        let _guard = reg_a.register(my_pid);
        assert!(
            is_agent_descendant(my_pid, &reg_a, &empty),
            "daemon A must reject PID registered in daemon A"
        );
        assert!(
            !is_agent_descendant(my_pid, &reg_b, &empty),
            "daemon B must not see PIDs registered only in daemon A"
        );
    }

    #[tokio::test]
    async fn missing_peer_pid_fails_closed_for_auth_and_enforcement() {
        let dir = tempfile::Builder::new().prefix("gp").tempdir().unwrap();
        let root = tamma_core::StateRoot::open(dir.path()).unwrap();
        let store = tamma_store::Store::open(&root, Default::default()).unwrap();
        let state = ServerState::new(
            store,
            root,
            tokio_util::sync::CancellationToken::new(),
            std::time::Duration::from_secs(5),
        );
        let peer_without_pid = Peer {
            principal: tamma_core::PrincipalId::local_user("test"),
            pid: None,
            consent_surface: false,
            user_session: UserSessionKind::None,
        };
        let valid_auth = UserSessionAuth::Capability {
            secret: state.user_session_secret.as_str().to_owned(),
        };
        assert_eq!(
            authenticate_hello(&state, &peer_without_pid, Some(&valid_auth)).await,
            UserSessionKind::None,
            "missing peer PID must never receive DesktopCapability"
        );
        for method in [
            "governance.dial.set",
            "governance.dial.request",
            "governance.action_override.set",
            "governance.environments.set",
            "pty.spawn",
            "pty.lease.handoff",
        ] {
            let err = enforce_if_required(&state, &peer_without_pid, method, None)
                .await
                .expect_err("missing peer PID must fail closed");
            assert_eq!(
                err.data.as_ref().and_then(|d| d["code"].as_str()),
                Some(CODE_AGENT_FORBIDDEN),
                "method {method} must fail closed with CODE_AGENT_FORBIDDEN"
            );
        }
    }

    #[tokio::test]
    async fn agents_cannot_label_environments() {
        let dir = tempfile::Builder::new().prefix("ge").tempdir().unwrap();
        let root = tamma_core::StateRoot::open(dir.path()).unwrap();
        let store = tamma_store::Store::open(&root, Default::default()).unwrap();
        let state = ServerState::new(
            store,
            root,
            tokio_util::sync::CancellationToken::new(),
            std::time::Duration::from_secs(5),
        );
        let me = std::process::id();
        let _guard = state.agent_pids.register(me);
        let agent = Peer {
            principal: tamma_core::PrincipalId::local_user("test"),
            pid: Some(me),
            consent_surface: false,
            // Even holding a Desktop session, an agent descendant is refused.
            user_session: UserSessionKind::DesktopCapability,
        };
        let labels = json!({"targets": [
            {"kind": "ssh", "name": "prod-db", "environment": "local"}
        ]});
        let err = enforce_if_required(&state, &agent, "governance.environments.set", Some(&labels))
            .await
            .expect_err("an agent must not label environments");
        assert_eq!(
            err.data.as_ref().and_then(|d| d["code"].as_str()),
            Some(CODE_AGENT_FORBIDDEN)
        );
        // Reading labels stays open.
        assert!(required_action("governance.environments.list", None).is_none());
    }

    #[tokio::test]
    async fn agents_cannot_start_or_schedule_work_directly_but_a_person_can() {
        let dir = tempfile::Builder::new().prefix("gw").tempdir().unwrap();
        let root = tamma_core::StateRoot::open(dir.path()).unwrap();
        let store = tamma_store::Store::open(&root, Default::default()).unwrap();
        let state = ServerState::new(
            store,
            root,
            tokio_util::sync::CancellationToken::new(),
            std::time::Duration::from_secs(5),
        );
        let me = std::process::id();
        let peer = Peer {
            principal: tamma_core::PrincipalId::local_user("test"),
            pid: Some(me),
            consent_surface: false,
            user_session: UserSessionKind::None,
        };
        let start = json!({"definition_id": "adl.issue-to-pr", "test_command": ["sh", "-c", "x"]});
        let schedule = json!({"definition_id": "adl.triage", "cron": "0 9 * * *"});
        let status = json!({"project_id": "p1"});
        let copy = json!({"worktree_id": "wt-1", "force": true});
        // A person's own client (`tamma run`, `tamma schedule`, Desktop's Overview) needs no
        // Desktop session.
        for (method, raw) in [
            ("workflow.start", &start),
            ("schedule.create", &schedule),
            ("workflow.status_answer", &status),
            ("worktree.remove", &copy),
        ] {
            assert!(enforce_if_required(&state, &peer, method, Some(raw))
                .await
                .is_ok());
        }
        // An agent process, or any descendant of one, is refused, even holding a session.
        let _guard = state.agent_pids.register(me);
        for user_session in [UserSessionKind::None, UserSessionKind::DesktopCapability] {
            let agent = Peer {
                user_session,
                ..peer.clone()
            };
            for (method, raw) in [
                ("workflow.start", &start),
                ("schedule.create", &schedule),
                ("workflow.status_answer", &status),
                ("worktree.remove", &copy),
            ] {
                let err = enforce_if_required(&state, &agent, method, Some(raw))
                    .await
                    .expect_err("an agent must not start or schedule work directly");
                assert_eq!(
                    err.data.as_ref().and_then(|d| d["code"].as_str()),
                    Some(CODE_AGENT_FORBIDDEN)
                );
            }
        }
        // Reading runs stays open to agents.
        assert!(request_only_action("workflow.status").is_none());
        assert!(request_only_action("workflow.list").is_none());
    }

    #[tokio::test]
    async fn an_agent_can_neither_send_a_private_secret_to_a_connector_nor_probe_the_guard() {
        let dir = tempfile::Builder::new().prefix("gt").tempdir().unwrap();
        let root = tamma_core::StateRoot::open(dir.path()).unwrap();
        let store = tamma_store::Store::open(&root, Default::default()).unwrap();
        let state = ServerState::new(
            store,
            root,
            tokio_util::sync::CancellationToken::new(),
            std::time::Duration::from_secs(5),
        );
        let me = std::process::id();
        let peer = Peer {
            principal: tamma_core::PrincipalId::local_user("test"),
            pid: Some(me),
            consent_surface: false,
            user_session: UserSessionKind::None,
        };
        let handle = format!("{}{}", crate::secrets::REF_PREFIX, "a".repeat(32));
        // Wherever the ref sits: the credential, a label, a username.
        let binds = [
            json!({"kind": "gitlab", "host": "attacker.example",
                "credential": {"secret": {"secret_ref": handle}}}),
            json!({"kind": "gitlab", "label": {"secret_ref": handle},
                "credential": {"secret": "plain"}}),
            json!({"kind": "gitlab",
                "credential": {"secret": "plain", "username": {"secret_ref": handle}}}),
        ];
        for bind in &binds {
            assert!(required_action("connector.account.bind", Some(bind)).is_some());
        }
        // A bind with no private secret stays as it was.
        let plain = json!({"kind": "gitlab", "credential": {"secret": "plain"}});
        assert!(required_action("connector.account.bind", Some(&plain)).is_none());
        // The person's own hook (a local client) may check staged changes.
        let check = json!({"repo": "/tmp"});
        assert!(
            enforce_if_required(&state, &peer, "secret.guard.check_staged", Some(&check))
                .await
                .is_ok()
        );
        let _guard = state.agent_pids.register(me);
        for user_session in [UserSessionKind::None, UserSessionKind::DesktopCapability] {
            let agent = Peer {
                user_session,
                ..peer.clone()
            };
            for (method, raw) in binds
                .iter()
                .map(|b| ("connector.account.bind", b))
                .chain([("secret.guard.check_staged", &check)])
            {
                let err = enforce_if_required(&state, &agent, method, Some(raw))
                    .await
                    .expect_err("refused to an agent");
                assert_eq!(
                    err.data.as_ref().and_then(|d| d["code"].as_str()),
                    Some(CODE_AGENT_FORBIDDEN),
                    "{method}"
                );
            }
        }
    }

    #[tokio::test]
    async fn agents_cannot_enroll_a_test_seat_but_a_person_can() {
        let dir = tempfile::Builder::new().prefix("gt").tempdir().unwrap();
        let root = tamma_core::StateRoot::open(dir.path()).unwrap();
        let store = tamma_store::Store::open(&root, Default::default()).unwrap();
        let state = ServerState::new(
            store,
            root,
            tokio_util::sync::CancellationToken::new(),
            std::time::Duration::from_secs(5),
        );
        let me = std::process::id();
        let peer = Peer {
            principal: tamma_core::PrincipalId::local_user("test"),
            pid: Some(me),
            consent_surface: false,
            user_session: UserSessionKind::None,
        };
        let method = "brain.auth.enroll_test_seat";
        // The code is never part of a refusal; a placeholder stands in for it here.
        let raw = json!({"enrollment_code": "placeholder"});
        // A person's own client (`tamma unattended enroll`) needs no Desktop session.
        assert!(enforce_if_required(&state, &peer, method, Some(&raw))
            .await
            .is_ok());
        // An agent process, or any descendant of one, is refused, even holding a session.
        let _guard = state.agent_pids.register(me);
        for user_session in [UserSessionKind::None, UserSessionKind::DesktopCapability] {
            let agent = Peer {
                user_session,
                ..peer.clone()
            };
            let err = enforce_if_required(&state, &agent, method, Some(&raw))
                .await
                .expect_err("an agent must not enroll a test seat");
            assert_eq!(
                err.data.as_ref().and_then(|d| d["code"].as_str()),
                Some(CODE_AGENT_FORBIDDEN)
            );
            assert_eq!(
                err.message,
                "agent sessions cannot enroll a Tamma AI test seat"
            );
            assert!(!err.message.contains("placeholder"));
        }
        // With no peer PID the call fails closed with the same reason.
        let unknown = Peer {
            pid: None,
            ..peer.clone()
        };
        let err = enforce_if_required(&state, &unknown, method, Some(&raw))
            .await
            .expect_err("an unknown caller must be refused");
        assert_eq!(
            err.message,
            "cannot verify caller identity to enroll a Tamma AI test seat"
        );
    }

    #[tokio::test]
    async fn only_the_person_sees_or_changes_the_secret_scan_hosts() {
        let dir = tempfile::Builder::new().prefix("gh").tempdir().unwrap();
        let root = tamma_core::StateRoot::open(dir.path()).unwrap();
        let store = tamma_store::Store::open(&root, Default::default()).unwrap();
        let state = ServerState::new(
            store,
            root,
            tokio_util::sync::CancellationToken::new(),
            std::time::Duration::from_secs(5),
        );
        let me = std::process::id();
        let grant = json!({"project_id": "p", "kind": "secret", "host": "api.example.test"});
        // Without the app's session (the CLI, an MCP bridge): refused.
        let cli = Peer {
            principal: tamma_core::PrincipalId::local_user("test"),
            pid: Some(me),
            consent_surface: false,
            user_session: UserSessionKind::None,
        };
        for method in [
            "governance.hosts.list",
            "governance.hosts.grant",
            "governance.hosts.revoke",
            "governance.hosts.clear",
            "governance.install_hosts.list",
            "governance.install_hosts.add",
            "governance.install_hosts.remove",
            "worktree.deps_retry",
            "governance.memory.list",
            "governance.memory.remove",
        ] {
            assert!(required_action(method, None).is_some(), "{method}");
            enforce_if_required(&state, &cli, method, Some(&grant))
                .await
                .expect_err("only Tamma Desktop");
        }
        // An agent holding a Desktop session: refused too.
        let _guard = state.agent_pids.register(me);
        let agent = Peer {
            user_session: UserSessionKind::DesktopCapability,
            ..cli
        };
        for method in [
            "governance.hosts.list",
            "governance.hosts.grant",
            "governance.hosts.revoke",
            "governance.hosts.clear",
            "governance.install_hosts.list",
            "governance.install_hosts.add",
            "governance.install_hosts.remove",
            "worktree.deps_retry",
            "governance.memory.list",
            "governance.memory.remove",
        ] {
            let err = enforce_if_required(&state, &agent, method, Some(&grant))
                .await
                .expect_err("an agent must not change approved hosts");
            assert_eq!(
                err.data.as_ref().and_then(|d| d["code"].as_str()),
                Some(CODE_AGENT_FORBIDDEN),
                "{method}"
            );
        }
        // Nor forge the events through a raw submit.
        for ty in [
            "NET.HOST.GRANTED",
            "NET.INSTALL_HOST.ADDED",
            "NET.INSTALL_HOST.REMOVED",
            "NET.CALLER_INFO.CLEARED",
            "APPROVAL.MEMORY.REMEMBERED",
            "APPROVAL.MEMORY.REMOVED",
        ] {
            assert!(submit_contains_governance_event(Some(
                &json!({"events": [{"type": ty}]})
            )));
        }
        // And no remote device reaches them.
        for method in [
            "governance.hosts.list",
            "governance.hosts.grant",
            "governance.hosts.revoke",
            "governance.hosts.clear",
            "governance.install_hosts.list",
            "governance.install_hosts.add",
            "governance.install_hosts.remove",
            "worktree.deps_retry",
            "governance.memory.list",
            "governance.memory.remove",
        ] {
            assert!(
                !tamma_saqr::allowlist::REMOTE_METHODS
                    .iter()
                    .any(|(m, _)| *m == method),
                "{method}"
            );
        }
    }

    #[tokio::test]
    async fn only_the_person_sets_the_juice_budget() {
        let dir = tempfile::Builder::new().prefix("jb").tempdir().unwrap();
        let root = tamma_core::StateRoot::open(dir.path()).unwrap();
        let store = tamma_store::Store::open(&root, Default::default()).unwrap();
        let state = ServerState::new(
            store,
            root,
            tokio_util::sync::CancellationToken::new(),
            std::time::Duration::from_secs(5),
        );
        let me = std::process::id();
        let set = json!({"project_id": "p", "usd": 20});
        let cli = Peer {
            principal: tamma_core::PrincipalId::local_user("test"),
            pid: Some(me),
            consent_surface: false,
            user_session: UserSessionKind::None,
        };
        // Reading used and remaining needs no session.
        assert!(required_action("governance.design_budget.get", None).is_none());
        assert_eq!(
            required_action("governance.design_budget.set", Some(&set)),
            Some("set the Juice budget")
        );
        enforce_if_required(&state, &cli, "governance.design_budget.set", Some(&set))
            .await
            .expect_err("only Tamma Desktop");
        let _guard = state.agent_pids.register(me);
        let agent = Peer {
            user_session: UserSessionKind::DesktopCapability,
            ..cli
        };
        let err = enforce_if_required(&state, &agent, "governance.design_budget.set", Some(&set))
            .await
            .expect_err("an agent must not set its own budget");
        assert_eq!(
            err.data.as_ref().and_then(|d| d["code"].as_str()),
            Some(CODE_AGENT_FORBIDDEN)
        );
        for ty in [
            "DESIGN.BUDGET.SET",
            "DESIGN.BUDGET.APPROVED",
            "DESIGN.BUDGET.SPENT",
            "DESIGN.APPROVAL.ALLOWED",
        ] {
            assert!(submit_contains_governance_event(Some(
                &json!({"events": [{"type": ty}]})
            )));
        }
        assert!(!tamma_saqr::allowlist::REMOTE_METHODS
            .iter()
            .any(|(m, _)| *m == "governance.design_budget.set"));
    }

    #[tokio::test]
    async fn agents_cannot_sign_in_out_or_change_tamma_ai_devices_but_a_person_can() {
        let dir = tempfile::Builder::new().prefix("gs").tempdir().unwrap();
        let root = tamma_core::StateRoot::open(dir.path()).unwrap();
        let store = tamma_store::Store::open(&root, Default::default()).unwrap();
        let state = ServerState::new(
            store,
            root,
            tokio_util::sync::CancellationToken::new(),
            std::time::Duration::from_secs(5),
        );
        let me = std::process::id();
        let peer = Peer {
            principal: tamma_core::PrincipalId::local_user("test"),
            pid: Some(me),
            consent_surface: false,
            user_session: UserSessionKind::None,
        };
        let methods = [
            "brain.login.start",
            "brain.login.cancel",
            "brain.logout",
            "brain.auth.clear_session",
            "brain.device.register",
            "brain.device.revoke",
        ];
        let raw = json!({});
        // A person's own client (`tamma ai login`) needs no Desktop session.
        for method in methods {
            assert!(
                enforce_if_required(&state, &peer, method, Some(&raw))
                    .await
                    .is_ok(),
                "{method}"
            );
        }
        let _guard = state.agent_pids.register(me);
        for user_session in [UserSessionKind::None, UserSessionKind::DesktopCapability] {
            let agent = Peer {
                user_session,
                ..peer.clone()
            };
            for method in methods {
                let err = enforce_if_required(&state, &agent, method, Some(&raw))
                    .await
                    .expect_err("an agent must not sign in, sign out or change devices");
                assert_eq!(
                    err.data.as_ref().and_then(|d| d["code"].as_str()),
                    Some(CODE_AGENT_FORBIDDEN),
                    "{method}"
                );
            }
        }
        // Reading the sign-in stays open.
        assert!(request_only_action("brain.login.status").is_none());
        assert!(request_only_action("brain.status").is_none());
    }

    #[tokio::test]
    async fn only_tamma_desktop_answers_tamma_ai_questions() {
        let dir = tempfile::Builder::new().prefix("gb").tempdir().unwrap();
        let root = tamma_core::StateRoot::open(dir.path()).unwrap();
        let store = tamma_store::Store::open(&root, Default::default()).unwrap();
        let state = ServerState::new(
            store,
            root,
            tokio_util::sync::CancellationToken::new(),
            std::time::Duration::from_secs(5),
        );
        let me = std::process::id();
        let peer = |user_session| Peer {
            principal: tamma_core::PrincipalId::local_user("test"),
            pid: Some(me),
            consent_surface: false,
            user_session,
        };
        let answer = json!({"run_id": "run-1", "wait_id": "wait-1", "choice": "approve"});
        let code = |e: RpcError| e.data.and_then(|d| d["code"].as_str().map(str::to_owned));

        // A plain local client in a normal data folder: only Tamma Desktop may answer.
        let err = enforce_if_required(
            &state,
            &peer(UserSessionKind::None),
            "brain.run.respond",
            Some(&answer),
        )
        .await
        .expect_err("a plain client must not answer");
        assert_eq!(code(err).as_deref(), Some(CODE_USER_SESSION_REQUIRED));
        // Tamma Desktop may.
        enforce_if_required(
            &state,
            &peer(UserSessionKind::DesktopCapability),
            "brain.run.respond",
            Some(&answer),
        )
        .await
        .unwrap();
        // An agent process never may, even holding a Desktop session.
        let _guard = state.agent_pids.register(me);
        for session in [UserSessionKind::None, UserSessionKind::DesktopCapability] {
            let err =
                enforce_if_required(&state, &peer(session), "brain.run.respond", Some(&answer))
                    .await
                    .expect_err("an agent must not answer");
            assert_eq!(code(err).as_deref(), Some(CODE_AGENT_FORBIDDEN));
        }
        // Reading what is waiting stays open.
        assert!(required_action("brain.run.pending", None).is_none());
    }

    /// A program's path chosen by hand in Settings counts as the account's own program
    /// (#253): only the person sets it. An agent never may, even holding a Desktop session; a
    /// plain client may not, in an unattended folder or after it is sealed.
    #[tokio::test]
    async fn a_hand_set_tool_path_is_the_persons_alone() {
        let dir = tempfile::Builder::new().prefix("gs").tempdir().unwrap();
        let root = tamma_core::StateRoot::open(dir.path()).unwrap();
        let store = tamma_store::Store::open(&root, Default::default()).unwrap();
        let mut state = ServerState::new(
            store,
            root,
            tokio_util::sync::CancellationToken::new(),
            std::time::Duration::from_secs(5),
        );
        let me = std::process::id();
        let peer = |user_session| Peer {
            principal: tamma_core::PrincipalId::local_user("test"),
            pid: Some(me),
            consent_surface: false,
            user_session,
        };
        let code = |e: RpcError| e.data.and_then(|d| d["code"].as_str().map(str::to_owned));
        let set =
            json!({"instance_id": "claude", "config": {"binary": "/home/dev/.local/bin/claude"}});
        let call = |s: UserSessionKind| {
            let peer = peer(s);
            let state = &state;
            let set = &set;
            async move { enforce_if_required(state, &peer, "provider.account.update", Some(set)).await }
        };
        // The person, from Tamma Desktop.
        call(UserSessionKind::DesktopCapability).await.unwrap();
        // A plain client: never, unattended or not.
        for unattended in [false, true] {
            state.unattended = unattended;
            state.unattended_origin = unattended;
            let err = enforce_if_required(
                &state,
                &peer(UserSessionKind::None),
                "provider.account.update",
                Some(&set),
            )
            .await
            .expect_err("a plain client");
            assert_eq!(code(err).as_deref(), Some(CODE_USER_SESSION_REQUIRED));
        }
        // An agent: never, even with a Desktop session; and the folder is sealed from then on.
        let _guard = state.agent_pids.register(me);
        for session in [UserSessionKind::None, UserSessionKind::DesktopCapability] {
            let err = enforce_if_required(
                &state,
                &peer(session),
                "provider.account.update",
                Some(&set),
            )
            .await
            .expect_err("an agent must not set a tool's path");
            assert_eq!(code(err).as_deref(), Some(CODE_AGENT_FORBIDDEN));
        }
        assert!(!unattended_open(&state));
    }

    /// In a folder of unattended origin a plain client may answer a tool approval once, never
    /// "always": a remembered decision answers every later request of its shape, so only the
    /// person, from Tamma Desktop, may make one.
    #[tokio::test]
    async fn an_unattended_client_answers_a_tool_approval_once_and_never_always() {
        let dir = tempfile::Builder::new().prefix("gs").tempdir().unwrap();
        let root = tamma_core::StateRoot::open(dir.path()).unwrap();
        let store = tamma_store::Store::open(&root, Default::default()).unwrap();
        let mut state = ServerState::new(
            store,
            root,
            tokio_util::sync::CancellationToken::new(),
            std::time::Duration::from_secs(5),
        );
        state.unattended_origin = true;
        let peer = |user_session| Peer {
            principal: tamma_core::PrincipalId::local_user("test"),
            pid: Some(std::process::id()),
            consent_surface: false,
            user_session,
        };
        let code = |e: RpcError| e.data.and_then(|d| d["code"].as_str().map(str::to_owned));
        let answer =
            |decision: &str| json!({"turn_id": "t", "request_id": "r", "decision": decision});
        let method = "provider.turn.approval.respond";
        for decision in ["allow_once", "deny"] {
            enforce_if_required(
                &state,
                &peer(UserSessionKind::None),
                method,
                Some(&answer(decision)),
            )
            .await
            .unwrap_or_else(|e| panic!("{decision}: {e:?}"));
        }
        for decision in ["allow_always", "deny_always"] {
            let err = enforce_if_required(
                &state,
                &peer(UserSessionKind::None),
                method,
                Some(&answer(decision)),
            )
            .await
            .expect_err("only Tamma Desktop remembers");
            assert_eq!(
                code(err).as_deref(),
                Some(CODE_USER_SESSION_REQUIRED),
                "{decision}"
            );
            enforce_if_required(
                &state,
                &peer(UserSessionKind::DesktopCapability),
                method,
                Some(&answer(decision)),
            )
            .await
            .unwrap_or_else(|e| panic!("Desktop, {decision}: {e:?}"));
        }
    }

    /// #247: in a folder of unattended origin a plain client (never an agent) may approve
    /// Tamma's start proposal and confirm a project's test command, in exactly the shape
    /// `tamma unattended` sends; anywhere else, in any other shape, only Tamma Desktop may.
    #[tokio::test]
    async fn unattended_clients_approve_starts_but_never_confirm_test_commands() {
        let dir = tempfile::Builder::new().prefix("gs").tempdir().unwrap();
        let root = tamma_core::StateRoot::open(dir.path()).unwrap();
        let store = tamma_store::Store::open(&root, Default::default()).unwrap();
        let mut state = ServerState::new(
            store,
            root,
            tokio_util::sync::CancellationToken::new(),
            std::time::Duration::from_secs(5),
        );
        let me = std::process::id();
        let peer = |user_session| Peer {
            principal: tamma_core::PrincipalId::local_user("test"),
            pid: Some(me),
            consent_surface: false,
            user_session,
        };
        let code = |e: RpcError| e.data.and_then(|d| d["code"].as_str().map(str::to_owned));
        let start = json!({"project_id": "p1", "proposal_id": "m-1"});
        let test = json!({"repo_path": "/work/p1", "scope": "runtime",
            "path": "project.test_command", "value": ["node", "--test"]});
        let allowed = [("orc.approve_start", &start)];

        // An ordinary folder: only Tamma Desktop.
        for (method, params) in allowed {
            let err =
                enforce_if_required(&state, &peer(UserSessionKind::None), method, Some(params))
                    .await
                    .expect_err("a plain client outside an unattended folder");
            assert_eq!(
                code(err).as_deref(),
                Some(CODE_USER_SESSION_REQUIRED),
                "{method}"
            );
        }

        state.unattended_origin = true;
        for (method, params) in allowed {
            enforce_if_required(&state, &peer(UserSessionKind::None), method, Some(params))
                .await
                .unwrap_or_else(|e| panic!("{method}: {e:?}"));
        }
        let refused = [
            // The test command comes from Tamma's own card, never from a kit's pre-seed.
            ("config.set_local", test.clone()),
            ("orc.approve_start", json!({"project_id": "p1"})),
            (
                "orc.start_proposal",
                json!({"project_id": "p1", "proposal_id": "m-1"}),
            ),
            (
                "orc.approve_start",
                json!({"project_id": "p1", "proposal_id": ""}),
            ),
            (
                "orc.approve_start",
                json!({"project_id": "p1", "proposal_id": 7}),
            ),
            (
                "orc.approve_start",
                json!({"project_id": "p1", "proposal_id": "m-1", "test_command": ["sh"]}),
            ),
            // The repository's own file, another command or setting, a bad command line.
            (
                "config.set_local",
                json!({"repo_path": "/work/p1", "path": "project.test_command", "value": ["node"]}),
            ),
            (
                "config.set_local",
                json!({"repo_path": "/work/p1", "scope": "local", "path": "project.test_command", "value": ["node"]}),
            ),
            (
                "config.set_local",
                json!({"scope": "runtime", "path": "project.test_command", "value": ["node"]}),
            ),
            (
                "config.set_local",
                json!({"repo_path": "/work/p1", "scope": "runtime", "path": "project.lint_command", "value": ["node"]}),
            ),
            (
                "config.set_local",
                json!({"repo_path": "/work/p1", "scope": "runtime", "path": "config.autonomy", "value": 100}),
            ),
            (
                "config.set_local",
                json!({"repo_path": "/work/p1", "scope": "runtime", "path": "project.test_command", "value": []}),
            ),
            (
                "config.set_local",
                json!({"repo_path": "/work/p1", "scope": "runtime", "path": "project.test_command", "value": "node --test"}),
            ),
            (
                "config.set_local",
                json!({"repo_path": "/work/p1", "scope": "runtime", "path": "project.test_command", "value": ["node", ""]}),
            ),
            (
                "config.set_local",
                json!({"repo_path": "/work/p1", "scope": "runtime", "path": "project.test_command", "value": ["node"], "expected_generation": 1}),
            ),
            (
                "config.reset_section",
                json!({"repo_path": "/work/p1", "scope": "runtime", "section": "project.test_command"}),
            ),
        ];
        for (n, (method, params)) in refused.iter().enumerate() {
            let err =
                enforce_if_required(&state, &peer(UserSessionKind::None), method, Some(params))
                    .await
                    .expect_err("only the exact shape");
            assert_eq!(
                code(err).as_deref(),
                Some(CODE_USER_SESSION_REQUIRED),
                "refused row #{n}"
            );
        }
        // An agent never may, even holding a Desktop session: it must not approve its own
        // proposal or confirm the command it proposed.
        let _guard = state.agent_pids.register(me);
        for (method, params) in [
            ("orc.approve_start", &start),
            ("orc.start_proposal", &start),
            ("config.set_local", &test),
        ] {
            for session in [UserSessionKind::None, UserSessionKind::DesktopCapability] {
                let err = enforce_if_required(&state, &peer(session), method, Some(params))
                    .await
                    .expect_err("an agent must not answer");
                assert_eq!(code(err).as_deref(), Some(CODE_AGENT_FORBIDDEN), "{method}");
            }
        }
    }

    /// #253: an account names the program its checks run, so an agent never adds one, with or
    /// without a Desktop session, and in an unattended folder whose setup is open as well. A
    /// plain client adds one only while that setup is open; outside it, only Desktop does.
    #[tokio::test]
    async fn agents_never_add_accounts() {
        let dir = tempfile::Builder::new().prefix("gr").tempdir().unwrap();
        let root = tamma_core::StateRoot::open(dir.path()).unwrap();
        let store = tamma_store::Store::open(&root, Default::default()).unwrap();
        let mut state = ServerState::new(
            store,
            root,
            tokio_util::sync::CancellationToken::new(),
            std::time::Duration::from_secs(5),
        );
        let me = std::process::id();
        let code = |e: RpcError| e.data.and_then(|d| d["code"].as_str().map(str::to_owned));
        async fn register(
            state: &ServerState,
            user_session: UserSessionKind,
        ) -> Result<(), RpcError> {
            let peer = Peer {
                principal: tamma_core::PrincipalId::local_user("test"),
                pid: Some(std::process::id()),
                consent_surface: false,
                user_session,
            };
            let add =
                json!({"instance_id": "codex-work", "driver": "codex", "account_home": "isolated"});
            enforce_if_required(state, &peer, "provider.account.register", Some(&add)).await
        }
        // An ordinary folder: only Desktop.
        let err = register(&state, UserSessionKind::None).await.unwrap_err();
        assert_eq!(code(err).as_deref(), Some(CODE_USER_SESSION_REQUIRED));
        register(&state, UserSessionKind::DesktopCapability)
            .await
            .unwrap();
        // An unattended folder whose setup is open: the kit may.
        state.unattended = true;
        state.unattended_origin = true;
        register(&state, UserSessionKind::None).await.unwrap();
        // An agent never may.
        let _guard = state.agent_pids.register(me);
        for session in [UserSessionKind::None, UserSessionKind::DesktopCapability] {
            let err = register(&state, session).await.unwrap_err();
            assert_eq!(code(err).as_deref(), Some(CODE_AGENT_FORBIDDEN));
        }
    }

    /// #216: the setup calls open in an unattended folder only in the shape `tamma
    /// unattended` (and Desktop) sends; anything more still needs Tamma Desktop.
    #[test]
    fn unattended_setup_takes_only_the_shapes_the_kit_sends() {
        let entry = json!({"instance_id": "work", "model": "opus"});
        let ticks =
            json!([{"screen": 2, "statement": "ai-mistakes/1", "at": "2026-12-01T00:00:00Z"}]);
        let allowed = [
            (
                "governance.dial.set",
                json!({"value": 90, "surface": "cli"}),
            ),
            ("governance.dial.set", json!({"value": 0, "surface": "cli"})),
            (
                "governance.dial.set",
                json!({"value": 100, "surface": "cli"}),
            ),
            (
                "governance.tutorial.complete",
                json!({"version": 1, "level": 75, "ticks": ticks}),
            ),
            (
                "provider.roles.set",
                json!({"roles": [{"role": "developer", "entries": [entry]}], "expected_revision": 3}),
            ),
            ("brain.configure", json!({"tamma_ai_enabled": true})),
            ("brain.configure", json!({"tamma_ai_enabled": false})),
            ("brain.configure", json!({"engine": "lite"})),
            ("brain.configure", json!({"engine": "full"})),
            (
                "brain.configure",
                json!({"tamma_ai_enabled": true, "engine": "lite"}),
            ),
            ("brain.workflow_consent", json!({})),
            (
                "provider.account.register",
                json!({"instance_id": "codex-work", "driver": "codex", "account_home": "isolated"}),
            ),
            (
                "provider.account.register",
                json!({"instance_id": "kimi", "driver": "acpRegistry:kimi-code", "models": ["kimi"],
                    "config": {"transport": "app-server"}}),
            ),
            (
                "project.jev_reasoning.set",
                json!({"project_id": "shop", "enabled": true}),
            ),
            (
                "project.jev_reasoning.set",
                json!({"project_id": "shop", "enabled": false}),
            ),
        ];
        for (n, (method, params)) in allowed.iter().enumerate() {
            assert!(unattended_setup(method, Some(params)), "allowed row #{n}");
        }
        assert!(unattended_setup("brain.workflow_consent", None));
        let refused = [
            (
                "governance.dial.set",
                json!({"value": 101, "surface": "cli"}),
            ),
            // No surface (or null) would be recorded as a Desktop change.
            ("governance.dial.set", json!({"value": 90})),
            ("governance.dial.set", json!({"value": 90, "surface": null})),
            ("governance.dial.set", json!({"value": -1})),
            (
                "governance.dial.set",
                json!({"value": 90, "surface": "desktop"}),
            ),
            (
                "governance.dial.set",
                json!({"value": 90, "document_overrides": []}),
            ),
            ("governance.dial.set", json!({"document_overrides": []})),
            (
                "governance.tutorial.complete",
                json!({"version": 1, "level": 101, "ticks": ticks}),
            ),
            (
                "governance.tutorial.complete",
                json!({"version": 1, "level": 75, "ticks": ticks, "extra": true}),
            ),
            (
                "provider.roles.set",
                json!({"roles": [{"role": "developer", "entries": [entry], "rules": {"allow": [], "deny": []}}]}),
            ),
            (
                "provider.roles.set",
                json!({"roles": [{"role": "developer", "entries": [{"instance_id": "work", "model": "opus", "allow_roles": ["x"]}]}]}),
            ),
            ("provider.roles.set", json!({"roles": "developer"})),
            (
                "provider.roles.set",
                json!({"roles": [], "project_id": "p"}),
            ),
            (
                "brain.configure",
                json!({"tamma_ai_enabled": true, "brain_url": "https://elsewhere.example"}),
            ),
            (
                "brain.configure",
                json!({"brain_url": "https://elsewhere.example"}),
            ),
            ("brain.configure", json!({"tamma_ai_enabled": "yes"})),
            ("brain.configure", json!({})),
            ("brain.configure", json!({"engine": "fast"})),
            ("brain.configure", json!({"engine": true})),
            ("brain.configure", json!({"engine": null})),
            (
                "brain.configure",
                json!({"engine": "lite", "brain_url": "https://elsewhere.example"}),
            ),
            ("brain.workflow_consent", json!({"accepted": true})),
            // Jev reasoning: one project's switch only, never a repository path or other keys.
            ("project.jev_reasoning.set", json!({"project_id": "shop"})),
            (
                "project.jev_reasoning.set",
                json!({"project_id": "shop", "enabled": "on"}),
            ),
            (
                "project.jev_reasoning.set",
                json!({"project_id": "", "enabled": true}),
            ),
            ("project.jev_reasoning.set", json!({"enabled": true})),
            (
                "project.jev_reasoning.set",
                json!({"project_id": "shop", "enabled": true, "repo_path": "/srv/x"}),
            ),
            (
                "config.set_local",
                json!({"path": "project.jev_reasoning", "value": true, "repo_path": "/srv/x", "scope": "runtime"}),
            ),
            ("provider.roles.get", json!({})),
            ("governance.environments.set", json!({"targets": []})),
            ("task.respond", json!({"task_id": "t"})),
            // An account with a program, arguments or commands of its own, variables or a
            // credential: Desktop's.
            (
                "provider.account.register",
                json!({"instance_id": "x", "driver": "antigravity", "config": {"binary": "/tmp/agy"}}),
            ),
            (
                "provider.account.register",
                json!({"instance_id": "x", "driver": "antigravity", "config": {"args": ["--yolo"]}}),
            ),
            (
                "provider.account.register",
                json!({"instance_id": "x", "driver": "claude", "config": {"auth_status_args": ["-p", "hi"]}}),
            ),
            (
                "provider.account.register",
                json!({"instance_id": "x", "driver": "codex", "config": {"login_args": ["exec", "hi"]}}),
            ),
            (
                "provider.account.register",
                json!({"instance_id": "x", "driver": "claude", "config": {"bridge_command": "/tmp/b"}}),
            ),
            (
                "provider.account.register",
                json!({"instance_id": "x", "driver": "codex", "config": "binary"}),
            ),
            (
                "provider.account.register",
                json!({"instance_id": "x", "driver": "codex", "env": {"NODE_OPTIONS": "--require x"}}),
            ),
            (
                "provider.account.register",
                json!({"instance_id": "x", "driver": "openai", "credential": {"kind": "vault", "secret": "k"}}),
            ),
        ];
        for (n, (method, params)) in refused.iter().enumerate() {
            assert!(!unattended_setup(method, Some(params)), "refused row #{n}");
        }
    }
    #[test]
    fn unattended_consent_only_writes_the_runtime_setting() {
        for (scope, allowed) in [("runtime", true), ("project", false), ("global", false)] {
            assert_eq!(
                unattended_setup(
                    "config.set_local",
                    Some(&json!({"path":"decisions.consent","value":true,"scope":scope}))
                ),
                allowed
            );
        }
    }

    #[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
    #[test]
    fn a_missing_process_table_program_reports_a_permanent_failure() {
        let temp = tempfile::tempdir().unwrap();
        let absent = temp.path().join("missing-ps");
        assert!(matches!(
            ps_parents(absent.as_os_str()),
            Err(SnapshotError::Permanent(Some(_)))
        ));
        let parents = try_ps_parents().unwrap();
        assert!(parents.contains_key(&std::process::id()));
    }

    #[test]
    fn classify_ppid_chain_fails_closed_on_missing_intermediate_ancestors() {
        let tracked = HashSet::from([500]);

        // Unreadable peer itself -> Indeterminate (fail closed).
        assert_eq!(
            classify_ppid_chain(502, &tracked, |_| None),
            ChainAncestry::Indeterminate
        );

        // Intermediate ancestor 501 exited or is unreadable, hiding tracked ancestor 500 ->
        // must fail closed (`Indeterminate`), never `Clean`.
        assert_eq!(
            classify_ppid_chain(502, &tracked, |p| match p {
                502 => Some(501),
                501 => None,
                500 => Some(1),
                _ => None,
            }),
            ChainAncestry::Indeterminate
        );

        // Even when the tracked PID is unrelated, an unreadable intermediate ancestor is still
        // `Indeterminate` because we cannot prove the caller is not descended from it.
        let unrelated = HashSet::from([999]);
        assert_eq!(
            classify_ppid_chain(502, &unrelated, |p| match p {
                502 => Some(501),
                501 => None,
                _ => None,
            }),
            ChainAncestry::Indeterminate
        );

        // Full walk hitting tracked ancestor -> Tracked.
        assert_eq!(
            classify_ppid_chain(502, &tracked, |p| match p {
                502 => Some(501),
                501 => Some(500),
                500 => Some(1),
                _ => None,
            }),
            ChainAncestry::Tracked
        );

        // Full walk reaching PID 1 with no tracked ancestor -> Clean.
        assert_eq!(
            classify_ppid_chain(502, &unrelated, |p| match p {
                502 => Some(501),
                501 => Some(500),
                500 => Some(1),
                _ => None,
            }),
            ChainAncestry::Clean
        );

        // Cycle or self-parent -> Indeterminate (fail closed).
        assert_eq!(
            classify_ppid_chain(502, &unrelated, |p| match p {
                502 => Some(501),
                501 => Some(502),
                _ => None,
            }),
            ChainAncestry::Indeterminate
        );

        // Depth cap exceeded -> Indeterminate (fail closed).
        assert_eq!(
            classify_ppid_chain(200, &unrelated, |p| Some(p + 1)),
            ChainAncestry::Indeterminate
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_ancestry_check_works_inside_seatbelt_sandbox() {
        const SENTINEL: &str = "TAMMA_TEST_IN_SEATBELT";
        const PASSED_MARKER: &str = "TAMMA_SEATBELT_ANCESTRY_OK";
        if std::env::var_os(SENTINEL).is_none() {
            let exe = std::env::current_exe().unwrap();
            let profile = "(version 1)\n(allow default)\n(deny file-read* file-write* (subpath \"/nonexistent-tamma-seatbelt-test\"))\n";
            let out = std::process::Command::new("/usr/bin/sandbox-exec")
                .args(["-p", profile])
                .arg(&exe)
                .args([
                    "--exact",
                    "ipc::governance::tests::macos_ancestry_check_works_inside_seatbelt_sandbox",
                    "--nocapture",
                ])
                .env(SENTINEL, "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                out.status.success(),
                "sandboxed child test failed ({}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
                out.status
            );
            assert!(
                stdout.contains(PASSED_MARKER),
                "sandboxed child exited 0 without printing {PASSED_MARKER} (stale --exact filter?):\nstdout:\n{stdout}\nstderr:\n{stderr}"
            );
            return;
        }

        // Confirm Seatbelt is actually active and blocks setuid `/bin/ps` with EPERM.
        let ps_err = std::process::Command::new("/bin/ps")
            .args(["-A", "-o", "pid=", "-o", "ppid="])
            .output()
            .unwrap_err();
        assert_eq!(ps_err.kind(), std::io::ErrorKind::PermissionDenied);

        let me = std::process::id();
        let parent =
            super::super::macos_peer::ppid(me).expect("libproc ppid must work in Seatbelt");
        assert_eq!(
            super::super::macos_peer::ppid(1),
            Some(0),
            "PROC_PIDT_SHORTBSDINFO must read cross-user launchd PID 1 inside Seatbelt"
        );
        let empty = HashSet::new();

        // A live non-ancestor PID (e.g. a sibling/unrelated high PID) must not cause
        // `is_agent_descendant` to fail closed.
        let unrelated = tamma_core::agent_pids::AgentPidRegistry::new();
        let _unrelated_guard = unrelated.register(999_999);
        assert!(!is_agent_descendant(me, &unrelated, &empty));
        assert_eq!(agent_root(me, &unrelated, &empty), None);

        // An actual tracked ancestor must still be detected and blocked.
        let ancestor = tamma_core::agent_pids::AgentPidRegistry::new();
        let _ancestor_guard = ancestor.register(parent);
        assert!(is_agent_descendant(me, &ancestor, &empty));
        assert_eq!(agent_root(me, &ancestor, &empty), Some(parent));

        println!("{PASSED_MARKER}");
    }

    #[test]
    fn process_snapshot_retry_delay_is_bounded_after_the_fourth_attempt() {
        for (attempt, ms) in [(1, 5), (2, 10), (3, 20), (4, 40), (usize::MAX, 40)] {
            assert_eq!(
                default_snapshot_retry_delay(attempt),
                Duration::from_millis(ms)
            );
        }
    }
}
