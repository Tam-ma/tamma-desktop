//! Generic Brain step `allowed_tools` resolution from the shipped action matrix and command map.
//!
//! A Brain step's `allowed_tools` list may mix:
//! - **Harness tool names** (`read`, `read_file`, `search`, `grep`, `glob`, `edit`, `edit_file`,
//!   `write`, `MultiEdit`, `bash`, `run_tests`, `run_lint`), which grant the corresponding
//!   harness channel unscoped (governed by the existing bounds and approval rules).
//! - **Action matrix keys** (`tracker_read`, `forge_read`, `fs_write_ci`, `web_fetch`, ...),
//!   resolved generically from [`tamma_decide::matrix::shipped_matrix`] (canonical IDs and
//!   aliases, in dot form or dot-to-underscore form). Each resolved matrix action grants only
//!   executable tools that can genuinely run and be classified in a Brain step today (`Read`,
//!   `Grep`, `Glob`, `Edit`, `Write`, `MultiEdit`, `Bash`, `WebFetch`, `WebSearch`, or built-in
//!   `mcp__tamma__*` tools) and records the canonical `action_id` so runtime approvals scope
//!   every part of every call on those channels to the listed actions only.
//!
//! Any unknown name refuses the turn and names the unrecognized entry. Any known matrix action
//! that cannot run in a Brain step today (no executable tool, external MCP server without
//! per-call classification / Brain turn token, level-101 always-human actions, or workflow-step
//! sleep refusal) is reported clearly (`NoToolYet`), never silently skipped.
//!
//! [`allowed_tools_catalog_text`] publishes the machine-readable JSON list
//! (`crates/tamma-workflows/flows/brain-allowed-tools.v1.json`) generated directly from this
//! resolver so `Tam-ma/flows` CI checks every flow against the exact runtime rules.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::sync::OnceLock;

use serde_json::{json, Value};
use tamma_decide::decision::ALWAYS_HUMAN;
use tamma_decide::matrix::{shipped_matrix, CommandMap, MatrixAction, MatrixFlag};

/// Schema identifier for the published machine-readable allowlist catalog.
pub const BRAIN_ALLOWED_TOOLS_SCHEMA: &str = "tamma.brain-allowed-tools.v1";
/// Catalog format version.
pub const BRAIN_ALLOWED_TOOLS_FORMAT: u32 = 1;
/// Checked-in file name inside `crates/tamma-workflows/flows/`.
pub const BRAIN_ALLOWED_TOOLS_FILE: &str = "brain-allowed-tools.v1.json";

/// Harness-level tool channel granted by a built-in harness name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessToolKind {
    Read,
    Write,
    Shell { tests: bool, lint: bool },
}

impl HarnessToolKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "harness_read",
            Self::Write => "harness_write",
            Self::Shell {
                tests: true,
                lint: true,
            } => "harness_shell",
            Self::Shell {
                tests: true,
                lint: false,
            } => "harness_tests",
            Self::Shell {
                tests: false,
                lint: true,
            } => "harness_lint",
            Self::Shell {
                tests: false,
                lint: false,
            } => "harness_shell",
        }
    }
}

/// One recognized harness tool name and the harness tool(s) it maps to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HarnessToolSpec {
    pub name: &'static str,
    pub kind: HarnessToolKind,
    pub tools: &'static [&'static str],
}

