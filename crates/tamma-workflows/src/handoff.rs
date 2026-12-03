//! Cross-project hand-off: a project's Tamma works only on its own project, and hands work
//! for another project to that project's own Tamma.
//!
//! The tools mirror the T3 Code orchestration tools: `project_list`, `project_create`,
//! `project_clone`, `thread_launch`, `thread_send`, `thread_read` and `thread_wait`.
//!
//! * `thread_launch` opens a new top-level thread in the other project (with its own worktree,
//!   from `origin/main` unless told otherwise) and wakes that project's Tamma with the brief.
//!   The other project owns the work from there, under its own scope, rules and audit.
//! * `thread_send` sends a follow-up. The project the work was handed to reports back by
//!   sending to the hand-off thread itself: only that thread's result (`done`, `needs-you` or
//!   `failed`) settles the hand-off, and `done` unblocks the issue that waited on it.
//! * An issue that waits on a hand-off is `blocked` (`issue_links`), so it is never picked
//!   up as ready work meanwhile.
//!
//! Events carry only project, thread, issue and pull request ids and outcomes: never brief
//! or message text, paths or file names.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::docs::parse;
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::orc::{record_message, OrcMessage};
use crate::service::{stable_id, Workflows};
use tamma_providers::own_scope::{resolved, OwnScope};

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
    /// Makes registered project `project_id`'s folder (`folder`) a Git repository: `git init`
    /// only, refused inside a repository or where a `.git` already is. Only when the person
    /// asked for one (`git.init`). `Ok(false)`: the folder already is a Git repository (left
    /// as it is).
    fn init_git(&self, project_id: &str, folder: &std::path::Path) -> Result<bool> {
        use tamma_git::init::InitError;
        let _ = project_id;
        let git = tamma_git::Git::system()
            .map_err(|_| WorkflowError::invalid(InitError::GitUnavailable.to_string()))?;
        match tamma_git::init::init_repository(&git, folder) {
            Ok(()) => Ok(true),
            Err(InitError::AlreadyGit) => Ok(false),
            Err(e) => Err(WorkflowError::invalid(e.to_string())),
        }
    }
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

/// An issue or pull request as a short reference: `owner/repo#N`, `#N` or `KEY-N`, or a
/// GitHub issue or pull request URL turned into `owner/repo#N`. Anything else (another URL,
/// a path, free text) is refused, so it is never stored or sent in an event.
fn short_ref(field: &str, v: Option<&str>) -> Result<Option<String>> {
    let Some(raw) = v.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    canonical_ref(raw).map(Some).ok_or_else(|| {
        WorkflowError::invalid(format!(
            "`{field}` must be owner/repo#N, #N, KEY-N or a GitHub issue or pull request link"
        ))
    })
}

