//! Shared tool-allowlist enforcement across every driver.
//!
//! Each harness names its tools its own way (`Claude`, `Codex`, `OpenCode`, `Pi`, `Acp`).
//! [`classify`] maps any [`ApprovalRequest`] into a normalized [`ToolCategory`], and [`decide`]
//! checks it against the turn's [`TurnRequest::allowed_tools`](crate::driver::TurnRequest::allowed_tools)
//! **before execution** through the harness's own approval/permission channel:
//!
//! - Allowed calls proceed to `exec.decide(req)` as usual.
//! - Out-of-allowlist calls are held and handed to `exec.decide_outside_allowlist(req, &violation)`:
//!   an orchestrator-backed handler (e.g. Brain steps) decides by rules (< 100 ms, no model call)
//!   to allow, deny, or escalate to the person; any handler that does not override it fails closed
//!   with a clear denial reason so the model can carry on.

use std::path::Path;

use crate::driver::{ApprovalDecision, ApprovalRequest, TurnExecutionContext};
use crate::tool_actions::{codex_mcp_call, opencode_tamma_tool, ToolSet};

/// Normalized tool category used to match harness approval requests against a step's
/// `allowed_tools` allowlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolCategory {
    /// File read, directory listing, LSP inspection.
    Read,
    /// Content search (`Grep`, `grep`, `search`).
    Grep,
    /// File-name pattern search (`Glob`, `glob`, `find`).
    Glob,
    /// Generic search (ACP `search`, which covers both grep and glob).
    Search,
    /// File creation, modification, deletion, or rename (`Edit`, `Write`, `apply_patch`, …).
    Write,
    /// Shell / command execution (`Bash`, `shell`, `execute`, …).
    Shell,
    /// Network fetch (`WebFetch`, `webfetch`, ACP `fetch`).
    WebFetch,
    /// Web search (`WebSearch`, `websearch`, `codesearch`).
    WebSearch,
    /// MCP server tool call (`mcp__<server>__<tool>` / `mcp:<server>/<tool>`).
    Mcp { server: String, tool: String },
    /// Any other or unknown tool (permissions escalation, skills, sub-agents, mode switches, …).
    Other,
}

impl ToolCategory {
    /// Short, stable category label safe to include in denial messages and audit events.
    pub fn as_str(&self) -> &'static str {
        match self {
            ToolCategory::Read => "read",
            ToolCategory::Grep => "grep",
            ToolCategory::Glob => "glob",
            ToolCategory::Search => "search",
            ToolCategory::Write => "write",
            ToolCategory::Shell => "shell",
            ToolCategory::WebFetch => "web_fetch",
            ToolCategory::WebSearch => "web_search",
            ToolCategory::Mcp { .. } => "mcp",
            ToolCategory::Other => "other",
        }
    }
}

/// Details of a tool call that fell outside a turn's `allowed_tools` allowlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowlistViolation {
    /// Safe tool name (for ACP, only the protocol kind is kept if the title could hold untrusted
    /// arguments; otherwise the harness tool name).
    pub tool_name: String,
    pub category: ToolCategory,
    pub allowed_tools: Vec<String>,
}

impl AllowlistViolation {
    /// Clear, actionable denial reason sent back to the model so it can carry on without retrying.
    pub fn denial_message(&self) -> String {
        if self.allowed_tools.is_empty() {
            format!(
                "Tool '{}' (category: {}) is not permitted: this step allows no tools. \
                 Continue without calling tools.",
                self.tool_name,
                self.category.as_str(),
            )
        } else {
            format!(
                "Tool '{}' (category: {}) is not in this step's allowed tools [{}]. \
                 Continue without using it.",
                self.tool_name,
                self.category.as_str(),
                self.allowed_tools.join(", "),
            )
        }
    }
}

/// Whether `allowed_tools` permits any file-writing tool (`edit`, `write`, `apply_patch`, …).
pub fn allows_write(allowed_tools: &[String]) -> bool {
    allowed_tools.iter().any(|t| {
        matches!(
            t.as_str(),
            "edit" | "Edit" | "edit_file" | "write" | "Write" | "MultiEdit" | "apply_patch"
        )
    })
}