/// All harness tool names accepted directly in `allowed_tools` (Lite and Full Brain packs).
pub const HARNESS_TOOLS: &[HarnessToolSpec] = &[
    HarnessToolSpec {
        name: "Read",
        kind: HarnessToolKind::Read,
        tools: &["Read"],
    },
    HarnessToolSpec {
        name: "read",
        kind: HarnessToolKind::Read,
        tools: &["Read"],
    },
    HarnessToolSpec {
        name: "read_file",
        kind: HarnessToolKind::Read,
        tools: &["Read"],
    },
    HarnessToolSpec {
        name: "search",
        kind: HarnessToolKind::Read,
        tools: &["Grep", "Glob"],
    },
    HarnessToolSpec {
        name: "Grep",
        kind: HarnessToolKind::Read,
        tools: &["Grep"],
    },
    HarnessToolSpec {
        name: "grep",
        kind: HarnessToolKind::Read,
        tools: &["Grep"],
    },
    HarnessToolSpec {
        name: "Glob",
        kind: HarnessToolKind::Read,
        tools: &["Glob"],
    },
    HarnessToolSpec {
        name: "glob",
        kind: HarnessToolKind::Read,
        tools: &["Glob"],
    },
    HarnessToolSpec {
        name: "Edit",
        kind: HarnessToolKind::Write,
        tools: &["Edit"],
    },
    HarnessToolSpec {
        name: "edit",
        kind: HarnessToolKind::Write,
        tools: &["Edit"],
    },
    HarnessToolSpec {
        name: "edit_file",
        kind: HarnessToolKind::Write,
        tools: &["Edit"],
    },
    HarnessToolSpec {
        name: "Write",
        kind: HarnessToolKind::Write,
        tools: &["Write"],
    },
    HarnessToolSpec {
        name: "write",
        kind: HarnessToolKind::Write,
        tools: &["Write"],
    },
    HarnessToolSpec {
        name: "MultiEdit",
        kind: HarnessToolKind::Write,
        tools: &["MultiEdit"],
    },
    HarnessToolSpec {
        name: "Bash",
        kind: HarnessToolKind::Shell {
            tests: true,
            lint: true,
        },
        tools: &["Bash"],
    },
    HarnessToolSpec {
        name: "bash",
        kind: HarnessToolKind::Shell {
            tests: true,
            lint: true,
        },
        tools: &["Bash"],
    },
    HarnessToolSpec {
        name: "run_tests",
        kind: HarnessToolKind::Shell {
            tests: true,
            lint: false,
        },
        tools: &["Bash"],
    },
    HarnessToolSpec {
        name: "run_lint",
        kind: HarnessToolKind::Shell {
            tests: false,
            lint: true,
        },
        tools: &["Bash"],
    },
];

/// Whether a matrix action can genuinely execute in a Brain provider turn on Desktop today.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionToolSupport {
    Supported,
    NoToolYet,
}

impl ActionToolSupport {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Supported => "supported",
            Self::NoToolYet => "no_tool_yet",
        }
    }
}

/// Capabilities derived generically from one [`MatrixAction`] and the built-in [`CommandMap`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatrixActionTools {
    pub action_id: String,
    pub underscore_name: String,
    pub aliases: Vec<String>,
    pub support: ActionToolSupport,
    /// Machine reason when `support == ActionToolSupport::NoToolYet`.
    pub no_tool_reason: Option<&'static str>,
    pub tools: Vec<String>,
    pub grants_read: bool,
    pub grants_write: bool,
    pub grants_shell: bool,
    pub mutating_shell: bool,
    pub is_read_only: bool,
    pub loads_confirmed_checks: bool,
}

/// Why a Brain step's `allowed_tools` list was refused before starting a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolAllowlistError {
    /// Entry is neither a harness tool name nor a known action matrix key/alias.
    UnknownTool { name: String },
    /// Entry resolves to a real action matrix key, but cannot be executed by a Brain step on
    /// Desktop yet.
    NoToolYet { name: String, action_id: String },
}

impl ToolAllowlistError {
    /// Closed-vocabulary Brain receipt reason code for this refusal.
    pub const fn receipt_reason(&self) -> &'static str {
        match self {
            Self::UnknownTool { .. } => "provider_turn.invalid_tool_allowlist",
            Self::NoToolYet { .. } => "provider_turn.tool_unavailable",
        }
    }
}

impl fmt::Display for ToolAllowlistError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownTool { name } => write!(
                f,
                "unknown tool allowlist entry '{name}': not a harness tool or action matrix key"
            ),
            Self::NoToolYet { name, action_id } => write!(
                f,
                "action '{action_id}' (requested as '{name}') has no executable tool on Desktop yet"
            ),
        }
    }
}

impl std::error::Error for ToolAllowlistError {}

/// Fully resolved tool allowlist and channel scoping for one Brain provider turn.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ResolvedStepTools {
    /// Deduplicated tool names handed to the provider driver (`TurnSpec::allowed_tools`).
    pub tools: Vec<String>,
    /// Unscoped harness channels granted by harness tool names (`read`, `edit`, `bash`, ...).
    pub harness_read: bool,
    pub harness_write: bool,
    pub harness_shell: bool,
    /// Step requests file-write capability (harness write or a matrix action with `Edit`/`Write`).
    pub write: bool,
    /// Step requests shell capability via a matrix action (does not require confirmed checks or
    /// the `tool:test_run` gate on its own).
    pub matrix_shell: bool,
    /// True when any matrix-scoped shell action carries `Mutating` or `Destructive` flags (needs
    /// a managed worktree).
    pub mutating_matrix_shell: bool,
    /// True when any listed matrix action is not strictly read-only (e.g. `thread.message` or
    /// `tracker.issue.update`), used to reject mutating actions on read-only triage turns.
    pub has_non_readonly_matrix_action: bool,
    /// Load confirmed `test_command` / `lint_command` into `ReadPolicy::commands` so the matcher
    /// can classify them as `test.run`.
    pub tests: bool,
    pub lint: bool,
    /// Canonical matrix `action_id`s explicitly listed by the step (in matrix-key form).
    pub allowed_matrix_actions: BTreeSet<String>,
}

