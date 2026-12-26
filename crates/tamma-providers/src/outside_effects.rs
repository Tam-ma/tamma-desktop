//! Whether a tool call may have changed something outside the turn's worktree that another
//! account could change again (#525): a push, a pull request or issue opened or edited, a
//! publish or deploy, a request that sends data, a remote shell, a mutating MCP tool, a
//! scheduled or remote agent.
//!
//! An account that stops partway hands its task to the next account in the same worktree,
//! which is safe for reads and for edits in the worktree: the next account inspects them and
//! continues. A call that reached outside cannot be inspected there and may not be safe to
//! repeat (a second pull request, a second post), so such an attempt is never handed over;
//! a person reconciles it.
//!
//! The judgement errs towards "outside": a tool it does not know, a command it cannot read,
//! or a program known to publish whose subcommand it cannot tell counts. Reading from
//! outside (`git fetch`, `gh pr view`, a plain `curl` GET, a read-only MCP tool) does not.

use std::path::Path;

use serde_json::Value;

use crate::tool_actions::ToolSet;

/// Whether a tool call (`name` as the harness `set` names it, with `input`) may have changed
/// something outside the worktree.
pub fn reaches_outside(name: &str, set: Option<ToolSet>, input: &Value) -> bool {
    if !is_local_shell(name, set) {
        // An MCP, remote or other tool is judged by what it is, never by a `command` it
        // carries (a remote exec tool's command runs elsewhere).
        return tool_reaches_outside(name, set, input);
    }
    // A local shell's command (Bash, Codex's shell and command items, ACP's `execute`,
    // Gemini's `run_shell_command`, Monitor). A shell call with no command Tamma can read
    // counts as outside.
    for key in ["command", "cmd"] {
        match &input[key] {
            Value::String(s) => return command_reaches_outside(s, 0),
            Value::Array(parts) => {
                let words: Option<Vec<String>> = parts
                    .iter()
                    .map(|p| p.as_str().map(str::to_owned))
                    .collect();
                return words.is_none_or(|w| words_reach_outside(&w, &[], 0));
            }
            Value::Null => {}
            _ => return true,
        }
    }
    true
}

/// The harnesses' own tools that run a command in a local shell, in this worktree.
fn is_local_shell(name: &str, set: Option<ToolSet>) -> bool {
    if set == Some(ToolSet::Acp) {
        return name.split_once(": ").map_or(name, |(kind, _)| kind) == "execute";
    }
    if name.starts_with("mcp") {
        return false;
    }
    let normalized: String = name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase();
    matches!(
        normalized.as_str(),
        "bash"
            | "shell"
            | "localshell"
            | "commandexecution"
            | "runshellcommand"
            | "monitor"
            | "execcommand"
    )
}

/// A tool that is not a command, by its name.
fn tool_reaches_outside(name: &str, set: Option<ToolSet>, input: &Value) -> bool {
    // An MCP tool, whatever harness reports it: Claude's `mcp__server__tool`, Codex's
    // `mcp:server/tool` or an `mcp_tool_call` item naming its `tool`.
    // Only the server's name is taken off: everything after it is the tool's own name.
    if let Some(rest) = name.strip_prefix("mcp__") {
        return rest
            .split_once("__")
            .is_none_or(|(_server, tool)| !reads_only(tool));
    }
    if let Some(rest) = name.strip_prefix("mcp:") {
        return rest
            .split_once('/')
            .is_none_or(|(_server, tool)| !reads_only(tool));
    }
    if matches!(name, "mcp_tool_call" | "mcpToolCall") {
        return input["tool"].as_str().is_none_or(|tool| !reads_only(tool));
    }
    // An ACP tool, by its kind: `"<kind>: <title>"`.
    if set == Some(ToolSet::Acp) {
        let kind = name.split_once(": ").map_or(name, |(kind, _)| kind);
        return !matches!(
            kind,
            "read" | "edit" | "delete" | "move" | "search" | "think" | "fetch" | "switch_mode"
        );
    }
    let normalized: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    !LOCAL_TOOLS.contains(&normalized.as_str())
}

/// Whether a call of Claude Code's own tools surely touched nothing outside the folder `root`,
/// as its input shows. A command, a web request, an added server's tool, a file that can't be
/// found and Git's own files are never sure.
pub fn stays_in(root: &Path, tool: &str, input: &Value) -> bool {
    let field = match tool {
        "Read" | "Write" | "Edit" | "MultiEdit" => "file_path",
        "NotebookRead" | "NotebookEdit" => "notebook_path",
        "TodoWrite" | "TaskCreate" | "TaskUpdate" | "TaskList" | "TaskGet" | "ToolSearch" => {
            return true
        }
        _ => return false,
    };
    let real = |path: &Path| tamma_core::paths::canonicalize(path).ok();
    let (Some(root), Some(file)) = (
        real(root),
        input[field].as_str().and_then(|f| real(&root.join(f))),
    ) else {
        return false;
    };
    file.strip_prefix(&root).is_ok_and(|inside| {
        !inside
            .components()
            .any(|part| part.as_os_str().eq_ignore_ascii_case(".git"))
    })
}

/// Tools (their names lower-cased, letters and digits only) that read, edit the worktree,
/// search the web, plan, or ask the person: nothing outside changes. Claude Code, Codex
/// (app server and `exec` items), OpenCode, Pi, Cursor and Gemini.
const LOCAL_TOOLS: &[&str] = &[
    // Files.
    "read",
    "readfile",
    "readmanyfiles",
    "write",
    "writefile",
    "edit",
    "editfile",
    "multiedit",
    "replace",
    "notebookread",
    "notebookedit",
    "glob",
    "grep",
    "searchfilecontent",
    "find",
    "ls",
    "list",
    "listdirectory",
    "lsp",
    "delete",
    "applypatch",
    "patch",
    "filechange",
    "viewimage",
    "imageview",
    // The web, read.
    "webfetch",
    "websearch",
    "googlewebsearch",
    "codesearch",
    // Planning, the agent's own tasks and sub-agents (whose own calls stream as events).
    "todowrite",
    "todoread",
    "task",
    "agent",
    "taskcreate",
    "taskupdate",
    "tasklist",
    "taskget",
    "taskoutput",
    "taskstop",
    "toolsearch",
    "exitplanmode",
    "enterplanmode",
    "askuserquestion",
    "bashoutput",
    "killshell",
    "killbash",
    "think",
    "savememory",
    "collabtoolcall",
    "collabagenttoolcall",
    "enterworktree",
    "exitworktree",
    "listmcpresourcestool",
    "readmcpresourcetool",
    "doomloop",
];

/// Verbs of a tool's name that only read.
const READ_VERBS: &[&str] = &[
    "get", "list", "read", "search", "find", "query", "fetch", "show", "describe", "lookup",
    "count", "inspect", "browse", "extract", "ls", "view", "cat", "grep", "peek",
];

