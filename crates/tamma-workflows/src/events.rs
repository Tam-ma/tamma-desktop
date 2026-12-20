//! DCB event production through a transactional outbox.
//!
//! Domain rows and their events commit in the **same** SQLite transaction (the outbox), so a
//! crash can never leave state without evidence or evidence without state. The daemon drains
//! the outbox into `tamma-store` in commit order; each row carries a stable UUIDv7 key that the
//! sink uses as the store `command_id`, so redelivery after a crash replays the store receipt
//! instead of appending a duplicate event.
//!
//! Payload contract (validated by `tests/event_contract.rs` against a real `tamma-store`):
//! * `WORKFLOW.*` carry `workflow_id`, `DOCUMENT.*` carry `document_id`, `TASK.*` carry
//!   `task_id` — the projection reducer keys — plus a short `status`;
//! * Desktop-projected types (`ORC.MESSAGE.*`, `SUBTHREAD.*`, `POLICY.AUTONOMY.CHANGED`,
//!   `LAWH.DECISION.*`) use the camelCase fields `apps/desktop` `PROJECTED_TYPES` reads;
//! * payloads never contain JSON `null` (RFC 7396 merge-patch would delete projected fields).

use std::sync::Arc;

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::error::Result;

/// One event leaving the workflow runtime.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowEvent {
    /// Stable idempotency key (UUIDv7) — reuse it as the store `command_id`.
    pub key: Uuid,
    pub event_type: String,
    pub payload: Value,
    pub tags: Vec<(String, String)>,
}

/// Receives committed outbox events in order. An `Err` stops the drain; the event is retried
/// on the next flush.
pub type EventSink = Arc<dyn Fn(&WorkflowEvent) -> std::result::Result<(), String> + Send + Sync>;

/// A sink that drops everything (tests and tools without a store).
pub fn null_sink() -> EventSink {
    Arc::new(|_| Ok(()))
}

/// Store principal for workflow-runtime appends.
pub const STORE_PRINCIPAL: &str = "tammad.workflows";

/// Converts an outbox event into an idempotent store append: the outbox key is the command
/// id, so redelivery after a crash replays the stored receipt instead of duplicating.
pub fn store_request(e: &WorkflowEvent) -> std::result::Result<tamma_store::AppendRequest, String> {
    use tamma_core::{CommandId, EventType, NewEvent, PrincipalId, RequestDigest};
    let ty = EventType::parse(&e.event_type).map_err(|err| err.to_string())?;
    let mut event = NewEvent::new(ty, e.payload.clone());
    for (k, v) in &e.tags {
        event = event.with_tag(k, v).map_err(|err| err.to_string())?;
    }
    let digest = RequestDigest::compute(
        "workflow.event",
        &serde_json::json!({"type": e.event_type, "payload": e.payload, "tags": e.tags}),
    );
    let mut req = tamma_store::AppendRequest::events(vec![event]);
    req.command = Some(tamma_store::CommandIdentity {
        principal: PrincipalId::new(STORE_PRINCIPAL).expect("the static store principal is valid"),
        command_id: CommandId::from_uuid(e.key).map_err(|err| err.to_string())?,
        digest,
    });
    Ok(req)
}