impl ResolvedStepTools {
    /// Whether the step grants any shell access (either harness shell or matrix-scoped shell).
    pub fn has_shell(&self) -> bool {
        self.harness_shell || self.matrix_shell
    }

    /// Whether the step grants any file-read harness tool (`Read`, `Grep`, `Glob`).
    pub fn has_read(&self) -> bool {
        self.tools
            .iter()
            .any(|t| matches!(t.as_str(), "Read" | "Grep" | "Glob"))
    }

    /// Whether the step needs a managed Git worktree before running (writes, harness shell, or
    /// mutating/destructive matrix shell). Read-only matrix shell (`tracker_read`, `forge_read`,
    /// `git_read`, `fs_read`) does not require a worktree.
    pub fn needs_worktree(&self) -> bool {
        self.write || self.harness_shell || self.mutating_matrix_shell
    }

    /// Strictly read-only check for triage turns: no writes, no harness shell, and every listed
    /// matrix action is read-only.
    pub fn is_triage_read_only(&self) -> bool {
        !self.write && !self.harness_shell && !self.has_non_readonly_matrix_action
    }
}

struct MatrixToolIndex {
    /// All matrix actions sorted by canonical `action_id`.
    entries: Vec<MatrixActionTools>,
    /// Lookup from normalized name (dot-form, underscore-form, aliases) -> index in `entries`.
    by_name: HashMap<String, usize>,
}

/// Built-in `tamma-mcp` tools exposed by the default tokenless read-only profile (no
/// `TAMMA_AGENT_TOKEN` and no `TurnRegistry` `TAMMA_TURN_TOKEN` — see
/// `tamma_mcp::ToolPolicy::read_only()`). Brain steps do not inject a thread `agent_token` or a
/// `TurnRegistry` `turn_token`, so `mcp__tamma__*` tools outside this list cannot run on a Brain
/// step today.
const TOKENLESS_TAMMA_MCP_TOOLS: &[&str] = &[
    "mcp__tamma__tamma_thread_messages",
    "mcp__tamma__tamma_workflow_status",
    "mcp__tamma__tamma_thread_list",
    "mcp__tamma__tamma_thread_read",
    "mcp__tamma__tamma_document_list",
    "mcp__tamma__tamma_provider_status",
    "mcp__tamma__tamma_connector_list",
];

fn tamma_mcp_glob_matches(pattern: &str, tool: &str) -> bool {
    let Some((prefix, suffix)) = pattern.split_once('*') else {
        return pattern == tool;
    };
    tool.len() >= prefix.len() + suffix.len() && tool.starts_with(prefix) && tool.ends_with(suffix)
}

