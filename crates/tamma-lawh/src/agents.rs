//! Scoped agent pairing with proof of possession.
//!
//! 1. The agent generates `key_id` and a secret locally and submits only
//!    `secret_digest = sha256(secret)` plus untrusted display metadata (`request`). The server
//!    returns a short connect code bound to this tenant, request and expiry; only a
//!    tenant-peppered MAC of the code is stored.
//! 2. A signed-in human selects explicit projects and scopes and approves once (`approve`);
//!    approver authority is rechecked in the same transaction and a concurrent second approval
//!    fails.
//! 3. The agent presents `tamma_rr_<tenantShort>_<keyId>_<secret>`. The tenant short only
//!    routes the lookup; the canonical tenant binding is validated before the pepper check,
//!    the verifier is compared in constant time, and sponsor, project and scope are rechecked
//!    on **every** request.
//!
//! Secrets, codes and credentials are never logged or echoed.

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use crate::authz::{
    load_project, project_level, tenant_row, Actor, AgentGrant, Ctx, Need, Role, Tenant,
    AGENT_SCOPES, TENANT_COLS,
};
use crate::crypto::{ct_eq, mac, sha256};
use crate::error::{LawhError, Result};
use crate::events::ev;
use crate::ids::{new_id, short_code};
use crate::service::{str_field, Lawh};

/// Credential prefix (assembled so the source never holds the literal).
pub const CREDENTIAL_PREFIX: &str = concat!("tamma", "_rr_");
pub const PAIRING_TTL_MS: i64 = 10 * 60 * 1000;
const MAX_PENDING: i64 = 5;
const MAX_KEY_TTL_DAYS: i64 = 365;

/// `(sponsor, projects, scopes, verifier, verify_epoch, state, expires_at, grant_generation)`.
type KeyRow = (String, String, String, Vec<u8>, i64, String, i64, i64);

fn check_key_id(key_id: &str) -> Result<()> {
    let ok = key_id.len() >= 8
        && key_id.len() <= 32
        && key_id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    if ok {
        Ok(())
    } else {
        Err(LawhError::invalid(
            "key_id must be 8..=32 lowercase alphanumerics",
        ))
    }
}

/// Formats a credential (client side helper; the server never sees the secret until use).
pub fn format_credential(tenant_short: &str, key_id: &str, secret: &str) -> String {
    format!("{CREDENTIAL_PREFIX}{tenant_short}_{key_id}_{secret}")
}

fn verifier(
    pepper: &crate::crypto::Key,
    tenant_id: &str,
    key_id: &str,
    secret_digest: &[u8],
) -> [u8; 32] {
    mac(
        pepper,
        &[
            b"lawh-agent-verifier/v1",
            tenant_id.as_bytes(),
            key_id.as_bytes(),
            secret_digest,
        ],
    )
}

fn code_mac(pepper: &crate::crypto::Key, tenant_id: &str, code: &str) -> [u8; 32] {
    mac(
        pepper,
        &[
            b"lawh-connect-code/v1",
            tenant_id.as_bytes(),
            code.to_ascii_lowercase().as_bytes(),
        ],
    )
}

impl Lawh {
    /// `lawh.agent_pair` — `action`: `request` | `approve` | `revoke` | `list`.
    pub fn agent_pair(&self, ctx: &Ctx, p: Value) -> Result<Value> {
        match p.get("action").and_then(Value::as_str).unwrap_or("request") {
            "request" => self.pair_request(ctx, &p),
            "approve" => self.pair_approve(ctx, &p),
            "revoke" => self.agent_revoke(ctx, &p),
            "list" => self.agent_list(ctx),
            _ => Err(LawhError::invalid(
                "action must be request | approve | revoke | list",
            )),
        }
    }

