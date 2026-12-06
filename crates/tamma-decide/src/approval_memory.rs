//! Remembered approval decisions, per project.
//!
//! When a person answers an ask with "Always allow this in this project" (or "Always refuse"),
//! Tamma keeps the request's normalised shape for that project. The next request of the same
//! shape in the same project is answered from that decision without asking anyone, and the
//! audit names the remembered entry by its id.
//!
//! * [`shape_key`] is the one place a request becomes a key. It reads only what the decision
//!   request already carries without values: each shell part's program, subcommand, option
//!   names, argument kinds and action, the deciding action, where the command runs
//!   ([`CwdClass`]) and whether the turn may change files. Two commands that differ only in
//!   their arguments' values share a key; that is why the guard below matters.
//! * The same function is the guard. A request whose shape cannot be trusted is never
//!   remembered and never answered from memory: anything that always asks (level 101), an
//!   unknown or opaque command (`unknown`, `shell.opaque`, `ACTION.MISSING`), an unknown tool or
//!   MCP tool (`tool:unknown`, `mcp.unclassified`), anything the environment floor, the
//!   project's scope, the spend limit or the network block list added an entry for, any part
//!   with a `raised_by`, and anything policy forces before a person (sandbox off, a changed
//!   project check).
//! * [`answer_from_memory_or_route`] is the one lookup. The tool-approval gate uses it with the
//!   person as the answerer, and the Orchestrator uses it when it answers. A person's ask is
//!   only ever answered from the person's own decisions; the Orchestrator reads the person's
//!   decisions first and then its own. Entries keep their [`MemorySource`], so the two are
//!   never mixed up.
//!
//! Remembered decisions only answer an ask: they never let a request skip the environment
//! floor (which makes the request un-rememberable) and never change what runs within the dial.

use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::decision::{DecisionKind, DecisionRequest, ALWAYS_HUMAN};
use crate::matrix::{ACTION_MISSING, SHELL_OPAQUE};

/// Bumped whenever what goes into a key changes, so old entries stop matching.
pub const KEY_VERSION: u8 = 1;

/// Actions whose shape says nothing about what the request does.
pub const NEVER_REMEMBERED: &[&str] =
    &["unknown", SHELL_OPAQUE, "tool:unknown", "mcp.unclassified"];

/// Where a request runs, relative to the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CwdClass {
    /// Inside the run's folder (the default when the request names no folder).
    Run,
    /// The run's own scratch folder.
    Scratch,
    /// Anywhere else.
    Outside,
}

impl CwdClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Scratch => "scratch",
            Self::Outside => "outside",
        }
    }
}

/// Why a request can't be remembered (closed codes, for audits and tests).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotRememberable {
    /// Only tool approvals are remembered.
    NotToolApproval,
    /// An action that always asks (level 101).
    AlwaysAsk,
    /// An action Tamma does not know (`unknown`, `tool:unknown`, `mcp.unclassified`, no level).
    UnknownAction,
    /// A shell structure Tamma cannot reduce to known parts (`shell.opaque`, a placeholder part).
    Opaque,
    /// A program or subcommand the command map does not know (`ACTION.MISSING`).
    ActionMissing,
    /// The environment floor, a change outside the project, the spend limit or the network
    /// block list added an entry.
    Raised,
    /// A part was raised above its program's usual action (`raised_by`).
    RaisedBy,
    /// Policy puts it before a person every time (sandbox off, a changed project check, …).
    ForceHuman,
    /// An independent scope guard failed.
    OutOfScope,
    /// No one may allow it.
    Refused,
    /// A part changes folder: where the later parts run is not in the shape.
    ChangesDirectory,
    /// It reaches a host, URL or page the shape does not name; a host is granted per host
    /// (`net_grant`), never by shape.
    Network,
}

impl NotRememberable {
    pub const fn code(self) -> &'static str {
        match self {
            Self::NotToolApproval => "not_tool_approval",
            Self::AlwaysAsk => "always_ask",
            Self::UnknownAction => "unknown_action",
            Self::Opaque => "opaque",
            Self::ActionMissing => "action_missing",
            Self::Raised => "raised",
            Self::RaisedBy => "raised_by",
            Self::ForceHuman => "force_human",
            Self::OutOfScope => "out_of_scope",
            Self::Refused => "refused",
            Self::ChangesDirectory => "changes_directory",
            Self::Network => "network",
        }
    }
}

