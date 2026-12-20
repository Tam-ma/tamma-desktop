//! `repos.find`: the bounded search for the Git repositories under a project folder.
//!
//! The shared local flow `project.repos.discover` decides where to look, how deep, what to
//! skip and whether to look inside a found repository ([`FindParams`]); this primitive only
//! enforces the floors a flow can never loosen ([`FLOORS`]):
//!
//! * every request is clamped to the floors' depth, entries and deadline, and the result says
//!   which values applied and whether the search stopped at a limit;
//! * symbolic links are never followed, and every searched folder stays inside the project
//!   folder (a start folder that is absolute, climbs out with `..` or resolves outside is
//!   refused);
//! * a `.git` folder is never searched;
//! * Git runs only in a folder that holds `.git`, through the hardened runner, and only reads
//!   (`rev-parse`, `symbolic-ref`, `remote`). A remote's address is kept without any user name
//!   or password in it.
//!
//! Folders are compared in one canonical form, `tamma_core::paths::canonicalize` (on Windows
//! without the `\\?\` prefix), the same form the repository identity and the project list use.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use regex::Regex;
use serde::{Deserialize, Serialize};
use tamma_core::paths::canonicalize;

use crate::error::{GitError, Result};
use crate::repo_lock::RepoIdentity;
use crate::runner::Git;

/// The most a search may do, whatever a flow asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caps {
    /// Folder levels below a start folder.
    pub depth: u32,
    /// Folder entries read.
    pub entries: u32,
    /// Milliseconds spent.
    pub deadline_ms: u64,
}

/// The floors every search runs under.
pub const FLOORS: Caps = Caps {
    depth: 6,
    entries: 50_000,
    deadline_ms: 10_000,
};

/// A start folder: names separated by `/`, none of them `..`, so it never names anything outside
/// the project. `\\` and `:` are refused everywhere, as Windows reads them as a path, and NUL, as
/// no path can hold it. One rule for [`find`] and for the inputs schema a flow definition is
/// checked with.
pub const ROOT_PATTERN: &str = concat!(
    r"^(\.|\.?[^./\\:\x00][^/\\:\x00]*|\.\.[^/\\:\x00]+)",
    r"(/(\.|\.?[^./\\:\x00][^/\\:\x00]*|\.\.[^/\\:\x00]+))*$"
);
/// A skip pattern matches one folder name, so it holds no separator and no NUL.
pub const SKIP_PATTERN: &str = r"^[^/\\\x00]+$";

/// How skip patterns compare with folder names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipCase {
    /// As the computer's file system usually does: ignoring case on macOS and Windows.
    Platform,
    Sensitive,
    Insensitive,
}

impl SkipCase {
    fn ignores_case(self) -> bool {
        match self {
            SkipCase::Platform => cfg!(any(target_os = "macos", windows)),
            SkipCase::Sensitive => false,
            SkipCase::Insensitive => true,
        }
    }
}

/// What the flow asks for. Every field is the flow's: none has a default here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FindParams {
    /// Start folders, relative to the project folder (`.` is the folder itself).
    pub roots: Vec<String>,
    /// How many folder levels below a start folder to look (0: the start folder only).
    pub max_depth: u32,
    /// Folder names never searched: exact names, or patterns where `*` matches any run of
    /// characters (`.*` skips hidden folders). A pattern never holds a path separator.
    pub skip: Vec<String>,
    /// How `skip` compares with folder names.
    pub skip_case: SkipCase,
    /// Keep looking inside a found repository, for repositories it holds but does not track
    /// (a meta-repository with ignored sub-clones). Its `.git` folder is never searched.
    pub descend_into_repos: bool,
    /// The most folder entries to read before stopping.
    pub max_entries: u32,
    /// The longest to search before stopping, in milliseconds.
    pub deadline_ms: u64,
}

