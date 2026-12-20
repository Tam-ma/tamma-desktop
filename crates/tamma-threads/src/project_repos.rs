//! A project's Git repositories (`project_repos`, schema 7).
//!
//! The shared flow `project.repos.discover` fills the list ([`RepoRegistry::record_found`]);
//! the person adds and takes out repositories (`project.repos.add`, `project.repos.remove`).
//! Runs use the recorded list and never guess at run time.
//!
//! * A repository the person took out stays out (`excluded`) on later searches.
//! * A recorded repository whose folder no longer holds `.git`, or now leads outside the
//!   project folder, is `missing` (or dropped, when the flow says so). One a search did not
//!   reach (a limit, or a hand-added folder deeper than the flow looks) is left as it is.
//! * Every repository is inside the project folder: one outside it is refused.
//! * A repository is listed once (by its identity): its main checkout is preferred over a
//!   linked worktree of it.
//! * Each repository has a name unique in its project whatever the letter case, safe as a
//!   folder name on every system: a multi-repo run puts its checkout at `runs/<run>/<name>/`.
//!
//! Paths, remote addresses and names (which come from folder names) stay in this table and in
//! local replies. Events carry counts and repository identities only, and the flow id and
//! version that changed the list. A change that changes nothing records nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use tamma_core::paths::canonicalize;
use tamma_git::repos::{is_main_checkout, FoundRepo};
use tamma_workflows::shared_flows::{FlowStamp, OnGone, RecordSummary, RepoRegistry};

use crate::error::codes;
use crate::events::ev;
use crate::tree::now;
use crate::{Result, Threads, ThreadsError};

pub const EVENT: &str = "PROJECT.REPOS.RECORDED";

/// One recorded repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRepo {
    pub name: String,
    pub path: String,
    pub repo_id: String,
    pub default_branch: Option<String>,
    pub remote_url: Option<String>,
    /// `root`, `found` or `added`.
    pub source: String,
    /// `active`, `excluded` or `missing`.
    pub state: String,
}

/// A name Windows keeps for a device, with or without an extension (`con`, `nul.txt`, `com1`).
fn reserved_on_windows(name: &str) -> bool {
    let stem = name
        .split_once('.')
        .map_or(name, |(stem, _)| stem)
        .to_ascii_lowercase();
    matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
        || (stem.len() == 4
            && (stem.starts_with("com") || stem.starts_with("lpt"))
            && matches!(stem.as_bytes()[3], b'1'..=b'9'))
}

/// One folder name made of letters, digits, `.`, `_` and `-`, never empty, never only dots,
/// never a name Windows reserves.
fn safe_name(s: &str) -> String {
    let s: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let s = s.trim_matches('.');
    if s.is_empty() {
        "repo".to_owned()
    } else if reserved_on_windows(s) {
        format!("repo-{s}")
    } else {
        s.to_owned()
    }
}

