-- Crypto-shredding. The event log stays append-only (0001 and 0005 are untouched): instead of
-- deleting history, an event that belongs to a project or a person is sealed with that scope's
-- data key, and erasing the scope deletes the key. These tables are deliberately mutable.
--
-- shred_keys: one 256-bit data key per scope (`project:<id>`, `user:<principal>`). `key_id`
-- is named in every envelope sealed under the key, so a scope erased and later used again gets
-- a new key that never opens the old envelopes.
CREATE TABLE shred_keys (
    scope      TEXT PRIMARY KEY,
    scope_hash TEXT NOT NULL UNIQUE CHECK (length(scope_hash) = 64),
    key_id     TEXT NOT NULL UNIQUE,
    key_bytes  BLOB NOT NULL CHECK (length(key_bytes) = 32),
    created_at TEXT NOT NULL
) WITHOUT ROWID;

-- Scopes that were erased (hash only). Rows written before sealing existed stay plaintext in
-- the log; reads return them as erased tombstones once their scope is listed here.
CREATE TABLE shredded_scopes (
    scope_hash  TEXT PRIMARY KEY CHECK (length(scope_hash) = 64),
    shredded_at TEXT NOT NULL
) WITHOUT ROWID;

-- Which scopes referenced each blob, and how many of the blob's `ref_count` references are
-- theirs. References from unscoped events are owned by the all-zero hash, which no erase
-- removes; references from before this migration have no row at all. An erase removes a blob
-- only when no other owner exists and no reference is left that the scope doesn't own;
-- otherwise it takes its own references off the blob's count.
CREATE TABLE blob_scopes (
    digest     TEXT    NOT NULL CHECK (length(digest) = 64),
    scope_hash TEXT    NOT NULL CHECK (length(scope_hash) = 64),
    ref_count  INTEGER NOT NULL CHECK (ref_count >= 0),
    PRIMARY KEY (digest, scope_hash)
) WITHOUT ROWID;
CREATE INDEX blob_scopes_scope ON blob_scopes (scope_hash, digest);
