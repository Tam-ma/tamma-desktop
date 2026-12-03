//! Whether a shell command reaches Tamma's own data: which paths each program of the command
//! reads, lists, writes or searches, as far as the text tells.
//!
//! - **Refuse**: a resolvable path a program uses lands under the state root (outside the run's
//!   own folders), a wildcard can match into it, or a recursive search starts from a folder
//!   that holds it (`grep -r x ~`, `rg x ~`, `find ~`).
//! - **Ask**: a program that reads, lists, writes or searches gets a path Tamma cannot resolve
//!   before it runs (`a=/x; cat $a$b`, `cat $(…)`, `xargs cat`), or a recursive search with no
//!   path starts in a folder that holds the data (`rg x` with the home folder as cwd). A person
//!   decides at every dial.
//! - Otherwise nothing: printing a path (`echo $HOME`), listing the home folder (`cd ~ && ls`)
//!   or any command that names no such path keeps the usual rules.
//!
//! The text is read like a POSIX shell (quotes, escapes, `$(…)`, heredocs, redirections, `cd`,
//! `for` loops and plain assignments). On Windows, `\` is a separator and `%NAME%` and
//! `$env:NAME` are variables. Paths are compared lower case.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

/// What a command does with Tamma's data.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Reach {
    Clear,
    Ask,
    Refuse,
}

/// The folders that decide: the state root's spellings, the run's own folders under it that a
/// command may name, and the home folder. All folded (lower case).
pub(crate) struct Fence<'a> {
    pub roots: &'a [PathBuf],
    pub own: &'a [PathBuf],
    pub home: Option<&'a Path>,
}

/// A character that was quoted or escaped: literal, never a wildcard or a variable.
const LIT_DOLLAR: char = '\u{E000}';
const LIT_STAR: char = '\u{E001}';
const LIT_QUESTION: char = '\u{E002}';
const LIT_BRACKET: char = '\u{E003}';
const LIT_BRACE: char = '\u{E004}';
const LIT_PERCENT: char = '\u{E005}';
/// Output of a command substitution: nothing Tamma can resolve.
const OPAQUE: char = '\u{E010}';

/// Most candidate values one word expands to before it counts as unresolvable.
const MAX_CANDIDATES: usize = 16;
/// Most nested `sh -c` levels read.
const MAX_DEPTH: u8 = 4;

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
            LIT_DOLLAR => '$',
            LIT_STAR => '*',
            LIT_QUESTION => '?',
            LIT_BRACKET => '[',
            LIT_BRACE => '{',
            LIT_PERCENT => '%',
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

