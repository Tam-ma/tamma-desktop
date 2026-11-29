//! First-class connector for an existing self-hosted Lawh copy.
//!
//! * One explicitly approved HTTPS origin per active link, bound to this workspace, a
//!   credential **reference** (the secret stays in the D8 vault) and an explicit project map.
//! * Hosted fetches refuse private, loopback, link-local, CGNAT and metadata destinations —
//!   both at link time and for every resolved address at fetch time (DNS rebinding).
//!   A private endpoint requires `mode: "local"` **and** `allow_private: true` (local daemon
//!   opt-in).
//! * Credential-bearing requests never follow redirects.
//! * External ids, comments and answers are source-qualified (`ext:<link>`); external answers
//!   never settle local decisions or workflow gates.
//! * Unlink revokes access, cancels jobs and retires cached items and external comments.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::authz::{load_project, project_level, tenant_role, Ctx, Role};
use crate::error::{LawhError, Result};
use crate::events::ev;
use crate::ids::new_id;
use crate::service::{str_field, Lawh};

/// Lawh capabilities this connector understands.
pub const SUPPORTED_CAPABILITIES: &[&str] =
    &["pages.read", "comments.read", "answers.read", "events.poll"];

/// Where the fetch runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FetchMode {
    Hosted,
    Local,
}

fn private_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || o[0] == 0
        || (o[0] == 100 && (64..=127).contains(&o[1]))
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
        || o[0] >= 240
}

fn private_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return private_v4(v4);
    }
    let s = ip.segments();
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (s[0] & 0xfe00) == 0xfc00
        || (s[0] & 0xffc0) == 0xfe80
        || (s[0] == 0xfd00 && s[1] == 0x0ec2)
}

/// `true` for destinations a hosted fetch must never reach.
pub fn is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => private_v4(v4),
        IpAddr::V6(v6) => private_v6(v6),
    }
}

fn private_host(host: &str) -> bool {
    host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.ends_with(".home.arpa")
        || host == "metadata"
        || !host.contains('.')
}

/// Canonical origin after policy checks.
pub fn validate_origin(origin: &str, mode: FetchMode, allow_private: bool) -> Result<String> {
    let bad = |why: &str| {
        LawhError::coded_invalid("LAWH.EXTERNAL.ORIGIN_INVALID", format!("origin {why}"))
    };
    if mode == FetchMode::Hosted && allow_private {
        return Err(LawhError::coded_invalid(
            "LAWH.EXTERNAL.PRIVATE_DESTINATION",
            "private endpoints are only reachable through the local daemon",
        ));
    }
    let rest = origin
        .strip_prefix("https://")
        .ok_or_else(|| bad("must use https"))?;
    let authority = rest.strip_suffix('/').unwrap_or(rest);
    if authority.is_empty()
        || authority.contains(['/', '?', '#', '@', '\\', ' '])
        || authority.chars().any(char::is_control)
    {
        return Err(bad(
            "must be scheme://host[:port] without path, query or credentials",
        ));
    }
    let authority = authority.to_ascii_lowercase();
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let (h, tail) = v6
            .split_once(']')
            .ok_or_else(|| bad("has an invalid IPv6 literal"))?;
        (h.to_owned(), tail.strip_prefix(':').map(str::to_owned))
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h.to_owned(), Some(p.to_owned())),
            None => (authority.clone(), None),
        }
    };
    if let Some(p) = &port {
        if p.parse::<u16>().ok().filter(|n| *n > 0).is_none() {
            return Err(bad("has an invalid port"));
        }
    }
    let private = match host.parse::<IpAddr>() {
        Ok(ip) => is_private_ip(ip),
        Err(_) => {
            if host.is_empty()
                || !host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
            {
                return Err(bad("has an invalid host"));
            }
            private_host(&host)
        }
    };
    if private && !(mode == FetchMode::Local && allow_private) {
        return Err(LawhError::coded_invalid(
            "LAWH.EXTERNAL.PRIVATE_DESTINATION",
            "destination is private, link-local or metadata",
        ));
    }
    Ok(format!("https://{authority}"))
}

