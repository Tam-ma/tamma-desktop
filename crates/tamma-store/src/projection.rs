//! Pure, versioned CQRS reducers.
//!
//! Each `AGGREGATE` with a read model maps to one projection table keyed by an id taken from the
//! event payload. A reducer folds an event by RFC 7396 merge-patching the payload into the row's
//! `state` and deriving `status`. Reducers read only the persisted event (including its recorded
//! timestamp) — never the clock or any I/O — so replaying history reproduces live rows exactly.
//!
//! Reducers run inside the writer's append transaction: a reducer error rolls back the events,
//! projections and receipt together.

use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use tamma_core::StoredEvent;

use crate::error::{Result, StoreError};

/// Bumped whenever reducer semantics change; recorded per projection cursor.
pub const REDUCER_VERSION: u32 = 1;

/// One projection table definition.
#[derive(Debug, Clone, Copy)]
pub struct ProjectionSpec {
    /// Event `AGGREGATE` segment this projection folds.
    pub aggregate: &'static str,
    pub table: &'static str,
    /// Primary-key column, also the payload field holding the aggregate id.
    pub id_column: &'static str,
    /// Highest event schema version this reducer understands.
    pub max_schema_version: u32,
}

/// The materialized read models.
pub const PROJECTIONS: &[ProjectionSpec] = &[
    spec("PROJECT", "projects", "project_id"),
    spec("WORKFLOW", "workflows", "workflow_id"),
    spec("DOCUMENT", "documents", "document_id"),
    spec("TASK", "tasks_inbox", "task_id"),
    spec("PROVIDER", "provider_instances", "provider_instance_id"),
    spec("USAGE", "usage_windows", "window_id"),
    spec("APPROVAL", "approvals", "approval_id"),
    spec("DEVICE", "paired_devices", "device_id"),
];

const fn spec(
    aggregate: &'static str,
    table: &'static str,
    id_column: &'static str,
) -> ProjectionSpec {
    ProjectionSpec {
        aggregate,
        table,
        id_column,
        max_schema_version: 1,
    }
}

pub fn spec_for(aggregate: &str) -> Option<&'static ProjectionSpec> {
    PROJECTIONS.iter().find(|s| s.aggregate == aggregate)
}

/// Folds one committed event into its projection (no-op for aggregates without a read model).
pub fn apply(conn: &Connection, event: &StoredEvent) -> Result<()> {
    let Some(spec) = spec_for(event.event_type.aggregate()) else {
        return Ok(());
    };
    // An erased event contributes nothing, exactly as if its scope had never written it.
    if crate::shred::is_erased(&event.payload) {
        return Ok(());
    }
    if event.schema_version > spec.max_schema_version {
        return Err(StoreError::UnsupportedSchema {
            event_type: event.event_type.to_string(),
            version: event.schema_version,
        });
    }
    let reject = |reason: String| StoreError::Reducer {
        event_type: event.event_type.to_string(),
        seq: event.seq,
        reason,
    };
    let payload = event
        .payload
        .as_object()
        .ok_or_else(|| reject("payload must be an object".into()))?;
    let id = payload
        .get(spec.id_column)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or_else(|| reject(format!("payload requires a non-empty `{}`", spec.id_column)))?;
    let status = match payload.get("status") {
        Some(serde_json::Value::String(s)) if !s.is_empty() && s.len() <= 64 => s.clone(),
        Some(_) => return Err(reject("`status` must be a short string".into())),
        None => format!(
            "{}_{}",
            event.event_type.action().to_ascii_lowercase(),
            event.event_type.status().to_ascii_lowercase()
        ),
    };
    let state = serde_json::to_string(&event.payload)?;
    let seq = event.seq.as_sql();
    // A provider account registered under a name a removed account used is a new account:
    // its row starts over instead of merging onto the old one's state.
    let starts_over = spec.aggregate == "PROVIDER"
        && event.event_type.action() == "ACCOUNT"
        && event.event_type.status() == "REGISTERED";
    let (state_update, created_update) = if starts_over {
        ("excluded.state", "excluded.created_seq")
    } else {
        (
            "json_patch({table}.state, excluded.state)",
            "{table}.created_seq",
        )
    };
    let sql = format!(
        "INSERT INTO {{table}} ({{id}}, status, state, created_seq, last_seq, updated_at)
         VALUES (?1, ?2, json(?3), ?4, ?4, ?5)
         ON CONFLICT ({{id}}) DO UPDATE SET
             status = excluded.status,
             state = {state_update},
             created_seq = {created_update},
             last_seq = excluded.last_seq,
             updated_at = excluded.updated_at"
    )
    .replace("{table}", spec.table)
    .replace("{id}", spec.id_column);
    conn.prepare_cached(&sql)?
        .execute(params![id, status, state, seq, event.recorded_at])?;
    conn.prepare_cached(
        "INSERT INTO projection_cursors (name, reducer_version, last_seq) VALUES (?1, ?2, ?3)
         ON CONFLICT (name) DO UPDATE SET reducer_version = excluded.reducer_version,
                                          last_seq = excluded.last_seq",
    )?
    .execute(params![spec.table, REDUCER_VERSION, seq])?;
    Ok(())
}

