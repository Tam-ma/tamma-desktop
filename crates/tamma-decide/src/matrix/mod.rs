//! Action levels v2 matrix loader, §11 validator, alias resolver, `effective_level` hook,
//! matching engine, and R3 fallback hit logging.
//!
//! Embedded from `action-matrix-v2.toml` (schema `tamma.action-matrix/2`).

pub mod command_map;
#[cfg(any(test, feature = "test-fixtures"))]
pub mod command_map_fixtures;
pub mod containers;
pub mod env_facts;
pub mod git_config_secrets;
pub mod git_write;
pub mod host_disk;
mod inherited_env;
pub mod local_hosts;
mod matcher;
mod normalize;
pub(crate) use normalize::inline_code_flag;
mod plat_path;
mod read_meter;
pub mod risky_services;
mod tracked;

/// The ports a project server the shell line `command` surely starts in the background listens
/// on before its first `curl`/`wget` (`PORT=3917 node src/server.js & … curl …`).
pub fn ports_served_in_background(command: &str) -> Vec<u16> {
    normalize::ports_served_in_background(command)
}

/// Whether every `git ls-files` in the shell line `command`, run in `cwd`, lists what the index
/// holds before the line runs: nothing before it may change git, files or programs. `env` is the
/// environment the agent's shell inherits.
pub fn listing_unchanged_before(
    command: &str,
    cwd: Option<&std::path::Path>,
    env: &InheritedEnv,
) -> bool {
    normalize::listing_unchanged_before(command, cwd, env)
}

/// The names `git ls-files` prints in `cwd`, read from the index without running git, when
/// each is a plain tracked file that exists as one now (the reading #584 expands
/// `$(git ls-files)` with). `None` when it cannot be read that way.
/// `env` is the environment the agent's shell inherits: a `GIT_…` variable in it may change what
/// git lists.
pub fn tracked_listing(cwd: &std::path::Path, env: &InheritedEnv) -> Option<Vec<String>> {
    tracked::tracked_files(cwd, env)
}

pub use git_config_secrets::{git_config_entry_holds_secret, git_config_holds_secret};
pub use inherited_env::InheritedEnv;
pub use normalize::{session_folders_after, unknown_folder_words_ok, DataHeredocs, PlainStage};
#[cfg(any(test, feature = "test-fixtures"))]
pub use read_meter::{measure_reads, Reads};

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Debug;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::decision::{ActionCategory, ActionTrait, ALWAYS_HUMAN, DIAL_MAX, DIAL_MIN};
use crate::state::ToolKind;

pub use command_map::{
    awk_program_is_safe, awk_var_assign_name_ok, build_command_shape, is_awk_operand_assignment,
    is_non_neg_decimal, is_non_neg_int, is_safe_awk_user_var, is_safe_shape_option_name,
    is_unanchored_awk_glob, redact_option_for_shape, ArgKind, CommandFormSpec, CommandMap,
    CommandMapError, CommandMapSpec, CommandShape, DoubleDashPolicy, DroppedForm, FormExamples,
    FormGuard, MapRejectionReason, OptionArity, OptionDefSpec, PositionalRepeat,
    PositionalSlotSpec, PositionalsSpec, VerifiedCommandMap, BUILTIN_COMMAND_MAP_TOML,
    COMMAND_MAP_DOMAIN, COMMAND_MAP_KIND, COMMAND_MAP_SCHEMA_VERSION, MAX_COMMAND_MAP_BYTES,
    MAX_COMMAND_MAP_FORMS, PROD_COMMAND_MAP_KEYS,
};
pub use env_facts::{
    environment_facts_note, evaluate_env_facts, evaluate_env_facts_with_decision, EnvFactEntry,
    EnvFacts, EnvFactsContext,
};
pub use local_hosts::RunListenerTarget;
pub use matcher::{
    check_shell_command, classify_call, classify_call_with, classify_call_with_map, classify_step,
    classify_step_with, classify_step_with_map, git_format_checks_signatures,
    git_index_may_hold_secrets, is_harmless_env_var, is_sensitive_path, is_sensitive_path_below,
    join_shell_parts, scan_search_dir_for_protection, shape_key, shell_flat_text, shell_git_writes,
    shell_net_effects, shell_net_parts, shell_part_argvs, shell_parts, shell_plain_list,
    shell_without_data_heredocs, strip_shell_wrappers, Classification, FactSet, MatchContext,
    NetEffects, OpaqueCause, OutOfTime, PartDecision, ShellCheckResult, ShellPart,
    StrippedShellWrappers, ToolCall, ACTION_MISSING, CONTAINER_HOST, CONTAINER_UNREAD, REMOTE_NAME,
    SHELL_OPAQUE, UNKNOWN_ACTION,
};
pub use normalize::assignment_is_local as is_safe_local_var_name;
pub use risky_services::{
    classify_tcp_listener, classify_unidentified_port, classify_unix_socket, is_container_exe,
    is_relay_or_tunnel_exe, is_tamma_executable, match_control_socket, match_risky_by_exe,
    match_risky_by_port, ListenerFacts, LocalServiceClass, NetTargetEvent, PortClass, PortRange,
    RiskyKind, RiskyServiceEntry, TammaEndpoints, CONTAINER_EXECUTABLES, RELAY_TUNNEL_EXECUTABLES,
    RISKY_SERVICES,
};

/// Embedded shipped v2 action matrix TOML.
pub const ACTION_MATRIX_V2_TOML: &str = include_str!("action-matrix-v2.toml");

/// Required schema identifier for the v2 matrix loader.
pub const EXPECTED_SCHEMA: &str = "tamma.action-matrix/2";

/// Default automation dial for new users (owner answer v2-2).
pub const DIAL_DEFAULT_V2: u8 = 75;

/// Fallback actions tracked by requirement R3 (logged with abstract shape only).
pub const R3_FALLBACK_ACTIONS: &[&str] = &[
    "shell.run",
    "shell.run.elevated",
    "mcp.unclassified",
    "fs.read.outside",
];

/// Closed scope vocabulary (§3 & §12).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ActionScope {
    Run,
    Project,
    Tamma,
    Machine,
    RemoteOwn,
    Team,
    Account,
    Public,
    Production,
    #[default]
    Unknown,
}

impl ActionScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Project => "project",
            Self::Tamma => "tamma",
            Self::Machine => "machine",
            Self::RemoteOwn => "remote_own",
            Self::Team => "team",
            Self::Account => "account",
            Self::Public => "public",
            Self::Production => "production",
            Self::Unknown => "unknown",
        }
    }
}

