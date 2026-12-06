//! Act events: the record of what an agent or Tamma did, never what it saw or wrote.
//!
//! This module is the single source of truth for the `ACT.*` event family. The contract in
//! prose, with every field, is `docs/spec/ACT-EVENTS.md`; the two must change together.
//!
//! The rule: every action (a tool call of any provider's agent, or something Tamma does in a
//! run's checkout) is an event that names the act, as tracing needs it: the action id, the
//! program and its command line, paths, the host and path a fetch reaches, commit shas, branches
//! and remote names. Secrets never: every string passes [`crate::redact::redact`], a URL loses its
//! credentials, query and fragment, option values that hold secrets become `<arg>`, and a program
//! whose options Tamma doesn't understand shows only its option names (fail closed). Content
//! never: no output, file contents, diffs, bodies, prompts, commit messages, inline code or
//! heredoc bodies. Those belong in the context store (store B) once it exists. Sizes stand in.
//!
//! Store A is permanent, so every event is small: lists, names, paths and command lines are
//! capped ([`MAX_ITEMS`], [`MAX_NAME_CHARS`], [`MAX_COMMAND_CHARS`]), a whole payload is at most
//! [`MAX_EVENT_BYTES`], and [`sanitize`] enforces all of it when an event is written.
//!
//! Every act event carries `workflowId`, `turnId` and `toolCallId` in its payload (the last is
//! `null` for turn-level facts and for what a turn's end observes) and is tagged `threadId`, so a
//! thread's own acts are one tag query.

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
    PROCESS_STARTED,
    ACTS_DROPPED,
];

/// The one tag every act event carries: its thread.
pub const TAG_THREAD: &str = "threadId";

/// Payload fields every act event carries.
pub const REQUIRED_FIELDS: &[&str] = &["workflowId", "turnId", "toolCallId"];

/// The gate's fields, which a tool call's start and the acts it causes carry. A completion carries
/// only `decision` (the final answer), unless no start was recorded for it.
pub const GATE_FIELDS: &[&str] = &["actionId", "level", "decision", "decidedBy"];

/// Most paths listed in one event; the rest are counted in `more`.
pub const MAX_PATHS: usize = 50;
/// Most items in any other list (commits, servers, plugins); the rest are counted.
pub const MAX_ITEMS: usize = 50;
/// Most bytes one list may take in an event; the items past it are counted, like those past the
/// item cap.
pub const MAX_LIST_BYTES: usize = 2048;
/// Longest redacted command line kept.
pub const MAX_COMMAND_CHARS: usize = 300;
/// Longest name, path or ref kept.
pub const MAX_NAME_CHARS: usize = 200;
/// Largest payload one act event may have, as JSON.
pub const MAX_EVENT_BYTES: usize = 4096;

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
    // A whole word that assigns a variable: `NAME=value`, the name an identifier.
    RE.get_or_init(|| {
        Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*=").expect("constant env-assignment regex compiles")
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

/// A shell token: a word (quotes removed), or an operator.
#[derive(Debug, PartialEq)]
enum Token {
    Word { text: String, quoted: bool },
    Op(String),
}

/// Splits a command into words and operators as a POSIX shell reads it: a quoted word may span
/// lines, `#` starts a comment to the end of its line, a newline ends a command (`;`), and a
/// heredoc's body (the lines after `<<DELIM`, up to `DELIM`) is left out.
fn tokens(command: &str) -> Vec<Token> {
    struct Words {
        out: Vec<Token>,
        word: String,
        quoted: bool,
        in_word: bool,
        /// The next word is a heredoc's delimiter.
        want_delim: bool,
        /// Delimiters whose bodies start after the current line.
        heredocs: Vec<String>,
    }
    impl Words {
        fn flush(&mut self) {
            if self.in_word {
                let text = std::mem::take(&mut self.word);
                if std::mem::take(&mut self.want_delim) {
                    self.heredocs.push(text.clone());
                }
                self.out.push(Token::Word {
                    text,
                    quoted: self.quoted,
                });
            }
            self.quoted = false;
            self.in_word = false;
        }
    }
    let chars: Vec<char> = command.chars().collect();
    let mut w = Words {
        out: Vec::new(),
        word: String::new(),
        quoted: false,
        in_word: false,
        want_delim: false,
        heredocs: Vec::new(),
    };
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\'' => {
                w.in_word = true;
                w.quoted = true;
                let end = chars[i + 1..]
                    .iter()
                    .position(|x| *x == '\'')
                    .map_or(chars.len(), |p| i + 1 + p);
                w.word.extend(&chars[i + 1..end]);
                i = end;
            }
            '"' => {
                w.in_word = true;
                w.quoted = true;
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    if chars[i] == '\\' && i + 1 < chars.len() {
                        i += 1;
                    }
                    w.word.push(chars[i]);
                    i += 1;
                }
            }
            '\\' => match chars.get(i + 1) {
                // A line continuation joins the lines.
                Some('\n') => i += 1,
                Some(n) => {
                    w.in_word = true;
                    w.word.push(*n);
                    i += 1;
                }
                None => {}
            },
            '#' if !w.in_word => {
                while i + 1 < chars.len() && chars[i + 1] != '\n' {
                    i += 1;
                }
            }
            '\n' => {
                w.flush();
                w.out.push(Token::Op(";".into()));
                // Heredoc bodies follow the line that opened them; none of it is kept.
                let mut pos = i + 1;
                for delim in std::mem::take(&mut w.heredocs) {
                    while pos < chars.len() {
                        let end = chars[pos..]
                            .iter()
                            .position(|x| *x == '\n')
                            .map_or(chars.len(), |p| pos + p);
                        let line: String = chars[pos..end].iter().collect();
                        pos = end + 1;
                        if line.trim() == delim {
                            break;
                        }
                    }
                }
                i = pos - 1;
            }
            c if c.is_whitespace() => w.flush(),
            '|' | '&' | ';' | '<' | '>' | '(' | ')' => {
                // A fd number before a redirect (`2>`) belongs to the operator.
                let fd = w.in_word
                    && matches!(c, '<' | '>')
                    && !w.quoted
                    && w.word.chars().all(|d| d.is_ascii_digit());
                let mut op = if fd {
                    w.in_word = false;
                    std::mem::take(&mut w.word)
                } else {
                    w.flush();
                    String::new()
                };
                op.push(c);
                while let Some(n) = chars.get(i + 1) {
                    if matches!(n, '|' | '&' | '<' | '>' | '-') && op.len() < 3 && op != ";" {
                        op.push(*n);
                        i += 1;
                    } else {
                        break;
                    }
                }
                w.want_delim = op.starts_with("<<") && op != "<<<";
                w.out.push(Token::Op(op));
            }
            c => {
                w.in_word = true;
                w.word.push(c);
            }
        }
        i += 1;
    }
    w.flush();
    w.out
}