/// A request's remembered-decision key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShapeKey {
    /// `v<version>:<sha256 hex>` of the canonical shape.
    pub key: String,
    /// The shape in words, for the card and Settings: programs, subcommands, option names and
    /// argument kinds only (never a value, path, host or URL).
    pub shape: String,
    /// The deciding action.
    pub action_id: String,
}

/// Actions whose target (host, URL, page) is in the request's values, not its shape.
const TARGETED: [&str; 3] = ["net.", "web.", "browser."];

fn reaches_a_named_target(action_id: &str) -> bool {
    TARGETED.iter().any(|p| action_id.starts_with(p))
}

/// The key and the guard: `Err` when this request's shape can't be trusted to stand for the
/// next request of the same shape.
pub fn shape_key(req: &DecisionRequest, cwd: CwdClass) -> Result<ShapeKey, NotRememberable> {
    if req.kind != DecisionKind::ToolApproval {
        return Err(NotRememberable::NotToolApproval);
    }
    for e in req.action.all_entries() {
        if e.refused {
            return Err(NotRememberable::Refused);
        }
        let Some(level) = e.level.filter(|_| !e.is_unknown()) else {
            return Err(NotRememberable::UnknownAction);
        };
        if level >= ALWAYS_HUMAN {
            return Err(NotRememberable::AlwaysAsk);
        }
        if e.action_id == SHELL_OPAQUE {
            return Err(NotRememberable::Opaque);
        }
        if NEVER_REMEMBERED.contains(&e.action_id.as_str()) {
            return Err(NotRememberable::UnknownAction);
        }
        if e.force_human {
            return Err(NotRememberable::ForceHuman);
        }
        if e.out_of_scope && !e.read_only_turn {
            return Err(NotRememberable::OutOfScope);
        }
    }
    if !req.action.additional.is_empty() {
        return Err(NotRememberable::Raised);
    }
    if req.action.net_target.is_some()
        || req.action.parts.iter().any(|p| p.net.is_some())
        || req
            .action
            .all_entries()
            .any(|e| reaches_a_named_target(&e.action_id))
        || req
            .action
            .parts
            .iter()
            .any(|p| reaches_a_named_target(&p.action_id))
    {
        return Err(NotRememberable::Network);
    }
    for p in &req.action.parts {
        if p.raised_by.is_some() {
            return Err(NotRememberable::RaisedBy);
        }
        if p.level >= ALWAYS_HUMAN {
            return Err(NotRememberable::AlwaysAsk);
        }
        if p.reason == ACTION_MISSING {
            return Err(NotRememberable::ActionMissing);
        }
        if p.reason == SHELL_OPAQUE || p.action_id == SHELL_OPAQUE || p.command.starts_with('<') {
            return Err(NotRememberable::Opaque);
        }
        if NEVER_REMEMBERED.contains(&p.action_id.as_str()) {
            return Err(NotRememberable::UnknownAction);
        }
        if matches!(p.command.as_str(), "cd" | "pushd" | "popd") {
            return Err(NotRememberable::ChangesDirectory);
        }
    }
    let primary = &req.action.primary;
    let read_only_turn = primary.out_of_scope && primary.read_only_turn;
    let parts: Vec<serde_json::Value> = req
        .action
        .parts
        .iter()
        .map(|p| {
            serde_json::json!([
                p.command,
                p.subcommand,
                p.args.options,
                p.args.arg_kinds,
                p.action_id,
            ])
        })
        .collect();
    let canonical = serde_json::json!({
        "v": KEY_VERSION,
        "action": primary.action_id,
        "cwd": cwd.as_str(),
        "read_only_turn": read_only_turn,
        "parts": parts,
    });
    let digest = Sha256::digest(canonical.to_string().as_bytes());
    Ok(ShapeKey {
        key: format!("v{KEY_VERSION}:{}", hex::encode(digest)),
        shape: describe(req, cwd, read_only_turn),
        action_id: primary.action_id.clone(),
    })
}

fn describe(req: &DecisionRequest, cwd: CwdClass, read_only_turn: bool) -> String {
    let mut out = if req.action.parts.is_empty() {
        req.action.primary.action_id.clone()
    } else {
        req.action
            .parts
            .iter()
            .map(|p| {
                let mut s = p.command.clone();
                if let Some(sub) = &p.subcommand {
                    s.push(' ');
                    s.push_str(sub);
                }
                for o in &p.args.options {
                    s.push(' ');
                    s.push_str(o);
                }
                let positionals = p
                    .args
                    .arg_kinds
                    .iter()
                    .filter(|k| k.as_str() == "positional")
                    .count();
                if positionals > 0 {
                    s.push_str(&format!(
                        " <{positionals} arg{}>",
                        if positionals == 1 { "" } else { "s" }
                    ));
                }
                s
            })
            .collect::<Vec<_>>()
            .join(" · ")
    };
    if cwd != CwdClass::Run {
        out.push_str(&format!(" (in {})", cwd.as_str()));
    }
    if read_only_turn {
        out.push_str(" (read-only step)");
    }
    out
}

