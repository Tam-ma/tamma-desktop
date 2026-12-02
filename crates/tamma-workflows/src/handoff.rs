//! Cross-project hand-off: a project's Tamma works only on its own project, and hands work
//! for another project to that project's own Tamma.
//!
//! The tools mirror the T3 Code orchestration tools: `project_list`, `project_create`,
//! `project_clone`, `thread_launch`, `thread_send`, `thread_read` and `thread_wait`.
//!
//! * `thread_launch` opens a new top-level thread in the other project (with its own worktree,
//!   from `origin/main` unless told otherwise) and wakes that project's Tamma with the brief.
//!   The other project owns the work from there, under its own scope, rules and audit.
//! * `thread_send` sends a follow-up or the final result back. A result (`done`, `needs-you`
//!   or `failed`) settles the hand-off; `done` unblocks the issue that waited on it.
//! * An issue that waits on a hand-off is `blocked` (`issue_links`), so it is never picked
//!   up as ready work meanwhile.
//!
//! Events carry only project, thread, issue and pull request ids and outcomes: never brief
//! or message text, paths or file names.

use std::path::PathBuf;
use std::sync::Arc;

use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::docs::parse;
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::orc::{record_message, OrcMessage};
use crate::service::{stable_id, Workflows};

/// One project as the host lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostProject {
    pub id: String,
    pub title: String,
    pub workspace_root: PathBuf,
}

/// One top-level thread as the host shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostThread {
    pub thread_id: String,
    pub project_id: String,
    pub title: String,
    /// `ready`, `working`, `waiting`, `completed`, `failed`, …
    pub work_state: String,
}

/// How a new thread gets its checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Workspace {
    /// The project's own folder.
    Root,
    /// A new worktree from `base_ref`.
    Worktree { base_ref: String },
}

/// What the host (Tamma Desktop's daemon) does for the hand-off tools: projects and threads
/// live outside the workflow store.
pub trait ProjectHost: Send + Sync + std::fmt::Debug {
    fn projects(&self) -> Result<Vec<HostProject>>;
    /// Registers `folder` (a Git working tree's root) as a project, like `project.add`.
    fn register(&self, folder: &std::path::Path) -> Result<HostProject>;
    /// The folder a new project called `title` goes in when none is named.
    fn default_folder(&self, title: &str) -> Result<PathBuf>;
    /// A new top-level thread in `project_id`.
    fn create_thread(
        &self,
        project_id: &str,
        title: &str,
        task: &str,
        workspace: &Workspace,
    ) -> Result<HostThread>;
    fn thread(&self, thread_id: &str) -> Result<Option<HostThread>>;
    /// The project's own thread (its Tamma chat).
    fn project_thread(&self, project_id: &str) -> Result<Option<String>>;
}

/// Longest `thread_wait` (an orchestrator turn waits at most this long).
const MAX_WAIT_MS: u64 = 30_000;
/// Longest brief or message.
const MAX_TEXT: usize = 16_000;

/// The final outcome a thread reports back.
fn outcome_state(outcome: &str) -> Result<&'static str> {
    match outcome {
        "done" => Ok("done"),
        "needs-you" => Ok("needs_you"),
        "failed" => Ok("failed"),
        _ => Err(WorkflowError::invalid(
            "`result.outcome` must be done, needs-you or failed",
        )),
    }
}

fn text(field: &str, raw: &str) -> Result<String> {
    let t = raw.trim();
    if t.is_empty() || t.chars().count() > MAX_TEXT {
        return Err(WorkflowError::invalid(format!(
            "`{field}` must be 1-{MAX_TEXT} characters"
        )));
    }
    Ok(t.to_owned())
}

