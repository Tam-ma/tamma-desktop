//! This computer's side of the Tamma Desktop GitHub App: which projects are on GitHub, their
//! repository ids (read with the user's own GitHub sign-in), and what an event means locally.
//!
//! An event names a repository and an event type, nothing else. For issue events the project's
//! GitHub issue watchers look again right away (instead of at their next interval); they read
//! the issues from GitHub through the connectors, and their own rules decide whether that only
//! wakes the project's Tamma or takes on an issue (issue intake). Nothing starts work that the
//! same watcher would not have started on its next scheduled look.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, OnceLock, Weak};

use serde_json::json;
use tamma_brain_client::github::GitHubEvent;
use tamma_brain_client::{GithubHost, LocalRepo};
use tamma_connectors::error::codes;
use tamma_connectors::Connectors;

/// Who the connector records as the caller.
const PRINCIPAL: &str = "tamma:github-app";

/// Event types that can change what an issue watcher finds.
const ISSUE_EVENTS: &[&str] = &[
    "issues",
    "issue_comment",
    "sub_issues",
    "issue_dependencies",
];

#[derive(Debug)]
pub(crate) struct DaemonGithubHost {
    pub threads: Weak<tamma_threads::Threads>,
    pub workflows: Weak<tamma_workflows::Workflows>,
    pub connectors: Arc<OnceLock<Weak<Connectors>>>,
    pub workspace: Option<Arc<tamma_git::Workspace>>,
}

impl DaemonGithubHost {
    fn origin(&self, folder: &Path) -> Option<String> {
        let git = match &self.workspace {
            Some(ws) => ws.git().clone(),
            None => tamma_git::Git::system().ok()?,
        };
        let out = git
            .cmd(folder)
            .args(["remote", "get-url", "origin"])
            .run_allow_fail()
            .ok()?;
        crate::workflow_issues::github_slug(&out.text())
    }

    /// Moves up the issue watchers of `projects`, then evaluates watchers once if any moved.
    fn nudge(&self, projects: &BTreeSet<String>) {
        let Some(wf) = self.workflows.upgrade() else {
            return;
        };
        let mut moved = 0;
        for p in projects {
            match wf.github_nudge(p) {
                Ok(n) => moved += n,
                Err(e) => tracing::debug!(code = ?e.code, "github nudge failed"),
            }
        }
        if moved > 0 {
            if let Err(e) = wf.watch_tick() {
                tracing::warn!(error = %e, "watcher check after a GitHub update failed");
            }
        }
    }
}

impl GithubHost for DaemonGithubHost {
    fn github_projects(&self) -> Vec<LocalRepo> {
        let Some(threads) = self.threads.upgrade() else {
            return Vec::new();
        };
        let folders = match threads.project_folders() {
            Ok(f) => f,
            Err(e) => {
                tracing::debug!(error = %e, "project list unavailable");
                return Vec::new();
            }
        };
        folders
            .into_iter()
            .filter_map(|(project_id, project_name, folder)| {
                let repo = self.origin(Path::new(&folder))?;
                Some(LocalRepo {
                    project_id,
                    project_name,
                    repo,
                })
            })
            .collect()
    }

    fn repo_id(&self, project_id: &str, repo: &str) -> Result<u64, String> {
        let svc = self
            .connectors
            .get()
            .and_then(Weak::upgrade)
            .ok_or_else(|| "Connect GitHub in Settings → Connectors.".to_owned())?;
        let v = svc
            .call(
                "tracker.github.repo_id",
                PRINCIPAL,
                json!({"project_id": project_id, "repo": repo}),
            )
            .map_err(|e| match e.stable_code() {
                Some(codes::ACCOUNT_NOT_FOUND) => {
                    "Connect GitHub in Settings → Connectors so Tamma can find this repository."
                        .to_owned()
                }
                Some(codes::ACCOUNT_AMBIGUOUS) => {
                    "Several GitHub accounts could serve this project. Choose one for it in Settings → Connectors."
                        .to_owned()
                }
                _ => "Your GitHub sign-in couldn't read this repository.".to_owned(),
            })?;
        v["repo_id"]
            .as_u64()
            .ok_or_else(|| "Your GitHub sign-in couldn't read this repository.".to_owned())
    }

    fn deliver(&self, batch: &[(String, GitHubEvent)]) {
        let projects: BTreeSet<String> = batch
            .iter()
            .filter(|(_, e)| ISSUE_EVENTS.contains(&e.event.as_str()))
            .map(|(p, _)| p.clone())
            .collect();
        tracing::debug!(
            events = batch.len(),
            projects = projects.len(),
            "github updates received"
        );
        self.nudge(&projects);
    }

    fn reconcile(&self, project_ids: &[String]) {
        self.nudge(&project_ids.iter().cloned().collect());
    }
}
