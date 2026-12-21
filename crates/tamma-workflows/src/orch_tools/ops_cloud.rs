//! Gated operational, cloud, secret, TLS certificate, and DNS tools:
//! `alert.ack`, `cloud.read`, `cloud.restart`, `cloud.scale`,
//! `secret.request`, `cert.status`, `dns.lookup`.
//!
//! All mutating and production operations enforce Action Catalog governance levels
//! (production restarts/scales and `secret.request` are level 101 — always human-gated).

use std::fs::OpenOptions;
use std::io::Write;
use std::net::ToSocketAddrs;
use std::sync::{LazyLock, Mutex};

use serde::Deserialize;
use serde_json::{json, Value};
use tamma_core::process::Cmd;
use tamma_core::ErrorCode;

use super::schema::{
    coded_error, cursor_prop, enum_prop, int_prop, limit_prop, object_schema, refused_response,
    safe_project_dir, str_prop, PageRequest, RefusalCode, MAX_PAGE_LIMIT,
};
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::service::{new_id, Workflows};
use crate::tools::ToolCaller;

static OPS_FILE_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

const ENVIRONMENTS: &[&str] = &["dev", "qa", "uat", "staging", "production"];

// ---------------------------------------------------------------------------
// Argument structs (closed: deny_unknown_fields)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AlertAckArgs {
    pub alert_id: String,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub assignee: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudReadArgs {
    pub environment: String,
    pub service: String,
    pub kind: String,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudRestartArgs {
    pub environment: String,
    pub service: String,
    pub reason: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudScaleArgs {
    pub environment: String,
    pub service: String,
    pub replicas: u32,
    pub reason: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretRequestArgs {
    pub secret_name: String,
    pub purpose: String,
    #[serde(default)]
    pub scope: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CertStatusArgs {
    pub host: String,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DnsLookupArgs {
    pub host: String,
    #[serde(default)]
    pub record_type: Option<String>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<u64>,
}

// ---------------------------------------------------------------------------
// JSON Schemas
// ---------------------------------------------------------------------------

pub fn alert_ack_schema() -> Value {
    object_schema(
        &[
            ("alert_id", str_prop("Alert identifier to acknowledge.")),
            ("note", str_prop("Optional acknowledgement note.")),
            (
                "assignee",
                str_prop("Optional responder assigned to the alert."),
            ),
        ],
        &["alert_id"],
    )
}

pub fn cloud_read_schema() -> Value {
    object_schema(
        &[
            (
                "environment",
                enum_prop(ENVIRONMENTS, "Target deployment environment."),
            ),
            ("service", str_prop("Target cloud service name.")),
            (
                "kind",
                enum_prop(
                    &["status", "logs", "metrics", "config"],
                    "Telemetry/state kind to read.",
                ),
            ),
            cursor_prop(),
            limit_prop(MAX_PAGE_LIMIT as i64),
        ],
        &["environment", "service", "kind"],
    )
}

pub fn cloud_restart_schema() -> Value {
    object_schema(
        &[
            (
                "environment",
                enum_prop(ENVIRONMENTS, "Target deployment environment."),
            ),
            ("service", str_prop("Target cloud service name to restart.")),
            (
                "reason",
                str_prop("Operational reason for restarting the service."),
            ),
        ],
        &["environment", "service", "reason"],
    )
}

pub fn cloud_scale_schema() -> Value {
    object_schema(
        &[
            (
                "environment",
                enum_prop(ENVIRONMENTS, "Target deployment environment."),
            ),
            ("service", str_prop("Target cloud service name to scale.")),
            (
                "replicas",
                int_prop(0, 1_000, "Target replica count (0-1000)."),
            ),
            (
                "reason",
                str_prop("Operational reason for scaling the service."),
            ),
        ],
        &["environment", "service", "replicas", "reason"],
    )
}

pub fn secret_request_schema() -> Value {
    object_schema(
        &[
            (
                "secret_name",
                str_prop("Logical secret name (identifier only; never pass secret values)."),
            ),
            ("purpose", str_prop("Why this secret is required.")),
            (
                "scope",
                enum_prop(
                    &["project", "env", "run"],
                    "Optional secret scope (default: project).",
                ),
            ),
        ],
        &["secret_name", "purpose"],
    )
}

pub fn cert_status_schema() -> Value {
    object_schema(
        &[
            (
                "host",
                str_prop("DNS hostname to inspect TLS certificate expiry for."),
            ),
            ("port", int_prop(1, 65_535, "TCP port (default: 443).")),
            (
                "timeout_ms",
                int_prop(
                    100,
                    30_000,
                    "Connection timeout in milliseconds (default: 5000).",
                ),
            ),
        ],
        &["host"],
    )
}

pub fn dns_lookup_schema() -> Value {
    object_schema(
        &[
            ("host", str_prop("DNS hostname to query.")),
            (
                "record_type",
                enum_prop(
                    &["A", "AAAA", "CNAME", "TXT", "MX", "NS"],
                    "DNS record type (default: A).",
                ),
            ),
            cursor_prop(),
            limit_prop(MAX_PAGE_LIMIT as i64),
        ],
        &["host"],
    )
}

// ---------------------------------------------------------------------------
// Dynamic action-matrix gating helpers
// ---------------------------------------------------------------------------

pub fn cloud_read_action_id(env: &str) -> &'static str {
    if env.trim() == "production" {
        "cloud.read.production"
    } else {
        "cloud.read.nonprod"
    }
}

pub fn cloud_restart_action_id(env: &str) -> &'static str {
    if env.trim() == "production" {
        "cloud.resource.restart.production"
    } else {
        "cloud.resource.restart.nonprod"
    }
}

pub fn cloud_scale_action_id(env: &str) -> &'static str {
    if env.trim() == "production" {
        "cloud.resource.restart.production"
    } else {
        "env.config.change"
    }
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

fn validate_env(env: &str) -> Result<()> {
    if !ENVIRONMENTS.contains(&env.trim()) {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            "`environment` must be dev, qa, uat, staging, or production",
        ));
    }
    Ok(())
}

fn validate_identifier(field: &str, value: &str, max: usize) -> Result<()> {
    let t = value.trim();
    if t.is_empty()
        || t.len() > max
        || !t
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ':'))
    {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            format!("invalid identifier for `{field}`"),
        ));
    }
    Ok(())
}

