//! Every tool a driver reports, mapped to the action the gate decides.
//!
//! The approval gate ([`crate::approvals::ReadPolicy::classify_decision`]) judges a small set
//! of request shapes: `Read`, `Grep`, `Glob`, `Edit`/`Write`/`MultiEdit`, `apply_patch`,
//! `Bash`/`shell`, `WebFetch`/`web_fetch`, `WebSearch`/`web_search` and MCP tools. Each
//! harness names its tools its own way (OpenCode's `bash`, Pi's `find`, Claude Code's `LS`,
//! an ACP agent's free-text title), so [`resolve`] turns any request into one of
//! those shapes, or into the one action a tool always is. Both the gate and anything that
//! reports the action a request is (its events) go through [`resolve`], so they agree.
//!
//! - A request names its harness's tool set ([`ToolSet`]), and a name is read only against
//!   that set: a name another harness uses means nothing here, so it asks. A request with no
//!   tool set is one of the gate's own shapes or nothing.
//! - A tool that reads, edits, searches, deletes, moves or runs a command keeps its own
//!   arguments: its path or command line is judged exactly as a native request's would be.
//!   A delete becomes `rm -r -- paths` (the recursive form, as a harness's delete may remove a
//!   folder) and a move `mv -- from to`, so the command map's per-path rules decide them.
//! - A request whose target it does not show (no path, no command) is [`Own::Unseen`]: it
//!   names the strictest action the tool could be and always asks.
//! - An ACP agent's tool is mapped by the protocol's tool kind, never by its title.
//! - Anything else is [`Own::Unknown`]: the gate asks, and the driver logs the tool's name
//!   (never its arguments) so the map can be extended.

use std::borrow::Cow;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tamma_decide::matrix::SHELL_OPAQUE;

use crate::driver::ApprovalRequest;

/// The harness whose tool names a request's `tool_name` is one of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolSet {
    /// Claude Code.
    Claude,
    /// Codex: the app server's approval requests.
    Codex,
    OpenCode,
    /// Pi: the tool a confirm dialog names (`Allow <tool>?`).
    Pi,
    /// Any Agent Client Protocol agent: `"<kind>: <title>"` ([`acp_tool_name`]).
    Acp,
}

/// What a request is, for the gate.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolAction<'a> {
    /// One of the gate's own request shapes: as the driver sent it, or rewritten from the
    /// tool's arguments.
    Request(Cow<'a, ApprovalRequest>),
    /// An action of the tool's own, which no path or command rule reads.
    Own(Own),
}

