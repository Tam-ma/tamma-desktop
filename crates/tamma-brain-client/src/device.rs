//! Local Ed25519 device identity, DPoP proofs and the stored seat sign-in.
//!
//! * `TAMMA_HOME/brain/device.json` — public metadata (`device_id`, public key, created_at).
//! * The 32-byte private seed — in the OS keychain ([`crate::seat_vault::DEVICE_SEED_ITEM`]),
//!   read into `Zeroizing<[u8; 32]>` and held only inside the `SigningKey` (which zeroizes on
//!   drop).
//! * The seat sign-in (seat value, optional rotating refresh value, expiry) bound to its Brain
//!   and identity-portal origins — in the OS keychain ([`crate::seat_vault::SESSION_ITEM`]),
//!   held as `Zeroizing<String>`. It never enters a file, SQLite, the event store, IPC
//!   responses or logs.
//!
//! Earlier builds kept the seed in `brain/device.key` and the sign-in in `brain/session.dat`.
//! The first load moves each into the keychain and then overwrites and deletes the file; the
//! file is kept only while the keychain write has not succeeded. Neither file is ever written
//! again, and a rotated (revoked) identity archives only its public `device.json`.
//!
//! DPoP proofs are byte-compatible with `tamma-brain-core::auth`:
//! `b64url(json(DpopClaims)) "." b64url(ed25519_sign(payload_b64))`, where the signature
//! covers the base64url payload string and `ath = b64url(sha256(bearer))`.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ed25519_dalek::{Signer as _, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::error::{BrainClientError, BrainResult};

use crate::seat_vault::{SeatVault, DEVICE_SEED_ITEM, SESSION_ITEM};

const DEVICE_FILE: &str = "device.json";
/// Where earlier builds kept the private seed: read once, moved to the keychain, deleted.
pub const LEGACY_DEVICE_SEED_FILE: &str = "device.key";
/// Where earlier builds kept the seat sign-in: read once, moved to the keychain, deleted.
pub const LEGACY_SESSION_FILE: &str = "session.dat";
/// Upper bound accepted for a stored bearer (the server caps credentials at 4096 chars).
pub const MAX_BEARER_CHARS: usize = 4096;

pub fn b64e(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn b64d(s: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(s.as_bytes()).ok()
}

pub fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p);
    }
    h.finalize().into()
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let d = sha256(&[bytes]);
    let mut s = String::with_capacity(64);
    for b in d {
        s.push(char::from(HEX[usize::from(b >> 4)]));
        s.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    s
}

const HEX: &[u8; 16] = b"0123456789abcdef";

/// `b64url(sha256(raw Ed25519 public key))` (`cnf.jkt` / `RegisterDeviceResponse`).
pub fn key_thumbprint(verifying: &VerifyingKey) -> String {
    b64e(&sha256(&[verifying.as_bytes()]))
}

/// `b64url(sha256(bearer))`.
pub fn access_hash(bearer: &str) -> String {
    b64e(&sha256(&[bearer.as_bytes()]))
}

fn random_bytes<const N: usize>() -> BrainResult<[u8; N]> {
    random_bytes_from(getrandom::getrandom)
}

fn random_bytes_from<const N: usize>(
    fill: impl FnOnce(&mut [u8]) -> Result<(), getrandom::Error>,
) -> BrainResult<[u8; N]> {
    let mut out = [0u8; N];
    fill(&mut out)
        .map_err(|e| BrainClientError::Local(format!("os randomness unavailable: {e}")))?;
    Ok(out)
}

/// A fresh 32-hex-character proof id.
pub fn new_jti() -> BrainResult<String> {
    let raw: [u8; 16] = random_bytes()?;
    let mut s = String::with_capacity(32);
    for b in raw {
        s.push(char::from(HEX[usize::from(b >> 4)]));
        s.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    Ok(s)
}

/// DPoP proof payload (`tamma-brain-core::auth::DpopClaims`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DpopClaims {
    pub htm: String,
    pub htu: String,
    pub iat_ms: u64,
    pub jti: String,
    pub device_id: String,
    pub ath: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorize: Option<AuthorizeClaim>,
}

/// What an authorizer proof approves: one device id with one key.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuthorizeClaim {
    pub device_id: String,
    pub jkt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DeviceRecord {
    device_id: String,
    public_key: String,
    created_at: String,
}

/// This installation's device key.
pub struct DeviceIdentity {
    device_id: String,
    signing: SigningKey,
    created_at: String,
}

impl std::fmt::Debug for DeviceIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceIdentity")
            .field("device_id", &self.device_id)
            .field("thumbprint", &self.thumbprint())
            .finish_non_exhaustive()
    }
}

impl DeviceIdentity {
    /// Loads the device identity of the data folder `dir` (public `device.json`, private seed
    /// in `vault`), creating a fresh Ed25519 key on first use.
    ///
    /// A `device.key` left by an earlier build is moved into the vault, then overwritten and
    /// deleted; it stays on disk if the vault write fails. A locked or unavailable keychain
    /// fails with [`BrainClientError::KeychainUnavailable`] and writes nothing.
    pub fn load_or_create(dir: &Path, vault: &dyn SeatVault) -> BrainResult<Self> {
        fs::create_dir_all(dir)?;
        let legacy = dir.join(LEGACY_DEVICE_SEED_FILE);
        let Some(record) = read_device_record(dir)? else {
            // No public record: a fresh identity replaces any stray private material.
            let identity = Self::create_and_persist(dir, vault)?;
            wipe_file(&legacy)?;
            return Ok(identity);
        };
        let stored = vault.get(DEVICE_SEED_ITEM)?;
        let stored_seed = stored.as_deref().map(|v| decode_seed(v));
        let seed = match stored_seed {
            Some(Some(seed)) if seed_matches(&record, &seed) => seed,
            stored_seed => match read_legacy_seed(&legacy)? {
                // One-time move: the keychain write must succeed before the file goes.
                Some(seed) if seed_matches(&record, &seed) => {
                    vault.set(DEVICE_SEED_ITEM, &encode_seed(&seed))?;
                    seed
                }
                None if stored_seed.is_none() => {
                    // `device.json` without any private key: start again.
                    return Self::create_and_persist(dir, vault);
                }
                _ => {
                    return Err(BrainClientError::Local(
                        "device.json does not match the stored device private material".into(),
                    ))
                }
            },
        };
        wipe_file(&legacy)?;
        Ok(DeviceIdentity {
            device_id: record.device_id,
            signing: SigningKey::from_bytes(&seed),
            created_at: record.created_at,
        })
    }

    /// The public `(device_id, key thumbprint)` of the identity in `dir`, from `device.json`
    /// alone (no keychain access). `None` before the first identity is made.
    pub fn public_in(dir: &Path) -> Option<(String, String)> {
        let record = read_device_record(dir).ok()??;
        let raw: [u8; 32] = b64d(&record.public_key)?.try_into().ok()?;
        let key = VerifyingKey::from_bytes(&raw).ok()?;
        Some((record.device_id, key_thumbprint(&key)))
    }

