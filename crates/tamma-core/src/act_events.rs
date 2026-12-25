//! Act events: the record of what an agent or Tamma did, never what it saw or wrote.
//!
//! This module is the single source of truth for the `ACT.*` event family. The contract in
//! prose, with every field, is `docs/spec/ACT-EVENTS.md`; the two must change together.
//!
//! The rule: every action (a tool call of any provider's agent, or something Tamma does in a
//! run's checkout) is an event that names the act, as tracing needs it: the action id, the
//! program and its command line, paths, the host and path a fetch reaches, commit shas, branches
//! and remote names. Secrets never: every string passes [`crate::redact::redact`], a URL loses its
//! credentials, query and fragment, and a command line is default deny: every option value and
//! argument is `<arg>` except a few named, value-safe positions ([`shown_command`]). Content
//! never: no output, file contents, diffs, bodies, prompts, commit messages, inline code or
//! heredoc bodies. Those belong in the context store (store B) once it exists. Sizes stand in.
//!
//! Store A is permanent, so every event is small: lists, names, paths and command lines are
//! capped ([`MAX_ITEMS`], [`MAX_NAME_CHARS`], [`MAX_COMMAND_CHARS`]), a whole payload is at most
//! [`MAX_EVENT_BYTES`], and [`sanitize`] enforces all of it when an event is written.
//!
//! Every act event carries `workflowId`, `turnId` and `toolCallId` in its payload (the last is
//! `null` for turn-level facts and for what a turn's end observes) and is tagged `threadId`, so a
//! thread's own acts are one tag query. [`STORAGE_CLEARED`], Tamma's own act outside any turn,
//! has all three `null` and no tag.

use std::path::Path;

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
/// Tamma cleared one item of its own storage (the Storage page): a file or folder removed, a
/// folder emptied, or a log truncated, and what that freed.
pub const STORAGE_CLEARED: &str = "ACT.STORAGE.CLEARED";
/// Tamma wrote one of its own state files (its provider accounts and rankings, ...) in full,
/// all or nothing: which file, how many bytes, and whether it was written.
pub const STATE_WRITTEN: &str = "ACT.STATE.WRITTEN";
/// Tamma removed one of its own state files: which file, and whether it is gone. A sweep of
/// many of its own folders at once is one event with the counts.
pub const STATE_REMOVED: &str = "ACT.STATE.REMOVED";
/// Tamma itself asked a web host for something: the host, what for, and how it ended.
pub const WEB_REQUESTED: &str = "ACT.WEB.REQUESTED";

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
    STORAGE_CLEARED,
    STATE_WRITTEN,
    STATE_REMOVED,
    WEB_REQUESTED,
];

/// The one tag every act event carries: its thread.
pub const TAG_THREAD: &str = "threadId";

/// The ids every act event has, never removed to fit the size cap. `workflowId` and
/// `toolCallId` may be left out for their defaults ([`slim`]).
pub const REQUIRED_FIELDS: &[&str] = &["workflowId", "turnId", "toolCallId"];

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
    /// Not known: the turn held more unanswered gate answers than it keeps, so a call with no
    /// answer on record may have had one. Recorded with `decidedBy: "unknown"`.
    Unknown,
}

