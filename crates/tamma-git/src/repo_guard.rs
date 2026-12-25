//! What an agent's checkout may make git run (`git-commit-push`).
//!
//! Git starts programs its settings name: an SSH command, a credential helper, a signing
//! program, a remote's upload-pack or receive-pack, a proxy, filter drivers, and more. An agent
//! that can write its checkout's own settings (`.git/config`, `config.worktree`, a file they
//! include), or point the checkout at another git folder (`.git` as a file naming one), could
//! have Tamma run any of them outside a sandbox, before anyone is asked. So before a commit or
//! a network command, [`guard`] checks:
//!
//! * the checkout's git folder and common git folder are the ones recorded when the agent's
//!   checkout was made ([`RepoState`]); without a record, the plain layout: `<checkout>/.git` a
//!   real folder, or a linked worktree of the original checkout;
//! * repository and worktree transport settings match the recorded setup, and other
//!   [`guarded`] settings use only recorded values.
//!
//! Anything else fails (fail closed). The git it returns starts every command with
//! [`SAFE_OPTIONS`] and every filter driver switched off. The person's own global and system
//! settings stay in effect.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use serde::{Deserialize, Serialize};

use crate::error::{GitError, Result};
use crate::runner::{split_nul, Git, EMPTY_ENV};

/// `-c` options for every guarded command: only the usual transports (no `ext::`, no
/// `<helper>::` remote helpers), no alternate-refs command, no file-system monitor program,
/// and no automatic maintenance (a `git commit` would otherwise start `git maintenance run
/// --auto`, whose repack runs `gc.recentObjectsHook`).
///
/// Settings git reads as lists (`core.gitProxy`, `gc.recentObjectsHook`) can't be emptied
/// with `-c`: an empty value is one more entry, not a reset. Those are refused instead: in the
/// checkout's own settings by [`guard`], and for a `git://` push URL by
/// [`crate::hygiene::push_target`].
pub const SAFE_OPTIONS: &[&str] = &[
    "--no-replace-objects",
    "-c",
    "core.useReplaceRefs=false",
    "-c",
    "protocol.allow=never",
    "-c",
    "protocol.https.allow=always",
    "-c",
    "protocol.http.allow=always",
    "-c",
    "protocol.ssh.allow=always",
    "-c",
    "protocol.git.allow=always",
    "-c",
    "protocol.file.allow=always",
    "-c",
    "protocol.ext.allow=never",
    "-c",
    "core.alternateRefsCommand=",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "gc.auto=0",
    "-c",
    "maintenance.auto=false",
];

/// The checkout's git folders and guarded settings when the agent's checkout was made.
/// Local only (kept with the hook baseline in the threads database).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoState {
    pub git_dir: String,
    pub common_dir: String,
    /// Guarded settings in the repository's and worktree's own settings: key → values.
    #[serde(default)]
    pub settings: BTreeMap<String, Vec<String>>,
}

/// Settings where removing a value can also change which endpoint Git reaches.
fn transport_setting(key: &str) -> bool {
    let (section, rest) = key.split_once('.').unwrap_or_default();
    let (name, has_sub) = rest
        .rsplit_once('.')
        .map_or((rest, false), |(_, name)| (name, true));
    match section {
        "remote" => has_sub && matches!(name, "url" | "pushurl" | "proxy"),
        "branch" => has_sub && name == "remote",
        "http" => matches!(name, "proxy" | "sslverify" | "extraheader"),
        "protocol" => key == "protocol.version",
        "ssh" => key == "ssh.variant",
        "url" => has_sub && matches!(name, "insteadof" | "pushinsteadof"),
        _ => false,
    }
}

/// Whether `key` (as `git config --list` prints it) controls program execution,
/// repository layout, or the settings and endpoints used for transport.
pub fn guarded(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    let section = key.split('.').next().unwrap_or_default();
    let name = key.rsplit('.').next().unwrap_or_default();
    let has_sub = key.matches('.').count() >= 2;
    if transport_setting(&key) {
        return true;
    }
    match section {
        "core" => matches!(
            name,
            "sshcommand"
                | "gitproxy"
                | "hookspath"
                | "worktree"
                | "alternaterefscommand"
                | "askpass"
                | "fsmonitor"
        ),
        "credential" => name == "helper",
        "gpg" => matches!(name, "program" | "defaultkeycommand"),
        "commit" | "push" | "tag" => name == "gpgsign",
        "remote" => has_sub && matches!(name, "uploadpack" | "receivepack" | "vcs"),
        "protocol" => name == "allow",
        "filter" | "include" | "includeif" => true,
        "diff" => (has_sub && matches!(name, "command" | "textconv")) || key == "diff.external",
        "merge" => has_sub && name == "driver",
        "uploadpack" => name == "packobjectshook",
        "gc" => name == "recentobjectshook",
        // Hooks named in settings (newer git): not covered by `core.hooksPath`.
        "hook" => true,
        "trailer" => has_sub && matches!(name, "command" | "cmd"),
        _ => false,
    }
}

/// A guarded setting whose value starts nothing: signing switched off, a transport refused.
fn harmless(key: &str, value: &str) -> bool {
    let key = key.to_ascii_lowercase();
    let value = value.trim().to_ascii_lowercase();
    (key.ends_with(".gpgsign") && matches!(value.as_str(), "false" | "no" | "off" | "0"))
        || (key.starts_with("protocol.") && key.ends_with(".allow") && value == "never")
        || (key == "core.fsmonitor" && matches!(value.as_str(), "false" | "no" | "off" | "0"))
}

/// The checkout's git folder and common git folder, canonical.
fn dirs(git: &Git, checkout: &Path) -> Result<(PathBuf, PathBuf)> {
    let out = git
        .cmd(checkout)
        .args([
            "rev-parse",
            "--path-format=absolute",
            "--git-dir",
            "--git-common-dir",
        ])
        .run()?
        .text();
    let mut lines = out.lines().map(str::trim);
    let (Some(git_dir), Some(common)) = (lines.next(), lines.next()) else {
        return Err(GitError::Conflict("unexpected git output".into()));
    };
    Ok((
        std::fs::canonicalize(git_dir)?,
        std::fs::canonicalize(common)?,
    ))
}

/// Guarded settings in the repository's and worktree's own settings (and the files they
/// include). Reading settings never starts a program.
fn own_settings(git: &Git, checkout: &Path) -> Result<BTreeMap<String, Vec<String>>> {
    let out = git
        .cmd(checkout)
        .args(["config", "--list", "--show-scope", "-z"])
        .run()?;
    let mut settings: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut records = split_nul(&out.stdout);
    while let Some(scope) = records.next() {
        if scope.is_empty() {
            continue;
        }
        let Some(entry) = records.next() else {
            return Err(GitError::Conflict("unexpected git output".into()));
        };
        let entry = String::from_utf8_lossy(entry);
        let (key, value) = entry.split_once('\n').unwrap_or((&entry, ""));
        if matches!(scope, b"local" | b"worktree") && guarded(key) && !harmless(key, value) {
            // Git normalizes the section and variable, but subsection names
            // such as remotes and HTTP URL paths can be case-sensitive.
            settings
                .entry(key.to_owned())
                .or_default()
                .push(value.to_owned());
        }
    }
    Ok(settings)
}

/// Whether the repository's or the worktree's own settings define a filter driver: a
/// program a checkout would start to write files. The person's global settings don't count.
pub fn own_filters(git: &Git, checkout: &Path) -> Result<bool> {
    Ok(own_settings(git, checkout)?
        .keys()
        .any(|k| k.starts_with("filter.")))
}

