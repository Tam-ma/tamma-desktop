//! The Lawh runtime: catalog connection, tenancy, receipts, outbox drain and RPC dispatch.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::authz::{tenant_role, tenant_row, Actor, Ctx, Role, Tenant, TENANT_COLS};
use crate::blobs::BlobStore;
use crate::crypto::{derive_tenant_keys, sha256_hex, unwrap_seed, wrap_seed, Key, TenantKeys};
use crate::error::{LawhError, Result};
use crate::events::{ev, pending, EventSink};
use crate::ids::{check_slug, new_id, short_code};

/// Milliseconds since the Unix epoch.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

pub fn system_clock() -> Clock {
    Arc::new(|| {
        let d = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
    })
}

/// Fault injection for crash / race tests.
#[derive(Debug, Default)]
pub struct Faults(Mutex<HashMap<String, u32>>);

/// Named fault points.
pub const FAULT_POINTS: &[&str] = &[
    "publish.commit.before_catalog",
    "gate.before_resume",
    "gate.after_resume",
    "gc.before_delete",
];

impl Faults {
    pub fn new() -> Arc<Faults> {
        Arc::new(Faults::default())
    }

    pub fn arm(&self, point: &str, times: u32) {
        if let Ok(mut m) = self.0.lock() {
            m.insert(point.to_owned(), times);
        }
    }

    pub fn clear(&self) {
        if let Ok(mut m) = self.0.lock() {
            m.clear();
        }
    }

    pub fn hit(&self, point: &str) -> Result<()> {
        let mut m = self
            .0
            .lock()
            .map_err(|_| LawhError::internal("fault table poisoned"))?;
        if let Some(n) = m.get_mut(point) {
            if *n > 0 {
                *n -= 1;
                return Err(LawhError::new(
                    crate::error::ErrorKind::Internal,
                    "LAWH.FAULT.INJECTED",
                    "injected fault",
                ));
            }
        }
        Ok(())
    }
}

/// Runtime configuration.
#[derive(Clone)]
pub struct LawhConfig {
    /// Daemon-private directory (catalog, root key, blobs).
    pub dir: PathBuf,
    pub clock: Clock,
    pub faults: Arc<Faults>,
    /// Audience for signed content URLs.
    pub content_audience: String,
    /// What is stripped from hosted uploads (home folders, environment values, context-store
    /// content, long logs). The daemon adds the context folder.
    pub hosted_minimizer: crate::minimize::Minimizer,
}

impl std::fmt::Debug for LawhConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LawhConfig")
            .field("dir", &self.dir)
            .field("content_audience", &self.content_audience)
            .finish_non_exhaustive()
    }
}

impl LawhConfig {
    pub fn new(dir: PathBuf) -> LawhConfig {
        LawhConfig {
            dir,
            clock: system_clock(),
            faults: Faults::new(),
            content_audience: "tamma-local-reader".to_owned(),
            hosted_minimizer: crate::minimize::Minimizer::local(None),
        }
    }
}

/// The runtime (one catalog writer per process).
pub struct Lawh {
    pub(crate) cfg: LawhConfig,
    pub(crate) conn: Mutex<Connection>,
    pub(crate) blobs: BlobStore,
    root_key: Key,
    sink: EventSink,
    drain: Mutex<()>,
}

impl std::fmt::Debug for Lawh {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lawh")
            .field("cfg", &self.cfg)
            .finish_non_exhaustive()
    }
}