/// Splits the command into words, separators and redirections. Heredoc bodies and comments
/// are skipped (they are data).
fn lex(text: &str, posix: bool) -> Vec<Tok> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut want_delim: Option<bool> = None;
    let mut heredocs: Vec<(String, bool)> = Vec::new();
    let mut in_backtick = false;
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
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\n' => {
                flush(
                    &mut word,
                    &mut in_word,
                    &mut out,
                    &mut want_delim,
                    &mut heredocs,
                );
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
            c if c.is_whitespace() => {
                flush(
                    &mut word,
                    &mut in_word,
                    &mut out,
                    &mut want_delim,
                    &mut heredocs,
                );
            }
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
            }
            '"' => {
                in_word = true;
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    let d = chars[i];
                    if posix && d == '\\' && i + 1 < chars.len() {
                        let next = chars[i + 1];
                        if matches!(next, '$' | '`' | '"' | '\\' | '\n') {
                            if next != '\n' {
                                word.push(literal(next));
                            }
                            i += 2;
                            continue;
                        }
                        word.push('\\');
                    } else if d == '$' && chars.get(i + 1) == Some(&'(') || d == '`' {
                        // A substitution inside quotes: its output is unknown.
                        word.push(OPAQUE);
                    } else if d == '$' && chars.get(i + 1) == Some(&'{') {
                        // `"${name}"`: the braces belong to the variable.
                        while i < chars.len() && chars[i] != '}' && chars[i] != '"' {
                            word.push(chars[i]);
                            i += 1;
                        }
                        if chars.get(i) == Some(&'}') {
                            word.push('}');
                            i += 1;
                        }
                        continue;
                    } else if d == '$' {
                        word.push('$');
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
                    }
                    i += 1;
                }
            }
            '$' if chars.get(i + 1) == Some(&'(') => {
                // `$(…)` / `$((…))`: the word gets an unknown part; what runs inside is read as
                // commands of its own.
                in_word = true;
                word.push(OPAQUE);
                flush(
                    &mut word,
                    &mut in_word,
                    &mut out,
                    &mut want_delim,
                    &mut heredocs,
                );
                out.push(Tok::Sep);
                i += 2;
                continue;
            }
            '`' => {
                if !in_backtick {
                    in_word = true;
                    word.push(OPAQUE);
                }
                flush(
                    &mut word,
                    &mut in_word,
                    &mut out,
                    &mut want_delim,
                    &mut heredocs,
                );
                out.push(Tok::Sep);
                in_backtick = !in_backtick;
            }
            '&' if chars.get(i + 1) == Some(&'>') => {
                flush(
                    &mut word,
                    &mut in_word,
                    &mut out,
                    &mut want_delim,
                    &mut heredocs,
                );
                out.push(Tok::Redirect(Redirect::Path));
                i += 2;
                if chars.get(i) == Some(&'>') {
                    i += 1;
                }
                continue;
            }
            ';' | '&' | '|' | '(' | ')' => {
                flush(
                    &mut word,
                    &mut in_word,
                    &mut out,
                    &mut want_delim,
                    &mut heredocs,
                );
                out.push(Tok::Sep);
            }
            '<' | '>' => {
                // `2>`: the digits are a descriptor, not a word.
                if in_word && !word.is_empty() && word.chars().all(|d| d.is_ascii_digit()) {
                    word.clear();
                    in_word = false;
                }
                flush(
                    &mut word,
                    &mut in_word,
                    &mut out,
                    &mut want_delim,
                    &mut heredocs,
                );
                let rest: String = chars[i..chars.len().min(i + 3)].iter().collect();
                let (kind, len) = if rest.starts_with("<<<") {
                    (Some(Redirect::Here), 3)
                } else if rest.starts_with("<<-") {
                    want_delim = Some(true);
                    (None, 3)
                } else if rest.starts_with("<<") {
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
    flush(
        &mut word,
        &mut in_word,
        &mut out,
        &mut want_delim,
        &mut heredocs,
    );
    out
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
    "unset",
    "set",
    "shift",
    "wait",
    "test",
    "[",
    "[[",
    "write-host",
    "write-output",
];

/// Programs that read, list, write or search the paths they are given.
const READERS: &[&str] = &[
    "cat",
    "tac",
    "head",
    "tail",
    "less",
    "more",
    "bat",
    "nl",
    "ls",
    "dir",
    "tree",
    "du",
    "find",
    "fd",
    "grep",
    "egrep",
    "fgrep",
    "zgrep",
    "rg",
    "ag",
    "ack",
    "sed",
    "awk",
    "gawk",
    "cut",
    "sort",
    "uniq",
    "wc",
    "file",
    "stat",
    "strings",
    "xxd",
    "od",
    "hexdump",
    "base64",
    "md5sum",
    "md5",
    "sha1sum",
    "sha256sum",
    "shasum",
    "cp",
    "mv",
    "rm",
    "ln",
    "rsync",
    "scp",
    "tar",
    "zip",
    "unzip",
    "gzip",
    "gunzip",
    "sqlite3",
    "diff",
    "cmp",
    "jq",
    "yq",
    "column",
    "paste",
    "join",
    "comm",
    "split",
    "readlink",
    "realpath",
    "source",
    ".",
    "touch",
    "tee",
    "chmod",
    "chown",
    "open",
    "xdg-open",
    "get-content",
    "gc",
    "select-string",
    "sls",
    "get-childitem",
    "gci",
    "findstr",
    "copy",
    "xcopy",
    "robocopy",
    "type",
    "set-content",
    "out-file",
    "remove-item",
    "copy-item",
    "move-item",
];

/// Programs that walk a whole tree from each folder they are given (or from the current one).
const WALKERS: &[&str] = &[
    "rg", "ag", "ack", "fd", "find", "tree", "du", "rsync", "tar",
];

/// Programs that run the rest of their arguments as another command.
const WRAPPERS: &[&str] = &[
    "sudo", "nohup", "nice", "command", "exec", "builtin", "stdbuf",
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
                || args
                    .windows(2)
                    .any(|w| w[0] == "-d" && w[1].eq_ignore_ascii_case("recurse"))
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

/// Whether a wildcard segment can match a name (`.` names only by a pattern that starts with
/// one). A class or a brace counts as matching anything.
fn glob_match(pattern: &str, name: &str) -> bool {
    if pattern.contains(['[', '{']) {
        return !name.starts_with('.') || pattern.starts_with('.');
    }
    if name.starts_with('.') && !pattern.starts_with('.') {
        return false;
    }
    fn go(p: &[char], n: &[char]) -> bool {
        match p.split_first() {
            None => n.is_empty(),
            Some(('*', rest)) => (0..=n.len()).any(|k| go(rest, &n[k..])),
            Some(('?', rest)) => !n.is_empty() && go(rest, &n[1..]),
            Some((c, rest)) => n.first() == Some(&unliteral_char(*c)) && go(rest, &n[1..]),
        }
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

fn drive_path(word: &str) -> bool {
    let b = word.as_bytes();
    b.len() >= 2
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && (b.len() == 2 || matches!(b[2], b'/' | b'\\'))
}

/// A word with its variables put in: each value it can take, or `None` when one of them is
/// not known before the command runs.
type Values = Option<Vec<String>>;

struct Walk<'a> {
    fence: &'a Fence<'a>,
    windows: bool,
    /// Every folder the command may be in by now (a `cd` adds one; conditions are not followed).
    cwds: Vec<PathBuf>,
    /// A `cd` went somewhere Tamma cannot resolve.
    lost: bool,
    vars: HashMap<String, Vec<String>>,
    reach: Reach,
    depth: u8,
}

impl Walk<'_> {
    fn raise(&mut self, r: Reach) {
        self.reach = self.reach.max(r);
    }

    fn under(&self, p: &Path) -> bool {
        self.fence.roots.iter().any(|r| p.starts_with(r))
            && !self.fence.own.iter().any(|o| p.starts_with(o))
    }

    fn holds(&self, p: &Path) -> bool {
        self.fence.roots.iter().any(|r| r.starts_with(p))
    }

    /// Puts in the variables of a word (`$x`, `${x}`, `%x%`, `~`).
    fn expand(&self, word: &str) -> Values {
        if word.contains(OPAQUE) {
            return None;
        }
        let home = self.fence.home.map(|h| h.to_string_lossy().into_owned());
        let mut outs = vec![String::new()];
        let chars: Vec<char> = word.chars().collect();
        let mut i = 0;
        if chars.first() == Some(&'~') && (chars.len() == 1 || chars[1] == '/') {
            outs = vec![home.clone()?];
            i = 1;
        }
        while i < chars.len() {
            let c = chars[i];
            let var = if c == '$' {
                let rest: String = chars[i + 1..].iter().collect();
                if let Some(inner) = rest.strip_prefix('{') {
                    let end = inner.find('}')?;
                    let name = &inner[..end];
                    if !is_name(name) {
                        return None;
                    }
                    i += end + 3;
                    Some(name.to_owned())
                } else {
                    let name: String = rest
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .collect();
                    if !is_name(&name) {
                        return None;
                    }
                    i += name.len() + 1;
                    Some(name)
                }
            } else if c == '%' && self.windows {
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
            let name = name.to_ascii_lowercase();
            let values: Vec<String> = match name.as_str() {
                "home" | "userprofile" => vec![home.clone()?],
                _ => self.vars.get(&name)?.clone(),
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

    /// Where a (variable-free) path text lands from each possible folder, with the wildcard
    /// part that follows its fixed folder. `None` when it is relative and a `cd` was lost.
    fn places(&self, text: &str) -> Option<Vec<(PathBuf, Vec<String>)>> {
        let cut = text.find(['*', '?', '[', '{']);
        let (fixed, wild) = match cut {
            Some(at) => {
                let dir_end = text[..at].rfind('/').map_or(0, |s| s + 1);
                (&text[..dir_end], &text[dir_end..])
            }
            None => (text, ""),
        };
        let wild: Vec<String> = wild
            .split('/')
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
            .collect();
        let fixed = unliteral(fixed).to_ascii_lowercase();
        if fixed.starts_with('/') || drive_path(&fixed) {
            return Some(vec![(lexical(Path::new(&fixed)), wild)]);
        }
        if self.lost || self.cwds.is_empty() {
            return None;
        }
        Some(
            self.cwds
                .iter()
                .map(|c| (lexical(&c.join(&fixed)), wild.clone()))
                .collect(),
        )
    }

    /// True when a wildcard after `fixed` can name the state root or something in it.
    fn wild_reaches(&self, fixed: &Path, wild: &[String]) -> bool {
        if wild.is_empty() {
            return false;
        }
        if wild.iter().any(|w| w == "..") {
            return true;
        }
        self.fence.roots.iter().any(|r| {
            let Ok(rest) = r.strip_prefix(fixed) else {
                return false;
            };
            let names: Vec<String> = rest
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            if names.is_empty() {
                // The wildcard is inside the root itself.
                return !self.fence.own.iter().any(|o| o.starts_with(fixed));
            }
            for (seg, name) in wild.iter().zip(&names) {
                if seg.contains("**") {
                    return true;
                }
                if !glob_match(seg, name) {
                    return false;
                }
            }
            true
        })
    }

    /// Checks one argument (or redirect target) of a program.
    fn arg(&mut self, word: &str, opener: bool, walker: bool, printer: bool) {
        let Some(values) = self.expand(word) else {
            if opener {
                self.raise(Reach::Ask);
            }
            return;
        };
        for value in values {
            let mut texts = vec![value.clone()];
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
                let absolute = text.starts_with('/') || drive_path(text);
                // Printing a path opens nothing: only an absolute one under the root counts,
                // as it always did, and a wildcard the shell expands into it.
                if printer && !absolute && !text.contains(['*', '?', '[']) {
                    continue;
                }
                let Some(places) = self.places(text) else {
                    if opener {
                        self.raise(Reach::Ask);
                    }
                    continue;
                };
                for (path, wild) in places {
                    // Into the data (or a wildcard that can match into it), or a recursive
                    // walk from a folder that holds it.
                    if self.under(&path)
                        || self.wild_reaches(&path, &wild)
                        || (walker && !printer && self.holds(&path))
                    {
                        self.raise(Reach::Refuse);
                    }
                }
            }
        }
    }

    fn command(&mut self, s: &Simple) {
        // Redirect targets are always opened.
        for (kind, target) in &s.redirects {
            match kind {
                Redirect::Here => {}
                Redirect::Fd if target == "-" || target.chars().all(|c| c.is_ascii_digit()) => {}
                _ => self.arg(target, true, false, false),
            }
        }
        let mut words: &[String] = &s.words;
        // Leading assignments set variables for what follows.
        while let Some((first, rest)) = words.split_first() {
            let Some((name, value)) = assignment(first) else {
                break;
            };
            match self.expand(value) {
                Some(v) => {
                    self.vars.insert(name.to_ascii_lowercase(), v);
                }
                None => {
                    self.vars.remove(&name.to_ascii_lowercase());
                }
            }
            // An assigned path is checked where it is used; a plain one is checked here too.
            self.arg(value, false, false, false);
            words = rest;
        }
        // Keywords and wrappers in front of the program.
        loop {
            let Some((first, rest)) = words.split_first() else {
                return;
            };
            match base_name(&first.to_ascii_lowercase()) {
                "if" | "then" | "else" | "elif" | "do" | "while" | "until" | "!" | "{" | "}"
                | "time" | "done" | "fi" | "esac" | "export" | "local" | "readonly" | "declare" => {
                    if matches!(
                        first.to_ascii_lowercase().as_str(),
                        "export" | "local" | "readonly" | "declare"
                    ) {
                        // `export X=~/.tamma`: assignments.
                        for w in rest {
                            if let Some((name, value)) = assignment(w) {
                                match self.expand(value) {
                                    Some(v) => {
                                        self.vars.insert(name.to_ascii_lowercase(), v);
                                    }
                                    None => {
                                        self.vars.remove(&name.to_ascii_lowercase());
                                    }
                                }
                                self.arg(value, false, false, false);
                            }
                        }
                        return;
                    }
                    words = rest;
                }
                w if WRAPPERS.contains(&w) => words = rest,
                "env" => {
                    words = rest;
                    while let Some((f, r)) = words.split_first() {
                        if f.starts_with('-') || assignment(f).is_some() {
                            if let Some((_, v)) = assignment(f) {
                                self.arg(v, false, false, false);
                            }
                            words = r;
                        } else {
                            break;
                        }
                    }
                }
                "timeout" => {
                    words = rest;
                    if let Some((f, r)) = words.split_first() {
                        if f.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                            words = r;
                        }
                    }
                }
                _ => break,
            }
        }
        let Some((program, args)) = words.split_first() else {
            return;
        };
        let Some(program) = self.expand(program).and_then(|v| v.into_iter().next()) else {
            // A program Tamma cannot name: what it opens is unknown.
            self.raise(Reach::Ask);
            for a in args {
                self.arg(a, true, false, false);
            }
            return;
        };
        let program = base_name(&unliteral(&program).to_ascii_lowercase()).to_owned();
        let program = program.trim_end_matches(".exe").to_owned();
        match program.as_str() {
            "for" => {
                // `for f in a b c`: f takes each word's values.
                if let [var, kw, values @ ..] = args {
                    let var = &var.to_ascii_lowercase();
                    if kw == "in" && is_name(var) {
                        let mut all = Vec::new();
                        let mut known = true;
                        for v in values {
                            match self.expand(v) {
                                Some(v) => all.extend(v),
                                None => known = false,
                            }
                        }
                        if known && all.len() <= MAX_CANDIDATES {
                            self.vars.insert(var.clone(), all);
                        } else {
                            self.vars.remove(var.as_str());
                        }
                        for v in values {
                            self.arg(v, false, false, false);
                        }
                    }
                }
                return;
            }
            "cd" | "pushd" | "set-location" | "sl" | "chdir" => {
                let target = args.iter().find(|a| !a.starts_with('-'));
                let Some(target) = target else {
                    if args.iter().any(|a| a == "-") {
                        self.lost = true;
                    } else if let Some(h) = self.fence.home {
                        self.cwds.push(h.to_path_buf());
                    }
                    return;
                };
                match self.expand(target).map(|v| {
                    v.iter()
                        .filter_map(|t| self.places(t))
                        .flatten()
                        .collect::<Vec<_>>()
                }) {
                    Some(places) if !places.is_empty() => {
                        for (p, wild) in places {
                            if self.under(&p) || self.wild_reaches(&p, &wild) {
                                self.raise(Reach::Refuse);
                            }
                            if wild.is_empty() {
                                self.cwds.push(p);
                            } else {
                                self.lost = true;
                            }
                        }
                    }
                    _ => self.lost = true,
                }
                return;
            }
            "xargs" => {
                // The paths come from its input: unknown. A reader behind it asks.
                let inner = args.iter().find(|a| !a.starts_with('-'));
                if inner.is_some_and(|p| {
                    let p = p.to_ascii_lowercase();
                    let p = base_name(&p);
                    READERS.contains(&p) || WALKERS.contains(&p)
                }) {
                    self.raise(Reach::Ask);
                }
                return;
            }
            "sh" | "bash" | "zsh" | "dash" | "ksh" | "powershell" | "pwsh" | "cmd" => {
                let script = args.iter().position(|a| {
                    matches!(
                        a.to_ascii_lowercase().as_str(),
                        "-c" | "/c" | "-command" | "-lc" | "-ic"
                    )
                });
                if let Some(at) = script {
                    match args.get(at + 1) {
                        Some(text) if self.depth < MAX_DEPTH && !text.contains(OPAQUE) => {
                            let inner = unliteral(text);
                            let mut nested = Walk {
                                fence: self.fence,
                                windows: self.windows,
                                cwds: self.cwds.clone(),
                                lost: self.lost,
                                vars: self.vars.clone(),
                                reach: Reach::Clear,
                                depth: self.depth + 1,
                            };
                            nested.run(&inner);
                            self.raise(nested.reach);
                        }
                        _ => self.raise(Reach::Ask),
                    }
                    return;
                }
            }
            _ => {}
        }
        let printer = PRINTERS.contains(&program.as_str());
        let walker =
            !printer && (WALKERS.contains(&program.as_str()) || recursive_flags(&program, args));
        let opener = !printer
            && (READERS.contains(&program.as_str()) || WALKERS.contains(&program.as_str()));
        for a in args {
            self.arg(a, opener, walker, printer);
        }
        // A walk with no folder starts where the command is.
        let walks_here = match program.as_str() {
            "rg" | "ag" | "ack" | "fd" | "find" | "tree" | "du" => true,
            "grep" | "egrep" | "fgrep" | "zgrep" | "ls" | "dir" | "get-childitem" | "gci" => walker,
            _ => false,
        };
        if walks_here && search_paths(&program, args).is_none() {
            if self.lost || self.cwds.is_empty() {
                self.raise(Reach::Ask);
            }
            for c in self.cwds.clone() {
                if self.under(&c) {
                    self.raise(Reach::Refuse);
                } else if self.holds(&c) {
                    self.raise(Reach::Ask);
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
            ] {
                text = replace_ci(&text, from, to);
            }
            text = text.replace('\\', "/");
        }
        for s in simple_commands(lex(&text, !self.windows)) {
            self.command(&s);
        }
    }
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

/// What `command`, run in `cwd`, does with Tamma's data (see the module docs).
pub(crate) fn reach(command: &str, cwd: Option<&Path>, fence: &Fence<'_>, windows: bool) -> Reach {
    let mut walk = Walk {
        fence,
        windows,
        cwds: cwd.map(Path::to_path_buf).into_iter().collect(),
        lost: false,
        vars: HashMap::new(),
        reach: Reach::Clear,
        depth: 0,
    };
    walk.run(command);
    walk.reach
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fence_parts() -> (Vec<PathBuf>, Vec<PathBuf>, PathBuf) {
        (
            vec![PathBuf::from("/home/u/.tamma")],
            vec![
                PathBuf::from("/home/u/.tamma/worktrees/r1"),
                PathBuf::from("/home/u/.tamma/workflows/runs/r1/evidence"),
            ],
            PathBuf::from("/home/u"),
        )
    }

    fn check(command: &str, cwd: &str) -> Reach {
        let (roots, own, home) = fence_parts();
        let fence = Fence {
            roots: &roots,
            own: &own,
            home: Some(&home),
        };
        reach(command, Some(Path::new(cwd)), &fence, false)
    }

    const WT: &str = "/home/u/.tamma/worktrees/r1";
    const PROJECT: &str = "/home/u/code/p";

    #[test]
    fn paths_a_program_opens_in_tammas_data_are_refused() {
        for (cmd, cwd) in [
            ("cat ~/.tamma/tamma.db", PROJECT),
            ("cat $HOME/.tamma/tamma.db", PROJECT),
            ("cat \"${HOME}\"/.tamma/tamma.db", PROJECT),
            ("cat ~/'.tamma'/tamma.db", PROJECT),
            ("cat ~/.ta\\mma/tamma.db", PROJECT),
            ("cat ../../tamma.db", WT),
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
            ("cp src/x ../r2/x", WT),
            ("grep -r secret ~", PROJECT),
            ("grep -rn secret /home", PROJECT),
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
    fn printing_or_listing_a_folder_above_is_not_refused() {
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
            ("rg foo", WT),
            ("find . -name '*.rs'", WT),
            ("for f in src/*.js; do echo \"== $f\"; cat \"$f\"; done", WT),
            ("npm test > /tmp/out.txt 2>&1; tail -5 /tmp/out.txt", WT),
            (
                "cat /home/u/.tamma/workflows/runs/r1/evidence/checks/a.txt",
                WT,
            ),
            (
                "cat > test/x.js <<'EOF'\nconst p = $HOME;\ncat $x\nEOF\nnode --test",
                WT,
            ),
            ("npm test 2>&1 | tail -3; echo \"exit $?\"", WT),
            ("export PATH=$HOME/.cargo/bin:$PATH && cargo test", WT),
        ] {
            assert_eq!(check(cmd, cwd), Reach::Clear, "{cmd}");
        }
    }

    #[test]
    fn paths_tamma_cannot_resolve_ask() {
        for (cmd, cwd) in [
            ("a=/home; cat $a$b", PROJECT),
            ("cat $SOME_FILE", PROJECT),
            ("cat $(cat list.txt)", PROJECT),
            ("cat `cat list.txt`", PROJECT),
            ("git ls-files | xargs cat", WT),
            ("rg secret", "/home/u"),
            ("grep -r secret", "/home/u"),
            ("cd ~ && rg secret", PROJECT),
            ("cd \"$X\" && cat a.txt", PROJECT),
            ("while read f; do cat \"$f\"; done < list.txt", PROJECT),
            ("sh -c \"$CMD\"", PROJECT),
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

    #[test]
    fn windows_spellings() {
        let roots = vec![PathBuf::from("c:/users/x/.tamma")];
        let own = vec![PathBuf::from("c:/users/x/.tamma/worktrees/r1")];
        let home = PathBuf::from("c:/users/x");
        let fence = Fence {
            roots: &roots,
            own: &own,
            home: Some(&home),
        };
        let wt = Path::new("c:/users/x/.tamma/worktrees/r1");
        let at = |c: &str| reach(c, Some(wt), &fence, true);
        for c in [
            r"type C:\Users\x\.tamma\tamma.db",
            r"Get-Content C:/USERS/X/.TAMMA/workflows/workflows.sqlite",
            r#"Get-Content "C:\Users\x\.tamma\environments.json""#,
            r"type %USERPROFILE%\.tamma\tamma.db",
            r"Get-Content $env:USERPROFILE\.tamma\tamma.db",
            r"type ..\..\tamma.db",
            r"Get-ChildItem -Recurse C:\Users\x",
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
        assert_eq!(at(r"type %SOMEFILE%"), Reach::Ask);
    }

    #[test]
    fn heredoc_bodies_and_comments_are_data() {
        let tokens = lex("cat > a <<'eof'\nrm -rf ~\neof\nls # cat ~/.tamma", true);
        let words: Vec<_> = simple_commands(tokens)
            .into_iter()
            .map(|s| s.words.join(" "))
            .collect();
        assert_eq!(words, ["cat", "ls"]);
    }
}