/// The action a tool is whatever request shape it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Own {
    /// A tool whose action never depends on its arguments.
    Fixed(&'static str),
    /// A tool whose target the request does not show: the strictest action it could be.
    /// Always asks.
    Unseen(&'static str),
    /// Not a tool of the request's harness. Always asks.
    Unknown,
}

/// The tool kinds of the Agent Client Protocol (`ToolKind` in its schema). An ACP agent's
/// tool is named `"<kind>: <title>"` (see [`acp_tool_name`]) and mapped by the kind.
pub const ACP_KINDS: &[&str] = &[
    "read",
    "edit",
    "delete",
    "move",
    "search",
    "execute",
    "think",
    "fetch",
    "switch_mode",
    "other",
];

/// The tool name Tamma gives an ACP tool call: its kind (`other` when the agent sends none
/// or one the protocol does not define), then its title. The gate reads only the kind; the
/// title is what a person sees.
pub fn acp_tool_name(kind: Option<&str>, title: Option<&str>) -> String {
    let kind = kind.filter(|k| ACP_KINDS.contains(k)).unwrap_or("other");
    match title.map(str::trim).filter(|t| !t.is_empty()) {
        Some(title) => format!("{kind}: {title}"),
        None => kind.to_owned(),
    }
}

/// The request shapes the gate judges directly.
fn native(name: &str) -> bool {
    matches!(
        name,
        "Read"
            | "Grep"
            | "Glob"
            | "Edit"
            | "Write"
            | "MultiEdit"
            | "apply_patch"
            | "Bash"
            | "shell"
            | "WebFetch"
            | "web_fetch"
            | "WebSearch"
            | "web_search"
    ) || tamma_decide::ToolKind::classify(name) == tamma_decide::ToolKind::ExternalTool
}

/// What a tool does, before its arguments are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// Already one of the gate's own request shapes.
    Native,
    Read,
    /// A content search (`Grep`): `path` plus an optional file filter.
    Grep,
    /// A file-name search (`Glob`): `path` plus a name pattern.
    Glob,
    /// A search that does not say which of the two it is (ACP's `search` kind).
    Search,
    /// List one folder.
    List,
    Edit,
    Delete,
    Move,
    /// A shell command; `true` when the harness runs it in a POSIX shell.
    Shell(bool),
    Fetch,
    WebSearch,
    /// Claude Code's MCP resource tools: a call on the server they name.
    McpResource,
    /// Claude Code's `EnterWorktree`: a worktree under the project, by name.
    Worktree,
    /// OpenCode's loop guard: it asks again about a call it already made.
    Repeat,
    /// A Codex MCP tool call, `mcp:<server>/<tool>`.
    CodexMcp,
    /// One of Tamma's own MCP tools, named the harness's way: judged as
    /// `mcp__tamma__<tool>`, the name the matrix reads.
    TammaMcp(&'static str),
    Fixed(&'static str),
    Unseen(&'static str),
}

/// The tools of Tamma's own MCP server (`tamma`), through which an agent reaches the MCP
/// servers the person added. Claude Code and Pi name them `mcp__tamma__<tool>`.
pub const TAMMA_MCP_TOOLS: &[&str] = &[
    "tamma_mcp_list_servers",
    "tamma_mcp_list_tools",
    "tamma_mcp_call",
];

/// The prefix OpenCode's name for Tamma's server starts with: the driver registers it per
/// thread as `tamma-mcp-<thread>` (see `opencode_mcp_config`).
const OPENCODE_TAMMA_SERVER: &str = "tamma-mcp-";

/// One of Tamma's own tools as OpenCode names an MCP tool, `<server>_<tool>`, on Tamma's
/// per-thread server `tamma-mcp-<thread>`. The thread part is the driver's slug (letters,
/// digits, `-` and `_`, at most 40). No other server's tool is one of Tamma's.
pub(crate) fn opencode_tamma_tool(name: &str) -> Option<&'static str> {
    let rest = name.strip_prefix(OPENCODE_TAMMA_SERVER)?;
    TAMMA_MCP_TOOLS.iter().copied().find(|tool| {
        rest.strip_suffix(tool)
            .and_then(|r| r.strip_suffix('_'))
            .is_some_and(|thread| {
                !thread.is_empty()
                    && thread.len() <= 40
                    && thread
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            })
    })
}

/// A Codex MCP tool call (`mcp:<server>/<tool>`), as Codex's tool items name it.
pub(crate) fn codex_mcp_call(name: &str) -> Option<(&str, &str)> {
    name.strip_prefix("mcp:")?.split_once('/')
}

/// The tool names `set` reports. A name outside them is no tool of that harness.
fn shape_in(set: Option<ToolSet>, name: &str) -> Option<Shape> {
    match set {
        None => native(name).then_some(Shape::Native),
        Some(ToolSet::Claude) => claude_shape(name),
        Some(ToolSet::Codex) => codex_shape(name),
        Some(ToolSet::OpenCode) => opencode_shape(name),
        Some(ToolSet::Pi) => pi_shape(name),
        Some(ToolSet::Acp) => acp_shape(name),
    }
}

fn claude_shape(name: &str) -> Option<Shape> {
    if name.starts_with("mcp__") {
        return Some(Shape::Native);
    }
    Some(match name {
        "Read" | "Grep" | "Glob" | "Edit" | "Write" | "MultiEdit" | "Bash" | "WebFetch"
        | "WebSearch" => Shape::Native,
        "LS" => Shape::List,
        "NotebookRead" | "LSP" => Shape::Read,
        "NotebookEdit" => Shape::Edit,
        "Monitor" => Shape::Shell(true),
        "Task" | "Agent" => Shape::Fixed("agent.delegate"),
        "TodoWrite" | "TaskCreate" | "TaskUpdate" | "TaskList" | "TaskGet" | "ToolSearch"
        | "ReportFindings" => Shape::Fixed("agent.analyze"),
        // Leaving plan mode is the person's approval of the plan.
        "ExitPlanMode" | "EnterPlanMode" => Shape::Fixed("agent.mode.switch"),
        // Only the person can answer: the approval reply carries no answers.
        "AskUserQuestion" => Shape::Fixed("agent.ask.person"),
        // A skill or custom command can run shell lines from its file as it loads, with no
        // approval and no hook, and its `allowed-tools` can allow later commands; Tamma never
        // sees the file, which the agent may have just written.
        "Skill" | "SlashCommand" => Shape::Unseen(SHELL_OPAQUE),
        "BashOutput" | "TaskOutput" => Shape::Fixed("fs.read"),
        "KillShell" | "KillBash" | "TaskStop" => Shape::Fixed("process.stop.own"),
        "ListMcpResourcesTool" | "ReadMcpResourceTool" => Shape::McpResource,
        "CronCreate" | "ScheduleWakeup" => Shape::Fixed("schedule.create"),
        "CronDelete" => Shape::Fixed("schedule.delete"),
        "CronList" | "ListAgents" => Shape::Fixed("data.read"),
        // What a remote agent goes on to do is never seen here, and is hard to undo.
        "RemoteTrigger" => Shape::Unseen("agent.dispatch.remote"),
        "EnterWorktree" => Shape::Worktree,
        "ExitWorktree" => Shape::Fixed("worktree.remove.dirty"),
        "SendMessage" => Shape::Fixed("thread.message"),
        _ => return None,
    })
}

fn codex_shape(name: &str) -> Option<Shape> {
    if codex_mcp_call(name).is_some() {
        return Some(Shape::CodexMcp);
    }
    Some(match name {
        "shell" | "apply_patch" => Shape::Native,
        "permissions" => Shape::Unseen(crate::approvals::SANDBOX_OFF_ACTION),
        _ => return None,
    })
}

fn opencode_shape(name: &str) -> Option<Shape> {
    if let Some(tool) = opencode_tamma_tool(name) {
        return Some(Shape::TammaMcp(tool));
    }
    Some(match name {
        "bash" => Shape::Shell(false),
        "read" | "lsp" => Shape::Read,
        "edit" => Shape::Edit,
        "glob" => Shape::Glob,
        "grep" => Shape::Grep,
        "list" => Shape::List,
        "task" => Shape::Fixed("agent.delegate"),
        "todowrite" | "todoread" => Shape::Fixed("agent.analyze"),
        "webfetch" => Shape::Fetch,
        "websearch" | "codesearch" => Shape::WebSearch,
        // Like Claude Code's `Skill`: what a skill's file runs is never seen.
        "skill" => Shape::Unseen(SHELL_OPAQUE),
        "external_directory" => Shape::Unseen("fs.write.outside"),
        "doom_loop" => Shape::Repeat,
        _ => return None,
    })
}

fn pi_shape(name: &str) -> Option<Shape> {
    // Tamma's Pi extension (`pi_mcp_bridge.mjs`) registers each MCP tool as
    // `mcp__<server>__<tool>`, Claude Code's form.
    if name.starts_with("mcp__") {
        return Some(Shape::Native);
    }
    Some(match name {
        "read" => Shape::Read,
        "bash" => Shape::Shell(false),
        "edit" | "write" => Shape::Edit,
        "grep" => Shape::Grep,
        "find" => Shape::Glob,
        "ls" => Shape::List,
        _ => return None,
    })
}

/// An ACP tool, by its kind. `other` says nothing about what the tool does.
fn acp_shape(name: &str) -> Option<Shape> {
    let kind = name.split_once(": ").map_or(name, |(kind, _title)| kind);
    Some(match kind {
        "read" => Shape::Read,
        "edit" => Shape::Edit,
        "delete" => Shape::Delete,
        "move" => Shape::Move,
        "search" => Shape::Search,
        "execute" => Shape::Shell(false),
        "think" => Shape::Fixed("agent.analyze"),
        "fetch" => Shape::Fetch,
        // A mode can widen what the agent does without asking.
        "switch_mode" => Shape::Fixed("agent.mode.switch"),
        _ => return None,
    })
}

/// What `req` is, for the gate and for anything that reports its action.
pub fn resolve(req: &ApprovalRequest) -> ToolAction<'_> {
    match shape_in(req.tool_set, &req.tool_name) {
        Some(shape) => rewrite(req, shape),
        None => ToolAction::Own(Own::Unknown),
    }
}

/// The gate's own request shape for `req`, or `req` itself when it has none (a fixed,
/// unseen or unknown tool, which no path or command rule reads).
pub fn canonical(req: &ApprovalRequest) -> Cow<'_, ApprovalRequest> {
    match resolve(req) {
        ToolAction::Request(r) => r,
        ToolAction::Own(_) => Cow::Borrowed(req),
    }
}

/// Logs a request no action mapping covers: the driver and the tool's name, never its
/// arguments (an ACP title can hold them, so only the kind is logged for ACP).
pub fn log_if_unknown(driver: &str, req: &ApprovalRequest) {
    if resolve(req) != ToolAction::Own(Own::Unknown) {
        return;
    }
    let tool = loggable_name(&req.tool_name);
    tracing::warn!(
        driver,
        tool,
        "a tool with no action mapping asked for approval; the gate asks a person"
    );
}

/// The part of a tool name that is safe to log.
fn loggable_name(name: &str) -> &str {
    let name = name.split_once(": ").map_or(name, |(kind, _)| kind);
    let plain = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'));
    if plain {
        name
    } else {
        "<free text>"
    }
}

/// A request in one of the gate's own shapes: it belongs to no harness's tool set.
fn request(req: &ApprovalRequest, tool_name: &str, input: Value) -> ToolAction<'static> {
    ToolAction::Request(Cow::Owned(ApprovalRequest {
        request_id: req.request_id.clone(),
        tool_name: tool_name.to_owned(),
        input,
        tool_use_id: req.tool_use_id.clone(),
        suggestions: req.suggestions.clone(),
        tool_set: None,
    }))
}