impl Decision {
    pub fn as_str(self) -> &'static str {
        match self {
            Decision::Auto => "auto",
            Decision::Asked => "asked",
            Decision::Denied => "denied",
            Decision::Pending => "pending",
            Decision::Unknown => "unknown",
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

/// A path as an act event shows it: relative to `root` when inside it, else with home folders
/// replaced by `~` and other absolute paths redacted ([`crate::redact::redact_local_paths`]).
pub fn shown_path(path: &str, root: Option<&Path>) -> String {
    let p = Path::new(path);
    if let Some(rel) = root.and_then(|r| p.strip_prefix(r).ok()) {
        // With `/` on Windows too: the same name on every system, and each part is checked
        // for a credential below (which splits at `/`).
        let rel = rel.to_string_lossy();
        let rel = if cfg!(windows) {
            std::borrow::Cow::Owned(rel.replace('\\', "/"))
        } else {
            rel
        };
        return clip(
            &without_credentials(if rel.is_empty() { "." } else { &rel }),
            MAX_NAME_CHARS,
        );
    }
    let homed = crate::homes::scrub_with_homes(path, &[]);
    let local = crate::redact::redact_local_paths(&homed);
    clip(&without_credentials(&local), MAX_NAME_CHARS)
}

/// Whether a name holds a credential anywhere, including after a separator or glued to the
/// text before it (`thr-<token>`, `key.<token>.pem`), in time linear in the name.
fn holds_credential(name: &str) -> bool {
    crate::redact::contains_known_token(name)
}

/// A path with each part named like a credential replaced, then other secrets redacted.
fn without_credentials(path: &str) -> String {
    let parts: Vec<&str> = path
        .split('/')
        .map(|part| {
            if holds_credential(part) {
                crate::redact::REDACTED
            } else {
                part
            }
        })
        .collect();
    crate::redact::redact(&parts.join("/"))
}

/// A shell token: a word (quotes removed), or an operator.
#[derive(Debug, PartialEq)]
enum Token {
    Word { text: String, quoted: bool },
    Op(String),
}

/// The index after the line continuations (`\` then `\n`) that start at `at`: `at` itself when
/// none does. The shell removes them before it reads words and operators. A `\` before a CRLF
/// is none: it escapes the `\r`, which stays in the word (bash, zsh and dash alike).
fn after_continuations(chars: &[char], mut at: usize) -> usize {
    while chars.get(at) == Some(&'\\') && chars.get(at + 1) == Some(&'\n') {
        at += 2;
    }
    at
}

/// Splits a command into words and operators as a POSIX shell reads it: a quoted word may span
/// lines, `#` starts a comment to the end of its line, a newline ends a command (`;`), and a
/// heredoc's body (the lines after `<<DELIM`, up to `DELIM`) is left out. A backslash stays in
/// its word (except a line continuation): it may be a Windows path's separator rather than an
/// escape (`C:\Users\<name>`), and a word holding one is never shown. A `\r`, a `\` before a
/// CRLF too, like every other control or BiDi character, is part of its word as it is to the
/// shell (only a space or a tab separates words), so that word is never shown and a heredoc
/// line holding one isn't its delimiter. A `\` before a CRLF was meant as a continuation, so
/// what the shell reads after it isn't what its author meant (`curl -u \` CRLF `<password>`
/// runs the password as a program): no word after it is shown.
fn tokens(command: &str) -> Vec<Token> {
    /// A heredoc delimiter no line equals: a line never holds a newline.
    const UNMATCHED_DELIMITER: &str = "\n";
    /// A word that is never shown (a NUL is not plain).
    const HIDDEN_WORD: &str = "\0";
    struct Words {
        out: Vec<Token>,
        word: String,
        quoted: bool,
        in_word: bool,
        /// The next word is a heredoc's delimiter; `Some(true)` for `<<-`, whose lines lose
        /// their leading tabs before they are compared.
        want_delim: Option<bool>,
        /// Delimiters whose bodies start after the current line, whether tabs are dropped, and
        /// whether the delimiter was quoted.
        heredocs: Vec<(String, bool, bool)>,
        /// A `\` before a CRLF came earlier: no word from here on is shown.
        hidden: bool,
    }
    impl Words {
        fn flush(&mut self) {
            if self.in_word {
                let text = std::mem::take(&mut self.word);
                if let Some(tabs) = self.want_delim.take() {
                    // A delimiter holding a backslash ends at a line the shell decides by
                    // whether the backslash was quoted (`<<\EOF` vs `<<"E\OF"`), and one
                    // written `$'EOF'` at a line the word here doesn't spell: neither can be
                    // told here, so the body runs to the end of the input (fail closed). Any
                    // other `$` too (`<<$EOF` ends at `$EOF`, and the shell runs the line after
                    // it, which may be what the body was meant to hold).
                    let delim = if text.contains(['\\', '$']) {
                        UNMATCHED_DELIMITER.into()
                    } else {
                        text.clone()
                    };
                    self.heredocs.push((delim, tabs, self.quoted));
                }
                self.out.push(Token::Word {
                    text: if self.hidden {
                        HIDDEN_WORD.into()
                    } else {
                        text
                    },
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
        want_delim: None,
        heredocs: Vec::new(),
        hidden: false,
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
            // ANSI-C quoting (`$'…'`): a backslash escapes, even a quote, so one inside makes
            // where it ends unknowable here: then it runs to the end of the input (fail closed).
            '$' if chars.get(i + 1) == Some(&'\'') => {
                w.in_word = true;
                w.quoted = true;
                let close = chars[i + 2..]
                    .iter()
                    .position(|x| matches!(x, '\'' | '\\'))
                    .map(|p| i + 2 + p)
                    .filter(|&p| chars[p] == '\'')
                    .unwrap_or(chars.len());
                w.word.push('$');
                w.word.extend(&chars[i + 2..close]);
                i = close;
            }
            '"' => {
                w.in_word = true;
                w.quoted = true;
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    // An expansion inside the quotes may hold quotes of its own.
                    if chars[i] == '`'
                        || chars[i] == '$' && matches!(chars.get(i + 1), Some('(' | '{'))
                    {
                        let end = expansion_end(&chars, i);
                        w.word.extend(&chars[i..=end]);
                        i = end + 1;
                        continue;
                    }
                    if chars[i] == '\\' && i + 1 < chars.len() {
                        w.word.push('\\');
                        i += 1;
                    }
                    w.word.push(chars[i]);
                    i += 1;
                }
            }
            '\\' => match chars.get(i + 1) {
                // A line continuation joins the lines.
                Some('\n') => i = after_continuations(&chars, i) - 1,
                Some(n) => {
                    w.hidden |= *n == '\r' && chars.get(i + 2) == Some(&'\n');
                    w.in_word = true;
                    w.word.push('\\');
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
                for (delim, tabs, quoted) in std::mem::take(&mut w.heredocs) {
                    // An unquoted delimiter's body joins a line ending in an odd run of `\` to
                    // the next (an even run is escaped backslashes): the line read so far.
                    let mut joined = String::new();
                    let mut continued = false;
                    while pos < chars.len() {
                        let end = chars[pos..]
                            .iter()
                            .position(|x| *x == '\n')
                            .map_or(chars.len(), |p| pos + p);
                        let line: String = chars[pos..end].iter().collect();
                        pos = end + 1;
                        // `<<-` drops leading tabs where a line starts, not after a join.
                        let line = if tabs && !continued {
                            line.trim_start_matches('\t')
                        } else {
                            &line
                        };
                        let trailing = line.chars().rev().take_while(|c| *c == '\\').count();
                        if !quoted && trailing % 2 == 1 {
                            joined.push_str(&line[..line.len() - 1]);
                            continued = true;
                            continue;
                        }
                        joined.push_str(line);
                        // The shell ends the body only at the delimiter exactly: an indented
                        // or padded one is still body.
                        if joined == delim {
                            // Lines that join into it end the body in bash and zsh, not in
                            // dash: where it ends can't be told, so it runs to the end.
                            if continued {
                                pos = chars.len() + 1;
                            }
                            break;
                        }
                        joined.clear();
                        continued = false;
                    }
                }
                i = pos - 1;
            }
            // Only a space or a tab separates words: any other blank (a non-breaking space) is
            // part of the word to the shell, so a delimiter followed by one isn't the plain word.
            ' ' | '\t' => w.flush(),
            // A command substitution (`$(…)`, `<(…)`, `>(…)`, backticks) or a parameter
            // expansion (`${…}`) is one word, kept with its delimiters so that it is never shown.
            '`' => {
                w.in_word = true;
                let end = expansion_end(&chars, i);
                w.word.extend(&chars[i..=end]);
                i = end;
            }
            '$' | '<' | '>'
                if chars.get(i + 1) == Some(&'(') || c == '$' && chars.get(i + 1) == Some(&'{') =>
            {
                if c != '$' {
                    w.flush();
                }
                w.in_word = true;
                let end = expansion_end(&chars, i);
                w.word.extend(&chars[i..=end]);
                i = end;
            }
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
                let fd_len = op.len();
                op.push(c);
                // Only a shell operator's own characters join it, so a heredoc after `|`, `&`
                // or `(` is an operator of its own (`x|<<EOF`). A line continuation inside one
                // is removed first (`<\⏎<EOF` is `<<EOF`).
                loop {
                    let next = after_continuations(&chars, i + 1);
                    match chars.get(next) {
                        Some(&n) if joins(&op[fd_len..], n) => {
                            op.push(n);
                            i = next;
                        }
                        _ => break,
                    }
                }
                // The operator after its fd (`3<<EOF`, `10<<-EOF`, `0<<<word`).
                let bare = &op[fd_len..];
                w.want_delim = (bare.starts_with("<<") && bare != "<<<").then_some(bare == "<<-");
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

/// Whether `n` continues the shell operator `op` (its fd left off): `||`, `|&`, `&&`, `&>`,
/// `&>>`, `<<`, `<<-`, `<<<`, `<&`, `<&-`, `<>`, `>>`, `>&`, `>&-`, `>|`.
fn joins(op: &str, n: char) -> bool {
    match op {
        "|" => matches!(n, '|' | '&'),
        "&" => matches!(n, '&' | '>'),
        "&>" | ">" if n == '>' => true,
        "<" => matches!(n, '<' | '&' | '>'),
        "<<" => matches!(n, '<' | '-'),
        "<&" | ">&" => n == '-',
        ">" => matches!(n, '&' | '|'),
        _ => false,
    }
}

/// The index of the close of the expansion that starts at `chars[at]` (`$(`, `${`, `<(`, `>(`
/// or a backtick). Default deny: only plain content is read through (letters, digits, blanks,
/// `-_./=:,+@%^~*!?[]`, and nested brackets of its own kind, as in `$((1 + 2))`). Anything else
/// (a quote, an escape, another expansion, a comment, a heredoc, a newline, an operator) may
/// hold a close of its own, as may a `case` pattern (`a)`), and where the expansion ends can't
/// be told without running a shell: then it is the end of the input (fail closed).
fn expansion_end(chars: &[char], at: usize) -> usize {
    let last = chars.len() - 1;
    let (open, close, start) = match chars[at] {
        '`' => (None, '`', at + 1),
        _ if chars[at + 1] == '{' => (Some('{'), '}', at + 2),
        _ => (Some('('), ')', at + 2),
    };
    let mut depth = 1usize;
    for (end, &c) in chars.iter().enumerate().skip(start) {
        if c == close {
            depth -= 1;
            if depth == 0 {
                let content: String = chars[start..end].iter().collect();
                if content
                    .split(|c: char| !c.is_ascii_alphabetic())
                    .any(|word| word == "case")
                {
                    return last;
                }
                return end;
            }
        } else if Some(c) == open {
            depth += 1;
        } else if !(c.is_ascii_alphanumeric()
            || matches!(c, ' ' | '\t')
            || "-_./=:,+@%^~*!?[]".contains(c))
        {
            return last;
        }
    }
    last
}

/// How a program's arguments (the words that are not options) are shown. Every other argument,
/// and every option's value, is `<arg>`: nothing says which word is a password, a token, a
/// pattern or content, so only the positions named here are shown, and only when they are plain
/// names.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Shows {
    /// No argument.
    Nothing,
    /// Its first argument when it is a subcommand name (`cargo test`, `docker run`, `make all`).
    Subcommand,
    /// Every argument that is a plain path (`ls src`, `rm -rf target`).
    Paths,
    /// Git: a known subcommand, then the refs and paths after it (`git push origin main`). A
    /// subcommand that sets configuration or searches shows nothing after it.
    Git,
    /// Its first argument when it is a plain name: what it runs or reaches (`ssh host`,
    /// `python app.py`, `bash build.sh`). Every word after it belongs to that.
    Leading,
}

fn shows(program: &str) -> Shows {
    match program {
        "git" => Shows::Git,
        "ls" | "cat" | "head" | "tail" | "mkdir" | "rmdir" | "rm" | "cp" | "mv" | "touch"
        | "chmod" | "ln" | "cd" | "du" | "stat" | "file" | "tree" | "wc" | "diff" => Shows::Paths,
        "cargo" | "rustup" | "npm" | "pnpm" | "yarn" | "go" | "make" | "swift" | "mvn"
        | "gradle" | "docker" | "podman" | "helm" | "kubectl" | "gh" | "uv" | "pip" | "pip3"
        | "brew" | "xcrun" => Shows::Subcommand,
        "ssh" | "mosh" | "python" | "python3" | "node" | "deno" | "bun" | "ruby" | "perl"
        | "php" => Shows::Leading,
        p if SHELLS.contains(&p) => Shows::Leading,
        _ => Shows::Nothing,
    }
}

/// Programs that run their `-c` value as a shell script (content: never shown).
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "ash", "fish", "mksh"];

/// Short options known to take no value, per program: a cluster of only these is shown whole
/// and leaves the next word an argument. Any other short option may take the next word as its
/// value, so the arguments after it are `<arg>`.
fn flag_letters(program: &str) -> &'static str {
    match program {
        "ls" => "laAhtrRS1dFG",
        "rm" => "rfRivd",
        "cp" => "rRfaipvn",
        "mv" => "finv",
        "mkdir" => "pv",
        "ln" => "sfvn",
        "chmod" => "Rv",
        "wc" => "lwcm",
        "du" => "shac",
        "diff" => "uqrN",
        "git" => "aAfqv",
        "ssh" | "mosh" => "46AaCfGgKkMNnqsTtVvXxYy",
        "python" | "python3" => "uBdEiIOqsSv",
        p if SHELLS.contains(&p) => "lieuxsvn",
        _ => "",
    }
}

/// Short options known to take the next word as their value, per program: hidden, and the
/// arguments after it are still read in place.
fn value_letters(program: &str) -> &'static str {
    match program {
        "git" => "Cc",
        "ssh" | "mosh" => "bcDEeFIiJLlmOopQRSWw",
        "python" | "python3" => "cmWX",
        p if SHELLS.contains(&p) => "co",
        _ => "",
    }
}

/// Value options after which the rest of the command is that value's: `python -c <code>`,
/// `python -m <module> <its arguments>`, a shell's `-c <script>`.
fn closing_letters(program: &str) -> &'static str {
    match program {
        "python" | "python3" => "cm",
        p if SHELLS.contains(&p) => "c",
        _ => "",
    }
}

/// Git subcommands whose arguments are refs, paths and remote names.
const GIT_SUBCOMMANDS: &[&str] = &[
    "status",
    "diff",
    "log",
    "show",
    "add",
    "rm",
    "mv",
    "restore",
    "checkout",
    "switch",
    "branch",
    "commit",
    "push",
    "pull",
    "fetch",
    "merge",
    "rebase",
    "reset",
    "stash",
    "tag",
    "clone",
    "cherry-pick",
    "revert",
    "init",
    "worktree",
    "remote",
    "blame",
    "rev-parse",
    "describe",
    "clean",
    "reflog",
    "ls-files",
    "for-each-ref",
    "symbolic-ref",
];

/// `find`'s primaries: named whole. `-exec` and the like run a command (content).
const FIND_PRIMARIES: &[&str] = &[
    "name", "iname", "path", "ipath", "type", "maxdepth", "mindepth", "newer", "mtime", "mmin",
    "size", "delete", "print", "print0", "prune", "empty", "not", "o", "a", "and", "or", "regex",
    "exec", "execdir", "ok", "okdir",
];

/// A control or BiDi character. A URL parser drops some (a tab, `\n`, `\r`) wherever they are,
/// so `SECRET\rhttps://h` would parse with `SECRET` in its scheme: a URL holding one is not
/// read as a URL, and its word is hidden whole.
fn invisible(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        )
}

/// What a web fetch reached: its scheme, host and path, the path shown as a command line shows
/// it ([`url_path`]). No credentials, query or fragment. `None` when the URL doesn't parse or
/// has no host.
pub fn url_target(raw: &str) -> Option<(String, String, String)> {
    // Blanks around the URL are dropped; a control or BiDi character inside it isn't read past.
    let raw = raw.trim_matches(|c: char| c.is_ascii_whitespace());
    // A URL parser reads a backslash as a path separator; a shell or a client may not.
    if raw.contains('\\') || raw.chars().any(invisible) {
        return None;
    }
    let url = url::Url::parse(raw).ok()?;
    let host = url
        .host_str()
        .filter(|h| !h.is_empty())?
        .to_ascii_lowercase();
    Some((url.scheme().to_owned(), host, url_path(&url).to_owned()))
}

/// A URL's path as stored: `/` when it has none, else `/<arg>`. A path can be a secret (a
/// webhook's, a signed link's, a token in a REST path), and no redaction pattern knows them all.
fn url_path(url: &url::Url) -> &'static str {
    if matches!(url.path(), "" | "/") {
        "/"
    } else {
        "/<arg>"
    }
}

/// Whether a word runs a command, reads one's output or expands a parameter when the shell
/// reads it: `$(…)`, backticks, `<(…)`, `>(…)`, `${…}`. Such a word is never shown.
fn substitutes(text: &str) -> bool {
    ["$(", "`", "<(", ">(", "${"]
        .iter()
        .any(|s| text.contains(s))
}

/// A plain name, path, ref or `user@host`: letters, digits and `-_./@:+~^`, no `=`.
fn plain(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./@:+~^".contains(c))
}

/// A URL in a command line: its scheme and host (and port), its path as [`url_path`]. No
/// credentials, query or fragment. `None` when it doesn't parse as a URL with a host.
fn url_host(raw: &str) -> Option<String> {
    if raw.chars().any(invisible) {
        return None;
    }
    let url = url::Url::parse(raw.trim()).ok()?;
    let host = url.host_str().filter(|h| !h.is_empty())?;
    let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
    Some(format!("{}://{host}{port}{}", url.scheme(), url_path(&url)))
}

/// A shown argument: a URL's scheme and host ([`url_host`]); a plain word, with a login
/// (`name@host`) and an scp-style path (`host:path`, which shows neither part) hidden; anything
/// else `<arg>`, including a word with more than one `@`, `name:password@host`, a word holding a
/// backslash and another user's home (`~name/…`).
fn shown_word(text: &str) -> String {
    // A backslash is a shell escape here, but a URL parser reads it as a path separator
    // (`https://u:1234\@h` would show `u:1234` as a host and port).
    if substitutes(text) || text.contains('\\') {
        return "<arg>".into();
    }
    if text.contains("://") {
        return url_host(text).unwrap_or_else(|| "<arg>".into());
    }
    if !plain(text) || text.starts_with('~') && !(text == "~" || text.starts_with("~/")) {
        return "<arg>".into();
    }
    // A login shows its host, and a login's scp-style path its host only. A word with more than
    // one `@`, or with a `:` before its `@` (`user:password@host`, or a path holding `@`), can't
    // be split safely: it is hidden, as is an scp-style path with no login (`host:path`).
    let host = match text.matches('@').count() {
        0 if text.contains(':') => return "<arg>".into(),
        0 => text,
        1 => match text.split_once('@') {
            Some((login, host)) if !login.contains(':') => host,
            _ => return "<arg>".into(),
        },
        _ => return "<arg>".into(),
    };
    let login = if host.len() < text.len() {
        "<arg>@"
    } else {
        ""
    };
    match host.split_once(':') {
        Some((host, _)) => format!("{login}{host}:<arg>"),
        None => format!("{login}{host}"),
    }
}

/// An option as shown: its name, and `<arg>` for a value in the same word (`--token=<arg>`,
/// `-p<arg>`). A name that isn't one (letters, digits, `-`) is `<arg>`.
fn option_name(text: &str, flags: &str) -> String {
    if let Some(long) = text.strip_prefix("--") {
        let (name, value) = match long.split_once('=') {
            Some((n, _)) => (n, true),
            None => (long, false),
        };
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return "<arg>".into();
        }
        return if value {
            format!("--{name}=<arg>")
        } else {
            format!("--{name}")
        };
    }
    let letters = &text[1..];
    if letters
        .chars()
        .all(|c| c.is_ascii_alphanumeric() && flags.contains(c))
    {
        return text.to_owned();
    }
    match letters.chars().next() {
        // A digit may start a number given as an option (`-123456`), which may be a PIN: none
        // of it is shown (a count is [`count`]'s).
        Some(first) if first.is_ascii_digit() => "-<arg>".into(),
        Some(first) if first.is_ascii_alphanumeric() && letters.chars().count() == 1 => {
            format!("-{first}")
        }
        Some(first) if first.is_ascii_alphanumeric() => format!("-{first}<arg>"),
        _ => "<arg>".into(),
    }
}