/// Whether the repository's or the worktree's own settings name a program `git status` starts
/// (filter drivers, fsmonitor, or a partial-clone promisor that could lazy-fetch).
pub(crate) fn own_status_programs(git: &Git, checkout: &Path) -> Result<bool> {
    if partial_clone(git, checkout)? {
        return Ok(true);
    }
    Ok(own_settings(git, checkout)?
        .keys()
        .any(|k| k.starts_with("filter.") || k == "core.fsmonitor"))
}

/// Whether repository settings name a program that could run while checking out or merging files.
pub fn own_checkout_drivers(git: &Git, checkout: &Path) -> Result<bool> {
    Ok(own_settings(git, checkout)?.keys().any(|key| {
        key.starts_with("filter.") || (key.starts_with("merge.") && key.ends_with(".driver"))
    }))
}

/// The record [`guard`] compares against, taken when an agent's checkout is made.
pub fn snapshot(git: &Git, checkout: &Path) -> Result<RepoState> {
    let (git_dir, common_dir) = dirs(git, checkout)?;
    Ok(RepoState {
        git_dir: git_dir.to_string_lossy().into_owned(),
        common_dir: common_dir.to_string_lossy().into_owned(),
        settings: own_settings(git, checkout)?,
    })
}

fn same(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// A real folder, not a link to one.
fn real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

/// `-c` options that switch off every filter driver set in any scope.
fn filters_off(git: &Git, checkout: &Path) -> Result<Vec<String>> {
    let out = git
        .cmd(checkout)
        .args(["config", "-z", "--name-only", "--get-regexp", r"^filter\."])
        .run_allow_fail()?;
    // Exit code 1: no filter settings at all.
    if !matches!(out.code, Some(0 | 1)) {
        return Err(GitError::Conflict("the settings could not be read".into()));
    }
    // A driver name that is not UTF-8 could not be named back to git as it is (a lossy name
    // would switch off some other driver), so such a checkout is refused.
    let mut drivers = Vec::new();
    for key in split_nul(&out.stdout) {
        let key = std::str::from_utf8(key)
            .map_err(|_| GitError::Conflict("a filter driver's name is not UTF-8".into()))?
            .trim();
        if let Some((driver, _)) = key
            .strip_prefix("filter.")
            .and_then(|rest| rest.rsplit_once('.'))
        {
            if !driver.is_empty() {
                drivers.push(driver.to_owned());
            }
        }
    }
    drivers.sort();
    drivers.dedup();
    // `--config-env` cuts at the last `=` (`-c` at the first), so a driver named `a=b` is
    // switched off as well. Each setting is emptied; an empty `required` is false.
    let mut args = Vec::new();
    for driver in drivers {
        for setting in ["clean", "smudge", "process", "required"] {
            args.push(format!(
                "--config-env=filter.{driver}.{setting}={EMPTY_ENV}"
            ));
        }
    }
    Ok(args)
}

/// Checks `checkout` (see the module docs) and returns the git to run its commands with.
/// `original` is the person's checkout the agent's was made from; `recorded` is what was
/// recorded then. Errors name no path.
pub fn guard(
    git: &Git,
    checkout: &Path,
    original: Option<&Path>,
    recorded: Option<&RepoState>,
) -> Result<Git> {
    let common_dir = made_with(git, checkout, original, recorded)?;
    check_grafts(&common_dir)?;
    let empty = BTreeMap::new();
    let allowed = recorded.map_or(&empty, |r| &r.settings);
    let settings = own_settings(git, checkout)?;
    if settings
        .iter()
        .any(|(key, values)| allowed.get(key) != Some(values))
        || allowed
            .keys()
            .any(|key| transport_setting(key) && !settings.contains_key(key))
    {
        return Err(GitError::Conflict(
            "the checkout's protected git settings differ from the approved setup".into(),
        ));
    }
    let filters = filters_off(git, checkout)?;
    Ok(git.with_defaults(SAFE_OPTIONS.iter().map(|s| s.to_string()).chain(filters)))
}

/// A git that only reads objects by id (`ls-tree`, `cat-file`, `rev-parse`, `merge-base`) in a
/// checkout [`guard`] refuses for its settings or grafts. Its git folders must still be the
/// ones it was made with. Such reads start no hook, filter or fsmonitor program; what the
/// settings could still do to them is switched off: a lazy fetch of a missing object, every
/// transport, grafts, and a `core.worktree` that makes `ls-tree` list another folder.
/// `no_grafts` is a path where no file is. Never for a command that writes, or that reads the
/// files on disk through git.
pub(crate) fn object_reader(
    git: &Git,
    checkout: &Path,
    original: Option<&Path>,
    recorded: Option<&RepoState>,
    no_grafts: &Path,
) -> Result<Git> {
    made_with(git, checkout, original, recorded)?;
    let mut work_tree = std::ffi::OsString::from("--work-tree=");
    work_tree.push(tamma_core::paths::simplified(checkout));
    Ok(git
        .with_defaults(SAFE_OPTIONS)
        .with_defaults([work_tree])
        .with_env("GIT_GRAFT_FILE", no_grafts)
        .with_env("GIT_NO_LAZY_FETCH", "1")
        .with_env("GIT_ALLOW_PROTOCOL", ""))
}

/// Checks that the checkout's git folders are the ones it was made with, and returns the
/// common one.
fn made_with(
    git: &Git,
    checkout: &Path,
    original: Option<&Path>,
    recorded: Option<&RepoState>,
) -> Result<PathBuf> {
    let moved =
        || GitError::Conflict("the checkout's git folder is not the one it was made with".into());
    let (git_dir, common_dir) = dirs(git, checkout)?;
    match recorded {
        Some(r) => {
            if git_dir != Path::new(&r.git_dir) || common_dir != Path::new(&r.common_dir) {
                return Err(moved());
            }
        }
        None => {
            let shared = original.is_none_or(|o| same(o, checkout));
            let ok = if shared {
                let dot = checkout.join(".git");
                real_dir(&dot) && same(&dot, &git_dir) && git_dir == common_dir
            } else {
                let theirs = original.map(|o| o.join(".git")).unwrap_or_default();
                real_dir(&theirs)
                    && same(&theirs, &common_dir)
                    && git_dir.parent() == Some(&common_dir.join("worktrees"))
            };
            if !ok {
                return Err(moved());
            }
        }
    }
    Ok(common_dir)
}

fn check_grafts(common_dir: &Path) -> Result<()> {
    // Inspect metadata only. Anything other than an absent or empty regular file
    // could change the ancestry traversed by the commit and push checks.
    let grafts = common_dir.join("info/grafts");
    match std::fs::symlink_metadata(grafts) {
        Ok(meta) if meta.is_file() && meta.len() == 0 => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        _ => {
            return Err(GitError::Conflict(
                "git grafts could affect repository history".into(),
            ))
        }
    }
    Ok(())
}

/// Whether the checkout is a partial clone: `extensions.partialClone`, or a promisor remote,
/// which git makes from `remote.<name>.promisor` set to true or from any
/// `remote.<name>.partialCloneFilter` (whatever its value, `promisor = false` beside it
/// included). Settings in included files and in `config.worktree` count. In a partial clone,
/// reading a missing object (`cat-file`, `ls-tree`, a checkout) fetches it from the remote,
/// starting the remote's transport (an SSH command, a remote helper, `uploadpack`) from the
/// checkout's own settings. `GIT_NO_LAZY_FETCH` stops that only on a git that honours it
/// ([`lazy_fetch_guard_available`]), so this detection is what keeps an older git from
/// fetching.
fn partial_clone(git: &Git, checkout: &Path) -> Result<bool> {
    let out = git
        .cmd(checkout)
        .args([
            "config",
            "-z",
            "--get-regexp",
            r"^(extensions\.partialclone|remote\..*\.(promisor|partialclonefilter))$",
        ])
        .run_allow_fail()?;
    // Exit code 1: no such setting.
    if !matches!(out.code, Some(0 | 1)) {
        return Err(GitError::Conflict("the settings could not be read".into()));
    }
    let found = split_nul(&out.stdout).any(sets_partial_clone);
    Ok(found)
}

/// Whether one `git config -z --get-regexp` record (`<key>\n<value>`, or `<key>` alone for a
/// bare key) makes the checkout a partial clone: any `extensions.partialClone`, any
/// `partialCloneFilter` (`0`, `no` and an empty value are filters, not booleans), or a
/// promisor set to true. A bare key is a boolean set to true; an empty value is false.
fn sets_partial_clone(record: &[u8]) -> bool {
    let record = String::from_utf8_lossy(record);
    let Some((key, value)) = record.split_once('\n') else {
        return true;
    };
    if key.starts_with("extensions.") || key.ends_with(".partialclonefilter") {
        return true;
    }
    let value = value.trim().to_ascii_lowercase();
    !matches!(value.as_str(), "false" | "no" | "off" | "0" | "")
}

/// What [`lazy_fetch_guard`] found out about a git.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LazyFetchGuard {
    /// It has `--no-lazy-fetch`, so it honours `GIT_NO_LAZY_FETCH`.
    Confirmed,
    /// It refused the option. It may honour the variable all the same: 2.39.4, 2.40.2, 2.41.1,
    /// 2.42.2, 2.43.4 and 2.44.1 do (`promisor-remote.c`), without having the option.
    Unconfirmed,
    /// The probe gave no answer (git did not start, or was stopped).
    NotProbed,
}

