//! A project's remembered approval decisions ([`tamma_decide::approval_memory`]).
//!
//! * `approval_memory`: one row per remembered shape, per project and per source. A person's
//!   row is written only from their "Always allow / Always refuse this in this project" answer
//!   on an approval card (`provider.turn.approval.respond`, Desktop session only); the
//!   Orchestrator's rows carry `source = 'orchestrator'` and never answer an ask that goes to
//!   the person. Each row keeps who decided, when, and the approval request it answered.
//! * Removing an entry keeps the row (`removed_at`, `removed_by`), so the history stays, and
//!   records `APPROVAL.MEMORY.REMOVED`. Only the person removes (`governance.memory.remove`,
//!   Desktop session only). A new decision for the same shape and source replaces the old
//!   one the same way (`removed_by = 'replaced'`).
//!
//! The shape is value-free (programs, subcommands, option names, argument kinds). Events carry
//! the entry id, the project, the decision, the source and the action id only: never the shape
//! or the request id, which stay in this table.

use std::path::PathBuf;

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use tamma_decide::approval_memory::{
    ApprovalMemory, ApprovalMemorySource, MemoryDecision, MemorySource, NewMemory, Remembered,
};

use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::service::Workflows;

/// Schema 16.
pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS approval_memory (
    id INTEGER PRIMARY KEY,
    project_id TEXT NOT NULL,
    shape_key TEXT NOT NULL,
    shape TEXT NOT NULL,
    action_id TEXT NOT NULL,
    decision TEXT NOT NULL CHECK (decision IN ('allow', 'deny')),
    source TEXT NOT NULL CHECK (source IN ('person', 'orchestrator')),
    decided_by TEXT NOT NULL,
    decided_at TEXT NOT NULL,
    source_request_id TEXT,
    removed_at TEXT,
    removed_by TEXT
);
CREATE UNIQUE INDEX IF NOT EXISTS approval_memory_active
    ON approval_memory (project_id, shape_key, source) WHERE removed_at IS NULL;
";

const PREFIX: &str = "am-";

/// Who removed an entry that a newer decision for the same shape replaced.
const REPLACED: &str = "replaced";

fn entry_id(id: i64) -> String {
    format!("{PREFIX}{id}")
}

/// The active entry for `key` from the first of `sources` that has one.
pub fn lookup(
    conn: &Connection,
    project_id: &str,
    key: &str,
    sources: &[MemorySource],
) -> Result<Option<Remembered>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, decision FROM approval_memory
         WHERE project_id = ?1 AND shape_key = ?2 AND source = ?3 AND removed_at IS NULL",
    )?;
    for source in sources {
        let row: Option<(i64, String)> = stmt
            .query_row(params![project_id, key, source.as_str()], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        if let Some((id, decision)) = row {
            let decision = MemoryDecision::parse(&decision)
                .ok_or_else(|| WorkflowError::internal("unreadable remembered decision"))?;
            return Ok(Some(Remembered {
                entry_id: entry_id(id),
                decision,
                source: *source,
            }));
        }
    }
    Ok(None)
}