/// Nouns a read-only tool may be named by alone or last (`thread_status`, `whoami`): never
/// with a verb Tamma does not know (`put_status`, `clear_history`).
const READ_NOUNS: &[&str] = &[
    "status",
    "history",
    "info",
    "usage",
    "limits",
    "models",
    "capabilities",
    "guide",
    "whoami",
    "preview",
    "diff",
    "check",
    "checks",
    "details",
    "metadata",
    "schema",
    "logs",
    "version",
    "health",
];

/// Words of a tool's name that change something.
const WRITE_VERBS: &[&str] = &[
    "create",
    "update",
    "delete",
    "set",
    "save",
    "send",
    "post",
    "push",
    "merge",
    "close",
    "write",
    "add",
    "remove",
    "comment",
    "submit",
    "publish",
    "deploy",
    "run",
    "trigger",
    "start",
    "stop",
    "cancel",
    "apply",
    "edit",
    "upload",
    "move",
    "rename",
    "assign",
    "approve",
    "resolve",
    "mark",
    "share",
    "unshare",
    "invite",
    "pin",
    "unpin",
    "archive",
    "unarchive",
    "restore",
    "retire",
    "execute",
    "exec",
    "dispatch",
    "schedule",
    "register",
    "link",
    "unlink",
    "reply",
    "respond",
    "review",
    "switch",
    "launch",
    "transfer",
    "organize",
    "interrupt",
    "rerun",
    "reopen",
    "lock",
    "unlock",
    "fork",
    "clone",
    "import",
    "export",
    "sync",
    "invoke",
    "call",
    "act",
    "navigate",
    "configure",
    "enable",
    "disable",
    "install",
    "uninstall",
    "grant",
    "revoke",
    "accept",
    "reject",
    "decline",
    "redeem",
    "spend",
    "message",
    "notify",
    "email",
    "tweet",
    "put",
    "patch",
    "modify",
    "change",
    "clear",
    "reset",
    "drop",
    "open",
    "replace",
    "destroy",
    "kill",
    "terminate",
    "purge",
    "discard",
    "resize",
    "record",
    "render",
    "pause",
    "resume",
    "snooze",
    "settle",
    "pay",
    "charge",
    "refund",
    "dialog",
    "click",
    "type",
    "press",
    "fill",
    "select",
    "drag",
    "scroll",
    "hover",
    "watch",
    "unwatch",
    "bind",
    "unbind",
    "insert",
    "upsert",
    "append",
    "prepend",
    "commit",
    "tag",
    "label",
    "release",
    "rollback",
    "revert",
    "scale",
    "restart",
    "reboot",
    "attach",
    "detach",
    "connect",
    "disconnect",
    "subscribe",
    "unsubscribe",
    "follow",
    "unfollow",
    "like",
    "react",
    "vote",
    "emit",
    "log",
    "store",
    "persist",
    "generate",
    "build",
    "compile",
    "train",
    "eval",
    "evaluate",
    "do",
    "make",
    "perform",
    "handle",
    "process",
    "queue",
    "enqueue",
    "claim",
    "complete",
    "finish",
    "done",
    "toggle",
    "flag",
    "dismiss",
    "ack",
    "acknowledge",
    "escalate",
];

/// Whether an MCP tool's own name says it only reads (`issue_read`, `list_comments`,
/// `getStatus`): a read verb and no verb that changes anything.
fn reads_only(tool: &str) -> bool {
    let words = name_words(tool);
    let Some(last) = words.last() else {
        return false;
    };
    if words.iter().any(|w| WRITE_VERBS.contains(&w.as_str())) {
        return false;
    }
    words.iter().any(|w| READ_VERBS.contains(&w.as_str())) || READ_NOUNS.contains(&last.as_str())
}

/// A tool's name split into lower-case words: at `_`, `-`, `.`, and at case changes, an
/// upper-case run kept whole (`POSTStatus` → `post`, `status`; `getHTTPInfo` → `get`,
/// `http`, `info`).
fn name_words(name: &str) -> Vec<String> {
    let chars: Vec<char> = name.chars().collect();
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if !c.is_ascii_alphanumeric() {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            continue;
        }
        if c.is_ascii_uppercase() && !word.is_empty() {
            let prev = chars[i - 1];
            let next_lower = chars.get(i + 1).is_some_and(char::is_ascii_lowercase);
            // `aB` starts a word; so does the last capital of a run before lower case
            // (`POSTStatus`: the `S`).
            if prev.is_ascii_lowercase()
                || prev.is_ascii_digit()
                || (prev.is_ascii_uppercase() && next_lower)
            {
                words.push(std::mem::take(&mut word));
            }
        }
        word.push(c.to_ascii_lowercase());
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// How deep nested commands (`sh -c`, `$(…)`) are read before the command counts as outside.
const MAX_DEPTH: usize = 4;

fn command_reaches_outside(command: &str, depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return true;
    }
    let Some(lexed) = lex(command) else {
        // An open quote or substitution: Tamma cannot read it.
        return true;
    };
    lexed
        .subs
        .iter()
        .any(|sub| command_reaches_outside(sub, depth + 1))
        || lexed.segments.iter().enumerate().any(|(i, words)| {
            let bodies: Vec<&str> = lexed
                .heredocs
                .iter()
                .filter(|(s, _)| *s == i)
                .map(|(_, b)| b.as_str())
                .collect();
            words_reach_outside(words, &bodies, depth)
        })
}

/// A command line read as the shell reads it, enough to find the programs it runs.
#[derive(Debug, Default)]
struct Lexed {
    /// Each simple command's words, quotes removed.
    segments: Vec<Vec<String>>,
    /// Commands substituted into words (`$(…)`, backticks), even inside double quotes.
    subs: Vec<String>,
    /// Here-document bodies, by the simple command they feed.
    heredocs: Vec<(usize, String)>,
}

