//! Hosted Lawh mirror: the local catalog stays the source of truth, and a signed-in Tamma
//! account mirrors one local workspace to its hosted workspace on Tamma's Cloudflare.
//!
//! * **Offline queue.** Every local publish, answer and comment in a linked workspace writes a
//!   `hosted_outbox` row in the **same transaction** as the change itself, under a
//!   deterministic key (`pub-<remote>-<page>-v<n>`, `ans-<remote>-<answer>`, `cmt-<remote>-<comment>`). The host
//!   drains it in order whenever it is online (on change, on reconnect, periodically and after a
//!   restart); the key is sent as the hosted idempotency key, so a retry after a lost reply is
//!   a replay, never a duplicate. Nothing is dropped: a row leaves `pending` only as `done`,
//!   `blocked` (the secret scanner refused it) or `failed` (the hosted side refused it).
//! * **Scanner first.** Every byte of an outgoing request (files, decision wording, notes and
//!   comment text) passes [`crate::scanner::scan_all`] right before it is handed to the host;
//!   a hit blocks the row and nothing leaves the machine.
//! * **Inbound once.** Hosted change-feed events are applied in sequence order, each at most
//!   once (`hosted_inbound` + the link cursor). A web answer becomes a normal local answer
//!   (`Lawh::answer`, compare-and-swap on the local sequence, idempotency key `hosted-<seq>`),
//!   so a settled decision resumes its workflow gate through the usual gate outbox.
//! * **Conflicts.** The drain pushes before it pulls. A local answer already resumed its gate
//!   locally, so it wins: on a hosted CAS conflict it is resubmitted against the hosted
//!   sequence it lost to. A web answer that is older than a local answer still queued or
//!   already pushed is kept as history only.
//!
//! * **Opt-in and minimisation.** Nothing is mirrored unless the signed-in account turned
//!   hosted Lawh on ([`Lawh::set_hosted_consent`], default off; the host checks it before every
//!   pass). What goes up is minimised first ([`crate::minimize::Minimizer`]: home folders,
//!   environment values, context-store content and long logs), then scanned.
//! * **Data rights.** [`Lawh::hosted_forget`] clears the local mirror after a hosted erasure;
//!   consent changes, exports and erasures are recorded as content-free `WORKSPACE.HOSTED.*`
//!   events.
//!
//! Hosted ids never leave the link row; events carry only opaque ids and counts.

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Value};

use crate::authz::{load_project, tenant_role};
use crate::blobs::object_key;
use crate::error::{ErrorKind, LawhError, Result};
use crate::events::ev;
use crate::scanner::scan_all;
use crate::service::Lawh;

/// Idempotency-key / client-id prefix of everything this Desktop sends.
pub const LOCAL_PREFIX: &str = "desktop-";
/// Idempotency-key / client-id prefix of everything applied from the hosted feed.
pub const REMOTE_PREFIX: &str = "hosted-";
/// Hosted comment bodies are capped at 4000 characters.
const HOSTED_COMMENT_MAX: usize = 4000;
/// Hosted CAS conflicts tolerated for one queued answer before it is marked failed.
const MAX_CONFLICT_RETRIES: i64 = 5;

/// The hosted workspace a local workspace mirrors to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostedLink {
    pub tenant_id: String,
    pub principal: String,
    pub remote_tenant: String,
    pub remote_account: String,
    pub cursor: i64,
}

/// One queued request, built and scanned, ready to send.
#[derive(Debug, Clone, PartialEq)]
pub struct HostedOp {
    pub op_key: String,
    pub kind: String,
    pub method: &'static str,
    /// Path on the hosted app origin (`/api/t/<remote>/p/<project>/pages/<page>/<action>`).
    pub path: String,
    pub body: Value,
}

/// What the host learned from sending one op.
#[derive(Debug, Clone, PartialEq)]
pub enum SendOutcome {
    /// 2xx with the hosted response.
    Done(Value),
    /// The hosted side answered with an HTTP error status and body.
    Rejected(u16, Value),
    /// No usable answer (offline, timeout, 5xx): retried later, in order.
    Transient(String),
}

/// Summary of one applied feed page.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyReport {
    pub applied: usize,
    pub history: usize,
    pub skipped: usize,
    pub cursor: i64,
}

fn link_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<HostedLink> {
    Ok(HostedLink {
        tenant_id: r.get(0)?,
        principal: r.get(1)?,
        remote_tenant: r.get(2)?,
        remote_account: r.get(3)?,
        cursor: r.get(4)?,
    })
}

const LINK_COLS: &str = "tenant_id, principal, remote_tenant, remote_account, cursor";

pub(crate) fn link_for(conn: &Connection, tenant_id: &str) -> Result<Option<HostedLink>> {
    Ok(conn
        .query_row(
            &format!("SELECT {LINK_COLS} FROM hosted_links WHERE tenant_id = ?1"),
            [tenant_id],
            link_row,
        )
        .optional()?)
}

fn insert_op(
    conn: &Connection,
    op_key: &str,
    tenant_id: &str,
    kind: &str,
    page_id: &str,
    target: &Value,
    now: i64,
) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO hosted_outbox (op_key, tenant_id, kind, page_id, target, state, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6, ?6)",
        params![op_key, tenant_id, kind, page_id, target.to_string(), now],
    )?;
    Ok(())
}

/// Queues a committed page version (inside the commit transaction).
pub(crate) fn enqueue_publish(
    conn: &Connection,
    tenant_id: &str,
    page_id: &str,
    version: i64,
    now: i64,
) -> Result<()> {
    let Some(link) = link_for(conn, tenant_id)? else {
        return Ok(());
    };
    let key = format!("pub-{}-{page_id}-v{version}", link.remote_tenant);
    insert_op(
        conn,
        &key,
        tenant_id,
        "publish",
        page_id,
        &json!({"pageId": page_id, "version": version}),
        now,
    )
}

