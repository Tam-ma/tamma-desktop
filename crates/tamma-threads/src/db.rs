//! The thread runtime's SQLite WAL file, owned by the daemon
//! (`TAMMA_HOME/threads/threads.sqlite`).
//!
//! * **Tree (D9-1):** `threads`, `thread_messages` (durable FIFO + steer/restart records),
//!   `thread_attempts` (generation-fenced provider attempts), `child_notices` (durable child →
//!   parent signals), `wake_effects` (coalesced, uniquely keyed parent wakeups),
//!   `thread_context` (silent steer mirrors and merged-back outputs), `thread_outputs`,
//!   `thread_transfers` (fork / merge_back receipts), `thread_approvals`, `cleanup_outcomes`.
//! * **Delegation (D9-2):** `panels` + `panel_members`.
//! * **Catalog (D9-3):** `config_runtime` (layer-4 runtime overrides) and `config_snapshots`
//!   (activated generations per project).
//! * **Import (D1-3):** `import_runs`, `import_source_map`, `imported_entities`,
//!   `imported_events` and `reauth_requirements` — secret *requirements* only, never values.
//!
//! Every mutation commits with its DCB events in one transaction (`event_outbox`).

use std::path::Path;

use rusqlite::{Connection, OpenFlags};

use crate::error::Result;

/// Bumped with each additive migration.
pub const SCHEMA_VERSION: i64 = 7;

const MIGRATION_1: &str = r"
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);

CREATE TABLE IF NOT EXISTS projects (id TEXT PRIMARY KEY, name TEXT NOT NULL, path TEXT NOT NULL UNIQUE);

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
    event_key TEXT NOT NULL,
    event_type TEXT NOT NULL,
    payload TEXT NOT NULL,
    tags TEXT NOT NULL,
    created_at TEXT NOT NULL,
    delivered_at TEXT
);
CREATE INDEX IF NOT EXISTS outbox_pending ON event_outbox(delivered_at, id);