/// Reads `command`. `None` when a quote, a substitution or a backtick is left open.
fn lex(command: &str) -> Option<Lexed> {
    let chars: Vec<char> = command.chars().collect();
    let mut out = Lexed::default();
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    // Here-documents opened on the current line: (delimiter, strip leading tabs, segment).
    // (delimiter, strip leading tabs, quoted, segment).
    let mut pending: Vec<(String, bool, bool, usize)> = Vec::new();
    let mut i = 0;
    macro_rules! end_word {
        () => {
            if in_word {
                words.push(std::mem::take(&mut word));
                in_word = false;
            }
        };
    }
    macro_rules! end_segment {
        () => {
            end_word!();
            if !words.is_empty() {
                out.segments.push(std::mem::take(&mut words));
            }
        };
    }
    while i < chars.len() {
        let c = chars[i];
        match c {
            // A comment runs to the end of its line.
            '#' if !in_word => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            '\'' => {
                in_word = true;
                i += 1;
                loop {
                    match chars.get(i)? {
                        '\'' => break,
                        ch => word.push(*ch),
                    }
                    i += 1;
                }
            }
            '"' => {
                in_word = true;
                i += 1;
                loop {
                    match chars.get(i)? {
                        '"' => break,
                        '\\' => {
                            if let Some(ch) = chars.get(i + 1) {
                                word.push(*ch);
                            }
                            i += 1;
                        }
                        '$' if chars.get(i + 1) == Some(&'(') => {
                            let (sub, end) = substitution(&chars, i + 2)?;
                            out.subs.push(sub);
                            word.push('_');
                            i = end;
                        }
                        '`' => {
                            let (sub, end) = backticks(&chars, i + 1)?;
                            out.subs.push(sub);
                            word.push('_');
                            i = end;
                        }
                        ch => word.push(*ch),
                    }
                    i += 1;
                }
            }
            '\\' => {
                in_word = true;
                if let Some(ch) = chars.get(i + 1) {
                    if *ch != '\n' {
                        word.push(*ch);
                    }
                    i += 1;
                }
            }
            '$' if chars.get(i + 1) == Some(&'(') => {
                let (sub, end) = substitution(&chars, i + 2)?;
                out.subs.push(sub);
                in_word = true;
                word.push('_');
                i = end;
            }
            '`' => {
                let (sub, end) = backticks(&chars, i + 1)?;
                out.subs.push(sub);
                in_word = true;
                word.push('_');
                i = end;
            }
            // A here-string (`<<<`) is a word, not a here-document.
            '<' if chars.get(i + 1) == Some(&'<') && chars.get(i + 2) == Some(&'<') => {
                end_word!();
                i += 3;
                continue;
            }
            '<' if chars.get(i + 1) == Some(&'<') => {
                end_word!();
                i += 2;
                let strip = chars.get(i) == Some(&'-');
                if strip {
                    i += 1;
                }
                while chars.get(i).is_some_and(|c| *c == ' ' || *c == '\t') {
                    i += 1;
                }
                let mut delimiter = String::new();
                // A quoted delimiter (`<<'EOF'`, `<<"EOF"`, `<<\EOF`) keeps its body as
                // text; an unquoted one expands `$(…)` and backticks in it.
                let mut quoted = false;
                while let Some(&ch) = chars.get(i) {
                    if ch.is_whitespace() || matches!(ch, ';' | '&' | '|' | '<' | '>' | '(' | ')') {
                        break;
                    }
                    if matches!(ch, '\'' | '"' | '\\') {
                        quoted = true;
                    } else {
                        delimiter.push(ch);
                    }
                    i += 1;
                }
                pending.push((delimiter, strip, quoted, out.segments.len()));
                continue;
            }
            '\n' => {
                end_segment!();
                i += 1;
                // Each here-document opened on this line takes the lines up to its delimiter.
                for (delimiter, strip, quoted, segment) in std::mem::take(&mut pending) {
                    let mut body = String::new();
                    loop {
                        let start = i;
                        while i < chars.len() && chars[i] != '\n' {
                            i += 1;
                        }
                        let line: String = chars[start..i].iter().collect();
                        i = (i + 1).min(chars.len());
                        // A CRLF line ends at its `\r` too.
                        let line_text = line.strip_suffix('\r').unwrap_or(&line);
                        let line_text = if strip {
                            line_text.trim_start_matches('\t')
                        } else {
                            line_text
                        };
                        if line_text == delimiter || start >= chars.len() {
                            break;
                        }
                        body.push_str(&line);
                        body.push('\n');
                    }
                    if !quoted {
                        expansions(&body, &mut out.subs)?;
                    }
                    out.heredocs.push((segment, body));
                }
                continue;
            }
            ';' | '&' | '|' | '(' | ')' => {
                end_segment!();
            }
            c if c.is_whitespace() => {
                end_word!();
            }
            c => {
                in_word = true;
                word.push(c);
            }
        }
        i += 1;
    }
    if in_word {
        words.push(word);
    }
    if !words.is_empty() {
        out.segments.push(words);
    }
    Some(out)
}

/// The commands an unquoted here-document's body substitutes (`$(…)`, backticks), added to
/// `subs`. `None` when one is left open.
fn expansions(body: &str, subs: &mut Vec<String>) -> Option<()> {
    let chars: Vec<char> = body.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 1,
            '$' if chars.get(i + 1) == Some(&'(') => {
                let (sub, end) = substitution(&chars, i + 2)?;
                subs.push(sub);
                i = end;
            }
            '`' => {
                let (sub, end) = backticks(&chars, i + 1)?;
                subs.push(sub);
                i = end;
            }
            _ => {}
        }
        i += 1;
    }
    Some(())
}

/// The command inside `$(` … `)` starting at `start`, and the index of its `)`.
fn substitution(chars: &[char], start: usize) -> Option<(String, usize)> {
    let mut depth = 1;
    let mut i = start;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 1,
            '\'' => {
                i += 1;
                while chars.get(i)? != &'\'' {
                    i += 1;
                }
            }
            '"' => {
                i += 1;
                while chars.get(i)? != &'"' {
                    if chars[i] == '\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some((chars[start..i].iter().collect(), i));
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// The command inside backticks starting at `start`, and the index of the closing one.
fn backticks(chars: &[char], start: usize) -> Option<(String, usize)> {
    let mut i = start;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 1,
            '`' => return Some((chars[start..i].iter().collect(), i)),
            _ => {}
        }
        i += 1;
    }
    None
}

/// Words that run the next word as the program (`sudo git push`, `env X=1 npm publish`).
const WRAPPERS: &[&str] = &[
    "sudo",
    "env",
    "command",
    "exec",
    "time",
    "nohup",
    "nice",
    "timeout",
    "xargs",
    "doas",
    "stdbuf",
    "caffeinate",
    "watch",
    "retry",
    "unbuffer",
    "chronic",
    "flock",
    "setsid",
];
/// Whether `wrapper`'s option `flag` takes the next word as its value (`sudo -u deploy`,
/// `nice -n 5`, `timeout -k 5 30`, `env -u NAME`, `xargs -I {}`). Per wrapper: `sudo -n`,
/// `env -i` and `xargs -r` take none.
fn wrapper_takes_value(wrapper: &str, flag: &str) -> bool {
    let options: &[&str] = match wrapper {
        "sudo" => &[
            "-u",
            "-g",
            "-h",
            "-p",
            "-C",
            "-U",
            "-r",
            "-t",
            "-D",
            "-R",
            "-T",
            "--user",
            "--group",
            "--host",
            "--prompt",
            "--close-from",
            "--other-user",
            "--role",
            "--type",
            "--chdir",
            "--chroot",
            "--command-timeout",
        ],
        "doas" => &["-u", "-C"],
        "env" => &["-u", "-C", "--unset", "--chdir"],
        "nice" => &["-n", "--adjustment"],
        "timeout" => &["-s", "-k", "--signal", "--kill-after"],
        "xargs" => &[
            "-I",
            "-n",
            "-L",
            "-P",
            "-d",
            "-E",
            "-s",
            "-a",
            "--max-args",
            "--replace",
            "--delimiter",
            "--max-procs",
            "--max-lines",
            "--arg-file",
            "--eof",
            "--max-chars",
        ],
        "stdbuf" => &["-i", "-o", "-e", "--input", "--output", "--error"],
        "watch" => &["-n", "--interval"],
        "caffeinate" => &["-t", "-w"],
        "exec" => &["-a"],
        "time" => &["-f", "-o", "--format", "--output"],
        "flock" => &["-w", "-E", "--timeout", "--conflict-exit-code"],
        _ => &[],
    };
    options.contains(&flag)
}
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "fish", "busybox"];

