//! Remembered approval decisions, per project.
//!
//! When a person answers an ask with "Always allow this in this project" (or "Always refuse"),
//! Tamma keeps the request's normalised shape for that project. The next request of the same
//! shape in the same project is answered from that decision without asking anyone, and the
//! audit names the remembered entry by its id.
//!
//! * [`shape_key`] is the one place a request becomes a key. It reads only what the decision
//!   request already carries without values: each shell part's program, subcommand, option
//!   names, argument kinds, action and level, the deciding action and its level, where the
//!   command runs ([`CwdClass`]) and whether the turn may change files. Two commands that
//!   differ only in their arguments' values share a key; that is why the guard below matters.
//!   An action whose level later rises gets another key, so an old allow never answers it.
//! * The same function guards the shape. A request whose shape can't stand for the next one
//!   is never remembered and never answered from memory: an opaque part or placeholder
//!   command, any part with a `raised_by`, anything outside the project or reaching a host, an
//!   option the map could not read, a variable or wrapper in front of a program, and a part no
//!   command-map entry reads (`map.*`). What always asks (level 101), what Tamma does not know
//!   (`unknown`, `ACTION.MISSING`, `tool:unknown`, `mcp.unclassified`), what policy forces
//!   before a person, and what the environment floor, the spend limit or the network block
//!   list raised reach the gate as the rules' own escalation reasons or as one of those parts,
//!   and [`escalation_is_rememberable`] refuses the reasons first.
//! * [`answer_from_memory_or_route`] is the one lookup. The tool-approval gate uses it with the
//!   person as the answerer, and the Orchestrator uses it when it answers. A person's ask is
//!   only ever answered from the person's own decisions; the Orchestrator reads the person's
//!   decisions first and then its own. Entries keep their [`MemorySource`], so the two are
//!   never mixed up.
//!
//! * [`escalation_is_rememberable`] is the order: memory is consulted only after the
//!   always-ask and guard rules. It answers only an ask the rules escalated because the action
//!   is above the dial (or a read-only step's out-of-scope command). Any other escalation is a
//!   guard that needs the person (a changed project check, a policy that names the person, a
//!   path outside the project) and memory never answers it.
//!
//! Remembered decisions only answer an ask: they never let a request skip the environment
//! floor or a managed rule (either makes the request un-rememberable) and never change what
//! runs within the dial.

use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::decision::{DecisionRequest, ReasonCode};

/// Bumped whenever what goes into a key changes, so old entries stop matching.
pub const KEY_VERSION: u8 = 2;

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
    /// An action that always asks (level 101).
    AlwaysAsk,
    /// An action Tamma does not know (`unknown`, `tool:unknown`, `mcp.unclassified`, no level).
    UnknownAction,
    /// The rules held it for a program the command map does not know (`ACTION.MISSING`), but
    /// no part names that program, so no key can pin its words ([`shape_key`]).
    ActionMissing,
    /// A part was raised above its program's usual action (`raised_by`).
    RaisedBy,
    /// A part changes folder: where the later parts run is not in the shape.
    ChangesDirectory,
    /// It reaches a host, URL or page the shape does not name; a host is granted per host
    /// (`net_grant`), never by shape.
    Network,
    /// The rules escalated it for a guard that needs the person, not because it is above the
    /// dial.
    GuardNeedsPerson,
    /// It runs in, or names, a path outside the project: the path is a value, so the shape
    /// can't stand for the next request.
    OutsideProject,
    /// An option the shape could not read (`<other>`: a bundle such as `-rf`, or a value
    /// attached to it). `rm -rv x` and `rm -rf x` would share a shape, so neither is remembered.
    UnreadOption,
    /// A variable, wrapper or folder change in front of the program (`FOO=1 ls`, `env …`,
    /// `nohup …`): its value is not in the shape, and `PATH=/tmp ls` runs another `ls`.
    Prefixed,
    /// A part no command-map entry reads (`shell.run` with a `map.*` reason): only its program
    /// and argument count are known, so `node /tmp/a.js` can't be told from `node a.js`.
    Unmapped,
    /// A wildcard, `.` or `..`, a path through `..`, a git magic pathspec (`:/`), or a
    /// folder, as an argument: it stands for every file it matches or holds, or for a place
    /// outside the folder the key names, so `rm -r *` or `git restore :/` must not share a key
    /// with one file.
    WideArgument,
    /// Inline code for an interpreter (`python3 -c`, `node -e`/`-p`, `perl -e`), or code piped
    /// to its stdin (`… | python3 -`): the code is a value the shape can't see, so
    /// `python3 -c 'print(1)'` must not answer any other program.
    InlineCode,
    /// A program the command map does not list, in a call that pipes, joins, redirects or
    /// substitutes (`echo prod | acme-cloud apply -`, `acme-cloud apply < b.sql`, `$(…)`):
    /// what it acts on comes from outside its own words, so the words cannot stand for it.
    UnlistedCompound,
}

