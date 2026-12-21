//! Per-project on-call logbook (`log.append`, `log.search`).
//!
//! Entries are stored in an atomic append-only JSONL file under:
//! `<state_root>/projects/<project_id>/logbook.jsonl`
//!
//! Strict project isolation: `project_id` comes exclusively from [`ToolCaller::project_id`],
//! never from tool arguments, so one project can never read or append another project's logbook.

use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tamma_core::ErrorCode;

use super::schema::{
    coded_error, cursor_prop, enum_prop, limit_prop, object_schema, safe_project_dir,
    str_array_prop, str_prop, PageRequest, RefusalCode, MAX_PAGE_LIMIT,
};
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::service::{new_id, Workflows};
use crate::tools::ToolCaller;

static LOGBOOK_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

const MAX_MESSAGE_CHARS: usize = 8_000;
const MAX_TAGS: usize = 20;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogAppendArgs {
    pub message: String,
    #[serde(default)]
    pub severity: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogSearchArgs {
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub severity: Option<String>,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub since: Option<String>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LogbookEntry {
    pub id: String,
    pub project_id: String,
    pub timestamp: String,
    pub severity: String,
    pub message: String,
    pub tags: Vec<String>,
    pub author: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

pub fn log_append_schema() -> Value {
    object_schema(
        &[
            (
                "message",
                str_prop("On-call logbook entry message (1-8000 characters)."),
            ),
            (
                "severity",
                enum_prop(
                    &["info", "warn", "error", "critical"],
                    "Entry severity level (default: info).",
                ),
            ),
            (
                "tags",
                str_array_prop("Optional tags for filtering (at most 20)."),
            ),
            (
                "author",
                str_prop("Optional author identifier (defaults to caller principal)."),
            ),
            (
                "source",
                str_prop("Optional source reference (incident, service, or workflow id)."),
            ),
        ],
        &["message"],
    )
}

pub fn log_search_schema() -> Value {
    object_schema(
        &[
            (
                "query",
                str_prop("Optional case-insensitive substring query."),
            ),
            (
                "severity",
                enum_prop(
                    &["info", "warn", "error", "critical"],
                    "Optional severity filter.",
                ),
            ),
            ("tag", str_prop("Optional case-insensitive tag filter.")),
            (
                "since",
                str_prop("Optional ISO-8601/RFC-3339 lower-bound timestamp filter."),
            ),
            cursor_prop(),
            limit_prop(MAX_PAGE_LIMIT as i64),
        ],
        &[],
    )
}

fn validate_severity(raw: Option<&str>) -> Result<String> {
    match raw.map(str::trim) {
        None | Some("") | Some("info") => Ok("info".into()),
        Some(s @ ("warn" | "error" | "critical")) => Ok(s.into()),
        Some(other) => Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            format!("invalid severity `{other}`; expected info, warn, error, or critical"),
        )),
    }
}

fn logbook_path(wf: &Workflows, project_id: &str) -> Result<PathBuf> {
    let root = wf
        .config()
        .state_root
        .as_deref()
        .unwrap_or(&wf.config().dir);
    Ok(safe_project_dir(root, project_id)?.join("logbook.jsonl"))
}

pub fn validate_append(args: LogAppendArgs) -> Result<LogAppendArgs> {
    let msg = args.message.trim();
    if msg.is_empty() || msg.chars().count() > MAX_MESSAGE_CHARS {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            format!("`message` must be 1-{MAX_MESSAGE_CHARS} characters"),
        ));
    }
    let _ = validate_severity(args.severity.as_deref())?;
    if let Some(tags) = &args.tags {
        if tags.len() > MAX_TAGS {
            return Err(coded_error(
                RefusalCode::InvalidArguments,
                ErrorCode::InvalidParams,
                format!("at most {MAX_TAGS} tags are allowed"),
            ));
        }
        for tag in tags {
            let t = tag.trim();
            if t.is_empty() || t.len() > 64 || t.chars().any(char::is_control) {
                return Err(coded_error(
                    RefusalCode::InvalidArguments,
                    ErrorCode::InvalidParams,
                    "each tag must be 1-64 printable characters",
                ));
            }
        }
    }
    Ok(args)
}

pub fn validate_search(args: LogSearchArgs) -> Result<(LogSearchArgs, PageRequest)> {
    if let Some(sev) = args.severity.as_deref() {
        let _ = validate_severity(Some(sev))?;
    }
    let page = PageRequest::parse(args.cursor.as_deref(), args.limit, MAX_PAGE_LIMIT)?;
    Ok((args, page))
}