/// Queues a local answer (inside the answer transaction). Answers applied from the hosted feed
/// are never sent back.
pub(crate) fn enqueue_answer(
    conn: &Connection,
    tenant_id: &str,
    page_id: &str,
    decision_id: &str,
    answer_id: &str,
    idempotency_key: Option<&str>,
    now: i64,
) -> Result<()> {
    if idempotency_key.is_some_and(|k| k.starts_with(REMOTE_PREFIX)) {
        return Ok(());
    }
    let Some(link) = link_for(conn, tenant_id)? else {
        return Ok(());
    };
    insert_op(
        conn,
        &format!("ans-{}-{answer_id}", link.remote_tenant),
        tenant_id,
        "answer",
        page_id,
        &json!({"answerId": answer_id, "decisionId": decision_id}),
        now,
    )
}

/// Queues a local comment (inside the comment transaction). Comments applied from the hosted
/// feed are never sent back.
pub(crate) fn enqueue_comment(
    conn: &Connection,
    tenant_id: &str,
    page_id: &str,
    comment_id: &str,
    client_id: &str,
    now: i64,
) -> Result<()> {
    if client_id.starts_with(REMOTE_PREFIX) {
        return Ok(());
    }
    let Some(link) = link_for(conn, tenant_id)? else {
        return Ok(());
    };
    insert_op(
        conn,
        &format!("cmt-{}-{comment_id}", link.remote_tenant),
        tenant_id,
        "comment",
        page_id,
        &json!({"commentId": comment_id}),
        now,
    )
}

