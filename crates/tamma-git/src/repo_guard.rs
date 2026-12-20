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

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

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

/// `-c` options that keep a check from reaching any remote: every transport refused (later
/// `-c` wins over [`SAFE_OPTIONS`]'s allow list) and no SSH program (`core.sshCommand` names
/// `false`, which only fails).
const NO_NETWORK_OPTIONS: &[&str] = &[
    "-c",
    "protocol.allow=never",
    "-c",
    "protocol.https.allow=never",
    "-c",
    "protocol.http.allow=never",
    "-c",
    "protocol.ssh.allow=never",
    "-c",
    "protocol.git.allow=never",
    "-c",
    "protocol.file.allow=never",
    "-c",
    "core.sshCommand=false",
];

/// Whether the checkout is a partial clone: `extensions.partialClone` or a promisor remote. In
/// one, reading a missing object (`cat-file`, `ls-tree`, a checkout) fetches it from the remote,
/// starting the remote's transport (an SSH command, a remote helper) from the checkout's own
/// settings. `GIT_NO_LAZY_FETCH` stops that only from git [`LAZY_FETCH_GUARD_MIN`] on, so this
/// detection is what keeps an older git from fetching.
fn partial_clone(git: &Git, checkout: &Path) -> Result<bool> {
    let out = git
        .cmd(checkout)
        .args([
            "config",
            "-z",
            "--get-regexp",
            r"^(extensions\.partialclone|remote\..*\.promisor)$",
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
/// bare key) makes the checkout a partial clone: any `extensions.partialClone`, or a promisor
/// remote set to true. A bare key is a boolean set to true; an empty value is false.
fn sets_partial_clone(record: &[u8]) -> bool {
    let record = String::from_utf8_lossy(record);
    let Some((key, value)) = record.split_once('\n') else {
        return true;
    };
    let value = value.trim().to_ascii_lowercase();
    key.starts_with("extensions.") || !matches!(value.as_str(), "false" | "no" | "off" | "0" | "")
}

/// The first git that honours `GIT_NO_LAZY_FETCH` (and `--no-lazy-fetch`): 2.45.0. See git's
/// `Documentation/RelNotes/2.45.0.adoc` ("git --no-lazy-fetch cmd" allows to run "cmd" while
/// disabling lazy fetching) and `Documentation/git.txt` at v2.45.0, which documents the
/// variable; v2.44.0 has neither.
pub const LAZY_FETCH_GUARD_MIN: (u32, u32, u32) = (2, 45, 0);

/// `(major, minor, patch)` from `git --version` output: `git version 2.54.0`, Apple's
/// `git version 2.39.5 (Apple Git-154)`, Git for Windows' `git version 2.47.1.windows.2`, a
/// release candidate's `git version 2.45.0.rc1`. A missing patch is 0.
pub fn parse_git_version(text: &str) -> Option<(u32, u32, u32)> {
    let number = text
        .trim()
        .strip_prefix("git version ")?
        .split_whitespace()
        .next()?;
    // Each part's leading digits: `0.rc1`, `0-rc1` and `1.windows` read as 0 and 1.
    let mut parts = number.split('.');
    let mut next = || -> Option<u32> {
        let part = parts.next()?;
        let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    };
    let major = next()?;
    let minor = next()?;
    Some((major, minor, next().unwrap_or(0)))
}

/// Whether a git reporting `version` (its `git --version` output) honours `GIT_NO_LAZY_FETCH`.
/// A version that cannot be read counts as too old.
pub fn lazy_fetch_guard_available(version: &str) -> bool {
    parse_git_version(version).is_some_and(|v| v >= LAZY_FETCH_GUARD_MIN)
}

/// Records once per process, as `REPO_GUARD.LAZY_FETCH_GUARD_UNAVAILABLE`, that this git is
/// older than [`LAZY_FETCH_GUARD_MIN`]: lazy fetching is then kept off only by refusing partial
/// clones, not also by `GIT_NO_LAZY_FETCH`.
fn note_lazy_fetch_guard(git: &Git) {
    static NOTED: std::sync::Once = std::sync::Once::new();
    if lazy_fetch_guard_available(git.version()) {
        return;
    }
    NOTED.call_once(|| {
        tracing::warn!(
            event = "REPO_GUARD.LAZY_FETCH_GUARD_UNAVAILABLE",
            git_version = git.version(),
            minimum = "2.45.0",
            "this git does not honour GIT_NO_LAZY_FETCH; partial clones are still refused"
        );
    });
}

const PARTIAL_CLONE_REFUSAL: &str = "a partial clone could fetch missing objects from its remote";

/// Whether [`for_checks`] refused `error`'s checkout because it is a partial clone, so a caller
/// can tell the person why in plain words.
pub fn refused_as_partial_clone(error: &GitError) -> bool {
    matches!(error, GitError::Conflict(reason) if reason == PARTIAL_CLONE_REFUSAL)
}

/// Apply the guarded Git defaults to a shell check, which has no trusted baseline. A partial
/// clone is refused (reading a missing object would fetch it); `GIT_NO_LAZY_FETCH` is set as
/// well, and without `network` every transport (`GIT_ALLOW_PROTOCOL` empty) and SSH program is
/// switched off.
pub fn for_checks(git: &Git, checkout: &Path, network: bool) -> Result<Git> {
    note_lazy_fetch_guard(git);
    let (_, common_dir) = dirs(git, checkout)?;
    check_grafts(&common_dir)?;
    if partial_clone(git, checkout)? {
        return Err(GitError::Conflict(PARTIAL_CLONE_REFUSAL.into()));
    }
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
    let no_network = if network { &[][..] } else { NO_NETWORK_OPTIONS };
    let checks = git
        .with_defaults(
            SAFE_OPTIONS
                .iter()
                .chain(no_network)
                .map(|s| s.to_string())
                .chain(filters),
        )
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

    /// `git --version` as git, Apple Git and Git for Windows print it; 2.45.0 is the first that
    /// honours `GIT_NO_LAZY_FETCH`.
    #[test]
    fn git_versions_parse_and_gate_the_lazy_fetch_guard() {
        for (text, want) in [
            ("git version 2.54.0", Some((2, 54, 0))),
            ("git version 2.39.5 (Apple Git-154)", Some((2, 39, 5))),
            ("git version 2.47.1.windows.2", Some((2, 47, 1))),
            ("git version 2.45.0.rc1", Some((2, 45, 0))),
            ("git version 2.45.0-rc1\n", Some((2, 45, 0))),
            ("git version 2.45", Some((2, 45, 0))),
            ("git version 3.0.0", Some((3, 0, 0))),
            ("git version x", None),
            ("hg 6.0", None),
            ("", None),
        ] {
            assert_eq!(super::parse_git_version(text), want, "{text:?}");
        }
        for (text, want) in [
            ("git version 2.34.1", false),
            ("git version 2.44.9", false),
            ("git version 2.45.0", true),
            ("git version 2.45.0.windows.1", true),
            ("git version 2.39.5 (Apple Git-154)", false),
            ("not git", false),
        ] {
            assert_eq!(super::lazy_fetch_guard_available(text), want, "{text:?}");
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
        run(&["config", "core.sshCommand", "the-checkouts-own-ssh"]);
        let offline = super::for_checks(&git, dir.path(), false).unwrap();
        assert_eq!(get(&offline, "core.sshCommand"), "false");
        for proto in ["ssh", "https", "http", "git", "file"] {
            assert_eq!(get(&offline, &format!("protocol.{proto}.allow")), "never");
        }
        // A push check (`network`) keeps the transports `SAFE_OPTIONS` allows.
        run(&["config", "--unset", "core.sshCommand"]);
        let online = super::for_checks(&git, dir.path(), true).unwrap();
        assert_eq!(get(&online, "core.sshCommand"), "");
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
