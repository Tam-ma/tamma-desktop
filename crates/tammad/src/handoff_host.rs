//! The host side of the cross-project hand-off tools: projects and threads live in the
//! threads store, so the workflow runtime reaches them through [`ProjectHost`].

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Value};
use tamma_threads::Threads;
use tamma_workflows::handoff::{HostProject, HostThread, ProjectHost, Workspace};
use tamma_workflows::WorkflowError;

/// Who the threads store records for changes made by a project's Tamma.
const PRINCIPAL: &str = "tamma:handoff";

#[derive(Debug)]
pub(crate) struct ThreadsHost {
    pub(crate) threads: Arc<Threads>,
}

fn err(e: tamma_threads::ThreadsError) -> WorkflowError {
    WorkflowError::invalid(e.message)
}

/// A folder name for a project title: letters, digits, `-` and `_`.
fn folder_name(title: &str) -> String {
    let mut out = String::new();
    for c in title.trim().chars() {
        if c.is_alphanumeric() || c == '-' || c == '_' {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches('-').to_owned();
    if out.is_empty() {
        "project".into()
    } else {
        out
    }
}

/// `base` when the repository has it, else `HEAD` (a new project has no `origin` yet).
fn base_or_head(repo: &Path, base: &str) -> String {
    let known = tamma_git::Git::system().is_ok_and(|git| {
        git.cmd(repo)
            .args(["rev-parse", "--verify", "--quiet", "--end-of-options"])
            .arg(format!("{base}^{{commit}}"))
            .run_allow_fail()
            .is_ok_and(|o| o.success())
    });
    if known {
        base.to_owned()
    } else {
        "HEAD".to_owned()
    }
}

/// A thread from the threads service's view of a `ThreadRow` (`tamma_threads::ThreadRow::view`).
/// Both `thread.create` and `thread_view` answer with that view, built in this process from a
/// row whose `thread_id`, `project_id`, `title` and `work_state` are `String`s, so every field
/// is always there.
fn host_thread(v: &Value) -> HostThread {
    let field = |key: &str| {
        v[key]
            .as_str()
            .unwrap_or_else(|| panic!("a thread view always carries `{key}` as a string"))
            .to_owned()
    };
    HostThread {
        thread_id: field("thread_id"),
        project_id: field("project_id"),
        title: field("title"),
        work_state: field("work_state"),
    }
}

impl ProjectHost for ThreadsHost {
    fn projects(&self) -> tamma_workflows::Result<Vec<HostProject>> {
        Ok(self
            .threads
            .project_folders()
            .map_err(err)?
            .into_iter()
            .map(|(id, title, path)| HostProject {
                id,
                title,
                workspace_root: PathBuf::from(path),
            })
            .collect())
    }

    fn register(&self, folder: &Path) -> tamma_workflows::Result<HostProject> {
        let v = self
            .threads
            .call("project.add", PRINCIPAL, json!({"path": folder}))
            .map_err(err)?;
        Ok(HostProject {
            id: v["project_id"].as_str().unwrap_or_default().to_owned(),
            title: v["name"].as_str().unwrap_or_default().to_owned(),
            workspace_root: PathBuf::from(v["path"].as_str().unwrap_or_default()),
        })
    }

    fn default_folder(&self, title: &str) -> tamma_workflows::Result<PathBuf> {
        // Next to the existing projects, else in a Projects folder in the home folder.
        let beside = self
            .threads
            .project_folders()
            .map_err(err)?
            .into_iter()
            .find_map(|(_, _, path)| Path::new(&path).parent().map(Path::to_path_buf));
        let parent = match beside {
            Some(p) => p,
            None => std::env::var_os("HOME")
                .map(|h| PathBuf::from(h).join("Projects"))
                .ok_or_else(|| WorkflowError::invalid("Name the folder for the new project."))?,
        };
        Ok(parent.join(folder_name(title)))
    }

    fn create_thread(
        &self,
        project_id: &str,
        title: &str,
        task: &str,
        workspace: &Workspace,
    ) -> tamma_workflows::Result<HostThread> {
        let mut raw = json!({"project_id": project_id, "title": title, "task": task,
                             "kind": "interactive"});
        match workspace {
            Workspace::Root => raw["workspace_mode"] = json!("shared"),
            Workspace::Worktree { base_ref } => {
                let folder = self
                    .threads
                    .project_path(project_id)
                    .map_err(err)?
                    .ok_or_else(|| WorkflowError::invalid("That project has no folder."))?;
                raw["workspace_mode"] = json!("worktree");
                raw["base_ref"] = json!(base_or_head(Path::new(&folder), base_ref));
            }
        }
        let v = self
            .threads
            .call("thread.create", PRINCIPAL, raw)
            .map_err(err)?;
        Ok(host_thread(&v))
    }

    fn thread(&self, thread_id: &str) -> tamma_workflows::Result<Option<HostThread>> {
        Ok(self
            .threads
            .thread_view(thread_id)
            .map_err(err)?
            .as_ref()
            .map(host_thread))
    }

    fn project_thread(&self, project_id: &str) -> tamma_workflows::Result<Option<String>> {
        self.threads.project_thread(project_id).map_err(err)
    }

    /// The same `project.git_init` the person's own click in Desktop runs: the folder checks,
    /// `git init` only, and the events that light up the project's Git features.
    fn init_git(&self, project_id: &str, _folder: &Path) -> tamma_workflows::Result<bool> {
        match self.threads.call(
            "project.git_init",
            PRINCIPAL,
            json!({"project_id": project_id}),
        ) {
            Ok(_) => Ok(true),
            Err(e) if e.stable_code() == Some(tamma_git::init::InitError::AlreadyGit.code()) => {
                Ok(false)
            }
            Err(e) => Err(err(e)),
        }
    }
}

impl tamma_workflows::tools::ThreadHistorySource for ThreadsHost {
    fn thread_history(
        &self,
        query: &tamma_workflows::tools::ThreadHistoryQuery,
    ) -> tamma_workflows::Result<Value> {
        self.threads
            .thread_history_for_workflow(
                &query.project_id,
                query.caller_thread_id.as_deref(),
                query.thread_id.as_deref(),
                query.workflow_id.as_deref(),
                query.predecessor,
                query.before_ordinal,
                query.limit,
            )
            .map_err(|e| {
                let mut wf_err = WorkflowError::new(e.code, e.message);
                wf_err.data = e.data;
                wf_err
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_names_are_plain() {
        assert_eq!(folder_name("Billing API"), "Billing-API");
        assert_eq!(folder_name("  ../x  "), "x");
        assert_eq!(folder_name("///"), "project");
    }

    #[test]
    fn root_handoff_creates_a_shared_thread_in_a_git_project() {
        let dir = tempfile::Builder::new()
            .prefix("handoff")
            .tempdir()
            .expect("create handoff fixture");
        let root = tamma_core::StateRoot::open(&dir.path().join("state")).expect("open state root");
        let config = tamma_threads::ThreadsConfig::for_state_root(&root);
        let host = ThreadsHost {
            threads: Arc::new(
                Threads::open(config, tamma_threads::null_sink()).expect("open threads"),
            ),
        };
        let folder = dir.path().join("project");
        std::fs::create_dir(&folder).expect("create project folder");
        let project = host.register(&folder).expect("register project");
        assert!(host.init_git(&project.id, &folder).expect("initialize Git"));

        let thread = host
            .create_thread(&project.id, "Review", "Check totals", &Workspace::Root)
            .expect("create a root handoff thread");
        let row = host
            .threads
            .thread_view(&thread.thread_id)
            .expect("read thread")
            .expect("thread exists");
        assert_eq!(row["workspace_mode"], "shared");
    }
}

#[cfg(test)]
#[path = "handoff_host/tests/project_lifecycle.rs"]
mod project_lifecycle;
