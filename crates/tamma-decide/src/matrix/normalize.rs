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
//!   `$?`, `$!`, `$$` and `$#` become a number. Any other variable stays as written, so the
//!   matcher treats it as an unknown path outside the folder; a value this pass cannot know (a
//!   substitution's output, a `${x%.js}` form, `$1`) becomes `$tamma_unread_value`, read the same.
//! - line continuations are joined first, as the shell does; comments are dropped; `case` runs
//!   every arm; a function call runs the function's body, and is read as the program written
//!   unless the definition certainly ran; `[ … ]` and `[[ … ]]` are `test`; `(( … ))` is
//!   a no-op whose substitutions run; an array assignment (`a=(…)`) leaves the name unbound; a
//!   process substitution (`<(…)`) is a part of its own and a pipe path in its word; a
//!   here-string is data unless a shell reads it;
//! - arithmetic (`(( … ))`, `$(( … ))`, `$[ … ]`, `for (( … ))`, a `[[` `-eq`, `let`, a
//!   `${a[i]}` subscript, a `${s:o:n}` range, `${!x}`) over a value not known before the command
//!   runs is [`Why::Dynamic`]: bash evaluates that value as an expression, subscripts and all;
//! - a line break inside a word (a multi-line `sed`, `awk` or `node -e` program) is written as a
//!   space and the part is marked ([`Part::line_breaks`]), with a second reading where it is
//!   `;` ([`Part::semis`]), so the matcher takes the higher and holds it at `shell.run` or
//!   above.
//!
//! The pass never gives up on valid shell: [`split`] returns its parts, or names why it could
//! not ([`Why`]). Text the shell itself would refuse is a syntax error (`shell.invalid`, with
//! the error); a script past a limit is `shell.oversize`, with the limit; valid shell in a shape
//! this pass does not model yet is `shell.opaque` with what was not read, and is a defect of
//! this pass (`tests/fixtures/shell-reader-corpus.jsonl` holds every command a run showed it
//! could not read). Every part this pass emits is classified by the matcher, which takes the
//! highest level among the parts.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

use super::inherited_env::InheritedEnv;

/// Most words a loop may expand to before the pass gives up.
const MAX_LOOP_WORDS: usize = 64;
/// Most bytes of flattened output.
const MAX_OUTPUT: usize = 256 * 1024;
/// Deepest nesting of loops, groups, substitutions and inner shells.
const MAX_DEPTH: usize = 8;
/// Deepest nesting of quotes, substitutions, groups and compound commands any reader walks:
/// past it a command is `shell.oversize`, so no recursive reader runs out of stack.
pub(crate) const MAX_NESTING: usize = 64;
/// More parts than this is left to the whole-command path and its own caps.
const MAX_PARTS: usize = 256;
/// The largest script file whose body is read as the command ([`State::script_body`]).
const MAX_SCRIPT_BYTES: u64 = 64 * 1024;
/// Most script files read inside one another while one body is tried
/// ([`State::script_body`]): a script that runs itself stops here.
const MAX_SCRIPT_TRIALS: usize = 4;

thread_local! {
    /// How many script bodies are being tried on this thread, one inside another.
    static SCRIPT_TRIALS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Runs `f` with no script file read as its body ([`State::script_body`],
/// [`State::interpreted`]): for a caller that reads each script itself, with its own bounds
/// and record of what it read (`hook_commands`), and wants each command as written.
pub(crate) fn without_script_files<T>(f: impl FnOnce() -> T) -> T {
    let kept = SCRIPT_TRIALS.with(|t| t.replace(MAX_SCRIPT_TRIALS));
    let out = f();
    SCRIPT_TRIALS.with(|t| t.set(kept));
    out
}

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
    /// A `[[ … ]]` test: its words, operators as words of their own.
    Cond(Vec<String>),
    /// A `(( … ))` arithmetic command, or the header of `for (( … ))`: its expression.
    Arith(String),
}

/// One simple command (or pipeline stage) and the operator joining it to the previous part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Part {
    pub sep: &'static str,
    pub text: String,
    /// A program's own words held line breaks, written here as spaces (`sed -i '1d<LF>2d' f`
    /// reads `sed -i '1d 2d' f`). In a sed, awk or perl program a line break can end a command,
    /// so this text is not exactly what runs: the matcher holds the part at `shell.run` or above.
    pub line_breaks: bool,
    /// When [`Part::line_breaks`] is set, the same text with each of those line breaks written
    /// as `;` (`sed -n '1p;w /tmp/x' f`): the matcher reads both and the higher decides.
    pub semis: Option<String>,
}

/// A flattened script: its parts, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Flat {
    pub parts: Vec<Part>,
    /// The folder the first part's `cd` surely enters: it is the line's first part, outside
    /// any branch, loop or function, into a folder that is there and can be entered. Every
    /// later part then runs there or where a later `cd` takes it, never where the line started.
    pub sure_cd: Option<String>,
    /// Some parts came from a shell of their own (`bash -c '…'`, flattened in place): what
    /// they do to their shell's variables (`unset`, `export`) never reaches the line's. Also set
    /// for an `eval` whose words are more than plain commands (a subshell, group, condition,
    /// loop, function or `&`): flattened, its brackets and keywords are gone, and an `unset`
    /// inside would read as one that surely ran.
    pub nested_shell: bool,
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

/// Why the pass gave no parts for a script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Why {
    /// Text no shell accepts (`ls |`, an unclosed quote, `fi` with no `if`), with what is wrong.
    Syntax(String),
    /// Valid shell past one of this pass's limits (size, nesting, parts).
    Limit(&'static str),
    /// Valid shell in a shape this pass does not model. Every one is a defect to fix: the
    /// shell reader never gives up on a command a shell accepts.
    Unsupported(&'static str),
    /// Valid shell whose effect is only known while it runs: arithmetic over a value not known
    /// here evaluates that value as an expression, and an array subscript in it runs any
    /// `$(…)` it holds (`x='a[$(rm -rf ~)]'; (( x ))`). Not a defect: the reader can never
    /// know it, so it is `shell.opaque` and always asks.
    Dynamic(&'static str),
}

/// What one read of a script gives: why it has no parts, or its parts.
pub(crate) enum Split {
    Unread(Why),
    Parts(Flat),
}

/// Lexes `command` once: refuses a list with a missing command, then flattens it. `env` is the
/// environment the agent's shell inherits ([`InheritedEnv`]).
pub(crate) fn split(
    command: &str,
    scratch: Option<&Path>,
    cwd: Option<&Path>,
    env: &InheritedEnv,
) -> Split {
    split_from(command, scratch, cwd, None, env)
}

/// [`split`], with the shell session's known `$OLDPWD` when the caller knows it
/// ([`super::MatchContext::oldpwd`]): `$OLDPWD` and `cd -` read as that folder until the line
/// itself may change directory or set `OLDPWD`.
pub(crate) fn split_from(
    command: &str,
    scratch: Option<&Path>,
    cwd: Option<&Path>,
    oldpwd: Option<&Path>,
    env: &InheritedEnv,
) -> Split {
    let command = join_continuations(command);
    if nesting_depth(&command) > MAX_NESTING {
        return Split::Unread(Why::Limit("nesting deeper than 64"));
    }
    let toks = match lex_checked(&command) {
        Ok(t) => t,
        Err(why) => return Split::Unread(why),
    };
    if names_extglob(&toks) {
        return Split::Unread(Why::Unsupported("`extglob` patterns (`@(…)`, `!(…)`)"));
    }
    if let Err(why) = well_formed_checked(&toks) {
        return Split::Unread(why);
    }
    match flatten_checked(&toks, scratch, cwd, oldpwd, env) {
        Ok(f) => Split::Parts(f),
        Err(why) => Split::Unread(why),
    }
}

/// Whether a `shopt` command names `extglob`. Once it is on, `@(a|b)`, `+(…)` and `!(…)` are
/// patterns, not a subshell after a word; the lexer reads them the second way, so the whole
/// script is left unread.
fn names_extglob(toks: &[Tok]) -> bool {
    let mut shopt = false;
    toks.iter().any(|t| match t {
        Tok::Word(w) => {
            let l = literal(w);
            let l = l.as_deref().unwrap_or(w);
            shopt |= l == "shopt";
            shopt && l == "extglob"
        }
        _ => {
            shopt = false;
            false
        }
    })
}

/// Whether the loop at the start of `toks` (`for NAME [in WORDS];` or `for (( … ))`) has a
/// `{ …; }` body where `do … done` would stand: bash accepts that, the reader does not read it.
fn loop_has_brace_body(toks: &[Tok]) -> bool {
    let mut j = 2;
    if matches!(toks.get(j), Some(Tok::Word(w)) if w == "in") {
        j += 1;
        while matches!(toks.get(j), Some(Tok::Word(_))) {
            j += 1;
        }
    }
    while matches!(toks.get(j), Some(Tok::Op(";") | Tok::Newline)) {
        j += 1;
    }
    matches!(toks.get(j), Some(Tok::Word(w)) if w == "{")
}

/// Flattens `command`, or returns `None` when the script is outside what the pass knows.
/// `scratch` is the run's scratch folder (`TMPDIR`); `cwd` is where the command starts.
pub(crate) fn flatten(
    command: &str,
    scratch: Option<&Path>,
    cwd: Option<&Path>,
    env: &InheritedEnv,
) -> Option<Flat> {
    match split(command, scratch, cwd, env) {
        Split::Parts(f) => Some(f),
        Split::Unread(_) => None,
    }
}

/// [`flatten`], with the shell session's known `$OLDPWD` ([`split_from`]).
pub(crate) fn flatten_from(
    command: &str,
    scratch: Option<&Path>,
    cwd: Option<&Path>,
    oldpwd: Option<&Path>,
    env: &InheritedEnv,
) -> Option<Flat> {
    match split_from(command, scratch, cwd, oldpwd, env) {
        Split::Parts(f) => Some(f),
        Split::Unread(_) => None,
    }
}

/// Whether `d`, a folder as [`shell_spelling`] writes it, is absolute: `/…`, or a drive path
/// (`C:/…`) on Windows.
fn absolute(d: &str) -> bool {
    d.starts_with('/') || Path::new(d).is_absolute()
}

/// Whether `d` is an absolute folder with nothing the shell expands in it.
fn plain_folder(d: &str) -> bool {
    absolute(d) && !d.contains(['$', '`', '*', '?', '[', '{', '~', '\\'])
}

/// The words of a part as the shell reads them; `None` when it cannot be split.
fn part_words(text: &str) -> Option<Vec<String>> {
    shlex::split(text)
}

/// The commands that may change the shell's folder or its variables in ways a line's own text
/// does not show (`eval "cd /"`, a sourced file, `exec`), or set `OLDPWD`/`PWD` by name
/// (`printf -v`, `read`, `declare`, `export`, …).
pub(crate) const FOLDER_OPAQUE: &[&str] = &[
    "eval",
    "source",
    ".",
    "exec",
    "builtin",
    "command",
    "enable",
    "alias",
    "unalias",
    "local",
    "readonly",
    "declare",
    "typeset",
    "export",
    "unset",
    "read",
    "mapfile",
    "readarray",
    "trap",
    "hash",
    "set",
    "shopt",
    "pushd",
    "popd",
    "dirs",
];

/// The agent shell session's `(PWD, OLDPWD)` after `command` ran in it successfully, from
/// `(pwd, oldpwd)` before (`None`: unknown), as far as the line itself shows. The shell keeps
/// both between calls only when the agent's harness keeps one shell; the caller weighs that
/// ([`super::MatchContext::oldpwd`]). Read through the shell reader, so quoting (`c''d`, `\cd`)
/// and heredoc bodies read as the shell reads them:
///
/// - a line that changes no folder and names no `PWD`, `OLDPWD` or `CDPATH` but as `$PWD` or
///   `$OLDPWD` leaves both as they were;
/// - a line whose only change of folder is a `cd` that is its first part, outside any branch,
///   into a folder that is there and can be entered ([`Flat::sure_cd`]) moves `PWD` there and
///   `OLDPWD` to where it was (so `cd "$OLDPWD"` swaps them, as the shell does);
/// - anything else (a `cd` that may not run or may fail, a second one, `pushd`, `popd`, a
///   folder change in a function, `eval`, `source`, any other way of setting `OLDPWD`, `PWD` or
///   `CDPATH`, a line the reader cannot read) leaves both unknown.
///
/// `env` is the environment the agent's shell inherits ([`InheritedEnv`]).
pub fn session_folders_after(
    command: &str,
    pwd: Option<&Path>,
    scratch: Option<&Path>,
    oldpwd: Option<&Path>,
    env: &InheritedEnv,
) -> (Option<std::path::PathBuf>, Option<std::path::PathBuf>) {
    const UNKNOWN: (Option<std::path::PathBuf>, Option<std::path::PathBuf>) = (None, None);
    let Some(pwd) = pwd.filter(|p| p.is_absolute()) else {
        return UNKNOWN;
    };
    // A parameter operation on them (`${OLDPWD:=/etc}`, `${PWD#/}`) may assign them, or reads
    // them in a way the folders do not follow: unknown, whatever it does.
    let operated = ["${OLDPWD", "${PWD", "${CDPATH", "${!"].iter().any(|name| {
        command
            .match_indices(name)
            .any(|(i, _)| !command[i + name.len()..].starts_with('}'))
    });
    if operated {
        return UNKNOWN;
    }
    let Some(flat) = flatten_from(command, scratch, Some(pwd), oldpwd, env) else {
        return UNKNOWN;
    };
    // `PWD`, `OLDPWD` and `CDPATH` may only be read, as `$PWD` or `$OLDPWD` the reader resolved
    // or left as they are: any other spelling (`OLDPWD+=x`, `${OLDPWD:=/etc}`, `printf -v
    // OLDPWD`) may set them.
    let joined = flat.joined();
    let rest = [
        "\"$OLDPWD\"",
        "${OLDPWD}",
        "$OLDPWD",
        "\"$PWD\"",
        "${PWD}",
        "$PWD",
    ]
    .iter()
    .fold(joined.clone(), |t, r| t.replace(r, " "));
    if rest.contains("PWD") || rest.contains("CDPATH") {
        return UNKNOWN;
    }
    let mut changes = 0usize;
    for part in &flat.parts {
        let Some(words) = part_words(&part.text) else {
            return UNKNOWN;
        };
        for w in &words {
            let name = w.rsplit(['/', '\\']).next().unwrap_or(w);
            if FOLDER_OPAQUE.contains(&name) {
                return UNKNOWN;
            }
            if name == "cd" {
                changes += 1;
            }
        }
        // A function's body, a subshell or a group: a `cd` inside it is counted above, and
        // whether it runs is not known.
        if part.text.contains(['(', '{']) && words.iter().any(|w| w.contains("cd")) {
            return UNKNOWN;
        }
    }
    if changes == 0 {
        return (Some(pwd.to_path_buf()), oldpwd.map(Path::to_path_buf));
    }
    match flat.sure_cd.as_deref() {
        Some(entered) if changes == 1 && plain_folder(entered) => (
            Some(std::path::PathBuf::from(entered)),
            Some(pwd.to_path_buf()),
        ),
        _ => UNKNOWN,
    }
}

/// Names a line may not read or write while the folder it is in is not known: system and
/// credential files, git's and the agents' own settings.
const SENSITIVE_NAMES: &[&str] = &[
    "passwd",
    "shadow",
    "group",
    "gshadow",
    "sudoers",
    "hosts",
    "config",
    "credentials",
    "netrc",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".git",
    ".ssh",
    ".aws",
    ".gnupg",
    ".kube",
    ".docker",
    ".claude",
    ".codex",
    ".cursor",
    ".github",
    ".vscode",
    ".idea",
    "settings.json",
    "settings.local.json",
    "known_hosts",
    "authorized_keys",
    "CLAUDE.md",
    "AGENTS.md",
    "node_modules",
    ".bin",
    "hooks",
];

fn sensitive_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    SENSITIVE_NAMES.iter().any(|s| s.eq_ignore_ascii_case(name))
        || lower.starts_with(".env")
        || lower.starts_with("id_")
        || [".pem", ".key", ".p12", ".pfx", ".kdbx"]
            .iter()
            .any(|ext| lower.ends_with(ext))
}

/// Whether every path `command` names, read with its `cd` to the shell session's previous
/// folder unknown, is one that folder cannot turn into something else that matters (gridcalc
/// v0.1.54 ask 38; [`crate::orchestrator::route::unknown_folder_only`]). The rules read the line
/// with that folder taken as `start`; where it really lands is not known, so:
///
/// - a relative redirect (`> settings.json`, `< config`) is refused: a write or a read there;
/// - a relative path must name something in a project folder that is there in `start`
///   (`src/*.js`), or a file or folder that is there in `start`, and no part of it may be a
///   system, credential or settings name ([`SENSITIVE_NAMES`]): `cat passwd`, `cat config` and
///   `cat .git/config` are refused;
/// - a word whose value the reader does not know (`$R/x`) is refused, but for an assignment;
/// - absolute paths are the rules' own to class, as they did.
///
/// `echo`, `printf`, `true`, `false` and `:` only print their words. Anything the reader cannot
/// read is refused. `env` is the environment the agent's shell inherits ([`InheritedEnv`]).
pub fn unknown_folder_words_ok(
    command: &str,
    start: &Path,
    scratch: Option<&Path>,
    env: &InheritedEnv,
) -> bool {
    let Some(flat) = flatten_from(command, scratch, Some(start), None, env) else {
        return false;
    };
    let relative_ok = |w: &str| {
        let comps = w
            .split('/')
            .filter(|c| !c.is_empty() && *c != ".")
            .collect::<Vec<_>>();
        if comps.is_empty() || comps.iter().any(|c| *c == ".." || sensitive_name(c)) {
            return false;
        }
        let first = start.join(comps[0]);
        if comps.len() > 1 {
            super::host_disk::metadata(&first).is_ok_and(|m| m.is_dir())
        } else {
            super::host_disk::symlink_metadata(&first).is_ok()
        }
    };
    let redirect_ok = |t: &str| {
        let t = t.trim_start_matches('&');
        (!t.is_empty() && t.chars().all(|c| c.is_ascii_digit()) || t == "-")
            || (plain_folder(t) && !t.split('/').any(sensitive_name))
    };
    for part in &flat.parts {
        let Some(words) = part_words(&part.text) else {
            return false;
        };
        let mut rest = words
            .iter()
            .skip_while(|w| w.split_once('=').is_some_and(|(k, _)| is_name(k)));
        let Some(program) = rest.next() else {
            continue;
        };
        let name = program.rsplit(['/', '\\']).next().unwrap_or(program);
        if name == "cd" {
            continue;
        }
        if program.contains(['$', '`']) {
            return false;
        }
        let prints = matches!(name, "echo" | "printf" | "true" | "false" | ":");
        let mut target = false;
        for w in rest {
            if target {
                if !redirect_ok(w) {
                    return false;
                }
                target = false;
                continue;
            }
            // A redirect, glued (`2>/dev/null`, `>out`) or with its target next.
            if let Some(i) = w.rfind(['>', '<']).filter(|i| {
                w[..*i]
                    .chars()
                    .all(|c| c.is_ascii_digit() || matches!(c, '&' | '>' | '<'))
            }) {
                let t = &w[i + 1..];
                if t.is_empty() {
                    target = true;
                } else if !redirect_ok(t) {
                    return false;
                }
                continue;
            }
            if w.contains(['$', '`']) {
                return false;
            }
            if prints || w.starts_with('-') || absolute(w) {
                if absolute(w) && w.split('/').any(sensitive_name) {
                    return false;
                }
                continue;
            }
            if !relative_ok(w) {
                return false;
            }
        }
        if target {
            return false;
        }
    }
    true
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

fn flatten_toks(
    toks: &[Tok],
    scratch: Option<&Path>,
    cwd: Option<&Path>,
    env: &InheritedEnv,
) -> Option<Flat> {
    flatten_checked(toks, scratch, cwd, None, env).ok()
}

fn flatten_checked(
    toks: &[Tok],
    scratch: Option<&Path>,
    cwd: Option<&Path>,
    oldpwd: Option<&Path>,
    env: &InheritedEnv,
) -> Result<Flat, Why> {
    // A listing (`$(ls …)`, `$(git ls-files …)`) is known only when no part of the script
    // may change what it lists, before it or beside it (a pipeline, a background job): a part
    // read after it that may is found only then, and the script is read again without
    // listings.
    match flatten_pass(toks, scratch, cwd, oldpwd, env, false) {
        (_, true) => flatten_pass(toks, scratch, cwd, oldpwd, env, true).0,
        (first, false) => first,
    }
}

/// One reading of a script, and whether a part after a known listing may change what it
/// lists (then the reading is not used).
fn flatten_pass(
    toks: &[Tok],
    scratch: Option<&Path>,
    cwd: Option<&Path>,
    oldpwd: Option<&Path>,
    env: &InheritedEnv,
    listings_off: bool,
) -> (Result<Flat, Why>, bool) {
    let mut st = new_state(scratch, cwd, env, listings_off);
    // The session's `$OLDPWD`, when the caller knows it: an absolute folder only.
    st.oldpwd = oldpwd.filter(|p| p.is_absolute()).map(shell_spelling);
    let r = st.read_all(toks);
    (r, st.listing_invalidated)
}

fn new_state(
    scratch: Option<&Path>,
    cwd: Option<&Path>,
    env: &InheritedEnv,
    listings_off: bool,
) -> State {
    State {
        env: env.clone(),
        vars: BTreeMap::new(),
        tmp_overridden: false,
        ifs_changed: false,
        status_assigned: false,
        scratch: scratch.map(shell_spelling),
        cwd: cwd.map(shell_spelling),
        start: cwd.map(shell_spelling),
        oldpwd: None,
        first_sure_cd: None,
        nested_shell: false,
        cdpath: env.may_be_set("CDPATH"),
        temp_seq: 0,
        out_len: 0,
        cond: 0,
        chain: 0,
        loop_top: None,
        loop_numbers: Vec::new(),
        next_and: false,
        cd_chain: false,
        sure_cd: false,
        negated: false,
        newline_value: false,
        line_breaks: false,
        split_words: false,
        git_changed: false,
        programs_changed: inherited_programs_changed(env),
        fs_changed: false,
        listings_off,
        listing_used: false,
        listing_invalidated: false,
        defined_fns: BTreeSet::new(),
        listing_slot: ListingSlot::None,
        fns: BTreeMap::new(),
        calling: Vec::new(),
        positional: None,
        dry: false,
        why: None,
        dynamic: None,
    }
}

impl State {
    /// Reads a whole script into its parts.
    fn read_all(&mut self, toks: &[Tok]) -> Result<Flat, Why> {
        let st = self;
        let mut parts = Vec::new();
        if st.seq(toks, 0, &mut parts).is_none() {
            return Err(st
                .why
                .take()
                .unwrap_or(Why::Unsupported("a shape the reader does not model")));
        }
        // An expansion that evaluates a value not known here as arithmetic is found while a word
        // is expanded, which reads on: the whole command is decided by it.
        if let Some(what) = st.dynamic {
            return Err(Why::Dynamic(what));
        }
        if parts.is_empty() {
            // A script of comments, blank lines or empty groups runs nothing: `:` says so.
            parts.push(Part {
                sep: ";",
                text: ":".to_owned(),
                line_breaks: false,
                semis: None,
            });
        }
        if parts.len() > MAX_PARTS {
            return Err(Why::Limit("more than 256 commands"));
        }
        Ok(Flat {
            parts,
            sure_cd: st.first_sure_cd.take(),
            nested_shell: st.nested_shell,
        })
    }
}

/// Whether a standalone `NAME=value` (not exported) or `read NAME` target can only matter through
/// later `$NAME` words. Only a script's own kind of name qualifies (an allowlist: lowercase, or
/// uppercase of at most four characters), and never a POSIX/bash/zsh special or tied parameter or
/// environment variable (checked case-insensitively for exact names and loader/shell prefixes),
/// nor one the agent's shell inherits (`env`: a program the script runs may read it).
pub fn assignment_is_local(name: &str, env: &InheritedEnv) -> bool {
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
    !names_a_setting(name) && !env.may_be_set(name)
}

/// Whether `name` is a variable a shell, the loader, a runtime, a package manager or a common
/// tool reads (`PATH`, `IFS`, `NODE_OPTIONS`, `GIT_DIR`, `HTTPS_PROXY`, ...), in any case.
pub(crate) fn names_a_setting(name: &str) -> bool {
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
    let upper = name.to_ascii_uppercase();
    EXACT_CI.contains(&upper.as_str())
        || PREFIX_CI.iter().any(|p| upper.starts_with(p))
        || PREFIX.iter().any(|p| name.starts_with(p))
}

fn is_op_byte(b: u8) -> bool {
    matches!(b, b';' | b'&' | b'|' | b'(' | b')' | b'<' | b'>' | b'\n')
}

/// Where [`join_continuations`] is in the text: code, a double-quoted string, a backquote
/// substitution, a `$( … )` or process substitution (with its open plain parentheses), or a
/// `${ … }` expansion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ctx {
    Code,
    Double,
    Back,
    Paren(u32),
    Brace,
}

/// Whether the byte before a `#` lets it start a comment (the `#` starts a word).
fn starts_word(prev: Option<&u8>) -> bool {
    prev.is_none_or(|p| {
        matches!(
            p,
            b' ' | b'\t' | b'\n' | b';' | b'&' | b'|' | b'(' | b')' | b'<' | b'>'
        )
    })
}

/// The text with every line continuation the shell removes taken out: a backslash-newline is
/// deleted before anything else is read, in code, in double quotes, in `$( … )`, backquotes
/// and `${ … }`, and in an unquoted heredoc body (where a continued line is joined before it is
/// compared with the end word). It stays as text inside single quotes, `$'…'` strings,
/// comments and quoted heredoc bodies. So `ls src\<LF>/a.js` is `ls src/a.js` and
/// `"$\<LF>(id)"` is `$(id)`, as the shell reads them (#320, third review H1). Linear: each
/// byte is looked at a bounded number of times.
pub(crate) fn join_continuations(src: &str) -> std::borrow::Cow<'_, str> {
    if !src.contains("\\\n") {
        return std::borrow::Cow::Borrowed(src);
    }
    let b = src.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut stack: Vec<Ctx> = vec![Ctx::Code];
    let mut pending: Vec<(String, bool, bool)> = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let ctx = stack.last().copied().unwrap_or(Ctx::Code);
        let c = b[i];
        if c == b'\\' {
            match b.get(i + 1) {
                Some(b'\n') => {}
                Some(&n) => {
                    out.push(c);
                    out.push(n);
                }
                None => out.push(c),
            }
            i += 2;
            continue;
        }
        if ctx == Ctx::Double {
            match c {
                b'"' => {
                    stack.pop();
                }
                b'`' => stack.push(Ctx::Back),
                b'$' if matches!(b.get(i + 1), Some(b'(' | b'{')) => {
                    stack.push(if b[i + 1] == b'(' {
                        Ctx::Paren(0)
                    } else {
                        Ctx::Brace
                    });
                    out.extend_from_slice(&b[i..i + 2]);
                    i += 2;
                    continue;
                }
                _ => {}
            }
            out.push(c);
            i += 1;
            continue;
        }
        match c {
            b'\'' => {
                let end = src[i + 1..].find('\'').map_or(b.len(), |n| i + 1 + n + 1);
                out.extend_from_slice(&b[i..end]);
                i = end;
                continue;
            }
            b'$' if b.get(i + 1) == Some(&b'\'') => {
                let mut j = i + 2;
                while j < b.len() && b[j] != b'\'' {
                    j += if b[j] == b'\\' { 2 } else { 1 };
                }
                let end = (j + 1).min(b.len());
                out.extend_from_slice(&b[i..end]);
                i = end;
                continue;
            }
            b'"' => stack.push(Ctx::Double),
            b'`' if ctx == Ctx::Back => {
                stack.pop();
            }
            b'`' => stack.push(Ctx::Back),
            b'$' | b'<' | b'>' if b.get(i + 1) == Some(&b'(') => {
                stack.push(Ctx::Paren(0));
                out.extend_from_slice(&b[i..i + 2]);
                i += 2;
                continue;
            }
            b'$' if b.get(i + 1) == Some(&b'{') => {
                stack.push(Ctx::Brace);
                out.extend_from_slice(b"${");
                i += 2;
                continue;
            }
            b'(' => {
                if let Some(Ctx::Paren(d)) = stack.last_mut() {
                    *d += 1;
                }
            }
            b')' => match stack.last_mut() {
                Some(Ctx::Paren(0)) => {
                    stack.pop();
                }
                Some(Ctx::Paren(d)) => *d -= 1,
                _ => {}
            },
            b'}' if ctx == Ctx::Brace => {
                stack.pop();
            }
            b'#' if starts_word(out.last()) => {
                let end = src[i..].find('\n').map_or(b.len(), |n| i + n);
                out.extend_from_slice(&b[i..end]);
                i = end;
                continue;
            }
            // A here-string's `<<<` is one operator: none of its `<`s starts a heredoc.
            b'<' if b[i..].starts_with(b"<<<") => {
                out.extend_from_slice(b"<<<");
                i += 3;
                continue;
            }
            b'<' if b[i..].starts_with(b"<<") => {
                let mut j = i + 2;
                let strip = b.get(j) == Some(&b'-');
                if strip {
                    j += 1;
                }
                while j < b.len() && matches!(b[j], b' ' | b'\t') {
                    j += 1;
                }
                if let Some((w, next)) = read_word(src, j) {
                    if let Some((delim, quoted)) = heredoc_delim(&w) {
                        pending.push((delim, strip, quoted));
                    }
                    j = next;
                }
                out.extend_from_slice(&b[i..j]);
                i = j;
                continue;
            }
            b'\n' if !pending.is_empty() => {
                out.push(b'\n');
                i += 1;
                for (delim, strip, quoted) in std::mem::take(&mut pending) {
                    i = copy_heredoc_body(src, i, &delim, strip, quoted, &mut out);
                }
                continue;
            }
            _ => {}
        }
        out.push(c);
        i += 1;
    }
    match String::from_utf8(out) {
        Ok(s) => std::borrow::Cow::Owned(s),
        // Only ASCII pairs were taken out, so the text stays UTF-8.
        Err(_) => std::borrow::Cow::Borrowed(src),
    }
}

/// Copies one heredoc body starting at `start` to `out`, up to and including its end line, and
/// returns where the text after it starts. An unquoted body's continued lines are joined first.
fn copy_heredoc_body(
    src: &str,
    start: usize,
    delim: &str,
    strip: bool,
    quoted: bool,
    out: &mut Vec<u8>,
) -> usize {
    let mut pos = start;
    while pos < src.len() {
        let mut line = String::new();
        let mut had_newline;
        loop {
            let end = src[pos..].find('\n').map_or(src.len(), |n| pos + n);
            let physical = &src[pos..end];
            had_newline = end < src.len();
            pos = if had_newline { end + 1 } else { src.len() };
            let odd = physical.bytes().rev().take_while(|b| *b == b'\\').count() % 2 == 1;
            if !quoted && odd && had_newline {
                line.push_str(&physical[..physical.len() - 1]);
                continue;
            }
            line.push_str(physical);
            break;
        }
        out.extend_from_slice(line.as_bytes());
        if had_newline {
            out.push(b'\n');
        }
        let cmp = if strip {
            line.trim_start_matches('\t')
        } else {
            line.as_str()
        };
        if cmp == delim {
            break;
        }
    }
    pos
}

/// One open construct, for [`nesting_depth`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum Nest {
    /// `"…"`.
    Double,
    /// An unquoted heredoc body: substitutions open, quotes are text.
    Body,
    /// `` `…` ``.
    Back,
    /// `(`, `$(`, `<(`, `>(`, each `(` of `((`.
    Paren,
    /// `${` or a `{` group.
    Brace,
    /// `if`, `for`, `while`, `until` or `select`, until its `fi` or `done`.
    Compound,
    /// A `case`, at the point [`CaseAt`] says.
    Case(CaseAt),
}

/// The deepest nesting of open quotes, substitutions, groups and compound commands in `src`,
/// read the way [`join_continuations`] reads the text, in one pass and with no recursion (an
/// unquoted heredoc body is walked once more, as text in quotes). A closer that matches nothing
/// is ignored, so a misread can only make the depth larger. It stops counting past
/// [`MAX_NESTING`].
pub(crate) fn nesting_depth(src: &str) -> usize {
    let mut max = depth_from(src, None, 0);
    let mut bodies = std::mem::take(&mut max.1);
    // Each unquoted body is read once, nested where its `<<` stood; bodies inside bodies are
    // read in turn, never by recursion.
    while let Some((range, base)) = bodies.pop() {
        if max.0 > MAX_NESTING {
            break;
        }
        let (d, more) = depth_from(&src[range.clone()], Some(base), range.start);
        max.0 = max.0.max(d);
        bodies.extend(more);
    }
    max.0
}