    /// Archives `device.json` to `device.json.revoked-<timestamp>` (public data only, owner-only
    /// permissions, never overwriting an earlier archive) and replaces the private seed in
    /// `vault` with a fresh identity's. The revoked private seed is not kept anywhere; a
    /// `device.key` left by an earlier build is overwritten and deleted.
    pub fn rotate(dir: &Path, vault: &dyn SeatVault) -> BrainResult<Self> {
        fs::create_dir_all(dir)?;
        let (identity, seed, body) = Self::generate_material()?;
        let archived = Self::archive_existing(dir)?;
        if let Err(e) = vault.set(DEVICE_SEED_ITEM, &encode_seed(&seed)) {
            // Nothing changed: the previous identity stays as it was.
            if let Some(archived) = archived {
                let _ = fs::rename(archived, dir.join(DEVICE_FILE));
            }
            return Err(e);
        }
        write_private(&dir.join(DEVICE_FILE), &body)?;
        wipe_file(&dir.join(LEGACY_DEVICE_SEED_FILE))?;
        Ok(identity)
    }

    fn create_and_persist(dir: &Path, vault: &dyn SeatVault) -> BrainResult<Self> {
        let (identity, seed, body) = Self::generate_material()?;
        // The private seed first: a `device.json` is never left without its key.
        vault.set(DEVICE_SEED_ITEM, &encode_seed(&seed))?;
        write_private(&dir.join(DEVICE_FILE), &body)?;
        Ok(identity)
    }

    fn generate_material() -> BrainResult<(Self, Zeroizing<[u8; 32]>, Vec<u8>)> {
        let seed = Zeroizing::new(random_bytes::<32>()?);
        let signing = SigningKey::from_bytes(&seed);
        let device_id = format!("dev-{}", uuid::Uuid::new_v4().simple());
        let created_at = now_rfc3339();
        let record = DeviceRecord {
            device_id: device_id.clone(),
            public_key: b64e(signing.verifying_key().as_bytes()),
            created_at: created_at.clone(),
        };
        let body = serde_json::to_vec_pretty(&record).expect("a DeviceRecord holds only strings");
        Ok((
            DeviceIdentity {
                device_id,
                signing,
                created_at,
            },
            seed,
            body,
        ))
    }

    /// Moves `device.json` aside; returns where it went.
    fn archive_existing(dir: &Path) -> BrainResult<Option<PathBuf>> {
        let meta = dir.join(DEVICE_FILE);
        if !meta.is_file() {
            return Ok(None);
        }
        let base_ts = archive_timestamp();
        let mut suffix = base_ts.clone();
        let mut attempt = 0u32;
        loop {
            let meta_dst = dir.join(format!("{DEVICE_FILE}.revoked-{suffix}"));
            if !meta_dst.exists() {
                fs::rename(&meta, &meta_dst)?;
                restrict(&meta_dst);
                return Ok(Some(meta_dst));
            }
            attempt += 1;
            suffix = format!("{base_ts}-{attempt}");
        }
    }

    /// An ephemeral in-memory identity (tests and tooling).
    pub fn ephemeral() -> BrainResult<Self> {
        let seed = Zeroizing::new(random_bytes::<32>()?);
        Ok(DeviceIdentity {
            device_id: format!("dev-{}", uuid::Uuid::new_v4().simple()),
            signing: SigningKey::from_bytes(&seed),
            created_at: now_rfc3339(),
        })
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    pub fn created_at(&self) -> &str {
        &self.created_at
    }

    pub fn verifying_key(&self) -> VerifyingKey {
        self.signing.verifying_key()
    }

    /// Raw public key, base64url without padding.
    pub fn public_key_b64(&self) -> String {
        b64e(self.signing.verifying_key().as_bytes())
    }

    pub fn thumbprint(&self) -> String {
        key_thumbprint(&self.signing.verifying_key())
    }

    /// Builds a DPoP proof for one request.
    pub fn sign_dpop(
        &self,
        method: &str,
        path: &str,
        bearer: &str,
        now_ms: u64,
        authorize: Option<AuthorizeClaim>,
    ) -> BrainResult<String> {
        let claims = DpopClaims {
            htm: method.to_ascii_uppercase(),
            htu: path.to_owned(),
            iat_ms: now_ms,
            jti: new_jti()?,
            device_id: self.device_id.clone(),
            ath: access_hash(bearer),
            authorize,
        };
        Ok(self.sign_claims(&claims))
    }

    /// Signs explicit claims (`payload_b64 "." sig_b64`).
    pub fn sign_claims(&self, claims: &DpopClaims) -> String {
        let payload = b64e(&serde_json::to_vec(claims).unwrap_or_default());
        let sig = self.signing.sign(payload.as_bytes());
        format!("{payload}.{}", b64e(&sig.to_bytes()))
    }
}

fn read_device_record(dir: &Path) -> BrainResult<Option<DeviceRecord>> {
    match fs::read(dir.join(DEVICE_FILE)) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| BrainClientError::Local(format!("device.json: {e}"))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn seed_matches(record: &DeviceRecord, seed: &[u8; 32]) -> bool {
    b64e(SigningKey::from_bytes(seed).verifying_key().as_bytes()) == record.public_key
}

fn encode_seed(seed: &[u8; 32]) -> Zeroizing<String> {
    Zeroizing::new(b64e(seed))
}

/// The seed a vault item holds (`None` when it is not one).
fn decode_seed(value: &str) -> Option<Zeroizing<[u8; 32]>> {
    let raw = Zeroizing::new(b64d(value.trim())?);
    let mut seed = Zeroizing::new([0u8; 32]);
    if raw.len() != 32 {
        return None;
    }
    seed.copy_from_slice(&raw);
    Some(seed)
}

/// Largest legacy `session.dat` read (a session is far smaller); also the most a wipe writes.
const MAX_LEGACY_FILE_BYTES: u64 = (2 * (MAX_BEARER_CHARS + MAX_ORIGIN_CHARS) + 1024) as u64;

/// Opens `path` only if it is a regular file, never following a symlink (`O_NOFOLLOW` on Unix,
/// and the opened file is checked again). `None` for anything else.
fn open_regular(path: &Path, write: bool) -> std::io::Result<Option<fs::File>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !meta.file_type().is_file() {
        return Ok(None);
    }
    let mut options = OpenOptions::new();
    options.read(!write).write(write);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let f = match options.open(path) {
        Ok(f) => f,
        // Replaced by a symlink (`ELOOP`) or removed meanwhile.
        Err(_) => return Ok(None),
    };
    Ok(f.metadata()?.is_file().then_some(f))
}

/// The bytes of a legacy regular file (at most [`MAX_LEGACY_FILE_BYTES`] + 1, so an oversized
/// one is recognised); `None` when there is none or it is not a regular file.
fn read_legacy(path: &Path) -> BrainResult<Option<Zeroizing<Vec<u8>>>> {
    use std::io::Read as _;
    let Some(f) = open_regular(path, false)? else {
        return Ok(None);
    };
    let mut bytes = Zeroizing::new(Vec::new());
    f.take(MAX_LEGACY_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

/// The raw 32-byte seed an earlier build left in `device.key`, if there is one (a symlink or
/// any other non-regular file is not read).
fn read_legacy_seed(path: &Path) -> BrainResult<Option<Zeroizing<[u8; 32]>>> {
    let Some(raw) = read_legacy(path)? else {
        return Ok(None);
    };
    if raw.len() != 32 {
        return Err(BrainClientError::Local(
            "device private material has the wrong length".into(),
        ));
    }
    let mut seed = Zeroizing::new([0u8; 32]);
    seed.copy_from_slice(&raw);
    Ok(Some(seed))
}

/// Removes a legacy secret file: a regular file is overwritten with zeros first; a symlink,
/// FIFO or other entry is only unlinked (its target is never opened or changed). A folder is
/// left alone. Returns whether something was removed.
fn wipe_file(path: &Path) -> BrainResult<bool> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    if meta.file_type().is_dir() {
        return Ok(false);
    }
    if meta.file_type().is_file() {
        if let Ok(Some(mut f)) = open_regular(path, true) {
            let len = f
                .metadata()
                .map(|m| m.len())
                .unwrap_or(0)
                .min(MAX_LEGACY_FILE_BYTES);
            let _ = f.write_all(&vec![0u8; usize::try_from(len).unwrap_or(0)]);
            let _ = f.sync_all();
        }
    }
    fs::remove_file(path)?;
    sync_parent(path);
    Ok(true)
}

/// One stored seat sign-in: the EdDSA seat value plus (for browser sign-in) its rotating
/// refresh value, expiry and display-only entitlement hints. Secret fields are
/// `Zeroizing` and never shown by `Debug`.
pub struct SeatSession {
    /// Brain origin the seat value may be presented to.
    pub brain_origin: String,
    /// Identity portal origin the refresh value may be presented to (`None` for a seat stored
    /// with `tamma ai login --token-stdin`, which cannot be refreshed).
    pub auth_origin: Option<String>,
    pub seat_jwt: Zeroizing<String>,
    pub refresh_token: Option<Zeroizing<String>>,
    pub expires_at_ms: Option<u64>,
    pub seat_tier: Option<crate::protocol::SeatTier>,
    pub tamma_ai_enabled: Option<bool>,
    pub email: Option<String>,
}

impl std::fmt::Debug for SeatSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SeatSession")
            .field("brain_origin", &self.brain_origin)
            .field("auth_origin", &self.auth_origin)
            .field("refreshable", &self.refresh_token.is_some())
            .field("expires_at_ms", &self.expires_at_ms)
            .field("seat_tier", &self.seat_tier)
            .field("tamma_ai_enabled", &self.tamma_ai_enabled)
            .field("has_email", &self.email.is_some())
            .finish_non_exhaustive()
    }
}