impl FindParams {
    /// Why every search refuses this request, whatever the project holds.
    pub fn refused(&self) -> Option<&'static str> {
        static PATTERNS: LazyLock<(Regex, Regex)> = LazyLock::new(|| {
            let read = |p| Regex::new(p).expect("a built-in pattern is valid");
            (read(ROOT_PATTERN), read(SKIP_PATTERN))
        });
        let (root, skip) = &*PATTERNS;
        if self.roots.is_empty() {
            return Some("no start folder");
        }
        if !self.roots.iter().all(|r| root.is_match(r)) {
            return Some("a start folder leaves the project folder");
        }
        if !self.skip.iter().all(|s| skip.is_match(s)) {
            return Some("a skip pattern is not one folder name");
        }
        None
    }

    /// The request with every bound clamped to `caps`.
    pub fn clamped_to(&self, caps: Caps) -> FindParams {
        FindParams {
            max_depth: self.max_depth.min(caps.depth),
            max_entries: self.max_entries.min(caps.entries),
            deadline_ms: self.deadline_ms.min(caps.deadline_ms),
            ..self.clone()
        }
    }
}

/// Why a search stopped before it looked everywhere it was asked to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Limit {
    Entries,
    Deadline,
}

/// One repository a search found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundRepo {
    /// The repository's top folder (canonical).
    pub path: PathBuf,
    /// The same folder relative to the project folder, with `/` separators (`.` for the
    /// project folder itself).
    pub rel: String,
    pub repo_id: String,
    /// The remote's default branch when it is known, else the checked-out branch.
    pub default_branch: Option<String>,
    /// `origin`'s address (else the first remote's), with any user name or password removed.
    pub remote_url: Option<String>,
}

/// What a search found, and the bounds that applied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    pub repos: Vec<FoundRepo>,
    pub limited: Option<Limit>,
    pub entries: u32,
    /// The request after clamping: what the search really used.
    pub applied: FindParams,
}

/// Searches `project` (an absolute folder) with the flow's `params`, under [`FLOORS`].
pub fn find(git: &Git, project: &Path, params: &FindParams) -> Result<Found> {
    find_with(git, project, params, FLOORS, &Instant::now)
}

/// [`find`] under `caps` with the clock passed in, so a test can reach each limit.
pub fn find_with(
    git: &Git,
    project: &Path,
    params: &FindParams,
    caps: Caps,
    clock: &dyn Fn() -> Instant,
) -> Result<Found> {
    let applied = params.clamped_to(caps);
    let unsafe_path = |why: &str| GitError::UnsafePath(why.to_owned());
    if !project.is_absolute() {
        return Err(unsafe_path("the project folder must be absolute"));
    }
    let project = canonicalize(project)?;
    if !project.is_dir() {
        return Err(unsafe_path("the project folder is not a folder"));
    }
    if let Some(why) = params.refused() {
        return Err(unsafe_path(why));
    }
    let mut starts = Vec::new();
    for root in &applied.roots {
        starts.push(start_folder(&project, root)?);
    }
    let ignore_case = applied.skip_case.ignores_case();

    let started = clock();
    let deadline = Duration::from_millis(applied.deadline_ms);
    let mut entries: u32 = 0;
    let mut limited = None;
    let mut repos = Vec::new();
    let mut queue: VecDeque<(PathBuf, u32)> = starts.into_iter().map(|s| (s, 0)).collect();
    let out_of_time = || clock().duration_since(started) >= deadline;
    'walk: while let Some((dir, depth)) = queue.pop_front() {
        if out_of_time() {
            limited = Some(Limit::Deadline);
            break;
        }
        if dir.join(".git").symlink_metadata().is_ok() {
            match repository_at(git, &project, &dir, &out_of_time) {
                Err(Late) => {
                    limited = Some(Limit::Deadline);
                    break;
                }
                Ok(Some(repo)) => {
                    keep(&mut repos, repo);
                    if !applied.descend_into_repos {
                        continue;
                    }
                }
                Ok(None) => {}
            }
        }
        if depth >= applied.max_depth {
            continue;
        }
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut children = Vec::new();
        for entry in read {
            if entries >= applied.max_entries {
                limited = Some(Limit::Entries);
                break 'walk;
            }
            entries += 1;
            let Ok(entry) = entry else { continue };
            // `file_type` does not follow a link: a link to a folder is not a folder here.
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.eq_ignore_ascii_case(".git")
                || applied
                    .skip
                    .iter()
                    .any(|p| name_matches(p, name, ignore_case))
            {
                continue;
            }
            children.push(entry.path());
        }
        children.sort();
        queue.extend(children.into_iter().map(|c| (c, depth + 1)));
    }
    repos.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(Found {
        repos,
        limited,
        entries,
        applied,
    })
}

