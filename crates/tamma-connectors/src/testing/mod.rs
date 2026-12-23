//! Deterministic, in-memory fake providers for hermetic tests (no sockets, no network).
//!
//! [`FakeProviders`] implements [`HttpTransport`] and routes each request by URL to a stateful
//! fake GitHub (REST + Projects v2 GraphQL), Linear (GraphQL) or Jira Cloud (REST + Agile)
//! backend. Tokens are registered per fake user; unknown credentials get `401`. Every request
//! is recorded so tests can prove secrets only ever travel in the `authorization` header.
//! Faults are explicit: [`FakeProviders::set_offline`] makes nothing reach the provider, and
//! [`FakeProviders::lose_after_apply`] applies an effect but drops its response.
//!
//! [`Scripted`] is a canned-response transport for adapter mapping tests.

mod github;
mod jira;
pub mod juice;
mod linear;

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard};

use base64::Engine as _;
use serde_json::{json, Value};

use crate::http::{HttpRequest, HttpResponse, HttpTransport, TransportError};

pub use github::{GhCheck, GhIssue, GhPr};
pub use linear::LinearDemo;

/// A registered fake identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeUser {
    pub id: String,
    pub login: String,
}

#[derive(Debug, Default)]
struct State {
    offline: bool,
    tokens: HashMap<String, FakeUser>,
    lose: Vec<String>,
    log: Vec<HttpRequest>,
    clock: u64,
    gh: github::GitHub,
    linear: linear::Linear,
    jira: jira::Jira,
}

impl State {
    /// A strictly increasing RFC 3339 timestamp.
    fn tick(&mut self) -> String {
        tick(&mut self.clock)
    }
}

/// The fake provider universe.
#[derive(Debug, Default)]
pub struct FakeProviders {
    state: Mutex<State>,
    juice: juice::FakeJuice,
}

/// Advances a fake clock and returns its RFC 3339 timestamp.
pub(crate) fn tick(clock: &mut u64) -> String {
    *clock += 1;
    let n = *clock;
    format!(
        "2026-01-01T{:02}:{:02}:{:02}.000Z",
        (n / 3600) % 24,
        (n / 60) % 60,
        n % 60
    )
}

pub(crate) fn json_resp(status: u16, v: &Value) -> HttpResponse {
    HttpResponse::json(status, v)
}

pub(crate) fn err_resp(status: u16, message: &str) -> HttpResponse {
    HttpResponse::json(
        status,
        &json!({"message": message, "errorMessages": [message]}),
    )
}

/// Splits a URL into `(host, path, query)`.
pub(crate) fn split_url(url: &str) -> (String, String, String) {
    let rest = url.strip_prefix("https://").unwrap_or(url);
    let (host, path) = rest.split_once('/').map_or((rest, ""), |(h, p)| (h, p));
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    (host.to_owned(), format!("/{path}"), query.to_owned())
}

pub(crate) fn query_param(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|kv| {
        kv.split_once('=')
            .filter(|(k, _)| *k == key)
            .map(|(_, v)| v.to_owned())
    })
}

/// A 40-hex deterministic SHA for fake merge commits.
pub(crate) fn fake_sha(seed: &str) -> String {
    crate::publish::sha256_hex(seed.as_bytes())[..40].to_owned()
}

impl FakeProviders {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The fake Juice every `tryjuice.ai` request is answered by.
    pub fn juice(&self) -> &juice::FakeJuice {
        &self.juice
    }

    /// Registers a credential for a fake user.
    pub fn add_token(&self, token: &str, id: &str, login: &str) {
        self.lock().tokens.insert(
            token.to_owned(),
            FakeUser {
                id: id.into(),
                login: login.into(),
            },
        );
    }

    /// Revokes a credential (subsequent calls get `401`).
    pub fn revoke_token(&self, token: &str) {
        self.lock().tokens.remove(token);
    }

    /// When `true`, every request fails before reaching the provider.
    pub fn set_offline(&self, offline: bool) {
        self.lock().offline = offline;
    }

    /// The next request whose `"METHOD path"` contains `pattern` is applied, but its response
    /// is lost (`TransportError::LostAfterSend`).
    pub fn lose_after_apply(&self, pattern: &str) {
        self.lock().lose.push(pattern.to_owned());
    }

    /// Every recorded request.
    pub fn requests(&self) -> Vec<HttpRequest> {
        self.lock().log.clone()
    }

    /// Number of recorded requests whose `"METHOD url"` contains `needle`.
    pub fn count(&self, needle: &str) -> usize {
        self.lock()
            .log
            .iter()
            .filter(|r| format!("{} {}", r.method, r.url).contains(needle))
            .count()
    }

