//! A command line as a handoff record keeps it: default deny. A copy of #532's
//! `tamma_core::act_events::shown_command` as of 6aedd56d, so a command an attempt ran reads the
//! same in the handoff record as in its act events; #547 keeps one copy once both are on main.
//! One addition here: a word holding a backslash is never parsed as a URL ([`shown_word`]).
//!
//! Shown: each program, operators and redirections, option names, an environment variable's
//! name, URLs without their credentials, path, query and fragment, and the few argument
//! positions [`Shows`] names, when they are plain names. Everything else is `<arg>`: every
//! option value, every other argument, environment values, a shell's `-c` script and any word
//! that expands a command (`$(…)`, `${…}`). Heredoc bodies and comments are left out. A
//! backslash stays in its word (it may be a Windows path's separator: `C:\Users\<name>`), and a
//! word holding one is never shown.

use tamma_core::redact::{redact, redact_personal, strip_control_and_bidi};

use crate::record_text::clip_chars;

/// A heredoc delimiter no line matches (a trimmed line holds no newline).
const NO_LINE: &str = "\n";

/// An unquoted word as the shell reads it: each backslash removed, the character after it kept.
fn unescaped(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    let mut chars = word.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.extend(chars.next()),
            c => out.push(c),
        }
    }
    out
}

/// A shell token: a word (quotes removed), or an operator.
#[derive(Debug, PartialEq)]
enum Token {
    Word { text: String, quoted: bool },
    Op(String),
}

