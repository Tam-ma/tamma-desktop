//! `repos.find`: the bounded search for the Git repositories under a project folder.
//!
//! The shared local flow `project.repos.discover` decides where to look, how deep and what to
//! skip ([`FindParams`]); this primitive only enforces the floors a flow can never loosen:
//!
//! * every request is clamped to [`CAP_DEPTH`], [`CAP_ENTRIES`] and [`CAP_DEADLINE`], and the
//!   result says which values applied and whether the search stopped at a limit;
//! * symbolic links are never followed, and every searched folder stays inside the project
//!   folder (a start folder that is absolute, climbs out with `..` or resolves outside is
//!   refused);
//! * a found repository is never searched inside: its submodules and nested repositories are
//!   not separate project repositories unless the person adds them;
//! * Git runs only in a folder that holds `.git`, through the hardened runner, and only reads
//!   (`rev-parse`, `symbolic-ref`, `remote`). A remote's address is kept without any user name
//!   or password in it.

use std::collections::{BTreeSet, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::error::{GitError, Result};
use crate::repo_lock::RepoIdentity;
use crate::runner::Git;

/// The deepest a search may go below a start folder, whatever the flow asks.
pub const CAP_DEPTH: u32 = 6;
/// The most folder entries a search may read, whatever the flow asks.
pub const CAP_ENTRIES: u32 = 50_000;
/// The longest a search may run, whatever the flow asks.
pub const CAP_DEADLINE: Duration = Duration::from_secs(10);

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
    /// The most folder entries to read before stopping.
    pub max_entries: u32,
    /// The longest to search before stopping, in milliseconds.
    pub deadline_ms: u64,
}