/// A count given as a short option to a program that takes one (`head -20`), at most 4 digits:
/// shown, and it takes no value. A longer number, or any other program's, may be a PIN or a code.
fn count(program: &str, text: &str) -> bool {
    matches!(program, "head" | "tail")
        && (2..=5).contains(&text.len())
        && text[1..].chars().all(|c| c.is_ascii_digit())
}

/// A command line as an act event shows it: default deny. Shown: each program, operators and
/// redirections, option names, an environment variable's name, URLs without their credentials,
/// query and fragment, and the few argument positions [`Shows`] names, when they are plain names.
/// Everything else is `<arg>`: every option value, every other argument, environment values, a
/// shell's `-c` script and any word that expands a command (`$(…)`). Heredoc bodies and
/// comments are left out. The home folder becomes `~`, the checkout `.`, and the line passes
/// [`crate::redact::redact`]. Clipped to [`MAX_COMMAND_CHARS`].
pub fn shown_command(command: &str, root: Option<&Path>) -> String {
    clip(&shown_command_unclipped(command, root), MAX_COMMAND_CHARS)
}

/// [`shown_command`] at any length, for a record that clips it to a limit of its own (a
/// handoff record keeps the same command line, longer).
pub fn shown_command_unclipped(command: &str, root: Option<&Path>) -> String {
    let mut line = rendered(command);
    if let Some(root) = root.map(|r| r.to_string_lossy().into_owned()) {
        if !root.is_empty() && root != "/" {
            line = line.replace(&format!("{root}/"), "./").replace(&root, ".");
        }
    }
    let line = crate::homes::scrub_with_homes(&line, &[]);
    crate::redact::redact(&line)
}

/// Where the current simple command is.
#[derive(Debug, Default)]
struct Simple {
    /// The program, once seen.
    program: Option<String>,
    /// The prefix being read (`sudo`), and whether its last option takes the next word.
    prefix: Option<String>,
    prefix_value: bool,
    /// The next word is an option's value.
    value_next: bool,
    /// An option that may have taken the next word was seen: later arguments are `<arg>`.
    unsure: bool,
    /// Nothing after this is shown (after `--`, `find -exec`, git's `config`, a leading
    /// argument).
    closed: bool,
    /// Arguments seen.
    args: usize,
    /// The next word is a name an option takes (`cargo test -p <crate>`): shown when plain.
    name_next: bool,
    /// Git's subcommand, or the subcommand of a program that [`Shows::Subcommand`].
    subcommand: Option<String>,
}

fn rendered(command: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut cmd = Simple::default();
    let mut redirect_target = false;
    let mut here_string = false;
    for token in tokens(command) {
        let (text, quoted) = match token {
            Token::Op(op) => {
                let redirect = op.contains('<') || op.contains('>');
                if !redirect {
                    cmd = Simple::default();
                }
                redirect_target = redirect;
                here_string = op.trim_start_matches(|c: char| c.is_ascii_digit()) == "<<<";
                if !(out.last().is_some_and(|l| l == ";") && op == ";") {
                    out.push(op);
                }
                continue;
            }
            Token::Word { text, quoted } => (text, quoted),
        };
        if std::mem::take(&mut redirect_target) {
            // A redirect's file is a path; a here-string is content.
            out.push(if std::mem::take(&mut here_string) {
                "<arg>".into()
            } else {
                shown_word(&text)
            });
            continue;
        }
        let Some(program) = cmd.program.clone() else {
            out.push(before_program(&mut cmd, text, quoted));
            continue;
        };
        out.push(argument(&mut cmd, &program, &text));
    }
    while out.last().is_some_and(|l| l == ";") {
        out.pop();
    }
    out.join(" ")
}

/// A word before the program: an environment assignment, a prefix and its options, or the
/// program itself.
fn before_program(cmd: &mut Simple, text: String, quoted: bool) -> String {
    if std::mem::take(&mut cmd.prefix_value) {
        // A prefix's value: a user, folder or duration when plain.
        return if plain(&text) { text } else { "<arg>".into() };
    }
    if let Some((name, _)) = text.split_once('=').filter(|(n, _)| identifier(n)) {
        // Quoted or not, a variable and its value: the value is never shown.
        return format!("{name}=<arg>");
    }
    if !quoted && PREFIXES.contains(&text.as_str()) {
        cmd.prefix = Some(text.clone());
        return text;
    }
    if text.starts_with('-') && text.len() > 1 && cmd.prefix.is_some() {
        let prefix = cmd.prefix.as_deref().unwrap_or("");
        cmd.prefix_value = prefix_takes_value(prefix, &text);
        return option_name(&text, prefix_flags(prefix));
    }
    if cmd.prefix.as_deref() == Some("timeout") && cmd.args == 0 {
        // `timeout`'s duration.
        cmd.args = 1;
        return if plain(&text) { text } else { "<arg>".into() };
    }
    if !plain(&text) || text.contains(['@', ':']) {
        // Not a program name (a login, a URL, a drive): nothing after it is read as one
        // program's arguments.
        cmd.program = Some(String::new());
        cmd.closed = true;
        return "<arg>".into();
    }
    let name = text.rsplit('/').next().unwrap_or(&text);
    cmd.program = Some(name.to_ascii_lowercase());
    cmd.args = 0;
    shown_word(&text)
}

/// A word after the program.
fn argument(cmd: &mut Simple, program: &str, text: &str) -> String {
    if std::mem::take(&mut cmd.name_next) {
        return if subcommand_name(text) {
            text.to_owned()
        } else {
            "<arg>".into()
        };
    }
    if std::mem::take(&mut cmd.value_next) || cmd.closed && !text.starts_with('-') {
        return "<arg>".into();
    }
    if substitutes(text) {
        return "<arg>".into();
    }
    if text == "--" {
        cmd.closed = true;
        return "--".into();
    }
    if text.starts_with('-') && text.len() > 1 {
        if cmd.closed {
            return option_name(text, "");
        }
        return option(cmd, program, text);
    }
    if text.contains("://") {
        return shown_word(text);
    }
    if let Some((name, _)) = text.split_once('=') {
        // `make NAME=value`: a name and a value, not an argument. Only where an argument would
        // be shown, and only when the name is an identifier.
        return if identifier(name) && !cmd.unsure && shows(program) != Shows::Nothing {
            format!("{name}=<arg>")
        } else {
            "<arg>".into()
        };
    }
    cmd.args += 1;
    if cmd.unsure {
        return "<arg>".into();
    }
    match shows(program) {
        Shows::Nothing => "<arg>".into(),
        Shows::Paths => shown_word(text),
        Shows::Subcommand if cmd.args == 1 && subcommand_name(text) => {
            cmd.subcommand = Some(text.to_owned());
            text.to_owned()
        }
        // The script `npm run` runs.
        Shows::Subcommand
            if cmd.args == 2
                && matches!(program, "npm" | "pnpm" | "yarn")
                && matches!(cmd.subcommand.as_deref(), Some("run" | "run-script"))
                && subcommand_name(text) =>
        {
            text.to_owned()
        }
        Shows::Subcommand => "<arg>".into(),
        Shows::Leading => {
            cmd.closed = true;
            if cmd.args == 1 {
                shown_word(text)
            } else {
                "<arg>".into()
            }
        }
        Shows::Git => match cmd.subcommand.as_deref() {
            None if GIT_SUBCOMMANDS.contains(&text) => {
                cmd.subcommand = Some(text.to_owned());
                text.to_owned()
            }
            None => {
                // `config`, `grep`, `credential`, an alias: nothing after it is shown.
                cmd.closed = true;
                if subcommand_name(text) {
                    text.to_owned()
                } else {
                    "<arg>".into()
                }
            }
            Some(_) => shown_word(text),
        },
    }
}

/// An option after the program: its name, its value hidden.
fn option(cmd: &mut Simple, program: &str, text: &str) -> String {
    if program == "cargo" && matches!(text, "-p" | "--package") {
        // The crate it works on.
        cmd.name_next = true;
        return text.to_owned();
    }
    if program == "find" {
        let name = &text[1..];
        if FIND_PRIMARIES.contains(&name) {
            if name.starts_with("exec") || name.starts_with("ok") {
                cmd.closed = true;
            } else {
                cmd.unsure = true;
            }
            return text.to_owned();
        }
    }
    if count(program, text) {
        return text.to_owned();
    }
    let flags = flag_letters(program);
    let values = value_letters(program);
    if !text.starts_with("--") && !values.is_empty() {
        let letters: Vec<char> = text[1..].chars().collect();
        if let Some(at) = letters.iter().position(|c| values.contains(*c)) {
            if letters[..at].iter().all(|c| flags.contains(*c)) {
                let head: String = letters[..=at].iter().collect();
                cmd.closed |= closing_letters(program).contains(letters[at]);
                if at + 1 == letters.len() {
                    cmd.value_next = true;
                    return format!("-{head}");
                }
                return format!("-{head}<arg>");
            }
        }
    }
    let flags_only = !text.starts_with("--") && text[1..].chars().all(|c| flags.contains(c));
    if !(flags_only || text.starts_with("--") && text.contains('=')) {
        // It may take the next word as its value.
        cmd.unsure = true;
    }
    option_name(text, flags)
}

/// A shell variable's name: letters, digits and `_`, not starting with a digit.
fn identifier(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// A subcommand: lower-case letters, digits, `-`, `_` and `:`, starting with a letter.
fn subcommand_name(text: &str) -> bool {
    text.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && text.len() <= 40
        && text
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "-_:".contains(c))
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
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '/' | '+' | '-'))
        // An identifier holding a credential (`thr-<token>`) is not shown.
        && !holds_credential(t);
    ok.then(|| t.to_owned())
}

/// Words that run the next word as the program.
const PREFIXES: &[&str] = &[
    "sudo",
    "env",
    "time",
    "nice",
    "nohup",
    "command",
    "exec",
    "builtin",
    "timeout",
    "xargs",
    "stdbuf",
    "caffeinate",
];

/// A prefix's short options that take no value.
fn prefix_flags(prefix: &str) -> &'static str {
    match prefix {
        "sudo" => "AbEeHiKklnPSsVv",
        "env" => "iv0",
        "xargs" => "0rtpx",
        "time" => "plv",
        _ => "",
    }
}

/// Whether `option` of `prefix` takes the next word as its value (shown when plain: a user,
/// group, folder or priority). `env -S` takes a command line, which is content: its value is a
/// word that isn't plain, so it is `<arg>`.
fn prefix_takes_value(prefix: &str, option: &str) -> bool {
    matches!(
        (prefix, option),
        (
            "sudo",
            "-u" | "-g" | "-h" | "-p" | "-C" | "-U" | "-r" | "-t" | "-D" | "-R" | "-T"
        ) | (
            "env",
            "-u" | "-C" | "-S" | "--unset" | "--chdir" | "--split-string"
        ) | ("nice", "-n")
            | ("time", "-o" | "-f")
            | ("exec", "-a")
            | ("timeout", "-s" | "-k" | "--signal" | "--kill-after")
            | ("xargs", "-I" | "-n" | "-P" | "-L" | "-d" | "-s" | "-E")
            | ("stdbuf", "-i" | "-o" | "-e")
    )
}

