//! `BrainStore`: `TAMMA_HOME/brain/brain.sqlite` (WAL).
//!
//! Persists **only opaque run metadata**. There is deliberately no column for a compiled
//! brief, acceptance checks, exact calls, watermark, prompt, graph or any other directive
//! content: the schema itself makes leaking Brain IP to disk impossible through this store.
//! The `github_seat*` tables hold the Tamma Desktop GitHub App's local state, keyed by seat
//! (gateway, tenant and seat id): ids, the event cursor and which local project each repository
//! belongs to (that mapping never leaves this computer).

use std::path::Path;
use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::Serialize;

use crate::engine::{Engine, Route};
use crate::error::{BrainClientError, BrainResult};
use crate::protocol::{SeatTier, WorkflowCatalogResponse};

/// Default production Brain origin.
pub const DEFAULT_BRAIN_URL: &str = "https://brain.tamma.dev";

const SCHEMA: &str = r"
CREATE TABLE IF NOT EXISTS workflow_consent (version INTEGER PRIMARY KEY);
CREATE TABLE IF NOT EXISTS brain_config (
    id                INTEGER PRIMARY KEY CHECK (id = 1),
    tamma_ai_enabled  INTEGER NOT NULL DEFAULT 0,
    brain_url         TEXT    NOT NULL DEFAULT 'https://brain.tamma.dev',
    device_registered INTEGER NOT NULL DEFAULT 0,
    seat_tier         TEXT    NOT NULL DEFAULT 'free',
    updated_at        TEXT    NOT NULL,
    engine            TEXT    NOT NULL DEFAULT 'full',
    lite_device_registered INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS brain_runs (
    run_id             TEXT PRIMARY KEY,
    parent_run_id      TEXT,
    depth              INTEGER NOT NULL DEFAULT 0,
    workflow_id        TEXT NOT NULL,
    pack_version       TEXT NOT NULL DEFAULT '',
    workflow_version   TEXT NOT NULL DEFAULT '',
    status             TEXT NOT NULL,
    stage_id           TEXT,
    step_seq           INTEGER NOT NULL DEFAULT 0,
    run_token          TEXT,
    receipt_chain_hash TEXT,
    escalation_code    TEXT,
    escalation_message TEXT,
    last_error_code    TEXT,
    delivers_changes   INTEGER,
    next_flow_id       TEXT,
    next_flow_version  TEXT,
    created_at         TEXT NOT NULL,
    updated_at         TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS workflow_catalog (
    cache_key    TEXT PRIMARY KEY,
    etag         TEXT,
    catalog_json TEXT NOT NULL,
    updated_at   TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS brain_runs_parent ON brain_runs(parent_run_id);
CREATE INDEX IF NOT EXISTS brain_runs_created ON brain_runs(created_at);
DROP TABLE IF EXISTS github_app;
DROP TABLE IF EXISTS github_bindings;
CREATE TABLE IF NOT EXISTS github_seat (
    seat_key          TEXT PRIMARY KEY,
    installation_id   INTEGER,
    connected_at_ms   INTEGER,
    cursor            TEXT NOT NULL DEFAULT '0',
    last_event_at_ms  INTEGER,
    last_sync_at_ms   INTEGER,
    problem           TEXT
);
CREATE TABLE IF NOT EXISTS github_seat_bindings (
    seat_key          TEXT NOT NULL,
    project_id        TEXT NOT NULL,
    project_name      TEXT NOT NULL,
    repo              TEXT NOT NULL,
    repo_id           INTEGER,
    installation_id   INTEGER,
    bound_at_ms       INTEGER,
    problem           TEXT,
    PRIMARY KEY (seat_key, project_id)
);
CREATE TABLE IF NOT EXISTS brain_local_requests (
    run_id            TEXT PRIMARY KEY,
    title             TEXT NOT NULL,
    summary           TEXT NOT NULL,
    created_at        TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS brain_local_answers (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id            TEXT NOT NULL,
    stage_id          TEXT NOT NULL,
    wait_id           TEXT NOT NULL,
    choice            TEXT NOT NULL,
    answer            TEXT NOT NULL,
    created_at        TEXT NOT NULL,
    UNIQUE(run_id, wait_id)
);
CREATE INDEX IF NOT EXISTS brain_local_answers_run ON brain_local_answers(run_id, id DESC);
CREATE TABLE IF NOT EXISTS brain_local_findings (
    run_id            TEXT NOT NULL,
    run_hex           TEXT NOT NULL,
    seq               INTEGER NOT NULL,
    wire_id           TEXT NOT NULL,
    model_id          TEXT NOT NULL,
    severity          TEXT NOT NULL,
    category          TEXT NOT NULL,
    PRIMARY KEY (run_id, model_id),
    UNIQUE (run_id, wire_id)
);
CREATE INDEX IF NOT EXISTS brain_local_findings_wire ON brain_local_findings(wire_id);
CREATE TABLE IF NOT EXISTS brain_person_rejected_stages (
    run_id            TEXT NOT NULL,
    stage_id          TEXT NOT NULL,
    wait_kind         TEXT NOT NULL,
    created_at        TEXT NOT NULL,
    PRIMARY KEY (run_id, stage_id, wait_kind)
);
";

/// Run lifecycle states.
pub mod status {
    pub const RUNNING: &str = "running";
    pub const AWAITING_CHILDREN: &str = "awaiting_children";
    /// Paused on an `await_human` decision until the person answers (or the wait expires).
    pub const AWAITING_HUMAN: &str = "awaiting_human";
    pub const COMPLETED: &str = "completed";
    pub const ESCALATED: &str = "escalated";
    pub const HALTED: &str = "halted";
    pub const CANCELLED: &str = "cancelled";
    pub const FAILED: &str = "failed";
    /// The seat lost its Tamma AI entitlement mid-run.
    pub const ENTITLEMENT_REQUIRED: &str = "entitlement_required";
    /// The pinned workflow version was retired server-side.
    pub const RETIRED: &str = "retired";
    /// The pinned cell stayed unavailable through every retry; safe to resume later.
    pub const SUSPENDED: &str = "suspended";
    /// The process stopped while the run was live (restart recovery).
    pub const INTERRUPTED: &str = "interrupted";

    pub fn is_terminal(s: &str) -> bool {
        !matches!(s, RUNNING | AWAITING_CHILDREN | AWAITING_HUMAN)
    }
}

/// Local Tamma AI settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BrainSettings {
    pub tamma_ai_enabled: bool,
    pub brain_url: String,
    pub device_registered: bool,
    pub seat_tier: SeatTier,
    pub updated_at: String,
    /// A paid seat's engine choice (`full` by default). A free seat always uses Lite.
    pub engine: Engine,
    /// Registered on Lite's own registry through `/v1/lite/devices/register` (a paid seat
    /// that chose Lite). `device_registered` is the ordinary registration.
    pub lite_device_registered: bool,
}

impl BrainSettings {
    /// Where registration and run starts go with the stored tier and choice.
    pub fn route(&self) -> Route {
        Route::for_seat(self.seat_tier, self.engine)
    }

    /// Whether this device is registered for `route`.
    pub fn registered_for(&self, route: Route) -> bool {
        if route.is_chosen_lite() {
            self.lite_device_registered
        } else {
            self.device_registered
        }
    }

    /// Whether this device is registered with `engine`'s backend. The ordinary registration
    /// reached Lite while the seat is free and the full Brain while it is paid (the store
    /// clears it when the seat moves between the two, see [`BrainStore::set_seat_tier`]).
    pub fn registered_on(&self, engine: Engine) -> bool {
        let free = self.seat_tier == SeatTier::Free;
        match engine {
            Engine::Full => !free && self.device_registered,
            Engine::Lite => self.lite_device_registered || (free && self.device_registered),
        }
    }
}

/// Request text kept strictly on this computer for a run (never sent to the server).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalRequest {
    pub title: String,
    pub summary: String,
}

/// One typed wait answer kept strictly on this computer (never sent to the server).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalWaitAnswer {
    pub run_id: String,
    pub stage_id: String,
    pub wait_id: String,
    pub choice: String,
    pub answer: String,
}

/// Mapping between an opaque wire finding id (`f-<8 hex>-<n>`) and the reviewer's local finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFinding {
    pub run_id: String,
    pub wire_id: String,
    pub model_id: String,
    pub severity: String,
    pub category: String,
}

