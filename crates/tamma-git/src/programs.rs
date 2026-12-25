//! Which programs a repository's own settings may make Tamma's git start: none.
//!
//! Git starts programs its settings name: filters, hooks, an SSH command, credential helpers,
//! signing and diff programs. A folder that was copied or unpacked brings its own
//! `.git/config`, `config.worktree`, included files and hooks, so none of them is anyone's
//! choice. Every command of [`crate::runner::GitCmd`] goes through [`take_back`] first:
//!
//! * hooks don't run, except for a command that runs the project's hooks on purpose
//!   ([`crate::runner::GitCmd::hook_env`]);
//! * a command that only reads has every such setting switched off;
//! * a command whose result would be wrong without the program (a file staged or written
//!   without its filter, a connection without its SSH command) isn't started at all:
//!   [`GitError::RepositoryPrograms`].
//!
//! The person's own global and system settings stay as they are. Git LFS works when the
//! repository names it with its standard commands, run from where Tamma finds programs.
//!
//! The settings are read right before each command, by `git config --list`, which starts nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use tamma_core::process::GIT_OFF_ENV;

use crate::error::{GitError, Result};
use crate::runner::{split_nul, NULL_DEVICE};

/// Scopes that are the person's own, or the caller's `-c`. `unknown` is the file Apple ships
/// with its git (its keychain helper). Every other scope (`local`, `worktree`, and the files
/// they include) is the repository's: git never gives those another name.
const PERSON_SCOPES: &[&str] = &["system", "global", "command", "unknown"];

/// The most files followed through conditional includes.
const MAX_INCLUDES: usize = 64;

/// Commands that start no program, whatever the settings say, once nothing may be fetched.
const INERT: &[&str] = &[
    "config",
    "rev-parse",
    "merge-base",
    "for-each-ref",
    "check-ref-format",
    "var",
    "version",
];

/// Commands that write files through a filter, or store them through one.
const FILES: &[&str] = &[
    "add",
    "am",
    "apply",
    "archive",
    "checkout",
    "checkout-index",
    "cherry-pick",
    "clone",
    "merge",
    "mv",
    "pull",
    "rebase",
    "restore",
    "revert",
    "stage",
    "stash",
    "submodule",
    "switch",
    "update-index",
];

/// Commands that merge file contents, and so may need a merge driver.
const MERGES: &[&str] = &[
    "am",
    "apply",
    "checkout",
    "cherry-pick",
    "merge",
    "merge-tree",
    "pull",
    "rebase",
    "revert",
    "stash",
    "switch",
];

/// Commands that make commits or tags, and so may sign them.
const SIGNS: &[&str] = &[
    "am",
    "cherry-pick",
    "commit",
    "commit-tree",
    "merge",
    "pull",
    "rebase",
    "revert",
    "tag",
];

/// Commands that connect to a remote.
const CONNECTS: &[&str] = &[
    "clone",
    "fetch",
    "ls-remote",
    "pull",
    "push",
    "remote",
    "submodule",
];

/// Commands git knows that only read the repository or write refs, objects and the index as
/// they are. A command in no list here needs every program.
const READS: &[&str] = &[
    "blame",
    "branch",
    "bundle",
    "cat-file",
    "check-attr",
    "check-ignore",
    "clean",
    "commit",
    "commit-tree",
    "count-objects",
    "diff",
    "diff-files",
    "diff-index",
    "diff-tree",
    "for-each-ref",
    "fetch",
    "fsck",
    "gc",
    "grep",
    "hash-object",
    "init",
    "log",
    "ls-files",
    "ls-remote",
    "ls-tree",
    "merge-tree",
    "mktree",
    "name-rev",
    "push",
    "read-tree",
    "reflog",
    "remote",
    "reset",
    "rev-list",
    "rm",
    "shortlog",
    "show",
    "show-ref",
    "status",
    "symbolic-ref",
    "tag",
    "unpack-objects",
    "update-ref",
    "worktree",
    "write-tree",
];

/// Commands that take `--no-ext-diff` and `--no-textconv`.
const DIFFS: &[&str] = &[
    "diff",
    "diff-files",
    "diff-index",
    "diff-tree",
    "log",
    "show",
];

