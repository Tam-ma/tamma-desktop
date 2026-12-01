//! The issue tracker behind Tamma's built-in issue tools: GitHub and Linear through the
//! connector runtime, bound to the calling project.
//!
//! GitHub calls are scoped to the project's own `origin` repository: `#123` resolves to it, and
//! a reference naming any other repository is refused. Linear calls use only a Linear account
//! bound to this project (never another project's, nor a lone account bound to none).
//! The tool call was already decided by the project's governance gate; the connector still
//! applies its own rule for `effect:tracker.issue.update`, and a mutation counts as confirmed
//! only when a person at Tamma Desktop confirmed the call.
use std::path::Path;
use std::sync::{Arc, OnceLock, Weak};

use serde_json::{json, Value};
use tamma_connectors::error::codes;
use tamma_connectors::Connectors;
use tamma_git::Workspace;
use tamma_workflows::issues::{
    AlertItem, AlertQuery, AlertSource, Issue, IssueChange, IssueContext, IssueRef, IssueState,
    IssueTracker, Tracker,
};
use tamma_workflows::ports::PortError;

/// Who the connector records as the actor of tool mutations.
const PRINCIPAL: &str = "tamma:issue-tools";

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
    }
}

fn invalid(message: &str) -> PortError {
    PortError {
        reason: Some("invalid".into()),
        message: message.to_owned(),
        retryable: false,
        outcome_unknown: false,
    }
}

/// `owner/name` from a github.com remote URL (the first one when git lists several):
/// `https://[user@]github.com/o/r`, `[user@]github.com:o/r` (scp form) and
/// `ssh://[user@]github.com[:port]/o/r`, with the host in any case.
pub(crate) fn github_slug(origin: &str) -> Option<String> {
    let origin = origin.lines().map(str::trim).find(|l| !l.is_empty())?;
    let (authority, path) = if let Some(rest) = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("ssh://"))
        .or_else(|| origin.strip_prefix("git+ssh://"))
    {
        rest.split_once('/')?
    } else if !origin.contains("://") {
        // scp form: `[user@]host:owner/name`.
        origin.split_once(':')?
    } else {
        return None;
    };
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = host.split_once(':').map_or(host, |(h, _)| h);
    if !host.eq_ignore_ascii_case("github.com") {
        return None;
    }
    let path = path.strip_prefix('/').unwrap_or(path);
    let path = path.strip_suffix('/').unwrap_or(path);
    let slug = path.strip_suffix(".git").unwrap_or(path);
    let mut parts = slug.split('/');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(o), Some(n), None) if !o.is_empty() && !n.is_empty() => Some(slug.to_owned()),
        _ => None,
    }
}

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

    /// The GitHub repository a call may touch: always the project's own `origin`. A named
    /// repository must be that same one, so a project's Tamma or agents never reach other
    /// repositories the connected account can see.
    fn scoped_repo(&self, ctx: &IssueContext, named: Option<&str>) -> Result<String, PortError> {
        let own = self.project_repo(ctx.repo_path.as_deref())?;
        match named {
            Some(r) if !r.eq_ignore_ascii_case(&own) => Err(invalid(&format!(
                "Tamma's issue tools work only with this project's repository ({own})."
            ))),
            _ => Ok(own),
        }
    }

    /// The Linear account bound to this project. Without a binding there is none: falling
    /// back to the only connected account would let every project see the same workspace.
    fn linear_account(&self, ctx: &IssueContext) -> Result<String, PortError> {
        let list = self
            .svc()?
            .call(
                "connector.account.list",
                PRINCIPAL,
                json!({"kind": "linear"}),
            )
            .map_err(port_error)?;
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
            .map(str::to_owned)
            .ok_or_else(|| {
                invalid("Choose a Linear account for this project in Settings → Connectors to work with its Linear issues.")
            })
    }

    fn selector(&self, ctx: &IssueContext, issue: &IssueRef) -> Result<Value, PortError> {
        Ok(match issue.tracker {
            Tracker::Github => {
                let repo = self.scoped_repo(ctx, issue.repo.as_deref())?;
                json!({"project_id": ctx.project_id, "repo": repo, "number": issue.number})
            }
            Tracker::Linear => {
                json!({"account_id": self.linear_account(ctx)?, "key": issue.key})
            }
        })
    }
}

impl IssueTracker for ConnectorIssues {
    fn read(&self, ctx: &IssueContext, issue: &IssueRef) -> Result<Issue, PortError> {
        let params = self.selector(ctx, issue)?;
        let v = self
            .svc()?
            .call("tracker.issue.read", PRINCIPAL, params)
            .map_err(port_error)?;
        serde_json::from_value(v["issue"].clone())
            .map_err(|_| invalid("The issue tracker returned an issue Tamma could not read."))
    }

    fn update(
        &self,
        ctx: &IssueContext,
        issue: &IssueRef,
        change: &IssueChange,
        command_id: &str,
        confirmed: bool,
    ) -> Result<Value, PortError> {
        let mut params = self.selector(ctx, issue)?;
        params["state"] = match change.state {
            Some(IssueState::Open) => json!("open"),
            Some(IssueState::Closed) => json!("closed"),
            None => Value::Null,
        };
        params["labels_add"] = json!(change.labels_add);
        params["labels_remove"] = json!(change.labels_remove);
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
}

#[cfg(test)]
mod tests {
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

    struct Fx {
        _dir: tempfile::TempDir,
        fake: Arc<FakeProviders>,
        svc: Arc<Connectors>,
        rule: Arc<Rule>,
        issues: ConnectorIssues,
        ctx: IssueContext,
    }

    fn fx() -> Fx {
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
                   "scopes": ["repo"], "bindings": [{"project_id": "p1", "purpose": "forge"}]}),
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
                project_id: "p1".into(),
                repo_path: Some(repo),
            },
        }
    }

    fn comment(text: &str) -> IssueChange {
        IssueChange {
            comment: Some(text.into()),
            ..IssueChange::default()
        }
    }

    #[test]
    fn issue_calls_stay_inside_the_project_repository() {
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

        let e = f
            .issues
            .read(&f.ctx, &IssueRef::parse("other/secret#1").unwrap())
            .unwrap_err();
        assert!(e.message.contains("only with this project's repository"));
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
        assert!(e.message.contains("only with this project's repository"));
        assert!(f
            .fake
            .gh_issue("other/secret", 1)
            .unwrap()
            .comments
            .is_empty());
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
