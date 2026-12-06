//! A command line as a handoff record keeps it: default deny. A copy of #532's
//! `tamma_core::act_events::shown_command` as of 950134173, with its later ae565496d (a `:`
//! before the `@` hides the word), so a command an attempt ran reads the same in the handoff
//! record as in its act events; #547 keeps one copy once both are on main. Stricter here, not in
//! #532 yet (each marked "Not in #532's copy yet" where it is):
//! - a word holding a backslash is never parsed as a URL;
//! - an scp-style `host:path` shows neither part (#532 shows the host);
//! - a number given as an option is shown only as `head`'s or `tail`'s count, at most 4 digits;
//! - an operator keeps its fd number (`3<<EOF`, `10<<EOF`, `0<<<x` are a heredoc or here-string),
//!   and a line continuation inside it is dropped (`<\⏎<EOF` is a heredoc);
//! - a heredoc delimiter holding `$` (`<<$'EOF'`) has no end, like one holding `\`;
//! - with an unquoted delimiter, a body line ending in an odd run of `\` joins the next, so
//!   that next line doesn't end the body;
//! - only a space or a tab separates words (a no-break space stays in its word).
//!
//! Shown: each program, operators and redirections, option names, an environment variable's
//! name, URLs without their credentials, path, query and fragment, and the few argument
//! positions [`Shows`] names, when they are plain names. Everything else is `<arg>`: every
//! option value, every other argument, environment values, a shell's `-c` script and any word
//! that expands a command (`$(…)`, `${…}`). Heredoc bodies and comments are left out. A
//! backslash stays in its word (it may be a Windows path's separator: `C:\Users\<name>`), and a
//! word holding one is never shown.

use tamma_core::redact::{redact, redact_personal};

use crate::record_text::clip_chars;

