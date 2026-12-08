//! DCB event production through a transactional outbox.
//!
//! Cache rows, receipts and their events commit in the **same** SQLite transaction; the daemon
//! drains `event_outbox` into `tamma-store` in commit order, using each row's UUIDv7 key as
//! the store `command_id`, so redelivery after a crash replays the store receipt instead of
//! appending a duplicate.
//!
//! Payload contract (validated by `tests/event_contract.rs` against a real `tamma-store`):
//! * `TASK.ISSUE.SYNCED` carries the store reducer key `task_id` plus the camelCase fields the
//!   desktop `PROJECTED_TYPES` reader expects (`taskId`, `title`, `status` ∈
//!   backlog/todo/in_progress/in_review/done, `priority` ∈ urgent/high/medium/low/none,
//!   `milestoneId`, `projectId`, `source` ∈ linear/github/jira, `url`, `assignee`, `labels`);
//! * every other connector event (`CONNECTOR.*`, `BRANCH_STACK.*`, `PR.*`, `CI.*`,
//!   `TRACKER.*`) uses an aggregate without a store read model, so it can never be rejected by
//!   a reducer;
//! * payloads never contain JSON `null` (RFC 7396 merge-patch would delete projected fields)
//!   and never contain credentials, signed URLs or raw logs.

use std::sync::Arc;

use rusqlite::{params, types::Type, Connection};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::error::Result;

/// One event leaving the connector runtime.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectorEvent {
    /// Stable idempotency key (UUIDv7) — reused as the store `command_id`.
    pub key: Uuid,
    pub event_type: String,
    pub payload: Value,
    pub tags: Vec<(String, String)>,
}

/// Receives committed outbox events in order. An `Err` stops the drain; the event is retried
/// on the next flush.
pub type EventSink = Arc<dyn Fn(&ConnectorEvent) -> std::result::Result<(), String> + Send + Sync>;

/// A sink that drops everything (tools without a store).
pub fn null_sink() -> EventSink {
    Arc::new(|_| Ok(()))
}

/// Store principal for connector-runtime appends.
pub const STORE_PRINCIPAL: &str = "tammad.connectors";

/// Converts an outbox event into an idempotent store append.
pub fn store_request(
    e: &ConnectorEvent,
) -> std::result::Result<tamma_store::AppendRequest, String> {
    use tamma_core::{CommandId, EventType, NewEvent, PrincipalId, RequestDigest};
    let ty = EventType::parse(&e.event_type).map_err(|err| err.to_string())?;
    let mut event = NewEvent::new(ty, e.payload.clone());
    for (k, v) in &e.tags {
        event = event.with_tag(k, v).map_err(|err| err.to_string())?;
    }
    let digest = RequestDigest::compute(
        "connector.event",
        &serde_json::json!({"type": e.event_type, "payload": e.payload, "tags": e.tags}),
    );
    let mut req = tamma_store::AppendRequest::events(vec![event]);
    req.command = Some(tamma_store::CommandIdentity {
        principal: PrincipalId::new(STORE_PRINCIPAL).expect("static STORE_PRINCIPAL is valid"),
        command_id: CommandId::from_uuid(e.key).map_err(|err| err.to_string())?,
        digest,
    });
    Ok(req)
}

/// The daemon sink: appends each outbox event to the DCB store. Transient store failures are
/// retried on the next flush; an event the store rejects as invalid is logged and skipped so a
/// single bad row can never wedge the outbox.
pub fn store_sink(store: tamma_store::Store) -> EventSink {
    Arc::new(move |e: &ConnectorEvent| {
        let req = match store_request(e) {
            Ok(r) => r,
            Err(err) => {
                tracing::warn!(error = %err, event_type = %e.event_type, "dropping an invalid connector event");
                return Ok(());
            }
        };
        match store.append(req) {
            Ok(_) => Ok(()),
            Err(err) if err.is_client_facing() => {
                tracing::warn!(error = %err, event_type = %e.event_type, "store rejected a connector event");
                Ok(())
            }
            Err(err) => Err(err.to_string()),
        }
    })
}