/// What a command needs a program for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Needs {
    files: bool,
    merges: bool,
    signs: bool,
    connects: bool,
}

/// `args` start at the git command.
fn needs(args: &[OsString]) -> Needs {
    let Some(sub) = args.first().map(|a| a.to_string_lossy()) else {
        return Needs::default();
    };
    let sub = sub.as_ref();
    let has = |names: &[&str]| args.iter().any(|a| names.iter().any(|n| a == n));
    let known = [INERT, FILES, READS]
        .iter()
        .any(|l| l.contains(&sub) || sub.starts_with('-'));
    let files = FILES.contains(&sub)
        || match sub {
            "commit" => commit_reads_files(args),
            "hash-object" => !has(&["--no-filters", "-t"]) || has(&["--path"]),
            "read-tree" => has(&["-u"]),
            "reset" => has(&["--hard", "--merge", "--keep", "-p", "--patch"]),
            "worktree" => args.get(1).is_some_and(|a| a == "add") && !has(&["--no-checkout"]),
            "cat-file" => has(&["--filters"]),
            _ => false,
        };
    Needs {
        files: files || !known,
        merges: MERGES.contains(&sub) || !known,
        signs: SIGNS.contains(&sub) || !known,
        connects: !known
            || CONNECTS.contains(&sub)
                && (sub != "remote" || has(&["update", "show", "prune", "set-head", "-f"])),
    }
}

/// Whether this `git commit` stages files itself (`-a`, `--only`, a path).
fn commit_reads_files(args: &[OsString]) -> bool {
    let args: Vec<String> = args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    crate::runner::commits_all(&args)
        || args.iter().any(|a| {
            matches!(
                a.as_str(),
                "-i" | "-o" | "-p" | "--include" | "--only" | "--patch"
            )
        })
        || args
            .iter()
            .position(|a| a == "--")
            .is_some_and(|at| at + 1 < args.len())
}

/// Whether a command starts no program as long as nothing may be fetched ([`Off::inert`]).
/// Reading a tree or a file by name can fetch it in a partial clone, so that isn't one.
fn inert(args: &[OsString]) -> bool {
    let Some(sub) = args.first() else { return true };
    INERT.iter().any(|i| sub == i)
        && !(sub == "rev-parse"
            && args.iter().any(|a| {
                let a = a.to_string_lossy();
                a.contains("^{tree}") || a.contains("^{blob}") || a.contains(':')
            }))
}

/// What a setting naming a program is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A filter driver, or a program Git LFS starts while it filters.
    Filter,
    Merge,
    Sign,
    /// SSH, a proxy, credentials, a remote's own programs.
    Connect,
    /// A protocol the repository allows. Set back, never a reason to stop.
    Protocol,
    /// `diff.<name>.command` and `textconv`: switched off by the command's own options (an empty
    /// one makes the whole diff fail).
    Diff,
    /// Hooks: the folder, or one named in the settings.
    HooksPath,
    Hook,
    /// Programs none of Tamma's commands needs.
    Other,
}

/// The program setting `key` is, as `git config --list` prints it (section and name in lower
/// case).
fn kind(key: &str) -> Option<Kind> {
    let (section, rest) = key.split_once('.')?;
    let (sub, name) = rest.rsplit_once('.').unwrap_or(("", rest));
    let has_sub = rest.contains('.');
    Some(match (section, name) {
        ("filter", "clean" | "smudge" | "process" | "required") if has_sub => Kind::Filter,
        ("lfs", "standalonetransferagent") => Kind::Filter,
        ("lfs", "path" | "args") if sub.starts_with("customtransfer.") => Kind::Filter,
        ("lfs", "clean" | "smudge") if sub.starts_with("extension.") => Kind::Filter,
        ("merge", "driver") if has_sub => Kind::Merge,
        ("gpg", "program" | "defaultkeycommand") => Kind::Sign,
        ("core", "sshcommand" | "gitproxy" | "askpass") => Kind::Connect,
        ("credential", "helper") => Kind::Connect,
        ("remote", "uploadpack" | "receivepack" | "vcs") if has_sub => Kind::Connect,
        ("protocol", "allow") => Kind::Protocol,
        ("diff", "command" | "textconv") if has_sub => Kind::Diff,
        ("core", "hookspath") => Kind::HooksPath,
        ("hook", _) => Kind::Hook,
        ("core", "alternaterefscommand")
        | ("sequence", "editor")
        | ("interactive", "difffilter") => Kind::Other,
        ("gc", "recentobjectshook") | ("uploadpack", "packobjectshook") => Kind::Other,
        ("trailer", "command" | "cmd") if has_sub => Kind::Other,
        _ => return None,
    })
}

