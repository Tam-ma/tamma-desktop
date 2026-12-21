//! Git and worktree single-read / safe-action orchestrator tools:
//! `git.status`, `git.diff`, `git.log`, `git.history`, `git.stash`,
//! `worktree.list`, `worktree.remove`, `checkpoint.restore`, `stack.restack`.

use std::path::Path;

use serde::Deserialize;
use serde_json::{json, Value};
use tamma_core::process::Cmd;
use tamma_core::ErrorCode;

use super::schema::{
    bool_prop, coded_error, cursor_prop, enum_prop, int_prop, limit_prop, object_schema,
    refused_response, resolve_safe_relative_path, str_array_prop, str_prop, PageRequest,
    RefusalCode, MAX_PAGE_LIMIT,
};
use crate::error::Result;
use crate::service::Workflows;

// ---------------------------------------------------------------------------
// Argument structs (closed: deny_unknown_fields)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitStatusArgs {
    #[serde(default)]
    pub repo: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitDiffArgs {
    #[serde(default)]
    pub base: Option<String>,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub staged: Option<bool>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLogArgs {
    #[serde(default)]
    pub rev: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHistoryArgs {
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub since: Option<String>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitStashArgs {
    pub action: String,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub stash_ref: Option<String>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorktreeListArgs {
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorktreeRemoveArgs {
    #[serde(default)]
    pub worktree_id: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub force: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckpointRestoreArgs {
    pub checkpoint_id: String,
    pub expected_generation: u64,
    #[serde(default)]
    pub require_provider_rollback: Option<bool>,
    #[serde(default)]
    pub provider_rollback_supported: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StackRestackArgs {
    pub base_ref: String,
    pub branches: Vec<String>,
    #[serde(default)]
    pub dry_run: Option<bool>,
}

// ---------------------------------------------------------------------------
// JSON Schemas
// ---------------------------------------------------------------------------

pub fn git_status_schema() -> Value {
    object_schema(
        &[(
            "repo",
            str_prop("Optional project-relative repository subdirectory."),
        )],
        &[],
    )
}

pub fn git_diff_schema() -> Value {
    object_schema(
        &[
            (
                "base",
                str_prop("Optional base Git ref (e.g. HEAD~1 or origin/main)."),
            ),
            ("target", str_prop("Optional target Git ref.")),
            ("path", str_prop("Optional project-relative path filter.")),
            (
                "staged",
                bool_prop("Inspect staged index changes when true."),
            ),
            cursor_prop(),
            limit_prop(MAX_PAGE_LIMIT as i64),
        ],
        &[],
    )
}

pub fn git_log_schema() -> Value {
    object_schema(
        &[
            (
                "rev",
                str_prop("Optional Git revision or range (default: HEAD)."),
            ),
            ("path", str_prop("Optional project-relative path filter.")),
            ("author", str_prop("Optional commit author filter.")),
            cursor_prop(),
            limit_prop(MAX_PAGE_LIMIT as i64),
        ],
        &[],
    )
}

pub fn git_history_schema() -> Value {
    object_schema(
        &[
            (
                "path",
                str_prop("Optional project-relative file or directory path."),
            ),
            (
                "query",
                str_prop("Optional commit message substring search."),
            ),
            (
                "since",
                str_prop("Optional ISO-8601 / git `--since` lower bound."),
            ),
            cursor_prop(),
            limit_prop(MAX_PAGE_LIMIT as i64),
        ],
        &[],
    )
}

pub fn git_stash_schema() -> Value {
    object_schema(
        &[
            (
                "action",
                enum_prop(
                    &["list", "push", "pop", "drop"],
                    "Stash operation to perform.",
                ),
            ),
            (
                "message",
                str_prop("Optional message when pushing a stash."),
            ),
            (
                "stash_ref",
                str_prop("Optional stash reference (`stash@{N}`) for pop or drop."),
            ),
            cursor_prop(),
            limit_prop(MAX_PAGE_LIMIT as i64),
        ],
        &["action"],
    )
}

pub fn worktree_list_schema() -> Value {
    object_schema(&[cursor_prop(), limit_prop(MAX_PAGE_LIMIT as i64)], &[])
}

pub fn worktree_remove_schema() -> Value {
    object_schema(
        &[
            ("worktree_id", str_prop("Managed worktree id to remove.")),
            (
                "path",
                str_prop("Project-relative worktree path to remove."),
            ),
            (
                "force",
                bool_prop("Force removal even when dirty (default: false)."),
            ),
        ],
        &[],
    )
}

pub fn checkpoint_restore_schema() -> Value {
    object_schema(
        &[
            (
                "checkpoint_id",
                str_prop("Sealed turn checkpoint identifier to restore."),
            ),
            (
                "expected_generation",
                int_prop(0, i64::MAX, "Observed worktree registry generation fence."),
            ),
            (
                "require_provider_rollback",
                bool_prop("Require native provider conversation rollback."),
            ),
            (
                "provider_rollback_supported",
                bool_prop("Whether the active provider supports native rollback."),
            ),
        ],
        &["checkpoint_id", "expected_generation"],
    )
}

pub fn stack_restack_schema() -> Value {
    object_schema(
        &[
            (
                "base_ref",
                str_prop("Base branch or ref to restack onto (e.g. main)."),
            ),
            (
                "branches",
                str_array_prop("Ordered list of local branch names to restack (1-20)."),
            ),
            (
                "dry_run",
                bool_prop("Compute rebase plan without mutating refs when true (default: false)."),
            ),
        ],
        &["base_ref", "branches"],
    )
}

// ---------------------------------------------------------------------------
// Validation helpers
// ---------------------------------------------------------------------------

fn validate_git_ref(field: &str, raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.len() > 200
        || trimmed.contains("..") && !trimmed.contains("...") && field == "branch"
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            format!("invalid git ref for `{field}`"),
        ));
    }
    Ok(trimmed.to_owned())
}

pub fn validate_git_stash(args: GitStashArgs) -> Result<(GitStashArgs, PageRequest)> {
    if !matches!(args.action.trim(), "list" | "push" | "pop" | "drop") {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            "`action` must be list, push, pop, or drop",
        ));
    }
    if let Some(sr) = args
        .stash_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let valid = sr
            .strip_prefix("stash@{")
            .and_then(|rest| rest.strip_suffix('}'))
            .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
        if !valid {
            return Err(coded_error(
                RefusalCode::InvalidArguments,
                ErrorCode::InvalidParams,
                "`stash_ref` must have the form `stash@{N}`",
            ));
        }
    }
    let page = PageRequest::parse(args.cursor.as_deref(), args.limit, MAX_PAGE_LIMIT)?;
    Ok((args, page))
}

pub fn validate_worktree_remove(args: WorktreeRemoveArgs) -> Result<WorktreeRemoveArgs> {
    if args
        .worktree_id
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .is_empty()
        && args.path.as_deref().map(str::trim).unwrap_or("").is_empty()
    {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            "provide either `worktree_id` or `path`",
        ));
    }
    Ok(args)
}