fn validate_hostname(host: &str) -> Result<String> {
    let h = host.trim();
    if h.is_empty()
        || h.len() > 253
        || h.starts_with('-')
        || h.starts_with('.')
        || !h
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
    {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            format!("invalid hostname `{h}`"),
        ));
    }
    Ok(h.to_owned())
}

pub fn validate_alert_ack(args: AlertAckArgs) -> Result<AlertAckArgs> {
    validate_identifier("alert_id", &args.alert_id, 128)?;
    Ok(args)
}

pub fn validate_cloud_read(args: CloudReadArgs) -> Result<(CloudReadArgs, PageRequest)> {
    validate_env(&args.environment)?;
    validate_identifier("service", &args.service, 128)?;
    if !matches!(args.kind.trim(), "status" | "logs" | "metrics" | "config") {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            "`kind` must be status, logs, metrics, or config",
        ));
    }
    let page = PageRequest::parse(args.cursor.as_deref(), args.limit, MAX_PAGE_LIMIT)?;
    Ok((args, page))
}

pub fn validate_cloud_restart(args: CloudRestartArgs) -> Result<CloudRestartArgs> {
    validate_env(&args.environment)?;
    validate_identifier("service", &args.service, 128)?;
    if args.reason.trim().is_empty() || args.reason.chars().count() > 2_000 {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            "`reason` must be 1-2000 characters",
        ));
    }
    Ok(args)
}

pub fn validate_cloud_scale(args: CloudScaleArgs) -> Result<CloudScaleArgs> {
    validate_env(&args.environment)?;
    validate_identifier("service", &args.service, 128)?;
    if args.replicas > 1_000 {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            "`replicas` must be 0-1000",
        ));
    }
    if args.reason.trim().is_empty() || args.reason.chars().count() > 2_000 {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            "`reason` must be 1-2000 characters",
        ));
    }
    Ok(args)
}

pub fn validate_secret_request(args: SecretRequestArgs) -> Result<SecretRequestArgs> {
    validate_identifier("secret_name", &args.secret_name, 128)?;
    if args.purpose.trim().is_empty() || args.purpose.chars().count() > 1_000 {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            "`purpose` must be 1-1000 characters",
        ));
    }
    if let Some(scope) = args.scope.as_deref().map(str::trim) {
        if !matches!(scope, "" | "project" | "env" | "run") {
            return Err(coded_error(
                RefusalCode::InvalidArguments,
                ErrorCode::InvalidParams,
                "`scope` must be project, env, or run",
            ));
        }
    }
    Ok(args)
}