/// Keeps `entry` for the project, replacing that source's earlier entry for the same shape.
/// The same decision again keeps the earlier entry. Returns the active entry's id.
pub fn remember(
    conn: &Connection,
    project_id: &str,
    entry: &NewMemory<'_>,
    now: &str,
) -> Result<String> {
    let existing: Option<(i64, String)> = conn
        .query_row(
            "SELECT id, decision FROM approval_memory
             WHERE project_id = ?1 AND shape_key = ?2 AND source = ?3 AND removed_at IS NULL",
            params![project_id, entry.key.key, entry.source.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((id, decision)) = existing {
        if decision == entry.decision.as_str() {
            return Ok(entry_id(id));
        }
        conn.execute(
            "UPDATE approval_memory SET removed_at = ?2, removed_by = ?3 WHERE id = ?1",
            params![id, now, REPLACED],
        )?;
        removed_event(conn, project_id, id, REPLACED)?;
    }
    conn.execute(
        "INSERT INTO approval_memory (project_id, shape_key, shape, action_id, decision, source,
         decided_by, decided_at, source_request_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            project_id,
            entry.key.key,
            entry.key.shape,
            entry.key.action_id,
            entry.decision.as_str(),
            entry.source.as_str(),
            entry.decided_by,
            now,
            entry.source_request_id,
        ],
    )?;
    let id = entry_id(conn.last_insert_rowid());
    ev(
        "APPROVAL.MEMORY.REMEMBERED",
        json!({
            "project_id": project_id,
            "entry_id": id,
            "decision": entry.decision.as_str(),
            "source": entry.source.as_str(),
            "action_id": entry.key.action_id,
        }),
    )
    .tag("project_id", project_id)
    .emit(conn)?;
    Ok(id)
}

fn removed_event(conn: &Connection, project_id: &str, id: i64, by: &str) -> Result<()> {
    ev(
        "APPROVAL.MEMORY.REMOVED",
        json!({
            "project_id": project_id,
            "entry_id": entry_id(id),
            "reason": if by == REPLACED { "replaced" } else { "removed" },
        }),
    )
    .tag("project_id", project_id)
    .emit(conn)?;
    Ok(())
}

/// The memory source a turn's policy reads: this project's rows in the workflow database.
/// Opens its own short connection per call, so a new or removed entry applies to the next
/// request of a running turn. A database it cannot read answers nothing: every ask asks.
#[derive(Debug)]
pub struct DbApprovalMemory {
    path: PathBuf,
    project_id: String,
}

impl DbApprovalMemory {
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

impl ApprovalMemorySource for DbApprovalMemory {
    fn lookup(&self, key: &str, sources: &[MemorySource]) -> Option<Remembered> {
        lookup(&self.open()?, &self.project_id, key, sources).ok()?
    }

    fn remember(&self, entry: &NewMemory<'_>) -> Option<String> {
        let mut conn = self.open()?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .ok()?;
        let id = remember(&tx, &self.project_id, entry, &tamma_core::now_rfc3339()).ok()?;
        tx.commit().ok()?;
        Some(id)
    }
}

fn entry_of(raw: &Value) -> Result<i64> {
    raw["entry_id"]
        .as_str()
        .and_then(|s| s.strip_prefix(PREFIX))
        .and_then(|n| n.parse::<i64>().ok())
        .ok_or_else(|| WorkflowError::invalid("entry_id is required"))
}

impl Workflows {
    /// `governance.memory.list {project_id?}`: every active remembered decision, of one project
    /// or of all of them. Desktop session only.
    pub fn governance_memory_list(&self, raw: Value) -> Result<Value> {
        let project = match &raw["project_id"] {
            Value::Null => None,
            v => Some(
                v.as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 256)
                    .ok_or_else(|| WorkflowError::invalid("project_id must be a project id"))?
                    .to_owned(),
            ),
        };
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT id, project_id, shape, action_id, decision, source, decided_by,
                        decided_at, source_request_id
                 FROM approval_memory
                 WHERE removed_at IS NULL AND (?1 IS NULL OR project_id = ?1)
                 ORDER BY project_id, decided_at DESC, id DESC",
            )?;
            let entries: Vec<Value> = stmt
                .query_map([&project], |r| {
                    Ok(json!({
                        "entry_id": entry_id(r.get(0)?),
                        "project_id": r.get::<_, String>(1)?,
                        "shape": r.get::<_, String>(2)?,
                        "action_id": r.get::<_, String>(3)?,
                        "decision": r.get::<_, String>(4)?,
                        "source": r.get::<_, String>(5)?,
                        "decided_by": r.get::<_, String>(6)?,
                        "decided_at": r.get::<_, String>(7)?,
                        "source_request_id": r.get::<_, Option<String>>(8)?,
                    }))
                })?
                .collect::<std::result::Result<_, _>>()?;
            Ok(json!({ "entries": entries }))
        })
    }

    /// `governance.memory.remove {entry_id}`: the person removes a remembered decision; the
    /// next request of that shape asks again. Desktop session only.
    pub fn governance_memory_remove(&self, raw: Value, principal: &str) -> Result<Value> {
        let id = entry_of(&raw)?;
        let now = self.now();
        let removed = self.tx(|tx| {
            let project: Option<String> = tx
                .query_row(
                    "SELECT project_id FROM approval_memory WHERE id = ?1 AND removed_at IS NULL",
                    [id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(project) = project else {
                return Ok(false);
            };
            tx.execute(
                "UPDATE approval_memory SET removed_at = ?2, removed_by = ?3 WHERE id = ?1",
                params![id, now, principal],
            )?;
            removed_event(tx, &project, id, principal)?;
            Ok(true)
        })?;
        if !removed {
            return Err(WorkflowError::not_found(
                "That remembered decision is not there any more.",
            ));
        }
        Ok(json!({ "removed": true }))
    }

    /// The remembered decisions a project's turns read. No project: nothing is remembered.
    pub fn approval_memory_for(&self, project_id: &str) -> ApprovalMemory {
        ApprovalMemory::new((!project_id.is_empty()).then(|| {
            std::sync::Arc::new(DbApprovalMemory::new(
                self.cfg.dir.join("workflows.sqlite"),
                project_id,
            )) as std::sync::Arc<dyn ApprovalMemorySource>
        }))
    }
}