/// The program a command line runs first: its first word after environment assignments and
/// prefixes such as `sudo -u root` or `env`, as a bare name.
pub fn program_of(command: &str) -> Option<String> {
    let mut cmd = Simple::default();
    for token in tokens(command) {
        let Token::Word { text, quoted } = token else {
            continue;
        };
        before_program(&mut cmd, text, quoted);
        if let Some(program) = cmd.program.take() {
            return (!program.is_empty()).then(|| clip(&program, MAX_NAME_CHARS));
        }
    }
    None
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
    "stageId",
    "phase",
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

/// A tool call's approval card put to a person (recorded by the turn registry with the act it
/// asks about, through [`sanitize`] like an act event; not itself an act event).
pub const APPROVAL_REQUESTED: &str = "DECISION.APPROVAL.REQUESTED";

/// What an approval request carries besides `COMMON_FIELDS`: its own ids and timeout, and the
/// act it asks about.
const APPROVAL_FIELDS: &[&str] = &[
    "requestId",
    "timeoutMs",
    "reasonCode",
    "shapeKey",
    "stageId",
    "stage",
    "phase",
    "stepId",
    "role",
    "brainRole",
    "kind",
    "toolName",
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

/// What an approval request never loses to the size cap: the ids that join it to its audit,
/// its turn and its gate.
const APPROVAL_KEPT: &[&str] = &["requestId", "actionId", "level", "turnId", "reasonCode"];

/// The fields [`sanitize`] never removes to fit the size cap.
fn kept_fields(event_type: &str) -> &'static [&'static str] {
    match event_type {
        APPROVAL_REQUESTED => APPROVAL_KEPT,
        _ => &[],
    }
}

/// An id from a tool (an approval's request id) as events record it: as it is when it is short,
/// else a stable fingerprint, so every event that names it carries the same small key.
pub fn join_key(id: &str) -> String {
    if Value::from(id).to_string().len() <= MAX_NAME_CHARS + 2 {
        id.to_owned()
    } else {
        format!("h:{}", fingerprint(&Value::from(id)))
    }
}

/// The fields an event of `event_type` that goes through [`sanitize`] may carry besides
/// `COMMON_FIELDS`: every act event, and [`APPROVAL_REQUESTED`]. `None` for any other type.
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
            "changed",
            "stageId",
            "phase",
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
        SESSION_STARTED => &["harnessSessionId", "role", "brainRole", "stage", "cli"],
        SESSION_ENDED => &[
            "status",
            "durationMs",
            "toolCalls",
            "observationsSkipped",
            "sandboxRemoved",
            "unchanged",
            "checkout",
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
        STORAGE_CLEARED => &["op", "path", "category", "bytes", "files", "status"],
        STATE_WRITTEN => &["file", "path", "bytes", "status", "actor", "coalesced"],
        STATE_REMOVED => &["path", "status", "removed", "kept", "actor", "coalesced"],
        WEB_REQUESTED => &[
            "host",
            "purpose",
            "status",
            "httpStatus",
            "reason",
            "bytes",
            "actor",
            "coalesced",
        ],
        APPROVAL_REQUESTED => APPROVAL_FIELDS,
        _ => return None,
    })
}

/// The runtime half of "act only, never content, always small": removes from an act event's
/// payload every field its type doesn't allow, every field holding a content key at any depth,
/// a field (other than one its type keeps) holding a string longer than [`MAX_COMMAND_CHARS`] or
/// a list longer than [`MAX_ITEMS`], and then, while the payload is larger than
/// [`MAX_EVENT_BYTES`], its largest field that is neither required nor kept for its type (an
/// approval request keeps its join keys and why it asked; the caller keeps those small). Returns
/// the removed field names (sorted), which the caller records in `dropped` so nothing is lost
/// silently.
pub fn sanitize(event_type: &str, payload: &mut serde_json::Map<String, Value>) -> Vec<String> {
    let allowed = allowed_fields(event_type).unwrap_or(&[]);
    let kept = kept_fields(event_type);
    let mut dropped: Vec<String> = payload
        .iter()
        .filter(|(k, v)| {
            !(COMMON_FIELDS.contains(&k.as_str()) || allowed.contains(&k.as_str()))
                || !content_keys(v).is_empty()
                || (!kept.contains(&k.as_str())
                    && (longest_string(v) > MAX_COMMAND_CHARS || longest_list(v) > MAX_ITEMS))
        })
        .map(|(k, _)| k.clone())
        .collect();
    for k in &dropped {
        payload.remove(k);
    }
    // The caller records the removed names in `dropped`, which counts inside the cap too.
    let size = |payload: &serde_json::Map<String, Value>, dropped: &[String]| {
        let mut all = payload.clone();
        if !dropped.is_empty() {
            all.insert("dropped".into(), serde_json::json!(dropped));
        }
        Value::Object(all).to_string().len()
    };
    while size(payload, &dropped) > MAX_EVENT_BYTES {
        let largest = payload
            .iter()
            .filter(|(k, _)| !(REQUIRED_FIELDS.contains(&k.as_str()) || kept.contains(&k.as_str())))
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

/// Tamma's own act types (outside any run): `decidedBy` and `actor` are `"tamma"` when absent.
fn own_type(event_type: &str) -> bool {
    matches!(
        event_type,
        PROCESS_STARTED | ACTS_DROPPED | STATE_WRITTEN | STATE_REMOVED | WEB_REQUESTED
    )
}

/// The reader's form of a stored act event, for tests: [`slim`] undone. Fills `decision` with
/// its type's default ([`default_decision`]), each absent one of [`REQUIRED_FIELDS`] with `null`, and on Tamma's own types
/// `decidedBy` and `actor`. An event stored before slimming, with every field written out,
/// comes back as it is.
#[cfg(any(test, feature = "test-fixtures"))]
pub fn full(event_type: &str, payload: &Value) -> Value {
    let mut out = payload.as_object().cloned().unwrap_or_default();
    out.entry("decision")
        .or_insert_with(|| Value::String(default_decision(event_type).into()));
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

/// The required fields missing from an act event's payload (empty for a valid event): the turn,
/// and the gate's action and level on a tool call's start and on what a call caused. The other
/// ids and the decision may be left out for their defaults ([`slim`]); an event written in full
/// is valid too. Tamma's own acts are checked in the reader's form ([`full`]).
pub fn missing_fields(event_type: &str, payload: &Value) -> Vec<&'static str> {
    let gate: &[&'static str] =
        if carries_decision(event_type) && event_type != TOOL_COMPLETED && !own_type(event_type) {
            &["actionId", "level"]
        } else {
            &[]
        };
    ["turnId"]
        .iter()
        .chain(gate)
        .copied()
        .filter(|f| payload.get(*f).is_none())
        .collect()
}

/// Whether an event of this type carries the gate's decision (every type but the turn's own
/// facts: session, MCP, plugins, sandbox).
fn carries_decision(event_type: &str) -> bool {
    !matches!(
        event_type,
        SESSION_STARTED
            | SESSION_ENDED
            | MCP_CONFIGURED
            | MCP_STATUS
            | PLUGINS_LOADED
            | SANDBOX_CREATED
    )
}

/// The decision an event of this type that carries one and leaves it out has: `pending` on a
/// tool call's start (the gate hadn't answered, or wasn't asked), `auto` on everything after.
pub fn default_decision(event_type: &str) -> &'static str {
    if event_type == TOOL_STARTED {
        "pending"
    } else {
        "auto"
    }
}
/// Who decided, for an event with the gate's fields that leaves it out: the harness, or Tamma
/// on its own acts.
pub const DEFAULT_DECIDED_BY: &str = "harness";

/// [`DEFAULT_DECIDED_BY`] for this type: `"tamma"` on Tamma's own acts.
fn default_decided_by(event_type: &str) -> &'static str {
    if own_type(event_type) {
        "tamma"
    } else {
        DEFAULT_DECIDED_BY
    }
}

/// The workflow a thread tag names: a delegated thread's (`{workflow}:{stage}`) part before its
/// first `:`, else the whole tag (a workflow run's own thread).
fn workflow_of_thread(thread: &str) -> &str {
    thread
        .split_once(':')
        .map_or(thread, |(workflow, _)| workflow)
}

/// Leaves out of an act event's payload what a reader fills in ([`envelope`], [`sandboxed`],
/// [`full`]): null fields, the type's default `decision` ([`default_decision`]) and `decidedBy`
/// (`harness`; `tamma` on Tamma's own acts, which also drop `actor: "tamma"`), `sandboxed:
/// false`, and `workflowId` when the event's thread tag (`thread`; own acts have none) names
/// it. A completion's `toolName: null` is kept: it says no start was recorded for the call, so
/// the completion isn't taken for one that pairs. Shared by every writer of act-shaped events, so
/// all are read one way.
pub fn slim(event_type: &str, payload: &mut serde_json::Map<String, Value>, thread: Option<&str>) {
    payload.retain(|k, v| {
        (event_type == TOOL_COMPLETED && k == "toolName")
            || !v.is_null() && !(k == "sandboxed" && *v == Value::Bool(false))
    });
    let is = |p: &serde_json::Map<String, Value>, k: &str, v: &str| {
        p.get(k).and_then(Value::as_str) == Some(v)
    };
    if is(payload, "decision", default_decision(event_type)) {
        payload.remove("decision");
    }
    if is(payload, "decidedBy", default_decided_by(event_type)) {
        payload.remove("decidedBy");
    }
    if own_type(event_type) && is(payload, "actor", "tamma") {
        payload.remove("actor");
    }
    if thread.is_some_and(|t| is(payload, "workflowId", workflow_of_thread(t))) {
        payload.remove("workflowId");
    }
}

/// Whether a completed call ran in Tamma's verified sandbox (`sandboxed`, left out when false).
pub fn sandboxed(payload: &Value) -> bool {
    payload
        .get("sandboxed")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// The ids and the gate's answer every act event has, as written in full or [`slim`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Envelope<'a> {
    pub workflow_id: Option<&'a str>,
    pub turn_id: Option<&'a str>,
    /// `None`: a fact about the turn, or a call its harness gave no id.
    pub tool_call_id: Option<&'a str>,
    /// `None` for the turn's own facts, which carry no decision.
    pub decision: Option<&'a str>,
    /// `None` where the event carries no gate fields (a completion whose start was recorded).
    pub decided_by: Option<&'a str>,
}

/// The files an act event says changed, read the same from either place a file list is stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFiles<'a> {
    /// `[{path, kind, from?}]`, at most [`MAX_PATHS`].
    pub files: &'a [Value],
    /// How many files changed, listed or not; `None` when the checkout couldn't be read.
    pub total: Option<u64>,
    /// `git status` output was cut, or the checkout couldn't be read.
    pub truncated: bool,
    /// `fs.delete` when every file was deleted, else `fs.write`.
    pub action_id: &'a str,
}

/// The files an act event says changed: a tool call's own changes, carried by its
/// `ACT.TOOL.COMPLETED` as `changed`, or an `ACT.FILES.CHANGED` (what the turn's end read, a
/// change found after no tool call, or a read that failed). `None` for an event naming none.
pub fn changed_files<'a>(event_type: &str, payload: &'a Value) -> Option<ChangedFiles<'a>> {
    let (list, total, truncated) = match event_type {
        TOOL_COMPLETED => {
            let changed = payload.get("changed")?;
            let files = changed.get("files")?.as_array()?;
            let more = changed.get("more").and_then(Value::as_u64).unwrap_or(0);
            let truncated = changed.get("truncated").and_then(Value::as_bool);
            (files, Some(files.len() as u64 + more), truncated)
        }
        FILES_CHANGED => {
            let files = payload.get("files")?.as_array()?;
            let total = payload.get("count").and_then(Value::as_u64);
            (
                files,
                total,
                payload.get("truncated").and_then(Value::as_bool),
            )
        }
        _ => return None,
    };
    let deleted = !list.is_empty()
        && list
            .iter()
            .all(|f| f.get("kind").and_then(Value::as_str) == Some("deleted"));
    let derived = if deleted { "fs.delete" } else { "fs.write" };
    Some(ChangedFiles {
        files: list,
        total,
        truncated: truncated.unwrap_or(false),
        action_id: match event_type {
            FILES_CHANGED => payload
                .get("actionId")
                .and_then(Value::as_str)
                .unwrap_or(derived),
            _ => derived,
        },
    })
}