/// Whether `dir` is a repository's main checkout (its `.git` is a folder), not a linked
/// worktree (whose `.git` is a file).
pub fn is_main_checkout(dir: &Path) -> bool {
    dir.join(".git")
        .symlink_metadata()
        .is_ok_and(|m| m.is_dir())
}

/// Adds `repo` to `repos` once per repository: a main checkout replaces a linked worktree of
/// the same repository found before it.
fn keep(repos: &mut Vec<FoundRepo>, repo: FoundRepo) {
    match repos.iter_mut().find(|r| r.repo_id == repo.repo_id) {
        Some(kept) => {
            if !is_main_checkout(&kept.path) && is_main_checkout(&repo.path) {
                *kept = repo;
            }
        }
        None => repos.push(repo),
    }
}

/// The start folder `root` names inside `project`, refused when it could leave it.
fn start_folder(project: &Path, root: &str) -> Result<PathBuf> {
    let refuse = || GitError::UnsafePath(format!("start folder `{root}`"));
    let joined = project.join(root);
    if joined
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
    {
        return Err(refuse());
    }
    let real = canonicalize(&joined).map_err(|_| refuse())?;
    if !real.starts_with(project) || !real.is_dir() {
        return Err(refuse());
    }
    Ok(real)
}

/// The repository whose top folder is `dir` (inside `project`), or `None` when `dir` is not
/// one. The same reads and credential cut as [`find`], for a folder the person names.
pub fn describe(git: &Git, project: &Path, dir: &Path) -> Option<FoundRepo> {
    let project = canonicalize(project).ok()?;
    repository_at(git, &project, dir, &|| false).ok().flatten()
}

/// The time to describe a repository ran out between its Git reads.
struct Late;

/// The repository whose top folder is `dir` (inside `project`), or `None` when `dir` is not
/// one. `out_of_time` is asked before each Git read; once it says so, the search stops.
fn repository_at(
    git: &Git,
    project: &Path,
    dir: &Path,
    out_of_time: &dyn Fn() -> bool,
) -> std::result::Result<Option<FoundRepo>, Late> {
    let late = std::cell::Cell::new(false);
    let in_time = || {
        late.set(late.get() || out_of_time());
        !late.get()
    };
    let described = describe_in_time(git, project, dir, &in_time);
    if late.get() {
        return Err(Late);
    }
    Ok(described)
}

fn describe_in_time(
    git: &Git,
    project: &Path,
    dir: &Path,
    in_time: &dyn Fn() -> bool,
) -> Option<FoundRepo> {
    if !in_time() {
        return None;
    }
    let id = RepoIdentity::discover(git, dir).ok()?;
    let dir = canonicalize(dir).ok()?;
    if id.toplevel != dir {
        return None;
    }
    let rel = dir.strip_prefix(project).ok()?;
    let rel = if rel.as_os_str().is_empty() {
        ".".to_owned()
    } else {
        rel.components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/")
    };
    let short = |args: &[&str]| {
        if !in_time() {
            return None;
        }
        git.cmd(&dir)
            .args(args)
            .run_allow_fail()
            .ok()
            .filter(|o| o.success())
            .map(|o| o.text())
            .filter(|t| !t.is_empty())
    };
    let remotes = short(&["remote"]).unwrap_or_default();
    let remote = remotes
        .lines()
        .find(|r| *r == "origin")
        .or_else(|| remotes.lines().next())
        .map(str::to_owned);
    let default_branch = remote
        .as_deref()
        .and_then(|r| {
            short(&[
                "symbolic-ref",
                "--quiet",
                "--short",
                &format!("refs/remotes/{r}/HEAD"),
            ])
            .and_then(|b| b.strip_prefix(&format!("{r}/")).map(str::to_owned))
        })
        .or_else(|| short(&["symbolic-ref", "--quiet", "--short", "HEAD"]));
    let remote_url = remote
        .as_deref()
        .and_then(|r| short(&["remote", "get-url", "--", r]))
        .map(|u| without_credentials(&u));
    Some(FoundRepo {
        path: dir,
        rel,
        repo_id: id.repo_id,
        default_branch,
        remote_url,
    })
}