/// Reversibility classification (§3 & §12).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ActionUndo {
    Easy,
    Hard,
    #[default]
    None,
}

impl ActionUndo {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Easy => "easy",
            Self::Hard => "hard",
            Self::None => "none",
        }
    }
}

/// Blast radius / who else the action touches (§3 & §12).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ActionAffects {
    Nobody,
    #[default]
    User,
    Team,
    Public,
    Customers,
}

impl ActionAffects {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nobody => "nobody",
            Self::User => "user",
            Self::Team => "team",
            Self::Public => "public",
            Self::Customers => "customers",
        }
    }
}

/// Coarse cost tier (§12).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ActionCost {
    #[default]
    None,
    Low,
    Medium,
    High,
}

impl ActionCost {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

/// What an action does (`verb` in `[[action]]`): read, write, delete or execute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionVerb {
    Read,
    Write,
    Delete,
    Execute,
}

impl ActionVerb {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Delete => "delete",
            Self::Execute => "execute",
        }
    }
}

/// Where an action's verb lands (`where` in `[[action]]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionWhere {
    /// On this computer, inside the project folder (the run's folder and its scratch folder included).
    In,
    /// On this computer, outside the project folder.
    Out,
    /// Another computer or service: the git remote, a tracker, the web, a cloud.
    Remote,
    /// Tamma's own data.
    Tamma,
    /// Cannot be told until the call is seen; a fallback.
    Any,
}

impl ActionWhere {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::In => "in",
            Self::Out => "out",
            Self::Remote => "remote",
            Self::Tamma => "tamma",
            Self::Any => "any",
        }
    }
}

/// Where an effective level came from (§12).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum LevelSource {
    #[default]
    Shipped,
    Override,
}

impl LevelSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Shipped => "shipped",
            Self::Override => "override",
        }
    }
}

/// How the local matcher classified an action (§12).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum MatchedBy {
    #[default]
    Rule,
    Orchestrator,
    Fallback,
    UserLabel,
}

impl MatchedBy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rule => "rule",
            Self::Orchestrator => "orchestrator",
            Self::Fallback => "fallback",
            Self::UserLabel => "user_label",
        }
    }
}

/// Matrix action flags (§12).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatrixFlag {
    ReadOnly,
    Mutating,
    Command,
    Destructive,
    Network,
    Secret,
    Elevated,
    Persistent,
    Unattended,
}

impl MatrixFlag {
    pub const fn to_action_trait(self) -> ActionTrait {
        match self {
            Self::ReadOnly => ActionTrait::ReadOnly,
            Self::Mutating => ActionTrait::Mutating,
            Self::Command => ActionTrait::Command,
            Self::Destructive => ActionTrait::Destructive,
            Self::Network => ActionTrait::Network,
            Self::Secret => ActionTrait::Secret,
            Self::Elevated => ActionTrait::Elevated,
            Self::Persistent => ActionTrait::Persistent,
            Self::Unattended => ActionTrait::Unattended,
        }
    }
}

/// `[dial]` section of `action-matrix-v2.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DialSpec {
    pub min: u8,
    pub max: u8,
    pub default: u8,
    pub never: u8,
}

/// One entry in `[facts]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactSpec {
    pub values: String,
    pub when_unknown: String,
}

/// `[wrappers]` section of `action-matrix-v2.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WrappersSpec {
    #[serde(default)]
    pub strip: Vec<String>,
    #[serde(default)]
    pub elevate: Vec<String>,
    #[serde(default)]
    pub opaque: Vec<String>,
}

/// Subset of `[overrides]` needed by the loader validator (R4).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverridesSpec {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub locked: Vec<String>,
}

/// Action traits from `[[action]].traits`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatrixTraits {
    pub group: String,
    pub scope: ActionScope,
    pub undo: ActionUndo,
    pub affects: ActionAffects,
    pub cost: ActionCost,
    #[serde(default)]
    pub flags: Vec<MatrixFlag>,
}

impl MatrixTraits {
    pub fn category(&self) -> ActionCategory {
        ActionCategory::from_group(&self.group)
    }

    pub fn to_action_traits(&self) -> BTreeSet<ActionTrait> {
        self.flags.iter().map(|f| f.to_action_trait()).collect()
    }
}

/// Value in an action's `when = { ... }` table (string or bool in TOML).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum WhenValue {
    Bool(bool),
    Str(String),
}

impl WhenValue {
    pub fn as_normalized(&self) -> String {
        match self {
            Self::Bool(true) => "true".to_owned(),
            Self::Bool(false) => "false".to_owned(),
            Self::Str(s) => s.trim().to_ascii_lowercase(),
        }
    }
}

/// One off-the-dial `[[plumbing]]` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlumbingEntry {
    pub id: String,
    pub about: String,
    #[serde(default)]
    pub aliases: Vec<String>,
}

/// One `[[action]]` entry from `action-matrix-v2.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatrixAction {
    pub id: String,
    pub level: u8,
    /// Optional per-action override floor (`1..=101`, `<= level`): account overrides cannot
    /// lower this action below `min_level` (rejected when set; clamped up when read).
    #[serde(default)]
    pub min_level: Option<u8>,
    pub about: String,
    #[serde(default)]
    pub examples: Vec<String>,
    #[serde(default, rename = "match")]
    pub match_rules: Vec<String>,
    #[serde(default)]
    pub when: BTreeMap<String, WhenValue>,
    #[serde(default)]
    pub judged: bool,
    #[serde(default)]
    pub command_map: bool,
    #[serde(default)]
    pub locked: bool,
    pub traits: MatrixTraits,
    /// The app the action belongs to (`git`, `fs`, `tracker`, …).
    #[serde(default)]
    pub app: String,
    /// What the action does; `verb[i]` lands at `where[i]`.
    #[serde(default)]
    pub verb: Vec<ActionVerb>,
    #[serde(default, rename = "where")]
    pub where_: Vec<ActionWhere>,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub carved_from: Vec<String>,
    #[serde(default)]
    pub renamed_from: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

impl MatrixAction {
    /// Lowest level an account override may assign to this action.
    /// Locked actions stay at [`ALWAYS_HUMAN`]; actions with `min_level` cannot go below it;
    /// all other actions may be overridden down to 1.
    pub fn min_override_level(&self) -> u8 {
        if self.locked {
            ALWAYS_HUMAN
        } else {
            self.min_level.unwrap_or(1).clamp(1, ALWAYS_HUMAN)
        }
    }
}

