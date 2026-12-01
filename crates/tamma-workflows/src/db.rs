//! The workflow database: one SQLite WAL file owned by the daemon
//! (`TAMMA_HOME/workflows/workflows.sqlite`).
//!
//! Every domain write commits together with its outbox events in one `BEGIN IMMEDIATE`
//! transaction; [`crate::events`] then hands the outbox to the DCB event store.

use std::path::Path;

use rusqlite::{Connection, OpenFlags};

use crate::error::Result;

/// Bumped with each additive migration.
pub const SCHEMA_VERSION: i64 = 1;

const MIGRATION_1: &str = r"
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);

CREATE TABLE IF NOT EXISTS outbox (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    event_key TEXT NOT NULL UNIQUE,
    event_type TEXT NOT NULL,
    payload TEXT NOT NULL,
    tags TEXT NOT NULL,
    created_at TEXT NOT NULL,
    delivered_at TEXT
);
CREATE INDEX IF NOT EXISTS outbox_pending ON outbox(delivered_at, id);

CREATE INDEX IF NOT EXISTS outbox_plan_acceptance ON outbox(json_extract(payload, '$.workflow_id'), id)
    WHERE event_type = 'DOCUMENT.ACCEPT.RECORDED' AND json_extract(payload, '$.document_type') = 'plan';
CREATE INDEX IF NOT EXISTS outbox_workflow_completion ON outbox(json_extract(payload, '$.workflow_id'), id)
    WHERE event_type = 'WORKFLOW.COMPLETION.CHECKED';
CREATE INDEX IF NOT EXISTS outbox_steers ON outbox(json_extract(payload, '$.projectId'), id)
    WHERE event_type = 'SUBTHREAD.STEER.SUBMITTED';

CREATE TABLE IF NOT EXISTS receipts (
    scope TEXT NOT NULL,
    command_id TEXT NOT NULL,
    digest TEXT NOT NULL,
    response TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (scope, command_id)
);