    /// Asserts the secret appears only in `authorization` headers (never in URLs or bodies).
    pub fn secret_only_in_auth(&self, secret: &str) -> bool {
        self.lock().log.iter().all(|r| {
            !r.url.contains(secret)
                && !r
                    .body
                    .as_ref()
                    .is_some_and(|b| String::from_utf8_lossy(b).contains(secret))
                && r.headers
                    .iter()
                    .all(|(k, v)| k == "authorization" || !v.contains(secret))
        })
    }

    fn token_of(req: &HttpRequest) -> Option<String> {
        let auth = req.header("authorization")?;
        if let Some(t) = auth
            .strip_prefix("Bearer ")
            .or_else(|| auth.strip_prefix("token "))
        {
            return Some(t.to_owned());
        }
        if let Some(b) = auth.strip_prefix("Basic ") {
            let raw = base64::engine::general_purpose::STANDARD.decode(b).ok()?;
            let text = String::from_utf8(raw).ok()?;
            return text.split_once(':').map(|(_, t)| t.to_owned());
        }
        Some(auth.to_owned())
    }

    // ---- GitHub ------------------------------------------------------------------------

    /// Points `branch` of `repo` at `sha` (PR heads follow their branch).
    pub fn gh_set_branch(&self, repo: &str, branch: &str, sha: &str) {
        let mut s = self.lock();
        let now = s.tick();
        s.gh.set_branch(repo, branch, sha, &now);
    }

    /// Adds a check run for `sha`; returns its id.
    pub fn gh_add_check(
        &self,
        repo: &str,
        sha: &str,
        name: &str,
        conclusion: Option<&str>,
        actions: bool,
        log: &str,
    ) -> u64 {
        self.lock()
            .gh
            .add_check(repo, sha, name, conclusion, actions, log)
    }

    /// Completes a check run with a conclusion.
    pub fn gh_complete_check(&self, id: u64, conclusion: &str) {
        self.lock().gh.complete_check(id, conclusion);
    }

    /// Records a real Git merge commit SHA for a merged pull request in test fixtures.
    pub fn gh_set_pr_merge_sha(&self, repo: &str, number: u64, sha: &str) {
        self.lock().gh.set_pr_merge_sha(repo, number, sha);
    }

    /// Adds a label to a repository.
    pub fn gh_add_repo_label(&self, repo: &str, name: &str) {
        self.lock().gh.add_repo_label(repo, name);
    }

    /// A repository's labels.
    pub fn gh_repo_labels(&self, repo: &str) -> Vec<String> {
        self.lock().gh.repo_labels(repo)
    }

    /// Sets a pull request's description and labels, as another author would (adds an open
    /// pull request when there is none).
    pub fn gh_set_pr_text(&self, repo: &str, number: u64, body: &str, labels: &[&str]) {
        self.lock().gh.set_pr_text(repo, number, body, labels);
    }

    /// Someone else edits the pull request's description once `reads` more reads of it have
    /// been served (the next read after those sees the edit).
    pub fn gh_edit_pr_after_reads(&self, repo: &str, number: u64, reads: u32) {
        self.lock().gh.edit_pr_after_reads(repo, number, reads);
    }

    /// Gives pull request `number` (added when missing, with an empty description) other
    /// branches and another author: someone's pull request on Tamma's branch, or one with the
    /// same number in a recreated repository.
    pub fn gh_replace_pr(&self, repo: &str, number: u64, head: &str, base: &str, author: &str) {
        self.lock().gh.replace_pr(repo, number, head, base, author);
    }

    /// The next `times` removals of `label` from pull request `number` are refused (`422`).
    pub fn gh_refuse_label_removal(&self, repo: &str, number: u64, label: &str, times: u32) {
        self.lock()
            .gh
            .refuse_label_removal(repo, number, label, times);
    }

    /// Sets a pull request's head, open or not (a later push the provider then merged).
    pub fn gh_set_pr_head(&self, repo: &str, number: u64, sha: &str) {
        self.lock().gh.set_pr_head(repo, number, sha);
    }

    /// The merge endpoint answers `200` with `"merged": false` and merges nothing.
    pub fn gh_merge_answers_unmerged(&self, on: bool) {
        self.lock().gh.merge_answers_unmerged = on;
    }

    /// A snapshot of one pull request.
    pub fn gh_pr(&self, repo: &str, number: u64) -> Option<GhPr> {
        self.lock().gh.pr(repo, number)
    }

