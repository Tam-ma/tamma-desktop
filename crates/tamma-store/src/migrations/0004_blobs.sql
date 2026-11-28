-- Index for the content-addressed blob store under <state root>/blobs/.
CREATE TABLE blobs (
    digest          TEXT    PRIMARY KEY CHECK (length(digest) = 64),
    size            INTEGER NOT NULL CHECK (size >= 0),
    retention_class TEXT    NOT NULL CHECK (retention_class IN ('required', 'expendable')),
    ref_count       INTEGER NOT NULL DEFAULT 0,
    created_at      TEXT    NOT NULL,
    -- Monotonic logical clock for LRU (wall clocks can tie or go backwards).
    last_access     INTEGER NOT NULL,
    evicted_at      TEXT
) WITHOUT ROWID;
CREATE INDEX blobs_lru ON blobs (retention_class, evicted_at, last_access);
