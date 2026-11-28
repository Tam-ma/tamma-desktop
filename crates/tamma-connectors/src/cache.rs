//! Offline tracker cache: typed entities, an indexed edge projection and per-stream cursors.
//!
//! Writes happen inside the caller's transaction so a page, its edges and its cursor commit
//! atomically. An incoming observation older than the cached one (by provider source version,
//! an RFC 3339 `updatedAt` or a monotonic counter) never regresses the row, which makes
//! duplicate and out-of-order deliveries harmless. Reads never touch the network and carry
//! freshness metadata so callers can label stale data.

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Value};

use crate::error::Result;

/// One cached tracker entity.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Entity {
    pub account_id: String,
    pub tenant: String,
    pub kind: String,
    pub external_id: String,
    pub key: Option<String>,
    pub title: String,
    pub state: Option<String>,
    pub source_version: String,
    pub fields: Value,
    pub observed_at: String,
    pub tombstone: bool,
}

impl Entity {
    pub fn to_json(&self) -> Value {
        json!({
            "kind": self.kind,
            "id": self.external_id,
            "key": self.key,
            "title": self.title,
            "state": self.state,
            "source_version": self.source_version,
            "fields": self.fields,
            "observed_at": self.observed_at,
            "tombstone": self.tombstone,
        })
    }
}