/// Builder for one event.
#[derive(Debug, Clone)]
pub struct Ev {
    event_type: &'static str,
    payload: Value,
    tags: Vec<(String, String)>,
}

/// Starts an event of `event_type` (`AGGREGATE.ACTION.STATUS`).
pub fn ev(event_type: &'static str, payload: Value) -> Ev {
    Ev {
        event_type,
        payload,
        tags: Vec::new(),
    }
}

impl Ev {
    /// Adds an indexed tag (empty or invalid values are skipped).
    pub fn tag(mut self, key: &str, value: &str) -> Self {
        if !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control) {
            self.tags.push((key.to_owned(), value.to_owned()));
        }
        self
    }

    /// Writes the event to the outbox inside the caller's transaction.
    pub fn emit(self, conn: &Connection) -> Result<()> {
        let mut payload = self.payload;
        strip_nulls(&mut payload);
        // Same guard as the event store: a payload carrying a secret value Tamma holds (or saved)
        // is refused before it is written anywhere, including this outbox.
        if tamma_secrets::guard::json_has_secret(&payload) {
            return Err(crate::error::ConnectorError::invalid(
                "an event cannot contain a secret value",
            ));
        }
        conn.prepare_cached(
            "INSERT INTO event_outbox (event_key, event_type, payload, tags, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?
        .execute(params![
            Uuid::now_v7().to_string(),
            self.event_type,
            serde_json::to_string(&payload)?,
            serde_json::to_string(&self.tags)?,
            tamma_core::now_rfc3339(),
        ])?;
        Ok(())
    }
}

/// Removes `null` members recursively (merge-patch safety).
pub fn strip_nulls(v: &mut Value) {
    match v {
        Value::Object(map) => {
            map.retain(|_, x| !x.is_null());
            for x in map.values_mut() {
                strip_nulls(x);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(strip_nulls),
        _ => {}
    }
}

/// Up to `limit` undelivered outbox rows in commit order.
pub fn pending(conn: &Connection, limit: usize) -> Result<Vec<(i64, ConnectorEvent)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, event_key, event_type, payload, tags FROM event_outbox
         WHERE delivered_at IS NULL ORDER BY id LIMIT ?1",
    )?;
    let rows = stmt.query_map([i64::try_from(limit).unwrap_or(64)], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, key, ty, payload, tags) = row?;
        out.push((
            id,
            ConnectorEvent {
                key: Uuid::parse_str(&key).map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(1, Type::Text, Box::new(e))
                })?,
                event_type: ty,
                payload: serde_json::from_str(&payload)?,
                tags: serde_json::from_str(&tags)?,
            },
        ));
    }
    Ok(out)
}

/// Marks one outbox row delivered.
pub fn mark_delivered(conn: &Connection, id: i64) -> Result<()> {
    conn.prepare_cached("UPDATE event_outbox SET delivered_at = ?2 WHERE id = ?1")?
        .execute(params![id, tamma_core::now_rfc3339()])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn the_static_store_principal_is_a_valid_principal_id() {
        // `store_request` relies on this to `expect` the parse.
        assert!(tamma_core::PrincipalId::new(STORE_PRINCIPAL).is_ok());
    }

    #[test]
    fn corrupt_event_key_is_rejected_without_rewriting_the_outbox() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::open(&dir.path().join("db.sqlite")).unwrap();
        ev("CONNECTOR.SYNC.STARTED", serde_json::json!({}))
            .emit(&db)
            .unwrap();
        db.execute("UPDATE event_outbox SET event_key = 'corrupt'", [])
            .unwrap();

        for _ in 0..2 {
            assert!(pending(&db, 1).is_err());
        }
        let key: String = db
            .query_row("SELECT event_key FROM event_outbox", [], |row| row.get(0))
            .unwrap();
        assert_eq!(key, "corrupt");
    }
}