/// A short id (issue, pull request, commit) from a result: one line, no more than 300 bytes.
fn short(field: &str, v: Option<&str>) -> Result<Option<String>> {
    match v.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) if s.len() <= 300 && !s.chars().any(char::is_control) => Ok(Some(s.to_owned())),
        Some(_) => Err(WorkflowError::invalid(format!(
            "`{field}` must be a short reference on one line"
        ))),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    #[serde(default)]
    cursor: Option<usize>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct CreateArgs {
    title: String,
    #[serde(default)]
    workspace_root: Option<String>,
    #[serde(default)]
    create_workspace_root_if_missing: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct CloneArgs {
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    repository: Option<String>,
    #[serde(default)]
    remote_url: Option<String>,
    destination_path: String,
    #[serde(default)]
    protocol: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct WorkspaceStrategy {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    base_ref: Option<String>,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    start_from_origin: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct LaunchArgs {
    project_id: String,
    title: String,
    message: String,
    #[serde(default)]
    workspace_strategy: Option<WorkspaceStrategy>,
    #[serde(default)]
    client_request_id: Option<String>,
    /// This project's issue that waits on the hand-off (`#12`, `owner/repo#12`, `ENG-12`).
    #[serde(default)]
    from_issue: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResultArgs {
    #[serde(default)]
    outcome: Option<String>,
    #[serde(default)]
    issue: Option<String>,
    #[serde(default)]
    pr: Option<String>,
    #[serde(default)]
    head: Option<String>,
    #[serde(default)]
    merged: Option<bool>,
    #[serde(default)]
    checks: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct SendArgs {
    thread_id: String,
    message: String,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    result: Option<ResultArgs>,
    #[serde(default)]
    client_request_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ReadArgs {
    thread_id: String,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct WaitArgs {
    thread_id: String,
    #[serde(default)]
    timeout_ms: Option<u64>,
}

/// One hand-off as stored in `issue_links`.
#[derive(Debug, Clone)]
struct Link {
    thread_id: String,
    project_id: String,
    issue_ref: Option<String>,
    from_thread_id: Option<String>,
    blocked_by_project_id: String,
    blocked_by_issue_ref: Option<String>,
    pr: Option<String>,
    state: String,
}

const LINK_COLS: &str = "thread_id, project_id, issue_ref, from_thread_id, blocked_by_project_id, blocked_by_issue_ref, pr, state";

fn link_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Link> {
    Ok(Link {
        thread_id: r.get(0)?,
        project_id: r.get(1)?,
        issue_ref: r.get(2)?,
        from_thread_id: r.get(3)?,
        blocked_by_project_id: r.get(4)?,
        blocked_by_issue_ref: r.get(5)?,
        pr: r.get(6)?,
        state: r.get(7)?,
    })
}

fn load_link(conn: &Connection, thread_id: &str) -> Result<Option<Link>> {
    Ok(conn
        .query_row(
            &format!("SELECT {LINK_COLS} FROM issue_links WHERE thread_id = ?1"),
            [thread_id],
            link_row,
        )
        .optional()?)
}

/// The status a hand-off shows (`thread_wait`, `thread_read`).
fn link_status(state: &str) -> &'static str {
    match state {
        "done" => "completed",
        "needs_you" => "needs-you",
        "failed" => "failed",
        _ => "running",
    }
}

/// Issues of `project_id` that wait on an open hand-off (their `issue_ref` as stored).
pub(crate) fn blocked_issues(conn: &Connection, project_id: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT issue_ref FROM issue_links
         WHERE project_id = ?1 AND issue_ref IS NOT NULL AND state != 'done'",
    )?;
    let rows = stmt
        .query_map([project_id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Whether two issue references name the same issue of this project (`#12` and
/// `acme/app#12` do when `acme/app` is the project's repository).
pub(crate) fn same_issue(
    sources: &crate::issue_sources::IssueSources,
    ctx: &crate::issues::IssueContext,
    a: &str,
    b: &str,
) -> bool {
    let (Ok(x), Ok(y)) = (sources.parse(ctx, a), sources.parse(ctx, b)) else {
        return a.trim().eq_ignore_ascii_case(b.trim());
    };
    x.tracker == y.tracker
        && x.number == y.number
        && x.key == y.key
        && match (&x.repo, &y.repo) {
            (Some(p), Some(q)) => p.eq_ignore_ascii_case(q),
            _ => true,
        }
}

/// `owner/name` for `repository`, or the URL as given. A URL that carries a user name or
/// password is refused: git's own credential helpers sign in.
/// Drops absent fields: an event payload never carries a null.
fn no_nulls(mut v: Value) -> Value {
    if let Some(o) = v.as_object_mut() {
        o.retain(|_, x| !x.is_null());
    }
    v
}

fn clone_url(args: &CloneArgs) -> Result<String> {
    if let Some(url) = args
        .remote_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some((scheme, rest)) = url.split_once("://") {
            let authority = rest.split('/').next().unwrap_or("");
            // `ssh://git@host` names the ssh user; anything else before `@` is a sign-in.
            let user = authority.rsplit_once('@').map(|(u, _)| u);
            let web = scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http");
            if user.is_some_and(|u| web || u.contains(':')) {
                return Err(WorkflowError::invalid(
                    "Leave sign-in details out of the address; git signs in with its own helpers.",
                ));
            }
        }
        if url.starts_with('-') || url.chars().any(char::is_control) {
            return Err(WorkflowError::invalid(
                "`remoteUrl` is not a repository address",
            ));
        }
        return Ok(url.to_owned());
    }
    let repo = args
        .repository
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| WorkflowError::invalid("Name `repository` (owner/name) or `remoteUrl`."))?;
    let valid = repo.split('/').count() == 2
        && repo
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'));
    if !valid || repo.contains("..") {
        return Err(WorkflowError::invalid("`repository` must be owner/name"));
    }
    match args.provider.as_deref().unwrap_or("github") {
        "github" => {}
        _ => {
            return Err(WorkflowError::invalid(
                "Only GitHub repositories can be named; pass `remoteUrl` for others.",
            ))
        }
    }
    Ok(match args.protocol.as_deref() {
        Some("ssh") => format!("git@github.com:{repo}.git"),
        _ => format!("https://github.com/{repo}.git"),
    })
}

fn git() -> Result<tamma_git::Git> {
    tamma_git::Git::system().map_err(|e| WorkflowError::invalid(e.to_string()))
}

fn git_err(e: tamma_git::GitError) -> WorkflowError {
    WorkflowError::invalid(tamma_core::redact::sanitize(&e.to_string(), 300))
}

impl Workflows {
    pub fn set_project_host(&self, host: Arc<dyn ProjectHost>) {
        *crate::service::lock(&self.project_host) = Some(host);
    }

    fn host(&self) -> Result<Arc<dyn ProjectHost>> {
        crate::service::lock(&self.project_host)
            .clone()
            .ok_or_else(|| WorkflowError::invalid("Projects are not available here."))
    }

    fn project_title(&self, project_id: &str) -> Result<String> {
        Ok(self
            .host()?
            .projects()?
            .into_iter()
            .find(|p| p.id == project_id)
            .map_or_else(|| project_id.to_owned(), |p| p.title))
    }

    /// One hand-off tool called by `project`'s Tamma (already governed by its action key).
    pub(crate) fn handoff_tool(&self, project: &str, tool: &str, args: Value) -> Result<Value> {
        match tool {
            "project_list" => self.project_list_tool(parse(args)?),
            "project_create" => self.project_create_tool(project, parse(args)?),
            "project_clone" => self.project_clone_tool(project, parse(args)?),
            "thread_launch" => self.thread_launch_tool(project, parse(args)?),
            "thread_send" => self.thread_send_tool(project, parse(args)?),
            "thread_read" => self.thread_read_tool(parse(args)?),
            "thread_wait" => self.thread_wait_tool(parse(args)?),
            other => Err(WorkflowError::invalid(format!("unknown tool `{other}`"))),
        }
    }

    fn project_list_tool(&self, a: ListArgs) -> Result<Value> {
        let all = self.host()?.projects()?;
        let start = a.cursor.unwrap_or(0).min(all.len());
        let limit = a.limit.unwrap_or(50).clamp(1, 100);
        let end = (start + limit).min(all.len());
        let projects: Vec<Value> = all[start..end]
            .iter()
            .map(|p| json!({"id": p.id, "title": p.title}))
            .collect();
        Ok(json!({"projects": projects, "nextCursor": (end < all.len()).then_some(end)}))
    }

    /// The folders of every project, and of `project`'s own repositories.
    fn check_new_folder(&self, project: &str, folder: &std::path::Path) -> Result<()> {
        if !folder.is_absolute() {
            return Err(WorkflowError::invalid(
                "Give the folder as an absolute path.",
            ));
        }
        let own = tamma_providers::own_scope::OwnScope {
            repos: self.project_repos(project)?,
        }
        .folders();
        let landing = tamma_core::paths::canonicalize(folder)
            .ok()
            .or_else(|| {
                folder
                    .parent()
                    .and_then(|p| tamma_core::paths::canonicalize(p).ok())
                    .zip(folder.file_name())
                    .map(|(p, n)| p.join(n))
            })
            .unwrap_or_else(|| folder.to_path_buf());
        if own.iter().any(|o| landing.starts_with(o)) {
            return Err(WorkflowError::invalid(
                "A new project goes in its own folder, never inside this project.",
            ));
        }
        Ok(())
    }

    fn project_create_tool(&self, project: &str, a: CreateArgs) -> Result<Value> {
        let title = text("title", &a.title)?;
        if title.chars().count() > 200 || title.contains(['/', '\\']) || title.starts_with('.') {
            return Err(WorkflowError::invalid(
                "`title` must be a plain project name",
            ));
        }
        let host = self.host()?;
        let named = a
            .workspace_root
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let folder = match named {
            Some(root) => PathBuf::from(root),
            None => host.default_folder(&title)?,
        };
        self.check_new_folder(project, &folder)?;
        let git = git()?;
        let mut commit_error = None;
        let creating = named.is_none() || !folder.exists();
        if creating {
            if named.is_some() && a.create_workspace_root_if_missing != Some(true) {
                return Err(WorkflowError::invalid(
                    "That folder does not exist; pass createWorkspaceRootIfMissing to make it.",
                ));
            }
            if folder.exists() {
                return Err(WorkflowError::invalid(
                    "A folder with that name already exists.",
                ));
            }
            std::fs::create_dir_all(&folder).map_err(|e| {
                WorkflowError::invalid(format!("Could not make the folder: {}", e.kind()))
            })?;
            git.cmd(&folder)
                .args(["init", "-q", "-b", "main"])
                .run()
                .map_err(git_err)?;
            std::fs::write(folder.join("README.md"), format!("# {title}\n")).map_err(|e| {
                WorkflowError::invalid(format!("Could not write README: {}", e.kind()))
            })?;
            let commit = git
                .cmd(&folder)
                .args(["add", "README.md"])
                .run()
                .and_then(|_| {
                    git.cmd(&folder)
                        .args(["commit", "-q", "-m", "Start the project"])
                        .run()
                });
            if let Err(e) = commit {
                commit_error = Some(tamma_core::redact::sanitize(&e.to_string(), 300));
            }
        }
        let p = host.register(&folder)?;
        self.tx(|tx| {
            ev(
                "ORC.PROJECT.CREATED",
                json!({"projectId": project, "newProjectId": p.id, "made": creating}),
            )
            .tag("projectId", project)
            .emit(tx)
        })?;
        let mut out = json!({"id": p.id, "title": p.title, "workspaceRoot": p.workspace_root});
        if let Some(e) = commit_error {
            out["commitError"] = json!(e);
        }
        Ok(out)
    }

    fn project_clone_tool(&self, project: &str, a: CloneArgs) -> Result<Value> {
        let url = clone_url(&a)?;
        let dest = PathBuf::from(a.destination_path.trim());
        self.check_new_folder(project, &dest)?;
        if dest.exists()
            && std::fs::read_dir(&dest)
                .map(|mut d| d.next().is_some())
                .unwrap_or(true)
        {
            return Err(WorkflowError::invalid(
                "`destinationPath` must be new or empty.",
            ));
        }
        let parent = dest
            .parent()
            .ok_or_else(|| WorkflowError::invalid("`destinationPath` needs a parent folder"))?;
        std::fs::create_dir_all(parent).map_err(|e| {
            WorkflowError::invalid(format!("Could not make the folder: {}", e.kind()))
        })?;
        git()?
            .cmd(parent)
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(["clone", "--quiet", "--"])
            .arg(&url)
            .arg(&dest)
            .run()
            .map_err(git_err)?;
        let repository = tamma_providers::own_scope::github_slug(&url)
            .map(|slug| json!({"provider": "github", "nameWithOwner": slug}));
        self.tx(|tx| {
            ev("ORC.PROJECT.CLONED", json!({"projectId": project}))
                .tag("projectId", project)
                .emit(tx)
        })?;
        Ok(json!({"cwd": dest, "remoteUrl": url, "repository": repository}))
    }

    /// Records a wake-up for `to_project`'s Tamma and starts it in the background.
    fn deliver(&self, to_project: &str, body: Value, correlation: &str) -> Result<String> {
        let now = self.now();
        let id = self.tx(|tx| {
            record_message(
                tx,
                &OrcMessage {
                    channel: "trigger",
                    direction: "inbound",
                    project_id: to_project,
                    kind: "handoff",
                    body: body.clone(),
                    correlation_id: Some(correlation),
                    causation_id: None,
                },
                &now,
            )
        })?;
        if self.unprompted_work_allowed()? {
            self.dispatch_wake(to_project, &id);
        }
        Ok(id)
    }

    fn thread_launch_tool(&self, project: &str, a: LaunchArgs) -> Result<Value> {
        stable_id("projectId", &a.project_id)?;
        if a.project_id == project {
            return Err(WorkflowError::invalid(
                "This is your own project: do the work here instead.",
            ));
        }
        let title = text("title", &a.title)?;
        let message = text("message", &a.message)?;
        let from_issue = short("fromIssue", a.from_issue.as_deref())?;
        if let Some(cid) = &a.client_request_id {
            stable_id("clientRequestId", cid)?;
            let previous = self.read(|c| {
                Ok(c.query_row(
                    "SELECT thread_id, blocked_by_project_id FROM issue_links
                     WHERE project_id = ?1 AND client_request_id = ?2",
                    params![project, cid],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()?)
            })?;
            if let Some((thread_id, to)) = previous {
                return Ok(
                    json!({"threadId": thread_id, "projectId": to, "runId": Value::Null,
                                 "status": "queued", "replayed": true}),
                );
            }
        }
        let workspace = match a.workspace_strategy {
            None => Workspace::Worktree {
                base_ref: "origin/main".into(),
            },
            Some(s) => match s.kind.as_str() {
                "root" => Workspace::Root,
                "worktree" => {
                    let base = s
                        .base_ref
                        .as_deref()
                        .map(str::trim)
                        .filter(|b| !b.is_empty())
                        .unwrap_or("origin/main");
                    if base.starts_with('-') || base.chars().any(|c| c.is_whitespace()) {
                        return Err(WorkflowError::invalid("`baseRef` is not a git ref"));
                    }
                    let _ = (s.branch, s.start_from_origin);
                    Workspace::Worktree {
                        base_ref: base.to_owned(),
                    }
                }
                _ => {
                    return Err(WorkflowError::invalid(
                        "`workspaceStrategy.type` must be worktree or root",
                    ))
                }
            },
        };
        let host = self.host()?;
        let projects = host.projects()?;
        let target = projects
            .iter()
            .find(|p| p.id == a.project_id)
            .ok_or_else(|| WorkflowError::not_found("No project with that id on this computer."))?;
        let own_title = projects
            .iter()
            .find(|p| p.id == project)
            .map_or_else(|| project.to_owned(), |p| p.title.clone());
        let from_thread = host.project_thread(project)?;
        let thread = host.create_thread(&target.id, &title, &message, &workspace)?;
        let back = from_thread.as_deref().unwrap_or("(this project's chat)");
        let brief = format!(
            "{message}\n\n---\nThis work is thread {} in your project, opened by Tamma in project {own_title}{}. \
             It is yours now: do it under your own rules. When it is finished, or if you need the person or cannot do it, \
             report back with thread_send to thread {back} with a result: outcome (done, needs-you or failed), and the issue and pull request if there are any.",
            thread.thread_id,
            from_issue
                .as_deref()
                .map(|i| format!(" for its issue {i}"))
                .unwrap_or_default(),
        );
        let now = self.now();
        self.tx(|tx| {
            tx.execute(
                "INSERT INTO issue_links (thread_id, project_id, issue_ref, from_thread_id,
                    blocked_by_project_id, blocked_by_issue_ref, pr, state, client_request_id,
                    created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, NULL, NULL, 'open', ?6, ?7, ?7)",
                params![
                    thread.thread_id,
                    project,
                    from_issue,
                    from_thread,
                    target.id,
                    a.client_request_id,
                    now
                ],
            )?;
            ev(
                "ORC.HANDOFF.OPENED",
                no_nulls(json!({"projectId": project, "toProjectId": target.id,
                                "threadId": thread.thread_id, "fromIssue": from_issue})),
            )
            .tag("projectId", project)
            .emit(tx)
        })?;
        let run_id = self.deliver(
            &target.id,
            json!({"text": brief, "thread_id": thread.thread_id, "from_project_id": project,
                   "from_title": own_title}),
            &thread.thread_id,
        )?;
        Ok(
            json!({"threadId": thread.thread_id, "projectId": target.id, "runId": run_id,
                  "status": "queued"}),
        )
    }

    fn thread_send_tool(&self, project: &str, a: SendArgs) -> Result<Value> {
        stable_id("threadId", &a.thread_id)?;
        let message = text("message", &a.message)?;
        match a.mode.as_deref() {
            None | Some("auto" | "queue") => {}
            Some("steer" | "restart") => {
                return Err(WorkflowError::invalid(
                    "Another project's thread takes messages in order: use mode auto or queue.",
                ))
            }
            Some(_) => return Err(WorkflowError::invalid("`mode` must be auto or queue")),
        }
        if let Some(cid) = &a.client_request_id {
            stable_id("clientRequestId", cid)?;
        }
        let host = self.host()?;
        let target = host
            .thread(&a.thread_id)?
            .ok_or_else(|| WorkflowError::not_found("No thread with that id on this computer."))?;
        if target.project_id == project {
            return Err(WorkflowError::invalid(
                "That thread is in your own project: answer it here instead.",
            ));
        }
        let own_title = self.project_title(project)?;
        let result = a.result.unwrap_or_default();
        let state = result.outcome.as_deref().map(outcome_state).transpose()?;
        let issue = short("result.issue", result.issue.as_deref())?;
        let pr = short("result.pr", result.pr.as_deref())?;
        let head = short("result.head", result.head.as_deref())?;
        let checks = short("result.checks", result.checks.as_deref())?;
        // The hand-off this answers: opened by the target project, worked on here.
        let link = self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {LINK_COLS} FROM issue_links
                 WHERE project_id = ?1 AND blocked_by_project_id = ?2
                   AND (from_thread_id = ?3 OR from_thread_id IS NULL)
                 ORDER BY (state = 'open') DESC, created_at"
            ))?;
            let links = stmt
                .query_map(params![target.project_id, project, a.thread_id], link_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(links
                .iter()
                .find(|l| l.state == "open" && issue.is_some() && l.blocked_by_issue_ref == issue)
                .or_else(|| links.iter().find(|l| l.state == "open"))
                .cloned())
        })?;
        let mut line = String::new();
        if let Some(outcome) = &result.outcome {
            line = format!("Result: {outcome}");
            for (k, v) in [
                ("issue", &issue),
                ("PR", &pr),
                ("head", &head),
                ("checks", &checks),
            ] {
                if let Some(v) = v {
                    line.push_str(&format!(", {k} {v}"));
                }
            }
            if let Some(m) = result.merged {
                line.push_str(if m { ", merged yes" } else { ", merged no" });
            }
            line.push('\n');
        }
        let now = self.now();
        if let Some(l) = &link {
            self.tx(|tx| {
                tx.execute(
                    "UPDATE issue_links SET blocked_by_issue_ref = COALESCE(?2, blocked_by_issue_ref),
                        pr = COALESCE(?3, pr), state = COALESCE(?4, state), updated_at = ?5
                     WHERE thread_id = ?1",
                    params![l.thread_id, issue, pr, state, now],
                )?;
                ev(
                    "ORC.HANDOFF.REPORTED",
                    no_nulls(json!({"projectId": l.project_id, "fromProjectId": project,
                                    "threadId": l.thread_id, "outcome": result.outcome,
                                    "issue": issue, "pr": pr,
                                    "unblockedIssue": (state == Some("done")).then_some(&l.issue_ref)})),
                )
                .tag("projectId", &l.project_id)
                .emit(tx)
            })?;
        }
        let waiting = link
            .as_ref()
            .and_then(|l| l.issue_ref.as_deref())
            .map(|i| match state {
                Some("done") => format!("\nYour issue {i} no longer waits on this: continue it."),
                Some(_) => {
                    format!("\nYour issue {i} still waits on this. Tell the person what is needed.")
                }
                None => String::new(),
            })
            .unwrap_or_default();
        let body = format!("{line}{message}{waiting}");
        let run_id = self.deliver(
            &target.project_id,
            json!({"text": body, "thread_id": a.thread_id, "from_project_id": project,
                   "from_title": own_title, "outcome": result.outcome}),
            a.client_request_id.as_deref().unwrap_or(&a.thread_id),
        )?;
        Ok(
            json!({"threadId": a.thread_id, "messageId": run_id, "runId": run_id,
                  "status": "queued", "delivery": "queued"}),
        )
    }

    fn thread_read_tool(&self, a: ReadArgs) -> Result<Value> {
        stable_id("threadId", &a.thread_id)?;
        let thread = self
            .host()?
            .thread(&a.thread_id)?
            .ok_or_else(|| WorkflowError::not_found("No thread with that id on this computer."))?;
        let limit = a.limit.unwrap_or(20).clamp(1, 100);
        let (items, link) = self.read(|c| {
            // Messages delivered for this thread, and the replies they started.
            let mut stmt = c.prepare(
                "SELECT m.message_id, m.direction, m.kind, m.body, m.created_at FROM orc_messages m
                 WHERE m.project_id = ?1 AND (
                     (m.channel = 'trigger' AND json_extract(m.body, '$.thread_id') = ?2)
                  OR (m.channel = 'chat' AND m.kind = 'orc' AND m.causation_id IN (
                        SELECT message_id FROM orc_messages WHERE channel = 'trigger'
                         AND project_id = ?1 AND json_extract(body, '$.thread_id') = ?2)))
                 ORDER BY m.seq DESC LIMIT ?3",
            )?;
            let mut items = stmt
                .query_map(params![thread.project_id, a.thread_id, limit + 1], |r| {
                    let body: String = r.get(3)?;
                    let body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                    Ok(json!({
                        "messageId": r.get::<_, String>(0)?,
                        "role": if r.get::<_, String>(2)? == "orc" { "assistant" } else { "user" },
                        "text": body["text"],
                        "createdAt": r.get::<_, String>(4)?,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let more = items.len() > limit;
            items.truncate(limit);
            Ok(((items, more), load_link(c, &a.thread_id)?))
        })?;
        let (items, has_more) = items;
        let mut out = json!({
            "thread": {"threadId": thread.thread_id, "projectId": thread.project_id,
                       "title": thread.title, "status": thread.work_state},
            "items": items,
            "hasMore": has_more,
        });
        if let Some(l) = link {
            out["handoff"] = json!({"status": link_status(&l.state), "issue": l.blocked_by_issue_ref,
                                    "pr": l.pr, "fromProjectId": l.project_id,
                                    "fromIssue": l.issue_ref, "fromThreadId": l.from_thread_id,
                                    "toProjectId": l.blocked_by_project_id});
        }
        Ok(out)
    }

    fn thread_wait_tool(&self, a: WaitArgs) -> Result<Value> {
        stable_id("threadId", &a.thread_id)?;
        let timeout = a.timeout_ms.unwrap_or(0).min(MAX_WAIT_MS);
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout);
        loop {
            let link = self
                .read(|c| load_link(c, &a.thread_id))?
                .ok_or_else(|| WorkflowError::not_found("No hand-off with that thread id."))?;
            let status = link_status(&link.state);
            if status != "running" || std::time::Instant::now() >= deadline {
                let timed_out = status == "running" && timeout > 0;
                let mut out = json!({"threadId": a.thread_id, "runId": Value::Null,
                                     "status": status, "timedOut": timed_out});
                if status != "running" {
                    out["result"] = json!({"outcome": match status { "completed" => "done", s => s },
                                           "issue": link.blocked_by_issue_ref, "pr": link.pr});
                } else if timed_out {
                    out["next"] = json!("End your turn: its result arrives as a message.");
                }
                return Ok(out);
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    }
}
