//! The issue tracker behind Tamma's built-in issue tools: GitHub and Linear through the
//! connector runtime, bound to the calling project.
//!
//! GitHub calls are scoped to the project's own `origin` repository: `#123` resolves to it, and
//! a reference naming any other repository is refused. Linear calls use only a Linear account
//! bound to this project (never another project's, nor a lone account bound to none).
//! The tool call was already decided by the project's governance gate; the connector still
//! applies its own rule for `effect:tracker.issue.update`, and a mutation counts as confirmed
//! only when a person at Tamma Desktop confirmed the call.
//!
//! [`issue_sources`] registers this backend for GitHub and Linear. The local tracker has no
//! store yet ([`NoIssueTracker`] serves no project), so a project with neither keeps today's
//! "connect a tracker" answer until the local tracker lands.
use std::path::Path;
use std::sync::{Arc, OnceLock, Weak};

use serde_json::{json, Value};
use tamma_connectors::error::codes;
use tamma_connectors::Connectors;
use tamma_git::Workspace;
use tamma_workflows::issue_sources::IssueSources;
use tamma_workflows::issues::{
    cannot_yet, AlertItem, AlertKind, AlertQuery, AlertRef, AlertSource, AlertSummary, FindKind,
    FindQuery, FoundIssue, Issue, IssueChange, IssueContext, IssueRef, IssueState, IssueSummary,
    IssueTracker, NewIssue, NoIssueTracker, Tracker, AUTO_LABEL, TRIAGING_LABEL,
};
use tamma_workflows::ports::PortError;

/// Who the connector records as the actor of tool mutations.
const PRINCIPAL: &str = "tamma:issue-tools";
/// Most labels the connector adds or removes in one update.
const MAX_LABELS: usize = 20;

/// The project's issue sources: this backend for GitHub and Linear, and no local tracker yet.
pub(crate) fn issue_sources(backend: ConnectorIssues) -> IssueSources {
    let backend = Arc::new(backend);
    IssueSources::new()
        .with(Tracker::Github, backend.clone())
        .with(Tracker::Linear, backend)
        .with(Tracker::Local, Arc::new(NoIssueTracker))
}

/// Label names match case-insensitively on the whole name, as on GitHub.
fn has_label(labels: &[String], wanted: &str) -> bool {
    labels.iter().any(|l| l.eq_ignore_ascii_case(wanted))
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| l.as_str().map(str::to_owned))
        .collect()
}

#[derive(Debug)]
pub(crate) struct ConnectorIssues {
    pub workspace: Option<Arc<Workspace>>,
    pub connectors: Arc<OnceLock<Weak<Connectors>>>,
}

fn port_error(e: tamma_connectors::ConnectorError) -> PortError {
    let code = e.stable_code().map(str::to_owned);
    let message = match code.as_deref() {
        Some(codes::ACCOUNT_NOT_FOUND) => {
            "Connect GitHub or Linear in Settings → Connectors to work with issues.".to_owned()
        }
        Some(codes::ACCOUNT_AMBIGUOUS) => {
            "Several accounts could serve this project. Choose one for it in Settings → Connectors."
                .to_owned()
        }
        _ => e.to_string(),
    };
    PortError {
        reason: code,
        message,
        retryable: false,
        outcome_unknown: e.is_uncertain(),
        data: None,
    }
}

fn invalid(message: &str) -> PortError {
    PortError {
        reason: Some("invalid".into()),
        message: message.to_owned(),
        retryable: false,
        outcome_unknown: false,
        data: None,
    }
}

pub(crate) use tamma_providers::own_scope::github_slug;

impl ConnectorIssues {
    fn svc(&self) -> Result<Arc<Connectors>, PortError> {
        self.connectors
            .get()
            .and_then(Weak::upgrade)
            .ok_or_else(|| {
                invalid("Connect GitHub or Linear in Settings → Connectors to work with issues.")
            })
    }

    fn project_repo(&self, root: Option<&Path>) -> Result<String, PortError> {
        let unknown = || {
            invalid("Could not tell which GitHub repository this project uses. Set the project folder's `origin` remote to its GitHub repository.")
        };
        let (Some(ws), Some(root)) = (&self.workspace, root) else {
            return Err(unknown());
        };
        let out = ws
            .git()
            .cmd(root)
            .args(["remote", "get-url", "origin"])
            .run_allow_fail()
            .map_err(|_| unknown())?;
        github_slug(&out.text()).ok_or_else(unknown)
    }

