//! Flattens a shell script into plain parts the matcher already classifies.
//!
//! Agents write ordinary scripts: heredocs (`cat > f <<'EOF'`, `python3 - <<'EOF'`), `for` loops
//! over a word list, `if`/`while`, `( … )` and `{ …; }` groups, `bash -c '…'`, and variables they
//! set a line earlier (`D=$(mktemp -d)`). The matcher's grammar fails closed on all of these. This
//! pass turns such a script into one list of simple commands joined by `;`, `&&`, `||` and `|`:
//!
//! - a heredoc body is data: it is dropped, and only `$(…)` / backquote substitutions in an
//!   unquoted body are kept as parts of their own. A shell reading a heredoc (`bash <<'EOF'`) or a
//!   literal `-c` script (`bash -c '…'`, `zsh -lc '…'`) gets that script flattened in place;
//! - a `for` loop runs its body once per listed word, with the loop variable replaced by the word;
//!   `while`, `until` and `if` keep every condition and branch (any of them may run);
//! - group and subshell brackets are removed; their commands stay, in order;
//! - every `$(…)` and backquote substitution becomes a part of its own. A substitution whose value
//!   is known (`$(mktemp …)`: a new path in the run's scratch folder; `$(pwd)`; `$(cat <<'EOF' …)`:
//!   the heredoc text) is also replaced by that value in its word;
//! - `NAME=value` on its own binds `NAME` for later words, but only at the top level of the script
//!   (not inside a branch, loop, group, `&&`/`||` chain or substitution, where it may not run) and
//!   only for a name no program reads from the environment (see [`assignment_is_local`]). Any
//!   other assignment, and every `export`, stays in the output for the matcher to judge.
//!   `$?`, `$!`, `$$` and `$#` become `0`. Any other variable stays as written, so the matcher
//!   treats it as an unknown path outside the folder.
//!
//! Anything this pass does not understand (`case`, functions, process substitution, unbalanced
//! quotes or brackets, a heredoc without its end line, too many parts) returns `None`, and the
//! command is classified as written, failing closed as before. Every part this pass emits is
//! classified by the matcher, which takes the highest level among the parts.

use std::collections::BTreeMap;
use std::path::Path;

/// Most words a loop may expand to before the pass gives up.
const MAX_LOOP_WORDS: usize = 64;
/// Most bytes of flattened output.
const MAX_OUTPUT: usize = 256 * 1024;
/// Deepest nesting of loops, groups, substitutions and inner shells.
const MAX_DEPTH: usize = 8;
/// More parts than this is left to the whole-command path and its own caps.
const MAX_PARTS: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    /// A word as written, quotes kept.
    Word(String),
    /// `&&`, `||`, `;`, `|`, `&`, `|&`.
    Op(&'static str),
    Newline,
    Open,
    Close,
    /// A redirection operator as written (`>`, `>>`, `2>&1`, `<`, `&>`, `2>`).
    Redir(String),
    /// A heredoc: whether its delimiter was quoted, and its body. `op` is where its `<<WORD`
    /// is written and `span` where its body and end line are, as byte ranges of the text.
    Heredoc {
        quoted: bool,
        body: String,
        op: (usize, usize),
        span: (usize, usize),
    },
    /// A here-string (`<<<`) and its word.
    HereString(String),
}

/// One simple command (or pipeline stage) and the operator joining it to the previous part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Part {
    pub sep: &'static str,
    pub text: String,
}

/// A flattened script: its parts, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Flat {
    pub parts: Vec<Part>,
}

impl Flat {
    /// The parts joined back into one command line.
    pub fn joined(&self) -> String {
        let mut out = String::new();
        for (i, p) in self.parts.iter().enumerate() {
            if i > 0 {
                out.push(' ');
                out.push_str(p.sep);
                out.push(' ');
            }
            out.push_str(&p.text);
        }
        out
    }
}

/// What one read of a script gives: a list the shell refuses, text the pass does not know, or
/// its parts.
pub(crate) enum Split {
    Malformed,
    Unread,
    Parts(Flat),
}

/// Lexes `command` once: refuses a list with a missing command, then flattens it.
pub(crate) fn split(command: &str, scratch: Option<&Path>, cwd: Option<&Path>) -> Split {
    let Some(toks) = lex(command) else {
        return Split::Unread;
    };
    if well_formed(&toks).is_none() {
        return Split::Malformed;
    }
    match flatten_toks(&toks, scratch, cwd) {
        Some(f) => Split::Parts(f),
        None => Split::Unread,
    }
}

/// Flattens `command`, or returns `None` when the script is outside what the pass knows.
/// `scratch` is the run's scratch folder (`TMPDIR`); `cwd` is where the command starts.
pub(crate) fn flatten(command: &str, scratch: Option<&Path>, cwd: Option<&Path>) -> Option<Flat> {
    flatten_toks(&lex(command)?, scratch, cwd)
}

/// A folder as a shell word may hold it. On Windows `\` becomes `/` (the same path there,
/// and one the shell reads the same way in every quoting); elsewhere it is unchanged.
fn shell_spelling(p: &Path) -> String {
    let s = p.to_string_lossy();
    if cfg!(windows) {
        s.replace('\\', "/")
    } else {
        s.into_owned()
    }
}

fn flatten_toks(toks: &[Tok], scratch: Option<&Path>, cwd: Option<&Path>) -> Option<Flat> {
    let mut st = State {
        vars: BTreeMap::new(),
        tmp_overridden: false,
        scratch: scratch.map(shell_spelling),
        cwd: cwd.map(shell_spelling),
        temp_seq: 0,
        out_len: 0,
        cond: 0,
        chain: 0,
        next_and: false,
        cd_chain: false,
        sure_cd: false,
        negated: false,
        newline_value: false,
    };
    let mut parts = Vec::new();
    st.seq(toks, 0, &mut parts)?;
    if parts.is_empty() || parts.len() > MAX_PARTS {
        return None;
    }
    Some(Flat { parts })
}

/// Whether a standalone `NAME=value` (not exported) or `read NAME` target can only matter through
/// later `$NAME` words. Only a script's own kind of name qualifies (an allowlist: lowercase, or
/// uppercase of at most four characters), and never a POSIX/bash/zsh special or tied parameter or
/// environment variable (checked case-insensitively for exact names and loader/shell prefixes),
/// nor one already set in this process's environment (it may be exported to the agent's shell).
pub fn assignment_is_local(name: &str) -> bool {
    // Checked case-insensitively so lowercase zsh tied/special parameters (`path`, `fpath`,
    // `cdpath`, `manpath`, `mailpath`, `module_path`, `infopath`, `psvar`, `watch`, `signals`,
    // `status`, `pipestatus`, `argv`, `reply`, `prompt`, `nullcmd`, `*_functions`, etc.) are
    // rejected alongside their uppercase counterparts.
    const EXACT_CI: &[&str] = &[
        "PATH",
        "IFS",
        "CDPATH",
        "HOME",
        "PWD",
        "OLDPWD",
        "ENV",
        "BASH_ENV",
        "SHELLOPTS",
        "BASHOPTS",
        "PS1",
        "PS2",
        "PS3",
        "PS4",
        "RPS1",
        "RPS2",
        "PROMPT",
        "RPROMPT",
        "PROMPT2",
        "PROMPT3",
        "PROMPT4",
        "SPROMPT",
        "PSVAR",
        "GLOBIGNORE",
        "PROMPT_COMMAND",
        "TMPDIR",
        "TMP",
        "TEMP",
        "SHELL",
        "EDITOR",
        "VISUAL",
        "PAGER",
        "MANPAGER",
        "ZDOTDIR",
        "MANPATH",
        "INFOPATH",
        "MODULE_PATH",
        "CLASSPATH",
        "PERL5LIB",
        "PYTHONPATH",
        "PYTHONSTARTUP",
        "RIPGREP_CONFIG_PATH",
        "FPATH",
        "HISTFILE",
        "HISTCHARS",
        "HISTSIZE",
        "SAVEHIST",
        "MAIL",
        "MAILPATH",
        "MAILCHECK",
        "BROWSER",
        "USER",
        "LOGNAME",
        "TERMINFO",
        "INPUTRC",
        "CC",
        "CXX",
        "LD",
        "AR",
        "MAKE",
        "MAKEFLAGS",
        "GNUMAKEFLAGS",
        "BUNDLE_GEMFILE",
        "GEM_HOME",
        "GEM_PATH",
        "RUBYOPT",
        "RUBYLIB",
        "NODE_OPTIONS",
        "NODE_PATH",
        "JAVA_TOOL_OPTIONS",
        "_JAVA_OPTIONS",
        "JDK_JAVA_OPTIONS",
        "EXECIGNORE",
        "FIGNORE",
        "HOSTFILE",
        "TIMEFORMAT",
        "TIMEFMT",
        "TMOUT",
        "GLOBSORT",
        "FUNCNEST",
        "OPTIND",
        "OPTARG",
        "OPTERR",
        "REPLY",
        "COLUMNS",
        "LINES",
        "RANDOM",
        "SRANDOM",
        "SECONDS",
        "LINENO",
        "SHLVL",
        "SUBSHLVL",
        "UID",
        "EUID",
        "GID",
        "EGID",
        "PPID",
        "USERNAME",
        "ERRNO",
        "ERRNUM",
        "ZERRNO",
        "WATCH",
        "WATCHFMT",
        "SIGNALS",
        "STATUS",
        "PIPESTATUS",
        "ARGC",
        "ARGV",
        "ARGV0",
        "EPOCHSECONDS",
        "EPOCHREALTIME",
        "EPOCHTIME",
        "HISTCMD",
        "TRY_BLOCK_ERROR",
        "TRY_BLOCK_INTERRUPT",
        "OSTYPE",
        "MACHTYPE",
        "VENDOR",
        "CPUTYPE",
        "TTYIDLE",
        "BASHPID",
        "FUNCNAME",
        "GROUPS",
        "COPROC",
        "MAPFILE",
        "FCEDIT",
        "STTY",
        "TMPPREFIX",
        "CORRECT_IGNORE",
        "CORRECT_IGNORE_FILE",
        "HISTORY_IGNORE",
        "REPORTMEMORY",
        "POSTEDIT",
        "NULLCMD",
        "READNULLCMD",
        "KEYTIMEOUT",
        "LISTMAX",
        "LOGCHECK",
        "REPORTTIME",
        "WORDCHARS",
        "PRECMD_FUNCTIONS",
        "PREEXEC_FUNCTIONS",
        "CHPWD_FUNCTIONS",
        "PERIODIC_FUNCTIONS",
        "ZSHEXIT_FUNCTIONS",
        "ZSHADDHISTORY_FUNCTIONS",
        "COMMANDS",
        "FUNCTIONS",
        "BUILTINS",
        "ALIASES",
        "GALIASES",
        "SALIASES",
        "DIS_ALIASES",
        "DIS_BUILTINS",
        "DIS_FUNCTIONS",
        "DIS_GALIASES",
        "DIS_RESWORDS",
        "DIS_SALIASES",
        "OPTIONS",
        "PARAMETERS",
        "MODULES",
        "RESWORDS",
        "HISTORY",
        "HISTORYWORDS",
        "DIRSTACK",
        "NAMEDDIRS",
        "USERDIRS",
        "JOBDIRS",
        "JOBSTATES",
        "JOBTEXTS",
        "FUNCTRACE",
        "FUNCSTACK",
        "FUNCFILETRACE",
        "FUNCSOURCETRACE",
        "WIDGETS",
        "KEYMAPS",
        "REGION_HIGHLIGHT",
        "ZLE_STATE",
    ];
    // Underscore-delimited or unambiguous loader/shell/proxy prefixes checked case-insensitively.
    const PREFIX_CI: &[&str] = &[
        "LD_",
        "DYLD_",
        "BASH_",
        "ZSH_",
        "GIT_",
        "NODE_",
        "NPM_",
        "YARN_",
        "PNPM_",
        "BUN_",
        "DENO_",
        "PIP_",
        "UV_",
        "POETRY_",
        "SSH_",
        "AWS_",
        "GOOGLE_",
        "AZURE_",
        "XDG_",
        "LS_",
        "SSL_",
        "REQUESTS_",
        "LC_",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
    ];
    const PREFIX: &[&str] = &[
        "GIT_",
        "NODE_",
        "NPM_",
        "npm_",
        "YARN_",
        "PNPM_",
        "BUN_",
        "DENO_",
        "PYTHON",
        "PIP_",
        "UV_",
        "POETRY_",
        "CONDA",
        "VIRTUAL_ENV",
        "LD_",
        "DYLD_",
        "RUST",
        "CARGO",
        "GO",
        "SSH_",
        "GNUPG",
        "GPG",
        "AWS_",
        "GOOGLE_",
        "GCLOUD",
        "AZURE_",
        "KUBE",
        "DOCKER",
        "HTTP",
        "HTTPS",
        "ALL_PROXY",
        "NO_PROXY",
        "http",
        "https",
        "all_proxy",
        "no_proxy",
        "XDG_",
        "LESS",
        "CURL",
        "WGET",
        "GREP",
        "LS_",
        "BASH",
        "ZSH",
        "SUDO",
        "TAMMA",
        "CLAUDE",
        "ANTHROPIC",
        "OPENAI",
        "CODEX",
        "GEMINI",
        "MAVEN",
        "GRADLE",
        "JAVA",
        "PERL",
        "LUA",
        "PHP",
        "COMPOSER",
        "DOTNET",
        "NUGET",
        "HOMEBREW",
        "OPENSSL",
        "SSL_",
        "REQUESTS_",
        "NIX",
        "TERM",
        "LC_",
        "LANG",
    ];
    // Allowlist first: a script's own names are lowercase (`f`, `out_dir`) or short uppercase
    // (`B`, `OUT`, `PORT`). Longer uppercase names are left to the environment.
    let lower = name
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b == b'_')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    let short_upper = (1..=4).contains(&name.len())
        && name.as_bytes()[0].is_ascii_uppercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
    if !(lower || short_upper) {
        return false;
    }
    let upper = name.to_ascii_uppercase();
    !EXACT_CI.contains(&upper.as_str())
        && !PREFIX_CI.iter().any(|p| upper.starts_with(p))
        && !PREFIX.iter().any(|p| name.starts_with(p))
        && std::env::var_os(name).is_none()
}