fn program_name(word: &str) -> String {
    let base = word.rsplit(['/', '\\']).next().unwrap_or(word);
    let base = base.to_ascii_lowercase();
    base.strip_suffix(".exe").map(str::to_owned).unwrap_or(base)
}

/// One simple command's words (with the here-document bodies it is fed).
fn words_reach_outside(words: &[String], heredocs: &[&str], depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return true;
    }
    let mut i = 0;
    // Leading assignments and wrappers with their options.
    while i < words.len() {
        let w = &words[i];
        let is_assignment = w.split_once('=').is_some_and(|(name, _)| {
            !name.is_empty() && name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
        });
        if is_assignment {
            i += 1;
            continue;
        }
        let name = program_name(w);
        if WRAPPERS.contains(&name.as_str()) {
            i += 1;
            while i < words.len() && words[i].starts_with('-') {
                let flag = words[i].as_str();
                // `env -S 'git push'`: the value is itself a command line.
                if name == "env" && (flag == "-S" || flag == "--split-string") {
                    return words
                        .get(i + 1)
                        .is_none_or(|line| command_reaches_outside(line, depth + 1))
                        || words_reach_outside(words.get(i + 2..).unwrap_or(&[]), heredocs, depth);
                }
                if wrapper_takes_value(&name, flag) {
                    i += 1;
                }
                i += 1;
            }
            // `timeout 30s cmd`, `nice 5 cmd`: the duration or priority before the program;
            // `flock /tmp/lock cmd`: the lock file.
            if (matches!(name.as_str(), "timeout" | "nice" | "retry")
                && words
                    .get(i)
                    .is_some_and(|w| w.chars().next().is_some_and(|c| c.is_ascii_digit())))
                || name == "flock"
            {
                i += 1;
            }
            continue;
        }
        break;
    }
    let Some(program) = words.get(i).map(|w| program_name(w)) else {
        return false;
    };
    let args = &words[i + 1..];
    let lower = |s: &str| s.to_ascii_lowercase();
    if SHELLS.contains(&program.as_str()) {
        // `bash -lc 'git push'`: the script is the word after the option holding `c`.
        let script = args
            .iter()
            .position(|a| a.starts_with('-') && !a.starts_with("--") && a.contains('c'))
            .and_then(|p| args.get(p + 1));
        if let Some(script) = script {
            return command_reaches_outside(script, depth + 1);
        }
        // `bash <<EOF … EOF`: the body is the script. `bash script.sh` runs a script file,
        // judged like `./script.sh`: by what it is called, not what it holds.
        return heredocs
            .iter()
            .any(|body| command_reaches_outside(body, depth + 1));
    }
    if program == "cmd" {
        // `cmd /c "git push"`: what follows /c or /k is the command.
        return match args
            .iter()
            .position(|a| matches!(lower(a).as_str(), "/c" | "/k" | "/r"))
        {
            Some(p) => command_reaches_outside(&args[p + 1..].join(" "), depth + 1),
            None => false,
        };
    }
    if matches!(program.as_str(), "powershell" | "pwsh") {
        let mut it = args.iter();
        while let Some(a) = it.next() {
            match lower(a).as_str() {
                "-command" | "-c" | "-cmd" | "/command" | "/c" => {
                    let rest: Vec<&str> = it.map(String::as_str).collect();
                    return command_reaches_outside(&rest.join(" "), depth + 1);
                }
                // An encoded command: unseen.
                "-encodedcommand" | "-e" | "-ec" | "-enc" => return true,
                _ => {}
            }
        }
        return false;
    }
    if program == "eval" {
        return command_reaches_outside(&args.join(" "), depth + 1);
    }
    let positional: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .filter(|a| !a.starts_with('-') && !a.starts_with('+'))
        .collect();
    // The first positional that is one of `known` (a subcommand after options and their
    // values: `kubectl -n prod apply`, `npm --workspace pkg publish`, `cargo +nightly publish`).
    let sub = |known: &[&str]| positional.iter().copied().find(|w| known.contains(w));
    let verb = |writes: &[&str], reads: &[&str]| -> bool {
        sub(&[writes, reads].concat()).is_some_and(|w| writes.contains(&w))
    };
    let has = |names: &[&str]| args.iter().any(|a| names.contains(&a.as_str()));
    let has_prefix = |prefixes: &[&str]| {
        args.iter()
            .any(|a| prefixes.iter().any(|p| a.starts_with(p)))
    };
    match program.as_str() {
        "git" => {
            verb(
                &["push", "send-email", "request-pull"],
                &[
                    "status",
                    "diff",
                    "add",
                    "commit",
                    "log",
                    "fetch",
                    "pull",
                    "checkout",
                    "switch",
                    "branch",
                    "merge",
                    "rebase",
                    "reset",
                    "stash",
                    "show",
                    "tag",
                    "remote",
                    "config",
                    "clone",
                    "init",
                    "rev-parse",
                    "ls-files",
                    "grep",
                    "blame",
                    "worktree",
                    "cherry-pick",
                    "restore",
                    "rm",
                    "mv",
                    "apply",
                    "am",
                    "format-patch",
                    "describe",
                    "notes",
                    "submodule",
                    "clean",
                    "bisect",
                    "reflog",
                    "shortlog",
                    "gc",
                    "fsck",
                    "rev-list",
                    "cat-file",
                    "ls-tree",
                    "merge-base",
                    "symbolic-ref",
                    "update-index",
                    "show-ref",
                    "for-each-ref",
                    "check-ignore",
                    "range-diff",
                    "revert",
                    "help",
                    "version",
                ],
            ) || (sub(&["svn"]).is_some() && has(&["dcommit"]))
                || (sub(&["lfs"]).is_some() && positional.contains(&"push"))
        }
        "gh" => gh_reaches_outside(args),
        "glab" | "hub" | "tea" => !matches!(
            positional.get(1).copied().unwrap_or(""),
            "view" | "list" | "ls" | "status" | "diff" | "checkout" | "clone" | "browse" | ""
        ),
        "curl" => curl_sends(args),
        "wget" => {
            has_prefix(&["--post-data", "--post-file", "--body-data", "--body-file"])
                || args
                    .windows(2)
                    .any(|w| w[0] == "--method" && !w[1].eq_ignore_ascii_case("get"))
                || (has_prefix(&["--method="]) && !has(&["--method=GET", "--method=get"]))
        }
        "http" | "https" | "xh" | "xhs" => positional.first().is_some_and(|m| {
            matches!(
                m.to_ascii_uppercase().as_str(),
                "POST" | "PUT" | "PATCH" | "DELETE"
            )
        }),
        "npm" | "pnpm" | "yarn" | "bun" | "npx" => verb(
            &[
                "publish",
                "unpublish",
                "deprecate",
                "dist-tag",
                "owner",
                "access",
                "team",
                "token",
                "adduser",
                "login",
            ],
            &[
                "install",
                "i",
                "ci",
                "add",
                "remove",
                "rm",
                "uninstall",
                "run",
                "run-script",
                "test",
                "t",
                "exec",
                "x",
                "dlx",
                "build",
                "ls",
                "list",
                "view",
                "info",
                "why",
                "outdated",
                "audit",
                "pack",
                "start",
                "init",
                "create",
                "update",
                "up",
                "link",
                "prune",
                "dedupe",
                "rebuild",
                "config",
                "cache",
                "version",
                "help",
                "lint",
                "format",
                "fmt",
                "dev",
                "workspace",
                "workspaces",
                "tsc",
                "vitest",
                "jest",
            ],
        ),
        "cargo" => verb(
            &["publish", "yank", "owner", "login"],
            &[
                "build",
                "b",
                "check",
                "c",
                "test",
                "t",
                "run",
                "r",
                "fmt",
                "clippy",
                "doc",
                "bench",
                "tree",
                "metadata",
                "update",
                "add",
                "remove",
                "rm",
                "install",
                "new",
                "init",
                "clean",
                "fix",
                "search",
                "package",
                "vendor",
                "fetch",
                "generate-lockfile",
                "locate-project",
                "nextest",
                "llvm-cov",
                "expand",
                "deny",
                "audit",
                "help",
                "version",
            ],
        ),
        "twine" | "flit" => verb(&["upload", "publish"], &["check", "build"]),
        "poetry" | "uv" | "hatch" | "pdm" => verb(
            &["publish"],
            &[
                "install", "add", "remove", "run", "build", "lock", "sync", "pip", "venv", "show",
                "check", "init", "new", "export", "tool", "version", "tree",
            ],
        ),
        "gem" => verb(
            &["push", "yank", "owner", "signin"],
            &[
                "install",
                "build",
                "list",
                "uninstall",
                "query",
                "search",
                "env",
            ],
        ),
        "docker" | "podman" | "nerdctl" => {
            verb(
                &["push"],
                &[
                    "build", "run", "ps", "images", "pull", "exec", "logs", "inspect", "rm", "rmi",
                    "stop", "start", "compose", "tag", "save", "load", "cp", "volume", "network",
                    "system", "info", "version", "login", "context",
                ],
            ) || (sub(&["buildx", "build", "push", "manifest"]) == Some("buildx")
                && has(&["--push"]))
                || (sub(&["manifest"]).is_some() && positional.contains(&"push"))
        }
        "kubectl" | "oc" => verb(
            &[
                "apply",
                "create",
                "delete",
                "patch",
                "replace",
                "scale",
                "rollout",
                "set",
                "edit",
                "label",
                "annotate",
                "expose",
                "run",
                "exec",
                "cordon",
                "drain",
                "taint",
                "autoscale",
                "cp",
                "uncordon",
            ],
            &[
                "get",
                "describe",
                "logs",
                "explain",
                "top",
                "version",
                "api-resources",
                "api-versions",
                "config",
                "diff",
                "auth",
                "cluster-info",
                "events",
                "wait",
                "port-forward",
                "proxy",
            ],
        ),
        "helm" => verb(
            &[
                "install",
                "upgrade",
                "uninstall",
                "delete",
                "rollback",
                "push",
            ],
            &[
                "list",
                "ls",
                "status",
                "get",
                "template",
                "lint",
                "show",
                "search",
                "repo",
                "dependency",
                "dep",
                "package",
                "pull",
                "history",
                "diff",
                "version",
                "env",
            ],
        ),
        "terraform" | "tofu" | "terragrunt" => {
            verb(
                &["apply", "destroy", "import", "taint", "untaint"],
                &[
                    "plan",
                    "init",
                    "validate",
                    "fmt",
                    "show",
                    "output",
                    "providers",
                    "graph",
                    "version",
                    "workspace",
                    "console",
                    "state",
                    "get",
                    "test",
                ],
            ) || (sub(&["state"]).is_some()
                && positional
                    .iter()
                    .any(|w| matches!(*w, "rm" | "mv" | "push" | "replace-provider")))
        }
        "pulumi" => verb(
            &["up", "destroy", "import", "refresh", "cancel"],
            &[
                "preview", "stack", "config", "whoami", "login", "version", "about", "logs",
            ],
        ),
        "aws" | "gcloud" | "az" | "gsutil" | "doctl" | "linode-cli" => positional.iter().any(|w| {
            [
                "create",
                "delete",
                "put",
                "update",
                "deploy",
                "set",
                "remove",
                "start",
                "stop",
                "terminate",
                "invoke",
                "publish",
                "send",
                "attach",
                "detach",
                "modify",
                "run",
                "submit",
                "import",
                "restore",
                "reboot",
                "tag",
                "untag",
            ]
            .iter()
            .any(|v| w.starts_with(v) || w.contains(&format!("-{v}")))
                || matches!(*w, "cp" | "mv" | "rm" | "sync" | "rb" | "mb")
        }),
        "vercel" | "now" => !matches!(
            positional.first().copied().unwrap_or(""),
            "ls" | "list"
                | "inspect"
                | "logs"
                | "whoami"
                | "login"
                | "dev"
                | "build"
                | "pull"
                | "help"
        ),
        "netlify" => sub(&[
            "deploy",
            "env:set",
            "env:unset",
            "sites:create",
            "sites:delete",
        ])
        .is_some(),
        "wrangler" => {
            sub(&["deploy", "publish", "delete", "rollback"]).is_some()
                || (positional.iter().any(|w| {
                    w.starts_with("kv")
                        || w.starts_with("r2")
                        || w.starts_with("d1")
                        || *w == "secret"
                        || *w == "queues"
                }) && positional.iter().any(|w| {
                    matches!(
                        *w,
                        "put" | "delete" | "create" | "execute" | "bulk" | "migrations"
                    )
                }))
        }
        "fly" | "flyctl" => {
            sub(&[
                "deploy", "launch", "destroy", "secrets", "scale", "apps", "machine", "volumes",
            ])
            .is_some()
                && !positional
                    .iter()
                    .any(|w| matches!(*w, "list" | "ls" | "show" | "status"))
        }
        "firebase" => positional
            .iter()
            .any(|w| w.starts_with("deploy") || w.contains(":delete") || w.contains(":set")),
        "heroku" => !matches!(
            positional.first().copied().unwrap_or(""),
            "logs" | "ps" | "info" | "apps" | "config" | "login" | "auth:whoami" | ""
        ),
        "railway" => sub(&["up", "deploy", "down", "delete", "variables"]).is_some(),
        "supabase" => {
            (sub(&["db"]).is_some() && positional.iter().any(|w| matches!(*w, "push" | "reset")))
                || (sub(&["functions"]).is_some() && positional.contains(&"deploy"))
                || sub(&["secrets"]).is_some()
        }
        "prisma" => {
            (sub(&["migrate"]).is_some() && positional.contains(&"deploy"))
                || (sub(&["db"]).is_some() && positional.contains(&"push"))
        }
        "ssh" | "scp" | "sftp" | "mosh" | "telnet" | "ftp" | "lftp" | "sshpass" => true,
        "rsync" => positional
            .iter()
            .any(|w| w.contains(':') && !w.starts_with('/') && !w.starts_with('.')),
        "sendmail" | "mail" | "mailx" | "mutt" | "msmtp" => true,
        "nc" | "ncat" | "socat" => true,
        _ => false,
    }
}

