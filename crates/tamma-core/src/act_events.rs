//! Act events: the record of what an agent or Tamma did, never what it saw or wrote.
//!
//! This module is the single source of truth for the `ACT.*` event family. The contract in
//! prose, with every field, is `docs/spec/ACT-EVENTS.md`; the two must change together.
//!
//! The rule: every action (a tool call of any provider's agent, or something Tamma does in a
//! run's checkout) is an event that names the act — the action id, the program, the path, the
//! commit sha — and never carries content: no command output, file contents, diffs, request or
//! response bodies, prompts, query strings or environment values. Sizes stand in for content.
//! No stored event names a network host: command lines show `[HOST]`, and a web fetch records
//! only its scheme and the class of its target (loopback, LAN, public, …).
//!
//! Every act event carries `actionId`, `level`, `decision`, `workflowId`, `threadId`, `turnId`
//! and `toolCallId` in its payload (the last is `null` for what a turn's end observes), and is
//! tagged `workflowId`, `threadId` and `turnId` (plus `projectId` when known), so a thread's own
//! acts are one tag query.

use std::path::Path;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

/// A tool call started (any provider, any tool).
pub const TOOL_STARTED: &str = "ACT.TOOL.STARTED";
/// A tool call ended: status, duration, sizes, exit code, decision.
pub const TOOL_COMPLETED: &str = "ACT.TOOL.COMPLETED";
/// Files in the checkout changed during one tool call (or by a turn's end), read from the
/// worktree itself: catches edits made by shell commands too.
pub const FILES_CHANGED: &str = "ACT.FILES.CHANGED";
/// One new commit on a branch of the checkout.
pub const GIT_COMMITTED: &str = "ACT.GIT.COMMITTED";
pub const GIT_BRANCH_CREATED: &str = "ACT.GIT.BRANCH_CREATED";
pub const GIT_BRANCH_DELETED: &str = "ACT.GIT.BRANCH_DELETED";
pub const GIT_BRANCH_SWITCHED: &str = "ACT.GIT.BRANCH_SWITCHED";
pub const GIT_MERGED: &str = "ACT.GIT.MERGED";
pub const GIT_REBASED: &str = "ACT.GIT.REBASED";
pub const GIT_RESET: &str = "ACT.GIT.RESET";
pub const GIT_TAGGED: &str = "ACT.GIT.TAGGED";
pub const GIT_STASHED: &str = "ACT.GIT.STASHED";
pub const GIT_FETCHED: &str = "ACT.GIT.FETCHED";
pub const GIT_PULLED: &str = "ACT.GIT.PULLED";
pub const GIT_PUSHED: &str = "ACT.GIT.PUSHED";
pub const GIT_WORKTREE_ADDED: &str = "ACT.GIT.WORKTREE_ADDED";
pub const GIT_WORKTREE_REMOVED: &str = "ACT.GIT.WORKTREE_REMOVED";
/// The provider's session for a turn started (new or resumed).
pub const SESSION_STARTED: &str = "ACT.SESSION.STARTED";
/// A turn's session ended (completed, failed or cut off).
pub const SESSION_ENDED: &str = "ACT.SESSION.ENDED";
/// The MCP servers Tamma configured for a turn (names and transport only).
pub const MCP_CONFIGURED: &str = "ACT.MCP.CONFIGURED";
/// The MCP servers the provider reported and their status (connected, failed, needs sign-in).
pub const MCP_STATUS: &str = "ACT.MCP.STATUS";
/// Plugins, skills, slash commands and sub-agents the provider reported loaded for a session.
pub const PLUGINS_LOADED: &str = "ACT.PLUGINS.LOADED";
/// The OS sandbox for a turn was set up (profile and what it allows).
pub const SANDBOX_CREATED: &str = "ACT.SANDBOX.CREATED";
/// A command ran with the sandbox turned off, and the decision that allowed it.
pub const SANDBOX_BYPASSED: &str = "ACT.SANDBOX.BYPASSED";
/// The turn's sandbox was torn down.
pub const SANDBOX_REMOVED: &str = "ACT.SANDBOX.REMOVED";
/// Tamma itself started a program (its own git, a check, a dev server, a helper), outside any
/// agent's tool call. Recorded by [`crate::process::Cmd`] and the git runner.
pub const PROCESS_STARTED: &str = "ACT.PROCESS.STARTED";
/// Some of Tamma's own acts couldn't be recorded (no store yet, a full queue, a failed append):
/// how many, and why. Written once the store takes events again ([`crate::act_own`]).
pub const ACTS_DROPPED: &str = "ACT.ACTS.DROPPED";

