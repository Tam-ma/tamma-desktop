//! Read paths: tag/type filtered keyset paging, cursor sync and snapshots.
//!
//! All functions take a connection that the caller has placed inside a read transaction, so the
//! head and the rows they return describe one consistent committed state.

use std::collections::BTreeSet;

use rusqlite::{types::Value, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use tamma_core::{EventFilter, EventType, Seq, StoredEvent, Tag, REPLAY_WINDOW};
use uuid::Uuid;

use crate::error::{Result, StoreError};
use crate::projection::{self, ProjectionRow, PROJECTIONS};
use crate::shred::{derive_scope, EventIdentity, Opener};

/// Default byte budget for one page of events: leaves headroom under the 1 MiB frame ceiling
/// for the JSON-RPC envelope.
pub const DEFAULT_PAGE_BYTE_BUDGET: usize = 768 * 1024;
/// Rows per projection table included in a compact snapshot.
pub const SNAPSHOT_ROWS_PER_TABLE: usize = 512;

/// `events.replay` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventQuery {
    #[serde(flatten)]
    pub filter: EventFilter,
    /// Exclusive lower bound.
    #[serde(default)]
    pub after_seq: Seq,
    /// Optional inclusive upper bound (pins a scrub session to a fixed head).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub through_seq: Option<Seq>,
    /// At most [`REPLAY_WINDOW`] (128).
    #[serde(default = "default_limit")]
    pub limit: usize,
}

fn default_limit() -> usize {
    REPLAY_WINDOW
}

impl EventQuery {
    pub fn after(after_seq: Seq) -> Self {
        EventQuery {
            filter: EventFilter::all(),
            after_seq,
            through_seq: None,
            limit: REPLAY_WINDOW,
        }
    }
}

/// One keyset page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventPage {
    pub events: Vec<StoredEvent>,
    /// Cursor to pass as the next `after_seq`.
    pub next_after_seq: Seq,
    pub has_more: bool,
    /// Committed head when the page was read.
    pub head: Seq,
}

/// Compact projected state at a fixed head.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub head: Seq,
    pub tables: Vec<SnapshotTable>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotTable {
    pub name: String,
    pub rows: Vec<ProjectionRow>,
    /// More rows exist; hydrate lazily through bounded pages.
    pub truncated: bool,
}

/// Result of a cursor sync.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum SyncResponse {
    /// Every matching event in `(after_seq, high_water]`, at most 128 of them.
    Delta {
        events: Vec<StoredEvent>,
        high_water: Seq,
    },
    /// The gap was too large (or the cursor invalid): replace local state with this snapshot.
    Snapshot {
        snapshot: Snapshot,
        high_water: Seq,
        reason: SnapshotReason,
    },
}

