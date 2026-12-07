//! SQLite WAL catalog schema.
//!
//! Every table is scoped by `tenant_id` and uses composite keys / parents, so a row can only
//! reference a parent inside the same tenant. Answers are append-only (triggers refuse
//! updates and deletes). Search lives in one FTS5 table **per tenant** (created at
//! provisioning), so index statistics never mix tenants.

use rusqlite::Connection;

use crate::error::Result;

pub const SCHEMA_VERSION: i64 = 1;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);

CREATE TABLE IF NOT EXISTS tenants (
    tenant_id TEXT PRIMARY KEY,
    short TEXT NOT NULL UNIQUE,
    slug TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('personal', 'team')),
    owner_account TEXT NOT NULL,
    generation INTEGER NOT NULL,
    sign_epoch INTEGER NOT NULL DEFAULT 1,
    verify_epoch INTEGER NOT NULL DEFAULT 1,
    wrapped_seed BLOB NOT NULL,
    grant_generation INTEGER NOT NULL DEFAULT 1,
    fts_table TEXT NOT NULL UNIQUE,
    state TEXT NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'fenced')),
    created_at INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS tenants_personal ON tenants(owner_account) WHERE kind = 'personal';

CREATE TABLE IF NOT EXISTS memberships (
    tenant_id TEXT NOT NULL REFERENCES tenants(tenant_id),
    account_id TEXT NOT NULL,
    role TEXT NOT NULL CHECK (role IN ('viewer', 'commenter', 'decider', 'manager', 'admin', 'owner')),
    created_at INTEGER NOT NULL,
    PRIMARY KEY (tenant_id, account_id)
);

CREATE TABLE IF NOT EXISTS groups (
    tenant_id TEXT NOT NULL REFERENCES tenants(tenant_id),
    group_id TEXT NOT NULL,
    name TEXT NOT NULL,
    PRIMARY KEY (tenant_id, group_id),
    UNIQUE (tenant_id, name)
);

CREATE TABLE IF NOT EXISTS group_members (
    tenant_id TEXT NOT NULL,
    group_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    PRIMARY KEY (tenant_id, group_id, account_id),
    FOREIGN KEY (tenant_id, group_id) REFERENCES groups(tenant_id, group_id)
);

CREATE TABLE IF NOT EXISTS projects (
    tenant_id TEXT NOT NULL REFERENCES tenants(tenant_id),
    project_id TEXT NOT NULL,
    slug TEXT NOT NULL,
    title TEXT NOT NULL,
    visibility TEXT NOT NULL DEFAULT 'members' CHECK (visibility IN ('members', 'restricted')),
    agreement_threshold INTEGER NOT NULL DEFAULT 1 CHECK (agreement_threshold BETWEEN 1 AND 5),
    event_seq INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (tenant_id, project_id),
    UNIQUE (tenant_id, slug)
);

CREATE TABLE IF NOT EXISTS project_grants (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    subject_kind TEXT NOT NULL CHECK (subject_kind IN ('account', 'group')),
    subject_id TEXT NOT NULL,
    level TEXT NOT NULL CHECK (level IN ('viewer', 'commenter', 'decider', 'manager', 'admin')),
    PRIMARY KEY (tenant_id, project_id, subject_kind, subject_id),
    FOREIGN KEY (tenant_id, project_id) REFERENCES projects(tenant_id, project_id)
);

CREATE TABLE IF NOT EXISTS pages (
    tenant_id TEXT NOT NULL,
    page_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    slug TEXT NOT NULL,
    title TEXT NOT NULL,
    summary TEXT NOT NULL DEFAULT '',
    tags TEXT NOT NULL DEFAULT '[]',
    status TEXT NOT NULL DEFAULT 'draft' CHECK (status IN ('draft', 'in_review', 'decided')),
    current_version INTEGER NOT NULL DEFAULT 0,
    deleted INTEGER NOT NULL DEFAULT 0,
    fts_rowid INTEGER,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (tenant_id, page_id),
    UNIQUE (tenant_id, project_id, slug),
    FOREIGN KEY (tenant_id, project_id) REFERENCES projects(tenant_id, project_id)
);