/// Opaque run metadata row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunRecord {
    pub run_id: String,
    pub parent_run_id: Option<String>,
    pub depth: u8,
    pub workflow_id: String,
    pub pack_version: String,
    pub workflow_version: String,
    pub status: String,
    pub stage_id: Option<String>,
    pub step_seq: u32,
    /// Opaque AEAD cursor; never returned over IPC.
    #[serde(skip)]
    pub run_token: Option<String>,
    pub receipt_chain_hash: Option<String>,
    pub escalation_code: Option<String>,
    pub escalation_message: Option<String>,
    pub last_error_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivers_changes: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_flow: Option<crate::protocol::NextFlowOffer>,
    pub created_at: String,
    pub updated_at: String,
}

/// Cached server playbook catalog entry (per origin and engine).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedCatalog {
    pub etag: Option<String>,
    pub catalog: WorkflowCatalogResponse,
    pub updated_at: String,
}

/// A new run row.
#[derive(Debug, Clone)]
pub struct NewRun<'a> {
    pub run_id: &'a str,
    pub parent_run_id: Option<&'a str>,
    pub depth: u8,
    pub workflow_id: &'a str,
    pub pack_version: &'a str,
    pub workflow_version: &'a str,
    pub stage_id: &'a str,
    pub step_seq: u32,
    pub run_token: &'a str,
    pub delivers_changes: Option<bool>,
}

/// A partial update of a run row (`None` leaves a column unchanged).
#[derive(Debug, Clone, Default)]
pub struct RunUpdate<'a> {
    pub status: Option<&'a str>,
    pub stage_id: Option<&'a str>,
    pub step_seq: Option<u32>,
    pub run_token: Option<&'a str>,
    pub receipt_chain_hash: Option<&'a str>,
    pub escalation: Option<(&'a str, &'a str)>,
    pub last_error_code: Option<&'a str>,
    pub next_flow: Option<&'a crate::protocol::NextFlowOffer>,
}

/// Called after the GitHub App state was reset (see [`BrainStore::gh_reset`]).
pub type GhResetHook = std::sync::Arc<dyn Fn() + Send + Sync>;

pub struct BrainStore {
    conn: Mutex<Connection>,
    /// Bumped by every GitHub App reset, under the connection lock. Writes carry the epoch they
    /// started in and are dropped once it has moved on.
    pub(crate) gh_epoch: std::sync::atomic::AtomicU64,
    pub(crate) gh_hooks: Mutex<Vec<GhResetHook>>,
}

impl std::fmt::Debug for BrainStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrainStore").finish_non_exhaustive()
    }
}

fn now() -> String {
    crate::device::now_rfc3339()
}

impl BrainStore {
    /// Opens (creating) `dir/brain.sqlite`.
    pub fn open(dir: &Path) -> BrainResult<Self> {
        std::fs::create_dir_all(dir)?;
        let conn = Connection::open(dir.join("brain.sqlite"))?;
        Self::init(conn)
    }