fn fixed(id: &'static str) -> ToolAction<'static> {
    ToolAction::Own(Own::Fixed(id))
}

fn unseen(id: &'static str) -> ToolAction<'static> {
    ToolAction::Own(Own::Unseen(id))
}

fn normalize_native(req: &ApprovalRequest) -> ToolAction<'_> {
    if matches!(req.tool_name.as_str(), "Bash" | "shell") {
        if let Some(cmd) = req.input.get("command") {
            match cmd {
                Value::String(_) | Value::Null => {}
                Value::Array(argv) => {
                    let Some(joined) = join_shell_argv(argv) else {
                        return unseen(SHELL_OPAQUE);
                    };
                    let mut input = req.input.clone();
                    input["command"] = Value::String(joined);
                    return ToolAction::Request(Cow::Owned(ApprovalRequest {
                        input,
                        ..req.clone()
                    }));
                }
                _ => return unseen(SHELL_OPAQUE),
            }
        }
    }
    ToolAction::Request(Cow::Borrowed(req))
}

fn rewrite(req: &ApprovalRequest, shape: Shape) -> ToolAction<'_> {
    let input = &req.input;
    match shape {
        Shape::Native => normalize_native(req),
        Shape::TammaMcp(tool) => request(req, &format!("mcp__tamma__{tool}"), input.clone()),
        Shape::CodexMcp => {
            let (server, tool) = codex_mcp_call(&req.tool_name).unwrap_or_default();
            mcp_call(
                req,
                Some(server.to_owned()),
                Some(tool.to_owned()),
                input.clone(),
            )
        }
        Shape::Fixed(id) => fixed(id),
        Shape::Unseen(id) => unseen(id),
        Shape::Read => match paths(input, true).as_slice() {
            [] => unseen("fs.read.outside"),
            [one] => match with_cwd(input, json!({ "file_path": one })) {
                Some(v) => request(req, "Read", v),
                None => unseen("fs.read.outside"),
            },
            many => shell_line(req, "cat", many),
        },
        Shape::Edit => {
            // Every target counts: a `changes` list and any path named beside it.
            let mut changes: Vec<Value> = input["changes"].as_array().cloned().unwrap_or_default();
            let listed = !changes.is_empty();
            for p in paths(input, true) {
                if !changes
                    .iter()
                    .any(|c| c["path"].as_str() == Some(p.as_str()))
                {
                    changes.push(json!({ "path": p }));
                }
            }
            match changes.as_slice() {
                [] => unseen("fs.write.outside"),
                [one] if !listed => {
                    let path = one["path"].as_str().unwrap_or_default();
                    match with_cwd(input, json!({ "file_path": path })) {
                        Some(v) => request(req, "Edit", v),
                        None => unseen("fs.write.outside"),
                    }
                }
                _ => match with_cwd(input, json!({ "changes": changes })) {
                    Some(v) => request(req, "apply_patch", v),
                    None => unseen("fs.write.outside"),
                },
            }
        }
        // The harness's delete removes a folder with everything in it, so it is judged as the
        // recursive `rm`, whether or not the target is a folder now.
        Shape::Delete => match paths(input, true).as_slice() {
            [] => unseen("fs.delete.outside"),
            many => shell_line(req, "rm -r", many),
        },
        Shape::Move => match move_paths(input) {
            Some(pair) => shell_line(req, "mv", &pair),
            None => unseen("fs.write.outside"),
        },
        Shape::List => match paths(input, true).as_slice() {
            [] => unseen("fs.read.outside"),
            [dir] => match with_cwd(input, json!({ "path": dir })) {
                Some(v) => request(req, "Glob", v),
                None => unseen("fs.read.outside"),
            },
            many => shell_line(req, "ls", many),
        },
        Shape::Grep | Shape::Glob | Shape::Search => search(req, shape),
        Shape::Shell(posix) => match (command(input), cwd(input)) {
            (Some(cmd), Cwd::None) => {
                let mut out = Map::new();
                out.insert("command".into(), Value::String(cmd));
                request(
                    req,
                    if posix { "Bash" } else { "shell" },
                    Value::Object(out),
                )
            }
            (Some(cmd), Cwd::One(dir)) => {
                let mut out = Map::new();
                out.insert("command".into(), Value::String(cmd));
                out.insert("cwd".into(), Value::String(dir));
                request(
                    req,
                    if posix { "Bash" } else { "shell" },
                    Value::Object(out),
                )
            }
            (_, Cwd::Conflict) | (None, _) => unseen(SHELL_OPAQUE),
        },
        Shape::Fetch => match first_str(input, &["url", "uri"]).or_else(|| first_pattern(input)) {
            Some(url) => request(
                req,
                "WebFetch",
                json!({ "url": url, "body": input.get("body") }),
            ),
            None if first_str(input, &["query"]).is_some() => request(req, "WebSearch", json!({})),
            None => unseen("net.request.send"),
        },
        Shape::WebSearch => request(req, "WebSearch", json!({})),
        Shape::McpResource => match first_str(input, &["server"]) {
            Some(server) => mcp_call(
                req,
                Some(server),
                Some(req.tool_name.clone()),
                input.clone(),
            ),
            // Listing every server's resources reads only their names.
            None if req.tool_name == "ListMcpResourcesTool" => fixed("mcp.read.unverified"),
            None => unseen(MCP_UNCLASSIFIED),
        },
        Shape::Worktree => {
            // `EnterWorktree` takes only a name; Claude Code places the worktree under the
            // project. A path, or a name that climbs out, puts it somewhere else.
            let only_name = input
                .as_object()
                .is_none_or(|m| m.keys().all(|k| k == "name"));
            let name = input["name"].as_str().unwrap_or_default();
            let plain = name != "."
                && name != ".."
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
            if only_name && plain && (input["name"].is_null() || input["name"].is_string()) {
                fixed("worktree.create")
            } else {
                unseen("fs.write.outside")
            }
        }
        Shape::Repeat => {
            let tool = input["metadata"]["tool"].as_str().unwrap_or_default();
            // A loop guard that does not say which call it repeats (or names another loop
            // guard) could be about any tool, a command among them.
            if tool.is_empty() || tool == "doom_loop" {
                return unseen(SHELL_OPAQUE);
            }
            let repeated = ApprovalRequest {
                request_id: req.request_id.clone(),
                tool_name: tool.to_owned(),
                input: input["metadata"]["input"].clone(),
                tool_use_id: req.tool_use_id.clone(),
                suggestions: req.suggestions.clone(),
                tool_set: req.tool_set,
            };
            match resolve(&repeated) {
                ToolAction::Request(r) => ToolAction::Request(Cow::Owned(r.into_owned())),
                ToolAction::Own(own) => ToolAction::Own(own),
            }
        }
    }
}

const MCP_UNCLASSIFIED: &str = "mcp.unclassified";

/// A call on an MCP server, named the way the matrix's per-server rules read it
/// (`mcp__<server>__<tool>`). A server name that could splice in another server's tool
/// (`a__b`, or anything but a plain name) is no server Tamma can place.
fn mcp_call(
    req: &ApprovalRequest,
    server: Option<String>,
    tool: Option<String>,
    args: Value,
) -> ToolAction<'static> {
    let plain_server = server.as_deref().filter(|s| {
        s.len() <= 64
            && !s.contains("__")
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    });
    match (
        plain_server,
        tool.as_deref().map(str::trim).filter(|t| !t.is_empty()),
    ) {
        (Some(server), Some(tool)) => request(req, &format!("mcp__{server}__{tool}"), args),
        _ => unseen(MCP_UNCLASSIFIED),
    }
}

/// The keys [`search`] reads: its folders, patterns, filters and working folder.
const SEARCH_KEYS: &[&str] = &[
    "path",
    "dir_path",
    "targetDirectory",
    "directory",
    "targetDirectories",
    "locations",
    "metadata",
    "pattern",
    "globPattern",
    "query",
    "regex",
    "patterns",
    "include",
    "glob",
    "cwd",
    "workingDirectory",
    "workdir",
];

/// Search keys that only shape the results (how many, which case, how much context) or label
/// the call (an ACP tool call's own fields), and never say where to look.
const SEARCH_OPTIONS: &[&str] = &[
    "limit",
    "max_results",
    "maxResults",
    "head_limit",
    "offset",
    "ignoreCase",
    "ignore_case",
    "caseSensitive",
    "case_sensitive",
    "literal",
    "fixed_strings",
    "multiline",
    "context",
    "-i",
    "-n",
    "-A",
    "-B",
    "-C",
    "output_mode",
    "toolCallId",
    "title",
    "kind",
    "status",
];

