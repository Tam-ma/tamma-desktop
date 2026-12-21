//! Forge, CI, and issue search orchestrator tools:
//! `pr.read`, `pr.label`, `pr.comment`, `ci.status`, `ci.logs`, `ci.rerun`,
//! `issue.search`, `issue.find_duplicates`.

use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::{json, Value};
use tamma_core::ErrorCode;

use super::schema::{
    bool_prop, coded_error, cursor_prop, enum_prop, limit_prop, num_prop, object_schema,
    refused_response, str_array_prop, str_prop, PageRequest, RefusalCode, MAX_PAGE_LIMIT,
};
use crate::error::Result;
use crate::issues::{FindKind, FindQuery, IssueContext, WorkItem};
use crate::service::Workflows;
use crate::tools::ToolCaller;

// ---------------------------------------------------------------------------
// Argument structs (closed: deny_unknown_fields)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrReadArgs {
    pub pr: String,
    #[serde(default)]
    pub repo: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrLabelArgs {
    pub pr: String,
    #[serde(default)]
    pub labels_add: Option<Vec<String>>,
    #[serde(default)]
    pub labels_remove: Option<Vec<String>>,
    #[serde(default)]
    pub repo: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrCommentArgs {
    pub pr: String,
    pub body: String,
    #[serde(default)]
    pub repo: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CiStatusArgs {
    #[serde(default)]
    pub ref_name: Option<String>,
    #[serde(default)]
    pub pr: Option<String>,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CiLogsArgs {
    pub run_id: String,
    #[serde(default)]
    pub job_id: Option<String>,
    #[serde(default)]
    pub failed_only: Option<bool>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CiRerunArgs {
    pub run_id: String,
    #[serde(default)]
    pub failed_only: Option<bool>,
    #[serde(default)]
    pub repo: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IssueSearchArgs {
    pub query: String,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub labels: Option<Vec<String>>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IssueFindDuplicatesArgs {
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub threshold: Option<f64>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<u64>,
}

// ---------------------------------------------------------------------------
// JSON Schemas
// ---------------------------------------------------------------------------

pub fn pr_read_schema() -> Value {
    object_schema(
        &[
            (
                "pr",
                str_prop("Pull request number, owner/repo#number, or URL."),
            ),
            ("repo", str_prop("Optional owner/name repository slug.")),
        ],
        &["pr"],
    )
}

pub fn pr_label_schema() -> Value {
    object_schema(
        &[
            (
                "pr",
                str_prop("Pull request number, owner/repo#number, or URL."),
            ),
            ("labels_add", str_array_prop("Labels to add (at most 20).")),
            (
                "labels_remove",
                str_array_prop("Labels to remove (at most 20)."),
            ),
            ("repo", str_prop("Optional owner/name repository slug.")),
        ],
        &["pr"],
    )
}

pub fn pr_comment_schema() -> Value {
    object_schema(
        &[
            (
                "pr",
                str_prop("Pull request number, owner/repo#number, or URL."),
            ),
            ("body", str_prop("Comment body text (1-16000 characters).")),
            ("repo", str_prop("Optional owner/name repository slug.")),
        ],
        &["pr", "body"],
    )
}

pub fn ci_status_schema() -> Value {
    object_schema(
        &[
            ("ref_name", str_prop("Optional Git ref or commit SHA.")),
            ("pr", str_prop("Optional pull request reference.")),
            ("repo", str_prop("Optional owner/name repository slug.")),
            cursor_prop(),
            limit_prop(MAX_PAGE_LIMIT as i64),
        ],
        &[],
    )
}

pub fn ci_logs_schema() -> Value {
    object_schema(
        &[
            (
                "run_id",
                str_prop("CI workflow or pipeline run identifier."),
            ),
            ("job_id", str_prop("Optional specific CI job identifier.")),
            (
                "failed_only",
                bool_prop("Return only failed step logs when true."),
            ),
            cursor_prop(),
            limit_prop(MAX_PAGE_LIMIT as i64),
        ],
        &["run_id"],
    )
}

pub fn ci_rerun_schema() -> Value {
    object_schema(
        &[
            (
                "run_id",
                str_prop("CI workflow or pipeline run identifier to rerun."),
            ),
            (
                "failed_only",
                bool_prop("Rerun only failed jobs when true (default: true)."),
            ),
            ("repo", str_prop("Optional owner/name repository slug.")),
        ],
        &["run_id"],
    )
}

pub fn issue_search_schema() -> Value {
    object_schema(
        &[
            (
                "query",
                str_prop("Search query matched against issue titles, bodies, and labels."),
            ),
            (
                "state",
                enum_prop(
                    &["open", "closed", "all"],
                    "Optional issue state filter (default: open).",
                ),
            ),
            ("labels", str_array_prop("Optional required label filters.")),
            cursor_prop(),
            limit_prop(MAX_PAGE_LIMIT as i64),
        ],
        &["query"],
    )
}

pub fn issue_find_duplicates_schema() -> Value {
    object_schema(
        &[
            (
                "title",
                str_prop("Candidate issue title to check for duplicates."),
            ),
            ("body", str_prop("Optional candidate issue body text.")),
            (
                "threshold",
                num_prop(
                    0.0,
                    1.0,
                    "Minimum Jaccard token similarity score in [0.0, 1.0] (default: 0.25).",
                ),
            ),
            cursor_prop(),
            limit_prop(MAX_PAGE_LIMIT as i64),
        ],
        &["title"],
    )
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

fn validate_non_empty(field: &str, value: &str, max_chars: usize) -> Result<()> {
    let t = value.trim();
    if t.is_empty() || t.chars().count() > max_chars {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            format!("`{field}` must be 1-{max_chars} characters"),
        ));
    }
    Ok(())
}

pub fn validate_pr_read(args: PrReadArgs) -> Result<PrReadArgs> {
    validate_non_empty("pr", &args.pr, 300)?;
    Ok(args)
}

pub fn validate_pr_label(args: PrLabelArgs) -> Result<PrLabelArgs> {
    validate_non_empty("pr", &args.pr, 300)?;
    let add_n = args.labels_add.as_ref().map_or(0, Vec::len);
    let rem_n = args.labels_remove.as_ref().map_or(0, Vec::len);
    if add_n == 0 && rem_n == 0 {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            "provide at least one label in `labels_add` or `labels_remove`",
        ));
    }
    if add_n > 20 || rem_n > 20 {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            "at most 20 labels per call",
        ));
    }
    Ok(args)
}

pub fn validate_pr_comment(args: PrCommentArgs) -> Result<PrCommentArgs> {
    validate_non_empty("pr", &args.pr, 300)?;
    validate_non_empty("body", &args.body, 16_000)?;
    Ok(args)
}

pub fn validate_ci_status(args: CiStatusArgs) -> Result<(CiStatusArgs, PageRequest)> {
    let page = PageRequest::parse(args.cursor.as_deref(), args.limit, MAX_PAGE_LIMIT)?;
    Ok((args, page))
}

pub fn validate_ci_logs(args: CiLogsArgs) -> Result<(CiLogsArgs, PageRequest)> {
    validate_non_empty("run_id", &args.run_id, 128)?;
    let page = PageRequest::parse(args.cursor.as_deref(), args.limit, MAX_PAGE_LIMIT)?;
    Ok((args, page))
}

pub fn validate_ci_rerun(args: CiRerunArgs) -> Result<CiRerunArgs> {
    validate_non_empty("run_id", &args.run_id, 128)?;
    Ok(args)
}

pub fn validate_issue_search(args: IssueSearchArgs) -> Result<(IssueSearchArgs, PageRequest)> {
    validate_non_empty("query", &args.query, 500)?;
    if let Some(state) = args.state.as_deref().map(str::trim) {
        if !matches!(state, "" | "open" | "closed" | "all") {
            return Err(coded_error(
                RefusalCode::InvalidArguments,
                ErrorCode::InvalidParams,
                "`state` must be open, closed, or all",
            ));
        }
    }
    let page = PageRequest::parse(args.cursor.as_deref(), args.limit, MAX_PAGE_LIMIT)?;
    Ok((args, page))
}

pub fn validate_issue_find_duplicates(
    args: IssueFindDuplicatesArgs,
) -> Result<(IssueFindDuplicatesArgs, PageRequest)> {
    validate_non_empty("title", &args.title, 256)?;
    if let Some(t) = args.threshold {
        if !(0.0..=1.0).contains(&t) || t.is_nan() {
            return Err(coded_error(
                RefusalCode::InvalidArguments,
                ErrorCode::InvalidParams,
                "`threshold` must be in [0.0, 1.0]",
            ));
        }
    }
    let page = PageRequest::parse(args.cursor.as_deref(), args.limit, MAX_PAGE_LIMIT)?;
    Ok((args, page))
}

// ---------------------------------------------------------------------------
// Implementations
// ---------------------------------------------------------------------------

pub fn run_upstream_forge_unavailable(
    tool: &str,
    action_id: &str,
    decision_id: &str,
    subject: &str,
) -> Value {
    refused_response(
        tool,
        action_id,
        decision_id,
        RefusalCode::UpstreamUnavailable,
        format!("no forge/CI connector is configured for `{tool}` ({subject})"),
        Some(json!({"subject": subject})),
    )
}

pub fn run_issue_search(
    wf: &Workflows,
    caller: &ToolCaller,
    args: IssueSearchArgs,
    page: PageRequest,
) -> Result<Value> {
    let project_id = caller.project_id();
    let ctx = IssueContext {
        project_id: project_id.to_owned(),
        repo_path: wf.known_project_folder(project_id)?,
        tracked_repos: wf.project_repos(project_id)?,
    };
    let mut items = collect_project_issues(wf, &ctx);
    let q = args.query.trim().to_ascii_lowercase();
    let state_filter = args
        .state
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("open");
    let required_labels: Vec<String> = args
        .labels
        .unwrap_or_default()
        .into_iter()
        .map(|l| l.trim().to_ascii_lowercase())
        .filter(|l| !l.is_empty())
        .collect();

    items.retain(|item| {
        if state_filter != "all"
            && item["state"]
                .as_str()
                .is_some_and(|s| !s.eq_ignore_ascii_case(state_filter))
        {
            return false;
        }
        if !required_labels.is_empty() {
            let item_labels: Vec<String> = item["labels"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_ascii_lowercase)
                        .collect()
                })
                .unwrap_or_default();
            if !required_labels.iter().all(|req| item_labels.contains(req)) {
                return false;
            }
        }
        let hay = format!(
            "{} {} {}",
            item["reference"].as_str().unwrap_or(""),
            item["title"].as_str().unwrap_or(""),
            item["body"].as_str().unwrap_or(""),
        )
        .to_ascii_lowercase();
        hay.contains(&q)
    });

    let total = items.len();
    let (paged, next_cursor) = page.paginate(&items);
    Ok(json!({
        "project_id": project_id,
        "issues": paged,
        "total": total,
        "limit": page.limit,
        "next_cursor": next_cursor,
    }))
}