/// What follows an option that takes a value.
#[derive(Debug, Clone, Copy, PartialEq)]
enum OptionValue {
    /// A secret (a password, a token, a credential header) or content (a message, a body, inline
    /// code): shown as `<arg>`.
    Hidden,
    /// A shell's own script (`bash -c '…'`): shown as a command line in turn.
    Script,
}

/// Programs that run their `-c` value as a shell script.
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "ash", "fish", "mksh"];

/// How much of a program's arguments a command line shows.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Policy {
    /// A program whose options are understood: its arguments are shown, except the values its
    /// secret and content options take ([`short_values`], [`long_hidden`]).
    Understood,
    /// A program that runs something named by its first argument: a subcommand (`docker run`),
    /// a script (`python deploy.py`), a package (`npx create-app`) or a destination
    /// (`ssh host`). Its options before that argument are read as for [`Policy::Understood`];
    /// the argument is shown when it is a plain name; everything after it is read as for
    /// [`Policy::Opaque`], since it belongs to what was run.
    Leading,
    /// Any other program, wrappers included (`timeout`, `xargs`, `watch`): only its option names
    /// are shown. Every value and argument is `<arg>`, since nothing says which of them is a
    /// secret (`redis-cli -a`, `openssl -passin`, `htpasswd -b user password`).
    Opaque,
}

/// Programs whose options are understood, and whose other arguments (paths, refs, names,
/// patterns) are kept.
const UNDERSTOOD: &[&str] = &[
    // Version control and forges.
    "git",
    "hg",
    "svn",
    "jj",
    "sl",
    "gh",
    // Build tools and package managers.
    "cargo",
    "rustc",
    "rustup",
    "rustfmt",
    "npm",
    "pnpm",
    "yarn",
    "tsc",
    "vitest",
    "jest",
    "eslint",
    "prettier",
    "pip",
    "pip3",
    "pytest",
    "go",
    "javac",
    "mvn",
    "gradle",
    "make",
    "cmake",
    "ninja",
    "swift",
    "xcodebuild",
    // Web clients, with their credential and body options hidden.
    "curl",
    "wget",
    "http",
    "https",
    "xh",
    // Database clients, with their password options hidden.
    "mysql",
    "mysqldump",
    "mysqladmin",
    "mariadb",
    "mariadb-dump",
    // Files and text.
    "ls",
    "cat",
    "head",
    "tail",
    "grep",
    "egrep",
    "fgrep",
    "rg",
    "find",
    "fd",
    "sed",
    "sort",
    "uniq",
    "wc",
    "diff",
    "cut",
    "tr",
    "mkdir",
    "rmdir",
    "rm",
    "cp",
    "mv",
    "touch",
    "chmod",
    "ln",
    "cd",
    "pwd",
    "which",
    "file",
    "stat",
    "du",
    "df",
    "tree",
    "jq",
    "tar",
    "zip",
    "unzip",
    "true",
    "false",
    "test",
    "sleep",
    "ps",
];

/// Programs read as [`Policy::Leading`]: what they run is named by their first argument.
const LEADING: &[&str] = &[
    // Remote logins: the destination.
    "ssh",
    "mosh",
    "sshpass",
    // Interpreters: the script; its arguments are the script's.
    "python",
    "python3",
    "python2",
    "py",
    "pypy",
    "pypy3",
    "node",
    "nodejs",
    "deno",
    "bun",
    "ruby",
    "perl",
    "php",
    "java",
    "osascript",
    // Runners and containers: the subcommand or package.
    "npx",
    "uv",
    "uvx",
    "docker",
    "podman",
    "helm",
    "oras",
];

/// Words after which an understood program's remaining arguments are another program's, or may
/// be a secret: `--` (arguments passed through), `find -exec`, and subcommands that set or show
/// credentials and configuration (`git config`, `npm config set`, `gh auth`).
const OPAQUE_AFTER: &[&str] = &[
    "--",
    "-exec",
    "-execdir",
    "-ok",
    "-okdir",
    "config",
    "secret",
    "secrets",
    "login",
    "auth",
    "token",
    "credential",
    "credentials",
    "password",
    "passwd",
];

fn policy(program: &str) -> Policy {
    if LEADING.contains(&program) {
        Policy::Leading
    } else if UNDERSTOOD.contains(&program)
        || SHELLS.contains(&program)
        || program.starts_with("pwsh")
        || program.starts_with("powershell")
    {
        Policy::Understood
    } else {
        Policy::Opaque
    }
}

/// The short options of `program` whose value is hidden, and whether that value is only ever
/// attached to the letter (`mysql -pSECRET`; a bare `-p` asks for the password instead).
fn short_values(program: &str) -> (&'static [char], bool) {
    match program {
        "curl" | "wget" | "http" | "https" | "xh" => (&['u', 'U', 'H', 'b', 'd', 'F', 'E'], false),
        "mysql" | "mysqldump" | "mysqladmin" | "mariadb" | "mariadb-dump" => (&['p'], true),
        "sshpass" => (&['p'], false),
        "ssh" | "mosh" => (SSH_VALUE_LETTERS, false),
        // A commit or tag message, and git's `-c name=value` (a value may be a credential).
        "git" | "hg" | "svn" | "jj" | "sl" => (&['m', 'c'], false),
        "gh" => (&['b'], false),
        "python" | "python3" | "python2" | "py" | "pypy" | "pypy3" => (&['c'], false),
        "node" | "nodejs" | "deno" | "bun" | "ruby" | "perl" | "osascript" => {
            (&['e', 'E', 'p'], false)
        }
        "php" => (&['r'], false),
        "pwsh" | "powershell" | "powershell.exe" | "pwsh.exe" => (&['c', 'e'], false),
        _ => (&[], false),
    }
}