/// [`nesting_depth`] of `src` as code, or (`body` set) as an unquoted heredoc body nested
/// `body` deep, `src` starting `offset` bytes into the command. Returns the deepest nesting and
/// the unquoted bodies to read next (as ranges of the command), each with the depth its `<<`
/// stood at.
fn depth_from(
    src: &str,
    body: Option<usize>,
    offset: usize,
) -> (usize, Vec<(std::ops::Range<usize>, usize)>) {
    let b = src.as_bytes();
    let base = body.unwrap_or(0);
    let mut stack: Vec<Nest> = body.map(|_| Nest::Body).into_iter().collect();
    let mut bodies = Vec::new();
    let mut pending: Vec<(String, bool, bool, usize)> = Vec::new();
    let mut max = base;
    let mut cmd = true;
    let mut i = 0;
    while i < b.len() {
        let depth = base + stack.len() - usize::from(body.is_some());
        max = max.max(depth);
        if max > MAX_NESTING {
            return (max, bodies);
        }
        let top = stack.last().copied();
        let c = b[i];
        if c == b'\\' {
            i += 2;
            continue;
        }
        if matches!(top, Some(Nest::Double | Nest::Body)) {
            match c {
                b'"' if top == Some(Nest::Double) => {
                    stack.pop();
                }
                b'`' => stack.push(Nest::Back),
                b'$' if matches!(b.get(i + 1), Some(b'(' | b'{')) => {
                    stack.push(if b[i + 1] == b'(' {
                        Nest::Paren
                    } else {
                        Nest::Brace
                    });
                    cmd = b[i + 1] == b'(';
                    i += 2;
                    continue;
                }
                _ => {}
            }
            i += 1;
            continue;
        }
        // A backquote opens a command, so a word starts right after one.
        let at_word = i == 0 || starts_word(Some(&b[i - 1])) || b[i - 1] == b'`';
        if at_word && (c.is_ascii_alphabetic() || c == b'{' || c == b'}') {
            let n = if c.is_ascii_alphabetic() {
                b[i..]
                    .iter()
                    .take_while(|c| c.is_ascii_alphanumeric() || **c == b'_')
                    .count()
            } else {
                1
            };
            let ends = b.get(i + n).is_none_or(|c| {
                matches!(c, b' ' | b'\t' | b'\n' | b';' | b'&' | b'|' | b')' | b'`')
            });
            if ends {
                let word = &src[i..i + n];
                match (word, top) {
                    ("in", Some(Nest::Case(CaseAt::Head))) => {
                        stack.pop();
                        stack.push(Nest::Case(CaseAt::Pattern));
                    }
                    ("esac", Some(Nest::Case(CaseAt::Pattern | CaseAt::Body))) => {
                        stack.pop();
                    }
                    ("case", _) if cmd => stack.push(Nest::Case(CaseAt::Head)),
                    ("if" | "for" | "while" | "until" | "select", _) if cmd => {
                        stack.push(Nest::Compound);
                    }
                    ("fi" | "done", Some(Nest::Compound)) if cmd => {
                        stack.pop();
                    }
                    ("{", _) if cmd => stack.push(Nest::Brace),
                    ("}", Some(Nest::Brace)) if cmd => {
                        stack.pop();
                    }
                    _ => {}
                }
                cmd = cmd
                    && matches!(
                        word,
                        "if" | "then"
                            | "else"
                            | "elif"
                            | "while"
                            | "until"
                            | "do"
                            | "{"
                            | "}"
                            | "fi"
                            | "done"
                            | "esac"
                            | "time"
                            | "!"
                    );
                i += n;
                continue;
            }
        }
        match (c, top) {
            (b')', Some(Nest::Case(CaseAt::Pattern))) => {
                stack.pop();
                stack.push(Nest::Case(CaseAt::Body));
                cmd = true;
                i += 1;
                continue;
            }
            (b'(', Some(Nest::Case(CaseAt::Pattern))) => {
                i += 1;
                continue;
            }
            (b';', Some(Nest::Case(CaseAt::Body))) if matches!(b.get(i + 1), Some(b';' | b'&')) => {
                stack.pop();
                stack.push(Nest::Case(CaseAt::Pattern));
                // `;;&`: its `&` is read next, and opens nothing.
                i += 2;
                continue;
            }
            _ => {}
        }
        match c {
            b'\'' => {
                i = src[i + 1..].find('\'').map_or(b.len(), |n| i + n + 2);
                cmd = false;
                continue;
            }
            b'$' if b.get(i + 1) == Some(&b'\'') => {
                let mut j = i + 2;
                while j < b.len() && b[j] != b'\'' {
                    j += if b[j] == b'\\' { 2 } else { 1 };
                }
                i = (j + 1).min(b.len());
                cmd = false;
                continue;
            }
            b'"' => {
                stack.push(Nest::Double);
                cmd = false;
            }
            b'`' if top == Some(Nest::Back) => {
                stack.pop();
            }
            b'`' => {
                stack.push(Nest::Back);
                cmd = true;
            }
            b'$' if b.get(i + 1) == Some(&b'{') => {
                stack.push(Nest::Brace);
                cmd = false;
                i += 2;
                continue;
            }
            b'}' if top == Some(Nest::Brace) => {
                stack.pop();
            }
            b'(' => {
                stack.push(Nest::Paren);
                cmd = true;
            }
            b')' if top == Some(Nest::Paren) => {
                stack.pop();
                cmd = false;
            }
            b'#' if at_word => {
                i = src[i..].find('\n').map_or(b.len(), |n| i + n);
                continue;
            }
            b'<' if b[i..].starts_with(b"<<<") => {
                i += 3;
                continue;
            }
            b'<' if b[i..].starts_with(b"<<") => {
                let mut j = i + 2;
                let strip = b.get(j) == Some(&b'-');
                if strip {
                    j += 1;
                }
                while j < b.len() && matches!(b[j], b' ' | b'\t') {
                    j += 1;
                }
                if let Some((w, next)) = read_word(src, j) {
                    if let Some((delim, quoted)) = heredoc_delim(&w) {
                        pending.push((delim, strip, quoted, depth));
                    }
                    j = next;
                }
                i = j.max(i + 2);
                continue;
            }
            b'\n' if !pending.is_empty() => {
                i += 1;
                for (delim, strip, quoted, at) in std::mem::take(&mut pending) {
                    let start = i;
                    i = copy_heredoc_body(src, i, &delim, strip, quoted, &mut Vec::new());
                    if !quoted {
                        bodies.push((offset + start..offset + i, at));
                    }
                }
                cmd = true;
                continue;
            }
            b';' | b'&' | b'|' | b'\n' => cmd = true,
            b' ' | b'\t' => {}
            _ => cmd = false,
        }
        i += 1;
    }
    let open = base + stack.len() - usize::from(body.is_some());
    (max.max(open), bodies)
}

/// Splits a script into tokens, reading heredoc bodies after the line that names them.
/// Line continuations are joined first ([`join_continuations`]).
fn lex(src: &str) -> Option<Vec<Tok>> {
    lex_checked(&join_continuations(src)).ok()
}

/// [`lex`] of text whose line continuations are already joined, saying why it has no tokens.
fn lex_checked(src: &str) -> Result<Vec<Tok>, Why> {
    lex_with(src, true)
}

fn unclosed() -> Why {
    Why::Syntax("an unclosed quote, substitution or `${`".to_owned())
}