    fn pair_request(&self, ctx: &Ctx, p: &Value) -> Result<Value> {
        ctx.actor.human()?;
        let key_id = str_field(p, "key_id")?;
        check_key_id(&key_id)?;
        let digest = str_field(p, "secret_digest")?;
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(LawhError::invalid(
                "secret_digest must be a sha256 hex digest",
            ));
        }
        let display: String = p
            .get("display_name")
            .and_then(Value::as_str)
            .unwrap_or("agent")
            .chars()
            .filter(|c| !c.is_control())
            .take(80)
            .collect();
        let now = self.now();
        let keys = self.keys(&ctx.tenant, ctx.tenant.sign_epoch)?;
        let code = short_code(8);
        self.tx(|tx| {
            tx.execute("UPDATE agent_pairings SET state = 'expired' WHERE tenant_id = ?1 AND state = 'pending' AND expires_at <= ?2", params![ctx.tid(), now])?;
            let pending: i64 = tx.query_row("SELECT COUNT(*) FROM agent_pairings WHERE tenant_id = ?1 AND state = 'pending'", [ctx.tid()], |r| r.get(0))?;
            if pending >= MAX_PENDING {
                return Err(LawhError::conflict("LAWH.PAIRING.RATE_LIMITED", "too many pending pairing requests"));
            }
            let taken: Option<i64> = tx.query_row("SELECT 1 FROM agent_pairings WHERE tenant_id = ?1 AND key_id = ?2", params![ctx.tid(), key_id], |r| r.get(0)).optional()?;
            if taken.is_some() {
                return Err(LawhError::conflict("LAWH.PAIRING.KEY_ID_TAKEN", "key_id already used in this workspace"));
            }
            tx.execute(
                "INSERT INTO agent_pairings (tenant_id, pairing_id, code_mac, key_id, secret_digest, display_name, state, expires_at, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', ?7, ?8)",
                params![ctx.tid(), new_id("pr", now), code_mac(&keys.pepper, ctx.tid(), &code).to_vec(), key_id, digest.to_ascii_lowercase(), display, now + PAIRING_TTL_MS, now],
            )?;
            Ok(())
        })?;
        Ok(
            json!({"connectCode": code, "expiresAt": now + PAIRING_TTL_MS, "tenantShort": ctx.tenant.short, "keyId": key_id}),
        )
    }

    fn pair_approve(&self, ctx: &Ctx, p: &Value) -> Result<Value> {
        let approver = ctx.actor.human()?.to_owned();
        let code = str_field(p, "code")?;
        let projects: Vec<String> = p
            .get("projects")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let scopes: Vec<String> = p
            .get("scopes")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        if projects.is_empty() || projects.len() > 50 {
            return Err(LawhError::invalid("approve needs 1..=50 explicit projects"));
        }
        if scopes.is_empty() || scopes.iter().any(|s| !AGENT_SCOPES.contains(&s.as_str())) {
            return Err(LawhError::invalid(
                "scopes must be a nonempty subset of read | reply | publish",
            ));
        }
        let ttl_days = p
            .get("ttl_days")
            .and_then(Value::as_i64)
            .unwrap_or(90)
            .clamp(1, MAX_KEY_TTL_DAYS);
        let now = self.now();
        let keys = self.keys(&ctx.tenant, ctx.tenant.sign_epoch)?;
        let want = code_mac(&keys.pepper, ctx.tid(), &code);
        self.tx(|tx| {
            let rows: Vec<(String, Vec<u8>, String, String, String, i64)> = {
                let mut stmt = tx.prepare("SELECT pairing_id, code_mac, key_id, secret_digest, display_name, expires_at FROM agent_pairings WHERE tenant_id = ?1 AND state = 'pending'")?;
                let r = stmt.query_map([ctx.tid()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?;
                r.collect::<rusqlite::Result<_>>()?
            };
            let Some((pairing_id, _, key_id, digest, display, expires)) = rows.into_iter().find(|r| ct_eq(&r.1, &want)) else {
                return Err(LawhError::not_found());
            };
            if expires <= now {
                tx.execute("UPDATE agent_pairings SET state = 'expired' WHERE tenant_id = ?1 AND pairing_id = ?2", params![ctx.tid(), pairing_id])?;
                return Err(LawhError::not_found());
            }
            let mut project_ids = Vec::new();
            let need = if scopes.iter().any(|s| s == "publish") { Need::Publish } else if scopes.iter().any(|s| s == "reply") { Need::Comment } else { Need::Read };
            for reference in &projects {
                let project = load_project(tx, ctx.tid(), reference)?.ok_or_else(LawhError::not_found)?;
                let level = project_level(tx, ctx.tid(), &approver, &project)?.ok_or_else(LawhError::not_found)?;
                if level < need.role().max(Role::Manager) {
                    return Err(LawhError::forbidden("approver lacks authority to grant these scopes on a project"));
                }
                project_ids.push(project.project_id);
            }
            let changed = tx.execute("UPDATE agent_pairings SET state = 'approved' WHERE tenant_id = ?1 AND pairing_id = ?2 AND state = 'pending'", params![ctx.tid(), pairing_id])?;
            if changed != 1 {
                return Err(LawhError::conflict("LAWH.PAIRING.ALREADY_APPROVED", "pairing was already approved"));
            }
            let digest_bytes = hex::decode(&digest).map_err(|_| LawhError::internal("stored digest"))?;
            tx.execute(
                "INSERT INTO agent_keys (tenant_id, key_id, sponsor_account, projects, scopes, verifier, verify_epoch, display_name, state, grant_generation, expires_at, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'active', ?9, ?10, ?11)",
                params![
                    ctx.tid(), key_id, approver, serde_json::to_string(&project_ids)?, serde_json::to_string(&scopes)?,
                    verifier(&keys.pepper, ctx.tid(), &key_id, &digest_bytes).to_vec(), ctx.tenant.sign_epoch, display,
                    ctx.tenant.grant_generation, now + ttl_days * 86_400_000, now
                ],
            )?;
            for pid in &project_ids {
                ev("READING_ROOM.AGENT.PAIRED", ctx.tid(), json!({"keyId": key_id, "scopes": scopes, "projectCount": project_ids.len()}))
                    .project(pid)
                    .emit(tx, now)?;
            }
            Ok(json!({"keyId": key_id, "projects": project_ids, "scopes": scopes, "tenantShort": ctx.tenant.short, "expiresAt": now + ttl_days * 86_400_000}))
        })
    }

    fn agent_revoke(&self, ctx: &Ctx, p: &Value) -> Result<Value> {
        let me = ctx.actor.human()?.to_owned();
        let key_id = str_field(p, "key_id")?;
        let now = self.now();
        self.tx(|tx| {
            let row: Option<(String, String)> = tx
                .query_row("SELECT sponsor_account, projects FROM agent_keys WHERE tenant_id = ?1 AND key_id = ?2 AND state = 'active'", params![ctx.tid(), key_id], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            let (sponsor, projects) = row.ok_or_else(LawhError::not_found)?;
            let projects: Vec<String> = serde_json::from_str(&projects)?;
            let role = crate::authz::tenant_role(tx, ctx.tid(), &me)?;
            if sponsor != me && role.is_none_or(|r| r < Role::Admin) {
                return Err(LawhError::forbidden("only the sponsor or an admin can revoke"));
            }
            tx.execute("UPDATE agent_keys SET state = 'revoked' WHERE tenant_id = ?1 AND key_id = ?2", params![ctx.tid(), key_id])?;
            // Deny fence before the revocation commits: no live attachment of this subject at
            // or below the current generation may dispatch again.
            tx.execute("UPDATE tenants SET grant_generation = grant_generation + 1 WHERE tenant_id = ?1", [ctx.tid()])?;
            let generation: i64 = tx.query_row("SELECT grant_generation FROM tenants WHERE tenant_id = ?1", [ctx.tid()], |r| r.get(0))?;
            let subject = format!("agent:{key_id}");
            for pid in &projects {
                tx.execute(
                    "INSERT INTO live_fences (tenant_id, project_id, subject, min_generation) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(tenant_id, project_id, subject) DO UPDATE SET min_generation = MAX(min_generation, excluded.min_generation)",
                    params![ctx.tid(), pid, subject, generation],
                )?;
                ev("READING_ROOM.AGENT.REVOKED", ctx.tid(), json!({"keyId": key_id})).project(pid).emit(tx, now)?;
            }
            Ok(json!({"keyId": key_id, "state": "revoked"}))
        })
    }

    fn agent_list(&self, ctx: &Ctx) -> Result<Value> {
        ctx.actor.human()?;
        self.read(|c| {
            let mut stmt = c.prepare("SELECT key_id, sponsor_account, projects, scopes, display_name, state, expires_at FROM agent_keys WHERE tenant_id = ?1 ORDER BY created_at, key_id")?;
            let rows = stmt.query_map([ctx.tid()], |r| {
                Ok(json!({
                    "keyId": r.get::<_, String>(0)?, "sponsor": r.get::<_, String>(1)?,
                    "projects": serde_json::from_str::<Value>(&r.get::<_, String>(2)?).unwrap_or(json!([])),
                    "scopes": serde_json::from_str::<Value>(&r.get::<_, String>(3)?).unwrap_or(json!([])),
                    "displayName": r.get::<_, String>(4)?, "state": r.get::<_, String>(5)?, "expiresAt": r.get::<_, i64>(6)?,
                }))
            })?;
            Ok(json!({"agents": rows.collect::<rusqlite::Result<Vec<_>>>()?}))
        })
    }

    /// Verifies an agent credential and returns its live context. Every failure is the same
    /// sanitized 401.
    pub fn authenticate_agent(&self, credential: &str) -> Result<Ctx> {
        let bad = || LawhError::unauthenticated("LAWH.AUTH.INVALID");
        let rest = credential.strip_prefix(CREDENTIAL_PREFIX).ok_or_else(bad)?;
        let mut parts = rest.splitn(3, '_');
        let short = parts.next().ok_or_else(bad)?;
        let key_id = parts.next().ok_or_else(bad)?;
        let secret = parts.next().ok_or_else(bad)?;
        if short.is_empty()
            || short.len() > 16
            || check_key_id(key_id).is_err()
            || secret.len() < 16
            || secret.len() > 256
        {
            return Err(bad());
        }
        let now = self.now();
        let (tenant, wrapped, key): (Tenant, Vec<u8>, Option<KeyRow>) = self.read(|c| {
            let tenant = c
                .query_row(&format!("SELECT {TENANT_COLS} FROM tenants WHERE short = ?1"), [short], tenant_row)
                .optional()?
                .ok_or_else(bad)?;
            let wrapped: Vec<u8> = c.query_row("SELECT wrapped_seed FROM tenants WHERE tenant_id = ?1", [&tenant.tenant_id], |r| r.get(0))?;
            let key = c
                .query_row(
                    "SELECT sponsor_account, projects, scopes, verifier, verify_epoch, state, expires_at, grant_generation FROM agent_keys WHERE tenant_id = ?1 AND key_id = ?2",
                    params![tenant.tenant_id, key_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)),
                )
                .optional()?;
            Ok((tenant, wrapped, key))
        })?;
        // Canonical binding: the routed tenant must be the key's tenant and active.
        if tenant.short != short || tenant.state != "active" {
            return Err(bad());
        }
        let (sponsor, projects, scopes, stored, epoch, state, expires, grant_generation) =
            key.ok_or_else(bad)?;
        let keys = self.keys_from(&tenant, &wrapped, epoch)?;
        let expect = verifier(
            &keys.pepper,
            &tenant.tenant_id,
            key_id,
            &sha256(secret.as_bytes()),
        );
        if !ct_eq(&expect, &stored)
            || state != "active"
            || expires <= now
            || epoch < tenant.verify_epoch
        {
            return Err(bad());
        }
        let sponsor_ok = self
            .read(|c| Ok(crate::authz::tenant_role(c, &tenant.tenant_id, &sponsor)?.is_some()))?;
        if !sponsor_ok {
            return Err(LawhError::unauthenticated("LAWH.AGENT.SPONSOR_REVOKED"));
        }
        Ok(Ctx {
            tenant,
            actor: Actor::Agent(AgentGrant {
                key_id: key_id.to_owned(),
                sponsor,
                projects: serde_json::from_str(&projects)?,
                scopes: serde_json::from_str(&scopes)?,
                grant_generation,
            }),
        })
    }

    pub(crate) fn subject_active(
        conn: &Connection,
        tenant_id: &str,
        subject: &str,
    ) -> Result<bool> {
        if let Some(key_id) = subject.strip_prefix("agent:") {
            let state: Option<String> = conn
                .query_row(
                    "SELECT state FROM agent_keys WHERE tenant_id = ?1 AND key_id = ?2",
                    params![tenant_id, key_id],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(state.as_deref() == Some("active"))
        } else {
            Ok(crate::authz::tenant_role(conn, tenant_id, subject)?.is_some())
        }
    }
}
