//! This computer's side of the Tamma Desktop GitHub App: which projects are on GitHub, their
//! repository ids (read with the user's own GitHub sign-in), and what an event means locally.
//!
//! An event names a repository and an event type, nothing else. For issue events the project's
//! GitHub issue watchers look again right away (instead of at their next interval); they read
//! the issues from GitHub through the connectors, and their own rules decide whether that only
//! wakes the project's Tamma or takes on an issue (issue intake). Nothing starts work that the
//! same watcher would not have started on its next scheduled look.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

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

/// At most one watcher nudge per project in this window; events inside it are coalesced into
/// one trailing nudge at its end.
const NUDGE_WINDOW: Duration = Duration::from_secs(12);

/// Whether an event can change what an issue watcher finds. Comments on pull requests arrive
/// as `issue_comment` too; they are not issue activity.
pub(crate) fn is_issue_event(e: &GitHubEvent) -> bool {
    ISSUE_EVENTS.contains(&e.event.as_str())
        && !(e.event == "issue_comment" && e.on_pull_request == Some(true))
}

type Nudge = Arc<dyn Fn(&BTreeSet<String>) + Send + Sync>;

/// Rate-limits nudges per project: the first event nudges at once, the rest of a burst (even
/// across several poll answers) waits for one nudge at the end of the window, so a flood of
/// events costs a project at most one GitHub look per window.
pub(crate) struct Debouncer {
    window: Duration,
    nudge: Nudge,
    state: Arc<Mutex<DebounceState>>,
}

#[derive(Default)]
struct DebounceState {
    last: HashMap<String, Instant>,
    scheduled: HashSet<String>,
}

impl std::fmt::Debug for Debouncer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Debouncer")
            .field("window", &self.window)
            .finish_non_exhaustive()
    }
}

impl Debouncer {
    pub(crate) fn new(window: Duration, nudge: Nudge) -> Self {
        Debouncer {
            window,
            nudge,
            state: Arc::new(Mutex::new(DebounceState::default())),
        }
    }

    pub(crate) fn offer(&self, projects: &BTreeSet<String>) {
        let now = Instant::now();
        let mut due = BTreeSet::new();
        let mut later: Vec<(String, Duration)> = Vec::new();
        {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            for p in projects {
                if st.scheduled.contains(p) {
                    continue;
                }
                match st.last.get(p).copied() {
                    Some(t) if now.duration_since(t) < self.window => {
                        st.scheduled.insert(p.clone());
                        later.push((p.clone(), self.window - now.duration_since(t)));
                    }
                    _ => {
                        st.last.insert(p.clone(), now);
                        due.insert(p.clone());
                    }
                }
            }
        }
        if !due.is_empty() {
            (self.nudge)(&due);
        }
        for (project, wait) in later {
            let state = self.state.clone();
            let nudge = self.nudge.clone();
            std::thread::spawn(move || {
                std::thread::sleep(wait);
                {
                    let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
                    st.scheduled.remove(&project);
                    st.last.insert(project.clone(), Instant::now());
                }
                nudge(&BTreeSet::from([project]));
            });
        }
    }
}

#[derive(Debug)]
pub(crate) struct DaemonGithubHost {
    pub threads: Weak<tamma_threads::Threads>,
    pub connectors: Arc<OnceLock<Weak<Connectors>>>,
    pub workspace: Option<Arc<tamma_git::Workspace>>,
    debounce: Debouncer,
}

impl DaemonGithubHost {
    pub(crate) fn new(
        threads: Weak<tamma_threads::Threads>,
        workflows: Weak<tamma_workflows::Workflows>,
        connectors: Arc<OnceLock<Weak<Connectors>>>,
        workspace: Option<Arc<tamma_git::Workspace>>,
    ) -> Self {
        DaemonGithubHost {
            threads,
            connectors,
            workspace,
            debounce: Debouncer::new(
                NUDGE_WINDOW,
                Arc::new(move |projects: &BTreeSet<String>| nudge(&workflows, projects)),
            ),
        }
    }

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
}