impl NotRememberable {
    pub const fn code(self) -> &'static str {
        match self {
            Self::AlwaysAsk => "always_ask",
            Self::UnknownAction => "unknown_action",
            Self::ActionMissing => "action_missing",
            Self::RaisedBy => "raised_by",
            Self::ChangesDirectory => "changes_directory",
            Self::Network => "network",
            Self::GuardNeedsPerson => "guard_needs_person",
            Self::OutsideProject => "outside_project",
            Self::UnreadOption => "unread_option",
            Self::Prefixed => "prefixed",
            Self::Unmapped => "unmapped",
            Self::WideArgument => "wide_argument",
            Self::InlineCode => "inline_code",
            Self::UnlistedCompound => "unlisted_compound",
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

/// Whether memory may answer an ask the deterministic rules escalated with `reason`: only one
/// that is above the dial, a read-only step's out-of-scope command, or a program the command
/// map does not list (`ACTION.MISSING`), which the person answers for the command as written
/// ([`shape_key`] pins its words). The rules' always-ask and guard reasons come first and memory
/// never overrides them.
///
/// The rules check unknown actions, level 101, scope guards and policies that name the person
/// before the dial, so `exceeds_dial` means none of them applied.
pub fn escalation_is_rememberable(
    reason: ReasonCode,
    req: &DecisionRequest,
) -> Result<(), NotRememberable> {
    match reason {
        ReasonCode::ExceedsDial => Ok(()),
        ReasonCode::OutOfScope if req.action.primary.read_only_turn => Ok(()),
        ReasonCode::AlwaysHuman => Err(NotRememberable::AlwaysAsk),
        ReasonCode::UnknownAction => Err(NotRememberable::UnknownAction),
        // Nothing else holds it: an environment floor (`effect:env.*`: a database or cluster
        // the command names) or any other entry beside the program is the person's each time.
        ReasonCode::ActionMissing
            if req.action.additional.is_empty()
                && req
                    .action
                    .parts
                    .iter()
                    .any(|p| p.reason == crate::matrix::ACTION_MISSING) =>
        {
            Ok(())
        }
        ReasonCode::ActionMissing => Err(NotRememberable::ActionMissing),
        _ => Err(NotRememberable::GuardNeedsPerson),
    }
}

/// The reason prefix of a part no command-map entry reads (`map.unlisted_option`, …).
const UNMAPPED_REASON: &str = "map.";

/// A word that may name many files, or a place the shape doesn't show: a wildcard or brace
/// group (`*`, `a{1..9}`), the current folder, any path through the parent folder (`..`,
/// `../package.json`: outside the folder the key names), a git magic pathspec (`:/`,
/// `:(top)`: the whole repository), or a word the shell expands (`~/x`, `$DIR`).
pub fn names_many(word: &str) -> bool {
    let mut parts = word.split(['/', '\\']).filter(|s| !s.is_empty());
    word.contains(['*', '?', '[', '{', '}', '$'])
        || word.starts_with(['~', ':'])
        || parts.clone().any(|s| s == "..")
        || parts.all(|s| s == ".")
}

/// An option whose value is code (`python3 -c`, `node -e`), or that makes the program run
/// its argument as code (`node -p`/`--print` evaluates and prints it). A second check beside
/// [`crate::matrix::PartDecision::inline_code`], which the command map's form sets.
fn inline_code_option(program: &str, option: &str) -> bool {
    crate::matrix::inline_code_flag(program, option)
        || (program == "node" && matches!(option, "-p" | "--print"))
}

/// An interpreter told to read its program from stdin (`python -`, `node -`), or handed code
/// through `uv run python` / `poetry run python` (`-c`, `-`). The map's `*.stdin` forms set
/// [`crate::matrix::PartDecision::inline_code`] and its script forms never take a `-` word as
/// a path; this is the second check. Any `-` counts, since the words carry `--opt=value`
/// values ahead of the real positionals (`node --input-type=module - a`).
fn reads_code_from_stdin(program: &str, positionals: &[String]) -> bool {
    match program {
        "node" | "python" | "python3" | "perl" => positionals.iter().any(|w| w == "-"),
        "uv" | "poetry" => positionals
            .iter()
            .position(|w| w == "python" || w == "python3")
            .and_then(|i| positionals.get(i + 1))
            .is_some_and(|w| w.starts_with('-')),
        _ => false,
    }
}

/// What the command map writes for an option it could not read safely.
const UNREAD_OPTION: &str = "<other>";

/// An action on something outside the project (`fs.read.outside`, `fs.write.outside`, …).
fn names_outside(action_id: &str) -> bool {
    action_id
        .split('.')
        .any(|w| w == "outside" || w.starts_with("outside_"))
}

/// Actions whose target (host, URL, page) is in the request's values, not its shape.
const TARGETED: [&str; 3] = ["net.", "web.", "browser."];

fn reaches_a_named_target(action_id: &str) -> bool {
    TARGETED.iter().any(|p| action_id.starts_with(p))
}

/// The key of a request memory may answer: the rules' escalation first
/// ([`escalation_is_rememberable`], with the reason the deterministic rules gave), then the
/// shape ([`shape_key`]).
///
/// `folder` is the working folder relative to the run's (or scratch) folder, empty for its top:
/// `npm test` or `make` reads the folder it runs in, so each folder is its own key.
pub fn rememberable_key(
    req: &DecisionRequest,
    cwd: CwdClass,
    folder: &str,
    rules_reason: ReasonCode,
) -> Result<ShapeKey, NotRememberable> {
    escalation_is_rememberable(rules_reason, req)?;
    shape_key(req, cwd, folder)
}

/// The key, and the guard on the shape alone: `Err` when this request's shape can't be trusted
/// to stand for the next request of the same shape. The rules' always-ask and guard reasons
/// (level 101, unknown, a scope guard, a policy that names the person, a refusal) are
/// [`escalation_is_rememberable`]'s; [`rememberable_key`] checks both.
pub fn shape_key(
    req: &DecisionRequest,
    cwd: CwdClass,
    folder: &str,
) -> Result<ShapeKey, NotRememberable> {
    if cwd == CwdClass::Outside
        || req
            .action
            .all_entries()
            .any(|e| names_outside(&e.action_id))
        || req.action.parts.iter().any(|p| names_outside(&p.action_id))
    {
        return Err(NotRememberable::OutsideProject);
    }
    if req
        .action
        .parts
        .iter()
        .any(|p| p.options.iter().any(|o| o == UNREAD_OPTION))
    {
        return Err(NotRememberable::UnreadOption);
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
        if p.prefixed {
            return Err(NotRememberable::Prefixed);
        }
        if p.positionals.iter().any(|w| names_many(w)) {
            return Err(NotRememberable::WideArgument);
        }
        if p.inline_code
            || p.options.iter().any(|o| inline_code_option(&p.command, o))
            || reads_code_from_stdin(&p.command, &p.positionals)
        {
            return Err(NotRememberable::InlineCode);
        }
        if p.reason.starts_with(UNMAPPED_REASON) {
            return Err(NotRememberable::Unmapped);
        }
        if matches!(p.command.as_str(), "cd" | "pushd" | "popd") {
            return Err(NotRememberable::ChangesDirectory);
        }
    }
    let primary = &req.action.primary;
    let read_only_turn = primary.out_of_scope && primary.read_only_turn;
    // The same normalised shape the audits group by (`matrix::shape_key`), with the levels it
    // leaves out: an action whose level rises must not match a decision made before.
    let levels: Vec<u8> = req.action.parts.iter().map(|p| p.level).collect();
    let mut canonical = serde_json::json!({
        "v": KEY_VERSION,
        "action": primary.action_id,
        "level": primary.level,
        "cwd": cwd.as_str(),
        "folder": folder,
        "read_only_turn": read_only_turn,
        "shape": crate::matrix::shape_key(&primary.action_id, &req.action.parts),
        "part_levels": levels,
    });
    // A program the command map does not list has no form to say which of its words matter:
    // `acme-cloud status` and `acme-cloud push` share a shape, and so do `rollback -1` and
    // `rollback -9`. The person answered the command as written, in its folder (already in the
    // key), so the key pins its whole text: every word and value, in order. Only the digest
    // holds it; the shape shown stays value-free. Keys with no such part are as before.
    if let Some(text) = unlisted_text(&req.action.parts)? {
        canonical["unlisted_text"] = serde_json::Value::String(text.to_owned());
    }
    let digest = Sha256::digest(canonical.to_string().as_bytes());
    Ok(ShapeKey {
        key: format!("v{KEY_VERSION}:{}", hex::encode(digest)),
        shape: describe(req, cwd, folder, read_only_turn),
        action_id: primary.action_id.clone(),
    })
}

/// The text of a call that runs a program the command map does not list: `Ok(None)` when it
/// runs none. Such a call is remembered only as one plain command: a pipe or joined command,
/// a redirect or a substitution brings in what it acts on from outside its own words, so it is
/// never remembered ([`NotRememberable::UnlistedCompound`]). Quoted operators count too: the
/// check reads the text, never the shell's quoting.
fn unlisted_text(parts: &[crate::matrix::PartDecision]) -> Result<Option<&str>, NotRememberable> {
    if !parts
        .iter()
        .any(|p| p.reason == crate::matrix::ACTION_MISSING)
    {
        return Ok(None);
    }
    let [part] = parts else {
        return Err(NotRememberable::UnlistedCompound);
    };
    match part.text.as_deref() {
        Some(text) if !text.contains(UNLISTED_COMPOUND_CHARS) => Ok(Some(text)),
        _ => Err(NotRememberable::UnlistedCompound),
    }
}

/// What makes a plain command more than its words: operators, redirects, substitutions,
/// grouping, backquotes and line breaks.
const UNLISTED_COMPOUND_CHARS: &[char] = &['|', '&', ';', '<', '>', '(', ')', '$', '`', '\n', '\r'];

fn describe(req: &DecisionRequest, cwd: CwdClass, folder: &str, read_only_turn: bool) -> String {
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
                for o in &p.options {
                    s.push(' ');
                    s.push_str(o);
                }
                let positionals = p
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
    // The folder is shown and stored as written, a secret in its name masked.
    let folder = tamma_core::redact::redact(folder);
    match (cwd, folder.as_str()) {
        (CwdClass::Run, "") => {}
        (CwdClass::Run, f) => out.push_str(&format!(" (in {f})")),
        (c, "") => out.push_str(&format!(" (in {})", c.as_str())),
        (c, f) => out.push_str(&format!(" (in {}/{f})", c.as_str())),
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
