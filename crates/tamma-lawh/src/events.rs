//! Transactional outbox and the event contract.
//!
//! Every catalog mutation writes its events into `outbox` in the **same** transaction. Events
//! that belong to a project also take the next project-local sequence number (the only thing a
//! live hint ever carries). The host drains the outbox in commit order through an
//! [`EventSink`], reusing each row's `event_key` as its idempotency key so redelivery after a
//! crash never duplicates an event downstream.
//!
//! Payload contract (verified by `tests/event_contract.rs` against a real `tamma-store`):
//! * types are `WORKSPACE.*.*` or `READING_ROOM.*.*` — aggregates without a store read model;
//! * payloads are camelCase objects with **no JSON nulls**, local paths, content, search terms
//!   or credentials — only opaque ids, counts, states and rule classes;
//! * tags carry `tenantId` and, when applicable, `projectId` / `pageId`.

use std::sync::Arc;

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::Result;

/// One event leaving the Lawh runtime.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LawhEvent {
    /// Stable idempotency key (reused downstream as the command id).
    pub key: String,
    pub event_type: String,
    pub payload: Value,
    pub tags: Vec<(String, String)>,
    pub tenant_id: String,
    pub project_id: Option<String>,
    pub project_seq: Option<i64>,
}

/// Receives committed events in order; an `Err` stops the drain (retried on the next flush).
pub type EventSink = Arc<dyn Fn(&LawhEvent) -> std::result::Result<(), String> + Send + Sync>;

/// A sink that drops everything.
pub fn null_sink() -> EventSink {
    Arc::new(|_| Ok(()))
}

/// Every event type this crate emits (contract-tested).
pub const EVENT_TYPES: &[&str] = &[
    "WORKSPACE.TENANT.PROVISIONED",
    "WORKSPACE.GRANT.CHANGED",
    "READING_ROOM.PROJECT.CREATED",
    "READING_ROOM.VERSION.COMMITTED",
    "READING_ROOM.LOCAL.PUBLISHED",
    "READING_ROOM.UPLOAD.REJECTED",
    "READING_ROOM.BLOB.REAPED",
    "READING_ROOM.DECISION.REVISED",
    "READING_ROOM.ANSWER.RECORDED",
    "READING_ROOM.DECISION.SETTLED",
    "READING_ROOM.THREAD.CHANGED",
    "READING_ROOM.GATE.BOUND",
    "READING_ROOM.GATE.RESUMED",
    "READING_ROOM.AGENT.PAIRED",
    "READING_ROOM.AGENT.REVOKED",
    "READING_ROOM.EXTERNAL.LINKED",
    "READING_ROOM.EXTERNAL.UNLINKED",
    "WORKSPACE.HOSTED.CONSENT_CHANGED",
    "WORKSPACE.HOSTED.EXPORTED",
    "WORKSPACE.HOSTED.ERASED",
];

/// Builder for one outbox event.
#[derive(Debug, Clone)]
pub struct Ev {
    event_type: &'static str,
    payload: Value,
    tags: Vec<(String, String)>,
    tenant_id: String,
    project_id: Option<String>,
    actor_kind: &'static str,
}

/// Starts an event in `tenant_id`.
pub fn ev(event_type: &'static str, tenant_id: &str, payload: Value) -> Ev {
    debug_assert!(EVENT_TYPES.contains(&event_type), "{event_type}");
    Ev {
        event_type,
        payload,
        tags: vec![("tenantId".to_owned(), tenant_id.to_owned())],
        tenant_id: tenant_id.to_owned(),
        project_id: None,
        actor_kind: "human",
    }
}

impl Ev {
    /// Assigns the event to a project (takes the next project-local sequence).
    pub fn project(mut self, project_id: &str) -> Self {
        self.project_id = Some(project_id.to_owned());
        self.tags
            .push(("projectId".to_owned(), project_id.to_owned()));
        self
    }

    pub fn tag(mut self, key: &str, value: &str) -> Self {
        if !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control) {
            self.tags.push((key.to_owned(), value.to_owned()));
        }
        self
    }

    /// Marks agent-originated events (default listeners skip them).
    pub fn by(mut self, actor_kind: &'static str) -> Self {
        self.actor_kind = actor_kind;
        self
    }

    /// Writes the event inside the caller's transaction.
    pub fn emit(self, conn: &Connection, now_ms: i64) -> Result<Option<i64>> {
        let mut payload = self.payload;
        strip_nulls(&mut payload);
        let seq = match &self.project_id {
            Some(p) => {
                conn.execute(
                    "UPDATE projects SET event_seq = event_seq + 1 WHERE tenant_id = ?1 AND project_id = ?2",
                    params![self.tenant_id, p],
                )?;
                conn.query_row(
                    "SELECT event_seq FROM projects WHERE tenant_id = ?1 AND project_id = ?2",
                    params![self.tenant_id, p],
                    |r| r.get::<_, i64>(0),
                )
                .optional()?
            }
            None => None,
        };
        let key = crate::ids::uuid_v7(now_ms);
        conn.execute(
            "INSERT INTO outbox (event_key, tenant_id, project_id, project_seq, event_type, payload, tags, actor_kind, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                key,
                self.tenant_id,
                self.project_id,
                seq,
                self.event_type,
                serde_json::to_string(&payload)?,
                serde_json::to_string(&self.tags)?,
                self.actor_kind,
                now_ms
            ],
        )?;
        Ok(seq)
    }
}

/// Removes JSON nulls recursively (merge-patch consumers would delete fields).
pub fn strip_nulls(v: &mut Value) {
    match v {
        Value::Object(map) => {
            map.retain(|_, x| !x.is_null());
            for x in map.values_mut() {
                strip_nulls(x);
            }
        }
        Value::Array(items) => {
            items.retain(|x| !x.is_null());
            for x in items.iter_mut() {
                strip_nulls(x);
            }
        }
        _ => {}
    }
}

/// Reads undelivered events in commit order.
pub fn pending(conn: &Connection, limit: usize) -> Result<Vec<(i64, LawhEvent)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, event_key, event_type, payload, tags, tenant_id, project_id, project_seq
         FROM outbox WHERE delivered = 0 ORDER BY id LIMIT ?1",
    )?;
    let rows = stmt.query_map([i64::try_from(limit).unwrap_or(256)], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, Option<String>>(6)?,
            r.get::<_, Option<i64>>(7)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, key, ty, payload, tags, tenant, project, seq) = row?;
        out.push((
            id,
            LawhEvent {
                key,
                event_type: ty,
                payload: serde_json::from_str(&payload)?,
                tags: serde_json::from_str(&tags)?,
                tenant_id: tenant,
                project_id: project,
                project_seq: seq,
            },
        ));
    }
    Ok(out)
}