pub fn run_issue_find_duplicates(
    wf: &Workflows,
    caller: &ToolCaller,
    args: IssueFindDuplicatesArgs,
    page: PageRequest,
) -> Result<Value> {
    let project_id = caller.project_id();
    let ctx = IssueContext {
        project_id: project_id.to_owned(),
        repo_path: wf.known_project_folder(project_id)?,
        tracked_repos: wf.project_repos(project_id)?,
    };
    let threshold = args.threshold.unwrap_or(0.25);
    let needle = tokenize(&format!(
        "{} {}",
        args.title,
        args.body.as_deref().unwrap_or("")
    ));
    let mut scored: Vec<(f64, Value)> = Vec::new();
    for item in collect_project_issues(wf, &ctx) {
        let hay = tokenize(&format!(
            "{} {}",
            item["title"].as_str().unwrap_or(""),
            item["body"].as_str().unwrap_or(""),
        ));
        let sim = jaccard(&needle, &hay);
        if sim >= threshold {
            let mut candidate = item;
            if let Some(o) = candidate.as_object_mut() {
                o.insert("similarity".into(), json!((sim * 1000.0).round() / 1000.0));
            }
            scored.push((sim, candidate));
        }
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    let all: Vec<Value> = scored.into_iter().map(|(_, v)| v).collect();
    let total = all.len();
    let (paged, next_cursor) = page.paginate(&all);
    Ok(json!({
        "project_id": project_id,
        "candidates": paged,
        "threshold": threshold,
        "total": total,
        "limit": page.limit,
        "next_cursor": next_cursor,
    }))
}

fn collect_project_issues(wf: &Workflows, ctx: &IssueContext) -> Vec<Value> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for kind in [FindKind::Ready, FindKind::Untriaged] {
        let query = FindQuery { kind, limit: 50 };
        if let Ok(found) = wf.issue_find(ctx, &query) {
            for item in found.items {
                if let WorkItem::Issue(issue) = item {
                    if seen.insert(issue.reference.clone()) {
                        out.push(json!({
                            "tracker": issue.tracker,
                            "reference": issue.reference,
                            "title": issue.title,
                            "state": if issue.open { "open" } else { "closed" },
                            "labels": issue.labels,
                            "milestone": issue.milestone,
                            "parent": issue.parent,
                            "blocked": issue.blocked,
                            "updated_at": issue.updated_at,
                        }));
                    }
                }
            }
        }
    }
    out
}

fn tokenize(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .map(str::to_ascii_lowercase)
        .filter(|w| w.len() >= 2)
        .collect()
}

fn jaccard(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count() as f64;
    let union = a.union(b).count() as f64;
    if union == 0.0 {
        0.0
    } else {
        inter / union
    }
}