/// Whether setting `key` (section and name in lower case, as git prints them) names a program
/// git, or Git LFS for it, may start. The one list for Tamma's own git ([`crate::runner`]) and
/// for the checks of an agent's git; a setting it doesn't know counts when its name is one git
/// gives to programs.
pub fn names_program(key: &str) -> bool {
    let Some((section, rest)) = key.split_once('.') else {
        return false;
    };
    if kind(key).is_some() {
        return !(section == "filter" && rest.ends_with(".required"));
    }
    let name = rest.rsplit('.').next().unwrap_or_default();
    match section {
        // Not programs, for all their names: what to do with a signature or a submodule's tools.
        "advice" | "color" | "receive" | "fsck" | "fetch" | "alias" => false,
        "difftool" | "mergetool" | "sendemail" | "guitool" | "browser" | "man" => true,
        "submodule" => name == "update",
        "pager" => true,
        "ssh" => name == "variant",
        _ => [
            "command",
            "cmd",
            "program",
            "helper",
            "driver",
            "editor",
            "pager",
            "browser",
            "hook",
            "hookspath",
            "textconv",
            "askpass",
            "agent",
            "exec",
        ]
        .iter()
        .any(|word| name.ends_with(word)),
    }
}

/// One setting, in the order git reads them.
#[derive(Debug, Clone)]
struct Setting {
    persons: bool,
    key: String,
    value: String,
}

/// What a command starts with so that no program of the repository's runs.
#[derive(Debug, Default)]
pub(crate) struct Off {
    /// Options before the command.
    pub args: Vec<String>,
    /// Options right after it.
    pub command_args: Vec<&'static str>,
    pub env: Vec<(String, String)>,
}

impl Off {
    /// Nothing may be fetched, so reading an object can't open a connection.
    pub(crate) fn no_fetch() -> Off {
        Off {
            env: vec![
                ("GIT_NO_LAZY_FETCH".into(), "1".into()),
                ("GIT_ALLOW_PROTOCOL".into(), String::new()),
            ],
            ..Off::default()
        }
    }

    /// Sets `key` for this command, after every file.
    fn set(&mut self, key: &str, value: &str) {
        // `--config-env` cuts at the last `=`, so a key holding `=` is named whole.
        let name = format!("{GIT_OFF_ENV}{}", self.env.len());
        self.args.push(format!("--config-env={key}={name}"));
        self.env.push((name, value.to_owned()));
    }
}

/// How one command must start. `command` is what follows git's own options; `runs_hooks`
/// says it runs the project's hooks on purpose. `list` runs `git config` with the arguments
/// it is given, in the command's folder and with its options. `lfs` finds Git LFS.
pub(crate) fn take_back(
    command: &[OsString],
    cwd: &Path,
    runs_hooks: bool,
    list: &dyn Fn(&[OsString]) -> Result<Vec<u8>>,
    lfs: &dyn Fn() -> Option<PathBuf>,
) -> Result<Off> {
    if inert(command) {
        return Ok(Off::no_fetch());
    }
    let settings = settings(cwd, list)?;
    overrides(&settings, needs(command), command, runs_hooks, lfs)
}

