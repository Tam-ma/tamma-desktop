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
//! - A tool that reads, edits, searches, deletes, moves or runs a command keeps its own
//!   arguments: its path or command line is judged exactly as a native request's would be.
//!   A delete or move becomes the `rm`/`mv` command line it equals, so the command map's
//!   per-path rules decide it.
//! - A request whose target it does not show (no path, no command) is [`ToolAction::Unseen`]:
//!   it names the strictest action the tool could be and always asks.
//! - An ACP agent's tool is mapped by the protocol's tool kind, never by its title.
//! - Anything else is [`ToolAction::Unknown`]: the gate asks, and the driver logs the tool's
//!   name (never its arguments) so the map can be extended.

use std::borrow::Cow;

use serde_json::{json, Map, Value};

use crate::driver::ApprovalRequest;

/// What a request is, for the gate.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolAction<'a> {
    /// One of the gate's own request shapes: as the driver sent it, or rewritten from the
    /// tool's arguments.
    Request(Cow<'a, ApprovalRequest>),
    /// A tool whose action never depends on its arguments.
    Fixed(&'static str),
    /// A tool whose target the request does not show: the strictest action it could be.
    /// Always asks.
    Unseen(&'static str),
    /// Not a tool Tamma knows. Always asks.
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
    /// A tool defined by the client at run time (Codex dynamic tools).
    Dynamic,
    /// OpenCode's loop guard: it asks again about a call it already made.
    Repeat,
    Fixed(&'static str),
    Unseen(&'static str),
}

/// Every tool name a driver reports, by harness. Names that two harnesses share do the same
/// thing in both, and their arguments are read across every spelling the harnesses use.
fn shape_of(name: &str) -> Option<Shape> {
    if let Some((kind, _title)) = name.split_once(": ") {
        return ACP_KINDS.contains(&kind).then(|| acp_shape(kind)).flatten();
    }
    Some(match name {
        // Claude Code.
        "LS" => Shape::List,
        "NotebookRead" | "LSP" => Shape::Read,
        "NotebookEdit" => Shape::Edit,
        "Monitor" => Shape::Shell(true),
        "Task" | "Agent" => Shape::Fixed("agent.delegate"),
        "TodoWrite" | "TaskCreate" | "TaskUpdate" | "TaskList" | "TaskGet" | "ToolSearch" => {
            Shape::Fixed("agent.analyze")
        }
        "ExitPlanMode" | "EnterPlanMode" => Shape::Fixed("agent.plan"),
        "AskUserQuestion" => Shape::Fixed("orc.ask"),
        "Skill" | "SlashCommand" => Shape::Fixed("fs.read.toolchain"),
        "BashOutput" | "TaskOutput" => Shape::Fixed("fs.read"),
        "KillShell" | "KillBash" | "TaskStop" => Shape::Fixed("process.stop.own"),
        "ListMcpResourcesTool" | "ReadMcpResourceTool" => Shape::Fixed("mcp.read.unverified"),
        "CronCreate" | "ScheduleWakeup" => Shape::Fixed("schedule.create"),
        "CronDelete" => Shape::Fixed("schedule.delete"),
        "CronList" => Shape::Fixed("data.read"),
        "RemoteTrigger" => Shape::Fixed("agent.dispatch.remote"),
        "EnterWorktree" => Shape::Fixed("worktree.create"),
        "ExitWorktree" => Shape::Fixed("worktree.remove.dirty"),
        "SendMessage" => Shape::Fixed("thread.message"),
        // Codex: app-server items and approvals, then `codex exec` items.
        "imageView" => Shape::Read,
        "webSearch" => Shape::WebSearch,
        "collabAgentToolCall" => Shape::Fixed("agent.delegate"),
        "permissions" => Shape::Unseen(crate::approvals::SANDBOX_OFF_ACTION),
        "command_execution" => Shape::Shell(false),
        "file_change" => Shape::Edit,
        "mcp_tool_call" => Shape::External,
        "todo_list" => Shape::Fixed("agent.analyze"),
        // OpenCode, Pi, Cursor CLI and ACP kinds (lower case).
        "read" | "readLints" => Shape::Read,
        "edit" | "write" | "patch" | "multiedit" => Shape::Edit,
        "delete" => Shape::Delete,
        "move" => Shape::Move,
        "grep" | "search" | "semSearch" => Shape::Grep,
        "glob" | "find" => Shape::Glob,
        "list" | "ls" => Shape::List,
        "bash" => Shape::Shell(false),
        "execute" => Shape::Shell(false),
        "webfetch" | "fetch" => Shape::Fetch,
        "websearch" | "codesearch" => Shape::WebSearch,
        "lsp" => Shape::Read,
        "mcp" => Shape::External,
        "task" => Shape::Fixed("agent.delegate"),
        "todowrite" | "todoread" | "updateTodos" | "think" => Shape::Fixed("agent.analyze"),
        "skill" => Shape::Fixed("fs.read.toolchain"),
        "switch_mode" => Shape::Fixed("agent.plan"),
        "external_directory" => Shape::Unseen("fs.write.outside"),
        "doom_loop" => Shape::Repeat,
        // Gemini CLI.
        "run_shell_command" => Shape::Shell(false),
        "read_file" | "read_many_files" => Shape::Read,
        "write_file" | "replace" => Shape::Edit,
        "search_file_content" | "grep_search" => Shape::Grep,
        "list_directory" => Shape::List,
        "google_web_search" => Shape::WebSearch,
        "save_memory" => Shape::Unseen("fs.write.agent_instructions"),
        "write_todos" => Shape::Fixed("agent.analyze"),
        _ if name.starts_with("dynamic:") => Shape::Dynamic,
        _ => return None,
    })
}

/// An ACP tool kind: each is also a plain name in [`shape_of`]. `other` says nothing about
/// what the tool does.
fn acp_shape(kind: &str) -> Option<Shape> {
    (kind != "other").then(|| shape_of(kind)).flatten()
}

/// What `req` is, for the gate and for anything that reports its action.
pub fn resolve(req: &ApprovalRequest) -> ToolAction<'_> {
    if native(&req.tool_name) {
        return ToolAction::Request(Cow::Borrowed(req));
    }
    match shape_of(&req.tool_name) {
        Some(shape) => rewrite(req, shape),
        None => ToolAction::Unknown,
    }
}

/// The gate's own request shape for `req`, or `req` itself when it has none (a fixed,
/// unseen or unknown tool, which no path or command rule reads).
pub fn canonical(req: &ApprovalRequest) -> Cow<'_, ApprovalRequest> {
    match resolve(req) {
        ToolAction::Request(r) => r,
        ToolAction::Fixed(_) | ToolAction::Unseen(_) | ToolAction::Unknown => Cow::Borrowed(req),
    }
}

/// Logs a request no action mapping covers: the driver and the tool's name, never its
/// arguments (an ACP title can hold them, so only the kind is logged for ACP).
pub fn log_if_unknown(driver: &str, req: &ApprovalRequest) {
    if resolve(req) != ToolAction::Unknown {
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

fn request(req: &ApprovalRequest, tool_name: &str, input: Value) -> ToolAction<'static> {
    ToolAction::Request(Cow::Owned(ApprovalRequest {
        request_id: req.request_id.clone(),
        tool_name: tool_name.to_owned(),
        input,
        tool_use_id: req.tool_use_id.clone(),
        suggestions: req.suggestions.clone(),
    }))
}

fn rewrite(req: &ApprovalRequest, shape: Shape) -> ToolAction<'static> {
    let input = &req.input;
    match shape {
        Shape::Fixed(id) => ToolAction::Fixed(id),
        Shape::Unseen(id) => ToolAction::Unseen(id),
        Shape::Read => match paths(input, true).as_slice() {
            [] => ToolAction::Unseen("fs.read.outside"),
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
                [] => ToolAction::Unseen("fs.write.outside"),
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
            [] => ToolAction::Unseen("fs.delete.outside"),
            many => shell_line(req, "rm", many),
        },
        Shape::Move => match move_paths(input) {
            Some(pair) => shell_line(req, "mv", &pair),
            None => ToolAction::Unseen("fs.write.outside"),
        },
        Shape::List => match paths(input, true).as_slice() {
            [] => ToolAction::Unseen("fs.read.outside"),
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
            None => ToolAction::Unseen(tamma_decide::matrix::SHELL_OPAQUE),
        },
        Shape::Fetch => match first_str(input, &["url", "uri"]).or_else(|| first_pattern(input)) {
            Some(url) => request(
                req,
                "WebFetch",
                json!({ "url": url, "body": input.get("body") }),
            ),
            None if first_str(input, &["query"]).is_some() => request(req, "WebSearch", json!({})),
            None => ToolAction::Unseen("net.request.send"),
        },
        Shape::WebSearch => request(req, "WebSearch", json!({})),
        Shape::External => {
            let server = first_str(input, &["server", "providerIdentifier", "provider"]);
            let tool = first_str(input, &["tool", "toolName", "name"]);
            request(
                req,
                &format!(
                    "mcp__{}__{}",
                    server.as_deref().unwrap_or("unknown"),
                    tool.as_deref().unwrap_or("unknown")
                ),
                input
                    .get("arguments")
                    .or(input.get("args"))
                    .cloned()
                    .unwrap_or(Value::Null),
            )
        }
        // A client-defined tool Tamma did not register: an external tool nothing classifies.
        Shape::Dynamic => request(req, "mcp__dynamic__unclassified", Value::Null),
        Shape::Repeat => {
            let tool = input["metadata"]["tool"].as_str().unwrap_or_default();
            // A loop guard that does not say which call it repeats (or names another loop
            // guard) could be about any tool, a command among them.
            if tool.is_empty() || tool == "doom_loop" {
                return ToolAction::Unseen(tamma_decide::matrix::SHELL_OPAQUE);
            }
            let repeated = ApprovalRequest {
                request_id: req.request_id.clone(),
                tool_name: tool.to_owned(),
                input: input["metadata"]["input"].clone(),
                tool_use_id: req.tool_use_id.clone(),
                suggestions: req.suggestions.clone(),
            };
            match resolve(&repeated) {
                ToolAction::Request(r) => ToolAction::Request(Cow::Owned(r.into_owned())),
                ToolAction::Fixed(id) => ToolAction::Fixed(id),
                ToolAction::Unseen(id) => ToolAction::Unseen(id),
                ToolAction::Unknown => ToolAction::Unknown,
            }
        }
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
        return ToolAction::Unseen("fs.read.outside");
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
        None => ToolAction::Unseen(tamma_decide::matrix::SHELL_OPAQUE),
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
