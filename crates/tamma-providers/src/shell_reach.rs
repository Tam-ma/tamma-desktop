//! Whether a shell command reaches Tamma's own data: which paths each program of the command
//! reads, lists, writes or searches, as far as the text tells.
//!
//! The reading is strictly fail-closed. It judges only plain commands; anything else asks a
//! person. A heredoc that is only data (`cat > f <<'EOF'`, `tee -a f <<'EOF'`) is read by the
//! command map's normalizer (#320) and taken out before this reading (#353), so its body is
//! never read as commands; the write's target is still read here. Every other heredoc asks.
//!
//! - **Refuse**: a path a program is given lands under the state root (outside the run's own
//!   folders, links followed), a wildcard can match into it, or a recursive search starts
//!   from a folder that holds it (`grep -r x ~`, `rg x ~`, `find ~`). Paths written inside a
//!   word (a script, a `-c` value) count too.
//! - **Ask** (a person, at every dial): anything this reading does not fully understand. That
//!   is command substitution, backticks, `$'…'`, heredocs and here-strings, braces, `~user`,
//!   subshells and functions, `eval`, `source`, aliases, `sh -c`, inline interpreter code,
//!   `xargs`, `read`, `printf -v`, `+=`, changing `IFS`, `CDPATH` or `HOME`, wrappers with
//!   options, a variable that splits into several words, and any program given a value Tamma
//!   cannot resolve. So do a `cd` that is not one plain folder, a `popd` or `cd -` with no
//!   known folder to go back to, and a command that makes a link, drive or mount (`ln`,
//!   `mklink`, `subst`, `New-PSDrive`, `mount`) that a later path may go through. A
//!   recursive search with no path from a folder that holds the data asks too.
//!
//! Links and mounts that already exist are followed only as far as a written path goes
//! through them: a wildcard or a recursive walk over them, `/proc` links without `..`, and
//! hard links are left to the OS sandbox (#316).
//! - Otherwise nothing: printing a path (`echo $HOME`), listing the home folder (`cd ~ && ls`)
//!   and plain commands that name no such path keep the usual rules.
//!
//! A plain program the lists here don't know (`cargo test`, `node build.js`) is judged by the
//! paths in its words only. What it does inside is out of reach of any text check, so asking
//! about it would add a prompt to every build and test without closing anything.
//!
//! On Windows, `\` is a separator, `%NAME%` and `$env:NAME` are variables, `\\?\` paths, Git
//! Bash's `/c/…` and root-relative `\…` are resolved, and a share or a cmd `^` asks. Paths are
//! compared lower case.

use std::cell::Cell;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use crate::env_access::{landing, landing_checked};

/// What a command does with Tamma's data.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Reach {
    Clear,
    Ask,
    Refuse,
}

/// Internal outcome during [`Walk`]: distinguishes opaque/inline static-analysis limits
/// (`AskOpaque`, contained by a verified OS sandbox #316) from explicit state-root
/// boundary ambiguities (`Ask`, always asks) and explicit state-root hits (`Refuse`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum WalkReach {
    Clear,
    AskOpaque,
    Ask,
    Refuse,
}

fn to_reach(r: WalkReach, sandbox_verified: bool) -> Reach {
    match r {
        WalkReach::Clear => Reach::Clear,
        WalkReach::AskOpaque if sandbox_verified => Reach::Clear,
        WalkReach::AskOpaque | WalkReach::Ask => Reach::Ask,
        WalkReach::Refuse => Reach::Refuse,
    }
}

/// The folders that decide.
pub(crate) struct Fence<'a> {
    /// The state root's spellings, folded (lower case).
    pub roots: &'a [PathBuf],
    /// The run's own folders under it that a command may name (exact case on Unix, folded on
    /// Windows).
    pub own: &'a [PathBuf],
    /// The home folder.
    pub home: Option<&'a Path>,
    /// The shell's temporary folder (`$TMPDIR`, or `%TEMP%`/`%TMP%` on Windows).
    pub tmp: Option<&'a Path>,
}

/// A character that was quoted or escaped: literal, never a wildcard or a variable.
const LIT_DOLLAR: char = '\u{E000}';
const LIT_STAR: char = '\u{E001}';
const LIT_QUESTION: char = '\u{E002}';
const LIT_BRACKET: char = '\u{E003}';
const LIT_BRACE: char = '\u{E004}';
const LIT_PERCENT: char = '\u{E005}';
/// A `$` inside double quotes: its value is not split into words or expanded as a wildcard.
const QUOTED_DOLLAR: char = '\u{E006}';
/// Output of a command substitution: nothing Tamma can resolve.
const OPAQUE: char = '\u{E010}';

/// Most candidate values one word expands to before it counts as unresolvable.
const MAX_CANDIDATES: usize = 16;

fn literal(c: char) -> char {
    match c {
        '$' => LIT_DOLLAR,
        '*' => LIT_STAR,
        '?' => LIT_QUESTION,
        '[' => LIT_BRACKET,
        '{' => LIT_BRACE,
        '%' => LIT_PERCENT,
        c => c,
    }
}

fn unliteral(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            LIT_DOLLAR | QUOTED_DOLLAR => '$',
            LIT_STAR => '*',
            LIT_QUESTION => '?',
            LIT_BRACKET => '[',
            LIT_BRACE => '{',
            LIT_PERCENT => '%',
            c => c,
        })
        .collect()
}

/// A value put in unquoted: the shell expands its wildcards, quoted or not where it was set.
fn unglob(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            LIT_STAR => '*',
            LIT_QUESTION => '?',
            LIT_BRACKET => '[',
            c => c,
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Redirect {
    /// `>`, `>>`, `<`, `&>`, `>|`, `<>`: the next word is a path.
    Path,
    /// `>&`, `<&`: a descriptor, or a path when the word is not one.
    Fd,
    /// `<<<`: the next word is data.
    Here,
}

#[derive(Debug, PartialEq)]
enum Tok {
    Word(String),
    Sep,
    Redirect(Redirect),
}

/// A `~` at a word's start (or after `=` or `:`) that is not `~` or `~/…`: `~user`, `~+`, `~-`.
fn odd_tilde(chars: &[char], i: usize, word: &str, in_word: bool) -> bool {
    let at_start = !in_word || word.ends_with(['=', ':']);
    let next = chars.get(i + 1).copied();
    at_start
        && !matches!(next, None | Some('/'))
        && !next.is_some_and(|c| c.is_whitespace() || ";|&<>)".contains(c))
}

/// Splits the command into words, separators and redirections, and tells whether it holds
/// anything this reading does not fully understand (see the module docs). Heredoc bodies and
/// comments are skipped.
///
/// The returned [`WalkReach`] distinguishes opaque syntax (`WalkReach::AskOpaque`, e.g. heredocs,
/// substitutions, subshells, braces) from explicit boundary escapes (`WalkReach::Ask`, e.g.
/// `~user` or line-joined words/operators).
fn lex(text: &str, posix: bool) -> (Vec<Tok>, WalkReach) {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut want_delim: Option<bool> = None;
    let mut heredocs: Vec<(String, bool)> = Vec::new();
    // A carriage return, escaped or not, splits lines differently per shell: not followed.
    let mut odd = if text.contains('\r') {
        WalkReach::AskOpaque
    } else {
        WalkReach::Clear
    };
    let mut i = 0;
    let flush = |word: &mut String,
                 in_word: &mut bool,
                 out: &mut Vec<Tok>,
                 want_delim: &mut Option<bool>,
                 heredocs: &mut Vec<(String, bool)>| {
        if !*in_word {
            return;
        }
        let w = std::mem::take(word);
        *in_word = false;
        match want_delim.take() {
            Some(strip) => heredocs.push((unliteral(&w), strip)),
            None => out.push(Tok::Word(w)),
        }
    };
    macro_rules! flush {
        () => {
            flush(
                &mut word,
                &mut in_word,
                &mut out,
                &mut want_delim,
                &mut heredocs,
            )
        };
    }
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\n' => {
                flush!();
                out.push(Tok::Sep);
                i += 1;
                // Heredoc bodies: skip each up to its delimiter line.
                for (delim, strip) in std::mem::take(&mut heredocs) {
                    loop {
                        let start = i;
                        while i < chars.len() && chars[i] != '\n' {
                            i += 1;
                        }
                        let line: String = chars[start..i].iter().collect();
                        if i < chars.len() {
                            i += 1;
                        }
                        let line = if strip {
                            line.trim_start_matches('\t')
                        } else {
                            line.as_str()
                        };
                        if line == delim || i >= chars.len() {
                            break;
                        }
                    }
                }
                continue;
            }
            '\r' => {
                odd = odd.max(WalkReach::AskOpaque);
                flush!();
            }
            c if c.is_whitespace() => flush!(),
            '#' if !in_word => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            '\'' => {
                in_word = true;
                i += 1;
                while i < chars.len() && chars[i] != '\'' {
                    word.push(literal(chars[i]));
                    i += 1;
                }
                if i >= chars.len() {
                    odd = odd.max(WalkReach::AskOpaque);
                }
            }
            '"' => {
                in_word = true;
                i += 1;
                loop {
                    let Some(&d) = chars.get(i) else {
                        odd = odd.max(WalkReach::AskOpaque);
                        break;
                    };
                    if d == '"' {
                        break;
                    }
                    if posix && d == '\\' && i + 1 < chars.len() {
                        let next = chars[i + 1];
                        if matches!(next, '$' | '`' | '"' | '\\' | '\n') {
                            if next == '\n' {
                                // A line joined inside quotes may complete `$(`, `${` and the
                                // like: not followed here.
                                odd = odd.max(WalkReach::Ask);
                            } else {
                                word.push(literal(next));
                            }
                            i += 2;
                            continue;
                        }
                        word.push('\\');
                    } else if d == '`' || (d == '$' && chars.get(i + 1) == Some(&'(')) {
                        // A substitution inside quotes: its output is unknown.
                        odd = odd.max(WalkReach::AskOpaque);
                        word.push(OPAQUE);
                    } else if d == '$' && chars.get(i + 1) == Some(&'{') {
                        // Only a plain `"${name}"`.
                        let rest: String = chars[i + 2..].iter().collect();
                        match rest.find(['}', '"']) {
                            Some(end) if rest[end..].starts_with('}') && is_name(&rest[..end]) => {
                                word.push(QUOTED_DOLLAR);
                                word.push('{');
                                word.push_str(&rest[..end]);
                                word.push('}');
                                i += end + 3;
                            }
                            _ => {
                                odd = odd.max(WalkReach::AskOpaque);
                                word.push(OPAQUE);
                                i += 2;
                            }
                        }
                        continue;
                    } else if d == '$' {
                        word.push(QUOTED_DOLLAR);
                    } else {
                        word.push(literal(d));
                    }
                    i += 1;
                }
            }
            '\\' if posix => {
                if let Some(&next) = chars.get(i + 1) {
                    if next != '\n' {
                        in_word = true;
                        word.push(literal(next));
                    } else if i > 0 && (in_word || !matches!(chars[i - 1], ' ' | '\t' | '\n')) {
                        // A joined line that continues a word or an operator (`$` then `(`,
                        // `<` then `<`, `~` then `user`) may complete what this reading looks
                        // ahead for: not followed. After a blank (a space, tab or newline, not
                        // an escaped one) it only continues the command.
                        odd = odd.max(WalkReach::Ask);
                    }
                    i += 1;
                }
            }
            '$' if posix && matches!(chars.get(i + 1), Some('\'' | '"')) => {
                // `$'…'` and `$"…"`: escapes and translations this reading does not follow.
                odd = odd.max(WalkReach::AskOpaque);
                in_word = true;
                word.push(OPAQUE);
            }
            '$' if chars.get(i + 1) == Some(&'(') => {
                // `$(…)` / `$((…))`: the word gets an unknown part; what runs inside is read
                // as commands of its own.
                odd = odd.max(WalkReach::AskOpaque);
                in_word = true;
                word.push(OPAQUE);
                flush!();
                out.push(Tok::Sep);
                i += 2;
                continue;
            }
            '$' if chars.get(i + 1) == Some(&'{') => {
                // Only a plain `${name}`.
                let rest: String = chars[i + 2..].iter().collect();
                in_word = true;
                match rest.find('}') {
                    Some(end) if is_name(&rest[..end]) => {
                        word.push_str("${");
                        word.push_str(&rest[..end]);
                        word.push('}');
                        i += end + 3;
                    }
                    _ => {
                        odd = odd.max(WalkReach::AskOpaque);
                        word.push(OPAQUE);
                        i += 2;
                    }
                }
                continue;
            }
            '`' => {
                odd = odd.max(WalkReach::AskOpaque);
                in_word = true;
                word.push(OPAQUE);
                flush!();
                out.push(Tok::Sep);
            }
            '~' if posix && odd_tilde(&chars, i, &word, in_word) => {
                odd = odd.max(WalkReach::Ask);
                in_word = true;
                word.push(c);
            }
            '{' | '}' => {
                // Brace expansion or a command group.
                odd = odd.max(WalkReach::AskOpaque);
                in_word = true;
                word.push(c);
            }
            '^' if !posix => {
                // A cmd escape.
                odd = odd.max(WalkReach::AskOpaque);
                in_word = true;
                word.push(c);
            }
            '&' if chars.get(i + 1) == Some(&'>') => {
                flush!();
                out.push(Tok::Redirect(Redirect::Path));
                i += 2;
                if chars.get(i) == Some(&'>') {
                    i += 1;
                }
                continue;
            }
            ';' | '&' | '|' => {
                flush!();
                out.push(Tok::Sep);
            }
            '(' | ')' => {
                // A subshell, a function, process substitution or arithmetic.
                odd = odd.max(WalkReach::AskOpaque);
                flush!();
                out.push(Tok::Sep);
            }
            '<' | '>' => {
                // `2>`: the digits are a descriptor, not a word.
                if in_word && !word.is_empty() && word.chars().all(|d| d.is_ascii_digit()) {
                    word.clear();
                    in_word = false;
                }
                flush!();
                let rest: String = chars[i..chars.len().min(i + 3)].iter().collect();
                let (kind, len) = if rest.starts_with("<<<") {
                    odd = odd.max(WalkReach::AskOpaque);
                    (Some(Redirect::Here), 3)
                } else if rest.starts_with("<<-") {
                    odd = odd.max(WalkReach::AskOpaque);
                    want_delim = Some(true);
                    (None, 3)
                } else if rest.starts_with("<<") {
                    odd = odd.max(WalkReach::AskOpaque);
                    want_delim = Some(false);
                    (None, 2)
                } else if rest.starts_with(">&") || rest.starts_with("<&") {
                    (Some(Redirect::Fd), 2)
                } else if rest.starts_with(">>") || rest.starts_with(">|") || rest.starts_with("<>")
                {
                    (Some(Redirect::Path), 2)
                } else {
                    (Some(Redirect::Path), 1)
                };
                if let Some(kind) = kind {
                    out.push(Tok::Redirect(kind));
                }
                i += len;
                continue;
            }
            c => {
                in_word = true;
                word.push(c);
            }
        }
        i += 1;
    }
    flush!();
    (out, odd)
}

/// One simple command: its words and its redirections' targets.
#[derive(Default, Debug)]
struct Simple {
    words: Vec<String>,
    redirects: Vec<(Redirect, String)>,
}

fn simple_commands(tokens: Vec<Tok>) -> Vec<Simple> {
    let mut out = vec![Simple::default()];
    let mut pending: Option<Redirect> = None;
    for t in tokens {
        let cur = out.last_mut().expect("one command");
        match t {
            Tok::Sep => {
                pending = None;
                if !cur.words.is_empty() || !cur.redirects.is_empty() {
                    out.push(Simple::default());
                }
            }
            Tok::Redirect(r) => pending = Some(r),
            Tok::Word(w) => match pending.take() {
                Some(r) => cur.redirects.push((r, w)),
                None => cur.words.push(w),
            },
        }
    }
    out.retain(|s| !s.words.is_empty() || !s.redirects.is_empty());
    out
}

/// Programs whose arguments are only printed or tested, never opened.
const PRINTERS: &[&str] = &[
    "echo",
    "printf",
    "true",
    "false",
    ":",
    "pwd",
    "sleep",
    "exit",
    "return",
    "set",
    "shift",
    "wait",
    "test",
    "[",
    "[[",
    "write-host",
    "write-output",
];

/// Programs that walk a whole tree from each folder they are given (or from the current one).
const WALKERS: &[&str] = &[
    "rg", "ag", "ack", "fd", "find", "tree", "du", "rsync", "tar",
];

/// Programs that run the rest of their words as another command.
const WRAPPERS: &[&str] = &[
    "sudo",
    "doas",
    "nohup",
    "nice",
    "ionice",
    "chrt",
    "taskset",
    "setsid",
    "caffeinate",
    "unbuffer",
    "command",
    "exec",
    "builtin",
    "stdbuf",
];