CREATE TABLE IF NOT EXISTS documents (
    document_id TEXT PRIMARY KEY,
    lineage_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    document_type TEXT NOT NULL,
    workflow_id TEXT NOT NULL,
    issue_id TEXT NOT NULL,
    repo_id TEXT,
    correlation_id TEXT NOT NULL,
    state TEXT NOT NULL,
    outcome TEXT,
    content_digest TEXT NOT NULL,
    envelope TEXT NOT NULL,
    import_source_id TEXT,
    ord INTEGER NOT NULL UNIQUE,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (lineage_id, revision)
);
CREATE INDEX IF NOT EXISTS documents_issue ON documents(issue_id, ord);
CREATE INDEX IF NOT EXISTS documents_workflow ON documents(workflow_id, ord);
CREATE INDEX IF NOT EXISTS documents_type_state ON documents(document_type, state);
CREATE INDEX IF NOT EXISTS documents_correlation ON documents(correlation_id, ord);
CREATE TABLE IF NOT EXISTS document_inputs (
    document_id TEXT NOT NULL REFERENCES documents(document_id),
    input_id TEXT NOT NULL,
    PRIMARY KEY (document_id, input_id)
);
CREATE INDEX IF NOT EXISTS document_inputs_reverse ON document_inputs(input_id);
CREATE TABLE IF NOT EXISTS document_subjects (
    review_document_id TEXT PRIMARY KEY REFERENCES documents(document_id),
    subject_kind TEXT NOT NULL,
    subject_id TEXT NOT NULL,
    subject_revision TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS document_subjects_subject ON document_subjects(subject_kind, subject_id);
CREATE TABLE IF NOT EXISTS document_transitions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    document_id TEXT NOT NULL REFERENCES documents(document_id),
    from_state TEXT,
    to_state TEXT NOT NULL,
    reason TEXT NOT NULL,
    at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS workflows (
    workflow_id TEXT PRIMARY KEY,
    definition_id TEXT NOT NULL,
    definition_version INTEGER NOT NULL,
    issue_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    correlation_id TEXT NOT NULL,
    status TEXT NOT NULL,
    stage_index INTEGER NOT NULL,
    generation INTEGER NOT NULL,
    dry_run INTEGER NOT NULL,
    params TEXT NOT NULL,
    graph TEXT NOT NULL,
    accepted TEXT NOT NULL,
    outputs TEXT NOT NULL,
    escalation TEXT,
    occurrence_id TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS workflows_status ON workflows(status, updated_at);
CREATE INDEX IF NOT EXISTS workflows_issue ON workflows(issue_id);

CREATE TABLE IF NOT EXISTS lifecycle_runs (
    run_id TEXT PRIMARY KEY,
    workflow_id TEXT NOT NULL,
    stage_id TEXT NOT NULL,
    generation INTEGER NOT NULL,
    document_type TEXT NOT NULL,
    lineage_id TEXT NOT NULL,
    phase TEXT NOT NULL,
    repair_attempt INTEGER NOT NULL,
    round INTEGER NOT NULL,
    current_document_id TEXT,
    last_review_id TEXT,
    spec TEXT NOT NULL,
    context TEXT NOT NULL,
    outcome TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (workflow_id, stage_id, generation)
);

CREATE TABLE IF NOT EXISTS lifecycle_ops (
    op_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES lifecycle_runs(run_id),
    kind TEXT NOT NULL,
    status TEXT NOT NULL,
    output TEXT,
    violations TEXT,
    document_id TEXT,
    provider TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS lifecycle_ops_run ON lifecycle_ops(run_id, created_at);

CREATE TABLE IF NOT EXISTS completion_inputs (
    workflow_id TEXT NOT NULL REFERENCES workflows(workflow_id),
    input_id TEXT NOT NULL,
    text TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY(workflow_id,input_id)
);

CREATE TABLE IF NOT EXISTS bookmarks (
    bookmark_id TEXT PRIMARY KEY,
    workflow_id TEXT NOT NULL,
    generation INTEGER NOT NULL,
    gate TEXT NOT NULL,
    subject_id TEXT NOT NULL,
    subject_revision TEXT NOT NULL,
    attempt INTEGER NOT NULL,
    request TEXT NOT NULL,
    response_schema TEXT NOT NULL,
    opened_at TEXT NOT NULL,
    closed_at TEXT,
    consumed_by TEXT,
    response TEXT,
    UNIQUE (workflow_id, generation, gate, subject_id, subject_revision, attempt)
);
CREATE INDEX IF NOT EXISTS bookmarks_open ON bookmarks(workflow_id, closed_at);

CREATE TABLE IF NOT EXISTS tasks (
    task_id TEXT PRIMARY KEY,
    bookmark_id TEXT NOT NULL UNIQUE REFERENCES bookmarks(bookmark_id),
    kind TEXT NOT NULL,
    workflow_id TEXT NOT NULL,
    issue_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    title TEXT NOT NULL,
    summary TEXT NOT NULL,
    subject TEXT NOT NULL,
    action_key TEXT NOT NULL,
    reason TEXT NOT NULL,
    severity TEXT NOT NULL,
    revision INTEGER NOT NULL,
    state TEXT NOT NULL,
    response TEXT,
    resolved_by TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS tasks_state ON tasks(state, created_at);

CREATE TABLE IF NOT EXISTS effects (
    effect_key TEXT PRIMARY KEY,
    workflow_id TEXT NOT NULL,
    action_key TEXT NOT NULL,
    state TEXT NOT NULL,
    request TEXT NOT NULL,
    result TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS policy (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    body TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS orc_state (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    orc_id TEXT NOT NULL,
    created_at TEXT NOT NULL,
    boots INTEGER NOT NULL,
    turns INTEGER NOT NULL,
    tokens INTEGER NOT NULL,
    last_provider TEXT,
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS orc_messages (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    message_id TEXT NOT NULL UNIQUE,
    channel TEXT NOT NULL,
    direction TEXT NOT NULL,
    project_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    body TEXT NOT NULL,
    correlation_id TEXT,
    causation_id TEXT,
    state TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS orc_messages_project ON orc_messages(project_id, seq);

CREATE TABLE IF NOT EXISTS schedules (
    schedule_id TEXT PRIMARY KEY,
    version INTEGER NOT NULL,
    project_id TEXT NOT NULL,
    definition_id TEXT NOT NULL,
    trigger TEXT NOT NULL,
    input TEXT NOT NULL,
    enabled INTEGER NOT NULL,
    overlap TEXT NOT NULL,
    misfire TEXT NOT NULL,
    cursor_ms INTEGER NOT NULL,
    last_error TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS occurrences (
    occurrence_id TEXT PRIMARY KEY,
    schedule_id TEXT NOT NULL REFERENCES schedules(schedule_id),
    kind TEXT NOT NULL,
    source_key TEXT NOT NULL,
    scheduled_for_ms INTEGER NOT NULL,
    state TEXT NOT NULL,
    workflow_id TEXT,
    command_id TEXT,
    detail TEXT,
    claimed_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (schedule_id, kind, source_key)
);
CREATE INDEX IF NOT EXISTS occurrences_schedule ON occurrences(schedule_id, scheduled_for_ms);
";

/// Opens (creating if needed) and migrates the database.
pub fn open(path: &Path) -> Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "FULL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.execute_batch(MIGRATION_1)?;
    conn.execute(
        "INSERT INTO meta (key, value) VALUES ('schema_version', ?1)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        [SCHEMA_VERSION.to_string()],
    )?;
    Ok(conn)
}

/// Reads one `meta` value.
pub fn meta(conn: &Connection, key: &str) -> Result<Option<String>> {
    use rusqlite::OptionalExtension;
    Ok(conn
        .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .optional()?)
}