/// Whether `allowed_tools` permits any shell/command execution tool (`bash`, `shell`,
/// `run_tests`, `run_lint`, …).
pub fn allows_shell(allowed_tools: &[String]) -> bool {
    allowed_tools.iter().any(|t| {
        matches!(
            t.as_str(),
            "bash" | "Bash" | "shell" | "execute" | "run" | "run_tests" | "run_lint"
        )
    })
}

/// Whether `allowed_tools` permits any read/search tool (`read`, `grep`, `glob`, `search`, …).
pub fn allows_read(allowed_tools: &[String]) -> bool {
    allowed_tools.iter().any(|t| {
        matches!(
            t.as_str(),
            "read" | "Read" | "read_file" | "grep" | "Grep" | "search" | "glob" | "Glob"
        )
    })
}

/// Whether `allowed_tools` permits the full read/search set (`read` AND `grep` AND `glob`, or
/// Lite's `read_file` + `search`).
///
/// Codex app-server executes built-in safe read/search shell commands (`cat`, `rg`, `find`, `ls`,
/// …) without sending an approval RPC even under `approvalPolicy = "untrusted"`. Therefore Codex
/// can only enforce allowlists that permit the full read/grep/glob set; narrower allowlists such
/// as `["Glob"]`, `["Grep"]`, `["Read"]` alone, or `[]` must exclude Codex (fail closed).
pub fn allows_full_read_set(allowed_tools: &[String]) -> bool {
    let has_read = allowed_tools
        .iter()
        .any(|t| matches!(t.as_str(), "read" | "Read" | "read_file"));
    let has_grep = allowed_tools
        .iter()
        .any(|t| matches!(t.as_str(), "grep" | "Grep" | "search"));
    let has_glob = allowed_tools
        .iter()
        .any(|t| matches!(t.as_str(), "glob" | "Glob" | "search" | "find"));
    has_read && has_grep && has_glob
}

/// Whether `allowed_tools` permits neither writes nor shell execution (`plan`, `review`, etc.).
///
/// Drivers enable native read-only / plan modes (Codex `sandbox: "read-only"`, ACP
/// `session/set_mode` to `plan` / `read-only`) ONLY when this returns `true`. Steps that
/// allow shell execution without writes (`readRun`, e.g. running tests) must stay in the
/// normal workspace sandbox / default approval mode so test runners can write build caches
/// while the Desktop pre-execution gate blocks disallowed edits.
pub fn is_strictly_read_only(allowed_tools: &[String]) -> bool {
    !allows_write(allowed_tools) && !allows_shell(allowed_tools)
}

/// Maps `req` to its [`ToolCategory`], optionally using `cwd` to recognize pure read-only
/// inspection commands on Codex (which has no separate `Read` tool and reads through `shell`).
pub fn classify(req: &ApprovalRequest, cwd: Option<&Path>) -> ToolCategory {
    let base = classify_by_tool(req.tool_set, &req.tool_name, &req.input);
    if base == ToolCategory::Shell
        && req.tool_set == Some(ToolSet::Codex)
        && req.tool_name == "shell"
        && is_pure_read_codex_shell(req, cwd)
    {
        return ToolCategory::Read;
    }
    base
}

fn parse_mcp_double_underscore(name: &str) -> Option<(String, String)> {
    let rest = name.strip_prefix("mcp__")?;
    let (server, tool) = rest.split_once("__")?;
    if server.is_empty() || tool.is_empty() {
        return None;
    }
    Some((server.to_owned(), tool.to_owned()))
}