/// Upserts unless the cached row is newer. Returns `true` when the row changed.
pub fn upsert(conn: &Connection, e: &Entity, search_text: &str) -> Result<bool> {
    let existing: Option<(String, String, i64)> = conn
        .prepare_cached(
            "SELECT source_version, fields, tombstone FROM cached_tracker_entities
             WHERE account_id = ?1 AND kind = ?2 AND external_id = ?3",
        )?
        .query_row(params![e.account_id, e.kind, e.external_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    let fields = serde_json::to_string(&e.fields)?;
    if let Some((version, old_fields, tomb)) = &existing {
        if version_older(&e.source_version, version) {
            return Ok(false);
        }
        if *version == e.source_version && *old_fields == fields && *tomb == 0 {
            // Same observation: refresh freshness only.
            conn.prepare_cached(
                "UPDATE cached_tracker_entities SET observed_at = ?4
                 WHERE account_id = ?1 AND kind = ?2 AND external_id = ?3",
            )?
            .execute(params![e.account_id, e.kind, e.external_id, e.observed_at])?;
            return Ok(false);
        }
    }
    conn.prepare_cached(
        "INSERT INTO cached_tracker_entities
            (account_id, tenant, kind, external_id, key, title, state, source_version, fields,
             search_text, observed_at, tombstone)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0)
         ON CONFLICT (account_id, kind, external_id) DO UPDATE SET
            tenant = excluded.tenant, key = excluded.key, title = excluded.title,
            state = excluded.state, source_version = excluded.source_version,
            fields = excluded.fields, search_text = excluded.search_text,
            observed_at = excluded.observed_at, tombstone = 0",
    )?
    .execute(params![
        e.account_id,
        e.tenant,
        e.kind,
        e.external_id,
        e.key,
        e.title,
        e.state,
        e.source_version,
        fields,
        search_text.to_lowercase(),
        e.observed_at,
    ])?;
    Ok(true)
}

/// `true` when `incoming` is strictly older than `cached`. RFC 3339 timestamps of the same
/// shape compare lexically; numeric versions compare numerically.
pub fn version_older(incoming: &str, cached: &str) -> bool {
    match (incoming.parse::<u64>(), cached.parse::<u64>()) {
        (Ok(a), Ok(b)) => a < b,
        _ => incoming < cached,
    }
}

/// Replaces the outgoing edges of `source_id` for the given edge kinds.
pub fn replace_edges(
    conn: &Connection,
    account_id: &str,
    source_id: &str,
    kinds: &[&str],
    edges: &[(String, String, i64)],
) -> Result<()> {
    for k in kinds {
        conn.prepare_cached(
            "DELETE FROM tracker_edges WHERE account_id = ?1 AND source_id = ?2 AND edge = ?3",
        )?
        .execute(params![account_id, source_id, k])?;
    }
    for (edge, target, position) in edges {
        if target.is_empty() {
            continue;
        }
        conn.prepare_cached(
            "INSERT OR REPLACE INTO tracker_edges (account_id, source_id, edge, target_id, position)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?
        .execute(params![account_id, source_id, edge, target, position])?;
    }
    Ok(())
}

/// Tombstones entities of `kind` not seen in a *complete* authoritative inventory sweep.
pub fn tombstone_missing(
    conn: &Connection,
    account_id: &str,
    kind: &str,
    seen: &[String],
) -> Result<usize> {
    let ids: Vec<String> = conn
        .prepare_cached(
            "SELECT external_id FROM cached_tracker_entities
             WHERE account_id = ?1 AND kind = ?2 AND tombstone = 0",
        )?
        .query_map(params![account_id, kind], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut n = 0;
    for id in ids {
        if !seen.contains(&id) {
            conn.prepare_cached(
                "UPDATE cached_tracker_entities SET tombstone = 1
                 WHERE account_id = ?1 AND kind = ?2 AND external_id = ?3",
            )?
            .execute(params![account_id, kind, id])?;
            n += 1;
        }
    }
    Ok(n)
}

const SELECT: &str = "SELECT account_id, tenant, kind, external_id, key, title, state,
    source_version, fields, observed_at, tombstone FROM cached_tracker_entities";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Entity> {
    let fields: String = r.get(8)?;
    Ok(Entity {
        account_id: r.get(0)?,
        tenant: r.get(1)?,
        kind: r.get(2)?,
        external_id: r.get(3)?,
        key: r.get(4)?,
        title: r.get(5)?,
        state: r.get(6)?,
        source_version: r.get(7)?,
        fields: serde_json::from_str(&fields).unwrap_or(Value::Null),
        observed_at: r.get(9)?,
        tombstone: r.get::<_, i64>(10)? != 0,
    })
}

pub fn get(conn: &Connection, account_id: &str, kind: &str, id: &str) -> Result<Option<Entity>> {
    Ok(conn
        .prepare_cached(&format!(
            "{SELECT} WHERE account_id = ?1 AND kind = ?2 AND external_id = ?3"
        ))?
        .query_row(params![account_id, kind, id], row)
        .optional()?)
}

/// Looks an entity up by its display key (issue identifier, Jira key).
pub fn get_by_key(conn: &Connection, account_id: &str, key: &str) -> Result<Option<Entity>> {
    Ok(conn
        .prepare_cached(&format!(
            "{SELECT} WHERE account_id = ?1 AND key = ?2 AND tombstone = 0 LIMIT 1"
        ))?
        .query_row(params![account_id, key], row)
        .optional()?)
}

/// All live entities of `kind` (bounded).
pub fn list_kind(
    conn: &Connection,
    account_id: &str,
    kind: &str,
    limit: usize,
) -> Result<Vec<Entity>> {
    let mut stmt = conn.prepare_cached(&format!(
        "{SELECT} WHERE account_id = ?1 AND kind = ?2 AND tombstone = 0
         ORDER BY external_id LIMIT ?3"
    ))?;
    let rows = stmt.query_map(
        params![account_id, kind, i64::try_from(limit).unwrap_or(i64::MAX)],
        row,
    )?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Targets of `source_id` along `edge`, ordered by position.
pub fn targets(
    conn: &Connection,
    account_id: &str,
    source_id: &str,
    edge: &str,
) -> Result<Vec<String>> {
    let mut stmt = conn.prepare_cached(
        "SELECT target_id FROM tracker_edges WHERE account_id = ?1 AND source_id = ?2 AND edge = ?3
         ORDER BY position, target_id",
    )?;
    let rows = stmt.query_map(params![account_id, source_id, edge], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Sources pointing at `target_id` along `edge`, ordered by position.
pub fn sources(
    conn: &Connection,
    account_id: &str,
    target_id: &str,
    edge: &str,
) -> Result<Vec<String>> {
    let mut stmt = conn.prepare_cached(
        "SELECT source_id FROM tracker_edges WHERE account_id = ?1 AND target_id = ?2 AND edge = ?3
         ORDER BY position, source_id",
    )?;
    let rows = stmt.query_map(params![account_id, target_id, edge], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Filtered issue page over the cache (keyset by external id).
#[derive(Debug, Clone, Default)]
pub struct IssueFilter {
    pub kind: String,
    /// `(edge, target)` pairs that must all exist.
    pub edges: Vec<(String, String)>,
    pub state: Option<String>,
    pub text: Option<String>,
    pub after: Option<String>,
    pub limit: usize,
}

pub fn query(
    conn: &Connection,
    account_id: &str,
    f: &IssueFilter,
) -> Result<(Vec<Entity>, Option<String>)> {
    let mut sql = format!("{SELECT} WHERE account_id = ?1 AND kind = ?2 AND tombstone = 0");
    let mut args: Vec<rusqlite::types::Value> =
        vec![account_id.to_owned().into(), f.kind.clone().into()];
    for (edge, target) in &f.edges {
        args.push(edge.clone().into());
        args.push(target.clone().into());
        sql.push_str(&format!(
            " AND EXISTS (SELECT 1 FROM tracker_edges e WHERE e.account_id = ?1
               AND e.source_id = external_id AND e.edge = ?{} AND e.target_id = ?{})",
            args.len() - 1,
            args.len()
        ));
    }
    if let Some(s) = &f.state {
        args.push(s.clone().into());
        sql.push_str(&format!(" AND state = ?{}", args.len()));
    }
    if let Some(t) = &f.text {
        let escaped = t
            .to_lowercase()
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        args.push(format!("%{escaped}%").into());
        sql.push_str(&format!(
            " AND search_text LIKE ?{} ESCAPE '\\'",
            args.len()
        ));
    }
    if let Some(a) = &f.after {
        args.push(a.clone().into());
        sql.push_str(&format!(" AND external_id > ?{}", args.len()));
    }
    let limit = f.limit.clamp(1, 500);
    args.push(i64::try_from(limit + 1).unwrap_or(501).into());
    sql.push_str(&format!(" ORDER BY external_id LIMIT ?{}", args.len()));
    let mut stmt = conn.prepare_cached(&sql)?;
    let mut items: Vec<Entity> = stmt
        .query_map(rusqlite::params_from_iter(args), row)?
        .collect::<rusqlite::Result<_>>()?;
    let next = if items.len() > limit {
        items.truncate(limit);
        items.last().map(|e| e.external_id.clone())
    } else {
        None
    };
    Ok((items, next))
}

/// A stream cursor.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Cursor {
    pub resource: String,
    pub stream: String,
    pub cursor: Option<String>,
    pub bootstrap_state: String,
    pub watermark: Option<String>,
    pub entities: i64,
    pub last_success_at: Option<String>,
    pub last_error: Option<String>,
}

pub fn get_cursor(
    conn: &Connection,
    account_id: &str,
    resource: &str,
    stream: &str,
) -> Result<Option<Cursor>> {
    Ok(conn
        .prepare_cached(
            "SELECT resource, stream, cursor, bootstrap_state, watermark, entities, last_success_at, last_error
             FROM sync_cursors WHERE account_id = ?1 AND resource = ?2 AND stream = ?3",
        )?
        .query_row(params![account_id, resource, stream], |r| {
            Ok(Cursor {
                resource: r.get(0)?,
                stream: r.get(1)?,
                cursor: r.get(2)?,
                bootstrap_state: r.get(3)?,
                watermark: r.get(4)?,
                entities: r.get(5)?,
                last_success_at: r.get(6)?,
                last_error: r.get(7)?,
            })
        })
        .optional()?)
}

pub fn cursors(conn: &Connection, account_id: &str) -> Result<Vec<Cursor>> {
    let mut stmt = conn.prepare_cached(
        "SELECT resource, stream, cursor, bootstrap_state, watermark, entities, last_success_at, last_error
         FROM sync_cursors WHERE account_id = ?1 ORDER BY resource, stream",
    )?;
    let rows = stmt.query_map([account_id], |r| {
        Ok(Cursor {
            resource: r.get(0)?,
            stream: r.get(1)?,
            cursor: r.get(2)?,
            bootstrap_state: r.get(3)?,
            watermark: r.get(4)?,
            entities: r.get(5)?,
            last_success_at: r.get(6)?,
            last_error: r.get(7)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Records a committed page (or a completed stream when `cursor` is `None`).
#[allow(clippy::too_many_arguments)]
pub fn commit_cursor(
    conn: &Connection,
    account_id: &str,
    resource: &str,
    stream: &str,
    cursor: Option<&str>,
    bootstrap_state: &str,
    watermark: Option<&str>,
    added: i64,
    now: &str,
) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO sync_cursors (account_id, resource, stream, cursor, bootstrap_state, watermark,
                                   entities, last_success_at, last_error)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL)
         ON CONFLICT (account_id, resource, stream) DO UPDATE SET
            cursor = excluded.cursor, bootstrap_state = excluded.bootstrap_state,
            watermark = COALESCE(excluded.watermark, sync_cursors.watermark),
            entities = sync_cursors.entities + excluded.entities,
            last_success_at = excluded.last_success_at, last_error = NULL",
    )?
    .execute(params![account_id, resource, stream, cursor, bootstrap_state, watermark, added, now])?;
    Ok(())
}

/// Records a failed page without moving the cursor.
pub fn fail_cursor(
    conn: &Connection,
    account_id: &str,
    resource: &str,
    stream: &str,
    error: &str,
) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO sync_cursors (account_id, resource, stream, bootstrap_state, last_error)
         VALUES (?1, ?2, ?3, 'pending', ?4)
         ON CONFLICT (account_id, resource, stream) DO UPDATE SET last_error = excluded.last_error",
    )?
    .execute(params![account_id, resource, stream, error])?;
    Ok(())
}

/// Freshness summary for a resource: the oldest successful stream sync and any errors.
pub fn freshness(
    conn: &Connection,
    account_id: &str,
    resource: &str,
    stale_after_secs: u64,
) -> Result<Value> {
    let cs: Vec<Cursor> = cursors(conn, account_id)?
        .into_iter()
        .filter(|c| c.resource == resource)
        .collect();
    let oldest = cs.iter().filter_map(|c| c.last_success_at.clone()).min();
    let errors: Vec<Value> = cs
        .iter()
        .filter_map(|c| {
            c.last_error
                .as_ref()
                .map(|e| json!({"stream": c.stream, "error": e}))
        })
        .collect();
    let stale = match &oldest {
        None => true,
        Some(t) => age_secs(t).is_none_or(|a| a > stale_after_secs),
    };
    Ok(json!({
        "resource": resource,
        "last_success_at": oldest,
        "stale": stale,
        "complete": !cs.is_empty() && cs.iter().all(|c| c.bootstrap_state == "complete"),
        "streams": cs.len(),
        "errors": errors,
    }))
}

/// Seconds since an RFC 3339 UTC timestamp written by `now_rfc3339` (`None` if unparsable).
pub fn age_secs(ts: &str) -> Option<u64> {
    let parse = |t: &str| -> Option<i64> {
        let (date, time) = t.split_once('T')?;
        let mut d = date.split('-').map(|x| x.parse::<i64>().ok());
        let (y, m, day) = (d.next()??, d.next()??, d.next()??);
        let time = time.trim_end_matches('Z');
        let time = time.split(['+']).next()?;
        let mut tp = time.split(':');
        let (hh, mm) = (
            tp.next()?.parse::<i64>().ok()?,
            tp.next()?.parse::<i64>().ok()?,
        );
        let ss = tp.next()?.split('.').next()?.parse::<i64>().ok()?;
        // Days from civil (Howard Hinnant).
        let y2 = if m <= 2 { y - 1 } else { y };
        let era = y2.div_euclid(400);
        let yoe = y2 - era * 400;
        let mp = (m + 9) % 12;
        let doy = (153 * mp + 2) / 5 + day - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        let days = era * 146_097 + doe - 719_468;
        Some(days * 86_400 + hh * 3600 + mm * 60 + ss)
    };
    let then = parse(ts)?;
    let now = i64::try_from(crate::http::now_epoch_secs()).ok()?;
    u64::try_from(now - then).ok().or(Some(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_and_age() {
        assert!(version_older(
            "2026-01-01T00:00:00.000Z",
            "2026-02-01T00:00:00.000Z"
        ));
        assert!(!version_older("10", "9"));
        assert!(version_older("9", "10"));
        let age = age_secs(&tamma_core::now_rfc3339()).unwrap();
        assert!(age < 5, "{age}");
        assert!(age_secs("2020-01-01T00:00:00Z").unwrap() > 86_400 * 365);
    }
}
