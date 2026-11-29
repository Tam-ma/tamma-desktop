//! Live hints and the authoritative event feed.
//!
//! A live ticket is a short-lived, single-use HMAC token (tenant `liveKey`) for exactly one
//! `(tenant, project)` with subject, grant generation, expiry, nonce and audience. The
//! per-`(tenant, project)` live DO name is an unambiguous length-prefixed encoding. Attachment
//! verifies routing, single use and the revocation fence; dispatch re-checks the fence before
//! **every** hint (also after hibernation). Hints carry only the project-local sequence;
//! consumers fetch authoritative events with current credentials.

use base64::Engine;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::authz::{load_project, project_for, Ctx, Need};
use crate::crypto::{ct_eq, mac};
use crate::error::{LawhError, Result};
use crate::service::{str_field, Lawh};

pub const LIVE_TICKET_TTL_MS: i64 = 60 * 1000;
pub const LIVE_AUDIENCE: &str = "lawh-live";

/// Ticket claims.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveClaims {
    pub t: String,
    pub p: String,
    pub s: String,
    pub g: i64,
    pub e: i64,
    pub n: String,
    pub a: String,
    pub k: i64,
}

/// A verified attachment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Attachment {
    pub tenant_id: String,
    pub project_id: String,
    pub subject: String,
    pub generation: i64,
}

