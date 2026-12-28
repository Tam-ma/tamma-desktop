//! The connector cache: one SQLite WAL file owned by the daemon
//! (`TAMMA_HOME/connectors/connectors.sqlite`).
//!
//! It holds the seven architecture tables (`connector_accounts`, `project_bindings`,
//! `cached_prs`, `cached_ci_checks`, `cached_tracker_entities` + `tracker_edges`,
//! `sync_cursors`, `outbox_mutations`) plus command receipts, the DCB event outbox, branch
//! stacks and document publications. Credentials are never stored here — only opaque vault
//! references. A page of entities, its edges and its cursor always commit in one transaction.

use std::path::Path;

use rusqlite::{Connection, OpenFlags};

use crate::error::Result;

/// Bumped with each additive migration.
pub const SCHEMA_VERSION: i64 = 3;

const MIGRATION_1: &str = r"
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);

CREATE TABLE IF NOT EXISTS connector_accounts (
    account_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    host TEXT NOT NULL,
    api_base TEXT NOT NULL,
    identity TEXT NOT NULL,
    principal_id TEXT NOT NULL,
    principal_login TEXT NOT NULL,
    installation TEXT,
    username TEXT,
    label TEXT,
    credential_kind TEXT NOT NULL,
    scopes TEXT NOT NULL,
    vault_ref TEXT,
    generation INTEGER NOT NULL,
    auth_status TEXT NOT NULL,
    status TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS accounts_identity ON connector_accounts(identity) WHERE status = 'active';
CREATE INDEX IF NOT EXISTS accounts_kind_host ON connector_accounts(kind, host, status);

CREATE TABLE IF NOT EXISTS project_bindings (
    scope_kind TEXT NOT NULL,
    scope_id TEXT NOT NULL,
    purpose TEXT NOT NULL,
    account_id TEXT NOT NULL,
    generation INTEGER NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (scope_kind, scope_id, purpose)
);
CREATE INDEX IF NOT EXISTS bindings_account ON project_bindings(account_id);

CREATE TABLE IF NOT EXISTS cached_prs (
    account_id TEXT NOT NULL,
    repo TEXT NOT NULL,
    number INTEGER NOT NULL,
    title TEXT NOT NULL,
    state TEXT NOT NULL,
    draft INTEGER NOT NULL,
    head_ref TEXT NOT NULL,
    head_sha TEXT NOT NULL,
    base_ref TEXT NOT NULL,
    merged INTEGER NOT NULL,
    merge_sha TEXT,
    mergeable TEXT NOT NULL,
    url TEXT NOT NULL,
    source_version TEXT NOT NULL,
    observed_at TEXT NOT NULL,
    tombstone INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (account_id, repo, number)
);
CREATE INDEX IF NOT EXISTS prs_state ON cached_prs(account_id, repo, state, number);
CREATE INDEX IF NOT EXISTS prs_head ON cached_prs(account_id, repo, head_ref);

CREATE TABLE IF NOT EXISTS cached_ci_checks (
    account_id TEXT NOT NULL,
    repo TEXT NOT NULL,
    head_sha TEXT NOT NULL,
    check_id TEXT NOT NULL,
    name TEXT NOT NULL,
    attempt INTEGER NOT NULL,
    status TEXT NOT NULL,
    conclusion TEXT,
    provider TEXT NOT NULL,
    rerunnable INTEGER NOT NULL,
    required INTEGER NOT NULL,
    observed_at TEXT NOT NULL,
    PRIMARY KEY (account_id, repo, check_id)
);
CREATE INDEX IF NOT EXISTS checks_head ON cached_ci_checks(account_id, repo, head_sha, name, attempt);

CREATE TABLE IF NOT EXISTS cached_tracker_entities (
    account_id TEXT NOT NULL,
    tenant TEXT NOT NULL,
    kind TEXT NOT NULL,
    external_id TEXT NOT NULL,
    key TEXT,
    title TEXT NOT NULL,
    state TEXT,
    source_version TEXT NOT NULL,
    fields TEXT NOT NULL,
    search_text TEXT NOT NULL,
    observed_at TEXT NOT NULL,
    tombstone INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (account_id, kind, external_id)
);
CREATE INDEX IF NOT EXISTS entities_scope ON cached_tracker_entities(account_id, kind, tombstone, state, external_id);
CREATE INDEX IF NOT EXISTS entities_key ON cached_tracker_entities(account_id, key);

CREATE TABLE IF NOT EXISTS tracker_edges (
    account_id TEXT NOT NULL,
    source_id TEXT NOT NULL,
    edge TEXT NOT NULL,
    target_id TEXT NOT NULL,
    position INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (account_id, source_id, edge, target_id)
);
CREATE INDEX IF NOT EXISTS edges_target ON tracker_edges(account_id, target_id, edge, source_id);

CREATE TABLE IF NOT EXISTS sync_cursors (
    account_id TEXT NOT NULL,
    resource TEXT NOT NULL,
    stream TEXT NOT NULL,
    cursor TEXT,
    bootstrap_state TEXT NOT NULL,
    watermark TEXT,
    entities INTEGER NOT NULL DEFAULT 0,
    last_success_at TEXT,
    last_error TEXT,
    next_eligible_at INTEGER,
    PRIMARY KEY (account_id, resource, stream)
);

CREATE TABLE IF NOT EXISTS outbox_mutations (
    scope TEXT NOT NULL,
    command_id TEXT NOT NULL,
    actor TEXT NOT NULL,
    action_key TEXT NOT NULL,
    account_id TEXT NOT NULL,
    account_generation INTEGER NOT NULL,
    target TEXT NOT NULL,
    payload_digest TEXT NOT NULL,
    governance TEXT NOT NULL,
    state TEXT NOT NULL,
    lease_until INTEGER NOT NULL,
    attempts INTEGER NOT NULL,
    detail TEXT,
    metadata TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (scope, command_id)
);
CREATE INDEX IF NOT EXISTS mutations_target ON outbox_mutations(target, state);

CREATE TABLE IF NOT EXISTS receipts (
    scope TEXT NOT NULL,
    command_id TEXT NOT NULL,
    digest TEXT NOT NULL,
    response TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (scope, command_id)
);

CREATE TABLE IF NOT EXISTS event_outbox (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    event_key TEXT NOT NULL UNIQUE,
    event_type TEXT NOT NULL,
    payload TEXT NOT NULL,
    tags TEXT NOT NULL,
    created_at TEXT NOT NULL,
    delivered_at TEXT
);
CREATE INDEX IF NOT EXISTS event_outbox_pending ON event_outbox(delivered_at, id);

CREATE TABLE IF NOT EXISTS stacks (
    stack_id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    repo_path TEXT NOT NULL,
    trunk TEXT NOT NULL,
    generation INTEGER NOT NULL,
    status TEXT NOT NULL,
    account_id TEXT,
    forge_repo TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS stack_legs (
    stack_id TEXT NOT NULL,
    position INTEGER NOT NULL,
    branch TEXT NOT NULL,
    parent_branch TEXT NOT NULL,
    tip_oid TEXT NOT NULL,
    base_oid TEXT NOT NULL,
    pr_number INTEGER,
    merge_state TEXT NOT NULL,
    merge_sha TEXT,
    PRIMARY KEY (stack_id, position),
    UNIQUE (stack_id, branch)
);

CREATE TABLE IF NOT EXISTS publications (
    publication_id TEXT PRIMARY KEY,
    account_id TEXT NOT NULL,
    target_scope TEXT NOT NULL,
    source_key TEXT NOT NULL,
    remote_document_id TEXT,
    title TEXT NOT NULL,
    last_revision TEXT NOT NULL,
    rendered_digest TEXT NOT NULL,
    rendered_body TEXT NOT NULL DEFAULT '',
    remote_version TEXT,
    remote_body_digest TEXT,
    op_id TEXT NOT NULL,
    status TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (account_id, target_scope, source_key)
);

CREATE TABLE IF NOT EXISTS publication_proposals (
    proposal_id TEXT PRIMARY KEY,
    publication_id TEXT NOT NULL,
    remote_version TEXT NOT NULL,
    remote_body TEXT NOT NULL,
    remote_body_digest TEXT NOT NULL,
    base_digest TEXT NOT NULL,
    local_revision TEXT NOT NULL,
    actor TEXT,
    status TEXT NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE (publication_id, remote_body_digest)
);
";

const MIGRATION_3: &str = r"
CREATE TABLE IF NOT EXISTS project_confirmed_repos (
    project_id TEXT PRIMARY KEY,
    host TEXT NOT NULL,
    repo TEXT NOT NULL,
    repo_id INTEGER,
    confirmed_by TEXT NOT NULL,
    confirmed_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS run_repo_consents (
    run_id TEXT NOT NULL,
    host TEXT NOT NULL,
    repo TEXT NOT NULL,
    action TEXT NOT NULL,
    access_kind TEXT NOT NULL,
    decision TEXT NOT NULL,
    decided_by TEXT NOT NULL,
    decided_at TEXT NOT NULL,
    PRIMARY KEY (run_id, host, repo, action)
);
CREATE INDEX IF NOT EXISTS run_repo_consents_run ON run_repo_consents(run_id, host, repo);

CREATE TABLE IF NOT EXISTS project_local_only (
    project_id TEXT PRIMARY KEY,
    set_by TEXT NOT NULL,
    set_at TEXT NOT NULL
);
";

/// Opens (creating and migrating) the cache.
pub fn open(path: &Path) -> Result<Connection> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    conn.execute_batch(MIGRATION_1)?;
    conn.execute_batch(MIGRATION_3)?;
    if !has_column(&conn, "outbox_mutations", "metadata")? {
        conn.execute("ALTER TABLE outbox_mutations ADD COLUMN metadata TEXT", [])?;
    }
    conn.execute(
        "INSERT INTO meta (key, value) VALUES ('schema_version', ?1)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        [SCHEMA_VERSION.to_string()],
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(conn)
}

fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let names = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(names.iter().any(|name| name == column))
}
