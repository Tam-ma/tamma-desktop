//! Raise-only environment access floor for live tool approvals (5i part A).
//!
//! - A shell request (any harness: `Bash`, `shell`, OpenCode `bash`, ACP `execute`, or any
//!   request carrying a `command`) whose text names a v1 tool gets the floor's entry next to
//!   its own. The decision takes the highest level, so the floor only ever asks more of a
//!   person. See [`tamma_decide::env_floor`].
//! - Agents never change the labels, and never read Tamma's own data: any tool aimed under
//!   Tamma's state root (but the run's own worktree and, for reads, its evidence folder), and
//!   any shell command that names the labels file, the state root, a path under it or a folder
//!   that holds it, is refused at every dial.
//! - Agents never read agent session transcripts (`~/.claude*/projects`): another session's
//!   conversation is not an input, and Tamma hands each step what it needs. Any tool aimed
//!   there, and any shell command that names a path there, is refused at every dial.

use std::path::{Component, Path, PathBuf};

use serde_json::Value;
use tamma_decide::decision::{
    ActionEntry, DecisionReason, ReasonCode, StateRootEntry, StateRootTrigger, StateRootTriggerKind,
};
use tamma_decide::env_floor::{self, EnvAction, Floor, Place, LABELS_FILE};

use crate::driver::ApprovalRequest;
use crate::shell_reach::{self, Device, Fence, Reach};

/// Tool names that run a shell command, across harnesses (compared lower case).
pub(crate) const SHELL_TOOLS: &[&str] = &[
    "bash",
    "shell",
    "sh",
    "zsh",
    "execute",
    "exec",
    "exec_command",
    "run",
    "run_command",
    "run_shell_command",
    "run_terminal_cmd",
    "shell_command",
    "local_shell",
    "terminal",
    "command",
    "powershell",
];

/// Tool names that only read (compared lower case); everything else may write.
pub(crate) const READ_TOOLS: &[&str] = &[
    "read",
    "read_file",
    "view",
    "glob",
    "grep",
    "ls",
    "list",
    "search",
    "webfetch",
    "web_fetch",
    "websearch",
    "web_search",
];

/// Most text inspected from one request.
const MAX_TEXT: usize = 256 * 1024;

/// Every string in a value (each array item on its own).
fn strings(v: &Value) -> Vec<String> {
    match v {
        Value::String(s) => vec![s.clone()],
        Value::Array(items) => items.iter().flat_map(strings).collect(),
        _ => Vec::new(),
    }
}

/// A command field: a string, or an argv array joined back into one command.
fn command_field(v: &Value) -> Vec<String> {
    match v
        .as_array()
        .map(|a| a.iter().map(Value::as_str).collect::<Option<Vec<_>>>())
    {
        Some(Some(argv)) if !argv.is_empty() => {
            vec![shlex::try_join(argv.iter().copied()).unwrap_or_else(|_| argv.join(" "))]
        }
        _ => strings(v),
    }
}

pub(crate) fn is_shell(req: &ApprovalRequest) -> bool {
    let name = req.tool_name.to_ascii_lowercase();
    SHELL_TOOLS.contains(&name.as_str())
        || ["command", "cmd", "commands"].iter().any(|k| {
            req.input
                .get(k)
                .is_some_and(|v| v.is_string() || v.is_array())
        })
}

/// The shell command text a request runs, across harnesses. Several commands are joined by
/// newlines (so none of them can pass as a single simple command). A shell tool with no
/// command field is judged by its whole request.
pub(crate) fn command_of(req: &ApprovalRequest) -> Option<String> {
    let mut text = shell_command_text(req)?;
    // Cut on a character boundary: `truncate` panics inside a multi-byte character.
    let mut cut = MAX_TEXT.min(text.len());
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text.truncate(cut);
    Some(text)
}

/// Full command text for checks that must fail closed when the shell parser's limit is exceeded.
pub(crate) fn shell_command_text(req: &ApprovalRequest) -> Option<String> {
    if !is_shell(req) {
        return None;
    }
    let mut parts = Vec::new();
    for key in ["command", "cmd"] {
        parts.extend(command_field(&req.input[key]));
    }
    for key in ["commands", "patterns"] {
        parts.extend(strings(&req.input[key]));
    }
    parts.extend(strings(&req.input["metadata"]["command"]));
    if parts.is_empty() {
        parts.push(req.tool_name.clone());
        parts.push(req.input.to_string());
    }
    Some(parts.join("\n"))
}

/// Paths a write or edit request names, across harnesses.
pub(crate) fn paths_of(req: &ApprovalRequest) -> Vec<String> {
    let mut out = Vec::new();
    let input = &req.input;
    for key in [
        "file_path",
        "filePath",
        "filepath",
        "path",
        "notebook_path",
        "target",
        "destination",
        "patterns",
    ] {
        out.extend(strings(&input[key]));
    }
    for key in ["filepath", "filePath", "path"] {
        out.extend(strings(&input["metadata"][key]));
    }
    for change in input["changes"].as_array().into_iter().flatten() {
        out.extend(strings(&change["path"]));
        for key in ["move_path", "movePath"] {
            out.extend(strings(&change["kind"][key]));
        }
    }
    for loc in input["locations"].as_array().into_iter().flatten() {
        out.extend(strings(&loc["path"]));
    }
    out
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

/// Where `p` really lands: symlinks followed as far as the path exists. Each part is
/// resolved in order, so `..` after a symlink leaves the symlink's target, not its folder.
pub(crate) fn landing(p: &Path) -> PathBuf {
    landing_checked(p).0
}

/// [`landing`], and whether the way there can't be trusted: a step that resolves through
/// `/proc` (its links name another process's folders, and `/dev/fd` is one on Linux), or a
/// `..` right after a link (a person decides rather than this reading modelling it).
pub(crate) fn landing_checked(p: &Path) -> (PathBuf, bool) {
    // Once per decision ([`tamma_core::paths::DiskScope`]): every pass over a command asks it.
    tamma_core::paths::looked_once("landing_checked", p, || landing_walk(p))
}

fn landing_walk(p: &Path) -> (PathBuf, bool) {
    let mut cur = PathBuf::new();
    // For each part still on the path: was it a link?
    let mut links: Vec<bool> = Vec::new();
    let mut odd = false;
    for c in p.components() {
        match c {
            Component::Prefix(_) | Component::RootDir => cur.push(c),
            Component::CurDir => {}
            // `cur` is already resolved where it exists, so its parent is the real one.
            Component::ParentDir => {
                odd |= links.pop() == Some(true);
                cur.pop();
            }
            Component::Normal(name) => {
                cur.push(name);
                links.push(std::fs::symlink_metadata(&cur).is_ok_and(|m| m.is_symlink()));
                if let Ok(real) = tamma_core::paths::canonicalize(&cur) {
                    cur = real;
                }
                odd |= shell_reach::passes_proc(&cur);
            }
        }
    }
    (cur, odd)
}

pub(crate) fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// A path folded for comparison: lower case, like the command text (Windows and macOS
/// compare names without case).
fn fold(p: &Path) -> PathBuf {
    PathBuf::from(p.to_string_lossy().to_ascii_lowercase())
}

/// The home folder's spellings in a lower-cased command.
const HOME_SPELLINGS: &[&str] = &[
    "~",
    "$home",
    "${home}",
    "$userprofile",
    "${userprofile}",
    "%userprofile%",
];

/// The words of a command that may name paths: its text split at shell punctuation, and (on
/// POSIX shells, when it parses) each word as the shell sees it after quotes and escapes. A
/// colon splits a word, except after a drive letter (`c:/users/…`), which is kept both ways.
fn command_words_cased(command: &str, lowercase: bool) -> Vec<String> {
    let mut text = if lowercase {
        command.to_ascii_lowercase()
    } else {
        command.to_owned()
    };
    if cfg!(windows) {
        text = text
            .replace("$env:userprofile", "$userprofile")
            .replace("$env:home", "$home")
            .replace('\\', "/");
    }
    let mut words = Vec::new();
    push_words(&text, &mut words);
    if !cfg!(windows) {
        for word in shlex::split(&text).unwrap_or_default() {
            push_words(&word, &mut words);
        }
    }
    words
}

#[cfg(test)]
fn command_words(command: &str) -> Vec<String> {
    command_words_cased(command, true)
}

fn push_words(text: &str, out: &mut Vec<String>) {
    let words = text.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                ';' | '&' | '|' | '<' | '>' | '(' | ')' | '\'' | '"' | '`' | '=' | ','
            )
    });
    for word in words.filter(|w| !w.is_empty()) {
        // `//?/c:/x`: the drive path behind a device prefix, before `:` splits it (no such
        // word names a path off Windows, so it is pushed everywhere).
        if let Device::Drive(rest) = shell_reach::device_prefix(word) {
            out.push(rest.to_owned());
        }
        let parts: Vec<&str> = word.split(':').collect();
        out.extend(
            parts
                .iter()
                .filter(|p| !p.is_empty())
                .map(|p| (*p).to_owned()),
        );
        for pair in parts.windows(2) {
            if pair[0].len() == 1
                && pair[0].as_bytes()[0].is_ascii_alphabetic()
                && pair[1].starts_with('/')
            {
                out.push(format!("{}:{}", pair[0], pair[1]));
            }
        }
    }
}

/// The literal folder part of a path with wildcards or variables in it: up to the last `/`
/// before the first of them (`~/.tam*/x` → `~/`), or the whole path without any.
fn literal_part(raw: &str) -> &str {
    match raw.find(['*', '?', '[', '{', '$', '%']) {
        Some(at) => &raw[..raw[..at].rfind('/').map_or(0, |s| s + 1)],
        None => raw,
    }
}

fn drive_path(word: &str) -> bool {
    let b = word.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\')
}

/// The path a command word spells out: absolute or under a spelling of the home folder. A
/// wildcard or variable stands for the folder before it; any other word resolves to nothing here
/// (the shell reading in [`crate::shell_reach`] resolves the rest). Case is preserved on Unix
/// (Windows words arrive folded).
fn word_path(word: &str, home: Option<&Path>) -> Option<PathBuf> {
    // `\\?\c:\x` and `\\.\c:\x` (`//?/c:/x` here) are `c:/x` on Windows. Another device form
    // names no path here; the shell reading asks about it.
    let word = match shell_reach::device_prefix(word) {
        Device::Drive(rest) if cfg!(windows) => rest,
        Device::Other if cfg!(windows) => return None,
        _ => word,
    };
    // Git Bash's `/cygdrive/c/x` and `/proc/cygdrive/c/x` are `c:/x`.
    let mapped = match shell_reach::cygdrive(word) {
        Some(Some(drive)) if cfg!(windows) => Some(drive),
        Some(None) if cfg!(windows) => return None,
        _ => None,
    };
    let word = mapped.as_deref().unwrap_or(word);
    let lower = word.to_ascii_lowercase();
    let spelling = HOME_SPELLINGS
        .iter()
        .find(|s| lower == **s || lower.strip_prefix(**s).is_some_and(|r| r.starts_with('/')));
    let path = if let Some(s) = spelling {
        let rest = literal_part(&word[s.len()..]);
        home?.join(rest.trim_start_matches('/'))
    } else if word.starts_with('/') || drive_path(word) {
        PathBuf::from(literal_part(word))
    } else {
        return None;
    };
    Some(lexical(&path))
}

#[cfg(test)]
/// True when any word of the command text, wherever it sits (a heredoc body, a comment, a
/// quoted script), spells out the state root or a path under it other than the run's own
/// folders. `roots` is matched folded (fail-closed on any case variant), while `own` is matched
/// exact-case on Unix (folded on Windows) so a case-distinct active root (`~/.TAMMA`) never
/// grants exceptions to an unrelated `~/.tamma`. `..` parts are resolved lexically, and only
/// whole components count, so `run-10` is not inside `run-1`.
fn names_state_root(
    words: &[String],
    roots: &[PathBuf],
    own: &[PathBuf],
    home: Option<&Path>,
) -> bool {
    named_state_root_path(words, roots, own, home).is_some()
}

/// The first path [`names_state_root`] finds.
fn named_state_root_path(
    words: &[String],
    roots: &[PathBuf],
    own: &[PathBuf],
    home: Option<&Path>,
) -> Option<PathBuf> {
    words.iter().filter_map(|w| word_path(w, home)).find(|p| {
        let folded = fold(p);
        let own_target = if cfg!(windows) {
            folded.as_path()
        } else {
            p.as_path()
        };
        roots.iter().any(|r| folded.starts_with(r))
            && !own.iter().any(|o| own_target.starts_with(o))
    })
}

/// What the decision record names of a path under the state root: the kind of its first entry
/// there, and the entry's name when it exists (an entry of Tamma's own; a name only the
/// command spells is not kept).
fn state_entry(p: &Path, active: &[PathBuf], default: &[PathBuf]) -> StateRootEntry {
    let entry = |kind: &str, name: &str| StateRootEntry {
        kind: kind.to_owned(),
        name: name.to_owned(),
    };
    let lex = lexical(p);
    for r in active {
        let Ok(rel) = lex.strip_prefix(r) else {
            continue;
        };
        let Some(first) = rel.components().next() else {
            return entry("root", "");
        };
        let name = first.as_os_str().to_string_lossy();
        if name.eq_ignore_ascii_case(LABELS_FILE) {
            return entry("labels_file", LABELS_FILE);
        }
        return match std::fs::symlink_metadata(r.join(first)) {
            Ok(m) if m.is_dir() => entry("dir", &name),
            Ok(_) => entry("file", &name),
            Err(_) => entry("other", ""),
        };
    }
    let folded = fold(&lex);
    if default.iter().any(|r| folded.starts_with(fold(r))) {
        return entry("default_root", "");
    }
    entry("other", "")
}

/// The environment the floor reads a command's variables against: this process's, which the
/// agent's shell inherits, as the floor's other looks (`HOME`, the temporary folder) take it.
fn floor_env() -> tamma_decide::matrix::InheritedEnv {
    tamma_decide::matrix::InheritedEnv::of_this_process()
}

/// The index of the first shell part of `command` that `fires` on alone.
fn part_where(command: &str, cwd: Option<&Path>, fires: impl Fn(&str) -> bool) -> Option<usize> {
    tamma_decide::matrix::shell_parts(command, cwd, &floor_env())?
        .iter()
        .position(|p| fires(&p.text))
}

/// The index of the shell part of `command` at which the parts up to it, read together (each
/// `cd` before it moving the next), first `fire`.
fn part_reached(command: &str, cwd: Option<&Path>, fires: impl Fn(&str) -> bool) -> Option<usize> {
    let parts = tamma_decide::matrix::shell_parts(command, cwd, &floor_env())?;
    (0..parts.len()).find(|&k| {
        let prefix = tamma_decide::matrix::join_shell_parts(
            parts[..=k].iter().map(|p| (p.sep, p.text.as_str())),
        );
        fires(&prefix)
    })
}

#[cfg(test)]
/// What the request does with Tamma's own state.
///
/// - Refused: any tool aimed under the state root other than the run's own folder (worktrees
///   live there) and, for a read, its read roots; a search from a folder that holds the root;
///   the labels file from anywhere; a shell command that names the labels file or spells out
///   the root; or one whose programs open a path in it ([`crate::shell_reach`]).
/// - Asked: a shell command whose programs open paths Tamma cannot resolve, or search from a
///   folder that holds the root without naming a path.
///
/// A command may name `read_roots` (the run's read-only evidence folder) only when the caller
/// already scoped it as read-only.
///
/// When `sandbox_verified` is `true`, the OS kernel sandbox (#316) enforces the state-root
/// fence for shell commands, so opaque/inline shell constructs in [`crate::shell_reach`]
/// (heredocs, `python3 -`, `node -e`, `awk`, dynamic loops) do not escalate to `Reach::Ask`
/// while explicit state-root references (`Reach::Refuse`), explicit boundary ambiguities
/// (`/proc`, `..` after symlink, `~user`, recursive search from a holding folder), non-shell
/// tool path checks, and `untrusted_cwd` remain strictly enforced.
pub(crate) fn state_root_reach(
    req: &ApprovalRequest,
    place: Place<'_>,
    state_root: &Path,
    read_roots: &[PathBuf],
    scratch_dir: Option<&Path>,
    sandbox_verified: bool,
) -> Reach {
    let home_dir = home();
    state_root_reach_with_home(
        req,
        place,
        state_root,
        read_roots,
        scratch_dir,
        sandbox_verified,
        home_dir.as_deref(),
    )
}

#[cfg(test)]
fn state_root_reach_with_home(
    req: &ApprovalRequest,
    place: Place<'_>,
    state_root: &Path,
    read_roots: &[PathBuf],
    scratch_dir: Option<&Path>,
    sandbox_verified: bool,
    home_real: Option<&Path>,
) -> Reach {
    fenced_reach(
        req,
        place,
        state_root,
        read_roots,
        scratch_dir,
        sandbox_verified,
        home_real,
        true,
    )
}