/// Refresh this long before the seat value expires.
pub const REFRESH_SKEW_MS: u64 = 60_000;

impl SeatSession {
    /// A seat value without refresh material (`brain.auth.set_session`).
    pub fn manual(brain_origin: &str, seat_jwt: &str) -> Self {
        SeatSession {
            brain_origin: brain_origin.to_owned(),
            auth_origin: None,
            seat_jwt: Zeroizing::new(seat_jwt.trim().to_owned()),
            refresh_token: None,
            expires_at_ms: None,
            seat_tier: None,
            tamma_ai_enabled: None,
            email: unverified_seat_email(seat_jwt),
        }
    }

    /// Whether the seat value expires within [`REFRESH_SKEW_MS`].
    pub fn needs_refresh(&self, now_ms: u64) -> bool {
        self.expires_at_ms
            .is_some_and(|e| now_ms.saturating_add(REFRESH_SKEW_MS) >= e)
    }

    /// Whether the seat value is already past its expiry.
    pub fn expired(&self, now_ms: u64) -> bool {
        self.expires_at_ms.is_some_and(|e| now_ms >= e)
    }

    /// A copy (the refresh value included).
    pub(crate) fn duplicate(&self) -> Self {
        SeatSession {
            refresh_token: self.refresh_token.clone(),
            ..self.without_refresh()
        }
    }

    /// The same session without its refresh value (stored while a refresh is out).
    pub fn without_refresh(&self) -> Self {
        SeatSession {
            brain_origin: self.brain_origin.clone(),
            auth_origin: self.auth_origin.clone(),
            seat_jwt: self.seat_jwt.clone(),
            refresh_token: None,
            expires_at_ms: self.expires_at_ms,
            seat_tier: self.seat_tier,
            tamma_ai_enabled: self.tamma_ai_enabled,
            email: self.email.clone(),
        }
    }
}

#[derive(Serialize)]
struct SessionDiskOut<'a> {
    v: u8,
    brain_origin: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    auth_origin: Option<&'a str>,
    seat_jwt: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    refresh_token: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expires_at_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    seat_tier: Option<crate::protocol::SeatTier>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tamma_ai_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    email: Option<&'a str>,
}

#[derive(Deserialize)]
struct SessionDiskIn {
    brain_origin: String,
    #[serde(default)]
    auth_origin: Option<String>,
    seat_jwt: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_at_ms: Option<u64>,
    #[serde(default)]
    seat_tier: Option<String>,
    #[serde(default)]
    tamma_ai_enabled: Option<bool>,
    #[serde(default)]
    email: Option<String>,
}

/// The stored seat sign-in, **bound to the Brain origin it was issued for and (for browser
/// sign-in) to the identity portal origin that issued it**: [`SessionStore::load_session`]
/// yields nothing for any other origin, so re-pointing the Brain URL (config or
/// `TAMMA_BRAIN_URL`) or the portal (`TAMMA_AUTH_URL`) can never send an existing seat or
/// refresh value to a new host.
///
/// It lives in the OS keychain ([`SeatVault`], item [`SESSION_ITEM`]) as a small JSON document
/// (`"v": 2`), never in a file. A `session.dat` left by an earlier build (that JSON, or the
/// older `<origin>\n<bearer>`, which loads as a non-refreshable session) is moved into the
/// keychain on first load, then overwritten and deleted; it stays on disk if the keychain write
/// fails. A locked or unavailable keychain fails with
/// [`BrainClientError::KeychainUnavailable`].
///
/// Every write and removal bumps a generation shared by the store's clones, so a refresh can
/// store its answer only if nothing else (sign-in, sign-out, another seat) wrote the session
/// while the refresh was out ([`SessionStore::save_session_if`]).
#[derive(Debug, Clone)]
pub struct SessionStore {
    /// `session.dat` of an earlier build (moved into the vault on first load).
    legacy: PathBuf,
    vault: Arc<dyn SeatVault>,
    /// The vault item as last read or written (`Some(None)`: none), so a request does not
    /// read the keychain every time. Only this store writes the item. Locked after
    /// `generation`.
    cached: Arc<std::sync::Mutex<Option<Option<Zeroizing<String>>>>>,
    generation: Arc<std::sync::Mutex<u64>>,
    /// The generation a refresh in flight wrote (its value is not on disk meanwhile; `0`:
    /// none).
    refreshing: Arc<std::sync::atomic::AtomicU64>,
    /// Woken when a refresh ends (and by the service on sign-in, sign-out and settings).
    changed: Arc<tokio::sync::Notify>,
}