/// Every act event type, for filters and the contract test.
pub const ALL_TYPES: &[&str] = &[
    TOOL_STARTED,
    TOOL_COMPLETED,
    FILES_CHANGED,
    GIT_COMMITTED,
    GIT_BRANCH_CREATED,
    GIT_BRANCH_DELETED,
    GIT_BRANCH_SWITCHED,
    GIT_MERGED,
    GIT_REBASED,
    GIT_RESET,
    GIT_TAGGED,
    GIT_STASHED,
    GIT_FETCHED,
    GIT_PULLED,
    GIT_PUSHED,
    GIT_WORKTREE_ADDED,
    GIT_WORKTREE_REMOVED,
    SESSION_STARTED,
    SESSION_ENDED,
    MCP_CONFIGURED,
    MCP_STATUS,
    PLUGINS_LOADED,
    SANDBOX_CREATED,
    SANDBOX_BYPASSED,
    SANDBOX_REMOVED,
    PROCESS_STARTED,
    ACTS_DROPPED,
];

/// Tag keys every act event carries (`projectId` too, when the turn has one).
pub const TAG_WORKFLOW: &str = crate::event::tag_keys::WORKFLOW_ID;
pub const TAG_THREAD: &str = "threadId";
pub const TAG_TURN: &str = "turnId";
pub const TAG_PROJECT: &str = crate::event::tag_keys::PROJECT_ID;

/// Payload fields every act event carries.
pub const REQUIRED_FIELDS: &[&str] = &[
    "actionId",
    "level",
    "decision",
    "workflowId",
    "threadId",
    "turnId",
    "toolCallId",
];

/// Most paths listed in one event; the rest are counted in `more`.
pub const MAX_PATHS: usize = 50;
/// Most items in any other list (commits, servers, plugins); the rest are counted.
pub const MAX_ITEMS: usize = 50;
/// Longest redacted command line kept.
pub const MAX_COMMAND_CHARS: usize = 300;
/// Longest name, path, ref or subject line kept.
pub const MAX_NAME_CHARS: usize = 200;

/// Payload keys that would carry content. No act event may have one, at any depth.
pub const CONTENT_KEYS: &[&str] = &[
    "stdout",
    "stderr",
    "output",
    "body",
    "diff",
    "patch",
    "content",
    "contents",
    "text",
    "env",
    "environment",
    "input",
    "arguments",
    "result",
    "query",
    "prompt",
    "old_string",
    "new_string",
    "message",
];

/// How a governed action was allowed or stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Ran without asking anyone: Tamma's level allowed it, or the provider ran it on its own.
    Auto,
    /// A person was asked and allowed it.
    Asked,
    /// Refused by Tamma, by a person, or by a timeout.
    Denied,
    /// Not answered yet: only on `ACT.TOOL.STARTED`, when the harness reports the call before
    /// it asks Tamma. `ACT.TOOL.COMPLETED` always carries the final decision.
    Pending,
}

impl Decision {
    pub fn as_str(self) -> &'static str {
        match self {
            Decision::Auto => "auto",
            Decision::Asked => "asked",
            Decision::Denied => "denied",
            Decision::Pending => "pending",
        }
    }
}

/// Text clipped to `max` characters on a character boundary.
pub fn clip(text: &str, max: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max {
        return trimmed.to_owned();
    }
    let mut out: String = trimmed.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn env_assignment() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"\b([A-Z_][A-Z0-9_]*)=("[^"]*"|'[^']*'|\S+)"#)
            .expect("constant env-assignment regex compiles")
    })
}

/// A path as an act event shows it: relative to `root` when inside it, else with home folders
/// replaced by `~` and other absolute paths redacted ([`crate::redact::redact_local_paths`]).
pub fn shown_path(path: &str, root: Option<&Path>) -> String {
    let p = Path::new(path);
    if let Some(rel) = root.and_then(|r| p.strip_prefix(r).ok()) {
        let rel = rel.to_string_lossy();
        return clip(if rel.is_empty() { "." } else { &rel }, MAX_NAME_CHARS);
    }
    let homed = crate::homes::scrub_with_homes(path, &[]);
    clip(&crate::redact::redact_local_paths(&homed), MAX_NAME_CHARS)
}

/// Programs whose first word after the options names what they do (`git commit`, `cargo test`).
const SUBCOMMAND_PROGRAMS: &[&str] = &[
    "git",
    "cargo",
    "npm",
    "pnpm",
    "yarn",
    "bun",
    "npx",
    "go",
    "docker",
    "kubectl",
    "gh",
    "pip",
    "pip3",
    "uv",
    "poetry",
    "make",
    "brew",
    "apt",
    "apt-get",
    "dotnet",
    "swift",
    "rustup",
    "deno",
    "terraform",
    "helm",
    "systemctl",
    "tamma",
];

