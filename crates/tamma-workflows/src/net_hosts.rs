//! A project's remembered hosts for the curl/wget secret scan (H6 of #320's review).
//!
//! * `approved_hosts`: one row per host the person approved, per project. `kind` is `secret`
//!   (flagged data may go there at 55) or `lan` (a private or local host, for the local-hosts
//!   work). Only the person grants or revokes, from the approval card or Settings: the methods
//!   below are Desktop-session only in `tammad` (`governance.hosts.*`), never an agent's, an MCP
//!   tool's or the Orchestrator's. Revoking keeps the row (`revoked_at`), so the history stays.
//! * `caller_info_hosts`: sites that asked for caller info. A low ask (a cookie, a redirect) puts
//!   the site on the warn list: later requests to it ask. A high ask (an auth challenge, or
//!   flagged data sent to a warned site) moves it to the block list: later requests are refused.
//!   Tamma adds entries; only the person clears them.
//!
//! Hosts stay in this database. Events carry the entry id, the project and closed codes only.

use std::path::PathBuf;

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use tamma_decide::netscan::{
    grant_host_ok, CallerAsk, CallerAskLevel, CallerAskReason, HostKey, NetHostSource, NetLists,
};

use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::service::Workflows;

/// Schema 15.
pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS approved_hosts (
    id INTEGER PRIMARY KEY,
    project_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('secret', 'lan')),
    host TEXT NOT NULL,
    port INTEGER CHECK (port IS NULL OR (port BETWEEN 1 AND 65535)),
    granted_at TEXT NOT NULL,
    granted_by TEXT NOT NULL,
    revoked_at TEXT,
    revoked_by TEXT,
    source_request_id TEXT
);
CREATE UNIQUE INDEX IF NOT EXISTS approved_hosts_active
    ON approved_hosts (project_id, kind, host, IFNULL(port, 0)) WHERE revoked_at IS NULL;
CREATE TABLE IF NOT EXISTS caller_info_hosts (
    id INTEGER PRIMARY KEY,
    project_id TEXT NOT NULL,
    host TEXT NOT NULL,
    list TEXT NOT NULL CHECK (list IN ('warn', 'block')),
    reason TEXT NOT NULL
        CHECK (reason IN ('set_cookie', 'redirect', 'auth_challenge', 'flagged_send')),
    asks INTEGER NOT NULL DEFAULT 1,
    added_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    cleared_at TEXT,
    cleared_by TEXT
);
CREATE UNIQUE INDEX IF NOT EXISTS caller_info_hosts_active
    ON caller_info_hosts (project_id, host) WHERE cleared_at IS NULL;
";

const APPROVED_PREFIX: &str = "ah-";
const LISTED_PREFIX: &str = "ci-";

