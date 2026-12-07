//! `saqr.sqlite`: invitations, the approval queue, the device registry, wrapped key material,
//! command receipts and the transactional outbox.
//!
//! Secrets never appear in plaintext rows: the host identity and per-device envelope secrets
//! are stored wrapped (XChaCha20-Poly1305) under a key derived (HKDF, `local-storage` purpose)
//! from the local root key file `saqr.key` (mode 0600), with the row identity as AAD.
//! Invitation tokens are stored only as SHA-256 hashes.

use std::path::Path;

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use rusqlite::{params, Connection};
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::error::{Result, SaqrError};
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
    pub(crate) fn load_or_create(dir: &Path) -> Result<RootKey> {
        let path = dir.join("saqr.key");
        if let Ok(bytes) = std::fs::read(&path) {
            let arr: [u8; 32] = bytes
                .try_into()
                .map_err(|_| SaqrError::internal("saqr.key has the wrong length"))?;
            return Ok(RootKey(Zeroizing::new(arr)));
        }
        let fresh = Zeroizing::new(random_bytes::<32>());
        let tmp = dir.join("saqr.key.tmp");
        std::fs::write(&tmp, fresh.as_slice())?;
        restrict_file(&tmp);
        std::fs::rename(&tmp, &path)?;
        Ok(RootKey(fresh))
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
                SaqrError::internal("wrapped secret failed authentication (wrong saqr.key?)")
            })
    }
}

#[cfg(unix)]
fn restrict_file(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn restrict_file(_path: &Path) {}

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