/// Raw deserialized TOML document before validation and indexing.
#[derive(Debug, Deserialize)]
struct RawMatrix {
    schema: String,
    version: u32,
    dial: DialSpec,
    #[serde(default)]
    facts: BTreeMap<String, FactSpec>,
    #[serde(default)]
    fallback: BTreeMap<String, String>,
    #[serde(default)]
    wrappers: WrappersSpec,
    #[serde(default)]
    overrides: OverridesSpec,
    #[serde(default)]
    plumbing: Vec<PlumbingEntry>,
    #[serde(default)]
    action: Vec<MatrixAction>,
}

/// §11 validation and parse errors returned by [`ActionMatrix::from_toml`].
#[derive(Debug, Error, PartialEq, Eq)]
pub enum MatrixError {
    #[error("failed to parse action matrix TOML: {0}")]
    Parse(String),
    #[error("unknown action matrix schema `{got}` (expected `{EXPECTED_SCHEMA}`)")]
    UnknownSchema { got: String },
    #[error(
        "invalid dial bounds in matrix: min={min}, max={max}, default={default}, never={never}"
    )]
    InvalidDial {
        min: u8,
        max: u8,
        default: u8,
        never: u8,
    },
    #[error("duplicate matrix entry id `{id}`")]
    DuplicateId { id: String },
    #[error("action `{id}` has out-of-range level {level} (expected 0..={ALWAYS_HUMAN})")]
    InvalidLevel { id: String, level: u8 },
    #[error(
        "action `{id}` has invalid min_level {min_level} (expected 1..={ALWAYS_HUMAN} and <= level {level})"
    )]
    InvalidMinLevel {
        id: String,
        min_level: u8,
        level: u8,
    },
    #[error("action `{action}` references unknown `when` fact `{fact}` not defined in [facts]")]
    UnknownFact { action: String, fact: String },
    #[error("old key `{alias}` appears in multiple aliases lists (`{first}` and `{second}`)")]
    DuplicateAlias {
        alias: String,
        first: String,
        second: String,
    },
    #[error("action `{id}` has neither a match rule nor `judged = true`")]
    UnmatchableAction { id: String },
    #[error("action `{id}` has a bare `Bash(*)` rule without a `when` guard")]
    UnconstrainedBashWildcard { id: String },
    #[error("locked action `{id}` has level {level} (locked actions must be {ALWAYS_HUMAN})")]
    LockedActionNotAlwaysAsk { id: String, level: u8 },
    #[error(
        "[overrides].locked references `{id}` which is not a locked level-{ALWAYS_HUMAN} action"
    )]
    InvalidLockedListEntry { id: String },
    #[error("[fallback] entry `{key}` references unknown action `{target}`")]
    UnknownFallbackTarget { key: String, target: String },
    #[error("action `{id}` has unknown trait group `{group}`")]
    UnknownGroup { id: String, group: String },
    #[error("action `{id}` has {verbs} verbs but {wheres} `where` entries")]
    VerbWhereMismatch {
        id: String,
        verbs: usize,
        wheres: usize,
    },
}

/// Resolution result for any v2 id or v1 alias.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatrixLookup<'a> {
    Action(&'a MatrixAction),
    Plumbing(&'a PlumbingEntry),
}

/// Hook for resolving effective action levels.
///
/// In PR 1, [`ShippedLevels`] always returns the shipped level from the matrix.
/// PR 2 plugs account-synced overrides into this hook without changing call sites.
pub trait LevelResolver: Debug + Send + Sync {
    /// Returns `(effective_level, source)` for canonical v2 `action_id`.
    /// Callers also enforce that locked actions never drop below `ALWAYS_HUMAN`.
    fn effective_level(&self, matrix: &ActionMatrix, action_id: &str) -> Option<(u8, LevelSource)>;
}

/// Default PR 1 resolver returning the shipped matrix level with [`LevelSource::Shipped`].
#[derive(Debug, Default, Clone, Copy)]
pub struct ShippedLevels;

impl LevelResolver for ShippedLevels {
    fn effective_level(&self, matrix: &ActionMatrix, action_id: &str) -> Option<(u8, LevelSource)> {
        let action = matrix.action_by_id(action_id)?;
        Some((action.level, LevelSource::Shipped))
    }
}

/// Abstract shape recorded for every R3 fallback hit (`shell.run`, `shell.run.elevated`,
/// `mcp.unclassified`, `fs.read.outside`).
///
/// Contains zero commands, paths, server/tool names, arguments, or `when` facts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FallbackHit {
    pub action_id: String,
    pub level: u8,
    pub tool_kind: ToolKind,
    pub matched_by: MatchedBy,
    pub scope: ActionScope,
    pub elevated: bool,
    pub sandboxed: bool,
    pub opaque_wrapper: bool,
    pub parts: u16,
    pub facts_unknown: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_shape: Option<CommandShape>,
}

/// Returns `true` when `action_id` is one of the four R3 fallback actions.
pub fn is_r3_fallback_action(action_id: &str) -> bool {
    R3_FALLBACK_ACTIONS.contains(&action_id)
}

/// Emits a structured abstract-only log line for an R3 fallback hit.
pub fn log_fallback_hit(hit: &FallbackHit) {
    let shape_cmd = hit
        .command_shape
        .as_ref()
        .map_or("", |s| s.command.as_str());
    let shape_sub = hit
        .command_shape
        .as_ref()
        .and_then(|s| s.subcommand.as_deref())
        .unwrap_or("");
    let shape_reason = hit.command_shape.as_ref().map(|s| s.rejection_reason);
    let shape_pos = hit.command_shape.as_ref().map_or(0, |s| s.positional_count);
    tracing::info!(
        target: "tamma::governance::fallback",
        action_id = %hit.action_id,
        level = hit.level,
        tool_kind = ?hit.tool_kind,
        matched_by = hit.matched_by.as_str(),
        scope = hit.scope.as_str(),
        elevated = hit.elevated,
        sandboxed = hit.sandboxed,
        opaque_wrapper = hit.opaque_wrapper,
        parts = hit.parts,
        facts_unknown = hit.facts_unknown,
        shape_command = shape_cmd,
        shape_subcommand = shape_sub,
        shape_rejection = ?shape_reason,
        shape_positionals = shape_pos,
        "action-levels fallback hit"
    );
}