/// A search: Claude's `Grep` (`path` + `glob`) or `Glob` (`path` + `pattern`). A search that
/// names neither a pattern nor a folder shows nothing to judge; one with a pattern and no
/// folder searches the working folder, as every harness's search does. Every spelling of the
/// folder and of the file filter is read: a search that names more than one of either shows
/// no single target, so a person decides.
fn search(req: &ApprovalRequest, shape: Shape) -> ToolAction<'static> {
    let input = &req.input;
    // A key the rule does not read might name what to search (`q`, `dir`, `filePattern`), so
    // the search shows no single target.
    let unread = |v: &Value, known: &[&str]| {
        v.as_object().is_some_and(|m| {
            m.keys()
                .any(|k| !known.contains(&k.as_str()) && !SEARCH_OPTIONS.contains(&k.as_str()))
        })
    };
    let metadata = &input["metadata"];
    // A `metadata` that is not an object (a list, a string) could hold anything.
    let odd_metadata = !(metadata.is_null() || metadata.is_object());
    if unread(input, SEARCH_KEYS)
        || odd_metadata
        || unread(metadata, &["path", "pattern", "include"])
    {
        return unseen("fs.read.outside");
    }
    let dirs = distinct(
        [
            "path",
            "dir_path",
            "targetDirectory",
            "directory",
            "targetDirectories",
        ]
        .iter()
        .flat_map(|k| strings(&input[*k]))
        .chain(strings(&input["metadata"]["path"]))
        .chain(
            input["locations"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|l| strings(&l["path"])),
        ),
    );
    let patterns = search_patterns(input);
    // ACP's `globPattern` is a glob by name; its other pattern keys may be text to find.
    let globs = strings(&input["globPattern"]);
    let filters = distinct(
        ["include", "glob"]
            .iter()
            .flat_map(|k| strings(&input[*k]))
            .chain(strings(&input["metadata"]["include"])),
    );
    // A content search's pattern is text to find; a file-name search's is a path. A search
    // that does not say which it is is judged both ways: its filters and its `globPattern` are
    // paths under the folder (the gate refuses any it cannot prove relative), and a text
    // pattern is a path too when it is spelled like a place.
    let targets = match shape {
        Shape::Glob => patterns.clone(),
        Shape::Search => distinct(
            filters
                .iter()
                .chain(&globs)
                .chain(patterns.iter().filter(|p| names_a_place(p)))
                .cloned(),
        ),
        _ => filters,
    };
    if (dirs.is_empty() && patterns.is_empty()) || dirs.len() > 1 || targets.len() > 1 {
        return unseen("fs.read.outside");
    }
    let mut out = Map::new();
    if let Some(dir) = dirs.into_iter().next() {
        out.insert("path".into(), Value::String(dir));
    }
    // `Glob`'s pattern and `Grep`'s filter are both judged as a path under the folder.
    let (tool, key) = if shape == Shape::Grep {
        ("Grep", "glob")
    } else {
        ("Glob", "pattern")
    };
    if let Some(t) = targets.first() {
        out.insert(key.into(), Value::String(t.clone()));
    }
    match with_cwd(input, Value::Object(out)) {
        Some(v) => request(req, tool, v),
        None => unseen("fs.read.outside"),
    }
}

/// Every spelling of a search's pattern.
fn search_patterns(input: &Value) -> Vec<String> {
    distinct(
        ["pattern", "globPattern", "query", "regex", "patterns"]
            .iter()
            .flat_map(|k| strings(&input[*k]))
            .chain(strings(&input["metadata"]["pattern"])),
    )
}

/// The secret name the token rule found in a search's text pattern, for the decision record:
/// the shared list's entry it matched (`.env`, `id_rsa`, `.kube/config`), never the pattern.
/// `None` for any other request.
pub fn secret_token(req: &ApprovalRequest) -> Option<String> {
    if shape_in(req.tool_set, &req.tool_name) != Some(Shape::Search) {
        return None;
    }
    search_patterns(&req.input).iter().find_map(|pattern| {
        readings(pattern)
            .find_map(|p| backslash_token(&p).or_else(|| backslash_token(extglob_inner(&p))))
    })
}

/// Whether a text pattern is spelled like a place outside its folder, in any form its braces
/// expand to: a root (`/`, a `\\server` share, a `\name\` root, a drive letter and `:`), a
/// home (`~`), a variable that opens a path (`$NAME/`, `${NAME}/`, `%NAME%`), anything the
/// gate's [`climbs_out`](crate::approvals::climbs_out) finds climbing through `..`, or a
/// leading extglob group or class around a root. Leading whitespace is skipped. This is
/// narrower than the gate's glob test on purpose: ordinary searches (`TODO:`, `std::fs`,
/// `// TODO`, `[^/]+`, `{}`, `${x}`, `%d`, `\bfoo\.bar\(`) are text and must not ask; a real
/// glob field is judged by the gate, which refuses anything it cannot prove relative.
fn names_a_place(pattern: &str) -> bool {
    readings(pattern).any(|p| spelled_like_a_place(&p))
}

/// Each reading of a text pattern: as written, and each form (or, when its braces cannot be
/// followed, each piece between them, as a shell expands the groups it can and leaves the rest:
/// `{/etc,x}/*{`), from its first non-blank, and again after any leading comment markers. A
/// brace or comma a backslash escapes is literal, as a shell and a regex read it: `\{\w+\}`.
/// A quantifier after an escape letter is no group either: `\d{4}`, `\d{1,3}`.
fn readings(pattern: &str) -> impl Iterator<Item = String> {
    let forms = crate::approvals::glob_forms(&hide_escaped_braces(pattern));
    std::iter::once(pattern.to_owned())
        .chain(forms.into_iter().map(|f| show_escaped_braces(&f)))
        .flat_map(|form| {
            // An escaped `/` is a slash to find, not a separator: `\/api\/users`.
            let form = hide_escaped_slashes(form.trim_start());
            let bare = after_comment_markers(&form).to_owned();
            [form, bare]
        })
}

/// A stand-in for an escaped `/`, from the private use area: no rule reads it as a separator.
const HIDDEN_SLASH: char = '\u{E003}';

/// `p` with each `\/` (a backslash that is not itself escaped, then `/`) as one stand-in.
fn hide_escaped_slashes(p: &str) -> String {
    let mut out = String::with_capacity(p.len());
    let mut chars = p.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('/') => out.push(HIDDEN_SLASH),
            Some(next) => {
                out.push(c);
                out.push(next);
            }
            None => out.push(c),
        }
    }
    out
}

/// Stand-ins for an escaped `{`, `,` and `}` while braces are expanded: characters from the
/// private use area, which no brace rule reads.
const HIDDEN_BRACES: [(char, char); 3] = [('{', '\u{E000}'), (',', '\u{E001}'), ('}', '\u{E002}')];