/// What was remembered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryDecision {
    Allow,
    Deny,
}

impl MemoryDecision {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "allow" => Some(Self::Allow),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }
}

/// Who decided. A person's decisions and the Orchestrator's are stored apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemorySource {
    Person,
    Orchestrator,
}

impl MemorySource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Orchestrator => "orchestrator",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "person" => Some(Self::Person),
            "orchestrator" => Some(Self::Orchestrator),
            _ => None,
        }
    }

    /// The sources whose decisions may answer an ask that would go to `self`, in the order
    /// they are read: a person's ask only from the person's decisions; the Orchestrator's from
    /// the person's first, then its own.
    pub const fn readable(self) -> &'static [MemorySource] {
        match self {
            Self::Person => &[MemorySource::Person],
            Self::Orchestrator => &[MemorySource::Person, MemorySource::Orchestrator],
        }
    }
}

/// A remembered decision that answers a request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remembered {
    /// The entry's stable id (`am-<n>`).
    pub entry_id: String,
    pub decision: MemoryDecision,
    pub source: MemorySource,
}

/// A decision to remember.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMemory<'a> {
    pub key: &'a ShapeKey,
    pub decision: MemoryDecision,
    pub source: MemorySource,
    /// The principal who decided (the Desktop session for a person).
    pub decided_by: &'a str,
    /// The approval request the decision answered.
    pub source_request_id: Option<&'a str>,
}

/// One project's remembered decisions.
pub trait ApprovalMemorySource: Send + Sync + fmt::Debug {
    /// The newest active entry for `key` from one of `sources`, the earlier source first.
    fn lookup(&self, key: &str, sources: &[MemorySource]) -> Option<Remembered>;
    /// Keeps `entry` (replacing that source's earlier entry for the same key). Returns the new
    /// entry's id, or `None` when it could not be stored.
    fn remember(&self, entry: &NewMemory<'_>) -> Option<String>;
}

/// The memory a turn's policy reads. Empty (the default): nothing is remembered, every ask
/// asks.
#[derive(Clone, Default)]
pub struct ApprovalMemory {
    source: Option<Arc<dyn ApprovalMemorySource>>,
}

impl fmt::Debug for ApprovalMemory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApprovalMemory")
            .field("attached", &self.source.is_some())
            .finish()
    }
}

/// Compares by identity, like the network lists' handle.
impl PartialEq for ApprovalMemory {
    fn eq(&self, other: &Self) -> bool {
        self.source.as_ref().map(|s| Arc::as_ptr(s).cast::<()>())
            == other.source.as_ref().map(|s| Arc::as_ptr(s).cast::<()>())
    }
}

impl Eq for ApprovalMemory {}

impl ApprovalMemory {
    pub fn new(source: Option<Arc<dyn ApprovalMemorySource>>) -> Self {
        Self { source }
    }

    pub fn is_attached(&self) -> bool {
        self.source.is_some()
    }

    /// Keeps a decision. `None` when no memory is attached or the store refused it.
    pub fn remember(&self, entry: &NewMemory<'_>) -> Option<String> {
        self.source.as_ref()?.remember(entry)
    }
}

/// How an ask was answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer<T> {
    /// From a remembered decision.
    Remembered(Remembered),
    /// Not remembered: what `route` returned.
    Routed(T),
}

/// The one integration point: answers an ask that would go to `answerer` from a remembered
/// decision when one covers `key`, else calls `route`. `key` is `None` for a request that
/// can't be remembered ([`shape_key`]'s `Err`), which always routes.
pub fn answer_from_memory_or_route<T>(
    memory: &ApprovalMemory,
    key: Option<&ShapeKey>,
    answerer: MemorySource,
    route: impl FnOnce() -> T,
) -> Answer<T> {
    let found = key.and_then(|k| memory.source.as_ref()?.lookup(&k.key, answerer.readable()));
    match found {
        Some(r) => Answer::Remembered(r),
        None => Answer::Routed(route()),
    }
}

#[cfg(test)]
#[path = "approval_memory_tests.rs"]
mod tests;