/// Loaded, validated, and indexed v2 action matrix.
#[derive(Debug, Clone)]
pub struct ActionMatrix {
    pub schema: String,
    pub version: u32,
    pub dial: DialSpec,
    pub facts: BTreeMap<String, FactSpec>,
    pub fallback: BTreeMap<String, String>,
    pub wrappers: WrappersSpec,
    pub overrides: OverridesSpec,
    pub plumbing: Vec<PlumbingEntry>,
    pub actions: Vec<MatrixAction>,
    action_index: HashMap<String, usize>,
    plumbing_index: HashMap<String, usize>,
    alias_to_action: HashMap<String, usize>,
    alias_to_plumbing: HashMap<String, usize>,
}

const VALID_GROUPS: &[&str] = &[
    "planning-and-analysis",
    "authoring",
    "review-and-acceptance",
    "docs",
    "code-read",
    "code-write",
    "command-execution",
    "ci-and-test",
    "source-control-read",
    "source-control-write",
    "issue-tracking",
    "deploy-control",
    "external-comms",
    "model-invocation",
    "secrets",
    "platform-automation",
];

fn is_bare_bash_wildcard(rule: &str) -> bool {
    let trimmed = rule.trim();
    let Some(inner) = trimmed
        .strip_prefix("Bash(")
        .and_then(|s| s.strip_suffix(')'))
    else {
        return false;
    };
    matches!(inner.trim(), "*" | ":*" | "*:*")
}

impl ActionMatrix {
    /// Parses and validates a v2 matrix TOML string according to §11.
    pub fn from_toml(toml_src: &str) -> Result<Self, MatrixError> {
        let raw: RawMatrix =
            toml::from_str(toml_src).map_err(|e| MatrixError::Parse(e.to_string()))?;

        if raw.schema != EXPECTED_SCHEMA {
            return Err(MatrixError::UnknownSchema { got: raw.schema });
        }
        if raw.dial.min != DIAL_MIN
            || raw.dial.max != DIAL_MAX
            || raw.dial.never != ALWAYS_HUMAN
            || raw.dial.default < raw.dial.min
            || raw.dial.default > raw.dial.max
        {
            return Err(MatrixError::InvalidDial {
                min: raw.dial.min,
                max: raw.dial.max,
                default: raw.dial.default,
                never: raw.dial.never,
            });
        }

        let mut seen_ids = BTreeSet::new();
        let mut alias_owner: HashMap<String, String> = HashMap::new();
        let mut action_index = HashMap::with_capacity(raw.action.len());
        let mut plumbing_index = HashMap::with_capacity(raw.plumbing.len());
        let mut alias_to_action = HashMap::new();
        let mut alias_to_plumbing = HashMap::new();

        for (idx, p) in raw.plumbing.iter().enumerate() {
            if !seen_ids.insert(p.id.clone()) {
                return Err(MatrixError::DuplicateId { id: p.id.clone() });
            }
            plumbing_index.insert(p.id.clone(), idx);
            for alias in &p.aliases {
                if let Some(first) = alias_owner.insert(alias.clone(), p.id.clone()) {
                    return Err(MatrixError::DuplicateAlias {
                        alias: alias.clone(),
                        first,
                        second: p.id.clone(),
                    });
                }
                alias_to_plumbing.insert(alias.clone(), idx);
            }
        }

        for (idx, a) in raw.action.iter().enumerate() {
            if !seen_ids.insert(a.id.clone()) {
                return Err(MatrixError::DuplicateId { id: a.id.clone() });
            }
            if !(0..=ALWAYS_HUMAN).contains(&a.level) {
                return Err(MatrixError::InvalidLevel {
                    id: a.id.clone(),
                    level: a.level,
                });
            }
            if let Some(min_level) = a.min_level {
                if !(1..=ALWAYS_HUMAN).contains(&min_level) || min_level > a.level {
                    return Err(MatrixError::InvalidMinLevel {
                        id: a.id.clone(),
                        min_level,
                        level: a.level,
                    });
                }
            }
            if !VALID_GROUPS.contains(&a.traits.group.as_str()) {
                return Err(MatrixError::UnknownGroup {
                    id: a.id.clone(),
                    group: a.traits.group.clone(),
                });
            }
            if a.verb.len() != a.where_.len() {
                return Err(MatrixError::VerbWhereMismatch {
                    id: a.id.clone(),
                    verbs: a.verb.len(),
                    wheres: a.where_.len(),
                });
            }
            if a.match_rules.is_empty() && !a.judged && !a.command_map {
                return Err(MatrixError::UnmatchableAction { id: a.id.clone() });
            }
            for fact_key in a.when.keys() {
                if !raw.facts.contains_key(fact_key) {
                    return Err(MatrixError::UnknownFact {
                        action: a.id.clone(),
                        fact: fact_key.clone(),
                    });
                }
            }
            if a.when.is_empty() && a.match_rules.iter().any(|r| is_bare_bash_wildcard(r)) {
                return Err(MatrixError::UnconstrainedBashWildcard { id: a.id.clone() });
            }
            if a.locked && a.level != ALWAYS_HUMAN {
                return Err(MatrixError::LockedActionNotAlwaysAsk {
                    id: a.id.clone(),
                    level: a.level,
                });
            }
            action_index.insert(a.id.clone(), idx);
            for alias in &a.aliases {
                if let Some(first) = alias_owner.insert(alias.clone(), a.id.clone()) {
                    return Err(MatrixError::DuplicateAlias {
                        alias: alias.clone(),
                        first,
                        second: a.id.clone(),
                    });
                }
                alias_to_action.insert(alias.clone(), idx);
            }
        }

        // R4: verify [overrides].locked matches the locked level-101 actions.
        for locked_id in &raw.overrides.locked {
            let Some(&idx) = action_index.get(locked_id) else {
                return Err(MatrixError::InvalidLockedListEntry {
                    id: locked_id.clone(),
                });
            };
            let act = &raw.action[idx];
            if !act.locked || act.level != ALWAYS_HUMAN {
                return Err(MatrixError::LockedActionNotAlwaysAsk {
                    id: act.id.clone(),
                    level: act.level,
                });
            }
        }

        // Verify every [fallback] target exists in [[action]].
        for (key, target) in &raw.fallback {
            if !action_index.contains_key(target) {
                return Err(MatrixError::UnknownFallbackTarget {
                    key: key.clone(),
                    target: target.clone(),
                });
            }
        }

        Ok(Self {
            schema: raw.schema,
            version: raw.version,
            dial: raw.dial,
            facts: raw.facts,
            fallback: raw.fallback,
            wrappers: raw.wrappers,
            overrides: raw.overrides,
            plumbing: raw.plumbing,
            actions: raw.action,
            action_index,
            plumbing_index,
            alias_to_action,
            alias_to_plumbing,
        })
    }

