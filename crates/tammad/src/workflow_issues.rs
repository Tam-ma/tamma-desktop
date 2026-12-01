//! The issue tracker behind Tamma's built-in issue tools: GitHub and Linear through the
//! connector runtime, bound to the calling project.
//!
//! A GitHub reference without `owner/repo` (`#123`) resolves to the project's own `origin`.
//! The tool call itself was already decided by the project's governance gate, so connector
//! mutations go out confirmed; the connector's own "disabled" verdict still refuses them.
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

/// `owner/name` from a GitHub remote URL.
pub(crate) fn github_slug(origin: &str) -> Option<String> {
    let origin = origin.trim();
    let rest = origin
        .strip_prefix("https://github.com/")
        .or_else(|| origin.strip_prefix("git@github.com:"))
        .or_else(|| origin.strip_prefix("ssh://git@github.com/"))?;
    let slug = rest.trim_end_matches('/').trim_end_matches(".git");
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
            invalid("Could not tell which GitHub repository this project uses. Name it like owner/repo#123.")
        };
        let (Some(ws), Some(root)) = (&self.workspace, root) else {
            return Err(unknown());
        };
        let out = ws
            .git()
            .cmd(root)
            .args(["remote", "get-url", "--push", "origin"])
            .run_allow_fail()
            .map_err(|_| unknown())?;
        github_slug(&out.text()).ok_or_else(unknown)
    }

    fn selector(&self, ctx: &IssueContext, issue: &IssueRef) -> Result<Value, PortError> {
        Ok(match issue.tracker {
            Tracker::Github => {
                let repo = match &issue.repo {
                    Some(r) => r.clone(),
                    None => self.project_repo(ctx.repo_path.as_deref())?,
                };
                json!({"project_id": ctx.project_id, "repo": repo, "number": issue.number})
            }
            Tracker::Linear => json!({"project_id": ctx.project_id, "key": issue.key}),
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
        params["confirmed"] = json!(true);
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
        if query.tracker != Some(Tracker::Linear) {
            params["repo"] = json!(match &query.repo {
                Some(r) => r.clone(),
                None => self.project_repo(ctx.repo_path.as_deref())?,
            });
        }
        let v = self
            .svc()?
            .call("tracker.issue.search", PRINCIPAL, params)
            .map_err(port_error)?;
        serde_json::from_value(v["items"].clone())
            .map_err(|_| invalid("The issue tracker returned results Tamma could not read."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_slugs_come_from_common_remote_forms() {
        for (url, want) in [
            ("https://github.com/acme/app.git\n", Some("acme/app")),
            ("git@github.com:acme/app.git", Some("acme/app")),
            ("ssh://git@github.com/acme/app", Some("acme/app")),
            ("https://gitlab.com/acme/app.git", None),
            ("https://github.com/acme", None),
        ] {
            assert_eq!(github_slug(url).as_deref(), want, "{url}");
        }
    }
}