/// [`lex_checked`], refusing a comment unless `comments` is set.
fn lex_with(src: &str, comments: bool) -> Result<Vec<Tok>, Why> {
    if src.contains('\0') {
        return Err(Why::Syntax("a NUL byte".to_owned()));
    }
    let b = src.as_bytes();
    let mut i = 0;
    let mut toks = Vec::new();
    let mut pending: Vec<(usize, String, bool)> = Vec::new();
    let mut at_word_start = true;
    // Whether the next word is where a command starts (`[[` and `((` are keywords only there).
    let mut cmd_start = true;
    while i < b.len() {
        let c = b[i];
        match c {
            b' ' | b'\t' => {
                i += 1;
                at_word_start = true;
            }
            b'#' if at_word_start => {
                if !comments {
                    return Err(Why::Unsupported("a comment"));
                }
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'\n' => {
                i += 1;
                toks.push(Tok::Newline);
                at_word_start = true;
                cmd_start = true;
                for (idx, delim, strip) in std::mem::take(&mut pending) {
                    let (body, next) = read_heredoc(src, i, &delim, strip)?;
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
                let rest = &b[i..];
                let op: &'static str = if rest.starts_with(b";;&") {
                    ";;&"
                } else if rest.starts_with(b";;") {
                    ";;"
                } else if rest.starts_with(b";&") {
                    ";&"
                } else if rest.starts_with(b"&&") {
                    "&&"
                } else if rest.starts_with(b"||") {
                    "||"
                } else if rest.starts_with(b"|&") {
                    // `a |& b` is `a 2>&1 | b`.
                    toks.push(Tok::Redir("2>&1".to_owned()));
                    i += 2;
                    toks.push(Tok::Op("|"));
                    at_word_start = true;
                    cmd_start = true;
                    continue;
                } else if rest.starts_with(b"&>") {
                    let len = if b.get(i + 2) == Some(&b'>') { 3 } else { 2 };
                    toks.push(Tok::Redir(src[i..i + len].to_owned()));
                    i += len;
                    at_word_start = true;
                    continue;
                } else {
                    match c {
                        b'&' => "&",
                        b'|' => "|",
                        _ => ";",
                    }
                };
                i += op.len();
                toks.push(Tok::Op(op));
                at_word_start = true;
                cmd_start = true;
            }
            b'(' => {
                if cmd_start && b.get(i + 1) == Some(&b'(') {
                    if let Some((expr, next)) = arith_at(src, i) {
                        toks.push(Tok::Arith(expr.to_owned()));
                        i = next;
                        at_word_start = true;
                        cmd_start = false;
                        continue;
                    }
                }
                i += 1;
                toks.push(Tok::Open);
                at_word_start = true;
                cmd_start = true;
            }
            b')' => {
                i += 1;
                toks.push(Tok::Close);
                at_word_start = true;
                cmd_start = true;
            }
            b'<' | b'>' if b.get(i + 1) == Some(&b'(') => {
                // A process substitution is a word (`diff <(ls a) <(ls b)`).
                let (w, next) = read_word(src, i).ok_or_else(unclosed)?;
                toks.push(Tok::Word(w));
                i = next;
                at_word_start = false;
                cmd_start = false;
            }
            b'<' | b'>' => {
                if b[i..].starts_with(b"<<<") {
                    i += 3;
                    while i < b.len() && matches!(b[i], b' ' | b'\t') {
                        i += 1;
                    }
                    let (w, next) = read_word(src, i).ok_or_else(unclosed)?;
                    if w.is_empty() {
                        return Err(Why::Syntax("`<<<` with no word".to_owned()));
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
                    let (w, next) = read_word(src, i).ok_or_else(unclosed)?;
                    if w.is_empty() {
                        return Err(Why::Syntax("`<<` with no end word".to_owned()));
                    }
                    let (delim, quoted) = heredoc_delim(&w)
                        .ok_or(Why::Unsupported("a heredoc end word spelled with `$'…'`"))?;
                    pending.push((toks.len(), delim, strip));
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
                    // `>>`, `>|` and `<>` open a file: after them `&` duplicates nothing
                    // (zsh's `>>&2` appends both outputs to `2`).
                    let file = b.get(i) == Some(&b'>') || (c == b'>' && b.get(i) == Some(&b'|'));
                    if file {
                        i += 1;
                    }
                    if b.get(i) == Some(&b'&') {
                        i += 1;
                        if !file {
                            i = dup_end(b, i);
                        }
                    }
                    if b.get(i) == Some(&b'(') {
                        return Err(Why::Syntax("`(` right after a redirection".into()));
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
                    let redir = j < b.len()
                        && matches!(b[j], b'<' | b'>')
                        && !b[j..].starts_with(b"<<")
                        && b.get(j + 1) != Some(&b'(');
                    if redir {
                        let start = i;
                        i = j + 1;
                        let file = b.get(i) == Some(&b'>');
                        if file {
                            i += 1;
                        }
                        if b.get(i) == Some(&b'&') {
                            i += 1;
                            if !file {
                                i = dup_end(b, i);
                            }
                        }
                        toks.push(Tok::Redir(src[start..i].to_owned()));
                        continue;
                    }
                }
                let (w, next) = read_word(src, i).ok_or_else(unclosed)?;
                if cmd_start && w == "[[" {
                    let (words, after) = read_cond(src, next)?;
                    toks.push(Tok::Cond(words));
                    i = after;
                    at_word_start = true;
                    cmd_start = false;
                    continue;
                }
                cmd_start = cmd_start
                    && matches!(
                        w.as_str(),
                        "!" | "{"
                            | "then"
                            | "else"
                            | "elif"
                            | "do"
                            | "if"
                            | "while"
                            | "until"
                            | "time"
                    );
                // `for ((…))`: the arithmetic header follows `for` directly.
                if w == "for" {
                    let mut j = next;
                    while j < b.len() && matches!(b[j], b' ' | b'\t') {
                        j += 1;
                    }
                    if b[j..].starts_with(b"((") {
                        if let Some((expr, after)) = arith_at(src, j) {
                            toks.push(Tok::Word(w));
                            toks.push(Tok::Arith(expr.to_owned()));
                            i = after;
                            at_word_start = true;
                            continue;
                        }
                    }
                }
                toks.push(Tok::Word(w));
                i = next;
                at_word_start = false;
            }
        }
    }
    // A heredoc on the last line has an empty body: the shell reads it to the end of the text.
    for (idx, _, _) in pending {
        if let Tok::Heredoc { span, .. } = &mut toks[idx] {
            *span = (src.len(), src.len());
        }
    }
    Ok(toks)
}

/// The arithmetic of `((…))` or `$((…))` whose first `(` is at `open`: its expression and the
/// index after the closing `))`. `None` when the inner parenthesis does not close right before
/// the outer one, or the text holds a quote: then it is a subshell (`( (ls) )`) or a command
/// substitution, read as code.
fn arith_at(src: &str, open: usize) -> Option<(&str, usize)> {
    let inner_end = skip_paren(src, open + 2)?;
    if src.as_bytes().get(inner_end) != Some(&b')') {
        return None;
    }
    let expr = &src[open + 2..inner_end - 1];
    (!expr.contains(['\'', '"'])).then_some((expr, inner_end + 1))
}

/// The words of a `[[ … ]]` test after its `[[`, operators as words of their own, and the index
/// after its `]]`. Inside, `<`, `>`, `(`, `)`, `&&` and `||` belong to the test, and the word
/// after `=~` is a regular expression that may hold `|` and parentheses.
fn read_cond(src: &str, mut i: usize) -> Result<(Vec<String>, usize), Why> {
    let b = src.as_bytes();
    let mut words: Vec<String> = Vec::new();
    loop {
        while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\n') {
            i += 1;
        }
        if i >= b.len() {
            return Err(Why::Syntax("`[[` with no `]]`".to_owned()));
        }
        let ends = b[i..].starts_with(b"]]")
            && b.get(i + 2).is_none_or(|c| {
                matches!(
                    c,
                    b' ' | b'\t' | b'\n' | b';' | b'&' | b'|' | b')' | b'<' | b'>'
                )
            });
        if ends {
            return Ok((words, i + 2));
        }
        if b[i..].starts_with(b"&&") || b[i..].starts_with(b"||") {
            words.push(src[i..i + 2].to_owned());
            i += 2;
            continue;
        }
        if words.last().is_some_and(|w| w == "=~") {
            let start = i;
            let mut depth = 0u32;
            while i < b.len() {
                match b[i] {
                    b' ' | b'\t' | b'\n' if depth == 0 => break,
                    b'(' => depth += 1,
                    b')' if depth == 0 => break,
                    b')' => depth -= 1,
                    b'\\' => i += 1,
                    b'\'' => {
                        i += 1;
                        while i < b.len() && b[i] != b'\'' {
                            i += 1;
                        }
                    }
                    b'"' => {
                        i = skip_double(src, i + 1).ok_or_else(unclosed)?;
                        continue;
                    }
                    _ => {}
                }
                i += 1;
            }
            let end = i.min(b.len());
            words.push(src[start..end].to_owned());
            i = end;
            continue;
        }
        if matches!(b[i], b'(' | b')' | b'<' | b'>') {
            words.push(src[i..=i].to_owned());
            i += 1;
            continue;
        }
        let (w, next) = read_word(src, i).ok_or_else(unclosed)?;
        if w.is_empty() {
            return Err(Why::Syntax("an operator inside `[[ … ]]`".into()));
        }
        words.push(w);
        i = next;
    }
}

/// A heredoc end word as the shell reads it: quote removal only, nothing expanded (#376
/// review: `<<'EO"F'` ends at `EO"F`, `<<$X` at `$X`), and whether any of it was quoted.
///
/// - `'…'`: every character up to the next `'` is itself.
/// - `\c` outside quotes: `c` itself.
/// - `"…"`: every character up to the next `"` is itself, except that `\` before `$`, a
///   backquote, `"` or `\` is dropped.
/// - Anything else is itself.
///
/// `None` for a `$'…'` or `$"…"` word, whose decoding differs by shell: a body could then end
/// at a line one shell runs and another reads as text.
fn heredoc_delim(word: &str) -> Option<(String, bool)> {
    let mut delim = String::new();
    let mut quoted = false;
    let mut chars = word.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '$' if matches!(chars.peek(), Some('\'' | '"')) => return None,
            '\'' => {
                quoted = true;
                for c in chars.by_ref() {
                    if c == '\'' {
                        break;
                    }
                    delim.push(c);
                }
            }
            '"' => {
                quoted = true;
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' if matches!(chars.peek(), Some('$' | '`' | '"' | '\\')) => {
                            delim.extend(chars.next());
                        }
                        c => delim.push(c),
                    }
                }
            }
            '\\' => {
                quoted = true;
                delim.extend(chars.next());
            }
            c => delim.push(c),
        }
    }
    Some((delim, quoted))
}

/// Reads the heredoc body that starts at `start`, up to the line that is exactly `delim`, or to
/// the end of the text when no line is (the shell then ends the body there).
fn read_heredoc(src: &str, start: usize, delim: &str, strip: bool) -> Result<(String, usize), Why> {
    let mut pos = start;
    let mut body = String::new();
    while pos < src.len() {
        let end = src[pos..].find('\n').map_or(src.len(), |n| pos + n);
        let line = &src[pos..end];
        let cmp = if strip {
            line.trim_start_matches('\t')
        } else {
            line
        };
        if cmp == delim {
            return Ok((body, (end + 1).min(src.len())));
        }
        // bash keeps a carriage return as text, so `EOF\r` does not end the body there; a reader
        // that drops it would run the lines after as commands. Neither reading is taken.
        if cmp.strip_suffix('\r') == Some(delim) {
            return Err(Why::Unsupported(
                "a heredoc end line with a carriage return",
            ));
        }
        body.push_str(line);
        body.push('\n');
        pos = end + 1;
    }
    Ok((body, src.len()))
}

/// Reads one word as written: quotes, escapes, `$(…)`, `${…}`, backquotes and process
/// substitutions kept whole. `None` for an unclosed quote or substitution.
fn read_word(src: &str, start: usize) -> Option<(String, usize)> {
    let b = src.as_bytes();
    let mut i = start;
    while i < b.len() {
        match b[i] {
            b' ' | b'\t' => break,
            b'<' | b'>' if b.get(i + 1) == Some(&b'(') => i = skip_paren(src, i + 2)?,
            // An array assigned whole (`a=(1 2)`, `a+=(x)`): its list is part of the word.
            b'(' if array_assignment_prefix(&src[start..i]) => i = skip_paren(src, i + 1)?,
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
            b'$' if b.get(i + 1) == Some(&b'{') => i = skip_brace(src, i + 2)?,
            // `$[ 1 + 2 ]`, the old spelling of `$(( … ))`, is one word, spaces and all.
            b'$' if b.get(i + 1) == Some(&b'[') => {
                i = closing_bracket(b, i + 2)? + 1;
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

/// Whether a word so far is `NAME=` or `NAME+=`, so a `(` right after it opens an array.
fn array_assignment_prefix(w: &str) -> bool {
    w.strip_suffix('=')
        .map(|n| n.strip_suffix('+').unwrap_or(n))
        .is_some_and(is_name)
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

/// Index just past the `}` closing a `${` whose contents start at `i`: quotes, substitutions
/// and nested `${…}` inside (`${x:-'}'}`, `${x:-${y:-z}}`) are skipped whole.
fn skip_brace(src: &str, mut i: usize) -> Option<usize> {
    let b = src.as_bytes();
    while i < b.len() {
        match b[i] {
            b'}' => return Some(i + 1),
            b'\\' => i += 2,
            b'\'' => i += src[i + 1..].find('\'')? + 2,
            b'"' => i = skip_double(src, i + 1)?,
            b'`' => i = skip_backquote(b, i + 1)?,
            b'$' if b.get(i + 1) == Some(&b'(') => i = skip_paren(src, i + 2)?,
            b'$' if b.get(i + 1) == Some(&b'{') => i = skip_brace(src, i + 2)?,
            _ => i += 1,
        }
    }
    None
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

/// Where a `case` inside a substitution is, for [`skip_paren`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum CaseAt {
    /// After `case`, before `in`.
    Head,
    /// Reading an arm's patterns: the `)` after them closes nothing.
    Pattern,
    /// In an arm's body, until `;;`, `;&`, `;;&` or `esac`.
    Body,
}

/// Index just past the `)` closing a `$(` whose contents start at `i`. Heredocs inside are
/// skipped whole, so their text (apostrophes, brackets) never unbalances the scan, and a
/// `case` arm's pattern (`x)`, `(x)`) closes nothing.
fn skip_paren(src: &str, mut i: usize) -> Option<usize> {
    let b = src.as_bytes();
    let mut depth = 1;
    let mut pending: Vec<(String, bool)> = Vec::new();
    let mut cases: Vec<CaseAt> = Vec::new();
    while i < b.len() {
        let at_word = i == 0
            || matches!(
                b[i - 1],
                b' ' | b'\t' | b'\n' | b';' | b'&' | b'|' | b'(' | b')'
            );
        if at_word && (b[i].is_ascii_alphabetic()) {
            let n = b[i..]
                .iter()
                .take_while(|c| c.is_ascii_alphanumeric() || **c == b'_')
                .count();
            let ends = b
                .get(i + n)
                .is_none_or(|c| matches!(c, b' ' | b'\t' | b'\n' | b';' | b'&' | b'|' | b')'));
            if ends {
                match (&src[i..i + n], cases.last().copied()) {
                    ("case", Some(CaseAt::Body) | None) => cases.push(CaseAt::Head),
                    ("in", Some(CaseAt::Head)) => *cases.last_mut()? = CaseAt::Pattern,
                    ("esac", Some(CaseAt::Body | CaseAt::Pattern)) => {
                        cases.pop();
                    }
                    _ => {}
                }
            }
            i += n;
            continue;
        }
        match cases.last().copied() {
            Some(CaseAt::Pattern) if b[i] == b')' => {
                *cases.last_mut()? = CaseAt::Body;
                i += 1;
                continue;
            }
            // `(x)`: the optional `(` before a pattern opens nothing.
            Some(CaseAt::Pattern) if b[i] == b'(' => {
                i += 1;
                continue;
            }
            Some(CaseAt::Body) if b[i..].starts_with(b";;") || b[i..].starts_with(b";&") => {
                *cases.last_mut()? = CaseAt::Pattern;
                i += if b[i..].starts_with(b";;&") { 3 } else { 2 };
                continue;
            }
            _ => {}
        }
        match b[i] {
            // A comment runs to the end of its line: a `)` in it closes nothing.
            b'#' if at_word => {
                i = src[i..].find('\n').map_or(b.len(), |n| i + n);
                continue;
            }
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
            // A here-string's `<<<` is one operator: none of its `<`s starts a heredoc.
            b'<' if b[i..].starts_with(b"<<<") => {
                i += 3;
                continue;
            }
            b'<' if b[i..].starts_with(b"<<") => {
                i += 2;
                let strip = b.get(i) == Some(&b'-');
                if strip {
                    i += 1;
                }
                while i < b.len() && matches!(b[i], b' ' | b'\t') {
                    i += 1;
                }
                let (w, next) = read_word(src, i)?;
                let (delim, _) = heredoc_delim(&w)?;
                pending.push((delim, strip));
                i = next;
                continue;
            }
            b'\n' if !pending.is_empty() => {
                let mut pos = i + 1;
                for (delim, strip) in std::mem::take(&mut pending) {
                    let (_, next) = read_heredoc(src, pos, &delim, strip).ok()?;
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
    // An unquoted leading `=` before a name is zsh's `=cmd` expansion (the program's path),
    // not text: quoted back as `'=cmd'` it would read as a typed word (`printf =cmd …`,
    // `cat =ls`). A `=` alone or before another `=` is an operand or text (`test x = y`,
    // `echo ====`): no program's path comes of it.
    if word.starts_with('=') && word.as_bytes().get(1).is_some_and(|c| *c != b'=') {
        return None;
    }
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
/// the text and the index after the closing quote, as bash decodes it. `\a \b \e \E \f \n \r
/// \t \v \\ \' \" \?`, octal `\nnn`, `\xHH`, `\uHHHH`, `\UHHHHHHHH` and `\cX` are decoded; any
/// other escape stays as written (`\q` is `\q`). A NUL ends the string, as it ends the argument
/// in the real command. Bytes that are not UTF-8 read as U+FFFD. `None` only when the string
/// never closes.
fn ansi_c(word: &str, start: usize) -> Option<(String, usize)> {
    let b = word.as_bytes();
    let mut bytes = Vec::new();
    let mut ended = false;
    let mut j = start;
    let hex = |from: usize, max: usize| -> (u32, usize) {
        let digits = b[from..]
            .iter()
            .take(max)
            .take_while(|c| c.is_ascii_hexdigit())
            .count();
        let value = u32::from_str_radix(&word[from..from + digits], 16).unwrap_or(0);
        (value, digits)
    };
    loop {
        let mut out = [0u8; 4];
        let piece: &[u8] = match *b.get(j)? {
            b'\'' => break,
            b'\\' => {
                let e = *b.get(j + 1)?;
                j += 2;
                match e {
                    b'a' => &[0x07],
                    b'b' => &[0x08],
                    b'e' | b'E' => &[0x1b],
                    b'f' => &[0x0c],
                    b'n' => b"\n",
                    b'r' => b"\r",
                    b't' => b"\t",
                    b'v' => &[0x0b],
                    b'\\' => b"\\",
                    b'\'' => b"'",
                    b'"' => b"\"",
                    b'?' => b"?",
                    b'0'..=b'7' => {
                        let digits = b[j - 1..]
                            .iter()
                            .take(3)
                            .take_while(|c| (b'0'..=b'7').contains(c))
                            .count();
                        let v = u32::from_str_radix(&word[j - 1..j - 1 + digits], 8).unwrap_or(0);
                        j += digits - 1;
                        out[0] = (v & 0xff) as u8;
                        &out[..1]
                    }
                    b'x' => match hex(j, 2) {
                        (_, 0) => b"\\x",
                        (v, n) => {
                            j += n;
                            out[0] = (v & 0xff) as u8;
                            &out[..1]
                        }
                    },
                    b'u' | b'U' => match hex(j, if e == b'u' { 4 } else { 8 }) {
                        (_, 0) if e == b'u' => b"\\u",
                        (_, 0) => b"\\U",
                        (v, n) => {
                            j += n;
                            char::from_u32(v)
                                .unwrap_or(char::REPLACEMENT_CHARACTER)
                                .encode_utf8(&mut out)
                                .as_bytes()
                        }
                    },
                    b'c' => match b.get(j) {
                        Some(&c) if c != b'\'' => {
                            j += 1;
                            out[0] = c & 0x1f;
                            &out[..1]
                        }
                        _ => b"\\c",
                    },
                    _ => {
                        // Not an escape bash knows: the backslash and the character stay.
                        j -= 1;
                        b"\\"
                    }
                }
            }
            _ => {
                j += 1;
                &b[j - 1..j]
            }
        };
        if piece.contains(&0) {
            ended = true;
        }
        if !ended {
            bytes.extend_from_slice(piece);
        }
    }
    Some((String::from_utf8_lossy(&bytes).into_owned(), j + 1))
}

/// Whether a flattened part is `cd -`, its printing of the folder at most sent to `/dev/null`.
fn back_to_oldpwd(text: &str) -> bool {
    let mut words = text.split(' ').filter(|w| !w.is_empty());
    words.next() == Some("cd")
        && matches!(words.next(), Some("-" | "~-"))
        && words.all(|w| matches!(w, ">/dev/null" | "1>/dev/null" | "2>/dev/null" | "2>&1"))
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

/// The characters the shell splits an unquoted value at while `IFS` is unset.
const IFS_DEFAULT: [char; 3] = [' ', '\t', '\n'];

/// Where [`State::expand`] split a known value into words: a character no command text holds
/// (a command that holds it is not split), replaced by a space when the words are written.
const WORD_BREAK: char = '\u{1}';

/// A known value written outside quotes as the words the shell splits it into, when each
/// word reads back as itself (no glob, no leading `-` or `~`).
fn plain_words(value: &str) -> Option<String> {
    let words: Vec<String> = value
        .split(IFS_DEFAULT)
        .filter(|w| !w.is_empty())
        .map(|w| substitute(&Value::Literal(w.to_owned()), false))
        .collect::<Option<_>>()?;
    (!words.is_empty()).then(|| words.join(&WORD_BREAK.to_string()))
}

/// What `seq [FIRST [INCR]] LAST` prints, one number a line, when every argument is a plain
/// integer (no option, no format, no fraction, no leading zero), `INCR` is not zero, and it
/// prints from 1 to [`MAX_LOOP_WORDS`] numbers: the counting loops agents write
/// (`for i in $(seq 1 3)`). Anything else is not known here.
fn seq_output(args: &[&str]) -> Option<String> {
    fn int(w: &str) -> Option<i64> {
        let l = literal(w)?;
        let digits = l.strip_prefix('-').unwrap_or(&l);
        let plain = !digits.is_empty()
            && digits.len() <= 9
            && digits.bytes().all(|b| b.is_ascii_digit())
            && (digits == "0" || !digits.starts_with('0'))
            && l != "-0";
        plain.then(|| l.parse().ok()).flatten()
    }
    let nums: Vec<i64> = args.iter().map(|w| int(w)).collect::<Option<_>>()?;
    let (first, incr, last) = match nums[..] {
        [last] => (1, 1, last),
        [first, last] => (first, 1, last),
        [first, incr, last] => (first, incr, last),
        _ => return None,
    };
    let count = match incr {
        0 => return None,
        i if i > 0 && first <= last => (last - first) / i + 1,
        i if i < 0 && first >= last => (first - last) / -i + 1,
        _ => return None,
    };
    if !(1..=MAX_LOOP_WORDS as i64).contains(&count) {
        return None;
    }
    let out: Vec<String> = (0..count).map(|k| (first + k * incr).to_string()).collect();
    Some(out.join("\n"))
}

/// Where a word being expanded sits, for a listing of tracked files ([`State::tracked_listing`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ListingSlot {
    /// Anywhere else: an assignment, a redirection target, the program, a word with more
    /// after it, a substitution inside a word or inside quotes.
    None,
    /// The whole last argument of a command, unquoted.
    Last,
    /// The same, of a program whose every option only reads ([`super::matcher::OPTIONS_ONLY_READ`]).
    LastOfReader,
}

/// Whether `word` is one `$(…)` substitution and nothing else, unquoted (not `$((…))`).
fn whole_substitution(word: &str) -> bool {
    word.starts_with("$(") && !word.starts_with("$((") && skip_paren(word, 2) == Some(word.len())
}

/// Where a `>&`/`<&` redirection's descriptor ends, from `at` just after the `&`: one `-` or
/// the digits there when the word ends with them (`>&2`, `2>&-`), else `at`, so the word is a
/// file (`>&2foo` writes `2foo` in bash and zsh, as `>&foo` and `>&1-2` do).
fn dup_end(b: &[u8], at: usize) -> usize {
    let mut i = at;
    if b.get(i) == Some(&b'-') {
        i += 1;
    } else {
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
    }
    let ends = b
        .get(i)
        .is_none_or(|c| c.is_ascii_whitespace() || b";&|<>()".contains(c));
    if ends {
        i
    } else {
        at
    }
}

/// Names that, set, change which program a name finds: the path (zsh ties `path` to `PATH`
/// and `fpath` to `FPATH`), a file the shell runs first (`BASH_ENV`, `ENV`, zsh's `ZDOTDIR`),
/// and zsh's tables of functions, aliases and command paths.
const PROGRAM_NAMES: &[&str] = &[
    "PATH",
    "BASH_ENV",
    "ENV",
    "path",
    "fpath",
    "FPATH",
    "ZDOTDIR",
    "functions",
    "aliases",
    "galiases",
    "saliases",
    "commands",
];

/// Whether a part may make a program name find something else: an alias or `shopt`/`setopt`
/// (which turn aliases on), `hash`, `enable`, `autoload`, a sourced file or an `eval` (either
/// may define a function this pass doesn't see), or one of [`PROGRAM_NAMES`] assigned. A
/// program not known here may be any of them.
fn may_redefine_programs(text: &str) -> bool {
    let Some(part) = part_of(text) else {
        return true;
    };
    if part
        .assigned
        .iter()
        .any(|n| PROGRAM_NAMES.contains(&n.as_str()))
    {
        return true;
    }
    match part.program {
        Program::None => false,
        Program::Unknown => true,
        // `printf -v PATH …` and `%n` assign names; a number directive evaluates arithmetic.
        Program::Named(p, args) if p == "printf" => !printf_prints_only(text, &args),
        Program::Named(p, _) => matches!(
            p.as_str(),
            "alias"
                | "unalias"
                | "shopt"
                | "setopt"
                | "hash"
                | "enable"
                | "autoload"
                | "source"
                | "."
                | "eval"
        ),
    }
}

/// Whether a `printf` part only prints: its format (`args[0]`) is typed whole, starts with none
/// of `-`, `~`, `=`, and each directive prints text
/// ([`super::matcher::printf_format_prints_text`]); and the part holds no `{` or `~` the shell
/// may expand into another format or an option (`printf {-v,PATH} …`, `printf ~+ …`).
fn printf_prints_only(text: &str, args: &[Option<String>]) -> bool {
    let Some(Some(format)) = args.first() else {
        return false;
    };
    !text.contains(['{', '~'])
        && !format.starts_with(['-', '~', '='])
        && !format.contains(UNREAD_VALUE)
        && super::matcher::printf_format_prints_text(format)
}

/// The program a part runs, read from its text as the shell reads it.
enum Program {
    /// Only assignments.
    None,
    /// A program word not known here, or text this can't read.
    Unknown,
    /// The program and the words after it, each literal or `None`.
    Named(String, Vec<Option<String>>),
}

/// A part's words as the shell reads them.
struct PartWords {
    /// The names it assigns, before its program or after `time`/`!`.
    assigned: Vec<String>,
    program: Program,
    /// Whether a redirection may write a file: any `>`, `>>`, `>|`, `<>` or `>&`/`&>` to a
    /// file but `/dev/null`. Duplicating or closing a descriptor writes nothing.
    writes: bool,
}

/// Whether `r` is a whole redirection that duplicates or closes a descriptor: optional
/// digits, a single `>&` or `<&`, then digits or one `-` (`2>&1`, `>&-`, `3<&0`). `>>&2`,
/// `>|&2`, `<>&2` and `>&1-2` are not: each names a file.
fn is_dup(r: &str) -> bool {
    let r = r.trim_start_matches(|c: char| c.is_ascii_digit());
    let Some(fd) = r.strip_prefix(">&").or_else(|| r.strip_prefix("<&")) else {
        return false;
    };
    is_fd(fd)
}

/// A descriptor after `>&`/`<&`: digits, or one `-` (close).
fn is_fd(fd: &str) -> bool {
    fd == "-" || !fd.is_empty() && fd.bytes().all(|b| b.is_ascii_digit())
}

/// `text` read as one simple command, or `None` when it can't be lexed.
fn part_of(text: &str) -> Option<PartWords> {
    let toks = lex(text)?;
    let mut writes = false;
    for (k, t) in toks.iter().enumerate() {
        let Tok::Redir(r) = t else { continue };
        if !r.contains('>') {
            continue;
        }
        let dup = is_dup(r);
        let to_null = matches!(toks.get(k + 1), Some(Tok::Word(w)) if literal(w.as_str()).as_deref() == Some("/dev/null"));
        if !(dup || to_null) {
            writes = true;
        }
    }
    let mut words = toks
        .iter()
        .map_while(|t| match t {
            Tok::Word(w) => Some(w.as_str()),
            _ => None,
        })
        .peekable();
    let mut assigned = Vec::new();
    // `NAME=`, `NAME+=` and `NAME[KEY]=` (zsh's `functions[grep]=…` defines `grep`).
    fn assignment(w: &str) -> Option<&str> {
        let lhs = w.split_once('=')?.0;
        let lhs = lhs.strip_suffix('+').unwrap_or(lhs);
        let name = lhs
            .split_once('[')
            .filter(|(_, rest)| rest.ends_with(']'))
            .map_or(lhs, |(n, _)| n);
        is_name(name).then_some(name)
    }
    let mut assignments_here = true;
    let program = loop {
        if assignments_here {
            while let Some(n) = words.peek().and_then(|w| assignment(w)) {
                assigned.push(n.to_owned());
                words.next();
            }
        }
        let Some(w) = words.next() else {
            break Program::None;
        };
        let Some(p) = literal(w) else {
            break Program::Unknown;
        };
        // A wrapper that runs a builtin, with the options it takes; `time` and `!` are
        // reserved words, and assignments may follow them.
        let options: &[&str] = match p.as_str() {
            "builtin" => &["--"],
            "command" => &["-p", "-v", "-V", "--"],
            "time" => &["-p"],
            "!" => &[],
            _ => break Program::Named(p, words.map(literal).collect()),
        };
        assignments_here = matches!(p.as_str(), "time" | "!");
        let mut unknown = false;
        while let Some(w) = words.peek() {
            match literal(w) {
                // `--` ends the options: `command -- -p` runs a program named `-p`.
                Some(l) if l == "--" && options.contains(&"--") => {
                    words.next();
                    break;
                }
                Some(l) if options.contains(&l.as_str()) => {
                    words.next();
                }
                Some(l) if !l.starts_with('-') || l == "-" => break,
                _ => {
                    unknown = true;
                    break;
                }
            }
        }
        if unknown {
            break Program::Unknown;
        }
    };
    Some(PartWords {
        assigned,
        program,
        writes,
    })
}

/// Whether a part may change files: anything but a program known only to read (and print),
/// with no assignment before it (`LD_PRELOAD=…`, `GIT_EXTERNAL_DIFF=…` change what it runs)
/// and no redirection that writes. `git` reads with one of [`GIT_READS`] and no option that
/// writes a file or runs a program; `sort` with no output file, temporary folder or program;
/// `uniq` with one name at most (`-` is a name).
fn may_change_fs(text: &str) -> bool {
    let Some(part) = part_of(text) else {
        return true;
    };
    if part.writes {
        return true;
    }
    let (p, args) = match part.program {
        Program::None => return false,
        Program::Unknown => return true,
        Program::Named(p, args) => (p, args),
    };
    if !part.assigned.is_empty() {
        return true;
    }
    // `printf` assigns (`-v`, `%n`) or evaluates arithmetic (`%d` on `a[$(…)]`) unless its
    // format only prints text; its operands are then only printed.
    if p == "printf" {
        return !printf_prints_only(text, &args);
    }
    let Some(args) = args.into_iter().collect::<Option<Vec<String>>>() else {
        return !matches!(
            p.as_str(),
            "cd" | "echo"
                | "true"
                | "false"
                | ":"
                | "test"
                | "["
                | "cat"
                | "ls"
                | "head"
                | "tail"
                | "wc"
                | "grep"
                | "egrep"
                | "fgrep"
                | "stat"
                | "du"
                | "basename"
                | "dirname"
                | "realpath"
                | "readlink"
                | "shasum"
                | "sha1sum"
                | "sha256sum"
                | "md5sum"
                | "cksum"
        );
    };
    match p.as_str() {
        "cd" | "pwd" | "echo" | "true" | "false" | ":" | "test" | "[" | "cat" | "ls" | "head"
        | "tail" | "wc" | "grep" | "egrep" | "fgrep" | "stat" | "du" | "basename" | "dirname"
        | "realpath" | "readlink" | "shasum" | "sha1sum" | "sha256sum" | "md5sum" | "cksum"
        | "which" | "type" => false,
        "sort" => args.iter().any(|a| {
            // Any unique prefix of `--output`, `--compress-program` or
            // `--temporary-directory` (`--co`, `--t`).
            ["--o", "--co", "--t", "-T"]
                .iter()
                .any(|o| a.starts_with(o))
                || (a.starts_with('-') && !a.starts_with("--") && a.contains(['o', 'T']))
        }),
        "uniq" => {
            let mut operands = 0;
            let mut options = true;
            for a in &args {
                if options && a == "--" {
                    options = false;
                } else if !(options && a.starts_with('-') && a != "-") {
                    operands += 1;
                }
            }
            operands > 1
        }
        "git" => {
            !args
                .first()
                .is_some_and(|a| GIT_READS.contains(&a.as_str()))
                || args.iter().any(|a| {
                    ["--output", "--ext-diff", "--textconv"]
                        .iter()
                        .any(|o| a.starts_with(o))
                })
        }
        _ => true,
    }
}

/// Whether the environment the agent's shell inherits may make a program name find something
/// else: a function bash imports (`BASH_FUNC_NAME%%`) or a file it runs first (`BASH_ENV`,
/// `ENV`).
fn inherited_programs_changed(env: &InheritedEnv) -> bool {
    // Names come upper-cased on Windows, where `bash_env` is `BASH_ENV`.
    env.any_name(|k| {
        k.to_str()
            .is_none_or(|k| k.starts_with("BASH_FUNC_") || matches!(k, "BASH_ENV" | "ENV"))
    })
}

/// The `git` subcommands that read and change nothing `git ls-files` reads.
const GIT_READS: &[&str] = &["ls-files", "status", "diff", "log", "show", "rev-parse"];

/// Whether a part may change what `git ls-files` reads: it runs `git` with anything but one
/// of [`GIT_READS`] right after it (global options included), or names `.git` or a `GIT_…`
/// variable anywhere.
fn may_change_git(text: &str) -> bool {
    if names_git_dir(text) || text.contains("GIT_") {
        return true;
    }
    let words: Vec<&str> = text.split(' ').collect();
    words.iter().enumerate().any(|(i, w)| {
        let program = w.trim_matches(['\'', '"']);
        (program == "git" || program.ends_with("/git"))
            && (!words
                .get(i + 1)
                .is_some_and(|next| GIT_READS.contains(next))
                // A read that runs a program or writes a file, or a word not known here.
                || words[i + 1..].iter().any(|a| {
                    literal(a).as_deref() != Some(*a)
                        || ["--output", "--ext-diff", "--textconv"]
                            .iter()
                            .any(|o| a.starts_with(o))
                }))
    })
}

/// Whether every `git ls-files` in `command` lists what the index of the folder it is asked
/// about holds before the line runs: no part of the line (a loop's body is unrolled, so a later
/// iteration counts too; a part after the listing counts as well where the line has an `&` or
/// `|`, since a part put in the background or in a pipeline runs while the listing does) may
/// change git's state,
/// change files or redefine a program; no part before the last listing changes folder (`cd`,
/// `pushd`, `popd`: `cd /other/repo && cat $(git ls-files)` lists another checkout); and the
/// inherited environment (`env`) does not redefine programs either. `false` for a line this pass
/// cannot read or with no listing.
pub(crate) fn listing_unchanged_before(
    command: &str,
    cwd: Option<&Path>,
    env: &InheritedEnv,
) -> bool {
    let Some(flat) = flatten(command, None, cwd, env) else {
        return false;
    };
    let Some(last) = flat.parts.iter().rposition(|p| p.text == "git ls-files") else {
        return false;
    };
    // Read past the wrappers that run a builtin (`builtin cd`, `command cd`, `time cd`,
    // `! cd`); a part this cannot read may be one.
    let moves = |text: &str| match part_of(text).map(|p| p.program) {
        Some(Program::Named(p, _)) => {
            matches!(p.as_str(), "cd" | "pushd" | "popd") || p.ends_with("/cd")
        }
        Some(Program::None) => false,
        Some(Program::Unknown) | None => true,
    };
    let unchanged =
        |text: &str| !may_change_git(text) && !may_change_fs(text) && !may_redefine_programs(text);
    // A part after the listing runs while it does only where the line, or a substitution in
    // it, puts something in the background, in a pipeline or in a process substitution
    // (`cat $(git ls-files) & git add .env`, `echo $(cat $(git ls-files) & git add .env)`,
    // `cat <(cat $(git ls-files)) >(git add .env)`): the flattened parts no longer show which.
    let side_by_side =
        runs_side_by_side(command, 0) || flat.parts.iter().any(|p| p.text.contains(PROCESS_PIPE));
    // After the listing, a value a substitution gave (the listing itself, in its consumer:
    // `cat $(git ls-files)`) is not taken as a name of `.git`; whether the part may change
    // files or programs is read from its own text, values unknown included
    // (`sort $(cat args)` may be `sort -o file`).
    let unchanged_after = |text: &str| {
        !may_change_git(&text.replace(UNREAD_VALUE, "_"))
            && !may_change_fs(text)
            && !may_redefine_programs(text)
    };
    !inherited_programs_changed(env)
        && !flat.parts[..last].iter().any(|p| moves(&p.text))
        && flat.parts[..last].iter().all(|p| unchanged(&p.text))
        && (!side_by_side || flat.parts[last..].iter().all(|p| unchanged_after(&p.text)))
}

/// Whether `command` may run two of its commands at once: an `&`, `|` or `|&` in it or in any
/// command or process substitution it holds (heredoc bodies included), or any process
/// substitution at all. A line this cannot read, or nested past 8 levels, may.
fn runs_side_by_side(command: &str, depth: usize) -> bool {
    if depth > 8 {
        return true;
    }
    let Ok(toks) = lex_checked(&join_continuations(command)) else {
        return true;
    };
    let inner = |bodies: Option<Vec<String>>| {
        bodies.is_none_or(|b| b.iter().any(|body| runs_side_by_side(body, depth + 1)))
    };
    toks.iter().any(|t| match t {
        Tok::Op(op) => matches!(*op, "&" | "|" | "|&"),
        Tok::Word(w) | Tok::HereString(w) => {
            w.contains("<(") || w.contains(">(") || inner(substitutions(w))
        }
        Tok::Cond(words) => words
            .iter()
            .any(|w| w.contains("<(") || w.contains(">(") || inner(substitutions(w))),
        Tok::Arith(expr) => inner(body_substitutions(expr)),
        Tok::Heredoc {
            quoted: false,
            body,
            ..
        } => inner(body_substitutions(body)),
        _ => false,
    })
}

/// The ports a project server this line surely starts in the background listens on, before any
/// request it makes: a simple command that runs unconditionally (at the line's top level or in
/// a `( … )` group that does, never after `&&`, `||` or `|`, nor inside `if`, a loop, `case`, a
/// `{ … }` after a condition, or a function), ends with `&`, sets a literal `PORT` of 1024 or
/// more before the program, and runs a server runner ([`SERVER_RUNNERS`]) on a script or a
/// package script (`node src/server.js`, `npm start`), never an informational or inline-code
/// flag (`--version`, `-h`, `-e`, `-c`, …). Only servers before the first word that names
/// `curl` or `wget` count. A line this pass cannot read, or one that defines a function,
/// serves nothing.
pub(crate) fn ports_served_in_background(command: &str) -> Vec<u16> {
    let Ok(toks) = lex_checked(&join_continuations(command)) else {
        return Vec::new();
    };
    let mut ports = Vec::new();
    // Each enclosing group, block or compound command, and whether it may not run. Only the
    // word or token that ends a frame of its own kind closes it: a `case` pattern's `)` is not
    // the end of a `( … )` group.
    #[derive(PartialEq)]
    enum Frame {
        Paren,
        Brace,
        Case,
        Keyword,
    }
    let mut frames: Vec<(Frame, bool)> = Vec::new();
    let close = |frames: &mut Vec<(Frame, bool)>, kind: Frame| {
        if frames.last().is_some_and(|f| f.0 == kind) {
            frames.pop();
            true
        } else {
            false
        }
    };
    let mut sep_cond = false;
    let mut cur: Vec<&str> = Vec::new();
    let mut cur_cond = false;
    let mut prev_word = false;
    // The word after a redirection is its target, not an argument.
    let mut target_next = false;
    for tok in &toks {
        let cond_now = sep_cond || frames.iter().any(|f| f.1);
        match tok {
            Tok::Word(w) => {
                if w.contains("curl") || w.contains("wget") {
                    return ports;
                }
                if std::mem::take(&mut target_next) {
                    prev_word = false;
                    continue;
                }
                if cur.is_empty() {
                    match w.as_str() {
                        "if" | "while" | "until" | "for" | "select" | "function" => {
                            frames.push((Frame::Keyword, true));
                            prev_word = false;
                            continue;
                        }
                        "case" => {
                            frames.push((Frame::Case, true));
                            prev_word = false;
                            continue;
                        }
                        "then" | "do" | "else" | "elif" | "in" => {
                            sep_cond = false;
                            prev_word = false;
                            continue;
                        }
                        "fi" | "done" | "esac" | "}" => {
                            let kind = match w.as_str() {
                                "esac" => Frame::Case,
                                "}" => Frame::Brace,
                                _ => Frame::Keyword,
                            };
                            // A closing word this pass did not see opened: the line is not
                            // read as it runs, so it serves nothing.
                            if !close(&mut frames, kind) {
                                return Vec::new();
                            }
                            prev_word = false;
                            continue;
                        }
                        "{" => {
                            frames.push((Frame::Brace, cond_now));
                            sep_cond = false;
                            prev_word = false;
                            continue;
                        }
                        _ => cur_cond = cond_now,
                    }
                }
                cur.push(w);
                prev_word = true;
            }
            Tok::Op(op) => {
                if *op == "&" && !cur.is_empty() && !cur_cond {
                    if let Some(port) = background_server_port(&cur) {
                        if !ports.contains(&port) {
                            ports.push(port);
                        }
                    }
                }
                cur.clear();
                sep_cond = matches!(*op, "&&" | "||" | "|" | "|&");
                prev_word = false;
            }
            Tok::Newline => {
                cur.clear();
                sep_cond = false;
                prev_word = false;
            }
            Tok::Open => {
                // `name ( )` defines a function: what it runs is not known to run.
                if prev_word {
                    return Vec::new();
                }
                frames.push((Frame::Paren, cond_now));
                cur.clear();
                sep_cond = false;
            }
            Tok::Close => {
                // A `case` pattern's `)` ends the pattern, not a group; any other `)` that
                // closes no group leaves the line unread.
                if !close(&mut frames, Frame::Paren)
                    && !frames.last().is_some_and(|f| f.0 == Frame::Case)
                {
                    return Vec::new();
                }
                cur.clear();
                prev_word = false;
            }
            Tok::Cond(_) | Tok::Arith(_) => {
                cur_cond = true;
                prev_word = false;
            }
            Tok::Redir(r) => {
                target_next = !r.ends_with(|c: char| c.is_ascii_digit() || c == '-');
                prev_word = false;
            }
            Tok::Heredoc { .. } | Tok::HereString(_) => prev_word = false,
        }
    }
    ports
}

/// Programs that run the project's own server code.
const SERVER_RUNNERS: &[&str] = &[
    "node", "npm", "npx", "pnpm", "yarn", "bun", "deno", "python", "python3",
];

/// The `PORT` a simple command `words` starts a project server on ([`ports_served_in_background`]).
fn background_server_port(words: &[&str]) -> Option<u16> {
    let mut port = None;
    let mut rest = words.iter().map(|w| literal(w));
    let program = loop {
        let word = rest.next()??;
        match word.split_once('=') {
            Some((name, value)) if assignment_name(name) => {
                if name == "PORT" {
                    port = value
                        .parse::<u16>()
                        .ok()
                        .filter(|p| *p >= 1024 && value.bytes().all(|b| b.is_ascii_digit()));
                }
            }
            _ => break word,
        }
    };
    if !SERVER_RUNNERS.contains(&program.as_str()) {
        return None;
    }
    let args: Vec<String> = rest.collect::<Option<_>>()?;
    let info = |a: &str| {
        matches!(
            a,
            "--version"
                | "-v"
                | "-V"
                | "--help"
                | "-h"
                | "-e"
                | "--eval"
                | "-p"
                | "--print"
                | "-c"
                | "-m"
                | "-i"
                | "--interactive"
                | "--check"
        ) || a.starts_with("--eval=")
            || a.starts_with("--print=")
    };
    if args.iter().any(|a| info(a)) {
        return None;
    }
    let first = args.iter().find(|a| !a.starts_with('-'))?;
    let package_script = matches!(
        first.as_str(),
        "start" | "run" | "run-script" | "dev" | "serve" | "preview"
    );
    let runs = match program.as_str() {
        "npm" | "pnpm" | "yarn" | "bun" => package_script || program == "bun",
        _ => true,
    };
    runs.then_some(port).flatten()
}

/// Whether `name` is a shell variable name (an assignment's left side).
fn assignment_name(name: &str) -> bool {
    let mut b = name.bytes();
    b.next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
        && b.all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

/// Whether `text` may name the `.git` entry: a path component that is `.git` itself in any
/// case (APFS and NTFS match names without case: `.GIT`), or one that may become it when the
/// shell expands it. A glob or escape counts when it may match `.git` in any case
/// ([`glob_may_match_git`]: `?g?t`, `[.]g[i]t`, `\.\g\i\t`), and any brace does
/// (`{.,x}g{i,x}t`); a quote or expansion counts in a component that starts with `.` or spells
/// `git` (`".git"`, `.$x`). A tracked file whose name only starts with `.git` (`.gitignore`,
/// `.gitattributes`, `.github/x.yml`) is not the git folder, nor is a glob no spelling of
/// `.git` matches (`test/*.js`): a listing of tracked files expanded into a later command
/// (`wc -l $(git ls-files)` over a checkout with a `.gitignore`, gridcalc v0.1.54 ask 1) no
/// longer reads as changing git.
///
/// Quotes are dropped before a component is read, since the shell joins what they hold to
/// the rest of the word (`?""g?t`, `"."g'i't`). A component that still holds an expansion
/// (`$`, `` ` ``) may become any name, `.git` included (`"$D/index"` with `D=.git`), so it
/// counts too; values the line sets are already written out when this reads a flattened part.
/// Two expansions are known not to: the run's scratch folder (`$TMPDIR`, which a line that
/// sets it has written out) and the tracked files a whole `$(git ls-files)` lists.
fn names_git_dir(text: &str) -> bool {
    if expands_unknown(text) {
        return true;
    }
    // Its braces are no brace expansion.
    let text = text.replace("${TMPDIR}", "$TMPDIR");
    text.split(is_component_end).any(|component| {
        let c: String = component
            .chars()
            .filter(|c| !matches!(c, '\'' | '"'))
            .collect();
        let lower = c.to_ascii_lowercase();
        lower == ".git"
            || c.contains('{')
            || (c.contains(['*', '?', '[', '\\']) && glob_may_match_git(&lower))
    })
}

/// What ends a path component in a part's text, for [`names_git_dir`].
fn is_component_end(c: char) -> bool {
    c.is_whitespace() || matches!(c, '/' | '=' | ':' | ';' | '<' | '>' | '(' | ')' | '|' | '&')
}

/// Whether `text` holds an expansion the shell makes that may become any name: a backquote, or
/// a `$` that starts one (`$x`, `${…}`, `$(…)`, `$1`, `$@`, …), outside single quotes, with
/// the quotes read across the whole text (`touch "a/'$D/index"` expands `$D`). A `$` in single
/// quotes or one that starts nothing (`grep -E 'js$'`, `a$`) stays itself. Two are known: the
/// run's scratch folder (`$TMPDIR`, `${TMPDIR}`), and `$(git ls-files)` standing as a whole
/// component, which names only tracked files (`.g$(git ls-files)it` is not one).
fn expands_unknown(text: &str) -> bool {
    const LISTING: &str = "$(git ls-files)";
    let b = text.as_bytes();
    let (mut in_single, mut in_double) = (false, false);
    let ends_component = |at: usize| {
        let mut k = at;
        while b.get(k).is_some_and(|c| matches!(c, b'"' | b'\'')) {
            k += 1;
        }
        text[k..].chars().next().is_none_or(is_component_end)
    };
    let starts_component = |at: usize| {
        let mut k = at;
        while k > 0 && matches!(b[k - 1], b'"' | b'\'') {
            k -= 1;
        }
        text[..k].chars().next_back().is_none_or(is_component_end)
    };
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\\' if !in_single => i += 1,
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b'`' if !in_single => return true,
            b'$' if !in_single => {
                let rest = &text[i..];
                let tmpdir = ["${TMPDIR}", "$TMPDIR"].into_iter().find(|v| {
                    rest.starts_with(v)
                        && (v.ends_with('}')
                            || !rest[v.len()..]
                                .bytes()
                                .next()
                                .is_some_and(|n| n.is_ascii_alphanumeric() || n == b'_'))
                });
                if let Some(v) = tmpdir {
                    i += v.len();
                    continue;
                }
                if rest.starts_with(LISTING)
                    && starts_component(i)
                    && ends_component(i + LISTING.len())
                {
                    i += LISTING.len();
                    continue;
                }
                if b.get(i + 1).is_some_and(|n| {
                    n.is_ascii_alphanumeric()
                        || matches!(
                            n,
                            b'_' | b'{'
                                | b'('
                                | b'['
                                | b'@'
                                | b'*'
                                | b'#'
                                | b'?'
                                | b'$'
                                | b'!'
                                | b'-'
                                | b'\''
                                | b'"'
                        )
                }) {
                    return true;
                }
            }
            _ => {}
        }
        i += 1;
    }
    false
}

/// Whether the shell pattern `pattern` (lowercase) may match `.git` in any case: `*`, `?` and
/// `[…]` (with ranges and `!`/`^`) as the shell reads them, `\` taking the next character as
/// itself, and `*` matching a leading dot too (`dotglob`, `GLOBIGNORE`). A pattern this cannot
/// read counts as one that may.
fn glob_may_match_git(pattern: &str) -> bool {
    fn at(p: &[u8], s: &[u8]) -> bool {
        let Some((&c, rest)) = p.split_first() else {
            return s.is_empty();
        };
        match c {
            b'*' => (0..=s.len()).any(|n| at(rest, &s[n..])),
            b'?' => !s.is_empty() && at(rest, &s[1..]),
            b'\\' => match rest.split_first() {
                Some((&e, rest)) => s.first() == Some(&e) && at(rest, &s[1..]),
                None => s.first() == Some(&b'\\') && at(rest, &s[1..]),
            },
            b'[' => {
                let Some(close) = rest.iter().skip(1).position(|&b| b == b']').map(|n| n + 1)
                else {
                    return true;
                };
                let (set, after) = (&rest[..close], &rest[close + 1..]);
                let (negated, set) = match set.split_first() {
                    Some((b'!' | b'^', set)) => (true, set),
                    _ => (false, set),
                };
                let Some(&ch) = s.first() else {
                    return false;
                };
                let mut hit = false;
                let mut i = 0;
                while i < set.len() {
                    if i + 2 < set.len() && set[i + 1] == b'-' {
                        hit |= (set[i]..=set[i + 2]).contains(&ch);
                        i += 3;
                    } else {
                        hit |= set[i] == ch;
                        i += 1;
                    }
                }
                hit != negated && at(after, &s[1..])
            }
            _ => s.first() == Some(&c) && at(rest, &s[1..]),
        }
    }
    pattern.len() > 64 || at(pattern.as_bytes(), b".git")
}

/// Whether `words` is a filter that only drops or reorders the lines it reads from standard
/// input, printing each one kept as it is: `grep` with only pattern options and one pattern
/// (`-v -e P`, `-E`, `-F`, `-i`, `-x`, `-w`, …, no file, no `-H`, `-n`, `-o`, `-f`), `sort`
/// with `-u`, `-r` or `-f` only, `head`/`tail` with a line count, or `uniq`.
fn line_filter(words: &[String]) -> bool {
    let Some((program, args)) = words.split_first() else {
        return false;
    };
    match program.as_str() {
        "grep" => grep_filter(args),
        "sort" => args.iter().all(|a| {
            a.strip_prefix('-')
                .is_some_and(|f| !f.is_empty() && f.bytes().all(|b| b"urf".contains(&b)))
                || matches!(a.as_str(), "--unique" | "--reverse" | "--ignore-case")
        }),
        "head" | "tail" => match args {
            [] => true,
            [n] => n
                .strip_prefix("-n")
                .or_else(|| n.strip_prefix('-'))
                .is_some_and(line_count),
            [flag, n] => flag == "-n" && line_count(n),
            _ => false,
        },
        "uniq" => args.is_empty(),
        _ => false,
    }
}

/// A line count for `head`/`tail -n` (`tail -n +N` starts at line N).
fn line_count(n: &str) -> bool {
    let n = n.strip_prefix('+').unwrap_or(n);
    !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())
}

/// `grep`'s words when it only selects lines: options from `-vEFGixw` (in clusters, with `-e
/// P` or `-eP` taking a pattern), their long forms, then one pattern unless `-e` gave one.
fn grep_filter(args: &[String]) -> bool {
    let mut patterns = 0usize;
    let mut operands = 0usize;
    let mut i = 0;
    let mut options = true;
    while let Some(a) = args.get(i) {
        i += 1;
        if !options || a == "-" || !a.starts_with('-') {
            operands += 1;
            continue;
        }
        if a == "--" {
            options = false;
            continue;
        }
        if let Some(long) = a.strip_prefix("--") {
            if long.starts_with("regexp=") {
                patterns += 1;
            } else if !matches!(
                long,
                "invert-match"
                    | "extended-regexp"
                    | "fixed-strings"
                    | "basic-regexp"
                    | "ignore-case"
                    | "line-regexp"
                    | "word-regexp"
            ) {
                return false;
            }
            continue;
        }
        for (at, flag) in a.bytes().enumerate().skip(1) {
            match flag {
                b'v' | b'E' | b'F' | b'G' | b'i' | b'x' | b'w' => {}
                b'e' => {
                    patterns += 1;
                    if at + 1 == a.len() {
                        if args.get(i).is_none() {
                            return false;
                        }
                        i += 1;
                    }
                    break;
                }
                _ => return false,
            }
        }
    }
    // With `-e` every other word is a file; without, the first is the pattern.
    if patterns > 0 {
        operands == 0
    } else {
        operands == 1
    }
}

/// What `xargs` adds after its program's words: names read when it runs.
const XARGS_NAMES: &str = "\"$tamma_unread_value\"";

/// Where the program is in `xargs [OPTIONS] PROGRAM ARGS`, when the program is one whose options
/// only change what it prints of what it reads (`shasum`, `wc`, `cat`, …) and every option of
/// `xargs` only changes how the names are split, batched or shown. Any other option (one that
/// reads a file, opens the terminal or puts the names inside the words) leaves it as written.
fn xargs_read_only(words: &[&str]) -> Option<usize> {
    // An option's value: literal, and a count where the option takes a count (a value not
    // known here may be several words, the program among them).
    let value_ok = |option: u8, value: &str| {
        !value.is_empty() && (option == b'd' || value.bytes().all(|b| b.is_ascii_digit()))
    };
    let mut i = 1;
    while let Some(w) = words.get(i).and_then(|w| literal(w)) {
        i += 1;
        if w == "--" {
            break;
        }
        if let Some(long) = w.strip_prefix("--") {
            let (name, inline) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v.to_owned())),
                None => (long, None),
            };
            let option = match name {
                "max-args" => b'n',
                "max-procs" => b'P',
                "max-chars" => b's',
                "delimiter" => b'd',
                "null" | "no-run-if-empty" | "verbose" | "exit" if inline.is_none() => continue,
                _ => return None,
            };
            let value = match inline {
                Some(v) => v,
                None => {
                    i += 1;
                    literal(words.get(i - 1)?)?
                }
            };
            if !value_ok(option, &value) {
                return None;
            }
            continue;
        }
        let Some(flags) = w.strip_prefix('-').filter(|f| !f.is_empty()) else {
            i -= 1;
            break;
        };
        for (at, flag) in flags.bytes().enumerate() {
            match flag {
                b'0' | b'r' | b't' | b'x' => {}
                b'n' | b'L' | b'P' | b's' | b'd' => {
                    let value = if at + 1 == flags.len() {
                        i += 1;
                        literal(words.get(i - 1)?)?
                    } else {
                        flags[at + 1..].to_owned()
                    };
                    if !value_ok(flag, &value) {
                        return None;
                    }
                    break;
                }
                _ => return None,
            }
        }
    }
    let program = literal(words.get(i)?)?;
    super::matcher::OPTIONS_ONLY_READ
        .contains(&program.as_str())
        .then_some(i)
}

/// Shell variables whose value is always a number: exit statuses (`?`), process ids, counters
/// and user ids. Anything else may hold a path and stays as written. The pipe exit codes are
/// [`State::number_only`]'s: a script can assign them.
fn numeric_shell_var(name: &str) -> bool {
    matches!(
        name,
        "?" | "!"
            | "$"
            | "#"
            | "LINENO"
            | "RANDOM"
            | "SECONDS"
            | "BASHPID"
            | "PPID"
            | "UID"
            | "EUID"
    )
}

/// `PIPESTATUS` or zsh's `pipestatus`, whole (`[@]`, `[*]`, no subscript) or one element
/// (`[N]`): the exit codes of the last pipe.
fn pipe_status(name: &str) -> bool {
    let rest = name
        .strip_prefix("PIPESTATUS")
        .or_else(|| name.strip_prefix("pipestatus"));
    rest.is_some_and(|r| {
        r.is_empty()
            || r.strip_prefix('[')
                .and_then(|r| r.strip_suffix(']'))
                .is_some_and(|d| {
                    matches!(d, "@" | "*")
                        || (!d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
                })
    })
}

/// The `$(…)`, backquote and process (`<(…)`, `>(…)`) substitutions in a word, outside single
/// quotes (a process substitution only outside double quotes too), and those inside its
/// `$((…))` arithmetic.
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
            b'$' if !in_single
                && b.get(i + 1) == Some(&b'(')
                && arith_at(text, i + 1).is_some() =>
            {
                let (expr, end) = arith_at(text, i + 1)?;
                out.extend(body_substitutions(expr)?);
                i = end;
            }
            b'<' | b'>' if !in_single && !in_double && b.get(i + 1) == Some(&b'(') => {
                let end = skip_paren(text, i + 2)?;
                out.push(text[i + 2..end - 1].to_owned());
                i = end;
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

/// Like [`substitutions`], for a heredoc body or an arithmetic expression: quotes there are
/// text, not quoting.
fn body_substitutions(text: &str) -> Option<Vec<String>> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'$' if b.get(i + 1) == Some(&b'(') && arith_at(text, i + 1).is_some() => {
                let (expr, end) = arith_at(text, i + 1)?;
                out.extend(body_substitutions(expr)?);
                i = end;
            }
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

#[derive(Clone)]
struct State {
    /// The environment the agent's shell inherits.
    env: InheritedEnv,
    vars: BTreeMap<String, Value>,
    /// Set once the script assigns, exports or unsets `TMPDIR`, `TMP` or `TEMP`: from then on
    /// they no longer mean the run's scratch folder.
    tmp_overridden: bool,
    /// Set once the script may have set `IFS`: from then on a known value expanded outside
    /// quotes is split where this pass cannot see, so it is read as a value not known here.
    ifs_changed: bool,
    /// Set once the script may have set `PIPESTATUS` or zsh's `pipestatus`: from then on they
    /// may hold any text, not only exit codes.
    status_assigned: bool,
    scratch: Option<String>,
    cwd: Option<String>,
    /// The folder the call starts in (the run's), which no `cd` changes: a script is read by
    /// its body only inside it ([`file_within`]).
    start: Option<String>,
    /// `$OLDPWD` while it is known: the folder a sure `cd` (see `sure_cd`) left, until anything
    /// else may change directory or the script sets `OLDPWD`. `cd -` goes back there.
    oldpwd: Option<String>,
    /// The folder a sure `cd` as the line's first part entered ([`Flat::sure_cd`]).
    first_sure_cd: Option<String>,
    /// Set once a shell's `-c` script was flattened in place ([`Flat::nested_shell`]).
    nested_shell: bool,
    /// Set once `CDPATH` may hold folders: inherited from this process's environment (which the
    /// agent's shell inherits) or set by the script. Then a `cd` to a relative name may enter a
    /// folder found on it, not the one under `$PWD`.
    cdpath: bool,
    temp_seq: usize,
    out_len: usize,
    /// Above zero inside a branch, loop body, group, chain, substitution or inner shell: code there
    /// may not run, so an assignment there unbinds its name instead of binding it.
    cond: usize,
    /// How much of `cond` comes from `&&`/`||`/`|` chains alone.
    chain: usize,
    /// The `cond` a `for` loop's body runs its own parts at, while one pass of the body is read
    /// for real: an assignment there, not in a branch, chain or group, surely ran before every
    /// later part of that pass.
    loop_top: Option<usize>,
    /// The names a number was bound to at `loop_top` in this pass ([`Self::for_loop`]).
    loop_numbers: Vec<String>,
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
    /// Set when the command being flattened had a line break in a word written as a space.
    line_breaks: bool,
    /// Set while a command's argument is expanded: the one place a known output of several
    /// words outside quotes is split into those words ([`WORD_BREAK`]). An assignment is not
    /// split by the shell, and a redirection target of several words is an error.
    split_words: bool,
    /// Set once the script may have changed what `git ls-files` reads: a `git` command other
    /// than a read, a word naming `.git`, or a `GIT_…` variable set. From then on a
    /// substitution's listing of tracked files is not known here.
    git_changed: bool,
    /// Set once a program a substitution runs may not be the one its name finds: an alias, a
    /// `PATH`, a sourced file or an `eval` that may define a function, a `hash`/`enable`, or
    /// a function or startup file bash imports from the environment. From then on no
    /// substitution's output is known here.
    programs_changed: bool,
    /// Set once a part may have changed files ([`may_change_fs`]): from then on `$(ls …)`
    /// is not known here.
    fs_changed: bool,
    /// Set on the second reading of a script where a part after a known listing may change
    /// what it lists: no listing is known.
    listings_off: bool,
    /// Set once a listing stood for a substitution: a part after it that may change files,
    /// git or a program stops this reading ([`LISTING_INVALIDATED`]).
    listing_used: bool,
    /// Set when a part after a known listing may change what it listed: this reading is not
    /// used ([`flatten_checked`]).
    listing_invalidated: bool,
    /// Every function name the script defines, kept whatever later unbinds it: setting a
    /// variable of the same name (`read grep`) leaves the function defined.
    defined_fns: BTreeSet<String>,
    /// Where the word being expanded sits ([`ListingSlot`]): only there may a listing of
    /// tracked files stand for a substitution.
    listing_slot: ListingSlot,
    /// Functions the script defines, by name: their bodies, run again where they are called,
    /// and whether the definition certainly ran (see [`State::function_def`]).
    fns: BTreeMap<String, (Vec<Tok>, bool)>,
    /// The functions being run now, so a function that calls itself is read once.
    calling: Vec<String>,
    /// The words a script read by its body was run with, while that body is read and nothing
    /// in it may change them (`script_positionals`): `$1`…`$9` and `"$@"` are those words.
    /// `None` anywhere else (the agent's own line, a function, a `-c` script).
    positional: Option<Vec<String>>,
    /// Set while a loop is read once ahead of its real reading ([`State::unbind_loop`]).
    dry: bool,
    /// Why the pass stopped, when it knows.
    why: Option<Why>,
    /// Set when a word evaluates a value not known here as arithmetic (see [`Why::Dynamic`]).
    dynamic: Option<&'static str>,
}

impl State {
    /// `stdin_dropped`: the command has a here-string or heredoc its text leaves out. The shell
    /// sets that input up before the command runs, and may fail to, so a `cd` with one is not
    /// sure to run (#591).
    fn push(
        &mut self,
        parts: &mut Vec<Part>,
        sep: &'static str,
        text: String,
        stdin_dropped: bool,
    ) -> Option<()> {
        // A line break inside a word was written as `LINE_BREAK` (see `one_line`): a space in
        // the text, and a `;` in the second reading of a marked part.
        let (text, semis) = if text.contains(LINE_BREAK) {
            let semis = self.line_breaks.then(|| text.replace(LINE_BREAK, ";"));
            (text.replace(LINE_BREAK, " "), semis)
        } else {
            (text, None)
        };
        // `cd -` goes back to `$OLDPWD`, and prints it: while that folder is known, it is a
        // `cd` there whose printing is dropped (only its output changes).
        let text = match (self.oldpwd.as_deref(), back_to_oldpwd(&text)) {
            (Some(old), true) => format!("cd {}", quote(old)),
            _ => text,
        };
        self.out_len += text.len() + 4;
        if self.out_len > MAX_OUTPUT {
            return None;
        }
        let git = may_change_git(&text);
        let programs = may_redefine_programs(&text);
        let files = may_change_fs(&text);
        self.git_changed |= git;
        self.programs_changed |= programs;
        self.fs_changed |= files;
        self.listing_invalidated |= self.listing_used && (git || programs || files);
        // `cd DIR` with a literal DIR, outside any branch, moves `$PWD`; anything else that may
        // change directory makes it unknown.
        let words: Vec<&str> = text.split(' ').collect();
        let plain_chain = self.cond == self.chain && self.next_and && matches!(sep, ";" | "&&");
        // A `cd` into the folder the line is already in (`cd "$OLDPWD" 2>/dev/null` when the
        // session's previous folder is this one) leaves `$PWD` where it was whether it runs,
        // succeeds or fails, whatever separates it from the next part. `$OLDPWD` holds only
        // when it already named this folder.
        let plain_cd = plain_chain && matches!(words.as_slice(), ["cd", _]);
        // Read word by word as the shell reads them, so a folder with a space in it is one word.
        let same_folder = !plain_cd
            && text.starts_with("cd ")
            && shlex::split(&text).is_some_and(|w| match w.as_slice() {
                [cd, dir, rest @ ..]
                    if cd == "cd"
                        && rest.iter().all(|w| {
                            matches!(
                                w.as_str(),
                                ">/dev/null" | "1>/dev/null" | "2>/dev/null" | "2>&1"
                            )
                        }) =>
                {
                    let here = self.cwd.as_deref().map(|c| c.trim_end_matches('/'));
                    plain_folder(dir) && here.is_some_and(|h| dir.trim_end_matches('/') == h)
                }
                _ => false,
            });
        if same_folder {
            if self.oldpwd.as_deref().map(|o| o.trim_end_matches('/'))
                != self.cwd.as_deref().map(|c| c.trim_end_matches('/'))
            {
                self.oldpwd = None;
            }
        } else if let (true, ["cd", dir]) = (plain_chain, words.as_slice()) {
            let dir = literal(dir).filter(|d| !d.starts_with(['-', '~']) && !d.is_empty());
            let left = self.cwd.clone();
            // With `CDPATH` set a relative name may be found on it (`cd src` enters
            // `$CDPATH/src`), so only an absolute folder is known then.
            let cdpath = self.cdpath;
            // A bare relative folder (not `/…`, `./…` or `../…`) is looked up in `$CDPATH`
            // first when it is set (inherited or assigned in the line): the `cd` may land
            // elsewhere, or fail.
            let no_cdpath = dir.as_deref().is_some_and(|d| {
                absolute(d)
                    || d == "."
                    || d == ".."
                    || d.starts_with("./")
                    || d.starts_with("../")
                    || !cdpath
            });
            self.cwd = match (dir, self.cwd.take()) {
                (Some(d), _) if absolute(&d) => Some(d),
                // On Windows a name with a drive but no root (`C:dir`) or a root but no drive
                // (`\dir`) is not under the folder before it: unknown.
                (Some(d), _) if cfg!(windows) && (d.contains(':') || d.starts_with('\\')) => None,
                (Some(d), Some(cwd)) if !cdpath => {
                    Some(format!("{}/{d}", cwd.trim_end_matches('/')))
                }
                _ => None,
            };
            // Only what the `&&` chain after it runs is known to run there.
            self.cd_chain = true;
            // Sure only as the line's first part (nothing before it can remove, move or lock the
            // folder) into a folder that is there and can be entered: looking up `.` in it
            // needs search permission, as `cd` does; listing it needs only read.
            self.sure_cd = self.cond == 0
                && !self.negated
                && !stdin_dropped
                && no_cdpath
                && parts.is_empty()
                && self.cwd.as_deref().is_some_and(|d| {
                    tamma_core::paths::looked_once("cd_enterable", Path::new(d), || {
                        super::host_disk::read_dir(d).is_ok()
                            && super::host_disk::symlink_metadata(Path::new(d).join(".")).is_ok()
                    })
                });
            // Only a `cd` that surely runs and succeeds sets `$OLDPWD` to a folder known here.
            self.oldpwd = left.filter(|_| self.sure_cd);
            if self.sure_cd && !self.dry && self.calling.is_empty() {
                self.first_sure_cd = self.cwd.clone();
            }
        } else if text
            .split(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')'))
            .map(|w| w.trim_matches(['\'', '"']))
            .any(|w| matches!(w.rsplit('/').next(), Some("cd" | "pushd" | "popd")))
        {
            self.cwd = None;
            self.oldpwd = None;
        }
        let line_breaks = std::mem::take(&mut self.line_breaks);
        parts.push(Part {
            sep,
            text,
            line_breaks,
            semis: semis.filter(|_| line_breaks),
        });
        Some(())
    }

    /// A script that sets or unsets one of the names this pass resolves itself stops resolving it.
    fn overrides(&mut self, name: &str) {
        // `a[1]=x` sets `a`.
        match name.split('[').next().unwrap_or(name) {
            "TMPDIR" | "TMP" | "TEMP" => self.tmp_overridden = true,
            "PWD" => self.cwd = None,
            "OLDPWD" => self.oldpwd = None,
            "CDPATH" => self.cdpath = true,
            "IFS" => self.ifs_changed = true,
            "PIPESTATUS" | "pipestatus" => self.status_assigned = true,
            n if n.starts_with("GIT_") => {
                self.git_changed = true;
                self.listing_invalidated |= self.listing_used;
            }
            n if PROGRAM_NAMES.contains(&n) => {
                self.programs_changed = true;
                self.listing_invalidated |= self.listing_used;
            }
            _ => {}
        }
    }

    /// Whether `name` (with any subscript) only ever holds numbers here. The pipe exit codes
    /// do until the script assigns them; bash reads a lowercase `pipestatus` as an ordinary
    /// variable, so one set in this process's environment (which the agent's shell inherits)
    /// may hold a path.
    fn number_only(&self, name: &str) -> bool {
        numeric_shell_var(name)
            || (pipe_status(name)
                && !self.status_assigned
                && (name.starts_with('P') || !self.env.may_be_set("pipestatus")))
    }

    /// Reads a loop's condition and body (`toks`) once, keeping no part, before its real
    /// reading. An assignment in a loop is read as one that may not run, so it unbinds its
    /// name; after this every name the loop assigns anywhere is unknown from the loop's start,
    /// as it is on the shell's second pass (`x=a; while …; do cat $x; x=/etc/passwd; done`).
    /// A loop inside a loop being read this way is read once with it, not ahead again. `depth`
    /// is the depth `toks` is read at for real.
    fn unbind_loop(&mut self, toks: &[Tok], depth: usize) -> Option<()> {
        if self.dry {
            return Some(());
        }
        let kept = (
            self.out_len,
            self.next_and,
            self.cd_chain,
            self.sure_cd,
            self.negated,
            self.newline_value,
            self.line_breaks,
        );
        self.dry = true;
        self.cond += 1;
        let r = self.seq(toks, depth, &mut Vec::new());
        self.cond -= 1;
        self.dry = false;
        (
            self.out_len,
            self.next_and,
            self.cd_chain,
            self.sure_cd,
            self.negated,
            self.newline_value,
            self.line_breaks,
        ) = kept;
        r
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
    /// `cat` of a heredoc with no expansion in it, and `seq` of plain integers ([`seq_output`]).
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
        // A program the script (or the environment) may have redefined prints anything.
        if self.programs_changed
            || words
                .iter()
                .any(|w| literal(w).is_some_and(|l| self.defined_fns.contains(&l)))
        {
            return None;
        }
        match words.first().copied() {
            Some("mktemp") if toks.len() == words.len() && self.mktemp_in_scratch(&words[1..]) => {
                self.temp_path()
            }
            Some("pwd") if toks.len() == 1 => self.cwd.clone(),
            Some("seq") if toks.len() == words.len() => seq_output(&words[1..]),
            Some("git") if words.get(1) == Some(&"rev-parse") && toks.len() == words.len() => {
                self.rev_parse_stand_in(&words[2..])
            }
            Some("ls" | "git") if self.listings_off => None,
            Some("ls") => {
                let listed = self.listed_files(&toks);
                self.listing_used |= listed.is_some();
                listed
            }
            Some("git") => {
                let listed = self.tracked_listing(&toks);
                self.listing_used |= listed.is_some();
                listed
            }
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

    /// What `git rev-parse [--verify] [-q] REV[^{tree}]` stands for in a later git command
    /// (gridcalc v0.1.54 asks 53-56, `git diff $(git rev-parse bff6bff) $(git rev-parse
    /// 12c068e)`): the object id of REV, which names the same commit as REV itself. So REV
    /// stands in for it, and the later command is judged as if it named REV. A peel
    /// (`^{tree}`, `^{commit}`) is dropped: the commit's tree shows no more than the commit.
    /// REV must be a plain revision: no option, no `:` (`HEAD:.env` is a blob, whose id `git
    /// show` would print as file content), no `..` range, no `@{` reflog or `$`.
    fn rev_parse_stand_in(&mut self, args: &[&str]) -> Option<String> {
        let mut rev = None;
        for w in args {
            let w = literal(&self.expand(w))?;
            match w.as_str() {
                "--verify" | "-q" | "--quiet" | "--end-of-options" => {}
                _ if rev.is_none() => rev = Some(w),
                _ => return None,
            }
        }
        let rev = rev?;
        let base = ["^{}", "^{tree}", "^{commit}"]
            .iter()
            .find_map(|p| rev.strip_suffix(p))
            .unwrap_or(&rev);
        let plain = !base.is_empty()
            && !base.starts_with(['-', '.', '/'])
            && !base.contains("..")
            && !base.contains("@{")
            && base.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b'~' | b'^')
            });
        plain.then(|| base.to_owned())
    }

    /// What `ls NAME… [| sort]` prints when every NAME is a plain word naming a regular file
    /// (not a folder, whose entries it would list, nor a link): the names themselves.
    fn listed_files(&self, toks: &[&Tok]) -> Option<String> {
        // What `ls` prints is what is there when it runs: not known once a part may have
        // changed files, and taken only where a listing is (see `tracked_listing`).
        if self.fs_changed || self.listing_slot == ListingSlot::None {
            return None;
        }
        let (ls, sort) = match toks.iter().position(|t| matches!(t, Tok::Op(_))) {
            None => (toks, false),
            Some(at) => {
                let piped = matches!(toks[at], Tok::Op("|"))
                    && matches!(&toks[at + 1..], [Tok::Word(w)] if w == "sort");
                (piped.then_some(&toks[..at])?, true)
            }
        };
        let cwd = Path::new(self.cwd.as_deref()?);
        // A folder spelled with `.` or `..` is where the shell is, which a link on the way
        // makes another folder than the spelling names (as in `tracked_files`).
        let dotted = |p: &Path| {
            p.components()
                .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
        };
        if dotted(cwd) {
            return None;
        }
        let mut names = Vec::new();
        for t in &ls[1..] {
            let Tok::Word(w) = t else { return None };
            let plain = !w.starts_with(['-', '~'])
                && !dotted(Path::new(w))
                && w.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._/+@,%:=-".contains(&b));
            let file = super::host_disk::symlink_metadata(cwd.join(w)).is_ok_and(|m| m.is_file());
            if !(plain && file) {
                return None;
            }
            names.push(w.as_str());
        }
        if names.is_empty() {
            return None;
        }
        if sort {
            names.sort_unstable();
        }
        Some(names.join(" "))
    }

    /// What `git ls-files [| FILTER]…` prints, when the script hasn't changed what git reads
    /// and each filter only drops or reorders lines ([`line_filter`]): the tracked files under
    /// the folder it runs in ([`super::tracked::tracked_files`]). A filter can only drop names,
    /// so every name of the listing is one git may print, and only plain regular files inside
    /// the folder are given.
    fn tracked_listing(&self, toks: &[&Tok]) -> Option<String> {
        // A program that may change files may change the index too (`node -e` writing
        // `.git/index`): the listing read before it would be stale.
        if self.git_changed || self.fs_changed {
            return None;
        }
        let mut segments = toks.split(|t| matches!(t, Tok::Op("|")));
        let words = |seg: &[&Tok]| -> Option<Vec<String>> {
            seg.iter()
                .map(|t| match t {
                    Tok::Word(w) => literal(w),
                    _ => None,
                })
                .collect()
        };
        let first = words(segments.next()?)?;
        if first != ["git", "ls-files"] {
            return None;
        }
        // A filter may drop any names, all of them included: fewer words than the listing.
        // So a filtered listing is known only where fewer words can't change what any other
        // word means, the last argument of a program that only reads; an unfiltered one, as
        // the last argument of any program.
        let mut filtered = false;
        for seg in segments {
            if !line_filter(&words(seg)?) {
                return None;
            }
            filtered = true;
        }
        match self.listing_slot {
            ListingSlot::LastOfReader => {}
            ListingSlot::Last if !filtered => {}
            _ => return None,
        }
        let cwd = Path::new(self.cwd.as_deref()?);
        let names = super::tracked::tracked_files(cwd, &self.env)?;
        Some(names.join(" "))
    }

    /// Whether `mktemp ARGS` makes its file in the run's scratch folder: every word known once
    /// expanded, and any folder given (a template's own folder, `-p DIR`, `-p` anywhere in a
    /// short option cluster with the rest of it or the next word as DIR, `--tmpdir=DIR`) itself
    /// the scratch folder (`mktemp -d "$TMPDIR/rb.XXXXXX"`).
    fn mktemp_in_scratch(&mut self, args: &[&str]) -> bool {
        let Some(scratch) = self.scratch.clone() else {
            return false;
        };
        let mut dirs: Vec<String> = Vec::new();
        let mut i = 0;
        while i < args.len() {
            let Some(l) = literal(&self.expand(args[i])) else {
                return false;
            };
            if let Some(long) = l.strip_prefix("--") {
                if let Some(dir) = long.strip_prefix("tmpdir=") {
                    dirs.push(dir.to_owned());
                } else if long.contains('/') {
                    return false;
                }
            } else if let Some(cluster) = l.strip_prefix('-').filter(|c| !c.is_empty()) {
                if let Some(at) = cluster.find('p') {
                    let rest = &cluster[at + 1..];
                    if rest.is_empty() {
                        i += 1;
                        let Some(dir) = args.get(i).copied().and_then(|w| literal(&self.expand(w)))
                        else {
                            return false;
                        };
                        dirs.push(dir);
                    } else {
                        dirs.push(rest.to_owned());
                    }
                }
            } else if let Some((dir, _)) = l.rsplit_once('/') {
                dirs.push(dir.to_owned());
            }
            i += 1;
        }
        dirs.iter()
            .all(|d| d.trim_end_matches('/') == scratch.trim_end_matches('/'))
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
                // `$((…))` is a number.
                if let Some((expr, end)) = arith_at(word, i + 1) {
                    if let Some(what) = self.arith_dynamic(expr) {
                        self.dynamic.get_or_insert(what);
                    }
                    out.push_str(NUMBER_SENTINEL);
                    i = end;
                    continue;
                }
                if let Some(end) = skip_paren(word, i + 2) {
                    let inner = &word[i + 2..end - 1];
                    let known = self.known_substitution(inner);
                    if known.as_ref().is_some_and(|v| v.contains(['\n', '\r'])) {
                        self.newline_value = true;
                    }
                    // Outside quotes the output splits into words: known ones are kept as words.
                    let split = !in_double
                        && !self.ifs_changed
                        && self.split_words
                        && !word.contains(WORD_BREAK);
                    // Outside quotes a value with a space, tab or newline is several words (or,
                    // with `IFS` changed, words not known here), never one quoted word.
                    // With `IFS` changed, an unquoted output splits where this pass cannot see,
                    // even one with no space in it (`IFS=2; … $(seq 123 123)`): not known, as
                    // for a variable.
                    let text = known
                        .filter(|_| in_double || !self.ifs_changed)
                        .and_then(|v| {
                            if !in_double && v.contains(IFS_DEFAULT) {
                                split.then(|| plain_words(&v)).flatten()
                            } else {
                                substitute(&Value::Literal(v), in_double)
                            }
                        });
                    match text {
                        Some(text) => out.push_str(&text),
                        // Its commands are parts of their own; its output is not known.
                        None => push_unread(&mut out, in_double, b.get(end)),
                    }
                    i = end;
                    continue;
                }
            } else if c == b'$' && !in_single && b.get(i + 1) == Some(&b'[') {
                // `$[…]`, the old spelling of `$((…))`, is a number.
                if let Some(end) = closing_bracket(b, i + 2) {
                    if let Some(what) = self.arith_dynamic(&word[i + 2..end]) {
                        self.dynamic.get_or_insert(what);
                    }
                    out.push_str(NUMBER_SENTINEL);
                    i = end + 1;
                    continue;
                }
            } else if c == b'`' && !in_single {
                // A backquoted substitution, like `$(…)`: its commands are parts of their own
                // and its output is not known.
                if let Some(end) = skip_backquote(b, i + 1) {
                    push_unread(&mut out, in_double, b.get(end));
                    i = end;
                    continue;
                }
            } else if matches!(c, b'<' | b'>')
                && !in_single
                && !in_double
                && b.get(i + 1) == Some(&b'(')
            {
                // A process substitution is a pipe the program opens by its path.
                if let Some(end) = skip_paren(word, i + 2) {
                    out.push_str(PROCESS_PIPE);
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
                    // Positional and special parameters (`$1`, `$@`, `$*`, `$0`, `$-`): known
                    // only in a script's body read with the words it was run with.
                    if n.is_ascii_digit() || matches!(n, b'@' | b'*' | b'-') {
                        match self.positional_text(n, in_double, word) {
                            Some(text) => out.push_str(&text),
                            None => push_unread(&mut out, in_double, b.get(i + 2)),
                        }
                        i += 2;
                        continue;
                    }
                }
                let (name, len) = if b.get(i + 1) == Some(&b'{') {
                    match skip_brace(word, i + 2) {
                        Some(end) => (&word[i + 2..end - 1], end - i),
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
                if len > 1 && self.number_only(name) {
                    out.push_str(NUMBER_SENTINEL);
                    i += len;
                    continue;
                }
                let value = self.vars.get(name).cloned().or_else(|| match name {
                    "TMPDIR" | "TMP" | "TEMP" if !self.tmp_overridden => {
                        self.scratch.clone().map(Value::Literal)
                    }
                    "PWD" => self.cwd.clone().map(Value::Literal),
                    "OLDPWD" => self.oldpwd.clone().map(Value::Literal),
                    _ => None,
                });
                if len > 1 {
                    // A value that the shell would split, glob or read differently is left as
                    // written: the word stays dynamic and the matcher fails it closed.
                    if matches!(&value, Some(Value::Literal(v)) if v.contains(['\n', '\r'])) {
                        self.newline_value = true;
                    }
                    // With `IFS` set, a value outside quotes splits where this pass cannot see.
                    let value = value.filter(|_| in_double || !self.ifs_changed);
                    if let Some(text) = value.as_ref().and_then(|v| substitute(v, in_double)) {
                        out.push_str(&text);
                        i += len;
                        continue;
                    }
                    // `${NAME}` with no value known reads as `$NAME`; any other `${…}` form
                    // (`${x:-d}`, `${#x}`, `${x%.js}`, `${a[@]}`) has a value not known here.
                    if b.get(i + 1) == Some(&b'{') && value.is_none() {
                        if is_name(name) {
                            out.push('$');
                            out.push_str(name);
                            if b.get(i + len)
                                .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
                            {
                                out.push_str(if in_double { "\"\"" } else { "''" });
                            }
                        } else {
                            self.assign_default(name);
                            if let Some(what) = self.brace_dynamic(name) {
                                self.dynamic.get_or_insert(what);
                            }
                            push_unread(&mut out, in_double, b.get(i + len));
                        }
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

    /// Records why the pass stops (the first reason wins), and stops.
    fn fail<T>(&mut self, why: Why) -> Option<T> {
        self.why.get_or_insert(why);
        None
    }

    /// Stops on text no shell accepts.
    fn syntax<T>(&mut self, what: impl Into<String>) -> Option<T> {
        self.fail(Why::Syntax(what.into()))
    }

    /// Flattens a token sequence (a script or a body).
    fn seq(&mut self, toks: &[Tok], depth: usize, parts: &mut Vec<Part>) -> Option<()> {
        if depth > MAX_DEPTH {
            return self.fail(Why::Limit("nesting deeper than 8"));
        }
        // The shell refuses a list with a missing command (`| ls`, `ls ; ; ls`, `ls &&& ls`,
        // `ls |`), so such text is never read as the commands around the gap.
        if let Err(why) = well_formed_checked(toks) {
            return self.fail(why);
        }
        let mut i = 0;
        let mut sep: &'static str = ";";
        let mut opened = 0usize;
        while i < toks.len() {
            // A sure `cd` covers only the one simple command right after its `&&` (and a `!`
            // before that command). Every other token ends it, so it never survives into or past
            // a compound command (`if`, `case`, a loop, a group, a subshell, a function) (#591).
            let sure_cd = std::mem::take(&mut self.sure_cd);
            match &toks[i] {
                Tok::Newline => {
                    sep = ";";
                    i += 1;
                }
                Tok::Op(op @ (";;" | ";&" | ";;&")) => {
                    return self.syntax(format!("`{op}` outside a `case`"));
                }
                Tok::Op(op) => {
                    if *op == "&&" {
                        self.sure_cd = sure_cd;
                    }
                    sep = if *op == "&" { ";" } else { op };
                    i += 1;
                }
                Tok::Open => {
                    self.cond += 1;
                    opened += 1;
                    i += 1;
                }
                Tok::Close => {
                    if opened == 0 {
                        return self.syntax("`)` with no `(`");
                    }
                    self.cond -= 1;
                    opened -= 1;
                    i += 1;
                }
                Tok::Word(w) if w == "!" => {
                    self.sure_cd = sure_cd;
                    self.negated = true;
                    i += 1;
                }
                // `time [-p]` before a subshell or group times it: the command is what follows.
                Tok::Word(w) if w == "time" && times_compound(&toks[i + 1..]) => {
                    i += if matches!(toks.get(i + 1), Some(Tok::Word(p)) if p == "-p") {
                        2
                    } else {
                        1
                    };
                }
                Tok::Word(w) if matches!(w.as_str(), "{" | "if" | "while" | "until") => {
                    if matches!(w.as_str(), "while" | "until") {
                        if let Some(end) = compound_end(toks, i).filter(|e| *e > i + 1) {
                            self.unbind_loop(&toks[i + 1..end - 1], depth)?;
                        }
                    }
                    self.cond += 1;
                    opened += 1;
                    if w != "{" && !parts.is_empty() {
                        sep = ";";
                    }
                    i += 1;
                }
                Tok::Word(w) if matches!(w.as_str(), "}" | "fi" | "done") => {
                    if opened == 0 {
                        return self.syntax(format!("`{w}` with nothing open"));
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
                Tok::Word(w) if matches!(w.as_str(), "for" | "select") => {
                    // Where the loop's own `done` is, wherever the loop stands (after `if`,
                    // `while`, `!`) and whatever it holds.
                    let Some(end) = compound_end(toks, i) else {
                        if loop_has_brace_body(&toks[i..]) {
                            return self.fail(Why::Unsupported("a loop with a `{ …; }` body"));
                        }
                        return self.syntax(format!("`{w}` with no `done`"));
                    };
                    self.cond += 1;
                    let r = self.for_loop(&toks[i..end], depth, parts);
                    self.cond -= 1;
                    r?;
                    sep = ";";
                    i = end;
                }
                Tok::Word(w) if w == "case" => {
                    i = self.case_command(toks, i, depth, parts)?;
                    sep = ";";
                }
                Tok::Word(w) if w == "esac" => return self.syntax("`esac` with no `case`"),
                Tok::Word(w) if w == "function" => {
                    let ran = !matches!(sep, "&&" | "||" | "|");
                    i = self.function_def(toks, i + 1, ran, depth, parts)?;
                    sep = ";";
                }
                Tok::Word(w)
                    if toks.get(i + 1) == Some(&Tok::Open)
                        && toks.get(i + 2) == Some(&Tok::Close)
                        && is_name(w) =>
                {
                    let ran = !matches!(sep, "&&" | "||" | "|");
                    i = self.function_def(toks, i, ran, depth, parts)?;
                    sep = ";";
                }
                // `coproc [NAME] COMMAND` runs the command in the background.
                Tok::Word(w) if w == "coproc" => {
                    let named = matches!(toks.get(i + 1), Some(Tok::Word(n)) if is_name(n))
                        && (matches!(toks.get(i + 2), Some(Tok::Open))
                            || matches!(toks.get(i + 2), Some(Tok::Word(b)) if b == "{"));
                    i += if named { 2 } else { 1 };
                }
                _ => {
                    let end = toks[i..]
                        .iter()
                        .position(|t| {
                            matches!(t, Tok::Op(_) | Tok::Newline | Tok::Open | Tok::Close)
                        })
                        .map_or(toks.len(), |n| i + n);
                    // `name (` with something inside is not a function definition.
                    if end < toks.len() && toks[end] == Tok::Open && end == i + 1 {
                        return self.syntax("`(` right after a command word");
                    }
                    // A part after `&&`, `||` or `|` may not run, unless it follows the `&&` of
                    // a `cd` that surely succeeds (an existing folder it can list). A part
                    // before `&&` or `||` always runs, in this shell. A pipeline stage and a
                    // background job (`… &`) run in a subshell: what they set, the commands
                    // after them never see.
                    let after_sure_cd = sep == "&&" && sure_cd;
                    let chained = matches!(sep, "&&" | "||" | "|") && !after_sure_cd
                        || matches!(toks.get(end), Some(Tok::Op("|" | "&")));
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
            return self.syntax("a group, `if` or loop that is never closed");
        }
        Some(())
    }

    /// `case WORD in PATTERN) BODY ;; … esac` starting at `toks[at]`: the word's and every
    /// pattern's substitutions run, and every body may run. Returns the index after `esac`.
    fn case_command(
        &mut self,
        toks: &[Tok],
        at: usize,
        depth: usize,
        parts: &mut Vec<Part>,
    ) -> Option<usize> {
        let Some(case) = parse_case(toks, at) else {
            return self.syntax("a `case` with no `in`, `)` or `esac`");
        };
        let mut words = vec![case.subject];
        words.extend(case.arms.iter().flat_map(|(pats, _)| pats.iter().copied()));
        for w in words {
            if let Tok::Word(w) = &toks[w] {
                for sub in substitutions(w)? {
                    self.substitution(&sub, depth, parts)?;
                }
            }
        }
        for (_, (from, to)) in &case.arms {
            self.cond += 1;
            let r = self.seq(&toks[*from..*to], depth + 1, parts);
            self.cond -= 1;
            r?;
        }
        Some(case.end)
    }

    /// A function definition whose name is `toks[at]` (`name() BODY` or `function name [()]
    /// BODY`). Its body may run wherever the function is called, so it is read here as code that
    /// may not run, and again at each call ([`State::simple`]). Redirections written after the
    /// body apply to every call. `ran` is false when the list before it may stop it (`&&`, `||`,
    /// a pipe). Returns the index after the definition.
    fn function_def(
        &mut self,
        toks: &[Tok],
        at: usize,
        ran: bool,
        depth: usize,
        parts: &mut Vec<Part>,
    ) -> Option<usize> {
        let Some(Tok::Word(name)) = toks.get(at) else {
            return self.syntax("`function` with no name");
        };
        let mut b = at + 1;
        if toks.get(b) == Some(&Tok::Open) {
            if toks.get(b + 1) != Some(&Tok::Close) {
                return self.syntax("`(` after a function name");
            }
            b += 2;
        }
        while toks.get(b) == Some(&Tok::Newline) {
            b += 1;
        }
        let Some(end) = compound_end(toks, b) else {
            return self.syntax("a function with no body");
        };
        let cmd_end = toks[end..]
            .iter()
            .position(ends_command)
            .map_or(toks.len(), |n| end + n);
        let body = toks[b..end].to_vec();
        // The definition certainly ran in this shell only outside any branch, group, loop,
        // subshell or substitution (`cond` 0), with no `&&`, `||`, pipe or `&` on either side.
        let certain = ran
            && self.cond == 0
            && !matches!(toks.get(cmd_end), Some(Tok::Op("&&" | "||" | "|" | "&")));
        match literal(name) {
            Some(n) => {
                self.defined_fns.insert(n);
            }
            // A name that is a value (zsh's `function $x { … }`) may be any program's.
            None => {
                self.programs_changed = true;
                self.listing_invalidated |= self.listing_used;
            }
        }
        self.fns.insert(name.clone(), (body.clone(), certain));
        self.cond += 1;
        let mut r = self.seq(&body, depth + 1, parts);
        if r.is_some() && cmd_end > end {
            let mut t = vec![Tok::Word(":".to_owned())];
            t.extend_from_slice(&toks[end..cmd_end]);
            r = self.simple(&t, ";", depth, parts);
        }
        self.cond -= 1;
        r?;
        Some(cmd_end)
    }

    /// `for NAME [in WORDS]; do BODY; done`, `select` the same way, and `for (( … ))`.
    /// With a list, the body runs once per word with the name bound to it; with no list (the
    /// positional parameters) or a longer one than [`MAX_LOOP_WORDS`], once with the name
    /// unknown. A name the shell itself reads (`PATH`, `IFS`, …) is never bound: each value is
    /// written as an assignment part for the matcher to judge.
    fn for_loop(&mut self, toks: &[Tok], depth: usize, parts: &mut Vec<Part>) -> Option<()> {
        let body_end = toks.len().saturating_sub(1);
        let name = match toks.get(1) {
            Some(Tok::Arith(expr)) => {
                let expr = expr.clone();
                let mut j = 2;
                while matches!(toks.get(j), Some(Tok::Op(";") | Tok::Newline)) {
                    j += 1;
                }
                if !matches!(toks.get(j), Some(Tok::Word(w)) if w == "do") {
                    return self.syntax("`for (( … ))` with no `do`");
                }
                self.unbind_loop(&toks[j + 1..body_end], depth + 1)?;
                self.arith(&expr, depth, parts)?;
                return self.seq(&toks[j + 1..body_end], depth + 1, parts);
            }
            Some(Tok::Word(name)) if is_name(name) => name.clone(),
            _ => return self.syntax("a loop with no valid name"),
        };
        let mut j = 2;
        while toks.get(j) == Some(&Tok::Newline) {
            j += 1;
        }
        let mut words: Option<Vec<&str>> = None;
        if matches!(toks.get(j), Some(Tok::Word(w)) if w == "in") {
            j += 1;
            let mut list = Vec::new();
            while let Some(Tok::Word(w)) = toks.get(j) {
                list.push(w.as_str());
                j += 1;
            }
            if !matches!(toks.get(j), Some(Tok::Op(";") | Tok::Newline)) {
                return self.syntax("a loop list that does not end with `;` or a line break");
            }
            words = Some(list);
        }
        while matches!(toks.get(j), Some(Tok::Op(";") | Tok::Newline)) {
            j += 1;
        }
        if !matches!(toks.get(j), Some(Tok::Word(w)) if w == "do") {
            return self.syntax("a loop with no `do`");
        }
        let body = &toks[j + 1..body_end];
        let local = assignment_is_local(&name, &self.env);
        let mut values = Vec::new();
        if let Some(words) = &words {
            for w in words {
                for sub in substitutions(w)? {
                    self.substitution(&sub, depth, parts)?;
                }
                // A known output of several words outside quotes (`$(seq 1 3)`) is that many
                // loop words, as the shell splits it (not with `IFS` changed: see `expand`).
                let kept = std::mem::replace(&mut self.split_words, true);
                let v = self.expand(w);
                self.split_words = kept;
                if v.len() > MAX_OUTPUT {
                    return self.fail(Why::Limit("a value longer than 256 KB"));
                }
                if v.contains(WORD_BREAK) && !w.contains(WORD_BREAK) {
                    values.extend(v.split(WORD_BREAK).map(str::to_owned));
                } else {
                    values.push(v);
                }
            }
            if values.is_empty() {
                values.push(String::from("''"));
            }
        }
        // Each literal word is a pass read with the state the pass before it left. Any other
        // list (none, too long, a glob, a value not known) runs the body an unknown number of
        // times: it is read once ahead so what the body assigns is unknown from the start.
        if words.is_none()
            || values.len() > MAX_LOOP_WORDS
            || values.iter().any(|v| literal(v).is_none())
        {
            self.unbind_loop(body, depth + 1)?;
        }
        if words.is_none() || values.len() > MAX_LOOP_WORDS {
            values = vec![UNREAD_VALUE.to_owned()];
        }
        // A list of known words whose passes would take the script past `MAX_PARTS` is read
        // as a list too long to read: once, ahead and then with its value unknown (gridcalc
        // v0.1.54 ask 42: 43 strings, six commands each).
        let mut snapshot = (values.len() > 1 && !self.dry).then(|| (self.clone(), parts.len()));
        let mut passes = values.into_iter();
        while let Some(v) = passes.next() {
            if local && v != UNREAD_VALUE {
                // A literal word binds its value; a glob or other expansion stays as written.
                let bind = match literal(&v) {
                    Some(l) => Value::Literal(l),
                    None => Value::Raw(v),
                };
                self.vars.insert(name.clone(), bind);
            } else {
                self.vars.remove(&name);
                if !local {
                    self.overrides(&name);
                    let value = canonical(&v).unwrap_or_else(|| UNREAD_VALUE.to_owned());
                    self.push(parts, ";", format!("{name}={value}"), false)?;
                }
            }
            let outer = (
                self.loop_top.replace(self.cond),
                std::mem::take(&mut self.loop_numbers),
            );
            let read = self.seq(body, depth + 1, parts);
            self.loop_top = outer.0;
            for bound in std::mem::replace(&mut self.loop_numbers, outer.1) {
                self.vars.remove(&bound);
            }
            read?;
            if parts.len() > MAX_PARTS {
                if let Some((saved, at)) = snapshot.take() {
                    *self = saved;
                    parts.truncate(at);
                    self.unbind_loop(body, depth + 1)?;
                    passes = vec![UNREAD_VALUE.to_owned()].into_iter();
                }
            }
        }
        // After the loop the name holds the last word (or what the body set, or nothing if the
        // body broke out early): it is unknown, not the value from before the loop.
        self.overrides(&name);
        self.vars.remove(&name);
        Some(())
    }

    /// Why arithmetic over `expr` would evaluate a value not known here, if it would.
    ///
    /// Bash reads the value of every name an expression reads as an expression of its own, and
    /// an array subscript in that value runs any `$(…)` it holds: `x='a[$(rm -rf ~)]'; (( x ))`
    /// runs `rm`. A name is known when it is bound to a plain integer (or to nothing), or when
    /// this expression assigned it before a `,` or `;`: arithmetic only ever stores a number. A
    /// substitution's output, a positional parameter and any `${…}` form other than `${NAME}`
    /// and `${#NAME}` are never known.
    fn arith_dynamic(&self, expr: &str) -> Option<&'static str> {
        const UNKNOWN: &str = "arithmetic over a value not known before it runs";
        let b = expr.as_bytes();
        let mut assigned: Vec<&str> = Vec::new();
        let mut pending: Vec<&str> = Vec::new();
        let known = |name: &str, assigned: &[&str]| {
            assigned.contains(&name)
                || self.number_only(name)
                || matches!(self.vars.get(name), Some(Value::Literal(v)) if plain_integer(v))
        };
        let mut i = 0;
        while i < b.len() {
            let c = b[i];
            if c.is_ascii_digit() {
                // A number in any base: `10`, `0x1f`, `2#101`, `64#_@`.
                while b
                    .get(i)
                    .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'#' | b'@'))
                {
                    i += 1;
                }
                continue;
            }
            match c {
                b',' | b';' => assigned.append(&mut pending),
                b'`' => return Some(UNKNOWN),
                b'$' => match b.get(i + 1) {
                    Some(b'?' | b'#' | b'$' | b'!') => i += 1,
                    Some(b'{') => {
                        let inner = &expr[i + 2..];
                        let inner = &inner[..inner.find('}')?];
                        let name = inner.strip_prefix('#').unwrap_or(inner);
                        if !is_name(name) || (name == inner && !known(name, &assigned)) {
                            return Some(UNKNOWN);
                        }
                        i += inner.len() + 2;
                    }
                    Some(n) if n.is_ascii_alphabetic() || *n == b'_' => {}
                    _ => return Some(UNKNOWN),
                },
                c if c.is_ascii_alphabetic() || c == b'_' => {
                    let n = b[i..]
                        .iter()
                        .take_while(|c| c.is_ascii_alphanumeric() || **c == b'_')
                        .count();
                    let name = &expr[i..i + n];
                    let dollar = i > 0 && b[i - 1] == b'$';
                    let rest = expr[i + n..].trim_start();
                    let before = expr[..i - usize::from(dollar)].trim_end();
                    let stepped = before.ends_with("++") || before.ends_with("--");
                    let set =
                        !dollar && !stepped && rest.starts_with('=') && !rest.starts_with("==");
                    let updated = !dollar
                        && (stepped
                            || [
                                "+=", "-=", "*=", "/=", "%=", "<<=", ">>=", "&=", "^=", "|=", "++",
                                "--",
                            ]
                            .iter()
                            .any(|op| rest.starts_with(op)));
                    if !set && !known(name, &assigned) {
                        return Some(UNKNOWN);
                    }
                    if set || updated {
                        pending.push(name);
                    }
                    i += n;
                    continue;
                }
                _ => {}
            }
            i += 1;
        }
        None
    }

    /// Why a `${…}` form other than `${NAME}` would evaluate a value not known here, if it
    /// would: its subscript (`${a[$i]}`), offset and length (`${s:$o:$n}`) are arithmetic, and
    /// an indirect `${!x}` reads the value of `x` as a name, subscript and all.
    /// `${NAME:=word}` assigns `word` when NAME is unset or empty, `${NAME=word}` only when it
    /// is unset. With NAME bound to a known value this follows bash; otherwise (NAME may be
    /// unset, or set where this pass cannot see) NAME stops holding a known value.
    fn assign_default(&mut self, inner: &str) {
        let n = inner
            .bytes()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == b'_')
            .count();
        let (name, after) = inner.split_at(n);
        let Some(word) = after.strip_prefix(":=").or_else(|| after.strip_prefix('=')) else {
            return;
        };
        let empty_only = after.starts_with(':');
        match self.vars.get(name) {
            Some(Value::Literal(v)) if !(empty_only && v.is_empty()) => return,
            // Only a script's own names are ever bound.
            Some(Value::Literal(_)) if self.cond == 0 => {
                if let Some(l) = literal(word) {
                    self.vars.insert(name.to_owned(), Value::Literal(l));
                    return;
                }
            }
            _ => {}
        }
        self.vars.remove(name);
        self.overrides(name);
    }

    fn brace_dynamic(&self, inner: &str) -> Option<&'static str> {
        if let Some(rest) = inner.strip_prefix('!') {
            let lists =
                rest.ends_with(['*', '@']) || rest.ends_with("[@]") || rest.ends_with("[*]");
            let plain = matches!(self.vars.get(rest), Some(Value::Literal(v)) if is_name(v));
            return (!lists && !plain)
                .then_some("an indirect expansion of a value not known before it runs");
        }
        let inner = inner.strip_prefix('#').unwrap_or(inner);
        let n = inner
            .bytes()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == b'_')
            .count();
        let mut after = &inner[n..];
        if let Some(sub) = after.strip_prefix('[') {
            let Some(close) = sub.rfind(']') else {
                return Some("an array subscript not read whole");
            };
            if !matches!(&sub[..close], "@" | "*") {
                if let Some(what) = self.arith_dynamic(&sub[..close]) {
                    return Some(what);
                }
            }
            after = &sub[close + 1..];
        }
        // `${x@P}` expands the value as a prompt, running a `$(…)` in it; no `@` transform is
        // modelled. (`${@}` names the positional parameters, with no transform.)
        if after.starts_with('@') && inner.len() > after.len() {
            return Some("a ${…@…} transform of a value");
        }
        match after.strip_prefix(':') {
            Some(range) if !range.starts_with(['-', '=', '+', '?']) => {
                range.split(':').find_map(|piece| self.arith_dynamic(piece))
            }
            _ => None,
        }
    }

    /// Why an array list (`(a [2]=b [$i]=c)`) would evaluate a value not known here, if it
    /// would: each `[SUBSCRIPT]=` in it is arithmetic.
    fn array_dynamic(&self, list: &str) -> Option<&'static str> {
        let b = list.as_bytes();
        let mut i = 0;
        while i < b.len() {
            let starts_word = i == 0 || matches!(b[i - 1], b'(' | b' ' | b'\t' | b'\n');
            if b[i] == b'[' && starts_word {
                if let Some(end) = closing_bracket(b, i + 1) {
                    let assigned =
                        list[end + 1..].starts_with('=') || list[end + 1..].starts_with("+=");
                    if assigned {
                        if let Some(what) = self.arith_dynamic(&list[i + 1..end]) {
                            return Some(what);
                        }
                    }
                    i = end;
                }
            }
            i += 1;
        }
        None
    }

    /// Why the operands of a `[[ … ]]` test would evaluate a value not known here, if they
    /// would: both sides of `-eq`, `-ne`, `-lt`, `-le`, `-gt` and `-ge` are arithmetic, quoted
    /// or not, and `-v` evaluates the subscript of the name it is given.
    fn cond_dynamic(&self, ws: &[String]) -> Option<&'static str> {
        let unquoted = |w: &String| w.replace(['\'', '"'], "");
        for (k, w) in ws.iter().enumerate() {
            if matches!(w.as_str(), "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge") {
                let sides = [k.checked_sub(1).and_then(|j| ws.get(j)), ws.get(k + 1)];
                if let Some(what) = sides
                    .into_iter()
                    .flatten()
                    .find_map(|o| self.arith_dynamic(&unquoted(o)))
                {
                    return Some(what);
                }
            }
            if w == "-v" && ws.get(k + 1).is_some_and(|o| o.contains('[')) {
                return Some("a test of an array subscript not known before it runs");
            }
        }
        None
    }

    /// An arithmetic expression (`(( … ))`, a `for (( … ))` header): its substitutions run as
    /// parts, and every name in it may be assigned, so none stays bound.
    fn arith(&mut self, expr: &str, depth: usize, parts: &mut Vec<Part>) -> Option<()> {
        if let Some(what) = self.arith_dynamic(expr) {
            return self.fail(Why::Dynamic(what));
        }
        for sub in body_substitutions(expr)? {
            self.substitution(&sub, depth, parts)?;
        }
        let b = expr.as_bytes();
        let mut i = 0;
        while i < b.len() {
            if b[i].is_ascii_alphabetic() || b[i] == b'_' {
                let n = b[i..]
                    .iter()
                    .take_while(|c| c.is_ascii_alphanumeric() || **c == b'_')
                    .count();
                let name = &expr[i..i + n];
                self.overrides(name);
                // Arithmetic stores only numbers: a name that held one holds one still, whether
                // or not this ran (a loop's counter stays a number on every pass).
                match self.vars.remove(name) {
                    Some(Value::Literal(v)) if plain_integer(&v) => {
                        let number = Value::Literal(NUMBER_SENTINEL.to_owned());
                        self.vars.insert(name.to_owned(), number);
                    }
                    _ => {}
                }
                i += n;
            } else {
                i += 1;
            }
        }
        Some(())
    }

    /// `$N` (`n` its byte) as written back in a script's body read with the words it was run
    /// with (`State::positional`): `$1`…`$9` as the word (an unset one empty, but never an
    /// empty word dropped outside quotes), and a whole word `"$@"` as each word in its own
    /// quotes, where words are split. `None` (not known here) for `$0`, `$*`, `$-`, `"$@"` with
    /// no words or inside a longer word, and outside such a body.
    fn positional_text(&self, n: u8, in_double: bool, word: &str) -> Option<String> {
        let args = self.positional.as_ref()?;
        match n {
            b'1'..=b'9' => {
                let v = args.get(usize::from(n - b'1')).cloned().unwrap_or_default();
                substitute(&Value::Literal(v), in_double)
            }
            b'@' if in_double
                && word == "\"$@\""
                && self.split_words
                && !self.ifs_changed
                && !args.is_empty() =>
            {
                let words = args
                    .iter()
                    .map(|a| substitute(&Value::Literal(a.clone()), true))
                    .collect::<Option<Vec<_>>>()?;
                Some(words.join(&format!("\"{WORD_BREAK}\"")))
            }
            _ => None,
        }
    }

    /// Flattens a substitution or inner script into the parts list, as code that may not run.
    /// The body of a shell script file `program` runs (`bash -e scripts/x.sh a`, `./x.sh`),
    /// when this pass reads it whole: a file in the folder the call runs in (a relative path,
    /// never through `..`), at most [`MAX_SCRIPT_BYTES`], text, and, run by its path, with a
    /// shell's `#!` line. `None` for anything else, or a body this pass cannot read: the call
    /// then stays as written. The project's Gradle wrapper is read by its own forms.
    fn script_body(
        &self,
        program: &str,
        is_shell: bool,
        args: &[&str],
        depth: usize,
    ) -> Option<String> {
        if depth >= MAX_DEPTH {
            return None;
        }
        let file = if is_shell {
            // Only option clusters that change no input come before the file (`-e`, `-eux`);
            // `-c`, `-n`, `-s`, `-i`, `-o`, long options and `+` options are not a script run.
            let mut file = None;
            for w in args {
                let w = literal(w)?;
                if w.len() > 1 && w.starts_with('-') && w[1..].bytes().all(|b| b"euxv".contains(&b))
                {
                    continue;
                }
                file = Some(w);
                break;
            }
            file?
        } else {
            if !program.contains('/')
                || super::CommandMap::builtin_ref().is_project_wrapper(program)
            {
                return None;
            }
            program.to_owned()
        };
        if file.is_empty()
            || file.starts_with(['/', '-', '+', '~', '\\'])
            || file.split('/').any(|seg| seg == "..")
        {
            return None;
        }
        let cwd = self.cwd.as_deref()?;
        let path = file_within(Path::new(self.start.as_deref()?), Path::new(cwd), &file)?;
        let meta = super::host_disk::metadata(&path).ok()?;
        if !meta.is_file() || meta.len() > MAX_SCRIPT_BYTES {
            return None;
        }
        let body = lf_body(super::host_disk::read_to_string(&path).ok()?)?;
        if body.contains('\0') || (!is_shell && !shell_shebang(body.lines().next().unwrap_or(""))) {
            return None;
        }
        let trials = SCRIPT_TRIALS.with(std::cell::Cell::get);
        if trials >= MAX_SCRIPT_TRIALS {
            return None;
        }
        let scratch = self.scratch.as_deref().map(Path::new);
        SCRIPT_TRIALS.with(|t| t.set(trials + 1));
        // A body with no command in it is not read as one that does nothing: a script that
        // stands for nothing is not the run's own work (`node_modules/.bin/x` that is only a
        // `#!` line), and stays a path the rules cannot read. The reader writes an empty
        // script as `:` ([`State::read_all`]), so a body of only `:` parts runs nothing.
        let read = matches!(
            split_from(&body, scratch, Some(Path::new(cwd)), None, &self.env),
            Split::Parts(flat) if flat.parts.iter().any(|p| p.text.trim() != ":")
        );
        SCRIPT_TRIALS.with(|t| t.set(trials));
        read.then_some(body)
    }

    /// The command a script of another language run by its path stands for, read from its
    /// `#!` line ([`interpreter_of`]): a file in the folder the call runs in (a relative path,
    /// never through `..`), at most [`MAX_SCRIPT_BYTES`], text. Named as a program that only runs
    /// code (every form of it a local run, a server or a test: `vitest`, `pytest`, `rails`), it
    /// is that program with the same words; otherwise its interpreter runs the file (`node`,
    /// `python3`). `None` for anything else: the call stays as written and asks.
    fn interpreted(&self, program: &str, args: &[&str]) -> Option<String> {
        if SCRIPT_TRIALS.with(std::cell::Cell::get) >= MAX_SCRIPT_TRIALS {
            return None;
        }
        if !program.contains('/')
            || program.starts_with(['/', '-', '+', '~', '\\'])
            || program.split('/').any(|seg| seg == "..")
            || super::CommandMap::builtin_ref().is_project_wrapper(program)
        {
            return None;
        }
        let cwd = self.cwd.as_deref()?;
        let path = file_within(Path::new(self.start.as_deref()?), Path::new(cwd), program)?;
        let meta = super::host_disk::metadata(&path).ok()?;
        if !meta.is_file() || meta.len() > MAX_SCRIPT_BYTES {
            return None;
        }
        let body = super::host_disk::read_to_string(&path).ok()?;
        if body.contains('\0') {
            return None;
        }
        let interpreter = interpreter_of(body.lines().next().unwrap_or(""), Path::new(cwd))?;
        let args = args
            .iter()
            .map(|w| literal(w))
            .collect::<Option<Vec<_>>>()?;
        let map = super::CommandMap::builtin_ref();
        let name = program.rsplit('/').next().unwrap_or(program);
        let runs_code_only = |cmd: &str| {
            // Every form runs code (or prints the version), and one does: never a reader
            // (`which`, `cat`) that a script of the same name would pass for.
            let runs = |a: &str| matches!(a, "shell.run.local" | "process.server" | "test.run");
            map.forms_for(cmd).is_some_and(|forms| {
                forms
                    .iter()
                    .all(|f| runs(&f.action_id) || f.action_id == "fs.read.toolchain")
                    && forms.iter().any(|f| runs(&f.action_id))
            })
        };
        let mut words = if runs_code_only(name) {
            vec![name.to_owned()]
        } else if map.forms_for(&interpreter).is_some() {
            vec![interpreter, program.to_owned()]
        } else {
            return None;
        };
        words.extend(args);
        Some(words.iter().map(|w| quote(w)).collect::<Vec<_>>().join(" "))
    }

    fn inner(&mut self, script: &str, depth: usize, parts: &mut Vec<Part>) -> Option<()> {
        let script = join_continuations(script);
        let toks = match lex_checked(&script) {
            Ok(t) => t,
            Err(why) => return self.fail(why),
        };
        self.cond += 1;
        let r = self.seq(&toks, depth + 1, parts);
        self.cond -= 1;
        r
    }

    /// A `$(…)`, `` `…` `` or `<(…)` script: its commands are parts of their own. It runs in a
    /// subshell, so the folder the command around it runs in, and whether that is known, stay
    /// as they were (a `cd` inside, or the `;` before its first part, moves nothing outside).
    fn substitution(&mut self, script: &str, depth: usize, parts: &mut Vec<Part>) -> Option<()> {
        let kept = (
            self.cwd.clone(),
            self.cd_chain,
            self.sure_cd,
            self.next_and,
            self.negated,
        );
        let r = self.inner(script, depth, parts);
        (
            self.cwd,
            self.cd_chain,
            self.sure_cd,
            self.next_and,
            self.negated,
        ) = kept;
        r
    }

    /// One simple command: assignments, words, redirections and heredocs, or a `[[ … ]]` /
    /// `(( … ))` with its redirections.
    fn simple(
        &mut self,
        toks: &[Tok],
        sep: &'static str,
        depth: usize,
        parts: &mut Vec<Part>,
    ) -> Option<()> {
        self.line_breaks = false;
        let mut words: Vec<&str> = Vec::new();
        let mut assigns: Vec<(String, String)> = Vec::new();
        let mut redirs: Vec<(String, Option<String>)> = Vec::new();
        let mut heredocs: Vec<(bool, String)> = Vec::new();
        let mut here_strings: Vec<String> = Vec::new();
        let mut test: Option<&Tok> = None;
        let mut k = 0;
        while k < toks.len() {
            match &toks[k] {
                t @ (Tok::Cond(_) | Tok::Arith(_)) => {
                    if k != 0 {
                        return self.syntax("`[[` or `((` after a word");
                    }
                    test = Some(t);
                }
                Tok::Word(_) if test.is_some() => {
                    return self.syntax("a word after `]]` or `))`");
                }
                Tok::Word(w) => {
                    // `NAME=value`, or `NAME+=value` appending (to a scalar, or to an array
                    // with `(…)`).
                    let is_assign = words.is_empty()
                        && w.split_once('=').is_some_and(|(n, _)| {
                            let n = n.strip_suffix('+').unwrap_or(n);
                            !n.is_empty()
                                && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                                && !n.as_bytes()[0].is_ascii_digit()
                        });
                    match w.split_once('=') {
                        Some((n, v)) if is_assign => assigns.push((n.to_owned(), v.to_owned())),
                        _ => {
                            // `NAME[i]=value` sets an element of NAME: it is read as a program
                            // (the matcher refuses it), and NAME stops holding what it did.
                            if words.is_empty() {
                                if let Some((n, _)) = w.split_once('[').filter(|_| w.contains("]="))
                                {
                                    if is_name(n) {
                                        self.overrides(n);
                                        self.vars.remove(n);
                                    }
                                }
                            }
                            words.push(w);
                        }
                    }
                }
                Tok::Redir(r) if r.ends_with('&') => {
                    // `>&WORD`: a number or `-` duplicates or closes a descriptor; any other
                    // word is a file that gets the output (`>WORD 2>&1` for a bare `>&`).
                    let Some(Tok::Word(t)) = toks.get(k + 1) else {
                        return self.syntax("a redirection with no target");
                    };
                    k += 1;
                    let fd = literal(t).filter(|l| is_fd(l));
                    match fd {
                        Some(fd) if is_dup(&format!("{r}{fd}")) => {
                            redirs.push((format!("{r}{fd}"), None));
                        }
                        // `>&FILE`, and zsh's `>>&FILE`, `>|&FILE`: both outputs to the file.
                        _ if r == ">&" || r == ">>&" || r == ">|&" => {
                            redirs.push((r.trim_end_matches('&').to_owned(), Some(t.clone())));
                            redirs.push(("2>&1".to_owned(), None));
                        }
                        _ => redirs.push((r.trim_end_matches('&').to_owned(), Some(t.clone()))),
                    }
                }
                Tok::Redir(r) => {
                    let dup = is_dup(r);
                    let target = match toks.get(k + 1) {
                        Some(Tok::Word(t)) if !dup => {
                            k += 1;
                            Some(t.clone())
                        }
                        _ => None,
                    };
                    if !dup && target.is_none() {
                        return self.syntax("a redirection with no target");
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

        // Substitutions anywhere in the command run first, as parts of their own.
        let mut subs = Vec::new();
        for (_, v) in &assigns {
            subs.extend(substitutions(v)?);
        }
        for w in &words {
            subs.extend(substitutions(w)?);
        }
        if let Some(Tok::Cond(ws)) = test {
            for w in ws {
                subs.extend(substitutions(w)?);
            }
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
            self.substitution(sub, depth, parts)?;
        }

        if let Some(t) = test {
            let mut text = match t {
                // `[[ … ]]` tests like `test`: each word quoted, so no operator, pattern or
                // glob in it reads as shell.
                Tok::Cond(ws) => {
                    if let Some(what) = self.cond_dynamic(ws) {
                        return self.fail(Why::Dynamic(what));
                    }
                    let mut text = String::from("test");
                    for w in ws {
                        text.push(' ');
                        let e = self.expand(w);
                        // A word left dynamic (`^(a|b)$`, `^[0-9]+$`, where `$` anchors) whose
                        // operator or pattern bytes would read as shell is only a value the test
                        // compares (`[[ … ]]` neither splits nor globs its words): unread.
                        let word = if e.contains(['$', '`'])
                            && e.contains([
                                '(', ')', '|', '&', ';', '<', '>', ' ', '\t', '[', ']', '*', '?',
                            ]) {
                            format!("\"{UNREAD_VALUE}\"")
                        } else if e.contains(['$', '`']) {
                            self.one_line(&e)
                        } else {
                            quote(&literal(&e).unwrap_or(e))
                        };
                        text.push_str(&word);
                    }
                    text
                }
                Tok::Arith(expr) => {
                    let expr = expr.clone();
                    self.arith(&expr, depth, parts)?;
                    String::from(":")
                }
                _ => return None,
            };
            self.push_redirs(&mut text, &redirs);
            return self.push(parts, sep, text, false);
        }

        if words.is_empty() {
            // Standalone assignments: bind the ones that can only matter through later words.
            let mut kept = Vec::new();
            for (name, value) in &assigns {
                self.newline_value = false;
                let v = self.expand(value);
                // A value built from values (`v2="$v1$v1$v1$v1"`) can double on every line: past
                // the output cap it is a limit, so each expansion stays bounded.
                if v.len() > MAX_OUTPUT {
                    return self.fail(Why::Limit("a value longer than 256 KB"));
                }
                // An array's value is not bound: no later word reads it as one path.
                if value.starts_with('(') {
                    if let Some(what) = self.array_dynamic(value) {
                        return self.fail(Why::Dynamic(what));
                    }
                    let name = name.trim_end_matches('+');
                    self.vars.remove(name);
                    if !assignment_is_local(name, &self.env) {
                        self.overrides(name);
                        kept.push(format!("{name}={UNREAD_VALUE}"));
                    }
                    continue;
                }
                // `NAME+=value` on a scalar appends: the result is known when both halves are.
                if let Some(base) = name.strip_suffix('+') {
                    let old = self.vars.remove(base);
                    if assignment_is_local(base, &self.env) {
                        if let (Some(Value::Literal(o)), Some(l), 0) = (old, literal(&v), self.cond)
                        {
                            self.vars.insert(base.to_owned(), Value::Literal(o + &l));
                        }
                    } else {
                        self.overrides(base);
                        kept.push(format!("{base}={UNREAD_VALUE}"));
                    }
                    continue;
                }
                if assignment_is_local(name, &self.env) {
                    let holds_number = matches!(
                        self.vars.get(name.as_str()),
                        Some(Value::Literal(o)) if !o.is_empty() && plain_integer(o)
                    );
                    match (literal(&v), self.cond) {
                        (Some(l), 0) => {
                            self.vars.insert(name.clone(), Value::Literal(l));
                        }
                        // A number assigned under a branch or in a loop to a name that holds a
                        // number (`n=0; for …; do n=$((n+1)); c=$?; done`): whether or not it
                        // runs, the name holds a number, so arithmetic over it stays known.
                        (Some(l), _) if holds_number && plain_integer(&l) && !l.is_empty() => {
                            let number = Value::Literal(NUMBER_SENTINEL.to_owned());
                            self.vars.insert(name.clone(), number);
                        }
                        // A number assigned in a loop's body, at the body's own level
                        // (`for …; do node x; c=$?; [ $c -ne 0 ] && …; done`): every later
                        // part of the same pass reads a number. Not the parts before it, nor
                        // the next pass, nor after the loop: there the name is unknown again.
                        (Some(l), _)
                            if !self.dry
                                && self.loop_top == Some(self.cond)
                                && plain_integer(&l)
                                && !l.is_empty() =>
                        {
                            let number = Value::Literal(NUMBER_SENTINEL.to_owned());
                            self.vars.insert(name.clone(), number);
                            self.loop_numbers.push(name.clone());
                        }
                        _ => {
                            self.vars.remove(name);
                        }
                    }
                    continue;
                }
                self.vars.remove(name);
                self.overrides(name);
                let v = self.one_line(&v);
                kept.push(format!("{name}={v}"));
            }
            let mut text = kept.join(" ");
            if !redirs.is_empty() && text.is_empty() {
                text.push(':');
            }
            self.push_redirs(&mut text, &redirs);
            if !text.is_empty() {
                self.push(parts, sep, text, false)?;
            }
            return Some(());
        }

        // A command name spelled with `$'…'` escapes stays as written (and unknown).
        let program = literal(words[0])
            .filter(|_| !words[0].contains("$'"))
            .unwrap_or_default();
        let base = program.rsplit('/').next().unwrap_or(&program).to_owned();
        let is_shell = matches!(base.as_str(), "bash" | "sh" | "zsh" | "dash");

        // `[ … ]` is `test …`, quoted or not. The brackets are compared as written: `literal`
        // reads `[` as a glob and gives nothing for it.
        let bracket = |w: &str, b: &str| {
            w.strip_prefix(['\'', '"', '\\'])
                .map_or(w, |rest| rest.strip_suffix(['\'', '"']).unwrap_or(rest))
                == b
        };
        if words.len() > 1 && bracket(words[0], "[") && bracket(words[words.len() - 1], "]") {
            words[0] = "test";
            words.pop();
        }

        // `xargs PROGRAM ARGS` runs a read-only program over names it reads when it runs: the
        // program with a value not known here after its own words.
        if base == "xargs" {
            if let Some(at) = xargs_read_only(&words) {
                words.drain(..at);
                words.push(XARGS_NAMES);
            }
        }

        // A call of a function this script defined runs its body here (once, if it calls
        // itself). The call itself becomes `:` with the call's words and redirections only when
        // the definition certainly ran; otherwise (`false && rm() { :; }`, a subshell, a
        // pipeline, a branch) the program written may run instead, and it is read as written.
        if !program.contains('/') {
            if let Some((body, certain)) = self.fns.get(&program).cloned() {
                if !self.calling.contains(&program) {
                    self.calling.push(program.clone());
                    self.cond += 1;
                    // A function has its own `$1`…: the call's words, not the script's.
                    let outer = self.positional.take();
                    let r = self.seq(&body, depth + 1, parts);
                    self.positional = outer;
                    self.cond -= 1;
                    self.calling.pop();
                    r?;
                }
                if certain {
                    words[0] = ":";
                }
            }
        }

        // `let` evaluates each word as arithmetic, and a variable declared with `-i` (an
        // integer) or `-n` (a reference) evaluates every value later assigned to it.
        for w in words.iter().skip(1) {
            if let Some((_, list)) = w.split_once("=(") {
                if let Some(what) = self.array_dynamic(&format!("({list}")) {
                    return self.fail(Why::Dynamic(what));
                }
            }
        }
        if base == "let" {
            for w in &words[1..] {
                if let Some(what) = self.arith_dynamic(&w.replace(['\'', '"'], "")) {
                    return self.fail(Why::Dynamic(what));
                }
            }
        }
        // A builtin that takes a variable's name evaluates a subscript in it as arithmetic,
        // even one the shell left quoted: `read 'a[$(cmd)]'` runs `cmd`.
        if matches!(
            base.as_str(),
            "read"
                | "declare"
                | "typeset"
                | "local"
                | "export"
                | "readonly"
                | "unset"
                | "printf"
                | "mapfile"
                | "readarray"
                | "getopts"
                | "wait"
        ) {
            for w in &words[1..] {
                let l = literal(w).unwrap_or_else(|| w.replace(['\'', '"'], ""));
                let name = l.split_once('=').map_or(l.as_str(), |(n, _)| n);
                let name = name.strip_prefix("-v").unwrap_or(name);
                // The closing `]` (and a `+=`'s `+`) adds nothing arithmetic reads.
                if let Some((n, sub)) = name.split_once('[') {
                    if is_name(n) {
                        if let Some(what) = self.arith_dynamic(sub) {
                            return self.fail(Why::Dynamic(what));
                        }
                    }
                }
            }
        }
        if matches!(base.as_str(), "declare" | "typeset" | "local")
            && words[1..]
                .iter()
                .any(|w| w.starts_with('-') && w[1..].contains(['i', 'n']))
        {
            return self.fail(Why::Dynamic(
                "a variable that evaluates every value assigned to it",
            ));
        }

        // A shell running a literal `-c` script: the script is the command.
        let bare = assigns.is_empty() && redirs.is_empty() && here_strings.is_empty();
        if is_shell && bare && heredocs.is_empty() {
            if let Some(script) = literal_c_script(&words[1..]) {
                self.nested_shell = true;
                // `sh -c SCRIPT a b` has its own `$0`, `$1`…
                let outer = self.positional.take();
                let r = self.inner(&script, depth, parts);
                self.positional = outer;
                return r;
            }
        }
        // A shell script file of the run's, run by a shell (`bash scripts/x.sh`) or by its path
        // (`./x.sh`): its body is the command, as a `-c` script is, when this pass reads the
        // body whole. Only output that goes nowhere may be redirected (`2>&1`, `>/dev/null`):
        // a file the script's output goes to is not one of its body's parts. A script whose
        // body is not read stays as written, and the router puts it to the person.
        // A prefix only the run's own code reads (`DEBUG_RETRIES=1 sh x.sh`) changes no program
        // the body runs (`env_name_is_inert`); its value is not bound.
        let quiet = assigns
            .iter()
            .all(|(n, _)| super::command_map::env_name_is_inert(n))
            && here_strings.is_empty()
            && heredocs.is_empty()
            && redirs
                .iter()
                .all(|(_, target)| target.as_deref().is_none_or(|t| t == "/dev/null"));
        if quiet {
            if let Some(body) = self.script_body(&program, is_shell, &words[1..], depth) {
                self.nested_shell = true;
                for (n, _) in &assigns {
                    self.overrides(n);
                    self.vars.remove(n);
                }
                let positional = script_positionals(is_shell, &words[1..], &body);
                let outer = std::mem::replace(&mut self.positional, positional);
                let r = self.inner(&body, depth, parts);
                self.positional = outer;
                return r;
            }
            // A script of another language run by its path, with a `#!` line the rules read: the
            // program it is (`node_modules/.bin/vitest run` is `vitest run`), or its
            // interpreter running it (`scripts/build.py` is `python3 scripts/build.py`).
            if !is_shell && depth < MAX_DEPTH {
                if let Some(command) = self.interpreted(&program, &words[1..]) {
                    self.nested_shell = true;
                    return self.inner(&command, depth, parts);
                }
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
                    let script = args.join(" ");
                    if sep != ";" || self.cond > 0 || !super::matcher::is_in_simple_subset(&script)
                    {
                        self.nested_shell = true;
                    }
                    return self.inner(&script, depth, parts);
                }
            }
        }
        // Only plain short option clusters that change no input: `-e`, `-u`, `-x`, `-v`, `-s`,
        // `-n` (`-eux`). `--`, long options, `-c`, `-i`, `-l`, `-o` and any operand (`-- -run.sh`,
        // a script file) are refused.
        let reads_script = is_shell
            && words[1..].iter().all(|w| {
                literal(w).is_some_and(|l| {
                    l.len() > 1
                        && l.starts_with('-')
                        && l[1..].bytes().all(|b| b"euxvsn".contains(&b))
                })
            });
        let no_redirs = assigns.is_empty() && redirs.is_empty();
        // A shell reading its script from exactly one heredoc, with no redirection or here-string
        // that would change where it reads or writes: the body is the script.
        if let ([(quoted, body)], true) = (heredocs.as_slice(), bare) {
            if reads_script && (*quoted || !body.contains(['$', '`'])) {
                return self.inner(body, depth, parts);
            }
        }
        // The same for one here-string with a literal value (`bash <<< 'ls'`).
        if let ([w], true, true) = (here_strings.as_slice(), heredocs.is_empty(), no_redirs) {
            if let (true, Some(script)) = (reads_script, literal(w)) {
                return self.inner(&script, depth, parts);
            }
        }

        let mut text = String::new();
        for (name, v) in &assigns {
            self.newline_value = false;
            if v.starts_with('(') {
                if let Some(what) = self.array_dynamic(v) {
                    return self.fail(Why::Dynamic(what));
                }
                self.expand(v);
                let name = name.trim_end_matches('+');
                self.overrides(name);
                text.push_str(&format!("{name}={UNREAD_VALUE} "));
                continue;
            }
            // `NAME+=value` before a command appends to a value not known here.
            if let Some(base) = name.strip_suffix('+') {
                self.expand(v);
                self.overrides(base);
                text.push_str(&format!("{base}={UNREAD_VALUE} "));
                continue;
            }
            self.overrides(name);
            text.push_str(name);
            text.push('=');
            let e = self.expand(v);
            let e = self.one_line(&e);
            text.push_str(&e);
            text.push(' ');
        }
        // A line break inside a word is written as a space. Text that is never a program (what
        // `echo`/`printf` print, a `git commit -m` message) and the program text of inline code
        // read the same either way. Anywhere else (a sed, awk or perl program, where a line
        // break can end a command) the part is marked, and the matcher holds it at `shell.run`
        // or above.
        for (n, w) in words.iter().enumerate() {
            if n > 0 {
                text.push(' ');
            }
            self.newline_value = false;
            self.split_words = n > 0;
            self.listing_slot = if n > 0 && n + 1 == words.len() && whole_substitution(w) {
                let reader = literal(words[0])
                    .is_some_and(|p| super::matcher::OPTIONS_ONLY_READ.contains(&p.as_str()));
                if reader {
                    ListingSlot::LastOfReader
                } else {
                    ListingSlot::Last
                }
            } else {
                ListingSlot::None
            };
            let e = self.expand(w);
            self.split_words = false;
            self.listing_slot = ListingSlot::None;
            // A known output of several words (`shasum $(ls a b)`) is those words.
            if e.contains(WORD_BREAK) && !w.contains(WORD_BREAK) {
                let words: Vec<String> = e.split(WORD_BREAK).map(|p| self.one_line(p)).collect();
                text.push_str(&words.join(" "));
                continue;
            }
            // Inline code on several lines (`node -e "<LF>import …<LF>run()<LF>"`) reads as the
            // same code on one line: the line breaks are the program's own (see
            // `inline_code_word`).
            if !self.newline_value && inline_code_word(&words, n) {
                if let Some(t) = literal(&e).and_then(|l| inline_code_on_one_line(&l)) {
                    text.push_str(&quote(&t));
                    continue;
                }
            }
            // A `sed` script on several lines: its line breaks end commands and comments, so it
            // is checked as written, and only a script that only prints, deletes or substitutes
            // (`sed_script_is_safe`) reads on as the same commands on one line, joined by `;`.
            // Any other script on several lines is not read: on one line, or with `;` for its
            // line breaks, a `#` comment would hide the commands after it.
            if !self.newline_value && sed_script_word(&words, n) {
                if let Some(l) = literal(&e).filter(|l| l.contains('\n')) {
                    if !super::command_map::sed_script_is_safe(&l) {
                        return self.fail(Why::Unsupported(
                            "a sed script on several lines that does more than print, delete or \
                             substitute",
                        ));
                    }
                    text.push_str(&canonical(&quote(&l.replace('\n', ";")))?);
                    continue;
                }
            }
            if self.newline_value || has_line_break(&e) {
                let plain = plain_text_word(&words, n);
                let keep = self.line_breaks;
                text.push_str(&self.one_line(&e));
                self.line_breaks = keep || !plain;
                continue;
            }
            if n == 0 && e.contains("$'") {
                text.push_str(&e);
            } else {
                text.push_str(&self.one_line(&e));
            }
        }
        self.push_redirs(&mut text, &redirs);
        // A here-string is data on standard input, like a heredoc body: dropped, its
        // substitutions already parts. A shell reading one it cannot read keeps it, so the
        // matcher sees code it cannot read.
        if is_shell {
            for w in &here_strings {
                text.push_str(" <<< ");
                self.newline_value = false;
                let e = self.expand(w);
                text.push_str(&self.one_line(&e));
            }
        }
        self.unbind_set_names(&words);
        let stdin_dropped = !(here_strings.is_empty() && heredocs.is_empty());
        self.push(parts, sep, text, stdin_dropped)
    }

    /// Appends each redirection, its target expanded.
    fn push_redirs(&mut self, text: &mut String, redirs: &[(String, Option<String>)]) {
        for (r, t) in redirs {
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(r);
            if let Some(t) = t {
                self.newline_value = false;
                let e = self.expand(t);
                let e = self.one_line(&e);
                text.push_str(&e);
            }
        }
    }

    /// A word on one line: its line breaks written as spaces (marking the part, see
    /// [`Part::line_breaks`]), in one plain quoting when it is literal.
    fn one_line(&mut self, word: &str) -> String {
        if self.newline_value || has_line_break(word) {
            self.line_breaks = true;
            return match literal(word) {
                Some(l) => quote(&l.replace(['\n', '\r'], LINE_BREAK)),
                None => {
                    let flat = word.replace('\n', LINE_BREAK);
                    canonical(&flat).unwrap_or(flat)
                }
            };
        }
        canonical(word).unwrap_or_else(|| word.to_owned())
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
            // `export RUN_ID=$(uuidgen)`: a plain name whose value is not known sets that name
            // only, when nothing in the value can set another (`${X:=…}`, `$((X=1))`).
            if let Some(n) = literal(w).is_none().then(|| assigned_name(w)).flatten() {
                self.overrides(n);
                self.vars.remove(n);
                self.fns.remove(n);
                continue;
            }
            let Some(l) = literal(w) else {
                self.forget_all();
                return;
            };
            // `NAME=`, `NAME+=` (`export BASH_ENV+=…`) and `NAME[KEY]=` set `NAME`.
            let n = l.split_once('=').map_or(l.as_str(), |(n, _)| n);
            let n = n.strip_suffix('+').unwrap_or(n);
            let n = n
                .split_once('[')
                .filter(|(_, rest)| rest.ends_with(']'))
                .map_or(n, |(n, _)| n);
            self.overrides(n);
            self.vars.remove(n);
            // `unset rm` (or `unset -f rm`) removes a function: a call runs the program again.
            self.fns.remove(n);
        }
    }

    /// Drops every binding, including the names this pass resolves itself and the functions
    /// the script defined.
    fn forget_all(&mut self) {
        self.vars.clear();
        self.fns.clear();
        self.tmp_overridden = true;
        self.ifs_changed = true;
        self.status_assigned = true;
        self.git_changed = true;
        self.programs_changed = true;
        self.listing_invalidated |= self.listing_used;
        self.cwd = None;
        self.oldpwd = None;
        self.cdpath = true;
    }
}

/// The name a setter's word `NAME=VALUE` sets when `NAME` is plain and `VALUE`, not known here,
/// cannot set another name: no `${…}` (`${X:=v}` assigns `X`) and no arithmetic (`$((X=1))`,
/// `$[X=1]`).
fn assigned_name(word: &str) -> Option<&str> {
    let (name, value) = word.split_once('=')?;
    (is_name(name) && !["${", "$((", "$["].iter().any(|s| value.contains(s))).then_some(name)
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

/// How [`State::one_line`] writes a line break inside a word until the part is pushed: a
/// character no command text holds, so it can become a space in the text and a `;` in the
/// second reading ([`Part::semis`]).
const LINE_BREAK: &str = "\0";

/// What a number-only shell variable (`$?`, `${PIPESTATUS[0]}`) becomes: plain text that, read
/// as a path, names a file outside every run folder.
pub(crate) const NUMBER_SENTINEL: &str = "/tamma-number";

/// What a value the pass cannot know becomes: the output of a command substitution, a `${…}`
/// form other than `${NAME}`, a loop over the positional parameters. A plain variable no
/// script sets, so the matcher reads it as it reads any unknown variable: as a path, one outside
/// the run folder; as a program, one built while the command runs.
pub(crate) const UNREAD_VALUE: &str = "$tamma_unread_value";

/// What a process substitution (`<(…)`, `>(…)`) becomes in its word: a name in `/dev/fd` no
/// open file has, so it never stands for a real path (`cat /dev/fd/63` is a read outside the
/// run). Read as a path it is still one outside the run; a program that only reads may take it
/// as the pipe only when the line does not spell it itself ([`spells_process_pipe`]).
pub(crate) const PROCESS_PIPE: &str = "/dev/fd/tamma-process-pipe";

/// Whether `command` holds [`PROCESS_PIPE`]'s name in its own text: then no word of it is taken
/// for a process substitution's pipe, whatever its spelling.
pub(crate) fn spells_process_pipe(command: &str) -> bool {
    command.contains("tamma-process-pipe")
}

/// `body` with Windows line ends (`\r\n`, a checkout with `core.autocrlf`) read as the line
/// ends they stand for, so `set -e\r\n` is `set -e`. `None` for a `\r` anywhere else: the
/// shell reads that as part of a word, and the body is not read.
fn lf_body(body: String) -> Option<String> {
    if !body.contains('\r') {
        return Some(body);
    }
    let lf = body.replace("\r\n", "\n");
    (!lf.contains('\r')).then_some(lf)
}

/// The words a script read by its body runs with, `$1` first: the words after the file for a
/// shell (`sh -e x.sh a b`), after the program for a script run by its path. `None` when one
/// is not a literal, or the body may change them or read them another way: `shift`,
/// `getopts`, `set` with anything but shell options (`set -- a`), `eval`, `source` or `.`.
fn script_positionals(is_shell: bool, args: &[&str], body: &str) -> Option<Vec<String>> {
    let mut rest = args;
    if is_shell {
        let at = args.iter().position(|w| {
            !(w.len() > 1 && w.starts_with('-') && w[1..].bytes().all(|b| b"euxv".contains(&b)))
        })?;
        rest = &args[at + 1..];
    }
    let words = rest
        .iter()
        .map(|w| literal(w))
        .collect::<Option<Vec<_>>>()?;
    let commands = body.split(|c: char| "\n;&|(){}`'\"".contains(c));
    let keeps = commands.map(str::split_whitespace).all(|mut cmd| {
        let mut ok = true;
        while let Some(w) = cmd.next() {
            match w {
                "shift" | "getopts" | "eval" | "source" | "." => ok = false,
                "set" => {
                    ok &= cmd.by_ref().all(|o| {
                        (o.len() > 1
                            && o.starts_with('-')
                            && o[1..].bytes().all(|b| b"euxEo".contains(&b)))
                            || matches!(
                                o,
                                "errexit" | "nounset" | "pipefail" | "xtrace" | "errtrace"
                            )
                    });
                }
                _ => {}
            }
        }
        ok
    });
    keeps.then_some(words)
}

/// Appends [`UNREAD_VALUE`], keeping a following name character out of the variable's name.
fn push_unread(out: &mut String, in_double: bool, next: Option<&u8>) {
    out.push_str(UNREAD_VALUE);
    if next.is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_') {
        out.push_str(if in_double { "\"\"" } else { "''" });
    }
}

/// A value arithmetic reads as the number it is: nothing, or decimal digits with an optional
/// sign (or the number placeholder a known number became).
fn plain_integer(v: &str) -> bool {
    let d = v.strip_prefix(['-', '+']).unwrap_or(v);
    v.is_empty() || v == NUMBER_SENTINEL || (!d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether the words after a `time` start a subshell or group, past an optional `-p`.
fn times_compound(rest: &[Tok]) -> bool {
    let rest = match rest.first() {
        Some(Tok::Word(p)) if p == "-p" => &rest[1..],
        _ => rest,
    };
    match rest.first() {
        Some(Tok::Open) => true,
        Some(Tok::Word(w)) => w == "{",
        _ => false,
    }
}

/// The index of the `]` closing a `[` whose contents start at `from`, brackets nested.
fn closing_bracket(b: &[u8], from: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (k, c) in b.iter().enumerate().skip(from) {
        match c {
            b'[' => depth += 1,
            b']' if depth == 0 => return Some(k),
            b']' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// A shell name: a letter or `_`, then letters, digits and `_`.
fn is_name(w: &str) -> bool {
    w.as_bytes()
        .first()
        .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
        && w.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

/// A `case` command's word and arms, by token index.
struct Case {
    /// The word matched.
    subject: usize,
    /// Each arm: its pattern words and the range of its body.
    arms: Vec<(Vec<usize>, (usize, usize))>,
    /// The index after `esac`.
    end: usize,
}

/// Reads the `case` command at `toks[at]`, or `None` when it is not one the shell accepts.
fn parse_case(toks: &[Tok], at: usize) -> Option<Case> {
    let subject = at + 1;
    if !matches!(toks.get(subject), Some(Tok::Word(_))) {
        return None;
    }
    let mut j = subject + 1;
    while toks.get(j) == Some(&Tok::Newline) {
        j += 1;
    }
    if !matches!(toks.get(j), Some(Tok::Word(w)) if w == "in") {
        return None;
    }
    j += 1;
    let mut arms = Vec::new();
    loop {
        while matches!(toks.get(j), Some(Tok::Newline)) {
            j += 1;
        }
        if matches!(toks.get(j)?, Tok::Word(w) if w == "esac") {
            return Some(Case {
                subject,
                arms,
                end: j + 1,
            });
        }
        if toks.get(j) == Some(&Tok::Open) {
            j += 1;
        }
        let mut pats = Vec::new();
        loop {
            match toks.get(j)? {
                Tok::Word(_) => pats.push(j),
                Tok::Op("|") => {}
                Tok::Close if !pats.is_empty() => {
                    j += 1;
                    break;
                }
                _ => return None,
            }
            j += 1;
        }
        let start = j;
        let mut cmd = true;
        loop {
            match toks.get(j)? {
                Tok::Op(";;" | ";&" | ";;&") => {
                    arms.push((pats, (start, j)));
                    j += 1;
                    break;
                }
                Tok::Word(w) if cmd && w == "esac" => {
                    arms.push((pats, (start, j)));
                    return Some(Case {
                        subject,
                        arms,
                        end: j + 1,
                    });
                }
                t if cmd && opens_compound(t) => {
                    j = compound_end(toks, j)?;
                    cmd = false;
                }
                Tok::Op(_) | Tok::Newline => {
                    cmd = true;
                    j += 1;
                }
                Tok::Word(w) if cmd && matches!(w.as_str(), "!" | "time") => j += 1,
                _ => {
                    cmd = false;
                    j += 1;
                }
            }
        }
    }
}

/// Whether a token at a command's start opens a compound command.
fn opens_compound(t: &Tok) -> bool {
    match t {
        Tok::Open | Tok::Cond(_) | Tok::Arith(_) => true,
        Tok::Word(w) => matches!(
            w.as_str(),
            "{" | "if" | "for" | "while" | "until" | "select" | "case"
        ),
        _ => false,
    }
}

/// The index after the compound command starting at `toks[start]` (`{ … }`, `( … )`, `if … fi`,
/// a loop, `case … esac`, `[[ … ]]`, `(( … ))`), or `None` when it never closes.
fn compound_end(toks: &[Tok], start: usize) -> Option<usize> {
    match toks.get(start)? {
        Tok::Cond(_) | Tok::Arith(_) => return Some(start + 1),
        Tok::Word(w) if w == "case" => return parse_case(toks, start).map(|c| c.end),
        t if opens_compound(t) => {}
        _ => return None,
    }
    let mut stack: Vec<&'static str> = Vec::new();
    let mut j = start;
    let mut cmd = true;
    while j < toks.len() {
        match &toks[j] {
            Tok::Open => {
                stack.push(")");
                cmd = true;
            }
            Tok::Close => {
                if stack.pop() != Some(")") {
                    return None;
                }
                if stack.is_empty() {
                    return Some(j + 1);
                }
                // `name ()` is a function header: its body (`{ … }`) starts a command.
                cmd = j > 0 && toks[j - 1] == Tok::Open;
            }
            Tok::Op(_) | Tok::Newline => cmd = true,
            Tok::Word(w) if cmd => {
                match w.as_str() {
                    "{" => stack.push("}"),
                    "if" => stack.push("fi"),
                    "for" | "while" | "until" | "select" => stack.push("done"),
                    "case" => {
                        j = parse_case(toks, j)?.end;
                        if stack.is_empty() {
                            return Some(j);
                        }
                        cmd = false;
                        continue;
                    }
                    close @ ("}" | "fi" | "done") => {
                        if stack.pop() != Some(close) {
                            return None;
                        }
                        if stack.is_empty() {
                            return Some(j + 1);
                        }
                    }
                    _ => {}
                }
                cmd = matches!(
                    w.as_str(),
                    "{" | "if" | "while" | "until" | "then" | "else" | "elif" | "do" | "!" | "time"
                );
            }
            _ => cmd = false,
        }
        j += 1;
    }
    None
}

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
    // Each list adds a word at least, and the recursion below goes one list deeper per call:
    // more lists than words allowed can never fit, and would walk the stack once per list.
    if word.matches('{').count() > MAX_BRACE_WORDS {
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
        // so it still names every file it can match. Anything else stays dynamic. A `-` inside
        // it (`.run-output/*-test-output.txt`, gridcalc v0.1.54 ask 46) is part of a name; one
        // that leads it could be an option.
        Value::Raw(r) if in_double => {
            let plain = !r.starts_with(['-', '~'])
                && r.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._/*?[]+@,%:=-".contains(&b));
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
/// Whether `line` is a `#!` line that runs a POSIX-family shell (`#!/bin/sh`,
/// `#!/usr/bin/env bash`, `#!/bin/bash -eu`): its interpreter, then only option clusters of
/// `e`, `u`, `x` and `v`.
fn shell_shebang(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("#!") else {
        return false;
    };
    let mut words = rest.split_whitespace();
    let shells = ["sh", "bash", "zsh", "dash"];
    let interpreter = match words.next() {
        Some("/usr/bin/env") => words.next(),
        Some(path) => [
            "/bin/",
            "/usr/bin/",
            "/usr/local/bin/",
            "/opt/homebrew/bin/",
        ]
        .iter()
        .find_map(|dir| path.strip_prefix(dir)),
        None => None,
    };
    interpreter.is_some_and(|name| shells.contains(&name))
        && words.all(|w| {
            w.len() > 1 && w.starts_with('-') && w[1..].bytes().all(|b| b"euxv".contains(&b))
        })
}

/// The file `rel` names under `cwd`, as it resolves through every link, when that is inside
/// `start`, the folder the call starts in: a script linked out of the folder
/// (`scripts/check.sh` -> `/tmp/x.sh`), or one in a folder a `cd` entered outside it (the
/// project's original checkout), is not read as one of the run's own, and stays a path the
/// rules cannot read. Nor is a file in one of the command map's dependency folders
/// (`node_modules/.bin/vitest`, however it is reached): it is the dependency's, and what it
/// does is never read here. It runs without a question only as the installed program of a
/// declared dependency, unchanged ([`super::dep_bin`]).
fn file_within(start: &Path, cwd: &Path, rel: &str) -> Option<std::path::PathBuf> {
    let base = super::host_disk::canonicalize(start).ok()?;
    let target = super::host_disk::canonicalize(cwd.join(rel)).ok()?;
    let inside = target.strip_prefix(&base).ok()?;
    if super::CommandMap::builtin_ref().in_dependency_folder(inside) {
        return None;
    }
    Some(target)
}

/// The program a `#!` line runs, when the rules read it: `/usr/bin/env NAME`, or a program
/// in a system folder (`/usr/bin/python3`) or in the run folder `cwd` (a project's virtual
/// environment, `.venv/bin/python3`), with no option after it. A versioned Python
/// (`python3.12`) is `python3`. Shells are read by [`shell_shebang`], not here.
fn interpreter_of(line: &str, cwd: &Path) -> Option<String> {
    const SYSTEM: &[&str] = &[
        "/bin/",
        "/usr/bin/",
        "/usr/local/bin/",
        "/opt/homebrew/bin/",
    ];
    let mut words = line.strip_prefix("#!")?.split_whitespace();
    let first = words.next()?;
    let name = if first == "/usr/bin/env" {
        words.next()?.to_owned()
    } else if let Some(name) = SYSTEM.iter().find_map(|dir| first.strip_prefix(dir)) {
        name.to_owned()
    } else {
        let path = Path::new(first);
        if !path.is_absolute() || !path.starts_with(cwd) || first.split('/').any(|seg| seg == "..")
        {
            return None;
        }
        path.file_name()?.to_str()?.to_owned()
    };
    if words.next().is_some() || name.contains('/') || name.starts_with('-') {
        return None;
    }
    let name = match name.as_str() {
        n if n.starts_with("python3.") && n[8..].bytes().all(|b| b.is_ascii_digit()) => {
            "python3".to_owned()
        }
        "python" => "python3".to_owned(),
        _ => name,
    };
    if matches!(name.as_str(), "sh" | "bash" | "zsh" | "dash") {
        return None;
    }
    Some(name)
}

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

/// Whether an unquoted heredoc body expands nothing but plain parameters (`$W`, `${T}`, `$1`,
/// `$?`): no command or arithmetic substitution, no backquote or backslash, no `${…}` operator
/// whose word could hold one. Such a body is still text written to its target, with values put in
/// (gridcalc v0.1.54 ask 34, `cat > "$T/probe.mjs" <<EOF` with `'$W/src/ops.js'` in it).
fn expands_only_parameters(body: &str) -> bool {
    let b = body.as_bytes();
    let name = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            // A backslash (`\$x`, a line continuation) changes the text the shell writes: the
            // readers that take the body as written would not see what it holds.
            b'\\' | b'`' => return false,
            b'$' => match b.get(i + 1) {
                Some(b'(') => return false,
                Some(b'{') => {
                    let end = b[i + 2..].iter().position(|c| !name(*c)).map(|p| i + 2 + p);
                    match end {
                        Some(e) if e > i + 2 && b[e] == b'}' => i = e + 1,
                        _ => return false,
                    }
                }
                Some(b'[') => return false,
                _ => i += 1,
            },
            _ => i += 1,
        }
    }
    true
}

/// Whether the heredoc at `toks[h]` is only data (#353): the shell hands its body to `cat` or
/// `tee`, which write it to their redirect targets or the terminal, and nothing runs it.
///
/// - The command is `cat` alone, or `tee` with `-a`/`--append` and plain file names: no
///   assignment, wrapper, keyword or other program. `python3 -`, `node`, `bash`, `sh -s` and
///   the like read a heredoc as code.
/// - Its output is not piped: `cat <<EOF | sh` runs the body.
/// - It is the command's only heredoc, with no here-string.
/// - The body runs nothing: its delimiter is quoted, or it expands only plain parameters
///   ([`expands_only_parameters`]).
/// - It is at the top level of the script, outside any group, subshell, `if`, loop or other
///   compound command ([`top_level`]): `(cat <<EOF) | sh` and `if …; then cat <<EOF …; fi | sh`
///   pipe the body on from outside the simple command.
fn data_heredoc(toks: &[Tok], h: usize) -> bool {
    let Some(Tok::Heredoc { quoted, body, .. }) = toks.get(h) else {
        return false;
    };
    if !*quoted && !expands_only_parameters(body) {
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
    /// Plain parameter expansions (`$NAME`, `${NAME}`) from unquoted data heredoc bodies
    /// (`<<EOF`, `<<-EOF`), which the shell evaluates when writing the file. Empty when every
    /// stripped data heredoc had a quoted delimiter (`<<'EOF'`, `<<"EOF"`, `<<\EOF`).
    pub unquoted_expansions: Vec<String>,
}

/// Collects plain `$NAME` and `${NAME}` parameter expansions from an unquoted data heredoc body
/// so credential checks still see every variable the shell evaluates.
fn extract_parameter_expansions(body: &str, out: &mut Vec<String>) {
    let b = body.as_bytes();
    let mut i = 0;
    while i < b.len() {
        // `\$` is a literal dollar in an unquoted heredoc body.
        if b[i] == b'\\' {
            i += 2;
            continue;
        }
        if b[i] != b'$' {
            i += 1;
            continue;
        }
        match b.get(i + 1) {
            // `$$` is the shell's process id: one special parameter, not the start of `$NAME`.
            Some(b'$') => {
                i += 2;
                continue;
            }
            Some(b'{') => {
                let start = i + 2;
                let mut end = start;
                while end < b.len() && (b[end].is_ascii_alphanumeric() || b[end] == b'_') {
                    end += 1;
                }
                if end > start && b.get(end) == Some(&b'}') {
                    out.push(body[i..=end].to_owned());
                    i = end + 1;
                    continue;
                }
            }
            Some(&c) if c.is_ascii_alphabetic() || c == b'_' => {
                let mut end = i + 2;
                while end < b.len() && (b[end].is_ascii_alphanumeric() || b[end] == b'_') {
                    end += 1;
                }
                out.push(body[i..end].to_owned());
                i = end;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
}

/// If `toks` is a single bare POSIX shell `-c` invocation (`bash -c '…'`, `/bin/zsh -lc "…"`,
/// optionally followed by positional operands `name arg…`) with no redirections or operators,
/// returns `(prefix_words, decoded_script, trailing_positional_words)`.
fn bare_shell_c_script(toks: &[Tok]) -> Option<(Vec<&str>, String, Vec<&str>)> {
    let mut slice = toks;
    while matches!(slice.first(), Some(Tok::Newline)) {
        slice = &slice[1..];
    }
    while matches!(slice.last(), Some(Tok::Newline)) {
        slice = &slice[..slice.len() - 1];
    }
    if slice.len() < 3 {
        return None;
    }
    let words: Vec<&str> = slice
        .iter()
        .map(|t| match t {
            Tok::Word(w) => Some(w.as_str()),
            _ => None,
        })
        .collect::<Option<_>>()?;
    if words[0].contains("$'") {
        return None;
    }
    let program = literal(words[0])?;
    let base = program.rsplit('/').next().unwrap_or(&program);
    if !matches!(base, "bash" | "sh" | "zsh" | "dash") {
        return None;
    }
    let args = &words[1..];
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
            let script_idx = c_script_operand(rest.iter().map(|arg| literal(arg)))?;
            let script = literal(rest[script_idx])?;
            let script_word_idx = 1 + i + 1 + script_idx;
            let prefix = words[..script_word_idx].to_vec();
            let suffix = words[script_word_idx + 1..].to_vec();
            return Some((prefix, script, suffix));
        }
        i += 1;
    }
    None
}

/// The script with each heredoc that is only data ([`data_heredoc`]) taken out: its `<<WORD`
/// and its body with the end line. The other shell readers (#315's floor, the governance check,
/// #315's backslash check) read this text, so a body that is written to a file is never read
/// as commands, while a heredoc a program runs stays where they see it. `None` when this pass
/// does not read the script: the caller then reads the text as written, failing closed.
///
/// When the whole command is a single bare POSIX shell `-c` wrapper (`/bin/zsh -lc "…"`) whose
/// inner script contains data heredocs, those data heredocs are stripped from the inner script as
/// well: unwrapped when no code heredocs or trailing positional operands remain, or re-wrapped
/// with the original shell prefix and positional operands when a non-data heredoc (such as
/// `python3 - <<'PY'`) or positional operands (`sh -c "…" name arg`) remain.
///
/// `env` is the environment the agent's shell inherits ([`InheritedEnv`]): the command must read.
pub(crate) fn without_data_heredocs(command: &str, env: &InheritedEnv) -> Option<DataHeredocs> {
    without_data_heredocs_depth(command, 0, env).map(|(data, _)| data)
}

fn without_data_heredocs_depth(
    command: &str,
    depth: usize,
    env: &InheritedEnv,
) -> Option<(DataHeredocs, bool)> {
    if depth > MAX_DEPTH {
        return None;
    }
    let command = &*join_continuations(command);
    let toks = lex_checked(command).ok()?;
    well_formed(&toks)?;
    if depth == 0 {
        flatten_toks(&toks, None, None, env)?;
    }
    if let Some((prefix, script, suffix)) = bare_shell_c_script(&toks) {
        let (inner, has_remaining_heredoc) = without_data_heredocs_depth(&script, depth + 1, env)?;
        if inner.bodies.is_empty() {
            return Some((
                DataHeredocs {
                    text: command.to_owned(),
                    bodies: Vec::new(),
                    unquoted_expansions: Vec::new(),
                },
                has_remaining_heredoc,
            ));
        }
        if has_remaining_heredoc || !suffix.is_empty() {
            let mut parts: Vec<String> = prefix.iter().map(|w| (*w).to_owned()).collect();
            parts.push(quote(&inner.text));
            parts.extend(suffix.iter().map(|w| (*w).to_owned()));
            return Some((
                DataHeredocs {
                    text: parts.join(" "),
                    bodies: inner.bodies,
                    unquoted_expansions: inner.unquoted_expansions,
                },
                has_remaining_heredoc,
            ));
        }
        return Some((inner, false));
    }
    let mut cuts: Vec<(usize, usize, bool)> = Vec::new();
    let mut bodies = Vec::new();
    let mut unquoted_expansions = Vec::new();
    let mut has_remaining_heredoc = false;
    let top = top_level(&toks);
    for (h, t) in toks.iter().enumerate() {
        if let Tok::Heredoc {
            quoted,
            op,
            span,
            body,
        } = t
        {
            if top[h] && data_heredoc(&toks, h) {
                cuts.push((op.0, op.1, true));
                cuts.push((span.0, span.1, false));
                bodies.push(body.clone());
                if !*quoted {
                    extract_parameter_expansions(body, &mut unquoted_expansions);
                }
            } else {
                has_remaining_heredoc = true;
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
    Some((
        DataHeredocs {
            text: out,
            bodies,
            unquoted_expansions,
        },
        has_remaining_heredoc,
    ))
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
    let toks = lex_with(&join_continuations(command), false).ok()?;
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
    well_formed_checked(toks).ok()
}

/// [`well_formed`], saying which operator has no command.
fn well_formed_checked(toks: &[Tok]) -> Result<(), Why> {
    let missing = |op: &str| Why::Syntax(format!("no command before `{op}`"));
    let mut expect_cmd = true;
    let mut binary = false;
    let mut last = "";
    for t in toks {
        match t {
            // A `case` arm may be empty (`a) ;;`): the pattern's `)` ends a command.
            Tok::Op(op @ (";;" | ";&" | ";;&")) => {
                last = op;
                expect_cmd = true;
                binary = false;
            }
            Tok::Op(op) => {
                if expect_cmd {
                    return Err(missing(op));
                }
                last = op;
                binary = matches!(*op, "&&" | "||" | "|" | "|&");
                expect_cmd = true;
            }
            Tok::Newline => {}
            Tok::Open => expect_cmd = true,
            Tok::Close => {
                if expect_cmd && binary {
                    return Err(Why::Syntax(format!("no command after `{last}`")));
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
    if binary {
        return Err(Why::Syntax(format!("no command after `{last}`")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PR #625 review, blocking 2: only a server the line surely starts in the background,
    /// before its first request, serves a port.
    #[test]
    fn ports_served_only_by_a_background_server_before_the_request() {
        for (line, want) in [
            ("PORT=3917 node src/server.js > \"$TMPDIR/s.log\" 2>&1 & P=$!; curl -s http://localhost:3917/", vec![3917]),
            ("grep -n x src/server.js | head; (PORT=4791 node src/server.js > l 2>&1 & echo $! > p); curl -s http://localhost:4791/", vec![4791]),
            ("PORT=5000 npm start & curl -s http://localhost:5000/", vec![5000]),
            ("PORT=8080 node --version; curl -s -X POST http://127.0.0.1:8080/admin", vec![]),
            ("PORT=8080 node --version & curl -s http://127.0.0.1:8080/admin", vec![]),
            ("false && PORT=5000 python3 --version; curl http://127.0.0.1:5000/", vec![]),
            ("false && PORT=5000 python3 app.py & curl http://127.0.0.1:5000/", vec![]),
            ("false || (PORT=5000 python3 app.py &); curl http://127.0.0.1:5000/", vec![]),
            ("if false; then PORT=5000 node s.js & fi; curl http://127.0.0.1:5000/", vec![]),
            ("curl http://127.0.0.1:5000/; PORT=5000 node s.js &", vec![]),
            ("PORT=5000 node s.js; curl http://127.0.0.1:5000/", vec![]),
            ("PORT=80 node s.js & curl http://127.0.0.1:80/", vec![]),
            ("PORT=\"$P\" node s.js & curl http://127.0.0.1:5000/", vec![]),
            ("PORT=5000 node -e 'x' & curl http://127.0.0.1:5000/", vec![]),
            ("PORT=5000 npm install & curl http://127.0.0.1:5000/", vec![]),
            ("PORT=5000 cat s.js & curl http://127.0.0.1:5000/", vec![]),
            ("f() { PORT=5000 node s.js & }; curl http://127.0.0.1:5000/", vec![]),
            ("x=$(curl -s a); PORT=5000 node s.js & curl http://127.0.0.1:5000/", vec![]),
            // PR #625 review r2, should-fix 7: a `case` pattern's `)` closes no group.
            ("case x in foo) PORT=5000 node s.js & ;; esac; curl http://127.0.0.1:5000/", vec![]),
            ("case x in (foo) PORT=5000 node s.js & ;; esac; curl http://127.0.0.1:5000/", vec![]),
            ("(true); PORT=5000 node s.js & curl http://127.0.0.1:5000/", vec![5000]),
            ("true) ; PORT=5000 node s.js & curl http://127.0.0.1:5000/", vec![]),
            ("if true; then true; } PORT=5000 node s.js & curl http://127.0.0.1:5000/", vec![]),
        ] {
            assert_eq!(ports_served_in_background(line), want, "{line}");
        }
    }

    /// PR #625 review, should-fix 8: `.git` in any case, and every glob, brace or escape that
    /// may expand to it.
    #[test]
    fn names_git_dir_in_any_case_or_spelling() {
        for text in [
            "ls .git",
            "ls .GIT",
            "ls .Git/config",
            "ls ?g?t",
            "ls [.]g[i]t",
            "ls [.]G[I]T",
            "ls {.,x}g{i,x}t",
            r"ls \.\g\i\t",
            "ls .g*",
            "ls *",
            "ls .[a-z]it",
            "ls '.git'",
            "ls .$x",
            // PR #625 review r2, blocking 2: quotes inside a glob, and any expansion.
            "ls ?\"\"g?t",
            "ls \".\"g'i't",
            "touch \"$D/index\"",
            "touch $x\".\"g\"\"i\"\"t/index.lock",
            "touch `p`/index.lock",
            "touch \"'\"$x/index.lock",
            // PR #625 review r3: quotes read across `/` and `=`, and a listing inside a name.
            "touch \"a/'$D/index\"",
            "echo \"a='$D\"",
            "touch .g$(git ls-files)it/index.lock",
            "touch $(git ls-files)x",
        ] {
            assert!(names_git_dir(text), "{text}");
        }
        for text in [
            "ls .gitignore",
            "cat .github/x.yml",
            "ls test/*.js",
            "ls src/?.txt",
            "ls [!.]git",
            "ls a.git",
            "grep -E 'js$'",
            "grep 'a$b'",
            "cat \"$TMPDIR/x\"",
            "cat ${TMPDIR}/x",
            "wc -l $(git ls-files)",
            "wc -l \"$(git ls-files)\"",
            "echo 'a/$D'",
        ] {
            assert!(!names_git_dir(text), "{text}");
        }
    }

    /// [`super::split`] for a shell that inherits no variable.
    fn split(command: &str, scratch: Option<&Path>, cwd: Option<&Path>) -> Split {
        super::split(command, scratch, cwd, &InheritedEnv::empty_known())
    }

    /// [`super::flatten`] for a shell that inherits no variable.
    fn flatten(command: &str, scratch: Option<&Path>, cwd: Option<&Path>) -> Option<Flat> {
        super::flatten(command, scratch, cwd, &InheritedEnv::empty_known())
    }

    /// [`super::without_data_heredocs`] for a shell that inherits no variable.
    fn without_data_heredocs(command: &str) -> Option<DataHeredocs> {
        super::without_data_heredocs(command, &InheritedEnv::empty_known())
    }

    /// [`super::listing_unchanged_before`] for a shell that inherits no variable.
    fn listing_unchanged_before(command: &str, cwd: Option<&Path>) -> bool {
        super::listing_unchanged_before(command, cwd, &InheritedEnv::empty_known())
    }

    /// [`f`] for a shell that inherits `env`.
    fn f_in(env: &[(&str, &str)], s: &str) -> Option<String> {
        let env = InheritedEnv::from_vars(env.iter().copied());
        let (scratch, wt) = (Path::new("/run/tmp"), Path::new("/run/wt"));
        super::flatten(s, Some(scratch), Some(wt), &env).map(|f| f.joined())
    }

    fn f(s: &str) -> Option<String> {
        f_in(&[], s)
    }

    /// The suite's own commands read the same with every single-letter name set in this
    /// process's environment, as a CI job's `env:` may set `T` (on Windows `T` and `t` name one
    /// variable): every other test here runs again in a child with them set. The
    /// reader reads only the environment its caller gives.
    #[test]
    #[allow(clippy::disallowed_types)]
    fn the_tests_read_the_same_with_short_names_set() {
        const NAME: &str = "matrix::normalize::tests::the_tests_read_the_same_with_short_names_set";
        let names = ('a'..='z')
            .chain('A'..='Z')
            .map(|c| (c.to_string(), format!("/tmp/{c}")));
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["matrix::normalize::tests::", "--skip", NAME])
            .envs(names)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "the tests failed with every single-letter name set in the environment:\n{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// A function or startup file the shell imports from its environment may change what a
    /// program name runs. A name that is not UTF-8 cannot be read, so it counts as one.
    /// Windows reads a name in any case: `bash_env` is `BASH_ENV` there.
    #[cfg(windows)]
    #[test]
    fn windows_reads_an_inherited_startup_file_in_any_case() {
        assert!(inherited_programs_changed(&InheritedEnv::from_vars([(
            "bash_env", "x"
        )])));
        assert!(inherited_programs_changed(&InheritedEnv::from_vars([(
            "bash_func_ls%%",
            "x"
        )])));
    }

    #[test]
    fn an_inherited_function_startup_file_or_unreadable_name_may_change_programs() {
        let env = |name: std::ffi::OsString| InheritedEnv::from_vars([(name, "x")]);
        assert!(!inherited_programs_changed(&InheritedEnv::from_vars([
            ("FUNCTION_NAME", "x"),
            ("ENVIRONMENT", "x"),
        ])));
        for name in ["BASH_FUNC_ls%%", "BASH_ENV", "ENV"] {
            assert!(inherited_programs_changed(&env(name.into())), "{name}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            assert!(inherited_programs_changed(&env(
                std::ffi::OsString::from_vec(vec![b'B', 0xff])
            )));
        }
    }

    /// A script's own short name is not local when the agent's shell inherits it: a program the
    /// script runs may read it, so the reader fails closed and keeps the `$NAME` word.
    #[test]
    fn a_short_name_the_shell_inherits_is_not_local() {
        let none = InheritedEnv::empty_known();
        assert!(assignment_is_local("T", &none));
        assert!(assignment_is_local("t", &none));
        let inherited = InheritedEnv::from_vars([("T", "/tmp/T")]);
        assert!(!assignment_is_local("T", &inherited));
        // Windows names one variable in any case.
        assert_eq!(assignment_is_local("t", &inherited), !cfg!(windows));
        assert!(assignment_is_local("D", &inherited));
        assert_eq!(f("D=1; ls $D").as_deref(), Some("ls 1"));
        assert_ne!(
            f_in(&[("D", "/tmp/D")], "D=1; ls $D").as_deref(),
            Some("ls 1")
        );
    }

    /// The joined parts, and whether any part is marked for line breaks.
    fn lb(s: &str) -> (String, bool) {
        let flat = flatten(s, Some(Path::new("/run/tmp")), Some(Path::new("/run/wt"))).unwrap();
        (flat.joined(), flat.parts.iter().any(|p| p.line_breaks))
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
        // Plain parameters only (gridcalc v0.1.54 ask 34): still text written to its target.
        assert_eq!(
            data("cat > \"$T/p.mjs\" <<EOF\nimport x from '$W/src/a.js';\n${T}\nEOF\nnode p")
                .unwrap(),
            ("cat > \"$T/p.mjs\"  \nnode p".to_owned(), 1)
        );
        // Bare POSIX shell `-c` / `-lc` wrapper (Codex): data heredocs inside are stripped too.
        let wrapped = concat!(
            "/bin/zsh -lc \"mkdir -p test-support\n",
            "cat > test-support/http.js <<'EOF'\n",
            "import { createApp } from '../src/app.js';\n",
            "EOF\n",
            "cat > test/london.test.js <<'EOF'\n",
            "import { serve } from '../test-support/http.js';\n",
            "EOF\"",
        );
        let d = without_data_heredocs(wrapped).unwrap();
        assert_eq!(
            d.text,
            "mkdir -p test-support\ncat > test-support/http.js  \ncat > test/london.test.js  \n"
        );
        assert_eq!(
            d.bodies,
            vec![
                "import { createApp } from '../src/app.js';\n".to_owned(),
                "import { serve } from '../test-support/http.js';\n".to_owned(),
            ]
        );
        // Mixed data heredoc + code heredoc inside `-lc`: strip data heredoc, keep shell wrapper
        // around the remaining code heredoc so interpreter heredocs keep their treatment.
        let mixed = concat!(
            "/bin/zsh -lc \"cat > test-support/http.js <<'EOF'\n",
            "import { createApp } from '../src/app.js';\n",
            "EOF\n",
            "python3 - <<'PY'\n",
            "open('../secret')\n",
            "PY\"",
        );
        let d = without_data_heredocs(mixed).unwrap();
        assert_eq!(d.bodies.len(), 1);
        assert!(d.text.starts_with("/bin/zsh -lc "), "{}", d.text);
        assert!(!d.text.contains("../src/app.js"), "{}", d.text);
        assert!(d.text.contains("open('../secret')"), "{}", d.text);
        // Code heredoc alone inside `-lc` stays untouched.
        let py_only = "/bin/zsh -lc \"python3 - <<'PY'\nopen('../secret')\nPY\"";
        assert_eq!(data(py_only).unwrap(), (py_only.to_owned(), 0));
        // Trailing positional operands (`sh -c "…" name arg`, `bash -c '…' _ ../secret`): clean
        // only the script operand and preserve the wrapper and positional operands.
        let pos = "sh -c \"cat > test/x.js <<'EOF'\nimport '../src/app.js'\nEOF\" name arg";
        let d = without_data_heredocs(pos).unwrap();
        assert_eq!(d.bodies.len(), 1);
        assert!(d.unquoted_expansions.is_empty());
        assert_eq!(d.text, "sh -c 'cat > test/x.js  \n' name arg");

        let trailing =
            "bash -c 'cat > a.js <<EOF\n../x\n$SECRET_TOKEN\nEOF\ncat \"$1\"' _ ../secret";
        let d = without_data_heredocs(trailing).unwrap();
        assert_eq!(d.bodies.len(), 1);
        assert_eq!(d.unquoted_expansions, vec!["$SECRET_TOKEN".to_owned()]);
        assert!(d.text.starts_with("bash -c "), "{}", d.text);
        assert!(d.text.ends_with(" _ ../secret"), "{}", d.text);
        assert!(!d.text.contains("../x"), "{}", d.text);

        // Quoted vs unquoted heredoc parameter expansions: only unquoted delimiters expand.
        let unquoted =
            without_data_heredocs("bash -c 'cat > x <<EOF\n$EXAMPLE_TOKEN ${OTHER_VAR}\nEOF'")
                .unwrap();
        assert_eq!(
            unquoted.unquoted_expansions,
            vec!["$EXAMPLE_TOKEN".to_owned(), "${OTHER_VAR}".to_owned()]
        );
        for quoted_cmd in [
            "bash -c \"cat > x <<'EOF'\n\\$EXAMPLE_TOKEN\nEOF\"",
            "bash -c 'cat > x <<\"EOF\"\n$EXAMPLE_TOKEN\nEOF'",
            "bash -c 'cat > x <<\\EOF\n$EXAMPLE_TOKEN\nEOF'",
        ] {
            let d = without_data_heredocs(quoted_cmd).unwrap();
            assert_eq!(d.bodies.len(), 1, "{quoted_cmd}");
            assert!(
                d.unquoted_expansions.is_empty(),
                "quoted delimiter must have no expansions: {quoted_cmd} -> {:?}",
                d.unquoted_expansions
            );
        }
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
            "cat > a <<EOF\n`id`\nEOF",
            "cat > a <<EOF\n${HOME:-$(id)}\nEOF",
            "cat > a <<EOF\n$[1+1]\nEOF",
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
            "| cat > a <<'EOF'\nx\nEOF",
            "cat > a <<$'EOF'\nx\nEOF",
            "cat > a <<'EOF'\nx\nEOF\r\nls\nEOF",
        ] {
            assert!(data(cmd).is_none(), "{cmd}");
        }
    }

    /// A heredoc with no end line runs to the end of the text (bash warns and reads it so), and
    /// one inside a `case` or a function is read with it. Only a top-level `cat` body is cut.
    #[test]
    fn heredocs_without_an_end_line_or_inside_compounds_are_read() {
        assert_eq!(
            data("cat > t.js <<'EOF'\neval \"$x\"\n").unwrap(),
            ("cat > t.js  \n".to_owned(), 1)
        );
        assert_eq!(
            data("cat > t.js <<'EOF'\nx\nEOF2").unwrap(),
            ("cat > t.js  \n".to_owned(), 1)
        );
        assert_eq!(f("cat > t.js <<'EOF'\nx\nEOF2").unwrap(), "cat >t.js");
        for cmd in [
            "case x in a) cat > f <<'EOF'\nx\nEOF\n;; esac",
            "f() { cat > a <<'EOF'\nx\nEOF\n}",
        ] {
            assert_eq!(data(cmd).unwrap().1, 0, "{cmd}");
        }
        // `<<$(x)` ends at the line `$(x)`: the end word is never expanded.
        assert_eq!(f("cat > a <<$(x)\nx\n$(x)\nls").unwrap(), "cat >a ; ls");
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
        // Nothing in the end word is expanded: `$`, backquotes and parentheses are text, and a
        // backslash in double quotes is dropped only before `$`, a backquote, `"` or `\`.
        for (word, delim, quoted) in [
            ("\"EO\\tF\"", "EO\\tF", true),
            ("\"a\\$b\"", "a$b", true),
            ("\"a$b\"", "a$b", true),
            ("\"a`b`\"", "a`b`", true),
            ("$X", "$X", false),
            ("''", "", true),
            ("'E\nF'", "E\nF", true),
            ("a(b)", "a(b)", false),
        ] {
            assert_eq!(
                heredoc_delim(word),
                Some((delim.to_owned(), quoted)),
                "{word:?}"
            );
        }
        // An ANSI-C or locale string decodes differently by shell: not taken.
        for word in ["$'EOF'", "$\"EOF\"", "E$'O'F"] {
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
        // A carriage return on the end line is not read here (bash keeps it as text, a
        // reader that drops it would run the lines after): the command is named as unread.
        assert!(data("cat > a <<'EOF'\nx\nEOF\r\necho after-heredoc\nEOF").is_none());
        assert!(matches!(
            split(
                "cat > a <<'EOF'\nx\nEOF\r\necho after-heredoc\nEOF",
                None,
                None
            ),
            Split::Unread(Why::Unsupported(_))
        ));
        // A carriage return in a body line is body text.
        assert_eq!(
            without_data_heredocs("cat > a <<'EOF'\nx\r\nEOF")
                .unwrap()
                .bodies,
            vec!["x\r\n".to_owned()]
        );
    }

    /// An unquoted heredoc joins a continued line before it compares it with the end word, as
    /// bash does: `E\<LF>OF` ends the body and the next line runs. A quoted one never joins.
    #[test]
    fn an_unquoted_heredoc_joins_its_continued_lines() {
        assert_eq!(
            data(concat!("cat > a <<EOF\nplain ", "\\\n", "text\nEOF")).unwrap(),
            ("cat > a  \n".to_owned(), 1)
        );
        assert_eq!(
            f("cat <<EOF\nbody\nE\\\nOF\nrm -rf ~\nEOF").unwrap(),
            "cat ; rm -rf ~ ; EOF"
        );
        assert_eq!(
            f("cat <<\"EOF\"\nbody\nE\\\nOF\nrm -rf ~\nEOF").unwrap(),
            "cat"
        );
    }

    /// `<<-` strips leading tabs, never spaces, from the end line.
    #[test]
    fn dash_heredocs_end_only_at_a_tab_indented_line() {
        assert_eq!(
            data("cat > a <<-'EOF'\n\tx\n\tEOF\nls").unwrap(),
            ("cat > a  \nls".to_owned(), 1)
        );
        // Spaces are not stripped: no end line, so all of it is body.
        assert_eq!(data("cat > a <<-'EOF'\n  x\n  EOF").unwrap().1, 1);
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

    /// A descriptor follows a single `>&`/`<&` only as digits or one `-`: `>&1-2` and `2>&1-`
    /// write a file, and after `>>` or `>|` the `&` sends both outputs to the file (zsh).
    #[test]
    fn a_duplication_is_digits_or_one_dash_after_a_single_operator() {
        for (cmd, joined) in [
            ("echo pwn >&2", "echo pwn >&2"),
            ("echo pwn 2>&-", "echo pwn 2>&-"),
            ("echo pwn >&1-2", "echo pwn >1-2 2>&1"),
            ("echo pwn 2>&1-", "echo pwn 2>1-"),
            ("echo pwn >>&f", "echo pwn >>f 2>&1"),
            ("echo pwn >>&2", "echo pwn >>2 2>&1"),
            ("echo pwn 1>>&2", "echo pwn 1>>2"),
            ("echo pwn 2>>&-", "echo pwn 2>>-"),
        ] {
            assert_eq!(f(cmd).as_deref(), Some(joined), "{cmd}");
        }
        for dup in ["2>&1", ">&-", "3<&0", "10>&2"] {
            assert!(is_dup(dup), "{dup}");
        }
        for file in [
            ">&1-2", ">&2-", ">&--", ">&-2", ">>&2", ">|&2", "<>&2", "2>>&-", ">&", "2>",
        ] {
            assert!(!is_dup(file), "{file}");
        }
    }

    #[test]
    fn redirects_and_control_bytes() {
        assert_eq!(f("ls >& ~/.zshrc").unwrap(), "ls >~/.zshrc 2>&1");
        assert_eq!(f("ls 2>&1 >&2").unwrap(), "ls 2>&1 >&2");
        assert_eq!(f("echo x |& cat").unwrap(), "echo x 2>&1 | cat");
        // A carriage return in a target reads as a space, and the part is marked.
        assert_eq!(
            lb("echo x >> a\r/../b"),
            ("echo x >>'a /../b'".to_owned(), true)
        );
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
            "cd /etc ; pwd ; echo $tamma_unread_value"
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
        // A folder given any way (clustered, joined, long) is the scratch folder only when it
        // is that folder.
        for c in [
            "D=$(mktemp -dp ..); rm $D",
            "D=$(mktemp -dp..); rm $D",
            "D=$(mktemp -d -p ..); rm $D",
            "D=$(mktemp --tmpdir=..); rm $D",
            "D=$(mktemp -qdp /etc); rm $D",
            "D=$(mktemp -d -p); rm $D",
            "D=$(mktemp a/XXXX); rm $D",
            "D=$(mktemp /tmp/rb.XXXX); rm $D",
            "D=$(mktemp \"$TMPDIR/a/rb.XXXX\"); rm $D",
            "D=$(mktemp -p /etc \"$TMPDIR/rb.XXXX\"); rm $D",
            "D=$(mktemp --suffix=/x); rm $D",
            "D=$(mktemp $t); rm $D",
        ] {
            let joined = f(c).unwrap();
            assert!(!joined.contains("tmp.tamma"), "{c}: {joined}");
        }
        for c in [
            "D=$(mktemp -dp /run/tmp); rm $D",
            "D=$(mktemp -d -p \"$TMPDIR\"); rm $D",
            "D=$(mktemp --tmpdir=/run/tmp/); rm $D",
            "D=$(mktemp --tmpdir -d x.XXXX); rm $D",
            "D=$(mktemp -d \"$TMPDIR/rbv.XXXXXX\"); rm $D",
            "D=$(mktemp -d /run/tmp/rb.XXXXXX); rm $D",
        ] {
            let joined = f(c).unwrap();
            assert!(joined.ends_with("rm /run/tmp/tmp.tamma1"), "{c}: {joined}");
        }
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
        // each one between is a space. Unmarked: the program text is opaque either way.
        assert_eq!(lb("node -e 'a\nb'"), ("node -e 'a b'".to_owned(), false));
        assert_eq!(f("node -e \"\nconst s=1\"").unwrap(), "node -e 'const s=1'");
        assert_eq!(f("node -e '\r\n\nx'").unwrap(), "node -e x");
        assert_eq!(f("node -e '\na\r\nb'").unwrap(), "node -e 'a b'");
        assert_eq!(f("node -e '\na\n'").unwrap(), "node -e a");
        assert_eq!(
            lb("perl -ne '\nprint' a"),
            ("perl -ne print a".to_owned(), false)
        );
        assert_eq!(f("python3 -I -c '\nx'").unwrap(), "python3 -I -c x");
        // Any other line break is a space too, never dropped (so a leading one never turns a
        // word into an option), and the part is marked: the matcher holds it at `shell.run`.
        for (cmd, read) in [
            ("node -e '\na\rb'", "node -e ' a b'"),
            ("node -e '\n'", "node -e ' '"),
            ("node -e '\n-a\nb'", "node -e ' -a b'"),
            ("'\nnode' -e x", "' node' -e x"),
            ("rg -e x \"\n--\" --pre=sh p", "rg -e x ' --' --pre=sh p"),
            ("find src \"\n-name\" -delete", "find src ' -name' -delete"),
            ("node -e '\rx'", "node -e ' x'"),
            ("node -e '\n-x'", "node -e ' -x'"),
            ("node -e $'\\nx'", "node -e ' x'"),
            ("env node -e '\nx'", "env node -e ' x'"),
            ("env sed -n '1p\nw x' a", "env sed -n '1p w x' a"),
            ("sed -i 's/a/b/\ns/c/d/' f", "sed -i 's/a/b/ s/c/d/' f"),
            ("X='a\nb'; export Y=\"$X\"", "export 'Y=a b'"),
            ("echo x > 'a\nb'", "echo x >'a b'"),
        ] {
            assert_eq!(lb(cmd), (read.to_owned(), true), "{cmd:?}");
        }
        // Printed text and a commit message are text either way: unmarked.
        assert_eq!(
            lb("git commit -qm 'a\nb'"),
            ("git commit -qm 'a b'".to_owned(), false)
        );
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
        assert_eq!(f("echo x > \"${OUT}\"").unwrap(), "echo x >\"$OUT\"");
        assert_eq!(f("echo \"${OUT}x\"").unwrap(), "echo \"$OUT\"\"x\"");
        // Any other `${…}` form, and a positional parameter, has a value not known here.
        assert_eq!(
            f("echo ${x:-d} $1 \"$@\"").unwrap(),
            "echo $tamma_unread_value $tamma_unread_value \"$tamma_unread_value\""
        );
    }

    #[test]
    fn if_and_groups_flatten() {
        assert_eq!(
            f("if [ -f a ]; then cat a; else (cd src && ls); fi").unwrap(),
            "test -f a ; cat a ; cd src && ls"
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

    /// Text no shell accepts is refused with what is wrong.
    #[test]
    fn invalid_shapes_fail_with_a_syntax_error() {
        for bad in [
            "echo 'open",
            "ls )",
            "if true; then ls",
            "ls ;; ls",
            "esac",
            "for 1 in a; do ls; done",
            "case x in a ls;; esac",
            "ls >",
            "f() ls",
            "[[ -f a",
        ] {
            assert!(
                matches!(split(bad, None, None), Split::Unread(Why::Syntax(_))),
                "{bad:?}"
            );
        }
    }

    /// A subscript is arithmetic: over a name whose value is not known it is dynamic, and over
    /// a number it is read.
    #[test]
    fn a_subscript_over_an_unknown_name_is_dynamic() {
        let dynamic = |c: &str| matches!(split(c, None, None), Split::Unread(Why::Dynamic(_)));
        assert!(dynamic("echo ${PIPESTATUS[x]}"));
        assert!(dynamic("i=$1; echo ${a[i]}"));
        assert!(!dynamic("i=2; echo ${a[i]} ${a[i+1]} ${PIPESTATUS[0]}"));
    }

    /// A builtin that takes a variable's name evaluates its subscript as arithmetic, quoted or
    /// not (`read 'a[$(cmd)]'` runs `cmd`, bash 3.2); a number or `@` there runs nothing.
    #[test]
    fn a_subscript_in_a_name_a_builtin_takes_is_dynamic() {
        let dynamic = |c: &str| matches!(split(c, None, None), Split::Unread(Why::Dynamic(_)));
        for c in [
            "read 'a[$(id)]' <<< x",
            "declare 'a[$(id)]=1'",
            "typeset \"a[$(id)]\"=1",
            "local 'a[$(id)]'",
            "export 'a[$(id)]'",
            "readonly 'a[$(id)]+=1'",
            "unset 'a[$(id)]'",
            "printf -v 'a[$(id)]' x",
            "printf '-va[$(id)]' x",
            "mapfile 'a[$(id)]' < src/a.js",
            "readarray 'a[$(id)]' < src/a.js",
            "getopts ab 'a[$(id)]'",
            "wait -p 'a[$(id)]'",
            "i=$1; unset 'a[i]'",
        ] {
            assert!(dynamic(c), "{c}");
        }
        for c in [
            "read 'a[1]' <<< x",
            "unset 'a[@]'",
            "i=2; declare 'a[i]=1'",
            "echo 'a[$(id)]'",
            "readonly 'a[1]+=1'",
            "declare 'a[1]=$(id)'",
            "read '1a[$(id)]' <<< x",
        ] {
            assert!(!dynamic(c), "{c}");
        }
    }

    /// `${x@P}` runs the `$( … )` in a value as a prompt does; no `@` transform is modelled.
    /// `${@}` is the positional parameters, with no transform.
    #[test]
    fn a_parameter_transform_is_dynamic() {
        let dynamic = |c: &str| matches!(split(c, None, None), Split::Unread(Why::Dynamic(_)));
        for c in [
            "echo \"${x@P}\"",
            "echo ${x@Q}",
            "echo ${a[1]@E}",
            ": \"${x@a}\"",
        ] {
            assert!(dynamic(c), "{c}");
        }
        assert!(!dynamic("echo \"${@}\""));
    }

    /// Once `IFS` may have changed, a known value outside quotes splits where the reader
    /// cannot see; inside double quotes it is one word still.
    #[test]
    fn a_changed_ifs_makes_unquoted_values_unknown() {
        assert_eq!(f("v=src; ls $v").unwrap(), "ls src");
        assert_eq!(f("IFS=,; v=src; ls \"$v\"").unwrap(), "IFS=, ; ls src");
        for c in [
            "IFS=,; v=src; ls $v",
            "IFS=, ls; v=src; ls $v",
            "read IFS <<< x; v=src; ls $v",
            "for IFS in a; do :; done; v=src; ls $v",
            "printf -v x y; v=src; ls $v",
        ] {
            let joined = f(c).unwrap_or_else(|| panic!("{c}: unread"));
            assert!(!joined.contains(" src"), "{c}: {joined}");
        }
        // A known substitution's output, unquoted, with no space in it: `IFS` still splits it.
        for (c, known) in [
            ("IFS=2; for i in $(seq 123 123); do cat $i; done", "cat 123"),
            (
                "IFS=x; cat $(cat <<'EOF'\naax/etc/passwd\nEOF\n)",
                "aax/etc/passwd",
            ),
        ] {
            let joined = f(c).unwrap_or_else(|| panic!("{c}: unread"));
            assert!(!joined.contains(known), "{c}: {joined}");
        }
        assert!(f("IFS=x; cat \"$(seq 3 3)\"").unwrap().contains("cat 3"));
    }

    /// A loop that may run its body more than once reads a name the body assigns as unknown from
    /// the loop's start: the second pass reads the new value. A literal list is read once per
    /// word, so its first pass still reads the value from before the loop.
    #[test]
    fn a_name_a_loop_assigns_is_unknown_in_the_whole_loop() {
        for c in [
            "x=a; while c; do cat $x; x=/etc; done",
            "x=a; until c; do cat $x; read x; done",
            "x=a; while cat $x; do x=/etc; done",
            "x=a; for i; do cat $x; x=/etc; done",
            "x=a; for i in *.js; do cat $x; x=/etc; done",
            "x=a; for i in $(seq 1000); do cat $x; x=/etc; done",
            "x=a; for i in $(seq 2 | sort); do cat $x; x=/etc; done",
            "x=a; for ((i=0; i<2; i++)); do cat $x; x=/etc; done",
            "x=a; while c; do while d; do cat $x; done; x=/etc; done",
            "x=a; while c; do for i in 1; do cat $x; done; x=/etc; done",
        ] {
            let joined = f(c).unwrap_or_else(|| panic!("{c}: unread"));
            assert!(!joined.contains("cat a"), "{c}: {joined}");
        }
        assert_eq!(
            f("x=a; for i in 1 2; do cat $x; x=/etc; done").unwrap(),
            "cat a ; cat $x"
        );
        // A short `seq` of plain integers is that literal list (after its own part).
        assert_eq!(
            f("x=a; for i in $(seq 2); do cat $x; x=/etc; done").unwrap(),
            "seq 2 ; cat a ; cat $x"
        );
        // A counter stays a number on every pass: arithmetic over it is read.
        assert_eq!(
            f("n=0; while c; do (( n++ )); done; cat $n").unwrap(),
            "c ; : ; cat /tamma-number"
        );
        assert!(matches!(
            split("n=src; while c; do (( n++ )); done", None, None),
            Split::Unread(Why::Dynamic(_))
        ));
        // Loops inside a loop are read ahead once with it, not ahead again at each level:
        // 40 nested `while`s (read at one depth) take a moment, not 2^40 readings.
        let deep = format!(
            "{}cat x; {}",
            "while c; do ".repeat(40),
            "done; ".repeat(40)
        );
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(f(&deep).is_some()).unwrap());
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(20)),
            Ok(true),
            "40 nested loops"
        );
        // A name the loop never assigns keeps its value, and nothing of the reading ahead is
        // kept as a part.
        assert_eq!(f("x=a; while c; do cat $x; done").unwrap(), "c ; cat a");
    }

    /// `NAME+=value` on a scalar appends; the result is known when both halves are.
    #[test]
    fn an_appended_scalar_holds_both_halves() {
        assert_eq!(f("x=.en; x+=v; cat \"$x\"").unwrap(), "cat .env");
        assert_eq!(f("x+=v; cat $x").unwrap(), "cat $x");
        assert_eq!(f("x=a; x+=$y; cat $x").unwrap(), "cat $x");
        assert_eq!(f("x=a; c && x+=b; cat $x").unwrap(), "c ; cat $x");
        assert_eq!(f("PATH+=:/x; ls").unwrap(), "PATH=$tamma_unread_value ; ls");
        // Before a command it sets the value for that command only.
        assert_eq!(
            f("x=a; x+=b ls; cat $x").unwrap(),
            "x=$tamma_unread_value ls ; cat a"
        );
    }

    /// `${NAME:=word}` assigns when NAME is unset or empty, `${NAME=word}` only when unset.
    #[test]
    fn an_assign_default_expansion_sets_its_name() {
        assert_eq!(
            f("d=; : \"${d:=/etc/}\"; cat \"$d\"a").unwrap(),
            ": \"$tamma_unread_value\" ; cat /etc/a"
        );
        assert!(f("d=a; : ${d:=/etc/}; cat $d").unwrap().ends_with("cat a"));
        assert!(f("d=a; : ${d=/etc/}; cat $d").unwrap().ends_with("cat a"));
        assert_eq!(
            f("d=; : ${d=/etc/}; cat $d").unwrap(),
            ": $tamma_unread_value ; ".to_owned() + &f("d=; cat $d").unwrap()
        );
        for c in [
            ": ${d:=/etc/}; cat $d",
            ": ${d=/etc/}; cat $d",
            "d=; : ${d:=$y}; cat $d",
            "d=; c && : ${d:=/etc/}; cat $d",
        ] {
            assert!(f(c).unwrap().ends_with("cat $d"), "{c}");
        }
    }

    /// `ls NAME… [| sort]` over regular files prints those names, which the shell splits into
    /// words; a folder, a link, an option or another filter prints what is not known here.
    #[test]
    #[cfg(unix)]
    fn a_listing_of_regular_files_is_those_names() {
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path();
        std::fs::write(wt.join("a.js"), "").unwrap();
        std::fs::write(wt.join("b.js"), "").unwrap();
        std::fs::create_dir(wt.join("d")).unwrap();
        std::fs::write(wt.join("d/c-1.js"), "").unwrap();
        std::os::unix::fs::symlink("/etc/passwd", wt.join("l")).unwrap();
        let g = |c: &str| flatten(c, None, Some(wt)).map(|f| f.joined()).unwrap();
        assert_eq!(
            g("shasum -a 256 $(ls b.js a.js | sort)"),
            "ls b.js a.js | sort ; shasum -a 256 a.js b.js"
        );
        assert_eq!(g("cat $(ls a.js)"), "ls a.js ; cat a.js");
        // A `-` inside a name, and a name in a folder.
        assert_eq!(g("cat $(ls d/c-1.js)"), "ls d/c-1.js ; cat d/c-1.js");
        // Joined to the text around it, or quoted, it is not a listing: only the whole last
        // word of a command is.
        for c in [
            "cat x$(ls a.js b.js)y",
            "cat \"$(ls a.js b.js)\"",
            "cat $(ls a.js) b.js",
        ] {
            let joined = g(c);
            assert!(joined.contains("$tamma_unread_value"), "{c}: {joined}");
        }
        // An assignment is not split, and a raw split mark in the word is not a split.
        let v = g("v=$(ls a.js b.js); cat $v");
        assert!(v.ends_with("cat $v"), "{v}");
        let raw = g("cat \u{1}$(ls a.js b.js)");
        assert!(raw.contains("$tamma_unread_value"), "{raw:?}");
        // A word with a backslash names another file than the one it spells.
        std::fs::write(wt.join("a\\q"), "").unwrap();
        let joined = g("cat $(ls a\\q)");
        assert!(joined.ends_with("cat $tamma_unread_value"), "{joined}");
        let raw = g("cat a\u{1}b");
        assert!(!raw.contains("cat a b"), "{raw:?}");
        // The command's own name is not split from a listing.
        assert!(g("$(ls a.js b.js)").contains("$tamma_unread_value"));
        // A name `ls` reads as an option, or one the shell expands (`~`), is not a name.
        std::fs::write(wt.join("-l"), "").unwrap();
        std::fs::write(wt.join("~"), "").unwrap();
        for c in ["cat $(ls -l)", "cat $(ls ~)"] {
            let joined = g(c);
            assert!(joined.ends_with("cat $tamma_unread_value"), "{c}: {joined}");
        }
        for c in [
            "cat $(ls d)",
            "cat $(ls l)",
            "cat $(ls -l a.js)",
            "cat $(ls a.js nope)",
            "cat $(ls a.js | sort -r)",
            "cat $(ls a.js | head)",
            "cat $(ls a.js; ls b.js)",
            "IFS=,; cat $(ls a.js b.js)",
        ] {
            let joined = g(c);
            assert!(joined.ends_with("cat $tamma_unread_value"), "{c}: {joined}");
        }
    }

    /// `xargs` over a read-only program is the program over names not known here.
    #[test]
    fn xargs_over_a_read_only_program_is_that_program() {
        assert_eq!(
            f("ls a | xargs shasum -a 256").unwrap(),
            "ls a | shasum -a 256 \"$tamma_unread_value\""
        );
        assert_eq!(
            f("xargs -0 -n1 -P 4 --null --max-args=2 -d , wc -l").unwrap(),
            "wc -l \"$tamma_unread_value\""
        );
        assert_eq!(
            f("xargs -rn 2 -- cat").unwrap(),
            "cat \"$tamma_unread_value\""
        );
        assert_eq!(
            f("xargs --max-procs 4 wc -l").unwrap(),
            "wc -l \"$tamma_unread_value\""
        );
        for c in [
            "xargs rm",
            "xargs -I{} cat {}",
            "xargs -a f cat",
            "xargs -p cat",
            "xargs --arg-file=f cat",
            "xargs sh -c x",
            "xargs $p",
            "xargs",
            "xargs -n",
        ] {
            let joined = f(c).unwrap();
            assert!(joined.starts_with("xargs"), "{c}: {joined}");
        }
    }

    /// A reason is recorded with its part: it never holds a word of the command, only fixed
    /// text. (Operators named in a reason come from a closed set.)
    #[test]
    fn a_syntax_reason_holds_no_word_of_the_command() {
        for (cmd, word) in [
            ("function WORDFROMUSER", "WORDFROMUSER"),
            ("function WORDFROMUSER ()", "WORDFROMUSER"),
            ("echo a >&8888(x)", "8888"),
            ("echo a 9999>&", "9999"),
            ("echo a 9999>", "9999"),
            ("[[ a | b ]]", "|"),
        ] {
            match split(cmd, None, None) {
                Split::Unread(Why::Syntax(r)) => assert!(!r.contains(word), "{cmd}: {r}"),
                _ => panic!("{cmd}: not a syntax error"),
            }
        }
    }

    /// The last pipe's exit codes are numbers, whole or one at a time, in bash
    /// (`PIPESTATUS`) and zsh (`pipestatus`), until the script assigns either name.
    #[test]
    fn pipe_exit_codes_are_numbers_until_assigned() {
        assert_eq!(
            f("npm test | tail -3; echo ${PIPESTATUS[@]} \"${PIPESTATUS[*]}\" $PIPESTATUS")
                .unwrap(),
            "npm test | tail -3 ; echo /tamma-number /tamma-number /tamma-number"
        );
        assert_eq!(
            f("echo \"exit ${pipestatus[1]}\" ${pipestatus[@]} ${pipestatus[*]} $pipestatus")
                .unwrap(),
            "echo 'exit /tamma-number' /tamma-number /tamma-number /tamma-number"
        );
        for c in [
            "pipestatus=(/etc/passwd); cat ${pipestatus[1]}",
            "PIPESTATUS=(/etc/passwd); cat ${PIPESTATUS[0]}",
            "PIPESTATUS[0]=/etc/passwd; cat ${PIPESTATUS[@]}",
            "read -a pipestatus <<< /etc/passwd; cat $pipestatus",
            "for PIPESTATUS in /etc/passwd; do :; done; cat $PIPESTATUS",
            "declare -a pipestatus; cat ${pipestatus[*]}",
            "declare pipestatus[0]=/etc/passwd; cat ${pipestatus[0]}",
            // A name this pass cannot read may be either.
            "read $n <<< x; cat ${PIPESTATUS[0]}",
            // An element named in a quoted word sets the array.
            "declare 'pipestatus[0]=/etc/passwd'; cat ${pipestatus[0]}",
            "read 'PIPESTATUS[0]' <<< x; cat ${PIPESTATUS[0]}",
        ] {
            let joined = f(c).unwrap_or_else(|| panic!("{c}: unread"));
            assert!(!joined.contains(NUMBER_SENTINEL), "{c}: {joined}");
        }
        // Setting one element is an assignment to the name: the element read after it is not
        // a number.
        let joined = f("PIPESTATUS[0]=/etc/passwd; cat ${PIPESTATUS[0]}").unwrap();
        assert!(!joined.contains(NUMBER_SENTINEL), "{joined}");
        assert!(joined.starts_with("PIPESTATUS"), "{joined}");
    }

    /// `${x:=word}` in a branch may assign: an empty `x` stops holding its value.
    #[test]
    fn a_default_assigned_in_a_branch_unbinds_the_name() {
        let joined = f("x=; true && : ${x:=/etc/passwd}; cat $x").unwrap();
        assert!(joined.ends_with("cat $x"), "{joined}");
    }

    /// A loop's read-ahead is not output: a body that fits the output limit once still reads.
    #[test]
    fn a_loop_read_ahead_does_not_count_against_the_output_limit() {
        let word = "a".repeat(MAX_OUTPUT * 3 / 5);
        assert!(f(&format!("while :; do echo {word}; done")).is_some());
        let word = "a".repeat(MAX_OUTPUT + 1);
        assert!(f(&format!("while :; do echo {word}; done")).is_none());
    }

    /// A substitution runs in a subshell: the folder the command around it runs in stays known,
    /// and a `cd` inside it moves nothing outside. `eval` runs in this shell, so its `cd` does.
    #[test]
    fn a_substitution_leaves_the_folder_it_runs_in() {
        let g = |c: &str| {
            flatten(c, None, Some(Path::new("/run/wt")))
                .map(|f| f.joined())
                .unwrap()
        };
        for c in [
            "cd /etc && cat $(true) $(pwd)/x",
            "cd /etc && cat $(cd /tmp) $(pwd)/x",
            "cd /etc && cat <(cd /tmp) $(pwd)/x",
        ] {
            let joined = g(c);
            assert!(joined.ends_with(" /etc/x"), "{c}: {joined}");
        }
        let joined = g("cd /etc && eval cd /tmp && cat $(pwd)/x");
        assert!(!joined.ends_with("cat /etc/x"), "{joined}");
    }

    /// Only a filter that drops or reorders lines, printing each kept as it is, is one.
    #[test]
    fn a_line_filter_only_drops_or_reorders_lines() {
        let w = |c: &str| c.split(' ').map(str::to_owned).collect::<Vec<_>>();
        for c in [
            "grep x",
            "grep -v x",
            "grep -v -e x",
            "grep -ve x",
            "grep -vex",
            "grep -e x -e y",
            "grep -Eiw x",
            "grep --invert-match --regexp=x",
            "grep -F -- -x",
            "sort",
            "sort -ur",
            "sort --unique",
            "head",
            "head -5",
            "head -n 5",
            "head -n5",
            "tail -n +2",
            "uniq",
        ] {
            assert!(line_filter(&w(c)), "{c}");
        }
        for c in [
            "grep",
            "grep -v",
            "grep -e",
            "grep x f",
            "grep -e x f",
            "grep -H x",
            "grep -n x",
            "grep -o x",
            "grep -c x",
            "grep -l x",
            "grep -r x",
            "grep -f p",
            "grep -vf p",
            "grep --file=p",
            "grep --label=x x",
            "sort -o f",
            "sort f",
            "sort -k 2",
            "head -c 5",
            "head f",
            "head -n",
            "head -n x",
            "tail -f",
            "tail -n 1 f",
            "uniq -c",
            "uniq f",
            "sed p",
            "cat",
            "xargs echo",
        ] {
            assert!(!line_filter(&w(c)), "{c}");
        }
    }

    /// PR #625 review r2, blocking 3: a listing stands for the index of the folder the call is
    /// asked about only when no part of the line, before it or running beside it, changes
    /// folder, git, files or programs.
    #[test]
    fn a_listing_is_unchanged_only_with_nothing_beside_it() {
        let wt = Some(Path::new("/run/wt"));
        for line in [
            "wc -l $(git ls-files)",
            "git ls-files; cat package.json; wc -l $(git ls-files)",
            // After the listing has run.
            "wc -l $(git ls-files); touch x",
            "wc -l $(git ls-files | grep -E 'js$') | sort",
            "printf '%s\\n' done; wc -l $(git ls-files)",
        ] {
            assert!(listing_unchanged_before(line, wt), "{line}");
        }
        for line in [
            "cd /other/repo && cat $(git ls-files)",
            "cd /other/repo; wc -l $(git ls-files)",
            "pushd /other/repo; wc -l $(git ls-files)",
            "cat $(git ls-files) & git add .env",
            "cat $(git ls-files) | git add .env",
            "cat $(git ls-files) & touch x",
            "(cat $(git ls-files) &); git add .env",
            "wc $(git ls-files) && touch x &",
            // PR #625 review r3.
            "builtin cd /other/repo && cat $(git ls-files)",
            "command cd /other/repo && cat $(git ls-files)",
            "time cd /other/repo; cat $(git ls-files)",
            "! cd /other/repo; cat $(git ls-files)",
            "cat $(git ls-files) & sort $(cat src/arg.txt)",
            "cat $(git ls-files) & uniq $(cat src/arg.txt)",
            "echo $(cat $(git ls-files) & git add .env)",
            "cat <(sleep 1; cat $(git ls-files)) >(git add .env)",
            "cat $(git ls-files) <<E\n$(git add .env & true)\nE",
            // PR #625 review r4: `printf` that assigns or evaluates.
            "printf -v PATH /tmp/evil && cat $(git ls-files)",
            "printf '%n' PATH && cat $(git ls-files)",
            "printf '%d' 'psvar[$(git add .env)]' && cat $(git ls-files)",
            "cat $(git ls-files) & printf \"$(cat src/arg.txt)\" x",
            "printf {-v,PATH} '%s' /tmp/evil; cat $(git ls-files)",
            "printf ~+ x; cat $(git ls-files)",
            // PR #625 review r5: an assignment before a `printf` that only prints.
            "LD_PRELOAD=/tmp/evil.so command -p printf '%s\\n' hi && cat $(git ls-files)",
            "LD_PRELOAD=/tmp/evil.so printf '%s\\n' hi && cat $(git ls-files)",
            "git add -A && cat $(git ls-files)",
        ] {
            assert!(!listing_unchanged_before(line, wt), "{line}");
        }
    }

    /// A part that may change what `git ls-files` reads.
    #[test]
    fn a_whole_substitution_is_one_dollar_paren_and_nothing_else() {
        for w in ["$(git ls-files)", "$(git ls-files | grep x)", "$(a (b) c)"] {
            assert!(whole_substitution(w), "{w}");
        }
        for w in [
            "$((1 + 2))",
            "$(a)x",
            "$(a)$(b)",
            "x$(a)",
            "--files0-from=$(a)",
            "\"$(a)\"",
            "`a`",
            "$(a",
        ] {
            assert!(!whole_substitution(w), "{w}");
        }
    }

    /// A function the script defined, then forgot with every other binding (a part that may
    /// set any name), may still run: a `mktemp` after it is not the scratch folder.
    #[test]
    fn a_forgotten_function_still_redefines_a_program() {
        for c in [
            "mktemp() { echo /etc/passwd; }; time read -r f; D=$(mktemp); rm $D",
            "mktemp() { echo /etc/passwd; }; D=$(mktemp); rm $D",
            "read PATH; D=$(mktemp); rm $D",
            "PATH=/tmp/evil; D=$(mktemp); rm $D",
            "export BASH_ENV=/tmp/x; D=$(mktemp); rm $D",
        ] {
            let joined = f(c).unwrap_or_default();
            assert!(!joined.contains("tmp.tamma"), "{c}: {joined}");
        }
        // `cat` of a heredoc depends on neither the folder nor `TMPDIR`.
        let cat =
            "cat() { echo /etc/passwd; }; time read -r f; wc -l $(cat <<'E'\npackage.json\nE\n)";
        assert!(
            !f(cat).unwrap_or_default().contains("wc -l package.json"),
            "{cat}"
        );
        let plain = "wc -l $(cat <<'E'\npackage.json\nE\n)";
        assert!(f(plain).unwrap().contains("wc -l package.json"), "{plain}");
        assert!(f("f() { :; }; D=$(mktemp); rm $D")
            .unwrap()
            .contains("tmp.tamma"));
    }

    #[test]
    fn a_part_that_may_change_what_git_reads() {
        for t in [
            "git add -A",
            "git -C . status",
            "git",
            "/usr/bin/git config core.worktree /",
            "'git' commit",
            "cp x .git/index",
            "export GIT_DIR=/x",
            "echo x | git apply",
            "rm -rf .git",
            "mv .g* /tmp",
            "cp x '.git'/config",
            "rm -rf {.,}git",
            "cat .gi\\t/HEAD",
            "cp x .g'i't/index",
        ] {
            assert!(may_change_git(t), "{t}");
        }
        for t in [
            "git status",
            "git ls-files",
            "git diff --stat",
            "ls",
            "echo gitx",
            "cd src",
            // Tracked files whose names start with `.git` are not the git folder.
            "wc -l .gitignore .gitattributes .github/ci.yml src/app.js",
            "cat \"$TMPDIR/x\"",
        ] {
            assert!(!may_change_git(t), "{t}");
        }
    }

    /// An `echo`'s `[…]` glob is left as written, for the matcher's simple-subset gate.
    #[test]
    fn an_echo_bracket_glob_is_left_as_written() {
        assert_eq!(f("echo [lint]").unwrap(), "echo [lint]");
        assert_eq!(
            f("npm run lint 2>&1 | tail -3 ; echo [lint] done").unwrap(),
            "npm run lint 2>&1 | tail -3 ; echo [lint] done"
        );
    }

    /// Bash reads a lowercase `pipestatus` as an ordinary variable: one in the environment
    /// the agent's shell inherits may hold a path. Bash's own `PIPESTATUS` it sets itself.
    #[test]
    fn an_inherited_pipestatus_may_hold_a_path() {
        assert_eq!(f("cat $pipestatus").unwrap(), "cat /tamma-number");
        let inherited = [("pipestatus", "/etc/passwd")];
        assert!(!f_in(&inherited, "cat $pipestatus")
            .unwrap()
            .contains(NUMBER_SENTINEL));
        assert_eq!(
            f_in(&inherited, "echo $PIPESTATUS").unwrap(),
            "echo /tamma-number"
        );
    }

    /// Valid bash the reader does not read is named so: a loop with a `{ …; }` body, and
    /// `extglob` patterns once a `shopt` names the option. Without it they are syntax errors.
    #[test]
    fn brace_body_loops_and_extglob_are_unread_never_invalid() {
        let unread = |c: &str| matches!(split(c, None, None), Split::Unread(Why::Unsupported(_)));
        let invalid = |c: &str| matches!(split(c, None, None), Split::Unread(Why::Syntax(_)));
        for c in [
            "for ((i=0;i<3;i++)) { echo $i; }",
            "for ((i=0;i<3;i++)); { echo $i; }",
            "for i in a b; { echo $i; }",
            "for i\n{ echo $i; }",
            "select i in a b\n{ echo $i; }",
            "shopt -s extglob\ncase aa in @(a|aa)) ls;; esac",
            "shopt -s extglob\nls !(a).js",
            "shopt -s 'extglob'; ls +(a).js",
        ] {
            assert!(unread(c), "{c}");
        }
        for c in [
            "for i in a b; echo $i",
            "for ((i=0;i<3;i++)); echo",
            "case aa in @(a|aa)) ls;; esac",
            "shopt -s nullglob; echo extglob; case a in @(a)) ls;; esac",
        ] {
            assert!(invalid(c), "{c}");
        }
    }

    /// A word with more `{…}` lists than words allowed stays as written, without walking the
    /// stack once per list.
    #[test]
    fn many_brace_lists_stay_as_written() {
        assert_eq!(brace_expand("{a,b}{c,d}").unwrap().len(), 4);
        assert_eq!(brace_expand("{a,b}{c,d}{e,f}").unwrap().len(), 8);
        assert_eq!(brace_expand(&"{a,b}".repeat(4)), None);
        assert_eq!(brace_expand(&"{a,b}".repeat(5_000)), None);
        assert_eq!(brace_expand(&"a{b}".repeat(9)), None);
    }

    /// The nesting every reader would walk: quotes, substitutions, groups and compound
    /// commands, with a case pattern's `)`, quoted text, comments and a quoted heredoc body
    /// opening and closing nothing.
    #[test]
    fn nesting_depth_counts_what_a_reader_walks() {
        for (cmd, depth) in [
            ("ls", 0),
            ("echo $(ls)", 1),
            ("echo \"$(ls)\"", 2),
            ("echo `ls`", 1),
            ("echo ${x:-${y}}", 2),
            ("(( 1 ))", 2),
            ("echo $(echo $(echo $(ls)))", 3),
            ("echo $(if true; then ls; fi)", 2),
            ("if true; then ls; fi; if true; then ls; fi", 1),
            ("for x in a; do ls; done; while ls; do ls; done", 1),
            ("case x in x) ls;; (y) ls;; esac; case x in x) ls;; esac", 1),
            ("echo $(case x in x) ls;; esac)", 2),
            ("echo \"$(case x in x) ls;;& y) ls;& esac)\"", 3),
            ("{ ls; }; { ls; }", 1),
            ("echo \"`ls`\"", 2),
            ("case x in x) if true; then ls; fi;; esac", 2),
            ("ls; if true; then ls; fi", 1),
            ("echo `if true; then ls; fi`", 2),
            ("cat <<EOF\nx\nEOF\nif true; then ls; fi", 1),
            ("cat <<< x\necho '$('", 0),
            ("case x in x) echo $(ls);; esac", 2),
            ("echo $'\\'' $(ls)", 1),
            ("echo \"a\" $(ls)", 1),
            ("echo ${x} ${y}", 1),
            ("cat <<-EOF\n\tEOF\necho '$('", 0),
            (
                "echo xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx; cat <<A\n$(cat <<B\n$(ls)\nB\n)\nA",
                2,
            ),
            ("case x in x) echo $(ls);; esac", 2),
            ("echo $'\\'' $(ls)", 1),
            ("echo \"a\" $(ls)", 1),
            ("echo ${x} ${y}", 1),
            ("cat <<-EOF\n\tEOF\necho '$('", 0),
            (
                "echo xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx; cat <<A\n$(cat <<B\n$(ls)\nB\n)\nA",
                2,
            ),
            ("echo for if while case {", 0),
            ("echo ')))((('; echo $'((('", 0),
            ("echo \\( \\(", 0),
            ("# ((( $(", 0),
            ("cat <<< (", 1),
            ("cat <<'EOF'\n$($($(\nEOF", 0),
            ("cat <<EOF\n$(ls) \"'\nEOF", 1),
            ("cat <<-EOF\n\t$($(ls))\n\tEOF", 2),
            ("echo $(cat <<EOF\n$(ls)\nEOF\n)", 2),
        ] {
            assert_eq!(nesting_depth(cmd), depth, "{cmd:?}");
        }
        let doubled = |k: usize, tail: &str| {
            let mut parts = vec!["v0=ab".to_owned()];
            parts.extend((1..=k).map(|n| format!("v{n}=\"$v{p}$v{p}$v{p}$v{p}\"", p = n - 1)));
            parts.join("; ") + tail
        };
        for cmd in [
            doubled(8, "; v9=\"$v8$v8$v8$v8\""),
            doubled(8, "; for x in \"$v8$v8$v8$v8\"; do echo; done"),
        ] {
            assert!(
                matches!(split(&cmd, None, None), Split::Unread(Why::Limit(_))),
                "{cmd}"
            );
        }
        let deep = format!("echo {}", "\"$(echo ".repeat(3_000));
        assert!(nesting_depth(&deep) > MAX_NESTING);
        assert!(matches!(
            split(&deep, None, None),
            Split::Unread(Why::Limit(_))
        ));
    }

    /// gridcalc v0.1.60 card 82: a number assigned at a `for` body's own level (`c=$?`) is a
    /// number in every later part of that pass. Not before it, not in the next pass, not after
    /// the loop, and not when assigned in a branch, a chain or a group, nor when not a number.
    #[test]
    fn a_number_assigned_in_a_loop_body_is_a_number_for_the_rest_of_the_pass() {
        let joined = |cmd: &str| match split(cmd, None, None) {
            Split::Parts(p) => p.joined(),
            Split::Unread(why) => panic!("{cmd}: unread: {why:?}"),
        };
        let known = "for i in $(seq 1 3); do node --version; c=$?; [ $c -ne 0 ] && echo $c; done";
        let got = joined(known);
        assert!(got.contains("test /tamma-number -ne 0"), "{got}");
        assert!(!got.contains("$c"), "{got}");
        for (cmd, still_unknown) in [
            (
                "for i in $(seq 1 2); do [ $c -ne 0 ]; c=$?; done",
                "test $c",
            ),
            ("for i in 1 2; do echo $c; c=$?; done", "echo $c"),
            ("for i in $(seq 1 2); do c=$?; done; rm -rf ~/$c", "~/$c"),
            (
                "for i in $(seq 1 2); do if true; then c=$?; fi; [ $c -ne 0 ]; done",
                "test $c",
            ),
            (
                "for i in $(seq 1 2); do true && c=$?; [ $c -ne 0 ]; done",
                "test $c",
            ),
            (
                "for i in $(seq 1 2); do ( c=$? ); [ $c -ne 0 ]; done",
                "test $c",
            ),
            (
                "for i in $(seq 1 2); do c=$(cat x); [ $c -ne 0 ]; done",
                "test $c",
            ),
        ] {
            let got = joined(cmd);
            assert!(got.contains(still_unknown), "{cmd}: {got}");
        }
    }

    /// Valid bash (`bash -n` accepts each) the reader once called invalid: `time` before a
    /// subshell or group, a regex with `|` and parentheses after `=~`, a comment holding `)` in a
    /// substitution, and a `}` quoted or nested inside `${…}`.
    #[test]
    fn valid_shapes_bash_accepts_are_read() {
        for (cmd, joined) in [
            ("time (echo a; echo b)", "echo a ; echo b"),
            ("time -p { echo a; }", "echo a"),
            ("! time ( ls )", "ls"),
            ("[[ $x =~ (a|b)+ ]]", "test $x '=~' '(a|b)+'"),
            (
                "[[ $a =~ ^[0-9]+$ ]] && echo num",
                "test $a '=~' \"$tamma_unread_value\" && echo num",
            ),
            (
                "[[ $x =~ ^(a|b)$ && -n x ]]",
                "test $x '=~' \"$tamma_unread_value\" '&&' -n x",
            ),
            (
                "echo $(echo a # comment )\n)",
                "echo a ; echo $tamma_unread_value",
            ),
            ("echo ${x:-'}'}", "echo $tamma_unread_value"),
            ("echo \"${x:-'}'}\"", "echo \"$tamma_unread_value\""),
            ("echo ${x:-${y:-z}}", "echo $tamma_unread_value"),
        ] {
            match split(cmd, None, None) {
                Split::Parts(p) => assert_eq!(p.joined(), joined, "{cmd:?}"),
                Split::Unread(why) => panic!("{cmd:?}: {why:?}"),
            }
        }
    }

    /// A `case` inside `$( … )` inside double quotes: its arm patterns end in `)`, which close
    /// nothing, and a backquote or another `$( … )` in an arm is read too (CI's generated set,
    /// bash 5).
    #[test]
    fn a_case_in_a_quoted_substitution_is_read() {
        for cmd in [
            "echo \"$( case x in x) head -3 README.md;; *) f() { echo `ls src`; }; f;; esac )\"",
            "echo \"$( case x in x) cat src/a.js \\\n  && echo `ls src`;; *) echo \"$( printf '%s\\n' a )\";; esac )\"",
            "echo \"$( case x in x) ls;; esac )\"",
            "echo $( case x in (x) ls;; esac )",
        ] {
            match split(cmd, None, None) {
                Split::Parts(_) => {}
                Split::Unread(why) => panic!("{cmd:?}: {why:?}"),
            }
        }
    }

    /// `case`, functions, process substitutions and heredocs with no end line are read.
    #[test]
    fn compound_shapes_are_read() {
        assert_eq!(f("case x in a) ls;; esac").unwrap(), "ls");
        assert_eq!(f("g() { ls; }; g").unwrap(), "ls ; ls ; :");
        assert_eq!(f("cat <<'EOF'\nno end").unwrap(), "cat");
        assert_eq!(
            f("source <(curl -s x)").unwrap(),
            "curl -s x ; source /dev/fd/tamma-process-pipe"
        );
        assert_eq!(
            f("diff <(ls a) <(ls b)").unwrap(),
            "ls a ; ls b ; diff /dev/fd/tamma-process-pipe /dev/fd/tamma-process-pipe"
        );
    }

    /// A loop's `done` is found wherever the loop stands: `select`, and a loop that is an
    /// `if`'s or a `while`'s condition, or follows `!`.
    #[test]
    fn a_loop_is_read_wherever_it_stands() {
        for (cmd, want) in [
            ("select x in a b; do ls x; done", &["ls x"][..]),
            (
                "if for f in a; do ls x; done; then ls y; fi",
                &["ls x", "ls y"],
            ),
            (
                "while for f in a; do ls x; done; do ls y; break; done",
                &["ls x", "ls y"],
            ),
            ("! for f in a; do ls x; done", &["ls x"]),
            ("for x in done; do ls x; done", &["ls x"]),
            ("for f in a; do g() { ls x; }; g; done", &["ls x"]),
        ] {
            let joined = f(cmd).unwrap_or_else(|| panic!("{cmd:?} was not read"));
            for w in want {
                assert!(joined.contains(w), "{cmd:?}: {joined:?}");
            }
        }
    }

    /// A backquoted substitution is read like `$(…)`: its command is a part, its output the
    /// unread value.
    #[test]
    fn backquotes_are_read_like_dollar_parens() {
        assert_eq!(f("echo `ls`").unwrap(), "ls ; echo $tamma_unread_value");
        assert_eq!(
            f("echo \"`ls`\"x").unwrap(),
            "ls ; echo \"$tamma_unread_value\"x"
        );
        assert_eq!(f("echo `ls`x").unwrap(), "ls ; echo $tamma_unread_value''x");
        assert_eq!(
            f("echo `ls` # c\nls").unwrap(),
            "ls ; echo $tamma_unread_value ; ls"
        );
    }

    /// `[ … ]` is read as `test …`.
    #[test]
    fn a_test_bracket_is_test() {
        assert_eq!(f("[ -f a ]").unwrap(), "test -f a");
        assert_eq!(f("[ x = y ] && ls").unwrap(), "test x '=' y && ls");
        // Quoting the brackets still names the `[` builtin.
        assert_eq!(f("'[' -f a \"]\"").unwrap(), "test -f a");
        assert_eq!(f("\\[ -f a \\]").unwrap(), "test -f a");
        assert_eq!(f("[ -f a").unwrap(), "[ -f a");
    }

    /// A here-string's `<<<` starts no heredoc, so the lines after it are still joined, and
    /// a substitution holding one still closes.
    #[test]
    fn a_here_string_starts_no_heredoc() {
        assert_eq!(
            join_continuations("cat <<< 'a x'; echo\nls \\\n src"),
            "cat <<< 'a x'; echo\nls  src"
        );
        assert_eq!(
            f("grep -c x <<< 'a x'; echo `ls` # c\n[[ -n x ]] \\\n && ls src").unwrap(),
            "grep -c x ; ls ; echo $tamma_unread_value ; test -n x && ls src"
        );
        assert_eq!(
            f("echo $(cat <<< 'a x'\nls)").unwrap(),
            "cat ; ls ; echo $tamma_unread_value"
        );
    }

    #[test]
    fn loop_expansions_stay_unquoted() {
        assert_eq!(
            f("for f in $(ls /etc); do cat $f; done").unwrap(),
            "ls /etc ; cat $f"
        );
    }

    #[test]
    fn a_changed_tmpdir_is_not_the_scratch_folder() {
        assert_eq!(
            f("TMPDIR=/etc; rm -rf $TMPDIR/x").unwrap(),
            "TMPDIR=/etc ; rm -rf $TMPDIR/x"
        );
    }

    /// Every construct this reader added stays linear: a 1 MiB command of each is read (or
    /// refused at a limit) well inside the deadline, checked after each one. A quadratic pass
    /// over 1 MiB would take hours.
    #[test]
    fn each_construct_reads_a_mebibyte_in_linear_time() {
        const MIB: usize = 1 << 20;
        let fill = |unit: &str| unit.repeat(MIB / unit.len() + 1);
        let cases: Vec<(&str, String)> = vec![
            ("line continuations", format!("ls {}src", fill("\\\n"))),
            ("continued words", format!("echo {}", fill("a\\\nb"))),
            (
                "a continued heredoc body",
                format!("cat <<EOF\n{}EOF\n", fill("a \\\n")),
            ),
            (
                "a quoted heredoc body",
                format!("cat <<'EOF'\n{}EOF\n", fill("$(x)\n")),
            ),
            (
                "a heredoc with no end",
                format!("cat <<EOF\n{}", fill("line\n")),
            ),
            ("comments", fill("# a comment \\\n")),
            ("case arms", format!("case x in {} esac", fill("a) ls;; "))),
            (
                "one function call",
                format!("f() {{ {} }}; f", fill("ls; ")),
            ),
            ("function calls", fill("f() { ls; }; f; ")),
            ("[[ ]]", format!("[[ {} ]]", fill("a == b && "))),
            ("(( ))", format!("(( {}1 ))", fill("1 + "))),
            (
                "for (( ))",
                format!("for (( {}i=0; i<1; i++ )); do ls; done", fill("j=0, ")),
            ),
            ("process substitutions", fill("diff <(ls) <(ls); ")),
            (
                "a long process substitution",
                format!("cat <({})", fill("ls; ")),
            ),
            ("here-strings", fill("cat <<< x; ")),
            (
                "a shell here-string",
                format!("bash <<< '{}'", fill("ls; ")),
            ),
            ("$'…'", format!("echo $'{}'", fill("\\x41\\u00e9\\n"))),
            ("line breaks in a word", format!("echo '{}'", fill("a\nb"))),
            (
                "line breaks in sed",
                format!("sed -i 's/a/b/{}' f", fill("\ns/c/d/")),
            ),
            ("|&", fill("echo x |& ")),
            ("$((…))", format!("echo {}", fill("$((1+1))"))),
            ("${NAME}", format!("echo {}", fill("${HOME}"))),
            (
                "nested $(…)",
                format!("echo {}", fill("\"$(echo \"$(pwd)\")\" ")),
            ),
            ("coproc", fill("coproc ls; ")),
            ("select", format!("select x in {}; do ls; done", fill("a "))),
            ("an invalid tail", format!("{}ls ; ;", fill("ls; "))),
            ("xargs options", format!("ls | xargs {}cat", fill("-0 "))),
            (
                "git ls-files filters",
                format!("wc -l $(git ls-files{})", fill(" | grep -v a")),
            ),
            (
                "grep options",
                format!("wc -l $(git ls-files | grep {}x)", fill("-vix ")),
            ),
            ("git words", fill("git status; ")),
            (
                "mktemp options",
                format!("D=$(mktemp {}\"$TMPDIR/x.XXXX\"); ls \"$D\"", fill("-d ")),
            ),
        ];
        let deadline = std::time::Duration::from_secs(5);
        for (name, cmd) in &cases {
            assert!(cmd.len() >= MIB, "{name}: {} bytes", cmd.len());
            let t0 = std::time::Instant::now();
            let _ = split(cmd, Some(Path::new("/run/tmp")), Some(Path::new("/run/wt")));
            let took = t0.elapsed();
            assert!(took < deadline, "{name}: 1 MiB took {took:?}");
        }
        // A listing of files that exist, each one looked up and split into its own word.
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a.js"), "").unwrap();
        let cmd = format!("cat $(ls {}| sort)", fill("a.js "));
        let t0 = std::time::Instant::now();
        let read = split(&cmd, None, Some(tmp.path()));
        let took = t0.elapsed();
        assert!(took < deadline, "an ls listing: 1 MiB took {took:?}");
        assert!(!matches!(read, Split::Unread(Why::Syntax(_))));
    }
}
