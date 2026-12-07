//! Crypto-shredding for the append-only event log.
//!
//! The event log can never be updated or deleted (0001/0005 triggers), so erasing a project or a
//! person cannot delete their rows. Instead every event that belongs to a **scope** is sealed:
//!
//! * `project:<id>`: the event carries a `projectId` / `project` / `project_id` tag, or a
//!   `project_id` / `projectId` string in its payload;
//! * `user:<principal>`: otherwise, the event was appended by a command from that principal;
//! * no scope: daemon-internal events (no project, no principal) and the store's own `STORE.*`
//!   events stay plaintext.
//!
//! A sealed payload is a JSON envelope `{"__tamma_sealed": {v, alg, scope, kid, nonce, ct}}`
//! (still `json_valid`, so the log's payload CHECK holds): XChaCha20-Poly1305 under the scope's 256-bit
//! data key, a fresh random 192-bit nonce, and associated data binding the event id, type,
//! schema version, scope hash and key id, so an envelope can't be moved to another event.
//!
//! Reads open envelopes transparently. Once a scope is shredded its key row is gone, so its
//! envelopes (and plaintext rows written before sealing existed) read back as the tombstone
//! `{"__tamma_erased": true, "scope": "<scope hash>"}`, which reducers skip.
//!
//! Keys live in `shred_keys` (mutable, erasable). In memory they sit in [`Keyring`] as
//! [`Zeroizing`] buffers, wiped when evicted and dropped. Only the writer fills the shared cache
//! on append; a reader may add a key it loaded only if no shred ran since it started (the
//! keyring's epoch), so an erased key is never put back after its eviction.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tamma_core::{EventFilter, EventType, NewEvent, Seq, Tag};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::error::{Result, StoreError};
use crate::{append, projection, query};

/// Payload field of a sealed envelope.
pub const SEALED_FIELD: &str = "__tamma_sealed";
/// Payload field of an erased tombstone.
pub const ERASED_FIELD: &str = "__tamma_erased";
/// The non-content audit event a shred appends.
pub const SHREDDED_EVENT: &str = "STORE.SCOPE.SHREDDED";
/// Tag keys naming an event's project, in priority order.
pub const PROJECT_TAG_KEYS: &[&str] = &["projectId", "project", "project_id"];
/// Payload fields naming an event's project, in priority order.
pub const PROJECT_PAYLOAD_KEYS: &[&str] = &["project_id", "projectId"];

const ALG: &str = "xchacha20poly1305";
const ENVELOPE_VERSION: u64 = 1;
const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 24;
const MAX_SCOPE_ID_LEN: usize = 256;
const REBUILD_BATCH: usize = 512;

/// What a data key protects: one project's events, or one person's.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum ShredScope {
    Project(String),
    User(String),
}

fn valid_scope_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_SCOPE_ID_LEN && !id.chars().any(char::is_control)
}

impl ShredScope {
    pub fn project(id: &str) -> Result<Self> {
        if !valid_scope_id(id) {
            return Err(StoreError::Invalid(format!(
                "a project id is 1-{MAX_SCOPE_ID_LEN} bytes without control characters"
            )));
        }
        Ok(ShredScope::Project(id.to_owned()))
    }

    pub fn user(principal: &str) -> Result<Self> {
        if !valid_scope_id(principal) {
            return Err(StoreError::Invalid(format!(
                "a principal is 1-{MAX_SCOPE_ID_LEN} bytes without control characters"
            )));
        }
        Ok(ShredScope::User(principal.to_owned()))
    }

    pub fn kind(&self) -> &'static str {
        match self {
            ShredScope::Project(_) => "project",
            ShredScope::User(_) => "user",
        }
    }

    pub fn id(&self) -> &str {
        match self {
            ShredScope::Project(id) | ShredScope::User(id) => id,
        }
    }

    /// `project:<id>` or `user:<principal>`.
    pub fn key(&self) -> String {
        format!("{}:{}", self.kind(), self.id())
    }

    /// Stable, non-identifying name of the scope, used in envelopes, tombstones and audit
    /// events.
    pub fn hash(&self) -> String {
        let mut h = Sha256::new();
        h.update(b"tamma-shred-scope/v1\0");
        h.update(self.key().as_bytes());
        hex::encode(h.finalize())
    }
}