    /// The action as people read it: `git · read · remote + write · in`. No paths, hosts or URLs.
    pub fn describe_action(action: &MatrixAction, app: Option<&str>) -> String {
        let app = app.filter(|a| !a.is_empty()).unwrap_or(&action.app);
        let effects: Vec<String> = action
            .verb
            .iter()
            .zip(&action.where_)
            .map(|(v, w)| format!("{} · {}", v.as_str(), w.as_str()))
            .collect();
        if effects.is_empty() {
            app.to_owned()
        } else {
            format!("{app} · {}", effects.join(" + "))
        }
    }

    /// Looks up a canonical v2 action by its exact v2 ID.
    pub fn action_by_id(&self, id: &str) -> Option<&MatrixAction> {
        self.action_index.get(id).map(|&idx| &self.actions[idx])
    }

    /// Action ID whose shipped level is the autonomy floor for unsandboxed shell commands
    /// (`"shell.run"`, 85 in `action-matrix-v2.toml`).
    pub const UNSANDBOXED_SHELL_ACTION_ID: &'static str = "shell.run";

    /// Shipped autonomy level of an unsandboxed shell command (`"shell.run"`), if defined in
    /// this matrix.
    pub fn unsandboxed_shell_floor(&self) -> Option<u8> {
        self.action_by_id(Self::UNSANDBOXED_SHELL_ACTION_ID)
            .map(|a| a.level)
    }

    /// Shipped autonomy level of an unsandboxed shell command (`"shell.run"`), failing closed
    /// to [`ALWAYS_HUMAN`] if the action is absent from this matrix.
    pub fn unsandboxed_shell_level(&self) -> u8 {
        self.unsandboxed_shell_floor().unwrap_or(ALWAYS_HUMAN)
    }

    /// Looks up a canonical v2 action by either its v2 ID or any v1 alias.
    pub fn resolve_action(&self, id_or_alias: &str) -> Option<&MatrixAction> {
        if let Some(a) = self.action_by_id(id_or_alias) {
            return Some(a);
        }
        self.alias_to_action
            .get(id_or_alias)
            .map(|&idx| &self.actions[idx])
    }

    /// Looks up a plumbing entry by its v2 ID or any v1 alias.
    pub fn resolve_plumbing(&self, id_or_alias: &str) -> Option<&PlumbingEntry> {
        if let Some(&idx) = self.plumbing_index.get(id_or_alias) {
            return Some(&self.plumbing[idx]);
        }
        self.alias_to_plumbing
            .get(id_or_alias)
            .map(|&idx| &self.plumbing[idx])
    }

    /// Looks up either an action or a plumbing entry by v2 ID or v1 alias.
    pub fn resolve(&self, id_or_alias: &str) -> Option<MatrixLookup<'_>> {
        if let Some(a) = self.resolve_action(id_or_alias) {
            return Some(MatrixLookup::Action(a));
        }
        self.resolve_plumbing(id_or_alias)
            .map(MatrixLookup::Plumbing)
    }

    /// Resolves any v2 ID or v1 alias to its canonical v2 ID (action or plumbing).
    pub fn canonical_id<'a>(&'a self, id_or_alias: &str) -> Option<&'a str> {
        match self.resolve(id_or_alias)? {
            MatrixLookup::Action(a) => Some(a.id.as_str()),
            MatrixLookup::Plumbing(p) => Some(p.id.as_str()),
        }
    }

    /// Returns the static canonical v2 action ID for a known action (or v1 alias).
    /// Returns `None` for unknown IDs so arbitrary strings can never cross the Jev boundary.
    pub fn canonical_action_id<'a>(&'a self, id_or_alias: &str) -> Option<&'a str> {
        self.resolve_action(id_or_alias).map(|a| a.id.as_str())
    }

    /// Returns `(effective_level, source)` for an action (accepts v2 ID or v1 alias).
    ///
    /// In PR 1 this returns the shipped level with [`LevelSource::Shipped`].
    /// PR 2 plugs account overrides via [`Self::effective_level_with`].
    pub fn effective_level(&self, action: &str) -> Option<(u8, LevelSource)> {
        self.effective_level_with(action, &ShippedLevels)
    }

    /// Resolves `(effective_level, source)` through a pluggable [`LevelResolver`].
    ///
    /// Locked actions are always pinned to `(ALWAYS_HUMAN, LevelSource::Shipped)` regardless
    /// of what `resolver` returns (R4 defense in depth).
    pub fn effective_level_with(
        &self,
        action: &str,
        resolver: &dyn LevelResolver,
    ) -> Option<(u8, LevelSource)> {
        let entry = self.resolve_action(action)?;
        if entry.locked {
            return Some((ALWAYS_HUMAN, LevelSource::Shipped));
        }
        let (lvl, source) = resolver.effective_level(self, &entry.id)?;
        // Level 0 is the shipped level of plain reads (`fs.read`, `git.read`): asked at no
        // dial. An account override stays at 1 or above, and never below the action's `min_level`.
        let floor = if source == LevelSource::Shipped && lvl == entry.level {
            0
        } else {
            entry.min_override_level()
        };
        Some((lvl.clamp(floor, ALWAYS_HUMAN), source))
    }

    /// Returns the fallback action for a `[fallback]` key (e.g. `"Bash"`, `"Bash.elevated"`, `"Read"`).
    pub fn fallback_action(&self, key: &str) -> Option<&MatrixAction> {
        let id = self.fallback.get(key)?;
        self.action_by_id(id)
    }

    /// Evaluates the highest effective level across a slice of action IDs (or aliases).
    /// Returns `None` if `actions` is empty or any action is unknown (fail closed).
    pub fn highest_effective_level<'a>(
        &'a self,
        actions: &[&str],
        resolver: &dyn LevelResolver,
    ) -> Option<(&'a MatrixAction, u8, LevelSource)> {
        let mut best: Option<(&'a MatrixAction, u8, LevelSource)> = None;
        for &action_key in actions {
            let entry = self.resolve_action(action_key)?;
            let (lvl, src) = self.effective_level_with(&entry.id, resolver)?;
            if best.is_none_or(|(_, best_lvl, _)| lvl > best_lvl) {
                best = Some((entry, lvl, src));
            }
        }
        best
    }
}

/// Returns the shipped, validated v2 action matrix (parsed once on first access).
pub fn shipped_matrix() -> &'static ActionMatrix {
    static MATRIX: LazyLock<ActionMatrix> = LazyLock::new(|| {
        ActionMatrix::from_toml(ACTION_MATRIX_V2_TOML)
            .expect("shipped action-matrix-v2.toml must satisfy §11 validation")
    });
    &MATRIX
}