/// Every RPC method (`reading_room.*` aliases map onto the same handlers).
pub const METHODS: &[&str] = &[
    "lawh.workspaces",
    "lawh.workspace_create",
    "lawh.member_set",
    "lawh.project_create",
    "lawh.project_grant",
    "lawh.projects",
    "lawh.publish",
    "lawh.publish_start",
    "lawh.publish_upload",
    "lawh.publish_commit",
    "lawh.publish_document",
    "lawh.pages",
    "lawh.read",
    "lawh.content_url",
    "lawh.search",
    "lawh.decisions",
    "lawh.inbox",
    "lawh.decision_answer",
    "lawh.comments",
    "lawh.comment_post",
    "lawh.comment_reply",
    "lawh.comment_resolve",
    "lawh.comment_delete",
    "lawh.events",
    "lawh.live_ticket",
    "lawh.agent_pair",
    "lawh.gate_bind",
    "lawh.gates",
    "lawh.external_link",
    "lawh.external_links",
    "lawh.external_ingest",
    "lawh.external_unlink",
    "lawh.gc",
];

#[derive(Debug, Deserialize)]
struct Envelope {
    #[serde(default)]
    workspace: Option<String>,
    #[serde(default)]
    agent_key: Option<String>,
}

impl Lawh {
    /// Opens (or creates) the runtime under `cfg.dir`.
    pub fn open(cfg: LawhConfig, sink: EventSink) -> Result<Lawh> {
        std::fs::create_dir_all(&cfg.dir)?;
        restrict(&cfg.dir);
        let root_key = load_root_key(&cfg.dir)?;
        let conn = crate::db::open(&cfg.dir.join("lawh.sqlite"))?;
        let blobs = BlobStore::new(cfg.dir.join("objects"))?;
        Ok(Lawh {
            cfg,
            conn: Mutex::new(conn),
            blobs,
            root_key,
            sink,
            drain: Mutex::new(()),
        })
    }

    pub fn handles(method: &str) -> bool {
        canonical_method(method).is_some_and(|m| METHODS.contains(&m.as_str()))
    }

    pub fn config(&self) -> &LawhConfig {
        &self.cfg
    }

    pub fn now(&self) -> i64 {
        (self.cfg.clock)()
    }