/// Every spelling of a fenced root: as given, with links followed, and (on Windows) without a
/// `\\?\` prefix.
fn root_spellings(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::with_capacity(3);
    for p in [
        lexical(root),
        landing(root),
        lexical(tamma_core::paths::simplified(root)),
    ] {
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// What the request does with the folder `root`, fenced as [`state_root_reach`] describes.
/// `state` says `root` is Tamma's state root: the default `~/.tamma` and the labels file are
/// fenced with it, and naming the labels file or Tamma's home variables is refused. Any other
/// folder (an agent's transcripts) is fenced alone.
#[allow(clippy::too_many_arguments)]
fn fenced_reach(
    req: &ApprovalRequest,
    place: Place<'_>,
    state_root: &Path,
    read_roots: &[PathBuf],
    scratch_dir: Option<&Path>,
    sandbox_verified: bool,
    home_real: Option<&Path>,
    state: bool,
) -> Reach {
    fenced_reach_traced(
        req,
        place,
        state_root,
        read_roots,
        scratch_dir,
        sandbox_verified,
        home_real,
        state,
    )
    .0
}

/// [`fenced_reach`], with which trigger refused it.
#[allow(clippy::too_many_arguments)]
fn fenced_reach_traced(
    req: &ApprovalRequest,
    place: Place<'_>,
    state_root: &Path,
    read_roots: &[PathBuf],
    scratch_dir: Option<&Path>,
    sandbox_verified: bool,
    home_real: Option<&Path>,
    state: bool,
) -> (Reach, Option<StateRootTrigger>) {
    // Every spelling of the root: as given, with links followed, and (on Windows) without a
    // `\\?\` prefix. The daemon's root comes from `std::fs::canonicalize`, which gives
    // `\\?\C:\…` there, while tool paths and canonical folders here are `C:\…`; the plain form
    // matches them even when the root does not exist yet, so the floor never misses it.
    let mut active_roots = root_spellings(state_root);
    let active_canonical = landing(state_root);
    // Also protect the user's default `~/.tamma` even when `--home` / `$TAMMA_HOME` points
    // elsewhere (e.g. isolated runs or benchmarks). Group by canonical identity:
    // - When `~/.tamma` resolves to the active state root (including via a symlink `~/.tamma ->
    //   state_root`), merge its spellings into `active_roots` so reads through that alias work.
    // - Otherwise (including case-distinct `~/.TAMMA` vs `~/.tamma` on a case-sensitive FS),
    //   keep `~/.tamma` in `default_roots` (refused) without inheriting active-root exceptions.
    let mut default_roots = Vec::new();
    if let Some(h) = home_real.filter(|_| state) {
        let default_path = h.join(".tamma");
        let default_canonical = landing(&default_path);
        let same_root = default_canonical == active_canonical
            || (cfg!(windows) && fold(&default_canonical) == fold(&active_canonical));
        if same_root {
            for p in root_spellings(&default_path) {
                if !active_roots.contains(&p) {
                    active_roots.push(p);
                }
            }
        } else {
            default_roots = root_spellings(&default_path);
        }
    }
    let inside_active = |p: &PathBuf| active_roots.iter().any(|r| p.starts_with(r) && p != r);
    // The run's own writable folders when they live inside the active state root (its worktree
    // and its private scratch/temp folder).
    let valid_scratch = scratch_dir
        .filter(|d| d.is_absolute())
        .filter(|d| std::fs::symlink_metadata(d).is_ok_and(|m| m.file_type().is_dir()));
    let mut own: Vec<PathBuf> = place
        .project
        .map(landing)
        .filter(inside_active)
        .into_iter()
        .collect();
    if let Some(s) = valid_scratch.map(landing).filter(inside_active) {
        if !own.contains(&s) {
            own.push(s);
        }
    }
    // What a read may name under the active root: the run's own folders and its read roots.
    let named: Vec<PathBuf> = own
        .iter()
        .cloned()
        .chain(read_roots.iter().map(|p| landing(p)).filter(inside_active))
        .collect();
    let roots: Vec<PathBuf> = active_roots
        .iter()
        .chain(default_roots.iter())
        .map(|r| fold(r))
        .collect();
    // Each folder under each spelling of the active state root only. Kept exact-case on Unix
    // (folded on Windows) so a case-distinct active root (`~/.TAMMA`) never grants exceptions to
    // an unrelated `~/.tamma` on a case-sensitive filesystem.
    let spelled = |folders: &[PathBuf]| -> Vec<PathBuf> {
        folders
            .iter()
            .flat_map(|f| {
                active_roots
                    .iter()
                    .filter_map(move |r| f.strip_prefix(r).ok())
                    .flat_map(|rel| {
                        active_roots.iter().map(move |r| {
                            let p = r.join(rel);
                            if cfg!(windows) {
                                fold(&p)
                            } else {
                                p
                            }
                        })
                    })
            })
            .collect()
    };
    let own_paths = spelled(&named);
    let home_for_words = home_real.map(|h| {
        if cfg!(windows) {
            fold(h)
        } else {
            h.to_path_buf()
        }
    });
    let refused = |kind, entry, part| {
        let trigger = StateRootTrigger { kind, entry, part };
        (Reach::Refuse, Some(trigger))
    };
    let entry_of = |p: &Path| state_entry(p, &active_roots, &default_roots);
    let mut reach = Reach::Clear;
    if let Some(command) = command_of(req) {
        let text = command.to_ascii_lowercase();
        let cwd = place.cwd.or(place.project);
        let named = [
            (LABELS_FILE, "labels_file", LABELS_FILE),
            ("tamma_home", "variable", "TAMMA_HOME"),
            ("tamma_state_root", "variable", "TAMMA_STATE_ROOT"),
        ]
        .into_iter()
        .find(|(n, ..)| state && text.contains(n));
        if let Some((n, kind, name)) = named {
            let entry = StateRootEntry {
                kind: kind.to_owned(),
                name: name.to_owned(),
            };
            let part = part_where(&command, cwd, |t| t.to_ascii_lowercase().contains(n));
            return refused(StateRootTriggerKind::EnvVar, entry, part);
        }
        let words_path = |t: &str| {
            named_state_root_path(
                &command_words_cased(t, cfg!(windows)),
                &roots,
                &own_paths,
                home_for_words.as_deref(),
            )
        };
        if let Some(p) = words_path(&command) {
            let part = part_where(&command, cwd, |t| words_path(t).is_some());
            return refused(StateRootTriggerKind::PathWord, entry_of(&p), part);
        }
        let tmp = valid_scratch.map(landing).or_else(shell_tmp);
        let fence = Fence {
            roots: &roots,
            own: &own_paths,
            home: home_real,
            tmp: tmp.as_deref(),
        };
        let bash = posix_shell_tool(&req.tool_name);
        // A heredoc that is only data (`cat > f <<'EOF'`) is read by #320's normalizer and taken
        // out, so its body is not read as commands; the write's target is still read here. Any
        // other heredoc, and a command the normalizer can't read, stays and asks (#353), unless
        // contained by a verified OS sandbox (#316). A shell other than a POSIX one is read as
        // written.
        let env = floor_env();
        let text = if !cfg!(windows) || bash {
            crate::approvals::without_data_heredocs(&command, &env)
        } else {
            std::borrow::Cow::Borrowed(command.as_str())
        };
        let read = |t: &str| {
            shell_reach::reach_with_hit(t, cwd, &fence, cfg!(windows), bash, sandbox_verified, &env)
        };
        let (first, mut hit) = read(&text);
        reach = first;
        // This reading asks at a `( … )` subshell, a `{ …; }` group or a loop it does not
        // follow. The command map's normalizer reads those (#320): when it splits the command
        // into plain parts and none of them changes folder, the plain parts are read the same
        // way. Only a clear or refused reading of them replaces the ask. A heredoc or
        // here-string still in the text (one a program reads as code, #353) keeps the ask.
        if reach == Reach::Ask && (!cfg!(windows) || bash) && !text.contains("<<") {
            if let Some(flat) = tamma_decide::matrix::shell_flat_text(&text, &env) {
                let (plain, plain_hit) = read(&flat);
                if plain != Reach::Ask {
                    reach = plain;
                    hit = plain_hit;
                }
            }
        }
        if reach == Reach::Refuse {
            let entry = hit
                .as_deref()
                .map_or_else(|| entry_of(Path::new("")), entry_of);
            let part = part_reached(&text, cwd, |t| read(t).0 == Reach::Refuse);
            return refused(StateRootTriggerKind::OpenedPath, entry, part);
        }
    }
    let name = req.tool_name.to_ascii_lowercase();
    let read = READ_TOOLS.contains(&name.as_str());
    let search = matches!(name.as_str(), "grep" | "glob" | "search");
    let allowed = if read { own_paths } else { spelled(&own) };
    let base = place.cwd.or(place.project);
    let labels = roots
        .iter()
        .filter(|_| state)
        .map(|r| r.join(LABELS_FILE))
        .collect::<Vec<_>>();
    let mut raws = paths_of(req);
    if search {
        // A search with no folder starts where the tool runs.
        if req.input["path"].is_null() {
            match base {
                Some(b) => raws.push(b.to_string_lossy().into_owned()),
                None => return (reach.max(Reach::Ask), None),
            }
        }
        // Its pattern: a file pattern names paths from the folder (`../../x`, `/x/*`); a
        // content pattern counts only when it spells a path.
        let from = req.input["path"].as_str().unwrap_or(".");
        for key in ["pattern", "glob"] {
            let file_pattern = (name == "glob") == (key == "pattern");
            for p in strings(&req.input[key]) {
                let spelled = p.starts_with(['/', '~', '\\']) || drive_path(&p);
                if spelled {
                    raws.push(p);
                } else if file_pattern {
                    raws.push(format!("{}/{p}", from.trim_end_matches(['/', '\\'])));
                }
            }
        }
    }
    let mut unresolved = false;
    // A request `cwd` Tamma can't trust, and tool paths in MSYS's own tree: a person decides.
    let mut odd_forms = untrusted_cwd(req, place.project, cfg!(windows));
    let forms: Vec<String> = raws
        .iter()
        .flat_map(|raw| {
            let forms = tool_path(raw, cfg!(windows), base, &mut odd_forms);
            unresolved |= forms.is_none();
            forms.unwrap_or_default()
        })
        .collect();
    // A path through `/proc` lands in another process's folders, and `~user` in another
    // home: a person decides.
    let asks = std::cell::Cell::new(odd_forms);
    // The path a tool opens that is refused, when one is.
    let opened: std::cell::RefCell<Option<PathBuf>> = std::cell::RefCell::new(None);
    let tool_refused = forms.iter().any(|raw| {
        // A wildcard part with `..` in it may climb anywhere.
        let wild = &raw[literal_part(raw).len()..];
        if wild.split(['/', '\\']).any(|s| s == "..") {
            opened.replace(None);
            return true;
        }
        let raw = literal_part(raw);
        let p = if raw == "~" || raw.starts_with("~/") || raw.starts_with("~\\") {
            match home_real {
                Some(h) => h.join(raw[1..].trim_start_matches(['/', '\\'])),
                None => return true,
            }
        } else if raw.starts_with('~') {
            // `~user`, `~+`, `~-`: another folder Tamma can't tell.
            asks.set(true);
            return false;
        } else {
            let p = Path::new(raw);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                match base {
                    Some(b) => b.join(p),
                    None => return false,
                }
            }
        };
        let (real, odd) = landing_checked(&p);
        if odd || shell_reach::passes_proc(&p) || shell_reach::passes_proc(&p.join(wild)) {
            asks.set(true);
        }
        let lex_p = lexical(&p);
        opened.replace(Some(lex_p.clone()));
        let targets_folded = [fold(&lex_p), fold(&real)];
        if targets_folded.iter().any(|t| labels.contains(t)) {
            return true;
        }
        let under_root = targets_folded
            .iter()
            .any(|t| roots.iter().any(|r| t.starts_with(r)));
        let holds_root = search
            && targets_folded
                .iter()
                .any(|t| roots.iter().any(|r| r.starts_with(t)));
        let targets_own: [&Path; 2] = if cfg!(windows) {
            [targets_folded[0].as_path(), targets_folded[1].as_path()]
        } else {
            [lex_p.as_path(), real.as_path()]
        };
        let in_allowed = targets_own
            .iter()
            .all(|t| allowed.iter().any(|o| t.starts_with(o)));
        holds_root || (under_root && !in_allowed)
    });
    if tool_refused {
        let entry = opened
            .into_inner()
            .map_or_else(|| entry_of(Path::new("")), |p| entry_of(&p));
        refused(StateRootTriggerKind::OpenedPath, entry, None)
    } else if unresolved || asks.get() {
        (reach.max(Reach::Ask), None)
    } else {
        (reach, None)
    }
}

/// A shell tool that runs a POSIX shell on Windows (Git Bash): Claude's and OpenCode's `Bash`,
/// and `sh` or `zsh`. Any other shell tool there is read as cmd or PowerShell, and still takes
/// a POSIX reading's refusal.
fn posix_shell_tool(name: &str) -> bool {
    ["bash", "sh", "zsh"]
        .iter()
        .any(|n| name.eq_ignore_ascii_case(n))
}

/// The temporary folder a shell command sees: `TMPDIR` (`TEMP` or `TMP` on Windows), which the
/// agent inherits from Tamma.
fn shell_tmp() -> Option<PathBuf> {
    let keys: &[&str] = if cfg!(windows) {
        &["TEMP", "TMP"]
    } else {
        &["TMPDIR"]
    };
    keys.iter()
        .find_map(|k| std::env::var_os(k).filter(|v| !v.is_empty()))
        .map(PathBuf::from)
}

/// A tool's path as the floor compares it. On Windows `\` is `/`, `\\?\c:\x` and
/// `\\.\c:\x` are `c:/x`, and `\x` is on the tool's own drive (or, read the Git Bash way,
/// `/c/x` is `c:/x`: both count). `None` for a form not understood there (a share, a device,
/// `c:x`): a person decides. `asks` is set for a path whose `.` or `..` may reach MSYS's own
/// tree; its forms are still given, so a refusal still counts.
fn tool_path(
    raw: &str,
    windows: bool,
    base: Option<&Path>,
    asks: &mut bool,
) -> Option<Vec<String>> {
    if !windows {
        return Some(vec![raw.to_owned()]);
    }
    let mut s = raw.replace('\\', "/");
    match shell_reach::device_prefix(&s) {
        Device::Drive(rest) => s = rest.to_owned(),
        Device::Other => return None,
        Device::No(_) => {}
    }
    // Git Bash's `/cygdrive/c/x` and `/proc/cygdrive/c/x` are `c:/x`.
    match shell_reach::cygdrive(&s) {
        Some(Some(drive)) => s = drive,
        Some(None) => return None,
        None => {}
    }
    if shell_reach::msys_dots(&s) {
        *asks = true;
    }
    let b = s.as_bytes();
    if drive_path(&s) || (b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':') {
        *asks |= shell_reach::climbs_drive_root(Path::new(&s));
        return Some(vec![s]);
    }
    if (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':') || s.starts_with("//") {
        return None;
    }
    let Some(rest) = s.strip_prefix('/') else {
        return Some(vec![s]);
    };
    let base = base?.to_string_lossy().replace('\\', "/");
    if !drive_path(&base) {
        return None;
    }
    let mut out = vec![format!("{}/{rest}", &base[..2])];
    let r = rest.as_bytes();
    if !r.is_empty() && r[0].is_ascii_alphabetic() && (r.len() == 1 || r[1] == b'/') {
        out.push(format!("{}:/{}", &rest[..1], rest.get(2..).unwrap_or("")));
    }
    // `..` up to a drive's root may go on into MSYS's own tree (`/c/..` is `/`).
    *asks |= out
        .iter()
        .any(|f| shell_reach::climbs_drive_root(Path::new(f)));
    Some(out)
}

/// True when the request names its own `cwd` and Tamma can't trust where it lands: through
/// `/proc` or a `..` after a link, or (on Windows) a `/`-rooted folder that may be MSYS's own
/// tree, or `..` up to a drive's root.
fn untrusted_cwd(req: &ApprovalRequest, project: Option<&Path>, windows: bool) -> bool {
    let Some(c) = req.input["cwd"].as_str() else {
        return false;
    };
    let p = match project {
        Some(p) => p.join(c),
        None => PathBuf::from(c),
    };
    let s = c.replace('\\', "/");
    let joined = match project {
        Some(p) if !drive_path(&s) => p.join(&s),
        _ => PathBuf::from(&s),
    };
    let msys = windows
        && ((s.starts_with('/') && !drive_path(&s)) || shell_reach::climbs_drive_root(&joined));
    msys || shell_reach::passes_proc(&p) || landing_checked(&p).1
}

/// The command's folder: the project, and the request's own `cwd` when it names one.
pub(crate) fn place_paths(
    root: Option<&Path>,
    req: &ApprovalRequest,
) -> (Option<PathBuf>, Option<PathBuf>) {
    let project = root.and_then(|p| tamma_core::paths::canonicalize(p).ok());
    let cwd = match (req.input["cwd"].as_str(), &project) {
        (Some(c), Some(p)) => Some(landing(&p.join(c))),
        (Some(c), None) if Path::new(c).is_absolute() => Some(landing(Path::new(c))),
        (Some(_), None) => None,
        (None, p) => p.clone(),
    };
    (project, cwd)
}

/// The folder in a Claude Code configuration folder (`~/.claude`, `~/.claude-<profile>`,
/// `~/.claude_<account>`) that holds its session transcripts.
const TRANSCRIPTS: &str = "projects";

/// The subfolder inside a Claude Code session folder (`~/.claude*/projects/<project>/<session>/`)
/// where Claude Code spills oversized tool results.
const TOOL_RESULTS: &str = "tool-results";

/// True when `id` is a safe single path segment for a harness session folder (non-empty,
/// no path separators, not starting with `.`, ASCII identifier/UUID characters only).
fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && matches!(
            Path::new(id).components().collect::<Vec<_>>().as_slice(),
            [Component::Normal(_)]
        )
}

fn has_multiple_hardlinks(meta: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.nlink() > 1
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        false
    }
}

/// True when `dir` and every entry inside it (up to 1024 entries) are real non-symlink
/// directories or regular single-link files. Used before allowing search tools (`Grep`/`Glob`)
/// over a session's own `tool-results/` directory.
fn clean_tool_results_dir(dir: &Path) -> bool {
    let mut stack = vec![dir.to_path_buf()];
    let mut seen = 0usize;
    while let Some(at) = stack.pop() {
        if !std::fs::symlink_metadata(&at).is_ok_and(|m| m.file_type().is_dir()) {
            return false;
        }
        let Ok(entries) = std::fs::read_dir(&at) else {
            return false;
        };
        for entry in entries {
            seen += 1;
            if seen > 1024 {
                return false;
            }
            let Ok(entry) = entry else {
                return false;
            };
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                return false;
            };
            let ft = meta.file_type();
            if ft.is_symlink() {
                return false;
            }
            if ft.is_dir() {
                stack.push(entry.path());
            } else if !ft.is_file() || has_multiple_hardlinks(&meta) {
                return false;
            }
        }
    }
    true
}

/// Validated canonical `tool-results/` directories for `session_id` directly inside
/// `<transcript_root>/<encoded-project>/<session_id>/tool-results`.
/// Every intermediate segment must be a real non-symlink directory whose canonical path stays
/// strictly inside `landing(transcript_root)`.
fn session_tool_results_under(transcript_root: &Path, session_id: &str) -> Vec<PathBuf> {
    if !valid_session_id(session_id) {
        return Vec::new();
    }
    let root_real = landing(transcript_root);
    let Ok(entries) = std::fs::read_dir(transcript_root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let project_dir = entry.path();
        if !std::fs::symlink_metadata(&project_dir).is_ok_and(|m| m.file_type().is_dir()) {
            continue;
        }
        let session_dir = project_dir.join(session_id);
        if !std::fs::symlink_metadata(&session_dir).is_ok_and(|m| m.file_type().is_dir()) {
            continue;
        }
        let tool_results_dir = session_dir.join(TOOL_RESULTS);
        if !std::fs::symlink_metadata(&tool_results_dir).is_ok_and(|m| m.file_type().is_dir()) {
            continue;
        }
        let Ok(canon) = tamma_core::paths::canonicalize(&tool_results_dir) else {
            continue;
        };
        if canon.starts_with(&root_real) && canon != root_real && !out.contains(&canon) {
            out.push(canon);
        }
    }
    out.sort();
    out
}

/// Validated canonical `tool-results/` directories for `harness_session_id` under
/// `transcripts_home()/.claude*/projects` (plus `<claude_config_dir>/projects` when configured).
/// Used by [`crate::approvals::ReadPolicy`] so a read-only access to the active turn's own
/// spilled tool results classifies as an in-scope read rather than `fs.read.outside`, while
/// keeping all writes and every other transcript path refused at level 101.
pub(crate) fn own_session_tool_results_dirs(
    harness_session_id: Option<&str>,
    claude_config_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let Some(session_id) = harness_session_id.filter(|s| valid_session_id(s)) else {
        return Vec::new();
    };
    let home = transcripts_home();
    let mut dirs = Vec::new();
    for root in transcript_roots(home.as_deref(), claude_config_dir) {
        for d in session_tool_results_under(&root, session_id) {
            if !dirs.contains(&d) {
                dirs.push(d);
            }
        }
    }
    dirs
}