fn classify_by_tool(set: Option<ToolSet>, name: &str, input: &serde_json::Value) -> ToolCategory {
    match set {
        Some(ToolSet::Claude) => {
            if let Some((server, tool)) = parse_mcp_double_underscore(name) {
                return ToolCategory::Mcp { server, tool };
            }
            match name {
                "Read" | "LS" | "NotebookRead" | "LSP" | "BashOutput" | "TaskOutput" => {
                    ToolCategory::Read
                }
                "Grep" => ToolCategory::Grep,
                "Glob" => ToolCategory::Glob,
                "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => ToolCategory::Write,
                "Bash" | "Monitor" => ToolCategory::Shell,
                "WebFetch" => ToolCategory::WebFetch,
                "WebSearch" => ToolCategory::WebSearch,
                "ListMcpResourcesTool" | "ReadMcpResourceTool" => {
                    let server = input
                        .get("server")
                        .and_then(|v| v.as_str())
                        .unwrap_or("*")
                        .to_owned();
                    ToolCategory::Mcp {
                        server,
                        tool: name.to_owned(),
                    }
                }
                _ => ToolCategory::Other,
            }
        }
        Some(ToolSet::Codex) => {
            if let Some((server, tool)) = codex_mcp_call(name) {
                return ToolCategory::Mcp {
                    server: server.to_owned(),
                    tool: tool.to_owned(),
                };
            }
            match name {
                "shell" => ToolCategory::Shell,
                "apply_patch" => ToolCategory::Write,
                _ => ToolCategory::Other,
            }
        }
        Some(ToolSet::OpenCode) => {
            if let Some(tool) = opencode_tamma_tool(name) {
                return ToolCategory::Mcp {
                    server: "tamma".to_owned(),
                    tool: tool.to_owned(),
                };
            }
            match name {
                "read" | "list" | "lsp" => ToolCategory::Read,
                "grep" => ToolCategory::Grep,
                "glob" => ToolCategory::Glob,
                "edit" => ToolCategory::Write,
                "bash" => ToolCategory::Shell,
                "webfetch" => ToolCategory::WebFetch,
                "websearch" | "codesearch" => ToolCategory::WebSearch,
                "doom_loop" => {
                    let inner = input
                        .pointer("/metadata/tool")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();
                    if inner.is_empty() || inner == "doom_loop" {
                        ToolCategory::Other
                    } else {
                        let inner_input = input
                            .pointer("/metadata/input")
                            .unwrap_or(&serde_json::Value::Null);
                        classify_by_tool(Some(ToolSet::OpenCode), inner, inner_input)
                    }
                }
                _ => ToolCategory::Other,
            }
        }
        Some(ToolSet::Pi) => {
            if let Some((server, tool)) = parse_mcp_double_underscore(name) {
                return ToolCategory::Mcp { server, tool };
            }
            match name {
                "read" | "ls" => ToolCategory::Read,
                "grep" => ToolCategory::Grep,
                "find" => ToolCategory::Glob,
                "edit" | "write" => ToolCategory::Write,
                "bash" => ToolCategory::Shell,
                _ => ToolCategory::Other,
            }
        }
        Some(ToolSet::Acp) => {
            let kind = name.split_once(": ").map_or(name, |(k, _)| k);
            match kind {
                "read" => ToolCategory::Read,
                "search" => ToolCategory::Search,
                "edit" | "delete" | "move" => ToolCategory::Write,
                "execute" => ToolCategory::Shell,
                "fetch" => ToolCategory::WebFetch,
                _ => ToolCategory::Other,
            }
        }
        None => {
            if let Some((server, tool)) = parse_mcp_double_underscore(name) {
                return ToolCategory::Mcp { server, tool };
            }
            if let Some((server, tool)) = codex_mcp_call(name) {
                return ToolCategory::Mcp {
                    server: server.to_owned(),
                    tool: tool.to_owned(),
                };
            }
            match name {
                "Read" | "read" | "read_file" | "LS" | "ls" | "list" | "NotebookRead" | "LSP"
                | "lsp" => ToolCategory::Read,
                "Grep" | "grep" | "search" => ToolCategory::Grep,
                "Glob" | "glob" | "find" => ToolCategory::Glob,
                "Edit" | "edit" | "edit_file" | "Write" | "write" | "MultiEdit" | "apply_patch"
                | "NotebookEdit" => ToolCategory::Write,
                "Bash" | "bash" | "shell" | "run" | "execute" | "run_tests" | "run_lint" => {
                    ToolCategory::Shell
                }
                "WebFetch" | "web_fetch" | "webfetch" | "fetch" => ToolCategory::WebFetch,
                "WebSearch" | "web_search" | "websearch" | "codesearch" => ToolCategory::WebSearch,
                _ => ToolCategory::Other,
            }
        }
    }
}