pub fn validate_cert_status(args: CertStatusArgs) -> Result<CertStatusArgs> {
    let _ = validate_hostname(&args.host)?;
    if let Some(port) = args.port {
        if port == 0 {
            return Err(coded_error(
                RefusalCode::InvalidArguments,
                ErrorCode::InvalidParams,
                "`port` must be 1-65535",
            ));
        }
    }
    if let Some(ms) = args.timeout_ms {
        if !(100..=30_000).contains(&ms) {
            return Err(coded_error(
                RefusalCode::InvalidArguments,
                ErrorCode::InvalidParams,
                "`timeout_ms` must be 100-30000",
            ));
        }
    }
    Ok(args)
}

pub fn validate_dns_lookup(args: DnsLookupArgs) -> Result<(DnsLookupArgs, PageRequest)> {
    let _ = validate_hostname(&args.host)?;
    if let Some(rt) = args.record_type.as_deref().map(str::trim) {
        if !matches!(rt, "" | "A" | "AAAA" | "CNAME" | "TXT" | "MX" | "NS") {
            return Err(coded_error(
                RefusalCode::InvalidArguments,
                ErrorCode::InvalidParams,
                "`record_type` must be A, AAAA, CNAME, TXT, MX, or NS",
            ));
        }
    }
    let page = PageRequest::parse(args.cursor.as_deref(), args.limit, MAX_PAGE_LIMIT)?;
    Ok((args, page))
}

// ---------------------------------------------------------------------------
// Implementations
// ---------------------------------------------------------------------------

pub fn run_alert_ack(wf: &Workflows, caller: &ToolCaller, args: AlertAckArgs) -> Result<Value> {
    let project_id = caller.project_id();
    let root = wf
        .config()
        .state_root
        .as_deref()
        .unwrap_or(&wf.config().dir);
    let path = safe_project_dir(root, project_id)?.join("alerts.jsonl");
    let ack_id = format!("ack-{}", new_id());
    let record = json!({
        "ack_id": ack_id,
        "alert_id": args.alert_id.trim(),
        "project_id": project_id,
        "acknowledged_by": caller.principal(),
        "assignee": args.assignee.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        "note": args.note.as_deref().map(|n| tamma_core::redact::sanitize(n.trim(), 1_000)),
        "acknowledged_at": wf.now(),
    });
    let mut line = serde_json::to_string(&record)?;
    line.push('\n');
    {
        let _guard = OPS_FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                WorkflowError::coded(
                    ErrorCode::Internal,
                    RefusalCode::IoError.as_str(),
                    format!("failed to create alert store directory: {e}"),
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
                    format!("failed to open alerts store: {e}"),
                )
            })?;
        f.write_all(line.as_bytes()).map_err(|e| {
            WorkflowError::coded(
                ErrorCode::Internal,
                RefusalCode::IoError.as_str(),
                format!("failed to append alert acknowledgement: {e}"),
            )
        })?;
        let _ = f.sync_data();
    }
    wf.tx(|tx| {
        ev(
            "ORC.ALERT.ACKNOWLEDGED",
            json!({
                "projectId": project_id,
                "ackId": record["ack_id"],
                "alertId": record["alert_id"],
            }),
        )
        .tag("projectId", project_id)
        .emit(tx)
    })?;
    Ok(record)
}

pub fn run_cloud_unavailable(
    tool: &str,
    action_id: &str,
    decision_id: &str,
    environment: &str,
    service: &str,
) -> Value {
    refused_response(
        tool,
        action_id,
        decision_id,
        RefusalCode::UpstreamUnavailable,
        format!("no cloud provider connector is configured for `{service}` in `{environment}`"),
        Some(json!({"environment": environment, "service": service})),
    )
}