-- The hook setup of an agent's checkout when it was made (`git-commit-push` compares against
-- it). Local only: hook names and digests, the checkout it was made from.
CREATE TABLE IF NOT EXISTS thread_hook_baselines (
    thread_id TEXT PRIMARY KEY,
    original_path TEXT,
    baseline TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS threads (
    thread_id TEXT PRIMARY KEY,
    parent_thread_id TEXT REFERENCES threads(thread_id),
    root_thread_id TEXT NOT NULL,
    root_workflow_id TEXT,
    project_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    role_id TEXT NOT NULL,
    title TEXT NOT NULL,
    task TEXT NOT NULL,
    provider_instance_id TEXT,
    model_id TEXT,
    target_instance_id TEXT,
    options TEXT NOT NULL,
    workspace_mode TEXT NOT NULL,
    workspace_state TEXT NOT NULL,
    repo_path TEXT,
    base_ref TEXT,
    worktree_id TEXT,
    worktree_path TEXT,
    branch TEXT,
    work_state TEXT NOT NULL,
    autonomy_level INTEGER NOT NULL,
    depth INTEGER NOT NULL,
    generation INTEGER NOT NULL,
    cancel_fenced INTEGER NOT NULL DEFAULT 0,
    requires_approval INTEGER NOT NULL DEFAULT 0,
    one_shot INTEGER NOT NULL DEFAULT 0,
    panel_id TEXT,
    family TEXT,
    fork_of TEXT,
    fork_point INTEGER,
    turns INTEGER NOT NULL DEFAULT 0,
    tokens INTEGER NOT NULL DEFAULT 0,
    summary TEXT,
    last_error TEXT,
    last_error_code TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS threads_parent ON threads(parent_thread_id);
CREATE INDEX IF NOT EXISTS threads_root ON threads(root_thread_id);
CREATE INDEX IF NOT EXISTS threads_workflow ON threads(root_workflow_id);
CREATE INDEX IF NOT EXISTS threads_state ON threads(work_state);

CREATE TABLE IF NOT EXISTS thread_messages (
    message_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL REFERENCES threads(thread_id),
    ordinal INTEGER NOT NULL,
    mode TEXT NOT NULL,
    body TEXT NOT NULL,
    state TEXT NOT NULL,
    generation INTEGER NOT NULL,
    attempt_id TEXT,
    created_at TEXT NOT NULL,
    UNIQUE (thread_id, ordinal)
);
CREATE INDEX IF NOT EXISTS messages_queue ON thread_messages(thread_id, state, ordinal);

CREATE TABLE IF NOT EXISTS thread_attempts (
    attempt_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL REFERENCES threads(thread_id),
    ordinal INTEGER NOT NULL,
    generation INTEGER NOT NULL,
    message_id TEXT NOT NULL,
    state TEXT NOT NULL,
    provider_instance_id TEXT,
    model_id TEXT,
    requested_model TEXT,
    output TEXT,
    handoff TEXT,
    switched_from TEXT,
    tokens INTEGER NOT NULL DEFAULT 0,
    started_at TEXT NOT NULL,
    finished_at TEXT,
    UNIQUE (thread_id, ordinal)
);

CREATE TABLE IF NOT EXISTS child_notices (
    notice_id INTEGER PRIMARY KEY AUTOINCREMENT,
    parent_thread_id TEXT NOT NULL,
    child_thread_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    payload TEXT NOT NULL,
    created_at TEXT NOT NULL,
    consumed_at TEXT
);
CREATE INDEX IF NOT EXISTS notices_parent ON child_notices(parent_thread_id, consumed_at, notice_id);

CREATE TABLE IF NOT EXISTS wake_effects (
    effect_key TEXT PRIMARY KEY,
    parent_thread_id TEXT NOT NULL,
    high_water INTEGER NOT NULL,
    state TEXT NOT NULL,
    created_at TEXT NOT NULL,
    settled_at TEXT
);
CREATE INDEX IF NOT EXISTS wake_pending ON wake_effects(state, parent_thread_id);

CREATE TABLE IF NOT EXISTS thread_context (
    entry_id INTEGER PRIMARY KEY AUTOINCREMENT,
    thread_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    source_thread_id TEXT,
    payload TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS context_thread ON thread_context(thread_id, entry_id);

CREATE TABLE IF NOT EXISTS thread_outputs (
    output_id INTEGER PRIMARY KEY AUTOINCREMENT,
    thread_id TEXT NOT NULL,
    attempt_id TEXT,
    kind TEXT NOT NULL,
    payload TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS outputs_thread ON thread_outputs(thread_id, output_id);

CREATE TABLE IF NOT EXISTS thread_transfers (
    transfer_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    receipt_key TEXT NOT NULL UNIQUE,
    source_thread_id TEXT NOT NULL,
    target_thread_id TEXT NOT NULL,
    source_point INTEGER NOT NULL,
    payload TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS thread_approvals (
    approval_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    question TEXT NOT NULL,
    state TEXT NOT NULL,
    response TEXT,
    created_at TEXT NOT NULL,
    resolved_at TEXT
);
CREATE INDEX IF NOT EXISTS approvals_thread ON thread_approvals(thread_id, state);

CREATE TABLE IF NOT EXISTS cleanup_outcomes (
    thread_id TEXT NOT NULL,
    cancel_id TEXT NOT NULL,
    outcome TEXT NOT NULL,
    detail TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (thread_id, cancel_id)
);

CREATE TABLE IF NOT EXISTS panels (
    panel_id TEXT PRIMARY KEY,
    parent_thread_id TEXT NOT NULL,
    subject TEXT NOT NULL,
    subject_digest TEXT NOT NULL,
    rubric_digest TEXT NOT NULL,
    policy TEXT NOT NULL,
    state TEXT NOT NULL,
    result TEXT,
    created_at TEXT NOT NULL,
    settled_at TEXT
);

CREATE TABLE IF NOT EXISTS panel_members (
    panel_id TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    family TEXT NOT NULL,
    provider_instance_id TEXT NOT NULL,
    model_id TEXT NOT NULL,
    state TEXT NOT NULL,
    verdict TEXT,
    review TEXT,
    PRIMARY KEY (panel_id, thread_id)
);

CREATE TABLE IF NOT EXISTS config_runtime (
    project_key TEXT NOT NULL,
    path TEXT NOT NULL,
    value TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_key, path)
);

CREATE TABLE IF NOT EXISTS config_snapshots (
    project_key TEXT PRIMARY KEY,
    generation INTEGER NOT NULL,
    digest TEXT NOT NULL,
    activated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS import_runs (
    import_id TEXT PRIMARY KEY,
    export_id TEXT NOT NULL,
    manifest_sha256 TEXT NOT NULL,
    archive_sha256 TEXT NOT NULL,
    status TEXT NOT NULL,
    receipt TEXT NOT NULL,
    started_at TEXT NOT NULL,
    completed_at TEXT,
    UNIQUE (export_id, manifest_sha256)
);

CREATE TABLE IF NOT EXISTS import_source_map (
    export_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    source_id TEXT NOT NULL,
    target_id TEXT NOT NULL,
    source_sequence INTEGER,
    content_sha256 TEXT NOT NULL,
    PRIMARY KEY (export_id, kind, source_id),
    UNIQUE (kind, target_id, export_id)
);

CREATE TABLE IF NOT EXISTS imported_entities (
    kind TEXT NOT NULL,
    target_id TEXT NOT NULL,
    import_id TEXT NOT NULL,
    content TEXT NOT NULL,
    content_sha256 TEXT NOT NULL,
    state TEXT NOT NULL,
    PRIMARY KEY (kind, target_id)
);

CREATE TABLE IF NOT EXISTS imported_events (
    source_event_id TEXT PRIMARY KEY,
    import_id TEXT NOT NULL,
    source_sequence INTEGER NOT NULL,
    event_type TEXT NOT NULL,
    occurred_at TEXT NOT NULL,
    payload TEXT NOT NULL,
    tags TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS reauth_requirements (
    requirement_id TEXT PRIMARY KEY,
    import_id TEXT NOT NULL,
    provider_instance_id TEXT,
    integration_kind TEXT NOT NULL,
    display_name TEXT NOT NULL,
    status TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
";

/// Opens (creating and migrating) the database at `path` with `0600` permissions.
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
    let tx = conn.unchecked_transaction()?;
    let version: i64 = tx.query_row(
        "SELECT COALESCE((SELECT CAST(value AS INTEGER) FROM meta WHERE key='schema_version'),1)",
        [],
        |r| r.get(0),
    )?;
    if version == 1 {
        tx.execute_batch("ALTER TABLE thread_messages ADD COLUMN sender_kind TEXT NOT NULL DEFAULT 'user';
            ALTER TABLE thread_messages ADD COLUMN sender_thread_id TEXT;
            ALTER TABLE thread_messages ADD COLUMN sender_attempt_id TEXT;
            ALTER TABLE thread_messages ADD COLUMN hop INTEGER NOT NULL DEFAULT 0;
            CREATE INDEX messages_sender_time ON thread_messages(sender_thread_id,created_at);
            CREATE TABLE agent_tokens(token_hash TEXT PRIMARY KEY,thread_id TEXT NOT NULL,attempt_id TEXT UNIQUE NOT NULL,project_id TEXT NOT NULL,hop INTEGER NOT NULL,expires_at INTEGER NOT NULL);
            CREATE TRIGGER revoke_attempt AFTER UPDATE OF state ON thread_attempts WHEN NEW.state != 'running' BEGIN DELETE FROM agent_tokens WHERE attempt_id=NEW.attempt_id; END;")?;
    }
    if (1..=2).contains(&version) {
        // Commit sequence provides an immutable cursor even for simultaneous messages
        // and attempt completions. The index keeps pagination independent of history size.
        tx.execute_batch("
            CREATE TABLE thread_transcript (
                ordinal INTEGER PRIMARY KEY, thread_id TEXT NOT NULL,
                kind TEXT NOT NULL, entry_id TEXT NOT NULL
            );
            CREATE INDEX transcript_page ON thread_transcript(thread_id,ordinal);
            INSERT INTO thread_transcript(thread_id,kind,entry_id)
              SELECT thread_id,kind,id FROM (
                SELECT thread_id,'message' AS kind,message_id AS id,created_at AS ts FROM thread_messages
                UNION ALL
                SELECT thread_id,'attempt',attempt_id,finished_at FROM thread_attempts WHERE finished_at IS NOT NULL
              ) ORDER BY julianday(ts),id;
            CREATE TRIGGER index_message AFTER INSERT ON thread_messages BEGIN
              INSERT INTO thread_transcript(thread_id,kind,entry_id) VALUES(NEW.thread_id,'message',NEW.message_id);
            END;
            CREATE TRIGGER index_attempt AFTER UPDATE OF finished_at ON thread_attempts
            WHEN OLD.finished_at IS NULL AND NEW.finished_at IS NOT NULL BEGIN
              INSERT INTO thread_transcript(thread_id,kind,entry_id) VALUES(NEW.thread_id,'attempt',NEW.attempt_id);
            END;")?;
    } else if !(3..=SCHEMA_VERSION).contains(&version) {
        return Err(crate::error::ThreadsError::internal(
            "unsupported thread schema version",
        ));
    }
    // Additive columns, each checked by name: a database opened by a build that already had
    // one must not fail on a second ALTER.
    let mut columns: Vec<(&str, &str)> = Vec::new();
    if version < 4 {
        // Who answered an approval, and on which computer or phone.
        columns.extend([
            ("thread_approvals", "answered_by"),
            ("thread_approvals", "answered_on_device_id"),
        ]);
    }
    if version < 5 {
        // The closed failure code a paired phone reads (#549).
        columns.push(("threads", "last_error_code"));
    }
    if version < 6 {
        // Separate requested model from authoritative provider-reported model_id.
        columns.push(("thread_attempts", "requested_model"));
    }
    for (table, column) in columns {
        let present: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
            [table, column],
            |r| r.get(0),
        )?;
        if !present {
            tx.execute_batch(&format!(
                "ALTER TABLE \"{table}\" ADD COLUMN \"{column}\" TEXT DEFAULT NULL"
            ))?;
        }
    }
    if version < 6 {
        // Prior to v6, `thread_attempts.model_id` stored the selected/requested model rather than
        // a provider-reported model. Move those legacy values to `requested_model` and leave
        // `model_id` NULL so old selections are never presented as provider-reported models.
        tx.execute_batch(
            "UPDATE thread_attempts
               SET requested_model = COALESCE(requested_model, model_id),
                   model_id = NULL
             WHERE model_id IS NOT NULL;
             UPDATE threads
               SET model_id = NULL
             WHERE panel_id IS NULL AND model_id IS NOT NULL;",
        )?;
    }
    if version < 7 {
        // A project's Git repositories (see `crate::project_repos`). Paths and remote
        // addresses stay local; a removed project takes its rows with it.
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS project_repos (
                project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                -- Unique without case: `Web` and `web` would be one folder on macOS and Windows.
                name TEXT NOT NULL COLLATE NOCASE,
                path TEXT NOT NULL,
                repo_id TEXT NOT NULL,
                default_branch TEXT,
                remote_url TEXT,
                source TEXT NOT NULL CHECK (source IN ('root', 'found', 'added')),
                state TEXT NOT NULL CHECK (state IN ('active', 'excluded', 'missing')),
                found_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (project_id, path),
                UNIQUE (project_id, name)
            );",
        )?;
    }
    tx.execute(
        "INSERT INTO meta (key, value) VALUES ('schema_version', ?1)
         ON CONFLICT (key) DO UPDATE SET value=excluded.value",
        [SCHEMA_VERSION.to_string()],
    )?;
    tx.commit()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(conn)
}