/// Short options whose letters right after them are a value (`-pSECRET`, `-uuser`, `-HAuth`).
const VALUE_SHORT_OPTIONS: &[char] = &[
    'p', 'P', 'u', 'U', 'H', 'd', 'k', 'K', 't', 'T', 'a', 'e', 'm', 'c', 'b', 'o', 'w',
];

/// Options of `sudo`, `env`, `nice` and `time` that take the next word as their value.
const PREFIX_VALUE_OPTIONS: &[&str] = &["-u", "-g", "-n", "-C", "-p", "-o", "-f", "-S", "-h"];

/// A shell token: a word (quotes removed), or an operator.
#[derive(Debug, PartialEq)]
enum Token {
    Word { text: String, quoted: bool },
    Op(String),
}

/// Splits one command line into words and operators, removing heredoc bodies (the lines after a
/// `<<DELIM`, up to `DELIM`).
fn tokens(command: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut heredocs: Vec<String> = Vec::new();
    let mut lines = command.lines();
    while let Some(line) = lines.next() {
        let start = out.len();
        tokenize_line(line, &mut out);
        // A `<<` operator's next word is its delimiter; its body follows this line.
        let mut i = start;
        while i < out.len() {
            if matches!(&out[i], Token::Op(op) if op.starts_with("<<") && op != "<<<") {
                if let Some(Token::Word { text, .. }) = out.get(i + 1) {
                    heredocs.push(text.clone());
                }
            }
            i += 1;
        }
        for delim in heredocs.drain(..) {
            for body in lines.by_ref() {
                if body.trim() == delim {
                    break;
                }
            }
        }
        out.push(Token::Op(";".into()));
    }
    out
}

fn tokenize_line(line: &str, out: &mut Vec<Token>) {
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    let mut word = String::new();
    let mut quoted = false;
    let mut in_word = false;
    let flush = |word: &mut String, quoted: &mut bool, in_word: &mut bool, out: &mut Vec<Token>| {
        if *in_word {
            out.push(Token::Word {
                text: std::mem::take(word),
                quoted: *quoted,
            });
        }
        *quoted = false;
        *in_word = false;
    };
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\'' | '"' => {
                in_word = true;
                quoted = true;
                let close = chars[i + 1..].iter().position(|x| *x == c);
                let end = close.map_or(chars.len(), |p| i + 1 + p);
                word.extend(&chars[i + 1..end]);
                i = end;
            }
            '\\' => {
                in_word = true;
                if let Some(n) = chars.get(i + 1) {
                    word.push(*n);
                }
                i += 1;
            }
            '#' if !in_word => break,
            c if c.is_whitespace() => flush(&mut word, &mut quoted, &mut in_word, out),
            '|' | '&' | ';' | '<' | '>' | '(' | ')' => {
                // A fd number before a redirect (`2>`) belongs to the operator.
                let fd = in_word
                    && matches!(c, '<' | '>')
                    && !quoted
                    && word.chars().all(|d| d.is_ascii_digit());
                let mut op = if fd {
                    std::mem::take(&mut word)
                } else {
                    String::new()
                };
                if fd {
                    in_word = false;
                } else {
                    flush(&mut word, &mut quoted, &mut in_word, out);
                }
                op.push(c);
                while let Some(n) = chars.get(i + 1) {
                    if matches!(n, '|' | '&' | '<' | '>' | '-') && op.len() < 3 && !(op == ";") {
                        op.push(*n);
                        i += 1;
                    } else {
                        break;
                    }
                }
                out.push(Token::Op(op));
            }
            c => {
                in_word = true;
                word.push(c);
            }
        }
        i += 1;
    }
    flush(&mut word, &mut quoted, &mut in_word, out);
}

/// An option as an act event shows it: its name, never its value. `--name=value` and `-pVALUE`
/// keep only the name, marking the dropped value with `<arg>`; a short cluster of up to four
/// letters (`-la`, `-rf`) stays whole.
fn shown_option(word: &str) -> String {
    if let Some(long) = word.strip_prefix("--") {
        let (name, value) = long
            .split_once('=')
            .map_or((long, None), |(n, v)| (n, Some(v)));
        let valid = !name.is_empty()
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            && name.len() <= 40;
        return match (valid, value) {
            (true, None) => format!("--{name}"),
            (true, Some(_)) => format!("--{name}=<arg>"),
            (false, _) => "<arg>".into(),
        };
    }
    let rest = &word[1..];
    let Some(first) = rest.chars().next().filter(char::is_ascii_alphanumeric) else {
        return "<arg>".into();
    };
    if rest.len() == 1 {
        return format!("-{first}");
    }
    let letters = rest.chars().all(|c| c.is_ascii_alphabetic());
    if letters && rest.len() <= 4 && !VALUE_SHORT_OPTIONS.contains(&first) {
        format!("-{rest}")
    } else {
        format!("-{first}<arg>")
    }
}

