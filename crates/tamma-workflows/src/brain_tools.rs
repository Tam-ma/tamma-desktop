//! Generic Brain step `allowed_tools` resolution from the shipped action matrix and command map.
//!
//! A Brain step's `allowed_tools` list may mix:
//! - **Harness tool names** (`read`, `read_file`, `search`, `grep`, `glob`, `edit`, `edit_file`,
//!   `write`, `MultiEdit`, `bash`, `run_tests`, `run_lint`), which grant the corresponding
//!   harness channel unscoped (governed by the existing bounds and approval rules).
//! - **Action matrix keys** (`tracker_read`, `forge_read`, `fs_write_ci`, `web_fetch`, ...),
//!   resolved generically from [`tamma_decide::matrix::shipped_matrix`] (canonical IDs and
//!   aliases, in dot form or dot-to-underscore form). Each resolved matrix action grants only
//!   the executable tools capable of performing that action (read, edit, shell, web, Tamma MCP,
//!   or Tamma's MCP proxy) and records the canonical `action_id` so runtime approvals scope
//!   calls on those channels to the listed actions only.
//!
//! Any unknown name refuses the turn and names the unrecognized entry. Any known matrix action
//! that no executable tool on Desktop can perform yet is reported clearly (`NoToolYet`), never
//! silently skipped.
//!
//! [`allowed_tools_catalog_text`] publishes the machine-readable JSON list
//! (`crates/tamma-workflows/flows/brain-allowed-tools.v1.json`) generated directly from this
//! resolver so `Tam-ma/flows` CI checks every flow against the exact runtime rules.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::sync::OnceLock;

use serde_json::{json, Value};
use tamma_decide::matrix::{shipped_matrix, CommandMap, MatrixAction, MatrixFlag};

/// Schema identifier for the published machine-readable allowlist catalog.
pub const BRAIN_ALLOWED_TOOLS_SCHEMA: &str = "tamma.brain-allowed-tools.v1";
/// Catalog format version.
pub const BRAIN_ALLOWED_TOOLS_FORMAT: u32 = 1;
/// Checked-in file name inside `crates/tamma-workflows/flows/`.
pub const BRAIN_ALLOWED_TOOLS_FILE: &str = "brain-allowed-tools.v1.json";

/// Tamma MCP server tools that proxy user-added external MCP servers.
pub const MCP_PROXY_TOOLS: &[&str] = &[
    "mcp__tamma__tamma_mcp_list_servers",
    "mcp__tamma__tamma_mcp_list_tools",
    "mcp__tamma__tamma_mcp_call",
    "mcp__*",
];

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

/// Whether a matrix action has an executable tool on Desktop today.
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
    pub tools: Vec<String>,
    pub grants_read: bool,
    pub grants_write: bool,
    pub grants_shell: bool,
    pub mutating_shell: bool,
    pub loads_confirmed_checks: bool,
    pub grants_mcp_proxy: bool,
}

/// Why a Brain step's `allowed_tools` list was refused before starting a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolAllowlistError {
    /// Entry is neither a harness tool name nor a known action matrix key/alias.
    UnknownTool { name: String },
    /// Entry resolves to a real action matrix key, but no executable tool on Desktop can
    /// perform it yet.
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
    /// Step requests write capability (either harness write or a matrix action with `Edit`/`Write`).
    pub write: bool,
    /// Step requests shell capability via a matrix action (does not require confirmed checks or
    /// the `tool:test_run` gate on its own).
    pub matrix_shell: bool,
    /// True when any matrix-scoped shell action carries `Mutating` or `Destructive` flags (needs
    /// a managed worktree).
    pub mutating_matrix_shell: bool,
    /// Load confirmed `test_command` / `lint_command` into `ReadPolicy::commands` so the matcher
    /// can classify them as `test.run`.
    pub tests: bool,
    pub lint: bool,
    /// Canonical matrix `action_id`s explicitly listed by the step (in matrix-key form).
    pub allowed_matrix_actions: BTreeSet<String>,
    /// True when at least one listed matrix action uses external MCP proxy (`mcp(...)`).
    pub allows_mcp_proxy: bool,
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
}

struct MatrixToolIndex {
    /// All matrix actions sorted by canonical `action_id`.
    entries: Vec<MatrixActionTools>,
    /// Lookup from normalized name (dot-form, underscore-form, aliases) -> index in `entries`.
    by_name: HashMap<String, usize>,
}

fn derive_action_tools(
    action: &MatrixAction,
    command_map_actions: &BTreeSet<String>,
) -> MatrixActionTools {
    let mut tools = BTreeSet::new();
    let mut grants_read = false;
    let mut grants_write = false;
    let mut grants_shell = false;
    let mut grants_mcp_proxy = false;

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
            grants_shell = true;
            tools.insert("Bash".to_owned());
        } else if rule.starts_with("mcp__tamma__") {
            tools.insert(rule.clone());
        } else if rule.starts_with("mcp(") {
            grants_mcp_proxy = true;
            for proxy_tool in MCP_PROXY_TOOLS {
                tools.insert((*proxy_tool).to_owned());
            }
        }
    }

    let loads_confirmed_checks = action.id == "test.run";
    if action.command_map || command_map_actions.contains(&action.id) || loads_confirmed_checks {
        grants_shell = true;
        tools.insert("Bash".to_owned());
    }

    let mutating_shell = grants_shell
        && action
            .traits
            .flags
            .iter()
            .any(|f| matches!(f, MatrixFlag::Mutating | MatrixFlag::Destructive));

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

    let support = if tools.is_empty() {
        ActionToolSupport::NoToolYet
    } else {
        ActionToolSupport::Supported
    };

    MatrixActionTools {
        action_id: action.id.clone(),
        underscore_name,
        aliases: alias_set.into_iter().collect(),
        support,
        tools: tools.into_iter().collect(),
        grants_read,
        grants_write,
        grants_shell,
        mutating_shell,
        loads_confirmed_checks,
        grants_mcp_proxy,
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
                    debug_assert_eq!(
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
/// action that has no executable tool on Desktop yet (`ToolAllowlistError::NoToolYet`).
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
        out.allows_mcp_proxy |= action.grants_mcp_proxy;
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
            match e.support {
                ActionToolSupport::Supported => {
                    accepted_names.insert(e.action_id.clone());
                    accepted_names.insert(e.underscore_name.clone());
                    for a in &e.aliases {
                        accepted_names.insert(a.clone());
                    }
                }
                ActionToolSupport::NoToolYet => {
                    no_tool_yet_names.insert(e.underscore_name.clone());
                }
            }
            let mut obj = BTreeMap::new();
            obj.insert("action_id", json!(e.action_id));
            obj.insert("aliases", json!(e.aliases));
            obj.insert("name", json!(e.underscore_name));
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