/// Splits a command into words and operators as a POSIX shell reads it: a quoted word may span
/// lines, `#` starts a comment to the end of its line, a newline ends a command (`;`), and a
/// heredoc's body (the lines after `<<DELIM`, up to `DELIM`) is left out. A backslash stays in
/// its word (except a line continuation): it may be a Windows path's separator rather than an
/// escape (`C:\Users\<name>`), and a word holding one is never shown.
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
                    // Unquoted, each backslash escapes the next character (`<<\EOF` ends at a
                    // line `EOF`, `<<E\\OF` at `E\OF`). Quoted without a backslash, it reads
                    // as written. Quoted with one, the shell's reading can't be told from the
                    // word (inside `"…"` only some backslashes escape), so no line ends it:
                    // the body runs to the end of the input (fail closed).
                    self.heredocs.push(if !self.quoted {
                        unescaped(&text)
                    } else if text.contains('\\') {
                        NO_LINE.to_owned()
                    } else {
                        text.clone()
                    });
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
                        w.word.push('\\');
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
            // A command substitution (`$(…)`, `<(…)`, `>(…)`, backticks) or a parameter
            // expansion (`${…}`) is one word, kept with its delimiters so that it is never shown.
            '`' => {
                w.in_word = true;
                // Up to the next unescaped backtick.
                let mut end = i + 1;
                while end < chars.len() && chars[end] != '`' {
                    if chars[end] == '\\' {
                        end += 1;
                    }
                    end += 1;
                }
                let end = end.min(chars.len() - 1);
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
                let (open, close) = if chars[i + 1] == '{' {
                    ('{', '}')
                } else {
                    ('(', ')')
                };
                // Up to the matching close. Quotes or backticks inside may hold a close or
                // another substitution of their own, so where it ends can't be shown: then it
                // runs to the end of the input (fail closed).
                let mut depth = 0usize;
                let mut end = i + 1;
                while end < chars.len() {
                    match chars[end] {
                        '\\' => end += 1,
                        '\'' | '"' | '`' => {
                            end = chars.len();
                            break;
                        }
                        x if x == open => depth += 1,
                        x if x == close => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    end += 1;
                }
                let end = end.min(chars.len() - 1);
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

/// A URL in a command line: its scheme and host (and port), its path as `/<arg>` (a path can be
/// a secret: a webhook's, a signed link's). No credentials, query or fragment. `None` when it
/// doesn't parse as a URL with a host.
fn url_host(raw: &str) -> Option<String> {
    let url = url::Url::parse(raw.trim()).ok()?;
    let host = url.host_str().filter(|h| !h.is_empty())?;
    let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
    let path = if matches!(url.path(), "" | "/") {
        "/"
    } else {
        "/<arg>"
    };
    Some(format!("{}://{host}{port}{path}", url.scheme()))
}

/// A shown argument: a URL's scheme and host ([`url_host`]); a plain word, with a login
/// (`name@host`, `name:password@host`) and an scp-style path (`host:path`) hidden; anything else
/// `<arg>`, including another user's home (`~name/…`).
fn shown_word(text: &str) -> String {
    // Not in #532's copy yet: a backslash is a shell escape here, but a URL parser reads it as
    // a path separator (`https://u:1234\@h` would show `u:1234` as a host and port).
    if substitutes(text) || text.contains('\\') {
        return "<arg>".into();
    }
    if text.contains("://") {
        return url_host(text).unwrap_or_else(|| "<arg>".into());
    }
    if !plain(text) || text.starts_with('~') && !(text == "~" || text.starts_with("~/")) {
        return "<arg>".into();
    }
    if let Some(at) = text.find('@') {
        let host = &text[at + 1..];
        return match host.split_once(':') {
            Some((host, _)) => format!("<arg>@{host}:<arg>"),
            None => format!("<arg>@{host}"),
        };
    }
    text.to_owned()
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
        // Not in #532's copy yet: a digit may start a number given as an option (`-123456`),
        // which may be a PIN; none of it is shown.
        Some(first) if first.is_ascii_digit() => "-<arg>".into(),
        Some(first) if first.is_ascii_alphanumeric() && letters.chars().count() == 1 => {
            format!("-{first}")
        }
        Some(first) if first.is_ascii_alphanumeric() => format!("-{first}<arg>"),
        _ => "<arg>".into(),
    }
}

/// A count given as a short option to a program that takes one (`head -20`): shown, and it
/// takes no value. Not in #532's copy yet: only for `head` and `tail`, never after `--`.
fn count(program: &str, text: &str) -> bool {
    matches!(program, "head" | "tail")
        && text.len() > 1
        && text[1..].chars().all(|c| c.is_ascii_digit())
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
                here_string = op == "<<<";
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
    if !plain(&text) {
        // Not a program name: nothing after it is read as one program's arguments.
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

/// A command line as a handoff record keeps it (see the module docs): control characters
/// stripped, home folders as `~`, the line through the shared scrubs, at most `max` characters.
pub(crate) fn shown_command(command: &str, max: usize) -> String {
    let line = rendered(&strip_control_and_bidi(command.trim()));
    let line = tamma_core::homes::scrub_with_homes(&line, &[]);
    clip_chars(&redact_personal(&redact(&line)), max)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAX: usize = 300;

    #[test]
    fn command_lines_keep_what_tracing_needs_and_lose_every_secret() {
        // Token-shaped values are built at run time: no secret-shaped literal in the source.
        let bearer = ["Bearer ", "sk", "-live-", "1234567890abcdef"].concat();
        let cred = ["us", "er:p", "w"].concat();
        // A password with no recognisable shape, built at run time.
        let pw = ["qu", "ietm", "oss7"].concat();
        let login = ["a", ":", &pw].concat();
        // A user name and Windows paths under it, joined at run time.
        let name = ["al", "ice"].concat();
        let win = ["C:", "Users", &name, "bin", "x.exe"].join("\\");
        let win_file = ["C:", "Users", &name, "f"].join("\\");
        let pin = ["12", "34"].concat();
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
                format!("git commit -m \"$(cat <<'EOF'\nline with {bearer}\n--password=x\nEOF\n)\" && ls"),
                "git commit -m <arg> && ls",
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
            (format!("ssh '{cred}@h.example'"), "ssh <arg>@h.example"),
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
            // An escaped `)` or backtick doesn't end a substitution; one holding quotes runs to
            // the end of the input, since where it ends can't be shown.
            (
                format!("ls $(echo \\) {pw}) x && ls `echo \\` {pw}` y"),
                "ls <arg> x && ls <arg> y",
            ),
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
            (
                format!("cat <<\\EOF\n{pw}\nEOF\nls"),
                "cat << <arg> ; ls",
            ),
            // A parameter expansion is one word.
            (format!("ls ${{a:-x {pw} y}} z"), "ls <arg> z"),
            // An assignment needs a variable's name.
            (
                format!("http://u:{pw}@h.example/p=1 curl"),
                "<arg> <arg>",
            ),
            // Logins, another user's home and scp-style paths are hidden.
            (format!("ls ~{name}/x ~/y ~"), "ls <arg> ~/y ~"),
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
            ("cargo build -p ../x".into(), "cargo build -p <arg>"),
            // Only in this copy so far.
            // Values sent as form data, and a password piped into `sudo -S`.
            (
                format!("curl --data-urlencode 'pw={pw}' -d k={pw} https://x.example"),
                "curl --data-urlencode <arg> -d <arg> https://x.example/",
            ),
            (format!("echo {pw} | sudo -S ls"), "echo <arg> | sudo -S ls"),
            // A number given as an option is shown only as `head`'s or `tail`'s count.
            (
                format!("cargo run -- -{pin} && tool -{pin} && tail -{pin} f"),
                "cargo run -- -<arg> && tool -<arg> && tail -1234 f",
            ),
            // A heredoc delimiter is read as the shell reads it; a quoted one is kept as
            // written, so its body ends only at that line (or at the end of the input).
            (
                format!("cat <<E\\\\OF\nEOF\n{pw}\nE\\OF\nls"),
                "cat << <arg> ; ls",
            ),
            (
                format!("cat <<'E\\OF'\nEOF\n{pw}"),
                "cat << <arg>",
            ),
            // Inside double quotes only some backslashes escape: a body line spelled like the
            // delimiter as written never ends the body early.
            (
                format!("cat <<\"E\\$F\"\nE\\$F\n{pw}\nE$F\nls"),
                "cat << <arg>",
            ),
            // A quoted delimiter without a backslash ends at its line.
            (format!("cat <<'EOF'\n{pw}\nEOF\nls"), "cat << EOF ; ls"),
            // A URL holding a backslash is never parsed: one would end its authority early.
            (
                format!("curl https://bot:{pin}\\@h.example/x"),
                "curl <arg>",
            ),
        ];
        // A failure names the case by its place and what was wanted, never the input or the
        // output: either may hold the secret.
        let wrong: Vec<String> = cases
            .iter()
            .enumerate()
            .filter(|(_, (c, shown))| shown_command(c, MAX) != *shown)
            .map(|(i, (_, shown))| format!("case #{i}: want {shown}"))
            .collect();
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        // A Windows home's user name is nowhere in the record, quoted or not.
        for command in [
            format!("{win} -v"),
            format!("\"{win}\" -v"),
            format!("cat {win_file}"),
            format!("cat \"{win_file}\""),
            format!("cat '{win_file}'"),
        ] {
            assert!(
                !shown_command(&command, MAX).contains(&name),
                "a Windows home's user name is still there"
            );
        }
        let long = "a ".repeat(1000);
        assert_eq!(
            shown_command(&format!("x {long}"), MAX).chars().count(),
            MAX
        );
        assert_eq!(shown_command("a\nb", MAX), "a ; b");
        // An assignment is a whole word whose name is an identifier.
        assert_eq!(
            shown_command("FOO=1 BAR_2=x env", MAX),
            "FOO=<arg> BAR_2=<arg> env"
        );
    }
}
