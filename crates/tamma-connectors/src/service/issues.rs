//! `tracker.issue.*`: one issue shape over GitHub Issues and the Linear cache, for Tamma's
//! built-in issue tools.
//!
//! * `tracker.issue.read` — title, body, labels, comments and linked pull requests.
//! * `tracker.issue.update` — state, labels, a comment and a pull request link, through the
//!   governed mutation protocol (idempotent by `command_id`).
//! * `tracker.issue.create` — a new GitHub issue with a title, a body and labels, through the
//!   same governed mutation protocol. Title and body are scrubbed of credentials, personal
//!   details and local paths first.
//! * `tracker.issue.find_marked` — the open GitHub issue with a label that this account filed
//!   and whose body carries a hidden marker (`<!-- tamma:… -->`), read page by page. How a
//!   filing is reused: someone else's issue with the same title or marker never matches.
//! * `tracker.issue.search` — issues (or open security alerts) matching a small query, for
//!   alert watchers and for finding work. Returns keys, titles, labels and update times (and
//!   an alert's severity), never body text.
//!
//! GitHub reads go to the provider; Linear reads come from the offline cache. Linear updates
//! are not offered here yet (the Linear tools take provider ids, not names).

use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::{json, Value};

use super::accounts::{Account, Sel};
use super::{parse, AccessKind, Commit, Connectors, Mutation};
use crate::cache;
use crate::error::{ConnectorError, Result};
use crate::events::ev;
use crate::forge::{id_str, s};
use crate::http::{encode_segment, Api};
use crate::ids::{validate_remote_id, validate_repo, ConnectorKind};

/// Longest comment Tamma may post in one update.
const MAX_COMMENT: usize = 64 * 1024;
/// Most labels one update may add or remove.
const MAX_LABELS: usize = 20;

#[derive(Debug, Deserialize)]
struct IssueRefParams {
    #[serde(flatten)]
    sel: Sel,
    /// GitHub `owner/name` (with `number`).
    #[serde(default)]
    repo: Option<String>,
    #[serde(default)]
    number: Option<u64>,
    /// Linear identifier such as `ENG-12` (instead of `repo` + `number`).
    #[serde(default)]
    key: Option<String>,
}

#[derive(Debug, Deserialize)]
struct IssueUpdateParams {
    #[serde(flatten)]
    sel: Sel,
    #[serde(default)]
    repo: Option<String>,
    #[serde(default)]
    number: Option<u64>,
    #[serde(default)]
    key: Option<String>,
    /// `open` or `closed`.
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    labels_add: Vec<String>,
    #[serde(default)]
    labels_remove: Vec<String>,
    #[serde(default)]
    comment: Option<String>,
    /// A pull request reference or URL to link from the issue.
    #[serde(default)]
    link_pr: Option<String>,
    #[serde(default)]
    command_id: Option<String>,
    #[serde(default)]
    confirmed: bool,
}

/// Longest issue title and body Tamma may file.
const MAX_TITLE: usize = 256;
const MAX_BODY: usize = 64 * 1024;

#[derive(Debug, Deserialize)]
struct IssueCreateParams {
    #[serde(flatten)]
    sel: Sel,
    /// GitHub `owner/name`.
    repo: String,
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    labels: Vec<String>,
    #[serde(default)]
    command_id: Option<String>,
    #[serde(default)]
    confirmed: bool,
}

#[derive(Debug, Deserialize)]
struct IssueSearchParams {
    #[serde(flatten)]
    sel: Sel,
    #[serde(default)]
    repo: Option<String>,
    /// `issues` (default) or `security_alerts`.
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    labels: Vec<String>,
    /// `open` (default), `closed` or `all`.
    #[serde(default)]
    state: Option<String>,
    /// Linear: limit to this team id.
    #[serde(default)]
    team_id: Option<String>,
}

/// `tracker.issue.find_marked`: one repository, one label and the marker.
#[derive(Debug, Deserialize)]
struct IssueFindMarkedParams {
    #[serde(flatten)]
    sel: Sel,
    repo: String,
    label: String,
    marker: String,
}