/// A bare program name, or `<program>` when the word isn't one.
fn shown_program(word: &str) -> String {
    let name = word.rsplit(['/', '\\']).next().unwrap_or(word);
    if !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
    {
        name.to_owned()
    } else {
        "<program>".into()
    }
}

/// A command line as an act event shows it: its shape, never its values. Programs, operators,
/// option names and a known tool's subcommand (`git commit`) are kept; every other word, option
/// value, inline script (`python -c`), commit message (`-m`), URL, path, environment value and
/// heredoc body becomes `<arg>` or is left out. Clipped to [`MAX_COMMAND_CHARS`].
pub fn command_shape(command: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    // Where we are in the current simple command.
    let mut program: Option<String> = None;
    let mut subcommand_open = false;
    let mut redirect_target = false;
    // A prefix's option that takes a value (`sudo -u root`, `nice -n 5`).
    let mut prefix_value = false;
    for token in tokens(command) {
        match token {
            Token::Op(op) => {
                let redirect = op.contains('<') || op.contains('>');
                if !redirect {
                    program = None;
                    subcommand_open = false;
                }
                redirect_target = redirect;
                if out.last().is_some_and(|l| l == ";") && op == ";" {
                    continue;
                }
                out.push(op);
            }
            Token::Word { text, quoted } => {
                if std::mem::take(&mut redirect_target) || std::mem::take(&mut prefix_value) {
                    out.push("<arg>".into());
                    continue;
                }
                match &program {
                    None => {
                        if !quoted && env_assignment().is_match(&text) && text.contains('=') {
                            let name = text.split('=').next().unwrap_or_default();
                            out.push(format!("{name}=<arg>"));
                        } else if !quoted && PREFIXES.contains(&text.as_str()) {
                            out.push(text);
                        } else if !quoted && text.starts_with('-') && !out.is_empty() {
                            // Options of a prefix (`sudo -u root`).
                            prefix_value = PREFIX_VALUE_OPTIONS.contains(&text.as_str());
                            out.push(shown_option(&text));
                        } else {
                            let name = if quoted {
                                "<program>".into()
                            } else {
                                shown_program(&text)
                            };
                            subcommand_open = SUBCOMMAND_PROGRAMS.contains(&name.as_str());
                            program = Some(name.clone());
                            out.push(name);
                        }
                    }
                    Some(_) if !quoted && text.starts_with('-') && text.len() > 1 => {
                        // `git -C dir push`: the global option's value comes before the subcommand.
                        prefix_value = subcommand_open && matches!(text.as_str(), "-C" | "-c");
                        out.push(shown_option(&text));
                    }
                    Some(_) => {
                        let sub = !quoted
                            && subcommand_open
                            && text.len() <= 24
                            && text.chars().next().is_some_and(|c| c.is_ascii_lowercase())
                            && text
                                .chars()
                                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
                        subcommand_open = false;
                        out.push(if sub { text } else { "<arg>".into() });
                    }
                }
            }
        }
    }
    while out.last().is_some_and(|l| l == ";") {
        out.pop();
    }
    clip(&out.join(" "), MAX_COMMAND_CHARS)
}

/// A name from a provider's stream (a tool, a server, a skill, a status) when it is an
/// identifier, never free text: letters, digits and `_.:/+-`, no spaces, at most 120 characters.
/// `None` for anything else (an ACP harness's free-text title, a sentence, a path with spaces).
pub fn name_of(text: &str) -> Option<String> {
    let t = text.trim();
    let ok = !t.is_empty()
        && t.len() <= 120
        && t.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && t.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '/' | '+' | '-'));
    ok.then(|| t.to_owned())
}

/// Words that run the next word as the program.
const PREFIXES: &[&str] = &[
    "sudo", "env", "time", "nice", "nohup", "command", "exec", "builtin",
];

/// The program a command line runs first: its first word after environment assignments and
/// prefixes such as `sudo` or `env`, as a bare name.
pub fn program_of(command: &str) -> Option<String> {
    let first = command
        .split(['\n', ';', '|', '&'])
        .map(str::trim)
        .find(|s| !s.is_empty())?;
    let word = first
        .split_whitespace()
        .map(|w| w.trim_matches(['"', '\'', '(', ')']))
        .find(|w| !w.is_empty() && !env_assignment().is_match(w) && !PREFIXES.contains(w))?;
    let name = word.rsplit(['/', '\\']).next().unwrap_or(word);
    (!name.is_empty()).then(|| clip(name, MAX_NAME_CHARS))
}

