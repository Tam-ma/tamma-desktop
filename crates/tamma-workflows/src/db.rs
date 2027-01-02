//! The workflow database: one SQLite WAL file owned by the daemon
//! (`TAMMA_HOME/workflows/workflows.sqlite`).
//!
//! Every domain write commits together with its outbox events in one `BEGIN IMMEDIATE`
//! transaction; [`crate::events`] then hands the outbox to the DCB event store.

use std::path::Path;

use rusqlite::{Connection, OpenFlags};

use crate::error::Result;

/// The latest schema version. Each version has one ordered migration in [`open`]; a file
/// stamped with a newer version is refused rather than misread.
pub const SCHEMA_VERSION: i64 = 26;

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
CREATE INDEX IF NOT EXISTS outbox_steers ON outbox(json_extract(payload, '$.projectId'), id)
    WHERE event_type = 'SUBTHREAD.STEER.SUBMITTED';
CREATE INDEX IF NOT EXISTS outbox_side_quests
    ON outbox(json_extract(payload, '$.sideQuestId'), event_type, id)
    WHERE event_type = 'ORC.SIDE_QUEST.STARTED' OR event_type = 'ORC.SIDE_QUEST.FINISHED';
CREATE INDEX IF NOT EXISTS outbox_side_quests_by_project
    ON outbox(json_extract(payload, '$.projectId'), id)
    WHERE event_type = 'ORC.SIDE_QUEST.STARTED';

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

/// Schema 2 (design: `docs/design/ORCHESTRATOR-PER-PROJECT.md` §8.1, §8.2, §12.2): one Tamma
/// agent (orchestrator) per project.
///
/// `orc_state` is rebuilt keyed by `project_id` and swapped in under its canonical name. Every
/// project the workflow database already knows (workflows, tasks, schedules, mailbox) gets a
/// fresh agent id with zero counters; the schema-1 singleton's id and totals cannot be
/// attributed to any one project honestly, so they go to `meta.orc_singleton_migrated` and
/// `ORC.MIGRATION.COMPLETED` (emitted by the next boot), not into a project's counters.
/// Projects known only elsewhere get their agent lazily on first use.
///
/// The mailbox keeps every row, id and sequence and gains the nullable columns later steps
/// use (`principal`, `work_id`, `dedupe_key`) with their project-scoped indexes.
///
/// Every step is idempotent and checks the file's shape, not just its version stamp: a
/// schema-1 daemon (0.1.11) opening a schema-2 file re-stamps `schema_version = 1`, so a
/// later upgrade must recognise work already done instead of failing on it.
const MIGRATION_2_STATE: &str = r"
CREATE TABLE orc_state_v2 (
    project_id TEXT PRIMARY KEY,
    orc_id TEXT NOT NULL UNIQUE,
    created_at TEXT NOT NULL,
    boots INTEGER NOT NULL DEFAULT 0,
    turns INTEGER NOT NULL DEFAULT 0,
    tokens INTEGER NOT NULL DEFAULT 0,
    last_provider TEXT,
    last_model TEXT,
    -- The daemon boot (`meta.boot_seq`) this agent was last resident in: `boots` counts
    -- distinct boots, so an agent first used while recovery is still running is counted once.
    boot_seq INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL
);
";

const MIGRATION_2_MAILBOX_INDEXES: &str = r"
CREATE UNIQUE INDEX IF NOT EXISTS orc_messages_dedupe ON orc_messages(project_id, channel, dedupe_key);
CREATE INDEX IF NOT EXISTS orc_messages_channel ON orc_messages(project_id, channel, seq);
CREATE INDEX IF NOT EXISTS orc_messages_work ON orc_messages(project_id, work_id, seq);
CREATE INDEX IF NOT EXISTS orc_messages_state ON orc_messages(project_id, state, created_at);
";

/// Whether `table` has `column`.
fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut stmt = conn.prepare("SELECT name FROM pragma_table_info(?1)")?;
    let names = stmt
        .query_map([table], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(names.iter().any(|n| n == column))
}

/// Projects the schema-1 database knows about.
const KNOWN_PROJECTS: &str = r"
SELECT project_id FROM workflows
UNION SELECT project_id FROM tasks
UNION SELECT project_id FROM schedules
UNION SELECT project_id FROM orc_messages
ORDER BY 1
";

fn migrate_2(tx: &rusqlite::Transaction<'_>, now: &str) -> Result<()> {
    for column in ["principal", "work_id", "dedupe_key"] {
        if !has_column(tx, "orc_messages", column)? {
            tx.execute_batch(&format!(
                "ALTER TABLE orc_messages ADD COLUMN {column} TEXT"
            ))?;
        }
    }
    tx.execute_batch(MIGRATION_2_MAILBOX_INDEXES)?;
    if !has_column(tx, "orc_state", "project_id")? {
        split_orc_state(tx, now)?;
    }
    Ok(())
}

/// Replaces the schema-1 singleton with one row per known project (see [`MIGRATION_2_STATE`]).
fn split_orc_state(tx: &rusqlite::Transaction<'_>, now: &str) -> Result<()> {
    use rusqlite::OptionalExtension;
    tx.execute_batch(MIGRATION_2_STATE)?;
    let projects: Vec<String> = {
        let mut stmt = tx.prepare(KNOWN_PROJECTS)?;
        let rows = stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        rows
    };
    for project in &projects {
        tx.execute(
            "INSERT INTO orc_state_v2 (project_id, orc_id, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?3)",
            rusqlite::params![project, format!("orc-{}", crate::service::new_id()), now],
        )?;
    }
    let legacy = tx
        .query_row(
            "SELECT orc_id, created_at, boots, turns, tokens, last_provider
             FROM orc_state WHERE id = 1",
            [],
            |r| {
                Ok(serde_json::json!({
                    "legacyOrcId": r.get::<_, String>(0)?,
                    "createdAt": r.get::<_, String>(1)?,
                    "boots": r.get::<_, i64>(2)?,
                    "turns": r.get::<_, i64>(3)?,
                    "tokens": r.get::<_, i64>(4)?,
                    "lastProvider": r.get::<_, Option<String>>(5)?,
                }))
            },
        )
        .optional()?;
    if let Some(mut legacy) = legacy {
        legacy["projects"] = serde_json::json!(projects);
        tx.execute(
            "INSERT INTO meta (key, value) VALUES ('orc_singleton_migrated', ?1)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            [legacy.to_string()],
        )?;
    }
    // Verify before the swap: one agent per known project, unique ids.
    let (rows, ids): (i64, i64) = tx.query_row(
        "SELECT COUNT(*), COUNT(DISTINCT orc_id) FROM orc_state_v2",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let expected = i64::try_from(projects.len()).unwrap_or(i64::MAX);
    if rows != expected || ids != expected {
        return Err(crate::error::WorkflowError::internal(
            "per-project Tamma migration failed verification",
        ));
    }
    tx.execute_batch("DROP TABLE orc_state; ALTER TABLE orc_state_v2 RENAME TO orc_state;")?;
    Ok(())
}

fn set_version(tx: &rusqlite::Transaction<'_>, version: i64) -> Result<()> {
    tx.execute(
        "INSERT INTO meta (key, value) VALUES ('schema_version', ?1)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        [version.to_string()],
    )?;
    Ok(())
}

/// The stored schema version (0 for a new file).
fn stored_version(conn: &Connection) -> Result<i64> {
    let has_meta: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'meta')",
        [],
        |r| r.get(0),
    )?;
    if !has_meta {
        return Ok(0);
    }
    Ok(meta(conn, "schema_version")?
        .and_then(|v| v.parse().ok())
        .unwrap_or(0))
}