CREATE TABLE IF NOT EXISTS blobs (
    tenant_id TEXT NOT NULL REFERENCES tenants(tenant_id),
    sha256 TEXT NOT NULL,
    object_id TEXT NOT NULL,
    size INTEGER NOT NULL,
    key_epoch INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (tenant_id, sha256, object_id)
);

CREATE TABLE IF NOT EXISTS blob_proofs (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    object_id TEXT NOT NULL,
    PRIMARY KEY (tenant_id, project_id, sha256),
    FOREIGN KEY (tenant_id, project_id) REFERENCES projects(tenant_id, project_id),
    FOREIGN KEY (tenant_id, sha256, object_id) REFERENCES blobs(tenant_id, sha256, object_id)
);

CREATE TABLE IF NOT EXISTS versions (
    tenant_id TEXT NOT NULL,
    page_id TEXT NOT NULL,
    version INTEGER NOT NULL,
    project_id TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'live' CHECK (state IN ('live', 'revoked')),
    total_bytes INTEGER NOT NULL,
    file_count INTEGER NOT NULL,
    published_by TEXT NOT NULL,
    actor_kind TEXT NOT NULL CHECK (actor_kind IN ('human', 'agent')),
    sections TEXT NOT NULL DEFAULT '[]',
    created_at INTEGER NOT NULL,
    PRIMARY KEY (tenant_id, page_id, version),
    FOREIGN KEY (tenant_id, page_id) REFERENCES pages(tenant_id, page_id)
);

CREATE TABLE IF NOT EXISTS manifests (
    tenant_id TEXT NOT NULL,
    page_id TEXT NOT NULL,
    version INTEGER NOT NULL,
    path TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    object_id TEXT NOT NULL,
    size INTEGER NOT NULL,
    mime TEXT NOT NULL,
    PRIMARY KEY (tenant_id, page_id, version, path),
    FOREIGN KEY (tenant_id, page_id, version) REFERENCES versions(tenant_id, page_id, version),
    FOREIGN KEY (tenant_id, sha256, object_id) REFERENCES blobs(tenant_id, sha256, object_id)
);

CREATE TABLE IF NOT EXISTS uploads (
    tenant_id TEXT NOT NULL,
    upload_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    page_slug TEXT NOT NULL,
    actor TEXT NOT NULL,
    base_version INTEGER,
    stage_generation INTEGER NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('staging', 'committed', 'failed', 'abandoned')),
    request TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    PRIMARY KEY (tenant_id, upload_id),
    FOREIGN KEY (tenant_id, project_id) REFERENCES projects(tenant_id, project_id)
);

CREATE TABLE IF NOT EXISTS upload_files (
    tenant_id TEXT NOT NULL,
    upload_id TEXT NOT NULL,
    path TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    size INTEGER NOT NULL,
    mime TEXT NOT NULL,
    object_id TEXT,
    state TEXT NOT NULL CHECK (state IN ('pending', 'staged', 'reused')),
    PRIMARY KEY (tenant_id, upload_id, path),
    FOREIGN KEY (tenant_id, upload_id) REFERENCES uploads(tenant_id, upload_id)
);

CREATE TABLE IF NOT EXISTS publication_sources (
    tenant_id TEXT NOT NULL,
    page_id TEXT NOT NULL,
    version INTEGER NOT NULL,
    document_id TEXT NOT NULL,
    document_type TEXT NOT NULL,
    schema_version INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    digest TEXT NOT NULL,
    checkpoint TEXT NOT NULL,
    destination TEXT NOT NULL,
    PRIMARY KEY (tenant_id, page_id, version),
    FOREIGN KEY (tenant_id, page_id, version) REFERENCES versions(tenant_id, page_id, version)
);