/// The scheme and host of a URL, parsed as a browser would (credentials, port, path, query and
/// fragment dropped). The host is for classifying the target only; act events never store it.
/// `None` when the URL doesn't parse or has no host.
pub fn url_parts(url: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(url.trim()).ok()?;
    let host = parsed.host_str().filter(|h| !h.is_empty())?;
    Some((parsed.scheme().to_owned(), host.to_ascii_lowercase()))
}

/// The first `cap` items and how many were left out.
pub fn capped<T>(mut items: Vec<T>, cap: usize) -> (Vec<T>, usize) {
    let more = items.len().saturating_sub(cap);
    items.truncate(cap);
    (items, more)
}

/// The content-carrying keys found anywhere in `payload` (empty for a valid act event).
pub fn content_keys(payload: &Value) -> Vec<String> {
    let mut found = Vec::new();
    walk(payload, &mut found);
    found
}

fn walk(v: &Value, found: &mut Vec<String>) {
    match v {
        Value::Object(map) => {
            for (k, x) in map {
                if CONTENT_KEYS.contains(&k.as_str()) {
                    found.push(k.clone());
                }
                walk(x, found);
            }
        }
        Value::Array(items) => items.iter().for_each(|x| walk(x, found)),
        _ => {}
    }
}

/// Fields every act event may carry.
const COMMON_FIELDS: &[&str] = &[
    "actionId",
    "level",
    "decision",
    "decidedBy",
    "workflowId",
    "threadId",
    "turnId",
    "toolCallId",
    "role",
    "toolActionId",
    "dropped",
];

/// The fields an act event of `event_type` may carry besides [`COMMON_FIELDS`]. `None` for a
/// type that isn't an act event.
pub fn allowed_fields(event_type: &str) -> Option<&'static [&'static str]> {
    Some(match event_type {
        TOOL_STARTED => &[
            "kind",
            "toolName",
            "inputBytes",
            "server",
            "tool",
            "targetThreadId",
            "program",
            "command",
            "cwd",
            "scheme",
            "hostClass",
            "agentType",
            "items",
            "paths",
            "more",
        ],
        TOOL_COMPLETED => &[
            "toolName",
            "status",
            "durationMs",
            "outputBytes",
            "exitCode",
            "sandboxed",
            "observed",
        ],
        FILES_CHANGED => &["files", "count", "more", "truncated"],
        GIT_COMMITTED => &["sha", "parents", "branch", "via", "truncated"],
        GIT_BRANCH_CREATED | GIT_BRANCH_DELETED => &["branch", "sha"],
        GIT_BRANCH_SWITCHED => &["from", "to", "sha"],
        GIT_MERGED => &["branch", "from", "sha", "fastForward"],
        GIT_REBASED | GIT_RESET | GIT_PULLED => &["branch", "from", "sha"],
        GIT_TAGGED => &["tag", "sha", "deleted"],
        GIT_STASHED => &["op", "count"],
        GIT_FETCHED => &["refs", "more", "truncated"],
        GIT_PUSHED => &["remote", "branch", "sha", "deleted"],
        GIT_WORKTREE_ADDED | GIT_WORKTREE_REMOVED => &["path"],
        SESSION_STARTED => &["harnessSessionId"],
        SESSION_ENDED => &["status", "durationMs", "toolCalls", "observationsSkipped"],
        MCP_CONFIGURED | MCP_STATUS => &["servers", "more"],
        PLUGINS_LOADED => &["plugins", "skills", "slashCommands", "agents", "tools"],
        SANDBOX_CREATED => &["sandbox", "verified"],
        SANDBOX_BYPASSED => &["honored"],
        SANDBOX_REMOVED => &[],
        PROCESS_STARTED => &[
            "program",
            "subcommand",
            "argc",
            "cwd",
            "actor",
            "coalesced",
            "overflow",
        ],
        ACTS_DROPPED => &["actor", "count", "noSink", "queueFull", "sinkFailed"],
        _ => return None,
    })
}