/// Fetch-time check over every resolved address (defeats DNS rebinding).
pub fn check_resolved(addrs: &[IpAddr], mode: FetchMode, allow_private: bool) -> Result<()> {
    if addrs.is_empty() {
        return Err(LawhError::coded_invalid(
            "LAWH.EXTERNAL.RESOLVE_FAILED",
            "destination did not resolve",
        ));
    }
    if addrs.iter().any(|a| is_private_ip(*a)) && !(mode == FetchMode::Local && allow_private) {
        return Err(LawhError::coded_invalid(
            "LAWH.EXTERNAL.PRIVATE_DESTINATION",
            "destination resolved to a private address",
        ));
    }
    Ok(())
}

/// Redirect policy: credential-bearing requests never follow; credential-less requests only
/// within the exact same origin.
pub fn may_follow_redirect(link_origin: &str, location: &str, credential_bearing: bool) -> bool {
    !credential_bearing
        && (location.starts_with('/') && !location.starts_with("//")
            || location.starts_with(&format!("{link_origin}/")))
}

/// `lawh.external_link` parameters.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalLink {
    pub origin: String,
    #[serde(default = "default_label")]
    pub instance_label: String,
    #[serde(default = "default_mode")]
    pub mode: FetchMode,
    #[serde(default)]
    pub allow_private: bool,
    /// Vault reference (never the secret itself).
    pub credential_ref: String,
    /// external project id → local project slug / id.
    pub project_map: BTreeMap<String, String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

fn default_label() -> String {
    "lawh".into()
}

fn default_mode() -> FetchMode {
    FetchMode::Local
}

/// One item pulled from the external instance.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalItem {
    pub kind: String,
    pub external_id: String,
    pub external_project: String,
    #[serde(default)]
    pub page_slug: Option<String>,
    #[serde(default)]
    pub body: Value,
}

/// `lawh.external_ingest` parameters.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalIngest {
    pub link_id: String,
    pub items: Vec<ExternalItem>,
}

impl Lawh {
    /// Links an external Lawh copy to this workspace with an explicit project map.
    pub fn external_link(&self, ctx: &Ctx, p: ExternalLink) -> Result<Value> {
        let me = ctx.actor.human()?.to_owned();
        let origin = validate_origin(&p.origin, p.mode, p.allow_private)?;
        crate::ids::check_id("instance_label", &p.instance_label)?;
        if p.credential_ref.is_empty()
            || p.credential_ref.len() > 128
            || p.credential_ref.contains(char::is_whitespace)
        {
            return Err(LawhError::invalid(
                "credential_ref must be a vault reference",
            ));
        }
        if crate::scanner::scan_all(p.credential_ref.as_bytes()).is_some() {
            return Err(LawhError::invalid(
                "credential_ref must reference the vault, not contain a secret",
            ));
        }
        if p.project_map.is_empty() || p.project_map.len() > 100 {
            return Err(LawhError::invalid(
                "project_map needs 1..=100 explicit entries",
            ));
        }
        let caps: Vec<String> = p
            .capabilities
            .iter()
            .filter(|c| SUPPORTED_CAPABILITIES.contains(&c.as_str()))
            .cloned()
            .collect();
        let now = self.now();
        self.tx(|tx| {
            if tenant_role(tx, ctx.tid(), &me)?.is_none() {
                return Err(LawhError::not_found());
            }
            let mut mapped = BTreeMap::new();
            for (ext, local) in &p.project_map {
                if ext.is_empty() || ext.len() > 128 {
                    return Err(LawhError::invalid("external project ids are 1..=128 chars"));
                }
                let project = load_project(tx, ctx.tid(), local)?.ok_or_else(LawhError::not_found)?;
                if project_level(tx, ctx.tid(), &me, &project)?.is_none_or(|l| l < Role::Manager) {
                    return Err(LawhError::forbidden("linking requires manager rights on every mapped project"));
                }
                mapped.insert(ext.clone(), project.project_id);
            }
            let active: Option<i64> = tx
                .query_row("SELECT 1 FROM external_links WHERE tenant_id = ?1 AND origin = ?2 AND state = 'active'", params![ctx.tid(), origin], |r| r.get(0))
                .optional()?;
            if active.is_some() {
                return Err(LawhError::conflict("LAWH.EXTERNAL.ALREADY_LINKED", "this origin is already linked to the workspace"));
            }
            let link_id = new_id("xl", now);
            tx.execute(
                "INSERT INTO external_links (tenant_id, link_id, origin, instance_label, mode, allow_private, credential_ref, project_map, capabilities, state, created_by, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'active', ?10, ?11)",
                params![
                    ctx.tid(), link_id, origin, p.instance_label, if p.mode == FetchMode::Hosted { "hosted" } else { "local" },
                    i64::from(p.allow_private), p.credential_ref, serde_json::to_string(&mapped)?, serde_json::to_string(&caps)?, me, now
                ],
            )?;
            ev("READING_ROOM.EXTERNAL.LINKED", ctx.tid(), json!({"linkId": link_id, "mappedProjects": mapped.len(), "mode": if p.mode == FetchMode::Hosted { "hosted" } else { "local" }}))
                .emit(tx, now)?;
            Ok(json!({"linkId": link_id, "origin": origin, "projectMap": mapped, "capabilities": caps, "sourceLabel": format!("ext:{link_id}")}))
        })
    }