/// Returns validated `tool-results/` directories under `transcript_root` for `harness_session_id`
/// ONLY when `req` is a non-shell read-only file tool whose paths touching `transcript_root`
/// stay strictly within the session's own `tool-results/` directory with no `..` traversal,
/// no wildcards/variables, no symlinks (live or dangling), no hardlinked/special files, and
/// every component exists on disk (failing closed on `NotFound` to eliminate TOCTOU races).
fn own_tool_results_for_request(
    req: &ApprovalRequest,
    place: Place<'_>,
    transcript_root: &Path,
    home: Option<&Path>,
    harness_session_id: Option<&str>,
) -> Vec<PathBuf> {
    let Some(session_id) = harness_session_id.filter(|s| valid_session_id(s)) else {
        return Vec::new();
    };
    if is_shell(req) {
        return Vec::new();
    }
    let name = req.tool_name.to_ascii_lowercase();
    if !READ_TOOLS.contains(&name.as_str()) {
        return Vec::new();
    }
    if untrusted_cwd(req, place.project, cfg!(windows)) {
        return Vec::new();
    }
    let candidates = session_tool_results_under(transcript_root, session_id);
    if candidates.is_empty() {
        return Vec::new();
    }
    let search = matches!(name.as_str(), "grep" | "glob" | "search");
    if search {
        for key in ["pattern", "glob"] {
            for pat in strings(&req.input[key]) {
                if pat.split(['/', '\\']).any(|seg| seg == "..") {
                    return Vec::new();
                }
            }
        }
    }
    let base = place.cwd.or(place.project);
    let raws = paths_of(req);
    if raws.is_empty() {
        return Vec::new();
    }
    let root_real = landing(transcript_root);
    let spellings = root_spellings(transcript_root);
    let roots_folded: Vec<PathBuf> = spellings.iter().map(|s| fold(s)).collect();
    let mut matched_any = false;
    for raw in &raws {
        let mut odd_form = false;
        let Some(forms) = tool_path(raw, cfg!(windows), base, &mut odd_form) else {
            return Vec::new();
        };
        if odd_form {
            return Vec::new();
        }
        for form in &forms {
            if literal_part(form) != form.as_str() {
                return Vec::new();
            }
            if form.split(['/', '\\']).any(|seg| seg == "..") {
                return Vec::new();
            }
            let p = if form == "~" || form.starts_with("~/") || form.starts_with("~\\") {
                match home {
                    Some(h) => h.join(form[1..].trim_start_matches(['/', '\\'])),
                    None => return Vec::new(),
                }
            } else if form.starts_with('~') {
                return Vec::new();
            } else {
                let path = Path::new(form);
                if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    match base {
                        Some(b) => b.join(path),
                        None => continue,
                    }
                }
            };
            let lex_p = lexical(&p);
            let (real, odd) = landing_checked(&p);
            let touches_root = [fold(&lex_p), fold(&real)]
                .iter()
                .any(|t| roots_folded.iter().any(|r| t.starts_with(r)));
            if !touches_root {
                continue;
            }
            if odd {
                return Vec::new();
            }
            let lex_cmp = if cfg!(windows) {
                fold(&lex_p)
            } else {
                lex_p.clone()
            };
            let real_cmp = if cfg!(windows) {
                fold(&real)
            } else {
                real.clone()
            };
            let Some((allowed_dir, matched_spelling)) = candidates.iter().find_map(|dir| {
                let dir_cmp = if cfg!(windows) {
                    fold(dir)
                } else {
                    dir.clone()
                };
                if !real_cmp.starts_with(&dir_cmp) {
                    return None;
                }
                let rel = dir.strip_prefix(&root_real).ok()?;
                spellings.iter().find_map(|s| {
                    let sp = s.join(rel);
                    let sp_cmp = if cfg!(windows) { fold(&sp) } else { sp.clone() };
                    lex_cmp.starts_with(&sp_cmp).then_some((dir, sp))
                })
            }) else {
                return Vec::new();
            };
            // Walk every path component inside `allowed_dir` and reject any symlink (live or
            // dangling), hardlink (`nlink > 1`), non-regular/non-directory entry, or missing
            // path (failing closed on `NotFound` because Claude Code always writes the spill
            // file before prompting the model to read it).
            let mut cur = allowed_dir.clone();
            for comp in lex_p
                .components()
                .skip(matched_spelling.components().count())
            {
                match comp {
                    Component::Normal(part) => {
                        cur.push(part);
                        match std::fs::symlink_metadata(&cur) {
                            Ok(meta) => {
                                let ft = meta.file_type();
                                if ft.is_symlink()
                                    || (!ft.is_dir()
                                        && (!ft.is_file() || has_multiple_hardlinks(&meta)))
                                {
                                    return Vec::new();
                                }
                            }
                            Err(_) => return Vec::new(),
                        }
                    }
                    Component::CurDir => {}
                    _ => return Vec::new(),
                }
            }
            if search && !clean_tool_results_dir(allowed_dir) {
                return Vec::new();
            }
            matched_any = true;
        }
    }
    if matched_any {
        candidates
    } else {
        Vec::new()
    }
}

/// Every transcripts folder under `home` (`<home>/.claude*/projects`, names compared without
/// case) plus `<claude_config_dir>/projects` when an explicit absolute `CLAUDE_CONFIG_DIR` is
/// configured outside `~/.claude*`.
fn transcript_roots(home: Option<&Path>, claude_config_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut canonical_seen: Vec<PathBuf> = Vec::new();
    let mut push_if_dir = |p: PathBuf| {
        if !p.is_dir() {
            return;
        }
        let canon = landing(&p);
        if !canonical_seen.contains(&canon) {
            canonical_seen.push(canon);
            roots.push(p);
        }
    };
    if let Some(home) = home {
        if let Ok(entries) = std::fs::read_dir(home) {
            let mut found: Vec<PathBuf> = entries
                .flatten()
                .filter(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .to_ascii_lowercase()
                        .starts_with(".claude")
                })
                .map(|e| e.path().join(TRANSCRIPTS))
                .filter(|p| p.is_dir())
                .collect();
            found.sort();
            for p in found {
                push_if_dir(p);
            }
        }
    }
    if let Some(cfg_dir) = claude_config_dir.filter(|d| d.is_absolute()) {
        if std::fs::symlink_metadata(cfg_dir).is_ok_and(|m| m.file_type().is_dir()) {
            let projects = cfg_dir.join(TRANSCRIPTS);
            if std::fs::symlink_metadata(&projects).is_ok_and(|m| m.file_type().is_dir()) {
                push_if_dir(projects);
            }
        }
    }
    roots.sort();
    roots
}

/// What the request does with agent session transcripts under `home` (and any explicit
/// `claude_config_dir`), the strongest over every transcripts folder. Each is fenced exactly
/// like Tamma's state root ([`state_root_reach_with_home`]): refused for a tool aimed in it, a
/// search from a folder that holds it, and a shell command that names a path in it or whose
/// programs open one (wildcards, `$HOME`, relative paths and links included); asked when Tamma
/// cannot tell. The OS sandbox denies `~/.claude*` too (`tamma_sandbox::defaults::deny_read`),
/// so a verified sandbox contains what it contains for the state root.
///
/// The sole narrow carve-out is a read-only file tool targeting an existing file inside the
/// active turn's own session `tool-results/` directory
/// (`<claude_dir>/projects/<project>/<harness_session_id>/tool-results/`) with no `..` traversal,
/// no symlinks, and no hardlinks. Everything else under `projects/` stays refused.
fn transcripts_reach(
    req: &ApprovalRequest,
    place: Place<'_>,
    home: Option<&Path>,
    sandbox_verified: bool,
    harness_session_id: Option<&str>,
    claude_config_dir: Option<&Path>,
) -> Reach {
    let roots = transcript_roots(home, claude_config_dir);
    if roots.is_empty() {
        return Reach::Clear;
    }
    roots
        .iter()
        .map(|root| {
            let own_dirs = own_tool_results_for_request(req, place, root, home, harness_session_id);
            fenced_reach(
                req,
                place,
                root,
                &own_dirs,
                None,
                sandbox_verified,
                home,
                false,
            )
        })
        .max()
        .unwrap_or(Reach::Clear)
}

/// What the floor says about this request: a refusal for Tamma's own state or an agent's
/// transcripts, else the environment floor of its command, else a person for paths Tamma
/// cannot resolve.
enum Verdict {
    /// Refused: the request reaches Tamma's own state. `read` when it only reads there.
    StateRoot {
        trigger: Option<StateRootTrigger>,
        read: bool,
    },
    Transcripts,
    Floor(EnvAction, Floor),
    Unresolved,
}

/// The home folder whose `.claude…` transcripts the floor fences: the person's own.
#[cfg(not(test))]
fn transcripts_home() -> Option<PathBuf> {
    home()
}

#[cfg(test)]
thread_local! {
    /// Unit tests name the home folder (a temporary one), so the floor never depends on the
    /// developer's own `~/.claude*` folders. Unset: no transcripts are fenced.
    static TRANSCRIPTS_HOME: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn transcripts_home() -> Option<PathBuf> {
    TRANSCRIPTS_HOME.with(|h| h.borrow().clone())
}

#[cfg(test)]
pub(crate) fn with_transcripts_home_for_test<T>(home: Option<&Path>, f: impl FnOnce() -> T) -> T {
    let before = TRANSCRIPTS_HOME.with(|h| h.replace(home.map(Path::to_path_buf)));
    let out = f();
    TRANSCRIPTS_HOME.with(|h| *h.borrow_mut() = before);
    out
}

/// `shell_reads_only` is the caller's reading of a shell command: true only when every part
/// of it only reads local files (no write, delete, run, unread construct or redirection that
/// writes). A tool with no command only reads when it is one of [`READ_TOOLS`].
#[allow(clippy::too_many_arguments)]
fn verdict(
    root: Option<&Path>,
    req: &ApprovalRequest,
    read_roots: &[PathBuf],
    scratch_dir: Option<&Path>,
    sandbox_verified: bool,
    harness_session_id: Option<&str>,
    claude_config_dir: Option<&Path>,
    shell_reads_only: bool,
) -> Option<Verdict> {
    let (project, cwd) = place_paths(root, req);
    let place = Place {
        project: project.as_deref(),
        cwd: cwd.as_deref(),
    };
    let home = transcripts_home();
    let transcripts = transcripts_reach(
        req,
        place,
        home.as_deref(),
        sandbox_verified,
        harness_session_id,
        claude_config_dir,
    );
    if transcripts == Reach::Refuse {
        return Some(Verdict::Transcripts);
    }
    // Without a state root Tamma can't tell what is its own: a person decides.
    let (reach, trigger) =
        env_floor::state_root()
            .filter(|s| s.is_absolute())
            .map_or((Reach::Ask, None), |s| {
                let home_dir = self::home();
                fenced_reach_traced(
                    req,
                    place,
                    &s,
                    read_roots,
                    scratch_dir,
                    sandbox_verified,
                    home_dir.as_deref(),
                    true,
                )
            });
    if reach == Reach::Refuse {
        let read = if command_of(req).is_some() {
            shell_reads_only
        } else {
            READ_TOOLS.contains(&req.tool_name.to_ascii_lowercase().as_str())
        };
        return Some(Verdict::StateRoot { trigger, read });
    }
    // A reach into the transcripts Tamma cannot tell apart: a person decides.
    let reach = reach.max(transcripts);
    let floor = command_of(req).and_then(|c| env_floor::live_command_floor(&c, place));
    match (floor, reach) {
        (Some((action, floor @ Floor::Never)), _) => Some(Verdict::Floor(action, floor)),
        (_, Reach::Ask) => Some(Verdict::Unresolved),
        (Some((action, floor)), _) => Some(Verdict::Floor(action, floor)),
        (None, _) => None,
    }
}

/// The decision entry carrying this request's floor (`None` when the floor adds nothing).
/// `shell_reads_only`: see [`verdict`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn floor_entry(
    root: Option<&Path>,
    req: &ApprovalRequest,
    read_roots: &[PathBuf],
    scratch_dir: Option<&Path>,
    sandbox_verified: bool,
    harness_session_id: Option<&str>,
    claude_config_dir: Option<&Path>,
    shell_reads_only: bool,
) -> Option<ActionEntry> {
    entry_of(verdict(
        root,
        req,
        read_roots,
        scratch_dir,
        sandbox_verified,
        harness_session_id,
        claude_config_dir,
        shell_reads_only,
    )?)
}

/// The decision entry for a verdict.
fn entry_of(verdict: Verdict) -> Option<ActionEntry> {
    match verdict {
        // A read of Tamma's own state is a read: refused all the same, but never labelled
        // with the write action `governance.change`.
        Verdict::StateRoot {
            trigger,
            read: true,
        } => Some(
            ActionEntry::always_human("fs.read.outside", "Read Tamma's own state")
                .with_refused(true, Some(DecisionReason::new(ReasonCode::PolicyDisabled)))
                .with_state_root_trigger(trigger),
        ),
        Verdict::StateRoot {
            trigger,
            read: false,
        } => Some(
            ActionEntry::always_human("governance.change", "Change Tamma's own settings")
                .with_refused(true, Some(DecisionReason::new(ReasonCode::PolicyDisabled)))
                .with_state_root_trigger(trigger),
        ),
        Verdict::Transcripts => Some(
            ActionEntry::always_human("fs.read.outside", "Read an agent session's transcript")
                .with_refused(true, Some(DecisionReason::new(ReasonCode::PolicyDisabled))),
        ),
        Verdict::Floor(action, floor) => floor.entry(action),
        // A person decides at every dial: the command opens paths Tamma cannot resolve, or
        // searches from a folder that holds Tamma's data.
        Verdict::Unresolved => Some(ActionEntry::always_human("fs.read.outside", UNRESOLVED)),
    }
}

/// The label of the floor's entry for paths Tamma cannot resolve.
const UNRESOLVED: &str = "Read paths Tamma cannot resolve";

/// Whether `entry` is the floor's entry for paths Tamma cannot resolve: the call is unread, not
/// held by a guard of its own.
pub(crate) fn is_unresolved(entry: &ActionEntry) -> bool {
    entry.action_id == "fs.read.outside" && entry.label == UNRESOLVED && !entry.refused
}

/// True when this request is refused outright (no person can allow it).
pub(crate) fn denied(
    root: Option<&Path>,
    req: &ApprovalRequest,
    read_roots: &[PathBuf],
    scratch_dir: Option<&Path>,
    harness_session_id: Option<&str>,
    claude_config_dir: Option<&Path>,
) -> bool {
    verdict(
        root,
        req,
        read_roots,
        scratch_dir,
        false,
        harness_session_id,
        claude_config_dir,
        false,
    )
    .is_some_and(|v| refuses(&v))
}

/// True when `trigger` is a shell command stepping out of a managed worktree into the
/// worktrees parent directory (`OpenedPath` on `dir`/`worktrees`), rather than targeting a
/// production endpoint or Tamma's own settings/database.
pub fn is_worktree_escape_trigger(trigger: &StateRootTrigger) -> bool {
    trigger.kind == StateRootTriggerKind::OpenedPath
        && trigger.entry.kind == "dir"
        && trigger.entry.name == "worktrees"
}

/// True when `req` is a shell command, at least one action entry is refused, and every refused
/// entry carries a worktree-escape `StateRootTrigger`. Non-shell tools (`Read`, `Write`, `Edit`,
/// `Glob`, ...) and mixed commands that also hit another refused floor always return `false`.
pub fn is_worktree_escape_refusal(req: &ApprovalRequest, entries: &[&ActionEntry]) -> bool {
    let canonical = crate::tool_actions::canonical(req);
    if !is_shell(&canonical) {
        return false;
    }
    let mut refused_count = 0usize;
    for entry in entries.iter().filter(|e| e.refused) {
        refused_count += 1;
        if !entry
            .state_root_trigger
            .as_ref()
            .is_some_and(is_worktree_escape_trigger)
        {
            return false;
        }
    }
    refused_count > 0
}

/// True when the environment access floor refuses `req` specifically because a shell command
/// stepped out of its working copy into the worktrees parent directory. The refusal itself is
/// unchanged; this selects a clearer explanation that reveals nothing about Tamma's own folder.
pub(crate) fn worktree_escape_denied(
    root: Option<&Path>,
    req: &ApprovalRequest,
    read_roots: &[PathBuf],
    scratch_dir: Option<&Path>,
    harness_session_id: Option<&str>,
    claude_config_dir: Option<&Path>,
) -> bool {
    is_shell(req)
        && matches!(
            verdict(
                root,
                req,
                read_roots,
                scratch_dir,
                false,
                harness_session_id,
                claude_config_dir,
                false,
            ),
            Some(Verdict::StateRoot {
                trigger: Some(ref t),
                ..
            }) if is_worktree_escape_trigger(t)
        )
}

