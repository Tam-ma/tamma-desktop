//! Every tool a driver reports, mapped to the action the gate decides.
//!
//! The approval gate ([`crate::approvals::ReadPolicy::classify_decision`]) judges a small set
//! of request shapes: `Read`, `Grep`, `Glob`, `Edit`/`Write`/`MultiEdit`, `apply_patch`,
//! `Bash`/`shell`, `WebFetch`/`web_fetch`, `WebSearch`/`web_search` and MCP tools. Each
//! harness names its tools its own way (OpenCode's `bash`, Gemini CLI's `read_file`, Codex's
//! `imageView`, an ACP agent's free-text title), so [`resolve`] turns any request into one of
//! those shapes, or into the one action a tool always is. Both the gate and anything that
//! reports the action a request is (its events) go through [`resolve`], so they agree.
//!
//! - A request names its harness's tool set ([`ToolSet`]), and a name is read only against
//!   that set: a name another harness uses means nothing here, so it asks. A request with no
//!   tool set is one of the gate's own shapes or nothing.
//! - A tool that reads, edits, searches, deletes, moves or runs a command keeps its own
//!   arguments: its path or command line is judged exactly as a native request's would be.
//!   A delete or move becomes the `rm`/`mv` command line it equals, so the command map's
//!   per-path rules decide it.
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
    /// Codex: app-server approvals and items, and `codex exec` items.
    Codex,
    OpenCode,
    /// Pi: the tool a confirm dialog names (`Allow <tool>?`).
    Pi,
    /// Cursor CLI's `tool_call` keys. Cursor raises no approvals; its tool calls are mapped
    /// for whatever reports the action of one.
    Cursor,
    /// Gemini CLI's tools. Like Cursor, it raises no approvals.
    Gemini,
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
    /// List one folder.
    List,
    Edit,
    Delete,
    Move,
    /// A shell command; `true` when the harness runs it in a POSIX shell.
    Shell(bool),
    Fetch,
    WebSearch,
    /// An MCP call reported under the harness's own name.
    External,
    /// Claude Code's MCP resource tools: a call on the server they name.
    McpResource,
    /// Claude Code's `EnterWorktree`: a worktree under the project, by name.
    Worktree,
    /// A tool defined by the client at run time (Codex dynamic tools).
    Dynamic,
    /// OpenCode's loop guard: it asks again about a call it already made.
    Repeat,
    Fixed(&'static str),
    Unseen(&'static str),
}

/// The tool names `set` reports. A name outside them is no tool of that harness.
fn shape_in(set: Option<ToolSet>, name: &str) -> Option<Shape> {
    match set {
        None => native(name).then_some(Shape::Native),
        Some(ToolSet::Claude) => claude_shape(name),
        Some(ToolSet::Codex) => codex_shape(name),
        Some(ToolSet::OpenCode) => opencode_shape(name),
        Some(ToolSet::Pi) => pi_shape(name),
        Some(ToolSet::Cursor) => cursor_shape(name),
        Some(ToolSet::Gemini) => gemini_shape(name),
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
        "TodoWrite" | "TaskCreate" | "TaskUpdate" | "TaskList" | "TaskGet" | "ToolSearch" => {
            Shape::Fixed("agent.analyze")
        }
        // Leaving plan mode is the person's approval of the plan.
        "ExitPlanMode" | "EnterPlanMode" => Shape::Fixed("agent.mode.switch"),
        // Only the person can answer: the approval reply carries no answers.
        "AskUserQuestion" => Shape::Fixed("agent.ask.person"),
        "Skill" => Shape::Fixed("fs.read.toolchain"),
        // A custom command can run shell lines from its file as it expands, and Tamma never
        // sees the file.
        "SlashCommand" => Shape::Unseen(SHELL_OPAQUE),
        "BashOutput" | "TaskOutput" => Shape::Fixed("fs.read"),
        "KillShell" | "KillBash" | "TaskStop" => Shape::Fixed("process.stop.own"),
        "ListMcpResourcesTool" | "ReadMcpResourceTool" => Shape::McpResource,
        "CronCreate" | "ScheduleWakeup" => Shape::Fixed("schedule.create"),
        "CronDelete" => Shape::Fixed("schedule.delete"),
        "CronList" => Shape::Fixed("data.read"),
        // What a remote agent goes on to do is never seen here, and is hard to undo.
        "RemoteTrigger" => Shape::Unseen("agent.dispatch.remote"),
        "EnterWorktree" => Shape::Worktree,
        "ExitWorktree" => Shape::Fixed("worktree.remove.dirty"),
        "SendMessage" => Shape::Fixed("thread.message"),
        _ => return None,
    })
}

