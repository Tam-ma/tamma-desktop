//! `saqr.sqlite`: invitations, the approval queue, the device registry, wrapped key material,
//! command receipts and the transactional outbox.
//!
//! Secrets never appear in plaintext rows: the host identity and per-device envelope secrets
//! are stored wrapped (XChaCha20-Poly1305) under a key derived (HKDF, `local-storage` purpose)
//! from the local root key, which lives in the OS keychain (see [`crate::root_key`]), with the row
//! identity as AAD.
//! Invitation tokens are stored only as SHA-256 hashes.

use std::path::Path;

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use rusqlite::{params, Connection};
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::error::{Result, SaqrError};
use crate::root_key::RootKeyStore;
use crate::util::random_bytes;

const SCHEMA: &str = "
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;
CREATE TABLE IF NOT EXISTS meta (k TEXT PRIMARY KEY, v TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS host_identity (
    id              INTEGER PRIMARY KEY CHECK (id = 1),
    host_id         TEXT    NOT NULL,
    signing_public  TEXT    NOT NULL,
    noise_public    TEXT    NOT NULL,
    wrapped_secrets BLOB    NOT NULL,
    identity_epoch  INTEGER NOT NULL,
    created_at      INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS invitations (
    invitation_id TEXT    PRIMARY KEY,
    token_hash    TEXT    NOT NULL UNIQUE,
    created_at    INTEGER NOT NULL,
    expires_at    INTEGER NOT NULL,
    consumed_at   INTEGER,
    attempts      INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS pairing_requests (
    request_id     TEXT    PRIMARY KEY,
    invitation_id  TEXT    NOT NULL REFERENCES invitations (invitation_id),
    device_id      TEXT    NOT NULL,
    label          TEXT    NOT NULL,
    platform       TEXT    NOT NULL,
    jkt            TEXT    NOT NULL,
    signing_public TEXT    NOT NULL,
    noise_public   TEXT    NOT NULL,
    sas            TEXT    NOT NULL,
    status         TEXT    NOT NULL,
    created_at     INTEGER NOT NULL,
    expires_at     INTEGER NOT NULL,
    decided_at     INTEGER
);
CREATE INDEX IF NOT EXISTS pairing_requests_status ON pairing_requests (status, created_at);
CREATE TABLE IF NOT EXISTS devices (
    device_id       TEXT    PRIMARY KEY,
    label           TEXT    NOT NULL,
    platform        TEXT    NOT NULL,
    jkt             TEXT    NOT NULL,
    signing_public  TEXT    NOT NULL,
    noise_public    TEXT    NOT NULL,
    generation      INTEGER NOT NULL,
    status          TEXT    NOT NULL,
    approved_at     INTEGER NOT NULL,
    revoked_at      INTEGER,
    last_seen_at    INTEGER,
    envelope_epoch  INTEGER NOT NULL,
    push_enabled    INTEGER NOT NULL DEFAULT 1,
    repair_required INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS envelope_keys (
    device_id      TEXT    NOT NULL,
    epoch          INTEGER NOT NULL,
    wrapped_secret BLOB    NOT NULL,
    created_at     INTEGER NOT NULL,
    retire_after   INTEGER,
    PRIMARY KEY (device_id, epoch)
);
CREATE TABLE IF NOT EXISTS receipts (
    device_id  TEXT    NOT NULL,
    command_id TEXT    NOT NULL,
    generation INTEGER NOT NULL,
    receipt    TEXT    NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (device_id, command_id)
);
-- A command that has started and has no receipt yet. Written before the command runs and
-- removed with its receipt, so one left behind means the process died (or the executor
-- panicked) mid-run: it becomes an interrupted receipt and is never run again.
CREATE TABLE IF NOT EXISTS reservations (
    device_id      TEXT    NOT NULL,
    command_id     TEXT    NOT NULL,
    generation     INTEGER NOT NULL,
    request_digest TEXT    NOT NULL,
    receipt        TEXT    NOT NULL,
    created_at     INTEGER NOT NULL,
    PRIMARY KEY (device_id, command_id)
);
CREATE TABLE IF NOT EXISTS outbox (
    seq        INTEGER PRIMARY KEY AUTOINCREMENT,
    event_key  TEXT    NOT NULL UNIQUE,
    event_type TEXT    NOT NULL,
    payload    TEXT    NOT NULL,
    tags       TEXT    NOT NULL,
    delivered  INTEGER NOT NULL DEFAULT 0
);
";

pub(crate) fn open(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    conn.execute_batch(SCHEMA)?;
    ensure_column(
        &conn,
        "devices",
        "device_kind",
        "TEXT NOT NULL DEFAULT 'phone'",
    )?;
    ensure_column(&conn, "devices", "remote_host_id", "TEXT")?;
    ensure_column(&conn, "devices", "account_subject", "TEXT")?;
    ensure_column(&conn, "devices", "peer_route", "TEXT")?;
    ensure_column(&conn, "devices", "peer_relay_handle", "TEXT")?;
    ensure_column(&conn, "devices", "peer_relay_key", "BLOB")?;
    // Issue #288, two-way computer pairing. Each side pins the other computer's host keys and
    // keeps its own device Noise key for the pair (wrapped), so either side can open a Noise IK
    // session to the other after a restart. Null on rows paired one way, before this existed.
    ensure_column(&conn, "devices", "remote_signing_public", "TEXT")?;
    ensure_column(&conn, "devices", "remote_noise_public", "TEXT")?;
    ensure_column(&conn, "devices", "brain_device_id", "TEXT")?;
    ensure_column(&conn, "devices", "local_noise_key", "BLOB")?;
    ensure_column(
        &conn,
        "pairing_requests",
        "device_kind",
        "TEXT NOT NULL DEFAULT 'phone'",
    )?;
    ensure_column(&conn, "pairing_requests", "remote_host_id", "TEXT")?;
    ensure_column(&conn, "pairing_requests", "account_subject", "TEXT")?;
    // SHA-256 of method + canonical params; null on rows written before it existed.
    ensure_column(&conn, "receipts", "request_digest", "TEXT")?;
    Ok(conn)
}

fn ensure_column(conn: &Connection, table: &str, column: &str, spec: &str) -> Result<()> {
    let mut stmt = conn.prepare("SELECT name FROM pragma_table_info(?1)")?;
    let exists = stmt
        .query_map([table], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .iter()
        .any(|n| n == column);
    if !exists {
        conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {spec}"))?;
    }
    Ok(())
}

/// The local root key (never leaves this file).
pub(crate) struct RootKey(Zeroizing<[u8; 32]>);

impl std::fmt::Debug for RootKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RootKey(<redacted>)")
    }
}

impl RootKey {
    fn from_bytes(bytes: &[u8]) -> Result<RootKey> {
        let arr: [u8; 32] = bytes
            .try_into()
            .map_err(|_| SaqrError::internal("the Saqr root key has the wrong length"))?;
        Ok(RootKey(Zeroizing::new(arr)))
    }

    /// Loads the root key from `keys`, creating it on first use. A `saqr.key` file left in `dir`
    /// by an older build is moved into `keys` (saved, read back, then deleted). A store that
    /// can't be read fails the open; no key is created and the file, if any, stays put.
    ///
    /// "First use" means `saqr.sqlite` holds nothing wrapped yet. When the key is gone (a
    /// deleted keychain item, a restored or migrated Mac) but the database still holds a
    /// wrapped host identity or device secret, a new key could never unwrap them: the open
    /// fails with [`SaqrError::root_key_missing`] and the keychain stays empty.
    pub(crate) fn load(dir: &Path, keys: &dyn RootKeyStore) -> Result<RootKey> {
        let legacy = dir.join(LEGACY_KEY_FILE);
        let _ = std::fs::remove_file(dir.join("saqr.key.tmp"));
        if let Some(stored) = keys.load()? {
            let key = RootKey::from_bytes(&stored)?;
            // A file that outlived its move (deleting it failed last time) is a stale copy.
            if let Ok(bytes) = std::fs::read(&legacy).map(Zeroizing::new) {
                if bytes.as_slice() == key.0.as_slice() {
                    remove_legacy(&legacy);
                } else {
                    tracing::warn!(
                        "saqr: an old root key file differs from the keychain; left as is"
                    );
                }
            }
            return Ok(key);
        }
        let key = match std::fs::read(&legacy).map(Zeroizing::new) {
            Ok(bytes) => RootKey::from_bytes(&bytes)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if holds_wrapped_secrets(&dir.join(DB_FILE))? {
                    tracing::warn!(
                        "saqr: the root key is missing from the keychain but saqr.sqlite holds \
                         wrapped secrets; remote access stays off"
                    );
                    return Err(SaqrError::root_key_missing());
                }
                RootKey(Zeroizing::new(random_bytes::<32>()))
            }
            Err(e) => return Err(e.into()),
        };
        keys.save(key.0.as_slice())?;
        // The file goes only once the keychain is known to hold the same key.
        match keys.load()? {
            Some(saved) if saved.as_slice() == key.0.as_slice() => {}
            _ => {
                return Err(SaqrError::internal(
                    "the keychain did not keep the Saqr root key",
                ))
            }
        }
        if legacy.exists() {
            remove_legacy(&legacy);
        }
        Ok(key)
    }

    fn wrap_key(&self, context: &str) -> Zeroizing<[u8; 32]> {
        let hk = Hkdf::<Sha256>::new(Some(b"tamma-saqr/local-storage/v1"), self.0.as_slice());
        let mut okm = Zeroizing::new([0u8; 32]);
        hk.expand(
            format!("tamma-saqr/v1/local-storage\0{context}").as_bytes(),
            okm.as_mut_slice(),
        )
        .expect("invariant: 32 bytes is below HKDF-SHA256 output limit");
        okm
    }

    /// `nonce ‖ ciphertext`, AAD = `context`.
    pub(crate) fn wrap(&self, context: &str, plaintext: &[u8]) -> Result<Vec<u8>> {
        let k = self.wrap_key(context);
        let nonce = random_bytes::<24>();
        let ct = XChaCha20Poly1305::new(k.as_slice().into())
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: plaintext,
                    aad: context.as_bytes(),
                },
            )
            .expect("invariant: XChaCha20Poly1305 encryption of fixed-size keys is infallible");
        let mut out = nonce.to_vec();
        out.extend_from_slice(&ct);
        Ok(out)
    }

    pub(crate) fn unwrap(&self, context: &str, wrapped: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        if wrapped.len() < 24 + 16 {
            return Err(SaqrError::internal("wrapped secret is truncated"));
        }
        let k = self.wrap_key(context);
        XChaCha20Poly1305::new(k.as_slice().into())
            .decrypt(
                XNonce::from_slice(&wrapped[..24]),
                Payload {
                    msg: &wrapped[24..],
                    aad: context.as_bytes(),
                },
            )
            .map(Zeroizing::new)
            .map_err(|_| {
                SaqrError::internal("wrapped secret failed authentication (wrong root key?)")
            })
    }
}

