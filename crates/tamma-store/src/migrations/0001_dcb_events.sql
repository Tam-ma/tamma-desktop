-- Immutable DCB event log and its tag index.
CREATE TABLE store_meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
) WITHOUT ROWID;

-- AUTOINCREMENT guarantees sequence numbers are never reused, so committed seqs stay
-- strictly increasing across restarts. Gaps are legal.
CREATE TABLE dcb_events (
    seq            INTEGER PRIMARY KEY AUTOINCREMENT CHECK (seq > 0),
    event_id       TEXT    NOT NULL UNIQUE,
    type           TEXT    NOT NULL,
    schema_version INTEGER NOT NULL CHECK (schema_version >= 1),
    recorded_at    TEXT    NOT NULL,
    correlation_id TEXT    NOT NULL,
    causation_id   TEXT,
    command_id     TEXT,
    principal_id   TEXT,
    payload        TEXT    NOT NULL CHECK (json_valid(payload))
);
CREATE INDEX dcb_events_type_seq ON dcb_events (type, seq);
CREATE INDEX dcb_events_correlation_seq ON dcb_events (correlation_id, seq);

CREATE TABLE dcb_event_tags (
    seq       INTEGER NOT NULL REFERENCES dcb_events (seq) ON DELETE RESTRICT,
    tag_key   TEXT    NOT NULL,
    tag_value TEXT    NOT NULL,
    PRIMARY KEY (seq, tag_key, tag_value)
) WITHOUT ROWID;
CREATE INDEX dcb_event_tags_lookup ON dcb_event_tags (tag_key, tag_value, seq);

-- History is append-only: reject any mutation of committed rows.
CREATE TRIGGER dcb_events_immutable_update BEFORE UPDATE ON dcb_events
BEGIN SELECT RAISE(ABORT, 'dcb_events is append-only'); END;
CREATE TRIGGER dcb_events_immutable_delete BEFORE DELETE ON dcb_events
BEGIN SELECT RAISE(ABORT, 'dcb_events is append-only'); END;
CREATE TRIGGER dcb_event_tags_immutable_update BEFORE UPDATE ON dcb_event_tags
BEGIN SELECT RAISE(ABORT, 'dcb_event_tags is append-only'); END;
CREATE TRIGGER dcb_event_tags_immutable_delete BEFORE DELETE ON dcb_event_tags
BEGIN SELECT RAISE(ABORT, 'dcb_event_tags is append-only'); END;