    pub(crate) fn lock(&self) -> Result<MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| LawhError::internal("catalog lock poisoned"))
    }

    /// Runs `f` in one IMMEDIATE transaction (commit on `Ok`, roll back on `Err`).
    pub(crate) fn tx<T>(
        &self,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    }

    pub(crate) fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let conn = self.lock()?;
        f(&conn)
    }

    /// Purpose keys for one tenant epoch.
    pub(crate) fn keys(&self, tenant: &Tenant, epoch: i64) -> Result<TenantKeys> {
        let wrapped: Vec<u8> = self.read(|c| {
            Ok(c.query_row(
                "SELECT wrapped_seed FROM tenants WHERE tenant_id = ?1",
                [&tenant.tenant_id],
                |r| r.get(0),
            )?)
        })?;
        self.keys_from(tenant, &wrapped, epoch)
    }

    pub(crate) fn keys_from(
        &self,
        tenant: &Tenant,
        wrapped: &[u8],
        epoch: i64,
    ) -> Result<TenantKeys> {
        let seed = unwrap_seed(
            &self.root_key,
            &tenant.tenant_id,
            tenant.generation,
            wrapped,
        )?;
        Ok(derive_tenant_keys(
            &seed,
            &tenant.tenant_id,
            u32::try_from(epoch).unwrap_or(1),
        ))
    }

    pub(crate) fn keys_in(
        &self,
        conn: &Connection,
        tenant: &Tenant,
        epoch: i64,
    ) -> Result<TenantKeys> {
        let wrapped: Vec<u8> = conn.query_row(
            "SELECT wrapped_seed FROM tenants WHERE tenant_id = ?1",
            [&tenant.tenant_id],
            |r| r.get(0),
        )?;
        self.keys_from(tenant, &wrapped, epoch)
    }

    // ---------------------------------------------------------------- tenancy

    fn available_short_code(
        conn: &Connection,
        mut generate: impl FnMut() -> String,
    ) -> Result<String> {
        loop {
            let s = generate();
            let taken: Option<i64> = conn
                .query_row("SELECT 1 FROM tenants WHERE short = ?1", [&s], |r| r.get(0))
                .optional()?;
            if taken.is_none() {
                return Ok(s);
            }
        }
    }

    fn insert_tenant(
        conn: &Connection,
        root: &Key,
        account: &str,
        slug: &str,
        kind: &str,
        now: i64,
    ) -> Result<Tenant> {
        let tenant_id = new_id("tn", now);
        let short = Self::available_short_code(conn, || short_code(6))?;
        let seed = Key::random();
        let generation = 1;
        let wrapped = wrap_seed(root, &tenant_id, generation, &seed)?;
        let fts_table = format!("fts_{}", &sha256_hex(tenant_id.as_bytes())[..20]);
        conn.execute(
            "INSERT INTO tenants (tenant_id, short, slug, kind, owner_account, generation, wrapped_seed, fts_table, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![tenant_id, short, slug, kind, account, generation, wrapped, fts_table, now],
        )?;
        crate::db::create_tenant_fts(conn, &fts_table)?;
        conn.execute(
            "INSERT INTO memberships (tenant_id, account_id, role, created_at) VALUES (?1, ?2, 'owner', ?3)",
            params![tenant_id, account, now],
        )?;
        let default_project = new_id("pj", now);
        conn.execute(
            "INSERT INTO projects (tenant_id, project_id, slug, title, created_at) VALUES (?1, ?2, 'default', 'Default', ?3)",
            params![tenant_id, default_project, now],
        )?;
        ev(
            "WORKSPACE.TENANT.PROVISIONED",
            &tenant_id,
            json!({"kind": kind, "generation": generation}),
        )
        .emit(conn, now)?;
        conn.query_row(
            &format!("SELECT {TENANT_COLS} FROM tenants WHERE tenant_id = ?1"),
            [&tenant_id],
            tenant_row,
        )
        .map_err(Into::into)
    }

    /// The account's personal workspace (idempotent provisioning).
    pub fn personal_tenant(&self, account: &str) -> Result<Tenant> {
        check_account(account)?;
        let now = self.now();
        let root = self.root_key.clone();
        let t = self.tx(|tx| {
            if let Some(t) = tx
                .query_row(
                    &format!("SELECT {TENANT_COLS} FROM tenants WHERE owner_account = ?1 AND kind = 'personal'"),
                    [account],
                    tenant_row,
                )
                .optional()?
            {
                return Ok(t);
            }
            Self::insert_tenant(tx, &root, account, "personal", "personal", now)
        })?;
        self.flush();
        Ok(t)
    }

    /// Creates a team workspace owned by `account`.
    pub fn create_team(&self, account: &str, slug: &str) -> Result<Tenant> {
        check_account(account)?;
        check_slug("slug", slug)?;
        let now = self.now();
        let root = self.root_key.clone();
        let t = self.tx(|tx| Self::insert_tenant(tx, &root, account, slug, "team", now))?;
        self.flush();
        Ok(t)
    }

    /// Resolves the requested workspace among the account's **joined** workspaces.
    pub fn resolve_workspace(&self, account: &str, workspace: Option<&str>) -> Result<Tenant> {
        let Some(w) = workspace else {
            return self.personal_tenant(account);
        };
        let found: Vec<Tenant> = self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {} FROM tenants t JOIN memberships m ON m.tenant_id = t.tenant_id
                 WHERE m.account_id = ?1 AND (t.tenant_id = ?2 OR t.slug = ?2) ORDER BY t.tenant_id",
                TENANT_COLS.split(", ").map(|c| format!("t.{c}")).collect::<Vec<_>>().join(", ")
            ))?;
            let rows = stmt.query_map(params![account, w], tenant_row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        match found.len() {
            0 => Err(LawhError::not_found()),
            1 => found.into_iter().next().ok_or_else(LawhError::not_found),
            _ => found.into_iter().find(|t| t.tenant_id == w).ok_or_else(|| {
                LawhError::invalid("workspace slug is ambiguous; pass the workspace id")
            }),
        }
    }

    pub(crate) fn tenant_by_id(&self, tenant_id: &str) -> Result<Option<Tenant>> {
        self.read(|c| {
            Ok(c.query_row(
                &format!("SELECT {TENANT_COLS} FROM tenants WHERE tenant_id = ?1"),
                [tenant_id],
                tenant_row,
            )
            .optional()?)
        })
    }

    /// Human context for `account` in `workspace` (personal by default).
    pub fn human_ctx(&self, account: &str, workspace: Option<&str>) -> Result<Ctx> {
        let tenant = self.resolve_workspace(account, workspace)?;
        if tenant.state != "active" {
            return Err(LawhError::not_found());
        }
        Ok(Ctx {
            tenant,
            actor: Actor::Human(account.to_owned()),
        })
    }

    // ---------------------------------------------------------------- receipts

    /// Replays a stored response for `(tenant, actor, operation, key)` or returns the digest
    /// to store; a reused key with a different request is a 409.
    pub(crate) fn receipt_lookup(
        conn: &Connection,
        ctx: &Ctx,
        op: &str,
        key: Option<&str>,
        request: &Value,
    ) -> Result<(String, Option<Value>)> {
        let digest = sha256_hex(serde_json::to_string(request)?.as_bytes());
        let Some(key) = key else {
            return Ok((digest, None));
        };
        if key.is_empty() || key.len() > 128 {
            return Err(LawhError::invalid(
                "idempotency_key must be 1..=128 characters",
            ));
        }
        let row: Option<(String, String)> = conn
            .query_row(
                "SELECT digest, response FROM receipts WHERE tenant_id = ?1 AND actor = ?2 AND operation = ?3 AND receipt_key = ?4",
                params![ctx.tid(), ctx.actor.id(), op, key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match row {
            Some((d, _)) if d != digest => Err(LawhError::conflict(
                "LAWH.RECEIPT.REUSED",
                "idempotency key reused with a different request",
            )),
            Some((_, resp)) => {
                let mut v: Value = serde_json::from_str(&resp)?;
                v["replayed"] = json!(true);
                Ok((digest, Some(v)))
            }
            None => Ok((digest, None)),
        }
    }

    pub(crate) fn receipt_store(
        conn: &Connection,
        ctx: &Ctx,
        op: &str,
        key: Option<&str>,
        digest: &str,
        response: &Value,
        now: i64,
    ) -> Result<()> {
        if let Some(key) = key {
            conn.execute(
                "INSERT INTO receipts (tenant_id, actor, operation, receipt_key, digest, response, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![ctx.tid(), ctx.actor.id(), op, key, digest, serde_json::to_string(response)?, now],
            )?;
        }
        Ok(())
    }

    // ---------------------------------------------------------------- outbox

    /// Drains committed events to the sink in order; returns how many were delivered.
    pub fn flush(&self) -> usize {
        let Ok(_guard) = self.drain.lock() else {
            return 0;
        };
        let mut delivered = 0;
        loop {
            let batch = match self.read(|c| pending(c, 128)) {
                Ok(b) => b,
                Err(_) => return delivered,
            };
            if batch.is_empty() {
                return delivered;
            }
            for (id, event) in batch {
                if (self.sink)(&event).is_err() {
                    return delivered;
                }
                if self
                    .read(|c| Ok(c.execute("UPDATE outbox SET delivered = 1 WHERE id = ?1", [id])?))
                    .is_err()
                {
                    return delivered;
                }
                delivered += 1;
            }
        }
    }

    /// Undelivered outbox rows.
    pub fn outbox_pending(&self) -> Result<usize> {
        self.read(|c| {
            let n: i64 =
                c.query_row("SELECT COUNT(*) FROM outbox WHERE delivered = 0", [], |r| {
                    r.get(0)
                })?;
            Ok(usize::try_from(n).unwrap_or(0))
        })
    }

    /// Restart recovery: abandons expired staging, redelivers the outbox.
    pub fn recover(&self) -> Result<Value> {
        let tenants: Vec<String> = self.read(|c| {
            let mut stmt = c.prepare("SELECT tenant_id FROM tenants ORDER BY tenant_id")?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        let mut reaped = 0;
        for t in &tenants {
            reaped += self.reap_staging(t)?;
        }
        let delivered = self.flush();
        let pending_gates = self.pending_gate_resumes()?.len();
        Ok(
            json!({"tenants": tenants.len(), "reapedUploads": reaped, "delivered": delivered, "pendingGates": pending_gates}),
        )
    }

    // ---------------------------------------------------------------- dispatch

    /// Dispatches one RPC: `principal` is the OS-authenticated local account.
    pub fn call(&self, method: &str, principal: &str, params: Value) -> Result<Value> {
        let method =
            canonical_method(method).ok_or_else(|| LawhError::invalid("unknown method"))?;
        let mut params = match params {
            Value::Null => json!({}),
            v @ Value::Object(_) => v,
            _ => return Err(LawhError::invalid("params must be an object")),
        };
        let env: Envelope = serde_json::from_value(json!({
            "workspace": params.get("workspace").cloned().unwrap_or(Value::Null),
            "agent_key": params.get("agent_key").cloned().unwrap_or(Value::Null),
        }))
        .map_err(|_| LawhError::invalid("workspace / agent_key must be strings"))?;
        if let Some(map) = params.as_object_mut() {
            map.remove("workspace");
            map.remove("agent_key");
        }
        let ctx = match env.agent_key.as_deref() {
            Some(cred) => {
                let ctx = self.authenticate_agent(cred)?;
                if let Some(w) = env.workspace.as_deref() {
                    if w != ctx.tenant.tenant_id && w != ctx.tenant.slug {
                        return Err(LawhError::unauthenticated("LAWH.AUTH.INVALID"));
                    }
                }
                ctx
            }
            None => {
                check_account(principal)?;
                if method == "lawh.workspace_create" || method == "lawh.workspaces" {
                    // Account-level calls run before a workspace is selected.
                    self.personal_tenant(principal)?;
                }
                self.human_ctx(principal, env.workspace.as_deref())?
            }
        };
        let out = self.dispatch(&method, &ctx, params);
        self.flush();
        out
    }

    fn dispatch(&self, method: &str, ctx: &Ctx, p: Value) -> Result<Value> {
        match method {
            "lawh.workspaces" => self.rpc_workspaces(ctx),
            "lawh.workspace_create" => self.rpc_workspace_create(ctx, p),
            "lawh.member_set" => self.rpc_member_set(ctx, p),
            "lawh.project_create" => self.rpc_project_create(ctx, p),
            "lawh.project_grant" => self.rpc_project_grant(ctx, p),
            "lawh.projects" => self.rpc_projects(ctx),
            "lawh.publish" => self.publish(ctx, parse(p)?),
            "lawh.publish_start" => self.publish_start(ctx, parse(p)?, None),
            "lawh.publish_upload" => self.rpc_publish_upload(ctx, p),
            "lawh.publish_commit" => self.rpc_publish_commit(ctx, p),
            "lawh.publish_document" => self.publish_document(ctx, parse(p)?),
            "lawh.pages" => self.pages(ctx, p),
            "lawh.read" => self.read_page(ctx, p),
            "lawh.content_url" => self.rpc_content_url(ctx, p),
            "lawh.search" => self.search(ctx, p),
            "lawh.decisions" => self.decisions(ctx, p),
            "lawh.inbox" => self.inbox(ctx),
            "lawh.decision_answer" => self.answer(ctx, parse(p)?),
            "lawh.comments" => self.comments(ctx, p),
            "lawh.comment_post" => self.comment_post(ctx, parse(p)?),
            "lawh.comment_reply" => self.comment_reply(ctx, parse(p)?),
            "lawh.comment_resolve" => self.comment_resolve(ctx, p),
            "lawh.comment_delete" => self.comment_delete(ctx, p),
            "lawh.events" => self.events(ctx, p),
            "lawh.live_ticket" => self.rpc_live_ticket(ctx, p),
            "lawh.agent_pair" => self.agent_pair(ctx, p),
            "lawh.gate_bind" => self.gate_bind(ctx, parse(p)?),
            "lawh.gates" => self.gates(ctx, p),
            "lawh.external_link" => self.external_link(ctx, parse(p)?),
            "lawh.external_links" => self.external_links(ctx),
            "lawh.external_ingest" => self.external_ingest(ctx, parse(p)?),
            "lawh.external_unlink" => self.external_unlink(ctx, p),
            "lawh.gc" => self.rpc_gc(ctx),
            _ => Err(LawhError::invalid("unknown method")),
        }
    }

    // ---------------------------------------------------------------- workspace RPCs

    fn rpc_workspaces(&self, ctx: &Ctx) -> Result<Value> {
        let account = ctx.actor.human()?.to_owned();
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT t.tenant_id, t.slug, t.kind, m.role FROM tenants t JOIN memberships m ON m.tenant_id = t.tenant_id
                 WHERE m.account_id = ?1 AND t.state = 'active' ORDER BY t.kind DESC, t.slug, t.tenant_id",
            )?;
            let rows = stmt.query_map([&account], |r| {
                Ok(json!({"workspaceId": r.get::<_, String>(0)?, "slug": r.get::<_, String>(1)?, "kind": r.get::<_, String>(2)?, "role": r.get::<_, String>(3)?}))
            })?;
            Ok(json!({"workspaces": rows.collect::<rusqlite::Result<Vec<_>>>()?}))
        })
    }

    fn rpc_workspace_create(&self, ctx: &Ctx, p: Value) -> Result<Value> {
        let account = ctx.actor.human()?.to_owned();
        let slug = str_field(&p, "slug")?;
        let t = self.create_team(&account, &slug)?;
        Ok(json!({"workspaceId": t.tenant_id, "slug": t.slug, "kind": t.kind}))
    }

    fn rpc_member_set(&self, ctx: &Ctx, p: Value) -> Result<Value> {
        let actor = ctx.actor.human()?.to_owned();
        let account = str_field(&p, "account")?;
        check_account(&account)?;
        let role = p.get("role").and_then(Value::as_str);
        let now = self.now();
        self.tx(|tx| {
            let mine = tenant_role(tx, ctx.tid(), &actor)?.ok_or_else(LawhError::not_found)?;
            if mine < Role::Admin {
                return Err(LawhError::forbidden("workspace administration requires admin"));
            }
            if account == ctx.tenant.owner_account && role.is_some_and(|r| r != "none") {
                return Err(LawhError::invalid("the workspace owner's role is fixed"));
            }
            // Only the owner may change a member at or above the caller's own level (this also
            // stops admins from editing peers or themselves).
            if let Some(current) = tenant_role(tx, ctx.tid(), &account)? {
                if mine != Role::Owner && current >= mine {
                    return Err(LawhError::forbidden("cannot change a member at or above your own role"));
                }
            }
            match role {
                Some("none") | None => {
                    if account == ctx.tenant.owner_account {
                        return Err(LawhError::invalid("the workspace owner cannot be removed"));
                    }
                    tx.execute("DELETE FROM memberships WHERE tenant_id = ?1 AND account_id = ?2", params![ctx.tid(), account])?;
                    tx.execute("DELETE FROM project_grants WHERE tenant_id = ?1 AND subject_kind = 'account' AND subject_id = ?2", params![ctx.tid(), account])?;
                }
                Some(r) => {
                    let role = Role::parse(r)?;
                    if role == Role::Owner || (ctx.tenant.kind == "personal" && account != ctx.tenant.owner_account) {
                        return Err(LawhError::invalid("personal workspaces have a single fixed owner; ownership is not assignable"));
                    }
                    if role > mine {
                        return Err(LawhError::forbidden("cannot grant above your own role"));
                    }
                    tx.execute(
                        "INSERT INTO memberships (tenant_id, account_id, role, created_at) VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT(tenant_id, account_id) DO UPDATE SET role = excluded.role",
                        params![ctx.tid(), account, role.as_str(), now],
                    )?;
                }
            }
            // Membership changes fence this tenant's live capabilities at commit.
            tx.execute("UPDATE tenants SET grant_generation = grant_generation + 1 WHERE tenant_id = ?1", [ctx.tid()])?;
            ev("WORKSPACE.GRANT.CHANGED", ctx.tid(), json!({"change": "membership", "role": role.unwrap_or("none")})).emit(tx, now)?;
            Ok(json!({"ok": true}))
        })
    }

    fn rpc_project_create(&self, ctx: &Ctx, p: Value) -> Result<Value> {
        let actor = ctx.actor.human()?.to_owned();
        let slug = str_field(&p, "slug")?;
        check_slug("slug", &slug)?;
        let title = p
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or(&slug)
            .chars()
            .take(200)
            .collect::<String>();
        let threshold = p
            .get("agreement_threshold")
            .and_then(Value::as_i64)
            .unwrap_or(1);
        if !(1..=5).contains(&threshold) {
            return Err(LawhError::invalid("agreement_threshold must be 1..=5"));
        }
        let visibility = p
            .get("visibility")
            .and_then(Value::as_str)
            .unwrap_or("members");
        if !["members", "restricted"].contains(&visibility) {
            return Err(LawhError::invalid(
                "visibility must be members | restricted",
            ));
        }
        let now = self.now();
        self.tx(|tx| {
            let mine = tenant_role(tx, ctx.tid(), &actor)?.ok_or_else(LawhError::not_found)?;
            if mine < Role::Manager {
                return Err(LawhError::forbidden("project creation requires a manager workspace grant"));
            }
            let exists: Option<i64> = tx
                .query_row("SELECT 1 FROM projects WHERE tenant_id = ?1 AND slug = ?2", params![ctx.tid(), slug], |r| r.get(0))
                .optional()?;
            if exists.is_some() {
                return Err(LawhError::conflict("LAWH.PROJECT.EXISTS", "project slug already exists in this workspace"));
            }
            let project_id = new_id("pj", now);
            tx.execute(
                "INSERT INTO projects (tenant_id, project_id, slug, title, visibility, agreement_threshold, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![ctx.tid(), project_id, slug, title, visibility, threshold, now],
            )?;
            if mine < Role::Admin {
                tx.execute(
                    "INSERT INTO project_grants (tenant_id, project_id, subject_kind, subject_id, level) VALUES (?1, ?2, 'account', ?3, 'admin')",
                    params![ctx.tid(), project_id, actor],
                )?;
            }
            ev("READING_ROOM.PROJECT.CREATED", ctx.tid(), json!({"projectId": project_id, "visibility": visibility, "agreementThreshold": threshold}))
                .project(&project_id)
                .emit(tx, now)?;
            Ok(json!({"projectId": project_id, "slug": slug}))
        })
    }

    fn rpc_project_grant(&self, ctx: &Ctx, p: Value) -> Result<Value> {
        let project_ref = str_field(&p, "project")?;
        let account = str_field(&p, "account")?;
        let level = p.get("level").and_then(Value::as_str).unwrap_or("none");
        let now = self.now();
        self.tx(|tx| {
            let project = crate::authz::project_for(tx, ctx, &project_ref, crate::authz::Need::Admin)?;
            if level == "none" {
                tx.execute(
                    "DELETE FROM project_grants WHERE tenant_id = ?1 AND project_id = ?2 AND subject_kind = 'account' AND subject_id = ?3",
                    params![ctx.tid(), project.project_id, account],
                )?;
            } else {
                let role = Role::parse(level)?;
                if role > Role::Admin {
                    return Err(LawhError::invalid("project grants stop at admin"));
                }
                if tenant_role(tx, ctx.tid(), &account)?.is_none() {
                    return Err(LawhError::invalid("grantee is not a member of this workspace"));
                }
                tx.execute(
                    "INSERT INTO project_grants (tenant_id, project_id, subject_kind, subject_id, level) VALUES (?1, ?2, 'account', ?3, ?4)
                     ON CONFLICT(tenant_id, project_id, subject_kind, subject_id) DO UPDATE SET level = excluded.level",
                    params![ctx.tid(), project.project_id, account, role.as_str()],
                )?;
            }
            tx.execute("UPDATE tenants SET grant_generation = grant_generation + 1 WHERE tenant_id = ?1", [ctx.tid()])?;
            ev("WORKSPACE.GRANT.CHANGED", ctx.tid(), json!({"change": "project", "level": level}))
                .project(&project.project_id)
                .emit(tx, now)?;
            Ok(json!({"ok": true}))
        })
    }

    fn rpc_projects(&self, ctx: &Ctx) -> Result<Value> {
        self.read(|c| {
            let projects = crate::authz::readable_projects(c, ctx)?;
            Ok(json!({"projects": projects}))
        })
    }

    pub(crate) fn rpc_gc(&self, ctx: &Ctx) -> Result<Value> {
        let account = ctx.actor.human()?.to_owned();
        let role = self.read(|c| tenant_role(c, ctx.tid(), &account))?;
        if role.is_none_or(|r| r < Role::Admin) {
            return Err(LawhError::forbidden("garbage collection requires admin"));
        }
        self.gc(ctx.tid())
    }
}