/// The scope an event belongs to (see the module docs). Deterministic, so the append and read
/// paths agree.
pub fn derive_scope(
    event_type: &EventType,
    tags: &[Tag],
    payload: &Value,
    principal: Option<&str>,
) -> Option<ShredScope> {
    if event_type.aggregate() == "STORE" {
        return None;
    }
    for key in PROJECT_TAG_KEYS {
        if let Some(tag) = tags
            .iter()
            .find(|t| t.key == *key && valid_scope_id(&t.value))
        {
            return Some(ShredScope::Project(tag.value.clone()));
        }
    }
    if let Some(obj) = payload.as_object() {
        for key in PROJECT_PAYLOAD_KEYS {
            if let Some(Value::String(id)) = obj.get(*key) {
                if valid_scope_id(id) {
                    return Some(ShredScope::Project(id.clone()));
                }
            }
        }
    }
    principal
        .filter(|p| valid_scope_id(p))
        .map(|p| ShredScope::User(p.to_owned()))
}

/// Refuses payloads that would pass for an envelope or a tombstone.
pub fn check_reserved(payload: &Value) -> Result<()> {
    if let Some(obj) = payload.as_object() {
        for field in [SEALED_FIELD, ERASED_FIELD] {
            if obj.contains_key(field) {
                return Err(StoreError::Invalid(format!(
                    "payload field `{field}` is reserved"
                )));
            }
        }
    }
    Ok(())
}

/// Whether a payload read back is an erased tombstone.
pub fn is_erased(payload: &Value) -> bool {
    payload.get(ERASED_FIELD).and_then(Value::as_bool) == Some(true)
}

fn tombstone(scope_hash: &str) -> Value {
    json!({ ERASED_FIELD: true, "scope": scope_hash })
}

/// One scope's data key. The bytes are wiped when the last holder drops it.
pub(crate) struct ScopeKey {
    key_id: String,
    bytes: Zeroizing<[u8; KEY_LEN]>,
}

impl fmt::Debug for ScopeKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScopeKey")
            .field("key_id", &self.key_id)
            .finish_non_exhaustive()
    }
}

impl ScopeKey {
    fn cipher(&self) -> XChaCha20Poly1305 {
        XChaCha20Poly1305::new((&*self.bytes).into())
    }
}

#[derive(Default)]
struct KeyringState {
    cache: HashMap<String, Arc<ScopeKey>>,
    shredded: HashSet<String>,
    /// Bumped by every shred, so a read that began before it never re-caches an erased key.
    epoch: u64,
}

/// In-memory data keys by scope hash, and the hashes of shredded scopes.
#[derive(Default)]
pub(crate) struct Keyring {
    state: Mutex<KeyringState>,
}

impl fmt::Debug for Keyring {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = self.lock();
        f.debug_struct("Keyring")
            .field("cached", &s.cache.len())
            .field("shredded", &s.shredded.len())
            .field("epoch", &s.epoch)
            .finish()
    }
}

impl Keyring {
    fn lock(&self) -> MutexGuard<'_, KeyringState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Loads the shredded scope list (startup).
    pub(crate) fn load(conn: &Connection) -> Result<Keyring> {
        let mut stmt = conn.prepare("SELECT scope_hash FROM shredded_scopes")?;
        let shredded = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<HashSet<_>, _>>()?;
        Ok(Keyring {
            state: Mutex::new(KeyringState {
                shredded,
                ..Default::default()
            }),
        })
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.lock().epoch
    }

    fn cached(&self, scope_hash: &str) -> Option<Arc<ScopeKey>> {
        self.lock().cache.get(scope_hash).cloned()
    }

    fn any_shredded(&self) -> bool {
        !self.lock().shredded.is_empty()
    }

    fn is_shredded(&self, scope_hash: &str) -> bool {
        self.lock().shredded.contains(scope_hash)
    }

    /// Writer only: keys committed by an append.
    fn publish(&self, keys: HashMap<String, Arc<ScopeKey>>) {
        self.lock().cache.extend(keys);
    }

    /// Reader: caches a key it loaded unless a shred ran since `epoch`.
    fn publish_if(&self, epoch: u64, scope_hash: &str, key: &Arc<ScopeKey>) {
        let mut s = self.lock();
        if s.epoch == epoch {
            s.cache.insert(scope_hash.to_owned(), key.clone());
        }
    }

    /// Writer only: drops a scope's key from memory (wiped once no read holds it).
    fn forget(&self, scope_hash: &str) {
        let mut s = self.lock();
        s.epoch = s.epoch.wrapping_add(1);
        s.cache.remove(scope_hash);
    }