/// Every setting in effect in `cwd`, and every one a conditional include could bring: a new
/// checkout, or another branch, can meet a condition this folder doesn't.
fn settings(cwd: &Path, list: &dyn Fn(&[OsString]) -> Result<Vec<u8>>) -> Result<Vec<Setting>> {
    let args = |file: Option<&Path>| {
        let mut args: Vec<OsString> = vec!["config".into()];
        if let Some(file) = file {
            args.extend(["--file".into(), file.as_os_str().to_owned()]);
        }
        args.extend(
            [
                "--list",
                "--show-origin",
                "--show-scope",
                "--includes",
                "-z",
            ]
            .map(OsString::from),
        );
        args
    };
    let mut found = Vec::new();
    let mut waiting = Vec::new();
    let mut seen = BTreeSet::new();
    parse(&list(&args(None))?, None, cwd, &mut found, &mut waiting)?;
    while let Some(file) = waiting.pop() {
        if !file.is_file() || !seen.insert(file.clone()) {
            continue;
        }
        if seen.len() > MAX_INCLUDES {
            return Err(GitError::Conflict(
                "too many included settings files".into(),
            ));
        }
        parse(
            &list(&args(Some(&file)))?,
            Some(&file),
            cwd,
            &mut found,
            &mut waiting,
        )?;
    }
    Ok(found)
}

/// Reads one `git config --list --show-scope --show-origin -z`. `file`: the conditional
/// include it lists, which is the repository's.
fn parse(
    listing: &[u8],
    file: Option<&Path>,
    cwd: &Path,
    found: &mut Vec<Setting>,
    includes: &mut Vec<PathBuf>,
) -> Result<()> {
    let odd = || GitError::Conflict("unexpected git output".into());
    let mut records = split_nul(listing);
    while let Some(scope) = records.next() {
        if scope.is_empty() {
            continue;
        }
        let origin = records.next().ok_or_else(odd)?;
        let entry = records.next().ok_or_else(odd)?;
        let persons = file.is_none() && PERSON_SCOPES.iter().any(|s| s.as_bytes() == scope);
        let (key, value) = match entry.iter().position(|b| *b == b'\n') {
            Some(at) => (&entry[..at], &entry[at + 1..]),
            // A bare key is a boolean set to true.
            None => (entry, &b"true"[..]),
        };
        let lower = String::from_utf8_lossy(key).to_ascii_lowercase();
        let include = !persons && lower.starts_with("includeif.") && lower.ends_with(".path");
        if !include && kind(&lower).is_none() && !lower.ends_with(".gpgsign") {
            continue;
        }
        // Named back to git as it is, so it must be exact.
        let text = |b: &[u8]| {
            std::str::from_utf8(b)
                .map(str::to_owned)
                .map_err(|_| GitError::Conflict("a setting is not UTF-8".into()))
        };
        let (key, value) = (text(key)?, text(value)?);
        if include {
            includes.push(included(&value, origin, cwd)?);
        } else {
            found.push(Setting {
                persons,
                key,
                value,
            });
        }
    }
    Ok(())
}

/// The file an include names: from the folder of the file naming it.
fn included(value: &str, origin: &[u8], cwd: &Path) -> Result<PathBuf> {
    if let Some(rest) = value.strip_prefix("~/") {
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
        return home
            .map(|home| Path::new(&home).join(rest))
            .ok_or_else(|| GitError::Conflict("an included settings file has no home".into()));
    }
    if value.starts_with('~') || value.starts_with("%(") {
        return Err(GitError::Conflict(
            "an included settings file can't be found".into(),
        ));
    }
    let value = Path::new(value);
    if value.is_absolute() {
        return Ok(value.to_owned());
    }
    let origin = std::str::from_utf8(origin)
        .ok()
        .and_then(|o| o.strip_prefix("file:"))
        .map(Path::new)
        .ok_or_else(|| GitError::Conflict("an included settings file can't be found".into()))?;
    // Git names `.git/config` from the top of the checkout, which is `cwd` or above it.
    let origin = if origin.is_absolute() {
        origin.to_owned()
    } else {
        cwd.ancestors()
            .map(|dir| dir.join(origin))
            .find(|p| p.is_file())
            .ok_or_else(|| GitError::Conflict("an included settings file can't be found".into()))?
    };
    Ok(origin.parent().unwrap_or(cwd).join(value))
}