impl SyncResponse {
    pub fn high_water(&self) -> Seq {
        match self {
            SyncResponse::Delta { high_water, .. } | SyncResponse::Snapshot { high_water, .. } => {
                *high_water
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotReason {
    /// More than 128 matching events since the cursor.
    GapExceedsWindow,
    /// The matching events exceed the frame byte budget.
    GapExceedsBytes,
    /// The cursor is ahead of the committed head (foreign or restored store).
    CursorAhead,
    /// A project's or person's data was erased since the cursor: events the client already
    /// holds may now be erased, so it replaces its state.
    ScopeShredded,
}

/// Current committed head (`0` for an empty store).
pub fn head(conn: &Connection) -> Result<Seq> {
    let raw: Option<i64> = conn.query_row("SELECT MAX(seq) FROM dcb_events", [], |r| r.get(0))?;
    Ok(Seq::from_sql(raw.unwrap_or(0))?)
}

/// Builds `SELECT <cols> FROM ... WHERE <filter> AND seq > ? AND seq <= ? ORDER BY seq LIMIT ?`.
/// Tag filters drive from the `(tag_key, tag_value, seq)` index; remaining tags and types are
/// checked per candidate row.
fn filtered_sql(filter: &EventFilter, columns: &str, params: &mut Vec<Value>) -> String {
    let mut sql;
    let seq_col;
    let mut tags = filter.tags.iter();
    if let Some(first) = tags.next() {
        sql = format!(
            "SELECT {columns} FROM dcb_event_tags t0 JOIN dcb_events e ON e.seq = t0.seq \
             WHERE t0.tag_key = ? AND t0.tag_value = ?"
        );
        params.push(Value::Text(first.key.clone()));
        params.push(Value::Text(first.value.clone()));
        seq_col = "t0.seq";
        for (i, tag) in tags.enumerate() {
            let alias = format!("t{}", i + 1);
            sql.push_str(&format!(
                " AND EXISTS (SELECT 1 FROM dcb_event_tags {alias} WHERE {alias}.seq = t0.seq \
                 AND {alias}.tag_key = ? AND {alias}.tag_value = ?)"
            ));
            params.push(Value::Text(tag.key.clone()));
            params.push(Value::Text(tag.value.clone()));
        }
    } else {
        sql = format!("SELECT {columns} FROM dcb_events e WHERE 1 = 1");
        seq_col = "e.seq";
    }
    if !filter.types.is_empty() {
        let marks = vec!["?"; filter.types.len()].join(", ");
        sql.push_str(&format!(" AND e.type IN ({marks})"));
        params.extend(filter.types.iter().map(|t| Value::Text(t.to_string())));
    }
    sql.push_str(&format!(
        " AND {seq_col} > ? AND {seq_col} <= ? ORDER BY {seq_col} LIMIT ?"
    ));
    sql
}

const EVENT_COLUMNS: &str = "e.seq, e.event_id, e.type, e.schema_version, e.recorded_at, \
                             e.correlation_id, e.causation_id, e.command_id, e.payload, \
                             e.principal_id";

fn parse_uuid(raw: String) -> Result<Uuid> {
    Uuid::parse_str(&raw).map_err(|_| StoreError::Corrupt(format!("bad uuid `{raw}`")))
}

pub(crate) fn load_tags(conn: &Connection, seq: Seq) -> Result<Vec<Tag>> {
    let mut stmt = conn.prepare_cached(
        "SELECT tag_key, tag_value FROM dcb_event_tags WHERE seq = ?1 ORDER BY tag_key, tag_value",
    )?;
    let rows = stmt.query_map([seq.as_sql()], |r| {
        Ok(Tag {
            key: r.get(0)?,
            value: r.get(1)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Reads one event row, opening a sealed payload (or returning its erased tombstone).
fn row_to_event(
    conn: &Connection,
    row: &rusqlite::Row<'_>,
    opener: &mut Opener<'_>,
) -> Result<StoredEvent> {
    let seq = Seq::from_sql(row.get(0)?)?;
    let event_id = parse_uuid(row.get(1)?)?;
    let event_type = EventType::parse(&row.get::<_, String>(2)?)?;
    let schema_version: i64 = row.get(3)?;
    let schema_version = u32::try_from(schema_version)
        .map_err(|_| StoreError::Corrupt(format!("schema_version {schema_version}")))?;
    let stored: serde_json::Value = serde_json::from_str(&row.get::<_, String>(8)?)?;
    let principal: Option<String> = row.get(9)?;
    let tags = load_tags(conn, seq)?;
    let payload = opener.open(
        conn,
        &EventIdentity {
            event_id,
            event_type: &event_type,
            schema_version,
            tags: &tags,
            principal: principal.as_deref(),
        },
        stored,
    )?;
    Ok(StoredEvent {
        seq,
        event_id,
        event_type,
        schema_version,
        recorded_at: row.get(4)?,
        correlation_id: parse_uuid(row.get(5)?)?,
        causation_id: row
            .get::<_, Option<String>>(6)?
            .map(parse_uuid)
            .transpose()?,
        command_id: row
            .get::<_, Option<String>>(7)?
            .map(parse_uuid)
            .transpose()?,
        payload,
        tags,
    })
}

/// The events that belong to one scope (see [`events_in_scope`]).
pub(crate) struct ScopeEvents {
    /// Sealed under the scope, under any of its keys.
    pub sealed: BTreeSet<i64>,
    /// Of those, sealed under the scope's current key.
    pub sealed_under_active: u64,
    /// Plaintext written before sealing existed that derives to the scope.
    pub legacy: BTreeSet<i64>,
}

/// Events that belong to the scope `hash`. Scans the whole log; only an erase runs it.
pub(crate) fn events_in_scope(
    conn: &Connection,
    hash: &str,
    active_key: Option<&str>,
) -> Result<ScopeEvents> {
    let mut stmt = conn.prepare(
        "SELECT seq, type, principal_id,
                json_extract(payload, '$.__tamma_sealed.scope'),
                json_extract(payload, '$.__tamma_sealed.kid'),
                CASE WHEN json_extract(payload, '$.__tamma_sealed') IS NULL THEN payload END
         FROM dcb_events ORDER BY seq",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = ScopeEvents {
        sealed: BTreeSet::new(),
        sealed_under_active: 0,
        legacy: BTreeSet::new(),
    };
    while let Some(row) = rows.next()? {
        let seq: i64 = row.get(0)?;
        if let Some(scope) = row.get::<_, Option<String>>(3)? {
            if scope == hash {
                out.sealed.insert(seq);
                if active_key.is_some() && row.get::<_, Option<String>>(4)?.as_deref() == active_key
                {
                    out.sealed_under_active += 1;
                }
            }
            continue;
        }
        let Some(text) = row.get::<_, Option<String>>(5)? else {
            continue;
        };
        let event_type = EventType::parse(&row.get::<_, String>(1)?)?;
        let principal: Option<String> = row.get(2)?;
        let payload: serde_json::Value = serde_json::from_str(&text)?;
        let tags = load_tags(conn, Seq::from_sql(seq)?)?;
        if derive_scope(&event_type, &tags, &payload, principal.as_deref())
            .is_some_and(|s| s.hash() == hash)
        {
            out.legacy.insert(seq);
        }
    }
    Ok(out)
}

/// Matching events in `(after, through]`, at most `limit`, with payloads opened.
pub(crate) fn matching_events(
    conn: &Connection,
    filter: &EventFilter,
    after: Seq,
    through: Seq,
    limit: usize,
    opener: &mut Opener<'_>,
) -> Result<Vec<StoredEvent>> {
    let mut params = Vec::new();
    let sql = filtered_sql(filter, EVENT_COLUMNS, &mut params);
    params.push(Value::Integer(after.as_sql()));
    params.push(Value::Integer(through.as_sql()));
    params.push(Value::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
    let mut stmt = conn.prepare_cached(&sql)?;
    let mut rows = stmt.query(rusqlite::params_from_iter(params))?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(row_to_event(conn, row, opener)?);
    }
    Ok(out)
}

/// First matching seq in `(after, through]`, used by DCB boundary checks.
pub fn first_match(
    conn: &Connection,
    filter: &EventFilter,
    after: Seq,
    through: Seq,
) -> Result<Option<Seq>> {
    let mut params = Vec::new();
    let sql = filtered_sql(filter, "e.seq", &mut params);
    params.push(Value::Integer(after.as_sql()));
    params.push(Value::Integer(through.as_sql()));
    params.push(Value::Integer(1));
    let seq: Option<i64> = conn
        .prepare_cached(&sql)?
        .query_row(rusqlite::params_from_iter(params), |r| r.get(0))
        .optional()?;
    Ok(seq.map(Seq::from_sql).transpose()?)
}

/// Count of matching events in `(after, through]`, capped at `cap`.
pub fn count_matching(
    conn: &Connection,
    filter: &EventFilter,
    after: Seq,
    through: Seq,
    cap: usize,
) -> Result<usize> {
    let mut params = Vec::new();
    let inner = filtered_sql(filter, "e.seq", &mut params);
    params.push(Value::Integer(after.as_sql()));
    params.push(Value::Integer(through.as_sql()));
    params.push(Value::Integer(i64::try_from(cap).unwrap_or(i64::MAX)));
    let sql = format!("SELECT COUNT(*) FROM ({inner})");
    let n: i64 = conn
        .prepare_cached(&sql)?
        .query_row(rusqlite::params_from_iter(params), |r| r.get(0))?;
    Ok(usize::try_from(n).unwrap_or(0))
}

fn encoded_len(event: &StoredEvent) -> Result<usize> {
    Ok(serde_json::to_vec(event)?.len())
}

/// Keyset page bounded by `query.limit` (≤ 128) and `byte_budget`.
pub(crate) fn read_page(
    conn: &Connection,
    query: &EventQuery,
    byte_budget: usize,
    opener: &mut Opener<'_>,
) -> Result<EventPage> {
    query.filter.validate()?;
    let limit = query.limit.clamp(1, REPLAY_WINDOW);
    let head = head(conn)?;
    let through = query.through_seq.map_or(head, |t| t.min(head));
    if query.after_seq >= through {
        return Ok(EventPage {
            events: Vec::new(),
            next_after_seq: query.after_seq.max(through),
            has_more: false,
            head,
        });
    }
    let mut candidates = matching_events(
        conn,
        &query.filter,
        query.after_seq,
        through,
        limit + 1,
        opener,
    )?;
    let mut has_more = candidates.len() > limit;
    candidates.truncate(limit);
    let mut events = Vec::with_capacity(candidates.len());
    let mut bytes = 0usize;
    for event in candidates {
        let size = encoded_len(&event)?;
        if !events.is_empty() && bytes + size > byte_budget {
            has_more = true;
            break;
        }
        bytes += size;
        events.push(event);
    }
    // When the page is complete the cursor jumps to `through`, so filtered readers advance past
    // non-matching events instead of rescanning them.
    let next_after_seq = if has_more {
        events.last().map_or(query.after_seq, |e| e.seq)
    } else {
        through
    };
    Ok(EventPage {
        events,
        next_after_seq,
        has_more,
        head,
    })
}

/// Projected state at the connection's current head.
pub fn snapshot(conn: &Connection, rows_per_table: usize) -> Result<Snapshot> {
    let head = head(conn)?;
    snapshot_at(conn, head, rows_per_table)
}

pub(crate) fn snapshot_at(conn: &Connection, head: Seq, rows_per_table: usize) -> Result<Snapshot> {
    let mut tables = Vec::with_capacity(PROJECTIONS.len());
    for spec in PROJECTIONS {
        let (rows, truncated) = projection::read_table(conn, spec, rows_per_table)?;
        tables.push(SnapshotTable {
            name: spec.table.to_owned(),
            rows,
            truncated,
        });
    }
    Ok(Snapshot { head, tables })
}

/// Cursor sync: a delta of ≤ 128 matching events within `byte_budget`, otherwise a snapshot.
pub(crate) fn sync(
    conn: &Connection,
    filter: &EventFilter,
    after_seq: Seq,
    byte_budget: usize,
    opener: &mut Opener<'_>,
) -> Result<SyncResponse> {
    filter.validate()?;
    let head = head(conn)?;
    let snapshot_with = |reason| -> Result<SyncResponse> {
        Ok(SyncResponse::Snapshot {
            snapshot: snapshot_at(conn, head, SNAPSHOT_ROWS_PER_TABLE)?,
            high_water: head,
            reason,
        })
    };
    if after_seq > head {
        return snapshot_with(SnapshotReason::CursorAhead);
    }
    if after_seq > Seq::ZERO {
        let shredded = EventFilter {
            types: vec![EventType::parse(crate::shred::SHREDDED_EVENT)?],
            tags: Vec::new(),
        };
        if first_match(conn, &shredded, after_seq, head)?.is_some() {
            return snapshot_with(SnapshotReason::ScopeShredded);
        }
    }
    if count_matching(conn, filter, after_seq, head, REPLAY_WINDOW + 1)? > REPLAY_WINDOW {
        return snapshot_with(SnapshotReason::GapExceedsWindow);
    }
    let events = matching_events(conn, filter, after_seq, head, REPLAY_WINDOW, opener)?;
    let mut bytes = 0usize;
    for event in &events {
        bytes += encoded_len(event)?;
        if bytes > byte_budget {
            return snapshot_with(SnapshotReason::GapExceedsBytes);
        }
    }
    Ok(SyncResponse::Delta {
        events,
        high_water: head,
    })
}