    /// Writer only, after the shred committed.
    pub(crate) fn mark_shredded(&self, scope_hash: &str) {
        let mut s = self.lock();
        s.epoch = s.epoch.wrapping_add(1);
        s.cache.remove(scope_hash);
        s.shredded.insert(scope_hash.to_owned());
    }
}

fn load_key(conn: &Connection, scope_hash: &str) -> Result<Option<Arc<ScopeKey>>> {
    let row = conn
        .prepare_cached("SELECT key_id, key_bytes FROM shred_keys WHERE scope_hash = ?1")?
        .query_row([scope_hash], |r| {
            Ok((
                r.get::<_, String>(0)?,
                Zeroizing::new(r.get::<_, Vec<u8>>(1)?),
            ))
        })
        .optional()?;
    let Some((key_id, raw)) = row else {
        return Ok(None);
    };
    if raw.len() != KEY_LEN {
        return Err(StoreError::Corrupt(format!(
            "data key {key_id} has the wrong length"
        )));
    }
    let mut bytes = Zeroizing::new([0u8; KEY_LEN]);
    bytes.copy_from_slice(&raw);
    Ok(Some(Arc::new(ScopeKey { key_id, bytes })))
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut out = [0u8; N];
    getrandom::getrandom(&mut out)
        .map_err(|e| StoreError::Corrupt(format!("no system randomness: {e}")))?;
    Ok(out)
}

fn aad(
    event_id: Uuid,
    event_type: &EventType,
    schema_version: u32,
    scope_hash: &str,
    key_id: &str,
) -> Vec<u8> {
    format!("tamma-sealed/v1\n{event_id}\n{event_type}\n{schema_version}\n{scope_hash}\n{key_id}")
        .into_bytes()
}

/// Seals payloads during one append transaction. Keys it creates or loads reach the shared
/// cache only through [`Sealer::publish`], after the transaction commits.
pub(crate) struct Sealer<'k> {
    keys: &'k Keyring,
    fresh: HashMap<String, Arc<ScopeKey>>,
}

impl<'k> Sealer<'k> {
    pub(crate) fn new(keys: &'k Keyring) -> Self {
        Sealer {
            keys,
            fresh: HashMap::new(),
        }
    }

    fn key_for(
        &mut self,
        conn: &Connection,
        scope: &ShredScope,
        hash: &str,
    ) -> Result<Arc<ScopeKey>> {
        if let Some(key) = self.fresh.get(hash) {
            return Ok(key.clone());
        }
        let key = match self.keys.cached(hash) {
            Some(key) => key,
            None => match load_key(conn, hash)? {
                Some(key) => key,
                None => create_key(conn, scope, hash)?,
            },
        };
        self.fresh.insert(hash.to_owned(), key.clone());
        Ok(key)
    }

    /// The text the log stores as the event's payload, and the scope hash when it was sealed.
    pub(crate) fn seal(
        &mut self,
        conn: &Connection,
        event_id: Uuid,
        event: &NewEvent,
        payload: &Value,
        principal: Option<&str>,
    ) -> Result<(String, Option<String>)> {
        let Some(scope) = derive_scope(&event.event_type, &event.tags, payload, principal) else {
            return Ok((serde_json::to_string(payload)?, None));
        };
        let plain = Zeroizing::new(serde_json::to_vec(payload)?);
        let hash = scope.hash();
        let key = self.key_for(conn, &scope, &hash)?;
        let nonce = random::<NONCE_LEN>()?;
        let ad = aad(
            event_id,
            &event.event_type,
            event.schema_version,
            &hash,
            &key.key_id,
        );
        let ct = key
            .cipher()
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: &plain,
                    aad: &ad,
                },
            )
            .map_err(|_| StoreError::Corrupt("event payload could not be sealed".into()))?;
        let envelope = json!({
            SEALED_FIELD: {
                "v": ENVELOPE_VERSION,
                "alg": ALG,
                "scope": hash,
                "kid": key.key_id,
                "nonce": B64.encode(nonce),
                "ct": B64.encode(ct),
            }
        });
        Ok((serde_json::to_string(&envelope)?, Some(hash)))
    }

    pub(crate) fn publish(self) {
        self.keys.publish(self.fresh);
    }
}