CREATE TABLE IF NOT EXISTS decisions (
    tenant_id TEXT NOT NULL,
    decision_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    page_id TEXT NOT NULL,
    key TEXT NOT NULL,
    current_revision INTEGER NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('open', 'answered', 'stale', 'withdrawn')),
    threshold INTEGER CHECK (threshold IS NULL OR threshold BETWEEN 1 AND 5),
    answer_seq INTEGER NOT NULL DEFAULT 0,
    effective_option TEXT,
    effective_revision INTEGER,
    restored_from INTEGER,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (tenant_id, decision_id),
    UNIQUE (tenant_id, page_id, key),
    FOREIGN KEY (tenant_id, page_id) REFERENCES pages(tenant_id, page_id)
);

CREATE TABLE IF NOT EXISTS decision_revisions (
    tenant_id TEXT NOT NULL,
    decision_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    digest TEXT NOT NULL,
    wording TEXT NOT NULL,
    page_version INTEGER NOT NULL,
    resolved_option TEXT,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (tenant_id, decision_id, revision),
    FOREIGN KEY (tenant_id, decision_id) REFERENCES decisions(tenant_id, decision_id)
);

CREATE TABLE IF NOT EXISTS decision_answers (
    tenant_id TEXT NOT NULL,
    answer_id TEXT NOT NULL,
    decision_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    seq INTEGER NOT NULL,
    account_id TEXT NOT NULL,
    option_id TEXT,
    notes TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    PRIMARY KEY (tenant_id, answer_id),
    UNIQUE (tenant_id, decision_id, seq),
    FOREIGN KEY (tenant_id, decision_id, revision) REFERENCES decision_revisions(tenant_id, decision_id, revision)
);
CREATE TRIGGER IF NOT EXISTS decision_answers_no_update BEFORE UPDATE ON decision_answers
BEGIN SELECT RAISE(ABORT, 'answers are append-only'); END;
CREATE TRIGGER IF NOT EXISTS decision_answers_no_delete BEFORE DELETE ON decision_answers
BEGIN SELECT RAISE(ABORT, 'answers are append-only'); END;

CREATE TABLE IF NOT EXISTS comments (
    tenant_id TEXT NOT NULL,
    comment_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    page_id TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    parent_id TEXT,
    version INTEGER,
    section_id TEXT,
    section_title TEXT,
    quote TEXT,
    body TEXT NOT NULL,
    author_kind TEXT NOT NULL CHECK (author_kind IN ('human', 'agent', 'external')),
    author_id TEXT NOT NULL,
    from_decider INTEGER NOT NULL DEFAULT 0,
    client_id TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'open' CHECK (state IN ('open', 'resolved', 'deleted')),
    source TEXT NOT NULL DEFAULT 'local',
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (tenant_id, comment_id),
    UNIQUE (tenant_id, author_id, client_id),
    FOREIGN KEY (tenant_id, page_id) REFERENCES pages(tenant_id, page_id)
);

CREATE TABLE IF NOT EXISTS agent_pairings (
    tenant_id TEXT NOT NULL REFERENCES tenants(tenant_id),
    pairing_id TEXT NOT NULL,
    code_mac BLOB NOT NULL,
    key_id TEXT NOT NULL,
    secret_digest TEXT NOT NULL,
    display_name TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('pending', 'approved', 'expired')),
    attempts INTEGER NOT NULL DEFAULT 0,
    expires_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (tenant_id, pairing_id),
    UNIQUE (tenant_id, key_id)
);

CREATE TABLE IF NOT EXISTS agent_keys (
    tenant_id TEXT NOT NULL REFERENCES tenants(tenant_id),
    key_id TEXT NOT NULL,
    sponsor_account TEXT NOT NULL,
    projects TEXT NOT NULL,
    scopes TEXT NOT NULL,
    verifier BLOB NOT NULL,
    verify_epoch INTEGER NOT NULL,
    display_name TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('active', 'revoked')),
    grant_generation INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (tenant_id, key_id)
);