/// Programs and shell words whose effect this reading does not follow: they run text as
/// commands, change how later words are read, or set variables from what they read.
const UNFOLLOWED: &[&str] = &[
    "eval",
    "source",
    ".",
    "alias",
    "unalias",
    "shopt",
    "setopt",
    "enable",
    "trap",
    "function",
    "case",
    "select",
    "coproc",
    "mapfile",
    "readarray",
    "getopts",
    "let",
    "declare",
    "typeset",
    "xargs",
    "parallel",
    "fc",
    "hash",
    "bind",
    "complete",
    "compgen",
    "watch",
    "cmd",
    "powershell",
    "powershell_ise",
    "pwsh",
    "invoke-expression",
    "iex",
    "start-process",
    "invoke-command",
    // They make a drive, mount or link that a later path in the same command may go through.
    "subst",
    "new-psdrive",
    "ndr",
    "mount",
    "umount",
    "bindfs",
    "fsutil",
    "junction64",
    "junction64a",
    "unshare",
    "nsenter",
];

/// POSIX shells: they run a script file, or text (`-c`, standard input) this reading does not
/// follow.
const SHELLS: &[&str] = &[
    "sh", "ash", "hush", "bash", "zsh", "dash", "ksh", "mksh", "fish", "csh", "tcsh",
];

/// Variables that change how the shell reads what follows, runs hooks, or what `~` and `cd` mean.
/// (`handle_read` additionally validates every target variable through the shared shell-aware
/// `tamma_decide::matrix::is_safe_local_var_name`, which rejects `PATH`, lowercase zsh `path`,
/// `fpath`, `module_path`, `ld_*`, `dyld_*`, etc.)
const SHELL_STATE: &[&str] = &[
    "home",
    "ifs",
    "cdpath",
    "bash_env",
    "env",
    "prompt_command",
    "globignore",
    "oldpwd",
    "pwd",
    "shellopts",
    "bashopts",
    "zdotdir",
    "nullcmd",
    "readnullcmd",
    "precmd_functions",
    "preexec_functions",
    "chpwd_functions",
    "periodic_functions",
    "zshexit_functions",
    "zshaddhistory_functions",
];

fn base_name(program: &str) -> &str {
    program.rsplit('/').next().unwrap_or(program)
}

fn is_name(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `name=value` as an assignment.
fn assignment(word: &str) -> Option<(&str, &str)> {
    let (name, value) = word.split_once('=')?;
    is_name(name).then_some((name, value))
}

/// `name+=value` or `name[i]=value`: an assignment this reading does not follow.
fn odd_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let (name, append) = match name.strip_suffix('+') {
        Some(n) => (n, true),
        None => (name, false),
    };
    let base = name.split('[').next().unwrap_or(name);
    is_name(base) && (append || name != base)
}

/// True when `program` walks a whole tree because of its flags (`grep -r`, `ls -R`,
/// `cp -a`, `Get-ChildItem -Recurse`, `findstr /s`).
fn recursive_flags(program: &str, args: &[String]) -> bool {
    let short = |letters: &[char]| {
        args.iter().any(|a| {
            a.starts_with('-')
                && !a.starts_with("--")
                && a.len() > 1
                && a[1..].chars().all(|c| c.is_ascii_alphanumeric())
                && a[1..].contains(letters)
        })
    };
    let long = |names: &[&str]| args.iter().any(|a| names.contains(&a.as_str()));
    match program {
        "grep" | "egrep" | "fgrep" | "zgrep" => {
            short(&['r', 'R'])
                || long(&["--recursive", "--dereference-recursive"])
                || args.iter().any(|a| {
                    a.strip_prefix("--directories=")
                        .is_some_and(|v| v.eq_ignore_ascii_case("recurse"))
                })
                || args.windows(2).any(|w| {
                    matches!(w[0].as_str(), "-d" | "--directories")
                        && w[1].eq_ignore_ascii_case("recurse")
                })
        }
        "ls" => short(&['R']) || long(&["--recursive"]),
        "cp" | "scp" | "chmod" | "chown" | "rm" | "zip" => {
            short(&['r', 'R']) || long(&["--recursive"]) || (program == "cp" && short(&['a']))
        }
        "get-childitem" | "gci" | "dir" | "remove-item" | "copy-item" => args
            .iter()
            .any(|a| a.eq_ignore_ascii_case("-recurse") || a.eq_ignore_ascii_case("/s")),
        "findstr" | "xcopy" | "robocopy" => args.iter().any(|a| a.eq_ignore_ascii_case("/s")),
        _ => false,
    }
}

/// Flags of the search programs that take the next word as their value.
fn takes_value(program: &str, flag: &str) -> bool {
    match program {
        "grep" | "egrep" | "fgrep" | "zgrep" => {
            matches!(flag, "-e" | "-f" | "-m" | "-A" | "-B" | "-C" | "-d" | "-D")
        }
        "rg" | "ag" | "ack" | "fd" => matches!(
            flag,
            "-e" | "-f"
                | "-g"
                | "-t"
                | "-T"
                | "-m"
                | "-A"
                | "-B"
                | "-C"
                | "-j"
                | "-M"
                | "--glob"
                | "--iglob"
                | "--type"
                | "--type-not"
                | "--max-count"
                | "--regexp"
                | "--file"
                | "--exclude"
                | "--extension"
        ),
        _ => false,
    }
}

/// The folders a search program walks: its path arguments, or `None` when it has none (and so
/// walks the current folder).
fn search_paths<'a>(program: &str, args: &'a [String]) -> Option<Vec<&'a str>> {
    let mut positional = Vec::new();
    let mut pattern_given = false;
    let mut skip = false;
    for (i, a) in args.iter().enumerate() {
        if skip {
            skip = false;
            continue;
        }
        if program == "find" {
            if a.starts_with('-') || a == "(" || a == "!" {
                break;
            }
            positional.push(a.as_str());
            continue;
        }
        if a == "--" {
            positional.extend(args[i + 1..].iter().map(String::as_str));
            break;
        }
        if a.starts_with('-') && a.len() > 1 {
            if matches!(a.as_str(), "-e" | "-f" | "--regexp" | "--file") {
                pattern_given = true;
            }
            skip = takes_value(program, a);
            continue;
        }
        positional.push(a.as_str());
    }
    let paths: Vec<&str> = match program {
        "grep" | "egrep" | "fgrep" | "zgrep" | "rg" | "ag" | "ack" | "fd" if !pattern_given => {
            positional.into_iter().skip(1).collect()
        }
        _ => positional,
    };
    (!paths.is_empty()).then_some(paths)
}

/// For an interpreter: whether it runs inline code (`python -c`, `node -e`, `perl -ne`) or
/// code from standard input (no script given). `None` for any other program.
fn inline_code(program: &str, args: &[String]) -> Option<bool> {
    let (letters, longs, info): (&[char], &[&str], &[&str]) = match program {
        p if p.starts_with("python") || p.starts_with("pypy") => {
            (&['c'], &["command"], &["--version", "-V", "--help", "-h"])
        }
        "node" | "nodejs" | "bun" => (
            &['e', 'p'],
            &["eval", "print"],
            &["--version", "-v", "--help", "-h", "--test"],
        ),
        "perl" => (&['e', 'E'], &[], &["--version", "-v"]),
        "ruby" => (&['e'], &[], &["--version", "-v"]),
        "php" => (&['r'], &[], &["--version", "-v"]),
        "lua" | "luajit" | "rscript" | "osascript" => (&['e'], &[], &["--version", "-v"]),
        "deno" => {
            let sub = args.iter().find(|a| !a.starts_with('-'));
            return Some(sub.is_none_or(|s| matches!(s.as_str(), "eval" | "repl")));
        }
        _ => return None,
    };
    let mut operand = false;
    for a in args {
        if a == "-" {
            return Some(true);
        }
        if let Some(long) = a.strip_prefix("--") {
            if longs
                .iter()
                .any(|l| long == *l || long.starts_with(&format!("{l}=")))
            {
                return Some(true);
            }
            continue;
        }
        if let Some(short) = a.strip_prefix('-') {
            if short.contains(letters) && !info.contains(&a.as_str()) {
                return Some(true);
            }
            continue;
        }
        operand = true;
        break;
    }
    Some(!operand && !args.iter().any(|a| info.contains(&a.as_str())))
}

/// An awk program that is not strictly read-only (the command map's grammar: patterns, safe
/// scalar state assignments, and actions that only print operands), or one with options this
/// reading does not allow (`-f file`, `-i inplace`, `-l ext`, invalid `-v`, etc.). Anything else
/// may run commands, read other files (`ARGV`, `getline`) or write (`print > f`), so it asks.
///
/// `-v var=val` is allowed only when `var` is a safe user variable name (not `ARGV`, `ENVIRON`,
/// `PROCINFO`, etc.); the `val` part is still checked by [`Walk::arg`] against the state-root
/// fence (and fails closed if it expands from an unknown shell variable).
pub(crate) fn awk_runs(args: &[String]) -> bool {
    let mut i = 0;
    let mut after_dd = false;
    while let Some(a) = args.get(i) {
        let a = unliteral(a);
        if !after_dd && a == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if !after_dd && a.starts_with('-') {
            if a == "-F" {
                if args.get(i + 1).is_none() {
                    return true;
                }
                i += 2;
                continue;
            }
            if a.starts_with("-F") {
                i += 1;
                continue;
            }
            if a == "-v" {
                let Some(val) = args.get(i + 1) else {
                    return true;
                };
                if tamma_decide::matrix::awk_var_assign_name_ok(&unliteral(val)).is_none() {
                    return true;
                }
                i += 2;
                continue;
            }
            if let Some(rest) = a.strip_prefix("-v") {
                if tamma_decide::matrix::awk_var_assign_name_ok(rest).is_none() {
                    return true;
                }
                i += 1;
                continue;
            }
            return true;
        }
        if !tamma_decide::matrix::awk_program_is_safe(&a) {
            return true;
        }
        // POSIX/GNU AWK interprets `name=value` and `ns::name=value` in the file operand list as
        // variable assignments (bypassing `-v`'s special-variable guard), and unanchored globs
        // (`*`, `foo*`, `F*/bar`) can expand to such assignments in CWD. Require `./foo=bar` /
        // `./*` / `dir/*`.
        return args[i + 1..].iter().any(|op| {
            tamma_decide::matrix::is_awk_operand_assignment(&unliteral(op))
                || tamma_decide::matrix::is_unanchored_awk_glob(op)
        });
    }
    false
}

