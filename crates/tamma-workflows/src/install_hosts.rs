//! Person-only allowlist of additional package install hosts for Tamma's per-install proxy
//! (TAM-174).
//!
//! * Stored in `workflows.sqlite` (`install_proxy_hosts`, Schema 26), never in repository files
//!   and never modifiable by agents, CLI, or paired phones (`governance.install_hosts.*` are
//!   Desktop-capability-session only in `tammad`).
//! * Each entry carries a scope: either [`InstallHostScope::Project`] (`"project"`, scoped to
//!   one `project_id`) or [`InstallHostScope::Computer`] (`"computer"`, applies to every project
//!   on this computer). The default scope is controlled by one constant:
//!   [`DEFAULT_INSTALL_HOST_SCOPE`].
//! * Host names stay on this computer: DCB events (`NET.INSTALL_HOST.ADDED` /
//!   `NET.INSTALL_HOST.REMOVED`) carry only the entry id, scope, optional project id, and
//!   whether a custom port was set.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tamma_git::install_proxy::{default_allowed_hosts, parse_user_host_input, AllowedInstallHost};

use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::service::Workflows;

/// Schema 26: person-added package install proxy hosts (project-scoped or computer-wide).
pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS install_proxy_hosts (
    id INTEGER PRIMARY KEY,
    scope TEXT NOT NULL CHECK (scope IN ('project', 'computer')),
    project_id TEXT NOT NULL DEFAULT '',
    host TEXT NOT NULL,
    port INTEGER CHECK (port IS NULL OR (port BETWEEN 1 AND 65535)),
    allow_private INTEGER NOT NULL DEFAULT 0 CHECK (allow_private IN (0, 1)),
    granted_at TEXT NOT NULL,
    granted_by TEXT NOT NULL,
    revoked_at TEXT,
    revoked_by TEXT,
    CHECK ((scope = 'computer' AND project_id = '') OR (scope = 'project' AND project_id <> ''))
);
CREATE UNIQUE INDEX IF NOT EXISTS install_proxy_hosts_active
    ON install_proxy_hosts (scope, project_id, host, IFNULL(port, 443)) WHERE revoked_at IS NULL;
";

const ENTRY_PREFIX: &str = "ih-";

/// Whether an added package install host applies to one project or the whole computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallHostScope {
    Project,
    Computer,
}

impl InstallHostScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Computer => "computer",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "project" => Some(Self::Project),
            "computer" => Some(Self::Computer),
            _ => None,
        }
    }
}

/// Default scope when the person adds a package install host without specifying a scope.
/// Kept as a single constant so changing the product default is a one-line edit.
pub const DEFAULT_INSTALL_HOST_SCOPE: InstallHostScope = InstallHostScope::Project;

fn is_tamma_service_host(host: &str) -> bool {
    host == "tamma.dev"
        || host.ends_with(".tamma.dev")
        || host == "tamma.ai"
        || host.ends_with(".tamma.ai")
}