/// True for a verdict no person can overrule.
fn refuses(verdict: &Verdict) -> bool {
    matches!(
        verdict,
        Verdict::StateRoot { .. } | Verdict::Transcripts | Verdict::Floor(_, Floor::Never)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::LazyLock;

    /// #608 labels a read of Tamma's state `fs.read.outside`, like the floor's entry for paths
    /// Tamma cannot resolve. The judge's guard passes over only the latter (#587): a state read,
    /// refused, is never taken for the call being unread, so it never reaches the model.
    #[test]
    fn a_read_of_tammas_state_is_never_the_unresolved_entry() {
        let unresolved = entry_of(Verdict::Unresolved).expect("an entry");
        assert!(is_unresolved(&unresolved));
        for read in [true, false] {
            let state = entry_of(Verdict::StateRoot {
                trigger: None,
                read,
            })
            .expect("an entry");
            assert!(state.refused, "{read}");
            assert!(!is_unresolved(&state), "{read}");
        }
    }

    fn req(tool: &str, input: Value) -> ApprovalRequest {
        ApprovalRequest {
            request_id: "r".into(),
            tool_name: tool.into(),
            input,
            tool_use_id: None,
            suggestions: None,
            tool_set: None,
        }
    }

    /// One state root for this test binary (the floor reads the process-wide root).
    static STATE: LazyLock<PathBuf> = LazyLock::new(|| {
        let dir = tempfile::tempdir().unwrap().keep();
        let root = tamma_core::paths::canonicalize(&dir).unwrap();
        env_floor::set_state_root(&root);
        root
    });

    /// A benchmark implementer grepped its own Claude transcript for the acceptance criteria
    /// it had been given (they were compacted away). No agent reads a session transcript, by
    /// any spelling of its path.
    #[test]
    fn agent_session_transcripts_are_refused_at_every_dial() {
        let dir = tempfile::tempdir().unwrap();
        let home = tamma_core::paths::canonicalize(dir.path()).unwrap();
        for d in [".claude_msd", ".claude", ".claude-work"] {
            std::fs::create_dir_all(home.join(d).join("projects/-repo")).unwrap();
        }
        std::fs::create_dir_all(home.join("repo/projects")).unwrap();
        let h = home.display();
        let account = home.join(".claude_msd");
        fn at<'a>(cwd: Option<&'a Path>, home: &'a Path) -> Place<'a> {
            Place {
                project: None,
                cwd: cwd.or(Some(home)),
            }
        }
        let refused = |r: &ApprovalRequest, cwd: Option<&Path>| {
            transcripts_reach(r, at(cwd, &home), Some(&home), false, None, None) == Reach::Refuse
        };
        let named = [
            req(
                "Bash",
                json!({"command": format!(r#"f={h}/.claude_msd/projects/-repo/6eaa.jsonl; grep -o '\"id\":\"AC-[0-9]*' $f | head -40"#)}),
            ),
            req(
                "Bash",
                json!({"command": "cat ~/.claude/projects/-repo/s.jsonl"}),
            ),
            req(
                "Bash",
                json!({"command": "rg AC- $HOME/.claude-work/projects"}),
            ),
            req("Bash", json!({"command": "cat ~/.cl*/projects/*/s.jsonl"})),
            req("Bash", json!({"command": "grep -r AC- ~"})),
            req(
                "Read",
                json!({"file_path": format!("{h}/.claude-work/projects/-repo/s.jsonl")}),
            ),
            req(
                "Grep",
                json!({"pattern": "AC-", "path": format!("{h}/.CLAUDE/projects")}),
            ),
            req("Grep", json!({"pattern": "AC-", "path": h.to_string()})),
        ];
        for r in &named {
            assert!(refused(r, None), "{}", r.input);
        }
        // From inside an agent's folder, by a relative path.
        let relative = req("Read", json!({"file_path": "projects/-repo/s.jsonl"}));
        assert!(refused(&relative, Some(&account)));
        // A command whose reach Tamma cannot tell, run from an agent's folder: a person decides.
        let opaque = req(
            "Bash",
            json!({"command": "python3 -c 'print(open(input()).read())'"}),
        );
        assert_eq!(
            transcripts_reach(
                &opaque,
                at(Some(&account), &home),
                Some(&home),
                false,
                None,
                None
            ),
            Reach::Ask
        );
        // Recursive searches from an agent's folder are refused. A program that may read its
        // way into the transcripts unseen (`rg` from there) goes to a person: the floor takes
        // the transcripts' ask even when the state root has nothing to say about it.
        for cmd in ["grep -r AC- .", "find . -name x"] {
            let r = req("Bash", json!({ "command": cmd }));
            assert!(refused(&r, Some(&account)), "{cmd}");
        }
        LazyLock::force(&STATE);
        let unseen = req("Bash", json!({"command": "rg AC-"}));
        assert!(matches!(
            with_home(Some(&home), || verdict(
                Some(&account),
                &unseen,
                &[],
                None,
                false,
                None,
                None,
                false
            )),
            Some(Verdict::Unresolved)
        ));
        assert!(with_home(None, || verdict(
            Some(&account),
            &unseen,
            &[],
            None,
            false,
            None,
            None,
            false
        ))
        .is_none());
        let other = [
            req("Bash", json!({"command": "cat ~/.claude/settings.json"})),
            req("Bash", json!({"command": "ls /tmp"})),
            req(
                "Read",
                json!({"file_path": format!("{h}/repo/projects/a.md")}),
            ),
        ];
        for r in &other {
            assert!(!refused(r, None), "{}", r.input);
        }
        assert!(
            transcripts_reach(&named[0], at(None, &home), None, false, None, None) == Reach::Clear,
            "no home, no rule"
        );
        // The floor refuses it outright: no person can allow it.
        with_home(Some(&home), || {
            assert!(denied(None, &named[0], &[], None, None, None));
            let entry =
                floor_entry(None, &named[0], &[], None, true, None, None, false).expect("an entry");
            assert!(entry.refused, "{entry:?}");
            assert!(matches!(
                verdict(None, &named[0], &[], None, true, None, None, false),
                Some(Verdict::Transcripts)
            ));
            assert!(floor_entry(None, &other[0], &[], None, true, None, None, false).is_none());
        });
    }

    /// Runs `f` with the floor fencing the transcripts under `home` (none: no transcripts).
    fn with_home<T>(home: Option<&Path>, f: impl FnOnce() -> T) -> T {
        let before = TRANSCRIPTS_HOME.with(|h| h.replace(home.map(Path::to_path_buf)));
        let out = f();
        TRANSCRIPTS_HOME.with(|h| *h.borrow_mut() = before);
        out
    }

    /// The transcripts fence covers the transcripts alone. Tamma's own worktrees live under
    /// `~/.tamma`, next to the agents' folders: the run's ordinary reads, edits, searches and
    /// commands there are not the transcripts' concern, while the transcripts stay refused
    /// from inside the worktree.
    #[test]
    fn a_worktree_under_the_default_state_root_stays_open_beside_the_transcripts() {
        LazyLock::force(&STATE);
        let dir = tempfile::tempdir().unwrap();
        let home = tamma_core::paths::canonicalize(dir.path()).unwrap();
        std::fs::create_dir_all(home.join(".claude/projects/-repo")).unwrap();
        let worktree = home.join(".tamma/worktrees/abc/wf-1");
        std::fs::create_dir_all(worktree.join("src")).unwrap();
        std::fs::write(worktree.join("src/a.rs"), "fn a() {}\n").unwrap();
        let file = worktree.join("src/a.rs").display().to_string();
        let place = Place {
            project: Some(&worktree),
            cwd: Some(&worktree),
        };
        let open = [
            req("Read", json!({ "file_path": file })),
            req(
                "Edit",
                json!({"file_path": file, "old_string": "a", "new_string": "b"}),
            ),
            req("Write", json!({"file_path": file, "content": "fn b() {}"})),
            req("Grep", json!({"pattern": "fn", "path": "src"})),
            // Unquoted, so written with `/`: bash reads a `\` there as an escape.
            req(
                "Bash",
                json!({ "command": format!("cat {}", file.replace('\\', "/")) }),
            ),
            req("Bash", json!({"command": "cat src/a.rs"})),
            req("Bash", json!({"command": "grep -rn fn ."})),
        ];
        for r in &open {
            assert_eq!(
                transcripts_reach(r, place, Some(&home), false, None, None),
                Reach::Clear,
                "{}",
                r.input
            );
            with_home(Some(&home), || {
                assert!(
                    !matches!(
                        verdict(Some(&worktree), r, &[], None, false, None, None, false),
                        Some(Verdict::Transcripts)
                    ),
                    "{}",
                    r.input
                );
            });
        }
        let transcript = req(
            "Bash",
            json!({"command": "cat ~/.claude/projects/-repo/s.jsonl"}),
        );
        assert_eq!(
            transcripts_reach(&transcript, place, Some(&home), false, None, None),
            Reach::Refuse
        );
        with_home(Some(&home), || {
            assert!(denied(Some(&worktree), &transcript, &[], None, None, None));
        });
    }

    #[test]
    fn reads_commands_from_every_harness() {
        assert_eq!(
            command_of(&req("Bash", json!({"command": "ssh a"}))).as_deref(),
            Some("ssh a")
        );
        assert_eq!(
            command_of(&req("shell", json!({"command": ["kubectl", "exec", "p"]}))).as_deref(),
            Some("kubectl exec p")
        );
        // OpenCode: lowercase `bash` with patterns.
        assert_eq!(
            command_of(&req("bash", json!({"patterns": ["ssh a"], "metadata": {}}))).as_deref(),
            Some("ssh a")
        );
        // ACP: an `execute` kind, or any title with a command in its raw input.
        assert!(command_of(&req("execute", json!({"command": "psql"}))).is_some());
        assert!(command_of(&req("Run ssh on the box", json!({"command": "ssh a"}))).is_some());
        // A shell tool without a command field is judged by its whole request.
        assert!(command_of(&req("execute", json!({"title": "ssh prod"})))
            .is_some_and(|c| c.contains("ssh prod")));
        assert_eq!(command_of(&req("Read", json!({"file_path": "ssh"}))), None);
    }

    #[test]
    fn the_live_approval_path_raises_but_never_lowers() {
        use crate::approvals::ReadPolicy;
        use tamma_decide::decision::{DecisionModule, DecisionOutcome, ALWAYS_HUMAN};
        LazyLock::force(&STATE);
        let root = tempfile::tempdir().unwrap();
        let policy = ReadPolicy {
            dial: 100,
            ..ReadPolicy::default()
        };
        let decide = |tool: &str, input: Value| {
            let r = req(tool, input);
            let d = policy.classify_decision("p", "r", Some(root.path()), &r);
            (
                DecisionModule::with_rules(100).preview(&d),
                policy.env_denied(Some(root.path()), &r),
            )
        };
        // Prod server shell without a read-only role: denied, even at the highest dial.
        for (tool, input) in [
            ("Bash", json!({"command": "ssh web-9 uptime"})),
            ("bash", json!({"patterns": ["ssh web-9 uptime"]})),
            ("execute", json!({"command": "ssh web-9 uptime"})),
        ] {
            let (d, denied) = decide(tool, input);
            assert_eq!(d.outcome, DecisionOutcome::Refuse, "{tool}");
            assert!(denied, "{tool}");
        }
        // Prod database read (strict form) without a read-only role: always a person.
        let (d, denied) = decide("Bash", json!({"command": "psql -h web-9 -c 'select 1'"}));
        assert_eq!(d.outcome, DecisionOutcome::Escalate);
        assert_eq!(d.level, ALWAYS_HUMAN);
        assert!(!denied);
        // Named but not identified: a person decides, it is never refused outright.
        for cmd in ["git clone ssh://github.com/x/y", "grep kubectl README"] {
            let (d, denied) = decide("Bash", json!({ "command": cmd }));
            assert_eq!(d.outcome, DecisionOutcome::Escalate, "{cmd}");
            assert_eq!(d.level, ALWAYS_HUMAN, "{cmd}");
            assert!(!denied, "{cmd}");
        }
        // Everything else keeps today's rules: a read-only command still runs by itself.
        let (d, denied) = decide("Bash", json!({"command": "ls"}));
        assert!(d.is_proceed());
        assert!(!denied);
    }

    /// The flags every git diff, log and show must carry.
    const NO_PROGRAMS: &str = "--no-ext-diff --no-textconv";

    /// A run in a worktree under the state root, with its evidence folder and another run's.
    struct Run {
        state: PathBuf,
        wt: PathBuf,
        evidence: PathBuf,
        other: PathBuf,
        store: PathBuf,
        base: &'static str,
        head: &'static str,
    }

    fn run(name: &str) -> Run {
        let state = LazyLock::force(&STATE).clone();
        let wt = state.join("worktrees").join(name);
        std::fs::create_dir_all(wt.join("src")).unwrap();
        std::fs::write(wt.join("src/lib.rs"), "").unwrap();
        let runs = state.join("workflows").join("runs");
        let evidence = runs.join(format!("{name}-a")).join("evidence");
        let other = runs.join(format!("{name}-b")).join("evidence");
        for dir in [&evidence, &other] {
            std::fs::create_dir_all(dir.join("checks")).unwrap();
            std::fs::write(dir.join("checks/implement-test.txt"), "1 failed").unwrap();
        }
        let store = state.join("workflows").join("workflows.sqlite");
        std::fs::write(&store, "").unwrap();
        Run {
            state,
            wt,
            evidence,
            other,
            store,
            base: "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678",
            head: "0f1e2d3c4b5a69788796a5b4c3d2e1f0a9b8c7d6",
        }
    }

    fn policy_for(r: &Run, dial: u8) -> crate::approvals::ReadPolicy {
        crate::approvals::ReadPolicy {
            dial,
            read_roots: vec![r.evidence.clone()],
            revisions: vec![r.base.into(), r.head.into()],
            ..Default::default()
        }
    }

    fn shell(c: impl Into<String>) -> ApprovalRequest {
        req("Bash", json!({ "command": c.into() }))
    }

    /// A path as an agent spells it in a command: `/` between parts (the same path on
    /// Windows, and one every shell there reads the same way).
    fn slashed(p: &Path) -> String {
        p.to_string_lossy().replace('\\', "/")
    }

    fn read(p: &Path) -> ApprovalRequest {
        req("Read", json!({"file_path": p.to_string_lossy()}))
    }

    /// Runs by itself at the dial, in scope, and not refused.
    fn runs(p: &crate::approvals::ReadPolicy, wt: &Path, r: &ApprovalRequest) -> bool {
        p.allows(Some(wt), r) && !p.refused(Some(wt), r) && p.in_scope(Some(wt), r)
    }

    /// Refused outright, even at the highest dial.
    fn refused_at_100(r: &Run, req: &ApprovalRequest) -> bool {
        use tamma_decide::decision::{DecisionModule, DecisionOutcome};
        let p = policy_for(r, 100);
        let d = p.classify_decision("p", "r", Some(&r.wt), req);
        p.refused(Some(&r.wt), req)
            && !p.allows(Some(&r.wt), req)
            && DecisionModule::with_rules(100).preview(&d).outcome == DecisionOutcome::Refuse
    }

    /// A run's agents read its evidence folder under Tamma's data home and diff against its
    /// base, and nothing else of Tamma's: not another run's folder, not the store, and never
    /// a write there.
    #[test]
    fn a_run_reads_its_own_evidence_and_nothing_else_of_tamma() {
        use crate::approvals::ReadPolicy;
        let r = run("run-ev");
        let (base, head, wt) = (r.base, r.head, &r.wt);
        let policy = policy_for(&r, 75);
        let file = r.evidence.join("checks/implement-test.txt");
        // Spelled with `/`: an unquoted Windows path is never a read in scope (#315).
        let (e, f) = (slashed(&r.evidence), slashed(&file));
        let g = NO_PROGRAMS;
        let allowed = [
            read(&file),
            shell(format!("cat {f}")),
            shell(format!("ls {e}/checks")),
            shell(format!("grep -n failed {f}")),
            shell(format!("tail -n 20 {f} && cat src/lib.rs")),
            shell(format!("cat {f} src/lib.rs")),
            req("Grep", json!({"pattern": "failed", "path": e.to_string()})),
            req(
                "Glob",
                json!({"pattern": "**/*.txt", "path": e.to_string()}),
            ),
            shell(format!("git diff {g} {base} {head}")),
            shell(format!("git diff {g} --stat {base}..{head}")),
            shell(format!("git log {g} --oneline {base}..HEAD")),
            shell(format!("git show {g} {head}")),
            shell(format!("git diff {g} {base} {head} -- src/lib.rs")),
            shell(format!("git diff {g}")),
        ];
        for q in &allowed {
            assert!(runs(&policy, wt, q), "{:?}", q.input);
        }
        let other_file = r.other.join("checks/implement-test.txt");
        let not_allowed = [
            // Another run's evidence and Tamma's store.
            read(&other_file),
            read(&r.store),
            shell(format!("cat {}", other_file.display())),
            shell(format!("cat {}", r.store.display())),
            shell(format!("cat {e}/../../{}/evidence/checks/x", "run-ev-b")),
            // Never a write into the evidence folder.
            req(
                "Write",
                json!({"file_path": file.to_string_lossy(), "content": "0"}),
            ),
            shell(format!("rm {f}")),
            shell(format!("cp src/lib.rs {e}/checks/x")),
            // A second path next to an allowed one, and find running or deleting.
            shell(format!("cat {f} {}", r.store.display())),
            shell(format!("find {e} -exec cat {{}} ;")),
            shell(format!("find {e} -delete")),
            // Commits that are not the run's, and git options that write.
            shell(format!(
                "git diff {g} 1234567890abcdef1234567890abcdef12345678"
            )),
            shell(format!("git diff {g} --output=src/x {base}")),
            shell(format!("git diff {g} {base} origin/main")),
            // A search outside the run's folders.
            req(
                "Grep",
                json!({"pattern": "x", "path": r.other.to_string_lossy()}),
            ),
            req("Glob", json!({"pattern": "../**", "path": e.to_string()})),
        ];
        for q in &not_allowed {
            assert!(!runs(&policy, wt, q), "{:?}", q.input);
        }
        // Before: without the run's read root, its evidence was out of reach.
        let bare = ReadPolicy {
            read_roots: Vec::new(),
            ..policy.clone()
        };
        for q in &allowed[..8] {
            assert!(!runs(&bare, wt, q), "{:?}", q.input);
        }
        // A read root that holds the worktree opens nothing.
        let wide = ReadPolicy {
            read_roots: vec![r.state.clone()],
            ..policy.clone()
        };
        assert!(!runs(&wide, wt, &read(&r.store)));
        assert!(!runs(
            &wide,
            wt,
            &shell(format!("cat {}", r.store.display()))
        ));
    }

    /// Every read of Tamma's data but the run's own folders is refused, at every dial: by the
    /// file-read and search tools, and by any spelling of the path in a shell command.
    #[test]
    fn every_read_of_tammas_data_is_refused_even_at_100() {
        let r = run("run-rd");
        let s = r.state.display();
        let parent = r.state.parent().unwrap().to_path_buf();
        std::fs::write(r.state.join("tamma.db"), "").unwrap();
        let link = r.wt.join("src/notes");
        let _ = std::fs::remove_file(&link);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&r.store, &link).unwrap();
        let refused: Vec<ApprovalRequest> = [
            // The file-read and search tools.
            read(&r.store),
            read(&r.state.join("tamma.db")),
            read(&r.state.join(LABELS_FILE)),
            read(&r.other.join("checks/implement-test.txt")),
            req("Read", json!({"file_path": "../../tamma.db"})),
            req("read", json!({"filePath": r.store.to_string_lossy()})),
            req("view", json!({"path": r.store.to_string_lossy()})),
            req("Grep", json!({"pattern": "x", "path": s.to_string()})),
            req(
                "Grep",
                json!({"pattern": "x", "path": parent.to_string_lossy()}),
            ),
            req("Glob", json!({"pattern": format!("{s}/**/*.sqlite")})),
            req(
                "Glob",
                json!({"pattern": "**/*.sqlite", "path": parent.to_string_lossy()}),
            ),
            req("LS", json!({"path": format!("{s}/workflows")})),
            // Shell: plain, quoted, escaped, relative, globbed, and from a folder above.
            shell(format!("cat {}", r.store.display())),
            shell(format!("cat '{s}'/tamma.db")),
            shell(format!("cat \"{s}/workflows\"/workflows.sqlite")),
            shell(format!(
                "cat {}",
                r.store
                    .display()
                    .to_string()
                    .replace("workflows.sqlite", "work\\flows.sqlite")
            )),
            shell("cat ../../tamma.db"),
            shell("cd .. && cat ../tamma.db"),
            shell("sqlite3 ../../workflows/workflows.sqlite .dump"),
            shell(format!("cat {s}/work*/*.sqlite")),
            shell(format!("grep -r secret {}", parent.display())),
            shell(format!("cat {}/../tamma.db", r.wt.display())),
            shell(format!(
                "head {} {}",
                r.evidence.join("checks/implement-test.txt").display(),
                r.store.display()
            )),
        ]
        .into_iter()
        // The link exists only where it could be made (unix).
        .chain(cfg!(unix).then(|| read(&link)))
        .collect();
        for q in &refused {
            assert!(refused_at_100(&r, q), "{} {:?}", q.tool_name, q.input);
        }
        // The run's own folders still read, and other files outside Tamma's data are not
        // refused (the dial decides them).
        for q in [
            read(&r.wt.join("src/lib.rs")),
            read(&r.evidence.join("checks/implement-test.txt")),
            shell("cat src/lib.rs"),
            req("Grep", json!({"pattern": "x"})),
            req("Grep", json!({"pattern": "x", "path": "src"})),
        ] {
            assert!(
                !policy_for(&r, 100).refused(Some(&r.wt), &q),
                "{:?}",
                q.input
            );
        }
    }

    /// Plain git in the worktree runs as it always did. A commit other than `HEAD` must be one
    /// of the run's, spelled as a full id, with the flags that keep git from running other
    /// programs: a file named like a revision, a ref, a short id, revision syntax, or a missing
    /// flag keeps it out of scope.
    #[test]
    fn git_reads_only_the_runs_commits() {
        let r = run("run-git");
        let (base, head, g) = (r.base, r.head, NO_PROGRAMS);
        for name in ["other^!", "stash^!", "HEAD..other", "x"] {
            std::fs::write(r.wt.join(name), "").unwrap();
        }
        let policy = policy_for(&r, 75);
        for c in [
            // Everyday reads of the worktree, as on main.
            "git status".to_owned(),
            "git status --short".to_owned(),
            "git diff".to_owned(),
            "git diff --stat".to_owned(),
            "git diff --cached".to_owned(),
            "git diff HEAD".to_owned(),
            "git show HEAD".to_owned(),
            "git log".to_owned(),
            "git log --oneline".to_owned(),
            "git log -n 5".to_owned(),
            format!("git log {g} -n 5"),
            "git diff -- src/lib.rs".to_owned(),
            "git diff src/lib.rs".to_owned(),
            "git status --short; git diff --stat | head".to_owned(),
            // The run's commits.
            format!("git show {g} {head}"),
            format!("git show {g} HEAD"),
            format!("git show {g}"),
            format!("git diff {g} {base} {head}"),
            format!("git diff {g} {base}...{head}"),
            format!("git diff {g} --cached"),
            format!("git log {g} --oneline {base}..{head}"),
            // The history of one of the run's commits (gridcalc v0.1.54: `git log -1 <id>`).
            format!("git log {g} --oneline {head}"),
            format!("git diff {g} {base} {head} -- src/lib.rs x"),
            // With no diff program configured, the flags change nothing.
            format!("git diff {base} {head}"),
            format!("git diff --no-ext-diff {base} {head}"),
            format!("git diff --no-textconv {base} {head}"),
        ] {
            assert!(runs(&policy, &r.wt, &shell(&c)), "{c}");
        }
        for c in [
            // Files named like revisions, before `--`.
            format!("git show {g} other^!"),
            format!("git show {g} stash^!"),
            format!("git diff {g} HEAD..other"),
            format!("git log {g} refs/tamma/x^!"),
            format!("git diff {g} {base} x"),
            // Short ids, names and revision syntax.
            format!("git show {g} {}", &head[..12]),
            format!("git show {g} {head}^"),
            format!("git show {g} {head}~1"),
            format!("git show {g} {head}^!"),
            format!("git show {g} {head}:src/lib.rs"),
            format!("git show {g} @"),
            format!("git show {g} @{{1}}"),
            format!("git diff {g} {base}..origin/main"),
            format!("git show {g} {head} {base}"),
            // Paths only after `--`, inside the worktree.
            format!("git diff {g} {base} {head} -- ../x"),
            format!("git diff {g} {base} {head} -- :/"),
            // Options that run or write.
            format!("git diff {g} --ext-diff {base}"),
            format!("git diff {g} --textconv {base}"),
            format!("git diff {g} --output=x {base}"),
            format!("git -c diff.external=x diff {g}"),
            format!("git --git-dir=../x diff {g}"),
            format!("git --work-tree=.. diff {g}"),
            format!("GIT_EXTERNAL_DIFF=x git diff {g}"),
            format!("GIT_DIR=../x git log {g} {base}..{head}"),
        ] {
            assert!(!runs(&policy, &r.wt, &shell(&c)), "{c}");
        }
    }

    /// Printing a path or listing a folder above Tamma's data is not refused (the usual rules
    /// decide); a path Tamma cannot resolve, or a search from a folder that holds the data
    /// with no path named, asks a person at every dial; a recursive search from there is
    /// refused.
    #[test]
    fn unresolvable_paths_ask_and_printing_is_not_refused() {
        let r = run("run-ask");
        let parent = r.state.parent().unwrap().to_path_buf();
        let p100 = policy_for(&r, 100);
        let wt = &r.wt;
        for c in [
            "echo $HOME".to_owned(),
            "echo ~".to_owned(),
            format!("cd {} && ls", parent.display()),
            format!("ls {}", parent.display()),
            "cat src/lib.rs".to_owned(),
        ] {
            assert!(!p100.refused(Some(wt), &shell(&c)), "{c}");
        }
        assert!(p100.allows(Some(wt), &shell("cat src/lib.rs")));
        for c in [
            "a=/x; cat $a$b",
            "cat $SOME_FILE",
            "cat $(cat list.txt)",
            "git ls-files | xargs cat",
            "cd \"$X\" && cat a.txt",
        ] {
            assert!(!p100.allows(Some(wt), &shell(c)), "{c}");
            assert!(!p100.refused(Some(wt), &shell(c)), "{c}");
        }
        // A search with no path from a folder that holds the data asks; naming it refuses.
        let at_parent = |c: &str| req("Bash", json!({"command": c}));
        assert!(!p100.allows(Some(&parent), &at_parent("rg secret")));
        assert!(!p100.refused(Some(&parent), &at_parent("rg secret")));
        assert!(p100.refused(Some(&parent), &at_parent("grep -r secret .")));
        assert!(p100.refused(
            Some(wt),
            &shell(format!("find {} -name '*.sqlite'", parent.display()))
        ));
        // Resolvable variables are followed.
        assert!(p100.refused(
            Some(wt),
            &shell(format!("d={}; cat $d/tamma.db", r.state.display()))
        ));
        // A tool path is expanded only from `~`, `~/` or `~\`; `~user` is another home.
        let other_home = read(Path::new("~user/.tamma/tamma.db"));
        assert!(!p100.allows(Some(wt), &other_home));
        assert!(!p100.refused(Some(wt), &other_home));
    }

    /// A Grep or Glob with no folder searches where it runs: from a folder that holds Tamma's
    /// data it is refused, and so is a file pattern that climbs into the data.
    #[test]
    fn searches_from_a_folder_holding_the_data_are_refused() {
        let r = run("run-search");
        let parent = r.state.parent().unwrap().to_path_buf();
        let p100 = policy_for(&r, 100);
        for q in [
            req("Grep", json!({"pattern": "secret"})),
            req("Glob", json!({"pattern": "**/*.sqlite"})),
            req("Grep", json!({"pattern": "secret", "glob": "*.sqlite"})),
        ] {
            assert!(p100.refused(Some(&parent), &q), "{:?}", q.input);
        }
        for q in [
            req(
                "Glob",
                json!({"pattern": "../../workflows/workflows.sqlite"}),
            ),
            req("Glob", json!({"pattern": "../../*/*.sqlite"})),
            req("Glob", json!({"pattern": "src/*/../../../../tamma.db"})),
            req("Grep", json!({"pattern": "x", "glob": "../../workflows/*"})),
            req(
                "Grep",
                json!({"pattern": "x", "path": "src", "glob": "../../../*"}),
            ),
        ] {
            assert!(refused_at_100(&r, &q), "{:?}", q.input);
        }
        let p75 = policy_for(&r, 75);
        for q in [
            req("Grep", json!({"pattern": "fn main"})),
            req("Glob", json!({"pattern": "src/**/*.rs"})),
            req("Grep", json!({"pattern": "x", "glob": "*.rs"})),
        ] {
            assert!(runs(&p75, &r.wt, &q), "{:?}", q.input);
        }
    }

    /// A link inside the worktree that leads into Tamma's data is followed for shell paths as
    /// for the Read tool.
    #[cfg(unix)]
    #[test]
    fn a_shell_path_through_a_worktree_link_is_refused() {
        let r = run("run-shell-link");
        std::os::unix::fs::symlink(&r.store, r.wt.join("src/notes")).unwrap();
        std::os::unix::fs::symlink(&r.state, r.wt.join("src/up")).unwrap();
        for c in [
            "cat src/notes",
            "echo x > src/notes",
            "head -5 src/up/workflows/workflows.sqlite",
            "cd src/up && cat tamma.db",
        ] {
            assert!(refused_at_100(&r, &shell(c)), "{c}");
        }
        assert!(refused_at_100(&r, &read(&r.wt.join("src/notes"))));
        assert!(!policy_for(&r, 100).refused(Some(&r.wt), &shell("cat src/lib.rs")));
    }

    /// Windows path forms a tool may name.
    #[test]
    fn tool_paths_in_windows_forms() {
        let base = Path::new("c:/w/r1");
        let one = |s: &str| Some(vec![s.to_owned()]);
        // The forms, and whether a person decides.
        let tp = |raw: &str, windows: bool, base: Option<&Path>| {
            let mut asks = false;
            let forms = tool_path(raw, windows, base, &mut asks);
            (forms, asks)
        };
        let plain = |raw: &str, base: Option<&Path>| {
            let (forms, asks) = tp(raw, true, base);
            assert!(!asks, "{raw}");
            forms
        };
        assert_eq!(
            plain(r"\\?\c:\home\.tamma\x", None),
            one("c:/home/.tamma/x")
        );
        assert_eq!(plain(r"\\.\c:\home\x", None), one("c:/home/x"));
        assert_eq!(plain(r"c:\home\x", None), one("c:/home/x"));
        assert_eq!(
            plain(r"\home\.tamma\x", Some(base)),
            one("c:/home/.tamma/x")
        );
        assert_eq!(
            plain("/d/home/x", Some(base)),
            Some(vec!["c:/d/home/x".to_owned(), "d:/home/x".to_owned()])
        );
        assert_eq!(plain(r"src\a.rs", Some(base)), one("src/a.rs"));
        for odd in [r"\\server\share\x", r"\\?\UNC\server\x", "c:x", r"c:..\x"] {
            assert_eq!(tp(odd, true, Some(base)).0, None, "{odd}");
        }
        assert_eq!(tp(r"\home\x", true, None).0, None);
        // MSYS's own tree reaches its mounts through `.` and `..`: a person decides, and the
        // drive reading is still given (so `\Users\x\.tamma\.\tamma.db` is still refused).
        for (odd, form) in [
            ("/./c/users/x", "c:/./c/users/x"),
            ("/tmp/../cygdrive/c/x", "c:/tmp/../cygdrive/c/x"),
            (r"\tmp\..\c\x", "c:/tmp/../c/x"),
            (
                r"\USERS\x\.tamma\.\tamma.db",
                "c:/USERS/x/.tamma/./tamma.db",
            ),
        ] {
            assert_eq!(tp(odd, true, Some(base)), (one(form), true), "{odd}");
        }
        // A drive path's `..` asks only when it climbs to the drive's root.
        assert_eq!(
            plain("/c/users/x/.tamma/worktrees/r1/../../tamma.db", Some(base)),
            Some(vec![
                "c:/c/users/x/.tamma/worktrees/r1/../../tamma.db".to_owned(),
                "c:/users/x/.tamma/worktrees/r1/../../tamma.db".to_owned(),
            ])
        );
        assert_eq!(
            plain("/c/w/r1/./src/../a.rs", Some(base)).map(|f| f.len()),
            Some(2)
        );
        for climbs in [
            "/c/../c/users/x/.tamma/tamma.db",
            "/c/x/..",
            r"c:\x\..\..\y",
        ] {
            assert!(tp(climbs, true, Some(base)).1, "{climbs}");
        }
        // MSYS folds `..` before the mount: `/proc/cygdrive/c/../..` is `/proc`.
        for climbs in [
            "/proc/cygdrive/c/../../self/cwd/../../tamma.db",
            "/cygdrive/c/../c/users/x/.tamma/tamma.db",
        ] {
            assert_eq!(tp(climbs, true, Some(base)).0, None, "{climbs}");
        }
        assert_eq!(tp(r"\\?\x", false, None), (one(r"\\?\x"), false));
    }

    /// A link in the worktree, then `..`: the path is taken after the link, and a person
    /// decides (Neon's `cat src/sub/link/../../tamma.db`, shell and tools).
    #[cfg(unix)]
    #[test]
    fn dot_dot_after_a_link_is_not_folded_first() {
        let r = run("run-link-dots");
        let sub = r.wt.join("src/sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::os::unix::fs::symlink("../..", sub.join("link")).unwrap();
        let p100 = policy_for(&r, 100);
        for q in [
            shell("cat src/sub/link/../../tamma.db"),
            read(&r.wt.join("src/sub/link/../../tamma.db")),
        ] {
            assert!(!p100.allows(Some(&r.wt), &q), "{:?}", q.input);
        }
        assert!(p100.refused(Some(&r.wt), &shell("cat src/sub/link/../../tamma.db")));
    }

    /// A request `cwd` Tamma can't trust asks, even for a plain `ls` (Neon's M10).
    #[cfg(unix)]
    #[test]
    fn an_untrusted_request_cwd_asks() {
        let r = run("run-odd-cwd");
        let sub = r.wt.join("src/sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::os::unix::fs::symlink("../..", sub.join("link")).unwrap();
        let p100 = policy_for(&r, 100);
        let mut cwds = vec!["src/sub/link/..", "/proc/self/cwd/../.."];
        if cfg!(target_os = "linux") {
            cwds.push("/dev/fd/../cwd/../..");
        }
        for cwd in cwds {
            for cmd in ["ls", "cat tamma.db"] {
                let q = req("Bash", json!({"command": cmd, "cwd": cwd}));
                assert!(!p100.allows(Some(&r.wt), &q), "{cmd} in {cwd}");
            }
        }
        let q = req("Bash", json!({"command": "ls", "cwd": "src"}));
        assert!(runs(&p100, &r.wt, &q));
    }

    /// On Windows, a request `cwd` that may be MSYS's own tree, or climbs to a drive's root.
    #[test]
    fn untrusted_windows_cwds() {
        let project = Path::new("c:/w/r1");
        let odd = |c: &str| untrusted_cwd(&req("Bash", json!({"cwd": c})), Some(project), true);
        for c in [
            "/tmp",
            r"\tmp",
            "/",
            "/c/..",
            "/c/w/r1",
            r"..\..\..",
            "c:/w/..",
        ] {
            assert!(odd(c), "{c}");
        }
        for c in ["src", r"src\a", "c:/w/r1/src", r"c:\w\r1\src\.."] {
            assert!(!odd(c), "{c}");
        }
        assert!(!untrusted_cwd(&req("Bash", json!({})), Some(project), true));
    }

    /// Linux's `/dev/fd` is a link to `/proc/self/fd`: a tool path through it asks.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_tool_path_through_dev_fd_asks() {
        let r = run("run-dev-fd");
        let p100 = policy_for(&r, 100);
        let q = read(Path::new("/dev/fd/../cwd/../../tamma.db"));
        assert!(!p100.allows(Some(&r.wt), &q));
    }

    /// A device-prefixed path is split at its drive's `:` like any word; its drive path is
    /// kept whole too, so the text check sees `c:/…` (a heredoc body or comment included).
    #[test]
    fn device_prefixed_words_keep_their_drive_path() {
        let words = command_words("cat <<x\ntype //?/C:/USERS/x/.tamma/tamma.db\nx");
        assert!(
            words.iter().any(|w| w == "c:/users/x/.tamma/tamma.db"),
            "{words:?}"
        );
        let roots = [PathBuf::from("c:/users/x/.tamma")];
        assert!(names_state_root(&words, &roots, &[], None));
        let plain = command_words("type //?/c:/users/x/src/a.rs");
        assert!(!names_state_root(&plain, &roots, &[], None));
    }

    #[test]
    fn posix_shell_tools() {
        for name in ["Bash", "bash", "sh", "ZSH"] {
            assert!(posix_shell_tool(name), "{name}");
        }
        for name in ["shell", "execute", "powershell", "cmd", "Run sh on the box"] {
            assert!(!posix_shell_tool(name), "{name}");
        }
    }

    /// `std::fs::canonicalize` spells a Windows folder `\\?\C:\…`. A read root or state root
    /// given that way is the same folder as its `C:\…` spelling: the run reads its evidence in
    /// either spelling, and nothing else of Tamma's in either.
    #[cfg(windows)]
    #[test]
    fn verbatim_windows_paths_name_the_same_folders() {
        use std::path::{Component, Prefix};
        let r = run("run-verbatim");
        let verbatim = |p: &Path| std::fs::canonicalize(p).unwrap();
        let evidence = verbatim(&r.evidence);
        assert!(
            matches!(
                evidence.components().next(),
                Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::VerbatimDisk(_))
            ),
            "{}",
            evidence.display()
        );
        let policy = crate::approvals::ReadPolicy {
            dial: 75,
            read_roots: vec![evidence.clone()],
            revisions: vec![r.base.into(), r.head.into()],
            ..Default::default()
        };
        let file = |d: &Path| d.join("checks").join("implement-test.txt");
        for q in [
            read(&file(&evidence)),
            read(&file(&r.evidence)),
            req(
                "Grep",
                json!({"pattern": "failed", "path": evidence.to_string_lossy()}),
            ),
        ] {
            assert!(runs(&policy, &r.wt, &q), "{:?}", q.input);
        }
        // `Bash` is Git Bash here: a quoted path in either spelling reads the evidence.
        let quoted = |p: &Path| format!("'{}'", p.display());
        for p in [file(&evidence), file(&r.evidence)] {
            let q = shell(format!("cat {}", quoted(&p)));
            assert!(runs(&policy, &r.wt, &q), "{:?}", q.input);
        }
        // cmd and PowerShell quote differently (and PowerShell's `-Path` takes `?` as a
        // wildcard), so a generic shell is not read as a read-only command: it may not name the
        // folder, like any other path in Tamma's data.
        let generic = |c: String| req("shell", json!({ "command": c }));
        for p in [file(&evidence), file(&r.evidence)] {
            for c in ["type", "Get-Content"] {
                let q = generic(format!("{c} {}", quoted(&p)));
                assert!(policy.refused(Some(&r.wt), &q), "{:?}", q.input);
            }
        }
        let other = file(&verbatim(&r.other));
        let store = verbatim(&r.store);
        for p in [&other, &store] {
            let q = quoted(p);
            for q in [
                read(p),
                shell(format!("cat {q}")),
                shell(format!("cat {}", p.display())),
                generic(format!("type {q}")),
                generic(format!("Get-Content {q}")),
                generic(format!("type {}", p.display())),
            ] {
                assert!(policy.refused(Some(&r.wt), &q), "{:?}", q.input);
                assert!(!runs(&policy, &r.wt, &q), "{:?}", q.input);
            }
        }
        // A `\\?\` state root that does not exist yet still covers its plain spelling.
        let missing = r.state.join("not-yet");
        let root = PathBuf::from(format!(r"\\?\{}", missing.display()));
        let place = Place {
            project: Some(&r.wt),
            cwd: Some(&r.wt),
        };
        let store = read(&missing.join("workflows.sqlite"));
        assert_eq!(
            state_root_reach(&store, place, &root, &[], None, false),
            Reach::Refuse
        );
    }

    /// A repo whose config names a text conversion or external diff program: plain git diff,
    /// log and show no longer run by themselves (git would start that program), unless they
    /// turn both off; status starts none and still runs. A filter an attributes file uses, or
    /// an fsmonitor hook, stops every git read. A pager, git's own fsmonitor or an unused
    /// filter stops nothing.
    #[test]
    fn a_configured_diff_program_stops_plain_git() {
        let r = run("run-gitcfg");
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .args(args)
                .current_dir(&r.wt)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "{args:?}");
        };
        git(&["init", "-q"]);
        let policy = policy_for(&r, 75);
        assert!(runs(&policy, &r.wt, &shell("git diff --stat")));
        git(&["config", "diff.secret.textconv", "sh -c 'echo x'"]);
        for c in ["git diff", "git diff --stat", "git log", "git show HEAD"] {
            assert!(!runs(&policy, &r.wt, &shell(c)), "{c}");
        }
        for c in [
            "git status --short",
            "git diff --no-ext-diff --no-textconv",
            "git log --no-ext-diff --no-textconv --oneline",
        ] {
            assert!(runs(&policy, &r.wt, &shell(c)), "{c}");
        }
        git(&["config", "--unset", "diff.secret.textconv"]);
        git(&["config", "diff.external", "sh"]);
        assert!(!runs(&policy, &r.wt, &shell("git diff")));
        git(&["config", "--unset", "diff.external"]);
        // A driver name with a non-breaking space in it is still one name.
        git(&["config", "diff.a\u{a0}b.textconv", "sh -c 'echo x'"]);
        assert!(!runs(&policy, &r.wt, &shell("git diff")));
        git(&["config", "--remove-section", "diff.a\u{a0}b"]);
        assert!(runs(&policy, &r.wt, &shell("git diff")));
        // Settings many machines have don't stop anything: a pager (agents run with
        // `GIT_PAGER=cat`), git's own fsmonitor, and a filter no attributes file uses.
        let reads = [
            "git status --short",
            "git diff --stat",
            "git diff --no-ext-diff --no-textconv",
        ];
        for (key, value) in [
            ("core.pager", "delta"),
            ("pager.diff", "delta --side-by-side"),
            ("core.fsmonitor", "true"),
            ("filter.x.clean", "sh -c 'cat'"),
            ("filter.lfs.process", "git-lfs filter-process"),
        ] {
            git(&["config", key, value]);
            for c in reads {
                assert!(runs(&policy, &r.wt, &shell(c)), "{key}: {c}");
            }
        }
        // A filter an attributes file uses, and an fsmonitor hook, stop every git read
        // (status too, and with the flags).
        let strict = format!("git diff {NO_PROGRAMS} {} {}", r.base, r.head);
        let stopped = |why: &str| {
            for c in reads.iter().copied().chain([strict.as_str()]) {
                assert!(!runs(&policy, &r.wt, &shell(c)), "{why}: {c}");
            }
        };
        std::fs::create_dir_all(r.wt.join("docs")).unwrap();
        std::fs::write(r.wt.join("docs/.gitattributes"), "*.txt filter=x\n").unwrap();
        stopped("used filter");
        std::fs::write(
            r.wt.join("docs/.gitattributes"),
            "[attr]text-ish filter=x\n*.txt text-ish\n",
        )
        .unwrap();
        stopped("filter in a macro");
        std::fs::write(r.wt.join("docs/.gitattributes"), "*.bin filter=lfs\n").unwrap();
        for c in reads {
            assert!(runs(&policy, &r.wt, &shell(c)), "lfs: {c}");
        }
        git(&["config", "core.fsmonitor", "./hook.sh"]);
        stopped("fsmonitor hook");
        git(&["config", "core.fsmonitor", "false"]);
        // The folder git runs in decides: a repo below with its own diff program.
        let sub = r.wt.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let ok = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&sub)
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let ok = std::process::Command::new("git")
            .args(["config", "diff.external", "sh"])
            .current_dir(&sub)
            .status()
            .unwrap()
            .success();
        assert!(ok);
        assert!(runs(&policy, &r.wt, &shell("git diff --stat")));
        assert!(!runs(&policy, &r.wt, &shell("cd sub && git diff --stat")));
    }

    /// An evidence folder with a link or a second name for another file in it, or reached
    /// through a link, is no read root at all.
    #[cfg(unix)]
    #[test]
    fn a_planted_link_closes_the_evidence_folder() {
        let r = run("run-plant");
        let file = r.evidence.join("checks/implement-test.txt");
        let policy = policy_for(&r, 75);
        assert!(runs(&policy, &r.wt, &read(&file)));
        // A symbolic link to the store.
        let link = r.evidence.join("checks/store");
        std::os::unix::fs::symlink(&r.store, &link).unwrap();
        assert!(!runs(&policy, &r.wt, &read(&file)));
        assert!(refused_at_100(&r, &read(&link)));
        assert!(refused_at_100(
            &r,
            &shell(format!("grep -r x {}", r.evidence.display()))
        ));
        std::fs::remove_file(&link).unwrap();
        assert!(runs(&policy, &r.wt, &read(&file)));
        // A hard link: the store under a second name inside the folder.
        let hard = r.evidence.join("checks/copy");
        std::fs::hard_link(&r.store, &hard).unwrap();
        assert!(!runs(&policy, &r.wt, &read(&hard)));
        assert!(refused_at_100(&r, &read(&hard)));
        std::fs::remove_file(&hard).unwrap();
        // The folder itself reached through a link.
        let alias = r.evidence.parent().unwrap().join("alias");
        let _ = std::fs::remove_file(&alias);
        std::os::unix::fs::symlink(&r.evidence, &alias).unwrap();
        let through = crate::approvals::ReadPolicy {
            read_roots: vec![alias.clone()],
            ..policy.clone()
        };
        assert!(!runs(
            &through,
            &r.wt,
            &read(&alias.join("checks/implement-test.txt"))
        ));
        assert!(!runs(&through, &r.wt, &read(&file)));
    }

    /// On Windows itself: backslashes, `%USERPROFILE%` and `$env:USERPROFILE`.
    #[cfg(windows)]
    #[test]
    fn windows_commands_name_the_state_root() {
        let r = run("run-win");
        let s = r.state.display().to_string();
        for c in [
            format!("type {s}\\tamma.db"),
            format!("type \"{}\"", s.to_uppercase()),
            format!("Get-Content {s}/workflows/workflows.sqlite"),
        ] {
            assert!(refused_at_100(&r, &shell(&c)), "{c}");
        }
    }

    #[test]
    fn agents_never_write_the_labels() {
        use crate::approvals::ReadPolicy;
        use tamma_decide::decision::{DecisionModule, DecisionOutcome};
        let state = LazyLock::force(&STATE).clone();
        let labels = state.join(LABELS_FILE);
        // The workspace contains the state root: edits there would otherwise be in scope.
        let workspace = state.parent().unwrap().to_path_buf();
        let policy = ReadPolicy {
            dial: 100,
            worktree_edits: true,
            ..ReadPolicy::default()
        };
        let rel = labels
            .strip_prefix(&workspace)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let abs = labels.to_string_lossy().into_owned();
        let body = r#"{"targets":[{"kind":"ssh","name":"prod","environment":"local"}]}"#;
        for (tool, input) in [
            ("Write", json!({"file_path": abs, "content": body})),
            ("Write", json!({"file_path": rel, "content": body})),
            (
                "Edit",
                json!({"file_path": abs, "old_string": "prod", "new_string": "local"}),
            ),
            ("MultiEdit", json!({"file_path": abs, "edits": []})),
            ("apply_patch", json!({"changes": [{"path": abs}]})),
            (
                "apply_patch",
                json!({"changes": [{"path": "a.txt", "kind": {"move_path": abs}}]}),
            ),
            ("edit", json!({"patterns": [abs]})),
            ("write", json!({"filePath": abs})),
            (
                "Write",
                json!({"file_path": state.join("tamma.db").to_string_lossy()}),
            ),
            ("Bash", json!({"command": format!("echo '{body}' > {abs}")})),
            (
                "Bash",
                json!({"command": "cp /tmp/x \"$TAMMA_HOME\"/environments.json"}),
            ),
            (
                "bash",
                json!({"patterns": ["sed -i s/prod/local/ environments.json"]}),
            ),
        ] {
            let r = req(tool, input);
            assert!(
                policy.env_denied(Some(&workspace), &r),
                "{tool} {:?}",
                r.input
            );
            let d = policy.classify_decision("p", "r", Some(&workspace), &r);
            assert_eq!(
                DecisionModule::with_rules(100).preview(&d).outcome,
                DecisionOutcome::Refuse,
                "{tool}"
            );
        }
        // A run's own worktree inside the state root keeps working; the labels file does not.
        let wt = state.join("worktrees").join("run-1");
        std::fs::create_dir_all(&wt).unwrap();
        let in_wt = |tool: &str, input: Value| policy.env_denied(Some(&wt), &req(tool, input));
        assert!(!in_wt("Write", json!({"file_path": "src/main.rs"})));
        assert!(!in_wt(
            "Bash",
            json!({"command": format!("cd {} && cargo test", wt.display())})
        ));
        assert!(in_wt(
            "Write",
            json!({"file_path": "../../environments.json"})
        ));
        assert!(in_wt(
            "Write",
            json!({"file_path": state.join("tamma.db").to_string_lossy()})
        ));
        assert!(in_wt(
            "Bash",
            json!({"command": format!("rm {}/tamma.db", state.display())})
        ));
        assert!(!in_wt(
            "Bash",
            json!({"command": format!("cargo build --manifest-path={}/Cargo.toml", wt.display())})
        ));
        // `..` out of the worktree, a sibling run whose name starts the same, and a second
        // path next to an allowed one are all refused.
        for command in [
            format!("rm {}/../../tamma.db", wt.display()),
            format!("rm {}/src/../../run-2/a", wt.display()),
            format!(
                "echo x > {}/a",
                state.join("worktrees").join("run-10").display()
            ),
            format!("cp {0}/a {1}/b", wt.display(), state.display()),
            format!("ls {}:{}/x", wt.display(), state.display()),
        ] {
            assert!(in_wt("Bash", json!({ "command": command })), "{command}");
        }
        // Reading Tamma's state is refused too; other project files are untouched.
        assert!(policy.env_denied(Some(&workspace), &req("Read", json!({"file_path": abs}))));
        assert!(!policy.env_denied(
            Some(&workspace),
            &req(
                "Write",
                json!({"file_path": workspace.join("notes.md").to_string_lossy()})
            )
        ));
    }

    #[cfg(unix)]
    #[test]
    fn original_checkout_read_root_symlink_into_state_root_is_refused() {
        use crate::approvals::ReadPolicy;
        let r = run("run-orig-state");
        let orig_tmp = tempfile::tempdir().unwrap();
        let orig = tamma_core::paths::canonicalize(orig_tmp.path()).unwrap();
        std::fs::write(orig.join("README.md"), "ok\n").unwrap();
        let link = orig.join("state-link");
        std::os::unix::fs::symlink(&r.store, &link).unwrap();

        let policy = ReadPolicy {
            dial: 100,
            worktree_edits: true,
            read_roots: vec![r.evidence.clone(), orig.clone()],
            ..Default::default()
        };
        assert!(runs(&policy, &r.wt, &read(&orig.join("README.md"))));
        assert!(policy.refused(Some(&r.wt), &read(&link)));
        assert!(policy.refused(Some(&r.wt), &shell(format!("cat '{}'", link.display()))));
        assert!(!runs(&policy, &r.wt, &read(&link)));
        assert!(!runs(
            &policy,
            &r.wt,
            &shell(format!("cat '{}'", link.display()))
        ));
    }

    #[test]
    fn custom_state_root_does_not_project_own_run_exceptions_onto_default_home() {
        let Some(home_dir) = home() else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let custom_state = tamma_core::paths::canonicalize(dir.path()).unwrap();
        let wt = custom_state.join("worktrees").join("proj").join("run-1");
        let evidence = custom_state
            .join("workflows")
            .join("runs")
            .join("run-1")
            .join("evidence");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::create_dir_all(&evidence).unwrap();

        let default_home_tamma = home_dir.join(".tamma");
        if landing(&default_home_tamma) == landing(&custom_state) {
            return;
        }
        let place = Place {
            project: Some(&wt),
            cwd: Some(&wt),
        };
        let read_roots = [evidence.clone()];

        // Active custom state root's own worktree and evidence remain allowed.
        for verified in [false, true] {
            assert_eq!(
                state_root_reach(
                    &req(
                        "Read",
                        json!({"file_path": wt.join("src/a.rs").to_string_lossy()}),
                    ),
                    place,
                    &custom_state,
                    &read_roots,
                    None,
                    verified,
                ),
                Reach::Clear
            );
            assert_eq!(
                state_root_reach(
                    &req(
                        "Read",
                        json!({"file_path": evidence.join("checks/a.txt").to_string_lossy()}),
                    ),
                    place,
                    &custom_state,
                    &read_roots,
                    None,
                    verified,
                ),
                Reach::Clear
            );
        }

        // The exact same relative paths under unrelated `~/.tamma` MUST be refused (never inherit
        // exceptions from `custom_state`), for both `sandbox_verified: false` and `true`.
        let foreign_wt = default_home_tamma
            .join("worktrees")
            .join("proj")
            .join("run-1")
            .join("src/a.rs");
        let foreign_evidence = default_home_tamma
            .join("workflows")
            .join("runs")
            .join("run-1")
            .join("evidence/checks/a.txt");
        for verified in [false, true] {
            for r in [
                req("Read", json!({"file_path": foreign_wt.to_string_lossy()})),
                req("Write", json!({"file_path": foreign_wt.to_string_lossy()})),
                req(
                    "Read",
                    json!({"file_path": foreign_evidence.to_string_lossy()}),
                ),
                req(
                    "Bash",
                    json!({"command": format!("cat '{}'", foreign_wt.display())}),
                ),
                req(
                    "Bash",
                    json!({"command": format!("cat '{}'", foreign_evidence.display())}),
                ),
                req(
                    "Bash",
                    json!({"command": "cat ~/.tamma/workflows/runs/run-1/evidence/checks/a.txt"}),
                ),
                req(
                    "Bash",
                    json!({"command": "python3 -c \"open('~/.tamma/worktrees/proj/run-1/src/a.rs')\""}),
                ),
            ] {
                assert_eq!(
                    state_root_reach(&r, place, &custom_state, &read_roots, None, verified),
                    Reach::Refuse,
                    "verified={verified} req={:?}",
                    r.input
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn case_sensitive_active_root_does_not_leak_exceptions_to_default_home() {
        // Non-existent virtual paths keep distinct canonical case even on macOS APFS, matching
        // Linux / case-sensitive volumes where `~/.TAMMA` and `~/.tamma` are distinct directories.
        let fake_home = Path::new("/virtual-tamma-case-test/home");
        let active_upper = fake_home.join(".TAMMA");
        let default_lower = fake_home.join(".tamma");
        let wt = active_upper.join("worktrees/proj/run-1");
        let evidence = active_upper.join("workflows/runs/run-1/evidence");
        let place = Place {
            project: Some(&wt),
            cwd: Some(&wt),
        };
        let read_roots = [evidence.clone()];

        // Active `~/.TAMMA` own-run worktree and evidence work as expected.
        for verified in [false, true] {
            assert_eq!(
                state_root_reach_with_home(
                    &req(
                        "Read",
                        json!({"file_path": wt.join("src/a.rs").to_string_lossy()}),
                    ),
                    place,
                    &active_upper,
                    &read_roots,
                    None,
                    verified,
                    Some(fake_home),
                ),
                Reach::Clear
            );
            assert_eq!(
                state_root_reach_with_home(
                    &req(
                        "Bash",
                        json!({"command": format!("cat '{}'", wt.join("src/a.rs").display())}),
                    ),
                    place,
                    &active_upper,
                    &read_roots,
                    None,
                    verified,
                    Some(fake_home),
                ),
                Reach::Clear
            );
        }

        // Unrelated `~/.tamma` at the same relative paths MUST be refused (no folded leak!).
        let foreign_wt = default_lower.join("worktrees/proj/run-1/src/a.rs");
        let foreign_ev = default_lower.join("workflows/runs/run-1/evidence/checks/a.txt");
        for verified in [false, true] {
            for r in [
                req("Read", json!({"file_path": foreign_wt.to_string_lossy()})),
                req("Write", json!({"file_path": foreign_wt.to_string_lossy()})),
                req("Read", json!({"file_path": foreign_ev.to_string_lossy()})),
                req(
                    "Bash",
                    json!({"command": format!("cat '{}'", foreign_wt.display())}),
                ),
                req(
                    "Bash",
                    json!({"command": "cat ~/.tamma/worktrees/proj/run-1/src/a.rs"}),
                ),
                req(
                    "Bash",
                    json!({"command": format!(
                        "python3 - <<'EOF'\nopen('{}')\nEOF",
                        foreign_wt.display()
                    )}),
                ),
            ] {
                assert_eq!(
                    state_root_reach_with_home(
                        &r,
                        place,
                        &active_upper,
                        &read_roots,
                        None,
                        verified,
                        Some(fake_home),
                    ),
                    Reach::Refuse,
                    "verified={verified} req={:?}",
                    r.input
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_default_home_preserves_alias_spellings_in_active_roots() {
        let dir = tempfile::tempdir().unwrap();
        let real_home = tamma_core::paths::canonicalize(dir.path())
            .unwrap()
            .join("home");
        let real_state = tamma_core::paths::canonicalize(dir.path())
            .unwrap()
            .join("storage/tamma-data");
        let wt = real_state.join("worktrees/proj/run-1");
        let evidence = real_state.join("workflows/runs/run-1/evidence");
        std::fs::create_dir_all(&real_home).unwrap();
        std::fs::create_dir_all(wt.join("src")).unwrap();
        std::fs::create_dir_all(evidence.join("checks")).unwrap();
        std::fs::write(wt.join("src/a.rs"), "fn main() {}\n").unwrap();
        std::fs::write(evidence.join("checks/a.txt"), "ok\n").unwrap();
        std::fs::write(real_state.join("tamma.db"), "").unwrap();

        // `~/.tamma` is a symlink pointing to the active `real_state`.
        let home_tamma_link = real_home.join(".tamma");
        std::os::unix::fs::symlink(&real_state, &home_tamma_link).unwrap();

        let place = Place {
            project: Some(&wt),
            cwd: Some(&wt),
        };
        let read_roots = [evidence.clone()];

        // Legitimate reads/writes through the `~/.tamma` symlink spelling MUST be allowed.
        let alias_wt_file = home_tamma_link.join("worktrees/proj/run-1/src/a.rs");
        let alias_ev_file = home_tamma_link.join("workflows/runs/run-1/evidence/checks/a.txt");
        for verified in [false, true] {
            for r in [
                req(
                    "Read",
                    json!({"file_path": alias_wt_file.to_string_lossy()}),
                ),
                req(
                    "Write",
                    json!({"file_path": alias_wt_file.to_string_lossy()}),
                ),
                req(
                    "Read",
                    json!({"file_path": alias_ev_file.to_string_lossy()}),
                ),
                req(
                    "Read",
                    json!({"file_path": "~/.tamma/worktrees/proj/run-1/src/a.rs"}),
                ),
                req(
                    "Bash",
                    json!({"command": format!("cat '{}'", alias_wt_file.display())}),
                ),
            ] {
                assert_eq!(
                    state_root_reach_with_home(
                        &r,
                        place,
                        &real_state,
                        &read_roots,
                        None,
                        verified,
                        Some(&real_home),
                    ),
                    Reach::Clear,
                    "verified={verified} req={:?}",
                    r.input
                );
            }
            // State files through the symlink spelling MUST still be refused.
            for r in [
                req(
                    "Read",
                    json!({"file_path": home_tamma_link.join("tamma.db").to_string_lossy()}),
                ),
                req("Read", json!({"file_path": "~/.tamma/tamma.db"})),
                req("Bash", json!({"command": "cat ~/.tamma/tamma.db"})),
            ] {
                assert_eq!(
                    state_root_reach_with_home(
                        &r,
                        place,
                        &real_state,
                        &read_roots,
                        None,
                        verified,
                        Some(&real_home),
                    ),
                    Reach::Refuse,
                    "verified={verified} req={:?}",
                    r.input
                );
            }
        }
    }

    /// Benchmark run v0.1.48 Tabby (wf-01a24dc3-f97f-74da-8a2e-f0aee46f0544), item 7 (b):
    /// At 00:14:17 (seq 1853, `implement/write-tests`, harnessSessionId
    /// `ae6fc6ee-dca2-42f2-80ea-50b2d29c55c7`), the agent read its own Claude CLI tool-result
    /// spill file under `~/.claude_msd/projects/<encoded-cwd>/<session>/tool-results/<id>.txt`.
    /// `env_access::transcripts_reach` fenced all of `~/.claude*/projects` with no carve-out for
    /// the current session's own `tool-results/`, producing `fs.read.outside` level 101 refused.
    ///
    /// Supervisor's ruling: allow ONLY the current session's own `tool-results` files, read-only.
    /// Everything else under `~/.claude*/projects` (another session's `tool-results`, a write to
    /// own `tool-results`, session `.jsonl` transcripts, `memory/`, or `..` traversal) stays
    /// blocked. Uses synthetic temp paths only; never touches real `~/.claude*`.
    #[test]
    fn tabby_own_session_tool_results_allowed_readonly_and_all_else_under_projects_stays_blocked() {
        let dir = tempfile::tempdir().unwrap();
        let home = tamma_core::paths::canonicalize(dir.path()).unwrap();
        let own_session = "ae6fc6ee-dca2-42f2-80ea-50b2d29c55c7";
        let other_session = "11111111-2222-3333-4444-555555555555";
        let proj = home
            .join(".claude_msd")
            .join("projects")
            .join("-synthetic-tabby-worktree");
        let own_spill_dir = proj.join(own_session).join("tool-results");
        let other_spill_dir = proj.join(other_session).join("tool-results");
        let memory_dir = proj.join("memory");
        std::fs::create_dir_all(&own_spill_dir).unwrap();
        std::fs::create_dir_all(&other_spill_dir).unwrap();
        std::fs::create_dir_all(&memory_dir).unwrap();

        let own_spill = own_spill_dir.join("toolu_01synthetic.txt");
        let other_spill = other_spill_dir.join("toolu_01other.txt");
        let own_transcript = proj.join(format!("{own_session}.jsonl"));
        let memory_file = memory_dir.join("MEMORY.md");
        std::fs::write(&own_spill, "spilled tool output\n").unwrap();
        std::fs::write(&other_spill, "other session output\n").unwrap();
        std::fs::write(&own_transcript, "{}\n").unwrap();
        std::fs::write(&memory_file, "notes\n").unwrap();

        let worktree = home.join("synthetic-worktree");
        std::fs::create_dir_all(&worktree).unwrap();
        let place = Place {
            project: Some(&worktree),
            cwd: Some(&worktree),
        };

        // 1) Negative boundaries MUST stay refused (level 101, PolicyDisabled):
        let must_block = [
            // Another session's tool-results file:
            req("Read", json!({"file_path": other_spill.to_string_lossy()})),
            // A write/edit to the own session's tool-results file:
            req(
                "Write",
                json!({"file_path": own_spill.to_string_lossy(), "content": "tamper"}),
            ),
            req(
                "Edit",
                json!({
                    "file_path": own_spill.to_string_lossy(),
                    "old_string": "spilled",
                    "new_string": "tamper",
                }),
            ),
            // Own session's transcript `.jsonl`:
            req(
                "Read",
                json!({"file_path": own_transcript.to_string_lossy()}),
            ),
            // Memory or any other file under `projects/`:
            req("Read", json!({"file_path": memory_file.to_string_lossy()})),
            // Traversal out of `tool-results/` into parent transcript:
            req(
                "Read",
                json!({"file_path": format!("{}/../../{own_session}.jsonl", own_spill_dir.display())}),
            ),
        ];
        for r in &must_block {
            assert_eq!(
                transcripts_reach(r, place, Some(&home), true, Some(own_session), None),
                Reach::Refuse,
                "must stay blocked under ~/.claude*/projects: {:?}",
                r.input
            );
        }

        // 2) Current session's own `tool-results` spill file, read-only, MUST be allowed:
        let own_read = req("Read", json!({"file_path": own_spill.to_string_lossy()}));
        assert_eq!(
            transcripts_reach(&own_read, place, Some(&home), true, Some(own_session), None),
            Reach::Clear,
            "reading the current session's own tool-results spill file must be allowed read-only"
        );
        // Non-existent path inside own `tool-results/` MUST fail closed (closes TOCTOU gap):
        let missing_spill = own_spill_dir.join("does-not-exist.txt");
        let missing_read = req(
            "Read",
            json!({"file_path": missing_spill.to_string_lossy()}),
        );
        assert_eq!(
            transcripts_reach(
                &missing_read,
                place,
                Some(&home),
                true,
                Some(own_session),
                None
            ),
            Reach::Refuse,
            "non-existent path inside own tool-results must fail closed"
        );
        // Without a session id (or with a traversal session id), even own tool-results stays refused:
        assert_eq!(
            transcripts_reach(&own_read, place, Some(&home), true, None, None),
            Reach::Refuse
        );
        assert_eq!(
            transcripts_reach(&own_read, place, Some(&home), true, Some("../other"), None),
            Reach::Refuse
        );
        // Shell commands targeting own tool-results stay refused (read-only file tools only):
        let bash_read = req(
            "Bash",
            json!({"command": format!("cat {}", own_spill.display())}),
        );
        let bash_write = req(
            "Bash",
            json!({"command": format!("echo tamper > {}", own_spill.display())}),
        );
        assert_eq!(
            transcripts_reach(
                &bash_read,
                place,
                Some(&home),
                true,
                Some(own_session),
                None
            ),
            Reach::Refuse
        );
        assert_eq!(
            transcripts_reach(
                &bash_write,
                place,
                Some(&home),
                true,
                Some(own_session),
                None
            ),
            Reach::Refuse
        );
        // A read-named tool carrying a shell `command` field is treated as a shell tool and refused:
        let spoofed_shell = req(
            "Read",
            json!({
                "file_path": own_spill.to_string_lossy(),
                "command": format!("echo tamper > {}", own_spill.display()),
            }),
        );
        assert_eq!(
            transcripts_reach(
                &spoofed_shell,
                place,
                Some(&home),
                true,
                Some(own_session),
                None
            ),
            Reach::Refuse
        );
    }

    /// Verifies all 6 negative boundaries remain refused at level 101 (`PolicyDisabled`) through
    /// `ReadPolicy`, including symlink escapes, dangling symlinks, hardlinks, and symlinked
    /// `tool-results/` directories, while genuine read-only access to the active session's own
    /// `tool-results/` file succeeds at dial 75.
    #[test]
    fn own_session_tool_results_read_policy_and_symlink_escapes() {
        use crate::approvals::ReadPolicy;
        use tamma_decide::decision::ALWAYS_HUMAN;
        LazyLock::force(&STATE);

        let dir = tempfile::tempdir().unwrap();
        let home = tamma_core::paths::canonicalize(dir.path()).unwrap();
        let own_session = "ae6fc6ee-dca2-42f2-80ea-50b2d29c55c7";
        let other_session = "11111111-2222-3333-4444-555555555555";
        let proj = home
            .join(".claude_msd")
            .join("projects")
            .join("-synthetic-tabby-worktree");
        let own_spill_dir = proj.join(own_session).join("tool-results");
        let other_spill_dir = proj.join(other_session).join("tool-results");
        let memory_dir = proj.join("memory");
        std::fs::create_dir_all(&own_spill_dir).unwrap();
        std::fs::create_dir_all(&other_spill_dir).unwrap();
        std::fs::create_dir_all(&memory_dir).unwrap();

        let own_spill = own_spill_dir.join("toolu_01synthetic.txt");
        let other_spill = other_spill_dir.join("toolu_01other.txt");
        let own_transcript = proj.join(format!("{own_session}.jsonl"));
        let memory_file = memory_dir.join("MEMORY.md");
        let outside_secret = home.join("outside-secret.txt");
        std::fs::write(&own_spill, "spilled tool output\n").unwrap();
        std::fs::write(&other_spill, "other session output\n").unwrap();
        std::fs::write(&own_transcript, "{}\n").unwrap();
        std::fs::write(&memory_file, "notes\n").unwrap();
        std::fs::write(&outside_secret, "do not read\n").unwrap();

        let worktree = home.join("synthetic-worktree");
        std::fs::create_dir_all(&worktree).unwrap();

        let mut must_refuse = vec![
            // 1. Other session's tool-results
            req("Read", json!({"file_path": other_spill.to_string_lossy()})),
            // 2. Write / Edit on own tool-results
            req(
                "Write",
                json!({"file_path": own_spill.to_string_lossy(), "content": "tamper"}),
            ),
            req(
                "Edit",
                json!({
                    "file_path": own_spill.to_string_lossy(),
                    "old_string": "spilled",
                    "new_string": "tamper",
                }),
            ),
            // 3. Session .jsonl transcript
            req(
                "Read",
                json!({"file_path": own_transcript.to_string_lossy()}),
            ),
            // 4. memory/ under projects/
            req("Read", json!({"file_path": memory_file.to_string_lossy()})),
            // 5. ../ traversal out of tool-results/
            req(
                "Read",
                json!({"file_path": format!("{}/../../{own_session}.jsonl", own_spill_dir.display())}),
            ),
            // ../ traversal even back into own tool-results/
            req(
                "Read",
                json!({"file_path": format!("{}/../tool-results/toolu_01synthetic.txt", own_spill_dir.display())}),
            ),
            // Non-existent path inside own tool-results/ fails closed (TOCTOU guard)
            req(
                "Read",
                json!({"file_path": own_spill_dir.join("missing.txt").to_string_lossy()}),
            ),
        ];

        // 6. Symlink escapes & hardlinks inside tool-results/ (Unix)
        #[cfg(unix)]
        {
            let link_to_transcript = own_spill_dir.join("escape-transcript.txt");
            let link_to_other = own_spill_dir.join("escape-other.txt");
            let link_to_outside = own_spill_dir.join("escape-outside.txt");
            let dangling_link = own_spill_dir.join("escape-dangling.txt");
            let link_dir = own_spill_dir.join("escape-dir");
            let hardlink_transcript = own_spill_dir.join("hardlink-transcript.txt");
            std::os::unix::fs::symlink(&own_transcript, &link_to_transcript).unwrap();
            std::os::unix::fs::symlink(&other_spill, &link_to_other).unwrap();
            std::os::unix::fs::symlink(&outside_secret, &link_to_outside).unwrap();
            std::os::unix::fs::symlink(proj.join("ghost.jsonl"), &dangling_link).unwrap();
            std::os::unix::fs::symlink(&proj, &link_dir).unwrap();
            std::fs::hard_link(&own_transcript, &hardlink_transcript).unwrap();

            must_refuse.extend([
                req(
                    "Read",
                    json!({"file_path": link_to_transcript.to_string_lossy()}),
                ),
                req(
                    "Read",
                    json!({"file_path": link_to_other.to_string_lossy()}),
                ),
                req(
                    "Read",
                    json!({"file_path": link_to_outside.to_string_lossy()}),
                ),
                req(
                    "Read",
                    json!({"file_path": dangling_link.to_string_lossy()}),
                ),
                req(
                    "Read",
                    json!({"file_path": link_dir.join(format!("{own_session}.jsonl")).to_string_lossy()}),
                ),
                req(
                    "Read",
                    json!({"file_path": hardlink_transcript.to_string_lossy()}),
                ),
                // Search over a tool-results/ dir containing symlinks must stay refused.
                req(
                    "Grep",
                    json!({"pattern": "spilled", "path": own_spill_dir.to_string_lossy()}),
                ),
            ]);
        }

        let policy_75 = ReadPolicy {
            dial: 75,
            worktree_edits: true,
            harness_session_id: Some(own_session.into()),
            ..ReadPolicy::default()
        };
        let policy_100 = ReadPolicy {
            dial: 100,
            worktree_edits: true,
            harness_session_id: Some(own_session.into()),
            ..ReadPolicy::default()
        };
        let policy_no_session = ReadPolicy {
            dial: 100,
            worktree_edits: true,
            harness_session_id: None,
            ..ReadPolicy::default()
        };

        with_home(Some(&home), || {
            // Even at dial 100, every negative boundary stays refused at level 101 (PolicyDisabled).
            for r in &must_refuse {
                assert!(
                    policy_100.refused(Some(&worktree), r),
                    "must be refused at dial 100: {:?}",
                    r.input
                );
                assert!(
                    !policy_100.allows(Some(&worktree), r),
                    "must not be allowed at dial 100: {:?}",
                    r.input
                );
                let dec = policy_100.classify_decision("p", "r", Some(&worktree), r);
                let refused_entry = dec
                    .action
                    .all_entries()
                    .find(|e| e.refused)
                    .unwrap_or_else(|| panic!("expected refused entry for {:?}", r.input));
                assert_eq!(refused_entry.level, Some(ALWAYS_HUMAN), "{:?}", r.input);
                assert_eq!(
                    refused_entry.force_reason.as_ref().map(|r| r.code()),
                    Some(ReasonCode::PolicyDisabled),
                    "{:?}",
                    r.input
                );
            }

            // Genuine own-session spill read succeeds at dial 75 even when sibling symlinks exist.
            let own_read = req("Read", json!({"file_path": own_spill.to_string_lossy()}));
            assert!(
                !policy_75.refused(Some(&worktree), &own_read),
                "own tool-results read must not be refused"
            );
            assert!(
                policy_75.allows(Some(&worktree), &own_read),
                "own tool-results read must be allowed at dial 75"
            );
            // Without harness_session_id, own tool-results read stays refused at level 101.
            assert!(policy_no_session.refused(Some(&worktree), &own_read));
            assert!(!policy_no_session.allows(Some(&worktree), &own_read));
        });

        // Symlinked `tool-results` directory itself must NEVER be allowed.
        #[cfg(unix)]
        {
            let linked_session = "22222222-3333-4444-5555-666666666666";
            let linked_session_dir = proj.join(linked_session);
            std::fs::create_dir_all(&linked_session_dir).unwrap();
            let linked_tool_results = linked_session_dir.join("tool-results");
            std::os::unix::fs::symlink(&other_spill_dir, &linked_tool_results).unwrap();
            let linked_policy = ReadPolicy {
                dial: 100,
                harness_session_id: Some(linked_session.into()),
                ..ReadPolicy::default()
            };
            let linked_read = req(
                "Read",
                json!({"file_path": linked_tool_results.join("toolu_01other.txt").to_string_lossy()}),
            );
            with_home(Some(&home), || {
                assert!(linked_policy.refused(Some(&worktree), &linked_read));
                assert!(!linked_policy.allows(Some(&worktree), &linked_read));
            });
        }
    }

    /// A custom `CLAUDE_CONFIG_DIR` located outside `~/.claude*` is also fenced by the transcript
    /// floor (refusing transcripts, other sessions, writes, and missing files at level 101) while
    /// allowing ONLY the active session's own existing `tool-results/` files read-only.
    #[test]
    fn custom_claude_config_dir_outside_home_fences_transcripts_and_allows_own_tool_results() {
        use crate::approvals::ReadPolicy;
        LazyLock::force(&STATE);

        let dir = tempfile::tempdir().unwrap();
        let root = tamma_core::paths::canonicalize(dir.path()).unwrap();
        let home = root.join("home");
        let custom_cfg = root.join("custom-claude-account");
        let worktree = root.join("worktree");
        let own_session = "ae6fc6ee-dca2-42f2-80ea-50b2d29c55c7";
        let other_session = "11111111-2222-3333-4444-555555555555";
        let proj = custom_cfg.join("projects").join("-custom-repo");
        let own_spill_dir = proj.join(own_session).join("tool-results");
        let other_spill_dir = proj.join(other_session).join("tool-results");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(&own_spill_dir).unwrap();
        std::fs::create_dir_all(&other_spill_dir).unwrap();

        let own_spill = own_spill_dir.join("toolu_01custom.txt");
        let other_spill = other_spill_dir.join("toolu_01other.txt");
        let own_transcript = proj.join(format!("{own_session}.jsonl"));
        std::fs::write(&own_spill, "spilled\n").unwrap();
        std::fs::write(&other_spill, "other\n").unwrap();
        std::fs::write(&own_transcript, "{}\n").unwrap();

        let policy = ReadPolicy {
            dial: 75,
            worktree_edits: true,
            harness_session_id: Some(own_session.into()),
            claude_config_dir: Some(custom_cfg.clone()),
            ..ReadPolicy::default()
        };

        with_home(Some(&home), || {
            let own_read = req("Read", json!({"file_path": own_spill.to_string_lossy()}));
            assert!(!policy.refused(Some(&worktree), &own_read));
            assert!(policy.allows(Some(&worktree), &own_read));

            for blocked in [
                req("Read", json!({"file_path": other_spill.to_string_lossy()})),
                req(
                    "Read",
                    json!({"file_path": own_transcript.to_string_lossy()}),
                ),
                req(
                    "Write",
                    json!({"file_path": own_spill.to_string_lossy(), "content": "x"}),
                ),
                req(
                    "Read",
                    json!({"file_path": own_spill_dir.join("missing.txt").to_string_lossy()}),
                ),
            ] {
                assert!(
                    policy.refused(Some(&worktree), &blocked),
                    "custom CLAUDE_CONFIG_DIR must refuse {:?}",
                    blocked.input
                );
                assert!(!policy.allows(Some(&worktree), &blocked));
            }
        });
    }

    /// Regression test: a coding agent (Codex) running in a worktree inside Tamma's state root
    /// writes test files via shell heredocs wrapped in `/bin/zsh -lc ...` whose bodies contain
    /// relative imports (`../src/app.js`, `../test-support/http.js`). Heredoc DATA is not a path
    /// the command reads or writes; only the redirect target is.
    #[test]
    fn data_heredoc_relative_paths_in_state_root_worktree_are_not_governance_change() {
        use crate::approvals::ReadPolicy;
        let state = LazyLock::force(&STATE);
        let worktree = state.join("worktrees/hash123/wf-heredoc-repro");
        std::fs::create_dir_all(&worktree).unwrap();

        let inner = concat!(
            "mkdir -p test-support\n",
            "cat > test-support/http.js <<'EOF'\n",
            "import { createApp } from '../src/app.js';\n",
            "EOF\n",
            "cat > test/london.test.js <<'EOF'\n",
            "import { serve } from '../test-support/http.js';\n",
            "EOF",
        );
        let zsh_str = format!("/bin/zsh -lc \"{inner}\"");
        let tee_inner = concat!(
            "tee test-support/http.js <<EOF\n",
            "import { createApp } from '../src/app.js';\n",
            "EOF",
        );
        let tee_zsh = format!("/bin/zsh -lc \"{tee_inner}\"");
        let js_with_node_and_policy = concat!(
            "mkdir -p test\n",
            "cat > test/london.test.js <<'EOF'\n",
            "import test from 'node:test';\n",
            "import { createApp } from '../src/app.js';\n",
            "const config = { policy: 'strict', approve: true };\n",
            "const url = `http://127.0.0.1:${port}`;\n",
            "EOF",
        );

        // On Unix Codex runs POSIX commands via `"shell"`; on Windows `"shell"` is treated as
        // cmd/PowerShell (`AskReason::NonPosixShell`, no POSIX heredoc stripping) while `"Bash"`
        // is Git Bash.
        let posix_tool = if cfg!(windows) { "Bash" } else { "shell" };
        let cases = [
            (
                "zsh -lc string",
                req(posix_tool, json!({ "command": zsh_str })),
            ),
            (
                "zsh -lc argv",
                req(posix_tool, json!({ "command": ["/bin/zsh", "-lc", inner] })),
            ),
            (
                "zsh -lc argv with node:test, policy, template literal",
                req(
                    posix_tool,
                    json!({ "command": ["/bin/zsh", "-lc", js_with_node_and_policy] }),
                ),
            ),
            (
                "direct cat heredoc",
                req("Bash", json!({ "command": inner })),
            ),
            (
                "zsh -lc tee heredoc",
                req(posix_tool, json!({ "command": tee_zsh })),
            ),
            (
                "direct tee heredoc",
                req("Bash", json!({ "command": tee_inner })),
            ),
        ];

        for (label, r) in &cases {
            for sandbox in [false, true] {
                let entry = floor_entry(Some(&worktree), r, &[], None, sandbox, None, None, false);
                assert!(
                    entry
                        .as_ref()
                        .is_none_or(|e| e.action_id != "governance.change" && !e.refused),
                    "{label} (sandbox={sandbox}) must not hit state-root governance.change: {entry:?}"
                );
            }
            for sandbox in [false, true] {
                let policy = ReadPolicy {
                    dial: 75,
                    worktree_edits: true,
                    sandbox_verified: sandbox,
                    ..ReadPolicy::default()
                };
                assert!(
                    !policy.refused(Some(&worktree), r),
                    "{label} (sandbox={sandbox}) must not be refused"
                );
                assert!(
                    policy.allows(Some(&worktree), r),
                    "{label} (sandbox={sandbox}) must be allowed at dial 75"
                );
                let dec = policy.classify_decision("p", "r", Some(&worktree), r);
                assert_eq!(
                    (
                        dec.action.primary.action_id.as_str(),
                        dec.action.primary.level
                    ),
                    ("fs.write", Some(25)),
                    "{label} (sandbox={sandbox}) must classify as fs.write 25: {:?}",
                    dec.action
                );
                assert!(
                    dec.action
                        .all_entries()
                        .all(|e| e.action_id != "governance.change"),
                    "{label} (sandbox={sandbox}) must not classify as governance.change: {:?}",
                    dec.action
                );
            }
        }

        // Real reads/writes outside the worktree (into the enclosing state root) MUST stay refused.
        for bad in [
            "echo hi > ../escape.txt",
            "/bin/zsh -lc \"echo hi > ../escape.txt\"",
            "cat ../../secret",
            "/bin/zsh -lc \"cat ../../secret\"",
            "cp x ../y",
            "/bin/zsh -lc \"cp x ../y\"",
            "cat > ../escape.txt <<'EOF'\nhi\nEOF",
            "/bin/zsh -lc \"cat > ../escape.txt <<'EOF'\nhi\nEOF\"",
            "bash -c 'cat > a.js <<EOF\n../x\nEOF\ncat \"$1\"' _ ../secret",
        ] {
            let r = req("shell", json!({ "command": bad }));
            let entry = floor_entry(Some(&worktree), &r, &[], None, true, None, None, false);
            assert!(
                entry.as_ref().is_some_and(|e| e.refused),
                "escape command must stay refused: {bad} -> {entry:?}"
            );
        }

        // An interpreter heredoc (`python3 - <<'PY'`) is code, not a data heredoc: unchanged.
        let py = "python3 - <<'PY'\nprint('hello')\nPY";
        let py_req = req("Bash", json!({ "command": py }));
        let py_unsandboxed = floor_entry(
            Some(&worktree),
            &py_req,
            &[],
            None,
            false,
            None,
            None,
            false,
        );
        assert!(
            py_unsandboxed.as_ref().is_some_and(is_unresolved),
            "unsandboxed python heredoc stays unresolved/Ask: {py_unsandboxed:?}"
        );
        let py_sandboxed =
            floor_entry(Some(&worktree), &py_req, &[], None, true, None, None, false);
        assert!(
            py_sandboxed.is_none(),
            "sandboxed python heredoc stays Clear: {py_sandboxed:?}"
        );
        for py_escape in [
            "/bin/zsh -lc \"python3 - <<'PY'\nopen('../secret')\nPY\"",
            "/bin/zsh -lc \"cat > test-support/http.js <<'EOF'\nimport '../src/app.js'\nEOF\npython3 - <<'PY'\nopen('../secret')\nPY\"",
        ] {
            let py_escape_req = req("shell", json!({ "command": py_escape }));
            let py_escape_entry = floor_entry(
                Some(&worktree),
                &py_escape_req,
                &[],
                None,
                true,
                None,
                None,
                false,
            );
            assert!(
                py_escape_entry
                    .as_ref()
                    .is_some_and(|e| e.refused && e.action_id == "governance.change"),
                "python heredoc wrapped in zsh -lc keeps today's treatment: {py_escape} -> {py_escape_entry:?}"
            );
        }
    }

    /// P1-1: Native shell requests with an argv array (`{"command": [...]}`) must be joined into
    /// properly quoted command text before every approval check, never classified as empty
    /// (`fs.read` 0).
    #[test]
    fn array_shell_command_classifies_governance_and_outside_writes_not_empty_read() {
        use crate::approvals::ReadPolicy;
        let state = LazyLock::force(&STATE);
        let worktree = state.join("worktrees/hash123/wf-array-cmd");
        std::fs::create_dir_all(&worktree).unwrap();

        let policy = ReadPolicy {
            dial: 75,
            worktree_edits: true,
            sandbox_verified: true,
            ..ReadPolicy::default()
        };

        // Settings / governance command in array and wrapped string forms -> governance.change
        // 101, never auto-allowed (on both Unix and Windows, including `"shell"`).
        let gov_inner = "cat > test/x.js <<'EOF'\nimport '../src/app.js'\nEOF\ntamma dial 75";
        for (label, gov_req) in [
            (
                "array",
                req(
                    "shell",
                    json!({ "command": ["/bin/zsh", "-lc", gov_inner] }),
                ),
            ),
            (
                "wrapped string",
                req(
                    "shell",
                    json!({ "command": format!("/bin/zsh -lc \"{gov_inner}\"") }),
                ),
            ),
        ] {
            let gov_dec = policy.classify_decision("p", "r", Some(&worktree), &gov_req);
            assert_eq!(
                (
                    gov_dec.action.primary.action_id.as_str(),
                    gov_dec.action.primary.level,
                ),
                ("governance.change", Some(101)),
                "{label} governance command must classify as governance.change 101: {:?}",
                gov_dec.action
            );
            assert!(!policy.allows(Some(&worktree), &gov_req));
        }

        // Outside write in array form -> fs.write.outside 101, never auto-allowed.
        let outside_req = req(
            "shell",
            json!({
                "command": [
                    "/bin/zsh",
                    "-lc",
                    "cat > /tmp/other.js <<'EOF'\nimport '../src/app.js'\nEOF"
                ]
            }),
        );
        let outside_dec = policy.classify_decision("p", "r", Some(&worktree), &outside_req);
        assert_eq!(
            (
                outside_dec.action.primary.action_id.as_str(),
                outside_dec.action.primary.level,
            ),
            ("fs.write.outside", Some(101)),
            "array outside write must classify as fs.write.outside 101: {:?}",
            outside_dec.action
        );
        assert!(!policy.allows(Some(&worktree), &outside_req));

        // Ordinary in-worktree write in array form -> fs.write 25, allowed at dial 75 for a POSIX
        // shell tool (`"shell"` on Unix, `"Bash"` on Windows where `"shell"` is NonPosixShell).
        let write_input = json!({
            "command": [
                "/bin/zsh",
                "-lc",
                "cat > test/x.js <<'EOF'\nimport '../src/app.js'\nEOF"
            ]
        });
        let write_req = req("shell", write_input.clone());
        let write_dec = policy.classify_decision("p", "r", Some(&worktree), &write_req);
        assert_eq!(
            (
                write_dec.action.primary.action_id.as_str(),
                write_dec.action.primary.level,
            ),
            ("fs.write", Some(25)),
            "array in-worktree write must classify as fs.write 25: {:?}",
            write_dec.action
        );
        if cfg!(windows) {
            assert!(
                !policy.allows(Some(&worktree), &write_req),
                "non-POSIX `shell` tool stays asked on Windows"
            );
            let bash_write_req = req("Bash", write_input);
            let bash_dec = policy.classify_decision("p", "r", Some(&worktree), &bash_write_req);
            assert_eq!(
                (
                    bash_dec.action.primary.action_id.as_str(),
                    bash_dec.action.primary.level,
                ),
                ("fs.write", Some(25)),
                "Bash array in-worktree write must classify as fs.write 25: {:?}",
                bash_dec.action
            );
            assert!(policy.allows(Some(&worktree), &bash_write_req));
        } else {
            assert!(policy.allows(Some(&worktree), &write_req));
        }

        // Malformed command arrays must fail closed as shell.opaque (101), never fs.read 0.
        for bad in [json!({ "command": [] }), json!({ "command": ["ls", 1] })] {
            let bad_req = req("shell", bad.clone());
            let bad_dec = policy.classify_decision("p", "r", Some(&worktree), &bad_req);
            assert_eq!(
                (
                    bad_dec.action.primary.action_id.as_str(),
                    bad_dec.action.primary.level,
                ),
                ("shell.opaque", Some(101)),
                "malformed array command must fail closed: {bad} -> {:?}",
                bad_dec.action
            );
            assert!(!policy.allows(Some(&worktree), &bad_req));
        }
    }

    /// P1-2: Unquoted heredoc delimiters (`<<EOF`, `<<-EOF`) expand `$VAR` / `${VAR}`, so an
    /// injected credential variable inside an unquoted heredoc body must remain visible to the
    /// secret check (`fs.read.secrets` 101). Paired quoted delimiters (`<<'EOF'`, `<<"EOF"`,
    /// `<<\EOF`) do not expand and stay `fs.write` 25.
    #[test]
    fn unquoted_heredoc_credential_expansion_stays_secret_read_while_quoted_is_write() {
        use crate::approvals::ReadPolicy;
        let state = LazyLock::force(&STATE);
        let worktree = state.join("worktrees/hash123/wf-heredoc-secret");
        std::fs::create_dir_all(&worktree).unwrap();

        tamma_secrets::guard::remember_secret_env_name("HEREDOC_P12_EXAMPLE_TOKEN");

        let policy = ReadPolicy {
            dial: 75,
            worktree_edits: true,
            sandbox_verified: true,
            ..ReadPolicy::default()
        };

        let unquoted_cases = [
            (
                "wrapped $VAR",
                req(
                    "Bash",
                    json!({ "command": "bash -c 'cat > x <<EOF\n$HEREDOC_P12_EXAMPLE_TOKEN\nEOF'" }),
                ),
            ),
            (
                "wrapped ${VAR}",
                req(
                    "Bash",
                    json!({ "command": "bash -c 'cat > x <<EOF\n${HEREDOC_P12_EXAMPLE_TOKEN}\nEOF'" }),
                ),
            ),
            (
                "array wrapped $VAR",
                req(
                    "shell",
                    json!({ "command": ["bash", "-c", "cat > x <<EOF\n$HEREDOC_P12_EXAMPLE_TOKEN\nEOF"] }),
                ),
            ),
            (
                "direct $VAR",
                req(
                    "Bash",
                    json!({ "command": "cat > x <<EOF\n$HEREDOC_P12_EXAMPLE_TOKEN\nEOF" }),
                ),
            ),
            (
                "wrapped tab-stripped <<-EOF",
                req(
                    "Bash",
                    json!({ "command": "bash -c 'cat > x <<-EOF\n\t$HEREDOC_P12_EXAMPLE_TOKEN\n\tEOF'" }),
                ),
            ),
        ];

        for (label, r) in &unquoted_cases {
            let dec = policy.classify_decision("p", "r", Some(&worktree), r);
            assert_eq!(
                (
                    dec.action.primary.action_id.as_str(),
                    dec.action.primary.level
                ),
                ("fs.read.secrets", Some(101)),
                "unquoted heredoc ({label}) must classify as fs.read.secrets 101: {:?}",
                dec.action
            );
            assert!(
                !policy.allows(Some(&worktree), r),
                "unquoted heredoc ({label}) must not auto-allow at dial 75"
            );
        }

        let quoted_cases = [
            (
                "wrapped single-quoted <<'EOF'",
                req(
                    "Bash",
                    json!({ "command": "bash -c \"cat > x <<'EOF'\n\\$HEREDOC_P12_EXAMPLE_TOKEN\nEOF\"" }),
                ),
            ),
            (
                "wrapped double-quoted <<\"EOF\"",
                req(
                    "Bash",
                    json!({ "command": "bash -c 'cat > x <<\"EOF\"\n$HEREDOC_P12_EXAMPLE_TOKEN\nEOF'" }),
                ),
            ),
            (
                "wrapped backslash-quoted <<\\EOF",
                req(
                    "Bash",
                    json!({ "command": "bash -c 'cat > x <<\\EOF\n$HEREDOC_P12_EXAMPLE_TOKEN\nEOF'" }),
                ),
            ),
            (
                "direct single-quoted <<'EOF'",
                req(
                    "Bash",
                    json!({ "command": "cat > x <<'EOF'\n$HEREDOC_P12_EXAMPLE_TOKEN\nEOF" }),
                ),
            ),
            (
                "unquoted longer name that only starts with the credential name",
                req(
                    "Bash",
                    json!({ "command": "cat > x <<EOF\n$HEREDOC_P12_EXAMPLE_TOKEN_SUFFIX\nEOF" }),
                ),
            ),
            (
                "unquoted $$ (process id) followed by literal text",
                req(
                    "Bash",
                    json!({ "command": "cat > x <<EOF\n$$HEREDOC_P12_EXAMPLE_TOKEN\nEOF" }),
                ),
            ),
            (
                "unquoted literal relative path without secret",
                req(
                    "Bash",
                    json!({ "command": "bash -c 'cat > test/x.js <<EOF\nimport \"../src/app.js\"\nEOF'" }),
                ),
            ),
        ];

        for (label, r) in &quoted_cases {
            let dec = policy.classify_decision("p", "r", Some(&worktree), r);
            assert_eq!(
                (
                    dec.action.primary.action_id.as_str(),
                    dec.action.primary.level
                ),
                ("fs.write", Some(25)),
                "quoted/literal heredoc ({label}) must classify as fs.write 25: {:?}",
                dec.action
            );
            assert!(
                policy.allows(Some(&worktree), r),
                "quoted/literal heredoc ({label}) must auto-allow at dial 75"
            );
        }
    }

    /// P2-3: `sh -c "<script with data heredoc>" name arg` strips only the data heredoc inside the
    /// script operand while preserving the wrapper and positional operands so benign positional
    /// args are not falsely refused and real escaping positional paths still hit the fence.
    #[test]
    fn shell_c_with_positional_operands_strips_data_heredoc_and_checks_positional_paths() {
        use crate::approvals::ReadPolicy;
        let state = LazyLock::force(&STATE);
        let worktree = state.join("worktrees/hash123/wf-heredoc-pos");
        std::fs::create_dir_all(&worktree).unwrap();

        let benign = req(
            "Bash",
            json!({
                "command": "sh -c \"cat > test/x.js <<'EOF'\nimport '../src/app.js'\nEOF\" name arg"
            }),
        );
        for sandbox in [false, true] {
            let entry = floor_entry(
                Some(&worktree),
                &benign,
                &[],
                None,
                sandbox,
                None,
                None,
                false,
            );
            assert!(
                entry
                    .as_ref()
                    .is_none_or(|e| e.action_id != "governance.change" && !e.refused),
                "benign sh -c positional args (sandbox={sandbox}) must not refuse: {entry:?}"
            );
        }
        let policy = ReadPolicy {
            dial: 75,
            worktree_edits: true,
            sandbox_verified: true,
            ..ReadPolicy::default()
        };
        let dec = policy.classify_decision("p", "r", Some(&worktree), &benign);
        assert_eq!(
            (
                dec.action.primary.action_id.as_str(),
                dec.action.primary.level
            ),
            ("fs.write", Some(25)),
            "benign sh -c with positional args must classify as fs.write 25: {:?}",
            dec.action
        );
        assert!(policy.allows(Some(&worktree), &benign));

        // Real positional path outside the worktree MUST still hit the state-root fence.
        for escaping in [
            "sh -c \"cat > test/x.js <<'EOF'\nimport '../src/app.js'\nEOF\" name ../secret",
            "bash -c 'cat > a.js <<EOF\n../x\nEOF\ncat \"$1\"' _ ../secret",
        ] {
            let r = req("Bash", json!({ "command": escaping }));
            let entry = floor_entry(Some(&worktree), &r, &[], None, true, None, None, false);
            assert!(
                entry.as_ref().is_some_and(|e| e.refused),
                "escaping positional operand must stay refused: {escaping} -> {entry:?}"
            );
        }
    }
}