/// The index just past the `d`-delimited part that opens at `at` (`/re/`).
fn delimited(cs: &[char], at: usize, d: char) -> Option<usize> {
    let mut i = at + 1;
    while i < cs.len() {
        if cs[i] == '\\' {
            i += 2;
            continue;
        }
        if cs[i] == d {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

/// A sed script of plain commands only: addresses, then `p`, `d`, `q`, `n`, `s///` with plain
/// flags and the like. `e`, `r`, `w` (which run or open files) and anything not read here
/// are not plain.
fn sed_plain(script: &str) -> bool {
    let cs: Vec<char> = unliteral(script).chars().collect();
    let n = cs.len();
    let mut i = 0;
    loop {
        while i < n && (cs[i].is_whitespace() || cs[i] == ';') {
            i += 1;
        }
        if i >= n {
            return true;
        }
        for _ in 0..2 {
            if i < n && (cs[i].is_ascii_digit() || cs[i] == '$') {
                while i < n && (cs[i].is_ascii_digit() || "$~+".contains(cs[i])) {
                    i += 1;
                }
            } else if i < n && cs[i] == '/' {
                let Some(end) = delimited(&cs, i, '/') else {
                    return false;
                };
                i = end;
                while i < n && "IM".contains(cs[i]) {
                    i += 1;
                }
            }
            if i < n && cs[i] == ',' {
                i += 1;
            } else {
                break;
            }
        }
        while i < n && (cs[i] == ' ' || cs[i] == '!') {
            i += 1;
        }
        let Some(&cmd) = cs.get(i) else {
            return false;
        };
        match cmd {
            'p' | 'd' | 'q' | 'Q' | '=' | 'n' | 'N' | 'P' | 'D' | 'g' | 'G' | 'h' | 'H' | 'x'
            | 'l' | '{' | '}' => {
                i += 1;
                while i < n && cs[i].is_ascii_digit() {
                    i += 1;
                }
            }
            's' | 'y' => {
                let Some(&d) = cs.get(i + 1) else {
                    return false;
                };
                if d == '\\' || d.is_whitespace() {
                    return false;
                }
                let Some(mid) = delimited(&cs, i + 1, d) else {
                    return false;
                };
                let Some(end) = delimited(&cs, mid - 1, d) else {
                    return false;
                };
                i = end;
                if cmd == 's' {
                    while i < n && "gpiImM0123456789".contains(cs[i]) {
                        i += 1;
                    }
                }
            }
            _ => return false,
        }
        if i < n && !(cs[i].is_whitespace() || cs[i] == ';' || cs[i] == '}') {
            return false;
        }
    }
}

/// A sed command whose script runs or opens something (`e`, `r`, `w`), comes from a file, or
/// uses an option this reading doesn't know.
fn sed_runs(args: &[String]) -> bool {
    const PLAIN: &str = "nErsuz";
    let mut scripts: Vec<&str> = Vec::new();
    let mut from_operand = true;
    let mut i = 0;
    while let Some(a) = args.get(i) {
        i += 1;
        if let Some(s) = a.strip_prefix("--expression=") {
            scripts.push(s);
            from_operand = false;
            continue;
        }
        match a.as_str() {
            "-e" | "--expression" => {
                scripts.push(args.get(i).map_or("", String::as_str));
                from_operand = false;
                i += 1;
            }
            "--" | "--quiet" | "--silent" | "--regexp-extended" | "--separate" | "--unbuffered"
            | "--null-data" | "--posix" | "--sandbox" | "--debug" => {}
            s if s.starts_with("-i") || s.starts_with("--in-place") => {}
            s if s.starts_with('-') && !s.starts_with("--") && s.len() > 1 => {
                let letters = &s[1..];
                match letters.strip_suffix('e') {
                    Some(rest) if rest.chars().all(|c| PLAIN.contains(c)) => {
                        scripts.push(args.get(i).map_or("", String::as_str));
                        from_operand = false;
                        i += 1;
                    }
                    _ if letters.chars().all(|c| PLAIN.contains(c)) => {}
                    _ => return true,
                }
            }
            s if s.starts_with('-') => return true,
            s => {
                if from_operand {
                    scripts.push(s);
                    from_operand = false;
                }
            }
        }
    }
    scripts.iter().any(|s| !sed_plain(s))
}

/// Options that make a known program run another one, or open what its other words don't
/// say (`find -exec`, `rg --pre`, `tar --to-command`, sqlite3 dot commands).
fn runs_more(program: &str, args: &[String]) -> bool {
    let any = |f: &dyn Fn(&str) -> bool| args.iter().any(|a| f(&unliteral(a)));
    match program {
        "find" => any(&|a| {
            matches!(
                a,
                "-exec"
                    | "-execdir"
                    | "-ok"
                    | "-okdir"
                    | "-fprint"
                    | "-fprint0"
                    | "-fprintf"
                    | "-fls"
            )
        }),
        "fd" => any(&|a| matches!(a, "-x" | "--exec" | "-X" | "--exec-batch")),
        "rg" => any(&|a| a.starts_with("--pre")),
        "tar" => any(&|a| {
            a == "-I"
                || a == "-F"
                || [
                    "--to-command",
                    "--use-compress-program",
                    "--checkpoint-action",
                    "--info-script",
                    "--new-volume-script",
                    "--rsh-command",
                ]
                .iter()
                .any(|f| a.starts_with(f))
        }),
        "rsync" => any(&|a| a == "-e" || a.starts_with("--rsh") || a.starts_with("--rsync-path")),
        "scp" => any(&|a| a.starts_with("-S") || a.starts_with("-o") || a.starts_with("-F")),
        "zip" => any(&|a| a == "-TT" || a.starts_with("--unzip-command")),
        "sort" => any(&|a| a.starts_with("--compress-program")),
        "split" => any(&|a| a.starts_with("--filter")),
        "sqlite3" => any(&|a| {
            let a = a.to_ascii_lowercase();
            [
                ".shell",
                ".system",
                ".load",
                ".read",
                ".import",
                ".once",
                ".output",
                ".open",
                ".save",
                ".backup",
                ".restore",
                ".excel",
                "-cmd",
                "-init",
                "readfile",
                "writefile",
                "edit(",
                "load_extension",
            ]
            .iter()
            .any(|k| a.contains(k))
        }),
        "awk" | "gawk" | "mawk" | "nawk" => awk_runs(args),
        "sed" | "gsed" => sed_runs(args),
        _ => false,
    }
}

/// Whether a wildcard segment can match a name. On POSIX shells a `*` or `?` skips names that
/// start with `.` (only a pattern that starts with one matches them); on Windows it doesn't.
/// A class counts as matching anything.
pub(crate) fn glob_match(pattern: &str, name: &str, windows: bool) -> bool {
    let dot_rule = !windows && name.starts_with('.') && !pattern.starts_with('.');
    if pattern.contains(['[', '{']) {
        return !dot_rule;
    }
    if dot_rule {
        return false;
    }
    // Two pointers and the last `*` to fall back to: linear in the pattern for each name
    // position, never a split of the name tried for every `*` (`*****…x`).
    fn go(p: &[char], n: &[char]) -> bool {
        let (mut pi, mut ni) = (0, 0);
        let mut star: Option<(usize, usize)> = None;
        while ni < n.len() {
            match p.get(pi) {
                Some('*') => {
                    star = Some((pi, ni));
                    pi += 1;
                }
                Some(c) if *c == '?' || unliteral_char(*c) == n[ni] => {
                    pi += 1;
                    ni += 1;
                }
                _ => match star {
                    Some((sp, sn)) => {
                        star = Some((sp, sn + 1));
                        pi = sp + 1;
                        ni = sn + 1;
                    }
                    None => return false,
                },
            }
        }
        p[pi..].iter().all(|c| *c == '*')
    }
    let p: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let n: Vec<char> = name.chars().collect();
    go(&p, &n)
}

fn unliteral_char(c: char) -> char {
    unliteral(&c.to_string()).chars().next().unwrap_or(c)
}

fn lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

fn fold(p: &Path) -> PathBuf {
    PathBuf::from(p.to_string_lossy().to_ascii_lowercase())
}

fn drive_path(word: &str) -> bool {
    let b = word.as_bytes();
    b.len() >= 2
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && (b.len() == 2 || matches!(b[2], b'/' | b'\\'))
}

/// What follows a Windows device prefix (`\\?\`, `\\.\` or `\??\`, with `\` written `/`).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Device<'a> {
    /// No such prefix: the path as written.
    No(&'a str),
    /// A drive path behind it: `\\?\C:\x` is `C:/x`.
    Drive(&'a str),
    /// Anything else behind it (a share through `UNC\`, a pipe, a volume id, a bare drive):
    /// not read here, so a person decides.
    Other,
}

/// Splits a Windows device prefix off a path whose `\` are already `/`. A `?` quoted in a
/// shell word (kept as a literal marker) counts as `?`. Pure: callers apply it on Windows only.
pub(crate) fn device_prefix(text: &str) -> Device<'_> {
    for p in ["//?/", "//./", "/??/"] {
        // Each `?` may be written plain or quoted, independently (`/'?'?/`).
        let mut chars = text.chars();
        let matched = p.chars().all(|want| {
            chars
                .next()
                .is_some_and(|c| c == want || (want == '?' && c == LIT_QUESTION))
        });
        if matched {
            let rest = chars.as_str();
            let b = rest.as_bytes();
            let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/';
            return if drive {
                Device::Drive(rest)
            } else {
                Device::Other
            };
        }
    }
    Device::No(text)
}

/// MSYS2 (Git Bash) spells drive `d` as `/cygdrive/d/…` and `/proc/cygdrive/d/…`: `Some` with
/// the drive path for those, `Some(None)` for another `/cygdrive` form (no drive Tamma can
/// tell), and `None` for any other path.
pub(crate) fn cygdrive(text: &str) -> Option<Option<String>> {
    let lower = text.to_ascii_lowercase();
    let rest = ["/proc/cygdrive", "/cygdrive"]
        .iter()
        .find_map(|p| lower.strip_prefix(p))?;
    if !rest.is_empty() && !rest.starts_with('/') {
        // `/cygdrivex`: another name.
        return None;
    }
    let at = text.len() - rest.len();
    let b = rest.as_bytes();
    let drive = b.len() >= 2 && b[1].is_ascii_alphabetic() && (b.len() == 2 || b[2] == b'/');
    // MSYS folds `..` before it looks up the mount, so `/proc/cygdrive/c/../..` is `/proc`:
    // a `..` anywhere after the prefix is not followed.
    if rest.split('/').any(|s| s == "..") {
        return Some(None);
    }
    Some(drive.then(|| {
        let tail = text.get(at + 2..).unwrap_or("");
        format!(
            "{}:/{}",
            &text[at + 1..at + 2],
            tail.trim_start_matches('/')
        )
    }))
}

/// True when an absolute path goes through `/proc` (or `<drive>:/proc`) at any point, `..`
/// included. Its links (`self/cwd`, `self/root`, `<pid>/fd`) name another process's folders,
/// so where it lands can't be told from here.
pub(crate) fn passes_proc(p: &Path) -> bool {
    let mut absolute = false;
    let mut depth = 0usize;
    for c in p.components() {
        match c {
            Component::Prefix(_) | Component::RootDir => absolute = true,
            Component::CurDir => {}
            Component::ParentDir => depth = depth.saturating_sub(1),
            // A drive written as a name (`c:` off Windows) is a root too.
            Component::Normal(n) if depth == 0 && is_drive_name(n) => absolute = true,
            Component::Normal(n) => {
                depth += 1;
                if absolute && depth == 1 && n.eq_ignore_ascii_case("proc") {
                    return true;
                }
            }
        }
    }
    false
}

/// On Windows, a `/`-rooted path that is not a drive path (`c:/x`, Git Bash's `/c/x`) is in
/// MSYS's own tree, where `.` and `..` reach its mounts (`/./c`, `/tmp/../cygdrive/c`). True
/// for such a path with a `.` or `..` part: a person decides. A drive path's `..` is
/// [`climbs_drive_root`]'s.
pub(crate) fn msys_dots(text: &str) -> bool {
    msys_folder(text) && text.split('/').any(|s| s == "." || s == "..")
}

/// True when a `..` in a drive path (`c:/x/..`) climbs to the drive's root or past it. In Git
/// Bash the drive is the mount `/c`, and `..` from it is MSYS's own `/`: not followed.
pub(crate) fn climbs_drive_root(p: &Path) -> bool {
    let mut drive = false;
    let mut depth = 0usize;
    for (k, c) in p.components().enumerate() {
        match c {
            Component::Prefix(_) => drive = true,
            Component::Normal(n) if k == 0 && is_drive_name(n) => drive = true,
            Component::RootDir | Component::CurDir => {}
            Component::Normal(_) => depth += 1,
            Component::ParentDir => {
                if drive && depth <= 1 {
                    return true;
                }
                depth = depth.saturating_sub(1);
            }
        }
    }
    false
}

/// On Windows, a `/`-rooted folder in MSYS's own tree (`/`, `/tmp`), not a drive (`/c/x`) or a
/// `/cygdrive` path: what is relative to it can't be told from here.
pub(crate) fn msys_folder(text: &str) -> bool {
    let Some(rest) = text.strip_prefix('/') else {
        return false;
    };
    let r = rest.as_bytes();
    let drive = !r.is_empty() && r[0].is_ascii_alphabetic() && (r.len() == 1 || r[1] == b'/');
    !text.starts_with("//") && !drive && cygdrive(text).is_none()
}

fn is_drive_name(n: &std::ffi::OsStr) -> bool {
    let b = n.as_encoded_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// True when `p` is a root: `/`, or `c:/` (`c:` written as a name off Windows).
fn is_root(p: &Path) -> bool {
    let mut any = false;
    for c in p.components() {
        match c {
            Component::Prefix(_) | Component::RootDir => any = true,
            Component::Normal(n) if !any && is_drive_name(n) => any = true,
            Component::CurDir => {}
            _ => return false,
        }
    }
    any
}

/// The parts of a word that look like paths (`../x` in `open('../x')`), split at the
/// punctuation that code, option values, and parameter expansions put around them.
fn path_tokens(value: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in unliteral(value)
        .split(|c: char| c.is_whitespace() || c == OPAQUE || "'\"(),;<>|=+`{}[]".contains(c))
    {
        if raw.contains('/') || raw.starts_with('~') {
            out.push(raw.to_owned());
        }
        // POSIX parameter expansion defaults/errors (`${VAR:-/proc/self/environ}`,
        // `${VAR:?/proc/self/environ}`): inspect the right-hand literal too.
        for sep in [":-", ":?"] {
            if let Some((_, rhs)) = raw.split_once(sep) {
                if rhs.contains('/') || rhs.starts_with('~') {
                    out.push(rhs.to_owned());
                }
            }
        }
    }
    out
}

/// A word with its variables put in: each value it can take, or `None` when one of them is
/// not known before the command runs (or splits into several words).
type Values = Option<Vec<String>>;

/// Resolved path targets from [`Walk::places`]: base path plus trailing wildcard segments.
type PathTargets = Vec<(PathBuf, Vec<String>)>;

/// How a program uses a word.
#[derive(Clone, Copy, PartialEq)]
enum Use {
    /// Printed or tested only.
    Print,
    /// The value of an assignment: checked where it is used.
    Assign,
    /// Anything else: a program may open it.
    Open,
}

struct Walk<'a> {
    fence: &'a Fence<'a>,
    windows: bool,
    /// `\` escapes the next character, as in a POSIX shell (Git Bash on Windows). Otherwise it
    /// is a path separator, as in cmd and PowerShell.
    escapes: bool,
    /// Every folder the command may be in by now (a `cd` adds one; conditions are not followed).
    cwds: Vec<PathBuf>,
    /// A `cd` went somewhere Tamma cannot resolve.
    lost: bool,
    /// `CDPATH` is set: a `cd` to a bare name may go anywhere.
    cdpath: bool,
    /// The environment the agent's shell inherits.
    env: &'a tamma_decide::matrix::InheritedEnv,
    vars: HashMap<String, Vec<String>>,
    /// The folders before the last `cd` (`cd -` goes back there), or `None` when unknown.
    prev: Option<Vec<PathBuf>>,
    /// The folders `pushd` left (`popd` goes back to the last).
    stack: Vec<Vec<PathBuf>>,
    reach: Cell<WalkReach>,
    /// The first path refused, for the decision record (never put in it as written).
    hit: std::cell::RefCell<Option<PathBuf>>,
}

impl Walk<'_> {
    fn raise(&self, r: WalkReach) {
        self.reach.set(self.reach.get().max(r));
    }

    /// Refuses a path in Tamma's data, keeping the first one refused.
    fn refuse_at(&self, p: &Path) {
        self.hit.borrow_mut().get_or_insert_with(|| p.to_path_buf());
        self.raise(WalkReach::Refuse);
    }

    /// The command's folder is no longer known: a person decides (unless contained by a
    /// verified sandbox).
    fn go_lost(&mut self) {
        self.lost = true;
        self.raise(WalkReach::AskOpaque);
    }

    fn under(&self, p: &Path) -> bool {
        let folded = fold(p);
        let own_target = if self.windows { folded.as_path() } else { p };
        self.fence.roots.iter().any(|r| folded.starts_with(r))
            && !self.fence.own.iter().any(|o| own_target.starts_with(o))
    }

    fn holds(&self, p: &Path) -> bool {
        let p = fold(p);
        self.fence.roots.iter().any(|r| r.starts_with(&p))
    }

    /// A variable's values, or `None` when it is not known.
    fn var(&self, name: &str) -> Values {
        let name = name.to_ascii_lowercase();
        if let Some(v) = self.vars.get(&name) {
            return Some(v.clone());
        }
        let path = |p: &Path| p.to_string_lossy().into_owned();
        match name.as_str() {
            "home" | "userprofile" => Some(vec![path(self.fence.home?)]),
            "pwd" => (!self.lost && !self.cwds.is_empty())
                .then(|| self.cwds.iter().map(|c| path(c)).collect()),
            "tmpdir" | "tmp" | "temp" => Some(vec![path(self.fence.tmp?)]),
            _ => None,
        }
    }

    /// Puts in the variables of a word (`$x`, `${x}`, `%x%`, `~`).
    fn expand(&self, word: &str) -> Values {
        if word.contains(OPAQUE) {
            return None;
        }
        let mut outs = vec![String::new()];
        let chars: Vec<char> = word.chars().collect();
        let mut i = 0;
        if chars.first() == Some(&'~') && (chars.len() == 1 || chars[1] == '/') {
            outs = vec![self.fence.home?.to_string_lossy().into_owned()];
            i = 1;
        }
        while i < chars.len() {
            let c = chars[i];
            let quoted = c == QUOTED_DOLLAR;
            let var = if c == '$' || quoted {
                match chars.get(i + 1) {
                    Some('{') => {
                        let rest: String = chars[i + 2..].iter().collect();
                        let end = rest.find('}')?;
                        let name = &rest[..end];
                        if !is_name(name) {
                            return None;
                        }
                        i += end + 3;
                        Some(name.to_owned())
                    }
                    Some(&n) if n.is_ascii_alphabetic() || n == '_' => {
                        let name: String = chars[i + 1..]
                            .iter()
                            .take_while(|c| c.is_ascii_alphanumeric() || **c == '_')
                            .collect();
                        i += name.len() + 1;
                        Some(name)
                    }
                    // `$1`, `$@`, `$?` and the like: known only when it runs.
                    Some(&n) if n.is_ascii_digit() || "@*#?$!-".contains(n) => return None,
                    // A `$` that starts nothing (`grep x$`).
                    _ => {
                        for o in &mut outs {
                            o.push('$');
                        }
                        i += 1;
                        None
                    }
                }
            // cmd's `%NAME%`. A POSIX shell (Git Bash: `escapes`) leaves `%` as it is, so
            // `date +%Y-%m-%dT%H` names no variable there.
            } else if c == '%' && self.windows && !self.escapes {
                let rest: String = chars[i + 1..].iter().collect();
                match rest.find('%') {
                    Some(end) if is_name(&rest[..end]) => {
                        i += end + 2;
                        Some(rest[..end].to_owned())
                    }
                    _ => {
                        i += 1;
                        for o in &mut outs {
                            o.push('%');
                        }
                        None
                    }
                }
            } else {
                for o in &mut outs {
                    o.push(c);
                }
                i += 1;
                None
            };
            let Some(name) = var else { continue };
            let values = self.var(&name)?;
            let values: Vec<String> = if quoted {
                values
            } else {
                // Unquoted, a value with blanks splits into several words (by `IFS`, which
                // may be anything): not followed.
                if values.iter().any(|v| v.chars().any(char::is_whitespace)) {
                    return None;
                }
                values.iter().map(|v| unglob(v)).collect()
            };
            outs = outs
                .iter()
                .flat_map(|o| values.iter().map(move |v| format!("{o}{v}")))
                .collect();
            if outs.len() > MAX_CANDIDATES {
                return None;
            }
        }
        Some(outs)
    }

    fn set_var(&mut self, name: &str, value: &str) {
        let key = name.to_ascii_lowercase();
        if SHELL_STATE.contains(&key.as_str()) {
            self.raise(WalkReach::AskOpaque);
        }
        if key == "cdpath" && !value.is_empty() {
            self.cdpath = true;
        }
        match self.expand(value) {
            Some(v) => {
                self.vars.insert(key, v);
            }
            None => {
                self.vars.remove(&key);
            }
        }
        // An assigned path is checked where it is used; a plain one is checked here too.
        self.arg(value, Use::Assign, false);
    }

    /// On Windows, the absolute forms of a path: `c:/x`, Git Bash's `/c/x` as `c:/x`, and `/x`
    /// on each drive in play. Empty when it is relative;
    /// `None` for a form not understood (a share, a device, `c:x`).
    fn win_absolute(&self, fixed: &str) -> Option<Vec<String>> {
        if drive_path(fixed) {
            return Some(vec![fixed.to_owned()]);
        }
        let b = fixed.as_bytes();
        if (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':') || fixed.starts_with("//") {
            return None;
        }
        let Some(rest) = fixed.strip_prefix('/') else {
            return Some(Vec::new());
        };
        let mut drives: Vec<String> = self
            .fence
            .roots
            .iter()
            .chain(self.cwds.iter())
            .filter_map(|p| {
                let s = p.to_string_lossy().to_ascii_lowercase();
                drive_path(&s).then(|| s[..1].to_owned())
            })
            .collect();
        drives.sort();
        drives.dedup();
        let mut out: Vec<String> = drives.iter().map(|d| format!("{d}:/{rest}")).collect();
        // Git Bash: `/c/x` is `c:/x`.
        let r = rest.as_bytes();
        if !r.is_empty() && r[0].is_ascii_alphabetic() && (r.len() == 1 || r[1] == b'/') {
            out.push(format!("{}:/{}", &rest[..1], rest.get(2..).unwrap_or("")));
        }
        (!out.is_empty()).then_some(out)
    }

    /// Where a (variable-free) path text lands from each possible folder, with the wildcard
    /// part that follows its fixed folder. Raises [`WalkReach::Ask`] directly on MSYS `.`/`..`
    /// traversal (including for printed, assigned, and embedded paths) while still returning the
    /// drive targets so explicit state-root refusals apply.
    ///
    /// Returns `Err(WalkReach::Ask)` for explicit boundary forms (`/proc`, Windows
    /// device/share/drive-root climb, missing home) and `Err(WalkReach::AskOpaque)` when the
    /// command's folder is lost.
    fn places(&self, text: &str) -> Result<PathTargets, WalkReach> {
        // `\\?\c:\x` and `\\.\c:\x` are `c:/x`; any other such form is not read here.
        let text = match device_prefix(text) {
            Device::Drive(rest) if self.windows => rest,
            Device::Other if self.windows => return Err(WalkReach::Ask),
            _ => text,
        };
        let mut text = if text == "~" || text.starts_with("~/") {
            let home = self
                .fence
                .home
                .ok_or(WalkReach::Ask)?
                .to_string_lossy()
                .into_owned();
            format!("{home}{}", &text[1..])
        } else {
            text.to_owned()
        };
        if self.windows {
            match cygdrive(&unliteral(&text)) {
                Some(Some(drive)) => text = drive,
                Some(None) => return Err(WalkReach::Ask),
                None => {}
            }
            // MSYS's own tree reaches the drive mounts through `.` and `..`: a person decides
            // (regardless of print/assign/embed context), and the drive reading below still
            // refuses (`/users/x/.tamma/./tamma.db`).
            if msys_dots(&unliteral(&text)) {
                self.raise(WalkReach::Ask);
            }
        }
        // cmd and PowerShell expand a quoted wildcard too (`Get-Content 'c:\x\*'`).
        let quoted_wild = self.windows && !self.escapes;
        let wild_char = |c: char| {
            matches!(c, '*' | '?' | '[')
                || (quoted_wild && matches!(c, LIT_STAR | LIT_QUESTION | LIT_BRACKET))
        };
        let (fixed, wild) = match text.find(wild_char) {
            Some(at) => {
                let dir_end = text[..at].rfind('/').map_or(0, |s| s + 1);
                (&text[..dir_end], &text[dir_end..])
            }
            None => (text.as_str(), ""),
        };
        let wild: Vec<String> = wild
            .split('/')
            .filter(|s| !s.is_empty())
            .map(|s| {
                let s = if quoted_wild {
                    unliteral(s)
                } else {
                    s.to_owned()
                };
                s.to_ascii_lowercase()
            })
            .collect();
        let fixed = unliteral(fixed);
        let absolute = if self.windows {
            self.win_absolute(&fixed).ok_or(WalkReach::Ask)?
        } else if fixed.starts_with('/') {
            vec![fixed.clone()]
        } else {
            Vec::new()
        };
        let bases: Vec<PathBuf> = if !absolute.is_empty() {
            absolute.into_iter().map(PathBuf::from).collect()
        } else {
            if self.lost || self.cwds.is_empty() {
                return Err(WalkReach::AskOpaque);
            }
            self.cwds.iter().map(|c| c.join(&fixed)).collect()
        };
        // Through `/proc` (before `..` is folded away): where it lands is another process's.
        if bases
            .iter()
            .any(|b| passes_proc(b) || passes_proc(&b.join(wild.join("/"))))
        {
            return Err(WalkReach::Ask);
        }
        // On Windows, `..` up to a drive's root may go on into MSYS's own tree (`/c/..` is
        // `/`), from the path or from a folder `cd` reached (`cd /c && cat ../c/…`).
        if self.windows && bases.iter().any(|b| climbs_drive_root(b)) {
            return Err(WalkReach::Ask);
        }
        // Unfolded: `..` is resolved only after the links before it ([`Self::check`]).
        Ok(bases.into_iter().map(|b| (b, wild.clone())).collect())
    }

    /// True when a wildcard after `fixed` can name the state root or something in it.
    fn wild_reaches(&self, fixed: &Path, wild: &[String]) -> bool {
        if wild.is_empty() {
            return false;
        }
        if wild.iter().any(|w| w == "..") {
            return true;
        }
        let fixed_folded = fold(fixed);
        let own_target = if self.windows {
            fixed_folded.as_path()
        } else {
            fixed
        };
        self.fence.roots.iter().any(|r| {
            let Ok(rest) = r.strip_prefix(&fixed_folded) else {
                return false;
            };
            let names: Vec<String> = rest
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            if names.is_empty() {
                // The wildcard is inside the root itself.
                return !self.fence.own.iter().any(|o| own_target.starts_with(o));
            }
            for (seg, name) in wild.iter().zip(&names) {
                if seg.contains("**") {
                    return true;
                }
                if !glob_match(seg, name, self.windows) {
                    return false;
                }
            }
            true
        })
    }

    /// Refuses a path in the data (as written, or where its links lead), a wildcard that can
    /// match into it, or a walk from a folder that holds it.
    fn check(&mut self, path: &Path, wild: &[String], walker: bool) {
        // As written (`..` folded) and where its links lead (`..` taken after each link).
        let (real, odd) = landing_checked(path);
        if odd {
            self.raise(WalkReach::Ask);
        }
        let written = lexical(path);
        for p in [written.as_path(), real.as_path()] {
            if let Some(first) = wild.first() {
                // A wildcard at a root may match `/proc` or Git Bash's `/cygdrive` (and, on
                // Windows, a drive mount such as `/c`): not followed.
                let special = ["proc", "cygdrive"]
                    .iter()
                    .any(|n| glob_match(first, n, self.windows));
                if is_root(p) && (special || self.windows) {
                    self.raise(WalkReach::Ask);
                }
                // Windows matches a wildcard against short names too (`TAMMA~1` for
                // `.tamma`): any wildcard under a folder that holds the data is not followed.
                if self.windows && self.holds(p) {
                    self.raise(WalkReach::Ask);
                }
            }
            if self.under(p) || self.wild_reaches(p, wild) || (walker && self.holds(p)) {
                self.refuse_at(p);
            }
        }
    }

    /// Checks one argument (or redirect target) of a program.
    fn arg(&mut self, word: &str, usage: Use, walker: bool) {
        let asks = usage == Use::Open;
        let Some(values) = self.expand(word) else {
            if asks {
                self.raise(WalkReach::AskOpaque);
            }
            // Even when a word contains an unresolved variable or substitution (`$UNKNOWN`,
            // `$1`, `$(...)`), still inspect its literal path segments so explicit state-root
            // references (`Refuse`) and boundary ambiguities (`/proc`, Windows device/UNC,
            // MSYS `.`/`..` traversal -> `Ask`) are never masked by `AskOpaque`.
            self.check_arg_value(word, usage, false);
            return;
        };
        for value in values {
            self.check_arg_value(&value, usage, walker);
        }
    }

    fn check_arg_value(&mut self, value: &str, usage: Use, walker: bool) {
        let asks = usage == Use::Open;
        let mut texts = vec![value.to_owned()];
        // `--flag=path`, `NAME=a:b`: the parts after `=` and between `:`.
        if let Some((_, after)) = value.split_once('=') {
            texts.push(after.to_owned());
            let parts: Vec<&str> = after.split(':').collect();
            for (k, p) in parts.iter().enumerate() {
                texts.push((*p).to_owned());
                if p.len() == 1 && parts.get(k + 1).is_some_and(|n| n.starts_with('/')) {
                    texts.push(format!("{p}:{}", parts[k + 1]));
                }
            }
        }
        for text in texts.iter().filter(|t| !t.is_empty()) {
            let absolute =
                text.starts_with('/') || drive_path(text) || text == "~" || text.starts_with("~/");
            // Printing a path opens nothing: only an absolute one under the root counts,
            // as it always did, and a wildcard the shell expands into it.
            if usage == Use::Print && !absolute && !text.contains(['*', '?', '[']) {
                continue;
            }
            let targets = match self.places(text) {
                Ok(res) => res,
                Err(miss) => {
                    if asks {
                        self.raise(miss);
                    }
                    continue;
                }
            };
            for (path, wild) in targets {
                self.check(&path, &wild, walker && usage != Use::Print);
            }
        }
        // Paths written inside the word: code, a `-c` value, `--x=a,b`.
        if usage != Use::Print {
            let whole = unliteral(value);
            for token in path_tokens(value) {
                if token == whole {
                    continue;
                }
                match self.places(&token) {
                    Ok(targets) => {
                        for (path, wild) in targets {
                            self.check(&path, &wild, false);
                        }
                    }
                    Err(WalkReach::Ask) => self.raise(WalkReach::Ask),
                    Err(_) => {}
                }
            }
        }
    }

    /// The words of a command this reading does not follow: a person decides (unless contained
    /// by a verified sandbox), and any explicit path in them is still checked for refusal.
    fn unfollowed(&mut self, args: &[String]) {
        self.raise(WalkReach::AskOpaque);
        for a in args {
            self.arg(a, Use::Open, false);
        }
    }

    /// `cd`, `pushd` and PowerShell's `Set-Location` and `Push-Location`. Only the plain forms
    /// are followed: one folder, after `-L`, `-P`, `-e` or `--` (and, on Windows, cmd's `/d`
    /// or PowerShell's `-Path` and `-LiteralPath`). Anything else loses the folder, and its
    /// words are still checked.
    fn change_dir(&mut self, program: &str, args: &[String]) {
        let push = matches!(program, "pushd" | "push-location");
        let mut targets: Vec<&String> = Vec::new();
        let mut odd = false;
        let mut ended = false;
        let mut i = 0;
        while i < args.len() {
            let a = &args[i];
            let lower = a.to_ascii_lowercase();
            if ended {
                targets.push(a);
            } else if a == "--" {
                ended = true;
            } else if matches!(a.as_str(), "-L" | "-P" | "-e")
                || (self.windows && !self.escapes && lower == "/d")
            {
                // A flag that keeps the folder as named.
            } else if self.windows && matches!(lower.as_str(), "-path" | "-literalpath") {
                match args.get(i + 1) {
                    Some(v) => targets.push(v),
                    None => odd = true,
                }
                i += 1;
            } else if a == "-" && !push {
                targets.push(a);
            } else if a.starts_with(['-', '+']) {
                // Another flag, `-Path:x`, or a place in the folder stack (`pushd +1`).
                odd = true;
            } else {
                targets.push(a);
            }
            i += 1;
        }
        if odd || targets.len() > 1 {
            // Checked from the folders before it, then lost.
            for a in args {
                self.arg(a, Use::Open, false);
            }
            self.go_lost();
            return;
        }
        let before = self.cwds.clone();
        match targets.first() {
            // A bare `pushd` swaps the top two folders of a stack Tamma doesn't see.
            None if push => self.go_lost(),
            None => match self.fence.home {
                Some(h) => self.cwds.push(h.to_path_buf()),
                None => self.go_lost(),
            },
            Some(t) if t.as_str() == "-" => match self.prev.clone() {
                Some(prev) => self.add_cwds(prev),
                None => self.go_lost(),
            },
            Some(t) => self.enter(t),
        }
        if push {
            self.stack.push(before.clone());
        }
        self.prev = Some(before);
    }

    /// `popd` and `Pop-Location`: back to the folder the last `pushd` left.
    fn pop_dir(&mut self, args: &[String]) {
        if !args.is_empty() {
            for a in args {
                self.arg(a, Use::Open, false);
            }
            self.go_lost();
            return;
        }
        let before = self.cwds.clone();
        match self.stack.pop() {
            Some(back) => self.add_cwds(back),
            None => self.go_lost(),
        }
        self.prev = Some(before);
    }

    fn add_cwds(&mut self, folders: Vec<PathBuf>) {
        for f in folders {
            if !self.cwds.contains(&f) {
                self.cwds.push(f);
            }
        }
    }

    /// A `cd` to one folder word: each place it can be is checked and added.
    fn enter(&mut self, target: &str) {
        let Some(values) = self.expand(target) else {
            self.check_arg_value(target, Use::Open, false);
            self.go_lost();
            return;
        };
        // `CDPATH` may send any name that is not absolute or `.`-led (`.tamma` too) anywhere.
        if self.cdpath && values.iter().any(|v| cdpath_applies(&unliteral(v))) {
            self.go_lost();
        }
        // On Windows, `/` and `/tmp` are MSYS's own folders: what is relative to them (`c/…`,
        // `../c/…`) can't be told from here.
        if self.windows && values.iter().any(|v| msys_folder(&unliteral(v))) {
            self.go_lost();
        }
        for v in &values {
            // A value Tamma can't place loses the folder; the others are still checked.
            let places = match self.places(v) {
                Ok(targets) => targets,
                Err(miss) => {
                    self.raise(miss);
                    self.go_lost();
                    continue;
                }
            };
            for (p, wild) in places {
                self.check(&p, &wild, false);
                if !wild.is_empty() {
                    self.go_lost();
                    continue;
                }
                // Links first, then `..`: `cd link/..` is the link target's parent.
                let real = landing(&p);
                let p = lexical(&p);
                if real != p {
                    self.cwds.push(real);
                }
                self.cwds.push(p);
            }
        }
    }

    /// True when `cp` may make links (`-s`, `-l`, `--sym`, a flag from a variable Tamma can't
    /// read).
    fn copies_links(&self, args: &[String]) -> bool {
        args.iter().any(|a| match self.expand(a) {
            None => true,
            Some(values) => values.iter().any(|v| {
                let v = unliteral(v);
                if let Some(long) = v.strip_prefix("--") {
                    // GNU takes any unambiguous start of a long option.
                    (!long.is_empty() && "link".starts_with(long))
                        || (long.len() >= 2 && "symbolic-link".starts_with(long))
                } else {
                    v.starts_with('-') && v.contains(['l', 's'])
                }
            }),
        })
    }

    /// True when PowerShell's `New-Item` may make a link: its `-ItemType` (or `-Type`) names
    /// one, or Tamma can't read it.
    fn makes_link(&self, args: &[String]) -> bool {
        args.iter().enumerate().any(|(i, a)| {
            let lower = a.to_ascii_lowercase();
            let Some(param) = lower.strip_prefix('-') else {
                return false;
            };
            let (name, inline) = match param.split_once(':') {
                Some((n, v)) => (n, Some(v.to_owned())),
                None => (param, None),
            };
            if name.is_empty() || !("itemtype".starts_with(name) || "type".starts_with(name)) {
                return false;
            }
            let Some(value) = inline.or_else(|| args.get(i + 1).cloned()) else {
                return true;
            };
            match self.expand(&value) {
                None => true,
                Some(values) => values.iter().any(|v| {
                    let v = unliteral(v).to_ascii_lowercase();
                    v.contains("link") || v.contains("junction")
                }),
            }
        })
    }

    /// Handles `read` (optionally with a command-scoped `IFS=...` prefix directly on `read`):
    /// validates safe options (`-r`, `-s`, `-t <decimal>`, `-n`/`-N <int>`, `-d <delim>` — never
    /// shell-specific `-p`/`-k`/`-a` or arbitrary `matheval` text on `-t`) and shell-aware local
    /// target variable names (via `tamma_decide::matrix::is_safe_local_var_name`), and unbinds
    /// every target variable from `self.vars` so later commands that open a file via `$var` still
    /// fail closed (`Reach::Ask`) while pure print-only loop bodies
    /// (`while IFS=: read f l; do echo "$f:$l"; done`) stay `Reach::Clear`.
    fn handle_read(&mut self, ifs_assigns: &[(&str, &str)], args: &[String]) {
        for &(_, val) in ifs_assigns {
            if self.expand(val).is_none() {
                return self.unfollowed(args);
            }
            self.arg(val, Use::Assign, false);
        }
        let mut i = 0;
        let mut vars: Vec<String> = Vec::new();
        while let Some(a) = args.get(i) {
            let plain = unliteral(a);
            if vars.is_empty() && plain.starts_with('-') {
                let Some(short) = plain.strip_prefix('-') else {
                    return self.unfollowed(args);
                };
                if short.is_empty() || short.starts_with('-') {
                    return self.unfollowed(args);
                }
                if short.chars().all(|c| matches!(c, 'r' | 's')) {
                    if self.expand(a).is_none() {
                        return self.unfollowed(args);
                    }
                    i += 1;
                    continue;
                }
                if matches!(short, "t" | "n" | "N" | "d") {
                    let Some(val) = args.get(i + 1) else {
                        return self.unfollowed(args);
                    };
                    let Some(expanded) = self.expand(val) else {
                        return self.unfollowed(args);
                    };
                    let ok = !expanded.is_empty()
                        && expanded.iter().all(|v| {
                            let uv = unliteral(v);
                            match short {
                                "t" => tamma_decide::matrix::is_non_neg_decimal(&uv),
                                "n" | "N" => tamma_decide::matrix::is_non_neg_int(&uv),
                                "d" => !uv.is_empty(),
                                _ => false,
                            }
                        });
                    if !ok {
                        return self.unfollowed(args);
                    }
                    self.arg(val, Use::Print, false);
                    i += 2;
                    continue;
                }
                if let Some((opt, rest)) = short
                    .chars()
                    .next()
                    .filter(|c| matches!(c, 't' | 'n' | 'N' | 'd'))
                    .map(|c| (c, &short[c.len_utf8()..]))
                {
                    let Some(expanded) = self.expand(a) else {
                        return self.unfollowed(args);
                    };
                    let ok = !rest.is_empty()
                        && !expanded.is_empty()
                        && expanded.iter().all(|v| {
                            let uv = unliteral(v);
                            let Some(val) = uv.strip_prefix('-').and_then(|s| s.strip_prefix(opt))
                            else {
                                return false;
                            };
                            match opt {
                                't' => tamma_decide::matrix::is_non_neg_decimal(val),
                                'n' | 'N' => tamma_decide::matrix::is_non_neg_int(val),
                                'd' => !val.is_empty(),
                                _ => false,
                            }
                        });
                    if !ok {
                        return self.unfollowed(args);
                    }
                    self.arg(a, Use::Print, false);
                    i += 1;
                    continue;
                }
                return self.unfollowed(args);
            }
            let Some(expanded) = self.expand(a) else {
                return self.unfollowed(args);
            };
            if expanded.len() != 1 || unliteral(&expanded[0]) != plain {
                return self.unfollowed(args);
            }
            if !tamma_decide::matrix::is_safe_local_var_name(&plain, self.env) {
                return self.unfollowed(args);
            }
            vars.push(plain.to_ascii_lowercase());
            i += 1;
        }
        if vars.is_empty() {
            self.vars.remove("reply");
        } else {
            for key in vars {
                self.vars.remove(&key);
            }
        }
    }

    fn command(&mut self, s: &Simple) {
        // Redirect targets are always opened.
        for (kind, target) in &s.redirects {
            match kind {
                Redirect::Here => self.raise(WalkReach::AskOpaque),
                Redirect::Fd if target == "-" || target.chars().all(|c| c.is_ascii_digit()) => {}
                _ => self.arg(target, Use::Open, false),
            }
        }
        let mut words: &[String] = &s.words;
        // Strip leading shell grammar keywords (`while`, `if`, `then`, `do`, ...) before leading
        // command-scoped assignments so `while IFS=: read f l` sees `IFS=:` on `read`.
        while let Some((first, rest)) = words.split_first() {
            let lower = first.to_ascii_lowercase();
            if matches!(
                base_name(&lower),
                "if" | "then"
                    | "else"
                    | "elif"
                    | "do"
                    | "while"
                    | "until"
                    | "!"
                    | "done"
                    | "fi"
                    | "esac"
            ) {
                words = rest;
            } else {
                break;
            }
        }
        // Collect leading assignments. A command-scoped `IFS=...` prefix directly on the `read`
        // builtin does not mutate the shell's `IFS` for later commands and is handled by
        // `handle_read`; all other assignments go through `set_var` as before.
        let mut leading_assigns: Vec<(&str, &str)> = Vec::new();
        while let Some((first, rest)) = words.split_first() {
            if let Some((name, value)) = assignment(first) {
                leading_assigns.push((name, value));
            } else if odd_assignment(first) {
                self.unfollowed(std::slice::from_ref(first));
            } else {
                break;
            }
            words = rest;
        }
        let is_direct_read = words
            .first()
            .is_some_and(|w| unliteral(w) == "read" && !w.contains('/'));
        if is_direct_read
            && !leading_assigns.is_empty()
            && leading_assigns
                .iter()
                .all(|(n, _)| n.eq_ignore_ascii_case("ifs"))
        {
            return self.handle_read(&leading_assigns, &words[1..]);
        }
        for (name, value) in leading_assigns {
            self.set_var(name, value);
        }
        // Keywords and wrappers in front of the program.
        loop {
            let Some((first, rest)) = words.split_first() else {
                return;
            };
            let lower = first.to_ascii_lowercase();
            match base_name(&lower) {
                "if" | "then" | "else" | "elif" | "do" | "while" | "until" | "!" | "done"
                | "fi" | "esac" => words = rest,
                // The `time` keyword takes `-p` alone; `/usr/bin/time -o FILE` (or `-a`,
                // `--output`, `-f`) writes or reads more than the program: not followed.
                "time" => match rest.first() {
                    Some(f) if f == "-p" || f == "--" => words = &rest[1..],
                    Some(f) if f.starts_with('-') => return self.unfollowed(rest),
                    _ => words = rest,
                },
                "export" | "local" | "readonly" => {
                    // `export X=~/.tamma`: assignments.
                    for w in rest {
                        if let Some((name, value)) = assignment(w) {
                            self.set_var(name, value);
                        } else if w.starts_with('-') || odd_assignment(w) {
                            self.unfollowed(std::slice::from_ref(w));
                        }
                    }
                    return;
                }
                w if WRAPPERS.contains(&w) => match rest.first() {
                    // `command -v x` only prints where `x` is.
                    Some(f) if w == "command" && matches!(f.as_str(), "-v" | "-V") => return,
                    Some(f) if f.starts_with('-') => return self.unfollowed(rest),
                    _ => words = rest,
                },
                "env" => {
                    words = rest;
                    while let Some((f, r)) = words.split_first() {
                        if f.starts_with('-') {
                            return self.unfollowed(words);
                        }
                        let Some((name, value)) = assignment(f) else {
                            break;
                        };
                        self.set_var(name, value);
                        words = r;
                    }
                }
                "timeout" => {
                    words = rest;
                    match words.split_first() {
                        Some((f, r)) if duration(f) => words = r,
                        _ => return self.unfollowed(words),
                    }
                }
                // A multi-call program: only a plain shell in it is read (as any shell).
                w @ ("busybox" | "coreutils") => match rest.first() {
                    Some(f)
                        if w == "busybox"
                            && SHELLS.contains(&base_name(&f.to_ascii_lowercase())) =>
                    {
                        words = rest;
                    }
                    _ => return self.unfollowed(rest),
                },
                _ => break,
            }
        }
        let Some((program, args)) = words.split_first() else {
            return;
        };
        let named = self
            .expand(program)
            .filter(|v| v.len() == 1)
            .and_then(|v| v.into_iter().next());
        let Some(program) = named else {
            // A program Tamma cannot name: what it opens is unknown; still scan its literal
            // path so `/proc/$X` or Windows UNC/device paths raise concrete `Ask`.
            self.arg(program, Use::Open, false);
            return self.unfollowed(args);
        };
        let program = base_name(&unliteral(&program).to_ascii_lowercase()).to_owned();
        let program = program.trim_end_matches(".exe").to_owned();
        match program.as_str() {
            "for" => {
                // `for f in a b c`: f takes each word's values.
                if let [var, kw, values @ ..] = args {
                    let key = var.to_ascii_lowercase();
                    if kw == "in" && is_name(&key) {
                        if SHELL_STATE.contains(&key.as_str()) {
                            self.raise(WalkReach::AskOpaque);
                        }
                        let mut all = Vec::new();
                        let mut known = true;
                        for v in values {
                            match self.expand(v) {
                                Some(v) => all.extend(v),
                                None => known = false,
                            }
                        }
                        if known && all.len() <= MAX_CANDIDATES {
                            self.vars.insert(key, all);
                        } else {
                            self.vars.remove(&key);
                        }
                        for v in values {
                            self.arg(v, Use::Assign, false);
                        }
                        return;
                    }
                }
                return self.unfollowed(args);
            }
            "cd" | "chdir" | "set-location" | "sl" | "pushd" | "push-location" => {
                return self.change_dir(&program, args);
            }
            "popd" | "pop-location" => return self.pop_dir(args),
            // A link made here may be followed by a later path in the same command before
            // anything can check it: not followed.
            "ln" | "link" | "mklink" | "junction" => return self.unfollowed(args),
            "cp" | "gcp" if self.copies_links(args) => return self.unfollowed(args),
            "new-item" | "ni" if self.makes_link(args) => return self.unfollowed(args),
            "unset" => {
                for a in args {
                    let key = a.to_ascii_lowercase();
                    if a.starts_with('-') || SHELL_STATE.contains(&key.as_str()) {
                        self.raise(WalkReach::AskOpaque);
                    }
                    self.vars.remove(&key);
                }
                return;
            }
            "printf" if args.iter().any(|a| a.starts_with("-v")) => {
                return self.unfollowed(args);
            }
            "read" => return self.handle_read(&[], args),
            p if UNFOLLOWED.contains(&p) => return self.unfollowed(args),
            // A shell runs a script file like any program, or text not followed here.
            p if SHELLS.contains(&p) && args.first().is_none_or(|a| a.starts_with(['-', '+'])) => {
                return self.unfollowed(args);
            }
            p if inline_code(p, args) == Some(true) || runs_more(p, args) => {
                return self.unfollowed(args);
            }
            _ => {}
        }
        let printer = PRINTERS.contains(&program.as_str());
        let walker =
            !printer && (WALKERS.contains(&program.as_str()) || recursive_flags(&program, args));
        let usage = if printer { Use::Print } else { Use::Open };
        for a in args {
            self.arg(a, usage, walker);
        }
        // A walk with no folder starts where the command is.
        let walks_here = match program.as_str() {
            "rg" | "ag" | "ack" | "fd" | "find" | "tree" | "du" => true,
            "grep" | "egrep" | "fgrep" | "zgrep" | "ls" | "dir" | "get-childitem" | "gci" => walker,
            _ => false,
        };
        // A listing of a folder Tamma lost track of.
        let lists = matches!(program.as_str(), "ls" | "dir" | "get-childitem" | "gci");
        if lists && self.lost && args.iter().all(|a| a.starts_with('-')) {
            self.raise(WalkReach::AskOpaque);
        }
        if walks_here && search_paths(&program, args).is_none() {
            if self.lost || self.cwds.is_empty() {
                self.raise(WalkReach::AskOpaque);
            }
            for c in self.cwds.clone() {
                if self.under(&c) {
                    self.refuse_at(&c);
                } else if self.holds(&c) {
                    self.raise(WalkReach::Ask);
                }
            }
        }
    }

    fn run(&mut self, command: &str) {
        let mut text = command.to_owned();
        if self.windows {
            for (from, to) in [
                ("${env:userprofile}", "$userprofile"),
                ("$env:userprofile", "$userprofile"),
                ("$env:home", "$home"),
                ("${env:temp}", "$temp"),
                ("$env:temp", "$temp"),
                ("${env:tmp}", "$tmp"),
                ("$env:tmp", "$tmp"),
            ] {
                text = replace_ci(&text, from, to);
            }
            if !self.escapes {
                text = text.replace('\\', "/");
            }
        }
        let (mut tokens, odd) = lex(&text, self.escapes);
        self.raise(odd);
        // Git Bash: a `\` left after quotes and escapes is a Windows path separator.
        if self.windows && self.escapes {
            for t in &mut tokens {
                if let Tok::Word(w) = t {
                    *w = w.replace('\\', "/");
                }
            }
        }
        for s in simple_commands(tokens) {
            self.command(&s);
        }
    }
}

/// True when `CDPATH` may apply to a `cd` folder: not absolute, and not `.`, `..`, `./…` or
/// `../…`.
fn cdpath_applies(v: &str) -> bool {
    !(v.starts_with('/')
        || drive_path(v)
        || v == "~"
        || v.starts_with("~/")
        || matches!(v, "." | "..")
        || v.starts_with("./")
        || v.starts_with("../"))
}

/// A `timeout` duration: digits, an optional fraction, and an optional unit (`5`, `1.5m`).
fn duration(word: &str) -> bool {
    let w = word.strip_suffix(['s', 'm', 'h', 'd']).unwrap_or(word);
    let mut parts = w.splitn(2, '.');
    let whole = parts.next().unwrap_or("");
    let frac = parts.next().unwrap_or("");
    !whole.is_empty()
        && whole.bytes().all(|b| b.is_ascii_digit())
        && frac.bytes().all(|b| b.is_ascii_digit())
}

/// `text` with every `from` (any case, ASCII) replaced by `to`.
fn replace_ci(text: &str, from: &str, to: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let mut out = String::new();
    let mut at = 0;
    while let Some(k) = lower[at..].find(from) {
        out.push_str(&text[at..at + k]);
        out.push_str(to);
        at += k + from.len();
    }
    out.push_str(&text[at..]);
    out
}

#[cfg(test)]
/// What `command`, run in `cwd`, does with Tamma's data (see the module docs).
///
/// When `sandbox_verified` is `false`, any opaque or unfollowed shell construct returns
/// [`Reach::Ask`] (fail-closed). When `sandbox_verified` is `true`, the OS kernel sandbox (#316)
/// enforces the state-root fence for opaque/inline code so [`WalkReach::AskOpaque`] resolves to
/// [`Reach::Clear`] (deferring to the matcher), while explicit state-root hits ([`Reach::Refuse`])
/// and explicit boundary ambiguities (`WalkReach::Ask`, such as `/proc`, `..` after a symlink,
/// `~user`, or recursive walks from a folder holding the state root) remain blocked.
///
/// On Windows, `bash` says the command runs in a POSIX shell (Git Bash, for a `Bash`, `sh` or
/// `zsh` tool), where `\` escapes; it is then read both ways, with `\` as an escape and as a
/// separator, and the stricter answer counts. Any other shell there is read literally, and a
/// refusal from the POSIX reading still counts.
pub(crate) fn reach_for(
    command: &str,
    cwd: Option<&Path>,
    fence: &Fence<'_>,
    windows: bool,
    bash: bool,
    sandbox_verified: bool,
    env: &tamma_decide::matrix::InheritedEnv,
) -> Reach {
    reach_with_hit(command, cwd, fence, windows, bash, sandbox_verified, env).0
}

/// [`reach_for`], with the first path a POSIX reading refused (for the decision record).
pub(crate) fn reach_with_hit(
    command: &str,
    cwd: Option<&Path>,
    fence: &Fence<'_>,
    windows: bool,
    bash: bool,
    sandbox_verified: bool,
    env: &tamma_decide::matrix::InheritedEnv,
) -> (Reach, Option<PathBuf>) {
    let hit = std::cell::RefCell::new(None);
    let read_text = |text: &str, escapes: bool| {
        let mut walk = Walk {
            fence,
            windows,
            escapes,
            cwds: cwd.map(Path::to_path_buf).into_iter().collect(),
            lost: false,
            cdpath: env.var_os("CDPATH").is_some_and(|v| !v.is_empty()),
            env,
            vars: HashMap::new(),
            prev: None,
            stack: Vec::new(),
            reach: Cell::new(WalkReach::Clear),
            hit: std::cell::RefCell::new(None),
        };
        walk.run(text);
        if let Some(p) = walk.hit.take() {
            hit.borrow_mut().get_or_insert(p);
        }
        walk.reach.get()
    };
    let read = |escapes: bool| read_text(command, escapes);
    let reach = if !windows {
        to_reach(read(true), sandbox_verified)
    } else if bash {
        // Git Bash's own reading, and the one where every `\\` it would drop is a separator
        // (`C:\x` read as `C:\x`, not `C:x`). Quoted text and escapes such as `\"` and `\$`
        // inside double quotes mean what Git Bash makes of them in both.
        let literal = tamma_core::win_path::literal_backslash_reading(command)
            .map_or(WalkReach::Clear, |t| read_text(&t, true));
        to_reach(read(true).max(literal), sandbox_verified)
    } else {
        // cmd, PowerShell or a shell Tamma can't name: their own reading, and what a POSIX
        // reading refuses too (a tool may run Git Bash under another name).
        let literal = read(false);
        if read(true) == WalkReach::Refuse {
            Reach::Refuse
        } else {
            to_reach(literal, sandbox_verified)
        }
    };
    (reach, hit.into_inner())
}

/// Unsandboxed [`reach_for`] (fail-closed on all opaque constructs).
#[cfg(test)]
pub(crate) fn reach(
    command: &str,
    cwd: Option<&Path>,
    fence: &Fence<'_>,
    windows: bool,
    bash: bool,
) -> Reach {
    reach_for(
        command,
        cwd,
        fence,
        windows,
        bash,
        false,
        &tamma_decide::matrix::InheritedEnv::default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `?` takes one character, `*` any run, and a trailing `*` may match nothing; no
    /// pattern makes the match try every split of the name.
    #[test]
    fn a_wildcard_segment_matches_as_a_glob() {
        assert!(glob_match("secrets.?ml", "secrets.yml", true));
        assert!(glob_match("secrets.yml*", "secrets.yml", true));
        assert!(!glob_match("secrets.yml*x", "secrets.yml", true));
        assert!(!glob_match(
            &format!("c{}q", "*".repeat(40)),
            "credentials.json",
            true
        ));
    }

    const WT: &str = "/home/u/.tamma/worktrees/r1";
    const PROJECT: &str = "/home/u/code/p";

    fn check(command: &str, cwd: &str) -> Reach {
        let roots = vec![PathBuf::from("/home/u/.tamma")];
        let own = vec![
            PathBuf::from(WT),
            PathBuf::from("/home/u/.tamma/workflows/runs/r1/evidence"),
        ];
        let home = PathBuf::from("/home/u");
        let tmp = PathBuf::from("/tmp/run-1");
        let fence = Fence {
            roots: &roots,
            own: &own,
            home: Some(&home),
            tmp: Some(&tmp),
        };
        reach(command, Some(Path::new(cwd)), &fence, false, false)
    }

    #[test]
    fn paths_a_program_opens_in_tammas_data_are_refused() {
        for (cmd, cwd) in [
            ("cat ~/.tamma/tamma.db", PROJECT),
            ("cat $HOME/.tamma/tamma.db", PROJECT),
            ("cat \"${HOME}\"/.tamma/tamma.db", PROJECT),
            ("cat \"$HOME/.tamma/tamma.db\"", PROJECT),
            ("cat ~/'.tamma'/tamma.db", PROJECT),
            ("cat ~/.ta\\mma/tamma.db", PROJECT),
            ("cat ../../tamma.db", WT),
            ("cat $PWD/../../tamma.db", WT),
            ("cd .. && cat ../tamma.db", WT),
            ("cd ~/.tamma && cat tamma.db", PROJECT),
            ("ls ~/.tam*/workflows", PROJECT),
            ("cat ~/.*/tamma.db", PROJECT),
            ("cat /home/*/.tamma/tamma.db", PROJECT),
            ("echo x > ~/.tamma/environments.json", PROJECT),
            ("sort < ../../tamma.db", WT),
            ("a=~/.tamma; cat $a/tamma.db", PROJECT),
            ("for f in ../../tamma.db; do cat \"$f\"; done", WT),
            ("bash -c 'cat ~/.tamma/tamma.db'", PROJECT),
            ("eval 'cat ../../tamma.db'", WT),
            (
                "node -e \"require('fs').readFileSync('../../tamma.db')\"",
                WT,
            ),
            ("dd if=../../tamma.db", WT),
            ("git -C ../.. log", WT),
            ("cp src/x ../r2/x", WT),
            ("grep -r secret ~", PROJECT),
            ("grep -rn secret /home", PROJECT),
            ("grep --directories=recurse x ~", PROJECT),
            ("rg secret ~", PROJECT),
            ("find ~ -name '*.sqlite'", PROJECT),
            ("du -sh ~", PROJECT),
            ("cd ~ && grep -r x .", PROJECT),
            ("cargo build --manifest-path=../r2/cargo.toml", WT),
            ("ls ~/.tamma", PROJECT),
            ("echo /home/u/.tamma/tamma.db", PROJECT),
        ] {
            assert_eq!(check(cmd, cwd), Reach::Refuse, "{cmd}");
        }
    }

    #[test]
    fn plain_commands_that_name_no_data_keep_the_usual_rules() {
        for (cmd, cwd) in [
            ("echo $HOME", PROJECT),
            ("echo ~", PROJECT),
            ("printf '%s\\n' \"$HOME\"", PROJECT),
            ("cd ~ && ls", PROJECT),
            ("ls ~", PROJECT),
            ("ls /", PROJECT),
            ("cat ~/notes.txt", PROJECT),
            ("ls ~/*.txt", PROJECT),
            ("echo ../../x", WT),
            ("cat src/lib.rs && git diff --stat", WT),
            ("grep -rn foo src", WT),
            ("grep 'x$' src/a.rs", WT),
            ("rg foo", WT),
            ("find . -name '*.rs'", WT),
            ("for f in src/*.js; do echo \"== $f\"; cat \"$f\"; done", WT),
            ("npm test > /tmp/out.txt 2>&1; tail -5 /tmp/out.txt", WT),
            (
                "cat /home/u/.tamma/workflows/runs/r1/evidence/checks/a.txt",
                WT,
            ),
            ("npm test 2>&1 | tail -3; echo \"exit $?\"", WT),
            ("export PATH=$HOME/.cargo/bin:$PATH && cargo test", WT),
            ("cargo test", WT),
            ("timeout 60 cargo test", WT),
            ("npm run build", WT),
            ("python -m pytest -q", WT),
            ("node build.js", WT),
            ("bash scripts/check.sh", WT),
            ("command -v cargo", WT),
            ("git commit -m \"fix: x\"", WT),
            ("msg=\"fix bug\"; git commit -m \"$msg\"", WT),
            ("sed -n '1,10p' src/lib.rs", WT),
            ("sed -i 's/a/b/g' src/x.rs", WT),
            ("awk -F: '{print $1}' src/a.txt", WT),
            ("cat \"$PWD/src/app.js\"", WT),
            ("cat \"$TMPDIR/out.txt\"", WT),
            ("npm test > \"$TMPDIR/log\" 2>&1", WT),
        ] {
            assert_eq!(check(cmd, cwd), Reach::Clear, "{cmd}");
        }
    }

    #[test]
    fn what_this_reading_does_not_follow_asks() {
        for (cmd, cwd) in [
            ("a=/home; cat $a$b", PROJECT),
            ("cat $SOME_FILE", PROJECT),
            ("cargo test $FILTER", WT),
            ("cat $(cat list.txt)", PROJECT),
            ("cat `cat list.txt`", PROJECT),
            ("git ls-files | xargs cat", WT),
            ("rg secret", "/home/u"),
            ("grep -r secret", "/home/u"),
            ("cd ~ && rg secret", PROJECT),
            ("cd \"$X\" && cat a.txt", PROJECT),
            ("while read f; do cat \"$f\"; done < list.txt", PROJECT),
            ("sh -c \"$CMD\"", PROJECT),
            (
                "cat > test/x.js <<'EOF'\nconst p = 1;\nEOF\nnode --test",
                WT,
            ),
            ("python3 -c 'print(1)'", WT),
            ("perl -ne 'print' src/a.txt", WT),
            ("awk 'BEGIN { system(\"id\") }'", WT),
            ("sed 's/.*/id/e' src/a.txt", WT),
            ("rg --pre ./x foo", WT),
            ("echo hi | sh", WT),
            ("git commit -m \"$(cat msg.txt)\"", WT),
        ] {
            assert_eq!(check(cmd, cwd), Reach::Ask, "{cmd}");
        }
        // A resolvable part into the data folder is refused even next to an unknown one.
        assert_eq!(check("cat $X ~/.tamma/tamma.db", PROJECT), Reach::Refuse);
        // Variables Tamma can follow are resolved, not asked about.
        assert_eq!(check("a=/home; b=/u/x; cat $a$b", PROJECT), Reach::Clear);
        assert_eq!(
            check("a=/home; b=/u/.tamma; cat $a$b/tamma.db", PROJECT),
            Reach::Refuse
        );
    }

    /// Escapes found in review: each is refused or asks, never passes.
    #[test]
    fn constructs_not_followed_never_pass() {
        for cmd in [
            "echo \"$(cat ../../tamma.db)\"",
            "a=\"$(cat ../../tamma.db)\"",
            "echo \"`cat ../../tamma.db`\"",
            "echo $'\\'' ; cat ../../tamma.db ; echo $'\\''",
            "cat $'\\x2e\\x2e/\\x2e\\x2e/tamma.db'",
            "cat <<EOF\n$(cat ../../tamma.db)\nEOF",
            "sh <<'EOF'\ncat ../../tamma.db\nEOF",
            "bash <<< 'cat ../../tamma.db'",
            "cat <<EOF\r\nhi\r\nEOF\r\ncat ../../tamma.db",
            "cat ~/{.tamma,x}/tamma.db",
            "cat /home/{u/.tamma,x}/tamma.db",
            "cat {../..,x}/tamma.db",
            "cat ~u/.tamma/tamma.db",
            "cat ~-/.tamma/tamma.db",
            "cd ~u/.tamma && cat tamma.db",
            "shopt -s dotglob; cat ~/*/tamma.db",
            "c=\"cat ../../tamma.db\"; $c",
            "f=\"x ../../tamma.db\"; cat $f",
            "IFS=_; cmd=cat_../../tamma.db; $cmd",
            "a=/home/u; a+=/.tamma; cat \"$a/tamma.db\"",
            "f=ok; while read f; do cat \"$f\"; done < list.txt",
            "a=/tmp; printf -v a '%s/%s' /home/u .tamma; cat \"$a/tamma.db\"",
            "a=/tmp; unset a; cat \"$a/tamma.db\"",
            "CDPATH=/home/u cd .tamma && cat tamma.db",
            "HOME=/home/u/.tamma; cat ~/tamma.db",
            "bash -c -- 'cat ../../tamma.db'",
            "bash -ec 'cat ../../tamma.db'",
            "shopt -s expand_aliases; alias e='cat ../../tamma.db'; e",
            "source <(echo 'cat ../../tamma.db')",
            "bash -c 'cat \"$1\"' _ ../../tamma.db",
            "echo ../../tamma.db | xargs -n 1 cat",
            "git ls-files | xargs -I {} cat {}",
            "nice -n 10 cat $SOME_FILE",
            "stdbuf -oL cat $SOME_FILE",
            "command -p cat $SOME_FILE",
            "env -C ~ grep -r secret .",
            "env -S 'cat ../../tamma.db'",
            "dd if=$(echo ../../tamma.db)",
            "zcat $SOME_FILE",
            "echo() { dd if=\"$1\"; }; echo ../../tamma.db",
            "find . -name x -exec cat {} +",
        ] {
            assert!(check(cmd, WT) >= Reach::Ask, "{cmd}");
        }
    }

    #[test]
    fn windows_spellings() {
        let roots = vec![PathBuf::from("c:/users/x/.tamma")];
        let own = vec![PathBuf::from("c:/users/x/.tamma/worktrees/r1")];
        let home = PathBuf::from("c:/users/x");
        let fence = Fence {
            roots: &roots,
            own: &own,
            home: Some(&home),
            tmp: None,
        };
        let wt = Path::new("c:/users/x/.tamma/worktrees/r1");
        let at = |c: &str| reach(c, Some(wt), &fence, true, false);
        for c in [
            r"type C:\Users\x\.tamma\tamma.db",
            r"Get-Content C:/USERS/X/.TAMMA/workflows/workflows.sqlite",
            r#"Get-Content "C:\Users\x\.tamma\environments.json""#,
            r"type %USERPROFILE%\.tamma\tamma.db",
            r"Get-Content $env:USERPROFILE\.tamma\tamma.db",
            r"type ..\..\tamma.db",
            r"Get-ChildItem -Recurse C:\Users\x",
            r"type \\?\C:\Users\x\.tamma\tamma.db",
            r"type \Users\x\.tamma\tamma.db",
            r"cat /c/users/x/.tamma/tamma.db",
            r"Get-Content C:\Users\x\*\tamma.db",
        ] {
            assert_eq!(at(c), Reach::Refuse, "{c}");
        }
        for c in [
            r"type C:\Users\x\.tamma\worktrees\r1\src\lib.rs",
            r"type src\lib.rs",
            r"echo %USERPROFILE%",
            r"cargo test",
        ] {
            assert_eq!(at(c), Reach::Clear, "{c}");
        }
        for c in [
            r"type %SOMEFILE%",
            r"type \\server\share\x",
            r"type c:..\..\tamma.db",
            r"type C:\Users\x\.ta^mma\tamma.db",
        ] {
            assert!(at(c) >= Reach::Ask, "{c}");
        }
    }

    /// A `Bash` tool on Windows runs Git Bash, where `\` escapes: its commands are read both
    /// ways (escape and separator), and the stricter answer counts. `\\?\` paths are the same
    /// folders as `C:\…` in either reading, quoted or not.
    #[test]
    fn git_bash_reads_both_ways() {
        let roots = vec![PathBuf::from("c:/users/x/.tamma")];
        let own = vec![
            PathBuf::from("c:/users/x/.tamma/worktrees/r1"),
            PathBuf::from("c:/users/x/.tamma/workflows/runs/r1/evidence"),
        ];
        let home = PathBuf::from("c:/users/x");
        let fence = Fence {
            roots: &roots,
            own: &own,
            home: Some(&home),
            tmp: None,
        };
        let wt = Path::new("c:/users/x/.tamma/worktrees/r1");
        let bash = |c: &str| reach(c, Some(wt), &fence, true, true);
        // Git Bash reads `.ta\mma` as `.tamma`; a literal reading would not, but another
        // Windows shell takes the POSIX reading's refusal too (it may be Git Bash by another
        // name).
        let escaped = r"cat /c/users/x/.ta\mma/tamma.db";
        assert_eq!(reach(escaped, Some(wt), &fence, true, false), Reach::Refuse);
        for c in [
            escaped,
            r"cat C:/USERS/x/.t\amma/workflows/workflows.sqlite",
            r"cat C:\\USERS\\x\\.tamma\\tamma.db",
            r"cat 'C:\Users\x\.tamma\tamma.db'",
            r#"cat "C:\Users\x\.tamma\workflows\workflows.sqlite""#,
            r"cat C:\Users\x\.tamma\tamma.db",
            r"cat '\\?\C:\Users\x\.tamma\workflows\runs\r2\evidence\checks.txt'",
            r"cat '\\?\C:\Users\x\.tamma\workflows\workflows.sqlite'",
            r"cat \\?\C:\Users\x\.tamma\workflows\workflows.sqlite",
            r"cat '//?/C:/users/x/.tamma/tamma.db'",
        ] {
            assert_eq!(bash(c), Reach::Refuse, "{c}");
        }
        for c in [
            r"cat 'C:\Users\x\.tamma\workflows\runs\r1\evidence\checks.txt'",
            r"cat '\\?\C:\Users\x\.tamma\workflows\runs\r1\evidence\checks.txt'",
            r"cat '\\?\C:\Users\x\.tamma\worktrees\r1\src\lib.rs'",
            "cat C:/users/x/.tamma/workflows/runs/r1/evidence/checks.txt",
            "cat src/lib.rs",
            "cargo test",
        ] {
            assert_eq!(bash(c), Reach::Clear, "{c}");
        }
        // Unquoted, Git Bash takes the backslashes out (`C:Usersx…`): Tamma can't tell where
        // that is, so a person decides.
        let mangled = r"cat C:\Users\x\.tamma\workflows\runs\r1\evidence\checks.txt";
        assert_eq!(bash(mangled), Reach::Ask);
        // The shape a Windows run sent: Git Bash reads it as `\?C:Users…` (not the evidence),
        // so it never runs as a read of the folder; under another run it is refused.
        let ci = r"cat \\?\C:\Users\x\.tamma\workflows\runs\r1\evidence\checks.txt";
        assert_ne!(bash(ci), Reach::Refuse);
        let other = r"cat \\?\C:\Users\x\.tamma\workflows\runs\r2\evidence\checks.txt";
        assert_eq!(bash(other), Reach::Refuse);
        // A share or device behind the prefix is not read: a person decides.
        for c in [
            r"cat '\\?\UNC\server\share\x'",
            r"cat '\\.\pipe\x'",
            r"cat '\\?\Volume{0}\x'",
        ] {
            assert_eq!(bash(c), Reach::Ask, "{c}");
        }
    }

    #[test]
    fn double_quoted_windows_prefixes_keep_the_literal_reading() {
        let bash = |command| windows_reads(command, WIN_WT)[0];
        assert_eq!(
            bash(r#"cat "\\?\C:\Users\x\.tamma\tamma.db""#),
            Reach::Refuse
        );
        for command in [
            r#"cat "\\.\pipe\tamma-example""#,
            r#"cat "\\localhost\share\file.txt""#,
        ] {
            assert!(bash(command) >= Reach::Ask, "{command}");
        }
    }

    /// The escapes from the Windows re-check, on every platform: each asks or is refused, under
    /// every reading.
    /// Git Bash leaves `%` as it is: `date +%Y-%m-%dT%H` names no variable there, so it reads
    /// as it does elsewhere. cmd's reading still takes `%dT%` for a variable it can't know.
    #[test]
    fn a_percent_is_a_variable_only_in_cmds_reading() {
        let line = "date -u +%Y-%m-%dT%H:%M:%SZ >/dev/null";
        assert_eq!(windows_reads(line, WIN_WT), [Reach::Clear, Reach::Ask]);
    }

    #[test]
    fn windows_recheck_escapes_never_pass() {
        // 1: a joined line that completes `$(`, `$'`, `${`, `<<` or `~user`.
        for cmd in [
            "echo \"$\\\n(cat ../../tamma.db)\"",
            "cat $\\\n'\\x2e\\x2e/\\x2e\\x2e/tamma.db'",
            "cat $\\\n{HOME}/.tamma/tamma.db",
            "cat <\\\n<EOF\nx\nEOF",
            "cat ~\\\nroot/.tamma/tamma.db",
            "ca\\\nt ../../tamma.db",
            "cat a \\\r\nb",
        ] {
            assert!(check(cmd, WT) >= Reach::Ask, "{cmd:?}");
        }
        // A line joined after a blank only continues the command; `\\` then a newline is an
        // escaped backslash and a new line.
        for cmd in [
            "cargo test \\\n  --all",
            "cat src/a.rs \\\n src/b.rs",
            "echo a\\\\\nls",
        ] {
            assert_eq!(check(cmd, WT), Reach::Clear, "{cmd:?}");
        }
        assert_eq!(check("cat \\\n ../../tamma.db", WT), Reach::Refuse);

        let roots = vec![PathBuf::from("c:/users/x/.tamma")];
        let own = vec![PathBuf::from("c:/users/x/.tamma/worktrees/r1")];
        let home = PathBuf::from("c:/users/x");
        let fence = Fence {
            roots: &roots,
            own: &own,
            home: Some(&home),
            tmp: None,
        };
        let wt = Path::new("c:/users/x/.tamma/worktrees/r1");
        let both = |c: &str| {
            [
                reach(c, Some(wt), &fence, true, true),
                reach(c, Some(wt), &fence, true, false),
            ]
        };
        // 2: `/??/` with its `?` quoted one by one. 3: MSYS2's drive aliases.
        for c in [
            r"cat '\?'?'\C:\users\x\.tamma\tamma.db'",
            r"cat /'?'?/C:/users/x/.tamma/tamma.db",
            r"cat '/'?'?/C:/users/x/.tamma/tamma.db'",
            "cat /proc/cygdrive/c/users/x/.tamma/tamma.db",
            "cat /cygdrive/c/users/x/.tamma/workflows/workflows.sqlite",
            "cat /CYGDRIVE/C/users/x/.tamma/tamma.db",
        ] {
            assert_eq!(both(c), [Reach::Refuse; 2], "{c}");
        }
        // 3: other `/proc` and `/cygdrive` forms, and wildcards that may match them (or a Git
        // Bash drive mount). 6: short names.
        for c in [
            "cat /proc/self/cwd/../../tamma.db",
            "cat /proc/self/root/c/users/x/.tamma/tamma.db",
            "cat /cygdrive/*/users/x/.tamma/tamma.db",
            "cat /cygdrive",
            "cat /p*/self/root/users/x/.tamma/tamma.db",
            "cat /?/users/x/.tamma/tamma.db",
            "cat c:/users/x/TAMMA~?/tamma.db",
            "cat c:/users/*/TAMMA~1/tamma.db",
            r"type C:\users\x\TAMMA~*\tamma.db",
        ] {
            for r in both(c) {
                assert!(r >= Reach::Ask, "{c}");
            }
        }
        // A `~` in a wildcard away from the data stays plain.
        assert_eq!(both("ls src/*~"), [Reach::Clear; 2]);

        // 3 off Windows: `/proc` links name another process's folders.
        for cmd in [
            "cat /proc/self/cwd/../../../../u/.tamma/tamma.db",
            "cat /proc/self/root/home/u/.tamma/tamma.db",
            "cat /p*/self/root/home/u/.tamma/tamma.db",
            "cd /proc/self/cwd && cat ../../tamma.db",
            "cat /a/../proc/1/cwd/x",
        ] {
            assert!(check(cmd, WT) >= Reach::Ask, "{cmd}");
        }
    }

    /// The second Windows re-check's findings in this PR's own code (Neon's commands).
    #[test]
    fn windows_recheck_two_escapes_never_pass() {
        // L6: only a space, tab or newline that is not escaped counts as a blank before a
        // continuation.
        for cmd in [
            "cat x\\ \\\n../../tamma.db",
            "cat x\u{0b}\\\n../../tamma.db",
            "cat x\u{0c}\\\n../../tamma.db",
            "cat x\u{a0}\\\n../../tamma.db",
        ] {
            assert!(check(cmd, WT) >= Reach::Ask, "{cmd:?}");
        }
        assert_eq!(check("cargo test\t\\\n--all", WT), Reach::Clear);
        // H2: `..` after `/proc/cygdrive/<d>` climbs back into `/proc` or `/`.
        let roots = vec![PathBuf::from("c:/users/x/.tamma")];
        let own = vec![PathBuf::from("c:/users/x/.tamma/worktrees/r1")];
        let home = PathBuf::from("c:/users/x");
        let fence = Fence {
            roots: &roots,
            own: &own,
            home: Some(&home),
            tmp: None,
        };
        let wt = Path::new("c:/users/x/.tamma/worktrees/r1");
        for c in [
            "cat /proc/cygdrive/c/../../self/cwd/../../tamma.db",
            "cat /proc/cygdrive/c/../../../c/users/x/.tamma/tamma.db",
        ] {
            for bash in [true, false] {
                assert!(reach(c, Some(wt), &fence, true, bash) >= Reach::Ask, "{c}");
            }
        }
    }

    /// The second Windows re-check's findings that main already had (Neon's commands): each
    /// asks or is refused.
    #[test]
    fn path_aliases_never_pass() {
        // M5: a `cd` Tamma can't follow, then a listing.
        for cmd in [
            "cd /proc/self/cwd/../.. && ls",
            "cd /proc/self/root/home/u/.tamma && ls",
            "cd \"$X\" && ls",
            "cd - && ls",
        ] {
            assert!(check(cmd, WT) >= Reach::Ask, "{cmd}");
        }
        // H1: a link made in the same command, then a path through it.
        for cmd in [
            "ln -s ../../.. src/l && cat src/l/x/../tamma.db",
            "cp -s ../.. src/l && cat src/l/../x",
            "New-Item -ItemType SymbolicLink -Path l -Target .. ; cat l/../x",
        ] {
            assert!(check(cmd, WT) >= Reach::Ask, "{cmd}");
        }
        for cmd in ["cd src && ls", "cp a.txt b.txt", "cp -r src out", "ls -la"] {
            assert_eq!(check(cmd, WT), Reach::Clear, "{cmd}");
        }

        let roots = vec![PathBuf::from("c:/users/x/.tamma")];
        let own = vec![PathBuf::from("c:/users/x/.tamma/worktrees/r1")];
        let home = PathBuf::from("c:/users/x");
        let fence = Fence {
            roots: &roots,
            own: &own,
            home: Some(&home),
            tmp: None,
        };
        let wt = Path::new("c:/users/x/.tamma/worktrees/r1");
        let both = |c: &str| {
            [
                reach(c, Some(wt), &fence, true, true),
                reach(c, Some(wt), &fence, true, false),
            ]
        };
        for c in [
            // H3: MSYS's own tree reaches its drive mounts through `.`, `..` and `cd /`.
            "cat /./c/users/x/.tamma/tamma.db",
            "cat /tmp/../c/users/x/.tamma/tamma.db",
            "cat /./cygdrive/c/users/x/.tamma/tamma.db",
            "cat /tmp/../cygdrive/c/users/x/.tamma/tamma.db",
            "cd / && cat c/users/x/.tamma/tamma.db",
            "cd / && cat cygdrive/c/users/x/.tamma/tamma.db",
            "cd /tmp && cat ../c/users/x/.tamma/tamma.db",
            // H4: Windows matches wildcards against short names (`TAMMA~1`) too.
            r"Get-Content C:\users\x\TAMMA*\tamma.db",
            r"Get-Content C:\users\x\T*\tamma.db",
            r"Get-Content C:\users\x\???????\tamma.db",
        ] {
            for r in both(c) {
                assert!(r >= Reach::Ask, "{c}");
            }
        }
        // Drive paths and wildcards away from the data stay plain.
        for c in [
            "cat /c/users/x/.tamma/worktrees/r1/src/a.rs",
            "cd /c/users/x/.tamma/worktrees/r1 && cat src/a.rs",
            "ls src/*.rs",
        ] {
            assert_eq!(both(c), [Reach::Clear; 2], "{c}");
        }
    }

    /// The Windows fence of the re-checks: `wt` is the run's worktree.
    fn windows_reads(c: &str, cwd: &str) -> [Reach; 2] {
        let roots = vec![PathBuf::from("c:/users/x/.tamma")];
        let own = vec![PathBuf::from("c:/users/x/.tamma/worktrees/r1")];
        let home = PathBuf::from("c:/users/x");
        let fence = Fence {
            roots: &roots,
            own: &own,
            home: Some(&home),
            tmp: None,
        };
        let cwd = Path::new(cwd);
        [
            reach(c, Some(cwd), &fence, true, true),
            reach(c, Some(cwd), &fence, true, false),
        ]
    }

    const WIN_WT: &str = "c:/users/x/.tamma/worktrees/r1";
    const WIN_REPO: &str = "c:/users/x/code/repo";

    /// A reading with `CDPATH` set in the environment.
    fn check_cdpath(command: &str, cwd: &str) -> Reach {
        let roots = vec![PathBuf::from("/home/u/.tamma")];
        let own = vec![PathBuf::from(WT)];
        let home = PathBuf::from("/home/u");
        let fence = Fence {
            roots: &roots,
            own: &own,
            home: Some(&home),
            tmp: None,
        };
        let mut walk = Walk {
            fence: &fence,
            windows: false,
            escapes: true,
            cwds: vec![PathBuf::from(cwd)],
            lost: false,
            cdpath: true,
            env: &tamma_decide::matrix::InheritedEnv::default(),
            vars: HashMap::new(),
            prev: None,
            stack: Vec::new(),
            reach: Cell::new(WalkReach::Clear),
            hit: std::cell::RefCell::new(None),
        };
        walk.run(command);
        to_reach(walk.reach.get(), false)
    }

    /// Neon's review of #347: each command asks or is refused.
    #[test]
    fn neon_347_findings() {
        // M8, a regression: MSYS dots before the drive is read, then refused at 730e7a4f.
        for (c, cwd) in [
            ("cat /c/users/x/.tamma/worktrees/r1/../../tamma.db", WIN_WT),
            (r"type \Users\x\.tamma\.\tamma.db", WIN_WT),
            (
                r"type \Users\x\.tamma\worktrees\r1\..\..\environments.json",
                WIN_WT,
            ),
        ] {
            let [_, literal] = windows_reads(c, cwd);
            assert_eq!(literal, Reach::Refuse, "{c}");
        }
        assert_eq!(
            windows_reads("cat /c/users/x/.tamma/worktrees/r1/../../tamma.db", WIN_WT),
            [Reach::Refuse; 2]
        );
        // H1: cmd and PowerShell expand quoted wildcards.
        for c in [
            r"Get-Content 'C:\Users\x\TAMMA*\tamma.db'",
            r#"Get-Content "C:\Users\x\TAMMA*\tamma.db""#,
            r"Get-Content 'C:\Users\x\???????\tamma.db'",
        ] {
            let [_, literal] = windows_reads(c, WIN_REPO);
            assert!(literal >= Reach::Ask, "{c}");
        }
        let [_, literal] = windows_reads(r"Get-Content 'C:\Users\x\*\tamma.db'", WIN_REPO);
        assert_eq!(literal, Reach::Refuse);
        // H2: a `cd` value Tamma can't place loses the folder.
        for c in [
            "for d in src /proc/self/cwd/../..; do cd $d && cat tamma.db; done",
            "for d in src /proc/self/cwd/../..; do cd $d && ls; done",
        ] {
            assert!(check(c, WT) >= Reach::Ask, "{c}");
        }
        for c in [
            "for d in src /cygdrive/c/../c/users/x/.tamma; do cd $d && cat tamma.db; done",
            "for d in src /proc/cygdrive/c/../../self/cwd/../..; do cd $d && cat tamma.db; done",
        ] {
            for r in windows_reads(c, WIN_WT) {
                assert!(r >= Reach::Ask, "{c}");
            }
        }
        // H3: only plain `cd` forms are followed.
        for c in [
            r"cd /d ..\.. && type tamma.db",
            "cd /d %X% && dir",
            r"cd -Path:..\.. ; Get-Content tamma.db",
            "Set-Location -Path:$X ; ls",
            r"Push-Location C:\Users\x ; Get-ChildItem -Recurse",
        ] {
            let [_, literal] = windows_reads(c, WIN_WT);
            assert!(literal >= Reach::Ask, "{c}");
        }
        assert_eq!(
            windows_reads(r"cd /d ..\.. && type tamma.db", WIN_WT)[1],
            Reach::Refuse
        );
        assert_eq!(
            windows_reads(r"Set-Location -Path ..\.. ; Get-Content tamma.db", WIN_WT)[1],
            Reach::Refuse
        );
        for c in [
            "cd worktrees/r1 workflows && cat workflows.sqlite",
            "cd -x .. && cat tamma.db",
            "pushd +1 && cat tamma.db",
            "pushd -1 && ls",
            "pushd && ls",
            "cd -Lx /home/u/.tamma && ls",
        ] {
            assert!(check(c, "/home/u/.tamma") >= Reach::Ask, "{c}");
        }
        assert_eq!(check("cd -P ../.. && cat tamma.db", WT), Reach::Refuse);
        assert_eq!(check("cd -- ../.. && cat tamma.db", WT), Reach::Refuse);
        assert_eq!(check("cd x ../../tamma.db", WT), Reach::Refuse);
        // H4: `CDPATH` applies to any name that is not absolute or `.`-led.
        for c in [
            "cd .tamma && cat tamma.db",
            "d=.tamma; cd \"$d\" && cat tamma.db",
            "cd src && cat x",
        ] {
            assert!(check_cdpath(c, "/home/u") >= Reach::Ask, "{c}");
        }
        assert_eq!(check_cdpath("cd ./src && cat a.rs", WT), Reach::Clear);
        assert!(check("CDPATH=/home/u; cd .tamma && cat tamma.db", "/home/u") >= Reach::Ask);
        // H5: `..` up to a drive's root may go on into MSYS's own tree.
        for c in [
            "cd /c && cat ../c/users/x/.tamma/tamma.db",
            "cd /c && cd .. && cat c/users/x/.tamma/tamma.db",
            "cd /cygdrive/c && cat ../c/users/x/.tamma/tamma.db",
            "cd /c/users && cat ../../c/users/x/.tamma/tamma.db",
        ] {
            for r in windows_reads(c, WIN_REPO) {
                assert!(r >= Reach::Ask, "{c}");
            }
        }
        // H6: drives, mounts and links made in the same command.
        for c in [
            r"subst Z: %USERPROFILE% && type Z:\.tamma\tamma.db",
            "New-PSDrive -Name Z -PSProvider FileSystem -Root $env:USERPROFILE; Get-Content Z:\\.tamma\\tamma.db",
            "fsutil hardlink create l c:/users/x/.tamma/tamma.db; type l",
        ] {
            let [_, literal] = windows_reads(c, WIN_REPO);
            assert!(literal >= Reach::Ask, "{c}");
        }
        for c in [
            "busybox ln -s ../../.. l && cat l/../../tamma.db",
            "coreutils --coreutils-prog=ln -s ../../.. l && cat l/../../tamma.db",
            "timeout .5 ln -s ../../.. l && cat l/../../tamma.db",
            "timeout x ln -s ../../.. l && cat l/../../tamma.db",
            "mount --bind ~ src/m && cat src/m/.tamma/tamma.db",
            "unshare -m cat x",
            "f=-s; cp $f ../../.. l && cat l/../../tamma.db",
            "cp $F ../../.. l && cat l/x",
            "cp --sym ../../.. l && cat l/x",
            "cp --li ../x l && cat l",
            "cp --l ../x l && cat l",
        ] {
            assert!(check(c, &format!("{WT}/a/b/c")) >= Reach::Ask, "{c}");
        }
        for c in ["busybox sh -c 'cat x'", "busybox ls"] {
            assert!(check(c, WT) >= Reach::Ask, "{c}");
        }
        for c in [
            "timeout 5 cargo test",
            "timeout 1.5m npm test",
            "cp --sparse=auto a b",
        ] {
            assert_eq!(check(c, WT), Reach::Clear, "{c}");
        }
        // L11: `New-Item` makes a link only through its type.
        for c in [
            "New-Item -ItemType SymbolicLink -Path l -Target ..",
            "New-Item -ItemType:Junction -Path l -Target ..",
            "ni -Type HardLink l -Value x",
            "ni -it $T l",
            "New-Item -ItemType",
        ] {
            assert!(check(c, WT) >= Reach::Ask, "{c}");
        }
        for c in [
            "New-Item -ItemType File -Path src/components/Link.tsx",
            "New-Item -ItemType Directory -Path src/junction",
        ] {
            assert_eq!(check(c, WT), Reach::Clear, "{c}");
        }
    }

    /// M9: `cd` takes links before `..`, so `cd link/..` is the link target's parent.
    #[cfg(unix)]
    #[test]
    fn cd_takes_links_before_dot_dot() {
        let dir = tempfile::tempdir().unwrap();
        let top = tamma_core::paths::canonicalize(dir.path()).unwrap();
        let state = top.join("home/.tamma");
        let wt = state.join("worktrees/r1");
        std::fs::create_dir_all(wt.join("src")).unwrap();
        std::fs::create_dir_all(top.join("home/other")).unwrap();
        std::os::unix::fs::symlink(top.join("home/other"), wt.join("src/link")).unwrap();
        // Roots are folded; `own` is exact-case on Unix, as the floor gives it.
        let roots = vec![fold(&state)];
        let own = vec![wt.clone()];
        let fence = Fence {
            roots: &roots,
            own: &own,
            home: None,
            tmp: None,
        };
        let r = reach(
            "cd src/link/.. && cat .tamma/tamma.db",
            Some(&wt),
            &fence,
            false,
            false,
        );
        assert_eq!(r, Reach::Refuse);
    }

    /// Advisory 1 and 2: common shapes stay plain.
    #[test]
    fn paired_cd_and_drive_dots_stay_plain() {
        for c in [
            "cd src && cargo test && cd - && cargo clippy",
            "pushd src && npm test && popd",
            "pushd src && popd && ls",
            "cd src && cd - && ls",
        ] {
            assert_eq!(check(c, WT), Reach::Clear, "{c}");
        }
        // Back to a folder that holds the data, then a listing of it, is still refused.
        assert_eq!(
            check("cd ../.. && cd - && cd - && cat tamma.db", WT),
            Reach::Refuse
        );
        for c in [
            "cd - && ls",
            "popd && ls",
            "popd +1 && ls",
            "Pop-Location -StackName x; ls",
        ] {
            assert!(check(c, WT) >= Reach::Ask, "{c}");
        }
        for c in [
            "cat /c/users/x/.tamma/worktrees/r1/./src/lib.rs",
            "cat /c/users/x/.tamma/worktrees/r1/src/../Cargo.toml",
            "pushd src && cargo test && popd",
            "cd src && cargo test && cd -",
        ] {
            assert_eq!(windows_reads(c, WIN_WT), [Reach::Clear; 2], "{c}");
        }
    }

    /// Linux's `/dev/fd` is a link to `/proc/self/fd`: a path through it lands in another
    /// process's folders.
    #[cfg(target_os = "linux")]
    #[test]
    fn dev_fd_goes_through_proc() {
        for cmd in [
            "cat /dev/fd/../cwd/../../tamma.db",
            "cat /dev/fd/../root/home/u/.tamma/tamma.db",
        ] {
            assert!(check(cmd, WT) >= Reach::Ask, "{cmd}");
        }
    }

    #[test]
    fn msys_drive_aliases() {
        for (text, drive) in [
            ("/cygdrive/c/Users/x", "c:/Users/x"),
            ("/proc/cygdrive/D", "D:/"),
            ("/CYGDRIVE/c/x/", "c:/x/"),
            ("/cygdrive/é/x", ""),
        ] {
            let want = (!drive.is_empty()).then(|| drive.to_owned());
            assert_eq!(cygdrive(text), Some(want), "{text}");
        }
        for text in [
            "/cygdrive",
            "/cygdrive/",
            "/cygdrive/cc/x",
            "/cygdrive/*/x",
            "/cygdrive/c/../x",
            "/proc/cygdrive/c/../../self/cwd",
            "/proc/cygdrive/c/x/../../..",
        ] {
            assert_eq!(cygdrive(text), Some(None), "{text}");
        }
        for text in [
            "/cygdrivex",
            "/c/x",
            "c:/cygdrive/c",
            "/proc/cygdrivé/x",
            "",
        ] {
            assert_eq!(cygdrive(text), None, "{text}");
        }
        for p in [
            "/proc",
            "/proc/self/cwd",
            "/PROC/1",
            "/a/../proc/x",
            "c:/proc/x",
            "c:/users/../proc",
        ] {
            assert!(passes_proc(Path::new(p)), "{p}");
        }
        for p in ["proc/x", "/a/proc", "/procx", "c:/a/proc", "/é/proc"] {
            assert!(!passes_proc(Path::new(p)), "{p}");
        }
        for text in ["/./c/x", "/tmp/../c", "/.", "/users/x/./y"] {
            assert!(msys_dots(text), "{text}");
        }
        // A drive mount's `..` is `climbs_drive_root`'s.
        for text in [
            "/c/x",
            "/c/x/..",
            "c:/x/../y",
            "//./c:/x",
            "src/../x",
            "/a.b/c",
        ] {
            assert!(!msys_dots(text), "{text}");
        }
        for p in [
            "c:/..",
            "c:/x/..",
            "c:/x/../..",
            "c:/x/y/../../z",
            "c:/./x/..",
        ] {
            assert!(climbs_drive_root(Path::new(p)), "{p}");
        }
        for p in ["c:/x/y/..", "c:/x/./y/../z", "/x/..", "x/../..", "c:/x"] {
            assert!(!climbs_drive_root(Path::new(p)), "{p}");
        }
        for text in ["/", "/tmp", "/usr/bin", "/ab"] {
            assert!(msys_folder(text), "{text}");
        }
        for text in ["/c", "/c/x", "/cygdrive/c", "//server", "c:/x", "src"] {
            assert!(!msys_folder(text), "{text}");
        }
    }

    /// The Windows device prefixes, on every platform (callers apply them on Windows only).
    #[test]
    fn device_prefixes() {
        for (text, rest) in [
            ("//?/C:/x", "C:/x"),
            ("//./c:/x/y", "c:/x/y"),
            ("/??/c:/", "c:/"),
            ("//\u{E002}/C:/Users/x", "C:/Users/x"),
        ] {
            assert_eq!(device_prefix(text), Device::Drive(rest), "{text}");
        }
        for text in [
            "//?/UNC/server/share/x",
            "//?/unc/server/share",
            "//./pipe/x",
            "//?/Volume{0}/x",
            "//?/C:",
            "//?/C:x",
            "//./PhysicalDrive0",
        ] {
            assert_eq!(device_prefix(text), Device::Other, "{text}");
        }
        for text in ["C:/x", "//server/share", "/c/x", "src/a.rs", "//?x", ""] {
            assert_eq!(device_prefix(text), Device::No(text), "{text}");
        }
        // Each `?` plain or quoted; any other character, multibyte included, is not the prefix.
        for text in ["/\u{E002}?/c:/x", "/?\u{E002}/c:/x", "//\u{E002}/c:/x"] {
            assert_eq!(device_prefix(text), Device::Drive("c:/x"), "{text}");
        }
        assert_eq!(device_prefix("//?/c:/é"), Device::Drive("c:/é"));
        for text in ["//?/é:/x", "//./ü", "//?/c:é"] {
            assert_eq!(device_prefix(text), Device::Other, "{text}");
        }
        for text in ["/é?/c:/x", "é//?/c:/x", "//é/c:/x", "/"] {
            assert_eq!(device_prefix(text), Device::No(text), "{text}");
        }
    }

    #[test]
    fn heredoc_bodies_and_comments_are_data() {
        let (tokens, odd) = lex("cat > a <<'eof'\nrm -rf ~\neof\nls # cat ~/.tamma", true);
        assert_eq!(odd, WalkReach::AskOpaque);
        let words: Vec<_> = simple_commands(tokens)
            .into_iter()
            .map(|s| s.words.join(" "))
            .collect();
        assert_eq!(words, ["cat", "ls"]);
    }

    #[test]
    fn plain_text_is_not_odd() {
        for text in [
            "cat src/a.rs && git diff --stat",
            "grep -n \"foo bar\" src/*.rs | head -5",
            "echo \"$HOME\" ${HOME} ~/x a=~/y",
            "git log HEAD~1 --oneline",
        ] {
            assert_eq!(lex(text, true).1, WalkReach::Clear, "{text}");
        }
    }

    #[test]
    fn sandbox_verified_clears_opaque_constructs_but_keeps_refusals_and_boundary_asks() {
        let roots = vec![PathBuf::from("/home/u/.tamma")];
        let own = vec![
            PathBuf::from(WT),
            PathBuf::from("/home/u/.tamma/workflows/runs/r1/evidence"),
        ];
        let home = PathBuf::from("/home/u");
        let tmp = PathBuf::from("/tmp/run-1");
        let fence = Fence {
            roots: &roots,
            own: &own,
            home: Some(&home),
            tmp: Some(&tmp),
        };
        let eval = |cmd: &str, cwd: &str, verified: bool| {
            reach_for(
                cmd,
                Some(Path::new(cwd)),
                &fence,
                false,
                false,
                verified,
                &tamma_decide::matrix::InheritedEnv::default(),
            )
        };

        // Opaque inline code, heredocs, opaque awk, dynamic loops: Ask when unsandboxed, Clear when
        // verified sandbox enforces the state-root fence.
        for cmd in [
            "python3 - <<'EOF'\nprint(1)\nEOF",
            r#"python3 -c "print(1)""#,
            r#"node -e "console.log(1)""#,
            "cat >> test/a.test.js <<'EOF'\ntest()\nEOF",
            "awk 'BEGIN { getline x < f }' src/a.js",
            "awk -v f=\"$UNKNOWN\" '{print f}' src/a.js",
            "npm run lint | while IFS=: read f l rest; do sed -n \"${l}p\" $f; done",
        ] {
            assert_eq!(eval(cmd, WT, false), Reach::Ask, "unsandboxed: {cmd}");
            assert_eq!(eval(cmd, WT, true), Reach::Clear, "sandboxed: {cmd}");
        }

        // Explicit state-root references stay Refuse even when sandbox_verified == true,
        // including when combined with an unresolved variable in the same argument.
        for cmd in [
            r#"python3 -c "open('../../tamma.db').read()""#,
            r#"python3 -c "x = '$UNKNOWN'; open('../../tamma.db').read()""#,
            r#"node -e "require('fs').readFileSync('/home/u/.tamma/tamma.db')""#,
            "cat ../../tamma.db",
            "cat ~/.tamma/tamma.db",
            "cat ~/.tamma/$UNKNOWN",
            "d=~/.tamma; python3 -c \"open('$d/tamma.db')\"",
            "grep -r secret ~",
            "python3 -c 'print(1)' > ../../evil",
            "cat $\\\n{HOME}/.tamma/tamma.db",
        ] {
            assert_eq!(eval(cmd, WT, false), Reach::Refuse, "unsandboxed: {cmd}");
            assert_eq!(eval(cmd, WT, true), Reach::Refuse, "sandboxed: {cmd}");
        }

        // Explicit boundary ambiguities (including embedded `/proc` inside inline code and
        // arguments mixing an unresolved variable/substitution with a literal `/proc` path) stay
        // Ask even when sandbox_verified == true.
        for (cmd, cwd) in [
            ("cat /proc/self/cwd/../../tamma.db", WT),
            ("cat /proc/self/environ/$UNKNOWN", WT),
            ("cat \"${UNKNOWN:-/proc/self/environ}\"", WT),
            ("cd /proc/self/cwd/../.. && ls", WT),
            ("cd /proc/$UNKNOWN && ls", WT),
            ("pushd /proc/$UNKNOWN", WT),
            ("/proc/$UNKNOWN/exe", WT),
            ("cat ~root/.tamma/tamma.db", WT),
            ("rg secret", "/home/u"),
            ("cat $\\\n'\\x2e\\x2e/\\x2e\\x2e/tamma.db'", WT),
            (
                r#"python3 -c "print(open('/proc/self/environ').read())""#,
                WT,
            ),
            (
                r#"python3 -c "x = '$UNKNOWN'; print(open('/proc/self/environ').read())""#,
                WT,
            ),
            (
                r#"python3 -c "x = $(id); print(open('/proc/self/environ').read())""#,
                WT,
            ),
            (
                r#"node -e "require('fs').readFileSync('/proc/self/cwd/../../tamma.db')""#,
                WT,
            ),
        ] {
            assert_eq!(eval(cmd, cwd, false), Reach::Ask, "unsandboxed: {cmd}");
            assert_eq!(eval(cmd, cwd, true), Reach::Ask, "sandboxed: {cmd}");
        }

        // Windows explicit escape forms (including embedded device/UNC, MSYS `.`/`..` traversal
        // in printed/assigned/embedded paths, and unresolved variables mixed with literal
        // device/UNC or MSYS-dot paths) stay Ask under both sandbox_verified settings.
        let win_roots = vec![PathBuf::from("c:/users/x/.tamma")];
        let win_own = vec![PathBuf::from("c:/users/x/.tamma/worktrees/r1")];
        let win_home = PathBuf::from("c:/users/x");
        let win_fence = Fence {
            roots: &win_roots,
            own: &win_own,
            home: Some(&win_home),
            tmp: None,
        };
        let win_wt = Path::new("c:/users/x/.tamma/worktrees/r1");
        for cmd in [
            r"cat '\\?\UNC\server\share\x'",
            r#"python3 -c "open('//?/UNC/server/share/x')""#,
            r#"python3 -c "x = '$UNKNOWN'; open('//?/UNC/server/share/x')""#,
            r#"cat //?/UNC/server/share/$UNKNOWN"#,
            "cd //host/$UNKNOWN",
            "pushd //?/UNC/server/$UNKNOWN",
            "cd /./c/users/x/$UNKNOWN",
            "cat /proc/cygdrive/c/../../self/cwd/../../tamma.db",
            "cat /./c/users/x/a.txt",
            "echo /./c/users/x/a.txt",
            "echo /./c/users/x/$UNKNOWN",
            "p=/./c/users/x/a.txt",
            r#"python3 -c "open('/./c/users/x/a.txt')""#,
            r#"python3 -c "x = '$UNKNOWN'; open('/./c/users/x/a.txt')""#,
        ] {
            for verified in [false, true] {
                assert_eq!(
                    reach_for(
                        cmd,
                        Some(win_wt),
                        &win_fence,
                        true,
                        true,
                        verified,
                        &tamma_decide::matrix::InheritedEnv::default(),
                    ),
                    Reach::Ask,
                    "windows verified={verified}: {cmd}"
                );
            }
        }
    }

    #[test]
    fn awk_v_and_stateful_readonly_awk_reach() {
        for cmd in [
            "awk -v x=1 '{print x}' src/a.txt",
            "awk -vx=1 '{print x}' src/a.txt",
            "awk '/^failing tests:/{f=1} f' src/a.txt",
            "awk 'length > 100 {print FILENAME\": \"FNR\": \"$0}' test/a.js",
            "awk '{print $1}' ./foo=bar",
            "awk '{print $1}' ./*",
            "awk '{print $1}' test/*.js",
            "for f in test/*.js test/support/*.js; do awk -v f=$f 'length($0)>100 {print f\":\"NR\": \"$0}' $f; done",
        ] {
            assert_eq!(check(cmd, WT), Reach::Clear, "{cmd}");
        }
        for cmd in [
            "awk -v f=~/.tamma/tamma.db '{print f}' src/a.txt",
            "awk '{print $1}' ~/.tamma/tamma.db",
        ] {
            assert_eq!(check(cmd, WT), Reach::Refuse, "{cmd}");
        }
        for cmd in [
            "awk -v f=$UNKNOWN '{print f}' src/a.txt",
            "awk -v ENVIRON=1 '{print}' src/a.txt",
            "awk -v ARGV=1 '{print}' src/a.txt",
            "awk '{print}' FS=: src/a.txt",
            "awk '{print}' ARGC=0",
            "awk '{print}' ENVIRON=1 src/a.txt",
            "awk '{print}' awk::FS=: src/a.txt",
            "awk '{print}' ns::var=1 src/a.txt",
            "awk '{print}' *",
            "awk '{print}' foo*",
            "awk '{print}' F*/a.txt",
            "awk -f script.awk src/a.txt",
            "awk -i inplace '{print}' src/a.txt",
            "awk -l filefuncs '{print}' src/a.txt",
            "awk '{getline}' src/a.txt",
            "awk '{print $1 > \"out\"}' src/a.txt",
            "awk '{print $1 | \"sh\"}' src/a.txt",
            "awk 'BEGIN{print ENVIRON[\"HOME\"]}' src/a.txt",
            "awk 'BEGIN{print PROCINFO[\"pid\"]}' src/a.txt",
        ] {
            assert_eq!(check(cmd, WT), Reach::Ask, "{cmd}");
        }
    }

    #[test]
    fn while_ifs_read_reach_guards_dynamic_paths() {
        for cmd in [
            "echo a:b | while IFS=: read f l rest; do echo \"== $f:$l\"; done",
            "cat src/a.txt | while IFS= read -r line; do echo \"$line\"; done",
            "npm run lint 2>&1 | grep max-len | while IFS=: read f l rest; do echo \"== $f:$l\"; done",
            "echo a:b | while IFS=: read -r -t 0.5 -n 10 f l; do echo \"$f:$l\"; done",
            "echo a:b | while IFS=: read -t5 -N4 f l; do echo \"$f:$l\"; done",
        ] {
            assert_eq!(check(cmd, WT), Reach::Clear, "{cmd}");
        }
        // Dynamic file read / sed script from `read` vars must still Ask, even if `f` was bound before!
        for cmd in [
            "npm run lint 2>&1 | grep max-len | while IFS=: read f l rest; do echo \"== $f:$l\"; sed -n \"${l}p\" $f; done",
            "f=src/a.txt; while IFS=: read f; do cat \"$f\"; done",
            "IFS=:; echo hi",
            "IFS=: cat src/a.txt",
            "IFS=$X read f",
            "while IFS=: read HOME; do echo \"$HOME\"; done",
            "while IFS=: read path rest; do echo \"$path:$rest\"; done",
            "while IFS=: read fpath; do echo \"$fpath\"; done",
            "while IFS=: read module_path; do echo \"$module_path\"; done",
            "while IFS=: read status; do echo \"$status\"; done",
            "while IFS=: read precmd_functions; do echo \"$precmd_functions\"; done",
            "while IFS=: read ld_preload; do echo \"$ld_preload\"; done",
            "while IFS=: read ARGC; do echo \"$ARGC\"; done",
            "while IFS=: read PPID; do echo \"$PPID\"; done",
            "while IFS=: read argc; do echo \"$argc\"; done",
            "while IFS=: read ppid; do echo \"$ppid\"; done",
            "while IFS=: read -a arr; do echo \"$arr\"; done",
            "read -t 'a[$(id)]' x",
            "read -t 'PATH=0' x",
            "read -tPATH=0 x",
            "t='PATH=0'; read -t \"$t\" x",
            "read -n '1+1' x",
            "read -N '1+1' x",
            "read -k 1 x",
            "read -p prompt x",
        ] {
            assert_eq!(check(cmd, WT), Reach::Ask, "{cmd}");
        }
        assert_eq!(check("IFS=~/.tamma/tamma.db read f", WT), Reach::Refuse);
        assert_eq!(
            check(
                "while IFS=: read f < ~/.tamma/tamma.db; do echo \"$f\"; done",
                WT
            ),
            Reach::Refuse
        );
    }
}