fn codex_shape(name: &str) -> Option<Shape> {
    if name.starts_with("mcp:") {
        return Some(Shape::Native);
    }
    if name.starts_with("dynamic:") {
        return Some(Shape::Dynamic);
    }
    Some(match name {
        "shell" | "apply_patch" | "web_search" => Shape::Native,
        "imageView" => Shape::Read,
        "webSearch" => Shape::WebSearch,
        "collabAgentToolCall" => Shape::Fixed("agent.delegate"),
        "permissions" => Shape::Unseen(crate::approvals::SANDBOX_OFF_ACTION),
        "command_execution" => Shape::Shell(false),
        "file_change" => Shape::Edit,
        "mcp_tool_call" => Shape::External,
        "todo_list" => Shape::Fixed("agent.analyze"),
        _ => return None,
    })
}

fn opencode_shape(name: &str) -> Option<Shape> {
    Some(match name {
        "bash" => Shape::Shell(false),
        "read" | "lsp" => Shape::Read,
        "edit" | "write" | "patch" | "multiedit" => Shape::Edit,
        "glob" => Shape::Glob,
        "grep" => Shape::Grep,
        "list" => Shape::List,
        "task" => Shape::Fixed("agent.delegate"),
        "todowrite" | "todoread" => Shape::Fixed("agent.analyze"),
        "webfetch" => Shape::Fetch,
        "websearch" | "codesearch" => Shape::WebSearch,
        "skill" => Shape::Fixed("fs.read.toolchain"),
        "external_directory" => Shape::Unseen("fs.write.outside"),
        "doom_loop" => Shape::Repeat,
        _ => return None,
    })
}