/// One ordered migration to the schema version it is listed with.
type Migration = fn(&rusqlite::Transaction<'_>, &str) -> Result<()>;

/// Schema 1 grew additively without a version bump, so a version-1 file may still miss later
/// schema-1 tables; re-applying it is idempotent (`IF NOT EXISTS` throughout).
fn migrate_1(tx: &rusqlite::Transaction<'_>, _now: &str) -> Result<()> {
    Ok(tx.execute_batch(MIGRATION_1)?)
}

/// Schema 3: acceptance is no longer its own channel. Acceptance rows become `agent` channel
/// plan/review decision rows (ids, order, bodies and projects unchanged).
fn migrate_3(tx: &rusqlite::Transaction<'_>, _now: &str) -> Result<()> {
    tx.execute_batch(
        "UPDATE orc_messages SET channel = 'agent', kind = 'decision.request'
            WHERE channel = 'acceptance' AND kind = 'acceptance.request';
         UPDATE orc_messages SET channel = 'agent', kind = 'decision.route'
            WHERE channel = 'acceptance' AND kind = 'acceptance.route';
         UPDATE orc_messages SET channel = 'agent' WHERE channel = 'acceptance';",
    )?;
    Ok(())
}

/// Schema 4: record mid-task operator inputs per workflow and index completion-check events.
fn migrate_4(tx: &rusqlite::Transaction<'_>, _now: &str) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS completion_inputs (
            workflow_id TEXT NOT NULL REFERENCES workflows(workflow_id),
            input_id TEXT NOT NULL,
            text TEXT NOT NULL,
            created_at TEXT NOT NULL,
            PRIMARY KEY (workflow_id, input_id)
        );
        CREATE INDEX IF NOT EXISTS outbox_workflow_completion
            ON outbox(json_extract(payload, '$.workflow_id'), id)
            WHERE event_type = 'WORKFLOW.COMPLETION.CHECKED';",
    )?;
    Ok(())
}

/// Schema 5: durable per-project watchers and wake-ups (Tamma's built-in tools).
///
/// `watchers` holds each project's file / alert watchers and wake-ups with a kind-specific
/// cursor; `watch_fires` is the at-most-once fire ledger (one row per `(watch, source_key)`),
/// so a restart never wakes a project twice for the same change.
fn migrate_5(tx: &rusqlite::Transaction<'_>, _now: &str) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS watchers (
            watch_id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            kind TEXT NOT NULL,
            spec TEXT NOT NULL,
            label TEXT NOT NULL,
            state TEXT NOT NULL,
            created_by TEXT NOT NULL,
            cursor TEXT,
            next_at_ms INTEGER,
            fires INTEGER NOT NULL DEFAULT 0,
            last_fired_at TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS watchers_project ON watchers(project_id, state);
        CREATE TABLE IF NOT EXISTS watch_fires (
            watch_id TEXT NOT NULL REFERENCES watchers(watch_id),
            source_key TEXT NOT NULL,
            message_id TEXT,
            fired_at TEXT NOT NULL,
            PRIMARY KEY (watch_id, source_key)
        );",
    )?;
    Ok(())
}

/// Schema 6: issue intake, one row per (project, issue) with its up-front verdict and the run
/// it started.
fn migrate_6(tx: &rusqlite::Transaction<'_>, _now: &str) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS intakes (
            intake_id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            issue TEXT NOT NULL,
            tracker TEXT NOT NULL,
            attempt INTEGER NOT NULL DEFAULT 1,
            verdict TEXT NOT NULL,
            state TEXT NOT NULL,
            workflow_id TEXT,
            last_status TEXT,
            done INTEGER NOT NULL DEFAULT 0,
            claimed_at_ms INTEGER,
            progress_seq INTEGER NOT NULL DEFAULT 0,
            queue_seq INTEGER,
            queue_noted INTEGER NOT NULL DEFAULT 0,
            origin TEXT NOT NULL,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            UNIQUE (project_id, issue)
        );
        CREATE INDEX IF NOT EXISTS intakes_state ON intakes(state);
        CREATE INDEX IF NOT EXISTS intakes_workflow ON intakes(workflow_id);",
    )?;
    Ok(())
}

/// Schema 7: Tamma's own triage state for security alerts, which carry no labels. One row per
/// (project, alert key such as `dependabot:acme/app#5`), with the issue made from it.
fn migrate_7(tx: &rusqlite::Transaction<'_>, _now: &str) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS alert_triage (
            project_id TEXT NOT NULL,
            alert_key TEXT NOT NULL,
            state TEXT NOT NULL CHECK (state IN ('triaging', 'converted', 'dismissed')),
            issue TEXT,
            updated_at TEXT NOT NULL,
            PRIMARY KEY (project_id, alert_key)
        );",
    )?;
    Ok(())
}

/// Schema 8: the repository check's local state. Paths live only here and never in events,
/// run outputs or anything sent off this computer.
fn migrate_8(tx: &rusqlite::Transaction<'_>, _now: &str) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS repo_hygiene_findings (
            workflow_id TEXT NOT NULL,
            path TEXT NOT NULL,
            category TEXT NOT NULL,
            tracked INTEGER NOT NULL,
            PRIMARY KEY (workflow_id, path)
        );
        CREATE TABLE IF NOT EXISTS repo_hygiene_proposals (
            workflow_id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            rules TEXT NOT NULL,
            untrack TEXT NOT NULL,
            fingerprint TEXT NOT NULL,
            approved_fingerprint TEXT,
            created_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS repo_hygiene_keep (
            project_id TEXT NOT NULL,
            path_digest TEXT NOT NULL,
            created_at TEXT NOT NULL,
            PRIMARY KEY (project_id, path_digest)
        );
        CREATE TABLE IF NOT EXISTS repo_hygiene_secrets (
            project_id TEXT NOT NULL,
            path_digest TEXT NOT NULL,
            untracked_at TEXT NOT NULL,
            replaced_at TEXT,
            PRIMARY KEY (project_id, path_digest)
        );",
    )?;
    Ok(())
}