/// `pattern` with each brace or comma that follows an unescaped backslash hidden, each brace
/// group right after an escape letter (a regex quantifier: `\d{4}`, `\w{1,3}`), and each
/// braced code point (`\x{1F600}`, `\u{41}`, `\U{41}`: hex digits only, so `\x{a,b}` is
/// still a brace group).
fn hide_escaped_braces(pattern: &str) -> String {
    let hide = |c: char| {
        HIDDEN_BRACES
            .iter()
            .find(|(b, _)| *b == c)
            .map_or(c, |(_, h)| *h)
    };
    let mut out = String::with_capacity(pattern.len());
    let braced_hex = |s: &str| {
        s.strip_prefix('{')
            .and_then(|s| s.split_once('}'))
            .is_some_and(|(hex, _)| hex.bytes().all(|b| b.is_ascii_hexdigit()))
    };
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        out.push(c);
        if c != '\\' {
            continue;
        }
        let Some(next) = chars.next() else {
            break;
        };
        out.push(hide(next));
        let after = chars.as_str();
        if (ESCAPE_LETTERS.contains(next) && after.starts_with('{'))
            || (matches!(next, 'x' | 'u' | 'U') && braced_hex(after))
        {
            for q in chars.by_ref() {
                out.push(hide(q));
                if q == '}' {
                    break;
                }
            }
        }
    }
    out
}

fn show_escaped_braces(form: &str) -> String {
    form.chars()
        .map(|c| {
            HIDDEN_BRACES
                .iter()
                .find(|(_, h)| *h == c)
                .map_or(c, |(b, _)| *b)
        })
        .collect()
}

/// The extglob group openers a leading group may start with.
const EXTGLOB_OPENERS: [&str; 5] = ["@(", "!(", "+(", "*(", "?("];

/// `p` without its leading extglob group openers, stripped in a loop, not by recursion:
/// `@(@(/etc))/*` is `/etc))/*`.
fn extglob_inner(p: &str) -> &str {
    let mut inner = p;
    while let Some(rest) = EXTGLOB_OPENERS.iter().find_map(|g| inner.strip_prefix(g)) {
        inner = rest;
    }
    inner
}

fn spelled_like_a_place(p: &str) -> bool {
    opens_at_a_root(p)
        || opens_at_a_root(extglob_inner(p))
        || crate::approvals::climbs_out(&read_escapes(p))
        || opens_with_a_class_before_a_place(p)
}

/// A leading class that can match a root, a home or a dot (a negated class can), then a
/// separator, another class, a name, or a wildcard before a separator (`[/]etc`, `[.][.]/x`,
/// `[]/]etc`, `[^a]etc`, `[.]*/x`, and `[/]*`), or an unclosed one (`[/etc`). A class that a
/// quantifier, an escape or nothing follows (`[^/]+`, `[\w.]\s+`, `[^.]\.rs`, `[/\\]`)
/// spells no more than one character, and a class of either separator (`[\\/]`) is the
/// regex for one.
fn opens_with_a_class_before_a_place(p: &str) -> bool {
    let Some(rest) = p.strip_prefix('[') else {
        return false;
    };
    // A `]` right after `[` is a member, as glob engines read it: `[]/]etc`.
    let body_start = usize::from(rest.starts_with(']'));
    let (class, after) = match rest[body_start..].find(']') {
        Some(end) => (
            &rest[..body_start + end],
            Some(&rest[body_start + end + 1..]),
        ),
        None => (rest, None),
    };
    // A negated class matches almost anything, a separator, `~` and `.` among them.
    let wide = class.starts_with(['^', '!']) || class.contains(['/', '\\', '~', '.']);
    let either_separator = matches!(class, r"\\/" | r"/\\");
    let place_follows = after.is_none_or(|a| {
        // A wildcard before the next separator (not an escape): `[.]*/x` is `.*/x`.
        let tail = read_escapes(a);
        let wildcard_then_separator = tail
            .find(['/', '\\'])
            .is_some_and(|end| tail[..end].contains(['*', '?']));
        let next = match a.strip_prefix('\\') {
            // A backslash that reads as an escape starts no part: `[\w.]\s+`.
            Some(rest) => !reads_as_escape(rest),
            None => a.starts_with(|c: char| {
                matches!(c, '/' | '[' | '~' | '.' | '_' | '-') || c.is_alphanumeric()
            }),
        };
        next || wildcard_then_separator
            // A class that holds `/`, then a wildcard: `[/]*` is `/*`.
            || (class.contains('/') && a.starts_with(['*', '?']))
    });
    wide && !either_separator && place_follows
}

/// Whether the text after a backslash makes it a regex escape: an escape letter, or escaped
/// punctuation that is not a secret dot-name or `..`.
fn reads_as_escape(after_backslash: &str) -> bool {
    let next = after_backslash
        .split(['\\', '/'])
        .next()
        .unwrap_or_default();
    next.starts_with(|n: char| ESCAPE_LETTERS.contains(n)) || escaped_punctuation(next)
}

/// `p` with each backslash that reads as a regex escape dropped, so only the backslashes that
/// can be separators are left for the climb test: `.*\.rs` is `.*.rs`, while `.?\x`,
/// `..\.env` (after a `..` part) and `.*\.ssh` (a secret dot-name) keep theirs.
fn read_escapes(p: &str) -> String {
    let mut out = String::with_capacity(p.len());
    let mut part_start = 0;
    for (i, c) in p.char_indices() {
        if c == '\\' && reads_as_escape(&p[i + 1..]) && &out[part_start..] != ".." {
            continue;
        }
        out.push(c);
        if matches!(c, '/' | '\\') {
            part_start = out.len();
        }
    }
    out
}

/// A root (`/` but not a comment marker, a `\\server` share, a `\name\` root, a drive), a
/// home (`~`), or a variable that opens a path.
fn opens_at_a_root(p: &str) -> bool {
    (p.starts_with('/') && !opens_with_a_comment_marker(p))
        || p.starts_with('~')
        || opens_with_a_backslash_root(p)
        || names_a_drive(p)
        || opens_with_variable(p)
}

/// A code comment marker to find, not a root: `//`, `///`, `//!` or `/*!` then whitespace or
/// nothing, or `/*` or `/**` then whitespace (`/*` and `/**` alone are root globs, and
/// `//server/share` and `///etc` are roots). What follows it is judged on its own.
fn opens_with_a_comment_marker(p: &str) -> bool {
    after_comment_markers(p).len() < p.len()
}

/// The regex characters a path name does not hold. Parentheses are not among them: a name
/// may hold a balanced pair (`Program Files (x86)`).
const REGEX_ONLY: &[char] = &['+', '*', '?', '[', ']', '{', '}', '|', '^', '$'];

/// The regex operators a glob does not use (`*`, `?` and `[` are glob wildcards too). A name
/// may hold any of them, so only after a lone escape letter do they mark a regex.
const REGEX_OPERATORS: &[char] = &['+', '{', '}', '(', ')', '^', '$'];

/// The glob wildcards, which a first name may hold (`\Us*rs`, `\[U]sers`).
const GLOB_WILDCARDS: &[char] = &['*', '?', '[', ']'];

/// Whether a name reads as a regex: a regex character, or parentheses that do not pair up
/// (`(foo` in `\(foo\)bar`).
fn regex_like(name: &str) -> bool {
    name.contains(REGEX_ONLY) || name.matches('(').count() != name.matches(')').count()
}

// The letters and digits a regex escapes (`\b`, `\d`, `\w`, `\1`): the shared token rule's.
use tamma_sensitive_paths::ESCAPE_LETTERS;

/// The escapes that open a regex word: a word boundary or a tab (`\bpub`, `\treturn`). Any
/// other first name is a root's (`\root`, `\var`, `\Windows`, `\Desktop`).
const REGEX_WORD_OPENERS: &[char] = &['b', 't'];

/// The roots that open with `\t` but are where secrets get dropped, not a tab: `\tmp`, `\temp`.
/// (`\bin` and `\boot` open with `\b` and stay regex words.)
const TEMP_ROOTS: &[&str] = &["tmp", "temp"];

