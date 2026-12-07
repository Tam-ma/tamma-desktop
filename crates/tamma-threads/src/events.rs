//! DCB event production through a transactional outbox.
//!
//! Thread rows, receipts, config activations, import ledgers and their events commit in the
//! **same** SQLite transaction; the daemon drains `event_outbox` into `tamma-store` in commit
//! order, using each row's UUID key as the store `command_id`, so redelivery after a crash
//! replays the store receipt instead of appending a duplicate.
//!
//! Payload contract (validated by `tests/event_contract.rs` against a real `tamma-store`):
//! * `SUBTHREAD.*` carries the camelCase fields the desktop `PROJECTED_TYPES` reader expects
//!   (`subThreadId`, `projectId`, `agent`, `title`, `status` ∈ running/waiting/error/done,
//!   `text`, `mentionsOrc`, `orcTokens`, `steerEventId`);
//! * `CONFIG.CHANGE.APPLIED` carries the desktop `StudioConfig` shape in `config`;
//! * `WORKFLOW.*` events carry the store reducer key `workflow_id`;
//! * every other event (`THREAD.*`, `PANEL.*`, `CONFIG.*`, `MIGRATION.*`) uses an aggregate
//!   without a store read model, so it can never be rejected by a reducer;
//! * payloads never contain JSON `null` (RFC 7396 merge-patch would delete projected fields),
//!   local paths, prompt bodies or credentials.

use std::sync::Arc;

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::error::Result;

/// One event leaving the thread runtime.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadEvent {
    /// Stable idempotency key — reused as the store `command_id`.
    pub key: Uuid,
    pub event_type: String,
    pub payload: Value,
    pub tags: Vec<(String, String)>,
}

/// Receives committed outbox events in order. An `Err` stops the drain; the event is retried
/// on the next flush.
pub type EventSink = Arc<dyn Fn(&ThreadEvent) -> std::result::Result<(), String> + Send + Sync>;

/// A sink that drops everything (tools without a store).
pub fn null_sink() -> EventSink {
    Arc::new(|_| Ok(()))
}

/// Store principal for thread-runtime appends.
pub const STORE_PRINCIPAL: &str = "tammad.threads";

/// Converts an outbox event into an idempotent store append.
pub fn store_request(e: &ThreadEvent) -> std::result::Result<tamma_store::AppendRequest, String> {
    use tamma_core::{CommandId, EventType, NewEvent, PrincipalId, RequestDigest};
    let ty = EventType::parse(&e.event_type).map_err(|err| err.to_string())?;
    let mut event = NewEvent::new(ty, e.payload.clone());
    for (k, v) in &e.tags {
        event = event.with_tag(k, v).map_err(|err| err.to_string())?;
    }
    let digest = RequestDigest::compute(
        "threads.event",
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
    Arc::new(move |e: &ThreadEvent| {
        let req = match store_request(e) {
            Ok(r) => r,
            Err(err) => {
                tracing::warn!(error = %err, event_type = %e.event_type, "dropping an invalid thread event");
                return Ok(());
            }
        };
        match store.append(req) {
            Ok(_) => Ok(()),
            Err(err) if err.is_client_facing() => {
                tracing::warn!(error = %err, event_type = %e.event_type, "store rejected a thread event");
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
    key: Option<Uuid>,
}

/// Starts an event of `event_type` (`AGGREGATE.ACTION.STATUS`).
pub fn ev(event_type: &'static str, payload: Value) -> Ev {
    Ev {
        event_type,
        payload,
        tags: Vec::new(),
        key: None,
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

    /// Adds a tag when the value is present.
    pub fn tag_opt(self, key: &str, value: Option<&str>) -> Self {
        match value {
            Some(v) => self.tag(key, v),
            None => self,
        }
    }

    /// Uses a deterministic idempotency key (imported history redelivers to the same store
    /// receipt even across two import runs).
    pub fn keyed(mut self, key: Uuid) -> Self {
        self.key = Some(key);
        self
    }

    /// Writes the event to the outbox inside the caller's transaction.
    pub fn emit(self, conn: &Connection) -> Result<()> {
        let mut payload = self.payload;
        strip_nulls(&mut payload);
        // Same guard as the event store: a payload carrying a secret value Tamma holds (or saved)
        // is refused before it is written anywhere, including this outbox.
        if tamma_secrets::guard::json_has_secret(&payload) {
            return Err(crate::error::ThreadsError::invalid(
                "an event cannot contain a secret value",
            ));
        }
        conn.prepare_cached(
            "INSERT INTO event_outbox (event_key, event_type, payload, tags, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?
        .execute(params![
            self.key.unwrap_or_else(Uuid::now_v7).to_string(),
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
pub fn pending(conn: &Connection, limit: usize) -> Result<Vec<(i64, ThreadEvent)>> {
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
            ThreadEvent {
                key: Uuid::parse_str(&key)
                    .unwrap_or_else(|_| derived_uuid(&["event_outbox", &id.to_string(), &key])),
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

/// A deterministic UUID derived from `parts` — used for imported history so a retried import
/// maps to the same store receipts. It carries the version-7 / RFC 4122 variant bits the store
/// requires of a `command_id`; the remaining bits are a SHA-256 prefix of the parts.
pub fn derived_uuid(parts: &[&str]) -> Uuid {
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