    /// The GitHub repository a call may change: the project folder's own `origin`, or a named
    /// one the project tracks, so a project's Tamma or agents never change other repositories
    /// the connected account can see.
    fn scoped_repo(&self, ctx: &IssueContext, named: Option<&str>) -> Result<String, PortError> {
        let own = self.project_repo(ctx.repo_path.as_deref())?;
        let Some(named) = named.filter(|r| !r.eq_ignore_ascii_case(&own)) else {
            return Ok(own);
        };
        ctx.tracked_repos
            .iter()
            .filter_map(|path| self.project_repo(Some(path)).ok())
            .find(|slug| slug.eq_ignore_ascii_case(named))
            .ok_or_else(|| {
                invalid(&format!(
                    "Tamma's issue tools change only this project's repositories ({own})."
                ))
            })
    }

    /// The active Linear account bound to this project. Without a binding there is none:
    /// falling back to the only connected account would let every project see the same
    /// workspace. A bound account that was removed or is paused does not count either.
    fn linear_account(&self, ctx: &IssueContext) -> Result<String, PortError> {
        let list = self
            .svc()?
            .call(
                "connector.account.list",
                PRINCIPAL,
                json!({"kind": "linear"}),
            )
            .map_err(port_error)?;
        let active = |id: &str| {
            list["accounts"].as_array().is_some_and(|a| {
                a.iter()
                    .any(|a| a["account_id"] == id && a["status"] == "active")
            })
        };
        list["bindings"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|b| {
                b["scope_kind"] == "project"
                    && b["scope_id"] == ctx.project_id.as_str()
                    && b["purpose"] == "linear"
            })
            .and_then(|b| b["account_id"].as_str())
            .filter(|id| active(id))
            .map(str::to_owned)
            .ok_or_else(|| {
                invalid("Choose a Linear account for this project in Settings → Connectors to work with its Linear issues.")
            })
    }

    /// The connector selector for a GitHub or Linear issue. The router sends this backend
    /// only those two (see [`issue_sources`]).
    fn selector(&self, ctx: &IssueContext, issue: &IssueRef) -> Result<Value, PortError> {
        if issue.tracker == Tracker::Linear {
            return Ok(json!({"account_id": self.linear_account(ctx)?, "key": issue.key}));
        }
        let repo = self.scoped_repo(ctx, issue.repo.as_deref())?;
        Ok(json!({"project_id": ctx.project_id, "repo": repo, "number": issue.number}))
    }

    /// [`Self::selector`] for a read: any GitHub repository the account can see may be read,
    /// like any website. Changes stay with the project's own repository.
    fn read_selector(&self, ctx: &IssueContext, issue: &IssueRef) -> Result<Value, PortError> {
        let own = self.project_repo(ctx.repo_path.as_deref()).ok();
        match issue.repo.as_deref() {
            Some(named)
                if issue.tracker == Tracker::Github
                    && !own.is_some_and(|own| own.eq_ignore_ascii_case(named)) =>
            {
                Ok(json!({"project_id": ctx.project_id, "repo": named, "number": issue.number}))
            }
            _ => self.selector(ctx, issue),
        }
    }

    /// Whether an active account of `kind` is connected at all (the connector picks which).
    fn has_active_account(&self, kind: &str) -> bool {
        let Ok(svc) = self.svc() else {
            return false;
        };
        svc.call("connector.account.list", PRINCIPAL, json!({"kind": kind}))
            .ok()
            .is_some_and(|list| {
                list["accounts"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|a| a["status"] == "active"))
            })
    }

    fn search_raw(&self, params: Value) -> Result<Vec<Value>, PortError> {
        let v = self
            .svc()?
            .call("tracker.issue.search", PRINCIPAL, params)
            .map_err(port_error)?;
        Ok(v["items"].as_array().cloned().unwrap_or_default())
    }
}

impl IssueTracker for ConnectorIssues {
    fn serves(&self, ctx: &IssueContext, tracker: Tracker) -> bool {
        match tracker {
            Tracker::Github => {
                self.project_repo(ctx.repo_path.as_deref()).is_ok()
                    && self.has_active_account("github")
            }
            Tracker::Linear => self.linear_account(ctx).is_ok(),
            Tracker::Local => false,
        }
    }

    fn has_github_origin(&self, ctx: &IssueContext) -> bool {
        self.project_repo(ctx.repo_path.as_deref()).is_ok()
    }