/// Moves up the issue watchers of `projects`, then evaluates watchers once if any moved.
fn nudge(workflows: &Weak<tamma_workflows::Workflows>, projects: &BTreeSet<String>) {
    {
        let Some(wf) = workflows.upgrade() else {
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
                json!({"project_id": project_id, "repo": repo, "host": "github.com"}),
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
        // The connector runs in this process and answers `{"repo_id": <u64>}` on success; it
        // checks GitHub's own answer itself (`github_repo_id`).
        Ok(v["repo_id"]
            .as_u64()
            .expect("tracker.github.repo_id always answers a u64 repo_id"))
    }

    fn deliver(&self, batch: &[(String, GitHubEvent)]) {
        let projects: BTreeSet<String> = batch
            .iter()
            .filter(|(_, e)| is_issue_event(e))
            .map(|(p, _)| p.clone())
            .collect();
        tracing::debug!(
            events = batch.len(),
            projects = projects.len(),
            "github updates received"
        );
        self.debounce.offer(&projects);
    }

    fn reconcile(&self, project_ids: &[String]) {
        self.debounce.offer(&project_ids.iter().cloned().collect());
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn ev(event: &str, on_pr: Option<bool>) -> GitHubEvent {
        GitHubEvent {
            event: event.into(),
            on_pull_request: on_pr,
            ..Default::default()
        }
    }

    #[test]
    fn pull_request_comments_are_not_issue_activity() {
        assert!(is_issue_event(&ev("issues", None)));
        assert!(is_issue_event(&ev("issue_comment", None)));
        assert!(is_issue_event(&ev("issue_comment", Some(false))));
        assert!(!is_issue_event(&ev("issue_comment", Some(true))));
        assert!(is_issue_event(&ev("sub_issues", None)));
        assert!(!is_issue_event(&ev("pull_request", None)));
        assert!(!is_issue_event(&ev("check_run", None)));
    }

    #[test]
    fn a_burst_of_events_nudges_each_project_once_now_and_once_at_the_end() {
        let calls: Arc<Mutex<Vec<BTreeSet<String>>>> = Arc::default();
        let seen = calls.clone();
        let d = Debouncer::new(
            Duration::from_millis(150),
            Arc::new(move |p: &BTreeSet<String>| seen.lock().unwrap().push(p.clone())),
        );
        assert!(format!("{d:?}").contains("window"));
        crate::test_support::poison(&d.state);
        let a = BTreeSet::from(["a".to_owned()]);
        let ab = BTreeSet::from(["a".to_owned(), "b".to_owned()]);
        d.offer(&a);
        // Many more for `a` (as from several poll answers), and a first one for `b`.
        for _ in 0..20 {
            d.offer(&a);
        }
        d.offer(&ab);
        {
            let c = calls.lock().unwrap();
            assert_eq!(c.len(), 2, "{c:?}");
            assert_eq!(c[0], a);
            assert_eq!(c[1], BTreeSet::from(["b".to_owned()]));
        }
        std::thread::sleep(Duration::from_millis(400));
        let c = calls.lock().unwrap();
        // One trailing nudge for `a` covers the whole burst; `b` had nothing after its first.
        assert_eq!(c.len(), 3, "{c:?}");
        assert_eq!(c[2], a);
    }
    #[test]
    fn missing_github_accounts_tell_the_project_where_to_connect() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = tamma_connectors::ConnectorsConfig::new(dir.path().to_owned());
        cfg.vault = Some(Arc::new(tamma_connectors::vault::MemoryVault::new()));
        cfg.transport = Arc::new(tamma_connectors::testing::FakeProviders::new());
        let connectors = Arc::new(Connectors::open(cfg, tamma_connectors::null_sink()).unwrap());
        let slot = Arc::new(OnceLock::new());
        slot.set(Arc::downgrade(&connectors)).unwrap();
        let host = DaemonGithubHost::new(Weak::new(), Weak::new(), slot, None);
        assert_eq!(
            host.repo_id("project", "sample/project").unwrap_err(),
            "Connect GitHub in Settings → Connectors so Tamma can find this repository."
        );
    }

    #[test]
    fn repository_lookup_requires_a_live_connector() {
        let host = DaemonGithubHost::new(Weak::new(), Weak::new(), Arc::default(), None);
        assert!(host.github_projects().is_empty());
        assert_eq!(
            host.repo_id("p", "sample/project").unwrap_err(),
            "Connect GitHub in Settings → Connectors."
        );
    }
}