fn pi_shape(name: &str) -> Option<Shape> {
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

fn cursor_shape(name: &str) -> Option<Shape> {
    Some(match name {
        "shell" => Shape::Native,
        "read" | "readLints" => Shape::Read,
        "write" | "edit" => Shape::Edit,
        "delete" => Shape::Delete,
        "grep" | "semSearch" => Shape::Grep,
        "glob" => Shape::Glob,
        "ls" => Shape::List,
        "updateTodos" => Shape::Fixed("agent.analyze"),
        "mcp" => Shape::External,
        _ => return None,
    })
}

fn gemini_shape(name: &str) -> Option<Shape> {
    Some(match name {
        "web_fetch" => Shape::Native,
        "run_shell_command" => Shape::Shell(false),
        "read_file" | "read_many_files" => Shape::Read,
        "write_file" | "replace" => Shape::Edit,
        "search_file_content" | "grep_search" => Shape::Grep,
        "glob" => Shape::Glob,
        "list_directory" => Shape::List,
        "google_web_search" => Shape::WebSearch,
        "save_memory" => Shape::Unseen("fs.write.agent_instructions"),
        "write_todos" => Shape::Fixed("agent.analyze"),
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
        "search" => Shape::Grep,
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

fn rewrite(req: &ApprovalRequest, shape: Shape) -> ToolAction<'_> {
    let input = &req.input;
    match shape {
        Shape::Native => ToolAction::Request(Cow::Borrowed(req)),
        Shape::Fixed(id) => fixed(id),
        Shape::Unseen(id) => unseen(id),
        Shape::Read => match paths(input, true).as_slice() {
            [] => unseen("fs.read.outside"),
            [one] => request(req, "Read", with_cwd(input, json!({ "file_path": one }))),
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
                    request(req, "Edit", with_cwd(input, json!({ "file_path": path })))
                }
                _ => request(
                    req,
                    "apply_patch",
                    with_cwd(input, json!({ "changes": changes })),
                ),
            }
        }
        Shape::Delete => match paths(input, true).as_slice() {
            [] => unseen("fs.delete.outside"),
            many => shell_line(req, "rm", many),
        },
        Shape::Move => match move_paths(input) {
            Some(pair) => shell_line(req, "mv", &pair),
            None => unseen("fs.write.outside"),
        },
        Shape::List => match paths(input, true).as_slice() {
            [] => unseen("fs.read.outside"),
            [dir] => request(req, "Glob", with_cwd(input, json!({ "path": dir }))),
            many => shell_line(req, "ls", many),
        },
        Shape::Grep | Shape::Glob => search(req, shape),
        Shape::Shell(posix) => match command(input) {
            Some(cmd) => {
                let mut out = Map::new();
                out.insert("command".into(), Value::String(cmd));
                if let Some(cwd) = cwd(input) {
                    out.insert("cwd".into(), Value::String(cwd));
                }
                request(
                    req,
                    if posix { "Bash" } else { "shell" },
                    Value::Object(out),
                )
            }
            None => unseen(SHELL_OPAQUE),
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
        Shape::External => {
            let server = first_str(input, &["server", "providerIdentifier", "provider"]);
            let tool = first_str(input, &["tool", "toolName", "name"]);
            let args = input
                .get("arguments")
                .or(input.get("args"))
                .cloned()
                .unwrap_or(Value::Null);
            mcp_call(req, server, tool, args)
        }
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
        // A client-defined tool Tamma did not register: an external tool nothing classifies.
        Shape::Dynamic => request(req, "mcp__dynamic__unclassified", Value::Null),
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

/// A search: Claude's `Grep` (`path` + `glob`) or `Glob` (`path` + `pattern`). A search that
/// names neither a pattern nor a folder shows nothing to judge; one with a pattern and no
/// folder searches the working folder, as every harness's search does. Every spelling of the
/// folder and of the file filter is read: a search that names more than one of either shows
/// no single target, so a person decides.
fn search(req: &ApprovalRequest, shape: Shape) -> ToolAction<'static> {
    let input = &req.input;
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
    let patterns = distinct(
        ["pattern", "globPattern", "query", "regex", "patterns"]
            .iter()
            .flat_map(|k| strings(&input[*k]))
            .chain(strings(&input["metadata"]["pattern"])),
    );
    let filters = distinct(
        ["include", "glob"]
            .iter()
            .flat_map(|k| strings(&input[*k]))
            .chain(strings(&input["metadata"]["include"])),
    );
    // A content search's pattern is text to find; a file-name search's is a path.
    let targets = if shape == Shape::Glob {
        &patterns
    } else {
        &filters
    };
    if (dirs.is_empty() && patterns.is_empty()) || dirs.len() > 1 || targets.len() > 1 {
        return unseen("fs.read.outside");
    }
    let mut out = Map::new();
    if let Some(dir) = dirs.into_iter().next() {
        out.insert("path".into(), Value::String(dir));
    }
    let (tool, key) = if shape == Shape::Glob {
        ("Glob", "pattern")
    } else {
        ("Grep", "glob")
    };
    if let Some(t) = targets.first() {
        out.insert(key.into(), Value::String(t.clone()));
    }
    request(req, tool, with_cwd(input, Value::Object(out)))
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
            if let Some(cwd) = cwd(&req.input) {
                out.insert("cwd".into(), Value::String(cwd));
            }
            request(req, "Bash", Value::Object(out))
        }
        // A path with a NUL byte: no command line says what it touches.
        None => unseen(SHELL_OPAQUE),
    }
}

fn with_cwd(input: &Value, mut out: Value) -> Value {
    if let (Some(cwd), Some(map)) = (cwd(input), out.as_object_mut()) {
        map.insert("cwd".into(), Value::String(cwd));
    }
    out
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
fn paths(input: &Value, with_patterns: bool) -> Vec<String> {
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
        "filepath",
        "absolute_path",
        "notebook_path",
        "path",
        "target_file",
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

/// A move's source and destination.
fn move_paths(input: &Value) -> Option<[String; 2]> {
    for (from, to) in [
        ("source", "destination"),
        ("from", "to"),
        ("old_path", "new_path"),
        ("sourcePath", "destinationPath"),
    ] {
        if let (Some(a), Some(b)) = (first_str(input, &[from]), first_str(input, &[to])) {
            return Some([a, b]);
        }
    }
    match paths(input, false).as_slice() {
        [a, b] => Some([a.clone(), b.clone()]),
        _ => None,
    }
}

/// The command line a shell tool runs: a string, or an argv array joined back into one.
/// OpenCode lists each command it parsed in `patterns`. Every spelling present is judged, one
/// per line.
fn command(input: &Value) -> Option<String> {
    let mut lines: Vec<String> = Vec::new();
    for v in [
        &input["command"],
        &input["cmd"],
        &input["metadata"]["command"],
    ] {
        match v {
            Value::String(s) if !s.trim().is_empty() => lines.push(s.clone()),
            Value::Array(argv) if !argv.is_empty() => {
                let words: Option<Vec<&str>> = argv.iter().map(Value::as_str).collect();
                // An argv that is not all text has no command line to judge.
                lines.push(words.and_then(|w| shlex::try_join(w).ok())?);
            }
            _ => {}
        }
    }
    for part in strings(&input["patterns"]) {
        if !lines.contains(&part) {
            lines.push(part);
        }
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn cwd(input: &Value) -> Option<String> {
    first_str(input, &["cwd", "directory", "workingDirectory", "workdir"])
}

#[cfg(test)]
#[path = "tool_actions_tests.rs"]
mod tests;