/// Whether a long option's value is hidden: its name says it holds a secret, or it carries
/// content (a message, a body, a request's data, inline code).
fn long_hidden(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    if name.ends_with("-stdin") || name.ends_with("-file") || name.ends_with("-env") {
        return false;
    }
    crate::redact::is_sensitive_key(&name)
        || matches!(
            name.as_str(),
            "user"
                | "proxy-user"
                | "header"
                | "proxy-header"
                | "auth"
                | "pass"
                | "pw"
                | "sig"
                | "signature"
                | "key"
                | "cert"
                | "message"
                | "body"
                | "notes"
                | "data"
                | "data-raw"
                | "data-binary"
                | "data-ascii"
                | "data-urlencode"
                | "json"
                | "form"
                | "form-string"
                | "eval"
                | "print"
                | "command"
                | "encodedcommand"
                | "script"
                | "env"
                | "build-arg"
        )
}

/// A word as a shell would read it back: single-quoted when it holds anything a shell treats
/// specially.
fn shell_quoted(word: &str) -> String {
    let plain = !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=@%+,~^$".contains(c));
    if plain {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

/// A URL with what can hide a secret removed: its credentials, query and fragment. `None` when
/// it doesn't parse as a URL with a host.
pub fn url_without_secrets(raw: &str) -> Option<String> {
    let mut url = url::Url::parse(raw.trim()).ok()?;
    url.host_str().filter(|h| !h.is_empty())?;
    url.set_username("").ok()?;
    url.set_password(None).ok()?;
    url.set_query(None);
    url.set_fragment(None);
    Some(url.to_string())
}

/// What a web fetch reached: its scheme, host and path (secrets in the path redacted). No
/// credentials, query or fragment. `None` when the URL doesn't parse or has no host.
pub fn url_target(raw: &str) -> Option<(String, String, String)> {
    let url = url::Url::parse(raw.trim()).ok()?;
    let host = url
        .host_str()
        .filter(|h| !h.is_empty())?
        .to_ascii_lowercase();
    let path = clip(&crate::redact::redact(url.path()), MAX_NAME_CHARS);
    Some((url.scheme().to_owned(), host, path))
}

/// An argument word with its secrets removed: a URL's credentials, query and fragment; a bare
/// `host/path?query`'s query; an `user:password@host` login.
fn shown_word(text: &str) -> String {
    if text.contains("://") {
        return url_without_secrets(text).map_or_else(|| "<arg>".into(), |u| shell_quoted(&u));
    }
    let mut word = text.to_owned();
    if let Some(q) = word.find('?') {
        if word[..q].contains('/') {
            word.truncate(q);
        }
    }
    if let Some(at) = word.find('@') {
        if word[..at].contains(':') && !word[..at].contains('/') {
            return format!("<arg>@{}", shell_quoted(&word[at + 1..]));
        }
    }
    shell_quoted(&word)
}

/// A command line as an act event shows it: what tracing needs, without secrets or content.
/// Programs, options, paths, hosts and arguments of an understood program (`UNDERSTOOD`) are
/// kept as written; any other program shows only its option names (`Policy`). Hidden: an environment
/// value (`NAME=<arg>`), the value of an option that holds a secret or content (`curl -u`,
/// `--password`, `-pSECRET`, `git -m`, `python -c`, `--data`), a URL's credentials, query and
/// fragment, and heredoc bodies (left out). A shell's `-c` script is shown the same way. The home
/// folder becomes `~`, the checkout `.`, and the line passes [`crate::redact::redact`]. Clipped
/// to [`MAX_COMMAND_CHARS`].
pub fn shown_command(command: &str, root: Option<&Path>) -> String {
    let mut line = rendered(command, 0);
    if let Some(root) = root.map(|r| r.to_string_lossy().into_owned()) {
        if !root.is_empty() && root != "/" {
            line = line.replace(&format!("{root}/"), "./").replace(&root, ".");
        }
    }
    let line = crate::homes::scrub_with_homes(&line, &[]);
    clip(&crate::redact::redact(&line), MAX_COMMAND_CHARS)
}

fn rendered(command: &str, depth: u8) -> String {
    let mut out: Vec<String> = Vec::new();
    // Where we are in the current simple command.
    let mut program: Option<String> = None;
    // What the next word is.
    let mut next: Option<OptionValue> = None;
    let mut redirect_target = false;
    let mut here_string = false;
    // The prefix being read (`sudo`), and what its last option takes (`sudo -u root`).
    let mut prefix: Option<String> = None;
    let mut prefix_value: Option<PrefixValue> = None;
    // The current program's remaining words are read as for an opaque program.
    let mut opaque_rest = false;
    for token in tokens(command) {
        match token {
            Token::Op(op) => {
                let redirect = op.contains('<') || op.contains('>');
                if !redirect {
                    program = None;
                    next = None;
                    prefix = None;
                    prefix_value = None;
                    opaque_rest = false;
                }
                redirect_target = redirect;
                here_string = op == "<<<";
                if out.last().is_some_and(|l| l == ";") && op == ";" {
                    continue;
                }
                out.push(op);
            }
            Token::Word { text, quoted } => {
                if std::mem::take(&mut redirect_target) {
                    // A here-string is content; a redirect's file is a path.
                    out.push(if std::mem::take(&mut here_string) {
                        "<arg>".into()
                    } else {
                        shown_word(&text)
                    });
                    continue;
                }
                match next.take() {
                    Some(OptionValue::Hidden) => {
                        out.push("<arg>".into());
                        continue;
                    }
                    Some(OptionValue::Script) => {
                        out.push(if depth < 2 {
                            shell_quoted(&rendered(&text, depth + 1))
                        } else {
                            "<arg>".into()
                        });
                        continue;
                    }
                    None => {}
                }
                let Some(prog) = program.clone() else {
                    match prefix_value.take() {
                        Some(PrefixValue::Name) => out.push(shown_word(&text)),
                        Some(PrefixValue::Script) => out.push(if depth < 2 {
                            shell_quoted(&rendered(&text, depth + 1))
                        } else {
                            "<arg>".into()
                        }),
                        None if env_assignment().is_match(&text) || text.contains('=') => {
                            // Quoted or not, a word with `=` before the program is a name and
                            // a value; the value is never shown.
                            let name = text.split('=').next().unwrap_or_default();
                            out.push(format!("{}=<arg>", shell_quoted(name)));
                        }
                        None if !quoted && PREFIXES.contains(&text.as_str()) => {
                            prefix = Some(text.clone());
                            out.push(text);
                        }
                        // An option even when part of it was quoted (`-S'…'`).
                        None if text.starts_with('-') && prefix.is_some() => {
                            prefix_value = prefix_takes(prefix.as_deref().unwrap_or(""), &text);
                            out.push(prefix_option(&text));
                        }
                        None => {
                            let name = text.rsplit(['/', '\\']).next().unwrap_or(&text);
                            program = Some(name.to_ascii_lowercase());
                            opaque_rest = false;
                            out.push(shown_word(&text));
                        }
                    }
                    continue;
                };
                let policy = policy(&prog);
                if opaque_rest || policy == Policy::Opaque {
                    out.push(opaque_word(&text));
                    continue;
                }
                if policy == Policy::Understood && OPAQUE_AFTER.contains(&text.as_str()) {
                    opaque_rest = true;
                    out.push(text);
                    continue;
                }
                // An option even when part of it was quoted (`--message='fix it'`).
                if !text.starts_with('-') || text.len() < 2 {
                    if policy == Policy::Leading {
                        // What it runs; the rest is that program's.
                        opaque_rest = true;
                        out.push(leading_word(&text));
                    } else if env_assignment().is_match(&text) {
                        let name = text.split('=').next().unwrap_or_default();
                        out.push(format!("{name}=<arg>"));
                    } else {
                        out.push(shown_word(&text));
                    }
                    continue;
                }
                if policy == Policy::Leading {
                    // Before what it runs, a long option's value is never shown, and one
                    // without `=` is taken to have its value next.
                    if let Some(long) = text.strip_prefix("--") {
                        match long.split_once('=') {
                            Some((name, _)) => out.push(format!("--{}=<arg>", shell_quoted(name))),
                            None => {
                                next = Some(OptionValue::Hidden);
                                out.push(shell_quoted(&text));
                            }
                        }
                        continue;
                    }
                }
                let shell = SHELLS.contains(&prog.as_str());
                if let Some(long) = text.strip_prefix("--") {
                    match long.split_once('=') {
                        Some((name, _)) if long_hidden(name) => out.push(format!("--{name}=<arg>")),
                        Some((name, value)) => {
                            out.push(format!("--{name}={}", shown_word(value)));
                        }
                        None => {
                            if long_hidden(long) {
                                next = Some(OptionValue::Hidden);
                            }
                            out.push(shell_quoted(&text));
                        }
                    }
                    continue;
                }
                // PowerShell's long options take one dash (`-Command`).
                let rest = &text[1..];
                if prog.starts_with("pwsh") || prog.starts_with("powershell") {
                    if long_hidden(rest)
                        || matches!(rest.to_ascii_lowercase().as_str(), "c" | "e" | "ec")
                    {
                        next = Some(OptionValue::Hidden);
                    }
                    out.push(shell_quoted(&text));
                    continue;
                }
                let (letters, attached_only) = if shell {
                    (&['c'][..], false)
                } else {
                    short_values(&prog)
                };
                let hit = rest.char_indices().find(|(_, c)| letters.contains(c));
                match hit {
                    // The value is the rest of the word (`-pSECRET`, `-mfix`).
                    Some((at, c)) if at + c.len_utf8() < rest.len() && !shell => {
                        out.push(format!("-{}<arg>", &rest[..at + c.len_utf8()]));
                    }
                    // The value is the next word (`-m msg`, `git commit -am msg`, `bash -lc …`).
                    Some(_) if !attached_only => {
                        next = Some(if shell {
                            OptionValue::Script
                        } else {
                            OptionValue::Hidden
                        });
                        out.push(shell_quoted(&text));
                    }
                    _ => out.push(shell_quoted(&text)),
                }
            }
        }
    }
    while out.last().is_some_and(|l| l == ";") {
        out.pop();
    }
    out.join(" ")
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

/// What a prefix's option takes as the next word.
#[derive(Debug, Clone, Copy, PartialEq)]
enum PrefixValue {
    /// A user, group, folder, priority or file: kept.
    Name,
    /// `env -S`: a command line, shown the same way.
    Script,
}

/// What `option` of `prefix` takes as the next word, if anything. Options that take none
/// (`sudo -S`, which reads a password from standard input; `sudo -n`; `env -i`) leave the next
/// word to be the program.
fn prefix_takes(prefix: &str, option: &str) -> Option<PrefixValue> {
    let name = match (prefix, option) {
        ("sudo", "-u" | "-g" | "-h" | "-p" | "-C" | "-U" | "-r" | "-t" | "-D" | "-R" | "-T")
        | ("env", "-u" | "-C" | "--unset" | "--chdir")
        | ("nice", "-n")
        | ("time", "-o" | "-f")
        | ("exec", "-a") => true,
        ("env", "-S" | "--split-string") => return Some(PrefixValue::Script),
        _ => false,
    };
    name.then_some(PrefixValue::Name)
}

/// The short options of `ssh` and `mosh` that take a value.
const SSH_VALUE_LETTERS: &[char] = &[
    'b', 'c', 'D', 'E', 'e', 'F', 'I', 'i', 'J', 'L', 'l', 'm', 'O', 'o', 'p', 'Q', 'R', 'S', 'W',
    'w',
];

/// A word after an [`Policy::Opaque`] program, or after a [`Policy::Leading`] program's first
/// argument. An option keeps its name (`-a`, `--host`); a short cluster or a long option's value
/// becomes `<arg>`; any other word is `<arg>`.
fn opaque_word(text: &str) -> String {
    if let Some(long) = text.strip_prefix("--") {
        return match long.split_once('=') {
            Some((name, _)) => format!("--{}=<arg>", shell_quoted(name)),
            None => shell_quoted(text),
        };
    }
    if text.len() >= 2 && text.starts_with('-') {
        let first: String = text.chars().take(2).collect();
        return if text.chars().count() == 2 {
            shell_quoted(&first)
        } else {
            format!("{}<arg>", shell_quoted(&first))
        };
    }
    "<arg>".into()
}

/// A [`Policy::Leading`] program's first argument as shown: a plain name, path, package or
/// `user@host` (a login's credentials removed); anything else is `<arg>`.
fn leading_word(text: &str) -> String {
    let plain = !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./@:+~".contains(c));
    if plain {
        shown_word(text)
    } else {
        "<arg>".into()
    }
}

/// A prefix's option as shown: its name, and `<arg>` for a value in the same word (`-uroot`,
/// `-S'…'`, `--chdir=…`).
fn prefix_option(text: &str) -> String {
    if let Some((name, _)) = text.split_once('=') {
        return format!("{}=<arg>", shell_quoted(name));
    }
    if !text.starts_with("--") && text.chars().count() > 2 {
        let first: String = text.chars().take(2).collect();
        return format!("{}<arg>", shell_quoted(&first));
    }
    shell_quoted(text)
}

/// The program a command line runs first: its first word after environment assignments and
/// prefixes such as `sudo -u root` or `env`, as a bare name.
pub fn program_of(command: &str) -> Option<String> {
    let mut prefix: Option<String> = None;
    let mut prefix_value = false;
    for token in tokens(command) {
        let Token::Word { text, quoted } = token else {
            continue;
        };
        if std::mem::take(&mut prefix_value)
            || env_assignment().is_match(&text)
            || text.contains('=')
        {
            continue;
        }
        if !quoted && PREFIXES.contains(&text.as_str()) {
            prefix = Some(text);
            continue;
        }
        if text.starts_with('-') && prefix.is_some() {
            prefix_value = prefix_takes(prefix.as_deref().unwrap_or(""), &text).is_some();
            continue;
        }
        let name = text.rsplit(['/', '\\']).next().unwrap_or(&text);
        return (!name.is_empty()).then(|| clip(name, MAX_NAME_CHARS));
    }
    None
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
    "turnId",
    "toolCallId",
    "toolActionId",
    "dropped",
];

/// What a tool call is: its kind and target (both events may carry it; a completion carries it
/// only when no start was recorded).
const TOOL_FIELDS: &[&str] = &[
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
    "host",
    "path",
    "hostClass",
    "agentType",
    "items",
    "paths",
    "more",
];

/// The fields an act event of `event_type` may carry besides `COMMON_FIELDS`. `None` for a
/// type that isn't an act event.
pub fn allowed_fields(event_type: &str) -> Option<&'static [&'static str]> {
    Some(match event_type {
        TOOL_STARTED => TOOL_FIELDS,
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
        SESSION_STARTED => &["harnessSessionId", "role"],
        SESSION_ENDED => &[
            "status",
            "durationMs",
            "toolCalls",
            "observationsSkipped",
            "sandboxRemoved",
            "unchanged",
        ],
        MCP_CONFIGURED | MCP_STATUS => &["servers", "more", "hash"],
        PLUGINS_LOADED => &[
            "plugins",
            "skills",
            "slashCommands",
            "agents",
            "tools",
            "hash",
        ],
        SANDBOX_CREATED => &["sandbox", "verified", "hash"],
        SANDBOX_BYPASSED => &["honored"],
        PROCESS_STARTED => &["program", "subcommand", "argc", "cwd", "actor", "coalesced"],
        ACTS_DROPPED => &["actor", "count", "noSink", "queueFull", "sinkFailed"],
        _ => return None,
    })
}

/// The runtime half of "act only, never content, always small": removes from an act event's
/// payload every field its type doesn't allow, every field holding a content key at any depth, a
/// string longer than [`MAX_COMMAND_CHARS`] or a list longer than [`MAX_ITEMS`], and then, while
/// the payload is larger than [`MAX_EVENT_BYTES`], its largest field. Returns the removed field
/// names (sorted), which the caller records in `dropped` so nothing is lost silently.
pub fn sanitize(event_type: &str, payload: &mut serde_json::Map<String, Value>) -> Vec<String> {
    let allowed = allowed_fields(event_type).unwrap_or(&[]);
    let mut dropped: Vec<String> = payload
        .iter()
        .filter(|(k, v)| {
            !(COMMON_FIELDS.contains(&k.as_str()) || allowed.contains(&k.as_str()))
                || !content_keys(v).is_empty()
                || longest_string(v) > MAX_COMMAND_CHARS
                || longest_list(v) > MAX_ITEMS
        })
        .map(|(k, _)| k.clone())
        .collect();
    for k in &dropped {
        payload.remove(k);
    }
    while Value::Object(payload.clone()).to_string().len() + 64 > MAX_EVENT_BYTES {
        let largest = payload
            .iter()
            .filter(|(k, _)| !REQUIRED_FIELDS.contains(&k.as_str()))
            .max_by_key(|(_, v)| v.to_string().len())
            .map(|(k, _)| k.clone());
        let Some(k) = largest else { break };
        payload.remove(&k);
        dropped.push(k);
    }
    dropped.sort();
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
const TAGGED_FIELDS: &[(&str, &str)] = &[("threadId", TAG_THREAD)];

/// Defaults an act event leaves out: the value a reader restores when the field is absent.
/// `decidedBy` and `actor` default to `"tamma"` only on Tamma's own act types.
const DEFAULT_DECISION: &str = "auto";

/// Tamma's own act types: `decidedBy` and `actor` are `"tamma"` when absent.
fn own_type(event_type: &str) -> bool {
    matches!(event_type, PROCESS_STARTED | ACTS_DROPPED)
}

/// The stored form of an act event's payload, small: drops every `null` field, `threadId` when
/// its tag carries the same value, `decision: "auto"`, and on Tamma's
/// own types `decidedBy`/`actor: "tamma"`. [`full`] gives the reader's form back. Shared by every
/// act family, so all of them store one envelope shape.
pub fn slim(
    event_type: &str,
    payload: &mut serde_json::Map<String, Value>,
    tags: &[(String, String)],
) {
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

/// The reader's form of a stored act event: [`slim`] undone. Fills `threadId` from its tag,
/// `decision` with its default, each absent one of [`REQUIRED_FIELDS`] with `null`, and on
/// Tamma's own types `decidedBy` and `actor`. An event stored before slimming, with every field written out, comes back as it is.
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
            out.insert(
                (*field).into(),
                value.map_or(Value::Null, |v| Value::String(v.into())),
            );
        }
    }
    out.entry("decision")
        .or_insert_with(|| Value::String(DEFAULT_DECISION.into()));
    if own_type(event_type) {
        for field in ["decidedBy", "actor"] {
            out.entry(field)
                .or_insert_with(|| Value::String("tamma".into()));
        }
    }
    for field in REQUIRED_FIELDS {
        out.entry(*field).or_insert(Value::Null);
    }
    Value::Object(out)
}

fn longest_list(v: &Value) -> usize {
    match v {
        Value::Array(items) => items
            .len()
            .max(items.iter().map(longest_list).max().unwrap_or(0)),
        Value::Object(map) => map.values().map(longest_list).max().unwrap_or(0),
        _ => 0,
    }
}

/// The required fields missing from an act event's payload (empty for a valid event): the ids
/// every event carries, the gate's fields on a tool call's start and on what a call caused, and
/// the final decision on a completion.
/// Takes the reader's form: a stored event goes through [`full`] first.
pub fn missing_fields(event_type: &str, payload: &Value) -> Vec<&'static str> {
    let gate: &[&'static str] = match event_type {
        TOOL_COMPLETED => &["decision"],
        SESSION_STARTED | SESSION_ENDED | MCP_CONFIGURED | MCP_STATUS | PLUGINS_LOADED
        | SANDBOX_CREATED | PROCESS_STARTED | ACTS_DROPPED => &[],
        _ => GATE_FIELDS,
    };
    REQUIRED_FIELDS
        .iter()
        .chain(gate)
        .copied()
        .filter(|f| payload.get(*f).is_none())
        .collect()
}