fn create_key(conn: &Connection, scope: &ShredScope, hash: &str) -> Result<Arc<ScopeKey>> {
    let bytes = Zeroizing::new(random::<KEY_LEN>()?);
    let key_id = Uuid::new_v4().to_string();
    conn.prepare_cached(
        "INSERT INTO shred_keys (scope, scope_hash, key_id, key_bytes, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?
    .execute(params![
        scope.key(),
        hash,
        key_id,
        &bytes[..],
        tamma_core::now_rfc3339()
    ])?;
    Ok(Arc::new(ScopeKey { key_id, bytes }))
}

#[derive(Deserialize)]
struct Envelope {
    v: u64,
    alg: String,
    scope: String,
    kid: String,
    nonce: String,
    ct: String,
}

/// The envelope inside a stored payload, when it is one.
fn envelope(payload: &Value) -> Option<&Value> {
    let obj = payload.as_object()?;
    if obj.len() == 1 {
        obj.get(SEALED_FIELD)
    } else {
        None
    }
}

/// The identity an envelope is bound to.
pub(crate) struct EventIdentity<'a> {
    pub event_id: Uuid,
    pub event_type: &'a EventType,
    pub schema_version: u32,
    pub tags: &'a [Tag],
    pub principal: Option<&'a str>,
}

/// Opens stored payloads for one read. Remembers the keys it looked up for that read only.
pub(crate) struct Opener<'k> {
    keys: &'k Keyring,
    epoch: u64,
    memo: HashMap<String, Option<Arc<ScopeKey>>>,
    /// A scope being shredded in the current transaction: treated as already erased.
    erasing: Option<String>,
}

impl<'k> Opener<'k> {
    pub(crate) fn new(keys: &'k Keyring) -> Self {
        Opener {
            epoch: keys.epoch(),
            keys,
            memo: HashMap::new(),
            erasing: None,
        }
    }

    fn erasing(keys: &'k Keyring, scope_hash: &str) -> Self {
        Opener {
            erasing: Some(scope_hash.to_owned()),
            ..Opener::new(keys)
        }
    }

    fn is_erasing(&self, scope_hash: &str) -> bool {
        self.erasing.as_deref() == Some(scope_hash)
    }

    fn key(&mut self, conn: &Connection, scope_hash: &str) -> Result<Option<Arc<ScopeKey>>> {
        if self.is_erasing(scope_hash) {
            return Ok(None);
        }
        if let Some(found) = self.memo.get(scope_hash) {
            return Ok(found.clone());
        }
        let found = match self.keys.cached(scope_hash) {
            Some(key) => Some(key),
            None => {
                let loaded = load_key(conn, scope_hash)?;
                if let (Some(key), None) = (&loaded, &self.erasing) {
                    self.keys.publish_if(self.epoch, scope_hash, key);
                }
                loaded
            }
        };
        self.memo.insert(scope_hash.to_owned(), found.clone());
        Ok(found)
    }

    /// The payload a reader sees: plaintext, an opened envelope, or an erased tombstone.
    pub(crate) fn open(
        &mut self,
        conn: &Connection,
        id: &EventIdentity<'_>,
        stored: Value,
    ) -> Result<Value> {
        let Some(raw) = envelope(&stored) else {
            // Plaintext: either unscoped, or written before sealing existed. Only a row of an
            // erased scope is masked, so skip deriving while nothing was ever erased.
            if self.erasing.is_none() && !self.keys.any_shredded() {
                return Ok(stored);
            }
            if let Some(scope) = derive_scope(id.event_type, id.tags, &stored, id.principal) {
                let hash = scope.hash();
                if self.is_erasing(&hash) || self.keys.is_shredded(&hash) {
                    return Ok(tombstone(&hash));
                }
            }
            return Ok(stored);
        };
        let corrupt = |why: &str| {
            StoreError::Corrupt(format!("sealed payload of event {}: {why}", id.event_id))
        };
        let env: Envelope =
            serde_json::from_value(raw.clone()).map_err(|_| corrupt("malformed envelope"))?;
        if env.v != ENVELOPE_VERSION || env.alg != ALG {
            return Err(corrupt("unsupported envelope"));
        }
        let Some(key) = self.key(conn, &env.scope)? else {
            return Ok(tombstone(&env.scope));
        };
        if key.key_id != env.kid {
            // The scope was erased and later used again: this envelope's key is gone.
            return Ok(tombstone(&env.scope));
        }
        let nonce = B64.decode(&env.nonce).map_err(|_| corrupt("bad nonce"))?;
        if nonce.len() != NONCE_LEN {
            return Err(corrupt("bad nonce"));
        }
        let ct = B64.decode(&env.ct).map_err(|_| corrupt("bad ciphertext"))?;
        let ad = aad(
            id.event_id,
            id.event_type,
            id.schema_version,
            &env.scope,
            &env.kid,
        );
        let plain = Zeroizing::new(
            key.cipher()
                .decrypt(XNonce::from_slice(&nonce), Payload { msg: &ct, aad: &ad })
                .map_err(|_| corrupt("authentication failed"))?,
        );
        Ok(serde_json::from_slice(&plain)?)
    }
}