fn is_op_byte(b: u8) -> bool {
    matches!(b, b';' | b'&' | b'|' | b'(' | b')' | b'<' | b'>' | b'\n')
}

/// True when every backslash-newline in the text is a plain line continuation: right after a
/// space or tab, so removing it joins no characters. A shell deletes `\<newline>` before it
/// expands anything (in double quotes, in a word, in an unquoted heredoc body), so
/// `"$\<newline>(id)"` is `$(id)`. Any other one, wherever it sits (quotes and heredoc bodies
/// are not told apart here), leaves the text unread (#320, third review H1).
fn continuations_ok(src: &str) -> bool {
    let b = src.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' {
            if b.get(i + 1) == Some(&b'\n') && !(i > 0 && matches!(b[i - 1], b' ' | b'\t')) {
                return false;
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    true
}

/// Splits a script into tokens, reading heredoc bodies after the line that names them.
fn lex(src: &str) -> Option<Vec<Tok>> {
    lex_with(src, true)
}

/// [`lex`], refusing a comment unless `comments` is set.
fn lex_with(src: &str, comments: bool) -> Option<Vec<Tok>> {
    if !continuations_ok(src) {
        return None;
    }
    let b = src.as_bytes();
    let mut i = 0;
    let mut toks = Vec::new();
    let mut pending: Vec<(usize, String, bool, bool)> = Vec::new();
    let mut at_word_start = true;
    while i < b.len() {
        let c = b[i];
        match c {
            b' ' | b'\t' => {
                i += 1;
                at_word_start = true;
            }
            // A control byte (`\r` included) is a word character to the shell but hides text
            // from a reader: outside this pass.
            c if c < 0x20 && c != b'\n' || c == 0x7f => return None,
            b'\\' if b.get(i + 1) == Some(&b'\n') => {
                i += 2;
                at_word_start = true;
            }
            b'#' if at_word_start => {
                if !comments {
                    return None;
                }
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'\n' => {
                i += 1;
                toks.push(Tok::Newline);
                at_word_start = true;
                for (idx, delim, strip, quoted) in std::mem::take(&mut pending) {
                    let (body, next) = read_heredoc(src, i, &delim, strip, quoted)?;
                    if let Tok::Heredoc {
                        body: slot, span, ..
                    } = &mut toks[idx]
                    {
                        *slot = body;
                        *span = (i, next);
                    }
                    i = next;
                }
            }
            b'&' | b'|' | b';' => {
                let two = &b[i..(i + 2).min(b.len())];
                let op: &'static str = match two {
                    b"&&" => "&&",
                    b"||" => "||",
                    b";;" | b";&" => return None,
                    // `|&` also pipes stderr: outside this pass.
                    b"|&" => return None,
                    b"&>" => {
                        let len = if b.get(i + 2) == Some(&b'>') { 3 } else { 2 };
                        toks.push(Tok::Redir(src[i..i + len].to_owned()));
                        i += len;
                        at_word_start = true;
                        continue;
                    }
                    _ => match c {
                        b'&' => "&",
                        b'|' => "|",
                        _ => ";",
                    },
                };
                i += op.len();
                toks.push(Tok::Op(op));
                at_word_start = true;
            }
            b'(' => {
                i += 1;
                toks.push(Tok::Open);
                at_word_start = true;
            }
            b')' => {
                i += 1;
                toks.push(Tok::Close);
                at_word_start = true;
            }
            b'<' | b'>' => {
                // Process substitution is outside this pass.
                if b.get(i + 1) == Some(&b'(') {
                    return None;
                }
                if b[i..].starts_with(b"<<<") {
                    i += 3;
                    while i < b.len() && matches!(b[i], b' ' | b'\t') {
                        i += 1;
                    }
                    let (w, next) = read_word(src, i)?;
                    if w.is_empty() {
                        return None;
                    }
                    toks.push(Tok::HereString(w));
                    i = next;
                } else if b[i..].starts_with(b"<<") {
                    let op_start = i;
                    i += 2;
                    let strip = b.get(i) == Some(&b'-');
                    if strip {
                        i += 1;
                    }
                    while i < b.len() && matches!(b[i], b' ' | b'\t') {
                        i += 1;
                    }
                    let (w, next) = read_word(src, i)?;
                    let (delim, quoted) = heredoc_delim(&w)?;
                    pending.push((toks.len(), delim, strip, quoted));
                    toks.push(Tok::Heredoc {
                        quoted,
                        body: String::new(),
                        op: (op_start, next),
                        span: (next, next),
                    });
                    i = next;
                } else {
                    let start = i;
                    i += 1;
                    if b.get(i) == Some(&b'>') || (c == b'>' && b.get(i) == Some(&b'|')) {
                        i += 1;
                    }
                    if b.get(i) == Some(&b'&') {
                        i += 1;
                        while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'-') {
                            i += 1;
                        }
                    }
                    if b.get(i) == Some(&b'(') {
                        return None;
                    }
                    toks.push(Tok::Redir(src[start..i].to_owned()));
                }
                at_word_start = true;
            }
            _ => {
                if c.is_ascii_digit() && at_word_start {
                    let mut j = i;
                    while j < b.len() && b[j].is_ascii_digit() {
                        j += 1;
                    }
                    if j < b.len() && matches!(b[j], b'<' | b'>') && !b[j..].starts_with(b"<<") {
                        let start = i;
                        i = j + 1;
                        if b.get(i) == Some(&b'>') {
                            i += 1;
                        }
                        if b.get(i) == Some(&b'&') {
                            i += 1;
                            while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'-') {
                                i += 1;
                            }
                        }
                        toks.push(Tok::Redir(src[start..i].to_owned()));
                        continue;
                    }
                }
                let (w, next) = read_word(src, i)?;
                if w.is_empty() {
                    return None;
                }
                toks.push(Tok::Word(w));
                i = next;
                at_word_start = false;
            }
        }
    }
    if !pending.is_empty() {
        return None;
    }
    Some(toks)
}

/// A heredoc delimiter word: its text after the shell's quote removal, and whether any of it
/// was quoted. The shell ends the body at a line that is exactly this text, so it must be
/// read exactly as the shell reads it (#376 review): `<<'EO"F'` ends at `EO"F`, not `EOF`.
///
/// - `'…'`: every character up to the next `'` is itself.
/// - `\c` outside quotes: `c` itself.
/// - `"…"`: every character up to the next `"` is itself; a `\`, `$` or backquote inside
///   (an escape or an expansion) is refused.
/// - Anything else is itself.
///
/// A delimiter with a line break, a carriage return, `$`, a backquote, a parenthesis or a NUL anywhere,
/// or an empty one, is refused: the script is then not read here and fails closed.
fn heredoc_delim(word: &str) -> Option<(String, bool)> {
    let mut delim = String::new();
    let mut quoted = false;
    let mut chars = word.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                quoted = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => delim.push(c),
                    }
                }
            }
            '"' => {
                quoted = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' | '$' | '`' => return None,
                        c => delim.push(c),
                    }
                }
            }
            '\\' => {
                quoted = true;
                delim.push(chars.next()?);
            }
            c => delim.push(c),
        }
    }
    if delim.is_empty() || delim.contains(['$', '`', '(', ')', '\n', '\r', '\0']) {
        return None;
    }
    Some((delim, quoted))
}

/// Reads the heredoc body that starts at `start`, up to the line that is exactly `delim`.
fn read_heredoc(
    src: &str,
    start: usize,
    delim: &str,
    strip: bool,
    quoted: bool,
) -> Option<(String, usize)> {
    let mut pos = start;
    let mut body = String::new();
    loop {
        if pos > src.len() {
            return None;
        }
        let end = src[pos..].find('\n').map_or(src.len(), |n| pos + n);
        let line = &src[pos..end];
        let cmp = if strip {
            line.trim_start_matches('\t')
        } else {
            line
        };
        // A carriage return makes the end line differ by shell (bash keeps it as text, so
        // `EOF\r` does not end the body): not read here.
        if cmp.contains(['\r', '\0']) {
            return None;
        }
        if cmp == delim {
            return Some((body, (end + 1).min(src.len())));
        }
        if end >= src.len() {
            return None;
        }
        // An unquoted body can join a continued line before testing the delimiter.
        // Leave that form unread so physical and logical end lines cannot disagree.
        if !quoted && line.bytes().rev().take_while(|b| *b == b'\\').count() % 2 == 1 {
            return None;
        }
        body.push_str(line);
        body.push('\n');
        pos = end + 1;
    }
}