fn canonical_ref(raw: &str) -> Option<String> {
    let name = |s: &str| {
        !s.is_empty()
            && s.len() <= 100
            && !s.starts_with(['.', '-'])
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    let number = |s: &str| {
        !s.is_empty()
            && s.len() <= 12
            && s.chars().all(|c| c.is_ascii_digit())
            && !s.starts_with('0')
    };
    let lower = raw.to_ascii_lowercase();
    if let Some(rest) = lower
        .strip_prefix("https://github.com/")
        .or_else(|| lower.strip_prefix("https://www.github.com/"))
    {
        let start = raw.len() - rest.len();
        let path = raw[start..].split(['?', '#']).next().unwrap_or("");
        let parts: Vec<&str> = path.trim_end_matches('/').split('/').collect();
        return match parts.as_slice() {
            [owner, repo, "issues" | "pull", n, ..] if name(owner) && name(repo) && number(n) => {
                Some(format!("{owner}/{repo}#{n}"))
            }
            _ => None,
        };
    }
    if let Some(n) = raw.strip_prefix('#') {
        return number(n).then(|| raw.to_owned());
    }
    if let Some((repo, n)) = raw.split_once('#') {
        let (owner, name_part) = repo.split_once('/')?;
        return (name(owner) && name(name_part) && number(n)).then(|| raw.to_owned());
    }
    let (key, n) = raw.split_once('-')?;
    let key_ok = key.len() <= 10
        && key.starts_with(|c: char| c.is_ascii_uppercase())
        && key
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
    (key_ok && number(n)).then(|| raw.to_owned())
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
    /// Make the folder a Git repository (`git init` only). Only when the person asked for one.
    #[serde(default)]
    git: bool,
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

/// Drops absent fields: an event payload never carries a null.
fn no_nulls(mut v: Value) -> Value {
    if let Some(o) = v.as_object_mut() {
        o.retain(|_, x| !x.is_null());
    }
    v
}

const BAD_ADDRESS: &str =
    "Give an https:// or ssh:// repository address, or git@host:owner/name, with no sign-in details.";

/// An address git may clone from: `https://host/path` with no user, `ssh://[git@]host/path`,
/// or `git@host:path`. No query, fragment, password, `ext::` or `git+` transport.
fn allowed_remote(url: &str) -> bool {
    fn check(url: &str) -> Option<()> {
        let bad = url.len() > 2048
            || url.starts_with('-')
            || url.chars().any(|c| c.is_control() || c.is_whitespace())
            || url.contains(['?', '#', '\\'])
            || url.to_ascii_lowercase().contains("ext::")
            || url.to_ascii_lowercase().starts_with("git+");
        if bad {
            return None;
        }
        let lower = url.to_ascii_lowercase();
        let (host, path) = if let Some(rest) = lower.strip_prefix("https://") {
            let (authority, path) = rest.split_once('/')?;
            if authority.contains('@') {
                return None;
            }
            (authority, path)
        } else if let Some(rest) = lower.strip_prefix("ssh://") {
            let (authority, path) = rest.split_once('/')?;
            let host = match authority.split_once('@') {
                None => authority,
                Some(("git", host)) => host,
                Some(_) => return None,
            };
            (host, path)
        } else {
            lower.strip_prefix("git@")?.split_once(':')?
        };
        let host_ok = !host.is_empty()
            && !host.starts_with(['-', ':'])
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'));
        let path_ok = !path.is_empty()
            && !path
                .split('/')
                .any(|seg| seg == ".." || seg.starts_with('-'));
        (host_ok && path_ok).then_some(())
    }
    check(url).is_some()
}

fn clone_url(args: &CloneArgs) -> Result<String> {
    if let Some(url) = args
        .remote_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !allowed_remote(url) {
            return Err(WorkflowError::invalid(BAD_ADDRESS));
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
    tamma_git::Git::system().map_err(|_| WorkflowError::invalid("Git is not available here."))
}

/// A fixed message: git's own output can name folders, and tool failures reach events.
fn fixed(message: &'static str) -> impl FnOnce(WorkflowError) -> WorkflowError {
    move |_| WorkflowError::invalid(message)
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

    /// `raw` as a full reference of this project's issue (`#12` → `acme/app#12`).
    fn own_issue(&self, project: &str, raw: &str) -> Result<String> {
        let folder = match self.known_project_folder(project)? {
            Some(folder) => Some(folder),
            None => self.project_repos(project)?.into_iter().next(),
        };
        let ctx = crate::issues::IssueContext {
            project_id: project.to_owned(),
            repo_path: folder.clone(),
            tracked_repos: Vec::new(),
        };
        let mut issue = self
            .issue_sources()
            .parse(&ctx, raw)
            .map_err(|_| WorkflowError::invalid("`fromIssue` is not an issue reference"))?;
        if issue.tracker == crate::issues::Tracker::Github && issue.repo.is_none() {
            issue.repo = OwnScope {
                repos: folder.into_iter().collect(),
            }
            .github_slugs()
            .into_iter()
            .next();
        }
        Ok(issue.display())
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

    /// Where a new project may go: never inside, or around, any project's repositories and
    /// worktrees, or Tamma's own data. Returns where the folder really lands.
    fn check_new_folder(&self, folder: &Path) -> Result<PathBuf> {
        if !folder.is_absolute() {
            return Err(WorkflowError::invalid(
                "Give the folder as an absolute path.",
            ));
        }
        let landing = resolved(folder);
        let mut taken = Vec::new();
        for p in self.host()?.projects()? {
            let mut repos = self.project_repos(&p.id).unwrap_or_default();
            repos.push(p.workspace_root.clone());
            taken.extend(OwnScope { repos }.folders());
            taken.push(resolved(&p.workspace_root));
        }
        taken.extend(tamma_decide::env_floor::state_root().map(|r| resolved(&r)));
        taken.push(resolved(&self.cfg.dir));
        if taken
            .iter()
            .any(|t| landing.starts_with(t) || t.starts_with(&landing))
        {
            return Err(WorkflowError::invalid(
                "A new project needs its own folder, outside every project and Tamma's own data.",
            ));
        }
        Ok(landing)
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
        let folder = self.check_new_folder(&folder)?;
        // A plain, empty folder: Tamma never makes a Git repository on its own. It is added
        // like any folder without Git, and made a repository below only with `git`.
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
        }
        let p = host
            .register(&folder)
            .map_err(fixed("Could not add that folder as a project."))?;
        // A Git repository only when the person asked for one (`git`, gated on `git.init`).
        // The project is added either way; a refused `git init` is reported, not undone.
        // A folder that already is a Git repository is what was asked for: said plainly.
        let (git, git_error, git_note) =
            match a.git.then(|| host.init_git(&p.id, &p.workspace_root)) {
                None => (false, None, None),
                Some(Ok(true)) => (true, None, None),
                Some(Ok(false)) => (
                    true,
                    None,
                    Some("This folder was already a Git repository, so Tamma left it as it was."),
                ),
                Some(Err(e)) => (false, Some(e.message), None),
            };
        self.tx(|tx| {
            ev(
                "ORC.PROJECT.CREATED",
                json!({"projectId": project, "newProjectId": p.id, "made": creating, "git": git}),
            )
            .tag("projectId", project)
            .emit(tx)
        })?;
        let mut out =
            json!({"id": p.id, "title": p.title, "workspaceRoot": p.workspace_root, "git": git});
        if let Some(e) = git_error {
            out["gitError"] = json!(e);
        }
        if let Some(note) = git_note {
            out["gitNote"] = json!(note);
        }
        Ok(out)
    }

    fn project_clone_tool(&self, project: &str, a: CloneArgs) -> Result<Value> {
        let url = clone_url(&a)?;
        let dest = self.check_new_folder(Path::new(a.destination_path.trim()))?;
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
            .map_err(|_| {
                WorkflowError::invalid(
                    "Could not clone that repository. Check the address, and that git can sign in to it.",
                )
            })?;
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
        let from_issue = short("fromIssue", a.from_issue.as_deref())?
            .map(|raw| self.own_issue(project, &raw))
            .transpose()?;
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
        let thread = host
            .create_thread(&target.id, &title, &message, &workspace)
            .map_err(fixed("Could not open a thread in that project."))?;
        let brief = format!(
            "{message}\n\n---\nThis work is thread {0} in your project, opened by Tamma in project {own_title}{1}. \
             It is yours now: do it under your own rules. When it is finished, or if you need the person or cannot do it, \
             report back with thread_send to thread {0} (this thread) with a result: outcome (done, needs-you or failed), \
             and the issue and pull request if there are any.",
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
        let link = self.read(|c| load_link(c, &a.thread_id))?;
        // A hand-off thread reports back only from the project it was handed to, and its
        // result goes to the project that opened it. Anything else is a plain message.
        let reporting = link
            .as_ref()
            .filter(|l| l.blocked_by_project_id == project && target.project_id == project);
        let to_project = match reporting {
            Some(l) => l.project_id.clone(),
            None if target.project_id == project => {
                return Err(WorkflowError::invalid(
                    "That thread is in your own project: answer it here instead.",
                ))
            }
            None => target.project_id.clone(),
        };
        if a.result.is_some() && reporting.is_none() {
            return Err(WorkflowError::invalid(
                "A result is sent only for a hand-off thread of your project: thread_send to that thread's id.",
            ));
        }
        if reporting.is_some_and(|l| l.state == "done") && a.result.is_some() {
            return Err(WorkflowError::invalid("This hand-off is already done."));
        }
        let own_title = self.project_title(project)?;
        let has_result = a.result.is_some();
        let result = a.result.unwrap_or_default();
        if has_result && result.outcome.is_none() {
            return Err(WorkflowError::invalid(
                "`result.outcome` must be done, needs-you or failed",
            ));
        }
        let state = result.outcome.as_deref().map(outcome_state).transpose()?;
        let issue = short_ref("result.issue", result.issue.as_deref())?;
        let pr = short_ref("result.pr", result.pr.as_deref())?;
        let head = short("result.head", result.head.as_deref())?;
        let checks = short("result.checks", result.checks.as_deref())?;
        let link = reporting.cloned();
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
        if let (Some(l), Some(state)) = (&link, state) {
            self.tx(|tx| {
                tx.execute(
                    "UPDATE issue_links SET blocked_by_issue_ref = COALESCE(?2, blocked_by_issue_ref),
                        pr = COALESCE(?3, pr), state = ?4, updated_at = ?5
                     WHERE thread_id = ?1",
                    params![l.thread_id, issue, pr, state, now],
                )?;
                ev(
                    "ORC.HANDOFF.REPORTED",
                    no_nulls(json!({"projectId": l.project_id, "fromProjectId": project,
                                    "threadId": l.thread_id, "outcome": result.outcome,
                                    "issue": issue, "pr": pr,
                                    "unblockedIssue": (state == "done").then_some(&l.issue_ref)})),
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
            &to_project,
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
                 WHERE (m.channel = 'trigger' AND json_extract(m.body, '$.thread_id') = ?1)
                  OR (m.channel = 'chat' AND m.kind = 'orc' AND m.causation_id IN (
                        SELECT message_id FROM orc_messages WHERE channel = 'trigger'
                         AND json_extract(body, '$.thread_id') = ?1))
                 ORDER BY m.seq DESC LIMIT ?2",
            )?;
            let mut items = stmt
                .query_map(params![a.thread_id, limit + 1], |r| {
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

#[cfg(test)]
mod tests {
    use super::{allowed_remote, canonical_ref};

    #[test]
    fn results_carry_only_short_references() {
        for (raw, want) in [
            ("acme/api#4", "acme/api#4"),
            ("#12", "#12"),
            ("ENG-12", "ENG-12"),
            ("https://github.com/acme/api/pull/4", "acme/api#4"),
            (
                "https://github.com/acme/api/issues/3#issuecomment-1",
                "acme/api#3",
            ),
        ] {
            assert_eq!(canonical_ref(raw).as_deref(), Some(want), "{raw}");
        }
        for raw in [
            "https://linear.app/acme/issue/ENG-12/fix-login",
            "https://gitlab.com/acme/api/-/merge_requests/4",
            "https://github.com/acme/api/blob/main/src/lib.rs",
            "/home/someone/notes.md",
            "the PR I opened",
            "acme/api#x",
            "eng-12",
            "../acme/api#4",
        ] {
            assert_eq!(canonical_ref(raw), None, "{raw}");
        }
    }

    #[test]
    fn only_plain_network_addresses_are_cloned() {
        for ok in [
            "https://github.com/acme/app.git",
            "https://git.example.com:8443/team/app",
            "ssh://github.com/acme/app.git",
            "ssh://git@github.com:22/acme/app.git",
            "git@github.com:acme/app.git",
        ] {
            assert!(allowed_remote(ok), "{ok}");
        }
        for bad in [
            "https://user@github.com/acme/app.git",
            "https://user:secret@github.com/acme/app.git",
            "ssh://deploy@github.com/acme/app.git",
            "ext::ssh -o ProxyCommand=x host",
            "git+ssh://github.com/acme/app.git",
            "https://github.com/acme/app.git?x=1",
            "https://github.com/acme/app.git#frag",
            "https://github.com/acme/../app.git",
            "https://github.com/-upload-pack=x",
            "http://github.com/acme/app.git",
            "file:///srv/app",
            "/srv/app",
            "--upload-pack=x",
            "ssh://-oProxyCommand=x/acme/app",
            "https://:443/acme/app",
            "git@-host:acme/app",
            "",
        ] {
            assert!(!allowed_remote(bad), "{bad}");
        }
    }
}