    /// In-memory store (tests).
    pub fn open_in_memory() -> BrainResult<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> BrainResult<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(SCHEMA)?;
        migrate(&conn)?;
        conn.execute(
            "INSERT OR IGNORE INTO brain_config (id, updated_at) VALUES (1, ?1)",
            params![now()],
        )?;
        Ok(BrainStore {
            conn: Mutex::new(conn),
            gh_epoch: std::sync::atomic::AtomicU64::new(0),
            gh_hooks: Mutex::new(Vec::new()),
        })
    }

    pub(crate) fn lock(&self) -> BrainResult<std::sync::MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| BrainClientError::Local("brain store lock poisoned".into()))
    }

    pub fn workflow_consent(&self) -> BrainResult<bool> {
        Ok(self.lock()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM workflow_consent WHERE version=1)",
            [],
            |r| r.get(0),
        )?)
    }

    pub fn accept_workflow_consent(&self) -> BrainResult<()> {
        self.lock()?
            .execute("INSERT OR IGNORE INTO workflow_consent VALUES(1)", [])?;
        Ok(())
    }

    pub fn settings(&self) -> BrainResult<BrainSettings> {
        let c = self.lock()?;
        let s = c.query_row(
            "SELECT tamma_ai_enabled, brain_url, device_registered, seat_tier, updated_at,
                    engine, lite_device_registered
             FROM brain_config WHERE id = 1",
            [],
            |r| {
                Ok(BrainSettings {
                    tamma_ai_enabled: r.get::<_, i64>(0)? != 0,
                    brain_url: r.get(1)?,
                    device_registered: r.get::<_, i64>(2)? != 0,
                    seat_tier: SeatTier::parse(&r.get::<_, String>(3)?).unwrap_or_default(),
                    updated_at: r.get(4)?,
                    engine: Engine::parse(&r.get::<_, String>(5)?).unwrap_or_default(),
                    lite_device_registered: r.get::<_, i64>(6)? != 0,
                })
            },
        )?;
        Ok(s)
    }

    pub fn set_enabled(&self, enabled: bool) -> BrainResult<()> {
        self.lock()?.execute(
            "UPDATE brain_config SET tamma_ai_enabled = ?1, updated_at = ?2 WHERE id = 1",
            params![i64::from(enabled), now()],
        )?;
        Ok(())
    }

    pub fn set_url(&self, url: &str) -> BrainResult<()> {
        self.lock()?.execute(
            "UPDATE brain_config SET brain_url = ?1, updated_at = ?2 WHERE id = 1",
            params![url, now()],
        )?;
        Ok(())
    }

    /// The ordinary registration. Clearing it clears the Lite one too: every caller that
    /// clears it (sign-out, another seat, another origin, a revoke) voids both.
    pub fn set_device_registered(&self, registered: bool) -> BrainResult<()> {
        let sql = if registered {
            "UPDATE brain_config SET device_registered = 1, updated_at = ?1 WHERE id = 1"
        } else {
            "UPDATE brain_config SET device_registered = 0, lite_device_registered = 0,
                updated_at = ?1 WHERE id = 1"
        };
        self.lock()?.execute(sql, params![now()])?;
        Ok(())
    }

    /// Records a registration made for `route` (the Lite path's apart from the ordinary one).
    pub fn set_registered_for(&self, route: Route) -> BrainResult<()> {
        if !route.is_chosen_lite() {
            return self.set_device_registered(true);
        }
        self.lock()?.execute(
            "UPDATE brain_config SET lite_device_registered = 1, updated_at = ?1 WHERE id = 1",
            params![now()],
        )?;
        Ok(())
    }

    /// A paid seat's engine choice.
    pub fn set_engine(&self, engine: Engine) -> BrainResult<()> {
        self.lock()?.execute(
            "UPDATE brain_config SET engine = ?1, updated_at = ?2 WHERE id = 1",
            params![engine.as_str(), now()],
        )?;
        Ok(())
    }

    /// The seat's tier. A move between free and paid clears the ordinary registration: the
    /// edge router sends a free seat's `devices/register` to Lite and a paid seat's to the
    /// full Brain, so it was made with the other backend.
    pub fn set_seat_tier(&self, tier: SeatTier) -> BrainResult<()> {
        self.lock()?.execute(
            "UPDATE brain_config SET seat_tier = ?1,
                device_registered = CASE WHEN (seat_tier = 'free') = (?1 = 'free')
                    THEN device_registered ELSE 0 END,
                updated_at = ?2 WHERE id = 1",
            params![tier.as_str(), now()],
        )?;
        Ok(())
    }

    pub fn insert_run(&self, run: &NewRun<'_>) -> BrainResult<bool> {
        self.insert_run_with_request(run, None)
    }

    /// Inserts a root run row and, atomically in the same SQLite transaction, its local request
    /// title and summary when first inserted so a storage failure never strands an active run
    /// without its local request context.
    pub fn insert_run_with_request(
        &self,
        run: &NewRun<'_>,
        local_request: Option<(&str, &str)>,
    ) -> BrainResult<bool> {
        let at = now();
        let conn = self.lock()?;
        let tx = conn.unchecked_transaction()?;
        let inserted = tx.execute(
            "INSERT INTO brain_runs (run_id, parent_run_id, depth, workflow_id, pack_version,
                workflow_version, status, stage_id, step_seq, run_token, delivers_changes,
                created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12)
             ON CONFLICT(run_id) DO NOTHING",
            params![
                run.run_id,
                run.parent_run_id,
                i64::from(run.depth),
                run.workflow_id,
                run.pack_version,
                run.workflow_version,
                status::RUNNING,
                run.stage_id,
                i64::from(run.step_seq),
                run.run_token,
                run.delivers_changes.map(i64::from),
                at,
            ],
        )?;
        if inserted == 1 {
            if let Some((title, summary)) = local_request {
                tx.execute(
                    "INSERT OR IGNORE INTO brain_local_requests (run_id, title, summary, created_at)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![run.run_id, title, summary, at],
                )?;
            }
        }
        tx.commit()?;
        Ok(inserted == 1)
    }

    pub fn update_run(&self, run_id: &str, u: &RunUpdate<'_>) -> BrainResult<()> {
        let (esc_code, esc_msg) = match u.escalation {
            Some((c, m)) => (Some(c), Some(m)),
            None => (None, None),
        };
        let (next_flow_id, next_flow_version) = match u.next_flow {
            Some(nf) if nf.is_valid() => (Some(nf.workflow_id.as_str()), Some(nf.version.as_str())),
            _ => (None, None),
        };
        self.lock()?.execute(
            "UPDATE brain_runs SET
                status = COALESCE(?2, status),
                stage_id = COALESCE(?3, stage_id),
                step_seq = COALESCE(?4, step_seq),
                run_token = COALESCE(?5, run_token),
                receipt_chain_hash = COALESCE(?6, receipt_chain_hash),
                escalation_code = COALESCE(?7, escalation_code),
                escalation_message = COALESCE(?8, escalation_message),
                last_error_code = COALESCE(?9, last_error_code),
                next_flow_id = COALESCE(?10, next_flow_id),
                next_flow_version = COALESCE(?11, next_flow_version),
                updated_at = ?12
             WHERE run_id = ?1",
            params![
                run_id,
                u.status,
                u.stage_id,
                u.step_seq.map(i64::from),
                u.run_token,
                u.receipt_chain_hash,
                esc_code,
                esc_msg,
                u.last_error_code,
                next_flow_id,
                next_flow_version,
                now(),
            ],
        )?;
        Ok(())
    }

    pub fn run(&self, run_id: &str) -> BrainResult<Option<RunRecord>> {
        Ok(self
            .lock()?
            .query_row(
                &format!("{SELECT_RUN} WHERE run_id = ?1"),
                params![run_id],
                row_to_run,
            )
            .optional()?)
    }

    /// Newest first. `parent` filters to the children of one run.
    pub fn runs(&self, limit: u32, parent: Option<&str>) -> BrainResult<Vec<RunRecord>> {
        let c = self.lock()?;
        let limit = i64::from(limit.clamp(1, 500));
        let rows = match parent {
            Some(p) => {
                let mut st = c.prepare(&format!(
                    "{SELECT_RUN} WHERE parent_run_id = ?1 ORDER BY created_at DESC, run_id LIMIT ?2"
                ))?;
                let it = st.query_map(params![p, limit], row_to_run)?;
                it.collect::<Result<Vec<_>, _>>()?
            }
            None => {
                let mut st = c.prepare(&format!(
                    "{SELECT_RUN} ORDER BY created_at DESC, run_id LIMIT ?1"
                ))?;
                let it = st.query_map(params![limit], row_to_run)?;
                it.collect::<Result<Vec<_>, _>>()?
            }
        };
        Ok(rows)
    }

    /// Marks runs that were live when the process stopped as `interrupted` (restart recovery).
    pub fn interrupt_live_runs(&self) -> BrainResult<usize> {
        Ok(self.lock()?.execute(
            "UPDATE brain_runs SET status = ?1, updated_at = ?2 WHERE status IN (?3, ?4, ?5)",
            params![
                status::INTERRUPTED,
                now(),
                status::RUNNING,
                status::AWAITING_CHILDREN,
                status::AWAITING_HUMAN
            ],
        )?)
    }

    /// Reads the cached playbook catalog for `cache_key` (origin + engine).
    pub fn cached_catalog(&self, cache_key: &str) -> BrainResult<Option<CachedCatalog>> {
        let row: Option<(Option<String>, String, String)> = self
            .lock()?
            .query_row(
                "SELECT etag, catalog_json, updated_at FROM workflow_catalog WHERE cache_key = ?1",
                params![cache_key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((etag, raw, updated_at)) = row else {
            return Ok(None);
        };
        let Ok(catalog) = serde_json::from_str::<WorkflowCatalogResponse>(&raw) else {
            return Ok(None);
        };
        Ok(Some(CachedCatalog {
            etag,
            catalog,
            updated_at,
        }))
    }

    /// Persists the playbook catalog and optional `ETag` for `cache_key`.
    pub fn save_catalog(
        &self,
        cache_key: &str,
        etag: Option<&str>,
        catalog: &WorkflowCatalogResponse,
    ) -> BrainResult<()> {
        let raw = serde_json::to_string(catalog)
            .map_err(|e| BrainClientError::Local(format!("serialize catalog: {e}")))?;
        self.lock()?.execute(
            "INSERT INTO workflow_catalog (cache_key, etag, catalog_json, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(cache_key) DO UPDATE SET
                etag = excluded.etag,
                catalog_json = excluded.catalog_json,
                updated_at = excluded.updated_at",
            params![cache_key, etag, raw, now()],
        )?;
        Ok(())
    }

    /// Deletes the cached playbook catalog for a single `cache_key` (e.g. on 404).
    pub fn delete_catalog(&self, cache_key: &str) -> BrainResult<()> {
        self.lock()?.execute(
            "DELETE FROM workflow_catalog WHERE cache_key = ?1",
            params![cache_key],
        )?;
        Ok(())
    }

    /// Clears every cached playbook catalog (sign-out, account change, Brain origin change).
    pub fn clear_catalog(&self) -> BrainResult<()> {
        self.lock()?.execute("DELETE FROM workflow_catalog", [])?;
        Ok(())
    }

    /// Saves the local request title and summary for `run_id` once (never overwriting an
    /// existing run's request on a replayed start) so it is injected into step briefs locally
    /// without leaving this computer.
    pub fn save_local_request(&self, run_id: &str, title: &str, summary: &str) -> BrainResult<()> {
        self.lock()?.execute(
            "INSERT OR IGNORE INTO brain_local_requests (run_id, title, summary, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![run_id, title, summary, now()],
        )?;
        Ok(())
    }

    /// Loads the local request for `run_id`, walking `parent_run_id` ancestors in `brain_runs`
    /// so child/part runs inherit the root run's local request across restarts.
    pub fn local_request(&self, run_id: &str) -> BrainResult<Option<LocalRequest>> {
        let conn = self.lock()?;
        let mut current = Some(run_id.to_owned());
        for _ in 0..8 {
            let Some(id) = current else {
                break;
            };
            if let Some(req) = conn
                .query_row(
                    "SELECT title, summary FROM brain_local_requests WHERE run_id = ?1",
                    params![&id],
                    |r| {
                        Ok(LocalRequest {
                            title: r.get(0)?,
                            summary: r.get(1)?,
                        })
                    },
                )
                .optional()?
            {
                return Ok(Some(req));
            }
            current = conn
                .query_row(
                    "SELECT parent_run_id FROM brain_runs WHERE run_id = ?1",
                    params![&id],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten();
        }
        Ok(None)
    }

    /// Saves a person's typed wait answer locally BEFORE sending the closed choice to the server.
    pub fn save_local_answer(
        &self,
        run_id: &str,
        stage_id: &str,
        wait_id: &str,
        choice: &str,
        answer: &str,
    ) -> BrainResult<()> {
        self.lock()?.execute(
            "INSERT INTO brain_local_answers (run_id, stage_id, wait_id, choice, answer, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(run_id, wait_id) DO UPDATE SET
                stage_id = excluded.stage_id,
                choice = excluded.choice,
                answer = excluded.answer",
            params![run_id, stage_id, wait_id, choice, answer, now()],
        )?;
        Ok(())
    }

    /// Loads all local wait answers for `run_id` and its ancestor runs, newest first.
    pub fn local_answers(&self, run_id: &str) -> BrainResult<Vec<LocalWaitAnswer>> {
        let conn = self.lock()?;
        let mut run_ids = Vec::new();
        let mut current = Some(run_id.to_owned());
        for _ in 0..8 {
            let Some(id) = current else {
                break;
            };
            run_ids.push(id.clone());
            current = conn
                .query_row(
                    "SELECT parent_run_id FROM brain_runs WHERE run_id = ?1",
                    params![&id],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten();
        }
        let mut out = Vec::new();
        for id in &run_ids {
            let mut stmt = conn.prepare(
                "SELECT run_id, stage_id, wait_id, choice, answer
                 FROM brain_local_answers
                 WHERE run_id = ?1
                 ORDER BY id DESC",
            )?;
            let rows = stmt
                .query_map(params![id], |r| {
                    Ok(LocalWaitAnswer {
                        run_id: r.get(0)?,
                        stage_id: r.get(1)?,
                        wait_id: r.get(2)?,
                        choice: r.get(3)?,
                        answer: r.get(4)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            out.extend(rows);
        }
        Ok(out)
    }

    /// Maps a model-written finding id for `run_id` to a persistent opaque wire id
    /// (`f-<8 lowercase hex>-<n>`). Reuses the exact same `wire_id` across review rounds and
    /// restarts so repeated findings keep their identity on the server without leaking text.
    pub fn map_finding_id(
        &self,
        run_id: &str,
        model_id: &str,
        severity: &str,
        category: &str,
    ) -> BrainResult<String> {
        let conn = self.lock()?;
        // If the reviewer echoed back an already-assigned wire id for this run, keep it
        // unchanged so the engine sees the exact same finding across review rounds.
        if let Some(existing) = conn
            .query_row(
                "SELECT wire_id FROM brain_local_findings WHERE run_id = ?1 AND wire_id = ?2",
                params![run_id, model_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            let _ = conn.execute(
                "UPDATE brain_local_findings SET severity = ?3, category = ?4
                 WHERE run_id = ?1 AND wire_id = ?2",
                params![run_id, model_id, severity, category],
            );
            return Ok(existing);
        }
        if let Some(existing) = conn
            .query_row(
                "SELECT wire_id FROM brain_local_findings WHERE run_id = ?1 AND model_id = ?2",
                params![run_id, model_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            let _ = conn.execute(
                "UPDATE brain_local_findings SET severity = ?3, category = ?4
                 WHERE run_id = ?1 AND model_id = ?2",
                params![run_id, model_id, severity, category],
            );
            return Ok(existing);
        }
        let existing_hex: Option<String> = conn
            .query_row(
                "SELECT run_hex FROM brain_local_findings WHERE run_id = ?1 LIMIT 1",
                params![run_id],
                |r| r.get(0),
            )
            .optional()?;
        let run_hex = match existing_hex {
            Some(hex) => hex,
            None => {
                let mut buf = [0u8; 4];
                getrandom::getrandom(&mut buf).map_err(|e| {
                    BrainClientError::Local(format!("random bytes unavailable: {e}"))
                })?;
                format!("{:02x}{:02x}{:02x}{:02x}", buf[0], buf[1], buf[2], buf[3])
            }
        };
        let next_seq: i64 = conn.query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM brain_local_findings WHERE run_id = ?1",
            params![run_id],
            |r| r.get(0),
        )?;
        let wire_id = format!("f-{run_hex}-{next_seq}");
        conn.execute(
            "INSERT INTO brain_local_findings (run_id, run_hex, seq, wire_id, model_id, severity, category)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![run_id, &run_hex, next_seq, &wire_id, model_id, severity, category],
        )?;
        Ok(wire_id)
    }

    /// Resolves an opaque wire finding id (`f-<8 hex>-<n>`) back to the local finding record,
    /// strictly scoped to `run_id` so one run's brief can never disclose another run's findings.
    pub fn lookup_finding_by_wire_id(
        &self,
        run_id: &str,
        wire_id: &str,
    ) -> BrainResult<Option<LocalFinding>> {
        self.lock()?
            .query_row(
                "SELECT run_id, wire_id, model_id, severity, category
                 FROM brain_local_findings WHERE run_id = ?1 AND wire_id = ?2",
                params![run_id, wire_id],
                |r| {
                    Ok(LocalFinding {
                        run_id: r.get(0)?,
                        wire_id: r.get(1)?,
                        model_id: r.get(2)?,
                        severity: r.get(3)?,
                        category: r.get(4)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    fn lineage_run_ids(conn: &Connection, run_id: &str) -> BrainResult<Vec<String>> {
        let mut ids = Vec::new();
        let mut current = Some(run_id.to_owned());
        for _ in 0..16 {
            let Some(id) = current else {
                break;
            };
            if ids.contains(&id) {
                break;
            }
            let parent: Option<String> = conn
                .query_row(
                    "SELECT parent_run_id FROM brain_runs WHERE run_id = ?1",
                    params![&id],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten();
            ids.push(id);
            current = parent;
        }
        Ok(ids)
    }

    /// Records that a person rejected, deferred, or redirected `(run_id, stage_id, wait_kind)`
    /// so subsequent waits for that stage/kind require a person and cannot be auto-answered.
    ///
    /// Stored on both `run_id` and its root ancestor run so child parts, replaced parts, and
    /// parent follow-up waits share the person-decision lock across restarts.
    pub fn record_person_rejection(
        &self,
        run_id: &str,
        stage_id: &str,
        wait_kind: &str,
    ) -> BrainResult<()> {
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let lineage = Self::lineage_run_ids(&tx, run_id)?;
        let ts = now();
        let root_id = lineage.last().map(String::as_str).unwrap_or(run_id);
        tx.execute(
            "INSERT OR IGNORE INTO brain_person_rejected_stages (run_id, stage_id, wait_kind, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![run_id, stage_id, wait_kind, ts],
        )?;
        if root_id != run_id {
            tx.execute(
                "INSERT OR IGNORE INTO brain_person_rejected_stages (run_id, stage_id, wait_kind, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![root_id, stage_id, wait_kind, ts],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Whether a person previously rejected, deferred, or redirected a wait on this `run_id`
    /// (or any ancestor/root run in its lineage) for either the same `stage_id` or the same
    /// `wait_kind`. Intentionally uses `OR` so a follow-up wait on the same stage (with a
    /// different kind) or of the same kind (under another stage id) still goes to the person.
    pub fn has_person_rejection(
        &self,
        run_id: &str,
        stage_id: &str,
        wait_kind: &str,
    ) -> BrainResult<bool> {
        let conn = self.lock()?;
        let lineage = Self::lineage_run_ids(&conn, run_id)?;
        for id in &lineage {
            let found: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM brain_person_rejected_stages
                     WHERE run_id = ?1 AND (stage_id = ?2 OR wait_kind = ?3)
                     LIMIT 1",
                    params![id, stage_id, wait_kind],
                    |r| r.get(0),
                )
                .optional()?;
            if found.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

const SELECT_RUN: &str = "SELECT run_id, parent_run_id, depth, workflow_id, pack_version,
    workflow_version, status, stage_id, step_seq, run_token, receipt_chain_hash,
    escalation_code, escalation_message, last_error_code, delivers_changes,
    next_flow_id, next_flow_version, created_at, updated_at FROM brain_runs";

fn row_to_run(r: &Row<'_>) -> rusqlite::Result<RunRecord> {
    let next_flow = match (
        r.get::<_, Option<String>>(15)?,
        r.get::<_, Option<String>>(16)?,
    ) {
        (Some(workflow_id), Some(version)) => {
            let offer = crate::protocol::NextFlowOffer {
                workflow_id,
                version,
            };
            offer.is_valid().then_some(offer)
        }
        _ => None,
    };
    Ok(RunRecord {
        run_id: r.get(0)?,
        parent_run_id: r.get(1)?,
        depth: u8::try_from(r.get::<_, i64>(2)?).unwrap_or(u8::MAX),
        workflow_id: r.get(3)?,
        pack_version: r.get(4)?,
        workflow_version: r.get(5)?,
        status: r.get(6)?,
        stage_id: r.get(7)?,
        step_seq: u32::try_from(r.get::<_, i64>(8)?).unwrap_or(0),
        run_token: r.get(9)?,
        receipt_chain_hash: r.get(10)?,
        escalation_code: r.get(11)?,
        escalation_message: r.get(12)?,
        last_error_code: r.get(13)?,
        delivers_changes: r.get::<_, Option<i64>>(14)?.map(|v| v != 0),
        next_flow,
        created_at: r.get(17)?,
        updated_at: r.get(18)?,
    })
}

/// Adds the columns later versions brought to existing tables.
fn migrate(conn: &Connection) -> BrainResult<()> {
    let cols: Vec<String> = conn
        .prepare("SELECT name FROM pragma_table_info('brain_config')")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for (name, ddl) in [
        (
            "engine",
            "ALTER TABLE brain_config ADD COLUMN engine TEXT NOT NULL DEFAULT 'full'",
        ),
        (
            "lite_device_registered",
            "ALTER TABLE brain_config ADD COLUMN lite_device_registered INTEGER NOT NULL DEFAULT 0",
        ),
    ] {
        if !cols.iter().any(|c| c == name) {
            conn.execute(ddl, [])?;
        }
    }
    let run_cols: Vec<String> = conn
        .prepare("SELECT name FROM pragma_table_info('brain_runs')")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for (name, ddl) in [
        (
            "delivers_changes",
            "ALTER TABLE brain_runs ADD COLUMN delivers_changes INTEGER",
        ),
        (
            "next_flow_id",
            "ALTER TABLE brain_runs ADD COLUMN next_flow_id TEXT",
        ),
        (
            "next_flow_version",
            "ALTER TABLE brain_runs ADD COLUMN next_flow_version TEXT",
        ),
    ] {
        if !run_cols.iter().any(|c| c == name) {
            conn.execute(ddl, [])?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/unit/store_recovery.rs"]
mod store_recovery;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_older_store_gains_the_engine_columns() {
        let dir = tempfile::tempdir().unwrap();
        {
            let c = Connection::open(dir.path().join("brain.sqlite")).unwrap();
            c.execute_batch(
                "CREATE TABLE brain_config (
                    id INTEGER PRIMARY KEY CHECK (id = 1),
                    tamma_ai_enabled INTEGER NOT NULL DEFAULT 0,
                    brain_url TEXT NOT NULL DEFAULT 'https://brain.tamma.dev',
                    device_registered INTEGER NOT NULL DEFAULT 0,
                    seat_tier TEXT NOT NULL DEFAULT 'free',
                    updated_at TEXT NOT NULL);
                 INSERT INTO brain_config (id, device_registered, seat_tier, updated_at)
                    VALUES (1, 1, 'pro', 'x');",
            )
            .unwrap();
        }
        let s = BrainStore::open(dir.path()).unwrap();
        let cfg = s.settings().unwrap();
        assert_eq!(cfg.engine, Engine::Full);
        assert!(cfg.device_registered);
        assert!(!cfg.lite_device_registered);
        assert_eq!(cfg.route(), Route::Full);
    }

    #[test]
    fn registrations_are_tracked_per_route_and_cleared_together() {
        let s = BrainStore::open_in_memory().unwrap();
        s.set_seat_tier(SeatTier::Pro).unwrap();
        s.set_engine(Engine::Lite).unwrap();
        let cfg = s.settings().unwrap();
        assert_eq!(cfg.route(), Route::ChosenLite);
        assert!(!cfg.registered_for(Route::ChosenLite));
        s.set_registered_for(Route::ChosenLite).unwrap();
        let cfg = s.settings().unwrap();
        assert!(cfg.registered_for(Route::ChosenLite));
        assert!(!cfg.registered_for(Route::Full));
        s.set_registered_for(Route::Full).unwrap();
        assert!(s.settings().unwrap().registered_for(Route::Full));
        s.set_device_registered(false).unwrap();
        let cfg = s.settings().unwrap();
        assert!(!cfg.device_registered && !cfg.lite_device_registered);
    }

    #[test]
    fn a_move_between_free_and_paid_voids_the_ordinary_registration() {
        let s = BrainStore::open_in_memory().unwrap();
        s.set_device_registered(true).unwrap();
        assert!(s.settings().unwrap().registered_on(Engine::Lite));
        assert!(!s.settings().unwrap().registered_on(Engine::Full));
        // Free → pro: the ordinary registration was made with Lite.
        s.set_seat_tier(SeatTier::Pro).unwrap();
        let cfg = s.settings().unwrap();
        assert!(!cfg.device_registered);
        assert!(!cfg.registered_on(Engine::Full) && !cfg.registered_on(Engine::Lite));
        s.set_device_registered(true).unwrap();
        s.set_registered_for(Route::ChosenLite).unwrap();
        // Pro → team keeps it (both reach the full Brain).
        s.set_seat_tier(SeatTier::Team).unwrap();
        let cfg = s.settings().unwrap();
        assert!(cfg.registered_on(Engine::Full) && cfg.registered_on(Engine::Lite));
        // Paid → free: the full-Brain registration no longer counts; Lite's does.
        s.set_seat_tier(SeatTier::Free).unwrap();
        let cfg = s.settings().unwrap();
        assert!(!cfg.device_registered && cfg.lite_device_registered);
        assert!(!cfg.registered_on(Engine::Full) && cfg.registered_on(Engine::Lite));
        assert!(!cfg.registered_for(Route::FreeSeat));
    }

    #[test]
    fn defaults_are_free_mode() {
        let s = BrainStore::open_in_memory().unwrap();
        let cfg = s.settings().unwrap();
        assert!(!cfg.tamma_ai_enabled);
        assert_eq!(cfg.brain_url, DEFAULT_BRAIN_URL);
        assert!(!cfg.device_registered);
        assert_eq!(cfg.seat_tier, SeatTier::Free);
    }

    #[test]
    fn schema_has_no_column_for_directive_content() {
        let s = BrainStore::open_in_memory().unwrap();
        let c = s.lock().unwrap();
        let mut st = c
            .prepare("SELECT name FROM pragma_table_info('brain_runs')")
            .unwrap();
        let cols: Vec<String> = st
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        for banned in [
            "compiled_brief",
            "brief",
            "acceptance_checks",
            "exact_calls",
            "watermark_id",
            "prompt",
            "graph",
            "directive",
        ] {
            assert!(!cols.iter().any(|c| c == banned), "{banned}");
        }
    }

    #[test]
    fn runs_round_trip_and_children_filter() {
        let s = BrainStore::open_in_memory().unwrap();
        let root = NewRun {
            run_id: "r1",
            parent_run_id: None,
            depth: 0,
            workflow_id: "feature.v1",
            pack_version: "p@1",
            workflow_version: "1",
            stage_id: "plan",
            step_seq: 1,
            run_token: "opaque",
            delivers_changes: Some(false),
        };
        s.insert_run(&root).unwrap();
        s.insert_run(&NewRun {
            run_id: "c1",
            parent_run_id: Some("r1"),
            depth: 1,
            ..root.clone()
        })
        .unwrap();
        s.update_run(
            "r1",
            &RunUpdate {
                status: Some(status::COMPLETED),
                receipt_chain_hash: Some("abc"),
                ..Default::default()
            },
        )
        .unwrap();
        let r = s.run("r1").unwrap().unwrap();
        assert_eq!(r.status, status::COMPLETED);
        assert_eq!(r.receipt_chain_hash.as_deref(), Some("abc"));
        assert_eq!(r.stage_id.as_deref(), Some("plan"));
        let kids = s.runs(10, Some("r1")).unwrap();
        assert_eq!(kids.len(), 1);
        assert_eq!(kids[0].depth, 1);
        assert_eq!(s.interrupt_live_runs().unwrap(), 1);
        let v = serde_json::to_value(&r).unwrap();
        assert!(v.get("run_token").is_none(), "run_token never serialized");
        assert_eq!(r.delivers_changes, Some(false));
        assert_eq!(v["delivers_changes"], serde_json::json!(false));
    }

    #[test]
    fn workflow_catalog_cache_round_trips_and_clears() {
        use crate::protocol::{Role, WorkflowCatalogEntry, WorkflowCatalogTier};
        let s = BrainStore::open_in_memory().unwrap();
        assert!(s
            .cached_catalog("https://brain.tamma.dev::lite")
            .unwrap()
            .is_none());
        let cat = WorkflowCatalogResponse {
            protocol_version: "v2".into(),
            pack_version: Some("reference@2.0.0".into()),
            workflows: vec![WorkflowCatalogEntry {
                id: "repo-audit".into(),
                title: "Repo audit".into(),
                description: Some("Read-only audit".into()),
                workflow_version: Some("2.0.0".into()),
                tier: WorkflowCatalogTier::Lite,
                delivers_changes: false,
                roles: vec![Role::Researcher],
                available: true,
                unavailable_reason: None,
            }],
        };
        s.save_catalog("https://brain.tamma.dev::lite", Some("\"abc\""), &cat)
            .unwrap();
        let loaded = s
            .cached_catalog("https://brain.tamma.dev::lite")
            .unwrap()
            .unwrap();
        assert_eq!(loaded.etag.as_deref(), Some("\"abc\""));
        assert_eq!(loaded.catalog, cat);
        assert!(s
            .cached_catalog("https://brain.tamma.dev::full")
            .unwrap()
            .is_none());
        s.clear_catalog().unwrap();
        assert!(s
            .cached_catalog("https://brain.tamma.dev::lite")
            .unwrap()
            .is_none());
    }

    #[test]
    fn an_older_runs_table_gains_next_flow_columns_and_round_trips() {
        use crate::protocol::NextFlowOffer;
        let dir = tempfile::tempdir().unwrap();
        {
            let c = Connection::open(dir.path().join("brain.sqlite")).unwrap();
            c.execute_batch(
                "CREATE TABLE brain_runs (
                    run_id TEXT PRIMARY KEY,
                    parent_run_id TEXT,
                    depth INTEGER NOT NULL DEFAULT 0,
                    workflow_id TEXT NOT NULL,
                    pack_version TEXT NOT NULL DEFAULT '',
                    workflow_version TEXT NOT NULL DEFAULT '',
                    status TEXT NOT NULL,
                    stage_id TEXT,
                    step_seq INTEGER NOT NULL DEFAULT 0,
                    run_token TEXT,
                    receipt_chain_hash TEXT,
                    escalation_code TEXT,
                    escalation_message TEXT,
                    last_error_code TEXT,
                    delivers_changes INTEGER,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL);",
            )
            .unwrap();
        }
        let s = BrainStore::open(dir.path()).unwrap();
        assert!(s
            .insert_run(&NewRun {
                run_id: "run-next-1",
                parent_run_id: None,
                depth: 0,
                workflow_id: "sample-flow",
                pack_version: "p@1",
                workflow_version: "1.0.0",
                stage_id: "start",
                step_seq: 0,
                run_token: "tok-0",
                delivers_changes: Some(false),
            })
            .unwrap());
        let offer = NextFlowOffer {
            workflow_id: "sample-release".into(),
            version: "1.0.0".into(),
        };
        s.update_run(
            "run-next-1",
            &RunUpdate {
                status: Some(status::COMPLETED),
                next_flow: Some(&offer),
                ..Default::default()
            },
        )
        .unwrap();
        let row = s.run("run-next-1").unwrap().unwrap();
        assert_eq!(row.next_flow, Some(offer));
        let json = serde_json::to_value(&row).unwrap();
        assert_eq!(json["next_flow"]["workflow_id"], "sample-release");
        assert_eq!(json["next_flow"]["version"], "1.0.0");
    }
}