/// The root key file older builds kept next to `saqr.sqlite`.
const LEGACY_KEY_FILE: &str = "saqr.key";

/// The Saqr database in the state directory.
pub(crate) const DB_FILE: &str = "saqr.sqlite";

/// Whether the database at `path` holds anything wrapped under a root key: the host identity,
/// a device envelope secret, a peer relay key or a peer device Noise key. Read-only: a missing file holds nothing and is
/// never created, and a schema from an older build (no `peer_relay_key` yet) is read as it is.
/// A database that can't be read is an error, never "nothing" (that would mint a useless key).
fn holds_wrapped_secrets(path: &Path) -> Result<bool> {
    if !path.exists() {
        return Ok(false);
    }
    let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    for (table, column) in [
        ("host_identity", "wrapped_secrets"),
        ("envelope_keys", "wrapped_secret"),
        ("devices", "peer_relay_key"),
        ("devices", "local_noise_key"),
    ] {
        let present: bool = db.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
            params![table, column],
            |r| r.get(0),
        )?;
        if present
            && db.query_row(
                &format!("SELECT EXISTS (SELECT 1 FROM {table} WHERE {column} IS NOT NULL)"),
                [],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn remove_legacy(path: &Path) {
    if std::fs::remove_file(path).is_err() {
        tracing::warn!("saqr: the old root key file could not be deleted; retrying next start");
    }
}

pub(crate) fn meta_get(conn: &Connection, k: &str) -> Result<Option<String>> {
    use rusqlite::OptionalExtension;
    Ok(conn
        .query_row("SELECT v FROM meta WHERE k = ?1", [k], |r| r.get(0))
        .optional()?)
}

pub(crate) fn meta_set(conn: &Connection, k: &str, v: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO meta (k, v) VALUES (?1, ?2) ON CONFLICT (k) DO UPDATE SET v = excluded.v",
        params![k, v],
    )?;
    Ok(())
}

/// Increments a numeric meta counter and returns the new value.
pub(crate) fn meta_bump(conn: &Connection, k: &str) -> Result<u64> {
    let next = meta_get(conn, k)?
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
        + 1;
    meta_set(conn, k, &next.to_string())?;
    Ok(next)
}

pub(crate) fn meta_u64(conn: &Connection, k: &str) -> Result<u64> {
    Ok(meta_get(conn, k)?.and_then(|v| v.parse().ok()).unwrap_or(0))
}

#[cfg(test)]
mod root_key_tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::root_key::MemoryRootKeyStore;

    fn load(dir: &Path, keys: &MemoryRootKeyStore) -> Result<RootKey> {
        RootKey::load(dir, keys)
    }

    #[test]
    fn a_new_root_key_goes_to_the_keychain_and_never_to_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let keys = MemoryRootKeyStore::default();
        let key = load(dir.path(), &keys).unwrap();
        assert_eq!(keys.load().unwrap().unwrap().as_slice(), key.0.as_slice());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        let again = load(dir.path(), &keys).unwrap();
        assert_eq!(again.0.as_slice(), key.0.as_slice());
    }

    #[test]
    fn an_old_key_file_moves_into_the_keychain_and_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let old = [7u8; 32];
        std::fs::write(dir.path().join(LEGACY_KEY_FILE), old).unwrap();
        std::fs::write(dir.path().join("saqr.key.tmp"), old).unwrap();
        let keys = MemoryRootKeyStore::default();
        let key = load(dir.path(), &keys).unwrap();
        assert_eq!(key.0.as_slice(), &old);
        assert_eq!(keys.load().unwrap().unwrap().as_slice(), &old);
        assert!(!dir.path().join(LEGACY_KEY_FILE).exists());
        assert!(!dir.path().join("saqr.key.tmp").exists());
    }

    #[test]
    fn a_locked_keychain_fails_the_open_and_keeps_the_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(LEGACY_KEY_FILE);
        std::fs::write(&file, [7u8; 32]).unwrap();
        let keys = MemoryRootKeyStore::default();
        keys.set_locked(true);
        assert!(load(dir.path(), &keys).is_err());
        assert!(
            file.exists(),
            "the only copy of the key stays until the keychain has it"
        );
        keys.set_locked(false);
        load(dir.path(), &keys).unwrap();
        assert!(!file.exists());
    }

    #[test]
    fn a_locked_keychain_never_mints_a_replacement_key() {
        let dir = tempfile::tempdir().unwrap();
        let keys = MemoryRootKeyStore::default();
        let key = load(dir.path(), &keys).unwrap();
        keys.set_locked(true);
        assert!(load(dir.path(), &keys).is_err());
        keys.set_locked(false);
        assert_eq!(
            load(dir.path(), &keys).unwrap().0.as_slice(),
            key.0.as_slice()
        );
    }

    /// A `saqr.sqlite` as a paired host leaves it: one wrapped row in `table`.
    fn database_with_wrapped_row(dir: &Path, table: &str) {
        let conn = open(&dir.join(DB_FILE)).unwrap();
        let sql = match table {
            "host_identity" => {
                "INSERT INTO host_identity VALUES (1, 'host-1', 'sig', 'noise', x'00', 1, 0)"
            }
            "envelope_keys" => "INSERT INTO envelope_keys VALUES ('dev-1', 1, x'00', 0, NULL)",
            "local_noise_key" => {
                "INSERT INTO devices (device_id, label, platform, jkt, signing_public, \
                 noise_public, generation, status, approved_at, envelope_epoch, local_noise_key) \
                 VALUES ('dev-1', 'Studio', 'macos', 'j', 's', 'n', 1, 'active', 0, 1, x'00')"
            }
            _ => {
                "INSERT INTO devices (device_id, label, platform, jkt, signing_public, \
                 noise_public, generation, status, approved_at, envelope_epoch, peer_relay_key) \
                 VALUES ('dev-1', 'Studio', 'macos', 'j', 's', 'n', 1, 'active', 0, 1, x'00')"
            }
        };
        conn.execute(sql, []).unwrap();
    }

    #[test]
    fn a_missing_key_with_wrapped_rows_left_is_refused_and_nothing_is_minted() {
        for table in [
            "host_identity",
            "envelope_keys",
            "devices",
            "local_noise_key",
        ] {
            let dir = tempfile::tempdir().unwrap();
            database_with_wrapped_row(dir.path(), table);
            let before = std::fs::read(dir.path().join(DB_FILE)).unwrap();
            let keys = MemoryRootKeyStore::default();
            let err = load(dir.path(), &keys).unwrap_err();
            assert_eq!(err.code, crate::codes::ROOT_KEY_MISSING, "{table}");
            assert!(keys.load().unwrap().is_none(), "{table}: no key minted");
            // Refused again on the next start, still without minting.
            assert!(load(dir.path(), &keys).is_err());
            assert!(keys.load().unwrap().is_none());
            assert!(
                std::fs::read(dir.path().join(DB_FILE)).unwrap() == before,
                "{table}: the refused open changed the database"
            );
        }
    }

    #[test]
    fn a_missing_key_with_no_wrapped_rows_mints_one() {
        // No database at all: minted, and no database is created by the load.
        let dir = tempfile::tempdir().unwrap();
        let keys = MemoryRootKeyStore::default();
        let key = load(dir.path(), &keys).unwrap();
        assert_eq!(keys.load().unwrap().unwrap().as_slice(), key.0.as_slice());
        assert!(!dir.path().join(DB_FILE).exists());

        // A database with tables but no wrapped rows.
        let dir = tempfile::tempdir().unwrap();
        drop(open(&dir.path().join(DB_FILE)).unwrap());
        let keys = MemoryRootKeyStore::default();
        load(dir.path(), &keys).unwrap();
        assert!(keys.load().unwrap().is_some());
    }

    #[test]
    fn a_schema_from_before_peer_relay_keys_is_read_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let conn = Connection::open(dir.path().join(DB_FILE)).unwrap();
        conn.execute_batch(
            "CREATE TABLE host_identity (id INTEGER PRIMARY KEY, wrapped_secrets BLOB NOT NULL);
             CREATE TABLE envelope_keys (device_id TEXT, wrapped_secret BLOB NOT NULL);
             CREATE TABLE devices (device_id TEXT PRIMARY KEY);
             INSERT INTO devices VALUES ('dev-1');",
        )
        .unwrap();
        drop(conn);
        let keys = MemoryRootKeyStore::default();
        load(dir.path(), &keys).unwrap();
        conn_insert_identity(dir.path());
        let keys = MemoryRootKeyStore::default();
        assert_eq!(
            load(dir.path(), &keys).unwrap_err().code,
            crate::codes::ROOT_KEY_MISSING
        );
    }

    fn conn_insert_identity(dir: &Path) {
        Connection::open(dir.join(DB_FILE))
            .unwrap()
            .execute("INSERT INTO host_identity VALUES (1, x'00')", [])
            .unwrap();
    }

    #[test]
    fn an_old_key_file_still_moves_in_when_wrapped_rows_exist() {
        let dir = tempfile::tempdir().unwrap();
        database_with_wrapped_row(dir.path(), "host_identity");
        let old = [7u8; 32];
        std::fs::write(dir.path().join(LEGACY_KEY_FILE), old).unwrap();
        let keys = MemoryRootKeyStore::default();
        let key = load(dir.path(), &keys).unwrap();
        assert_eq!(key.0.as_slice(), &old);
        assert_eq!(keys.load().unwrap().unwrap().as_slice(), &old);
        assert!(!dir.path().join(LEGACY_KEY_FILE).exists());
    }

    #[test]
    fn a_stale_copy_of_a_moved_key_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let keys = MemoryRootKeyStore::default();
        let key = load(dir.path(), &keys).unwrap();
        let file = dir.path().join(LEGACY_KEY_FILE);
        std::fs::write(&file, key.0.as_slice()).unwrap();
        load(dir.path(), &keys).unwrap();
        assert!(!file.exists());
    }
}