/// Target for the rules decision from allowlist gate entry (owner rule: <= 0.1 s). It bounds
/// classification (walks, checkout checks) and is measured on every held call; it never turns
/// an automatic allow into an ask or a denial.
pub const GATE_BUDGET: std::time::Duration = std::time::Duration::from_millis(100);

/// Maximum recursive-walk budget allowed on a single allowlist gate pass so classification,
/// matcher walks, git checks, and audit persistence complete within [`GATE_BUDGET`] even on
/// slower Windows filesystems.
pub const GATE_WALK_CAP: std::time::Duration = std::time::Duration::from_millis(15);

/// Shared timing and pre-classification state threaded from [`decide`] entry into the approval
/// handler so classification runs at most once under the single 100 ms rules target.
#[derive(Debug, Clone)]
pub struct AllowlistGateContext {
    pub started_at: std::time::Instant,
    pub deadline: std::time::Instant,
    pub preclassified: Option<crate::approvals::Classified>,
}

impl AllowlistGateContext {
    /// Captures the gate entry timestamp and 100 ms end-to-end deadline.
    pub fn start() -> Self {
        let started_at = std::time::Instant::now();
        Self {
            started_at,
            deadline: started_at + GATE_BUDGET,
            preclassified: None,
        }
    }

    /// Absolute walk deadline derived from [`Self::deadline`] (reserving 65 ms headroom for
    /// git checks, rules evaluation, and SQLite audit commit).
    pub fn walk_deadline(&self) -> std::time::Instant {
        self.deadline
            .checked_sub(std::time::Duration::from_millis(65))
            .unwrap_or(self.started_at)
    }

    /// Remaining recursive-walk budget under [`Self::deadline`], leaving headroom for rules
    /// evaluation and SQLite audit commit.
    pub fn remaining_walk_cap(&self) -> std::time::Duration {
        self.walk_deadline()
            .saturating_duration_since(std::time::Instant::now())
            .min(GATE_WALK_CAP)
            .max(std::time::Duration::from_millis(1))
    }
}

/// True only when an already-classified request consists strictly of bounded in-workspace
/// read-only inspection actions (`fs.read` / `git.read`).
pub(crate) fn is_pure_read_from_classified(classified: &crate::approvals::Classified) -> bool {
    let mut saw_any = false;
    for entry in classified.request.action.all_entries() {
        saw_any = true;
        if entry.refused
            || entry.force_human
            || entry.out_of_scope
            || entry.level.is_none()
            || entry.is_always_human()
            || !matches!(entry.action_id.as_str(), "fs.read" | "git.read")
        {
            return false;
        }
    }
    saw_any
}

/// True only when a Codex `shell` request is strictly an in-workspace read-only inspection
/// command (`fs.read` / `git.read`), with no writes, deletes, arbitrary execution, secret reads,
/// or out-of-workspace paths. Fails closed when `cwd` is absent.
fn is_pure_read_codex_shell(req: &ApprovalRequest, cwd: Option<&Path>) -> bool {
    let Some(root) = cwd else {
        return false;
    };
    let policy = crate::approvals::ReadPolicy {
        worktree_edits: false,
        walk_cap: Some(GATE_WALK_CAP),
        ..Default::default()
    };
    let classified = policy.classify("", "", Some(root), req);
    is_pure_read_from_classified(&classified)
}