    pub fn external_links(&self, ctx: &Ctx) -> Result<Value> {
        ctx.actor.human()?;
        self.read(|c| {
            let mut stmt = c.prepare("SELECT link_id, origin, instance_label, mode, project_map, capabilities, state FROM external_links WHERE tenant_id = ?1 ORDER BY created_at, link_id")?;
            let rows = stmt.query_map([ctx.tid()], |r| {
                Ok(json!({
                    "linkId": r.get::<_, String>(0)?, "origin": r.get::<_, String>(1)?, "instanceLabel": r.get::<_, String>(2)?, "mode": r.get::<_, String>(3)?,
                    "projectMap": serde_json::from_str::<Value>(&r.get::<_, String>(4)?).unwrap_or(json!({})),
                    "capabilities": serde_json::from_str::<Value>(&r.get::<_, String>(5)?).unwrap_or(json!([])),
                    "state": r.get::<_, String>(6)?,
                }))
            })?;
            Ok(json!({"links": rows.collect::<rusqlite::Result<Vec<_>>>()?}))
        })
    }

    /// Stores source-labelled items for mapped projects; unmapped projects are rejected.
    pub fn external_ingest(&self, ctx: &Ctx, p: ExternalIngest) -> Result<Value> {
        let me = ctx.actor.human()?.to_owned();
        if p.items.len() > 500 {
            return Err(LawhError::invalid("at most 500 items per ingest"));
        }
        let now = self.now();
        self.tx(|tx| {
            let link: Option<(String, String)> = tx
                .query_row("SELECT project_map, state FROM external_links WHERE tenant_id = ?1 AND link_id = ?2", params![ctx.tid(), p.link_id], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            let (map, state) = link.ok_or_else(LawhError::not_found)?;
            if state != "active" {
                return Err(LawhError::not_found());
            }
            let map: BTreeMap<String, String> = serde_json::from_str(&map)?;
            let label = format!("ext:{}", p.link_id);
            let (mut stored, mut rejected) = (0usize, 0usize);
            for item in &p.items {
                let Some(local) = map.get(&item.external_project) else {
                    rejected += 1;
                    continue;
                };
                if !["page", "comment", "answer"].contains(&item.kind.as_str()) || item.external_id.is_empty() || item.external_id.len() > 128 {
                    rejected += 1;
                    continue;
                }
                let project = load_project(tx, ctx.tid(), local)?.ok_or_else(LawhError::not_found)?;
                // Same bar as `external_link`: only project managers may import remote content.
                if project_level(tx, ctx.tid(), &me, &project)?.is_none_or(|l| l < Role::Manager) {
                    rejected += 1;
                    continue;
                }
                let qualified = format!("{label}:{}", item.external_id);
                tx.execute(
                    "INSERT INTO external_items (tenant_id, link_id, kind, external_id, local_project, body, source_label, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT(tenant_id, link_id, kind, external_id) DO UPDATE SET body = excluded.body",
                    params![ctx.tid(), p.link_id, item.kind, qualified, local, item.body.to_string(), label, now],
                )?;
                if item.kind == "comment" {
                    if let Some(slug) = &item.page_slug {
                        let page: Option<String> = tx
                            .query_row("SELECT page_id FROM pages WHERE tenant_id = ?1 AND project_id = ?2 AND slug = ?3", params![ctx.tid(), local, slug], |r| r.get(0))
                            .optional()?;
                        if let Some(page_id) = page {
                            let text: String = item.body.get("text").and_then(Value::as_str).unwrap_or_default().chars().take(8000).collect();
                            tx.execute(
                                "INSERT OR IGNORE INTO comments (tenant_id, comment_id, project_id, page_id, thread_id, body, author_kind, author_id, from_decider, client_id, source, created_at, updated_at)
                                 VALUES (?1, ?2, ?3, ?4, ?2, ?5, 'external', ?6, 0, ?7, ?8, ?9, ?9)",
                                params![ctx.tid(), new_id("cm", now), local, page_id, text, qualified, crate::crypto::sha256_hex(qualified.as_bytes())[..32].to_owned(), label, now],
                            )?;
                        }
                    }
                }
                stored += 1;
            }
            tx.execute(
                "INSERT INTO external_jobs (tenant_id, job_id, link_id, kind, state, created_at) VALUES (?1, ?2, ?3, 'ingest', 'done', ?4)",
                params![ctx.tid(), new_id("xj", now), p.link_id, now],
            )?;
            Ok(json!({"stored": stored, "rejected": rejected, "sourceLabel": label}))
        })
    }

    /// Queues a background sync job (cancelled on unlink).
    pub fn external_enqueue(&self, ctx: &Ctx, link_id: &str, kind: &str) -> Result<String> {
        ctx.actor.human()?;
        let now = self.now();
        self.tx(|tx| {
            let state: Option<String> = tx
                .query_row("SELECT state FROM external_links WHERE tenant_id = ?1 AND link_id = ?2", params![ctx.tid(), link_id], |r| r.get(0))
                .optional()?;
            if state.as_deref() != Some("active") {
                return Err(LawhError::not_found());
            }
            let id = new_id("xj", now);
            tx.execute("INSERT INTO external_jobs (tenant_id, job_id, link_id, kind, state, created_at) VALUES (?1, ?2, ?3, ?4, 'queued', ?5)", params![ctx.tid(), id, link_id, kind, now])?;
            Ok(id)
        })
    }

    /// Unlinks: revokes access, cancels jobs, retires cached items and external comments.
    pub fn external_unlink(&self, ctx: &Ctx, p: Value) -> Result<Value> {
        let me = ctx.actor.human()?.to_owned();
        let link_id = str_field(&p, "link_id")?;
        let now = self.now();
        self.tx(|tx| {
            let row: Option<String> = tx
                .query_row("SELECT state FROM external_links WHERE tenant_id = ?1 AND link_id = ?2", params![ctx.tid(), link_id], |r| r.get(0))
                .optional()?;
            if row.as_deref() != Some("active") {
                return Err(LawhError::not_found());
            }
            if tenant_role(tx, ctx.tid(), &me)?.is_none_or(|r| r < Role::Manager) {
                return Err(LawhError::forbidden("unlinking requires a manager workspace grant"));
            }
            let label = format!("ext:{link_id}");
            tx.execute("UPDATE external_links SET state = 'unlinked' WHERE tenant_id = ?1 AND link_id = ?2", params![ctx.tid(), link_id])?;
            let cancelled = tx.execute("UPDATE external_jobs SET state = 'cancelled' WHERE tenant_id = ?1 AND link_id = ?2 AND state IN ('queued', 'running')", params![ctx.tid(), link_id])?;
            let purged = tx.execute("DELETE FROM external_items WHERE tenant_id = ?1 AND link_id = ?2", params![ctx.tid(), link_id])?;
            let retired = tx.execute(
                "UPDATE comments SET state = 'deleted', body = '', updated_at = ?3 WHERE tenant_id = ?1 AND source = ?2 AND state != 'deleted'",
                params![ctx.tid(), label, now],
            )?;
            ev("READING_ROOM.EXTERNAL.UNLINKED", ctx.tid(), json!({"linkId": link_id, "cancelledJobs": cancelled, "purgedItems": purged, "retiredComments": retired}))
                .emit(tx, now)?;
            Ok(json!({"linkId": link_id, "state": "unlinked", "cancelledJobs": cancelled, "purgedItems": purged, "retiredComments": retired}))
        })
    }

    /// Cached item count for a link (cache retirement evidence).
    pub fn external_item_count(&self, ctx: &Ctx, link_id: &str) -> Result<i64> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM external_items WHERE tenant_id = ?1 AND link_id = ?2",
                params![ctx.tid(), link_id],
                |r| r.get(0),
            )?)
        })
    }
}