fn is_loopback_host(host: &str) -> bool {
    if host == "localhost" {
        return true;
    }
    host.parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

/// Inserts (or deduplicates) one person-approved package install host inside an open SQLite
/// transaction, emitting a privacy-safe `NET.INSTALL_HOST.ADDED` event (no hostnames in events).
#[allow(clippy::too_many_arguments)]
pub(crate) fn add_install_host_tx(
    tx: &Connection,
    scope: InstallHostScope,
    project_id: Option<&str>,
    raw_host: &str,
    explicit_port: Option<u16>,
    allow_private: bool,
    principal: &str,
    now: &str,
) -> Result<(String, String, u16, bool)> {
    let (host, parsed_port) = parse_user_host_input(raw_host).map_err(WorkflowError::invalid)?;
    if parsed_port.is_some() && explicit_port.is_some() && parsed_port != explicit_port {
        return Err(WorkflowError::invalid(
            "Host port and port parameter do not match.",
        ));
    }
    let port_opt = explicit_port.or(parsed_port);
    if port_opt == Some(0) {
        return Err(WorkflowError::invalid("Port must be between 1 and 65535."));
    }
    let effective_port = port_opt.unwrap_or(443);
    if is_tamma_service_host(&host) {
        return Err(WorkflowError::invalid(
            "Tamma's own service hosts cannot be added as package install sites.",
        ));
    }
    if is_loopback_host(&host)
        && tamma_core::tamma_ports::registered_tamma_ports().contains(&effective_port)
    {
        return Err(WorkflowError::invalid(
            "Tamma's own local ports can never be added as package install sites.",
        ));
    }

    let stored_project = match scope {
        InstallHostScope::Computer => String::new(),
        InstallHostScope::Project => {
            let pid = project_id
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 256)
                .ok_or_else(|| {
                    WorkflowError::invalid(
                        "project_id is required for project-scoped install hosts",
                    )
                })?;
            pid.to_owned()
        }
    };

    let existing: Option<(i64, i64)> = tx
        .query_row(
            "SELECT id, allow_private FROM install_proxy_hosts
             WHERE scope = ?1 AND project_id = ?2 AND host = ?3
               AND IFNULL(port, 443) = ?4 AND revoked_at IS NULL",
            params![
                scope.as_str(),
                stored_project,
                host,
                i64::from(effective_port)
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((id, prev_allow_private)) = existing {
        let effective_allow_private = (prev_allow_private != 0) || allow_private;
        if allow_private && prev_allow_private == 0 {
            tx.execute(
                "UPDATE install_proxy_hosts SET allow_private = 1 WHERE id = ?1 AND revoked_at IS NULL",
                [id],
            )?;
            let entry_id = format!("{ENTRY_PREFIX}{id}");
            let mut builder = ev(
                "NET.INSTALL_HOST.ADDED",
                json!({
                    "entry_id": entry_id,
                    "scope": scope.as_str(),
                    "project_id": if stored_project.is_empty() { Value::Null } else { json!(stored_project) },
                    "port_set": port_opt.is_some(),
                    "allow_private": true,
                }),
            );
            if !stored_project.is_empty() {
                builder = builder.tag("project_id", &stored_project);
            }
            builder.emit(tx)?;
        }
        return Ok((
            format!("{ENTRY_PREFIX}{id}"),
            host,
            effective_port,
            effective_allow_private,
        ));
    }

    tx.execute(
        "INSERT INTO install_proxy_hosts (scope, project_id, host, port, allow_private, granted_at, granted_by)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            scope.as_str(),
            stored_project,
            host,
            port_opt.map(i64::from),
            i64::from(allow_private),
            now,
            principal,
        ],
    )?;
    let entry_id = format!("{ENTRY_PREFIX}{}", tx.last_insert_rowid());
    let mut builder = ev(
        "NET.INSTALL_HOST.ADDED",
        json!({
            "entry_id": entry_id,
            "scope": scope.as_str(),
            "project_id": if stored_project.is_empty() { Value::Null } else { json!(stored_project) },
            "port_set": port_opt.is_some(),
            "allow_private": allow_private,
        }),
    );
    if !stored_project.is_empty() {
        builder = builder.tag("project_id", &stored_project);
    }
    builder.emit(tx)?;
    Ok((entry_id, host, effective_port, allow_private))
}

impl Workflows {
    /// Returns active person-added install proxy hosts applicable to `project_id`: all
    /// `computer`-scoped hosts plus any `project`-scoped hosts for `project_id` (if given).
    pub fn install_hosts_for_project(&self, project_id: Option<&str>) -> Vec<AllowedInstallHost> {
        let project_id = project_id.unwrap_or("");
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT host, port, allow_private FROM install_proxy_hosts
                 WHERE revoked_at IS NULL
                   AND (scope = 'computer' OR (scope = 'project' AND project_id = ?1))
                 ORDER BY host, IFNULL(port, 443)",
            )?;
            let rows = stmt
                .query_map([project_id], |r| {
                    let host: String = r.get(0)?;
                    let port = r
                        .get::<_, Option<i64>>(1)?
                        .and_then(|p| u16::try_from(p).ok());
                    let allow_private: i64 = r.get(2)?;
                    Ok(AllowedInstallHost {
                        host,
                        port: Some(port.unwrap_or(443)),
                        user_added: true,
                        allow_private: allow_private != 0,
                    })
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .unwrap_or_default()
    }

    /// `governance.install_hosts.list {project_id?}`: Desktop-session only.
    /// Lists built-in default registries, `default_scope`, and active person-added hosts
    /// (computer-wide plus `project_id` when supplied, or all active hosts when omitted).
    pub fn governance_install_hosts_list(&self, raw: Value) -> Result<Value> {
        let project_id = raw["project_id"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 256)
            .map(str::to_owned);
        let defaults: Vec<String> = default_allowed_hosts()
            .into_iter()
            .map(|h| h.host)
            .collect();
        self.read(|c| {
            let hosts: Vec<Value> = if let Some(pid) = project_id.as_deref() {
                let mut stmt = c.prepare(
                    "SELECT id, scope, project_id, host, port, allow_private, granted_at, granted_by
                     FROM install_proxy_hosts
                     WHERE revoked_at IS NULL
                       AND (scope = 'computer' OR (scope = 'project' AND project_id = ?1))
                     ORDER BY scope, host, IFNULL(port, 443)",
                )?;
                let rows = stmt.query_map([pid], row_to_host_json)?;
                rows.collect::<std::result::Result<Vec<_>, _>>()?
            } else {
                let mut stmt = c.prepare(
                    "SELECT id, scope, project_id, host, port, allow_private, granted_at, granted_by
                     FROM install_proxy_hosts
                     WHERE revoked_at IS NULL
                     ORDER BY scope, project_id, host, IFNULL(port, 443)",
                )?;
                let rows = stmt.query_map([], row_to_host_json)?;
                rows.collect::<std::result::Result<Vec<_>, _>>()?
            };
            Ok(json!({
                "default_scope": DEFAULT_INSTALL_HOST_SCOPE.as_str(),
                "defaults": defaults,
                "hosts": hosts,
            }))
        })
    }

    /// `governance.install_hosts.add {host, port?, scope?, project_id?, allow_private?}`:
    /// Desktop-session only.
    pub fn governance_install_hosts_add(&self, raw: Value, principal: &str) -> Result<Value> {
        let raw_host = raw["host"]
            .as_str()
            .ok_or_else(|| WorkflowError::invalid("host is required"))?;
        let scope = match raw["scope"].as_str() {
            Some(s) => InstallHostScope::parse(s)
                .ok_or_else(|| WorkflowError::invalid("scope must be 'project' or 'computer'"))?,
            None => DEFAULT_INSTALL_HOST_SCOPE,
        };
        let port = match &raw["port"] {
            Value::Null => None,
            v => Some(
                v.as_u64()
                    .and_then(|p| u16::try_from(p).ok())
                    .filter(|&p| p > 0)
                    .ok_or_else(|| WorkflowError::invalid("port must be 1-65535"))?,
            ),
        };
        let allow_private = match &raw["allow_private"] {
            Value::Null => false,
            Value::Bool(b) => *b,
            _ => return Err(WorkflowError::invalid("allow_private must be a boolean")),
        };
        let project_id = raw["project_id"].as_str();
        let now = self.now();
        let (entry_id, host, effective_port, effective_allow_private) = self.tx(|tx| {
            add_install_host_tx(
                tx,
                scope,
                project_id,
                raw_host,
                port,
                allow_private,
                principal,
                &now,
            )
        })?;
        Ok(json!({
            "entry_id": entry_id,
            "scope": scope.as_str(),
            "project_id": if scope == InstallHostScope::Project { project_id } else { None },
            "host": host,
            "port": effective_port,
            "allow_private": effective_allow_private,
        }))
    }

    /// `governance.install_hosts.remove {entry_id}`: Desktop-session only.
    pub fn governance_install_hosts_remove(&self, raw: Value, principal: &str) -> Result<Value> {
        let id = raw["entry_id"]
            .as_str()
            .and_then(|s| s.strip_prefix(ENTRY_PREFIX))
            .and_then(|n| n.parse::<i64>().ok())
            .ok_or_else(|| WorkflowError::invalid("entry_id is required"))?;
        let now = self.now();
        let removed = self.tx(|tx| {
            let meta: Option<(String, String)> = tx
                .query_row(
                    "SELECT scope, project_id FROM install_proxy_hosts
                     WHERE id = ?1 AND revoked_at IS NULL",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((scope, project_id)) = meta else {
                return Ok(false);
            };
            let n = tx.execute(
                "UPDATE install_proxy_hosts SET revoked_at = ?2, revoked_by = ?3
                 WHERE id = ?1 AND revoked_at IS NULL",
                params![id, now, principal],
            )?;
            if n == 1 {
                let mut builder = ev(
                    "NET.INSTALL_HOST.REMOVED",
                    json!({
                        "entry_id": format!("{ENTRY_PREFIX}{id}"),
                        "scope": scope,
                        "project_id": if project_id.is_empty() { Value::Null } else { json!(project_id) },
                    }),
                );
                if !project_id.is_empty() {
                    builder = builder.tag("project_id", &project_id);
                }
                builder.emit(tx)?;
            }
            Ok(n == 1)
        })?;
        if !removed {
            return Err(WorkflowError::not_found(
                "That package install site is not active.",
            ));
        }
        Ok(json!({ "removed": true }))
    }
}

fn row_to_host_json(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let id: i64 = r.get(0)?;
    let scope: String = r.get(1)?;
    let project_id: String = r.get(2)?;
    let host: String = r.get(3)?;
    let port: Option<i64> = r.get(4)?;
    let allow_private: i64 = r.get(5)?;
    let granted_at: String = r.get(6)?;
    let granted_by: String = r.get(7)?;
    Ok(json!({
        "entry_id": format!("{ENTRY_PREFIX}{id}"),
        "scope": scope,
        "project_id": if project_id.is_empty() { Value::Null } else { json!(project_id) },
        "host": host,
        "port": port.unwrap_or(443),
        "allow_private": allow_private != 0,
        "granted_at": granted_at,
        "granted_by": granted_by,
    }))
}