/// `gh`'s command groups.
const GH_GROUPS: &[&str] = &[
    "pr",
    "issue",
    "release",
    "repo",
    "gist",
    "label",
    "secret",
    "variable",
    "workflow",
    "run",
    "project",
    "cache",
    "ruleset",
    "codespace",
    "ssh-key",
    "gpg-key",
    "org",
    "api",
    "auth",
    "config",
    "help",
    "version",
    "completion",
    "search",
    "browse",
    "status",
    "alias",
    "extension",
    "ext",
    "attestation",
    "copilot",
];
/// `gh` actions that only read.
const GH_READS: &[&str] = &[
    "view", "list", "ls", "status", "diff", "checks", "checkout", "co", "clone", "download",
    "watch", "browse", "search", "help", "verify",
];
/// `gh` actions that change something.
const GH_WRITES: &[&str] = &[
    "create",
    "merge",
    "close",
    "reopen",
    "edit",
    "comment",
    "review",
    "ready",
    "delete",
    "upload",
    "rename",
    "archive",
    "unarchive",
    "fork",
    "set",
    "remove",
    "add",
    "enable",
    "disable",
    "run",
    "rerun",
    "cancel",
    "lock",
    "unlock",
    "transfer",
    "pin",
    "unpin",
    "develop",
    "sync",
    "update-branch",
    "revert",
    "deploy-key",
    "link",
    "unlink",
    "copy",
    "mark-template",
    "item-add",
    "item-create",
    "item-edit",
    "item-delete",
    "item-archive",
    "field-create",
    "field-delete",
    "import",
    "clone-labels",
];

