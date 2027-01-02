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
//! The person can say, on the project's page, to use exactly the programs that are named
//! ([`crate::program_answers`]): those settings then stay as they are.
//!
//! The settings are read right before each command, by `git config --list`, which starts nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use tamma_core::process::GIT_OFF_ENV;

use crate::error::{GitError, Result};
use crate::program_answers::{self as answers, Program, Question, When};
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
    // The new repository has settings of its own; this folder's filters don't run in it.
    "clone",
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
    let entries_only = sub == "stash" && args.get(1).is_some_and(|a| a == "list" || a == "drop");
    let known = [INERT, FILES, READS]
        .iter()
        .any(|l| l.contains(&sub) || sub.starts_with('-'));
    // `add -N` only notes a new file's name: nothing is stored.
    let names_only =
        sub == "add" && has(&["-N", "--intent-to-add"]) && !has(&["-A", "--all", "-u", "--update"]);
    let files = FILES.contains(&sub) && !names_only && !entries_only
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
        merges: MERGES.contains(&sub) && !entries_only || !known,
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
    /// The file it is in, as git names it.
    from: String,
    /// What it names, or what else is in effect, can't be told.
    unread: bool,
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
    let needs = needs(command);
    let signs = signs(&settings, command);
    let asked = asked(&settings, signs || could_sign(&settings), lfs);
    let mut used = BTreeSet::new();
    if !asked.programs.is_empty() {
        let folders = answers::folders(list)?;
        let stops = stops(&asked, needs, signs);
        // A read nobody said yes to needs no look at the files.
        if !stops.is_empty() || answers::may_use(&folders.common, &asked) {
            let question = with_files(asked, &folders, command, needs.files, list)?;
            if answers::used(&folders.common, &question) {
                used = question.programs.into_iter().map(|p| p.setting).collect();
            } else if !stops.is_empty() {
                answers::ask(&folders.common, &question);
                return Err(GitError::RepositoryPrograms(stops.into_iter().collect()));
            }
        }
    }
    Ok(overrides(&settings, command, runs_hooks, &used, lfs))
}

/// Where a project stands: what its own settings name, and what the person said.
pub(crate) fn standing(
    cwd: &Path,
    list: &dyn Fn(&[OsString]) -> Result<Vec<u8>>,
    lfs: &dyn Fn() -> Option<PathBuf>,
    answer: Option<(&str, answers::Answer)>,
) -> Result<answers::Standing> {
    let settings = settings(cwd, list)?;
    let asked = asked(&settings, could_sign(&settings), lfs);
    let folders = answers::folders(list)?;
    let question = if asked.programs.is_empty() {
        None
    } else {
        // As a new working copy would meet them.
        let command = ["worktree", "add"].map(OsString::from);
        Some(with_files(asked, &folders, &command, true, list)?)
    };
    match answer {
        Some((fingerprint, answer)) => {
            answers::answer(&folders.common, question.as_ref(), fingerprint, answer)
        }
        None => Ok(answers::standing(&folders.common, question.as_ref())),
    }
}

/// Stops before any work is made when the project names programs the person didn't say yes to,
/// and leaves them the question.
pub(crate) fn ready(
    cwd: &Path,
    list: &dyn Fn(&[OsString]) -> Result<Vec<u8>>,
    lfs: &dyn Fn() -> Option<PathBuf>,
) -> Result<()> {
    // Started again, an unreadable version an earlier step met is looked at anew.
    let common = answers::folders(list)?.common;
    answers::forget_unread(&common);
    let standing = standing(cwd, list, lfs, None)?;
    match standing.question {
        Some(question) if standing.state != answers::State::Used => {
            answers::ask(&common, &question);
            let names = question.programs.iter();
            let names: BTreeSet<_> = names.map(|p| p.setting.to_ascii_lowercase()).collect();
            Err(GitError::RepositoryPrograms(names.into_iter().collect()))
        }
        _ => Ok(()),
    }
}