/// The single-letter regex escapes the escape letters lack: anchors (`\A`, `\z`, `\Z`, `\G`),
/// the bell and escape characters (`\a`, `\e`) and horizontal whitespace (`\h`). Any other
/// single letter may be a drive-like root (`\C\Windows`).
const OTHER_ESCAPE_LETTERS: &str = "AzZGaeh";

/// Whether a whole first part is a regex escape the escape letters lack: one of
/// [`OTHER_ESCAPE_LETTERS`], a hex or Unicode code (`\x20`, `\u00e9`, `\U00000041`), or a
/// Unicode class (`\pL`). A longer name is a root's (`\PROGRAMDATA`, `\x2041`). A braced code
/// (`\x{1F600}`) reads as a regex already, by its brace, which [`hide_escaped_braces`] keeps.
fn other_escape(first: &str) -> bool {
    let hex = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_hexdigit());
    let mut chars = first.chars();
    match (chars.next(), chars.as_str()) {
        (Some(c), "") => OTHER_ESCAPE_LETTERS.contains(c),
        (Some('x'), rest) => hex(rest, 2),
        (Some('u'), rest) => hex(rest, 4),
        (Some('U'), rest) => hex(rest, 8),
        // `\p{L}` reads as a regex already, by its brace.
        (Some('p' | 'P'), rest) => matches!(rest.as_bytes(), [c] if c.is_ascii_uppercase()),
        _ => false,
    }
}

/// The names that hold credentials, from the shared secret lists (folders such as `.ssh` and
/// files such as `.netrc` or `secrets.yml`). After a backslash, a `.name` that is not secret is
/// a regex's escaped dot (`\.test\.ts`, `\.github`, `\bconsole\.log`); a secret one is a
/// name, so `\.ssh\id_rsa` and `\Users\.aws` are places.
fn secret_names() -> impl Iterator<Item = &'static str> {
    tamma_sensitive_paths::SECRET_DIRS
        .iter()
        .chain(tamma_sensitive_paths::SECRET_NAMES)
        .copied()
}

/// Whether a segment opens with a name the shared lists hold secret, matched as Windows
/// matches names: without regard to case, and without trailing dots or spaces (`.SSH`,
/// `.ssh.`). Prefixes and suffixes count, so `.env.local` and `.x.pem` are names, not escaped
/// dots; a bare suffix is a regex's escaped extension (`\bself\.key\b`) unless it is a secret
/// name itself (`.env`).
fn secret_dot_name(segment: &str) -> bool {
    let name = name_run(segment).trim_end_matches(['.', ' ']);
    secret_names().any(|n| name.eq_ignore_ascii_case(n))
        || (!bare_secret_suffix(segment)
            && tamma_sensitive_paths::is_secret_path(std::path::Path::new(name)))
}

/// Whether a segment opens with a bare secret suffix (`.key`, `.PEM`): an extension to find
/// after a regex part, a file name after a plain root (`\Users\.key`).
fn bare_secret_suffix(segment: &str) -> bool {
    let name = name_run(segment).trim_end_matches(['.', ' ']);
    tamma_sensitive_paths::SECRET_SUFFIXES
        .iter()
        .any(|x| name.eq_ignore_ascii_case(x))
}

/// The run of name characters a segment starts with.
fn name_run(segment: &str) -> &str {
    let end = segment
        .find(|c: char| !(c.is_alphanumeric() || "_-. ".contains(c)))
        .unwrap_or(segment.len());
    &segment[..end]
}

/// Whether a segment starts with a lone regex escape letter (`b` in `\bfoo\b`, `w+`), not a
/// name: a single name character, and an escape letter.
fn lone_escape(segment: &str) -> bool {
    let run = name_run(segment);
    run.chars().count() == 1 && ESCAPE_LETTERS.contains(run)
}

/// Whether a segment is one escaped punctuation character and what follows it (`(`, `)`,
/// `[^)]*`, `.log`, `-`), not a name that opens with punctuation (`(x)`, `-foo`, `..`, a
/// secret dot-name).
fn escaped_punctuation(segment: &str) -> bool {
    let mut chars = segment.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_punctuation()
        && segment != ".."
        && !secret_dot_name(segment)
        && (chars.as_str().is_empty() || first == '.' || regex_like(segment))
}

/// Whether a segment after a separator names a folder or file: not empty, not an escape.
fn names_a_folder(segment: &str) -> bool {
    !segment.is_empty() && !lone_escape(segment) && !escaped_punctuation(segment)
}

/// The token rule for a backslash-led pattern ([`tamma_sensitive_paths::pattern_secret_token`]),
/// the same rule the approval matcher applies to a path's pattern part.
fn backslash_token(p: &str) -> Option<String> {
    p.starts_with('\\')
        .then(|| tamma_sensitive_paths::pattern_secret_token(p))
        .flatten()
}