/// Schema 9: local ownership records for Desktop's `tamma:triaging` markers so stale markers
/// can be removed when a Brain cell run expires without touching human-added labels.
fn migrate_9(tx: &rusqlite::Transaction<'_>, _now: &str) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS triage_markers (
            run_id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            issue TEXT NOT NULL,
            tracker TEXT NOT NULL,
            workflow_id TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS triage_markers_project ON triage_markers(project_id);
        CREATE INDEX IF NOT EXISTS triage_markers_workflow ON triage_markers(workflow_id);",
    )?;
    Ok(())
}

/// Schema 10: cross-project hand-offs: an issue of `project_id` waits on a thread of another project
/// (`blocked_by_project_id`) until that thread reports `done`.
fn migrate_10(tx: &rusqlite::Transaction<'_>, _now: &str) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS issue_links (
            thread_id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            issue_ref TEXT,
            from_thread_id TEXT,
            blocked_by_project_id TEXT NOT NULL,
            blocked_by_issue_ref TEXT,
            pr TEXT,
            state TEXT NOT NULL CHECK (state IN ('open', 'done', 'needs_you', 'failed')),
            client_request_id TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS issue_links_by_project ON issue_links (project_id, state);
        CREATE UNIQUE INDEX IF NOT EXISTS issue_links_by_request
            ON issue_links (project_id, client_request_id) WHERE client_request_id IS NOT NULL;",
    )?;
    Ok(())
}

/// Schema 11: the local store of ongoing requirements runs (see [`crate::requirements`]).
fn migrate_11(tx: &rusqlite::Transaction<'_>, _now: &str) -> Result<()> {
    tx.execute_batch(crate::requirements::store::SCHEMA)?;
    Ok(())
}

/// Debug and coding runs (`dev_runs`, `dev_run_data`, `dev_run_docs`).
fn migrate_12(tx: &rusqlite::Transaction<'_>, _now: &str) -> Result<()> {
    tx.execute_batch(crate::devruns::store::SCHEMA)?;
    Ok(())
}

/// Schema 13: the computer or phone a requirements or coding answer came from.
fn migrate_13(tx: &rusqlite::Transaction<'_>, _now: &str) -> Result<()> {
    for table in ["requirements_runs", "dev_runs"] {
        if !has_column(tx, table, "answered_on_device_id")? {
            tx.execute_batch(&format!(
                "ALTER TABLE {table} ADD COLUMN answered_on_device_id TEXT"
            ))?;
        }
    }
    Ok(())
}

/// Schema 14: the local record of `git-commit-push` runs. The commit message, the hook file
/// names and the fingerprints live only here, never in run outputs, events or anything sent off this computer.
fn migrate_14(tx: &rusqlite::Transaction<'_>, _now: &str) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS git_commit_push_runs (
            intent_id TEXT PRIMARY KEY,
            workflow_id TEXT,
            project_id TEXT NOT NULL,
            repo_path TEXT NOT NULL,
            original_path TEXT,
            hook_baseline TEXT,
            message TEXT,
            push INTEGER NOT NULL,
            approved_fingerprint TEXT,
            approved_plan TEXT,
            announced TEXT,
            pre_commit_head TEXT,
            pre_commit_branch TEXT,
            commit_expect TEXT,
            committing INTEGER NOT NULL DEFAULT 0,
            commit_oid TEXT,
            commit_files INTEGER,
            hook_files TEXT,
            paths TEXT,
            created_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS git_commit_push_runs_workflow ON git_commit_push_runs(workflow_id);
        -- However a run ends (finished, failed or cancelled), its message, paths and the hook
        -- file names are not kept.
        CREATE TRIGGER IF NOT EXISTS git_commit_push_runs_ended
        AFTER UPDATE OF status ON workflows
        WHEN NEW.status NOT IN ('running', 'waiting', 'escalated', 'pending')
        BEGIN
            UPDATE git_commit_push_runs SET message = NULL, hook_files = NULL, paths = NULL
            WHERE workflow_id = NEW.workflow_id;
        END;",
    )?;
    Ok(())
}

/// Schema 15: approved hosts and caller-info lists. Early secret-scan builds used version 14
/// for these tables, so also ensure the commit-and-push tables from main's version 14 exist.
fn migrate_15(tx: &rusqlite::Transaction<'_>, now: &str) -> Result<()> {
    migrate_14(tx, now)?;
    tx.execute_batch(crate::net_hosts::SCHEMA)?;
    Ok(())
}

/// Schema 16: partial indexes on `outbox` for Orchestrator background threads (`sideQuestId`
/// and per-project `ORC.SIDE_QUEST.STARTED` lookups) so live-slot checks avoid full table scans.
fn migrate_16(tx: &rusqlite::Transaction<'_>, _now: &str) -> Result<()> {
    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS outbox_side_quests
            ON outbox(json_extract(payload, '$.sideQuestId'), event_type, id)
            WHERE event_type = 'ORC.SIDE_QUEST.STARTED' OR event_type = 'ORC.SIDE_QUEST.FINISHED';
         CREATE INDEX IF NOT EXISTS outbox_side_quests_by_project
            ON outbox(json_extract(payload, '$.projectId'), id)
            WHERE event_type = 'ORC.SIDE_QUEST.STARTED';",
    )?;
    Ok(())
}

/// Schema 17: the optional Juice budget per project and the credits recorded as spent.
fn migrate_17(tx: &rusqlite::Transaction<'_>, _now: &str) -> Result<()> {
    tx.execute_batch(crate::design_budget::SCHEMA)?;
    Ok(())
}

/// Schema 18: remembered approval decisions, per project ([`crate::approval_memory`]). Early
/// builds of #581 stored this table at version 16 or 17, which skipped main's version 16
/// indexes and version 17 budget tables; both are idempotent, so ensure them here.
fn migrate_18(tx: &rusqlite::Transaction<'_>, now: &str) -> Result<()> {
    migrate_16(tx, now)?;
    migrate_17(tx, now)?;
    tx.execute_batch(crate::approval_memory::SCHEMA)?;
    Ok(())
}

/// Schema 19: a requirements run's trouble with its current step, kept across restarts and
/// resumes ([`crate::requirements::store::StageTrouble`]): replies in a row that did not
/// succeed, the failed ones among them, pauses in a row, and until when it is paused.
fn migrate_19(tx: &rusqlite::Transaction<'_>, _now: &str) -> Result<()> {
    for (column, kind) in [
        ("trouble_in_a_row", "INTEGER NOT NULL DEFAULT 0"),
        ("failed_in_a_row", "INTEGER NOT NULL DEFAULT 0"),
        ("pauses_in_a_row", "INTEGER NOT NULL DEFAULT 0"),
        ("paused_until_ms", "INTEGER"),
    ] {
        if !has_column(tx, "requirements_runs", column)? {
            tx.execute_batch(&format!(
                "ALTER TABLE requirements_runs ADD COLUMN {column} {kind}"
            ))?;
        }
    }
    Ok(())
}