/// `asked` with the project's files its programs run.
fn with_files(
    mut asked: Question,
    folders: &answers::Folders,
    command: &[OsString],
    writes: bool,
    list: &dyn Fn(&[OsString]) -> Result<Vec<u8>>,
) -> Result<Question> {
    answers::add_files(&mut asked, folders, command, writes, list)?;
    Ok(asked)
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
            found.push(Setting {
                persons: false,
                key: "includeif".into(),
                value: format!("{MAX_INCLUDES}+"),
                from: file.to_string_lossy().into_owned(),
                unread: true,
            });
            break;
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
        let from = String::from_utf8_lossy(origin);
        let from = from.strip_prefix("file:").unwrap_or(&from).to_owned();
        // Named back to git as it is, so it must be exact.
        let exact = std::str::from_utf8(key).is_ok() && std::str::from_utf8(value).is_ok();
        let mut setting = Setting {
            persons,
            key: String::from_utf8_lossy(key).into_owned(),
            value: String::from_utf8_lossy(value).into_owned(),
            from,
            unread: !exact,
        };
        if include && exact {
            match included(&setting.value, origin, cwd) {
                Some(file) => {
                    includes.push(file);
                    continue;
                }
                None => setting.unread = true,
            }
        }
        // The person's own setting git reads and Tamma can't: theirs, and it stays.
        if !(persons && setting.unread) {
            found.push(setting);
        }
    }
    Ok(())
}

/// The file an include names, from the folder of the file naming it. `None`: it can't be told.
fn included(value: &str, origin: &[u8], cwd: &Path) -> Option<PathBuf> {
    if let Some(rest) = value.strip_prefix("~/") {
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })?;
        return Some(Path::new(&home).join(rest));
    }
    if value.starts_with('~') || value.starts_with("%(") {
        return None;
    }
    let value = Path::new(value);
    if value.is_absolute() {
        return Some(value.to_owned());
    }
    let origin = Path::new(std::str::from_utf8(origin).ok()?.strip_prefix("file:")?);
    // Git names `.git/config` from the top of the checkout, which is `cwd` or above it.
    let origin = if origin.is_absolute() {
        origin.to_owned()
    } else {
        cwd.ancestors()
            .map(|dir| dir.join(origin))
            .find(|p| p.is_file())?
    };
    Some(origin.parent().unwrap_or(cwd).join(value))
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

/// Whether `key` (as `git config --list` prints it) is a Git LFS setting that names a helper
/// program (`lfs.standalonetransferagent`, `lfs.customtransfer.*.path|args`, or
/// `lfs.extension.*.clean|smudge`).
pub(crate) fn is_lfs_program_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    let Some((section, rest)) = lower.split_once('.') else {
        return false;
    };
    if section != "lfs" {
        return false;
    }
    let (sub, name) = rest.rsplit_once('.').unwrap_or(("", rest));
    match name {
        "standalonetransferagent" => sub.is_empty(),
        "path" | "args" => sub.starts_with("customtransfer."),
        "clean" | "smudge" => sub.starts_with("extension."),
        _ => false,
    }
}

/// Whether a repository-scoped `filter.lfs.*` setting and every one of its values match the
/// standard `git lfs install` setup (`git-lfs clean -- %f`, `git-lfs smudge -- %f`,
/// `git-lfs filter-process`, or a boolean `filter.lfs.required`).
pub(crate) fn is_standard_lfs_setting(key: &str, values: &[String]) -> bool {
    if values.is_empty() {
        return false;
    }
    if key == "filter.lfs.required" {
        return values.iter().all(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "" | "true" | "false" | "yes" | "no" | "on" | "off" | "1" | "0"
            )
        });
    }
    values.iter().all(|v| lfs_arguments(key, v).is_some())
}

/// `program` for the shell git starts a filter with.
fn quoted(program: &Path) -> Option<String> {
    let text = program.to_str()?.replace('\\', "/");
    (!text.contains(['\'', '%', '\n'])).then(|| format!("'{text}'"))
}

/// The person's own values of `key`, in their order.
fn person_values<'a>(settings: &'a [Setting], key: &str) -> Vec<&'a str> {
    settings
        .iter()
        .filter(|s| s.persons && s.key == key)
        .map(|s| s.value.as_str())
        .collect()
}