pub fn validate_stack_restack(args: StackRestackArgs) -> Result<StackRestackArgs> {
    let _ = validate_git_ref("base_ref", &args.base_ref)?;
    if args.branches.is_empty() || args.branches.len() > 20 {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            "`branches` must list 1-20 local branch names",
        ));
    }
    for b in &args.branches {
        let _ = validate_git_ref("branch", b)?;
    }
    Ok(args)
}

fn run_git(
    repo: &Path,
    action_id: &'static str,
    args: &[&str],
) -> std::result::Result<String, (RefusalCode, String)> {
    let out = Cmd::new("git")
        .act_as(action_id)
        .current_dir(repo)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(args)
        .output()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                (
                    RefusalCode::BinaryMissing,
                    "git binary not found on PATH".into(),
                )
            } else {
                (RefusalCode::IoError, format!("failed to run git: {e}"))
            }
        })?;
    if !out.status.success() {
        let stderr = tamma_core::redact::sanitize(&String::from_utf8_lossy(&out.stderr), 1_000);
        return Err((
            RefusalCode::CommandFailed,
            format!(
                "git failed (exit {}): {}",
                out.status.code().unwrap_or(-1),
                stderr.trim()
            ),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn require_repo(
    project_root: Option<&Path>,
    sub: Option<&str>,
    tool: &str,
    action_id: &str,
    decision_id: &str,
) -> std::result::Result<std::path::PathBuf, Value> {
    let Some(root) = project_root else {
        return Err(refused_response(
            tool,
            action_id,
            decision_id,
            RefusalCode::NotFound,
            "no project folder is registered for this project",
            None,
        ));
    };
    if let Some(rel) = sub.map(str::trim).filter(|s| !s.is_empty()) {
        resolve_safe_relative_path(root, rel)
            .map_err(|(code, msg)| refused_response(tool, action_id, decision_id, code, msg, None))
    } else {
        Ok(root.to_path_buf())
    }
}

// ---------------------------------------------------------------------------
// Implementations
// ---------------------------------------------------------------------------

pub fn run_git_status(
    project_root: Option<&Path>,
    tool: &str,
    action_id: &str,
    decision_id: &str,
    args: GitStatusArgs,
) -> std::result::Result<Value, Value> {
    let repo = require_repo(
        project_root,
        args.repo.as_deref(),
        tool,
        action_id,
        decision_id,
    )?;
    let stdout = run_git(&repo, "git.read", &["status", "--porcelain=v2", "--branch"])
        .map_err(|(c, m)| refused_response(tool, action_id, decision_id, c, m, None))?;
    let mut branch = String::new();
    let mut ahead: i64 = 0;
    let mut behind: i64 = 0;
    let mut staged = Vec::new();
    let mut unstaged = Vec::new();
    let mut untracked = Vec::new();
    for line in stdout.lines() {
        if let Some(rest) = line.strip_prefix("# branch.head ") {
            branch = rest.trim().to_owned();
        } else if let Some(rest) = line.strip_prefix("# branch.ab ") {
            for part in rest.split_whitespace() {
                if let Some(a) = part.strip_prefix('+') {
                    ahead = a.parse().unwrap_or(0);
                } else if let Some(b) = part.strip_prefix('-') {
                    behind = b.parse().unwrap_or(0);
                }
            }
        } else if let Some(path) = line.strip_prefix("? ") {
            untracked.push(path.to_owned());
        } else if line.starts_with("1 ") || line.starts_with("2 ") {
            let parts: Vec<&str> = line.splitn(9, ' ').collect();
            if parts.len() >= 9 {
                let xy = parts[1].as_bytes();
                let path = parts[8].to_owned();
                if xy.first().is_some_and(|&c| c != b'.') {
                    staged.push(path.clone());
                }
                if xy.get(1).is_some_and(|&c| c != b'.') {
                    unstaged.push(path);
                }
            }
        }
    }
    let clean = staged.is_empty() && unstaged.is_empty() && untracked.is_empty();
    Ok(json!({
        "branch": branch,
        "ahead": ahead,
        "behind": behind,
        "clean": clean,
        "staged": staged,
        "unstaged": unstaged,
        "untracked": untracked,
    }))
}

pub fn run_git_diff(
    project_root: Option<&Path>,
    tool: &str,
    action_id: &str,
    decision_id: &str,
    args: GitDiffArgs,
    page: PageRequest,
) -> std::result::Result<Value, Value> {
    let repo = require_repo(project_root, None, tool, action_id, decision_id)?;
    let mut argv: Vec<String> = vec!["diff".into(), "--numstat".into()];
    if args.staged.unwrap_or(false) {
        argv.push("--cached".into());
    }
    if let Some(base) = args
        .base
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if base.starts_with('-') {
            return Err(refused_response(
                tool,
                action_id,
                decision_id,
                RefusalCode::InvalidArguments,
                "invalid `base` ref",
                None,
            ));
        }
        if let Some(target) = args
            .target
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if target.starts_with('-') {
                return Err(refused_response(
                    tool,
                    action_id,
                    decision_id,
                    RefusalCode::InvalidArguments,
                    "invalid `target` ref",
                    None,
                ));
            }
            argv.push(format!("{base}..{target}"));
        } else {
            argv.push(base.to_owned());
        }
    }
    if let Some(rel) = args
        .path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let _ = resolve_safe_relative_path(&repo, rel)
            .map_err(|(c, m)| refused_response(tool, action_id, decision_id, c, m, None))?;
        argv.push("--".into());
        argv.push(rel.to_owned());
    }
    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    let stdout = run_git(&repo, "git.read", &refs)
        .map_err(|(c, m)| refused_response(tool, action_id, decision_id, c, m, None))?;
    let files: Vec<Value> = stdout
        .lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            let added = parts.next()?;
            let removed = parts.next()?;
            let path = parts.next()?;
            Some(json!({
                "path": path,
                "added": added.parse::<u64>().ok(),
                "removed": removed.parse::<u64>().ok(),
                "binary": added == "-",
            }))
        })
        .collect();
    let total = files.len();
    let (items, next_cursor) = page.paginate(&files);
    Ok(json!({
        "files": items,
        "total": total,
        "limit": page.limit,
        "next_cursor": next_cursor,
    }))
}