    fn has_account(&self, _ctx: &IssueContext, tracker: Tracker) -> bool {
        match tracker {
            Tracker::Github => self.has_active_account("github"),
            Tracker::Linear => self.has_active_account("linear"),
            Tracker::Local => false,
        }
    }

    fn read(&self, ctx: &IssueContext, issue: &IssueRef) -> Result<Issue, PortError> {
        let params = self.read_selector(ctx, issue)?;
        let v = self
            .svc()?
            .call("tracker.issue.read", PRINCIPAL, params)
            .map_err(port_error)?;
        let mut found: Issue = serde_json::from_value(v["issue"].clone())
            .map_err(|_| invalid("The issue tracker returned an issue Tamma could not read."))?;
        found.triaging = has_label(&found.labels, TRIAGING_LABEL);
        Ok(found)
    }

    fn update(
        &self,
        ctx: &IssueContext,
        issue: &IssueRef,
        change: &IssueChange,
        command_id: &str,
        confirmed: bool,
    ) -> Result<Value, PortError> {
        if change.set_parent.is_some() || change.clear_parent {
            return Err(cannot_yet("change an issue's parent"));
        }
        let mut params = self.selector(ctx, issue)?;
        // GitHub and Linear keep the triaging marker as a label (once, whatever its case).
        let mut labels_add = change.labels_add.clone();
        let mut labels_remove = change.labels_remove.clone();
        match change.triaging {
            Some(true) if !has_label(&labels_add, TRIAGING_LABEL) => {
                labels_add.push(TRIAGING_LABEL.to_owned());
            }
            Some(false) if !has_label(&labels_remove, TRIAGING_LABEL) => {
                labels_remove.push(TRIAGING_LABEL.to_owned());
            }
            _ => {}
        }
        if labels_add.len() > MAX_LABELS || labels_remove.len() > MAX_LABELS {
            return Err(invalid(&format!(
                "At most {MAX_LABELS} labels can change at once, counting the triaging marker."
            )));
        }
        params["state"] = match change.state {
            Some(IssueState::Open) => json!("open"),
            Some(IssueState::Closed) => json!("closed"),
            None => Value::Null,
        };
        params["labels_add"] = json!(labels_add);
        params["labels_remove"] = json!(labels_remove);
        params["comment"] = json!(change.comment);
        params["link_pr"] = json!(change.link_pr);
        params["command_id"] = json!(command_id);
        params["confirmed"] = json!(confirmed);
        if let Some(o) = params.as_object_mut() {
            o.retain(|_, v| !v.is_null());
        }
        self.svc()?
            .call("tracker.issue.update", PRINCIPAL, params)
            .map_err(port_error)
    }

    /// GitHub only: a new issue in the project's own repository (the connector scrubs its title
    /// and body). A sub-issue (with a parent) and Linear are not offered yet.
    fn create(
        &self,
        ctx: &IssueContext,
        tracker: Tracker,
        new: &NewIssue,
        command_id: &str,
        confirmed: bool,
    ) -> Result<Issue, PortError> {
        if tracker != Tracker::Github {
            return Err(cannot_yet("file issues in this tracker"));
        }
        if new.parent.is_some() {
            return Err(cannot_yet("file sub-issues"));
        }
        let repo = self.scoped_repo(ctx, None)?;
        let params = json!({
            "project_id": ctx.project_id, "repo": repo, "title": new.title, "body": new.body,
            "labels": new.labels, "command_id": command_id, "confirmed": confirmed,
        });
        let v = self
            .svc()?
            .call("tracker.issue.create", PRINCIPAL, params)
            .map_err(port_error)?;
        let number = v["number"]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or_else(|| invalid("The issue tracker did not say which issue it filed."))?;
        Ok(Issue {
            tracker,
            reference: format!("{repo}#{number}"),
            title: new.title.clone(),
            body: new.body.clone(),
            state: "open".into(),
            labels: new.labels.clone(),
            comments: Vec::new(),
            linked_prs: Vec::new(),
            url: v["url"].as_str().unwrap_or_default().to_owned(),
            updated_at: String::new(),
            parent: None,
            children: Vec::new(),
            triaging: false,
            blocked: false,
            source_alert: None,
        })
    }

