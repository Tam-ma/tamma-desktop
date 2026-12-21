//! Tracked project-scoped escalation records (`escalation.raise`, `escalation.resolve`).
//!
//! Persists append-only escalation events under `<state_root>/projects/<project_id>/escalations.jsonl`
//! and emits canonical `ESCALATION.OPENED` / `ESCALATION.RESOLVED` DCB events.
//! Resolving an escalation NEVER auto-resumes a stopped run (`auto_resumed: false`).

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tamma_core::ErrorCode;

use super::schema::{
    coded_error, enum_prop, int_prop, object_schema, refused_response, safe_project_dir, str_prop,
    RefusalCode,
};
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::service::{new_id, stable_id, Workflows};
use crate::tools::ToolCaller;

static ESCALATION_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EscalationRaiseArgs {
    pub title: String,
    pub reason: String,
    #[serde(default)]
    pub severity: Option<String>,
    #[serde(default)]
    pub tier: Option<u8>,
    #[serde(default)]
    pub source_run_id: Option<String>,
    #[serde(default)]
    pub issue_ref: Option<String>,
    #[serde(default)]
    pub owner: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EscalationResolveArgs {
    pub escalation_id: String,
    pub resolution: String,
    #[serde(default)]
    pub outcome: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EscalationRecord {
    pub escalation_id: String,
    pub project_id: String,
    pub title: String,
    pub reason: String,
    pub severity: String,
    pub tier: u8,
    pub status: String,
    pub raised_by: String,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<String>,
}

pub fn escalation_raise_schema() -> Value {
    object_schema(
        &[
            (
                "title",
                str_prop("Short escalation title (1-256 characters)."),
            ),
            (
                "reason",
                str_prop("Why human or next-tier attention is required (1-4000 characters)."),
            ),
            (
                "severity",
                enum_prop(
                    &["low", "medium", "high", "critical"],
                    "Escalation severity (default: medium).",
                ),
            ),
            ("tier", int_prop(1, 3, "Escalation tier 1-3 (default: 1).")),
            (
                "source_run_id",
                str_prop("Optional originating workflow or run id."),
            ),
            ("issue_ref", str_prop("Optional linked issue reference.")),
            ("owner", str_prop("Optional target responder or team.")),
        ],
        &["title", "reason"],
    )
}

pub fn escalation_resolve_schema() -> Value {
    object_schema(
        &[
            (
                "escalation_id",
                str_prop("Stable escalation record ID returned by `escalation.raise`."),
            ),
            (
                "resolution",
                str_prop("Resolution summary (1-4000 characters)."),
            ),
            (
                "outcome",
                enum_prop(
                    &["resolved", "mitigated", "dismissed"],
                    "Resolution outcome (default: resolved).",
                ),
            ),
        ],
        &["escalation_id", "resolution"],
    )
}

fn escalations_path(wf: &Workflows, project_id: &str) -> Result<PathBuf> {
    let root = wf
        .config()
        .state_root
        .as_deref()
        .unwrap_or(&wf.config().dir);
    Ok(safe_project_dir(root, project_id)?.join("escalations.jsonl"))
}

pub fn validate_raise(args: EscalationRaiseArgs) -> Result<EscalationRaiseArgs> {
    let title = args.title.trim();
    if title.is_empty() || title.chars().count() > 256 || title.chars().any(char::is_control) {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            "`title` must be 1-256 single-line characters",
        ));
    }
    let reason = args.reason.trim();
    if reason.is_empty() || reason.chars().count() > 4_000 {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            "`reason` must be 1-4000 characters",
        ));
    }
    if let Some(sev) = args.severity.as_deref().map(str::trim) {
        if !matches!(sev, "" | "low" | "medium" | "high" | "critical") {
            return Err(coded_error(
                RefusalCode::InvalidArguments,
                ErrorCode::InvalidParams,
                "`severity` must be low, medium, high, or critical",
            ));
        }
    }
    if let Some(tier) = args.tier {
        if !(1..=3).contains(&tier) {
            return Err(coded_error(
                RefusalCode::InvalidArguments,
                ErrorCode::InvalidParams,
                "`tier` must be between 1 and 3",
            ));
        }
    }
    if let Some(run_id) = args
        .source_run_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        stable_id("source_run_id", run_id)?;
    }
    Ok(args)
}

pub fn validate_resolve(args: EscalationResolveArgs) -> Result<EscalationResolveArgs> {
    stable_id("escalation_id", args.escalation_id.trim())?;
    let res = args.resolution.trim();
    if res.is_empty() || res.chars().count() > 4_000 {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            "`resolution` must be 1-4000 characters",
        ));
    }
    if let Some(outcome) = args.outcome.as_deref().map(str::trim) {
        if !matches!(outcome, "" | "resolved" | "mitigated" | "dismissed") {
            return Err(coded_error(
                RefusalCode::InvalidArguments,
                ErrorCode::InvalidParams,
                "`outcome` must be resolved, mitigated, or dismissed",
            ));
        }
    }
    Ok(args)
}