pub fn run_git_log(
    project_root: Option<&Path>,
    tool: &str,
    action_id: &str,
    decision_id: &str,
    args: GitLogArgs,
    page: PageRequest,
) -> std::result::Result<Value, Value> {
    let repo = require_repo(project_root, None, tool, action_id, decision_id)?;
    let fetch_count = (page.offset + page.limit + 1).min(500);
    let mut argv: Vec<String> = vec![
        "log".into(),
        format!("-n{fetch_count}"),
        "--format=%H%x1f%h%x1f%an%x1f%aI%x1f%s".into(),
    ];
    if let Some(author) = args
        .author
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        argv.push(format!("--author={author}"));
    }
    if let Some(rev) = args.rev.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if rev.starts_with('-') {
            return Err(refused_response(
                tool,
                action_id,
                decision_id,
                RefusalCode::InvalidArguments,
                "invalid `rev`",
                None,
            ));
        }
        argv.push(rev.to_owned());
    }
    if let Some(rel) = args
        .path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let _ = resolve_safe_relative_path(&repo, rel)
            .map_err(|(c, m)| refused_response(tool, action_id, decision_id, c, m, None))?;
        argv.push("--".into());
        argv.push(rel.to_owned());
    }
    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    let stdout = run_git(&repo, "git.read", &refs)
        .map_err(|(c, m)| refused_response(tool, action_id, decision_id, c, m, None))?;
    let commits = parse_log_lines(&stdout);
    let (items, next_cursor) = page.paginate(&commits);
    Ok(json!({
        "commits": items,
        "limit": page.limit,
        "next_cursor": next_cursor,
    }))
}