pub fn run_log_append(wf: &Workflows, caller: &ToolCaller, args: LogAppendArgs) -> Result<Value> {
    let project_id = caller.project_id();
    let severity = validate_severity(args.severity.as_deref())?;
    let tags: Vec<String> = args
        .tags
        .unwrap_or_default()
        .into_iter()
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
        .collect();
    let entry = LogbookEntry {
        id: format!("log-{}", new_id()),
        project_id: project_id.to_owned(),
        timestamp: wf.now(),
        severity,
        message: tamma_core::redact::sanitize(args.message.trim(), MAX_MESSAGE_CHARS),
        tags,
        author: args
            .author
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| caller.principal()),
        source: args
            .source
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
    };
    let path = logbook_path(wf, project_id)?;
    let mut line = serde_json::to_string(&entry)?;
    line.push('\n');

    {
        let _guard = LOGBOOK_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                WorkflowError::coded(
                    ErrorCode::Internal,
                    RefusalCode::IoError.as_str(),
                    format!("failed to create project logbook directory: {e}"),
                )
            })?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| {
                WorkflowError::coded(
                    ErrorCode::Internal,
                    RefusalCode::IoError.as_str(),
                    format!("failed to open project logbook: {e}"),
                )
            })?;
        file.write_all(line.as_bytes()).map_err(|e| {
            WorkflowError::coded(
                ErrorCode::Internal,
                RefusalCode::IoError.as_str(),
                format!("failed to append logbook entry: {e}"),
            )
        })?;
        let _ = file.sync_data();
    }

    wf.tx(|tx| {
        ev(
            "ORC.LOGBOOK.APPENDED",
            json!({
                "projectId": project_id,
                "entryId": entry.id,
                "severity": entry.severity,
                "tagCount": entry.tags.len(),
            }),
        )
        .tag("projectId", project_id)
        .emit(tx)
    })?;

    Ok(json!({
        "entry": entry,
        "logbook_file": path.file_name().and_then(|n| n.to_str()).unwrap_or("logbook.jsonl"),
    }))
}

pub fn run_log_search(
    wf: &Workflows,
    caller: &ToolCaller,
    args: LogSearchArgs,
    page: PageRequest,
) -> Result<Value> {
    let project_id = caller.project_id();
    let path = logbook_path(wf, project_id)?;
    let mut matched: Vec<LogbookEntry> = Vec::new();
    if path.exists() {
        let _guard = LOGBOOK_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let file = std::fs::File::open(&path).map_err(|e| {
            WorkflowError::coded(
                ErrorCode::Internal,
                RefusalCode::IoError.as_str(),
                format!("failed to read project logbook: {e}"),
            )
        })?;
        let query_lower = args
            .query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let sev_filter = args
            .severity
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let tag_filter = args
            .tag
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let since_filter = args
            .since
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        for line in BufReader::new(file).lines() {
            let Ok(raw) = line else { continue };
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(entry) = serde_json::from_str::<LogbookEntry>(trimmed) else {
                continue;
            };
            // Defense-in-depth: never surface an entry tagged with another project id.
            if entry.project_id != project_id {
                continue;
            }
            if let Some(sev) = sev_filter {
                if !entry.severity.eq_ignore_ascii_case(sev) {
                    continue;
                }
            }
            if let Some(tag) = &tag_filter {
                if !entry.tags.iter().any(|t| t.to_ascii_lowercase() == *tag) {
                    continue;
                }
            }
            if let Some(since) = since_filter {
                if entry.timestamp.as_str() < since {
                    continue;
                }
            }
            if let Some(q) = &query_lower {
                let hay = format!(
                    "{} {} {} {}",
                    entry.message,
                    entry.tags.join(" "),
                    entry.author,
                    entry.source.as_deref().unwrap_or("")
                )
                .to_ascii_lowercase();
                if !hay.contains(q) {
                    continue;
                }
            }
            matched.push(entry);
        }
    }
    // Newest entries first for on-call triage readability.
    matched.reverse();
    let total = matched.len();
    let (entries, next_cursor) = page.paginate(&matched);
    Ok(json!({
        "project_id": project_id,
        "entries": entries,
        "total": total,
        "limit": page.limit,
        "next_cursor": next_cursor,
    }))
}