fn gh_reaches_outside(args: &[String]) -> bool {
    // Options that take a value: `-R o/r`, `--repo o/r`, `--hostname h`.
    let mut positional: Vec<&str> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if matches!(
            a.as_str(),
            "-R" | "--repo" | "--hostname" | "-H" | "--jq" | "-q" | "-t" | "--template"
        ) {
            it.next();
        } else if !a.starts_with('-') {
            positional.push(a);
        }
    }
    let Some(group_at) = positional.iter().position(|w| GH_GROUPS.contains(w)) else {
        // Not a command Tamma knows.
        return !positional.is_empty();
    };
    let group = positional[group_at];
    match group {
        "auth" | "config" | "help" | "version" | "completion" | "search" | "browse" | "status"
        | "alias" | "extension" | "ext" | "attestation" | "copilot" => false,
        "api" => {
            let method = args.windows(2).find_map(|w| {
                (w[0] == "-X" || w[0] == "--method").then(|| w[1].to_ascii_uppercase())
            });
            let attached = args.iter().find_map(|a| {
                a.strip_prefix("--method=")
                    .or_else(|| a.strip_prefix("-X").filter(|m| !m.is_empty()))
                    .map(str::to_ascii_uppercase)
            });
            let sends_fields = args.iter().any(|a| {
                matches!(
                    a.as_str(),
                    "-f" | "-F" | "--field" | "--raw-field" | "--input"
                ) || a.starts_with("--field=")
                    || a.starts_with("--raw-field=")
                    || a.starts_with("--input=")
            });
            match method.or(attached) {
                Some(m) => m != "GET" && m != "HEAD",
                None => sends_fields,
            }
        }
        _ => {
            let action = positional[group_at + 1..]
                .iter()
                .find(|w| GH_READS.contains(w) || GH_WRITES.contains(w));
            // An action Tamma does not know counts as a change.
            action.is_none_or(|w| !GH_READS.contains(w))
        }
    }
}

/// `curl`'s short options that take a value (attached or in the next word).
const CURL_VALUE_SHORT: &str = "AbcCdDeEFHKmoPQrtTuUwxXyYz";