/// Asks `git` for the `--no-lazy-fetch` option, which came in git 2.45.0
/// (`Documentation/RelNotes/2.45.0.txt`) and sets `GIT_NO_LAZY_FETCH`: a git that runs
/// `git --no-lazy-fetch version` honours the variable.
fn lazy_fetch_guard(git: &Git, dir: &Path) -> LazyFetchGuard {
    let probe = git
        .cmd(dir)
        .args(["--no-lazy-fetch", "version"])
        .run_allow_fail();
    match probe {
        Ok(out) if out.success() => LazyFetchGuard::Confirmed,
        Ok(out) if out.code.is_some() => LazyFetchGuard::Unconfirmed,
        _ => LazyFetchGuard::NotProbed,
    }
}

/// Whether `git` is confirmed to honour `GIT_NO_LAZY_FETCH`. `false` is not proof that it does
/// not: some older releases honour the variable without the option this asks for.
pub fn lazy_fetch_guard_available(git: &Git, dir: &Path) -> bool {
    lazy_fetch_guard(git, dir) == LazyFetchGuard::Confirmed
}

/// The git programs (path and version) that have answered the probe.
type Probed = Mutex<HashSet<(PathBuf, String)>>;

/// The event to record when `git` cannot confirm that it honours `GIT_NO_LAZY_FETCH`: lazy
/// fetching is then kept off, as far as can be confirmed, only by refusing partial clones. At
/// most once for each git program in `probed`; a probe that gave no answer records nothing and
/// is asked again. The lock is held across the probe, so two callers never both note it.
fn lazy_fetch_guard_note(probed: &Probed, git: &Git, dir: &Path) -> Option<&'static str> {
    let program = (git.binary().to_owned(), git.version().to_owned());
    let mut probed = probed.lock().unwrap_or_else(|e| e.into_inner());
    if probed.contains(&program) {
        return None;
    }
    let found = lazy_fetch_guard(git, dir);
    if found == LazyFetchGuard::NotProbed {
        return None;
    }
    probed.insert(program);
    (found == LazyFetchGuard::Unconfirmed).then_some("REPO_GUARD.LAZY_FETCH_GUARD_UNCONFIRMED")
}

/// Records [`lazy_fetch_guard_note`], once per git program.
fn note_lazy_fetch_guard(git: &Git, dir: &Path) {
    static PROBED: LazyLock<Probed> = LazyLock::new(Mutex::default);
    if let Some(event) = lazy_fetch_guard_note(&PROBED, git, dir) {
        tracing::warn!(
            event,
            git_version = git.version(),
            "cannot confirm that this git honours GIT_NO_LAZY_FETCH; partial clones are still refused"
        );
    }
}

const PARTIAL_CLONE_REFUSAL: &str = "a partial clone could fetch missing objects from its remote";

/// Whether [`for_checks`] refused `error`'s checkout because it is a partial clone, so a caller
/// can tell the person why in plain words.
pub fn refused_as_partial_clone(error: &GitError) -> bool {
    matches!(error, GitError::Conflict(reason) if reason == PARTIAL_CLONE_REFUSAL)
}

/// Refuses `checkout` when it is a partial clone: reading one of its missing objects would
/// fetch it through the transport the checkout's own settings name.
fn refuse_partial_clone(git: &Git, checkout: &Path) -> Result<()> {
    if partial_clone(git, checkout)? {
        return Err(GitError::Conflict(PARTIAL_CLONE_REFUSAL.into()));
    }
    Ok(())
}

/// Settings scopes that are the person's own (or Tamma's `-c`). Every other scope (`local`,
/// `worktree`, and the files they include) is the repository's, which an agent can write.
const PERSON_SCOPES: &[&[u8]] = &[b"system", b"global", b"command"];

/// How [`checkout_overrides`] takes a setting back from the repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Takeback {
    /// One value (the last one wins): set it to the person's, or empty it.
    Single,
    /// A list (credential helpers): reset it with an empty value, then set the person's
    /// values again in their order.
    List,
}

/// Settings that name a program git or `git-lfs` (run by the person's LFS filter) may start
/// while checking files out: filter drivers, the SSH and askpass programs, LFS transfer agents
/// and extensions, credential helpers. `key` is lower-case.
fn takeback(key: &str) -> Option<Takeback> {
    let (section, rest) = key.split_once('.')?;
    let (sub, name) = rest.rsplit_once('.').unwrap_or(("", rest));
    match (section, name) {
        ("filter", "clean" | "smudge" | "process" | "required") if !sub.is_empty() => {
            Some(Takeback::Single)
        }
        ("core", "sshcommand" | "askpass") if sub.is_empty() => Some(Takeback::Single),
        ("lfs", "standalonetransferagent") if sub.is_empty() => Some(Takeback::Single),
        ("lfs", "path" | "args") if sub.starts_with("customtransfer.") => Some(Takeback::Single),
        ("lfs", "clean" | "smudge") if sub.starts_with("extension.") => Some(Takeback::Single),
        ("credential", "helper") => Some(Takeback::List),
        _ => None,
    }
}

/// `--config-env` arguments, and the environment variables (name, value) they read.
type CheckoutOverrides = (Vec<String>, Vec<(String, String)>);