/// `reading_room.x` → `lawh.x`.
fn canonical_method(method: &str) -> Option<String> {
    if let Some(rest) = method.strip_prefix("reading_room.") {
        Some(format!("lawh.{rest}"))
    } else if method.starts_with("lawh.") {
        Some(method.to_owned())
    } else {
        None
    }
}

pub(crate) fn parse<T: serde::de::DeserializeOwned>(p: Value) -> Result<T> {
    serde_json::from_value(p).map_err(|e| LawhError::invalid(format!("invalid params: {e}")))
}

pub(crate) fn str_field(p: &Value, field: &str) -> Result<String> {
    p.get(field)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| LawhError::invalid(format!("{field} is required")))
}

pub(crate) fn check_account(account: &str) -> Result<()> {
    let ok = !account.is_empty()
        && account.len() <= 128
        && !account.chars().any(|c| c.is_control() || c.is_whitespace());
    if ok {
        Ok(())
    } else {
        Err(LawhError::invalid("invalid account principal"))
    }
}

fn load_root_key(dir: &std::path::Path) -> Result<Key> {
    let path = dir.join("root.key");
    if let Ok(bytes) = std::fs::read(&path) {
        let arr: [u8; 32] = bytes
            .try_into()
            .map_err(|_| LawhError::internal("root key has the wrong length"))?;
        return Ok(Key::from_bytes(arr));
    }
    let key = Key::random();
    let tmp = dir.join("root.key.tmp");
    std::fs::write(&tmp, key.as_bytes())?;
    restrict_file(&tmp);
    std::fs::rename(&tmp, &path)?;
    Ok(key)
}

#[cfg(unix)]
fn restrict(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn restrict(_path: &std::path::Path) {}

#[cfg(unix)]
fn restrict_file(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn restrict_file(_path: &std::path::Path) {}

#[cfg(test)]
mod catalog_failure_tests;