/// The most pages of 100 open issues `tracker.issue.find_marked` reads.
const MAX_MARKED_PAGES: u32 = 50;

/// A marker is one hidden HTML comment of Tamma's: `<!-- tamma:… -->` on one line.
fn valid_marker(marker: &str) -> bool {
    marker.len() <= 200
        && marker.starts_with("<!-- tamma:")
        && marker.ends_with(" -->")
        && !marker["<!-- tamma:".len()..marker.len() - " -->".len()].contains("--")
        && !marker.chars().any(char::is_control)
}

/// `tracker.github.repo_id`: a repository named `owner/name`, read with the project's
/// GitHub account.
#[derive(Debug, Deserialize)]
struct RepoIdParams {
    #[serde(flatten)]
    sel: Sel,
    repo: String,
    /// The remote's host (`github.com` unless a GitHub Enterprise server).
    #[serde(default)]
    host: Option<String>,
}

/// Which tracker a request addresses.
enum Target {
    Github { repo: String, number: u64 },
    Linear { key: String },
}

fn target(repo: Option<&str>, number: Option<u64>, key: Option<&str>) -> Result<Target> {
    match (repo, number, key) {
        (Some(repo), Some(number), None) => {
            validate_repo(repo)?;
            if number == 0 {
                return Err(ConnectorError::invalid("`number` must be positive"));
            }
            Ok(Target::Github {
                repo: repo.to_owned(),
                number,
            })
        }
        (None, None, Some(key)) => {
            validate_remote_id("key", key)?;
            Ok(Target::Linear {
                key: key.to_owned(),
            })
        }
        _ => Err(ConnectorError::invalid(
            "pass `repo` and `number` for a GitHub issue, or `key` for a Linear issue",
        )),
    }
}

fn require_github(account: &Account) -> Result<()> {
    if account.kind == ConnectorKind::Github {
        Ok(())
    } else {
        Err(ConnectorError::unsupported(format!(
            "issue tools support GitHub and Linear; `{}` is a {} account",
            account.account_id, account.kind
        )))
    }
}

fn clean_labels(labels: &[String]) -> Result<Vec<String>> {
    if labels.len() > MAX_LABELS {
        return Err(ConnectorError::invalid(format!(
            "at most {MAX_LABELS} labels per update"
        )));
    }
    labels
        .iter()
        .map(|l| {
            let t = l.trim();
            if t.is_empty() || t.len() > 100 || t.chars().any(char::is_control) {
                Err(ConnectorError::invalid(
                    "labels must be 1-100 printable characters",
                ))
            } else {
                Ok(t.to_owned())
            }
        })
        .collect()
}