/// The `--config-env` overrides, and the environment they read, that take back every
/// [`takeback`] setting the repository's own settings make, from a `git config --list
/// --show-scope --includes -z` listing: a single value is set to the person's when the person
/// set that key too (a repository must not redefine their `filter.lfs.smudge`) and emptied
/// otherwise (an empty `required` is false); a list is reset and given the person's values
/// again. `git-lfs` sees them too: git hands command-line settings to the programs it starts.
/// Hooks named in the repository's settings (`hook.*`) are refused.
fn checkout_overrides(listing: &[u8]) -> Result<CheckoutOverrides> {
    let mut person: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut repository: Vec<(String, Takeback)> = Vec::new();
    let mut records = split_nul(listing);
    while let Some(scope) = records.next() {
        if scope.is_empty() {
            continue;
        }
        let Some(entry) = records.next() else {
            return Err(GitError::Conflict("unexpected git output".into()));
        };
        let (key, value) = match entry.iter().position(|b| *b == b'\n') {
            Some(i) => (&entry[..i], Some(&entry[i + 1..])),
            None => (entry, None),
        };
        let persons = PERSON_SCOPES.contains(&scope);
        let lower = String::from_utf8_lossy(key).to_ascii_lowercase();
        if !persons && lower.starts_with("hook.") {
            return Err(GitError::Conflict(
                "the repository's own settings name hooks".into(),
            ));
        }
        if !persons && lower.starts_with("includeif.") {
            return Err(GitError::Conflict(
                "the repository's own settings name conditional includes".into(),
            ));
        }
        let Some(kind) = takeback(&lower) else {
            continue;
        };
        // Named back to git as it is, so it must be exact.
        let key = std::str::from_utf8(key)
            .map_err(|_| GitError::Conflict("a setting's name is not UTF-8".into()))?
            .to_owned();
        if persons {
            // A bare key is a boolean set to true.
            let value = match value {
                Some(v) => std::str::from_utf8(v)
                    .map_err(|_| GitError::Conflict("a setting is not UTF-8".into()))?
                    .to_owned(),
                None => "true".to_owned(),
            };
            let values = person.entry(key).or_default();
            if kind == Takeback::Single {
                values.clear();
            }
            values.push(value);
        } else if !repository.iter().any(|(k, _)| *k == key) {
            repository.push((key, kind));
        }
    }
    let mut args = Vec::new();
    let mut env = Vec::new();
    // `--config-env` cuts at the last `=`, so a key holding `=` is named whole.
    let mut pin = |args: &mut Vec<String>, key: &str, value: &str| {
        let name = format!("TAMMA_GIT_PIN_{}", env.len());
        env.push((name.clone(), value.to_owned()));
        args.push(format!("--config-env={key}={name}"));
    };
    for (key, kind) in repository {
        let theirs = person.get(&key).map(Vec::as_slice).unwrap_or_default();
        match (kind, theirs.last()) {
            (Takeback::Single, Some(value)) => pin(&mut args, &key, value),
            (Takeback::Single, None) => args.push(format!("--config-env={key}={EMPTY_ENV}")),
            (Takeback::List, _) => {
                args.push(format!("--config-env={key}={EMPTY_ENV}"));
                for value in theirs {
                    pin(&mut args, &key, value);
                }
            }
        }
    }
    Ok((args, env))
}

/// The environment variable [`for_checkout`] names its empty hooks folder in.
const NO_HOOKS_ENV: &str = "TAMMA_GIT_NO_HOOKS";

/// Git for `git worktree add` of a commit before anyone approved running it. Checking files
/// out must run the person's own filter drivers (Git LFS), so unlike [`for_checks`] it keeps
/// them; it takes back every setting naming a program that the repository's own settings make
/// (see [`checkout_overrides`]), runs hooks only from `no_hooks` (an empty folder Tamma
/// owns: `worktree add` runs `post-checkout`), checks out no submodule, never fetches
/// (a partial clone is refused, `GIT_NO_LAZY_FETCH` is set, `GIT_ALLOW_PROTOCOL` is empty)
/// and keeps [`SAFE_OPTIONS`] (no file-system monitor). Trusted: the person's `system` and
/// `global` settings. Not trusted: `local`, `worktree` and every file they include.
pub fn for_checkout(git: &Git, checkout: &Path, no_hooks: &Path) -> Result<Git> {
    note_lazy_fetch_guard(git, checkout);
    let (_, common_dir) = dirs(git, checkout)?;
    check_grafts(&common_dir)?;
    refuse_partial_clone(git, checkout)?;
    let listing = git
        .cmd(checkout)
        .args(["config", "--list", "--show-scope", "--includes", "-z"])
        .run()?;
    let (overrides, override_env) = checkout_overrides(&listing.stdout)?;
    let mut checkout_git = git
        .with_defaults(
            SAFE_OPTIONS
                .iter()
                .map(|s| s.to_string())
                .chain([
                    // `worktree add` checks out no submodule today; a later git might.
                    "-c".to_owned(),
                    "submodule.recurse=false".to_owned(),
                    format!("--config-env=core.hooksPath={NO_HOOKS_ENV}"),
                ])
                .chain(overrides),
        )
        .with_env(NO_HOOKS_ENV, no_hooks)
        .with_env("GIT_NO_LAZY_FETCH", "1")
        // Beats a repository's own `protocol.<name>.allow=always` (see `for_checks`).
        .with_env("GIT_ALLOW_PROTOCOL", "");
    for (name, value) in override_env {
        checkout_git = checkout_git.with_env(name, value);
    }
    Ok(checkout_git)
}

/// Apply the guarded Git defaults to a shell check, which has no trusted baseline. A partial
/// clone is refused (reading a missing object would fetch it); `GIT_NO_LAZY_FETCH` is set as
/// well, and without `network` every transport is refused (`GIT_ALLOW_PROTOCOL` empty, which
/// beats every setting), so no SSH program or remote helper starts either.
pub fn for_checks(git: &Git, checkout: &Path, network: bool) -> Result<Git> {
    note_lazy_fetch_guard(git, checkout);
    let (_, common_dir) = dirs(git, checkout)?;
    check_grafts(&common_dir)?;
    refuse_partial_clone(git, checkout)?;
    if network
        && own_settings(git, checkout)?.keys().any(|key| {
            let (section, rest) = key.split_once('.').unwrap_or_default();
            let (_, name) = rest.rsplit_once('.').unwrap_or_default();
            !matches!(
                (section, name),
                ("remote", "url" | "pushurl") | ("branch", "remote")
            )
        })
    {
        return Err(GitError::Conflict(
            "the checkout's own git settings cannot be used for a shell push check".into(),
        ));
    }
    let filters = filters_off(git, checkout)?;
    let checks = git
        .with_defaults(SAFE_OPTIONS.iter().map(|s| s.to_string()).chain(filters))
        .with_env("GIT_NO_LAZY_FETCH", "1");
    // A checkout's own `protocol.<name>.allow=always` (for `ftp`, or a `<helper>::` remote
    // helper) beats `-c protocol.allow=never`; an empty `GIT_ALLOW_PROTOCOL` beats every
    // setting and allows none.
    Ok(if network {
        checks
    } else {
        checks.with_env("GIT_ALLOW_PROTOCOL", "")
    })
}

#[cfg(test)]
mod tests {
    use super::{filters_off, guarded, harmless};
    use crate::runner::{Git, EMPTY_ENV};