/// Git's own value for a program setting nobody set. Empty where git takes that for "none".
fn builtin(key: &str) -> &'static str {
    let name = key.rsplit('.').next().unwrap_or_default();
    match (key.split('.').next().unwrap_or_default(), name) {
        ("core", "sshcommand") => "ssh",
        ("gpg", "program") if key.starts_with("gpg.x509.") => "gpgsm",
        ("gpg", "program") if key.starts_with("gpg.ssh.") => "ssh-keygen",
        ("gpg", "program") => "gpg",
        ("remote", "uploadpack") => "git-upload-pack",
        ("remote", "receivepack") => "git-receive-pack",
        ("sequence", "editor") => "true",
        ("protocol", _) => match key {
            "protocol.ext.allow" => "never",
            "protocol.http.allow"
            | "protocol.https.allow"
            | "protocol.git.allow"
            | "protocol.ssh.allow" => "always",
            _ => "user",
        },
        _ => "",
    }
}

fn is_true(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "" | "false" | "no" | "off" | "0"
    )
}

/// The standard Git LFS commands, as `git lfs install` writes them.
fn lfs_arguments(key: &str, value: &str) -> Option<&'static str> {
    match (key, value) {
        ("filter.lfs.clean", "git-lfs clean -- %f") => Some("clean -- %f"),
        ("filter.lfs.smudge", "git-lfs smudge -- %f") => Some("smudge -- %f"),
        ("filter.lfs.process", "git-lfs filter-process") => Some("filter-process"),
        _ => None,
    }
}

/// `program` for the shell git starts a filter with.
fn quoted(program: &Path) -> Option<String> {
    let text = program.to_str()?.replace('\\', "/");
    (!text.contains(['\'', '%', '\n'])).then(|| format!("'{text}'"))
}