/// The repository's program settings: name → its values.
fn repositorys(settings: &[Setting]) -> BTreeMap<&str, (Kind, Vec<&str>)> {
    let mut own: BTreeMap<&str, (Kind, Vec<&str>)> = BTreeMap::new();
    for s in settings.iter().filter(|s| !s.persons && !s.unread) {
        if let Some(kind) = kind(&s.key.to_ascii_lowercase()) {
            own.entry(&s.key)
                .or_insert((kind, Vec::new()))
                .1
                .push(&s.value);
        }
    }
    own
}

/// The repository's values are the person's own: theirs to run.
fn same_as_theirs(settings: &[Setting], key: &str, values: &[&str]) -> bool {
    let theirs = person_values(settings, key);
    !theirs.is_empty() && values.iter().all(|v| Some(v) == theirs.last())
}

/// What `git-lfs` is started with, when every value is one of its standard commands.
fn standard_lfs(key: &str, values: &[&str]) -> Option<&'static str> {
    values
        .iter()
        .map(|v| lfs_arguments(key, v))
        .collect::<Option<Vec<_>>>()
        .and_then(|a| a.last().copied())
}

/// The programs only the person can say yes to. The project's files are filled in later.
/// `signs`: this command signs, or one could.
fn asked(settings: &[Setting], signs: bool, lfs: &dyn Fn() -> Option<PathBuf>) -> Question {
    let mut asked = Question::default();
    let mut lfs_found = None;
    let mut keys = BTreeSet::new();
    for (key, (kind, values)) in repositorys(settings) {
        let when = match kind {
            Kind::Filter if key.to_ascii_lowercase().ends_with(".required") => continue,
            Kind::Filter => When::Files,
            Kind::Merge => When::Merge,
            Kind::Sign if signs => When::Sign,
            Kind::Connect => When::Connect,
            _ => continue,
        };
        if same_as_theirs(settings, key, &values) {
            continue;
        }
        let missing = standard_lfs(key, &values).is_some();
        if missing && *lfs_found.get_or_insert_with(|| lfs().as_deref().and_then(quoted).is_some())
        {
            continue;
        }
        for value in values.iter().filter(|v| !v.trim().is_empty()) {
            keys.insert(key);
            asked.programs.insert(Program {
                setting: key.to_owned(),
                value: (*value).to_owned(),
                when,
                missing,
            });
        }
    }
    for s in settings.iter().filter(|s| s.unread) {
        asked.programs.insert(Program {
            setting: s.key.clone(),
            value: s.value.clone(),
            when: When::Unknown,
            missing: false,
        });
    }
    asked.named_in = settings
        .iter()
        .filter(|s| !s.persons && (s.unread || keys.contains(s.key.as_str())))
        .map(|s| s.from.clone())
        .collect();
    asked
}

/// Whether a setting makes some command sign.
fn could_sign(settings: &[Setting]) -> bool {
    settings
        .iter()
        .any(|s| s.key.to_ascii_lowercase().ends_with(".gpgsign") && is_true(&s.value))
}

/// Whether `command` signs.
fn signs(settings: &[Setting], command: &[OsString]) -> bool {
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
    asks_to_sign
        || sub != "commit-tree" && last("commit.gpgsign")
        || sub == "tag" && last("tag.gpgsign")
}

/// A folder of hooks that can't be: git looks for `<it>/<hook>`. On Windows `NUL/<hook>` can be
/// a real folder a project brought, so it is under a file there: this program's own.
pub fn no_hooks() -> String {
    if cfg!(windows) {
        if let Some(program) = std::env::current_exe()
            .ok()
            .and_then(|p| Some(p.to_str()?.replace('\\', "/")))
        {
            return program;
        }
    }
    NULL_DEVICE.to_owned()
}

/// The settings a command with these `needs` can't go on without.
fn stops(question: &Question, needs: Needs, signs: bool) -> BTreeSet<String> {
    let needed = |p: &&Program| match p.when {
        When::Files => needs.files,
        When::Merge => needs.merges,
        When::Sign => needs.signs && signs,
        When::Connect => needs.connects,
        When::Unknown => true,
    };
    let named = question.programs.iter().filter(needed);
    named.map(|p| p.setting.to_ascii_lowercase()).collect()
}