pub fn run_git_history(
    project_root: Option<&Path>,
    tool: &str,
    action_id: &str,
    decision_id: &str,
    args: GitHistoryArgs,
    page: PageRequest,
) -> std::result::Result<Value, Value> {
    let repo = require_repo(project_root, None, tool, action_id, decision_id)?;
    let fetch_count = (page.offset + page.limit + 1).min(500);
    let mut argv: Vec<String> = vec![
        "log".into(),
        format!("-n{fetch_count}"),
        "--format=%H%x1f%h%x1f%an%x1f%aI%x1f%s".into(),
    ];
    if let Some(q) = args
        .query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        argv.push("--regexp-ignore-case".into());
        argv.push(format!("--grep={q}"));
    }
    if let Some(since) = args
        .since
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        argv.push(format!("--since={since}"));
    }
    if let Some(rel) = args
        .path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let _ = resolve_safe_relative_path(&repo, rel)
            .map_err(|(c, m)| refused_response(tool, action_id, decision_id, c, m, None))?;
        argv.push("--follow".into());
        argv.push("--".into());
        argv.push(rel.to_owned());
    }
    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    let stdout = run_git(&repo, "git.read", &refs)
        .map_err(|(c, m)| refused_response(tool, action_id, decision_id, c, m, None))?;
    let commits = parse_log_lines(&stdout);
    let (items, next_cursor) = page.paginate(&commits);
    Ok(json!({
        "commits": items,
        "limit": page.limit,
        "next_cursor": next_cursor,
    }))
}

fn parse_log_lines(stdout: &str) -> Vec<Value> {
    stdout
        .lines()
        .filter_map(|line| {
            let parts: Vec<&str> = line.split('\x1f').collect();
            if parts.len() < 5 {
                return None;
            }
            Some(json!({
                "sha": parts[0],
                "short_sha": parts[1],
                "author": parts[2],
                "date": parts[3],
                "subject": tamma_core::redact::sanitize(parts[4], 500),
            }))
        })
        .collect()
}