fn overrides(
    settings: &[Setting],
    needs: Needs,
    command: &[OsString],
    runs_hooks: bool,
    lfs: &dyn Fn() -> Option<PathBuf>,
) -> Result<Off> {
    let person_values = |key: &str| -> Vec<&str> {
        settings
            .iter()
            .filter(|s| s.persons && s.key == key)
            .map(|s| s.value.as_str())
            .collect()
    };
    // The repository's program settings: name → its values.
    let mut own: BTreeMap<&str, (Kind, Vec<&str>)> = BTreeMap::new();
    for s in settings.iter().filter(|s| !s.persons) {
        if let Some(kind) = kind(&s.key.to_ascii_lowercase()) {
            own.entry(&s.key)
                .or_insert((kind, Vec::new()))
                .1
                .push(&s.value);
        }
    }
    let sub = command.first().map(|a| a.to_string_lossy());
    let sub = sub.as_deref().unwrap_or_default();
    let asks_to_sign = command
        .iter()
        .any(|a| a == "-S" || a.to_string_lossy().starts_with("--gpg-sign"));
    let last = |key: &str| {
        settings
            .iter()
            .rev()
            .find(|s| s.key.eq_ignore_ascii_case(key))
            .is_some_and(|s| is_true(&s.value))
    };
    let signs = needs.signs
        && (asks_to_sign
            || sub != "commit-tree" && last("commit.gpgsign")
            || sub == "tag" && last("tag.gpgsign"));

    let mut off = Off::default();
    let mut stops = BTreeSet::new();
    let mut lfs_program: Option<Option<String>> = None;
    let mut helpers = false;
    let mut hooks_named: BTreeSet<&str> = BTreeSet::new();
    let mut diff_programs = false;
    for (key, (kind, values)) in &own {
        let key = *key;
        let lower = key.to_ascii_lowercase();
        let theirs = person_values(key);
        // The same as the person's own: theirs to run.
        let same = !theirs.is_empty() && values.iter().all(|v| Some(v) == theirs.last());
        let mut stop = |needed: bool| {
            let switched_off = match kind {
                Kind::Filter if lower.ends_with(".required") => true,
                _ => values.iter().all(|v| v.trim().is_empty()),
            };
            if needed && !same && !switched_off {
                stops.insert(lower.clone());
            }
        };
        match kind {
            Kind::Filter => {
                let standard = values
                    .iter()
                    .map(|v| lfs_arguments(key, v))
                    .collect::<Option<Vec<_>>>()
                    .and_then(|a| a.last().copied());
                let program = standard.filter(|_| !same).and_then(|arguments| {
                    lfs_program
                        .get_or_insert_with(|| lfs().as_deref().and_then(quoted))
                        .as_ref()
                        .map(|p| format!("{p} {arguments}"))
                });
                match program {
                    Some(program) => off.set(key, &program),
                    None if key == "filter.lfs.required" => {
                        // Goes with whichever Git LFS runs; with none, the command stops.
                        off.set(
                            key,
                            if is_true(values.last().unwrap_or(&"")) {
                                "true"
                            } else {
                                "false"
                            },
                        );
                    }
                    None => {
                        stop(needs.files);
                        off.set(key, theirs.last().copied().unwrap_or_default());
                    }
                }
            }
            Kind::Merge => {
                stop(needs.merges);
                off.set(key, theirs.last().copied().unwrap_or_default());
            }
            Kind::Sign => {
                stop(signs);
                off.set(key, theirs.last().copied().unwrap_or(builtin(&lower)));
            }
            Kind::Connect => {
                stop(needs.connects);
                if lower.ends_with(".helper") {
                    helpers = true;
                } else if lower == "core.gitproxy" {
                    // A list git can't empty: this replaces it.
                    off.env.push(("GIT_PROXY_COMMAND".into(), String::new()));
                } else {
                    off.set(key, theirs.last().copied().unwrap_or(builtin(&lower)));
                }
            }
            Kind::Protocol => {
                off.set(key, theirs.last().copied().unwrap_or(builtin(&lower)));
                if lower == "protocol.allow" && person_values("protocol.ext.allow").is_empty() {
                    off.set("protocol.ext.allow", "never");
                }
            }
            Kind::Diff => diff_programs = true,
            Kind::HooksPath => {}
            Kind::Hook => {
                if let Some((name, _)) = key
                    .split_once('.')
                    .and_then(|(_, rest)| rest.rsplit_once('.'))
                {
                    hooks_named.insert(name);
                }
            }
            Kind::Other if lower == "gc.recentobjectshook" => {
                // A list git can't empty. Only its own cleaning up runs it.
                off.set("gc.auto", "0");
                off.set("maintenance.auto", "false");
            }
            Kind::Other => off.set(key, theirs.last().copied().unwrap_or(builtin(&lower))),
        }
    }
    if !stops.is_empty() {
        return Err(GitError::RepositoryPrograms(stops.into_iter().collect()));
    }
    if helpers {
        // One empty value drops every helper; then the person's, in their order.
        off.set("credential.helper", "");
        for s in settings.iter().filter(|s| s.persons) {
            let lower = s.key.to_ascii_lowercase();
            if lower.starts_with("credential.") && lower.ends_with(".helper") {
                off.set(&s.key, &s.value);
            }
        }
    }
    if DIFFS.contains(&sub) {
        off.command_args.push("--no-ext-diff");
        if diff_programs {
            off.command_args.push("--no-textconv");
        }
    }
    if !runs_hooks {
        // Their own folder, unless it is one inside whatever checkout git runs in.
        let theirs = person_values("core.hooksPath")
            .last()
            .copied()
            .or(person_values("core.hookspath").last().copied())
            .filter(|p| p.starts_with("~/") || Path::new(p).is_absolute());
        off.set("core.hooksPath", theirs.unwrap_or(NULL_DEVICE));
        for name in hooks_named {
            off.set(&format!("hook.{name}.enabled"), "false");
        }
    }
    // A submodule has settings of its own.
    off.set("submodule.recurse", "false");
    off.set("fetch.recurseSubmodules", "false");
    Ok(off)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `git config --list --show-scope --show-origin -z`.
    fn listing(records: &[(&str, &str)]) -> Vec<u8> {
        records
            .iter()
            .flat_map(|(scope, entry)| format!("{scope}\0file:/x\0{entry}\0").into_bytes())
            .collect()
    }

    /// The settings `command` is started with.
    fn started(command: &[&str], records: &[(&str, &str)]) -> Result<Vec<(String, String)>> {
        let command: Vec<OsString> = command.iter().map(OsString::from).collect();
        let off = take_back(
            &command,
            Path::new("/"),
            true,
            &|_| Ok(listing(records)),
            &|| Some(PathBuf::from("/opt/tools/git-lfs")),
        )?;
        Ok(off
            .args
            .iter()
            .map(|a| {
                let (key, name) = a
                    .strip_prefix("--config-env=")
                    .and_then(|a| a.rsplit_once('='))
                    .unwrap();
                let value = off.env.iter().find(|(k, _)| k == name).unwrap();
                (key.to_owned(), value.1.clone())
            })
            .filter(|(key, _)| {
                !key.to_lowercase().ends_with("recursesubmodules") && key != "submodule.recurse"
            })
            .collect())
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn a_read_goes_on_with_the_persons_value_or_none() {
        for (key, none) in [
            ("filter.x.clean", ""),
            ("filter.X=y.process", ""),
            ("filter.x.required", ""),
            ("merge.x.driver", ""),
            ("lfs.customtransfer.x.path", ""),
            ("lfs.customtransfer.x.args", ""),
            ("lfs.standalonetransferagent", ""),
            ("lfs.extension.x.smudge", ""),
            ("core.askpass", ""),
            ("core.sshcommand", "ssh"),
            ("gpg.program", "gpg"),
            ("gpg.ssh.program", "ssh-keygen"),
            ("remote.o.uploadpack", "git-upload-pack"),
            ("protocol.foo.allow", "user"),
            ("protocol.ext.allow", "never"),
        ] {
            for scope in ["local", "worktree", "submodule"] {
                let repo = (scope, &*format!("{key}\nrepo"));
                assert_eq!(
                    started(&["status"], &[repo]).unwrap(),
                    pairs(&[(key, none)])
                );
                let theirs = ("global", &*format!("{key}\nmine"));
                assert_eq!(
                    started(&["status"], &[theirs, repo]).unwrap(),
                    pairs(&[(key, "mine")])
                );
                assert_eq!(started(&["status"], &[theirs]).unwrap(), []);
            }
        }
        for key in [
            "lfs.url",
            "user.name",
            "remote.o.url",
            "lfs.customtransfer.x.concurrent",
        ] {
            assert_eq!(
                started(&["status"], &[("local", &format!("{key}\nrepo"))]).unwrap(),
                []
            );
        }
    }

    #[test]
    fn a_step_stops_only_for_the_programs_it_needs() {
        for (key, needing, not) in [
            ("filter.x.clean", &["add", "."][..], &["status"][..]),
            (
                "filter.x.smudge",
                &["worktree", "add", "p"],
                &["worktree", "list"],
            ),
            ("filter.x.smudge", &["reset", "--hard"], &["reset"]),
            (
                "filter.x.clean",
                &["commit", "-am", "m"],
                &["commit", "-m", "-a"],
            ),
            (
                "filter.x.clean",
                &["commit", "-m", "m", "--", "p"],
                &["commit", "-F", "-"],
            ),
            (
                "filter.x.smudge",
                &["read-tree", "--reset", "-u", "t"],
                &["read-tree", "t"],
            ),
            ("filter.x.clean", &["some-new-command"], &["ls-files"]),
            ("lfs.extension.x.clean", &["add", "."], &["diff"]),
            (
                "merge.x.driver",
                &["merge-tree", "a", "b"],
                &["worktree", "add", "p"],
            ),
            ("core.sshcommand", &["fetch", "o"], &["log"]),
            ("core.gitproxy", &["ls-remote", "o"], &["log"]),
            (
                "credential.https://x.helper",
                &["push", "o"],
                &["remote", "get-url", "o"],
            ),
            ("remote.o.vcs", &["fetch", "o"], &["add", "."]),
            ("gpg.program", &["commit", "-S"], &["commit"]),
        ] {
            let repo = [("local", &*format!("{key}\nrepo"))];
            assert!(
                matches!(started(needing, &repo), Err(GitError::RepositoryPrograms(n)) if n == [key]),
                "{needing:?}"
            );
            assert!(started(not, &repo).is_ok(), "{not:?}");
        }
        let signing = [
            ("local", "gpg.program\nrepo"),
            ("global", "commit.gpgsign\ntrue"),
        ];
        assert!(started(&["commit"], &signing).is_err());
        let off = [signing[0], signing[1], ("command", "commit.gpgsign\nfalse")];
        assert!(started(&["commit"], &off).is_ok());
    }

    #[test]
    fn an_unknown_setting_that_names_a_program_counts() {
        for key in [
            "filter.x.clean",
            "hook.a.command",
            "gpg.ssh.defaultkeycommand",
            "gc.recentobjectshook",
            "lfs.customtransfer.x.path",
            "new.section.somecommand",
            "core.newhelper",
            "submodule.a.update",
            "browser.x.cmd",
        ] {
            assert!(names_program(key), "{key}");
        }
        for key in [
            "core.quotepath",
            "core.bare",
            "branch.main.remote",
            "branch.main.vscode-merge-base",
            "remote.origin.url",
            "remote.origin.fetch",
            "submodule.a.url",
            "submodule.active",
            "user.name",
            "lfs.repositoryformatversion",
            "filter.lfs.required",
            "extensions.worktreeconfig",
        ] {
            assert!(!names_program(key), "{key}");
        }
    }

    #[test]
    fn helpers_are_reset_and_the_persons_set_again_in_order() {
        assert_eq!(
            started(
                &["log"],
                &[
                    ("unknown", "credential.helper\nosxkeychain"),
                    ("global", "credential.https://x.example.helper\nmine-x"),
                    ("local", "credential.https://x.example.helper\nrepo-x"),
                    ("local", "credential.helper\nrepo"),
                ]
            )
            .unwrap(),
            pairs(&[
                ("credential.helper", ""),
                ("credential.helper", "osxkeychain"),
                ("credential.https://x.example.helper", "mine-x"),
            ])
        );
        // Apple's own file is not the repository's.
        assert_eq!(
            started(&["fetch"], &[("unknown", "credential.helper\nk")]).unwrap(),
            []
        );
    }

    /// `git lfs install --local`: only its exact commands, run from where Tamma finds programs.
    #[test]
    fn standard_git_lfs_in_the_repository_works() {
        let local = [
            ("local", "filter.lfs.clean\ngit-lfs clean -- %f"),
            ("local", "filter.lfs.smudge\ngit-lfs smudge -- %f"),
            ("local", "filter.lfs.process\ngit-lfs filter-process"),
            ("local", "filter.lfs.required\ntrue"),
        ];
        assert_eq!(
            started(&["add", "."], &local).unwrap(),
            pairs(&[
                ("filter.lfs.clean", "'/opt/tools/git-lfs' clean -- %f"),
                ("filter.lfs.process", "'/opt/tools/git-lfs' filter-process"),
                ("filter.lfs.required", "true"),
                ("filter.lfs.smudge", "'/opt/tools/git-lfs' smudge -- %f"),
            ])
        );
        for other in [
            "filter.lfs.clean\ngit-lfs clean -- %f; x",
            "filter.lfs.clean\n./git-lfs clean -- %f",
            "filter.lfs.smudge\ngit-lfs clean -- %f",
            "filter.other.clean\ngit-lfs clean -- %f",
        ] {
            assert!(
                started(&["add", "."], &[local[0], ("local", other)]).is_err(),
                "{other}"
            );
        }
        // Not installed: nothing is saved without it.
        let none = take_back(
            &["add".into()],
            Path::new("/"),
            false,
            &|_| Ok(listing(&local)),
            &|| None,
        );
        assert!(matches!(none, Err(GitError::RepositoryPrograms(n)) if n.len() == 3));
    }

    #[test]
    fn settings_that_cannot_be_read_stop_the_command() {
        let run = |out: &'static [u8]| {
            take_back(
                &["status".into()],
                Path::new("/"),
                false,
                &|_| Ok(out.to_vec()),
                &|| None,
            )
        };
        assert!(run(b"local\0").is_err());
        assert!(run(b"local\0file:/x\0filter.\xff.clean\nx\0").is_err());
        assert!(run(b"local\0file:/x\0includeif.gitdir:x.path\n~else/x\0").is_err());
        assert!(run(b"").is_ok());
    }
}