CREATE TABLE IF NOT EXISTS receipts (
    tenant_id TEXT NOT NULL,
    actor TEXT NOT NULL,
    operation TEXT NOT NULL,
    receipt_key TEXT NOT NULL,
    digest TEXT NOT NULL,
    response TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (tenant_id, actor, operation, receipt_key)
);

CREATE TABLE IF NOT EXISTS outbox (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    event_key TEXT NOT NULL UNIQUE,
    tenant_id TEXT NOT NULL,
    project_id TEXT,
    project_seq INTEGER,
    event_type TEXT NOT NULL,
    payload TEXT NOT NULL,
    tags TEXT NOT NULL,
    actor_kind TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    delivered INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS outbox_pending ON outbox(delivered, id);
CREATE UNIQUE INDEX IF NOT EXISTS outbox_project_seq ON outbox(tenant_id, project_id, project_seq) WHERE project_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS live_tickets (
    tenant_id TEXT NOT NULL,
    nonce TEXT NOT NULL,
    project_id TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    PRIMARY KEY (tenant_id, nonce)
);

CREATE TABLE IF NOT EXISTS live_fences (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    subject TEXT NOT NULL,
    min_generation INTEGER NOT NULL,
    PRIMARY KEY (tenant_id, project_id, subject)
);

CREATE TABLE IF NOT EXISTS external_links (
    tenant_id TEXT NOT NULL REFERENCES tenants(tenant_id),
    link_id TEXT NOT NULL,
    origin TEXT NOT NULL,
    instance_label TEXT NOT NULL,
    mode TEXT NOT NULL CHECK (mode IN ('hosted', 'local')),
    allow_private INTEGER NOT NULL DEFAULT 0,
    credential_ref TEXT NOT NULL,
    project_map TEXT NOT NULL,
    capabilities TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('active', 'unlinked')),
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (tenant_id, link_id)
);
CREATE UNIQUE INDEX IF NOT EXISTS external_links_active ON external_links(tenant_id, origin) WHERE state = 'active';

CREATE TABLE IF NOT EXISTS external_items (
    tenant_id TEXT NOT NULL,
    link_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('page', 'comment', 'answer')),
    external_id TEXT NOT NULL,
    local_project TEXT NOT NULL,
    body TEXT NOT NULL,
    source_label TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (tenant_id, link_id, kind, external_id),
    FOREIGN KEY (tenant_id, link_id) REFERENCES external_links(tenant_id, link_id)
);

CREATE TABLE IF NOT EXISTS external_jobs (
    tenant_id TEXT NOT NULL,
    job_id TEXT NOT NULL,
    link_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('queued', 'running', 'done', 'cancelled')),
    created_at INTEGER NOT NULL,
    PRIMARY KEY (tenant_id, job_id),
    FOREIGN KEY (tenant_id, link_id) REFERENCES external_links(tenant_id, link_id)
);

CREATE TABLE IF NOT EXISTS gate_bindings (
    tenant_id TEXT NOT NULL,
    binding_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    page_id TEXT NOT NULL,
    decision_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    document_id TEXT NOT NULL,
    document_digest TEXT NOT NULL,
    workflow_id TEXT NOT NULL,
    workflow_generation INTEGER NOT NULL,
    bookmark_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    task_revision INTEGER NOT NULL,
    response_schema TEXT NOT NULL,
    response_map TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('waiting', 'settled', 'superseded', 'consumed')),
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (tenant_id, binding_id),
    UNIQUE (tenant_id, decision_id, revision, bookmark_id),
    FOREIGN KEY (tenant_id, decision_id) REFERENCES decisions(tenant_id, decision_id)
);