pub fn run_git_stash(
    project_root: Option<&Path>,
    tool: &str,
    action_id: &str,
    decision_id: &str,
    args: GitStashArgs,
    page: PageRequest,
) -> std::result::Result<Value, Value> {
    let repo = require_repo(project_root, None, tool, action_id, decision_id)?;
    match args.action.trim() {
        "list" => {
            let stdout = run_git(&repo, "git.read", &["stash", "list", "--format=%gd%x1f%gs"])
                .map_err(|(c, m)| refused_response(tool, action_id, decision_id, c, m, None))?;
            let entries: Vec<Value> = stdout
                .lines()
                .filter_map(|line| {
                    let (r, msg) = line.split_once('\x1f')?;
                    Some(json!({"ref": r, "message": msg}))
                })
                .collect();
            let total = entries.len();
            let (items, next_cursor) = page.paginate(&entries);
            Ok(json!({
                "action": "list",
                "stashes": items,
                "total": total,
                "limit": page.limit,
                "next_cursor": next_cursor,
            }))
        }
        "push" => {
            let mut argv = vec!["stash", "push"];
            let msg = args
                .message
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(m) = msg {
                argv.push("-m");
                argv.push(m);
            }
            let stdout = run_git(&repo, "git.stash", &argv)
                .map_err(|(c, m)| refused_response(tool, action_id, decision_id, c, m, None))?;
            Ok(json!({
                "action": "push",
                "output": tamma_core::redact::sanitize(stdout.trim(), 500),
                "next_cursor": Value::Null,
            }))
        }
        op @ ("pop" | "drop") => {
            let mut argv = vec!["stash", op];
            if let Some(sr) = args
                .stash_ref
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                argv.push(sr);
            }
            let stdout = run_git(&repo, "git.stash", &argv)
                .map_err(|(c, m)| refused_response(tool, action_id, decision_id, c, m, None))?;
            Ok(json!({
                "action": op,
                "output": tamma_core::redact::sanitize(stdout.trim(), 500),
                "next_cursor": Value::Null,
            }))
        }
        _ => Err(refused_response(
            tool,
            action_id,
            decision_id,
            RefusalCode::InvalidArguments,
            "unsupported stash action",
            None,
        )),
    }
}

pub fn run_worktree_list(
    project_root: Option<&Path>,
    tool: &str,
    action_id: &str,
    decision_id: &str,
    page: PageRequest,
) -> std::result::Result<Value, Value> {
    let repo = require_repo(project_root, None, tool, action_id, decision_id)?;
    let stdout = run_git(
        &repo,
        "worktree.status",
        &["worktree", "list", "--porcelain"],
    )
    .map_err(|(c, m)| refused_response(tool, action_id, decision_id, c, m, None))?;
    let mut worktrees = Vec::new();
    let mut cur_path: Option<String> = None;
    let mut cur_head: Option<String> = None;
    let mut cur_branch: Option<String> = None;
    for line in stdout.lines().chain(std::iter::once("")) {
        if line.is_empty() {
            if let Some(p) = cur_path.take() {
                worktrees.push(json!({
                    "path": p,
                    "head": cur_head.take(),
                    "branch": cur_branch.take(),
                }));
            }
        } else if let Some(p) = line.strip_prefix("worktree ") {
            cur_path = Some(p.trim().to_owned());
        } else if let Some(h) = line.strip_prefix("HEAD ") {
            cur_head = Some(h.trim().to_owned());
        } else if let Some(b) = line.strip_prefix("branch ") {
            cur_branch = Some(b.trim().to_owned());
        }
    }
    let total = worktrees.len();
    let (items, next_cursor) = page.paginate(&worktrees);
    Ok(json!({
        "worktrees": items,
        "total": total,
        "limit": page.limit,
        "next_cursor": next_cursor,
    }))
}