/// Convenience hook: effective level for `action` against the shipped matrix.
pub fn effective_level(action: &str) -> Option<(u8, LevelSource)> {
    shipped_matrix().effective_level(action)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_action_names_its_app_verb_and_where() {
        let m = shipped_matrix();
        for a in &m.actions {
            assert!(!a.app.is_empty(), "{} has no app", a.id);
            assert!(!a.verb.is_empty(), "{} has no verb", a.id);
            assert_eq!(a.verb.len(), a.where_.len(), "{}", a.id);
            // An action that lands only on this computer's project folder is scoped there.
            if matches!(a.traits.scope, ActionScope::Run) {
                assert!(
                    a.where_
                        .iter()
                        .any(|w| matches!(w, ActionWhere::In | ActionWhere::Remote)),
                    "{} is scope run but lands nowhere in the folder",
                    a.id
                );
            }
            if matches!(a.traits.scope, ActionScope::Machine) {
                assert!(
                    !a.where_.contains(&ActionWhere::In) || a.where_.contains(&ActionWhere::Out),
                    "{} is scope machine but lands only in the folder",
                    a.id
                );
            }
        }
        let fetch = m.action_by_id("git.fetch").unwrap();
        assert_eq!(
            ActionMatrix::describe_action(fetch, None),
            "git · read · remote"
        );
        let pull = m.action_by_id("git.pull").unwrap();
        assert_eq!(
            ActionMatrix::describe_action(pull, None),
            "git · read · remote + write · in"
        );
    }

    #[test]
    fn shipped_matrix_loads_and_validates_cleanly() {
        let m = shipped_matrix();
        assert_eq!(m.schema, EXPECTED_SCHEMA);
        assert_eq!(m.version, 6);
        assert_eq!(m.dial.min, 0);
        assert_eq!(m.dial.max, 100);
        assert_eq!(m.dial.default, 75);
        assert_eq!(m.dial.never, 101);
        // 345: 332 + 7 secret request/save actions (#125) + 2 disk-cache cleanup actions
        // (#200) + the added-MCP-server tools (`mcp.servers.read`, `mcp.servers.call`,
        // `mcp.server.start`) + `orc.resolve.ambiguity`; 347 with the repository discovery
        // primitives `project.repos.find` and `project.repos.record`; 348 with the worktree
        // flow's read `worktree.status`; 369 with the 21 flow decision/action keys (including
        // `git.history.rewrite`); 371 with the process stop primitives
        // `project.processes.list` and `process.stop.recorded`; 372 with `machine.load.read`;
        // 373 with `git.merge.base` (level 100, min_level 100); 374 with
        // `test.run.unsandboxed_modified` (level 101, configurable).
        assert_eq!(m.actions.len(), 374);
        let unsandboxed_tests = m
            .resolve_action("test.run.unsandboxed_modified")
            .expect("test.run.unsandboxed_modified action present");
        assert_eq!(unsandboxed_tests.id, "test.run.unsandboxed_modified");
        assert_eq!(unsandboxed_tests.level, 101);
        assert!(!unsandboxed_tests.locked);
        let merge_base = m
            .resolve_action("effect:git.merge.base")
            .expect("git.merge.base action present");
        assert_eq!(merge_base.id, "git.merge.base");
        assert_eq!(merge_base.level, 100);
        assert_eq!(merge_base.min_level, Some(100));
        assert_eq!(m.plumbing.len(), 6);
        assert_eq!(m.facts.len(), 36);

        let always_ask_count = m.actions.iter().filter(|a| a.level == ALWAYS_HUMAN).count();
        // 61: #584's shell.invalid and shell.oversize, and #587's shell.run.elevated
        // (supervisor's ruling); 68 with the seven secret request and save actions; 69 with
        // `orc.resolve.ambiguity` (level 101, min_level 100); 76 with the seven always-ask
        // flow keys (`cert.renew`, `dns.apply`, `git.history.rewrite`,
        // `host.patch.production`, `infra.apply.production`, `runbook.step_gate`,
        // `shift_handover.ack`); 77 with `test.run.unsandboxed_modified` (level 101).
        assert_eq!(always_ask_count, 77);

        let locked: Vec<&str> = m
            .actions
            .iter()
            .filter(|a| a.locked)
            .map(|a| a.id.as_str())
            .collect();
        assert_eq!(
            locked,
            vec![
                "net.request.local.tamma",
                "net.request.tamma_token",
                "shell.invalid",
                "shell.oversize",
                "shell.run.elevated",
                "account.credentials.change",
                "fs.write.agent_permissions",
                "governance.change",
            ]
        );
    }

    /// `shell.run.unsandboxed` stays in the shipped matrix at level 101 for the
    /// `ACT.SANDBOX.BYPASSED` record (`honored: false`) and Codex permission-widening asks,
    /// without appearing in the tutorial's locked-action list (TAM-96).
    #[test]
    fn shell_run_unsandboxed_stays_in_matrix_without_being_locked() {
        let m = shipped_matrix();
        let a = m
            .action_by_id("shell.run.unsandboxed")
            .expect("shell.run.unsandboxed is in the shipped matrix");
        assert_eq!(a.level, ALWAYS_HUMAN);
        assert!(!a.locked);
        assert!(!m
            .overrides
            .locked
            .iter()
            .any(|id| id == "shell.run.unsandboxed"));
        for stricter_than in ["shell.run", "shell.run.elevated", "shell.run.sandboxed"] {
            let other = m.action_by_id(stricter_than).expect(stricter_than);
            assert!(
                a.level >= other.level,
                "shell.run.unsandboxed ({}) must be at least as strict as {stricter_than} ({})",
                a.level,
                other.level
            );
        }
        assert_eq!(a.app, "shell");
        assert!(a.verb.contains(&ActionVerb::Execute));
        assert!(a.where_.contains(&ActionWhere::Any));
    }

    #[test]
    fn effective_level_hook_returns_shipped_and_enforces_locks() {
        let m = shipped_matrix();
        assert_eq!(
            m.effective_level("git.push"),
            Some((60, LevelSource::Shipped))
        );
        assert_eq!(
            m.effective_level("effect:git.push"),
            Some((60, LevelSource::Shipped))
        );
        assert_eq!(
            m.effective_level("forge.pr.create"),
            Some((65, LevelSource::Shipped))
        );
        assert_eq!(
            m.effective_level("governance.change"),
            Some((101, LevelSource::Shipped))
        );

        // Level 0 is only the shipped level of a plain read: an account override of 0 is held
        // at 1, and an override of a read to 0 too, while the shipped 0 stays 0.
        #[derive(Debug)]
        struct ZeroResolver;
        impl LevelResolver for ZeroResolver {
            fn effective_level(&self, _m: &ActionMatrix, _id: &str) -> Option<(u8, LevelSource)> {
                Some((0, LevelSource::Override))
            }
        }
        assert_eq!(
            m.effective_level_with("git.push", &ZeroResolver),
            Some((1, LevelSource::Override))
        );
        assert_eq!(
            m.effective_level_with("fs.read", &ZeroResolver),
            Some((1, LevelSource::Override))
        );
        assert_eq!(
            m.effective_level("fs.read"),
            Some((0, LevelSource::Shipped))
        );
        assert_eq!(
            m.effective_level("git.read"),
            Some((0, LevelSource::Shipped))
        );
        // At dial 0, level 0 proceeds and level 1 escalates.
        let at_dial_0 = |level: u8| {
            use crate::decision::{
                AbstractContext, ActionCategory, ActionRef, ChoiceSet, DecisionKind,
                DecisionModule, DecisionRequest, LocalContext,
            };
            let kind = DecisionKind::ToolApproval;
            DecisionModule::with_rules(0).decide(&DecisionRequest {
                project_id: "p".into(),
                run_id: "r".into(),
                kind,
                action: ActionRef::single("fs.read", "Read a file", level),
                concrete: LocalContext::default(),
                abstract_view: AbstractContext::new("fs.read", ActionCategory::CodeRead, level),
                choices: ChoiceSet::for_kind(kind),
            })
        };
        assert!(at_dial_0(0).is_proceed());
        assert!(at_dial_0(1).escalate);

        // Even a custom resolver attempting to lower a locked action cannot lower it below 101.
        #[derive(Debug)]
        struct LooseResolver;
        impl LevelResolver for LooseResolver {
            fn effective_level(&self, _m: &ActionMatrix, _id: &str) -> Option<(u8, LevelSource)> {
                Some((10, LevelSource::Override))
            }
        }
        assert_eq!(
            m.effective_level_with("git.push", &LooseResolver),
            Some((10, LevelSource::Override))
        );
        for locked in [
            "governance.change",
            "fs.write.agent_permissions",
            "account.credentials.change",
            "net.request.local.tamma",
            "net.request.tamma_token",
        ] {
            assert_eq!(
                m.effective_level_with(locked, &LooseResolver),
                Some((ALWAYS_HUMAN, LevelSource::Shipped)),
                "locked action {locked} must remain 101"
            );
        }
    }

    fn minimal_valid_matrix() -> String {
        r#"
schema  = "tamma.action-matrix/2"
version = 2

[dial]
min = 0
max = 100
default = 75
never = 101

[facts]
"sandbox" = { values = "verified | none", when_unknown = "none" }

[fallback]
"Bash" = "shell.run"

[wrappers]
strip = ["env"]
elevate = ["sudo"]
opaque = ["sh -c"]

[overrides]
enabled = true
locked = ["governance.change"]

[[action]]
id = "shell.run"
level = 85
about = "Fallback command"
judged = true
traits = { group = "command-execution", scope = "machine", undo = "hard", affects = "user", cost = "none", flags = ["command"] }
aliases = ["tool:shell_execute"]

[[action]]
id = "governance.change"
level = 101
about = "Change controls"
match = ["Bash(tamma dial*)"]
locked = true
traits = { group = "platform-automation", scope = "account", undo = "hard", affects = "user", cost = "none", flags = ["mutating"] }
aliases = ["platform-task:governance.policy.update"]
"#
        .to_owned()
    }

    #[test]
    fn loader_accepts_minimal_valid_matrix() {
        assert!(ActionMatrix::from_toml(&minimal_valid_matrix()).is_ok());
    }

    #[test]
    fn loader_refuses_unknown_schema() {
        let bad = minimal_valid_matrix().replace("tamma.action-matrix/2", "tamma.action-matrix/99");
        assert!(matches!(
            ActionMatrix::from_toml(&bad),
            Err(MatrixError::UnknownSchema { .. })
        ));
    }

    #[test]
    fn loader_refuses_unknown_when_fact() {
        let bad = format!(
            "{}\n[[action]]\nid = \"bad.fact\"\nlevel = 20\nabout = \"x\"\nmatch = [\"Bash(foo*)\"]\nwhen = {{ \"not.a.fact\" = \"yes\" }}\ntraits = {{ group = \"code-read\", scope = \"run\", undo = \"easy\", affects = \"nobody\", cost = \"none\", flags = [\"read_only\"] }}\n",
            minimal_valid_matrix()
        );
        assert!(matches!(
            ActionMatrix::from_toml(&bad),
            Err(MatrixError::UnknownFact { fact, .. }) if fact == "not.a.fact"
        ));
    }

    #[test]
    fn loader_refuses_duplicate_alias() {
        let bad = format!(
            "{}\n[[action]]\nid = \"dup.alias\"\nlevel = 20\nabout = \"x\"\nmatch = [\"Bash(foo*)\"]\naliases = [\"tool:shell_execute\"]\ntraits = {{ group = \"code-read\", scope = \"run\", undo = \"easy\", affects = \"nobody\", cost = \"none\", flags = [\"read_only\"] }}\n",
            minimal_valid_matrix()
        );
        assert!(matches!(
            ActionMatrix::from_toml(&bad),
            Err(MatrixError::DuplicateAlias { alias, .. }) if alias == "tool:shell_execute"
        ));
    }

    #[test]
    fn loader_refuses_action_without_match_or_judged() {
        let bad = format!(
            "{}\n[[action]]\nid = \"no.match\"\nlevel = 20\nabout = \"x\"\ntraits = {{ group = \"code-read\", scope = \"run\", undo = \"easy\", affects = \"nobody\", cost = \"none\", flags = [\"read_only\"] }}\n",
            minimal_valid_matrix()
        );
        assert!(matches!(
            ActionMatrix::from_toml(&bad),
            Err(MatrixError::UnmatchableAction { id }) if id == "no.match"
        ));
    }

    #[test]
    fn loader_refuses_bare_bash_wildcard_without_when() {
        let bad = format!(
            "{}\n[[action]]\nid = \"too.broad\"\nlevel = 20\nabout = \"x\"\nmatch = [\"Bash(*)\"]\ntraits = {{ group = \"command-execution\", scope = \"run\", undo = \"easy\", affects = \"nobody\", cost = \"none\", flags = [\"command\"] }}\n",
            minimal_valid_matrix()
        );
        assert!(matches!(
            ActionMatrix::from_toml(&bad),
            Err(MatrixError::UnconstrainedBashWildcard { id }) if id == "too.broad"
        ));
    }

    #[test]
    fn loader_allows_bash_wildcard_with_when_guard() {
        let ok = format!(
            "{}\n[[action]]\nid = \"sandboxed\"\nlevel = 40\nabout = \"x\"\nmatch = [\"Bash(*)\"]\nwhen = {{ \"sandbox\" = \"verified\" }}\ntraits = {{ group = \"command-execution\", scope = \"run\", undo = \"easy\", affects = \"nobody\", cost = \"none\", flags = [\"command\"] }}\n",
            minimal_valid_matrix()
        );
        assert!(ActionMatrix::from_toml(&ok).is_ok());
    }

    #[test]
    fn shipped_matrix_has_no_lowering_bash_rules() {
        let m = shipped_matrix();
        for a in &m.actions {
            if a.level < 85 {
                for rule in &a.match_rules {
                    assert!(
                        !rule.trim().starts_with("Bash("),
                        "action `{}` (level {}) still carries lowering Bash rule `{rule}`",
                        a.id,
                        a.level
                    );
                }
            }
        }
    }

    #[test]
    fn loader_refuses_locked_action_whose_level_is_not_101() {
        let bad = minimal_valid_matrix().replace("level = 101", "level = 90");
        assert!(matches!(
            ActionMatrix::from_toml(&bad),
            Err(MatrixError::LockedActionNotAlwaysAsk { id, level: 90 }) if id == "governance.change"
        ));
    }

    #[test]
    fn orc_ask_and_history_tools_are_catalogued_in_v2_matrix() {
        let m = shipped_matrix();
        let ask = m.action_by_id("orc.ask").expect("orc.ask exists");
        assert_eq!(ask.level, 15);
        assert_eq!(ask.traits.group, "planning-and-analysis");
        assert_eq!(ask.traits.scope, ActionScope::Project);
        assert!(ask.traits.flags.contains(&MatrixFlag::ReadOnly));
        assert_eq!(m.canonical_action_id("tool:orc.ask"), Some("orc.ask"));
        for rule in [
            "mcp__tamma__tamma_ask_orchestrator",
            "mcp__tamma__tamma_ask_orchestrator_reply",
            "rpc(orc.agent.request)",
            "rpc(orc.agent.reply)",
        ] {
            assert!(
                ask.match_rules.iter().any(|r| r == rule),
                "orc.ask missing match rule {rule}"
            );
        }

        let data_read = m.action_by_id("data.read").expect("data.read exists");
        assert_eq!(data_read.level, 1);
        assert_eq!(
            m.canonical_action_id("tool:chat.history"),
            Some("data.read")
        );
        assert_eq!(
            m.canonical_action_id("tool:thread.history"),
            Some("data.read")
        );
        for rule in [
            "mcp__tamma__tamma_chat_history",
            "mcp__tamma__tamma_thread_history",
        ] {
            assert!(
                data_read.match_rules.iter().any(|r| r == rule),
                "data.read missing match rule {rule}"
            );
        }
    }

    #[test]
    fn orc_resolve_ambiguity_ships_always_ask_with_min_level_100() {
        let m = shipped_matrix();
        let act = m
            .action_by_id("orc.resolve.ambiguity")
            .expect("orc.resolve.ambiguity exists");
        assert_eq!(act.level, ALWAYS_HUMAN);
        assert_eq!(act.min_level, Some(100));
        assert_eq!(act.min_override_level(), 100);
        assert!(!act.locked);
        assert!(!act.judged);
        assert_eq!(act.app, "orc");
        assert_eq!(act.traits.group, "planning-and-analysis");
        assert_eq!(act.traits.undo, ActionUndo::Hard);
        assert_eq!(act.traits.affects, ActionAffects::User);
        assert!(act.traits.flags.contains(&MatrixFlag::Mutating));
        assert!(act.about.to_ascii_lowercase().contains("requirements"));

        // Shipped effective level is 101 (always ask).
        assert_eq!(
            m.effective_level("orc.resolve.ambiguity"),
            Some((ALWAYS_HUMAN, LevelSource::Shipped))
        );

        // An account override below 100 (e.g. 50 or 99) is clamped up to 100.
        #[derive(Debug)]
        struct FixedOverride(u8);
        impl LevelResolver for FixedOverride {
            fn effective_level(&self, _m: &ActionMatrix, _id: &str) -> Option<(u8, LevelSource)> {
                Some((self.0, LevelSource::Override))
            }
        }
        assert_eq!(
            m.effective_level_with("orc.resolve.ambiguity", &FixedOverride(50)),
            Some((100, LevelSource::Override))
        );
        assert_eq!(
            m.effective_level_with("orc.resolve.ambiguity", &FixedOverride(99)),
            Some((100, LevelSource::Override))
        );
        assert_eq!(
            m.effective_level_with("orc.resolve.ambiguity", &FixedOverride(100)),
            Some((100, LevelSource::Override))
        );
        assert_eq!(
            m.effective_level_with("orc.resolve.ambiguity", &FixedOverride(101)),
            Some((101, LevelSource::Override))
        );
    }

    #[test]
    fn loader_rejects_invalid_min_level() {
        let zero = format!(
            "{}\n[[action]]\nid = \"bad.zero\"\nlevel = 101\nmin_level = 0\nabout = \"x\"\nmatch = [\"stage(x)\"]\ntraits = {{ group = \"planning-and-analysis\", scope = \"tamma\", undo = \"hard\", affects = \"user\", cost = \"none\", flags = [\"mutating\"] }}\n",
            minimal_valid_matrix()
        );
        assert!(matches!(
            ActionMatrix::from_toml(&zero),
            Err(MatrixError::InvalidMinLevel { id, min_level: 0, level: 101 }) if id == "bad.zero"
        ));

        let above = format!(
            "{}\n[[action]]\nid = \"bad.above\"\nlevel = 80\nmin_level = 90\nabout = \"x\"\nmatch = [\"stage(x)\"]\ntraits = {{ group = \"planning-and-analysis\", scope = \"tamma\", undo = \"hard\", affects = \"user\", cost = \"none\", flags = [\"mutating\"] }}\n",
            minimal_valid_matrix()
        );
        assert!(matches!(
            ActionMatrix::from_toml(&above),
            Err(MatrixError::InvalidMinLevel { id, min_level: 90, level: 80 }) if id == "bad.above"
        ));
    }
}