    /// Every check run for a head.
    pub fn gh_checks(&self, repo: &str, sha: &str) -> Vec<GhCheck> {
        self.lock().gh.checks_for(repo, sha)
    }

    /// Merges a pull request outside Tamma (an external observation).
    pub fn gh_merge_externally(&self, repo: &str, number: u64) {
        let mut s = self.lock();
        let now = s.tick();
        s.gh.merge_external(repo, number, &now);
    }

    /// Adds an open issue, opened by someone other than any test account.
    pub fn gh_add_issue(&self, repo: &str, number: u64, title: &str, body: &str, labels: &[&str]) {
        self.gh_add_issue_by(repo, number, "someone-else", title, body, labels);
    }

    /// Adds an open issue opened by `author`.
    pub fn gh_add_issue_by(
        &self,
        repo: &str,
        number: u64,
        author: &str,
        title: &str,
        body: &str,
        labels: &[&str],
    ) {
        let mut s = self.lock();
        let now = s.tick();
        s.gh.add_issue(repo, number, author, title, body, labels, &now);
    }

    /// Adds a comment to an issue as `author`.
    pub fn gh_comment_issue(&self, repo: &str, number: u64, author: &str, body: &str) {
        let mut s = self.lock();
        let now = s.tick();
        if let Some(i) = s.gh.issue_mut(repo, number) {
            i.comments.push((author.to_owned(), body.to_owned()));
            i.updated_at = now;
        }
    }

    /// Records that pull request `pr` (same repository) mentions issue `number`.
    pub fn gh_link_issue_pr(&self, repo: &str, number: u64, pr: u64) {
        if let Some(i) = self.lock().gh.issue_mut(repo, number) {
            i.linked_prs.push(pr);
        }
    }

    /// A snapshot of one issue.
    pub fn gh_issue(&self, repo: &str, number: u64) -> Option<GhIssue> {
        self.lock().gh.issue(repo, number)
    }

    /// Opens a Dependabot alert.
    pub fn gh_add_alert(&self, repo: &str, number: u64) {
        let mut s = self.lock();
        let now = s.tick();
        s.gh.add_alert(repo, number, &now);
    }

    /// Creates a Projects v2 project with Status / Estimate / Sprint / Notes / Assignees fields.
    pub fn gh_add_project(&self, id: &str, title: &str) {
        self.lock().gh.add_project(id, title);
    }

    /// Adds an issue item to a project.
    pub fn gh_add_project_item(
        &self,
        project: &str,
        item_id: &str,
        repo: &str,
        number: u64,
        title: &str,
    ) {
        let mut s = self.lock();
        let now = s.tick();
        s.gh.add_item(project, item_id, repo, number, title, &now);
    }

    /// The raw field value nodes of a project item.
    pub fn gh_item_values(&self, project: &str, item_id: &str) -> Value {
        self.lock().gh.item_values(project, item_id)
    }

    // ---- Linear ------------------------------------------------------------------------

    /// Seeds a small workspace: team, states, labels, an initiative with a project, two
    /// milestones, a cycle, an epic with children, a blocking relation and a comment.
    pub fn linear_seed_demo(&self) -> LinearDemo {
        let mut guard = self.lock();
        let s = &mut *guard;
        linear::seed(&mut s.linear, &mut s.clock)
    }

    /// Simulates an edit in the Linear UI.
    pub fn linear_edit_document(&self, id: &str, content: &str) {
        let mut s = self.lock();
        let now = s.tick();
        s.linear.edit_document(id, content, &now);
    }

    /// Simulates a deletion in the Linear UI.
    pub fn linear_delete_document(&self, id: &str) {
        self.lock().linear.delete("documents", id);
    }

    /// Renames an issue remotely (bumps `updatedAt`).
    pub fn linear_rename_issue(&self, id: &str, title: &str) {
        let mut s = self.lock();
        let now = s.tick();
        s.linear.rename_issue(id, title, &now);
    }

    /// Every remote document node.
    pub fn linear_documents(&self) -> Vec<Value> {
        self.lock().linear.all("documents")
    }

    /// One remote issue node.
    pub fn linear_issue(&self, id: &str) -> Option<Value> {
        self.lock().linear.get("issues", id)
    }

    /// The next response of `operation` carries a partial GraphQL error.
    pub fn linear_partial_error(&self, operation: &str, message: &str) {
        self.lock()
            .linear
            .partial
            .push((operation.to_owned(), message.to_owned()));
    }

    // ---- Jira --------------------------------------------------------------------------