fn load_project_escalations(
    path: &PathBuf,
    project_id: &str,
) -> Result<BTreeMap<String, EscalationRecord>> {
    let mut map = BTreeMap::new();
    if !path.exists() {
        return Ok(map);
    }
    let file = std::fs::File::open(path).map_err(|e| {
        WorkflowError::coded(
            ErrorCode::Internal,
            RefusalCode::IoError.as_str(),
            format!("failed to read escalations store: {e}"),
        )
    })?;
    for line in BufReader::new(file).lines() {
        let Ok(raw) = line else { continue };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(rec) = serde_json::from_str::<EscalationRecord>(trimmed) {
            if rec.project_id == project_id {
                map.insert(rec.escalation_id.clone(), rec);
            }
        }
    }
    Ok(map)
}

pub fn run_escalation_raise(
    wf: &Workflows,
    caller: &ToolCaller,
    args: EscalationRaiseArgs,
) -> Result<Value> {
    let project_id = caller.project_id();
    let path = escalations_path(wf, project_id)?;
    let severity = args
        .severity
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("medium")
        .to_owned();
    let tier = args.tier.unwrap_or(1);
    let record = EscalationRecord {
        escalation_id: format!("esc-{}", new_id()),
        project_id: project_id.to_owned(),
        title: tamma_core::redact::sanitize(args.title.trim(), 256),
        reason: tamma_core::redact::sanitize(args.reason.trim(), 4_000),
        severity,
        tier,
        status: "open".into(),
        raised_by: caller.principal(),
        created_at: wf.now(),
        source_run_id: args
            .source_run_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        issue_ref: args
            .issue_ref
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        owner: args
            .owner
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        resolved_by: None,
        resolved_at: None,
        outcome: None,
        resolution: None,
    };

    let mut line = serde_json::to_string(&record)?;
    line.push('\n');
    {
        let _guard = ESCALATION_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                WorkflowError::coded(
                    ErrorCode::Internal,
                    RefusalCode::IoError.as_str(),
                    format!("failed to create escalations directory: {e}"),
                )
            })?;
        }
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| {
                WorkflowError::coded(
                    ErrorCode::Internal,
                    RefusalCode::IoError.as_str(),
                    format!("failed to open escalations store: {e}"),
                )
            })?;
        f.write_all(line.as_bytes()).map_err(|e| {
            WorkflowError::coded(
                ErrorCode::Internal,
                RefusalCode::IoError.as_str(),
                format!("failed to write escalation record: {e}"),
            )
        })?;
        let _ = f.sync_data();
    }

    wf.tx(|tx| {
        ev(
            "ESCALATION.OPENED",
            json!({
                "escalationId": record.escalation_id,
                "projectId": project_id,
                "severity": record.severity,
                "tier": record.tier,
                "sourceRunId": record.source_run_id,
            }),
        )
        .tag("projectId", project_id)
        .tag("escalationId", &record.escalation_id)
        .emit(tx)
    })?;

    Ok(serde_json::to_value(&record)?)
}

pub fn run_escalation_resolve(
    wf: &Workflows,
    caller: &ToolCaller,
    tool: &str,
    action_id: &str,
    decision_id: &str,
    args: EscalationResolveArgs,
) -> Result<std::result::Result<Value, Value>> {
    let project_id = caller.project_id();
    let path = escalations_path(wf, project_id)?;
    let id = args.escalation_id.trim();
    let outcome = args
        .outcome
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("resolved")
        .to_owned();

    let updated = {
        let _guard = ESCALATION_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let mut records = load_project_escalations(&path, project_id)?;
        let Some(mut rec) = records.remove(id) else {
            return Ok(Err(refused_response(
                tool,
                action_id,
                decision_id,
                RefusalCode::NotFound,
                format!("escalation `{id}` was not found in this project"),
                Some(json!({"escalation_id": id})),
            )));
        };
        if rec.status == "resolved" {
            return Ok(Err(refused_response(
                tool,
                action_id,
                decision_id,
                RefusalCode::Conflict,
                format!("escalation `{id}` is already resolved"),
                Some(json!({"escalation_id": id, "resolved_at": rec.resolved_at})),
            )));
        }
        rec.status = "resolved".into();
        rec.resolved_by = Some(caller.principal());
        rec.resolved_at = Some(wf.now());
        rec.outcome = Some(outcome.clone());
        rec.resolution = Some(tamma_core::redact::sanitize(args.resolution.trim(), 4_000));

        let mut line = serde_json::to_string(&rec)?;
        line.push('\n');
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| {
                WorkflowError::coded(
                    ErrorCode::Internal,
                    RefusalCode::IoError.as_str(),
                    format!("failed to open escalations store: {e}"),
                )
            })?;
        f.write_all(line.as_bytes()).map_err(|e| {
            WorkflowError::coded(
                ErrorCode::Internal,
                RefusalCode::IoError.as_str(),
                format!("failed to append escalation resolution: {e}"),
            )
        })?;
        let _ = f.sync_data();
        rec
    };

    wf.tx(|tx| {
        ev(
            "ESCALATION.RESOLVED",
            json!({
                "escalationId": updated.escalation_id,
                "projectId": project_id,
                "outcome": outcome,
                "autoResumed": false,
            }),
        )
        .tag("projectId", project_id)
        .tag("escalationId", &updated.escalation_id)
        .emit(tx)
    })?;

    let mut out = serde_json::to_value(&updated)?;
    if let Some(obj) = out.as_object_mut() {
        obj.insert("auto_resumed".into(), json!(false));
    }
    Ok(Ok(out))
}