pub fn run_secret_request(
    wf: &Workflows,
    caller: &ToolCaller,
    args: SecretRequestArgs,
) -> Result<Value> {
    let project_id = caller.project_id();
    let request_id = format!("sec-req-{}", new_id());
    let scope = args
        .scope
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("project");
    let record = json!({
        "request_id": request_id,
        "project_id": project_id,
        "secret_name": args.secret_name.trim(),
        "scope": scope,
        "status": "requested",
        "requested_by": caller.principal(),
        "requested_at": wf.now(),
    });
    wf.tx(|tx| {
        ev(
            "ORC.SECRET.REQUESTED",
            json!({
                "projectId": project_id,
                "requestId": record["request_id"],
                "scope": scope,
            }),
        )
        .tag("projectId", project_id)
        .emit(tx)
    })?;
    Ok(record)
}

pub fn run_cert_status(
    tool: &str,
    action_id: &str,
    decision_id: &str,
    args: CertStatusArgs,
) -> std::result::Result<Value, Value> {
    let host = args.host.trim();
    let port = args.port.unwrap_or(443);
    let connect = format!("{host}:{port}");
    let out = Cmd::new("openssl")
        .act_as("web.fetch")
        .args(["s_client", "-servername", host, "-connect", &connect])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                refused_response(
                    tool,
                    action_id,
                    decision_id,
                    RefusalCode::BinaryMissing,
                    "openssl binary is not installed on PATH",
                    None,
                )
            } else {
                refused_response(
                    tool,
                    action_id,
                    decision_id,
                    RefusalCode::IoError,
                    format!("failed to run openssl: {e}"),
                    None,
                )
            }
        })?;
    if !out.status.success() {
        return Err(refused_response(
            tool,
            action_id,
            decision_id,
            RefusalCode::CommandFailed,
            format!(
                "TLS probe failed for `{connect}` (exit {})",
                out.status.code().unwrap_or(-1)
            ),
            Some(json!({"host": host, "port": port})),
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let subject = stdout
        .lines()
        .find(|l| l.trim_start().starts_with("subject="))
        .map(|l| l.trim().to_owned());
    let issuer = stdout
        .lines()
        .find(|l| l.trim_start().starts_with("issuer="))
        .map(|l| l.trim().to_owned());
    Ok(json!({
        "host": host,
        "port": port,
        "subject": subject,
        "issuer": issuer,
        "exit_code": 0,
    }))
}

pub fn run_dns_lookup(
    tool: &str,
    action_id: &str,
    decision_id: &str,
    args: DnsLookupArgs,
    page: PageRequest,
) -> std::result::Result<Value, Value> {
    let host = args.host.trim();
    let record_type = args
        .record_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("A");

    let records: Vec<Value> = if matches!(record_type, "A" | "AAAA") {
        let addrs = format!("{host}:0").to_socket_addrs().map_err(|e| {
            refused_response(
                tool,
                action_id,
                decision_id,
                RefusalCode::UpstreamUnavailable,
                format!("DNS lookup failed for `{host}`: {e}"),
                Some(json!({"host": host, "record_type": record_type})),
            )
        })?;
        let mut seen = std::collections::BTreeSet::new();
        for addr in addrs {
            let ip = addr.ip();
            if (record_type == "A" && ip.is_ipv4()) || (record_type == "AAAA" && ip.is_ipv6()) {
                seen.insert(ip.to_string());
            }
        }
        seen.into_iter()
            .map(|value| json!({"type": record_type, "value": value}))
            .collect()
    } else {
        let out = Cmd::new("dig")
            .act_as("web.fetch")
            .args(["+short", record_type, host])
            .output()
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    refused_response(
                        tool,
                        action_id,
                        decision_id,
                        RefusalCode::BinaryMissing,
                        "`dig` binary is not installed on PATH",
                        None,
                    )
                } else {
                    refused_response(
                        tool,
                        action_id,
                        decision_id,
                        RefusalCode::IoError,
                        format!("failed to run dig: {e}"),
                        None,
                    )
                }
            })?;
        if !out.status.success() {
            return Err(refused_response(
                tool,
                action_id,
                decision_id,
                RefusalCode::CommandFailed,
                format!(
                    "`dig` exited with status {}",
                    out.status.code().unwrap_or(-1)
                ),
                Some(json!({"host": host, "record_type": record_type})),
            ));
        }
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(|v| json!({"type": record_type, "value": v}))
            .collect()
    };

    let total = records.len();
    let (items, next_cursor) = page.paginate(&records);
    Ok(json!({
        "host": host,
        "record_type": record_type,
        "records": items,
        "total": total,
        "limit": page.limit,
        "next_cursor": next_cursor,
    }))
}