fn slugs(conn: &Connection, tenant_id: &str, page_id: &str) -> Result<Option<(String, String)>> {
    Ok(conn
        .query_row(
            "SELECT j.slug, p.slug FROM pages p JOIN projects j ON j.tenant_id = p.tenant_id AND j.project_id = p.project_id
             WHERE p.tenant_id = ?1 AND p.page_id = ?2 AND p.deleted = 0",
            params![tenant_id, page_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

fn page_path(link: &HostedLink, project: &str, page: &str, action: &str) -> String {
    format!(
        "/api/t/{}/p/{project}/pages/{page}/{action}",
        link.remote_tenant
    )
}

/// Hosted slugs are `[a-z0-9_-]{1,64}`; local slugs already are (see `ids::check_slug`).
/// A minimised JSON string (other values pass through: absent wording stays absent).
fn min_str(min: &crate::minimize::Minimizer, v: &Value) -> Value {
    match v.as_str() {
        Some(t) => json!(min.text(t)),
        None => v.clone(),
    }
}

/// Valid account keys are hex digests (never the account subject itself).
fn check_account_key(key: &str) -> Result<()> {
    if key.len() < 16 || key.len() > 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(LawhError::invalid("invalid account key"));
    }
    Ok(())
}

fn hosted_slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// What one queued row turned into when built.
enum Built {
    Send(HostedOp),
    /// Nothing to send (version revoked, notes-only answer, someone else's answer): done.
    Skip(&'static str),
    Block(String),
}

impl Lawh {
    // ---------------------------------------------------------------- consent and data rights

    /// Whether the Tamma account `account_key` turned hosted Lawh on (default: off).
    pub fn hosted_consent(&self, account_key: &str) -> Result<bool> {
        check_account_key(account_key)?;
        self.read(|c| {
            Ok(c.query_row(
                "SELECT enabled FROM hosted_consent WHERE account_key = ?1",
                [account_key],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
                == Some(1))
        })
    }

    /// Records the account's choice (`WORKSPACE.HOSTED.CONSENT_CHANGED` in `principal`'s
    /// personal workspace). Returns `{optedIn, changed}`.
    pub fn set_hosted_consent(
        &self,
        principal: &str,
        account_key: &str,
        enabled: bool,
    ) -> Result<Value> {
        check_account_key(account_key)?;
        let tenant = self.personal_tenant(principal)?;
        let now = self.now();
        let changed = self.tx(|tx| {
            let prior: Option<i64> = tx
                .query_row("SELECT enabled FROM hosted_consent WHERE account_key = ?1", [account_key], |r| r.get(0))
                .optional()?;
            if prior == Some(i64::from(enabled)) {
                return Ok(false);
            }
            tx.execute(
                "INSERT INTO hosted_consent (account_key, enabled, changed_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(account_key) DO UPDATE SET enabled = excluded.enabled, changed_at = excluded.changed_at",
                params![account_key, i64::from(enabled), now],
            )?;
            ev("WORKSPACE.HOSTED.CONSENT_CHANGED", &tenant.tenant_id, json!({"enabled": enabled})).emit(tx, now)?;
            Ok(true)
        })?;
        self.flush();
        Ok(json!({"optedIn": enabled, "changed": changed}))
    }

    /// Records a hosted export (`WORKSPACE.HOSTED.EXPORTED`: counts only, never the content or
    /// where it was saved).
    pub fn hosted_record_export(&self, principal: &str, pages: u64, bytes: u64) -> Result<()> {
        let tenant = self.personal_tenant(principal)?;
        let now = self.now();
        self.tx(|tx| {
            ev(
                "WORKSPACE.HOSTED.EXPORTED",
                &tenant.tenant_id,
                json!({"pages": pages, "bytes": bytes}),
            )
            .emit(tx, now)?;
            Ok(())
        })?;
        self.flush();
        Ok(())
    }

    /// After a hosted erasure (`scope`: `workspace` or `account`): drops the link, the whole
    /// offline queue, the hosted page / decision state and the applied-event log of
    /// `principal`'s personal workspace, turns the account's consent off, and records
    /// `WORKSPACE.HOSTED.ERASED` with counts. Local pages, answers and comments stay.
    pub fn hosted_forget(
        &self,
        principal: &str,
        account_key: &str,
        scope: &str,
        remote_counts: &Value,
    ) -> Result<Value> {
        check_account_key(account_key)?;
        if !matches!(scope, "workspace" | "account") {
            return Err(LawhError::invalid("invalid erasure scope"));
        }
        let tenant = self.personal_tenant(principal)?;
        let now = self.now();
        let count = |v: &Value, k: &str| v[k].as_u64().unwrap_or(0);
        let out = self.tx(|tx| {
            let t = &tenant.tenant_id;
            let queued: i64 = tx.query_row("SELECT COUNT(*) FROM hosted_outbox WHERE tenant_id = ?1", [t], |r| r.get(0))?;
            for table in ["hosted_outbox", "hosted_pages", "hosted_decisions", "hosted_inbound", "hosted_links"] {
                tx.execute(&format!("DELETE FROM {table} WHERE tenant_id = ?1"), [t])?;
            }
            tx.execute(
                "INSERT INTO hosted_consent (account_key, enabled, changed_at) VALUES (?1, 0, ?2)
                 ON CONFLICT(account_key) DO UPDATE SET enabled = 0, changed_at = excluded.changed_at",
                params![account_key, now],
            )?;
            ev("WORKSPACE.HOSTED.ERASED", t, json!({
                "scope": scope,
                "localQueued": queued,
                "pages": count(remote_counts, "pages"),
                "answers": count(remote_counts, "answers"),
                "comments": count(remote_counts, "comments"),
            }))
            .emit(tx, now)?;
            Ok(json!({"localQueued": queued, "optedIn": false}))
        })?;
        self.flush();
        Ok(out)
    }
}

impl Lawh {
    // ---------------------------------------------------------------- linking

    /// Links `principal`'s personal workspace to its hosted workspace (idempotent). A first
    /// link, or a link to a different hosted workspace, queues every current page, then the
    /// person's own current answers and comments made before the link, so the hosted copy is
    /// complete; the queue drains in order.
    pub fn hosted_link(
        &self,
        principal: &str,
        remote_tenant: &str,
        remote_account: &str,
    ) -> Result<HostedLink> {
        crate::service::check_account(principal)?;
        if !hosted_slug(remote_tenant) || remote_account.is_empty() || remote_account.len() > 128 {
            return Err(LawhError::invalid("invalid hosted workspace"));
        }
        let tenant = self.personal_tenant(principal)?;
        let now = self.now();
        self.tx(|tx| {
            let prior = link_for(tx, &tenant.tenant_id)?;
            if let Some(l) = &prior {
                if l.remote_tenant == remote_tenant && l.principal == principal {
                    if l.remote_account != remote_account {
                        tx.execute("UPDATE hosted_links SET remote_account = ?2 WHERE tenant_id = ?1", params![tenant.tenant_id, remote_account])?;
                    }
                    return Ok(HostedLink { remote_account: remote_account.to_owned(), ..l.clone() });
                }
                // Another hosted workspace: start over against it (the old queue is kept as history).
                tx.execute("UPDATE hosted_outbox SET state = 'failed', last_error = 'LAWH.HOSTED.RELINKED', updated_at = ?2 WHERE tenant_id = ?1 AND state = 'pending'", params![tenant.tenant_id, now])?;
                tx.execute("DELETE FROM hosted_pages WHERE tenant_id = ?1", [&tenant.tenant_id])?;
                tx.execute("DELETE FROM hosted_decisions WHERE tenant_id = ?1", [&tenant.tenant_id])?;
                tx.execute("DELETE FROM hosted_links WHERE tenant_id = ?1", [&tenant.tenant_id])?;
            }
            tx.execute(
                "INSERT INTO hosted_links (tenant_id, principal, remote_tenant, remote_account, cursor, linked_at) VALUES (?1, ?2, ?3, ?4, 0, ?5)",
                params![tenant.tenant_id, principal, remote_tenant, remote_account, now],
            )?;
            let pages: Vec<(String, i64)> = {
                let mut stmt = tx.prepare(
                    "SELECT page_id, current_version FROM pages WHERE tenant_id = ?1 AND deleted = 0 AND current_version > 0 ORDER BY created_at, page_id",
                )?;
                let rows = stmt.query_map([&tenant.tenant_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            for (page_id, version) in pages {
                enqueue_publish(tx, &tenant.tenant_id, &page_id, version, now)?;
            }
            // Answers and comments made here before this link (offline, or before signing in)
            // follow their pages, oldest first. Only the person's own current answer to each
            // open decision goes up: older answers are already history locally.
            let answers: Vec<(String, String, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT d.page_id, d.decision_id, a.answer_id FROM decisions d
                     JOIN decision_answers a ON a.tenant_id = d.tenant_id AND a.decision_id = d.decision_id
                     JOIN pages p ON p.tenant_id = d.tenant_id AND p.page_id = d.page_id AND p.deleted = 0
                     WHERE d.tenant_id = ?1 AND d.status != 'withdrawn' AND a.account_id = ?2 AND a.option_id IS NOT NULL
                       AND a.seq = (SELECT MAX(x.seq) FROM decision_answers x WHERE x.tenant_id = d.tenant_id AND x.decision_id = d.decision_id)
                     ORDER BY a.created_at, a.answer_id",
                )?;
                let rows = stmt.query_map(params![tenant.tenant_id, principal], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            for (page_id, decision_id, answer_id) in answers {
                enqueue_answer(tx, &tenant.tenant_id, &page_id, &decision_id, &answer_id, None, now)?;
            }
            let comments: Vec<(String, String, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT c.page_id, c.comment_id, c.client_id FROM comments c
                     JOIN pages p ON p.tenant_id = c.tenant_id AND p.page_id = c.page_id AND p.deleted = 0
                     WHERE c.tenant_id = ?1 AND c.author_id = ?2 AND c.state != 'deleted'
                     ORDER BY c.created_at, c.comment_id",
                )?;
                let rows = stmt.query_map(params![tenant.tenant_id, principal], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            for (page_id, comment_id, client_id) in comments {
                enqueue_comment(tx, &tenant.tenant_id, &page_id, &comment_id, &client_id, now)?;
            }
            link_for(tx, &tenant.tenant_id)?.ok_or_else(|| LawhError::internal("hosted link vanished"))
        })
    }

    /// The link of `principal`'s personal workspace, if any (never provisions).
    pub fn hosted_link_for(&self, principal: &str) -> Result<Option<HostedLink>> {
        self.read(|c| {
            let tenant: Option<String> = c
                .query_row(
                    "SELECT tenant_id FROM tenants WHERE owner_account = ?1 AND kind = 'personal'",
                    [principal],
                    |r| r.get(0),
                )
                .optional()?;
            match tenant {
                Some(t) => link_for(c, &t),
                None => Ok(None),
            }
        })
    }

    /// Every linked workspace (the host syncs each).
    pub fn hosted_links(&self) -> Result<Vec<HostedLink>> {
        self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {LINK_COLS} FROM hosted_links ORDER BY tenant_id"
            ))?;
            let rows = stmt.query_map([], link_row)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    // ---------------------------------------------------------------- outbound

    /// The next pending ops of one linked workspace, built and scanned, in queue order. Rows the
    /// scanner refuses are blocked here and never returned.
    pub fn hosted_next_ops(&self, tenant_id: &str, limit: usize) -> Result<Vec<HostedOp>> {
        let rows: Vec<(String, String, String, String)> = self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT op_key, kind, page_id, target FROM hosted_outbox WHERE tenant_id = ?1 AND state = 'pending' ORDER BY id LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![tenant_id, i64::try_from(limit).unwrap_or(16)], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })?;
        let mut out = Vec::new();
        for (op_key, kind, page_id, target) in rows {
            let target: Value = serde_json::from_str(&target)?;
            let built = self.build_op(tenant_id, &op_key, &kind, &page_id, &target);
            let now = self.now();
            match built {
                Ok(Built::Send(op)) => out.push(op),
                Ok(Built::Skip(why)) => self.hosted_finish(&op_key, "done", Some(why), now)?,
                Ok(Built::Block(rule)) => {
                    tracing::warn!(op = %kind, rule = %rule, "hosted lawh: secret scanner blocked an outgoing change");
                    self.hosted_finish(&op_key, "blocked", Some(&rule), now)?;
                }
                Err(e) if e.kind == ErrorKind::NotFound => {
                    self.hosted_finish(&op_key, "done", Some("LAWH.HOSTED.GONE"), now)?
                }
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }

    fn hosted_finish(&self, op_key: &str, state: &str, note: Option<&str>, now: i64) -> Result<()> {
        self.read(|c| {
            c.execute(
                "UPDATE hosted_outbox SET state = ?2, last_error = ?3, updated_at = ?4 WHERE op_key = ?1 AND state = 'pending'",
                params![op_key, state, note, now],
            )?;
            Ok(())
        })
    }

    fn build_op(
        &self,
        tenant_id: &str,
        op_key: &str,
        kind: &str,
        page_id: &str,
        target: &Value,
    ) -> Result<Built> {
        let (link, slugs) =
            self.read(|c| Ok((link_for(c, tenant_id)?, slugs(c, tenant_id, page_id)?)))?;
        let link = link.ok_or_else(LawhError::not_found)?;
        let (project, page) = slugs.ok_or_else(LawhError::not_found)?;
        if !hosted_slug(&project) || !hosted_slug(&page) {
            return Ok(Built::Skip("LAWH.HOSTED.SLUG"));
        }
        match kind {
            "publish" => self.build_publish(&link, op_key, page_id, target, &project, &page),
            "answer" => self.build_answer(&link, op_key, target, &project, &page),
            "comment" => self.build_comment(&link, op_key, target, &project, &page),
            _ => Ok(Built::Skip("LAWH.HOSTED.KIND")),
        }
    }

    fn build_publish(
        &self,
        link: &HostedLink,
        op_key: &str,
        page_id: &str,
        target: &Value,
        project: &str,
        page: &str,
    ) -> Result<Built> {
        use base64::Engine;
        let version = target["version"].as_i64().unwrap_or(0);
        let tenant = self
            .tenant_by_id(&link.tenant_id)?
            .ok_or_else(LawhError::not_found)?;
        let (state, files, decisions) = self.read(|c| {
            let state: Option<String> = c
                .query_row(
                    "SELECT state FROM versions WHERE tenant_id = ?1 AND page_id = ?2 AND version = ?3",
                    params![link.tenant_id, page_id, version],
                    |r| r.get(0),
                )
                .optional()?;
            let files: Vec<(String, String, String)> = {
                let mut stmt = c.prepare("SELECT path, sha256, object_id FROM manifests WHERE tenant_id = ?1 AND page_id = ?2 AND version = ?3 ORDER BY path")?;
                let rows = stmt.query_map(params![link.tenant_id, page_id, version], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            // The decisions as they stand in this version (withdrawn keys are not republished).
            let decisions: Vec<(String, String)> = {
                let mut stmt = c.prepare(
                    "SELECT d.key, r.wording FROM decisions d JOIN decision_revisions r ON r.tenant_id = d.tenant_id AND r.decision_id = d.decision_id
                     WHERE d.tenant_id = ?1 AND d.page_id = ?2 AND d.status != 'withdrawn'
                       AND r.revision = (SELECT MAX(x.revision) FROM decision_revisions x WHERE x.tenant_id = d.tenant_id AND x.decision_id = d.decision_id AND x.page_version <= ?3)
                     ORDER BY d.key",
                )?;
                let rows = stmt.query_map(params![link.tenant_id, page_id, version], |r| Ok((r.get(0)?, r.get(1)?)))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            Ok((state, files, decisions))
        })?;
        if state.as_deref() != Some("live") {
            return Ok(Built::Skip("LAWH.HOSTED.VERSION_GONE"));
        }
        let min = &self.cfg.hosted_minimizer;
        let mut out_files = Vec::with_capacity(files.len());
        for (path, sha, oid) in &files {
            let plain = self.read(|c| self.plain_object(c, &tenant, sha, oid))?;
            // A secret blocks the change as written (the person sees why), before minimising.
            if let Some(rule) = scan_all(&plain) {
                return Ok(Built::Block(rule.to_owned()));
            }
            // Context-store data never goes up; text is minimised, then scanned again.
            let Some(plain) = min.file(path, &plain) else {
                continue;
            };
            if let Some(rule) = scan_all(&plain) {
                return Ok(Built::Block(rule.to_owned()));
            }
            out_files.push(json!({"path": path, "contentBase64": base64::engine::general_purpose::STANDARD.encode(&plain)}));
        }
        let mut out_decisions = Vec::with_capacity(decisions.len());
        for (key, wording) in decisions {
            if let Some(rule) = scan_all(wording.as_bytes()) {
                return Ok(Built::Block(rule.to_owned()));
            }
            let w: Value = serde_json::from_str(&wording)?;
            let options: Vec<Value> = w["options"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .enumerate()
                // Locally the first option is the recommended one (`decisions.rs`); hosted Lawh
                // reads an explicit flag.
                .map(|(i, o)| json!({"id": o["id"], "label": min_str(min, &o["label"]), "detail": min_str(min, &o["detail"]), "recommended": i == 0}))
                .collect();
            out_decisions.push(json!({"key": key, "question": min_str(min, &w["question"]), "context": min_str(min, &w["context"]), "options": options}));
        }
        let decisions = Value::Array(out_decisions);
        if let Some(rule) = scan_all(decisions.to_string().as_bytes()) {
            return Ok(Built::Block(rule.to_owned()));
        }
        Ok(Built::Send(HostedOp {
            op_key: op_key.to_owned(),
            kind: "publish".into(),
            method: "POST",
            path: page_path(link, project, page, "versions"),
            body: json!({"files": out_files, "decisions": decisions, "idempotencyKey": format!("{LOCAL_PREFIX}{op_key}")}),
        }))
    }

    fn build_answer(
        &self,
        link: &HostedLink,
        op_key: &str,
        target: &Value,
        project: &str,
        page: &str,
    ) -> Result<Built> {
        let answer_id = target["answerId"].as_str().unwrap_or_default();
        let row: Option<(String, Option<String>, String, String, String)> = self.read(|c| {
            Ok(c.query_row(
                "SELECT a.account_id, a.option_id, a.notes, d.key, d.page_id FROM decision_answers a JOIN decisions d ON d.tenant_id = a.tenant_id AND d.decision_id = a.decision_id
                 WHERE a.tenant_id = ?1 AND a.answer_id = ?2",
                params![link.tenant_id, answer_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?)
        })?;
        let Some((account, option, notes, key, page_id)) = row else {
            return Ok(Built::Skip("LAWH.HOSTED.GONE"));
        };
        if account != link.principal {
            return Ok(Built::Skip("LAWH.HOSTED.OTHER_ACCOUNT"));
        }
        let Some(option) = option else {
            return Ok(Built::Skip("LAWH.HOSTED.NOTES_ONLY"));
        };
        if let Some(rule) = scan_all(notes.as_bytes()) {
            return Ok(Built::Block(rule.to_owned()));
        }
        let notes = self.cfg.hosted_minimizer.text(&notes);
        if let Some(rule) = scan_all(notes.as_bytes()) {
            return Ok(Built::Block(rule.to_owned()));
        }
        let expected: i64 = self.read(|c| {
            Ok(c.query_row(
                "SELECT remote_seq FROM hosted_decisions WHERE tenant_id = ?1 AND page_id = ?2 AND decision_key = ?3",
                params![link.tenant_id, page_id, key],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0))
        })?;
        let mut body = json!({"decisionKey": key, "optionId": option, "expectedSeq": expected, "idempotencyKey": format!("{LOCAL_PREFIX}{op_key}")});
        if !notes.is_empty() {
            body["notes"] = json!(notes.chars().take(4000).collect::<String>());
        }
        Ok(Built::Send(HostedOp {
            op_key: op_key.to_owned(),
            kind: "answer".into(),
            method: "POST",
            path: page_path(link, project, page, "answers"),
            body,
        }))
    }

    fn build_comment(
        &self,
        link: &HostedLink,
        op_key: &str,
        target: &Value,
        project: &str,
        page: &str,
    ) -> Result<Built> {
        let comment_id = target["commentId"].as_str().unwrap_or_default();
        let row: Option<(String, String, Option<String>, String)> = self.read(|c| {
            Ok(c.query_row(
                "SELECT author_id, body, section_id, state FROM comments WHERE tenant_id = ?1 AND comment_id = ?2",
                params![link.tenant_id, comment_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?)
        })?;
        let Some((author, body, section, state)) = row else {
            return Ok(Built::Skip("LAWH.HOSTED.GONE"));
        };
        if author != link.principal || state == "deleted" {
            return Ok(Built::Skip("LAWH.HOSTED.OTHER_ACCOUNT"));
        }
        if let Some(rule) = scan_all(body.as_bytes()) {
            return Ok(Built::Block(rule.to_owned()));
        }
        let body = self.cfg.hosted_minimizer.text(&body);
        if body.trim().is_empty() {
            return Ok(Built::Skip("LAWH.HOSTED.EMPTY"));
        }
        if let Some(rule) = scan_all(body.as_bytes()) {
            return Ok(Built::Block(rule.to_owned()));
        }
        let mut out = json!({"body": body.chars().take(HOSTED_COMMENT_MAX).collect::<String>(), "clientId": format!("{LOCAL_PREFIX}{op_key}")});
        if let Some(s) = section.filter(|s| hosted_slug(s)) {
            out["sectionId"] = json!(s);
        }
        Ok(Built::Send(HostedOp {
            op_key: op_key.to_owned(),
            kind: "comment".into(),
            method: "POST",
            path: page_path(link, project, page, "comments"),
            body: out,
        }))
    }

    /// Records what sending `op` produced. Returns `true` when the drain may continue with the
    /// next op, `false` when it must stop and retry later (order is kept).
    pub fn hosted_sent(
        &self,
        tenant_id: &str,
        op: &HostedOp,
        outcome: &SendOutcome,
    ) -> Result<bool> {
        let now = self.now();
        match outcome {
            SendOutcome::Transient(code) => {
                self.read(|c| {
                    c.execute(
                        "UPDATE hosted_outbox SET attempts = attempts + 1, last_error = ?2, updated_at = ?3 WHERE op_key = ?1 AND state = 'pending'",
                        params![op.op_key, code, now],
                    )?;
                    Ok(())
                })?;
                Ok(false)
            }
            SendOutcome::Done(resp) => {
                self.tx(|tx| {
                    let page_id: String = tx.query_row("SELECT page_id FROM hosted_outbox WHERE op_key = ?1", [&op.op_key], |r| r.get(0))?;
                    match op.kind.as_str() {
                        "publish" => {
                            let local: i64 = tx
                                .query_row("SELECT target FROM hosted_outbox WHERE op_key = ?1", [&op.op_key], |r| r.get::<_, String>(0))
                                .map(|t| serde_json::from_str::<Value>(&t).ok().and_then(|v| v["version"].as_i64()).unwrap_or(0))?;
                            tx.execute(
                                "INSERT INTO hosted_pages (tenant_id, page_id, remote_version, local_version) VALUES (?1, ?2, ?3, ?4)
                                 ON CONFLICT(tenant_id, page_id) DO UPDATE SET remote_version = excluded.remote_version, local_version = MAX(hosted_pages.local_version, excluded.local_version)",
                                params![tenant_id, page_id, resp["version"].as_i64().unwrap_or(0), local],
                            )?;
                        }
                        "answer" => {
                            if let (Some(key), Some(seq)) = (op.body["decisionKey"].as_str(), resp["answerSeq"].as_i64()) {
                                tx.execute(
                                    "INSERT INTO hosted_decisions (tenant_id, page_id, decision_key, remote_seq, pushed_seq) VALUES (?1, ?2, ?3, ?4, ?4)
                                     ON CONFLICT(tenant_id, page_id, decision_key) DO UPDATE SET remote_seq = MAX(hosted_decisions.remote_seq, excluded.remote_seq), pushed_seq = MAX(hosted_decisions.pushed_seq, excluded.pushed_seq)",
                                    params![tenant_id, page_id, key, seq],
                                )?;
                            }
                        }
                        _ => {}
                    }
                    tx.execute("UPDATE hosted_outbox SET state = 'done', last_error = NULL, updated_at = ?2 WHERE op_key = ?1", params![op.op_key, now])?;
                    Ok(())
                })?;
                Ok(true)
            }
            SendOutcome::Rejected(status, body) => {
                // A CAS conflict on an answer: the local answer already resumed its gate, so it
                // wins: resubmit it against the hosted sequence it lost to.
                if *status == 409 && op.kind == "answer" {
                    if let (Some(seq), Some(key)) =
                        (body["answerSeq"].as_i64(), op.body["decisionKey"].as_str())
                    {
                        let conflicts = self.tx(|tx| {
                            let page_id: String = tx.query_row("SELECT page_id FROM hosted_outbox WHERE op_key = ?1", [&op.op_key], |r| r.get(0))?;
                            tx.execute(
                                "INSERT INTO hosted_decisions (tenant_id, page_id, decision_key, remote_seq) VALUES (?1, ?2, ?3, ?4)
                                 ON CONFLICT(tenant_id, page_id, decision_key) DO UPDATE SET remote_seq = MAX(hosted_decisions.remote_seq, excluded.remote_seq)",
                                params![tenant_id, page_id, key, seq],
                            )?;
                            // Counted apart from `attempts`: an answer that waited offline for
                            // many ticks still gets its full conflict budget on reconnect.
                            tx.execute(
                                "UPDATE hosted_outbox SET conflicts = conflicts + 1, last_error = 'LAWH.HOSTED.CONFLICT', updated_at = ?2 WHERE op_key = ?1",
                                params![op.op_key, now],
                            )?;
                            Ok(tx.query_row("SELECT conflicts FROM hosted_outbox WHERE op_key = ?1", [&op.op_key], |r| r.get::<_, i64>(0))?)
                        })?;
                        if conflicts < MAX_CONFLICT_RETRIES {
                            return Ok(true);
                        }
                    }
                }
                // 401: the seat is gone or expired; keep everything queued until sign-in works again.
                if *status == 401 {
                    return self.hosted_sent(
                        tenant_id,
                        op,
                        &SendOutcome::Transient("LAWH.HOSTED.UNAUTHENTICATED".into()),
                    );
                }
                let code = match (status, body["reason"].as_str()) {
                    (422, Some(r)) => format!("LAWH.HOSTED.REFUSED.{r}"),
                    _ => format!("LAWH.HOSTED.HTTP_{status}"),
                };
                self.hosted_finish(&op.op_key, "failed", Some(&code), now)?;
                Ok(true)
            }
        }
    }

    // ---------------------------------------------------------------- inbound

    /// Applies one page of the hosted change feed (events after the link cursor, in order).
    pub fn hosted_apply(&self, tenant_id: &str, events: &[Value]) -> Result<ApplyReport> {
        let mut report = ApplyReport::default();
        for e in events {
            let link = self
                .read(|c| link_for(c, tenant_id))?
                .ok_or_else(LawhError::not_found)?;
            let Some(seq) = e["seq"].as_i64() else {
                report.skipped += 1;
                continue;
            };
            if seq <= link.cursor {
                report.skipped += 1;
                continue;
            }
            let outcome = self.apply_one(&link, seq, e)?;
            match outcome {
                "applied" => report.applied += 1,
                "history" | "unmapped" | "conflict" | "rejected" => report.history += 1,
                _ => report.skipped += 1,
            }
            let now = self.now();
            self.tx(|tx| {
                tx.execute(
                    "INSERT OR IGNORE INTO hosted_inbound (tenant_id, remote_seq, kind, outcome, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![tenant_id, seq, e["kind"].as_str().unwrap_or("unknown"), outcome, now],
                )?;
                tx.execute("UPDATE hosted_links SET cursor = MAX(cursor, ?2) WHERE tenant_id = ?1", params![tenant_id, seq])?;
                Ok(())
            })?;
            report.cursor = seq;
        }
        if report.cursor == 0 {
            report.cursor = self
                .read(|c| link_for(c, tenant_id))?
                .map_or(0, |l| l.cursor);
        }
        self.flush();
        Ok(report)
    }

    /// The local account a hosted account maps to: the link's own seat is the linking
    /// principal; another seat only if a local member `tamma:<account>` exists.
    fn map_account(&self, link: &HostedLink, account: &str) -> Result<Option<String>> {
        if account == link.remote_account {
            return Ok(Some(link.principal.clone()));
        }
        let local = format!("tamma:{account}");
        let member = self.read(|c| tenant_role(c, &link.tenant_id, &local))?;
        Ok(member.map(|_| local))
    }

    fn local_page(&self, link: &HostedLink, project: &str, page: &str) -> Result<Option<String>> {
        self.read(|c| {
            let Some(p) = load_project(c, &link.tenant_id, project)? else {
                return Ok(None);
            };
            Ok(c.query_row(
                "SELECT page_id FROM pages WHERE tenant_id = ?1 AND project_id = ?2 AND slug = ?3 AND deleted = 0",
                params![link.tenant_id, p.project_id, page],
                |r| r.get(0),
            )
            .optional()?)
        })
    }

    fn apply_one(&self, link: &HostedLink, seq: i64, e: &Value) -> Result<&'static str> {
        let project = e["project"].as_str().unwrap_or_default();
        let page = e["page"].as_str().unwrap_or_default();
        let Some(page_id) = self.local_page(link, project, page)? else {
            return Ok("unknown");
        };
        match e["kind"].as_str() {
            Some("answer") => self.apply_answer(link, seq, &page_id, e),
            Some("comment") => self.apply_comment(link, seq, &page_id, e),
            Some("version") => Ok("seen"),
            _ => Ok("unknown"),
        }
    }

    fn apply_answer(
        &self,
        link: &HostedLink,
        seq: i64,
        page_id: &str,
        e: &Value,
    ) -> Result<&'static str> {
        let key = e["decisionKey"].as_str().unwrap_or_default().to_owned();
        let remote_seq = e["answerSeq"].as_i64().unwrap_or(0);
        let pushed: i64 = self.tx(|tx| {
            tx.execute(
                "INSERT INTO hosted_decisions (tenant_id, page_id, decision_key, remote_seq) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(tenant_id, page_id, decision_key) DO UPDATE SET remote_seq = MAX(hosted_decisions.remote_seq, excluded.remote_seq)",
                params![link.tenant_id, page_id, key, remote_seq],
            )?;
            Ok(tx.query_row(
                "SELECT pushed_seq FROM hosted_decisions WHERE tenant_id = ?1 AND page_id = ?2 AND decision_key = ?3",
                params![link.tenant_id, page_id, key],
                |r| r.get(0),
            )?)
        })?;
        if e["idempotencyKey"]
            .as_str()
            .is_some_and(|k| k.starts_with(LOCAL_PREFIX))
        {
            return Ok("echo");
        }
        let Some(actor) = self.map_account(link, e["account"].as_str().unwrap_or_default())? else {
            return Ok("unmapped");
        };
        let decision: Option<(String, i64, i64)> = self.read(|c| {
            Ok(c.query_row(
                "SELECT decision_id, current_revision, answer_seq FROM decisions WHERE tenant_id = ?1 AND page_id = ?2 AND key = ?3 AND status != 'withdrawn'",
                params![link.tenant_id, page_id, key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?)
        })?;
        let Some((decision_id, revision, local_seq)) = decision else {
            return Ok("unknown");
        };
        // A local answer still queued, or pushed after this one, wins: keep the web answer as history.
        let queued: i64 = self.read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM hosted_outbox WHERE tenant_id = ?1 AND kind = 'answer' AND state = 'pending' AND json_extract(target, '$.decisionId') = ?2",
                params![link.tenant_id, decision_id],
                |r| r.get(0),
            )?)
        })?;
        if queued > 0 || remote_seq < pushed {
            return Ok("history");
        }
        let ctx = self.human_ctx(&actor, Some(&link.tenant_id))?;
        let notes = e["notes"]
            .as_str()
            .filter(|n| !n.trim().is_empty())
            .map(str::to_owned);
        let params = crate::decisions::AnswerParams {
            decision_id,
            revision,
            option_id: e["optionId"].as_str().map(str::to_owned),
            notes,
            expected_seq: local_seq,
            idempotency_key: Some(format!("{REMOTE_PREFIX}{}-{seq}", link.remote_tenant)),
        };
        match self.answer(&ctx, params) {
            Ok(_) => Ok("applied"),
            Err(err) if err.kind == ErrorKind::Conflict => Ok("conflict"),
            Err(err)
                if matches!(
                    err.kind,
                    ErrorKind::Invalid | ErrorKind::Forbidden | ErrorKind::NotFound
                ) =>
            {
                Ok("rejected")
            }
            Err(err) => Err(err),
        }
    }

    fn apply_comment(
        &self,
        link: &HostedLink,
        seq: i64,
        page_id: &str,
        e: &Value,
    ) -> Result<&'static str> {
        if e["clientId"]
            .as_str()
            .is_some_and(|k| k.starts_with(LOCAL_PREFIX))
        {
            return Ok("echo");
        }
        let Some(actor) = self.map_account(link, e["account"].as_str().unwrap_or_default())? else {
            return Ok("unmapped");
        };
        let body = e["body"].as_str().unwrap_or_default();
        if body.trim().is_empty() {
            return Ok("rejected");
        }
        let ctx = self.human_ctx(&actor, Some(&link.tenant_id))?;
        let post = crate::comments::CommentPost {
            project: None,
            page: page_id.to_owned(),
            version: None,
            section_id: e["sectionId"].as_str().map(str::to_owned),
            section_title: None,
            quote: None,
            body: body.to_owned(),
            client_id: format!("{REMOTE_PREFIX}{seq}"),
        };
        match self.comment_post(&ctx, post) {
            Ok(_) => Ok("applied"),
            Err(err)
                if matches!(
                    err.kind,
                    ErrorKind::Invalid
                        | ErrorKind::Forbidden
                        | ErrorKind::NotFound
                        | ErrorKind::Conflict
                ) =>
            {
                Ok("rejected")
            }
            Err(err) => Err(err),
        }
    }

    // ---------------------------------------------------------------- status

    /// Queue and link state for `principal` (no hosted ids beyond the link's own).
    pub fn hosted_status(&self, principal: &str) -> Result<Value> {
        let Some(link) = self.hosted_link_for(principal)? else {
            return Ok(json!({"linked": false, "pending": 0, "blocked": 0, "failed": 0}));
        };
        self.read(|c| {
            let count = |state: &str| -> Result<i64> {
                Ok(c.query_row("SELECT COUNT(*) FROM hosted_outbox WHERE tenant_id = ?1 AND state = ?2", params![link.tenant_id, state], |r| r.get(0))?)
            };
            let last: Option<String> = c
                .query_row(
                    "SELECT last_error FROM hosted_outbox WHERE tenant_id = ?1 AND state IN ('pending', 'blocked', 'failed') AND last_error IS NOT NULL ORDER BY updated_at DESC, id DESC LIMIT 1",
                    [&link.tenant_id],
                    |r| r.get(0),
                )
                .optional()?;
            let mut v = json!({
                "linked": true, "workspaceId": link.tenant_id, "remoteTenant": link.remote_tenant, "cursor": link.cursor,
                "pending": count("pending")?, "blocked": count("blocked")?, "failed": count("failed")?,
            });
            if let Some(code) = last {
                v["lastError"] = json!(code);
            }
            Ok(v)
        })
    }

    /// Hosted state of one page: `hosted` (the hosted copy has the current version and nothing
    /// is queued), `queued` (changes wait for the drain), `blocked` (the scanner kept a change
    /// back), `failed`, or `local` (not linked). Also returns the hosted path parts.
    pub fn hosted_page(
        &self,
        principal: &str,
        workspace: Option<&str>,
        project: Option<&str>,
        page: &str,
    ) -> Result<Value> {
        let ctx = self.human_ctx(principal, workspace)?;
        let mut lookup = json!({"page": page});
        if let Some(p) = project {
            lookup["project"] = json!(p);
        }
        self.read(|c| {
            let (proj, row) = self.resolve_page(c, &ctx, &lookup, crate::authz::Need::Read)?;
            let link = link_for(c, ctx.tid())?;
            let Some(link) = link else {
                return Ok(json!({"state": "local", "pageId": row.page_id, "project": proj.slug, "page": row.slug, "version": row.current_version}));
            };
            let count = |state: &str| -> Result<i64> {
                Ok(c.query_row(
                    "SELECT COUNT(*) FROM hosted_outbox WHERE tenant_id = ?1 AND page_id = ?2 AND state = ?3",
                    params![ctx.tid(), row.page_id, state],
                    |r| r.get(0),
                )?)
            };
            let hosted: Option<i64> = c
                .query_row(
                    "SELECT local_version FROM hosted_pages WHERE tenant_id = ?1 AND page_id = ?2",
                    params![ctx.tid(), row.page_id],
                    |r| r.get(0),
                )
                .optional()?;
            let (pending, blocked, failed) = (count("pending")?, count("blocked")?, count("failed")?);
            let state = if blocked > 0 {
                "blocked"
            } else if pending > 0 {
                "queued"
            } else if hosted.is_some_and(|v| v >= row.current_version) {
                "hosted"
            } else if failed > 0 {
                "failed"
            } else {
                "queued"
            };
            Ok(json!({
                "state": state, "pageId": row.page_id, "project": proj.slug, "page": row.slug, "version": row.current_version,
                "remoteTenant": link.remote_tenant, "pending": pending, "blocked": blocked, "failed": failed,
                "onHosted": hosted.is_some(),
            }))
        })
    }

    /// Decrypted bytes of one stored object (any key epoch).
    fn plain_object(
        &self,
        conn: &Connection,
        tenant: &crate::authz::Tenant,
        sha: &str,
        oid: &str,
    ) -> Result<Vec<u8>> {
        let epoch: i64 = conn.query_row(
            "SELECT key_epoch FROM blobs WHERE tenant_id = ?1 AND sha256 = ?2 AND object_id = ?3",
            params![tenant.tenant_id, sha, oid],
            |r| r.get(0),
        )?;
        let keys = self.keys_in(conn, tenant, epoch)?;
        let stored = self
            .blobs
            .get(&tenant.tenant_id, &object_key(&tenant.tenant_id, sha, oid)?)?;
        crate::blobs::decrypt_object(&keys, &tenant.tenant_id, sha, oid, &stored)
    }
}