/// An operator without the fd number before it (`3<<` → `<<`).
fn without_fd(op: &str) -> &str {
    op.trim_start_matches(|c: char| c.is_ascii_digit())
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
    /// A heredoc delimiter no line equals: a line never holds a newline.
    const UNMATCHED_DELIMITER: &str = "\n";
    struct Words {
        out: Vec<Token>,
        word: String,
        quoted: bool,
        in_word: bool,
        /// The next word is a heredoc's delimiter.
        want_delim: bool,
        /// That heredoc was opened with `<<-`: its lines lose their leading tabs.
        delim_tabs: bool,
        /// Delimiters whose bodies start after the current line, and whether `<<-` opened them.
        heredocs: Vec<(String, bool, bool)>,
    }
    impl Words {
        fn flush(&mut self) {
            if self.in_word {
                let text = std::mem::take(&mut self.word);
                if std::mem::take(&mut self.want_delim) {
                    // A delimiter holding a backslash ends at a line the shell decides by
                    // whether the backslash was quoted (`<<\EOF` vs `<<"E\OF"`): it can't be
                    // told here, so the body runs to the end of the input (fail closed). Not in
                    // #532's copy yet: the same for a `$`, since `<<$'EOF'` reads as `$EOF` here
                    // but ends at `EOF` in the shell.
                    let delim = if text.contains(['\\', '$']) {
                        UNMATCHED_DELIMITER.into()
                    } else {
                        text.clone()
                    };
                    // Unquoted, a body line ending in an odd run of `\` goes on into the next.
                    self.heredocs.push((delim, self.delim_tabs, !self.quoted));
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
        delim_tabs: false,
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
                for (delim, tabs, joins) in std::mem::take(&mut w.heredocs) {
                    // Not in #532's copy yet: after a line ending in a continuation (unquoted
                    // delimiter), the next line can't end the body.
                    let mut continued = false;
                    while pos < chars.len() {
                        let end = chars[pos..]
                            .iter()
                            .position(|x| *x == '\n')
                            .map_or(chars.len(), |p| pos + p);
                        let line: String = chars[pos..end].iter().collect();
                        pos = end + 1;
                        // The line must be the delimiter exactly, as the shell compares it;
                        // `<<-` drops only leading tabs.
                        let ends = !continued
                            && delim
                                == if tabs {
                                    line.trim_start_matches('\t')
                                } else {
                                    line.as_str()
                                };
                        let backslashes = line.len() - line.trim_end_matches('\\').len();
                        continued = joins && backslashes % 2 == 1;
                        if ends {
                            break;
                        }
                    }
                }
                i = pos - 1;
            }
            // Not in #532's copy yet: only a space or a tab separates words, as in the shell.
            // Any other blank (a no-break space) stays in its word, so a heredoc delimiter
            // followed by one isn't cut short.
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
                op.push(c);
                // Not in #532's copy yet: the operator's length leaves out a fd number, so
                // `10<<EOF` and `3<<-EOF` keep their whole operator, and a line continuation
                // inside it is dropped as the shell drops it (`<\⏎<EOF` is `<<EOF`).
                loop {
                    let mut next = i + 1;
                    while chars.get(next) == Some(&'\\') && chars.get(next + 1) == Some(&'\n') {
                        next += 2;
                    }
                    match chars.get(next) {
                        Some(n)
                            if matches!(n, '|' | '&' | '<' | '>' | '-')
                                && without_fd(&op).len() < 3
                                && op != ";" =>
                        {
                            op.push(*n);
                            i = next;
                        }
                        _ => break,
                    }
                }
                let bare = without_fd(&op);
                w.want_delim = bare.starts_with("<<") && bare != "<<<";
                w.delim_tabs = bare == "<<-";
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
    // A password may hold `@`, so a word with more than one is never shown; with one, only
    // its host. An scp-style path (`host:path`) shows neither part.
    let Some((login, host)) = text.split_once('@') else {
        return if text.contains(':') {
            "<arg>".into()
        } else {
            text.to_owned()
        };
    };
    // As in #532's ae565496d: a `:` before the `@` is `user:password@host`, or a path holding
    // `@`; either way it can't be split safely.
    if host.contains('@') || login.contains(':') {
        return "<arg>".into();
    }
    match host.split_once(':') {
        Some((host, _)) => format!("<arg>@{host}:<arg>"),
        None => format!("<arg>@{host}"),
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
/// takes no value. Not in #532's copy yet: only `head`'s and `tail`'s, at most 4 digits, never
/// after `--`.
fn count(program: &str, text: &str) -> bool {
    matches!(program, "head" | "tail")
        && (2..=5).contains(&text.len())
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
                here_string = without_fd(&op) == "<<<";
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

/// A command line as a handoff record keeps it (see the module docs): a word holding a control
/// or BiDi character hidden whole, home folders as `~`, the line through the shared scrubs, at
/// most `max` characters.
pub(crate) fn shown_command(command: &str, max: usize) -> String {
    // A control or BiDi character, a `\r` too, stays in its word, which is then not plain and
    // never shown (`ls x\x1bsecret` is `ls <arg>`, as in #532). A `\` before a CRLF escapes the
    // `\r`, as in the shell, so a heredoc's `EOF\r` line or a `<<EO\` CRLF opener ends no body
    // early.
    let line = rendered(command.trim());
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
            // `case` is found next to any non-letter, not only a blank.
            (
                format!("ls $(!case x in a) {pw};; esac) && cat {pw}"),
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
            // A parameter expansion is one word.
            (format!("ls ${{a:-x {pw} y}} z"), "ls <arg> z"),
            // An expansion inside another may hold its close: it runs to the end.
            (format!("ls ${{A:-$(x }} {pw})}} && cat {pw}"), "ls <arg>"),
            (format!("ls $(echo ${{x)}} {pw}) && cat {pw}"), "ls <arg>"),
            (format!("ls $(a <(b) {pw}) && cat {pw}"), "ls <arg>"),
            ("ls $((1 + 2)) src".into(), "ls <arg> src"),
            (format!("ls $(echo ${{a:-)}} {pw}) && cat {pw}"), "ls <arg>"),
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
            // A password may hold `@`: a word with more than one is never shown.
            (
                format!("ls zq:p@{pw}@host.example zq:p@{pw}@host.example:{name}/r.git"),
                "ls <arg> <arg>",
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
            // A longer number is no count, and none of it is shown (stricter than #532).
            (format!("head -{} src/a.rs", "1234567"), "head -<arg> <arg>"),
            ("cargo build -p ../x".into(), "cargo build -p <arg>"),
            // Only in this copy so far: one row per form, so one failure hides no other.
            // Values sent as form data.
            (
                format!("curl --data-urlencode 'pw={pw}' -d k={pw} https://x.example"),
                "curl --data-urlencode <arg> -d <arg> https://x.example/",
            ),
            // A password piped into `sudo -S`.
            (format!("echo {pw} | sudo -S ls"), "echo <arg> | sudo -S ls"),
            // A URL holding a backslash is never parsed: one would end its authority early.
            (
                format!("curl https://bot:{pin}\\@h.example/x"),
                "curl <arg>",
            ),
            // A login whose password holds `@`.
            (format!("ssh u:{pw}@x@h.example"), "ssh <arg>"),
            // A URL whose password holds `@`: only its scheme and host.
            (
                format!("git clone https://u:pa@{pw}@localhost/x"),
                "git clone https://localhost/<arg>",
            ),
            // An scp-style path without a login.
            (
                format!("git clone host.example:{name}/r.git"),
                "git clone <arg>",
            ),
            // A parameter expansion inside a command substitution can't move where it ends.
            (
                format!("echo $(echo ${{x:-)}} ; {pw})"),
                "echo <arg>",
            ),
            // ANSI-C quoting with an escaped quote runs to the end of the input.
            (
                format!("mysql -p $'{pw}\\' x' && ls src"),
                "mysql -p <arg>",
            ),
            // A heredoc ends only at a line that is exactly its delimiter.
            (
                format!("cat <<EOF\n  EOF\n{pw}\nEOF\nls src"),
                "cat << EOF ; ls src",
            ),
            // `<<-` drops leading tabs only.
            (
                format!("cat <<-EOF\n  EOF\n{pw}\n\t\tEOF\nls src"),
                "cat <<- EOF ; ls src",
            ),
            // A `:` before the `@` is a login with its password, or a path holding `@`.
            (format!("ls u:p@{pw}"), "ls <arg>"),
            (format!("ssh u:{pw}@h.example"), "ssh <arg>"),
            (format!("git clone u:{pw}@h.example:r"), "git clone <arg>"),
            // A heredoc or here-string after a fd number.
            (format!("x 3<<EOF\n{pw}\nEOF\nls src"), "x 3<< EOF ; ls src"),
            (format!("exec 3<<EOF\n{pw}\nEOF"), "exec 3<< EOF"),
            (format!("cat 0<<-EOF\n\t{pw}\n\tEOF\nls src"), "cat 0<<- EOF ; ls src"),
            (format!("cat >f 1<<EOF\n{pw}\nEOF"), "cat > f 1<< EOF"),
            (format!("cat 0<<<{pw}"), "cat 0<<< <arg>"),
            (format!("cat 10<<EOF\n{pw}\nEOF"), "cat 10<< EOF"),
            // A line continuation inside an operator: still a heredoc.
            (
                format!("cat <\\\n<EOF |\n{pw}\nEOF\nwc -l"),
                "cat << EOF | ; wc -l",
            ),
            // A backslash delimiter: a line spelled like it doesn't end the body.
            (format!("cat <<\\EOF\n\\EOF\n{pw}"), "cat << <arg>"),
            // A delimiter holding `$`, or followed by a no-break space, has no earlier end.
            (format!("cat <<$'EOF'\n$EOF\n{pw}\nEOF"), "cat << <arg>"),
            (format!("cat <<EOF\u{a0}\nEOF\n{pw}"), "cat << <arg>"),
            // A word holding a control or BiDi character is hidden whole, never split.
            (format!("echo\u{b}{pw}"), "<arg>"),
            (format!("ls x\u{1b}{pw}"), "ls <arg>"),
            (format!("cat a\u{0}{pw}"), "cat <arg>"),
            (format!("git checkout main\u{1b}feature/{pw}"), "git checkout <arg>"),
            (format!("ls src\u{202e}{pw}"), "ls <arg>"),
            // A `\r` is a character, as in the shell: an `EOF\r` line doesn't end the body, a
            // `\` escapes it rather than continuing the line, and a delimiter followed by a
            // control character has no earlier end.
            (format!("cat <<EOF\nEOF\r\n{pw}\nEOF"), "cat << EOF"),
            (
                format!("curl -u \\\r\n  user:{pw} https://x.example"),
                "curl -u <arg> ; <arg> <arg>",
            ),
            (
                format!("cat <<EO\\\r\nF\nEOF\n{pw}\nEO\r\nls"),
                "cat << <arg>",
            ),
            (format!("cat <<EOF\u{1b}\nEOF\n{pw}"), "cat << <arg>"),
            // Two heredocs on one line: both bodies are left out.
            (
                format!("{{ cat <&3; cat <&4; }} 3<<A 4<<B\nx\nA\n{pw}\nB\nls"),
                "<arg> <arg> <& 3 ; cat <& 4 ; <arg> 3<< A 4<< B ; ls",
            ),
            // An operator is at most three characters (`<<<-x` is a here-string of `-x`), and
            // `;` takes nothing after it.
            (format!("cat <<<-{pw}"), "cat <<< <arg>"),
            ("ls;>f".into(), "ls ; > f"),
            // A body line ending in a continuation (unquoted delimiter) joins the next, which
            // then doesn't end the body; quoted, the body reads no `\`.
            (format!("cat <<EOF\nfoo\\\nEOF\n{pw}\nEOF\nls"), "cat << EOF ; ls"),
            (
                format!("cat <<-EOF\n\tfoo\\\n\tEOF\n{pw}\n\tEOF\nls"),
                "cat <<- EOF ; ls",
            ),
            ("cat <<'EOF'\nfoo\\\nEOF\nls src".into(), "cat << EOF ; ls src"),
            // A here-string opens no heredoc: the next line is a command.
            ("cat <<<w\nls src".into(), "cat <<< <arg> ; ls src"),
            // A quoted number is a word, not the operator's fd.
            (format!("cat \"3\"<<EOF\n{pw}\nEOF\nls"), "cat 3 << EOF ; ls"),
            // More than one `@`: a password may hold one.
            (format!("ssh u@{pw}@h.example"), "ssh <arg>"),
            // A number given as an option is shown only as `head`'s or `tail`'s count.
            (format!("cargo run -- -{pin}"), "cargo run -- -<arg>"),
            (format!("tool -{pin}"), "tool -<arg>"),
            (format!("tail -{pin} f"), "tail -1234 f"),
            (format!("head -{pin}5 f"), "head -<arg> <arg>"),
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