    /// Seeds a scrum project `key` with board 1, sprints 10 (active) and 11 (future), and
    /// issues `KEY-1` (To Do) and `KEY-2` (In Progress).
    pub fn jira_seed_demo(&self, key: &str) {
        let mut s = self.lock();
        let a = s.tick();
        let b = s.tick();
        s.jira.seed(key, &a, &b);
    }

    /// One remote Jira issue.
    pub fn jira_issue(&self, key: &str) -> Option<Value> {
        self.lock().jira.issues.get(key).cloned()
    }

    fn route(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        let mut s = self.lock();
        s.log.push(req.clone());
        if s.offline {
            return Err(TransportError::Offline("fake network is offline".into()));
        }
        let user = match Self::token_of(req).and_then(|t| s.tokens.get(&t).cloned()) {
            Some(u) => u,
            None => return Ok(err_resp(401, "Bad credentials")),
        };
        let (host, path, query) = split_url(&req.url);
        let line = format!("{} {}", req.method, path);
        let lose = s.lose.iter().position(|p| line.contains(p.as_str()));
        let now = s.tick();
        let body = req.json_body();
        let resp = if host.contains("linear") {
            linear::handle(&mut s.linear, &user, &body, &now)
        } else if path.starts_with("/rest/") {
            jira::handle(
                &mut s.jira,
                &user,
                &host,
                &req.method,
                &path,
                &query,
                &body,
                &now,
            )
        } else if path.ends_with("/graphql") {
            github::handle_graphql(&mut s.gh, &body, &now)
        } else {
            let base = if host == "api.github.com" {
                path.clone()
            } else {
                path.trim_start_matches("/api/v3").to_owned()
            };
            github::handle_rest(&mut s.gh, &user, &req.method, &base, &query, &body, &now)
        };
        if let Some(i) = lose {
            s.lose.remove(i);
            return Err(TransportError::LostAfterSend(
                "fake response dropped".into(),
            ));
        }
        Ok(resp)
    }
}

impl HttpTransport for FakeProviders {
    fn send(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        // Juice has its own fake, with its own sign-in service and request log.
        if split_url(&req.url).0.ends_with("tryjuice.ai") {
            return self.juice.send(req);
        }
        self.route(req)
    }
}

/// A canned-response transport: the first queued response whose method matches and whose
/// URL contains the pattern is returned (once); anything else gets `404`.
#[derive(Debug, Default)]
pub struct Scripted {
    queue: Mutex<VecDeque<(String, String, HttpResponse)>>,
    log: Mutex<Vec<HttpRequest>>,
}

impl Scripted {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn on(&self, method: &str, url_contains: &str, resp: HttpResponse) -> &Self {
        self.queue
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push_back((method.to_owned(), url_contains.to_owned(), resp));
        self
    }

    pub fn requests(&self) -> Vec<HttpRequest> {
        self.log.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

impl HttpTransport for Scripted {
    fn send(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        self.log
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(req.clone());
        let mut q = self.queue.lock().unwrap_or_else(|p| p.into_inner());
        let hit = q
            .iter()
            .position(|(m, u, _)| *m == req.method && req.url.contains(u.as_str()))
            .and_then(|i| q.remove(i));
        Ok(match hit {
            Some((_, _, r)) => r,
            None => err_resp(404, "Not Found"),
        })
    }
}

/// Exercise the caller against an HTTP error whose echoed credential crosses the detail budget.
#[cfg(test)]
pub(crate) fn assert_redacted_failure(
    transport: &Scripted,
    method: &str,
    path: &str,
    request: impl FnOnce(&crate::http::Api<'_>) -> crate::Result<()>,
) {
    use crate::{
        http::{Api, Auth, Budgets},
        vault::Secret,
    };
    let secret = Secret::new("fixture-opaque-prefix-extends-beyond-the-budget").unwrap();
    let message = format!("{} {}", "x".repeat(260), secret.expose());
    transport.on(
        method,
        path,
        HttpResponse::json(400, &json!({"message": message})),
    );
    let api = Api {
        transport,
        base: "https://example.invalid".into(),
        auth: Auth::Basic {
            username: "fixture".into(),
        },
        secret: &secret,
        budgets: &Budgets::new(),
        budget_key: "fixture".into(),
    };
    let error = request(&api).unwrap_err();
    let detail = error.data.unwrap();
    assert_eq!(detail["status"], 400);
    let message = detail["remote_message"].as_str().unwrap();
    assert!(message.contains("[redacted]"));
    assert!(!message.contains("fixture-opaque"));
}

#[cfg(test)]
#[path = "../../tests/unit/testing_recovery.rs"]
mod testing_recovery;