fn derive_action_tools(
    action: &MatrixAction,
    command_map_actions: &BTreeSet<String>,
) -> MatrixActionTools {
    let underscore_name = action.id.replace('.', "_");
    let mut alias_set = BTreeSet::new();
    for alias in &action.aliases {
        alias_set.insert(alias.clone());
        let normalized = alias.replace('.', "_");
        if normalized != action.id && normalized != underscore_name {
            alias_set.insert(normalized);
        }
    }
    alias_set.remove(&action.id);
    alias_set.remove(&underscore_name);
    let aliases: Vec<String> = alias_set.into_iter().collect();

    let is_read_only = action.traits.flags.contains(&MatrixFlag::ReadOnly)
        && !action.traits.flags.iter().any(|f| {
            matches!(
                f,
                MatrixFlag::Mutating | MatrixFlag::Destructive | MatrixFlag::Command
            )
        })
        && action.id != "git.fetch";

    let unavailable = |reason: &'static str| MatrixActionTools {
        action_id: action.id.clone(),
        underscore_name: underscore_name.clone(),
        aliases: aliases.clone(),
        support: ActionToolSupport::NoToolYet,
        no_tool_reason: Some(reason),
        tools: Vec::new(),
        grants_read: false,
        grants_write: false,
        grants_shell: false,
        mutating_shell: false,
        is_read_only,
        loads_confirmed_checks: false,
    };

    // Brain steps run with `workflow_step: true` and `decision_is_bounded`, which unconditionally
    // refuses level-101 (`ALWAYS_HUMAN`) / locked actions and `schedule.create` (`sleep_refused`).
    if action.level >= ALWAYS_HUMAN || action.locked {
        return unavailable("always_human");
    }
    if action.id == "schedule.create" {
        return unavailable("workflow_step_sleep_refused");
    }
    // `tamma_mcp_list_servers`, `tamma_mcp_list_tools`, and `tamma_mcp_call` require a
    // `TurnRegistry`-minted turn token that Brain steps do not inject.
    if matches!(action.id.as_str(), "mcp.servers.read" | "mcp.servers.call") {
        return unavailable("turn_registry_required");
    }
    // Actions that are unconditionally out of scope of a Brain run checkout, always raised to
    // `shell.opaque` / `git.push.shell`, or hard-refused by the secret-exfil network guard
    // (`NET_REFUSED`) can never pass `decision_is_bounded`.
    if matches!(
        action.id.as_str(),
        "fs.read.outside"
            | "fs.write.project_other"
            | "fs.delete.project_other"
            | "net.request.secret.known"
            | "code.upload.unlisted"
            | "net.download.run"
    ) {
        return unavailable("out_of_step_bounds");
    }
    // Shell-only git push actions are always raised to `git.push.shell` (101) unless routed
    // through `tamma_git_push` (which requires a thread `agent_token`).
    if matches!(
        action.id.as_str(),
        "git.push.default" | "git.push.force.own" | "git.tag.push"
    ) {
        return unavailable("always_human");
    }
    // Shell-matched actions whose `when` facts (`pr.author = "run"`, `env = "nonprod"`,
    // `registry = "private"`, `volume.owner = "project"`, `process.owner = "other"`,
    // `branch.pushed = false`, `worktree.dirty = false`, `path.scope = "run"` on 0-arg `git init`)
    // are not populated on shell calls by `ReadPolicy` fail `map.when_fact_failed` or are
    // shadowed by their worst-case sibling (`forge.pr.merge.others`, `forge.pr.approve.others`,
    // `deploy.production` 101, `pkg.publish.public` 101, `container.prune.global` 101, `shell.run`).
    if matches!(
        action.id.as_str(),
        "container.volume.delete.project"
            | "forge.pr.merge.default"
            | "forge.pr.review.approve"
            | "git.init"
            | "git.rebase"
            | "infra.apply"
            | "pkg.publish.private"
            | "process.kill.other"
            | "worktree.remove.clean"
    ) {
        return unavailable("unclassified_in_shell");
    }

    let mut tools = BTreeSet::new();
    let mut grants_read = false;
    let mut grants_write = false;
    let mut grants_shell = false;
    let mut has_agent_token_mcp_rule = false;
    let mut has_external_mcp_rule = false;

    for rule in &action.match_rules {
        if rule == "Read"
            || rule.starts_with("Read(")
            || rule == "tool(file_read)"
            || rule == "tool(search_code)"
        {
            grants_read = true;
            tools.insert("Read".to_owned());
            tools.insert("Grep".to_owned());
            tools.insert("Glob".to_owned());
        } else if rule == "Edit"
            || rule.starts_with("Edit(")
            || rule == "Write"
            || rule.starts_with("Write(")
        {
            grants_write = true;
            tools.insert("Edit".to_owned());
            tools.insert("Write".to_owned());
            tools.insert("MultiEdit".to_owned());
        } else if rule == "WebFetch" || rule.starts_with("WebFetch(") {
            tools.insert("WebFetch".to_owned());
        } else if rule == "WebSearch" {
            tools.insert("WebSearch".to_owned());
        } else if rule.starts_with("Bash(") {
            // `tamma-decide` Phase B (`matcher.rs`) only evaluates matrix `Bash(...)` rules for
            // `action.level >= 85`; lower-level shell actions must have an entry in the built-in
            // `CommandMap` (`command-map-v1.toml`) or they classify as `ACTION.MISSING` (101).
            if action.level >= 85 && rule != "Bash(*)" {
                grants_shell = true;
                tools.insert("Bash".to_owned());
            }
        } else if rule.starts_with("mcp__tamma__") {
            let mut matched_tokenless = false;
            for &tool in TOKENLESS_TAMMA_MCP_TOOLS {
                if tamma_mcp_glob_matches(rule, tool) {
                    tools.insert(tool.to_owned());
                    matched_tokenless = true;
                }
            }
            if !matched_tokenless {
                has_agent_token_mcp_rule = true;
            }
        } else if rule.starts_with("mcp(") {
            // Non-Tamma MCP calls currently classify as `mcp.unclassified` (101) and Brain turns
            // do not receive `TurnRegistry` proxy tokens, so external-MCP-only actions are
            // reported honestly as `no_tool_yet`.
            has_external_mcp_rule = true;
        }
    }

    let loads_confirmed_checks = action.id == "test.run";
    // `net.request.local.service` is matched by `matcher.rs` for loopback service calls;
    // `test.run` is matched for confirmed project checks; every other low-level shell action
    // requires an actual form in `CommandMap::builtin_ref()`.
    let special_shell_matched =
        matches!(action.id.as_str(), "test.run" | "net.request.local.service");
    if command_map_actions.contains(&action.id) || special_shell_matched {
        grants_shell = true;
        tools.insert("Bash".to_owned());
    }

    if tools.is_empty() {
        return unavailable(if has_agent_token_mcp_rule {
            "agent_token_required"
        } else if has_external_mcp_rule {
            "external_mcp_unclassified"
        } else {
            "no_executable_tool"
        });
    }

    // Every matrix shell action that is not strictly read-only (including code-executing actions
    // such as `shell.run.local`, `test.run`, `deps.add`, `deps.install`, `process.server`,
    // `container.run.host`, etc.) requires a managed worktree so it never runs in the person's
    // original checkout.
    let mutating_shell = grants_shell && !is_read_only;

    MatrixActionTools {
        action_id: action.id.clone(),
        underscore_name,
        aliases,
        support: ActionToolSupport::Supported,
        no_tool_reason: None,
        tools: tools.into_iter().collect(),
        grants_read,
        grants_write,
        grants_shell,
        mutating_shell,
        is_read_only,
        loads_confirmed_checks,
    }
}

