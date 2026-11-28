-- Durable idempotency receipts. Same (principal, command_id) + digest replays the stored
-- response; a different digest is an ID-reuse conflict.
CREATE TABLE command_receipts (
    principal_id   TEXT    NOT NULL,
    command_id     TEXT    NOT NULL,
    request_digest TEXT    NOT NULL,
    outcome        TEXT    NOT NULL CHECK (outcome IN ('committed', 'conflict')),
    first_seq      INTEGER,
    last_seq       INTEGER,
    response       TEXT    NOT NULL CHECK (json_valid(response)),
    completed_at   TEXT    NOT NULL,
    PRIMARY KEY (principal_id, command_id)
) WITHOUT ROWID;
