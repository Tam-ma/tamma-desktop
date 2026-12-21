//! What the Orchestrator does with an agent's ask the rules did not run: who answers it
//! ([`route`]), and, for one the rules could not read, the #587 judge's prompt and the engine's
//! reading of the model's reply ([`judge`]).
//!
//! The desktop (`tamma_providers::orchestrator_route` / `orchestrator_judge`) and
//! `tamma-shell-reader` (the SaaS) share this one implementation. What differs between them is
//! the turn's policy, which each brings as an [`AskPolicy`]: the desktop's approval policy reads
//! the run's checkout on this computer; the reader's classifies with the command map alone and
//! never looks at this computer's disk ([`crate::matrix::host_disk`]).
use crate::decision::{AskedBy, AuditEvent, OrchestratorAnswer, ReasonCode};
use std::path::Path;

pub mod judge;
pub mod route;
pub mod shell;

pub use route::{route, unread, ASK_PERSON_ACTION};

/// The turn's policy, as the router and the judge need it. Every method is about the ask's own
/// call except [`decide`](Self::decide), which classes another call (a command inside the
/// ask, a path or host the model names) as the turn would.
pub trait AskPolicy: std::fmt::Debug {
    /// Whether the turn's step may change project files.
    fn worktree_edits(&self) -> bool;
    /// Whether the project has passed its monthly spend limit.
    fn spend_over_limit(&self) -> bool;
    /// The rules' audit of `tool` with `input`, run in the turn's folder at the turn's dial.
    /// With `editing`, as the same turn in a step that may edit would decide it.
    fn decide(&self, tool: &str, input: &serde_json::Value, editing: bool) -> AuditEvent;
    /// Whether a policy or scope guard holds the ask's call besides its being unread.
    fn held_beyond_reading(&self) -> bool;
    /// Whether an extra grant or a changed check holds the ask's call.
    fn held_by_hard_guard(&self) -> bool;
    /// The Orchestrator's own answer to a read-only step's guard on the ask's call, when it has
    /// one.
    fn read_only_step_answer(&self) -> Option<OrchestratorAnswer>;
    /// Whether only a soft scope guard holds the ask's call.
    fn soft_scope_guard(&self) -> bool;
    /// Whether the ask's shell call writes or deletes anywhere but the run's temporary folder,
    /// as the rules read its parts (a redirect into the checkout). A read-only step's ask that
    /// does is never put to the judge, which maps only the parts the rules could not read.
    /// `true` (the default) when the policy cannot tell: the ask goes where it went before.
    fn writes_outside_scratch(&self) -> bool {
        true
    }
    /// Whether the rules would let the ask's own call run, at the turn's dial and step, were the
    /// shell session's previous folder (`$OLDPWD`: `cd "$OLDPWD"`, `cd -`, `cd ~-`) the folder
    /// the call starts in: they run it outright, or, in a read-only step, the Orchestrator's
    /// own read-only answer allows it (a local run, a write into the temp folder). `false` (the
    /// default) when the session's previous folder is known already, the call names it nowhere,
    /// or the policy cannot tell: see [`route::unknown_folder_only`].
    fn runs_back_in_start(&self) -> bool {
        false
    }
    /// The levels of the parts the rules read in the ask's call with the session's previous
    /// folder taken as the start folder ([`Self::runs_back_in_start`]), each with its action:
    /// what the model's list of an unknown-folder call must cover. Empty (the default) when the
    /// policy cannot tell.
    fn back_in_start_parts(&self) -> Vec<(String, u8)> {
        Vec::new()
    }
    /// Whether `path` is in the run's temporary folder: the one place a read-only step writes.
    /// `false` (the default) when the policy cannot tell.
    fn in_scratch(&self, _path: &str) -> bool {
        false
    }
    /// The environment the agent's shell inherits, as the turn's rules read it
    /// ([`crate::matrix::MatchContext::inherited_env`]).
    fn inherited_env(&self) -> crate::matrix::InheritedEnv;
    /// Whether the turn's shell runs inside an OS sandbox that was checked to have applied,
    /// which keeps every read inside the run's read roots and every write inside the run,
    /// whatever folder a part runs in. `false` (the default) when the policy cannot tell.
    fn sandbox_verified(&self) -> bool {
        false
    }
}

/// One agent ask, as the rules left it: an escalation.
#[derive(Debug)]
pub struct Ask<'a> {
    /// The turn's effective policy.
    pub policy: &'a dyn AskPolicy,
    /// The turn's run folder.
    pub root: Option<&'a Path>,
    /// The tool's name, as the harness calls it.
    pub tool_name: &'a str,
    /// The tool's input, as the agent gave it.
    pub input: &'a serde_json::Value,
    /// Whether the call is a shell command, whatever the harness calls its tool.
    pub shell: bool,
    /// The rules' audit for the request: its action, dial and shape.
    pub rules: &'a AuditEvent,
    /// The level of what the person would be asked. Usually the rules' level; a card that
    /// asks for something else (a local test server, `net.listen.local`) names its own.
    pub level: u8,
    /// Why the ask was escalated: the rules' reason code, or the one the ask carries.
    pub guard: ReasonCode,
    pub asked_by: AskedBy,
}