/// A backslash root, judged by its first part and the names after it:
/// - `\\.\`, `\\?\` and `\??\` (a device, a long path, the NT prefix);
/// - `\\server\` then anything (a share), and `\name\` then a name, a glob or nothing (a
///   root folder): a first name holds no regex character but a glob wildcard (dots, spaces,
///   letters beyond ASCII and paired parentheses are fine), as in `\Windows\System32`,
///   `\Users\b\x`, `\etc\*`, `\etc\(x)`, `\Us*rs\x`, `\.ssh\id_rsa`;
/// - `\.\` then a name: the current drive's root (`\.\x`, not `\.\w+`); `\..\` is a name;
/// - a first part that is an escape letter (`\w`, `\1`, `\\n`) then a glob or two names;
/// - a first part that is escaped punctuation (`\.unwrap`, `\-`) then two names.
///
/// A later part names something only when it is not an escape: `\bfoo\b`, `\foo\w+` and
/// `\bconsole\.log\(` are regexes. Three or more leading backslashes are read as one.
fn opens_with_a_backslash_root(p: &str) -> bool {
    let rest = p.trim_start_matches('\\');
    let slashes = p.len() - rest.len();
    if slashes == 0 {
        return false;
    }
    if backslash_token(p).is_some() {
        return true;
    }
    let Some((first, after)) = rest.split_once(['\\', '/']) else {
        return false;
    };
    if matches!((slashes, first), (2, "." | "?") | (1, "??")) {
        return true;
    }
    // A dot-folder and a file the shared lists hold secret only in it, or a glob that can name
    // them, matched as Windows matches names: `\.kube\conf*`, `\.kube.\c*`, `\.config\gh\*`,
    // `\[.]docker\*`. Any part may open one, whatever the parts before it read as
    // (`\d\.docker\*`), and an entry's trailing `*` is anything in its folder (`\.c*\gcloud\x`).
    // The token rule above reads the same entries spelled out.
    let parts: Vec<&str> = rest
        .split(['\\', '/'])
        .map(|part| part.trim_end_matches(['.', ' ']))
        .collect();
    let dir_file = |tail: &[&str]| {
        let names = |file: &&[&str]| {
            file.iter().zip(tail).all(|(name, part)| {
                *name == "*" || crate::shell_reach::glob_match(part, name, true)
            })
        };
        tail.len() >= 2
            && tail[0].starts_with('.')
            && tamma_sensitive_paths::SECRET_DIR_FILES.iter().any(names)
    };
    // A dot-led pattern is judged whole as a path too, file names included (`\.test\.key`).
    let dot_led_secret = first.starts_with('.')
        && tamma_sensitive_paths::is_secret_path(std::path::Path::new(&parts.join("/")));
    if dot_led_secret || (0..parts.len()).any(|i| dir_file(&parts[i..])) {
        return true;
    }
    let later: Vec<&str> = after.split(['\\', '/']).collect();
    // A regex operator after an escape letter: a lone escape then an operator no glob uses
    // (`\s+`, `\d{4}`), or a `|` or `.*` (`\b|`, `\bar|baz`, `\b.*`); never inside an extglob
    // group, which is glob syntax (`\Users\bob@(x|y)`). Then the parts are a regex, and a
    // `\bWord\b` in it (a part that opens with an escape letter, then a lone escape) is a
    // word, not a folder: `\bTODO\b|\bFIXME\b`. When the first part opens a regex word too
    // (`\b`, `\t`), so is one between two operators: `\bpub\b.*\bfn\b.*` runs, while
    // `\Users\b.*\Documents\b.*` and `\Windows\b.*\Documents\b.*` ask. A glob wildcard makes no
    // regex (`\Users\b*\Documents`), and neither does a name that may hold `(`, `+` or `{`
    // (`\Users\bob (old)`, `\Users\dev+test`).
    let escape_letter = |s: &str| s.starts_with(|c: char| ESCAPE_LETTERS.contains(c));
    // A first part that opens like a regex word (`\bpub`, `\treturn`), not a root's name. A tab
    // then `mp` is no regex anyone searches for: `\tmp` and `\temp` are roots.
    let word_opener = first.starts_with(REGEX_WORD_OPENERS)
        && !TEMP_ROOTS.contains(&first.trim_end_matches(['.', ' ']));
    let operator = |s: &str| {
        !EXTGLOB_OPENERS.iter().any(|g| s.contains(g))
            && ((lone_escape(s) && s.contains(REGEX_OPERATORS))
                || (escape_letter(s) && (s.contains('|') || s.contains(".*"))))
    };
    let regex = later.iter().any(|s| operator(s));
    let word = |i: usize| {
        regex
            && escape_letter(later[i])
            && later.get(i + 1).is_some_and(|next| {
                lone_escape(next)
                    || (word_opener
                        && operator(next)
                        && i.checked_sub(1).is_some_and(|p| operator(later[p])))
            })
    };
    // Read as a glob, a later part that names a folder and can match a secret name is a name
    // whatever else it reads as (`\ProgramData\secrets.*`). After a plain root, so is any part
    // that can (`\Users\.s*`, `\Users\s*`), below.
    let secret = |s: &str| secret_names().any(|n| crate::shell_reach::glob_match(s, n, true));
    let plain_secret = |s: &str| bare_secret_suffix(s) || secret(s);
    // A glob whose head, up to its first wildcard, opens a secret prefix (`id_*`, `ID_r*`).
    let prefix_glob = |s: &str| {
        s.find(GLOB_WILDCARDS).is_some_and(|end| {
            let head = s[..end].to_ascii_lowercase();
            tamma_sensitive_paths::SECRET_PREFIXES
                .iter()
                .any(|p| p.starts_with(head.as_str()))
        })
    };
    let names = (0..later.len())
        .filter(|&i| {
            names_a_folder(later[i]) && (secret(later[i]) || (!operator(later[i]) && !word(i)))
        })
        .count();
    let glob_next = after.starts_with(['*', '?', '[']);
    // A first name may hold glob wildcards (`\Us*rs`, `\*`); after a lone escape letter they
    // are a regex quantifier or class (`\s*`, `\w[a-z]`).
    let regex_first =
        (lone_escape(first) && regex_like(first)) || regex_like(&first.replace(GLOB_WILDCARDS, ""));
    if first == "." {
        names >= 1
    } else if regex_first {
        false
    } else if lone_escape(first) || other_escape(first) {
        // `\\s\share` and `\\s\.s*` are shares, though `s` is an escape letter; `\\n\\t` is a
        // regex.
        (slashes == 2
            && later
                .first()
                .is_some_and(|s| names_a_folder(s) || plain_secret(s)))
            // A secret name after it is a place whatever the first part reads as (`\x86\.aws`,
            // `\e\.ssh`), and so is a glob that can only name a secret, as no escape letter opens
            // it (`\e\id_*`, `\d\credentials.j*`, while `\e\secrets.*` is a regex).
            || later.iter().any(|s| secret_dot_name(s))
            || later.iter().any(|s| {
                names_a_folder(s) && !escape_letter(s) && (secret(s) || prefix_glob(s))
            })
            || glob_next
            || names >= 2
    } else if escaped_punctuation(first) {
        names >= 2
    } else {
        // `\\server\` is a share whatever follows (`\\fileserver\d`); a trailing separator
        // names the folder itself (`\etc\`).
        // After a plain root (not a regex word such as `\bself`), a bare secret suffix is a
        // file name (`\Users\.key`, `\Windows\.key`), and a glob that can match a secret name
        // is a name (`\Users\.s*`, `\root\.s*`).
        slashes == 2
            || glob_next
            || names >= 1
            || later.iter().all(|s| s.is_empty())
            || (!word_opener && later.iter().any(|s| plain_secret(s)))
    }
}

/// Each comment marker, and whether it may end the pattern.
const COMMENT_MARKERS: [(&str, bool); 6] = [
    ("///", true),
    ("//!", true),
    ("//", true),
    ("/*!", true),
    ("/**", false),
    ("/*", false),
];

/// What is left of a pattern after any leading comment markers, stripped in a loop:
/// `// /etc/passwd` and `/* /etc/passwd` are `/etc/passwd`.
fn after_comment_markers(mut p: &str) -> &str {
    while let Some(rest) = COMMENT_MARKERS.iter().find_map(|(marker, may_end)| {
        p.strip_prefix(marker)
            .filter(|rest| (*may_end && rest.is_empty()) || rest.starts_with(char::is_whitespace))
    }) {
        p = rest.trim_start();
    }
    p
}

/// A drive letter and `:`: `C:\x`, and the drive-relative `C:x`, `C:..` and `C: x` (a file
/// whose name starts with a space, in the drive's current folder). What follows is not read
/// for a type: `T: Clone` and `C: Windows` look the same, so both are places.
fn names_a_drive(p: &str) -> bool {
    match p.as_bytes() {
        // No Windows file name starts with `:`, a tab or a newline: `e::f`, `C:\t`, `C:\nx`.
        [d, b':', rest @ ..] if d.is_ascii_alphabetic() => !rest
            .first()
            .is_some_and(|c| *c == b':' || (c.is_ascii_whitespace() && *c != b' ')),
        _ => false,
    }
}

/// `$NAME/…`, `${NAME}/…` or `%NAME%…`: a variable a shell or Windows expands to a folder.
fn opens_with_variable(p: &str) -> bool {
    let name_len = |s: &str| {
        s.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(s.len())
    };
    if let Some(rest) = p.strip_prefix("${") {
        let n = name_len(rest);
        n > 0 && rest[n..].starts_with('}') && rest[n + 1..].starts_with(['/', '\\'])
    } else if let Some(rest) = p.strip_prefix('$') {
        let n = name_len(rest);
        n > 0 && rest[n..].starts_with(['/', '\\'])
    } else if let Some(rest) = p.strip_prefix('%') {
        let n = name_len(rest);
        n > 0 && rest[n..].starts_with('%')
    } else {
        false
    }
}

