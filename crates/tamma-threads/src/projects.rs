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
        // A project that cannot have its orch worktree yet (no commit, say, or a question about
        // its git settings only the person answers) gets no project
        // thread for now; nothing is recorded, so the next call tries again.
        match self.thread_create(json!({"project_id":id,"repo_path":path,"title":title,"workspace_mode":"orch","command_id":format!("project-root-{id}")}), principal) {
            Err(e)
                if matches!(
                    e.stable_code(),
                    Some(
                        crate::error::codes::WORKSPACE
                            | tamma_git::error::REPOSITORY_PROGRAMS_CODE
                    )
                ) => {}
            other => {
                other?;
            }
        }
        Ok(Some((name, path)))
    }

    /// The checks for a folder without Git, which nothing else vouches for: never the top of
    /// a drive, the home folder or a folder above it, a hidden folder, Tamma's own data, or a
    /// folder whose `.git` (or bare repository) Git couldn't read.
    fn plain_folder_check(&self, path: &Path) -> Result<()> {
        use std::path::Component;
        let refuse = || {
            ThreadsError::invalid_coded(
                crate::error::codes::FOLDER_REFUSED,
                "Choose a folder of your own: not your home folder, the top of a drive, a hidden folder or Tamma's data folder.",
            )
        };
        let hidden = path.components().any(
            |c| matches!(c, Component::Normal(part) if part.to_string_lossy().starts_with('.')),
        );
        let real = |p: std::path::PathBuf| tamma_core::paths::canonicalize(&p).unwrap_or(p);
        let home = ["HOME", "USERPROFILE"]
            .iter()
            .filter_map(std::env::var_os)
            .filter(|h| !h.is_empty())
            .map(|h| real(h.into()))
            .collect::<Vec<_>>();
        let data = [
            self.cfg.global_dir.clone(),
            self.cfg.root.parent().map(Path::to_path_buf),
        ]
        .into_iter()
        .flatten()
        .map(real)
        .collect::<Vec<_>>();
        if path.parent().is_none()
            || hidden
            || home.iter().any(|h| h.starts_with(path))
            || data.iter().any(|d| path.starts_with(d))
        {
            return Err(refuse());
        }
        let bare = ["HEAD", "objects", "refs"]
            .iter()
            .all(|p| path.join(p).exists());
        if path.join(".git").exists() || bare {
            return Err(ThreadsError::invalid_coded(
                crate::error::codes::GIT_UNREADABLE,
                "Git can't read this folder's repository. Check that Git is installed and the folder is yours, then try again.",
            ));
        }
        Ok(())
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
            // A folder with Git must be its repository's top folder. A folder without Git is a
            // project too, with no Git features; Tamma never makes a repository in it.
            let git = tamma_git::Git::system().ok();
            let repo = match &git {
                Some(git) => match tamma_git::RepoIdentity::discover(git, &path) {
                    Ok(repo) => Some(repo),
                    Err(e) if e.stable_code() == Some(tamma_git::error::NOT_A_REPOSITORY_CODE) => {
                        None
                    }
                    Err(e) => return Err(e.into()),
                },
                None => None,
            };
            let warning = match (&repo, &git) {
                (Some(repo), Some(git)) => {
                    if path != repo.toplevel {
                        return Err(ThreadsError::invalid_coded(
                            crate::error::codes::NOT_REPO_ROOT,
                            "This folder is inside a Git repository. Add the repository's top folder instead.",
                        ));
                    }
                    if let Some(ws) = &self.cfg.workspace {
                        ws.prune_merged(&path)?;
                    }
                    git.configured_identity(&path)?
                        .is_none()
                        .then_some(tamma_git::runner::IDENTITY_FIX)
                }
                _ => {
                    self.plain_folder_check(&path)?;
                    None
                }
            };
            let has_git = repo.is_some();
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
                ev("PROJECT.REGISTRATION.RECORDED", json!({"project_id":id,"projectId":id,"name":name,"registered":true,"git":has_git}))
                    .tag("projectId", &id).emit(tx)?;
                Ok(json!({"project_id":id,"name":name,"path":path,"git":has_git,"git_identity_warning":warning}))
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

/// One `git init` at a time, so two requests can't both find no repository and both make one.
static GIT_INIT: std::sync::Mutex<()> = std::sync::Mutex::new(());

impl Threads {
    /// The registered folder of `project_id` by its real path, refused when it moved or is gone.
    fn registered_real_folder(&self, raw: &Value) -> Result<(String, std::path::PathBuf)> {
        let (id, folder) = self.registered_folder(raw)?;
        let refused = || {
            ThreadsError::invalid_coded(
                tamma_git::init::InitError::NotAFolder.code(),
                tamma_git::init::InitError::NotAFolder.to_string(),
            )
        };
        let real = tamma_core::paths::canonicalize(&folder).map_err(|_| refused())?;
        if real != folder || !real.is_dir() {
            return Err(refused());
        }
        Ok((id, real))
    }

    /// `project.git_status {project_id}`: whether the project's folder has Git now (`git`) and
    /// the branch its `HEAD` names. Read each time, so a repository made later shows at once.
    pub(crate) fn project_git_status(&self, raw: Value) -> Result<Value> {
        let (id, folder) = self.registered_folder(&raw)?;
        let path = folder.to_string_lossy();
        let git = !self.without_git(&path);
        let branch = if git {
            tamma_git::Git::system()
                .ok()
                .and_then(|g| tamma_git::init::head_branch(&g, &folder))
        } else {
            None
        };
        Ok(json!({"project_id": id, "git": git, "branch": branch}))
    }

    /// `project.git_programs.get {project_id}`: the programs the project's own Git settings name,
    /// the files of the project they run, and what the person said about them. The settings'
    /// text can hold anything the project chose, so only Tamma Desktop reads it.
    pub(crate) fn project_git_programs(&self, raw: Value) -> Result<Value> {
        let (id, folder) = self.registered_folder(&raw)?;
        if self.without_git(&folder.to_string_lossy()) {
            return Ok(json!({"project_id": id, "state": "none"}));
        }
        let git = tamma_git::Git::system()?;
        git_programs_json(&id, &git.programs_standing(&folder)?)
    }

    /// `project.git_programs.answer {project_id, fingerprint, use}`: the person's answer to
    /// exactly the question they were shown. Only the person in Tamma Desktop's own session, at
    /// every level. Records `PROJECT.GIT.PROGRAMS_ANSWERED` with counts only.
    pub(crate) fn project_git_programs_answer(&self, raw: Value) -> Result<Value> {
        let uses = raw["use"]
            .as_bool()
            .ok_or_else(|| ThreadsError::invalid("use must be true or false"))?;
        let fingerprint = raw["fingerprint"]
            .as_str()
            .ok_or_else(|| ThreadsError::invalid("fingerprint is required"))?;
        let (id, folder) = self.registered_folder(&raw)?;
        let answer = if uses {
            tamma_git::program_answers::Answer::Use
        } else {
            tamma_git::program_answers::Answer::Stop
        };
        let git = tamma_git::Git::system()?;
        let standing = git.answer_programs(&folder, fingerprint, answer)?;
        let question = standing.question.as_ref();
        let programs = question.map_or(0, |q| q.programs.len());
        let files = question.map_or(0, |q| q.files.len());
        self.tx(|tx| {
            ev(
                "PROJECT.GIT.PROGRAMS_ANSWERED",
                json!({"project_id": id, "projectId": id, "use": uses,
                       "programs": programs, "files": files}),
            )
            .tag("projectId", &id)
            .emit(tx)
        })?;
        git_programs_json(&id, &standing)
    }

    /// `project.claude_extensions.get {project_id}`: the Claude MCP servers and plugins a
    /// project's own files configure, and the person's computer-only approval state for each exact
    /// definition. Only Tamma Desktop reads it.
    pub(crate) fn project_claude_extensions(&self, raw: Value) -> Result<Value> {
        let (id, folder) = self.registered_folder(&raw)?;
        let standing = tamma_providers::project_claude::standing(&folder);
        claude_extensions_json(&id, &standing)
    }

    /// `project.claude_extensions.answer {project_id, entry_id, digest, allow}`: the person's
    /// computer-only decision for one exact project MCP server or plugin definition. Records
    /// `PROJECT.CLAUDE.EXTENSIONS_ANSWERED` with counts and kind only (never names, commands, URLs,
    /// or paths).
    pub(crate) fn project_claude_extensions_answer(&self, raw: Value) -> Result<Value> {
        let allow = raw["allow"]
            .as_bool()
            .ok_or_else(|| ThreadsError::invalid("allow must be true or false"))?;
        let entry_id = raw["entry_id"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| ThreadsError::invalid("entry_id is required"))?;
        let digest = raw["digest"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| ThreadsError::invalid("digest is required"))?;
        let (id, folder) = self.registered_folder(&raw)?;
        let (standing, kind) =
            tamma_providers::project_claude::answer(&folder, entry_id, digest, allow)
                .map_err(|msg| ThreadsError::conflict("PROJECT.CLAUDE.CHANGED", msg))?;
        let approved = standing
            .entries
            .iter()
            .filter(|e| e.state == tamma_providers::project_claude::EntryState::Approved)
            .count();
        let pending = standing
            .entries
            .iter()
            .filter(|e| e.state == tamma_providers::project_claude::EntryState::Asked)
            .count();
        self.tx(|tx| {
            ev(
                "PROJECT.CLAUDE.EXTENSIONS_ANSWERED",
                json!({
                    "project_id": id,
                    "projectId": id,
                    "kind": kind,
                    "allow": allow,
                    "approved": approved,
                    "pending": pending,
                }),
            )
            .tag("projectId", &id)
            .emit(tx)
        })?;
        claude_extensions_json(&id, &standing)
    }

    /// `project.git_init {project_id}`: makes the registered project folder itself a Git
    /// repository (`git.init`), only because the person asked: their own click in Desktop, or
    /// Tamma's `project_create` with `git`, which went through the dial first. Never a parent
    /// folder, the home folder, the top of a drive, a hidden folder or Tamma's data; never a
    /// folder inside a repository, and an existing `.git` is never touched. `git init` only:
    /// no template, hook, file or commit. Records `PROJECT.GIT.INITIALIZED` and the project's
    /// registration again with `git: true`, so its Git features (branch, worktrees, coding
    /// runs) work without adding the project again.
    pub(crate) fn project_git_init(&self, raw: Value, principal: &str) -> Result<Value> {
        if raw
            .as_object()
            .is_some_and(|m| m.keys().any(|k| k != "project_id"))
        {
            return Err(ThreadsError::invalid("only project_id may be given"));
        }
        let (id, folder) = self.registered_real_folder(&raw)?;
        let coded =
            |e: tamma_git::init::InitError| ThreadsError::invalid_coded(e.code(), e.to_string());
        let _one = GIT_INIT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let git = tamma_git::Git::system()
            .map_err(|_| coded(tamma_git::init::InitError::GitUnavailable))?;
        // Already a repository (a `.git` folder, file or link, or a bare layout), or inside one:
        // say which, before the folder checks (which would call a `.git` unreadable).
        if tamma_git::init::already_git(&folder) {
            return Err(coded(tamma_git::init::InitError::AlreadyGit));
        }
        if let Ok(repo) = tamma_git::RepoIdentity::discover(&git, &folder) {
            return Err(coded(if repo.toplevel == folder {
                tamma_git::init::InitError::AlreadyGit
            } else {
                tamma_git::init::InitError::InsideRepository
            }));
        }
        self.plain_folder_check(&folder)?;
        tamma_git::init::init_repository(&git, &folder).map_err(coded)?;
        let branch = tamma_git::init::head_branch(&git, &folder);
        let warning = git
            .configured_identity(&folder)
            .ok()
            .flatten()
            .is_none()
            .then_some(tamma_git::runner::IDENTITY_FIX);
        let name = self.read(|db| {
            Ok(
                db.query_row("SELECT name FROM projects WHERE id=?1", [&id], |r| {
                    r.get::<_, String>(0)
                })?,
            )
        })?;
        self.tx(|tx| {
            ev(
                "PROJECT.GIT.INITIALIZED",
                json!({"project_id": id, "projectId": id, "action": "git.init", "by": principal}),
            )
            .tag("projectId", &id)
            .emit(tx)?;
            ev(
                "PROJECT.REGISTRATION.RECORDED",
                json!({"project_id": id, "projectId": id, "name": name, "registered": true,
                       "git": true, "branch": branch}),
            )
            .tag("projectId", &id)
            .emit(tx)?;
            Ok(())
        })?;
        Ok(
            json!({"project_id": id, "git": true, "branch": branch, "git_identity_warning": warning}),
        )
    }
}

fn git_programs_json(id: &str, standing: &tamma_git::program_answers::Standing) -> Result<Value> {
    let question = standing.question.as_ref();
    Ok(json!({
        "project_id": id,
        "state": standing.state,
        "waiting": standing.waiting,
        "fingerprint": standing.fingerprint,
        "answerable": standing.answerable,
        "changed": standing.changed,
        "programs": question.map(|q| &q.programs),
        "named_in": question.map(|q| &q.named_in),
        "files": question.map(|q| q.files.keys().collect::<Vec<_>>()),
        "elsewhere": question.map(|q| &q.elsewhere),
        "unread": question.map(tamma_git::program_answers::Question::unread),
    }))
}

fn claude_extensions_json(
    id: &str,
    standing: &tamma_providers::project_claude::Standing,
) -> Result<Value> {
    Ok(json!({
        "project_id": id,
        "state": standing.state,
        "waiting": standing.waiting,
        "fingerprint": standing.fingerprint,
        "entries": standing.entries,
    }))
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
