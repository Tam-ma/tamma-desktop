-- A schema-1 workflow database (Tamma 0.1.11): one daemon-wide Tamma agent in
-- `orc_state` (id = 1), chat and acceptance history for two projects, and a third
-- project known only from a schedule (no messages). Used by tests/orc_migration.rs.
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

INSERT INTO meta (key, value) VALUES ('schema_version', '1');
INSERT INTO schedules (schedule_id, version, project_id, definition_id, trigger, input, enabled, overlap, misfire, cursor_ms, created_at, updated_at)
VALUES ('sched-farm', 1, 'farm', 'adl.triage', '{"kind":"cron","expr":"0 9 * * *"}', '{}', 1, 'skip', 'skip', 0, '2026-11-01T00:00:00Z', '2026-11-01T00:00:00Z');
INSERT INTO orc_state (id, orc_id, created_at, boots, turns, tokens, last_provider, updated_at)
VALUES (1, 'orc-legacy0001', '2026-11-01T00:00:00Z', 5, 3, 120, 'acct-legacy', '2026-11-20T00:00:00Z');
INSERT INTO orc_messages (message_id, channel, direction, project_id, kind, body, correlation_id, causation_id, state, created_at) VALUES
  ('m1', 'chat', 'inbound', 'default', 'user', '{"text":"hello from default","author":"local:test"}', NULL, NULL, 'recorded', '2026-11-01T00:00:01Z'),
  ('m2', 'chat', 'outbound', 'default', 'orc', '{"text":"hi","tool_results":0}', NULL, 'm1', 'recorded', '2026-11-01T00:00:02Z'),
  ('m3', 'chat', 'inbound', 'shop', 'user', '{"text":"hello from shop","author":"local:test"}', NULL, NULL, 'recorded', '2026-11-02T00:00:01Z'),
  ('m4', 'chat', 'outbound', 'shop', 'orc', '{"text":"shop reply","tool_results":0}', NULL, 'm3', 'recorded', '2026-11-02T00:00:02Z'),
  ('m5', 'acceptance', 'outbound', 'shop', 'acceptance.route', '{"decision":"self_accept"}', 'wf-1', 'bm-1', 'recorded', '2026-11-02T00:00:03Z');
-- Gate history: one self-accepted gate (legacy principal) and one human-resolved gate with its
-- Task View item, plus delivered outbox rows.
INSERT INTO bookmarks (bookmark_id, workflow_id, generation, gate, subject_id, subject_revision, attempt, request, response_schema, opened_at, closed_at, consumed_by, response) VALUES
  ('bm-1', 'wf-1', 1, 'accept', 'doc-1', '1', 0, '{"project_id":"shop","document_id":"doc-1"}', 'acceptance-decision/v1', '2026-11-02T00:00:03Z', '2026-11-02T00:00:03Z', 'orc:orc-legacy0001', '{"decision":"accept","by":"orc:orc-legacy0001"}'),
  ('bm-2', 'wf-1', 1, 'accept', 'doc-2', '1', 0, '{"project_id":"shop","document_id":"doc-2"}', 'acceptance-decision/v1', '2026-11-02T00:01:00Z', '2026-11-02T00:02:00Z', 'local:test', '{"decision":"accept"}');
INSERT INTO tasks (task_id, bookmark_id, kind, workflow_id, issue_id, project_id, title, summary, subject, action_key, reason, severity, revision, state, response, resolved_by, created_at, updated_at) VALUES
  ('task-1', 'bm-2', 'acceptance', 'wf-1', 'ISSUE-1', 'shop', 'Review the plan', 'Plan ready', '{"kind":"document","id":"doc-2","revision":"1"}', 'document:plan.accept', 'below autonomy threshold', 'normal', 2, 'resolved', '{"decision":"accept"}', 'local:test', '2026-11-02T00:01:00Z', '2026-11-02T00:02:00Z');
INSERT INTO outbox (event_key, event_type, payload, tags, created_at, delivered_at) VALUES
  ('ev-1', 'ORC.ACCEPTANCE.ROUTED', '{"orcId":"orc-legacy0001","projectId":"shop","decision":"self_accept"}', '[]', '2026-11-02T00:00:03Z', '2026-11-02T00:00:04Z'),
  ('ev-2', 'TASK.GATE.RESOLVED', '{"taskId":"task-1","projectId":"shop"}', '[]', '2026-11-02T00:02:00Z', '2026-11-02T00:02:01Z');