    /// `git worktree add` with [`super::for_checkout`] runs no program the repository's own
    /// settings name: no filter driver set in `.git/config` (directly or through an include),
    /// no redefinition of a driver the person set globally, no `post-checkout` hook. The
    /// person's own global filters still run, so a Git LFS checkout gets its real content.
    #[cfg(unix)]
    #[test]
    fn checkout_runs_the_persons_filters_and_none_of_the_repositorys() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let markers = tmp.path().join("markers");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&markers).unwrap();
        let mark = |name: &str| format!("touch '{}/{name}'; cat", markers.display());
        // The person's global settings: an LFS-like smudge that writes the real content.
        let global = tmp.path().join("global.gitconfig");
        std::fs::write(
            &global,
            "[filter \"lfs\"]\n\tsmudge = \"cat >/dev/null; printf smudged\"\n\trequired = true\n",
        )
        .unwrap();
        let git = Git::system()
            .unwrap()
            .with_env("GIT_CONFIG_NOSYSTEM", "1")
            .with_env("GIT_CONFIG_GLOBAL", &global);
        let run = |args: &[&str]| {
            let out = git.cmd(&repo).args(args).run().unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        run(&["init", "-q", "-b", "main"]);
        std::fs::write(
            repo.join(".gitattributes"),
            "*.txt filter=x\n*.bin filter=lfs\n*.inc filter=inc\n",
        )
        .unwrap();
        std::fs::write(repo.join("a.txt"), "plain\n").unwrap();
        std::fs::write(repo.join("b.bin"), "pointer\n").unwrap();
        std::fs::write(repo.join("c.inc"), "included\n").unwrap();
        // Committed with the repository's drivers not yet set, so no marker comes from here.
        run(&["-c", "filter.lfs.clean=cat", "add", "."]);
        run(&[
            "-c",
            "filter.lfs.clean=cat",
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "c",
        ]);
        // The repository's own settings: a driver of its own, a redefined `lfs`, a driver
        // from an included file, and a `post-checkout` hook.
        run(&["config", "filter.x.smudge", &mark("x")]);
        run(&["config", "filter.x.required", "true"]);
        run(&["config", "filter.lfs.smudge", &mark("lfs")]);
        std::fs::write(
            repo.join(".git/extra.gitconfig"),
            format!("[filter \"inc\"]\n\tsmudge = {}\n", mark("inc")),
        )
        .unwrap();
        run(&["config", "include.path", "extra.gitconfig"]);
        let hook = repo.join(".git/hooks/post-checkout");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(
            &hook,
            format!("#!/bin/sh\ntouch '{}/hook'\n", markers.display()),
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let no_hooks = tmp.path().join("no-hooks");
        std::fs::create_dir_all(&no_hooks).unwrap();

        let guarded = super::for_checkout(&git, &repo, &no_hooks).unwrap();
        let wt = tmp.path().join("wt");
        guarded
            .cmd(&repo)
            .args(["worktree", "add", "--detach", &wt.to_string_lossy(), "HEAD"])
            .run()
            .unwrap();
        let ran: Vec<String> = std::fs::read_dir(&markers)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(ran.is_empty(), "repository programs ran: {ran:?}");
        assert_eq!(
            std::fs::read_to_string(wt.join("b.bin")).unwrap(),
            "smudged"
        );
        assert_eq!(
            std::fs::read_to_string(wt.join("a.txt")).unwrap(),
            "plain\n"
        );
        assert_eq!(
            std::fs::read_to_string(wt.join("c.inc")).unwrap(),
            "included\n"
        );
        // It never fetches (lazy fetching off, every transport refused) and checks out no
        // submodule (git 2.54's `worktree add` does not, a later git might).
        let read = |args: &[&str]| {
            let out = guarded.cmd(&repo).args(args).run().unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        assert_eq!(
            read(&["-c", "alias.lazy=!printenv GIT_NO_LAZY_FETCH", "lazy"]),
            "1"
        );
        assert_eq!(
            read(&[
                "-c",
                "alias.allowed=!echo \"[${GIT_ALLOW_PROTOCOL-unset}]\"",
                "allowed"
            ]),
            "[]"
        );
        assert_eq!(read(&["config", "--get", "submodule.recurse"]), "false");
        // Even for a transport the repository's own settings allow.
        git.cmd(&repo)
            .args(["config", "protocol.foo.allow", "always"])
            .run()
            .unwrap();
        let out = guarded
            .cmd(&repo)
            .args(["ls-remote", "foo::bar"])
            .run_allow_fail()
            .unwrap();
        assert!(
            out.stderr.contains("transport 'foo' not allowed"),
            "{}",
            out.stderr
        );

        // Conditional includes (`includeIf`) in the repository's own settings can stay dormant
        // during inspection in `repo` and activate inside the linked worktree; refuse them.
        git.cmd(&repo)
            .args([
                "config",
                "includeIf.gitdir:**/worktrees/**.path",
                "extra.gitconfig",
            ])
            .run()
            .unwrap();
        let err = super::for_checkout(&git, &repo, &no_hooks).unwrap_err();
        assert!(
            matches!(err, crate::GitError::Conflict(ref msg) if msg.contains("conditional includes")),
            "expected conditional-include refusal"
        );
        git.cmd(&repo)
            .args(["config", "--unset", "includeIf.gitdir:**/worktrees/**.path"])
            .run()
            .unwrap();

        // Without the guard every one of them runs: the case above is a real one.
        git.cmd(&repo)
            .args([
                "worktree",
                "add",
                "--detach",
                &tmp.path().join("wt2").to_string_lossy(),
                "HEAD",
            ])
            .run()
            .unwrap();
        let mut ran: Vec<String> = std::fs::read_dir(&markers)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        ran.sort();
        assert_eq!(ran, ["hook", "inc", "lfs", "x"]);
    }

    /// The overrides [`super::for_checkout`] passes, from a settings listing: the repository's
    /// filter settings are emptied, or set back to the person's value when they have one;
    /// hooks named in the repository's settings are refused.
    #[test]
    fn checkout_overrides_follow_the_settings_scopes() {
        let listing = |records: &[(&str, &str)]| {
            let mut out = Vec::new();
            for (scope, entry) in records {
                out.extend_from_slice(scope.as_bytes());
                out.push(0);
                out.extend_from_slice(entry.as_bytes());
                out.push(0);
            }
            out
        };
        let (args, env) = super::checkout_overrides(&listing(&[
            ("system", "filter.lfs.smudge\nsystem-lfs"),
            ("global", "filter.lfs.smudge\nglobal-lfs"),
            ("global", "filter.lfs.required"),
            ("global", "filter.mine.clean\nmine"),
            ("command", "core.fsmonitor\nfalse"),
            ("local", "filter.lfs.smudge\nrepo-lfs"),
            ("local", "filter.lfs.required\nfalse"),
            ("local", "filter.X=y.process\nrepo"),
            ("worktree", "filter.w.smudge\nrepo"),
            ("local", "filter.lfs.unknown\nrepo"),
            ("local", "user.name\nT"),
            ("global", "core.sshcommand\nmy-ssh"),
            ("local", "core.sshcommand\nrepo-ssh"),
        ]))
        .unwrap();
        let pinned = |key: &str| -> Option<String> {
            let arg = args.iter().find(|a| {
                a.strip_prefix("--config-env=")
                    .is_some_and(|r| r.starts_with(&format!("{key}=")))
            })?;
            let name = arg.rsplit_once('=').unwrap().1;
            if name == EMPTY_ENV {
                return Some(String::new());
            }
            env.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
        };
        assert_eq!(pinned("filter.lfs.smudge").as_deref(), Some("global-lfs"));
        assert_eq!(pinned("filter.lfs.required").as_deref(), Some("true"));
        assert_eq!(pinned("filter.X=y.process").as_deref(), Some(""));
        assert_eq!(pinned("filter.w.smudge").as_deref(), Some(""));
        // Only what the repository set is overridden.
        assert_eq!(pinned("filter.mine.clean"), None);
        assert_eq!(pinned("filter.lfs.unknown"), None);
        // Git prints keys lower-case; the override names the key as git printed it.
        assert_eq!(pinned("core.sshcommand").as_deref(), Some("my-ssh"));
        assert_eq!(args.len(), 5, "{args:?}");
        let (args, _) =
            super::checkout_overrides(&listing(&[("local", "core.sshCommand\nrepo")])).unwrap();
        assert_eq!(args, [format!("--config-env=core.sshCommand={EMPTY_ENV}")]);

        for (scope, entry) in [
            ("local", "hook.x.command\nrun"),
            ("worktree", "hook.x.event\npost-checkout"),
        ] {
            assert!(super::checkout_overrides(&listing(&[(scope, entry)])).is_err());
        }
        assert!(super::checkout_overrides(&listing(&[("global", "hook.x.command\nmine")])).is_ok());
        assert!(super::checkout_overrides(&listing(&[("local", "filter.lfs")])).is_ok());
        assert!(super::checkout_overrides(b"local\0").is_err());
    }

    /// The settings `git-lfs` reads to start a program are taken back like filter settings:
    /// custom transfer agents and their arguments, the standalone agent, extension filters and
    /// the askpass program. Credential helpers are a list: the repository's list is reset
    /// (`-c` with an empty value empties it) and the person's own helpers are set again, in
    /// their order.
    #[test]
    fn checkout_overrides_take_back_program_naming_lfs_and_credential_settings() {
        let listing = |records: &[(&str, &str)]| {
            let mut out = Vec::new();
            for (scope, entry) in records {
                out.extend_from_slice(scope.as_bytes());
                out.push(0);
                out.extend_from_slice(entry.as_bytes());
                out.push(0);
            }
            out
        };
        let resolve = |args: &[String], env: &[(String, String)]| -> Vec<(String, String)> {
            args.iter()
                .map(|a| {
                    let (key, name) = a
                        .strip_prefix("--config-env=")
                        .unwrap()
                        .rsplit_once('=')
                        .unwrap();
                    let value = if name == EMPTY_ENV {
                        String::new()
                    } else {
                        env.iter().find(|(k, _)| k == name).unwrap().1.clone()
                    };
                    (key.to_owned(), value)
                })
                .collect()
        };
        for key in [
            "lfs.customtransfer.x.path",
            "lfs.customtransfer.x.args",
            "lfs.standalonetransferagent",
            "lfs.extension.x.clean",
            "lfs.extension.x.smudge",
            "core.askpass",
        ] {
            for scope in ["local", "worktree"] {
                let (args, env) =
                    super::checkout_overrides(&listing(&[(scope, &format!("{key}\nrepo"))]))
                        .unwrap();
                assert_eq!(
                    resolve(&args, &env),
                    [(key.to_owned(), String::new())],
                    "{scope} {key}"
                );
            }
            let (args, env) = super::checkout_overrides(&listing(&[
                ("global", &format!("{key}\nmine")),
                ("local", &format!("{key}\nrepo")),
            ]))
            .unwrap();
            assert_eq!(
                resolve(&args, &env),
                [(key.to_owned(), "mine".to_owned())],
                "{key}"
            );
            // Set by the person only: nothing to take back.
            let (args, _) =
                super::checkout_overrides(&listing(&[("global", &format!("{key}\nmine"))]))
                    .unwrap();
            assert!(args.is_empty(), "{key}");
        }
        // Not programs: an endpoint, access mode, transfer settings.
        for key in [
            "lfs.url",
            "remote.origin.lfsurl",
            "lfs.https://x.example/.access",
            "lfs.customtransfer.x.concurrent",
        ] {
            let (args, _) =
                super::checkout_overrides(&listing(&[("local", &format!("{key}\nrepo"))])).unwrap();
            assert!(args.is_empty(), "{key}");
        }

        let (args, env) = super::checkout_overrides(&listing(&[
            ("system", "credential.helper\nsystem-helper"),
            ("global", "credential.helper\nosxkeychain"),
            ("local", "credential.helper\nrepo-helper"),
            ("global", "credential.https://x.example.helper\nmine-x"),
            ("local", "credential.https://x.example.helper\nrepo-x"),
            ("local", "credential.https://y.example.helper\nrepo-y"),
        ]))
        .unwrap();
        assert_eq!(
            resolve(&args, &env),
            [
                ("credential.helper".to_owned(), String::new()),
                ("credential.helper".to_owned(), "system-helper".to_owned()),
                ("credential.helper".to_owned(), "osxkeychain".to_owned()),
                (
                    "credential.https://x.example.helper".to_owned(),
                    String::new()
                ),
                (
                    "credential.https://x.example.helper".to_owned(),
                    "mine-x".to_owned()
                ),
                (
                    "credential.https://y.example.helper".to_owned(),
                    String::new()
                ),
            ]
        );
    }

    /// End to end: a smudge that must download a missing LFS object would start the
    /// repository's standalone transfer agent. The overrides reach `git-lfs` (git hands `-c`
    /// and `--config-env` to it in `GIT_CONFIG_PARAMETERS`), so under [`super::for_checkout`]
    /// it never runs. Needs `git-lfs`, which GitHub's hosted runners have; skipped without it.
    #[cfg(unix)]
    #[test]
    fn checkout_never_starts_the_repositorys_lfs_transfer_agent() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = tempfile::tempdir().unwrap();
        let lfs = Git::system()
            .unwrap()
            .cmd(tmp.path())
            .args(["lfs", "version"])
            .run_allow_fail()
            .unwrap();
        if !lfs.success() {
            eprintln!("skipped: git-lfs is not installed");
            return;
        }
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let global = tmp.path().join("global.gitconfig");
        std::fs::write(
            &global,
            "[filter \"lfs\"]\n\tclean = git-lfs clean -- %f\n\tsmudge = git-lfs smudge -- %f\n\tprocess = git-lfs filter-process\n\trequired = true\n",
        )
        .unwrap();
        let git = Git::system()
            .unwrap()
            .with_env("GIT_CONFIG_NOSYSTEM", "1")
            .with_env("GIT_CONFIG_GLOBAL", &global);
        let run = |args: &[&str]| {
            git.cmd(&repo).args(args).run().unwrap();
        };
        run(&["init", "-q", "-b", "main"]);
        std::fs::write(
            repo.join(".gitattributes"),
            "*.bin filter=lfs diff=lfs merge=lfs -text\n",
        )
        .unwrap();
        std::fs::write(repo.join("big.bin"), "payload\n").unwrap();
        run(&["add", "."]);
        run(&[
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "c",
        ]);
        // The object is no longer stored locally: checking it out must download it.
        std::fs::remove_dir_all(repo.join(".git/lfs/objects")).unwrap();
        let marker = tmp.path().join("agent-ran");
        let agent = tmp.path().join("agent.sh");
        std::fs::write(
            &agent,
            format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
        run(&["config", "lfs.url", "https://lfs.example.invalid/repo"]);
        run(&["config", "lfs.standalonetransferagent", "x"]);
        run(&[
            "config",
            "lfs.customtransfer.x.path",
            &agent.to_string_lossy(),
        ]);
        let no_hooks = tmp.path().join("no-hooks");
        std::fs::create_dir_all(&no_hooks).unwrap();

        let guarded = super::for_checkout(&git, &repo, &no_hooks).unwrap();
        // The download fails either way; only whether the agent ran matters.
        let _ = guarded
            .cmd(&repo)
            .args([
                "worktree",
                "add",
                "--detach",
                &tmp.path().join("wt").to_string_lossy(),
                "HEAD",
            ])
            .run_allow_fail()
            .unwrap();
        assert!(!marker.exists(), "the repository's LFS transfer agent ran");

        let _ = git
            .cmd(&repo)
            .args([
                "worktree",
                "add",
                "--detach",
                &tmp.path().join("wt2").to_string_lossy(),
                "HEAD",
            ])
            .run_allow_fail()
            .unwrap();
        assert!(
            marker.exists(),
            "without the guard the agent did not run; the case tests nothing"
        );
    }
    /// A bare `promisor` key (no `=`) is true to git, so it is a partial clone too; an empty
    /// value or a false one is not.
    #[test]
    fn partial_clone_records_read_bare_keys_as_true() {
        for (record, want) in [
            (&b"remote.origin.promisor"[..], true),
            (b"remote.origin.promisor\ntrue", true),
            (b"remote.origin.promisor\nYes", true),
            (b"remote.origin.promisor\n1", true),
            (b"remote.origin.promisor\nfalse", false),
            (b"remote.origin.promisor\nOFF", false),
            (b"remote.origin.promisor\n0", false),
            (b"remote.origin.promisor\n", false),
            (b"extensions.partialclone\norigin", true),
            (b"extensions.partialclone", true),
            // A filter makes a promisor remote whatever its value: `0`, `no` and an empty
            // value are filters, not booleans.
            (b"remote.origin.partialclonefilter\nblob:none", true),
            (b"remote.origin.partialclonefilter\n", true),
            (b"remote.origin.partialclonefilter\n0", true),
            (b"remote.origin.partialclonefilter\nno", true),
            (b"remote.origin.partialclonefilter", true),
        ] {
            assert_eq!(
                super::sets_partial_clone(record),
                want,
                "{}",
                String::from_utf8_lossy(record)
            );
        }
    }

    /// Every way a checkout's settings make a promisor remote is a partial clone, refused with
    /// and without `network`: `remote.<name>.partialCloneFilter` alone (any value, empty
    /// included, even beside `promisor = false`: git registers the remote from the filter), and
    /// a promisor key set in an included file or in the worktree's own `config.worktree`.
    #[test]
    fn every_promisor_form_is_refused_with_and_without_network() {
        let git = Git::system().unwrap();
        for case in [
            "filter alone",
            "empty filter",
            "filter beside promisor=false",
            "promisor in an included file",
            "promisor in config.worktree",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let repo = dir.path().join("repo");
            std::fs::create_dir_all(&repo).unwrap();
            let run = |args: &[&str]| {
                git.cmd(&repo).args(args).run().unwrap();
            };
            run(&["init", "-q"]);
            match case {
                "filter alone" => run(&["config", "remote.origin.partialclonefilter", "blob:none"]),
                "empty filter" => run(&["config", "remote.origin.partialclonefilter", ""]),
                "filter beside promisor=false" => {
                    run(&["config", "remote.origin.promisor", "false"]);
                    run(&["config", "remote.origin.partialclonefilter", "blob:none"]);
                }
                "promisor in an included file" => {
                    let included = dir.path().join("included.gitconfig");
                    std::fs::write(&included, "[remote \"origin\"]\n\tpromisor = true\n").unwrap();
                    run(&["config", "include.path", &included.to_string_lossy()]);
                }
                "promisor in config.worktree" => {
                    run(&["config", "extensions.worktreeConfig", "true"]);
                    run(&["config", "--worktree", "remote.origin.promisor", "true"]);
                }
                _ => unreachable!(),
            }
            for network in [false, true] {
                let checked = super::for_checks(&git, &repo, network);
                assert!(
                    checked
                        .as_ref()
                        .err()
                        .is_some_and(super::refused_as_partial_clone),
                    "{case}, network {network}: {:?}",
                    checked.err()
                );
            }
        }
    }

    /// A git that cannot read the settings (here one that exits 2) fails the partial-clone
    /// check and the filter listing: the checkout is refused, never read as "no such setting".
    #[cfg(unix)]
    #[test]
    fn unreadable_settings_refuse_the_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("git");
        tamma_core::spawn_retry::write_executable(
            &fake,
            "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'git version 2.50.0'; exit 0; fi\nexit 2\n",
        )
        .unwrap();
        let git = Git::with_binary(fake).unwrap();
        for result in [
            super::partial_clone(&git, dir.path()).map(|_| ()),
            super::filters_off(&git, dir.path()).map(|_| ()),
        ] {
            assert!(
                matches!(&result, Err(crate::error::GitError::Conflict(reason)) if reason == "the settings could not be read"),
                "{result:?}"
            );
        }
    }

    /// A checkout's own `protocol.<name>.allow=always` beats `-c protocol.allow=never`, for a
    /// transport git knows (`ftp`) and for a `<helper>::` remote helper. Checks without
    /// `network` set `GIT_ALLOW_PROTOCOL` empty, which beats every setting: neither is tried.
    #[test]
    fn checks_refuse_transports_the_checkout_allows() {
        let dir = tempfile::tempdir().unwrap();
        let git = Git::system().unwrap();
        git.cmd(dir.path()).args(["init", "-q"]).run().unwrap();
        for (proto, url) in [("ftp", "ftp://127.0.0.1:9/x"), ("foo", "foo::bar")] {
            git.cmd(dir.path())
                .args(["config", &format!("protocol.{proto}.allow"), "always"])
                .run()
                .unwrap();
            let checks = super::for_checks(&git, dir.path(), false).unwrap();
            let out = checks
                .cmd(dir.path())
                .args(["ls-remote", url])
                .run_allow_fail()
                .unwrap();
            assert!(!out.success(), "{proto}");
            assert!(
                out.stderr
                    .contains(&format!("transport '{proto}' not allowed")),
                "{proto}: {}",
                out.stderr
            );
            // Without the environment variable the checkout's own setting wins: git tries it.
            let tried = git
                .with_defaults(["-c", "protocol.allow=never"])
                .cmd(dir.path())
                .args(["ls-remote", url])
                .run_allow_fail()
                .unwrap();
            assert!(
                !tried.stderr.contains("not allowed"),
                "{proto}: the case tests nothing: {}",
                tried.stderr
            );
        }
    }

    /// A partial clone (`extensions.partialClone`, or a promisor remote) is refused: reading a
    /// missing object there would fetch it, starting the remote's transport from the checkout's
    /// own settings. The checks' git also sets `GIT_NO_LAZY_FETCH`, and without `network` it
    /// refuses every transport and runs no SSH program.
    #[test]
    fn checks_refuse_partial_clones_and_switch_off_fetching() {
        let dir = tempfile::tempdir().unwrap();
        let git = Git::system().unwrap();
        // Any other refusal is not a partial clone.
        let other =
            crate::error::GitError::Conflict("git grafts could affect repository history".into());
        assert!(!super::refused_as_partial_clone(&other));
        let run = |args: &[&str]| {
            let out = git.cmd(dir.path()).args(args).run().unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        run(&["init", "-q"]);
        assert!(super::for_checks(&git, dir.path(), false).is_ok());

        // A bare key (written into the file: `git config` cannot write one) is true.
        let config = dir.path().join(".git/config");
        let before = std::fs::read_to_string(&config).unwrap();
        std::fs::write(
            &config,
            format!("{before}[remote \"origin\"]\n\tpromisor\n"),
        )
        .unwrap();
        assert!(super::for_checks(&git, dir.path(), false)
            .as_ref()
            .err()
            .is_some_and(super::refused_as_partial_clone));
        std::fs::write(&config, before).unwrap();
        for (key, value, refused) in [
            ("remote.origin.promisor", "true", true),
            ("remote.origin.promisor", "false", false),
            ("extensions.partialClone", "origin", true),
        ] {
            run(&["config", key, value]);
            let checked = super::for_checks(&git, dir.path(), false);
            assert_eq!(
                checked
                    .as_ref()
                    .err()
                    .is_some_and(super::refused_as_partial_clone),
                refused,
                "{key}={value}"
            );
            assert_eq!(checked.is_err(), refused, "{key}={value}");
            let checkout = super::for_checkout(&git, dir.path(), dir.path());
            assert_eq!(checkout.is_err(), refused, "{key}={value}");
            run(&["config", "--unset", key]);
        }

        let get = |checks: &Git, key: &str| {
            let out = checks
                .cmd(dir.path())
                .args(["config", "--get", key])
                .run_allow_fail()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        let offline = super::for_checks(&git, dir.path(), false).unwrap();
        let online = super::for_checks(&git, dir.path(), true).unwrap();
        // Without `network` every transport is refused (an empty `GIT_ALLOW_PROTOCOL`); a push
        // check keeps the transports `SAFE_OPTIONS` allows. Git runs the alias with its own
        // shell, on Windows too.
        for (checks, want) in [(&offline, "[]"), (&online, "[unset]")] {
            let out = checks
                .cmd(dir.path())
                .args([
                    "-c",
                    "alias.allowed=!echo \"[${GIT_ALLOW_PROTOCOL-unset}]\"",
                    "allowed",
                ])
                .run()
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), want);
        }
        assert_eq!(get(&online, "protocol.ssh.allow"), "always");

        #[cfg(unix)]
        for checks in [&offline, &online] {
            let out = checks
                .cmd(dir.path())
                .args(["-c", "alias.lazy=!printenv GIT_NO_LAZY_FETCH", "lazy"])
                .run()
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "1");
        }
    }

    /// A git that runs `git --no-lazy-fetch version` is confirmed to honour
    /// `GIT_NO_LAZY_FETCH`; one that refuses the option is not, and is noted once for each git
    /// program. A git that could not be asked is noted as nothing and asked again.
    #[cfg(unix)]
    #[test]
    fn the_lazy_fetch_guard_is_probed_and_noted_once_per_git() {
        let dir = tempfile::tempdir().unwrap();
        // Strict about the order: `--no-lazy-fetch version` ends the command line (the option
        // after `version` is an argument of `version`, not git's).
        let fake_version = |name: &str, version: &str, on_flag: &str| {
            let path = dir.path().join(name);
            tamma_core::spawn_retry::write_executable(
                &path,
                format!(
                    "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'git version {version}'; exit 0; fi\nwhile [ $# -gt 2 ]; do shift; done\nif [ \"$1 $2\" != '--no-lazy-fetch version' ]; then exit 64; fi\n{on_flag}\n"
                ),
            )
            .unwrap();
            Git::with_binary(path).unwrap()
        };
        let fake = |name: &str, on_flag: &str| fake_version(name, "2.50.0", on_flag);
        let refuses = "echo 'unknown option: --no-lazy-fetch' >&2; exit 129";
        let old = fake("old-git", refuses);
        let other_old = fake("other-old-git", refuses);
        let new = fake("new-git", "exit 0");
        let stopped = fake("stopped-git", "kill -9 $$");
        assert!(super::lazy_fetch_guard_available(&new, dir.path()));
        for git in [&old, &stopped] {
            assert!(!super::lazy_fetch_guard_available(git, dir.path()));
        }

        let probed = super::Probed::default();
        let note = |git: &Git, at: &std::path::Path| super::lazy_fetch_guard_note(&probed, git, at);
        let event = Some("REPO_GUARD.LAZY_FETCH_GUARD_UNCONFIRMED");
        // Neither a confirmed git, a stopped one, nor one that could not start (its folder is
        // gone) uses up another's note, or its own.
        assert_eq!(note(&new, dir.path()), None);
        assert_eq!(note(&stopped, dir.path()), None);
        assert_eq!(note(&old, &dir.path().join("gone")), None);
        assert_eq!(note(&old, dir.path()), event);
        assert_eq!(note(&old, dir.path()), None);
        assert_eq!(note(&other_old, dir.path()), event);
        // The same path holding another version is another git program: noted afresh.
        let upgraded = fake_version("old-git", "2.50.1", refuses);
        assert_eq!(note(&upgraded, dir.path()), event);
        assert_eq!(note(&upgraded, dir.path()), None);
    }

    /// The probe says yes on a real git that has the option (2.45.0 or later).
    #[test]
    fn a_real_new_git_confirms_the_lazy_fetch_guard() {
        let git = Git::system().unwrap();
        let mut parts = git
            .version()
            .split_whitespace()
            .find(|w| w.starts_with(|c: char| c.is_ascii_digit()))
            .unwrap()
            .split('.')
            .map(|p| p.parse::<u32>().unwrap_or(0));
        let version = (parts.next().unwrap(), parts.next().unwrap());
        if version < (2, 45) {
            eprintln!("SKIPPED: {} may not have --no-lazy-fetch", git.version());
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        assert!(super::lazy_fetch_guard_available(&git, dir.path()));
    }

    /// Every setting of every filter driver is emptied, `clean` included: today an empty
    /// `process` alone also stops git running `clean`, but that is not what keeps it off.
    #[test]
    fn every_setting_of_every_filter_driver_is_emptied() {
        let dir = tempfile::tempdir().unwrap();
        let git = Git::system().unwrap();
        let run = |args: &[&str]| {
            git.cmd(dir.path()).args(args).run().unwrap();
        };
        run(&["init", "-q"]);
        run(&["config", "filter.hide.clean", "cat"]);
        run(&["config", "filter.a=b.smudge", "cat"]);
        // The person's global and system settings may name drivers too (`filter.lfs`): each
        // driver returned has all four settings emptied, in order, and ours are among them.
        let args = filters_off(&git, dir.path()).unwrap();
        let mut drivers = Vec::new();
        for group in args.chunks(4) {
            let first = group[0]
                .strip_prefix("--config-env=filter.")
                .and_then(|r| r.strip_suffix(&format!(".clean={EMPTY_ENV}")))
                .unwrap();
            let want: Vec<String> = ["clean", "smudge", "process", "required"]
                .map(|s| format!("--config-env=filter.{first}.{s}={EMPTY_ENV}"))
                .into();
            assert_eq!(group, want);
            drivers.push(first);
        }
        assert!(drivers.contains(&"a=b"), "{args:?}");
        assert!(drivers.contains(&"hide"), "{args:?}");
    }

    /// A filter driver whose name is not UTF-8 can't be switched off by name: refused.
    #[test]
    fn a_filter_driver_named_in_latin1_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let git = Git::system().unwrap();
        git.cmd(dir.path()).args(["init", "-q"]).run().unwrap();
        let config = dir.path().join(".git/config");
        let mut text = std::fs::read(&config).unwrap();
        text.extend_from_slice(b"[filter \"h\xffde\"]\n\tclean = cat\n");
        std::fs::write(&config, text).unwrap();
        assert!(matches!(
            filters_off(&git, dir.path()),
            Err(crate::error::GitError::Conflict(_))
        ));
    }

    #[test]
    fn settings_that_switch_something_off_are_harmless() {
        assert!(harmless("commit.gpgsign", "false"));
        assert!(harmless("protocol.ext.allow", "never"));
        assert!(!harmless("commit.gpgsign", "true"));
        assert!(!harmless("protocol.ext.allow", "always"));
        assert!(!harmless("core.sshcommand", "false"));
    }

    #[test]
    fn guarded_settings() {
        for k in [
            "core.sshCommand",
            "credential.helper",
            "credential.https://x.example.helper",
            "gpg.program",
            "gpg.ssh.program",
            "commit.gpgSign",
            "push.gpgSign",
            "remote.origin.uploadpack",
            "remote.origin.receivepack",
            "remote.origin.url",
            "remote.origin.pushurl",
            "remote.origin.proxy",
            "branch.main.remote",
            "http.proxy",
            "http.https://example.invalid.proxy",
            "http.sslVerify",
            "http.https://example.invalid.sslVerify",
            "http.extraHeader",
            "http.https://example.invalid.extraHeader",
            "protocol.version",
            "ssh.variant",
            "core.gitProxy",
            "protocol.ext.allow",
            "protocol.allow",
            "filter.lfs.clean",
            "include.path",
            "includeIf.gitdir:/x.path",
            "core.hooksPath",
            "core.worktree",
            "core.fsmonitor",
            "gc.recentObjectsHook",
            "url.https://x.example/.insteadOf",
            "url./tmp/decoy.pushInsteadOf",
            "hook.lint.command",
            "diff.external",
            "trailer.sign.command",
        ] {
            assert!(guarded(k), "{k}");
        }
        for k in [
            "user.name",
            "remote.origin.fetch",
            "core.bare",
            "core.filemode",
            "diff.renames",
            "merge.ff",
            "gc.auto",
            "url.https://x.example/.other",
        ] {
            assert!(!guarded(k), "{k}");
        }
    }
}