fn distinct(found: impl Iterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in found {
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

/// `program -- path…` as a POSIX command line, judged by the command map's per-path rules.
fn shell_line(req: &ApprovalRequest, program: &str, args: &[String]) -> ToolAction<'static> {
    let dir = match cwd(&req.input) {
        Cwd::None => None,
        Cwd::One(dir) => Some(dir),
        Cwd::Conflict => return unseen(SHELL_OPAQUE),
    };
    let quoted: Option<Vec<String>> = args
        .iter()
        .map(|a| shlex::try_quote(a).ok().map(Cow::into_owned))
        .collect();
    match quoted {
        Some(q) => {
            let mut out = Map::new();
            out.insert(
                "command".into(),
                Value::String(format!("{program} -- {}", q.join(" "))),
            );
            if let Some(cwd) = dir {
                out.insert("cwd".into(), Value::String(cwd));
            }
            request(req, "Bash", Value::Object(out))
        }
        // A path with a NUL byte: no command line says what it touches.
        None => unseen(SHELL_OPAQUE),
    }
}

fn with_cwd(input: &Value, mut out: Value) -> Option<Value> {
    match cwd(input) {
        Cwd::None => Some(out),
        Cwd::One(dir) => {
            if let Some(map) = out.as_object_mut() {
                map.insert("cwd".into(), Value::String(dir));
            }
            Some(out)
        }
        Cwd::Conflict => None,
    }
}

fn first_str(input: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| input[*k].as_str().filter(|s| !s.is_empty()))
        .map(str::to_owned)
}

/// OpenCode's permission requests carry their target in `patterns`.
fn first_pattern(input: &Value) -> Option<String> {
    input["patterns"][0]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn strings(v: &Value) -> Vec<String> {
    match v {
        Value::String(s) if !s.is_empty() => vec![s.clone()],
        Value::Array(items) => items.iter().flat_map(strings).collect(),
        _ => Vec::new(),
    }
}

/// The files a read, edit or delete names, across harnesses. Every spelling present counts
/// (a harness may name one file twice, relative and absolute), so none is left unjudged.
pub(crate) fn paths(input: &Value, with_patterns: bool) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |found: Vec<String>| {
        for p in found {
            if !out.contains(&p) {
                out.push(p);
            }
        }
    };
    for key in [
        "file_path",
        "filePath",
        "FilePath",
        "filepath",
        "absolute_path",
        "AbsolutePath",
        "notebook_path",
        "path",
        "Path",
        "target_file",
        "TargetFile",
        "paths",
        "file_paths",
    ] {
        add(strings(&input[key]));
    }
    if with_patterns {
        add(strings(&input["patterns"]));
    }
    for key in ["filepath", "filePath", "path"] {
        add(strings(&input["metadata"][key]));
    }
    for loc in input["locations"].as_array().into_iter().flatten() {
        add(strings(&loc["path"]));
    }
    out
}

/// A move's source and destination: the one pair the request names. Every spelling of a pair
/// and every path it names beside them count; a request that names more than one pair, half a
/// pair, or a path outside its pair shows no single move, so a person decides.
fn move_paths(input: &Value) -> Option<[String; 2]> {
    let mut pairs: Vec<[String; 2]> = Vec::new();
    for (from, to) in [
        ("source", "destination"),
        ("from", "to"),
        ("old_path", "new_path"),
        ("sourcePath", "destinationPath"),
    ] {
        match (
            strings(&input[from]).as_slice(),
            strings(&input[to]).as_slice(),
        ) {
            ([], []) => {}
            ([a], [b]) => {
                let pair = [a.clone(), b.clone()];
                if !pairs.contains(&pair) {
                    pairs.push(pair);
                }
            }
            _ => return None,
        }
    }
    let others = paths(input, false);
    match pairs.as_slice() {
        [pair] => others
            .iter()
            .all(|p| pair.contains(p))
            .then(|| pair.clone()),
        [] => match others.as_slice() {
            [a, b] => Some([a.clone(), b.clone()]),
            _ => None,
        },
        _ => None,
    }
}

/// Joins a non-empty JSON string argv array into a shell-quoted command string.
fn join_shell_argv(argv: &[Value]) -> Option<String> {
    if argv.is_empty() {
        return None;
    }
    let words: Option<Vec<&str>> = argv.iter().map(Value::as_str).collect();
    // An argv that is not all text has no command line to judge.
    words.and_then(|w| shlex::try_join(w).ok())
}

/// The command line a shell tool runs: a string, or an argv array joined back into one.
/// OpenCode lists each command it parsed in `patterns`. Multiple command-key spellings must
/// agree: conflicting values (or non-string/non-argv non-null values) fail closed so one key
/// cannot lexically smuggle a second command past the classifier.
fn command(input: &Value) -> Option<String> {
    let metadata = &input["metadata"];
    if !metadata.is_null() && !metadata.is_object() {
        return None;
    }
    let mut cmd: Option<String> = None;
    for v in [
        &input["command"],
        &input["cmd"],
        &input["CommandLine"],
        &input["commandLine"],
        &input["command_line"],
        &metadata["command"],
        &metadata["CommandLine"],
    ] {
        let candidate = match v {
            Value::Null => continue,
            Value::String(s) if s.trim().is_empty() => continue,
            Value::String(s) => s.clone(),
            Value::Array(argv) => join_shell_argv(argv)?,
            // Any non-null, non-string, non-argv value cannot be safely judged.
            _ => return None,
        };
        match &cmd {
            None => cmd = Some(candidate),
            Some(prev) if prev == &candidate => {}
            Some(_) => return None,
        }
    }
    let mut patterns: Vec<String> = Vec::new();
    match &input["patterns"] {
        Value::Null => {}
        Value::String(s) if s.trim().is_empty() => {}
        Value::String(s) => patterns.push(s.clone()),
        Value::Array(items) => {
            for item in items {
                let s = item.as_str()?;
                if !s.trim().is_empty() && !patterns.contains(&s.to_owned()) {
                    patterns.push(s.to_owned());
                }
            }
        }
        _ => return None,
    }
    match (cmd, patterns.as_slice()) {
        (Some(c), []) => Some(c),
        (Some(c), pats) => pats.iter().all(|p| p == &c).then_some(c),
        (None, []) => None,
        (None, [one]) => Some(one.clone()),
        (None, many) => {
            // Multiple parsed OpenCode patterns are joined as separate lines; fail closed if any
            // entry has unclosed quotes, a trailing line continuation, or a heredoc that could
            // swallow the following entry.
            if many
                .iter()
                .any(|p| shlex::split(p).is_none() || p.contains("<<"))
            {
                return None;
            }
            Some(many.join("\n"))
        }
    }
}

/// The working directory a tool names across all supported key spellings.
/// Conflicting values across aliases, or non-string non-null values, fail closed.
enum Cwd {
    None,
    One(String),
    Conflict,
}

/// Every field a harness names a call's working folder in: [`cwd`] reads them, and so does the
/// secret floor ([`crate::approvals::reads_secret_file_in`]).
pub(crate) const CWD_KEYS: &[&str] = &[
    "cwd",
    "directory",
    "workingDirectory",
    "workdir",
    "Cwd",
    "WorkingDirectory",
];

fn cwd(input: &Value) -> Cwd {
    let mut found: Option<String> = None;
    for key in CWD_KEYS {
        match &input[*key] {
            Value::Null => {}
            Value::String(s) if s.is_empty() => {}
            Value::String(s) => match &found {
                None => found = Some(s.clone()),
                Some(prev) if prev == s => {}
                Some(_) => return Cwd::Conflict,
            },
            _ => return Cwd::Conflict,
        }
    }
    match found {
        Some(dir) => Cwd::One(dir),
        None => Cwd::None,
    }
}

#[cfg(test)]
#[path = "tool_actions_tests.rs"]
mod tests;