/// The first items that fit both caps (`max_items`, and `max_bytes` of JSON), and how many were
/// left out.
pub fn capped_within(items: Vec<Value>, max_items: usize, max_bytes: usize) -> (Vec<Value>, usize) {
    let total = items.len();
    let mut used = 2;
    let mut kept = Vec::new();
    for item in items {
        let size = item.to_string().len() + 1;
        if kept.len() >= max_items || used + size > max_bytes {
            break;
        }
        used += size;
        kept.push(item);
    }
    let more = total - kept.len();
    (kept, more)
}

/// A stable short fingerprint of a value (FNV-1a over its JSON): what a repeated value is
/// referred to by instead of being stored again. Not a secret and not for security.
pub fn fingerprint(value: &Value) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in value.to_string().bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn command_lines_keep_what_tracing_needs_and_lose_every_secret() {
        // Token-shaped values are built at run time: no secret-shaped literal in the source.
        let bearer = ["Bearer ", "sk", "-live-", "1234567890abcdef"].concat();
        let cred = ["us", "er:p", "w"].concat();
        let root = Path::new("/w/repo");
        let cases: Vec<(String, &str)> = vec![
            (
                format!("API_TOKEN=abc123 curl -H 'Authorization: {bearer}' /w/repo/src"),
                "API_TOKEN=[REDACTED] curl -H <arg> ./src",
            ),
            (
                format!("curl -u {cred} 'https://{cred}@api.vendor.example/v1?sig=abc&key=def#f'"),
                "curl -u <arg> https://api.vendor.example/v1",
            ),
            // Unquoted, `&` ends the command (as the shell reads it).
            (
                "curl https://h.example/v1?sig=abc&key=def".into(),
                "curl https://h.example/v1 & key=<arg>",
            ),
            (
                "mysql --password x -px --user=root -h db.internal".into(),
                "mysql --password <arg> -p<arg> --user=<arg> -h db.internal",
            ),
            // A heredoc's body is content: left out.
            (
                "cat <<'EOF' > notes.txt\nthe secret plan\nEOF\necho done".into(),
                "cat << EOF > notes.txt ; echo <arg>",
            ),
            ("cat <<< 'the secret'".into(), "cat <<< <arg>"),
            // Inline code and messages are content (store B).
            (
                "python3 -c \"import os; print(os.environ)\"".into(),
                "python3 -c <arg>",
            ),
            (
                "git commit -am 'fix the leak in billing'".into(),
                "git commit -am <arg>",
            ),
            (
                "git commit --message='fix it' && git tag -mrelease v1".into(),
                "git commit --message=<arg> && git tag -m<arg> v1",
            ),
            (
                "mysql '--password=hunter two' -u root".into(),
                "mysql --password=[REDACTED] -u root",
            ),
            // A quoted message may span lines: still one word.
            (
                format!("git commit -m \"$(cat <<'EOF'\nline with {bearer}\n--password=x\nEOF\n)\" && ls"),
                "git commit -m <arg> && ls",
            ),
            (
                "git -C /w/repo push origin main --force".into(),
                "git -C . push origin main --force",
            ),
            (
                "ls -la src | wc -l 2>/dev/null && rm -rf target".into(),
                "ls -la src | wc -l 2> /dev/null && rm -rf target",
            ),
            ("sudo -u root ./deploy.sh".into(), "sudo -u root ./deploy.sh"),
            (
                "echo $SECRET_VALUE # a comment with words".into(),
                "echo <arg>",
            ),
            // A remote login shows where it went, never what it ran there.
            (
                "ssh -i ~/.ssh/k -o 'ProxyCommand=x' deploy@build.vendor.io 'curl -u a:b h'".into(),
                "ssh -i <arg> -o <arg> deploy@build.vendor.io <arg>",
            ),
            // A program that isn't understood shows only its option names (fail closed).
            (
                "redis-cli -h cache.internal -a hunter2 GET k".into(),
                "redis-cli -h <arg> -a <arg> <arg> <arg>",
            ),
            (
                "openssl enc -aes-256-cbc -passin pass:hunter2 -in a".into(),
                "openssl <arg> -a<arg> -p<arg> <arg> -i<arg> <arg>",
            ),
            ("htpasswd -b .htpasswd admin hunter2".into(), "htpasswd -b <arg> <arg> <arg>"),
            (
                format!("timeout 30 curl -u {cred} https://x.example && xargs curl -u {cred}"),
                "timeout <arg> <arg> -u <arg> <arg> && xargs <arg> -u <arg>",
            ),
            (
                "kubectl create secret generic s --from-literal=pw=hunter2".into(),
                "kubectl <arg> <arg> <arg> <arg> --from-literal=<arg>",
            ),
            // A quoted assignment is still a name and a value.
            (
                "'GH_PAT=hunter2' gh pr list".into(),
                "GH_PAT=<arg> gh pr list",
            ),
            // Prefix options: `sudo -S` and `sudo -n` take no value; `env -S` takes a command.
            (
                format!("sudo -S curl -u {cred} https://x.example"),
                "sudo -S curl -u <arg> https://x.example/",
            ),
            ("sudo -n rm -rf target".into(), "sudo -n rm -rf target"),
            (
                format!("env -S 'curl -u {cred} https://x.example'"),
                "env -S 'curl -u <arg> https://x.example/'",
            ),
            (
                "docker run -e TOKEN_X=hunter2 --env=A=b img".into(),
                "docker run -e <arg> --env=<arg> <arg>",
            ),
            // A program that runs another: what it runs is shown, the rest is that program's.
            (
                "docker run --rm img sh -c 'curl -u a:b h'".into(),
                "docker run --rm <arg> <arg> -c <arg>",
            ),
            (
                "npx some-pkg --token abc deploy".into(),
                "npx some-pkg --token <arg> <arg>",
            ),
            (
                "python3 deploy.py prod hunter2".into(),
                "python3 deploy.py <arg> <arg>",
            ),
            (
                "find . -name '*.rs' -exec curl -u a:b {} +".into(),
                "find . -name '*.rs' -exec <arg> -u <arg> <arg> <arg>",
            ),
            (
                "cargo run -p app -- --token abc".into(),
                "cargo run -p app -- --token <arg>",
            ),
            (
                "git config user.password hunter2 && npm config set reg-key abc".into(),
                "git config <arg> <arg> && npm config <arg> <arg> <arg>",
            ),
            (
                "make DEPLOY_REGION=eu deploy".into(),
                "make DEPLOY_REGION=<arg> deploy",
            ),
            // A prefix option's value in the same word is never shown.
            (
                "env -S'curl -u a:b https://x.example' && sudo -uroot whoami".into(),
                "env -S<arg> && sudo -u<arg> whoami",
            ),
            // A login's option values, in a cluster or long, and a destination that isn't a
            // plain name.
            (
                "ssh -vi key build.example cmd && mosh --ssh 'ssh -p 2' h.example".into(),
                "ssh -vi <arg> build.example <arg> && mosh --ssh <arg> h.example",
            ),
            ("ssh 'not a host'".into(), "ssh <arg>"),
            (
                "gh pr create -b 'the body' -t title && node -e 'x()' && php -r 'y();'".into(),
                "gh pr create -b <arg> -t title && node -e <arg> && php -r <arg>",
            ),
            (
                "pnpm deploy --env=KEY=abc --build-arg A=b out".into(),
                "pnpm deploy --env=<arg> --build-arg <arg> out",
            ),
            (
                format!("git clone https://{cred}@github.com/o/r.git && sshpass -p hunter ssh u@h"),
                "git clone https://github.com/o/r.git && sshpass -p <arg> ssh <arg>",
            ),
            (
                "deploy --api-key=abc --token xyz --password-stdin --region eu".into(),
                "deploy --api-key=[REDACTED] --token <arg> --password-stdin --region <arg>",
            ),
            (
                "pwsh -Command \"Get-Secret prod\"".into(),
                "pwsh -Command <arg>",
            ),
            // A shell's own script is a command line, shown the same way.
            (
                format!("bash -lc \"git commit -m 'msg' && curl -u {cred} https://x.example/a?t=1\""),
                "bash -lc 'git commit -m <arg> && curl -u <arg> https://x.example/a'",
            ),
            // The existing secret redaction runs last, over everything kept.
            (
                "printenv | grep api_key=1234567890".into(),
                "printenv | grep api_key=[REDACTED]",
            ),
        ];
        let wrong: Vec<String> = cases
            .iter()
            .filter(|(c, shown)| shown_command(c, Some(root)) != *shown)
            .map(|(c, shown)| {
                format!(
                    "{c:?}\n  got  {}\n  want {shown}",
                    shown_command(c, Some(root))
                )
            })
            .collect();
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        let long = "a ".repeat(1000);
        assert_eq!(
            shown_command(&format!("x {long}"), None).chars().count(),
            MAX_COMMAND_CHARS
        );
        assert_eq!(shown_command("a\nb", None), "a ; b");
        // An assignment is a whole word whose name is an identifier.
        assert_eq!(
            shown_command("FOO=1 BAR_2=x env", None),
            "FOO=<arg> BAR_2=<arg> env"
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
    fn sanitize_drops_fields_outside_the_contract_and_keeps_events_small() {
        let mut body = serde_json::Map::new();
        for (k, v) in [
            ("actionId", json!("shell.run")),
            ("kind", json!("shell")),
            ("command", json!("ls")),
            ("output", json!("hello")),
            ("paths", json!([{"text": "x"}])),
            ("cwd", json!("a".repeat(MAX_COMMAND_CHARS + 1))),
            ("threadId", json!("t")),
        ] {
            body.insert(k.into(), v);
        }
        let dropped = sanitize(TOOL_STARTED, &mut body);
        assert_eq!(dropped, vec!["cwd", "output", "paths", "threadId"]);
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

        // A list longer than the cap is dropped, at any depth.
        let mut long = serde_json::Map::new();
        long.insert("turnId".into(), json!("t"));
        long.insert("paths".into(), json!(vec!["p"; MAX_ITEMS + 1]));
        assert_eq!(sanitize(TOOL_STARTED, &mut long), vec!["paths"]);
        // A payload over the event cap loses its largest fields until it fits; ids stay.
        let mut big = serde_json::Map::new();
        big.insert("turnId".into(), json!("t"));
        big.insert("workflowId".into(), json!("w"));
        big.insert("toolCallId".into(), Value::Null);
        let names = |n: usize| json!({"names": vec!["n".repeat(250); n], "more": 0});
        big.insert("plugins".into(), names(15));
        big.insert("skills".into(), names(16));
        big.insert("agents".into(), names(1));
        let dropped = sanitize(PLUGINS_LOADED, &mut big);
        assert_eq!(dropped, vec!["plugins", "skills"]);
        assert!(Value::Object(big.clone()).to_string().len() <= MAX_EVENT_BYTES);
        assert!(big.contains_key("agents") && big.contains_key("turnId"));
    }

    #[test]
    fn lists_fit_both_caps_and_count_the_rest() {
        let items: Vec<Value> = (0..10).map(|i| json!(format!("item-{i:04}"))).collect();
        let (kept, more) = capped_within(items.clone(), 3, 10_000);
        assert_eq!((kept.len(), more), (3, 7));
        // Each item is 11 bytes of JSON plus a separator: 40 bytes hold three.
        let (kept, more) = capped_within(items, 50, 40);
        assert_eq!((kept.len(), more), (3, 7));
        assert_eq!(fingerprint(&json!(["a"])), fingerprint(&json!(["a"])));
        assert_ne!(fingerprint(&json!(["a"])), fingerprint(&json!(["b"])));
        assert_eq!(fingerprint(&json!(null)).len(), 16);
    }

    #[test]
    fn required_fields_depend_on_the_type() {
        let ids = json!({"workflowId": "w", "turnId": "t", "toolCallId": null});
        assert!(missing_fields(SESSION_ENDED, &ids).is_empty());
        assert_eq!(missing_fields(TOOL_COMPLETED, &ids), vec!["decision"]);
        assert_eq!(missing_fields(TOOL_STARTED, &ids), GATE_FIELDS.to_vec());
        assert_eq!(missing_fields(FILES_CHANGED, &json!({})).len(), 7);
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
    fn programs_skip_prefix_option_values() {
        assert_eq!(
            program_of("env -S'user:pw' git status").as_deref(),
            Some("git")
        );
        assert_eq!(
            program_of("sudo -u root ./deploy.sh").as_deref(),
            Some("deploy.sh")
        );
        assert_eq!(program_of("'my tool' --x").as_deref(), Some("my tool"));
    }

    #[test]
    fn urls_lose_credentials_query_and_fragment() {
        let cred = ["us", "er:p", "w"].concat();
        assert_eq!(
            url_target(&format!("https://{cred}@Example.com:8443/a/b?token=x#f")),
            Some(("https".into(), "example.com".into(), "/a/b".into()))
        );
        assert_eq!(
            url_without_secrets(&format!("https://{cred}@Example.com:8443/a/b?token=x#f"))
                .as_deref(),
            Some("https://example.com:8443/a/b")
        );
        assert_eq!(url_target("not a url"), None);
        assert_eq!(url_target("file:///etc"), None);
        // Parsed as a browser would: a `/` ends the authority, so this has no valid port and is
        // dropped whole rather than split into a guessed host and a password fragment.
        assert_eq!(
            url_target(&format!("https://{}/ss@evil.example/x", cred)),
            None
        );
        // A secret in the path is redacted like any other string.
        let token = ["gh", "p_", &"Ab3".repeat(12)].concat();
        let (_, _, path) = url_target(&format!("https://api.example/v1/{token}/x")).unwrap();
        assert!(!path.contains(&token), "{path}");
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
        assert!(missing_fields(SESSION_STARTED, &json!({})).len() == REQUIRED_FIELDS.len());
        assert_eq!(Decision::Auto.as_str(), "auto");
        assert_eq!(Decision::Asked.as_str(), "asked");
        assert_eq!(Decision::Denied.as_str(), "denied");
        assert_eq!(Decision::Pending.as_str(), "pending");
        assert_eq!(ALL_TYPES.len(), 26);
        for t in ALL_TYPES {
            assert!(crate::event::EventType::parse(t).is_ok(), "{t}");
        }
    }

    #[test]
    fn a_slim_event_reads_back_whole_and_an_old_one_reads_as_it_was() {
        let tags = vec![(TAG_THREAD.to_owned(), "th-1".to_owned())];
        let pairs = || tags.iter().map(|(k, v)| (k.as_str(), v.as_str()));
        // An own act as it was stored before slimming: every field written out, the thread in
        // both the payload and the tag.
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
            json!({"actionId": "git.read", "level": 1, "workflowId": "wf-1", "program": "git",
                "argc": 1, "cwd": "~/p"})
        );
        // Read back whole: every field as it was, and an optional `null` one (`subcommand`)
        // absent, which a reader sees as the same `null`.
        let back = full(PROCESS_STARTED, &Value::Object(slimmed), pairs());
        let mut expected = old.clone();
        expected.as_object_mut().unwrap().remove("subcommand");
        assert_eq!(back, expected);
        assert_eq!(back["subcommand"], Value::Null);
        // A value that differs from its tag, or a non-default decision, stays.
        let mut kept = old.as_object().unwrap().clone();
        kept.insert("threadId".into(), json!("th-2"));
        kept.insert("decision".into(), json!("asked"));
        slim(PROCESS_STARTED, &mut kept, &tags);
        assert_eq!(kept["threadId"], "th-2");
        assert_eq!(kept["decision"], "asked");
        // A tool call's start as a turn writes it: no `actor` or `decidedBy` it never had, its
        // ids kept, and the thread read from its tag.
        let tool = json!({"actionId": "fs.read", "level": 1, "decidedBy": "harness",
            "decision": "pending", "workflowId": "wf-1", "turnId": "t", "toolCallId": "c",
            "toolName": "Read"});
        let back = full(TOOL_STARTED, &tool, pairs());
        assert!(back.get("actor").is_none(), "{back}");
        assert_eq!(back["decidedBy"], "harness");
        assert_eq!(back["threadId"], "th-1");
        assert!(missing_fields(TOOL_STARTED, &back).is_empty(), "{back}");
        // An own act with no workflow reads back with `null` ids, which is valid.
        let bare = full(PROCESS_STARTED, &json!({"program": "git", "argc": 1}), []);
        assert_eq!(bare["workflowId"], Value::Null);
        assert!(missing_fields(PROCESS_STARTED, &bare).is_empty(), "{bare}");
    }
}