fn index() -> &'static MatrixToolIndex {
    static INDEX: OnceLock<MatrixToolIndex> = OnceLock::new();
    INDEX.get_or_init(|| {
        let matrix = shipped_matrix();
        let command_map_actions = CommandMap::builtin_ref().action_ids();
        let mut entries: Vec<MatrixActionTools> = matrix
            .actions
            .iter()
            .map(|a| derive_action_tools(a, &command_map_actions))
            .collect();
        entries.sort_by(|a, b| a.action_id.cmp(&b.action_id));

        let mut by_name = HashMap::new();
        for (idx, entry) in entries.iter().enumerate() {
            for key in std::iter::once(entry.action_id.as_str())
                .chain(std::iter::once(entry.underscore_name.as_str()))
                .chain(entry.aliases.iter().map(String::as_str))
            {
                if let Some(prev) = by_name.insert(key.to_owned(), idx) {
                    assert_eq!(
                        prev, idx,
                        "matrix allowlist key collision for '{key}': '{}' vs '{}'",
                        entries[prev].action_id, entry.action_id
                    );
                }
            }
        }
        MatrixToolIndex { entries, by_name }
    })
}

/// Looks up a harness tool name in [`HARNESS_TOOLS`].
pub fn lookup_harness_tool(name: &str) -> Option<&'static HarnessToolSpec> {
    HARNESS_TOOLS.iter().find(|h| h.name == name)
}

/// Resolves a non-harness name against the shipped action matrix (dot form, underscore form, or
/// alias).
pub fn lookup_matrix_action(name: &str) -> Option<&'static MatrixActionTools> {
    let idx = index();
    idx.by_name.get(name).map(|&i| &idx.entries[i])
}

/// All matrix actions with their derived tool support, sorted by `action_id`.
pub fn all_matrix_action_tools() -> &'static [MatrixActionTools] {
    &index().entries
}