fn gh_labels(v: &Value) -> Vec<String> {
    v["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| l["name"].as_str().or_else(|| l.as_str()).map(str::to_owned))
        .collect()
}

fn gh_issue(api: &Api<'_>, repo: &str, number: u64) -> Result<Value> {
    let v = api.json("GET", &format!("/repos/{repo}/issues/{number}"), None)?;
    if v["pull_request"].is_object() {
        return Err(ConnectorError::invalid(format!(
            "{repo}#{number} is a pull request, not an issue"
        )));
    }
    Ok(v)
}

/// Pull requests that mention the issue (GitHub's `cross-referenced` timeline events).
fn gh_linked_prs(api: &Api<'_>, repo: &str, number: u64) -> Result<Vec<Value>> {
    let v = api.json(
        "GET",
        &format!("/repos/{repo}/issues/{number}/timeline?per_page=100"),
        None,
    )?;
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for e in v.as_array().into_iter().flatten() {
        if e["event"].as_str() != Some("cross-referenced") {
            continue;
        }
        let src = &e["source"]["issue"];
        if !src["pull_request"].is_object() {
            continue;
        }
        let from = src["repository"]["full_name"].as_str().unwrap_or(repo);
        let reference = format!("{from}#{}", src["number"].as_u64().unwrap_or(0));
        if !seen.insert(reference.clone()) {
            continue;
        }
        let state = if src["pull_request"]["merged_at"].is_string() {
            "merged".to_owned()
        } else {
            s(src, "state")
        };
        out.push(json!({"reference": reference, "url": s(src, "html_url"), "state": state}));
    }
    Ok(out)
}

fn linear_closed(e: &cache::Entity) -> bool {
    matches!(e.state.as_deref(), Some("completed" | "canceled"))
}

/// A cached Linear issue's open sub-issues, milestone name and parent key.
fn linear_relations(
    c: &rusqlite::Connection,
    account_id: &str,
    issue: &cache::Entity,
) -> Result<(u64, Option<String>, Option<String>)> {
    let mut open_children = 0u64;
    for id in cache::sources(c, account_id, &issue.external_id, "parent")? {
        if cache::get(c, account_id, "issue", &id)?
            .is_some_and(|child| !child.tombstone && !linear_closed(&child))
        {
            open_children += 1;
        }
    }
    let live = |kind: &str, id: &str| -> Result<Option<cache::Entity>> {
        Ok(cache::get(c, account_id, kind, id)?.filter(|e| !e.tombstone))
    };
    let mut milestone = None;
    if let Some(id) = cache::targets(c, account_id, &issue.external_id, "milestone")?.first() {
        milestone = live("milestone", id)?.map(|m| m.title);
    }
    let mut parent = None;
    if let Some(id) = cache::targets(c, account_id, &issue.external_id, "parent")?.first() {
        parent = live("issue", id)?.and_then(|p| p.key);
    }
    Ok((open_children, milestone, parent))
}

impl Connectors {
    pub(super) fn issue_read(&self, raw: Value) -> Result<Value> {
        let p: IssueRefParams = parse(raw)?;
        match target(p.repo.as_deref(), p.number, p.key.as_deref())? {
            Target::Github { repo, number } => {
                let account = self.resolve(&p.sel, "forge")?;
                require_github(&account)?;
                let proof = self.guard_repo_access(
                    &account,
                    p.sel.project_id.as_deref(),
                    p.sel.run_id.as_deref(),
                    &repo,
                    None,
                    "tracker.issue.read",
                    AccessKind::Read,
                )?;
                let (issue, comments, linked) = self.with_api(&account, None, proof, |api| {
                    let issue = gh_issue(api, &repo, number)?;
                    let comments = api.json(
                        "GET",
                        &format!("/repos/{repo}/issues/{number}/comments?per_page=100"),
                        None,
                    )?;
                    // The timeline is best effort: an Enterprise server without it still
                    // returns the issue, and the gap is reported rather than hidden.
                    let linked = gh_linked_prs(api, &repo, number).ok();
                    Ok((issue, comments, linked))
                })?;
                let comments: Vec<Value> = comments
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|c| {
                        json!({"author": s(&c["user"], "login"), "body": s(c, "body"),
                               "created_at": s(c, "created_at")})
                    })
                    .collect();
                Ok(json!({"issue": {
                    "tracker": "github",
                    "reference": format!("{repo}#{number}"),
                    "title": s(&issue, "title"),
                    "body": s(&issue, "body"),
                    "state": if issue["state"].as_str() == Some("closed") { "closed" } else { "open" },
                    "labels": gh_labels(&issue),
                    "comments": comments,
                    "linked_prs": linked.clone().unwrap_or_default(),
                    "linked_prs_complete": linked.is_some(),
                    "url": s(&issue, "html_url"),
                    "updated_at": s(&issue, "updated_at"),
                }}))
            }
            Target::Linear { key } => {
                let account = self.resolve(&p.sel, "linear")?;
                let issue = self.linear_entity(&account, &key)?;
                if issue.kind != "issue" {
                    return Err(ConnectorError::invalid(format!(
                        "`{key}` is a {}, not an issue",
                        issue.kind
                    )));
                }
                let acct = account.account_id.clone();
                let comments = self.read(|c| {
                    let mut out = Vec::new();
                    for id in cache::sources(c, &acct, &issue.external_id, "issue")? {
                        if let Some(e) = cache::get(c, &acct, "comment", &id)? {
                            if !e.tombstone {
                                out.push(json!({
                                    "author": e.fields["author"].as_str().unwrap_or_default(),
                                    "body": e.fields["body"].as_str().unwrap_or_default(),
                                    "created_at": e.fields["created_at"].as_str().unwrap_or_default(),
                                }));
                            }
                        }
                    }
                    Ok(out)
                })?;
                let closed = matches!(issue.state.as_deref(), Some("completed" | "canceled"));
                Ok(json!({"issue": {
                    "tracker": "linear",
                    "reference": issue.key.clone().unwrap_or(key),
                    "title": issue.title,
                    "body": issue.fields["description"].as_str().unwrap_or_default(),
                    "state": if closed { "closed" } else { "open" },
                    "labels": issue.fields["labels"].as_array().cloned().unwrap_or_default(),
                    "comments": comments,
                    "linked_prs": [],
                    "linked_prs_complete": false,
                    "url": issue.fields["url"].as_str().unwrap_or_default(),
                    "updated_at": issue.source_version,
                }}))
            }
        }
    }

    pub(super) fn issue_update(&self, raw: Value, principal: &str) -> Result<Value> {
        let raw_params = raw.clone();
        let p: IssueUpdateParams = parse(raw)?;
        let (repo, number) = match target(p.repo.as_deref(), p.number, p.key.as_deref())? {
            Target::Github { repo, number } => (repo, number),
            Target::Linear { .. } => {
                return Err(ConnectorError::unsupported(
                    "updating Linear issues from Tamma's issue tools is not available yet",
                ))
            }
        };
        let state = match p.state.as_deref() {
            None => None,
            Some(s @ ("open" | "closed")) => Some(s.to_owned()),
            Some(other) => {
                return Err(ConnectorError::invalid(format!(
                    "`state` must be open or closed, not `{other}`"
                )))
            }
        };
        let add = clean_labels(&p.labels_add)?;
        let remove = clean_labels(&p.labels_remove)?;
        let mut body = p.comment.clone().unwrap_or_default().trim().to_owned();
        if let Some(pr) = p
            .link_pr
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if pr.len() > 300 || pr.chars().any(char::is_control) {
                return Err(ConnectorError::invalid(
                    "`link_pr` is not a valid reference",
                ));
            }
            if !body.is_empty() {
                body.push_str("\n\n");
            }
            body.push_str(&format!("Linked pull request: {pr}"));
        }
        if body.len() > MAX_COMMENT {
            return Err(ConnectorError::invalid(format!(
                "comments are limited to {MAX_COMMENT} bytes"
            )));
        }
        if state.is_none() && add.is_empty() && remove.is_empty() && body.is_empty() {
            return Err(ConnectorError::invalid("no issue changes to apply"));
        }
        let account = self.resolve(&p.sel, "forge")?;
        require_github(&account)?;
        account.require_writable("issues")?;
        let target = format!("issue:{}:{repo}#{number}", account.account_id);
        let acct = account.account_id.clone();
        self.mutate(
            Mutation {
                scope: "tracker.issue.update",
                principal,
                command_id: p.command_id.clone(),
                params: &raw_params,
                action_key: "effect:tracker.issue.update",
                confirmed: p.confirmed,
                account: &account,
                target,
                metadata: None,
            },
            || {
                let proof = self.guard_repo_access(
                    &account,
                    p.sel.project_id.as_deref(),
                    p.sel.run_id.as_deref(),
                    &repo,
                    None,
                    "tracker.issue.update",
                    AccessKind::Write,
                )?;
                let (after, comment_id) = self.with_api(&account, None, proof, |api| {
                    let mut after = None;
                    if state.is_some() || !add.is_empty() || !remove.is_empty() {
                        let current = gh_issue(api, &repo, number)?;
                        let mut patch = serde_json::Map::new();
                        if let Some(s) = &state {
                            patch.insert("state".into(), json!(s));
                        }
                        if !add.is_empty() || !remove.is_empty() {
                            let mut labels: Vec<String> = gh_labels(&current)
                                .into_iter()
                                .filter(|l| !remove.iter().any(|r| r.eq_ignore_ascii_case(l)))
                                .collect();
                            for l in &add {
                                if !labels.iter().any(|x| x.eq_ignore_ascii_case(l)) {
                                    labels.push(l.clone());
                                }
                            }
                            patch.insert("labels".into(), json!(labels));
                        }
                        after = Some(api.json(
                            "PATCH",
                            &format!("/repos/{repo}/issues/{number}"),
                            Some(&Value::Object(patch)),
                        )?);
                    }
                    let mut comment_id = None;
                    if !body.is_empty() {
                        let c = api.json(
                            "POST",
                            &format!("/repos/{repo}/issues/{number}/comments"),
                            Some(&json!({"body": body})),
                        )?;
                        comment_id = Some(id_str(&c["id"]));
                    }
                    Ok((after, comment_id))
                })?;
                let mut response =
                    json!({"reference": format!("{repo}#{number}"), "updated": true});
                if let Some(a) = &after {
                    response["state"] = json!(if a["state"].as_str() == Some("closed") {
                        "closed"
                    } else {
                        "open"
                    });
                    response["labels"] = json!(gh_labels(a));
                }
                if let Some(id) = &comment_id {
                    response["comment_id"] = json!(id);
                }
                let entity = format!("{repo}#{number}");
                let commit: Commit = Box::new(move |tx| {
                    ev(
                        "TRACKER.MUTATION.SETTLED",
                        json!({"account_id": acct, "tracker": "github", "operation": "issue.update",
                               "entity_id": entity, "scope": repo, "status": "settled"}),
                    )
                    .tag("accountId", &acct)
                    .emit(tx)
                });
                Ok((response, commit))
            },
        )
    }

    /// `tracker.issue.create`: files a GitHub issue. Idempotent by `command_id`: a retry
    /// replays the first answer instead of filing a second issue.
    pub(super) fn issue_create(&self, raw: Value, principal: &str) -> Result<Value> {
        let raw_params = raw.clone();
        let p: IssueCreateParams = parse(raw)?;
        validate_repo(&p.repo)?;
        // What other people read: no credential, home folder, local path or personal detail,
        // whatever the caller sent.
        let title = tamma_core::redact::scrub_for_posting(p.title.trim());
        let body = tamma_core::redact::scrub_for_posting(&p.body);
        if title.is_empty()
            || title.chars().count() > MAX_TITLE
            || title.chars().any(char::is_control)
        {
            return Err(ConnectorError::invalid(format!(
                "an issue title is 1 to {MAX_TITLE} characters on one line"
            )));
        }
        if body.len() > MAX_BODY {
            return Err(ConnectorError::invalid(format!(
                "an issue body is limited to {MAX_BODY} bytes"
            )));
        }
        let labels = clean_labels(&p.labels)?;
        let account = self.resolve(&p.sel, "forge")?;
        require_github(&account)?;
        account.require_writable("issues")?;
        let repo = p.repo.clone();
        let target = format!("issue:{}:{repo}#new", account.account_id);
        let acct = account.account_id.clone();
        self.mutate(
            Mutation {
                scope: "tracker.issue.create",
                principal,
                command_id: p.command_id.clone(),
                params: &raw_params,
                action_key: "effect:git.issue.create",
                confirmed: p.confirmed,
                account: &account,
                target,
                metadata: None,
            },
            || {
                let mut request = json!({"title": title, "body": body});
                if !labels.is_empty() {
                    request["labels"] = json!(labels);
                }
                let proof = self.guard_repo_access(
                    &account,
                    p.sel.project_id.as_deref(),
                    p.sel.run_id.as_deref(),
                    &repo,
                    None,
                    "tracker.issue.create",
                    AccessKind::Write,
                )?;
                let created = self.with_api(&account, None, proof, |api| {
                    api.json("POST", &format!("/repos/{repo}/issues"), Some(&request))
                })?;
                let number = created["number"].as_u64().unwrap_or(0);
                if number == 0 {
                    return Err(ConnectorError::invalid(
                        "GitHub did not return the new issue",
                    ));
                }
                let response = json!({"reference": format!("{repo}#{number}"), "number": number,
                                      "url": s(&created, "html_url"), "created": true});
                let entity = format!("{repo}#{number}");
                let commit: Commit = Box::new(move |tx| {
                    ev(
                        "TRACKER.MUTATION.SETTLED",
                        json!({"account_id": acct, "tracker": "github", "operation": "issue.create",
                               "entity_id": entity, "scope": repo, "status": "settled"}),
                    )
                    .tag("accountId", &acct)
                    .emit(tx)
                });
                Ok((response, commit))
            },
        )
    }

    /// `tracker.github.repo_id`: the repository's numeric id (stable across renames), read
    /// with the user's own GitHub sign-in. Only the id is returned.
    pub(super) fn github_repo_id(&self, raw: Value) -> Result<Value> {
        let p: RepoIdParams = parse(raw)?;
        validate_repo(&p.repo)?;
        let host = p
            .host
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .unwrap_or("github.com")
            .to_ascii_lowercase();
        validate_remote_id("host", &host)?;
        let owner = p.repo.split('/').next().unwrap_or_default().to_owned();
        let account = self.github_account_for(&p.sel, &host, &owner)?;
        let repo = p.repo;
        let proof = self.guard_repo_access(
            &account,
            p.sel.project_id.as_deref(),
            p.sel.run_id.as_deref(),
            &repo,
            None,
            "tracker.github.repo_id",
            AccessKind::Read,
        )?;
        let v = self.with_api(&account, None, proof, |api| {
            api.json("GET", &format!("/repos/{repo}"), None)
        })?;
        let id = v["id"]
            .as_u64()
            .ok_or_else(|| ConnectorError::invalid("GitHub did not return a repository id"))?;
        self.verify_response_repo_id(p.sel.project_id.as_deref(), &account.host, &repo, id)?;
        Ok(json!({"repo_id": id}))
    }

    /// The GitHub account for a repository on `host` owned by `owner`, chosen among GitHub
    /// accounts on that host only (a GitLab or Gitea account never makes it ambiguous): the
    /// project's binding, then a binding for the owner's org, then the only such account.
    fn github_account_for(&self, sel: &Sel, host: &str, owner: &str) -> Result<Account> {
        let fits = |a: &Account| {
            a.kind == ConnectorKind::Github
                && a.status == "active"
                && a.host.eq_ignore_ascii_case(host)
        };
        if let Some(id) = &sel.account_id {
            let a = self.require_account(id)?;
            require_github(&a)?;
            if !fits(&a) {
                return Err(ConnectorError::invalid(format!(
                    "account `{id}` is not a GitHub account on {host}"
                )));
            }
            return Ok(a);
        }
        let scopes = [("project", sel.project_id.as_deref()), ("org", Some(owner))];
        let bound: Vec<String> = self.read(|c| {
            let mut out = Vec::new();
            for (kind, scope) in scopes {
                let Some(scope) = scope else { continue };
                let mut stmt = c.prepare_cached(
                    "SELECT account_id FROM project_bindings
                     WHERE scope_kind = ?1 AND scope_id = ?2 COLLATE NOCASE
                       AND purpose IN ('forge', 'github_projects')
                     ORDER BY purpose",
                )?;
                let ids = stmt
                    .query_map(rusqlite::params![kind, scope], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                out.extend(ids);
            }
            Ok(out)
        })?;
        for id in bound {
            if let Ok(a) = self.require_account(&id) {
                if fits(&a) {
                    return Ok(a);
                }
            }
        }
        let candidates: Vec<Account> = self
            .read(super::accounts::active)?
            .into_iter()
            .filter(|a| fits(a))
            .collect();
        match <[Account; 1]>::try_from(candidates) {
            Ok([only]) => Ok(only),
            Err(candidates) if candidates.is_empty() => Err(ConnectorError::coded(
                tamma_core::ErrorCode::NotFound,
                crate::error::codes::ACCOUNT_NOT_FOUND,
                format!("no GitHub account is connected for {host}"),
            )),
            Err(candidates) => Err(ConnectorError::coded(
                tamma_core::ErrorCode::InvalidParams,
                crate::error::codes::ACCOUNT_AMBIGUOUS,
                format!("several GitHub accounts on {host} could read `{owner}`; bind one to the project or org"),
            )
            .with_detail(json!({"candidates": candidates.iter().map(|a| a.account_id.clone()).collect::<Vec<_>>()}))),
        }
    }

    pub(super) fn issue_find_marked(&self, raw: Value) -> Result<Value> {
        let p: IssueFindMarkedParams = parse(raw)?;
        validate_repo(&p.repo)?;
        let labels = clean_labels(std::slice::from_ref(&p.label))?;
        if labels.len() != 1 || !valid_marker(&p.marker) {
            return Err(ConnectorError::invalid(
                "one label and a `<!-- tamma:… -->` marker are required",
            ));
        }
        let account = self.resolve(&p.sel, "forge")?;
        require_github(&account)?;
        // The account the token signs in as: only its own issues are reused.
        let own = account.principal_login.trim().to_owned();
        if own.is_empty() {
            return Err(ConnectorError::invalid(
                "this GitHub account has no sign-in name to match issues against",
            ));
        }
        let repo = p.repo.clone();
        let base = format!(
            "/repos/{repo}/issues?state=open&creator={}&labels={}&sort=created&direction=asc&per_page=100",
            encode_segment(&own),
            encode_segment(&labels[0]),
        );
        for page in 1..=MAX_MARKED_PAGES {
            let path = format!("{base}&page={page}");
            let proof = self.guard_repo_access(
                &account,
                p.sel.project_id.as_deref(),
                p.sel.run_id.as_deref(),
                &repo,
                None,
                "tracker.issue.find_marked",
                AccessKind::Read,
            )?;
            let v = self.with_api(&account, None, proof, |api| api.json("GET", &path, None))?;
            let items = v.as_array().cloned().unwrap_or_default();
            let found = items.iter().find(|i| {
                !i["pull_request"].is_object()
                    && i["state"].as_str() == Some("open")
                    && i["user"]["login"]
                        .as_str()
                        .is_some_and(|l| l.eq_ignore_ascii_case(&own))
                    && gh_labels(i).iter().any(|l| l == &labels[0])
                    && i["body"].as_str().is_some_and(|b| b.contains(&p.marker))
            });
            if let Some(i) = found {
                let number = i["number"].as_u64().unwrap_or(0);
                return Ok(json!({"found": {"number": number,
                    "reference": format!("{repo}#{number}"), "url": s(i, "html_url")}}));
            }
            if items.len() < 100 {
                break;
            }
        }
        Ok(json!({"found": null}))
    }

    pub(super) fn issue_search(&self, raw: Value) -> Result<Value> {
        let p: IssueSearchParams = parse(raw)?;
        let labels = clean_labels(&p.labels)?;
        let state = p.state.clone().unwrap_or_else(|| "open".into());
        if !matches!(state.as_str(), "open" | "closed" | "all") {
            return Err(ConnectorError::invalid(
                "`state` must be open, closed or all",
            ));
        }
        let source = p.source.clone().unwrap_or_else(|| "issues".into());
        match (p.repo.as_deref(), source.as_str()) {
            (Some(repo), "issues") => {
                validate_repo(repo)?;
                let account = self.resolve(&p.sel, "forge")?;
                require_github(&account)?;
                let mut path = format!(
                    "/repos/{repo}/issues?state={state}&sort=updated&direction=desc&per_page=100"
                );
                if !labels.is_empty() {
                    let l: Vec<String> = labels.iter().map(|l| encode_segment(l)).collect();
                    path.push_str(&format!("&labels={}", l.join(",")));
                }
                let proof = self.guard_repo_access(
                    &account,
                    p.sel.project_id.as_deref(),
                    p.sel.run_id.as_deref(),
                    repo,
                    None,
                    "tracker.issue.search",
                    AccessKind::Read,
                )?;
                let v = self.with_api(&account, None, proof, |api| api.json("GET", &path, None))?;
                let items: Vec<Value> = v
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|i| !i["pull_request"].is_object())
                    .map(|i| {
                        // Open sub-issues, from GitHub's sub-issue summary when it has one.
                        let sub = &i["sub_issues_summary"];
                        let open_children = sub["total"]
                            .as_u64()
                            .unwrap_or(0)
                            .saturating_sub(sub["completed"].as_u64().unwrap_or(0));
                        json!({"key": format!("#{}", i["number"].as_u64().unwrap_or(0)),
                               "title": s(i, "title"), "url": s(i, "html_url"),
                               "updated_at": s(i, "updated_at"), "labels": gh_labels(i),
                               "milestone": i["milestone"]["title"].as_str(),
                               "open_children": open_children})
                    })
                    .collect();
                Ok(json!({"items": items}))
            }
            (Some(repo), "security_alerts") => {
                validate_repo(repo)?;
                let account = self.resolve(&p.sel, "forge")?;
                require_github(&account)?;
                let proof = self.guard_repo_access(
                    &account,
                    p.sel.project_id.as_deref(),
                    p.sel.run_id.as_deref(),
                    repo,
                    None,
                    "tracker.issue.search",
                    AccessKind::Read,
                )?;
                let v = self.with_api(&account, None, proof, |api| {
                    api.json(
                        "GET",
                        &format!("/repos/{repo}/dependabot/alerts?state=open&per_page=100"),
                        None,
                    )
                })?;
                let items: Vec<Value> = v
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|a| {
                        let number = a["number"].as_u64().unwrap_or(0);
                        json!({"key": format!("alert:{number}"), "number": number,
                               "title": s(&a["security_advisory"], "summary"),
                               "severity": a["security_advisory"]["severity"].as_str(),
                               "url": s(a, "html_url"),
                               "updated_at": s(a, "updated_at"), "labels": []})
                    })
                    .collect();
                Ok(json!({"items": items}))
            }
            (None, "issues") => {
                let account = self.resolve(&p.sel, "linear")?;
                let acct = account.account_id.clone();
                let mut edges = Vec::new();
                if let Some(team) = &p.team_id {
                    validate_remote_id("team_id", team)?;
                    edges.push(("team".to_owned(), team.clone()));
                }
                let filter = cache::IssueFilter {
                    kind: "issue".into(),
                    edges,
                    state: None,
                    text: None,
                    after: None,
                    limit: 500,
                };
                let (rows, _) = self.read(|c| cache::query(c, &acct, &filter))?;
                let matching: Vec<cache::Entity> = rows
                    .into_iter()
                    .filter(|e| {
                        let closed = linear_closed(e);
                        match state.as_str() {
                            "open" => !closed,
                            "closed" => closed,
                            _ => true,
                        }
                    })
                    .filter(|e| {
                        let have: Vec<&str> = e.fields["labels"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .collect();
                        labels
                            .iter()
                            .all(|l| have.iter().any(|h| h.eq_ignore_ascii_case(l)))
                    })
                    .collect();
                // One read of the cache for every item's relations.
                let items: Vec<Value> = self.read(|c| {
                    matching
                        .iter()
                        .map(|e| {
                            let (open_children, milestone, parent) =
                                linear_relations(c, &acct, e)?;
                            Ok(
                                json!({"key": e.key.clone().unwrap_or(e.external_id.clone()),
                                   "title": e.title,
                                   "updated_at": e.source_version,
                                   "labels": e.fields["labels"].as_array().cloned().unwrap_or_default(),
                                   "open_children": open_children,
                                   "milestone": milestone,
                                   "parent": parent}),
                            )
                        })
                        .collect()
                })?;
                Ok(json!({"items": items}))
            }
            (None, "security_alerts") => Err(ConnectorError::invalid(
                "security alerts need a GitHub `repo`",
            )),
            _ => Err(ConnectorError::invalid(
                "`source` must be issues or security_alerts",
            )),
        }
    }
}