    /// GitHub only: this project's own filing, found by its hidden marker among the open
    /// issues with `label` that the project's GitHub account opened, every page read
    /// (`tracker.issue.find_marked`).
    fn find_own_marked(
        &self,
        ctx: &IssueContext,
        tracker: Tracker,
        label: &str,
        marker: &str,
    ) -> Result<Option<FoundIssue>, PortError> {
        if tracker != Tracker::Github {
            return Err(cannot_yet("look up filed issues in this tracker"));
        }
        let repo = self.scoped_repo(ctx, None)?;
        let v = self
            .svc()?
            .call(
                "tracker.issue.find_marked",
                PRINCIPAL,
                json!({"project_id": ctx.project_id, "repo": repo, "label": label, "marker": marker}),
            )
            .map_err(port_error)?;
        let found = &v["found"];
        if found.is_null() {
            return Ok(None);
        }
        let number = found["number"]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or_else(|| invalid("The issue tracker did not say which issue it found."))?;
        Ok(Some(FoundIssue {
            reference: format!("{repo}#{number}"),
            number,
            url: found["url"]
                .as_str()
                .filter(|u| !u.is_empty())
                .map(str::to_owned),
        }))
    }

    fn search(&self, ctx: &IssueContext, query: &AlertQuery) -> Result<Vec<AlertItem>, PortError> {
        let mut params = json!({
            "project_id": ctx.project_id,
            "labels": query.labels,
            "state": query.state.clone().unwrap_or_else(|| "open".into()),
            "source": match query.source {
                AlertSource::Issues => "issues",
                AlertSource::SecurityAlerts => "security_alerts",
            },
        });
        if query.tracker == Some(Tracker::Linear) {
            params["account_id"] = json!(self.linear_account(ctx)?);
        } else {
            params["repo"] = json!(self.scoped_repo(ctx, query.repo.as_deref())?);
        }
        let v = self
            .svc()?
            .call("tracker.issue.search", PRINCIPAL, params)
            .map_err(port_error)?;
        serde_json::from_value(v["items"].clone())
            .map_err(|_| invalid("The issue tracker returned results Tamma could not read."))
    }

    fn check_query(&self, ctx: &IssueContext, query: &AlertQuery) -> Result<(), PortError> {
        if query.tracker == Some(Tracker::Linear) {
            self.linear_account(ctx).map(|_| ())
        } else {
            self.scoped_repo(ctx, query.repo.as_deref()).map(|_| ())
        }
    }

    fn find(
        &self,
        ctx: &IssueContext,
        tracker: Tracker,
        query: &FindQuery,
    ) -> Result<Vec<IssueSummary>, PortError> {
        // Ready issues all carry `tamma:auto`, so only those are listed; the rules still decide.
        let labels: Vec<&str> = match query.kind {
            FindKind::Ready => vec![AUTO_LABEL],
            FindKind::Untriaged => vec![],
        };
        let mut params = json!({"project_id": ctx.project_id, "labels": labels, "state": "open", "source": "issues"});
        let repo = match tracker {
            Tracker::Github => {
                let repo = self.scoped_repo(ctx, None)?;
                params["repo"] = json!(repo);
                Some(repo)
            }
            Tracker::Linear => {
                params["account_id"] = json!(self.linear_account(ctx)?);
                None
            }
            Tracker::Local => return Err(cannot_yet("list local issues")),
        };
        Ok(self
            .search_raw(params)?
            .iter()
            .map(|i| {
                let key = i["key"].as_str().unwrap_or_default();
                let labels = strings(&i["labels"]);
                IssueSummary {
                    tracker,
                    reference: match &repo {
                        Some(repo) => format!("{repo}{key}"),
                        None => key.to_owned(),
                    },
                    title: i["title"].as_str().unwrap_or_default().to_owned(),
                    triaging: has_label(&labels, TRIAGING_LABEL),
                    labels,
                    milestone: i["milestone"].as_str().map(str::to_owned),
                    open: true,
                    parent: i["parent"].as_str().map(str::to_owned),
                    open_children: i["open_children"]
                        .as_u64()
                        .and_then(|n| u32::try_from(n).ok())
                        .unwrap_or(0),
                    // Blocked-by relations are read in a later change.
                    blocked: false,
                    updated_at: i["updated_at"].as_str().unwrap_or_default().to_owned(),
                    triage: None,
                }
            })
            .collect())
    }