/// A name for the repository at `rel` (relative to the project folder `root_name`), unique
/// among `taken` whatever the letter case, and safe as one folder name.
pub(crate) fn pick_name(rel: &str, root_name: &str, taken: &BTreeSet<String>) -> String {
    let free = |n: &str| !taken.iter().any(|t| t.eq_ignore_ascii_case(n));
    let (base, long) = if rel == "." {
        (safe_name(root_name), safe_name(root_name))
    } else {
        let last = rel.rsplit_once('/').map_or(rel, |(_, last)| last);
        (safe_name(last), safe_name(&rel.replace('/', "-")))
    };
    if free(&base) {
        return base;
    }
    if free(&long) {
        return long;
    }
    let mut n = 2u32;
    loop {
        let candidate = format!("{long}-{n}");
        if free(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ProjectRepo> {
    Ok(ProjectRepo {
        name: r.get(0)?,
        path: r.get(1)?,
        repo_id: r.get(2)?,
        default_branch: r.get(3)?,
        remote_url: r.get(4)?,
        source: r.get(5)?,
        state: r.get(6)?,
    })
}

const SELECT: &str = "SELECT name, path, repo_id, default_branch, remote_url, source, state
    FROM project_repos WHERE project_id = ?1 ORDER BY name";

fn load(tx: &rusqlite::Connection, project_id: &str) -> rusqlite::Result<Vec<ProjectRepo>> {
    let mut stmt = tx.prepare(SELECT)?;
    let rows = stmt
        .query_map([project_id], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Whether `path` is still a Git checkout inside `root` (the canonical project folder). A
/// folder swapped for a link that leads elsewhere is not.
fn still_there(path: &str, root: &Path) -> bool {
    live_path(path, root).is_some()
}

/// The project folder and its repository list as stored, read without touching the disk.
pub(crate) fn listed(
    db: &rusqlite::Connection,
    project_id: &str,
) -> Result<(Option<String>, Vec<ProjectRepo>)> {
    Ok((stored_root(db, project_id)?, load(db, project_id)?))
}

/// `path` canonicalized again, while it is still a Git checkout inside `root`.
pub(crate) fn live_path(path: &str, root: &Path) -> Option<PathBuf> {
    canonicalize(path)
        .ok()
        .filter(|real| real.starts_with(root) && real.join(".git").symlink_metadata().is_ok())
}

/// The project folder (canonical) and the project's active repositories as they are now:
/// `(repo_id, folder)`, each stored folder canonicalized again and kept only while it is still a
/// checkout inside the project folder.
pub(crate) fn live_repos(
    db: &rusqlite::Connection,
    project_id: &str,
) -> Result<(PathBuf, Vec<(String, PathBuf)>)> {
    let root = project_root(db, project_id)?;
    let live = load(db, project_id)?
        .into_iter()
        .filter(|r| r.state == "active")
        .filter_map(|r| live_path(&r.path, &root).map(|p| (r.repo_id, p)))
        .collect();
    Ok((root, live))
}

/// The stored folder of the project's active repository `repo_id`, and the project folder it
/// must still be inside: whoever uses it checks that again, at use.
pub(crate) fn recorded_repo(
    db: &rusqlite::Connection,
    project_id: &str,
    repo_id: &str,
) -> Result<Option<(String, PathBuf)>> {
    let root = project_root(db, project_id)?;
    Ok(load(db, project_id)?
        .into_iter()
        .find(|r| r.state == "active" && r.repo_id == repo_id)
        .map(|r| (r.path, root)))
}

/// Whether a repository listed at `listed` moves to `here`, another checkout of it: when `here`
/// is its main checkout and `listed` is not, or when `listed` is gone.
fn moves_here(here: &Path, listed: &str, root: &Path) -> bool {
    (is_main_checkout(here) && !is_main_checkout(Path::new(listed))) || !still_there(listed, root)
}

/// The identities of the repositories in use, and how many there are.
fn active_ids(tx: &rusqlite::Connection, project_id: &str) -> rusqlite::Result<(u32, Vec<String>)> {
    let mut stmt = tx.prepare(
        "SELECT repo_id FROM project_repos WHERE project_id = ?1 AND state = 'active'
         ORDER BY repo_id",
    )?;
    let ids = stmt
        .query_map([project_id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let count: u32 = tx.query_row(
        "SELECT COUNT(*) FROM project_repos WHERE project_id = ?1 AND state = 'active'",
        [project_id],
        |r| r.get(0),
    )?;
    Ok((count, ids))
}

/// The project folder, canonical, as every recorded path is.
fn project_root(db: &rusqlite::Connection, project_id: &str) -> Result<PathBuf> {
    canonical_root(stored_root(db, project_id)?)
}

/// The project folder as stored, `None` for a project that is gone.
fn stored_root(db: &rusqlite::Connection, project_id: &str) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT path FROM projects WHERE id = ?1",
            [project_id],
            |r| r.get(0),
        )
        .optional()?)
}

/// The project folder stored as `stored` (`None`: the project is gone), canonical. Both
/// refusals carry [`codes::PROJECT_GONE`].
pub(crate) fn canonical_root(stored: Option<String>) -> Result<PathBuf> {
    let path = stored.ok_or_else(|| {
        ThreadsError::coded(
            tamma_core::ErrorCode::NotFound,
            codes::PROJECT_GONE,
            "the project is no longer there",
        )
    })?;
    canonicalize(&path).map_err(|_| {
        ThreadsError::invalid_coded(codes::PROJECT_GONE, "the project folder is not there")
    })
}

fn root_name(root: &Path) -> String {
    root.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Moves a row (`?2`, its old folder) to the repository's main checkout, keeping its name.
/// `?7` is the new source, or NULL to keep it.
const MOVE_ROW: &str =
    "UPDATE project_repos SET path = ?3, repo_id = ?4, default_branch = ?5, remote_url = ?6,
       state = 'active', source = COALESCE(?7, source), updated_at = ?8
     WHERE project_id = ?1 AND path = ?2";

impl Threads {
    /// The project's recorded repositories (paths stay on this computer).
    pub fn project_repo_list(&self, project_id: &str) -> Result<Vec<ProjectRepo>> {
        self.read(|db| Ok(load(db, project_id)?))
    }

    fn record_in(
        &self,
        project_id: &str,
        found: &[FoundRepo],
        on_gone: OnGone,
        stamp: &FlowStamp,
    ) -> Result<RecordSummary> {
        self.tx(|tx| {
            let root = project_root(tx, project_id)?;
            let existing: BTreeMap<String, ProjectRepo> = load(tx, project_id)?
                .into_iter()
                .map(|r| (r.path.clone(), r))
                .collect();
            let mut taken: BTreeSet<String> = existing.values().map(|r| r.name.clone()).collect();
            let mut summary = RecordSummary::default();
            let at = now();
            let mut seen = BTreeSet::new();
            for f in found {
                let path = f.path.to_string_lossy().into_owned();
                // A search never returns a folder outside the project; refuse one anyway.
                if !f.path.starts_with(&root) {
                    continue;
                }
                let same_repo = existing
                    .values()
                    .find(|r| r.path != path && r.repo_id == f.repo_id);
                match (existing.get(&path), same_repo) {
                    (Some(r), _) | (None, Some(r)) if r.state == "excluded" => {
                        seen.insert(r.path.clone());
                        summary.excluded += 1;
                    }
                    (Some(r), _) => {
                        seen.insert(path.clone());
                        let moved = r.default_branch != f.default_branch
                            || r.remote_url != f.remote_url
                            || r.repo_id != f.repo_id
                            || r.state != "active";
                        if moved {
                            summary.changed += 1;
                            tx.execute(
                                "UPDATE project_repos SET default_branch = ?3, remote_url = ?4,
                                   repo_id = ?5, state = 'active', updated_at = ?6
                                 WHERE project_id = ?1 AND path = ?2",
                                params![
                                    project_id,
                                    path,
                                    f.default_branch,
                                    f.remote_url,
                                    f.repo_id,
                                    at
                                ],
                            )?;
                        }
                    }
                    // The same repository is listed at another folder: one entry, at its main
                    // checkout when this is it, or here when the listed folder is gone.
                    (None, Some(r)) => {
                        seen.insert(r.path.clone());
                        if moves_here(&f.path, &r.path, &root) {
                            summary.changed += 1;
                            tx.execute(
                                MOVE_ROW,
                                params![
                                    project_id,
                                    r.path,
                                    f.path.to_string_lossy(),
                                    f.repo_id,
                                    f.default_branch,
                                    f.remote_url,
                                    None::<&str>,
                                    at
                                ],
                            )?;
                        }
                    }
                    (None, None) => {
                        seen.insert(path.clone());
                        let name = pick_name(&f.rel, &root_name(&root), &taken);
                        taken.insert(name.clone());
                        summary.added += 1;
                        tx.execute(
                            "INSERT INTO project_repos (project_id, name, path, repo_id,
                               default_branch, remote_url, source, state, found_at, updated_at)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'active', ?8, ?8)",
                            params![
                                project_id,
                                name,
                                path,
                                f.repo_id,
                                f.default_branch,
                                f.remote_url,
                                if f.rel == "." { "root" } else { "found" },
                                at
                            ],
                        )?;
                    }
                }
            }
            for r in existing.values() {
                if seen.contains(&r.path) || r.state != "active" || still_there(&r.path, &root) {
                    continue;
                }
                match on_gone {
                    OnGone::MarkMissing => {
                        summary.missing += 1;
                        tx.execute(
                            "UPDATE project_repos SET state = 'missing', updated_at = ?3
                             WHERE project_id = ?1 AND path = ?2",
                            params![project_id, r.path, at],
                        )?;
                    }
                    OnGone::Forget => {
                        summary.forgotten += 1;
                        tx.execute(
                            "DELETE FROM project_repos WHERE project_id = ?1 AND path = ?2",
                            params![project_id, r.path],
                        )?;
                    }
                }
            }
            (summary.active, summary.repo_ids) = active_ids(tx, project_id)?;
            if summary.added + summary.changed + summary.missing + summary.forgotten > 0 {
                ev(
                    EVENT,
                    json!({
                        // `project_id` is the store's key for a PROJECT event.
                        "project_id": project_id,
                        "projectId": project_id,
                        "by": "flow",
                        "flowId": stamp.flow_id,
                        "flowVersion": stamp.flow_version,
                        "workflowId": stamp.workflow_id,
                        "trigger": stamp.trigger,
                        "active": summary.active,
                        "added": summary.added,
                        "changed": summary.changed,
                        "missing": summary.missing,
                        "forgotten": summary.forgotten,
                        "excluded": summary.excluded,
                        "repoIds": summary.repo_ids,
                    }),
                )
                .tag("projectId", project_id)
                .emit(tx)?;
            }
            Ok(summary)
        })
    }

    /// `project.repos.list {project_id}`: the recorded repositories, with their folders.
    pub(crate) fn project_repos_list(&self, raw: Value) -> Result<Value> {
        let id = project_id(&raw)?;
        let repos = self.project_repo_list(id)?;
        Ok(json!({
            "project_id": id,
            "repos": repos.iter().map(|r| json!({
                "name": r.name,
                "path": r.path,
                "default_branch": r.default_branch,
                "remote_url": r.remote_url,
                "source": r.source,
                "state": r.state,
            })).collect::<Vec<_>>(),
        }))
    }

    /// `project.repos.add {project_id, path}`: the person adds a repository. It must be a
    /// repository's top folder inside the project folder. A linked worktree of a recorded
    /// repository brings that entry back; the main checkout of one recorded by a linked
    /// worktree takes its place, and so does any checkout of one whose listed folder is gone.
    pub(crate) fn project_repos_add(&self, raw: Value) -> Result<Value> {
        let id = project_id(&raw)?.to_owned();
        let path = raw["path"]
            .as_str()
            .filter(|p| !p.trim().is_empty())
            .ok_or_else(|| ThreadsError::invalid("path is required"))?;
        let path = crate::service::canonical_dir(path, "path")?;
        let root = self.read(|db| project_root(db, &id))?;
        if !path.starts_with(&root) {
            return Err(ThreadsError::invalid_coded(
                codes::REPO_OUTSIDE_PROJECT,
                "Only folders inside the project can be added. Choose a repository inside the project folder.",
            ));
        }
        let git = tamma_git::Git::system()?;
        let repo = tamma_git::repos::describe(&git, &root, &path).ok_or_else(|| {
            ThreadsError::invalid_coded(
                codes::NOT_REPO_ROOT,
                "This folder is not the top folder of a Git repository.",
            )
        })?;
        let repo_path = repo.path.to_string_lossy().into_owned();
        let name = self.tx(|tx| {
            let existing = load(tx, &id)?;
            let at = now();
            let here = existing.iter().find(|r| r.path == repo_path);
            let same_repo = existing
                .iter()
                .find(|r| r.path != repo_path && r.repo_id == repo.repo_id);
            let (name, changed) = match (here, same_repo) {
                (Some(r), _) => {
                    let changed = r.state != "active"
                        || r.source != "added"
                        || r.default_branch != repo.default_branch
                        || r.remote_url != repo.remote_url
                        || r.repo_id != repo.repo_id;
                    if changed {
                        tx.execute(
                            MOVE_ROW,
                            params![
                                id,
                                r.path,
                                repo_path,
                                repo.repo_id,
                                repo.default_branch,
                                repo.remote_url,
                                "added",
                                at
                            ],
                        )?;
                    }
                    (r.name.clone(), changed)
                }
                (None, Some(r)) => {
                    let moved = moves_here(&repo.path, &r.path, &root);
                    if moved {
                        tx.execute(
                            MOVE_ROW,
                            params![
                                id,
                                r.path,
                                repo_path,
                                repo.repo_id,
                                repo.default_branch,
                                repo.remote_url,
                                "added",
                                at
                            ],
                        )?;
                    } else if r.state != "active" {
                        tx.execute(
                            "UPDATE project_repos SET state = 'active', source = 'added',
                               updated_at = ?3 WHERE project_id = ?1 AND path = ?2",
                            params![id, r.path, at],
                        )?;
                    }
                    (r.name.clone(), moved || r.state != "active")
                }
                (None, None) => {
                    let taken = existing.iter().map(|r| r.name.clone()).collect();
                    let name = pick_name(&repo.rel, &root_name(&root), &taken);
                    tx.execute(
                        "INSERT INTO project_repos (project_id, name, path, repo_id,
                           default_branch, remote_url, source, state, found_at, updated_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'added', 'active', ?7, ?7)",
                        params![
                            id,
                            name,
                            repo_path,
                            repo.repo_id,
                            repo.default_branch,
                            repo.remote_url,
                            at
                        ],
                    )?;
                    (name, true)
                }
            };
            if changed {
                person_event(tx, &id, "added")?;
            }
            Ok(name)
        })?;
        Ok(json!({"project_id": id, "name": name}))
    }

    /// `project.repos.remove {project_id, name}`: the person takes a repository out of the
    /// list. It stays out on later searches until the person adds it again.
    pub(crate) fn project_repos_remove(&self, raw: Value) -> Result<Value> {
        let id = project_id(&raw)?.to_owned();
        let name = raw["name"]
            .as_str()
            .filter(|n| !n.is_empty())
            .ok_or_else(|| ThreadsError::invalid("name is required"))?
            .to_owned();
        let name = self.tx(|tx| {
            let Some(row) = load(tx, &id)?
                .into_iter()
                .find(|r| r.name.eq_ignore_ascii_case(&name))
            else {
                return Err(ThreadsError::not_found("repository"));
            };
            if row.state != "excluded" {
                tx.execute(
                    "UPDATE project_repos SET state = 'excluded', updated_at = ?3
                     WHERE project_id = ?1 AND path = ?2",
                    params![id, row.path, now()],
                )?;
                person_event(tx, &id, "removed")?;
            }
            Ok(row.name)
        })?;
        Ok(json!({"project_id": id, "name": name, "state": "excluded"}))
    }
}

fn person_event(tx: &rusqlite::Transaction<'_>, project_id: &str, change: &str) -> Result<()> {
    let (active, ids) = active_ids(tx, project_id)?;
    ev(
        EVENT,
        json!({
            "project_id": project_id,
            "projectId": project_id,
            "by": "person",
            "change": change,
            "active": active,
            "repoIds": ids,
        }),
    )
    .tag("projectId", project_id)
    .emit(tx)?;
    Ok(())
}

fn project_id(raw: &Value) -> Result<&str> {
    raw["project_id"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ThreadsError::invalid("project_id is required"))
}

impl RepoRegistry for Threads {
    fn record_found(
        &self,
        project_id: &str,
        found: &[FoundRepo],
        on_gone: OnGone,
        stamp: &FlowStamp,
    ) -> tamma_workflows::Result<RecordSummary> {
        self.record_in(project_id, found, on_gone, stamp)
            .map_err(|e| tamma_workflows::WorkflowError::invalid(e.message))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_or_project_folder_that_is_gone_is_refused_with_its_own_code() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE projects (id TEXT PRIMARY KEY, path TEXT NOT NULL)")
            .unwrap();
        let gone = tempfile::tempdir().unwrap().path().join("moved-away");
        db.execute(
            "INSERT INTO projects (id, path) VALUES ('p1', ?1)",
            [gone.to_string_lossy()],
        )
        .unwrap();
        for (id, message) in [
            ("p1", "the project folder is not there"),
            ("p2", "the project is no longer there"),
        ] {
            let e = project_root(&db, id).unwrap_err();
            assert_eq!(
                (e.stable_code(), e.message.as_str()),
                (Some("PROJECT.GONE"), message)
            );
        }
    }

    fn taken(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn names_are_the_folder_then_the_path_then_numbered() {
        assert_eq!(pick_name("web", "shop", &taken(&[])), "web");
        assert_eq!(pick_name(".", "shop", &taken(&[])), "shop");
        assert_eq!(
            pick_name("services/api", "shop", &taken(&["api"])),
            "services-api"
        );
        assert_eq!(
            pick_name("services/api", "shop", &taken(&["api", "services-api"])),
            "services-api-2"
        );
        assert_eq!(
            pick_name("a/api", "shop", &taken(&["api", "a-api", "a-api-2"])),
            "a-api-3"
        );
    }

    #[test]
    fn names_differing_only_in_case_are_the_same_name() {
        assert_eq!(pick_name("Web", "p", &taken(&["web"])), "Web-2");
        assert_eq!(pick_name("x/API", "p", &taken(&["api"])), "x-API");
        assert_eq!(
            pick_name("x/API", "p", &taken(&["api", "X-api"])),
            "x-API-2"
        );
    }

    #[test]
    fn a_name_is_always_one_safe_folder_name() {
        assert_eq!(pick_name("my app", "p", &taken(&[])), "my-app");
        assert_eq!(pick_name("..", "p", &taken(&[])), "repo");
        assert_eq!(pick_name(".hidden", "p", &taken(&[])), "hidden");
        assert_eq!(pick_name("x/日本", "p", &taken(&[])), "--");
        for name in ["my app", "..", ".", "a/b"] {
            let n = pick_name(name, "p", &taken(&[]));
            assert!(!n.contains('/') && n != "." && n != "..", "{n}");
        }
    }

    #[test]
    fn names_windows_keeps_for_devices_are_never_used() {
        for reserved in [
            "con", "CON", "nul", "aux", "prn", "com1", "LPT9", "nul.txt", "Con.d",
        ] {
            let n = pick_name(&format!("x/{reserved}"), "p", &taken(&[]));
            assert!(!reserved_on_windows(&n), "{reserved} -> {n}");
            assert!(n.starts_with("repo-"), "{reserved} -> {n}");
        }
        for fine in [
            "com",
            "com0",
            "com10",
            "console",
            "lpt",
            "nullable",
            "auxiliary",
        ] {
            assert!(!reserved_on_windows(fine), "{fine}");
            assert_eq!(pick_name(&format!("x/{fine}"), "p", &taken(&[])), fine);
        }
    }

    #[test]
    fn one_canonical_form_only() {
        let lines = tamma_core::paths::other_canonicalizers(include_str!("project_repos.rs"));
        assert!(
            lines.is_empty(),
            "project_repos.rs canonicalizes another way on lines {lines:?}"
        );
    }
}