impl FindParams {
    /// The request with every bound clamped to the floors.
    pub fn clamped(&self) -> FindParams {
        let deadline_cap = u64::try_from(CAP_DEADLINE.as_millis()).unwrap_or(u64::MAX);
        FindParams {
            roots: self.roots.clone(),
            max_depth: self.max_depth.min(CAP_DEPTH),
            skip: self.skip.clone(),
            max_entries: self.max_entries.min(CAP_ENTRIES),
            deadline_ms: self.deadline_ms.min(deadline_cap),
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

/// Searches `project` (an absolute folder) with the flow's `params`, clamped to the floors.
pub fn find(git: &Git, project: &Path, params: &FindParams) -> Result<Found> {
    find_with_clock(git, project, params, &Instant::now)
}

/// [`find`] with the clock passed in, so a test can reach the deadline.
pub fn find_with_clock(
    git: &Git,
    project: &Path,
    params: &FindParams,
    clock: &dyn Fn() -> Instant,
) -> Result<Found> {
    let applied = params.clamped();
    let unsafe_path = |why: &str| GitError::UnsafePath(why.to_owned());
    if !project.is_absolute() {
        return Err(unsafe_path("the project folder must be absolute"));
    }
    let project = std::fs::canonicalize(project).map_err(|_| unsafe_path("project folder"))?;
    if !project.is_dir() {
        return Err(unsafe_path("the project folder is not a folder"));
    }
    if let Some(bad) = applied
        .skip
        .iter()
        .find(|p| p.is_empty() || p.contains(['/', '\\']))
    {
        return Err(unsafe_path(&format!("skip pattern `{bad}`")));
    }
    let mut starts = Vec::new();
    for root in &applied.roots {
        starts.push(start_folder(&project, root)?);
    }

    let started = clock();
    let deadline = Duration::from_millis(applied.deadline_ms);
    let mut entries: u32 = 0;
    let mut limited = None;
    let mut seen = BTreeSet::new();
    let mut repos = Vec::new();
    let mut queue: VecDeque<(PathBuf, u32)> = starts.into_iter().map(|s| (s, 0)).collect();
    'walk: while let Some((dir, depth)) = queue.pop_front() {
        if clock().duration_since(started) >= deadline {
            limited = Some(Limit::Deadline);
            break;
        }
        if dir.join(".git").symlink_metadata().is_ok() {
            if let Some(repo) = repository_at(git, &project, &dir) {
                if seen.insert(repo.repo_id.clone()) {
                    repos.push(repo);
                }
                // A repository is never searched inside.
                continue;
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
            if applied.skip.iter().any(|p| name_matches(p, name)) {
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

/// The start folder `root` names inside `project`, refused when it could leave it.
fn start_folder(project: &Path, root: &str) -> Result<PathBuf> {
    let refuse = || GitError::UnsafePath(format!("start folder `{root}`"));
    let rel = Path::new(root);
    if root.is_empty()
        || rel
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err(refuse());
    }
    let joined = project.join(rel);
    if joined
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
    {
        return Err(refuse());
    }
    let real = std::fs::canonicalize(&joined).map_err(|_| refuse())?;
    if !real.starts_with(project) || !real.is_dir() {
        return Err(refuse());
    }
    Ok(real)
}

/// The repository whose top folder is `dir` (inside `project`), or `None` when `dir` is not
/// one. The same reads and credential cut as [`find`], for a folder the person names.
pub fn describe(git: &Git, project: &Path, dir: &Path) -> Option<FoundRepo> {
    let project = std::fs::canonicalize(project).ok()?;
    repository_at(git, &project, dir)
}

/// The repository whose top folder is `dir`, or `None` when `dir` is not one.
fn repository_at(git: &Git, project: &Path, dir: &Path) -> Option<FoundRepo> {
    let id = RepoIdentity::discover(git, dir).ok()?;
    let dir = std::fs::canonicalize(dir).ok()?;
    if id.toplevel != dir || !dir.starts_with(project) {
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

/// `url` with any `user:password@` removed from a `scheme://` address.
pub fn without_credentials(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let host_end = rest.find('/').unwrap_or(rest.len());
    let (authority, path) = rest.split_at(host_end);
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    format!("{scheme}://{host}{path}")
}

/// Whether `name` matches `pattern`, where `*` matches any run of characters.
fn name_matches(pattern: &str, name: &str) -> bool {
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
            max_entries: 1000,
            deadline_ms: 60_000,
        }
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
    fn a_flow_asking_for_more_than_the_caps_gets_the_caps() {
        let (_tmp, p) = real_tmp();
        let greedy = FindParams {
            roots: vec![".".into()],
            max_depth: u32::MAX,
            skip: Vec::new(),
            max_entries: u32::MAX,
            deadline_ms: u64::MAX,
        };
        let found = find(&git(), &p, &greedy).unwrap();
        assert_eq!(found.applied.max_depth, CAP_DEPTH);
        assert_eq!(found.applied.max_entries, CAP_ENTRIES);
        assert_eq!(
            u128::from(found.applied.deadline_ms),
            CAP_DEADLINE.as_millis()
        );
        // Asking for less keeps what was asked.
        let found = find(&git(), &p, &params(2)).unwrap();
        assert_eq!(found.applied, params(2));
    }

    #[test]
    fn the_depth_cap_holds_against_a_deeper_request() {
        let (_tmp, p) = real_tmp();
        let deep: PathBuf = (0..CAP_DEPTH).map(|i| format!("d{i}")).collect();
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
        let calls = Cell::new(0u64);
        // Each look at the clock moves it 10 ms, so the third folder looked at is past 25 ms.
        let clock = || {
            calls.set(calls.get() + 1);
            t0 + Duration::from_millis(10 * calls.get())
        };
        let mut ask = params(3);
        ask.deadline_ms = 25;
        let found = find_with_clock(&git(), &p, &ask, &clock).unwrap();
        assert_eq!(found.limited, Some(Limit::Deadline));
        assert_eq!(rels(&found), ["a"]);
    }

    #[test]
    fn one_repository_found_twice_is_listed_once() {
        let (_tmp, p) = real_tmp();
        repo(&p.join("app"));
        let g = git();
        let app = p.join("app");
        std::fs::write(app.join("f"), "x").unwrap();
        g.cmd(&app).args(["add", "f"]).run().unwrap();
        g.cmd(&app)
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
        assert_eq!(without_credentials("https://h/x@y"), "https://h/x@y");
        assert_eq!(without_credentials("git@h:org/x.git"), "git@h:org/x.git");
    }

    #[test]
    fn patterns_match_whole_names() {
        assert!(name_matches(".*", ".git"));
        assert!(!name_matches(".*", "web"));
        assert!(name_matches("node_modules", "node_modules"));
        assert!(!name_matches("node_modules", "node_modules2"));
        assert!(name_matches("*.egg-info", "pkg.egg-info"));
        assert!(name_matches("a*b*c", "axxbyyc"));
        assert!(!name_matches("a*b*c", "axxbyy"));
        assert!(!name_matches("ab*ba", "aba"));
    }
}