/// `used`: the settings the person was shown and said to use. Only those stay.
fn overrides(
    settings: &[Setting],
    command: &[OsString],
    runs_hooks: bool,
    used: &BTreeSet<String>,
    lfs: &dyn Fn() -> Option<PathBuf>,
) -> Off {
    let own = repositorys(settings);
    let person_values = |key: &str| person_values(settings, key);
    let sub = command.first().map(|a| a.to_string_lossy());
    let sub = sub.as_deref().unwrap_or_default();

    let mut off = Off::default();
    let mut lfs_program: Option<Option<String>> = None;
    let mut helpers = false;
    let mut hooks_named: BTreeSet<&str> = BTreeSet::new();
    let mut diff_programs = false;
    for (key, (kind, values)) in &own {
        let key = *key;
        let lower = key.to_ascii_lowercase();
        let theirs = person_values(key);
        let same = same_as_theirs(settings, key, values);
        match kind {
            Kind::Filter => {
                let filter = key.rsplit_once('.').map(|k| k.0);
                let program = standard_lfs(key, values)
                    .filter(|_| !same)
                    .and_then(|arguments| {
                        lfs_program
                            .get_or_insert_with(|| lfs().as_deref().and_then(quoted))
                            .as_ref()
                            .map(|p| format!("{p} {arguments}"))
                    });
                match program {
                    Some(program) => off.set(key, &program),
                    None if used.contains(key) => {}
                    // Goes with the programs of its filter.
                    None if lower.ends_with(".required")
                        && used
                            .iter()
                            .any(|u| u.rsplit_once('.').map(|u| u.0) == filter) => {}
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
                        off.set(key, theirs.last().copied().unwrap_or_default());
                    }
                }
            }
            Kind::Merge | Kind::Sign | Kind::Connect if used.contains(key) => {}
            Kind::Merge => {
                off.set(key, theirs.last().copied().unwrap_or_default());
            }
            Kind::Sign => {
                off.set(key, theirs.last().copied().unwrap_or(builtin(&lower)));
            }
            Kind::Connect => {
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
    if helpers {
        // One empty value drops every helper; then the person's, and those they said to use, in
        // their order.
        off.set("credential.helper", "");
        for s in settings
            .iter()
            .filter(|s| s.persons || used.contains(&s.key))
        {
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
            .filter(|p| {
                p.starts_with("~/")
                    || Path::new(p).is_absolute()
                    || cfg!(windows) && answers::shell_drive(p).is_some()
            });
        off.set("core.hooksPath", theirs.unwrap_or(&no_hooks()));
        for name in hooks_named {
            off.set(&format!("hook.{name}.enabled"), "false");
        }
    }
    // A submodule has settings of its own.
    off.set("submodule.recurse", "false");
    off.set("fetch.recurseSubmodules", "false");
    off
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

    /// What a repository without files answers.
    fn answered(args: &[OsString], settings: Vec<u8>) -> Vec<u8> {
        match args[0].to_str().unwrap() {
            "config" => settings,
            "rev-parse" if args[1] == "--path-format=absolute" => b"/\n/\n".to_vec(),
            _ => Vec::new(),
        }
    }

    /// The settings `command` is started with.
    fn started(command: &[&str], records: &[(&str, &str)]) -> Result<Vec<(String, String)>> {
        let command: Vec<OsString> = command.iter().map(OsString::from).collect();
        let off = take_back(
            &command,
            Path::new("/"),
            true,
            &|args| Ok(answered(args, listing(records))),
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
            ("filter.x.clean", &["add", "p"], &["add", "-N", "p"]),
            ("filter.x.clean", &["stash", "push"], &["stash", "list"]),
            ("merge.x.driver", &["stash", "pop"], &["stash", "drop"]),
            ("filter.x.smudge", &["checkout", "b"], &["clone", "u", "p"]),
            ("core.sshcommand", &["clone", "u", "p"], &["stash", "drop"]),
            (
                "filter.x.clean",
                &["add", "-N", "-A"],
                &["add", "--intent-to-add", "p"],
            ),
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
            &|args| Ok(answered(args, listing(&local))),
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
                &|args| Ok(answered(args, out.to_vec())),
                &|| None,
            )
        };
        assert!(run(b"local\0").is_err());
        assert!(run(b"local\0file:/x\0filter.\xff.clean\nx\0").is_err());
        assert!(run(b"local\0file:/x\0includeif.gitdir:x.path\n~else/x\0").is_err());
        assert!(run(b"").is_ok());
    }
}