    /// The whole page fetched: the router filters out handled alerts before it cuts the list.
    fn find_alerts(
        &self,
        ctx: &IssueContext,
        _limit: usize,
    ) -> Result<Vec<AlertSummary>, PortError> {
        let repo = self.scoped_repo(ctx, None)?;
        let params = json!({"project_id": ctx.project_id, "repo": repo, "state": "open",
                            "source": "security_alerts"});
        Ok(self
            .search_raw(params)?
            .iter()
            .filter_map(|a| {
                let number = a["number"].as_u64().filter(|n| *n > 0)?;
                Some(AlertSummary {
                    alert: AlertRef {
                        source: AlertKind::Dependabot,
                        repo: repo.clone(),
                        number,
                    },
                    title: a["title"].as_str().unwrap_or_default().to_owned(),
                    severity: a["severity"].as_str().map(str::to_owned),
                    open: true,
                    updated_at: a["updated_at"].as_str().unwrap_or_default().to_owned(),
                    url: a["url"].as_str().unwrap_or_default().to_owned(),
                    triage: None,
                })
            })
            .collect())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    mod account_selection;
    use super::*;
    use std::sync::Mutex;
    use tamma_connectors::testing::FakeProviders;
    use tamma_connectors::vault::MemoryVault;
    use tamma_connectors::{ConnectorsConfig, Decision, Governance};
    use tamma_git::WorkspaceConfig;

    /// The connector's own rule, changeable during a test.
    #[derive(Debug)]
    struct Rule(Mutex<Decision>);
    impl Governance for Rule {
        fn decide(&self, _: &str) -> Decision {
            *self.0.lock().unwrap()
        }
    }

    /// A project's GitHub repository (`acme/app`, token login `alice`) behind the test forge.
    pub(crate) struct Fx {
        _dir: tempfile::TempDir,
        pub(crate) fake: Arc<FakeProviders>,
        svc: Arc<Connectors>,
        rule: Arc<Rule>,
        pub(crate) issues: ConnectorIssues,
        pub(crate) ctx: IssueContext,
    }

    fn fx() -> Fx {
        fx_for("p1")
    }

    /// [`fx`] with the GitHub account bound to `project`.
    pub(crate) fn fx_for(project: &str) -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let ws =
            Arc::new(Workspace::open(WorkspaceConfig::new(dir.path().join("worktrees"))).unwrap());
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["remote", "add", "origin", "git@github.com:acme/app.git"][..],
        ] {
            ws.git().cmd(&repo).args(args).run().unwrap();
        }
        let fake = Arc::new(FakeProviders::new());
        fake.add_token("tok-gh-1", "101", "alice");
        fake.add_token("tok-lin-1", "lin-user-1", "Ada");
        fake.gh_add_issue("acme/app", 7, "Broken login", "Steps…", &["bug"]);
        fake.gh_add_issue("other/secret", 1, "Private", "Do not read", &[]);
        let rule = Arc::new(Rule(Mutex::new(Decision::Automated)));
        let mut cfg = ConnectorsConfig::new(dir.path().join("connectors"));
        cfg.transport = fake.clone();
        cfg.vault = Some(Arc::new(MemoryVault::new()));
        cfg.governance = rule.clone();
        let svc = Arc::new(Connectors::open(cfg, tamma_connectors::null_sink()).unwrap());
        svc.call(
            "connector.account.bind",
            "test",
            json!({"account_id": "gh-1", "kind": "github", "credential": {"secret": "tok-gh-1"},
                   "scopes": ["repo"], "bindings": [{"project_id": project, "purpose": "forge"}]}),
        )
        .unwrap();
        svc.call(
            "connector.project_repo.confirm",
            "test",
            json!({"project_id": project, "host": "github.com", "repo": "acme/app"}),
        )
        .unwrap();
        let cell = Arc::new(OnceLock::new());
        let _ = cell.set(Arc::downgrade(&svc));
        Fx {
            _dir: dir,
            fake,
            svc,
            rule,
            issues: ConnectorIssues {
                workspace: Some(ws),
                connectors: cell,
            },
            ctx: IssueContext {
                project_id: project.into(),
                repo_path: Some(repo),
                tracked_repos: Vec::new(),
            },
        }
    }

    /// A filing lands only in the project's own repository, and a later lookup finds it only
    /// by this account's marker and the kind label: not by a different title, a different
    /// label, someone else's copy, or another repository's issue.
    #[test]
    fn a_filing_lands_in_the_projects_repository_and_only_its_own_marker_finds_it() {
        use tamma_workflows::deferred_issue::marker;
        let f = fx();
        let title = "Tech debt: self-review findings sum_order";
        let mark = marker("p1", title);
        let new = NewIssue {
            title: title.into(),
            body: format!("## Findings\n\n{mark}"),
            labels: vec!["tech-debt".into(), "tamma:p2".into()],
            parent: None,
            source_alert: None,
        };
        let filed = f
            .issues
            .create(&f.ctx, Tracker::Github, &new, "file-issue:run-1:x", true)
            .unwrap();
        let n: u64 = filed
            .reference
            .strip_prefix("acme/app#")
            .unwrap()
            .parse()
            .unwrap();
        let on_forge = f.fake.gh_issue("acme/app", n).unwrap();
        assert_eq!(on_forge.author, "alice");
        assert_eq!(on_forge.labels, ["tech-debt", "tamma:p2"]);
        assert!(f.fake.gh_issue("other/secret", 2).is_none());
        let find = |label: &str, marker: &str| {
            f.issues
                .find_own_marked(&f.ctx, Tracker::Github, label, marker)
                .unwrap()
        };
        let found = find("tech-debt", &mark).unwrap();
        assert_eq!(
            (found.number, found.reference.as_str()),
            (n, filed.reference.as_str())
        );
        assert_eq!(found.url.as_deref(), Some(filed.url.as_str()));
        // A different title is a different marker; a different label is not this filing.
        assert!(find("tech-debt", &marker("p1", "Tech debt: other")).is_none());
        assert!(find("known-issue", &mark).is_none());
        // Someone else's copy of a marker, and this account's issue in another repository.
        let copied = marker("p1", "Known issue: copied");
        f.fake.gh_add_issue_by(
            "acme/app",
            90,
            "mallory",
            "Known issue: copied",
            &copied,
            &["known-issue"],
        );
        assert!(find("known-issue", &copied).is_none());
        let elsewhere = marker("p1", "Known issue: elsewhere");
        f.fake.gh_add_issue_by(
            "other/secret",
            91,
            "alice",
            "Known issue: elsewhere",
            &elsewhere,
            &["known-issue"],
        );
        assert!(find("known-issue", &elsewhere).is_none());
        // Linear is not offered here yet.
        assert!(f
            .issues
            .find_own_marked(&f.ctx, Tracker::Linear, "tech-debt", &mark)
            .is_err());
    }

    fn comment(text: &str) -> IssueChange {
        IssueChange {
            comment: Some(text.into()),
            ..IssueChange::default()
        }
    }

    #[test]
    fn issue_changes_stay_inside_the_project_repository() {
        let f = fx();
        let own = f
            .issues
            .read(&f.ctx, &IssueRef::parse("#7").unwrap())
            .unwrap();
        assert_eq!(own.reference, "acme/app#7");
        let same = f
            .issues
            .read(&f.ctx, &IssueRef::parse("ACME/app#7").unwrap())
            .unwrap();
        assert_eq!(same.title, "Broken login");

        // Reading another unconfirmed repository is refused by the connector repo guard,
        // and changing it is refused as well.
        let other_err = f
            .issues
            .read(&f.ctx, &IssueRef::parse("other/secret#1").unwrap())
            .unwrap_err();
        assert_eq!(
            other_err.reason.as_deref(),
            Some("CONNECTOR.REPO.CONSENT_REQUIRED")
        );
        let e = f
            .issues
            .update(
                &f.ctx,
                &IssueRef::parse("other/secret#1").unwrap(),
                &comment("hi"),
                "cmd-1",
                true,
            )
            .unwrap_err();
        assert!(e.message.contains("only this project's repositories"));
        assert!(f
            .fake
            .gh_issue("other/secret", 1)
            .unwrap()
            .comments
            .is_empty());

        // A second repository the project tracks may be changed once confirmed.
        let api = f._dir.path().join("api");
        std::fs::create_dir(&api).unwrap();
        let git = f.issues.workspace.as_ref().unwrap().git();
        git.cmd(&api)
            .args(["init", "-q", "-b", "main"])
            .run()
            .unwrap();
        git.cmd(&api)
            .args(["remote", "add", "origin", "https://github.com/acme/api.git"])
            .run()
            .unwrap();
        f.fake
            .gh_add_issue("acme/api", 3, "Add invoices", "Needed by the app", &[]);
        let two = IssueContext {
            tracked_repos: vec![f.ctx.repo_path.clone().unwrap(), api],
            ..f.ctx.clone()
        };
        let unconfirmed = f
            .issues
            .update(
                &two,
                &IssueRef::parse("acme/api#3").unwrap(),
                &comment("on it"),
                "cmd-2-unconfirmed",
                true,
            )
            .unwrap_err();
        assert_eq!(
            unconfirmed.reason.as_deref(),
            Some("CONNECTOR.REPO.CONSENT_REQUIRED")
        );
        f.svc
            .call(
                "connector.project_repo.confirm",
                "test",
                json!({"project_id": "p1", "host": "github.com", "repo": "acme/api"}),
            )
            .unwrap();
        f.issues
            .update(
                &two,
                &IssueRef::parse("acme/api#3").unwrap(),
                &comment("on it"),
                "cmd-2",
                true,
            )
            .unwrap();
        assert_eq!(f.fake.gh_issue("acme/api", 3).unwrap().comments.len(), 1);
        let e = f
            .issues
            .update(
                &f.ctx,
                &IssueRef::parse("acme/api#3").unwrap(),
                &comment("not tracked here"),
                "cmd-3",
                true,
            )
            .unwrap_err();
        assert!(e.message.contains("only this project's repositories"));
        let query = AlertQuery {
            source: AlertSource::Issues,
            labels: vec![],
            state: None,
            repo: Some("other/secret".into()),
            tracker: None,
        };
        assert!(f.issues.search(&f.ctx, &query).is_err());
        assert!(f.issues.check_query(&f.ctx, &query).is_err());
        let own_query = AlertQuery {
            repo: Some("acme/app".into()),
            ..query
        };
        assert!(f.issues.check_query(&f.ctx, &own_query).is_ok());
    }

    #[test]
    fn updates_follow_the_connector_rule_and_only_a_person_confirms() {
        let f = fx();
        let seven = IssueRef::parse("#7").unwrap();
        // The connector asks for a person: an unconfirmed call is refused and nothing posts.
        *f.rule.0.lock().unwrap() = Decision::Human;
        let e = f
            .issues
            .update(&f.ctx, &seven, &comment("On it."), "cmd-a", false)
            .unwrap_err();
        assert_eq!(
            e.reason.as_deref(),
            Some("GOVERNANCE.CONFIRMATION_REQUIRED")
        );
        assert!(f.fake.gh_issue("acme/app", 7).unwrap().comments.is_empty());
        // A person's confirmation satisfies it.
        f.issues
            .update(&f.ctx, &seven, &comment("On it."), "cmd-b", true)
            .unwrap();
        assert_eq!(f.fake.gh_issue("acme/app", 7).unwrap().comments.len(), 1);
        // Turned off: even a confirmed call is refused.
        *f.rule.0.lock().unwrap() = Decision::Denied;
        assert!(f
            .issues
            .update(&f.ctx, &seven, &comment("Again."), "cmd-c", true)
            .is_err());
        assert_eq!(f.fake.gh_issue("acme/app", 7).unwrap().comments.len(), 1);
    }

    #[test]
    fn linear_needs_an_account_bound_to_this_project() {
        let f = fx();
        f.svc
            .call(
                "connector.account.bind",
                "test",
                json!({"account_id": "lin-1", "kind": "linear", "credential": {"secret": "tok-lin-1"},
                       "scopes": ["read"]}),
            )
            .unwrap();
        // The only Linear account is bound to no project: this project cannot use it.
        let e = f
            .issues
            .read(&f.ctx, &IssueRef::parse("ENG-2").unwrap())
            .unwrap_err();
        assert!(e.message.contains("Choose a Linear account"));
        let query = AlertQuery {
            source: AlertSource::Issues,
            labels: vec![],
            state: None,
            repo: None,
            tracker: Some(Tracker::Linear),
        };
        assert!(f.issues.search(&f.ctx, &query).is_err());
        assert!(f.issues.check_query(&f.ctx, &query).is_err());
    }

    #[test]
    fn the_project_sources_list_github_items_and_alerts_and_keep_the_marker_as_a_label() {
        let f = fx();
        f.fake.gh_add_issue(
            "acme/app",
            8,
            "Dark theme",
            "Body text",
            &["Frontend", "tamma:ui-bug", AUTO_LABEL],
        );
        f.fake.gh_add_alert("acme/app", 4);
        assert!(f.issues.serves(&f.ctx, Tracker::Github));
        assert!(
            !f.issues.serves(&f.ctx, Tracker::Linear),
            "no Linear account is bound"
        );
        assert!(!f.issues.serves(&f.ctx, Tracker::Local));
        let sources = issue_sources(ConnectorIssues {
            workspace: f.issues.workspace.clone(),
            connectors: f.issues.connectors.clone(),
        });
        assert_eq!(sources.create_target(&f.ctx), Tracker::Github);
        assert_eq!(sources.bare_target(&f.ctx), Tracker::Github);

        let untriaged = sources.find(
            &f.ctx,
            &FindQuery {
                kind: FindKind::Untriaged,
                limit: 10,
            },
            &|_| None,
            &|_| false,
        );
        assert!(untriaged.notes.is_empty(), "{:?}", untriaged.notes);
        let names: Vec<String> = untriaged
            .items
            .iter()
            .map(|i| match i {
                tamma_workflows::issues::WorkItem::Issue(s) => {
                    assert!(!s.title.is_empty());
                    s.reference.clone()
                }
                tamma_workflows::issues::WorkItem::Alert(a) => a.alert.key(),
            })
            .collect();
        assert!(names.contains(&"acme/app#7".to_owned()), "{names:?}");
        assert!(
            names.contains(&"dependabot:acme/app#4".to_owned()),
            "{names:?}"
        );
        assert!(
            !names.contains(&"acme/app#8".to_owned()),
            "a kind and tamma:auto mean it is triaged"
        );
        let ready = sources.find(
            &f.ctx,
            &FindQuery {
                kind: FindKind::Ready,
                limit: 10,
            },
            &|_| None,
            &|_| false,
        );
        let tamma_workflows::issues::WorkItem::Issue(item) = &ready.items[0] else {
            panic!("{ready:?}")
        };
        assert_eq!(item.reference, "acme/app#8");
        assert_eq!(item.title, "Dark theme");
        assert_eq!(item.labels, ["Frontend", "tamma:ui-bug", AUTO_LABEL]);
        assert!(!serde_json::to_string(&ready).unwrap().contains("Body text"));

        // The triaging marker is a label on GitHub.
        let seven = IssueRef::parse("#7").unwrap();
        let mark = IssueChange {
            triaging: Some(true),
            ..IssueChange::default()
        };
        f.issues
            .update(&f.ctx, &seven, &mark, "cmd-t", true)
            .unwrap();
        assert!(f
            .fake
            .gh_issue("acme/app", 7)
            .unwrap()
            .labels
            .contains(&TRIAGING_LABEL.to_owned()));
        assert!(f.issues.read(&f.ctx, &seven).unwrap().triaging);
        // Parents and sub-issues come later: each says so plainly.
        let parent = IssueChange {
            set_parent: Some(IssueRef::parse("#8").unwrap()),
            ..IssueChange::default()
        };
        let e = f
            .issues
            .update(&f.ctx, &seven, &parent, "cmd-p", true)
            .unwrap_err();
        assert!(
            e.message.contains("can't change an issue's parent yet"),
            "{}",
            e.message
        );
        // GitHub files new issues now (the `file_issue` step); sub-issues come later.
        let sub = tamma_workflows::issues::NewIssue {
            title: "Child".into(),
            parent: Some(IssueRef::parse("#8").unwrap()),
            ..Default::default()
        };
        let e = sources.create(&f.ctx, &sub, "cmd-n", true).unwrap_err();
        assert!(
            e.message.contains("can't file sub-issues yet"),
            "{}",
            e.message
        );
    }

    #[test]
    fn github_slugs_come_from_common_remote_forms() {
        for (url, want) in [
            ("https://github.com/acme/app.git\n", Some("acme/app")),
            ("git@github.com:acme/app.git", Some("acme/app")),
            ("ssh://git@github.com/acme/app", Some("acme/app")),
            ("https://github.com/acme/app/", Some("acme/app")),
            // Only one `.git` suffix comes off.
            (
                "https://github.com/acme/tools.git.git",
                Some("acme/tools.git"),
            ),
            // Several URLs: the first one counts.
            (
                "\nhttps://github.com/acme/app.git\nhttps://github.com/mirror/app.git\n",
                Some("acme/app"),
            ),
            ("https://user@GitHub.com/acme/app.git", Some("acme/app")),
            ("alice@github.com:acme/app.git", Some("acme/app")),
            ("ssh://git@github.com:22/acme/app.git", Some("acme/app")),
            ("git+ssh://git@GITHUB.COM/acme/app", Some("acme/app")),
            ("https://github.com.evil.example/acme/app", None),
            ("http://github.com/acme/app", None),
            ("ssh://git@gitlab.com/acme/app", None),
            ("https://gitlab.com/acme/app.git", None),
            ("https://github.com/acme", None),
            ("", None),
        ] {
            assert_eq!(github_slug(url).as_deref(), want, "{url}");
        }
    }
}