/// One projected row in a snapshot.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ProjectionRow {
    pub id: String,
    pub status: String,
    pub state: serde_json::Value,
    pub created_seq: tamma_core::Seq,
    pub last_seq: tamma_core::Seq,
    pub updated_at: String,
}

pub(crate) fn read_row(
    conn: &Connection,
    spec: &ProjectionSpec,
    id: &str,
) -> Result<Option<ProjectionRow>> {
    let sql = format!(
        "SELECT {id}, status, state, created_seq, last_seq, updated_at FROM {table} WHERE {id} = ?1",
        id = spec.id_column,
        table = spec.table
    );
    let row = conn
        .query_row(&sql, [id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, String>(5)?,
            ))
        })
        .optional()?;
    row.map(|(id, status, state, created_seq, last_seq, updated_at)| {
        Ok(ProjectionRow {
            id,
            status,
            state: serde_json::from_str(&state)?,
            created_seq: tamma_core::Seq::from_sql(created_seq)?,
            last_seq: tamma_core::Seq::from_sql(last_seq)?,
            updated_at,
        })
    })
    .transpose()
}

/// Reads up to `limit` rows of one projection ordered by id. Returns `(rows, truncated)`.
pub fn read_table(
    conn: &Connection,
    spec: &ProjectionSpec,
    limit: usize,
) -> Result<(Vec<ProjectionRow>, bool)> {
    let sql = format!(
        "SELECT {id}, status, state, created_seq, last_seq, updated_at FROM {table}
         ORDER BY {id} LIMIT ?1",
        id = spec.id_column,
        table = spec.table
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let fetch = i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX);
    let mut rows = stmt.query([fetch])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let state: String = r.get(2)?;
        out.push(ProjectionRow {
            id: r.get(0)?,
            status: r.get(1)?,
            state: serde_json::from_str(&state)?,
            created_seq: tamma_core::Seq::from_sql(r.get(3)?)?,
            last_seq: tamma_core::Seq::from_sql(r.get(4)?)?,
            updated_at: r.get(5)?,
        });
    }
    let truncated = out.len() > limit;
    out.truncate(limit);
    Ok((out, truncated))
}

/// Order-stable SHA-256 over every projection row; used to prove replay parity.
pub fn digest(conn: &Connection) -> Result<String> {
    let mut hasher = Sha256::new();
    for spec in PROJECTIONS {
        hasher.update(spec.table.as_bytes());
        let (rows, _) = read_table(conn, spec, usize::MAX >> 1)?;
        for row in rows {
            hasher.update(serde_json::to_vec(&row)?);
        }
    }
    Ok(hex::encode(hasher.finalize()))
}

#[cfg(test)]
#[path = "../tests/unit/projection_schema.rs"]
mod projection_schema;