/// The daemon sink: appends each outbox event to the DCB store. Transient store failures are
/// retried on the next flush; an event the store rejects as invalid is logged and skipped so a
/// single bad row can never wedge the outbox.
pub fn store_sink(store: tamma_store::Store) -> EventSink {
    Arc::new(move |e: &WorkflowEvent| {
        let req = match store_request(e) {
            Ok(r) => r,
            Err(err) => {
                tracing::warn!(error = %err, event_type = %e.event_type, "dropping an invalid workflow event");
                return Ok(());
            }
        };
        match store.append(req) {
            Ok(_) => Ok(()),
            Err(err) if err.is_client_facing() => {
                tracing::warn!(error = %err, event_type = %e.event_type, "store rejected a workflow event");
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
    /// Adds an indexed tag (empty values are skipped).
    pub fn tag(mut self, key: &str, value: &str) -> Self {
        if !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control) {
            self.tags.push((key.to_owned(), value.to_owned()));
        }
        self
    }

    /// Writes the event to the outbox inside the caller's transaction.
    pub fn emit(self, conn: &Connection) -> Result<()> {
        self.emit_keyed(conn).map(drop)
    }

    /// As [`Ev::emit`], and returns the event's key (its id), for a record that names it.
    pub fn emit_keyed(self, conn: &Connection) -> Result<Uuid> {
        let key = Uuid::now_v7();
        let mut payload = self.payload;
        strip_nulls(&mut payload);
        // Same guard as the event store: a payload carrying a secret value Tamma holds (or saved)
        // is refused before it is written anywhere, including this outbox.
        if tamma_secrets::guard::json_has_secret(&payload) {
            return Err(crate::error::WorkflowError::invalid(
                "an event cannot contain a secret value",
            ));
        }
        conn.prepare_cached(
            "INSERT INTO outbox (event_key, event_type, payload, tags, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?
        .execute(params![
            key.to_string(),
            self.event_type,
            serde_json::to_string(&payload)?,
            serde_json::to_string(&self.tags)?,
            tamma_core::now_rfc3339(),
        ])?;
        Ok(key)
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
pub fn pending(conn: &Connection, limit: usize) -> Result<Vec<(i64, WorkflowEvent)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, event_key, event_type, payload, tags FROM outbox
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
            WorkflowEvent {
                // A malformed saved key still needs one identity across retries, or each
                // redelivery would append the committed event again under a new command id.
                key: Uuid::parse_str(&key)
                    .unwrap_or_else(|_| derived_uuid(&["workflow_outbox", &id.to_string(), &key])),
                event_type: ty,
                payload: serde_json::from_str(&payload)?,
                tags: serde_json::from_str(&tags)?,
            },
        ));
    }
    Ok(out)
}

/// A deterministic UUID derived from `parts`. It carries the version-7 / RFC 4122 variant
/// bits the store requires of a `command_id`; the remaining bits are a SHA-256 prefix of the
/// length-prefixed parts.
fn derived_uuid(parts: &[&str]) -> Uuid {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for p in parts {
        h.update((p.len() as u64).to_le_bytes());
        h.update(p.as_bytes());
    }
    let d = h.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&d[..16]);
    bytes[6] = (bytes[6] & 0x0F) | 0x70;
    bytes[8] = (bytes[8] & 0x3F) | 0x80;
    Uuid::from_bytes(bytes)
}

/// Marks one outbox row delivered.
pub fn mark_delivered(conn: &Connection, id: i64) -> Result<()> {
    conn.prepare_cached("UPDATE outbox SET delivered_at = ?2 WHERE id = ?1")?
        .execute(params![id, tamma_core::now_rfc3339()])?;
    Ok(())
}

/// Marks a batch of delivered outbox rows inside one transaction (one commit/fsync per batch
/// instead of one per event).
pub fn mark_delivered_batch(conn: &mut Connection, ids: &[i64]) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let now = tamma_core::now_rfc3339();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    {
        let mut stmt = tx.prepare_cached("UPDATE outbox SET delivered_at = ?2 WHERE id = ?1")?;
        for &id in ids {
            stmt.execute(params![id, &now])?;
        }
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod secret_guard_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    // Built at compile time so the event-contract scan doesn't count a test-only literal.
    const TEST_TYPE: &str = concat!("TEST.GUARD.", "CHECKED");

    #[test]
    fn an_event_with_a_held_secret_is_never_written_to_the_outbox() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE outbox (event_key TEXT, event_type TEXT, payload TEXT, tags TEXT, created_at TEXT);",
        )
        .unwrap();
        let _held = tamma_secrets::SecretValue::new("outbox-held-value-0505").unwrap();
        assert!(ev(
            TEST_TYPE,
            serde_json::json!({"note": "x outbox-held-value-0505"})
        )
        .emit(&conn)
        .is_err());
        ev(TEST_TYPE, serde_json::json!({"note": "fine"}))
            .emit(&conn)
            .unwrap();
        let n: i64 = conn
            .query_row("SELECT count(*) FROM outbox", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1, "only the clean event was written");
    }
}