pub fn run_worktree_remove(
    wf: &Workflows,
    project_root: Option<&Path>,
    tool: &str,
    action_id: &str,
    decision_id: &str,
    args: WorktreeRemoveArgs,
) -> std::result::Result<Value, Value> {
    let force = args.force.unwrap_or(false);
    if let Some(wt_id) = args
        .worktree_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(ws) = wf.config().ports.workspace.as_ref() {
            let outcome = ws
                .remove(
                    wt_id,
                    &tamma_git::RemoveOptions {
                        force,
                        expected_generation: None,
                    },
                )
                .map_err(|e| {
                    refused_response(
                        tool,
                        action_id,
                        decision_id,
                        RefusalCode::Conflict,
                        e.to_string(),
                        None,
                    )
                })?;
            return Ok(json!({
                "worktree_id": wt_id,
                "removed": true,
                "outcome": format!("{outcome:?}"),
            }));
        }
        return Err(refused_response(
            tool,
            action_id,
            decision_id,
            RefusalCode::UpstreamUnavailable,
            "managed workspace service is not attached",
            None,
        ));
    }
    let repo = require_repo(project_root, None, tool, action_id, decision_id)?;
    let rel = args.path.as_deref().unwrap_or("");
    let target = resolve_safe_relative_path(&repo, rel)
        .map_err(|(c, m)| refused_response(tool, action_id, decision_id, c, m, None))?;
    let target_s = target.to_string_lossy().into_owned();
    let mut argv = vec!["worktree", "remove"];
    if force {
        argv.push("--force");
    }
    argv.push(&target_s);
    run_git(&repo, "worktree.remove.clean", &argv)
        .map_err(|(c, m)| refused_response(tool, action_id, decision_id, c, m, None))?;
    Ok(json!({
        "path": rel,
        "removed": true,
    }))
}

pub fn run_checkpoint_restore(
    wf: &Workflows,
    tool: &str,
    action_id: &str,
    decision_id: &str,
    args: CheckpointRestoreArgs,
) -> std::result::Result<Value, Value> {
    let Some(ws) = wf.config().ports.workspace.as_ref() else {
        return Err(refused_response(
            tool,
            action_id,
            decision_id,
            RefusalCode::UpstreamUnavailable,
            "checkpoint workspace service is not attached",
            None,
        ));
    };
    let req = tamma_git::RestoreRequest {
        expected_generation: args.expected_generation,
        require_provider_rollback: args.require_provider_rollback.unwrap_or(false),
        provider_rollback_supported: args.provider_rollback_supported.unwrap_or(false),
    };
    match ws.restore(args.checkpoint_id.trim(), &req) {
        Ok(outcome) => {
            Ok(serde_json::to_value(outcome).unwrap_or_else(|_| json!({"restored": true})))
        }
        Err(e) => Err(refused_response(
            tool,
            action_id,
            decision_id,
            RefusalCode::Conflict,
            e.to_string(),
            Some(json!({"checkpoint_id": args.checkpoint_id})),
        )),
    }
}

pub fn run_stack_restack(
    project_root: Option<&Path>,
    tool: &str,
    action_id: &str,
    decision_id: &str,
    args: StackRestackArgs,
) -> std::result::Result<Value, Value> {
    let repo = require_repo(project_root, None, tool, action_id, decision_id)?;
    let dry_run = args.dry_run.unwrap_or(false);
    let mut plan = Vec::new();
    let mut onto = args.base_ref.trim().to_owned();
    for branch in &args.branches {
        let b = branch.trim();
        plan.push(json!({"branch": b, "onto": onto}));
        onto = b.to_owned();
    }
    if dry_run {
        return Ok(json!({
            "dry_run": true,
            "base_ref": args.base_ref,
            "plan": plan,
        }));
    }
    let status = run_git(&repo, "git.read", &["status", "--porcelain"])
        .map_err(|(c, m)| refused_response(tool, action_id, decision_id, c, m, None))?;
    if !status.trim().is_empty() {
        return Err(refused_response(
            tool,
            action_id,
            decision_id,
            RefusalCode::Conflict,
            "cannot restack with uncommitted working-tree changes",
            None,
        ));
    }
    let mut onto = args.base_ref.trim().to_owned();
    let mut restacked = Vec::new();
    for branch in &args.branches {
        let b = branch.trim();
        run_git(&repo, "git.rebase", &["rebase", &onto, b])
            .map_err(|(c, m)| refused_response(tool, action_id, decision_id, c, m, None))?;
        restacked.push(json!({"branch": b, "onto": onto}));
        onto = b.to_owned();
    }
    Ok(json!({
        "dry_run": false,
        "base_ref": args.base_ref,
        "restacked": restacked,
    }))
}