/// An act event's envelope (`thread` is its thread tag), with the defaults [`slim`] leaves out
/// filled back in.
pub fn envelope<'a>(event_type: &str, payload: &'a Value, thread: Option<&'a str>) -> Envelope<'a> {
    let field = |k: &str| payload.get(k).and_then(Value::as_str);
    let decision = carries_decision(event_type)
        .then(|| field("decision").unwrap_or(default_decision(event_type)));
    // The gate's fields always include the action: an event without one has no `decidedBy`.
    let gate = payload.get("actionId").is_some();
    Envelope {
        workflow_id: field("workflowId").or(thread.map(workflow_of_thread)),
        turn_id: field("turnId"),
        tool_call_id: field("toolCallId"),
        decision,
        decided_by: gate.then(|| field("decidedBy").unwrap_or(default_decided_by(event_type))),
    }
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
    fn a_long_name_is_checked_for_credentials_in_linear_time() {
        // A model can send a path part of any length before it is clipped. Doubling the input
        // must not square the time: each size has its own deadline, checked as the loop goes,
        // so a quadratic check fails here instead of hanging the turn.
        let start = std::time::Instant::now();
        let mut size = 16 * 1024;
        while size <= 1024 * 1024 {
            let name = "a-".repeat(size / 2);
            let began = std::time::Instant::now();
            assert!(!holds_credential(&name));
            let _ = shown_path(&format!("/w/{name}"), Some(Path::new("/w")));
            let took = began.elapsed();
            assert!(
                took < std::time::Duration::from_secs(2),
                "{size} bytes took {took:?}"
            );
            assert!(start.elapsed() < std::time::Duration::from_secs(10));
            size *= 2;
        }
    }

    #[test]
    fn a_credential_shaped_name_is_never_shown() {
        // Built at run time so no literal secret is in the source.
        let ghp = format!("{}{}", ["gh", "p_"].concat(), "Zq7".repeat(12));
        let xoxb = format!("{}-1234567890-abcdefghij", ["xo", "xb"].concat());
        let sk_ant = format!("{}-{}", ["sk", "-ant-api03"].concat(), "Qw9".repeat(30));
        let jwt = format!(
            "{}.{}.{}",
            ["ey", "J"].concat() + &"hb9".repeat(6),
            ["ey", "J"].concat() + &"zd4".repeat(8),
            "Xy9_".repeat(10)
        );
        let sk_live = format!("{}{}", ["sk", "_live_"].concat(), "Rt5".repeat(8));
        let root = Path::new("/w/project");
        for token in [&ghp, &xoxb, &sk_ant, &jwt, &sk_live] {
            assert_eq!(name_of(&format!("thr-{token}")), None, "{token}");
            assert_eq!(name_of(token), None, "{token}");
            for path in [
                format!("/w/project/src/{token}.rs"),
                format!("/w/project/src/thr_{token}.rs"),
                format!("/w/project/keys/thr-{token}.pem"),
                format!("/w/project/keys/a%2F{token}"),
            ] {
                let shown = shown_path(&path, Some(root));
                assert!(
                    !shown.contains(token.as_str()) && shown.ends_with("[REDACTED]"),
                    "{shown}"
                );
            }
            let outside = shown_path(&format!("/srv/keys/{token}"), Some(root));
            assert!(!outside.contains(token.as_str()), "{outside}");
        }
        // Ordinary names stay as they are.
        let sha = "0123456789abcdef".repeat(3)[..40].to_owned();
        let uuid = "01a24b8e-802d-7432-85d6-800195e7860d";
        for name in ["thr-1234", uuid, sha.as_str()] {
            assert_eq!(name_of(name).as_deref(), Some(name));
        }
        for rel in [
            "src/main.rs",
            "keys/id_ed25519.pub",
            "tests/ghp_helper.rs",
            "tests/network_test_authenticationflow.rs",
            "src/disk-usage-monitoring-service-config.rs",
            "docs/100%25-coverage.md",
            "target/debug/deps/libfoo-0123456789abcdef.rlib",
        ] {
            assert_eq!(shown_path(&format!("/w/project/{rel}"), Some(root)), rel);
        }
        assert_eq!(
            shown_path(&format!("/w/project/{uuid}/{sha}"), Some(root)),
            format!("{uuid}/{sha}")
        );
    }

    #[test]
    fn an_approval_request_over_the_cap_loses_its_content_never_its_join_keys() {
        // Each kept key in turn is the largest field and longer than the per-string limit;
        // the cap and the length filter remove the act's target instead, never the key.
        let wide = "\u{1}".repeat(320);
        // Listed here, not read from `APPROVAL_KEPT`, so taking a key out of it fails.
        let kept = ["requestId", "actionId", "level", "turnId", "reasonCode"];
        for key in kept {
            let mut payload = json!({
                "requestId": "r-1",
                "actionId": "shell.run.local",
                "level": 40,
                "turnId": "t-1",
                "reasonCode": "read_only_step",
                "toolCallId": "c-1",
                "kind": "shell",
                "command": format!("c{}", "\u{1}".repeat(250)),
                "cwd": format!("d{}", "\u{1}".repeat(150)),
            })
            .as_object()
            .cloned()
            .unwrap();
            payload.insert(key.to_owned(), json!(format!("k{wide}")));
            let dropped = sanitize(APPROVAL_REQUESTED, &mut payload);
            assert!(payload.contains_key(key), "{key}: dropped {dropped:?}");
            assert!(
                dropped.contains(&"command".to_owned()),
                "{key}: {dropped:?}"
            );
            for k in kept.iter().chain(&["toolCallId"]) {
                assert!(payload.contains_key(*k), "{key}: lost {k}");
            }
            let mut all = payload.clone();
            all.insert("dropped".into(), json!(dropped));
            assert!(
                Value::Object(all).to_string().len() <= MAX_EVENT_BYTES,
                "{key}"
            );
        }
        // Another event type keeps nothing beyond the required ids.
        let mut other = json!({"command": "x".repeat(400), "turnId": "t", "workflowId": "w", "toolCallId": "c"})
            .as_object()
            .cloned()
            .unwrap();
        assert_eq!(
            sanitize(TOOL_STARTED, &mut other),
            vec!["command".to_owned()]
        );
        assert_eq!(join_key("req-1"), "req-1");
        let long = "r".repeat(400);
        assert_eq!(join_key(&long), join_key(&long));
        assert!(join_key(&long).starts_with("h:"));
    }

    #[test]
    fn command_lines_keep_what_tracing_needs_and_lose_every_secret() {
        // Token-shaped values are built at run time: no secret-shaped literal in the source.
        let bearer = ["Bearer ", "sk", "-live-", "1234567890abcdef"].concat();
        let cred = ["us", "er:p", "w"].concat();
        let root = Path::new("/w/repo");
        // A password with no recognisable shape, built at run time.
        let pw = ["qu", "ietm", "oss7"].concat();
        let login = ["a", ":", &pw].concat();
        // A user name and Windows paths under it, joined at run time.
        let name = ["al", "ice"].concat();
        let win = ["C:", "Users", &name, "bin", "x.exe"].join("\\");
        let win_file = ["C:", "Users", &name, "f"].join("\\");
        let nbsp = '\u{a0}';
        let pin = ["12", "34"].concat();
        let token = ["gh", "p_", &"Ab3".repeat(12)].concat();
        let cases: Vec<(String, &str)> = vec![
            // Shown: programs, operators, option names, variable names, URLs without their
            // credentials, query and fragment.
            (
                format!("API_TOKEN=abc123 curl -H 'Authorization: {bearer}' /w/repo/src"),
                "API_TOKEN=[REDACTED] curl -H <arg> <arg>",
            ),
            (
                format!("curl -u {cred} 'https://{cred}@api.vendor.example/v1?sig=abc&key=def#f'"),
                "curl -u <arg> https://api.vendor.example/<arg>",
            ),
            // Unquoted, `&` ends the command (as the shell reads it).
            (
                "curl https://h.example/v1?sig=abc&key=def".into(),
                "curl https://h.example/<arg> & key=<arg>",
            ),
            (
                format!("mysql --password {pw} -p{pw} --user=root -h db.internal"),
                "mysql --password <arg> -p<arg> --user=<arg> -h <arg>",
            ),
            // A heredoc's body and a here-string are content.
            (
                "cat <<'EOF' > notes.txt\nthe secret plan\nEOF\necho done".into(),
                "cat << EOF > notes.txt ; echo <arg>",
            ),
            ("cat <<< 'the secret'".into(), "cat <<< <arg>"),
            // Scripts, inline code and messages are content: only that they ran is kept.
            ("python3 -c \"import os\"".into(), "python3 -c <arg>"),
            (
                format!("bash -lc \"git commit -m 'm' && curl -u {cred} https://x.example/a\""),
                "bash -lc <arg>",
            ),
            (
                "git commit -am 'fix the leak' && git tag -mrelease v1".into(),
                "git commit -a<arg> <arg> && git tag -m<arg> <arg>",
            ),
            (
                format!("git commit -m \"$(cat <<'EOF'\nline with {bearer}\n--password=x\nEOF\n)\" && ls {pw}"),
                "git commit -m <arg>",
            ),
            // Named, value-safe positions: git refs and paths, file paths, subcommands.
            (
                "git -C /w/repo push origin main --force".into(),
                "git -C <arg> push origin main --force",
            ),
            (
                "ls -la src | wc -l 2>/dev/null && rm -rf target".into(),
                "ls -la src | wc -l 2> /dev/null && rm -rf target",
            ),
            (
                format!("git clone https://{cred}@github.com/o/r.git"),
                "git clone https://github.com/<arg>",
            ),
            ("cargo test -p core --lib".into(), "cargo test -p core --lib"),
            ("sudo -u root ./deploy.sh".into(), "sudo -u root ./deploy.sh"),
            ("echo $SECRET_VALUE # a comment".into(), "echo <arg>"),
            // A login shows its destination's host; a script its path; nothing after either.
            (
                format!("ssh -vi ~/.ssh/k -o 'ProxyCommand=x' deploy@build.vendor.io 'echo {pw}'"),
                "ssh -vi <arg> -o <arg> <arg>@build.vendor.io <arg>",
            ),
            (
                format!("python app.py --prompt 'write a poem' {pw}"),
                "python app.py --prompt <arg> <arg>",
            ),
            (format!("ssh '{cred}@h.example'"), "ssh <arg>"),
            // Every other program: option names only.
            (
                format!("redis-cli -h cache.internal -a {pw} GET k"),
                "redis-cli -h <arg> -a <arg> <arg> <arg>",
            ),
            (
                format!("htpasswd -b .htpasswd admin {pw}"),
                "htpasswd -b <arg> <arg> <arg>",
            ),
            (
                format!("http -a {cred} example.org && xh -a {cred} example.org"),
                "http -a <arg> <arg> && xh -a <arg> <arg>",
            ),
            (
                format!("pwsh -Command \"Get-Secret {pw}\""),
                "pwsh -C<arg> <arg>",
            ),
            // Wrappers: the inner command's words are read by the same rules.
            (
                format!("docker exec c curl -u {login} https://h.example/x"),
                "docker exec <arg> <arg> -u <arg> https://h.example/<arg>",
            ),
            (
                format!("docker run --rm img psql -W {pw}"),
                "docker run --rm <arg> <arg> -W <arg>",
            ),
            (
                format!("docker exec c bash -c \"echo {pw}\""),
                "docker exec <arg> <arg> -c <arg>",
            ),
            (
                format!("find . -name '*.rs' -exec curl -u {login} {{}} +"),
                "find <arg> -name <arg> -exec <arg> -u <arg> <arg> <arg>",
            ),
            (
                format!("cargo run -- curl -u {login}"),
                "cargo run -- <arg> -u <arg>",
            ),
            (format!("npx some-cli login {pw}"), "npx <arg> <arg> <arg>"),
            (
                format!("uv run python -c 'print({pw})'"),
                "uv run <arg> -c <arg>",
            ),
            (
                format!("git rebase -i --exec 'curl -u {login}' main"),
                "git rebase -i --exec <arg> <arg>",
            ),
            (
                format!("timeout 30 curl -u {cred} https://x.example && xargs curl -u {cred}"),
                "timeout 30 curl -u <arg> https://x.example/ && xargs curl -u <arg>",
            ),
            (
                format!("sudo -S curl -u {cred} https://x.example"),
                "sudo -S curl -u <arg> https://x.example/",
            ),
            ("sudo -n rm -rf target".into(), "sudo -n rm -rf target"),
            (
                format!("env -S 'curl -u {cred}' && env -S'x {pw}' && sudo -uroot whoami"),
                "env -S <arg> && env -S<arg> && sudo -u<arg> whoami",
            ),
            // A word that expands a command is never shown, quoted or not.
            (
                format!("cat \"$(curl -u {login} https://h.example)\" `echo {pw}` <(echo {pw})"),
                "cat <arg> <arg> <arg>",
            ),
            (
                format!("ls `cat a {pw}` x && ls $(cat {pw} b) y"),
                "ls <arg> x && ls <arg> y",
            ),
            // A substitution holding anything but plain content (here an escape) runs to the
            // end of the input, since where it ends can't be told without a shell.
            (format!("ls $(echo \\) {pw}) x && cat {pw}"), "ls <arg>"),
            (format!("ls `echo \\` {pw}` y && cat {pw}"), "ls <arg>"),
            // Plain content ends where the shell ends it.
            (
                "ls $(git rev-parse --show-toplevel) `date +%s` \"$(pwd)/x\" src".into(),
                "ls <arg> <arg> <arg> src",
            ),
            // A heredoc, a comment or a statement inside one may hold its close.
            (format!("ls $(cat <<E\n)\nE\n) {pw} && cat {pw}"), "ls <arg>"),
            (format!("ls $(echo # )\n{pw}) && cat {pw}"), "ls <arg>"),
            (
                format!("ls $(case x in a) {pw};; esac) && cat {pw}"),
                "ls <arg>",
            ),
            (format!("ls \"$(cat \"f\"; ls {pw})\" && cat {pw}"), "ls <arg>"),
            (
                format!("ls $(echo \"$(echo \")\")\" {pw}) x && cat {pw}"),
                "ls <arg>",
            ),
            // A URL's path may be the secret (a webhook's): only its scheme and host.
            (
                format!("notify https://hooks.example/services/{pw} && curl https://x.example/"),
                "notify https://hooks.example/<arg> && curl https://x.example/",
            ),
            // Git subcommands that run a command show nothing after them.
            (
                format!("git bisect run curl -u {login} h && git submodule foreach 'echo {pw}'"),
                "git bisect <arg> <arg> -u <arg> <arg> && git submodule <arg> <arg>",
            ),
            // Positional secrets.
            (format!("cargo login {pw}"), "cargo login <arg>"),
            (
                format!("npm config set //registry.example/:_authToken {pw}"),
                "npm config <arg> <arg> <arg>",
            ),
            (
                format!("git config user.password {pw}"),
                "git config <arg> <arg>",
            ),
            (format!("npm publish --otp {pw}"), "npm publish --otp <arg>"),
            // Option values: every one hidden.
            (
                format!("curl --url-query k={pw} https://h.example && wget --body-data {pw} https://h.example"),
                "curl --url-query <arg> https://h.example/ && wget --body-data <arg> https://h.example/",
            ),
            (
                format!("gh api -f t={pw} -F a=b -H 'X: {pw}' --title {pw} repos/o/r"),
                "gh api -f <arg> -F <arg> -H <arg> --title <arg> <arg>",
            ),
            (
                format!("docker run -e TOKEN_X={pw} --env=A=b img"),
                "docker run -e <arg> --env=<arg> <arg>",
            ),
            // Search patterns: a pattern may be the very credential searched for.
            (
                format!("grep -rn {pw} src && rg {pw} && sed -n '/{pw}/p' f && git log --grep {pw}"),
                "grep -r<arg> <arg> <arg> && rg <arg> && sed -n <arg> <arg> && git log --grep <arg>",
            ),
            (
                format!("git grep {pw} && git log -S{pw}"),
                "git grep <arg> && git log -S<arg>",
            ),
            // A quoted assignment is still a name and a value.
            (format!("'GH_PAT={pw}' gh pr list"), "GH_PAT=<arg> gh pr <arg>"),
            (
                format!("make DEPLOY_REGION={pw} deploy"),
                "make DEPLOY_REGION=<arg> deploy",
            ),
            // A backslash may be a Windows separator: a word holding one is never shown.
            (format!("{win} -v"), "<arg> -v"),
            (format!("\"{win}\" -v"), "<arg> -v"),
            (
                format!("cat {win_file} && cat \"{win_file}\" && cat '{win_file}'"),
                "cat <arg> && cat <arg> && cat <arg>",
            ),
            // A heredoc delimiter holding a backslash: the body runs to the end.
            (
                format!("cat <<\\EOF\n{pw}\nEOF\nls {pw}"),
                "cat << <arg>",
            ),
            (
                format!("cat <<\"E\\OF\"\nEOF\ncat {pw}\nE\\OF"),
                "cat << <arg>",
            ),
            (
                format!("cat <<'E\\OF'\nEOF\ncat {pw}\nE\\OF"),
                "cat << <arg>",
            ),
            // A quoted delimiter with a backslash: no body line ends it, however it's spelled.
            (
                format!("cat <<\"E\\$F\"\nE$F\ncat {pw}\nE\\$F\nls {pw}"),
                "cat << <arg>",
            ),
            // A quoted delimiter without one still ends at its own line.
            (
                format!("cat <<'EOF'\n{pw}\nEOF\nls src"),
                "cat << EOF ; ls src",
            ),
            // The body ends only at the delimiter exactly: an indented or padded one is body.
            (
                format!("cat <<EOF\n  EOF\ngit push origin {pw}\nEOF\nls"),
                "cat << EOF ; ls",
            ),
            (
                format!("cat <<EOF\nEOF \ngit push origin {pw}\nEOF\nls"),
                "cat << EOF ; ls",
            ),
            // `<<-` drops leading tabs, and only tabs.
            (
                format!("cat <<-EOF\n\t{pw}\n\tEOF\nls"),
                "cat <<- EOF ; ls",
            ),
            (
                format!("cat <<-EOF\n  EOF\ngit push origin {pw}\nEOF\nls"),
                "cat <<- EOF ; ls",
            ),
            // A parameter expansion is one word.
            (format!("ls ${{a:-x {pw} y}} z"), "ls <arg> z"),
            // An expansion inside another may hold its close: it runs to the end.
            (format!("ls ${{A:-$(x }} {pw})}} && cat {pw}"), "ls <arg>"),
            (format!("ls $(echo ${{x)}} {pw}) && cat {pw}"), "ls <arg>"),
            (format!("ls $(a <(b) {pw}) && cat {pw}"), "ls <arg>"),
            ("ls $((1 + 2)) src".into(), "ls <arg> src"),
            (format!("ls $(echo ${{a:-)}} {pw}) && cat {pw}"), "ls <arg>"),
            // `case` anywhere as a run of letters, not only as a blank-separated word.
            (format!("ls $( (case x in a) esac ) ; cat {pw} )"), "ls <arg>"),
            (format!("ls ${{a:-$(echo }} {pw})}} && cat {pw}"), "ls <arg>"),
            // A parameter expansion in an option's value: the whole word is hidden.
            ("ls --opt=${X} src".into(), "ls <arg> src"),
            // ANSI-C quoting with an escape runs to the end.
            (format!("ls $'it\\'s {pw} x' {pw}"), "ls <arg>"),
            ("ls $'plain' src".into(), "ls <arg> src"),
            // An assignment needs a variable's name.
            (
                format!("http://u:{pw}@h.example/p=1 curl"),
                "<arg> <arg>",
            ),
            // Logins, another user's home and scp-style paths are hidden.
            (format!("ls ~{name}/x ~/y ~"), "ls <arg> ~/y ~"),
            // A password may hold `@`: a word with more than one is hidden whole.
            (
                format!("ls zq:p@{pw}@host.example zq:p@{pw}@host.example:{name}/r.git"),
                "ls <arg> <arg>",
            ),
            (
                format!("git clone u@h:/a@{pw} && ssh a@b@{pw} && ls u:{pw}@h:/x@y"),
                "git clone <arg> && ssh <arg> && ls <arg>",
            ),
            // An scp-style path without a login shows neither part.
            (
                format!("git clone host:{pw} && ssh host:{pw}"),
                "git clone <arg> && ssh <arg>",
            ),
            // A login with a password, as a bare word, is hidden whole.
            (format!("ls {login}@host.example"), "ls <arg>"),
            // A `:` before the `@`: a password or a path holding `@`, hidden whole.
            (
                format!("git clone h:/repo@{pw} && ls zq:{pw}@host.example"),
                "git clone <arg> && ls <arg>",
            ),
            // A login or URL is no program: nothing after it is read as its arguments.
            (
                format!("zq@host.example {pw} && zq:p@host.example {pw}"),
                "<arg> <arg> && <arg> <arg>",
            ),
            (
                format!("git clone git@github.com:{name}/repo.git && ssh {name}@host.example"),
                "git clone <arg>@github.com:<arg> && ssh <arg>@host.example",
            ),
            // Names that are safe and say what ran.
            (
                format!("npm run build -- --x {pw} && pnpm run lint && yarn run Test"),
                "npm run build -- --x <arg> && pnpm run lint && yarn run <arg>",
            ),
            (
                "cargo test -p tamma-core act_events && make build".into(),
                "cargo test -p tamma-core <arg> && make build",
            ),
            ("head -20 src/a.rs".into(), "head -20 src/a.rs"),
            ("tail -100 a.log".into(), "tail -100 a.log"),
            // A longer number is no count: none of it is shown.
            (format!("head -{} src/a.rs", "1234567"), "head -<arg> <arg>"),
            // Only `head`'s and `tail`'s counts are shown; another program's number may be a
            // PIN, and a flag a program is known to take stays shown.
            (format!("kill -{} 42 && ls -1 src", "4321"), "kill -<arg> <arg> && ls -1 src"),
            ("git log -20".into(), "git log -<arg>"),
            // A word holding a backslash is never read as a URL (a URL parser takes the
            // backslash for a path separator and the password for a host).
            (
                format!("curl https://u:{}\\@h.example/x", ["48", "21"].concat()),
                "curl <arg>",
            ),
            // Round 4 of #539's copy (`record_command.rs`), spelled as there so the two tables
            // stay comparable. A `:` before the `@` is a login with its password, or a path
            // holding `@`.
            (format!("ls u:p@{pw}"), "ls <arg>"),
            (format!("ssh u:{pw}@h.example"), "ssh <arg>"),
            (format!("git clone u:{pw}@h.example:r"), "git clone <arg>"),
            (format!("ssh '{cred}@h.example'"), "ssh <arg>"),
            // A heredoc or here-string after a fd number.
            (format!("x 3<<EOF\n{pw}\nEOF\nls src"), "x 3<< EOF ; ls src"),
            (format!("exec 3<<EOF\n{pw}\nEOF"), "exec 3<< EOF"),
            (format!("cat 0<<-EOF\n\t{pw}\n\tEOF\nls src"), "cat 0<<- EOF ; ls src"),
            (format!("cat >f 1<<EOF\n{pw}\nEOF"), "cat > f 1<< EOF"),
            (format!("cat 0<<<{pw}"), "cat 0<<< <arg>"),
            (format!("cat 10<<EOF\n{pw}\nEOF"), "cat 10<< EOF"),
            // A delimiter holding `$`, or followed by a no-break space, has no earlier end.
            (format!("cat <<$'EOF'\n$EOF\n{pw}\nEOF"), "cat << <arg>"),
            (format!("cat <<EOF\u{a0}\nEOF\n{pw}"), "cat << <arg>"),
            // A control character is part of its word, which is hidden whole: it neither joins
            // two words nor splits one.
            (format!("echo\u{b}{pw}"), "<arg>"),
            // A number given as an option is shown only as `head`'s or `tail`'s count, at most 4
            // digits.
            (format!("cargo run -- -{pin}"), "cargo run -- -<arg>"),
            (format!("tool -{pin}"), "tool -<arg>"),
            (format!("tail -{pin} f"), "tail -1234 f"),
            (format!("head -{pin}5 f"), "head -<arg> <arg>"),
            // End of #539's round 4. A BiDi mark is part of its word too, and such a word never
            // splits into a shown part.
            (format!("echo\u{202e}{pw}"), "<arg>"),
            (
                format!("API_KEY=\u{1b}{pw} make build"),
                "API_KEY=[REDACTED] make build",
            ),
            (format!("ls x\u{1b}{pw}dir"), "ls <arg>"),
            (format!("cat a\u{0}{pw}"), "cat <arg>"),
            (
                format!("git checkout main\u{1b}feature/{pw}"),
                "git checkout <arg>",
            ),
            (format!("ssh {name}\u{1b}@h.example"), "ssh <arg>"),
            (format!("git push origin main\u{1b}{pw}"), "git push origin <arg>"),
            ("ls src\u{1b} && ls b".into(), "ls <arg> && ls b"),
            // A `\` before a CRLF is no continuation to the shell, which runs the password as a
            // program: no word after it is shown.
            (
                format!("curl -u \\\r\n {pw} https://h.example/x"),
                "curl -u <arg> ; <arg> <arg>",
            ),
            // Any other `\r` is part of its word, as it is to the shell, so a heredoc opened by
            // a `\n` line doesn't end at a line spelled with `\r`: the body runs on.
            ("ls a\r\nls b".into(), "ls <arg> ; ls b"),
            (format!("cat <<EOF\nEOF\r\n{pw}\nEOF\nls src"), "cat << EOF ; ls src"),
            (
                format!("cat <<EOF\nEOF\r\ngit push origin {token}\nEOF"),
                "cat << EOF",
            ),
            // One opened by a `\r\n` line ends at its `\r\n` line.
            (
                format!("cat <<EOF\r\n{pw}\r\nEOF\r\nls src\r\n"),
                "cat << <arg> ; ls <arg>",
            ),
            // A URL parser drops a tab, `\n` or `\r` inside a URL: a word holding a control or
            // BiDi character is never read as one, so nothing before it lands in the scheme.
            (format!("curl {pw}\rhttps://h.example"), "curl <arg>"),
            (format!("curl {pw}\u{b}https://h.example/x"), "curl <arg>"),
            (format!("curl https://h.example/\u{202e}{pw}"), "curl <arg>"),
            // A backslash before a lone `\r` is no continuation: the word keeps both, hidden.
            (format!("ls src\\\r{pw}"), "ls <arg>"),
            (format!("ls src\\\n\r{pw}"), "ls <arg>"),
            // Two continuations in a row inside an operator.
            (
                format!("cat <\\\n\\\n<EOF\n{pw}\nEOF\nls src"),
                "cat << EOF ; ls src",
            ),
            // An unquoted delimiter's body line ending in `\` joins the next line, which then
            // doesn't end the body; a quoted delimiter's doesn't join.
            (
                format!("cat <<EOF\nfoo\\\nEOF\n{pw}\nEOF\nls src"),
                "cat << EOF ; ls src",
            ),
            // Two backslashes are one escaped backslash: the body still ends at `EOF`.
            ("cat <<EOF\nfoo\\\\\nEOF\nls src".to_string(), "cat << EOF ; ls src"),
            // Three: an escaped backslash, then a continuation.
            (
                format!("cat <<EOF\nfoo\\\\\\\nEOF\n{pw}\nEOF\nls src"),
                "cat << EOF ; ls src",
            ),
            (format!("cat <<'EOF'\n{pw}\\\nEOF\nls src"), "cat << EOF ; ls src"),
            // Two different control characters never spell the same delimiter.
            (format!("cat <<E\u{7}F\nx\nE\u{1b}F\nls {pw}"), "cat << <arg>"),
            // A continuation inside an operator is removed before the operator is read.
            (format!("cat <\\\n<EOF |\n{pw}\nEOF"), "cat << EOF |"),
            (format!("cat 3<\\\n<EOF |\n{pw}\nEOF"), "cat 3<< EOF |"),
            // Before a CRLF, no continuation: the shell reads no heredoc, and runs the password
            // as a program. No word after it is shown.
            (
                format!("cat <\\\r\n<EOF\n{pw}\nEOF\nls src"),
                "cat < <arg> ; < <arg> ; <arg> ; <arg> ; <arg> <arg>",
            ),
            // A heredoc or here-string right after another operator is an operator of its own.
            (format!("x|<<EOF\n{pw}\nEOF\nls"), "x | << EOF ; ls"),
            (format!("x&<<EOF\n{pw}\nEOF\nls"), "x & << EOF ; ls"),
            (format!("(<<EOF\n{pw}\nEOF\n) ; ls"), "( << EOF ; ) ; ls"),
            (format!("cat |<<<{pw} && ls"), "cat | <<< <arg> && ls"),
            // A delimiter followed by a non-breaking space ends only at a line spelled so.
            (
                format!("cat <<EOF{nbsp}\nEOF\ngit push origin {pw}\nEOF{nbsp}\nls"),
                "cat << <arg> ; ls",
            ),
            // A `$'…'` or `$"…"` delimiter: the body runs to the end.
            (format!("cat <<$'EOF'\n$EOF\n{pw}\nEOF\nls {pw}"), "cat << <arg>"),
            (format!("cat <<$\"EOF\"\n$EOF\n{pw}\nEOF\nls {pw}"), "cat << <arg>"),
            // A backslash delimiter whose escaped spelling appears as a body line.
            (format!("cat <<\\EOF\n\\EOF\n{pw}"), "cat << <arg>"),
            ("cargo build -p ../x".into(), "cargo build -p <arg>"),
        ];
        // A failure names the case by its place and what was wanted, never the input or the
        // output: either may hold the secret.
        let wrong: Vec<String> = cases
            .iter()
            .enumerate()
            .filter(|(_, (c, shown))| shown_command(c, Some(root)) != *shown)
            .map(|(i, (_, shown))| format!("case #{i}: want {shown}"))
            .collect();
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn crlf_and_heredoc_continuations_read_as_the_shell_reads_them() {
        // A password with no recognisable shape, built at run time.
        let pw = ["qu", "ietm", "oss7"].concat();
        let cases: Vec<(String, &str)> = vec![
            // A `\` before a CRLF escapes the `\r` (bash, zsh and dash all keep it in the
            // word): it joins no lines. So `<<EO\` CRLF opens a delimiter holding a backslash,
            // whose body runs to the end, and the password after `EOF` is body.
            (
                format!("cat <<EO\\\r\nF\nEOF\n{pw}\nEO\r\nls"),
                "cat << <arg>",
            ),
            (
                format!("curl -u \\\r\n  user:{pw} https://x.example"),
                "curl -u <arg> ; <arg> <arg>",
            ),
            // So no word after it is shown, whatever line it is on; a `\` before a lone `\r`
            // only hides its own word.
            (
                format!("cat <\\\r\n<EOF\n{pw}\nEOF\nls src"),
                "cat < <arg> ; < <arg> ; <arg> ; <arg> ; <arg> <arg>",
            ),
            (format!("ls a\\\r{pw} && ls src"), "ls <arg> && ls src"),
            // A delimiter holding a `$` has no end either: `<<$EOF` ends at `$EOF` in the shell,
            // which then runs the next line.
            (format!("cat <<$EOF\n$EOF\n{pw}"), "cat << <arg>"),
            // An unquoted delimiter's body line ending in an odd run of `\` joins the next, so
            // that next line doesn't end the body; a later delimiter line does, and the
            // command after it is shown.
            (
                format!("cat <<EOF\nfoo\\\nEOF\n{pw}\nEOF\nls src"),
                "cat << EOF ; ls src",
            ),
            (
                format!("cat <<-EOF\n\tfoo\\\n\tEOF\n{pw}\n\tEOF\nls src"),
                "cat <<- EOF ; ls src",
            ),
            // Three: an escaped backslash, then a continuation.
            (
                format!("cat <<EOF\nfoo\\\\\\\nEOF\n{pw}\nEOF\nls src"),
                "cat << EOF ; ls src",
            ),
            // `<<-` drops tabs only where the joined line starts: `EO\` then a tab and `F` is
            // `EO\tF`, no delimiter.
            (
                format!("cat <<-EOF\n\tEO\\\n\tF\n{pw}\nEOF\nls src"),
                "cat <<- EOF ; ls src",
            ),
            // Lines that join into the delimiter end the body in bash and zsh but not in dash,
            // so where it ends can't be told: it runs to the end (here bash reads a second
            // heredoc holding the password).
            (
                format!("cat <<EOF\nEO\\\nF\ncat <<X\nEOF\n{pw}\nX\nls src"),
                "cat << EOF",
            ),
        ];
        // A failure names the case by its place and what was wanted, never the input or the
        // output: either may hold the secret.
        let wrong: Vec<String> = cases
            .iter()
            .enumerate()
            .filter(|(_, (c, shown))| {
                let out = shown_command(c, None);
                out != *shown || out.contains(&pw)
            })
            .map(|(i, (_, shown))| format!("case #{i}: want {shown}"))
            .collect();
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// A tool call's own file changes (folded into its completion) and a standalone
    /// `ACT.FILES.CHANGED` read as the same files, totals and action.
    #[test]
    fn folded_and_standalone_file_changes_read_the_same() {
        let files = json!([{"path": "a.txt", "kind": "modified"}, {"path": "b.txt", "kind": "renamed", "from": "c.txt"}]);
        let standalone = json!({"turnId": "t", "actionId": "fs.write", "level": 25,
            "files": files, "count": 5, "more": 3, "truncated": false});
        let folded = json!({"turnId": "t", "toolCallId": "c1", "status": "ok",
            "changed": {"files": files, "more": 3}});
        let read = changed_files(FILES_CHANGED, &standalone).unwrap();
        assert_eq!(read, changed_files(TOOL_COMPLETED, &folded).unwrap());
        assert_eq!(
            (read.files.len(), read.total, read.truncated, read.action_id),
            (2, Some(5), false, "fs.write")
        );
        // Every file deleted: `fs.delete`, derived for the folded form.
        let gone = json!([{"path": "a.txt", "kind": "deleted"}]);
        let standalone = json!({"actionId": "fs.delete", "files": gone, "count": 1, "more": 0,
            "truncated": true});
        let folded = json!({"changed": {"files": gone, "truncated": true}});
        let read = changed_files(FILES_CHANGED, &standalone).unwrap();
        assert_eq!(read, changed_files(TOOL_COMPLETED, &folded).unwrap());
        assert_eq!((read.action_id, read.truncated), ("fs.delete", true));
        // A read that failed (slim: its null count left out) knows no total.
        let unread = json!({"actionId": "fs.write", "files": [], "more": 0, "truncated": true});
        assert_eq!(changed_files(FILES_CHANGED, &unread).unwrap().total, None);
        // A completion that changed nothing, and other types, name no files.
        assert!(changed_files(TOOL_COMPLETED, &json!({"status": "ok"})).is_none());
        assert!(changed_files(TOOL_STARTED, &folded).is_none());
    }

    /// An event written in full (as before [`slim`]) and its slim form read the same, and the
    /// slim form stores none of the defaults.
    #[test]
    fn full_and_slim_events_read_the_same() {
        let full = |decision: &str| {
            serde_json::json!({
                "workflowId": "wf-1", "turnId": "t-1", "toolCallId": null, "actionId": "fs.read",
                "level": 1, "decision": decision, "decidedBy": "harness", "exitCode": null,
                "sandboxed": false, "status": "ok",
            })
        };
        let slimmed = |t: &str, v: &Value, thread: &str| {
            let mut p = v.as_object().cloned().unwrap();
            slim(t, &mut p, Some(thread));
            Value::Object(p)
        };
        // Each type's own default decision is left out: `pending` on a start, `auto` after.
        for (t, decision) in [(TOOL_STARTED, "pending"), (FILES_CHANGED, "auto")] {
            let full = full(decision);
            let slim_form = slimmed(t, &full, "wf-1");
            assert_eq!(
                slim_form,
                serde_json::json!({"turnId": "t-1", "actionId": "fs.read", "level": 1, "status": "ok"})
            );
            let read = envelope(t, &full, Some("wf-1"));
            assert_eq!(read, envelope(t, &slim_form, Some("wf-1")));
            assert_eq!(
                read,
                Envelope {
                    workflow_id: Some("wf-1"),
                    turn_id: Some("t-1"),
                    tool_call_id: None,
                    decision: Some(decision),
                    decided_by: Some("harness"),
                }
            );
            assert_eq!(sandboxed(&full), sandboxed(&slim_form));
            assert!(missing_fields(t, &slim_form).is_empty());
        }
        // Another type's default is no default here: `auto` on a start is kept.
        assert_eq!(
            slimmed(TOOL_STARTED, &full("auto"), "wf-1")["decision"],
            "auto"
        );
        // A delegated thread (`{workflow}:{stage}`) names its workflow too.
        let staged = slimmed(TOOL_STARTED, &full("pending"), "wf-1:plan");
        assert!(staged.get("workflowId").is_none());
        assert_eq!(
            envelope(TOOL_STARTED, &staged, Some("wf-1:plan")).workflow_id,
            Some("wf-1")
        );
        // A workflow the thread doesn't name, and answers that aren't the defaults, are kept.
        let mut other = full("denied");
        other["decidedBy"] = "tamma".into();
        other["sandboxed"] = true.into();
        let other = slimmed(TOOL_STARTED, &other, "thread-9");
        let read = envelope(TOOL_STARTED, &other, Some("thread-9"));
        assert_eq!(
            (read.workflow_id, read.decision, read.decided_by),
            (Some("wf-1"), Some("denied"), Some("tamma"))
        );
        assert!(sandboxed(&other));
        // A completion whose start was recorded names no decider; a turn's fact no decision.
        let done = serde_json::json!({"turnId": "t-1", "toolCallId": "c1", "status": "ok"});
        let read = envelope(TOOL_COMPLETED, &done, Some("wf-1"));
        assert_eq!((read.decision, read.decided_by), (Some("auto"), None));
        // A completion with no recorded start keeps its null `toolName`, marking it unpaired.
        let mut startless =
            serde_json::json!({"turnId": "t-1", "toolName": null, "exitCode": null})
                .as_object()
                .cloned()
                .unwrap();
        slim(TOOL_COMPLETED, &mut startless, Some("wf-1"));
        assert_eq!(
            Value::Object(startless),
            serde_json::json!({"turnId": "t-1", "toolName": null})
        );
        let fact = serde_json::json!({"turnId": "t-1"});
        assert_eq!(
            envelope(SESSION_STARTED, &fact, Some("wf-1")).decision,
            None
        );
    }

    #[test]
    fn command_lines_are_clipped_split_at_newlines_and_keep_variable_names() {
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
        // With the `dropped` list the caller adds, still within the cap.
        let mut stored = big.clone();
        stored.insert("dropped".into(), json!(dropped));
        assert!(Value::Object(stored).to_string().len() <= MAX_EVENT_BYTES);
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
        // The decision, `workflowId` and `toolCallId` may be left out for their defaults.
        let ids = json!({"turnId": "t"});
        assert!(missing_fields(SESSION_ENDED, &ids).is_empty());
        assert!(missing_fields(TOOL_COMPLETED, &ids).is_empty());
        assert_eq!(
            missing_fields(TOOL_STARTED, &ids),
            vec!["actionId", "level"]
        );
        assert_eq!(
            missing_fields(FILES_CHANGED, &json!({})),
            vec!["turnId", "actionId", "level"]
        );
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
        assert_eq!(program_of("'my tool' --x"), None);
        // A Windows path, quoted or not, names no program: its user name is never kept.
        let win = ["C:", "Users", &["al", "ice"].concat(), "bin", "x.exe"].join("\\");
        assert_eq!(program_of(&format!("{win} -v")), None);
        assert_eq!(program_of(&format!("\"{win}\" -v")), None);
    }

    #[test]
    fn urls_lose_credentials_query_and_fragment() {
        let cred = ["us", "er:p", "w"].concat();
        assert_eq!(
            url_target(&format!("https://{cred}@Example.com:8443/a/b?token=x#f")),
            Some(("https".into(), "example.com".into(), "/<arg>".into()))
        );
        assert_eq!(
            url_host(&format!("https://{cred}@Example.com:8443/a/b?token=x#f")).as_deref(),
            Some("https://example.com:8443/<arg>")
        );
        assert_eq!(url_host("not a url"), None);
        assert_eq!(url_target("not a url"), None);
        // A backslash is no path separator here: such a URL isn't read at all.
        assert_eq!(
            url_target(&format!(
                "https://u:{}\\@h.example/x",
                ["48", "21"].concat()
            )),
            None
        );
        assert_eq!(url_target("file:///etc"), None);
        // A parser drops a tab, `\n` or `\r` anywhere: what came before one would be the scheme.
        let lead = ["sek", "rit"].concat();
        let bidi = [
            '\u{061c}', '\u{200e}', '\u{200f}', '\u{202a}', '\u{202b}', '\u{202c}',
        ]
        .into_iter()
        .chain([
            '\u{202d}', '\u{202e}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
        ]);
        for sep in ['\t', '\n', '\r', '\u{1b}'].into_iter().chain(bidi) {
            assert_eq!(url_target(&format!("{lead}{sep}https://h.example/x")), None);
            assert_eq!(url_host(&format!("{lead}{sep}https://h.example/x")), None);
            // Inside the path too, where a parser would take it: the word is hidden whole.
            assert_eq!(url_target(&format!("https://h.example/{sep}x")), None);
            assert_eq!(url_host(&format!("https://h.example/{sep}x")), None);
        }
        // Blanks at either end are dropped, so a fetch keeps its host; inside, they aren't.
        assert_eq!(
            url_target(" https://x.example/\n"),
            Some(("https".into(), "x.example".into(), "/".into()))
        );
        assert_eq!(url_target("https://x.ex\nample/"), None);
        // Parsed as a browser would: a `/` ends the authority, so this has no valid port and is
        // dropped whole rather than split into a guessed host and a password fragment.
        assert_eq!(
            url_target(&format!("https://{}/ss@evil.example/x", cred)),
            None
        );
        // A path is never kept, whether or not a redaction pattern knows its secret: a webhook's
        // or a signed link's path has none.
        let token = ["gh", "p_", &"Ab3".repeat(12)].concat();
        let hook = ["T0", "1/B0", "2/", &"x9".repeat(12)].concat();
        for (i, path) in [format!("/v1/{token}/x"), format!("/services/{hook}")]
            .iter()
            .enumerate()
        {
            let url = format!("https://api.example{path}");
            let shown = url_target(&url).map(|(_, _, p)| p);
            assert_eq!(shown.as_deref(), Some("/<arg>"), "path #{i}");
        }
        for bare in ["https://api.example", "https://api.example/"] {
            assert_eq!(url_target(bare).map(|(_, _, p)| p).as_deref(), Some("/"));
        }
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
        assert_eq!(clip("abc", 2), "a…");
    }

    #[test]
    fn content_and_required_field_checks() {
        let bad = json!({"a": [{"stdout": "x"}], "body": 1});
        let mut keys = content_keys(&bad);
        keys.sort();
        assert_eq!(keys, vec!["body", "stdout"]);
        assert_eq!(missing_fields(SESSION_STARTED, &json!({})), vec!["turnId"]);
        assert_eq!(Decision::Auto.as_str(), "auto");
        assert_eq!(Decision::Asked.as_str(), "asked");
        assert_eq!(Decision::Denied.as_str(), "denied");
        assert_eq!(Decision::Pending.as_str(), "pending");
        assert_eq!(Decision::Unknown.as_str(), "unknown");
        assert_eq!(ALL_TYPES.len(), 30);
        for t in ALL_TYPES {
            assert!(crate::event::EventType::parse(t).is_ok(), "{t}");
        }
    }

    #[test]
    fn a_slim_event_reads_back_whole_and_an_old_one_reads_as_it_was() {
        // An own act as it was stored before slimming: every field written out, the thread
        // repeated in the payload as well as its tag.
        let old = json!({
            "actionId": "git.read", "level": 1, "decision": "auto", "decidedBy": "tamma",
            "actor": "tamma", "workflowId": "wf-1", "threadId": "th-1", "turnId": null,
            "toolCallId": null, "program": "git", "subcommand": null, "argc": 1, "cwd": "~/p",
        });
        assert_eq!(full(PROCESS_STARTED, &old), old);
        assert!(missing_fields(PROCESS_STARTED, &full(PROCESS_STARTED, &old)).is_empty());
        let mut slimmed = old.as_object().unwrap().clone();
        slim(PROCESS_STARTED, &mut slimmed, None);
        assert_eq!(
            Value::Object(slimmed.clone()),
            json!({"actionId": "git.read", "level": 1, "workflowId": "wf-1", "threadId": "th-1",
                "program": "git", "argc": 1, "cwd": "~/p"})
        );
        // Read back whole: every field as it was, and an optional `null` one (`subcommand`)
        // absent, which a reader sees as the same `null`.
        let back = full(PROCESS_STARTED, &Value::Object(slimmed));
        let mut expected = old.clone();
        expected.as_object_mut().unwrap().remove("subcommand");
        assert_eq!(back, expected);
        assert_eq!(back["subcommand"], Value::Null);
        // A non-default decision stays.
        let mut kept = old.as_object().unwrap().clone();
        kept.insert("decision".into(), json!("asked"));
        slim(PROCESS_STARTED, &mut kept, None);
        assert_eq!(kept["decision"], "asked");
        // A tool call's start as a turn writes it: no `actor` or `decidedBy` it never had.
        let tool = json!({"actionId": "fs.read", "level": 1, "decidedBy": "harness",
            "decision": "pending", "workflowId": "wf-1", "turnId": "t", "toolCallId": "c",
            "toolName": "Read"});
        let back = full(TOOL_STARTED, &tool);
        assert!(back.get("actor").is_none(), "{back}");
        assert_eq!(back["decidedBy"], "harness");
        assert!(missing_fields(TOOL_STARTED, &back).is_empty(), "{back}");
        // An own act with no workflow reads back with `null` ids, which is valid.
        let bare = full(PROCESS_STARTED, &json!({"program": "git", "argc": 1}));
        assert_eq!(bare["workflowId"], Value::Null);
        assert!(missing_fields(PROCESS_STARTED, &bare).is_empty(), "{bare}");
    }
}