/// What a shred erased. Counts and the scope hash only: never erased content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShredReport {
    pub scope_kind: String,
    pub scope_hash: String,
    /// A data key existed and was deleted.
    pub key_destroyed: bool,
    /// Sealed events that are now unrecoverable.
    pub events_erased: u64,
    /// Plaintext events written before sealing existed, now hidden behind tombstones.
    pub legacy_events_masked: u64,
    pub receipts_deleted: u64,
    pub blobs_deleted: u64,
    /// Projection rows that no longer exist after the rebuild without the scope.
    pub projection_rows_removed: u64,
    /// Seq of the `STORE.SCOPE.SHREDDED` audit event.
    pub audit_seq: Seq,
    /// The WAL was truncated and the database vacuumed with no reader in the way, so no
    /// freed page still holds erased bytes.
    pub compacted: bool,
}

fn projection_rows(conn: &Connection) -> Result<u64> {
    let mut total = 0u64;
    for spec in projection::PROJECTIONS {
        let n: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM {}", spec.table), [], |r| {
            r.get(0)
        })?;
        total += u64::try_from(n).unwrap_or(0);
    }
    Ok(total)
}

/// Erases `scope` inside one transaction: deletes its key, its receipts, the blobs only it
/// referenced and every projection row derived from it (by rebuilding the projections from the
/// log without it), then appends the `STORE.SCOPE.SHREDDED` audit event. Returns the report and
/// the blob files to unlink once committed.
pub(crate) fn commit(
    conn: &mut Connection,
    keys: &Keyring,
    scope: &ShredScope,
) -> Result<(ShredReport, Vec<String>)> {
    let hash = scope.hash();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let (sealed, legacy) = query::events_in_scope(&tx, &hash)?;
    let key_destroyed = tx.execute("DELETE FROM shred_keys WHERE scope_hash = ?1", [&hash])? > 0;
    keys.forget(&hash);
    tx.execute(
        "INSERT INTO shredded_scopes (scope_hash, shredded_at) VALUES (?1, ?2)
         ON CONFLICT (scope_hash) DO UPDATE SET shredded_at = excluded.shredded_at",
        params![hash, tamma_core::now_rfc3339()],
    )?;

    // Receipts hold only ids, but they still say which commands touched the scope.
    let receipts: Vec<(String, String, Option<i64>, Option<i64>)> = tx
        .prepare("SELECT principal_id, command_id, first_seq, last_seq FROM command_receipts")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    let mut receipts_deleted = 0u64;
    for (principal, command_id, first, last) in receipts {
        let by_person = matches!(scope, ShredScope::User(p) if *p == principal);
        let touched = match (first, last) {
            (Some(first), Some(last)) if first <= last => {
                sealed.range(first..=last).next().is_some()
                    || legacy.range(first..=last).next().is_some()
            }
            _ => false,
        };
        if by_person || touched {
            receipts_deleted += tx.execute(
                "DELETE FROM command_receipts WHERE principal_id = ?1 AND command_id = ?2",
                params![principal, command_id],
            )? as u64;
        }
    }

    // Blobs only this scope referenced; content shared with another scope stays theirs.
    let victims: Vec<String> = tx
        .prepare(
            "SELECT digest FROM blob_scopes WHERE scope_hash = ?1
             AND digest NOT IN (SELECT digest FROM blob_scopes WHERE scope_hash <> ?1)",
        )?
        .query_map([&hash], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut blobs_deleted = 0u64;
    for digest in &victims {
        blobs_deleted += tx.execute("DELETE FROM blobs WHERE digest = ?1", [digest])? as u64;
    }
    tx.execute("DELETE FROM blob_scopes WHERE scope_hash = ?1", [&hash])?;

    // Rebuild every read model from the log, reading the scope as erased: rows it created go,
    // rows it only patched lose its fields, and the result equals a historical replay.
    let rows_before = projection_rows(&tx)?;
    for spec in projection::PROJECTIONS {
        tx.execute(&format!("DELETE FROM {}", spec.table), [])?;
    }
    tx.execute("DELETE FROM projection_cursors", [])?;
    let head = query::head(&tx)?;
    let all = EventFilter::all();
    let mut opener = Opener::erasing(keys, &hash);
    let mut after = Seq::ZERO;
    loop {
        let batch = query::matching_events(&tx, &all, after, head, REBUILD_BATCH, &mut opener)?;
        let Some(last) = batch.last() else {
            break;
        };
        for event in &batch {
            projection::apply(&tx, event)?;
        }
        after = last.seq;
    }
    let rows_after = projection_rows(&tx)?;

    let mut report = ShredReport {
        scope_kind: scope.kind().to_owned(),
        scope_hash: hash.clone(),
        key_destroyed,
        events_erased: sealed.len() as u64,
        legacy_events_masked: legacy.len() as u64,
        receipts_deleted,
        blobs_deleted,
        projection_rows_removed: rows_before.saturating_sub(rows_after),
        audit_seq: Seq::ZERO,
        compacted: false,
    };
    let mut audit = NewEvent::new(
        EventType::parse(SHREDDED_EVENT)?,
        json!({
            "scope_kind": report.scope_kind,
            "scope_hash": report.scope_hash,
            "key_destroyed": report.key_destroyed,
            "events_erased": report.events_erased,
            "legacy_events_masked": report.legacy_events_masked,
            "receipts_deleted": report.receipts_deleted,
            "blobs_deleted": report.blobs_deleted,
            "projection_rows_removed": report.projection_rows_removed,
        }),
    );
    audit.validate()?;
    let mut sealer = Sealer::new(keys);
    let stored = append::insert_event(
        &tx,
        &audit,
        None,
        Uuid::now_v7(),
        &tamma_core::now_rfc3339(),
        &mut sealer,
    )?;
    report.audit_seq = stored.event.seq;
    tx.commit()?;
    sealer.publish();
    Ok((report, victims))
}

/// Truncates the WAL and vacuums, so no WAL frame or free page keeps erased bytes. Returns
/// whether both checkpoints ran with no reader in the way.
pub(crate) fn compact(conn: &Connection) -> Result<bool> {
    let truncate = |c: &Connection| -> Result<i64> {
        Ok(c.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?)
    };
    let first = truncate(conn)?;
    conn.execute_batch("VACUUM")?;
    let second = truncate(conn)?;
    Ok(first == 0 && second == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ty(raw: &str) -> EventType {
        EventType::parse(raw).unwrap()
    }

    #[test]
    fn scopes_derive_from_project_tags_then_payload_then_principal() {
        let tags = vec![Tag::new("projectId", "p1").unwrap()];
        let t = ty("WORKFLOW.START.COMPLETED");
        assert_eq!(
            derive_scope(&t, &tags, &json!({"project_id": "p2"}), Some("u")),
            Some(ShredScope::Project("p1".into()))
        );
        assert_eq!(
            derive_scope(&t, &[], &json!({"projectId": "p2"}), Some("u")),
            Some(ShredScope::Project("p2".into()))
        );
        assert_eq!(
            derive_scope(&t, &[], &json!({"n": 1}), Some("local-uid:1")),
            Some(ShredScope::User("local-uid:1".into()))
        );
        assert_eq!(derive_scope(&t, &[], &json!({"n": 1}), None), None);
        // The store's own audit events are never sealed.
        assert_eq!(
            derive_scope(&ty("STORE.SCOPE.SHREDDED"), &tags, &json!({}), Some("u")),
            None
        );
    }

    #[test]
    fn scope_hashes_are_stable_and_distinct() {
        let a = ShredScope::project("a").unwrap();
        assert_eq!(a.hash(), ShredScope::Project("a".into()).hash());
        assert_ne!(a.hash(), ShredScope::user("a").unwrap().hash());
        assert_eq!(a.hash().len(), 64);
        assert!(ShredScope::project("").is_err());
        assert!(ShredScope::user("a\nb").is_err());
    }

    #[test]
    fn reserved_fields_are_refused() {
        assert!(check_reserved(&json!({SEALED_FIELD: {}})).is_err());
        assert!(check_reserved(&json!({ERASED_FIELD: true})).is_err());
        assert!(check_reserved(&json!({"ok": 1})).is_ok());
        assert!(is_erased(&tombstone("h")));
    }
}