/// The runtime half of "act only, never content": removes from an act event's payload every
/// field its type doesn't allow, every field holding a content key at any depth, and every field
/// holding a string longer than [`MAX_COMMAND_CHARS`]. Returns the removed field names (sorted),
/// which the caller records in `dropped` so nothing is lost silently.
pub fn sanitize(event_type: &str, payload: &mut serde_json::Map<String, Value>) -> Vec<String> {
    let allowed = allowed_fields(event_type).unwrap_or(&[]);
    let mut dropped: Vec<String> = payload
        .iter()
        .filter(|(k, v)| {
            !(COMMON_FIELDS.contains(&k.as_str()) || allowed.contains(&k.as_str()))
                || !content_keys(v).is_empty()
                || longest_string(v) > MAX_COMMAND_CHARS
        })
        .map(|(k, _)| k.clone())
        .collect();
    dropped.sort();
    for k in &dropped {
        payload.remove(k);
    }
    dropped
}

fn longest_string(v: &Value) -> usize {
    match v {
        Value::String(s) => s.chars().count(),
        Value::Array(items) => items.iter().map(longest_string).max().unwrap_or(0),
        Value::Object(map) => map
            .iter()
            .map(|(k, x)| k.chars().count().max(longest_string(x)))
            .max()
            .unwrap_or(0),
        _ => 0,
    }
}

/// Fields an act event leaves out of its stored payload because its tag carries the same value.
const TAGGED_FIELDS: &[(&str, &str)] = &[
    ("workflowId", TAG_WORKFLOW),
    ("threadId", TAG_THREAD),
    ("turnId", TAG_TURN),
];

/// Defaults an act event leaves out: the value a reader restores when the field is absent.
/// `decidedBy` and `actor` default to `"tamma"` only on Tamma's own act types.
const DEFAULT_DECISION: &str = "auto";

/// Tamma's own act types: `decidedBy` and `actor` are `"tamma"` when absent.
fn own_type(event_type: &str) -> bool {
    matches!(event_type, PROCESS_STARTED | ACTS_DROPPED)
}

/// The stored form of an act event's payload, small: drops every `null` field, every id its
/// tags already carry (`workflowId`, `threadId`, `turnId`), `decision: "auto"`, and on Tamma's
/// own types `decidedBy`/`actor: "tamma"`. [`full`] gives the reader's form back. Shared by every
/// act family, so all of them store one envelope shape.
pub fn slim(event_type: &str, payload: &mut serde_json::Map<String, Value>, tags: &[(String, String)]) {
    payload.retain(|_, v| !v.is_null());
    for (field, tag) in TAGGED_FIELDS {
        let tagged = tags.iter().find(|(k, _)| k == tag).map(|(_, v)| v.as_str());
        if tagged.is_some() && payload.get(*field).and_then(Value::as_str) == tagged {
            payload.remove(*field);
        }
    }
    if payload.get("decision").and_then(Value::as_str) == Some(DEFAULT_DECISION) {
        payload.remove("decision");
    }
    if own_type(event_type) {
        for field in ["decidedBy", "actor"] {
            if payload.get(field).and_then(Value::as_str) == Some("tamma") {
                payload.remove(field);
            }
        }
    }
}

/// The reader's form of a stored act event: [`slim`] undone. Fills each of [`REQUIRED_FIELDS`]
/// that is absent from its tag, its default, or `null`, and on Tamma's own types `decidedBy` and
/// `actor`. An event stored before slimming, with every field written out, comes back as it is.
pub fn full<'a>(
    event_type: &str,
    payload: &Value,
    tags: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Value {
    let mut out = payload.as_object().cloned().unwrap_or_default();
    let tags: Vec<(&str, &str)> = tags.into_iter().collect();
    for (field, tag) in TAGGED_FIELDS {
        if !out.contains_key(*field) {
            let value = tags.iter().find(|(k, _)| k == tag).map(|(_, v)| *v);
            out.insert((*field).into(), value.map_or(Value::Null, |v| Value::String(v.into())));
        }
    }
    out.entry("decision").or_insert_with(|| Value::String(DEFAULT_DECISION.into()));
    if own_type(event_type) {
        for field in ["decidedBy", "actor"] {
            out.entry(field).or_insert_with(|| Value::String("tamma".into()));
        }
    }
    for field in REQUIRED_FIELDS {
        out.entry(*field).or_insert(Value::Null);
    }
    Value::Object(out)
}