/// Schema 20: indexed durable state table for held out-of-allowlist tool decisions so bounded
/// recovery reads O(1) by `decision_key` on a separate read connection. A row is open
/// (`escalated`: asked, not answered) or terminal; recovery answers only a terminal one.
fn migrate_20(tx: &rusqlite::Transaction<'_>, _now: &str) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS held_tool_decisions (
             decision_key TEXT PRIMARY KEY,
             state TEXT NOT NULL CHECK (state IN ('proceed', 'refuse', 'expired', 'escalated')),
             decider TEXT NOT NULL,
             reason TEXT,
             decision_ms INTEGER NOT NULL,
             deadline_exceeded INTEGER NOT NULL DEFAULT 0,
             updated_at TEXT NOT NULL
         );",
    )?;
    Ok(())
}

/// Schema 21: what a shared flow's `repos.find` step found, read by its `repos.record` step.
/// Local only: paths and remote addresses never leave this table except into the host's
/// project repository list.
fn migrate_21(tx: &rusqlite::Transaction<'_>, _now: &str) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS repos_found (
            workflow_id TEXT NOT NULL,
            rel TEXT NOT NULL,
            path TEXT NOT NULL,
            repo_id TEXT NOT NULL,
            default_branch TEXT,
            remote_url TEXT,
            PRIMARY KEY (workflow_id, rel)
        );
        -- However a discovery run ends (finished, failed or cancelled), the folders it found
        -- are not kept: the project's own list holds what was recorded. A run row is never
        -- deleted (runs are kept as history), so ending is the only way out.
        CREATE TRIGGER IF NOT EXISTS repos_found_ended
        AFTER UPDATE OF status ON workflows
        WHEN NEW.status NOT IN ('running', 'waiting', 'escalated', 'pending')
        BEGIN
            DELETE FROM repos_found WHERE workflow_id = NEW.workflow_id;
        END;",
    )?;
    Ok(())
}

/// Schema 22: the project chat's message queue ([`crate::orc::queue`]).
fn migrate_22(tx: &rusqlite::Transaction<'_>, _now: &str) -> Result<()> {
    tx.execute_batch(crate::orc::queue::SCHEMA)?;
    Ok(())
}

/// Schema 23: the processes Tamma started for a project's runs (`processes.rs`), each with
/// its process id and the start time the OS gave it, so a later stop matches both and never
/// a reused id, and the instance that recorded it (a start stops what an earlier instance
/// left). Local only: no process id leaves this table.
fn migrate_23(tx: &rusqlite::Transaction<'_>, _now: &str) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS recorded_processes (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            project_id TEXT NOT NULL,
            workflow_id TEXT NOT NULL,
            thread_id TEXT,
            kind TEXT NOT NULL,
            pid INTEGER NOT NULL,
            start_time INTEGER NOT NULL,
            boot_id TEXT,
            process_group INTEGER NOT NULL DEFAULT 0,
            recorded_at TEXT NOT NULL,
            ended_at TEXT,
            end_reason TEXT,
            unverifiable_since TEXT,
            instance_id TEXT,
            session_id INTEGER
        );
        CREATE INDEX IF NOT EXISTS recorded_processes_open
            ON recorded_processes (project_id) WHERE ended_at IS NULL;
        CREATE INDEX IF NOT EXISTS recorded_processes_run
            ON recorded_processes (workflow_id) WHERE ended_at IS NULL;",
    )?;
    Ok(())
}

/// The store flow starts kept until their flow comes (#1124).
fn migrate_24(tx: &rusqlite::Transaction<'_>, _now: &str) -> Result<()> {
    held_flow_starts(tx)
}

/// Unified daemon persistence for person refusals across runs, checkouts, and parts.
fn migrate_25(tx: &rusqlite::Transaction<'_>, _now: &str) -> Result<()> {
    person_refusal_tables(tx)
}

fn person_refusal_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS checkout_action_refusals (
            checkout_key TEXT NOT NULL,
            action_key TEXT NOT NULL,
            target TEXT NOT NULL,
            content_hash TEXT NOT NULL,
            kind TEXT NOT NULL CHECK (kind IN ('no', 'left')),
            recorded_at TEXT NOT NULL,
            PRIMARY KEY (checkout_key, action_key, target, content_hash)
        );
        CREATE INDEX IF NOT EXISTS checkout_action_refusals_lookup
            ON checkout_action_refusals (checkout_key, action_key);
        CREATE TABLE IF NOT EXISTS run_action_kind_refusals (
            scope_key TEXT NOT NULL,
            action_key TEXT NOT NULL,
            kind TEXT NOT NULL CHECK (kind IN ('no', 'left')),
            recorded_at TEXT NOT NULL,
            PRIMARY KEY (scope_key, action_key)
        );
        CREATE TABLE IF NOT EXISTS run_subject_refusals (
            scope_key TEXT NOT NULL,
            subject TEXT NOT NULL,
            recorded_at TEXT NOT NULL,
            PRIMARY KEY (scope_key, subject)
        );",
    )?;
    Ok(())
}

/// Makes the table of kept store flow starts if it is not there. Run by its migration and again
/// on every open, so it does not hang on its migration's number: a file another build stamped
/// with that number for something else still gets it. One start is kept per flow, project,
/// trigger, asker and the asker's request id.
fn held_flow_starts(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS held_flow_starts (
            held_id TEXT PRIMARY KEY,
            flow_id TEXT NOT NULL,
            project_id TEXT NOT NULL,
            trigger TEXT NOT NULL,
            request_id TEXT,
            raw TEXT NOT NULL,
            principal TEXT NOT NULL,
            held_at TEXT NOT NULL
        );
        CREATE UNIQUE INDEX IF NOT EXISTS held_flow_starts_one_asker
            ON held_flow_starts (flow_id, project_id, trigger, principal, request_id);
        CREATE INDEX IF NOT EXISTS held_flow_starts_project ON held_flow_starts (project_id);",
    )?;
    Ok(())
}

/// Ensures `git_commit_push_runs.paths` exists on upgraded databases and that the ended
/// trigger wipes `paths` alongside `message` and `hook_files` when a run ends.
fn git_commit_push_paths_column(conn: &Connection) -> Result<()> {
    if !has_column(conn, "git_commit_push_runs", "paths")? {
        conn.execute_batch(
            "ALTER TABLE git_commit_push_runs ADD COLUMN paths TEXT;
             DROP TRIGGER IF EXISTS git_commit_push_runs_ended;
             CREATE TRIGGER git_commit_push_runs_ended
             AFTER UPDATE OF status ON workflows
             WHEN NEW.status NOT IN ('running', 'waiting', 'escalated', 'pending')
             BEGIN
                 UPDATE git_commit_push_runs SET message = NULL, hook_files = NULL, paths = NULL
                 WHERE workflow_id = NEW.workflow_id;
             END;",
        )?;
    }
    Ok(())
}

