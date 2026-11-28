-- Materialized CQRS read models. Every row records the exact seq folded into it. Rows are
-- rebuildable from dcb_events; `state` is the RFC 7396 merge of the aggregate's payloads.
CREATE TABLE projection_cursors (
    name            TEXT    PRIMARY KEY,
    reducer_version INTEGER NOT NULL,
    last_seq        INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE projects (
    project_id  TEXT    PRIMARY KEY,
    status      TEXT    NOT NULL,
    state       TEXT    NOT NULL CHECK (json_valid(state)),
    created_seq INTEGER NOT NULL,
    last_seq    INTEGER NOT NULL,
    updated_at  TEXT    NOT NULL,
    repo_id     TEXT GENERATED ALWAYS AS (json_extract(state, '$.repo_id')) VIRTUAL
);
CREATE INDEX projects_repo ON projects (repo_id);

CREATE TABLE workflows (
    workflow_id TEXT    PRIMARY KEY,
    status      TEXT    NOT NULL,
    state       TEXT    NOT NULL CHECK (json_valid(state)),
    created_seq INTEGER NOT NULL,
    last_seq    INTEGER NOT NULL,
    updated_at  TEXT    NOT NULL,
    project_id  TEXT GENERATED ALWAYS AS (json_extract(state, '$.project_id')) VIRTUAL,
    issue_id    TEXT GENERATED ALWAYS AS (json_extract(state, '$.issue_id')) VIRTUAL
);
CREATE INDEX workflows_status ON workflows (status, last_seq);
CREATE INDEX workflows_issue ON workflows (issue_id);
CREATE INDEX workflows_project ON workflows (project_id);

CREATE TABLE documents (
    document_id TEXT    PRIMARY KEY,
    status      TEXT    NOT NULL,
    state       TEXT    NOT NULL CHECK (json_valid(state)),
    created_seq INTEGER NOT NULL,
    last_seq    INTEGER NOT NULL,
    updated_at  TEXT    NOT NULL,
    workflow_id TEXT GENERATED ALWAYS AS (json_extract(state, '$.workflow_id')) VIRTUAL,
    issue_id    TEXT GENERATED ALWAYS AS (json_extract(state, '$.issue_id')) VIRTUAL,
    doc_type    TEXT GENERATED ALWAYS AS (json_extract(state, '$.type')) VIRTUAL,
    lineage_id  TEXT GENERATED ALWAYS AS (json_extract(state, '$.lineage_id')) VIRTUAL,
    revision    INTEGER GENERATED ALWAYS AS (json_extract(state, '$.revision')) VIRTUAL
);
CREATE INDEX documents_issue_type ON documents (issue_id, doc_type, status, last_seq);
CREATE INDEX documents_workflow_lineage ON documents (workflow_id, lineage_id, revision);

CREATE TABLE tasks_inbox (
    task_id     TEXT    PRIMARY KEY,
    status      TEXT    NOT NULL,
    state       TEXT    NOT NULL CHECK (json_valid(state)),
    created_seq INTEGER NOT NULL,
    last_seq    INTEGER NOT NULL,
    updated_at  TEXT    NOT NULL,
    workflow_id TEXT GENERATED ALWAYS AS (json_extract(state, '$.workflow_id')) VIRTUAL,
    project_id  TEXT GENERATED ALWAYS AS (json_extract(state, '$.project_id')) VIRTUAL
);
CREATE INDEX tasks_inbox_status ON tasks_inbox (status, last_seq);
CREATE INDEX tasks_inbox_workflow ON tasks_inbox (workflow_id);

CREATE TABLE provider_instances (
    provider_instance_id TEXT    PRIMARY KEY,
    status               TEXT    NOT NULL,
    state                TEXT    NOT NULL CHECK (json_valid(state)),
    created_seq          INTEGER NOT NULL,
    last_seq             INTEGER NOT NULL,
    updated_at           TEXT    NOT NULL,
    driver               TEXT GENERATED ALWAYS AS (json_extract(state, '$.driver')) VIRTUAL
);
CREATE INDEX provider_instances_driver ON provider_instances (driver);

CREATE TABLE usage_windows (
    window_id            TEXT    PRIMARY KEY,
    status               TEXT    NOT NULL,
    state                TEXT    NOT NULL CHECK (json_valid(state)),
    created_seq          INTEGER NOT NULL,
    last_seq             INTEGER NOT NULL,
    updated_at           TEXT    NOT NULL,
    provider_instance_id TEXT GENERATED ALWAYS AS (json_extract(state, '$.provider_instance_id')) VIRTUAL
);
CREATE INDEX usage_windows_provider ON usage_windows (provider_instance_id);

CREATE TABLE approvals (
    approval_id TEXT    PRIMARY KEY,
    status      TEXT    NOT NULL,
    state       TEXT    NOT NULL CHECK (json_valid(state)),
    created_seq INTEGER NOT NULL,
    last_seq    INTEGER NOT NULL,
    updated_at  TEXT    NOT NULL,
    workflow_id TEXT GENERATED ALWAYS AS (json_extract(state, '$.workflow_id')) VIRTUAL
);
CREATE INDEX approvals_status ON approvals (status, last_seq);
CREATE INDEX approvals_workflow ON approvals (workflow_id);

CREATE TABLE paired_devices (
    device_id   TEXT    PRIMARY KEY,
    status      TEXT    NOT NULL,
    state       TEXT    NOT NULL CHECK (json_valid(state)),
    created_seq INTEGER NOT NULL,
    last_seq    INTEGER NOT NULL,
    updated_at  TEXT    NOT NULL
);
