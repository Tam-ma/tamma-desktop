//! A project's Git repositories (`project_repos`, schema 7).
//!
//! The shared flow `project.repos.discover` fills the list ([`RepoRegistry::record_found`]);
//! the person adds and takes out repositories (`project.repos.add`, `project.repos.remove`).
//! Runs use the recorded list and never guess at run time.
//!
//! * A repository the person took out stays out (`excluded`) on later searches.
//! * A recorded repository whose folder no longer holds `.git` is `missing` (or dropped, when
//!   the flow says so). One a search did not reach (a limit, or a hand-added folder deeper
//!   than the flow looks) is left as it is.
//! * Every repository is inside the project folder: one outside it is refused.
//! * Each repository has a name unique in its project, safe as a folder name: a multi-repo
//!   run puts its checkout at `runs/<run>/<name>/`.
//!
//! Paths and remote addresses stay in this table and in local replies. Events carry counts and
//! names only, and the flow id and version that changed the list.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use tamma_git::repos::FoundRepo;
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

/// A name for the repository at `rel` (relative to the project folder `root_name`), unique
/// among `taken` and safe as one folder name.
pub(crate) fn pick_name(rel: &str, root_name: &str, taken: &BTreeSet<String>) -> String {
    let safe = |s: &str| {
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
        let s = s.trim_matches('.').to_owned();
        if s.is_empty() {
            "repo".to_owned()
        } else {
            s
        }
    };
    let (base, long) = if rel == "." {
        (safe(root_name), safe(root_name))
    } else {
        (
            safe(rel.rsplit('/').next().unwrap_or(rel)),
            safe(&rel.replace('/', "-")),
        )
    };
    if !taken.contains(&base) {
        return base;
    }
    if !taken.contains(&long) {
        return long;
    }
    (2..)
        .map(|n| format!("{long}-{n}"))
        .find(|n| !taken.contains(n))
        .unwrap_or(long)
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

/// Whether `path` still holds a Git checkout's `.git`.
fn still_there(path: &str) -> bool {
    Path::new(path).join(".git").symlink_metadata().is_ok()
}

fn active_names(tx: &rusqlite::Connection, project_id: &str) -> rusqlite::Result<Vec<String>> {
    Ok(load(tx, project_id)?
        .into_iter()
        .filter(|r| r.state == "active")
        .map(|r| r.name)
        .collect())
}

impl Threads {
    /// The project's recorded repositories (paths stay on this computer).
    pub fn project_repo_list(&self, project_id: &str) -> Result<Vec<ProjectRepo>> {
        self.read(|db| Ok(load(db, project_id)?))
    }

    fn project_root(db: &rusqlite::Connection, project_id: &str) -> Result<PathBuf> {
        let path: Option<String> = db
            .query_row(
                "SELECT path FROM projects WHERE id = ?1",
                [project_id],
                |r| r.get(0),
            )
            .optional()?;
        path.map(PathBuf::from)
            .ok_or_else(|| ThreadsError::not_found("project"))
    }

    fn record_in(
        &self,
        project_id: &str,
        found: &[FoundRepo],
        on_gone: OnGone,
        stamp: &FlowStamp,
    ) -> Result<RecordSummary> {
        self.tx(|tx| {
            let root = Self::project_root(tx, project_id)?;
            let root_name = root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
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
                seen.insert(path.clone());
                match existing.get(&path) {
                    Some(r) if r.state == "excluded" => summary.excluded += 1,
                    Some(r) => {
                        let moved = r.default_branch != f.default_branch
                            || r.remote_url != f.remote_url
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
                    None => {
                        let name = pick_name(&f.rel, &root_name, &taken);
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
                if seen.contains(&r.path) || r.state != "active" || still_there(&r.path) {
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
            summary.names = active_names(tx, project_id)?;
            summary.active = u32::try_from(summary.names.len()).unwrap_or(u32::MAX);
            ev(
                EVENT,
                json!({
                    "project_id": project_id,
                    "projectId": project_id,
                    "by": "flow",
                    "flow": stamp.flow,
                    "flowVersion": stamp.flow_version,
                    "workflowId": stamp.workflow_id,
                    "trigger": stamp.trigger,
                    "active": summary.active,
                    "added": summary.added,
                    "changed": summary.changed,
                    "missing": summary.missing,
                    "forgotten": summary.forgotten,
                    "excluded": summary.excluded,
                    "names": summary.names,
                }),
            )
            .tag("projectId", project_id)
            .emit(tx)?;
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
    /// repository's top folder inside the project folder.
    pub(crate) fn project_repos_add(&self, raw: Value) -> Result<Value> {
        let id = project_id(&raw)?.to_owned();
        let path = raw["path"]
            .as_str()
            .filter(|p| !p.trim().is_empty())
            .ok_or_else(|| ThreadsError::invalid("path is required"))?;
        let path = crate::service::canonical_dir(path, "path")?;
        let root = self.read(|db| Self::project_root(db, &id))?;
        let root = std::fs::canonicalize(&root).unwrap_or(root);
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
            let name = match existing.iter().find(|r| r.path == repo_path) {
                Some(r) => {
                    tx.execute(
                        "UPDATE project_repos SET state = 'active', source = 'added',
                           default_branch = ?3, remote_url = ?4, repo_id = ?5, updated_at = ?6
                         WHERE project_id = ?1 AND path = ?2",
                        params![
                            id,
                            repo_path,
                            repo.default_branch,
                            repo.remote_url,
                            repo.repo_id,
                            at
                        ],
                    )?;
                    r.name.clone()
                }
                None => {
                    let taken = existing.iter().map(|r| r.name.clone()).collect();
                    let root_name = root
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let name = pick_name(&repo.rel, &root_name, &taken);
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
                    name
                }
            };
            person_event(tx, &id, "added")?;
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
        self.tx(|tx| {
            let changed = tx.execute(
                "UPDATE project_repos SET state = 'excluded', updated_at = ?3
                 WHERE project_id = ?1 AND name = ?2",
                params![id, name, now()],
            )?;
            if changed == 0 {
                return Err(ThreadsError::not_found("repository"));
            }
            person_event(tx, &id, "removed")?;
            Ok(())
        })?;
        Ok(json!({"project_id": id, "name": name, "state": "excluded"}))
    }
}

fn person_event(tx: &rusqlite::Transaction<'_>, project_id: &str, change: &str) -> Result<()> {
    let names = active_names(tx, project_id)?;
    ev(
        EVENT,
        json!({
            "project_id": project_id,
            "projectId": project_id,
            "by": "person",
            "change": change,
            "active": names.len(),
            "names": names,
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
}