/// Resolves a Brain step's `allowed_tools` list into concrete harness/MCP tools and channel
/// scoping.
///
/// Fails closed on any unknown name (`ToolAllowlistError::UnknownTool`) or any known matrix
/// action that cannot execute in a Brain step on Desktop yet (`ToolAllowlistError::NoToolYet`).
pub fn resolve_step_tools(names: &[String]) -> Result<ResolvedStepTools, ToolAllowlistError> {
    let mut out = ResolvedStepTools::default();
    let push_tool = |tools: &mut Vec<String>, tool: &str| {
        if !tools.iter().any(|existing| existing == tool) {
            tools.push(tool.to_owned());
        }
    };

    for name in names {
        if let Some(harness) = lookup_harness_tool(name) {
            match harness.kind {
                HarnessToolKind::Read => {
                    out.harness_read = true;
                }
                HarnessToolKind::Write => {
                    out.harness_write = true;
                    out.write = true;
                }
                HarnessToolKind::Shell { tests, lint } => {
                    out.harness_shell = true;
                    out.tests |= tests;
                    out.lint |= lint;
                }
            }
            for tool in harness.tools {
                push_tool(&mut out.tools, tool);
            }
            continue;
        }

        let Some(action) = lookup_matrix_action(name) else {
            return Err(ToolAllowlistError::UnknownTool { name: name.clone() });
        };

        if action.support == ActionToolSupport::NoToolYet {
            return Err(ToolAllowlistError::NoToolYet {
                name: name.clone(),
                action_id: action.action_id.clone(),
            });
        }

        out.allowed_matrix_actions.insert(action.action_id.clone());
        out.write |= action.grants_write;
        out.matrix_shell |= action.grants_shell;
        out.mutating_matrix_shell |= action.mutating_shell;
        if !action.is_read_only {
            out.has_non_readonly_matrix_action = true;
        }
        if action.loads_confirmed_checks {
            out.tests = true;
            out.lint = true;
        }
        for tool in &action.tools {
            push_tool(&mut out.tools, tool);
        }
    }

    Ok(out)
}

/// Builds the machine-readable JSON document describing every accepted Brain `allowed_tools`
/// name and every action matrix entry (marking `"supported"` vs `"no_tool_yet"`).
pub fn allowed_tools_catalog() -> Value {
    let matrix = shipped_matrix();
    let entries = all_matrix_action_tools();

    let mut harness_sorted: Vec<&HarnessToolSpec> = HARNESS_TOOLS.iter().collect();
    harness_sorted.sort_by_key(|h| h.name);
    let harness_json: Vec<Value> = harness_sorted
        .iter()
        .map(|h| {
            json!({
                "name": h.name,
                "kind": h.kind.as_str(),
                "tools": h.tools,
            })
        })
        .collect();

    let mut accepted_names = BTreeSet::new();
    let mut no_tool_yet_names = BTreeSet::new();
    for h in &harness_sorted {
        accepted_names.insert(h.name.to_owned());
    }

    let matrix_json: Vec<Value> = entries
        .iter()
        .map(|e| {
            let bucket = match e.support {
                ActionToolSupport::Supported => &mut accepted_names,
                ActionToolSupport::NoToolYet => &mut no_tool_yet_names,
            };
            bucket.insert(e.action_id.clone());
            bucket.insert(e.underscore_name.clone());
            for a in &e.aliases {
                bucket.insert(a.clone());
            }
            let mut obj = BTreeMap::new();
            obj.insert("action_id", json!(e.action_id));
            obj.insert("aliases", json!(e.aliases));
            obj.insert("name", json!(e.underscore_name));
            if let Some(reason) = e.no_tool_reason {
                obj.insert("reason", json!(reason));
            }
            obj.insert("status", json!(e.support.as_str()));
            obj.insert("tools", json!(e.tools));
            Value::Object(obj.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
        })
        .collect();

    json!({
        "schema": BRAIN_ALLOWED_TOOLS_SCHEMA,
        "format": BRAIN_ALLOWED_TOOLS_FORMAT,
        "matrix_version": matrix.version,
        "harness_tools": harness_json,
        "matrix_actions": matrix_json,
        "accepted_names": accepted_names.into_iter().collect::<Vec<_>>(),
        "no_tool_yet_names": no_tool_yet_names.into_iter().collect::<Vec<_>>(),
    })
}

/// Canonical pretty-printed JSON text of [`allowed_tools_catalog`] (trailing newline).
pub fn allowed_tools_catalog_text() -> String {
    let mut out = serde_json::to_string_pretty(&allowed_tools_catalog())
        .expect("brain allowed tools catalog serializes");
    out.push('\n');
    out
}