/// Schema 26: person-added package install proxy hosts (`install_proxy_hosts`).
fn migrate_26(tx: &rusqlite::Transaction<'_>, _now: &str) -> Result<()> {
    tx.execute_batch(crate::install_hosts::SCHEMA)?;
    Ok(())
}

/// Tracks the lowered autonomy dial for runs that were open when the dial decreased,
/// persisted in SQLite so the state survives between turns and across restarts.
fn run_dial_floors_table(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS run_dial_floors (
            workflow_id TEXT PRIMARY KEY,
            lowered_dial INTEGER NOT NULL,
            updated_at TEXT NOT NULL
        );",
    )?;
    Ok(())
}

const MIGRATIONS: &[(i64, Migration)] = &[
    (1, migrate_1),
    (2, migrate_2),
    (3, migrate_3),
    (4, migrate_4),
    (5, migrate_5),
    (6, migrate_6),
    (7, migrate_7),
    (8, migrate_8),
    (9, migrate_9),
    (10, migrate_10),
    (11, migrate_11),
    (12, migrate_12),
    (13, migrate_13),
    (14, migrate_14),
    (15, migrate_15),
    (16, migrate_16),
    (17, migrate_17),
    (18, migrate_18),
    (19, migrate_19),
    (20, migrate_20),
    (21, migrate_21),
    (22, migrate_22),
    (23, migrate_23),
    (24, migrate_24),
    (25, migrate_25),
    (26, migrate_26),
];

/// Opens (creating if needed) and migrates the database.
///
/// Before the first migration of an existing file, a one-time WAL-safe copy is written next
/// to it as `<file>.bak-<from version>` (`VACUUM INTO`; never overwritten, so a later
/// re-upgrade keeps the original). Each migration then runs in its own `BEGIN IMMEDIATE`
/// transaction that reads the stored version, applies the step only if still needed and
/// stamps the new version, so concurrent openers and crashes leave the file at the last
/// completed version. Migrations are idempotent against a file whose stamp an older daemon
/// rolled back. `now` stamps rows a migration creates.
pub fn open(path: &Path, now: &str) -> Result<Connection> {
    let mut conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "FULL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    let version = stored_version(&conn)?;
    refuse_newer(version)?;
    if (1..SCHEMA_VERSION).contains(&version) {
        backup_once(&conn, path, version)?;
    }
    for (target, migrate) in MIGRATIONS {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let current = stored_version(&tx)?;
        refuse_newer(current)?;
        // Schema 1 is re-applied while the stamp is still 1 (see `migrate_1`).
        if current < *target || (*target == 1 && current == 1) {
            migrate(&tx, now)?;
            set_version(&tx, *target)?;
        }
        tx.commit()?;
    }
    held_flow_starts(&conn)?;
    person_refusal_tables(&conn)?;
    run_dial_floors_table(&conn)?;
    git_commit_push_paths_column(&conn)?;
    crate::blocks_v1::safety::ensure_tables(&conn)?;
    crate::blocks_v1::approvals::ensure_tables(&conn)?;
    crate::blocks_v1::one_move::ensure_tables(&conn)?;
    crate::blocks_v1::refusals::ensure_tables(&conn)?;
    crate::blocks_v1::open_points::ensure_tables(&conn)?;
    crate::blocks_v1::pre_start::ensure_tables(&conn)?;
    crate::blocks_v1::taken_back::ensure_tables(&conn)?;
    crate::blocks_v1::who_checks::ensure_tables(&conn)?;
    crate::blocks_v1::open_wish::ensure_tables(&conn)?;
    crate::blocks_v1::choice_with_words::ensure_tables(&conn)?;
    crate::blocks_v1::orchestrator_boundary::ensure_tables(&conn)?;
    crate::blocks_v1::step_progress::ensure_tables(&conn)?;
    crate::blocks_v1::restart_recovery::ensure_tables(&conn)?;
    crate::blocks_v1::driver::ensure_tables(&conn)?;
    crate::blocks_v1::service_ipc::ensure_tables(&conn)?;
    Ok(conn)
}

/// Opens a separate read-only WAL connection for bounded O(1) recovery lookups that must never
/// contend with the writer connection's mutex during a stalled commit.
pub fn open_readonly(path: &Path) -> Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(std::time::Duration::from_millis(25))?;
    Ok(conn)
}

fn refuse_newer(version: i64) -> Result<()> {
    if version > SCHEMA_VERSION {
        return Err(crate::error::WorkflowError::internal(format!(
            "the workflow database is from a newer Tamma (schema {version}; this build reads up to {SCHEMA_VERSION})"
        )));
    }
    Ok(())
}

/// The one-time backup taken before migrating a file stamped `from`.
pub fn backup_path(path: &Path, from: i64) -> std::path::PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".bak-{from}"));
    path.with_file_name(name)
}

fn backup_once(conn: &Connection, path: &Path, from: i64) -> Result<()> {
    let backup = backup_path(path, from);
    if backup.exists() {
        return Ok(());
    }
    conn.execute("VACUUM INTO ?1", [backup.to_string_lossy().as_ref()])?;
    Ok(())
}