/// Whether `allowed_tools` permits a tool call with `raw_tool_name` and normalized `category`.
pub fn permits(allowed_tools: &[String], raw_tool_name: &str, category: &ToolCategory) -> bool {
    if allowed_tools.is_empty() {
        return false;
    }
    // Exact name match always succeeds (e.g. an explicit MCP tool or harness tool name).
    if allowed_tools.iter().any(|t| t == raw_tool_name) {
        return true;
    }
    match category {
        ToolCategory::Read => allowed_tools.iter().any(|t| {
            matches!(
                t.as_str(),
                "read" | "Read" | "read_file" | "ls" | "LS" | "list"
            )
        }),
        ToolCategory::Grep => allowed_tools
            .iter()
            .any(|t| matches!(t.as_str(), "grep" | "Grep" | "search")),
        ToolCategory::Glob => allowed_tools
            .iter()
            .any(|t| matches!(t.as_str(), "glob" | "Glob" | "find")),
        ToolCategory::Search => allowed_tools.iter().any(|t| {
            matches!(
                t.as_str(),
                "grep" | "Grep" | "glob" | "Glob" | "search" | "find"
            )
        }),
        ToolCategory::Write => allows_write(allowed_tools),
        ToolCategory::Shell => allowed_tools.iter().any(|t| {
            matches!(
                t.as_str(),
                "bash" | "Bash" | "shell" | "run" | "execute" | "run_tests" | "run_lint"
            )
        }),
        ToolCategory::WebFetch => allowed_tools
            .iter()
            .any(|t| matches!(t.as_str(), "webfetch" | "WebFetch" | "web_fetch" | "fetch")),
        ToolCategory::WebSearch => allowed_tools.iter().any(|t| {
            matches!(
                t.as_str(),
                "websearch" | "WebSearch" | "web_search" | "codesearch"
            )
        }),
        ToolCategory::Mcp { server, tool } => {
            let claude_exact = format!("mcp__{server}__{tool}");
            let claude_wild = format!("mcp__{server}__*");
            let codex_exact = format!("mcp:{server}/{tool}");
            let codex_wild = format!("mcp:{server}/*");
            allowed_tools.iter().any(|t| {
                t == "mcp"
                    || t == "mcp__*"
                    || t == &claude_exact
                    || t == &claude_wild
                    || t == &codex_exact
                    || t == &codex_wild
            })
        }
        ToolCategory::Other => false,
    }
}

/// Whether `allowed` lets `req` through. Claude's tools match by exact name only: a category
/// would widen the allowlist silently (`Edit` would let `Write`, `MultiEdit` and `NotebookEdit`
/// through; `Read` would let `LS` and `BashOutput` through). An alias a step needs must be
/// listed itself. Other harnesses name tools their own way and match by category.
fn permitted(allowed: &[String], req: &ApprovalRequest, category: &ToolCategory) -> bool {
    if req.tool_set == Some(ToolSet::Claude) {
        return allowed.iter().any(|t| t == &req.tool_name);
    }
    permits(allowed, &req.tool_name, category)
}

/// Safe tool display name for violation notices and audit records (strips ACP free-text titles).
pub(crate) fn safe_tool_label(req: &ApprovalRequest) -> String {
    if req.tool_set == Some(ToolSet::Acp) {
        req.tool_name
            .split_once(": ")
            .map_or(req.tool_name.as_str(), |(k, _)| k)
            .to_owned()
    } else {
        req.tool_name.clone()
    }
}

