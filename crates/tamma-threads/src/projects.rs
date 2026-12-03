//! Local folder-backed projects. Paths stay in the local registry.
use std::path::Path;

use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::catalog::runtime_value;
use crate::{events::ev, Result, Threads, ThreadsError};

/// Read-only link between a managed worktree and its owning thread (if any).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeThreadLink {
    pub thread_id: String,
    pub project_id: Option<String>,
    pub root_workflow_id: Option<String>,
}

impl Threads {
    /// Looks up the thread that owns `worktree_id` (or whose `thread_id` matches `workflow_id`).
    pub fn worktree_link(
        &self,
        worktree_id: &str,
        workflow_id: &str,
    ) -> Result<Option<WorktreeThreadLink>> {
        self.read(|db| {
            let row: Option<(String, String, Option<String>)> = db
                .query_row(
                    "SELECT thread_id, project_id, root_workflow_id
                     FROM threads
                     WHERE worktree_id = ?1 OR thread_id = ?2
                     ORDER BY CASE WHEN worktree_id = ?1 THEN 0 ELSE 1 END
                     LIMIT 1",
                    params![worktree_id, workflow_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            Ok(row.map(
                |(thread_id, project_id, root_workflow_id)| WorktreeThreadLink {
                    thread_id,
                    project_id: (!project_id.is_empty()).then_some(project_id),
                    root_workflow_id: root_workflow_id.filter(|s| !s.is_empty()),
                },
            ))
        })
    }
    /// Standalone runs have no project selector. Only an unambiguous registration is usable.
    pub fn sole_project_path(&self) -> Result<Option<String>> {
        self.read(|db| {
            Ok(db.query_row(
                "SELECT CASE WHEN count(*)=1 THEN min(path) END FROM projects",
                [],
                |r| r.get(0),
            )?)
        })
    }

    /// Every registered project as `(id, name, folder)`. Folders stay on this computer.
    pub fn project_folders(&self) -> Result<Vec<(String, String, String)>> {
        self.read(|db| {
            let mut stmt = db.prepare("SELECT id, name, path FROM projects ORDER BY name, id")?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    /// Every repository folder a project tracks: its registered folder, then the folder of
    /// each of its threads. Folders stay on this computer.
    pub fn project_repos(&self, id: &str) -> Result<Vec<String>> {
        self.read(|db| {
            let mut stmt = db.prepare(
                "SELECT path FROM projects WHERE id = ?1
                 UNION SELECT DISTINCT repo_path FROM threads
                 WHERE project_id = ?1 AND repo_path IS NOT NULL",
            )?;
            let rows = stmt
                .query_map([id], |r| r.get::<_, String>(0))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    pub fn project_path(&self, id: &str) -> Result<Option<String>> {
        self.read(|db| {
            Ok(db
                .query_row("SELECT path FROM projects WHERE id=?1", [id], |row| {
                    row.get(0)
                })
                .optional()?)
        })
    }

    pub fn ensure_project_root(
        &self,
        id: &str,
        principal: &str,
    ) -> Result<Option<(String, String)>> {
        let registered = self.read(|db| {
            Ok(db
                .query_row("SELECT name, path FROM projects WHERE id=?1", [id], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .optional()?)
        })?;
        let Some((name, path)) = registered else {
            return self.project_repository(id);
        };
        if let Some(ws) = &self.cfg.workspace {
            ws.prune_merged(Path::new(&path))?;
        }
        let title = Path::new(&path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(id);
        // A project that cannot have its orch worktree yet (no commit, say) gets no project
        // thread for now; nothing is recorded, so the next call tries again.
        match self.thread_create(json!({"project_id":id,"repo_path":path,"title":title,"workspace_mode":"orch","command_id":format!("project-root-{id}")}), principal) {
            Err(e) if e.stable_code() == Some(crate::error::codes::WORKSPACE) => {}
            other => {
                other?;
            }
        }
        Ok(Some((name, path)))
    }

    pub(crate) fn project_change(&self, method: &str, raw: Value) -> Result<Value> {
        let field = |key: &str| {
            raw[key]
                .as_str()
                .filter(|v| !v.trim().is_empty())
                .ok_or_else(|| ThreadsError::invalid(format!("{key} is required")))
        };
        if method == "project.add" {
            let path = crate::service::canonical_dir(field("path")?, "path")?;
            let git = tamma_git::Git::system()?;
            let repo = tamma_git::RepoIdentity::discover(&git, &path)?;
            if path != repo.toplevel {
                return Err(ThreadsError::invalid(
                    "Select the root folder of a Git working tree",
                ));
            }
            if let Some(ws) = &self.cfg.workspace {
                ws.prune_merged(&path)?;
            }
            let warning = git
                .configured_identity(&path)?
                .is_none()
                .then_some(tamma_git::runner::IDENTITY_FIX);
            let legacy_path =
                std::fs::canonicalize(&path).map_err(|e| ThreadsError::invalid(e.to_string()))?;
            let legacy_path = legacy_path.to_string_lossy();
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| ThreadsError::invalid("Invalid folder name"))?;
            let path = path
                .to_str()
                .ok_or_else(|| ThreadsError::invalid("Folder path must be UTF-8"))?;
            return self.tx(|tx| {
                // Adopt the pre-registration chat project once, retaining its history.
                let first = tx.execute("INSERT OR IGNORE INTO meta(key,value) VALUES ('default_project_bound','1')", [])? == 1;
                let candidate = if first { "default".to_owned() } else { Uuid::now_v7().to_string() };
                tx.execute(
                    "INSERT INTO projects(id,name,path) SELECT ?1,?2,?3 WHERE NOT EXISTS (SELECT 1 FROM projects WHERE path IN (?3,?4))",
                    params![candidate, name, path, legacy_path],
                )?;
                let (id, name): (String, String) = tx.query_row(
                    "SELECT id,name FROM projects WHERE path IN (?1,?2)", params![path, legacy_path],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                ev("PROJECT.REGISTRATION.RECORDED", json!({"project_id":id,"projectId":id,"name":name,"registered":true}))
                    .tag("projectId", &id).emit(tx)?;
                Ok(json!({"project_id":id,"name":name,"path":path,"git_identity_warning":warning}))
            });
        }
        let id = field("project_id")?;
        self.tx(|tx| {
            let (changed, event, payload) = if method == "project.rename" {
                let name = field("name")?.trim();
                if name.len() > 200 || name.chars().any(char::is_control) {
                    return Err(ThreadsError::invalid("Invalid project name"));
                }
                (
                    tx.execute("UPDATE projects SET name=?1 WHERE id=?2", params![name, id])?,
                    "PROJECT.REGISTRATION.RECORDED",
                    json!({"project_id":id,"projectId":id,"name":name,"registered":true}),
                )
            } else {
                (
                    tx.execute("DELETE FROM projects WHERE id=?1", [id])?,
                    "PROJECT.REGISTRATION.REMOVED",
                    json!({"project_id":id,"projectId":id}),
                )
            };
            if changed == 0 {
                return Err(ThreadsError::not_found("Unknown project"));
            }
            ev(event, payload).tag("projectId", id).emit(tx)?;
            Ok(json!({"project_id":id}))
        })
    }
}

/// The project setting `project.jev_reasoning` (#245).
const JEV_REASONING_PATH: &str = "project.jev_reasoning";

impl Threads {
    /// The registered folder of `project_id`, or `NOT_FOUND`.
    fn registered_folder(&self, raw: &Value) -> Result<(String, std::path::PathBuf)> {
        let id = raw["project_id"]
            .as_str()
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| ThreadsError::invalid("project_id is required"))?;
        let path = self
            .project_path(id)?
            .ok_or_else(|| ThreadsError::not_found("Unknown project"))?;
        Ok((id.to_owned(), std::path::PathBuf::from(path)))
    }

    /// `project.jev_reasoning.get {project_id}`: whether the project's Tamma may ask Jev
    /// (`jev.decide`). The effective value: Tamma-owned runtime config only, never a file in
    /// the repository, and off when the config is broken. Answering still needs Fast decisions
    /// consent and a key.
    pub(crate) fn project_jev_reasoning_get(&self, raw: Value) -> Result<Value> {
        let (id, folder) = self.registered_folder(&raw)?;
        let enabled = self.workflow_project_config(&folder)?["jev_reasoning"] == true;
        Ok(json!({"project_id": id, "enabled": enabled}))
    }

    /// `project.jev_reasoning.set {project_id, enabled}`: writes the project's runtime row
    /// (never a repository file) and records `PROJECT.JEV_REASONING.CHANGED` with the project
    /// id and the new value only (no paths, no text).
    pub(crate) fn project_jev_reasoning_set(&self, raw: Value) -> Result<Value> {
        let enabled = raw["enabled"]
            .as_bool()
            .ok_or_else(|| ThreadsError::invalid("enabled must be true or false"))?;
        if raw.as_object().is_some_and(|m| {
            m.keys()
                .any(|k| !matches!(k.as_str(), "project_id" | "enabled"))
        }) {
            return Err(ThreadsError::invalid(
                "only project_id and enabled may be given",
            ));
        }
        let (id, folder) = self.registered_folder(&raw)?;
        let effective = std::cell::Cell::new(false);
        // Under the config lock, in the write's own transaction.
        let hook = |after: &crate::config::Resolved, runtime: &[(String, Value)]| {
            // A broken config keeps Jev reasoning off: turning it on now would only store a
            // value that silently takes effect once someone fixes the files.
            if enabled && after.has_errors() {
                return Err(ThreadsError::invalid_coded(
                    crate::error::codes::CONFIG_INVALID,
                    "this project's Tamma settings have errors; fix them before turning Jev \
                     reasoning on",
                ));
            }
            let on = runtime_value(runtime, JEV_REASONING_PATH) == Some(&json!(true));
            effective.set(on && !after.has_errors());
            Ok(vec![ev(
                "PROJECT.JEV_REASONING.CHANGED",
                json!({"project_id": id, "projectId": id, "enabled": effective.get()}),
            )
            .tag("projectId", &id)])
        };
        let applied = self.apply_hooked(
            Some(&folder),
            Some("runtime"),
            vec![crate::catalog::Edit {
                path: JEV_REASONING_PATH.into(),
                value: Some(json!(enabled)),
            }],
            None,
            &[],
            Some(&hook),
        )?;
        let effective = effective.get();
        Ok(json!({
            "project_id": id,
            "enabled": effective,
            "generation": applied["generation"],
        }))
    }
}