/// `url` with any `user:password@` removed from a `scheme://` address. The user part sits in
/// the authority, which ends at the first `/`, `?` or `#`, so an `@` in the path stays. An
/// authority with no `@` whose port is not a number cannot be an address Git uses as written:
/// it is a password holding a raw `/`, so everything up to the last `@` goes.
pub fn without_credentials(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let (authority, tail) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    if let Some((_, host)) = authority.rsplit_once('@') {
        return format!("{scheme}://{host}{tail}");
    }
    let port_is_not_a_number = !authority.ends_with(']')
        && authority
            .rsplit_once(':')
            .is_some_and(|(_, port)| !port.chars().all(|c| c.is_ascii_digit()));
    match rest.rsplit_once('@') {
        Some((_, host)) if port_is_not_a_number => format!("{scheme}://{host}"),
        _ => url.to_owned(),
    }
}

/// Whether `name` matches `pattern`, where `*` matches any run of characters.
fn name_matches(pattern: &str, name: &str, ignore_case: bool) -> bool {
    if ignore_case {
        return name_matches(&pattern.to_lowercase(), &name.to_lowercase(), false);
    }
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == name;
    }
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if !name.starts_with(first) || name.len() < first.len() + last.len() {
        return false;
    }
    let mut rest = &name[first.len()..];
    for middle in &parts[1..parts.len() - 1] {
        match rest.find(middle) {
            Some(at) => rest = &rest[at + middle.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn real_tmp() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::Builder::new().prefix("trf").tempdir().unwrap();
        let real = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        (tmp, real)
    }

    fn git() -> Git {
        Git::system().unwrap()
    }

    fn repo(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        let g = git();
        g.cmd(dir).args(["init", "-q", "-b", "main"]).run().unwrap();
    }

    fn params(depth: u32) -> FindParams {
        FindParams {
            roots: vec![".".into()],
            max_depth: depth,
            skip: vec![".*".into(), "node_modules".into(), "target".into()],
            skip_case: SkipCase::Sensitive,
            descend_into_repos: false,
            max_entries: 1000,
            deadline_ms: 9_000,
        }
    }

    fn commit(dir: &Path) {
        let g = git();
        std::fs::write(dir.join("f"), "x").unwrap();
        g.cmd(dir).args(["add", "f"]).run().unwrap();
        g.cmd(dir)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "commit",
                "-qm",
                "x",
            ])
            .run()
            .unwrap();
    }

    fn rels(found: &Found) -> Vec<&str> {
        found.repos.iter().map(|r| r.rel.as_str()).collect()
    }

    #[test]
    fn finds_repositories_down_to_the_flows_depth_and_no_deeper() {
        let (_tmp, p) = real_tmp();
        repo(&p.join("web"));
        repo(&p.join("services/api"));
        repo(&p.join("a/b/c/deep"));
        let found = find(&git(), &p, &params(2)).unwrap();
        assert_eq!(rels(&found), ["services/api", "web"]);
        assert_eq!(found.limited, None);
        let found = find(&git(), &p, &params(4)).unwrap();
        assert_eq!(rels(&found), ["a/b/c/deep", "services/api", "web"]);
    }

    #[test]
    fn a_found_repository_is_never_searched_inside() {
        let (_tmp, p) = real_tmp();
        repo(&p);
        repo(&p.join("nested"));
        let found = find(&git(), &p, &params(3)).unwrap();
        assert_eq!(rels(&found), ["."]);
        assert_eq!(found.repos[0].default_branch.as_deref(), Some("main"));
    }

    #[test]
    fn skipped_names_and_patterns_are_not_searched() {
        let (_tmp, p) = real_tmp();
        repo(&p.join("node_modules/pkg"));
        repo(&p.join(".cache/thing"));
        repo(&p.join("target"));
        repo(&p.join("app"));
        let found = find(&git(), &p, &params(3)).unwrap();
        assert_eq!(rels(&found), ["app"]);
        // Without the flow's skip list they are found: the list is the flow's, not the code's.
        let mut all = params(3);
        all.skip.clear();
        let found = find(&git(), &p, &all).unwrap();
        assert_eq!(
            rels(&found),
            [".cache/thing", "app", "node_modules/pkg", "target"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn links_are_never_followed_and_a_start_folder_cannot_leave_the_project() {
        let (_tmp, base) = real_tmp();
        let p = base.join("project");
        let outside = base.join("outside");
        repo(&outside.join("secret-repo"));
        std::fs::create_dir_all(&p).unwrap();
        std::os::unix::fs::symlink(&outside, p.join("link")).unwrap();
        let found = find(&git(), &p, &params(3)).unwrap();
        assert!(found.repos.is_empty());
        for root in ["link", "../outside", "/", "", "a/../../outside"] {
            let mut ask = params(3);
            ask.roots = vec![root.into()];
            assert!(
                matches!(find(&git(), &p, &ask), Err(GitError::UnsafePath(_))),
                "{root}"
            );
        }
        let mut ask = params(3);
        ask.skip = vec!["a/b".into()];
        assert!(matches!(
            find(&git(), &p, &ask),
            Err(GitError::UnsafePath(_))
        ));
    }

    #[test]
    fn find_refuses_exactly_what_the_request_rule_refuses() {
        let (_tmp, p) = real_tmp();
        for dir in ["web", "a/b", ".hidden", "..odd"] {
            std::fs::create_dir_all(p.join(dir)).unwrap();
        }
        let ask = |roots: &[&str], skip: &[&str]| FindParams {
            roots: roots.iter().map(|r| (*r).to_owned()).collect(),
            skip: skip.iter().map(|s| (*s).to_owned()).collect(),
            ..params(1)
        };
        for ok in [".", "web", "a/b", "./a/b", ".hidden", "..odd"] {
            assert_eq!(ask(&[ok], &[".*", "dist"]).refused(), None, "{ok}");
            assert!(find(&git(), &p, &ask(&[ok], &["dist"])).is_ok(), "{ok}");
        }
        let mut bad = vec![ask(&[], &[])];
        for root in [
            "", "/etc", "..", "../x", "a/..", "a/../b", "a//b", "a/", "a\\b", "C:/x", "\0", "a\0",
            "..\0", "a/b\0",
        ] {
            bad.push(ask(&[root], &[]));
            bad.push(ask(&["web", root], &[]));
        }
        bad.extend(["", "a/b", "a\\b", "a\0"].map(|skip| ask(&["."], &[skip])));
        for ask in bad {
            assert!(ask.refused().is_some(), "{ask:?}");
            assert!(
                matches!(find(&git(), &p, &ask), Err(GitError::UnsafePath(_))),
                "{ask:?}"
            );
        }
    }

    #[test]
    fn a_flow_asking_for_more_than_the_caps_gets_the_caps() {
        let (_tmp, p) = real_tmp();
        let greedy = FindParams {
            roots: vec![".".into()],
            max_depth: u32::MAX,
            skip: Vec::new(),
            skip_case: SkipCase::Platform,
            descend_into_repos: true,
            max_entries: u32::MAX,
            deadline_ms: u64::MAX,
        };
        let found = find(&git(), &p, &greedy).unwrap();
        assert_eq!(found.applied.max_depth, FLOORS.depth);
        assert_eq!(found.applied.max_entries, FLOORS.entries);
        assert_eq!(found.applied.deadline_ms, FLOORS.deadline_ms);
        // Asking for less keeps what was asked: each bound of the ask is under its floor.
        let modest = params(2);
        assert!(modest.max_depth < FLOORS.depth);
        assert!(modest.max_entries < FLOORS.entries);
        assert!(modest.deadline_ms < FLOORS.deadline_ms);
        let found = find(&git(), &p, &modest).unwrap();
        assert_eq!(found.applied, modest);
    }

    #[test]
    fn the_depth_cap_holds_against_a_deeper_request() {
        let (_tmp, p) = real_tmp();
        let deep: PathBuf = (0..FLOORS.depth).map(|i| format!("d{i}")).collect();
        repo(&p.join(&deep).join("too-deep"));
        repo(&p.join("d0/ok"));
        let found = find(&git(), &p, &params(u32::MAX)).unwrap();
        assert_eq!(rels(&found), ["d0/ok"]);
    }

    #[test]
    fn stopping_at_the_entry_limit_is_reported() {
        let (_tmp, p) = real_tmp();
        for i in 0..20 {
            std::fs::create_dir_all(p.join(format!("f{i:02}"))).unwrap();
        }
        repo(&p.join("f00"));
        let mut ask = params(3);
        ask.max_entries = 5;
        let found = find(&git(), &p, &ask).unwrap();
        assert_eq!(found.limited, Some(Limit::Entries));
        assert_eq!(found.entries, 5);
        ask.max_entries = 1000;
        assert_eq!(find(&git(), &p, &ask).unwrap().limited, None);
    }

    #[test]
    fn stopping_at_the_deadline_is_reported() {
        let (_tmp, p) = real_tmp();
        repo(&p.join("a"));
        repo(&p.join("b"));
        let t0 = Instant::now();
        let calls = Cell::new(0u32);
        // The clock stands still for the start, the walk reaching `p` and `a`, and the three
        // looks describing `a`; it jumps an hour at the seventh look, the walk reaching `b`.
        // Folders are walked in sorted order, so `a` comes before `b` on every system.
        let clock = || {
            calls.set(calls.get() + 1);
            if calls.get() <= 6 {
                t0
            } else {
                t0 + Duration::from_secs(3600)
            }
        };
        let mut ask = params(3);
        ask.deadline_ms = 1_000;
        let found = find_with(&git(), &p, &ask, FLOORS, &clock).unwrap();
        assert_eq!(found.limited, Some(Limit::Deadline));
        assert_eq!(rels(&found), ["a"]);
        assert_eq!(
            calls.get(),
            7,
            "the walk stops at its first look past the deadline"
        );
    }

    #[test]
    fn the_deadline_is_looked_at_between_a_repositorys_git_reads() {
        let (_tmp, p) = real_tmp();
        repo(&p.join("a"));
        // The clock stands still for `still` looks, then jumps an hour. Looks 1-3 are the
        // start and the walk reaching `p` and `a`; describing `a` looks before each of its
        // three Git reads (identity, remotes, branch).
        for (still, found) in [(3, false), (4, false), (5, false), (6, true)] {
            let t0 = Instant::now();
            let calls = Cell::new(0u32);
            let clock = || {
                calls.set(calls.get() + 1);
                if calls.get() <= still {
                    t0
                } else {
                    t0 + Duration::from_secs(3600)
                }
            };
            let mut ask = params(3);
            ask.deadline_ms = 1_000;
            let result = find_with(&git(), &p, &ask, FLOORS, &clock).unwrap();
            if found {
                assert_eq!(result.limited, None, "{still}");
                assert_eq!(rels(&result), ["a"], "{still}");
            } else {
                assert_eq!(result.limited, Some(Limit::Deadline), "{still}");
                assert!(result.repos.is_empty(), "{still}");
            }
        }
    }

    #[test]
    fn a_repository_outside_the_project_is_not_described() {
        let (_tmp, p) = real_tmp();
        let project = p.join("project");
        std::fs::create_dir_all(&project).unwrap();
        repo(&p.join("outside"));
        assert!(describe(&git(), &project, &p.join("outside")).is_none());
        repo(&project.join("inside"));
        let inside = describe(&git(), &project, &project.join("inside")).unwrap();
        assert_eq!(inside.rel, "inside");
    }

    #[test]
    fn one_repository_found_twice_is_listed_once() {
        let (_tmp, p) = real_tmp();
        repo(&p.join("app"));
        let g = git();
        let app = p.join("app");
        commit(&app);
        g.cmd(&app)
            .args(["worktree", "add", "-q", "../app-copy"])
            .run()
            .unwrap();
        let found = find(&git(), &p, &params(2)).unwrap();
        assert_eq!(rels(&found), ["app"]);
    }

    #[test]
    fn remote_and_default_branch_are_read_without_credentials() {
        let (_tmp, p) = real_tmp();
        repo(&p.join("api"));
        let user = ["us", "er"].concat();
        let pass = ["pa", "ss"].concat();
        let url = format!("https://{user}:{pass}@example.invalid/org/api.git");
        git()
            .cmd(&p.join("api"))
            .args(["remote", "add", "origin", &url])
            .run()
            .unwrap();
        git()
            .cmd(&p.join("api"))
            .args([
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/trunk",
            ])
            .run()
            .unwrap();
        let found = find(&git(), &p, &params(1)).unwrap();
        let api = &found.repos[0];
        assert_eq!(
            api.remote_url.as_deref(),
            Some("https://example.invalid/org/api.git")
        );
        assert_eq!(api.default_branch.as_deref(), Some("trunk"));
    }

    #[test]
    fn credentials_are_cut_from_every_address_shape() {
        assert_eq!(without_credentials("https://a:b@h/x"), "https://h/x");
        assert_eq!(
            without_credentials("https://a@h:8443/x"),
            "https://h:8443/x"
        );
        assert_eq!(without_credentials("ssh://git@h/x"), "ssh://h/x");
        assert_eq!(without_credentials("git@h:org/x.git"), "git@h:org/x.git");
        assert_eq!(without_credentials("https://h/x"), "https://h/x");
    }

    #[test]
    fn a_password_holding_a_slash_or_an_at_sign_is_cut_whole() {
        let cut = |pass: &str| {
            let url = format!("https://user:{pass}@example.invalid/org/x.git");
            without_credentials(&url)
        };
        for pass in [
            ["pa", "/ss"].concat(),
            ["pa", "%2Fss"].concat(),
            ["p@", "ss"].concat(),
            ["p%40", "ss%2Fx"].concat(),
        ] {
            assert_eq!(cut(&pass), "https://example.invalid/org/x.git", "{pass}");
        }
    }

    #[test]
    fn an_at_sign_after_the_host_is_part_of_the_path() {
        for url in [
            "https://h/x@y",
            "https://h:8443/x@y",
            "https://[::1]:8443/x@y",
            "https://h?q=a@b",
            "https://h#a@b",
        ] {
            assert_eq!(without_credentials(url), url);
        }
        assert_eq!(without_credentials("https://a:b@h/x@y"), "https://h/x@y");
        assert_eq!(without_credentials("ssh://git@h:22/x@y"), "ssh://h:22/x@y");
    }

    #[test]
    fn a_meta_repository_is_searched_inside_only_when_the_flow_says_so() {
        let (_tmp, p) = real_tmp();
        repo(&p);
        std::fs::write(p.join(".gitignore"), "clones/\n").unwrap();
        repo(&p.join("clones/web"));
        repo(&p.join("clones/api"));
        let found = find(&git(), &p, &params(3)).unwrap();
        assert_eq!(rels(&found), ["."]);
        let mut ask = params(3);
        ask.descend_into_repos = true;
        let found = find(&git(), &p, &ask).unwrap();
        assert_eq!(rels(&found), [".", "clones/api", "clones/web"]);
    }

    #[test]
    fn a_git_folder_is_never_searched_whatever_the_flow_asks() {
        let (_tmp, p) = real_tmp();
        repo(&p);
        repo(&p.join(".git/modules/inner"));
        let mut ask = params(4);
        ask.skip.clear();
        ask.descend_into_repos = true;
        let found = find(&git(), &p, &ask).unwrap();
        assert_eq!(rels(&found), ["."]);
    }

    #[test]
    fn skip_patterns_follow_the_flows_case_rule() {
        let (_tmp, p) = real_tmp();
        repo(&p.join("Node_Modules/pkg"));
        repo(&p.join("app"));
        let mut ask = params(3);
        ask.skip_case = SkipCase::Insensitive;
        assert_eq!(rels(&find(&git(), &p, &ask).unwrap()), ["app"]);
        ask.skip_case = SkipCase::Sensitive;
        assert_eq!(
            rels(&find(&git(), &p, &ask).unwrap()),
            ["Node_Modules/pkg", "app"]
        );
        assert_eq!(
            SkipCase::Platform.ignores_case(),
            cfg!(any(target_os = "macos", windows))
        );
    }

    #[test]
    fn the_main_checkout_wins_over_a_linked_worktree_found_first() {
        let (_tmp, p) = real_tmp();
        let main = p.join("z-main");
        repo(&main);
        commit(&main);
        git()
            .cmd(&main)
            .args(["worktree", "add", "-q", "../a-copy"])
            .run()
            .unwrap();
        let found = find(&git(), &p, &params(2)).unwrap();
        assert_eq!(rels(&found), ["z-main"]);
        assert!(is_main_checkout(&main));
        assert!(!is_main_checkout(&p.join("a-copy")));
    }

    #[test]
    fn a_real_search_stops_at_a_tiny_entry_cap_and_says_so() {
        let (_tmp, p) = real_tmp();
        for i in 0..10 {
            repo(&p.join(format!("r{i}")));
        }
        let caps = Caps {
            entries: 3,
            ..FLOORS
        };
        let found = find_with(&git(), &p, &params(2), caps, &Instant::now).unwrap();
        assert_eq!(found.applied.max_entries, 3);
        assert_eq!(found.limited, Some(Limit::Entries));
        assert_eq!(found.entries, 3);
        assert!(found.repos.is_empty());
    }

    #[test]
    fn a_real_search_stops_at_a_zero_deadline_cap_and_says_so() {
        let (_tmp, p) = real_tmp();
        repo(&p.join("a"));
        let caps = Caps {
            deadline_ms: 0,
            ..FLOORS
        };
        let found = find_with(&git(), &p, &params(2), caps, &Instant::now).unwrap();
        assert_eq!(found.applied.deadline_ms, 0);
        assert_eq!(found.limited, Some(Limit::Deadline));
        assert!(found.repos.is_empty());
    }

    #[test]
    fn a_missing_project_folder_is_an_io_error_not_a_refusal() {
        let (_tmp, p) = real_tmp();
        let gone = p.join("gone");
        assert!(matches!(
            find(&git(), &gone, &params(2)),
            Err(GitError::Io(_))
        ));
    }

    #[test]
    fn one_canonical_form_only() {
        // `std::fs::canonicalize` gives `\\?\C:\..` on Windows, which never equals the
        // repository identity's form; this module uses `tamma_core::paths::canonicalize` only.
        let lines = tamma_core::paths::other_canonicalizers(include_str!("repos.rs"));
        assert!(
            lines.is_empty(),
            "repos.rs canonicalizes another way on lines {lines:?}"
        );
    }

    #[test]
    fn patterns_match_whole_names() {
        let m = |p: &str, n: &str| name_matches(p, n, false);
        assert!(m(".*", ".git"));
        assert!(!m(".*", "web"));
        assert!(m("node_modules", "node_modules"));
        assert!(!m("node_modules", "node_modules2"));
        assert!(!m("node_modules", "Node_Modules"));
        assert!(name_matches("node_modules", "Node_Modules", true));
        assert!(m("*.egg-info", "pkg.egg-info"));
        assert!(m("a*b*c", "axxbyyc"));
        assert!(!m("a*b*c", "axxbyy"));
        assert!(!m("ab*ba", "aba"));
    }
}