/// The required fields missing from `payload` (empty for a valid act event). Takes the reader's
/// form: a stored event goes through [`full`] first.
pub fn missing_fields(payload: &Value) -> Vec<&'static str> {
    REQUIRED_FIELDS
        .iter()
        .copied()
        .filter(|f| payload.get(*f).is_none())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn commands_keep_their_shape_and_lose_every_value() {
        // Token-shaped values are built at run time: no secret-shaped literal in the source.
        let bearer = ["Bearer ", "sk", "-live-", "1234567890abcdef"].concat();
        let cred = ["us", "er:p", "w"].concat();
        let cases: Vec<(String, &str)> = vec![
            (
                format!("API_TOKEN=abc123 curl -H 'Authorization: {bearer}' /w/repo/src"),
                "API_TOKEN=<arg> curl -H <arg> <arg>",
            ),
            (
                format!("curl -u {cred} 'https://{cred}@api.vendor.example/v1?sig=abc&key=def#f'"),
                "curl -u <arg> <arg>",
            ),
            // Unquoted, `&` ends the command (as the shell reads it): still no value is kept.
            (
                "curl https://h.example/v1?sig=abc&key=def".into(),
                "curl <arg> & <program>",
            ),
            (
                "mysql --password x -px --user=root".into(),
                "mysql --password <arg> -p<arg> --user=<arg>",
            ),
            (
                "cat <<'EOF' > notes.txt\nthe secret plan\nEOF\necho done".into(),
                "cat << <arg> > <arg> ; echo <arg>",
            ),
            (
                "python3 -c \"import os; print(os.environ)\"".into(),
                "python3 -c <arg>",
            ),
            (
                "git commit -am 'fix the leak in billing'".into(),
                "git commit -a<arg> <arg>",
            ),
            (
                "git -C /w/repo push origin main --force".into(),
                "git -C <arg> push <arg> <arg> --force",
            ),
            (
                "ls -la src | wc -l 2>/dev/null && rm -rf target".into(),
                "ls -la <arg> | wc -l 2> <arg> && rm -rf <arg>",
            ),
            ("sudo -u root ./deploy.sh".into(), "sudo -u <arg> deploy.sh"),
            (
                "echo $SECRET_VALUE # a comment with words".into(),
                "echo <arg>",
            ),
            (
                "ssh deploy@build.vendor.io uptime".into(),
                "ssh <arg> <arg>",
            ),
        ];
        for (command, shape) in &cases {
            assert_eq!(command_shape(command), *shape, "{command}");
        }
        let long = "a ".repeat(1000);
        assert_eq!(
            command_shape(&format!("x {long}")).chars().count(),
            MAX_COMMAND_CHARS
        );
        assert_eq!(command_shape("a\nb"), "a ; b");
        // `git commit -m` keeps the option, never the message.
        assert_eq!(
            command_shape("git commit -m 'hunter2'"),
            "git commit -m <arg>"
        );
    }

    #[test]
    fn provider_names_are_identifiers_or_nothing() {
        assert_eq!(name_of("Bash").as_deref(), Some("Bash"));
        assert_eq!(
            name_of("mcp__linear__create_issue").as_deref(),
            Some("mcp__linear__create_issue")
        );
        assert_eq!(
            name_of("mcp:github/create_pr").as_deref(),
            Some("mcp:github/create_pr")
        );
        assert_eq!(name_of("Read file src/main.rs"), None);
        assert_eq!(name_of("Run `cat ~/.aws/credentials`"), None);
        assert_eq!(name_of(""), None);
        assert_eq!(name_of(&"x".repeat(121)), None);
    }

    #[test]
    fn sanitize_drops_fields_outside_the_contract() {
        let mut body = serde_json::Map::new();
        for (k, v) in [
            ("actionId", json!("shell.run")),
            ("kind", json!("shell")),
            ("command", json!("ls")),
            ("output", json!("hello")),
            ("paths", json!([{"text": "x"}])),
            ("cwd", json!("a".repeat(MAX_COMMAND_CHARS + 1))),
        ] {
            body.insert(k.into(), v);
        }
        let dropped = sanitize(TOOL_STARTED, &mut body);
        assert_eq!(dropped, vec!["cwd", "output", "paths"]);
        assert_eq!(
            body.keys().collect::<Vec<_>>(),
            vec!["actionId", "command", "kind"]
        );
        // A commit's subject line is content: not allowed on ACT.GIT.COMMITTED.
        let mut commit = serde_json::Map::new();
        commit.insert("sha".into(), json!("abc"));
        commit.insert("subject".into(), json!("fix the leak"));
        assert_eq!(sanitize(GIT_COMMITTED, &mut commit), vec!["subject"]);
        // Every type has an allowlist; an unknown type keeps only the common fields.
        assert!(ALL_TYPES.iter().all(|t| allowed_fields(t).is_some()));
        let mut other = serde_json::Map::new();
        other.insert("turnId".into(), json!("t"));
        other.insert("kind".into(), json!("x"));
        assert_eq!(sanitize("ACT.OTHER.THING", &mut other), vec!["kind"]);
    }

    #[test]
    fn programs_skip_assignments_and_prefixes() {
        assert_eq!(
            program_of("FOO=1 sudo /usr/bin/git push").as_deref(),
            Some("git")
        );
        assert_eq!(program_of("  ; ls -la | wc").as_deref(), Some("ls"));
        assert_eq!(program_of("env"), None);
        assert_eq!(program_of(""), None);
    }

    #[test]
    fn urls_give_scheme_and_host_for_classification() {
        assert_eq!(
            url_parts("https://user:pw@Example.com:8443/a/b?token=x#f"),
            Some(("https".into(), "example.com".into()))
        );
        assert_eq!(url_parts("not a url"), None);
        assert_eq!(url_parts("file:///etc"), None);
        // Parsed as a browser would: a `/` ends the authority, so this has no valid port and is
        // dropped whole rather than split into a guessed host and a password fragment.
        assert_eq!(url_parts("https://user:pa/ss@evil.example/x"), None);
    }

    #[test]
    fn paths_are_relative_inside_the_root_and_redacted_outside() {
        let root = Path::new("/w/repo");
        assert_eq!(shown_path("/w/repo/src/a.rs", Some(root)), "src/a.rs");
        assert_eq!(shown_path("/w/repo", Some(root)), ".");
        assert_eq!(shown_path("src/a.rs", Some(root)), "src/a.rs");
        let outside = shown_path("/srv/data/team/secret.txt", Some(root));
        assert!(!outside.contains("team"), "{outside}");
    }

    #[test]
    fn caps_count_what_they_leave_out() {
        assert_eq!(capped(vec![1, 2, 3], 2), (vec![1, 2], 1));
        assert_eq!(capped(vec![1], 2), (vec![1], 0));
        assert_eq!(clip("abc", 2), "a…");
    }

    #[test]
    fn content_and_required_field_checks() {
        let bad = json!({"a": [{"stdout": "x"}], "body": 1});
        let mut keys = content_keys(&bad);
        keys.sort();
        assert_eq!(keys, vec!["body", "stdout"]);
        assert!(missing_fields(&json!({})).len() == REQUIRED_FIELDS.len());
        assert_eq!(Decision::Auto.as_str(), "auto");
        assert_eq!(Decision::Asked.as_str(), "asked");
        assert_eq!(Decision::Denied.as_str(), "denied");
        assert_eq!(Decision::Pending.as_str(), "pending");
        assert_eq!(ALL_TYPES.len(), 27);
        for t in ALL_TYPES {
            assert!(crate::event::EventType::parse(t).is_ok(), "{t}");
        }
    }

    #[test]
    fn a_slim_event_reads_back_whole_and_an_old_one_reads_as_it_was() {
        let tags = vec![
            (TAG_WORKFLOW.to_owned(), "wf-1".to_owned()),
            (TAG_THREAD.to_owned(), "th-1".to_owned()),
        ];
        let pairs = || tags.iter().map(|(k, v)| (k.as_str(), v.as_str()));
        // An own act as it was stored before slimming: every field written out.
        let old = json!({
            "actionId": "git.read", "level": 1, "decision": "auto", "decidedBy": "tamma",
            "actor": "tamma", "workflowId": "wf-1", "threadId": "th-1", "turnId": null,
            "toolCallId": null, "program": "git", "subcommand": null, "argc": 1, "cwd": "~/p",
        });
        assert_eq!(full(PROCESS_STARTED, &old, pairs()), old);
        let mut slimmed = old.as_object().unwrap().clone();
        slim(PROCESS_STARTED, &mut slimmed, &tags);
        assert_eq!(
            Value::Object(slimmed.clone()),
            json!({"actionId": "git.read", "level": 1, "program": "git", "argc": 1, "cwd": "~/p"})
        );
        assert_eq!(full(PROCESS_STARTED, &Value::Object(slimmed), pairs()), old);
        // A value that differs from its tag, or a non-default decision, stays.
        let mut kept = old.as_object().unwrap().clone();
        kept.insert("threadId".into(), json!("th-2"));
        kept.insert("decision".into(), json!("asked"));
        slim(PROCESS_STARTED, &mut kept, &tags);
        assert_eq!(kept["threadId"], "th-2");
        assert_eq!(kept["decision"], "asked");
        // Another family's event gets no `actor` or `decidedBy` it never had.
        let tool = json!({"actionId": "fs.read", "level": 1, "decidedBy": "harness",
            "decision": "pending", "turnId": "t", "toolCallId": "c", "toolName": "Read"});
        let back = full(TOOL_STARTED, &tool, pairs());
        assert!(back.get("actor").is_none(), "{back}");
        assert_eq!(back["decidedBy"], "harness");
        assert_eq!(back["workflowId"], "wf-1");
        assert!(missing_fields(&back).is_empty(), "{back}");
    }
}