/// Reads one `meta` value.
pub fn meta(conn: &Connection, key: &str) -> Result<Option<String>> {
    use rusqlite::OptionalExtension;
    Ok(conn
        .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file another build stamped 24 for its own change (#1111 marks status checks) still
    /// gets the kept store flow starts' table, whatever number that migration has here.
    #[test]
    fn a_file_stamped_24_by_another_change_still_gets_the_held_flow_starts_table() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workflows.sqlite");
        {
            let mut conn = Connection::open(&path).unwrap();
            for (target, migrate) in MIGRATIONS.iter().filter(|(v, _)| *v <= 23) {
                let tx = conn.transaction().unwrap();
                migrate(&tx, "2026-11-01T00:00:00Z").unwrap();
                set_version(&tx, *target).unwrap();
                tx.commit().unwrap();
            }
            // The other change's 24: something else, and the stamp.
            let tx = conn.transaction().unwrap();
            tx.execute("UPDATE workflows SET params = params", [])
                .unwrap();
            set_version(&tx, 24).unwrap();
            tx.commit().unwrap();
            let tables: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE name = 'held_flow_starts'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(tables, 0);
        }
        let conn = open(&path, "2026-12-01T00:00:00Z").unwrap();
        assert_eq!(stored_version(&conn).unwrap(), SCHEMA_VERSION);
        let insert = "INSERT INTO held_flow_starts
            (held_id, flow_id, project_id, trigger, request_id, raw, principal, held_at)
            VALUES (?1, 'f', 'p', 't', ?2, '{}', 'local:test', 'now')";
        conn.execute(insert, ["held-1", "ask-1"]).unwrap();
        // One kept start per flow, project, trigger, asker and the asker's request id.
        assert!(conn.execute(insert, ["held-2", "ask-1"]).is_err());
        // Another asker's same request id is its own start.
        let device = "INSERT INTO held_flow_starts
            (held_id, flow_id, project_id, trigger, request_id, raw, principal, held_at)
            VALUES (?1, 'f', 'p', 't', ?2, '{}', 'device:d1', 'now')";
        conn.execute(device, ["held-5", "ask-1"]).unwrap();
        // A start with no request id is its own, however many there are.
        let own = "INSERT INTO held_flow_starts
            (held_id, flow_id, project_id, trigger, request_id, raw, principal, held_at)
            VALUES (?1, 'f', 'p', 't', NULL, '{}', 'local:test', 'now')";
        conn.execute(own, ["held-3"]).unwrap();
        conn.execute(own, ["held-4"]).unwrap();
        drop(conn);
        // Opened again, what was kept stays.
        let conn = open(&path, "2026-12-02T00:00:00Z").unwrap();
        let kept: i64 = conn
            .query_row("SELECT COUNT(*) FROM held_flow_starts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(kept, 4);
    }

    /// A file at schema 6 (the release before alert triage) with one intake row.
    fn schema_6(path: &Path) {
        let mut conn = Connection::open(path).unwrap();
        for (target, migrate) in MIGRATIONS.iter().filter(|(v, _)| *v <= 6) {
            let tx = conn.transaction().unwrap();
            migrate(&tx, "2026-11-01T00:00:00Z").unwrap();
            set_version(&tx, *target).unwrap();
            tx.commit().unwrap();
        }
        conn.execute(
            "INSERT INTO intakes (intake_id, project_id, issue, tracker, verdict, state, origin,
                created_at, updated_at)
             VALUES ('i1', 'p1', '#7', 'github', 'queued', 'queued', 'tamma', 'x', 'x')",
            [],
        )
        .unwrap();
        assert_eq!(stored_version(&conn).unwrap(), 6);
    }

    #[test]
    fn schema_6_upgrades_to_alert_triage_and_keeps_its_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workflows.sqlite");
        schema_6(&path);
        let conn = open(&path, "2026-12-01T00:00:00Z").unwrap();
        assert_eq!(stored_version(&conn).unwrap(), SCHEMA_VERSION);
        assert!(backup_path(&path, 6).exists());
        let intakes: i64 = conn
            .query_row("SELECT COUNT(*) FROM intakes", [], |r| r.get(0))
            .unwrap();
        assert_eq!(intakes, 1);
        conn.execute(
            "INSERT INTO alert_triage (project_id, alert_key, state, issue, updated_at)
             VALUES ('p1', 'dependabot:acme/app#5', 'converted', 'acme/app#9', 'now')",
            [],
        )
        .unwrap();
        // Only the three states are kept.
        assert!(conn
            .execute(
                "INSERT INTO alert_triage (project_id, alert_key, state, updated_at)
                 VALUES ('p1', 'dependabot:acme/app#6', 'ignored', 'now')",
                [],
            )
            .is_err());
        drop(conn);
        // Opening again changes nothing.
        let conn = open(&path, "2026-12-02T00:00:00Z").unwrap();
        let rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM alert_triage", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 1);
    }

    #[test]
    fn schema_12_gains_the_answering_device_column() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workflows.sqlite");
        let conn = open(&path, "2026-12-01T00:00:00Z").unwrap();
        // A schema-12 file: the runs tables as migrations 11 and 12 made them before.
        conn.execute_batch(
            "ALTER TABLE requirements_runs DROP COLUMN answered_on_device_id;
             ALTER TABLE dev_runs DROP COLUMN answered_on_device_id;
             UPDATE meta SET value = '12' WHERE key = 'schema_version';",
        )
        .unwrap();
        drop(conn);
        let conn = open(&path, "2026-12-02T00:00:00Z").unwrap();
        assert_eq!(stored_version(&conn).unwrap(), SCHEMA_VERSION);
        for table in ["requirements_runs", "dev_runs"] {
            assert!(
                has_column(&conn, table, "answered_on_device_id").unwrap(),
                "{table}"
            );
        }
        drop(conn);
        // Opening again changes nothing.
        let conn = open(&path, "2026-12-03T00:00:00Z").unwrap();
        assert_eq!(stored_version(&conn).unwrap(), SCHEMA_VERSION);
    }

    /// A schema-21 file, made by the earlier steps themselves, gains the registry at 23.
    #[test]
    fn schema_21_gains_the_recorded_process_registry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workflows.sqlite");
        let mut conn = Connection::open(&path).unwrap();
        for (target, migrate) in MIGRATIONS.iter().filter(|(v, _)| *v <= 21) {
            let tx = conn.transaction().unwrap();
            migrate(&tx, "2026-12-01T00:00:00Z").unwrap();
            set_version(&tx, *target).unwrap();
            tx.commit().unwrap();
        }
        assert_eq!(stored_version(&conn).unwrap(), 21);
        assert!(!has(&conn, "recorded_processes"));
        drop(conn);
        let conn = open(&path, "2026-12-02T00:00:00Z").unwrap();
        assert_eq!(stored_version(&conn).unwrap(), SCHEMA_VERSION);
        assert!(backup_path(&path, 21).exists());
        for column in [
            "workflow_id",
            "start_time",
            "boot_id",
            "process_group",
            "unverifiable_since",
            "instance_id",
            "session_id",
        ] {
            assert!(
                has_column(&conn, "recorded_processes", column).unwrap(),
                "{column}"
            );
        }
        // Every row names the run it was recorded for.
        assert!(conn
            .execute(
                "INSERT INTO recorded_processes
                   (project_id, kind, pid, start_time, recorded_at)
                 VALUES ('p', 'preview', 4242, 1, 'now')",
                [],
            )
            .is_err());
        drop(conn);
        // Opening again changes nothing.
        let conn = open(&path, "2026-12-03T00:00:00Z").unwrap();
        assert_eq!(stored_version(&conn).unwrap(), SCHEMA_VERSION);
    }

    #[test]
    fn pre_merge_secret_scan_database_gains_the_commit_tables() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workflows.sqlite");
        let conn = open(&path, "2026-12-01T00:00:00Z").unwrap();
        conn.execute_batch(
            "DROP TRIGGER git_commit_push_runs_ended;
             DROP TABLE git_commit_push_runs;
             INSERT INTO approved_hosts (project_id, kind, host, granted_at, granted_by)
             VALUES ('p', 'secret', 'api.example.test', 'now', 'local:dev');
             UPDATE meta SET value = '14' WHERE key = 'schema_version';",
        )
        .unwrap();
        drop(conn);
        let conn = open(&path, "2026-12-02T00:00:00Z").unwrap();
        assert_eq!(stored_version(&conn).unwrap(), SCHEMA_VERSION);
        conn.prepare("SELECT intent_id FROM git_commit_push_runs")
            .unwrap();
        let approved: i64 = conn
            .query_row("SELECT COUNT(*) FROM approved_hosts", [], |row| row.get(0))
            .unwrap();
        assert_eq!(approved, 1);
    }

    #[test]
    fn schema_14_gains_the_secret_scan_host_tables() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workflows.sqlite");
        let conn = open(&path, "2026-12-01T00:00:00Z").unwrap();
        conn.execute_batch(
            "DROP TABLE approved_hosts; DROP TABLE caller_info_hosts;
             UPDATE meta SET value = '14' WHERE key = 'schema_version';",
        )
        .unwrap();
        drop(conn);
        let conn = open(&path, "2026-12-02T00:00:00Z").unwrap();
        assert_eq!(stored_version(&conn).unwrap(), SCHEMA_VERSION);
        conn.execute(
            "INSERT INTO approved_hosts (project_id, kind, host, granted_at, granted_by)
             VALUES ('p', 'secret', 'api.example.test', 'now', 'local:dev')",
            [],
        )
        .unwrap();
        // Closed kinds and ports, and one active row per host.
        for bad in [
            "INSERT INTO approved_hosts (project_id, kind, host, granted_at, granted_by)
             VALUES ('p', 'any', 'h.example.test', 'now', 'x')",
            "INSERT INTO approved_hosts (project_id, kind, host, port, granted_at, granted_by)
             VALUES ('p', 'secret', 'h.example.test', 0, 'now', 'x')",
            "INSERT INTO approved_hosts (project_id, kind, host, granted_at, granted_by)
             VALUES ('p', 'secret', 'api.example.test', 'now', 'x')",
            "INSERT INTO caller_info_hosts (project_id, host, list, reason, added_at, updated_at)
             VALUES ('p', 'h.example.test', 'allow', 'redirect', 'now', 'now')",
            "INSERT INTO caller_info_hosts (project_id, host, list, reason, added_at, updated_at)
             VALUES ('p', 'h.example.test', 'warn', 'other', 'now', 'now')",
        ] {
            assert!(conn.execute(bad, []).is_err(), "{bad}");
        }
        drop(conn);
        let conn = open(&path, "2026-12-03T00:00:00Z").unwrap();
        assert_eq!(stored_version(&conn).unwrap(), SCHEMA_VERSION);
    }

    /// Does `name` exist in the database, as a table or an index?
    fn has(conn: &Connection, name: &str) -> bool {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = ?1)",
            [name],
            |r| r.get(0),
        )
        .unwrap()
    }

    /// Main's schema 17 (the Juice budget tables) gains the approval memory table at 18.
    #[test]
    fn schema_17_gains_the_approval_memory_table() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workflows.sqlite");
        let conn = open(&path, "2026-12-01T00:00:00Z").unwrap();
        conn.execute_batch(
            "DROP TABLE approval_memory;
             UPDATE meta SET value = '17' WHERE key = 'schema_version';",
        )
        .unwrap();
        assert!(!has(&conn, "approval_memory"));
        drop(conn);
        let conn = open(&path, "2026-12-02T00:00:00Z").unwrap();
        assert_eq!(stored_version(&conn).unwrap(), SCHEMA_VERSION);
        assert!(has(&conn, "approval_memory"));
        assert!(has(&conn, "approval_memory_active"));
        assert!(has(&conn, "design_budgets"));
    }

    /// Early builds of #581 stored the approval memory table at 16 or 17, so such a file has
    /// the table but not main's side-quest indexes (16) or Juice budget tables (17): 18 adds
    /// them and keeps the remembered rows.
    #[test]
    fn an_early_approval_memory_database_gains_main_s_16_and_17() {
        for early in ["16", "17"] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("workflows.sqlite");
            let conn = open(&path, "2026-12-01T00:00:00Z").unwrap();
            conn.execute_batch(&format!(
                "DROP INDEX outbox_side_quests;
                 DROP INDEX outbox_side_quests_by_project;
                 DROP TABLE design_budgets;
                 DROP TABLE design_spend;
                 DROP TABLE design_price;
                 DROP TABLE design_held;
                 UPDATE meta SET value = '{early}' WHERE key = 'schema_version';"
            ))
            .unwrap();
            let rows = |conn: &Connection| -> i64 {
                conn.query_row("SELECT COUNT(*) FROM approval_memory", [], |r| r.get(0))
                    .unwrap()
            };
            let before = rows(&conn);
            drop(conn);
            let conn = open(&path, "2026-12-02T00:00:00Z").unwrap();
            assert_eq!(stored_version(&conn).unwrap(), SCHEMA_VERSION, "{early}");
            for name in [
                "outbox_side_quests",
                "outbox_side_quests_by_project",
                "design_budgets",
                "design_spend",
                "design_spend_period",
                "design_price",
                "design_held",
            ] {
                assert!(has(&conn, name), "{early}: {name}");
            }
            assert_eq!(rows(&conn), before, "{early}");
        }
    }

    /// A database exactly as the build before the chat queue left it (schema 21: the held tool
    /// decisions of 20 and the found repositories of 21) opens, keeps its rows and gains the
    /// queue at 22.
    #[test]
    fn schema_21_keeps_its_rows_and_gains_the_chat_queue() {
        let now = "2026-12-01T00:00:00Z";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workflows.sqlite");
        let mut conn = Connection::open(&path).unwrap();
        let tx = conn.transaction().unwrap();
        for (version, migrate) in MIGRATIONS.iter().filter(|(v, _)| *v <= 21) {
            migrate(&tx, now).unwrap();
            set_version(&tx, *version).unwrap();
        }
        tx.execute_batch(
            "INSERT INTO held_tool_decisions (decision_key, state, decider, decision_ms, updated_at)
             VALUES ('k', 'refuse', 'person', 1, '2026-12-01');
             INSERT INTO repos_found (workflow_id, rel, path, repo_id)
             VALUES ('wf-1', 'app', 'app', 'r-1');",
        )
        .unwrap();
        tx.commit().unwrap();
        let has = |conn: &Connection, name: &str| -> bool {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = ?1)",
                [name],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert!(!has(&conn, "chat_queue"), "that build had no chat queue");
        drop(conn);
        let conn = open(&path, now).unwrap();
        assert_eq!(stored_version(&conn).unwrap(), SCHEMA_VERSION);
        for name in ["chat_queue", "chat_queue_paused"] {
            assert!(has(&conn, name), "{name}");
        }
        let state: String = conn
            .query_row("SELECT state FROM held_tool_decisions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(state, "refuse");
        let found: String = conn
            .query_row("SELECT repo_id FROM repos_found", [], |r| r.get(0))
            .unwrap();
        assert_eq!(found, "r-1");
    }

    #[test]
    fn schema_15_gains_side_quest_outbox_indexes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workflows.sqlite");
        let conn = open(&path, "2026-12-01T00:00:00Z").unwrap();
        conn.execute_batch(
            "DROP INDEX IF EXISTS outbox_side_quests;
             DROP INDEX IF EXISTS outbox_side_quests_by_project;
             UPDATE meta SET value = '15' WHERE key = 'schema_version';",
        )
        .unwrap();
        drop(conn);
        let conn = open(&path, "2026-12-02T00:00:00Z").unwrap();
        assert_eq!(stored_version(&conn).unwrap(), SCHEMA_VERSION);
        for index in ["outbox_side_quests", "outbox_side_quests_by_project"] {
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = ?1)",
                    [index],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(exists, "missing partial index {index}");
        }
        let explain = |sql: &str| -> String {
            conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap()
                .query_map([], |r| r.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
                .join("\n")
        };
        let live_plan = explain(
            "SELECT json_extract(payload, '$.sideQuestId') FROM outbox
             WHERE event_type = 'ORC.SIDE_QUEST.STARTED'
               AND json_extract(payload, '$.projectId') = 'proj'
               AND NOT EXISTS (
                   SELECT 1 FROM outbox f
                   WHERE f.event_type = 'ORC.SIDE_QUEST.FINISHED'
                     AND json_extract(f.payload, '$.sideQuestId') = json_extract(outbox.payload, '$.sideQuestId')
               )",
        );
        assert!(
            live_plan.contains("outbox_side_quests_by_project (")
                && live_plan.contains("outbox_side_quests (")
                && !live_plan.contains("SCAN outbox")
                && !live_plan.contains("SCAN f"),
            "expected both partial indexes with no table scan in live_side_quests plan:\n{live_plan}"
        );
        for event_type in ["ORC.SIDE_QUEST.STARTED", "ORC.SIDE_QUEST.FINISHED"] {
            let lookup_plan = explain(&format!(
                "SELECT payload FROM outbox
                 WHERE event_type = '{event_type}'
                   AND json_extract(payload, '$.sideQuestId') = 'sq-1'
                   AND EXISTS (SELECT 1 FROM json_each(outbox.tags) t
                               WHERE json_extract(t.value, '$[0]') = 'sideQuestId'
                                 AND json_extract(t.value, '$[1]') = 'sq-1')
                 ORDER BY id DESC LIMIT 1"
            ));
            assert!(
                lookup_plan.contains("outbox_side_quests (")
                    && !lookup_plan.contains("SCAN outbox"),
                "expected outbox_side_quests partial index with no table scan for {event_type}:\n{lookup_plan}"
            );
        }
    }

    /// Main's schema 20 (the held tool decisions) gains the found repositories at 21 and keeps
    /// its rows. The file is made by main's own steps, not by taking 21 off a newer one.
    #[test]
    fn schema_20_gains_the_found_repositories_and_keeps_the_held_decisions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workflows.sqlite");
        let mut conn = Connection::open(&path).unwrap();
        for (target, migrate) in MIGRATIONS.iter().filter(|(v, _)| *v <= 20) {
            let tx = conn.transaction().unwrap();
            migrate(&tx, "2026-12-01T00:00:00Z").unwrap();
            set_version(&tx, *target).unwrap();
            tx.commit().unwrap();
        }
        conn.execute(
            "INSERT INTO held_tool_decisions (decision_key, state, decider, decision_ms, updated_at)
             VALUES ('k1', 'proceed', 'rules', 3, 'now')",
            [],
        )
        .unwrap();
        assert_eq!(stored_version(&conn).unwrap(), 20);
        assert!(!has(&conn, "repos_found"));
        drop(conn);
        let conn = open(&path, "2026-12-02T00:00:00Z").unwrap();
        assert_eq!(stored_version(&conn).unwrap(), SCHEMA_VERSION);
        assert!(backup_path(&path, 20).exists());
        assert!(has(&conn, "repos_found"));
        assert!(has(&conn, "repos_found_ended"));
        let state: String = conn
            .query_row(
                "SELECT state FROM held_tool_decisions WHERE decision_key = 'k1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(state, "proceed");
    }

    #[test]
    fn schema_24_gains_the_person_refusal_tables() {
        let now = "2026-12-29T00:00:00Z";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workflows.sqlite");
        {
            let mut conn = Connection::open(&path).unwrap();
            for (target, migrate) in MIGRATIONS.iter().filter(|(v, _)| *v <= 24) {
                let tx = conn.transaction().unwrap();
                migrate(&tx, now).unwrap();
                set_version(&tx, *target).unwrap();
                tx.commit().unwrap();
            }
            assert!(!has(&conn, "checkout_action_refusals"));
            assert!(!has(&conn, "run_action_kind_refusals"));
            assert!(!has(&conn, "run_subject_refusals"));
        }
        let conn = open(&path, now).unwrap();
        assert_eq!(stored_version(&conn).unwrap(), SCHEMA_VERSION);
        for name in [
            "checkout_action_refusals",
            "checkout_action_refusals_lookup",
            "run_action_kind_refusals",
            "run_subject_refusals",
        ] {
            assert!(has(&conn, name), "missing migrated object {name}");
        }
    }

    #[test]
    fn schema_25_gains_install_proxy_hosts_table() {
        let now = "2027-01-01T00:00:00Z";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workflows.sqlite");
        {
            let mut conn = Connection::open(&path).unwrap();
            for (target, migrate) in MIGRATIONS.iter().filter(|(v, _)| *v <= 25) {
                let tx = conn.transaction().unwrap();
                migrate(&tx, now).unwrap();
                set_version(&tx, *target).unwrap();
                tx.commit().unwrap();
            }
            assert!(!has(&conn, "install_proxy_hosts"));
        }
        let conn = open(&path, now).unwrap();
        assert_eq!(stored_version(&conn).unwrap(), SCHEMA_VERSION);
        assert!(has(&conn, "install_proxy_hosts"));
        assert!(has(&conn, "install_proxy_hosts_active"));
    }

    #[test]
    fn workflows_database_opens_with_synchronous_full() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workflows.sqlite");
        let conn = open(&path, "2026-12-17T00:00:00Z").unwrap();
        let sync_mode: i64 = conn
            .pragma_query_value(None, "synchronous", |r| r.get(0))
            .unwrap();
        assert_eq!(
            sync_mode, 2,
            "workflows.sqlite must stay PRAGMA synchronous = FULL (2)"
        );
        let journal: String = conn
            .pragma_query_value(None, "journal_mode", |r| r.get(0))
            .unwrap();
        assert_eq!(journal.to_ascii_lowercase(), "wal");
    }

    #[test]
    fn existing_database_gains_git_commit_push_paths_column_and_trigger() {
        let now = "2027-01-01T00:00:00Z";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workflows.sqlite");
        {
            let conn = open(&path, now).unwrap();
            conn.execute_batch("ALTER TABLE git_commit_push_runs DROP COLUMN paths;")
                .unwrap();
            assert!(!has_column(&conn, "git_commit_push_runs", "paths").unwrap());
        }
        let conn = open(&path, now).unwrap();
        assert!(has_column(&conn, "git_commit_push_runs", "paths").unwrap());
    }
}