/// The project's lists as the scan reads them.
pub fn lists(conn: &Connection, project_id: &str) -> Result<NetLists> {
    let mut out = NetLists::default();
    let mut stmt = conn.prepare_cached(
        "SELECT host, port FROM approved_hosts
         WHERE project_id = ?1 AND kind = 'secret' AND revoked_at IS NULL",
    )?;
    let rows = stmt.query_map([project_id], |r| {
        Ok(HostKey {
            host: r.get(0)?,
            port: r
                .get::<_, Option<i64>>(1)?
                .and_then(|p| u16::try_from(p).ok()),
        })
    })?;
    for row in rows {
        out.approved.push(row?);
    }
    let mut stmt = conn.prepare_cached(
        "SELECT host, list FROM caller_info_hosts WHERE project_id = ?1 AND cleared_at IS NULL",
    )?;
    let rows = stmt.query_map([project_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (host, list) = row?;
        let key = HostKey { host, port: None };
        if list == "block" {
            out.blocked.push(key);
        } else {
            out.warned.push(key);
        }
    }
    Ok(out)
}

/// Puts `host` on the project's warn or block list (a block never goes back to warn). Returns
/// the entry id.
pub fn record_caller_ask(
    conn: &Connection,
    project_id: &str,
    host: &str,
    ask: CallerAsk,
    now: &str,
) -> Result<String> {
    let list = match ask.level {
        CallerAskLevel::Low => "warn",
        CallerAskLevel::High => "block",
    };
    let existing: Option<(i64, String)> = conn
        .query_row(
            "SELECT id, list FROM caller_info_hosts
             WHERE project_id = ?1 AND host = ?2 AND cleared_at IS NULL",
            params![project_id, host],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (id, list_now, moved) = match existing {
        Some((id, current)) => {
            let raise = current == "warn" && list == "block";
            if raise {
                conn.execute(
                    "UPDATE caller_info_hosts SET list = 'block', reason = ?2, asks = asks + 1,
                     updated_at = ?3 WHERE id = ?1",
                    params![id, ask.reason.code(), now],
                )?;
            } else {
                conn.execute(
                    "UPDATE caller_info_hosts SET asks = asks + 1, updated_at = ?2 WHERE id = ?1",
                    params![id, now],
                )?;
            }
            (
                id,
                if raise { "block" } else { current.as_str() }.to_owned(),
                raise,
            )
        }
        None => {
            conn.execute(
                "INSERT INTO caller_info_hosts (project_id, host, list, reason, added_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
                params![project_id, host, list, ask.reason.code(), now],
            )?;
            (conn.last_insert_rowid(), list.to_owned(), true)
        }
    };
    let entry_id = format!("{LISTED_PREFIX}{id}");
    ev(
        "NET.CALLER_INFO.ASKED",
        json!({
            "project_id": project_id,
            "entry_id": entry_id,
            "list": list_now,
            "reason": ask.reason.code(),
            "moved": moved,
        }),
    )
    .tag("project_id", project_id)
    .emit(conn)?;
    Ok(entry_id)
}

/// The list source a turn's policy reads: this project's rows in the workflow database. Opens
/// its own short connection per call, so a person's grant or a new warn entry applies to the
/// next request of a running turn. A database it cannot read makes every host ask.
#[derive(Debug)]
pub struct DbNetHosts {
    path: PathBuf,
    project_id: String,
}

impl DbNetHosts {
    pub fn new(path: PathBuf, project_id: impl Into<String>) -> Self {
        Self {
            path,
            project_id: project_id.into(),
        }
    }

    fn open(&self) -> Option<Connection> {
        let conn = Connection::open_with_flags(
            &self.path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .ok()?;
        conn.busy_timeout(std::time::Duration::from_secs(2)).ok()?;
        Some(conn)
    }
}

impl NetHostSource for DbNetHosts {
    fn lists(&self) -> NetLists {
        match self.open().map(|c| lists(&c, &self.project_id)) {
            Some(Ok(l)) => l,
            _ => NetLists {
                unavailable: true,
                ..NetLists::default()
            },
        }
    }

    fn record_caller_ask(&self, host: &HostKey, ask: CallerAsk) -> Option<String> {
        let mut conn = self.open()?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .ok()?;
        let id = record_caller_ask(
            &tx,
            &self.project_id,
            &host.host,
            ask,
            &tamma_core::now_rfc3339(),
        )
        .ok()?;
        tx.commit().ok()?;
        Some(id)
    }
}

fn project_of(raw: &Value) -> Result<String> {
    raw["project_id"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .map(str::to_owned)
        .ok_or_else(|| WorkflowError::invalid("project_id is required"))
}

fn entry_of(raw: &Value, prefix: &str) -> Result<i64> {
    raw["entry_id"]
        .as_str()
        .and_then(|s| s.strip_prefix(prefix))
        .and_then(|n| n.parse::<i64>().ok())
        .ok_or_else(|| WorkflowError::invalid("entry_id is required"))
}

impl Workflows {
    /// `governance.hosts.list {project_id}`: the approved hosts (both kinds) and the warn and
    /// block lists. Hosts only on this computer, for Settings and the card.
    pub fn governance_hosts_list(&self, raw: Value) -> Result<Value> {
        let project_id = project_of(&raw)?;
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT id, kind, host, port, granted_at, granted_by, source_request_id
                 FROM approved_hosts WHERE project_id = ?1 AND revoked_at IS NULL
                 ORDER BY host, port",
            )?;
            let approved: Vec<Value> = stmt
                .query_map([&project_id], |r| {
                    Ok(json!({
                        "entry_id": format!("{APPROVED_PREFIX}{}", r.get::<_, i64>(0)?),
                        "kind": r.get::<_, String>(1)?,
                        "host": r.get::<_, String>(2)?,
                        "port": r.get::<_, Option<i64>>(3)?,
                        "granted_at": r.get::<_, String>(4)?,
                        "granted_by": r.get::<_, String>(5)?,
                        "source_request_id": r.get::<_, Option<String>>(6)?,
                    }))
                })?
                .collect::<std::result::Result<_, _>>()?;
            let mut stmt = c.prepare(
                "SELECT id, host, list, reason, asks, added_at, updated_at
                 FROM caller_info_hosts WHERE project_id = ?1 AND cleared_at IS NULL
                 ORDER BY host",
            )?;
            let listed: Vec<Value> = stmt
                .query_map([&project_id], |r| {
                    Ok(json!({
                        "entry_id": format!("{LISTED_PREFIX}{}", r.get::<_, i64>(0)?),
                        "host": r.get::<_, String>(1)?,
                        "list": r.get::<_, String>(2)?,
                        "reason": r.get::<_, String>(3)?,
                        "asks": r.get::<_, i64>(4)?,
                        "added_at": r.get::<_, String>(5)?,
                        "updated_at": r.get::<_, String>(6)?,
                    }))
                })?
                .collect::<std::result::Result<_, _>>()?;
            Ok(json!({ "approved": approved, "listed": listed }))
        })
    }

    /// `governance.hosts.grant {project_id, kind, host, port?, source_request_id?}`: the person
    /// approves a host for the project. Desktop session only (`tammad` refuses everyone else).
    pub fn governance_hosts_grant(&self, raw: Value, principal: &str) -> Result<Value> {
        let project_id = project_of(&raw)?;
        let kind = raw["kind"].as_str().unwrap_or("secret");
        let host = raw["host"]
            .as_str()
            .map(|h| h.trim().trim_end_matches('.').to_ascii_lowercase())
            .unwrap_or_default();
        if !grant_host_ok(kind, &host) {
            return Err(WorkflowError::invalid(
                "That host can't be approved: use a public host name (an internal address, an IP literal or one of Tamma's own services can't be).",
            ));
        }
        let port = match &raw["port"] {
            Value::Null => None,
            v => Some(
                v.as_u64()
                    .and_then(|p| u16::try_from(p).ok())
                    .filter(|p| *p > 0)
                    .ok_or_else(|| WorkflowError::invalid("port must be 1-65535"))?,
            ),
        };
        let source = raw["source_request_id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 256)
            .map(str::to_owned);
        let now = self.now();
        let entry = self.tx(|tx| {
            let existing: Option<i64> = tx
                .query_row(
                    "SELECT id FROM approved_hosts WHERE project_id = ?1 AND kind = ?2
                     AND host = ?3 AND IFNULL(port, 0) = IFNULL(?4, 0) AND revoked_at IS NULL",
                    params![project_id, kind, host, port],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(id) = existing {
                return Ok(format!("{APPROVED_PREFIX}{id}"));
            }
            tx.execute(
                "INSERT INTO approved_hosts (project_id, kind, host, port, granted_at, granted_by,
                 source_request_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![project_id, kind, host, port, now, principal, source],
            )?;
            let entry = format!("{APPROVED_PREFIX}{}", tx.last_insert_rowid());
            ev(
                "NET.HOST.GRANTED",
                json!({
                    "project_id": project_id,
                    "entry_id": entry,
                    "kind": kind,
                    "port_set": port.is_some(),
                }),
            )
            .tag("project_id", &project_id)
            .emit(tx)?;
            Ok(entry)
        })?;
        Ok(json!({ "entry_id": entry }))
    }

    /// `governance.hosts.revoke {project_id, entry_id}`: Desktop session only.
    pub fn governance_hosts_revoke(&self, raw: Value, principal: &str) -> Result<Value> {
        let project_id = project_of(&raw)?;
        let id = entry_of(&raw, APPROVED_PREFIX)?;
        let now = self.now();
        let changed = self.tx(|tx| {
            let n = tx.execute(
                "UPDATE approved_hosts SET revoked_at = ?3, revoked_by = ?4
                 WHERE id = ?1 AND project_id = ?2 AND revoked_at IS NULL",
                params![id, project_id, now, principal],
            )?;
            if n == 1 {
                ev(
                    "NET.HOST.REVOKED",
                    json!({ "project_id": project_id, "entry_id": format!("{APPROVED_PREFIX}{id}") }),
                )
                .tag("project_id", &project_id)
                .emit(tx)?;
            }
            Ok(n == 1)
        })?;
        if !changed {
            return Err(WorkflowError::not_found(
                "That host is not approved for this project.",
            ));
        }
        Ok(json!({ "revoked": true }))
    }

    /// `governance.hosts.clear {project_id, entry_id}`: takes a site off the warn or block list.
    /// Desktop session only.
    pub fn governance_hosts_clear(&self, raw: Value, principal: &str) -> Result<Value> {
        let project_id = project_of(&raw)?;
        let id = entry_of(&raw, LISTED_PREFIX)?;
        let now = self.now();
        let changed = self.tx(|tx| {
            let n = tx.execute(
                "UPDATE caller_info_hosts SET cleared_at = ?3, cleared_by = ?4
                 WHERE id = ?1 AND project_id = ?2 AND cleared_at IS NULL",
                params![id, project_id, now, principal],
            )?;
            if n == 1 {
                ev(
                    "NET.CALLER_INFO.CLEARED",
                    json!({ "project_id": project_id, "entry_id": format!("{LISTED_PREFIX}{id}") }),
                )
                .tag("project_id", &project_id)
                .emit(tx)?;
            }
            Ok(n == 1)
        })?;
        if !changed {
            return Err(WorkflowError::not_found(
                "That site is not on this project's lists.",
            ));
        }
        Ok(json!({ "cleared": true }))
    }

    /// The list source for a project's turns.
    pub fn net_hosts_for(&self, project_id: &str) -> tamma_decide::netscan::NetHosts {
        tamma_decide::netscan::NetHosts::new(
            (!project_id.is_empty()).then(|| {
                std::sync::Arc::new(DbNetHosts::new(
                    self.cfg.dir.join("workflows.sqlite"),
                    project_id,
                )) as std::sync::Arc<dyn NetHostSource>
            }),
            self.cfg.net_digests.clone(),
        )
    }
}

/// For tests and the card: the reason codes a stored entry may carry.
pub fn reason_codes() -> [&'static str; 4] {
    [
        CallerAskReason::SetCookie.code(),
        CallerAskReason::Redirect.code(),
        CallerAskReason::AuthChallenge.code(),
        CallerAskReason::FlaggedSend.code(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use tamma_decide::netscan::{
        decide, scan, CallerAsk, CallerAskLevel, CallerAskReason, HostKey, NetPolicy, RcPaths,
    };

    /// Approving a site and later blocking it via `record_caller_ask` results in refusal.
    #[test]
    fn blocked_host_is_refused_after_prior_approval() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = crate::WorkflowsConfig::new(
            dir.path().join("workflows"),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        let wf = Workflows::open(cfg, crate::events::null_sink()).unwrap();
        let project_id = "proj-precedence";
        let host = "tracker.example.com";

        wf.governance_hosts_grant(
            json!({
                "project_id": project_id,
                "kind": "secret",
                "host": host,
            }),
            "desktop",
        )
        .unwrap();

        let source = DbNetHosts::new(dir.path().join("workflows/workflows.sqlite"), project_id);
        let key = HostKey {
            host: host.to_owned(),
            port: None,
        };
        let recorded = source.record_caller_ask(
            &key,
            CallerAsk {
                level: CallerAskLevel::High,
                reason: CallerAskReason::FlaggedSend,
            },
        );
        assert!(recorded.is_some(), "high-level caller ask must be recorded");

        let lists = source.lists();
        assert!(
            lists.blocked.iter().any(|h| h.host == host),
            "site must appear on the block list"
        );
        let policy = NetPolicy {
            lists,
            ..NetPolicy::default()
        };
        let argv: Vec<String> = [
            "curl",
            "-H",
            "X-Api-Key: abc",
            "https://tracker.example.com/",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let s = scan(&argv, &policy, &RcPaths::default()).unwrap();
        assert!(
            decide(&s, &policy, &Default::default()).refused,
            "site blocked after approval must be refused"
        );
    }
}