fn curl_sends(args: &[String]) -> bool {
    let sends_method = |m: &str| !m.eq_ignore_ascii_case("get") && !m.eq_ignore_ascii_case("head");
    let mut iter = args.iter();
    while let Some(a) = iter.next() {
        let a = a.as_str();
        if let Some(long) = a.strip_prefix("--") {
            let (name, value) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (long, None),
            };
            if name == "request" {
                let m = value.map(str::to_owned).or_else(|| iter.next().cloned());
                if m.is_none_or(|m| sends_method(&m)) {
                    return true;
                }
            } else if name.starts_with("data")
                || name.starts_with("form")
                || name == "json"
                || name == "upload-file"
            {
                return true;
            }
            continue;
        }
        let Some(flags) = a.strip_prefix('-').filter(|f| !f.is_empty()) else {
            continue;
        };
        // A cluster of short options (`-sSd@body`, `-XPOST`, `-Tfile`): letters until one
        // that takes a value, which is the rest of the word or the next word.
        for (at, c) in flags.char_indices() {
            if !CURL_VALUE_SHORT.contains(c) {
                continue;
            }
            let rest = &flags[at + c.len_utf8()..];
            match c {
                'd' | 'F' | 'T' => return true,
                'X' => {
                    let m = if rest.is_empty() {
                        iter.next().cloned()
                    } else {
                        Some(rest.to_owned())
                    };
                    if m.is_none_or(|m| sends_method(&m)) {
                        return true;
                    }
                }
                _ => {
                    if rest.is_empty() {
                        iter.next();
                    }
                }
            }
            break;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn outside(command: &str) -> bool {
        reaches_outside(
            "Bash",
            Some(ToolSet::Claude),
            &json!({ "command": command }),
        )
    }

    #[test]
    fn calls_that_change_something_outside_count() {
        let mut wrong = Vec::new();
        for c in [
            "git push",
            "git push origin HEAD:main --force-with-lease",
            "git -C repo push",
            "git -c core.x=1 push",
            "cd repo && git add . && git commit -m x && git push -u origin step",
            "sudo -u deploy git push",
            "GIT_SSH_COMMAND=ssh git push",
            "bash -lc 'git push origin main'",
            "sh -c \"npm publish\"",
            "echo $(git push)",
            // Substitutions inside double quotes.
            "\"$(gh pr create --fill)\"",
            "PR_URL=\"$(gh pr create --fill)\"",
            "RESP=\"$(curl -X POST https://api.example.com -d '{}')\"",
            "echo \"$(git push)\"",
            "echo \"`git push`\"",
            // Options with values and toolchains before the subcommand.
            "kubectl -n prod apply -f k.yaml",
            "helm -n prod upgrade x chart",
            "pnpm -F @app/web publish",
            "npm --workspace pkg publish",
            "docker --context prod push img",
            "cargo +nightly publish",
            "cargo --manifest-path x/Cargo.toml publish",
            // Wrappers and Windows shells.
            "timeout 30s git push",
            "timeout 2m gh pr create",
            "xargs -I {} git push",
            "cmd /c \"git push\"",
            "powershell -Command \"git push\"",
            "pwsh -c \"git push\"",
            "bash <<'EOF'\ngit push\nEOF",
            "gh pr create --fill",
            "gh pr merge 9 --squash",
            "gh pr comment 9 --body hi",
            "gh issue close 3",
            "gh release create v1",
            "gh api -X POST repos/o/r/issues",
            "gh api --method=DELETE repos/o/r",
            "gh api repos/o/r/issues -f title=x",
            "gh workflow run ci.yml",
            "curl -X POST https://x.test",
            "curl -XPUT https://x.test",
            "curl --request=DELETE https://x.test",
            "curl -d a=1 https://x.test",
            "curl -sSd @body.json https://x.test",
            "curl -sSd@body.json https://x",
            "curl -sSd'a=1' https://x",
            "curl -Tfile.bin https://x",
            "curl --json '{}' https://x.test",
            "curl -F f=@a https://x.test",
            "wget --post-data=a https://x.test",
            "http POST https://x.test a=1",
            "npm publish",
            "pnpm publish --access public",
            "cargo publish -p x",
            "twine upload dist/*",
            "docker push img",
            "docker buildx build --push .",
            "kubectl apply -f k.yaml",
            "helm upgrade x chart",
            "terraform apply -auto-approve",
            "aws s3 cp a s3://b/a",
            "gcloud run deploy svc",
            "vercel --prod",
            "wrangler deploy",
            "fly deploy",
            "firebase deploy",
            "ssh host 'rm -rf /tmp/x'",
            "scp a host:b",
            "rsync -a dist/ host:/srv",
            "nc host 25",
            "git push 'unterminated",
            "echo \"$(git push\"",
        ] {
            if !outside(c) {
                wrong.push(c);
            }
        }
        assert!(wrong.is_empty(), "not counted as outside: {wrong:#?}");
        let argv = |parts: &[&str]| reaches_outside("shell", None, &json!({ "command": parts }));
        assert!(argv(&["bash", "-lc", "git push origin main"]));
        assert!(argv(&["git", "push"]));
        assert!(reaches_outside("Bash", None, &json!({"cmd": "git push"})));
    }

    #[test]
    fn reads_and_worktree_work_do_not_count() {
        let mut wrong = Vec::new();
        for c in [
            "cargo test",
            "git status",
            "git diff --stat",
            "git add -A && git commit -m wip",
            "git commit -m 'do not push yet'",
            "git fetch origin",
            "git pull --ff-only",
            "git log --oneline | head -5",
            "git remote -v",
            "git checkout -b step-2",
            "gh pr view 9 --json state",
            "gh --repo o/r pr view 9",
            "gh pr -R o/r view 9",
            "gh pr diff 9",
            "gh pr checks 9",
            "gh run view 1 --log",
            "gh issue list",
            "gh api repos/o/r/pulls",
            "gh api -X GET repos/o/r",
            "gh auth status",
            "curl -sS https://example.com/health",
            "curl -fsSL https://x.test -o out",
            "curl -sSo out.json https://x.test",
            "wget https://x.test/file",
            "npm install",
            "npm run build",
            "npm run publish-docs",
            "pnpm test",
            "cargo build --release",
            "cargo +nightly fmt",
            "cargo run --bin publish",
            "docker build -t img .",
            "kubectl get pods -n prod",
            "terraform plan",
            "aws s3 ls",
            "rsync -a src/ dst/",
            "echo 'git push is not run here'",
            "grep -r 'git push' docs",
            "ls -la",
            "# don't fail fast\ncargo test",
            "cargo test # it's fine",
            "cat <<EOF > notes.md\ndon't push yet\nEOF\ncargo test",
            "timeout 30s cargo test",
            "cmd /c \"cargo test\"",
        ] {
            if outside(c) {
                wrong.push(c);
            }
        }
        assert!(wrong.is_empty(), "counted as outside: {wrong:#?}");
        let argv = |parts: &[&str]| reaches_outside("shell", None, &json!({ "command": parts }));
        assert!(!argv(&["git", "commit", "-m", "don't"]));
        assert!(!argv(&["rg", "it's", "src"]));
        assert!(!argv(&["bash", "-lc", "cargo test"]));
    }

    #[test]
    fn tools_are_judged_by_name() {
        let tool = |name: &str, set: Option<ToolSet>| reaches_outside(name, set, &json!({}));
        let claude = Some(ToolSet::Claude);
        let mut wrong = Vec::new();
        for (name, set) in [
            ("mcp__tamma__tamma_git_push", claude),
            ("mcp__tamma__tamma_issue_update", claude),
            ("mcp__tamma__tamma_thread_send", claude),
            ("mcp__github__create_pull_request", claude),
            ("mcp__linear__save_issue", claude),
            ("mcp__github__get_or_create_label", claude),
            ("mcp:github/create_issue", Some(ToolSet::Codex)),
            ("RemoteTrigger", claude),
            ("CronCreate", claude),
            ("CronDelete", claude),
            ("SendMessage", claude),
            ("Skill", claude),
            ("SlashCommand", claude),
            ("ScheduleWakeup", claude),
            ("dynamic_tool", Some(ToolSet::Codex)),
            ("other: Deploy", Some(ToolSet::Acp)),
            ("execute: run it", Some(ToolSet::Acp)),
            ("something_new", None),
        ] {
            if !tool(name, set) {
                wrong.push(name);
            }
        }
        assert!(wrong.is_empty(), "not counted as outside: {wrong:#?}");
        assert!(reaches_outside(
            "mcp_tool_call",
            Some(ToolSet::Codex),
            &json!({"server": "github", "tool": "merge_pull_request"})
        ));
        for (name, set) in [
            ("Read", claude),
            ("Edit", claude),
            ("MultiEdit", claude),
            ("Write", claude),
            ("NotebookEdit", claude),
            ("Glob", claude),
            ("Grep", claude),
            ("WebFetch", claude),
            ("WebSearch", claude),
            ("TodoWrite", claude),
            ("Task", claude),
            ("mcp__tamma__tamma_issue_read", claude),
            ("mcp__github__list_pull_requests", claude),
            ("mcp__linear__get_issue", claude),
            ("mcp__tamma__thread_status", claude),
            ("mcp__tamma__thread_history", claude),
            ("mcp:github/search_code", Some(ToolSet::Codex)),
            ("apply_patch", Some(ToolSet::Codex)),
            ("file_change", Some(ToolSet::Codex)),
            ("web_search", Some(ToolSet::Codex)),
            ("read", Some(ToolSet::OpenCode)),
            ("edit", Some(ToolSet::Pi)),
            ("read: lib.rs", Some(ToolSet::Acp)),
            ("edit: lib.rs", Some(ToolSet::Acp)),
            ("read_file", None),
            ("replace", None),
        ] {
            if tool(name, set) {
                wrong.push(name);
            }
        }
        assert!(wrong.is_empty(), "counted as outside: {wrong:#?}");
        assert!(!reaches_outside(
            "mcp_tool_call",
            Some(ToolSet::Codex),
            &json!({"server": "github", "tool": "get_pull_request"})
        ));
    }

    #[test]
    fn r2_review_cases_count_as_outside() {
        let claude = Some(ToolSet::Claude);
        let mut wrong = Vec::new();
        // B1: a tool that carries a command but is not a local shell is judged by its name.
        for (name, set, input) in [
            (
                "mcp__ssh__exec_remote",
                claude,
                json!({"host": "prod", "command": "ls"}),
            ),
            (
                "mcp:k8s/pod_exec",
                Some(ToolSet::Codex),
                json!({"command": ["sh", "-c", "ls"]}),
            ),
            (
                "other: remote_exec",
                Some(ToolSet::Acp),
                json!({"command": "ls"}),
            ),
            ("RemoteTrigger", claude, json!({"cmd": "ls"})),
            ("Bash", claude, json!({})),
        ] {
            if !reaches_outside(name, set, &input) {
                wrong.push(name.to_owned());
            }
        }
        // B2-B4: tool names.
        for name in [
            "mcp__x__POSTStatus",
            "mcp__x__DELETEView",
            "mcp__x__CREATEList",
            "mcp__x__UPDATEHistory",
            "mcp__t3-code__preview_open",
            "mcp__t3-code__preview_resize",
            "mcp__foo__put_status",
            "mcp__foo__clear_history",
            "mcp__foo__reset_limits",
            "mcp__foo__patch_info",
            "mcp__foo__find_and_replace",
            "mcp__foo__get_and_kill",
            "mcp__foo__status_frobnicate",
            "mcp__srv__delete__get",
            "mcp__malformed",
            "mcp:malformed",
        ] {
            if !reaches_outside(name, claude, &json!({})) {
                wrong.push(name.to_owned());
            }
        }
        // B5-B7: commands.
        for c in [
            "cat <<EOF\n$(git push)\nEOF",
            "cat <<EOF\n`gh pr create --fill`\nEOF",
            "cat <<-EOF\n\t$(git push)\n\tEOF",
            "cat <<EOF\r\nhello\r\nEOF\r\ngit push",
            "sudo -n git push",
            "sudo -E git push",
            "sudo -S git push",
            "env -i git push",
            "env -S 'git push'",
            "xargs -r git push",
            "flock /tmp/l git push",
        ] {
            if !outside(c) {
                wrong.push(c.to_owned());
            }
        }
        assert!(wrong.is_empty(), "not counted as outside: {wrong:#?}");
    }

    #[test]
    fn r2_review_cases_that_stay_inside() {
        let claude = Some(ToolSet::Claude);
        let mut wrong = Vec::new();
        for name in [
            "mcp__x__getHTTPInfo",
            "mcp__x__GETStatus",
            "mcp__tamma__thread_status",
            "mcp__srv__issue__get",
        ] {
            if reaches_outside(name, claude, &json!({})) {
                wrong.push(name.to_owned());
            }
        }
        for c in [
            "cat <<'EOF'\n$(git push)\nEOF",
            "cat <<\"EOF\"\n`git push`\nEOF",
            "cat <<\\EOF\n$(git push)\nEOF",
            "cat <<EOF\r\nhello\r\nEOF\r\ncargo test",
            "sudo -u deploy cargo test",
            "xargs -I {} cargo test",
        ] {
            if outside(c) {
                wrong.push(c.to_owned());
            }
        }
        assert!(wrong.is_empty(), "counted as outside: {wrong:#?}");
        assert_eq!(name_words("POSTStatus"), ["post", "status"]);
        assert_eq!(name_words("getHTTPInfo"), ["get", "http", "info"]);
        assert_eq!(name_words("issue_read"), ["issue", "read"]);
    }

    #[test]
    fn only_a_file_really_in_the_folder_surely_stays_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        for folder in ["src", ".git/hooks"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        for file in ["project/src/a.rs", "project/.git/hooks/x", "b.rs"] {
            std::fs::write(dir.path().join(file), "x").unwrap();
        }
        let file = |tool: &str, path: std::path::PathBuf| {
            stays_in(&root, tool, &json!({"file_path": path}))
        };
        for tool in ["Read", "Write", "Edit", "MultiEdit"] {
            assert!(file(tool, root.join("src/a.rs")), "{tool}");
            assert!(file(tool, "src/a.rs".into()), "{tool}");
            assert!(!file(tool, dir.path().join("b.rs")), "{tool}");
            assert!(!file(tool, "../b.rs".into()), "{tool}");
            assert!(!file(tool, root.join(".git/hooks/x")), "{tool}");
            assert!(!file(tool, root.join("none.rs")), "{tool}");
            assert!(!stays_in(&root, tool, &json!({})), "{tool}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path(), root.join("link")).unwrap();
            assert!(!file("Write", root.join("link/b.rs")));
        }
        assert!(stays_in(&root, "TodoWrite", &json!({})));
        for tool in ["Bash", "WebFetch", "Agent", "Skill", "mcp__x__read", "New"] {
            let input = json!({"command": "ls", "file_path": root.join("src/a.rs")});
            assert!(!stays_in(&root, tool, &input), "{tool}");
        }
    }
}