/// Shared pre-execution allowlist gate called by every driver's approval handler.
///
/// Captures one 100 ms rules target at gate entry, classifies at most once under the
/// live policy (when attached), and threads both the remaining budget and the cached
/// classification into the approval handler so no redundant filesystem walks occur.
///
/// - When `allowed_tools` is `None`, delegates to `exec.decide(req)`.
/// - When `allowed_tools` permits `req`, delegates to `exec.decide_with_gate_ctx(req, &gate_ctx)`.
/// - When `req` is outside `allowed_tools`, holds the call and delegates to
///   `exec.decide_outside_allowlist_with_gate_ctx(req, &violation, &gate_ctx)` (which asks the
///   orchestrator rules engine when attached, or fails closed with a clear denial reason otherwise).
pub fn decide(
    exec: &TurnExecutionContext,
    allowed_tools: Option<&[String]>,
    cwd: Option<&Path>,
    req: &ApprovalRequest,
) -> ApprovalDecision {
    let Some(allowed) = allowed_tools else {
        return exec.decide(req);
    };
    let gate_ctx = AllowlistGateContext::start();
    let base = classify_by_tool(req.tool_set, &req.tool_name, &req.input);
    if permitted(allowed, req, &base) {
        return exec.decide_with_gate_ctx(req, &gate_ctx);
    }
    if base == ToolCategory::Shell
        && req.tool_set == Some(ToolSet::Codex)
        && req.tool_name == "shell"
        && permits(allowed, &req.tool_name, &ToolCategory::Read)
    {
        // Run live policy read + single-pass classification + decision ALL inside ONE bounded
        // worker hand-off so synchronous policy reads can NEVER escape `exec.approval_timeout`.
        return exec.decide_codex_shell_allowlist(req, allowed, cwd, &gate_ctx);
    }
    let violation = AllowlistViolation {
        tool_name: safe_tool_label(req),
        category: base,
        allowed_tools: allowed.to_vec(),
    };
    exec.decide_outside_allowlist_with_gate_ctx(req, &violation, &gate_ctx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn req(set: Option<ToolSet>, name: &str, input: serde_json::Value) -> ApprovalRequest {
        ApprovalRequest {
            request_id: "r1".into(),
            tool_name: name.into(),
            input,
            tool_use_id: None,
            suggestions: None,
            tool_set: set,
        }
    }

    #[test]
    fn claude_tools_match_by_exact_name_and_never_widen() {
        let claude = |name: &str| req(Some(ToolSet::Claude), name, json!({}));
        let check = |allowed: &[&str], name: &str| {
            let allowed: Vec<String> = allowed.iter().map(|t| (*t).to_owned()).collect();
            let r = claude(name);
            let cat = classify_by_tool(r.tool_set, &r.tool_name, &r.input);
            permitted(&allowed, &r, &cat)
        };
        assert!(check(&["Edit"], "Edit"));
        for widened in ["Write", "MultiEdit", "NotebookEdit"] {
            assert!(!check(&["Edit"], widened), "Edit must not allow {widened}");
        }
        assert!(check(&["Read"], "Read"));
        for widened in ["LS", "BashOutput", "NotebookRead"] {
            assert!(!check(&["Read"], widened), "Read must not allow {widened}");
        }
        assert!(
            !check(&["read"], "Read"),
            "a lower-case alias is not Claude's tool name"
        );
        assert!(
            check(&["Read", "LS"], "LS"),
            "an alias listed explicitly is allowed"
        );
        // Other harnesses keep their category match.
        let codex = req(Some(ToolSet::Codex), "apply_patch", json!({}));
        let cat = classify_by_tool(codex.tool_set, &codex.tool_name, &codex.input);
        assert!(permitted(&["edit".to_owned()], &codex, &cat));
    }

    #[test]
    fn maps_every_harness_write_and_shell_to_categories() {
        let read_only = vec!["read".into(), "grep".into(), "glob".into()];
        let cases = [
            (Some(ToolSet::Claude), "Edit", ToolCategory::Write, false),
            (Some(ToolSet::Claude), "Write", ToolCategory::Write, false),
            (Some(ToolSet::Claude), "Bash", ToolCategory::Shell, false),
            (Some(ToolSet::Claude), "Read", ToolCategory::Read, true),
            (Some(ToolSet::Claude), "Grep", ToolCategory::Grep, true),
            (Some(ToolSet::Claude), "Glob", ToolCategory::Glob, true),
            (
                Some(ToolSet::Codex),
                "apply_patch",
                ToolCategory::Write,
                false,
            ),
            (Some(ToolSet::Codex), "shell", ToolCategory::Shell, false),
            (
                Some(ToolSet::Acp),
                "edit: src/lib.rs",
                ToolCategory::Write,
                false,
            ),
            (
                Some(ToolSet::Acp),
                "delete: src/lib.rs",
                ToolCategory::Write,
                false,
            ),
            (
                Some(ToolSet::Acp),
                "execute: rm -rf .",
                ToolCategory::Shell,
                false,
            ),
            (
                Some(ToolSet::Acp),
                "read: src/lib.rs",
                ToolCategory::Read,
                true,
            ),
            (
                Some(ToolSet::Acp),
                "search: pattern",
                ToolCategory::Search,
                true,
            ),
            (Some(ToolSet::OpenCode), "edit", ToolCategory::Write, false),
            (Some(ToolSet::OpenCode), "bash", ToolCategory::Shell, false),
            (Some(ToolSet::OpenCode), "read", ToolCategory::Read, true),
            (Some(ToolSet::OpenCode), "grep", ToolCategory::Grep, true),
            (Some(ToolSet::OpenCode), "glob", ToolCategory::Glob, true),
            (Some(ToolSet::Pi), "edit", ToolCategory::Write, false),
            (Some(ToolSet::Pi), "write", ToolCategory::Write, false),
            (Some(ToolSet::Pi), "bash", ToolCategory::Shell, false),
            (Some(ToolSet::Pi), "read", ToolCategory::Read, true),
            (Some(ToolSet::Pi), "find", ToolCategory::Glob, true),
        ];
        for (set, name, expected_cat, expected_ok) in cases {
            let r = req(set, name, json!({}));
            let cat = classify(&r, None);
            assert_eq!(cat, expected_cat, "{set:?} {name}");
            assert_eq!(
                permits(&read_only, name, &cat),
                expected_ok,
                "{set:?} {name}"
            );
        }
    }

    #[test]
    fn codex_pure_read_shell_maps_to_read_while_writes_and_exec_stay_shell() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("README.md");
        std::fs::write(&file, "hello").unwrap();
        let read_only = vec!["read".into(), "grep".into(), "glob".into()];

        let cat = req(
            Some(ToolSet::Codex),
            "shell",
            json!({"command": "cat README.md"}),
        );
        let cat_kind = classify(&cat, Some(tmp.path()));
        // On Windows Codex runs `shell` lines in PowerShell, whose quoting, aliases and
        // redirection the POSIX classifier cannot read (`approvals::posix_shell`), so no line is
        // ever proven a pure read there: it stays `Shell` and a read-only step declines it.
        if cfg!(windows) {
            assert_eq!(cat_kind, ToolCategory::Shell);
            assert!(!permits(&read_only, "shell", &cat_kind));
        } else {
            assert_eq!(cat_kind, ToolCategory::Read);
            assert!(permits(&read_only, "shell", &cat_kind));
        }
        // Empty allowlist still blocks even pure reads.
        assert!(!permits(&[], "shell", &cat_kind));

        for disallowed in [
            "echo hacked > README.md",
            "rm README.md",
            "npm test",
            "curl https://example.com",
            "cat /etc/passwd",
        ] {
            let r = req(
                Some(ToolSet::Codex),
                "shell",
                json!({"command": disallowed}),
            );
            let k = classify(&r, Some(tmp.path()));
            assert_eq!(k, ToolCategory::Shell, "should be shell: {disallowed}");
            assert!(
                !permits(&read_only, "shell", &k),
                "must not permit: {disallowed}"
            );
        }
    }

    #[test]
    fn mcp_matching_supports_exact_and_wildcard_entries() {
        let r = req(Some(ToolSet::Codex), "mcp:tamma/workflow.status", json!({}));
        let cat = classify(&r, None);
        assert_eq!(
            cat,
            ToolCategory::Mcp {
                server: "tamma".into(),
                tool: "workflow.status".into(),
            }
        );
        assert!(!permits(&["read".into()], &r.tool_name, &cat));
        assert!(permits(&["mcp".into()], &r.tool_name, &cat));
        assert!(permits(&["mcp__tamma__*".into()], &r.tool_name, &cat));
        assert!(permits(
            &["mcp__tamma__workflow.status".into()],
            &r.tool_name,
            &cat
        ));
    }
}