/// Reads one word as written: quotes, escapes, `$(…)`, `${…}` and backquotes kept whole.
fn read_word(src: &str, start: usize) -> Option<(String, usize)> {
    let b = src.as_bytes();
    let mut i = start;
    while i < b.len() {
        match b[i] {
            b' ' | b'\t' | b'\r' => break,
            c if is_op_byte(c) => break,
            b'\\' => i += 2,
            b'\'' => {
                i += 1;
                while i < b.len() && b[i] != b'\'' {
                    i += 1;
                }
                if i >= b.len() {
                    return None;
                }
                i += 1;
            }
            b'"' => i = skip_double(src, i + 1)?,
            b'`' => i = skip_backquote(b, i + 1)?,
            b'$' if b.get(i + 1) == Some(&b'(') => i = skip_paren(src, i + 2)?,
            b'$' if b.get(i + 1) == Some(&b'{') => {
                let close = src[i..].find('}')?;
                i += close + 1;
            }
            b'$' if b.get(i + 1) == Some(&b'\'') => {
                i += 2;
                while i < b.len() && b[i] != b'\'' {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                if i >= b.len() {
                    return None;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    let end = i.min(b.len());
    Some((src[start..end].to_owned(), end))
}

fn skip_backquote(b: &[u8], mut i: usize) -> Option<usize> {
    while i < b.len() && b[i] != b'`' {
        if b[i] == b'\\' {
            i += 1;
        }
        i += 1;
    }
    (i < b.len()).then_some(i + 1)
}

/// Index just past the `"` closing a double-quoted string whose contents start at `i`.
fn skip_double(src: &str, mut i: usize) -> Option<usize> {
    let b = src.as_bytes();
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'"' => return Some(i + 1),
            b'$' if b.get(i + 1) == Some(&b'(') => i = skip_paren(src, i + 2)?,
            b'`' => i = skip_backquote(b, i + 1)?,
            _ => i += 1,
        }
    }
    None
}

/// Index just past the `)` closing a `$(` whose contents start at `i`. Heredocs inside are
/// skipped whole, so their text (apostrophes, brackets) never unbalances the scan.
fn skip_paren(src: &str, mut i: usize) -> Option<usize> {
    let b = src.as_bytes();
    let mut depth = 1;
    let mut pending: Vec<(String, bool, bool)> = Vec::new();
    while i < b.len() {
        match b[i] {
            b'\\' => i += 1,
            b'\'' => {
                i += 1;
                while i < b.len() && b[i] != b'\'' {
                    i += 1;
                }
            }
            b'"' => {
                i = skip_double(src, i + 1)?;
                continue;
            }
            b'`' => {
                i = skip_backquote(b, i + 1)?;
                continue;
            }
            b'<' if b[i..].starts_with(b"<<") && !b[i..].starts_with(b"<<<") => {
                i += 2;
                let strip = b.get(i) == Some(&b'-');
                if strip {
                    i += 1;
                }
                while i < b.len() && matches!(b[i], b' ' | b'\t') {
                    i += 1;
                }
                let (w, next) = read_word(src, i)?;
                let (delim, quoted) = heredoc_delim(&w)?;
                pending.push((delim, strip, quoted));
                i = next;
                continue;
            }
            b'\n' if !pending.is_empty() => {
                let mut pos = i + 1;
                for (delim, strip, quoted) in std::mem::take(&mut pending) {
                    let (_, next) = read_heredoc(src, pos, &delim, strip, quoted)?;
                    pos = next;
                }
                i = pos;
                continue;
            }
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// The literal value of a word with no expansion left, quotes removed.
fn literal(word: &str) -> Option<String> {
    let b = word.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\'' => {
                let end = word[i + 1..].find('\'')? + i + 1;
                out.push_str(&word[i + 1..end]);
                i = end + 1;
            }
            b'$' if b.get(i + 1) == Some(&b'\'') => {
                let (text, end) = ansi_c(word, i + 2)?;
                out.push_str(&text);
                i = end;
            }
            b'"' => {
                let mut j = i + 1;
                while j < b.len() && b[j] != b'"' {
                    match b[j] {
                        // `$` that starts no expansion (`"^$"`, `"$ 5"`, `"a$\\|b"`) is
                        // itself. Before a backslash-newline it is not: the two go, and the `$`
                        // meets what follows them.
                        b'$' if !b.get(j + 1).is_some_and(|n| {
                            n.is_ascii_alphanumeric()
                                || b"_{(?$!#*@-".contains(n)
                                || *n == b'\\' && b.get(j + 2) == Some(&b'\n')
                        }) => {}
                        b'$' | b'`' => return None,
                        // A backslash-newline is a line continuation: both go.
                        b'\\' if j + 1 < b.len() && b"$`\"\\\n".contains(&b[j + 1]) => {
                            if b[j + 1] != b'\n' {
                                out.push(b[j + 1] as char);
                            }
                            j += 2;
                            continue;
                        }
                        _ => {}
                    }
                    let ch = word[j..].chars().next()?;
                    out.push(ch);
                    j += ch.len_utf8();
                }
                if j >= b.len() {
                    return None;
                }
                i = j + 1;
            }
            b'\\' => {
                let ch = word.get(i + 1..)?.chars().next()?;
                if ch != '\n' {
                    out.push(ch);
                }
                i += 1 + ch.len_utf8();
            }
            b'$' | b'`' | b'*' | b'?' | b'[' | b'{' | b'~' => return None,
            _ => {
                let ch = word[i..].chars().next()?;
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    Some(out)
}

/// Decodes the body of an ANSI-C `$'…'` string starting at `start` (just past the quote):
/// the text and the index after the closing quote. Unknown escapes, and bytes that are not
/// UTF-8, give `None`.
fn ansi_c(word: &str, start: usize) -> Option<(String, usize)> {
    let b = word.as_bytes();
    let mut bytes = Vec::new();
    let mut j = start;
    loop {
        match *b.get(j)? {
            b'\'' => break,
            b'\\' => {
                let e = *b.get(j + 1)?;
                j += 2;
                match e {
                    b'n' => bytes.push(b'\n'),
                    b't' => bytes.push(b'\t'),
                    b'r' => bytes.push(b'\r'),
                    b'\\' | b'\'' | b'"' | b'?' => bytes.push(e),
                    b'x' => {
                        let hex: String = word[j..]
                            .chars()
                            .take(2)
                            .take_while(char::is_ascii_hexdigit)
                            .collect();
                        if hex.is_empty() {
                            return None;
                        }
                        bytes.push(u8::from_str_radix(&hex, 16).ok()?);
                        j += hex.len();
                    }
                    _ => return None,
                }
            }
            c => {
                bytes.push(c);
                j += 1;
            }
        }
    }
    let text = String::from_utf8(bytes).ok()?;
    // A NUL ends the argument in the real command; refuse rather than guess.
    (!text.contains('\0')).then_some((text, j + 1))
}

/// Quotes a literal value for the shell.
fn quote(value: &str) -> String {
    // A leading `=` is zsh's `=cmd` path expansion, so such a word is quoted.
    if !value.is_empty()
        && !value.starts_with('=')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"./_-+=:,@%".contains(&b))
    {
        value.to_owned()
    } else if value.contains('\'') && !value.contains(['"', '$', '`', '\\', '!']) {
        format!("\"{value}\"")
    } else {
        // A single quote is closed, written as `"'"`, and reopened: no backslash outside quotes.
        format!("'{}'", value.replace('\'', r#"'"'"'"#))
    }
}

/// Shell variables whose value is always a number: exit statuses (`?`, `PIPESTATUS[N]`), process
/// ids, counters and user ids. Anything else may hold a path and stays as written.
fn numeric_shell_var(name: &str) -> bool {
    let index = |n: &str| {
        n.strip_prefix('[')
            .and_then(|r| r.strip_suffix(']'))
            .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
    };
    matches!(
        name,
        "?" | "!"
            | "$"
            | "#"
            | "PIPESTATUS"
            | "LINENO"
            | "RANDOM"
            | "SECONDS"
            | "BASHPID"
            | "PPID"
            | "UID"
            | "EUID"
    ) || name.strip_prefix("PIPESTATUS").is_some_and(index)
}

/// The `$(…)` and backquote substitutions in a word or heredoc body, outside single quotes.
fn substitutions(text: &str) -> Option<Vec<String>> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    while i < b.len() {
        match b[i] {
            b'\\' if !in_single => i += 2,
            b'\'' if !in_double => {
                in_single = !in_single;
                i += 1;
            }
            b'"' if !in_single => {
                in_double = !in_double;
                i += 1;
            }
            b'$' if !in_single && b.get(i + 1) == Some(&b'(') => {
                let end = skip_paren(text, i + 2)?;
                out.push(text[i + 2..end - 1].to_owned());
                i = end;
            }
            b'`' if !in_single => {
                let end = skip_backquote(b, i + 1)?;
                out.push(text[i + 1..end - 1].to_owned());
                i = end;
            }
            _ => i += 1,
        }
    }
    Some(out)
}

/// Like [`substitutions`], for a heredoc body: quotes there are text, not quoting.
fn body_substitutions(text: &str) -> Option<Vec<String>> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'$' if b.get(i + 1) == Some(&b'(') => {
                let end = skip_paren(text, i + 2)?;
                out.push(text[i + 2..end - 1].to_owned());
                i = end;
            }
            b'`' => {
                let end = skip_backquote(b, i + 1)?;
                out.push(text[i + 1..end - 1].to_owned());
                i = end;
            }
            _ => i += 1,
        }
    }
    Some(out)
}

/// A bound variable's value: literal text (quoted when written back), or a word kept as written
/// (a glob or expansion from a loop list), written back unquoted so it keeps its meaning.
#[derive(Debug, Clone)]
enum Value {
    Literal(String),
    Raw(String),
}

struct State {
    vars: BTreeMap<String, Value>,
    /// Set once the script assigns, exports or unsets `TMPDIR`, `TMP` or `TEMP`: from then on
    /// they no longer mean the run's scratch folder.
    tmp_overridden: bool,
    scratch: Option<String>,
    cwd: Option<String>,
    temp_seq: usize,
    out_len: usize,
    /// Above zero inside a branch, loop body, group, chain, substitution or inner shell: code there
    /// may not run, so an assignment there unbinds its name instead of binding it.
    cond: usize,
    /// How much of `cond` comes from `&&`/`||`/`|` chains alone.
    chain: usize,
    /// Whether the part being flattened is followed by `&&`.
    next_and: bool,
    /// Set after a literal `cd`: `cwd` holds only while the `&&` chain after it lasts.
    cd_chain: bool,
    /// Set after a literal `cd` that is the line's first part, outside any branch, into a folder
    /// that exists and can be entered: the part right after its `&&` runs as surely as the `cd`.
    sure_cd: bool,
    /// Set by `!` for the command after it: its exit status is turned around, so a `cd` there
    /// that succeeds stops the `&&` chain after it.
    negated: bool,
    /// Set when the word being expanded took a value with a line break (written as a space).
    newline_value: bool,
}

impl State {
    fn push(&mut self, parts: &mut Vec<Part>, sep: &'static str, text: String) -> Option<()> {
        self.out_len += text.len() + 4;
        if self.out_len > MAX_OUTPUT {
            return None;
        }
        // `cd DIR` with a literal DIR, outside any branch, moves `$PWD`; anything else that may
        // change directory makes it unknown.
        let words: Vec<&str> = text.split(' ').collect();
        let plain_chain = self.cond == self.chain && self.next_and && matches!(sep, ";" | "&&");
        if let (true, ["cd", dir]) = (plain_chain, words.as_slice()) {
            let dir = literal(dir).filter(|d| !d.starts_with(['-', '~']) && !d.is_empty());
            self.cwd = match (dir, self.cwd.take()) {
                (Some(d), _) if d.starts_with('/') => Some(d),
                (Some(d), Some(cwd)) => Some(format!("{}/{d}", cwd.trim_end_matches('/'))),
                _ => None,
            };
            // Only what the `&&` chain after it runs is known to run there.
            self.cd_chain = true;
            // Sure only as the line's first part (nothing before it can remove, move or lock the
            // folder) into a folder that is there and can be entered: looking up `.` in it
            // needs search permission, as `cd` does; listing it needs only read.
            self.sure_cd = self.cond == 0
                && !self.negated
                && parts.is_empty()
                && self.cwd.as_deref().is_some_and(|d| {
                    std::fs::read_dir(d).is_ok()
                        && std::fs::symlink_metadata(Path::new(d).join(".")).is_ok()
                });
        } else if text
            .split(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')'))
            .map(|w| w.trim_matches(['\'', '"']))
            .any(|w| matches!(w.rsplit('/').next(), Some("cd" | "pushd" | "popd")))
        {
            self.cwd = None;
        }
        parts.push(Part { sep, text });
        Some(())
    }

    /// A script that sets or unsets one of the names this pass resolves itself stops resolving it.
    fn overrides(&mut self, name: &str) {
        match name {
            "TMPDIR" | "TMP" | "TEMP" => self.tmp_overridden = true,
            "PWD" => self.cwd = None,
            _ => {}
        }
    }

    /// A new path in the run's scratch folder, as `mktemp` would make it.
    fn temp_path(&mut self) -> Option<String> {
        let dir = self.scratch.clone()?;
        self.temp_seq += 1;
        Some(format!(
            "{}/tmp.tamma{}",
            dir.trim_end_matches('/'),
            self.temp_seq
        ))
    }

    /// The value of a substitution the pass knows: `mktemp …` (no template path or `-p`), `pwd`,
    /// and `cat` of a heredoc with no expansion in it.
    fn known_substitution(&mut self, inner: &str) -> Option<String> {
        let toks = lex(inner.trim())?;
        let toks: Vec<&Tok> = toks.iter().filter(|t| **t != Tok::Newline).collect();
        let words: Vec<&str> = toks
            .iter()
            .filter_map(|t| match t {
                Tok::Word(w) => Some(w.as_str()),
                _ => None,
            })
            .collect();
        match words.first().copied() {
            Some("mktemp")
                if toks.len() == words.len()
                    && words[1..].iter().all(|w| {
                        literal(w).is_some_and(|l| {
                            (l.starts_with('-') || !l.contains('/'))
                                && !l.starts_with("-p")
                                && !l.starts_with("--tmpdir")
                        })
                    }) =>
            {
                self.temp_path()
            }
            Some("pwd") if toks.len() == 1 => self.cwd.clone(),
            Some("cat") if words.len() == 1 && toks.len() == 2 => match toks[1] {
                Tok::Heredoc { quoted, body, .. } => {
                    let plain = *quoted || !body.contains(['$', '`', '\\']);
                    plain.then(|| body.trim_end_matches('\n').to_owned())
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// Replaces bound variables, special parameters and known substitutions in a word, outside
    /// single quotes.
    fn expand(&mut self, word: &str) -> String {
        let b = word.as_bytes();
        let mut out = String::with_capacity(word.len());
        let mut i = 0;
        let mut in_single = false;
        let mut in_double = false;
        while i < b.len() {
            let c = b[i];
            if c == b'\'' && !in_double {
                in_single = !in_single;
            } else if c == b'"' && !in_single {
                in_double = !in_double;
            } else if c == b'\\' && !in_single && i + 1 < b.len() {
                // The escaped character is kept whole: it may be several bytes (`\é`).
                let n = word
                    .get(i + 1..)
                    .and_then(|s| s.chars().next())
                    .map_or(1, char::len_utf8);
                out.push_str(word.get(i..i + 1 + n).unwrap_or_default());
                i += 1 + n;
                continue;
            } else if c == b'$' && !in_single && b.get(i + 1) == Some(&b'(') {
                if let Some(end) = skip_paren(word, i + 2) {
                    let inner = &word[i + 2..end - 1];
                    let known = self.known_substitution(inner);
                    if known.as_ref().is_some_and(|v| v.contains(['\n', '\r'])) {
                        self.newline_value = true;
                    }
                    match known.and_then(|v| substitute(&Value::Literal(v), in_double)) {
                        Some(text) => out.push_str(&text),
                        None => out.push_str(&word[i..end]),
                    }
                    i = end;
                    continue;
                }
            } else if c == b'$' && !in_single {
                if let Some(&n) = b.get(i + 1) {
                    if matches!(n, b'?' | b'!' | b'$' | b'#') {
                        out.push_str(NUMBER_SENTINEL);
                        i += 2;
                        continue;
                    }
                }
                let (name, len) = if b.get(i + 1) == Some(&b'{') {
                    match word[i + 2..].find('}') {
                        Some(end) => (&word[i + 2..i + 2 + end], end + 3),
                        None => ("", 0),
                    }
                } else {
                    let n = word[i + 1..]
                        .bytes()
                        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                        .count();
                    (&word[i + 1..i + 1 + n], n + 1)
                };
                // A shell variable that only ever holds a number (`${PIPESTATUS[0]}`, `${?}`,
                // `$LINENO`) reads no file. As text it is harmless; as a path its value is not
                // known, so it becomes a name outside the run folder that no path check accepts.
                if len > 1 && numeric_shell_var(name) {
                    out.push_str(NUMBER_SENTINEL);
                    i += len;
                    continue;
                }
                let value = self.vars.get(name).cloned().or_else(|| match name {
                    "TMPDIR" | "TMP" | "TEMP" if !self.tmp_overridden => {
                        self.scratch.clone().map(Value::Literal)
                    }
                    "PWD" => self.cwd.clone().map(Value::Literal),
                    _ => None,
                });
                if len > 1 {
                    // A value that the shell would split, glob or read differently is left as
                    // written: the word stays dynamic and the matcher fails it closed.
                    if matches!(&value, Some(Value::Literal(v)) if v.contains(['\n', '\r'])) {
                        self.newline_value = true;
                    }
                    if let Some(text) = value.as_ref().and_then(|v| substitute(v, in_double)) {
                        out.push_str(&text);
                        i += len;
                        continue;
                    }
                }
            }
            let ch = word[i..].chars().next().unwrap_or('\0');
            out.push(ch);
            i += ch.len_utf8().max(1);
        }
        out
    }

    /// Flattens a token sequence (a script or a body).
    fn seq(&mut self, toks: &[Tok], depth: usize, parts: &mut Vec<Part>) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        // The shell refuses a list with a missing command (`| ls`, `ls ; ; ls`, `ls &&& ls`,
        // `ls |`), so such text is never read as the commands around the gap.
        well_formed(toks)?;
        let mut i = 0;
        let mut sep: &'static str = ";";
        let mut opened = 0usize;
        while i < toks.len() {
            match &toks[i] {
                Tok::Newline => {
                    self.sure_cd = false;
                    sep = ";";
                    i += 1;
                }
                Tok::Op(op) => {
                    if *op != "&&" {
                        self.sure_cd = false;
                    }
                    sep = match *op {
                        "&" => ";",
                        "|&" => "|",
                        o => o,
                    };
                    i += 1;
                }
                Tok::Open => {
                    self.cond += 1;
                    opened += 1;
                    i += 1;
                }
                Tok::Close => {
                    if opened == 0 {
                        return None;
                    }
                    self.cond -= 1;
                    opened -= 1;
                    i += 1;
                }
                Tok::Word(w) if w == "!" => {
                    self.negated = true;
                    i += 1;
                }
                Tok::Word(w) if matches!(w.as_str(), "{" | "if" | "while" | "until") => {
                    self.cond += 1;
                    opened += 1;
                    if w != "{" && !parts.is_empty() {
                        sep = ";";
                    }
                    i += 1;
                }
                Tok::Word(w) if matches!(w.as_str(), "}" | "fi" | "done") => {
                    if opened == 0 {
                        return None;
                    }
                    self.cond -= 1;
                    opened -= 1;
                    sep = ";";
                    i += 1;
                }
                Tok::Word(w) if matches!(w.as_str(), "then" | "do" | "else" | "elif") => {
                    sep = ";";
                    i += 1;
                }
                Tok::Word(w) if w == "for" => {
                    let end = matching_done(toks, i)?;
                    self.cond += 1;
                    let r = self.for_loop(&toks[i..end], depth, parts);
                    self.cond -= 1;
                    r?;
                    sep = ";";
                    i = end;
                }
                Tok::Word(w)
                    if matches!(
                        w.as_str(),
                        "case" | "esac" | "function" | "select" | "coproc" | "in"
                    ) =>
                {
                    return None
                }
                _ => {
                    let end = toks[i..]
                        .iter()
                        .position(|t| {
                            matches!(t, Tok::Op(_) | Tok::Newline | Tok::Open | Tok::Close)
                        })
                        .map_or(toks.len(), |n| i + n);
                    // A function definition (`name() { … }`) is outside this pass.
                    if end < toks.len() && toks[end] == Tok::Open && end == i + 1 {
                        return None;
                    }
                    // A part after `&&`, `||` or `|` may not run, unless it follows the `&&` of
                    // a `cd` that surely succeeds (an existing folder it can list). A part
                    // before `&&` or `||` always runs, in this shell. A pipeline stage and a
                    // background job (`… &`) run in a subshell: what they set, the commands
                    // after them never see.
                    let after_sure_cd = sep == "&&" && std::mem::take(&mut self.sure_cd);
                    let chained = matches!(sep, "&&" | "||" | "|") && !after_sure_cd
                        || matches!(toks.get(end), Some(Tok::Op("|" | "|&" | "&")));
                    if self.cd_chain && sep != "&&" {
                        self.cd_chain = false;
                        self.cwd = None;
                    }
                    self.next_and = matches!(toks.get(end), Some(Tok::Op("&&")));
                    if chained {
                        self.cond += 1;
                        self.chain += 1;
                    }
                    let r = self.simple(&toks[i..end], sep, depth, parts);
                    self.negated = false;
                    if chained {
                        self.cond -= 1;
                        self.chain -= 1;
                    }
                    self.next_and = false;
                    r?;
                    sep = ";";
                    i = end;
                }
            }
        }
        if opened != 0 {
            return None;
        }
        Some(())
    }

    /// `for NAME in WORDS; do BODY; done`: the body once per word.
    fn for_loop(&mut self, toks: &[Tok], depth: usize, parts: &mut Vec<Part>) -> Option<()> {
        let Tok::Word(name) = toks.get(1)? else {
            return None;
        };
        // A loop over a name the shell itself reads (`PATH`, `IFS`, `CDPATH`, `TMPDIR`, …) is
        // not modelled: the command fails closed.
        if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || !assignment_is_local(name)
        {
            return None;
        }
        let Some(Tok::Word(kw)) = toks.get(2) else {
            return None;
        };
        if kw != "in" {
            return None;
        }
        let do_at = toks
            .iter()
            .position(|t| matches!(t, Tok::Word(w) if w == "do"))?;
        let mut values = Vec::new();
        for t in &toks[3..do_at] {
            match t {
                Tok::Word(w) => {
                    for sub in substitutions(w)? {
                        self.inner(&sub, depth, parts)?;
                    }
                    values.push(self.expand(w));
                }
                Tok::Op(";") | Tok::Newline => {}
                _ => return None,
            }
        }
        if values.len() > MAX_LOOP_WORDS {
            return None;
        }
        let body = &toks[do_at + 1..toks.len().saturating_sub(1)];
        if values.is_empty() {
            values.push(String::from("''"));
        }
        for v in values {
            // A literal word binds its value; a glob or other expansion stays as written.
            let bind = match literal(&v) {
                Some(l) => Value::Literal(l),
                None => Value::Raw(v),
            };
            self.vars.insert(name.clone(), bind);
            self.seq(body, depth + 1, parts)?;
        }
        // After the loop the name holds the last word (or what the body set, or nothing if the
        // body broke out early): it is unknown, not the value from before the loop.
        self.overrides(name);
        self.vars.remove(name);
        Some(())
    }

    /// Flattens a substitution or inner script into the parts list, as code that may not run.
    fn inner(&mut self, script: &str, depth: usize, parts: &mut Vec<Part>) -> Option<()> {
        let toks = lex(script)?;
        self.cond += 1;
        let r = self.seq(&toks, depth + 1, parts);
        self.cond -= 1;
        r
    }

    /// One simple command: assignments, words, redirections and heredocs.
    fn simple(
        &mut self,
        toks: &[Tok],
        sep: &'static str,
        depth: usize,
        parts: &mut Vec<Part>,
    ) -> Option<()> {
        let mut words: Vec<&str> = Vec::new();
        let mut assigns: Vec<(String, String)> = Vec::new();
        let mut redirs: Vec<(String, Option<String>)> = Vec::new();
        let mut heredocs: Vec<(bool, String)> = Vec::new();
        let mut here_strings: Vec<String> = Vec::new();
        let mut k = 0;
        while k < toks.len() {
            match &toks[k] {
                Tok::Word(w) => {
                    let is_assign = words.is_empty()
                        && w.split_once('=').is_some_and(|(n, _)| {
                            !n.is_empty()
                                && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                                && !n.as_bytes()[0].is_ascii_digit()
                        });
                    if is_assign {
                        let (n, v) = w.split_once('=')?;
                        assigns.push((n.to_owned(), v.to_owned()));
                    } else {
                        words.push(w);
                    }
                }
                Tok::Redir(r) if r.ends_with('&') => {
                    // `>&WORD`: a number or `-` duplicates or closes a descriptor; any other
                    // word is a file that gets stdout and stderr (`>WORD 2>&1`).
                    let Some(Tok::Word(t)) = toks.get(k + 1) else {
                        return None;
                    };
                    k += 1;
                    let fd = literal(t).filter(|l| {
                        l == "-" || !l.is_empty() && l.bytes().all(|b| b.is_ascii_digit())
                    });
                    match fd {
                        Some(fd) => redirs.push((format!("{r}{fd}"), None)),
                        None if r == ">&" => {
                            redirs.push((">".to_owned(), Some(t.clone())));
                            redirs.push(("2>&1".to_owned(), None));
                        }
                        None => return None,
                    }
                }
                Tok::Redir(r) => {
                    let dup = r.ends_with(|c: char| c.is_ascii_digit() || c == '-');
                    let target = match toks.get(k + 1) {
                        Some(Tok::Word(t)) if !dup => {
                            k += 1;
                            Some(t.clone())
                        }
                        _ => None,
                    };
                    if !dup && target.is_none() {
                        return None;
                    }
                    redirs.push((r.clone(), target));
                }
                Tok::Heredoc { quoted, body, .. } => heredocs.push((*quoted, body.clone())),
                // Every here-string counts: each is expanded, even when a later one wins.
                Tok::HereString(w) => here_strings.push(w.clone()),
                _ => return None,
            }
            k += 1;
        }

        // A line break in an assignment (standalone or a prefix) or a redirect target leaves
        // the command unread, as it does in a word (#320, third review L11).
        if assigns.iter().any(|(_, v)| has_line_break(v))
            || redirs
                .iter()
                .any(|(_, t)| t.as_deref().is_some_and(has_line_break))
        {
            return None;
        }

        // Substitutions anywhere in the command run first, as parts of their own.
        let mut subs = Vec::new();
        for (_, v) in &assigns {
            subs.extend(substitutions(v)?);
        }
        for w in &words {
            subs.extend(substitutions(w)?);
        }
        for (_, t) in redirs.iter() {
            if let Some(t) = t {
                subs.extend(substitutions(t)?);
            }
        }
        for w in &here_strings {
            subs.extend(substitutions(w)?);
        }
        // Every unquoted heredoc body is expanded by the shell, not only the last one.
        for (quoted, body) in &heredocs {
            if !quoted {
                subs.extend(body_substitutions(body)?);
            }
        }
        for sub in &subs {
            self.inner(sub, depth, parts)?;
        }

        if words.is_empty() {
            // Standalone assignments: bind the ones that can only matter through later words.
            let mut kept = Vec::new();
            for (name, value) in &assigns {
                let v = self.expand(value);
                if assignment_is_local(name) {
                    match (literal(&v), self.cond) {
                        (Some(l), 0) => {
                            self.vars.insert(name.clone(), Value::Literal(l));
                        }
                        _ => {
                            self.vars.remove(name);
                        }
                    }
                    continue;
                }
                self.vars.remove(name);
                self.overrides(name);
                kept.push(format!("{name}={v}"));
            }
            let mut text = kept.join(" ");
            for (r, t) in &redirs {
                let tail = match t {
                    Some(t) => format!("{r}{}", self.expand(t)),
                    None => r.clone(),
                };
                if text.is_empty() {
                    text.push(':');
                }
                text.push(' ');
                text.push_str(&tail);
            }
            if !text.is_empty() {
                self.push(parts, sep, text)?;
            }
            return Some(());
        }

        // A command name spelled with `$'…'` escapes stays as written (and unknown).
        let program = literal(words[0])
            .filter(|_| !words[0].contains("$'"))
            .unwrap_or_default();
        let base = program.rsplit('/').next().unwrap_or(&program).to_owned();
        let is_shell = matches!(base.as_str(), "bash" | "sh" | "zsh" | "dash");

        // A shell running a literal `-c` script: the script is the command.
        let bare = assigns.is_empty() && redirs.is_empty() && here_strings.is_empty();
        if is_shell && bare && heredocs.is_empty() {
            if let Some(script) = literal_c_script(&words[1..]) {
                return self.inner(&script, depth, parts);
            }
        }
        // `eval` of literal words runs those words joined by spaces, like `bash -c`.
        if base == "eval" && bare && heredocs.is_empty() {
            if let Some(args) = words[1..]
                .iter()
                .map(|w| literal(w))
                .collect::<Option<Vec<_>>>()
            {
                if !args.is_empty() {
                    return self.inner(&args.join(" "), depth, parts);
                }
            }
        }
        // A shell reading its script from exactly one heredoc, with no redirection or here-string
        // that would change where it reads or writes: the body is the script.
        if let ([(quoted, body)], true) = (heredocs.as_slice(), bare) {
            // Only plain short option clusters that change no input: `-e`, `-u`, `-x`, `-v`,
            // `-s`, `-n` (`-eux`). `--`, long options, `-c`, `-i`, `-l`, `-o` and any operand
            // (`-- -run.sh`, a script file) are refused.
            let reads_script = is_shell
                && words[1..].iter().all(|w| {
                    literal(w).is_some_and(|l| {
                        l.len() > 1
                            && l.starts_with('-')
                            && l[1..].bytes().all(|b| b"euxvsn".contains(&b))
                    })
                });
            if reads_script && (*quoted || !body.contains(['$', '`'])) {
                return self.inner(body, depth, parts);
            }
        }

        let mut text = String::new();
        for (name, v) in &assigns {
            self.overrides(name);
            text.push_str(name);
            text.push('=');
            let e = self.expand(v);
            text.push_str(&e);
            text.push(' ');
        }
        // A line break inside a word fails closed: in a sed, awk or perl program it ends a
        // command or a comment, and behind a wrapper (`env`, `command`, `time`, `nice`, `exec`,
        // `timeout`) the program is not the first word. Two exceptions, each with the command
        // itself the first word: text that is never a program (what `echo`/`printf` print and a
        // `git commit -m` message), and the program text of inline code. There a line break
        // reads as a space.
        for (n, w) in words.iter().enumerate() {
            if n > 0 {
                text.push(' ');
            }
            self.newline_value = false;
            let e = self.expand(w);
            // Inline code on several lines (`node -e "<LF>import …<LF>run()<LF>"`) reads as the
            // same code on one line: the line breaks are the program's own. Only there (see
            // `inline_code_word`); any other line break still fails closed below.
            if !self.newline_value && inline_code_word(&words, n) {
                if let Some(t) = literal(&e).and_then(|l| inline_code_on_one_line(&l)) {
                    text.push_str(&canonical(&quote(&t))?);
                    continue;
                }
            }
            // A `sed` script on several lines: its line breaks end commands and comments, so it
            // is checked as written, and only a script that only prints, deletes or substitutes
            // (`sed_script_is_safe`) reads on as the same commands on one line, joined by `;`.
            if !self.newline_value && sed_script_word(&words, n) {
                if let Some(l) = literal(&e).filter(|l| {
                    l.contains('\n')
                        && !l.contains('\r')
                        && super::command_map::sed_script_is_safe(l)
                }) {
                    text.push_str(&canonical(&quote(&l.replace('\n', ";")))?);
                    continue;
                }
            }
            if self.newline_value || has_line_break(&e) {
                match (plain_text_word(&words, n), literal(&e)) {
                    (true, Some(l)) => {
                        text.push_str(&quote(&l.replace(['\n', '\r'], " ")));
                        continue;
                    }
                    _ => return None,
                }
            }
            if n == 0 && e.contains("$'") {
                text.push_str(&e);
            } else {
                text.push_str(&canonical(&e)?);
            }
        }
        for (r, t) in &redirs {
            text.push(' ');
            text.push_str(r);
            if let Some(t) = t {
                self.newline_value = false;
                let e = self.expand(t);
                if self.newline_value || has_line_break(&e) {
                    return None;
                }
                text.push_str(&canonical(&e)?);
            }
        }
        for w in &here_strings {
            text.push_str(" <<< ");
            self.newline_value = false;
            let e = self.expand(w);
            if self.newline_value || has_line_break(&e) {
                return None;
            }
            text.push_str(&e);
        }
        self.unbind_set_names(&words);
        self.push(parts, sep, text)
    }

    /// A builtin that sets or unsets shell variables (`read`, `mapfile`, `readarray`,
    /// `printf -v`, `export`, `unset`, …), matched on its unquoted name after `builtin` or
    /// `command`: every name it may set stops holding a known value. When the command name or
    /// any of its words is not plain text, no binding is kept at all.
    fn unbind_set_names(&mut self, words: &[&str]) {
        let mut idx = 0;
        while let Some(l) = words.get(idx).and_then(|w| literal(w)) {
            match l.as_str() {
                "builtin" | "command" | "-p" | "--" if idx + 1 < words.len() => idx += 1,
                _ => break,
            }
        }
        let Some(base) = words.get(idx).and_then(|w| literal(w)) else {
            self.forget_all();
            return;
        };
        let setter = |w: &str| {
            matches!(
                w,
                "export"
                    | "readonly"
                    | "declare"
                    | "local"
                    | "typeset"
                    | "unset"
                    | "read"
                    | "mapfile"
                    | "readarray"
                    | "printf"
            )
        };
        if !setter(&base) {
            // A wrapper (`time read -r f`, `nice read f`, `env -- export x`) with a setter, or
            // with a word that is not plain text, anywhere after it: nothing bound is kept
            // (#320, third review H3). Other programs keep their bindings.
            let wrapper = matches!(
                base.as_str(),
                "time"
                    | "env"
                    | "nice"
                    | "nohup"
                    | "timeout"
                    | "exec"
                    | "stdbuf"
                    | "ionice"
                    | "chrt"
                    | "taskset"
                    | "setsid"
                    | "caffeinate"
                    | "sudo"
                    | "doas"
                    | "xargs"
                    | "!"
            );
            if wrapper
                && words[idx + 1..]
                    .iter()
                    .any(|w| literal(w).is_none_or(|l| setter(&l)))
            {
                self.forget_all();
            }
            return;
        }
        // `printf` sets a variable only through `-v NAME` (`-vNAME`), its one option, given
        // first. Its format and arguments are text it prints, never names, so `printf '%s\n'
        // "$f"` in a loop body keeps `f` bound for the next command. With `-v`, or a first word
        // that is not plain text, nothing bound is kept (a `printf -v` line asks anyway).
        if base == "printf" {
            if words
                .get(idx + 1)
                .is_some_and(|w| literal(w).is_none_or(|l| l.starts_with("-v")))
            {
                self.forget_all();
            }
            return;
        }
        // Every name these may set stops holding a known value (an option word unbinds
        // nothing that was bound).
        for w in &words[idx + 1..] {
            let Some(l) = literal(w) else {
                self.forget_all();
                return;
            };
            let n = l.split_once('=').map_or(l.as_str(), |(n, _)| n);
            self.overrides(n);
            self.vars.remove(n);
        }
    }

    /// Drops every binding, including the names this pass resolves itself.
    fn forget_all(&mut self) {
        self.vars.clear();
        self.tmp_overridden = true;
        self.cwd = None;
    }
}

/// Whether `words[n]` is the program text of `node`, `python`, `python3` or `perl` inline
/// code: the command itself is the interpreter (no wrapper), every word before the program is
/// one of its plain flags that takes no value, and the word right before it is the inline-code
/// flag (`-e`/`--eval`/`-pe` for node, `-c` for python, `-e`/`-E` or a flag cluster ending in
/// one for perl). The word must not be ANSI-C quoted. Anywhere else a leading line break can
/// turn an option into text the shell check misreads (`rg -e x "<LF>--" --pre=sh f`), so it
/// stays unread.
fn inline_code_word(words: &[&str], n: usize) -> bool {
    if n < 2 || words.get(n).is_none_or(|w| w.contains("$'")) {
        return false;
    }
    let interpreter = words[0];
    matches!(interpreter, "node" | "python" | "python3" | "perl")
        && inline_code_flag(interpreter, words[n - 1])
        && words[1..n - 1]
            .iter()
            .all(|w| interpreter_plain_flag(interpreter, w))
}

/// Whether word `n` is the script of a plain `sed` (the command itself the first word): the
/// value of `-e`/`--expression`, or, with neither and no `-f`, the first word after the flags
/// that take no value.
fn sed_script_word(words: &[&str], n: usize) -> bool {
    const PLAIN: &[&str] = &["-n", "-E", "-r", "-s", "-u", "-z", "--quiet", "--silent"];
    if words.first() != Some(&"sed") || n == 0 || words.get(n).is_none_or(|w| w.contains("$'")) {
        return false;
    }
    let expr = |w: &&str| matches!(*w, "-e" | "--expression");
    if expr(&words[n - 1]) {
        // Every word before it is a plain flag or another `-e` with its script.
        let mut i = 1;
        while i < n - 1 {
            if expr(&words[i]) {
                i += 2;
            } else if PLAIN.contains(&words[i]) {
                i += 1;
            } else {
                return false;
            }
        }
        return i == n - 1;
    }
    !words
        .iter()
        .any(|w| expr(w) || *w == "-f" || w.starts_with("--file"))
        && words[1..n].iter().all(|w| PLAIN.contains(w))
}

/// The interpreter's flag whose value is inline code.
pub(crate) fn inline_code_flag(interpreter: &str, w: &str) -> bool {
    match interpreter {
        "node" => matches!(w, "-e" | "--eval" | "-pe"),
        "python" | "python3" => w == "-c",
        "perl" => w.strip_prefix('-').is_some_and(|f| {
            f.strip_suffix(['e', 'E'])
                .is_some_and(|rest| rest.bytes().all(|b| b"nplaw".contains(&b)))
        }),
        _ => false,
    }
}

/// A flag of the interpreter that takes no value, so it cannot take the next word.
fn interpreter_plain_flag(interpreter: &str, w: &str) -> bool {
    match interpreter {
        "node" => matches!(
            w,
            "-p" | "--print"
                | "--enable-source-maps"
                | "--input-type=module"
                | "--input-type=commonjs"
        ),
        "python" | "python3" => {
            matches!(w, "-I" | "-u" | "-B" | "-E" | "-s" | "-S" | "-q" | "-O")
        }
        "perl" => w
            .strip_prefix('-')
            .is_some_and(|f| !f.is_empty() && f.bytes().all(|b| b"nplaw".contains(&b))),
        _ => false,
    }
}

/// Inline code with line breaks, as the same code on one line: leading and trailing `\n` and
/// `\r\n` go, and each one between becomes a space, so no two words ever join. The decision
/// never reads the program itself (inline code asks as `shell.run` until a verified sandbox), so
/// its own line breaks change nothing but this text. `None` when the text has no line break,
/// keeps nothing, starts with `-` (it could read as an option) or has a `\r` standing alone.
fn inline_code_on_one_line(l: &str) -> Option<String> {
    let lf = l.replace("\r\n", "\n");
    if lf.contains('\r') || !lf.contains('\n') {
        return None;
    }
    let t = lf.trim_matches('\n');
    (!t.is_empty() && !t.starts_with('-')).then(|| t.replace('\n', " "))
}

/// Whether `words[n]` is text a command only prints or stores, never runs or reads as a
/// program: an argument of `echo`/`printf`, or the message after `git commit -m`/`--message`.
fn plain_text_word(words: &[&str], n: usize) -> bool {
    let lit = |i: usize| words.get(i).and_then(|w| literal(w));
    match lit(0).as_deref() {
        Some("echo" | "printf") => n > 0,
        // `-m`, `--message`, or a cluster of plain flags ending in `m` (`-qm`, `-qam`).
        Some("git") => {
            lit(1).as_deref() == Some("commit")
                && n > 2
                && lit(n - 1).is_some_and(|o| {
                    o == "--message"
                        || o.strip_prefix('-')
                            .and_then(|c| c.strip_suffix('m'))
                            .is_some_and(|flags| {
                                !flags.starts_with('-')
                                    && flags.bytes().all(|b| b"aqvs".contains(&b))
                            })
                })
        }
        _ => false,
    }
}

/// Whether a word holds a line break: in its unquoted value when it has one (a quoted
/// backslash-newline is a line continuation the shell removes), otherwise as written.
fn has_line_break(word: &str) -> bool {
    literal(word).map_or(word.contains(['\n', '\r']), |l| l.contains(['\n', '\r']))
}

/// A word with no expansion left, written in one plain quoting (`"a\\|b"` becomes `'a\\|b'`).
/// `None` for a word with a line break (the matcher reads one as the end of a command), which
/// fails the command closed.
fn canonical(word: &str) -> Option<String> {
    if has_line_break(word) {
        return None;
    }
    Some(match literal(word) {
        // A lone test bracket is a word of its own, never a glob.
        Some(l) if matches!(l.as_str(), "[" | "]" | "[[" | "]]") => l,
        Some(l) => quote(&l),
        None => match brace_expand(word) {
            Some(words) => words
                .iter()
                .map(|w| canonical(w))
                .collect::<Option<Vec<_>>>()?
                .join(" "),
            None => word.to_owned(),
        },
    })
}

/// What a number-only shell variable (`$?`, `${PIPESTATUS[0]}`) becomes: plain text that, read
/// as a path, names a file outside every run folder.
pub(crate) const NUMBER_SENTINEL: &str = "/tamma-number";

/// Most words one brace word may become here. A larger list stays as written: the matcher
/// expands it itself, with its path budget and per-operand cache, and the map does not match it.
const MAX_BRACE_WORDS: usize = 8;

/// Bash brace expansion of an unquoted word with one `{a,b}` list (`src/{a,b}.js`), as the
/// words it becomes. `None` for quotes, expansions, ranges, nesting or more than
/// [`MAX_BRACE_WORDS`] words.
fn brace_expand(word: &str) -> Option<Vec<String>> {
    // `~` inside a list may expand once the list does (`{src,~}`).
    if word.contains(['\'', '"', '\\', '$', '`', '~']) {
        return None;
    }
    let open = word.find('{')?;
    let close = open + word[open..].find('}')?;
    let inner = &word[open + 1..close];
    if inner.contains('{') || !inner.contains(',') {
        return None;
    }
    let (head, tail) = (&word[..open], &word[close + 1..]);
    let mut out = Vec::new();
    for alt in inner.split(',') {
        let next = format!("{head}{alt}{tail}");
        match brace_expand(&next) {
            Some(more) => out.extend(more),
            None if next.contains(['{', '}']) => return None,
            None => out.push(next),
        }
        if out.len() > MAX_BRACE_WORDS {
            return None;
        }
    }
    Some(out)
}

/// How a bound value is written back where `$NAME` stood, or `None` when no rewrite keeps the
/// command's meaning. Unquoted, the shell splits on whitespace, expands globs and a leading `~`,
/// drops an empty word and reads a leading `-` as an option; inside double quotes `"`, `\`, `$`
/// and backquotes cannot be kept as text. Those values stay dynamic, never collapsed or stripped.
/// A line break is written as a space; `simple` refuses that for programs whose text it changes. A value kept as written (a loop's glob) is never pasted
/// inside double quotes, where it would lose its meaning.
fn substitute(value: &Value, in_double: bool) -> Option<String> {
    match value {
        Value::Literal(l) => {
            if l.contains('\0') {
                return None;
            }
            let l = &l.replace(['\n', '\r'], " ");
            if in_double {
                // Inside double quotes a backslash makes `"`, `\\`, `$` and `` ` `` themselves,
                // so the value reads back as written: `"b \\"c\\""` as a loop word.
                Some(l.chars().fold(String::new(), |mut out, c| {
                    if matches!(c, '"' | '\\' | '$' | '`') {
                        out.push('\\');
                    }
                    out.push(c);
                    out
                }))
            } else {
                let splits = l.is_empty()
                    || l.starts_with(['-', '~'])
                    || l.contains(|c: char| c.is_whitespace() || "*?[]{}".contains(c));
                (!splits).then(|| quote(l))
            }
        }
        // A loop word left as written (a glob): inside double quotes it is spliced unquoted,
        // so it still names every file it can match. Anything else stays dynamic.
        Value::Raw(r) if in_double => {
            let plain = !r.starts_with(['-', '~'])
                && r.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._/*?[]+@,%:=".contains(&b));
            plain.then(|| format!("\"{r}\""))
        }
        Value::Raw(r) => Some(r.clone()),
    }
}

/// Index of the script operand after a shell's `-c` flag and any following options.
pub(crate) fn c_script_operand<T: AsRef<str>>(
    args: impl IntoIterator<Item = Option<T>>,
) -> Option<usize> {
    let mut args = args.into_iter().enumerate();
    while let Some((i, arg)) = args.next() {
        let Some(arg) = arg.as_ref().map(AsRef::as_ref) else {
            return Some(i);
        };
        if matches!(arg, "--" | "-") {
            return args.next().map(|(index, _)| index);
        }
        if matches!(arg, "-o" | "+o" | "-O" | "+O") {
            args.next()?;
            continue;
        }
        if !arg.strip_prefix(['-', '+']).is_some_and(|flags| {
            !flags.is_empty() && flags.bytes().all(|b| b.is_ascii_alphabetic())
        }) {
            return Some(i);
        }
    }
    None
}

/// The script of `-c SCRIPT` when every option before it is a plain flag cluster (`-c`, `-lc`,
/// `-ec`, `-xc`, `-euc`) and the script is a literal word.
fn literal_c_script(args: &[&str]) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        let a = literal(args[i])?;
        if !a.starts_with('-') || a == "-" || a == "--" {
            return None;
        }
        let flags = &a[1..];
        if !flags.bytes().all(|b| b"celxuv".contains(&b)) {
            return None;
        }
        if flags.contains('c') {
            let rest = args.get(i + 1..)?;
            let script = c_script_operand(rest.iter().map(|arg| literal(arg)))?;
            return literal(rest[script]);
        }
        i += 1;
    }
    None
}

/// Whether a token ends a simple command.
fn ends_command(t: &Tok) -> bool {
    matches!(t, Tok::Op(_) | Tok::Newline | Tok::Open | Tok::Close)
}

/// Whether the heredoc at `toks[h]` is only data (#353): the shell hands its body to `cat` or
/// `tee`, which write it to their redirect targets or the terminal, and nothing runs it.
///
/// - The command is `cat` alone, or `tee` with `-a`/`--append` and plain file names: no
///   assignment, wrapper, keyword or other program. `python3 -`, `node`, `bash`, `sh -s` and
///   the like read a heredoc as code.
/// - Its output is not piped: `cat <<EOF | sh` runs the body.
/// - It is the command's only heredoc, with no here-string.
/// - The body expands nothing: its delimiter is quoted, or it has no `$`, backquote or `\`.
/// - It is at the top level of the script, outside any group, subshell, `if`, loop or other
///   compound command ([`top_level`]): `(cat <<EOF) | sh` and `if …; then cat <<EOF …; fi | sh`
///   pipe the body on from outside the simple command.
fn data_heredoc(toks: &[Tok], h: usize) -> bool {
    let Some(Tok::Heredoc { quoted, body, .. }) = toks.get(h) else {
        return false;
    };
    if !*quoted && body.contains(['$', '`', '\\']) {
        return false;
    }
    let start = toks[..h]
        .iter()
        .rposition(ends_command)
        .map_or(0, |p| p + 1);
    let end = toks[h..]
        .iter()
        .position(ends_command)
        .map_or(toks.len(), |p| h + p);
    if matches!(toks.get(end), Some(Tok::Op("|"))) {
        return false;
    }
    let mut words = Vec::new();
    let mut heredocs = 0;
    let mut k = start;
    while k < end {
        match &toks[k] {
            Tok::Word(w) => words.push(w.as_str()),
            Tok::Heredoc { .. } => heredocs += 1,
            // A redirection's target is the next word, unless it duplicates or closes a
            // descriptor (`2>&1`, `>&-`), as [`State::simple`] reads it.
            Tok::Redir(r) => {
                if !r.ends_with(|c: char| c.is_ascii_digit() || c == '-') {
                    k += 1;
                }
            }
            _ => return false,
        }
        k += 1;
    }
    if heredocs != 1 {
        return false;
    }
    // A word spelled with `$'…'` escapes stays unknown, as in [`State::simple`].
    if words.iter().any(|w| w.contains("$'")) {
        return false;
    }
    let Some(words) = words
        .iter()
        .map(|w| literal(w))
        .collect::<Option<Vec<String>>>()
    else {
        return false;
    };
    match words.split_first() {
        Some((program, rest)) if program == "cat" => rest.is_empty(),
        Some((program, rest)) if program == "tee" => rest
            .iter()
            .all(|w| matches!(w.as_str(), "-a" | "--append") || !w.starts_with('-')),
        _ => false,
    }
}

/// For each token, whether it sits at the top level of the script: outside every `( … )`,
/// `{ … }`, `if … fi`, `for`/`while`/`until`/`select … done` and `case … esac`. Openers count
/// wherever they appear (an `if` read as an argument only makes later text look nested, which
/// fails closed); closers count only where a command starts. An unmatched closer leaves
/// the rest of the script ineligible for heredoc removal.
fn top_level(toks: &[Tok]) -> Vec<bool> {
    let mut out = Vec::with_capacity(toks.len());
    let mut closes = Vec::new();
    let mut broken = false;
    let mut cmd_start = true;
    for t in toks {
        match t {
            Tok::Open => {
                closes.push(")");
                cmd_start = true;
            }
            Tok::Close => {
                broken |= closes.pop() != Some(")");
                cmd_start = false;
            }
            Tok::Op(_) | Tok::Newline => cmd_start = true,
            Tok::Word(w) => {
                match w.as_str() {
                    "{" => closes.push("}"),
                    "if" => closes.push("fi"),
                    "for" | "while" | "until" | "select" => closes.push("done"),
                    "case" => closes.push("esac"),
                    "}" | "fi" | "done" | "esac" if cmd_start => {
                        broken |= closes.pop() != Some(w.as_str());
                    }
                    _ => {}
                }
                cmd_start = cmd_start
                    && matches!(
                        w.as_str(),
                        "{" | "!"
                            | "then"
                            | "else"
                            | "elif"
                            | "do"
                            | "if"
                            | "while"
                            | "until"
                            | "time"
                    );
            }
            _ => cmd_start = false,
        }
        out.push(closes.is_empty() && !broken);
    }
    out
}

/// A script with its data heredocs ([`data_heredoc`]) taken out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataHeredocs {
    /// The script without each data heredoc's `<<WORD` and its body with the end line.
    pub text: String,
    /// The bodies taken out, in order.
    pub bodies: Vec<String>,
}

/// The script with each heredoc that is only data ([`data_heredoc`]) taken out: its `<<WORD`
/// and its body with the end line. The other shell readers (#315's floor, the governance check,
/// #315's backslash check) read this text, so a body that is written to a file is never read
/// as commands, while a heredoc a program runs stays where they see it. `None` when this pass
/// does not read the script: the caller then reads the text as written, failing closed.
pub(crate) fn without_data_heredocs(command: &str) -> Option<DataHeredocs> {
    let toks = lex(command)?;
    well_formed(&toks)?;
    flatten_toks(&toks, None, None)?;
    let mut cuts: Vec<(usize, usize, bool)> = Vec::new();
    let mut bodies = Vec::new();
    let top = top_level(&toks);
    for (h, t) in toks.iter().enumerate() {
        if let Tok::Heredoc { op, span, body, .. } = t {
            if top[h] && data_heredoc(&toks, h) {
                cuts.push((op.0, op.1, true));
                cuts.push((span.0, span.1, false));
                bodies.push(body.clone());
            }
        }
    }
    cuts.sort_unstable();
    let mut out = String::with_capacity(command.len());
    let mut at = 0;
    for (from, to, op) in cuts {
        if from < at || to < from {
            return None;
        }
        out.push_str(command.get(at..from)?);
        if op {
            out.push(' ');
        }
        at = to;
    }
    out.push_str(command.get(at..)?);
    Some(DataHeredocs { text: out, bodies })
}

/// One simple command of a plain list ([`plain_list`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlainStage {
    /// The operator before it: `""` for the first, then `;`, `&&`, `||` or `|`.
    pub sep: &'static str,
    /// Its words as written, quotes kept.
    pub words: Vec<String>,
    /// Its redirections, after every word: the operator as written and its target word.
    pub redirs: Vec<(String, Option<String>)>,
}

/// The script as a plain list of simple commands joined by `;`, `&&`, `||` and `|`, with each
/// command's redirections after its words. `None` for anything else: a line break, a comment,
/// a group, subshell or other compound command, a heredoc or here-string, `&`, a redirection
/// before a word, or a list the shell refuses. A backslash-newline after a space or tab is a
/// line continuation the shell removes, so it only joins words; any other one leaves the text
/// unread, as in [`lex`].
pub(crate) fn plain_list(command: &str) -> Option<Vec<PlainStage>> {
    const KEYWORDS: &[&str] = &[
        "!", "{", "}", "[[", "]]", "if", "then", "else", "elif", "fi", "for", "select", "while",
        "until", "do", "done", "case", "esac", "in", "function", "time", "coproc",
    ];
    let toks = lex_with(command, false)?;
    well_formed(&toks)?;
    let empty = |sep| PlainStage {
        sep,
        words: Vec::new(),
        redirs: Vec::new(),
    };
    let mut out = Vec::new();
    let mut cur = empty("");
    let mut k = 0;
    while k < toks.len() {
        match &toks[k] {
            Tok::Word(w) if cur.redirs.is_empty() => cur.words.push(w.clone()),
            Tok::Redir(r) => {
                let target = if r.ends_with(|c: char| c.is_ascii_digit() || c == '-') {
                    None
                } else {
                    k += 1;
                    match toks.get(k) {
                        Some(Tok::Word(t)) => Some(t.clone()),
                        _ => return None,
                    }
                };
                cur.redirs.push((r.clone(), target));
            }
            Tok::Op(op @ (";" | "&&" | "||" | "|")) => {
                if cur
                    .words
                    .first()
                    .is_none_or(|w| KEYWORDS.contains(&w.as_str()))
                {
                    return None;
                }
                out.push(std::mem::replace(&mut cur, empty(op)));
            }
            _ => return None,
        }
        k += 1;
    }
    if cur
        .words
        .first()
        .is_none_or(|w| KEYWORDS.contains(&w.as_str()))
    {
        return None;
    }
    out.push(cur);
    Some(out)
}

/// Whether every operator in `toks` has a command where the shell needs one: none first, none
/// right after another, and none of `&&`, `||`, `|` last.
fn well_formed(toks: &[Tok]) -> Option<()> {
    let mut expect_cmd = true;
    let mut binary = false;
    for t in toks {
        match t {
            Tok::Op(op) => {
                if expect_cmd {
                    return None;
                }
                binary = matches!(*op, "&&" | "||" | "|" | "|&");
                expect_cmd = true;
            }
            Tok::Newline => {}
            Tok::Open => expect_cmd = true,
            Tok::Close => {
                if expect_cmd && binary {
                    return None;
                }
                expect_cmd = false;
                binary = false;
            }
            Tok::Word(w)
                if matches!(
                    w.as_str(),
                    "!" | "{" | "if" | "while" | "until" | "then" | "do" | "else" | "elif"
                ) && expect_cmd =>
            {
                binary = false;
            }
            _ => {
                expect_cmd = false;
                binary = false;
            }
        }
    }
    (!binary).then_some(())
}

/// Index just past the `done` closing the loop that starts at `start`.
fn matching_done(toks: &[Tok], start: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (i, t) in toks.iter().enumerate().skip(start) {
        if let Tok::Word(w) = t {
            let cmd_pos = i == 0
                || matches!(
                    toks[i - 1],
                    Tok::Op(_) | Tok::Newline | Tok::Open | Tok::Close
                )
                || matches!(&toks[i - 1], Tok::Word(p) if matches!(p.as_str(), "do" | "then" | "else" | "{"));
            if !cmd_pos {
                continue;
            }
            match w.as_str() {
                "for" | "while" | "until" => depth += 1,
                "done" => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        return Some(i + 1);
                    }
                }
                _ => {}
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(s: &str) -> Option<String> {
        flatten(s, Some(Path::new("/run/tmp")), Some(Path::new("/run/wt"))).map(|f| f.joined())
    }

    /// A loop word with quotes, a backslash, a `$` or a backtick in it is spliced into a
    /// double-quoted word escaped, so it reads back as the same text and is never expanded:
    /// the v0.1.44 roombook loop, whose last word was `"planMove keeps the given \"following\""`.
    #[test]
    fn a_loop_word_with_quotes_reads_back_inside_double_quotes() {
        assert_eq!(
            f(r#"for t in a "b \"c\""; do grep -n "^x $t\|^y ${t}" r.txt; done"#).as_deref(),
            Some(r#"grep -n '^x a\|^y a' r.txt ; grep -n '^x b "c"\|^y b "c"' r.txt"#)
        );
        assert_eq!(
            f(r#"for t in '$HOME' 'a`id`' 'b\'; do grep -n "$t" r.txt; done"#).as_deref(),
            Some(r#"grep -n '$HOME' r.txt ; grep -n 'a`id`' r.txt ; grep -n 'b\' r.txt"#)
        );
    }

    /// A `$` before a backslash in double quotes starts no expansion, so the word is text:
    /// the v0.1.44 gridcalc grep. A backslash-newline after the `$` is a line continuation, and
    /// the `$` then expands what follows it, so that word is never text.
    #[test]
    fn a_dollar_before_a_backslash_in_double_quotes_is_text() {
        assert_eq!(
            f(r#"grep -n "^/\*\*$\|^ \* Sort the rows" src/ops.js"#).as_deref(),
            Some(r"grep -n '^/\*\*$\|^ \* Sort the rows' src/ops.js")
        );
        assert_eq!(f(r#"echo "$\\""#).as_deref(), Some(r"echo '$\'"));
        for not_text in ["grep \"a$\\\nHOME\" x", "grep \"a$\\\n{HOME}\" x"] {
            assert_eq!(
                literal(&not_text[5..not_text.len() - 2]),
                None,
                "{not_text:?}"
            );
        }
    }

    /// A `sed` script on several lines is checked as written: on one line a `#` comment would
    /// swallow the commands after it, so a write after a comment must never read as safe.
    #[test]
    fn a_sed_script_on_several_lines_is_checked_as_written() {
        assert_eq!(
            f("sed -n -e '1p\n3p' README.md").as_deref(),
            Some("sed -n -e '1p;3p' README.md")
        );
        for unsafe_script in [
            "sed -n -e '1p\n#c\nw out.txt' README.md",
            "sed -e '1p\nw out.txt' README.md",
            "sed -e 's/a/b\\\nc/w out.txt' README.md",
            "sed -e '1p\r\n2p' README.md",
        ] {
            assert_eq!(f(unsafe_script), None, "{unsafe_script:?}");
        }
    }

    #[test]
    fn an_escaped_letter_outside_ascii_stays_whole() {
        for cmd in [
            "x=1; cat $x\\é",
            "cat \\é$HOME",
            "x=1; echo \"$x\\\u{1F600}\"",
        ] {
            let _ = f(cmd);
        }
    }

    #[test]
    fn heredoc_writes_keep_only_the_redirection() {
        assert_eq!(
            f("cat > test/a.js <<'EOF'\nconst x = 1; rm -rf /\nEOF\nnpm test").unwrap(),
            "cat >test/a.js ; npm test"
        );
        assert_eq!(
            f("cat >> a <<'EOF'\nx\nEOF\ncat > b <<'EOF'\ny\nEOF\necho ok").unwrap(),
            "cat >>a ; cat >b ; echo ok"
        );
    }

    fn data(s: &str) -> Option<(String, usize)> {
        without_data_heredocs(s).map(|d| (d.text, d.bodies.len()))
    }

    /// #353: a body `cat` or `tee` writes is data, taken out for the other readers with its
    /// `<<WORD`; the target and every other command stay.
    #[test]
    fn data_heredocs_are_taken_out_for_the_other_readers() {
        assert_eq!(
            data("cat >> t.js <<'EOF2'\n// never eval \"$x\"\nEOF2\nnpm test").unwrap(),
            ("cat >> t.js  \nnpm test".to_owned(), 1)
        );
        assert_eq!(
            data("cat <<'EOF' > a.txt\nx\nEOF").unwrap(),
            ("cat   > a.txt\n".to_owned(), 1)
        );
        assert_eq!(
            data("tee -a log.txt <<-EOF >/dev/null\n\tplain\n\tEOF\nls").unwrap(),
            ("tee -a log.txt   >/dev/null\nls".to_owned(), 1)
        );
        assert_eq!(
            data("cat > a <<'A'; cat > b <<'B'\nx\nA\ny\nB\necho ok").unwrap(),
            ("cat > a  ; cat > b  \necho ok".to_owned(), 2)
        );
        let d = without_data_heredocs("cat > a <<'EOF'\nrm -rf ~\nEOF").unwrap();
        assert_eq!(d.bodies, vec!["rm -rf ~\n".to_owned()]);
    }

    /// A heredoc a program reads, or one the shell expands, stays where the readers see it.
    #[test]
    fn code_heredocs_stay() {
        for cmd in [
            "python3 - <<'EOF'\nimport os\nEOF",
            "node <<'EOF'\nconsole.log(1)\nEOF",
            "bash <<'EOF'\nls\nEOF",
            "sh -s <<'EOF'\nls\nEOF",
            "cat <<'EOF' | sh\nls\nEOF",
            "cat <<'EOF' | tee a\nls\nEOF",
            "sudo cat > a <<'EOF'\nx\nEOF",
            "X=1 cat > a <<'EOF'\nx\nEOF",
            "cat - > a <<'EOF'\nx\nEOF",
            "tee --output-error=exit a <<'EOF'\nx\nEOF",
            "tee \"$F\" <<'EOF'\nx\nEOF",
            "cat > a <<EOF\n$(id)\nEOF",
            "cat > a <<EOF\n$HOME\nEOF",
            "cat > a <<EOF\na\\nb\nEOF",
            "cat > a <<'A' <<'B'\nx\nA\ny\nB",
            "cat > a <<'EOF' <<< 'x'\ny\nEOF",
            "if true; then cat > a <<'EOF'\nx\nEOF\nfi",
            "git commit -F - <<'EOF'\nmsg\nEOF",
        ] {
            let (text, n) = data(cmd).unwrap_or_else(|| panic!("unread: {cmd}"));
            assert_eq!((text.as_str(), n), (cmd, 0), "{cmd}");
        }
    }

    /// What this pass does not read is not cut: the caller reads it as written.
    #[test]
    fn unread_heredocs_are_left_to_the_caller() {
        for cmd in [
            "cat > t.js <<'EOF'\neval \"$x\"\n",
            "cat > t.js <<'EOF'\nx\nEOF2",
            "case x in a) cat > f <<'EOF'\nx\nEOF\n;; esac",
            "f() { cat > a <<'EOF'\nx\nEOF\n}",
            "cat > a <<'EOF'\r\nx\r\nEOF",
            "cat > a <<$(x)\nx\n$(x)",
            "| cat > a <<'EOF'\nx\nEOF",
        ] {
            assert!(data(cmd).is_none(), "{cmd}");
        }
    }

    /// #376 review (Critical): a heredoc ends at a line that is its delimiter after the shell's
    /// quote removal, so a quote or backslash inside the delimiter word is part of it.
    #[test]
    fn heredoc_delimiters_are_read_as_the_shell_reads_them() {
        for (word, delim) in [
            ("EOF", "EOF"),
            ("'EOF'", "EOF"),
            ("\"EOF\"", "EOF"),
            ("\\EOF", "EOF"),
            ("'EO\"F'", "EO\"F"),
            ("\"EO'F\"", "EO'F"),
            ("'EO\\F'", "EO\\F"),
            ("\\\\EOF", "\\EOF"),
            ("\\\"EOF\\\"", "\"EOF\""),
            ("E'O'F", "EOF"),
            ("'E O'F", "E OF"),
        ] {
            assert_eq!(
                heredoc_delim(word),
                Some((delim.to_owned(), word != "EOF")),
                "{word}"
            );
        }
        for word in [
            "\"EO\\tF\"",
            "\"a$b\"",
            "\"a`b`\"",
            "$X",
            "'unclosed",
            "\"unclosed",
            "\\",
            "''",
            "'E\nF'",
            "'E\rF'",
            "a(b)",
        ] {
            assert_eq!(heredoc_delim(word), None, "{word:?}");
        }
    }

    /// The commands after the real end line are read as commands, never cut as body.
    #[test]
    fn a_command_after_the_real_end_line_is_never_body() {
        for cmd in [
            "cat > a <<'EO\"F'\nEO\"F\necho after-heredoc\nEOF",
            "cat > a <<\"EO'F\"\nEO'F\necho after-heredoc\nEOF",
            "cat > a <<'EO\\F'\nEO\\F\necho after-heredoc\nEOF",
            "cat > a <<\\\\EOF\n\\EOF\necho after-heredoc\nEOF",
            "cat > a <<\\\"EOF\\\"\n\"EOF\"\necho after-heredoc\nEOF",
        ] {
            let parts = f(cmd).unwrap_or_else(|| panic!("unread: {cmd}"));
            assert!(parts.contains("echo after-heredoc"), "{cmd}: {parts}");
            let d = without_data_heredocs(cmd).unwrap();
            assert!(d.text.contains("echo after-heredoc"), "{cmd}: {}", d.text);
            assert!(
                d.bodies.iter().all(|b| !b.contains("after-heredoc")),
                "{cmd}"
            );
        }
        // On the command line itself, and after the end line.
        for cmd in [
            "cat > a.txt <<'EOF'; echo after-heredoc\nx\nEOF",
            "cat > a.txt <<'EOF'\nx\nEOF\necho after-heredoc",
        ] {
            let d = without_data_heredocs(cmd).unwrap();
            assert_eq!(d.bodies, vec!["x\n".to_owned()], "{cmd}");
            assert!(d.text.contains("echo after-heredoc"), "{cmd}");
        }
        // A carriage return on the end line is not read here (bash keeps it as text).
        assert!(data("cat > a <<'EOF'\nx\nEOF\r\necho after-heredoc\nEOF").is_none());
        assert!(data("cat > a <<'EOF'\nx\r\nEOF").is_none());
    }

    #[test]
    fn unquoted_here_document_with_a_continued_body_line_is_unread() {
        assert!(data(concat!("cat > a <<EOF\nplain ", "\\\n", "text\nEOF")).is_none());
    }

    /// `<<-` strips leading tabs, never spaces, from the end line.
    #[test]
    fn dash_heredocs_end_only_at_a_tab_indented_line() {
        assert_eq!(
            data("cat > a <<-'EOF'\n\tx\n\tEOF\nls").unwrap(),
            ("cat > a  \nls".to_owned(), 1)
        );
        assert!(data("cat > a <<-'EOF'\n  x\n  EOF").is_none());
        let d =
            without_data_heredocs("cat > a <<-'EOF'\n  EOF\necho after-heredoc\n\tEOF").unwrap();
        assert!(
            d.bodies[0].contains("after-heredoc"),
            "all of it is body to bash"
        );
        assert!(!d.text.contains("after-heredoc"));
    }

    /// #376 review (High): a heredoc inside a group, subshell, `if` or loop is never data:
    /// the compound command may pipe it on.
    #[test]
    fn heredocs_inside_compound_commands_stay() {
        for cmd in [
            "(cat <<'EOF') | sh\nls\nEOF",
            "true && cat <<'EOF' | bash\nls\nEOF",
            "( cat > a <<'EOF' )\nx\nEOF",
            "{\ncat <<'EOF'\nls\nEOF\n} | sh",
            "{ cat <<'EOF'\nls\nEOF\n} | sh",
            "if true; then\ncat <<'EOF'\nls\nEOF\nfi | sh",
            "if true; then\ncat <<'EOF'\nls\nEOF\nfi | tee x.sh",
            "for f in a; do cat <<'EOF'\nls\nEOF\ndone | sh",
            "while true; do cat <<'EOF'\nls\nEOF\ndone | sh",
            "until false; do cat > a <<'EOF'\nls\nEOF\ndone",
            "echo fi; if true; then cat <<'EOF'\nls\nEOF\nfi | sh",
        ] {
            assert_eq!(data(cmd).map_or(0, |(_, n)| n), 0, "{cmd}");
        }
        // After a compound command closes, the top level is back.
        assert_eq!(
            data("if true; then ls; fi\ncat > a <<'EOF'\nx\nEOF").map(|(_, n)| n),
            Some(1)
        );
        assert_eq!(
            data("(ls)\ncat > a <<'EOF'\nx\nEOF").map(|(_, n)| n),
            Some(1)
        );
    }

    /// Programs other than plain `cat`/`tee` read a heredoc as input they may run.
    #[test]
    fn wrapped_and_escaped_programs_stay() {
        for cmd in [
            "env sh <<'EOF'\nls\nEOF",
            "env cat > a <<'EOF'\nx\nEOF",
            "$'cat' > a <<'EOF'\nx\nEOF",
            "$'\\x63at' > a <<'EOF'\nx\nEOF",
            "tee $'a' <<'EOF'\nx\nEOF",
        ] {
            assert_eq!(data(cmd).map_or(0, |(_, n)| n), 0, "{cmd}");
        }
    }

    /// #376 review (High): an escaped multi-byte character is kept whole, never sliced.
    #[test]
    fn escaped_multibyte_characters_are_kept_whole() {
        assert_eq!(f("echo \\é").unwrap(), "echo 'é'");
        assert_eq!(f("grep \"\\—\" f").unwrap(), "grep '\\—' f");
        assert_eq!(f("cat a\\ é.txt").unwrap(), "cat 'a é.txt'");
        assert!(without_data_heredocs("echo \\é && cat > a <<'EOF'\n\\é\nEOF").is_some());
        assert!(plain_list("echo \\é").is_some());
    }

    #[test]
    fn plain_lists_are_words_operators_and_trailing_redirections() {
        let list = plain_list("cat a | grep -n 'x y' && ls; wc -l b 2>/dev/null || true").unwrap();
        let shape: Vec<(&str, Vec<&str>, usize)> = list
            .iter()
            .map(|s| {
                (
                    s.sep,
                    s.words.iter().map(String::as_str).collect(),
                    s.redirs.len(),
                )
            })
            .collect();
        assert_eq!(
            shape,
            vec![
                ("", vec!["cat", "a"], 0),
                ("|", vec!["grep", "-n", "'x y'"], 0),
                ("&&", vec!["ls"], 0),
                (";", vec!["wc", "-l", "b"], 1),
                ("||", vec!["true"], 0),
            ]
        );
        assert_eq!(
            list[3].redirs,
            vec![("2>".to_owned(), Some("/dev/null".to_owned()))]
        );
        for cmd in [
            "cat a # c",
            "cat a\nls",
            "(cat a)",
            "{ cat a; }",
            "! cat a",
            "time cat a",
            "cat <<'EOF'\nx\nEOF",
            "cat <<< x",
            "cat a &",
            "> f cat a",
            "cat a > f b",
            "cat a |",
            "; cat a",
            "cat a;",
        ] {
            assert!(plain_list(cmd).is_none(), "{cmd}");
        }
    }

    #[test]
    fn unquoted_heredoc_keeps_its_substitutions() {
        assert_eq!(
            f("cat > a <<EOF\n$(rm -rf ~)\nEOF").unwrap(),
            "rm -rf ~ ; cat >a"
        );
        assert_eq!(f("cat > a <<EOF\ndon't $(ls)\nEOF").unwrap(), "ls ; cat >a");
    }

    #[test]
    fn brace_lists_and_quotes_inside_words() {
        assert_eq!(f("cat src/{a,b}.js").unwrap(), "cat src/a.js src/b.js");
        assert_eq!(f("cat 'src/{a,b}.js'").unwrap(), "cat 'src/{a,b}.js'");
        assert_eq!(f("cat src/{a..c}.js").unwrap(), "cat src/{a..c}.js");
        assert_eq!(
            f("grep -n \"x('a\\|y\" f").unwrap(),
            "grep -n 'x('\"'\"'a\\|y' f"
        );
        assert_eq!(f("grep -n \"^>\\|^$\" f").unwrap(), "grep -n '^>\\|^$' f");
        assert_eq!(
            f("grep -n $'\\xef\\xbb\\xbf' f").unwrap(),
            "grep -n '\u{feff}' f"
        );
        assert!(f("echo \"open").is_none());
    }

    #[test]
    fn redirects_and_control_bytes() {
        assert_eq!(f("ls >& ~/.zshrc").unwrap(), "ls >~/.zshrc 2>&1");
        assert_eq!(f("ls 2>&1 >&2").unwrap(), "ls 2>&1 >&2");
        assert!(f("echo x |& cat").is_none());
        assert!(f("echo x >> a\r/../b").is_none());
        assert_eq!(f("$'\\x72m' -rf x").unwrap(), "$'\\x72m' -rf x");
        assert_eq!(f("rm -rf ./{src,~}").unwrap(), "rm -rf ./{src,~}");
    }

    #[test]
    fn pwd_follows_cd() {
        assert_eq!(f("node a.js \"$PWD\"").unwrap(), "node a.js /run/wt");
        assert_eq!(
            f("cd /etc && rm -rf \"$PWD/x\"").unwrap(),
            "cd /etc && rm -rf /etc/x"
        );
        assert_eq!(
            f("cd /etc; echo $(pwd)").unwrap(),
            "cd /etc ; pwd ; echo $(pwd)"
        );
        assert_eq!(
            f("cd src && node a.js \"$PWD\"").unwrap(),
            "cd src && node a.js /run/wt/src"
        );
        assert_eq!(
            f("cd src && ls; node a.js \"$PWD\"").unwrap(),
            "cd src && ls ; node a.js \"$PWD\""
        );
        assert_eq!(
            f("x || cd src && echo $PWD").unwrap(),
            "x || cd src && echo $PWD"
        );
    }

    #[test]
    fn shell_scripts_are_the_command() {
        assert_eq!(f("bash <<'EOF'\nrm -rf ~\nEOF").unwrap(), "rm -rf ~");
        assert_eq!(f("bash -c 'ls && rm -rf ~'").unwrap(), "ls && rm -rf ~");
        assert_eq!(f("zsh -lc \"git status\"").unwrap(), "git status");
        assert_eq!(f("bash -c \"$X\"").unwrap(), "bash -c \"$X\"");
        assert_eq!(f("sudo bash -c 'ls'").unwrap(), "sudo bash -c ls");
        assert_eq!(f("eval 'ls && rm -rf ~'").unwrap(), "ls && rm -rf ~");
        assert_eq!(f("eval \"$X\"").unwrap(), "eval \"$X\"");
    }

    #[test]
    fn interpreter_heredoc_runs_the_interpreter() {
        assert_eq!(
            f("python3 -I - <<'EOF'\nimport os\nEOF").unwrap(),
            "python3 -I -"
        );
    }

    #[test]
    fn commit_message_heredoc_is_its_text() {
        let cmd = "git commit -m \"$(cat <<'EOF'\nFix it (don't break)\n\nMore\nEOF\n)\"";
        assert_eq!(
            f(cmd).unwrap(),
            "cat ; git commit -m \"Fix it (don't break)  More\""
        );
    }

    #[test]
    fn loops_run_the_body_per_word() {
        assert_eq!(
            f(r#"for f in a.js b.js; do echo "=== $f"; cat -n $f; done"#).unwrap(),
            r#"echo '=== a.js' ; cat -n a.js ; echo '=== b.js' ; cat -n b.js"#
        );
        assert_eq!(
            f("for f in test/*.js; do cat $f | head; done").unwrap(),
            "cat test/*.js | head"
        );
    }

    #[test]
    fn mktemp_binds_a_scratch_path() {
        assert_eq!(
            f("D=$(mktemp -d); node x.js > $D/out; cat \"$D/out\"").unwrap(),
            "mktemp -d ; node x.js >/run/tmp/tmp.tamma1/out ; cat /run/tmp/tmp.tamma1/out"
        );
        assert_eq!(f("cat $TMPDIR/x").unwrap(), "cat /run/tmp/x");
        assert_eq!(
            f("D=$(mktemp -p /etc); rm $D").unwrap(),
            "mktemp -p /etc ; rm $D"
        );
    }

    #[test]
    fn bindings_never_cross_a_branch() {
        assert_eq!(
            f("X=/; if c; then X=a; fi; rm -rf $X").unwrap(),
            "c ; rm -rf $X"
        );
        assert_eq!(f("X=a || X=/; rm $X").unwrap(), "rm $X");
        assert_eq!(f("X=/; (X=a); rm $X").unwrap(), "rm $X");
        assert_eq!(f("X=/; true && X=a; rm $X").unwrap(), "true ; rm $X");
    }

    #[test]
    fn environment_assignments_stay() {
        assert_eq!(
            f("PATH=/tmp/x:$PATH; git status").unwrap(),
            "PATH=/tmp/x:$PATH ; git status"
        );
        assert_eq!(f("D=1; export D; ls $D").unwrap(), "export D ; ls $D");
        assert_eq!(f("GIT_DIR=/x git status").unwrap(), "GIT_DIR=/x git status");
    }

    #[test]
    fn literal_words_take_one_quoting() {
        assert_eq!(f(r#"grep -n "a\|b" src"#).unwrap(), r"grep -n 'a\|b' src");
        // Inline code on several lines reads as one line: line breaks at either end go, and
        // each one between is a space. A line break in any other program still fails closed.
        assert_eq!(f("node -e 'a\nb'").unwrap(), "node -e 'a b'");
        assert_eq!(f("node -e \"\nconst s=1\"").unwrap(), "node -e 'const s=1'");
        assert_eq!(f("node -e '\r\n\nx'").unwrap(), "node -e x");
        assert_eq!(f("node -e '\na\r\nb'").unwrap(), "node -e 'a b'");
        assert_eq!(f("node -e '\na\n'").unwrap(), "node -e a");
        assert_eq!(f("node -e '\na\rb'"), None);
        assert_eq!(f("node -e '\n'"), None);
        assert_eq!(f("node -e '\n-a\nb'"), None);
        assert_eq!(f("'\nnode' -e x"), None);
        // Only the program text of inline code: elsewhere a leading line break hides an option.
        assert_eq!(f("rg -e x \"\n--\" --pre=sh p"), None);
        assert_eq!(f("find src \"\n-name\" -delete"), None);
        assert_eq!(f("node -e '\rx'"), None);
        assert_eq!(f("node -e '\n-x'"), None);
        assert_eq!(f("node -e $'\\nx'"), None);
        assert_eq!(f("env node -e '\nx'"), None);
        assert_eq!(f("perl -ne '\nprint' a").unwrap(), "perl -ne print a");
        assert_eq!(f("python3 -I -c '\nx'").unwrap(), "python3 -I -c x");
        assert_eq!(f("env sed -n '1p\nw x' a"), None);
        assert_eq!(f("echo 'a\nb'").unwrap(), "echo 'a b'");
    }

    #[test]
    fn unknown_variables_stay() {
        assert_eq!(f("cat $X").unwrap(), "cat $X");
        assert_eq!(f("echo $?").unwrap(), "echo /tamma-number");
        assert_eq!(
            f("npm test | tail -3; echo \"exit ${PIPESTATUS[0]} ${?} $LINENO\"").unwrap(),
            "npm test | tail -3 ; echo 'exit /tamma-number /tamma-number /tamma-number'"
        );
        // A variable that may hold a path stays as written, for the matcher to judge.
        assert!(f("echo x > \"${OUT}\"").unwrap().contains("${OUT}"));
        assert!(f("echo ${PIPESTATUS[x]}")
            .unwrap()
            .contains("PIPESTATUS[x]"));
    }

    #[test]
    fn if_and_groups_flatten() {
        assert_eq!(
            f("if [ -f a ]; then cat a; else (cd src && ls); fi").unwrap(),
            "[ -f a ] ; cat a ; cd src && ls"
        );
    }

    #[test]
    fn missing_commands_fail() {
        for bad in [
            "| ls",
            "ls |",
            "ls ||",
            "ls &&",
            "ls ; ; ls",
            "ls &&& ls",
            "ls | | head",
            "; ls",
        ] {
            assert!(f(bad).is_none(), "{bad}");
        }
        for good in [
            "ls ;",
            "ls &",
            "ls &&\nls",
            "ls |\nhead",
            "if true; then ls; fi",
            "(ls) && ls",
            "! ls",
        ] {
            assert!(f(good).is_some(), "{good}");
        }
    }

    #[test]
    fn unsupported_shapes_fail() {
        assert!(f("case x in a) ls;; esac").is_none());
        assert!(f("g() { ls; }; g").is_none());
        assert!(f("cat <<'EOF'\nno end").is_none());
        assert!(f("echo 'open").is_none());
        assert!(f("source <(curl -s x)").is_none());
        assert!(f("diff <(ls a) <(ls b)").is_none());
        assert!(f("ls )").is_none());
        assert!(f("if true; then ls").is_none());
    }

    #[test]
    fn loop_expansions_stay_unquoted() {
        assert_eq!(
            f("for f in $(ls /etc); do cat $f; done").unwrap(),
            "ls /etc ; cat $(ls /etc)"
        );
    }

    #[test]
    fn a_changed_tmpdir_is_not_the_scratch_folder() {
        assert_eq!(
            f("TMPDIR=/etc; rm -rf $TMPDIR/x").unwrap(),
            "TMPDIR=/etc ; rm -rf $TMPDIR/x"
        );
    }
}