/// Marks a refresh as in flight until dropped ([`SessionStore::refresh_out`]); dropping it
/// wakes [`SessionStore::changed`].
#[derive(Debug)]
pub struct RefreshOut {
    flag: Arc<std::sync::atomic::AtomicU64>,
    gen: u64,
    changed: Arc<tokio::sync::Notify>,
}

impl Drop for RefreshOut {
    fn drop(&mut self) {
        let _ = self.flag.compare_exchange(
            self.gen,
            0,
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
        );
        self.changed.notify_one();
    }
}

/// Longest origin accepted in the session binding.
const MAX_ORIGIN_CHARS: usize = 2048;

fn check_secret(value: &str, what: &str) -> BrainResult<()> {
    if value.is_empty() || value.len() > MAX_BEARER_CHARS {
        return Err(BrainClientError::Invalid(format!(
            "{what} must be 1-{MAX_BEARER_CHARS} characters"
        )));
    }
    if value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(BrainClientError::Invalid(format!(
            "{what} must not contain whitespace"
        )));
    }
    Ok(())
}

fn check_origin(origin: &str) -> BrainResult<()> {
    if origin.is_empty()
        || origin.len() > MAX_ORIGIN_CHARS
        || origin.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(BrainClientError::InvalidUrl(
            "origin is not valid for a session".into(),
        ));
    }
    Ok(())
}

impl SessionStore {
    /// The sign-in of the data folder `dir`, kept in `vault`.
    pub fn new(dir: &Path, vault: Arc<dyn SeatVault>) -> Self {
        SessionStore {
            legacy: dir.join(LEGACY_SESSION_FILE),
            vault,
            cached: Arc::new(std::sync::Mutex::new(None)),
            generation: Arc::new(std::sync::Mutex::new(0)),
            refreshing: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            changed: Arc::new(tokio::sync::Notify::new()),
        }
    }

    /// Marks the refresh that wrote generation `gen` as in flight until the returned guard is
    /// dropped.
    pub fn refresh_out(&self, gen: u64) -> RefreshOut {
        self.refreshing
            .store(gen, std::sync::atomic::Ordering::SeqCst);
        RefreshOut {
            flag: self.refreshing.clone(),
            gen,
            changed: self.changed.clone(),
        }
    }

    /// Whether the stored session is the one a refresh in flight wrote (anything written
    /// since, a sign-in for one, is not).
    pub fn refreshing(&self) -> bool {
        let g = self.refreshing.load(std::sync::atomic::Ordering::SeqCst);
        g != 0 && g == self.generation()
    }

    /// Woken when a refresh ends.
    pub fn changed(&self) -> Arc<tokio::sync::Notify> {
        self.changed.clone()
    }