/// Unambiguous DO identity for `(tenant, project)`.
pub fn live_object_name(tenant_id: &str, project_id: &str) -> String {
    format!(
        "{}:{}|{}:{}",
        tenant_id.len(),
        tenant_id,
        project_id.len(),
        project_id
    )
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

impl Lawh {
    pub(crate) fn rpc_live_ticket(&self, ctx: &Ctx, p: Value) -> Result<Value> {
        let project = str_field(&p, "project")?;
        self.issue_live_ticket(ctx, &project)
    }

    /// Issues a single-use live ticket for one project the caller can read.
    pub fn issue_live_ticket(&self, ctx: &Ctx, project_ref: &str) -> Result<Value> {
        let project = self.read(|c| project_for(c, ctx, project_ref, Need::Read))?;
        let tenant = self
            .tenant_by_id(ctx.tid())?
            .ok_or_else(LawhError::not_found)?;
        let now = self.now();
        let claims = LiveClaims {
            t: tenant.tenant_id.clone(),
            p: project.project_id.clone(),
            s: ctx.actor.id(),
            g: tenant.grant_generation,
            e: now + LIVE_TICKET_TTL_MS,
            n: hex::encode(crate::ids::random_bytes::<16>()),
            a: LIVE_AUDIENCE.into(),
            k: tenant.sign_epoch,
        };
        let body = serde_json::to_vec(&claims)?;
        let keys = self.keys(&tenant, tenant.sign_epoch)?;
        let sig = mac(&keys.live_key, &[b"lawh-live/v1", &body]);
        Ok(json!({
            "ticket": format!("{}.{}", b64(&body), b64(&sig)),
            "expiresAt": claims.e, "objectName": live_object_name(&tenant.tenant_id, &project.project_id),
            "projectId": project.project_id, "head": project.event_seq,
        }))
    }

    /// Verifies routing, signature, audience, expiry, single use and the revocation fence.
    pub fn live_attach(
        &self,
        ticket: &str,
        routed_tenant: &str,
        routed_project: &str,
    ) -> Result<Attachment> {
        let bad = || LawhError::unauthenticated("LAWH.LIVE.TICKET_INVALID");
        let (body_b64, sig_b64) = ticket.split_once('.').ok_or_else(bad)?;
        let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let body = engine.decode(body_b64).map_err(|_| bad())?;
        let sig = engine.decode(sig_b64).map_err(|_| bad())?;
        let claims: LiveClaims = serde_json::from_slice(&body).map_err(|_| bad())?;
        if claims.t != routed_tenant || claims.p != routed_project || claims.a != LIVE_AUDIENCE {
            return Err(bad());
        }
        let tenant = self.tenant_by_id(&claims.t)?.ok_or_else(bad)?;
        if claims.k < tenant.verify_epoch || claims.k > tenant.sign_epoch {
            return Err(bad());
        }
        let keys = self.keys(&tenant, claims.k)?;
        if !ct_eq(&mac(&keys.live_key, &[b"lawh-live/v1", &body]), &sig) {
            return Err(bad());
        }
        let now = self.now();
        if claims.e <= now {
            return Err(bad());
        }
        self.tx(|tx| {
            let fresh = tx.execute(
                "INSERT OR IGNORE INTO live_tickets (tenant_id, nonce, project_id, expires_at) VALUES (?1, ?2, ?3, ?4)",
                params![claims.t, claims.n, claims.p, claims.e],
            )?;
            if fresh != 1 {
                return Err(bad());
            }
            tx.execute("DELETE FROM live_tickets WHERE tenant_id = ?1 AND expires_at < ?2", params![claims.t, now - LIVE_TICKET_TTL_MS])?;
            Ok(())
        })?;
        let attachment = Attachment {
            tenant_id: claims.t,
            project_id: claims.p,
            subject: claims.s,
            generation: claims.g,
        };
        if !self.live_may_dispatch(&attachment)? {
            return Err(bad());
        }
        Ok(attachment)
    }

    /// Fence check before each dispatch: subject still active, generation above the fence.
    pub fn live_may_dispatch(&self, a: &Attachment) -> Result<bool> {
        self.read(|c| {
            let fence: Option<i64> = c
                .query_row(
                    "SELECT min_generation FROM live_fences WHERE tenant_id = ?1 AND project_id = ?2 AND subject = ?3",
                    params![a.tenant_id, a.project_id, a.subject],
                    |r| r.get(0),
                )
                .optional()?;
            if fence.is_some_and(|f| a.generation < f) {
                return Ok(false);
            }
            if load_project(c, &a.tenant_id, &a.project_id)?.is_none() {
                return Ok(false);
            }
            Self::subject_active(c, &a.tenant_id, &a.subject)
        })
    }

    /// The hint for an attachment: just the project head sequence (or nothing if fenced).
    pub fn live_hint(&self, a: &Attachment) -> Result<Option<i64>> {
        if !self.live_may_dispatch(a)? {
            return Ok(None);
        }
        self.read(|c| {
            Ok(c.query_row(
                "SELECT event_seq FROM projects WHERE tenant_id = ?1 AND project_id = ?2",
                params![a.tenant_id, a.project_id],
                |r| r.get(0),
            )
            .optional()?)
        })
    }

    /// `lawh.events`: authoritative project feed after a cursor. Without `after_seq` the
    /// cursor initializes at the authorized head (unless `replay: true`). Agent-originated
    /// events are skipped unless `include_agent: true`.
    pub fn events(&self, ctx: &Ctx, p: Value) -> Result<Value> {
        let project_ref = str_field(&p, "project")?;
        let limit = p
            .get("limit")
            .and_then(Value::as_i64)
            .unwrap_or(100)
            .clamp(1, 500);
        let include_agent = p
            .get("include_agent")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        self.read(|c| {
            let project = project_for(c, ctx, &project_ref, Need::Read)?;
            let after = match p.get("after_seq").and_then(Value::as_i64) {
                Some(a) => a.max(0),
                None if p.get("replay").and_then(Value::as_bool) == Some(true) => 0,
                None => return Ok(json!({"events": [], "nextAfterSeq": project.event_seq, "head": project.event_seq, "initialized": true})),
            };
            let mut stmt = c.prepare(
                "SELECT project_seq, event_key, event_type, payload, actor_kind, created_at FROM outbox
                 WHERE tenant_id = ?1 AND project_id = ?2 AND project_seq > ?3 ORDER BY project_seq LIMIT ?4",
            )?;
            let rows = stmt.query_map(params![ctx.tid(), project.project_id, after, limit], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?, r.get::<_, i64>(5)?))
            })?;
            let mut events = Vec::new();
            let mut next = after;
            for row in rows {
                let (seq, key, ty, payload, actor, created) = row?;
                next = seq;
                if actor == "agent" && !include_agent {
                    continue;
                }
                events.push(json!({"seq": seq, "eventId": key, "type": ty, "payload": serde_json::from_str::<Value>(&payload)?, "actorKind": actor, "createdAt": created}));
            }
            Ok(json!({"events": events, "nextAfterSeq": next, "head": project.event_seq}))
        })
    }
}