CREATE TABLE IF NOT EXISTS gate_outbox (
    tenant_id TEXT NOT NULL,
    resume_id TEXT NOT NULL,
    binding_id TEXT NOT NULL,
    option_id TEXT NOT NULL,
    response TEXT NOT NULL,
    receipt TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('pending', 'consumed', 'rejected')),
    result TEXT,
    created_at INTEGER NOT NULL,
    consumed_at INTEGER,
    PRIMARY KEY (tenant_id, resume_id),
    UNIQUE (tenant_id, binding_id),
    FOREIGN KEY (tenant_id, binding_id) REFERENCES gate_bindings(tenant_id, binding_id)
);

-- Hosted Lawh mirror (see `hosted.rs`): one link per mirrored workspace, the offline queue,
-- what the hosted copy already holds, and every hosted feed event applied (exactly once).
CREATE TABLE IF NOT EXISTS hosted_links (
    tenant_id TEXT PRIMARY KEY REFERENCES tenants(tenant_id),
    principal TEXT NOT NULL,
    remote_tenant TEXT NOT NULL,
    remote_account TEXT NOT NULL,
    cursor INTEGER NOT NULL DEFAULT 0,
    linked_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS hosted_outbox (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    op_key TEXT NOT NULL UNIQUE,
    tenant_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('publish', 'answer', 'comment')),
    page_id TEXT NOT NULL,
    target TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('pending', 'done', 'blocked', 'failed')),
    -- Sends that got no usable answer (offline, timeout, 5xx, 401): informational only.
    attempts INTEGER NOT NULL DEFAULT 0,
    -- Hosted CAS conflicts on a queued answer: its own budget, so time offline never uses it up.
    conflicts INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS hosted_outbox_pending ON hosted_outbox(tenant_id, state, id);

CREATE TABLE IF NOT EXISTS hosted_pages (
    tenant_id TEXT NOT NULL,
    page_id TEXT NOT NULL,
    remote_version INTEGER NOT NULL,
    local_version INTEGER NOT NULL,
    PRIMARY KEY (tenant_id, page_id)
);

CREATE TABLE IF NOT EXISTS hosted_decisions (
    tenant_id TEXT NOT NULL,
    page_id TEXT NOT NULL,
    decision_key TEXT NOT NULL,
    remote_seq INTEGER NOT NULL DEFAULT 0,
    pushed_seq INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (tenant_id, page_id, decision_key)
);

-- Hosted Lawh opt-in per Tamma account (`account_key` is a SHA-256 of the account subject).
-- No row, or enabled = 0: nothing is uploaded for that account.
CREATE TABLE IF NOT EXISTS hosted_consent (
    account_key TEXT PRIMARY KEY,
    enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
    changed_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS hosted_inbound (
    tenant_id TEXT NOT NULL,
    remote_seq INTEGER NOT NULL,
    kind TEXT NOT NULL,
    outcome TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (tenant_id, remote_seq)
);
"#;

/// Opens (or creates) the catalog in WAL mode and applies the schema.
pub fn open(path: &std::path::Path) -> Result<Connection> {
    let conn = Connection::open(path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    conn.execute_batch(SCHEMA)?;
    conn.execute(
        "INSERT INTO meta (key, value) VALUES ('schema_version', ?1)
         ON CONFLICT(key) DO NOTHING",
        [SCHEMA_VERSION.to_string()],
    )?;
    Ok(conn)
}

/// Per-tenant FTS5 table DDL (name is derived, never caller-supplied).
pub fn create_tenant_fts(conn: &Connection, table: &str) -> Result<()> {
    debug_assert!(table
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_'));
    conn.execute_batch(&format!(
        "CREATE VIRTUAL TABLE IF NOT EXISTS {table} USING fts5(
            page_id UNINDEXED, project_id UNINDEXED, title, summary, tags, body,
            tokenize = 'unicode61 remove_diacritics 2'
        );"
    ))?;
    Ok(())
}