    fn gen_lock(&self) -> std::sync::MutexGuard<'_, u64> {
        self.generation.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The current write generation (read before loading a session to write it back with
    /// [`Self::save_session_if`]).
    pub fn generation(&self) -> u64 {
        *self.gen_lock()
    }

    /// Writes `s` only if no write or removal happened since generation `expected`; returns
    /// the new generation, or `None` (nothing written) when the session changed meanwhile.
    pub fn save_session_if(&self, expected: u64, s: &SeatSession) -> BrainResult<Option<u64>> {
        let mut g = self.gen_lock();
        if *g != expected {
            return Ok(None);
        }
        self.write_session(s)?;
        *g += 1;
        Ok(Some(*g))
    }

    /// Removes the session only if nothing wrote it since generation `expected`.
    pub fn clear_if(&self, expected: u64) -> BrainResult<bool> {
        let mut g = self.gen_lock();
        if *g != expected {
            return Ok(false);
        }
        let existed = self.remove_item()?;
        *g += 1;
        Ok(existed)
    }

    /// Whether a session exists for the Brain `origin`.
    pub fn is_signed_in(&self, origin: &str) -> bool {
        matches!(self.load(origin), Ok(Some(_)))
    }

    /// Stores a bare seat value for `origin`.
    pub fn save(&self, origin: &str, bearer: &str) -> BrainResult<()> {
        self.save_session(&SeatSession::manual(origin, bearer))
    }

    /// Stores a full session.
    pub fn save_session(&self, s: &SeatSession) -> BrainResult<()> {
        let mut g = self.gen_lock();
        self.write_session(s)?;
        *g += 1;
        Ok(())
    }

    fn write_session(&self, s: &SeatSession) -> BrainResult<()> {
        check_secret(s.seat_jwt.trim(), "seat sign-in value")?;
        if let Some(r) = &s.refresh_token {
            check_secret(r, "refresh value")?;
        }
        check_origin(&s.brain_origin)?;
        if let Some(a) = &s.auth_origin {
            check_origin(a)?;
        }
        let out = SessionDiskOut {
            v: 2,
            brain_origin: &s.brain_origin,
            auth_origin: s.auth_origin.as_deref(),
            seat_jwt: s.seat_jwt.trim(),
            refresh_token: s.refresh_token.as_ref().map(|r| r.as_str()),
            expires_at_ms: s.expires_at_ms,
            seat_tier: s.seat_tier,
            tamma_ai_enabled: s.tamma_ai_enabled,
            email: s.email.as_deref(),
        };
        let body = Zeroizing::new(
            serde_json::to_string(&out).expect("a stored session holds only strings and scalars"),
        );
        self.set_item(body)?;
        // A `session.dat` of an earlier build is stale now.
        wipe_file(&self.legacy)?;
        Ok(())
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, Option<Option<Zeroizing<String>>>> {
        self.cached.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set_item(&self, body: Zeroizing<String>) -> BrainResult<()> {
        let mut cache = self.cache();
        // Unknown until the write is known to have landed.
        *cache = None;
        self.vault.set(SESSION_ITEM, &body)?;
        *cache = Some(Some(body));
        Ok(())
    }

    /// The vault item (from the cache once read). Called with the generation lock held.
    fn read_item(&self) -> BrainResult<Option<Zeroizing<String>>> {
        let mut cache = self.cache();
        if let Some(item) = cache.as_ref() {
            return Ok(item.clone());
        }
        let item = self.vault.get(SESSION_ITEM)?;
        *cache = Some(item.clone());
        Ok(item)
    }

    /// Moves a `session.dat` of an earlier build into the vault, then deletes the file; a
    /// session already in the vault is newer and wins. The file stays if the vault write
    /// fails. Called with the generation lock held.
    fn migrate_legacy(&self) -> BrainResult<()> {
        if fs::symlink_metadata(&self.legacy).is_err() {
            return Ok(());
        }
        if self.read_item()?.is_none() {
            // Only a regular file is read (never through a symlink), and only so much of it.
            let bytes = read_legacy(&self.legacy)?.unwrap_or_default();
            let parsed = (bytes.len() as u64 <= MAX_LEGACY_FILE_BYTES)
                .then(|| std::str::from_utf8(&bytes).ok())
                .flatten()
                .and_then(parse_session);
            if let Some(session) = parsed {
                // The same session, so the generation does not move.
                self.write_session(&session)?;
            }
        }
        wipe_file(&self.legacy)?;
        Ok(())
    }

    /// The stored session regardless of its binding (`None` when absent or unreadable as a
    /// session).
    pub fn load_any(&self) -> BrainResult<Option<SeatSession>> {
        let _g = self.gen_lock();
        self.migrate_legacy()?;
        Ok(self.read_item()?.as_deref().and_then(|t| parse_session(t)))
    }

    /// The stored session if it is bound to `brain_origin` and — when it carries an identity
    /// portal binding and `auth_origin` is given — to `auth_origin` too.
    pub fn load_session(
        &self,
        brain_origin: &str,
        auth_origin: Option<&str>,
    ) -> BrainResult<Option<SeatSession>> {
        Ok(self.load_any()?.filter(|s| {
            s.brain_origin == brain_origin
                && match (&s.auth_origin, auth_origin) {
                    (Some(bound), Some(current)) => bound == current,
                    _ => true,
                }
        }))
    }

    /// The stored seat value for `origin`, if any. A session bound to another origin is
    /// treated as signed out.
    pub fn load(&self, origin: &str) -> BrainResult<Option<Zeroizing<String>>> {
        Ok(self.load_session(origin, None)?.map(|s| s.seat_jwt))
    }

    /// Removes the stored session (and any `session.dat` of an earlier build). Returns whether
    /// one existed.
    pub fn clear(&self) -> BrainResult<bool> {
        let mut g = self.gen_lock();
        let existed = self.remove_item()?;
        *g += 1;
        Ok(existed)
    }

    fn remove_item(&self) -> BrainResult<bool> {
        let mut cache = self.cache();
        let stored = match cache.as_ref() {
            Some(item) => item.is_some(),
            None => self.vault.get(SESSION_ITEM)?.is_some(),
        };
        *cache = None;
        self.vault.delete(SESSION_ITEM)?;
        *cache = Some(None);
        let legacy = wipe_file(&self.legacy)?;
        Ok(stored || legacy)
    }
}

/// A stored session document (the v2 JSON, or the older `<origin>\n<bearer>`); `None` when it
/// is not one.
fn parse_session(text: &str) -> Option<SeatSession> {
    if text.trim_start().starts_with('{') {
        let d = serde_json::from_str::<SessionDiskIn>(text).ok()?;
        let seat = Zeroizing::new(d.seat_jwt);
        let refresh = d.refresh_token.map(Zeroizing::new);
        if seat.trim().is_empty() {
            return None;
        }
        let email = d
            .email
            .as_deref()
            .and_then(sanitize_email)
            .or_else(|| unverified_seat_email(&seat));
        return Some(SeatSession {
            brain_origin: d.brain_origin,
            auth_origin: d.auth_origin,
            seat_jwt: seat,
            refresh_token: refresh.filter(|r| !r.is_empty()),
            expires_at_ms: d.expires_at_ms,
            seat_tier: d
                .seat_tier
                .as_deref()
                .and_then(crate::protocol::SeatTier::parse),
            tamma_ai_enabled: d.tamma_ai_enabled,
            email,
        });
    }
    // Legacy `<origin>\n<bearer>` (Wave 14C).
    let (bound, rest) = text.split_once('\n')?;
    let rest = rest.trim();
    if rest.is_empty() {
        return None;
    }
    Some(SeatSession::manual(bound, rest))
}

/// Decodes the **unverified** JSON payload object of a compact 3-segment JWT (`h.p.s` with
/// non-empty segments). Returns `None` for any other shape or non-object payload.
fn decode_unverified_jwt_payload(bearer: &str) -> Option<serde_json::Value> {
    let mut parts = bearer.split('.');
    let (Some(header), Some(payload), Some(sig), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    if header.is_empty() || payload.is_empty() || sig.is_empty() || payload.len() > MAX_BEARER_CHARS
    {
        return None;
    }
    let bytes = Zeroizing::new(b64d(payload)?);
    let v: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    v.is_object().then_some(v)
}

/// Reads the **unverified** `seat_tier` claim from a compact 3-segment JWT, for display only
/// (the Brain verifies the real entitlement on every request).
pub fn unverified_seat_tier(bearer: &str) -> Option<crate::protocol::SeatTier> {
    let v = decode_unverified_jwt_payload(bearer)?;
    crate::protocol::SeatTier::parse(v.get("seat_tier")?.as_str()?)
}

/// Reads the **unverified** `tamma_ai_enabled` claim from a compact 3-segment JWT, for display
/// and local gating only (the Brain verifies the real entitlement on every request).
///
/// Returns `Some(false)` (fail closed) if the `tamma_ai_enabled` key is present with a
/// non-boolean value or if a dotted token is not a valid 3-segment JWT object, and `None`
/// when a valid 3-segment JWT omits the claim (or the bearer is a non-JWT opaque string).
pub fn unverified_tamma_ai_enabled(bearer: &str) -> Option<bool> {
    let Some(v) = decode_unverified_jwt_payload(bearer) else {
        return bearer.contains('.').then_some(false);
    };
    v.get("tamma_ai_enabled")
        .map(|val| val.as_bool().unwrap_or(false))
}

/// Validates a display-only account email string (non-empty, bounded, no control/whitespace).
pub(crate) fn sanitize_email(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.len() < 3
        || s.len() > 254
        || !s.contains('@')
        || s.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    Some(s.to_owned())
}

/// Reads the **unverified** `email` (or `account_email`) claim from a compact JWT, for display
/// only.
pub fn unverified_seat_email(bearer: &str) -> Option<String> {
    let payload = bearer.split('.').nth(1)?;
    if payload.len() > MAX_BEARER_CHARS {
        return None;
    }
    let bytes = Zeroizing::new(b64d(payload)?);
    let v: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    v.get("email")
        .or_else(|| v.get("account_email"))
        .and_then(serde_json::Value::as_str)
        .and_then(sanitize_email)
}

/// Extracts a stable, non-secret account identifier (`sub` or `user_id`) from the stored seat
/// session payload for same-user peer verification. Never falls back to mutable email claims and
/// never returns raw credentials.
pub fn unverified_seat_subject(bearer: &str) -> Option<String> {
    let payload = bearer.split('.').nth(1)?;
    if payload.len() > MAX_BEARER_CHARS {
        return None;
    }
    let bytes = Zeroizing::new(b64d(payload)?);
    let v: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    for key in ["sub", "user_id"] {
        if let Some(s) = v.get(key).and_then(serde_json::Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() && trimmed.len() <= 256 && !trimmed.chars().any(char::is_control)
            {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

/// The **unverified** `(tid, sub)` pair (tenant and seat ids) of a compact JWT: the identity
/// the gateway keys GitHub App state by. `None` unless both are present, non-empty and plain.
pub fn unverified_seat_identity(bearer: &str) -> Option<(String, String)> {
    let payload = bearer.split('.').nth(1)?;
    if payload.len() > MAX_BEARER_CHARS {
        return None;
    }
    let bytes = Zeroizing::new(b64d(payload)?);
    let v: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let field = |key: &str| {
        v.get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
            .map(str::to_owned)
    };
    Some((field("tid")?, field("sub")?))
}

pub(crate) fn now_rfc3339() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

/// Filesystem-safe UTC timestamp for archived revoked device files (`YYYYMMDDTHHMMSSmmmZ`).
fn archive_timestamp() -> String {
    let now = time::OffsetDateTime::now_utc();
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}{:03}Z",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
        now.millisecond(),
    )
}

pub fn now_ms() -> u64 {
    u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0),
    )
    .unwrap_or(u64::MAX)
}

/// Writes `bytes` to `path` atomically with owner-only permissions on Unix.
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> BrainResult<()> {
    let tmp = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
    {
        let mut f = open_private(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    restrict(path);
    sync_parent(path);
    Ok(())
}

/// Makes a rename durable: the directory entry is flushed too (Unix; best effort).
fn sync_parent(path: &Path) {
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        if let Ok(d) = fs::File::open(dir) {
            let _ = d.sync_all();
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

#[cfg(unix)]
fn open_private(path: &Path) -> std::io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn open_private(path: &Path) -> std::io::Result<fs::File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

#[cfg(unix)]
fn restrict(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn restrict(_path: &Path) {}

#[cfg(test)]
#[path = "../tests/unit/device_recovery.rs"]
mod device_recovery;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seat_vault::MemorySeatVault;
    use ed25519_dalek::Signature;

    fn vault() -> Arc<MemorySeatVault> {
        Arc::new(MemorySeatVault::new())
    }

    fn store(dir: &Path, vault: &Arc<MemorySeatVault>) -> SessionStore {
        SessionStore::new(dir, vault.clone())
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn identity_persists_and_reloads_the_same_key_from_the_keychain_only() {
        let dir = tempfile::tempdir().unwrap();
        let v = vault();
        let a = DeviceIdentity::load_or_create(dir.path(), &*v).unwrap();
        let b = DeviceIdentity::load_or_create(dir.path(), &*v).unwrap();
        assert_eq!(a.device_id(), b.device_id());
        assert_eq!(a.thumbprint(), b.thumbprint());
        assert!(a.device_id().starts_with("dev-"));
        // Only the public record is on disk; the private seed is in the keychain.
        assert_eq!(names(dir.path()), vec![DEVICE_FILE.to_owned()]);
        assert!(v.contains(DEVICE_SEED_ITEM));
        assert_eq!(
            DeviceIdentity::public_in(dir.path()),
            Some((a.device_id().to_owned(), a.thumbprint()))
        );
        let shown = format!("{a:?}");
        assert!(shown.contains(a.device_id()));
    }

    #[test]
    fn a_legacy_device_key_moves_to_the_keychain_and_its_file_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        // An earlier build's files: `device.json` plus the raw seed in `device.key`.
        let (old, seed, body) = DeviceIdentity::generate_material().unwrap();
        write_private(&dir.path().join(DEVICE_FILE), &body).unwrap();
        write_private(&dir.path().join(LEGACY_DEVICE_SEED_FILE), seed.as_slice()).unwrap();

        // A locked keychain: nothing moves, the file stays, nothing new is written.
        let v = vault();
        v.set_locked(true);
        assert_eq!(
            DeviceIdentity::load_or_create(dir.path(), &*v).unwrap_err(),
            BrainClientError::KeychainUnavailable
        );
        assert!(dir.path().join(LEGACY_DEVICE_SEED_FILE).is_file());
        assert_eq!(names(dir.path()).len(), 2);

        v.set_locked(false);
        let moved = DeviceIdentity::load_or_create(dir.path(), &*v).unwrap();
        assert_eq!(moved.thumbprint(), old.thumbprint());
        assert_eq!(moved.device_id(), old.device_id());
        assert!(!dir.path().join(LEGACY_DEVICE_SEED_FILE).exists());
        // Reloads come from the keychain and never recreate the file.
        let again = DeviceIdentity::load_or_create(dir.path(), &*v).unwrap();
        assert_eq!(again.thumbprint(), old.thumbprint());
        assert_eq!(names(dir.path()), vec![DEVICE_FILE.to_owned()]);
    }

    #[test]
    fn a_stale_device_key_never_replaces_the_keychain_seed() {
        let dir = tempfile::tempdir().unwrap();
        let v = vault();
        let current = DeviceIdentity::load_or_create(dir.path(), &*v).unwrap();
        // A stray seed file (another key) next to a keychain seed that matches device.json.
        write_private(&dir.path().join(LEGACY_DEVICE_SEED_FILE), &[7u8; 32]).unwrap();
        let loaded = DeviceIdentity::load_or_create(dir.path(), &*v).unwrap();
        assert_eq!(loaded.thumbprint(), current.thumbprint());
        assert!(!dir.path().join(LEGACY_DEVICE_SEED_FILE).exists());
    }

    #[test]
    fn a_first_identity_fails_closed_without_a_keychain() {
        let dir = tempfile::tempdir().unwrap();
        let v = vault();
        v.set_locked(true);
        assert_eq!(
            DeviceIdentity::load_or_create(dir.path(), &*v).unwrap_err(),
            BrainClientError::KeychainUnavailable
        );
        assert!(names(dir.path()).is_empty(), "no file is written instead");
        assert_eq!(
            DeviceIdentity::load_or_create(dir.path(), &crate::seat_vault::NoSeatVault)
                .unwrap_err(),
            BrainClientError::KeychainUnavailable
        );
        assert!(names(dir.path()).is_empty());
        assert!(DeviceIdentity::public_in(dir.path()).is_none());
    }

    #[test]
    fn dpop_proofs_follow_the_brain_format() {
        let device = DeviceIdentity::ephemeral().unwrap();
        let fixture = "header.payload.sig";
        let proof = device
            .sign_dpop("post", "/v1/workflows/start", fixture, 1_000, None)
            .unwrap_or_default();
        let (payload_b64, sig_b64) = proof.split_once('.').unwrap_or_default();
        let claims: DpopClaims =
            serde_json::from_slice(&b64d(payload_b64).unwrap_or_default()).unwrap();
        assert_eq!(claims.htm, "POST");
        assert_eq!(claims.htu, "/v1/workflows/start");
        assert_eq!(claims.iat_ms, 1_000);
        assert!((16..=128).contains(&claims.jti.len()));
        assert_eq!(claims.device_id, device.device_id());
        assert_eq!(claims.ath, access_hash(fixture));
        assert!(claims.authorize.is_none());
        let raw: [u8; 64] = b64d(sig_b64)
            .unwrap_or_default()
            .try_into()
            .unwrap_or([0u8; 64]);
        assert!(device
            .verifying_key()
            .verify_strict(payload_b64.as_bytes(), &Signature::from_bytes(&raw))
            .is_ok());
        // Each proof is single-use: fresh jti every time.
        let again = device
            .sign_dpop("POST", "/v1/workflows/start", fixture, 1_000, None)
            .unwrap_or_default();
        assert_ne!(proof, again);
    }

    #[test]
    fn sessions_are_private_and_clearable() {
        let dir = tempfile::tempdir().unwrap();
        let v = vault();
        let store = store(dir.path(), &v);
        let origin = "https://brain.example.test";
        assert!(!store.is_signed_in(origin));
        assert!(store.save(origin, "has space").is_err());
        assert!(store.save("bad origin", "a.b.c").is_err());
        assert!(store.save(origin, "a.b.c").is_ok());
        assert!(store.is_signed_in(origin));
        assert!(v.contains(SESSION_ITEM));
        assert!(names(dir.path()).is_empty(), "the sign-in is never a file");
        let loaded = store.load(origin).unwrap().unwrap();
        assert_eq!(loaded.as_str(), "a.b.c");
        // Bound to its origin: another host never sees it.
        assert!(store
            .load("https://attacker.example.test")
            .unwrap()
            .is_none());
        assert!(!store.is_signed_in("https://attacker.example.test"));
        assert!(store.clear().unwrap_or(false));
        assert!(!v.contains(SESSION_ITEM));
        assert!(!store.is_signed_in(origin));
        assert!(!store.clear().unwrap_or(true));
    }

    #[test]
    fn a_locked_keychain_fails_closed_and_writes_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let v = vault();
        let store = store(dir.path(), &v);
        v.set_locked(true);
        let origin = "https://brain.example.test";
        assert_eq!(
            store.save(origin, "a.b.c").unwrap_err(),
            BrainClientError::KeychainUnavailable
        );
        assert_eq!(
            store.load_any().unwrap_err(),
            BrainClientError::KeychainUnavailable
        );
        assert!(store.clear().is_err());
        assert!(names(dir.path()).is_empty());
        assert_eq!(
            SessionStore::new(dir.path(), Arc::new(crate::seat_vault::NoSeatVault))
                .save(origin, "a.b.c")
                .unwrap_err()
                .stable_code(),
            crate::error::KEYCHAIN_UNAVAILABLE
        );
        assert!(names(dir.path()).is_empty());
    }

    #[test]
    fn legacy_session_files_still_load_and_v2_binds_both_origins() {
        let dir = tempfile::tempdir().unwrap();
        let v = vault();
        let store = store(dir.path(), &v);
        let origin = "https://brain.example.test";
        write_private(
            &dir.path().join(LEGACY_SESSION_FILE),
            b"https://brain.example.test\na.b.c\n",
        )
        .unwrap();
        let legacy = store
            .load_session(origin, Some("https://auth.example.test"))
            .unwrap()
            .unwrap();
        assert_eq!(legacy.seat_jwt.as_str(), "a.b.c");
        assert!(legacy.refresh_token.is_none() && legacy.auth_origin.is_none());
        // Moved into the keychain; the file is gone.
        assert!(v.contains(SESSION_ITEM));
        assert!(names(dir.path()).is_empty());

        let fixture_r = ["r", "1"].concat();
        let s = SeatSession {
            brain_origin: origin.into(),
            auth_origin: Some("https://auth.example.test".into()),
            seat_jwt: Zeroizing::new("x.y.z".into()),
            refresh_token: Some(Zeroizing::new(fixture_r.clone())),
            expires_at_ms: Some(10),
            seat_tier: Some(crate::protocol::SeatTier::Team),
            tamma_ai_enabled: Some(true),
            email: Some("ada@example.com".into()),
        };
        store.save_session(&s).unwrap();
        let back = store
            .load_session(origin, Some("https://auth.example.test"))
            .unwrap()
            .unwrap();
        assert_eq!(
            back.refresh_token.as_deref().map(String::as_str),
            Some(fixture_r.as_str())
        );
        assert_eq!(back.seat_tier, Some(crate::protocol::SeatTier::Team));
        assert!(back.needs_refresh(0) && back.expired(10) && !back.expired(9));
        // Another portal never sees it.
        assert!(store
            .load_session(origin, Some("https://evil.example.test"))
            .unwrap()
            .is_none());
        let shown = format!("{back:?}");
        assert!(!shown.contains("x.y.z") && !shown.contains(&fixture_r));
    }

    #[test]
    fn seat_tier_is_read_for_display_only() {
        let payload = b64e(br#"{"seat_tier":"pro","sub":"s","email":"ada@example.com"}"#);
        assert_eq!(
            unverified_seat_tier(&format!("h.{payload}.s")),
            Some(crate::protocol::SeatTier::Pro)
        );
        assert_eq!(
            unverified_seat_email(&format!("h.{payload}.s")).as_deref(),
            Some("ada@example.com")
        );
        assert_eq!(unverified_seat_tier("opaque"), None);
        assert_eq!(unverified_seat_email("opaque"), None);
    }

    #[test]
    fn seat_subject_requires_stable_sub_or_user_id_and_never_uses_email() {
        let email_only = b64e(br#"{"email":"ada@example.com","seat_tier":"pro"}"#);
        assert_eq!(unverified_seat_subject(&format!("h.{email_only}.s")), None);

        let with_sub = b64e(br#"{"sub":"usr_01HXYZ","email":"ada@example.com"}"#);
        assert_eq!(
            unverified_seat_subject(&format!("h.{with_sub}.s")).as_deref(),
            Some("usr_01HXYZ")
        );

        let with_user_id = b64e(br#"{"user_id":"uid-42","email":"ada@example.com"}"#);
        assert_eq!(
            unverified_seat_subject(&format!("h.{with_user_id}.s")).as_deref(),
            Some("uid-42")
        );
    }

    #[test]
    fn a_legacy_session_file_migrates_once_and_never_beats_the_keychain() {
        let origin = "https://brain.example.test";
        // Migration: read, moved into the keychain, deleted; reloads never recreate it.
        let dir = tempfile::tempdir().unwrap();
        let v = vault();
        let legacy_path = dir.path().join(LEGACY_SESSION_FILE);
        let legacy_doc = br#"{"v":2,"brain_origin":"https://brain.example.test","seat_jwt":"h.legacy.s","refresh_token":"r-legacy"}"#;
        write_private(&legacy_path, legacy_doc).unwrap();
        // A locked keychain keeps the file (and fails closed).
        v.set_locked(true);
        assert!(store(dir.path(), &v).load_any().is_err());
        assert!(legacy_path.is_file());
        v.set_locked(false);
        let moved = store(dir.path(), &v).load(origin).unwrap().unwrap();
        assert_eq!(moved.as_str(), "h.legacy.s");
        assert!(!legacy_path.exists());
        let fresh = store(dir.path(), &v)
            .load_session(origin, None)
            .unwrap()
            .unwrap();
        assert!(fresh.refresh_token.is_some());
        assert!(!legacy_path.exists());

        // A stale file next to a keychain sign-in: the keychain wins, the file goes.
        write_private(&legacy_path, b"https://brain.example.test\nh.stale.s\n").unwrap();
        let s = store(dir.path(), &v);
        assert_eq!(s.load(origin).unwrap().unwrap().as_str(), "h.legacy.s");
        assert!(!legacy_path.exists());

        // An unreadable file is deleted, not kept.
        write_private(&legacy_path, b"\xff\xfe").unwrap();
        s.clear().unwrap();
        assert!(!legacy_path.exists());
        assert!(names(dir.path()).is_empty());
    }

    /// A symlink in place of a legacy file is unlinked; its target is never read, zeroed or
    /// changed, and nothing is migrated from it.
    #[cfg(unix)]
    #[test]
    fn symlinked_legacy_files_are_unlinked_without_touching_their_targets() {
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("precious.txt");
        let body = b"https://brain.example.test\nh.target.s\n".repeat(4);
        fs::write(&target, &body).unwrap();
        let seed_target = outside.path().join("seed-target");
        fs::write(&seed_target, [5u8; 32]).unwrap();

        let dir = tempfile::tempdir().unwrap();
        let v = vault();
        let session_link = dir.path().join(LEGACY_SESSION_FILE);
        let seed_link = dir.path().join(LEGACY_DEVICE_SEED_FILE);
        std::os::unix::fs::symlink(&target, &session_link).unwrap();
        std::os::unix::fs::symlink(&seed_target, &seed_link).unwrap();
        // A dangling one too, in a second folder.
        let dangling_dir = tempfile::tempdir().unwrap();
        let dangling = dangling_dir.path().join(LEGACY_SESSION_FILE);
        std::os::unix::fs::symlink(outside.path().join("missing"), &dangling).unwrap();

        let store = store(dir.path(), &v);
        assert!(store.load_any().unwrap().is_none(), "not read through");
        assert!(!v.contains(SESSION_ITEM));
        let identity = DeviceIdentity::load_or_create(dir.path(), &*v).unwrap();
        assert_ne!(
            identity.thumbprint(),
            key_thumbprint(&SigningKey::from_bytes(&[5u8; 32]).verifying_key())
        );
        assert!(fs::symlink_metadata(&session_link).is_err());
        assert!(fs::symlink_metadata(&seed_link).is_err());
        assert_eq!(fs::read(&target).unwrap(), body);
        assert_eq!(fs::read(&seed_target).unwrap(), [5u8; 32]);

        let other = SessionStore::new(dangling_dir.path(), vault());
        assert!(other.load_any().unwrap().is_none());
        assert!(fs::symlink_metadata(&dangling).is_err());
        assert!(!outside.path().join("missing").exists());
    }

    #[test]
    fn rotate_archives_only_the_public_record() {
        let dir = tempfile::tempdir().unwrap();
        let v = vault();
        let first = DeviceIdentity::load_or_create(dir.path(), &*v).unwrap();
        let first_json = fs::read(dir.path().join(DEVICE_FILE)).unwrap();
        // A seed file an earlier build left is wiped by the rotation too.
        write_private(&dir.path().join(LEGACY_DEVICE_SEED_FILE), &[1u8; 32]).unwrap();

        // A locked keychain changes nothing.
        v.set_locked(true);
        assert!(DeviceIdentity::rotate(dir.path(), &*v).is_err());
        v.set_locked(false);
        assert_eq!(fs::read(dir.path().join(DEVICE_FILE)).unwrap(), first_json);
        assert_eq!(
            DeviceIdentity::load_or_create(dir.path(), &*v)
                .unwrap()
                .thumbprint(),
            first.thumbprint()
        );

        let second = DeviceIdentity::rotate(dir.path(), &*v).unwrap();
        assert_ne!(first.device_id(), second.device_id());
        assert_ne!(first.thumbprint(), second.thumbprint());

        let reloaded = DeviceIdentity::load_or_create(dir.path(), &*v).unwrap();
        assert_eq!(reloaded.device_id(), second.device_id());
        assert_eq!(reloaded.thumbprint(), second.thumbprint());

        let third = DeviceIdentity::rotate(dir.path(), &*v).unwrap();
        assert_ne!(second.device_id(), third.device_id());

        let mut archived_json: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("device.json.revoked-"))
            })
            .collect();
        archived_json.sort();
        assert_eq!(
            archived_json.len(),
            2,
            "every rotation archives without overwriting"
        );
        assert!(archived_json
            .iter()
            .any(|p| fs::read(p).unwrap() == first_json));
        // No private material on disk, archived or not.
        assert!(names(dir.path()).iter().all(|n| n.starts_with(DEVICE_FILE)));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            for p in archived_json.iter() {
                let mode = fs::metadata(p).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "{}", p.display());
            }
        }
    }

    #[test]
    fn a_conditional_write_is_skipped_once_the_session_changed() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path(), &vault());
        let other = store.clone();
        store.save("https://brain.example", "h.seat-a.s").unwrap();
        let gen = store.generation();
        // Another writer (sign-out) meanwhile.
        other.clear().unwrap();
        let late = SeatSession::manual("https://brain.example", "h.seat-b.s");
        assert_eq!(store.save_session_if(gen, &late).unwrap(), None);
        assert!(store.load_any().unwrap().is_none());
        assert!(!store.clear_if(gen).unwrap());

        let gen = store.generation();
        assert!(store.save_session_if(gen, &late).unwrap().is_some());
        assert_eq!(
            store.load_any().unwrap().unwrap().seat_jwt.as_str(),
            "h.seat-b.s"
        );
    }

    #[test]
    fn unverified_tamma_ai_enabled_reads_boolean_claim_and_fails_closed() {
        let jwt = |body: &str| ["h.", &b64e(body.as_bytes()), ".s"].concat();
        assert_eq!(
            unverified_tamma_ai_enabled(&jwt(r#"{"seat_tier":"free","tamma_ai_enabled":true}"#)),
            Some(true)
        );
        assert_eq!(
            unverified_tamma_ai_enabled(&jwt(r#"{"seat_tier":"free","tamma_ai_enabled":false}"#)),
            Some(false)
        );
        assert_eq!(
            unverified_tamma_ai_enabled(&jwt(r#"{"seat_tier":"free"}"#)),
            None
        );
        // Non-boolean claim values fail closed instead of falling back to `seat_tier != Free`.
        for non_bool in [
            r#"{"seat_tier":"pro","tamma_ai_enabled":"true"}"#,
            r#"{"seat_tier":"pro","tamma_ai_enabled":1}"#,
            r#"{"seat_tier":"pro","tamma_ai_enabled":null}"#,
            r#"{"seat_tier":"pro","tamma_ai_enabled":{}}"#,
        ] {
            assert_eq!(
                unverified_tamma_ai_enabled(&jwt(non_bool)),
                Some(false),
                "{non_bool}"
            );
        }
        // Only exact 3-segment JWTs with non-empty parts are accepted. Malformed dotted tokens
        // fail closed in `unverified_tamma_ai_enabled` and yield `None` in `unverified_seat_tier`.
        assert_eq!(unverified_tamma_ai_enabled("not-a-jwt"), None);
        assert_eq!(unverified_seat_tier("not-a-jwt"), None);
        let payload = b64e(br#"{"seat_tier":"pro","tamma_ai_enabled":false}"#);
        let enabled_payload = b64e(br#"{"seat_tier":"pro","tamma_ai_enabled":true}"#);
        for malformed in [
            format!("h.{enabled_payload}"),
            format!("h.{payload}.s.extra"),
            format!("h.{enabled_payload}.s.extra"),
            format!(".{enabled_payload}.s"),
            format!("h.{enabled_payload}."),
            "h..s".to_owned(),
            format!("h.{}.s", b64e(b"123")),
        ] {
            assert_eq!(
                unverified_tamma_ai_enabled(&malformed),
                Some(false),
                "{malformed}"
            );
            assert_eq!(unverified_seat_tier(&malformed), None, "{malformed}");
        }
    }
}
